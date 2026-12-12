//! ---- night1206 relay ---- Relay threads Heimdall has replaced (bug note 2026-12-06T13-26-58, point 1).
//!
//! On 6 Dec a public-edition relay on OpenCode with a local model was slower than Heimdall's start check; Heimdall
//! started a new relay thread, and when the old thread finally called a tool it was refused as "another thread". The
//! model told its user "relay is broken". Heimdall now remembers the threads that held the grant before
//! (`emergency/retired.json`, written whenever the grant moves to another thread, `record_move`), so a call from one
//! of them is told the truth: it was replaced, and should stop. A thread that becomes the relay again leaves the list.
use serde_json::{json, Value};
use std::path::Path;

/// The replaced relay threads, newest last: `{"threads": [{"thread", "at_ms"}]}`.
pub const FILE: &str = "emergency/retired.json";
/// How many replaced threads are remembered.
const KEEP: usize = 16;

/// The answer to a call from a relay thread Heimdall has replaced.
pub const SUPERSEDED: &str = "Refused: this thread was Heimdall's relay, but Heimdall has since moved the relay to a newer T3 thread, which now acts for it. This is expected, not a fault, and Heimdall is not broken: stop here, make no more Heimdall tool calls in this thread, and do not report the relay as broken. End your turn with one short line saying this thread was replaced.";

fn read(data: &Path) -> Vec<Value> {
    std::fs::read_to_string(data.join(FILE)).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v["threads"].as_array().cloned()).unwrap_or_default()
}
fn write(data: &Path, threads: Vec<Value>) {
    let _ = crate::approvals::rewrite_json(&data.join(FILE), |_| json!({"threads": threads}));
}
fn real(thread: &str) -> bool { !thread.is_empty() && thread != crate::mcp::PENDING }

/// The grant moves from `old` to `new` (either may be absent or `pending`): `old` is remembered as replaced, and `new`
/// is the relay again, so it leaves the list. Best effort: a failure to write never stops the move.
pub fn record_move(data: &Path, old: Option<&str>, new: &str, now_ms: u64) {
    let mut threads = read(data);
    let before = threads.len();
    if real(new) { threads.retain(|t| t["thread"] != new); }
    let mut changed = threads.len() != before;
    if let Some(old) = old.filter(|o| real(o) && *o != new) {
        threads.retain(|t| t["thread"] != old);
        threads.push(json!({"thread": old, "at_ms": now_ms}));
        changed = true;
    }
    if threads.len() > KEEP { threads.drain(..threads.len() - KEEP); }
    if changed { write(data, threads); }
}

/// Whether `thread` held the relay's grant before and was replaced.
pub fn is_retired(data: &Path, thread: &str) -> bool {
    real(thread) && read(data).iter().any(|t| t["thread"] == thread)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_replaced_thread_is_remembered_until_it_is_the_relay_again() {
        let d = tempfile::tempdir().unwrap();
        // The first grant: nothing was replaced.
        record_move(d.path(), None, "pending", 1);
        record_move(d.path(), Some("pending"), "t-a", 2);
        assert!(!is_retired(d.path(), "t-a") && !d.path().join(FILE).exists());
        // A new launch: the grant goes to `pending`, then to the new thread; t-a was replaced.
        record_move(d.path(), Some("t-a"), "pending", 3);
        record_move(d.path(), Some("pending"), "t-b", 4);
        assert!(is_retired(d.path(), "t-a") && !is_retired(d.path(), "t-b") && !is_retired(d.path(), "pending"));
        // The same thread re-issued: nothing changes.
        record_move(d.path(), Some("t-b"), "t-b", 5);
        assert!(!is_retired(d.path(), "t-b"));
        // The launch failed and t-a is the relay again: it leaves the list, t-b joins it.
        record_move(d.path(), Some("t-b"), "t-a", 6);
        assert!(!is_retired(d.path(), "t-a") && is_retired(d.path(), "t-b"));
        // Only the newest are kept.
        for i in 0..40 { record_move(d.path(), Some(&format!("t-{i}")), &format!("t-{}", i + 1), 10 + i as u64); }
        assert!(read(d.path()).len() <= KEEP && is_retired(d.path(), "t-39") && !is_retired(d.path(), "t-0"));
    }

    #[test]
    fn the_refusal_says_what_happened_and_what_to_do() {
        for part in ["was Heimdall's relay", "newer T3 thread", "not a fault", "stop here", "do not report the relay as broken"] {
            assert!(SUPERSEDED.contains(part), "{part}");
        }
    }
}
