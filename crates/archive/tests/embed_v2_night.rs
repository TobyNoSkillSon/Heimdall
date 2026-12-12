//! Embedding v2's approved deletions and verification gate (SPEC §0, §3 "Forget", §6 A4, A6, B3, B5), inference-free:
//! the evidence-named set, the leaked-vector cleanup and its in-statement guards, the unused copies, forget across
//! both schemes, the old-vector deletion gate and the verify run against a read-only immutable backup.
use anyhow::Result;
use heimdall_archive::{
    chunks,
    embed_v2::{self, cleanup, queue::{self, Direct}, state, verify, Item, Kind},
    forget::{self, Request},
    live::Queue,
    records, store, vector_index,
};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::path::Path;

const S: u64 = 1_000_000_000;
/// Wall time of the fixtures: in the past (Aug 2025), since a forget refuses a range in the future.
const W: u64 = 1_755_000_000 * S;

fn unit(seed: &str) -> Vec<f32> { embed_v2::unit_from_seed(seed.as_bytes()) }
/// Stores `values` in `vectors` as the archive does (zstd float32, id = hash of the bytes).
fn vector(db: &Connection, values: &[f32]) -> Result<String> {
    let bytes = heimdall_archive::audio::pcm_bytes(values);
    let id = heimdall_archive::hash(&bytes);
    db.execute("INSERT OR IGNORE INTO vectors VALUES(?1,?2,?3)", params![id, values.len() as i64, zstd::bulk::compress(&bytes, 1)?])?;
    Ok(id)
}
fn exists(db: &Connection, id: &str) -> Result<bool> { Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM vectors WHERE id=?1)", [id], |r| r.get(0))?) }
fn count(db: &Connection, sql: &str) -> Result<i64> { Ok(db.query_row(sql, [], |r| r.get(0))?) }
/// One evidence note with its dictionary-compressed payload, as `records::insert_record` stores it.
fn note(db: &Connection, session: i64, kind: &str, wall: u64, payload: &Value) -> Result<i64> {
    let bytes = serde_json::to_vec(payload)?;
    let id = heimdall_archive::hash(&bytes);
    let data = zstd::bulk::Compressor::with_dictionary(1, records::DICTIONARY)?.compress(&bytes)?;
    db.execute("INSERT OR IGNORE INTO payloads VALUES(?1,?2,'json-zstd-dict-v1',?3,NULL)", params![id, bytes.len() as i64, data])?;
    db.execute(
        "INSERT INTO evidence(session,kind,source,utterance_ids,host_ns,wall_ns,payload_id) VALUES(?1,?2,'test','[]',0,?3,?4)",
        params![session, kind, wall as i64, id],
    )?;
    Ok(db.last_insert_rowid())
}
fn search_row(db: &Connection, chunk: &str, vector: &str, dims: i64) -> Result<()> {
    db.execute("INSERT OR REPLACE INTO chunk_embeddings VALUES(?1,'m','1',?2,?3,'h',0)", params![chunk, dims, vector])?;
    Ok(())
}
fn old_screen_chunk(db: &Connection, session: i64, id: &str, start: u64, end: u64, vector: &str) -> Result<()> {
    db.execute(
        "INSERT INTO timeline_chunks(id,session,kind,role,source,start_ns,end_ns,start_wall_ns,end_wall_ns,text,details,content_hash) VALUES(?1,?2,'screen','state','display:1',?3,?4,?5,?6,'','{}','h')",
        params![id, session, start as i64, end as i64, (W + start) as i64, (W + end) as i64],
    )?;
    search_row(db, id, vector, 768)
}
/// A closed v2 screen span at W + [start, end) s, with its vector row.
fn span(db: &Connection, session: i64, start: u64, end: u64, vector: &str, origin: Option<&str>, shared_with_old: bool) -> Result<String> {
    let id = embed_v2::span_id(session, "display:1", start);
    Item {
        id: id.clone(),
        kind: Kind::ScreenSpan,
        session,
        source: "display:1".into(),
        start_ns: start,
        end_ns: Some(end),
        start_wall_ns: W + start,
        end_wall_ns: Some(W + end),
        anchor: None,
        title: None,
        presence_rule: None,
        words_missing: false,
        state: "closed".into(),
        embed_key: embed_v2::span_key(session, "display:1", 1, start),
    }
    .insert(db)?;
    let m = heimdall_archive::embedding::model();
    db.execute(
        "INSERT INTO embed_vectors(item_id,model_id,model_version,dimensions,runtime,embed_key,vector_id,origin_item,shared_with_old,created_wall_ns) VALUES(?1,?2,?3,768,'fake','k',?4,?5,?6,0)",
        params![id, m.id, m.version, vector, origin.unwrap_or(&id), shared_with_old as i64],
    )?;
    Ok(id)
}
/// The evidence set's scan started long ago (the cleanup waits `SETTLE_NS` after it otherwise).
fn age_marker(db: &Connection) -> Result<()> {
    let mut m: Value = serde_json::from_str(&state::get(db, state::EVIDENCE_SET)?.unwrap())?;
    m["started_wall_ns"] = json!(0);
    state::set(db, state::EVIDENCE_SET, &m.to_string())
}
fn archive() -> Result<(tempfile::TempDir, Connection, i64)> {
    let dir = tempfile::tempdir()?;
    let db = store::open(dir.path())?;
    let session = store::ensure_session(&db, "session-night-fixture")?;
    Ok((dir, db, session))
}
fn settle(root: &Path) -> Result<()> { Queue::shared(root)?.call(|_| Ok(())) }

