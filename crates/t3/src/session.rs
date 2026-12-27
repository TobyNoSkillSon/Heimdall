//! ---- islands1204 ---- What a task's Claude session is really doing, from T3's own provider event log.
//!
//! Toby, 4 Dec 19:17: "We should never have islands disappearing, or tasks not notifying you when they finish."
//! The Konin task (mcp:ac208002, 4 Dec) was closed twice while it worked. Its Claude session ran background readers;
//! when the last two finished a moment apart, the Claude Agent SDK answered the first notification with a `result`
//! ("One reader, batch 4, is still running.") and at once began another turn for the second one. T3 ended its run
//! about ten seconds after that `result` and opened none for the turn that followed, so T3 showed the thread
//! completed with nothing pending while the agent kept working. Heimdall delivered the progress line as the task's
//! result, archived the thread (which closes the session: `query.close` 30 s later), and the island left a minute
//! after; the turn's real end (the shortlist checked, at 19:06 the report written) was cut off or never told.
//!
//! T3 writes every SDK message of a Claude thread to `<T3 data>/logs/provider/events.<thread>.log`, one line each:
//! `[<time>] NTIVE: {"provider":"claudeAgent",…,"event":{"direction":…,"payload":{…}}}`. Read-only, the tail only.
//! Its last turn-level event says whether the session is mid-turn: anything after the last `result` (the SDK's
//! `init`, a `status` of "requesting", an assistant message, a tool result) is a turn T3 may not show; `query.close`
//! ends the session. The SDK's own `background_tasks_changed` lists the background work it still holds.
//! A thread without such a log (another provider, a test's fake T3) reads `None`, and Heimdall decides as before.
use serde_json::Value;
use std::path::{Path, PathBuf};

/// How much of a log's end is read: one turn's events are a few kilobytes; a long one with sub-agents a few hundred.
pub const TAIL_BYTES: u64 = 4 * 1024 * 1024;
/// A turn with no event for this long is not counted as live: a session that died without `query.close` (T3 or the
/// provider crashed) must not hold a task open for good. A long foreground command writes nothing while it runs;
/// T3 then shows its run active anyway, so this bound only matters for the turns T3 does not show.
pub const LIVE_MS: u64 = 20 * 60 * 1000;

/// One Claude session as its event log shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Session {
    /// A turn is under way: something came after the last `result` (or a prompt went in and no `result` yet).
    pub busy: bool,
    /// The background sub-agents the SDK last listed as still running (`background_tasks_changed`, `local_agent`).
    /// Background commands (`local_bash`: preview servers, waiters, monitors) are not counted: T3 and Heimdall's own
    /// record follow them (`BACKGROUND_HOLD_MS`), and a server left running must not hold a finished task's result.
    pub background: usize,
    /// The session was closed (`query.close`) after its last event of work.
    pub closed: bool,
    /// The time of the log's last line of any kind (ms since the epoch).
    pub last_ms: u64,
    /// The last `result`'s time and its text (the turn's final words as the SDK gave them).
    pub result: Option<(u64, String)>,
    /// When the current turn began (the first event after the last `result`), while `busy`.
    pub busy_since: Option<u64>,
    /// When the session was closed while a turn was under way, if nothing started and no `result` came since: T3 closes a Claude session about 30 s after it ends the run, so a turn it opened no run for is cut off
    /// there (the Konin task at 17:09:41 and 19:06:48; the archive was not the cause). Heimdall resumes such a task.
    pub cut: Option<u64>,
}

impl Session {
    /// Whether the session still does work T3 may not show: a turn under way or background tasks the SDK holds,
    /// not closed, and heard from within `LIVE_MS`.
    pub fn live(&self, now_ms: u64) -> bool {
        !self.closed && (self.busy || self.background > 0) && now_ms.saturating_sub(self.last_ms) < LIVE_MS
    }
    /// The SDK's final words of a turn that ended after `after_ms` (a run T3 already called finished), when they say
    /// something: the reply T3 never recorded.
    pub fn result_after(&self, after_ms: u64) -> Option<&str> {
        self.result.as_ref().filter(|(at, text)| *at > after_ms && !text.trim().is_empty()).map(|(_, t)| t.as_str())
    }
}

