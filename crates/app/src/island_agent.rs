//! The island agent (Toby, 30 Oct 01:11): "background jobs already run one call per island. Keep that shape. Add the
//! code-driven updates, and use them to wake the island agent at the right moments, because its point is to make the
//! island rich: little graphics, a loss curve going down for training, a screenshot, animation, not just text."
//!
//! Code owns a bound island's state, stage, clock, progress and the band (helper rows and the stage ribbon), written
//! by the binding within one T3 pass (`islands::stages`). This job draws what code cannot choose: the now line, the
//! moment's graphic, the icon and title and the open target (never a helper's name: own1810, below). Its instructions are the final
//! `Assistant/Plans/island-design/agent-prompt.md` (Toby 03:37: "use them as they are"), its contract the island-design
//! README's: one user message `<signals>{…}</signals>` (task, brief, now, elapsed_min, state_hint, stage, history,
//! recent, actions, counters with the latest picture and its age and the tool calls and files touched, plan,
//! thinking, question, toby, metrics, previous_island; bug note 2026-12-07T21-30-06 added actions, plan, thinking and
//! the two counts, and reasoning lines in `recent`), one JSON
//! island back (title, icon, state, stage, summary, parts, helpers, open, progress), checked (title and stage words,
//! the 44-character now line, known parts, real picture and open paths, numbers that are in the signals, no zero or
//! bookkeeping counters); a failed check gets ONE repair turn: a second full call carrying the input, the answer and
//! the failures, never more. What still fails after it is not written.
//!
//! ONE stateless call per island (never a long-lived thread or a shared session, Toby 01:08), through the shared call
//! path (`background_call::ask`) on the Islands task's own model (`background_model::task_endpoint(Task::Islands)`:
//! Claude Haiku 5.5 through T3 by default, selectable apart from the shared model; Toby 03:37).
//!
//! When: the binding sends every bound island's signals after each pass (`Snapshot`); a call is due on a stage change
//! (of the compact history's stage: Reading to Building is not one), the first time a working job has something to
//! show, its plan's next step, a run end, a new picture, a new eval, the status file, something new the agent said, or training loss with `LOSS_POINTS` new points
//! (at most one such call per `LOSS_EVERY`), and a heartbeat every `HEARTBEAT` while the job works (never at rest). Per island at least `MIN_GAP` between calls and `COALESCE` after the first
//! reason, so a burst of changes is one call; one call in flight across islands. Nothing while emergency mode pauses
//! background work, while Background Tasks ▸ Islands is off, or without a credential.
//!
//! own1810 (Toby, 14 Dec 18:10): only the workers the relay manages directly reach Toby. T3's record of ancestry decides
//! (`islands::worker_surface`, injected as `Config::surface`; no title or text is read for it): an island is drawn only
//! for a thread verified direct (`Some(true)`, or verified once and unknown now). A confirmed nested thread gets no call,
//! loses any call queued for it, and a call already in flight is not written; an island hidden as nested
//! (`surface::NESTED_KEY`) is never written. A parent's call carries its real status, stage, metrics and its own task,
//! never its helpers: no names, states, counts or helper start lines in the signals, no wake when a helper moves, and no
//! helper names written back.

use crate::islands::{binding, digest, files::Root, stages};

/// The islands app's gate for model HTML, the same file (`crates/islands/src/model/html.rs`): an answer is checked
/// here exactly as the app will clean it before drawing.
#[path = "../../islands/src/model/html_charts.rs"]
mod html_charts;
// The drawing half (the page around a fragment, its cache key, the height cap) serves the islands app.
#[allow(dead_code)]
#[path = "../../islands/src/model/html.rs"]
pub mod island_html;
use anyhow::{Context, Result};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

/// The log and ledger label.
pub const JOB: &str = "island agent";
/// Default high reasoning effort for HTML island composition; a per-model level in Background Tasks wins.
pub const EFFORT: &str = "high";
/// Default refresh cadence (cloud/shared models): responsive without wasting tokens on bursts or idle threads.
pub const MIN_GAP: f64 = 60.0;
pub const COALESCE: f64 = 20.0;
/// While the job works, a heartbeat keeps long quiet runs fresh; stops after `QUIET_BEATS` with no thread movement.
pub const HEARTBEAT: f64 = 5.0 * 60.0;
/// Fast local-model cadence (e.g. Splash / Glimmer on 127.0.0.1): zero cloud token cost, so islands feel live.
pub const LOCAL_MIN_GAP: f64 = 20.0;
pub const LOCAL_COALESCE: f64 = 8.0;
pub const LOCAL_HEARTBEAT: f64 = 2.0 * 60.0;
/// Heartbeats in a row with no change in the thread, after which they stop until the thread moves (review 18 Nov: a
/// background command left open kept a quiet job drawn every ten minutes).
pub const QUIET_BEATS: u32 = 3;
pub const LOSS_EVERY: f64 = 10.0 * 60.0;
pub const LOSS_POINTS: usize = 5;
/// Without a credential (or while Islands is off) a due island is looked at again after this long.
pub const DEFER: f64 = 10.0 * 60.0;
/// The contract's limits (agent-prompt.md, tools/run_agent.py).
pub const TITLE_WORDS: usize = 3;
pub const TITLE_CHARS: usize = 24;
pub const STAGE_WORDS: usize = 2;
pub const SUMMARY_CHARS: usize = 44;
/// What a job was sent to do: at most two lines on the 376-point island at 14 pt (a 91-character line rendered as two
/// lines, 2 Nov), tighter than `islands_put`'s 110.
pub const SENT_CHARS: usize = 90;
pub const PARTS_CAP: usize = 2;
pub const LIST_CAP: usize = 6;
pub const BARS_CAP: usize = 6;
pub const LINE_POINTS: usize = 40;
/// A picture older than this is stale while the work moves on (the prompt's rule; the code gives its age).
pub const PICTURE_FRESH_MIN: f64 = 15.0;
/// The most of a task's status file the signals carry (`stages::STATUS_FILE`); a bigger one is left out.
pub const STATUS_BYTES: u64 = 16 * 1024;
/// Counters that are bookkeeping, never progress (agent-prompt.md: "never show bookkeeping: files changed, pages
/// written, lines written, commits, sources read, jobs left"; README: a sources-read counter survived iteration 4).
pub const BANNED: [&str; 11] = ["files changed", "file changed", "pages written", "page written", "lines written", "line written", "commits", "sources read", "source read", "jobs left", "job left"];
/// Marks the parts this job wrote (replaced on its next call; every other writer's stay).
pub const OWN_PART: &str = "islandAgent";
/// The plan refresher's mark: on a bound island its old parts give way to this job's.
const REFRESHER_PART: &str = "refresher";

/// The instructions, then the design guide for the HTML body (6 Nov 12:03, Toby: "I don't want a fixed visual
/// skeleton. I want to add some structured guidance."): one document in two files, replacing the 30 Oct prompt and
/// its 4 Nov addendum, which contradicted each other. The public edition has its own copy without Toby's quotes and
/// paths (docs/editions.md).
#[cfg(not(feature = "public"))]
pub const SYSTEM: &str = concat!(include_str!("../prompt/island-agent.md"), "\n", include_str!("../prompt/island-agent-html.md"));
#[cfg(feature = "public")]
pub const SYSTEM: &str = concat!(include_str!("../prompt/public/island-agent.md"), "\n", include_str!("../prompt/public/island-agent-html.md"));

// ---------------------------------------------------------------------------------------------------------
// What the binding sends.

/// One bound island after a pass: its id, its thread, its state on disk after the sync, the code signals, the thread
/// as last read (its title), the latest picture as stored in the island's own folder, and T3's open request.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub island: String,
    pub thread: String,
    pub state: String,
    pub signals: stages::Signals,
    pub raw: digest::ThreadRaw,
    pub image: Option<String>,
    pub question: Option<binding::Question>,
    /// The island already shows the agent's line for this run and moment (after a restart: no call on first sight).
    pub drawn: bool,
}

impl Snapshot {
    /// What a call looks at, for its triggers.
    fn seen(&self) -> Seen {
        let s = &self.signals;
        // Read only for the parent's own working state: a helper's move is no wake (own1810).
        let helpers = helpers_of(self);
        let run = self.raw.read["thread"]["status"].as_str().unwrap_or("");
        Seen {
            status: s.status.as_deref().and_then(status_stamp),
            key_stage: key_stage(&s.stage).to_owned(),
            ended: matches!(self.state.as_str(), "done" | "failed"),
            picture: self.image.clone(),
            said: s.say.clone(),
            // The job works: its turn runs, a helper works, or a background command it started is open. Not a job at
            // rest (its turn over, nothing known to run) nor a helper waiting on Toby (review 18 Nov): no heartbeat then.
            working: self.state == "running" && (matches!(run, "preparing" | "queued" | "starting" | "running")
                || helpers.iter().any(|h| h.state == crate::islands::helpers::State::Working) || s.background_open > 0),
            thread: thread_key(&self.raw),
            evals: s.train.as_ref().map_or(0, |t| t.evals.len()),
            loss_n: s.train.as_ref().map_or(0, |t| t.loss_n),
            content: s.say.is_some() || s.thought.is_some() || !s.actions.is_empty(),
            plan_step: stages::worklog::plan_now(&s.plan).map(|(i, _, t)| format!("{i} {t}")),
        }
    }
}

