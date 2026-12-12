//! Thread-bound islands (night 1022): `islands_put` with `thread` binds a job island to a T3 thread; after every T3
//! pass (`t3::Workers::passes`) each bound island is brought in line with its thread: state, stage, attention and
//! the thread's open question. The question is answered on the notch's card (`ui::UiUpdate::AgentNotice`, id
//! `t3:<island>:<request>`, every question of the request, 24 Oct), and the answer goes back through the T3 client.
//! When the thread settles (completed or failed, no open question) the island shows done or failed and stays bound:
//! a steer or a follow-up starts a new run on the same thread, and the island follows it live (
//! before, it unbound and latched "done" while the thread worked again). An island whose file names a thread is
//! (re)bound at every pass, so islands written before this, or by hand, follow their thread too.
//! Bindings persist in `<Heimdall data>/islands-bindings.json`.
//!
//! Code-driven islands (30 Oct, background-jobs redesign): the live source also reads each bound thread's new activity
//! items (only when its item count moved), its sub-agents and the ModelLab run its commands point at, into one
//! `stages::Reducer` per run kept in memory; `sync_patch` then writes, within the pass, what code owns on a bound
//! island: the stage, the clock (`started`), the compact history (`steps`), counters (`kv`), the agent's latest
//! sentence (`summary`), `progress` where it is measurable and the latest picture (copied into the islands folder,
//! `pictures/`, since pictures in /tmp vanish). A code value is written when it changed since code last wrote it, so
//! another writer's value stands until code has something new; `parts` stay the island agent's and the main agent's.
//! After each sync the island's signals go to the island agent (`island_agent::Snapshot`), which adds the graphic.

use super::files::Root;
use super::stages::{self, Shown};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// A thread's open request: every question of it, in order (T3's `questions`), as the notch card shows them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Question {
    pub request: String,
    #[serde(default)]
    pub items: Vec<Item>,
}

/// One question of a request. Its `id` keys the answer (T3's `answers` map).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub id: String,
    pub header: Option<String>,
    pub text: String,
    pub multi_select: bool,
    /// T3's `allowCustomAnswer`: the card's Other row.
    pub allow_other: bool,
    pub options: Vec<Opt>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Opt {
    pub label: String,
    pub description: Option<String>,
}

/// The user's answer to one question of a request: the labels he picked and, when the card allows it, his own words.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pick {
    pub question_id: String,
    pub labels: Vec<String>,
    pub other: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Binding {
    pub thread: String,
    /// The request shown last, so an answer can be checked against it.
    #[serde(default)]
    pub question: Option<Question>,
    /// The thread's run as last synced: a new one means the stage on the island is the last run's (bug 2026-10-28T18-55-56).
    #[serde(default)]
    pub run: Option<String>,
}

/// Where a bound thread's open request is shown: the notch card (`UiUpdate::AgentNotice`, `DismissAgentNotice`).
pub type CardSink = Arc<dyn Fn(ui::UiUpdate) + Send + Sync>;

/// The notch card's id for a request on an island.
pub fn card_id(island: &str, request: &str) -> String {
    format!("t3:{island}:{request}")
}

/// The island and request a card id names (`card_id`), when the id is a T3 card's.
pub fn parse_card_id(id: &str) -> Option<(String, String)> {
    let rest = id.strip_prefix("t3:")?;
    let (island, request) = rest.split_once(':')?;
    Some((island.to_owned(), request.to_owned()))
}

/// The notch card for a request: one tab per question, answered together with Send.
pub fn card(island: &str, q: &Question) -> ui::agent_notice::AgentNotice {
    use ui::agent_notice::{AgentNotice, AskOption, AskQuestion, NoticeAction, NoticeKind};
    let first = q.items.first().map(|i| i.text.clone()).unwrap_or_default();
    let mut notice = AgentNotice::line(card_id(island, &q.request), first, NoticeKind::Info);
    let questions = q.items.iter().map(|i| AskQuestion {
        id: i.id.clone(),
        header: i.header.clone(),
        text: i.text.clone(),
        multi_select: i.multi_select,
        allow_other: i.allow_other, context: None, field: None,
        options: i.options.iter().map(|o| AskOption { label: o.label.clone(), description: o.description.clone(), grant: vec![] }).collect(),
    }).collect();
    // T3 keeps its request until it is answered or the thread ends; the card's own clock is a day, as an `ask` is.
    let expires_ms = chrono::Utc::now().timestamp_millis().max(0) as u64 + 24 * 60 * 60 * 1000;
    notice.action = Some(NoticeAction::Ask { request_id: card_id(island, &q.request), questions, expires_ms, countdown: false });
    notice
}

/// T3's `answers` for a request: each question's id maps to its answer. A single-select question takes one string
/// (his label, or his own words); a multi-select question takes an array of labels, with his own words last.
/// UNVERIFIED against T3 (24 Oct): the multi-select shape is ours until a live request confirms it.
/// A question the user left without a pick when he sent the card (bug note 2026-11-02T16-27-21) goes as the words
/// "(unanswered)", since T3 0.1.6 refuses a respond that leaves a question out ("Answer each question before
/// sending."); a question that takes no words of his own cannot be left, and nothing answered at all is refused.
pub fn t3_answers(q: &Question, picks: &[Pick]) -> Result<Map<String, Value>> {
    let mut out = Map::new();
    let mut answered = false;
    for item in &q.items {
        let given = picks.iter().find(|p| p.question_id == item.id)
            .filter(|p| !p.labels.is_empty() || p.other.as_deref().is_some_and(|t| !t.trim().is_empty()));
        let Some(pick) = given else {
            anyhow::ensure!(item.allow_other, "answer '{}': it takes one of its options", item.text);
            let left = agent::actions::UNANSWERED;
            out.insert(item.id.clone(), if item.multi_select { json!([left]) } else { json!(left) });
            continue;
        };
        answered = true;
        if let Some(bad) = pick.labels.iter().find(|l| !item.options.iter().any(|o| &o.label == *l)) {
            anyhow::bail!("'{bad}' is not an option of '{}'", item.text);
        }
        let other = pick.other.as_deref().map(str::trim).filter(|t| !t.is_empty());
        anyhow::ensure!(other.is_none() || item.allow_other, "'{}' takes no answer of its own", item.text);
        let value = if item.multi_select {
            anyhow::ensure!(!pick.labels.is_empty() || other.is_some(), "pick at least one answer for '{}'", item.text);
            let mut list: Vec<Value> = pick.labels.iter().map(|l| json!(l)).collect();
            list.extend(other.map(|t| json!(t)));
            Value::Array(list)
        } else {
            match (pick.labels.as_slice(), other) {
                ([label], None) => json!(label),
                ([], Some(text)) => json!(text),
                _ => anyhow::bail!("answer '{}' with one option or your own words, not both", item.text),
            }
        };
        out.insert(item.id.clone(), value);
    }
    anyhow::ensure!(answered, "nothing answered");
    Ok(out)
}

/// Island id → binding, saved on every change.
pub struct Bindings {
    path: Option<PathBuf>,
    map: Mutex<BTreeMap<String, Binding>>,
    /// Shows and hides a bound thread's open request on the notch (`set_card_sink`).
    cards: Mutex<Option<CardSink>>,
    /// Requests the user answered, by card id, and when: T3 may keep listing one for a while after the respond, and a sync
    /// must not show it again (R6).
    answered: Mutex<BTreeMap<String, std::time::Instant>>,
    /// What code last wrote per island (`CODE_KEYS`), in memory: a key is written again only when code's value changed.
    wrote: Mutex<BTreeMap<String, Map<String, Value>>>,
    /// Each island's latest picture: (the file the thread named, its copy in `pictures/`).
    pictures: Mutex<BTreeMap<String, (String, String)>>,
    /// Where each bound island's signals go after a sync (the island agent).
    agent: Mutex<Option<tokio::sync::mpsc::UnboundedSender<crate::island_agent::Snapshot>>>,
    /// Bug note 2026-11-13T12-27-46: when each thread's latest result reached Heimdall (epoch seconds), in memory
    /// (`told`): a done job island leaves `RESULT_GRACE` after it (`Retire`).
    told: Mutex<BTreeMap<String, f64>>,
}

/// The island keys code owns on a bound island while it has signals.
pub const CODE_KEYS: [&str; 4] = ["stage", "started", "summary", "progress"];

/// How long an answered request stays out of the notch after its respond (R6).
pub const ANSWERED_MEMORY: std::time::Duration = std::time::Duration::from_secs(5 * 60);

impl Bindings {
    pub fn load(path: Option<PathBuf>) -> Bindings {
        let map = path.as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Bindings { path, map: Mutex::new(map), cards: Mutex::new(None), answered: Mutex::new(BTreeMap::new()),
                   wrote: Mutex::default(), pictures: Mutex::default(), agent: Mutex::new(None), told: Mutex::default() }
    }
    /// Where bound islands' signals go after each sync (`island_agent::spawn_live`).
    pub fn set_agent(&self, tx: Option<tokio::sync::mpsc::UnboundedSender<crate::island_agent::Snapshot>>) {
        *self.agent.lock().unwrap_or_else(|e| e.into_inner()) = tx;
    }
    fn to_agent(&self, snap: crate::island_agent::Snapshot) {
        if let Some(tx) = self.agent.lock().unwrap_or_else(|e| e.into_inner()).as_ref() { let _ = tx.send(snap); }
    }
    /// Code's keys in `patch` that code wrote last time with the same value go (another writer's value stands until
    /// code has something new), and so does a clear of a key code never set. Remembers what is left.
    ///
    /// `on_disk` is the island as it stands. Bug note 2026-11-22T23-51-34, back on 24 Nov 01:54: code wrote a 100% bar
    /// at 20:17:59 on 23 Nov, Heimdall restarted 41 s later, and the memory of that write went with the process; every
    /// clear after it was "a clear of a key code never set" and the bar stood for five and a half hours, through five
    /// restarts. On a bound island the bar is code's (`island_agent`: "code owns progress"), so the first sync of a
    /// process takes the bar it finds as code's own: a clear then goes through.
    fn only_new(&self, island: &str, patch: &mut Map<String, Value>, on_disk: &Map<String, Value>) {
        let mut wrote = self.wrote.lock().unwrap_or_else(|e| e.into_inner());
        let first = !wrote.contains_key(island);
        let last = wrote.entry(island.to_owned()).or_default();
        if first {
            if let Some(p) = on_disk.get("progress").filter(|p| !p.is_null()) { last.insert("progress".into(), p.clone()); }
        }
        let taking_back = patch.get("summaryRun").is_some_and(Value::is_null);
        patch.retain(|k, v| {
            if !CODE_KEYS.contains(&k.as_str()) { return true }
            // Code takes the now line back from a stale agent line: written even if code wrote the same line before.
            if k == "summary" && taking_back { last.insert(k.clone(), v.clone()); return true }
            if last.get(k) == Some(v) { return false }
            if v.is_null() && last.get(k).is_none_or(Value::is_null) { return false }
            last.insert(k.clone(), v.clone());
            true
        });
    }
    /// Remembers that the user answered `request` on `island`: until `ANSWERED_MEMORY` passes, T3 still listing it is not a
    /// new question (R6).
    pub fn remember_answered(&self, island: &str, request: &str) {
        let mut answered = self.answered.lock().unwrap_or_else(|e| e.into_inner());
        answered.retain(|_, at| at.elapsed() < ANSWERED_MEMORY);
        answered.insert(card_id(island, request), std::time::Instant::now());
    }
    pub fn recently_answered(&self, island: &str, request: &str) -> bool {
        self.answered.lock().unwrap_or_else(|e| e.into_inner()).get(&card_id(island, request)).is_some_and(|at| at.elapsed() < ANSWERED_MEMORY)
    }
    /// Forgets every island's open request without touching the notch (the cards are cleared with the agent's
    /// questions): the next sync shows each one again (R1).
    pub fn forget_questions(&self) {
        let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        let mut changed = false;
        for b in map.values_mut() { changed |= b.question.take().is_some(); }
        if changed { self.save(&map); }
    }
    /// Where open requests go (the app's notch). Until it is set, requests are only kept in the binding.
    pub fn set_card_sink(&self, sink: CardSink) {
        *self.cards.lock().unwrap_or_else(|e| e.into_inner()) = Some(sink);
    }
    fn save(&self, map: &BTreeMap<String, Binding>) {
        let Some(p) = &self.path else { return };
        if let Err(e) = super::files::write_atomic(p, &serde_json::to_value(map).unwrap_or_default()) {
            eprintln!("islands: bindings not saved: {e:#}");
        }
    }
    fn edit<T>(&self, f: impl FnOnce(&mut BTreeMap<String, Binding>) -> T) -> T {
        let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        let out = f(&mut map);
        self.save(&map);
        out
    }
    pub fn bind(&self, island: &str, thread: &str) {
        self.edit(|m| {
            if m.get(island).is_none_or(|b| b.thread != thread) {
                m.insert(island.into(), Binding { thread: thread.into(), question: None, run: None });
            }
        })
    }
    pub fn unbind(&self, island: &str) -> bool {
        let removed = self.edit(|m| m.remove(island));
        self.wrote.lock().unwrap_or_else(|e| e.into_inner()).remove(island);
        self.pictures.lock().unwrap_or_else(|e| e.into_inner()).remove(island);
        let Some(binding) = removed else { return false };
        // A card for the request the island no longer follows goes with it.
        if let Some(old) = binding.question { self.show(|s| s(ui::UiUpdate::DismissAgentNotice(card_id(island, &old.request)))); }
        true
    }
    fn show(&self, f: impl FnOnce(&CardSink)) {
        let sink = self.cards.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(sink) = sink { f(&sink) }
    }
    // ---- result told (bug note 2026-11-13T12-27-46) ----
    /// The thread's result reached Heimdall at `at` (epoch seconds): its final notice was delivered (`t3::Workers::on_result_delivered`).
    pub fn told(&self, thread: &str, at: f64) {
        self.told.lock().unwrap_or_else(|e| e.into_inner()).insert(thread.to_owned(), at);
    }
    /// When the thread's latest result reached Heimdall, if it did in this process.
    pub fn told_at(&self, thread: &str) -> Option<f64> {
        self.told.lock().unwrap_or_else(|e| e.into_inner()).get(thread).copied()
    }
    // ---- end result told ----
    /// Records the thread's run as synced.
    pub fn set_run(&self, island: &str, run: &str) {
        self.edit(|m| if let Some(b) = m.get_mut(island) { b.run = Some(run.into()) })
    }
    pub fn get(&self, island: &str) -> Option<Binding> { self.map.lock().unwrap_or_else(|e| e.into_inner()).get(island).cloned() }
    pub fn all(&self) -> Vec<(String, Binding)> {
        self.map.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }
    /// Sets the island's open request and shows its card when it is new; the card goes when the request does.
    pub fn set_question(&self, island: &str, q: Option<Question>) {
        let change = self.edit(|m| {
            let b = m.get_mut(island)?;
            if b.question == q { return None }
            Some(std::mem::replace(&mut b.question, q.clone()))
        });
        let Some(before) = change else { return };
        if let Some(old) = before.filter(|old| q.as_ref().is_none_or(|n| n.request != old.request)) {
            self.show(|s| s(ui::UiUpdate::DismissAgentNotice(card_id(island, &old.request))));
        }
        if let Some(q) = q.filter(|q| !q.items.is_empty()) {
            self.show(|s| s(ui::UiUpdate::AgentNotice(card(island, &q))));
        }
    }
}

/// What the island needs to know about its thread.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ThreadView {
    pub status: String,
    pub title: String,
    pub pending: u64,
    pub question: Option<Question>,
    /// Sub-agents still at work (read only once the thread's own turn completed): the job is not done yet.
    pub working_children: u64,
    /// Sub-agents not settled that changed within the hour: they may be waiting on background work (a GPU lock, a
    /// long render) without changing, so the thread is not settled yet; the plan refresher, which reads them, decides.
    pub recent_children: u64,
    /// The thread's own turn ended within the last hour: what the whole job (sub-agents, background work) is doing
    /// is the plan refresher's to read, so the binding does not declare it done yet.
    pub ended_recently: bool,
    /// Background commands and monitors still running by Heimdall's own record of the task (`t3::Workers::background_work`,
    /// across all its runs): a turn that ended with them is not done (bug note 2026-11-03T22-49-42).
    pub background: u64,
    /// The thread was archived (`task_cancel`, or by hand): nothing more comes of it unless a new run starts, so its
    /// island ends now instead of waiting out the hour (bugs 23 Oct 22:12 and 23:05).
    pub archived: bool,
    /// The thread's latest run (T3's `latestRunId`).
    pub run: String,
    /// `run` is not the one the island last synced to: a send started a new run (`sync_one`).
    pub new_run: bool,
    /// What code reads of the run (`stages`): `None` when the items could not be read this pass (the island then
    /// changes only with the thread's state, as before).
    pub signals: Option<stages::Signals>,
    /// The thread as last read, for the island agent's activity digest.
    pub raw: Option<super::digest::ThreadRaw>,
    /// The approval this run waits on (`t3::Workers::approval_wait`): the card's text (the command and Claude's
    /// reason) and the link that opens the thread in T3. T3 itself still says "running" while a prompt waits.
    pub approval: Option<Approval>,
    /// The requests T3 counts are known to be leftovers: every one an approval card already answered
    /// (`t3::Workers::count_is_stale`). Never assumed (review 22 Nov S6).
    pub stale_count: bool,
    /// A secret or link card of T3's waits on him (`card_waits`): neither is in T3's request count (re-review R1).
    pub card: bool,
    /// The link that opens the thread in the T3 Code app (`t3::threads::app_link`): a waiting island's "waits on you"
    /// opens it (bug note 2026-11-20T17-56-51).
    pub link: Option<String>,
    /// Who runs the thread: T3's `providerInstanceId` (`claudeAgent`, `codex`, `antigravity`, `grok`, …) and the
    /// model of its latest run. The island draws the provider's mark and the model (islands redesign, 22 Nov).
    pub provider: Option<String>,
    pub model: Option<String>,
    /// When the current run started (T3's `startedAt`, else `requestedAt`; epoch seconds), so a result told for an
    /// earlier turn of the same thread never ends this one (`told`).
    pub run_started: Option<f64>,
    /// The current run's result reached Heimdall (`Bindings::told_at` at or after `run_started`), set by `sync_one`.
    /// Bug notes 2026-12-05T13-15-12 and 18-37-42: a crewmate's island stayed "Committing" for an hour after its turn
    /// was told, held by the "may still be working" guesses below. Told and ended is done.
    pub told: bool,
    /// Background commands Claude killed after this run's turn ended (`t3::Workers::killed_after`: T3 restarted, the
    /// session moved to another account): the work did not finish, so with nothing else left the island says Stopped
    /// rather than Done (bug note 2026-12-07T14-32-33).
    pub killed: u64,
    /// When the background commands it still runs should end by past runs of the same commands
    /// (`t3::Workers::background_eta`), epoch seconds: the island's estimate when nothing better gives one (`eta`).
    pub history_eta: Option<f64>,
}

/// T3's secret and link cards still waiting, kept from the thread's items (an answered one changes in place).
pub fn remember_card(cards: &mut Vec<Value>, it: &Value) {
    // T3's own rule (`linkCardStillAsks`): once the user writes in the thread, its link cards stop asking.
    if it["type"] == "user_message" && it["createdBy"] == "user" {
        cards.retain(|c| c["type"] != "link_request");
    }
    if !matches!(it["type"].as_str(), Some("secret_request" | "link_request")) { return }
    let Some(id) = it["itemId"].as_str().filter(|i| !i.is_empty()) else { return };
    cards.retain(|c| c["itemId"].as_str() != Some(id));
    if it["status"] == "waiting" {
        cards.push(json!({"itemId": id, "type": it["type"], "runId": it["runId"]}));
    }
}

/// Whether one of `cards` waits on him (T3's `waitsOnUser`): a secret while the run that asked is live, a link also
/// after its run.
pub fn card_waits(cards: &[Value], run: &str, status: &str) -> bool {
    let live = ACTIVE.contains(&status) || status == "waiting";
    cards.iter().any(|c| c["type"] == "link_request" || (live && c["type"] == "secret_request" && c["runId"].as_str() == Some(run)))
}

/// An approval prompt the run waits on, as the island shows it (`ThreadView::approval`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Approval {
    pub text: Option<String>,
    pub link: Option<String>,
}

/// The run a thread is on, its state and its live request count, from one `t3_thread_read` answer. A run T3 queued and
/// cancelled before it started is not the thread's state (`t3::threads::current_run`, bug note 2026-11-04T22-25-15):
/// the task island stays on the run that works instead of reading "Stopped". Returns the current run's entry too.
pub fn current_state(r: &Value) -> (String, String, u64, Option<&Value>) {
    let t = &r["thread"];
    let runs = r["recentRuns"].as_array().map(Vec::as_slice).unwrap_or_default();
    let (run, status) = t3::threads::current_run(t, runs);
    let run = run.unwrap_or_default();
    // A finished run's leftover count (an approval the hook answered) is no wait (`t3::threads::live_requests`); the
    // state is the current run's, not the dropped one's.
    // "waiting" counts too: a background sub-agent can ask after its turn ended (bug note 2026-11-21T20-08-01: without
    // the count its approval could not show once the word "waiting" alone stopped being orange).
    let pending = if ACTIVE.contains(&status.as_str()) || status == "waiting" { t["pendingRequestCount"].as_u64().unwrap_or(0) } else { 0 };
    let entry = runs.iter().find(|x| x["runId"].as_str() == Some(run.as_str())).or_else(|| runs.first());
    (run, status, pending, entry)
}

/// Bug notes 2026-11-21T20-08-01, 2026-11-20T18-17-04: the sub-agents and the other background tasks a thread whose turn
/// ended still holds by T3's own count (`pendingBackgroundTasks`; T3 said "waiting" for it, `t3::threads::settle_own_work`).
pub fn own_work(t: &Value) -> (u64, u64) {
    if t["t3Status"] != "waiting" && !t3::threads::waits_on_own_work(t) { return (0, 0) }
    let tasks = t["pendingBackgroundTasks"].as_array().map(Vec::as_slice).unwrap_or_default();
    let agents = tasks.iter().filter(|x| x["kind"] == "subagent").count() as u64;
    (agents, tasks.len() as u64 - agents)
}

/// The approval to show for `view`: the wait Heimdall's T3 pass recorded for this very run, while T3 still counts a
/// live request on it (a wait the pass has not cleared yet is not shown once the prompt is gone).
pub fn approval_for(view: &ThreadView, wait: Option<t3::ApprovalWait>) -> Option<Approval> {
    let w = wait?;
    // The recorded link is T3's Markdown `t3-thread://` link, which no app opens: the app's own link (bug note
    // 2026-11-20T17-56-51), else the thread's.
    let link = w.link.and_then(|l| t3::threads::app_link(&json!({"link": l}))).or_else(|| view.link.clone());
    (view.pending > 0 && !view.run.is_empty() && w.run == view.run && view.question.is_none())
        .then(|| Approval { text: w.text.filter(|t| !t.trim().is_empty()), link })
}

/// Native sub-agent threads read `idle` in T3's list however busy they are: their `subagent` items say what they do
/// (`helpers`), and no quiet time stands in for that (islands audit, 17 Nov: "quiet 4 minutes counts as finished" called
/// 75 running helpers finished in one week).
/// Threads listed per sub-agent lookup (newest first; T3 has no parent filter, and a project can be busy).
pub const CHILD_LIST_LIMIT: u64 = 100;

/// The sub-agents of `thread` in a `t3_thread_list` answer (`includeSubagents`), newest first.
pub fn children<'a>(list: &'a Value, thread: &str) -> Vec<&'a Value> {
    list["threads"].as_array().into_iter().flatten().filter(|t| t["parentThreadId"].as_str() == Some(thread)).collect()
}

/// A sub-agent not settled that changed within the last hour.
pub fn recent_child(child: &Value, now: chrono::DateTime<chrono::Utc>) -> bool {
    child["settled"].as_bool() != Some(true)
        && child["updatedAt"].as_str()
            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
            .is_some_and(|t| (now - t.with_timezone(&chrono::Utc)).num_minutes() < 60)
}

/// A sub-agent thread at work by T3's word: running or asking (`helpers::thread_state`). An idle one is not known to work
/// (no clock decides); the job's settling still reads idle helpers that changed within the hour (`recent_child`).
pub fn child_working(child: &Value, _now: chrono::DateTime<chrono::Utc>) -> bool {
    super::helpers::thread_state(child).open()
}

const ACTIVE: [&str; 4] = ["preparing", "queued", "starting", "running"];
/// Stages Heimdall writes itself; anything else is the agent's and survives while the thread runs.
const OWN_STAGES: [&str; 6] = ["Your answer", "Needs approval", "Needs you", "Done", "Failed", "Stopped"];

/// The moment an island agent's now line belongs to: the compact stage while running, the question, or the end.
pub fn summary_key<'a>(shown: Shown, stage: &'a str) -> &'a str {
    match shown { Shown::Running => stages::key_stage(stage), Shown::Asking => "Your answer", Shown::Ended => "end" }
}

/// A thread whose turn ended counts as quiet (its sub-agents are not listed again for ten minutes) only when none of
/// them works now and none changed within the hour. Review, 30 Oct: working sub-agents are not in `recent`, so a
/// thread whose children all worked was marked quiet, and the next pass declared it done while they ran.
pub fn settles_quiet(working: u64, recent: u64) -> bool { working == 0 && recent == 0 }

/// Code's band part (`stages::Signals::band`).
pub fn is_band(part: &Value) -> bool { part["type"] == "band" && part["code"] == true }

fn ours(part: &Value) -> bool {
    part.get("t3q").and_then(Value::as_bool) == Some(true)
        || part.get("action").and_then(Value::as_str).is_some_and(|a| a.starts_with("t3q:"))
}

/// The stage of a run whose turn ended while its background work goes on: the work's own stage, else the stage the
/// run was in (never "Background", never the weak Reading that only says the agent looked at files).
pub fn background_stage(g: &stages::Signals) -> String {
    g.background_stage.clone()
        .or_else(|| Some(g.stage.clone()).filter(|s| !["Starting", "Reading", "Editing", "Done", "Your answer"].contains(&s.as_str())))
        .unwrap_or_else(|| "Checking".into())
}

