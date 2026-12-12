//! The relay's controller (docs/claude-relay.md, docs/emergency.md). Heimdall's agent can be a T3 thread: the user chooses
//! it (relay mode, `Reason::Chosen`), or the supervisor switches it on when Pi's agent fails (emergency mode,
//! `Reason::Emergency`, detected by `agent::emergency::Detector`). Either way the Bridge holds Pi's turns
//! (`Bridge::hold_turns`) and this starts the thread through T3, relays every held input to it, follows each run (the
//! island's working state, the final reply spoken like Pi's), serves every main tool to it through a scoped MCP server
//! and token, and ends it. Emergency mode also probes the main agent and hands back, and offers the local engine when
//! no relay answers.
//!
//! Phases: `Off` → `Starting` (finding a harness that answers) → `Covering`; `NoCover` when none answered (launch
//! retried every 10 min); `Trial` when a probe passed: the token is revoked, the hold released and the agent's next
//! turn carries the "while you were down" summary. That turn answering ends it (the user hears "I'm back"); failing puts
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

#[async_trait]
pub trait CoverT3: Send + Sync {
    async fn catalog(&self) -> Result<Value>;
    /// A full-access thread at the Work's root with `message` as its first message: thread and run ids.
    async fn launch(&self, title: &str, message: &str, harness: &Harness) -> Result<(String, Option<String>)>;
    /// A message into the thread: the run it started or joined.
    async fn send(&self, thread: &str, message: &str) -> Result<Option<String>>;
    /// The run after at most `wait`.
    async fn outcome(&self, thread: &str, run: Option<&str>, wait: Duration) -> Result<Run>;
    /// The thread's latest assistant message.
    async fn latest_reply(&self, thread: &str) -> Result<Option<String>>;
    async fn archive(&self, thread: &str) -> Result<()>;
    /// ---- t3native ---- Launches an account check in T3's runtime `mode` (`outage::narrowest`).
    #[cfg(feature = "relay-only")]
    async fn launch_check(&self, title: &str, message: &str, harness: &Harness, _mode: &str) -> Result<(String, Option<String>)> { self.launch(title, message, harness).await }
    /// ---- t3native ---- The threads not archived whose title starts with `title`, as (id, title).
    #[cfg(feature = "relay-only")]
    async fn check_threads(&self, _title: &str) -> Result<Vec<(String, String)>> { Ok(vec![]) }
    /// The user's Stop: the running run ends now.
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
    /// ---- t3native ---- The thread's next runs on `harness` (`t3_thread_configure`): the relay moves in place. A T3
    /// that cannot is an error, and the relay moves to a new thread as before.
    #[cfg(feature = "relay-only")]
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
    async fn running(&self, _thread: &str, _run: &str) -> bool { false }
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
    /// The run that holds the input now (a steer T3 folded into a running run names that run).
    pub run: String,
    /// That run ended (T3's terminal statuses).
    pub ended: bool,
    /// It ended as `completed`: only then is what it wrote a reply (a stopped or failed run's text is never said).
    pub completed: bool,
    /// What the run wrote for the user, oldest first, with timeline positions: everything after its last tool call, and in
    /// a run that took more than one message also each answer written before later tool calls (`turn_in`).
    pub replies: Vec<(u64, String)>,
    /// The run's other text before a later tool call: working notes, never spoken.
    pub before_tools: Vec<(u64, String)>,
    /// How many messages the run took in (more than one: something steered into it).
    pub inputs: usize,
    /// Those of `replies` that answer a steered run and are finished while it works on: passed on before a later
    /// `speak` plays (`answers_before_speech`).
    pub early: Vec<(u64, String)>,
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
/// What is said (merged review B1; replayed over the 922 completed relay runs of 14-22 Nov):
/// - everything after the last tool call;
/// - in a run that took more than one message, also the first text written after a message when that message was a
///   steer (the five lost answers of 21-22 Nov all are; length says nothing, 20:49's was 49 characters), or when it
///   was the run's first and the text is a whole answer written before any tool call (answer, tools, steer).
///
/// A run with one message keeps the old rule: its working notes are never said.
pub(crate) fn turn_in(items: &[Value], runs: &[Value], run: &str) -> Option<Turn> {
    let status = runs.iter().find(|r| r["runId"] == run)?["status"].as_str().unwrap_or("").to_owned();
    let items: Vec<&Value> = items.iter().filter(|i| i["runId"] == run).collect();
    let kind = |i: &Value| i["type"].as_str().unwrap_or("").to_owned();
    let inputs = items.iter().filter(|i| i["type"] == "user_message").count();
    let last_tool = items.iter().rposition(|i| is_tool(&kind(i)));
    let (mut replies, mut before_tools) = (vec![], vec![]);
    // Messages so far, whether nothing was written since the last one, and whether a tool ran yet.
    let (mut taken, mut unanswered, mut tooled) = (0, false, false);
    let mut early = vec![];
    for (n, item) in items.iter().enumerate() {
        match kind(item).as_str() {
            "user_message" => { taken += 1; unanswered = true; }
            "assistant_message" => {
                let text = agent::reply::answer(item["text"].as_str().unwrap_or(""));
                if text.is_empty() { continue; }
                let first = std::mem::take(&mut unanswered);
                let answers = inputs > 1 && first && !agent::reply::is_silent(text) && !em::harness_error_reply(text)
                    && (taken > 1 || (!tooled && text.chars().count() >= UNSAID_MIN));
                let after_tools = last_tool.is_none_or(|last| n > last);
                let part = (item["position"].as_u64().unwrap_or(0), text.to_owned());
                // Finished: T3 says so, or a tool call followed it.
                if answers && (item["status"] == "completed" || !after_tools) { early.push(part.clone()); }
                if after_tools || answers { replies.push(part) } else { before_tools.push(part) }
            }
            k if is_tool(k) => tooled = true,
            _ => {}
        }
    }
    Some(Turn { ended: terminal(&status), completed: status == "completed", run: run.to_owned(), replies, early, before_tools, inputs })
}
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
fn last_reply(items: &[Value], run: &str) -> Option<String> {
    items.iter().rev().filter(|i| i["runId"] == run && i["type"] == "assistant_message")
        .filter_map(|i| i["text"].as_str().map(str::trim)).find(|t| !t.is_empty()).map(str::to_owned)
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
/// How many followed messages are kept to find the turn that speaks, and how many of them are read for it.
const SENT_KEEP: usize = 8;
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
        for (_, x) in &t.early {
            if agent::reply::unsaid(x, &line).is_some() && first_said(&mut seen, &thread, Some(&t.run), x) {
                fresh.extend(not_repeated(x, &earlier).and_then(|left| agent::reply::unsaid(&left, &line)));
            }
            earlier.push(x.clone());
        }
        if !fresh.is_empty() { seen.insert(format!("early:{thread}:{}", t.run)); }
        fresh
    };
    if fresh.is_empty() { return; }
    crate::remote::relay_reply_begins(None, Some(&t.run));
    side.reply(&fresh.join("\n\n"));
    // A reply puts Working out (`agent_final_answer`); this run works on.
    if em.runs.load(Ordering::Acquire) > 0 { side.working(true); }
}
/// Text shorter than this before a steered turn's later tool calls is narration, never an unsaid answer.
const UNSAID_MIN: usize = 60;
/// The note for the relay when a steered turn wrote text that was never spoken because tool calls came after it.
pub(crate) fn unsaid_note(text: &str) -> String {
    // One line: quoted words that begin a line could read as a transcript line, his words.
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("{UNSAID_NOTE} in an earlier turn that took more than one message you wrote this between tool calls, and it was not spoken. If {} still needs it, say it now: {}", agent::identity::user(), bounded(&text, 600))
}
/// The head of that note as the relay reads it: Heimdall's words, never the user's.
const UNSAID_NOTE: &str = "[Heimdall] This was not said:";
/// The notes kept for one thread until a relayed input carried them (`Running::deliver`).
const UNSAID_KEEP: usize = 8;
/// One item of a relay thread's timeline, as the mirror reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item { pub position: u64, pub kind: String, pub text: String, pub status: String }
/// Pages the mirror reads per pass (100 items each); a longer backlog continues on the next pass.
const MIRROR_PAGES: usize = 20;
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
    /// Input the relay had not finished when the user switched back to the agent: it wakes the agent, which finishes it.
    fn unfinished(&self, r: &Relayed) { self.late(r) }
    /// ---- relay turns ---- Text of a steered turn that was not said (`unsaid_note`, bug note 2026-11-21T20-24-03), for
    /// Heimdall's record. The relay itself gets it with its next relayed input (`Running::deliver`): a context notice
    /// never reaches its thread (merged review B2).
    fn unsaid(&self, _note: &str) {}
    /// The conversation (oldest first, bounded to `bytes`), the plan, and the T3 work Heimdall follows.
    fn context(&self, bytes: usize) -> (String, String, String);
    /// The user's words went to the relay: the island's send arrow.
    fn sent(&self);
    /// A relay run works (true) or every one has ended (false): the island's working state.
    fn working(&self, on: bool);
    /// A relay run's final reply: spoken and shown like Pi's (`Tools::agent_final_answer`).
    fn reply(&self, text: &str);
    /// A Heimdall tool call the relay made, with its result: the pull-down's rows, as the same call of Pi's makes them
    /// (T3 reports no tool events; bug note 30 Oct 03:00).
    fn tool_call(&self, _name: &str, _args: &Value, _result: &std::result::Result<String, String>) {}
    /// Emergency mode: background model work pauses quietly (`Some`, the quota's reset when known) or resumes (`None`).
    fn pause_background(&self, reset: Option<Option<u64>>);
    /// No relay can drive Heimdall: the island's triangle and the local engine's offer.
    fn no_relay(&self, reset: Option<u64>);
    /// The main model works again after the local fallback: the user is asked whether the agent goes back to it.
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
    /// The user stays on the replacement: relay mode on that account and model becomes his setting (the menu's actions).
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
    /// What the user had before a failure: offered back when it works again, never switched to by itself.
    #[serde(default)]
    original: Option<Original>,
    /// What failed, for the search order.
    #[serde(default)]
    failed: Option<routing::Failed>,
    /// The open recovery card (`Phase::Choosing`).
    #[serde(default)]
    choice: Option<rec::Open>,
    /// The user chose to wait for the original (or for the local model to start): no relay is searched for.
    #[serde(default)]
    waiting: bool,
    /// The open return question; asked once (silence keeps the replacement).
    #[serde(default)]
    return_asked: Option<String>,
    /// The original works and the user is asked as soon as no relay run works (`Msg::Idle`).
    #[serde(default)]
    return_ready: bool,
    /// The user chose to go back while a run worked: it happens when the runs end.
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
/// The relay thread a failure of its account stopped: the user's choice to wait for that account (or a search that picks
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
    /// It cannot continue (T3 lost it, or kept refusing it): a new thread. `said` is one plain sentence for the user's
    /// ears (never a thread id or T3's raw error: fresh review S2); `detail` goes to the log.
    Impossible { said: &'static str, detail: String },
}
/// The title of the throwaway thread that tests a failed account before the kept thread gets another note.
const ACCOUNT_CHECK_TITLE: &str = t3::observer::ACCOUNT_CHECK_TITLE;
/// The first check after the user chose to wait for his account, and the backoff after each failed one (doubling, at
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
        self.rules.retain(|(t, _)| t != thread);
        self.rules.push((thread.to_owned(), rules_version().to_owned()));
        let over = self.rules.len().saturating_sub(RULES_THREADS);
        self.rules.drain(..over);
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
    /// What the user had when a failure began, when nothing is remembered: relay mode's account (never the built-in agent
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
impl State {
}
impl Default for State {
    fn default() -> Self { Self { phase: Phase::Off, reason: Reason::Emergency, cause: None, since_ms: 0, thread: None, harness: None, failed_probes: 0, next_probe_ms: 0, last_thread: None, did: vec![], model: None, trying: None, fallback: None, mirrored: None, asked: None, asked_account: None, route: None, original: None, failed: None, choice: None, waiting: false, return_asked: None, return_ready: false, going_back: false, last_route: None, spent: vec![], tools: Default::default(), tools_thread: None, rules: vec![], unsaid: vec![], resume: None, #[cfg(feature = "relay-only")] outage: None, #[cfg(feature = "relay-only")] warned: vec![], #[cfg(feature = "relay-only")] relay_memory: Default::default() } }
}
// ---- t3native (t3-coexist) ----
/// The file that says the switchover's relay thread was taken up once (`continue_installed_relay_once`).
#[cfg(feature = "t3-coexist")]
const CONTINUED: &str = "switchover-continued";
/// The first start after a switchover ("I don't want anything to change"): the installed Heimdall's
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
/// thread starts: a local model on OpenCode (6 Dec, morgen: Qwen 4 35B, 8-bit) spends minutes reading the brief and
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
/// What the user's input always keeps of the message (all of it when shorter), however long the notes before it are: a
/// note too long for the rest is cut, never his message (review 24 Nov).
const RELAY_BODY_KEEP: usize = 20_000;
/// An input T3 answered and turned down this many times (`t3_rejected`; an outage never counts) moves behind the
/// others once, so it never holds them all back (P0 23 Nov 23:19, review 24 Nov).
const SEND_ROTATE_AFTER: u32 = 10;
/// After this many such turn-downs (about an hour at one try per 30 s) an input is given up like a refused one.
const SEND_GIVE_UP_AFTER: u32 = 120;
/// (three steers aborted the relay's compaction at 09:56, lab/compaction-failure-2026-11-15.md):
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
    /// ---- t3native ---- T3 just became reachable (Setup's Connect): a relay waiting for one starts now, not at its
    /// next 10-minute try (review 20 Nov).
    Retry,
    /// The relay's own account failed (its quota, its sign-in); `true`: a prepaid balance (no reset by itself).
    RelayFailed(Cause, bool),
    /// The user's answer to a recovery or return card (`""`: dismissed).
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
    /// The model relay mode wants, when `harness` ("Claude (claude-opus-5-5)") runs another one.
    fn wants_other(&self, harness: &str) -> Option<&str> {
        self.relay_model.as_deref().filter(|m| !harness.ends_with(&format!("({m})")))
    }
    /// The user chose another relay model than the running relay was started with.
    fn moved(&self, asked: Option<&str>) -> bool {
        self.relay_model.is_some() && self.relay_model.as_deref() != asked
    }
    /// The user chose another relay account than the running relay was started with.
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
    /// When the relay's token last ran a call: a starting thread that calls has answered.
    last_call_ms: AtomicU64,
    /// Relay runs being followed, and the runs whose reply was already passed on.
    runs: AtomicUsize,
    replied: Mutex<HashSet<String>>,
    /// The last relayed messages followed, newest last (thread, T3's message id): where a speaking turn is looked for.
    sent: Mutex<Vec<(String, String)>>,
    /// Input the relay thread got whose run has not ended: if the user switches back to Pi meanwhile, nobody has answered
    /// it (the relay's reply is no longer spoken), so it wakes Pi (a switch must break nothing).
    open: Mutex<Vec<Relayed>>,
    /// A switch the user asked for that the next relay start completes, with when it was asked (`switch_requested`): the
    /// next brief takes it, so the new thread confirms it once (bug note 2026-11-10T06-19-44).
    /// Review 1111: whether the user asked (his menu click), or the agent or a file changed the setting itself.
    switched: Mutex<Option<(String, u64, bool)>>,
    /// Bumped whenever a relay ends (hand-back, stand-down, relay off): its run followers stop at once and leave the
    /// island's state and the speech policy to Pi (review 27 Oct).
    generation: AtomicU64,
    /// The saved state held a relay when Heimdall started: the first controller picks it up (`resume`). A relay begun
    /// since then is the controller's own message to handle, never a resume (a startup race otherwise).
    restored: std::sync::atomic::AtomicBool,
    /// One mirror pass at a time.
    mirroring: tokio::sync::Mutex<()>,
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
        // Bug note 2026-11-02T14-47-34: relay mode (the user's choice) never ran on the built-in agent, so a built-in
        // original there is stale (2 Nov: "Wait for GPT-6.1 Sol" on every card, "back to GPT-6.1 Sol?" three times).
        if state.reason == Reason::Chosen && matches!(state.original, Some(Original::Pi { .. })) {
            eprintln!("emergency: a stale built-in original in relay mode is dropped, with its return question");
            state.original = None; state.return_asked = None; state.return_ready = false; state.going_back = false;
        }
        // ---- t3native ---- the first start after a switchover continues the installed Heimdall's relay thread.
        #[cfg(feature = "t3-coexist")]
        continue_installed_relay_once(data, &mut state, agent::now_ms());
        let restored = std::sync::atomic::AtomicBool::new(!matches!(state.phase, Phase::Off | Phase::Local));
        Arc::new(Self { restored, mirroring: tokio::sync::Mutex::new(()), data: data.into(), state: Mutex::new(state), tx: Mutex::new(tx), rx: Mutex::new(Some(rx)), cli, docs,
            options: Mutex::new(Options { order: em::default_order(), skip_relay: false, relay_model: None, relay_account: None }), last_call_ms: AtomicU64::new(0),
            runs: AtomicUsize::new(0), generation: AtomicU64::new(0), replied: Mutex::new(HashSet::new()), sent: Mutex::new(Vec::new()), open: Mutex::new(Vec::new()), switched: Mutex::new(None),
            hold_max_ms: AtomicU64::new(HOLD_MAX_MS), #[cfg(feature = "relay-only")] stranded: Mutex::new(Vec::new()),
            #[cfg(feature = "relay-only")] open_runs: Mutex::new(Default::default()), #[cfg(feature = "relay-only")] arrived: Mutex::new(Default::default()), #[cfg(feature = "relay-only")] carried: Mutex::new(Default::default()), #[cfg(all(test, feature = "relay-only"))] test_owned: Default::default(), #[cfg(all(test, feature = "relay-only"))] test_nets: Default::default(),
            answer_wait_ms: AtomicU64::new(ANSWER_WAIT.as_millis() as u64), first_turn_ms: AtomicU64::new(FIRST_TURN_CAP.as_millis() as u64),
            local_hold: Default::default() /* ---- night1206 fallback ---- */ })
    }
    // ---- night1206 fallback ----
    /// The remembered yes to a cloud model while the local relay model does not answer (`Settings::local_cloud_fallback`).
    pub fn set_cloud_fallback(&self, on: bool) { self.local_hold.lock().unwrap().set_cloud_ok(on); }
    // ---- end ----
    /// The CLI line for the relay agent: the bundled binary beside Heimdall's, with `--data-dir` off the default folder.
    pub fn cli_for(data: &Path) -> String {
        let bin = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.join("heimdall-emergency"))).filter(|p| p.exists())
            .map_or_else(|| "heimdall-emergency".to_string(), |p| p.display().to_string());
        let default = crate::settings::profile_data();
        if default.as_deref() == Some(data) { bin } else { format!("{bin} --data-dir {}", data.display()) }
    }
    pub fn phase(&self) -> Phase { self.state.lock().unwrap().phase }
    pub fn reason(&self) -> Reason { self.state.lock().unwrap().reason }
    /// ---- t3native ---- The relay thread acting as the agent now, if one covers (Heimdall T3's harness pass).
    pub fn covering_thread(&self) -> Option<String> {
        let s = self.state.lock().unwrap();
        (s.phase == Phase::Covering).then(|| s.thread.clone()).flatten()
    }
    /// Relay mode (the user's choice) is on: a start without it in the settings switches back (bug note 2026-11-08T02-03-47).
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
    /// The user's answer to a recovery or return card (`pipeline/actions.rs`). The local model is switched to by the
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
    /// The user asked for a switch the relay completes (relay mode on, or another relay model or account): the next relay
    /// thread's first message tells it to confirm the switch once, naming `what` (bug note 2026-11-10T06-19-44).
    /// `by_owner`: the user's own change (a menu click), not the agent's settings tool or a settings.json edit (review 1111).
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
        if on { self.begin(Reason::Chosen); }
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
    /// ---- t3native ---- T3 may answer now (`Msg::Retry`).
    pub fn retry_now(&self) { self.send(Msg::Retry); }
    /// ---- t3native ---- The harness engine started `run` on the relay `thread`, now on `instance` and `model`
    /// (`Msg::Moved`).
    #[cfg(feature = "relay-only")]
    pub fn follow_moved(&self, thread: String, run: Option<String>, failed: Option<String>, instance: String, model: String) { self.send(Msg::Moved { thread, run, failed, instance, model }); }
    /// The user picked another model: probe it soon.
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
    /// The user's No to "Back to …?": the agent stays on the local engine and the stand-in is over (nothing asks again).
    pub fn keep_local(&self) {
        let mut s = self.state.lock().unwrap();
        if s.phase != Phase::Local { return; }
        s.phase = Phase::Off;
        s.fallback = None;
        self.save(&s);
    }
    pub fn configure(&self, options: Options) { *self.options.lock().unwrap() = options; }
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
        f(&mut s);
        self.save(&s);
        s.clone()
    }
    fn indicator(&self) -> ui::RelayIndicator {
        let s = self.state.lock().unwrap();
        #[cfg(feature = "relay-only")]
        if let Some(o) = &s.outage { return ui::RelayIndicator::Emergency { reset_ms: o.down.until_ms }; }
        // Emergency is the switch only: choosing and searching; a relay that answers runs normally.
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
        let Some(mut rx) = self.rx.lock().unwrap().take() else { return };
        let mut run = Running { em: self.clone(), t3, probe, side, host, archive, gate, server: None, token: None, grace_until: None, pending: VecDeque::new(), relaunch_ms: None, retry_ms: None, switch: None, held_since: None, interrupted: HashSet::new(), hold_off: false, queue_all: false, saved_held: None, served_guard: agent::downgrade::Guard::new(), downgrade: None, #[cfg(feature = "relay-only")] call_needed: None, sends: SendLedger::default(), #[cfg(feature = "relay-only")] live: outage::Live::default(), #[cfg(feature = "relay-only")] handover: None, #[cfg(feature = "relay-only")] net: network::NetLive::default(), forcer: None, stopping: stop.clone() };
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
                msg = rx.recv() => match msg { Some(m) => run.handle(m).await, None => break false },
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
        if result { *self.rx.lock().unwrap() = Some(rx); }
    }
}
fn reset_of(s: &State) -> Option<u64> {
    match s.cause.as_ref().and_then(Cause::from_json) { Some(Cause::Quota { reset_ms, .. }) => reset_ms, _ => None }
}

