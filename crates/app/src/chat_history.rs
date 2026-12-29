//! The conversation the pulled-down notch shows ("literally a chat conversation between you and
//! me … not the actual context"), built from what Heimdall already stores, never a store of its own:
//!
//! - Toby's words: the archive's `utterances` rows from his microphones (`source_id` `mic:…`, and the phone's live
//!   microphone `phone:…` since point 9; speaker Toby) that the
//!   decider sent (`decision.outcome` `send`; a `wait` just before one joins it), and his typed messages
//!   (`[Heimdall typed message]` in the agent's session file). Other speakers, app audio and his talk with other
//!   people never appear.
//! - Heimdall: each finished reply (a session-file assistant message that stopped on its own, not the silent reply)
//!   and each `speak` line; marked when Toby talked over it (`unheard-speech:cut:` notes), when it never reached him
//!   (`skipped-reply:` / `unheard-speech:skipped:` notes, a `speak` shown silently, or a live withdrawal).
//! - Actions: `delegate_task` started and its `terminal:` notice; an `ask` card and the option Toby clicked (its
//!   `ask-…` notice) or the answer `ask_close` recorded; an `island_notice` with a detail (kept by id for pulling
//!   out).
//!
//! - Relay mode (docs/claude-relay.md, bug note 2026-10-28T19-12-56): Toby's typed messages and voice wakes are held
//!   context (`emergency::HELD`) and the relay agent's messages and `speak` lines are mirrored context
//!   (`[Relay agent] …`), never user or assistant messages; both are read as turns. A voice wake the decider's model
//!   judged not for Heimdall, forced only by a trigger, that the relay left without a word or action until Toby's
//!   next words a minute or more later, is not his turn.
//! - The relay's tool calls, live (bug note 30 Oct 03:00: the pull-down showed nothing while the relay worked): T3
//!   reports no tool events, but every Heimdall tool call the relay makes passes through `emergency::Own`, which hands
//!   it here (`relay_call`) with its name, arguments and result. The reader takes it as Pi's own call and result, so it
//!   makes the same rows a Pi turn's call makes, as soon as it happens; the `said to` record that reaches the session
//!   file later through the outbox does not add the line again.
//!
//! The session file (`agent/active-session.json`) is one file across restarts, so "today" is read from it from local
//! midnight; it is tailed by size afterwards. `start` runs the reader on its own thread and sends the conversation
//! whole (`UiUpdate::Chat`) whenever it changes.
//!
//! One chat with the phone (point 9, Toby 13 Nov 14:20: "you should sync the control command H … with the chat in the
//! application"): the same rows go to the phone (docs/personal/remote.md, "One chat with the Mac"). Toby's lines on the phone's
//! live microphone (`phone:` sources) are his words too. Each row has a stable id (`ChatRow`): `u<session>:<id>` for
//! spoken words (the utterance the decider sent: a `wait` joined in front keeps it), `s<ms>.<hash>` for a session-file
//! row (the entry's time and a hash of its kind and first 64 characters, so its place among other rows never changes
//! it; `-2`, `-3` only for true duplicates; later marks never change it), `t<echo>` for a typed message, kept when the
//! session file's copy takes its place. Toby's rows' `via` is decided once per id and kept; the phone-typed marks are
//! kept for the day in `<data>/chat-phone-typed.json`, so a restart keeps them. The reader diffs by id and publishes
//! `chat {day, rows, older?}` (a new day, and the first look; at most `remote::CHAT_BYTES`), `chat_upsert {row}` and
//! `chat_remove {id}` on the phone endpoint's hub; a row that only rolled out of the `MAX_ROWS` window is not
//! removed.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde_json::Value;
use ui::agent_notice::Detail;
use ui::chat::{ActionKind, ChatEntry, ChatKind, Heard, NoteShape};

/// The most rows sent to the island (the oldest of today go first).
pub const MAX_ROWS: usize = 400;
/// How often the reader looks at the session file's size (a stat; nothing is read while it does not grow). Heimdall T3:
/// how often it looks at the journal's change token (an atomic load); a conversation line wakes it at once.
const POLL: Duration = Duration::from_millis(1500);
/// ---- chat1214 ---- Heimdall T3's record keys (`crate::record`, the journal's hooks and T3 capture): a T3 thread's item
/// as captured, and a notice Heimdall's outbox kept (`hd:notice:<id>`).
const RECORD_T3: &str = "t3:";
const RECORD_NOTICE: &str = "hd:notice:";
/// A `wait` utterance this close before Toby's sent one is the start of the same request.
const WAIT_JOIN_MS: u64 = 30_000;
/// A held wake the relay answered nothing for this long, until Toby's next words, was not taken as his turn.
const UNANSWERED_MS: u64 = 60_000;
/// How long after a relay `speak` shown live its outbox record may reach the session file and still be that line.
const RELAY_RECORD_MS: u64 = 15 * 60_000;

/// A tool call waiting for its result (the result carries the id the call was given).
#[derive(Clone, Debug)]
enum Call {
    Notice { title: String, detail: Detail, at_ms: u64 },
    Ask { question: String, at_ms: u64 },
    Delegate { title: String, at_ms: u64 },
    /// `call`: the call's identity (`speak_call` for the relay's, `pi:<tool call id>` for Pi's): one row per call. None:
    /// a relay call made before calls were named, matched by its words as before.
    Speak { text: String, at_ms: u64, call: Option<String> },
    AskClose { id: String, answer: String },
}

/// The conversation as read so far.
#[derive(Default)]
pub struct History {
    /// Rows from the session file, in its order.
    pi: Vec<ChatEntry>,
    /// Toby's spoken words, by time.
    voice: Vec<ChatEntry>,
    calls: HashMap<String, Call>,
    /// Each `ask` row's place in `pi`, by request id.
    asks: HashMap<String, usize>,
    /// Each started task's place in `pi`, by its title.
    tasks: HashMap<String, usize>,
    /// Notices with a detail, by id: what pulling one out keeps.
    notes: HashMap<String, (String, Detail)>,
    /// Where the agent's current run began in `pi` (its last user-role entry): a reply repeating a `speak` line of
    /// the same run shows once.
    run_start: usize,
    /// The last entry's time, and the held voice wake the relay has not acted on yet (the entry before it, its time).
    last_ms: u64,
    held_wake: Option<(u64, u64)>,
    /// Held voice wakes the relay left unanswered (`UNANSWERED_MS`), as (the entry before, the wake).
    unanswered: Vec<(u64, u64)>,
    /// When the decider sent words its model judged not for Heimdall (a trigger forced the wake).
    forced: Vec<u64>,
    /// The relay's `speak` lines already shown live (`relay_call`), with their time: their `said to` record adds none.
    relay_said: Vec<(String, u64)>,
    /// The relay's `said to` records read before their live call (both can land in one look): that call adds none.
    relay_recorded: Vec<(String, u64)>,
    /// His typed messages shown the moment he sent them (`typed_pending`), until the session file has them.
    typed: Vec<(String, ChatEntry)>,
    /// Each `voice` row's id and where it was said (`voice_rows_keyed`), in step with `voice`.
    voice_ids: Vec<(String, &'static str)>,
    /// Session rows that took the place of a typed row shown live, by their place in `pi`: that row's id (`t<echo>`),
    /// which they keep (review finding 3).
    carried: HashMap<usize, String>,
    /// Each of Toby's rows' `via`, decided the first time its id is seen and kept (review finding 4).
    vias: std::cell::RefCell<HashMap<String, &'static str>>,
    /// Session rows typed on the phone today, by their stable key (`stable_key`): the id they show under. Loaded and
    /// saved by `Live` (`PHONE_MARKS`), so a restart keeps them; `marks_changed` when one was added.
    phone_marks: std::cell::RefCell<HashMap<String, String>>,
    marks_changed: std::cell::Cell<bool>,
    /// ---- dup1214 ---- Rows whose id their message's own identity gives (bug note 2026-12-14T17-34-11), by their place
    /// in `pi`: `t<delivery>` for a typed message that carries its delivery id, `r<mirror id>` for a relay message a
    /// spoken copy names. Never a time or the words: the same id on every read, live, reloaded or reconnected.
    ids: HashMap<usize, String>,
    /// Typed messages by their delivery id: the same delivery read again is that one message.
    deliveries: HashMap<String, usize>,
    /// The relay's messages (`emergency::reply_origin`) and the row each is, and which message's mirror filled a row.
    origins: HashMap<String, usize>,
    filled: HashMap<usize, String>,
    /// The relay's messages a spoken copy named: their rows take the message's id whichever record came first.
    named: std::collections::HashSet<String>,
    /// The row the last mirrored reply went to: its later parts continue it.
    last_mirror: Option<usize>,
    /// ---- dup1214 ---- Mirrors that made no row because an earlier line with no provenance had their words: their
    /// words by message, for a spoken copy that names the message later (then that line was another one).
    unclaimed: HashMap<String, String>,
    /// ---- dup1214 ---- Explicit `speak` calls already rows, by their call (`Call::Speak`'s `call`): the row each is.
    spoke: HashMap<String, usize>,
    /// ---- leak1742 ---- Task events already a row (`TaskEvent::row`), by their place in `pi`.
    task_rows: HashMap<String, usize>,
    /// ---- own1810 ---- The worker thread each task row (started or ended) belongs to, by its place in `pi`, when its
    /// notice id, its record or its start line names it exactly: the row shows only while that thread is not confirmed
    /// nested (`surface`), decided each time the rows are made.
    task_threads: HashMap<usize, String>,
    /// ---- own1810 ---- The live app's reader (`start`, `History::live`): a worker's start or end shows only once T3's
    /// record verifies its thread direct (`Some(true)`); an unknown one (no T3 workers yet at startup, a failed read)
    /// or one with no thread named waits hidden. Off (the default) for the lab, replays, standalone and tests: unknown
    /// shows as before, never as direct. Questions, notes and everything else show either way.
    direct_only: bool,
    /// ---- names1215 ---- The data folder whose worker-name store (`worker_names`) names direct workers' rows and keeps
    /// the days they sit on: the live reader's and History v1's. None (tests, the lab): the notch alone.
    names_at: Option<PathBuf>,
    /// ---- vread1214 ---- The reader's index connection and what `voice` was read at (`VoiceRead`): goes with the rows.
    voice_read: Option<VoiceRead>,
    /// Whether row-visible state (`pi`, `ids`, `carried`, `task_threads`, `unanswered`, `typed`) changed since the
    /// live reader last checked (`Live::refresh`).
    rows_dirty: bool,
}

/// ---- dup1214 ---- An explicit `speak` call's identity from its action id (`_meta.heimdallActionId`, else the MCP
/// server's `<generation>:<request id>`): the same on a replay of the call, its own for every other call. It keys the
/// live call (`relay_call_as`), its `said to` record (`emergency-cover:speak:…`) and its spoken record (`data.call`),
/// never its words: two calls that say the same are two rows.
pub(crate) fn speak_call(action: &str) -> String {
    let safe: String = action.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':') { c } else { '_' }).collect();
    format!("speak:{safe}")
}
/// ---- dup1214 ---- A relay message's row id: `r` and its mirror id without `emergency-cover:` (`rmirror:<thread>:<pos>`).
fn origin_row_id(origin: &str) -> String { format!("r{}", origin.strip_prefix(agent::notice::EMERGENCY_COVER).unwrap_or(origin)) }
/// ---- leak1742 ---- bug note 14 Dec 17:42: a task's result (`hd:notice:terminal:…`) showed twice, as Heimdall's
/// words (the whole notice: the worker's reply, its envelope) and as its action row. Now one action row per task
/// event, whichever copies of its notice are read (the record, the relay's held copy, a replay, `:again`), with an id
/// its notice id gives: `w<hash of the event>`, and `.cancelled`, `.stopped` or `.signin` when that is how it ended.
/// The row carries the worker's name and nothing of the notice's text.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TaskEvent {
    pub row: String,
    pub kind: ActionKind,
    pub worker: String,
    /// ---- own1810 ---- The worker's T3 thread, when its notice id or record names it exactly (`terminal_thread`,
    /// `with_thread`): what decides whether the row reaches Toby (`surface`). Never shown, never part of the row id.
    pub thread: Option<String>,
}
/// How a task's end may be named on the phone: the only detail a task row carries (`row_json`).
const TASK_DETAILS: [(&str, &str); 3] = [("cancelled", "Cancelled"), ("stopped", "Stopped"), ("signin", "Needs sign-in")];
/// The worker's name when it cannot be named (names1215: the phone's own fallback, `worker_names::UNNAMED`).
const UNNAMED_WORKER: &str = crate::worker_names::UNNAMED;
/// names1215: the longest name the phone keeps (`worker_names::NAME_CHARS`; a longer one became its fallback there).
const WORKER_CHARS: usize = crate::worker_names::NAME_CHARS;

