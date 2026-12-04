//! Loki's diversion (Heimdall's private mode, the app's docs/personal/loki.md). While Loki is on air, the records of
//! The user's words and Loki's own (`private_source`: his microphones, his phone, typed lines, Loki's speech and switch)
//! that may carry words and are bound for the main store go to Loki's own store instead (`divert`), before they are
//! queued here and before the app's log hook sees them. Everything else keeps going to the main store: the raw signal
//! (audio, screen, input, camera), the word-free records (`stays_in_main`: capture gaps, VAD, speaker probabilities,
//! health), and the records of other sources: screen text, app audio, a call's guests, Heimdall's tasks and notices.
//! Nothing is sealed: each session reads its own archive by default and the other one when asked (the app's
//! `loki::archive`).
use crate::Record;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

/// What takes a diverted record: the private store's writer (`records::Writer::event_quiet`).
pub type Sink = Arc<dyn Fn(Record) + Send + Sync>;

/// The stores being diverted now: their root, and where their records go. One per data folder (tests run several).
static DIVERSION: RwLock<Vec<(PathBuf, Sink)>> = RwLock::new(Vec::new());

fn key(root: &Path) -> PathBuf { root.canonicalize().unwrap_or_else(|_| root.to_path_buf()) }

/// While Loki is on air: every word-bearing record bound for the store at `main` goes to `sink` instead.
pub fn divert(main: &Path, sink: Sink) {
    let main = key(main);
    let mut all = DIVERSION.write().unwrap_or_else(|e| e.into_inner());
    all.retain(|(m, _)| *m != main);
    all.push((main, sink));
}

/// Back to Heimdall: records go to the store at `main` again.
pub fn undivert(main: &Path) {
    let main = key(main);
    DIVERSION.write().unwrap_or_else(|e| e.into_inner()).retain(|(m, _)| *m != main);
}

/// Whether writes bound for the store at `root` are diverted now (the app's transcript index asks before it writes).
pub fn diverts(root: &Path) -> bool {
    let all = DIVERSION.read().unwrap_or_else(|e| e.into_inner());
    if all.is_empty() { return false }
    let root = key(root);
    all.iter().any(|(m, _)| *m == root)
}

/// Whether any store is being diverted now (the app has one data folder; Loki is on air).
pub fn diverting() -> bool {
    !DIVERSION.read().unwrap_or_else(|e| e.into_inner()).is_empty()
}

/// Sources whose words are the user's or Loki's though their id does not say so (Heimdall's own audio while Loki is on air
/// is Loki's speech heard back): the app adds them as capture reports them (`mark_private`).
static PRIVATE: RwLock<Vec<String>> = RwLock::new(Vec::new());

/// The source `id` carries the user's or Loki's words (the app's own audio): diverted like his microphones.
pub fn mark_private(id: &str) {
    let mut all = PRIVATE.write().unwrap_or_else(|e| e.into_inner());
    if !all.iter().any(|s| s == id) { all.push(id.to_owned()); while all.len() > 64 { all.remove(0); } }
}

/// Whether records of `source` follow Loki while he is on air: the user's microphones (`mic:`) and phone (`phone:`), his
/// typed lines, Loki's own (`loki`), and the sources marked private. Not app audio and calls (`process:`), screen text,
/// Heimdall's agent, tasks and notices.
pub fn private_source(source: &str) -> bool {
    source.starts_with("mic:") || source.starts_with("phone:") || matches!(source, "typed" | "loki") || source.starts_with("loki:")
        || PRIVATE.read().unwrap_or_else(|e| e.into_inner()).iter().any(|s| s == source)
}

/// Records with no words in them, which stay in the main store while Loki is on air: capture and health, VAD (the
/// `model_output` of silero, which also feeds `audio_activity`), speaker probabilities. Anything else, including any
/// kind added later, is diverted: an unknown record is treated as one that may carry words.
pub fn stays_in_main(record: &Record) -> bool {
    const WORD_FREE: &[&str] = &["capture_gap", "capture_discontinuity", "capture_stalled", "gap", "source_removed", "source_readded", "health",
        "listening_changed", "listening_ready", "archive_stopped", "relaunched", "diagnostic_drops", "speaker_probabilities", "speaker_embeddings",
        "screen_state", "video_gap", "input_gap", "gaze_gap"];
    WORD_FREE.contains(&record.kind.as_str()) || (record.kind == "model_output" && record.payload["model"] == "silero")
}