#[test]
fn evidence_tensors_and_speaker_vectors_survive_the_cleanup_and_a_forget_and_leaked_vectors_go() -> Result<()> {
    let (dir, db, session) = archive()?;
    let root = dir.path();
    // Worst case: archive tensors that look exactly like search vectors (768 wide, unit).
    let tts = [vector(&db, &unit("tts 1"))?, vector(&db, &unit("tts 2"))?];
    let speaker = vector(&db, &unit("speaker 768"))?;
    let speaker_small = vector(&db, &embed_v2::unit_from_seed(b"speaker 192")[..192])?;
    let voice = vector(&db, &unit("mic voice current"))?;
    let cold = vector(&db, &unit("cold tts"))?;
    let late = vector(&db, &unit("named after the set was built"))?;
    note(&db, session, "tts_model_output", W + 100 * S, &json!({"outputs": {"latent": {"vector_ids": tts, "elements": 1536}}}))?;
    note(&db, session, "speaker_embeddings", W + 100 * S, &json!({"embedding_ids": [speaker, speaker_small], "track": 1}))?;
    note(&db, session, "mic_voice", W + 100 * S, &json!({"model_outputs": {"current_embedding_id": voice}}))?;
    // A note packed into a cold chunk: its row and body leave the hot tables.
    note(&db, session, "tts_model_output", W, &json!({"vector_ids": [cold], "elements": 768}))?;
    let packed = chunks::pack_evidence(&db, &Queue::shared(root)?, root, W + 1)?;
    assert_eq!(packed, 1, "the old note went cold");
    assert_eq!(count(&db, "SELECT count(*) FROM cold_chunks WHERE kind='evidence'")?, 1);
    // Search rows and v2 rows keep their vectors; non-768 and non-unit vectors are never deleted.
    let searched = vector(&db, &unit("old search vector"))?;
    search_row(&db, "1:text:utterance:a", &searched, 768)?;
    let v2 = vector(&db, &unit("v2 vector"))?;
    span(&db, session, 900, 905, &v2, None, false)?;
    let wide512 = vector(&db, &embed_v2::unit_from_seed(b"512")[..512])?;
    let not_unit = vector(&db, &unit("x").iter().map(|v| v * 2.0).collect::<Vec<_>>())?;
    let leaked: Vec<String> = (0..5).map(|i| vector(&db, &unit(&format!("leaked {i}")))).collect::<Result<_>>()?;
    // The newest row (largest rowid) is never a cleanup candidate's victim: keep a referenced one there.
    let tail = vector(&db, &unit("tail"))?;
    search_row(&db, "1:text:utterance:tail", &tail, 768)?;

    let built = cleanup::build_evidence_set(root, &db, &Direct(&db), &mut || true)?;
    assert!(built.complete, "{built:?}");
    assert_eq!(built.unreadable, 0);
    for id in tts.iter().chain([&speaker, &speaker_small, &voice, &cold]) {
        assert!(db.query_row("SELECT EXISTS(SELECT 1 FROM embed_evidence_named WHERE id=?1)", [id], |r| r.get::<_, bool>(0))?, "{id} named");
    }
    // Evidence written after the set was built names a vector that existed before: the re-scan protects it.
    note(&db, session, "room_voice", W + 200 * S, &json!({"pristine_embedding_id": late}))?;

    let refused = cleanup::cleanup_leaked(root, &db, &Direct(&db), false, None, &mut || true)?;
    assert!(refused.stopped.as_deref().is_some_and(|s| s.contains("under a minute")), "{refused:?}");
    age_marker(&db)?;
    let total = count(&db, "SELECT count(*) FROM vectors")?;
    let dry = cleanup::cleanup_leaked(root, &db, &Direct(&db), true, None, &mut || true)?;
    assert_eq!(count(&db, "SELECT count(*) FROM vectors")?, total, "a dry run deletes nothing");
    assert!(dry.done);
    assert_eq!((dry.candidates, dry.deleted), (5, 5), "the dry run reads the late note too: {dry:?}");
    let st = cleanup::cleanup_leaked(root, &db, &Direct(&db), false, None, &mut || true)?;
    assert!(st.done, "{st:?}");
    assert_eq!(st.deleted, 5, "{st:?}");
    assert_eq!(st.non768_deleted, 0);
    assert_eq!(st.skipped_not_unit, 1);
    for id in &leaked {
        assert!(!exists(&db, id)?, "leaked {id} deleted");
    }
    for id in tts.iter().chain([&speaker, &speaker_small, &voice, &cold, &late, &searched, &v2, &wide512, &not_unit]) {
        assert!(exists(&db, id)?, "{id} survives");
    }
    assert!(records::vector_values(&db, &tts[0])?.len() == 768, "a TTS note's vectors still resolve");

    // A screen forget over the notes' time takes none of them.
    drop(db);
    settle(root)?;
    forget::run(root, &Request::new(W, W + 300 * S, &[forget::Kind::Screen], "test")?, false)?;
    let db = store::open(root)?;
    for id in tts.iter().chain([&speaker, &speaker_small, &voice, &cold, &late]) {
        assert!(exists(&db, id)?, "{id} survives the forget");
    }
    Ok(())
}