use stages::key_stage;

/// A key that changes when the thread moves, never with the clock: its status, questions and items (how many, and the
/// newest one's last change). Its helpers' threads and items are not in it (own1810: a nested job moving is no news of
/// the parent's).
fn thread_key(raw: &digest::ThreadRaw) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let t = &raw.read["thread"];
    let items = raw.read["items"].as_array();
    (t["status"].as_str(), t["pendingRequestCount"].as_u64(), t["itemCount"].as_u64(), items.map(Vec::len),
        items.and_then(|i| i.last()).map(|i| i["updatedAt"].to_string())).hash(&mut h);
    h.finish()
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Seen {
    /// The status file's size and modification time.
    status: Option<(u64, i128)>,
    key_stage: String,
    ended: bool,
    picture: Option<String>,
    /// The agent's latest sentence: something new said is news (islands audit, 17 Nov: the same now line stood
    /// through 204 new replies in a week).
    said: Option<String>,
    working: bool,
    /// What moves when the thread does (`thread_key`): heartbeats stop after `QUIET_BEATS` without it moving.
    thread: u64,
    evals: usize,
    loss_n: usize,
    /// The job has something to draw (a sentence, a reasoning line, an action): bug note 2026-12-07T21-28-57.
    content: bool,
    /// The plan's step in hand (`worklog::plan_now`): a new step is news.
    plan_step: Option<String>,
}

// ---------------------------------------------------------------------------------------------------------
// When to call (pure; the clock is the caller's, in seconds).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// own1810: no reason for a helper's move (it is not the parent's news; the `Helper` reason is gone).
pub enum Reason { Stage, End, Picture, Eval, Loss, Status, Said, Heartbeat, Work, Plan }

impl Reason {
    pub fn says(self) -> &'static str {
        match self {
            Reason::Stage => "the stage changed",
            Reason::End => "the run ended",
            Reason::Picture => "a new picture",
            Reason::Eval => "a new eval",
            Reason::Loss => "new training loss points",
            Reason::Status => "the task's status file changed",
            Reason::Said => "the agent said something new",
            Reason::Heartbeat => "the heartbeat (the job works)",
            Reason::Work => "the job has work to show",
            Reason::Plan => "the plan moved to its next step",
        }
    }
}

#[derive(Clone, Debug, Default)]
struct Island {
    latest: Option<Snapshot>,
    /// What the island agent drew last for this job (`previous_island`), and when that call ran.
    previous: Option<Value>,
    previous_at: Option<f64>,
    /// What the last call saw, and when it ran.
    sent: Option<Seen>,
    last_call: Option<f64>,
    loss_call: Option<f64>,
    /// The first reason since the last call, and when it came.
    due: Option<(f64, Reason)>,
    /// Heartbeat calls in a row that found the thread as the call before saw it (`QUIET_BEATS`).
    quiet: u32,
}

/// own1810: where a thread stands, from T3's record of ancestry (`islands::worker_surface` in the app): `Some(true)` a
/// worker the relay manages directly, `Some(false)` nested under another worker, `None` unknown.
pub type Surface = Arc<dyn Fn(&str) -> Option<bool> + Send + Sync>;

/// The app's answer: T3's cached record, no call (unknown before the binding loop starts, in replays and on a failed read).
pub fn live_surface() -> Surface { Arc::new(|thread: &str| crate::islands::worker_surface(thread)) }

/// Per island: what the last call saw, what is due, and when; and which threads may be drawn at all.
pub struct Triggers {
    islands: HashMap<String, Island>,
    surface: Surface,
    /// Threads verified direct at least once: a later unknown keeps them followed (a slow lookup never freezes a
    /// parent), a later confirmed nested drops them.
    direct: HashSet<String>,
    /// True when the configured island endpoint is local (e.g. Splash on 127.0.0.1), enabling faster refresh cadence.
    local: bool,
}

impl Triggers {
    pub fn new(surface: Surface) -> Self { Triggers { islands: HashMap::new(), surface, direct: HashSet::new(), local: false } }

    /// Configures whether the island agent uses a local endpoint (faster cadence) or cloud endpoint.
    pub fn set_local(&mut self, local: bool) { self.local = local; }

    fn min_gap(&self) -> f64 { if self.local { LOCAL_MIN_GAP } else { MIN_GAP } }
    fn coalesce(&self, r: Reason) -> f64 {
        if r == Reason::End { return 0.0 }
        if self.local { LOCAL_COALESCE } else { COALESCE }
    }
    fn heartbeat(&self) -> f64 { if self.local { LOCAL_HEARTBEAT } else { HEARTBEAT } }

    /// own1810: whether `island` (bound to `thread`) may be drawn now: its thread verified direct now, or once before
    /// and unknown now. Confirmed nested: no, and whatever was kept or queued for the island goes (no call follows).
    /// Never verified and unknown: no (nothing is kept, so a later `Some(true)` starts it as first sight).
    pub fn admits(&mut self, island: &str, thread: &str) -> bool {
        match (self.surface)(thread) {
            Some(true) => { self.direct.insert(thread.to_owned()); true }
            Some(false) => { self.direct.remove(thread); self.islands.remove(island); false }
            None => self.direct.contains(thread),
        }
    }

    /// The thread the island's latest snapshot follows.
    fn thread_of(&self, island: &str) -> Option<String> { Some(self.islands.get(island)?.latest.as_ref()?.thread.clone()) }

    /// A new snapshot of one island at `now`. A thread not admitted (`admits`) is dropped: no trigger, nothing queued.
    pub fn observe(&mut self, snap: Snapshot, now: f64) {
        if !self.admits(&snap.island, &snap.thread) { return }
        let heartbeat = self.heartbeat();
        let i = self.islands.entry(snap.island.clone()).or_default();
        let seen = snap.seen();
        let snap_drawn = snap.drawn;
        i.latest = Some(snap);
        let reason = match &i.sent {
            // First sight (a new island, or every island after a restart): no call for a settled one or one that already
            // shows this moment's line; else once it is past Starting (a job island at birth has nothing to draw).
            None if seen.ended || snap_drawn => None,
            None if seen.key_stage != "Preparing" || seen.picture.is_some() => Some(Reason::Stage),
            // Bug note 2026-12-07T21-28-57: a job that never leaves the Preparing stages (reading, editing, building)
            // and shows no picture was never drawn, and so never had a first call for its heartbeat to follow: the Neon
            // task's island read "Reading" alone for an hour and twenty minutes. Once it works and has something to
            // show, it is drawn.
            None if seen.working && seen.content => Some(Reason::Work),
            None => None,
            Some(s) if seen.ended && !s.ended => Some(Reason::End),
            Some(s) if seen.key_stage != s.key_stage && !seen.ended => Some(Reason::Stage),
            Some(s) if seen.picture.is_some() && seen.picture != s.picture => Some(Reason::Picture),
            Some(s) if seen.evals > s.evals => Some(Reason::Eval),
            Some(s) if seen.status.is_some() && seen.status != s.status && !seen.ended => Some(Reason::Status),
            Some(s) if seen.said.is_some() && seen.said != s.said && !seen.ended => Some(Reason::Said),
            Some(s) if seen.plan_step.is_some() && seen.plan_step != s.plan_step && !seen.ended => Some(Reason::Plan),
            Some(s) if seen.loss_n >= s.loss_n + LOSS_POINTS && i.loss_call.is_none_or(|t| now - t >= LOSS_EVERY) => Some(Reason::Loss),
            // While the job works, every `HEARTBEAT`; never at rest, and not after `QUIET_BEATS` in a row with the
            // thread unmoved until it moves.
            Some(s) if seen.working && i.last_call.is_some_and(|t| now - t >= heartbeat) && (i.quiet < QUIET_BEATS || seen.thread != s.thread) => Some(Reason::Heartbeat),
            Some(_) => None,
        };
        // A run end outranks what was waiting; anything else keeps the first reason's clock.
        match (reason, i.due) {
            (Some(Reason::End), Some((at, r))) if r != Reason::End => i.due = Some((at, Reason::End)),
            (Some(r), None) => i.due = Some((now, r)),
            _ => {}
        }
    }

    /// An island gone from the binding.
    pub fn forget(&mut self, island: &str) { self.islands.remove(island); }