impl TaskEvent {
    /// The event as its record's entry carries it (`record::read`), and back.
    pub fn json(&self) -> Value {
        let mut v = serde_json::json!({"row": self.row, "kind": action_name(&self.kind), "worker": self.worker});
        if let Some(t) = &self.thread { v["thread"] = t.clone().into(); }
        v
    }
    fn from_json(v: &Value) -> Option<Self> {
        let row = v["row"].as_str().filter(|r| r.starts_with('w') && r.len() > 1)?.to_owned();
        let kind = match v["kind"].as_str()? { "finished" => ActionKind::Finished, "failed" => ActionKind::Failed, _ => return None };
        let thread = v["thread"].as_str().and_then(exact_thread);
        Some(Self { row, kind, worker: worker_name(v["worker"].as_str().unwrap_or("")), thread })
    }
    /// ---- own1810 ---- The event with the thread its record's structured metadata names (`record::read`: the record's
    /// `data.thread` or `thread`). It must agree with the notice id's: two different names are no name (unknown).
    pub fn with_thread(self, structured: Option<&str>) -> Self {
        let Some(s) = structured.and_then(exact_thread) else { return self };
        let thread = match &self.thread { Some(t) if *t != s => None, _ => Some(s) };
        Self { thread, ..self }
    }
    /// The record entry's words: the event, never the notice.
    pub fn summary(&self) -> String {
        format!("{} {}.", self.worker, if self.kind == ActionKind::Finished { "finished" } else { "failed" })
    }
}
fn action_name(k: &ActionKind) -> &'static str {
    match k { ActionKind::Started => "started", ActionKind::Finished => "finished", ActionKind::Failed => "failed", ActionKind::Question => "question" }
}
/// A worker's name as a row shows it: one line, at most `WORKER_CHARS`, else `UNNAMED_WORKER`.
fn worker_name(raw: &str) -> String {
    crate::worker_names::clean(raw, WORKER_CHARS).unwrap_or_else(|| UNNAMED_WORKER.to_owned())
}
/// The task event a `terminal:` notice (`id`, `text`: the notice as delivered, envelope and all) stands for. Its
/// identity is the notice id (`terminal:<thread>:<run>:<state>[:auth|:failover][:again]`) without `:again`; the worker
/// is the title of its header line (`Task '<title>' (<id>) <state>.` or `Thread '<title>' (<id>), …`). ---- names1215
/// ---- that legacy title is the record's own (`summary`) and never a row's name: a row is named from the notch
/// (`History::worker_row`).
/// ---- reoffer1215 ---- A re-offer of a result Toby did not hear (`terminal:<milestone>:reoffer`, t3 `told::REOFFER`,
/// with or without the outbox's `:again`, in either order) is no event: the milestone's own notice already made its
/// row, under its own id. Four results re-offered showed as eight rows on the phone and the Mac. Its notice still
/// reaches the relay and is said; the reply to it is the relay's words, as any reply. Decided by the id alone.
pub(crate) fn task_event(id: &str, text: &str) -> Option<TaskEvent> {
    let mut key = id.trim().strip_prefix("terminal:").filter(|k| !k.is_empty())?;
    loop {
        if let Some(k) = key.strip_suffix(":again") { key = k; continue; }
        if key.ends_with(t3::told::REOFFER) { return None; }
        break;
    }
    if key.is_empty() { return None; }
    let parts: Vec<&str> = key.split(':').collect();
    let (state, why) = match parts.as_slice() {
        [.., s, w @ ("auth" | "failover")] => (*s, Some(*w)),
        [.., s] => (*s, None),
        [] => return None,
    };
    // The header line: the first after the notice's own id line, wherever the envelope put it.
    let body = text.split_once("[Heimdall notice: ").and_then(|(_, r)| r.split_once(']')).map_or(text, |(_, r)| r);
    let header = body.lines().map(str::trim).find(|l| l.starts_with("Task ") || l.starts_with("Thread ")).unwrap_or("");
    let title = header.strip_prefix("Task '").or_else(|| header.strip_prefix("Thread '")).and_then(|r| r.split_once("' (")).map_or("", |(t, _)| t);
    // How it ended: the id's state, else the header's (`… (<id>) <state>.`), as before.
    let said = match header.split_once(") ") {
        Some((_, s)) => s.split(['.', ' ', ',']).next().unwrap_or(""),
        None => header.split_whitespace().nth(2).unwrap_or(""),
    };
    let ended = if matches!(state, "completed" | "failed" | "cancelled" | "stopped" | "interrupted") { state } else { said };
    let rest = &parts[..parts.len() - if why.is_some() { 2 } else { 1 }];
    let thread = terminal_thread(&rest.join(":"));
    // ---- outcome1215 ---- a completed run that reported nothing is neither finished nor failed: no row.
    if ended == "completed" && why.is_none() && thread.as_deref().is_some_and(|t| reports_no_outcome(header, t)) {
        return None;
    }
    let kind = if ended == "completed" && why.is_none() { ActionKind::Finished } else { ActionKind::Failed };
    // A worker can report progress while its assignment is still pending.
    if kind == ActionKind::Finished {
        let status = header.rsplit_once("' (").map_or(header, |(_, tail)| tail);
        if [" completed. It is still waiting on sub-agent", " completed. It still has background work running:",
            " completed. Heimdall cannot check whether its background work still runs:"]
            .iter().any(|marker| status.contains(marker)) { return None; }
    }
    let detail = match (why, ended) { (Some("auth"), _) => Some("signin"), (_, "cancelled") => Some("cancelled"), (_, "stopped") => Some("stopped"), _ => None };
    // FNV-1a of the event's identity: the same on every build, read and replay; no thread or run id reaches the phone.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key.bytes() { h ^= b as u64; h = h.wrapping_mul(0x0100_0000_01b3); }
    let row = match detail { Some(d) => format!("w{h:016x}.{d}"), None => format!("w{h:016x}") };
    Some(TaskEvent { row, kind, worker: worker_name(title), thread })
}
/// ---- outcome1215 ---- (Opus review 15 Dec, finding 2) Whether a `terminal:…:completed` notice's header line is t3's
/// own no-outcome form (`t3::text::ended` with no reply, or only `NO_REPLY`, on a completed run):
/// `<who> ended without reporting an outcome.[ <what it still waits on>]`, `<who>` being `Task <thread>`,
/// `Task '<title>' (<thread>)`, `Thread <thread>, which you sent a message,` or `Thread '<title>' (<thread>), which you
/// sent a message,` for the notice id's own thread. Such a job reported no outcome, so it has no Finished or Failed row;
/// its notice still reaches the relay and is said as it is.
///
/// Decided on the producer's form, never on words alone: the phrase in a title or in the worker's reply (the reply is
/// on later lines) is no match, and a real completion's header, whatever its title says, ends with its reply's lead
/// (`Final reply:`) or the too-long pointer (`read it with task_status {…}.`), which a no-outcome header never does
/// (what it still waits on ends with its own sentence).
fn reports_no_outcome(header: &str, thread: &str) -> bool {
    let tail = format!(" {}.", t3::text::NO_OUTCOME);
    let untitled = [format!("Task {thread}{tail}"), format!("Thread {thread}, which you sent a message,{tail}")];
    let titled = [("Task '", format!("' ({thread}){tail}")), ("Thread '", format!("' ({thread}), which you sent a message,{tail}"))];
    let form = untitled.iter().any(|f| header.starts_with(f.as_str())) || titled.iter().any(|(lead, f)| header.starts_with(lead) && header.contains(f.as_str()));
    let real = header.ends_with("Final reply:")
        || header.ends_with("Last reply:")
        || header.ends_with(&format!("read it with task_status {{taskId: \"{thread}\"}}."))
        || header.ends_with(&format!("read it with t3_thread_read {{threadId: \"{thread}\", last: 1}}."));
    form && !real
}
/// ---- own1810 ---- A thread id as taken: one token, no whitespace or control characters.
pub(crate) fn exact_thread(t: &str) -> Option<String> {
    (!t.is_empty() && !t.chars().any(|c| c.is_whitespace() || c.is_control())).then(|| t.to_owned())
}
/// ---- own1810 ---- The worker thread of a `terminal:` id's `<thread>:<run>` (`t3::workers`: `terminal:{thread}:{run}:
/// {state}`), where both may hold colons (`mcp:9f1c`, `run:thread:mcp%3A9f1c:ordinal:3`). Named only when the split is
/// exact: one `:run:` in it (a run id T3 gave) and, when the run names its thread (`run:thread:<encoded>`), the same
/// thread; or no run at all (`<thread>:`). Anything else (`t:r`, two `:run:`, a run naming another thread) is unknown.
fn terminal_thread(rest: &str) -> Option<String> {
    let mut at = rest.match_indices(":run:");
    let thread = match (at.next(), at.next()) {
        (Some((i, _)), None) => {
            let (thread, run) = (&rest[..i], &rest[i + 1..]);
            if let Some(named) = run.strip_prefix("run:thread:") {
                let named = named.split_once(":ordinal:").map_or(named, |(n, _)| n);
                if percent_decoded(named)? != thread { return None; }
            }
            thread
        }
        (None, _) => rest.strip_suffix(':').filter(|t| !t.ends_with(':'))?,
        _ => return None,
    };
    exact_thread(thread)
}
/// `%XX` decoded (a run id's encoded thread); `None` when malformed or not UTF-8.
fn percent_decoded(s: &str) -> Option<String> {
    let (b, mut out, mut i) = (s.as_bytes(), Vec::with_capacity(s.len()), 0);
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}
/// ---- own1810 ---- The thread a `delegate_task` start line names: `Started '<title>' as task <thread> (…)`
/// (`t3::workers::started_line`, the title as it words it) or `Started task <thread> …` (the lab's). Found only right
/// after that exact lead, so a title or folder holding the words never names one.
fn started_thread(title: &str, result: &str) -> Option<String> {
    let lead = format!("Started '{}' as task ", t3::text::title(title));
    let rest = result.strip_prefix(lead.as_str()).or_else(|| result.strip_prefix("Started task "))?;
    let id = rest.split_whitespace().next()?.trim_end_matches(['.', ',']);
    exact_thread(id).filter(|t| t != "?")
}
/// ---- own1810 ---- Toby, 14 Dec 18:10: only the workers the relay manages directly reach him; a nested worker's
/// start and end reach neither the chat nor the phone. T3's record of ancestry decides (`islands::worker_surface`):
/// `Some(true)` direct, `Some(false)` confirmed nested, `None` unknown (lab, replays, standalone, a failed read), which
/// keeps the row as before and never calls it direct.
#[cfg(not(test))]
fn surface(thread: &str) -> Option<bool> { crate::islands::worker_surface(thread) }
/// ---- own1810 ---- Whether the reader must make the rows again: the conversation may have changed, today was not
/// given out yet, or T3's record now knows one of the worker threads the last rows hid as unknown (`unverified`), so
/// a direct worker appears without a new line of conversation. Asks T3's local record of those threads alone, never
/// every worker and never T3 itself.
fn needs_pass(changed: bool, given_today: bool, unverified: &[String]) -> bool {
    changed || !given_today || unverified.iter().any(|t| surface(t).is_some())
}
#[cfg(test)]
thread_local! {
    static SURFACE: std::cell::RefCell<HashMap<String, bool>> = Default::default();
    static SURFACE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
#[cfg(test)]
fn surface(thread: &str) -> Option<bool> {
    SURFACE_CALLS.with(|c| c.set(c.get() + 1));
    SURFACE.with(|s| s.borrow().get(thread).copied())
}
/// Tests: what T3's record says of `thread` (`None`: unknown).
#[cfg(test)]
pub(crate) fn set_surface(thread: &str, v: Option<bool>) {
    SURFACE.with(|s| { let mut s = s.borrow_mut(); match v { Some(v) => { s.insert(thread.to_owned(), v); } None => { s.remove(thread); } } });
}
#[cfg(test)]
pub(crate) fn take_surface_calls() -> usize { SURFACE_CALLS.with(|c| c.replace(0)) }
/// A task row's detail (`TASK_DETAILS`), by its id.
fn task_detail(row_id: &str) -> Option<&'static str> {
    let (_, code) = row_id.strip_prefix('w')?.split_once('.')?;
    TASK_DETAILS.iter().find(|(c, _)| *c == code).map(|(_, d)| *d)
}

/// The delivery id a message to the agent leads with (`[Heimdall delivery: <id>]`), when it has one.
fn delivery_of(text: &str) -> Option<&str> {
    text.trim_start().strip_prefix("[Heimdall delivery: ")?.split_once(']').map(|(d, _)| d.trim()).filter(|d| !d.is_empty())
}
/// The line Toby's typed words follow in the agent's input.
const TYPED_MARKER: &str = "[Heimdall typed message]\n";
/// ---- own1810 ---- Toby's typed words, only when the message is the typed envelope itself: an optional delivery line,
/// an optional `[Now: …]` line, then the marker (as `agent::view::typed_text` reads it). A marker anywhere else (a held
/// worker result quoting it, a wake's data) is someone else's text, never his row.
fn typed_envelope(text: &str) -> Option<&str> {
    let text = text.trim_start();
    let text = match text.strip_prefix("[Heimdall delivery: ") { Some(_) => text.split_once('\n')?.1, None => text };
    agent::clock::strip_now_line(text).strip_prefix(TYPED_MARKER).map(str::trim)
}

/// A session row's stable key: `s<ms>.<hash>` of its kind and first 64 characters (a note's id), `-2`, `-3` for the
/// second and third true duplicate (same time, kind and start) in file order (review finding 10).
fn stable_key(e: &ChatEntry, seen: &mut HashMap<String, usize>) -> String {
    let (tag, text): (&str, &str) = match &e.kind {
        ChatKind::User(t) => ("toby", t),
        ChatKind::Heimdall { text, .. } => ("heimdall", text),
        ChatKind::Action { text, .. } => ("action", text),
        ChatKind::Note { id, .. } => ("note", id),
    };
    // FNV-1a: the same on every build and every run.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in tag.bytes().chain([0]).chain(text.trim().chars().take(64).collect::<String>().into_bytes()) {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    let base = format!("s{}.{:08x}", e.at_ms, (h ^ (h >> 32)) as u32);
    let n = seen.entry(base.clone()).or_insert(0);
    *n += 1;
    if *n == 1 { base } else { format!("{base}-{n}") }
}

/// One row of the conversation with its stable id and where Toby's words came from (`via`: `mac_voice`, `mac_typed`,
/// `phone_voice`, `phone_typed`; Toby's rows only). The Mac panel draws `entry`; the phone gets `row_json`.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatRow {
    pub id: String,
    pub via: Option<&'static str>,
    pub entry: ChatEntry,
    /// ---- own1810 ---- `direct` on a worker's row whose thread T3's record verifies the relay manages directly
    /// (`surface`); none otherwise (unknown, or not a worker's row).
    pub ownership: Option<&'static str>,
}

/// One spoken utterance as the archive holds it: its identity (`<session>:<id>`), time, text, decision outcome and
/// source (`mic:…` or the phone's `phone:…`).
pub struct Utterance {
    pub key: String,
    pub at_ms: u64,
    pub text: String,
    pub outcome: String,
    pub source: String,
}

/// Local midnight of the day holding `ms`, in Unix milliseconds.
pub fn day_start(ms: u64) -> u64 {
    use chrono::{Local, TimeZone};
    let Some(at) = Local.timestamp_millis_opt(ms as i64).single() else { return 0 };
    let midnight = at.date_naive().and_hms_opt(0, 0, 0).expect("midnight exists");
    Local.from_local_datetime(&midnight).earliest().map_or(0, |m| m.timestamp_millis().max(0) as u64)
}

fn detail(v: &Value) -> Option<Detail> {
    let strings = |a: &Value| -> Option<Vec<String>> { a.as_array()?.iter().map(|x| x.as_str().map(str::to_owned)).collect() };
    match v["type"].as_str()? {
        "text" => Some(Detail::Text(v["text"].as_str()?.to_owned())),
        "table" => Some(Detail::Table { headers: strings(&v["headers"])?, rows: v["rows"].as_array()?.iter().map(strings).collect::<Option<_>>()? }),
        "svg" => Some(Detail::Svg(v["svg"].as_str()?.to_owned())),
        "image" => Some(Detail::Image { archive_id: v["archive_id"].as_str()?.to_owned() }),
        _ => None,
    }
}

pub fn shape(d: &Detail) -> NoteShape {
    match d {
        Detail::Text(_) => NoteShape::Text,
        Detail::Table { .. } => NoteShape::Table,
        Detail::Svg(_) => NoteShape::Svg,
        Detail::Image { .. } => NoteShape::Image,
    }
}

/// An entry's time: the message's own milliseconds, else its ISO timestamp.
fn entry_ms(e: &Value) -> u64 {
    if let Some(ms) = e["message"]["timestamp"].as_u64() {
        return ms;
    }
    e["timestamp"].as_str().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map_or(0, |t| t.timestamp_millis().max(0) as u64)
}

fn texts(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

/// Whether `record` (a `said to` record's words, bounded with a trailing `…`) stands for the line `text`.
fn bounded_same(text: &str, record: &str) -> bool {
    let norm = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
    let probe = norm(record.trim_end_matches('…'));
    !probe.is_empty() && norm(text).starts_with(&probe)
}

/// The question an `ask` call asked, for the chat: the legacy `question`, or every `questions` item's text joined.
fn ask_text(args: &Value) -> String {
    match args["questions"].as_array() {
        Some(items) => items.iter().filter_map(|i| i["question"].as_str()).map(str::trim).collect::<Vec<_>>().join(" "),
        None => args["question"].as_str().unwrap_or("").trim().to_string(),
    }
}

/// The first `prefix`-led token of `text` (an id such as `ask-…` or `notice-…`), trailing punctuation dropped.
fn token_after(text: &str, prefix: &str) -> Option<String> {
    let at = text.find(prefix)?;
    let id: String = text[at..].chars().take_while(|c| !c.is_whitespace() && *c != ']' && *c != ',').collect();
    Some(id.trim_end_matches('.').to_string())
}

/// The quoted words after `marker` in a notice (up to the next sentence that starts a new clause of the note).
fn quoted_after<'a>(text: &'a str, marker: &str) -> Option<&'a str> {
    let at = text.find(marker)? + marker.len();
    let rest = text[at..].trim_start();
    let end = [" He did not hear", "\n"].iter().filter_map(|m| rest.find(m)).min().unwrap_or(rest.len());
    let s = rest[..end].trim();
    (!s.is_empty()).then_some(s)
}

impl History {
    /// Reads one session-file entry.
    pub fn entry(&mut self, e: &Value, since_ms: u64) {
        let at_ms = entry_ms(e);
        // ---- chat1214 ---- Heimdall T3's record (`crate::record`): the relay thread's own messages are captured as they
        // are (`t3:` keys), working notes before tool calls included. What Toby got of them is Heimdall's mirror of the
        // thread (`emergency::mirror`), kept as an `hd:notice:` record of the mirror's notice: that is read, as Pi's
        // session holds it, and the capture is not (bug note 14 Dec 17:15).
        let id = e["id"].as_str().unwrap_or("");
        if e["type"] == "message" && id.starts_with(RECORD_T3) && e["message"]["role"] == "assistant" {
            self.last_ms = at_ms.max(self.last_ms);
            return;
        }
        if let Some(notice) = id.strip_prefix(RECORD_NOTICE).filter(|n| n.starts_with(agent::notice::EMERGENCY_COVER) && n.contains(":mirror:")) {
            if e["type"] == "message" && at_ms >= since_ms {
                let text = texts(&e["message"]["content"]);
                self.relay(&format!("[Heimdall notice: {notice}]\n{text}"), at_ms);
            }
            self.last_ms = at_ms.max(self.last_ms);
            return;
        }
        // ---- leak1742 ---- a task's result as Heimdall T3's record gives it (`record::read`): its event, never words.
        if let Some(task) = e.get("task").filter(|t| t.is_object() && e["type"] == "message") {
            if at_ms >= since_ms {
                if let Some(event) = TaskEvent::from_json(task) { self.task_action(event, at_ms); }
            }
            self.last_ms = at_ms.max(self.last_ms);
            return;
        }
        // ---- dup1214 ---- a spoken copy of the relay's messages (`hook::with_spoken_origin`): those messages' row.
        if let Some(origin) = e["origin"].as_array().filter(|_| e["type"] == "message" && e["message"]["role"] == "assistant") {
            let origin: Vec<String> = origin.iter().filter_map(|o| o.as_str().map(str::to_owned)).collect();
            if !origin.is_empty() {
                self.held_wake = None;
                if at_ms >= since_ms { self.spoken_copy(texts(&e["message"]["content"]).trim(), &origin, at_ms); }
                self.last_ms = at_ms.max(self.last_ms);
                return;
            }
        }
        // ---- dup1214 ---- an explicit `speak` call's spoken record (`hook::with_spoken_call`): that call's one row.
        if let Some(call) = e["call"].as_str().filter(|_| e["type"] == "message" && e["message"]["role"] == "assistant") {
            let text = texts(&e["message"]["content"]);
            if !text.trim().is_empty() { self.held_wake = None; }
            if at_ms >= since_ms { self.speak_row(call, &text, at_ms, Heard::Whole); }
            self.last_ms = at_ms.max(self.last_ms);
            return;
        }
        match e["type"].as_str() {
            Some("message") => self.message(&e["message"], at_ms, since_ms, id.strip_prefix("hd:typed:")),
            Some("custom_message") if at_ms >= since_ms => {
                let text = texts(&e["content"]);
                self.marks(&text);
                self.relay(&text, at_ms);
            }
            _ => {}
        }
        self.last_ms = at_ms.max(self.last_ms);
    }