/// 9 Dec night: the cold phase commits once per batch of chunks (not per chunk). Many evidence chunks, a scan paused
/// mid-way and resumed: every vector a cold note names is in the set and the set completes.
#[test]
fn the_cold_phase_scans_many_chunks_per_commit_and_resumes_after_a_pause() -> Result<()> {
    let (dir, db, session) = archive()?;
    let root = dir.path();
    let mut named = vec![];
    for i in 0..5u64 {
        let v = vector(&db, &unit(&format!("cold note {i}")))?;
        note(&db, session, "tts_model_output", W + i * S, &json!({"vector_ids": [v], "elements": 768}))?;
        chunks::pack_evidence(&db, &Queue::shared(root)?, root, W + i * S + 1)?;
        named.push(v);
    }
    assert!(count(&db, "SELECT count(*) FROM cold_chunks WHERE kind='evidence'")? >= 2, "several cold chunks");
    let tail = vector(&db, &unit("tail"))?;
    search_row(&db, "1:text:utterance:tail", &tail, 768)?;
    let chunk_ids: Vec<i64> = db.prepare("SELECT id FROM cold_chunks WHERE kind='evidence' ORDER BY id")?
        .query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    let cursor = |db: &Connection| -> Result<Value> {
        let s: String = db.query_row("SELECT value FROM embed_v2_state WHERE key='evidence_set_cursor'", [], |r| r.get(0))?;
        Ok(serde_json::from_str(&s)?)
    };
    // Paused after its first cold chunk (the third check): not complete, the cursor on that chunk, its vector named.
    let mut calls = 0;
    let paused = cleanup::build_evidence_set(root, &db, &Direct(&db), &mut || { calls += 1; calls < 3 })?;
    assert!(!paused.complete, "{paused:?}");
    let c = cursor(&db)?;
    assert_eq!((c["phase"].as_str(), c["after_chunk"].as_i64()), (Some("cold"), Some(chunk_ids[0])), "{c}");
    assert!(named.iter().any(|id| count(&db, &format!("SELECT count(*) FROM embed_evidence_named WHERE id='{id}'")).unwrap() == 1));
    // Resumed: the remaining chunks land in one commit (the cursor never stops on a chunk in between).
    struct Watch<'a>(Direct<'a>, std::cell::RefCell<Vec<Value>>);
    impl queue::Writer for Watch<'_> {
        fn write(&self, job: Box<dyn FnMut(&Connection) -> Result<()> + Send>) -> Result<()> {
            self.0.write(job)?;
            if let Ok(s) = self.0 .0.query_row("SELECT value FROM embed_v2_state WHERE key='evidence_set_cursor'", [], |r| r.get::<_, String>(0)) {
                self.1.borrow_mut().push(serde_json::from_str(&s)?);
            }
            Ok(())
        }
    }
    let w = Watch(Direct(&db), Default::default());
    let built = cleanup::build_evidence_set(root, &db, &w, &mut || true)?;
    assert!(built.complete && built.unreadable == 0, "{built:?}");
    let stops: Vec<i64> = w.1.borrow().iter().filter(|c| c["phase"] == "cold").filter_map(|c| c["after_chunk"].as_i64()).collect();
    assert!(chunk_ids[1..chunk_ids.len() - 1].iter().all(|id| !stops.contains(id)), "a commit per chunk: {stops:?} of {chunk_ids:?}");
    for id in &named {
        assert_eq!(count(&db, &format!("SELECT count(*) FROM embed_evidence_named WHERE id='{id}'"))?, 1, "{id} named");
    }
    Ok(())
}