    /// The island to call now, if any: due after coalesce window (`Reason::End` is immediate), `min_gap` after its last
    /// call; the longest waiting first.
    pub fn next(&self, now: f64) -> Option<(String, Reason)> {
        self.islands.iter()
            .filter_map(|(id, i)| {
                let (at, r) = i.due?;
                let ready = (at + self.coalesce(r)).max(i.last_call.map_or(0.0, |t| t + self.min_gap()));
                (ready <= now && i.latest.is_some()).then(|| (ready, id.clone(), r))
            })
            .min_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal).then(a.1.cmp(&b.1)))
            .map(|(_, id, r)| (id, r))
    }

    /// When `next` could next answer (the loop sleeps until then).
    pub fn wake_at(&self) -> Option<f64> {
        self.islands.values().filter_map(|i| {
            let (at, r) = i.due?;
            Some((at + self.coalesce(r)).max(i.last_call.map_or(0.0, |t| t + self.min_gap())))
        }).min_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
    }

    /// The call for `island` starts at `now`: its latest snapshot, and what it saw is remembered.
    pub fn begin(&mut self, island: &str, now: f64) -> Option<Snapshot> {
        let i = self.islands.get_mut(island)?;
        let snap = i.latest.clone()?;
        let seen = snap.seen();
        if i.due.is_some_and(|(_, r)| r == Reason::Loss) || i.sent.as_ref().is_none_or(|s| seen.loss_n >= s.loss_n + LOSS_POINTS) { i.loss_call = Some(now) }
        // The thread moved since the last call: the count starts again; a heartbeat on an unmoved thread adds one.
        let moved = i.sent.as_ref().is_none_or(|s| s.thread != seen.thread);
        let beat = i.due.is_some_and(|(_, r)| r == Reason::Heartbeat);
        i.quiet = if moved { 0 } else if beat { i.quiet + 1 } else { i.quiet };
        i.sent = Some(seen);
        i.last_call = Some(now);
        i.due = None;
        Some(snap)
    }

    /// The island the last call drew, for the next call's `previous_island`.
    pub fn drew(&mut self, island: &str, v: Value) { if let Some(i) = self.islands.get_mut(island) { i.previous = Some(v); i.previous_at = i.last_call } }
    /// When the call that drew `previous` ran.
    pub fn previous_at(&self, island: &str) -> Option<f64> { self.islands.get(island)?.previous_at }
    pub fn previous(&self, island: &str) -> Option<&Value> { self.islands.get(island)?.previous.as_ref() }

    /// Not called now (no key, Islands off): looked at again after `DEFER`.
    pub fn defer(&mut self, island: &str, now: f64) {
        if let Some(i) = self.islands.get_mut(island) {
            if let Some((_, r)) = i.due { i.due = Some((now + DEFER - COALESCE, r)) }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------
// The call.

/// The answer's JSON schema: the prompt's output contract (only title, icon and summary required; the model writes
/// words, code every state).
pub fn schema() -> Value {
    let item = json!({"type": "object", "properties": {
        "id": {"type": "string"}, "title": {"type": "string"}, "label": {"type": "string"},
        "value": {"type": ["number", "string"]}, "highlight": {"type": "boolean"}}, "additionalProperties": false});
    json!({
        "type": "object",
        "properties": {
            "title": {"type": "string"},
            "icon": {"type": "string"},
            // Code's: accepted and ignored (an older habit of the model must not fail the shape check).
            "state": {"type": "string"},
            "stage": {"type": "string"},
            "summary": {"type": "string"},
            "parts": {"type": "array", "items": {"type": "object", "properties": {
                "type": {"type": "string", "enum": ["line", "bars", "stat", "image", "list", "text", "button"]},
                "points": {"type": "array", "items": {"type": "number"}},
                "unit": {"type": "string"}, "max": {"type": "number"}, "value": {"type": ["number", "string"]},
                "baseline": {"type": "object", "properties": {"label": {"type": "string"}, "value": {"type": ["number", "string"]}, "unit": {"type": "string"}}, "additionalProperties": false},
                "items": {"type": "array", "items": item},
                "path": {"type": "string"}, "open": {"type": "string"}, "label": {"type": "string"}, "action": {"type": "string"}},
                "required": ["type"], "additionalProperties": false}},
            // Short names by helper id; a `state` is accepted and ignored (code reads every helper's state).
            "helpers": {"type": "array", "items": {"type": "object", "properties": {"id": {"type": "string"}, "title": {"type": "string"}, "state": {"type": "string"}}, "required": ["id", "title"], "additionalProperties": false}},
            "open": {"type": "string"},
            // Night 8 Nov log sweep, finding 2: "only when the signals give a count" reads as null to the model, and a
            // null rejected the whole answer; code owns progress, so null is accepted as absent.
            "progress": {"type": ["number", "null"]},
            "html": {"type": "string"},
            "sent": {"type": "string"}
        },
        "required": ["title", "icon", "summary"],
        "additionalProperties": false
    })
}

pub fn call<'a>(model: &str, system: &'a str, prompt: crate::background_call::Prompt) -> crate::background_call::Call<'a> {
    crate::background_call::Call { job: JOB, model: model.to_owned(), system, schema: schema(), effort: EFFORT, prompt, history: Vec::new(), session: None }
}

fn hhmm(t: f64) -> String {
    chrono::DateTime::from_timestamp(t as i64, 0).map(|d| d.with_timezone(&chrono::Local).format("%H:%M").to_string()).unwrap_or_default()
}

/// The moment's signals, as the README's contract names them (built from the snapshot alone: no T3 call).
pub fn signals(snap: &Snapshot, island: &Map<String, Value>, previous: Option<&Value>) -> Value {
    let s = &snap.signals;
    let shown = match snap.state.as_str() { "done" | "failed" => stages::Shown::Ended, "waiting" => stages::Shown::Asking, _ => stages::Shown::Running };
    let task = snap.raw.read["thread"]["title"].as_str().map(digest::without_tag).map(str::to_owned)
        .or_else(|| island.get("title").and_then(Value::as_str).map(str::to_owned)).unwrap_or_default();
    let picture_min_ago = snap.image.as_ref().and(s.picture_at).map(|t| ((s.now - t) / 60.0).round().max(0.0));
    // own1810: read for the parent's own working state only; none of them (name, state, count) is in the signals.
    let helpers = helpers_of(snap);
    let mut v = json!({
        "task": task,
        // The island's name now. The island agent names the thing and corrects it when the work changes (bug note
        // 2026-11-10T17-13-24); a name Heimdall gave (`title_fixed`) is copied exactly.
        "title": island.get("title").and_then(Value::as_str).unwrap_or(""),
        "goal": s.brief.as_deref().map(goal),
        "now": hhmm(s.now),
        "elapsed_min": ((s.now - s.started) / 60.0).round(),
        "state_hint": snap.state,
        // The stage word is code's, as the island shows it (the prompt: copy it exactly): Background, Needs approval,
        // Downloading, Labelling and Drafting included.
        "stage": island.get("stage").and_then(Value::as_str).filter(|st| !st.is_empty() && *st != "Starting")
            .unwrap_or(if shown == stages::Shown::Asking { "Asks Heimdall" } else if s.stage == "Starting" { "Reading" } else { s.stage.as_str() }),
        "history": s.history_minutes(shown, &snap.state),
        "recent": s.recent.iter().map(|(t, l)| format!("{} {l}", hhmm(*t))).collect::<Vec<_>>(),
        "counters": counters(snap, picture_min_ago),
    });
    v["job"] = job_of(snap, &helpers);
    // Bug note 2026-12-13T00-19-34: what the job asks is Heimdall's to answer, not the user's: no options to draw.
    if let Some(q) = &snap.question {
        let first = q.items.first();
        v["question"] = json!({"kind": "question", "to": "Heimdall", "prompt": first.map(|i| i.text.clone()).unwrap_or_default(),
            "reason": first.and_then(|i| i.header.clone())});
    } else if let Some(a) = s.approval.as_ref().filter(|_| snap.state == "waiting") {
        let mut l = a.lines();
        v["question"] = json!({"kind": "command", "to": "Heimdall", "prompt": l.next().unwrap_or(""), "reason": l.next().unwrap_or("")});
    }
    if let Some(t) = &s.toby { v["user"] = json!(t) } // the prompt's `user` signal (was `toby` before 14 Nov)
    if let Some(t) = &s.train {
        let evals: Map<String, Value> = t.evals.last().map(|(_, e)| e.iter().map(|(k, x)| (k.clone(), if (0.0..=1.0).contains(x) { json!((x * 1000.0).round() / 10.0) } else { json!(x) })).collect()).unwrap_or_default();
        v["metrics"] = json!({"run": t.run, "status": t.status, "step": t.step, "total_steps": t.total, "loss": t.loss,
            "evals_percent": evals, "eval_step": t.evals.last().map(|e| e.0), "tok_s": t.tok_s, "mac_memory_gb": t.mem_gb});
    }
    if !s.merged.is_empty() { v["merged"] = json!(s.merged) }
    // Bug note 2026-12-07T21-30-06: what it did lately in words, its latest reasoning line and its plan.
    let actions: Vec<String> = s.actions.iter().filter(|(_, l)| !helper_action(l)).map(|(t, l)| format!("{} {l}", hhmm(*t))).collect();
    if !actions.is_empty() { v["actions"] = json!(actions) }
    if let Some(t) = &s.thought { v["thinking"] = json!(t) }
    if !s.plan.is_empty() {
        let steps: Vec<Value> = s.plan.iter().take(stages::worklog::PLAN_STEPS).map(|(t, st)| json!([st, t])).collect();
        v["plan"] = json!({"steps": steps, "done": s.plan.iter().filter(|(_, st)| st == "done").count(), "total": s.plan.len()});
        if let Some((i, _, t)) = stages::worklog::plan_now(&s.plan) { v["plan"]["now"] = json!(t); v["plan"]["step"] = json!(i) }
    }
    if let Some(st) = s.status.as_deref().and_then(read_status) { v["status"] = st }
    if let Some(p) = previous { v["previous_island"] = carried(p) }
    v["sent"] = json!(island.get("sent").and_then(Value::as_str).map(digest::one_line).unwrap_or_default());
    if !crate::islands::names::worker_may_name(island, &task, s.toby_at) { v["title_fixed"] = json!(true) }
    v
}

