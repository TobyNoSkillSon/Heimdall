//! Embedding v2 search (lab/embedding-map-1207 SPEC §2) and its search copy (§3 "Search copy"). No model runs:
//! vectors are fixed unit vectors (`embed_v2::unit_from_seed`) placed at chosen cosines to a fake query vector.
use anyhow::Result;
use heimdall_archive::embed_v2::{self, search, Item, Kind, Params};
use heimdall_archive::{store, vector_index as vi};
use rusqlite::{params, Connection};
use serde_json::json;

mod support { pub mod fixtures; }

const S: u64 = 1_000_000_000;
const WALL: u64 = 1_900_000_000_000_000_000;
const HOUR: u64 = 3_600 * S;

fn query_vector() -> Vec<f32> { embed_v2::unit_from_seed(b"the question") }
/// A unit vector at cosine `s` to `q` (`seed` picks the orthogonal part).
fn at(q: &[f32], s: f32, seed: &str) -> Vec<f32> {
    let mut o = embed_v2::unit_from_seed(seed.as_bytes());
    let d: f32 = o.iter().zip(q).map(|(a, b)| a * b).sum();
    o.iter_mut().zip(q).for_each(|(x, y)| *x -= d * y);
    embed_v2::normalize(&mut o);
    let r = (1. - s * s).max(0.).sqrt();
    let mut v: Vec<f32> = q.iter().zip(&o).map(|(a, b)| s * a + r * b).collect();
    embed_v2::normalize(&mut v);
    v
}
fn put_vector(db: &Connection, values: &[f32]) -> Result<String> {
    support::fixtures::put_vector(db, values, 3)
}
fn embed(db: &Connection, item: &str, values: &[f32]) -> Result<String> {
    let m = heimdall_archive::embedding::model();
    let vector = put_vector(db, values)?;
    db.execute(
        "INSERT OR REPLACE INTO embed_vectors(item_id,model_id,model_version,dimensions,runtime,embed_key,vector_id,origin_item,created_wall_ns) VALUES(?1,?2,?3,?4,'fake',?1,?5,?1,1)",
        params![item, m.id, m.version, m.dimensions as i64, vector],
    )?;
    db.execute("INSERT INTO embed_changes(item_id,op) VALUES(?1,'put')", [item])?;
    Ok(vector)
}
fn item(kind: Kind, id: &str, source: &str, start_wall: u64, end_wall: Option<u64>, anchor: Option<String>, title: Option<&str>) -> Item {
    Item {
        id: id.into(),
        kind,
        session: 1,
        source: source.into(),
        start_ns: start_wall - WALL,
        end_ns: end_wall.map(|e| e - WALL),
        start_wall_ns: start_wall,
        end_wall_ns: end_wall,
        anchor,
        title: title.map(str::to_owned),
        presence_rule: None,
        words_missing: false,
        state: if end_wall.is_some() { "closed".into() } else { "open".into() },
        embed_key: id.into(),
    }
}
/// A spoken line: its utterance (timed words) and its `line_text` item.
fn line(db: &Connection, id: &str, words: &str, start_wall: u64, len: u64) -> Result<Item> {
    let n = words.split_whitespace().count() as u64;
    let w: Vec<_> = words.split_whitespace().enumerate().map(|(i, t)| {
        let s = start_wall - WALL + i as u64 * len / n;
        json!({"text": t, "start_ns": s, "end_ns": s + len / n})
    }).collect();
    let utt = format!("u-{id}");
    db.execute(
        "INSERT INTO utterances(session,id,wall_ms,source_id,source,speaker,start_ns,end_ns,text,words) VALUES(1,?1,?2,'mic','mic','Toby',?3,?4,?5,?6)",
        params![utt, ((start_wall + len) / 1_000_000) as i64, (start_wall - WALL) as i64, (start_wall - WALL + len) as i64, words, json!(w).to_string()],
    )?;
    let anchor = json!({"session":1,"utterance":utt,"first_word":0,"end_word":n}).to_string();
    let it = item(Kind::LineText, id, "mic", start_wall, Some(start_wall + len), Some(anchor), None);
    it.insert(db)?;
    Ok(it)
}
fn screen(db: &Connection, id: &str, start: u64, end: Option<u64>, app: &str, title: &str) -> Result<Item> {
    let anchor = json!({"segment":1,"host_ns":start - WALL,"display":1,"app":app,"window_id":7}).to_string();
    let it = item(Kind::ScreenSpan, id, "display:1", start, end, Some(anchor), Some(title));
    it.insert(db)?;
    Ok(it)
}
fn chunk(db: &Connection, id: &str, source: &str, start: u64, end: u64, lines: &[&str]) -> Result<Item> {
    let anchor = json!({"session":1,"source_ids":[source]}).to_string();
    let it = item(Kind::AudioChunk, id, source, start, Some(end), Some(anchor), None);
    it.insert(db)?;
    for l in lines { db.execute("INSERT INTO embed_item_lines(item_id,line_id) VALUES(?1,?2)", params![id, l])?; }
    Ok(it)
}
fn archive() -> Result<(tempfile::TempDir, Connection)> {
    support::fixtures::open_store()
}
fn q(limit: usize) -> search::Query { search::Query { vector: query_vector(), text: None, limit, ..Default::default() } }
fn ids(hits: &[search::Hit], list: &str) -> Vec<String> { hits.iter().filter(|h| h.list == list).map(|h| h.item_id.clone()).collect() }