/// The provider event log of `thread` under T3's data folder (`<home>/.t3/userdata`), when there is one. T3 names it
/// after the thread id with each `:` and `%` made `-` (`mcp:ac20…` → `events.mcp-ac20….log`; a delegated thread's
/// `thread:delegated-task-command%3Amcp%3A…` → `events.thread-delegated-task-command-3amcp-3a….log`), lowercased.
pub fn log_path(t3_data: &Path, thread: &str) -> Option<PathBuf> {
    let dir = t3_data.join("logs/provider");
    let plain = thread.replace([':', '%'], "-");
    let lower = plain.to_lowercase();
    [plain, lower].into_iter().map(|n| dir.join(format!("events.{n}.log"))).find(|p| p.is_file())
}

/// Reads the tail of `thread`'s log. None: no log (not a Claude thread T3 logged), or it could not be read.
pub fn read(t3_data: &Path, thread: &str) -> Option<Session> {
    use std::io::{Read, Seek, SeekFrom};
    let path = log_path(t3_data, thread)?;
    let mut f = std::fs::File::open(&path).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(TAIL_BYTES);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::with_capacity((len - start) as usize);
    f.read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    // A tail that starts mid-line: its first, partial line is skipped.
    let body = if start > 0 { text.split_once('\n').map_or("", |(_, rest)| rest) } else { &text };
    Some(parse(body))
}

/// The time at the start of a log line (`[2026-12-04T18:05:44.769Z] …`), in ms since the epoch.
fn line_ms(line: &str) -> Option<u64> {
    let stamp = line.strip_prefix('[')?.split(']').next()?;
    chrono::DateTime::parse_from_rfc3339(stamp).ok().map(|t| t.timestamp_millis().max(0) as u64)
}

/// The session's state from its log lines, oldest first.
pub fn parse(log: &str) -> Session {
    let mut s = Session::default();
    for line in log.lines() {
        let Some(at) = line_ms(line) else { continue };
        s.last_ms = s.last_ms.max(at);
        // Most lines are streamed deltas: no turn-level meaning, not parsed.
        if line.contains("\"type\":\"stream_event\"") {
            continue;
        }
        let Some(json) = line.find(": {").map(|i| &line[i + 2..]) else { continue };
        let Ok(v) = serde_json::from_str::<Value>(json) else { continue };
        let ev = &v["event"];
        let p = &ev["payload"];
        let incoming = ev["direction"] == "incoming";
        let kind = p["type"].as_str().unwrap_or("");
        // A sub-agent's own messages belong to its tool call, not to the parent's turn.
        let sub = p["parent_tool_use_id"].is_string();
        let start = |s: &mut Session| {
            if !s.busy {
                s.busy = true;
                s.busy_since = Some(at);
            }
            s.closed = false;
            s.cut = None;
        };
        match (incoming, kind) {
            (false, "query.close") => {
                if s.busy {
                    s.cut = Some(at);
                }
                s.busy = false;
                s.busy_since = None;
                s.closed = true;
                s.background = 0;
            }
            (false, "prompt.offer") => start(&mut s),
            (true, "result") => {
                s.busy = false;
                s.busy_since = None;
                // A result written just after the close: the turn had ended, nothing was cut.
                s.cut = None;
                let text = p["result"].as_str().unwrap_or("").to_owned();
                // The SDK's empty `result` right after an `init` (seen between two turns) is no final word.
                if !text.trim().is_empty() {
                    s.result = Some((at, text));
                }
            }
            (true, "system") => match p["subtype"].as_str().unwrap_or("") {
                "init" => start(&mut s),
                "status" if p["status"] == "requesting" => start(&mut s),
                "background_tasks_changed" => {
                    let tasks = p["tasks"].as_array().map(Vec::as_slice).unwrap_or_default();
                    s.background = tasks.iter().filter(|t| t["task_type"].as_str().is_none_or(|k| k == "local_agent")).count();
                }
                _ => {}
            },
            (true, "assistant" | "user") if !sub => start(&mut s),
            _ => {}
        }
    }
    s
}
// ---- end islands1204 ----