// The smart input (Toby, 6 Nov 12:06: "the whole thread is wasteful, and only the last message is too little"): the
// brief's goal, a compact window of the agent's recent lines and signals (own1810: no sub-agent's), and the previous
// island as the carried history ("this was happening"); no running notes beside it.

/// own1810: a work-log line that tells of starting helpers (`stages::worklog`'s own wording for its `helper` kind:
/// "Started a helper", "Started a review", "Started 3 helpers", "Started 2 reviews"): a count of nested jobs, left out.
pub fn helper_action(line: &str) -> bool {
    matches!(line, "Started a helper" | "Started a review")
        || line.strip_prefix("Started ").and_then(|r| r.strip_suffix(" helpers").or_else(|| r.strip_suffix(" reviews")))
            .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

/// The goal the island serves: the brief itself (never Heimdall's task preamble, `stages::brief_of`), its opening at
/// most `GOAL_CHARS`, on one line.
pub const GOAL_CHARS: usize = 1000;
fn goal(brief: &str) -> String { digest::clip(&digest::one_line(brief), GOAL_CHARS) }

/// Every helper of the job, as code read it from the thread (`islands::helpers`). own1810: only the parent's own
/// working state is read from them (`job_of`, the heartbeat); they never reach the signals.
pub fn helpers_of(snap: &Snapshot) -> Vec<crate::islands::helpers::Helper> {
    let hs = crate::islands::helpers::read(&snap.raw.native, &snap.raw.children);
    if hs.is_empty() { crate::islands::helpers::from_names(&snap.signals.subs_open, &snap.signals.subs_names) } else { hs }
}

/// The whole job's state as code reads it from the thread (islands audit, 17 Nov): `working` while T3 runs its turn, a
/// helper works or a background command it started has not reported back; `waiting` on a question; `finished`,
/// `failed` or `stopped` once over; `unknown` when nothing says (its turn ended, no helper or command is known to run,
/// and the binding has not settled it: a delegated helper idle between turns looks like this). With T3's run status and
/// its own background commands at work; own1810: never how many helpers work.
pub fn job_of(snap: &Snapshot, helpers: &[crate::islands::helpers::Helper]) -> Value {
    let run = snap.raw.read["thread"]["status"].as_str().unwrap_or("");
    let active = matches!(run, "preparing" | "queued" | "starting" | "running");
    let open = helpers.iter().filter(|h| h.state.open()).count();
    let background = snap.signals.background_open;
    let state = match snap.state.as_str() {
        "waiting" => "waiting",
        "done" => "finished",
        "failed" if matches!(run, "interrupted" | "cancelled") => "stopped",
        "failed" => "failed",
        _ if active || open > 0 || background > 0 => "working",
        _ => "unknown",
    };
    let mut v = json!({"state": state});
    if !run.is_empty() { v["run"] = json!(run) }
    if background > 0 { v["background_commands"] = json!(background) }
    v
}

/// The counters that say something: only those that are there (no zeros, no empty lists).
fn counters(snap: &Snapshot, picture_min_ago: Option<f64>) -> Value {
    let s = &snap.signals;
    let mut m = Map::new();
    if let Some(p) = s.passed.filter(|p| *p > 0) { m.insert("tests_passed".into(), json!(p)); }
    // Bug note 2026-12-07T21-30-06: how much it did (the card shows these; the writer may cite them).
    if s.tools > 0 { m.insert("tool_calls".into(), json!(s.tools)); }
    if s.files > 0 { m.insert("files_touched".into(), json!(s.files)); }
    if !s.sources.is_empty() { m.insert("sources".into(), json!(s.sources)); }
    if let Some(p) = &snap.image {
        m.insert("latest_picture".into(), json!(p));
        if let Some(a) = picture_min_ago { m.insert("picture_min_ago".into(), json!(a)); }
    }
    Value::Object(m)
}

/// A now line older than this is old: the writer sees it marked, the island draws it dimmed with its age.
pub const OLD_LINE_MIN: f64 = 10.0;

/// Marks the previous island with its age in minutes, and `old` once its now line is `OLD_LINE_MIN` old: what was
/// shown, not what is true now (islands audit, 17 Nov: one now line repeated five times while the agent moved on).
pub fn age_previous(signals: &mut Value, secs: f64) {
    let Some(p) = signals.get_mut("previous_island").filter(|p| p.is_object()) else { return };
    let min = (secs / 60.0).round().max(0.0);
    p["age_min"] = json!(min);
    if min >= OLD_LINE_MIN { p["old"] = json!(true) }
}

/// The previous island as the history it carries: what it said and drew, without the fallback parts and helper rows
/// that repeat it.
pub fn carried(previous: &Value) -> Value {
    let mut p = previous.clone();
    if let Some(o) = p.as_object_mut() { for k in ["parts", "helpers", "sent", "open", "progress"] { o.remove(k); } }
    p
}

/// A title that names nothing yet ("Task", "Task 2": `binding::task_island` found no words): the agent may name it.
pub fn placeholder_title(t: &str) -> bool {
    let t = t.trim();
    t.is_empty() || t == "Task" || t.strip_prefix("Task ").is_some_and(|n| n.chars().all(|c| c.is_ascii_digit()))
}

fn status_path(p: &str) -> std::path::PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(rest),
        None => std::path::PathBuf::from(p),
    }
}

/// A status file's size and modification time (ns), for the trigger.
fn status_stamp(p: &str) -> Option<(u64, i128)> {
    let m = std::fs::metadata(status_path(p)).ok()?;
    let t = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos() as i128;
    Some((m.len(), t))
}

/// The task's status file as the signals carry it: one JSON object of at most `STATUS_BYTES`.
pub fn read_status(p: &str) -> Option<Value> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(status_path(p)).ok()?.take(STATUS_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > STATUS_BYTES { return None }
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    v.is_object().then_some(v)
}

// What it was sent to do (bug note 2026-11-01T05-50-57; Toby, 1 Nov 05:50, looking at an island: "I just don't know"
// what it's for). The binding writes `sent` from the task title when the island is made; an island still without one
// (a title that gave nothing, an island older than the line) gets it from this job, once: the signals carry `sent` ("" while
// there is none), the message asks for it only then, `check` holds it to one plain line and `apply` never replaces one.
// The system prompt is the frozen copy of the final agent prompt (Toby 03:37: "use them as they are"), so the ask
// rides in the message.

/// The message's ask for the sent line, while the island has none.
pub const SENT_ASK: &str = "This island has no `sent` line yet. Add `sent` to your answer, once: what the agent was sent to do, taken from `task` and `brief`, \
one plain line starting with a verb in the imperative, at most 90 characters (\"Promote the allowed models into the 1.0 release\"). \
It stays under the title for the whole job, so it is the errand, never its status, stage, progress or result; no ids, paths, \
branch names or project prefixes.";

fn wants_sent(signals: &Value) -> bool { signals["sent"].as_str().is_some_and(|s| s.trim().is_empty()) }

/// The one user message: the signals, then the ask (tools/run_agent.py).
pub fn message(signals: &Value) -> String {
    let sent = if wants_sent(signals) { format!(" {SENT_ASK}") } else { String::new() };
    format!("<signals>\n{}\n</signals>\n\nDraw the island for this moment.{sent}", serde_json::to_string_pretty(signals).unwrap_or_default())
}

/// The repair turn: the whole input again, the answer, and the checks it failed (once; never more).
pub fn repair_message(msg: &str, answer: &str, failures: &[String]) -> String {
    format!("{msg}\n\nYour answer was:\n{answer}\n\nIt fails these checks: {}. Answer again with the corrected island, changing only what the checks require.", failures.join("; "))
}