/// SPEC §2.4 test: a one-hour range with speech throughout (many worded hits) still returns its best screen, marked
/// weak under the screen floor. Since the 8 Dec day re-run the best screen comes back weak with no range or kinds as
/// well (floors mark, never hide, the best of a list); the rest of a list stops at its floor.
#[test]
fn a_one_hour_range_with_speech_throughout_returns_its_best_screen() -> Result<()> {
    let (_t, db) = archive()?;
    let qv = query_vector();
    for i in 0..120u64 {
        let l = line(&db, &format!("line:1:{i:04}"), &format!("we talked about the plan number {i}"), WALL + i * 30 * S, 20 * S)?;
        embed(&db, &l.id, &at(&qv, 0.75 + (i % 15) as f32 * 0.01, &l.id))?;
    }
    let s1 = screen(&db, "span:1:a", WALL, Some(WALL + 20 * 60 * S), "com.apple.Safari", "Plan doc")?;
    let s2 = screen(&db, "span:1:b", WALL + 20 * 60 * S, Some(WALL + 40 * 60 * S), "com.apple.Notes", "Notes")?;
    let s3 = screen(&db, "span:1:c", WALL + 40 * 60 * S, None, "com.apple.Terminal", "zsh")?;
    let far = screen(&db, "span:1:far", WALL + 5 * HOUR, Some(WALL + 6 * HOUR), "com.apple.Mail", "Inbox")?;
    embed(&db, &s1.id, &at(&qv, 0.30, "s1"))?;
    embed(&db, &s2.id, &at(&qv, 0.25, "s2"))?;
    embed(&db, &s3.id, &at(&qv, 0.20, "s3"))?;
    embed(&db, &far.id, &at(&qv, 0.95, "far"))?;
    let p = Params { screen_floor: 0.5, ..Params::default() };
    let now = WALL + 7 * HOUR;
    let ranged = search::Query { start_wall_ns: Some(WALL), end_wall_ns: Some(WALL + HOUR), ..q(100) };
    let hits = search::search(&db, &ranged, &p, now)?;
    assert!(ids(&hits, "worded").len() >= 10, "speech throughout: many worded hits");
    let screens: Vec<_> = hits.iter().filter(|h| h.list == "screen").collect();
    assert_eq!(screens.len(), 1, "only the best screen, under its floor: {screens:?}");
    assert_eq!((screens[0].item_id.as_str(), screens[0].weak), ("span:1:a", true));
    assert!(!screens[0].lines.is_empty() && screens[0].line_texts[0].starts_with("Toby: we talked"), "names its lines: {:?}", screens[0].line_texts);
    // Lists come worded first, then screens.
    let order: Vec<&str> = hits.iter().map(|h| h.list).collect();
    assert!(order.windows(2).all(|w| !(w[0] == "screen" && w[1] == "worded")));
    // A worded result names the screen under it.
    let early = hits.iter().find(|h| h.list == "worded" && h.start_wall_ns < WALL + 20 * 60 * S).unwrap();
    assert_eq!((early.screen.as_deref(), early.screen_title.as_deref()), (Some("span:1:a"), Some("Plan doc")));
    // A low floor: every screen of the range, best first, none weak.
    let low = search::search(&db, &ranged, &Params { screen_floor: 0.1, ..p.clone() }, now)?;
    assert_eq!(ids(&low, "screen"), ["span:1:a", "span:1:b", "span:1:c"]);
    assert!(low.iter().all(|h| !h.weak));
    // No range and no kinds: screens under the floor stay out; the one above it comes back, not weak.
    let all = search::search(&db, &q(100), &p, now)?;
    assert_eq!(ids(&all, "screen"), ["span:1:far"]);
    assert!(!all.iter().any(|h| h.weak));
    // No range and no kinds, every screen under the floor: the best one still comes back, marked weak (Toby's chapel
    // search found its answer under the night's floor).
    let high = search::search(&db, &q(100), &Params { screen_floor: 0.99, ..p.clone() }, now)?;
    let weak: Vec<_> = high.iter().filter(|h| h.list == "screen").collect();
    assert_eq!(weak.len(), 1, "only the best screen under a high floor: {weak:?}");
    assert_eq!((weak[0].item_id.as_str(), weak[0].weak), ("span:1:far", true));
    // A kinds filter asking for screens also returns the best one under the floor.
    let only = search::search(&db, &search::Query { kinds: vec!["screen".into()], ..q(100) }, &Params { screen_floor: 0.99, ..p.clone() }, now)?;
    assert_eq!((ids(&only, "screen"), ids(&only, "worded").len()), (vec!["span:1:far".to_owned()], 0));
    assert!(only[0].weak);
    // The copy path agrees with the scan of a database without a file.
    let mem = in_memory_copy(&db)?;
    for query in [&ranged, &q(100)] {
        let a: Vec<_> = search::search(&db, query, &p, now)?.into_iter().map(|h| (h.list, h.item_id, (h.similarity * 1e5).round())).collect();
        let b: Vec<_> = search::search(&mem, query, &p, now)?.into_iter().map(|h| (h.list, h.item_id, (h.similarity * 1e5).round())).collect();
        assert_eq!(a, b);
    }
    Ok(())
}

