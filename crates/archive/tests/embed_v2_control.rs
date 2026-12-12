//! Embedding v2 control path (docs/embedding-v2.md; lab/embedding-map-1207/SPEC.md): the settings block's decisions,
//! the old side's cutover seam, the version strings and the schema migration. Inference-free (`FakeEmbedder`).
use anyhow::Result;
use heimdall_archive::embed_v2::{self, control, queue, state, FakeEmbedder, Input, Item, Kind};
use heimdall_archive::{store, timeline};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Mutex;

const S: u64 = 1_000_000_000;
/// A wall instant in Dec 2026.
const T: u64 = 1_796_000_000 * S;

/// `params::current()` and the T_cut cache are process-wide: tests that apply blocks run one at a time.
static APPLY: Mutex<()> = Mutex::new(());
fn lock() -> std::sync::MutexGuard<'static, ()> { APPLY.lock().unwrap_or_else(|e| e.into_inner()) }

fn store_at(dir: &Path) -> Result<(std::path::PathBuf, Connection)> {
    let root = dir.join("archive");
    let db = store::open(&root)?;
    Ok((root, db))
}
fn count(db: &Connection, sql: &str) -> i64 { db.query_row(sql, [], |r| r.get(0)).unwrap() }
fn utterance(db: &Connection, id: &str, wall_end: u64, start_ns: u64, text: &str) -> Result<()> {
    let words: Vec<Value> = text.split(' ').enumerate().map(|(i, w)| json!({"text": w, "start_ns": start_ns + i as u64 * 300_000_000, "end_ns": start_ns + i as u64 * 300_000_000 + 250_000_000})).collect();
    let end = start_ns + words.len() as u64 * 300_000_000;
    db.execute(
        "INSERT INTO utterances(session,id,wall_ms,source_id,source,speaker,start_ns,end_ns,text,words) VALUES(1,?1,?2,'mic','mic','User',?3,?4,?5,?6)",
        params![id, (wall_end / 1_000_000) as i64, start_ns as i64, end as i64, text, serde_json::to_string(&words)?],
    )?;
    timeline::transaction(db, || timeline::utterance(db, 1, id))
}
fn kinds_of(db: &Connection, utterance: &str) -> Vec<String> {
    let mut v: Vec<String> = db
        .prepare("SELECT kind||'/'||role FROM timeline_chunks WHERE id LIKE '%' || ?1 ORDER BY 1")
        .unwrap()
        .query_map([format!(":{utterance}")], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    v.dedup();
    v
}
fn flip(root: &Path, db: &Connection, now: u64) -> control::Applied {
    control::apply(root, &queue::Direct(db), &json!({"on": true, "allow_file_media": true}), false, now).unwrap()
}

// ---- (d) control: apply ----

#[test]
fn t_cut_flip_refuses_on_file_media_records_once_and_never_rolls_back() -> Result<()> {
    let _g = lock();
    let d = tempfile::tempdir()?;
    let (root, db) = store_at(d.path())?;
    let w = queue::Direct(&db);
    // File media, not allowed: refused, nothing recorded, the refusal is in the status file.
    let a = control::apply(&root, &w, &json!({"on": true}), false, T)?;
    assert_eq!(a.t_cut, None);
    assert!(a.errors.iter().any(|e| e.contains("T_cut refused")), "{:?}", a.errors);
    assert_eq!(state::t_cut(&db)?, None);
    let status = state::read_status(&root);
    assert!(status["steps"]["apply"]["errors"][0].as_str().unwrap().contains("T_cut refused"));
    // Allowed: recorded once at `now`; a later apply does not move it.
    let a = flip(&root, &db, T);
    assert!(a.flipped_on && a.t_cut == Some(T), "{a:?}");
    assert_eq!(state::t_cut(&db)?, Some(T));
    assert_eq!(state::cached_t_cut(&root), Some(T));
    let again = flip(&root, &db, T + 60 * S);
    assert!(!again.flipped_on && again.t_cut == Some(T));
    // In-memory media flips without the allowance (on a fresh archive).
    let d2 = tempfile::tempdir()?;
    let (root2, db2) = store_at(d2.path())?;
    let a = control::apply(&root2, &queue::Direct(&db2), &json!({"on": true}), true, T)?;
    assert_eq!(a.t_cut, Some(T));
    // No block: T_cut stays.
    let a = control::apply(&root, &w, &Value::Null, false, T + 120 * S)?;
    assert_eq!(a.t_cut, Some(T));
    // on:false no longer rolls back (9 Dec: v2 is the only index): refused, T_cut and the cache stay.
    let a = control::apply(&root, &w, &json!({"on": false}), false, T + 180 * S)?;
    assert_eq!(a.t_cut, Some(T));
    assert!(a.errors.iter().any(|e| e.contains("on:false refused")), "{:?}", a.errors);
    assert_eq!((state::t_cut(&db)?, state::cached_t_cut(&root)), (Some(T), Some(T)));
    // No block on a dark archive: file media stays dark and writes nothing; in-memory media switches v2 on.
    let d3 = tempfile::tempdir()?;
    let (root3, db3) = store_at(d3.path())?;
    let a = control::apply(&root3, &queue::Direct(&db3), &Value::Null, false, T)?;
    assert_eq!((a.t_cut, a.flipped_on), (None, false));
    assert!(!embed_v2::files_dir(&root3).exists(), "nothing written while dark");
    let a = control::apply(&root3, &queue::Direct(&db3), &Value::Null, true, T + S)?;
    assert_eq!((a.t_cut, a.flipped_on), (Some(T + S), true));
    assert_eq!((state::t_cut(&db3)?, state::cached_t_cut(&root3)), (Some(T + S), Some(T + S)));
    assert_eq!(state::read_status(&root3)["steps"]["apply"]["flipped_on"], true);
    for r in [&root, &root2, &root3] { state::cache_t_cut(r, None); }
    Ok(())
}

#[test]
fn op_ids_run_once_and_unknown_ops_are_refused() -> Result<()> {
    let _g = lock();
    let d = tempfile::tempdir()?;
    let (root, db) = store_at(d.path())?;
    let w = queue::Direct(&db);
    let block = json!({"op": {"id": "s-1", "name": "status"}});
    let a = control::apply(&root, &w, &block, false, T)?;
    let op = a.op.expect("new op pending");
    assert_eq!((op.id.as_str(), op.name.as_str()), ("s-1", "status"));
    assert_eq!(control::last_op_id(&db)?.as_deref(), Some("s-1"));
    assert!(control::apply(&root, &w, &block, false, T)?.op.is_none(), "same id runs once");
    // The op writes its result under its name.
    let v = control::run_op(&root, &w, None, &op, &mut || true, &mut |_| unreachable!())?;
    assert_eq!(v["state"], "done");
    assert_eq!(v["stats"]["items"]["line_text"], 0);
    let status = state::read_status(&root);
    assert_eq!(status["steps"]["status"]["op_id"], "s-1");
    assert_eq!(status["steps"]["status"]["stats"]["queue"]["due"], 0);
    // A new id runs again; an unknown name is refused (recorded, never retried).
    assert!(control::apply(&root, &w, &json!({"op": {"id": "s-2", "name": "status"}}), false, T)?.op.is_some());
    assert!(control::apply(&root, &w, &json!({"op": {"id": "x-1", "name": "nope"}}), false, T)?.op.is_none());
    assert_eq!(state::read_status(&root)["steps"]["nope"]["state"], "refused");
    assert_eq!(control::last_op_id(&db)?.as_deref(), Some("x-1"));
    Ok(())
}

/// 8 Dec: an install restarted Heimdall mid-backfill; the op's id had run, so the restart dropped it. An unfinished
/// projection or backfill resumes while v2 is on; other ops, finished ones, another id's status and v2 dark do not.
#[test]
fn an_unfinished_backfill_resumes_after_a_restart_and_nothing_else_does() -> Result<()> {
    let _g = lock();
    let d = tempfile::tempdir()?;
    let (root, db) = store_at(d.path())?;
    let w = queue::Direct(&db);
    // v2 dark: nothing resumes.
    let dark = json!({"op": {"id": "b-1", "name": "backfill"}});
    assert!(control::apply(&root, &w, &dark, false, T)?.op.is_some());
    state::write_status(&root, "backfill", json!({"op_id": "b-1", "state": "running"}))?;
    assert!(control::apply(&root, &w, &dark, false, T)?.op.is_none(), "v2 off: no resume");
    let a = flip(&root, &db, T);
    assert!(a.t_cut.is_some() && a.errors.is_empty(), "{a:?}");
    let block = json!({"on": true, "allow_file_media": true, "op": {"id": "b-1", "name": "backfill"}});
    for (state, resumes) in [("running", true), ("waiting", true), ("done", false), ("failed", false), ("refused", false)] {
        state::write_status(&root, "backfill", json!({"op_id": "b-1", "state": state}))?;
        assert_eq!(control::apply(&root, &w, &block, true, T)?.op.is_some(), resumes, "{state}");
    }
    state::write_status(&root, "backfill", json!({"op_id": "b-0", "state": "running"}))?;
    assert!(control::apply(&root, &w, &block, true, T)?.op.is_none(), "another id's status");
    // A deleting op never resumes under its old id.
    let cleanup = json!({"on": true, "allow_file_media": true, "op": {"id": "c-1", "name": "cleanup", "dry_run": false}});
    assert!(control::apply(&root, &w, &cleanup, true, T)?.op.is_some());
    state::write_status(&root, "cleanup", json!({"op_id": "c-1", "state": "running"}))?;
    assert!(control::apply(&root, &w, &cleanup, true, T)?.op.is_none(), "cleanup runs once");
    // Reclaim deletes nothing: an unfinished one resumes (review of 524014d0).
    let reclaim = json!({"on": true, "allow_file_media": true, "op": {"id": "r-1", "name": "reclaim"}});
    assert!(control::apply(&root, &w, &reclaim, true, T)?.op.is_some());
    state::write_status(&root, "reclaim", json!({"op_id": "r-1", "state": "running"}))?;
    assert!(control::apply(&root, &w, &reclaim, true, T)?.op.is_some(), "reclaim resumes");
    // on:false changes nothing since v2 became the only index: the unfinished backfill still resumes.
    let back = json!({"on": true, "allow_file_media": true, "op": {"id": "b-2", "name": "backfill"}});
    assert!(control::apply(&root, &w, &back, true, T)?.op.is_some());
    state::write_status(&root, "backfill", json!({"op_id": "b-2", "state": "running"}))?;
    let off = control::apply(&root, &w, &json!({"on": false, "op": {"id": "b-2", "name": "backfill"}}), true, T)?;
    assert!(off.op.is_some() && off.t_cut.is_some(), "{off:?}");
    state::cache_t_cut(&root, None);
    Ok(())
}

#[test]
fn ops_refuse_what_their_step_does_not_allow() -> Result<()> {
    let _g = lock();
    let d = tempfile::tempdir()?;
    let (root, db) = store_at(d.path())?;
    let w = queue::Direct(&db);
    let op = |name: &str| control::Op { id: format!("{name}-1"), name: name.into(), ..Default::default() };
    let none: &mut dyn FnMut(&str) -> Result<Vec<f32>> = &mut |_| unreachable!();
    // Night B steps need T_cut.
    for name in ["project", "backfill", "verify", "delete_old"] {
        let v = control::run_op(&root, &w, None, &op(name), &mut || true, none)?;
        assert_eq!(v["state"], "refused", "{name}: {v}");
    }
    // A real cleanup needs `expected` and a complete evidence set.
    let real = control::Op { dry_run: Some(false), ..op("cleanup") };
    assert_eq!(control::run_op(&root, &w, None, &real, &mut || true, none)?["state"], "refused");
    let real = control::Op { expected: Some(173_104), ..real };
    let v = control::run_op(&root, &w, None, &real, &mut || true, none)?;
    assert!(v["error"].as_str().unwrap().contains("evidence-named set"), "{v}");
    flip(&root, &db, T);
    // Backfill: no embedder (outside the app) and the file media path are refused.
    assert_eq!(control::run_op(&root, &w, None, &op("backfill"), &mut || true, none)?["state"], "refused");
    let mut file = FakeEmbedder { file_media: true, ..Default::default() };
    let v = control::run_op(&root, &w, Some(&mut file as &mut dyn embed_v2::Embedder), &op("backfill"), &mut || true, none)?;
    assert!(v["error"].as_str().unwrap().contains("file media"), "{v}");
    // Verify needs both files and never takes the live index as the backup.
    assert_eq!(control::run_op(&root, &w, None, &op("verify"), &mut || true, none)?["state"], "refused");
    let q = d.path().join("q.json");
    std::fs::write(&q, "[]")?;
    let live = control::Op { backup: Some(root.join(store::INDEX).display().to_string()), questions: Some(q.display().to_string()), ..op("verify") };
    let v = control::run_op(&root, &w, None, &live, &mut || true, none)?;
    assert!(v["error"].as_str().unwrap().contains("live index"), "{v}");
    // A real delete_old no longer waits for a verify pass or a search switch (9 Dec), but still for the complete
    // evidence-named set.
    let real = control::Op { dry_run: Some(false), ..op("delete_old") };
    let v = control::run_op(&root, &w, None, &real, &mut || true, none)?;
    assert_eq!(v["state"], "refused", "{v}");
    assert!(v["error"].as_str().is_some_and(|r| r.contains("evidence-named set")), "{v}");
    state::cache_t_cut(&root, None);
    Ok(())
}

/// The search switch is gone (9 Dec: search reads v2 alone): an older block naming it still parses, and the key
/// changes nothing and refuses nothing.
#[test]
fn an_old_search_switch_key_is_ignored() -> Result<()> {
    let _g = lock();
    let d = tempfile::tempdir()?;
    let (root, db) = store_at(d.path())?;
    let w = queue::Direct(&db);
    flip(&root, &db, T);
    let a = control::apply(&root, &w, &json!({"on": true, "allow_file_media": true, "search_all_v2": true}), false, T)?;
    assert!(a.errors.is_empty() && a.t_cut == Some(T), "{a:?}");
    let a = control::apply(&root, &w, &json!({"search_all_v2": false}), false, T)?;
    assert!(a.errors.is_empty() && a.t_cut == Some(T), "{a:?}");
    state::cache_t_cut(&root, None);
    Ok(())
}

#[test]
fn params_overrides_apply_and_invalid_ones_keep_the_previous_set() -> Result<()> {
    let _g = lock();
    let d = tempfile::tempdir()?;
    let (root, db) = store_at(d.path())?;
    let w = queue::Direct(&db);
    let a = control::apply(&root, &w, &json!({"params": {"chunk_ns": 10 * S, "detector": "and", "dhash_bits": 12}}), false, T)?;
    assert!(a.errors.is_empty(), "{:?}", a.errors);
    let p = embed_v2::params::current();
    assert_eq!((p.chunk_ns, p.detector, p.dhash_bits), (10 * S, embed_v2::params::Detector::And, 12));
    for bad in [json!({"fold_cosine": 2.0}), json!({"nope": 1}), json!([1])] {
        let a = control::apply(&root, &w, &json!({"params": bad}), false, T)?;
        assert!(a.errors.iter().any(|e| e.contains("params rejected")), "{bad}: {:?}", a.errors);
        assert_eq!(embed_v2::params::current().chunk_ns, 10 * S, "previous set kept");
    }
    assert!(state::read_status(&root)["steps"]["apply"]["errors"][0].as_str().unwrap().contains("params rejected"));
    // The night check's file (make_params.py's shape): top-level picks and reuse_thresholds mapped, nested
    // diagnostics never read (their replay rows hold other modes and D values), block params win.
    let file = d.path().join("params.json");
    std::fs::write(&file, json!({"gate": "pass", "failed": [], "blocking": [], "chunk_s": 30, "detector_mode": "or", "dhash_D": 8,
        "reuse_thresholds": {"dhash_max_bits": 4, "grid_changed_cells_under_pct": 5, "same_app": true},
        "screen_floor": 0.31, "sound_floor": null, "sound_only_on": false, "mic_gate_on": false,
        "verifications": {"n2_detector": {"pick": {"mode": "and", "D": 16}, "settings": [{"mode": "grid", "D": 0}]}, "n2_floors": {"screen_floor": 0.99}},
        "titles_result": {"mode": "x"}}).to_string())?;
    let a = control::apply(&root, &w, &json!({"params_file": file, "params": {"chunk_ns": 20 * S}}), false, T)?;
    assert!(a.errors.is_empty(), "{:?}", a.errors);
    let p = embed_v2::params::current();
    assert_eq!((p.detector, p.dhash_bits, p.reuse_dhash_bits, p.chunk_ns, p.sound_only, p.mic_gate), (embed_v2::params::Detector::Or, 8, 4, 20 * S, false, false));
    assert!((p.reuse_grid_fraction - 0.05).abs() < 1e-6 && (p.screen_floor - 0.31).abs() < 1e-6, "top-level floor, not the nested one");
    assert_eq!(p.sound_floor, embed_v2::Params::default().sound_floor, "a null keeps the default");
    assert!(a.unknown_param_keys.contains(&"verifications".to_string()) && !a.unknown_param_keys.iter().any(|k| k.contains("mode")));
    // A failed night check refuses the T_cut flip even with file media allowed.
    std::fs::write(&file, json!({"gate": "fail", "blocking": ["n2_detector"], "chunk_s": 20}).to_string())?;
    let a = control::apply(&root, &w, &json!({"params_file": file, "on": true, "allow_file_media": true}), false, T)?;
    assert!(a.errors.iter().any(|e| e.contains("night check failed")), "{:?}", a.errors);
    assert_eq!(state::t_cut(&db)?, None);
    // No params: the defaults.
    control::apply(&root, &w, &json!({}), false, T)?;
    assert_eq!(embed_v2::params::current(), embed_v2::Params::default());
    Ok(())
}

// ---- (a) the cutover seam on the old side ----

#[test]
fn seam_old_projection_stops_retired_kinds_after_t_cut() -> Result<()> {
    let _g = lock();
    let d = tempfile::tempdir()?;
    let (root, db) = store_at(d.path())?;
    // Before T_cut: today's rows.
    utterance(&db, "before", T - 10 * S, 5 * S, "we should ship the release tonight")?;
    let before = kinds_of(&db, "before");
    assert_eq!(before, vec!["speech_audio/turn", "speech_audio/utterance", "text/turn", "text/utterance"], "{before:?}");
    let moments = count(&db, "SELECT count(*) FROM timeline_chunks WHERE kind='moment'");
    assert!(moments >= 1);
    flip(&root, &db, T);
    // After T_cut: the text/utterance row only (literal search, the finals path); no moment.
    utterance(&db, "after", T + 20 * S, 40 * S, "the spoken line after the cut")?;
    assert_eq!(kinds_of(&db, "after"), vec!["text/utterance"]);
    assert_eq!(count(&db, "SELECT count(*) FROM timeline_chunks WHERE kind='moment'"), moments, "no new moment window");
    // Catch-up before T_cut still projects as today.
    utterance(&db, "late", T - 5 * S, 20 * S, "a late final from before the cut")?;
    assert_eq!(kinds_of(&db, "late").len(), 4);
    // App sound: a bucket crossing T_cut ends at it; buckets after it are not written.
    timeline::audio_span(&db, 1, "com.apple.Music", 100 * S, 160 * S, T - 10 * S)?;
    let sounds: Vec<(i64, i64, i64)> = db.prepare("SELECT start_ns,end_ns,start_wall_ns FROM timeline_chunks WHERE kind='other_audio' ORDER BY start_ns")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
    assert_eq!(sounds, vec![(100 * S as i64, 110 * S as i64, (T - 10 * S) as i64)], "one bucket clipped at T_cut");
    state::cache_t_cut(&root, None);
    Ok(())
}

#[test]
fn seam_flip_closes_the_open_screen_state_and_stops_new_ones() -> Result<()> {
    let _g = lock();
    let d = tempfile::tempdir()?;
    let (root, db) = store_at(d.path())?;
    db.execute("INSERT INTO images VALUES('fake','image/png','hot','fake',?1,0)", [T as i64])?;
    let frame = |host: u64, wall: u64| timeline::ScreenFrame {
        display: "main".into(), host_ns: host, wall_ns: wall, app: Some("com.apple.Safari".into()), window_title: "Docs".into(),
        image_id: "fake".into(), video_segment: None, change: timeline::ScreenChange::AppSwitch,
    };
    let id = timeline::screen_frame(&db, 1, &frame(10 * S, T - 20 * S))?;
    timeline::screen_frame(&db, 1, &timeline::ScreenFrame { change: timeline::ScreenChange::Unchanged, ..frame(15 * S, T - 15 * S) })?;
    let open = timeline::load(&db, &id)?;
    assert_ne!(open.details["closed"], true);
    flip(&root, &db, T);
    let closed = timeline::load(&db, &id)?;
    assert_eq!(closed.details["closed"], true, "closed at the flip");
    assert_eq!(closed.end_ns, 15 * S);
    timeline::screen_frame(&db, 1, &frame(40 * S, T + 5 * S))?;
    assert_eq!(count(&db, "SELECT count(*) FROM timeline_chunks WHERE kind='screen'"), 1, "no screen state after T_cut");
    state::cache_t_cut(&root, None);
    Ok(())
}

/// A test source standing in for `ArchiveSource` (lines embed their text).
struct Lines;
impl queue::Source for Lines {
    fn plan(&mut self, db: &Connection, item: &Item) -> Result<queue::Plan> {
        let text: String = db.query_row("SELECT title FROM embed_items WHERE id=?1", [&item.id], |r| r.get(0))?;
        Ok(queue::Plan::Embed { input: Input::text(&text), input_span: None, words_missing: false })
    }
}

/// One spoken line after T_cut gives one new vector row across both schemes: the old side writes no chunk to embed
/// (and its passes are stopped in the app), v2 writes one `embed_vectors` row. Runs today with the line item written
/// as `project_live` writes it; the full path through `control::live_tick` is the ignored test below.
#[test]
fn seam_one_line_after_t_cut_is_one_vector_row() -> Result<()> {
    let _g = lock();
    let d = tempfile::tempdir()?;
    let (root, db) = store_at(d.path())?;
    flip(&root, &db, T);
    let old_before = count(&db, "SELECT count(*) FROM chunk_embeddings");
    utterance(&db, "u1", T + 10 * S, 30 * S, "the spoken line after the cut")?;
    // The old pending set holds only the text/utterance row, which the app no longer embeds while T_cut is set.
    assert_eq!(kinds_of(&db, "u1"), vec!["text/utterance"]);
    let words = "the spoken line after the cut";
    let item = Item {
        id: embed_v2::line_id(1, "u1", 0, 30 * S), kind: Kind::LineText, session: 1, source: "mic".into(), start_ns: 30 * S,
        end_ns: Some(32 * S), start_wall_ns: T + 8 * S, end_wall_ns: Some(T + 10 * S),
        anchor: Some(json!({"session":1,"utterance":"u1","first_word":0,"end_word":6}).to_string()), title: Some(words.into()),
        presence_rule: None, words_missing: false, state: "ready".into(), embed_key: embed_v2::line_key("u1", 0, words),
    };
    item.insert(&db)?;
    queue::enqueue(&db, &item.id, T + 10 * S, queue::READY)?;
    let mut fake = FakeEmbedder::default();
    let burst = queue::run_burst(&db, &queue::Direct(&db), &mut fake, &mut Lines, &mut || T + 11 * S, true, &mut || true)?;
    assert_eq!((burst.embedded, burst.vectors_replaced), (1, 0));
    assert_eq!(count(&db, "SELECT count(*) FROM embed_vectors"), 1);
    assert_eq!(count(&db, "SELECT count(*) FROM chunk_embeddings"), old_before, "zero new old vectors");
    state::cache_t_cut(&root, None);
    Ok(())
}

/// The same through the real live path (`control::live_tick` → `project_live` + `ArchiveSource`). Needs the
/// projection and source lanes merged (stubs in this copy project nothing).
#[test]
fn seam_one_line_after_t_cut_is_one_vector_row_through_live_tick() -> Result<()> {
    let _g = lock();
    let d = tempfile::tempdir()?;
    let (root, db) = store_at(d.path())?;
    flip(&root, &db, T);
    let old_before = count(&db, "SELECT count(*) FROM chunk_embeddings");
    utterance(&db, "u1", T + 10 * S, 30 * S, "the spoken line after the cut")?;
    let mut fake = FakeEmbedder::default();
    let mut presence = embed_v2::presence::HistoryPresence::default();
    for _ in 0..3 {
        control::live_tick(&root, &queue::Direct(&db), &mut fake, &mut presence, T + 60 * S, &mut || true)?;
    }
    // Line items may wait for a batch (30 s) — force by ticking past BATCH_WAIT_NS.
    control::live_tick(&root, &queue::Direct(&db), &mut fake, &mut presence, T + 120 * S, &mut || true)?;
    assert_eq!(count(&db, "SELECT count(*) FROM embed_items WHERE kind='line_text'"), 1);
    assert_eq!(count(&db, "SELECT count(*) FROM embed_vectors v JOIN embed_items i ON i.id=v.item_id WHERE i.kind='line_text'"), 1);
    assert_eq!(count(&db, "SELECT count(*) FROM chunk_embeddings"), old_before);
    state::cache_t_cut(&root, None);
    Ok(())
}

// ---- (b) version strings ----

/// An old-scheme embedder with the real model identity (`embedding::model()`), inference-free.
struct OldFake;
impl timeline::Embedder for OldFake {
    fn model(&self) -> timeline::Model { heimdall_archive::embedding::model() }
    fn embed(&mut self, _root: &Path, c: &timeline::Chunk) -> Result<Vec<f32>> { Ok(embed_v2::unit_from_seed(c.text.as_bytes())) }
}

#[test]
fn model_version_is_one_string_in_rust_swift_and_the_stored_rows() -> Result<()> {
    let swift = include_str!("../embedding/native/Sources/EmbeddingWorker/Worker.swift");
    let line = swift.lines().find(|l| l.trim_start().starts_with("let modelVersion = \"")).expect("Worker.swift modelVersion");
    let swift_version = line.split('"').nth(1).unwrap();
    assert_eq!(swift_version.as_bytes(), heimdall_archive::embedding::MODEL_VERSION.as_bytes());
    let swift_id = swift.lines().find(|l| l.trim_start().starts_with("let modelID = \"")).unwrap().split('"').nth(1).unwrap();
    assert_eq!(swift_id, heimdall_archive::embedding::MODEL_ID);
    // A stored old row (the live pass over one final) carries the same string.
    let d = tempfile::tempdir()?;
    let (root, db) = store_at(d.path())?;
    let now = heimdall_archive::wall_ns();
    utterance(&db, "v1", now, 5 * S, "a line for the version check")?;
    let n = timeline::embed_live(&root, &mut OldFake, 10, now, &mut || true)?;
    assert!(n > 0);
    let stored: Vec<String> = db.prepare("SELECT DISTINCT model_version FROM chunk_embeddings")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    assert_eq!(stored, vec![swift_version.to_string()]);
    // And a v2 row written by the queue (the default `Embedder::model`).
    let item = Item {
        id: embed_v2::line_id(1, "v1", 0, 5 * S), kind: Kind::LineText, session: 1, source: "mic".into(), start_ns: 5 * S,
        end_ns: Some(7 * S), start_wall_ns: now, end_wall_ns: Some(now), anchor: None, title: Some("a line for the version check".into()),
        presence_rule: None, words_missing: false, state: "ready".into(), embed_key: "line:v1:0:x".into(),
    };
    item.insert(&db)?;
    queue::enqueue(&db, &item.id, now, queue::READY)?;
    queue::run_burst(&db, &queue::Direct(&db), &mut FakeEmbedder::default(), &mut Lines, &mut || now, true, &mut || true)?;
    let v2: String = db.query_row("SELECT model_version FROM embed_vectors", [], |r| r.get(0))?;
    assert_eq!(v2, swift_version);
    Ok(())
}

// ---- (c) schema and migration ----

const V2_TABLES: [&str; 8] = ["embed_items", "embed_vectors", "embed_queue", "embed_item_lines", "embed_watermark", "embed_changes", "embed_v2_state", "embed_evidence_named"];
const V2_INDEXES: [&str; 7] = ["embed_queue_due", "embed_items_open", "embed_items_time", "embed_items_key", "embed_vectors_vec", "embed_vectors_origin", "embed_item_lines_line"];
fn has(db: &Connection, kind: &str, name: &str) -> bool {
    db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type=?1 AND name=?2)", params![kind, name], |r| r.get(0)).unwrap()
}
fn schema_sql(db: &Connection) -> Vec<String> {
    db.prepare("SELECT type||' '||name||' '||coalesce(sql,'') FROM sqlite_master ORDER BY type,name").unwrap()
        .query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap()
}