    /// Relay mode's held input and mirrored relay agent (bug note 2026-10-28T19-12-56).
    fn relay(&mut self, text: &str, at_ms: u64) {
        if let Some(held) = text.strip_prefix(agent::emergency::HELD).map(str::trim_start) {
            let delivery = delivery_of(held).map(str::to_owned);
            let held = held.strip_prefix("[Heimdall delivery: ").and_then(|r| r.split_once('\n')).map_or(held, |(_, t)| t);
            let typed = typed_envelope(held);
            let wake = typed.is_none() && !held.starts_with("[Heimdall notice: ");
            if typed.is_some() || wake {
                if let Some((before, w)) = self.held_wake.take().filter(|(_, w)| at_ms.saturating_sub(*w) >= UNANSWERED_MS) {
                    self.unanswered.push((before, w));
                    self.rows_dirty = true;
                }
                self.run_start = self.pi.len();
            }
            match typed {
                Some(t) if !t.is_empty() => self.typed_row(at_ms, t, delivery.as_deref()),
                Some(_) => {}
                None if wake => self.held_wake = Some((self.last_ms, at_ms)),
                None => self.notice(held, at_ms),
            }
            return;
        }
        let Some((id, line)) = text.strip_prefix("[Heimdall notice: ").and_then(|r| r.split_once("]\n")) else { return };
        if !id.starts_with(agent::notice::EMERGENCY_COVER) {
            return;
        }
        // ---- chat1214 ---- the relay's working text, which never reached Toby (a working note before tool calls, a turn
        // that was never said): context for the agent, never a row, nor a part of one (bug note 14 Dec 17:15).
        if crate::emergency::working_mirror(id) {
            return;
        }
        // Only words to Toby take the wake before them: never an action line or a silent reply (NO_REPLY).
        // `said to <name>`: the user's configured name stands in for Toby (`identity::names_only`).
        if let Some(said) = line.strip_prefix("[Relay agent] said to ").and_then(|r| r.split_once(": \"")).map(|(_, r)| r) {
            let Some((words, outcome)) = said.rsplit_once("\" → ") else { return };
            // ---- dup1214 ---- a named call's record: the call's one row, whichever of it came first; never its words.
            if let Some(call) = id.strip_prefix(agent::notice::EMERGENCY_COVER).filter(|c| c.starts_with("speak:")) {
                if outcome.starts_with("failed:") { return; }
                if !words.trim().is_empty() { self.held_wake = None; }
                self.speak_row(call, words, at_ms, if outcome.starts_with("Not spoken") { Heard::Never } else { Heard::Whole });
                return;
            }
            // A failed `speak` reached nobody (as Pi's failed call shows no row); one already shown live is that row.
            if outcome.starts_with("failed:") || self.shown_live(words, at_ms) { return; }
            if !words.trim().is_empty() { self.held_wake = None; }
            self.relay_recorded.push((words.to_string(), at_ms));
            let over = self.relay_recorded.len().saturating_sub(64);
            self.relay_recorded.drain(..over);
            self.heimdall(words, at_ms, if outcome.starts_with("Not spoken") { Heard::Never } else { Heard::Whole });
        } else if id.contains(":mirror:") {
            // A message over 64 KB comes in consecutive parts, whole: the later ones continue the first.
            let (body, part) = match line.rsplit_once("\n[part ") { Some((b, p)) if p.ends_with(']') => (b, p.split(' ').next().and_then(|n| n.parse::<u32>().ok())), _ => (line, None) };
            if let Some(reply) = body.strip_prefix("[Relay agent] ") {
                self.last_mirror = None;
                if !agent::reply::is_silent(reply) {
                    self.held_wake = None;
                    let origin = id.rsplit_once(':').map_or(id, |(base, _)| base);
                    self.mirrored_reply(agent::reply::answer(reply), origin, at_ms);
                }
            } else if part.is_some_and(|n| n > 1) {
                let row = match self.last_mirror { Some(k) => self.pi.get_mut(k), None => self.pi.last_mut() };
                if let Some(ChatEntry { kind: ChatKind::Heimdall { text, .. }, .. }) = row {
                    let extra = speak::drama3::without_point_and_scope_tags(body);
                    if !extra.is_empty() {
                        text.push_str(&extra);
                        self.rows_dirty = true;
                    }
                }
            }
        }
    }

    /// A Heimdall tool call the relay made (`emergency::Own`), read as Pi's own call and its result: the same rows.
    pub fn relay_call(&mut self, name: &str, args: &Value, result: &Result<String, String>, at_ms: u64) {
        self.relay_call_as(name, args, result, at_ms, None)
    }
    /// ---- dup1214 ---- `relay_call` naming the call (`speak_call`): a `speak` is that call's one row, its records and
    /// replays adding none; None, its words pair it with its record as before.
    pub fn relay_call_as(&mut self, name: &str, args: &Value, result: &Result<String, String>, at_ms: u64, named: Option<&str>) {
        let id = format!("relay-call:{}", uuid::Uuid::new_v4());
        self.tool_call(&serde_json::json!({"id": id, "name": name, "arguments": args}), at_ms);
        let Some(mut call) = self.calls.remove(&id) else { return };
        if let Call::Speak { call: c, .. } = &mut call { *c = named.map(str::to_owned); }
        // Only words to Toby take the held wake before them (as their record does, `relay`).
        if let (Call::Speak { text, call: Some(_), .. }, Ok(_)) = (&call, result) {
            if !text.is_empty() { self.held_wake = None; }
        } else if let (Call::Speak { text, .. }, Ok(_)) = (&call, result) {
            // Its record was read first (the outbox delivered it within the same look): the row is there.
            if let Some(k) = self.relay_recorded.iter().position(|(rec, at)| at_ms.abs_diff(*at) <= RELAY_RECORD_MS && bounded_same(text, rec)) {
                self.relay_recorded.remove(k);
                return;
            }
            if !text.is_empty() { self.held_wake = None; }
            self.relay_said.push((text.clone(), at_ms));
            let over = self.relay_said.len().saturating_sub(64);
            self.relay_said.drain(..over);
        }
        match result {
            Ok(text) => self.tool_result(call, text, false),
            Err(e) => self.tool_result(call, e, true),
        }
        self.last_ms = at_ms.max(self.last_ms);
    }

    /// Whether the relay's `said to` record (its words bounded, ending in `…`) is a line already shown live; that
    /// line is then spent, so the same words said again later still show.
    fn shown_live(&mut self, words: &str, at_ms: u64) -> bool {
        let found = self.relay_said.iter().position(|(text, at)| at_ms.abs_diff(*at) <= RELAY_RECORD_MS && bounded_same(text, words));
        found.map(|k| self.relay_said.remove(k)).is_some()
    }

    fn message(&mut self, m: &Value, at_ms: u64, since_ms: u64, delivery: Option<&str>) {
        // A turn of Pi's own (the hand-back, relay off): no held wake waits on the relay any more.
        if matches!(m["role"].as_str(), Some("user" | "assistant")) { self.held_wake = None; }
        match m["role"].as_str() {
            Some("user") => {
                let text = texts(&m["content"]);
                if at_ms < since_ms {
                    return;
                }
                self.run_start = self.pi.len();
                if let Some(typed) = typed_envelope(&text) {
                    if !typed.is_empty() {
                        self.typed_row(at_ms, typed, delivery.or_else(|| delivery_of(&text)));
                    }
                    return;
                }
                self.marks(&text);
                self.notice(&text, at_ms);
            }
            Some("assistant") => {
                let blocks = m["content"].as_array().cloned().unwrap_or_default();
                for b in &blocks {
                    if b["type"] == "toolCall" {
                        self.tool_call(b, at_ms);
                    }
                }
                let stop = m["stopReason"].as_str().unwrap_or("");
                if at_ms >= since_ms && agent::reply::finished(stop) && !blocks.is_empty() {
                    let text = texts(&m["content"]);
                    if !agent::reply::is_silent(&text) {
                        self.heimdall(text.trim(), at_ms, Heard::Whole);
                    }
                }
            }
            Some("toolResult") => {
                let Some(id) = m["toolCallId"].as_str() else { return };
                let Some(call) = self.calls.remove(id) else { return };
                if at_ms < since_ms {
                    return;
                }
                let result = texts(&m["content"]);
                let failed = m["isError"].as_bool() == Some(true);
                self.tool_result(call, &result, failed);
            }
            _ => {}
        }
    }

    fn tool_call(&mut self, b: &Value, at_ms: u64) {
        let (Some(id), Some(name)) = (b["id"].as_str(), b["name"].as_str()) else { return };
        let args = &b["arguments"];
        let s = |k: &str| args[k].as_str().unwrap_or("").trim().to_string();
        let call = match name.rsplit("__").next().unwrap_or(name) {
            "island_notice" => match detail(&args["detail"]) {
                Some(detail) => Call::Notice { title: s("text"), detail, at_ms },
                None => return,
            },
            "ask" => Call::Ask { question: ask_text(args), at_ms },
            "delegate_task" => Call::Delegate { title: s("title"), at_ms },
            "speak" => Call::Speak { text: s("text"), at_ms, call: Some(format!("pi:{id}")) },
            "ask_close" => Call::AskClose { id: s("request_id"), answer: s("answer") },
            _ => return,
        };
        self.calls.insert(id.to_string(), call);
    }

    fn tool_result(&mut self, call: Call, result: &str, failed: bool) {
        match call {
            Call::Notice { title, detail, at_ms } => {
                if failed {
                    return;
                }
                let Some(id) = token_after(result, "notice-").or_else(|| result.strip_prefix("Notice shown: ").map(|r| r.trim().trim_end_matches('.').to_string())) else { return };
                self.note(at_ms, &id, &title, detail);
            }
            Call::Ask { question, at_ms } => {
                if failed || question.is_empty() {
                    return;
                }
                let Some(id) = token_after(result, "ask-") else { return };
                self.asks.insert(id, self.pi.len());
                self.pi.push(ChatEntry { at_ms, kind: ChatKind::Action { kind: ActionKind::Question, text: question, answer: None } });
                self.rows_dirty = true;
            }
            Call::Delegate { title, at_ms } => {
                if failed || !result.starts_with("Started") || title.is_empty() {
                    return;
                }
                self.tasks.insert(title.clone(), self.pi.len());
                if let Some(thread) = started_thread(&title, result) { self.task_threads.insert(self.pi.len(), thread); }
                self.pi.push(ChatEntry { at_ms, kind: ChatKind::Action { kind: ActionKind::Started, text: title, answer: None } });
                self.rows_dirty = true;
            }
            Call::Speak { text, at_ms, call } => {
                if failed || text.is_empty() {
                    return;
                }
                // Shown silently on the island (Toby was talking with other people): he never heard it.
                let heard = if result.starts_with("Not spoken") { Heard::Never } else { Heard::Whole };
                match call {
                    Some(call) => self.speak_row(&call, &text, at_ms, heard),
                    None => self.heimdall(&text, at_ms, heard),
                }
            }
            Call::AskClose { id, answer } => {
                if !failed {
                    self.answer(&id, &answer);
                }
            }
        }
    }

    /// A Heimdall notice delivered as a user message: Toby's click on a question, a task's end.
    fn notice(&mut self, text: &str, at_ms: u64) {
        let Some(id) = text.split_once("[Heimdall notice: ").and_then(|(_, r)| r.split_once(']')).map(|(id, _)| id.trim().to_string()) else { return };
        if id.starts_with("ask-") {
            // The user's name is the edition's (`agent::identity::for_agent`: Toby, a name, or "the user").
            if let Some(choice) = text.split_once(" clicked ").and_then(|(_, r)| r.split_once(". Question:").map(|(c, _)| c.trim().to_string())) {
                self.answer(&id, &choice);
            } else if text.lines().any(|l| l.starts_with("Question ") && l.contains(" answered ")) {
                // One line per question: `Question ask-…: Toby answered q1 "Which?": Warm and Dark`; the chat shows the picks.
                let picks: Vec<&str> = text.lines().filter_map(|l| l.rsplit_once("\": ").map(|(_, pick)| pick.trim())).collect();
                if !picks.is_empty() {
                    self.answer(&id, &picks.join("; "));
                }
            }
        } else if id.starts_with("terminal:") {
            // "Task '<title>' (<id>) completed." — failed, cancelled and stopped tasks end red. ---- leak1742 ---- one
            // row per task event, however many copies of its notice are read (`task_event`).
            if let Some(event) = task_event(&id, text) { self.task_action(event, at_ms); }
        }
    }

    /// ---- leak1742 ---- A task event's action row, once: a copy of its notice read again (the record and the held
    /// copy, a replay, `:again`) adds nothing. Two runs under the same title are two events, two rows.
    fn task_action(&mut self, event: TaskEvent, at_ms: u64) {
        if self.task_rows.contains_key(&event.row) { return; }
        let k = self.pi.len();
        if let Some(thread) = event.thread { self.task_threads.insert(k, thread); }
        self.pi.push(ChatEntry { at_ms, kind: ChatKind::Action { kind: event.kind, text: event.worker, answer: None } });
        self.ids.insert(k, event.row.clone());
        self.task_rows.insert(event.row, k);
        self.rows_dirty = true;
    }

    /// Notes telling the agent what Toby did not hear: the reply they quote is marked.
    fn marks(&mut self, text: &str) {
        // `bridge::tools::missed_lines` and `skipped_note`, as they are worded.
        for (marker, heard) in [("he heard only the start of:", Heard::Cut), (" before he heard:", Heard::Cut), ("with his new words:", Heard::Never)] {
            if let Some(words) = quoted_after(text, marker) {
                self.mark(words, heard, 0);
            }
        }
    }

    /// The newest of the last few replies (none older than `since_ms`) holding the start of `words` takes `heard` (a
    /// cut never undoes "never"). Returns whether one did.
    pub fn mark(&mut self, words: &str, heard: Heard, since_ms: u64) -> bool {
        let probe: String = words.split_whitespace().take(8).collect::<Vec<_>>().join(" ");
        if probe.is_empty() {
            return false;
        }
        for e in self.pi.iter_mut().rev().take(24).filter(|e| e.at_ms >= since_ms) {
            if let ChatKind::Heimdall { text, heard: h } = &mut e.kind {
                if ui::chat::holds(text, &probe) || ui::chat::holds(&probe, text) {
                    if *h != Heard::Never {
                        if *h != heard {
                            *h = heard;
                            self.rows_dirty = true;
                        }
                    }
                    return true;
                }
            }
        }
        false
    }

    pub fn heimdall(&mut self, text: &str, at_ms: u64, heard: Heard) {
        // Drama 3's delivery tags (21 Nov) are for the voice alone: the chat, on the Mac and the phone, reads the line
        // without them, and marks match the island's words.
        let text = speak::drama3::without_delivery_tags(text);
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        // The same words again in the same run (a `speak` line the final reply repeats) show once.
        let same = self.pi[self.run_start.min(self.pi.len())..].iter().any(|e| matches!(&e.kind, ChatKind::Heimdall { text: t, .. } if ui::chat::same_text(t, text)));
        if !same {
            self.pi.push(ChatEntry { at_ms, kind: ChatKind::Heimdall { text: text.to_string(), heard } });
            self.rows_dirty = true;
        }
    }