/// The answer's JSON object (a stray fence or a sentence around it is cut away).
pub fn parse(answer: &str) -> Result<Map<String, Value>> {
    let t = answer.trim();
    let (a, b) = (t.find('{').context("not one JSON object")?, t.rfind('}').context("not one JSON object")?);
    let v: Value = serde_json::from_str(&t[a..=b]).context("not one JSON object")?;
    v.as_object().cloned().context("not one JSON object")
}

/// Every number written in `text` (`3,100` and `0.42` and `83%` alike; a comma counts only as a thousands
/// separator, so a JSON array `[0.32,0.33]` reads as two numbers).
fn numbers(text: &str) -> Vec<f64> {
    let cs: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut cur = String::new();
    for (i, c) in cs.iter().copied().chain(std::iter::once(' ')).enumerate() {
        let thousands = c == ',' && !cur.is_empty() && !cur.contains('.')
            && cs.get(i + 1..i + 4).is_some_and(|d| d.iter().all(char::is_ascii_digit)) && cs.get(i + 4).is_none_or(|d| !d.is_ascii_digit());
        if c.is_ascii_digit() || (c == '.' && !cur.is_empty() && !cur.contains('.')) || thousands { if c != ',' { cur.push(c) } continue }
        if !cur.is_empty() {
            if let Ok(v) = cur.trim_end_matches('.').parse::<f64>() { out.push(v) }
            cur.clear();
        }
    }
    out
}

/// The small counts the signals spell out ("Heimdall's three fixes", "two local commits"): the agent writes them as
/// digits, so they count as numbers the signals carry (night review H3, 6 Nov: since the input lost the brief's
/// digits and the files and commits counts, 3 and 2 taken from those words failed on most wakes of the sleep pass).
fn word_numbers(text: &str) -> Vec<f64> {
    const WORDS: [&str; 20] = ["one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven", "twelve",
        "thirteen", "fourteen", "fifteen", "sixteen", "seventeen", "eighteen", "nineteen", "twenty"];
    let lower = text.to_lowercase();
    let mut out: Vec<f64> = lower.split(|c: char| !c.is_ascii_alphabetic()).filter_map(|w| WORDS.iter().position(|n| *n == w)).map(|i| (i + 1) as f64).collect();
    out.sort_by(f64::total_cmp);
    out.dedup();
    out
}

/// The counts the signals carry as lists rather than digits: each list's length (F7, 10 Nov; own1810: no sub-agent
/// list is carried, so no helper count is grounded). Only lists: an object's key count is no count Toby reads.
fn implied_counts(signals: &Value) -> Vec<f64> {
    fn walk(v: &Value, out: &mut Vec<f64>) {
        match v {
            Value::Array(a) => {
                if !a.is_empty() { out.push(a.len() as f64) }
                a.iter().for_each(|x| walk(x, out));
            }
            Value::Object(o) => o.values().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    let mut out = vec![];
    walk(signals, &mut out);
    out.sort_by(f64::total_cmp);
    out.dedup();
    out
}

/// A number the signals carry (to its shown precision, or as a percentage of a share).
fn grounded(v: f64, known: &[f64]) -> bool {
    known.iter().any(|n| (n - v).abs() <= (0.01 * n.abs()).max(0.005) || (n * 100.0 - v).abs() <= 0.5)
}

fn num(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str().and_then(|s| s.replace(',', "").trim().parse().ok()))
}

/// A zero or bookkeeping counter (`BANNED`), in a stat, a bar or a list row.
fn banned(p: &Value) -> Option<String> {
    let words = |v: &Value| v.as_str().unwrap_or("").to_lowercase();
    let mut texts = vec![words(&p["unit"]), words(&p["label"])];
    for it in p["items"].as_array().into_iter().flatten() { texts.push(words(&it["label"])); texts.push(words(&it["title"])); }
    let joined = texts.join(" ");
    if let Some(b) = BANNED.iter().find(|b| {
        joined.match_indices(**b).any(|(i, _)| joined[..i].chars().next_back().is_none_or(|c| !c.is_alphanumeric()) && joined[i + b.len()..].chars().next().is_none_or(|c| !c.is_alphanumeric()))
    }) {
        return Some(format!("a bookkeeping counter ({b}) is not progress"));
    }
    if p["type"] == "stat" && num(&p["value"]) == Some(0.0) { return Some("a counter of 0".into()) }
    None
}

/// The answer, checked: what may be written, and every failed check (for the one repair turn).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Checked {
    pub title: Option<String>,
    pub icon: Option<String>,
    pub summary: Option<String>,
    pub parts: Vec<Value>,
    /// own1810: always empty (no helper is named); `apply` never writes names.
    pub helpers: Option<Vec<Value>>,
    pub open: Option<String>,
    /// What the job was sent to do, only for an island without one (written once, never replaced).
    pub sent: Option<String>,
    /// The model's HTML for the island body (checked by the app's own gate); its `parts` become the fallback.
    pub html: Option<String>,
    /// What the island agent drew (its answer as it stands after the checks), for `previous_island`.
    pub drew: Value,
    pub failures: Vec<String>,
}