#[test]
fn store_open_creates_v2_tables_on_an_empty_archive() -> Result<()> {
    let d = tempfile::tempdir()?;
    let (_, db) = store_at(d.path())?;
    for t in V2_TABLES { assert!(has(&db, "table", t), "table {t}"); }
    for i in V2_INDEXES { assert!(has(&db, "index", i), "index {i}"); }
    // The schema is idempotent: applying it again changes nothing.
    let before = schema_sql(&db);
    db.execute_batch(embed_v2::SCHEMA)?;
    assert_eq!(schema_sql(&db), before);
    Ok(())
}

#[test]
fn store_open_adds_v2_tables_to_an_existing_archive_without_touching_rows() -> Result<()> {
    let d = tempfile::tempdir()?;
    // Today's archive: every table but v2's, with rows.
    let old_root = d.path().join("old");
    {
        let db = store::open(&old_root)?;
        for i in V2_INDEXES { db.execute_batch(&format!("DROP INDEX {i}"))?; }
        for t in V2_TABLES { db.execute_batch(&format!("DROP TABLE {t}"))?; }
        db.execute("INSERT INTO vectors VALUES('v1',768,x'00112233')", [])?;
        db.execute("INSERT INTO timeline_chunks VALUES('1:text:utterance:u1',1,'text','utterance','mic',0,10,5,15,'hello','{}','h1')", [])?;
        db.execute("INSERT INTO chunk_embeddings VALUES('1:text:utterance:u1','m','v',768,'v1','h1',7)", [])?;
        db.execute("INSERT INTO utterances(session,id,wall_ms,source_id,text,words) VALUES(1,'u1',5,'mic','hello','[]')", [])?;
        db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
    }
    let new_root = d.path().join("new");
    std::fs::create_dir_all(&new_root)?;
    std::fs::copy(old_root.join(store::INDEX), new_root.join(store::INDEX))?;
    let counts = |db: &Connection| -> Vec<i64> {
        ["vectors", "timeline_chunks", "chunk_embeddings", "utterances"].iter().map(|t| count(db, &format!("SELECT count(*) FROM {t}"))).collect()
    };
    let sample = |db: &Connection| -> (String, i64, Vec<u8>, String) {
        db.query_row("SELECT c.text,e.created_wall_ns,v.data,c.content_hash FROM timeline_chunks c JOIN chunk_embeddings e ON e.chunk_id=c.id JOIN vectors v ON v.id=e.vector_id", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap()
    };
    let (before_counts, before_sample) = {
        let raw = Connection::open(new_root.join(store::INDEX))?;
        assert!(!has(&raw, "table", "embed_items"), "the fixture has no v2 tables");
        (counts(&raw), sample(&raw))
    };
    let db = store::open(&new_root)?;
    for t in V2_TABLES { assert!(has(&db, "table", t), "table {t}"); }
    for i in V2_INDEXES { assert!(has(&db, "index", i), "index {i}"); }
    assert_eq!(counts(&db), before_counts);
    assert_eq!(sample(&db), before_sample);
    // A second open (and the schema again) is a no-op.
    let schema = schema_sql(&db);
    drop(db);
    let db = store::open(&new_root)?;
    db.execute_batch(embed_v2::SCHEMA)?;
    assert_eq!(schema_sql(&db), schema);
    assert_eq!(counts(&db), before_counts);
    // v2 stays dark on it.
    assert_eq!(state::t_cut(&db)?, None);
    Ok(())
}

/// The recorder's screen states (`timeline::recording`, the video path): none starts at or after T_cut, the one
/// crossing it closes there, and `video_screen_events` keep being written.
#[test]
fn seam_recorded_screen_states_end_at_t_cut_and_events_continue() -> Result<()> {
    use heimdall_archive::timeline::{recording::{Context, Observation}, ScreenChange};
    use heimdall_archive::video;
    let _g = lock();
    let d = tempfile::tempdir()?;
    let root = d.path().to_owned();
    let db = store::open(&root)?;
    let w0 = T - 20 * S;
    flip(&root, &db, T);
    let png = |v: u8| -> Result<Vec<u8>> {
        let mut bytes = std::io::Cursor::new(vec![]);
        image::DynamicImage::ImageRgb8(image::RgbImage::from_raw(128, 72, vec![v; 128 * 72 * 3]).unwrap()).write_to(&mut bytes, image::ImageFormat::Png)?;
        Ok(bytes.into_inner())
    };
    let ctx = |app: &str| Context { app: Some(app.into()), window_title: "t".into(), window_id: Some(1) };
    let obs = |app: &str, change: ScreenChange| Observation { context: ctx(app), change };
    let w = video::Writer::open(&root.join("session-screen-fixture"))?;
    let geometry = video::Geometry { display: 1, x: 0., y: 0., width: 128, height: 72 };
    let format = video::Format { width: 128, height: 72, hvcc: vec![], parameters: vec![] };
    let id = w.begin(&geometry, &format, 0, w0, 5)?;
    w.append_screen(id, &video::Sample { host_ns: 0, end_ns: S / 5, key: true, data: png(40)? }, Some(&obs("browser", ScreenChange::VisualChange)))?;
    w.extend_screen(id, 24 * S, Some(&obs("browser", ScreenChange::Unchanged)))?;
    w.append_screen(id, &video::Sample { host_ns: 25 * S, end_ns: 26 * S, key: true, data: png(220)? }, Some(&obs("editor", ScreenChange::AppSwitch)))?;
    w.extend_screen(id, 30 * S, Some(&obs("editor", ScreenChange::Unchanged)))?;
    w.close(id)?;
    let states: Vec<(i64, i64, Value)> = db.prepare("SELECT start_ns,end_ns,details FROM timeline_chunks WHERE kind='screen' ORDER BY start_ns")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, serde_json::from_str(&r.get::<_, String>(2)?).unwrap())))?.collect::<rusqlite::Result<_>>()?;
    assert!(!states.is_empty(), "the stretch before T_cut projects as today");
    assert!(states.iter().all(|(s, e, _)| *s < (20 * S) as i64 && *e <= (20 * S) as i64), "{states:?}");
    let last = states.last().unwrap();
    assert_eq!((last.1, last.2["closed"].clone()), ((20 * S) as i64, json!(true)), "the crossing state closes at T_cut");
    let events = count(&db, &format!("SELECT count(*) FROM video_screen_events WHERE host_ns={}", 25 * S));
    assert_eq!(events, 1, "the screen event after T_cut is still recorded");
    state::cache_t_cut(&root, None);
    Ok(())
}