#[cfg(test)]
mod tests {
    use super::*;
    fn line(at: &str, dir: &str, payload: &str) -> String {
        format!("[{at}] NTIVE: {{\"provider\":\"claudeAgent\",\"kind\":\"protocol\",\"event\":{{\"direction\":\"{dir}\",\"stage\":\"decoded\",\"payload\":{payload}}}}}\n")
    }
    /// The Konin task's log at 19:05–19:06 local, 4 Dec: the `result` "Waiting on the last one", then the SDK's next
    /// turn (init, requesting, a command, the agent's words) with no `result` yet. T3 showed it completed.
    fn konin_tail() -> String {
        [
            line("2026-12-04T18:05:43.661Z", "incoming", r#"{"type":"system","subtype":"background_tasks_changed","tasks":[]}"#),
            line("2026-12-04T18:05:44.764Z", "incoming", r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Three of the four label batches are done. Waiting on the last one."}]},"parent_tool_use_id":null}"#),
            line("2026-12-04T18:05:44.769Z", "incoming", r#"{"type":"result","subtype":"success","result":"Three of the four label batches are done. Waiting on the last one."}"#),
            line("2026-12-04T18:05:44.776Z", "incoming", r#"{"type":"system","subtype":"init"}"#),
            line("2026-12-04T18:05:44.777Z", "incoming", r#"{"type":"system","subtype":"status","status":"requesting"}"#),
            line("2026-12-04T18:05:53.434Z", "incoming", r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash"}]},"parent_tool_use_id":null}"#),
            line("2026-12-04T18:06:06.910Z", "incoming", r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Then writing the report spec."}]},"parent_tool_use_id":null}"#),
        ]
        .concat()
    }
    fn ms(at: &str) -> u64 { line_ms(&format!("[{at}]")).unwrap() }
    fn log_closed(log: &str) -> String { format!("{log}{}", line("2026-12-04T16:01:19.202Z", "outgoing", r#"{"type":"query.close"}"#)) }

    /// Islands1204: the turn after a `result` is a live turn, whatever T3 shows; its later `result` is the reply.
    #[test]
    fn a_turn_after_the_last_result_is_live() {
        let s = parse(&konin_tail());
        assert!(s.busy && !s.closed, "{s:?}");
        assert_eq!(s.busy_since, Some(ms("2026-12-04T18:05:44.776Z")));
        assert!(s.live(ms("2026-12-04T18:06:17.477Z")), "live when T3 ended its run");
        assert!(!s.live(ms("2026-12-04T18:06:06.910Z") + LIVE_MS), "not for good");
        // The turn ends with its own result: no longer live, and its words are the reply T3 never recorded.
        let done = konin_tail() + &line("2026-12-04T18:06:50.000Z", "incoming", r#"{"type":"result","subtype":"success","result":"The report is at reports/konin-2026-12-04.html."}"#);
        let s = parse(&done);
        assert!(!s.busy && !s.live(ms("2026-12-04T18:06:51Z")), "{s:?}");
        assert_eq!(s.result_after(ms("2026-12-04T18:06:17.477Z")), Some("The report is at reports/konin-2026-12-04.html."));
        assert_eq!(s.result_after(ms("2026-12-04T18:07:00Z")), None);
    }

    /// A genuine final: the `result`, then only Heimdall's archive closing the session. Not live, nothing after it.
    #[test]
    fn a_final_result_then_close_is_not_live() {
        let log = [
            line("2026-12-04T16:00:43.602Z", "incoming", r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"OK"}]},"parent_tool_use_id":null}"#),
            line("2026-12-04T16:00:48.422Z", "incoming", r#"{"type":"result","subtype":"success","result":"I found 384 job offers."}"#),
        ]
        .concat();
        let s = parse(&log);
        assert!(!s.busy && !s.live(ms("2026-12-04T16:00:49Z")), "{s:?}");
        let s = parse(&log_closed(&log));
        assert!(s.closed && !s.live(ms("2026-12-04T16:01:20Z")));
        assert_eq!(parse(&log_closed(&log)).cut, None, "a close after the final result cuts nothing");
        // A turn cut off by the close is not live, and it says when it was cut.
        let cut = konin_tail() + &line("2026-12-04T18:06:48.223Z", "outgoing", r#"{"type":"query.close"}"#);
        let s = parse(&cut);
        assert!(!s.live(ms("2026-12-04T18:06:49Z")) && s.cut == Some(ms("2026-12-04T18:06:48.223Z")), "{s:?}");
        // A result logged just after the close: nothing was cut.
        let late = konin_tail() + &line("2026-12-04T18:06:48.223Z", "outgoing", r#"{"type":"query.close"}"#)
            + &line("2026-12-04T18:06:48.300Z", "incoming", r#"{"type":"result","subtype":"success","result":"Done."}"#);
        assert_eq!(parse(&late).cut, None);
        // Background commands alone (a waiter, a server) are no cut and no live work.
        let waiter = [
            line("2026-12-04T10:00:00Z", "incoming", r#"{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"b1","task_type":"local_bash","description":"wait for the phone"}]}"#),
            line("2026-12-04T10:00:05Z", "incoming", r#"{"type":"result","subtype":"success","result":"Switch Developer Mode on."}"#),
            line("2026-12-04T10:00:35Z", "outgoing", r#"{"type":"query.close"}"#),
        ].concat();
        let s = parse(&waiter);
        assert!(s.cut.is_none() && s.background == 0 && !s.live(ms("2026-12-04T10:00:06Z")), "{s:?}");
        // Resumed: a new prompt clears it.
        let resumed = cut + &line("2026-12-04T18:07:30.000Z", "outgoing", r#"{"type":"prompt.offer"}"#);
        assert_eq!(parse(&resumed).cut, None);
    }

    /// Background work the SDK still lists keeps the session live after its turn ended; sub-agent messages are not
    /// the parent's turn; the empty `result` between turns is no final word.
    #[test]
    fn background_tasks_and_sub_agents() {
        let log = [
            line("2026-12-04T16:05:32.000Z", "incoming", r#"{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"a1","task_type":"local_agent","description":"Read Konin batch 04"},{"task_id":"b1","task_type":"local_bash","description":"preview server"}]}"#),
            line("2026-12-04T16:06:21.965Z", "incoming", r#"{"type":"result","subtype":"success","result":"The readers are still working."}"#),
            line("2026-12-04T16:06:30.000Z", "incoming", r#"{"type":"assistant","message":{"content":[{"type":"text","text":"reading"}]},"parent_tool_use_id":"toolu_1"}"#),
        ]
        .concat();
        let s = parse(&log);
        assert!(!s.busy && s.background == 1 && s.live(ms("2026-12-04T16:07:00Z")), "{s:?}");
        let s = parse(&(log.clone() + &line("2026-12-04T16:08:00.000Z", "incoming", r#"{"type":"system","subtype":"init"}"#)
            + &line("2026-12-04T16:08:00.010Z", "incoming", r#"{"type":"result","subtype":"success","result":""}"#)));
        assert_eq!(s.result.as_ref().map(|r| r.1.as_str()), Some("The readers are still working."));
    }

    /// The log's name for a plain and a delegated thread; no log reads None.
    #[test]
    fn the_log_is_found_by_thread_id() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("logs/provider");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("events.mcp-ac208002-1162.log"), konin_tail()).unwrap();
        std::fs::write(logs.join("events.thread-delegated-task-command-3amcp-3abf58-3adel-a77.log"), "").unwrap();
        assert!(read(dir.path(), "mcp:ac208002-1162").is_some_and(|s| s.busy));
        assert!(log_path(dir.path(), "thread:delegated-task-command%3Amcp%3Abf58%3Adel-a77").is_some());
        assert!(read(dir.path(), "mcp:gone").is_none());
    }
}