#[test]
fn forget_in_both_orders_deletes_a_shared_blob_exactly_when_nothing_names_it_and_requeues_reusers() -> Result<()> {
    let (dir, db, session) = archive()?;
    let root = dir.path();
    // Order 1: the old chunk is forgotten first. The v2 span embedded the picture itself (shared_with_old 0); a later
    // span reused it (origin = the first span).
    let b1 = vector(&db, &unit("picture one"))?;
    old_screen_chunk(&db, session, "s:old:1", 100 * S, 110 * S, &b1)?;
    let i1 = span(&db, session, 500 * S, 510 * S, &b1, None, false)?;
    let j1 = span(&db, session, 700 * S, 710 * S, &b1, Some(&i1), false)?;
    // Order 2: the v2 span is forgotten first; it reused the old chunk's vector (shared_with_old 1).
    let b2 = vector(&db, &unit("picture two"))?;
    old_screen_chunk(&db, session, "s:old:2", 1300 * S, 1310 * S, &b2)?;
    let i2 = span(&db, session, 1100 * S, 1110 * S, &b2, None, true)?;
    // An old chunk forgotten while a v2 span outside the range reused its vector: the span is queued, the blob goes.
    let b3 = vector(&db, &unit("picture three"))?;
    old_screen_chunk(&db, session, "s:old:3", 1500 * S, 1510 * S, &b3)?;
    let i3 = span(&db, session, 1900 * S, 1910 * S, &b3, None, true)?;
    // Archive tensors that must survive any forget.
    let tts = vector(&db, &unit("tts tensor"))?;
    let speaker = vector(&db, &unit("speaker"))?;
    note(&db, session, "tts_model_output", W + 105 * S, &json!({"vector_ids": [tts]}))?;
    note(&db, session, "speaker_embeddings", W + 1105 * S, &json!({"embedding_ids": [speaker]}))?;
    drop(db);
    let run = |a: u64, b: u64| -> Result<forget::Report> { forget::run(root, &Request::new(W + a * S, W + b * S, &[forget::Kind::Screen], "test")?, false) };
    let open = || store::open(root);

    run(90, 120)?;
    let db = open()?;
    assert!(exists(&db, &b1)?, "order 1: the v2 spans still name the blob");
    assert_eq!(count(&db, "SELECT count(*) FROM chunk_embeddings WHERE chunk_id='s:old:1'")?, 0);
    drop(db);
    let report = run(490, 520)?;
    let db = open()?;
    assert!(!exists(&db, &b1)?, "order 1: nothing names the blob any more");
    assert!(Item::load(&db, &i1)?.is_none(), "the forgotten span is gone");
    assert_eq!(count(&db, &format!("SELECT count(*) FROM embed_vectors WHERE item_id='{j1}'"))?, 0, "the reuser lost its row");
    assert_eq!(db.query_row("SELECT reason FROM embed_queue WHERE item_id=?1", [&j1], |r| r.get::<_, String>(0))?, "forget", "the reuser embeds its own input");
    assert!(Item::load(&db, &j1)?.is_some(), "the reuser itself stays");
    assert_eq!(count(&db, &format!("SELECT count(*) FROM embed_changes WHERE item_id='{i1}' AND op='del'"))?, 1);
    assert_eq!(count(&db, &format!("SELECT count(*) FROM embed_changes WHERE item_id='{j1}' AND op='del'"))?, 1);
    assert_eq!(report.rows("embed_items"), 1);
    assert_eq!(report.rows("vectors"), 1);
    drop(db);

    run(1090, 1120)?;
    let db = open()?;
    assert!(Item::load(&db, &i2)?.is_none());
    assert!(exists(&db, &b2)?, "order 2: the old chunk still names the blob");
    drop(db);
    run(1290, 1320)?;
    let db = open()?;
    assert!(!exists(&db, &b2)?, "order 2: nothing names the blob any more");
    drop(db);

    run(1490, 1520)?;
    let db = open()?;
    assert!(!exists(&db, &b3)?, "the old origin is forgotten: the blob goes");
    assert_eq!(db.query_row("SELECT reason FROM embed_queue WHERE item_id=?1", [&i3], |r| r.get::<_, String>(0))?, "forget");
    assert!(exists(&db, &tts)? && exists(&db, &speaker)?, "archive tensors survive every forget");
    Ok(())
}

#[test]
fn the_cleanup_guards_live_inside_the_delete_statement() -> Result<()> {
    let (dir, db, session) = archive()?;
    let root = dir.path();
    let candidate = vector(&db, &unit("candidate"))?;
    let narrow = vector(&db, &embed_v2::unit_from_seed(b"narrow")[..512])?;
    let not_unit = vector(&db, &unit("nu").iter().map(|v| v * 3.0).collect::<Vec<_>>())?;
    let _top = vector(&db, &unit("the newest row (largest rowid) is never deleted"))?;
    note(&db, session, "tts_model_output", W, &json!({"vector_ids": []}))?;
    assert!(cleanup::build_evidence_set(root, &db, &Direct(&db), &mut || true)?.complete);
    let m = cleanup::marker(&db)?.unwrap();
    let r = cleanup::rescan_cursor(&db)?.unwrap();
    let ids = vec![candidate.clone(), narrow.clone(), not_unit.clone()];
    let batch = |db: &Connection, r: cleanup::Rescan| -> Result<(u64, u64)> {
        db.execute_batch("BEGIN IMMEDIATE")?;
        let out = cleanup::delete_batch(db, &ids, m.vector_rowid_bound, r);
        db.execute_batch(if out.is_ok() { "COMMIT" } else { "ROLLBACK" })?;
        out
    };
    // Named by a search row written after candidate selection: survives.
    search_row(&db, "1:text:utterance:x", &candidate, 768)?;
    assert_eq!(batch(&db, r)?.0, 0);
    db.execute("DELETE FROM chunk_embeddings", [])?;
    // Named by a v2 row: survives.
    let item = span(&db, session, 10 * S, 20 * S, &candidate, None, false)?;
    assert_eq!(batch(&db, r)?.0, 0);
    db.execute("DELETE FROM embed_vectors WHERE item_id=?1", [&item])?;
    // In the evidence-named set: survives.
    db.execute("INSERT INTO embed_evidence_named VALUES(?1)", [&candidate])?;
    assert_eq!(batch(&db, r)?.0, 0);
    db.execute("DELETE FROM embed_evidence_named WHERE id=?1", [&candidate])?;
    // Evidence written beyond what the set has read: nothing goes until it is read.
    note(&db, session, "speaker_embeddings", W + S, &json!({"embedding_ids": []}))?;
    assert_eq!(batch(&db, r)?.0, 0);
    let read = cleanup::Rescan { evidence: count(&db, "SELECT max(id) FROM evidence")?, chunk: r.chunk };
    // Above the rowid bound: never.
    assert_eq!(cleanup::delete_batch(&db, &ids, 0, read)?.0, 0);
    // Everything clear: only the 768-wide unit candidate goes.
    let (n, bytes) = batch(&db, read)?;
    assert_eq!(n, 1);
    assert!(bytes > 0);
    assert!(!exists(&db, &candidate)? && exists(&db, &narrow)? && exists(&db, &not_unit)?);
    Ok(())
}