/// The same rows in a database without a file: v2 search scans instead of using the copy.
fn in_memory_copy(db: &Connection) -> Result<Connection> {
    let path = db.path().unwrap().to_owned();
    let mem = Connection::open_in_memory()?;
    mem.execute("ATTACH DATABASE ?1 AS src", [path])?;
    for t in ["vectors", "embed_items", "embed_vectors", "embed_item_lines", "embed_changes", "utterances", "embed_v2_state"] {
        mem.execute_batch(&format!("CREATE TABLE main.{t} AS SELECT * FROM src.{t}"))?;
    }
    mem.execute_batch("DETACH DATABASE src")?;
    Ok(mem)
}

/// Quotas count distinct vectors: three spans showing one reused picture count once and say "seen 3"; lines sharing
/// one vector count once against the line quota.
#[test]
fn quotas_count_distinct_vectors_and_a_reused_picture_says_seen_n() -> Result<()> {
    let (_t, db) = archive()?;
    let qv = query_vector();
    let picture = at(&qv, 0.9, "picture");
    for (i, id) in ["span:1:a1", "span:1:a2", "span:1:a3"].iter().enumerate() {
        screen(&db, id, WALL + i as u64 * 60 * S, Some(WALL + i as u64 * 60 * S + 30 * S), "com.apple.Safari", "Same page")?;
        embed(&db, id, &picture)?;
    }
    screen(&db, "span:1:b", WALL + 10 * 60 * S, Some(WALL + 11 * 60 * S), "com.apple.Notes", "B")?;
    embed(&db, "span:1:b", &at(&qv, 0.8, "b"))?;
    screen(&db, "span:1:c", WALL + 12 * 60 * S, Some(WALL + 13 * 60 * S), "com.apple.Notes", "C")?;
    embed(&db, "span:1:c", &at(&qv, 0.7, "c"))?;
    let same = at(&qv, 0.85, "okay sure");
    for i in 0..3u64 {
        let l = line(&db, &format!("line:1:s{i}"), "okay sure thanks a lot", WALL + i * 100 * S, 3 * S)?;
        embed(&db, &l.id, &same)?;
    }
    let other = line(&db, "line:1:o", "the other thing we said", WALL + 500 * S, 3 * S)?;
    embed(&db, &other.id, &at(&qv, 0.8, "other"))?;
    let low = line(&db, "line:1:x", "the lowest line of all", WALL + 600 * S, 3 * S)?;
    embed(&db, &low.id, &at(&qv, 0.75, "low"))?;
    let p = Params { screen_candidates: 2, worded_candidates_lines: 2, screen_floor: 0.0, ..Params::default() };
    for db in [&db, &in_memory_copy(&db)?] {
        let l = search::lists(db, &q(100), &p, WALL + HOUR)?;
        let screens: Vec<_> = l.screens.iter().map(|h| (h.item_id.as_str(), h.seen)).collect();
        assert_eq!(screens, [("span:1:a1", 3), ("span:1:b", 1)], "two distinct pictures; the reused one seen 3 times");
        let worded: Vec<_> = l.worded.iter().map(|h| h.item_id.as_str()).collect();
        assert_eq!(worded, ["line:1:s0", "line:1:s1", "line:1:s2", "line:1:o"], "three lines of one vector count once");
    }
    Ok(())
}

