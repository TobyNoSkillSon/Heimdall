//! The thread tools the agent calls directly, under T3's own names (`t3_thread_list`, `t3_thread_read`), and the
//! compact form of T3 results that pass through `t3_call`. "spawning and managing T3 code threads, it
//! should take you like maximum one tool call … responses from them should be easy". A read defaults to the latest
//! messages in full; runs and thread settings only with `details`.
use super::workers::Workers;
use crate::text;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

/// A read's result budget (`orchestrator::RESULT_BYTES`): whole messages up to it, newest first.
const BUDGET: usize = crate::orchestrator::RESULT_BYTES;
/// Characters per T3 read page.
const PAGE_CHARS: u64 = 4000;
/// Characters of an activity item's first line in `view: activity`.
const ACTIVITY_CHARS: usize = 160;
/// Characters of one message in a `t3_thread_read` and of one reply in `crew_status` (MCP audit (i): short results
/// by default, the rest on request).
pub(crate) const MESSAGE_CHARS: usize = 4000;
/// `t3_thread_list`'s rows when no limit is given, and its most.
const LIST_DEFAULT: usize = 10;
const LIST_MAX: usize = 50;
pub(crate) const ACTIVE: [&str; 5] = ["preparing", "queued", "starting", "running", "waiting"];

/// The questions and approvals T3 counts on a thread (a list row or read shell) that can still wait on Toby. A question
/// or an approval holds a live run; once the run has ended, `pendingRequestCount` is a leftover: an approval Heimdall's
/// permission hook answered stays "pending" in T3 until the provider session closes, sometimes hours later (bug notes
/// 2026-11-02T14-56-51, 16-05-08, 16-19-09). So a finished thread never reads as waiting.
pub fn live_requests(t: &Value) -> u64 {
    if ACTIVE.contains(&t["status"].as_str().unwrap_or("")) { t["pendingRequestCount"].as_u64().unwrap_or(0) } else { 0 }
}
// ---- bug notes 2026-11-21T20-08-01, 2026-11-20T18-17-04, 2026-11-20T17-56-51: its own work is no wait on Toby ----
/// Whether T3's "waiting" is the thread's own business, not a wait on Toby. T3 Code 0.1.11 says "waiting" in two cases
/// only (its `threadStatus` and `writeFinalRunEvents`): no run is active and background work holds completion (sub-agents,
/// delegated tasks, an awaited command), or the active run is a finished turn still being finalised. A question or
/// approval never sets it: that is a pending runtime request, counted in `pendingRequestCount` (live read, 22 Nov: the
/// Heimdall app thread, latest run completed, five delegated lanes pending, no request, "waiting"). So with no request
/// counted it is no wait. Only where T3 reports its background work (`pendingBackgroundTasks`, also empty): older rows
/// keep the older rule.
pub fn waits_on_own_work(t: &Value) -> bool {
    t["status"] == "waiting" && t["pendingRequestCount"].as_u64().unwrap_or(0) == 0 && t["pendingBackgroundTasks"].is_array()
}
/// A thread (`t3_thread_read` shell or `t3_thread_list` row) that waits only on its own business gets the status
/// Heimdall's readers were written for; T3's own word stays in `t3Status`. A read shell with no active run: its latest
/// run's state, "completed" (a finished turn whose own work still runs: `Workers` holds it, the island stays running,
/// `task_status` says what it waits on). With an active run (being finalised): "running", so nothing reports it early.
/// A list row says nothing of requests (a background sub-agent can still ask), so it reads "running" without a count
/// (`count_unknown`) and whoever must know reads the shell or the cards.
pub fn settle_own_work(t: &mut Value, runs: &[Value]) {
    if !waits_on_own_work(t) {
        return;
    }
    let shell = t.get("pendingRequestCount").is_some() && t.get("activeRunId").is_some();
    let status = if !shell || t["activeRunId"].is_string() {
        "running".to_owned()
    } else {
        t["latestRunId"].as_str().and_then(|l| runs.iter().find(|r| r["runId"] == l)).and_then(|r| r["status"].as_str())
            .filter(|s| matches!(*s, "completed" | "failed" | "interrupted" | "cancelled"))
            .unwrap_or("completed").to_owned()
    };
    t["t3Status"] = json!("waiting");
    t["status"] = json!(status);
}
/// `settle_own_work` on a T3 result: a read's thread (with its `recentRuns`), a list's rows, a wait's threads.
pub fn settle_result(tool: &str, r: &mut Value) {
    if !matches!(tool, "t3_thread_read" | "t3_thread_list" | "t3_thread_wait") {
        return;
    }
    let runs: Vec<Value> = r["recentRuns"].as_array().cloned().unwrap_or_default();
    if r.get("thread").is_some_and(Value::is_object) {
        settle_own_work(&mut r["thread"], &runs);
    }
    for key in ["threads", "results"] {
        if let Some(rows) = r.get_mut(key).and_then(Value::as_array_mut) {
            for row in rows.iter_mut().filter(|x| x.is_object()) {
                if row.get("thread").is_some_and(Value::is_object) { settle_own_work(&mut row["thread"], &[]) } else { settle_own_work(row, &[]) }
            }
        }
    }
}
/// quiet grace before a positively verified dead `kind == "command"`
/// entry from an earlier (superseded) run in T3's `pendingBackgroundTasks` can be reconciled
/// (matches `KEPT_QUIET_MS`; Antigravity ACP left Run 1's `call_5697886877963570700` stuck in
/// `running` across Runs 1–6).
pub const STALE_SUPERSEDED_COMMAND_QUIET_MS: u64 = 2 * 60 * 1000;
/// quiet grace before a positively verified dead `kind == "command"`
/// entry on the latest run (or without `runId`) in T3's `pendingBackgroundTasks` can be reconciled.
pub const STALE_COMMAND_QUIET_MS: u64 = 5 * 60 * 1000;

/// Whether a finished thread's T3 `pendingBackgroundTasks` hold is a candidate stale `command` hold:
/// - explicitly no active run (`activeRunId: null`), no pending requests, and T3 marks the thread
///   "waiting" with non-empty `pendingBackgroundTasks`;
/// - strict allowlist: EVERY entry has `kind == "command"` (never `"subagent"`, never `"monitor"`
///   — PR or non-PR — never `"background_task"`, and never an unknown or missing kind);
/// - `updatedAt` has been quiet at least `STALE_SUPERSEDED_COMMAND_QUIET_MS` when every entry
///   carries a `runId` different from `latestRunId`, or `STALE_COMMAND_QUIET_MS` otherwise.
///
/// Quiet time alone NEVER overrides live work: callers MUST ALSO confirm positive OS process
/// absence (`watchers::CommandProbe::None`) AND zero Heimdall-tracked local, delegated, and
/// supervised work (across all runs) before overriding the hold.
pub fn stale_command_hold(t: &Value, now_ms: u64) -> bool {
    if t.get("activeRunId") != Some(&Value::Null) || t["pendingRequestCount"].as_u64().unwrap_or(0) > 0 {
        return false;
    }
    let waiting = (t["t3Status"] == "waiting" && t["status"] == "completed") || waits_on_own_work(t);
    let Some(tasks) = t["pendingBackgroundTasks"].as_array().filter(|tasks| waiting && !tasks.is_empty()) else {
        return false;
    };
    if !tasks.iter().all(|x| x["kind"] == "command") {
        return false;
    }
    let Some(updated_ms) = t["updatedAt"]
        .as_str()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.timestamp_millis().max(0) as u64)
    else {
        return false;
    };
    let latest = t["latestRunId"].as_str().filter(|s| !s.is_empty());
    let all_superseded = latest.is_some_and(|cur| {
        tasks.iter().all(|x| x["runId"].as_str().is_some_and(|r| !r.is_empty() && r != cur))
    });
    let threshold = if all_superseded { STALE_SUPERSEDED_COMMAND_QUIET_MS } else { STALE_COMMAND_QUIET_MS };
    now_ms.saturating_sub(updated_ms) >= threshold
}