    /// ---- dup1214 ---- An explicit `speak` call's line, once per call however it is read (live, its `said to` record,
    /// its spoken record, a replay), under an id the call gives (`k<call>`). Another call with the same words is a row of
    /// its own: no words are compared. A later copy only completes a record's bounded words or marks it never heard.
    fn speak_row(&mut self, call: &str, text: &str, at_ms: u64, heard: Heard) {
        let text = speak::drama3::without_delivery_tags(text);
        let text = text.trim();
        if text.is_empty() { return; }
        if let Some(&k) = self.spoke.get(call) {
            if let Some(ChatEntry { kind: ChatKind::Heimdall { text: t, heard: h }, .. }) = self.pi.get_mut(k) {
                if t.ends_with('…') && t.chars().count() < text.chars().count() && bounded_same(text, t) {
                    *t = text.to_string();
                    self.rows_dirty = true;
                }
                if heard == Heard::Never && *h != Heard::Never {
                    *h = Heard::Never;
                    self.rows_dirty = true;
                }
            }
            return;
        }
        let k = self.pi.len();
        self.pi.push(ChatEntry { at_ms, kind: ChatKind::Heimdall { text: text.to_string(), heard } });
        self.spoke.insert(call.to_owned(), k);
        self.ids.insert(k, format!("k{call}"));
        self.rows_dirty = true;
    }

    /// ---- dup1214 ---- Toby's typed message; with its delivery id, a row under `t<delivery>`, once however often the
    /// delivery is read (a spool replay, the held copy and the agent's own).
    fn typed_row(&mut self, at_ms: u64, words: &str, delivery: Option<&str>) {
        if delivery.is_some_and(|d| self.deliveries.contains_key(d)) { return; }
        let k = self.pi.len();
        self.pi.push(ChatEntry { at_ms, kind: ChatKind::User(words.to_string()) });
        if let Some(d) = delivery {
            self.deliveries.insert(d.to_owned(), k);
            self.ids.insert(k, format!("t{d}"));
        }
        self.rows_dirty = true;
    }

    /// ---- dup1214 ---- The spoken copy of the relay's messages `origin` (bug note 2026-12-14T17-34-11: the 17:32:28
    /// answer showed as its spoken copy and its mirror, two rows). A message already a row: this copy is that row, which
    /// takes the message's own id. Else the copy is the row until the message's mirror fills it.
    fn spoken_copy(&mut self, text: &str, origin: &[String], at_ms: u64) {
        if agent::reply::is_silent(text) { return; }
        self.named.extend(origin.iter().cloned());
        // Its messages already rows (their mirrors came first): this copy is them; one whose mirror is still to come
        // gets its own row then (`mirrored_reply`).
        let bound: Vec<(String, usize)> = origin.iter().filter_map(|o| self.origins.get(o).map(|k| (o.clone(), *k))).collect();
        if !bound.is_empty() {
            for (o, k) in bound {
                if let std::collections::hash_map::Entry::Vacant(v) = self.ids.entry(k) {
                    v.insert(origin_row_id(&o));
                    self.rows_dirty = true;
                }
            }
            return;
        }
        // ---- dup1214 ---- Its origin is known, so its words prove nothing: an earlier row with the same words (another
        // `speak` call, a line with no provenance) is another line, and this copy is a row of its own.
        // A mirror that came first and found its words in such a row made none (`mirrored_reply`): the message's row
        // takes the mirror's words, as when the copy comes first.
        let Some(k) = self.heimdall_as(text, at_ms, false) else { return };
        self.ids.insert(k, origin_row_id(&origin[0]));
        for o in origin { self.origins.insert(o.clone(), k); }
        let last = self.last_mirror;
        for o in origin {
            if let Some(words) = self.unclaimed.remove(o) { self.mirrored_reply(&words, o, at_ms); }
        }
        self.last_mirror = last;
    }

    /// ---- dup1214 ---- `heimdall` for one of the relay's messages. With `by_words`, the same words earlier in the run
    /// are this message again only when they are no other message's row (two messages that say the same are two rows).
    /// Without it (the message's identity is known), always a row of its own. Its place, when it is a row.
    fn heimdall_as(&mut self, text: &str, at_ms: u64, by_words: bool) -> Option<usize> {
        let text = speak::drama3::without_delivery_tags(text);
        let text = text.trim();
        if text.is_empty() { return None; }
        let start = self.run_start.min(self.pi.len());
        let bound = |k: usize| self.filled.contains_key(&k) || self.origins.values().any(|v| *v == k);
        let same = by_words && (start..self.pi.len()).any(|k| !bound(k) && matches!(&self.pi[k].kind, ChatKind::Heimdall { text: t, .. } if ui::chat::same_text(t, text)));
        if same { return None; }
        self.pi.push(ChatEntry { at_ms, kind: ChatKind::Heimdall { text: text.to_string(), heard: Heard::Whole } });
        self.rows_dirty = true;
        Some(self.pi.len() - 1)
    }

    /// ---- dup1214 ---- The relay's message `origin` as its mirror gives it: the row its spoken copy made takes its
    /// words (one message, one row), else a row of its own as before.
    fn mirrored_reply(&mut self, answer: &str, origin: &str, at_ms: u64) {
        if let Some(k) = self.origins.get(origin).copied().filter(|k| self.filled.get(k).is_none_or(|by| by == origin)) {
            let words = speak::drama3::without_delivery_tags(answer);
            let trimmed = words.trim();
            if let Some(ChatEntry { kind: ChatKind::Heimdall { text, .. }, .. }) = self.pi.get_mut(k) {
                if !trimmed.is_empty() && text.as_str() != trimmed {
                    *text = trimmed.to_string();
                    self.rows_dirty = true;
                }
            }
            self.filled.insert(k, origin.to_owned());
            let row_id = origin_row_id(origin);
            if self.ids.get(&k) != Some(&row_id) {
                self.ids.insert(k, row_id);
                self.rows_dirty = true;
            }
            // The copy's other messages are rows of their own when their mirrors come.
            self.origins.retain(|o, row| *row != k || o == origin);
            self.last_mirror = Some(k);
            return;
        }
        // A message a spoken copy named is never found by its words; one not yet named may be an older build's copy of
        // itself, a line with no provenance.
        let named = self.named.contains(origin);
        match self.heimdall_as(answer, at_ms, !named) {
            Some(k) => {
                if named { self.ids.insert(k, origin_row_id(origin)); }
                self.origins.insert(origin.to_owned(), k);
                self.filled.insert(k, origin.to_owned());
                self.last_mirror = Some(k);
            }
            // Taken as that line by its words: if a copy naming this message comes later, the line was another one and
            // the copy is the message's row with these words.
            None => { if !answer.trim().is_empty() { self.unclaimed.insert(origin.to_owned(), answer.to_owned()); } }
        }
    }

    pub fn note(&mut self, at_ms: u64, id: &str, title: &str, detail: Detail) {
        let shape = shape(&detail);
        self.notes.insert(id.to_string(), (title.to_string(), detail));
        let next = ChatKind::Note { id: id.to_string(), title: title.to_string(), shape };
        if let Some(e) = self.pi.iter_mut().rev().find(|e| matches!(&e.kind, ChatKind::Note { id: i, .. } if i == id)) {
            if e.kind != next {
                e.kind = next;
                self.rows_dirty = true;
            }
            return;
        }
        self.pi.push(ChatEntry { at_ms, kind: next });
        self.rows_dirty = true;
    }

    fn answer(&mut self, id: &str, choice: &str) {
        if let Some(&i) = self.asks.get(id) {
            if let Some(ChatKind::Action { answer, .. }) = self.pi.get_mut(i).map(|e| &mut e.kind) {
                if answer.is_none() && !choice.trim().is_empty() {
                    *answer = Some(choice.trim().to_string());
                    self.rows_dirty = true;
                }
            }
        }
    }

    /// Toby's spoken words to Heimdall from `utterances` rows (time, text, decision outcome), oldest first: each sent
    /// row, with the `wait` rows just before it joined in front.
    /// `forced` is a send its model judged not for Heimdall (`utterances`).
    #[cfg(test)]
    pub fn voice_rows(rows: &[(u64, String, String)]) -> Vec<ChatEntry> {
        let rows: Vec<Utterance> = rows.iter().enumerate().map(|(k, (at, text, outcome))| Utterance { key: k.to_string(), at_ms: *at, text: text.clone(), outcome: outcome.clone(), source: "mic:".into() }).collect();
        Self::voice_rows_keyed(&rows).into_iter().map(|(e, _, _)| e).collect()
    }
    /// `voice_rows` with each row's id (`u` and the sent utterance's key: a `wait` joined in front of it later keeps
    /// it) and where it was said (`phone_voice` for the phone's live microphone, else `mac_voice`, by the sent line).
    pub fn voice_rows_keyed(rows: &[Utterance]) -> Vec<(ChatEntry, String, &'static str)> {
        let mut out = vec![];
        let mut waiting: Vec<(u64, &str)> = vec![];
        for u in rows {
            let at = &u.at_ms;
            match u.outcome.as_str() {
                "wait" => waiting.push((*at, &u.text)),
                // His lines the old call gate held (`held_in_call`, before night 1115) are his words too: shown, so
                // the panel never looks dead while he talks to Heimdall on a call (bug note 2026-11-14T11-58-47).
                // A line his wake key pushed through (`carried`, bug note 2026-12-06T21-17-22) reached the agent too.
                "send" | "forced" | "held_in_call" | "carried" => {
                    waiting.retain(|(w, _)| at.saturating_sub(*w) <= WAIT_JOIN_MS);
                    let start = waiting.first().map_or(*at, |(w, _)| *w);
                    let words: Vec<&str> = waiting.drain(..).map(|(_, t)| t).chain([u.text.as_str()]).map(str::trim).filter(|t| !t.is_empty()).collect();
                    if !words.is_empty() {
                        let via = if crate::phone_mic::is_phone_source(&u.source) { "phone_voice" } else { "mac_voice" };
                        out.push((ChatEntry { at_ms: start, kind: ChatKind::User(words.join(" ")) }, format!("u{}", u.key), via));
                    }
                }
                _ => waiting.clear(),
            }
        }
        out
    }

    /// Takes his typed messages sent since the last look and drops those the session file now holds (the same words,
    /// read at most `TYPED_SLACK_MS` before they were sent) or that waited `TYPED_WAIT_MS`.
    /// The session row that takes a typed row's place keeps its id (`carried`); each session row takes one only.
    /// Returns whether `typed` or `carried` changed.
    fn typed(&mut self, sent: Vec<(String, ChatEntry)>, failed: &[String], now_ms: u64) -> bool {
        let had_sent = !sent.is_empty();
        let before_len = self.typed.len();
        let before_carried = self.carried.len();
        self.typed.extend(sent);
        let pi = &self.pi;
        let carried = &mut self.carried;
        // ---- dup1214 ---- a row that carries its delivery id is that send's, whatever the words: the pending row goes,
        // and no other send takes it by its words (two identical sends keep their own ids, in order).
        let (ids, deliveries) = (&self.ids, &self.deliveries);
        self.typed.retain(|(id, e)| {
            if deliveries.contains_key(id) { return false; }
            let ChatKind::User(words) = &e.kind else { return false };
            let read = (pi.len().saturating_sub(64)..pi.len()).rev().find(|k| !carried.contains_key(k) && !ids.contains_key(k) && pi[*k].at_ms + TYPED_SLACK_MS >= e.at_ms
                && matches!(&pi[*k].kind, ChatKind::User(t) if t.trim() == words.trim()));
            if let Some(k) = read {
                if !failed.contains(id) { carried.insert(k, format!("t{id}")); }
                return false;
            }
            !failed.contains(id) && now_ms < e.at_ms + TYPED_WAIT_MS
        });
        let changed = had_sent || self.typed.len() != before_len || self.carried.len() != before_carried;
        if changed { self.rows_dirty = true; }
        changed
    }
    /// `via` of the row `id`: decided by `decide` the first time, then kept.
    fn via_of(&self, id: &str, decide: impl FnOnce() -> &'static str) -> &'static str {
        if let Some(v) = self.vias.borrow().get(id) { return v; }
        let v = decide();
        self.vias.borrow_mut().insert(id.to_owned(), v);
        v
    }

    /// ---- own1810 ---- The live app's history: worker rows only as verified direct (`direct_only`).
    pub(crate) fn live() -> Self { Self { direct_only: true, ..Self::default() } }
    /// ---- own1810 ---- A session row's place in the rows: `None` it is no row, else its ownership. A worker's row
    /// (started, finished, failed) T3 confirms nested is none; verified direct, `direct`; unknown or with no thread,
    /// none in the live app (`direct_only`) and shown without ownership elsewhere. Every other row shows as it is.
    fn shown_cached<'a>(&'a self, k: usize, e: &ChatEntry, surfaces: &mut HashMap<&'a str, Option<bool>>) -> Option<Option<&'static str>> {
        let worker = matches!(&e.kind, ChatKind::Action { kind, .. } if *kind != ActionKind::Question);
        match self.task_threads.get(&k).map(|t| *surfaces.entry(t.as_str()).or_insert_with(|| surface(t))) {
            Some(Some(false)) => None,
            Some(Some(true)) => Some(Some("direct")),
            _ if worker && self.direct_only => None,
            _ => Some(None),
        }
    }
    /// ---- names1215 ---- A worker's row (started, finished, failed) as shown: named with the Mac notch's public name
    /// for its thread (resolved in batch via `worker_names::resolve_many`) when T3 verifies it direct, else
    /// `UNNAMED_WORKER` (nested, unverified, no thread). `None` for every other row (shown as it is).
    fn worker_row(
        &self,
        k: usize,
        e: &ChatEntry,
        direct_rows: &HashMap<usize, (&str, u64)>,
        names: &HashMap<(&str, u64), String>,
    ) -> Option<ChatEntry> {
        let ChatKind::Action { kind, answer, .. } = &e.kind else { return None };
        if *kind == ActionKind::Question { return None; }
        let name = direct_rows
            .get(&k)
            .and_then(|key| names.get(key))
            .cloned()
            .unwrap_or_else(|| UNNAMED_WORKER.to_owned());
        Some(ChatEntry { at_ms: e.at_ms, kind: ChatKind::Action { kind: *kind, text: name, answer: answer.clone() } })
    }
    /// ---- names1215 ---- `live` reading its names from `data`'s store.
    pub(crate) fn live_in(data: &Path) -> Self { Self { names_at: Some(data.to_path_buf()), ..Self::live() } }
    /// ---- names1215 ---- History v1's reader of one past day: names from `data`'s store.
    pub(crate) fn past_in(data: &Path) -> Self { Self { names_at: Some(data.to_path_buf()), ..Self::default() } }
    /// ---- own1810 ---- The worker threads whose rows the live app hides only because T3's record does not know them
    /// yet (`direct_only`), once each: what `needs_pass` asks about between passes. Empty outside the live app.
    #[cfg(test)]
    pub(crate) fn unverified(&self) -> Vec<String> {
        if !self.direct_only { return vec![]; }
        let mut v: Vec<&str> = self.task_threads.values().map(String::as_str).collect();
        v.sort_unstable();
        v.dedup();
        v.into_iter().filter(|t| surface(t).is_none()).map(str::to_owned).collect()
    }

    /// The conversation from `since_ms`, oldest first, at most `MAX_ROWS`.
    #[cfg(test)]
    pub fn rows(&self, since_ms: u64) -> Vec<ChatEntry> {
        self.rows_with_ids(since_ms).0.into_iter().map(|r| r.entry).collect()
    }
    /// `rows` with each row's id and `via`, and how many older rows of the day were left out (`MAX_ROWS`). The one
    /// source of both the Mac panel and the phone's chat.
    pub fn rows_with_ids(&self, since_ms: u64) -> (Vec<ChatRow>, usize) {
        let (rows, cut, _) = self.rows_with_ids_and_unverified(since_ms);
        (rows, cut)
    }
    /// `rows_with_ids` together with the unverified worker threads from the same `surface` pass, so `start()` never
    /// queries T3's surface map twice on one pass.
    fn rows_with_ids_and_unverified(&self, since_ms: u64) -> (Vec<ChatRow>, usize, Vec<String>) {
        let (mut all, unverified) = self.rows_uncut_with_unverified(since_ms);
        let cut = all.len().saturating_sub(MAX_ROWS);
        all.drain(..cut);
        (all, cut, unverified)
    }
    /// ---- sync1214 ---- `rows_with_ids` before its `MAX_ROWS` cut: every row from `since_ms`, oldest first (History
    /// v1's day reader, `chat_sync/source.rs`, needs a whole day).
    pub(crate) fn rows_uncut(&self, since_ms: u64) -> Vec<ChatRow> {
        self.rows_uncut_with_unverified(since_ms).0
    }
    fn rows_uncut_with_unverified(&self, since_ms: u64) -> (Vec<ChatRow>, Vec<String>) {
        // A forced wake the relay left unanswered: the spoken row holding it is not Toby's turn.
        let skip: Vec<u64> = self.forced.iter().filter(|f| self.unanswered.iter().any(|(before, w)| before < *f && *f <= w))
            .filter_map(|f| self.voice.iter().rev().find(|e| e.at_ms <= *f).map(|e| e.at_ms)).collect();
        let mut all: Vec<ChatRow> = vec![];
        // Session rows: a stable key; the id of the typed row it took the place of (or one kept from before a
        // restart), else the key.
        let mut seen: HashMap<String, usize> = HashMap::new();
        let mut surfaces: HashMap<&str, Option<bool>> = HashMap::new();
        // Pre-collect unique direct worker `(thread, day)` pairs so `worker_names::resolve_many` checks the notch
        // once per pass instead of once per unique thread.
        let mut direct_rows: HashMap<usize, (&str, u64)> = HashMap::new();
        let mut direct_requests: Vec<(&str, u64)> = Vec::new();
        let mut direct_seen: std::collections::HashSet<(&str, u64)> = std::collections::HashSet::new();
        for (k, e) in self.pi.iter().enumerate() {
            if !matches!(&e.kind, ChatKind::Action { kind, .. } if *kind != ActionKind::Question) {
                continue;
            }
            if self.shown_cached(k, e, &mut surfaces) == Some(Some("direct")) {
                if let Some(thread) = self.task_threads.get(&k) {
                    let key = (thread.as_str(), day_start(e.at_ms));
                    direct_rows.insert(k, key);
                    if direct_seen.insert(key) {
                        direct_requests.push(key);
                    }
                }
            }
        }
        let resolved_names = if direct_requests.is_empty() {
            HashMap::new()
        } else {
            crate::worker_names::resolve_many(self.names_at.as_deref(), &direct_requests)
        };
        for (k, e) in self.pi.iter().enumerate() {
            let key = stable_key(e, &mut seen);
            // ---- own1810 ---- a confirmed nested worker's start or end is no row (nor an unverified one in the live
            // app); a verified direct one says so.
            let Some(ownership) = self.shown_cached(k, e, &mut surfaces) else { continue };
            // ---- names1215 ---- a worker's row is named only from the notch, and only when direct.
            let named = self.worker_row(k, e, &direct_rows, &resolved_names);
            let e = named.as_ref().unwrap_or(e);
            let marked = self.phone_marks.borrow().get(&key).cloned();
            let id = self.ids.get(&k).or_else(|| self.carried.get(&k)).cloned().or_else(|| marked.clone()).unwrap_or_else(|| key.clone());
            let via = match &e.kind {
                ChatKind::User(t) => Some(self.via_of(&id, || if marked.is_some() { "phone_typed" } else { typed_via(t, e.at_ms, id.strip_prefix('t')) })),
                _ => None,
            };
            if via == Some("phone_typed") && marked.is_none() {
                self.phone_marks.borrow_mut().insert(key, id.clone());
                self.marks_changed.set(true);
            }
            all.push(ChatRow { id, via, entry: e.clone(), ownership });
        }
        for (k, e) in self.voice.iter().enumerate() {
            if skip.contains(&e.at_ms) { continue; }
            let (id, via) = self.voice_ids.get(k).map_or_else(|| (format!("v{}.{k}", e.at_ms), "mac_voice"), |(id, via)| (id.clone(), *via));
            all.push(ChatRow { id, via: Some(via), entry: e.clone(), ownership: None });
        }
        for (echo, e) in &self.typed {
            let id = format!("t{echo}");
            let via = match &e.kind { ChatKind::User(t) => Some(self.via_of(&id, || typed_via(t, e.at_ms, Some(echo)))), _ => None };
            all.push(ChatRow { id, via, entry: e.clone(), ownership: None });
        }
        all.retain(|r| r.entry.at_ms >= since_ms);
        all.sort_by_key(|r| r.entry.at_ms);
        let mut unverified: Vec<String> = if self.direct_only {
            surfaces.into_iter().filter_map(|(t, v)| v.is_none().then(|| t.to_owned())).collect()
        } else {
            vec![]
        };
        unverified.sort_unstable();
        (all, unverified)
    }

}

// ---------------------------------------------------------------- the live reader

struct Live {
    history: History,
    /// The session file read so far, and where the next read starts.
    session: Option<PathBuf>,
    offset: u64,
    partial: Vec<u8>,
    /// Today's local midnight.
    day: u64,
    sent: Vec<ChatEntry>,
}

/// Notices with a detail kept for pulling out, by id, oldest first: today's from the session file and every one shown
/// since launch. Their own small lock (the reader's file and database work never holds it), never cleared by a new
/// day or a rewritten session file, at most `MAX_NOTES`.
const MAX_NOTES: usize = 300;
fn notes() -> &'static Mutex<Vec<(String, String, Detail)>> {
    static NOTES: OnceLock<Mutex<Vec<(String, String, Detail)>>> = OnceLock::new();
    NOTES.get_or_init(|| Mutex::new(vec![]))
}

