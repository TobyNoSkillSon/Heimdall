//! The relay's controller (docs/claude-relay.md, docs/emergency.md). Heimdall's agent can be a T3 thread: Toby chooses
//! it (relay mode, `Reason::Chosen`), or the supervisor switches it on when Pi's agent fails (emergency mode,
//! `Reason::Emergency`, detected by `agent::emergency::Detector`). Either way the Bridge holds Pi's turns
//! (`Bridge::hold_turns`) and this starts the thread through T3, relays every held input to it, follows each run (the
//! island's working state, the final reply spoken like Pi's), serves every main tool to it through a scoped MCP server
//! and token, and ends it. Emergency mode also probes the main agent and hands back, and offers the local engine when
//! no relay answers.
//!
//! Phases: `Off` → `Starting` (finding a harness that answers) → `Covering`; `NoCover` when none answered (launch
//! retried every 10 min); `Trial` when a probe passed: the token is revoked, the hold released and the agent's next
//! turn carries the "while you were down" summary. That turn answering ends it (Toby hears "I'm back"); failing puts
//! the same thread back on duty with a new token. `Local`: the agent runs on the local engine the offer switched to,
//! and the main model is probed until it can take over again. The state survives a restart
//! (`<data>/emergency/state.json`).
use agent::emergency::{self as em, Cause, Harness, Reason, Relayed};
use agent::routing::{self, Quotas};
use crate::emergency_recovery::{self as rec, Original, Pick, Route};
use agent::mcp::{Allow, McpServer, Scope, ScopedTools, ToolHost, TranscriptSearch};
use anyhow::{Context, Result};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::{
    collections::{HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{atomic::{AtomicU64, AtomicUsize, Ordering}, Arc, Mutex},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};

/// T3 as the controller uses it: `t3::Client` in the app (`T3Cover`), a fake in tests.
#[cfg(feature = "relay-only")]
#[path = "emergency_outage.rs"]
pub mod outage;
// ---- night1201 network ---- the relay while the internet is down (bug note 2026-11-30T16-06-00).
#[cfg(feature = "relay-only")]
#[path = "emergency_network.rs"]
pub mod network;

// ---- phone images (audit, phone7 relay) ---- the relay's copies of phone attachment images: their own 0700 folder,
// gone within a day (emergency_phone_images.rs).
#[path = "emergency_phone_images.rs"]
pub(crate) mod phone_images;

#[async_trait]
pub trait CoverT3: Send + Sync {
    /// Check the current destination before sending private text. Missing metadata is not consent to reroute.
    async fn matches_route(&self, _thread: &str, _h: &Harness) -> Result<bool> { Ok(false) }
    async fn catalog(&self) -> Result<Value>;
    /// A full-access thread at the Vault's root with `message` as its first message: thread and run ids.
    async fn launch(&self, title: &str, message: &str, harness: &Harness) -> Result<(String, Option<String>)>;
    /// A message into the thread: the run it started or joined.
    async fn send(&self, thread: &str, message: &str) -> Result<Option<String>>;
    /// The run after at most `wait`.
    async fn outcome(&self, thread: &str, run: Option<&str>, wait: Duration) -> Result<Run>;
    /// The thread's latest assistant message.
    async fn latest_reply(&self, thread: &str) -> Result<Option<String>>;
    /// ---- dup1214 ---- `run`'s own last reply with its timeline position (`last_reply_at`), as `outcome` reads it: the
    /// message a reply taken from the run's outcome names. Default: none known.
    async fn reply_at(&self, _thread: &str, _run: &str) -> Result<Option<(Option<u64>, String)>> { Ok(None) }
    async fn archive(&self, thread: &str) -> Result<()>;
    /// ---- t3native ---- Launches an account check in T3's runtime `mode` (`outage::narrowest`).
    #[cfg(feature = "relay-only")]
    async fn launch_check(&self, title: &str, message: &str, harness: &Harness, _mode: &str) -> Result<(String, Option<String>)> { self.launch(title, message, harness).await }
    /// ---- t3native ---- The threads not archived whose title starts with `title`, as (id, title).
    #[cfg(feature = "relay-only")]
    async fn check_threads(&self, _title: &str) -> Result<Vec<(String, String)>> { Ok(vec![]) }
    /// Toby's Stop: the running run ends now.
    async fn interrupt(&self, thread: &str) -> Result<()>;
    /// The thread's timeline items after `after`, oldest first, each with its whole text (`t3_thread_read`'s activity
    /// view, paged and continued), at most `MIRROR_PAGES` pages a call.
    async fn activity(&self, thread: &str, after: u64) -> Result<Vec<Item>>;
    /// Each account's live quota by provider instance (`agent::accounts`); empty when nothing could be read.
    async fn quotas(&self) -> Quotas { Quotas::new() }
    /// Whether the thread's running turn is compacting its context now (T3's `compaction` item, still `running`, in
    /// the active run; lab/compaction-hold/FINDING.md). A failed read is false: the send goes as it always did.
    async fn compacting(&self, _thread: &str) -> bool { false }
    /// A message as the thread's next turn, never a steer into the running one (`t3_thread_send` mode `queue`).
    async fn queue(&self, thread: &str, message: &str) -> Result<Option<String>> { self.send(thread, message).await }
    /// Bug note 2026-11-14T17-22-39: the run's (asked, served) model, when T3 knows both (`executedModel`).
    async fn served(&self, _thread: &str, _run: &str) -> Option<(String, String)> { None }
    /// The thread's next runs on `harness` (`t3_thread_configure`): moves the relay or updates its effort in place.
    async fn configure(&self, _thread: &str, _harness: &Harness) -> Result<()> { anyhow::bail!("this T3 cannot move a thread in place") }
    // ---- relay turns (bug notes 2026-11-21T19-15-58, 2026-11-21T20-24-03) ----
    /// `send` (or `queue`) that also names the message T3 made for it, so the follower can find the turn that holds
    /// the input whatever run id the send reported. Default: no message id (the follower trusts the run id alone).
    async fn send_tracked(&self, thread: &str, message: &str, queued: bool) -> Result<Sent> {
        let run = if queued { self.queue(thread, message).await? } else { self.send(thread, message).await? };
        Ok(Sent { run, message: None, queued })
    }
    /// Where the input T3 stored as `message` stands now (`turn_of`). `None`: unknown (no such read here, or the input
    /// is not in the thread's recent timeline), and the follower goes by the run id.
    async fn turn(&self, _thread: &str, _message: &str) -> Result<Option<Turn>> { Ok(None) }
    /// The turn that `run` is (`None`: the thread's latest run), for a run followed without an input's message (the
    /// takeover's first reply, a run moved in place) and when the input's own turn cannot be read.
    async fn run_turn(&self, _thread: &str, _run: Option<&str>) -> Result<Option<Turn>> { Ok(None) }
    /// Whether `run` runs now, read without the timeline: while the run that holds an input runs, only this is asked.
    async fn running_status(&self, _thread: &str, _run: &str) -> (bool, Option<String>) { (false, None) }
    // ---- end relay turns ----
    // ---- fix1203 ux ---- (bug notes 2026-12-03T13-41-05, 2026-12-03T18-53-24) a steer T3 parked as a queued run.
    /// Where `run`, the run a non-queued send named, stands: still in T3's queue behind the active run (T3 0.1.13
    /// parks a steer into a run that is `preparing`, `starting`, or running with no provider turn yet, as a queued run
    /// with `steerWhenReadyRunId`), or not queued (steered, started, or T3 does not say). Default: not queued.
    async fn parked(&self, _thread: &str, _run: &str) -> Result<Parked> { Ok(Parked::No) }
    /// The queued run `queued` goes into the active run `target` now, as a steer (`t3_queue` `promote_to_steer`).
    async fn promote(&self, _thread: &str, _queued: &str, _target: &str) -> Result<()> { anyhow::bail!("this T3 cannot promote a queued message") }
    // ---- end fix1203 ux ----
}
/// ---- fix1203 ux ---- `run` in T3's queue list (`t3_queue` `list`: `items[].queuedRunId`), with the thread's active run
/// and ---- fix1203 review (opus #4) ---- whether it is running (`thread.status`, the active run's: `preparing`,
/// `starting`, `running`, `waiting`).
pub(crate) fn parked_of(list: &Value, active: Option<&str>, running: bool, run: &str) -> Parked {
    let queued = list["items"].as_array().into_iter().flatten().any(|i| i["queuedRunId"] == run);
    match active {
        _ if !queued => Parked::No,
        Some(a) if a != run => Parked::Behind { target: a.to_owned(), running },
        _ => Parked::Idle,
    }
}
/// ---- fix1203 review 2 (#4) ---- A T3 without the queue tool or its `list` action (an unknown tool, method or action):
/// nothing to promote, never two minutes of errors per line.
pub(crate) fn no_queue_tools(error: &str) -> bool {
    let low = error.to_ascii_lowercase();
    ["t3_tool_unknown", "method not found", "-32601", "unknown tool", "tool not found", "no such tool", "unknown action", "invalid action", "unsupported action"]
        .iter().any(|w| low.contains(w))
}
/// ---- fix1203 ux ---- Where a sent message stands in T3's queue (`CoverT3::parked`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Parked {
    /// Not in the queue: it went into a run, or T3 cannot say.
    No,
    /// Queued behind this active run; `running`: T3 says it runs (not `preparing` or `starting`), so a promotion can
    /// steer it in (T3 0.1.13 parks a promotion into a run with no provider turn yet, `steerWhenReadyRunId`, and says
    /// nothing: the line then stays listed).
    Behind { target: String, running: bool },
    /// Queued with no active run seen: T3 starts it by itself (or the read caught the gap between two runs).
    Idle,
}
/// What a relayed send went into: the run T3 named and the message id it stored (`CoverT3::send_tracked`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sent {
    pub run: Option<String>,
    pub message: Option<String>,
    /// ---- fix1203 review (neon #5) ---- It went in queued as the next turn (asked so, or T3 would not take it as a
    /// steer, a run stopping after Stop): never forced into the running turn.
    pub queued: bool,
}
/// One relayed input's turn, read from the thread itself (bug note 2026-11-21T19-15-58: on Antigravity a steer goes
/// in as a second prompt, and the run the send named never settled while the run that held the words ended and was
/// never spoken; bug note 2026-11-21T20-24-03: the same steer left two replies in one run, the answer and then
/// NO_REPLY, and only the last was read).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Turn {
    /// Actual execution reported for the holding run, independent of the requested model.
    pub executed_model: Option<String>,
    /// The run that holds the input now (a steer T3 folded into a running run names that run).
    pub run: String,
    /// That run ended (T3's terminal statuses).
    pub ended: bool,
    /// It ended as `completed`: only then is what it wrote a reply (a stopped or failed run's text is never said).
    pub completed: bool,
    /// What the run wrote for Toby, oldest first, with timeline positions: everything after its last tool call, and each
    /// message before later tool calls that T3 marks a final answer (`turn_in`; never T3's commentary).
    pub replies: Vec<(u64, String)>,
    /// The run's other text before a later tool call: working notes, never spoken.
    pub before_tools: Vec<(u64, String)>,
    pub narration: Vec<u64>,
    /// How many messages the run took in (more than one: something steered into it).
    /// Zero when a partial timeline cannot establish that the visible input was the only one.
    pub inputs: usize,
    /// Those of `replies` that answer a steered run and are finished while it works on: passed on before a later
    /// `speak` plays (`answers_before_speech`).
    pub early: Vec<(u64, String)>,
    /// Bug note 2026-12-15T02-53-07 (review of the second fix): the timeline positions where the run called a `speak`
    /// or `ask` tool (`speaks_to_him`): a line that may have said anything to Toby.
    pub speaks: Vec<u64>,
    /// The run's inputs: T3's message id and timeline position of each.
    pub messages: Vec<(String, u64)>,
}
// Called only with the result of looking up this exact message in the thread.
fn setup_turn_matches(message: Option<&str>, turn: Option<&Turn>) -> bool {
    message.is_some_and(|id| !id.is_empty())
        && turn.is_some_and(|t| t.ended && t.completed && !t.run.is_empty() && t.inputs == 1)
}

#[test]
fn setup_1213_requires_a_single_completed_message_before_run_fallback() {
    let mut t = Turn { executed_model: None, run: "r".into(), ended: true, completed: true, inputs: 1,
        replies: vec![], before_tools: vec![], narration: vec![], early: vec![], speaks: vec![], messages: vec![] };
    assert!(setup_turn_matches(Some("m"), Some(&t)));
    assert!(!setup_turn_matches(None, Some(&t)));
    assert!(!setup_turn_matches(Some("m"), None));
    t.inputs = 0;
    assert!(!setup_turn_matches(Some("m"), Some(&t)));
    t.inputs = 2;
    assert!(!setup_turn_matches(Some("m"), Some(&t)));
    t.inputs = 1;
    t.completed = false;
    assert!(!setup_turn_matches(Some("m"), Some(&t)));
}

/// The timeline items read at a time, the most a turn is looked for in (a long turn's input lies behind all its tool
/// calls), and the runs whose statuses are read with them.
const TURN_ITEMS: u64 = 100;
const TURN_WINDOW: u64 = 2000;
const TURN_RUNS: u64 = 50;
/// The timeline's last items a run's own last reply is looked for in (`outcome`, which is asked every poll).
const REPLY_ITEMS: u64 = 24;
/// How long one wait on the run lasts while the turn is followed by its input: the turn is read after each.
const TURN_SLICE: Duration = if cfg!(test) { Duration::from_millis(50) } else { Duration::from_secs(15) };
/// The pause between reads when the run answers at once (a run T3 reported ended while its turn went on).
const TURN_POLL: Duration = if cfg!(test) { Duration::from_millis(20) } else { Duration::from_secs(2) };
/// T3's run statuses that end a run.
fn terminal(status: &str) -> bool { matches!(status, "completed" | "failed" | "cancelled" | "interrupted" | "rolled_back") }
/// How long a turn that cannot be read is tried again once its run is reported ended, and how long an input T3's
/// timeline does not show yet is looked for, before the run's own reply is taken (merged review S1).
const TURN_RETRY_MS: u64 = if cfg!(test) { 600 } else { 120_000 };
const TURN_UNSEEN_MS: u64 = if cfg!(test) { 200 } else { 10_000 };
/// T3's item types that are the agent calling a tool (merged review S3; its whole union was read from T3 Code's
/// bundle, 22 Nov). Every other type is words, thought or T3's own bookkeeping (`notification`, `handoff`,
/// `proposed_plan`, `run_interrupt_request`, `fork`, …) and never turns the answer before it into narration.
fn is_tool(kind: &str) -> bool {
    matches!(kind, "command_execution" | "dynamic_tool" | "file_change" | "file_search" | "web_search" | "subagent"
        | "approval_request" | "user_input_request" | "secret_request" | "link_request")
}
/// The turn of the input stored as `message` in `items` (an activity view page, oldest first) and `runs` (the thread's
/// recent runs with their statuses). `None` when the input is not among the items or its run is not among the runs.
pub(crate) fn turn_of(items: &[Value], runs: &[Value], message: &str) -> Option<Turn> {
    turn_in(items, runs, items.iter().find(|i| i["type"] == "user_message" && i["messageId"] == message)?["runId"].as_str()?)
}
/// `run`'s turn, the same whichever input asked, so the first follower to settle says it all, oldest first.
///
/// ---- dup1214 ---- What is said is decided by T3's own provenance of each message, never by its words, its length or
/// what it follows (bug note 14 Dec 17:42: a steered run's working notes, "I'll check which Mac build…" before its tool
/// calls and its commentary after two more inputs, were taken as answers and spoken ahead of its final reply):
/// - everything after the last tool call, except a message T3 marks `phase: "commentary"`;
/// - before a later tool call, a message T3 marks `phase: "final_answer"` (its provider driver finalizes so the reply
///   a steer interrupts), or, unmarked, one whose run took in a steer as its very next step (`answered_by_steer`);
/// - while the run works on, such a finished reply of a run that took more than one message is also `early`; once the
///   run has ended nothing is early: its end says what is left.
///
/// Everything else is working text: never said, and told to the relay once when a steered run wrote it (`unsaid_note`).
/// Merged review B1's rule (the first text after a steer, or a long one before any tool call) also said working notes,
/// so it is gone; T3's activity view carries no `phase` today (read live 14 Dec: 2125, 2133 and 2142 alike), so an
/// unmarked answer a tool call followed reaches Toby only through the relay's own next words.
pub(crate) fn turn_in(items: &[Value], runs: &[Value], run: &str) -> Option<Turn> {
    let row = runs.iter().find(|r| r["runId"] == run)?;
    let status = row["status"].as_str().unwrap_or("").to_owned();
    let executed_model = executed_model(row);
    let items: Vec<&Value> = items.iter().filter(|i| i["runId"] == run).collect();
    let kind = |i: &Value| i["type"].as_str().unwrap_or("").to_owned();
    let inputs = items.iter().filter(|i| i["type"] == "user_message").count();
    let last_tool = items.iter().rposition(|i| is_tool(&kind(i)));
    let (mut replies, mut before_tools, mut early) = (vec![], vec![], vec![]);
    let mut narration = Vec::new();
    let ended = terminal(&status);
    for (n, item) in items.iter().enumerate() {
        if kind(item) != "assistant_message" { continue; }
        let text = agent::reply::answer(item["text"].as_str().unwrap_or(""));
        if text.is_empty() { continue; }
        let phase = item["phase"].as_str();
        let working = narration_only(phase, text);
        if working { narration.push(item["position"].as_u64().unwrap_or(0)); }
        let words = !agent::reply::is_silent(text) && !em::harness_error_reply(text);
        let closing = last_tool.is_none_or(|last| n > last);
        // Positive evidence that it is an answer: T3's mark, or a steer taken in as the run's very next step.
        let answered = !working && (phase == Some(FINAL_ANSWER) || (words && answered_by_steer(&items, n)));
        let part = (item["position"].as_u64().unwrap_or(0), text.to_owned());
        // Finished while the steered run works on: T3 says it is done, or a later step followed it.
        if answered && words && inputs > 1 && !ended && (item["status"] == "completed" || !closing) {
            early.push(part.clone());
        }
        if !working && (closing || answered) { replies.push(part) } else { before_tools.push(part) }
    }
    let speaks = items.iter().filter(|i| speaks_to_him(i)).filter_map(|i| i["position"].as_u64()).collect();
    let messages = items.iter().filter(|i| i["type"] == "user_message")
        .filter_map(|i| Some((i["messageId"].as_str()?.to_owned(), i["position"].as_u64()?))).collect();
    Some(Turn { executed_model, ended, completed: status == "completed", run: run.to_owned(), replies, early, before_tools, narration, inputs, speaks, messages })
}
/// Bug note 2026-12-15T02-53-07 (review of the second fix): whether a timeline item is the relay calling a `speak` or
/// `ask` tool (any server's, by the tool's own name; Heimdall's CLI by its words): a line that may have said anything
/// to Toby, so a silent end of its turn is no proof that nothing answered a result.
fn speaks_to_him(item: &Value) -> bool {
    let text = item["text"].as_str().unwrap_or("");
    match item["type"].as_str().unwrap_or("") {
        "dynamic_tool" => {
            let v: Value = serde_json::from_str(text).unwrap_or(Value::Null);
            let name = v["toolName"].as_str().unwrap_or(text).trim();
            let name = name.rsplit(|c: char| c == '.' || c == '/').next().unwrap_or(name);
            matches!(name.rsplit("__").next().unwrap_or(name), "speak" | "ask")
        }
        "command_execution" => {
            let t = text.to_lowercase();
            t.contains("heimdall") && (t.contains(" speak") || t.contains(" ask"))
        }
        _ => false,
    }
}
/// Bug note 2026-12-15T02-53-07 (review of the second fix): the relay's turn `t` ended with nothing said for Toby after
/// the input of T3 message `message` came in, so each task result that input assigned was explicitly missed: it
/// completed; every reply it wrote is silent (NO_REPLY), its last one too; it called no `speak` or `ask` after that
/// input (by its timeline, and by `spoke`, the relay's own calls since that input was sent). Anything else (words
/// written, a line spoken, the input not found in the turn) may have answered it: never a miss.
fn silent_after(t: &Turn, message: Option<&str>, spoke: bool) -> bool {
    t.completed && !spoke && t.early.is_empty()
        && t.replies.last().is_some_and(|(_, x)| agent::reply::is_silent(x))
        && t.replies.iter().all(|(_, x)| agent::reply::is_silent(x))
        && speaks_after(t, message) == Some(0)
}
/// How many `speak` or `ask` calls turn `t` made after the input of T3 message `message` came in; None when that input
/// is not in the turn.
fn speaks_after(t: &Turn, message: Option<&str>) -> Option<usize> {
    let at = message.and_then(|m| t.messages.iter().find(|(id, _)| id == m)).map(|(_, p)| *p)?;
    Some(t.speaks.iter().filter(|p| **p > at).count())
}
/// ---- dup1214 ---- Whether the run's step right after its message `n` (`items`: one run's, oldest first) is an input
/// steered in: the message ended its model's response with no tool call, so it was the reply it would have closed on
/// (20:06 on 21 Nov: answer, steer, tools). Reasoning or a tool call first means it worked on; T3's own bookkeeping
/// (`checkpoint`, `notification`, …) is no step.
fn answered_by_steer(items: &[&Value], n: usize) -> bool {
    items[n + 1..].iter().find(|i| {
        let kind = i["type"].as_str().unwrap_or("");
        is_tool(kind) || matches!(kind, "user_message" | "assistant_message" | "reasoning")
    }).is_some_and(|i| i["type"] == "user_message")
}
/// ---- dup1214 ---- T3's `phase` of an assistant message (its turn item schema: `commentary`, `partial_answer`,
/// `final_answer`; read from T3 Code's bundle 14 Dec): a reply its provider driver finalized, and working commentary.
pub(crate) const FINAL_ANSWER: &str = "final_answer";
// T3 can omit phase. Only suppress a single announcement of tool/skill use.
// A marked final answer or an accompanying result always survives.
fn narration_only(phase: Option<&str>, text: &str) -> bool {
    if phase == Some(COMMENTARY) { return true; }
    if phase == Some(FINAL_ANSWER) { return false; }
    let lower = text.trim().to_ascii_lowercase().replace('’', "'");
    let line = lower.trim_end_matches('.');
    !line.contains(['.', '!', '?', '\n', ';']) && line.split_whitespace().count() <= 45
        && ["i'll use ", "i'm using ", "i will use ", "i'll check ", "i'll read ", "i'm checking "].iter().any(|prefix| line.starts_with(prefix))
        && line.split(|c: char| !c.is_alphabetic()).any(|word| matches!(word, "skill" | "skills"))
}
pub(crate) const COMMENTARY: &str = "commentary";
/// The id prefix of that note in Heimdall's record: never a wake (`agent::notice::NoticeKind::classify`). The relay's
/// own copy follows its next input (`Running::deliver`).
pub(crate) const RELAY_UNSAID: &str = agent::notice::RELAY_UNSAID;
/// What a turn is looked for by.
#[derive(Clone, Copy, Debug)]
pub(crate) enum At<'a> { Message(&'a str), Run(&'a str) }
/// `afterPosition` that reads from `after` on: T3 counts positions from 0 and reads past the one given, so the
/// thread's start is -1.
fn after_position(after: u64) -> i64 { if after == 0 { -1 } else { after as i64 } }
/// The timeline from `after` to its end (or to `end`), a page at a time (T3 cuts a page by size too).
async fn items_from<F, Fut>(after: u64, end: u64, read: &F) -> Result<Vec<Value>>
where F: Fn(u64, u64) -> Fut, Fut: std::future::Future<Output = Result<Value>> {
    let mut items: Vec<Value> = Vec::new();
    let mut from = after;
    loop {
        let page = read(from, TURN_ITEMS).await?;
        items.extend(page["items"].as_array().into_iter().flatten().filter(|i| i["position"].as_u64().is_some_and(|p| p < end)).cloned());
        let Some(next) = page["nextPosition"].as_u64().filter(|n| page["hasMore"] == true && *n > from && n.saturating_add(1) < end) else { return Ok(items) };
        from = next;
    }
}
/// Whether `items` reach back to the first input of the turn looked for (merged review N3): its run begins in them
/// (an older run's own item comes before it) and, for an input's turn, an input of the run opens its work.
fn reaches_start(items: &[Value], at: At<'_>) -> bool {
    let run = match at {
        At::Run(run) => Some(run),
        At::Message(m) => items.iter().find(|i| i["type"] == "user_message" && i["messageId"] == m).and_then(|i| i["runId"].as_str()),
    };
    let Some(run) = run else { return false };
    let Some(first) = items.iter().position(|i| i["runId"] == run) else { return false };
    // An input queued as a later run lies among this run's items, so only an older run's work marks the start.
    if !items[..first].iter().any(|i| i["type"] != "user_message" && i["runId"].as_str().is_some_and(|r| r != run)) { return false; }
    if matches!(at, At::Run(_)) { return true; }
    let mine = |i: &&Value| i["runId"] == run;
    items.iter().filter(mine).find(|i| {
        let kind = i["type"].as_str().unwrap_or("");
        is_tool(kind) || matches!(kind, "user_message" | "assistant_message" | "reasoning")
    }).is_some_and(|i| i["type"] == "user_message")
}
/// The timeline's end, far enough back to hold the whole turn looked for (at most `TURN_WINDOW` items), oldest first:
/// pages are read backwards until its first input is in one, each read forwards to its end.
pub(crate) async fn turn_items<F, Fut>(count: u64, at: At<'_>, read: F) -> Result<Vec<Value>>
where F: Fn(u64, u64) -> Fut, Fut: std::future::Future<Output = Result<Value>> {
    let mut items: Vec<Value> = Vec::new();
    let mut end = u64::MAX;
    let mut after = count.saturating_sub(TURN_ITEMS);
    loop {
        let mut part = items_from(after, end, &read).await?;
        if let Some(first) = part.first().and_then(|i| i["position"].as_u64()) { end = first; }
        part.append(&mut items);
        items = part;
        if after == 0 || count - after >= TURN_WINDOW || reaches_start(&items, at) { return Ok(items); }
        after = after.saturating_sub(TURN_ITEMS);
    }
}
/// `run`'s own last reply in `items`, never a newer run's (merged review S1).
/// ---- dup1214 ---- only text after the run's last tool call and not T3's commentary: working text is never its reply.
fn last_reply(items: &[Value], run: &str) -> Option<String> { last_reply_at(items, run).map(|(_, text)| text) }
/// ---- dup1214 ---- `last_reply` with its timeline position: the message a reply passed on from it names (`reply_origin`).
/// `None` for the position when T3 gave none.
fn last_reply_at(items: &[Value], run: &str) -> Option<(Option<u64>, String)> {
    items.iter().rev().filter(|i| i["runId"] == run).take_while(|i| !is_tool(i["type"].as_str().unwrap_or("")))
        .filter(|i| i["type"] == "assistant_message" && !narration_only(i["phase"].as_str(), i["text"].as_str().unwrap_or("")))
        .filter_map(|i| Some((i["position"].as_u64(), agent::reply::visible_text(i["text"].as_str()?).trim())))
        .find(|(_, t)| !t.is_empty()).map(|(p, t)| (p, t.to_owned()))
}
/// bed-1215: takes relayed input `id` out of `open`. True only when it was still there, so the caller is its owner: the
/// one follower whose reply settles it, or none when Pi took it first after a switch back (or another follower did).
fn take_open(open: &Mutex<Vec<Relayed>>, id: &str) -> bool {
    let mut open = open.lock().unwrap();
    let n = open.len();
    open.retain(|r| r.id != id);
    open.len() < n
}
/// bed-1215: at a follower's exit, whether it ends the phone turn of its input `id` (`remote::relay_input_ended`).
/// Only the input's owner does: this follower took it out of `open` when its run completed (`taken`), or takes it now
/// (failed, unreadable, timed out). An input another owner already took (Pi after a switch back, a second follower of
/// the same input) is never ended here, and neither is one whose turn this follower already settled (`settled`: its
/// reply was said, `relay_reply_said_with`). A claimed input (the harness engine's run continues it) or one whose
/// account failed (stranded for the next account) stays in `open`, untouched. The phone turn is matched by exact
/// delivery on the remote side; this decision needs no phone state.
fn exit_ends_phone_turn(open: &Mutex<Vec<Relayed>>, id: &str, claimed: bool, account_failed: bool, taken: bool, settled: bool) -> bool {
    if claimed || account_failed { return false; }
    let now = take_open(open, id);
    (taken || now) && !settled
}
/// The first time `text` of `run` is passed on: one key for every path that can say it (merged review S1). Without a
/// run id (T3 named none) the text alone counts, and one passed on that way counts for the run that later claims it.
fn first_said(seen: &mut HashSet<String>, thread: &str, run: Option<&str>, text: &str) -> bool {
    let any_run = format!("reply:{thread}::{text}");
    let unnamed = format!("reply-unnamed:{thread}:{text}");
    match run {
        Some(run) => {
            seen.insert(any_run);
            let new = seen.insert(format!("reply:{thread}:{run}:{text}"));
            new && !seen.remove(&unnamed)
        }
        None => {
            let new = seen.insert(any_run);
            if new { seen.insert(unnamed); }
            new
        }
    }
}
/// A later reply of one turn without the sentences an earlier one said. A short one is kept whole: "Done." or "Yes."
/// is an answer of its own, though the word stands in the reply before it.
fn not_repeated(text: &str, earlier: &[String]) -> Option<String> {
    if text.chars().count() < UNSAID_MIN { Some(text.to_owned()) } else { agent::reply::unsaid(text, earlier) }
}
/// Significant normalized tokens (words >= 4 chars or tokens containing a digit) for detecting when a later reply
/// after a steered follow-up re-answers and supersedes an earlier unsaid reply in the same run (bug 2026-12-25T19-52-42).
fn content_tokens(text: &str) -> std::collections::HashSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .map(str::to_ascii_lowercase)
        .filter(|w| w.len() >= 4 || w.bytes().any(|b| b.is_ascii_digit()))
        .collect()
}
/// True when `newer` (a reply written after an intervening steered user message in the same run) substantially
/// re-answers `earlier`, so speaking both back-to-back would sound like two full overlapping replies. Requires at least
/// 10 shared content tokens and >= 50% coverage of the shorter reply so distinct same-topic answers are preserved.
pub(crate) fn supersedes_earlier(newer: &str, earlier: &str) -> bool {
    let new_toks = content_tokens(newer);
    let old_toks = content_tokens(earlier);
    if new_toks.len() < 12 || old_toks.len() < 12 { return false; }
    let shared = new_toks.intersection(&old_toks).count();
    let min_len = new_toks.len().min(old_toks.len());
    shared >= 10 && shared * 100 >= min_len * 50
}
/// How many followed messages are kept to find the turn that speaks, and how many of them are read for it.
const SENT_KEEP: usize = 8;
/// Relayed inputs remembered with their messages (`Emergency::sent_inputs`): more than are ever open at once.
const SENT_INPUTS_KEEP: usize = 64;
/// The relay's `speak` and `ask` calls remembered (`Emergency::spoke`), and folded messages (`Emergency::folded`).
const SPOKE_KEEP: usize = 64;
const FOLDED_KEEP: usize = 32;
/// A `speak` this long before an input was followed still counts as after its send (the send's own time is not kept).
const SPOKE_SLACK_MS: u64 = 2_000;
const SENT_READ: usize = 3;
/// The longest a `speak` waits for the read of its turn's earlier answers.
const EARLY_WAIT: Duration = Duration::from_secs(3);
/// Re-review R4 (run 93, 22 Nov: "On it, kicking off the night pass…", then the answer written 73 s before it): a
/// steered run's finished answers are passed on before the line it speaks now, under the key the run's end uses.
/// What `line` says itself is left to it.
async fn answers_before_speech(em: &Emergency, t3: &dyn CoverT3, side: &dyn Side, line: &str) {
    let generation = em.generation.load(Ordering::Acquire);
    let Some(thread) = em.state.lock().unwrap().thread.clone() else { return };
    let sent: Vec<String> = em.sent.lock().unwrap().iter().rev().filter(|(to, _)| *to == thread).take(SENT_READ).map(|(_, m)| m.clone()).collect();
    let mut turn = None;
    for message in sent {
        match t3.turn(&thread, &message).await {
            Ok(Some(t)) if t.ended => break,
            // A message T3 queued as a later run is a turn of one input: the one before it is looked at.
            Ok(Some(t)) if t.inputs > 1 => { turn = Some(t); break; }
            Ok(_) => {}
            Err(e) => eprintln!("emergency: the speaking turn is unreadable: {e:#}"),
        }
    }
    let Some(t) = turn else { return };
    if em.generation.load(Ordering::Acquire) != generation || !matches!(em.phase(), Phase::Covering) { return; }
    let line = [line.to_owned()];
    let fresh = {
        let mut seen = em.replied.lock().unwrap();
        let (mut earlier, mut fresh) = (vec![], vec![]);
        let mut at = vec![];
        for (p, x) in &t.early {
            if agent::reply::unsaid(x, &line).is_some() && first_said(&mut seen, &thread, Some(&t.run), x) {
                // ---- dup1214 ---- a message is named only when words of its own go out.
                if let Some(left) = not_repeated(x, &earlier).and_then(|left| agent::reply::unsaid(&left, &line)) {
                    fresh.push(left);
                    at.push(*p);
                }
            }
            earlier.push(x.clone());
        }
        if !fresh.is_empty() { seen.insert(format!("early:{thread}:{}", t.run)); }
        (fresh, at)
    };
    let (fresh, at) = fresh;
    // ---- dup1214 ---- the messages passed on, named before `judge` takes their positions.
    let origin: Vec<String> = at.iter().map(|p| reply_origin(&thread, *p)).collect();
    // ---- chat1214 ---- passed on: replies in the chat, whatever the mirror reads first.
    if !fresh.is_empty() { em.judge(&thread, at, true); }
    if fresh.is_empty() { return; }
    // A steered turn contains multiple inputs. Its early lines have no unique owner. bed-1215: marked early only for
    // this call, and cleared however it returns (`relay_early_reply`).
    crate::remote::relay_early_reply(&t.run, || side.reply_from(&fresh.join("\n\n"), &origin));
    // A reply puts Working out (`agent_final_answer`); this run works on.
    if em.runs.load(Ordering::Acquire) > 0 { side.working(true); }
}
/// Bug note 2026-12-15T02-53-07 (review of the first fix, 15 Dec: a result said with `speak`, then NO_REPLY, came back
/// as unheard): the relay input of the one task result the relay's turn speaking now answers, only when that is
/// certain. The relay covers; of the task results open (each its own notice: a message folding several names none),
/// the one whose turn T3's timeline shows running, with no other input in it. Other open inputs queued as later turns
/// do not matter (integrated review, 15 Dec: a queued second input broke the link); a steer the model could have read
/// is in the turn it reads, so it names none. A queued turn, an ended one, an unreadable timeline, a partial count, a
/// result no longer open after the read: none. Its `speak` line is then that result's reply, and only its playback (or
/// his own quiet) counts for it (`bridge::Tools::speak_answers`); queued or sent is never heard.
async fn speaking_result(em: &Emergency, t3: &dyn CoverT3) -> Option<String> {
    if !matches!(em.phase(), Phase::Covering) { return None; }
    let thread = em.state.lock().unwrap().thread.clone()?;
    let results: Vec<(String, String)> = {
        let open = em.open.lock().unwrap();
        let sent = em.sent_inputs.lock().unwrap();
        open.iter().filter(|r| r.kind == "result").filter_map(|r| {
            let message = sent.iter().rev().find(|(t, id, _, _)| *t == thread && *id == r.id)?.2.clone();
            Some((r.id.clone(), message))
        }).collect()
    };
    for (input, message) in results {
        let Some(turn) = t3.turn(&thread, &message).await.ok().flatten() else { continue };
        if turn.ended || !t3.running_status(&thread, &turn.run).await.0 { continue; }
        // The running turn: it alone decides. Anything steered in with the result, or a count it cannot establish.
        if turn.inputs != 1 { return None; }
        let still = em.open.lock().unwrap().iter().any(|r| r.id == input && r.kind == "result");
        return still.then_some(input);
    }
    None
}
/// Text shorter than this before a steered turn's later tool calls is narration, never an unsaid answer.
const UNSAID_MIN: usize = 60;
/// The note for the relay when a steered turn wrote text that was never spoken because tool calls came after it.
pub(crate) fn unsaid_note(text: &str) -> String {
    // One line: quoted words that begin a line could read as a transcript line, his words.
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("{UNSAID_NOTE} in an earlier turn that took more than one message you wrote this between tool calls, and it was not spoken. If {} still needs it, say it now: {}", agent::identity::user(), bounded(&text, 600))
}
/// The head of that note as the relay reads it: Heimdall's words, never Toby's.
const UNSAID_NOTE: &str = "[Heimdall] This was not said:";
/// The notes kept for one thread until a relayed input carried them (`Running::deliver`).
const UNSAID_KEEP: usize = 8;
/// One item of a relay thread's timeline, as the mirror reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item { pub position: u64, pub kind: String, pub text: String, pub status: String }
/// Pages the mirror reads per pass (100 items each); a longer backlog continues on the next pass.
const MIRROR_PAGES: usize = 20;
/// ---- chat1214 ---- How many settled relay messages are remembered (`Emergency::said`): far more than a mirror pass
/// leaves behind.
const SAID_KEEP: usize = 2048;
/// The id of a mirrored relay message that was working text, never said to Toby (`Said::Working`), after
/// `EMERGENCY_COVER`: `working:mirror:<thread>:<position>:<part>`. Pi's context reads it whole as any message; the chat
/// shows only the others (`chat_history`).
const WORKING_MIRROR: &str = "working:mirror:";
/// Whether a context notice's id is a mirrored message of working text (`WORKING_MIRROR`).
pub(crate) fn working_mirror(id: &str) -> bool {
    id.strip_prefix(agent::notice::EMERGENCY_COVER).is_some_and(|r| r.starts_with(WORKING_MIRROR))
}
/// One mirrored message is at most this long per context entry; a longer one goes in as consecutive parts, whole.
const MIRROR_PART: usize = 64 * 1024;
/// One mirror pass's bound when the agent's model is unknown: a 128K-token budget at four bytes a token.
pub(crate) const MIRROR_BUDGET: usize = 4 * 128 * 1024 * 2 / 5;
/// A release counts as the end of a relay when its thread was set aside this recently (`handover_note`).
const HANDOVER_WINDOW_MS: u64 = 60_000;
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Run {
    /// Still running when the wait ended: it answers.
    Working,
    /// Ended with this reply.
    Completed(Option<String>),
    /// Failed, interrupted, or ended with nothing but a provider error.
    Failed(String),
}
#[cfg(feature = "relay-only")]
const MISSING_CODEX_HOST: &str = "Codex could not start its tool host (codex-code-mode-host).";

#[cfg(feature = "relay-only")]
fn missing_codex_host(reply: &str) -> bool {
    let line = reply.to_ascii_lowercase();
    line.contains("codex tool host is missing")
        || line.contains("codex-code-mode-host: host executable was not found")
        || (line.contains("codex-code-mode-host") && line.contains("no such file or directory"))
}

/// Is the agent answering again? One tiny request or a sign-in check, never a turn (`ProviderProbe`).
#[async_trait]
pub trait MainProbe: Send + Sync {
    async fn probe(&self, model: Option<&agent::provider::ApiModel>) -> std::result::Result<(), String>;
}
/// The app around the controller: the island, Heimdall's voice, his conversation and the supervisor.
pub trait Side: Send + Sync {
    fn cue(&self, cue: ui::HealthCue);
    /// The notch indicator and the menu's Background Tasks pause.
    fn indicator(&self, state: ui::RelayIndicator);
    /// One line in Heimdall's voice.
    fn say(&self, text: &str);
    /// Context in the agent's conversation, no turn (an `emergency-cover:` outbox notice).
    fn record(&self, id: &str, text: &str);
    /// The most one mirror pass puts in Pi's conversation, in bytes: 40% of the built-in agent's budget (bug note
    /// 2026-11-08T02-03-47). Messages go in whole (total continuity); only a backlog no request could hold keeps its
    /// newest items and names the older ones in one pointer line. The switch back fits the rest (`Outcome::Handover`).
    fn mirror_budget(&self) -> usize { MIRROR_BUDGET }
    /// End the hold; with `back`, the agent's next turn starts with it (a hand-back), without, nothing starts (Agent off).
    fn release(&self, back: Option<String>);
    /// Input that reached the relay as the relay ended: nobody covers it, so it wakes the agent.
    fn late(&self, r: &Relayed);
    /// Input the relay had not finished when Toby switched back to the agent: it wakes the agent, which finishes it.
    fn unfinished(&self, r: &Relayed) { self.late(r) }
    /// ---- relay turns ---- Text of a steered turn that was not said (`unsaid_note`, bug note 2026-11-21T20-24-03), for
    /// Heimdall's record. The relay itself gets it with its next relayed input (`Running::deliver`): a context notice
    /// never reaches its thread (merged review B2).
    fn unsaid(&self, _note: &str) {}
    /// The conversation (oldest first, bounded to `bytes`), the plan, and the T3 work Heimdall follows.
    fn context(&self, bytes: usize) -> (String, String, String);
    /// Toby's words went to the relay: the island's send arrow.
    fn sent(&self);
    /// A relay run works (true) or every one has ended (false): the island's working state.
    fn working(&self, on: bool);
    /// A relay run's final reply: spoken and shown like Pi's (`Tools::agent_final_answer`).
    fn reply(&self, text: &str);
    /// ---- dup1214 ---- `reply` for text that is the relay's messages `origin` (`reply_origin`: their mirror notices'
    /// ids without the part). Its spoken copy names them, so the chat keeps one row per message (bug note
    /// 2026-12-14T17-34-11).
    fn reply_from(&self, text: &str, _origin: &[String]) { self.reply(text) }
    /// Bug note 2026-12-15T02-53-07 (review of the second fix): the task result of relay input `input` was assigned to
    /// a relay turn that ended saying nothing after it (`silent_after`): an explicit miss, given once
    /// (`bridge::Tools::answer_missed`).
    fn result_missed(&self, _input: &str) {}
    /// A Heimdall tool call the relay made, with its result: the pull-down's rows, as the same call of Pi's makes them
    /// (T3 reports no tool events; bug note 30 Oct 03:00).
    fn tool_call(&self, _name: &str, _args: &Value, _result: &std::result::Result<String, String>) {}
    /// ---- dup1214 ---- `tool_call` naming the call (`chat_history::speak_call` of its action id, for a `speak`): the
    /// chat keeps one row per call, whatever its words.
    fn tool_call_as(&self, name: &str, args: &Value, result: &std::result::Result<String, String>, _call: Option<&str>) { self.tool_call(name, args, result) }
    /// Emergency mode: background model work pauses quietly (`Some`, the quota's reset when known) or resumes (`None`).
    fn pause_background(&self, reset: Option<Option<u64>>);
    /// No relay can drive Heimdall: the island's triangle and the local engine's offer.
    fn no_relay(&self, reset: Option<u64>);
    /// The main model works again after the local fallback: Toby is asked whether the agent goes back to it.
    fn restore_model(&self, model: &agent::provider::ApiModel);
    /// The Claude models relay mode can run, from T3's live catalog (Agent ▸ Model ▸ Claude Code subscription).
    fn relay_models(&self, _models: Vec<ui::RelayModel>) {}
    /// The harness instances background jobs can run on, from the same catalog (Background Tasks ▸ Model's T3
    /// providers, `background_call::t3::publish_catalog`).
    fn t3_instances(&self, _instances: Vec<ui::T3Instance>) {}
    /// A card or line in the pull-down (the recovery choice, the return question, the waiting line).
    fn notice(&self, _card: ui::agent_notice::AgentNotice) {}
    fn dismiss(&self, _id: &str) {}
    /// The local engine when it is on this Mac: its model ready, or still to download (`rec::Local`).
    fn local_engine(&self) -> Option<rec::Local> { None }
    /// A T3 account's limit or balance is spent until `reset_ms` (when known): background helpers on it move off too
    /// (bug note 2026-11-02T14-47-41, `background_gate::quota_spent` on "t3:<instance>").
    fn account_spent(&self, _instance: &str, _reset_ms: Option<u64>) {}
    /// Toby stays on the replacement: relay mode on that account and model becomes his setting (the menu's actions).
    fn keep_relay(&self, _route: &Route) {}
    /// ---- t3native ---- Asks the harness engine to move `thread` (or resume it in place) out of its outage.
    #[cfg(feature = "relay-only")]
    fn move_relay(&self, _thread: &str, _route: &Route, _at_ms: u64) {}
    /// ---- t3native ---- Takes that ask back.
    #[cfg(feature = "relay-only")]
    fn drop_move(&self, _thread: &str) {}
    /// ---- night1130 relay-switch ---- The relay on `thread` goes to another app in a new thread (`Running::hop`).
    #[cfg(feature = "relay-only")]
    fn hopping(&self, _thread: &str, _route: &Route) {}
    /// ---- t3native ---- "Move anyway": the ask made at `at_ms` stops the live work that holds it.
    #[cfg(feature = "relay-only")]
    fn force_move(&self, _thread: &str, _at_ms: u64) {}
    /// ---- t3native ---- The Claude accounts' own sign-in.
    #[cfg(feature = "relay-only")]
    fn accounts(&self) -> Arc<dyn crate::account_watch::Accounts> { Arc::new(crate::account_watch::NoAccounts) }
    // ---- night1206 fallback ----
    /// He said yes to a cloud model while the local relay model does not answer: remembered as a setting
    /// (`Settings::local_cloud_fallback`), so later stalls fall back without asking.
    fn remember_cloud_fallback(&self) {}
    // ---- end ----
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase { Off, Starting, Covering, NoCover, Trial, Local, Choosing }
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct State {
    phase: Phase,
    #[serde(default)]
    reason: Reason,
    cause: Option<Value>,
    since_ms: u64,
    thread: Option<String>,
    harness: Option<String>,
    #[serde(default)]
    served_model: Option<String>,
    failed_probes: u32,
    next_probe_ms: u64,
    /// The last relay thread and when it stood down: a new relay within `REUSE_MS` goes back to it.
    last_thread: Option<(String, String, u64)>,
    /// What the relay did through the CLI, one line each (for the agent's "while you were down").
    did: Vec<String>,
    model: Option<agent::provider::ApiModel>,
    /// The thread and harness being tried while it shows it answers (`status` names them before `covering`).
    #[serde(default)]
    trying: Option<(String, String)>,
    /// The main model while the local engine stands in (`Emergency::local_fallback`).
    #[serde(default)]
    fallback: Option<agent::provider::ApiModel>,
    /// The relay thread and the last of its timeline positions mirrored into Pi's session (`mirror`).
    #[serde(default)]
    mirrored: Option<(String, u64)>,
    /// The T3 model relay mode asked for when it last started (`Options::relay_model`): a new choice moves the relay;
    /// a model T3 does not list, or a harness that stood in for Claude, does not restart it again.
    #[serde(default)]
    asked: Option<String>,
    /// The account relay mode asked for when it last started (`Options::relay_account`).
    #[serde(default)]
    asked_account: Option<String>,
    /// The account and model the relay runs on now.
    #[serde(default)]
    route: Option<Route>,
    /// What Toby had before a failure: offered back when it works again, never switched to by itself.
    #[serde(default)]
    original: Option<Original>,
    /// What failed, for the search order.
    #[serde(default)]
    failed: Option<routing::Failed>,
    /// The open recovery card (`Phase::Choosing`).
    #[serde(default)]
    choice: Option<rec::Open>,
    /// Toby chose to wait for the original (or for the local model to start): no relay is searched for.
    #[serde(default)]
    waiting: bool,
    /// The open return question; asked once (silence keeps the replacement).
    #[serde(default)]
    return_asked: Option<String>,
    /// The original works and Toby is asked as soon as no relay run works (`Msg::Idle`).
    #[serde(default)]
    return_ready: bool,
    /// Toby chose to go back while a run worked: it happens when the runs end.
    #[serde(default)]
    going_back: bool,
    /// The account and model of `last_thread` (a reused thread keeps its route; review 2 Nov: without it the relay
    /// ran with no route, and its failure took the stale built-in agent for the original).
    #[serde(default)]
    last_route: Option<Route>,
    /// Accounts whose limit or balance a failed run reported spent, with the reset T3 gave (bug note
    /// 2026-11-02T14-47-37): left out of the search and the cards until then, and the original's next check.
    #[serde(default)]
    spent: Vec<Spent>,
    /// Each Heimdall tool's definition digest (`tool_digests`) as the relay thread last learned them. A thread outlives
    /// Heimdall's restarts, and Claude keeps a definition it loaded in its conversation: after an update the thread
    /// is told which tools changed (bug note 2026-11-02T23-28-44: plan_edit without `quote` four hours after it had one).
    #[serde(default)]
    tools: std::collections::BTreeMap<String, String>,
    /// The thread `tools` belongs to: a thread reused within `REUSE_MS` keeps what it learned (fresh review, 3 Nov: an
    /// update between its stand-down and its reuse was never told).
    #[serde(default)]
    tools_thread: Option<String>,
    /// Merged review B3: the standing rules each recent relay thread has (its thread, `rules_version`), by its brief or
    /// by one update (`deliver`). A thread without this build's rules still gets the old envelope, which repeats them
    /// on every message. A build from before this field ignores it and sends that envelope to every thread.
    #[serde(default)]
    rules: Vec<(String, String)>,
    // Store only digests, never private instructions. Independent revisions keep a private
    // edit from replaying every standing rule or the task completion reminder.
    #[serde(default)]
    private_rules: Vec<(String, String)>,
    #[serde(default)]
    result_rules: Vec<(String, String)>,
    /// Merged review B2: (thread, note) of text that was not said, until a relayed input carried it into that thread.
    #[serde(default)]
    unsaid: Vec<(String, String)>,
    /// night1114 relay: the relay thread its account's failure stopped, kept so the relay carries on in it (its whole
    /// conversation) once that account works again (bug note 2026-11-13T10-57-01).
    #[serde(default)]
    resume: Option<Resume>,
    /// ---- t3native ---- The relay's outage while the user chooses where it goes (`outage`).
    #[cfg(feature = "relay-only")]
    #[serde(default)]
    outage: Option<outage::Outage>,
    /// ---- t3native ---- The warnings ahead already spoken (`outage`, `account_watch`).
    #[cfg(feature = "relay-only")]
    #[serde(default)]
    warned: Vec<String>,
    /// ---- t3native ---- What outlives an outage (`outage`).
    #[cfg(feature = "relay-only")]
    #[serde(default)]
    relay_memory: outage::Memory,
}
// Continuing the stopped relay thread (bug notes 2026-11-13T10-54-06, 10-57-01, 10-58-09)
/// The relay thread a failure of its account stopped: Toby's choice to wait for that account (or a search that picks
/// it again) continues it instead of opening a new thread. A new one only when it cannot continue, said with why.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Resume {
    thread: String,
    harness: String,
    route: Option<Route>,
    /// Its last mirrored timeline position.
    mirrored: u64,
    /// When it stopped.
    at_ms: u64,
    /// Sends T3 refused in a row (the thread unreachable): after `RESUME_SEND_TRIES` it counts as gone.
    #[serde(default)]
    send_errors: u32,
    /// Fresh review S3 (night 1114): a note already went into it and its run failed. Later tries test the account in a
    /// throwaway check thread first (`account_check`); the kept thread gets a note only once a run has answered.
    #[serde(default)]
    noted: bool,
}
/// How a try to continue the stopped thread ended.
#[derive(Debug, PartialEq)]
enum Resumed {
    /// It answers again: it covers, and the held input follows.
    Yes,
    /// Nothing to continue, or another account or model was asked for.
    NotHere,
    /// Its account still fails (the run failed again, or T3 did not take the message): wait and try again.
    AccountFails(String),
    /// It cannot continue (T3 lost it, or kept refusing it): a new thread. `said` is one plain sentence for Toby's
    /// ears (never a thread id or T3's raw error: fresh review S2); `detail` goes to the log.
    Impossible { said: &'static str, detail: String },
}
/// The title of the throwaway thread that tests a failed account before the kept thread gets another note.
const ACCOUNT_CHECK_TITLE: &str = t3::observer::ACCOUNT_CHECK_TITLE;
/// The first check after Toby chose to wait for his account, and the backoff after each failed one (doubling, at
/// most five minutes): held messages wait seconds, not a scheduled interval (bug note 2026-11-13T10-58-09).
const WAIT_RETRY_MS: u64 = if cfg!(test) { 50 } else { 15_000 };
fn wait_backoff(failed: u32) -> u64 { (WAIT_RETRY_MS << failed.min(5)).min(5 * 60_000) }
/// How `Resumed::AccountFails` begins when T3 did not take the message (no run failed).
const T3_REFUSED: &str = "T3 did not take the message: ";
/// A thread T3 refused this many sends in a row is taken as gone.
const RESUME_SEND_TRIES: u32 = 3;
/// T3's words for a thread that no longer exists or takes no message.
fn thread_gone(error: &str) -> bool {
    let e = error.to_ascii_lowercase();
    ["not found", "not_found", "archived", "deleted", "no such thread", "unknown thread"].iter().any(|p| e.contains(p))
}
/// One account T3 reported spent (`agent::limits`).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Spent { pub instance: String, pub reset_ms: Option<u64>, pub line: String, pub at_ms: u64, #[serde(default)] pub billing: bool }
/// A spent prepaid balance (no reset of its own) counts this long; the next search may try it again.
pub const SPENT_BALANCE_MS: u64 = 6 * 60 * 60_000;
/// A limit without a reset time counts this long (it may have been a passing rate limit).
pub const SPENT_NO_RESET_MS: u64 = 30 * 60_000;
impl State {
    /// `thread` takes over: a new thread loads Heimdall's tools as they are now; a reused one keeps what it learned.
    fn learn_tools(&mut self, thread: &str) {
        if self.tools_thread.as_deref() != Some(thread) { self.tools = tool_digests(); self.tools_thread = Some(thread.into()); }
    }
    /// Whether `thread` has this build's standing rules.
    fn knows_rules(&self, thread: &str) -> bool { self.rules.iter().any(|(t, v)| t == thread && v == rules_version()) }
    /// `thread` has them now: its brief held the prompt, or the update was sent.
    fn learn_rules(&mut self, thread: &str) {
        remember_revision(&mut self.rules, thread, rules_version());
    }
    fn learned_brief(&mut self, thread: &str, private: &str) {
        self.learn_rules(thread);
        remember_revision(&mut self.private_rules, thread, private);
    }
    /// The spent reports that still hold at `now`.
    fn spent_now(&self, now: u64) -> impl Iterator<Item = &Spent> {
        self.spent.iter().filter(move |x| x.reset_ms.map_or(now.saturating_sub(x.at_ms) < if x.billing { SPENT_BALANCE_MS } else { SPENT_NO_RESET_MS }, |r| r > now))
    }
    /// When `instance` is back by its spent report.
    fn spent_until(&self, instance: &str, now: u64) -> Option<u64> {
        self.spent_now(now).filter(|x| x.instance == instance).filter_map(|x| x.reset_ms).max()
    }
    /// Whether the last relay thread's account is reported spent: that thread is not reused (a send there would start
    /// a run on it; fresh review, 2 Nov).
    fn last_route_spent(&self, now: u64) -> bool {
        self.last_route.as_ref().is_some_and(|r| self.spent_now(now).any(|x| x.instance == r.instance))
    }
    /// The live quotas with every account reported spent marked so (`reached`): the search and the cards leave it out.
    fn with_spent(&self, mut quotas: Quotas, now: u64) -> Quotas {
        for x in self.spent_now(now) { quotas.entry(x.instance.clone()).or_default().reached = true; }
        quotas
    }
    /// What Toby had when a failure began, when nothing is remembered: relay mode's account (never the built-in agent
    /// there, bug note 2026-11-02T14-47-34), else the built-in agent.
    fn host(&self) -> Original {
        match self.reason {
            Reason::Chosen => match self.route.clone().or_else(|| label_route(self.harness.as_deref(), None)) {
                Some(r) => Original::Relay(r),
                None => Original::Pi { model: self.model.clone() },
            },
            Reason::Emergency => Original::Pi { model: self.model.clone() },
        }
    }
}
/// A route from a harness line "Claude (claude-opus-5-5)" alone, when T3's catalog cannot name its account: the
/// account is `instance` (relay mode's choice) when known. Its quota is then unknown, so it is never offered back by
/// itself; the card still names it rightly.
fn label_route(harness: Option<&str>, instance: Option<&str>) -> Option<Route> {
    let (name, model) = harness?.strip_suffix(')')?.rsplit_once(" (")?;
    Some(Route { instance: instance.unwrap_or("").into(), driver: String::new(), name: name.into(), model: model.into() })
}
fn executed_model(row: &Value) -> Option<String> {
    row["executedModel"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

fn running_row(rows: &[Value], run: &str) -> (bool, Option<String>) {
    match rows.iter().find(|r| r["runId"] == run && r["status"] == "running") {
        Some(row) => (true, executed_model(row)),
        None => (false, None),
    }
}

impl State {
    fn live_relay(&self) -> Option<(String, String, String)> {
        if self.phase != Phase::Covering { return None; }
        self.thread.as_ref()?;
        let route = self.route.clone().or_else(|| label_route(self.harness.as_deref(), None))?;
        Some((route.instance, route.name, self.served_model.clone().unwrap_or(route.model)))
    }
}
impl Default for State {
    fn default() -> Self { Self { phase: Phase::Off, reason: Reason::Emergency, cause: None, since_ms: 0, thread: None, harness: None, served_model: None, failed_probes: 0, next_probe_ms: 0, last_thread: None, did: vec![], model: None, trying: None, fallback: None, mirrored: None, asked: None, asked_account: None, route: None, original: None, failed: None, choice: None, waiting: false, return_asked: None, return_ready: false, going_back: false, last_route: None, spent: vec![], tools: Default::default(), tools_thread: None, rules: vec![], private_rules: vec![], result_rules: vec![], unsaid: vec![], resume: None, #[cfg(feature = "relay-only")] outage: None, #[cfg(feature = "relay-only")] warned: vec![], #[cfg(feature = "relay-only")] relay_memory: Default::default() } }
}
// ---- t3native (t3-coexist) ----
/// The file that says the switchover's relay thread was taken up once (`continue_installed_relay_once`).
#[cfg(feature = "t3-coexist")]
const CONTINUED: &str = "switchover-continued";
/// The first start after a switchover (Toby, 21 Nov 17:14: "I don't want anything to change"): the installed Heimdall's
/// relay thread, copied with its `emergency/state.json`, is continued. A relay that was covering resumes by itself
/// (`resume`); one that had stood down counts as just stood down, so the start goes back to it (`REUSE_MS`) instead of
/// opening a new thread. Once only (`emergency/switchover-continued`): later starts follow the usual rule.
#[cfg(feature = "t3-coexist")]
fn continue_installed_relay_once(data: &Path, state: &mut State, now: u64) {
    let marker = data.join(em::DIR).join(CONTINUED);
    let Some(thread) = heimdall_emergency::takeover::read(data).filter(|m| m.as_installed()).and_then(|m| m.relay_thread) else { return };
    if marker.exists() { return; }
    if continue_installed_relay(state, &thread, now) { eprintln!("emergency: the switchover's relay thread {thread} is continued"); }
    let _ = std::fs::create_dir_all(data.join(em::DIR)).and_then(|()| std::fs::write(&marker, format!("{thread}\n")));
}
/// `continue_installed_relay_once`'s rule on the state: true when the start will go back to `thread`.
#[cfg(feature = "t3-coexist")]
fn continue_installed_relay(state: &mut State, thread: &str, now: u64) -> bool {
    if state.thread.as_deref() == Some(thread) { return true; }
    if state.thread.is_some() { return false; }
    let harness = state.last_thread.as_ref().filter(|(t, _, _)| t == thread).map(|(_, h, _)| h.clone())
        .or_else(|| state.harness.clone()).unwrap_or_default();
    state.last_thread = Some((thread.to_owned(), harness, now));
    true
}
// ---- end t3native ----
/// The longest a launched harness has to show it answers. It counts as answering at its first sign of life (a CLI
/// call, a real assistant message); a quota-dead one fails in seconds (27 Oct 19:40: the full 90 s was waited).
pub const ANSWER_WAIT: Duration = Duration::from_secs(90);
// ---- night1206 relay (bug note 2026-12-06T13-26-58, point 1) ----
/// The longest a launched relay thread that must check in by a Heimdall tool call (Codex, Grok, OpenCode, Antigravity)
/// may keep its first turn running before Heimdall gives it up as hung. While T3 says that turn runs, no other relay
/// thread starts: a local model on OpenCode (6 Dec, fosta: Qwen 4 35B, 8-bit) spends minutes reading the brief and
/// about 100 tool schemas before its first call, and the old 90 s check dropped it and started thread after thread.
/// A turn that failed is still given up at once, and one that ended without a call after `ANSWER_WAIT`. Shorter than the binding's
/// `TTL_MS`, so the token is still good when the slow call comes.
pub const FIRST_TURN_CAP: Duration = Duration::from_secs(20 * 60);
/// The binding's token is still good when the slowest first call Heimdall waits for comes.
const _: () = assert!(FIRST_TURN_CAP.as_millis() < heimdall_emergency::binding::TTL_MS as u128);
// ---- end ----
/// How often a starting thread is looked at.
const ANSWER_POLL: Duration = if cfg!(test) { Duration::from_millis(50) } else { Duration::from_secs(2) };
/// No harness answered: launch again after this.
pub const RELAUNCH_MS: u64 = if cfg!(test) { 300 } else { 10 * 60_000 };
pub const REUSE_MS: u64 = 2 * 60 * 60_000;
/// After a stand-down the thread's token still takes `end` (and `status`) this long, so its last summary reaches the
/// agent's record instead of being refused (bug note 2026-10-27T02-16-00).
pub const END_GRACE_MS: u64 = if cfg!(test) { 1_500 } else { 2 * 60_000 };
/// A relay run followed at most this long (its final reply is spoken when it ends).
const FOLLOW_MS: u64 = 60 * 60_000;
/// Relayed inputs kept while no thread takes them.
const PENDING: usize = 200;
/// P0 23 Nov 23:19: T3 refuses a `t3_thread_send` message longer than 120,000 characters (JavaScript string length,
/// UTF-16 units). A relay message is cut to this, oldest context first (`fit_message`).
pub(crate) const RELAY_MESSAGE_MAX: usize = 100_000;
/// What the head of a cut message keeps (notes and the oldest lines before the cut marker); the rest is the newest.
const RELAY_HEAD_KEEP: usize = 4_000;
/// What Toby's input always keeps of the message (all of it when shorter), however long the notes before it are: a
/// note too long for the rest is cut, never his message (review 24 Nov).
const RELAY_BODY_KEEP: usize = 20_000;
/// An input T3 answered and turned down this many times (`t3_rejected`; an outage never counts) moves behind the
/// others once, so it never holds them all back (P0 23 Nov 23:19, review 24 Nov).
const SEND_ROTATE_AFTER: u32 = 10;
/// After this many such turn-downs (about an hour at one try per 30 s) an input is given up like a refused one.
const SEND_GIVE_UP_AFTER: u32 = 120;
/// Toby, 15 Nov 10:09 (three steers aborted the relay's compaction at 09:56, lab/compaction-failure-2026-11-15.md):
/// while the relay thread compacts, his words are held, never steered in ("that's the only exception… only for
/// compactions"). Held input looks again this often and goes in, in order, as soon as the compaction has ended.
const HOLD_POLL_MS: u64 = if cfg!(test) { 20 } else { 2_000 };
/// The longest input is held for one compaction (the 09:56 one took 83 s): after it, what is held goes in queued as
/// the next turn, which still cannot abort a compaction T3 shows as running (a stuck item, a lost end).
const HOLD_MAX_MS: u64 = 5 * 60_000;
/// Review n16: input held for a compaction lived only in memory and died with the process. What is still held when the
/// controller stops (quit, restart, a respawn) goes in queued (it cannot abort a compaction); what cannot is kept here,
/// in the relay's private folder, and goes in at the next start (`Running::restore_held`).
const HELD_FILE: &str = "held.json";
/// Saved input older than this at the next start is dropped, not delivered: his words no longer fit the conversation.
const HELD_KEEP_MS: u64 = 30 * 60_000;
/// How long the stop waits for one queued send of held input before it keeps the rest on disk.
const FLUSH_SEND_MS: u64 = 5_000;
/// ---- fix1203 ux ---- How long a parked steer is tried into its run, and how often (`Running::force_steer`); one at a
/// time across the process, so they go in the order sent.
const FORCE_MS: u64 = if cfg!(test) { 3_000 } else { 120_000 };
const FORCE_POLL_MS: u64 = if cfg!(test) { 20 } else { 400 };
/// ---- fix1203 review (opus #4, neon #5) ---- One line T3 parked, forced into its thread's turn (`force_lines`).
struct Force { thread: String, run: String, until_ms: u64, promoted_ms: Option<u64>, last: String }
/// Its thread titles: the T3 observer never follows them (`t3::observer::RELAY_TITLES`).
/// ---- t3native ---- after a switchover the installed Heimdall's titles (`t3::observer::relay_titles`).
fn title() -> &'static str { t3::observer::relay_titles()[0] }
fn title_relay() -> &'static str { t3::observer::relay_titles()[1] }
/// A relay run is being followed: the agent's state reads Working (`bridge::delivery::stopping_window_state`).
pub static RELAY_WORKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

enum Msg {
    Enter(Cause, Option<agent::provider::ApiModel>),
    /// Relay mode on or off, with the switch this choice completes (`Emergency::choose`).
    Choose(bool, Option<(String, bool)>),
    Relay(Relayed),
    Answered,
    End(String),
    HandBack(String, oneshot::Sender<String>),
    Model(Option<agent::provider::ApiModel>),
    Resume,
    RelayModels,
    /// Agent and Model's thinking level changed: reconfigure the active relay thread's `modelSelection` in place.
    ReconfigureEffort,
    /// ---- t3native ---- T3 just became reachable (Setup's Connect): a relay waiting for one starts now, not at its
    /// next 10-minute try (review 20 Nov).
    Retry,
    /// The relay's own account failed (its quota, its sign-in); `true`: a prepaid balance (no reset by itself).
    RelayFailed(Cause, bool),
    /// Toby's answer to a recovery or return card (`""`: dismissed).
    Answer(String, String),
    /// Every relay run has ended.
    Idle,
    /// Bug note 2026-11-14T17-22-39: a relay run settled, with the model it asked for and the one T3 says ran it, the
    /// T3 instance, and the input it answered.
    Served { asked: String, served: String, instance: String, input: Option<String> },
    /// ---- t3native ---- Heimdall T3's harness engine started a run on the relay thread in place (a retry, a resume, a
    /// move to another account or harness): followed and answered like any relay run (integration review 21 Nov, F03).
    /// `failed`: the failed run it continues, whose open input it answers (review r3, neon S5).
    #[cfg(feature = "relay-only")]
    Moved { thread: String, run: Option<String>, failed: Option<String>, instance: String, model: String },
    /// ---- t3native ---- The engine's word on the relay thread after each pass (`outage`).
    #[cfg(feature = "relay-only")]
    Down(String, Box<Option<t3::harness::RelayDown>>),
    /// ---- t3native ---- News of the scan with this id.
    #[cfg(feature = "relay-only")]
    Checked(u64, outage::Found),
    /// ---- t3native ---- The sign-in begun at this time ended, with the account's check when it succeeded.
    #[cfg(feature = "relay-only")]
    SignedIn(u64, std::result::Result<outage::Check, String>),
    /// ---- t3native ---- A login or subscription ends soon.
    #[cfg(feature = "relay-only")]
    Warn(String, String),
    /// ---- t3native ---- A failed run left its input unanswered: it is saved with the held input.
    #[cfg(feature = "relay-only")]
    Stranded,
    /// ---- night1130 relay-switch ---- The outage's pick made at this time goes to another app: a new relay thread.
    #[cfg(feature = "relay-only")]
    Hop(Route, u64),
    /// ---- night1201 network ---- The engine's word on the relay's wait for the network after each pass (`network`).
    #[cfg(feature = "relay-only")]
    Net(String, Option<t3::harness::NetHold>),
}
/// How the relay picks its harness (`Settings::relay_order`, `Settings::relay_skip`).
#[derive(Clone, Debug)]
pub struct Options {
    pub order: Vec<String>,
    pub skip_relay: bool,
    /// Relay mode's T3 model (Agent ▸ Model ▸ Claude Code subscription ▸ a model); `None`: the first T3 lists.
    pub relay_model: Option<String>,
    /// Relay mode's T3 Claude instance (Agent ▸ Model ▸ Claude Code subscription ▸ an account, `Settings::agent_relay_account`);
    /// `None`: automatic.
    pub relay_account: Option<String>,
}
impl Options {
    fn pinned_account(&self) -> Option<&str> {
        self.relay_account.as_deref().filter(|a| *a == "muse" || routing::ultra_only(Some(a)))
    }
    fn permits_recovery(&self, account: &str, model: &str) -> bool {
        self.pinned_account().is_none_or(|a| a == account &&
            (a != "muse" || self.relay_model.as_deref().is_none_or(|m| m == model)))
    }

    /// The model relay mode wants, when `harness` ("Claude (claude-opus-5-5)") runs another one.
    fn wants_other(&self, harness: &str) -> Option<&str> {
        self.relay_model.as_deref().filter(|m| !harness.ends_with(&format!("({m})")))
    }
    /// Toby chose another relay model than the running relay was started with.
    fn moved(&self, asked: Option<&str>) -> bool {
        self.relay_model.is_some() && self.relay_model.as_deref() != asked
    }
    /// Toby chose another relay account than the running relay was started with.
    fn moved_account(&self, asked: Option<&str>) -> bool {
        // ---- t3native ---- review F29: back to Automatic from a Codex or Grok account is a move too (Heimdall T3's
        // Automatic starts with Claude, so the relay on the old account must stand down).
        if crate::edition::RELAY_ONLY { return self.relay_account.as_deref() != asked; }
        self.relay_account.is_some() && self.relay_account.as_deref() != asked
    }
}
/// How long a requested switch waits for the relay start that completes it (a T3 start takes seconds; a switch
/// older than this is no longer news).
const SWITCH_FRESH_MS: u64 = 5 * 60_000;
/// Bug note 2026-12-26T18-15-30: island notice id and cooldown when the harness-owned relay fails to open a provider
/// session or fails repeatedly without an active outage card.
#[cfg(feature = "relay-only")]
pub(crate) const RELAY_FAIL_NOTICE_ID: &str = "relay-session-open-failed";
#[cfg(feature = "relay-only")]
const RELAY_FAIL_NOTIFY_COOLDOWN_MS: u64 = 60_000;
#[cfg(feature = "relay-only")]
pub(crate) fn is_provider_session_open_failure(text: &str) -> bool {
    let low = text.to_ascii_lowercase();
    low.contains("provider session failed to open")
        || (low.contains("failed to open") && low.contains("provider session"))
}
pub struct Emergency {
    data: PathBuf,
    state: Mutex<State>,
    /// The controller's inbox. Swapped for a new channel when a dead controller is replaced (`respawn`).
    tx: Mutex<mpsc::UnboundedSender<Msg>>,
    rx: Mutex<Option<mpsc::UnboundedReceiver<Msg>>>,
    /// How the relay agent runs the CLI and where the protocol is.
    cli: String,
    docs: String,
    options: Mutex<Options>,
    selection: tokio::sync::watch::Sender<()>,
    /// When the relay's token last ran a call: a starting thread that calls has answered.
    last_call_ms: AtomicU64,
    /// Relay runs being followed, and the runs whose reply was already passed on.
    runs: AtomicUsize,
    replied: Mutex<HashSet<String>>,
    /// ---- chat1214 ---- What each settled relay message was, by (thread, timeline position): `true` a reply passed on
    /// to Toby, `false` working text never said (`judge`). The mirror heads each message by it, so the chat shows only
    /// what reached him (bug note 14 Dec 17:15: a scheduled wake's working note showed in the phone chat, its reply
    /// NO_REPLY).
    said: Mutex<std::collections::VecDeque<(String, u64, bool)>>,
    /// ---- chat1214 ---- Messages a hand-off mirrored as working text while their run was cut, before any follower
    /// judged them (`Said::Cut`): (thread, position, mirrored text). One judged a reply later (a follower already settling
    /// when the runs were cut) is recorded again as a reply by the next pass (`promote`), so no answer Toby got is lost
    /// from the chat.
    provisional: Mutex<std::collections::VecDeque<(String, u64, String)>>,
    /// The last relayed messages followed, newest last (thread, T3's message id): where a speaking turn is looked for.
    sent: Mutex<Vec<(String, String)>>,
    /// Bug note 2026-12-15T02-53-07: the same messages with the relayed input each carried (thread, input id, T3's
    /// message id, when it was followed), newest last: the turn a `speak` call answers is found by it
    /// (`speaking_result`), and the speech since it was sent (`spoke`).
    sent_inputs: Mutex<Vec<(String, String, String, u64)>>,
    /// Bug note 2026-12-15T02-53-07 (review of the second fix): the relay's `speak` and `ask` calls (thread, when),
    /// newest last: a turn that called one may have answered anything (`silent_after`).
    spoke: Mutex<std::collections::VecDeque<(String, u64)>>,
    /// The task results each folded message carries (`fold_held`, the network's `held_message`): (its id, their relay
    /// inputs), newest last. A silent turn misses each; nothing it says is credited to any one of them.
    folded: Mutex<std::collections::VecDeque<(String, Vec<String>)>>,
    /// Input the relay thread got whose run has not ended: if Toby switches back to Pi meanwhile, nobody has answered
    /// it (the relay's reply is no longer spoken), so it wakes Pi (Toby, 30 Oct 03:04: a switch must break nothing).
    open: Mutex<Vec<Relayed>>,
    /// A switch Toby asked for that the next relay start completes, with when it was asked (`switch_requested`): the
    /// next brief takes it, so the new thread confirms it once (bug note 2026-11-10T06-19-44).
    /// Review 1111: whether Toby asked (his menu click), or the agent or a file changed the setting itself.
    switched: Mutex<Option<(String, u64, bool)>>,
    /// Bumped whenever a relay ends (hand-back, stand-down, relay off): its run followers stop at once and leave the
    /// island's state and the speech policy to Pi (review 27 Oct).
    generation: AtomicU64,
    /// The saved state held a relay when Heimdall started: the first controller picks it up (`resume`). A relay begun
    /// since then is the controller's own message to handle, never a resume (a startup race otherwise).
    restored: std::sync::atomic::AtomicBool,
    /// One mirror pass at a time.
    mirroring: tokio::sync::Mutex<()>,
    /// Relay role (climb 14 Dec): which thread holds its role (a brief or the reminder, `relay_envelope::role_cue`, went
    /// in since this process started and its last compaction), and the newest compaction already counted. Empty at
    /// every start and when the relay stands down, so a restart or a reactivation cues again.
    role_cued: Mutex<RoleCue>,
    /// `HOLD_MAX_MS`, shorter in tests.
    hold_max_ms: AtomicU64,
    /// ---- review 1201 #1 ---- A provider's network as a test sets it (`network::relay_net_state`), so no test changes
    /// the process-wide state other tests' relays read.
    #[cfg(all(test, feature = "relay-only"))]
    test_nets: Mutex<std::collections::HashMap<agent::net::Provider, agent::net::State>>,
    /// ---- t3native ---- Inputs whose run failed on its account and stayed open for whoever continues them: the run
    /// Heimdall T3's harness engine starts in place answers them (`Msg::Moved`).
    #[cfg(feature = "relay-only")]
    stranded: Mutex<Vec<String>>,
    /// ---- t3native ---- The run each open input went into (`None`: a run whose id T3 did not name), retagged to the run
    /// Heimdall T3's harness engine starts in place when that run claims it: whichever of the engine's move and the
    /// failed run's follower comes first, the input is settled once, by run (review r3, neon S5).
    #[cfg(feature = "relay-only")]
    open_runs: Mutex<std::collections::HashMap<String, Option<String>>>,
    /// ---- t3native ---- When each held or unanswered input arrived (an outage's replay names the time).
    #[cfg(feature = "relay-only")]
    arrived: Mutex<std::collections::HashMap<String, u64>>,
    /// ---- t3native ---- The older inputs a continued run also answers, by the newest one, which is followed: if that
    /// run fails too, they are unanswered again with it.
    #[cfg(feature = "relay-only")]
    carried: Mutex<std::collections::HashMap<String, Vec<Relayed>>>,
    #[cfg(all(test, feature = "relay-only"))]
    test_owned: std::sync::atomic::AtomicBool,
    // ---- bug 2026-12-26T18-15-30 ---- consecutive engine-owned relay failures and last user notification time.
    #[cfg(feature = "relay-only")]
    pub(crate) relay_fail_streak: AtomicUsize,
    #[cfg(feature = "relay-only")]
    pub(crate) last_fail_notify_ms: AtomicU64,
    // ---- night1206 relay ---- `ANSWER_WAIT` and `FIRST_TURN_CAP` in ms, shorter in tests (`set_answer_waits`).
    answer_wait_ms: AtomicU64,
    first_turn_ms: AtomicU64,
    // ---- night1206 fallback ---- (bug note 2026-12-06T13-26-58 point 3) a local relay asks once before the cloud.
    local_hold: Mutex<crate::local_fallback::Hold>,
    // ---- end ----
}
impl Emergency {
    pub fn new(data: &Path, cli: String, docs: String) -> Arc<Self> {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut state: State = std::fs::read(data.join(em::DIR).join("state.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        // A hand-back turn a restart cut off proved nothing: the thread is back on duty until a probe passes.
        if state.phase == Phase::Trial { state.phase = Phase::Covering; }
        // Bug note 2026-11-02T14-47-34: relay mode (Toby's choice) never ran on the built-in agent, so a built-in
        // original there is stale (2 Nov: "Wait for GPT-6.1 Sol" on every card, "back to GPT-6.1 Sol?" three times).
        if state.reason == Reason::Chosen && matches!(state.original, Some(Original::Pi { .. })) {
            eprintln!("emergency: a stale built-in original in relay mode is dropped, with its return question");
            state.original = None; state.return_asked = None; state.return_ready = false; state.going_back = false;
        }
        // ---- t3native ---- the first start after a switchover continues the installed Heimdall's relay thread.
        #[cfg(feature = "t3-coexist")]
        continue_installed_relay_once(data, &mut state, agent::now_ms());
        let restored = std::sync::atomic::AtomicBool::new(!matches!(state.phase, Phase::Off | Phase::Local));
        Arc::new(Self { restored, mirroring: tokio::sync::Mutex::new(()), role_cued: Mutex::new(RoleCue::default()), data: data.into(), state: Mutex::new(state), tx: Mutex::new(tx), rx: Mutex::new(Some(rx)), cli, docs,
            selection: tokio::sync::watch::channel(()).0,
            options: Mutex::new(Options { order: em::default_order(), skip_relay: false, relay_model: None, relay_account: None }), last_call_ms: AtomicU64::new(0),
            runs: AtomicUsize::new(0), generation: AtomicU64::new(0), replied: Mutex::new(HashSet::new()), said: Mutex::new(Default::default()), provisional: Mutex::new(Default::default()), sent: Mutex::new(Vec::new()), sent_inputs: Mutex::new(Vec::new()), spoke: Mutex::new(Default::default()), folded: Mutex::new(Default::default()), open: Mutex::new(Vec::new()), switched: Mutex::new(None),
            hold_max_ms: AtomicU64::new(HOLD_MAX_MS), #[cfg(feature = "relay-only")] stranded: Mutex::new(Vec::new()),
            #[cfg(feature = "relay-only")] open_runs: Mutex::new(Default::default()), #[cfg(feature = "relay-only")] arrived: Mutex::new(Default::default()), #[cfg(feature = "relay-only")] carried: Mutex::new(Default::default()), #[cfg(all(test, feature = "relay-only"))] test_owned: Default::default(), #[cfg(all(test, feature = "relay-only"))] test_nets: Default::default(),
            #[cfg(feature = "relay-only")] relay_fail_streak: AtomicUsize::new(0), #[cfg(feature = "relay-only")] last_fail_notify_ms: AtomicU64::new(0),
            answer_wait_ms: AtomicU64::new(ANSWER_WAIT.as_millis() as u64), first_turn_ms: AtomicU64::new(FIRST_TURN_CAP.as_millis() as u64),
            local_hold: Default::default() /* ---- night1206 fallback ---- */ })
    }
    /// Relay role (climb 14 Dec): `thread` now holds its role (`true`: a brief or the reminder went in), or lost it to a
    /// compaction (`false`, only when it is the thread that held it).
    fn role_known(&self, thread: &str, known: bool) {
        let mut cued = self.role_cued.lock().unwrap();
        if known { cued.held = Some(thread.to_owned()); } else if cued.held.as_deref() == Some(thread) { cued.held = None; }
    }
    /// Relay role: `text` went into `thread` with the reminder in its envelope and T3 took it. The mirror counts a
    /// reminder it reads after a compaction only when it is one of these (local evidence; empty after a restart, when a
    /// spare reminder is safer than a missing one).
    fn role_sent(&self, thread: &str, text: &str) {
        self.role_known(thread, true);
        let mut cued = self.role_cued.lock().unwrap();
        cued.sent.push(text.trim().to_owned());
        let over = cued.sent.len().saturating_sub(ROLE_SENT_KEPT);
        cued.sent.drain(..over);
    }
    /// Relay role: `text` (a thread item) is a reminder this process delivered (`role_sent`).
    fn role_delivered(&self, text: &str) -> bool { self.role_cued.lock().unwrap().sent.iter().any(|s| s == text.trim()) }
    /// Relay role: the mirror read `thread`'s newest completed compaction at `at` (`compacted`). Each position counts
    /// once, however often the mirror reads it again; one with the role in a later message (`cued_after`: the hold path's
    /// reminder or a brief) is already answered.
    /// A reminder or brief recorded after it in the thread is delivered: the thread holds its role, so an input whose
    /// send had no clear answer but went in is not reminded twice.
    fn role_compaction(&self, thread: &str, (at, cued_after): (u64, bool)) {
        let mut cued = self.role_cued.lock().unwrap();
        if cued_after { cued.held = Some(thread.to_owned()); }
        if cued.counted.as_ref().is_some_and(|(t, p)| t == thread && *p >= at) { return; }
        cued.counted = Some((thread.to_owned(), at));
        if !cued_after && cued.held.as_deref() == Some(thread) { cued.held = None; }
    }
    // ---- night1206 fallback ----
    /// The remembered yes to a cloud model while the local relay model does not answer (`Settings::local_cloud_fallback`).
    pub fn set_cloud_fallback(&self, on: bool) { self.local_hold.lock().unwrap().set_cloud_ok(on); }
    // ---- end ----
    /// The harness may have a different HOME even when the app uses its default profile.
    pub fn cli_for(data: &Path) -> String {
        let bin = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.join("heimdall-emergency"))).filter(|p| p.exists())
            .unwrap_or_else(|| "heimdall-emergency".into());
        Self::cli_line(&bin, data)
    }
    fn cli_line(bin: &Path, data: &Path) -> String {
        heimdall_emergency::driver::cli_line(bin, data)
    }
    /// Restoring the incumbent after a failed handover is not a request for a new route.
    pub(crate) fn is_incumbent(&self, account: &str, model: &str) -> bool {
        let s = self.state.lock().unwrap();
        s.phase == Phase::Covering && s.thread.is_some()
            && s.route.as_ref().is_some_and(|r| r.instance == account && r.model == model)
    }
    pub(crate) fn live_relay(&self) -> Option<(String, String, String)> { self.state.lock().unwrap().live_relay() }
    pub fn phase(&self) -> Phase { self.state.lock().unwrap().phase }
    /// ---- chat1214 ---- Notes what the relay messages at `positions` of `thread` were (`said`): a reply passed on, or
    /// working text. A reply stays a reply; working text never overrides it.
    fn judge(&self, thread: &str, positions: impl IntoIterator<Item = u64>, reply: bool) {
        let mut said = self.said.lock().unwrap();
        for p in positions {
            match said.iter_mut().find(|(t, at, _)| t == thread && *at == p) {
                Some(e) => e.2 |= reply,
                None => said.push_back((thread.to_owned(), p, reply)),
            }
        }
        while said.len() > SAID_KEEP { said.pop_front(); }
    }
    /// A completed turn of `thread`, settled: its working text never said; its replies passed on when `passed` (this
    /// follower spoke for it), else left to the follower that did.
    fn judge_turn(&self, thread: &str, t: &Turn, passed: bool) {
        self.judge(thread, t.before_tools.iter().map(|(p, _)| *p), false);
        if passed {
            let said: Vec<u64> = t.replies.iter().filter(|(_, x)| !agent::reply::is_silent(x) && !em::harness_error_reply(x)).map(|(p, _)| *p).collect();
            self.judge(thread, said, true);
        }
    }
    /// What the relay message at `position` of `thread` was, when its turn settled (`judge`).
    fn judged(&self, thread: &str, position: u64) -> Option<bool> {
        self.said.lock().unwrap().iter().find(|(t, at, _)| t == thread && *at == position).map(|e| e.2)
    }
    /// ---- chat1214 ---- Notes a message a hand-off mirrored as working text before it was judged (`provisional`).
    fn provisionally(&self, thread: &str, position: u64, text: &str) {
        let mut p = self.provisional.lock().unwrap();
        if p.iter().any(|(t, at, _)| t == thread && *at == position) { return; }
        p.push_back((thread.to_owned(), position, text.to_owned()));
        while p.len() > SAID_KEEP { p.pop_front(); }
    }
    /// The provisional messages judged since (`judge`), taken out: those judged replies, to record again as replies.
    fn promote(&self) -> Vec<(String, u64, String)> {
        let mut p = self.provisional.lock().unwrap();
        let mut replies = vec![];
        p.retain(|(t, at, text)| match self.judged(t, *at) {
            Some(true) => { replies.push((t.clone(), *at, text.clone())); false }
            Some(false) => false,
            None => true,
        });
        replies
    }
    pub fn reason(&self) -> Reason { self.state.lock().unwrap().reason }
    /// Bind delayed persona notices to the current account, thread and supervisor generation.
    pub(crate) fn persona_destination(&self, epoch: u64) -> Option<String> {
        let s = self.state.lock().unwrap();
        if !matches!(s.phase, Phase::Off | Phase::Covering | Phase::Local)
            || (s.phase == Phase::Covering && s.thread.is_none()) { return None; }
        let model = s.model.as_ref().map(|m| (&m.provider, &m.id));
        let identity = (epoch, s.phase, s.since_ms, &s.thread, &s.route, &s.harness, model);
        Some(heimdall_archive::hash(&serde_json::to_vec(&identity).ok()?))
    }

    pub(crate) fn setup_route(&self) -> Option<String> {
        self.setup_route_for(None)
    }

    fn setup_route_for(&self, thread: Option<&str>) -> Option<String> {
        if !crate::edition::RELAY_ONLY { return None; }
        let s = self.state.lock().unwrap();
        let generation = self.generation.load(Ordering::Acquire);
        if s.phase != Phase::Covering || s.trying.is_some() || thread.is_some_and(|t| s.thread.as_deref() != Some(t)) { return None; }
        let model = s.model.as_ref().map(|m| (&m.provider, &m.id));
        let identity = (generation, s.since_ms, s.thread.as_ref()?, &s.route, &s.harness, model);
        Some(heimdall_archive::hash(&serde_json::to_vec(&identity).ok()?))
    }

    // Only the input accepted by send_tracked can own its final playback. A folded
    // batch borrows its newest input's id, so that id cannot prove which line was answered.
    fn setup_origin(&self, thread: &str, id: &str) -> Option<(String, String)> {
        let route = self.setup_route_for(Some(thread))?;
        let open = self.open.lock().unwrap();
        let mut matches = open.iter().filter(|r| r.id == id);
        let input = matches.next()?;
        if id.is_empty() || matches.next().is_some() || !matches!(input.kind.as_str(), "typed" | "wake" | "answer") {
            return None;
        }
        Some((route, id.to_owned()))
    }

    pub fn covering_thread(&self) -> Option<String> {
        let s = self.state.lock().unwrap();
        (s.phase == Phase::Covering).then(|| s.thread.clone()).flatten()
    }
    /// Relay mode (Toby's choice) is on: a start without it in the settings switches back (bug note 2026-11-08T02-03-47).
    pub fn relay_chosen(&self) -> bool { let s = self.state.lock().unwrap(); s.reason == Reason::Chosen && s.phase != Phase::Off }
    /// The note that stands where a handover cut leaves the older conversation out (bug note 2026-11-08T02-03-47):
    /// where the relay's whole conversation can still be read.
    /// `None` when no relay thread ended with this release (an emergency that never reached a relay): then Pi's own
    /// compaction stays in charge and nothing is cut (review, 8 Nov).
    pub fn handover_note(&self, at_ms: u64) -> Option<String> {
        let ended = self.state.lock().unwrap().last_thread.clone().filter(|(_, _, ended)| at_ms.abs_diff(*ended) <= HANDOVER_WINDOW_MS);
        let thread = Some(ended?.0);
        let context = self.data.join(em::DIR).join(em::CONTEXT);
        let thread = thread.map_or_else(|| "the relay's T3 thread".to_owned(), |t| format!("T3 thread {t}"));
        Some(format!("[Heimdall, {}: you took over from the relay again. The older part of this conversation is left out here, unsummarised, so the rest fits your model's context. The relay's whole conversation is in {thread} (t3_thread_read), the relay's starting brief in {}, and the whole record stays in the session file.]",
            em::clock(at_ms), context.display()))
    }
    /// Input is held (the relay takes it) in these phases.
    pub fn holding(&self) -> bool { matches!(self.phase(), Phase::Starting | Phase::Covering | Phase::NoCover | Phase::Choosing) }
    /// Toby's answer to a recovery or return card (`pipeline/actions.rs`). The local model is switched to by the
    /// pipeline (the menu's own path): its model id comes back here for that.
    pub fn answer(&self, request_id: &str, label: &str) -> Option<String> {
        let local = self.state.lock().unwrap().choice.as_ref().filter(|c| c.request_id == request_id)
            .and_then(|c| c.choices.iter().find(|x| x.label == label)).and_then(|x| match &x.pick { Pick::Local { model } => Some(model.clone()), _ => None });
        self.send(Msg::Answer(request_id.into(), label.into()));
        local
    }
    fn send(&self, msg: Msg) {
        // Bug note 2026-10-27T19-45-00: an emergency sent to a controller nobody ran went nowhere, silently.
        if self.tx.lock().unwrap().send(msg).is_err() { eprintln!("emergency: controller not running; the supervisor starts it again"); }
    }
    /// ---- fix1203 net (bug notes 2026-12-03T18-42-21, 2026-12-03T13-16-21) ---- A relay run failed with `text`: its
    /// account fails (`Msg::RelayFailed`), unless the network is suspect (`network_suspect`): then nothing is marked or
    /// offered, the harness engine probes the host and holds the relay or continues it in place.
    fn relay_run_failed(&self, cause: Cause, billing: bool, text: &str) {
        #[cfg(feature = "relay-only")]
        if self.network_suspect(text) {
            eprintln!("emergency: a relay run failed on the network, not its account; its input is kept: {}", bounded(text, 200));
            crate::harness_t3n::wake();
            return;
        }
        let _ = text;
        let _ = self.tx.lock().unwrap().send(Msg::RelayFailed(cause, billing));
    }
    /// Bug note 2026-12-15T02-53-07 (review of the second fix): the relay called `speak` or `ask` (a line to Toby).
    fn spoke_now(&self) {
        let Some(thread) = self.state.lock().unwrap().thread.clone() else { return };
        let mut spoke = self.spoke.lock().unwrap();
        spoke.push_back((thread, agent::now_ms()));
        while spoke.len() > SPOKE_KEEP { spoke.pop_front(); }
    }
    /// Whether the relay called `speak` or `ask` in `thread` since `since_ms`.
    fn spoke_since(&self, thread: &str, since_ms: u64) -> bool {
        self.spoke_count_since(thread, since_ms) > 0
    }
    /// How many times it did.
    fn spoke_count_since(&self, thread: &str, since_ms: u64) -> usize {
        self.spoke.lock().unwrap().iter().filter(|(t, at)| t == thread && *at >= since_ms).count()
    }
    /// A folded message `id` carries `parts` (`fold_held`, `held_message`): the task results among them are kept for it.
    pub(crate) fn note_folded(&self, id: &str, parts: &[Relayed]) {
        let results: Vec<String> = parts.iter().filter(|r| r.kind == "result").map(|r| r.id.clone()).collect();
        if results.is_empty() { return; }
        let mut folded = self.folded.lock().unwrap();
        folded.retain(|(f, _)| f != id);
        folded.push_back((id.to_owned(), results));
        while folded.len() > FOLDED_KEEP { folded.pop_front(); }
    }
    /// The task results relayed input `id` assigned to the relay: its own when it is one result's notice, those it
    /// carries when it folds several inputs, none otherwise. Read while it is still open.
    fn results_of(&self, id: &str) -> Vec<String> {
        let kind = self.open.lock().unwrap().iter().find(|r| r.id == id).map(|r| r.kind.clone());
        match kind.as_deref() {
            Some("result") => vec![id.to_owned()],
            Some(_) => self.folded.lock().unwrap().iter().rev().find(|(f, _)| f == id).map(|(_, r)| r.clone()).unwrap_or_default(),
            None => vec![],
        }
    }
    pub fn relay(self: &Arc<Self>) -> em::Relay {
        let me = self.clone();
        Arc::new(move |r| me.send(Msg::Relay(r)))
    }
    /// The supervisor saw the agent fail (or fail again during a trial). It holds turns itself, after this: the phase is
    /// `Starting` before the first held input reaches the controller (27 Oct 19:40:05: the unanswered wake the hold
    /// relayed arrived while the phase still read Off, was taken for late input, and started a Pi turn at 19:40:30).
    pub fn enter(&self, cause: Cause, model: Option<agent::provider::ApiModel>) {
        self.begin(Reason::Emergency);
        self.send(Msg::Enter(cause, model));
    }
    /// Toby asked for a switch the relay completes (relay mode on, or another relay model or account): the next relay
    /// thread's first message tells it to confirm the switch once, naming `what` (bug note 2026-11-10T06-19-44).
    /// `by_owner`: Toby's own change (a menu click), not the agent's settings tool or a settings.json edit (review 1111).
    pub fn switch_requested(&self, what: String, by_owner: bool) {
        *self.switched.lock().unwrap() = Some((what, agent::now_ms(), by_owner));
    }
    /// The switch the next `choose` carries to its relay start: only one asked for in the last `SWITCH_FRESH_MS`, taken
    /// once. Review 1111: taken by the choice that follows the request (the restart it caused), never left for a later,
    /// unrelated start to confirm.
    fn take_switch(&self) -> Option<(String, bool)> {
        self.switched.lock().unwrap().take().filter(|(_, at, _)| agent::now_ms().saturating_sub(*at) < SWITCH_FRESH_MS).map(|(what, _, by)| (what, by))
    }
    /// Relay mode on or off (`Settings::agent_relay`). On holds at once, like `enter`.
    pub fn choose(&self, on: bool) {
        // Every start says it; the controller decides in order (review 27 Oct: a stale early return here left relay
        // mode on in the settings with nothing held after a quick Agent off and on).
        let s = self.state.lock().unwrap().clone();
        // The switch this choice completes goes with it (review 1111): a choice that starts no relay drops it.
        let switch = self.take_switch();
        if !on && s.reason != Reason::Chosen { return; }
        if on { self.begin(Reason::Chosen); } else { self.selection.send_replace(()); }
        self.send(Msg::Choose(on, switch.filter(|_| on)));
    }
    fn begin(&self, reason: Reason) {
        let mut s = self.state.lock().unwrap();
        if matches!(s.phase, Phase::Off | Phase::Local) {
            s.phase = Phase::Starting; s.reason = reason; s.since_ms = agent::now_ms(); s.cause = None; s.thread = None;
            self.save(&s);
        }
    }
    /// A turn answered.
    pub fn answered(&self) { if self.phase() == Phase::Trial { self.send(Msg::Answered); } }
    /// Agent off, or the app stopping for good: the relay thread stands down.
    pub fn end(&self, why: &str) { if !matches!(self.phase(), Phase::Off | Phase::Local) { self.send(Msg::End(why.into())); } }
    /// The agent (re)started: a relay that a restart interrupted acts again.
    pub fn resume(&self) { if self.holding() && self.restored.swap(false, Ordering::AcqRel) { self.send(Msg::Resume); } }
    /// The menu opened: T3's Claude models are read again for Agent ▸ Model ▸ Claude Code subscription.
    pub fn refresh_relay_models(&self) { self.send(Msg::RelayModels); }
    /// Agent and Model's thinking level changed: update the running relay thread's `modelSelection` in place.
    pub fn reconfigure_effort(&self) { self.send(Msg::ReconfigureEffort); }
    /// ---- t3native ---- T3 may answer now (`Msg::Retry`).
    pub fn retry_now(&self) { self.send(Msg::Retry); }
    /// ---- t3native ---- The harness engine started `run` on the relay `thread`, now on `instance` and `model`
    /// (`Msg::Moved`).
    #[cfg(feature = "relay-only")]
    pub fn follow_moved(&self, thread: String, run: Option<String>, failed: Option<String>, instance: String, model: String) { self.send(Msg::Moved { thread, run, failed, instance, model }); }
    /// Toby picked another model: probe it soon.
    pub fn model(&self, model: Option<agent::provider::ApiModel>) { if self.phase() != Phase::Off { self.send(Msg::Model(model)); } }
    /// The local-engine offer was taken (`emergency_local`): `from` is the main model to go back to.
    pub fn local_fallback(&self, from: Option<agent::provider::ApiModel>) {
        let mut s = self.state.lock().unwrap();
        s.fallback = from.or_else(|| s.model.clone());
        self.save(&s);
    }
    /// The recovery card's local pick while the relay itself was the agent: no API model to go back to (review 30 Oct:
    /// the idle `agent_model` was offered as "Back to …?" and Yes landed him on a model he was not using).
    pub fn no_fallback(&self) {
        let mut s = self.state.lock().unwrap();
        s.fallback = None;
        self.save(&s);
    }
    /// Toby's No to "Back to …?": the agent stays on the local engine and the stand-in is over (nothing asks again).
    pub fn keep_local(&self) {
        let mut s = self.state.lock().unwrap();
        if s.phase != Phase::Local { return; }
        s.phase = Phase::Off;
        s.fallback = None;
        self.save(&s);
    }
    pub fn configure(&self, options: Options) {
        let mut old = self.options.lock().unwrap();
        let changed = old.relay_account != options.relay_account || old.relay_model != options.relay_model;
        *old = options;
        if changed { self.selection.send_replace(()); }
    }
    // ---- night1206 relay ----
    fn answer_wait(&self) -> Duration { Duration::from_millis(self.answer_wait_ms.load(Ordering::Acquire)) }
    #[cfg_attr(not(feature = "relay-only"), allow(dead_code))]
    fn first_turn_cap(&self) -> Duration { Duration::from_millis(self.first_turn_ms.load(Ordering::Acquire)) }
    /// Tests: `ANSWER_WAIT` and `FIRST_TURN_CAP` scaled down, so "over 90 s" runs in a fraction of a second.
    #[cfg(test)]
    pub(crate) fn set_answer_waits(&self, answer: Duration, first_turn: Duration) {
        self.answer_wait_ms.store(answer.as_millis() as u64, Ordering::Release);
        self.first_turn_ms.store(first_turn.as_millis() as u64, Ordering::Release);
    }
    // ---- end ----
    /// The controller's inbox for a new `run` after the old one died: queued messages went with it (logged).
    pub fn respawn(&self) {
        let mut rx = self.rx.lock().unwrap();
        if rx.is_some() { return; }
        let (tx, new) = mpsc::unbounded_channel();
        *self.tx.lock().unwrap() = tx;
        *rx = Some(new);
        // What the dead one missed is in the saved state: the new one picks it up.
        self.restored.store(true, Ordering::Release);
    }
    /// ---- t3native ---- The harness engine looks after the relay (a test says so for its own controller only: the
    /// process-wide count would reach every other test).
    #[cfg(feature = "relay-only")]
    fn engine_owns(&self) -> bool {
        #[cfg(test)]
        if self.test_owned.load(Ordering::Acquire) { return true; }
        crate::harness_t3n::owns_relay()
    }
    /// ---- t3native ---- Input `id`'s run failed: it and the older ones that run was to answer too (`carried`) are
    /// unanswered, in the order they came.
    #[cfg(feature = "relay-only")]
    fn strand(&self, id: &str) {
        let older = self.carried.lock().unwrap().remove(id).unwrap_or_default();
        let mut open = self.open.lock().unwrap();
        let mut tags = self.open_runs.lock().unwrap();
        let mut stranded = self.stranded.lock().unwrap();
        let (run, at) = (tags.get(id).cloned().flatten(), open.iter().position(|r| r.id == id).unwrap_or(open.len()));
        for (n, r) in older.into_iter().enumerate() {
            tags.insert(r.id.clone(), run.clone());
            if !stranded.contains(&r.id) { stranded.push(r.id.clone()); }
            open.insert(at + n, r);
        }
        if !stranded.iter().any(|s| s == id) { stranded.push(id.to_owned()); }
    }
    /// ---- t3native ---- The inputs failed runs left unanswered, in order, each with its run.
    #[cfg(feature = "relay-only")]
    fn unanswered(&self) -> Vec<(Relayed, Option<String>)> {
        let open = self.open.lock().unwrap();
        let tags = self.open_runs.lock().unwrap();
        let stranded = self.stranded.lock().unwrap();
        open.iter().filter(|r| stranded.contains(&r.id)).map(|r| (r.clone(), tags.get(&r.id).cloned().flatten())).collect()
    }
    fn save(&self, s: &State) {
        let dir = self.data.join(em::DIR);
        let write = || -> Result<()> {
            std::fs::create_dir_all(&dir)?;
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
            agent::runtime::atomic_write(&dir.join("state.json"), &serde_json::to_vec(s)?)
        };
        if let Err(e) = write() { eprintln!("emergency: state not saved: {e:#}"); }
    }
    fn set(&self, f: impl FnOnce(&mut State)) -> State {
        let mut s = self.state.lock().unwrap();
        let previous = (s.thread.clone(), s.harness.clone(), s.route.clone());
        f(&mut s);
        if (&s.thread, &s.harness, &s.route) != (&previous.0, &previous.1, &previous.2) { s.served_model = None; }
        self.save(&s);
        s.clone()
    }
    fn indicator(&self) -> ui::RelayIndicator {
        let s = self.state.lock().unwrap();
        #[cfg(feature = "relay-only")]
        if let Some(o) = &s.outage { return ui::RelayIndicator::Emergency { reset_ms: o.down.until_ms }; }
        // Emergency is the switch only (Toby, 06:30): choosing and searching; a relay that answers runs normally.
        match (s.phase, s.reason) {
            (Phase::Off | Phase::Local | Phase::Trial, _) => ui::RelayIndicator::Off,
            (Phase::Choosing, _) => ui::RelayIndicator::Emergency { reset_ms: reset_of(&s) },
            (Phase::Starting | Phase::NoCover, _) if s.failed.is_some() || s.waiting => ui::RelayIndicator::Emergency { reset_ms: reset_of(&s) },
            (Phase::Covering, _) | (_, Reason::Chosen) => ui::RelayIndicator::Relay,
            _ => ui::RelayIndicator::Emergency { reset_ms: reset_of(&s) },
        }
    }

    /// The controller, until `stop`. One task: every phase change happens here, in order.
    #[allow(clippy::too_many_arguments)]
    pub async fn run(self: Arc<Self>, t3: Arc<dyn CoverT3>, probe: Arc<dyn MainProbe>, side: Arc<dyn Side>, host: Arc<dyn ToolHost>,
                     archive: Arc<dyn TranscriptSearch>, gate: Arc<agent::delivery::DeliveryGate>, mut stop: tokio::sync::watch::Receiver<bool>) {
        let Some(rx) = self.rx.lock().unwrap().take() else { return };
        let mut run = Running { rx, deferred: VecDeque::new(), em: self.clone(), t3, probe, side, host, archive, gate, server: None, token: None, grace_until: None, pending: VecDeque::new(), relaunch_ms: None, retry_ms: None, switch: None, held_since: None, interrupted: HashSet::new(), hold_off: false, queue_all: false, saved_held: None, served_guard: agent::downgrade::Guard::new(), downgrade: None, #[cfg(feature = "relay-only")] call_needed: None, sends: SendLedger::default(), #[cfg(feature = "relay-only")] live: outage::Live::default(), #[cfg(feature = "relay-only")] handover: None, #[cfg(feature = "relay-only")] net: network::NetLive::default(), forcer: None, stopping: stop.clone() };
        // Input held when the last controller stopped goes first (review n16).
        run.restore_held();
        #[cfg(feature = "relay-only")]
        run.outage_restart();
        // A restart in the middle of a relay picks it up now, or when Agent comes on (`resume`).
        if run.gate.load(Ordering::Acquire) && self.restored.swap(false, Ordering::AcqRel) { run.resume().await; }
        run.side.indicator(self.indicator());
        let result = loop {
            let now = agent::now_ms();
            let due = {
                let s = self.state.lock().unwrap();
                let probe = (matches!(s.phase, Phase::Covering | Phase::NoCover) && (s.reason == Reason::Emergency || s.original.is_some()) && s.return_asked.is_none() && !s.return_ready && !s.going_back || s.phase == Phase::Local).then_some(s.next_probe_ms);
                let choosing = s.choice.as_ref().filter(|_| s.phase == Phase::Choosing).map(|c| c.until_ms);
                #[cfg(feature = "relay-only")]
                let outage = run.outage_due(&s);
                #[cfg(not(feature = "relay-only"))]
                let outage: Option<u64> = None;
                [probe, choosing, outage, run.relaunch_ms, run.grace_until, run.retry_ms.filter(|_| !run.pending.is_empty() && s.phase == Phase::Covering)].into_iter().flatten().min()
            };
            let sleep = Duration::from_millis(due.map_or(3_600_000, |d| d.saturating_sub(now)));
            tokio::select! {
                _ = stop.changed() => break true,
                msg = async { match run.deferred.pop_front() { Some(m) => Some(m), None => run.rx.recv().await } } => match msg { Some(m) => run.handle(m).await, None => break false },
                _ = tokio::time::sleep(sleep) => run.timer().await,
            }
            #[cfg(feature = "relay-only")]
            run.outage_left();
            // Held input is on disk while it waits: the process may end without this task's own end (review n16).
            run.save_held();
        };
        // Heimdall stops; the relay (if any) continues at the next start. The token never outlives the process. The
        // inbox goes back for the next run (a respawned controller or the next supervisor). What is still held goes in
        // queued first, or stays on disk for the next start.
        // ---- t3native ---- before anything that waits: the runtime's end waits for a sign-in too.
        #[cfg(feature = "relay-only")]
        run.stop_sign_in();
        run.flush_held().await;
        run.revoke().await;
        if result {
            for msg in run.deferred { self.send(msg); }
            *self.rx.lock().unwrap() = Some(run.rx);
        }
    }
}
fn reset_of(s: &State) -> Option<u64> {
    match s.cause.as_ref().and_then(Cause::from_json) { Some(Cause::Quota { reset_ms, .. }) => reset_ms, _ => None }
}

struct Running {
    rx: mpsc::UnboundedReceiver<Msg>,
    deferred: VecDeque<Msg>,
    em: Arc<Emergency>,
    /// ---- fix1203 review (opus #4, neon #5) ---- The lines T3 parked, forced in order by one task (`force_lines`).
    forcer: Option<mpsc::UnboundedSender<Force>>,
    t3: Arc<dyn CoverT3>,
    probe: Arc<dyn MainProbe>,
    side: Arc<dyn Side>,
    host: Arc<dyn ToolHost>,
    archive: Arc<dyn TranscriptSearch>,
    gate: Arc<agent::delivery::DeliveryGate>,
    server: Option<McpServer>,
    /// The live server's token (`covering` keeps both and only names the real thread).
    token: Option<String>,
    /// An end-only token after a stand-down, until then (`END_GRACE_MS`).
    grace_until: Option<u64>,
    pending: VecDeque<Relayed>,
    relaunch_ms: Option<u64>,
    /// When held input that failed to reach the thread is tried again: fixed at the first failure, so input that keeps
    /// arriving never pushes it back (review 27 Oct).
    retry_ms: Option<u64>,
    /// The switch the `Choose` being handled completes (review 1111): set only while that choice runs, so only the
    /// relay start it causes confirms it.
    switch: Option<(String, bool)>,
    /// Since when input is held because the relay thread compacts (`HOLD_POLL_MS`); `None` while nothing is held.
    held_since: Option<u64>,
    /// Stops whose interrupt already went out ahead of the input held before them.
    interrupted: HashSet<String>,
    /// Toby's Stop came during a compaction: the input held before it goes in without waiting.
    hold_off: bool,
    /// The controller is stopping: held input goes in queued at once, never waiting for a compaction (`flush_held`).
    queue_all: bool,
    /// The ids of `pending` as last saved to `HELD_FILE` (`save_held`), so an unchanged queue is not written again.
    saved_held: Option<Vec<String>>,
    /// Bug note 2026-11-14T17-22-39: one automatic recovery per trigger (`Msg::Served`).
    served_guard: agent::downgrade::Guard,
    /// A recovery the next brief carries: (the dropped input's words, the note that stands for it).
    downgrade: Option<(Option<String>, String)>,
    /// ---- t3native ---- The thread just bound on a harness whose sessions carry no thread id (Codex, Grok): it
    /// answers only with a Heimdall tool call (`answers`), never by a reply alone (integration review 21 Nov, F02).
    #[cfg(feature = "relay-only")]
    call_needed: Option<String>,
    /// Failed sends per held input id (counted only when T3 answered and turned them down), and the ids already moved
    /// behind the others.
    sends: SendLedger,
    /// ---- t3native ---- The outage's checks, sign-in and replay (`outage`).
    #[cfg(feature = "relay-only")]
    live: outage::Live,
    /// ---- night1130 relay-switch ---- The handover the next brief carries (`hop`).
    #[cfg(feature = "relay-only")]
    handover: Option<String>,
    /// ---- night1201 network ---- The relay's wait for the network (`network`).
    #[cfg(feature = "relay-only")]
    net: network::NetLive,
    /// ---- night1206 relay ---- The controller's stop signal, seen inside a long wait for a slow first turn
    /// (`answers`), so a stopped controller never waits it out.
    #[cfg_attr(not(feature = "relay-only"), allow(dead_code))]
    stopping: tokio::sync::watch::Receiver<bool>,
}
impl Running {
    /// Input kept for later; over the cap, the oldest notice makes room, never the user's own words.
    fn push_pending(&mut self, r: Relayed) {
        if self.pending.len() >= PENDING {
            if let Some(i) = self.pending.iter().position(|p| !from_user(&p.kind)) { self.pending.remove(i); }
        }
        self.pending.push_back(r);
    }
    async fn relay_input(&mut self, r: Relayed) {
        // Held as the hand-back or Agent off happened: nobody covers it now (review 27 Oct).
        if matches!(self.em.phase(), Phase::Off | Phase::Trial | Phase::Local) { self.side.late(&r); return; }
        #[cfg(feature = "relay-only")]
        {
            self.em.arrived.lock().unwrap().insert(r.id.clone(), agent::now_ms());
            if self.em.outage().is_some() { return self.outage_input(r); }
            // ---- night1201 network ---- the network is down: kept in order, nothing goes in.
            if r.kind == "stop" && self.net_held() { return; }
            if self.net_input(&r) { return self.push_pending(r); }
        }
        // ---- t3native ---- Toby's own input never waits behind wakes held while Heimdall T3 stays quiet (F07).
        let only_held = !self.pending.is_empty() && crate::listener_guard::wakes_now(&r.kind) && self.pending.iter().all(|p| !crate::listener_guard::wakes_now(&p.kind));
        if self.em.phase() == Phase::Covering && (self.pending.is_empty() || only_held) {
            if let Err(r) = self.deliver(r).await { self.pending.push_back(r); self.retry_ms = Some(self.retry_at()); }
        } else if self.em.phase() == Phase::Covering && self.held_since.is_some() && is_fresh_stop(&r) {
            // Toby's Stop still interrupts during a compaction: at once, then what was held goes in, in order.
            let thread = self.em.state.lock().unwrap().thread.clone();
            if let Some(thread) = thread {
                if let Err(e) = self.t3.interrupt(&thread).await { eprintln!("emergency: Stop did not interrupt the relay run: {e:#}"); }
            }
            self.interrupted.insert(r.id.clone());
            self.push_pending(r);
            self.held_since = None;
            self.hold_off = true;
            self.retry_ms = None;
            while let Some(r) = self.pending.pop_front() {
                if let Err(r) = self.deliver(r).await { if !self.requeue(r) { break; } }
            }
            self.hold_off = false;
        } else {
            self.push_pending(r);
        }
    }
    // A menu change is provisional. Keep the incumbent's input path running while
    // T3 answers. Other controller messages retain their order across the switch.
    #[cfg(feature = "relay-only")]
    async fn during_pick<F: std::future::Future>(&mut self, pick: &tokio::sync::watch::Receiver<()>,
        bound: bool, task: F) -> std::result::Result<F::Output, String> {
        let mut changed = pick.clone();
        let mut stopping = self.stopping.clone();
        tokio::pin!(task);
        loop {
            tokio::select! {
                biased;
                _ = changed.changed() => return Err("selection changed".into()),
                _ = stopping.changed() => return Err("controller stopped".into()),
                result = &mut task => return Ok(result),
                Some(msg) = self.rx.recv() => match msg {
                    Msg::Relay(r) if !bound => {
                        self.relay_input(r).await;
                        self.save_held();
                    }
                    // A threadless session needs the single binding back before it
                    // can use tools. Restore it first, then deliver from the inbox.
                    Msg::Relay(r) if from_user(&r.kind) => {
                        self.deferred.push_back(Msg::Relay(r));
                        return Err("the current relay needs its binding for incoming input".into());
                    }
                    other => self.deferred.push_back(other),
                }
            }
        }
    }
    async fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Enter(cause, model) => self.enter(cause, model).await,
            Msg::Choose(on, switch) => {
                self.switch = switch;
                self.choose(on).await;
                self.switch = None;
            }
            Msg::Resume => self.resume().await,
            Msg::Retry => if self.em.phase() == Phase::NoCover { self.relaunch_ms = Some(agent::now_ms()); },
            Msg::ReconfigureEffort => {
                let s = self.em.state.lock().unwrap().clone();
                if s.phase != Phase::Covering { return; }
                let Some(thread) = s.thread.clone() else { return };
                let Some(r) = s.route.clone().or_else(|| label_route(s.harness.as_deref(), s.asked_account.as_deref())).filter(|r| !r.instance.is_empty()) else { return };
                let h = Harness { instance: r.instance, driver: r.driver, name: r.name, model: r.model };
                if let Err(e) = self.t3.configure(&thread, &h).await {
                    eprintln!("emergency: could not update relay effort on {} ({}): {e:#}", h.name, h.model);
                }
            }
            Msg::RelayModels => match self.t3.catalog().await {
                Ok(catalog) => {
                    // ---- t3native ---- review F27: Agent and Model's list is every T3 agent's (`relay_catalog::RelayCatalog::take`);
                    // a Claude-only list from here would replace it whenever this fetch finished last.
                    if !crate::edition::RELAY_ONLY {
                        self.side.relay_models(em::relay_models(&catalog).into_iter().map(|(id, name)| ui::RelayModel { id, name }).collect());
                    }
                    self.side.t3_instances(crate::background_call::t3::publish_catalog(&catalog));
                }
                Err(e) => {
                    crate::background_call::t3::catalog_unavailable();
                    eprintln!("emergency: T3's model list unavailable: {e:#}");
                }
            },
            Msg::Relay(r) => self.relay_input(r).await,
            Msg::Answered => if self.em.phase() == Phase::Trial { self.finish().await },
            Msg::RelayFailed(cause, billing) => self.relay_failed(cause, billing).await,
            #[cfg(feature = "relay-only")]
            Msg::Moved { thread, run, failed, instance, model } => self.moved_in_place(thread, run, failed, instance, model),
            #[cfg(feature = "relay-only")]
            Msg::Down(thread, down) => self.relay_down(thread, *down).await,
            #[cfg(feature = "relay-only")]
            Msg::Checked(id, found) => self.checked(id, found),
            #[cfg(feature = "relay-only")]
            Msg::SignedIn(at, checked) => self.signed_in(at, checked),
            #[cfg(feature = "relay-only")]
            Msg::Warn(id, text) => self.warn(id, text),
            // The loop saves what is held after every message.
            #[cfg(feature = "relay-only")]
            Msg::Stranded => {}
            #[cfg(feature = "relay-only")]
            Msg::Hop(route, at) => self.outage_hop(route, at).await,
            #[cfg(feature = "relay-only")]
            Msg::Net(thread, hold) => self.relay_net(thread, hold).await,
            Msg::Answer(request_id, label) => self.answer(&request_id, &label).await,
            Msg::Idle => {
                let s = self.em.state.lock().unwrap().clone();
                if s.phase != Phase::Covering { return; }
                if s.going_back { self.go_back().await } else if s.return_ready { self.ask_return().await }
            }
            Msg::Served { asked, served, instance, input } => self.relay_served(&asked, &served, &instance, input).await,
            Msg::End(why) => self.stand_down(&why).await,
            Msg::HandBack(summary, reply) => {
                if self.em.phase() == Phase::Off && self.grace_until.is_some() {
                    // Stood down a moment ago (Agent off): its summary is the record, nothing is handed back.
                    self.side.record(&format!("{}end:{}", agent::notice::EMERGENCY_COVER, agent::now_ms()),
                        &agent::identity::names_only(&format!("[Relay agent, after standing down] {}", bounded(&summary, 2000)), &agent::identity::current()));
                    let _ = reply.send("Recorded for Heimdall's agent. The relay is over; you are done.".into());
                    return;
                }
                if self.em.reason() == Reason::Chosen {
                    let _ = reply.send(if crate::edition::RELAY_ONLY { T3_NO_END.to_owned() } else { format!("Relay mode is {}'s choice: it ends when he switches Heimdall back to his built-in agent. Keep acting for him.", agent::identity::user()) });
                    return;
                }
                if self.em.phase() != Phase::Covering {
                    let _ = reply.send(format!("Nothing to hand back now ({}): Heimdall is not waiting on you.", format!("{:?}", self.em.phase()).to_lowercase()));
                    return;
                }
                let model = self.em.state.lock().unwrap().model.clone();
                match self.probe.probe(model.as_ref()).await {
                    Ok(()) => {
                        // Going back is Toby's choice (06:34): he is asked; the relay acts until he answers.
                        self.em.set(|s| s.did.push(format!("asked to hand back: {summary}")));
                        let _ = reply.send(format!("Heimdall's agent answers again. {} will be asked whether to go back to it once your run ends; keep acting for him until you are told.", agent::identity::user_start()));
                        self.ask_return().await;
                    }
                    Err(e) => {
                        let next = self.em.set(|s| { s.failed_probes += 1; s.next_probe_ms = em::next_probe_ms(&Cause::from_json(s.cause.as_ref().unwrap_or(&Value::Null)).unwrap_or(Cause::NoAnswer), s.failed_probes, agent::now_ms()); s.did.push(format!("asked to hand back: {summary}")); }).next_probe_ms;
                        let _ = reply.send(format!("Heimdall's agent still fails ({}). Keep covering; Heimdall checks again at {}.", bounded(&e, 200), em::clock(next)));
                    }
                }
            }
            Msg::Model(model) => {
                let s = self.em.state.lock().unwrap().clone();
                if s.phase == Phase::Local {
                    // Toby (or the hand-back) picked an API model again: the local stand-in is over.
                    if model.is_some() { self.em.set(|s| { s.phase = Phase::Off; s.fallback = None; }); eprintln!("emergency: the local engine stands down; the agent runs on its model again"); }
                    return;
                }
                if s.reason == Reason::Emergency { self.em.set(|s| { s.model = model; s.next_probe_ms = agent::now_ms() + 5_000; }); }
            }
        }
    }
    /// A restart in the middle of a relay: the same thread acts again with a new token, and in emergency mode the agent
    /// is checked within 30 s (it may have come back while Heimdall was down). Nothing when it already acts.
    async fn resume(&mut self) {
        if self.server.is_some() || !matches!(self.em.phase(), Phase::Starting | Phase::Covering | Phase::NoCover | Phase::Trial | Phase::Choosing) { return; }
        // A restart while the recovery card was open: its minute is over; the search starts now.
        if self.em.phase() == Phase::Choosing {
            let order = self.em.state.lock().unwrap().choice.as_ref().map(|c| c.order.iter().map(Route::harness).collect::<Vec<_>>());
            if let Some(order) = order { return self.search(order).await; }
            self.em.set(|s| s.phase = Phase::Starting);
        }
        let (thread, reason) = { let s = self.em.state.lock().unwrap(); (s.thread.clone(), s.reason) };
        match thread {
            Some(thread) => { self.issue(&thread).await; self.em.set(|s| { s.phase = Phase::Covering; s.next_probe_ms = agent::now_ms() + 30_000; }); }
            // night1114 relay: a restart while Toby waits for his account to continue the stopped thread keeps the wait.
            None if self.em.phase() == Phase::NoCover && { let s = self.em.state.lock().unwrap(); s.waiting && s.resume.is_some() && matches!(s.original, Some(Original::Relay(_))) } => {
                self.em.set(|s| { s.failed_probes = 0; s.next_probe_ms = agent::now_ms() + WAIT_RETRY_MS; });
            }
            None if reason == Reason::Chosen || self.em.phase() == Phase::Starting => { self.start(None).await; }
            None => { let s = self.em.set(|s| { s.phase = Phase::NoCover; s.next_probe_ms = agent::now_ms() + 30_000; }); if !s.waiting { self.relaunch_ms = Some(agent::now_ms()); } }
        }
        if self.em.reason() == Reason::Emergency && self.em.holding() { self.side.pause_background(Some(reset_of(&self.em.state.lock().unwrap()))); }
        self.side.indicator(self.em.indicator());
    }
    async fn enter(&mut self, cause: Cause, model: Option<agent::provider::ApiModel>) {
        let s = self.em.state.lock().unwrap().clone();
        let failed = model.as_ref().map(|m| m.provider.clone());
        if s.reason == Reason::Chosen && s.phase != Phase::Off {
            // The relay is the agent already: Pi's provider failing changes nothing Toby uses.
            eprintln!("emergency: the agent's provider fails ({}), and the relay the user chose answers anyway", cause.sentence());
            return;
        }
        match s.phase {
            Phase::Off | Phase::Starting | Phase::Local if s.thread.is_none() && s.cause.is_none() => {
                let now = agent::now_ms();
                eprintln!("emergency: on: {}", cause.sentence());
                let original = Original::Pi { model: model.clone() };
                self.em.set(|s| { *s = State { phase: Phase::Starting, reason: Reason::Emergency, cause: Some(cause.to_json()), since_ms: now, next_probe_ms: em::next_probe_ms(&cause, 0, now), last_thread: s.last_thread.take(), last_route: s.last_route.take(), spent: std::mem::take(&mut s.spent), rules: std::mem::take(&mut s.rules), private_rules: std::mem::take(&mut s.private_rules), result_rules: std::mem::take(&mut s.result_rules), model, fallback: s.fallback.take(), original: Some(original), ..State::default() }; });
                self.side.cue(ui::HealthCue::Notice { part: ui::Part::Agent, label: cause.island() });
                self.side.indicator(self.em.indicator());
                self.side.pause_background(Some(reset_of(&self.em.state.lock().unwrap())));
                self.offer(routing::Failed { pi_provider: failed, ..routing::Failed::default() }, &cause.sentence()).await;
            }
            Phase::Trial => {
                // The hand-back turn failed: the same thread covers again.
                eprintln!("emergency: the agent failed again after a probe passed: {}", cause.sentence());
                let thread = s.thread.clone();
                let now = agent::now_ms();
                let s = self.em.set(|s| { s.phase = Phase::Covering; s.failed_probes += 1; s.cause = Some(cause.to_json()); s.next_probe_ms = em::next_probe_ms(&cause, s.failed_probes, now); });
                self.side.indicator(self.em.indicator());
                self.side.pause_background(Some(reset_of(&s)));
                match thread {
                    Some(thread) => {
                        self.issue(&thread).await;
                        let _ = self.t3.send(&thread, &format!("Heimdall's agent failed again right after it seemed back: {} You are covering again; Heimdall's tools work again. Heimdall checks again at {}.", cause.sentence(), em::clock(s.next_probe_ms))).await;
                    }
                    None => self.start(None).await,
                }
            }
            // Already covering: a better cause (the quota module's reset time) replaces the old one.
            _ => {
                let s = self.em.set(|s| { if matches!(cause, Cause::Quota { reset_ms: Some(_), .. }) || s.cause.is_none() { s.cause = Some(cause.to_json()); s.next_probe_ms = em::next_probe_ms(&cause, s.failed_probes, agent::now_ms()); } if s.model.is_none() { s.model = model; } });
                self.side.indicator(self.em.indicator());
                self.side.pause_background(Some(reset_of(&s)));
            }
        }
    }
    /// Relay mode on: the thread starts (or the emergency thread stays on as Toby's choice). Off: Pi takes over again,
    /// quietly; what the relay did is in his conversation.
    async fn choose(&mut self, on: bool) {
        let s = self.em.state.lock().unwrap().clone();
        if on {
            match s.phase {
                Phase::Covering | Phase::NoCover if s.reason == Reason::Emergency => {
                    // Toby chose the relay that already covers: it stays, without probes or a hand-back, and moves to
                    // the model he chose if it runs another. Waiting (no relay), it starts now.
                    self.close_cards();
                    self.em.set(|s| { s.reason = Reason::Chosen; s.cause = None; s.original = None; s.failed = None; s.waiting = false; s.return_ready = false; s.going_back = false; });
                    self.side.pause_background(None);
                    if s.phase == Phase::Covering && self.moved(&s) { self.move_relay(&s).await; }
                    if s.phase == Phase::NoCover { self.em.set(|s| s.phase = Phase::Starting); self.start(None).await; }
                }
                // The recovery card is open: an agent restart (the supervisor says `choose` on every start) leaves it;
                // Toby's own pick in the menu answers it.
                Phase::Choosing if s.reason == Reason::Chosen && !self.moved(&s) => {}
                // Toby picked another T3 model for the relay: the thread on the old one stands down, one on the new
                // model takes over (the record and the held input carry on).
                Phase::Covering if self.moved(&s) => self.move_relay(&s).await,
                Phase::Covering => {}
                // night1114 relay: Toby waits for his account to continue the stopped thread; an agent restart (the
                // supervisor's `choose`) keeps that wait instead of opening a new thread.
                Phase::NoCover if s.reason == Reason::Chosen && s.waiting && s.resume.is_some() && !self.moved(&s) => {}
                // Off, Starting, a hand-back trial or the local stand-in: the relay starts, held from now (the
                // supervisor's tick holds a Bridge that is not).
                _ => {
                    self.close_cards();
                    self.em.set(|s| { s.phase = Phase::Starting; s.reason = Reason::Chosen; s.cause = None; s.fallback = None; s.waiting = false; s.original = None; s.failed = None; s.return_ready = false; s.going_back = false; s.resume = None; });
                    self.start(None).await;
                }
            }
            self.side.indicator(self.em.indicator());
            return;
        }
        if s.reason != Reason::Chosen || s.phase == Phase::Off { return; }
        if let Some(thread) = &s.thread {
            let _ = self.t3.send(thread, &agent::identity::tokens(SWITCHED_BACK, &agent::identity::current())).await;
        }
        let _ = std::fs::remove_dir_all(self.em.data.join(em::DIR).join("images")); phone_images::clear(&self.em.data);
        // Pi's conversation mirrors the thread all along: the last of it goes in now, and nothing else is handed over.
        mirror(&self.em, &*self.t3, &*self.side).await;
        self.side.record(&format!("{}end:{}", agent::notice::EMERGENCY_COVER, agent::now_ms()), &format!("[Relay mode over] {} switched Heimdall back to you; the relay's conversation above is yours. Carry on from there.", agent::identity::user_start()));
        // What the relay had not answered yet (a run still working, or input not yet delivered) is Pi's now: it wakes
        // Pi once the hold is off, in order.
        // Toby's Stop cancels what came before it, as it would have for the relay.
        let mut unanswered: Vec<Relayed> = std::mem::take(&mut *self.em.open.lock().unwrap()).into_iter().chain(self.pending.drain(..)).collect();
        if let Some(stop) = unanswered.iter().rposition(|r| r.kind == "stop") { unanswered.drain(..=stop); }
        self.end_runs();
        self.revoke().await;
        self.forget_context();
        self.pending.clear();
        self.relaunch_ms = None;
        self.close_cards();
        self.em.set(|s| { s.phase = Phase::Off; s.reason = Reason::Emergency; s.mirrored = None; if let (Some(t), Some(h)) = (s.thread.take(), s.harness.take()) { s.last_thread = Some((t, h, agent::now_ms())); s.last_route = s.route.clone(); } s.did.clear(); s.cause = None; s.route = None; s.original = None; s.failed = None; s.waiting = false; s.resume = None; });
        *self.em.role_cued.lock().unwrap() = RoleCue::default();
        self.side.release(None);
        for r in &unanswered { self.side.unfinished(r); }
        self.side.indicator(ui::RelayIndicator::Off);
        eprintln!("emergency: relay mode off; the built-in agent answers again{}", if unanswered.is_empty() { String::new() } else { format!(" and takes {} unanswered input(s)", unanswered.len()) });
    }
    /// Relay mode's model changed: the running thread stands down and a thread on the new model takes over.
    async fn move_relay(&mut self, s: &State) {
        // ---- t3native ---- Toby's pick moves the relay in place within its app; night1130 relay-switch: to another app
        // it opens a new relay thread with a handover (bug note 2026-11-30T07-36-39).
        #[cfg(feature = "relay-only")]
        if s.phase == Phase::Covering { return self.menu_hop(s).await; }
        if let Some(thread) = &s.thread {
            let _ = self.t3.send(thread, &agent::identity::tokens(SWITCHED_MODEL, &agent::identity::current())).await;
        }
        mirror(&self.em, &*self.t3, &*self.side).await;
        // What the old thread had not finished goes to the new one first.
        for r in std::mem::take(&mut *self.em.open.lock().unwrap()).into_iter().rev() { self.pending.push_front(r); }
        self.end_runs();
        self.revoke().await;
        self.em.set(|s| { s.phase = Phase::Starting; s.thread = None; s.harness = None; s.last_thread = None; s.mirrored = None; s.resume = None; });
        self.start(None).await;
    }
    /// T3's catalog for choosing the relay's harness. `wait` (a start or move for the user's own choice, nothing failed):
    /// a chosen account the routing cannot lead with yet (not listed, or listed as off) is asked for again, every 2 s
    /// for up to 20 s, once a minute per account. VM run D, 5 Dec: the own server's connect had just turned T3 Code's
    /// OpenCode instance on, T3 had not reloaded its settings when the relay started, and `routing::initial` led with
    /// Claude (not installed) instead of the chosen OpenCode account. A failed re-ask keeps the catalog it had.
    async fn catalog_for(&self, account: Option<&str>, wait: bool) -> Result<Value> {
        static WAITED: Mutex<Option<(String, u64)>> = Mutex::new(None);
        let mut catalog = self.t3.catalog().await?;
        let Some(a) = account.filter(|_| wait) else { return Ok(catalog) };
        if routing::can_lead(&catalog, a) { return Ok(catalog) }
        let now = agent::now_ms();
        if WAITED.lock().unwrap().as_ref().is_some_and(|(w, at)| w == a && now.saturating_sub(*at) < 60_000) { return Ok(catalog) }
        *WAITED.lock().unwrap() = Some((a.to_owned(), now));
        for _ in 0..10 {
            tokio::time::sleep(if cfg!(test) { Duration::from_millis(50) } else { Duration::from_secs(2) }).await;
            match self.t3.catalog().await { Ok(c) => catalog = c, Err(_) => continue }
            if routing::can_lead(&catalog, a) { return Ok(catalog) }
        }
        eprintln!("emergency: the chosen account {a} cannot run in T3 now (not listed, or off)");
        Ok(catalog)
    }
    /// Reuse a thread only within the same app, for the already resolved choice.
    #[cfg(feature = "relay-only")]
    async fn move_in_place(&mut self, thread: String, h: &Harness, options: &Options) -> bool {
        crate::harness_autonomy::ensure_relay_entry(&self.em.data, &h.instance);
        if let Err(e) = self.t3.configure(&thread, h).await { eprintln!("emergency: the relay could not move in place to {} ({}): {e:#}; a new thread takes over", h.name, h.model); return false; }
        let line = match self.bind_for(&thread, &h.instance) {
            Ok(line) => line.unwrap_or_default(),
            Err(e) => { eprintln!("emergency: {}; a new thread takes over", bounded(&e, 300)); return false; }
        };
        eprintln!("emergency: the relay moves in place to {} ({})", h.name, h.model);
        // night1130 relay-switch (bug note 2026-11-30T07-24-00 item 3): a move the engine still checks is superseded.
        t3::harness::moved_by_hand(&thread, agent::now_ms());
        self.side.drop_move(&thread);
        self.moved_by_hand(Route::from(h));
        // ---- composer (bug note 2026-11-28T05-33-41) ---- T3 offers no call that moves its window's composer pick.
        eprintln!("emergency: T3's window may still show the relay's old model in its picker (a pick held in that window outlasts t3_thread_configure); the relay runs on {} ({})", h.name, h.model);
        self.side.cue(ui::HealthCue::Notice { part: ui::Part::Agent, label: rec::composer_may_lag(&Route::from(h)) });
        self.em.set(|st| {
            st.asked = options.relay_model.clone(); st.asked_account = options.relay_account.clone();
            st.harness = Some(format!("{} ({})", h.name, h.model)); st.route = Some(Route::from(h)); st.last_route = Some(Route::from(h));
        });
        let words = agent::identity::tokens(&moved_here(&h.name, &h.model, &line), &agent::identity::current());
        // night1130 relay-switch (bug note 2026-11-30T07-24-00 item 3): its answer is spoken like any relay reply; on 30
        // Nov the 06:55:29 answer after the menu move was written and never said.
        match self.t3.send(&thread, &words).await {
            Ok(run) => self.follow(thread, run, None, false),
            Err(e) => eprintln!("emergency: the moved relay did not take the note: {e:#}"),
        }
        self.side.indicator(self.em.indicator());
        true
    }
    // ---- night1130 relay-switch (bug notes 2026-11-30T07-36-39, 2026-11-30T07-24-00 item 5) ----
    /// 2026-12-21T20-57-30. A ranked fallback is never a menu selection.
    /// Resolve once and leave the incumbent in charge until its replacement checks in.
    #[cfg(feature = "relay-only")]
    async fn menu_hop(&mut self, s: &State) {
        let (options, pick) = {
            let options = self.em.options.lock().unwrap();
            (options.clone(), self.em.selection.subscribe())
        };
        let Some(thread) = s.thread.clone() else { return };
        let Some(from) = s.route.clone().or_else(|| label_route(s.harness.as_deref(), s.asked_account.as_deref())).filter(|r| !r.instance.is_empty()) else {
            self.side.say("I couldn't identify the current relay to switch it safely.");
            return;
        };
        let outage = self.em.outage();
        let em = self.em.clone();
        let acknowledge = || {
            em.set(|st| { st.asked = options.relay_model.clone(); st.asked_account = options.relay_account.clone(); });
        };
        if outage.is_none() && options.relay_account.as_deref() == Some(from.instance.as_str())
            && options.relay_model.as_deref().is_none_or(|m| m == from.model) {
            acknowledge();
            return;
        }
        let t3 = self.t3.clone();
        let lookup = async {
            let catalog = t3.catalog().await.ok()?;
            let live = t3.quotas().await;
            Some((catalog, live))
        };
        let Ok(found) = self.during_pick(&pick, false, lookup).await else { return };
        let target = found.and_then(|(catalog, live)| {
            let quotas = self.em.state.lock().unwrap().with_spent(live, agent::now_ms());
            routing::initial(&catalog, &quotas, &options.order, options.relay_model.as_deref(), options.relay_account.as_deref())
                .into_iter().find(|h| options.relay_account.as_deref().is_none_or(|a| a == h.instance)
                    && options.relay_model.as_deref().is_none_or(|m| m == h.model))
        });
        if pick.has_changed().unwrap_or(true) { return; }
        let Some(h) = target else {
            self.restore_pick(&from, &pick);
            self.side.say("The selected relay is unavailable. I couldn't switch.");
            return;
        };
        if outage.is_none() && h.instance == from.instance && h.model == from.model {
            acknowledge();
            return;
        }
        if t3::harness::same_app(&from.instance, &h.instance) && self.move_in_place(thread, &h, &options).await { return; }
        if pick.has_changed().unwrap_or(true) { return; }
        if let Some(o) = &outage { self.side.hopping(&o.thread, &Route::from(&h)); }
        let why = match &outage { Some(o) => o.down.why.clone(), None => format!("{} picked {} ({}) in Heimdall's Agent menu", agent::identity::user_start(), h.name, h.model) };
        if let Err(e) = self.hop_for(h.clone(), &why, true, Some(&pick)).await {
            if pick.has_changed().unwrap_or(true) || *self.stopping.borrow() { return; }
            eprintln!("emergency: {} ({}) did not take over in a new thread: {}", h.name, h.model, bounded(&e, 300));
            self.restore_pick(&from, &pick);
            if e == MISSING_CODEX_HOST { self.side.say(MISSING_CODEX_HOST); }
            match outage {
                Some(_) => self.hop_failed(&Route::from(&h)),
                None if e == HOP_RESTORE_FAILED => {},
                None => self.side.say(&format!("{} didn't take over; I stay on {}.", h.name, from.name)),
            }
        } else {
            acknowledge();
        }
    }
    #[cfg(feature = "relay-only")]
    fn restore_pick(&self, from: &Route, pick: &tokio::sync::watch::Receiver<()>) {
        {
            let mut options = self.em.options.lock().unwrap();
            if pick.has_changed().unwrap_or(true) { return; }
            options.relay_model = Some(from.model.clone());
            options.relay_account = Some(from.instance.clone());
        }
        self.em.set(|st| { st.asked = Some(from.model.clone()); st.asked_account = Some(from.instance.clone()); });
        self.side.keep_relay(from);
    }
    // T3 may create a thread after the request is superseded. Finish only the
    // already-started RPC, archive its result, and never publish a named grant.
    #[cfg(feature = "relay-only")]
    async fn launch_pick(&mut self, pick: &tokio::sync::watch::Receiver<()>, bound: bool,
        title: &'static str, brief: String, h: Harness, old: Option<String>) -> std::result::Result<(String, Option<String>), String> {
        let port = self.t3.clone();
        let selection = pick.clone();
        let stopping = self.stopping.clone();
        let mut launch = Box::pin(async move {
            anyhow::ensure!(!*stopping.borrow() && !selection.has_changed().unwrap_or(true), "selection changed");
            port.launch(title, &brief, &h).await.inspect_err(|error| {
                // A launch error can echo the entire brief. Only accept the provider's
                // direct refusal and pass a fixed description to the account listener.
                if subscription_refusal(&error.to_string()) {
                    let billing = agent::accounts::GoneReason::Billing;
                    agent::accounts::mark_gone(&h.instance, billing, billing.said(), None, agent::now_ms());
                }
            })
        });
        match self.during_pick(pick, bound, &mut launch).await {
            Ok(result) => result.map_err(|_| "T3 did not open the thread".into()),
            Err(e) => {
                let port = self.t3.clone();
                tokio::spawn(async move {
                    let _ = tokio::time::timeout(Duration::from_secs(120), async move {
                        if let Ok((id, _)) = launch.await {
                            if !id.is_empty() && id != "pending" && old.as_ref() != Some(&id) { let _ = port.archive(&id).await; }
                        }
                    }).await;
                });
                Err(e)
            }
        }
    }
    /// The relay goes to `h`, in another app, in a new T3 thread (Toby, 30 Nov 07:33): the thread it ran in is left as
    /// it is, so T3 never resumes that app's stale session there (on 30 Nov Antigravity resumed its own 9-day-old,
    /// 1,102-step session and took 96 s a step, ten times its fresh speed). The new thread gets Heimdall's whole brief
    /// and a handover: where it came from and why, what runs, and that his recent words are in its context; its first
    /// step is a check-in through Heimdall's tools (either route counts). Only once it has answered does it act: what
    /// nobody answered goes in, and the old thread hears nothing more (a dead account would start a run there). `Err`:
    /// it did not take over; the old thread is the relay again, with its tools.
    #[cfg(feature = "relay-only")]
    async fn hop(&mut self, h: Harness, why: &str, by_hand: bool) -> std::result::Result<(), String> {
        self.hop_for(h, why, by_hand, None).await
    }
    #[cfg(feature = "relay-only")]
    async fn hop_for(&mut self, h: Harness, why: &str, by_hand: bool,
        pick: Option<&tokio::sync::watch::Receiver<()>>) -> std::result::Result<(), String> {
        let stale = || pick.is_some_and(|p| p.has_changed().unwrap_or(true));
        let s = self.em.state.lock().unwrap().clone();
        let old = s.thread.clone();
        // night1130 review 1130 #3: the outage it leaves (its account may be dead for everyone on it).
        let left = self.em.outage().map(|o| o.down);
        let label = format!("{} ({})", h.name, h.model);
        eprintln!("emergency: the relay goes to {label} in a new thread ({why})");
        // Pi's conversation mirrors the old thread up to now: the new thread's context holds all of it.
        let (em, t3, side) = (self.em.clone(), self.t3.clone(), self.side.clone());
        let mirrored = mirror(&em, &*t3, &*side);
        if let Some(p) = pick { self.during_pick(p, false, mirrored).await?; } else { mirrored.await; }
        if stale() { return Err("selection changed".into()); }
        self.handover = Some(handover_note(s.route.as_ref(), old.as_deref(), why, &self.side.context(em::CONTEXT_BYTES).2));
        let (brief, private_revision) = self.brief();
        self.handover = None;
        // A pending grant serves discovery only. Its bearer never becomes a named grant.
        // Keep the incumbent server and its delivery lifetime intact until commit.
        let saved_call_needed = self.call_needed.clone();
        let backup = HopBinding::save(&self.em.data).map_err(|_| "could not preserve the current binding")?;
        let (discovery, _) = self.hop_server().await?;
        let incumbent = old.as_deref().zip(self.server.as_ref()).map(|(id, server)|
            (id.to_owned(), server.url.clone(), server.token.clone()));
        let current = || incumbent.as_ref().map(|(id,url,key)| (id.as_str(),url.as_str(),key.as_str()));
        em::write_hop_connection(&self.em.data, &discovery.url, &discovery.token, "pending", current())
            .map_err(|_| "could not publish relay discovery")?;
        crate::harness_autonomy::ensure_relay_entry(&self.em.data, &h.instance);
        let since = agent::now_ms();
        let title = if self.em.reason() == Reason::Chosen { title_relay() } else { title() };
        // ---- night1206 relay ---- the binding's token rides in the brief (no second message a slow model sees late).
        let ahead = self.bind_ahead_at(&h.instance, &backup.dir)
            .and_then(|line| backup.publish(line.is_some()).map(|_| line).map_err(|_| "could not stage the relay binding".into()));
        let mut made = None;
        let attempt: std::result::Result<_, String> = async {
            let line = ahead?;
            let issued = line.is_some();
            let brief = match line { Some(line) => format!("{brief}\n\n{line}"), None => brief };
            // Launch errors may echo the brief, including its one-time credential.
            if stale() { return Err("selection changed".into()); }
            let (thread, run) = if let Some(p) = pick {
                self.launch_pick(p, backup.saved, title, brief, h.clone(), old.clone()).await?
            } else {
                self.t3.launch(title, &brief, &h).await.map_err(|_| "T3 did not open the thread")?
            };
            if thread.is_empty() || thread == "pending" || old.as_ref() == Some(&thread) {
                return Err("T3 did not return a new relay thread".into());
            }
            made = Some(thread.clone());
            if stale() { return Err("selection changed".into()); }
            let (server, grant) = self.hop_server().await?;
            self.em.set(|st| st.trying = Some((thread.clone(), label.clone())));
            grant.named.store(true, Ordering::Release);
            em::write_hop_connection(&self.em.data, &server.url, &server.token, &thread, current())
                .map_err(|_| "could not publish the candidate grant")?;
            self.bound_ahead(&thread, issued)?;
            // Every replacement must prove scoped tool access, even if its harness
            // can start from a text response when there is no incumbent.
            self.call_needed = Some(thread.clone());
            let stopping = self.stopping.clone();
            let check = Self::check_in(&em, &*t3, &stopping, &thread, run.as_deref(), since, &grant.checked);
            let result = if let Some(p) = pick {
                self.during_pick(p, backup.saved, check).await?
            } else { check.await };
            result.map_err(|e| {
                // A failed candidate is not an outage on the incumbent. Never persist
                // raw setup errors, which can include the one-time binding.
                if let Some(reason) = agent::accounts::gone_reason(&e) {
                    agent::accounts::mark_gone(&h.instance, reason, reason.said(), None, agent::now_ms());
                }
                if e == MISSING_CODEX_HOST { e } else { "the new relay did not check in".into() }
            })?;
            // The check-in can take minutes. Never retire a working endpoint if
            // discovery lost the grant while the candidate was answering.
            let file = self.em.data.join(em::DIR).join(em::CONNECTION);
            let current = std::fs::read(file).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
            if !current.is_some_and(|c| c["thread"] == thread && c["url"] == server.url && c["token"] == server.token) {
                return Err("the candidate connection changed before takeover".into());
            }
            let _guard = em.options.lock().unwrap();
            if stale() { return Err("selection changed".into()); }
            em::write_connection(&self.em.data, &server.url, &server.token, &thread)
                .map_err(|_| "could not finalize the candidate grant")?;
            Ok((thread, run, server, grant))
        }.await;
        drop(discovery);
        let (thread, run, server, grant) = match attempt {
            Ok(t) => t,
            Err(e) => {
                self.em.set(|st| st.trying = None);
                self.call_needed = saved_call_needed;
                let bound = backup.restore().is_ok();
                let restored = match (&old, &self.server, &self.token) {
                    (Some(t), Some(server), Some(token)) if bound =>
                        em::write_connection(&self.em.data, &server.url, token, t).is_ok(),
                    _ => false,
                };
                if !restored {
                    let _ = em::remove_connection(&self.em.data);
                    self.side.say("I couldn't restore the current relay's tool connection.");
                }
                if let Some(t) = made {
                    // A stale candidate cannot use the restored grant. Its archive RPC
                    // must not hold up the new choice or the input that required rollback.
                    if stale() || (pick.is_some() && self.deferred.iter().any(|m| matches!(m, Msg::Relay(_)))) {
                        let port = self.t3.clone();
                        tokio::spawn(async move { let _ = tokio::time::timeout(Duration::from_secs(60), port.archive(&t)).await; });
                    } else { let _ = self.t3.archive(&t).await; }
                }
                return Err(if restored { e } else { HOP_RESTORE_FAILED.into() });
            }
        };
        // Shutdown invalidates outstanding delivery permits before the candidate can act.
        if let Some(previous) = self.server.take() { previous.shutdown().await; }
        self.token = Some(server.token.clone());
        self.server = Some(server);
        self.grace_until = None;
        // It answered: the old thread's open input is the new one's, oldest first, then what was held.
        let mut open = std::mem::take(&mut *self.em.open.lock().unwrap());
        {
            let mut carried = self.em.carried.lock().unwrap();
            let mut all = vec![];
            for r in open.drain(..) { all.extend(carried.remove(&r.id).unwrap_or_default()); all.push(r); }
            open = all;
        }
        self.em.stranded.lock().unwrap().clear();
        self.em.open_runs.lock().unwrap().clear();
        for r in open.into_iter().rev() { if !self.pending.iter().any(|p| p.id == r.id) { self.pending.push_front(r); } }
        self.end_runs();
        if let Some(t) = &old { self.side.drop_move(t); }
        let route = Route::from(&h);
        self.outage_hopped(&route);
        // ---- night1130 review 1130 #3 ---- an account that cannot serve anyone (a lapsed payment, a dead sign-in, a
        // spent quota): every crewmate and task on it follows, as after a move within one app (`t3::harness::follow`).
        if left.as_ref().is_some_and(|d| t3::harness::follow_after_hop(d, &h.instance)) { crate::harness_t3n::wake(); }
        // The old thread is not reused by a later start: it ran on another app.
        self.em.set(|st| {
            st.thread = None; st.harness = None; st.last_thread = None;
            st.route = Some(route.clone()); st.last_route = Some(route.clone()); st.resume = None; st.mirrored = None;
            st.learned_brief(&thread, &private_revision);
        });
        self.em.role_known(&thread, true);
        grant.live.store(true, Ordering::Release);
        eprintln!("emergency: {label} took over in new thread {thread} ({})", if by_hand { "his pick" } else { "the countdown" });
        self.covering(thread, label, run, 0).await;
        Ok(())
    }
    // ---- end night1130 relay-switch ----
    // ---- downgrade (bug note 2026-11-14T17-22-39): T3 served the relay from another model ----
    /// A settled relay run's models: the first difference is said once and the relay moves to a new thread on the
    /// configured model, without the input that triggered it and with a note in its place; a second one soon after
    /// asks Toby instead. Never retries, rephrases or splits the dropped request.
    async fn relay_served(&mut self, asked: &str, served: &str, instance: &str, input: Option<String>) {
        use agent::downgrade::{self as dg, Step};
        // A run on the configured model: the recovery's note has done its work.
        if dg::same(asked, served) { self.served_guard.matched(); self.downgrade = None; return; }
        if self.em.phase() != Phase::Covering { return; }
        eprintln!("emergency: T3 ran the relay on {served}, not {asked}");
        // Review 19 Nov (S7): only a lower tier recovers (drops the input, moves the thread); an unranked pair (a family
        // alias `normalize` does not fold, another provider) is said once; a ranked one that is not lower is only logged.
        let step = self.served_guard.served(asked, served, false);
        if dg::judge(asked, served) != dg::Served::Lower { self.served_guard.matched(); }
        match step {
            Step::Nothing => {}
            Step::Note => self.side.say(&dg::other_model(instance, asked, served)),
            Step::Ask => self.side.say(&dg::again(instance, asked, served)),
            Step::Recover => {
                self.side.say(&dg::announcement(instance, asked, served, input.as_deref()));
                self.downgrade = Some((input.clone(), dg::recovery_note(instance, asked, served)));
                let s = self.em.state.lock().unwrap().clone();
                if let Some(thread) = &s.thread {
                    let _ = self.t3.send(thread, &agent::identity::tokens(DOWNGRADED, &agent::identity::current())).await;
                }
                mirror(&self.em, &*self.t3, &*self.side).await;
                // What the old thread had not finished goes to the new one first, except the dropped input.
                for r in std::mem::take(&mut *self.em.open.lock().unwrap()).into_iter().rev() {
                    if input.as_deref() != Some(r.text.as_str()) { self.pending.push_front(r); }
                }
                self.end_runs();
                self.revoke().await;
                self.em.set(|s| { s.phase = Phase::Starting; s.thread = None; s.harness = None; s.last_thread = None; s.mirrored = None; s.resume = None; });
                self.start(None).await;
            }
        }
    }
    // ---- end downgrade ----
    /// The context file and the first message for this takeover.
    fn brief(&self) -> (String, String) {
        let s = self.em.state.lock().unwrap().clone();
        let cause = s.cause.as_ref().and_then(Cause::from_json);
        let (conversation, plan, tasks) = self.side.context(em::CONTEXT_BYTES);
        // ---- downgrade (bug note 2026-11-14T17-22-39): the dropped input leaves the context; its note stands there ----
        let conversation = match &self.downgrade {
            Some((dropped, note)) => {
                let cut = dropped.as_deref().map_or(conversation.clone(), |d| agent::downgrade::without_last(&conversation, d, note));
                if cut == conversation { format!("{conversation}\n\n{note}") } else { cut }
            }
            None => conversation,
        };
        // ---- end downgrade ----
        let why = match (&s.reason, &cause) {
            (Reason::Emergency, Some(c)) => format!("Heimdall's agent failed at {}: {}", em::clock(s.since_ms), c.sentence()),
            _ => format!("{} chose to run Heimdall's agent as this T3 thread (relay mode).", agent::identity::user_start()),
        };
        let body = format!("# Heimdall's context, {}\n\n{why}\n\n## Conversation, oldest first (the last 100,000 tokens at most)\n\n{}\n\n## Plan\n\n{}\n\n## T3 work Heimdall follows\n\n{}\n",
            em::clock(agent::now_ms()), if conversation.trim().is_empty() { "(nothing recent)" } else { &conversation },
            if plan.trim().is_empty() { "(empty)" } else { &plan }, if tasks.trim().is_empty() { "(none)" } else { &tasks });
        let file = match em::write_context(&self.em.data, &agent::identity::names_only(&body, &agent::identity::current())) {
            Ok(p) => p.display().to_string(),
            Err(e) => { eprintln!("emergency: context file not written: {e:#}"); "(not written; use timeline_search)".into() }
        };
        let tail = em::tail_bytes(&conversation, em::TAIL_BYTES);
        let plan = if plan.len() > em::PLAN_BYTES { em::tail_bytes(&plan, em::PLAN_BYTES) } else { plan };
        // The relay's whole system prompt, filled as Pi's is, goes first (docs/claude-relay.md, "Takeover").
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("heimdall"));
        let (prompt, layer) = agent::relay_prompt::text_with_layer(&exe, &self.em.data, &self.em.cli);
        // A switch Toby asked for: confirmed once by the thread that completes it (never by an emergency takeover).
        // Review 1111: only the start the switch's own choice causes (`Running::switch`), saying who made it.
        let switched = if s.reason == Reason::Chosen { self.switch.clone() } else { None };
        #[allow(unused_mut)]
        let mut text = em::Brief { reason: s.reason, cause: cause.as_ref(), since_ms: s.since_ms, cli: &self.em.cli, docs: &self.em.docs, prompt: &prompt, context: &file, tail: &tail, plan: &plan, switched: switched.as_ref().map(|(w, by)| (w.as_str(), *by)) }.text();
        // ---- night1130 relay-switch ---- a new thread after a move between apps hears why, and checks in first.
        #[cfg(feature = "relay-only")]
        if let Some(h) = &self.handover { text.push_str("\n\n"); text.push_str(h); }
        (text, revision(private_part(&layer)))
    }
    /// Whether a launched (or re-briefed) thread answers: its first CLI call, a new real assistant message, a run that
    /// completed, or a run still working after `ANSWER_WAIT`. A harness error fails it at once.
    async fn answers(&self, thread: &str, run: Option<&str>, before: Option<String>, since_ms: u64) -> std::result::Result<(), String> {
        self.answers_from(thread, run, before, since_ms, &self.em.last_call_ms).await
    }
    #[cfg(feature = "relay-only")]
    async fn check_in(em: &Emergency, t3: &dyn CoverT3, stopping: &tokio::sync::watch::Receiver<bool>,
        thread: &str, run: Option<&str>, since_ms: u64, calls: &AtomicU64) -> std::result::Result<(), String> {
        let began = std::time::Instant::now();
        let answer_wait = em.answer_wait();
        let cap = em.first_turn_cap();
        let mut not_working_since: Option<std::time::Instant> = None;
        loop {
            if calls.load(Ordering::Acquire) >= since_ms { return Ok(()); }
            if *stopping.borrow() { return Err("Heimdall's relay controller stopped while it waited".into()); }
            let working = match t3.outcome(thread, run, Duration::ZERO).await {
                Ok(Run::Working) => true,
                Ok(Run::Failed(reply) | Run::Completed(Some(reply))) if missing_codex_host(&reply) => {
                    // A completed text answer cannot establish the connection. A concurrent check-in wins.
                    if calls.load(Ordering::Acquire) >= since_ms { return Ok(()); }
                    return Err(MISSING_CODEX_HOST.into());
                }
                Ok(Run::Completed(Some(reply))) if subscription_refusal(&reply) => return Err(reply),
                Ok(Run::Failed(e)) => return Err(e),
                Ok(Run::Completed(_)) | Err(_) => false,
            };
            if calls.load(Ordering::Acquire) >= since_ms { return Ok(()); }
            let waited = began.elapsed();
            if working {
                not_working_since = None;
                if waited >= cap {
                    let _ = t3.interrupt(thread).await;
                    return Err(format!("its first turn ran {} minutes with no Heimdall tool call: it was stopped as hung", cap.as_secs() / 60));
                }
            } else {
                let idle = not_working_since.get_or_insert_with(std::time::Instant::now).elapsed();
                if idle >= answer_wait {
                    return Err("no Heimdall tool call came from it: its session did not bind to Heimdall's relay".into());
                }
            }
            tokio::time::sleep(ANSWER_POLL).await;
        }
    }
    async fn answers_from(&self, thread: &str, run: Option<&str>, before: Option<String>, since_ms: u64, calls: &AtomicU64) -> std::result::Result<(), String> {
        let began = std::time::Instant::now();
        let answer_wait = self.em.answer_wait();
        // ---- t3native ---- a relay bound on Codex or Grok answers by a Heimdall tool call only: a reply or a run that
        // ends proves nothing of its MCP connection, and a thread without one must never act as the agent (F02).
        #[cfg(feature = "relay-only")]
        if self.call_needed.as_deref() == Some(thread) {
            // ---- night1206 relay (bug note 2026-12-06T13-26-58, point 1) ---- as on Claude, a first turn T3 says is
            // still running is alive: it is waited for (up to `FIRST_TURN_CAP`), never replaced by another thread. A
            // turn that failed is given up at once; one that ended, or a T3 that does not answer, after `ANSWER_WAIT`;
            // one still running at the cap is stopped first, so its late calls cannot come.
            return Self::check_in(&self.em, &*self.t3, &self.stopping, thread, run, since_ms, calls).await;
        }
        loop {
            if calls.load(Ordering::Acquire) >= since_ms { return Ok(()); }
            let polled = std::time::Instant::now();
            match self.t3.outcome(thread, run, ANSWER_POLL).await {
                Ok(Run::Completed(_)) => return Ok(()),
                Ok(Run::Failed(e)) => return Err(e),
                Ok(Run::Working) => {
                    if let Ok(Some(reply)) = self.t3.latest_reply(thread).await {
                        if Some(&reply) != before.as_ref() && !em::harness_error_reply(&reply) { return Ok(()); }
                    }
                }
                Err(e) if began.elapsed() >= answer_wait => return Err(format!("{e:#}")),
                Err(_) => {}
            }
            if began.elapsed() >= answer_wait { return Ok(()); }
            if let Some(rest) = ANSWER_POLL.checked_sub(polled.elapsed()) { tokio::time::sleep(rest).await; }
        }
    }
    /// ---- t3native ---- A relay on a harness whose MCP sessions carry no T3 thread id (Codex, Grok; review 21 Nov, F02):
    /// a one-time binding for `thread` (the grant must name it) and the words that hand its token to the thread; the
    /// thread then answers only by a tool call (`call_needed`). `Ok(None)` on Claude, whose sessions name their thread.
    /// Review r3 (neon S9): on any other harness the tool call stays required whatever happens, and a binding that could
    /// not be issued (no grant for this thread: its connection was not written) is `Err`, failing the attempt at once.
    #[cfg(feature = "relay-only")]
    fn bind_for(&mut self, thread: &str, instance: &str) -> std::result::Result<Option<String>, String> {
        self.call_needed = None;
        if t3::harness::is_claude(instance) { heimdall_emergency::binding::clear(&self.em.data); return Ok(None); }
        self.call_needed = Some(thread.to_owned());
        // ---- fix1203 ux ---- (bug note 2026-12-03T18-42-24-2) Antigravity's sessions name their thread: no binding
        // message (on 3 Dec it was a second run, 107 ms after the launch, answered "Bound already"); its check-in by a
        // Heimdall tool call is still what makes it the relay.
        if t3::harness::names_thread(instance) { heimdall_emergency::binding::clear(&self.em.data); return Ok(None); }
        match heimdall_emergency::binding::issue_for_relay(&self.em.data, thread, instance, agent::now_ms()) {
            Ok(token) => Ok(Some(format!("[Heimdall] This thread runs on {}.{}", t3::harness::name(instance), t3::harness::bind_line(&token)))),
            Err(e) => Err(format!("no binding for the relay on {}: {e}", t3::harness::name(instance))),
        }
    }
    // ---- night1206 relay (bug note 2026-12-06T13-26-58, point 1) ----
    /// `bind_for` before the launch: the binding is issued for the thread being launched (`mcp::PENDING`), and its line
    /// goes at the end of the brief, the thread's first message. A second message after the launch reached a slow
    /// model only after its first turn (T3 queues a message for a turn that is still reading), so its first Heimdall
    /// call was refused and it told its user the relay was broken. `Ok(None)` on Claude and Antigravity, whose sessions
    /// name their thread; the check-in by a tool call is still required of every harness but Claude (`call_needed`).
    #[cfg(feature = "relay-only")]
    fn bind_ahead(&mut self, instance: &str) -> std::result::Result<Option<String>, String> {
        self.bind_ahead_at(instance, &self.em.data.clone())
    }
    #[cfg(feature = "relay-only")]
    fn bind_ahead_at(&mut self, instance: &str, data: &std::path::Path) -> std::result::Result<Option<String>, String> {
        self.call_needed = None;
        if t3::harness::is_claude(instance) { heimdall_emergency::binding::clear(data); return Ok(None); }
        self.call_needed = Some(heimdall_emergency::mcp::PENDING.to_owned());
        if t3::harness::names_thread(instance) { heimdall_emergency::binding::clear(data); return Ok(None); }
        match heimdall_emergency::binding::issue(data, heimdall_emergency::mcp::PENDING, instance, agent::now_ms()) {
            Ok(token) => Ok(Some(format!("[Heimdall] This thread runs on {}.{}", t3::harness::name(instance), t3::harness::bind_line(&token)))),
            Err(e) => Err(format!("no binding for the relay on {}: {e}", t3::harness::name(instance))),
        }
    }
    /// After the launch, once the grant names `thread`: the check-in is `thread`'s, and a binding issued ahead
    /// (`bind_ahead`) becomes its own. `Err` when the grant does not name it (the binding could never be adopted).
    #[cfg(feature = "relay-only")]
    fn bound_ahead(&mut self, thread: &str, issued: bool) -> std::result::Result<(), String> {
        if self.call_needed.as_deref() == Some(heimdall_emergency::mcp::PENDING) { self.call_needed = Some(thread.to_owned()); }
        if !issued { return Ok(()); }
        heimdall_emergency::binding::adopt(&self.em.data, thread).map_err(|e| format!("no binding for the relay's thread: {e}"))
    }
    // ---- end ----
    /// Find a harness that answers: `list` when given (Toby's pick, or the search order after a failure), else the last
    /// relay thread when it is recent, else the accounts in order (`agent::routing`: relay mode's account first, else
    /// the one whose quota resets soonest; after a failure the same model on another account first). None (or relays
    /// skipped): the local engine is offered.
    async fn start(&mut self, list: Option<Vec<Harness>>) {
        let options = self.em.options.lock().unwrap().clone();
        let reason = self.em.reason();
        // What this start asked for: a later `choose` moves the relay only for a new choice (review 28 Oct: a model
        // T3 no longer lists, or Grok standing in for Claude, restarted the relay on every Pi start).
        if reason == Reason::Chosen { self.em.set(|s| { s.asked = options.relay_model.clone(); s.asked_account = options.relay_account.clone(); }); }
        // ---- fix1203 net (bug note 2026-12-03T13-16-21) ---- the chosen relay's host does not answer: nothing is
        // launched and nothing else is tried; it starts in its own thread once the host answers.
        #[cfg(feature = "relay-only")]
        if reason == Reason::Chosen && list.is_none() && self.start_waits_for_network(&options) { return; }
        // A recovery order can survive a restart and predate the current menu selection.
        let list = list.map(|mut order| {
            if reason == Reason::Chosen { order.retain(|h| options.permits_recovery(&h.instance, &h.model)); }
            order
        });
        // The stopped thread first, when this start is for its account and model.
        let list = match list.as_ref().and_then(|l| l.first()).cloned() {
            Some(first) => match self.continue_stopped(&first).await {
                Resumed::Yes => return,
                // Tried just now and still failing: the rest of the list.
                Resumed::AccountFails(e) => { eprintln!("emergency: {} still fails ({}); trying the rest", first.name, bounded(&e, 200)); list.map(|l| l.into_iter().skip(1).collect()) }
                Resumed::Impossible { said, detail } => { self.new_thread_because(said, &detail); list }
                Resumed::NotHere => list,
            },
            None => list,
        };
        // ---- night1206 fallback ---- what a local relay choice held back from this start (only a yes starts it).
        let mut held_back: Option<Vec<Harness>> = None;
        // ---- end ----
        if !(options.skip_relay && reason == Reason::Emergency && list.is_none()) {
            let (brief, private_revision) = self.brief();
            // A recent thread on another model or account than relay mode's choice is not reused, nor one after a
            // failure (it may be on the failed account).
            let (last, failed, last_instance) = { let s = self.em.state.lock().unwrap(); (s.last_thread.clone(), s.failed.is_some() || s.last_route_spent(agent::now_ms()), s.last_route.as_ref().map(|r| r.instance.clone())) };
            // ---- fix1203 net (bug note 2026-12-03T13-16-21) ---- a chosen account's own last thread is reused too: Agent
            // off and on goes on in the same thread on the same account and model.
            let recent = last.filter(|(_, _, at)| agent::now_ms().saturating_sub(*at) < REUSE_MS)
                .filter(|(_, h, _)| reason != Reason::Chosen || options.wants_other(h).is_none())
                .filter(|_| list.is_none() && options.relay_account.as_deref().is_none_or(|a| last_instance.as_deref() == Some(a)) && !failed);
            if let Some((thread, harness, _)) = recent {
                self.issue(&thread).await;
                // ---- t3native ---- a reused relay on Codex or Grok is bound again (its brief carries the token).
                #[cfg(feature = "relay-only")]
                let instance = self.em.state.lock().unwrap().last_route.as_ref().map(|r| r.instance.clone());
                #[cfg(feature = "relay-only")]
                let bound = match instance.as_deref() { Some(i) => self.bind_for(&thread, i), None => Ok(None) };
                #[cfg(feature = "relay-only")]
                let brief = match &bound { Ok(Some(line)) => format!("{brief}\n\n{line}"), _ => brief.clone() };
                self.em.set(|s| s.trying = Some((thread.clone(), harness.clone())));
                let before = self.t3.latest_reply(&thread).await.ok().flatten();
                // A reused thread's past was mirrored when it last acted: the mirror goes on from its end now.
                let known = self.em.state.lock().unwrap().mirrored.as_ref().filter(|(t, _)| t == &thread).map_or(0, |m| m.1);
                let base = self.t3.activity(&thread, known).await.ok().and_then(|items| items.last().map(|i| i.position)).unwrap_or(known);
                let since = agent::now_ms();
                // ---- t3native ---- review r3 (neon S9): a reused relay on Codex or Grok that could not be bound is not
                // briefed at all (it could never act).
                #[cfg(feature = "relay-only")]
                let refused = bound.err();
                #[cfg(not(feature = "relay-only"))]
                let refused: Option<String> = None;
                let answered = match refused {
                    Some(e) => Err(e),
                    None => match self.t3.send(&thread, &brief).await {
                        Ok(run) => self.answers(&thread, run.as_deref(), before, since).await.map(|()| run),
                        Err(e) => Err(format!("{e:#}")),
                    },
                };
                // The brief held this build's prompt.
                let answered = match answered {
                    Ok(run) => { self.em.set(|s| { s.route = s.last_route.clone(); s.learned_brief(&thread, &private_revision); }); self.em.role_known(&thread, true); return self.covering(thread, harness, run, base).await; }
                    Err(e) => e,
                };
                self.em.set(|s| s.trying = None);
                self.revoke().await;
                // ---- fix1203 review (opus #1, neon #2) ---- the chosen relay's own thread failed as the network would
                // make it fail: no new thread and no other app; it goes on in this thread once its host answers.
                #[cfg(feature = "relay-only")]
                if reason == Reason::Chosen {
                    let keep = Some((thread.clone(), harness.clone(), None));
                    if let Some(i) = instance.as_deref() { if self.start_failure_waits(&options, i, &answered, since, keep).await { return; } }
                }
                #[cfg(not(feature = "relay-only"))]
                let _ = answered;
            }
            let harnesses = match list {
                Some(list) => list,
                None => match self.catalog_for(options.relay_account.as_deref(), reason == Reason::Chosen && self.em.state.lock().unwrap().failed.is_none()).await {
                    Ok(catalog) => {
                        let live = self.t3.quotas().await;
                        let quotas = self.em.state.lock().unwrap().with_spent(live, agent::now_ms());
                        let failed = self.em.state.lock().unwrap().failed.clone();
                        // Relay mode starting on a spent account: the recovery card, as for any failure.
                        if let (Reason::Chosen, None, Some(h)) = (reason, &failed, routing::spent_choice(&catalog, &quotas, &options.order, options.relay_model.as_deref(), options.relay_account.as_deref())) {
                            let back = quotas.get(&h.instance).and_then(|q| q.back_ms());
                            let cause = Cause::Quota { reset_ms: back, line: None };
                            eprintln!("emergency: relay mode's account {} is spent; offering what can take over", h.name);
                            self.em.set(|s| { s.original = Some(Original::Relay(Route::from(&h))); s.cause = Some(cause.to_json()); });
                            let why = format!("{}'s quota is used up.", h.name);
                            return Box::pin(self.offer(routing::Failed { instance: Some(h.instance.clone()), driver: Some(h.driver.clone()), model: Some(h.model.clone()), pi_provider: None }, &why)).await;
                        }
                        match (reason, failed) {
                            (Reason::Chosen, None) => routing::initial(&catalog, &quotas, &options.order, options.relay_model.as_deref(), options.relay_account.as_deref()),
                            (Reason::Chosen, Some(_)) if options.pinned_account().is_some() => routing::initial(&catalog, &quotas, &options.order, options.relay_model.as_deref(), options.relay_account.as_deref()),
                            (_, Some(f)) => routing::failover(&catalog, &quotas, &f, &options.order, true),
                            (_, None) => {
                                let pi = self.em.state.lock().unwrap().model.as_ref().map(|m| m.provider.clone());
                                routing::failover(&catalog, &quotas, &routing::Failed { pi_provider: pi, ..routing::Failed::default() }, &options.order, true)
                            }
                        }
                    }
                    Err(e) => { eprintln!("emergency: T3 unavailable: {e:#}"); vec![] }
                },
            };
            // ---- night1206 fallback ---- (bug note 2026-12-06T13-26-58 point 3) relay mode on a local model starts
            // only there: another harness, or the OpenCode instance on another model, needs his yes (`local_stalled`).
            let local = crate::local_fallback::local_choice(options.relay_model.as_deref(), options.relay_account.as_deref()).filter(|_| reason == Reason::Chosen);
            // OpenCode titles the thread on that model too, never on one it picks for itself.
            if let Some(model) = local { if !cfg!(test) { crate::custom_opencode::title_model_in_background(model.to_owned()); } }
            let harnesses = match local {
                Some(model) if reason == Reason::Chosen && !self.em.local_hold.lock().unwrap().cloud_ok() => {
                    let (now, later) = crate::local_fallback::split(harnesses, model);
                    if !later.is_empty() { eprintln!("emergency: relay mode runs a local model; held back without a yes: {}", later.iter().map(|h| format!("{} ({})", h.name, h.model)).collect::<Vec<_>>().join(", ")); }
                    held_back = Some(later);
                    now
                }
                _ => harnesses,
            };
            // ---- end ----
            for h in harnesses {
                // A fresh token for each thread: one that never answered never holds a live grant.
                self.issue("pending").await;
                let since = agent::now_ms();
                // ---- t3native ---- the harness it launches on has Heimdall's entry (Antigravity's is written no other way).
                #[cfg(feature = "relay-only")]
                crate::harness_autonomy::ensure_relay_entry(&self.em.data, &h.instance);
                #[cfg(feature = "relay-only")]
                let ahead = match self.bind_ahead(&h.instance) {
                    Ok(line) => line,
                    Err(e) => { eprintln!("emergency: {} ({}) not launched: {}", h.name, h.model, bounded(&e, 300)); continue; }
                };
                #[cfg(feature = "relay-only")]
                let brief = match &ahead { Some(line) => format!("{brief}\n\n{line}"), None => brief.clone() };
                let launched = self.t3.launch(if reason == Reason::Chosen { title_relay() } else { title() }, &brief, &h).await;
                let (thread, run) = match launched {
                    Ok(t) => t,
                    Err(e) => {
                        eprintln!("emergency: {} ({}) did not launch: {e:#}", h.name, h.model);
                        // ---- fix1203 review (opus #1) ---- a launch that failed as the network would make it fail tries
                        // no other app: the start waits for this one's host.
                        #[cfg(feature = "relay-only")]
                        if reason == Reason::Chosen && self.start_failure_waits(&options, &h.instance, &format!("{e:#}"), since, None).await { self.revoke().await; return; }
                        continue;
                    }
                };
                self.em.set(|s| s.trying = Some((thread.clone(), format!("{} ({})", h.name, h.model))));
                // The grant names the thread at once: its MCP server (`heimdall-emergency mcp`) serves only that thread,
                // and its first call may be what shows it answers.
                if let (Some(server), Some(token)) = (&self.server, &self.token) {
                    if let Err(e) = em::write_connection(&self.em.data, &server.url, token, &thread) { eprintln!("emergency: CLI connection not written: {e:#}"); }
                }
                // ---- t3native ---- launched on Codex or Grok: the binding's token was in the brief (F02; night1206 relay:
                // no second message), and now names the thread. Review r3 (neon S9): a binding that could not be made
                // the thread's fails this attempt at once (the thread could never make the tool call that makes it the
                // agent), rather than after `ANSWER_WAIT`.
                #[cfg(feature = "relay-only")]
                {
                    let bound = self.bound_ahead(&thread, ahead.is_some());
                    if let Err(e) = bound {
                        eprintln!("emergency: {} ({}) failed: {}", h.name, h.model, bounded(&e, 300));
                        let _ = self.t3.archive(&thread).await;
                        // ---- fix1203 review (opus #1) ----
                        if reason == Reason::Chosen && self.start_failure_waits(&options, &h.instance, &e, since, None).await { self.revoke().await; return; }
                        continue;
                    }
                }
                let failed = match self.answers(&thread, run.as_deref(), None, since).await {
                    Ok(()) => {
                        self.em.set(|s| { s.route = Some(Route::from(&h)); s.learned_brief(&thread, &private_revision); });
                        self.em.role_known(&thread, true);
                        return self.covering(thread, format!("{} ({})", h.name, h.model), run, 0).await;
                    }
                    Err(e) => { eprintln!("emergency: {} ({}) failed: {}", h.name, h.model, bounded(&e, 300)); e }
                };
                // ---- fix1203 net ---- the network went meanwhile: the next harness is not tried; the chosen one waits.
                // ---- fix1203 review (opus #1, neon #2) ---- its failure itself asks the watcher, and a host still being
                // checked waits too. ---- fix1203 review 2 (#1) ---- the thread is kept: the same one is tried again.
                #[cfg(feature = "relay-only")]
                if reason == Reason::Chosen {
                    let keep = Some((thread.clone(), format!("{} ({})", h.name, h.model), Some(Route::from(&h))));
                    if self.start_failure_waits(&options, &h.instance, &failed, since, keep).await { self.revoke().await; return; }
                }
                #[cfg(not(feature = "relay-only"))]
                let _ = failed;
                let _ = self.t3.archive(&thread).await;
            }
        }
        self.em.set(|s| s.trying = None);
        self.revoke().await;
        eprintln!("emergency: no T3 relay answered{}; trying again in 10 minutes", if options.skip_relay { " (relays skipped by the setting)" } else { "" });
        let s = self.em.set(|s| s.phase = Phase::NoCover);
        self.relaunch_ms = (!s.waiting && (!options.skip_relay || reason == Reason::Chosen)).then(|| agent::now_ms() + RELAUNCH_MS);
        // ---- night1206 fallback ---- the local model did not answer: asked once, never moved to the cloud by itself.
        if let Some(cloud) = held_back { if self.local_stalled(cloud) { return; } }
        // ---- end ----
        self.side.no_relay(reset_of(&s));
    }
    async fn covering(&mut self, thread: String, harness: String, run: Option<String>, base: u64) {
        self.relaunch_ms = None;
        self.local_answered(); // ---- night1206 fallback ----
        #[cfg(feature = "relay-only")]
        self.start_worked();
        // ---- t3native: journal ---- the relay is registered by its id, whatever its title (integrator wiring 1).
        #[cfg(feature = "relay-only")]
        heimdall_journal::hook::follow(&thread, "agent");
        // The mirror starts at the takeover's first message: what the thread already held is Heimdall's own past.
        self.em.set(|s| if s.mirrored.as_ref().is_none_or(|(t, _)| t != &thread) || base > s.mirrored.as_ref().map_or(0, |m| m.1) { s.mirrored = Some((thread.clone(), base)); });
        // The thread may already be calling through the server it was given at launch: re-issuing here retired it
        // mid-call (27 Oct 02:12:11, "Speech failed: MCP server retired"). Only the connection learns the real thread.
        match (&self.server, &self.token) {
            (Some(server), Some(token)) => {
                if let Err(e) = em::write_connection(&self.em.data, &server.url, token, &thread) { eprintln!("emergency: CLI connection not written: {e:#}"); }
            }
            _ => self.issue(&thread).await,
        }
        let switched = self.em.state.lock().unwrap().failed.is_some();
        let s = self.em.set(|s| {
            s.phase = Phase::Covering; s.thread = Some(thread.clone()); s.harness = Some(harness.clone()); s.trying = None;
            // night1114 relay: another thread covers now; the stopped one no longer holds the whole conversation.
            if s.resume.as_ref().is_some_and(|r| r.thread != thread) { s.resume = None; }
            // A new thread loads the tools as they are now; a reused one keeps what it learned.
            s.learn_tools(&thread);
            // The search landed on the original account itself (2 Nov 13:06: Claude main had reset at 13:00): the
            // chain is over; there is nothing to go back to and nothing to ask.
            if let (Some(Original::Relay(o)), Some(r)) = (&s.original, &s.route) {
                if o.instance == r.instance {
                    let instance = o.instance.clone();
                    s.original = None; s.return_asked = None; s.return_ready = false; s.going_back = false;
                    s.spent.retain(|x| x.instance != instance);
                }
            }
        });
        eprintln!("emergency: {harness} {} in T3 thread {thread}", if s.reason == Reason::Chosen { "is the agent (relay mode)" } else { "covers" });
        // Bug note 2026-11-02T14-47-46: a switch after a failure is noticed on the island, and in relay mode said (or
        // shown with Speaking off); in emergency mode the relay's own first reply tells Toby what broke and that it
        // has the work, so it is not said twice.
        if switched {
            if let Some(r) = &s.route {
                self.side.cue(ui::HealthCue::Notice { part: ui::Part::Agent, label: format!("Now on {}", r.label()) });
                if s.reason == Reason::Chosen { self.side.say(&rec::switched_line(r)); }
            }
        }
        let line = match s.cause.as_ref().and_then(Cause::from_json) {
            Some(cause) => format!("[Emergency mode] Your agent failed at {}: {} A relay agent, {harness}, took over in T3 thread {thread}. What reaches you meanwhile is context; what it does is recorded here.", em::clock(s.since_ms), cause.sentence()),
            None => format!("[Relay mode] {} chose to run you as a T3 thread: {harness}, thread {thread}, acts for you. What reaches you meanwhile is context; what it does is recorded here.", agent::identity::user_start()),
        };
        self.side.record(&format!("{}start:{}", agent::notice::EMERGENCY_COVER, s.since_ms), &line);
        self.side.indicator(self.em.indicator());
        // A switch that worked is over (Toby, 06:30): the replacement runs normally, background work included.
        if s.reason == Reason::Emergency || s.original.is_some() { self.side.pause_background(None); }
        self.em.set(|s| { s.failed = None; s.waiting = false; });
        // Its answer to the first message is a reply like any other (emergency: the one short message to Toby).
        self.follow(thread, run, None, false);
        // ---- fix1203 ux ---- (bug note 2026-12-03T18-42-24-2) what was held goes in as one message, not one turn each.
        self.fold_pending();
        while let Some(r) = self.pending.pop_front() {
            if let Err(r) = self.deliver(r).await { if !self.requeue(r) { break; } }
        }
    }
    /// ---- fix1203 ux ---- (bug note 2026-12-03T18-42-24-2) Everything held becomes one message (`fold_held`): on 3
    /// Dec at 18:00:51 the Antigravity relay got eight sends in 740 ms, two of them stale "Heimdall restarted" notices.
    pub(super) fn fold_pending(&mut self) {
        if self.pending.len() < 2 { return; }
        #[cfg(feature = "relay-only")]
        let arrived = self.em.arrived.lock().unwrap().clone();
        #[cfg(not(feature = "relay-only"))]
        let arrived = std::collections::HashMap::new();
        #[cfg(feature = "relay-only")]
        let down = self.live.replay.clone();
        #[cfg(not(feature = "relay-only"))]
        let down = HashSet::new();
        let items: Vec<Relayed> = self.pending.drain(..).collect();
        // The inputs whose images a fold carries, as they were: the fold's record takes each image's origin from them
        // (emergency_phone_images.rs `carry`), before the fold is saved in place of them.
        let parts: Vec<Relayed> = items.iter().filter(|r| r.kind != "stop" && !r.images.is_empty()).cloned().collect();
        let n = items.len();
        #[cfg(feature = "relay-only")]
        let before: std::collections::HashMap<String, String> = items.iter().map(|r| (r.id.clone(), r.text.clone())).collect();
        // Bug note 2026-12-15T02-53-07 (review of the second fix): the task results a fold carries, kept for it.
        let originals: Vec<Relayed> = items.iter().filter(|r| r.kind != "stop").cloned().collect();
        let folded = fold_held(items, &arrived, &down);
        for f in folded.iter().filter(|f| f.kind != "stop" && !originals.iter().any(|o| o.id == f.id && o.kind == f.kind && o.text == f.text)) {
            self.em.note_folded(&f.id, &originals);
        }
        for f in folded.iter().filter(|f| !f.images.is_empty() && !parts.iter().any(|p| p.id == f.id && p.kind == f.kind && p.text == f.text)) {
            phone_images::carry(&self.em.data, &parts, f);
        }
        // The marks are in the message now, one per item. ---- fix1203 review (neon #8) ---- whatever its kind: a fold of
        // notices alone ("event") got the "while you were down" prefix a second time.
        #[cfg(feature = "relay-only")]
        for f in folded.iter().filter(|r| before.get(&r.id) != Some(&r.text)) { self.live.replay.remove(&f.id); }
        eprintln!("emergency: {n} held input(s) go in as {} message(s)", folded.len());
        self.pending.extend(folded);
        self.save_held();
    }
    /// The held input, saved to `HELD_FILE` whenever it changes (removed once nothing is held).
    fn save_held(&mut self) {
        let ids: Vec<String> = self.pending.iter().map(|r| r.id.clone()).collect();
        #[cfg(feature = "relay-only")]
        let (unanswered, ids) = {
            let unanswered = self.em.unanswered();
            let marks = ids.iter().filter(|id| self.live.replay.contains(*id)).map(|id| format!("replay:{id}"));
            let kept: Vec<String> = unanswered.iter().map(|(r, run)| format!("unanswered:{}:{run:?}", r.id)).chain(marks).collect();
            (unanswered, ids.iter().cloned().chain(kept).collect::<Vec<_>>())
        };
        if self.saved_held.as_ref() == Some(&ids) || (ids.is_empty() && self.saved_held.is_none()) { return; }
        let file = self.em.data.join(em::DIR).join(HELD_FILE);
        if ids.is_empty() {
            if let Err(e) = std::fs::remove_file(&file) { if e.kind() != std::io::ErrorKind::NotFound { eprintln!("emergency: held input file not removed: {e:#}"); } }
            self.saved_held = None;
            return;
        }
        let held: Vec<&Relayed> = self.pending.iter().collect();
        #[allow(unused_mut)]
        let mut body = json!({"saved_ms": agent::now_ms(), "held": held});
        // ---- t3native ---- what failed runs left unanswered, when each input came, and which are an outage's: none of
        // it grows too old (`restore_held`).
        #[cfg(feature = "relay-only")]
        {
            let arrived = self.em.arrived.lock().unwrap().clone();
            let replay: Vec<&String> = self.pending.iter().map(|r| &r.id).filter(|id| self.live.replay.contains(*id)).collect();
            // night1201 network: words kept while the internet is down are kept over a restart too.
            body["kept"] = json!(self.em.outage().is_some() || self.net_held() || !replay.is_empty() || !unanswered.is_empty());
            body["replay"] = json!(replay);
            body["unanswered"] = json!(unanswered);
            body["arrived"] = json!(arrived);
        }
        let write = || -> Result<()> {
            if let Some(dir) = file.parent() { std::fs::create_dir_all(dir)?; }
            agent::runtime::atomic_write(&file, &serde_json::to_vec(&body)?)
        };
        match write() {
            Ok(()) => self.saved_held = Some(ids),
            Err(e) => eprintln!("emergency: held input not saved: {e:#}"),
        }
    }
    /// The controller stops: what is held goes in queued, as the thread's next turn (it cannot abort a compaction), in
    /// order; what cannot (no relay acting, Agent off, T3 not answering) stays on disk for the next start.
    async fn flush_held(&mut self) {
        if !self.pending.is_empty() && self.em.phase() == Phase::Covering && self.gate.load(Ordering::Acquire) {
            // ---- fix1203 ux ---- (bug note 2026-12-03T13-41-05) queued only when a compaction holds them (a steer
            // would abort it, Toby's one exception); otherwise they steer into a live run like any input.
            self.queue_all = self.held_since.is_some();
            eprintln!("emergency: stopping with {} held input(s); they go in {}", self.pending.len(), if self.queue_all { "queued" } else { "now" });
            while let Some(r) = self.pending.pop_front() {
                match tokio::time::timeout(Duration::from_millis(FLUSH_SEND_MS), self.deliver(r.clone())).await {
                    Ok(Ok(())) => self.save_held(),
                    Ok(Err(r)) => { self.pending.push_front(r); break; }
                    Err(_) => { eprintln!("emergency: T3 did not take held input in time; kept for the next start"); self.pending.push_front(r); break; }
                }
            }
            self.queue_all = false;
        }
        if !self.pending.is_empty() { eprintln!("emergency: {} held input(s) kept for the next start", self.pending.len()); }
        self.save_held();
    }
    /// Input saved when the last controller stopped: taken once, ahead of anything new. It goes in as soon as a relay
    /// acts; with none to cover it (Off, Local, a trial) it goes to the agent as late input. Older than
    /// `HELD_KEEP_MS`, it is dropped.
    fn restore_held(&mut self) {
        let file = self.em.data.join(em::DIR).join(HELD_FILE);
        let Ok(bytes) = std::fs::read(&file) else { return };
        let _ = std::fs::remove_file(&file);
        let parsed: Option<(u64, Vec<Relayed>)> = serde_json::from_slice::<Value>(&bytes).ok().and_then(|v| {
            Some((v["saved_ms"].as_u64()?, serde_json::from_value(v["held"].clone()).ok()?))
        });
        let Some((saved_ms, held)) = parsed else { eprintln!("emergency: the saved held input is unreadable; dropped"); return };
        #[cfg(feature = "relay-only")]
        let kept = {
            let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            let list = serde_json::from_value::<Vec<(Relayed, Option<String>)>>(v["unanswered"].clone()).unwrap_or_default();
            self.em.arrived.lock().unwrap().extend(serde_json::from_value::<std::collections::HashMap<String, u64>>(v["arrived"].clone()).unwrap_or_default());
            self.live.replay.extend(serde_json::from_value::<Vec<String>>(v["replay"].clone()).unwrap_or_default());
            for (r, run) in list {
                self.em.open_runs.lock().unwrap().insert(r.id.clone(), run);
                self.em.stranded.lock().unwrap().push(r.id.clone());
                self.em.open.lock().unwrap().push(r);
            }
            v["kept"] == true
        };
        #[cfg(not(feature = "relay-only"))]
        let kept = false;
        if held.is_empty() { return; }
        if !kept && agent::now_ms().saturating_sub(saved_ms) > HELD_KEEP_MS { eprintln!("emergency: {} saved held input(s) are too old; dropped", held.len()); return; }
        eprintln!("emergency: {} held input(s) saved at the last stop go in now", held.len());
        if matches!(self.em.phase(), Phase::Off | Phase::Trial | Phase::Local) {
            for r in &held { self.side.late(r); }
            return;
        }
        for r in held.into_iter().rev() { self.pending.push_front(r); }
        while !kept && self.pending.len() > PENDING { self.pending.pop_back(); }
        self.retry_ms = Some(agent::now_ms());
    }
    /// When input that did not go in is tried again: soon while a compaction holds it, else in 30 s.
    fn retry_at(&self) -> u64 { agent::now_ms() + if self.held_since.is_some() { HOLD_POLL_MS } else { 30_000 } }
    fn rule_refresh(&self, thread: &str, knows_rules: bool) -> RuleRefresh {
        let mut update = if knows_rules { None } else { rules_note(&relay_prompt(&self.em.data, &self.em.cli)) };
        let general_update = update.is_some();
        // A restored thread has no new brief. Read only the user's part, without probing
        // the machine or rewriting the file. An unreadable file never revokes prior rules.
        let private = current_private(&self.em.data).and_then(|rules|
            pending_revision(&self.em.state.lock().unwrap().private_rules, thread, rules));
        if let Some((_, rules)) = &private { update = Some(with_private(update.as_deref(), rules)); }
        RuleRefresh { note: update, general: general_update, private: private.map(|(id, _)| id) }
    }
    /// One held input as a message in the relay thread; images go to private files it can open. Toby's words animate
    /// the send arrow; his Stop interrupts the running run first. While the thread compacts, input other than a fresh
    /// Stop is held (`Err`, tried again in `HOLD_POLL_MS`), and after `HOLD_MAX_MS` goes in queued, never as a steer.
    async fn deliver(&mut self, r: Relayed) -> std::result::Result<(), Relayed> {
        let Some(thread) = self.em.state.lock().unwrap().thread.clone() else { return Err(r) };
        // ---- t3native ---- nothing goes into a relay that is down: it is kept (`outage`).
        #[cfg(feature = "relay-only")]
        if self.em.outage().is_some() { return Err(r); }
        // ---- night1201 network ---- nor into one that waits for the network.
        #[cfg(feature = "relay-only")]
        if self.net_held() { return Err(r); }
        // ---- t3native ---- while the installed Heimdall listens, Heimdall T3 wakes its agent for nothing but Toby's own
        // input; the rest waits here, in order, until it may wake again (integration review 21 Nov, F07).
        if !crate::listener_guard::wakes_now(&r.kind) { return Err(r); }
        let mut queued = self.queue_all;
        if !queued && !is_fresh_stop(&r) && !self.hold_off {
            if self.t3.compacting(&thread).await {
                let now = agent::now_ms();
                let since = *self.held_since.get_or_insert_with(|| { eprintln!("emergency: the relay thread is compacting; holding the user's input until it ends"); now });
                if now.saturating_sub(since) < self.em.hold_max_ms.load(Ordering::Acquire) { return Err(r); }
                queued = true;
            } else if self.held_since.take().is_some() {
                eprintln!("emergency: the relay thread's compaction ended; delivering what was held");
                // Relay role: only a completed compaction cut the brief away (`compacted`; a failed or cancelled one cut
                // nothing). Counted here, the first held input carries the reminder at once and the mirror does not count
                // that compaction again. A timeline that cannot be read reminds anyway: one spare reminder costs less
                // than a relay that forgot its role.
                let after = self.em.state.lock().unwrap().mirrored.as_ref().filter(|(t, _)| t == &thread).map_or(0, |(_, p)| *p);
                match self.t3.activity(&thread, after).await {
                    Ok(items) => if let Some(seen) = compacted(&items, |t| self.em.role_delivered(t)) { self.em.role_compaction(&thread, seen); },
                    Err(e) => { eprintln!("emergency: the compaction's outcome was not read ({e:#}); reminding the relay of its role"); self.em.role_known(&thread, false); }
                }
            }
        }
        let names = agent::identity::current();
        let header = agent::identity::names_only(&format!("[For Heimdall, {}]", label(&r.kind)), &names);
        let (knows_rules, unsaid) = {
            let s = self.em.state.lock().unwrap();
            let notes: Vec<String> = s.unsaid.iter().filter(|(to, _)| to == &thread).map(|(_, n)| n.clone()).collect();
            (s.knows_rules(&thread), if r.kind == "stop" { vec![] } else { notes })
        };
        // Bug notes 2026-11-21T20-24-33/20-25-31: the header and the input, without the lines every message would
        // repeat, for a thread that has the rules they stated. Merged review B3: until then the old envelope, whole.
        let mut body = if knows_rules { agent::relay_envelope::text(&header, &r.kind, &r.text) } else { format!("{header} {}", r.text) };
        // Bug note 2026-12-15T02-53-07: a task's result is said, once, whatever was said of the task before it.
        let directive = (r.kind == "result").then(|| agent::relay_envelope::result_directive(&agent::identity::user()))
            .and_then(|line| pending_revision(&self.em.state.lock().unwrap().result_rules, &thread, line));
        if let Some((_, line)) = &directive { body.push_str(&format!("\n\n{line}")); }
        // Merged review B2: what the relay wrote and was not said follows the input, as the skipped-speech notes do.
        for note in &unsaid { body.push_str(&format!("\n\n{note}")); }
        let now_tools = tool_digests();
        let note = tools_note(&self.em.state.lock().unwrap().tools, &now_tools);
        // The rules travel once, in front of the first input (never a Stop, which interrupts, and never a queued
        // message, which a later steer would overtake): the envelope changes only for what follows a send that worked.
        let eligible = !queued && r.kind != "stop";
        let refresh = if eligible { self.rule_refresh(&thread, knows_rules) } else { RuleRefresh::default() };
        let update = &refresh.note;
        // Relay role (climb 14 Dec): after a start, a restart or a compaction the thread is reminded once who it is; like
        // the rules, never in a queued message, which a later steer would overtake.
        let role = (!queued && agent::relay_envelope::role_cue_due(self.em.role_cued.lock().unwrap().held.as_deref(), &thread, &r.kind))
            .then(|| agent::relay_envelope::role_cue(&agent::identity::user()));
        #[cfg(feature = "relay-only")]
        let mark = self.down_mark(&r);
        #[cfg(not(feature = "relay-only"))]
        let mark: Option<String> = None;
        let prefix: String = [update, &note, &role, &mark].into_iter().flatten().map(|p| format!("{p}\n\n")).collect();
        let mut suffix = String::new();
        if !r.images.is_empty() {
            let dir = self.em.data.join(em::DIR).join("images");
            // Which are a phone attachment's: the endpoint's record of this exact input (its kind, id and images in
            // order), read from disk, so a restart or a fold keeps it and a Mac image with the same bytes is not one.
            // With no valid record, input whose text shows the endpoint's own block and upload path goes all private
            // (fail closed: a lost, damaged or expired record never sends a phone image to the kept-for-good folder).
            let phone = phone_images::origins(&self.em.data, &r);
            for (n, image) in r.images.iter().enumerate() {
                // A phone attachment's image goes to its own private folder and is gone within a day (`phone_images`);
                // a link or a foreign folder there means no copy, never the shared folder.
                if phone.get(n) == Some(&true) {
                    match phone_images::write(&self.em.data, &format!("{}-{n}.{}", safe(&r.id), phone_images::ext(&image.media_type)), &image.bytes) {
                        Ok(path) => suffix.push_str(&format!("\nImage: {}", path.display())),
                        Err(e) => eprintln!("emergency: a phone image was not copied for the relay: {e}"),
                    }
                    continue;
                }
                let ext = image.media_type.rsplit('/').next().unwrap_or("png");
                let path = dir.join(format!("{}-{n}.{ext}", safe(&r.id)));
                if write_private(&path, &image.bytes).is_ok() { suffix.push_str(&format!("\nImage: {}", path.display())); }
            }
        }
        // P0 23 Nov 23:19: no inline data URI ever goes in (the image is a file named above), and the message stays
        // under T3's limit by cutting the oldest context, never the newest lines or the request.
        let text = fit_relay(&prefix, &without_data_uris(&body), &suffix);
        if is_fresh_stop(&r) && !self.interrupted.remove(&r.id) {
            if let Err(e) = self.t3.interrupt(&thread).await { eprintln!("emergency: Stop did not interrupt the relay run: {e:#}"); }
        }
        // Relay turns (bug note 2026-11-21T19-15-58): the message id lets the follower find the turn that holds it.
        let sent = self.t3.send_tracked(&thread, &text, queued).await;
        match sent {
            Ok(Sent { run, message, queued: fell_back }) => {
                self.sends.forget(&r.id);
                // ---- fix1203 ux ---- (bug notes 2026-12-03T13-41-05, 2026-12-03T18-53-24) a steer T3 parked in its
                // queue goes into the live turn as soon as that turn can take it, never as a later turn of its own.
                if !queued && !fell_back && r.kind != "stop" { if let Some(run) = &run { self.force_steer(&thread, run); } }
                #[cfg(feature = "relay-only")]
                self.live.replay.remove(&r.id);
                if note.is_some() { self.em.set(|s| s.tools = now_tools); }
                let complete = update.as_ref().is_some_and(|note| text.starts_with(note));
                let delivered = directive.as_ref().filter(|(_, line)| text.contains(line.as_str()));
                if complete || delivered.is_some() {
                    self.em.set(|s| {
                        if complete { refresh.record(s, &thread); }
                        if let Some((id, _)) = delivered { remember_revision(&mut s.result_rules, &thread, id); }
                    });
                }
                if role.is_some() { self.em.role_sent(&thread, &text); }
                if !unsaid.is_empty() { self.em.set(|s| s.unsaid.retain(|(to, n)| to != &thread || !unsaid.contains(n))); }
                // Bug note 2026-10-27 19:48: the send arrow never showed for words relayed instead of sent to Pi.
                if matches!(r.kind.as_str(), "wake" | "typed" | "answer") { self.side.sent(); }
                // Latency map (lab/latency): Toby's words reached the relay's thread; its run is his request's turn.
                let voice = r.kind == "wake";
                if voice && !cfg!(test) { crate::latency::relay_sent(); }
                if r.kind != "stop" {
                    // night1110 phone-core: the run the phone turn's words went into (a steer joins a running one).
                    // bed-1215: when queued behind an active run, do not bind this input to that earlier run;
                    // `follow_turn` binds the real holding run once `t3.turn` places it.
                    let bound_run = if queued || fell_back { None } else { run.as_deref() };
                    crate::remote::relay_input_run(&r.id, bound_run);
                    self.em.open.lock().unwrap().push(r.clone());
                    #[cfg(feature = "relay-only")]
                    {
                        let open: Vec<String> = self.em.open.lock().unwrap().iter().map(|x| x.id.clone()).collect();
                        let mut tags = self.em.open_runs.lock().unwrap();
                        tags.retain(|id, _| open.contains(id));
                        tags.insert(r.id.clone(), run.clone());
                        self.em.carried.lock().unwrap().retain(|id, _| open.contains(id));
                        let held: HashSet<&str> = self.pending.iter().map(|p| p.id.as_str()).chain(open.iter().map(String::as_str)).collect();
                        let carried: Vec<String> = self.em.carried.lock().unwrap().values().flatten().map(|c| c.id.clone()).collect();
                        self.em.arrived.lock().unwrap().retain(|id, _| held.contains(id.as_str()) || carried.contains(id));
                    }
                    self.follow_turn(thread, run, Some(r.id.clone()), voice, message);
                }
                Ok(())
            }
            Err(e) => {
                let error = format!("{e:#}");
                // P0 23 Nov 23:19: T3 refused the message itself (too long, invalid), or turned it down too often:
                // it leaves the queue now. An outage (T3 unreachable, transport, pairing) never counts (review 24 Nov).
                if let Some(why) = self.sends.failed(&r.id, &error) {
                    self.give_up(r, &why);
                    return Ok(());
                }
                eprintln!("emergency: relay to the thread failed, retrying in 30 s: {error}");
                Err(r)
            }
        }
    }
    /// ---- fix1203 ux ---- (bug notes 2026-12-03T13-41-05, 2026-12-03T18-53-24) A send that should have steered and
    /// that T3 put in its queue instead (`Parked::Behind`: the run was still preparing, as for 5 to 27 s of every Claude
    /// relay turn on 3 Dec) is promoted into that run as a steer as soon as it runs (Toby, 18:52: "literally forcing
    /// itself"). T3 0.1.13 means to do it itself (`deliverDeferredSteers`) but on 3 Dec never did: each parked line ran
    /// as its own turn after the one it was meant for. One at a time, in the order sent; at most `FORCE_MS`.
    /// ---- fix1203 review (opus #4, neon #5) ---- Each line with its own `FORCE_MS`, in the order sent per thread (a
    /// later line waits for the earlier ones of its thread, never for another thread's), by one task.
    fn force_steer(&mut self, thread: &str, run: &str) {
        let f = Force { thread: thread.to_owned(), run: run.to_owned(), until_ms: agent::now_ms() + FORCE_MS, promoted_ms: None, last: String::new() };
        let f = match &self.forcer {
            Some(tx) => match tx.send(f) { Ok(()) => return, Err(e) => e.0 },
            None => f,
        };
        let (tx, rx) = mpsc::unbounded_channel();
        let _ = tx.send(f);
        self.forcer = Some(tx);
        tokio::spawn(force_lines(self.t3.clone(), rx));
    }
    /// Held input that did not go in, back in the queue (`requeue_into`), tried again in 30 s. True when it went
    /// behind other input: the delivery loop goes on with that at once (review 24 Nov), instead of waiting 30 s.
    fn requeue(&mut self, r: Relayed) -> bool {
        let behind = requeue_into(&mut self.pending, r, &mut self.sends);
        self.retry_ms = Some(self.retry_at());
        behind
    }
    /// An input that cannot be delivered: a bug note says what and why, the relay is told in one short notice what it
    /// was about (so it can ask Toby again), and the queue goes on.
    fn give_up(&mut self, r: Relayed, why: &str) {
        self.sends.forget(&r.id);
        crate::remote::delivery_failed(&r.id);
        let about = about_of(&r.text);
        eprintln!("emergency: held input {} ({}, {} chars) could not be delivered and leaves the queue: {why}", r.id, r.kind, r.text.chars().count());
        if !crate::edition::PUBLIC {
            let inbox = crate::bugs::inbox_dir(&self.em.data, false);
            let text = format!("The relay could not deliver one input ({}, {} characters, id {}) to its T3 thread: {}. It was about: {about}",
                r.kind, r.text.chars().count(), r.id, bounded(why, 600));
            if let Err(e) = heimdall_night::bug_notes::write(&inbox, &text, Some("emergency: held input given up"), agent::now_ms()) {
                eprintln!("emergency: bug note for the undelivered input not written: {e:#}");
            }
        }
        // The notice itself is never given up into another notice.
        if r.id.ends_with(UNDELIVERED) { return; }
        let notice = Relayed {
            id: format!("{}{UNDELIVERED}", r.id),
            kind: "event".into(),
            text: format!("One input could not be delivered to you ({}: {}). It was about: {about}. If it matters, ask {} to say it again.",
                label(&r.kind), bounded(why, 200), agent::identity::user()),
            images: vec![],
        };
        self.pending.push_front(notice);
        self.retry_ms = Some(agent::now_ms());
    }
    /// Follows one relay run to its end: the island works meanwhile, and its final reply is spoken and shown like Pi's
    /// (once per run, while the relay still acts).
    /// `input`: the relayed input this run answers, open until the run ends.
    /// `voice`: the input is Toby's spoken words, so the run's end closes his request's latency line.
    fn follow(&self, thread: String, run: Option<String>, input: Option<String>, voice: bool) { self.follow_turn(thread, run, input, voice, None) }
    /// `follow`, with the T3 message id of the input when known: the turn that holds it decides when the input is
    /// answered and what is said (relay turns, bug notes 2026-11-21T19-15-58 and 2026-11-21T20-24-03).
    fn follow_turn(&self, thread: String, run: Option<String>, input: Option<String>, voice: bool, message: Option<String>) {
        let (em, t3, side) = (self.em.clone(), self.t3.clone(), self.side.clone());
        let generation = em.generation.load(Ordering::Acquire);
        // When this input was followed: the relay's lines after it may answer it (`spoke_since`).
        let followed_ms = agent::now_ms();
        let setup_origin = input.as_deref().and_then(|id| em.setup_origin(&thread, id));
        if let Some(m) = &message {
            let mut sent = em.sent.lock().unwrap();
            sent.push((thread.clone(), m.clone()));
            let over = sent.len().saturating_sub(SENT_KEEP);
            sent.drain(..over);
            if let Some(id) = &input {
                let mut inputs = em.sent_inputs.lock().unwrap();
                inputs.push((thread.clone(), id.clone(), m.clone(), agent::now_ms()));
                let over = inputs.len().saturating_sub(SENT_INPUTS_KEEP);
                inputs.drain(..over);
            }
        }
        if em.runs.fetch_add(1, Ordering::AcqRel) == 0 { side.working(true); }
        tokio::spawn(async move {
            let began = agent::now_ms();
            let slice = TURN_SLICE;
            let current = || em.generation.load(Ordering::Acquire) == generation;
            let initial_route = em.state.lock().unwrap().route.clone();
            let publish_served = |model: &str| {
                if model.trim().is_empty() { return; }
                let mut s = em.state.lock().unwrap();
                if current() && s.phase == Phase::Covering && s.thread.as_deref() == Some(thread.as_str())
                    && s.route == initial_route && s.served_model.as_deref() != Some(model) {
                    s.served_model = Some(model.to_owned());
                    drop(s);
                    side.indicator(em.indicator());
                }
            };
            // Without a tracked message, executedModel can arrive after the first poll.
            let mut model_checks_left = 3;
            // The account failed under this run: its input stays open for the next account (`relay_failed`).
            let mut account_failed = false;
            // What T3 reported, read as a limit with its window and reset when it is one (bug note 2026-11-02T14-47-37).
            let who = { let s = em.state.lock().unwrap(); s.route.as_ref().map(|r| r.name.clone()).or_else(|| s.harness.as_deref().map(|h| h.rsplit_once(" (").map_or(h, |(n, _)| n).to_owned())).unwrap_or_else(|| "The relay's account".into()) };
            let cause_of = |text: &str| em::relay_cause(text, &who, agent::now_ms()).map(|c| (c, agent::limits::parse(text, 0).is_some_and(|l| l.billing)));
            // ---- t3native ---- the input was claimed by a run Heimdall T3's harness engine started in place (its tag
            // names another run): that run answers it now, and this one leaves it alone (review r3, neon S5).
            #[cfg(feature = "relay-only")]
            let claimed = |mine: &Option<String>| input.as_ref().is_some_and(|id| em.open_runs.lock().unwrap().get(id).is_some_and(|tag| tag != mine));
            #[cfg(not(feature = "relay-only"))]
            let claimed = |_: &Option<String>| false;
            // The run the input is in: the one the send named, then the one T3's timeline shows holds it.
            let mut holds = run.clone();
            let mut holder: Option<String> = None;
            let mut unread_since: Option<u64> = None;
            // ---- chat1214 / bug 2026-12-22T09-51-20 ---- release foreground turn first, settle mirror in background.
            let mut settle_mirror = false;
            let mut settled_phone = false;
            // bed-1215: this follower took its input out of `open` when its run completed (`mine`).
            let mut taken = false;
            loop {
                if !current() { return; }
                let polled = std::time::Instant::now();
                let mut outcome = t3.outcome(&thread, run.as_deref(), slice).await;
                let over = agent::now_ms().saturating_sub(began) >= FOLLOW_MS;
                // ---- relay turns (bug notes 2026-11-21T19-15-58, 2026-11-21T20-24-03) ---- the turn that holds the input
                // decides, whatever the named run's outcome (merged review S2): a run id that never settles (a steer T3
                // folded into the running run), a run reported ended or cancelled while its steered turn goes on, and
                // every reply the turn wrote, not only its last.
                let mut turn: Option<Turn> = None;
                if let Some(m) = message.as_deref() {
                    let settled = matches!(outcome, Ok(Run::Completed(_) | Run::Failed(_)));
                    // While the run that holds it runs, its status alone is read (merged review N2).
                    let still = match &holder {
                        Some(h) if !settled || run.as_deref() != Some(h.as_str()) => {
                            let (running, model) = t3.running_status(&thread, h).await;
                            if let Some(model) = model { publish_served(&model); }
                            running
                        }
                        _ => false,
                    };
                    let waits = still || match t3.turn(&thread, m).await {
                        Ok(Some(t)) => {
                            unread_since = None;
                            let prev_holder = holder.replace(t.run.clone());
                            if prev_holder.as_deref() != Some(t.run.as_str()) {
                                if let Some(id) = &input { crate::remote::relay_input_bound_run(id, Some(&t.run)); }
                            }
                            // The engine's move finds the input by the run that holds it (`moved_in_place`).
                            #[cfg(feature = "relay-only")]
                            if let Some(id) = &input {
                                let mut tags = em.open_runs.lock().unwrap();
                                if tags.get(id) == Some(&holds) { tags.insert(id.clone(), holder.clone()); holds = holder.clone(); }
                            }
                            #[cfg(not(feature = "relay-only"))]
                            { holds = holder.clone(); }
                            // This branch continues before the run-only Working handler.
                            // Use the same timeline read, including on a folded steer.
                            let waits = !t.ended;
                            if waits {
                                if let Some(model) = &t.executed_model { publish_served(model); }
                            }
                            if !waits { turn = Some(t); }
                            waits
                        }
                        // Not readable: tried again before the run's own outcome is believed (merged review S1). An
                        // input not shown yet is looked for shortly; a failed run whose turn is unknown is reported.
                        read if settled => {
                            let patience = match &read {
                                Err(_) => TURN_RETRY_MS,
                                _ if matches!(outcome, Ok(Run::Completed(_))) => TURN_UNSEEN_MS,
                                _ => 0,
                            };
                            if let (Err(e), None) = (&read, unread_since) { eprintln!("emergency: a relay turn is unreadable, reading it again: {e:#}"); }
                            let now = agent::now_ms();
                            now.saturating_sub(*unread_since.get_or_insert(now)) < patience
                        }
                        _ => false,
                    };
                    if waits {
                        if over { break; }
                        if matches!(outcome, Ok(Run::Working)) { mirror_pass(&em, &*t3, &*side, Asker::Working).await; }
                        if polled.elapsed() < slice / 2 { tokio::time::sleep(TURN_POLL).await; }
                        continue;
                    }
                }
                // Capture evidence before the run-only fallback can fill in a different turn.
                let attributed = setup_turn_matches(message.as_deref(), turn.as_ref());
                // Followed without a message id, or its turn unknown: the run's own turn.
                if turn.is_none() && matches!(outcome, Ok(Run::Completed(_))) {
                    match t3.run_turn(&thread, run.as_deref()).await {
                        Ok(Some(t)) if t.ended => turn = Some(t),
                        // Its status is a moment behind the wait's.
                        Ok(Some(_)) if !over => { tokio::time::sleep(TURN_POLL).await; continue; }
                        Ok(_) => {}
                        Err(e) => eprintln!("emergency: a relay run's turn is unreadable; its own last reply is taken: {e:#}"),
                    }
                }
                let turn_run = turn.as_ref().map(|t| t.run.clone()).or_else(|| run.clone());
                if let Some(t) = turn.take() {
                    let own = run.as_deref() == Some(t.run.as_str());
                    let error = t.replies.last().is_some_and(|(_, x)| em::harness_error_reply(x));
                    if !t.completed || error {
                        // ---- chat1214 ---- none of its text was said.
                        em.judge(&thread, t.replies.iter().chain(&t.before_tools).map(|(p, _)| *p), false);
                        // Stopped, failed or only the provider's error: its text is no reply. T3's own outcome of that
                        // run says why (an account's limit moves the relay) or names the run that continues it.
                        if !(own && matches!(outcome, Ok(Run::Failed(_)))) { outcome = t3.outcome(&thread, Some(&t.run), Duration::ZERO).await; }
                    } else {
                        let said: Vec<&str> = t.replies.iter().map(|(_, x)| x.as_str()).filter(|x| !agent::reply::is_silent(x)).collect();
                        outcome = Ok(Run::Completed((!said.is_empty()).then(|| said.join("\n\n"))));
                        turn = Some(t);
                    }
                }
                // ---- end relay turns ----
                match outcome {
                    Ok(Run::Working) if agent::now_ms().saturating_sub(began) < FOLLOW_MS => {
                        if model_checks_left > 0 {
                            if let Some(r) = turn_run.as_deref() {
                                model_checks_left -= 1;
                                if let Some((_, model)) = t3.served(&thread, r).await {
                                    if !model.trim().is_empty() {
                                        publish_served(&model);
                                        model_checks_left = 0;
                                    }
                                }
                            }
                        }
                        // A long run is mirrored as it goes (its last message waits until it is known: chat1214).
                        mirror_pass(&em, &*t3, &*side, Asker::Working).await;
                        // A fake (or a T3 that answers at once) never spins.
                        if polled.elapsed() < slice / 2 { tokio::time::sleep(TURN_POLL).await; }
                    }
                    Ok(Run::Completed(reply)) if current() => {
                        let key = turn_run.clone().unwrap_or_else(|| reply.clone().unwrap_or_default());
                        let acting = matches!(em.phase(), Phase::Covering) && em.state.lock().unwrap().thread.as_deref() == Some(thread.as_str());
                        // ---- downgrade (bug note 2026-11-14T17-22-39): which model T3 ran this run on ----
                        if let (true, Some(r)) = (acting, turn_run.as_deref()) {
                            if let Some((asked, served)) = t3.served(&thread, r).await {
                                publish_served(&served);
                                let input_text = input.as_ref().and_then(|id| em.open.lock().unwrap().iter().find(|x| &x.id == id).map(|x| x.text.clone()));
                                let instance = em.state.lock().unwrap().harness.clone().unwrap_or_default();
                                let _ = em.tx.lock().unwrap().send(Msg::Served { asked, served, instance, input: input_text });
                            }
                        }
                        // ---- end downgrade ----
                        // Whoever takes the input out of `open` owns it: this reply, or Pi after a switch back (never both).
                        // A run that could not run at all (its account's limit): the relay's account failed.
                        if let Some((cause, billing)) = reply.as_deref().filter(|t| em::harness_error_reply(t)).and_then(cause_of).filter(|_| acting) {
                            account_failed = true;
                            // night1114 relay: one report per run, however many inputs it took in.
                            // ---- fix1203 net ---- never as the account's when the network is suspect (`network_suspect`).
                            if turn_run.as_ref().is_none_or(|r| em.replied.lock().unwrap().insert(format!("failed:{thread}:{r}"))) { em.relay_run_failed(cause, billing, reply.as_deref().unwrap_or_default()); }
                        }
                        // Bug note 2026-12-15T02-53-07: the one task result this reply answers, by its relay input: a
                        // result notice of its own (never a message folding several, named by the newest), in a turn
                        // that took no other input (a steered or unknown count: the reply may answer anything else).
                        // Only its playback, or his own quiet, settles that result (t3::told); nothing else does.
                        let attests = input.clone().filter(|id| turn.as_ref().is_some_and(|t| t.inputs == 1)
                            && em.open.lock().unwrap().iter().any(|r| &r.id == id && r.kind == "result"));
                        // Review of the second fix: the task results this input assigned (its own, or those a folded
                        // message carries), read while it is still open.
                        let assigned = input.as_deref().map(|id| em.results_of(id)).unwrap_or_default();
                        let mine = !account_failed && !claimed(&holds) && input.as_ref().is_none_or(|id| take_open(&em.open, id));
                        // bed-1215: this follower took its input out of `open` now: it owns the input's phone turn at its
                        // exit (`exit_ends_phone_turn`). One another owner took (Pi after a switch back) is never ended here.
                        taken = mine && input.is_some();
                        if voice && mine && acting && !cfg!(test) { crate::latency::relay_completed(); }
                        if acting && mine {
                            // Relay turns: each reply is said once, whichever input's follower, and whichever way of
                            // reading, gets to it first; a sentence an earlier reply of the turn said is not repeated.
                            // ---- dup1214 ---- each with its timeline position: the reply's origin. The run's own last
                            // reply, taken when its turn could not be read, is named by the message it was read from, when
                            // a read of that message still gives the same words.
                            let fallback_at = match (&turn, reply.as_deref(), turn_run.as_deref()) {
                                (None, Some(text), Some(r)) => t3.reply_at(&thread, r).await.ok().flatten()
                                    .filter(|(_, x)| x.trim() == text.trim()).and_then(|(p, _)| p),
                                _ => None,
                            };
                            let written: Vec<(Option<u64>, &str)> = match &turn {
                                Some(t) => t.replies.iter().map(|(p, x)| (Some(*p), x.as_str())).collect(),
                                None => reply.as_deref().map(agent::reply::answer).map(|x| (fallback_at, x)).into_iter().collect(),
                            };
                            let written: Vec<(Option<u64>, &str)> = written.into_iter().filter(|(_, x)| !agent::reply::is_silent(x) && !em::harness_error_reply(x)).collect();
                            let mut origin: Vec<String> = vec![];
                            let mut said_at: Vec<u64> = vec![];
                            let say = {
                                let mut seen = em.replied.lock().unwrap();
                                let mut spoken_earlier: Vec<String> = vec![];
                                let mut fresh: Vec<(Option<u64>, String)> = vec![];
                                for (p, x) in &written {
                                    if first_said(&mut seen, &thread, turn_run.as_deref(), x) {
                                        // Bug 2026-12-25T19-52-42: when an intervening steered follow-up triggers a newer
                                        // reply that substantially re-answers an earlier unsaid reply in the same run,
                                        // drop the superseded earlier reply instead of speaking both full answers.
                                        if let (Some(t), Some(cur_pos)) = (turn.as_ref().filter(|t| t.inputs > 1), *p) {
                                            fresh.retain(|(prev_pos, prev)| {
                                                let has_intervening_input = prev_pos.is_some_and(|pp| {
                                                    t.messages.iter().any(|(_, mp)| *mp > pp && *mp < cur_pos)
                                                });
                                                !(has_intervening_input && supersedes_earlier(x, prev))
                                            });
                                        }
                                        let compare: Vec<String> = spoken_earlier.iter().cloned().chain(fresh.iter().map(|(_, s)| s.clone())).collect();
                                        if let Some(left) = not_repeated(x, &compare) {
                                            fresh.push((*p, left));
                                        }
                                    } else {
                                        spoken_earlier.push(x.to_string());
                                    }
                                }
                                let settled = format!("settled:{thread}:{key}");
                                if !fresh.is_empty() {
                                    for (p, _) in &fresh {
                                        origin.extend(p.map(|p| reply_origin(&thread, p)));
                                        said_at.extend(*p);
                                    }
                                    seen.insert(settled);
                                    Some(fresh.into_iter().map(|(_, s)| s).collect::<Vec<_>>().join("\n\n"))
                                }
                                // Nothing written for him (NO_REPLY, or `speak` was the last act), or all of it went out
                                // before a `speak` (re-review R4): the turn still settles once, quietly, so its `speak`
                                // lines stay with it (merged review S4).
                                else {
                                    let nothing_left = written.is_empty() || seen.contains(&format!("early:{thread}:{key}"));
                                    (nothing_left && seen.insert(settled)).then(|| agent::reply::SILENT.to_owned())
                                }
                            };
                            // The reply names the phone turn only when it answers the turn's delivery.
                            if say.is_some() { crate::remote::relay_reply_begins(input.as_deref(), turn_run.as_deref()); }
                            // Review of the second fix: the lines the result's own turn spoke after it came in (by its
                            // timeline, and by the relay's own calls since it was sent; all of the turn's when its input
                            // is not placed). More than were linked to it: one may have answered it, so its silent end is
                            // no miss (`Tools::with_turn_speaks`).
                            let turn_speaks = match (&turn, &attests) {
                                (Some(t), Some(_)) => speaks_after(t, message.as_deref()).unwrap_or(t.speaks.len())
                                    .max(em.spoke_count_since(&thread, followed_ms.saturating_sub(SPOKE_SLACK_MS))),
                                _ => 0,
                            };
                            if let Some(text) = &say {
                                let setup = setup_origin.clone().filter(|_| attributed && turn.is_some());
                                crate::bridge::Tools::with_setup_reply(setup, || crate::bridge::Tools::with_turn_speaks(turn_speaks, || crate::bridge::Tools::with_reply_input(attests.as_deref(), || side.reply_from(text, &origin))));
                                // ---- dup1214 ---- no turn settles it below: the message the fallback said is a reply.
                                if turn.is_none() && !said_at.is_empty() { em.judge(&thread, said_at, true); }
                            }
                            // night1110 phone-core: also when this run's reply went out under another input it took in, or
                            // there was none: a phone turn whose words were among them is answered and ends (bug note
                            // 2026-11-09T07-09-41).
                            // bed-1215: if the live phone turn's own delivery is still open in `em.open`, an explicit
                            // other delivery completing on a shared run must not close the live phone turn early.
                            let open_ids: Vec<String> = em.open.lock().unwrap().iter().map(|r| r.id.clone()).collect();
                            let live_open = open_ids.iter().any(|id| crate::remote::is_live_phone_delivery(id));
                            crate::remote::relay_reply_said_with(input.as_deref(), turn_run.as_deref(), !live_open);
                            settled_phone = true;
                            // Bug note 2026-12-15T02-53-07 (review of the second fix): a busy or steered turn, or a
                            // folded message, that ended saying nothing after this input (NO_REPLY, no reply words, no
                            // `speak` or `ask` after it): each task result it assigned was missed, once. The one result
                            // of a turn of its own is its answer's (`with_reply_input`). Anything spoken or written
                            // may have answered it: left unconfirmed, never credited to any one result.
                            if let (Some(t), None) = (&turn, &attests) {
                                let spoke = em.spoke_since(&thread, followed_ms.saturating_sub(SPOKE_SLACK_MS));
                                if !assigned.is_empty() && silent_after(t, message.as_deref(), spoke) {
                                    for id in &assigned { side.result_missed(id); }
                                }
                            }
                        }
                        // Relay turns: a steered turn's working text that was never said; the relay hears so once, with
                        // its next relayed input (`Running::deliver`; merged review B2), so it never takes it as heard
                        // (bug note 2026-11-21T20-24-03).
                        // ---- chat1214 ---- what the turn wrote, as it was passed on: its replies (said now or already,
                        // early) and its working text, never said. The mirror below heads each message by it.
                        if let Some(t) = &turn { em.judge_turn(&thread, t, acting && mine && !account_failed); }
                        if let (Some(t), true) = (&turn, acting && mine && !account_failed) {
                            if t.inputs > 1 {
                                // Short narration ("Checking the log.") is no answer and is left out.
                                for (p, x) in t.before_tools.iter().filter(|(p, x)| !t.narration.contains(p) && x.chars().count() >= UNSAID_MIN && !agent::reply::is_silent(x) && !em::harness_error_reply(x)) {
                                    let mut seen = em.replied.lock().unwrap();
                                    if seen.contains(&format!("reply:{thread}:{}:{x}", t.run)) || !seen.insert(format!("unsaid:{thread}:{p}")) { continue; }
                                    drop(seen);
                                    let note = unsaid_note(x);
                                    em.set(|s| {
                                        s.unsaid.retain(|(to, _)| to == &thread);
                                        s.unsaid.push((thread.clone(), note.clone()));
                                        let over = s.unsaid.len().saturating_sub(UNSAID_KEEP);
                                        s.unsaid.drain(..over);
                                    });
                                    side.unsaid(&note);
                                }
                            }
                        }
                        // ---- chat1214 / bug 2026-12-22T09-51-20 ---- release the foreground turn immediately after
                        // reply delivery and run the post-turn mirror pass asynchronously so slow T3/local session
                        // housekeeping never holds `side.working(true)` or delays `Msg::Idle`.
                        #[cfg(feature = "relay-only")]
                        if acting && mine && !account_failed && current() && em.relay_fail_streak.swap(0, Ordering::AcqRel) > 0 {
                            em.last_fail_notify_ms.store(0, Ordering::Release);
                            side.dismiss(RELAY_FAIL_NOTICE_ID);
                        }
                        settle_mirror = true;
                        break;
                    }
                    Ok(Run::Failed(e)) => {
                        // night1114 relay: each input steered into one run follows that run; its failure is one
                        // failure, logged and reported once (10:50:43: three lines and three reports for run 713).
                        let first = turn_run.as_ref().is_none_or(|r| em.replied.lock().unwrap().insert(format!("failed:{thread}:{r}")));
                        if first { eprintln!("emergency: a relay run failed: {}", bounded(&e, 300)); }
                        // ---- fix1203 net ---- the input stays open either way; the account fails only off the network.
                        if let Some((cause, billing)) = cause_of(&e).filter(|_| current()) { account_failed = true; if first { em.relay_run_failed(cause, billing, &e); } }
                        break;
                    }
                    Ok(Run::Working | Run::Completed(_)) => break,
                    Err(e) if agent::now_ms().saturating_sub(began) < FOLLOW_MS => { eprintln!("emergency: a relay run is unreadable, looking again: {e:#}"); tokio::time::sleep(TURN_POLL * 5).await; }
                    Err(_) => break,
                }
            }
            if current() && !claimed(&holds) {
                // bed-1215: failed, unreadable, timed out, or completed with nothing said: only the input's owner ends its
                // phone turn (`exit_ends_phone_turn`).
                if let Some(id) = &input {
                    if exit_ends_phone_turn(&em.open, id, false, account_failed, taken, settled_phone) { crate::remote::relay_input_ended(id); }
                }
                // ---- t3native ---- left open for the run Heimdall T3's harness engine starts in place (`moved_in_place`).
                #[cfg(feature = "relay-only")]
                if let Some(id) = input.as_ref().filter(|_| account_failed) { em.strand(id); let _ = em.tx.lock().unwrap().send(Msg::Stranded); }
            }
            if current() {
                if em.runs.fetch_sub(1, Ordering::AcqRel) == 1 {
                    side.working(false);
                    let _ = em.tx.lock().unwrap().send(Msg::Idle);
                }
                if settle_mirror {
                    let (em, t3, side) = (em.clone(), t3.clone(), side.clone());
                    tokio::spawn(async move {
                        if em.generation.load(Ordering::Acquire) == generation {
                            let _ = mirror_pass(&em, &*t3, &*side, Asker::Settling(0)).await;
                        }
                    });
                }
            }
        });
    }
    /// Whether relay mode's model or account changed since the running relay started.
    fn moved(&self, s: &State) -> bool {
        let o = self.em.options.lock().unwrap();
        o.moved(s.asked.as_deref()) || o.moved_account(s.asked_account.as_deref())
    }
    /// Closes the recovery card and the return question, if open.
    fn close_cards(&self) {
        let s = self.em.state.lock().unwrap().clone();
        if let Some(c) = &s.choice { self.side.dismiss(&c.request_id); }
        if let Some(id) = &s.return_asked { self.side.dismiss(id); }
        self.em.set(|s| { s.choice = None; s.return_asked = None; s.return_ready = false; s.going_back = false; });
    }
    /// The agent's account failed: a quick scan (T3's catalog, every account's live quota, the local model), then the
    /// recovery card with what can take over and a one-minute countdown; nothing usable: straight to the search's end
    /// (the no-relay offer). Input is held meanwhile.
    async fn offer(&mut self, failed: routing::Failed, why: &str) {
        // ---- night1206 fallback ---- relay mode on a local model: no countdown to the cloud.
        if self.local_offer(&failed).await { return; }
        // ---- end ----
        let order_setting = self.em.options.lock().unwrap().order.clone();
        let catalog = match self.t3.catalog().await { Ok(c) => c, Err(e) => { eprintln!("emergency: T3 unavailable for the recovery scan: {e:#}"); json!({}) } };
        let now = agent::now_ms();
        let s = self.em.state.lock().unwrap().clone();
        // The live quotas, and every account a failed run reported spent (bug note 2026-11-02T14-47-37).
        let quotas = s.with_spent(self.t3.quotas().await, now);
        // Relays skipped by Toby's setting (`Settings::relay_skip`): only the local model and the wait.
        let skip = self.em.options.lock().unwrap().skip_relay && s.reason == Reason::Emergency;
        // An explicitly pinned account can wait for recovery, but cannot silently hand off
        // to another subscription or the local engine when its quota runs out.
        let pinned = s.reason == Reason::Chosen && self.em.options.lock().unwrap().pinned_account().is_some();
        let order = if skip || pinned { vec![] } else { routing::failover(&catalog, &quotas, &failed, &order_setting, true) };
        let original = s.original.clone().unwrap_or_else(|| s.host());
        let back = match &original { Original::Relay(r) => s.spent_until(&r.instance, now).or(quotas.get(&r.instance).and_then(|q| q.back_ms())), Original::Pi { .. } => reset_of(&s) };
        let local = if pinned { None } else { self.side.local_engine() };
        let next = back.map_or(s.next_probe_ms.max(now + 2 * 60_000), |b| b.max(now) + 60_000);
        if order.is_empty() && local.is_none() {
            eprintln!("emergency: nothing can take over ({why}); waiting");
            self.em.set(|s| { s.failed = Some(failed); s.next_probe_ms = next; });
            return self.start(Some(vec![])).await;
        }
        let clock = |t: u64| agent::limits::when(t, now);
        let choices = rec::choices(&order, failed.driver.as_deref(), &quotas, local, &original, back, &clock);
        let open = rec::Open { request_id: format!("{}{now}", rec::PREFIX), until_ms: now + rec::COUNTDOWN_MS, choices, order: order.iter().map(Route::from).collect() };
        eprintln!("emergency: {why} Recovery card: {}", open.choices.iter().map(|c| c.label.as_str()).collect::<Vec<_>>().join(" | "));
        // One short line (a question that wraps reads badly in the card): what failed, then the choice.
        // Out of quota: the newest failure says so, or the original account is reported spent (a chain: Claude main
        // spent, then Claude code 2 failing otherwise; review 2 Nov).
        let quota = matches!(s.cause.as_ref().and_then(Cause::from_json), Some(Cause::Quota { .. }))
            || matches!(&original, Original::Relay(r) if s.spent_until(&r.instance, now).is_some());
        let until = back.filter(|_| quota).map(clock);
        // night1114 relay: a failure that is not the quota is named plainly ("sign-in failed: 403 from Cloudflare").
        let why = if quota { None } else { s.cause.as_ref().and_then(Cause::from_json).as_ref().and_then(em::short_cause) };
        let headline = match (&until, &why) { (Some(t), _) => format!("{} is out until {t}.", original.label()), (None, Some(w)) => format!("{}: {w}.", original.label()), (None, None) => format!("{} {}.", original.label(), if quota { "is out of quota" } else { "can't answer" }) };
        let card = rec::card(&open.request_id, &headline, &open.choices, open.until_ms);
        // Bug note 2026-11-02T14-47-46: the card and its countdown are said (shown on the island with Speaking off)
        // and noticed on the island.
        let any_route = open.choices.iter().any(|c| matches!(c.pick, Pick::Route(_)));
        let line = rec::card_line(&original, quota, until.as_deref(), &open.choices, why.as_deref());
        let notice = rec::card_notice(&original, quota, until.as_deref(), any_route, why.as_deref());
        self.em.set(|s| { s.phase = Phase::Choosing; s.failed = Some(failed); s.choice = Some(open); s.next_probe_ms = next; s.original = Some(original); });
        self.side.indicator(self.em.indicator());
        self.side.notice(card);
        self.side.cue(ui::HealthCue::Notice { part: ui::Part::Agent, label: notice });
        self.side.say(&line);
    }
    /// The automatic search (no choice in time, or the card closed): the scan's order, then whatever answers.
    async fn search(&mut self, order: Vec<Harness>) {
        self.close_cards();
        self.em.set(|s| s.phase = Phase::Starting);
        self.side.indicator(self.em.indicator());
        self.start(Some(order)).await;
    }
    /// Toby answered a card.
    async fn answer(&mut self, request_id: &str, label: &str) {
        // ---- night1206 fallback ----
        if request_id.starts_with(crate::local_fallback::PREFIX) { return self.local_answer(request_id, label).await; }
        // ---- end ----
        #[cfg(feature = "relay-only")]
        if self.outage_answer(request_id, label) { return; }
        let s = self.em.state.lock().unwrap().clone();
        if let Some(open) = s.choice.clone().filter(|c| c.request_id == request_id) {
            if s.phase != Phase::Choosing { return; }
            let picked = open.choices.iter().find(|c| c.label == label).map(|c| c.pick.clone());
            eprintln!("emergency: recovery card answered: {}", if label.is_empty() { "closed" } else { label });
            match picked {
                Some(Pick::Route(r)) => {
                    let mut order = vec![r.harness()];
                    order.extend(open.order.iter().filter(|x| **x != r).map(Route::harness));
                    self.search(order).await;
                }
                // An outage card's own (`outage`), never on this one.
                #[cfg(feature = "relay-only")]
                Some(Pick::SignIn(_) | Pick::More | Pick::Recheck | Pick::Cancel | Pick::Force | Pick::Others) => {}
                // The pipeline switches the agent to the local model (the menu's path); its start ends this.
                Some(Pick::Local { .. }) => {
                    self.close_cards();
                    self.em.set(|s| { s.phase = Phase::NoCover; s.waiting = true; });
                    self.side.indicator(self.em.indicator());
                }
                Some(Pick::Wait) => {
                    self.close_cards();
                    let back = match &s.original { Some(Original::Relay(_)) => Some(s.next_probe_ms.saturating_sub(60_000)), _ => reset_of(&s) };
                    // night1114 relay: waiting for a relay account is checked within seconds, then with a backoff,
                    // unless T3 named a reset still ahead (bug note 2026-11-13T10-58-09: held for two minutes).
                    let now = agent::now_ms();
                    let reset = match &s.original { Some(Original::Relay(r)) => s.spent_until(&r.instance, now).filter(|t| *t > now), _ => None };
                    let soon = matches!(s.original, Some(Original::Relay(_))) && reset.is_none();
                    self.em.set(|s| { s.phase = Phase::NoCover; s.waiting = true; if soon { s.failed_probes = 0; s.next_probe_ms = now + WAIT_RETRY_MS; } });
                    self.relaunch_ms = None;
                    let why = s.cause.as_ref().and_then(Cause::from_json).as_ref().and_then(em::short_cause);
                    match (&s.original, why) {
                        (Some(o), Some(w)) => self.side.notice(crate::emergency_local::waiting_for(&o.label(), &w)),
                        _ => self.side.notice(crate::emergency_local::waiting(back)),
                    }
                    self.side.indicator(self.em.indicator());
                }
                // Closed without a choice: the search starts now.
                None => self.search(open.order.iter().map(Route::harness).collect()).await,
            }
            return;
        }
        if s.return_asked.as_deref() == Some(request_id) {
            let back = s.original.as_ref().is_some_and(|o| label == rec::back_label(o));
            self.side.dismiss(request_id);
            if back { self.go_back().await } else { self.stay().await }
        }
    }
    /// ---- t3native ---- A run Heimdall T3's harness engine started on the acting relay thread in place: the relay is
    /// named by where it runs now, the inputs its failed run left open are this run's to answer (the newest is followed;
    /// the others are answered by the same run and leave `open`, so nothing replays them later), and the run is followed
    /// to its end like any relay run: working shown, its answer spoken and shown (integration review 21 Nov, F03).
    /// Review r3 (neon S5): the inputs are claimed by run from `open` itself (those that went into `failed`), not only
    /// from `stranded`, so a move seen before the failed run's follower ended still settles them; each claimed input is
    /// retagged to this run, so that follower leaves it alone. A stranded input of another failed run waits for its own.
    #[cfg(feature = "relay-only")]
    fn moved_in_place(&mut self, thread: String, run: Option<String>, failed: Option<String>, instance: String, model: String) {
        let s = self.em.state.lock().unwrap().clone();
        if s.phase != Phase::Covering || s.thread.as_deref() != Some(thread.as_str()) { return; }
        let name = t3::harness::name(&instance);
        self.em.set(|s| {
            s.harness = Some(format!("{name} ({model})"));
            if let Some(r) = s.route.as_mut() { r.instance = instance.clone(); r.model = model.clone(); r.name = name.clone(); }
        });
        self.side.indicator(self.em.indicator());
        let stranded = std::mem::take(&mut *self.em.stranded.lock().unwrap());
        let (input, claimed_ids) = {
            let mut open = self.em.open.lock().unwrap();
            let mut tags = self.em.open_runs.lock().unwrap();
            // Ours: an input that went into the failed run; a stranded one whose run is not known (or any stranded one
            // when the engine names no failed run, as its rebind).
            let ours = |id: &str| match (&failed, tags.get(id)) {
                (Some(f), Some(Some(tag))) => tag == f,
                (Some(_), _) => stranded.iter().any(|s| s == id),
                (None, _) => stranded.iter().any(|s| s == id),
            };
            let claimed: Vec<String> = open.iter().filter(|r| ours(&r.id)).map(|r| r.id.clone()).collect();
            let newest = claimed.last().cloned();
            // Bug note 2026-11-29T07-16-27: the older ones are kept with the newest until its run has answered.
            if let Some(n) = &newest {
                let mut carried = self.em.carried.lock().unwrap();
                let mut older: Vec<Relayed> = vec![];
                for r in open.iter().filter(|r| claimed.contains(&r.id)) {
                    older.extend(carried.remove(&r.id).unwrap_or_default());
                    if &r.id != n { older.push(r.clone()); }
                }
                if !older.is_empty() { carried.insert(n.clone(), older); }
            }
            open.retain(|r| !claimed.contains(&r.id) || Some(&r.id) == newest.as_ref());
            let still: Vec<String> = open.iter().map(|r| r.id.clone()).collect();
            // A stranded input of another failed run stays stranded for its own continuation.
            self.em.stranded.lock().unwrap().extend(stranded.iter().filter(|id| !claimed.contains(id) && still.contains(id)).cloned());
            for id in &claimed { tags.insert(id.clone(), run.clone()); }
            (newest, claimed)
        };
        for id in &claimed_ids { crate::remote::relay_input_bound_run(id, run.as_deref()); }
        eprintln!("emergency: the harness engine continued the relay in place on {name} ({model}); following its run");
        self.follow(thread, run, input, false);
    }
    #[cfg(feature = "relay-only")]
    fn notify_engine_relay_failure(&self, s: &State, cause: &Cause) {
        let streak = self.em.relay_fail_streak.fetch_add(1, Ordering::AcqRel) + 1;
        if s.outage.is_some() { return; }
        let raw = match cause {
            Cause::Auth(e) | Cause::Provider(e) => e.as_str(),
            Cause::Quota { line: Some(l), .. } => l.as_str(),
            _ => "",
        };
        let session_open = is_provider_session_open_failure(raw);
        if !session_open && !matches!(cause, Cause::Auth(_)) && streak < 2 {
            return;
        }
        let now = agent::now_ms();
        let last = self.em.last_fail_notify_ms.load(Ordering::Acquire);
        if last != 0 && now.saturating_sub(last) < RELAY_FAIL_NOTIFY_COOLDOWN_MS {
            return;
        }
        self.em.last_fail_notify_ms.store(now, Ordering::Release);
        let label = s.route.as_ref().map(|r| r.label())
            .or_else(|| s.harness.as_deref().map(|h| h.split(" (").next().unwrap_or(h).to_owned()))
            .unwrap_or_else(|| "The agent's provider".to_owned());
        let (spoken, cue, notice) = if session_open {
            (
                format!("{label} couldn't open a session and may need sign-in in T3 Code."),
                format!("{label} session failed · check T3 sign-in"),
                format!("{label} provider session failed to open. Check sign-in in T3 Code."),
            )
        } else if matches!(cause, Cause::Auth(_)) {
            (
                format!("{label} sign-in failed. Check sign-in in T3 Code."),
                format!("{label} sign-in failed · check T3"),
                format!("{label} sign-in failed. Check sign-in in T3 Code."),
            )
        } else {
            (
                format!("{label} keeps failing to answer. Check T3 Code."),
                format!("{label} keeps failing · check T3"),
                format!("{label} failed repeatedly. Check T3 Code."),
            )
        };
        self.side.cue(ui::HealthCue::Notice { part: ui::Part::Agent, label: cue });
        self.side.notice(ui::agent_notice::AgentNotice::line(
            RELAY_FAIL_NOTICE_ID,
            notice,
            ui::agent_notice::NoticeKind::Warning,
        ));
        self.side.say(&spoken);
    }
    /// The relay's own account failed (its quota, a rejected sign-in): it stops, what it had not finished waits for
    /// the next one, and the recovery card offers what can take over. The original is what Toby had when this chain
    /// of failures began: the first account in it, relay mode's own when it was relay mode (bug note
    /// 2026-11-02T14-47-34), never a built-in agent relay mode was not running on.
    async fn relay_failed(&mut self, cause: Cause, billing: bool) {
        let s = self.em.state.lock().unwrap().clone();
        if s.phase != Phase::Covering { return; }
        // ---- t3native ---- Heimdall T3's harness engine moves the relay thread in place through T3 (another account,
        // then Codex or Grok; `crate::harness_t3n`): this path would launch a second thread over it. Kept for a
        // Heimdall T3 whose engine is not running (no T3 client yet).
        #[cfg(feature = "relay-only")]
        if self.em.engine_owns() {
            eprintln!("emergency: the relay's account fails ({}); the harness engine moves the thread in place", cause.sentence());
            self.notify_engine_relay_failure(&s, &cause);
            // night1126 crew-switchover (bug note 2026-11-24T08-09-51): now, not after the engine's next 30 s wait.
            crate::harness_t3n::wake();
            let _ = billing;
            return;
        }
        // ---- t3native: journal ---- the relay's account failed and the relay moves to another thread (integrator wiring 4).
        #[cfg(feature = "relay-only")]
        heimdall_journal::hook::harness(s.thread.as_deref(), json!(s.harness), Value::Null, &format!("relay failover: {}", cause.sentence()));
        eprintln!("emergency: the relay's account fails: {}", cause.sentence());
        // A relay reused or restored without its route: found again by its harness ("Claude (claude-opus-5-5)").
        let route = match s.route.clone() {
            Some(r) => Some(r),
            None => match self.route_of(s.harness.as_deref()).await {
                Some(r) => Some(r),
                None => label_route(s.harness.as_deref(), self.em.options.lock().unwrap().relay_account.as_deref()),
            },
        };
        let original = match (s.original.clone(), s.reason) {
            (Some(Original::Pi { .. }), Reason::Chosen) => None,
            (o, _) => o,
        }.or_else(|| match s.reason {
            Reason::Chosen => route.clone().map(Original::Relay),
            Reason::Emergency => Some(Original::Pi { model: s.model.clone() }),
        });
        // Bug note 2026-11-02T14-47-44: no "stop acting" message into the spent thread: it started a run on the spent
        // account each time (runs 926, 22 and 3 on 2 Nov). Its token dies below; the thread is left as it is.
        eprintln!("emergency: the spent thread {} gets no message (it would start a run on the spent account); it is kept to continue in once its account works", s.thread.as_deref().unwrap_or("?"));
        mirror(&self.em, &*self.t3, &*self.side).await;
        // night1114 relay: the stopped thread is kept, with where its mirror stands, to carry on in (bug note 2026-11-13T10-57-01).
        let resume = { let now_s = self.em.state.lock().unwrap().clone(); now_s.thread.clone().zip(now_s.harness.clone()).map(|(thread, harness)| Resume {
            mirrored: now_s.mirrored.as_ref().filter(|(t, _)| t == &thread).map_or(0, |m| m.1), thread, harness, route: route.clone(), at_ms: agent::now_ms(), send_errors: 0, noted: false }) };
        for r in std::mem::take(&mut *self.em.open.lock().unwrap()).into_iter().rev() { self.pending.push_front(r); }
        self.end_runs();
        self.revoke().await;
        // A return question still open is answered by this failure: the card that follows asks again.
        if let Some(id) = &s.return_asked { self.side.dismiss(id); }
        let now = agent::now_ms();
        let spent = match (&cause, &route) {
            (Cause::Quota { reset_ms, line }, Some(r)) if !r.instance.is_empty() => Some(Spent { instance: r.instance.clone(), reset_ms: *reset_ms, line: line.clone().unwrap_or_else(|| cause.sentence()), at_ms: now, billing }),
            _ => None,
        };
        if let Some(x) = &spent { self.side.account_spent(&x.instance, x.reset_ms); }
        self.em.set(|s| {
            s.thread = None; s.harness = None; s.last_thread = None; s.last_route = None; s.mirrored = None; s.route = None; s.original = original;
            if resume.is_some() { s.resume = resume; }
            s.cause = Some(cause.to_json()); s.failed_probes = 0; s.return_asked = None; s.return_ready = false; s.going_back = false;
            if let Some(x) = spent { s.spent.retain(|y| y.instance != x.instance); s.spent.push(x); }
        });
        self.side.pause_background(Some(reset_of(&self.em.state.lock().unwrap())));
        // When Pi failed first, its provider's subscription stays out too (ChatGPT ↔ Codex).
        let pi_provider = match self.em.state.lock().unwrap().original.clone() { Some(Original::Pi { model }) => model.or(s.model.clone()).map(|m| m.provider), _ => None };
        let failed = routing::Failed { instance: route.as_ref().map(|r| r.instance.clone()), driver: route.as_ref().map(|r| r.driver.clone()), model: route.as_ref().map(|r| r.model.clone()), pi_provider };
        self.offer(failed, &cause.sentence()).await;
    }
    // Continuing the stopped relay thread.
    /// Continues the relay thread its account's failure stopped, when `first` is that account and model: a new token,
    /// one short message saying what happened, and the thread's next run shows whether the account works (a sign-in is
    /// tested by a run, never by a quota reading). It answers: it covers again, mirror and tools as they were, and the
    /// held input follows (`covering`).
    async fn continue_stopped(&mut self, first: &Harness) -> Resumed {
        let Some(r) = self.em.state.lock().unwrap().resume.clone() else { return Resumed::NotHere };
        let same = match &r.route {
            Some(route) if !route.instance.is_empty() => route.instance == first.instance && route.model == first.model,
            _ => r.harness == format!("{} ({})", first.name, first.model),
        };
        if !same { return Resumed::NotHere; }
        // A note already failed here: the account is tested apart, and the kept thread hears again only once it works.
        if r.noted {
            if let Err(e) = self.account_check(first).await { return Resumed::AccountFails(e); }
        }
        self.issue(&r.thread).await;
        self.em.set(|s| s.trying = Some((r.thread.clone(), r.harness.clone())));
        let before = self.t3.latest_reply(&r.thread).await.ok().flatten();
        let base = self.t3.activity(&r.thread, r.mirrored).await.ok().and_then(|items| items.last().map(|i| i.position)).unwrap_or(r.mirrored);
        let cause = self.em.state.lock().unwrap().cause.as_ref().and_then(Cause::from_json);
        let what = cause.as_ref().and_then(em::short_cause).unwrap_or_else(|| "its account failed".into());
        let note = format!("[Heimdall] Your last turn stopped at {} ({what}). Heimdall is trying your account again; if this reaches you, carry on in this thread: Heimdall's tools work again (a new connection; load them again if a call fails). {}'s messages held meanwhile follow.", em::clock(r.at_ms), agent::identity::user_start());
        let since = agent::now_ms();
        let knows = self.em.state.lock().unwrap().knows_rules(&r.thread);
        let refresh = self.rule_refresh(&r.thread, knows);
        let note = match &refresh.note { Some(n) => fit_relay(&format!("{n}\n\n"), &note, ""), None => note };
        let outcome = match self.t3.send(&r.thread, &note).await {
            Ok(run) => {
                // T3 took it: the refused sends no longer run in a row (review).
                self.em.set(|s| if let Some(x) = s.resume.as_mut() { x.send_errors = 0; });
                match self.answers(&r.thread, run.as_deref(), before, since).await {
                Ok(()) => {
                    eprintln!("emergency: the relay carries on in its thread {} on {}", r.thread, r.harness);
                    self.em.set(|s| {
                        if refresh.note.as_ref().is_some_and(|n| note.starts_with(n)) { refresh.record(s, &r.thread); }
                        s.resume = None; s.route = r.route.clone().or_else(|| s.route.clone()); s.failed = None; s.waiting = false; });
                    if let Some(route) = &r.route { self.side.cue(ui::HealthCue::Notice { part: ui::Part::Agent, label: format!("{} works again", route.label()) }); }
                    self.covering(r.thread.clone(), r.harness.clone(), run, base).await;
                    // The failure paused background work; the account works again.
                    self.side.pause_background(None);
                    return Resumed::Yes;
                }
                Err(e) => {
                    self.em.set(|s| if let Some(x) = s.resume.as_mut() { x.noted = true; });
                    Resumed::AccountFails(e)
                }
                }
            }
            Err(e) => {
                let e = format!("{e:#}");
                let n = self.em.set(|s| if let Some(x) = s.resume.as_mut() { x.send_errors += 1; }).resume.map_or(0, |x| x.send_errors);
                if thread_gone(&e) { Resumed::Impossible { said: "T3 no longer has it", detail: format!("T3 no longer has thread {} ({})", r.thread, bounded(&e, 120)) } }
                else if n >= RESUME_SEND_TRIES { Resumed::Impossible { said: "T3 kept refusing it", detail: format!("T3 refused {n} messages to thread {} in a row ({})", r.thread, bounded(&e, 120)) } }
                else { Resumed::AccountFails(format!("{T3_REFUSED}{}", bounded(&e, 200))) }
            }
        };
        self.em.set(|s| s.trying = None);
        self.revoke().await;
        if let Resumed::Impossible { .. } = &outcome { self.em.set(|s| s.resume = None); }
        outcome
    }
    /// Fresh review S3: whether `first`'s account answers a run, tested in a throwaway thread (archived after) so the
    /// kept relay thread is not filled with notes while a sign-in stays broken.
    async fn account_check(&mut self, first: &Harness) -> std::result::Result<(), String> {
        let since = agent::now_ms();
        let (thread, run) = self.t3.launch(ACCOUNT_CHECK_TITLE, "[Heimdall] Account check after a failure: reply with just OK and do nothing else.", first).await
            .map_err(|e| format!("{T3_REFUSED}{}", bounded(&format!("{e:#}"), 200)))?;
        let answered = self.answers(&thread, run.as_deref(), None, since).await;
        if let Err(e) = self.t3.archive(&thread).await { eprintln!("emergency: the account check thread {thread} was not archived ({})", bounded(&format!("{e:#}"), 120)); }
        if let Err(e) = &answered { eprintln!("emergency: {} still fails its account check ({})", first.name, bounded(e, 200)); }
        answered
    }
    /// Toby waited for his relay account and it reads usable: the stopped thread carries on; still failing, the wait
    /// goes on with a backoff (held input stays held); a thread that cannot continue gives way to a new one, said why.
    async fn waited_back(&mut self, r: Route) {
        eprintln!("emergency: {} reads usable again; trying it", r.label());
        self.em.set(|s| s.phase = Phase::Starting);
        match self.continue_stopped(&r.harness()).await {
            Resumed::Yes => {
                self.side.dismiss(&format!("{}waiting", crate::emergency_local::CARD_PREFIX));
                self.side.say(&format!("{} works again; carrying on in the same conversation.", rec::spoken_route(&r)));
            }
            Resumed::AccountFails(e) => {
                // A run that failed again names the cause; T3 refusing the message does not.
                let cause = (!e.starts_with(T3_REFUSED)).then(|| em::relay_cause(&e, &r.name, agent::now_ms())).flatten();
                let s = self.em.set(|s| {
                    s.phase = Phase::NoCover; s.waiting = true; s.failed_probes += 1;
                    if let Some(c) = &cause { s.cause = Some(c.to_json()); }
                    s.next_probe_ms = s.spent_until(&r.instance, agent::now_ms()).filter(|t| *t > agent::now_ms()).map_or_else(|| agent::now_ms() + wait_backoff(s.failed_probes), |t| t + 60_000);
                });
                eprintln!("emergency: {} still fails ({}); next try at {}", r.label(), bounded(&e, 200), em::clock(s.next_probe_ms));
            }
            other => {
                if let Resumed::Impossible { said, detail } = &other { self.new_thread_because(said, detail); }
                eprintln!("emergency: {} works again; the relay starts on it", r.label());
                self.em.set(|s| { s.waiting = false; s.original = None; s.failed = None; });
                self.side.dismiss(&format!("{}waiting", crate::emergency_local::CARD_PREFIX));
                self.start(Some(vec![r.harness()])).await;
            }
        }
        self.side.indicator(self.em.indicator());
    }
    /// A new relay thread because the stopped one cannot continue: logged and said, with why (Toby, 13 Nov 10:56).
    /// Only `said` is spoken; the thread id and T3's error stay in the log (fresh review S2).
    fn new_thread_because(&self, said: &str, detail: &str) {
        eprintln!("emergency: the stopped relay thread cannot continue ({detail}); starting a new one");
        self.side.say(&format!("I couldn't continue the old relay conversation: {said}. Starting a new one."));
    }
    /// The account a relay without a recorded route runs on, from its harness line "Name (model)" and T3's catalog.
    async fn route_of(&self, harness: Option<&str>) -> Option<Route> {
        let (name, model) = harness?.strip_suffix(')')?.rsplit_once(" (")?;
        let catalog = self.t3.catalog().await.ok()?;
        catalog["providers"].as_array()?.iter().find(|p| p["displayName"].as_str() == Some(name)).and_then(|p| {
            let instance = p["providerInstanceId"].as_str()?;
            Some(Route { instance: instance.into(), driver: p["driverKind"].as_str().unwrap_or(instance).into(), name: name.into(), model: model.into() })
        })
    }
    /// The original's check: Pi by its probe, a relay account by its live quota (a reset passing is not enough). It
    /// works: Toby is asked, once, when no relay run is working (never interrupting live work).
    async fn check_original(&mut self) {
        let s = self.em.state.lock().unwrap().clone();
        let original = s.original.clone().unwrap_or_else(|| s.host());
        let now = agent::now_ms();
        let (works, back) = match &original {
            Original::Pi { model } => (self.probe.probe(model.as_ref().or(s.model.as_ref())).await.is_ok(), None),
            // Its live quota decides (the reset passing is no proof), and never before the reset T3 reported: the quota
            // reading covers only the 5-hour and weekly windows, so a limit it misses still holds until then.
            Original::Relay(r) => {
                let quotas = self.t3.quotas().await;
                let reported = s.spent_until(&r.instance, now);
                // night1114 relay: after a failure that was not its quota (a sign-in), a quota reading proves nothing
                // either way: unless it reads spent, the real test is a run in the stopped thread (`waited_back`).
                // Only for the account the kept thread stopped on, and only when it is not reported spent (review: in
                // a chain the newest cause can belong to another account).
                let quota_failed = matches!(s.cause.as_ref().and_then(Cause::from_json), Some(Cause::Quota { .. }) | None);
                let kept_here = s.resume.as_ref().and_then(|x| x.route.as_ref()).is_some_and(|x| x.instance == r.instance && x.model == r.model);
                let weak = !quota_failed && s.phase == Phase::NoCover && kept_here && !s.spent_now(now).any(|x| x.instance == r.instance);
                let usable = if weak { quotas.get(&r.instance).is_none_or(|q| !q.exhausted()) } else { routing::recovered(quotas.get(&r.instance)) };
                (usable && reported.is_none(), reported.or(quotas.get(&r.instance).and_then(|q| q.back_ms())))
            }
        };
        if works { if let Original::Relay(r) = &original { self.em.set(|s| s.spent.retain(|x| x.instance != r.instance)); } }
        if !works {
            let s = self.em.set(|s| {
                s.failed_probes += 1;
                let c = Cause::from_json(s.cause.as_ref().unwrap_or(&Value::Null)).unwrap_or(Cause::NoAnswer);
                // night1114 relay: Toby waits for this relay account: checked again within the backoff.
                let waited = s.phase == Phase::NoCover && s.waiting && matches!(original, Original::Relay(_));
                s.next_probe_ms = back.filter(|b| *b > now).map_or_else(|| if waited { now + wait_backoff(s.failed_probes) } else { em::next_probe_ms(&c, s.failed_probes, now) }, |b| b + 60_000);
            });
            eprintln!("emergency: {} does not work yet; next check at {}", original.label(), em::clock(s.next_probe_ms));
            return;
        }
        if s.phase == Phase::NoCover {
            // Toby chose to wait for this account: it takes over now.
            if let Original::Relay(r) = &original {
                // night1114 relay: the stopped thread carries on when it can; its run is the test of the account.
                return self.waited_back(r.clone()).await;
            }
            return;
        }
        self.ask_return().await;
    }
    /// Asks Toby once, by voice and with a card, whether to go back to the original; later while a relay run works.
    async fn ask_return(&mut self) {
        let s = self.em.state.lock().unwrap().clone();
        if s.return_asked.is_some() || s.phase != Phase::Covering { return; }
        // Never over live work: asked when the runs end (`Msg::Idle`), without checking again meanwhile.
        if self.em.runs.load(Ordering::Acquire) > 0 {
            self.em.set(|s| s.return_ready = true);
            return;
        }
        let original = s.original.clone().unwrap_or_else(|| s.host());
        let Some(current) = s.route.clone() else { return };
        let now = agent::now_ms();
        let id = format!("{}{now}", rec::RETURN_PREFIX);
        eprintln!("emergency: {} works again; asking the user whether to go back", original.label());
        self.em.set(|s| { s.return_asked = Some(id.clone()); s.return_ready = false; s.original = Some(original.clone()); });
        self.side.say(&rec::return_line(&original));
        self.side.notice(rec::return_card(&id, &original, &current, now));
    }
    /// Back to the original: the built-in agent by the hand-back, a relay account by moving the relay to it (what
    /// the relay had not finished goes along; nothing finished is replayed).
    async fn go_back(&mut self) {
        // A run works: going back would cut it and send its input again. It happens when the runs end.
        if self.em.runs.load(Ordering::Acquire) > 0 {
            self.em.set(|s| { s.going_back = true; s.return_asked = None; });
            return;
        }
        self.em.set(|s| s.going_back = false);
        let s = self.em.state.lock().unwrap().clone();
        eprintln!("emergency: the user goes back to {}", s.original.as_ref().map_or_else(|| "the built-in agent".into(), Original::label));
        match s.original.clone() {
            Some(Original::Relay(r)) => {
                // A quota reset does not prove the other app can bind. Keep the current
                // relay until its replacement checks in, just as for a menu switch.
                #[cfg(feature = "relay-only")]
                if s.phase == Phase::Covering && s.thread.is_some()
                    && s.route.as_ref().is_some_and(|from| !t3::harness::same_app(&from.instance, &r.instance)) {
                    match self.hop(r.harness(), "return after the original account recovered", true).await {
                        Ok(()) => { self.em.set(|st| st.cause = None); }
                        Err(e) => {
                            self.em.set(|st| {
                                st.return_asked = None;
                                st.next_probe_ms = agent::now_ms() + 5 * 60_000;
                            });
                            if e == MISSING_CODEX_HOST { self.side.say(MISSING_CODEX_HOST); }
                            if e != HOP_RESTORE_FAILED { self.side.say(&format!("{} didn't take over. I stayed on the current relay.", r.name)); }
                        }
                    }
                    return;
                }
                if let Some(thread) = &s.thread { let _ = self.t3.send(thread, &agent::identity::tokens(WENT_BACK, &agent::identity::current())).await; }
                mirror(&self.em, &*self.t3, &*self.side).await;
                for x in std::mem::take(&mut *self.em.open.lock().unwrap()).into_iter().rev() { self.pending.push_front(x); }
                self.end_runs();
                self.revoke().await;
                let mut order = vec![r.harness()];
                order.extend(s.route.as_ref().map(Route::harness));
                self.em.set(|s| { s.phase = Phase::Starting; s.thread = None; s.harness = None; s.last_thread = None; s.mirrored = None; s.original = None; s.return_asked = None; s.route = None; s.cause = None; });
                self.start(Some(order)).await;
            }
            _ => {
                self.em.set(|s| { s.original = None; s.return_asked = None; });
                self.recover(None).await;
            }
        }
    }
    /// Toby stays on the replacement: it becomes his relay setting, and he is not asked again.
    async fn stay(&mut self) {
        let s = self.em.set(|s| { s.original = None; s.cause = None; s.reason = Reason::Chosen; s.asked = s.route.as_ref().map(|r| r.model.clone()); s.asked_account = s.route.as_ref().map(|r| r.instance.clone()); });
        eprintln!("emergency: the user stays on {}", s.route.as_ref().map_or_else(String::new, Route::label));
        if let Some(r) = &s.route { self.side.keep_relay(r); }
        self.side.indicator(self.em.indicator());
    }
    async fn timer(&mut self) {
        let now = agent::now_ms();
        #[cfg(feature = "relay-only")]
        self.outage_timer();
        if self.grace_until.is_some_and(|t| t <= now) { self.revoke().await; }
        if self.em.phase() == Phase::Covering && !self.pending.is_empty() && self.retry_ms.is_none_or(|t| t <= now) {
            self.retry_ms = None;
            while let Some(r) = self.pending.pop_front() {
                if let Err(r) = self.deliver(r).await { if !self.requeue(r) { break; } }
            }
        }
        if self.relaunch_ms.is_some_and(|t| t <= now) && self.em.phase() == Phase::NoCover {
            self.relaunch_ms = None;
            if !self.em.state.lock().unwrap().waiting { self.start(None).await; }
        }
        // The recovery card's minute is over: Heimdall searches by itself, in the order the card was built from.
        let open = { let s = self.em.state.lock().unwrap(); s.choice.clone().filter(|c| c.until_ms <= now && s.phase == Phase::Choosing) };
        if let Some(open) = open {
            eprintln!("emergency: no choice on the recovery card; searching");
            return self.search(open.order.iter().map(Route::harness).collect()).await;
        }
        let s = self.em.state.lock().unwrap().clone();
        if s.phase == Phase::Local && s.next_probe_ms <= now {
            // The local engine stands in: is the main model back?
            match self.probe.probe(s.fallback.as_ref()).await {
                Ok(()) => {
                    // Asked, never switched (30 Oct 01:2x): the local stand-in lasts until Toby answers. His Yes picks the
                    // main model (`Msg::Model` ends this phase), his No ends it on the local model (`keep_local`); an
                    // unanswered card is asked again at the next check, half an hour on.
                    eprintln!("emergency: the main model answers again; asking the user whether the agent goes back to it");
                    if let Some(m) = &s.fallback { self.side.restore_model(m); }
                    self.em.set(|s| { s.next_probe_ms = agent::now_ms() + 30 * 60_000; });
                }
                Err(_) => { self.em.set(|s| { s.failed_probes += 1; let c = Cause::from_json(s.cause.as_ref().unwrap_or(&Value::Null)).unwrap_or(Cause::NoAnswer); s.next_probe_ms = em::next_probe_ms(&c, s.failed_probes, agent::now_ms()); }); }
            }
            return;
        }
        // A relay covers after a switch: the original is checked, and Toby asked when it works (never switched to).
        // Waiting for a relay account he chose to wait for: it takes over again once it works.
        let waiting_relay = s.phase == Phase::NoCover && s.waiting && matches!(s.original, Some(Original::Relay(_)));
        if (s.phase == Phase::Covering || waiting_relay) && s.return_asked.is_none() && !s.return_ready && !s.going_back && s.next_probe_ms <= now && (s.original.is_some() || s.reason == Reason::Emergency) {
            return self.check_original().await;
        }
        let due = s.phase == Phase::NoCover && s.reason == Reason::Emergency && s.next_probe_ms <= now;
        if due {
            match self.probe.probe(s.model.as_ref()).await {
                Ok(()) => self.recover(None).await,
                Err(e) => {
                    let s = self.em.set(|s| { s.failed_probes += 1; let c = Cause::from_json(s.cause.as_ref().unwrap_or(&Value::Null)).unwrap_or(Cause::NoAnswer); s.next_probe_ms = em::next_probe_ms(&c, s.failed_probes, agent::now_ms()); });
                    eprintln!("emergency: the agent still fails ({}); next check at {}", bounded(&e, 200), em::clock(s.next_probe_ms));
                }
            }
        }
    }
    /// The probe passed: the thread wraps up, its token dies, and the agent's next turn is the proof. Everything the
    /// thread saw and did is in Pi's conversation already (`mirror`); the turn only says he is back, no hand-off.
    async fn recover(&mut self, summary: Option<String>) {
        let s = self.em.state.lock().unwrap().clone();
        let thread = s.thread.clone();
        if let Some(thread) = &thread {
            if summary.is_none() {
                let _ = self.t3.send(thread, &agent::identity::tokens(WRAP_UP, &agent::identity::current())).await;
            }
        }
        mirror(&self.em, &*self.t3, &*self.side).await;
        self.end_runs();
        self.revoke().await;
        self.forget_context();
        let cause = Cause::from_json(s.cause.as_ref().unwrap_or(&Value::Null)).unwrap_or(Cause::NoAnswer);
        let mut back = format!("You are back: your agent failed at {} ({}) and answers again at {}.", em::clock(s.since_ms), cause.sentence(), em::clock(agent::now_ms()));
        match (&s.harness, &thread) {
            (Some(h), Some(t)) => back.push_str(&format!(" Meanwhile {h} acted as you in T3 thread {t}: everything it was told, said and did is in your conversation above, in order. Carry on from there.")),
            _ => back.push_str(" No relay agent answered; what reached you meanwhile is in your conversation above, marked as relayed."),
        }
        back.push_str(&format!("\n{} hears that you are back when this turn answers; answer what still needs you, briefly.", agent::identity::user_start()));
        self.close_cards();
        self.em.set(|s| { s.phase = Phase::Trial; s.mirrored = None; s.original = None; s.last_route = s.route.take(); s.failed = None; s.waiting = false; s.resume = None; });
        self.side.indicator(ui::RelayIndicator::Off);
        eprintln!("emergency: the agent answers a probe; handing back");
        self.side.release(Some(agent::identity::names_only(&back, &agent::identity::current())));
    }
    /// The hand-back turn answered: emergency mode is over (or the local engine stands in until the main model is back).
    async fn finish(&mut self) {
        let _ = std::fs::remove_dir_all(self.em.data.join(em::DIR).join("images")); phone_images::clear(&self.em.data);
        let local = self.em.state.lock().unwrap().fallback.is_some();
        eprintln!("emergency: off; the agent is back{}", if local { " on the local engine" } else { "" });
        self.side.record(&format!("{}end:{}", agent::notice::EMERGENCY_COVER, agent::now_ms()), "[Emergency mode over] Your agent answers again; the relay agent stood down.");
        self.side.cue(ui::HealthCue::Recovered { key: "emergency".into(), part: ui::Part::Agent, label: "Agent back".into() });
        self.side.say("I'm back.");
        self.side.pause_background(None);
        self.em.set(|s| {
            s.phase = if local { Phase::Local } else { Phase::Off };
            // The route went to `last_route` at the hand-back (`recover`).
            if let (Some(t), Some(h)) = (s.thread.take(), s.harness.take()) { s.last_thread = Some((t, h, agent::now_ms())); }
            s.did.clear();
            s.resume = None;
            if local { s.failed_probes = 0; s.next_probe_ms = s.cause.as_ref().and_then(Cause::from_json).map_or(agent::now_ms() + 2 * 60_000, |c| em::next_probe_ms(&c, 0, agent::now_ms())); } else { s.cause = None; }
        });
        self.side.indicator(ui::RelayIndicator::Off);
    }
    /// Agent off (or no way back): the thread is told to stop and the token dies; nothing is said.
    async fn stand_down(&mut self, why: &str) {
        let thread = self.em.state.lock().unwrap().thread.clone();
        if let Some(thread) = &thread { let _ = self.t3.send(thread, &format!("Stop acting now: {why}. For two more minutes Heimdall's tools take only `emergency_end` with a short summary of what you did; then they stop working.")).await; }
        mirror(&self.em, &*self.t3, &*self.side).await;
        self.end_runs();
        self.revoke().await;
        // The thread's last `end` is recorded, not refused: an end-only token for `END_GRACE_MS`. Agent off closed the
        // agent's delivery gate, so this server has its own, always open: it reaches no host tool, only `status` and
        // `end`, which record and answer and deliver nothing to Toby.
        if let Some(thread) = &thread {
            self.issue_scoped(thread, Allow::Only(&[]), Arc::new(agent::delivery::DeliveryGate::new(true))).await;
            self.grace_until = Some(agent::now_ms() + END_GRACE_MS);
        }
        self.pending.clear();
        self.relaunch_ms = None;
        self.close_cards();
        self.em.set(|s| { s.original = None; s.failed = None; s.waiting = false; s.resume = None; });
        // Relay mode is Toby's setting: Agent back on starts it again (the supervisor's `choose`).
        self.em.set(|s| { s.phase = Phase::Off; s.reason = Reason::Emergency; s.mirrored = None; if let (Some(t), Some(h)) = (s.thread.take(), s.harness.take()) { s.last_thread = Some((t, h, agent::now_ms())); s.last_route = s.route.clone(); } s.route = None; s.did.clear(); s.cause = None; });
        *self.em.role_cued.lock().unwrap() = RoleCue::default();
        let _ = std::fs::remove_dir_all(self.em.data.join(em::DIR).join("images")); phone_images::clear(&self.em.data);
        self.forget_context();
        // The Bridge may have been held again meanwhile (Agent back on before this ran): it must not stay deaf.
        self.side.release(None);
        self.side.pause_background(None);
        self.side.indicator(ui::RelayIndicator::Off);
        eprintln!("emergency: off ({why})");
    }
    #[cfg(feature = "relay-only")]
    async fn hop_server(&self) -> std::result::Result<(McpServer, Arc<HopGrant>), String> {
        let grant = Arc::new(HopGrant::default());
        let own = Arc::new(Own { em: self.em.clone(), t3: self.t3.clone(), side: self.side.clone(), hop: Some(grant.clone()) });
        let scope = Scope { token: em::new_token(), allow: Allow::All, own };
        McpServer::start_scoped(self.host.clone(), self.archive.clone(), self.gate.clone(), scope).await
            .map(|server| (server, grant)).map_err(|_| "could not start a relay check-in server".into())
    }
    /// A new token and scoped server for `thread` with every main tool; the old ones die first.
    async fn issue(&mut self, thread: &str) { self.issue_scoped(thread, Allow::All, self.gate.clone()).await }
    /// `issue` with these host tools (none: only `status` and `end`), gated by `gate`.
    async fn issue_scoped(&mut self, thread: &str, allow: Allow, gate: Arc<agent::delivery::DeliveryGate>) {
        self.revoke().await;
        let token = em::new_token();
        let own = Arc::new(Own { em: self.em.clone(), t3: self.t3.clone(), side: self.side.clone(), hop: None });
        let scope = Scope { token: token.clone(), allow, own };
        match McpServer::start_scoped(self.host.clone(), self.archive.clone(), gate, scope).await {
            Ok(server) => {
                if let Err(e) = em::write_connection(&self.em.data, &server.url, &token, thread) { eprintln!("emergency: CLI connection not written: {e:#}"); }
                self.server = Some(server);
                self.token = Some(token);
            }
            Err(e) => eprintln!("emergency: relay server did not start: {e:#}"),
        }
    }
    /// The relay ended: its followers stop, and the island is no longer working for it.
    fn end_runs(&self) {
        self.em.generation.fetch_add(1, Ordering::AcqRel);
        self.em.open.lock().unwrap().clear();
        #[cfg(feature = "relay-only")]
        if self.em.relay_fail_streak.swap(0, Ordering::AcqRel) > 0 {
            self.em.last_fail_notify_ms.store(0, Ordering::Release);
            self.side.dismiss(RELAY_FAIL_NOTICE_ID);
        }
        if self.em.runs.swap(0, Ordering::AcqRel) > 0 { self.side.working(false); }
    }
    /// The takeover's context file goes with the relay (it quotes Toby).
    fn forget_context(&self) { let _ = std::fs::remove_file(self.em.data.join(em::DIR).join(em::CONTEXT)); }
    async fn revoke(&mut self) {
        self.grace_until = None;
        self.token = None;
        if let Err(e) = em::remove_connection(&self.em.data) { eprintln!("emergency: CLI connection not removed: {e:#}"); }
        if let Some(server) = self.server.take() { server.shutdown().await; }
    }
}
// ---- night1206 fallback ---- (bug note 2026-12-06T13-26-58 point 3) relay mode on a local model never goes to the
// cloud by itself: one ask per stall (`local_fallback`), a remembered yes falls back as any relay does.
impl Running {
    /// The local relay model did not answer: asked once in this stall (the card and one line); after a wait, the waiting
    /// line only. False: the yes is remembered, and the caller goes on as for any relay.
    fn local_stalled(&mut self, cloud: Vec<Harness>) -> bool {
        let can = !cloud.is_empty();
        let next = self.em.local_hold.lock().unwrap().stalled(agent::now_ms(), can, cloud);
        match next {
            crate::local_fallback::Next::Fallback => false,
            crate::local_fallback::Next::Ask(id) => {
                eprintln!("emergency: the local relay model does not answer; asking whether a cloud model stands in");
                self.side.cue(ui::HealthCue::Notice { part: ui::Part::Agent, label: "Your local model isn't answering".into() });
                self.side.say(crate::local_fallback::LINE);
                self.side.notice(crate::local_fallback::card(&id, agent::now_ms()));
                true
            }
            crate::local_fallback::Next::Wait => { self.side.notice(crate::local_fallback::waiting()); true }
        }
    }
    /// The local relay model answers (it covers, or its outage is over): the stall ends, and an open card goes.
    pub(super) fn local_answered(&self) {
        let local = self.em.state.lock().unwrap().route.as_ref().is_some_and(|r| crate::local_fallback::is_local(&r.instance, &r.model));
        if !local { return; }
        if let Some(id) = self.em.local_hold.lock().unwrap().recovered() { self.side.dismiss(&id); }
    }
    /// The relay's account failed with relay mode on a local model and no yes: no recovery card counting down to the
    /// cloud. The local model is tried again at the relaunch, and he is asked once. False: not such a relay.
    async fn local_offer(&mut self, failed: &routing::Failed) -> bool {
        let options = self.em.options.lock().unwrap().clone();
        let Some(model) = crate::local_fallback::local_choice(options.relay_model.as_deref(), options.relay_account.as_deref()) else { return false };
        if self.em.reason() != Reason::Chosen || self.em.local_hold.lock().unwrap().cloud_ok() { return false; }
        let now = agent::now_ms();
        let catalog = self.t3.catalog().await.unwrap_or_default();
        let live = self.t3.quotas().await;
        let quotas = { let s = self.em.state.lock().unwrap().clone(); s.with_spent(live, now) };
        let (_, cloud) = crate::local_fallback::split(routing::failover(&catalog, &quotas, failed, &options.order, true), model);
        eprintln!("emergency: relay mode's local model failed; trying it again at the relaunch, nothing else by itself");
        self.em.set(|s| { s.phase = Phase::NoCover; s.choice = None; });
        self.relaunch_ms = Some(now + RELAUNCH_MS);
        self.side.indicator(self.em.indicator());
        self.local_stalled(cloud)
    }
    /// His answer to the card ("" when he closed it: a wait).
    async fn local_answer(&mut self, request_id: &str, label: &str) {
        let answer = self.em.local_hold.lock().unwrap().answer(request_id, label);
        self.side.dismiss(request_id);
        match answer {
            None => {}
            Some(crate::local_fallback::Answer::Cloud(cloud)) => {
                eprintln!("emergency: a cloud model may stand in for the local relay model, now and from now on");
                self.side.remember_cloud_fallback();
                #[cfg(feature = "relay-only")]
                if self.local_outage_answer(true) { return; }
                if self.em.phase() == Phase::NoCover {
                    self.relaunch_ms = None;
                    self.em.set(|s| s.phase = Phase::Starting);
                    self.side.indicator(self.em.indicator());
                    self.start(if cloud.is_empty() { None } else { Some(cloud) }).await;
                }
            }
            Some(crate::local_fallback::Answer::Wait) => {
                eprintln!("emergency: waiting for the local relay model");
                #[cfg(feature = "relay-only")]
                if self.local_outage_answer(false) { return; }
                self.side.notice(crate::local_fallback::waiting());
            }
        }
    }
}
// ---- end night1206 fallback ----

/// The head of the tools note: a relayed input it opens is Heimdall's own message, never mirrored as the relay's.
const TOOLS_NOTE: &str = "[Heimdall was updated]";
/// Each tool Heimdall serves the relay (`mcp_contract::tools()`), by name: a digest of its whole definition.
fn tool_digests() -> std::collections::BTreeMap<String, String> {
    use sha2::Digest;
    agent::mcp::tools().as_array().into_iter().flatten().filter_map(|t| {
        let name = t["name"].as_str()?.to_string();
        let digest = sha2::Sha256::digest(t.to_string().as_bytes()).iter().take(8).map(|b| format!("{b:02x}")).collect();
        Some((name, digest))
    }).collect()
}
/// The line the relay thread reads before its next input when Heimdall's tools changed since it learned them: the
/// tools by name, and how to load them again. None when nothing changed. A thread that learned none (state written
/// before this field) is told every definition may be old.
pub(crate) fn tools_note(learned: &std::collections::BTreeMap<String, String>, now: &std::collections::BTreeMap<String, String>) -> Option<String> {
    // MCP rebuild (20 Nov): every Heimdall tool is loaded up front (`_meta["anthropic/alwaysLoad"]`) and the session is
    // told to list again on a change, so the note no longer sends the relay to ToolSearch (the 15 Nov spike); it names
    // what changed and the CLI as the fallback when a field still seems missing.
    let fresh = "Their current definitions were sent to you again with this update; use those, not any copy earlier in this conversation.";
    // Bug note 2026-11-04T23-37-22: a harness can keep the definition it loaded when the thread began.
    let other = " If a definition you have still lacks a field a note, error or Heimdall's docs name, use his CLI: its `tools` lists the current definitions and `call <tool> '<json>'` runs one, checked by Heimdall's server itself.";
    if learned.is_empty() {
        return Some(format!("{TOOLS_NOTE} Its tools may have changed since you loaded them. {fresh}{other}"));
    }
    let changed: Vec<&str> = now.iter().filter(|(n, d)| learned.get(*n) != Some(*d)).map(|(n, _)| n.as_str()).collect();
    if changed.is_empty() { return None; }
    Some(format!("{TOOLS_NOTE} These tools changed: {}. {fresh}{other}", changed.join(", ")))
}

// ---- relay rules (merged review B3) ----
/// The relay threads whose rules are remembered (the covering one, the ones it may go back to).
const RULES_THREADS: usize = 16;
#[derive(Default)]
struct RuleRefresh {
    note: Option<String>,
    general: bool,
    private: Option<String>,
}
impl RuleRefresh {
    fn record(&self, state: &mut State, thread: &str) {
        if self.general { state.learn_rules(thread); }
        if let Some(id) = &self.private { remember_revision(&mut state.private_rules, thread, id); }
    }
}
fn revision(text: &str) -> String {
    use sha2::Digest;
    format!("{:x}", sha2::Sha256::digest(text.as_bytes()))
}
fn pending_revision(rows: &[(String, String)], thread: &str, text: String) -> Option<(String, String)> {
    let id = revision(&text);
    (!rows.iter().any(|(t, v)| t == thread && v == &id)).then_some((id, text))
}
fn remember_revision(rows: &mut Vec<(String, String)>, thread: &str, id: &str) {
    rows.retain(|(t, _)| t != thread);
    rows.push((thread.to_owned(), id.to_owned()));
    rows.drain(..rows.len().saturating_sub(RULES_THREADS));
}
fn private_part(layer: &str) -> &str {
    layer.split_once(agent::environment::END).map_or(layer, |(_, own)| own).trim()
}
fn current_private(data: &Path) -> Option<String> {
    let layer = std::fs::read_to_string(agent::environment::file(data)).ok()?;
    let text = agent::identity::tokens(private_part(&layer), &agent::identity::current());
    let exe = std::env::current_exe().ok()?;
    Some(agent::harness::fill_paths(&text, &exe, Some(&agent::tool_log::path(data)), Some(data)))
}
fn with_private(update: Option<&str>, rules: &str) -> String {
    let head = update.and_then(|n| n.strip_suffix(RULES_END)).unwrap_or(RULES_NOTE).trim_end();
    let rules = if rules.is_empty() { "(No private standing rules remain.)" } else { rules };
    format!("{head}\n\nReplace all previous private setup notes and standing rules for this install with the following. Keep the generated environment and all other instructions.\n\n{rules}\n\n{RULES_END}")
}
/// The head of the rules update. It begins as the tools note does, so the mirror knows it as Heimdall's own.
const RULES_NOTE: &str = "[Heimdall was updated] Your standing rules changed.";
/// The prompt's sections that state what the relay's messages no longer repeat, and how a reply is said.
const RULE_SECTIONS: &[&str] = &["Your replies", "Each message", "Messages that wake you", "Your reply", "Talking while you work", "Check or answer"];
/// The paragraph that says what a finished task's notice no longer says.
const RULE_CLOSING: &str = "Finished tasks close themselves";
/// Those sections of `prompt`, as written. `None` when one is missing: the thread keeps the old envelope.
fn changed_rules(prompt: &str) -> Option<String> {
    let mut parts: Vec<&str> = vec![];
    for name in RULE_SECTIONS {
        let heading = format!("\n## {name}\n");
        let start = prompt.find(&heading)? + 1;
        let body = start + heading.len() - 1;
        let end = prompt[body..].find("\n## ").map_or(prompt.len(), |n| body + n);
        parts.push(prompt[start..end].trim_end());
    }
    let start = prompt.find(RULE_CLOSING)?;
    let end = prompt[start..].find("\n\n").map_or(prompt.len(), |n| start + n);
    parts.push(prompt[start..end].trim_end());
    Some(parts.join("\n\n"))
}
/// Which rules this build's prompt states: a digest of those sections, so a change to one is sent once by itself.
fn rules_version() -> &'static str {
    static VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    VERSION.get_or_init(|| {
        use sha2::Digest;
        let rules = changed_rules(agent::relay_prompt::TEMPLATE).unwrap_or_default();
        sha2::Sha256::digest(rules.as_bytes()).iter().take(8).map(|b| format!("{b:02x}")).collect()
    })
}
/// The update a thread briefed by an older build reads once, from this build's filled `prompt`.
fn rules_note(prompt: &str) -> Option<String> {
    let rules = changed_rules(prompt)?;
    Some(format!("{RULES_NOTE} What follows replaces those parts of the prompt this thread started with; everything else there stands. Later messages rely on it: a voice turn arrives as its transcript lines alone, and no message repeats these rules. There is nothing to answer about the update itself.\n\n{rules}\n\n[End of the update. This turn's message follows.]"))
}
// ---- end relay rules ----

// ---- t3native ---- parity gaps 14 and 15 (21 Nov): Heimdall T3's relay is its agent for as long as Heimdall T3 runs
// (no built-in agent to switch back to), so `emergency_status` and `emergency_end` say so. `emergency_end` stays: when
// the relay's account fails, a cover thread on another account runs in emergency mode and hands back with it (the
// failover tests); only the chosen relay itself has nothing to hand back to.
/// `emergency_end`'s answer to Heimdall T3's own relay (relay mode), which has nothing to hand back to.
const T3_NO_END: &str = "NOT_CHANGED: Heimdall has no built-in agent to hand back to: you are its agent for as long as it runs. Keep acting for the user.";
/// The relay's own tools: `emergency_status` and `emergency_end`, worded for Heimdall T3 when `t3`.
fn own_definitions(t3: bool) -> Vec<Value> {
    let none = json!({"type":"object","properties":{},"additionalProperties":false});
    let status = if t3 {
        "Who you are acting as (Heimdall's agent, its relay thread) and since when, the client you connected with, and, while an account fails, when Heimdall checks it again.".to_owned()
    } else {
        "Who you are acting as and why (relay mode, or what failed and since when), the client you connected with, and when Heimdall checks his agent again.".to_owned()
    };
    let mut out = vec![json!({"name":"emergency_status","description":status,"inputSchema":none,
        "annotations":{"title":"Relay status","readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false}})];
    let end = if t3 {
        "Emergency mode only (you cover while the relay's account fails): hand back to Heimdall's relay with a summary of what you did. Heimdall checks that account first and says if it still fails.".to_owned()
    } else {
        "Emergency mode: hand back to Heimdall with a summary of what you did. He checks his agent first and says if it still fails.".to_owned()
    };
    out.push(json!({"name":"emergency_end","description":end,
        "inputSchema":{"type":"object","properties":{"summary":{"type":"string","minLength":1,"maxLength":4000}},"required":["summary"],"additionalProperties":false},
        "annotations":{"title":"End the relay","readOnlyHint":false,"destructiveHint":true,"idempotentHint":true,"openWorldHint":false}}));
    out
}
/// `emergency_status` in relay mode (the chosen relay): the relay-only app words it without a built-in agent.
fn chosen_status(t3: bool, since: &str, user: &str, harness: &str, thread: &str, client: &str) -> String {
    if t3 {
        format!("Relay since {since}: you are Heimdall's agent, {harness} in T3 thread {thread}. Heimdall has no built-in agent; you act for {user} for as long as it runs.{client}")
    } else {
        format!("Relay mode since {since}: {user} chose to run Heimdall's agent as you, {harness} in T3 thread {thread}. It lasts until he switches back.{client}")
    }
}
#[cfg(test)]
mod t3_own_tools_tests {
    use super::*;
    #[test]
    fn heimdall_t3s_relay_tools_never_speak_of_a_built_in_agent() {
        let names = |t3| own_definitions(t3).iter().map(|d| d["name"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        assert_eq!(names(false), ["emergency_status", "emergency_end"]);
        assert_eq!(names(true), ["emergency_status", "emergency_end"], "a cover thread hands back with emergency_end");
        let defs = own_definitions(true);
        let (status, end) = (defs[0]["description"].as_str().unwrap(), defs[1]["description"].as_str().unwrap());
        let line = chosen_status(true, "09:12", "Toby", "claudeAgent", "th-1", "");
        for text in [status, end, line.as_str(), T3_NO_END] {
            assert!(!text.contains("switches back") && !text.contains("checks his agent"), "{text}");
        }
        assert!(line.contains("no built-in agent") && line.contains("th-1"), "{line}");
        assert!(T3_NO_END.contains("no built-in agent"));
        assert!(chosen_status(false, "09:12", "Toby", "claudeAgent", "th-1", "").contains("until he switches back"), "the personal edition's line is unchanged");
    }
}
// ---- end t3native ----

#[derive(Default)]
struct HopGrant {
    named: std::sync::atomic::AtomicBool,
    checked: AtomicU64,
    live: std::sync::atomic::AtomicBool,
}
impl Own {
    fn staging(&self) -> Option<&HopGrant> {
        self.hop.as_deref().filter(|g| !g.live.load(Ordering::Acquire))
    }
}

#[cfg(feature = "relay-only")]
fn subscription_refusal(reply: &str) -> bool {
    let line = reply.trim().to_ascii_lowercase().replace('’', "'");
    let line = line.strip_prefix("error:").unwrap_or(&line).trim_start();
    line.len() < 500 && ["claude code can't use your claude subscription", "claude code cannot use your claude subscription"]
        .iter().any(|prefix| line.starts_with(prefix))
}

#[cfg(feature = "relay-only")]
const HOP_RESTORE_FAILED: &str = "relay connection restoration failed";

// Issue in a private sibling tree. binding::issue/clear prune use markers,
// which would otherwise let a spent incumbent token be claimed on rollback.
#[cfg(feature = "relay-only")]
struct HopBinding {
    dir: std::path::PathBuf,
    file: std::path::PathBuf,
    saved: bool,
}
#[cfg(feature = "relay-only")]
impl HopBinding {
    fn save(data: &std::path::Path) -> std::io::Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        let file = data.join(heimdall_emergency::binding::FILE);
        let dir = data.join(em::DIR).join(format!(".hop-{}", uuid::Uuid::new_v4()));
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let mut backup = Self { dir, file, saved: false };
        std::fs::create_dir(backup.dir.join(em::DIR))?;
        match std::fs::hard_link(&backup.file, backup.dir.join("original")) {
            Ok(()) => {
                backup.saved = true;
                std::fs::hard_link(&backup.file, backup.dir.join(heimdall_emergency::binding::FILE))?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        Ok(backup)
    }
    fn publish(&self, issued: bool) -> std::io::Result<()> {
        self.replace(issued.then(|| self.dir.join(heimdall_emergency::binding::FILE)))
    }
    fn restore(&self) -> std::io::Result<()> {
        self.replace(self.saved.then(|| self.dir.join("original")))
    }
    fn replace(&self, source: Option<std::path::PathBuf>) -> std::io::Result<()> {
        if let Some(source) = source { return std::fs::rename(source, &self.file); }
        match std::fs::remove_file(&self.file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }
}
#[cfg(feature = "relay-only")]
impl Drop for HopBinding {
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.dir); }
}

/// The relay agent's own tools and the record of everything it does.
struct Own { em: Arc<Emergency>, t3: Arc<dyn CoverT3>, side: Arc<dyn Side>, hop: Option<Arc<HopGrant>> }
#[async_trait]
impl ScopedTools for Own {
    fn definitions(&self) -> Vec<Value> {
        own_definitions(crate::edition::RELAY_ONLY)
    }
    async fn call(&self, name: &str, args: &Value, permit: &agent::delivery::DeliveryPermit) -> Option<Result<String>> {
        // ScopedTools runs before every host dispatch. Only these read-only calls
        // may pass while checking in. Discovery cannot even make those calls.
        let staging = self.staging();
        if let Some(grant) = staging {
            if !grant.named.load(Ordering::Acquire) || !matches!(name, "islands_list" | "emergency_status") {
                return Some(Err(anyhow::anyhow!("Relay takeover pending. Check in with islands_list first.")));
            }
        } else {
            self.em.last_call_ms.store(agent::now_ms(), Ordering::Release);
        }
        // Bug note 2026-12-15T02-53-07 (review of the second fix): a line to Toby, whatever it answers.
        if matches!(name, "speak" | "ask") { self.em.spoke_now(); }
        // Asked before the host plays the line (`ScopedTools::call` comes first).
        if matches!(name, "speak" | "ask") {
            let line = args["text"].as_str().or_else(|| args["question"].as_str()).unwrap_or("");
            if tokio::time::timeout(EARLY_WAIT, answers_before_speech(&self.em, &*self.t3, &*self.side, line)).await.is_err() {
                eprintln!("emergency: the relay's earlier answer not read in time; its line goes first");
            }
        }
        // Bug note 2026-12-15T02-53-07: a `speak` line in the turn that answers exactly one task result is that result's
        // reply: its playback tells it, its miss brings it back, and a NO_REPLY after it plays is no miss.
        // Named by this call itself (its permit, the one the host's `speak` gets next), never by its words alone: a stale
        // link of an earlier call is cleared first (review of the second fix).
        if name == "speak" { crate::bridge::Tools::speak_answers_clear(permit); }
        if let (true, Some(line)) = (name == "speak", args["text"].as_str()) {
            match tokio::time::timeout(EARLY_WAIT, speaking_result(&self.em, &*self.t3)).await {
                Ok(Some(input)) => crate::bridge::Tools::speak_answers(permit, line, &input),
                Ok(None) => {}
                Err(_) => eprintln!("emergency: the speaking turn was not read in time; its line answers no task result"),
            }
        }
        match name {
            "emergency_status" => {
                let s = self.em.state.lock().unwrap().clone();
                if s.phase == Phase::Off { return Some(Ok("The relay is over; nothing to cover. Call `emergency_end` with your summary if you have not.".into())); }
                // A captured incumbent grant still identifies its own thread during staging.
                let trying = s.trying.as_ref().filter(|_| staging.is_some() || s.thread.is_none());
                let (thread, harness) = match (&s.thread, &s.harness, trying) {
                    (_, _, Some((t, h))) => (t.clone(), h.clone()),
                    (Some(t), Some(h), _) => (t.clone(), h.clone()),
                    _ => ("?".into(), "?".into()),
                };
                // MCP rebuild (20 Nov): which client (harness) the thread connected with, as its proxy recorded it.
                let client = heimdall_emergency::mcp::client_line_for(&self.em.data, &thread, s.since_ms).map(|l| format!(" {l}")).unwrap_or_default();
                if s.reason == Reason::Chosen {
                    return Some(Ok(chosen_status(crate::edition::RELAY_ONLY, &em::clock(s.since_ms), &agent::identity::user(), &harness, &thread, &client)));
                }
                let parsed = Cause::from_json(s.cause.as_ref().unwrap_or(&Value::Null));
                let cause = parsed.as_ref().map_or_else(|| "unknown".into(), |c| c.sentence());
                // The next check is not the quota's reset: say which one is known.
                let reset = match parsed {
                    Some(Cause::Quota { reset_ms: Some(at), .. }) => format!(" The quota resets at {}.", em::clock(at)),
                    Some(Cause::Quota { reset_ms: None, .. }) => " The quota's reset time is unknown; the next check is not the reset.".into(),
                    _ => String::new(),
                };
                // ---- t3native ---- Heimdall T3 has no built-in agent: what it checks again is the relay's account.
                let again = if crate::edition::RELAY_ONLY { "Heimdall checks the relay's account again at" } else { "Heimdall checks his agent again at" };
                Some(Ok(format!("Emergency mode since {}: {cause} You cover as {harness} in T3 thread {thread}.{reset} {again} {}.{client}",
                    em::clock(s.since_ms), em::clock(s.next_probe_ms))))
            }
            "emergency_end" => {
                let summary = args["summary"].as_str().filter(|s| !s.trim().is_empty() && s.len() <= 4000);
                let Some(summary) = summary else { return Some(Err(anyhow::anyhow!("INVALID_ARGUMENT: summary: say what you did (1-4000 characters)"))) };
                let (tx, rx) = oneshot::channel();
                if self.em.tx.lock().unwrap().send(Msg::HandBack(summary.into(), tx)).is_err() { return Some(Err(anyhow::anyhow!("Heimdall is stopping"))); }
                Some(rx.await.context("Heimdall did not answer the hand-back"))
            }
            _ => None,
        }
    }
    /// The relay's calls go to the same tools.log as Pi's (bug note 2026-11-05T02-53-27-4).
    fn tool_log(&self) -> Option<std::path::PathBuf> { self.staging().is_none().then(|| agent::tool_log::path(&self.em.data)) }
    fn record(&self, name: &str, args: &Value, result: &std::result::Result<String, String>) {
        self.record_action(name, args, result, "")
    }
    fn record_action(&self, name: &str, args: &Value, result: &std::result::Result<String, String>, action: &str) {
        if let Some(grant) = self.staging() {
            if result.is_ok() && grant.named.load(Ordering::Acquire) && matches!(name, "islands_list" | "emergency_status") {
                grant.checked.store(agent::now_ms(), Ordering::Release);
            }
            return;
        }
        self.em.last_call_ms.store(agent::now_ms(), Ordering::Release);
        // ---- night1130 relay-switch ---- a check-in after a switch is seen at once (bug note 2026-11-30T07-24-00 item 4).
        #[cfg(feature = "relay-only")]
        crate::harness_t3n::tool_answered();
        if matches!(name, "emergency_status" | "emergency_end") { return; }
        // ---- dup1214 ---- a `speak` is named by its call (its action id): shown live, its `said to` record and its
        // spoken record are one row, a replay of it adds none, and another call with the same words is a row of its own.
        let call = (name == "speak" && !action.is_empty()).then(|| crate::chat_history::speak_call(action));
        self.side.tool_call_as(name, args, result, call.as_deref());
        let what = describe(name, args);
        let outcome = match result { Ok(t) => bounded(t, 200), Err(e) => format!("failed: {}", bounded(e, 200)) };
        self.em.set(|s| { if s.did.len() < 50 { s.did.push(format!("{what} → {outcome}")); } });
        let id = call.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        self.side.record(&format!("{}{id}", agent::notice::EMERGENCY_COVER), &agent::identity::names_only(&format!("[Relay agent] {what} → {outcome}"), &agent::identity::current()));
    }
}
/// (total context continuity, no hand-off summaries): Pi's session mirrors the relay thread.
/// Every message in it goes in whole; each action the relay took becomes one plain line with its result, never a
/// replayed tool call (the tool sets differ). Heimdall's own tools reach Pi live as `[Relay agent] …` lines (`Own`), so
/// their CLI commands are left out here; the relayed inputs are in Pi's session already (held), and the takeover's
/// first message is Pi's own context. Idempotent: each entry's id is its thread and position, and the position kept
/// in the state survives a restart.
///
/// ---- chat1214 ---- Each message's id says what it was (`said_of`): working text Toby never got is kept under
/// `WORKING_MIRROR`, so only replies are chat rows (`chat_history`). A hand-off's pass: while followed runs still work,
/// their undecided messages go in as working text (the runs are cut; `Said::Cut`), else everything is settled.
async fn mirror(em: &Arc<Emergency>, t3: &dyn CoverT3, side: &dyn Side) { mirror_pass(em, t3, side, Asker::Handoff).await; }
/// ---- chat1214 ---- Who asks for a mirror pass; which `Pass` it is is read when it runs, from the runs followed then.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asker {
    /// A follower whose run works: `Pass::Live`.
    Working,
    /// A follower settling, counting this many followers as its own (itself, or none once it left): `Pass::Settled`
    /// unless any other run is followed, then `Pass::Live`.
    Settling(usize),
    /// A hand-off before its runs are cut (`end_runs`): `Pass::Cut` while any run is followed, else `Pass::Settled`.
    Handoff,
}
/// How a mirror pass reads the messages no follower judged yet (`said_of`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pass {
    /// A followed run works: each waits, with everything after it, until judged or settled.
    Live,
    /// The followed runs are being cut: each is working text, never said, unless judged a reply later (`promote`).
    Cut,
    /// Nothing followed works: each reads by what follows it.
    Settled,
}
impl Asker {
    fn pass(self, followed: usize) -> Pass {
        match self {
            Asker::Working => Pass::Live,
            Asker::Settling(own) if followed > own => Pass::Live,
            Asker::Settling(_) => Pass::Settled,
            Asker::Handoff if followed > 0 => Pass::Cut,
            Asker::Handoff => Pass::Settled,
        }
    }
}
/// `mirror`, as `asker` needs it; `None` when nothing was read. Returns the pass it made.
async fn mirror_pass(em: &Arc<Emergency>, t3: &dyn CoverT3, side: &dyn Side, asker: Asker) -> Option<Pass> {
    let _one = em.mirroring.lock().await;
    // ---- chat1214 ---- a message cut by a hand-off and judged a reply since is a reply in the chat after all.
    for (thread, position, text) in em.promote() {
        for (i, part) in mirror_parts(&text).into_iter().enumerate() { side.record(&mirror_id(&thread, position, i, Some(Said::Reply)), &part); }
    }
    let (thread, after) = em.state.lock().unwrap().mirrored.clone()?;
    let mut items = match t3.activity(&thread, after).await {
        Ok(items) => items,
        Err(e) => { eprintln!("emergency: the relay thread was not mirrored this time: {e:#}"); return None }
    };
    // Relay role (climb 14 Dec): a completed compaction summarised the brief away; the next input reminds the thread of
    // its role, once per compaction however often this window is read again.
    if let Some(seen) = compacted(&items, |t| em.role_delivered(t)) { em.role_compaction(&thread, seen); }
    // Read after the timeline: a run followed by then counts, whatever it already wrote.
    let pass = asker.pass(em.runs.load(Ordering::Acquire));
    let said = said_of(&items, |p| em.judged(&thread, p), pass);
    if let Some(wait) = said.iter().position(|s| *s == Some(Said::Wait)) { items.truncate(wait); }
    let names = agent::identity::current();
    let texts: Vec<Option<String>> = items.iter().map(|item| mirror_text(item, &em.cli).map(|t| agent::identity::names_only(&t, &names))).collect();
    let (left_out, lines) = mirror_lines(&thread, &items, &said, &texts, side.mirror_budget());
    if let Some((id, note)) = left_out { side.record(&id, &note); }
    for (n, (position, parts)) in lines.into_iter().enumerate() {
        if let (Some(Said::Cut), Some(text)) = (said[n], &texts[n]) { em.provisionally(&thread, position, text); }
        for (id, part) in parts { side.record(&id, &part); }
        em.set(|s| if s.mirrored.as_ref().is_some_and(|(t, _)| t == &thread) { s.mirrored = Some((thread.clone(), position)); });
    }
    Some(pass)
}
/// ---- chat1214 ---- One mirror pass's notices, as `mirror_pass` records them: the left-out note (bug note
/// 2026-11-08T02-03-47), then each item's position with its parts, (id, text), none for an item left out or no line.
fn mirror_lines(thread: &str, items: &[Item], said: &[Option<Said>], texts: &[Option<String>], budget: usize) -> (Option<(String, String)>, Vec<(u64, Vec<(String, String)>)>) {
    let keep = bounded_keep(texts, said, budget);
    let left: Vec<u64> = items.iter().zip(texts).zip(&keep).filter(|((_, t), k)| t.is_some() && !**k).map(|((i, _), _)| i.position).collect();
    let note = left.first().zip(left.last()).map(|(first, last)| (format!("{}mirror:{}:{first}-{last}:left-out", agent::notice::EMERGENCY_COVER, safe(thread)),
        format!("[Relay agent: {} earlier items of its conversation are left out here so your context stays within its budget; they are in T3 thread {thread} (t3_thread_read)]", left.len())));
    let lines = items.iter().enumerate().map(|(n, item)| {
        let parts = texts[n].as_deref().filter(|_| keep[n]).map(mirror_parts).unwrap_or_default();
        (item.position, parts.into_iter().enumerate().map(|(i, part)| (mirror_id(thread, item.position, i, said[n]), part)).collect::<Vec<_>>())
    }).collect();
    (note, lines)
}
/// A mirrored text as its context entries: whole, in parts of at most `MIRROR_PART` bytes.
fn mirror_parts(text: &str) -> Vec<String> {
    let parts = split_whole(text, MIRROR_PART);
    let n = parts.len();
    parts.into_iter().enumerate().map(|(i, part)| if n > 1 { format!("{part}\n[part {} of {n}]", i + 1) } else { part }).collect()
}
/// The first of `texts` a mirror pass carries: the newest that fit `budget` bytes together (the newest always does).
fn bounded_from(texts: &[Option<String>], budget: usize) -> usize {
    let (mut bytes, mut from) = (0, texts.len());
    for (i, t) in texts.iter().enumerate().rev() {
        let Some(t) = t else { continue };
        if bytes + t.len() > budget && from < texts.len() { return from; }
        bytes += t.len();
        from = i;
    }
    0
}
/// ---- chat1214 ---- Which of `texts` a mirror pass carries, within the same `budget` as `bounded_from`: the newest
/// that fit together, except that a reply Toby got (`Said::Reply`) older than them takes the place of the oldest carried
/// items that are no reply (never the newest), so a long backlog never drops an answer from the chat. One that cannot
/// fit even so stays left out.
fn bounded_keep(texts: &[Option<String>], said: &[Option<Said>], budget: usize) -> Vec<bool> {
    let from = bounded_from(texts, budget);
    let mut keep: Vec<bool> = texts.iter().enumerate().map(|(i, t)| i >= from && t.is_some()).collect();
    if from == 0 { return keep; }
    let size = |i: usize| texts[i].as_ref().map_or(0, String::len);
    let newest = texts.iter().rposition(Option::is_some);
    let mut bytes: usize = (0..texts.len()).filter(|&i| keep[i]).map(size).sum();
    for r in (0..from).rev().filter(|&i| said.get(i).copied().flatten() == Some(Said::Reply) && texts[i].is_some()) {
        let (mut b, mut freed) = (bytes, vec![]);
        for j in from..texts.len() {
            if b + size(r) <= budget { break; }
            if keep[j] && Some(j) != newest && said.get(j).copied().flatten() != Some(Said::Reply) { b -= size(j); freed.push(j); }
        }
        if b + size(r) <= budget {
            for j in freed { keep[j] = false; }
            keep[r] = true;
            bytes = b + size(r);
        }
    }
    keep
}
/// ---- chat1214 ---- What a relay message was, for its mirror line's head.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Said {
    /// Passed on to Toby: a chat row.
    Reply,
    /// Working text before a tool call, or a turn's text never said: context only.
    Working,
    /// Undecided when a hand-off cut its run (`Pass::Cut`): context only, as working text, until judged a reply.
    Cut,
    /// Undecided while a followed run works (`Pass::Live`): mirrored on a later pass.
    Wait,
}
/// ---- dup1214 ---- The identity of the relay's message at `position` of `thread` as a reply passed on names it: its
/// mirror notice's id without the part (`mirror_id` with `Said::Reply`, up to the last `:`). The chat reads a mirror and
/// a spoken copy naming the same one as one message (`chat_history`).
pub(crate) fn reply_origin(thread: &str, position: u64) -> String {
    format!("{}mirror:{}:{position}", agent::notice::EMERGENCY_COVER, safe(thread))
}
/// A mirrored item's notice id: `mirror:<thread>:<position>:<part>`, under `WORKING_MIRROR` for text never said.
fn mirror_id(thread: &str, position: u64, part: usize, said: Option<Said>) -> String {
    let working = if matches!(said, Some(Said::Working | Said::Cut)) { WORKING_MIRROR } else { "mirror:" };
    format!("{}{working}{}:{position}:{part}", agent::notice::EMERGENCY_COVER, safe(thread))
}
/// What each of `items` (a mirror pass, oldest first) was; `None` for an item that is no assistant message. The
/// follower's settled turn decides (`judged`, by timeline position). A message it never judged waits while a followed run
/// works (`Pass::Live`: a steer or a tool call may still follow, or an early answer be passed on), is working text when
/// the runs are cut (`Pass::Cut`), and once settled reads by what follows it: working text when a tool call follows it
/// before the next input, else a reply.
fn said_of(items: &[Item], judged: impl Fn(u64) -> Option<bool>, pass: Pass) -> Vec<Option<Said>> {
    items.iter().enumerate().map(|(n, item)| {
        if item.kind != "assistant_message" { return None; }
        if let Some(reply) = judged(item.position) { return Some(if reply { Said::Reply } else { Said::Working }); }
        Some(match pass {
            Pass::Live => Said::Wait,
            Pass::Cut => Said::Cut,
            Pass::Settled => match items[n + 1..].iter().find(|i| i.kind == "user_message" || is_tool(&i.kind)) {
                Some(i) if is_tool(&i.kind) => Said::Working,
                _ => Said::Reply,
            },
        })
    }).collect()
}
/// Relay role (climb 14 Dec): which thread holds its role and the newest compaction counted (`Emergency::role_cued`).
#[derive(Default, Debug)]
pub(crate) struct RoleCue { held: Option<String>, counted: Option<(String, u64)>, sent: Vec<String> }
/// How many delivered reminders `RoleCue::sent` keeps (one per start or compaction; a few cover a mirror that lags).
const ROLE_SENT_KEPT: usize = 8;
/// The newest completed compaction in `items` (T3's `compaction` item; a failed, cancelled or interrupted one cut
/// nothing, as T3's own view counts it), and whether a later message of Heimdall's carries the role (the reminder in
/// its envelope, `without_role_cue`, that `delivered` confirms this process sent, or a brief). The marker quoted inside
/// Toby's words, a notice or a result is not a delivered reminder.
pub(crate) fn compacted(items: &[Item], delivered: impl Fn(&str) -> bool) -> Option<(u64, bool)> {
    let at = items.iter().filter(|i| i.kind == "compaction" && i.status == "completed").map(|i| i.position).max()?;
    let role = |t: &str| (without_role_cue(t).is_some() && delivered(t)) || t.starts_with(em::PROMPT_START) || t.starts_with(em::OPENING) || t.starts_with(em::OPENING_RELAY);
    Some((at, items.iter().any(|i| i.position > at && i.kind == "user_message" && role(i.text.trim()))))
}
/// The end of the rules update (`rules_note`).
const RULES_END: &str = "[End of the update. This turn's message follows.]";
/// A relay message as `Running::deliver` wrote it with the role reminder in its envelope (first, or after the rules
/// update and the tools note, before the input), returned without that reminder and its one blank line, every other byte
/// kept; `None` when it carries none there. Only the whole reminder `role_cue` writes counts: the marker anywhere else
/// (quoted in Toby's words, a notice, a result) or at the head of any other paragraph is not the reminder.
pub(crate) fn without_role_cue(text: &str) -> Option<String> {
    let mut head = 0;
    if text.starts_with(RULES_NOTE) { head = text.find(RULES_END)? + RULES_END.len(); }
    let skip = |at: usize| at + text[at..].len() - text[at..].trim_start_matches('\n').len();
    head = skip(head);
    if text[head..].starts_with(TOOLS_NOTE) { head = skip(text[head..].find("\n\n").map_or(text.len(), |n| head + n)); }
    let cue = agent::relay_envelope::role_cue(&agent::identity::user());
    let rest = text[head..].strip_prefix(cue.as_str())?;
    let rest = if rest.is_empty() { rest } else { rest.strip_prefix("\n\n")? };
    Some(format!("{}{rest}", &text[..head]))
}
/// What one thread item becomes in Pi's session, `None` when it is already there or no message or action.
fn mirror_text(item: &Item, cli: &str) -> Option<String> {
    // Relay role: the reminder is Heimdall's envelope; the rest of its message is mirrored as it would be without it.
    if item.kind == "user_message" {
        if let Some(rest) = without_role_cue(item.text.trim()) {
            return if rest.trim().is_empty() { None } else { mirror_text(&Item { text: rest, ..item.clone() }, cli) };
        }
    }
    let text = item.text.trim();
    let bin = if cli.contains("heimdall-emergency") { "heimdall-emergency" } else { cli.split_whitespace().next()?.rsplit('/').next()? };
    let line = |s: &str| { let first = s.lines().next().unwrap_or("").trim_start_matches("$ "); bounded(first, 160) };
    match item.kind.as_str() {
        "user_message" if text.starts_with("[For Heimdall,") || agent::relay_envelope::voice_turn(text) || text.starts_with(TOOLS_NOTE) || text.starts_with(em::PROMPT_START) || text.starts_with(em::OPENING) || text.starts_with(em::OPENING_RELAY) => None,
        "user_message" => Some(format!("[Heimdall to the relay agent] {text}")),
        // A silent reply (NO_REPLY) said nothing: it never enters the record as words (bug note 2026-11-21T20-24-03).
        "assistant_message" if text.is_empty() || agent::reply::is_silent(text) => None,
        "assistant_message" => Some(format!("[Relay agent] {}", agent::reply::answer(text))),
        // T3's own bookkeeping, not the agent's actions (live smoke 27 Oct: "Preparing workspace", "checkpoint []").
        "reasoning" | "checkpoint" => None,
        "command_execution" if text.starts_with("$ Preparing workspace") => None,
        // A tool of its harness's own (ToolSearch, an MCP tool): its name, never its JSON.
        "dynamic_tool" => {
            let v: Value = serde_json::from_str(text).unwrap_or(Value::Null);
            let name = v["toolName"].as_str().unwrap_or("a tool");
            // Heimdall's own tools, through his MCP server or the CLI: recorded live as they ran.
            if name.contains(bin) || heimdall_emergency::mcp::strip_prefix(name).is_some() { return None; }
            Some(format!("[Relay agent used {name}] → {}", item.status))
        }
        "command_execution" if text.contains(bin) => None,
        "command_execution" => Some(format!("[Relay agent ran] {} → {}", line(text), item.status)),
        kind if text.is_empty() => Some(format!("[Relay agent: {}] → {}", kind.replace('_', " "), item.status)),
        kind => Some(format!("[Relay agent: {}] {} → {}", kind.replace('_', " "), line(text), item.status)),
    }
}
/// `text` in parts of at most `max` bytes, on character boundaries, nothing left out.
fn split_whole(text: &str, max: usize) -> Vec<String> {
    let mut parts = Vec::new();
    let mut rest = text;
    while rest.len() > max {
        let mut cut = max;
        while !rest.is_char_boundary(cut) { cut -= 1; }
        parts.push(rest[..cut].to_owned());
        rest = &rest[cut..];
    }
    parts.push(rest.to_owned());
    parts
}
/// One line for a cover agent's call: the tool and its words.
fn describe(name: &str, a: &Value) -> String {
    let s = |k: &str| a[k].as_str().map(|v| bounded(v, 300)).unwrap_or_default();
    match name {
        "speak" => format!("said to {}: \"{}\"", agent::identity::user(), s("text")),
        "island_notice" => format!("showed '{}': {}", s("text"), a["detail"]["text"].as_str().map(|t| bounded(t, 300)).unwrap_or_default()),
        "bug_note" => format!("filed a bug note: {}", s("text")),
        "plan_edit" => format!("plan {} '{}'", s("action"), s("item")),
        "delegate_task" => format!("started task '{}' on {}", s("title"), a["target"]["model"].as_str().unwrap_or("?")),
        "t3_thread_send" => format!("sent to thread {}: {}", s("threadId"), s("message")),
        _ => format!("{name} {}", bounded(&a.to_string(), 300)),
    }
}
/// ---- fix1203 ux ---- (bug note 2026-12-03T18-42-24-2) The kind of one message that carries several held inputs
/// (the same as the network's, `network::HELD_KIND`: Toby's own input, which wakes even while quiet).
const HELD: &str = "held";
/// Held inputs as one message, oldest first, each with its time and whether it came while the relay was down: a
/// "Heimdall restarted" notice only when it is the newest of them (a later one says all an earlier one did), a Stop
/// on its own after it. One input stays as it is. Its id is the newest input's, so a phone turn's answer is found.
pub(crate) fn fold_held(items: Vec<Relayed>, arrived: &std::collections::HashMap<String, u64>, down: &HashSet<String>) -> Vec<Relayed> {
    const RESTARTED: &str = "[Heimdall notice: t3-restarted:";
    let newest_restart = items.iter().rposition(|r| r.text.starts_with(RESTARTED));
    let items = items.into_iter().enumerate().filter(|(i, r)| !r.text.starts_with(RESTARTED) || Some(*i) == newest_restart).map(|(_, r)| r);
    let (stops, rest): (Vec<Relayed>, Vec<Relayed>) = items.partition(|r| r.kind == "stop");
    if rest.len() < 2 { return rest.into_iter().chain(stops).collect(); }
    let at = |t: u64| agent::limits::when(t, t);
    let mut text = format!("[Heimdall] {} inputs were kept for you while you could not take them, oldest first. Answer them together, once:", rest.len());
    for r in &rest {
        let when = arrived.get(&r.id).map(|t| format!(" at {}", at(*t))).unwrap_or_default();
        let mark = if down.contains(&r.id) { ", while you were down; nobody has answered it yet" } else { "" };
        let mut line = agent::relay_envelope::text(&format!("[{}{when}{mark}]", label(&r.kind)), &r.kind, &r.text);
        // A voice turn is its transcript lines alone (`relay_envelope::text`): the mark goes in front of them.
        if !mark.is_empty() && !line.contains(&mark[2..]) { line = format!("[{}] {line}", &mark[2..]); }
        text.push_str(&format!("\n\n{line}"));
    }
    let kind = if rest.iter().any(|r| from_user(&r.kind)) { HELD } else { "event" };
    let folded = Relayed { id: rest.last().map(|r| r.id.clone()).unwrap_or_default(), kind: kind.into(), text, images: rest.iter().flat_map(|r| r.images.iter().cloned()).collect() };
    std::iter::once(folded).chain(stops).collect()
}
/// ---- fix1203 review (opus #4, neon #5) ---- The parked lines (`Running::force_steer`), until each leaves T3's queue
/// or its `FORCE_MS` ends. A line is promoted only while its target runs; T3 may still park the promotion (no provider
/// turn yet) and deliver it itself once the turn runs (`deliverDeferredSteers`), so a promotion counts only once the
/// line is no longer listed. ---- fix1203 review 2 (#3) ---- Promoted once per line: T3 0.1.13's
/// `dispatchQueuedMessagePromoteToSteer` cancels the queued run and steers it in one command, and nothing shows that
/// two such commands for one line cannot both pass while it is still queued; a parked promotion is T3's to deliver,
/// and the queue list does not show whether one is pending. A failed read is tried again.
async fn force_lines(port: Arc<dyn CoverT3>, mut rx: mpsc::UnboundedReceiver<Force>) {
    let mut lines: Vec<Force> = vec![];
    loop {
        if lines.is_empty() {
            match rx.recv().await { Some(f) => lines.push(f), None => return }
        }
        while let Ok(f) = rx.try_recv() { lines.push(f); }
        // Threads with an earlier line still waiting: their later lines wait too.
        let mut waiting: HashSet<String> = HashSet::new();
        let mut kept = vec![];
        for mut f in std::mem::take(&mut lines) {
            let now = agent::now_ms();
            if now >= f.until_ms {
                eprintln!("emergency: a message T3 queued ({}) could not be steered in within {} s; it stays the next turn ({})", f.run, FORCE_MS / 1000, bounded(&f.last, 200));
                continue;
            }
            if waiting.contains(&f.thread) { kept.push(f); continue; }
            match port.parked(&f.thread, &f.run).await {
                Ok(Parked::No) => {
                    if f.promoted_ms.is_some() { eprintln!("emergency: a message T3 queued went into the running turn as a steer ({})", f.run); }
                    continue;
                }
                Ok(Parked::Behind { target, running: true }) => {
                    if f.promoted_ms.is_none() {
                        match port.promote(&f.thread, &f.run, &target).await {
                            Ok(()) => { f.promoted_ms = Some(now); f.last = format!("promoted into {target}, still listed (T3 delivers it when the turn runs)"); }
                            Err(e) => f.last = format!("{e:#}"),
                        }
                    }
                }
                Ok(Parked::Behind { target, running: false }) => f.last = format!("{target} is not running yet"),
                Ok(Parked::Idle) => f.last = "no run is active".into(),
                Err(e) => f.last = format!("{e:#}"),
            }
            waiting.insert(f.thread.clone());
            kept.push(f);
        }
        lines = kept;
        if !lines.is_empty() { tokio::time::sleep(Duration::from_millis(FORCE_POLL_MS)).await; }
    }
}
fn label(kind: &str) -> String {
    let user = agent::identity::user();
    match kind { "stop" => format!("{user} pressed Stop"), "wake" => format!("{user} said"), "typed" => format!("{user} typed"), "answer" => format!("{user} clicked"),
        "question" => "a T3 thread asks".into(), "result" => "a task finished".into(), "scheduled" => "a scheduled wake".into(),
        // ---- night1201 network ---- everything kept while the internet was down, in one message.
        // ---- fix1203 ux ---- the network's held message and `fold_held`'s alike.
        "held" => "what was kept for you".into(),
        _ => "a notice".into() }
}
use em::bounded;
/// Whether held input that failed `failures` times goes behind the `waiting` others: once, after `SEND_ROTATE_AFTER`.
pub(crate) fn goes_behind(failures: u32, waiting: usize, already: bool) -> bool {
    failures >= SEND_ROTATE_AFTER && waiting > 0 && !already
}
/// Toby's own input (his words, typing, a card answer, Stop), as against notices, results and wakes.
// night1201 network: "held" carries his words kept while the internet was down; never dropped to make room.
fn from_user(kind: &str) -> bool { matches!(kind, "stop" | "wake" | "typed" | "answer" | "held") }
/// T3 answered the call and turned it down (a JSON-RPC error, a failed or unknown tool). T3 unreachable, a transport
/// failure, a timeout or a missing pairing is an outage: never counted against the input, which waits in order however
/// long it lasts (review 24 Nov: a plain outage gave held input up after an hour and reordered it after five minutes).
pub(crate) fn t3_rejected(error: &str) -> bool {
    ["T3_RPC_ERROR", "T3_TOOL_FAILED", "T3_TOOL_UNKNOWN"].iter().any(|code| error.contains(code))
}
/// Each held input's failed sends that count (`t3_rejected`), and the inputs already moved behind the others once.
#[derive(Default)]
pub(crate) struct SendLedger {
    failures: std::collections::HashMap<String, u32>,
    rotated: HashSet<String>,
}
impl SendLedger {
    /// `id` went in or left the queue.
    pub(crate) fn forget(&mut self, id: &str) {
        self.failures.remove(id);
        self.rotated.remove(id);
    }
    pub(crate) fn failures(&self, id: &str) -> u32 { self.failures.get(id).copied().unwrap_or(0) }
    /// A send of `id` failed with `error`. `Some(why)`: it leaves the queue now, refused outright (`refused`) or turned
    /// down by T3 `SEND_GIVE_UP_AFTER` times. An outage is not counted and never gives anything up.
    pub(crate) fn failed(&mut self, id: &str, error: &str) -> Option<String> {
        if refused(error) { return Some(format!("T3 refused it: {error}")); }
        if !t3_rejected(error) { return None; }
        let n = self.failures.entry(id.to_owned()).or_insert(0);
        *n += 1;
        (*n >= SEND_GIVE_UP_AFTER).then(|| format!("T3 turned it down {n} times; last: {error}"))
    }
}
/// Held input that did not go in, back in `pending`: first, unless T3 turned it down `SEND_ROTATE_AFTER` times while
/// other input waits; then it goes behind that input, once, so one stuck item never holds the rest. Toby's own input
/// never goes behind his later input, so his words always arrive in the order he gave them. True when it went behind
/// other input, which is tried next without waiting. Each input goes behind at most once per pass unless it is a
/// notice held while Heimdall T3 stays quiet, and that only while input that wakes it waits: a pass always ends.
pub(crate) fn requeue_into(pending: &mut VecDeque<Relayed>, r: Relayed, sends: &mut SendLedger) -> bool {
    // ---- t3native ---- a notice waiting while Heimdall T3 stays quiet never holds Toby's own input behind it (F07).
    let quiet_wait = !crate::listener_guard::wakes_now(&r.kind) && pending.iter().any(|p| crate::listener_guard::wakes_now(&p.kind));
    let passable = if from_user(&r.kind) && pending.iter().any(|p| from_user(&p.kind)) { 0 } else { pending.len() };
    if quiet_wait {
        pending.push_back(r);
        true
    } else if goes_behind(sends.failures(&r.id), passable, sends.rotated.contains(&r.id)) {
        sends.rotated.insert(r.id.clone());
        eprintln!("emergency: held input {} keeps being turned down; the {} after it go first", r.id, pending.len());
        pending.push_back(r);
        true
    } else {
        pending.push_front(r);
        false
    }
}
/// The id suffix of the notice that tells the relay an input could not be delivered (`Running::give_up`).
const UNDELIVERED: &str = "-undelivered";
/// A message's length as T3 measures it (a JavaScript string: UTF-16 units).
pub(crate) fn units(s: &str) -> usize { s.encode_utf16().count() }
/// T3 refused the message itself (invalid parameters, such as a message over its length limit): sending the same
/// message again cannot work. Any other JSON-RPC error (`T3_RPC_ERROR` alone: a busy or restarting server, an internal
/// error) may pass and is retried like any failure; "T3 is not answering" and timeouts are not refusals either.
pub(crate) fn refused(error: &str) -> bool {
    error.contains("Invalid parameters") || error.contains("Invalid params") || error.contains("length of at most")
}
/// What an input was about, for the notice that it could not be delivered: its newest lines (Toby's request is last),
/// at most 300 characters, never a data URI.
pub(crate) fn about_of(text: &str) -> String {
    let text = without_data_uris(text);
    let mut picked: Vec<&str> = vec![];
    let mut len = 0;
    for line in text.lines().rev().map(str::trim).filter(|l| !l.is_empty() && *l != "]") {
        if len > 0 && len + line.chars().count() > 300 { break; }
        len += line.chars().count();
        picked.push(line);
    }
    picked.reverse();
    // Over the bound, the end is kept: that is where the request is.
    let joined = picked.join(" / ");
    let chars: Vec<char> = joined.chars().collect();
    if chars.len() <= 300 { joined } else { format!("…{}", chars[chars.len() - 300..].iter().collect::<String>()) }
}
/// Every inline `data:<type>;base64,<payload>` longer than a short token, replaced by a short stand-in (P0 23 Nov
/// 23:19: a 92 KB base64 image rode inside a relay message). The file it came from is named elsewhere in the message.
pub(crate) fn without_data_uris(text: &str) -> String {
    const KEEP: usize = 256;
    let mut out = String::with_capacity(text.len().min(1 << 20));
    let mut rest = text;
    while let Some(at) = rest.find("data:") {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let end = tail.find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ')' | '>' | ']')).unwrap_or(tail.len());
        let uri = &tail[..end];
        match uri.split_once(";base64,").filter(|_| uri.len() > KEEP) {
            Some((kind, _)) => out.push_str(&format!("[inline {} data, {} bytes, left out]", &kind[5..].chars().take(60).collect::<String>(), uri.len())),
            None => out.push_str(uri),
        }
        // `end` is at least 5: "data:" holds none of the characters that end a URI.
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}
/// The relay message: `prefix` (the rules and tools notes), `body` (the input) and `suffix` (image paths) within
/// `RELAY_MESSAGE_MAX`. The input keeps at least `RELAY_BODY_KEEP` (all of it when shorter); notes too long for what
/// is left are cut at their end, with a marker; then the input is fitted to the rest (`fit_message`).
pub(crate) fn fit_relay(prefix: &str, body: &str, suffix: &str) -> String {
    let max = RELAY_MESSAGE_MAX.saturating_sub(units(suffix));
    let keep = units(body).min(RELAY_BODY_KEEP).min(max);
    let prefix = if units(prefix) + keep <= max { prefix.to_owned() } else {
        let marker = "\n[… the rest of this note was cut so the message fits T3's limit …]\n\n";
        let room = (max - keep).saturating_sub(units(marker));
        let mut cut = String::new();
        let mut taken = 0;
        for c in prefix.chars() {
            if taken + c.len_utf16() > room { break; }
            taken += c.len_utf16();
            cut.push(c);
        }
        eprintln!("emergency: the notes before an input ({} characters) were cut to fit T3's limit", units(prefix));
        format!("{cut}{marker}")
    };
    let body = fit_message(body, max.saturating_sub(units(&prefix)));
    format!("{prefix}{body}{suffix}")
}
/// `text` within `max` UTF-16 units (T3's measure). Over it, the oldest part is cut: the first lines (headers, notes,
/// up to `RELAY_HEAD_KEEP`) stay, then a marker, then as many of the newest lines as fit, so Toby's latest words and
/// his request (always last) are kept whole. One line too long to fit keeps its end.
pub(crate) fn fit_message(text: &str, max: usize) -> String {
    let total = units(text);
    if total <= max { return text.to_owned(); }
    let marker = |n: usize| format!("[… {n} characters of older context cut here so the message fits T3's limit …]\n");
    let reserve = units(&marker(total)) + 2;
    let room = max.saturating_sub(reserve);
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    // The newest lines first, as many as fit in what the head leaves.
    let head_room = RELAY_HEAD_KEEP.min(room / 4);
    let mut head = String::new();
    let mut first = 0;
    for line in &lines {
        if units(&head) + units(line) > head_room { break; }
        head.push_str(line);
        first += 1;
    }
    let mut tail_units = 0;
    let mut start = lines.len();
    while start > first && tail_units + units(lines[start - 1]) <= room - units(&head) {
        start -= 1;
        tail_units += units(lines[start]);
    }
    let mut tail: String = lines[start..].concat();
    if start == lines.len() {
        // The newest line alone is too long: its end is kept (where an utterance's request is).
        let keep = room - units(&head);
        let chars: Vec<char> = lines[lines.len() - 1].chars().collect();
        let mut taken = 0;
        let mut from = chars.len();
        while from > 0 && taken + chars[from - 1].len_utf16() <= keep { from -= 1; taken += chars[from].len_utf16(); }
        tail = chars[from..].iter().collect();
    }
    let cut = total - units(&head) - units(&tail);
    let head = if head.is_empty() || head.ends_with('\n') { head } else { format!("{head}\n") };
    format!("{head}{}{tail}", marker(cut))
}
fn safe(id: &str) -> String { id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).take(80).collect() }
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(dir) = path.parent() { std::fs::create_dir_all(dir)?; }
    use std::io::Write;
    std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?.write_all(bytes)?;
    Ok(())
}

/// Whether Pi's provider problems reach the menu: not while the relay answers (relay or emergency mode), when Pi is
/// only the record and its own calls are not the agent's.
pub fn reports_provider_problems(emergency: &Emergency) -> bool { !emergency.holding() }

/// What one Pi event tells the detector; `Some` when the agent has failed. A successful turn also ends a trial.
pub fn signal(d: &mut em::Detector, event: &agent::protocol::Event, emergency: &Emergency) -> Option<Cause> {
    use agent::protocol::Event;
    let now = agent::now_ms();
    match event {
        Event::Other(v) => {
            d.event(v, now);
            if v["type"] == "heimdall_quota" { d.quota_frame(v, now); }
            None
        }
        // The hand-back turn failed: the cover goes back on duty at once, without counting (review 27 Oct).
        Event::Complete { query: true, error: true, text, .. } if emergency.phase() == Phase::Trial => em::cause_of(text),
        Event::Complete { query: true, error: true, text, .. } => d.failed(text, now),
        Event::Complete { query: true, error: false, .. } => { d.answered(); emergency.answered(); None }
        _ => { d.event(&Value::Null, now); None }
    }
}
/// How long a relay choice waits for a stale quota reading.
const QUOTA_WAIT: Duration = Duration::from_secs(20);
/// The oldest reading a relay choice takes (the relay's own reader reused a scan for a minute).
const QUOTA_AGE: Duration = Duration::from_secs(60);
/// What the relay thread is told when relay mode ends or moves (`{user}`: `relay_worded` names the user).
pub(crate) const SWITCHED_BACK: &str = "{user} switched Heimdall back to his built-in agent. Stop acting for him now; his tools stop working for you.";
/// ---- t3native ---- The note into a relay thread moved in place by Toby's pick: its next turns run on `name (model)`;
/// `bind` is the binding's words for a harness without thread ids (empty on Claude).
#[cfg(feature = "relay-only")]
pub(crate) fn moved_here(name: &str, model: &str, bind: &str) -> String {
    format!("[Heimdall] {{user}} moved this thread to {name} ({model}); it stays his agent and keeps its whole conversation.{bind} Then call Heimdall's islands_list tool once: a read-only check that Heimdall's tools answer you, and carry on.")
}
// ---- night1130 relay-switch (bug note 2026-11-30T07-36-39) ----
/// The handover a new relay thread gets after a move between apps: Toby, 30 Nov 07:33, "give them some information as
/// how it was and some old transcript and stuff like that — current state and previous harness and then current
/// state". `tasks`: the T3 work Heimdall follows, in lines.
#[cfg(feature = "relay-only")]
pub(crate) fn handover_note(from: Option<&Route>, old: Option<&str>, why: &str, tasks: &str) -> String {
    let user = agent::identity::user_start();
    let from = from.map_or_else(|| "another app".to_owned(), |r| r.label());
    let old = old.map_or_else(String::new, |t| format!(" in T3 thread {t}, which holds the earlier conversation (t3_thread_read; read it only when you need something older than your context)"));
    let tasks = if tasks.trim().is_empty() { "nothing Heimdall follows".to_owned() } else { bounded(tasks.trim(), 1_500) };
    format!("## Handover\n\nUntil now you ran on {from}{old}. Heimdall moved you to this new thread because {why}; a new thread, so this app starts a fresh session. Running now: {tasks}. Continue as relay. Workers verify their work. Return gaps to the owner. {user}'s recent words are in the conversation above; what he said while the agent was down follows as messages, each marked with its time.\n\nYour first step, before any other tool, command or diagnosis, is to check in. Bind first only if the binding tool is listed. Call Heimdall's islands_list once. Use the CLI only if no Heimdall MCP tools are listed. Stop on refusal.")
}
// ---- end night1130 relay-switch ----
pub(crate) const SWITCHED_MODEL: &str = "{user} switched the relay to another model. Stop acting for him now; his tools stop working for you.";
/// Bug note 2026-11-14T17-22-39: the old thread's last message when T3 ran it on another model than configured.
pub(crate) const DOWNGRADED: &str = "Your provider ran this thread on another model than the configured one, so Heimdall continues in a new thread. Stop acting for {user} now; his tools stop working for you.";
pub(crate) const WENT_BACK: &str = "{user} went back to his original account. Stop acting for him now; his tools stop working for you.";
pub(crate) const WRAP_UP: &str = "Heimdall's agent answers again. Wrap up: stop acting for him and don't speak to {user} again. His tools stop working for you now.";

/// A message for the relay thread in the edition's wording, as the built-in agent gets its own (`agent::identity::for_agent`):
/// Toby's words byte for byte; a renamed user, or the public edition, by their name or "the user".
pub(crate) fn relay_worded(message: &str, names: &agent::identity::Names) -> String { agent::identity::for_agent(message, names) }

/// A resume is a send to the existing selection, including its reasoning effort.
fn relay_send_args(thread: &str, message: &str, mode: &str, request: String) -> Value {
    json!({"threadId":thread,"message":message,"mode":mode,"clientRequestId":request})
}

/// Payload for `t3_thread_launch` on a Main Agent relay thread, carrying the selected effort option when set.
pub(crate) fn launch_args(project: &str, title: &str, message: &str, h: &Harness, mode: &str) -> Value {
    let selection = crate::relay_catalog::model_selection(&h.instance, &h.model);
    json!({"projectId":project,"title":title,"message":message,"modelSelection":selection,"runtimeMode":mode,"workspaceStrategy":{"type":"root"}})
}

/// Payload for `t3_thread_configure` on a Main Agent relay thread, carrying the selected effort option when set.
pub(crate) fn configure_args(thread: &str, h: &Harness) -> Value {
    let selection = crate::relay_catalog::model_selection(&h.instance, &h.model);
    json!({"threadId":thread,"modelSelection":selection})
}

/// T3 Code rejects `t3_thread_wait` with `timeoutMs` below 1 ms or above 45 s (`WAIT_MAX_MS`);
/// clamp zero-wait probes (such as `Running::check_in` and `follow_turn`) so active local prefills
/// report `Run::Working` up to `FIRST_TURN_CAP` instead of erroring out at `ANSWER_WAIT`.
pub(crate) fn wait_timeout_ms(wait: Duration) -> u64 {
    (wait.as_millis() as u64).clamp(1, 45_000)
}

/// The production T3: the app's own outside-client connection (crates/t3).
pub struct T3Cover(pub Arc<t3::Client>);
#[async_trait]
impl CoverT3 for T3Cover {
    async fn matches_route(&self, thread: &str, h: &Harness) -> Result<bool> {
        let read = self.0.call("t3_thread_read", json!({"threadId":thread,"limit":1,"runLimit":1,"maxCharsPerItem":1})).await?;
        let t = &read["thread"];
        Ok(t["providerInstanceId"] == h.instance && t["model"] == h.model
            && t["modelSelection"]["instanceId"].as_str().is_none_or(|id| id == h.instance)
            && t["modelSelection"]["model"].as_str().is_none_or(|id| id == h.model))
    }
    async fn catalog(&self) -> Result<Value> { crate::custom_opencode::capabilities(&self.0).await }
    async fn configure(&self, thread: &str, h: &Harness) -> Result<()> {
        self.0.call("t3_thread_configure", configure_args(thread, h)).await.map(|_| ())
    }
    /// The background jobs' reader (`agent::accounts`, `background_fallback::quota_board`): a reading at most a minute
    /// old, refreshed and waited for up to `QUOTA_WAIT`; none (a failed read, the public edition): unknown.
    async fn quotas(&self) -> Quotas {
        let Some(board) = crate::background_fallback::quota_board() else { return Quotas::new() };
        tokio::task::spawn_blocking(move || board.fresh(QUOTA_AGE, QUOTA_WAIT)).await.ok().flatten()
            .map(|a| routing::quotas_from(&a)).unwrap_or_default()
    }
    async fn launch(&self, title: &str, message: &str, h: &Harness) -> Result<(String, Option<String>)> { self.launch_in(title, message, h, "full-access").await }
    #[cfg(feature = "relay-only")]
    async fn launch_check(&self, title: &str, message: &str, h: &Harness, mode: &str) -> Result<(String, Option<String>)> { self.launch_in(title, message, h, mode).await }
    #[cfg(feature = "relay-only")]
    async fn check_threads(&self, title: &str) -> Result<Vec<(String, String)>> {
        let project = self.vault_project().await?;
        let page = self.0.call("t3_thread_list", json!({"projectId":project,"titleContains":title,"limit":50})).await?;
        Ok(page["threads"].as_array().into_iter().flatten()
            .filter(|t| t["archived"] != true && t["archivedAt"].as_str().is_none_or(str::is_empty))
            .filter_map(|t| Some((t["threadId"].as_str()?.to_owned(), t["title"].as_str().filter(|x| x.starts_with(title))?.to_owned()))).collect())
    }
    async fn send(&self, thread: &str, message: &str) -> Result<Option<String>> { Ok(self.send_tracked(thread, message, false).await?.run) }
    async fn outcome(&self, thread: &str, run: Option<&str>, wait: Duration) -> Result<Run> {
        let run = match run {
            Some(r) => r.to_owned(),
            None => self.0.call("t3_thread_read", json!({"threadId":thread,"limit":1})).await?["thread"]["latestRunId"].as_str().context("no run yet")?.to_owned(),
        };
        let timeout_ms = wait_timeout_ms(wait);
        let r = self.0.call_deadline("t3_thread_wait", json!({"threadId":thread,"runId":run,"timeoutMs":timeout_ms}), Duration::from_millis(timeout_ms) + Duration::from_secs(15)).await?;
        t3::journal_triggers::fire("t3_thread_wait", &json!({"threadId": thread}), &r); // t3native: a finished run
        if r["timedOut"] == true { return Ok(Run::Working); }
        let status = r["status"].as_str().unwrap_or("");
        // Only a completed run has a reply, and it is that run's own (merged review S1).
        let reply = if status == "completed" { self.reply_of(thread, &run).await.ok().flatten() } else { None };
        Ok(match status {
            "completed" => match &reply {
                // Claude Code ends a turn it could not run with the provider's error as its reply.
                Some(text) if em::harness_error_reply(text) => Run::Failed(self.failure(thread, &run).await.unwrap_or_else(|| text.clone())),
                _ => Run::Completed(reply),
            },
            "running" | "preparing" | "queued" => Run::Working,
            "failed" => ended("failed", self.failure(thread, &run).await),
            other => ended(other, None),
        })
    }
    // ---- relay turns (bug notes 2026-11-21T19-15-58, 2026-11-21T20-24-03) ----
    async fn send_tracked(&self, thread: &str, message: &str, queued: bool) -> Result<Sent> {
        let message = &relay_worded(message, &agent::identity::current());
        let send = |mode: &str| self.0.call("t3_thread_send", relay_send_args(thread, message, mode, uuid::Uuid::new_v4().to_string()));
        let mut fell_back = queued;
        let r = if queued { send("queue").await } else {
            match send("auto").await {
                // Live smoke 27 Oct: right after Toby's Stop interrupted it, a run "is stopping and cannot be steered";
                // the message goes in as the next turn instead of waiting 30 s for a retry.
                Err(e) if format!("{e:#}").contains("cannot be steered") => { fell_back = true; send("queue").await }
                r => r,
            }
        }.inspect_err(|e| t3::journal_triggers::refused("t3_thread_send", &format!("{e:#}")))?;
        t3::journal_triggers::fire("t3_thread_send", &json!({"threadId": thread}), &r); // t3native: capture reads it
        Ok(Sent { run: r["runId"].as_str().map(str::to_owned), message: r["messageId"].as_str().map(str::to_owned), queued: fell_back })
    }
    async fn turn(&self, thread: &str, message: &str) -> Result<Option<Turn>> { self.turn_at(thread, At::Message(message)).await }
    async fn run_turn(&self, thread: &str, run: Option<&str>) -> Result<Option<Turn>> {
        let run = match run {
            Some(r) => r.to_owned(),
            None => self.0.call("t3_thread_read", json!({"threadId":thread,"limit":1})).await?["thread"]["latestRunId"].as_str().context("no run yet")?.to_owned(),
        };
        self.turn_at(thread, At::Run(&run)).await
    }
    async fn running_status(&self, thread: &str, run: &str) -> (bool, Option<String>) {
        // Unreadable is "not running": the timeline is read then, which retries.
        let Ok(head) = self.0.call("t3_thread_read", json!({"threadId":thread,"limit":1,"maxCharsPerItem":1,"runLimit":TURN_RUNS})).await else { return (false, None) };
        running_row(head["recentRuns"].as_array().map(Vec::as_slice).unwrap_or_default(), run)
    }
    // ---- end relay turns ----
    async fn served(&self, thread: &str, run: &str) -> Option<(String, String)> {
        let r = self.0.call("t3_thread_read", json!({"threadId":thread,"limit":1,"maxCharsPerItem":1,"runLimit":5})).await.ok()?;
        agent::downgrade::served_of(&r, run)
    }
    async fn reply_at(&self, thread: &str, run: &str) -> Result<Option<(Option<u64>, String)>> {
        let head = self.0.call("t3_thread_read", json!({"threadId":thread,"limit":1})).await?;
        let count = head["thread"]["itemCount"].as_u64().unwrap_or(0);
        let items = items_from(count.saturating_sub(REPLY_ITEMS), u64::MAX, &|after, limit| self.turn_page(thread, after, limit)).await?;
        Ok(last_reply_at(&items, run))
    }
    async fn latest_reply(&self, thread: &str) -> Result<Option<String>> {
        let head = self.0.call("t3_thread_read", json!({"threadId":thread,"limit":1})).await?;
        let count = head["thread"]["itemCount"].as_u64().unwrap_or(0);
        let page = self.0.call("t3_thread_read", json!({"threadId":thread,"view":"messages","afterPosition":count.saturating_sub(8),"limit":20,"maxCharsPerItem":4000})).await?;
        Ok(page["items"].as_array().into_iter().flatten().rev().find(|i| i["type"] == "assistant_message").and_then(|i| i["text"].as_str()).map(agent::reply::visible_text).filter(|s| !s.trim().is_empty()).map(str::to_owned))
    }
    async fn archive(&self, thread: &str) -> Result<()> { self.0.call("t3_thread_organize", json!({"threadId":thread,"action":"archive"})).await.map(|_| ()) }
    async fn interrupt(&self, thread: &str) -> Result<()> { self.0.call("t3_thread_interrupt", json!({"threadId":thread})).await.map(|_| ()) }
    async fn queue(&self, thread: &str, message: &str) -> Result<Option<String>> { Ok(self.send_tracked(thread, message, true).await?.run) }
    // ---- fix1203 ux ---- (bug notes 2026-12-03T13-41-05, 2026-12-03T18-53-24)
    async fn parked(&self, thread: &str, run: &str) -> Result<Parked> {
        // A T3 without the queue tools: nothing to promote. ---- fix1203 review (neon #5) ---- any other failed read is
        // an error, read again (it was taken for "not queued", and the line ran as a turn of its own).
        let list = match self.0.call("t3_queue", json!({"action":"list","threadId":thread,"limit":100})).await {
            Ok(list) => list,
            Err(e) if no_queue_tools(&format!("{e:#}")) => return Ok(Parked::No),
            Err(e) => return Err(e),
        };
        let head = self.0.call("t3_thread_read", json!({"threadId":thread,"limit":1,"maxCharsPerItem":1,"runLimit":1})).await?;
        Ok(parked_of(&list, head["thread"]["activeRunId"].as_str(), head["thread"]["status"] == "running", run))
    }
    async fn promote(&self, thread: &str, queued: &str, target: &str) -> Result<()> {
        self.0.call("t3_queue", json!({"action":"promote_to_steer","threadId":thread,"queuedRunId":queued,"targetRunId":target})).await.map(|_| ())
    }
    async fn compacting(&self, thread: &str) -> bool {
        let read = async {
            let head = self.0.call("t3_thread_read", json!({"threadId":thread,"limit":1})).await?;
            let Some(active) = head["thread"]["activeRunId"].as_str() else { return Ok(false) };
            let count = head["thread"]["itemCount"].as_u64().unwrap_or(0);
            compacting_paged(count, active, |after, limit| async move {
                let page = self.0.call("t3_thread_read", json!({"threadId":thread,"view":"activity","afterPosition":after,"limit":limit,"maxCharsPerItem":1,"runLimit":1})).await?;
                anyhow::Ok(page["items"].as_array().cloned().unwrap_or_default())
            }).await
        };
        read.await.unwrap_or_else(|e| { eprintln!("emergency: the relay thread's compaction state is unreadable; sending as usual: {e:#}"); false })
    }
    async fn activity(&self, thread: &str, after: u64) -> Result<Vec<Item>> {
        let mut out = Vec::new();
        let mut position = after;
        for _ in 0..MIRROR_PAGES {
            let page = self.0.call("t3_thread_read", json!({"threadId":thread,"view":"activity","afterPosition":position,"limit":100,"maxCharsPerItem":50_000,"runLimit":1})).await?;
            for raw in page["items"].as_array().into_iter().flatten() {
                let Some(at) = raw["position"].as_u64() else { continue };
                // A running item is read again once it ends (its text is not whole yet).
                if raw["status"] == "running" || raw["status"] == "in_progress" { return Ok(out); }
                let mut text = raw["text"].as_str().unwrap_or("").to_owned();
                let mut item = raw.clone();
                while item["textTruncated"] == true {
                    let Some(offset) = item["nextTextOffset"].as_u64() else { break };
                    let r = self.0.call("t3_thread_read", json!({"threadId":thread,"view":"activity","itemId":item["itemId"],"textOffset":offset,"limit":1,"maxCharsPerItem":50_000,"runLimit":1})).await?;
                    let Some(next) = r["items"].as_array().and_then(|a| a.first()).cloned() else { break };
                    if next["nextTextOffset"].as_u64().is_some_and(|n| n <= offset) { break; }
                    text.push_str(next["text"].as_str().unwrap_or(""));
                    item = next;
                }
                out.push(Item { position: at, kind: raw["type"].as_str().unwrap_or("").into(), text, status: raw["status"].as_str().unwrap_or("").into() });
                position = at;
            }
            if page["hasMore"] != true { break; }
            if let Some(next) = page["nextPosition"].as_u64() { position = position.max(next); }
        }
        Ok(out)
    }
}
/// Toby's Stop, while it is fresh (an old one replayed after a restart only goes in as words).
fn is_fresh_stop(r: &Relayed) -> bool {
    r.kind == "stop" && r.id.strip_prefix("stop-").and_then(|t| t.parse::<u64>().ok()).is_none_or(|at| agent::now_ms().saturating_sub(at) < 30_000)
}
/// One page of the timeline read backwards while a running compaction is looked for.
const COMPACTION_ITEMS: u64 = 64;
/// The most timeline items a compaction is looked for in, newest first: during one, only the input held or queued
/// behind it follows it, and that can be many items (review n16: 17 were read, so 17 queued items hid it).
const COMPACTION_WINDOW: u64 = 256;
/// Whether `items` (`t3_thread_read`'s activity view) hold a compaction of `active_run` that has not ended: T3 adds the
/// `compaction` item as `running` when Claude Code reports `status: compacting` and ends it `completed`, `failed` or
/// `interrupted` with the result (lab/compaction-hold/FINDING.md). Another run's running item is stale, never a hold.
pub(crate) fn compacting_in(items: &[Value], active_run: &str) -> bool {
    compaction_in(items, active_run) == Some(true)
}
/// The latest compaction item of `active_run` in `items`: whether it still runs, or None when there is none.
fn compaction_in(items: &[Value], active_run: &str) -> Option<bool> {
    items.iter().rev().find(|i| i["type"] == "compaction" && i["runId"] == active_run).map(|i| i["status"] == "running")
}
/// Whether the latest compaction of `active_run` still runs, reading a timeline of `count` items backwards a page at a
/// time (`read(after_position, limit)`) until a compaction item of that run is found, the run's start is passed (an item
/// of an older run before the run's first item, or nothing), or `COMPACTION_WINDOW` items were read.
pub(crate) async fn compacting_paged<F, Fut>(count: u64, active_run: &str, read: F) -> Result<bool>
where F: Fn(u64, u64) -> Fut, Fut: std::future::Future<Output = Result<Vec<Value>>> {
    let floor = count.saturating_sub(COMPACTION_WINDOW);
    let mut end = count;
    while end > floor {
        let after = end.saturating_sub(COMPACTION_ITEMS).max(floor);
        let items = read(after, end - after + 1).await?;
        if let Some(running) = compaction_in(&items, active_run) { return Ok(running); }
        // The run began in this page (an item of another run before its first item): nothing older is its own. Items of
        // another run after it (input queued as the next turn) do not end the search.
        let first = items.iter().position(|i| i["runId"] == active_run);
        let started = first.is_some_and(|f| items[..f].iter().any(|i| i["runId"].as_str().is_some_and(|run| run != active_run)));
        if items.is_empty() || started { break; }
        end = after;
    }
    Ok(false)
}
/// The last timeline items a failure is looked for in.
const FAILURE_ITEMS: u64 = 16;
impl T3Cover {
    /// The timeline's reader for a turn: whole texts, from `after` on.
    async fn turn_page(&self, thread: &str, after: u64, limit: u64) -> Result<Value> {
        self.0.call("t3_thread_read", json!({"threadId":thread,"view":"activity","afterPosition":after_position(after),"limit":limit,"maxCharsPerItem":20_000,"runLimit":1})).await
    }
    /// The turn looked for by `at`. The statuses are read before the items: a run seen ended has written all it will.
    async fn turn_at(&self, thread: &str, at: At<'_>) -> Result<Option<Turn>> {
        let head = self.0.call("t3_thread_read", json!({"threadId":thread,"limit":1,"maxCharsPerItem":1,"runLimit":TURN_RUNS})).await?;
        let count = head["thread"]["itemCount"].as_u64().unwrap_or(0);
        let items = turn_items(count, at, |after, limit| self.turn_page(thread, after, limit)).await?;
        let runs = head["recentRuns"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        Ok(match at {
            At::Message(m) => turn_of(&items, runs, m).map(|mut turn| {
                // A window cut through an older turn can hide its first input. Preserve
                // normal speech, but never certify a lone visible steer as the only input.
                if turn.inputs == 1 && count > TURN_WINDOW && !reaches_start(&items, at) {
                    turn.inputs = 0;
                }
                turn
            }),
            At::Run(r) => turn_in(&items, runs, r),
        })
    }
    /// `run`'s own last reply, among the timeline's last `REPLY_ITEMS`.
    async fn reply_of(&self, thread: &str, run: &str) -> Result<Option<String>> { Ok(self.reply_at(thread, run).await?.map(|(_, text)| text)) }
    /// Why `run` failed, as T3 0.1.6 keeps it in the thread's activity (read live, 2 Nov): its `system_notice` (a
    /// usage limit, its id ending `usage-limit:…:<window>:<reset seconds>`), its `error` items ("Usage limit
    /// reached: …", "Provider error: API error (status 402 Payment Required): …") and Claude Code's reply ("You've
    /// hit your weekly limit · resets 1pm"), one per line for `agent::limits::parse`. `None`: nothing there.
    async fn failure(&self, thread: &str, run: &str) -> Option<String> {
        let head = self.0.call("t3_thread_read", json!({"threadId":thread,"limit":1})).await.ok()?;
        let count = head["thread"]["itemCount"].as_u64().unwrap_or(0);
        let page = self.0.call("t3_thread_read", json!({"threadId":thread,"view":"activity","afterPosition":count.saturating_sub(FAILURE_ITEMS + 1),"limit":FAILURE_ITEMS,"maxCharsPerItem":2000,"runLimit":1})).await.ok()?;
        failure_text(page["items"].as_array()?, run)
    }
    /// The home folder's registered project (the deepest one containing Heimdall's home, docs/home.md).
    async fn launch_in(&self, title: &str, message: &str, h: &Harness, mode: &str) -> Result<(String, Option<String>)> {
        let message = &relay_worded(message, &agent::identity::current());
        let project = self.vault_project().await?;
        let args = launch_args(&project, title, message, h, mode);
        let r = self.0.call_deadline("t3_thread_launch", args, Duration::from_secs(60)).await
            .inspect_err(|e| t3::journal_triggers::refused("t3_thread_launch", &format!("{e:#}")))?;
        t3::journal_triggers::fire("t3_thread_launch", &Value::Null, &r); // t3native: capture reads the new relay
        Ok((r["threadId"].as_str().context("T3 launch lacks a thread id")?.into(), r["runId"].as_str().map(str::to_owned)))
    }
    async fn vault_project(&self) -> Result<String> {
        let vault = std::fs::canonicalize(heimdall_home::home_dir())?;
        let mut page = self.0.call("t3_project_list", json!({"limit":100})).await?;
        let found = containing_project(&page, &vault);
        // ---- public-t3 (t3pub/edition, 28 Nov) ---- A new user's T3 Code has no project at all (VM: PROJECT_NOT_FOUND, so
        // the agent could never start, account or not). The relay-only public edition makes one, after the user's
        // Connect (this client's consent gate), at `relay_root`, and only once every page of the list was read.
        if found.is_none() && crate::edition::PUBLIC && crate::edition::RELAY_ONLY {
            let user = std::fs::canonicalize(heimdall_home::Env::current().user_home)?;
            let root = relay_root(&vault, &user, &heimdall_home::data_dir());
            crate::settings::private_dir(&root)?;
            let root = std::fs::canonicalize(&root)?;
            for _ in 0..20 {
                if let Some(id) = containing_project(&page, &vault).or_else(|| project_at(&page, &root)) { return Ok(id); }
                if page["nextCursor"].is_null() { return self.make_project(&root).await; }
                page = self.0.call("t3_project_list", json!({"limit":100,"cursor":page["nextCursor"]})).await?;
            }
        }
        found.context("PROJECT_NOT_FOUND: no T3 project contains Heimdall's home folder")
    }
}

impl T3Cover {
    /// ---- public-t3 ---- The relay's own T3 project at `root`. T3 may have made it although its answer did not come
    /// (`T3_TIMEOUT`: "a mutation may have been accepted"), so the list is read again before this fails.
    async fn make_project(&self, root: &std::path::Path) -> Result<String> {
        let made = self.0.call_deadline("t3_project_create", json!({"title":"Heimdall","workspaceRoot":root.display().to_string()}), std::time::Duration::from_secs(30)).await;
        let mut id = made.as_ref().ok().and_then(crate::background_call::t3::created_id);
        for _ in 0..3 {
            if id.is_some() { break; }
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            let Ok(page) = self.0.call("t3_project_list", json!({"limit":100})).await else { continue };
            id = project_at(&page, root);
        }
        if let Some(id) = id {
            eprintln!("relay: T3 project ready at {}", root.display());
            return Ok(id);
        }
        made.context("T3 Code did not make a project for Heimdall")?;
        anyhow::bail!("T3 Code made a project for Heimdall but does not list it")
    }
}

/// ---- public-t3 ---- Where the relay's own T3 project goes: Heimdall's home folder, unless that is the user's whole
/// home (or above it). T3 Code reads a project's folders, so there macOS asked to let T3 Code into Documents (VM,
/// 28 Nov); a private folder of Heimdall's own asks for nothing.
fn relay_root(home: &std::path::Path, user_home: &std::path::Path, data: &std::path::Path) -> std::path::PathBuf {
    if user_home.starts_with(home) { data.join("agent").join("t3-workspace") } else { home.to_path_buf() }
}

/// The project of a `t3_project_list` page whose folder is exactly `root`.
fn project_at(page: &Value, root: &std::path::Path) -> Option<String> {
    page["projects"].as_array().into_iter().flatten()
        .find(|p| p["workspaceRoot"].as_str().and_then(|r| std::fs::canonicalize(r).ok()).as_deref() == Some(root))
        .and_then(|p| p["id"].as_str()).map(str::to_owned)
}

/// The deepest project of a `t3_project_list` page that contains `home`.
fn containing_project(page: &Value, home: &std::path::Path) -> Option<String> {
    page["projects"].as_array().into_iter().flatten()
        .filter_map(|p| Some((p["id"].as_str()?, std::fs::canonicalize(p["workspaceRoot"].as_str()?).ok()?)))
        .filter(|(_, root)| home.starts_with(root))
        .max_by_key(|(_, root)| root.as_os_str().len())
        .map(|(id, _)| id.to_owned())
}

/// A run that ended without completing, with what T3 kept about why (bug note 2026-11-02T14-47-37: "run failed" was
/// all Heimdall read). Only a failed run carries it: an interrupted one (Toby's Stop) stays "run interrupted", which is
/// no failure (review 2 Nov: the run's prose in its place read as the account failing).
fn ended(status: &str, why: Option<String>) -> Run {
    match why.filter(|_| status == "failed") {
        Some(why) => Run::Failed(format!("run failed: {why}")),
        None => Run::Failed(format!("run {status}")),
    }
}
/// A failed run's own items as one text, oldest first: notices and errors with their title and id, and its replies.
fn failure_text(items: &[Value], run: &str) -> Option<String> {
    let lines: Vec<String> = items.iter().filter(|i| i["runId"].as_str().is_none_or(|r| r == run)).filter_map(|i| {
        let text = i["text"].as_str().unwrap_or("").trim();
        let title = i["title"].as_str().unwrap_or("").trim();
        match i["type"].as_str()? {
            "system_notice" | "error" | "notice" => Some(format!("{}{text} [{}]", if title.is_empty() || title == text { String::new() } else { format!("{title}: ") }, i["itemId"].as_str().unwrap_or(""))),
            // Only a reply that is the provider's error: a working run's prose is no failure (review 2 Nov).
            "assistant_message" if em::harness_error_reply(text) => Some(text.to_owned()),
            _ => None,
        }
    }).collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// The production probe: ChatGPT gets one tiny request on the agent's own model (the only check that sees the plan's
/// limit); other API providers a sign-in check; the local engine nothing (the hand-back turn is the check).
pub struct ProviderProbe { pub data: PathBuf }
#[async_trait]
impl MainProbe for ProviderProbe {
    async fn probe(&self, model: Option<&agent::provider::ApiModel>) -> std::result::Result<(), String> {
        let Some(model) = model else { return Ok(()) };
        let p = agent::provider::provider(&model.provider).ok_or("unknown provider")?;
        if p.id == agent::provider::CHATGPT {
            let session = agent::console::access_token(p, &self.data.join("agent"), agent::console::Budget::APP).await.map_err(|e| format!("{e:#}"))?;
            return agent::chatgpt::probe(agent::chatgpt::API_BASE, &session.access, &model.id).await.map_err(|e| format!("{e:#}"));
        }
        let credential = agent::provider::credential(p).map_err(|e| format!("{e:#}"))?;
        crate::api_providers::check_credential(p, &credential, &self.data, None).await.map(|_| ())
    }
}

/// The app side: the island, speech through `speak`, context through the outbox, the supervisor's command channel.
pub struct AppSide { pub tools: std::sync::Weak<crate::bridge::Tools>, pub data: PathBuf, pub session: Mutex<Option<PathBuf>> }
impl Side for AppSide {
    fn cue(&self, cue: ui::HealthCue) {
        if let Some(t) = self.tools.upgrade() { t.emergency_cue(cue); }
    }
    fn indicator(&self, state: ui::RelayIndicator) {
        if let Some(t) = self.tools.upgrade() {
            t.emergency_ui(ui::UiUpdate::LiveRelay(t.emergency.live_relay()));
            t.emergency_ui(ui::UiUpdate::AgentRelay(state));
        }
    }
    fn relay_models(&self, models: Vec<ui::RelayModel>) {
        if let Some(t) = self.tools.upgrade() { t.emergency_ui(ui::UiUpdate::RelayModels(models)); }
    }
    fn t3_instances(&self, instances: Vec<ui::T3Instance>) {
        if let Some(t) = self.tools.upgrade() { t.emergency_ui(ui::UiUpdate::T3Instances(instances)); }
    }
    fn say(&self, text: &str) {
        if let Some(t) = self.tools.upgrade() { if let Err(e) = t.emergency_say(text) { eprintln!("emergency: '{text}' not said: {e:#}"); } }
    }
    fn record(&self, id: &str, text: &str) {
        if let Some(t) = self.tools.upgrade() { if let Err(e) = t.emergency_record(id, text) { eprintln!("emergency: record not kept: {e:#}"); } }
    }
    /// 40% of the built-in agent's budget, at four bytes a token: a batch delivered after the handover cut (which keeps
    /// half) still fits beside it (review, 8 Nov).
    fn mirror_budget(&self) -> usize {
        let settings = crate::settings::Settings::load(&self.data.join("settings.json")).ok();
        settings.as_ref().and_then(|s| s.selected_api_model()).map_or(MIRROR_BUDGET, |m| m.limits().context as usize * 4 * 2 / 5)
    }
    fn release(&self, back: Option<String>) {
        if let Some(t) = self.tools.upgrade() { t.emergency_release(back); }
    }
    fn late(&self, r: &Relayed) {
        let text = agent::identity::names_only(&format!("[Arrived while the relay was ending; nobody answered it] {}: {}", label(&r.kind), r.text), &agent::identity::current());
        if let Some(t) = self.tools.upgrade() { if let Err(e) = t.emergency_record(&format!("{}{}", agent::notice::EMERGENCY_LATE, r.id), &text) { eprintln!("emergency: late input not passed on: {e:#}"); } }
    }
    fn unfinished(&self, r: &Relayed) {
        let images = if r.images.is_empty() { String::new() } else { format!(" ({} image(s) came with it; ask {} to send them again if you need them)", r.images.len(), agent::identity::user()) };
        let text = agent::identity::names_only(&format!("[The relay had not finished this when {} switched back to you; what it did is in your conversation above, and its reply was not given. Finish what is left] {}: {}{images}", agent::identity::user(), label(&r.kind), r.text), &agent::identity::current());
        if let Some(t) = self.tools.upgrade() { if let Err(e) = t.emergency_record(&format!("{}{}", agent::notice::EMERGENCY_LATE, r.id), &text) { eprintln!("emergency: unfinished input not passed on: {e:#}"); } }
    }
    fn context(&self, bytes: usize) -> (String, String, String) {
        // ---- t3native ---- Heimdall T3 has no Pi session: its own record (`crate::record`).
        let conversation = if crate::edition::RELAY_ONLY { crate::record::tail(bytes) }
            else { self.session.lock().unwrap().as_ref().and_then(|p| conversation_tail(p, bytes).ok()).unwrap_or_default() };
        let tasks = self.tools.upgrade().and_then(|t| t.emergency_tasks()).unwrap_or_default();
        (conversation, plan_text(&self.data), tasks)
    }
    fn sent(&self) {
        if let Some(t) = self.tools.upgrade() { t.emergency_ui(ui::UiUpdate::AgentSent); }
    }
    fn working(&self, on: bool) {
        if let Some(t) = self.tools.upgrade() { t.emergency_working(on); }
    }
    fn reply(&self, text: &str) { self.reply_from(text, &[]) }
    fn reply_from(&self, text: &str, origin: &[String]) {
        if let Some(t) = self.tools.upgrade() { if let Err(e) = t.agent_final_answer_from(text, "stop", origin) { eprintln!("emergency: the relay's reply not passed on: {e:#}"); } }
    }
    fn result_missed(&self, input: &str) {
        if let Some(t) = self.tools.upgrade() { t.answer_missed(input); }
    }
    fn unsaid(&self, note: &str) {
        if let Some(t) = self.tools.upgrade() { if let Err(e) = t.context_note(RELAY_UNSAID, note.to_owned()) { eprintln!("emergency: the relay's unsaid text not noted: {e:#}"); } }
    }
    fn tool_call(&self, name: &str, args: &Value, result: &std::result::Result<String, String>) {
        self.tool_call_as(name, args, result, None)
    }
    fn tool_call_as(&self, name: &str, args: &Value, result: &std::result::Result<String, String>, call: Option<&str>) {
        crate::chat_history::relay_call_as(name, args, result, agent::now_ms(), call);
    }
    fn pause_background(&self, reset: Option<Option<u64>>) { crate::background_gate::emergency_pause(reset); }
    fn no_relay(&self, reset: Option<u64>) {
        // ---- t3native ---- Heimdall T3 has no local engine to offer: the waiting line alone; input stays queued.
        if crate::edition::RELAY_ONLY {
            if let Some(t) = self.tools.upgrade() { t.emergency_ui(ui::UiUpdate::AgentNotice(crate::emergency_local::waiting(reset))); }
            return;
        }
        if let Some(t) = self.tools.upgrade() { crate::emergency_local::offer(&t, reset); }
    }
    fn restore_model(&self, model: &agent::provider::ApiModel) {
        // Asked, never switched (30 Oct 01:2x): the island's "Back to …?" Yes picks it (`pipeline/actions.rs`).
        // ---- t3native ---- Heimdall T3 has no built-in model to go back to.
        if crate::edition::RELAY_ONLY { return; }
        if let Some(t) = self.tools.upgrade() { crate::emergency_local::offer_back(&t, model); }
    }
    fn notice(&self, card: ui::agent_notice::AgentNotice) {
        if let Some(t) = self.tools.upgrade() { t.emergency_ui(ui::UiUpdate::AgentNotice(card)); }
    }
    fn dismiss(&self, id: &str) {
        if let Some(t) = self.tools.upgrade() { t.emergency_ui(ui::UiUpdate::DismissAgentNotice(id.into())); }
    }
    /// The engine on this Mac, its model ready or still to download (no network in a quick scan: the catalog's size).
    fn local_engine(&self) -> Option<rec::Local> {
        // ---- t3native ---- no local engine in Heimdall T3: the recovery card never offers one.
        if crate::edition::RELAY_ONLY { return None; }
        let model = crate::settings::Settings::load(&self.data.join("settings.json")).map(|s| s.engine_model).unwrap_or_default();
        match crate::emergency_local::engine(&self.data, &model, &crate::emergency_local::hub(&self.data), &|_, _| None) {
            crate::emergency_local::Engine::Ready { model, label } => Some(rec::Local { model, label, ready: true, download_bytes: None }),
            crate::emergency_local::Engine::Download { model, label, download_bytes, .. } => Some(rec::Local { model, label, ready: false, download_bytes }),
            crate::emergency_local::Engine::Missing => None,
        }
    }
    /// Background helpers on that account move off it until its reset (`background_fallback`).
    fn account_spent(&self, instance: &str, reset_ms: Option<u64>) {
        crate::background_gate::quota_spent(&format!("{}{instance}", ui::T3_PROVIDER_PREFIX), reset_ms, agent::now_ms());
    }
    /// One settings change (one restart): relay mode on this account, with its model when it is a Claude account (the
    /// menu's relay model is a Claude model).
    #[cfg(feature = "relay-only")]
    fn move_relay(&self, thread: &str, route: &Route, at_ms: u64) {
        crate::harness_autonomy::ensure_relay_entry(&self.data, &route.instance);
        t3::harness::ask_move(thread, t3::harness::Asked { instance: route.instance.clone(), model: Some(route.model.clone()), effort: None, at_ms });
        crate::harness_t3n::wake();
    }
    #[cfg(feature = "relay-only")]
    fn drop_move(&self, thread: &str) { t3::harness::drop_move(thread); crate::harness_t3n::wake(); }
    #[cfg(feature = "relay-only")]
    fn force_move(&self, thread: &str, at_ms: u64) { t3::harness::force_move(thread, at_ms); crate::harness_t3n::wake(); }
    #[cfg(feature = "relay-only")]
    fn accounts(&self) -> Arc<dyn crate::account_watch::Accounts> { Arc::new(crate::account_watch::Cli) }
    fn keep_relay(&self, route: &Route) {
        // ---- t3native ---- Heimdall T3's model list holds every T3 agent's models, so any route keeps its model.
        let model = (crate::edition::RELAY_ONLY || route.driver.to_ascii_lowercase().contains("claude")).then(|| route.model.clone());
        if let Some(t) = self.tools.upgrade() { t.emergency_select(ui::UiAction::SelectRelayRoute { model, account: route.instance.clone() }); }
    }
    // ---- night1206 fallback ----
    fn remember_cloud_fallback(&self) {
        if let Some(t) = self.tools.upgrade() { t.emergency_select(ui::UiAction::SetLocalCloudFallback(true)); }
    }
    // ---- end ----
}
/// The relay's system prompt for this build and profile (`agent::relay_prompt`): Heimdall's own with Pi's fills, the
/// profile's skills index, and the CLI line. The fills take this process's executable, as Pi's launch does.
pub fn relay_prompt(data: &Path, cli: &str) -> String {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("heimdall"));
    agent::relay_prompt::text(&exe, data, cli)
}
/// The protocol the cover agent reads: the bundle's copy (Contents/Resources/emergency.md, this build's), else the
/// repository's.
pub fn docs_path() -> String {
    let bundled = std::env::current_exe().ok().and_then(|e| e.parent()?.parent().map(|c| c.join("Resources/emergency.md"))).filter(|p| p.exists());
    bundled.unwrap_or_else(|| agent::runtime::checkout_root().join("docs/emergency.md")).display().to_string()
}
/// The conversation's last turns as `To Heimdall:` / `Heimdall:` lines, the last `bytes` of them, with everything
/// that reached it as context: held input relayed to a relay (`[Relayed …]`), the relay's mirrored messages and
/// actions (`[Relay agent] …`), notices. Bug note 2026-11-02T14-47-43: only Pi's own turns were read, and since relay
/// mode began on 30 Oct the session held nothing else, so every hand-over on 2 Nov ended at 30 Oct 06:36.
pub fn conversation_tail(session: &Path, bytes: usize) -> Result<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(session)?;
    let start = f.metadata()?.len().saturating_sub((bytes as u64 * 4).max(512 * 1024));
    f.seek(SeekFrom::Start(start))?;
    let mut raw = vec![];
    f.read_to_end(&mut raw)?;
    let text = String::from_utf8_lossy(&raw);
    let text = if start > 0 { text.split_once('\n').map_or("", |(_, t)| t) } else { &text };
    let mut view = agent::view::SessionView::default();
    let mut lines: Vec<String> = Vec::new();
    for line in text.split('\n') {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if v["type"] == "custom_message" && v["customType"] == "heimdall_context" {
            let time = v["timestamp"].as_str().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).map_or(0, |t| t.timestamp_millis() as u64);
            if let Some(entry) = context_line(v["content"].as_str().unwrap_or("")) { lines.push(format!("[{}] {entry}", em::clock(time))); }
            continue;
        }
        for e in view.history_line(&v) {
            // Messages whole; each of Heimdall's tool actions one line with its result (Toby, 20:45: never a replayed call).
            let text = e.text.trim();
            match &e.kind {
                agent::view::Kind::Prompt { .. } | agent::view::Kind::Reply if text.is_empty() => continue,
                agent::view::Kind::Prompt { .. } => lines.push(format!("[{}] To Heimdall: {text}", em::clock(e.time_ms))),
                agent::view::Kind::Reply => lines.push(format!("[{}] Heimdall: {text}", em::clock(e.time_ms))),
                agent::view::Kind::ToolCall { name } => lines.push(format!("[{}] Heimdall used {name}: {}", em::clock(e.time_ms), bounded(&text.replace('\n', " "), 160))),
                agent::view::Kind::ToolResult { error, .. } => {
                    let result = format!(" → {}{}", if *error { "failed: " } else { "" }, bounded(&text.replace('\n', " "), 120));
                    match lines.last_mut() { Some(last) if last.contains(" Heimdall used ") && !last.contains(" → ") => last.push_str(&result), _ => {} }
                }
                agent::view::Kind::Failure => {}
            }
        }
    }
    Ok(em::tail_bytes(&lines.join("\n"), bytes))
}
/// One context entry of Pi's session as a conversation line: input held for the relay as what reached Heimdall, the
/// relay's mirrored lines as they are, other notices by their text; the delivery header goes.
fn context_line(content: &str) -> Option<String> {
    let (relayed, body) = match content.strip_prefix(em::HELD) { Some(rest) => (true, rest.trim_start()), None => (false, content) };
    // "[Heimdall notice: <id>]" heads most entries: the id is bookkeeping.
    let body = match body.strip_prefix("[Heimdall notice: ").and_then(|r| r.split_once("]\n")) { Some((_, rest)) => rest, None => body };
    let body = agent::view::clean(body);
    // Toby's typed words carry the delivery's "[Heimdall typed message]" line: the words alone.
    let body = agent::view::typed_text(&body).unwrap_or(&body).trim();
    if body.is_empty() { return None; }
    Some(if relayed { format!("To Heimdall (relayed to the relay agent): {body}") } else { body.to_owned() })
}
/// The plan lists' open items, bounded (`em::PLAN_BYTES`).
pub fn plan_text(data: &Path) -> String {
    let (root, _) = crate::islands::live::root_for(data, crate::settings::profile_data().as_deref());
    let mut out = Vec::new();
    for (id, title, _) in crate::islands::plan::LISTS {
        if id == "settled" { continue; }
        let Ok(bytes) = std::fs::read(root.file(id)) else { continue };
        let Ok(Value::Object(o)) = serde_json::from_slice::<Value>(&bytes) else { continue };
        let items: Vec<String> = crate::islands::plan::items(&o).iter().filter(|i| i.get("done") != Some(&json!(true)))
            .filter_map(|i| i.get("title").and_then(Value::as_str).map(|t| format!("- {t}"))).collect();
        if !items.is_empty() { out.push(format!("{title}:\n{}", items.join("\n"))); }
    }
    let text = out.join("\n");
    if text.len() > em::PLAN_BYTES { em::tail_bytes(&text, em::PLAN_BYTES) } else { text }
}

#[cfg(test)]
#[path = "emergency_tests.rs"]
mod tests;
// ---- night1206 fallback ----
#[cfg(test)]
#[path = "emergency_local_fallback_tests.rs"]
mod local_fallback_tests;
// ---- chat1214 ---- bug note 14 Dec 17:15: a scheduled wake's working note reached the phone chat, its reply NO_REPLY.
#[cfg(test)]
mod chat1214_tests {
    use super::*;
    use ui::chat::{ChatKind, Heard};

    fn item(position: u64, kind: &str, text: &str) -> Item { Item { position, kind: kind.into(), text: text.into(), status: "completed".into() } }
    fn raw(position: u64, kind: &str, text: &str) -> Value {
        json!({"type": kind, "runId": "r1", "position": position, "messageId": format!("m{position}"), "text": text, "status": "completed"})
    }
    /// One mirror pass over `items` as the follower left it, as `mirror_pass` makes it: the notices Heimdall's record
    /// gets, (id, text), up to the first message that waits.
    fn lines(em: &Emergency, items: &[Item], pass: Pass) -> Vec<(String, String)> { lines_within(em, items, pass, MIRROR_BUDGET) }
    fn lines_within(em: &Emergency, items: &[Item], pass: Pass, budget: usize) -> Vec<(String, String)> {
        let said = said_of(items, |p| em.judged("th", p), pass);
        let upto = said.iter().position(|s| *s == Some(Said::Wait)).unwrap_or(items.len());
        let texts: Vec<Option<String>> = items[..upto].iter().map(|i| mirror_text(i, "heimdall-emergency")).collect();
        let (note, lines) = mirror_lines("th", &items[..upto], &said, &texts, budget);
        note.into_iter().chain(lines.into_iter().flat_map(|(_, parts)| parts)).collect()
    }
    /// Those notices read as the chat reads Heimdall's record: the rows Toby sees.
    fn rows(lines: &[(String, String)]) -> Vec<ChatKind> {
        let mut h = crate::chat_history::History::default();
        for (n, (id, line)) in lines.iter().enumerate() {
            let ts = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(1_797_264_900_000 + n as i64 * 1000).unwrap().to_rfc3339();
            h.entry(&json!({"type": "custom_message", "customType": "heimdall_context", "timestamp": ts, "content": format!("[Heimdall notice: {id}]\n{line}")}), 0);
        }
        h.rows(0).into_iter().map(|e| e.kind).collect()
    }
    fn at(lines: &[(String, String)], position: u64) -> Vec<&(String, String)> {
        lines.iter().filter(|(id, _)| id.ends_with(&format!(":{position}:0"))).collect()
    }
    fn emergency() -> (tempfile::TempDir, Arc<Emergency>) {
        let d = tempfile::tempdir().unwrap();
        let em = Emergency::new(d.path(), "heimdall-emergency".into(), String::new());
        (d, em)
    }

    #[test]
    fn a_silent_scheduled_wake_leaves_no_chat_row() {
        let (_d, em) = emergency();
        let thread = [raw(1, "user_message", "[Heimdall notice: selfwake:wake-ede87e]\nScheduled wake"), raw(2, "assistant_message", "I'll check the four workers against their islands and logs."),
            raw(3, "dynamic_tool", r#"{"toolName":"heimdall.islands_list"}"#), raw(4, "command_execution", "$ ls"), raw(5, "assistant_message", "NO_REPLY")];
        let t = turn_in(&thread, &[json!({"runId": "r1", "status": "completed"})], "r1").unwrap();
        em.judge_turn("th", &t, true);
        let items: Vec<Item> = thread.iter().map(|v| item(v["position"].as_u64().unwrap(), v["type"].as_str().unwrap(), v["text"].as_str().unwrap())).collect();
        let lines = lines(&em, &items, Pass::Settled);
        // Pi's context keeps the working note whole, under its id; the silent reply is no line at all.
        assert_eq!(at(&lines, 2), vec![&("emergency-cover:working:mirror:th:2:0".to_string(), "[Relay agent] I'll check the four workers against their islands and logs.".to_string())]);
        assert!(working_mirror(&at(&lines, 2)[0].0));
        assert!(at(&lines, 5).is_empty());
        assert!(rows(&lines).is_empty(), "{:?}", rows(&lines));
    }

    #[test]
    fn progress_then_a_final_reply_shows_the_reply_alone() {
        let (_d, em) = emergency();
        let thread = [raw(1, "user_message", "[Heimdall notice: selfwake:wake-1]\nHealth check"), raw(2, "assistant_message", "Checking the workers now."),
            raw(3, "command_execution", "$ ps"), raw(4, "assistant_message", "Looking at the phone crew too."), raw(5, "dynamic_tool", "{}"),
            raw(6, "assistant_message", "All four workers are healthy.")];
        let items: Vec<Item> = thread.iter().map(|v| item(v["position"].as_u64().unwrap(), v["type"].as_str().unwrap(), v["text"].as_str().unwrap())).collect();
        // While the run works, its first undecided message waits, with everything after it: nothing of it is a row yet.
        let live = lines(&em, &items, Pass::Live);
        assert!([2, 3, 4, 5, 6].iter().all(|p| at(&live, *p).is_empty()) && at(&live, 1).len() == 1, "{live:?}");
        assert!(rows(&live).is_empty());
        let t = turn_in(&thread, &[json!({"runId": "r1", "status": "completed"})], "r1").unwrap();
        em.judge_turn("th", &t, true);
        let settled = lines(&em, &items, Pass::Live);
        assert_eq!(rows(&settled), vec![ChatKind::Heimdall { text: "All four workers are healthy.".into(), heard: Heard::Whole }]);
        assert_eq!(at(&settled, 6)[0].0, "emergency-cover:mirror:th:6:0");
    }

    /// ---- dup1214 ---- The identity contract: a reply passed on names each message by its mirror's id without the part,
    /// so the chat reads the mirror and the spoken copy as one message (bug note 2026-12-14T17-34-11).
    #[test]
    fn a_reply_origin_is_its_mirror_id_without_the_part() {
        for (thread, position) in [("th", 6u64), ("mcp:74ac1fc6-2aa6-4885-a225-b133717c631c", 2107)] {
            for part in [0, 1] {
                let mirror = mirror_id(thread, position, part, Some(Said::Reply));
                assert_eq!(mirror.rsplit_once(':').map(|(base, _)| base), Some(reply_origin(thread, position).as_str()), "{mirror}");
            }
            assert!(!mirror_id(thread, position, 0, Some(Said::Working)).starts_with(&format!("{}:", reply_origin(thread, position))), "working text is never a reply's message");
        }
        assert_eq!(reply_origin("mcp:74ac1fc6-2aa6-4885-a225-b133717c631c", 2107), "emergency-cover:mirror:mcp_74ac1fc6-2aa6-4885-a225-b133717c631c:2107");
    }

    #[test]
    fn the_settled_turn_decides_over_the_shape() {
        let (_d, em) = emergency();
        // A steered turn's answer passed on before later tools is a reply; a failed run's last text never reached Toby.
        let items = [item(1, "user_message", "x"), item(2, "assistant_message", "The answer, passed on early."), item(3, "command_execution", "$ ls"),
            item(4, "user_message", "y"), item(5, "assistant_message", "Half a sentence of a failed run")];
        em.judge("th", [2], true);
        em.judge("th", [5], false);
        // Working never overrides a reply.
        em.judge("th", [2], false);
        assert_eq!(said_of(&items, |p| em.judged("th", p), Pass::Settled), vec![None, Some(Said::Reply), None, None, Some(Said::Working)]);
        assert_eq!(rows(&lines(&em, &items, Pass::Settled)), vec![ChatKind::Heimdall { text: "The answer, passed on early.".into(), heard: Heard::Whole }]);
        // Another thread's positions are its own.
        assert_eq!(em.judged("other", 2), None);
    }

    #[test]
    fn an_unjudged_message_reads_by_what_follows_it() {
        let items = [item(1, "assistant_message", "Working note."), item(2, "dynamic_tool", "{}"), item(3, "assistant_message", "Answer."),
            item(4, "user_message", "next"), item(5, "assistant_message", "Tail.")];
        let none = |_: u64| -> Option<bool> { None };
        assert_eq!(said_of(&items, none, Pass::Settled), vec![Some(Said::Working), None, Some(Said::Reply), None, Some(Said::Reply)]);
        assert_eq!(said_of(&items, none, Pass::Live), vec![Some(Said::Wait), None, Some(Said::Wait), None, Some(Said::Wait)]);
        assert_eq!(said_of(&items, none, Pass::Cut), vec![Some(Said::Cut), None, Some(Said::Cut), None, Some(Said::Cut)]);
    }

    /// Review risk: a message before a steer is no reply yet while its run works: a tool call or an early answer may
    /// still decide it. It waits until judged, and a judged one goes in at once.
    #[test]
    fn an_unjudged_message_before_a_steer_waits_while_the_run_works() {
        let (_d, em) = emergency();
        let items = [item(1, "user_message", "x"), item(2, "assistant_message", "Let me look at the logs first."), item(3, "user_message", "and the phone?"),
            item(4, "command_execution", "$ tail log"), item(5, "assistant_message", "Both are fine.")];
        let live = lines(&em, &items, Pass::Live);
        assert!(at(&live, 2).is_empty() && at(&live, 3).is_empty() && at(&live, 5).is_empty(), "{live:?}");
        assert!(rows(&live).is_empty());
        // The steered turn settles: the note before the steer was working text (a tool call followed in the same turn).
        em.judge("th", [2], false);
        em.judge("th", [5], true);
        let settled = lines(&em, &items, Pass::Live);
        assert_eq!(at(&settled, 2)[0].0, "emergency-cover:working:mirror:th:2:0");
        assert_eq!(rows(&settled), vec![ChatKind::Heimdall { text: "Both are fine.".into(), heard: Heard::Whole }]);
    }

    /// Review risk: a hand-off while a run works (`mirror`) leaked that run's progress as a reply. Its undecided messages
    /// go in as working text; one judged a reply afterwards (its follower was already settling) is promoted, once.
    #[test]
    fn a_hand_off_during_a_run_keeps_its_progress_out_of_the_chat_and_loses_no_reply() {
        let (_d, em) = emergency();
        assert_eq!(Asker::Handoff.pass(1), Pass::Cut);
        assert_eq!(Asker::Handoff.pass(0), Pass::Settled);
        let items = [item(1, "user_message", "x"), item(2, "assistant_message", "Still checking the build."), item(3, "assistant_message", "The build passed.")];
        let cut = lines(&em, &items, Asker::Handoff.pass(1));
        assert_eq!(at(&cut, 2)[0].0, "emergency-cover:working:mirror:th:2:0");
        assert_eq!(at(&cut, 3)[0].0, "emergency-cover:working:mirror:th:3:0");
        assert!(rows(&cut).is_empty(), "{:?}", rows(&cut));
        // What `mirror_pass` notes of a cut pass.
        for (p, t) in [(2, "[Relay agent] Still checking the build."), (3, "[Relay agent] The build passed.")] { em.provisionally("th", p, t); }
        assert!(em.promote().is_empty(), "nothing judged yet");
        // The follower that was settling when the runs were cut passed the last one on.
        em.judge("th", [2], false);
        em.judge("th", [3], true);
        let promoted = em.promote();
        assert_eq!(promoted, vec![("th".to_string(), 3, "[Relay agent] The build passed.".to_string())]);
        let again: Vec<(String, String)> = promoted.iter().flat_map(|(t, p, x)| mirror_parts(x).into_iter().enumerate().map(move |(i, part)| (mirror_id(t, *p, i, Some(Said::Reply)), part))).collect();
        let mut all = cut;
        all.extend(again);
        assert_eq!(rows(&all), vec![ChatKind::Heimdall { text: "The build passed.".into(), heard: Heard::Whole }]);
        assert!(em.promote().is_empty(), "promoted once");
    }

    /// Review risk: two followers settling together each saw the other and deferred; the last one out settles, so the
    /// reply behind them is not left waiting.
    #[test]
    fn overlapping_followers_leave_the_last_one_out_to_settle() {
        // Both settle while two runs are followed: each pass is live.
        assert_eq!(Asker::Settling(1).pass(2), Pass::Live);
        assert_eq!(Asker::Settling(1).pass(1), Pass::Settled);
        // The last one out counts nothing as its own; a run started meanwhile keeps it live.
        assert_eq!(Asker::Settling(0).pass(0), Pass::Settled);
        assert_eq!(Asker::Settling(0).pass(1), Pass::Live);
        assert_eq!(Asker::Working.pass(0), Pass::Live);
        let (_d, em) = emergency();
        // Neither follower judged the tail (another follower's input, not `mine`): live, it waits; settled, it is a reply.
        let items = [item(1, "user_message", "x"), item(2, "assistant_message", "Done: both builds are green.")];
        assert!(at(&lines(&em, &items, Asker::Settling(1).pass(2)), 2).is_empty());
        let last = lines(&em, &items, Asker::Settling(0).pass(0));
        assert_eq!(rows(&last), vec![ChatKind::Heimdall { text: "Done: both builds are green.".into(), heard: Heard::Whole }]);
    }

    /// Review: the budget left out whole replies with the oldest items; a reply now takes the place of the oldest
    /// carried items that are no reply, within the same budget, and the newest always goes in.
    #[test]
    fn a_long_backlog_keeps_its_replies_within_the_budget() {
        let t = |n: usize| Some("x".repeat(n));
        let said = [Some(Said::Reply), None, Some(Said::Working), None, Some(Said::Reply)];
        let texts = [t(20), t(30), t(30), t(30), t(30)];
        // `bounded_from` alone carries the newest three (90 of 100) and drops the old reply.
        assert_eq!(bounded_from(&texts, 100), 2);
        let keep = bounded_keep(&texts, &said, 100);
        assert_eq!(keep, vec![true, false, false, true, true]);
        let used: usize = texts.iter().zip(&keep).filter(|(_, k)| **k).map(|(t, _)| t.as_ref().unwrap().len()).sum();
        assert!(used <= 100);
        // No reply left out: the same as before.
        assert_eq!(bounded_keep(&texts, &[None; 5], 100), vec![false, false, true, true, true]);
        // A reply that cannot fit even so stays out, and nothing gives way for it.
        let big = [t(200), t(30), t(30)];
        assert_eq!(bounded_keep(&big, &[Some(Said::Reply), None, None], 100), vec![false, true, true]);
        // Through the mirror's lines: the old reply is a chat row, the left-out note names what is not carried.
        let (_d, em) = emergency();
        let items = [item(1, "assistant_message", &"A".repeat(40)), item(2, "command_execution", "$ make"), item(3, "assistant_message", &"w".repeat(60)),
            item(4, "dynamic_tool", "{}"), item(5, "assistant_message", "Newest answer.")];
        em.judge("th", [1, 5], true);
        em.judge("th", [3], false);
        let l = lines_within(&em, &items, Pass::Settled, 120);
        assert!(l[0].0.ends_with(":left-out"), "{l:?}");
        assert_eq!(rows(&l), vec![ChatKind::Heimdall { text: "A".repeat(40), heard: Heard::Whole }, ChatKind::Heimdall { text: "Newest answer.".into(), heard: Heard::Whole }]);
    }
}