/// The work of its own that holds a thread T3 calls "waiting", in words: live, whatever the shown status says (review
/// 22 Nov S5). "completed" is for showing only; a close, an archive, a move or a restart reads this, because
/// Heimdall's own child records miss work started before it followed and awaited background tasks.
pub fn holds_work(t: &Value) -> Option<String> {
    let waiting = t["t3Status"] == "waiting" || t["status"] == "waiting";
    let tasks = t["pendingBackgroundTasks"].as_array().filter(|tasks| waiting && !tasks.is_empty())?;
    let names: Vec<&str> = tasks.iter().filter_map(|x| x["description"].as_str()).map(str::trim).filter(|d| !d.is_empty()).take(3).collect();
    let kinds = own_work_words(t).unwrap_or_else(|| format!("waiting on {} background task{}", tasks.len(), if tasks.len() == 1 { "" } else { "s" }));
    Some(if names.is_empty() { kinds } else { format!("{kinds}: {}", names.join("; ")) })
}
/// What a thread waiting on its own work waits on, in words ("waiting on 2 sub-agents and 1 background task"), for the
/// lines the agent reads; None for any other thread.
pub fn own_work_words(t: &Value) -> Option<String> {
    if t["t3Status"] != "waiting" && !waits_on_own_work(t) {
        return None;
    }
    let tasks = t["pendingBackgroundTasks"].as_array().cloned().unwrap_or_default();
    let agents = tasks.iter().filter(|x| x["kind"] == "subagent").count();
    let other = tasks.len() - agents;
    let n = |k: usize, w: &str| format!("{k} {w}{}", if k == 1 { "" } else { "s" });
    if tasks.is_empty() {
        return None;
    }
    Some(match (agents, other) {
        (a, 0) => format!("waiting on {}", n(a, "sub-agent")),
        (0, o) => format!("waiting on {}", n(o, "background task")),
        (a, o) => format!("waiting on {} and {}", n(a, "sub-agent"), n(o, "background task")),
    })
}
/// The link that opens a thread in the T3 Code app (bug note 2026-11-20T17-56-51: a click on "waits on you" opens the
/// exact thread, whose pending question or approval T3 shows in its composer): `t3code://threads/<environment>/<thread>`,
/// each id escaped whole (`promptLinkAppPath`, T3 Code 0.1.11). T3 writes `link` one of two ways (`threadLinkFor`): for
/// itself Markdown around `t3-thread://v2/<environment>/<thread>`, the ids as they are (a delegated task's holds `%3A`
/// of its own, so `%` is escaped too); for other MCP clients the hosted `https://app.t3.codes/threads/…`, the ids
/// already escaped, which would open a browser. None without an environment.
pub fn app_link(t: &Value) -> Option<String> {
    const HOSTED: &str = "https://app.t3.codes/threads/";
    const OWN: &str = "t3-thread://v2/";
    let raw = t["link"].as_str()?;
    let (at, prefix) = match raw.find(OWN) { Some(at) => (at, OWN), None => (raw.find(HOSTED)?, HOSTED) };
    let rest = &raw[at + prefix.len()..];
    let end = rest.find([')', '>', ' ', '\n']).unwrap_or(rest.len());
    let mut parts = rest[..end].split('/').filter(|p| !p.is_empty());
    let (env, thread) = (parts.next()?, parts.next()?);
    let hosted = prefix == HOSTED;
    let ok = |s: &str| s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '%') || (!hosted && matches!(c, ':' | '.')));
    if !ok(env) || !ok(thread) || parts.next().is_some() {
        return None;
    }
    let seg = |s: &str| if hosted { s.to_owned() } else { s.replace('%', "%25").replace(':', "%3A").replace('.', "%2E") };
    Some(format!("t3code://threads/{}/{}", seg(env), seg(thread)))
}
// ---- end own work ----
/// Bug note 2026-11-06T11-57-54: whether a thread row says nothing about its requests although it may hold one. T3's
/// `t3_thread_list` rows carry no `pendingRequestCount` (live key list, 6 Nov: only `t3_thread_read`'s shell has it),
/// and a run waiting on an approval still reads "running"; so a live row without the count must be read to know.
pub fn count_unknown(row: &Value) -> bool {
    row.get("pendingRequestCount").is_none() && ACTIVE.contains(&row["status"].as_str().unwrap_or("")) && row["status"] != "waiting"
}
/// The run a thread is on and its state, from its read shell `t` and its `recentRuns`. T3's thread status is its
/// latest run's, so a run T3 queued and cancelled before it started (its own hand-over turn for a sub-agent that
/// finished while a turn ran) made the thread read "cancelled" while that turn still worked, and after it (bug note
/// 2026-11-04T22-25-15: the setup-wizard task, run 7 cancelled 8 s after it was queued, run 6 running on for two
/// minutes). A run that never started is no state of the thread: the active run decides while one runs, else the
/// newest run that started (when `runs` reaches it). A thread whose only run never started keeps T3's state.
pub fn current_run(t: &Value, runs: &[Value]) -> (Option<String>, String) {
    followed_run(t, runs, None, &|_| false)
}
/// `current_run` for a thread Heimdall follows (review 5 Nov). `recorded`: the run Heimdall followed last and the
/// state it recorded for it; `sent`: whether Heimdall's own message started a run.
/// - A run Heimdall's own message started that T3 cancelled before it started (newer than every run that started)
///   is the thread's state, "cancelled": his follow-up never ran, so the thread does not read "completed" with the
///   earlier run's result.
/// - A never-started run recorded earlier (a result recorded against it before this rule) that is newer than the run
///   that started, now finished, stays the followed run with its recorded state: runs are compared by their order,
///   not their names, so the earlier run never looks newer, nothing is reported twice and the reported task can still
///   be archived.
pub fn followed_run(t: &Value, runs: &[Value], recorded: Option<(&str, &str)>, sent: &dyn Fn(&str) -> bool) -> (Option<String>, String) {
    let status = t["status"].as_str().unwrap_or("idle").to_owned();
    let terminal = |s: &str| matches!(s, "completed" | "failed" | "interrupted" | "cancelled" | "rolled_back");
    let run_status = |id: &str| runs.iter().find(|r| r["runId"] == id).and_then(|r| r["status"].as_str()).map(str::to_owned);
    if let Some(active) = t["activeRunId"].as_str() {
        let state = if terminal(&status) { run_status(active).filter(|s| !terminal(s)).unwrap_or_else(|| "running".into()) } else { status };
        return (Some(active.to_owned()), state);
    }
    let latest = t["latestRunId"].as_str().map(str::to_owned);
    let dropped = |r: &Value| r["status"] == "cancelled" && r["startedAt"].is_null();
    let ordinal = |r: &Value| r["ordinal"].as_i64().unwrap_or(0);
    let mut earlier: Vec<&Value> = runs.iter().filter(|r| !dropped(r) && r["startedAt"].is_string()).collect();
    earlier.sort_by_key(|r| std::cmp::Reverse(ordinal(r)));
    let newest_started = earlier.first().map(|r| ordinal(r));
    let after_started = |r: &&Value| newest_started.is_none_or(|n| ordinal(r) > n);
    // Heimdall's own message, dropped before it ran.
    let mut mine: Vec<&Value> = runs.iter().filter(|r| dropped(r) && r["runId"].as_str().is_some_and(sent)).filter(after_started).collect();
    mine.sort_by_key(|r| std::cmp::Reverse(ordinal(r)));
    if let Some(r) = mine.first() {
        return (r["runId"].as_str().map(str::to_owned), "cancelled".into());
    }
    if latest.as_deref().and_then(|l| runs.iter().find(|r| r["runId"] == l)).is_some_and(dropped) {
        if let Some(r) = earlier.first() {
            let state = r["status"].as_str().unwrap_or("completed").to_owned();
            // The dropped run Heimdall recorded, still newer than the run that started and that run over: kept.
            let kept = recorded.filter(|_| terminal(&state))
                .filter(|(id, _)| runs.iter().find(|x| x["runId"] == *id).is_some_and(|x| dropped(x) && after_started(&x)));
            if let Some((id, recorded_state)) = kept {
                return (Some(id.to_owned()), recorded_state.to_owned());
            }
            return (r["runId"].as_str().map(str::to_owned), state);
        }
    }
    (latest, status)
}
/// Whether a thread reads as waiting on a question or approval: T3 says "waiting", or counts a request while its run is
/// live. The observer's wake, the labels and the islands use this one rule (bug note 2026-11-01T00-15-42).
pub fn asks(t: &Value) -> bool {
    (t["status"] == "waiting" && !waits_on_own_work(t)) || live_requests(t) > 0
}