/// Checks one answer against the contract and the moment's signals. Text and buttons stay the binding's (the question
/// text is on the island, the answer on the notch card, 24 Oct), so they are not written; a picture must be the
/// island's stored latest picture; a line's points and every number must be in the signals.
pub fn check(answer: &str, signals: &Value, snap: &Snapshot) -> Checked {
    let mut c = Checked::default();
    let o = match parse(answer) { Ok(o) => o, Err(e) => { c.failures.push(format!("{e}")); return c } };
    c.drew = Value::Object(o.clone());
    let text = signals.to_string();
    let mut known = numbers(&text);
    known.extend(word_numbers(&text));
    known.extend(implied_counts(signals));
    let s = |k: &str| o.get(k).and_then(Value::as_str).map(str::trim).unwrap_or("").to_owned();
    let title = s("title");
    // The title is code's and the answer copies it: only a name the agent gives a placeholder island is held to the
    // limits (review: a code title over them must not cost a repair turn on every wake).
    let copied = signals["title"].as_str().is_some_and(|t| t == title && !placeholder_title(t));
    if signals["title_fixed"] == true && !copied { c.failures.push(format!("title is Heimdall's name \"{}\": copy it exactly", signals["title"].as_str().unwrap_or(""))) }
    if !copied && (title.split_whitespace().count() > TITLE_WORDS || title.chars().count() > TITLE_CHARS) { c.failures.push(format!("title \"{title}\" over {TITLE_WORDS} words or {TITLE_CHARS} characters")) }
    else if !title.is_empty() && crate::islands::tools::style_problem(&snap.island, json!({"title": title}).as_object().unwrap(), false).is_none() { c.title = Some(title) }
    let stage = s("stage");
    if stage.split_whitespace().count() > STAGE_WORDS { c.failures.push(format!("stage \"{stage}\" over {STAGE_WORDS} words")) }
    // The state is code's (islands audit, 17 Nov: the model's "failed" over a stopped helper was a red island); an
    // answer's `state` is read and ignored.
    let summary = digest::one_line(&s("summary"));
    let n = summary.chars().count();
    let invented: Vec<f64> = numbers(&summary).into_iter().filter(|x| !grounded(*x, &known)).collect();
    if n > SUMMARY_CHARS { c.failures.push(format!("summary {n} characters (at most {SUMMARY_CHARS})")) }
    else if !invented.is_empty() { c.failures.push(format!("the summary's {} is not in the signals", number(invented[0]))) }
    else if !summary.is_empty() { c.summary = Some(summary) }
    c.icon = crate::islands::icon(&s("icon"));
    let mut graphics = 0;
    for p in o.get("parts").and_then(Value::as_array).into_iter().flatten() {
        let ty = p["type"].as_str().unwrap_or("");
        if !["line", "bars", "stat", "image", "list", "text", "button"].contains(&ty) { c.failures.push(format!("part {ty}")); continue }
        // Text and buttons are the binding's (never written), so they are not checked either.
        if ty == "text" || ty == "button" { continue }
        if let Some(why) = banned(p) { c.failures.push(why); continue }
        let part = match ty {
            "line" => {
                let pts: Vec<f64> = p["points"].as_array().into_iter().flatten().filter_map(Value::as_f64).filter(|x| x.is_finite()).collect();
                if pts.len() < 2 { continue }
                if pts.iter().any(|x| !grounded(*x, &known)) { c.failures.push("line points that are not in the signals".into()); continue }
                json!({"type": "line", "points": pts[pts.len().saturating_sub(LINE_POINTS)..], "unit": digest::clip(p["unit"].as_str().unwrap_or(""), 12)})
            }
            "stat" => {
                let Some(x) = num(&p["value"]).filter(|x| x.is_finite()) else { continue };
                if !grounded(x, &known) { c.failures.push(format!("stat {} is not in the signals", p["value"])); continue }
                let mut st = json!({"type": "stat", "value": p["value"].as_str().map(str::to_owned).unwrap_or_else(|| number(x)), "unit": digest::clip(p["unit"].as_str().unwrap_or(""), 16)});
                if let Some(b) = p["baseline"].as_object().filter(|b| b.get("value").and_then(num).is_some_and(|v| grounded(v, &known))) { st["baseline"] = Value::Object(b.clone()) }
                st
            }
            "bars" => {
                let items: Vec<Value> = p["items"].as_array().into_iter().flatten().filter_map(|b| {
                    let l = digest::clip(&digest::one_line(b["label"].as_str()?), 14);
                    let x = num(&b["value"]).filter(|x| x.is_finite() && *x >= 0.0)?;
                    if !grounded(x, &known) { return None }
                    let mut it = json!({"label": l, "value": x});
                    if b["highlight"] == true { it["highlight"] = json!(true) }
                    Some(it)
                }).take(BARS_CAP).collect();
                if items.len() < 2 { c.failures.push("bars need two values from the signals".into()); continue }
                let mut b = json!({"type": "bars", "items": items, "unit": digest::clip(p["unit"].as_str().unwrap_or(""), 8)});
                if let Some(m) = p["max"].as_f64() { b["max"] = json!(m) }
                b
            }
            "list" => {
                let items: Vec<Value> = p["items"].as_array().into_iter().flatten().enumerate().filter_map(|(n, it)| {
                    let t = digest::clip(&digest::one_line(it["title"].as_str().or(it["label"].as_str())?), 32);
                    (!t.is_empty()).then(|| json!({"id": format!("a{n}"), "title": t, "value": digest::clip(it["value"].as_str().unwrap_or(""), 16)}))
                }).take(LIST_CAP).collect();
                if items.is_empty() { continue }
                json!({"type": "list", "items": items})
            }
            _ => {
                let path = p["path"].as_str().unwrap_or("").trim().to_owned();
                if snap.image.as_deref() != Some(path.as_str()) || !crate::islands::picture(&path) { c.failures.push(format!("image path {path} is not the latest picture")); continue }
                // A picture older than 15 minutes is stale while the work moves on (only a done job may show it).
                let age = snap.signals.picture_at.map(|t| (snap.signals.now - t) / 60.0);
                if snap.state != "done" && age.is_some_and(|m| m > PICTURE_FRESH_MIN) { c.failures.push(format!("the picture is {} minutes old: stale while the work moves on", age.unwrap_or(0.0).round())); continue }
                json!({"type": "image", "path": path, "open": path})
            }
        };
        if graphics >= PARTS_CAP { c.failures.push(format!("more than {PARTS_CAP} graphic parts")); break }
        graphics += 1;
        let mut part = part;
        part[OWN_PART] = json!(true);
        c.parts.push(part);
    }
    // own1810: no helper is named on a parent's island; an answer's `helpers` is accepted and dropped, and names an
    // earlier answer wrote are cleared.
    c.helpers = Some(vec![]);
    let sent = digest::one_line(&s("sent"));
    if wants_sent(signals) && !sent.is_empty() {
        let n = sent.chars().count();
        let invented: Vec<f64> = numbers(&sent).into_iter().filter(|x| !grounded(*x, &known)).collect();
        let first = sent.split_whitespace().next().unwrap_or("").to_lowercase();
        if n > SENT_CHARS { c.failures.push(format!("sent {n} characters (at most {SENT_CHARS})")) }
        else if sent.split_whitespace().count() < 2 { c.failures.push("sent is one word: say what the agent was sent to do".into()) }
        else if sent.contains("://") || sent.contains("[heimdall:") || sent.split_whitespace().any(|w| w.starts_with('/') || w.starts_with("~/")) {
            c.failures.push("sent carries a path, link or tag".into())
        }
        else if first.len() > 5 && first.ends_with("ing") {
            c.failures.push(format!("sent starts with \"{first}\": the errand in the imperative, not its status"))
        }
        else if !invented.is_empty() { c.failures.push(format!("the sent line's {} is not in the signals", number(invented[0]))) }
        else { c.sent = Some(sent) }
    }
    let html = o.get("html").and_then(Value::as_str).unwrap_or("").trim().to_owned();
    if !html.is_empty() {
        match check_html(&html, signals, &known, snap) {
            Ok(()) => c.html = Some(html),
            Err(why) => c.failures.push(why),
        }
    }
    // A wait for an app to quit is said only while the newest activity shows it live (`quit_wait_live`).
    if !quit_wait_live(signals) {
        if c.summary.as_deref().is_some_and(says_quit_wait) {
            c.summary = None;
            c.failures.push(QUIT_WAIT_FAILURE.into());
        }
        if c.html.as_deref().is_some_and(says_quit_wait) {
            c.html = None;
            c.failures.push(format!("the graphic: {QUIT_WAIT_FAILURE}"));
        }
    }
    let open = s("open");
    if !open.is_empty() {
        // A page the work served, or a file the island viewer shows or a folder (revealed in Finder): absolute or `~/`
        // only, and nothing that could run (review, 30 Oct: a prompt in a thread must not make one click launch an app).
        let real = if open.starts_with("http://") || open.starts_with("https://") { signals.to_string().contains(&open) } else { safe_open_path(&open) };
        if real { c.open = Some(open) } else { c.failures.push(format!("open target {open} does not exist")) }
    }
    c
}

// Bug note 2026-11-22T23-51-34, back on 24 Nov 01:54 ("100% · Waiting for Heimdall T3 to quit" with no waiter running).
// The "Heimdall app" crewmate lives in one thread for days (152 runs by then); its `task` (the thread title), `sent`
// and `goal` (the thread's first brief, carried into every later run and read again after each restart) all still
// describe the 22 Nov errand: "install the staged build ... a waiter swaps it in when Heimdall T3 quits". On a run with
// little of its own to say (a notification, a heartbeat) the model drew progress toward that goal: "Tests ✓ · Signature
// ✓ · Swap in · waiter armed · Installed" and "Waiting for T3 to quit to swap in", again and again on 23-24 Nov, long
// after the install (the 01:52:51 call answered a run that was only a "commands finished" notice). So a wait on an app quitting needs a live signal: the run's newest lines say it.

/// How many of the newest `recent` lines can show a live quit wait.
pub const QUIT_WAIT_RECENT: usize = 4;
const QUIT_WAIT_FAILURE: &str = "it says the job waits for an app to quit, but the newest lines in `recent` show no such wait: say what they show";

/// Whether `text` claims the job waits on an app quitting (a quit waiter, "once T3 quits", "waiting for ... to quit").
pub fn says_quit_wait(text: &str) -> bool {
    let t = text.to_lowercase();
    t.contains("quit") || t.contains("waiter")
}

/// Whether the run's newest activity shows a quit wait live: one of the newest `QUIT_WAIT_RECENT` lines of `recent` (the
/// agent's own lines and its commands) names it. The goal, the sent line, the title, Heimdall's message and the previous
/// island never do: they describe the errand or what was shown, not what runs now.
pub fn quit_wait_live(signals: &Value) -> bool {
    let recent: Vec<&str> = signals["recent"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    recent.iter().rev().take(QUIT_WAIT_RECENT).any(|l| says_quit_wait(l))
}

/// The model's HTML against the gate and the signals: it must pass the app's sanitizer untouched (nothing stripped);
/// every number Toby reads in it (its text, the chart tags' data as the gate parsed it, percentages in its styles such
/// as a bar's width) must be in the signals (a share of two numbers there counts, as a percentage or a ring); no
/// bookkeeping counter (`BANNED`); and every picture must be the island's latest (fresh unless the job is done) or
/// the status file's own.
pub fn check_html(html: &str, signals: &Value, known: &[f64], snap: &Snapshot) -> std::result::Result<(), String> {
    let status_picture = signals["status"]["picture"].as_str().map(str::to_owned);
    let latest = snap.image.clone();
    let clean = island_html::sanitize(html, &|p| {
        let p = p.to_string_lossy();
        p.as_ref() == latest.as_deref().unwrap_or("\0") || Some(p.as_ref()) == status_picture.as_deref()
    }).map_err(|e| format!("html refused: {e}"))?;
    if !clean.stripped.is_empty() {
        return Err(format!("html uses what islands do not draw: {}", clean.stripped.join(", ")));
    }
    let age = snap.signals.picture_at.map(|t| (snap.signals.now - t) / 60.0);
    if clean.images.iter().any(|i| latest.as_deref() == Some(i.as_str())) && snap.state != "done" && age.is_some_and(|m| m > PICTURE_FRESH_MIN) {
        return Err(format!("the picture is {} minutes old: stale while the work moves on", age.unwrap_or(0.0).round()));
    }
    let mut known = known.to_vec();
    known.extend(shares(signals));
    let text = island_html::visible_text(&clean.html);
    let mut shown = text.clone();
    for d in &clean.chart_data { shown.push(' '); shown.push_str(&d.replace('|', " ").replace(':', " ")) }
    // A width in percent (a bar) is a number Toby reads as a length; other percentages (a radius) are style.
    for st in &clean.styles {
        let l = st.to_lowercase();
        for (k, _) in l.match_indices("width:") {
            let v: String = l[k + 6..].trim_start().chars().take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '%').collect();
            if let Some(d) = v.strip_suffix('%') { shown.push(' '); shown.push_str(d); }
        }
    }
    if let Some(why) = banned(&json!({"label": text})) { return Err(why) }
    // A failure mark only where the signals say failed: a stopped or replaced helper is not failed (islands audit, 17
    // Nov: 54 updates in a week drew a red cross where nothing had failed).
    let failed = signals["state_hint"] == "failed";
    if !failed && (html.contains('\u{2717}') || html.contains('\u{2718}') || html.contains("class=\"bad") || html.contains("class='bad")) {
        return Err("the html marks a failure (\u{2717}) where nothing failed: stopped or replaced is not failed".into());
    }
    let invented: Vec<f64> = numbers(&shown).into_iter().filter(|x| !grounded(*x, &known) && *x != 100.0 && *x != 0.0).collect();
    if let Some(x) = invented.first() { return Err(format!("the html's {} is not in the signals", number(*x))) }
    Ok(())
}