fn keep_note(id: &str, title: &str, detail: &Detail) {
    let mut n = notes().lock().unwrap_or_else(|e| e.into_inner());
    n.retain(|(i, _, _)| i != id);
    n.push((id.to_string(), title.to_string(), detail.clone()));
    let over = n.len().saturating_sub(MAX_NOTES);
    n.drain(..over);
}

/// A notice's title and detail by id: what pulling it out keeps.
pub fn note_detail(id: &str) -> Option<(String, Detail)> {
    notes().lock().unwrap_or_else(|e| e.into_inner()).iter().rev().find(|(i, _, _)| i == id).map(|(_, t, d)| (t.clone(), d.clone()))
}

/// A notice with a detail shown on the island now (`mcp_actions::Sink::notice`): kept for pulling out at once, before
/// the session file records it.
pub fn shown_note(id: &str, title: &str, detail: &Detail) {
    keep_note(id, title, detail);
}

/// The relay's tool calls not yet read (name, arguments, result, when), at most `MAX_RELAY_CALLS`.
type RelayCall = (String, Value, Result<String, String>, u64, Option<String>);
const MAX_RELAY_CALLS: usize = 200;
fn relay_calls() -> &'static Mutex<Vec<RelayCall>> {
    static CALLS: OnceLock<Mutex<Vec<RelayCall>>> = OnceLock::new();
    CALLS.get_or_init(|| Mutex::new(vec![]))
}

/// A Heimdall tool call the relay just made (`emergency::AppSide::tool_call`): the reader shows it on its next look,
/// as the rows Pi's own call would make.
pub fn relay_call(name: &str, args: &Value, result: &Result<String, String>, at_ms: u64) {
    relay_call_as(name, args, result, at_ms, None)
}
/// ---- dup1214 ---- `relay_call` naming the call (`speak_call`, `emergency::Own`): one row per call.
pub fn relay_call_as(name: &str, args: &Value, result: &Result<String, String>, at_ms: u64, call: Option<&str>) {
    let mut calls = relay_calls().lock().unwrap_or_else(|e| e.into_inner());
    calls.push((name.to_string(), args.clone(), result.clone(), at_ms, call.map(str::to_owned)));
    let over = calls.len().saturating_sub(MAX_RELAY_CALLS);
    calls.drain(..over);
}

/// His typed messages sent and not yet read by the reader (id, row), and the IDs of those whose send failed.
type TypedSent = (Vec<(String, ChatEntry)>, Vec<String>);
#[cfg(not(test))]
fn with_typed<R>(f: impl FnOnce(&mut TypedSent) -> R) -> R {
    static T: OnceLock<Mutex<TypedSent>> = OnceLock::new();
    f(&mut T.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner()))
}
/// Tests run side by side: each thread its own (a typed send in one must not show in another's reader).
#[cfg(test)]
fn with_typed<R>(f: impl FnOnce(&mut TypedSent) -> R) -> R {
    thread_local! { static T: std::cell::RefCell<TypedSent> = Default::default(); }
    T.with(|t| f(&mut t.borrow_mut()))
}
/// How long a typed row waits for the session file before it goes (a send that never reached it).
const TYPED_WAIT_MS: u64 = 10 * 60_000;
/// The session file's copy of a typed message may carry a time this much before the moment it was sent.
const TYPED_SLACK_MS: u64 = 5_000;
/// Wakes the reader at once (it otherwise looks every `POLL`).
fn wake() -> &'static (crossbeam_channel::Sender<()>, crossbeam_channel::Receiver<()>) {
    static W: OnceLock<(crossbeam_channel::Sender<()>, crossbeam_channel::Receiver<()>)> = OnceLock::new();
    W.get_or_init(|| crossbeam_channel::bounded(1))
}

/// Until when the reader re-reads his spoken lines although the session file did not grow (`voice_decided`).
static VOICE_UNTIL_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// How long after a decision the reader keeps looking (the decision's archive write is queued, so the first look may
/// come before it lands).
const VOICE_LOOK_MS: u64 = 4_000;
/// 16 Nov (Toby on the phone: "it only updates when you resend it"): the decider just recorded a verdict on one of his
/// lines. His spoken words come from the archive, but the reader re-read them only when the agent's session file
/// grew, which is when the agent answers: his line reached the chat together with the reply, ~6 s late on the
/// phone. Now the reader looks at once and for `VOICE_LOOK_MS` after.
pub fn voice_decided(now_ms: u64) {
    VOICE_UNTIL_MS.fetch_max(now_ms + VOICE_LOOK_MS, std::sync::atomic::Ordering::AcqRel);
    let _ = wake().0.try_send(());
}
fn voice_pending(now_ms: u64) -> bool { now_ms < VOICE_UNTIL_MS.load(std::sync::atomic::Ordering::Acquire) }

/// Toby just sent `text` (`Tools::window_action`): the pulled-down notch shows it now, before the agent has it (bug
/// note 2026-11-01T00-20-27); the session file's copy takes its place.
pub fn typed_pending(id: &str, text: &str) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    with_typed(|t| t.0.push((id.to_string(), ChatEntry { at_ms: agent::now_ms(), kind: ChatKind::User(text.to_string()) })));
    let _ = wake().0.try_send(());
}
/// The typed message `id` was not sent after all: its row goes.
pub fn typed_failed(id: &str) {
    with_typed(|t| t.1.push(id.to_string()));
    let _ = wake().0.try_send(());
}

/// Typed messages that came from the phone (`remote::Live::text_turn`): their echo id, words and when, so their rows
/// say `phone_typed`. Kept `TYPED_WAIT_MS`, at most 64; lost on a restart (the row then reads `mac_typed`).
fn phone_typed() -> &'static Mutex<Vec<(String, String, u64)>> {
    static P: OnceLock<Mutex<Vec<(String, String, u64)>>> = OnceLock::new();
    P.get_or_init(|| Mutex::new(vec![]))
}
/// A typed turn from the phone, sent under `echo` (its words in the agent's session file as a typed message).
pub fn from_phone(echo: &str, text: &str) {
    from_phone_at(echo, text, agent::now_ms());
}
fn from_phone_at(echo: &str, text: &str, now: u64) {
    let mut p = phone_typed().lock().unwrap_or_else(|e| e.into_inner());
    p.retain(|(_, _, at)| now.saturating_sub(*at) < TYPED_WAIT_MS);
    p.push((echo.to_string(), text.trim().to_string(), now));
    let over = p.len().saturating_sub(64);
    p.drain(..over);
}
/// Where a typed row of Toby's came from: a push-to-talk transcript carries the phone's tag (`remote::phone_tag`);
/// a typed turn from the phone is known by its echo or its words and time (`from_phone`); anything else was typed at
/// the Mac.
fn typed_via(text: &str, at_ms: u64, echo: Option<&str>) -> &'static str {
    if crate::remote::said_on_phone(text.trim_start()).is_some() { return "phone_voice"; }
    let p = phone_typed().lock().unwrap_or_else(|e| e.into_inner());
    let phone = p.iter().any(|(e, t, at)| echo == Some(e.as_str()) || (t == text.trim() && at_ms.abs_diff(*at) <= TYPED_WAIT_MS));
    if phone { "phone_typed" } else { "mac_typed" }
}

/// A row as the phone's chat takes it (PROTOCOL.md "One chat with the Mac"): `{id, at, kind, text, via?, heard?,
/// action?, note?}`.
pub fn row_json(r: &ChatRow) -> Value {
    use serde_json::json;
    let mut v = match &r.entry.kind {
        // Attachment v1: a phone attachment turn's words and file count only, never paths on this Mac or a document's
        // text (remote/attachments.rs `phone_safe`); the live chat and History v1 both read rows here.
        ChatKind::User(t) => json!({"kind": "toby", "text": crate::remote::attachments::phone_safe(t)}),
        ChatKind::Heimdall { text, heard } => json!({"kind": "heimdall", "text": text,
            "heard": match heard { Heard::Whole => "whole", Heard::Cut => "cut", Heard::Never => "never" }}),
        ChatKind::Action { kind, text, answer } => {
            let mut a = json!({"kind": action_name(kind)});
            // ---- leak1742 ---- a worker's row names it, and how it ended only from `TASK_DETAILS`; an `ask` card's
            // row is Heimdall's question and carries none.
            if *kind != ActionKind::Question {
                a["worker"] = worker_name(text).into();
                if let Some(d) = task_detail(&r.id).and_then(|d| crate::worker_names::clean(d, crate::worker_names::DETAIL_CHARS)) { a["detail"] = d.into(); }
                if let Some(o) = r.ownership { a["ownership"] = o.into(); }
            }
            if let Some(answer) = answer { a["answer"] = answer.clone().into(); }
            json!({"kind": "action", "text": text, "action": a})
        }
        ChatKind::Note { id, title, shape } => json!({"kind": "note", "text": title, "note": {"id": id, "title": title,
            "shape": match shape { NoteShape::Text => "text", NoteShape::Table => "table", NoteShape::Svg => "svg", NoteShape::Image => "image" }}}),
    };
    v["id"] = r.id.clone().into();
    v["at"] = r.entry.at_ms.into();
    if let Some(via) = r.via { v["via"] = via.into(); }
    v
}
/// The day as the phone names it: local `YYYY-MM-DD` of `day_ms`.
pub fn day_name(day_ms: u64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_millis_opt(day_ms as i64).single().map_or_else(String::new, |t| t.format("%Y-%m-%d").to_string())
}
/// Deduplicates chat rows by `id`, keeping the last occurrence in the slot of the first.
fn unique_rows(rows: &[ChatRow]) -> Vec<&ChatRow> {
    let mut index: HashMap<&str, usize> = HashMap::with_capacity(rows.len());
    let mut out: Vec<&ChatRow> = Vec::with_capacity(rows.len());
    for r in rows {
        if let Some(&i) = index.get(r.id.as_str()) {
            out[i] = r;
        } else {
            index.insert(r.id.as_str(), out.len());
            out.push(r);
        }
    }
    out
}

/// What the phone is told for the conversation going from (`old_day`, `old`) to (`day`, `new`, `older` rows left out):
/// a `chat` snapshot for a new day (or the first look; at most `remote::CHAT_BYTES`, as a new client's), else one
/// `chat_upsert` per new or changed row and one `chat_remove` per row gone, by id. A row that only rolled out of the
/// window (`older` rows left out, and it is no newer than the oldest kept) is not removed: the phone's chat keeps it
/// (review finding 9). Rows are deduplicated by `id` (keeping the last) so reconnects and diffs never repeat an id.
pub fn chat_events(old_day: Option<u64>, old: &[ChatRow], day: u64, new: &[ChatRow], older: usize) -> Vec<(&'static str, Value)> {
    use serde_json::json;
    let new = unique_rows(new);
    if old_day != Some(day) {
        return vec![("chat", crate::remote::chat_capped(day_name(day).into(), new.into_iter().map(row_json).collect(), older as u64))];
    }
    let old = unique_rows(old);
    let was: HashMap<&str, &ChatRow> = old.iter().copied().map(|r| (r.id.as_str(), r)).collect();
    let now: std::collections::HashSet<&str> = new.iter().copied().map(|r| r.id.as_str()).collect();
    let oldest_kept = new.first().map(|r| r.entry.at_ms);
    let rolled_out = |r: &ChatRow| older > 0 && oldest_kept.is_some_and(|first| r.entry.at_ms <= first);
    let mut out: Vec<(&'static str, Value)> = old.into_iter().filter(|r| !now.contains(r.id.as_str()) && !rolled_out(r)).map(|r| ("chat_remove", json!({"id": r.id}))).collect();
    out.extend(new.into_iter().filter(|r| was.get(r.id.as_str()).is_none_or(|o| **o != **r)).map(|r| ("chat_upsert", json!({"row": row_json(r)}))));
    out
}

/// Replies withdrawn live (their words and when), waiting for their record in the session file.
fn withdrawals() -> &'static Mutex<Vec<(String, u64)>> {
    static W: OnceLock<Mutex<Vec<(String, u64)>>> = OnceLock::new();
    W.get_or_init(|| Mutex::new(vec![]))
}
/// How long a withdrawal waits for its reply's record.
const WITHDRAW_WAIT_MS: u64 = 120_000;