/// `text`'s first `max` characters and whether anything was cut. A cut within the last eighth backs off to a
/// whitespace, so a preview does not end mid-word.
pub(crate) fn first_chars(text: &str, max: usize) -> (&str, bool) {
    let Some((end, _)) = text.char_indices().nth(max) else { return (text, false) };
    let kept = &text[..end];
    let floor = kept.char_indices().nth(max - max / 8).map_or(0, |(i, _)| i);
    match kept.rfind(char::is_whitespace).filter(|&i| i >= floor && i > 0) {
        Some(i) => (&text[..i], true),
        None => (kept, true),
    }
}
/// `4000` as "4,000".
pub(crate) fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The last items of one view of a thread, oldest first, with the thread's state and recent runs.
pub(crate) struct Latest {
    pub thread: Value,
    pub runs: Value,
    pub items: Vec<Value>,
}

impl Workers {
    /// The last `n` items of a thread's `view`. T3 pages forward from a position, so this reads a window before the
    /// end (from the thread's item count) and widens it until it holds `n` items or reaches the start.
    pub(crate) async fn latest(&self, thread: &str, view: &str, n: usize, chars: u64) -> Result<Latest> {
        let head = self
            .client
            .call("t3_thread_read", json!({"threadId":thread,"view":view,"limit":1,"maxCharsPerItem":1,"runLimit":5}))
            .await?;
        let count = head["thread"]["itemCount"].as_u64().unwrap_or(0);
        let mut window = n as u64 * 15 + 30;
        loop {
            let start = count.saturating_sub(window);
            let mut args = json!({"threadId":thread,"view":view,"limit":100,"maxCharsPerItem":chars,"runLimit":1});
            if start > 0 {
                args["afterPosition"] = json!(start);
            }
            let mut items: Vec<Value> = vec![];
            let mut state = head["thread"].clone();
            for _ in 0..50 {
                let page = self.client.call("t3_thread_read", args.clone()).await?;
                state = page["thread"].clone();
                let got = page["items"].as_array().cloned().unwrap_or_default();
                let empty = got.is_empty();
                items.extend(got);
                let next = page["nextPosition"].as_u64();
                if page["hasMore"] != true || empty || next.is_none() {
                    break;
                }
                ensure!(args["afterPosition"].as_u64().is_none_or(|a| next.unwrap() > a), "T3 read cursor made no progress");
                args["afterPosition"] = json!(next);
            }
            if items.len() >= n || start == 0 {
                let skip = items.len().saturating_sub(n);
                return Ok(Latest { thread: state, runs: head["recentRuns"].clone(), items: items.split_off(skip) });
            }
            window *= 4;
        }
    }

    /// One message's text, trimmed, up to `max` characters; a longer one ends with the line that names T3's
    /// continuation (its itemId and UTF-16 textOffset into the untrimmed text).
    pub(crate) async fn capped(&self, thread: &str, item: Value, max: usize) -> Result<String> {
        let (text, whole) = self.whole_text(thread, item.clone(), max * 4).await?;
        let start = text.len() - text.trim_start().len();
        let (kept, cut) = first_chars(&text[start..], max);
        if !cut && whole {
            return Ok(kept.trim().to_owned());
        }
        let offset = text[..start + kept.len()].encode_utf16().count();
        Ok(format!(
            "{}\n… cut at {} characters; read on: t3_thread_read {{threadId: \"{thread}\", itemId: \"{}\", view: \"messages\", textOffset: {offset}}}",
            kept.trim_end(),
            thousands(max),
            item["itemId"].as_str().unwrap_or("")
        ))
    }