#[test]
fn the_cleanup_stops_at_the_first_batch_that_drifts_past_one_percent_and_a_dry_run_only_counts() -> Result<()> {
    let leaked = |db: &Connection, n: usize| -> Result<()> {
        db.execute_batch("BEGIN")?;
        for i in 0..n {
            vector(db, &unit(&format!("leak {i}")))?;
        }
        vector(db, &unit("top row"))?; // the largest rowid is kept by the rule
        db.execute_batch("COMMIT")?;
        Ok(())
    };
    let (dir, db, _) = archive()?;
    let root = dir.path();
    leaked(&db, 2500)?;
    assert!(cleanup::build_evidence_set(root, &db, &Direct(&db), &mut || true)?.complete);
    age_marker(&db)?;
    let before = count(&db, "SELECT count(*) FROM vectors")?;
    let dry = cleanup::cleanup_leaked(root, &db, &Direct(&db), true, None, &mut || true)?;
    assert_eq!((dry.candidates, dry.deleted, dry.batches, dry.dry_run, dry.done), (2501, 2500, 2, true, true), "{dry:?}");
    assert_eq!(count(&db, "SELECT count(*) FROM vectors")?, before, "a dry run deletes nothing");
    let st = cleanup::cleanup_leaked(root, &db, &Direct(&db), false, Some(2000), &mut || true)?;
    assert_eq!(st.deleted, 2000, "the first batch fits 2000 within 1%: {st:?}");
    assert!(st.stopped.as_deref().is_some_and(|s| s.starts_with("drift")), "{st:?}");
    assert!(!st.done);
    assert_eq!(count(&db, "SELECT count(*) FROM vectors")?, before - 2000, "the drifting batch was rolled back");

    // Within 1% of the expectation: everything goes.
    let (dir, db, _) = archive()?;
    let root = dir.path();
    leaked(&db, 2500)?;
    assert!(cleanup::build_evidence_set(root, &db, &Direct(&db), &mut || true)?.complete);
    age_marker(&db)?;
    let st = cleanup::cleanup_leaked(root, &db, &Direct(&db), false, Some(2480), &mut || true)?;
    assert_eq!((st.deleted, st.done, st.stopped.clone()), (2500, true, None), "{st:?}");
    assert_eq!(count(&db, "SELECT count(*) FROM vectors")?, 1);
    let status = state::read_status(root);
    assert_eq!(status["steps"]["cleanup"]["deleted"], json!(2500));
    Ok(())
}

/// 9 Dec night pass: the app's op slices last 5 s and every A6 slice began again at rowid 0, so the dry run on the
/// real index never finished. Sliced runs carry on from a cursor and add up to the unsliced count, dry and real.
#[test]
fn the_cleanup_scan_carries_on_across_short_slices_and_adds_up_to_one_long_run() -> Result<()> {
    let (dir, db, _) = archive()?;
    let root = dir.path();
    db.execute_batch("BEGIN")?;
    for i in 0..3000 {
        let id = vector(&db, &unit(&format!("v {i}")))?;
        // Every third vector is named by the old search index, so stretches of kept rows sit between the leaks.
        if i % 3 == 0 { search_row(&db, &format!("chunk {i}"), &id, 768)?; }
    }
    vector(&db, &unit("top row"))?;
    db.execute_batch("COMMIT")?;
    assert!(cleanup::build_evidence_set(root, &db, &Direct(&db), &mut || true)?.complete);
    age_marker(&db)?;
    let whole = cleanup::cleanup_leaked(root, &db, &Direct(&db), true, None, &mut || true)?;
    assert!(whole.done && whole.deleted == 2000, "{whole:?}");
    assert!(state::get(&db, cleanup::SCAN)?.is_none(), "a finished scan leaves no cursor");
    // Two row pages per slice: far fewer rows than one batch needs.
    let sliced = |dry: bool, expected: Option<u64>| -> Result<(cleanup::CleanupStats, usize)> {
        for slices in 1..100 {
            let mut calls = 0;
            let st = cleanup::cleanup_leaked(root, &db, &Direct(&db), dry, expected, &mut || { calls += 1; calls <= 2 })?;
            if st.done || st.stopped.as_deref() != Some("paused") { return Ok((st, slices)); }
        }
        anyhow::bail!("never finished")
    };
    let (dry, slices) = sliced(true, None)?;
    assert!(slices > 2, "the scan really was cut into slices: {slices}");
    assert_eq!((dry.done, dry.deleted, dry.candidates, dry.stopped.clone()), (true, whole.deleted, whole.candidates, None), "{dry:?}");
    assert_eq!(count(&db, "SELECT count(*) FROM vectors")?, 3001, "the dry run deleted nothing");
    let (real, _) = sliced(false, Some(dry.deleted))?;
    assert_eq!((real.done, real.deleted, real.stopped.clone()), (true, 2000, None), "{real:?}");
    assert_eq!(count(&db, "SELECT count(*) FROM vectors")?, 1001, "the named thousand and the top row stay");
    assert_eq!(count(&db, "SELECT count(*) FROM vectors v JOIN chunk_embeddings c ON c.vector_id=v.id")?, 1000);
    Ok(())
}