/// The reply with `text` never reached Toby after all (`Tools::final_dropped`, a held line dropped): marked so once its record is read
/// (it usually is not yet: the reader looks every `POLL`).
pub fn withdrawn(text: &str) {
    let text = speak::drama3::without_delivery_tags(text);
    withdrawals().lock().unwrap_or_else(|e| e.into_inner()).push((text, agent::now_ms()));
}

fn session_path(data: &Path) -> Option<PathBuf> {
    let pointer = data.join("agent/active-session.json");
    let path: PathBuf = serde_json::from_slice(&std::fs::read(pointer).ok()?).ok()?;
    path.starts_with(data).then_some(path)
}

/// Toby's addressed utterances from `after_ms` (exclusive), oldest first, on his Mac microphones and the phone's live
/// microphone (point 9: the same conversation): outcome `forced` for a send its model judged not for Heimdall, and
/// `carried` for a line its decision kept that his wake key pushed through (bug note 2026-12-06T21-17-22).
fn utterances(archive: &Path, after_ms: u64) -> Vec<Utterance> {
    if !archive.join(heimdall_archive::store::INDEX).exists() {
        return vec![];
    }
    let Ok(db) = heimdall_archive::store::read_index(archive) else { return vec![] };
    let _ = db.busy_timeout(Duration::from_millis(500));
    utterances_on(&db, after_ms).unwrap_or_default()
}
/// `utterances` on an open index connection; an error when the query cannot be prepared or a step fails (rows whose
/// columns it cannot read are left out, as before).
fn utterances_on(db: &rusqlite::Connection, after_ms: u64) -> rusqlite::Result<Vec<Utterance>> {
    let (owner_row, legacy_owner) = heimdall_archive::store::chat_predicate(db)?;
    let mut q = db.prepare(&format!(
        "SELECT wall_ms, text, CASE WHEN json_extract(decision,'$.outcome')='send' AND json_extract(decision,'$.choice')='not_for_heimdall' \
         THEN 'forced' WHEN json_extract(decision,'$.carried') IS NOT NULL AND coalesce(json_extract(decision,'$.outcome'),'')<>'send' \
         THEN 'carried' ELSE coalesce(json_extract(decision,'$.outcome'),'') END, session || ':' || id, source_id FROM utterances \
         WHERE wall_ms > ?1 AND {owner_row} ORDER BY wall_ms",
    ))?;
    // ---- vread1214 ---- A failed step is the read's error, not a row left out: on a kept connection `prepare` uses
    // the schema it already holds, so a table renamed or dropped by another connection fails only at the first step
    // (SQLite re-prepares, then gives "no such table"), and `flatten` read that as no rows and kept the connection.
    // A row whose columns cannot be read is still left out, as before.
    let mut rows = q.query(rusqlite::params![after_ms as i64, legacy_owner])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let row = (|| -> rusqlite::Result<Utterance> { Ok(Utterance {
            at_ms: r.get::<_, i64>(0)?.max(0) as u64, text: r.get::<_, Option<String>>(1)?.unwrap_or_default(), outcome: r.get::<_, String>(2)?,
            key: r.get::<_, String>(3)?, source: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
        }) })();
        if let Ok(u) = row { out.push(u); }
    }
    Ok(out)
}

/// ---- vread1214 ---- The reader's own index connection and what it last read through it. Before, every look that
/// found the session file grown opened a new read connection and re-read the whole day's spoken lines, though most
/// growth is the agent's own records and the archive had not changed. Now the connection stays open and the day is
/// re-read only when the archive may have changed: its index is another file at the path (replaced, restored), or
/// `PRAGMA data_version` moved (any commit by another connection or process: a new line, a decision, a Forget's
/// delete), or a decision was just recorded (`voice_pending`), or the last read failed. It lives in `History`, so a new
/// day, another session file or a rewritten one drops it with the rows it read. It keeps no text: the rows read stay
/// where they always were (`History::voice`). The connection holds no transaction between looks (each statement ends
/// before `voice_since` returns), so it never pins the index's WAL.
pub(crate) struct VoiceRead {
    db: rusqlite::Connection,
    /// The index file it was opened on (device, inode) and the `after_ms` it read from.
    file: (u64, u64),
    after_ms: u64,
    /// `PRAGMA data_version` when its rows were read.
    version: i64,
}

/// The index file's identity: another file at the path is another archive.
fn index_identity(archive: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(archive.join(heimdall_archive::store::INDEX)).ok().map(|m| (m.dev(), m.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = archive;
        None
    }
}

/// His spoken lines from `after_ms`, as `utterances` reads them, through `cache`; None when the archive cannot have
/// changed since `cache` read them (the rows already shown stand). `force` re-reads although nothing moved. No index:
/// none, and the connection goes. An error: none, as `utterances` gives, and the connection goes (the next look opens
/// a fresh one and reads again).
fn voice_since(cache: &mut Option<VoiceRead>, archive: &Path, after_ms: u64, force: bool) -> Option<Vec<Utterance>> {
    let held = cache.take();
    // No identity: no index (gone, or never written) — nothing to show, nothing kept open.
    let Some(file) = index_identity(archive) else { return Some(vec![]) };
    let (db, last) = match held.filter(|c| c.file == file && c.after_ms == after_ms) {
        Some(c) => (c.db, Some(c.version)),
        None => {
            let Ok(db) = heimdall_archive::store::read_index(archive) else { return Some(vec![]) };
            let _ = db.busy_timeout(Duration::from_millis(500));
            (db, None)
        }
    };
    // Taken before the read: a commit landing between the two moves it again, so the next look reads once more.
    let Ok(version) = db.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0)) else { return Some(vec![]) };
    if !force && last == Some(version) {
        *cache = Some(VoiceRead { db, file, after_ms, version });
        return None;
    }
    let Ok(rows) = utterances_on(&db, after_ms) else { return Some(vec![]) };
    *cache = Some(VoiceRead { db, file, after_ms, version });
    Some(rows)
}

impl Live {
    /// Reads what was added since the last look; returns whether the conversation may have changed.
    fn refresh(&mut self, data: &Path, now_ms: u64) -> bool {
        let day = day_start(now_ms);
        // ---- t3native ---- Heimdall T3 reads its own record (`crate::record`): the record's cursor stands for the size,
        // and no session file is opened.
        let path = if crate::edition::RELAY_ONLY { None } else { session_path(data) };
        // Review 20 Nov, F04: the record's change token (every landed append), not its newest time.
        let size = if crate::edition::RELAY_ONLY { crate::record::generation() }
            else { path.as_ref().and_then(|p| std::fs::metadata(p).ok()).map_or(0, |m| m.len()) };
        let mut reset = false;
        // A new day, another session file, or one rewritten shorter (rotated past its size limit): read it again.
        if day != self.day || path != self.session || size < self.offset {
            // The live app's filter stays with the reader across a new day or file (own1810).
            self.history = History { direct_only: self.history.direct_only, names_at: self.history.names_at.take(), ..History::default() };
            *self.history.phone_marks.borrow_mut() = load_marks(data, day);
            self.offset = 0;
            self.partial.clear();
            self.session = path.clone();
            self.day = day;
            reset = true;
        }
        // The relay's calls are read after the file (its held input, which starts the run, is in the file first).
        self.history.rows_dirty = false;
        let relay = std::mem::take(&mut *relay_calls().lock().unwrap_or_else(|e| e.into_inner()));
        let (typed, failed) = with_typed(std::mem::take);
        let voice_due = voice_pending(now_ms);
        if !reset && size == self.offset && relay.is_empty() && !voice_due {
            return self.history.typed(typed, &failed, now_ms);
        }
        let mut read_any = false;
        if crate::edition::RELAY_ONLY && size != self.offset {
            let entries = crate::record::read_changed("chat", self.offset == 0);
            self.offset = size;
            read_any = !entries.is_empty();
            for e in &entries { self.history.entry(e, self.day); }
        }
        if let Some(p) = path.as_ref().filter(|_| size != self.offset) {
            if let Ok(mut f) = std::fs::File::open(p) {
                if f.seek(SeekFrom::Start(self.offset)).is_ok() {
                    let mut buf = vec![];
                    if let Ok(n) = f.take(size - self.offset).read_to_end(&mut buf) {
                        self.offset += n as u64;
                        self.partial.extend_from_slice(&buf);
                        let complete = self.partial.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
                        let lines: Vec<u8> = self.partial.drain(..complete).collect();
                        for line in lines.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
                            if let Ok(e) = serde_json::from_slice::<Value>(line) {
                                read_any = true;
                                self.history.entry(&e, self.day);
                            }
                        }
                    }
                }
            }
        }
        for (name, args, result, at_ms, call) in &relay {
            if *at_ms >= self.day {
                self.history.relay_call_as(name, args, result, *at_ms, call.as_deref());
            }
        }
        self.history.typed(typed, &failed, now_ms);
        // His words: re-read the recent ones whole (a `wait` may be joined by the `send` that follows it).
        // ---- vread1214 ---- only when the archive may have changed (`VoiceRead`); else the rows read stand.
        // Skip the archive stat/pragma check on no-op journal bumps (tool calls, crewmates, dropped reoffers).
        let mut voice_changed = false;
        if reset || read_any || !relay.is_empty() || voice_due {
            if let Some(rows) = voice_since(&mut self.history.voice_read, &data.join("archive"), self.day.saturating_sub(1), voice_due) {
                let keyed = History::voice_rows_keyed(&rows);
                let voice_ids: Vec<(String, &'static str)> = keyed.iter().map(|(_, id, via)| (id.clone(), *via)).collect();
                let voice: Vec<ChatEntry> = keyed.into_iter().map(|(e, _, _)| e).collect();
                let forced: Vec<u64> = rows.iter().filter(|u| u.outcome == "forced").map(|u| u.at_ms).collect();
                if voice_ids != self.history.voice_ids || voice != self.history.voice || forced != self.history.forced {
                    self.history.voice_ids = voice_ids;
                    self.history.voice = voice;
                    self.history.forced = forced;
                    voice_changed = true;
                }
            }
        }
        // Notices read, kept for pulling out; withdrawals whose reply is in now (or that waited too long), applied.
        for (id, (title, detail)) in self.history.notes.drain() {
            keep_note(&id, &title, &detail);
        }
        let pending = std::mem::take(&mut *withdrawals().lock().unwrap_or_else(|e| e.into_inner()));
        let left: Vec<(String, u64)> = pending
            .into_iter()
            .filter(|(text, at)| {
                if self.history.mark(text, Heard::Never, at.saturating_sub(WITHDRAW_WAIT_MS)) {
                    false
                } else {
                    now_ms < at + WITHDRAW_WAIT_MS
                }
            })
            .collect();
        withdrawals().lock().unwrap_or_else(|e| e.into_inner()).extend(left);
        reset || self.history.rows_dirty || voice_changed
    }
}

/// The day's phone-typed marks (`History::phone_marks`), in the data folder: `{"day": <ms>, "marks": {key: id}}`.
const PHONE_MARKS: &str = "chat-phone-typed.json";
/// The marks kept for `day` (none for another day, a missing or unreadable file).
fn load_marks(data: &Path, day: u64) -> HashMap<String, String> {
    let Some(v) = std::fs::read(data.join(PHONE_MARKS)).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { return HashMap::new() };
    if v["day"].as_u64() != Some(day) { return HashMap::new(); }
    v["marks"].as_object().map(|m| m.iter().filter_map(|(k, id)| Some((k.clone(), id.as_str()?.to_owned()))).collect()).unwrap_or_default()
}
impl Live {
    /// Saves the day's phone-typed marks when one was added (through a temporary file renamed over it).
    fn save_marks(&self, data: &Path) {
        if !self.history.marks_changed.replace(false) { return; }
        let v = serde_json::json!({"day": self.day, "marks": *self.history.phone_marks.borrow()});
        let (file, tmp) = (data.join(PHONE_MARKS), data.join(format!("{PHONE_MARKS}.{}.tmp", std::process::id())));
        if let Err(e) = std::fs::write(&tmp, v.to_string()).and_then(|_| std::fs::rename(&tmp, &file)) {
            eprintln!("chat: phone-typed marks not saved: {e}");
        }
    }
}

/// Starts the reader: today's conversation now, then whenever the session file grows, sent to the island whole. The
/// reader's state is its thread's own.
pub fn start(data: &Path, ui: ui::Ui) {
    let data = data.to_path_buf();
    // ---- own1810 ---- the live app's reader: from its first pass, no worker row before T3 verifies it direct.
    let mut l = Live { history: History::live_in(&data), session: None, offset: 0, partial: vec![], day: 0, sent: vec![] };
    // What the phone was given (point 9): the day and its rows, by id.
    let mut published: (Option<u64>, Vec<ChatRow>) = (None, vec![]);
    // ---- own1810 ---- the worker threads those rows hid as unknown: looked up again each pass until T3 knows them.
    let mut unverified: Vec<String> = vec![];
    // ---- night1208 journal ---- bug note 2026-12-07T22-28-34: a conversation line landing in the journal wakes the
    // reader now; the poll stays for everything else it watches (and reads nothing while nothing changed).
    if crate::edition::RELAY_ONLY { crate::record::on_readable(|| { let _ = wake().0.try_send(()); }); }
    crate::islands::subscribe(|e| {
        if let crate::islands::IslandsEvent::Changed(all) = e { names_changed(all) }
    });
    let spawned = std::thread::Builder::new().name("heimdall-chat".into()).spawn(move || loop {
        let changed = l.refresh(&data, agent::now_ms());
        l.save_marks(&data);
        // Nothing new since the last look, this day already given out and no hidden worker verified since: the rows
        // would come out the same.
        // ---- names1215 ---- or a job island's name or privacy moved: a worker's row is named again (same id). A
        // binding's verdict (direct, nested, dropped) moves it too, with no island file changing.
        if let Some(h) = crate::islands::host() { bindings_changed(&h.bindings.all()); }
        let renamed = NAMES_MOVED.swap(false, std::sync::atomic::Ordering::AcqRel);
        if !needs_pass(changed, published.0 == Some(l.day), &unverified) && !renamed {
            let _ = wake().1.recv_timeout(POLL);
            continue;
        }
        // names1215: past days' kept names follow a rename too (History v1's stamps of those days move).
        if renamed { crate::worker_names::refresh(&data); }
        // Unverified threads come from the same `surface` pass as the rows: a thread verified in between is either
        // already included in `rows` or kept in `unverified` for the next pass, without querying T3 twice.
        let (rows, older, next_unverified) = l.history.rows_with_ids_and_unverified(l.day);
        unverified = next_unverified;
        let entries: Vec<ChatEntry> = rows.iter().map(|r| r.entry.clone()).collect();
        if entries != l.sent {
            l.sent = entries.clone();
            ui.send(ui::UiUpdate::Chat(entries));
        }
        if published.0 != Some(l.day) || published.1 != rows {
            let events = chat_events(published.0, &published.1, l.day, &rows, older);
            let (ups, gone) = (events.iter().filter(|(k, _)| *k == "chat_upsert").count(), events.iter().filter(|(k, _)| *k == "chat_remove").count());
            if published.0 != Some(l.day) {
                eprintln!("chat: {} {} rows{} to the phone's chat", day_name(l.day), rows.len(), if older > 0 { format!(" ({older} older left out)") } else { String::new() });
            } else if ups + gone > 0 {
                eprintln!("chat: {ups} upsert(s), {gone} removal(s); {} rows", rows.len());
            }
            for (kind, args) in events { crate::remote::publish(kind, args); }
            published = (Some(l.day), rows);
        }
        let _ = wake().1.recv_timeout(POLL);
    });
    if let Err(e) = spawned {
        eprintln!("island: the conversation reader did not start: {e}");
    }
}