/// Worded floor: today's (0.70, 0.05 below the best) but never the first `rerank_keep` rows.
#[test]
fn the_worded_floor_never_cuts_the_first_ten_reranked_rows() -> Result<()> {
    let p = Params::default();
    let mut sims = vec![0.9f32];
    sims.extend(std::iter::repeat_n(0.5, 14));
    let keep = search::worded_keep(&sims, &p, true);
    assert_eq!(keep.iter().filter(|k| **k).count(), 10);
    assert!(keep[..10].iter().all(|k| *k) && keep[10..].iter().all(|k| !*k));
    // The reranker's order: the best by cosine sits at rank 12 and still sets the floor; rows over it stay.
    let mut reranked = vec![0.5f32; 12];
    reranked.push(0.9);
    reranked.push(0.88);
    reranked.push(0.6);
    let keep = search::worded_keep(&reranked, &p, true);
    assert_eq!(keep, [vec![true; 10], vec![false, false, true, true, false]].concat());
    // A caller's own vector (no words) gets only the spread.
    assert_eq!(search::worded_keep(&[0.4, 0.38, 0.3], &Params { rerank_keep: 0, ..p.clone() }, false), [true, true, false]);
    // Through search: 15 lines, one far above the rest: ten come back.
    let (_t, db) = archive()?;
    let qv = query_vector();
    for i in 0..15u64 {
        let l = line(&db, &format!("line:1:{i:03}"), &format!("line number {i} of the day"), WALL + i * 60 * S, 5 * S)?;
        embed(&db, &l.id, &at(&qv, if i == 0 { 0.9 } else { 0.6 }, &l.id))?;
    }
    let hits = search::search(&db, &search::Query { text: Some("question".into()), ..q(100) }, &p, WALL + HOUR)?;
    assert_eq!(ids(&hits, "worded").len(), 10);
    Ok(())
}