/// The island's parts without Heimdall's question parts, plus `extra`.
fn parts_with(island: &Map<String, Value>, extra: Vec<Value>) -> Value {
    let mut parts: Vec<Value> = island.get("parts").and_then(Value::as_array).into_iter().flatten().filter(|p| !ours(p)).cloned().collect();
    parts.extend(extra);
    if parts.is_empty() { Value::Null } else { Value::Array(parts) }
}

/// A command as the island shows it: paths without the home folder ("~/…") and the Work's own prefix, so what would
/// run fits the island's three lines (6 Nov: a 200-character `rm -rf /Users/…/Work/Assistant/…` was cut mid-word).
pub fn short_paths(text: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    if home.len() < 2 { return text.to_owned() }
    text.replace(&format!("{home}/Work/"), "").replace(&format!("{home}/"), "~/")
}

/// The floating island says what is asked; the answer is on the notch's card (no buttons here, 24 Oct).
fn question_parts(q: &Question) -> Vec<Value> {
    let first = short_paths(q.items.first().map(|i| i.text.as_str()).unwrap_or_default());
    let first = first.as_str();
    let more = q.items.len().saturating_sub(1);
    let value = if more == 0 { first.to_owned() } else { format!("{first} (+{more} more)") };
    vec![json!({"type": "text", "value": value, "t3q": true})]
}

/// The approval the run waits on: what it asks to run (the command and Claude's reason), and the button that opens
/// the thread in T3, where only the user can give it. Heimdall's parts, gone once the wait ends.
fn approval_parts(a: &Approval) -> Vec<Value> {
    let mut parts = vec![];
    if let Some(t) = &a.text { parts.push(json!({"type": "text", "value": short_paths(t), "t3q": true})) }
    if let Some(l) = &a.link { parts.push(json!({"type": "openButton", "target": l, "t3q": true})) }
    parts
}

/// The island change for a thread's state (`null` removes a key), and whether the thread has settled. With it, who
/// runs the thread (`provider`, `model`), written when the thread names them and they changed.
pub fn sync_patch(island: &Map<String, Value>, view: &ThreadView) -> (Map<String, Value>, bool) {
    let (mut patch, settled) = state_patch(island, view);
    // `threadLink`: the provider mark on the island opens the job's thread in T3 Code, in every state (the user, 23 Nov
    // 22:21).
    for (k, v) in [("provider", &view.provider), ("model", &view.model), ("threadLink", &view.link)] {
        if let Some(v) = v.as_deref().filter(|v| !v.is_empty()) {
            if island.get(k).and_then(Value::as_str) != Some(v) { patch.insert(k.into(), json!(v)); }
        }
    }
    (patch, settled)
}

/// The island change for a thread's state alone.
fn state_patch(island: &Map<String, Value>, view: &ThreadView) -> (Map<String, Value>, bool) {
    let stage_now = island.get("stage").and_then(Value::as_str);
    // A new run's work is not the last run's: its stage starts over until the plan refresher names it (bug note
    // 2026-10-28T18-55-56: a stage written for one run stayed while the task moved on).
    let fresh = view.new_run && ACTIVE.contains(&view.status.as_str());
    let keep_stage = |fallback: &str| match stage_now {
        Some(s) if !fresh && !OWN_STAGES.contains(&s) => json!(s),
        _ => json!(fallback),
    };
    let s = view.status.as_str();
    // The run ended on something the plan refresher marked (waiting on the user's pick, a failure it read): kept below.
    let marked = matches!(island.get("state").and_then(Value::as_str), Some("waiting" | "failed")) && island.get("attention").is_none_or(Value::is_null);
    // Heimdall's record of the task's background commands and monitors, across all its runs (bug note
    // 2026-11-03T22-49-42: the latest run's items showed nothing open while a restore and its monitors ran).
    let background = s == "completed" && view.background > 0 && !marked;
    let with_record = view.signals.clone().map(|mut g| {
        if background { g.background_open = g.background_open.max(view.background as usize) }
        g
    });
    let sig = with_record.as_ref();
    // With signals, code names the stage (the pill) while the job runs.
    let running_stage = |fallback: &str| sig.map_or_else(|| keep_stage(fallback), |g| json!(g.pill()));
    let (state, stage, attention, extra, settled) = if view.archived && !ACTIVE.contains(&s) {
        // Archived and not running: the job is over now, sub-agents, the hour and any open question with it. A failure
        // the refresher read stays; anything else ends done, failed or stopped.
        match s {
            "failed" | "rolled_back" => ("failed", json!("Failed"), Value::Null, vec![], true),
            "completed" if island.get("state").and_then(Value::as_str) == Some("failed") && island.get("attention").is_none_or(Value::is_null) => {
                return (Map::new(), true)
            }
            "completed" => ("done", json!("Done"), Value::Null, vec![], true),
            _ => ("failed", json!("Stopped"), Value::Null, vec![], true),
        }
    } else if let Some(q) = view.question.as_ref().filter(|_| view.pending > 0 || s == "waiting") {
        ("waiting", json!("Your answer"), json!("question"), question_parts(q), false)
    } else if let Some(a) = view.approval.as_ref() {
        // T3 says "running" while an approval prompt holds the run (bug note 2026-11-04T18-30-26).
        ("waiting", json!("Needs approval"), json!("waiting"), approval_parts(a), false)
    } else if view.card || (view.pending > 0 && !view.stale_count) {
        // A secret or link card (never counted), or a request T3 counts and no card of ours names (a sign-in refresh, a
        // question that did not parse, an approval before the pass recorded it), is a real wait, unless the count was
        // checked stale (review 22 Nov S6). Never T3's word "waiting" alone (bug note 2026-11-21T20-08-01): that is a
        // finished turn being finalised or holding background work.
        ("waiting", json!("Needs you"), json!("waiting"), approval_parts(&Approval { text: None, link: view.link.clone() }), false)
    } else if ACTIVE.contains(&s) || s == "waiting" {
        ("running", running_stage("Working"), Value::Null, vec![], false)
    } else if s == "completed" && view.killed > 0 && view.background == 0 && view.working_children == 0 && !marked {
        // Bug note 2026-12-07T14-32-33: the work it left running was killed (T3 restarted, the session moved), and
        // nothing of it runs now: not finished, so Stopped (a failure stays for the user to see), never Done.
        ("failed", json!("Stopped"), Value::Null, vec![], true)
    } else if s == "completed" && view.told && view.working_children == 0 && view.background == 0 && !marked {
        // The turn ended and its result was told ("should have closed itself long ago"): done now,
        // whatever the hour-long guesses below (recent sub-agents, background commands only the items suggest, the
        // plan refresher's hour) would hold. `Retire` then takes the island off within `RESULT_GRACE`; a delivered file
        // becomes its report island.
        // Not while work really runs (bug note 2026-12-07T14-32-33: "completed" with `jobboard refresh --full` still
        // going, and a crewmate's install mid-build, lost their islands): `background` is no guess but Heimdall's
        // record of its background commands, each checked every pass by whether a process still writes its output
        // (`t3::Workers::background_work`), with T3's own `pendingBackgroundTasks`; the task's notice says the same
        // ("It still has background work running"). The island runs on below and is done once that work ends.
        ("done", json!("Done"), Value::Null, vec![], true)
    } else if s == "completed" && view.working_children > 0 {
        // Its own turn ended, its sub-agents still work: not done, and not settled (and no wait on the user: bug note
        // 2026-11-21T20-08-01).
        ("running", running_stage("Working"), Value::Null, vec![], false)
    } else if sig.is_none() && background {
        // Without signals, the same record (`background`): "the island says it's finished, but it's not" (bug note
        // 2026-11-03T22-49-42). Running, not settled, until they end.
        // "Background" is no stage (bug note 2026-11-06T12-02-01): the stage it held stays.
        ("running", keep_stage("Working"), Value::Null, vec![], false)
    } else if let Some(g) = sig.filter(|g| s == "completed" && (view.recent_children > 0 || g.background_open > 0)) {
        // Code read the run: the turn ended, but sub-agents changed within the hour (one may wait on a GPU lock) or a
        // background command it started has not reported back. Still the job, running; an hour of quiet settles it.
        // What the open work is (bug note 2026-11-06T12-02-01: "Arsenal promo · Background" while judges scored a climb):
        // sub-agents, else the background command's own stage, else the stage the run ended in.
        let stage = if view.recent_children > 0 { "Sub-agents".to_owned() } else { background_stage(g) };
        ("running", json!(stage), Value::Null, vec![], false)
    } else if sig.is_none() && s == "completed" && (view.recent_children > 0 || view.ended_recently) {
        // The turn ended within the hour, or sub-agents changed within it: the job may go on in sub-agents or
        // background work. Leave state and stage to the plan refresher, which reads all of it; only a question that
        // was answered goes away. An hour of quiet settles below.
        let mut patch = Map::new();
        patch.insert("attention".into(), Value::Null);
        patch.insert("parts".into(), parts_with(island, vec![]));
        // A question or approval of ours that was answered: no longer waiting on the user (the refresher may say more).
        if island.get("attention").is_some_and(|a| !a.is_null()) {
            patch.insert("state".into(), json!("running"));
            patch.insert("stage".into(), json!("Working"));
        }
        patch.retain(|k, v| island.get(k).unwrap_or(&Value::Null) != v);
        return (patch, false);
    } else if s == "completed" && matches!(island.get("state").and_then(Value::as_str), Some("waiting" | "failed")) && island.get("attention").is_none_or(Value::is_null) {
        // The run ended on something T3 cannot say: waiting on the user ("Your pick") or a failure it reported in words.
        // The plan refresher marked it; keep that until a new run starts (no flipping back and forth).
        return (Map::new(), true);
    } else if s == "completed" {
        ("done", json!("Done"), Value::Null, vec![], true)
    } else if matches!(s, "failed" | "rolled_back") {
        ("failed", json!("Failed"), Value::Null, vec![], true)
    } else if matches!(s, "interrupted" | "cancelled") {
        ("failed", json!("Stopped"), Value::Null, vec![], true)
    } else {
        // Idle or unknown: nothing to say yet.
        return (Map::new(), false);
    };
    let mut patch = Map::new();
    // Lane R: a file the user opened from the last run's done island says nothing about this run's report.
    if fresh && island.contains_key("opened") { patch.insert("opened".into(), Value::Null); }
    // Bug note 2026-12-07T14-32-33: when a running job should end, only with a basis (`eta`); none once it is not running.
    let est = (state == "running").then(|| super::eta::estimate(sig, view.history_eta, sig.map_or_else(now_epoch, |g| g.now))).flatten();
    patch.insert("eta".into(), est.map_or(Value::Null, |e| json!(e.at)));
    patch.insert("etaBasis".into(), est.map_or(Value::Null, |e| json!(e.basis.word())));
    patch.insert("state".into(), json!(state));
    patch.insert("stage".into(), stage);
    patch.insert("attention".into(), attention);
    patch.insert("parts".into(), parts_with(island, extra));
    // Bug note 2026-11-20T17-56-51: a real wait carries the link that opens its thread in T3 at the question or approval.
    let link = view.link.clone().filter(|_| state == "waiting");
    if link.is_some() || island.contains_key("t3link") { patch.insert("t3link".into(), link.map_or(Value::Null, Value::from)); }
    match sig {
        // Code owns the stage, clock, history, counters, line and progress of a bound island it can read.
        Some(g) => {
            let shown = match state { "done" | "failed" => Shown::Ended, "waiting" => Shown::Asking, _ => Shown::Running };
            // The island agent's now line stands only while it was written for this run and this moment (the compact
            // stage, the question, or the end); otherwise code takes the line back (review: with Islands off or no
            // quota, a done island kept "Downloading the 9 GB voice weights").
            let line = island.get("summaryRun").and_then(Value::as_str) == Some(g.run.as_str())
                && island.get("summaryStage").and_then(Value::as_str) == Some(summary_key(shown, &g.stage));
            let ours = g.run.is_empty() || !line;
            for (k, v) in g.island_keys(shown, ours) { patch.insert(k, v); }
            if ours && island.contains_key("summaryRun") {
                patch.insert("summaryRun".into(), Value::Null);
                patch.insert("summaryStage".into(), Value::Null);
                patch.insert("summaryAt".into(), Value::Null);
            }
            // The band (round 3) is the last part: helper rows and the stage ribbon, drawn from facts.
            let mut parts: Vec<Value> = patch.get("parts").and_then(Value::as_array).cloned().unwrap_or_default();
            parts.retain(|p| !is_band(p));
            // Every helper's state as the thread says it (islands audit, 17 Nov: a stopped helper drew a tick here).
            let helpers = view.raw.as_ref().map(|r| super::helpers::read(&r.native, &r.children)).unwrap_or_default();
            parts.push(g.band(shown, state, island.get("helpers"), &helpers));
            patch.insert("parts".into(), Value::Array(parts));
            // Lane R (bug note 2026-11-11T12-05-15): a finished job's island opens the file its final reply named when
            // nothing else gave it one that exists, so the report outlives the island (`kept_report`).
            if state == "done" && super::kept_report::open_free(island) {
                if let Some(f) = g.delivered.as_deref().and_then(super::kept_report::file_of) { patch.insert("open".into(), json!(f)); }
            }
        }
        // Without signals the stage is written only on a change of state, as before (another writer named it).
        None => if island.get("state").and_then(Value::as_str) == Some(state) && !fresh { patch.remove("stage"); },
    }
    // Only what differs, so an unchanged thread never rewrites the file.
    patch.retain(|k, v| island.get(k).unwrap_or(&Value::Null) != v);
    (patch, settled)
}

/// The island's latest picture: the newest of `named` that is a real image file, copied into `<root>/pictures/` as
/// `<island>-<hash>.<ext>` (the island's older copies go). Copied once per picture; `None` when none is real.
pub fn keep_picture(root: &Root, bindings: &Bindings, island: &str, named: &[String]) -> Option<String> {
    let src = named.iter().find(|p| super::picture(p))?;
    if let Some((from, copy)) = bindings.pictures.lock().unwrap_or_else(|e| e.into_inner()).get(island) {
        if from == src && std::path::Path::new(copy).is_file() { return Some(copy.clone()) }
    }
    let dir = root.0.join("pictures");
    std::fs::create_dir_all(&dir).ok()?;
    let ext = std::path::Path::new(src).extension().and_then(|e| e.to_str()).unwrap_or("png").to_ascii_lowercase();
    let stem = super::files::safe_id(island);
    let hash = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        src.hash(&mut h);
        std::fs::metadata(src).ok().and_then(|m| m.modified().ok()).hash(&mut h);
        format!("{:08x}", h.finish() as u32)
    };
    let copy = dir.join(format!("{stem}-{hash}.{ext}"));
    if !copy.is_file() {
        let tmp = dir.join(format!(".{stem}-{hash}.tmp"));
        std::fs::copy(src, &tmp).ok()?;
        std::fs::rename(&tmp, &copy).ok()?;
    }
    // One picture per island: the older copies go.
    for e in std::fs::read_dir(&dir).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with(&format!("{stem}-")) && e.path() != copy { let _ = std::fs::remove_file(e.path()); }
    }
    let copy = copy.to_string_lossy().into_owned();
    bindings.pictures.lock().unwrap_or_else(|e| e.into_inner()).insert(island.to_owned(), (src.clone(), copy.clone()));
    Some(copy)
}

/// Where thread state comes from and answers go: T3's client in the app, a fake in tests.
#[async_trait::async_trait]
pub trait ThreadSource: Send + Sync {
    async fn view(&self, thread: &str) -> Result<ThreadView>;
    /// Sends the user's answers for every question of `q` (`t3_answers`).
    async fn answer(&self, thread: &str, q: &Question, picks: &[Pick]) -> Result<()>;
    /// The user is done with `thread`'s island: archive the task once it is finished and reported (`Workers::clear_task`).
    /// Returns the titles archived now.
    async fn cleared(&self, _thread: &str) -> Result<Vec<String>> { Ok(vec![]) }
}

/// islands1204: T3's status of a thread, read against its Claude session (`t3::session`): "completed" while the
/// session still works (a turn T3 opened no run for, background tasks it holds) is "running", so the job island stays
/// at work instead of turning done and retiring. `live` is asked only for a completed, unarchived thread.
pub fn session_status(status: String, archived: bool, live: impl FnOnce() -> bool) -> String {
    if status == "completed" && !archived && live() { "running".into() } else { status }
}

/// The live source: the same `t3::Client` calls the agent's T3 tools make. A finished thread is followed forever
/// (a steer can start a new run), so its sub-agents are listed again only when the thread moved, when some were
/// recent at the last look, or every 10 minutes.
pub struct T3Source {
    pub workers: Arc<t3::Workers>,
    quiet: Mutex<std::collections::HashMap<String, (u64, std::time::Instant)>>,
    /// Each bound thread's reducer and what was last read of it, in memory (a restart re-reads the latest run's tail).
    tracks: Mutex<std::collections::HashMap<String, Track>>,
    /// ModelLab's runs folder (`train::runs_root`; none in the public edition).
    runs: Option<std::path::PathBuf>,
}

impl T3Source {
    pub fn new(workers: Arc<t3::Workers>) -> T3Source {
        T3Source { workers, quiet: Mutex::default(), tracks: Mutex::default(), runs: super::train::runs_root() }
    }
}

/// Activity items read per page, pages per pass, and the tail a new run (or a restart) starts from.
pub const PAGE_ITEMS: u64 = 100;
pub const PAGES: usize = 3;
pub const TAIL_ITEMS: u64 = 200;
/// Characters per item (a command's head; a test command's output tail is read on its own, `TEST_TAIL`).
pub const ITEM_CHARS: u64 = 1200;
pub const TEST_TAIL: usize = 600;
/// Characters read of a todo list item when it is read again for the plan.
pub const PLAN_CHARS: u64 = 4000;
/// Items kept per thread for the island agent's digest.
pub const RECENT_ITEMS: usize = 40;
/// Characters read of a task's first message for its brief (the preamble is about 5,000).
pub const BRIEF_READ_CHARS: u64 = 40_000;
/// While a thread runs, its sub-agents are listed again after this long even when it did not move.
pub const LIST_EVERY: std::time::Duration = std::time::Duration::from_secs(120);

/// One bound thread as code follows it.
struct Track {
    reducer: stages::Reducer,
    count: u64,
    recent: std::collections::VecDeque<Value>,
    children: Vec<Value>,
    listed: Option<std::time::Instant>,
    train: Option<std::path::PathBuf>,
    /// Test commands still running when read: read again by id until they finish (their pass counts).
    tests: Vec<String>,
    /// The thread's native sub-agents: their `subagent` items as last read, kept across runs (a helper outlives the
    /// turn that started it), the open ones re-read by id (`refresh_native`). Islands audit, 17 Nov: T3 lists native
    /// sub-agent threads as idle while they work; their items say what they do.
    native: Vec<Value>,
    /// The secret and link cards waiting (`remember_card`), kept across runs: a link waits on after its run.
    cards: Vec<Value>,
    /// The brief was looked for from the thread's start (`first_brief`), found or not: never again this session.
    brief_tried: bool,
    /// The run's todo list item (Codex's and Antigravity's plan): it changes in place at its old position, so each read
    /// takes it again by id (bug note 2026-12-07T21-30-06).
    plan_item: Option<String>,
}

/// One `subagent` item into the thread's record: its latest copy by item id, `seenAt` kept from the first sight (a
/// start time when T3 gives none).
pub fn remember_native(native: &mut Vec<Value>, it: &Value) {
    let Some(id) = it["itemId"].as_str().filter(|i| !i.is_empty()) else { return };
    let mut copy = json!({"type": "subagent", "itemId": id, "title": it["title"], "status": it["status"], "updatedAt": it["updatedAt"]});
    for k in ["startedAt", "createdAt", "model", "runId"] { if !it[k].is_null() { copy[k] = it[k].clone() } }
    match native.iter_mut().find(|n| n["itemId"].as_str() == Some(id)) {
        Some(n) => {
            copy["seenAt"] = n["seenAt"].clone();
            // A title T3 left out of a re-read stays.
            if copy["title"].is_null() { copy["title"] = n["title"].clone() }
            *n = copy;
        }
        None => {
            copy["seenAt"] = if it["updatedAt"].is_string() { it["updatedAt"].clone() } else { json!(chrono::Utc::now().to_rfc3339()) };
            native.push(copy);
        }
    }
}

/// The native sub-agents still open in the record (their items to re-read).
pub fn open_native(native: &[Value]) -> Vec<String> {
    native.iter().filter(|n| super::helpers::item_state(n["status"].as_str().unwrap_or("")).open())
        .filter_map(|n| n["itemId"].as_str().map(str::to_owned)).collect()
}

impl T3Source {
    /// The thread's activity items after the last one read (a new run, or a restart: the latest `TAIL_ITEMS`), at
    /// most `PAGES` pages, into the reducer; a finished test command's output tail is read on its own (its pass
    /// counts sit at the end). Returns whether the read answered.
    async fn read_items(&self, thread: &str, count: u64, tr: &mut Track) -> bool {
        let c = &self.workers.client;
        // Test commands that were still running: their output now.
        for id in std::mem::take(&mut tr.tests) {
            let args = json!({"threadId": thread, "view": "activity", "itemId": id, "maxCharsPerItem": 50_000});
            match tokio::time::timeout(std::time::Duration::from_secs(8), c.call("t3_thread_read", args)).await {
                Ok(Ok(r)) => match r["items"].as_array().and_then(|a| a.first()) {
                    Some(it) if it["status"] == "running" || it["status"] == "inProgress" => tr.tests.push(id),
                    Some(it) => tr.reducer.test_result(it["text"].as_str().unwrap_or("")),
                    None => {}
                },
                _ => tr.tests.push(id),
            }
        }
        // The plan as it stands now (a todo list item is updated in place).
        if let Some(id) = tr.plan_item.clone() {
            let args = json!({"threadId": thread, "view": "activity", "itemId": id, "limit": 1, "maxCharsPerItem": PLAN_CHARS, "runLimit": 1});
            if let Ok(Ok(r)) = tokio::time::timeout(std::time::Duration::from_secs(8), c.call("t3_thread_read", args)).await {
                if let Some(it) = r["items"].as_array().and_then(|a| a.first()) { tr.reducer.plan_item(it) }
            }
        }
        let mut after = tr.reducer.position.or_else(|| count.checked_sub(TAIL_ITEMS + 1));
        for _ in 0..PAGES {
            let mut args = json!({"threadId": thread, "view": "activity", "limit": PAGE_ITEMS, "maxCharsPerItem": ITEM_CHARS, "runLimit": 1});
            if let Some(a) = after { args["afterPosition"] = json!(a); }
            let Ok(Ok(r)) = tokio::time::timeout(std::time::Duration::from_secs(8), c.call("t3_thread_read", args)).await else { return false };
            let items = r["items"].as_array().cloned().unwrap_or_default();
            for mut it in items {
                if it["type"] == "command_execution" && it["textTruncated"] == true && it["status"] == "completed"
                    && stages::is_test(&stages::split_command(it["text"].as_str().unwrap_or("")).0) {
                    let tail = json!({"threadId": thread, "view": "activity", "itemId": it["itemId"], "textOffset": it["nextTextOffset"], "maxCharsPerItem": 50_000});
                    if let Ok(Ok(rest)) = tokio::time::timeout(std::time::Duration::from_secs(8), c.call("t3_thread_read", tail)).await {
                        if let Some(more) = rest["items"].as_array().and_then(|a| a.first()).and_then(|x| x["text"].as_str()) {
                            let cut: String = more.chars().rev().take(TEST_TAIL).collect::<Vec<_>>().into_iter().rev().collect();
                            it["text"] = json!(format!("{}\n{cut}", it["text"].as_str().unwrap_or("")));
                        }
                    }
                }
                if it["type"] == "command_execution" && matches!(it["status"].as_str(), Some("running" | "inProgress"))
                    && stages::is_test(&stages::split_command(it["text"].as_str().unwrap_or("")).0) {
                    if let Some(id) = it["itemId"].as_str() { tr.tests.push(id.to_owned()) }
                }
                if it["type"] == "subagent" { remember_native(&mut tr.native, &it) }
                if it["type"] == "todo_list" { if let Some(id) = it["itemId"].as_str() { tr.plan_item = Some(id.to_owned()) } }
                remember_card(&mut tr.cards, &it);
                // The task's first message is cut at `ITEM_CHARS`, and Heimdall's preamble alone is longer: read it whole
                // so the brief, not the preamble, is the island writer's goal (islands audit, 17 Nov).
                if it["type"] == "user_message" && it["textTruncated"] == true && tr.reducer.brief().is_none() {
                    if let Some(whole) = self.whole_text(thread, &it).await { it["text"] = json!(whole) }
                }
                tr.reducer.item(&it);
                if !matches!(it["type"].as_str(), Some("reasoning" | "checkpoint")) {
                    if let Some(t) = it["text"].as_str() { it["text"] = json!(super::digest::clip(t, 400)) }
                    tr.recent.push_back(it);
                    if tr.recent.len() > RECENT_ITEMS { tr.recent.pop_front(); }
                }
            }
            if r["hasMore"] != true { break }
            after = r["nextPosition"].as_u64().or(tr.reducer.position);
        }
        true
    }

    /// One item's whole text (at most `BRIEF_READ_CHARS`), or `None` when the read fails.
    async fn whole_text(&self, thread: &str, it: &Value) -> Option<String> {
        let args = json!({"threadId": thread, "view": "activity", "itemId": it["itemId"], "limit": 1, "maxCharsPerItem": BRIEF_READ_CHARS});
        let Ok(Ok(r)) = tokio::time::timeout(std::time::Duration::from_secs(8), self.workers.client.call("t3_thread_read", args)).await else { return None };
        r["items"].as_array()?.first().filter(|x| x["itemId"] == it["itemId"])?["text"].as_str().map(str::to_owned)
    }