struct Running {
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
    /// The user's Stop came during a compaction: the input held before it goes in without waiting.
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
            Msg::RelayModels => match self.t3.catalog().await {
                Ok(catalog) => {
                    // ---- t3native ---- review F27: Agent and Model's list is every T3 agent's (`relay_catalog::RelayCatalog::take`);
                    // a Claude-only list from here would replace it whenever this fetch finished last.
                    if !crate::edition::RELAY_ONLY {
                        self.side.relay_models(em::relay_models(&catalog).into_iter().map(|(id, name)| ui::RelayModel { id, name }).collect());
                    }
                    self.side.t3_instances(crate::background_call::t3::publish_catalog(&catalog));
                }
                Err(e) => eprintln!("emergency: T3's model list unavailable: {e:#}"),
            },
            Msg::Relay(r) => {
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
                // ---- t3native ---- the user's own input never waits behind wakes held while Heimdall T3 stays quiet (F07).
                let only_held = !self.pending.is_empty() && crate::listener_guard::wakes_now(&r.kind) && self.pending.iter().all(|p| !crate::listener_guard::wakes_now(&p.kind));
                if self.em.phase() == Phase::Covering && (self.pending.is_empty() || only_held) {
                    if let Err(r) = self.deliver(r).await { self.pending.push_back(r); self.retry_ms = Some(self.retry_at()); }
                } else if self.em.phase() == Phase::Covering && self.held_since.is_some() && is_fresh_stop(&r) {
                    // The user's Stop still interrupts during a compaction: at once, then what was held goes in, in order.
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
                        // Going back is the user's choice (06:34): he is asked; the relay acts until he answers.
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
                    // The user (or the hand-back) picked an API model again: the local stand-in is over.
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
            // night1114 relay: a restart while the user waits for his account to continue the stopped thread keeps the wait.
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
            // The relay is the agent already: Pi's provider failing changes nothing the user uses.
            eprintln!("emergency: the agent's provider fails ({}), and the relay the user chose answers anyway", cause.sentence());
            return;
        }
        match s.phase {
            Phase::Off | Phase::Starting | Phase::Local if s.thread.is_none() && s.cause.is_none() => {
                let now = agent::now_ms();
                eprintln!("emergency: on: {}", cause.sentence());
                let original = Original::Pi { model: model.clone() };
                self.em.set(|s| { *s = State { phase: Phase::Starting, reason: Reason::Emergency, cause: Some(cause.to_json()), since_ms: now, next_probe_ms: em::next_probe_ms(&cause, 0, now), last_thread: s.last_thread.take(), last_route: s.last_route.take(), spent: std::mem::take(&mut s.spent), rules: std::mem::take(&mut s.rules), model, fallback: s.fallback.take(), original: Some(original), ..State::default() }; });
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
    /// Relay mode on: the thread starts (or the emergency thread stays on as the user's choice). Off: Pi takes over again,
    /// quietly; what the relay did is in his conversation.
    async fn choose(&mut self, on: bool) {
        let s = self.em.state.lock().unwrap().clone();
        if on {
            match s.phase {
                Phase::Covering | Phase::NoCover if s.reason == Reason::Emergency => {
                    // The user chose the relay that already covers: it stays, without probes or a hand-back, and moves to
                    // the model he chose if it runs another. Waiting (no relay), it starts now.
                    self.close_cards();
                    self.em.set(|s| { s.reason = Reason::Chosen; s.cause = None; s.original = None; s.failed = None; s.waiting = false; s.return_ready = false; s.going_back = false; });
                    self.side.pause_background(None);
                    if s.phase == Phase::Covering && self.moved(&s) { self.move_relay(&s).await; }
                    if s.phase == Phase::NoCover { self.em.set(|s| s.phase = Phase::Starting); self.start(None).await; }
                }
                // The recovery card is open: an agent restart (the supervisor says `choose` on every start) leaves it;
                // the user's own pick in the menu answers it.
                Phase::Choosing if s.reason == Reason::Chosen && !self.moved(&s) => {}
                // The user picked another T3 model for the relay: the thread on the old one stands down, one on the new
                // model takes over (the record and the held input carry on).
                Phase::Covering if self.moved(&s) => self.move_relay(&s).await,
                Phase::Covering => {}
                // night1114 relay: the user waits for his account to continue the stopped thread; an agent restart (the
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
        let _ = std::fs::remove_dir_all(self.em.data.join(em::DIR).join("images"));
        // Pi's conversation mirrors the thread all along: the last of it goes in now, and nothing else is handed over.
        mirror(&self.em, &*self.t3, &*self.side).await;
        self.side.record(&format!("{}end:{}", agent::notice::EMERGENCY_COVER, agent::now_ms()), &format!("[Relay mode over] {} switched Heimdall back to you; the relay's conversation above is yours. Carry on from there.", agent::identity::user_start()));
        // What the relay had not answered yet (a run still working, or input not yet delivered) is Pi's now: it wakes
        // Pi once the hold is off, in order.
        // The user's Stop cancels what came before it, as it would have for the relay.
        let mut unanswered: Vec<Relayed> = std::mem::take(&mut *self.em.open.lock().unwrap()).into_iter().chain(self.pending.drain(..)).collect();
        if let Some(stop) = unanswered.iter().rposition(|r| r.kind == "stop") { unanswered.drain(..=stop); }
        self.end_runs();
        self.revoke().await;
        self.forget_context();
        self.pending.clear();
        self.relaunch_ms = None;
        self.close_cards();
        self.em.set(|s| { s.phase = Phase::Off; s.reason = Reason::Emergency; s.mirrored = None; if let (Some(t), Some(h)) = (s.thread.take(), s.harness.take()) { s.last_thread = Some((t, h, agent::now_ms())); s.last_route = s.route.clone(); } s.did.clear(); s.cause = None; s.route = None; s.original = None; s.failed = None; s.waiting = false; s.resume = None; });
        self.side.release(None);
        for r in &unanswered { self.side.unfinished(r); }
        self.side.indicator(ui::RelayIndicator::Off);
        eprintln!("emergency: relay mode off; the built-in agent answers again{}", if unanswered.is_empty() { String::new() } else { format!(" and takes {} unanswered input(s)", unanswered.len()) });
    }
    /// Relay mode's model changed: the running thread stands down and a thread on the new model takes over.
    async fn move_relay(&mut self, s: &State) {
        // ---- t3native ---- the user's pick moves the relay in place within its app; night1130 relay-switch: to another app
        // it opens a new relay thread with a handover (bug note 2026-11-30T07-36-39).
        #[cfg(feature = "relay-only")]
        if self.menu_hop(s).await || self.move_in_place(s).await { return; }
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
    /// ---- t3native ---- the user picked another relay model or account (Agent ▸ Agent and Model, the phone, the `settings`
    /// tool): the covering thread itself moves ("we can use any provider that we have signed into
    /// T3 Code"), so its conversation goes on. The pick's harness is `routing::initial`'s first, from T3's live catalog
    /// (every provider instance T3 lists); a harness without thread ids (Codex, Grok, Antigravity) gets a binding and
    /// must make a Heimdall tool call before it acts, as at a launch. False when it cannot (no covering thread, no
    /// harness, T3 refused the move): the relay moves to a new thread as before.
    #[cfg(feature = "relay-only")]
    async fn move_in_place(&mut self, s: &State) -> bool {
        let (Phase::Covering, Some(thread)) = (s.phase, s.thread.clone()) else { return false };
        let options = self.em.options.lock().unwrap().clone();
        let Ok(catalog) = self.catalog_for(options.relay_account.as_deref(), true).await else { return false };
        let live = self.t3.quotas().await;
        let quotas = self.em.state.lock().unwrap().with_spent(live, agent::now_ms());
        let Some(h) = routing::initial(&catalog, &quotas, &options.order, options.relay_model.as_deref(), options.relay_account.as_deref()).into_iter().next() else { return false };
        crate::harness_autonomy::ensure_relay_entry(&self.em.data, &h.instance);
        if let Err(e) = self.t3.configure(&thread, &h).await { eprintln!("emergency: the relay could not move in place to {} ({}): {e:#}; a new thread takes over", h.name, h.model); return false; }
        let line = match self.bind_for(&thread, &h.instance) {
            Ok(line) => line.unwrap_or_default(),
            Err(e) => { eprintln!("emergency: {}; a new thread takes over", bounded(&e, 300)); return false; }
        };
        eprintln!("emergency: the relay moves in place to {} ({})", h.name, h.model);
        // night1130 relay-switch (bug note 2026-11-30T07-24-00 item 3): a move the engine still checks is superseded.
        t3::harness::moved_by_hand(&thread, agent::now_ms());
        self.side.drop_move(&thread);
        self.moved_by_hand(Route::from(&h));
        // ---- composer (bug note 2026-11-28T05-33-41) ---- T3 offers no call that moves its window's composer pick.
        eprintln!("emergency: T3's window may still show the relay's old model in its picker (a pick held in that window outlasts t3_thread_configure); the relay runs on {} ({})", h.name, h.model);
        self.side.cue(ui::HealthCue::Notice { part: ui::Part::Agent, label: rec::composer_may_lag(&Route::from(&h)) });
        self.em.set(|st| {
            st.asked = options.relay_model.clone(); st.asked_account = options.relay_account.clone();
            st.harness = Some(format!("{} ({})", h.name, h.model)); st.route = Some(Route::from(&h)); st.last_route = Some(Route::from(&h));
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
    /// The user picked a model in another app than the relay runs in (Agent ▸ Agent and Model, the phone, the `settings`
    /// tool): a new relay thread with a handover (`hop`). False when the pick stays in the same app (moved in place) or
    /// nothing is known of where the relay runs.
    #[cfg(feature = "relay-only")]
    async fn menu_hop(&mut self, s: &State) -> bool {
        let (Phase::Covering, Some(_), Some(from)) = (s.phase, s.thread.clone(), s.route.clone()) else { return false };
        let options = self.em.options.lock().unwrap().clone();
        let Ok(catalog) = self.catalog_for(options.relay_account.as_deref(), true).await else { return false };
        let live = self.t3.quotas().await;
        let quotas = self.em.state.lock().unwrap().with_spent(live, agent::now_ms());
        let Some(h) = routing::initial(&catalog, &quotas, &options.order, options.relay_model.as_deref(), options.relay_account.as_deref()).into_iter().next() else { return false };
        if t3::harness::same_app(&from.instance, &h.instance) { return false; }
        // What this choice asked for: an agent restart does not try it again.
        self.em.set(|st| { st.asked = options.relay_model.clone(); st.asked_account = options.relay_account.clone(); });
        let outage = self.em.outage();
        if let Some(o) = &outage { self.side.hopping(&o.thread, &Route::from(&h)); }
        let why = match &outage { Some(o) => o.down.why.clone(), None => format!("{} picked {} ({}) in Heimdall's Agent menu", agent::identity::user_start(), h.name, h.model) };
        if let Err(e) = self.hop(h.clone(), &why, true).await {
            eprintln!("emergency: {} ({}) did not take over in a new thread: {}", h.name, h.model, bounded(&e, 300));
            match outage {
                Some(_) => self.hop_failed(&Route::from(&h)),
                None => self.side.say(&format!("{} didn't take over; I stay on {}.", h.name, from.name)),
            }
        }
        true
    }
    /// The relay goes to `h`, in another app, in a new T3 thread: the thread it ran in is left as
    /// it is, so T3 never resumes that app's stale session there (on 30 Nov Antigravity resumed its own 9-day-old,
    /// 1,102-step session and took 96 s a step, ten times its fresh speed). The new thread gets Heimdall's whole brief
    /// and a handover: where it came from and why, what runs, and that his recent words are in its context; its first
    /// step is a check-in through Heimdall's tools (either route counts). Only once it has answered does it act: what
    /// nobody answered goes in, and the old thread hears nothing more (a dead account would start a run there). `Err`:
    /// it did not take over; the old thread is the relay again, with its tools.
    #[cfg(feature = "relay-only")]
    async fn hop(&mut self, h: Harness, why: &str, by_hand: bool) -> std::result::Result<(), String> {
        let s = self.em.state.lock().unwrap().clone();
        let old = s.thread.clone();
        // night1130 review 1130 #3: the outage it leaves (its account may be dead for everyone on it).
        let left = self.em.outage().map(|o| o.down);
        let label = format!("{} ({})", h.name, h.model);
        eprintln!("emergency: the relay goes to {label} in a new thread ({why})");
        // Pi's conversation mirrors the old thread up to now: the new thread's context holds all of it.
        mirror(&self.em, &*self.t3, &*self.side).await;
        self.handover = Some(handover_note(s.route.as_ref(), old.as_deref(), why, &self.side.context(em::CONTEXT_BYTES).2));
        let brief = self.brief();
        self.handover = None;
        // The old thread's binding (a relay on Codex, Grok or Antigravity) comes back if the new one does not take over.
        let binding = self.em.data.join(heimdall_emergency::binding::FILE);
        let saved_binding = std::fs::read(&binding).ok();
        self.issue("pending").await;
        crate::harness_autonomy::ensure_relay_entry(&self.em.data, &h.instance);
        let since = agent::now_ms();
        let title = if self.em.reason() == Reason::Chosen { title_relay() } else { title() };
        // ---- night1206 relay ---- the binding's token rides in the brief (no second message a slow model sees late).
        let ahead = self.bind_ahead(&h.instance);
        let (brief, issued) = match &ahead { Ok(Some(line)) => (format!("{brief}\n\n{line}"), true), _ => (brief, false) };
        let launched = match ahead {
            Err(e) => Err(e),
            Ok(_) => self.t3.launch(title, &brief, &h).await.map_err(|e| format!("T3 did not open the thread ({})", bounded(&format!("{e:#}"), 200))),
        };
        let attempt = match launched {
            Err(e) => Err((None, e)),
            Ok((thread, run)) => {
                self.em.set(|st| st.trying = Some((thread.clone(), label.clone())));
                if let (Some(server), Some(token)) = (&self.server, &self.token) {
                    if let Err(e) = em::write_connection(&self.em.data, &server.url, token, &thread) { eprintln!("emergency: CLI connection not written: {e:#}"); }
                }
                let bound = self.bound_ahead(&thread, issued);
                match bound {
                    Ok(()) => match self.answers(&thread, run.as_deref(), None, since).await { Ok(()) => Ok((thread, run)), Err(e) => Err((Some(thread), e)) },
                    Err(e) => Err((Some(thread), e)),
                }
            }
        };
        let (thread, run) = match attempt {
            Ok(t) => t,
            Err((made, e)) => {
                if let Some(t) = made { let _ = self.t3.archive(&t).await; }
                self.em.set(|st| st.trying = None);
                // The old thread is the relay again, with its tools and its binding.
                match &old {
                    Some(t) => self.issue(t).await,
                    None => self.revoke().await,
                }
                self.call_needed = None;
                let _ = match &saved_binding { Some(b) => std::fs::write(&binding, b), None => std::fs::remove_file(&binding).or(Ok(())) };
                return Err(e);
            }
        };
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
            st.learn_rules(&thread);
        });
        eprintln!("emergency: {label} took over in new thread {thread} ({})", if by_hand { "his pick" } else { "the countdown" });
        self.covering(thread, label, run, 0).await;
        Ok(())
    }
    // ---- end night1130 relay-switch ----
    // ---- downgrade (bug note 2026-11-14T17-22-39): T3 served the relay from another model ----
    /// A settled relay run's models: the first difference is said once and the relay moves to a new thread on the
    /// configured model, without the input that triggered it and with a note in its place; a second one soon after
    /// asks the user instead. Never retries, rephrases or splits the dropped request.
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
    fn brief(&self) -> String {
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
        let prompt = relay_prompt(&self.em.data, &self.em.cli);
        // A switch the user asked for: confirmed once by the thread that completes it (never by an emergency takeover).
        // Review 1111: only the start the switch's own choice causes (`Running::switch`), saying who made it.
        let switched = if s.reason == Reason::Chosen { self.switch.clone() } else { None };
        #[allow(unused_mut)]
        let mut text = em::Brief { reason: s.reason, cause: cause.as_ref(), since_ms: s.since_ms, cli: &self.em.cli, docs: &self.em.docs, prompt: &prompt, context: &file, tail: &tail, plan: &plan, switched: switched.as_ref().map(|(w, by)| (w.as_str(), *by)) }.text();
        // ---- night1130 relay-switch ---- a new thread after a move between apps hears why, and checks in first.
        #[cfg(feature = "relay-only")]
        if let Some(h) = &self.handover { text.push_str("\n\n"); text.push_str(h); }
        text
    }
    /// Whether a launched (or re-briefed) thread answers: its first CLI call, a new real assistant message, a run that
    /// completed, or a run still working after `ANSWER_WAIT`. A harness error fails it at once.
    async fn answers(&self, thread: &str, run: Option<&str>, before: Option<String>, since_ms: u64) -> std::result::Result<(), String> {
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
            let cap = self.em.first_turn_cap();
            loop {
                if self.em.last_call_ms.load(Ordering::Acquire) >= since_ms { return Ok(()); }
                if *self.stopping.borrow() { return Err("Heimdall's relay controller stopped while it waited".into()); }
                let working = match self.t3.outcome(thread, run, Duration::ZERO).await {
                    Ok(Run::Failed(e)) => return Err(e),
                    Ok(Run::Working) => true,
                    Ok(Run::Completed(_)) | Err(_) => false,
                };
                if self.em.last_call_ms.load(Ordering::Acquire) >= since_ms { return Ok(()); }
                let waited = began.elapsed();
                if working && waited >= cap {
                    let _ = self.t3.interrupt(thread).await;
                    return Err(format!("its first turn ran {} minutes with no Heimdall tool call: it was stopped as hung", cap.as_secs() / 60));
                }
                if !working && waited >= answer_wait { return Err("no Heimdall tool call came from it: its session did not bind to Heimdall's relay".into()); }
                tokio::time::sleep(ANSWER_POLL).await;
            }
        }
        loop {
            if self.em.last_call_ms.load(Ordering::Acquire) >= since_ms { return Ok(()); }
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
            Ok(token) => Ok(Some(format!("[Heimdall] This thread runs on {}, whose MCP sessions do not name their T3 thread.{}", t3::harness::name(instance), t3::harness::bind_line(&token)))),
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
        self.call_needed = None;
        if t3::harness::is_claude(instance) { heimdall_emergency::binding::clear(&self.em.data); return Ok(None); }
        self.call_needed = Some(heimdall_emergency::mcp::PENDING.to_owned());
        if t3::harness::names_thread(instance) { heimdall_emergency::binding::clear(&self.em.data); return Ok(None); }
        match heimdall_emergency::binding::issue(&self.em.data, heimdall_emergency::mcp::PENDING, instance, agent::now_ms()) {
            Ok(token) => Ok(Some(format!("[Heimdall] This thread runs on {}, whose MCP sessions do not name their T3 thread.{}", t3::harness::name(instance), t3::harness::bind_line(&token)))),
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
    /// Find a harness that answers: `list` when given (the user's pick, or the search order after a failure), else the last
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
            let brief = self.brief();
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
                    Ok(run) => { self.em.set(|s| { s.route = s.last_route.clone(); s.learn_rules(&thread); }); return self.covering(thread, harness, run, base).await; }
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
                // ---- night1206 relay ---- on Codex, Grok or OpenCode the binding's token rides in the brief itself.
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
                        self.em.set(|s| { s.route = Some(Route::from(&h)); s.learn_rules(&thread); });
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
        // shown with Speaking off); in emergency mode the relay's own first reply tells the user what broke and that it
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
        // A switch that worked is over: the replacement runs normally, background work included.
        if s.reason == Reason::Emergency || s.original.is_some() { self.side.pause_background(None); }
        self.em.set(|s| { s.failed = None; s.waiting = false; });
        // Its answer to the first message is a reply like any other (emergency: the one short message to the user).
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
        let n = items.len();
        #[cfg(feature = "relay-only")]
        let before: std::collections::HashMap<String, String> = items.iter().map(|r| (r.id.clone(), r.text.clone())).collect();
        let folded = fold_held(items, &arrived, &down);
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
            // would abort it, the user's one exception); otherwise they steer into a live run like any input.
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
    /// One held input as a message in the relay thread; images go to private files it can open. The user's words animate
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
        // ---- t3native ---- while the installed Heimdall listens, Heimdall T3 wakes its agent for nothing but the user's own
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
        // Merged review B2: what the relay wrote and was not said follows the input, as the skipped-speech notes do.
        for note in &unsaid { body.push_str(&format!("\n\n{note}")); }
        let now_tools = tool_digests();
        let note = tools_note(&self.em.state.lock().unwrap().tools, &now_tools);
        // The rules travel once, in front of the first input (never a Stop, which interrupts, and never a queued
        // message, which a later steer would overtake): the envelope changes only for what follows a send that worked.
        let update = if knows_rules || queued || r.kind == "stop" { None } else { rules_note(&relay_prompt(&self.em.data, &self.em.cli)) };
        #[cfg(feature = "relay-only")]
        let mark = self.down_mark(&r);
        #[cfg(not(feature = "relay-only"))]
        let mark: Option<String> = None;
        let prefix: String = [&update, &note, &mark].into_iter().flatten().map(|p| format!("{p}\n\n")).collect();
        let mut suffix = String::new();
        if !r.images.is_empty() {
            let dir = self.em.data.join(em::DIR).join("images");
            for (n, image) in r.images.iter().enumerate() {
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
                if update.is_some() { self.em.set(|s| s.learn_rules(&thread)); }
                if !unsaid.is_empty() { self.em.set(|s| s.unsaid.retain(|(to, n)| to != &thread || !unsaid.contains(n))); }
                // Bug note 2026-10-27 19:48: the send arrow never showed for words relayed instead of sent to Pi.
                if matches!(r.kind.as_str(), "wake" | "typed" | "answer") { self.side.sent(); }
                // Latency map (lab/latency): the user's words reached the relay's thread; its run is his request's turn.
                let voice = r.kind == "wake";
                if voice && !cfg!(test) { crate::latency::relay_sent(); }
                if r.kind != "stop" {
                    // night1110 phone-core: the run the phone turn's words went into (a steer joins a running one).
                    crate::remote::relay_input_run(&r.id, run.as_deref());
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
    /// relay turn on 3 Dec) is promoted into that run as a steer as soon as it runs (the user, 18:52: "literally forcing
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
    /// was about (so it can ask the user again), and the queue goes on.
    fn give_up(&mut self, r: Relayed, why: &str) {
        self.sends.forget(&r.id);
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
    /// `voice`: the input is the user's spoken words, so the run's end closes his request's latency line.
    fn follow(&self, thread: String, run: Option<String>, input: Option<String>, voice: bool) { self.follow_turn(thread, run, input, voice, None) }
    /// `follow`, with the T3 message id of the input when known: the turn that holds it decides when the input is
    /// answered and what is said (relay turns, bug notes 2026-11-21T19-15-58 and 2026-11-21T20-24-03).
    fn follow_turn(&self, thread: String, run: Option<String>, input: Option<String>, voice: bool, message: Option<String>) {
        let (em, t3, side) = (self.em.clone(), self.t3.clone(), self.side.clone());
        let generation = em.generation.load(Ordering::Acquire);
        if let Some(m) = &message {
            let mut sent = em.sent.lock().unwrap();
            sent.push((thread.clone(), m.clone()));
            let over = sent.len().saturating_sub(SENT_KEEP);
            sent.drain(..over);
        }
        if em.runs.fetch_add(1, Ordering::AcqRel) == 0 { side.working(true); }
        tokio::spawn(async move {
            let began = agent::now_ms();
            let slice = TURN_SLICE;
            let current = || em.generation.load(Ordering::Acquire) == generation;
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
                        Some(h) if !settled || run.as_deref() != Some(h.as_str()) => t3.running(&thread, h).await,
                        _ => false,
                    };
                    let waits = still || match t3.turn(&thread, m).await {
                        Ok(Some(t)) => {
                            unread_since = None;
                            holder = Some(t.run.clone());
                            // The engine's move finds the input by the run that holds it (`moved_in_place`).
                            #[cfg(feature = "relay-only")]
                            if let Some(id) = &input {
                                let mut tags = em.open_runs.lock().unwrap();
                                if tags.get(id) == Some(&holds) { tags.insert(id.clone(), holder.clone()); holds = holder.clone(); }
                            }
                            #[cfg(not(feature = "relay-only"))]
                            { holds = holder.clone(); }
                            let waits = !t.ended;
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
                        if matches!(outcome, Ok(Run::Working)) { mirror(&em, &*t3, &*side).await; }
                        if polled.elapsed() < slice / 2 { tokio::time::sleep(TURN_POLL).await; }
                        continue;
                    }
                }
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
                        // A long run is mirrored as it goes.
                        mirror(&em, &*t3, &*side).await;
                        // A fake (or a T3 that answers at once) never spins.
                        if polled.elapsed() < slice / 2 { tokio::time::sleep(TURN_POLL).await; }
                    }
                    Ok(Run::Completed(reply)) if current() => {
                        let key = turn_run.clone().unwrap_or_else(|| reply.clone().unwrap_or_default());
                        let acting = matches!(em.phase(), Phase::Covering) && em.state.lock().unwrap().thread.as_deref() == Some(thread.as_str());
                        // ---- downgrade (bug note 2026-11-14T17-22-39): which model T3 ran this run on ----
                        if let (true, Some(r)) = (acting, turn_run.as_deref()) {
                            if let Some((asked, served)) = t3.served(&thread, r).await {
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
                        let mine = !account_failed && !claimed(&holds) && input.as_ref().is_none_or(|id| { let mut open = em.open.lock().unwrap(); let n = open.len(); open.retain(|r| &r.id != id); open.len() < n });
                        if voice && mine && acting && !cfg!(test) { crate::latency::relay_completed(); }
                        if acting && mine {
                            // Relay turns: each reply is said once, whichever input's follower, and whichever way of
                            // reading, gets to it first; a sentence an earlier reply of the turn said is not repeated.
                            let written: Vec<&str> = match &turn {
                                Some(t) => t.replies.iter().map(|(_, x)| x.as_str()).collect(),
                                None => reply.as_deref().map(agent::reply::answer).into_iter().collect(),
                            };
                            let written: Vec<&str> = written.into_iter().filter(|x| !agent::reply::is_silent(x) && !em::harness_error_reply(x)).collect();
                            let say = {
                                let mut seen = em.replied.lock().unwrap();
                                let mut earlier: Vec<String> = vec![];
                                let mut fresh: Vec<String> = vec![];
                                for x in &written {
                                    if first_said(&mut seen, &thread, turn_run.as_deref(), x) { fresh.extend(not_repeated(x, &earlier)); }
                                    earlier.push(x.to_string());
                                }
                                let settled = format!("settled:{thread}:{key}");
                                if !fresh.is_empty() { seen.insert(settled); Some(fresh.join("\n\n")) }
                                // Nothing written for him (NO_REPLY, or `speak` was the last act), or all of it went out
                                // before a `speak` (re-review R4): the turn still settles once, quietly, so its `speak`
                                // lines stay with it (merged review S4).
                                else {
                                    let nothing_left = written.is_empty() || seen.contains(&format!("early:{thread}:{key}"));
                                    (nothing_left && seen.insert(settled)).then(|| agent::reply::SILENT.to_owned())
                                }
                            };
                            // The reply names the phone turn only when it answers the turn's delivery.
                            if say.is_some() { crate::remote::relay_reply_begins(input.as_deref(), run.as_deref()); }
                            if let Some(text) = &say { side.reply(text); }
                            // night1110 phone-core: also when this run's reply went out under another input it took in, or
                            // there was none: a phone turn whose words were among them is answered and ends (bug note
                            // 2026-11-09T07-09-41).
                            crate::remote::relay_reply_said(input.as_deref(), run.as_deref());
                        }
                        // Relay turns: a steered turn's working text that was never said; the relay hears so once, with
                        // its next relayed input (`Running::deliver`; merged review B2), so it never takes it as heard
                        // (bug note 2026-11-21T20-24-03).
                        if let (Some(t), true) = (&turn, acting && mine && !account_failed) {
                            if t.inputs > 1 {
                                // Short narration ("Checking the log.") is no answer and is left out.
                                for (p, x) in t.before_tools.iter().filter(|(_, x)| x.chars().count() >= UNSAID_MIN && !agent::reply::is_silent(x) && !em::harness_error_reply(x)) {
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
                        mirror(&em, &*t3, &*side).await;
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
                if let Some(id) = input.as_ref().filter(|_| !account_failed) { em.open.lock().unwrap().retain(|r| &r.id != id); }
                // ---- t3native ---- left open for the run Heimdall T3's harness engine starts in place (`moved_in_place`).
                #[cfg(feature = "relay-only")]
                if let Some(id) = input.as_ref().filter(|_| account_failed) { em.strand(id); let _ = em.tx.lock().unwrap().send(Msg::Stranded); }
            }
            if current() {
                if em.runs.fetch_sub(1, Ordering::AcqRel) == 1 { side.working(false); let _ = em.tx.lock().unwrap().send(Msg::Idle); }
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
        // Relays skipped by the user's setting (`Settings::relay_skip`): only the local model and the wait.
        let skip = self.em.options.lock().unwrap().skip_relay && s.reason == Reason::Emergency;
        let order = if skip { vec![] } else { routing::failover(&catalog, &quotas, &failed, &order_setting, true) };
        let original = s.original.clone().unwrap_or_else(|| s.host());
        let back = match &original { Original::Relay(r) => s.spent_until(&r.instance, now).or(quotas.get(&r.instance).and_then(|q| q.back_ms())), Original::Pi { .. } => reset_of(&s) };
        let local = self.side.local_engine();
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
    /// The user answered a card.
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
        let stranded = std::mem::take(&mut *self.em.stranded.lock().unwrap());
        let input = {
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
            newest
        };
        eprintln!("emergency: the harness engine continued the relay in place on {name} ({model}); following its run");
        self.follow(thread, run, input, false);
    }
    /// The relay's own account failed (its quota, a rejected sign-in): it stops, what it had not finished waits for
    /// the next one, and the recovery card offers what can take over. The original is what the user had when this chain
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
        let outcome = match self.t3.send(&r.thread, &note).await {
            Ok(run) => {
                // T3 took it: the refused sends no longer run in a row (review).
                self.em.set(|s| if let Some(x) = s.resume.as_mut() { x.send_errors = 0; });
                match self.answers(&r.thread, run.as_deref(), before, since).await {
                Ok(()) => {
                    eprintln!("emergency: the relay carries on in its thread {} on {}", r.thread, r.harness);
                    self.em.set(|s| { s.resume = None; s.route = r.route.clone().or_else(|| s.route.clone()); s.failed = None; s.waiting = false; });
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
    /// The user waited for his relay account and it reads usable: the stopped thread carries on; still failing, the wait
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
    /// A new relay thread because the stopped one cannot continue: logged and said, with why.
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
    /// works: the user is asked, once, when no relay run is working (never interrupting live work).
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
                // night1114 relay: the user waits for this relay account: checked again within the backoff.
                let waited = s.phase == Phase::NoCover && s.waiting && matches!(original, Original::Relay(_));
                s.next_probe_ms = back.filter(|b| *b > now).map_or_else(|| if waited { now + wait_backoff(s.failed_probes) } else { em::next_probe_ms(&c, s.failed_probes, now) }, |b| b + 60_000);
            });
            eprintln!("emergency: {} does not work yet; next check at {}", original.label(), em::clock(s.next_probe_ms));
            return;
        }
        if s.phase == Phase::NoCover {
            // The user chose to wait for this account: it takes over now.
            if let Original::Relay(r) = &original {
                // night1114 relay: the stopped thread carries on when it can; its run is the test of the account.
                return self.waited_back(r.clone()).await;
            }
            return;
        }
        self.ask_return().await;
    }
    /// Asks the user once, by voice and with a card, whether to go back to the original; later while a relay run works.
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
    /// The user stays on the replacement: it becomes his relay setting, and he is not asked again.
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
                    // Asked, never switched (30 Oct 01:2x): the local stand-in lasts until the user answers. His Yes picks the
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
        // A relay covers after a switch: the original is checked, and the user asked when it works (never switched to).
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
        let _ = std::fs::remove_dir_all(self.em.data.join(em::DIR).join("images"));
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
        // `end`, which record and answer and deliver nothing to the user.
        if let Some(thread) = &thread {
            self.issue_scoped(thread, Allow::Only(&[]), Arc::new(agent::delivery::DeliveryGate::new(true))).await;
            self.grace_until = Some(agent::now_ms() + END_GRACE_MS);
        }
        self.pending.clear();
        self.relaunch_ms = None;
        self.close_cards();
        self.em.set(|s| { s.original = None; s.failed = None; s.waiting = false; s.resume = None; });
        // Relay mode is the user's setting: Agent back on starts it again (the supervisor's `choose`).
        self.em.set(|s| { s.phase = Phase::Off; s.reason = Reason::Emergency; s.mirrored = None; if let (Some(t), Some(h)) = (s.thread.take(), s.harness.take()) { s.last_thread = Some((t, h, agent::now_ms())); s.last_route = s.route.clone(); } s.route = None; s.did.clear(); s.cause = None; });
        let _ = std::fs::remove_dir_all(self.em.data.join(em::DIR).join("images"));
        self.forget_context();
        // The Bridge may have been held again meanwhile (Agent back on before this ran): it must not stay deaf.
        self.side.release(None);
        self.side.pause_background(None);
        self.side.indicator(ui::RelayIndicator::Off);
        eprintln!("emergency: off ({why})");
    }
    /// A new token and scoped server for `thread` with every main tool; the old ones die first.
    async fn issue(&mut self, thread: &str) { self.issue_scoped(thread, Allow::All, self.gate.clone()).await }
    /// `issue` with these host tools (none: only `status` and `end`), gated by `gate`.
    async fn issue_scoped(&mut self, thread: &str, allow: Allow, gate: Arc<agent::delivery::DeliveryGate>) {
        self.revoke().await;
        let token = em::new_token();
        let own = Arc::new(Own { em: self.em.clone(), t3: self.t3.clone(), side: self.side.clone() });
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
        if self.em.runs.swap(0, Ordering::AcqRel) > 0 { self.side.working(false); }
    }
    /// The takeover's context file goes with the relay (it quotes the user).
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
/// The head of the rules update. It begins as the tools note does, so the mirror knows it as Heimdall's own.
const RULES_NOTE: &str = "[Heimdall was updated] Your standing rules changed.";
/// The prompt's sections that state what the relay's messages no longer repeat, and how a reply is said.
const RULE_SECTIONS: &[&str] = &["Your replies", "Each message", "Messages that wake you", "Your reply", "Talking while you work"];
/// The paragraph that says what a finished task's notice no longer says.
const RULE_CLOSING: &str = "Only live work stays in T3";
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
        let line = chosen_status(true, "09:12", "User", "claudeAgent", "th-1", "");
        for text in [status, end, line.as_str(), T3_NO_END] {
            assert!(!text.contains("switches back") && !text.contains("checks his agent"), "{text}");
        }
        assert!(line.contains("no built-in agent") && line.contains("th-1"), "{line}");
        assert!(T3_NO_END.contains("no built-in agent"));
        assert!(chosen_status(false, "09:12", "User", "claudeAgent", "th-1", "").contains("until he switches back"), "the personal edition's line is unchanged");
    }
}
// ---- end t3native ----

/// The relay agent's own tools and the record of everything it does.
struct Own { em: Arc<Emergency>, t3: Arc<dyn CoverT3>, side: Arc<dyn Side> }
#[async_trait]
impl ScopedTools for Own {
    fn definitions(&self) -> Vec<Value> {
        own_definitions(crate::edition::RELAY_ONLY)
    }
    async fn call(&self, name: &str, args: &Value, _: &agent::delivery::DeliveryPermit) -> Option<Result<String>> {
        self.em.last_call_ms.store(agent::now_ms(), Ordering::Release);
        // Asked before the host plays the line (`ScopedTools::call` comes first).
        if matches!(name, "speak" | "ask") {
            let line = args["text"].as_str().or_else(|| args["question"].as_str()).unwrap_or("");
            if tokio::time::timeout(EARLY_WAIT, answers_before_speech(&self.em, &*self.t3, &*self.side, line)).await.is_err() {
                eprintln!("emergency: the relay's earlier answer not read in time; its line goes first");
            }
        }
        match name {
            "emergency_status" => {
                let s = self.em.state.lock().unwrap().clone();
                if s.phase == Phase::Off { return Some(Ok("The relay is over; nothing to cover. Call `emergency_end` with your summary if you have not.".into())); }
                let (thread, harness) = match (&s.thread, &s.harness, &s.trying) {
                    (Some(t), Some(h), _) => (t.clone(), h.clone()),
                    (_, _, Some((t, h))) => (t.clone(), h.clone()),
                    _ => ("?".into(), "?".into()),
                };
                // MCP rebuild (20 Nov): which client (harness) the thread connected with, as its proxy recorded it.
                let client = heimdall_emergency::mcp::client_line(&self.em.data).map(|l| format!(" {l}")).unwrap_or_default();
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
    fn tool_log(&self) -> Option<std::path::PathBuf> { Some(agent::tool_log::path(&self.em.data)) }
    fn record(&self, name: &str, args: &Value, result: &std::result::Result<String, String>) {
        self.em.last_call_ms.store(agent::now_ms(), Ordering::Release);
        // ---- night1130 relay-switch ---- a check-in after a switch is seen at once (bug note 2026-11-30T07-24-00 item 4).
        #[cfg(feature = "relay-only")]
        crate::harness_t3n::tool_answered();
        if matches!(name, "emergency_status" | "emergency_end") { return; }
        self.side.tool_call(name, args, result);
        let what = describe(name, args);
        let outcome = match result { Ok(t) => bounded(t, 200), Err(e) => format!("failed: {}", bounded(e, 200)) };
        self.em.set(|s| { if s.did.len() < 50 { s.did.push(format!("{what} → {outcome}")); } });
        self.side.record(&format!("{}{}", agent::notice::EMERGENCY_COVER, uuid::Uuid::new_v4()), &agent::identity::names_only(&format!("[Relay agent] {what} → {outcome}"), &agent::identity::current()));
    }
}
/// (total context continuity, no hand-off summaries): Pi's session mirrors the relay thread.
/// Every message in it goes in whole; each action the relay took becomes one plain line with its result, never a
/// replayed tool call (the tool sets differ). Heimdall's own tools reach Pi live as `[Relay agent] …` lines (`Own`), so
/// their CLI commands are left out here; the relayed inputs are in Pi's session already (held), and the takeover's
/// first message is Pi's own context. Idempotent: each entry's id is its thread and position, and the position kept
/// in the state survives a restart.
async fn mirror(em: &Arc<Emergency>, t3: &dyn CoverT3, side: &dyn Side) {
    let _one = em.mirroring.lock().await;
    let Some((thread, after)) = em.state.lock().unwrap().mirrored.clone() else { return };
    let items = match t3.activity(&thread, after).await {
        Ok(items) => items,
        Err(e) => { eprintln!("emergency: the relay thread was not mirrored this time: {e:#}"); return }
    };
    let names = agent::identity::current();
    let texts: Vec<Option<String>> = items.iter().map(|item| mirror_text(item, &em.cli).map(|t| agent::identity::names_only(&t, &names))).collect();
    // Bug note 2026-11-08T02-03-47: a pass carries the newest items up to the budget; the older ones are named once.
    let from = bounded_from(&texts, side.mirror_budget());
    if from > 0 {
        let left: Vec<u64> = items[..from].iter().zip(&texts).filter(|(_, t)| t.is_some()).map(|(i, _)| i.position).collect();
        if let (Some(first), Some(last)) = (left.first(), left.last()) {
            side.record(&format!("{}mirror:{}:{first}-{last}:left-out", agent::notice::EMERGENCY_COVER, safe(&thread)),
                &format!("[Relay agent: {} earlier items of its conversation are left out here so your context stays within its budget; they are in T3 thread {thread} (t3_thread_read)]", left.len()));
        }
    }
    for (n, (item, text)) in items.into_iter().zip(texts).enumerate() {
        if let Some(text) = text.filter(|_| n >= from) {
            let parts = split_whole(&text, MIRROR_PART);
            let n = parts.len();
            for (i, part) in parts.into_iter().enumerate() {
                let part = if n > 1 { format!("{part}\n[part {} of {n}]", i + 1) } else { part };
                side.record(&format!("{}mirror:{}:{}:{i}", agent::notice::EMERGENCY_COVER, safe(&thread), item.position), &part);
            }
        }
        em.set(|s| if s.mirrored.as_ref().is_some_and(|(t, _)| t == &thread) { s.mirrored = Some((thread.clone(), item.position)); });
    }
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
/// What one thread item becomes in Pi's session, `None` when it is already there or no message or action.
fn mirror_text(item: &Item, cli: &str) -> Option<String> {
    let text = item.text.trim();
    let bin = cli.split_whitespace().next().unwrap_or("heimdall-emergency").rsplit('/').next().unwrap_or("heimdall-emergency");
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
/// (the same as the network's, `network::HELD_KIND`: the user's own input, which wakes even while quiet).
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
/// The user's own input (his words, typing, a card answer, Stop), as against notices, results and wakes.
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
/// other input waits; then it goes behind that input, once, so one stuck item never holds the rest. The user's own input
/// never goes behind his later input, so his words always arrive in the order he gave them. True when it went behind
/// other input, which is tried next without waiting. Each input goes behind at most once per pass unless it is a
/// notice held while Heimdall T3 stays quiet, and that only while input that wakes it waits: a pass always ends.
pub(crate) fn requeue_into(pending: &mut VecDeque<Relayed>, r: Relayed, sends: &mut SendLedger) -> bool {
    // ---- t3native ---- a notice waiting while Heimdall T3 stays quiet never holds the user's own input behind it (F07).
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
/// What an input was about, for the notice that it could not be delivered: its newest lines (the user's request is last),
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
/// up to `RELAY_HEAD_KEEP`) stay, then a marker, then as many of the newest lines as fit, so the user's latest words and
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
/// ---- t3native ---- The note into a relay thread moved in place by the user's pick: its next turns run on `name (model)`;
/// `bind` is the binding's words for a harness without thread ids (empty on Claude).
#[cfg(feature = "relay-only")]
pub(crate) fn moved_here(name: &str, model: &str, bind: &str) -> String {
    format!("[Heimdall] {{user}} moved this thread to {name} ({model}); it stays his agent and keeps its whole conversation.{bind} Then call Heimdall's islands_list tool once: a read-only check that Heimdall's tools answer you, and carry on.")
}
// ---- night1130 relay-switch (bug note 2026-11-30T07-36-39) ----
/// The handover a new relay thread gets after a move between apps:, "give them some information as
/// how it was and some old transcript and stuff like that — current state and previous harness and then current
/// state". `tasks`: the T3 work Heimdall follows, in lines.
#[cfg(feature = "relay-only")]
pub(crate) fn handover_note(from: Option<&Route>, old: Option<&str>, why: &str, tasks: &str) -> String {
    let user = agent::identity::user_start();
    let from = from.map_or_else(|| "another app".to_owned(), |r| r.label());
    let old = old.map_or_else(String::new, |t| format!(" in T3 thread {t}, which holds the earlier conversation (t3_thread_read; read it only when you need something older than your context)"));
    let tasks = if tasks.trim().is_empty() { "nothing Heimdall follows".to_owned() } else { bounded(tasks.trim(), 1_500) };
    format!("## Handover\n\nUntil now you ran on {from}{old}. Heimdall moved you to this new thread because {why}; a new thread, so this app starts a fresh session. Running now: {tasks}. {user}'s recent words are in the conversation above; what he said while the agent was down follows as messages, each marked with its time.\n\nYour first step, before any other tool, command or diagnosis: call Heimdall's islands_list tool once (as an MCP tool; through Heimdall's CLI only if you have no MCP tools). That check-in tells Heimdall you took over.")
}
// ---- end night1130 relay-switch ----
pub(crate) const SWITCHED_MODEL: &str = "{user} switched the relay to another model. Stop acting for him now; his tools stop working for you.";
/// Bug note 2026-11-14T17-22-39: the old thread's last message when T3 ran it on another model than configured.
pub(crate) const DOWNGRADED: &str = "Your provider ran this thread on another model than the configured one, so Heimdall continues in a new thread. Stop acting for {user} now; his tools stop working for you.";
pub(crate) const WENT_BACK: &str = "{user} went back to his original account. Stop acting for him now; his tools stop working for you.";
pub(crate) const WRAP_UP: &str = "Heimdall's agent answers again. Wrap up: stop acting for him and don't speak to {user} again. His tools stop working for you now.";

/// A message for the relay thread in the edition's wording, as the built-in agent gets its own (`agent::identity::for_agent`):
/// The user's words byte for byte; a renamed user, or the public edition, by their name or "the user".
pub(crate) fn relay_worded(message: &str, names: &agent::identity::Names) -> String { agent::identity::for_agent(message, names) }

/// The production T3: the app's own outside-client connection (crates/t3).
pub struct T3Cover(pub Arc<t3::Client>);
#[async_trait]
impl CoverT3 for T3Cover {
    async fn catalog(&self) -> Result<Value> { crate::custom_opencode::capabilities(&self.0).await }
    #[cfg(feature = "relay-only")]
    async fn configure(&self, thread: &str, h: &Harness) -> Result<()> {
        self.0.call("t3_thread_configure", json!({"threadId":thread,"modelSelection":{"instanceId":h.instance,"model":h.model}})).await.map(|_| ())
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
        let r = self.0.call_deadline("t3_thread_wait", json!({"threadId":thread,"runId":run,"timeoutMs":wait.as_millis() as u64}), wait + Duration::from_secs(15)).await?;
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
        let send = |mode: &str| self.0.call("t3_thread_send", json!({"threadId":thread,"message":message,"mode":mode,"clientRequestId":uuid::Uuid::new_v4().to_string()}));
        let mut fell_back = queued;
        let r = if queued { send("queue").await } else {
            match send("auto").await {
                // Live smoke 27 Oct: right after the user's Stop interrupted it, a run "is stopping and cannot be steered";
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
    async fn running(&self, thread: &str, run: &str) -> bool {
        // Unreadable is "not running": the timeline is read then, which retries.
        let Ok(head) = self.0.call("t3_thread_read", json!({"threadId":thread,"limit":1,"maxCharsPerItem":1,"runLimit":TURN_RUNS})).await else { return false };
        head["recentRuns"].as_array().is_some_and(|runs| runs.iter().any(|r| r["runId"] == run && r["status"] == "running"))
    }
    // ---- end relay turns ----
    async fn served(&self, thread: &str, run: &str) -> Option<(String, String)> {
        let r = self.0.call("t3_thread_read", json!({"threadId":thread,"limit":1,"maxCharsPerItem":1,"runLimit":5})).await.ok()?;
        agent::downgrade::served_of(&r, run)
    }
    async fn latest_reply(&self, thread: &str) -> Result<Option<String>> {
        let head = self.0.call("t3_thread_read", json!({"threadId":thread,"limit":1})).await?;
        let count = head["thread"]["itemCount"].as_u64().unwrap_or(0);
        let page = self.0.call("t3_thread_read", json!({"threadId":thread,"view":"messages","afterPosition":count.saturating_sub(8),"limit":20,"maxCharsPerItem":4000})).await?;
        Ok(page["items"].as_array().into_iter().flatten().rev().find(|i| i["type"] == "assistant_message").and_then(|i| i["text"].as_str()).map(str::to_owned))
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
/// The user's Stop, while it is fresh (an old one replayed after a restart only goes in as words).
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
        Ok(match at { At::Message(m) => turn_of(&items, runs, m), At::Run(r) => turn_in(&items, runs, r) })
    }
    /// `run`'s own last reply, among the timeline's last `REPLY_ITEMS`.
    async fn reply_of(&self, thread: &str, run: &str) -> Result<Option<String>> {
        let head = self.0.call("t3_thread_read", json!({"threadId":thread,"limit":1})).await?;
        let count = head["thread"]["itemCount"].as_u64().unwrap_or(0);
        let items = items_from(count.saturating_sub(REPLY_ITEMS), u64::MAX, &|after, limit| self.turn_page(thread, after, limit)).await?;
        Ok(last_reply(&items, run))
    }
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
        let args = json!({"projectId":project,"title":title,"message":message,"modelSelection":{"instanceId":h.instance,"model":h.model},"runtimeMode":mode,"workspaceStrategy":{"type":"root"}});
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
/// all Heimdall read). Only a failed run carries it: an interrupted one (the user's Stop) stays "run interrupted", which is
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
        if let Some(t) = self.tools.upgrade() { t.emergency_ui(ui::UiUpdate::AgentRelay(state)); }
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
    fn reply(&self, text: &str) {
        if let Some(t) = self.tools.upgrade() { if let Err(e) = t.agent_final_answer(text, "stop") { eprintln!("emergency: the relay's reply not passed on: {e:#}"); } }
    }
    fn unsaid(&self, note: &str) {
        if let Some(t) = self.tools.upgrade() { if let Err(e) = t.context_note(RELAY_UNSAID, note.to_owned()) { eprintln!("emergency: the relay's unsaid text not noted: {e:#}"); } }
    }
    fn tool_call(&self, name: &str, args: &Value, result: &std::result::Result<String, String>) {
        crate::chat_history::relay_call(name, args, result, agent::now_ms());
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
            // Messages whole; each of Heimdall's tool actions one line with its result (the user, 20:45: never a replayed call).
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
    // The user's typed words carry the delivery's "[Heimdall typed message]" line: the words alone.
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