/// A chunk scores to the line with most words inside it; a line found by its chunk carries that chunk; sound-only
/// chunks form the sound list; kinds map to lists (other_audio → sound, screen → screen, moment → worded + screen).
#[test]
fn chunks_merge_to_their_line_and_kinds_map_to_lists() -> Result<()> {
    let (_t, db) = archive()?;
    let qv = query_vector();
    // Line a: 10 words over 20 s, only its last 2 s inside the chunk. Line b: 8 words wholly inside.
    let a = line(&db, "line:1:a", "one two three four five six seven eight nine ten", WALL, 20 * S)?;
    let b = line(&db, "line:1:b", "the part about the budget for next year", WALL + 20 * S, 10 * S)?;
    embed(&db, &a.id, &at(&qv, 0.71, "a"))?;
    embed(&db, &b.id, &at(&qv, 0.72, "b"))?;
    let c = chunk(&db, "chunk:1:c", "mic", WALL + 18 * S, WALL + 38 * S, &[&a.id, &b.id])?;
    embed(&db, &c.id, &at(&qv, 0.93, "c"))?;
    let snd = chunk(&db, "chunk:1:snd", "com.spotify.client", WALL + 100 * S, WALL + 120 * S, &[])?;
    embed(&db, &snd.id, &at(&qv, 0.6, "snd"))?;
    let sp = screen(&db, "span:1:s", WALL, None, "com.apple.Safari", "Budget")?;
    embed(&db, &sp.id, &at(&qv, 0.5, "s"))?;
    let p = Params::default();
    let now = WALL + HOUR;
    let hits = search::search(&db, &q(100), &p, now)?;
    let b_hit = hits.iter().find(|h| h.item_id == "line:1:b").unwrap();
    assert_eq!((b_hit.similarity * 100.).round(), 93., "the chunk's score went to the line with most words inside it");
    assert_eq!(b_hit.chunk.as_deref(), Some("chunk:1:c"));
    assert_eq!(b_hit.text.as_deref(), Some("the part about the budget for next year"));
    assert_eq!(hits.iter().filter(|h| h.list == "worded").count(), 2, "one row per line");
    assert_eq!(ids(&hits, "sound"), ["chunk:1:snd"]);
    assert_eq!(ids(&hits, "screen"), ["span:1:s"]);
    let lists = |kinds: &[&str]| -> Result<Vec<&'static str>> {
        let mut l: Vec<_> = search::search(&db, &search::Query { kinds: kinds.iter().map(|k| k.to_string()).collect(), ..q(100) }, &p, now)?.into_iter().map(|h| h.list).collect();
        l.dedup();
        Ok(l)
    };
    assert_eq!(lists(&["other_audio"])?, ["sound"]);
    assert_eq!(lists(&["screen"])?, ["screen"]);
    assert_eq!(lists(&["moment"])?, ["worded", "screen"]);
    assert_eq!(lists(&["text", "speech_audio"])?, ["worded"]);
    assert!(search::search(&db, &search::Query { kinds: vec!["nope".into()], ..q(10) }, &p, now).is_err());
    // An open screen span ends "now": a range after its start finds it.
    let later = search::Query { start_wall_ns: Some(WALL + 50 * 60 * S), end_wall_ns: Some(WALL + 55 * 60 * S), kinds: vec!["screen".into()], ..q(10) };
    assert_eq!(ids(&search::search(&db, &later, &p, now)?, "screen"), ["span:1:s"]);
    // The described row the page shows.
    let d = search::describe(&db, "line:1:b", now)?.unwrap();
    assert_eq!((d.kind, d.speaker.as_deref(), d.text.as_str()), ("text", Some("Toby"), "the part about the budget for next year"));
    assert_eq!(search::describe(&db, "chunk:1:snd", now)?.unwrap().kind, "other_audio");
    assert!(search::describe(&db, "56:text:utterance:x", now)?.is_none());
    Ok(())
}