/// Shares the signals imply: a status file's `progress` (done of total) and the code's own progress, as fractions.
fn shares(signals: &Value) -> Vec<f64> {
    let mut out = vec![];
    for p in [&signals["status"]["progress"], &signals["metrics"]] {
        let d = num(&p["done"]).or_else(|| num(&p["step"]));
        let t = num(&p["total"]).or_else(|| num(&p["total_steps"]));
        if let (Some(d), Some(t)) = (d, t.filter(|t| *t > 0.0)) { out.push(d / t) }
    }
    out
}

/// File kinds an island's open target may name: what Heimdall's viewer shows (pages, notes, pictures, PDFs, audio,
/// video, office documents). Anything else (apps, installers, scripts that run on a click, unknown types) is refused.
pub const OPENABLE: [&str; 38] = ["md", "markdown", "txt", "log", "csv", "tsv", "json", "jsonl", "html", "htm", "pdf", "png", "jpg", "jpeg",
    "gif", "webp", "heic", "tif", "tiff", "svg", "mp3", "wav", "m4a", "aif", "aiff", "flac", "ogg", "mp4", "mov", "m4v", "webm", "docx",
    "xlsx", "pptx", "key", "pages", "numbers", "rtf"];

/// An open target path that is safe to click: absolute or `~/`, there, and a folder or an `OPENABLE` file without an
/// executable bit.
pub fn safe_open_path(open: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let path = match open.strip_prefix("~/") {
        Some(rest) => match std::env::var("HOME") { Ok(h) => format!("{h}/{rest}"), Err(_) => return false },
        None if open.starts_with('/') => open.to_owned(),
        None => return false,
    };
    let p = std::path::Path::new(&path);
    let Ok(m) = std::fs::metadata(p) else { return false };
    if m.is_dir() {
        let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        return !["app", "pkg", "mpkg", "bundle", "framework", "workflow", "action", "prefpane", "plugin", "kext", "scptd", "xpc", "appex"].contains(&ext.as_str());
    }
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    OPENABLE.contains(&ext.as_str()) && m.permissions().mode() & 0o111 == 0
}

fn number(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e12 { return format!("{}", v as i64) }
    let t = format!("{v:.2}");
    t.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// Writes the checked answer into the island under the folder lock: this job's parts replace its last ones (and the
/// plan refresher's old ones), before every other writer's (the question text, the band last); an answer without parts
/// clears its graphic (each moment's graphic is drawn anew). The now line marks the run as the agent's
/// (`summaryRun`, `summaryStage`: code's first-sentence fallback steps back while the moment lasts). Title, icon and the open target are
/// written as checked; helpers' names never (own1810: any left from before are cleared); the state never (it is code's).
/// A nested worker's hidden island is never written. Returns whether anything changed.
pub fn apply(root: &Root, island: &str, run: &str, moment: &str, task: &str, asked_at: Option<f64>, c: &Checked) -> Result<bool> {
    let named = std::cell::RefCell::new(None);
    let out = root.locked(|| {
        // Lane R: nor written over once it became its report island during the call.
        let Some(mut o) = root.read(island).filter(|o| !crate::islands::kept_report::is_report(o)) else { return Ok(false) };
        // own1810: an island hidden as a nested worker's is never written (its answer may have been asked before).
        if crate::islands::surface::nested(&o) { return Ok(false) }
        // A slow answer or repair can arrive after the worker has moved to another run or stage.
        // Compare under the same folder lock as the write, before replacing any part of the island.
        if o.contains_key("jobHold") || o.get("boundRun").and_then(Value::as_str).is_some_and(|id| id != run)
            || o.get("boundMoment").and_then(Value::as_str).is_some_and(|stage| stage != moment)
            || (matches!(o.get("state").and_then(Value::as_str), Some("done" | "failed")) && moment != "end")
        { return Ok(false) }
        let mut patch = Map::new();
        let others: Vec<Value> = o.get("parts").and_then(Value::as_array).into_iter().flatten()
            .filter(|p| p.get(OWN_PART).is_none() && p.get(REFRESHER_PART).is_none()).cloned().collect();
        // The model's HTML leads; its parts are the fallback the app draws if the HTML cannot be (`resolve_html`).
        let own: Vec<Value> = match &c.html {
            Some(h) => vec![json!({"type": "html", "html": h, "fallback": c.parts, OWN_PART: true})],
            None => c.parts.clone(),
        };
        patch.insert("parts".into(), Value::Array(own.into_iter().chain(others).collect()));
        if let Some(s) = &c.summary {
            // When this line was first written: an old line is drawn dimmed with its age (islands audit, 17 Nov).
            if o.get("summary").and_then(Value::as_str) != Some(s.as_str()) { patch.insert("summaryAt".into(), json!(now_s().round())); }
            patch.insert("summary".into(), json!(s));
            patch.insert("summaryRun".into(), json!(run));
            patch.insert("summaryStage".into(), json!(moment));
        }
        // The island agent names the thing (bug note 2026-11-10T17-13-24): over code's placeholder and its own earlier
        // name, over one Heimdall gave only once the thread was sent newer work (`names::worker_may_name`, bug note
        // 2026-12-12T15-17-44), and never a name another island shows (bug
        // note 2026-11-06T12-02-01: three islands said "Feedback inbox").
        let taken = |t: &str| root.all().iter().any(|(id, x)| id != island && x.get("title").and_then(Value::as_str).is_some_and(|y| y.trim().eq_ignore_ascii_case(t.trim())));
        if let Some(t) = c.title.as_ref().filter(|t| crate::islands::names::worker_may_name(&o, task, asked_at) && !taken(t)) {
            if o.get("title").and_then(Value::as_str) != Some(t.as_str()) {
                patch.insert("title".into(), json!(t));
                patch.insert("titleBy".into(), json!(crate::islands::names::BY_WORKER));
            }
        }
        if let Some(i) = &c.icon { patch.insert("icon".into(), json!(i)); }
        // own1810: no helper is named on the island, whatever the answer held; names written before are cleared.
        patch.insert("helpers".into(), Value::Null);
        if let Some(t) = &c.open { patch.insert("open".into(), json!(t)); }
        // Written once: an island that has its errand keeps it, whatever a later answer says.
        if let Some(t) = c.sent.as_ref().filter(|_| o.get("sent").and_then(Value::as_str).is_none_or(|x| x.trim().is_empty())) { patch.insert("sent".into(), json!(t)); }
        patch.retain(|k, v| o.get(k).unwrap_or(&Value::Null) != v);
        if patch.is_empty() { return Ok(false) }
        crate::islands::files::merge(&mut o, &patch);
        crate::islands::tools::stamp_now(&mut o, &patch);
        crate::islands::files::write_atomic(&root.file(island), &Value::Object(o.clone()))?;
        if let (Some(t), Some(th)) = (patch.get("title").and_then(Value::as_str), crate::islands::names::thread_of(&o)) {
            *named.borrow_mut() = Some((th.to_owned(), t.to_owned()));
        }
        Ok(true)
    });
    // Kept for the thread, so a re-made island comes back under it (bug note 2026-11-10T18-32-39).
    if let Some((th, t)) = named.into_inner() { crate::islands::names::remember(root, &th, &t, crate::islands::names::BY_WORKER) }
    out
}

// ---------------------------------------------------------------------------------------------------------
// The loop.

/// The model behind the call (`Live`: the shared call path; tests: a fake).
#[async_trait::async_trait]
pub trait Model: Send + Sync {
    async fn ask(&self, e: &crate::background_call::Endpoint, message: String) -> Result<String>;
}

pub struct Live;

#[async_trait::async_trait]
impl Model for Live {
    async fn ask(&self, e: &crate::background_call::Endpoint, message: String) -> Result<String> {
        let model = e.model.clone().unwrap_or_else(crate::background_model::anthropic_model);
        Ok(crate::background_call::ask(e, &call(&model, SYSTEM, message.into())).await?.text)
    }
}

#[derive(Clone)]
pub struct Config {
    pub root: Root,
    pub endpoint: Arc<dyn Fn() -> crate::background_call::Endpoint + Send + Sync>,
    /// Background Tasks ▸ Islands on and the agent allowed.
    pub enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    pub model: Arc<dyn Model>,
    /// own1810: whose islands are drawn (`live_surface` in the app; tests inject their own).
    pub surface: Surface,
}

fn now_s() -> f64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs_f64() }