#[test]
fn unused_copies_go_only_by_name_and_never_the_current_key() -> Result<()> {
    let (dir, db, _) = archive()?;
    let root = dir.path();
    let cache = cleanup::copy_dir(root).unwrap();
    std::fs::create_dir_all(&cache)?;
    for (name, len) in [("a24cb2e2e641d6b8.hvx", 456), ("daf818c923fede9f.hvx", 667), ("0123456789abcdef.hvx", 9)] {
        std::fs::write(cache.join(name), vec![1u8; len])?;
    }
    let err = cleanup::delete_unused_copies(root, &["a24cb2e2e641d6b8.hvx".into()], false).unwrap_err();
    assert!(err.to_string().contains("refused"), "{err}");
    assert!(cache.join("a24cb2e2e641d6b8.hvx").is_file() && cache.join("daf818c923fede9f.hvx").is_file(), "a refusal deletes neither");
    let dry = cleanup::delete_unused_copies(root, &["0123456789abcdef.hvx".into()], true)?;
    assert_eq!(dry.len(), 2);
    assert!(cache.join("a24cb2e2e641d6b8.hvx").is_file());
    let gone = cleanup::delete_unused_copies(root, &["0123456789abcdef.hvx".into()], false)?;
    assert_eq!(gone, vec![("a24cb2e2e641d6b8.hvx".to_string(), 456), ("daf818c923fede9f.hvx".to_string(), 667)]);
    assert!(!cache.join("a24cb2e2e641d6b8.hvx").exists() && !cache.join("daf818c923fede9f.hvx").exists());
    assert!(cache.join("0123456789abcdef.hvx").is_file(), "any other copy stays");

    // The copy name this module computes is the one vector_index deletes.
    let index = root.join(store::INDEX);
    let name = cleanup::copy_file_name(&index, "m", "v", 768);
    std::fs::write(cache.join(&name), b"copy")?;
    vector_index::drop_copies(&index, &[vector_index::Key { model_id: "m".into(), model_version: "v".into(), dimensions: 768, scheme: vector_index::Scheme::Chunks }]);
    assert!(!cache.join(&name).exists(), "the_copy_name_matches_vector_index");
    drop(db);
    Ok(())
}

#[test]
fn old_vectors_go_only_with_v2_on_and_the_complete_evidence_set() -> Result<()> {
    let (dir, db, session) = archive()?;
    let root = dir.path();
    let w = Direct(&db);
    let o1 = vector(&db, &unit("old 1"))?;
    let o2 = vector(&db, &unit("old 2"))?;
    let shared = vector(&db, &unit("old shared with v2"))?;
    let named = vector(&db, &unit("old named by evidence"))?;
    let narrow = vector(&db, &embed_v2::unit_from_seed(b"old narrow")[..512])?;
    let v2_only = vector(&db, &unit("v2 only"))?;
    let tts = vector(&db, &unit("tts"))?;
    for (i, v) in [&o1, &o2, &shared, &named].into_iter().enumerate() {
        search_row(&db, &format!("{session}:text:utterance:u{i}"), v, 768)?;
    }
    search_row(&db, &format!("{session}:screen:state:n"), &narrow, 512)?;
    search_row(&db, &format!("{session}:moment:window:o1again"), &o1, 768)?;
    old_screen_chunk(&db, session, "s:kept", 0, S, &o2)?; // an archive row: stays
    db.execute("DELETE FROM chunk_embeddings WHERE chunk_id='s:kept'", [])?;
    span(&db, session, 10 * S, 20 * S, &shared, None, true)?;
    span(&db, session, 30 * S, 40 * S, &v2_only, None, false)?;
    note(&db, session, "tts_model_output", W, &json!({"vector_ids": [tts, named]}))?;
    let m = heimdall_archive::embedding::model();
    let cache = cleanup::copy_dir(root).unwrap();
    std::fs::create_dir_all(&cache)?;
    let old_copy = cache.join(cleanup::copy_file_name(&root.join(store::INDEX), "m", "1", 768));
    std::fs::write(&old_copy, vec![0u8; 100])?;
    let _ = m;

    let refused = |st: cleanup::DeleteOldStats| st.refused.is_some() && st.embeddings_deleted == 0 && !st.done;
    assert!(refused(cleanup::delete_old(root, &db, &w, false, &mut || true)?), "no T_cut");
    state::set(&db, state::T_CUT, "6")?;
    // 9 Dec: no verify pass and no search switch are needed any more (a failed verify marker changes nothing).
    state::set(&db, state::VERIFIED, &json!({"pass": false, "t_cut_wall_ns": 6}).to_string())?;
    assert!(refused(cleanup::delete_old(root, &db, &w, false, &mut || true)?), "no evidence set");
    assert!(cleanup::build_evidence_set(root, &db, &w, &mut || true)?.complete);
    db.execute("INSERT INTO embed_queue(item_id,ready_wall_ns,reason) VALUES('due',0,'backfill')", [])?;
    let st = cleanup::delete_old(root, &db, &w, false, &mut || true)?;
    assert!(refused(st.clone()) && st.refused.as_deref().is_some_and(|r| r.contains("backfill")), "{st:?}");
    db.execute("DELETE FROM embed_queue WHERE item_id='due'", [])?;
    assert!(cleanup::build_evidence_set(root, &db, &w, &mut || true)?.complete);
    assert_eq!(count(&db, "SELECT count(*) FROM chunk_embeddings")?, 6, "nothing went while refused");
    db.execute("INSERT INTO chunk_embedding_errors VALUES('x:gone','m','1','h',0,'old error')", [])?;

    let dry = cleanup::delete_old(root, &db, &w, true, &mut || true)?;
    assert_eq!((dry.embeddings_deleted, dry.vectors_deleted, dry.done), (6, 2, true), "{dry:?}");
    assert_eq!(count(&db, "SELECT count(*) FROM chunk_embeddings")?, 6, "a dry run deletes nothing");
    let st = cleanup::delete_old(root, &db, &w, false, &mut || true)?;
    assert!(st.done, "{st:?}");
    assert_eq!((st.embeddings_deleted, st.vectors_deleted, st.non768_deleted, st.v2_blobs_deleted), (6, 2, 0, 0), "{st:?}");
    assert_eq!(count(&db, "SELECT count(*) FROM chunk_embeddings")?, 0);
    assert_eq!(count(&db, "SELECT count(*) FROM chunk_embedding_changes")? + count(&db, "SELECT count(*) FROM chunk_embedding_errors")?, 0, "the old change log goes too");
    assert!(st.log_rows_deleted >= 6, "{st:?}");
    assert!(!exists(&db, &o1)? && !exists(&db, &o2)?, "unreferenced old blobs go");
    for id in [&shared, &v2_only, &named, &narrow, &tts] {
        assert!(exists(&db, id)?, "{id} survives");
    }
    assert_eq!(count(&db, "SELECT count(*) FROM timeline_chunks")?, 1, "archive rows untouched");
    assert!(!old_copy.exists(), "the old copy goes");
    Ok(())
}