    /// The brief of a thread whose first message was not in the items read (a restart reads only the latest
    /// `TAIL_ITEMS`): its first items from the start, the first user message read whole. Once per thread and run of
    /// Heimdall.
    async fn first_brief(&self, thread: &str) -> Option<String> {
        let args = json!({"threadId": thread, "view": "activity", "limit": 5, "maxCharsPerItem": BRIEF_READ_CHARS});
        let Ok(Ok(r)) = tokio::time::timeout(std::time::Duration::from_secs(8), self.workers.client.call("t3_thread_read", args)).await else { return None };
        let first = r["items"].as_array()?.iter().find(|it| it["type"] == "user_message")?.clone();
        let text = if first["textTruncated"] == true { self.whole_text(thread, &first).await? } else { first["text"].as_str()?.to_owned() };
        stages::brief_of(&text)
    }

    /// The waiting secret and link cards again, by id: an answer adds no item. A failed read leaves one as it was.
    async fn refresh_cards(&self, thread: &str, tr: &mut Track) {
        for card in tr.cards.clone() {
            let args = json!({"threadId": thread, "view": "activity", "itemId": card["itemId"], "limit": 1, "maxCharsPerItem": 1, "runLimit": 1});
            if let Ok(Ok(r)) = tokio::time::timeout(std::time::Duration::from_secs(8), self.workers.client.call("t3_thread_read", args)).await {
                if let Some(it) = r["items"].as_array().and_then(|a| a.first()).filter(|it| it["itemId"] == card["itemId"]) {
                    remember_card(&mut tr.cards, it);
                }
            }
        }
    }

    /// The open native sub-agents' items again, by id (as `t3::Workers::scan` does: an item changes in place, so the
    /// forward read never sees its end). A read that fails or finds nothing leaves the record as it was.
    async fn refresh_native(&self, thread: &str, tr: &mut Track) {
        let c = &self.workers.client;
        for id in open_native(&tr.native) {
            let args = json!({"threadId": thread, "view": "activity", "itemId": id, "limit": 1, "maxCharsPerItem": 200, "runLimit": 1});
            if let Ok(Ok(r)) = tokio::time::timeout(std::time::Duration::from_secs(8), c.call("t3_thread_read", args)).await {
                if let Some(it) = r["items"].as_array().and_then(|a| a.first()).filter(|it| it["itemId"].as_str() == Some(id.as_str())) {
                    remember_native(&mut tr.native, it);
                }
            }
        }
    }
}

fn epoch(t: &Value) -> Option<f64> {
    chrono::DateTime::parse_from_rfc3339(t.as_str()?).ok().map(|t| t.timestamp_millis() as f64 / 1000.0)
}

fn now_epoch() -> f64 { chrono::Utc::now().timestamp_millis() as f64 / 1000.0 }

/// Every question of a `t3_pending_request` read answer, in order (none is dropped, 24 Oct). An item without a
/// question text falls back to its header, then to "Question" (R14): its id must stay in the answer map.
pub fn parse_question(request: &str, q: &Value) -> Option<Question> {
    let items: Vec<Item> = q["questions"].as_array()?.iter().enumerate().filter_map(|(n, x)| {
        let header = x["header"].as_str().map(str::trim).filter(|h| !h.is_empty()).map(str::to_owned);
        // An item with neither text nor header stays (its id keys the answer): it is asked as "Question" (R14).
        let text = x["question"].as_str().map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned).or_else(|| header.clone()).unwrap_or_else(|| "Question".into());
        let options = x["options"].as_array().into_iter().flatten().filter_map(|o| {
            let label = o["label"].as_str().or(o.as_str())?.to_owned();
            let description = o["description"].as_str().map(str::trim).filter(|d| !d.is_empty()).map(str::to_owned);
            Some(Opt { label, description })
        }).collect();
        Some(Item {
            id: x["id"].as_str().map(str::to_owned).unwrap_or_else(|| format!("q{}", n + 1)),
            header,
            text,
            multi_select: x["multiSelect"] == true,
            allow_other: x["allowCustomAnswer"] == true,
            options,
        })
    }).collect();
    (!items.is_empty()).then(|| Question { request: request.into(), items })
}

#[async_trait::async_trait]
impl ThreadSource for T3Source {
    async fn view(&self, thread: &str) -> Result<ThreadView> {
        let c = &self.workers.client;
        // Three runs, so a run T3 dropped before it started is looked past (`current_state`).
        let r = c.call("t3_thread_read", json!({"threadId": thread, "view": "messages", "limit": 1, "runLimit": 3, "maxCharsPerItem": 200})).await?;
        let t = &r["thread"];
        let (run, status, pending, current) = current_state(&r);
        // islands1204: a run T3 ended while the Claude session behind it still works (`t3::session`) is still the job:
        // its island stays running, never done and retired (seen live twice, mid-turn).
        let status = session_status(status, t["archived"] == true, || self.workers.session_live(thread));
        let mut view = ThreadView {
            status,
            title: t["title"].as_str().unwrap_or("").into(),
            pending,
            question: None,
            working_children: 0,
            recent_children: 0,
            ended_recently: current.and_then(|run| run["completedAt"].as_str())
                .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                .is_some_and(|t| (chrono::Utc::now() - t.with_timezone(&chrono::Utc)).num_minutes() < 60),
            archived: t["archived"] == true,
            background: 0,
            run,
            new_run: false,
            signals: None,
            raw: None,
            approval: None,
            stale_count: false,
            card: false,
            link: t3::threads::app_link(t),
            provider: t["providerInstanceId"].as_str().map(str::to_owned),
            model: current.and_then(|run| run["model"].as_str()).or(t["model"].as_str()).map(str::to_owned),
            run_started: current.and_then(|run| epoch(&run["startedAt"]).or_else(|| epoch(&run["requestedAt"]))),
            told: false,
            killed: 0,
            history_eta: None,
        };
        // What really waits on the user, read before the stages use it (bug note 2026-11-21T20-08-01: "waiting" alone drew
        // "Your answer") and before the track is taken, so a failed read loses no stage history.
        // An archived thread's open request is moot (`sync_patch` drops it), and reading it could fail the whole sync
        // and freeze the island on its last stage (bug note 2026-11-02T16-27-21: "Reading", "Drafting" stayed).
        if (!view.archived || ACTIVE.contains(&view.status.as_str())) && (view.status == "waiting" || view.pending > 0) {
            let questions = t3::question_ids(c, thread).await?;
            if let Some(id) = questions.first() {
                let q = t3::read_question(c, thread, id).await?;
                view.question = parse_question(id, &q);
            }
            // No question: an approval prompt, as Heimdall's T3 pass recorded it for this run (its card and link).
            view.approval = approval_for(&view, self.workers.approval_wait(thread).unwrap_or_else(|e| {
                eprintln!("islands: approval wait of {thread} not read: {e:#}");
                None
            }));
            // Checked now, so a card the hook answered never flashes orange; a failed check leaves it a wait (S6).
            if view.pending > 0 && questions.is_empty() && view.approval.is_none() {
                view.stale_count = self.workers.count_is_stale(thread, t, view.pending).await.unwrap_or_else(|e| {
                    eprintln!("islands: request count of {thread} not checked: {e:#}");
                    false
                });
            }
        }
        let items = t["itemCount"].as_u64().unwrap_or(0);
        let still_quiet = self.quiet.lock().unwrap_or_else(|e| e.into_inner()).get(thread)
            .is_some_and(|(n, at)| *n == items && at.elapsed() < std::time::Duration::from_secs(600));
        // The run as code follows it: the same reducer while the run is the same.
        let started = current.and_then(|run| epoch(&run["startedAt"]).or_else(|| epoch(&run["requestedAt"]))).unwrap_or_else(now_epoch);
        let old = self.tracks.lock().unwrap_or_else(|e| e.into_inner()).remove(thread);
        // A new run starts a new reducer; the thread's helpers carry over (they outlive the turn that started them).
        let carried = old.as_ref().map(|t| t.native.clone()).unwrap_or_default();
        // So does its brief: a new run's first message is a follow-up, never the goal.
        let brief = old.as_ref().and_then(|t| t.reducer.brief().map(str::to_owned));
        let brief_tried = old.as_ref().is_some_and(|t| t.brief_tried);
        let cards = old.as_ref().map(|t| t.cards.clone()).unwrap_or_default();
        let taken = old.filter(|tr| tr.reducer.run == view.run);
        let mut tr = taken.unwrap_or_else(|| {
            let mut reducer = stages::Reducer::new(&view.run, started);
            if let Some(b) = &brief { reducer.carry_brief(b) }
            Track { reducer, count: 0, recent: Default::default(), children: vec![], listed: None, train: None, tests: vec![], native: carried, cards, brief_tried, plan_item: None }
        });
        let moved = tr.count != items;
        // No brief yet (Heimdall started while the thread ran: the read covers only the latest run's tail, whose first
        // message is a follow-up): from the thread's first message, once, before the items.
        if moved && !view.run.is_empty() && tr.reducer.brief().is_none() && !tr.brief_tried {
            tr.brief_tried = true;
            if let Some(b) = self.first_brief(thread).await { tr.reducer.carry_brief(&b) }
        }
        let read_ok = if moved && !view.run.is_empty() { self.read_items(thread, items, &mut tr).await } else { true };
        if !tr.cards.is_empty() && !view.archived { self.refresh_cards(thread, &mut tr).await }
        view.card = card_waits(&tr.cards, &view.run, &view.status);
        // Native helpers still open: read again when the thread moved, else at the list's pace.
        let native_due = !open_native(&tr.native).is_empty() && (moved || tr.listed.is_none_or(|at| at.elapsed() >= LIST_EVERY));
        if native_due { self.refresh_native(thread, &mut tr).await }
        let active = ACTIVE.contains(&view.status.as_str());
        let mut listed = false;
        if view.status == "completed" && !view.archived {
            view.background = self.workers.background_work(thread).unwrap_or(0) as u64;
            // Killed after the turn ended (bug note 2026-12-07T14-32-33): its own stops before its final reply are no kill.
            if let Some(ended) = current.and_then(|run| epoch(&run["completedAt"])) {
                view.killed = self.workers.killed_after(thread, (ended * 1000.0) as u64).unwrap_or(0) as u64;
            }
        }
        if !view.archived {
            let now_ms = (now_epoch() * 1000.0) as u64;
            view.history_eta = self.workers.background_eta(thread, now_ms).ok().flatten().map(|ms| ms as f64 / 1000.0);
        }
        if view.status == "completed" && !view.archived && !still_quiet {
            if let Some(project) = t["projectId"].as_str() {
                let list = c.call("t3_thread_list", json!({"projectId": project, "includeSubagents": true, "limit": CHILD_LIST_LIMIT})).await?;
                let now = chrono::Utc::now();
                let kids: Vec<Value> = children(&list, thread).into_iter().cloned().collect();
                // At work by what T3 says of each helper, natives by their items (no quiet-time guess).
                view.working_children = super::helpers::read(&tr.native, &kids).iter().filter(|h| h.state.open()).count() as u64;
                // Quiet for minutes but changed within the hour: still the job only while its latest item is not its
                // closing message (it waits on something it started); read, as the plan refresher used to.
                let mut recent = 0;
                for k in kids.iter().filter(|k| recent_child(k, now) && !child_working(k, now)).take(4) {
                    let id = k["threadId"].as_str().unwrap_or("");
                    let n = k["itemCount"].as_u64().unwrap_or(0);
                    let mut args = json!({"threadId": id, "view": "activity", "limit": 6, "maxCharsPerItem": 240, "runLimit": 1});
                    if n > 6 { args["afterPosition"] = json!(n - 7); }
                    let waits = match c.call("t3_thread_read", args).await {
                        Ok(read) => read["items"].as_array().into_iter().flatten().rev()
                            .find(|it| !matches!(it["type"].as_str(), Some("reasoning" | "checkpoint")))
                            .is_some_and(|it| it["type"] != "assistant_message"),
                        // Unreadable: as before, recent counts.
                        Err(_) => true,
                    };
                    if waits { recent += 1 }
                }
                view.recent_children = recent;
                let mut quiet = self.quiet.lock().unwrap_or_else(|e| e.into_inner());
                if settles_quiet(view.working_children, view.recent_children) { quiet.insert(thread.to_owned(), (items, std::time::Instant::now())); } else { quiet.remove(thread); }
                tr.children = kids;
                listed = true;
            }
        } else if view.status != "completed" {
            self.quiet.lock().unwrap_or_else(|e| e.into_inner()).remove(thread);
        }
        // Bug notes 2026-11-21T20-08-01, 2026-11-20T18-17-04: the work T3 itself says the finished turn still waits on
        // (`pendingBackgroundTasks`, `t3::threads::settle_own_work`) keeps the job running even when the child list
        // misses a delegated task or a background command.
        if view.status == "completed" && !view.archived {
            let (agents, other) = own_work(t);
            view.working_children = view.working_children.max(agents);
            view.background = view.background.max(other);
        }
        // While it runs, its sub-agents are the Sub-agents and Reviewing stages: listed when it moved, else every 2 min.
        if active && (moved || tr.listed.is_none_or(|at| at.elapsed() >= LIST_EVERY)) {
            if let Some(project) = t["projectId"].as_str() {
                if let Ok(list) = c.call("t3_thread_list", json!({"projectId": project, "includeSubagents": true, "limit": CHILD_LIST_LIMIT})).await {
                    tr.children = children(&list, thread).into_iter().cloned().collect();
                    listed = true;
                }
            }
        }
        let now = now_epoch();
        if listed { tr.listed = Some(std::time::Instant::now()) }
        if listed || native_due || (moved && !tr.native.is_empty()) {
            // The Sub-agents stage and its counts from every helper's state as T3 says it.
            let hs = super::helpers::read(&tr.native, &tr.children);
            tr.reducer.subagents(&super::helpers::open_titles(&hs), hs.len(), now);
        }
        // A ModelLab run its commands point at: Training while it is live, Paused while it is stopped.
        if let Some(root) = &self.runs {
            if tr.train.is_none() && (!tr.reducer.runs_named.is_empty() || !tr.reducer.train_hints.is_empty()) {
                tr.train = super::train::find(root, &tr.reducer.runs_named, &tr.reducer.train_hints);
            }
        }
        if let Some(dir) = &tr.train { tr.reducer.training(super::train::read(dir, now, None), now); }
        if view.question.is_some() || view.approval.is_some() || view.card { tr.reducer.asking(now); } else { tr.reducer.answered(now); }
        if read_ok || tr.reducer.items > 0 {
            view.signals = Some(tr.reducer.signals(now));
            view.raw = Some(super::digest::ThreadRaw {
                read: json!({"thread": t.clone(), "recentRuns": r["recentRuns"].clone(), "items": tr.recent.iter().cloned().collect::<Vec<_>>()}),
                children: tr.children.clone(),
                child_reads: vec![],
                listed,
                native: tr.native.clone(),
            });
        }
        if read_ok { tr.count = items }
        self.tracks.lock().unwrap_or_else(|e| e.into_inner()).insert(thread.to_owned(), tr);
        Ok(view)
    }
    async fn answer(&self, thread: &str, q: &Question, picks: &[Pick]) -> Result<()> {
        let answers = t3_answers(q, picks)?;
        t3::answer_question(&self.workers.client, thread, &q.request, Value::Object(answers)).await?;
        Ok(())
    }
    async fn cleared(&self, thread: &str) -> Result<Vec<String>> {
        if !self.workers.clear_task(thread)? { return Ok(vec![]) }
        self.workers.archive_cleared().await
    }
}

/// Work for the binding loop from other threads (the tools, the response watcher).
#[derive(Debug)]
pub enum Job {
    /// Re-read one bound island's thread now (just bound).
    Sync(String),
    /// The user completed the notch card of request `request` on `island`: one pick per question.
    Answer { island: String, request: String, picks: Vec<Pick> },
    /// The user closed a job island bound to this thread: its task is archived once finished (never stopped).
    Cleared(String),
}

/// A job island of `thread` left (the user closed it, or it retired after he saw it done): unless another island still
/// shows the thread, its task is archived once finished and reported, now or on a later pass (
/// "figure out why they are not closing themself after the islands responsible for a job have been cleared").
pub async fn island_cleared(bindings: &Bindings, src: &dyn ThreadSource, thread: &str) {
    if bindings.all().iter().any(|(_, b)| b.thread == thread) { return }
    match src.cleared(thread).await {
        Ok(titles) => for t in titles { eprintln!("islands: task '{t}' archived after its island was cleared") },
        Err(e) => eprintln!("islands: task {thread} not archived yet: {}", crate::islands::short_error(&e)),
    }
}

/// T3 no longer has `thread` (deleted): its read fails with `thread_not_found`, "Thread <id> is no longer available."
/// (T3 0.1.6, checked live 2 Nov). A connection failure, or another request that is gone, is not this.
pub fn thread_gone(e: &anyhow::Error, thread: &str) -> bool {
    let t = format!("{e:#}");
    t.starts_with("T3_TOOL_FAILED") && t.contains(&format!("Thread {thread} is no longer available"))
}

/// Bring one bound island in line with its thread. Returns whether it unbound.
pub async fn sync_one(root: &Root, bindings: &Bindings, src: &dyn ThreadSource, island: &str) -> Result<bool> {
    let Some(b) = bindings.get(island) else { return Ok(false) };
    if root.read(island).is_none() {
        // The user closed it or the agent removed it.
        return Ok(bindings.unbind(island));
    }
    let mut view = match src.view(&b.thread).await {
        Ok(view) => view,
        // The thread is gone from T3 (deleted): nothing more can come of it, so its island leaves now rather than
        // failing every pass on its last stage (bug note 2026-11-02T16-27-21).
        Err(e) if thread_gone(&e, &b.thread) => {
            root.locked(|| { if root.read(island).is_some() { std::fs::remove_file(root.file(island))? } Ok(()) })?;
            bindings.unbind(island);
            eprintln!("islands: thread {} is gone from T3; its island '{island}' left", b.thread);
            return Ok(true);
        }
        Err(e) => return Err(e),
    };
    view.new_run = b.run.as_deref().is_some_and(|r| !view.run.is_empty() && r != view.run);
    // A request the user answered is not a question again while T3 still lists it (R6).
    if view.question.as_ref().is_some_and(|q| bindings.recently_answered(island, &q.request)) { view.question = None; }
    if b.question != view.question { bindings.set_question(island, view.question.clone()); }
    // The latest picture the run named, copied into the islands folder once (pictures in /tmp vanish); the island
    // agent decides whether it is the moment's graphic (round 3: a picture older than 15 minutes is stale).
    let picture = view.signals.as_ref().and_then(|g| keep_picture(root, bindings, island, &g.pictures));
    let mut settled = false;
    let told_at = bindings.told_at(&b.thread);
    let after = root.patch(island, |o| {
        // Told for this run: after the run started by T3's clock, else after the island's own start.
        view.told = told_at.is_some_and(|t| view.run_started.map_or_else(|| told_this_run(o, Some(t)), |s| t >= s));
        let (mut patch, s) = sync_patch(o, &view);
        settled = s;
        if view.signals.is_some() { bindings.only_new(island, &mut patch, o); }
        if !patch.is_empty() {
            super::files::merge(o, &patch);
            super::tools::stamp_now(o, &patch);
        }
    })?;
    // The island agent gets every bound island's signals after its sync; it decides when a call is due.
    if let (Some(g), Some(o)) = (view.signals.clone(), after) {
        bindings.to_agent(crate::island_agent::Snapshot {
            island: island.to_owned(), thread: b.thread.clone(),
            state: o.get("state").and_then(Value::as_str).unwrap_or("running").to_owned(),
            drawn: o.get("summaryRun").and_then(Value::as_str).is_some_and(|r| !r.is_empty() && r == g.run),
            signals: g, raw: view.raw.clone().unwrap_or_default(),
            image: picture,
            question: view.question.clone(),
        });
    }
    if !view.run.is_empty() && b.run.as_deref() != Some(view.run.as_str()) { bindings.set_run(island, &view.run); }
    // An archived thread that settled is over (task_cancel, or archived by hand): its island leaves the screen now
    // (bug 25 Oct 23:26: five done islands stayed until the user closed them).
    // A real failure stays for the user to see; done and stopped (a cancel) go. Read again and removed under the folder's
    // lock, so a writer between the patch and the removal is not lost.
    if view.archived && settled {
        // Lane R (bug note 2026-11-11T12-05-15): a done island that delivered a file becomes its report island instead.
        let now = super::tools::now_s() as i64;
        let gone = root.locked(|| {
            let Some(o) = root.read(island) else { return Ok(None) };
            let (state, stage) = (o.get("state").and_then(Value::as_str), o.get("stage").and_then(Value::as_str));
            // Bug note 2026-11-21T21-07-15: a task that closed itself is archived seconds after its result went out, and
            // its island with nothing to keep vanished 4 to 69 s after its last change (five times on 21 Nov). Once the
            // result was told it leaves by `Retire`'s grace instead, still bound so the retire tick sees it. An explicit
            // cancel (nothing told) still leaves at once (bug 25 Oct 23:26), a report still turns into its island.
            if state == Some("done") {
                if super::kept_report::deliverable(&o).is_none() && told_this_run(&o, bindings.told_at(&b.thread)) { return Ok(None) }
                return Ok(Some((super::kept_report::leave_locked(root, island, &o, &b.thread, now)?, o)));
            }
            if state == Some("failed") && stage == Some("Stopped") { std::fs::remove_file(root.file(island))?; return Ok(Some((None, o))) }
            Ok(None)
        })?;
        if let Some((file, o)) = gone {
            bindings.unbind(island);
            eprintln!("islands: island '{island}' left or became its report: its thread is archived");
            if let Some(f) = file { super::kept_report::settled(root, &o, &f, now) }
            return Ok(true);
        }
    }
    // Settled is not the end: the island stays bound and follows a new run on the same thread.
    Ok(settled)
}

/// How long a done job island stays on screen once the user has seen it: shown (islands not hidden) and closed, counted
/// only while he could see it, or after he opened and closed it (bug 25 Oct 23:26: "not closing themselves"). Two
/// minutes, not ten (bug note 2026-11-06T12-02-01: three green islands piled up beside the running ones; the relay
/// has told him the result by then, and the task stays in T3).
pub const DONE_SHOWN_FOR: std::time::Duration = std::time::Duration::from_secs(2 * 60);
pub const DONE_AFTER_OPENED: std::time::Duration = std::time::Duration::from_secs(30);
/// Bug note 2026-11-13T12-27-46 ("the islands, I don't think you're closing fast enough": an island stayed 20 minutes
/// after its result was told, the user on a call and not touching the Mac, so no shown time counted): once the run's
/// result reached Heimdall (spoken, or shown on the island when speech was held) a done island leaves this long
/// after, present or not, hidden or not; never while the user has it open.
pub const RESULT_GRACE: std::time::Duration = std::time::Duration::from_secs(60);

/// One done island's time on screen, for `Retire`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DoneClock {
    /// Time it was shown closed while done.
    pub shown: std::time::Duration,
    /// The user opened it while done; time since he closed it.
    pub since_opened: Option<std::time::Duration>,
    /// Time since the run's result was told and the island was done, whatever the user could see (`RESULT_GRACE`).
    pub since_told: Option<std::time::Duration>,
}

impl DoneClock {
    /// One tick of `dt`: whether the island is done, every island is shown (not hidden), this one is open now, and
    /// its run's result was told. Returns whether it should leave now. An open island never leaves; hidden time does
    /// not count, except after the result was told.
    pub fn step(&mut self, done: bool, shown: bool, open: bool, told: bool, dt: std::time::Duration) -> bool {
        if !done {
            *self = DoneClock::default();
            return false;
        }
        if open && shown {
            // He is looking at it: the grace starts again once he closes it.
            self.since_told = told.then_some(std::time::Duration::ZERO);
        } else if told {
            // The first tick it is done and told starts the grace; it counts from there.
            match &mut self.since_told {
                Some(t) => *t += dt,
                None => self.since_told = Some(std::time::Duration::ZERO),
            }
            if self.since_told.is_some_and(|t| t >= RESULT_GRACE) { return true }
        }
        if !shown {
            return false;
        }
        if open {
            self.since_opened = Some(std::time::Duration::ZERO);
            return false;
        }
        self.shown += dt;
        if let Some(t) = &mut self.since_opened { *t += dt }
        self.shown >= DONE_SHOWN_FOR || self.since_opened.is_some_and(|t| t >= DONE_AFTER_OPENED)
    }
}

fn is_done(o: &Map<String, Value>) -> bool {
    o.get("state").and_then(Value::as_str) == Some("done") && o.get("attention").is_none_or(Value::is_null)
}

/// The user touched the keyboard, pointer or trackpad within this long: he could be looking at the screen. A locked
/// screen or a Mac left alone counts as unseen.
pub const PRESENT_WITHIN_S: f64 = 60.0;

/// Seconds since the last input of any type (keyboard, pointer, trackpad) by the event source `state`.
#[cfg(target_os = "macos")]
fn seconds_since_input(state: i32) -> f64 {
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventSourceSecondsSinceLastEventType(state: i32, event_type: u32) -> f64;
    }
    // SAFETY: a pure query; any input event type (!0).
    unsafe { CGEventSourceSecondsSinceLastEventType(state, !0u32) }
}
#[cfg(not(target_os = "macos"))]
fn seconds_since_input(_state: i32) -> f64 { 0.0 }

/// Seconds since the user's last input in this login session (combined session state).
pub fn idle_seconds() -> f64 { seconds_since_input(0) }

/// Seconds since the last keyboard, pointer or trackpad input from the hardware (HID system state): events other
/// processes post (cliclick, UI drivers, computer use) do not count, so another agent's click is not the user at the Mac.
pub fn hid_idle_seconds() -> f64 { seconds_since_input(1) }

/// Done job islands leaving by themselves: each bound island's `DoneClock`, stepped from the helper's `state.json`.
#[derive(Default)]
pub struct Retire {
    clocks: BTreeMap<String, DoneClock>,
}