/// The archive's front door: true when `record` (bound for the store at `root`) was handed to the private side and
/// must not be written here.
pub(crate) fn diverted(root: &Path, record: &Record) -> bool {
    let sink = {
        let all = DIVERSION.read().unwrap_or_else(|e| e.into_inner());
        if all.is_empty() || stays_in_main(record) || !private_source(&record.source) { return false }
        let root = key(root);
        let Some((_, sink)) = all.iter().find(|(m, _)| *m == root) else { return false };
        sink.clone()
    };
    sink(record.clone());
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_and_word_bearing_kinds_are_diverted_word_free_ones_stay() {
        let r = |kind: &str, payload: serde_json::Value| Record { kind: kind.into(), source: "mic".into(), utterance_ids: vec![], host_ns: 1, wall_ns: 1, payload };
        assert!(stays_in_main(&r("capture_gap", serde_json::json!({}))));
        assert!(stays_in_main(&r("model_output", serde_json::json!({"model":"silero"}))));
        assert!(!stays_in_main(&r("model_output", serde_json::json!({"model":"parakeet","text":"hi"}))));
        assert!(!stays_in_main(&r("listen_event", serde_json::json!({"text":"hi"}))));
        assert!(!stays_in_main(&r("a_kind_added_next_year", serde_json::json!({}))));
    }

    /// Re-review 24 Nov (item 5): only records of the user's words and Loki's own go to Loki's store; screen text, a call's
    /// guests, app audio and Heimdall's task and notice records stay in the main one.
    #[test]
    fn only_owners_and_lokis_records_are_diverted() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("archive");
        let got: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        let g = got.clone();
        divert(&root, Arc::new(move |r: Record| g.lock().unwrap().push(r.source.clone())));
        let r = |kind: &str, source: &str| Record { kind: kind.into(), source: source.into(), utterance_ids: vec![], host_ns: 1, wall_ns: 1, payload: serde_json::json!({"text":"PLUM"}) };
        mark_private("process:4242:1:1");
        for (kind, source) in [("listen_event", "mic:built-in:1"), ("listen_event", "phone:airpods:7"), ("send_decision", "typed"), ("speak_back", "loki"),
            ("mode_switch", "loki"), ("listen_event", "process:4242:1:1")] {
            assert!(diverted(&root, &r(kind, source)), "{kind} from {source} goes to Loki");
        }
        for (kind, source) in [("listen_event", "process:77:1:1"), ("screen_text", "screen:1"), ("speaker_turn", "process:88:2:1"), ("agent_task", "agent:pi"),
            ("agent_notice", "agent"), ("task_result", "t3"), ("capture_gap", "mic:built-in:1")] {
            assert!(!diverted(&root, &r(kind, source)), "{kind} from {source} stays in the main store");
        }
        assert_eq!(got.lock().unwrap().len(), 6);
        undivert(&root);
    }

    /// Review 23 Nov (notes): the sealing is gone; a store made before it, or one that still has its old
    /// `private_spans` table, reads as any other (no reader names the table).
    #[test]
    fn a_store_with_or_without_the_old_spans_table_searches_alike() {
        for old_table in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("archive");
            let db = crate::store::open(&root).unwrap();
            if old_table { db.execute_batch("CREATE TABLE private_spans(id INTEGER PRIMARY KEY, start_wall_ns INTEGER NOT NULL, end_wall_ns INTEGER, ended_by TEXT); INSERT INTO private_spans(start_wall_ns) VALUES(0);").unwrap() }
            let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='private_spans')", [], |r| r.get(0)).unwrap();
            assert_eq!(exists, old_table, "a new store has no spans table");
            db.execute("INSERT INTO timeline_chunks VALUES('c1',1,'text','utterance','mic',0,1,10,20,'the plan','{}','hash')", []).unwrap();
            let hits = crate::timeline::search(&db, &crate::timeline::Search { text: Some("plan".into()), ..Default::default() }).unwrap();
            assert_eq!(hits.len(), 1, "an open span seals nothing now (old table: {old_table})");
        }
    }
}