#[test]
fn verify_reads_the_backup_read_only_and_immutable_and_writes_its_result_and_marker() -> Result<()> {
    let m = heimdall_archive::embedding::model();
    // The backup: an old index with two spoken lines and a screen state.
    let old_dir = tempfile::tempdir()?;
    let backup_path = old_dir.path().join(store::INDEX);
    {
        let old = store::open(old_dir.path())?;
        let session = store::ensure_session(&old, "session-old")?;
        for (id, kind, start, seed) in [
            (format!("{session}:text:utterance:u1"), "text", 100u64, "line one"),
            (format!("{session}:text:utterance:u2"), "text", 200, "line two"),
            (format!("{session}:screen:state:s1"), "screen", 300, "screen one"),
            (format!("{session}:text:utterance:u3"), "text", 400, "noise"),
        ] {
            old.execute(
                "INSERT INTO timeline_chunks(id,session,kind,role,source,start_ns,end_ns,start_wall_ns,end_wall_ns,text,details,content_hash) VALUES(?1,?2,?3,'utterance','mic',0,1,?4,?5,'','{}','h')",
                params![id, session, kind, (W + start * S) as i64, (W + (start + 5) * S) as i64],
            )?;
            let v = vector(&old, &unit(seed))?;
            old.execute("INSERT INTO chunk_embeddings VALUES(?1,?2,?3,768,?4,'h',0)", params![id, m.id, m.version, v])?;
        }
    }
    assert!(!old_dir.path().join("heimdall.sqlite-wal").exists() || std::fs::metadata(old_dir.path().join("heimdall.sqlite-wal"))?.len() == 0);
    let backup_bytes = std::fs::read(&backup_path)?;

    // The live index: v2 lines, a span and a span straddling T_cut.
    let (dir, db, session) = archive()?;
    let root = dir.path();
    let line = |db: &Connection, utt: &str, start: u64, seed: &str| -> Result<()> {
        let id = embed_v2::line_id(session, utt, 0, start);
        Item {
            id: id.clone(),
            kind: Kind::LineText,
            session,
            source: "mic".into(),
            start_ns: start,
            end_ns: Some(start + 5 * S),
            start_wall_ns: W + start * S,
            end_wall_ns: Some(W + (start + 5) * S),
            anchor: Some(json!({"session": session, "utterance": utt, "first_word": 0, "end_word": 3}).to_string()),
            title: None,
            presence_rule: None,
            words_missing: false,
            state: "closed".into(),
            embed_key: embed_v2::line_key(utt, 0, seed),
        }
        .insert(db)?;
        let v = vector(db, &unit(seed))?;
        db.execute(
            "INSERT INTO embed_vectors(item_id,model_id,model_version,dimensions,runtime,embed_key,vector_id,origin_item,created_wall_ns) VALUES(?1,?2,?3,768,'fake','k',?4,?1,0)",
            params![id, m.id, m.version, v],
        )?;
        Ok(())
    };
    line(&db, "u1", 100, "line one")?;
    line(&db, "u2", 200, "line two")?;
    let screen = vector(&db, &unit("screen one"))?;
    span(&db, session, 300 * S, 305 * S, &screen, None, false)?;
    line(&db, "u9", 1000, "straddle")?;
    state::set(&db, state::T_CUT, &(W + 1002 * S).to_string())?;

    let questions = root.join("questions.json");
    std::fs::write(
        &questions,
        serde_json::to_vec(&json!({"questions": [
            {"id": "s1", "q": "line one?", "kind": "spoken", "targets": [{"session": session, "utterance": "u1", "start_wall_ns": W + 100 * S, "end_wall_ns": W + 105 * S}], "vector": unit("line one")},
            {"id": "s2", "q": "line two?", "kind": "spoken", "targets": [{"utterance": "u2"}]},
            {"id": "sc", "q": "the screen", "kind": "screen", "targets": [{"start_wall_ns": W + 301 * S, "end_wall_ns": W + 302 * S}], "vector": unit("screen one")},
            {"id": "st", "q": "across the cut", "kind": "straddle", "targets": [{"start_wall_ns": W + 1001 * S, "end_wall_ns": W + 1003 * S}], "vector": unit("straddle")},
            {"id": "ll", "q": "deep in a long line", "kind": "long_line", "targets": [{"utterance": "u1"}], "vector": unit("line one")}
        ]}))?,
    )?;
    let mut asked = vec![];
    let mut embed = |q: &str| -> Result<Vec<f32>> {
        asked.push(q.to_owned());
        Ok(unit("line two"))
    };
    let r = verify::verify(root, &db, &Direct(&db), &backup_path, &questions, &mut embed)?;
    assert_eq!(asked, vec!["line two?".to_string()], "only a question without a vector is embedded");
    assert_eq!((r.questions, r.old_top10, r.v2_top10), (5, 2, 2), "{r:?}");
    assert!(r.long_line_v2 + 3 >= r.long_line_old, "{r:?}");
    assert!(r.screen_pass && r.straddle_pass, "{r:?}");
    assert!(r.pass, "{:#}", r.details);
    assert_eq!(r.t_cut_wall_ns, W + 1002 * S);
    let latest: verify::VerifyResult = serde_json::from_slice(&std::fs::read(embed_v2::files_dir(root).join("verify-latest.json"))?)?;
    assert!(latest.pass);
    assert!(embed_v2::files_dir(root).join(format!("verify-{}.json", r.written_wall_ns)).is_file());
    let marker = state::verified(&db)?.unwrap();
    assert_eq!((marker["pass"].clone(), marker["t_cut_wall_ns"].clone()), (json!(true), json!(W + 1002 * S)));

    // The backup was never written: same bytes, no journal files, and a write through it fails.
    assert_eq!(std::fs::read(&backup_path)?, backup_bytes);
    let backup = verify::open_backup(&backup_path)?;
    assert!(backup.execute("CREATE TABLE written(x)", []).is_err());
    assert!(backup.execute("DELETE FROM chunk_embeddings", []).is_err());
    assert_eq!(count(&backup, "SELECT count(*) FROM chunk_embeddings")?, 4);

    // Without T_cut the gate never passes.
    state::clear(&db, state::T_CUT)?;
    let r = verify::verify(root, &db, &Direct(&db), &backup_path, &questions, &mut |_| Ok(unit("line two")))?;
    assert!(!r.pass);
    assert_eq!(state::verified(&db)?.unwrap()["pass"], json!(false));
    Ok(())
}