impl Retire {
    /// One tick: every bound island that is done steps its clock; those due are removed and unbound. Returns them,
    /// each with its thread.
    /// `hidden`: every island is hidden, or the user is away (no input within `PRESENT_WITHIN_S`, a locked screen); asked
    /// only when an island is bound. With none bound, neither `state.json` nor `hidden` is read (cleanup 14 Nov, ISL-17).
    pub fn tick(&mut self, root: &Root, bindings: &Bindings, hidden: impl FnOnce() -> bool, dt: std::time::Duration) -> Vec<(String, String)> {
        let bound: Vec<(String, String)> = bindings.all().into_iter().map(|(id, b)| (id, b.thread)).collect();
        self.clocks.retain(|id, _| bound.iter().any(|(b, _)| b == id));
        if bound.is_empty() { return vec![] }
        let hidden = hidden();
        let screen = root.screen_state();
        let on_screen = screen.get("islands").and_then(Value::as_object);
        let mut gone = vec![];
        for (id, thread) in bound {
            let Some(o) = root.read(&id) else { continue };
            let done = is_done(&o);
            let shown_here = on_screen.and_then(|m| m.get(&id));
            // Not on screen yet (the helper has not drawn it): nothing counts.
            let shown = !hidden && shown_here.is_some();
            let open = shown_here.and_then(|s| s.get("open")).and_then(Value::as_bool).unwrap_or(false);
            let told = told_this_run(&o, bindings.told_at(&thread));
            if self.clocks.entry(id.clone()).or_default().step(done, shown, open, told, dt) {
                // Still done at the moment of removal, under the folder's lock: a rewrite meanwhile keeps it. Lane R
                // (bug note 2026-11-11T12-05-15): one that delivered a file becomes its report island instead.
                let now = super::tools::now_s() as i64;
                let removed = root.locked(|| {
                    let Some(o) = root.read(&id).filter(is_done) else { return Ok(None) };
                    Ok(Some((super::kept_report::leave_locked(root, &id, &o, &thread, now)?, o)))
                });
                if let Ok(Some((file, o))) = removed {
                    bindings.unbind(&id);
                    if let Some(f) = file { super::kept_report::settled(root, &o, &f, now) }
                    gone.push((id.clone(), thread));
                }
                self.clocks.remove(&id);
            }
        }
        gone
    }
}

/// Whether a result told at `told` (epoch seconds) belongs to the island's current run: told after the run
/// started (`started`), so an earlier run's result never closes a later one early.
pub fn told_this_run(o: &Map<String, Value>, told: Option<f64>) -> bool {
    let Some(t) = told else { return false };
    o.get("started").and_then(Value::as_f64).is_none_or(|s| t >= s)
}

/// Bind every island whose file names a thread (`"thread": {"id": …}` or a plain id) and is not bound to it yet.
pub fn adopt(root: &Root, bindings: &Bindings) {
    for (id, o) in root.all() {
        let thread = match o.get("thread") {
            Some(Value::Object(t)) => t.get("id").and_then(Value::as_str),
            Some(Value::String(t)) => Some(t.as_str()),
            _ => None,
        };
        if let Some(t) = thread.filter(|t| !t.trim().is_empty()) {
            if bindings.get(&id).is_none_or(|b| b.thread != t) { bindings.bind(&id, t) }
        }
    }
}

/// Small words a title never ends on: joiners (mcp_contract's JOINERS among them), and the pronouns and verbs a cut
/// title is left dangling on (review 1111: "the user said about", "Phone its own").
const SMALL: [&str; 38] = ["a", "an", "the", "of", "for", "and", "or", "to", "in", "on", "at", "by", "with", "from", "into",
    "about", "then", "plus", "vs", "&", "-", "—", "–", "·", "+", "/", "its", "own", "his", "her", "their", "my", "your",
    "our", "said", "says", "is", "are"];

/// A task title without Heimdall's launch marker and a trailing note in brackets ("(prepare, don't send)").
fn bare_task(task: &str) -> &str {
    let t = task.split(" [heimdall:").next().unwrap_or(task).trim();
    match t.rfind(" (") { Some(i) if t.ends_with(')') && i > 0 => t[..i].trim(), _ => t }
}

/// At most three words of `t` up to its first comma or bracket, within `TITLE_CHARS`, not ending on a small word.
fn words_of(t: &str) -> String {
    let t = t.split([',', '(', ';']).next().unwrap_or(t);
    let mut words: Vec<&str> = t.split_whitespace().take(3).collect();
    loop {
        while words.len() > 1 && SMALL.contains(&words[words.len() - 1].to_lowercase().as_str()) { words.pop(); }
        if words.len() > 1 && words.join(" ").chars().count() > crate::island_agent::TITLE_CHARS { words.pop(); continue }
        break;
    }
    let out = words.join(" ");
    // One long word: cut to the limit (an island title is never over it, island_agent::check).
    if out.chars().count() > crate::island_agent::TITLE_CHARS { out.chars().take(crate::island_agent::TITLE_CHARS).collect::<String>().trim_end_matches(['-', '_']).to_owned() } else { out }
}

/// Lead words that name the kind of work, not the thing (bug note 2026-11-10T17-12-35: "Report: how to build a
/// Heimdall benchmark" showed as "Report"; "Gather everything", "Rebuild the office", "Give the phone").
const LEAD: [&str; 44] = ["report", "reports", "rebuild", "build", "gather", "fix", "check", "make", "write", "do", "run",
    "rerun", "redo", "give", "get", "find", "look", "research", "investigate", "review", "add", "update", "create",
    "prepare", "plan", "test", "try", "how", "why", "what", "to", "into", "at", "about", "please", "quick", "new",
    "finish", "start", "a", "an", "the", "of", "everything"];

/// `t` without its generic lead words ("how to build a Heimdall benchmark" → "Heimdall benchmark"); all of it when
/// nothing would be left.
fn without_lead(t: &str) -> &str {
    let mut rest = t.trim_start();
    loop {
        let (w, tail) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let bare = w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
        if tail.trim().is_empty() || !LEAD.contains(&bare.as_str()) { return if rest.trim().is_empty() { t.trim() } else { rest } }
        rest = tail.trim_start();
    }
}

fn capitalized(t: &str) -> String {
    let mut c = t.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// How many words of `t` are not generic lead words.
fn subject_words(t: &str) -> usize {
    t.split_whitespace().filter(|w| { let b = w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase(); !b.is_empty() && !LEAD.contains(&b.as_str()) }).count()
}

/// The two sides of a task title as candidate names, best first: the head before a colon when it names the thing in
/// two words or more ("Rebuild the office AI hardware page: people in…" → the page), else the errand after it
/// ("Report: how to build a Heimdall benchmark", "CV: Globex.ai"); each without its generic lead words.
fn title_sides(task: &str) -> Vec<String> {
    let t = bare_task(task);
    let name = |x: &str| capitalized(&words_of(without_lead(x.trim())));
    let mut out: Vec<String> = match t.split_once(':') {
        Some((head, errand)) => {
            let (h, e) = (name(head), name(errand));
            if subject_words(head) >= 2 { vec![h, e] } else { vec![e, h] }
        }
        None => vec![name(t)],
    };
    out.retain(|x| !x.is_empty());
    out
}

/// A job island's placeholder title from a task title, until the island agent names it (bug notes
/// 2026-11-10T17-12-35, 17-13-24): 1-3 words without generic lead words such as Report, Rebuild, Gather, Fix, Check
/// ("Report: how to build a Heimdall benchmark" → "Heimdall benchmark", "Rebuild the office AI hardware page: people
/// in, hardware and price out" → "Office AI hardware").
pub fn job_title(task: &str) -> String {
    title_sides(task).into_iter().next().unwrap_or_else(|| "Task".into())
}

/// The job title no other live island has (bug note 2026-11-06T12-02-01: three islands said "Feedback inbox"). The
/// best side of the task title first; taken, the other side of its colon; taken too, the first numbered
/// ("Tako page 2"). Compared without case.
pub fn unique_job_title(task: &str, taken: &[String]) -> String {
    let free = |t: &str| !taken.iter().any(|x| x.trim().eq_ignore_ascii_case(t.trim()));
    let sides = title_sides(task);
    let first = sides.first().cloned().unwrap_or_else(|| "Task".into());
    if let Some(t) = sides.iter().find(|t| free(t)) { return t.clone() }
    // Numbered within three words ("Tako page v2" → "Tako page 2").
    let head: Vec<&str> = first.split_whitespace().take(2).collect();
    let head: String = head.join(" ").chars().take(crate::island_agent::TITLE_CHARS - 3).collect();
    (2..).map(|n| format!("{} {n}", head.trim_end())).find(|t| free(t)).unwrap_or(first)
}

/// Every task Heimdall starts gets a running job island bound to its thread at once, docked right and born from the
/// notch (bugs 22 Oct 17:09 and 21:11: "every delegate_task should get a bound island automatically"). A thread
/// that already has an island keeps it. When the brief names the page the task makes, the island carries its open
/// button from the start (`report_link`); an open target already set stays. Returns the note for
/// `delegate_task`'s answer.
pub fn task_island(h: &super::Host, thread: &str, title: &str, brief: &str) -> Option<String> {
    if thread.is_empty() { return None }
    // One at a time: two tasks with the same title started together must not pick the same free id.
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let page = super::report_link::output_page(brief);
    // Lane R: the job is back; its report island goes (its island carries the file again).
    super::kept_report::job_back(&h.root, thread);
    if let Some((id, o)) = h.bindings.all().into_iter().find_map(|(id, b)| (b.thread == thread).then(|| h.root.read(&id).map(|o| (id, o))).flatten()) {
        if let Some(p) = page.filter(|_| o.get("open").and_then(Value::as_str).is_none_or(|t| t.trim().is_empty())) {
            if let Err(e) = super::tools::put(h, &json!({"id": id, "open": p})) {
                eprintln!("islands: no open target on '{id}': {}", super::short_error(&e));
            }
        }
        return Some(format!("Its job island is '{id}'."));
    }
    let taken: Vec<String> = h.root.all().into_iter().filter_map(|(_, o)| o.get("title").and_then(Value::as_str).map(str::to_owned)).collect();
    // A thread whose island the agent or the island agent named before (the island retired, a new run brought it
    // back) keeps that name (bug note 2026-11-10T18-32-39); else the task title's placeholder.
    let kept = super::names::named(&h.root, thread).filter(|(t, _)| !taken.iter().any(|x| x.trim().eq_ignore_ascii_case(t.trim())));
    let (name, by) = match &kept { Some((t, by)) => (t.clone(), by.clone()), None => (unique_job_title(title, &taken), super::names::BY_TASK.to_owned()) };
    let base = format!("task-{}", super::files::safe_id(&name.to_lowercase().replace(' ', "-")));
    // Another thread's island may hold the name: the next free one.
    let id = std::iter::once(base.clone()).chain((2..).map(|n| format!("{base}-{n}")))
        .find(|id| h.root.read(id).is_none() && h.bindings.get(id).is_none_or(|b| b.thread == thread))
        .unwrap_or(base);
    let mut a = json!({"id": id, "title": name, "titleBy": by, "state": "running", "stage": "Starting", "side": "right", "thread": thread});
    // What it was sent to do, once (the task title after its project, "Arsenal 1.0: Promote the allowed models…"), and
    // the goal it serves when its project names exactly one (docs/one-system.md).
    let bare = title.split(" [heimdall:").next().unwrap_or(title).trim();
    let sent = bare.split_once(':').map_or(bare, |(_, rest)| rest).trim();
    let sent: String = if sent.chars().count() > 110 { sent.chars().take(109).collect::<String>() + "\u{2026}" } else { sent.to_owned() };
    if !sent.is_empty() { a["sent"] = json!(sent) }
    if let Some(g) = super::tools::goal_for(&h.root, bare) { a["goal"] = json!(g) }
    if let Some(p) = page { a["open"] = json!(p) }
    let r = super::tools::put(h, &a).or_else(|_| { a["title"] = json!("Task"); a["titleBy"] = json!(super::names::BY_TASK); super::tools::put(h, &a) });
    match r {
        Ok(_) => Some(format!("Its job island '{id}' follows the thread.")),
        Err(e) => { eprintln!("islands: no job island for thread {thread}: {}", super::short_error(&e)); None }
    }
}

/// Answer the open request of a bound island from its notch card. Returns the notice line for the agent.
pub async fn answer(root: &Root, bindings: &Bindings, src: &dyn ThreadSource, island: &str, request: &str, picks: &[Pick]) -> Result<String> {
    let title = root.read(island).and_then(|o| o.get("title").and_then(Value::as_str).map(str::to_owned)).unwrap_or_else(|| island.to_string());
    let b = bindings.get(island).context("the island is no longer bound to a thread")?;
    let q = b.question.filter(|q| q.request == request).context("that question is no longer open")?;
    let said: Vec<String> = q.items.iter().map(|item| {
        let pick = picks.iter().find(|p| p.question_id == item.id);
        let mut parts: Vec<String> = pick.map(|p| p.labels.clone()).unwrap_or_default();
        parts.extend(pick.and_then(|p| p.other.clone()));
        if parts.is_empty() { return format!("nothing to '{}'", item.text) }
        format!("'{}' to '{}'", parts.join("' and '"), item.text)
    }).collect();
    // Checked before anything is sent: a card that does not match the request is refused, not half-sent. The card
    // already left the notch when the user answered it, so a refusal of any kind puts the request back for the next sync
    // to show again (R4).
    let sent = match t3_answers(&q, picks) {
        Ok(_) => src.answer(&b.thread, &q, picks).await,
        Err(e) => Err(e),
    };
    match sent {
        Ok(()) => {
            bindings.set_question(island, None);
            bindings.remember_answered(island, &q.request);
            root.patch(island, |o| {
                let patch: Map<String, Value> = [
                    ("state".to_string(), json!("running")), ("stage".to_string(), json!("Working")),
                    ("attention".to_string(), Value::Null), ("parts".to_string(), parts_with(o, vec![])),
                ].into_iter().collect();
                super::files::merge(o, &patch);
                super::tools::stamp_now(o, &patch);
            })?;
            Ok(format!("{} answered {} on the island '{title}'; sent to T3 thread {}.", super::user_cap(), said.join("; "), b.thread))
        }
        Err(e) => {
            bindings.set_question(island, None);
            Ok(format!("{} answered {} on the island '{title}', but T3 refused the answer: {}", super::user_cap(), said.join("; "), crate::islands::short_error(&e)))
        }
    }
}

/// How often done islands are checked for leaving (`Retire`): no T3 call, two small file reads.
const RETIRE_TICK: std::time::Duration = std::time::Duration::from_secs(15);

/// The binding loop: runs beside the T3 watcher until `stop`.
/// Why one run of the binding loop ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// The agent stopped (its watcher's stop signal): the next agent start runs the loop again.
    Stopped,
    /// The T3 workers are gone (their pass signal closed): nothing can be followed any more.
    WorkersGone,
    /// The job queue closed (its sender was replaced).
    JobsClosed,
}

/// One island's sync on its own task: a panic in it (bug note 2026-11-07T13-12-26: a slice inside 'Ł') is that
/// island's error, logged, never the loop's end.
async fn sync_guarded(host: &Arc<super::Host>, src: &Arc<dyn ThreadSource>, island: &str) -> Result<bool> {
    let (h, s, id) = (host.clone(), src.clone(), island.to_owned());
    match tokio::spawn(async move { sync_one(&h.root, &h.bindings, s.as_ref(), &id).await }).await {
        Ok(r) => r,
        Err(e) => anyhow::bail!("sync panicked: {}", panic_text(e)),
    }
}

/// A finished task's panic message, else what ended it.
fn panic_text(e: tokio::task::JoinError) -> String {
    if !e.is_panic() { return e.to_string() }
    let p = e.into_panic();
    p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "a panic without a message".into())
}

/// Bound islands synced at once in a pass (bug note 2026-11-21T21-07-15).
pub const SYNC_AT_ONCE: usize = 4;

/// One pass over every bound island, `SYNC_AT_ONCE` at a time. Bug note 2026-11-21T21-07-15 ("a little bit slower"):
/// the pass synced islands one after another, each a T3 read or more (up to 15 s per call), so one slow thread held
/// every island, the retire tick and card answers behind it, and the last island's update waited for all the others.
pub async fn sync_pass(host: Arc<super::Host>, src: Arc<dyn ThreadSource>) {
    adopt(&host.root, &host.bindings);
    let gate = Arc::new(tokio::sync::Semaphore::new(SYNC_AT_ONCE));
    let mut set = tokio::task::JoinSet::new();
    for (island, _) in host.bindings.all() {
        let (h, s, g) = (host.clone(), src.clone(), gate.clone());
        set.spawn(async move {
            let _permit = g.acquire_owned().await;
            let r = sync_guarded(&h, &s, &island).await;
            (island, r)
        });
    }
    while let Some(done) = set.join_next().await {
        if let Ok((island, Err(e))) = done {
            eprintln!("islands: thread sync for {island}: {}", crate::islands::short_error(&e));
        }
    }
}

pub async fn run(
    host: Arc<super::Host>,
    src: Arc<dyn ThreadSource>,
    mut passes: tokio::sync::watch::Receiver<u64>,
    mut stop: tokio::sync::watch::Receiver<bool>,
    mut jobs: tokio::sync::mpsc::UnboundedReceiver<Job>,
) -> Ended {
    let sync_all = sync_pass;
    sync_all(host.clone(), src.clone()).await;
    let mut retire = Retire::default();
    let mut tick = tokio::time::interval(RETIRE_TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        if *stop.borrow() { return Ended::Stopped }
        tokio::select! {
            biased;
            r = stop.changed() => { if r.is_err() || *stop.borrow() { return Ended::Stopped } }
            _ = tick.tick() => {
                let away = || super::visibility::hidden() || idle_seconds() > PRESENT_WITHIN_S;
                for (id, thread) in retire.tick(&host.root, &host.bindings, away, RETIRE_TICK) {
                    eprintln!("islands: done island '{id}' left after User saw it or was told its result");
                    island_cleared(&host.bindings, src.as_ref(), &thread).await;
                }
            }
            job = jobs.recv() => match job {
                None => return Ended::JobsClosed,
                Some(Job::Sync(island)) => {
                    if let Err(e) = sync_guarded(&host, &src, &island).await {
                        eprintln!("islands: thread sync for {island}: {}", crate::islands::short_error(&e));
                    }
                }
                Some(Job::Cleared(thread)) => island_cleared(&host.bindings, src.as_ref(), &thread).await,
                Some(Job::Answer { island, request, picks }) => {
                    let shown: Vec<Value> = picks.iter().map(|p| json!({"question": p.question_id, "labels": p.labels, "other": p.other})).collect();
                    host.journal_answer(&island, &request, &Value::Array(shown));
                    let line = answer(&host.root, &host.bindings, src.as_ref(), &island, &request, &picks).await
                        .unwrap_or_else(|e| format!("{} clicked an answer on the island '{island}', but it could not be sent: {}", super::user_cap(), crate::islands::short_error(&e)));
                    host.deliver(super::Class::Context, &line);
                    let _ = sync_guarded(&host, &src, &island).await;
                }
            },
            r = passes.changed() => { if r.is_err() { return Ended::WorkersGone } sync_all(host.clone(), src.clone()).await }
        }
    }
}