// ---- Out of every account: one visible line (night 1111, lane I) ----
// The islands worker follows a usable account through `background_fallback::route` (the same Claude model on another
// Claude Code account, the spent one skipped). When nothing is usable its calls stop: that is no longer silent. One
// line on Scheduled's guarantee ("Not sure") says so until a call goes through again (`islands::guarantee::write`).

fn out_path(root: &Root) -> std::path::PathBuf { root.0.join("island-agent-out.json") }

/// The line Scheduled shows while the islands worker cannot run, if it cannot.
pub fn out_line(root: &Root) -> Option<String> {
    crate::islands::files::read_object(&out_path(root))?.get("line").and_then(Value::as_str).map(str::to_owned)
}

/// Records that the worker cannot run (`Some(line)`) or runs again (`None`); logs each change once.
pub fn note_out(root: &Root, line: Option<&str>) {
    let was = out_line(root);
    if was.as_deref() == line { return }
    match line {
        Some(l) => {
            eprintln!("Island agent: {l}");
            if let Err(e) = crate::islands::files::write_atomic(&out_path(root), &json!({"line": l, "since": now_s() as i64})) { eprintln!("Island agent: out line not written: {e:#}") }
        }
        None => {
            let _ = std::fs::remove_file(out_path(root));
            if was.is_some() { eprintln!("Island agent: island updates run again") }
        }
    }
}

/// Why a task endpoint without a credential cannot run: every account spent (until when), or nothing connected.
pub fn out_reason(e: &crate::background_call::Endpoint, now_ms: u64) -> String {
    match crate::background_gate::spent_until(e.provider, now_ms) {
        Some(u) if u != u64::MAX => {
            let at = chrono::DateTime::from_timestamp_millis(u as i64).map(|t| t.with_timezone(&chrono::Local).format("%H:%M").to_string()).unwrap_or_default();
            format!("Island updates paused: every account is out of quota until {at}")
        }
        Some(_) => "Island updates paused: every account is out of quota".into(),
        None => "Island updates paused: no model account is usable".into(),
    }
}

/// One due island's call, start to finish. `Ok(None)`: skipped (off, paused, no key).
pub async fn run_one(cfg: &Config, triggers: &mut Triggers, island: &str, reason: Reason, now: f64) -> Result<Option<bool>> {
    // own1810: a call queued before its thread proved nested goes, unasked.
    if !triggers.thread_of(island).is_some_and(|t| triggers.admits(island, &t)) { triggers.forget(island); return Ok(None) }
    if !(cfg.enabled)() { note_out(&cfg.root, None); triggers.defer(island, now); return Ok(None) }
    if crate::background_gate::emergency_paused().is_some() { triggers.defer(island, now); return Ok(None) }
    let endpoint = crate::background_fallback::resolve_off_runtime(cfg.endpoint.clone()).await?;
    triggers.set_local(endpoint.provider == ui::LOCAL_ENGINE || endpoint.base.starts_with("http://127.0.0.1:") || endpoint.base.starts_with("http://localhost:"));
    if endpoint.key.is_none() { note_out(&cfg.root, Some(&out_reason(&endpoint, agent::now_ms()))); triggers.defer(island, now); return Ok(None) }
    let Some(snap) = triggers.begin(island, now) else { return Ok(None) };
    // Lane R: a job island that became its report island is no longer the agent's to draw.
    let Some(on_disk) = cfg.root.read(island).filter(|o| !crate::islands::kept_report::is_report(o)) else { triggers.forget(island); return Ok(None) };
    // own1810: an island the binding hid as a nested worker's is not drawn.
    if crate::islands::surface::nested(&on_disk) { triggers.forget(island); return Ok(None) }
    let mut sig = signals(&snap, &on_disk, triggers.previous(island));
    if let Some(at) = triggers.previous_at(island) { age_previous(&mut sig, now - at) }
    let msg = message(&sig);
    // Bug note 2026-11-08T02-03-51: a call that meets a spent account goes once more where the task routes now.
    let (answer, endpoint) = crate::background_fallback::once_more(endpoint, cfg.endpoint.clone(), |e| {
        let msg = msg.clone();
        async move { cfg.model.ask(&e, msg).await }
    }).await?;
    note_out(&cfg.root, None);
    let mut c = check(&answer, &sig, &snap);
    let mut repaired = false;
    if !c.failures.is_empty() {
        // One repair turn, never more: the whole input, the answer, the failures.
        eprintln!("Island agent: '{island}' answer fails {}; one repair turn", c.failures.join("; "));
        let again = cfg.model.ask(&endpoint, repair_message(&msg, &answer, &c.failures)).await?;
        c = check(&again, &sig, &snap);
        repaired = true;
    }
    // own1810: the thread proved nested while the call ran: its answer is not written.
    if !triggers.admits(island, &snap.thread) {
        triggers.forget(island);
        eprintln!("Island agent: '{island}' (thread {}) is not a direct worker now: answer not written", snap.thread);
        return Ok(None);
    }
    if c.drew.is_object() { triggers.drew(island, c.drew.clone()) }
    let shown = match snap.state.as_str() { "done" | "failed" => stages::Shown::Ended, "waiting" => stages::Shown::Asking, _ => stages::Shown::Running };
    let changed = apply(&cfg.root, island, &snap.signals.run, binding::summary_key(shown, &snap.signals.stage), sig["task"].as_str().unwrap_or(""), snap.signals.toby_at, &c)?;
    eprintln!("Island agent: '{island}' (thread {}) for {}: {} part(s){}{}{}{}", snap.thread, reason.says(), c.parts.len(),
        if c.summary.is_some() { ", a now line" } else { "" }, if repaired { ", after a repair turn" } else { "" },
        if c.failures.is_empty() { String::new() } else { format!(", left out: {}", c.failures.join("; ")) }, if changed { "" } else { ", unchanged" });
    Ok(Some(changed))
}

/// The loop: snapshots in, one call at a time out, until `stop`.
pub fn spawn(cfg: Config, mut rx: tokio::sync::mpsc::UnboundedReceiver<Snapshot>, mut stop: tokio::sync::watch::Receiver<bool>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut triggers = Triggers::new(cfg.surface.clone());
        loop {
            if *stop.borrow() { break }
            let wait = triggers.wake_at().map_or(Duration::from_secs(3600), |t| Duration::from_secs_f64((t - now_s()).clamp(0.5, 3600.0)));
            tokio::select! {
                snap = rx.recv() => match snap { Some(s) => triggers.observe(s, now_s()), None => break },
                _ = tokio::time::sleep(wait) => {}
                _ = crate::background_gate::resumed() => {}
                r = stop.changed() => { if r.is_err() || *stop.borrow() { break } }
            }
            // Everything that arrived meanwhile first.
            while let Ok(s) = rx.try_recv() { triggers.observe(s, now_s()) }
            let now = now_s();
            let Some((island, reason)) = triggers.next(now) else { continue };
            match run_one(&cfg, &mut triggers, &island, reason, now).await {
                Ok(_) => {}
                Err(e) if crate::background_gate::quiet(&e) => {}
                Err(e) => eprintln!("Island agent: '{island}' call failed: {e:#}"),
            }
        }
    })
}

/// The installed loop beside the binding: its snapshots come through the islands host. No host: nothing runs.
pub fn spawn_live(gate: Arc<agent::delivery::DeliveryGate>, stop: tokio::sync::watch::Receiver<bool>) -> Option<tokio::task::JoinHandle<()>> {
    if cfg!(test) { return None }
    let host = crate::islands::host()?;
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    host.set_island_agent(Some(tx));
    let cfg = Config {
        root: host.root.clone(),
        // The Islands task's own model (Claude Haiku 5.5 through T3 by default), else the shared one (Toby 03:37).
        endpoint: Arc::new(|| crate::background_model::task_endpoint(crate::background_model::Task::Islands)),
        enabled: Arc::new(move || crate::background_model::enabled(crate::background_model::Task::Islands) && gate.check().is_ok()),
        model: Arc::new(Live),
        surface: live_surface(),
    };
    Some(spawn(cfg, rx, stop))
}

#[cfg(test)]
#[path = "island_agent_tests.rs"]
mod tests;
