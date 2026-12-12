//! v2 embed queue behaviour (SPEC §3 "Queue", §1 fold/reuse/identity, §6 B2), inference-free: `FakeEmbedder` and
//! small fakes only. Run: `cargo test -p heimdall-archive --test embed_v2_queue`.
use anyhow::Result;
use heimdall_archive::embed_v2::{
    self, backfill,
    queue::{self, Direct, Plan, Source},
    source::{self, ArchiveSource},
    Embedder, FakeEmbedder, Input, Item, Kind, Media, Params,
};
use heimdall_archive::{audio, embedding, store, timeline};
use rusqlite::{params, Connection, StatementStatus};
use std::cell::Cell;
use std::collections::HashMap;

const S: u64 = 1_000_000_000;
const T0: u64 = 1_800_000_000 * S;

fn open() -> (tempfile::TempDir, Connection) {
    let t = tempfile::tempdir().unwrap();
    let db = store::open(t.path()).unwrap();
    (t, db)
}
fn item(kind: Kind, id: &str, source: &str, start: u64, end: Option<u64>, anchor: Option<String>, state: &str) -> Item {
    Item {
        id: id.into(),
        kind,
        session: 1,
        source: source.into(),
        start_ns: start,
        end_ns: end,
        start_wall_ns: T0 - 3600 * S + start,
        end_wall_ns: end.map(|e| T0 - 3600 * S + e),
        anchor,
        title: None,
        presence_rule: None,
        words_missing: false,
        state: state.into(),
        embed_key: format!("key:{id}"),
    }
}
fn put(db: &Connection, it: &Item, ready: u64, reason: &str) {
    assert!(it.insert(db).unwrap());
    queue::enqueue(db, &it.id, ready, reason).unwrap();
}
/// Embeds each item's id as text (the queue's behaviour does not depend on the media).
struct TextSource;
impl Source for TextSource {
    fn plan(&mut self, _db: &Connection, item: &Item) -> Result<Plan> {
        Ok(Plan::Embed { input: Input::text(&item.id), input_span: None, words_missing: false })
    }
}
fn burst(db: &Connection, e: &mut dyn Embedder, s: &mut dyn Source, at: u64, force: bool) -> queue::Burst {
    let clock = Cell::new(at);
    queue::run_burst(db, &Direct(db), e, s, &mut || clock.get(), force, &mut || true).unwrap()
}
fn count(db: &Connection, sql: &str) -> i64 { db.query_row(sql, [], |r| r.get(0)).unwrap() }
fn vector_row(db: &Connection, item: &str) -> Option<(String, String, i64, i64)> {
    db.query_row(
        "SELECT vector_id,origin_item,shared_with_old,created_wall_ns FROM embed_vectors WHERE item_id=?1",
        [item],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )
    .ok()
}
/// Store a vector as the queue does (content-hash id, zstd float32).
fn store_vector(db: &Connection, v: &[f32]) -> String {
    let bytes = audio::pcm_bytes(v);
    let id = heimdall_archive::hash(&bytes);
    db.execute("INSERT OR IGNORE INTO vectors VALUES(?1,768,?2)", params![id, heimdall_archive::zstd::bulk::compress(&bytes, 1).unwrap()]).unwrap();
    id
}
fn line_item(db: &Connection, utterance: &str, first: usize, end: usize, start: u64, stop: u64) -> Item {
    let id = embed_v2::line_id(1, utterance, first, start);
    let anchor = serde_json::json!({"session":1,"utterance":utterance,"first_word":first,"end_word":end}).to_string();
    let it = item(Kind::LineText, &id, "mic", start, Some(stop), Some(anchor), "cut");
    put(db, &it, T0, queue::READY);
    it
}
fn utterance(db: &Connection, id: &str, source: &str, speaker: &str, words: &[(&str, u64)]) {
    let w: Vec<serde_json::Value> = words.iter().map(|(t, at)| serde_json::json!({"text":t,"start_ns":at,"end_ns":at + S / 4})).collect();
    let text = words.iter().map(|(t, _)| *t).collect::<Vec<_>>().join(" ");
    let (start, end) = (words.first().unwrap().1, words.last().unwrap().1 + S / 4);
    db.execute(
        "INSERT INTO utterances(session,id,wall_ms,source_id,source,speaker,start_ns,end_ns,text,words) VALUES(1,?1,?2,?3,?3,?4,?5,?6,?7,?8)",
        params![id, (T0 / 1_000_000) as i64, source, speaker, start as i64, end as i64, text, serde_json::Value::Array(w).to_string()],
    )
    .unwrap();
}
/// An old chunk with its current vector (`chunk_embeddings`), as today's index holds it.
fn old_chunk(db: &Connection, id: &str, kind: &str, source: &str, start: u64, end: u64, text: &str, vector: &[f32]) -> String {
    let role = id.split(':').nth(2).unwrap();
    db.execute(
        "INSERT INTO timeline_chunks VALUES(?1,1,?2,?3,?4,?5,?6,?7,?8,?9,'{}','hash-1')",
        params![id, kind, role, source, start as i64, end as i64, (T0 + start) as i64, (T0 + end) as i64, text],
    )
    .unwrap();
    let vid = store_vector(db, vector);
    db.execute(
        "INSERT INTO chunk_embeddings VALUES(?1,?2,?3,768,?4,'hash-1',1)",
        params![id, embedding::MODEL_ID, embedding::MODEL_VERSION, vid],
    )
    .unwrap();
    vid
}

