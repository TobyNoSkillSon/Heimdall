//! ---- t3native ---- What tells the relay-only journal (crates/journal) to read a T3 thread now: a send, launch or fork
//! into it (`hook::t3_sent`: read now and every few seconds while its run goes), a run that ended (`hook::t3_run_ended`)
//! and a send T3 refused (`hook::error`). Called on every path Heimdall's T3 calls take: the agent's and the crew's
//! (`orchestrator::t3_call`), the relay's own (`app::emergency::T3Cover`) and the harness engine's moves. The reading of a
//! call (`of`) is plain code every build tests; only `fire` and `refused` reach the journal, and only under `relay-only`.
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// Heimdall sent into the thread: a run starts.
    Sent,
    /// A run on the thread ended.
    Ended,
}

/// What a finished T3 call means for the journal, and the thread it names.
pub fn of<'a>(name: &str, args: &'a Value, result: &'a Value) -> Option<(Trigger, &'a str)> {
    let thread = || result["threadId"].as_str().or_else(|| args["threadId"].as_str());
    match name {
        "t3_thread_send" | "t3_thread_launch" | "t3_thread_fork" => thread().map(|t| (Trigger::Sent, t)),
        "t3_thread_wait" if ended(result) => args["threadId"].as_str().map(|t| (Trigger::Ended, t)),
        _ => None,
    }
}

/// A wait's answer names a run that is over (not timed out, not still going).
pub fn ended(result: &Value) -> bool {
    result["timedOut"] != true
        && result["status"].as_str().is_some_and(|s| !matches!(s, "running" | "preparing" | "queued" | "starting" | ""))
}

/// Tells the journal what the call means (nothing without `relay-only`).
pub fn fire(name: &str, args: &Value, result: &Value) {
    #[cfg(feature = "relay-only")]
    match of(name, args, result) {
        Some((Trigger::Sent, t)) => heimdall_journal::hook::t3_sent(t),
        Some((Trigger::Ended, t)) => heimdall_journal::hook::t3_run_ended(t),
        None => {}
    }
    #[cfg(not(feature = "relay-only"))]
    let _ = (name, args, result);
}

/// A send or launch T3 refused, kept beside the conversation (nothing without `relay-only`).
pub fn refused(name: &str, message: &str) {
    #[cfg(feature = "relay-only")]
    if matches!(name, "t3_thread_send" | "t3_thread_launch" | "t3_thread_fork") {
        heimdall_journal::hook::error(name, message);
    }
    #[cfg(not(feature = "relay-only"))]
    let _ = (name, message);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sends_launches_and_finished_waits_trigger_and_nothing_else_does() {
        let a = json!({"threadId": "t1"});
        assert_eq!(of("t3_thread_send", &a, &json!({"runId": "r"})), Some((Trigger::Sent, "t1")));
        // A launch's thread is in its answer.
        assert_eq!(of("t3_thread_launch", &json!({}), &json!({"threadId": "new"})), Some((Trigger::Sent, "new")));
        assert_eq!(of("t3_thread_wait", &a, &json!({"status": "completed"})), Some((Trigger::Ended, "t1")));
        assert_eq!(of("t3_thread_wait", &a, &json!({"status": "failed"})), Some((Trigger::Ended, "t1")));
        assert_eq!(of("t3_thread_wait", &a, &json!({"status": "running"})), None);
        assert_eq!(of("t3_thread_wait", &a, &json!({"timedOut": true, "status": "completed"})), None);
        assert_eq!(of("t3_thread_read", &a, &json!({})), None);
        assert_eq!(of("t3_thread_send", &json!({}), &json!({})), None, "no thread named: nothing to read");
    }
}