/// 9 Dec night pass: the deletes leave free pages inside the index and the running app holds the compactor lock, so
/// the space goes back to the disk through a `reclaim` op on the app's writer, in short jobs, pausing when asked.
#[test]
fn the_reclaim_op_gives_free_pages_back_in_short_jobs_and_pauses_when_asked() -> Result<()> {
    let _g = lock();
    let d = tempfile::tempdir()?;
    let (root, db) = store_at(d.path())?;
    let w = queue::Direct(&db);
    assert_eq!(count(&db, "PRAGMA auto_vacuum"), 2, "the index is incremental");
    db.execute_batch("CREATE TABLE scratch(b BLOB)")?;
    for _ in 0..800 { db.execute("INSERT INTO scratch VALUES (zeroblob(8192))", [])?; }
    db.execute_batch("DROP TABLE scratch")?;
    let free = count(&db, "PRAGMA freelist_count");
    assert!(free > store::RECLAIM_PAGES as i64, "more free pages than one job frees: {free}");
    let rows = count(&db, "SELECT count(*) FROM sqlite_master");
    let op = |id: &str| control::Op { id: id.into(), name: "reclaim".into(), ..Default::default() };
    // Asked to stop after one job: it pauses with one job's pages freed.
    let mut jobs = 0;
    let v = control::run_op(&root, &w, None, &op("r-1"), &mut || { jobs += 1; jobs <= 1 }, &mut |_| unreachable!())?;
    assert_eq!(v["state"], "running");
    assert_eq!(v["stats"]["pages_freed"], store::RECLAIM_PAGES as u64);
    // The same id resumes and finishes; every free page is gone and nothing else changed.
    let v = control::run_op(&root, &w, None, &op("r-1"), &mut || true, &mut |_| unreachable!())?;
    assert_eq!(v["state"], "done");
    assert_eq!(v["stats"]["pages_freed"], free as u64);
    assert_eq!(v["stats"]["free_pages_left"], 0);
    assert_eq!(v["stats"]["bytes_freed"], (free * count(&db, "PRAGMA page_size")) as u64);
    assert_eq!(count(&db, "PRAGMA freelist_count"), 0);
    assert_eq!(count(&db, "SELECT count(*) FROM sqlite_master"), rows);
    // A file not in incremental mode frees nothing: the op fails instead of calling that done.
    let d2 = tempfile::tempdir()?;
    let plain = d2.path().join("archive");
    std::fs::create_dir_all(&plain)?;
    {
        let c = Connection::open(plain.join("heimdall.sqlite"))?;
        c.execute_batch("PRAGMA auto_vacuum=0; CREATE TABLE scratch(b BLOB);")?;
        for _ in 0..100 { c.execute("INSERT INTO scratch VALUES (zeroblob(8192))", [])?; }
        c.execute_batch("DROP TABLE scratch")?;
    }
    let pdb = store::open(&plain)?;
    assert_ne!(count(&pdb, "PRAGMA auto_vacuum"), 2, "opening does not convert an old file");
    let v = control::run_op(&plain, &queue::Direct(&pdb), None, &op("r-2"), &mut || true, &mut |_| unreachable!())?;
    assert_eq!(v["state"], "failed", "{v}");
    Ok(())
}