    /// `t3_thread_list`: every project's threads, active ones first, then the most recently updated; one line each.
    pub(super) async fn thread_list(&self, a: &Value) -> Result<String> {
        let limit = a["limit"].as_u64().map_or(LIST_DEFAULT, |n| (n as usize).clamp(1, LIST_MAX));
        let query = a["query"].as_str();
        let mut projects = vec![];
        let mut cursor = Value::Null;
        for _ in 0..10 {
            let mut args = json!({"limit":100});
            if !cursor.is_null() {
                args["cursor"] = cursor.clone();
            }
            let page = self.client.call("t3_project_list", args).await?;
            for p in page["projects"].as_array().context("T3 projects missing")? {
                if let Some(id) = p["id"].as_str() {
                    projects.push((id.to_owned(), p["title"].as_str().unwrap_or("").to_owned()));
                }
            }
            cursor = page["nextCursor"].clone();
            if cursor.is_null() {
                break;
            }
        }
        let mut rows: Vec<(Value, String)> = vec![];
        for (project, name) in &projects {
            let mut active = json!({"projectId":project,"statuses":ACTIVE,"limit":50,"includeSubagents":false});
            // Up to the most, so the end can say how many there are.
            let mut recent = json!({"projectId":project,"limit":LIST_MAX,"includeSubagents":false});
            if let Some(q) = query {
                active["titleContains"] = json!(q);
                recent["titleContains"] = json!(q);
            }
            for args in [active, recent] {
                let page = self.client.call("t3_thread_list", args).await?;
                for t in page["threads"].as_array().into_iter().flatten() {
                    let id = t["threadId"].as_str().unwrap_or("");
                    let child = t["relationshipToParent"] == "subagent" || t["archived"] == true;
                    if !id.is_empty() && !child && !rows.iter().any(|(r, _)| r["threadId"] == id) {
                        rows.push((t.clone(), name.clone()));
                    }
                }
            }
        }
        let is_active = |t: &Value| ACTIVE.contains(&t["status"].as_str().unwrap_or(""));
        rows.sort_by(|(x, _), (y, _)| {
            is_active(y)
                .cmp(&is_active(x))
                .then_with(|| y["updatedAt"].as_str().unwrap_or("").cmp(x["updatedAt"].as_str().unwrap_or("")))
        });
        let total = rows.len();
        rows.truncate(limit);
        if rows.is_empty() {
            return Ok(match query {
                Some(q) => format!("No threads with {q:?} in the title."),
                None => "No threads.".into(),
            });
        }
        let several = rows.iter().any(|(_, p)| *p != rows[0].1);
        let now = crate::now_ms();
        let mut lines = vec![];
        for (t, project) in &rows {
            let id = t["threadId"].as_str().unwrap_or("");
            let mut line = list_line(t, now);
            if self.owns_task(id)? {
                line.push_str(" · your task");
            }
            if several && !project.is_empty() {
                line.push_str(&format!(" · {project}"));
            }
            lines.push(format!("{line} [thread {id}]"));
        }
        let mut out = format!("{} thread{}, active first:\n{}", rows.len(), if rows.len() == 1 { "" } else { "s" }, lines.join("\n"));
        if total > rows.len() {
            out.push_str(&format!("\nshowing {} of {total}; pass limit (up to {LIST_MAX}) or query to narrow.", rows.len()));
        }
        Ok(out)
    }

    /// `t3_thread_read`.
    pub(super) async fn thread_read(&self, a: &Value) -> Result<String> {
        let view = a["view"].as_str().unwrap_or("messages");
        let details = a["details"] == true;
        ensure!(a.get("threadId").is_some() != a.get("threadIds").is_some(), "INVALID_ARGUMENT: pass threadId or threadIds");
        if let Some(ids) = a["threadIds"].as_array() {
            let ids: Vec<&str> = ids.iter().filter_map(Value::as_str).collect();
            let share = BUDGET / ids.len().max(1);
            let mut sections = vec![];
            for id in ids {
                let n = a["last"].as_u64().map(|n| n as usize);
                sections.push(match self.section(id, view, n, share, details).await {
                    Ok(s) => s,
                    // One unreadable thread does not hide the others.
                    Err(e) => format!("Thread {id}: {}", crate::client::bounded_text(&e.to_string(), 300)),
                });
            }
            return Ok(sections.join("\n\n"));
        }
        let thread = a["threadId"].as_str().context("threadId missing")?;
        if let Some(item) = a["itemId"].as_str() {
            return self.item(thread, item, a["view"].as_str().unwrap_or("activity"), a["textOffset"].as_u64()).await;
        }
        self.section(thread, view, a["last"].as_u64().map(|n| n as usize), BUDGET, details).await
    }

    async fn section(&self, thread: &str, view: &str, last: Option<usize>, budget: usize, details: bool) -> Result<String> {
        let out = if view == "activity" {
            self.activity(thread, last.unwrap_or(10)).await?
        } else {
            self.messages(thread, last.unwrap_or(1), budget).await?
        };
        if !details {
            return Ok(out);
        }
        let l = self.latest(thread, "messages", 1, 1).await?;
        Ok(format!("{out}\n{}", details_lines(&l.thread, &l.runs)))
    }

    /// The thread's state line and its last `n` messages, oldest first, each up to `MESSAGE_CHARS` with the call that
    /// continues it. They fit `budget` newest first; the newest is cut shorter only when it alone is larger.
    async fn messages(&self, thread: &str, n: usize, budget: usize) -> Result<String> {
        let l = self.latest(thread, "messages", n, PAGE_CHARS).await?;
        let head = self.header(thread, &l.thread)?;
        if l.items.is_empty() {
            return Ok(format!("{head}\nNo messages yet."));
        }
        let mut used = head.len();
        let mut parts = vec![];
        let mut omitted = 0;
        for (i, item) in l.items.iter().rev().enumerate() {
            let label = label(item);
            let room = budget.saturating_sub(used + label.len() + 4);
            let text = self.capped(thread, item.clone(), MESSAGE_CHARS).await?;
            if text.len() <= room {
                used += label.len() + text.len() + 4;
                parts.push(format!("{label}:\n{text}"));
                continue;
            }
            if i == 0 {
                // The newest message alone is past the budget (a share of several threads): what surely fits.
                let chars = (room.saturating_sub(300) / 4).max(1);
                parts.push(format!("{label}:\n{}", self.capped(thread, item.clone(), chars).await?));
                omitted = l.items.len() - 1;
            } else {
                omitted = l.items.len() - i;
            }
            break;
        }
        parts.reverse();
        let mut out = format!("{head}\n{}", parts.join("\n\n"));
        if omitted > 0 {
            out.push_str(&format!(
                "\n({omitted} earlier message{} did not fit; read fewer with last.)",
                if omitted == 1 { "" } else { "s" }
            ));
        }
        Ok(out)
    }

    /// The last `n` timeline items, one line each (type, state, first line), newest last, with their item ids.
    async fn activity(&self, thread: &str, n: usize) -> Result<String> {
        let l = self.latest(thread, "activity", n, (ACTIVITY_CHARS * 2) as u64).await?;
        let head = self.header(thread, &l.thread)?;
        if l.items.is_empty() {
            return Ok(format!("{head}\nNo activity yet."));
        }
        let lines: Vec<String> = l.items.iter().map(activity_line).collect();
        Ok(format!(
            "{head}\nLatest activity, oldest first (whole text of one: t3_thread_read {{threadId, itemId}}):\n{}",
            lines.join("\n")
        ))
    }

    /// One item's whole text, continued from `offset` (UTF-16 units, T3's own).
    async fn item(&self, thread: &str, item: &str, view: &str, offset: Option<u64>) -> Result<String> {
        let mut args = json!({"threadId":thread,"view":view,"itemId":item,"limit":1,"maxCharsPerItem":PAGE_CHARS,"runLimit":1});
        if let Some(o) = offset {
            args["textOffset"] = json!(o);
        }
        let r = self.client.call("t3_thread_read", args).await?;
        let first = r["items"].as_array().and_then(|i| i.first()).cloned().with_context(|| format!("ITEM_NOT_FOUND: no item {item} in thread {thread}"))?;
        let (text, whole) = self.whole_text_in(thread, view, first.clone(), BUDGET - 1024).await?;
        let mut out = format!("{}\n{}:\n{text}", self.header(thread, &r["thread"])?, item_kind(&first));
        if !whole {
            let next = offset.unwrap_or(0) as usize + text.encode_utf16().count();
            out.push_str(&format!(
                "\nMore: t3_thread_read {{threadId: \"{thread}\", itemId: \"{item}\", view: \"{view}\", textOffset: {next}}}"
            ));
        }
        Ok(out)
    }