/// The v2 copy builds from `embed_vectors`, applies `embed_changes`, keeps v2 kind codes, and lives in its own file;
/// the old scheme's file name is exactly today's.
#[test]
fn the_v2_copy_follows_embed_changes_and_old_key_files_are_unchanged() -> Result<()> {
    let (t, db) = archive()?;
    let m = heimdall_archive::embedding::model();
    let index = t.path().join(store::INDEX);
    let old = vi::Key::chunks(&m);
    let canonical = index.canonicalize()?;
    let today = format!("{}.hvx", &heimdall_archive::hash(format!("{}\0{}\0{}\0{}", m.id, m.version, m.dimensions, canonical.display()).as_bytes())[..16]);
    assert_eq!(old.file_name(&index), today, "the old key's file name is today's");
    let v2 = vi::Key::v2(&m);
    assert_ne!(v2.file_name(&index), today);
    let qv = query_vector();
    let l = line(&db, "line:1:a", "first line of words", WALL, 5 * S)?;
    embed(&db, &l.id, &at(&qv, 0.9, "a"))?;
    let s = screen(&db, "span:1:s", WALL, Some(WALL + 60 * S), "com.apple.Safari", "Page")?;
    embed(&db, &s.id, &at(&qv, 0.8, "s"))?;
    let c = chunk(&db, "chunk:1:snd", "com.spotify.client", WALL, WALL + 20 * S, &[])?;
    embed(&db, &c.id, &at(&qv, 0.7, "c"))?;
    let codes = |kinds: &[(&str, bool)]| -> Vec<u8> { kinds.iter().filter_map(|(k, w)| vi::v2_kind_code(k, *w)).collect() };
    let top = |filter: Vec<u8>| -> Result<Vec<String>> {
        Ok(vi::with(&db, &v2, |i, _| Ok(i.top(&qv, 10, &vi::Filter { kinds: filter.clone(), ..Default::default() })?.into_iter().map(|c| c.id).collect()))?.unwrap())
    };
    let (n, event) = vi::with(&db, &v2, |i, p| Ok((i.entries(), p.event.clone())))?.unwrap();
    assert_eq!((n, event.as_deref()), (3, Some("built 3 vectors from the index")));
    assert!(t.path().join("vector-cache").join(v2.file_name(&index)).is_file(), "the v2 copy has its own side file");
    assert!(!t.path().join("vector-cache").join(&today).exists(), "the old copy was never built");
    assert_eq!(top(codes(&[("audio_chunk", false)]))?, ["chunk:1:snd"], "sound-only chunks keep their own code");
    assert_eq!(top(codes(&[("screen_span", true)]))?, ["span:1:s"]);
    // A write after the build: applied from embed_changes.
    let l2 = line(&db, "line:1:b", "second line of words", WALL + 10 * S, 5 * S)?;
    embed(&db, &l2.id, &at(&qv, 0.95, "b"))?;
    let (n, event) = vi::with(&db, &v2, |i, p| Ok((i.entries(), p.event.clone())))?.unwrap();
    assert_eq!((n, event.as_deref()), (4, Some("1 changed")));
    assert_eq!(top(codes(&[("line_text", true)]))?, ["line:1:b", "line:1:a"]);
    // A forget: the row goes from the copy.
    db.execute("DELETE FROM embed_vectors WHERE item_id='line:1:a'", [])?;
    db.execute("INSERT INTO embed_changes(item_id,op) VALUES('line:1:a','forget')", [])?;
    assert_eq!(top(codes(&[("line_text", true)]))?, ["line:1:b"]);
    // Reloaded from its side file in a fresh process state: the same rows, plus the log since.
    vi::reset();
    let (n, event) = vi::with(&db, &v2, |i, p| Ok((i.entries(), p.event.clone())))?.unwrap();
    assert_eq!(n, 3, "{event:?}");
    // Today's search is untouched: an old chunk with an old embedding is found through the old copy's own file.
    db.execute("INSERT INTO timeline_chunks VALUES('1:text:utterance:x',1,'text','utterance','mic',0,1,?1,?1,'old words','{}','h')", [WALL as i64])?;
    let vector = put_vector(&db, &at(&qv, 0.6, "old"))?;
    db.execute("INSERT INTO chunk_embeddings VALUES('1:text:utterance:x',?1,?2,?3,?4,'h',1)", params![m.id, m.version, m.dimensions as i64, vector])?;
    let (rows, stats) = heimdall_archive::timeline::search_with_stats(&db, &heimdall_archive::timeline::Search {
        vector: Some(json!({"model_id":m.id,"model_version":m.version,"values":qv})), limit: 5, ..Default::default()
    })?;
    assert_eq!((rows.len(), stats.path), (1, "memory"));
    assert!(t.path().join("vector-cache").join(&today).is_file(), "the old copy keeps today's file name");
    Ok(())
}

#[test]
fn shared_archive_vector_and_store_fixtures_match_legacy_parity() -> Result<()> {
    let (_d_legacy, db_legacy) = {
        let t = tempfile::tempdir()?;
        let db = store::open(t.path())?;
        (t, db)
    };
    let (_d_shared, db_shared) = support::fixtures::open_store()?;
    let samples = [
        embed_v2::unit_from_seed(b"parity-a"),
        embed_v2::unit_from_seed(b"parity-b"),
        embed_v2::unit_from_seed(b"parity-a"), // duplicate tests INSERT OR IGNORE idempotency
    ];
    let mut checked = 0usize;
    for v in &samples {
        let bytes: Vec<u8> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
        let legacy_id = heimdall_archive::hash(&bytes);
        db_legacy.execute("INSERT OR IGNORE INTO vectors VALUES(?1,?2,?3)", params![legacy_id, v.len() as i64, zstd::bulk::compress(&bytes, 3)?])?;
        let shared_id = support::fixtures::put_vector(&db_shared, v, 3)?;
        assert_eq!(shared_id, legacy_id);
        checked += 1;
    }
    assert_eq!(checked, samples.len());
    assert_eq!(
        support::fixtures::count(&db_shared, "SELECT count(*) FROM vectors"),
        db_legacy.query_row("SELECT count(*) FROM vectors", [], |r| r.get::<_, i64>(0))?
    );
    assert_eq!(support::fixtures::count(&db_shared, "SELECT count(*) FROM vectors"), 2);
    Ok(())
}