/// The first wait before a restart; it doubles up to `RESTART_MAX` while runs keep dying young.
pub const RESTART_FIRST: std::time::Duration = std::time::Duration::from_secs(1);
pub const RESTART_MAX: std::time::Duration = std::time::Duration::from_secs(60);
/// A run that lived this long resets the wait.
const RESTART_HEALTHY: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// The binding loop for one agent start, kept alive (bug note 2026-11-07T13-12-26: a panic at 03:07 ended it, nothing
/// started it again, and for ten hours job islands neither followed their threads nor left when their tasks were
/// cancelled, bug note 2026-11-07T04-42-33). Each run gets a fresh job queue on the host; a run that panics or ends
/// while the agent runs is logged with why and started again after a short wait, and its first pass syncs every bound
/// island, so what happened meanwhile (a cancel, an archive) reaches the islands. Ends with `stop`, or when the T3
/// workers are gone.
pub async fn supervise(
    host: Arc<super::Host>,
    src: Arc<dyn ThreadSource>,
    passes: tokio::sync::watch::Receiver<u64>,
    mut stop: tokio::sync::watch::Receiver<bool>,
    first_wait: std::time::Duration,
) {
    let mut wait = first_wait;
    let mut restarts = 0u32;
    loop {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        host.set_t3(Some(tx));
        let began = tokio::time::Instant::now();
        let why = match tokio::spawn(run(host.clone(), src.clone(), passes.clone(), stop.clone(), rx)).await {
            Ok(Ended::Stopped) => return,
            Ok(Ended::WorkersGone) => {
                eprintln!("islands: thread binding loop ended: the T3 workers are gone; it starts again with the agent");
                return;
            }
            Ok(Ended::JobsClosed) => "its job queue closed".to_owned(),
            Err(e) => format!("it panicked: {}", panic_text(e)),
        };
        if *stop.borrow() { return }
        if began.elapsed() >= RESTART_HEALTHY { wait = first_wait }
        restarts += 1;
        eprintln!("islands: thread binding loop ended ({why}); restart {restarts} in {} s", wait.as_secs_f32());
        tokio::select! {
            r = stop.changed() => { if r.is_err() || *stop.borrow() { return } }
            _ = tokio::time::sleep(wait) => {}
        }
        wait = (wait * 2).min(RESTART_MAX);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(v: Value) -> Map<String, Value> { v.as_object().unwrap().clone() }
    fn view(status: &str, pending: u64, q: Option<Question>) -> ThreadView {
        ThreadView { status: status.into(), title: "T".into(), pending, question: q, ..Default::default() }
    }
    fn opt(label: &str) -> Opt {
        Opt { label: label.into(), description: None }
    }
    fn item(id: &str, text: &str, multi: bool, other: bool, options: &[&str]) -> Item {
        Item { id: id.into(), header: None, text: text.into(), multi_select: multi, allow_other: other, options: options.iter().map(|l| opt(l)).collect() }
    }
    fn q() -> Question {
        Question { request: "r1".into(), items: vec![item("q1", "Which voice?", false, false, &["Warm", "Bright"])] }
    }
    fn pick(id: &str, labels: &[&str], other: Option<&str>) -> Pick {
        Pick { question_id: id.into(), labels: labels.iter().map(|l| l.to_string()).collect(), other: other.map(str::to_owned) }
    }

    #[test]
    fn a_question_is_attention_and_its_text_and_leaves_agent_parts_alone() {
        let island = obj(json!({"title": "Voices", "state": "running", "stage": "Rendering", "parts": [{"type": "stat", "value": "3"}]}));
        let (p, settled) = sync_patch(&island, &view("waiting", 1, Some(q())));
        assert!(!settled);
        assert_eq!((p["state"].as_str(), p["stage"].as_str(), p["attention"].as_str()), (Some("waiting"), Some("Your answer"), Some("question")));
        let parts = p["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2, "the answer is on the notch card, not here: no buttons");
        assert_eq!(parts[0]["type"], "stat");
        assert_eq!(parts[1], json!({"type": "text", "value": "Which voice?", "t3q": true}));
    }

    /// Islands redesign (22 Nov): the island learns who runs its thread (the provider's mark, the model), once, and
    /// even on a pass that changes nothing else.
    #[test]
    fn the_island_learns_who_runs_its_thread() {
        let v = ThreadView { provider: Some("claudeAgent".into()), model: Some("claude-opus-5-5".into()), ..view("running", 0, None) };
        let mut island = obj(json!({"state": "running", "stage": "Working"}));
        let (p, _) = sync_patch(&island, &v);
        assert_eq!((p["provider"].as_str(), p["model"].as_str()), (Some("claudeAgent"), Some("claude-opus-5-5")));
        crate::islands::files::merge(&mut island, &p);
        assert!(sync_patch(&island, &v).0.is_empty(), "unchanged writes nothing");
        let other = ThreadView { model: Some("claude-sonnet-5-5".into()), ..v.clone() };
        assert_eq!(sync_patch(&island, &other).0.keys().collect::<Vec<_>>(), ["model"]);
        let unknown = ThreadView { provider: None, model: None, ..v };
        assert!(sync_patch(&island, &unknown).0.is_empty(), "an unknown provider never clears a known one");
    }

    /// A click on the provider mark opens the job's thread in T3 in every state, so the island
    /// carries the thread's link (`threadLink`) whether or not it waits on him; once, never cleared by a pass that
    /// cannot read it.
    #[test]
    fn the_island_carries_its_threads_link() {
        let link = "t3code://threads/env/mcp%3Aab";
        let v = ThreadView { link: Some(link.into()), ..view("running", 0, None) };
        let mut island = obj(json!({"state": "running", "stage": "Working"}));
        let (p, _) = sync_patch(&island, &v);
        assert_eq!(p["threadLink"].as_str(), Some(link), "{p:?}");
        assert!(p.get("t3link").is_none_or(Value::is_null), "the waiting link stays for a real wait only");
        crate::islands::files::merge(&mut island, &p);
        assert!(!sync_patch(&island, &v).0.contains_key("threadLink"), "unchanged writes nothing");
        assert!(!sync_patch(&island, &ThreadView { link: None, ..v }).0.contains_key("threadLink"));
    }

    #[test]
    fn running_keeps_the_agents_stage_clears_the_question_and_unchanged_writes_nothing() {
        let mut island = obj(json!({"state": "waiting", "stage": "Your answer", "attention": "question",
            "parts": [{"type": "text", "value": "Which voice?", "t3q": true}, {"type": "button", "label": "Warm", "action": "t3q:r1:0"}]}));
        let (p, _) = sync_patch(&island, &view("running", 0, None));
        assert_eq!(p["stage"], "Working");
        assert_eq!(p["parts"], Value::Null);
        assert_eq!(p["attention"], Value::Null);
        crate::islands::files::merge(&mut island, &p);
        island.insert("stage".into(), json!("Final tests"));
        let (p, _) = sync_patch(&island, &view("running", 0, None));
        assert!(p.is_empty(), "{p:?}");
    }

    #[test]
    fn the_refreshers_stage_survives_polls_and_changes_only_with_the_state() {
        let island = obj(json!({"state": "waiting", "stage": "Voice pick", "attention": "question",
            "parts": [{"type": "text", "value": "Which voice?", "t3q": true}]}));
        assert!(sync_patch(&island, &view("waiting", 1, Some(q()))).0.is_empty());
        let (p, _) = sync_patch(&island, &view("completed", 0, None));
        assert_eq!(p["stage"], "Done");
    }

    #[test]
    fn a_completed_turn_with_sub_agents_at_work_stays_running_and_bound() {
        let island = obj(json!({"state": "running", "stage": "Model tests"}));
        let mut v = view("completed", 0, None);
        v.working_children = 3;
        let (p, settled) = sync_patch(&island, &v);
        assert!(!settled);
        assert!(p.is_empty(), "nothing changes while the workers run: {p:?}");
        let done = obj(json!({"state": "done", "stage": "Done"}));
        let (p, settled) = sync_patch(&done, &v);
        assert_eq!((p["state"].as_str(), p["stage"].as_str(), settled), (Some("running"), Some("Working"), false));
        // The turn just ended (background work may go on): bound, silent, the refresher reads the job.
        let fresh = ThreadView { working_children: 0, recent_children: 0, ended_recently: true, ..v.clone() };
        assert_eq!(sync_patch(&island, &fresh), (Map::new(), false));
        // Quiet for over 4 minutes but changed within the hour (a worker waiting on a GPU lock): bound, silent.
        let quiet = ThreadView { working_children: 0, recent_children: 1, ..v.clone() };
        assert_eq!(sync_patch(&island, &quiet), (Map::new(), false));
        // …but a question the user answered meanwhile does not linger.
        let asked = obj(json!({"state": "waiting", "stage": "Your answer", "attention": "question",
            "parts": [{"type": "text", "value": "Which?", "t3q": true}, {"type": "button", "label": "A", "action": "t3q:r:0"}, {"type": "stat", "value": "3"}]}));
        let (p, settled) = sync_patch(&asked, &quiet);
        assert!(!settled && p["attention"].is_null() && p.contains_key("attention"));
        assert_eq!((p["state"].as_str(), p["stage"].as_str()), (Some("running"), Some("Working")), "answered: not waiting any more");
        assert_eq!(p["parts"], json!([{"type": "stat", "value": "3"}]));
        // An hour of silence: settled.
        let gone = ThreadView { working_children: 0, recent_children: 0, ..v };
        assert!(sync_patch(&island, &gone).1);
        // Waiting on the user's pick (the refresher's, no T3 question): kept until a new run.
        let pick = obj(json!({"state": "waiting", "stage": "Your pick"}));
        assert_eq!(sync_patch(&pick, &gone), (Map::new(), true));
        let failed = obj(json!({"state": "failed", "stage": "Build broke"}));
        assert_eq!(sync_patch(&failed, &gone), (Map::new(), true), "a failure the refresher read is kept, not flipped to done");
        assert_eq!(sync_patch(&pick, &view("running", 0, None)).0["state"], "running");
    }

    #[test]
    fn an_archived_thread_ends_its_island_at_once() {
        // Bugs 23 Oct 22:12 and 23:05: tasks closed with task_cancel kept "Starting" / running for the hour.
        let starting = obj(json!({"state": "running", "stage": "Starting"}));
        let archived = |status: &str| ThreadView { ended_recently: true, recent_children: 2, working_children: 1, archived: true, ..view(status, 0, None) };
        let (p, settled) = sync_patch(&starting, &archived("completed"));
        assert_eq!((p["state"].as_str(), p["stage"].as_str(), settled), (Some("done"), Some("Done"), true));
        let (p, settled) = sync_patch(&starting, &archived("interrupted"));
        assert_eq!((p["state"].as_str(), p["stage"].as_str(), settled), (Some("failed"), Some("Stopped"), true));
        assert_eq!(sync_patch(&starting, &archived("idle")).0["stage"], "Stopped", "archived before it ever ran");
        assert_eq!(sync_patch(&starting, &archived("failed")).0["stage"], "Failed");
        // A question left open on an archived thread goes with it; nobody can answer it any more.
        let asked = obj(json!({"state": "waiting", "stage": "Your answer", "attention": "question",
            "parts": [{"type": "text", "value": "Which?", "t3q": true}, {"type": "button", "label": "A", "action": "t3q:r:0"}]}));
        let (p, settled) = sync_patch(&asked, &ThreadView { pending: 1, question: Some(q()), ..archived("completed") });
        assert!(settled && p["attention"].is_null() && p["parts"].is_null() && p["state"] == "done", "{p:?}");
        // A failure the refresher read stays; once done, nothing is rewritten.
        let failed = obj(json!({"state": "failed", "stage": "Build broke"}));
        assert_eq!(sync_patch(&failed, &archived("completed")), (Map::new(), true));
        let done = obj(json!({"state": "done", "stage": "Done"}));
        assert_eq!(sync_patch(&done, &archived("completed")), (Map::new(), true));
        // A run started on it again (a steer unarchives it in T3, but even if not): the island follows it.
        assert_eq!(sync_patch(&done, &archived("running")).0["state"], "running");
    }

    #[test]
    fn sub_agents_count_as_working_only_while_t3_runs_them() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-10-22T12:30:00Z").unwrap().with_timezone(&chrono::Utc);
        let list = json!({"threads": [
            {"threadId": "c1", "parentThreadId": "p", "status": "idle", "settled": false, "updatedAt": "2026-10-22T12:28:30Z"},
            {"threadId": "c2", "parentThreadId": "p", "status": "idle", "settled": false, "updatedAt": "2026-10-22T11:44:50Z"},
            {"threadId": "c3", "parentThreadId": "p", "status": "running", "updatedAt": "2026-10-22T10:00:00Z"},
            {"threadId": "c4", "parentThreadId": "p", "status": "idle", "settled": true, "updatedAt": "2026-10-22T12:29:00Z"},
            // Finished with an approval T3 never closed (bug note 2026-11-02T14-56-51): no wait, not working.
            {"threadId": "c5", "parentThreadId": "p", "status": "completed", "settled": true, "pendingRequestCount": 1, "updatedAt": "2026-10-22T12:29:00Z"},
            {"threadId": "x", "parentThreadId": "other", "status": "running"},
            {"threadId": "p", "parentThreadId": null, "status": "completed"}]});
        let kids = children(&list, "p");
        assert_eq!(kids.len(), 5);
        let working: Vec<&str> = kids.into_iter().filter(|k| child_working(k, now)).map(|k| k["threadId"].as_str().unwrap()).collect();
        // Islands audit, 17 Nov: c1 changed 90 s ago but T3 says idle: not known to work (it was "working" by the quiet
        // clock); only the one T3 runs works.
        assert_eq!(working, ["c3"]);
        let recent: Vec<&str> = children(&list, "p").into_iter().filter(|k| recent_child(k, now)).map(|k| k["threadId"].as_str().unwrap()).collect();
        assert_eq!(recent, ["c1", "c2"], "c2 changed 45 min ago: recent; c3 not for 2.5 h; c4 settled");
    }

    /// Islands audit, 17 Nov: a native helper's item changes in place (running, then interrupted); the record keeps
    /// the latest copy and the first sight, re-reads only the open ones, and a band drawn from it says replaced.
    #[test]
    fn native_helpers_are_kept_by_item_and_their_stop_reaches_the_band() {
        let mut native = Vec::new();
        let it = |status: &str, updated: &str| json!({"type": "subagent", "itemId": "i-space", "title": "Haiku: space-series ideas with primary sources",
            "status": status, "updatedAt": updated, "position": 41, "runId": "r239", "text": "long text the record does not keep"});
        remember_native(&mut native, &it("running", "2026-11-17T11:22:32Z"));
        assert_eq!(open_native(&native), ["i-space"]);
        remember_native(&mut native, &it("interrupted", "2026-11-17T11:22:43Z"));
        remember_native(&mut native, &json!({"type": "subagent", "itemId": "i-map", "title": "Haiku: map of space missions and moments", "status": "running",
            "startedAt": "2026-11-17T11:22:51Z", "updatedAt": "2026-11-17T11:22:51Z"}));
        assert_eq!(native.len(), 2);
        assert_eq!((native[0]["status"].as_str(), native[0]["seenAt"].as_str()), (Some("interrupted"), Some("2026-11-17T11:22:32Z")), "the latest copy, the first sight kept");
        assert!(native[0].get("text").is_none());
        assert_eq!(open_native(&native), ["i-map"]);
        let hs = crate::islands::helpers::read(&native, &[]);
        assert_eq!(hs[0].state, crate::islands::helpers::State::Replaced);
        // Through sync_patch: the band row is replaced, not a tick.
        let g = stages::Signals { run: "r239".into(), started: 0.0, now: crate::islands::helpers::epoch(&json!("2026-11-17T11:23:09Z")).unwrap(),
            stage: "Sub-agents".into(), changes: vec![(0.0, "Sub-agents".into())], ..Default::default() };
        let v = ThreadView { status: "running".into(), signals: Some(g), raw: Some(crate::islands::digest::ThreadRaw { native, ..Default::default() }), ..Default::default() };
        let (p, _) = sync_patch(&obj(json!({"state": "running"})), &v);
        let band = p["parts"].as_array().unwrap().iter().find(|x| is_band(x)).unwrap().clone();
        let rows: Vec<(&str, &str)> = band["helpers"].as_array().unwrap().iter().map(|r| (r["title"].as_str().unwrap(), r["state"].as_str().unwrap())).collect();
        assert_eq!(rows, [("map of space", "now"), ("space-series ideas with", "replaced")]);
        assert_eq!(band["working"], 1);
    }

    #[test]
    fn settles_done_failed_stopped_but_not_with_an_open_question() {
        let island = obj(json!({"state": "running"}));
        let (p, s) = sync_patch(&island, &view("completed", 0, None));
        assert!(s);
        assert_eq!((p["state"].as_str(), p["stage"].as_str()), (Some("done"), Some("Done")));
        assert_eq!(sync_patch(&island, &view("failed", 0, None)).0["state"], "failed");
        assert_eq!(sync_patch(&island, &view("interrupted", 0, None)).0["stage"], "Stopped");
        let (p, s) = sync_patch(&island, &view("completed", 1, Some(q())));
        assert!(!s);
        assert_eq!(p["state"], "waiting");
        let (p, s) = sync_patch(&island, &view("completed", 1, None));
        assert!(!s);
        assert_eq!(p["attention"], "waiting");
        assert!(sync_patch(&island, &view("idle", 0, None)).0.is_empty());
    }

    #[test]
    fn parses_every_question_of_a_request_in_order_with_its_options_and_flags() {
        let q = parse_question("r9", &json!({"questions": [
            {"id": "q1", "header": "Voice", "question": "Which one?", "options": [{"label": "A", "description": "x"}, "B"]},
            {"id": "q2", "header": "Tones", "question": "Which tones?", "multiSelect": true, "allowCustomAnswer": true,
             "options": [{"label": "Warm", "description": ""}, {"label": "Bright", "description": "crisper"}, {"label": "Dark"}]},
            {"header": "Headed only", "options": ["Yes", "No"]},
            {"question": "", "header": "  ", "options": ["Kept"]}
        ]})).unwrap();
        assert_eq!(q.request, "r9");
        assert_eq!(q.items.len(), 4, "an item with no text is kept, asked as \"Question\"; none is dropped");
        assert_eq!((q.items[3].id.as_str(), q.items[3].text.as_str(), q.items[3].options[0].label.as_str()), ("q4", "Question", "Kept"));
        assert_eq!(q.items[0], Item { id: "q1".into(), header: Some("Voice".into()), text: "Which one?".into(), multi_select: false, allow_other: false,
            options: vec![Opt { label: "A".into(), description: Some("x".into()) }, Opt { label: "B".into(), description: None }] });
        assert!(q.items[1].multi_select && q.items[1].allow_other, "multiSelect and allowCustomAnswer carry over");
        assert_eq!(q.items[1].options[0].description, None, "an empty description is none");
        assert_eq!(q.items[1].options[1].description.as_deref(), Some("crisper"));
        assert_eq!(q.items[2].id, "q3", "an item with no id is keyed by its place");
        assert_eq!(q.items[2].text, "Headed only", "no question text falls back to the header");
        assert!(parse_question("r", &json!({})).is_none());
        assert!(parse_question("r", &json!({"questions": []})).is_none());
    }

    #[test]
    fn t3_answers_keys_each_question_by_id_and_refuses_a_pick_the_card_cannot_make() {
        let q = Question { request: "r1".into(), items: vec![
            item("q1", "Which voice?", false, false, &["Warm", "Bright"]),
            item("q2", "Which tones?", true, true, &["Warm", "Bright", "Dark"]),
        ] };
        let ok = t3_answers(&q, &[pick("q2", &["Warm", "Dark"], Some(" soft ")), pick("q1", &["Bright"], None)]).unwrap();
        assert_eq!(Value::Object(ok), json!({"q1": "Bright", "q2": ["Warm", "Dark", "soft"]}), "single: a string; multi: an array, his words last");
        let typed = Question { request: "r2".into(), items: vec![item("q1", "Name it?", false, true, &["Yes", "No"])] };
        assert_eq!(Value::Object(t3_answers(&typed, &[pick("q1", &[], Some("Later"))]).unwrap()), json!({"q1": "Later"}));
        // Sent with q2 left (bug note 2026-11-02T16-27-21): it takes words, so it goes as unanswered; q1 takes only
        // its options, so it cannot be left; nothing answered is refused.
        assert_eq!(Value::Object(t3_answers(&q, &[pick("q1", &["Bright"], None)]).unwrap()), json!({"q1": "Bright", "q2": ["(unanswered)"]}));
        assert_eq!(Value::Object(t3_answers(&q, &[pick("q1", &["Bright"], None), pick("q2", &[], Some("  "))]).unwrap())["q2"], json!(["(unanswered)"]));
        assert_eq!(t3_answers(&typed, &[pick("q1", &[], None)]).unwrap_err().to_string(), "nothing answered");
        assert!(t3_answers(&q, &[pick("q2", &["Warm"], None)]).is_err(), "q1 takes only its options");
        assert!(t3_answers(&q, &[pick("q1", &["Other"], None), pick("q2", &["Warm"], None)]).is_err(), "a label that is not offered");
        assert!(t3_answers(&q, &[pick("q1", &["Bright"], Some("and")), pick("q2", &["Warm"], None)]).is_err(), "a single question takes one answer");
        let no_other = Question { request: "r3".into(), items: vec![item("q1", "Which voice?", false, false, &["Warm", "Bright"])] };
        assert!(t3_answers(&no_other, &[pick("q1", &[], Some("Dark"))]).is_err(), "no Other row, no words of his own");
    }

    #[test]
    fn a_request_is_one_card_on_the_notch_until_it_is_answered_or_its_island_unbinds() {
        let sent = Arc::new(Mutex::new(Vec::<ui::UiUpdate>::new()));
        let bindings = Bindings::load(None);
        let into = sent.clone();
        bindings.set_card_sink(Arc::new(move |u| into.lock().unwrap().push(u)));
        bindings.bind("voices", "th");
        bindings.set_question("voices", Some(q()));
        {
            let shown = sent.lock().unwrap();
            match shown.as_slice() {
                [ui::UiUpdate::AgentNotice(n)] => {
                    assert_eq!(n.id, "t3:voices:r1");
                    match &n.action {
                        Some(ui::agent_notice::NoticeAction::Ask { request_id, questions, .. }) => {
                            assert_eq!(request_id, "t3:voices:r1");
                            assert_eq!((questions.len(), questions[0].id.as_str(), questions[0].options.len()), (1, "q1", 2));
                        }
                        other => panic!("{other:?}"),
                    }
                }
                other => panic!("{} updates", other.len()),
            }
        }
        bindings.set_question("voices", Some(q()));
        assert_eq!(sent.lock().unwrap().len(), 1, "the same request again shows nothing new");
        bindings.set_question("voices", None);
        assert!(matches!(sent.lock().unwrap().last(), Some(ui::UiUpdate::DismissAgentNotice(id)) if id == "t3:voices:r1"));
        bindings.set_question("voices", Some(q()));
        assert!(bindings.unbind("voices"));
        assert!(matches!(sent.lock().unwrap().last(), Some(ui::UiUpdate::DismissAgentNotice(id)) if id == "t3:voices:r1"), "unbinding takes the card with it");
    }

    #[test]
    fn a_card_id_names_its_island_and_request_and_nothing_else() {
        assert_eq!(card_id("voices", "req:1"), "t3:voices:req:1");
        assert_eq!(parse_card_id("t3:voices:req:1"), Some(("voices".into(), "req:1".into())));
        assert_eq!(parse_card_id("ask-1"), None);
        assert_eq!(parse_card_id("t3:voices"), None);
    }

    #[test]
    fn bindings_persist_across_loads() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("b.json");
        let b = Bindings::load(Some(path.clone()));
        b.bind("voices", "thread-1");
        b.set_question("voices", Some(q()));
        let again = Bindings::load(Some(path));
        assert_eq!(again.get("voices").unwrap().question, Some(q()));
        assert!(again.unbind("voices"));
        assert!(Bindings::load(Some(d.path().join("b.json"))).get("voices").is_none());
    }

    struct Fake { view: Mutex<ThreadView>, answered: Mutex<Vec<(String, String, Vec<Pick>)>> }
    #[async_trait::async_trait]
    impl ThreadSource for Fake {
        async fn view(&self, _: &str) -> Result<ThreadView> { Ok(self.view.lock().unwrap().clone()) }
        async fn answer(&self, thread: &str, q: &Question, picks: &[Pick]) -> Result<()> {
            self.answered.lock().unwrap().push((thread.into(), q.request.clone(), picks.to_vec()));
            Ok(())
        }
    }

    /// Every notch update for requests, in order: a card's id when it is shown, `-id` when it is dismissed.
    fn notch_log(bindings: &Bindings) -> Arc<Mutex<Vec<String>>> {
        let log = Arc::new(Mutex::new(Vec::new()));
        let into = log.clone();
        bindings.set_card_sink(Arc::new(move |u| match u {
            ui::UiUpdate::AgentNotice(n) => into.lock().unwrap().push(n.id),
            ui::UiUpdate::DismissAgentNotice(id) => into.lock().unwrap().push(format!("-{id}")),
            _ => {}
        }));
        log
    }

    /// T3 takes the respond only to refuse it (R4).
    struct Refusing { view: ThreadView }
    #[async_trait::async_trait]
    impl ThreadSource for Refusing {
        async fn view(&self, _: &str) -> Result<ThreadView> { Ok(self.view.clone()) }
        async fn answer(&self, _: &str, _: &Question, _: &[Pick]) -> Result<()> { anyhow::bail!("T3 refused the respond") }
    }

    /// T3 lost the thread (deleted): each read fails with thread_not_found (bug note 2026-11-02T16-27-21).
    struct Gone(&'static str);
    #[async_trait::async_trait]
    impl ThreadSource for Gone {
        async fn view(&self, _: &str) -> Result<ThreadView> { anyhow::bail!("{}", self.0) }
        async fn answer(&self, _: &str, _: &Question, _: &[Pick]) -> Result<()> { Ok(()) }
    }

    /// A source whose first `view` (or `cleared`) panics as the live one did at 03:07 on 7 Nov, then reports the
    /// thread archived after a cancel (bug notes 2026-11-07T13-12-26 and 2026-11-07T04-42-33).
    struct Flaky { view_panics: std::sync::atomic::AtomicBool, cleared_panics: std::sync::atomic::AtomicBool }
    #[async_trait::async_trait]
    impl ThreadSource for Flaky {
        async fn view(&self, _: &str) -> Result<ThreadView> {
            if self.view_panics.swap(false, std::sync::atomic::Ordering::SeqCst) {
                panic!("start byte index 469 is not a char boundary; it is inside 'Ł' (bytes 468..470 of string)")
            }
            Ok(ThreadView { archived: true, ..view("completed", 0, None) })
        }
        async fn answer(&self, _: &str, _: &Question, _: &[Pick]) -> Result<()> { Ok(()) }
        async fn cleared(&self, _: &str) -> Result<Vec<String>> {
            if self.cleared_panics.swap(false, std::sync::atomic::Ordering::SeqCst) { panic!("cleared blew up") }
            Ok(vec![])
        }
    }

    fn flaky(view_panics: bool, cleared_panics: bool) -> Arc<Flaky> {
        Arc::new(Flaky { view_panics: view_panics.into(), cleared_panics: cleared_panics.into() })
    }

    async fn until(what: &str, f: impl Fn() -> bool) {
        for _ in 0..200 {
            if f() { return }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("timed out waiting: {what}");
    }

    /// A panic while one island syncs is that island's error: the loop lives on, and the next pass ends the cancelled
    /// task's island (bug note 2026-11-07T13-12-26: the panic ended the loop for ten hours).
    #[tokio::test]
    async fn a_panicking_sync_does_not_end_the_binding_loop() {
        let d = tempfile::tempdir().unwrap();
        let host = Arc::new(super::super::Host::new(Root(d.path().join("fi")), None));
        host.root.put("task-map", &obj(json!({"title": "Map", "state": "running", "stage": "Working"}))).unwrap();
        host.bindings.bind("task-map", "mcp:1");
        let (pass_tx, passes) = tokio::sync::watch::channel(0u64);
        let (stop_tx, stop) = tokio::sync::watch::channel(false);
        let (_tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let src: Arc<dyn ThreadSource> = flaky(true, false);
        let task = tokio::spawn(run(host.clone(), src, passes, stop, rx));
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(host.root.read("task-map").is_some(), "the first sync panicked: the island is still there");
        assert!(!task.is_finished(), "the loop survived the panic");
        // task_cancel archived the thread; the next T3 pass ends its island.
        pass_tx.send_modify(|n| *n += 1);
        until("the archived task's island leaves", || host.root.read("task-map").is_none()).await;
        assert!(host.bindings.get("task-map").is_none());
        stop_tx.send(true).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), task).await.unwrap().unwrap();
    }

    /// The loop itself dying is logged and it starts again, with a fresh job queue on the host; its first pass ends
    /// the islands of tasks cancelled meanwhile (bug notes 2026-11-07T13-12-26 and 2026-11-07T04-42-33).
    #[tokio::test]
    async fn a_dead_binding_loop_restarts_and_catches_up_with_cancelled_tasks() {
        let d = tempfile::tempdir().unwrap();
        let host = Arc::new(super::super::Host::new(Root(d.path().join("fi")), None));
        let (_pass_tx, passes) = tokio::sync::watch::channel(0u64);
        let (stop_tx, stop) = tokio::sync::watch::channel(false);
        let src = flaky(false, true);
        let task = tokio::spawn(supervise(host.clone(), src.clone(), passes, stop, std::time::Duration::from_millis(20)));
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        // A task got its island after the loop's first pass and was cancelled (archived); no pass has run since.
        host.root.put("task-map", &obj(json!({"title": "Map", "state": "running", "stage": "Working"}))).unwrap();
        host.bindings.bind("task-map", "mcp:1");
        // A job whose handling panics outside any island's sync ends the run.
        host.t3_job(Job::Cleared("mcp:gone".into()));
        until("the clear's panic happened", || !src.cleared_panics.load(std::sync::atomic::Ordering::SeqCst)).await;
        // The restarted run's first pass ends it, with no T3 pass needed.
        until("the restarted loop ends the cancelled task's island", || host.root.read("task-map").is_none()).await;
        // Jobs reach the new run: a sync job for a new island is taken.
        host.root.put("task-2", &obj(json!({"title": "Two", "state": "running"}))).unwrap();
        host.bindings.bind("task-2", "mcp:2");
        host.t3_job(Job::Sync("task-2".into()));
        until("the job reached the restarted loop", || host.root.read("task-2").is_none()).await;
        stop_tx.send(true).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), task).await.unwrap().unwrap();
    }

    /// A deleted thread's island leaves at its next sync, with its card; T3 being down or a lost request does not
    /// take an island away (bug note 2026-11-02T16-27-21: islands of finished tasks stayed on "Reading").
    #[tokio::test]
    async fn a_deleted_threads_island_leaves_and_an_unreachable_t3_keeps_it() {
        let d = tempfile::tempdir().unwrap();
        let root = Root(d.path().join("fi"));
        let bindings = Bindings::load(None);
        let log = notch_log(&bindings);
        root.put("audit", &obj(json!({"title": "Audit T3", "state": "running", "stage": "Reading"}))).unwrap();
        bindings.bind("audit", "mcp:1");
        bindings.set_question("audit", Some(q()));
        let down = Gone("T3_UNAVAILABLE: open T3 Code; discovery file is unavailable");
        assert!(sync_one(&root, &bindings, &down, "audit").await.is_err());
        let other = Gone(r#"T3_TOOL_FAILED: {"_tag":"OrchestratorMcpFailure","code":"request_not_found","message":"Request r1 is no longer available."}"#);
        assert!(sync_one(&root, &bindings, &other, "audit").await.is_err());
        assert!(root.read("audit").is_some() && bindings.get("audit").is_some(), "still there while T3 cannot say");
        let gone = Gone(r#"T3_TOOL_FAILED: {"_tag":"OrchestratorMcpFailure","code":"thread_not_found","message":"Thread mcp:1 is no longer available."}"#);
        assert!(sync_one(&root, &bindings, &gone, "audit").await.unwrap(), "unbound");
        assert!(root.read("audit").is_none() && bindings.get("audit").is_none());
        assert_eq!(log.lock().unwrap().last().map(String::as_str), Some("-t3:audit:r1"), "its card goes with it");
        assert!(thread_gone(&anyhow::anyhow!("T3_TOOL_FAILED: Thread mcp:9 is no longer available."), "mcp:9"));
        assert!(!thread_gone(&anyhow::anyhow!("T3_TOOL_FAILED: Thread mcp:9 is no longer available."), "mcp:1"));
    }

    /// A clear takes the notch's cards with it; the bindings forget the request, so the next sync shows it again (R1).
    #[tokio::test]
    async fn a_cleared_notch_shows_the_open_request_again_at_the_next_sync() {
        let d = tempfile::tempdir().unwrap();
        let root = Root(d.path().join("fi"));
        let bindings = Bindings::load(None);
        let log = notch_log(&bindings);
        root.put("voices", &obj(json!({"title": "Voices", "state": "running"}))).unwrap();
        bindings.bind("voices", "th");
        let fake = Fake { view: Mutex::new(view("waiting", 1, Some(q()))), answered: Mutex::new(vec![]) };
        sync_one(&root, &bindings, &fake, "voices").await.unwrap();
        assert_eq!(*log.lock().unwrap(), vec!["t3:voices:r1".to_string()]);
        // The agent turned off or restarted: the notch lost its cards, and clear forgets the open requests.
        bindings.forget_questions();
        assert!(bindings.get("voices").unwrap().question.is_none());
        sync_one(&root, &bindings, &fake, "voices").await.unwrap();
        assert_eq!(*log.lock().unwrap(), vec!["t3:voices:r1".to_string(), "t3:voices:r1".to_string()], "shown again");
    }

    /// A refused respond puts the request back: the card left the notch when the user answered it, so the next sync shows
    /// it again instead of leaving T3's question with no card (R4).
    #[tokio::test]
    async fn a_refused_answer_shows_the_request_again_at_the_next_sync() {
        let d = tempfile::tempdir().unwrap();
        let root = Root(d.path().join("fi"));
        let bindings = Bindings::load(None);
        let log = notch_log(&bindings);
        root.put("voices", &obj(json!({"title": "Voices", "state": "running"}))).unwrap();
        bindings.bind("voices", "th");
        let src = Refusing { view: view("waiting", 1, Some(q())) };
        sync_one(&root, &bindings, &src, "voices").await.unwrap();
        let line = answer(&root, &bindings, &src, "voices", "r1", &[pick("q1", &["Bright"], None)]).await.unwrap();
        assert!(line.contains("refused"), "{line}");
        assert!(bindings.get("voices").unwrap().question.is_none(), "the request is put back for the next sync");
        sync_one(&root, &bindings, &src, "voices").await.unwrap();
        assert_eq!(log.lock().unwrap().last().map(String::as_str), Some("t3:voices:r1"), "{:?}", log.lock().unwrap());
        assert_eq!(log.lock().unwrap().iter().filter(|e| *e == "t3:voices:r1").count(), 2, "shown before and again after the refusal");
    }

    /// T3 may keep listing a request after the user answered it: it does not come back as a new question during the
    /// memory window, and it does once the window has passed (R6).
    #[tokio::test]
    async fn an_answered_request_stays_out_of_the_notch_while_t3_still_lists_it() {
        let d = tempfile::tempdir().unwrap();
        let root = Root(d.path().join("fi"));
        let bindings = Bindings::load(None);
        let log = notch_log(&bindings);
        root.put("voices", &obj(json!({"title": "Voices", "state": "running"}))).unwrap();
        bindings.bind("voices", "th");
        let fake = Fake { view: Mutex::new(view("waiting", 1, Some(q()))), answered: Mutex::new(vec![]) };
        sync_one(&root, &bindings, &fake, "voices").await.unwrap();
        answer(&root, &bindings, &fake, "voices", "r1", &[pick("q1", &["Bright"], None)]).await.unwrap();
        assert_eq!(log.lock().unwrap().last().map(String::as_str), Some("-t3:voices:r1"), "the answered card leaves the notch");
        sync_one(&root, &bindings, &fake, "voices").await.unwrap();
        assert_eq!(log.lock().unwrap().last().map(String::as_str), Some("-t3:voices:r1"), "T3 still lists r1: not shown again");
        // The key is gone, where it used to turn into a false "waiting" (bug note 2026-11-21T20-08-01).
        assert_ne!(root.read("voices").unwrap().get("attention").and_then(Value::as_str), Some("question"), "nor on the floating island");
        // Once the memory has passed, a request T3 still lists is a question again.
        let past = std::time::Instant::now().checked_sub(ANSWERED_MEMORY + std::time::Duration::from_secs(1)).unwrap();
        bindings.answered.lock().unwrap().insert(card_id("voices", "r1"), past);
        sync_one(&root, &bindings, &fake, "voices").await.unwrap();
        assert_eq!(log.lock().unwrap().last().map(String::as_str), Some("t3:voices:r1"));
    }

    #[tokio::test]
    async fn sync_answer_and_settle_through_a_fake_thread() {
        let d = tempfile::tempdir().unwrap();
        let root = Root(d.path().join("fi"));
        let bindings = Bindings::load(None);
        root.put("voices", &obj(json!({"title": "Voices", "state": "running"}))).unwrap();
        bindings.bind("voices", "th");
        let fake = Fake { view: Mutex::new(view("waiting", 1, Some(q()))), answered: Mutex::new(vec![]) };
        assert!(!sync_one(&root, &bindings, &fake, "voices").await.unwrap());
        assert_eq!(root.read("voices").unwrap()["attention"], "question");
        let bright = [pick("q1", &["Bright"], None)];
        let line = answer(&root, &bindings, &fake, "voices", "r1", &bright).await.unwrap();
        assert_eq!(line, "The user answered 'Bright' to 'Which voice?' on the island 'Voices'; sent to T3 thread th.");
        assert_eq!(fake.answered.lock().unwrap()[0], ("th".into(), "r1".into(), bright.to_vec()));
        let o = root.read("voices").unwrap();
        assert_eq!((o["state"].as_str(), o.get("parts"), o.get("attention")), (Some("running"), None, None));
        // A stale click (the question already answered) is refused plainly.
        assert!(answer(&root, &bindings, &fake, "voices", "r1", &bright).await.unwrap_err().to_string().contains("no longer open"));
        *fake.view.lock().unwrap() = view("completed", 0, None);
        assert!(sync_one(&root, &bindings, &fake, "voices").await.unwrap());
        assert_eq!(root.read("voices").unwrap()["state"], "done");
        assert!(bindings.get("voices").is_some(), "a finished thread stays followed");
        // A steer starts a new run on the same thread (the user 15:19, "Mistral vs Heimdall"): the island follows it live.
        *fake.view.lock().unwrap() = view("running", 0, None);
        assert!(!sync_one(&root, &bindings, &fake, "voices").await.unwrap());
        let o = root.read("voices").unwrap();
        assert_eq!((o["state"].as_str(), o.get("ended")), (Some("running"), None), "no green check while it works again");
        assert_eq!(o["stage"], "Working");
    }

    #[tokio::test]
    async fn a_cancelled_tasks_island_settles_on_the_next_sync() {
        let d = tempfile::tempdir().unwrap();
        let h = crate::islands::Host::new(Root(d.path().to_path_buf()), None);
        task_island(&h, "th", "Ack lines", "").unwrap();
        let ended = ThreadView { ended_recently: true, ..view("completed", 0, None) };
        let fake = Fake { view: Mutex::new(ended.clone()), answered: Mutex::new(vec![]) };
        assert!(!sync_one(&h.root, &h.bindings, &fake, "task-ack-lines").await.unwrap());
        assert_eq!(h.root.read("task-ack-lines").unwrap()["stage"], "Starting", "before archiving: the refresher's to read");
        *fake.view.lock().unwrap() = ThreadView { archived: true, ..ended };
        assert!(sync_one(&h.root, &h.bindings, &fake, "task-ack-lines").await.unwrap());
        // Bug 25 Oct 23:26: archived and settled, the island leaves at once and unbinds.
        assert!(h.root.read("task-ack-lines").is_none(), "an archived task's island is removed");
        assert!(h.bindings.get("task-ack-lines").is_none());
        // A real failure stays for the user to see; a cancel (Stopped) goes.
        for (status, stays) in [("failed", true), ("interrupted", false)] {
            task_island(&h, "th2", "Grok CLI", "").unwrap();
            *fake.view.lock().unwrap() = ThreadView { archived: true, ..view(status, 0, None) };
            sync_one(&h.root, &h.bindings, &fake, "task-grok-cli").await.unwrap();
            assert_eq!(h.root.read("task-grok-cli").is_some(), stays, "{status}");
            let _ = h.root.remove("task-grok-cli");
            h.bindings.unbind("task-grok-cli");
        }
    }

    #[tokio::test]
    async fn an_archived_thread_running_again_keeps_its_island() {
        let d = tempfile::tempdir().unwrap();
        let h = crate::islands::Host::new(Root(d.path().to_path_buf()), None);
        task_island(&h, "th", "Ack lines", "").unwrap();
        let fake = Fake { view: Mutex::new(ThreadView { archived: true, ..view("running", 0, None) }), answered: Mutex::new(vec![]) };
        assert!(!sync_one(&h.root, &h.bindings, &fake, "task-ack-lines").await.unwrap());
        assert_eq!(h.root.read("task-ack-lines").unwrap()["state"], "running");
    }

    /// Bug note 2026-10-28T18-55-56: a stage written for one run stayed on the island while a send's new run did
    /// other work. A new run starts over at "Working"; the same run keeps the stage it was given.
    #[tokio::test]
    async fn a_new_run_drops_the_last_runs_stage() {
        let d = tempfile::tempdir().unwrap();
        let root = Root(d.path().join("fi"));
        let bindings = Bindings::load(None);
        root.put("nemo", &obj(json!({"title": "Nemotron", "state": "running", "stage": "Checkpoint download"}))).unwrap();
        bindings.bind("nemo", "th");
        let at = |status: &str, run: &str| ThreadView { run: run.into(), ..view(status, 0, None) };
        let fake = Fake { view: Mutex::new(at("running", "r1")), answered: Mutex::new(vec![]) };
        sync_one(&root, &bindings, &fake, "nemo").await.unwrap();
        assert_eq!(root.read("nemo").unwrap()["stage"], "Checkpoint download", "the same run keeps its stage");
        *fake.view.lock().unwrap() = ThreadView { ended_recently: true, ..at("completed", "r1") };
        sync_one(&root, &bindings, &fake, "nemo").await.unwrap();
        *fake.view.lock().unwrap() = at("running", "r2");
        sync_one(&root, &bindings, &fake, "nemo").await.unwrap();
        let o = root.read("nemo").unwrap();
        assert_eq!((o["state"].as_str(), o["stage"].as_str()), (Some("running"), Some("Working")), "a new run starts over");
        // The refresher's stage for the new run stays.
        root.patch("nemo", |o| { o.insert("stage".into(), json!("Quantising")); }).unwrap();
        sync_one(&root, &bindings, &fake, "nemo").await.unwrap();
        assert_eq!(root.read("nemo").unwrap()["stage"], "Quantising");
    }

    /// Code-driven islands (30 Oct): signals from the reducer, at a moment of a run that started at t=1000.
    fn signals(stage: &str) -> stages::Signals {
        let mut r = stages::Reducer::new("run-1", 1000.0);
        let at = |s: f64| chrono::DateTime::from_timestamp_millis(((1000.0 + s) * 1000.0) as i64).unwrap().to_rfc3339();
        r.item(&json!({"position": 1, "runId": "run-1", "type": "assistant_message", "text": "The build is running. Next a probe.", "updatedAt": at(20.0)}));
        r.item(&json!({"position": 2, "runId": "run-1", "type": "command_execution", "text": "$ cargo build -p app\n Compiling", "updatedAt": at(30.0)}));
        if stage == "Testing" { r.item(&json!({"position": 3, "runId": "run-1", "type": "command_execution", "text": "$ cargo test -p app\ntest result: ok. 12 passed", "updatedAt": at(400.0)})); }
        r.signals(1000.0 + 600.0)
    }

    #[test]
    fn with_signals_code_names_the_stage_clock_and_band_and_ends_at_once() {
        let island = obj(json!({"title": "Release", "state": "running", "stage": "Starting", "parts": [{"type": "line", "points": [1, 2], "islandAgent": true}]}));
        let v = ThreadView { signals: Some(signals("Building")), ..view("running", 0, None) };
        let (p, settled) = sync_patch(&island, &v);
        assert!(!settled);
        assert_eq!(p["stage"], "Building", "within the pass, no model");
        assert_eq!(p["started"], json!(1000.0), "the island clock is the run's");
        assert_eq!(p["summary"], "The build is running");
        let parts = p["parts"].as_array().unwrap();
        assert_eq!(parts[0]["islandAgent"], true, "the island agent's graphic stays, first");
        let band = parts.last().unwrap();
        assert!(is_band(band) && band["state"] == "running");
        assert_eq!(band["segments"].as_array().unwrap().last().unwrap(), &json!({"title": "Building", "secs": 570.0}), "the ribbon ends in the current stage");
        assert!(!p.contains_key("steps") && !p.contains_key("kv"), "round 3: no rail, no bookkeeping counters");
        // The island agent wrote this run's now line for this moment: code's first sentence steps back.
        let mut agent = island.clone();
        agent.insert("summary".into(), json!("Building the release"));
        agent.insert("summaryRun".into(), json!("run-1"));
        agent.insert("summaryStage".into(), json!("Preparing"));
        assert!(!sync_patch(&agent, &v).0.contains_key("summary"));
        // A question: Your answer, and the history ends in it.
        let q = ThreadView { signals: Some(signals("Building")), ..view("waiting", 1, Some(q())) };
        let (p, _) = sync_patch(&island, &q);
        assert_eq!((p["stage"].as_str(), p["attention"].as_str()), (Some("Your answer"), Some("question")));
        let parts = p["parts"].as_array().unwrap();
        assert_eq!(parts[parts.len() - 2]["t3q"], true, "the question text, then the band");
        assert_eq!(parts.last().unwrap()["segments"].as_array().unwrap().last().unwrap()["title"], "Your answer");
        // The turn ended with nothing open: done now, not after the hour; the history all done; no progress.
        let ended = ThreadView { ended_recently: true, signals: Some(signals("Testing")), ..view("completed", 0, None) };
        let (p, settled) = sync_patch(&island, &ended);
        assert_eq!((p["state"].as_str(), p["stage"].as_str(), settled), (Some("done"), Some("Done"), true));
        let band = p["parts"].as_array().unwrap().last().unwrap().clone();
        assert_eq!((band["state"].as_str(), band["segments"].as_array().unwrap().last().unwrap()["title"].as_str()), (Some("done"), Some("Testing")), "a done ribbon has no Done segment (the renderer ends it in a check)");
        assert!(!p.contains_key("progress") || p["progress"].is_null());
        // Failed: the ribbon ends in a red Failed stage.
        let (p, _) = sync_patch(&island, &ThreadView { signals: Some(signals("Testing")), ..view("failed", 0, None) });
        assert_eq!(p["parts"].as_array().unwrap().last().unwrap()["segments"].as_array().unwrap().last().unwrap()["title"], "Failed");
        // A background command it started has not reported back, or a sub-agent may still wait: still running.
        let mut bg = signals("Testing");
        bg.background_open = 1;
        let (p, settled) = sync_patch(&island, &ThreadView { ended_recently: true, signals: Some(bg), ..view("completed", 0, None) });
        assert_eq!((p.get("state"), p["stage"].as_str(), settled), (None, Some("Testing"), false), "still running, in the stage it held, never \"Background\": {p:?}");
        let (p, _) = sync_patch(&island, &ThreadView { ended_recently: true, recent_children: 1, signals: Some(signals("Testing")), ..view("completed", 0, None) });
        assert_eq!(p["stage"], "Sub-agents");
        // Without signals (the items unreadable this pass): the old rule, the hour is waited out.
        assert_eq!(sync_patch(&island, &ThreadView { ended_recently: true, ..view("completed", 0, None) }), (Map::new(), false));
        // Bug note 2026-11-03T22-49-42: the latest run's items show nothing open (a new wake run, past the hour), but
        // Heimdall's record of the task still has a background restore and its monitor running: not finished.
        let (p, settled) = sync_patch(&island, &ThreadView { background: 2, signals: Some(signals("Testing")), ..view("completed", 0, None) });
        let state = p.get("state").or(island.get("state")).and_then(Value::as_str);
        assert_eq!((state, p.get("stage").and_then(Value::as_str), settled), (Some("running"), Some("Testing"), false), "{p:?}");
        // Without signals: still running and not settled (the stage changes only with the state, as before); an island
        // that had said done goes back to running, Working (never "Background", bug note 2026-11-06T12-02-01).
        let (p, settled) = sync_patch(&island, &ThreadView { background: 1, ..view("completed", 0, None) });
        assert_eq!((p.get("state"), settled), (None, false), "{p:?}");
        let done = obj(json!({"title": "Release", "state": "done", "stage": "Done"}));
        let (p, settled) = sync_patch(&done, &ThreadView { background: 1, ..view("completed", 0, None) });
        assert_eq!((p.get("state").and_then(Value::as_str), p.get("stage").and_then(Value::as_str), settled), (Some("running"), Some("Working"), false), "{p:?}");
        // A run the plan refresher marked waiting on the user keeps that mark while its monitor runs.
        let picked = obj(json!({"title": "Release", "state": "waiting", "stage": "Your pick"}));
        assert_eq!(sync_patch(&picked, &ThreadView { background: 1, ..view("completed", 0, None) }), (Map::new(), true));
        // Once they end, the same view is done.
        let (p, settled) = sync_patch(&island, &ThreadView { background: 0, signals: Some(signals("Testing")), ..view("completed", 0, None) });
        assert_eq!((p.get("state").and_then(Value::as_str), settled), (Some("done"), true));
    }

    /// Review, 30 Oct: with Islands off, no quota or a failed End call, a done island kept the agent's running line.
    /// Code takes the line back once the moment it was written for is over, and writes its own at the end.
    #[test]
    fn code_takes_the_now_line_back_when_the_agents_moment_is_over() {
        let agent_line = |stage: &str| obj(json!({"title": "Release", "state": "running", "stage": "Testing", "summary": "Downloading the 9 GB voice weights",
            "summaryRun": "run-1", "summaryStage": stage}));
        let testing = ThreadView { signals: Some(signals("Testing")), ..view("running", 0, None) };
        assert!(!sync_patch(&agent_line("Testing"), &testing).0.contains_key("summary"), "its moment: the agent's line stands");
        let (p, _) = sync_patch(&agent_line("Downloading"), &testing);
        assert_eq!(p["summary"], "The build is running", "the stage moved on: code's line");
        assert!(p["summaryRun"].is_null() && p.contains_key("summaryRun"), "and the marker goes");
        let ended = ThreadView { signals: Some(signals("Testing")), ..view("completed", 0, None) };
        let (p, _) = sync_patch(&agent_line("Testing"), &ended);
        assert_eq!((p["state"].as_str(), p["summary"].as_str()), (Some("done"), Some("The build is running")), "no End call yet: code's own line at the end");
        let mut done = agent_line("end");
        done.insert("state".into(), json!("done"));
        done.insert("stage".into(), json!("Done"));
        assert!(!sync_patch(&done, &ended).0.contains_key("summary"), "the agent's end line stands");
        // Taking back a line code wrote before is written all the same (code's memory of its last write).
        let b = Bindings::load(None);
        let mut p1 = obj(json!({"summary": "The build is running"}));
        b.only_new("rel", &mut p1, &Map::new());
        let mut p2 = obj(json!({"summary": "The build is running", "summaryRun": null}));
        b.only_new("rel", &mut p2, &Map::new());
        assert!(p2.contains_key("summary"));
    }

    /// Bug note 2026-11-22T23-51-34, back on 24 Nov 01:54: code wrote a 100% bar on "Heimdall T3" at 20:17:59, Heimdall
    /// restarted 41 s later, and the new process dropped every clear as "a key code never set": the bar stood for
    /// hours while the thread ran tests and reviews. The first sync after a restart clears a bar code no longer measures.
    #[test]
    fn a_bar_from_before_a_restart_clears_once_code_no_longer_measures_it() {
        let on_disk = obj(json!({"title": "Heimdall T3", "state": "running", "stage": "Testing", "progress": 1.0}));
        let b = Bindings::load(None); // the process after the restart: no memory of the 20:17:59 write
        let mut p = obj(json!({"stage": "Sub-agents", "progress": null}));
        b.only_new("task-heimdall-t3-build", &mut p, &on_disk);
        assert!(p.contains_key("progress") && p["progress"].is_null(), "the stale bar is cleared: {p:?}");
        // Cleared once; the next sync has nothing to clear.
        let after = obj(json!({"title": "Heimdall T3", "state": "running", "stage": "Sub-agents"}));
        let mut p = obj(json!({"stage": "Sub-agents", "progress": null}));
        b.only_new("task-heimdall-t3-build", &mut p, &after);
        assert!(!p.contains_key("progress"));
        // A bar code measures again is written as before.
        let mut p = obj(json!({"progress": 0.4}));
        b.only_new("task-heimdall-t3-build", &mut p, &after);
        assert_eq!(p["progress"], json!(0.4));
        // An island with no bar after a restart: a clear stays a no-op.
        let b = Bindings::load(None);
        let mut p = obj(json!({"stage": "Testing", "progress": null}));
        b.only_new("other", &mut p, &after);
        assert!(!p.contains_key("progress"));
    }

    /// Bug notes 2026-11-21T20-08-01, 2026-11-20T18-17-04: a thread whose turn ended while its own sub-agents and
    /// background tasks run (T3 "waiting", settled to "completed" by the client) shows running, never "Your answer" or
    /// "Needs approval"; a real question still does.
    #[test]
    fn a_thread_waiting_on_its_own_sub_agents_runs_and_never_asks() {
        let t = json!({"status": "completed", "t3Status": "waiting", "pendingRequestCount": 0,
                       "pendingBackgroundTasks": [{"kind": "subagent"}, {"kind": "subagent"}, {"kind": "command"}]});
        assert_eq!(own_work(&t), (2, 1));
        assert_eq!(own_work(&json!({"status": "completed"})), (0, 0));
        assert_eq!(own_work(&json!({"status": "waiting", "pendingRequestCount": 1, "pendingBackgroundTasks": [{"kind": "subagent"}]})), (0, 0));
        let island = obj(json!({"state": "running", "stage": "Working"}));
        let v = ThreadView { working_children: 2, background: 1, ..view("completed", 0, None) };
        let (p, settled) = sync_patch(&island, &v);
        assert_eq!(p.get("state").and_then(Value::as_str).unwrap_or("running"), "running", "{p:?}");
        assert!(p.get("attention").is_none_or(Value::is_null) && !settled, "{p:?}");
        let was_asking = obj(json!({"state": "waiting", "stage": "Your answer", "attention": "question"}));
        let (p, _) = sync_patch(&was_asking, &v);
        assert_eq!((p["state"].as_str(), p["attention"].is_null()), (Some("running"), true), "a false wait clears: {p:?}");
        let (p, _) = sync_patch(&island, &view("waiting", 1, Some(q())));
        assert_eq!((p["state"].as_str(), p["attention"].as_str()), (Some("waiting"), Some("question")), "a real question still asks");
        // Bug note 2026-11-20T17-56-51: a real wait carries the link that opens its thread in T3; it goes with the wait.
        let link = Some("t3code://threads/env/mcp%3Aab".to_owned());
        let (p, _) = sync_patch(&island, &ThreadView { link: link.clone(), ..view("waiting", 1, Some(q())) });
        assert_eq!(p["t3link"], "t3code://threads/env/mcp%3Aab");
        let mut asked = island.clone();
        crate::islands::files::merge(&mut asked, &p);
        let (p, _) = sync_patch(&asked, &ThreadView { link, working_children: 1, ..view("completed", 0, None) });
        assert!(p["t3link"].is_null() && p.contains_key("t3link"), "{p:?}");
        assert!(!sync_patch(&island, &v).0.contains_key("t3link"), "nothing to clear: no key");
    }

    /// Bug note 2026-11-21T20-08-01: T3's word "waiting" with no question or approval found is never orange, counted
    /// leftover (an approval the hook answered) or not; a found approval is.
    #[test]
    fn the_word_waiting_alone_is_never_a_wait_on_owner() {
        let island = obj(json!({"state": "waiting", "stage": "Needs approval", "attention": "waiting"}));
        for v in [view("waiting", 0, None), ThreadView { stale_count: true, ..view("waiting", 1, None) }] {
            let (p, settled) = sync_patch(&island, &v);
            assert!(!settled);
            assert_eq!((p["state"].as_str(), p["attention"].is_null()), (Some("running"), true), "{v:?}: {p:?}");
        }
        // A background sub-agent's approval on a thread T3 calls "waiting", from the read to the island.
        let r = json!({"thread": {"status": "waiting", "activeRunId": null, "latestRunId": "r1", "pendingRequestCount": 1},
                       "recentRuns": [{"runId": "r1", "status": "completed"}]});
        let (run, status, pending, _) = current_state(&r);
        assert_eq!((status.as_str(), pending), ("waiting", 1));
        let mut found = ThreadView { run, ..view(&status, pending, None) };
        found.approval = approval_for(&found, Some(t3::ApprovalWait { run: "r1".into(), text: None, link: None }));
        assert!(found.approval.is_some(), "the recorded approval of a waiting thread is shown");
        assert_eq!(sync_patch(&obj(json!({"state": "running"})), &found).0["attention"], "waiting");
    }

    /// Review 22 Nov S6: a request T3 counts that no card of ours names (a sign-in refresh, an approval the pass
    /// has not recorded yet) stays orange and links to the thread; only a count checked stale reads Working.
    #[test]
    fn a_counted_request_without_a_card_needs_him() {
        let link = "t3code://threads/env/mcp%3Aab";
        for status in ["running", "waiting"] {
            let v = ThreadView { link: Some(link.into()), ..view(status, 1, None) };
            let island = obj(json!({"state": "running", "stage": "Building"}));
            let (p, settled) = sync_patch(&island, &v);
            assert!(!settled);
            assert_eq!((p["state"].as_str(), p["stage"].as_str(), p["attention"].as_str(), p["t3link"].as_str()), (Some("waiting"), Some("Needs you"), Some("waiting"), Some(link)), "{status}: {p:?}");
            let (p, _) = sync_patch(&island, &ThreadView { stale_count: true, ..v });
            assert!(p.get("attention").is_none_or(Value::is_null) && p.get("state").is_none(), "{status}, checked stale: {p:?}");
        }
        // A finished run's count is never his.
        let (p, _) = sync_patch(&obj(json!({"state": "running"})), &view("completed", 0, None));
        assert_eq!(p["state"], "done");
    }

    /// Re-review R1: T3's secret and link requests are items, outside its count. One of each, from the item to the
    /// island and back once answered.
    #[test]
    fn a_waiting_secret_or_link_card_needs_him() {
        let item = |kind: &str, status: &str| json!({"type": kind, "itemId": format!("i-{kind}"), "runId": "r1", "status": status});
        let link = "t3code://threads/env/mcp%3Aab";
        let shown = |cards: &[Value], status: &str| {
            let v = ThreadView { run: "r1".into(), link: Some(link.into()), card: card_waits(cards, "r1", status), ..view(status, 0, None) };
            let (p, settled) = sync_patch(&obj(json!({"state": "running", "stage": "Building"})), &v);
            (p.get("stage").and_then(Value::as_str) == Some("Needs you"), p.get("t3link").and_then(Value::as_str) == Some(link), settled)
        };
        for (kind, status) in [("secret_request", "running"), ("secret_request", "waiting"), ("link_request", "running"), ("link_request", "completed")] {
            let mut cards = vec![];
            remember_card(&mut cards, &item(kind, "waiting"));
            remember_card(&mut cards, &item(kind, "waiting"));
            assert_eq!(cards.len(), 1, "{kind}: once");
            assert_eq!(shown(&cards, status), (true, true, false), "{kind}, {status}");
            remember_card(&mut cards, &item(kind, "completed"));
            assert!(!shown(&cards, status).0, "{kind}: answered");
        }
        let mut cards = vec![];
        remember_card(&mut cards, &item("secret_request", "waiting"));
        assert!(!card_waits(&cards, "r1", "completed"), "a secret's run ended");
        assert!(!card_waits(&cards, "r2", "running"), "another run's secret");
        remember_card(&mut cards, &item("link_request", "waiting"));
        remember_card(&mut cards, &json!({"type": "user_message", "createdBy": "agent"}));
        assert!(card_waits(&cards, "r2", "completed"), "a link waits on, whatever an agent writes");
        remember_card(&mut cards, &json!({"type": "user_message", "createdBy": "user"}));
        assert!(!card_waits(&cards, "r2", "completed"), "he wrote in the thread: T3 stops asking");
    }

    /// Review, 30 Oct: working sub-agents are not "recent", so a completed parent whose children all worked was marked
    /// quiet, and the next pass skipped listing them and declared the job done.
    #[test]
    fn a_completed_thread_whose_sub_agents_all_work_is_never_quiet() {
        assert!(!settles_quiet(3, 0), "all children working");
        assert!(!settles_quiet(0, 1));
        assert!(settles_quiet(0, 0));
        // And the island stays running while they work.
        let island = obj(json!({"state": "running", "stage": "Sub-agents"}));
        let v = ThreadView { working_children: 3, signals: Some(signals("Building")), ..view("completed", 0, None) };
        let (p, settled) = sync_patch(&island, &v);
        assert!(!settled && p.get("state").is_none(), "{p:?}");
    }

    struct Coded { view: Mutex<ThreadView> }
    #[async_trait::async_trait]
    impl ThreadSource for Coded {
        async fn view(&self, _: &str) -> Result<ThreadView> { Ok(self.view.lock().unwrap().clone()) }
        async fn answer(&self, _: &str, _: &Question, _: &[Pick]) -> Result<()> { Ok(()) }
    }

    #[tokio::test]
    async fn code_writes_its_keys_only_when_they_change_and_hands_the_stored_picture_to_the_island_agent() {
        let d = tempfile::tempdir().unwrap();
        let root = Root(d.path().join("fi"));
        let bindings = Bindings::load(None);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        bindings.set_agent(Some(tx));
        root.put("rel", &obj(json!({"title": "Release", "state": "running", "summary": "Shipping 1.4"}))).unwrap();
        bindings.bind("rel", "th");
        let shot = d.path().join("shot.png");
        std::fs::write(&shot, b"\x89PNG\r\n\x1a\n0000000000").unwrap();
        let mut g = signals("Building");
        g.summary = None;
        g.pictures = vec!["/tmp/gone-already.png".into(), shot.to_string_lossy().into_owned()];
        let src = Coded { view: Mutex::new(ThreadView { run: "run-1".into(), signals: Some(g.clone()), ..view("running", 0, None) }) };
        sync_one(&root, &bindings, &src, "rel").await.unwrap();
        let o = root.read("rel").unwrap();
        assert_eq!(o["stage"], "Building");
        assert_eq!(o["summary"], "Shipping 1.4", "code has no line yet: the agent's stays");
        assert!(o.get("image").is_none(), "the island agent decides whether the picture is the moment's graphic");
        let snap = rx.try_recv().unwrap();
        let copy = snap.image.clone().unwrap();
        assert!(copy.starts_with(&root.0.join("pictures").to_string_lossy().into_owned()) && std::path::Path::new(&copy).is_file(), "copied into the islands folder: {copy}");
        assert_eq!((snap.island.as_str(), snap.state.as_str()), ("rel", "running"));
        // The main agent names the stage itself: it stands until code's stage changes.
        root.patch("rel", |o| { o.insert("stage".into(), json!("Final build")); }).unwrap();
        sync_one(&root, &bindings, &src, "rel").await.unwrap();
        assert_eq!(root.read("rel").unwrap()["stage"], "Final build");
        src.view.lock().unwrap().signals = Some(signals("Testing"));
        sync_one(&root, &bindings, &src, "rel").await.unwrap();
        let o = root.read("rel").unwrap();
        assert_eq!((o["stage"].as_str(), o["summary"].as_str()), (Some("Testing"), Some("The build is running")));
        assert_eq!(rx.try_recv().unwrap().image.as_deref(), Some(copy.as_str()), "the copy stays while the picture does");
        assert_eq!(rx.try_recv().unwrap().image, None, "signals without a picture offer none");
        // A new picture replaces the old copy; one picture per island in the store.
        let next = d.path().join("next.jpg");
        std::fs::write(&next, b"\xff\xd8\xff\xe0 0000000000").unwrap();
        let mut g = signals("Testing");
        g.pictures = vec![next.to_string_lossy().into_owned()];
        src.view.lock().unwrap().signals = Some(g);
        sync_one(&root, &bindings, &src, "rel").await.unwrap();
        assert!(rx.try_recv().unwrap().image.unwrap().ends_with(".jpg"));
        assert_eq!(std::fs::read_dir(root.0.join("pictures")).unwrap().count(), 1, "the older copy went");
    }

    /// islands1204 (seen live on two islands): a thread T3 calls completed while its Claude session still
    /// works reads running, so its island never turns done and retires mid-turn; archived or idle sessions as before.
    #[test]
    fn a_completed_thread_whose_session_still_works_reads_running() {
        assert_eq!(session_status("completed".into(), false, || true), "running");
        assert_eq!(session_status("completed".into(), false, || false), "completed");
        assert_eq!(session_status("completed".into(), true, || panic!("archived: not asked")), "completed");
        assert_eq!(session_status("running".into(), false, || panic!("running: not asked")), "running");
        assert_eq!(session_status("failed".into(), false, || panic!("failed: not asked")), "failed");
        // Running, it is not done, so the retire clock never starts.
        let mut c = DoneClock::default();
        assert!(!c.step(false, true, false, true, std::time::Duration::from_secs(600)));
    }

    #[test]
    fn a_done_island_leaves_after_two_shown_minutes_or_half_a_minute_after_owner_opened_it() {
        // Bug note 2026-11-06T12-02-01: done islands piled up beside the running ones for ten minutes.
        use std::time::Duration as D;
        let m = D::from_secs(60);
        let mut c = DoneClock::default();
        // Hidden time and running time do not count.
        assert!(!c.step(true, false, false, false, 30 * m));
        assert!(!c.step(false, true, false, false, 30 * m));
        assert!(!c.step(true, true, false, false, m));
        assert!(!c.step(true, true, false, false, D::from_secs(59)));
        assert!(c.step(true, true, false, false, D::from_secs(1)), "two minutes shown closed");
        // Opened: never while open; half a minute after he closes it.
        let mut c = DoneClock::default();
        assert!(!c.step(true, true, true, false, 20 * m));
        assert!(!c.step(true, true, false, false, D::from_secs(20)));
        assert!(c.step(true, true, false, false, D::from_secs(10)));
        // Back to running resets it.
        let mut c = DoneClock::default();
        assert!(!c.step(true, true, false, false, D::from_secs(110)));
        assert!(!c.step(false, true, false, false, m));
        assert!(!c.step(true, true, false, false, D::from_secs(110)));
    }

    /// Bug note 2026-11-13T12-27-46: once the result was told, a done island leaves a minute later, the user present or
    /// not (he was on a call, so no shown time counted and it stayed 20 minutes); never while he has it open.
    #[test]
    fn a_told_result_closes_its_done_island_a_minute_later_whatever_owner_could_see() {
        use std::time::Duration as D;
        let s = D::from_secs(15);
        // Away or hidden the whole time (shown false): the told grace still counts.
        let mut c = DoneClock::default();
        assert!(!c.step(true, false, false, false, 10 * 60 * s), "untold and unseen: it stays");
        assert!(!c.step(true, false, false, true, s), "the grace starts at the first tick it is done and told");
        for _ in 0..3 { assert!(!c.step(true, false, false, true, s)) }
        assert!(c.step(true, false, false, true, s), "{RESULT_GRACE:?} after the result was told");
        // Told while still running: the grace starts only once it is done.
        let mut c = DoneClock::default();
        assert!(!c.step(false, true, false, true, 10 * s));
        assert!(!c.step(true, false, false, true, s));
        assert!(!c.step(true, false, false, true, D::from_secs(59)));
        assert!(c.step(true, false, false, true, D::from_secs(1)));
        // Open on screen: never leaves, and the grace starts again when he closes it.
        let mut c = DoneClock::default();
        assert!(!c.step(true, true, true, true, 10 * 60 * s));
        assert!(!c.step(true, true, false, true, D::from_secs(29)));
        assert!(c.step(true, true, false, true, D::from_secs(1)), "half a minute after he closed it (the opened rule)");
        // A new run resets it.
        let mut c = DoneClock::default();
        assert!(!c.step(true, false, false, true, D::from_secs(50)));
        assert!(!c.step(false, false, false, true, s));
        assert!(!c.step(true, false, false, true, D::from_secs(50)));
        assert!(!c.step(true, false, false, true, D::from_secs(9)));
    }

    /// Bug note 2026-11-13T12-27-46: the fake-clock path through `Retire`: the user away (hidden), the task's result told,
    /// the island leaves after the grace; a result told before the island's run started does not count; a viewer
    /// island is never bound, so it stays.
    #[test]
    fn retire_closes_a_told_done_island_after_the_grace_even_while_owner_is_away() {
        let d = tempfile::tempdir().unwrap();
        let h = crate::islands::Host::new(Root(d.path().to_path_buf()), None);
        h.root.put("task-told", &obj(json!({"title": "Voice isolation", "state": "done", "started": 1000.0}))).unwrap();
        h.bindings.bind("task-told", "th-told");
        h.root.put("task-old", &obj(json!({"title": "Old result", "state": "done", "started": 1000.0}))).unwrap();
        h.bindings.bind("task-old", "th-old");
        h.root.put("view-report.html", &obj(json!({"title": "Report", "preset": "viewer", "path": "/tmp/r.html"}))).unwrap();
        let state = json!({"islands": {"task-told": {"open": false}, "task-old": {"open": false}, "view-report.html": {"open": true}}});
        crate::islands::files::write_atomic(&h.root.state(), &state).unwrap();
        h.bindings.told("th-told", 1200.0);
        h.bindings.told("th-old", 900.0);
        let mut r = Retire::default();
        let tick = std::time::Duration::from_secs(15);
        for _ in 0..4 { assert!(r.tick(&h.root, &h.bindings, || true, tick).is_empty(), "within the grace") }
        assert_eq!(r.tick(&h.root, &h.bindings, || true, tick), vec![("task-told".to_string(), "th-told".to_string())]);
        assert!(h.root.read("task-told").is_none() && h.bindings.get("task-told").is_none());
        for _ in 0..40 { assert!(r.tick(&h.root, &h.bindings, || true, tick).is_empty()) }
        assert!(h.root.read("task-old").is_some(), "an earlier run's result does not close the current run's island");
        assert!(h.root.read("view-report.html").is_some(), "a viewer stays until User closes it");
    }

    /// Bug notes 2026-12-05T13-15-12 and 18-37-42 ("the island attached to the thread for the worker
    /// ... should have closed itself long ago. The report itself should stay."): a task whose turn ended inside the hour,
    /// with recent sub-agents and Heimdall's background record still counting, is held running until its result is
    /// told; told, it is done at once and leaves within `RESULT_GRACE`. A viewer island stays.
    #[tokio::test]
    async fn a_told_task_island_is_done_and_leaves_within_a_minute_and_the_report_stays() {
        let d = tempfile::tempdir().unwrap();
        let h = crate::islands::Host::new(Root(d.path().to_path_buf()), None);
        task_island(&h, "th-task", "Energy report", "").unwrap();
        h.root.put("view-energy.html", &obj(json!({"title": "Energy", "preset": "viewer", "path": "/tmp/energy.html"}))).unwrap();
        crate::islands::files::write_atomic(&h.root.state(), &json!({"islands": {"task-energy-report": {"open": false}, "view-energy.html": {"open": true}}})).unwrap();
        // The hour's guesses only: recent sub-agents and a turn that ended recently (real background work is another
        // matter: `background_work_keeps_a_told_island_running_until_it_really_ends`).
        let ended = ThreadView { run: "r1".into(), run_started: Some(1000.0), ended_recently: true, recent_children: 1, signals: Some(signals("Testing")), ..view("completed", 0, None) };
        let fake = Fake { view: Mutex::new(ended), answered: Mutex::new(vec![]) };
        sync_one(&h.root, &h.bindings, &fake, "task-energy-report").await.unwrap();
        assert_eq!(h.root.read("task-energy-report").unwrap()["state"], "running", "not told yet: the hour's holds still apply");
        h.bindings.told("th-task", 1500.0);
        assert!(sync_one(&h.root, &h.bindings, &fake, "task-energy-report").await.unwrap(), "told: settled");
        let o = h.root.read("task-energy-report").unwrap();
        assert_eq!((o["state"].as_str(), o["stage"].as_str()), (Some("done"), Some("Done")));
        let mut r = Retire::default();
        let tick = std::time::Duration::from_secs(15);
        for _ in 0..4 { assert!(r.tick(&h.root, &h.bindings, || false, tick).is_empty(), "within the grace") }
        assert_eq!(r.tick(&h.root, &h.bindings, || false, tick), vec![("task-energy-report".to_string(), "th-task".to_string())]);
        assert!(h.root.read("task-energy-report").is_none(), "gone a minute after it was told");
        assert!(h.root.read("view-energy.html").is_some(), "the report's viewer stays");
        // Sub-agents T3 still counts at work are the job going on: told or not, it runs.
        task_island(&h, "th-subs", "Subs", "").unwrap();
        let fake = Fake { view: Mutex::new(ThreadView { run: "r1".into(), run_started: Some(1000.0), working_children: 1, ..view("completed", 0, None) }), answered: Mutex::new(vec![]) };
        h.bindings.told("th-subs", 1500.0);
        sync_one(&h.root, &h.bindings, &fake, "task-subs").await.unwrap();
        assert_eq!(h.root.read("task-subs").unwrap()["state"], "running");
    }

    /// The same for a crewmate (task-heimdall-t3 stayed "Committing" after its turns at 13:14 and 18:38 on 5 Dec): its
    /// thread never closes or archives, yet its island drops once a turn is told. A result told for an earlier turn
    /// never ends a later one: the new turn's island runs until its own result is told.
    #[tokio::test]
    async fn a_crewmate_island_drops_between_turns_and_an_old_told_never_ends_a_new_turn() {
        let d = tempfile::tempdir().unwrap();
        let h = crate::islands::Host::new(Root(d.path().to_path_buf()), None);
        crate::islands::files::write_atomic(&h.root.state(), &json!({"islands": {"task-heimdall-t3": {"open": false}}})).unwrap();
        // Turn 1 told at 1500; turn 2 started at 2000 and is still held by the hour's guesses.
        h.root.put("task-heimdall-t3", &obj(json!({"title": "Heimdall T3", "state": "running", "stage": "Committing", "started": 900.0}))).unwrap();
        h.bindings.bind("task-heimdall-t3", "th-crew");
        h.bindings.told("th-crew", 1500.0);
        let turn = |run: &str, started: f64| ThreadView { run: run.into(), run_started: Some(started), ended_recently: true, ..view("completed", 0, None) };
        let fake = Fake { view: Mutex::new(turn("r2", 2000.0)), answered: Mutex::new(vec![]) };
        sync_one(&h.root, &h.bindings, &fake, "task-heimdall-t3").await.unwrap();
        assert_eq!(h.root.read("task-heimdall-t3").unwrap()["state"], "running", "turn 1's told does not end turn 2");
        // Turn 2 told: done, and the island leaves within the grace though the thread stays open.
        h.bindings.told("th-crew", 2600.0);
        sync_one(&h.root, &h.bindings, &fake, "task-heimdall-t3").await.unwrap();
        assert_eq!(h.root.read("task-heimdall-t3").unwrap()["state"], "done");
        let mut r = Retire::default();
        let gone: Vec<_> = (0..5).flat_map(|_| r.tick(&h.root, &h.bindings, || false, std::time::Duration::from_secs(15))).collect();
        assert_eq!(gone, vec![("task-heimdall-t3".to_string(), "th-crew".to_string())]);
        assert!(h.root.read("task-heimdall-t3").is_none() && h.bindings.get("task-heimdall-t3").is_none());
        // A view with no run start falls back to the island's own start.
        h.root.put("task-crew2", &obj(json!({"title": "Crew 2", "state": "running", "started": 3000.0}))).unwrap();
        h.bindings.bind("task-crew2", "th-crew2");
        h.bindings.told("th-crew2", 2900.0);
        let fake = Fake { view: Mutex::new(ThreadView { run_started: None, ..turn("r1", 0.0) }), answered: Mutex::new(vec![]) };
        sync_one(&h.root, &h.bindings, &fake, "task-crew2").await.unwrap();
        assert_ne!(h.root.read("task-crew2").unwrap()["state"], "done", "told before this island's run started");
    }

    // ---- bug note 2026-12-07T14-32-33: background work keeps the job island up; when it should end ----
    /// A bound island for `thread`, its file and binding, as `task_island` makes it.
    fn job(h: &crate::islands::Host, id: &str, thread: &str) {
        h.root.put(id, &obj(json!({"title": "Job", "state": "running", "stage": "Working", "started": 900.0, "thread": thread}))).unwrap();
        h.bindings.bind(id, thread);
        let mut state = h.root.screen_state();
        state.entry("islands").or_insert_with(|| json!({}))[id] = json!({"open": false});
        crate::islands::files::write_atomic(&h.root.state(), &Value::Object(state)).unwrap();
    }
    fn state_of(h: &crate::islands::Host, id: &str) -> (String, String) {
        let o = h.root.read(id).unwrap();
        (o["state"].as_str().unwrap_or("").to_owned(), o["stage"].as_str().unwrap_or("").to_owned())
    }
    /// Retire ticks of 15 s for `secs`: the islands that left.
    fn retire_for(h: &crate::islands::Host, r: &mut Retire, secs: u64) -> Vec<(String, String)> {
        (0..secs / 15).flat_map(|_| r.tick(&h.root, &h.bindings, || false, std::time::Duration::from_secs(15))).collect()
    }
    fn ended_with(background: u64) -> ThreadView {
        ThreadView { run: "r1".into(), run_started: Some(1000.0), ended_recently: true, background, ..view("completed", 0, None) }
    }

    /// The job-search task (mcp:98d61e64, 7 Dec 14:31) said "completed" while `jobboard refresh --full` and a second
    /// command still ran: told, it stays running through every Retire tick while any of them runs, and is done, then
    /// gone within the grace, only once the last one ended. Several commands count as one job.
    #[tokio::test]
    async fn background_work_keeps_a_told_island_running_until_it_really_ends() {
        let d = tempfile::tempdir().unwrap();
        let h = crate::islands::Host::new(Root(d.path().to_path_buf()), None);
        job(&h, "task-job-search", "th-jobs");
        h.bindings.told("th-jobs", 1500.0);
        let fake = Fake { view: Mutex::new(ended_with(2)), answered: Mutex::new(vec![]) };
        let mut r = Retire::default();
        for n in [2, 1] {
            *fake.view.lock().unwrap() = ended_with(n);
            assert!(!sync_one(&h.root, &h.bindings, &fake, "task-job-search").await.unwrap(), "{n} running: not settled");
            assert_eq!(state_of(&h, "task-job-search").0, "running", "{n} background commands run");
            assert!(retire_for(&h, &mut r, 300).is_empty(), "never retired while work runs");
        }
        // With signals the same holds, and the stage is the work's own, never Done.
        *fake.view.lock().unwrap() = ThreadView { signals: Some(signals("Building")), ..ended_with(1) };
        sync_one(&h.root, &h.bindings, &fake, "task-job-search").await.unwrap();
        assert_ne!(state_of(&h, "task-job-search"), ("done".into(), "Done".into()));
        assert_eq!(state_of(&h, "task-job-search").0, "running");
        // The last command ended: done, and gone within the grace.
        *fake.view.lock().unwrap() = ended_with(0);
        assert!(sync_one(&h.root, &h.bindings, &fake, "task-job-search").await.unwrap());
        assert_eq!(state_of(&h, "task-job-search"), ("done".into(), "Done".into()));
        assert_eq!(retire_for(&h, &mut r, 90), vec![("task-job-search".to_string(), "th-jobs".to_string())]);
    }

    /// The work it left running was killed (T3 restarted the session, or the session moved to another account): not
    /// finished, so Stopped, and it stays for the user to see instead of leaving as done. While another command still
    /// runs, the job still runs.
    #[tokio::test]
    async fn killed_background_work_ends_the_island_stopped_not_done() {
        let d = tempfile::tempdir().unwrap();
        let h = crate::islands::Host::new(Root(d.path().to_path_buf()), None);
        job(&h, "task-bench", "th-bench");
        h.bindings.told("th-bench", 1500.0);
        let fake = Fake { view: Mutex::new(ThreadView { killed: 1, ..ended_with(1) }), answered: Mutex::new(vec![]) };
        sync_one(&h.root, &h.bindings, &fake, "task-bench").await.unwrap();
        assert_eq!(state_of(&h, "task-bench").0, "running", "one killed, one still running");
        *fake.view.lock().unwrap() = ThreadView { killed: 1, ..ended_with(0) };
        assert!(sync_one(&h.root, &h.bindings, &fake, "task-bench").await.unwrap());
        assert_eq!(state_of(&h, "task-bench"), ("failed".into(), "Stopped".into()));
        let mut r = Retire::default();
        assert!(retire_for(&h, &mut r, 600).is_empty(), "a stopped job stays for the user");
        assert!(h.root.read("task-bench").is_some());
    }

    /// A crewmate's turn (the Heimdall app crewmate's install, mcp:d6f3af54, 7 Dec 14:31): its thread never closes,
    /// its turn was told with the build still running in the background; the island runs until the build ends, then
    /// drops between turns as before. The next turn's island runs again.
    #[tokio::test]
    async fn a_crewmate_island_stays_up_while_its_install_builds_in_the_background() {
        let d = tempfile::tempdir().unwrap();
        let h = crate::islands::Host::new(Root(d.path().to_path_buf()), None);
        job(&h, "task-heimdall-app", "th-crew");
        h.bindings.told("th-crew", 1500.0);
        let fake = Fake { view: Mutex::new(ended_with(1)), answered: Mutex::new(vec![]) };
        let mut r = Retire::default();
        sync_one(&h.root, &h.bindings, &fake, "task-heimdall-app").await.unwrap();
        assert_eq!(state_of(&h, "task-heimdall-app").0, "running");
        assert!(retire_for(&h, &mut r, 600).is_empty());
        *fake.view.lock().unwrap() = ended_with(0);
        sync_one(&h.root, &h.bindings, &fake, "task-heimdall-app").await.unwrap();
        assert_eq!(state_of(&h, "task-heimdall-app").0, "done");
        assert_eq!(retire_for(&h, &mut r, 90).len(), 1);
    }

    /// A task resumed after its thread failed: the failed island follows the new run (running), keeps running while
    /// that run's background work goes on after its told turn, and is done when it ends.
    #[tokio::test]
    async fn a_task_resumed_after_its_thread_failed_runs_again_through_its_background_work() {
        let d = tempfile::tempdir().unwrap();
        let h = crate::islands::Host::new(Root(d.path().to_path_buf()), None);
        job(&h, "task-resume", "th-resume");
        let fake = Fake { view: Mutex::new(ThreadView { run: "r1".into(), run_started: Some(1000.0), ..view("failed", 0, None) }), answered: Mutex::new(vec![]) };
        sync_one(&h.root, &h.bindings, &fake, "task-resume").await.unwrap();
        assert_eq!(state_of(&h, "task-resume"), ("failed".into(), "Failed".into()));
        *fake.view.lock().unwrap() = ThreadView { run: "r2".into(), run_started: Some(2000.0), ..view("running", 0, None) };
        sync_one(&h.root, &h.bindings, &fake, "task-resume").await.unwrap();
        assert_eq!(state_of(&h, "task-resume").0, "running", "the resumed run");
        h.bindings.told("th-resume", 2500.0);
        *fake.view.lock().unwrap() = ThreadView { run: "r2".into(), run_started: Some(2000.0), background: 1, ..view("completed", 0, None) };
        sync_one(&h.root, &h.bindings, &fake, "task-resume").await.unwrap();
        assert_eq!(state_of(&h, "task-resume").0, "running", "told, its background work still runs");
        *fake.view.lock().unwrap() = ThreadView { run: "r2".into(), run_started: Some(2000.0), ..view("completed", 0, None) };
        sync_one(&h.root, &h.bindings, &fake, "task-resume").await.unwrap();
        assert_eq!(state_of(&h, "task-resume").0, "done");
    }

    /// T3 restarting: while T3 cannot be read the island stays as it was (running, never done); a Heimdall restart
    /// keeps the binding (`islands-bindings.json`), so the island goes on following its thread; the restart killed the
    /// session's background work, so it ends Stopped.
    #[tokio::test]
    async fn a_t3_restart_neither_ends_nor_loses_a_running_job_island() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("islands-bindings.json");
        let h = crate::islands::Host::new(Root(d.path().join("islands")), Some(file.clone()));
        job(&h, "task-refresh", "th-refresh");
        h.bindings.told("th-refresh", 1500.0);
        let fake = Fake { view: Mutex::new(ended_with(1)), answered: Mutex::new(vec![]) };
        sync_one(&h.root, &h.bindings, &fake, "task-refresh").await.unwrap();
        assert!(sync_one(&h.root, &h.bindings, &Gone("T3 is not running (connection refused)"), "task-refresh").await.is_err());
        assert_eq!(state_of(&h, "task-refresh").0, "running", "an unreadable T3 changes nothing");
        // Heimdall restarts too: the binding is read back from its file.
        let again = crate::islands::Host::new(Root(d.path().join("islands")), Some(file));
        assert_eq!(again.bindings.get("task-refresh").map(|b| b.thread), Some("th-refresh".to_string()));
        *fake.view.lock().unwrap() = ended_with(1);
        sync_one(&again.root, &again.bindings, &fake, "task-refresh").await.unwrap();
        assert_eq!(state_of(&again, "task-refresh").0, "running");
        *fake.view.lock().unwrap() = ThreadView { killed: 1, ..ended_with(0) };
        sync_one(&again.root, &again.bindings, &fake, "task-refresh").await.unwrap();
        assert_eq!(state_of(&again, "task-refresh"), ("failed".into(), "Stopped".into()));
    }

    /// A session moved to another account: the move restarts the session and kills what it left running, so the
    /// island says Stopped; the turn the move starts runs as a new run, and that run's own told end is done (the kill
    /// came before its turn ended, so it no longer counts).
    #[tokio::test]
    async fn a_session_moved_to_another_account_stops_then_follows_its_next_turn() {
        let d = tempfile::tempdir().unwrap();
        let h = crate::islands::Host::new(Root(d.path().to_path_buf()), None);
        job(&h, "task-moved", "th-moved");
        h.bindings.told("th-moved", 1500.0);
        let fake = Fake { view: Mutex::new(ThreadView { killed: 1, ..ended_with(0) }), answered: Mutex::new(vec![]) };
        sync_one(&h.root, &h.bindings, &fake, "task-moved").await.unwrap();
        assert_eq!(state_of(&h, "task-moved"), ("failed".into(), "Stopped".into()));
        *fake.view.lock().unwrap() = ThreadView { run: "r2".into(), run_started: Some(3000.0), new_run: true, ..view("running", 0, None) };
        sync_one(&h.root, &h.bindings, &fake, "task-moved").await.unwrap();
        assert_eq!(state_of(&h, "task-moved").0, "running", "the moved session's next turn");
        h.bindings.told("th-moved", 3600.0);
        *fake.view.lock().unwrap() = ThreadView { run: "r2".into(), run_started: Some(3000.0), killed: 0, ..view("completed", 0, None) };
        sync_one(&h.root, &h.bindings, &fake, "task-moved").await.unwrap();
        assert_eq!(state_of(&h, "task-moved").0, "done");
    }

    /// An island the user closed by hand stays closed while the job's background work runs on: unbound, never written
    /// again by the sync.
    #[tokio::test]
    async fn an_island_closed_by_hand_stays_closed_while_its_work_runs() {
        let d = tempfile::tempdir().unwrap();
        let h = crate::islands::Host::new(Root(d.path().to_path_buf()), None);
        job(&h, "task-closed", "th-closed");
        let fake = Fake { view: Mutex::new(ended_with(1)), answered: Mutex::new(vec![]) };
        sync_one(&h.root, &h.bindings, &fake, "task-closed").await.unwrap();
        std::fs::remove_file(h.root.file("task-closed")).unwrap();
        assert!(sync_one(&h.root, &h.bindings, &fake, "task-closed").await.unwrap(), "unbound");
        assert!(h.bindings.get("task-closed").is_none());
        assert!(!sync_one(&h.root, &h.bindings, &fake, "task-closed").await.unwrap());
        assert!(h.root.read("task-closed").is_none(), "not brought back");
    }

    /// When the job should end: the agent's own estimate when its message gives one ("about 5.5 hours", counted from
    /// when it said it), then its measured progress once two counts are far enough apart (updated as it moves),
    /// past runs of its commands when nothing else does, nothing without a basis, and nothing once it is done.
    #[tokio::test]
    async fn a_running_island_shows_an_estimated_end_only_with_a_basis_and_updates_it() {
        let d = tempfile::tempdir().unwrap();
        let h = crate::islands::Host::new(Root(d.path().to_path_buf()), None);
        job(&h, "task-eta", "th-eta");
        h.bindings.told("th-eta", 1500.0);
        let at = |s: f64| chrono::DateTime::from_timestamp_millis(((1000.0 + s) * 1000.0) as i64).unwrap().to_rfc3339();
        let mut r = stages::Reducer::new("r1", 1000.0);
        r.item(&json!({"position": 1, "runId": "r1", "type": "command_execution", "text": "$ jobboard refresh --full\nCommand running in background with ID: b1", "updatedAt": at(10.0)}));
        r.item(&json!({"position": 2, "runId": "r1", "type": "assistant_message", "text": "The full refresh takes about 5.5 hours; I'll report when it exits.", "updatedAt": at(20.0)}));
        let fake = Fake { view: Mutex::new(ThreadView { signals: Some(r.signals(1600.0)), ..ended_with(1) }), answered: Mutex::new(vec![]) };
        sync_one(&h.root, &h.bindings, &fake, "task-eta").await.unwrap();
        let o = h.root.read("task-eta").unwrap();
        assert_eq!(o["state"], "running");
        assert_eq!((o["eta"].as_f64(), o["etaBasis"].as_str()), (Some(crate::islands::eta::round(1020.0 + 5.5 * 3600.0, 1600.0)), Some("stated")));
        // Its counts: step 1,000 of 4,000 then 2,000 of 4,000 a thousand seconds later: the rate gives the end.
        r.item(&json!({"position": 3, "runId": "r1", "type": "assistant_message", "text": "Scoring: step 1,000 of 4,000.", "updatedAt": at(2000.0)}));
        r.item(&json!({"position": 4, "runId": "r1", "type": "assistant_message", "text": "Scoring: step 2,000 of 4,000.", "updatedAt": at(3000.0)}));
        *fake.view.lock().unwrap() = ThreadView { signals: Some(r.signals(1000.0 + 3100.0)), ..ended_with(1) };
        sync_one(&h.root, &h.bindings, &fake, "task-eta").await.unwrap();
        let o = h.root.read("task-eta").unwrap();
        assert_eq!((o["eta"].as_f64(), o["etaBasis"].as_str()), (Some(crate::islands::eta::round(1000.0 + 5000.0, 4100.0)), Some("progress")));
        assert_eq!(o["progress"].as_f64(), Some(0.5));
        // Without signals, only past runs of its commands give one; with none, nothing.
        let soon = now_epoch() + 1800.0;
        *fake.view.lock().unwrap() = ThreadView { history_eta: Some(soon), ..ended_with(1) };
        sync_one(&h.root, &h.bindings, &fake, "task-eta").await.unwrap();
        let o = h.root.read("task-eta").unwrap();
        assert_eq!((o["eta"].as_f64(), o["etaBasis"].as_str()), (Some(crate::islands::eta::round(soon, now_epoch())), Some("history")));
        *fake.view.lock().unwrap() = ended_with(1);
        sync_one(&h.root, &h.bindings, &fake, "task-eta").await.unwrap();
        assert!(h.root.read("task-eta").unwrap().get("eta").is_none_or(Value::is_null), "no basis, no estimate");
        // Done: no estimate.
        *fake.view.lock().unwrap() = ThreadView { history_eta: Some(soon), ..ended_with(0) };
        sync_one(&h.root, &h.bindings, &fake, "task-eta").await.unwrap();
        let o = h.root.read("task-eta").unwrap();
        assert_eq!(o["state"], "done");
        assert!(o.get("eta").is_none_or(Value::is_null) && o.get("etaBasis").is_none_or(Value::is_null));
    }
    // ---- end bug note 2026-12-07T14-32-33 ----

    /// Cleanup 14 Nov (ISL-17): with no island bound, a tick asks nothing (no idle query, no state.json), and a clock
    /// left from an unbound island is gone, so a later binding of the same id starts afresh.
    #[test]
    fn retire_with_nothing_bound_asks_nothing() {
        let d = tempfile::tempdir().unwrap();
        let h = crate::islands::Host::new(Root(d.path().to_path_buf()), None);
        let mut r = Retire::default();
        assert!(r.tick(&h.root, &h.bindings, || panic!("idle queried with nothing bound"), DONE_SHOWN_FOR).is_empty());
        h.root.put("task-a", &obj(json!({"title": "T", "state": "done"}))).unwrap();
        h.bindings.bind("task-a", "th-a");
        crate::islands::files::write_atomic(&h.root.state(), &json!({"islands": {"task-a": {"open": false}}})).unwrap();
        let half = DONE_SHOWN_FOR / 2;
        assert!(r.tick(&h.root, &h.bindings, || false, half).is_empty(), "half the time shown");
        h.bindings.unbind("task-a");
        assert!(r.tick(&h.root, &h.bindings, || panic!("idle queried with nothing bound"), half).is_empty());
        h.bindings.bind("task-a", "th-a");
        assert!(r.tick(&h.root, &h.bindings, || false, half).is_empty(), "its clock started again on the new binding");
        assert_eq!(r.tick(&h.root, &h.bindings, || false, half).len(), 1);
    }

    #[test]
    fn retire_removes_only_done_islands_owner_could_see() {
        let d = tempfile::tempdir().unwrap();
        let h = crate::islands::Host::new(Root(d.path().to_path_buf()), None);
        for (id, state) in [("task-a", "done"), ("task-b", "failed"), ("task-c", "done"), ("task-d", "running")] {
            h.root.put(id, &obj(json!({"title": "T", "state": state}))).unwrap();
            h.bindings.bind(id, &format!("th-{id}"));
        }
        // task-c is not on screen yet (the helper has not drawn it).
        let state = json!({"islands": {"task-a": {"open": false}, "task-b": {"open": false}, "task-d": {"open": false}}});
        crate::islands::files::write_atomic(&h.root.state(), &state).unwrap();
        let mut r = Retire::default();
        let ten = DONE_SHOWN_FOR;
        assert!(r.tick(&h.root, &h.bindings, || true, ten).is_empty(), "hidden: nothing counts");
        assert_eq!(r.tick(&h.root, &h.bindings, || false, ten), vec![("task-a".to_string(), "th-task-a".to_string())], "with its thread, for the archive");
        assert!(h.root.read("task-a").is_none() && h.bindings.get("task-a").is_none());
        for id in ["task-b", "task-c", "task-d"] { assert!(h.root.read(id).is_some(), "{id} stays") }
    }

    /// Records which threads were handed over for archiving.
    #[derive(Default)]
    struct Clears { calls: Mutex<Vec<String>> }
    #[async_trait::async_trait]
    impl ThreadSource for Clears {
        async fn view(&self, _: &str) -> Result<ThreadView> { Ok(view("completed", 0, None)) }
        async fn answer(&self, _: &str, _: &Question, _: &[Pick]) -> Result<()> { Ok(()) }
        async fn cleared(&self, thread: &str) -> Result<Vec<String>> { self.calls.lock().unwrap().push(thread.into()); Ok(vec![]) }
    }

    /// a job island the user closed hands its thread over for archiving; while another island still
    /// shows the same thread, nothing is handed over.
    #[tokio::test]
    async fn a_cleared_job_island_hands_its_thread_over_unless_another_island_shows_it() {
        let bindings = Bindings::load(None);
        let src = Clears::default();
        island_cleared(&bindings, &src, "th-1").await;
        assert_eq!(*src.calls.lock().unwrap(), vec!["th-1".to_string()]);
        bindings.bind("voices-detail", "th-2");
        island_cleared(&bindings, &src, "th-2").await;
        assert_eq!(src.calls.lock().unwrap().len(), 1, "still shown on 'voices-detail'");
    }

    #[test]
    fn islands_naming_a_thread_are_adopted_by_the_binding() {
        let d = tempfile::tempdir().unwrap();
        let root = Root(d.path().to_path_buf());
        let bindings = Bindings::load(None);
        root.put("mistral", &obj(json!({"title": "Mistral vs Heimdall", "state": "done", "thread": {"id": "mcp:3bf4", "title": "x"}}))).unwrap();
        root.put("plain", &obj(json!({"title": "Plain", "thread": "mcp:aa"}))).unwrap();
        root.put("ipad", &obj(json!({"title": "iPad sale"}))).unwrap();
        adopt(&root, &bindings);
        let all: Vec<(String, String)> = bindings.all().into_iter().map(|(i, b)| (i, b.thread)).collect();
        assert_eq!(all, vec![("mistral".into(), "mcp:3bf4".into()), ("plain".into(), "mcp:aa".into())]);
    }

    #[tokio::test]
    async fn a_closed_island_unbinds_without_reading_the_thread() {
        let d = tempfile::tempdir().unwrap();
        let root = Root(d.path().to_path_buf());
        let bindings = Bindings::load(None);
        bindings.bind("gone", "th");
        let fake = Fake { view: Mutex::new(view("running", 0, None)), answered: Mutex::new(vec![]) };
        assert!(sync_one(&root, &bindings, &fake, "gone").await.unwrap());
        assert!(bindings.all().is_empty());
    }

    #[test]
    fn job_titles_are_one_to_three_words_naming_the_thing() {
        // Bug note 2026-11-10T17-12-35: the errand after a colon, without generic lead words.
        assert_eq!(job_title("Report: how to build a Heimdall benchmark"), "Heimdall benchmark");
        assert_eq!(job_title("Rebuild the office AI hardware page: people in, hardware and price out"), "Office AI hardware");
        // Review 1111: a cut title never ends on a joiner, pronoun or dangling verb.
        assert_eq!(job_title("Gather everything User said about Vella"), "User");
        assert_eq!(job_title("Give the phone its own Goals screen"), "Phone");
        assert_eq!(job_title("Research Vella or the Arsenal app"), "Vella", "never ends on or");
        assert_eq!(job_title("Fix: islands viewer zoom"), "Islands viewer zoom");
        assert_eq!(job_title("Check Arsenal 1.0.3 install"), "Arsenal 1.0.3 install");
        assert_eq!(job_title("Arsenal: push branch"), "Push branch", "a one-word label before a colon goes");
        assert_eq!(job_title("Arsenal 1.0.3: fresh-VM install and first-use test"), "Arsenal 1.0.3");
        assert_eq!(job_title("Install planned voice pipeline"), "Install planned voice");
        assert_eq!(job_title("Tako page v2 [heimdall:abc123]"), "Tako page v2");
        assert_eq!(job_title("Port of the islands"), "Port");
        assert_eq!(job_title("  "), "Task");
        assert_eq!(job_title("Report"), "Report", "a lone lead word is kept rather than nothing");
        assert_eq!(job_title("CV: Globex.ai Prompt Engineer (prepare, don't send) [heimdall:90b5]"), "Globex.ai Prompt");
        assert_eq!(job_title("CV climb + review page: Globex.ai [heimdall:e365]"), "CV climb", "a head that names the thing stays; never ends on a +");
        assert_eq!(job_title("Review: (later)"), "Review", "an errand that gives no words: the head");
    }

    #[test]
    fn a_question_shows_paths_without_the_home_folder() {
        let home = std::env::var("HOME").unwrap();
        assert_eq!(short_paths(&format!("rm -rf {home}/Work/Assistant/Temp/x; ls {home}/Downloads")), "rm -rf Assistant/Temp/x; ls ~/Downloads");
    }

    #[test]
    fn job_titles_come_from_the_task_and_are_unique_among_live_islands() {
        // Bug note 2026-11-06T12-02-01: today's real task titles; three islands said "Feedback inbox".
        let mut taken: Vec<String> = vec![];
        let mut add = |task: &str| { let t = unique_job_title(task, &taken); taken.push(t.clone()); t };
        assert_eq!(add("Feedback inbox: one-call endpoint for agents and users [heimdall:8e3a]"), "Feedback inbox");
        assert_eq!(add("Feedback inbox: curl-only skill, lenient intake, hardening [heimdall:a9e1]"), "Curl-only skill", "the head taken: the errand");
        assert_eq!(add("CV: Globex.ai Prompt Engineer (prepare, don't send) [heimdall:90b5]"), "Globex.ai Prompt");
        assert_eq!(add("CV: Belvedere Gourmet Group, AI innovation (prepare, don't send)"), "Belvedere Gourmet Group");
        assert_eq!(add("CV: RTV Euro AGD AI Rapid Prototyping (prepare, don't send)"), "RTV Euro AGD");
        assert_eq!(add("Arsenal 1.0.3: fresh-VM install and first-use test"), "Arsenal 1.0.3");
        assert_eq!(add("Arsenal promo material for X (prepare, don't post)"), "Arsenal promo material");
        // Errand and head both taken: numbered. Case does not make a title new.
        assert_eq!(unique_job_title("CV: Globex.ai", &["Globex.ai".into(), "cv".into()]), "Globex.ai 2");
        // Review: one long word, and a numbered title, stay within the limit.
        assert_eq!(job_title("Internationalization-refactoring of app"), "Internationalization-ref");
        assert!(unique_job_title("Heimdall voicepipelines", &["Heimdall voicepipelines".into()]).chars().count() <= crate::island_agent::TITLE_CHARS);
        assert!(taken.iter().all(|t| t.chars().count() <= crate::island_agent::TITLE_CHARS && t.split_whitespace().count() <= 3), "{taken:?}");
    }

    #[test]
    fn every_started_task_gets_one_bound_running_island_from_the_notch() {
        let d = tempfile::tempdir().unwrap();
        let h = crate::islands::Host::new(Root(d.path().to_path_buf()), None);
        let note = task_island(&h, "th-1", "Tako page v2", "").unwrap();
        assert!(note.contains("'task-tako-page-v2'"), "{note}");
        let o = h.root.read("task-tako-page-v2").unwrap();
        assert_eq!((o["title"].as_str(), o["state"].as_str(), o["side"].as_str()), (Some("Tako page v2"), Some("running"), Some("right")));
        assert_eq!(o["thread"]["id"], "th-1");
        assert_eq!(o["origin"]["from"], "notch");
        assert_eq!(h.bindings.get("task-tako-page-v2").unwrap().thread, "th-1");
        // A replay, or the agent's own islands_put on another id for the same thread: no second island.
        assert!(task_island(&h, "th-1", "Tako page v2", "").unwrap().contains("'task-tako-page-v2'"));
        assert_eq!(h.root.all().len(), 1);
        // Another task with the same title gets its own island.
        assert!(task_island(&h, "th-2", "Tako page v2", "").unwrap().contains("'task-tako-page-2'"));
        assert_eq!(h.bindings.get("task-tako-page-2").unwrap().thread, "th-2");
        assert_eq!(h.root.read("task-tako-page-2").unwrap()["title"], "Tako page 2", "never two islands with one title");
        task_island(&h, "th-5", "Feedback inbox: one-call endpoint [heimdall:8e3a]", "").unwrap();
        task_island(&h, "th-6", "Feedback inbox: curl-only skill, lenient intake [heimdall:a9e1]", "").unwrap();
        let titles: Vec<String> = h.root.all().into_iter().filter_map(|(_, o)| o["title"].as_str().map(str::to_owned)).collect();
        assert!(titles.contains(&"Feedback inbox".to_string()) && titles.contains(&"Curl-only skill".to_string()), "{titles:?}");
        // A thread the agent already showed under its own id keeps that island.
        crate::islands::tools::put(&h, &json!({"id": "voices", "title": "Male voices", "thread": "th-3"})).unwrap();
        assert!(task_island(&h, "th-3", "Voices", "").unwrap().contains("'voices'"));
        assert!(h.root.read("task-voices").is_none());
        assert!(task_island(&h, "", "x", "").is_none());
    }

    #[test]
    fn a_brief_naming_its_page_puts_the_open_button_on_the_island_from_the_start() {
        let d = tempfile::tempdir().unwrap();
        let h = crate::islands::Host::new(Root(d.path().to_path_buf()), None);
        // A page that does not exist yet is bound all the same.
        let brief = "Read /tmp/in/style.html for the look. Write the report to /tmp/out/voices.html.";
        task_island(&h, "th-1", "Voices report", brief).unwrap();
        assert_eq!(h.root.read("task-voices-report").unwrap()["open"], "/tmp/out/voices.html");
        // Only inputs, or no page: no open target.
        task_island(&h, "th-2", "Look", "Make it look like /tmp/in/bench.html").unwrap();
        assert!(h.root.read("task-look").unwrap().get("open").is_none());
        // A thread the agent already showed with its own open target keeps it.
        crate::islands::tools::put(&h, &json!({"id": "costs", "title": "Costs", "thread": "th-3", "open": "/tmp/mine.html"})).unwrap();
        task_island(&h, "th-3", "Costs", "Write /tmp/out/costs.html").unwrap();
        assert_eq!(h.root.read("costs").unwrap()["open"], "/tmp/mine.html");
        // One shown without an open target gets the page.
        crate::islands::tools::put(&h, &json!({"id": "sale", "title": "Sale", "thread": "th-4"})).unwrap();
        task_island(&h, "th-4", "Sale", "Output: /tmp/out/sale.html").unwrap();
        assert_eq!(h.root.read("sale").unwrap()["open"], "/tmp/out/sale.html");
    }

    /// Bug note 2026-11-04T18-30-26: T3 says "running" while an approval prompt holds the run. With the wait Heimdall's
    /// T3 pass recorded for this run, the island reads Needs approval, with the card's text and the button to the
    /// thread; once the prompt is gone (no live request) or the run moved on, it does not.
    #[test]
    fn a_running_thread_with_an_approval_prompt_needs_approval_with_its_card_and_link() {
        let wait = |run: &str| Some(t3::ApprovalWait { run: run.into(), text: Some("rm -rf build/ (clean the stale build)".into()), link: Some("t3-thread://v2/env/beauty".into()) });
        let live = ThreadView { run: "r3".into(), ..view("running", 1, None) };
        let a = approval_for(&live, wait("r3")).expect("the run's own wait");
        assert_eq!(approval_for(&ThreadView { pending: 0, ..live.clone() }, wait("r3")), None, "the prompt is gone");
        assert_eq!(approval_for(&live, wait("r2")), None, "an older run's wait");
        assert_eq!(approval_for(&live, None), None);
        let island = obj(json!({"title": "Beauty", "state": "running", "stage": "Rendering", "parts": [{"type": "stat", "value": "3"}]}));
        let (p, settled) = sync_patch(&island, &ThreadView { approval: Some(a), ..live.clone() });
        assert!(!settled);
        assert_eq!((p["state"].as_str(), p["stage"].as_str(), p["attention"].as_str()), (Some("waiting"), Some("Needs approval"), Some("waiting")));
        assert_eq!(p["parts"], json!([{"type": "stat", "value": "3"},
            {"type": "text", "value": "rm -rf build/ (clean the stale build)", "t3q": true},
            {"type": "openButton", "target": "t3code://threads/env/beauty", "t3q": true}]));
        // Approved: the run goes on, and Heimdall's parts go with the wait.
        let mut island = island;
        crate::islands::files::merge(&mut island, &p);
        let (p, _) = sync_patch(&island, &ThreadView { pending: 0, ..live });
        assert_eq!((p["state"].as_str(), p["parts"].clone()), (Some("running"), json!([{"type": "stat", "value": "3"}])));
    }

    /// Bug note 2026-11-21T21-07-15: update latency of a pass. Eight bound islands whose thread reads take 2 s each (a
    /// slow T3): one after another the last island waited 16 s; four at a time, 4 s. Measured on tokio's paused clock.
    #[tokio::test(start_paused = true)]
    async fn a_pass_syncs_islands_four_at_a_time_so_one_slow_read_holds_few() {
        struct Slow(std::time::Duration, std::sync::atomic::AtomicUsize);
        #[async_trait::async_trait]
        impl ThreadSource for Slow {
            async fn view(&self, _: &str) -> Result<ThreadView> {
                self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::time::sleep(self.0).await;
                Ok(ThreadView { status: "running".into(), title: "T".into(), ..Default::default() })
            }
            async fn answer(&self, _: &str, _: &Question, _: &[Pick]) -> Result<()> { Ok(()) }
        }
        let d = tempfile::tempdir().unwrap();
        let h = Arc::new(crate::islands::Host::new(Root(d.path().to_path_buf()), None));
        for k in 0..8 { task_island(&h, &format!("th{k}"), &format!("Job {k}"), "").unwrap(); }
        let src = Arc::new(Slow(std::time::Duration::from_secs(2), Default::default()));
        let t0 = tokio::time::Instant::now();
        sync_pass(h.clone(), src.clone()).await;
        let took = t0.elapsed();
        assert_eq!(src.1.load(std::sync::atomic::Ordering::SeqCst), 8, "every island read once");
        assert!(took <= std::time::Duration::from_millis(4_500), "the pass took {took:?}");
        assert!(took >= std::time::Duration::from_secs(4), "never more than {SYNC_AT_ONCE} at once: {took:?}");
        let bound = h.bindings.all();
        assert_eq!(bound.len(), 8);
        for (id, _) in bound { assert_eq!(h.root.read(&id).unwrap()["state"], "running", "{id}") }
    }

    /// Bug note 2026-11-04T22-25-15: a turn T3 queued and cancelled before it started made the task read cancelled
    /// (the island: Stopped) while the earlier run worked on. The island follows the run that works.
    #[test]
    fn a_turn_t3_dropped_before_it_started_does_not_stop_the_island() {
        let run6 = json!({"runId": "r6", "ordinal": 6, "status": "running", "startedAt": "2026-11-04T21:22:19Z", "pendingRequestCount": 0});
        let run7 = json!({"runId": "r7", "ordinal": 7, "status": "cancelled", "startedAt": null, "completedAt": "2026-11-04T21:22:37Z"});
        let r = json!({"thread": {"status": "cancelled", "latestRunId": "r7", "activeRunId": "r6", "pendingRequestCount": 1}, "recentRuns": [run7, run6]});
        let (run, status, pending, current) = current_state(&r);
        assert_eq!((run.as_str(), status.as_str(), pending), ("r6", "running", 1));
        assert_eq!(current.unwrap()["runId"], "r6", "the clock and the end follow the working run");
        let island = obj(json!({"title": "Setup wizard", "state": "running", "stage": "Working"}));
        let (p, settled) = sync_patch(&island, &ThreadView { run: run.clone(), ..view(&status, 0, None) });
        assert!(!settled && p.get("stage").is_none_or(|s| s != "Stopped"), "{p:?}");
        let (p, _) = sync_patch(&island, &view("cancelled", 0, None));
        assert_eq!(p["stage"], "Stopped", "T3's own state would have stopped it");
    }
}