    /// `'Title' · running · updated 2 min ago · model [thread id]`, plus a waiting question or approval.
    pub(crate) fn header(&self, id: &str, t: &Value) -> Result<String> {
        let state = own_work_words(t).unwrap_or_else(|| t["status"].as_str().unwrap_or("idle").to_owned());
        let mut out = format!("'{}' · {state}", title(t));
        if let Some(ago) = t["updatedAt"].as_str().and_then(|u| text::ago(u, crate::now_ms())) {
            out.push_str(&format!(" · updated {ago}"));
        }
        if let Some(m) = t["model"].as_str() {
            out.push_str(&format!(" · {m}"));
        }
        if self.owns_task(id)? {
            out.push_str(" · your task");
        }
        match live_requests(t).max(u64::from(asks(t))) {
            0 => {}
            1 => out.push_str(" · waits on a question or approval"),
            n => out.push_str(&format!(" · waits on {n} questions or approvals")),
        }
        if t["archived"] == true {
            out.push_str(" · archived");
        }
        out.push_str(&format!(" [thread {id}]"));
        Ok(out)
    }
}

fn title(t: &Value) -> String {
    let raw = text::title(t["title"].as_str().unwrap_or(""));
    let flat = raw.replace(['\'', '\n'], " ");
    if flat.trim().is_empty() { "Untitled".into() } else { crate::client::bounded_text(&flat, 80) }
}
fn list_line(t: &Value, now: u64) -> String {
    let status = t["status"].as_str().unwrap_or("idle");
    let own = own_work_words(t);
    let state = match own.as_deref() { Some(w) => w, None if status == "waiting" => "waiting for an answer or approval", None => status };
    let mut line = format!("'{}' · {state}", title(t));
    if let Some(ago) = t["updatedAt"].as_str().and_then(|u| text::ago(u, now)) {
        line.push_str(&format!(" · {ago}"));
    }
    line
}
/// Who wrote a message: Toby, an agent through MCP (Heimdall or another), the thread's assistant, a plan.
fn label(item: &Value) -> String {
    let who = match item["type"].as_str().unwrap_or("") {
        "user_message" if item["createdBy"] == "user" => agent::identity::user_start(),
        "user_message" => "Sent by an agent".to_owned(),
        "assistant_message" => "Assistant".to_owned(),
        "proposed_plan" => "Plan".to_owned(),
        other => other.replace('_', " "),
    };
    match item["updatedAt"].as_str().and_then(text::clock) {
        Some(at) => format!("{who}, {at}"),
        None => who,
    }
}
fn item_kind(item: &Value) -> String {
    let mut kind = item["type"].as_str().unwrap_or("item").replace('_', " ");
    if let Some(t) = item["title"].as_str().filter(|t| !t.trim().is_empty()) {
        kind.push_str(&format!(" '{}'", t.trim()));
    }
    if let Some(s) = item["status"].as_str().filter(|s| *s != "completed") {
        kind.push_str(&format!(" ({s})"));
    }
    kind
}
fn activity_line(item: &Value) -> String {
    let first = item["text"].as_str().unwrap_or("").lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let first = crate::client::bounded_text(first, ACTIVITY_CHARS);
    format!(
        "#{} {}{} [item {}]",
        item["position"],
        item_kind(item),
        if first.is_empty() { String::new() } else { format!(": {first}") },
        item["itemId"].as_str().unwrap_or("")
    )
}
/// `details`: the latest runs and the thread's settings.
fn details_lines(t: &Value, runs: &Value) -> String {
    let mut out = vec!["Runs, newest first:".to_owned()];
    for r in runs.as_array().into_iter().flatten() {
        let mut line = format!("- #{} {}", r["ordinal"], r["status"].as_str().unwrap_or("?"));
        let start = r["startedAt"].as_str().or(r["requestedAt"].as_str()).and_then(text::clock);
        let end = r["completedAt"].as_str().and_then(text::clock);
        match (start, end) {
            (Some(s), Some(e)) => line.push_str(&format!(" {s}–{e}")),
            (Some(s), None) => line.push_str(&format!(" since {s}")),
            _ => {}
        }
        if let Some(m) = r["model"].as_str() {
            line.push_str(&format!(" · {m}"));
        }
        out.push(line);
    }
    let mut settings = vec![];
    for (key, name) in [("projectId", "project"), ("providerInstanceId", "provider"), ("runtimeMode", "mode"), ("branch", "branch"), ("worktreePath", "worktree"), ("parentThreadId", "parent")] {
        if let Some(v) = t[key].as_str() {
            settings.push(format!("{name} {v}"));
        }
    }
    if let Some(n) = t["itemCount"].as_u64() {
        settings.push(format!("{n} items"));
    }
    if let Some(c) = t["createdAt"].as_str() {
        settings.push(format!("created {c}"));
    }
    out.push(format!("Settings: {}", settings.join(" · ")));
    out.join("\n")
}