#[test]
fn lab_questions_convert_to_the_verify_format() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let input = dir.path().join("testset.jsonl");
    std::fs::write(
        &input,
        "{\"qid\":\"s000\",\"question\":\"what tip?\",\"id\":\"98:text:utterance:session-1-abc:19\",\"start\":10,\"end\":20}\n{\"qid\":\"s004\",\"question\":\"memorizing\",\"id\":\"65:text:utterance:session-2:504\",\"start\":30,\"end\":40}\n",
    )?;
    let out = dir.path().join("q.json");
    assert_eq!(verify::convert_lab_questions(&input, "spoken", &out)?, 2);
    assert_eq!(verify::convert_lab_questions(&input, "spoken", &out)?, 2, "merging keeps one copy per id");
    let file: verify::QuestionFile = serde_json::from_slice(&std::fs::read(&out)?)?;
    let t = &file.questions[0].targets[0];
    assert_eq!((t.session, t.utterance.as_deref(), t.start_wall_ns, t.end_wall_ns), (Some(98), Some("session-1-abc:19"), Some(10), Some(20)));
    Ok(())
}

/// Review of 0b64cf51: through `run_op`, a slice that changes nothing (a query waiting from the start) left
/// `steps.cleanup` without its op id and the next slice threw the cursor away. The cursor's owner now decides; a drift
/// ends the op as failed instead of retrying every slice.
#[test]
fn the_cleanup_op_keeps_its_cursor_through_idle_slices_and_a_drift_fails_it() -> Result<()> {
    use heimdall_archive::embed_v2::control;
    let (dir, db, _) = archive()?;
    let root = dir.path();
    db.execute_batch("BEGIN")?;
    for i in 0..3000 {
        let id = vector(&db, &unit(&format!("v {i}")))?;
        if i % 3 == 0 { search_row(&db, &format!("chunk {i}"), &id, 768)?; }
    }
    vector(&db, &unit("top row"))?;
    db.execute_batch("COMMIT")?;
    assert!(cleanup::build_evidence_set(root, &db, &Direct(&db), &mut || true)?.complete);
    age_marker(&db)?;
    let op = |id: &str, dry: bool, expected: Option<u64>| control::Op { id: id.into(), name: "cleanup".into(), dry_run: Some(dry), expected, ..Default::default() };
    let none = &mut |_: &str| -> Result<Vec<f32>> { unreachable!() };
    let mut last = Value::Null;
    for slice in 0..200 {
        let mut calls = 0;
        let budget = if slice % 2 == 1 { 0 } else { 2 }; // every other slice is idle from the start
        last = control::run_op(root, &Direct(&db), None, &op("a6-dry", true, None), &mut || { calls += 1; calls <= budget }, none)?;
        if last["state"] != "running" { break; }
    }
    assert_eq!(last["state"], "done", "{last}");
    assert_eq!(last["stats"]["deleted"], 2000, "{last}");
    assert_eq!(count(&db, "SELECT count(*) FROM vectors")?, 3001, "the dry run deleted nothing");
    // A real run told to expect far fewer drifts on its first batch: failed, with the reason, and nothing deleted.
    let v = control::run_op(root, &Direct(&db), None, &op("a6-real", false, Some(100)), &mut || true, none)?;
    assert_eq!(v["state"], "failed", "{v}");
    assert!(v["error"].as_str().is_some_and(|e| e.starts_with("drift")), "{v}");
    assert_eq!(count(&db, "SELECT count(*) FROM vectors")?, 3001);
    Ok(())
}