/// ---- names1215 ---- Set when the job islands' names moved (`names_changed`): the reader names its worker rows again.
static NAMES_MOVED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static NAMES_SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// ---- names1215 ---- The bindings' part (`bindings_changed`), kept apart from the islands' (`NAMES_SEEN`).
static BINDINGS_SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// FNV-1a over `parts`, each closed by a zero byte.
fn fnv(h: &mut u64, parts: &[&str]) {
    for b in parts.iter().flat_map(|p| p.bytes().chain([0])) { *h ^= b as u64; *h = h.wrapping_mul(0x0100_0000_01b3); }
}
/// ---- names1215 ---- A hash of what the notch's public worker names depend on in an islands snapshot (`islands::
/// IslandsEvent::Changed`), as `islands::names::proof` reads it: each island's id, bound thread, title, whether it is
/// held back (nested, unverified, hidden, or hidden before it was nested: `KEPT_HIDDEN_KEY`) and whether it is a job
/// island (`remote_jobs::is_job`: its preset, list or state). Any other change (a stage, a summary, progress) wakes
/// nothing. Runs on the islands watcher's thread; reads no file.
fn names_signature(all: &[(String, serde_json::Map<String, Value>)]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for (id, o) in all {
        let Some(thread) = crate::islands::names::thread_of(o) else { continue };
        let title = o.get("title").and_then(Value::as_str).unwrap_or("");
        let held = crate::islands::surface::nested(o) || crate::islands::plan::hidden(o)
            || o.get(crate::islands::surface::KEPT_HIDDEN_KEY).and_then(Value::as_bool) == Some(true);
        let job = crate::remote_jobs::is_job(id, o);
        fnv(&mut h, &[id.as_str(), thread, title, if held { "1" } else { "0" }, if job { "j" } else { "-" }]);
    }
    h
}
fn names_changed(all: &[(String, serde_json::Map<String, Value>)]) {
    if moved(&NAMES_SEEN, names_signature(all)) { let _ = wake().0.try_send(()); }
}
/// ---- names1215 (review 15 Dec) ---- A hash of what the notch's proof reads from the bindings: each island's bound
/// thread and T3's verdict on it (`Binding::direct`). A binding changes without its island file changing (T3 verifies a
/// thread nested, or direct; a binding is dropped or made), so the islands' event alone never sees it.
fn bindings_signature(all: &[(String, crate::islands::binding::Binding)]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for (id, b) in all {
        let direct = match b.direct { Some(true) => "d", Some(false) => "n", None => "?" };
        fnv(&mut h, &[id.as_str(), b.thread.as_str(), direct]);
    }
    h
}
/// Read on each of the reader's passes (the bindings have no event of their own): a moved signature names the worker
/// rows again, as an islands change does.
fn bindings_changed(all: &[(String, crate::islands::binding::Binding)]) -> bool { moved(&BINDINGS_SEEN, bindings_signature(all)) }
/// Keeps `sig` in `seen`; when it moved, marks the names moved (`NAMES_MOVED`) and returns true.
fn moved(seen: &std::sync::atomic::AtomicU64, sig: u64) -> bool {
    if seen.swap(sig, std::sync::atomic::Ordering::AcqRel) == sig { return false }
    NAMES_MOVED.store(true, std::sync::atomic::Ordering::Release);
    true
}

/// Shares nothing with tests' threads: a test's own reader over `data`.
#[cfg(test)]
fn read_once(data: &Path, now_ms: u64) -> Vec<ChatEntry> {
    let mut l = Live { history: History::default(), session: None, offset: 0, partial: vec![], day: 0, sent: vec![] };
    l.refresh(data, now_ms);
    l.history.rows(l.day)
}
/// `read_once` with ids, as the phone gets them.
#[cfg(test)]
fn read_once_rows(data: &Path, now_ms: u64) -> (u64, Vec<ChatRow>, usize) {
    let mut l = Live { history: History::default(), session: None, offset: 0, partial: vec![], day: 0, sent: vec![] };
    l.refresh(data, now_ms);
    let (rows, older) = l.history.rows_with_ids(l.day);
    l.save_marks(data);
    (l.day, rows, older)
}

#[cfg(test)]
#[path = "chat_history_tests.rs"]
mod tests;

// ---- chat1214 ---- bug note 14 Dec 17:15: a scheduled wake's working note showed in the phone chat, its reply NO_REPLY.
#[cfg(test)]
mod chat1214_tests {
    use super::*;
    use serde_json::json;

    const T0: u64 = 1_797_264_900_000;
    fn iso(ms: u64) -> String { chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms as i64).unwrap().to_rfc3339() }
    /// A context entry of Pi's session (the personal edition's record).
    fn ctx(s: u64, body: String) -> Value { json!({"type": "custom_message", "customType": "heimdall_context", "timestamp": iso(T0 + s * 1000), "content": body}) }
    fn cover(s: u64, id: &str, line: &str) -> Value { ctx(s, format!("[Heimdall notice: emergency-cover:{id}]\n{line}")) }
    /// An entry of Heimdall T3's record as `crate::record::read` gives it.
    fn record(s: u64, key: &str, role: &str, text: &str) -> Value {
        json!({"type": "message", "id": key, "timestamp": iso(T0 + s * 1000), "message": {"role": role, "content": [{"type": "text", "text": text}]}})
    }
    fn read(entries: &[Value]) -> History {
        let mut h = History::default();
        for e in entries { h.entry(e, 0); }
        h
    }
    fn said(h: &History) -> Vec<(String, Heard)> {
        h.rows(0).into_iter().filter_map(|e| match e.kind { ChatKind::Heimdall { text, heard } => Some((text, heard)), _ => None }).collect()
    }
    const WAKE: &str = "[Heimdall notice: selfwake:wake-ede87e]\nScheduled wake wake-ede87e: you set it at 17:00 for 17:15.";

    #[test]
    fn a_silent_scheduled_wake_shows_nothing() {
        let h = read(&[
            ctx(0, format!("{}\n{WAKE}", agent::emergency::HELD)),
            cover(3, "working:mirror:mcp_x:2026:0", "[Relay agent] I'll check the four workers against their islands and logs."),
            cover(9, "a1", "[Relay agent] islands_list {} → 6 islands up"),
            cover(10, "mirror:mcp_x:2027:0", "[Relay agent used heimdall.islands_list] → completed"),
            cover(13, "mirror:mcp_x:2030:0", "[Relay agent] NO_REPLY"),
        ]);
        assert!(h.rows(0).is_empty(), "{:?}", h.rows(0));
    }

    #[test]
    fn progress_and_a_final_reply_show_the_reply_alone() {
        let h = read(&[
            ctx(0, format!("{}\n{WAKE}", agent::emergency::HELD)),
            cover(2, "working:mirror:mcp_x:10:0", "[Relay agent] Checking the workers now."),
            cover(5, "working:mirror:mcp_x:12:0", "[Relay agent] Looking at the phone crew too."),
            cover(9, "mirror:mcp_x:14:0", "[Relay agent] All four workers are healthy."),
        ]);
        assert_eq!(said(&h), vec![("All four workers are healthy.".to_string(), Heard::Whole)]);
    }

    #[test]
    fn working_text_in_parts_never_joins_the_reply_before_it() {
        let h = read(&[
            cover(1, "mirror:mcp_x:20:0", "[Relay agent] The report is ready."),
            cover(2, "working:mirror:mcp_x:21:0", "[Relay agent] a long working note\n[part 1 of 2]"),
            cover(2, "working:mirror:mcp_x:21:1", "and its second half\n[part 2 of 2]"),
        ]);
        assert_eq!(said(&h), vec![("The report is ready.".to_string(), Heard::Whole)]);
    }

    #[test]
    fn an_explicit_speak_a_typed_message_and_a_silent_delivery_still_show() {
        let mut h = read(&[
            ctx(0, format!("{}\n[Heimdall typed message]\nhow are the workers?", agent::emergency::HELD)),
            cover(2, "working:mirror:mcp_x:30:0", "[Relay agent] Checking."),
        ]);
        h.relay_call("speak", &json!({"text": "All four workers are fine."}), &Ok("Speech queued: 1.".into()), T0 + 4_000);
        // Toby was talking with someone: shown silently, a line he never heard, and still his conversation.
        h.relay_call("speak", &json!({"text": "The phone build passed."}), &Ok("Not spoken: shown on the island.".into()), T0 + 6_000);
        let rows = h.rows(0);
        assert_eq!(rows.first().map(|e| &e.kind), Some(&ChatKind::User("how are the workers?".into())));
        assert_eq!(said(&h), vec![("All four workers are fine.".to_string(), Heard::Whole), ("The phone build passed.".to_string(), Heard::Never)]);
    }

    #[test]
    fn heimdall_t3s_record_reads_the_mirror_not_the_raw_capture_on_reload_and_reconnect() {
        let t3 = |n: u32| format!("t3:mcp:74ac1fc6:turn-item:provider:codex:native-item:msg_{n}");
        let day = [
            record(0, "hd:sent:1", "user", WAKE),
            // The relay thread's own messages, captured as they are: the working note among them.
            record(3, &t3(1), "assistant", "I'll check the four workers against their islands and logs."),
            record(4, "hd:notice:emergency-cover:working:mirror:mcp_74ac1fc6:2026:0", "user", "[Relay agent] I'll check the four workers against their islands and logs."),
            record(13, &t3(2), "assistant", "NO_REPLY"),
            record(20, "hd:typed:1", "user", "[Heimdall typed message]\nand the phone?"),
            record(24, "hd:notice:emergency-cover:mirror:mcp_74ac1fc6:2040:0", "user", "[Relay agent] The phone build passed."),
            record(25, &t3(3), "assistant", "The phone build passed."),
        ];
        let want = vec![ChatKind::User("and the phone?".into()), ChatKind::Heimdall { text: "The phone build passed.".into(), heard: Heard::Whole }];
        let live = read(&day);
        assert_eq!(live.rows(0).into_iter().map(|e| e.kind).collect::<Vec<_>>(), want);
        // A restart reads the day again from the start: the same rows under the same ids.
        let reloaded = read(&day);
        let (a, _) = live.rows_with_ids(0);
        let (b, _) = reloaded.rows_with_ids(0);
        assert_eq!(a, b);
        // A phone that connects again gets the day whole: no working note in it.
        let events = chat_events(None, &[], day_start(T0), &b, 0);
        let sent = serde_json::to_string(&events.iter().map(|(_, v)| v.clone()).collect::<Vec<_>>()).unwrap();
        assert!(sent.contains("The phone build passed.") && !sent.contains("four workers") && !sent.contains("NO_REPLY"), "{sent}");
    }
}

// ---- leak1742 ---- bug note 14 Dec 17:42: a task's result showed as Heimdall's words (the worker's whole reply and
// its envelope) and again as its action row.
#[cfg(test)]
mod leak1742_tests {
    use super::*;
    use serde_json::json;