/// The compact form of a T3 result passed through `t3_call`, for the tools whose raw results are walls of metadata
/// (bug note 18-17-04: a `t3_thread_read` carried ten runs and eighteen thread fields per call). None: the generic
/// The send's promise (`compact`); said once per session (lane S, proposal 10: `Workers::once`).
pub const REPLY_PROMISE: &str = ". Its reply arrives as a notice when this run ends.";
/// plain rendering.
pub fn compact(tool: &str, args: &Value, r: &Value) -> Option<String> {
    Some(match tool {
        "t3_thread_read" => {
            let t = &r["thread"];
            let id = t["threadId"].as_str().or(args["threadId"].as_str()).unwrap_or("?");
            let state = own_work_words(t).unwrap_or_else(|| t["status"].as_str().unwrap_or("idle").to_owned());
            let mut out = format!("'{}' · {state} [thread {id}]", title(t));
            if asks(t) {
                out.push_str(" · waits on a question or approval");
            }
            let items = r["items"].as_array()?;
            if items.is_empty() {
                out.push_str("\nNo more items.");
            }
            for i in items {
                out.push_str(&format!("\n#{} {}:\n{}", i["position"], item_kind(i), i["text"].as_str().unwrap_or("").trim_end()));
                if i["textTruncated"] == true {
                    if let Some(next) = i["nextTextOffset"].as_u64() {
                        out.push_str(&format!("\n(continues: itemId \"{}\", textOffset {next})", i["itemId"].as_str().unwrap_or("")));
                    }
                }
            }
            if r["hasMore"] == true {
                out.push_str(&format!("\nMore: afterPosition {}", r["nextPosition"]));
            }
            out
        }
        "t3_thread_list" => {
            let rows = r["threads"].as_array()?;
            let now = crate::now_ms();
            let mut out = if rows.is_empty() { "No threads.".to_owned() } else { format!("{} of {} threads:", rows.len(), r["total"].as_u64().unwrap_or(rows.len() as u64)) };
            for t in rows {
                let mut line = list_line(t, now);
                if t["relationshipToParent"] == "subagent" {
                    line.push_str(" · sub-agent");
                }
                out.push_str(&format!("\n{line} [thread {}]", t["threadId"].as_str().unwrap_or("?")));
            }
            if !r["nextCursor"].is_null() {
                out.push_str(&format!("\nMore: cursor {}", r["nextCursor"]));
            }
            out
        }
        "t3_project_list" => {
            let rows = r["projects"].as_array()?;
            let mut lines: Vec<String> = rows
                .iter()
                .map(|p| format!("'{}' · {} [project {}]", p["title"].as_str().unwrap_or("?"), p["workspaceRoot"].as_str().unwrap_or("?"), p["id"].as_str().unwrap_or("?")))
                .collect();
            if !r["nextCursor"].is_null() {
                lines.push(format!("More: cursor {}", r["nextCursor"]));
            }
            if lines.is_empty() { "No projects.".into() } else { lines.join("\n") }
        }
        "orchestrator_capabilities" => text::catalog(r),
        "t3_thread_send" => {
            let mut out = format!("Sent to thread {}", r["threadId"].as_str().or(args["threadId"].as_str()).unwrap_or("?"));
            let detail: Vec<&str> = [r["delivery"].as_str(), r["status"].as_str()].into_iter().flatten().collect();
            if !detail.is_empty() {
                out.push_str(&format!(" ({})", detail.join(", ")));
            }
            // The promise matches the watch (orchestrator.rs t3_call: a run to follow) and T3's delivery: a queued
            // message runs only after the thread's current turn, and that turn's end is not its reply.
            out.push_str(match (r["runId"].as_str(), r["delivery"].as_str()) {
                (None, _) => ". T3 returned no run to follow; read the reply later with t3_thread_read.",
                (Some(_), Some("queued")) => ". It waits behind the thread's current turn; its reply arrives as a notice when that queued turn ends.",
                (Some(_), _) => REPLY_PROMISE,
            });
            // Bug note 2026-10-26T23-42: stacked steers could not be taken back, the reply hid the queued run's id.
            if let (Some(run), Some("queued")) = (r["runId"].as_str(), r["delivery"].as_str()) {
                out.push_str(&format!(" Queued run {run}: t3_call with t3_queue (action edit or cancel) and this queuedRunId changes or takes it back."));
            }
            out
        }
        "t3_thread_launch" => format!(
            "Started thread {} ({}). Its reply arrives as a notice when it is done.",
            r["threadId"].as_str()?,
            r["status"].as_str().unwrap_or("starting")
        ),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    /// MCP audit (f), (i): a cut keeps whole characters and backs off to a space only near its end.
    #[test]
    fn first_chars_cuts_on_characters_and_near_words() {
        assert_eq!(first_chars("żółw", 10), ("żółw", false));
        assert_eq!(first_chars("żółw", 2), ("żó", true));
        assert_eq!(first_chars("aaaa bbbb cccc dddd", 16), ("aaaa bbbb cccc", true));
        assert_eq!(first_chars("onetwothree four", 8), ("onetwoth", true), "no space in the last eighth");
        assert_eq!((thousands(4000), thousands(800), thousands(1_234_567)), ("4,000".into(), "800".into(), "1,234,567".into()));
    }
    /// Bug note 2026-11-04T22-25-15: the setup-wizard task's run 7, queued by T3 and cancelled before it started.
    #[test]
    fn a_run_cancelled_before_it_started_is_not_the_threads_state() {
        let run6 = json!({"runId":"r6","ordinal":6,"status":"running","startedAt":"2026-11-04T21:22:19Z"});
        let run7 = json!({"runId":"r7","ordinal":7,"status":"cancelled","startedAt":null,"completedAt":"2026-11-04T21:22:37Z"});
        let during = json!({"status":"cancelled","latestRunId":"r7","activeRunId":"r6"});
        assert_eq!(current_run(&during, &[run7.clone(), run6.clone()]), (Some("r6".into()), "running".into()));
        let mut done6 = run6.clone();
        done6["status"] = json!("completed");
        let after = json!({"status":"cancelled","latestRunId":"r7","activeRunId":null});
        assert_eq!(current_run(&after, &[run7.clone(), done6]), (Some("r6".into()), "completed".into()));
        // Only the dropped run in view, or the thread's only run: T3's own state.
        assert_eq!(current_run(&after, &[run7.clone()]), (Some("r7".into()), "cancelled".into()));
        // A run that started and was cancelled is the thread's state.
        let mut started = run7.clone();
        started["startedAt"] = json!("2026-11-04T21:22:30Z");
        assert_eq!(current_run(&after, &[started, run6]), (Some("r7".into()), "cancelled".into()));
        let waiting = json!({"status":"waiting","latestRunId":"r1","activeRunId":"r1"});
        assert_eq!(current_run(&waiting, &[]), (Some("r1".into()), "waiting".into()));
    }
    /// Review 5 Nov: (a) a result recorded against a dropped run (before the rule above) keeps that run as the followed
    /// one while it is newer than the run that started, so the earlier run never looks newer; (b) Heimdall's own
    /// follow-up dropped before it started reads "cancelled", not "completed" with the earlier run's result.
    #[test]
    fn a_dropped_run_is_compared_by_order_and_heimdalls_own_dropped_message_reads_cancelled() {
        let run6 = json!({"runId":"r6","ordinal":6,"status":"completed","startedAt":"2026-11-04T21:22:19Z"});
        let run7 = json!({"runId":"r7","ordinal":7,"status":"cancelled","startedAt":null,"completedAt":"2026-11-04T21:22:37Z"});
        let after = json!({"status":"cancelled","latestRunId":"r7","activeRunId":null});
        let runs = [run7.clone(), run6.clone()];
        let none = |_: &str| false;
        // (a) Recorded against r7: r7 stays, with its recorded state. Recorded at r6, or nothing recorded: r6.
        assert_eq!(followed_run(&after, &runs, Some(("r7", "cancelled")), &none), (Some("r7".into()), "cancelled".into()));
        assert_eq!(followed_run(&after, &runs, Some(("r6", "completed")), &none), (Some("r6".into()), "completed".into()));
        assert_eq!(followed_run(&after, &runs, None, &none), (Some("r6".into()), "completed".into()));
        // While r6 still runs (T3 shows no active run yet), r6 decides.
        let mut running6 = run6.clone();
        running6["status"] = json!("running");
        assert_eq!(followed_run(&after, &[run7.clone(), running6], Some(("r7", "cancelled")), &none), (Some("r6".into()), "running".into()));
        // A dropped run older than the one that started is no stand-in.
        let run5 = json!({"runId":"r5","ordinal":5,"status":"cancelled","startedAt":null});
        assert_eq!(followed_run(&after, &[run7.clone(), run6.clone(), run5], Some(("r5", "cancelled")), &none), (Some("r6".into()), "completed".into()));
        // (b) Heimdall sent r7: his message never ran.
        let mine = |id: &str| id == "r7";
        assert_eq!(followed_run(&after, &runs, Some(("r7", "running")), &mine), (Some("r7".into()), "cancelled".into()));
        // A run of his that started (r6) and finished is not "dropped".
        let six = |id: &str| id == "r6";
        assert_eq!(followed_run(&after, &runs, Some(("r6", "completed")), &six), (Some("r6".into()), "completed".into()));
        // While a run is active it decides.
        let during = json!({"status":"cancelled","latestRunId":"r7","activeRunId":"r8"});
        assert_eq!(followed_run(&during, &runs, Some(("r7", "running")), &mine), (Some("r8".into()), "running".into()));
    }
    /// Bug notes 2026-11-21T20-08-01, 2026-11-20T18-17-04, 2026-11-20T17-56-51: the live read of 22 Nov 00:40 (the Heimdall
    /// app thread, its turn completed, five delegated lanes pending, no request) said "waiting"; it is no wait on Toby.
    #[test]
    fn a_thread_waiting_on_its_own_work_does_not_wait_on_toby() {
        let lanes: Vec<Value> = (0..5).map(|i| json!({"taskId":format!("turn-item:delegated-task:{i}"),"kind":"subagent","description":format!("lane {i}"),"childThreadId":format!("thread:delegated-task:{i}")})).collect();
        let run = json!({"runId":"run:381","ordinal":381,"status":"completed","startedAt":"2026-11-21T23:36:40.844Z","completedAt":"2026-11-21T23:38:49.805Z"});
        let raw = json!({"thread":{"threadId":"mcp:ede7035a","title":"Prepare the public Heimdall build [heimdall:a4]","status":"waiting","latestRunId":"run:381","activeRunId":null,
            "pendingRequestCount":0,"blockedOnThreadWait":false,"pendingBackgroundTasks":lanes,"updatedAt":"2026-11-21T23:38:49.805Z"},"recentRuns":[run],"items":[]});
        let mut r = raw.clone();
        settle_result("t3_thread_read", &mut r);
        let t = &r["thread"];
        assert_eq!((t["status"].as_str(), t["t3Status"].as_str()), (Some("completed"), Some("waiting")), "a read shell: its finished run");
        assert!(!asks(t) && live_requests(t) == 0);
        assert_eq!(current_run(t, r["recentRuns"].as_array().unwrap()).1, "completed");
        assert_eq!(own_work_words(t).as_deref(), Some("waiting on 5 sub-agents"));
        // Even unsettled (a reader that skipped the client), `asks` no longer takes it for a question.
        assert!(waits_on_own_work(&raw["thread"]) && !asks(&raw["thread"]));
        // A list row (no count, no active run): live, count unknown, so a reader that must know reads the shell.
        let mut list = json!({"threads":[{"threadId":"mcp:ede7035a","title":"Prepare [heimdall:a4]","status":"waiting","blockedOnThreadWait":false,
            "pendingBackgroundTasks":[{"kind":"subagent"},{"kind":"command"}]}]});
        settle_result("t3_thread_list", &mut list);
        let row = &list["threads"][0];
        assert_eq!(row["status"], "running");
        assert!(!asks(row) && count_unknown(row));
        assert_eq!(list_line(row, 0), "'Prepare' · waiting on 1 sub-agent and 1 background task");
        // A finished turn still being finalised (active run "waiting", no work left): running, no question.
        let mut closing = json!({"thread":{"status":"waiting","activeRunId":"r2","latestRunId":"r2","pendingRequestCount":0,"pendingBackgroundTasks":[]}});
        assert!(!asks(&closing["thread"]));
        settle_result("t3_thread_read", &mut closing);
        assert_eq!(closing["thread"]["status"], "running");
        assert_eq!(own_work_words(&closing["thread"]), None);
        // A real request stays a wait: counted, or "waiting" with no own work at all.
        for t in [json!({"status":"waiting","activeRunId":"r","pendingRequestCount":1,"pendingBackgroundTasks":[{"kind":"subagent"}]}),
                  json!({"status":"waiting","activeRunId":"r","pendingRequestCount":1}),
                  json!({"status":"waiting"})] {
            let mut r = json!({"thread": t});
            settle_result("t3_thread_read", &mut r);
            assert_eq!(r["thread"]["status"], "waiting", "{r}");
            assert!(asks(&r["thread"]));
            assert_eq!(own_work_words(&r["thread"]), None);
        }
        let waiting = json!({"status":"waiting","title":"Ask"});
        assert_eq!(list_line(&waiting, 0), "'Ask' · waiting for an answer or approval");
        // Other tools' results are left alone.
        let mut send = raw.clone();
        settle_result("t3_thread_send", &mut send);
        assert_eq!(send, raw);
    }
    /// Review 22 Nov S5: settled to "completed" for showing, still live to a close, an archive and a move.
    #[test]
    fn a_settled_waiting_thread_still_holds_its_work() {
        let mut r = json!({"thread":{"status":"waiting","activeRunId":null,"latestRunId":"r1","pendingRequestCount":0,
            "pendingBackgroundTasks":[{"kind":"command","description":"cargo build"}]},"recentRuns":[{"runId":"r1","status":"completed"}]});
        settle_result("t3_thread_read", &mut r);
        assert_eq!(r["thread"]["status"], "completed");
        assert_eq!(holds_work(&r["thread"]).as_deref(), Some("waiting on 1 background task: cargo build"));
        r["thread"]["pendingBackgroundTasks"] = json!([]);
        assert_eq!(holds_work(&r["thread"]), None, "finalising holds nothing");
        assert_eq!(holds_work(&json!({"status":"completed","pendingBackgroundTasks":[{"kind":"command"}]})), None, "only where T3 says waiting");
    }
    /// strict `kind == "command"` allowlist; subagents, PR and
    /// non-PR monitors, `background_task`, unknown/missing kinds, active runs, pending requests,
    /// and list rows are never matched, even hours later.
    #[test]
    fn stale_command_hold_allows_only_quiet_commands() {
        let base_ms = chrono::DateTime::parse_from_rfc3339("2026-12-26T15:32:55.903Z").unwrap().timestamp_millis() as u64;
        let shell = |tasks: Value| {
            let mut r = json!({"thread":{"status":"waiting","activeRunId":null,"latestRunId":"run:ordinal:6",
                "pendingRequestCount":0,"updatedAt":"2026-12-26T15:32:55.903Z","pendingBackgroundTasks":tasks},
                "recentRuns":[{"runId":"run:ordinal:6","status":"completed"}]});
            settle_result("t3_thread_read", &mut r);
            r["thread"].clone()
        };
        // Exact Dec 26 incident: Run 1 command stuck while Run 6 completed.
        let superseded = shell(json!([{"taskId":"call_5697886877963570700","runId":"run:ordinal:1","kind":"command","description":"Ran command"}]));
        assert!(!stale_command_hold(&superseded, base_ms + STALE_SUPERSEDED_COMMAND_QUIET_MS - 1_000));
        assert!(stale_command_hold(&superseded, base_ms + STALE_SUPERSEDED_COMMAND_QUIET_MS));
        // Same-run or runId-less command uses the 5-min grace (still requires CommandProbe::None at caller).
        let same_run = shell(json!([{"taskId":"call_6","runId":"run:ordinal:6","kind":"command","description":"render the chart"}]));
        let no_run = shell(json!([{"kind":"command","description":"render the chart"}]));
        for t in [&same_run, &no_run] {
            assert!(!stale_command_hold(t, base_ms + STALE_SUPERSEDED_COMMAND_QUIET_MS));
            assert!(!stale_command_hold(t, base_ms + STALE_COMMAND_QUIET_MS - 1_000));
            assert!(stale_command_hold(t, base_ms + STALE_COMMAND_QUIET_MS));
        }
        // Strict allowlist: subagent, PR monitor, non-PR monitor, background_task, unknown kind, missing kind,
        // mixed command+monitor, active run, pending request, missing updatedAt, and list rows are never matched.
        let subagent = shell(json!([{"taskId":"a1","runId":"run:ordinal:1","kind":"subagent","description":"Review"}]));
        let pr_watch = shell(json!([{"taskId":"pull-request-watch:github.com/o/r#1","runId":"run:ordinal:1","kind":"monitor"}]));
        let non_pr_monitor = shell(json!([{"taskId":"mon-1","runId":"run:ordinal:1","kind":"monitor","description":"watch build"}]));
        let bg_task = shell(json!([{"taskId":"img-1","runId":"run:ordinal:1","kind":"background_task","description":"Image generation"}]));
        let unknown_kind = shell(json!([{"taskId":"x-1","runId":"run:ordinal:1","kind":"future_work"}]));
        let missing_kind = shell(json!([{"taskId":"x-2","runId":"run:ordinal:1"}]));
        let mixed = shell(json!([{"taskId":"c1","runId":"run:ordinal:1","kind":"command"},{"taskId":"m1","runId":"run:ordinal:1","kind":"monitor"}]));
        let mut active = superseded.clone();
        active["activeRunId"] = json!("run:ordinal:7");
        let mut req = superseded.clone();
        req["pendingRequestCount"] = json!(1);
        let mut no_ts = superseded.clone();
        no_ts.as_object_mut().unwrap().remove("updatedAt");
        let list_row = json!({"status":"running","t3Status":"waiting","latestRunId":"run:ordinal:6","updatedAt":"2026-12-26T15:32:55.903Z",
            "pendingBackgroundTasks":[{"taskId":"c1","runId":"run:ordinal:1","kind":"command"}]});
        for t in [&subagent, &pr_watch, &non_pr_monitor, &bg_task, &unknown_kind, &missing_kind, &mixed, &active, &req, &no_ts, &list_row] {
            assert!(!stale_command_hold(t, base_ms + 4 * 3_600_000), "{t}");
        }
    }
    /// Bug note 2026-11-20T17-56-51: the live `link` of 22 Nov becomes the app's own thread link.
    #[test]
    fn a_threads_t3_link_opens_it_in_the_app() {
        let t = json!({"link":"[Prepare the public Heimdall build heimdall:a40e](t3-thread://v2/b19c81dc-57a8-44d1-b9c1-7aaf0a03cd8d/mcp:ede7035a-98ec-4a9d-b30a-3693ffa5115a)"});
        assert_eq!(app_link(&t).as_deref(), Some("t3code://threads/b19c81dc-57a8-44d1-b9c1-7aaf0a03cd8d/mcp%3Aede7035a-98ec-4a9d-b30a-3693ffa5115a"));
        let child = json!({"link":"<t3-thread://v2/env-1/thread:delegated-task:command%3Amcp%3A55e2>"});
        assert_eq!(app_link(&child).as_deref(), Some("t3code://threads/env-1/thread%3Adelegated-task%3Acommand%253Amcp%253A55e2"), "the id's own %3A survives T3's one decode");
        // What T3 gives an MCP client other than itself: the hosted link, its ids escaped already.
        let hosted = json!({"link":"https://app.t3.codes/threads/env-1/thread%3Adelegated-task%3Acommand%253Amcp%253A55e2"});
        assert_eq!(app_link(&hosted), app_link(&child));
        for bad in [json!({}), json!({"link":"https://example.com"}), json!({"link":"t3-thread://v2/env"}), json!({"link":"t3-thread://v2/e/t/x"}), json!({"link":"t3-thread://v2/e;rm/t"}), json!({"link":"https://app.t3.codes.evil/threads/e/t"})] {
            assert_eq!(app_link(&bad), None, "{bad}");
        }
    }
    #[test]
    fn compact_thread_read_drops_runs_and_metadata() {
        let raw = json!({"thread":{"threadId":"t1","title":"Compare Qwen 27B [heimdall:ab]","status":"completed","pendingRequestCount":0,"itemCount":321,"runtimeMode":"full-access","model":"claude-opus-5-5"},
            "recentRuns":(0..10).map(|i|json!({"runId":format!("run-{i}"),"status":"completed","model":"claude-opus-5-5","ordinal":i})).collect::<Vec<_>>(),
            "items":[{"position":312,"itemId":"i-312","type":"assistant_message","status":"completed","text":"Found a better candidate.","textTruncated":false},
                     {"position":319,"itemId":"i-319","type":"assistant_message","status":"completed","text":"Short version: …","textTruncated":true,"nextTextOffset":1500}],
            "nextPosition":319,"hasMore":false});
        let out = compact("t3_thread_read", &json!({"threadId":"t1"}), &raw).unwrap();
        assert_eq!(out, "'Compare Qwen 27B' · completed [thread t1]\n#312 assistant message:\nFound a better candidate.\n#319 assistant message:\nShort version: …\n(continues: itemId \"i-319\", textOffset 1500)");
        assert!(!out.contains("run-") && !out.contains("full-access"), "{out}");
        let caps = json!({"providers":[{"providerInstanceId":"claudeAgent","models":[{"id":"claude-haiku-5-5","options":[{"id":"effort","type":"select","options":[{"id":"low"},{"id":"medium","isDefault":true},{"id":"high"}]}]}]},
            {"providerInstanceId":"cursor","models":[{"id":"x"}],"constraints":["Provider instance is disabled."]}]});
        assert_eq!(compact("orchestrator_capabilities", &json!({}), &caps).unwrap(), "provider model — options (* default):\nclaudeAgent claude-haiku-5-5 — effort low|medium*|high");
        assert_eq!(
            compact("t3_thread_send", &json!({"threadId":"t1"}), &json!({"threadId":"t1","delivery":"started","status":"starting","runId":"r","messageId":"m"})).unwrap(),
            "Sent to thread t1 (started, starting). Its reply arrives as a notice when this run ends."
        );
        assert_eq!(
            compact("t3_thread_send", &json!({"threadId":"t1"}), &json!({"threadId":"t1","delivery":"queued","status":"queued","runId":"r2","messageId":"m"})).unwrap(),
            "Sent to thread t1 (queued, queued). It waits behind the thread's current turn; its reply arrives as a notice when that queued turn ends. Queued run r2: t3_call with t3_queue (action edit or cancel) and this queuedRunId changes or takes it back."
        );
        assert!(compact("t3_thread_send", &json!({"threadId":"t1"}), &json!({"threadId":"t1","delivery":"started"})).unwrap().ends_with("T3 returned no run to follow; read the reply later with t3_thread_read."));
        assert!(compact("t3_queue", &json!({"action":"list"}), &json!({})).is_none());
    }
    #[test]
    fn labels_and_activity_lines() {
        assert!(label(&json!({"type":"user_message","createdBy":"user"})).starts_with("Toby"));
        assert!(label(&json!({"type":"user_message","createdBy":"agent","creationSource":"mcp"})).starts_with("Sent by an agent"));
        assert_eq!(label(&json!({"type":"assistant_message"})), "Assistant");
        let failed = json!({"position":19,"itemId":"turn-item:x:toolu_015","type":"command_execution","status":"failed","text":"$ ps -o pid -p 38738; ls ~/.cache\nNo such process"});
        assert_eq!(activity_line(&failed), "#19 command execution (failed): $ ps -o pid -p 38738; ls ~/.cache [item turn-item:x:toolu_015]");
        let sub = json!({"position":43,"itemId":"s","type":"subagent","status":"running","title":"Research oMLX","text":""});
        assert_eq!(activity_line(&sub), "#43 subagent 'Research oMLX' (running) [item s]");
    }
}