/// 1. Idle check: 100,000 embedded items and one queued row; the poll walks the partial index `embed_queue_due`,
/// with no full scan and a handful of VM steps.
#[test]
fn queue_idle_check_reads_one_index_page() {
    let (_t, db) = open();
    db.execute_batch("BEGIN").unwrap();
    {
        let mut items = db.prepare("INSERT INTO embed_items(id,kind,session,source,start_ns,end_ns,start_wall_ns,end_wall_ns,state,embed_key) VALUES(?1,'line_text',1,'mic',?2,?3,?2,?3,'cut',?1)").unwrap();
        let mut vectors = db.prepare("INSERT INTO embed_vectors VALUES(?1,?2,?3,768,'fake',?1,?4,?1,NULL,NULL,0,1)").unwrap();
        let mut retired = db.prepare("INSERT INTO embed_queue(item_id,ready_wall_ns,reason,attempts,retired) VALUES(?1,?2,'ready',5,1)").unwrap();
        for i in 0..100_000i64 {
            let id = format!("line:1:{:020}:u{i}#0", i * 1000);
            items.execute(params![id, i * 1000, i * 1000 + 500]).unwrap();
            vectors.execute(params![id, embedding::MODEL_ID, embedding::MODEL_VERSION, format!("v{i}")]).unwrap();
            if i % 10 == 0 {
                // Retired rows sort before the live one but sit outside the partial index.
                retired.execute(params![format!("gone:{i}"), i]).unwrap();
            }
        }
    }
    db.execute_batch("COMMIT").unwrap();
    put(&db, &item(Kind::LineText, "line:1:x:queued#0", "mic", 1, Some(2), None, "cut"), T0, queue::READY);
    assert_eq!(queue::next_due(&db).unwrap(), Some(T0));
    // The statement `queue::next_due` runs, verbatim.
    let sql = "SELECT ready_wall_ns FROM main.embed_queue WHERE retired=0 ORDER BY ready_wall_ns LIMIT 1";
    let plan: Vec<String> = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap().query_map([], |r| r.get::<_, String>(3)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
    assert!(plan.iter().any(|l| l.contains("embed_queue_due")), "{plan:?}");
    assert!(!plan.iter().any(|l| l.contains("TEMP B-TREE")), "{plan:?}");
    let mut stmt = db.prepare(sql).unwrap();
    let got: i64 = stmt.query_row([], |r| r.get(0)).unwrap();
    assert_eq!(got as u64, T0);
    assert_eq!(stmt.get_status(StatementStatus::FullscanStep), 0);
    let steps = stmt.get_status(StatementStatus::VmStep);
    assert!(steps < 40, "idle poll took {steps} VM steps");
}

/// 2. Restart: 10 chunks waiting for their cap deadline survive a reopen and each embeds exactly once after it.
#[test]
fn waiting_chunks_survive_restart_and_embed_once() {
    let t = tempfile::tempdir().unwrap();
    let deadline = T0 + 600 * S;
    {
        let db = store::open(t.path()).unwrap();
        for i in 0..10u64 {
            let id = embed_v2::chunk_id(1, "mic", i * 20 * S);
            put(&db, &item(Kind::AudioChunk, &id, "mic", i * 20 * S, Some((i + 1) * 20 * S), None, "cut"), deadline, queue::WATERMARK);
        }
    }
    let db = store::open(t.path()).unwrap();
    assert!(queue::due(&db, T0, 100).unwrap().is_empty());
    assert_eq!(queue::next_due(&db).unwrap(), Some(deadline));
    let mut fake = FakeEmbedder::default();
    let b = burst(&db, &mut fake, &mut TextSource, T0, false);
    assert_eq!((b.embedded, fake.items), (0, 0), "nothing is due before the deadline");
    let b = burst(&db, &mut fake, &mut TextSource, deadline + 30 * S, false);
    assert_eq!((b.embedded, b.batches, fake.items), (10, 2, 10));
    assert_eq!(count(&db, "SELECT count(*) FROM embed_vectors"), 10);
    assert_eq!(count(&db, "SELECT count(DISTINCT item_id) FROM embed_vectors"), 10);
    assert_eq!(count(&db, "SELECT count(*) FROM embed_queue"), 0);
    let b = burst(&db, &mut fake, &mut TextSource, deadline + 3600 * S, true);
    assert_eq!((b.embedded, fake.items), (0, 10), "a second pass embeds nothing again");
}

/// 3. Worker down for three hours of passes: no attempts, nothing retired; everything embeds after recovery.
#[test]
fn three_hour_outage_retires_nothing() {
    let (_t, db) = open();
    for i in 0..5u64 {
        put(&db, &item(Kind::LineText, &format!("line:1:{i:020}:u{i}#0"), "mic", i, Some(i + 1), None, "cut"), T0, queue::READY);
    }
    let mut fake = FakeEmbedder { down: true, ..Default::default() };
    for k in 0..=36u64 {
        let b = burst(&db, &mut fake, &mut TextSource, T0 + 30 * S + k * 300 * S, false);
        assert!(b.outage.is_some(), "pass {k}");
        assert_eq!((b.failed, b.retired, b.embedded), (0, 0, 0));
    }
    assert_eq!(count(&db, "SELECT count(*) FROM embed_queue WHERE retired=0 AND attempts=0 AND error IS NULL"), 5);
    fake.down = false;
    let b = burst(&db, &mut fake, &mut TextSource, T0 + 4 * 3600 * S, false);
    assert_eq!((b.embedded, b.outage.is_some()), (5, false));
    assert_eq!(count(&db, "SELECT count(*) FROM embed_queue"), 0);
}

/// 4. An item's own failure backs off 300 s, doubling, and retires after the fifth attempt.
#[test]
fn item_failure_backs_off_then_retires() {
    let (_t, db) = open();
    let id = "line:1:00000000000000000001:bad#0";
    put(&db, &item(Kind::LineText, id, "mic", 1, Some(2), None, "cut"), T0, queue::READY);
    let mut fake = FakeEmbedder { fail: vec![id.into()], ..Default::default() };
    let mut at = T0;
    for attempt in 1..=5i64 {
        let calls = fake.calls;
        let early = burst(&db, &mut fake, &mut TextSource, at - 1, true);
        assert_eq!((early.failed, fake.calls), (0, calls), "not due a nanosecond early (attempt {attempt})");
        let b = burst(&db, &mut fake, &mut TextSource, at, true);
        assert_eq!(b.failed, 1);
        let (attempts, retired, ready): (i64, bool, i64) =
            db.query_row("SELECT attempts,retired,ready_wall_ns FROM embed_queue WHERE item_id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!(attempts, attempt);
        let backoff = 300 * S << (attempt - 1);
        assert_eq!(ready as u64, at + backoff, "attempt {attempt}");
        assert_eq!(retired, attempt == 5, "attempt {attempt}");
        assert_eq!(b.retired, (attempt == 5) as usize);
        at += backoff;
    }
    assert_eq!(queue::next_due(&db).unwrap(), None, "a retired row leaves the idle index");
    let b = burst(&db, &mut fake, &mut TextSource, at + 365 * 86_400 * S, true);
    assert_eq!(b.failed, 0);
}

/// An image embedder for screen tests: a frame's vector is pinned by its first pixel's colour; others hash.
#[derive(Default)]
struct ScreenFake {
    pinned: HashMap<[u8; 3], Vec<f32>>,
    items: usize,
}
impl Embedder for ScreenFake {
    fn runtime(&self) -> String { "fake-screens".into() }
    fn in_memory_media(&self) -> bool { true }
    fn embed_batch(&mut self, _kind: Kind, inputs: &[Input], _more: &mut dyn FnMut() -> bool) -> Vec<Result<Vec<f32>>> {
        inputs
            .iter()
            .map(|i| {
                self.items += 1;
                if let Some(Media::Image { rgb, .. }) = i.parts.first() {
                    if let Some(v) = self.pinned.get(&[rgb[0], rgb[1], rgb[2]]) {
                        return Ok(v.clone());
                    }
                }
                Ok(FakeEmbedder::vector_for(i))
            })
            .collect()
    }
}
fn frame(color: [u8; 3], w: u32, h: u32) -> Vec<u8> {
    // A gradient under a coloured corner, so fingerprints carry structure.
    (0..w * h)
        .flat_map(|i| {
            let (x, y) = (i % w, i / w);
            if x < 4 && y < 4 { color } else { [(x * 255 / w) as u8, (y * 255 / h) as u8, ((x + y) % 256) as u8] }
        })
        .collect()
}
fn span(db: &Connection, display: u32, at: u64, end: Option<u64>, app: &str, state: &str) -> Item {
    let source = format!("display:{display}");
    let id = embed_v2::span_id(1, &source, at);
    let anchor = serde_json::json!({"segment":display,"host_ns":at,"display":display,"app":app,"window_id":1}).to_string();
    let it = item(Kind::ScreenSpan, &id, &source, at, end, Some(anchor), state);
    assert!(it.insert(db).unwrap());
    it
}
fn mix(a: &[f32], b: &[f32], k: f32) -> Vec<f32> {
    let mut v: Vec<f32> = a.iter().zip(b).map(|(x, y)| x + k * y).collect();
    embed_v2::normalize(&mut v);
    v
}

/// 5. Fold: a span whose vector is within cosine 0.92 of the previous span's in the same app extends that span and
/// leaves no row or vector; a different app does not fold.
#[test]
fn similar_span_in_same_app_folds_into_previous() {
    let (t, db) = open();
    let prev = span(&db, 1, 1000 * S, Some(1010 * S), "com.a", "closed");
    let vp = embed_v2::unit_from_seed(b"previous");
    let vid = store_vector(&db, &vp);
    db.execute("INSERT INTO embed_vectors VALUES(?1,?2,?3,768,'fake',?4,?5,?1,NULL,NULL,0,1)", params![prev.id, embedding::MODEL_ID, embedding::MODEL_VERSION, prev.embed_key, vid]).unwrap();
    let near = mix(&vp, &embed_v2::unit_from_seed(b"noise"), 0.2);
    assert!(embed_v2::cosine(&vp, &near) >= 0.92);
    let mut fake = ScreenFake::default();
    fake.pinned.insert([200, 10, 10], near.clone());
    fake.pinned.insert([10, 200, 10], near.clone());
    let mut src = ArchiveSource::with_params(t.path(), Params::default());
    let cand = span(&db, 1, 1010 * S, Some(1020 * S), "com.a", "cut");
    queue::enqueue(&db, &cand.id, T0, queue::READY).unwrap();
    src.hold_anchor(&cand.id, frame([200, 10, 10], 96, 48), 96, 48);
    let b = burst(&db, &mut fake, &mut src, T0, true);
    assert_eq!((b.folded, b.embedded, b.vectors_replaced), (1, 0, 0));
    assert!(Item::load(&db, &cand.id).unwrap().is_none(), "the folded candidate leaves no row");
    assert!(vector_row(&db, &cand.id).is_none());
    assert_eq!(Item::load(&db, &prev.id).unwrap().unwrap().end_ns, Some(1020 * S), "the previous span grows");
    assert_eq!(vector_row(&db, &prev.id).unwrap().0, vid, "its vector stays");
    // A different app right after: no fold, even at the same cosine.
    let other = span(&db, 1, 1020 * S, Some(1030 * S), "com.b", "cut");
    queue::enqueue(&db, &other.id, T0, queue::READY).unwrap();
    src.hold_anchor(&other.id, frame([10, 200, 10], 96, 48), 96, 48);
    let b = burst(&db, &mut fake, &mut src, T0, true);
    assert_eq!((b.folded, b.embedded), (0, 1));
    assert!(vector_row(&db, &other.id).is_some());
    assert_eq!(src.decoded_samples(), 0, "held anchors need no archive decode");
}

/// 5b. Fold of a candidate still open (end unknown): its stretch must keep a span, so it keeps its row and points at
/// the matched span's vector (no new blob); the matched span is not extended over an unknown end.
#[test]
fn an_open_candidate_folds_by_pointing_at_the_matched_vector() {
    let (t, db) = open();
    let prev = span(&db, 1, 1000 * S, Some(1010 * S), "com.a", "closed");
    let vp = embed_v2::unit_from_seed(b"previous");
    let vid = store_vector(&db, &vp);
    db.execute("INSERT INTO embed_vectors VALUES(?1,?2,?3,768,'fake',?4,?5,?1,NULL,NULL,0,1)", params![prev.id, embedding::MODEL_ID, embedding::MODEL_VERSION, prev.embed_key, vid]).unwrap();
    let near = mix(&vp, &embed_v2::unit_from_seed(b"noise"), 0.2);
    let mut fake = ScreenFake::default();
    fake.pinned.insert([200, 10, 10], near);
    let mut src = ArchiveSource::with_params(t.path(), Params::default());
    let cand = span(&db, 1, 1010 * S, None, "com.a", "open");
    queue::enqueue(&db, &cand.id, T0, queue::READY).unwrap();
    src.hold_anchor(&cand.id, frame([200, 10, 10], 96, 48), 96, 48);
    let blobs = count(&db, "SELECT count(*) FROM vectors");
    let b = burst(&db, &mut fake, &mut src, T0, true);
    assert_eq!((b.folded, b.embedded, b.vectors_replaced), (1, 0, 0));
    assert!(Item::load(&db, &cand.id).unwrap().is_some(), "an open candidate keeps its row");
    let (v, origin, _, _) = vector_row(&db, &cand.id).unwrap();
    assert_eq!((v, origin), (vid, prev.id.clone()), "it points at the matched span's vector and origin");
    assert_eq!(count(&db, "SELECT count(*) FROM vectors"), blobs, "no new blob");
    assert_eq!(Item::load(&db, &prev.id).unwrap().unwrap().end_ns, Some(1010 * S), "the matched span is not extended");
    assert_eq!(count(&db, "SELECT count(*) FROM embed_queue"), 0);
}

/// 6. Reuse drift: reusers point at the anchor whose frame was embedded, never at another reuser; a reuse of an
/// anchor not yet committed waits and resolves once it commits; a retired source means the span embeds itself.
#[test]
fn reuse_points_at_embedded_anchor_and_waits_for_it() {
    let (t, db) = open();
    let mut src = ArchiveSource::with_params(t.path(), Params::default());
    let mut fake = FakeEmbedder::default();
    let a = span(&db, 2, 100 * S, Some(110 * S), "com.x", "cut");
    let b = span(&db, 2, 200 * S, Some(210 * S), "com.x", "cut");
    let c = span(&db, 2, 300 * S, Some(310 * S), "com.x", "cut");
    let picture = frame([1, 2, 3], 160, 90);
    let mut nudged = picture.clone();
    nudged[3 * (160 * 45 + 80)] ^= 0x40; // one pixel: same dHash and grid, different bytes
    for (k, (it, rgb)) in [(&a, &picture), (&b, &picture), (&c, &nudged)].into_iter().enumerate() {
        queue::enqueue(&db, &it.id, T0 - 3 + k as u64, queue::READY).unwrap();
        src.hold_anchor(&it.id, rgb.clone(), 160, 90);
    }
    let first = burst(&db, &mut fake, &mut src, T0, true);
    assert_eq!((first.embedded, first.waited, first.reused), (1, 2, 0), "b and c wait for a's commit");
    let (va, oa, _, _) = vector_row(&db, &a.id).unwrap();
    assert_eq!(oa, a.id);
    let second = burst(&db, &mut fake, &mut src, T0 + S, true);
    assert_eq!((second.reused, second.embedded, second.waited), (2, 0, 0));
    for it in [&b, &c] {
        let (v, origin, shared, _) = vector_row(&db, &it.id).unwrap();
        assert_eq!((v.as_str(), origin.as_str(), shared), (va.as_str(), a.id.as_str(), 0), "{} reuses a, not a reuser", it.id);
    }
    assert_eq!(fake.items, 1, "one model call for three spans");
    // A retired source: the span embeds its own frame.
    let d = span(&db, 3, 100 * S, Some(110 * S), "com.y", "cut");
    let e = span(&db, 3, 200 * S, Some(210 * S), "com.y", "cut");
    for it in [&d, &e] {
        queue::enqueue(&db, &it.id, T0, queue::READY).unwrap();
        src.hold_anchor(&it.id, frame([9, 9, 9], 160, 90), 160, 90);
    }
    assert!(matches!(src.plan(&db, &d).unwrap(), Plan::Embed { .. }));
    assert!(matches!(src.plan(&db, &e).unwrap(), Plan::Wait));
    queue::retire(&db, &d.id, "media failed twice").unwrap();
    assert!(matches!(src.plan(&db, &e).unwrap(), Plan::Embed { .. }), "a retired source no longer holds the span");
}

/// 7. Extend, tier, rename and re-project leave the vector in place (`vectors_replaced` stays 0).
#[test]
fn extend_rename_reproject_keep_the_vector() {
    let (_t, db) = open();
    let open_span = item(Kind::ScreenSpan, "span:1:00000000000000000100:display:1", "display:1", 100, None, None, "open");
    put(&db, &open_span, T0, queue::READY);
    utterance(&db, "u1", "mic", "Speaker 1", &[("we", S), ("ship", 2 * S), ("tonight", 3 * S)]);
    let line = line_item(&db, "u1", 0, 3, S, 3 * S + S / 4);
    let mut fake = FakeEmbedder::default();
    let b = burst(&db, &mut fake, &mut TextSource, T0, true);
    assert_eq!(b.embedded, 2);
    let before: Vec<_> = [&open_span.id, &line.id].iter().map(|id| vector_row(&db, id).unwrap()).collect();
    // Extend: the recorder closes the open span; a second close is a no-op.
    assert!(Item::close(&db, &open_span.id, 5_000, T0 + 5_000).unwrap());
    assert!(!Item::close(&db, &open_span.id, 9_000, T0 + 9_000).unwrap());
    // Rename and re-project: the old projection re-runs with a new speaker label.
    timeline::utterance(&db, 1, "u1").unwrap();
    db.execute("UPDATE utterances SET speaker='User' WHERE id='u1'", []).unwrap();
    timeline::utterance(&db, 1, "u1").unwrap();
    // Re-project v2: the item insert is a no-op; a replayed enqueue must not replace the vector either.
    assert!(!line.insert(&db).unwrap());
    queue::enqueue(&db, &line.id, T0, queue::READY).unwrap();
    let mut total = 0;
    for k in 0..3 {
        total += burst(&db, &mut fake, &mut TextSource, T0 + k * S, true).vectors_replaced;
    }
    assert_eq!(total, 0);
    let after: Vec<_> = [&open_span.id, &line.id].iter().map(|id| vector_row(&db, id).unwrap()).collect();
    assert_eq!(before, after, "vector rows untouched");
    assert_eq!(count(&db, "SELECT count(*) FROM embed_queue"), 0);
}

/// 8. A blob already in `vectors` marks `shared_with_old`; a whole line reuses its old `text/utterance` vector
/// without writing a blob; a piece of it embeds.
#[test]
fn line_reuse_and_shared_blobs() {
    let (t, db) = open();
    let words = [("hello", S), ("there", 2 * S), ("general", 3 * S), ("kenobi", 4 * S)];
    let quote = "hello there general kenobi";
    utterance(&db, "u1", "mic", "User", &words);
    utterance(&db, "u2", "mic", "User", &words.map(|(w, at)| (w, at + 100 * S)));
    let old_v = FakeEmbedder::vector_for(&Input::text(quote));
    let vid = old_chunk(&db, "1:text:utterance:u1", "text", "mic", S, 4 * S + S / 4, quote, &old_v);
    let whole = line_item(&db, "u1", 0, 4, S, 4 * S + S / 4);
    let same_words = line_item(&db, "u2", 0, 4, 101 * S, 104 * S + S / 4);
    let piece = line_item(&db, "u1", 2, 4, 3 * S, 4 * S + S / 4);
    let mut src = ArchiveSource::with_params(t.path(), Params::default());
    let blobs = count(&db, "SELECT count(*) FROM vectors");
    let mut fake = FakeEmbedder::default();
    let b = burst(&db, &mut fake, &mut src, T0, true);
    assert_eq!((b.reused, b.embedded), (1, 2));
    assert_eq!(fake.items, 2, "the whole line needs no model call");
    let (v, origin, shared, _) = vector_row(&db, &whole.id).unwrap();
    assert_eq!((v.as_str(), origin.as_str(), shared), (vid.as_str(), "1:text:utterance:u1", 1));
    let (v, origin, shared, _) = vector_row(&db, &same_words.id).unwrap();
    assert_eq!((v.as_str(), origin.as_str(), shared), (vid.as_str(), same_words.id.as_str(), 1), "an existing blob is shared");
    let (v, _, shared, _) = vector_row(&db, &piece.id).unwrap();
    assert_ne!(v, vid);
    assert_eq!(shared, 0);
    assert_eq!(count(&db, "SELECT count(*) FROM vectors"), blobs + 1, "only the piece wrote a blob");
}

/// 9. The backfill refuses on the file media path and embeds nothing; on the in-memory path it runs to done.
#[test]
fn backfill_refuses_file_media() {
    let (_t, db) = open();
    for i in 0..3u64 {
        put(&db, &item(Kind::LineText, &format!("line:1:{i:020}:h{i}#0"), "mic", i, Some(i + 1), None, "cut"), 1_000 + i, queue::BACKFILL);
    }
    let mut fake = FakeEmbedder { file_media: true, ..Default::default() };
    let stats = backfill::backfill(&db, &Direct(&db), &mut fake, &mut TextSource, &mut || true).unwrap();
    assert!(stats.refused.is_some());
    assert_eq!((fake.calls, stats.embedded, stats.queued_left, stats.done), (0, 0, 3, false));
    assert_eq!(count(&db, "SELECT count(*) FROM embed_vectors"), 0);
    fake.file_media = false;
    let stats = backfill::backfill(&db, &Direct(&db), &mut fake, &mut TextSource, &mut || true).unwrap();
    assert_eq!((stats.refused.clone(), stats.embedded, stats.queued_left, stats.done, stats.vectors_replaced), (None, 3, 0, true, 0));
    // An outage stops a slice without counting against items; it resumes later.
    put(&db, &item(Kind::LineText, "line:1:00000000000000000009:h9#0", "mic", 9, Some(10), None, "cut"), 2_000, queue::BACKFILL);
    fake.down = true;
    let stats = backfill::backfill(&db, &Direct(&db), &mut fake, &mut TextSource, &mut || true).unwrap();
    assert_eq!((stats.embedded, stats.failed, stats.queued_left, stats.done), (0, 0, 1, false));
    // `more()` false stops before any work.
    fake.down = false;
    let stats = backfill::backfill(&db, &Direct(&db), &mut fake, &mut TextSource, &mut || false).unwrap();
    assert_eq!((stats.embedded, stats.queued_left), (0, 1));
}

/// A burst tells its `more` when a batch is at the model (`in_model_call`), so the app can let the batch finish while
/// the slice ends (8 Dec: a cancel mid-call killed the worker and every 5 s slice reloaded the model).
#[test]
fn a_batch_sent_to_the_model_finishes_when_the_burst_is_told_to_stop() {
    struct Watch(Vec<bool>);
    impl Embedder for Watch {
        fn runtime(&self) -> String { "watch".into() }
        fn in_memory_media(&self) -> bool { true }
        fn embed_batch(&mut self, _kind: Kind, inputs: &[Input], more: &mut dyn FnMut() -> bool) -> Vec<Result<Vec<f32>>> {
            self.0.push(more());
            inputs.iter().map(|i| Ok(embed_v2::unit_from_seed(format!("{:?}", i.parts.len()).as_bytes()))).collect()
        }
    }
    let (_t, db) = open();
    for n in 0..3u64 {
        put(&db, &item(Kind::LineText, &format!("line:1:{n:020}:u{n}#0"), "mic", n, Some(n + 1), None, "cut"), 1_000, queue::BACKFILL);
    }
    let mut asked = 0;
    let mut embedder = Watch(vec![]);
    let mut more = || if queue::in_model_call() { true } else { asked += 1; asked == 1 };
    let b = queue::run_burst(&db, &Direct(&db), &mut embedder, &mut TextSource, &mut || 2_000, true, &mut more).unwrap();
    assert_eq!(embedder.0, vec![true], "the batch in flight is not cancelled");
    assert_eq!(b.embedded, 3);
    assert!(!queue::in_model_call(), "the mark ends with the call");
}
/// A chunk skipped again (re-queued by new words) records its reason once.
#[test]
fn a_skip_reason_is_recorded_once() {
    struct Skipper;
    impl Source for Skipper {
        fn plan(&mut self, _db: &Connection, _item: &Item) -> Result<Plan> { Ok(Plan::Skip("mic_bleed")) }
    }
    let (_t, db) = open();
    let mut it = item(Kind::AudioChunk, "chunk:1:00000000000000000001:mic", "mic", 1, Some(2), None, "cut");
    it.presence_rule = Some("words".into());
    put(&db, &it, 1_000, queue::BACKFILL);
    let mut fake = FakeEmbedder::default();
    for _ in 0..3 {
        burst(&db, &mut fake, &mut Skipper, 2_000, true);
        queue::enqueue(&db, &it.id, 1_000, queue::BACKFILL).unwrap();
    }
    let rule: String = db.query_row("SELECT presence_rule FROM embed_items WHERE id=?1", [&it.id], |r| r.get(0)).unwrap();
    assert_eq!(rule, "words skip:mic_bleed");
}
/// 10. The frame port: the worker's target size and its integer bicubic on hand-computed values.
#[test]
fn resize_matches_the_worker() {
    // 3456×2234 at 280 tokens: scale √(280·9·256 / (3456·2234)) = 0.28906; ⌊0.28906·3456/48⌋ = 20 → 960,
    // ⌊0.28906·2234/48⌋ = 13 → 624.
    assert_eq!(source::model_size(3456, 2234), (960, 624));
    assert_eq!(source::model_size(1728, 1117), (960, 624));
    // 4×1 → 2×1. Scale 2, support 4: output 0 centres at 1.0 over inputs 0..4 with cubic taps
    // (0.8671875, 0.8671875, 0.2265625, −0.0703125) / 1.890625 → 22-bit (1923834, 1923834, 502623, −155987).
    // Values 10,20,30,40: (2^21 + 10·1923834 + 20·1923834 + 30·502623 − 40·155987) >> 22 = 68651382 >> 22 = 16;
    // output 1 mirrors the taps: 145258122 >> 22 = 34. The 1-row vertical pass is the identity.
    let rgb: Vec<u8> = [10u8, 20, 30, 40].iter().flat_map(|v| [*v, *v, *v]).collect();
    assert_eq!(source::resize_bicubic(&rgb, 4, 1, 2, 1), vec![16, 16, 16, 34, 34, 34]);
    // Overshoot clamps to 0..255 (an edge rings past white and black).
    let edge: Vec<u8> = [0u8, 0, 255, 255].iter().flat_map(|v| [*v, 0, 0]).collect();
    let up = source::resize_bicubic(&edge, 4, 1, 8, 1);
    assert_eq!(up.len(), 24);
    assert!(up.chunks(3).any(|p| p[0] == 0) && up.chunks(3).any(|p| p[0] == 255));
    // A flat image stays flat; same size is the identity.
    let flat = vec![77u8; 50 * 30 * 3];
    assert!(source::resize_bicubic(&flat, 50, 30, 17, 11).iter().all(|v| *v == 77));
    let pic = frame([5, 6, 7], 48, 32);
    assert_eq!(source::resize_bicubic(&pic, 48, 32, 48, 32), pic);
    // A full-size screen lands at the model size.
    let (w, h) = source::model_size(3456, 2234);
    assert_eq!(source::resize_bicubic(&vec![9u8; 3456 * 2234 * 3], 3456, 2234, w, h).len(), (960 * 624 * 3) as usize);
}

/// Audio chunk plans that need no media: Heimdall-only mic words, mic bleed, sound-only off, whole-line reuse.
#[test]
fn chunk_skips_and_whole_line_reuse() {
    let (t, db) = open();
    let mut src = ArchiveSource::with_params(t.path(), Params { sound_only: false, ..Params::default() });
    // Real chunk ids (session, padded start, source): mic bleed finds overlapping chunks by id range.
    let chunk = |_: &str, source: &str, start: u64, end: u64, rule: &str| {
        let id = embed_v2::chunk_id(1, source, start);
        let mut it = item(Kind::AudioChunk, &id, source, start, Some(end), Some(serde_json::json!({"session":1,"source_ids":[source]}).to_string()), "cut");
        it.presence_rule = Some(rule.into());
        assert!(it.insert(&db).unwrap());
        it
    };
    // Heimdall's own voice on the mic.
    utterance(&db, "h1", "mic", "Heimdall", &[("the", S), ("weather", 2 * S), ("today", 3 * S)]);
    let h = chunk("chunk:1:a:mic", "mic", 0, 20 * S, "vad");
    assert!(matches!(src.plan(&db, &h).unwrap(), Plan::Skip("heimdall")));
    // Mic bleed: the mic repeats the app's words.
    let call = [("can", 41 * S), ("you", 42 * S), ("hear", 43 * S), ("me", 44 * S)];
    utterance(&db, "m1", "mic", "User", &call);
    utterance(&db, "a1", "com.discord", "Speaker 1", &call.map(|(w, at)| (w, at + S / 10)));
    chunk("chunk:1:b:discord", "com.discord", 40 * S, 60 * S, "words");
    let m = chunk("chunk:1:b:mic", "mic", 40 * S, 60 * S, "vad");
    assert!(matches!(src.plan(&db, &m).unwrap(), Plan::Skip("mic_bleed")));
    // Sound without words while sound-only chunks are off.
    let s = chunk("chunk:1:c:music", "com.spotify", 100 * S, 120 * S, "app_sound");
    assert!(matches!(src.plan(&db, &s).unwrap(), Plan::Skip("sound_only_off")));
    // A chunk that is one whole line within 0.5 s reuses today's speech vector and records its real span.
    let line = [("ship", 201 * S), ("it", 202 * S), ("tonight", 203 * S)];
    utterance(&db, "l1", "com.zoom", "Speaker 2", &line);
    let v = embed_v2::unit_from_seed(b"speech");
    let vid = old_chunk(&db, "1:speech_audio:utterance:l1", "speech_audio", "com.zoom", 201 * S - S / 5, 203 * S + S / 4, "ship it tonight", &v);
    let w = chunk("chunk:1:d:zoom", "com.zoom", 201 * S - S / 2, 203 * S + S / 2, "words");
    match src.plan(&db, &w).unwrap() {
        Plan::Reuse { vector_id, origin_item, input_span, shared_with_old } => {
            assert_eq!((vector_id, origin_item.as_str(), shared_with_old), (vid, "1:speech_audio:utterance:l1", true));
            assert_eq!(input_span, Some((201 * S - S / 5, 203 * S + S / 4)));
        }
        _ => panic!("expected reuse"),
    }
    // A batch of chunks plans on several threads (own connections) and gives the plans one thread gives, in order.
    let describe = |p: Result<Plan>| match p {
        Ok(Plan::Skip(why)) => format!("skip {why}"),
        Ok(Plan::Reuse { vector_id, origin_item, input_span, shared_with_old }) => format!("reuse {vector_id} {origin_item} {input_span:?} {shared_with_old}"),
        Ok(Plan::Embed { input, input_span, words_missing }) => format!("embed {} {input_span:?} {words_missing}", input.parts.len()),
        Ok(Plan::Wait) => "wait".into(),
        Err(e) => format!("error {e:#}"),
    };
    let items = [&h, &m, &s, &w, &h, &w];
    let one: Vec<String> = items.iter().map(|i| describe(src.plan(&db, i))).collect();
    let mut fresh = ArchiveSource::with_params(t.path(), Params { sound_only: false, ..Params::default() });
    let many: Vec<String> = fresh.plan_many(&db, &items).into_iter().map(describe).collect();
    assert_eq!(many, one);
    assert_eq!(&one[..3], ["skip heimdall", "skip mic_bleed", "skip sound_only_off"]);
    fresh.release();
}

/// Resize parity with the worker's own Swift code (`Media.swift`'s target size, weights and resample loops,
/// extracted verbatim into a harness and compiled outside the repository). Runs when `V2_SWIFT_RESIZE_REF` names a
/// folder of `<w>x<h>.rgb` outputs for the xorshift32 input below; otherwise parity is reported unverified.
#[test]
fn resize_parity_with_swift_reference() {
    let Ok(dir) = std::env::var("V2_SWIFT_RESIZE_REF") else {
        eprintln!("resize parity with Media.swift unverified (V2_SWIFT_RESIZE_REF unset)");
        return;
    };
    let mut checked = 0;
    for (w, h) in [(3456u32, 2234u32), (1728, 1117), (1512, 982), (333, 177), (5120, 2880), (64, 1000)] {
        let path = std::path::Path::new(&dir).join(format!("{w}x{h}.rgb"));
        let Ok(reference) = std::fs::read(&path) else { continue };
        let mut x: u32 = 0x9E37_79B9;
        let mut rgb = vec![0u8; (w * h * 3) as usize];
        for v in rgb.iter_mut() {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *v = (x & 0xFF) as u8;
        }
        let (ow, oh) = source::model_size(w, h);
        let ours = source::resize_bicubic(&rgb, w, h, ow, oh);
        assert_eq!(ours.len(), reference.len(), "{w}x{h} → {ow}x{oh}");
        let diff = ours.iter().zip(&reference).filter(|(a, b)| a != b).count();
        assert_eq!(diff, 0, "{w}x{h}: {diff} bytes differ from Media.swift");
        checked += 1;
    }
    assert!(checked > 0, "no reference outputs in {dir}");
    eprintln!("resize parity with Media.swift: {checked} sizes bit-exact");
}

/// Review finding 1 (8 Dec): the real worker's own failures (here: its model folder is missing, so it cannot start)
/// are outages, never attempts. Driven through `FileMediaAdapter` over a real `MlxEmbedder`; no model runs.
#[test]
fn a_worker_that_cannot_start_retires_nothing() {
    let (t, db) = open();
    let it = item(Kind::LineText, "line:1:00000000000000000001:u#0", "mic", 1, Some(2), None, "cut");
    put(&db, &it, T0, queue::READY);
    let mut worker = embedding::MlxEmbedder::new(&t.path().join("no-models-here"));
    let mut adapter = embed_v2::source::FileMediaAdapter(&mut worker);
    for pass in 0..40u64 {
        let b = burst(&db, &mut adapter, &mut TextSource, T0 + pass * 300 * S, true);
        assert!(b.outage.is_some(), "pass {pass}: {b:?}");
        assert_eq!((b.failed, b.retired), (0, 0), "pass {pass}");
    }
    let (attempts, retired): (i64, i64) = db.query_row("SELECT attempts,retired FROM embed_queue WHERE item_id=?1", [&it.id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!((attempts, retired), (0, 0));
}

/// Live work wins over the backfill: a line enqueued after 5,000 backfill rows is due first, the backfill fills the
/// rest of the list, and both reads use an index (no temp sort over the backlog). 8 Dec: 43 of 62 live lines waited
/// behind the history for over an hour.
#[test]
fn live_rows_are_due_before_the_backfill() {
    let (_t, db) = open();
    db.execute_batch("BEGIN").unwrap();
    for i in 0..5_000u64 {
        put(&db, &item(Kind::ScreenSpan, &format!("span:1:{:020}:display:1", i), "display:1", i * S, Some(i * S + S), None, "closed"), T0, queue::BACKFILL);
    }
    db.execute_batch("COMMIT").unwrap();
    put(&db, &item(Kind::LineText, "line:1:live#0", "mic", 1, Some(2), None, "ready"), T0 + 60 * S, queue::READY);
    let due = queue::due(&db, T0 + 61 * S, 8).unwrap();
    assert_eq!(due.len(), 8);
    assert_eq!(due[0].item.id, "line:1:live#0", "the live line comes first");
    assert!(due[1..].iter().all(|d| d.reason == queue::BACKFILL));
    for sql in [
        "SELECT q.item_id FROM main.embed_queue q WHERE q.retired=0 AND q.reason<>'backfill' AND q.ready_wall_ns<=1 ORDER BY q.ready_wall_ns LIMIT 8",
        "SELECT q.item_id FROM main.embed_queue q WHERE q.retired=0 AND q.reason='backfill' AND q.ready_wall_ns<=1 ORDER BY q.ready_wall_ns LIMIT 8",
    ] {
        let plan: Vec<String> = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap().query_map([], |r| r.get::<_, String>(3)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        assert!(plan.iter().any(|l| l.contains("embed_queue_live") || l.contains("embed_queue_due")), "{plan:?}");
        assert!(!plan.iter().any(|l| l.contains("TEMP B-TREE")), "{plan:?}");
    }
}