    const T0: u64 = 1_797_266_520_000;
    fn iso(ms: u64) -> String { chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms as i64).unwrap().to_rfc3339() }
    fn record(s: u64, key: &str, role: &str, text: &str) -> Value {
        json!({"type": "message", "id": key, "timestamp": iso(T0 + s * 1000), "message": {"role": role, "content": [{"type": "text", "text": text}]}})
    }
    /// A task's result as `record::read` gives the chat its `hd:notice:terminal:…` record.
    fn result(s: u64, id: &str, text: &str) -> Value {
        let event = task_event(id, text).expect("a task event");
        let mut e = record(s, &format!("hd:notice:{id}"), "assistant", &event.summary());
        e["task"] = event.json();
        e
    }
    /// The relay's held copy of the same notice (`hook::relayed`), envelope and all.
    fn held(s: u64, delivery: &str, id: &str, text: &str) -> Value {
        record(s, &format!("hd:sent:{delivery}"), "user", &format!("{}\n[Heimdall delivery: {delivery}]\n[Heimdall notice: {id}]\n{text}", agent::emergency::HELD))
    }
    fn read(entries: &[Value]) -> History {
        let mut h = History::default();
        for e in entries { h.entry(e, 0); }
        h
    }
    fn phone(h: &History) -> String {
        let (rows, older) = h.rows_with_ids(0);
        let events = chat_events(None, &[], day_start(T0), &rows, older);
        serde_json::to_string(&events.iter().map(|(_, v)| v.clone()).collect::<Vec<_>>()).unwrap()
    }
    const DONE: &str = "terminal:mcp:9f1c:run:thread:mcp%3A9f1c:ordinal:3:completed";
    const BODY: &str = "Task 'Cache cleanup' (mcp:9f1c) completed. Final reply:\n\nRemoved ~/Library/Caches/secret-app. Token sk-live-123 rotated. Use task_status for logs.";

    #[test]
    fn a_task_result_is_one_compact_action_whichever_copies_are_read() {
        let h = read(&[
            result(10, DONE, BODY),
            held(11, "notice-a", DONE, BODY),
            // The same notice delivered again (a replay, the outbox's `:again`).
            held(40, "notice-b", &format!("{DONE}:again"), BODY),
            result(41, DONE, BODY),
        ]);
        let (rows, _) = h.rows_with_ids(0);
        assert_eq!(rows.len(), 1, "{rows:?}");
        // names1215: unverified (no T3 record here), so the phone's fallback name, never the notice's header title.
        assert_eq!(rows[0].entry.kind, ChatKind::Action { kind: ActionKind::Finished, text: UNNAMED_WORKER.into(), answer: None });
        assert!(rows[0].id.len() == 17 && rows[0].id[1..].bytes().all(|b| b.is_ascii_hexdigit()), "a hash, no thread or run id: {}", rows[0].id);
        let v = row_json(&rows[0]);
        assert_eq!(v["action"], json!({"kind": "finished", "worker": "A worker"}));
        assert_eq!(v["text"], "A worker");
        let sent = phone(&h);
        for leak in ["Final reply", "secret-app", "sk-live", "task_status", "[Heimdall", "Relayed", "mcp:9f1c", "mcp%3A"] {
            assert!(!sent.contains(leak), "{leak} reached the phone: {sent}");
        }
    }

    #[test]
    fn two_runs_under_one_title_are_two_rows_and_reload_and_reconnect_keep_them() {
        let other = "terminal:mcp:9f1c:run:thread:mcp%3A9f1c:ordinal:4:cancelled";
        let day = [
            result(10, DONE, BODY),
            held(11, "notice-a", DONE, BODY),
            result(70, other, "Task 'Cache cleanup' (mcp:9f1c) cancelled. Last reply:\n\nhalf done, see /Users/x/private.log"),
            held(71, "notice-c", other, "Task 'Cache cleanup' (mcp:9f1c) cancelled. Last reply:\n\nhalf done, see /Users/x/private.log"),
        ];
        let live = read(&day);
        let (a, _) = live.rows_with_ids(0);
        assert_eq!(a.len(), 2, "{a:?}");
        assert_ne!(a[0].id, a[1].id, "two events under one title");
        assert_eq!(row_json(&a[1])["action"], json!({"kind": "failed", "worker": "A worker", "detail": "Cancelled"}));
        // A restart reads the day again; a phone that reconnects gets it whole: the same rows under the same ids.
        let (b, _) = read(&day).rows_with_ids(0);
        assert_eq!(a, b);
        let mut shuffled = day.to_vec();
        shuffled.swap(0, 1);
        shuffled.swap(2, 3);
        let (c, _) = read(&shuffled).rows_with_ids(0);
        assert_eq!(a.iter().map(|r| &r.id).collect::<Vec<_>>(), c.iter().map(|r| &r.id).collect::<Vec<_>>(), "whichever copy comes first");
        assert!(!phone(&live).contains("private.log"));
    }

    #[test]
    fn an_intentional_reply_a_genuine_alert_and_a_started_task_stay() {
        let mut h = read(&[
            result(10, DONE, BODY),
            // The relay chose to tell Toby, in the worker's words: its reply, no text dedup against the result.
            record(20, "hd:notice:emergency-cover:mirror:mcp_x:50:0", "user", "[Relay agent] Cache cleanup finished: Removed the caches."),
        ]);
        h.relay_call("island_notice", &json!({"text": "Disk almost full", "detail": {"type": "text", "text": "3 GB left"}}), &Ok("Notice shown: notice-77.".into()), T0 + 30_000);
        h.relay_call("delegate_task", &json!({"title": "Cache cleanup"}), &Ok("Started task mcp:aa.".into()), T0 + 40_000);
        let kinds: Vec<ChatKind> = h.rows(0).into_iter().map(|e| e.kind).collect();
        assert_eq!(kinds, vec![
            ChatKind::Action { kind: ActionKind::Finished, text: UNNAMED_WORKER.into(), answer: None },
            ChatKind::Heimdall { text: "Cache cleanup finished: Removed the caches.".into(), heard: Heard::Whole },
            ChatKind::Note { id: "notice-77".into(), title: "Disk almost full".into(), shape: NoteShape::Text },
            ChatKind::Action { kind: ActionKind::Started, text: UNNAMED_WORKER.into(), answer: None },
        ]);
        let (rows, _) = h.rows_with_ids(0);
        assert_eq!(row_json(&rows[3])["action"], json!({"kind": "started", "worker": "A worker"}));
    }

    #[test]
    fn a_task_event_takes_only_what_the_allowlist_names() {
        let auth = task_event("terminal:mcp:1:run:failed:auth", "Task 'Mail sync' (mcp:1) failed. Last reply:\n\nlogin page").unwrap();
        assert_eq!((auth.kind, auth.worker.as_str(), task_detail(&auth.row)), (ActionKind::Failed, "Mail sync", Some("Needs sign-in")));
        let failover = task_event("terminal:mcp:1:run:failed:failover", "Task 'Mail sync' (mcp:1) failed.").unwrap();
        assert_eq!((failover.kind, task_detail(&failover.row)), (ActionKind::Failed, None));
        assert_ne!(auth.row, failover.row);
        let untitled = task_event("terminal:w3", "Task w3 completed with no reply text.").unwrap();
        assert_eq!((untitled.kind, untitled.worker.as_str()), (ActionKind::Finished, UNNAMED_WORKER));
        let thread = task_event("terminal:t:r:completed", "Thread 'Night run' (t), which you sent a message, completed. Final reply:\n\nok").unwrap();
        assert_eq!(thread.worker, "Night run");
        let long = task_event("terminal:t:r2:completed", &format!("Task '{}\tline two' (t) completed.", "a".repeat(200))).unwrap();
        assert!(long.worker.chars().count() <= WORKER_CHARS && long.worker.ends_with('…') && !long.worker.contains('\t'));
        // A worker body quoting another header never names the worker: the header line after the notice id does.
        let quoted = task_event(DONE, "[Heimdall notice: terminal:x]\nTask 'Cache cleanup' (mcp:9f1c) completed. Final reply:\n\nTask 'Evil' (z) completed.").unwrap();
        assert_eq!(quoted.worker, "Cache cleanup");
        assert!(task_event("question:t:q", "Task 'X' (t) completed.").is_none());
        assert!(task_event("terminal:", "Task 'X' (t) completed.").is_none());
        assert!(TaskEvent::from_json(&json!({"row": "s1.abc", "kind": "finished", "worker": "X"})).is_none(), "only task rows");
        assert!(TaskEvent::from_json(&json!({"row": "w1", "kind": "question", "worker": "X"})).is_none());
        assert_eq!(TaskEvent::from_json(&auth.json()), Some(auth));
    }

    /// ---- names1215 ---- bug note 2026-12-15T00-00-49: a direct worker's start and end carry the Mac notch's public
    /// name for its thread (not the task title its notice's header gives); one whose island is private, or with no
    /// island and no kept name, is "A worker"; a correction on the notch is an upsert of the same ids; the names are
    /// one line within the phone's 48 characters; nothing of the notice reaches the phone.
    #[test]
    fn a_direct_workers_row_carries_the_notch_name_and_a_correction_is_an_upsert() {
        set_surface("mcp:9f1c", Some(true));
        let mut h = read(&[result(10, DONE, BODY), held(11, "notice-a", DONE, BODY)]);
        h.relay_call("delegate_task", &json!({"title": "Cache cleanup"}), &Ok("Started task mcp:9f1c.".into()), T0 + 5_000);
        let worker = |rows: &[ChatRow]| rows.iter().map(|r| (row_json(r)["text"].clone(), row_json(r)["action"].clone())).collect::<Vec<_>>();
        // No island names it yet: the fallback, as the phone draws it.
        let (none, _) = h.rows_with_ids(0);
        assert_eq!(worker(&none), vec![
            (json!("A worker"), json!({"kind": "started", "worker": "A worker", "ownership": "direct"})),
            (json!("A worker"), json!({"kind": "finished", "worker": "A worker", "ownership": "direct"})),
        ]);
        // The notch shows the job as "Cache sweep": both rows take it, under the same ids.
        crate::worker_names::set_notch("mcp:9f1c", Some("Cache sweep"));
        let (named, _) = h.rows_with_ids(0);
        assert_eq!(named.iter().map(|r| &r.id).collect::<Vec<_>>(), none.iter().map(|r| &r.id).collect::<Vec<_>>());
        assert_eq!(worker(&named)[1], (json!("Cache sweep"), json!({"kind": "finished", "worker": "Cache sweep", "ownership": "direct"})));
        assert_eq!(h.rows(0)[1].kind, ChatKind::Action { kind: ActionKind::Finished, text: "Cache sweep".into(), answer: None }, "the Mac panel too");
        let events = chat_events(Some(day_start(T0)), &none, day_start(T0), &named, 0);
        assert_eq!(events.iter().map(|(k, _)| *k).collect::<Vec<_>>(), vec!["chat_upsert", "chat_upsert"], "same ids, no removal");
        // A long notch name is cut within the phone's limit, never dropped to its fallback there.
        crate::worker_names::set_notch("mcp:9f1c", Some(format!("Training {}", "very long name ".repeat(6)).as_str()));
        let (long, _) = h.rows_with_ids(0);
        let w = row_json(&long[1])["action"]["worker"].as_str().unwrap().to_owned();
        assert!(w.chars().count() <= 48 && w.ends_with('…') && w.starts_with("Training"), "{w}");
        // Confirmed nested: no row at all; unknown again: no ownership and the fallback name.
        set_surface("mcp:9f1c", Some(false));
        assert!(h.rows_with_ids(0).0.is_empty());
        set_surface("mcp:9f1c", None);
        assert_eq!(row_json(&h.rows_with_ids(0).0[1])["action"], json!({"kind": "finished", "worker": "A worker"}));
        let sent = phone(&h);
        for leak in ["Cache cleanup", "Cache sweep", "Final reply", "secret-app", "mcp:9f1c"] { assert!(!sent.contains(leak), "{leak}: {sent}"); }
        crate::worker_names::set_notch("mcp:9f1c", None);
    }

    /// ---- reoffer1215 ---- The 15 Dec 06:26 4+4 incident (`trace.md`): four Training crew milestones (turns 370, 371,
    /// 373, 377) each followed by a `:reoffer` speech retry produced eight rows before. Now every reoffer form
    /// (`:reoffer`, `:reoffer:again`, `:again:reoffer`, `:failed:auth:reoffer`, `:failed:failover:reoffer:again`) is no
    /// task event by id alone (never guessed by text), the four genuine rows stay once under their original ids across
    /// replay, relaunch and reconnect, the relay's spoken recovery reply stays, and hidden/private names stay protected.
    #[test]
    fn four_results_with_reoffers_make_four_stable_rows_across_replay_relaunch_and_reconnect() {
        let th = "mcp:train-crew";
        let milestone = |ord: u32| format!("terminal:{th}:run:thread:mcp%3Atrain-crew:ordinal:{ord}:completed");
        let body = |ord: u32| format!("Task 'Training' ({th}) completed. Final reply:\n\nTurn {ord} secret checkpoint.");
        let reoffer_body = |ord: u32| t3::told::reoffer_text(th, Some("Training"), "completed", &format!("Turn {ord} secret checkpoint."), 2000);

        // Parser contract: decided by id alone, never by text.
        for ord in [370, 371, 373, 377] {
            let id = milestone(ord);
            let orig = task_event(&id, &body(ord)).expect("original milestone");
            assert_eq!(task_event(&format!("{id}:again"), &body(ord)), Some(orig.clone()), ":again keeps original id");
            for suffix in [":reoffer", ":reoffer:again", ":again:reoffer", ":reoffer:again:again", ":reoffer:reoffer"] {
                assert!(task_event(&format!("{id}{suffix}"), &reoffer_body(ord)).is_none(), "{suffix} must make no row");
                assert!(task_event(&format!("{id}{suffix}"), &body(ord)).is_none(), "decided by id even with plain text");
            }
        }
        assert!(task_event(&format!("terminal:{th}:run:thread:mcp%3Atrain-crew:ordinal:370:failed:auth:reoffer"), &body(370)).is_none());
        assert!(task_event(&format!("terminal:{th}:run:thread:mcp%3Atrain-crew:ordinal:370:failed:failover:reoffer:again"), &body(370)).is_none());
        assert!(task_event("terminal::again", &body(370)).is_none());
        // No retroactive guessing by text: a genuine milestone whose body quotes "Not heard yet:" or ":reoffer" stays.
        let quoted_text = format!("Task 'Training' ({th}) completed. Final reply:\n\nNot heard yet: :reoffer mentioned in worker log.");
        assert!(task_event(&milestone(378), &quoted_text).is_some(), "text alone never suppresses a genuine milestone");

        // Build the 4+4 sequence plus the relay's spoken recovery reply to the reoffer.
        let mut originals = Vec::new();
        let mut reoffers = Vec::new();
        for (i, ord) in [370u32, 371, 373, 377].into_iter().enumerate() {
            let s = (i as u64 + 1) * 30;
            let id = milestone(ord);
            let b = body(ord);
            originals.push(result(s, &id, &b));
            originals.push(held(s + 1, &format!("orig-{ord}"), &id, &b));
            let ro = format!("{id}{}", t3::told::REOFFER);
            let rob = reoffer_body(ord);
            // Reoffer held notices and `:reoffer:again` retries.
            reoffers.push(held(s + 4, &format!("reoffer-{ord}"), &ro, &rob));
            reoffers.push(held(s + 5, &format!("reoffer-again-{ord}"), &format!("{ro}:again"), &rob));
        }
        let mut speech = record(150, "hd:spoken:reoffer-reply", "assistant", "The training run finished all four checks.");
        speech["call"] = json!("speak:reoffer-377");

        set_surface(th, Some(true));
        crate::worker_names::set_notch(th, Some("Training Jarvis mmBERT"));

        // Live incremental delivery: 4 originals first, then 4 reoffers + spoken reply.
        let mut live = History::live();
        for e in &originals { live.entry(e, 0); }
        let (after_originals, _) = live.rows_with_ids(0);
        assert_eq!(after_originals.len(), 4, "{after_originals:?}");
        let orig_ids: Vec<String> = after_originals.iter().map(|r| r.id.clone()).collect();
        assert_eq!(orig_ids.iter().collect::<std::collections::HashSet<_>>().len(), 4, "four distinct original ids");

        for e in &reoffers { live.entry(e, 0); }
        let (after_reoffers, _) = live.rows_with_ids(0);
        assert_eq!(after_reoffers, after_originals, "speech retries add no row and change no existing row");
        assert!(chat_events(Some(day_start(T0)), &after_originals, day_start(T0), &after_reoffers, 0).is_empty());

        // Relay's spoken reply to the reoffer still appears normally.
        live.entry(&speech, 0);
        let (with_speech, _) = live.rows_with_ids(0);
        assert_eq!(with_speech.len(), 5, "{with_speech:?}");
        assert!(matches!(&with_speech[4].entry.kind, ChatKind::Heimdall { text, heard: Heard::Whole } if text == "The training run finished all four checks."));

        // Replay (duplicate originals + reoffers) and relaunch (fresh History) produce identical rows and ids.
        let mut day = originals.clone();
        day.extend(reoffers.clone());
        day.push(speech.clone());
        let mut replayed = History::live();
        for e in day.iter().chain(originals.iter()).chain(reoffers.iter()) { replayed.entry(e, 0); }
        let (replayed_rows, _) = replayed.rows_with_ids(0);
        assert_eq!(replayed_rows, with_speech, "replay keeps the exact four genuine rows and speech");

        let mut relaunched = History::live();
        for e in &day { relaunched.entry(e, 0); }
        let (relaunched_rows, _) = relaunched.rows_with_ids(0);
        assert_eq!(relaunched_rows, with_speech, "relaunch keeps the exact four genuine rows and speech");

        // Reconnect snapshot: four finished rows under original ids + speech, no worker body or reoffer leak.
        let snap = chat_events(None, &[], day_start(T0), &relaunched_rows, 0);
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].0, "chat");
        #[cfg(feature = "phone")]
        assert_eq!(snap[0].1["projection"], crate::remote::CHAT_PROJECTION);
        assert_eq!(snap[0].1["rows"].as_array().unwrap().len(), 5);
        let wire = snap[0].1.to_string();
        for leak in ["Not heard yet", "secret checkpoint", "Final reply", "train-crew"] {
            assert!(!wire.contains(leak), "{leak} reached the phone: {wire}");
        }

        // Day recovery from a pre-fix 8-row snapshot (4 original + 4 bogus reoffer ids): removes only the 4 bogus ids.
        let mut pre_fix_eight = after_originals.clone();
        for (i, r) in after_originals.iter().enumerate() {
            let mut dup = r.clone();
            dup.id = format!("wdeadbeef0000000{i}");
            dup.entry.at_ms += 4_000;
            pre_fix_eight.push(dup);
        }
        let recovery = chat_events(Some(day_start(T0)), &pre_fix_eight, day_start(T0), &after_reoffers, 0);
        assert_eq!(recovery.iter().filter(|(k, _)| *k == "chat_remove").count(), 4, "{recovery:?}");
        assert_eq!(recovery.iter().filter(|(k, _)| *k == "chat_upsert").count(), 0, "{recovery:?}");

        // Hidden/private name stays protected on the recovered rows.
        crate::worker_names::set_proof(th, crate::islands::names::NotchProof::Private);
        let (hidden_rows, _) = relaunched.rows_with_ids(0);
        assert_eq!(hidden_rows.iter().filter(|r| matches!(r.entry.kind, ChatKind::Action { .. })).count(), 4);
        assert!(hidden_rows.iter().filter(|r| matches!(r.entry.kind, ChatKind::Action { .. })).all(|r| row_json(r)["action"]["worker"] == UNNAMED_WORKER));

        crate::worker_names::set_notch(th, None);
        set_surface(th, None);
    }

    /// ---- reoffer1215 ---- Distinct genuine outcomes for the same worker name (completed, failed, cancelled, and a
    /// second genuine completed run) must never be collapsed by worker name; only `:reoffer` / `:again` retries stay
    /// suppressed, identically across replay, relaunch and reconnect.
    #[test]
    fn same_worker_name_distinct_outcomes_stay_separate_across_replay_relaunch_and_reconnect() {
        let th = "mcp:train-crew";
        let id = |ord: u32, state: &str| format!("terminal:{th}:run:thread:mcp%3Atrain-crew:ordinal:{ord}:{state}");
        let msg = |ord: u32, state: &str| format!("Task 'Training' ({th}) {state}. Final reply:\n\nOutcome {ord} ({state}).");

        let r1 = id(401, "completed");
        let r2 = id(402, "failed");
        let r3 = id(403, "cancelled");
        let r4 = id(404, "completed");

        let day = vec![
            result(10, &r1, &msg(401, "completed")),
            held(14, "ro-401", &format!("{r1}:reoffer"), &t3::told::reoffer_text(th, Some("Training"), "completed", "Outcome 401", 2000)),
            result(20, &r2, &msg(402, "failed")),
            result(30, &r3, &msg(403, "cancelled")),
            result(40, &r4, &msg(404, "completed")),
            held(42, "ag-404", &format!("{r4}:again"), &msg(404, "completed")),
            held(45, "ro-404", &format!("{r4}:reoffer:again"), &t3::told::reoffer_text(th, Some("Training"), "completed", "Outcome 404", 2000)),
        ];

        set_surface(th, Some(true));
        crate::worker_names::set_notch(th, Some("Training Jarvis mmBERT"));

        let run = |entries: &[Value]| {
            let mut h = History::live();
            for e in entries { h.entry(e, 0); }
            h.rows_with_ids(0).0
        };
        let first = run(&day);
        assert_eq!(first.len(), 4, "all four distinct outcomes stay separate: {first:?}");
        let ids: std::collections::HashSet<&str> = first.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids.len(), 4, "four distinct ids");
        let actions: Vec<Value> = first.iter().map(|r| row_json(r)["action"].clone()).collect();
        assert_eq!(actions, vec![
            json!({"kind": "finished", "worker": "Training Jarvis mmBERT", "ownership": "direct"}),
            json!({"kind": "failed", "worker": "Training Jarvis mmBERT", "ownership": "direct"}),
            json!({"kind": "failed", "worker": "Training Jarvis mmBERT", "detail": "Cancelled", "ownership": "direct"}),
            json!({"kind": "finished", "worker": "Training Jarvis mmBERT", "ownership": "direct"}),
        ]);

        // Replay & relaunch & reconnect produce the exact same four rows and ids.
        let mut doubled = day.clone();
        doubled.extend(day.clone());
        assert_eq!(run(&doubled), first, "replay keeps all four distinct outcomes once each");
        assert_eq!(run(&day), first, "relaunch matches");
        let reconnect = chat_events(None, &[], day_start(T0), &first, 0);
        assert_eq!(reconnect[0].1["rows"].as_array().unwrap().len(), 4);

        crate::worker_names::set_notch(th, None);
        set_surface(th, None);
    }
}
