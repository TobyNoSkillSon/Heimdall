//! Background jobs keep working when their backend cannot (Toby, 30 Oct 07:37): a simpler form of the main agent's
//! emergency mode. When a task's pick is spent (a usage limit, a 429, Claude's "usage limit reached", Codex's plan
//! limit, credit) or unavailable (T3 not running or not connected, a refused connection, a 5xx), the task's next call
//! goes to the next backend in `chain`, and it comes back to its pick at the first call after the pick is usable again.
//!
//! - Decided when a job resolves its endpoint (`background_model::task_endpoint`, `endpoint`, `tool_endpoint`: `route`),
//!   which every job does right before its call: a call that started on a backend finishes or fails there, and only the
//!   next one moves. Every call stays one-off (one request, or one short-lived T3 thread).
//! - What is spent or down is `background_gate`'s episodes, marked where a call fails (`background_call::post`,
//!   `background_call::t3`): skipped until the stated reset, else until a probe is due (10 minutes, doubling to an
//!   hour). The Claude and Codex accounts' own quota (`agent::accounts`, read by `Tools/subscription_quota.py` at most
//!   every 5 minutes, only while some task needs a fallback) also skips a spent account and orders the Claude accounts.
//! - The order (`chain`): (a) the same Claude model on another Claude Code account (T3 Claude instances; with more than
//!   one left, the one whose quota renews soonest first, `accounts::earliest_reset_first`); (b) Codex through the ChatGPT
//!   sign-in (Responses), on the shared Background Tasks ▸ Model when that is a Codex model, else gpt-6-luna; never a
//!   Codex T3 instance; (c) OpenCode Go, then the built-in engine (when it is on), then the Anthropic API key last, and
//!   only when Toby allowed a paid fallback (`Settings::background_fallback_paid`, off by default: money is his call). A backend that is not configured (no credential, T3 not connected) is skipped; nothing usable: no call.
//!   A pick that was never connected (no key, signed out) makes no call, as before; only T3 not connected counts as
//!   unavailable and falls back.
//! - A tool loop (Suggestions, deep search) never runs on T3 (`background_call::t3::NoToolsOnT3`): its chain has no T3
//!   step. Heimdall T3 runs Suggestions on T3 as two calls (`suggester::t3`), so there it is no tool loop
//!   (`background_model::tool_task`). Only a pick on a cloud subscription or API (a T3 instance, the ChatGPT sign-in, OpenCode Go, the Anthropic
//!   API) falls back: the built-in engine, Custom (OpenAI- or Anthropic-compatible) and Own Engine may be on this Mac or
//!   the private network, and a local choice never sends the plan or a transcript to the cloud (`falls_back`).
//! - Deep search and the shared `background_model::endpoint`/`tool_endpoint` are not tasks: they stay on Background
//!   Tasks ▸ Model, with no fallback and no sign.
//! - Each move is logged; a task off its pick is listed in `UiUpdate::BackgroundRoutes` (Background Tasks' small sign),
//!   and the list is sent again when it returns. There is no card and no failure notice.
//! - Emergency mode's pause (`background_gate::emergency_pause`) stays: while the main agent is covered no background
//!   job runs. Outside it a spent T3 instance no longer stops its task: the task falls back.

use crate::background_model::{BackgroundModel, Task};
use crate::background_call::Endpoint;
use agent::accounts::{self, AccountQuota};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Codex's model when the shared one is not a Codex model.
pub const CODEX_DEFAULT: &str = "gpt-6-luna";
/// T3's Claude instances before T3 listed its own (`background_call::t3::publish_catalog`): the personal edition's two
/// accounts (its Islands default is the second, `ui::ISLANDS_DEFAULT`); the public edition knows only T3's default.
#[cfg(not(feature = "public"))]
pub const CLAUDE_ACCOUNTS: &[&str] = &["claudeAgent", "claudeAgent_claude_code_2"];
#[cfg(feature = "public")]
pub const CLAUDE_ACCOUNTS: &[&str] = &["claudeAgent"];

/// One backend a task may run on, and why it is in the chain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub model: BackgroundModel,
    pub why: &'static str,
}

/// What the chain is built from (the app's state in `route`, a table in tests).
#[derive(Clone, Debug)]
pub struct World {
    /// T3's Claude instances, in T3's order.
    pub claude: Vec<String>,
    /// The accounts' quota, when read.
    pub quota: Option<Vec<AccountQuota>>,
    /// Background Tasks ▸ Model.
    pub shared: BackgroundModel,
    /// The model OpenCode Go would run (`None`: not connected or no catalog).
    pub opencode: Option<String>,
    /// The built-in engine is on.
    pub engine: bool,
    /// Toby allowed the paid step (the Anthropic API key).
    pub paid: bool,
    pub now_ms: u64,
}

fn t3(m: &BackgroundModel) -> Option<&str> { ui::t3_instance(&m.provider) }
fn bm(provider: impl Into<String>, id: impl Into<String>) -> BackgroundModel { BackgroundModel { provider: provider.into(), id: id.into() } }
/// "t3:" names the default instance: one spelling per backend.
fn norm(m: &BackgroundModel) -> BackgroundModel {
    match t3(m) { Some(i) => bm(format!("{}{i}", ui::T3_PROVIDER_PREFIX), m.id.clone()), None => m.clone() }
}

/// The Claude accounts to try, in order: by `accounts::earliest_reset_first` when their quota is known (spent ones
/// left out), the rest (no quota read for them) after, in T3's order.
fn claude_order(w: &World) -> Vec<String> {
    // ---- night1130 accounts-routing ---- only accounts Toby allowed, never one seen dead.
    let claude: Vec<String> = w.claude.iter().filter(|i| accounts::routable(i, w.now_ms)).cloned().collect();
    let Some(q) = &w.quota else { return claude };
    let ranked = accounts::earliest_reset_first(q, w.now_ms);
    let mut out: Vec<String> = ranked.into_iter().filter(|i| claude.contains(i)).collect();
    out.extend(claude.iter().filter(|i| !q.iter().any(|a| &a.instance == *i)).cloned());
    out
}
// ---- night1130 accounts-routing ----
/// Whether a call may go to `m`'s account: a T3 instance must be on Toby's allowed list and not seen dead
/// (`agent::accounts::routable`); any other backend is not an account choice.
fn account_ok(m: &BackgroundModel, now_ms: u64) -> bool { t3(m).is_none_or(|i| accounts::routable(i, now_ms)) }
// ---- end night1130 accounts-routing ----

/// Whether the accounts' quota allows `m` (a T3 Claude instance or the Codex sign-in whose account is spent: no).
fn quota_ok(m: &BackgroundModel, w: &World) -> bool {
    let Some(q) = &w.quota else { return true };
    let account = match t3(m) { Some(i) => i, None if m.provider == agent::provider::CHATGPT => accounts::CODEX, None => return true };
    q.iter().find(|a| a.instance == account).is_none_or(|a| accounts::usable(a, w.now_ms))
}

// A local Glimmer selection must never send a job (including an old per-task
// Claude override or a retry) to a different account.
pub(crate) fn glimmer(provider: &str, model: &str) -> bool {
    ui::t3_instance(provider).is_some() && model.starts_with("meta-models/Muse-Glimmer-")
}

pub(crate) fn restricted(m: &BackgroundModel) -> bool {
    glimmer(&m.provider, &m.id) || agent::routing::promo_only(t3(m).unwrap_or(&m.provider), &m.id)
}

/// Whether a pick may fall back at all: only one on a cloud subscription or API. The built-in engine, Custom and Own
/// Engine (any other provider) may be local or on the private network: never moved to the cloud (review 30 Oct).
///
/// ---- custom1204 allow ---- The Custom provider's models on T3 (`heimdall-custom/…` under OpenCode) are Custom too:
/// the user's own endpoint, never moved to a cloud account. When one cannot run (its account off the allowed list, T3
/// down) the job pauses and the agent is told (`tell_paused`), never silently run elsewhere (found 4 Dec 22:11: the
/// Custom Qwen's jobs ran on Haiku with only a log line).
pub fn falls_back(pick: &BackgroundModel) -> bool {
    if restricted(pick) { return false; }
    if t3(pick).is_some() && crate::custom_opencode::is_custom_model(&pick.id) { return false }
    t3(pick).is_some() || [agent::provider::CHATGPT, agent::provider::OPENCODE_GO, agent::provider::ANTHROPIC].contains(&pick.provider.as_str())
}

/// Every backend `pick` may run on, its pick first (module doc). `tools`: a tool loop (no T3 step).
pub fn chain(pick: &BackgroundModel, tools: bool, w: &World) -> Vec<Step> {
    if restricted(pick) { return vec![]; }
    let pick = norm(pick);
    let mut out: Vec<Step> = Vec::new();
    if !(tools && t3(&pick).is_some()) { out.push(Step { model: pick.clone(), why: "its pick" }); }
    if !falls_back(&pick) { return out }
    let claude = |id: &str| id.starts_with("claude-");
    let claude_id = if claude(&pick.id) { pick.id.clone() } else if claude(&w.shared.id) { w.shared.id.clone() } else { agent::provider::HAIKU.to_owned() };
    if !tools {
        for i in claude_order(w) { out.push(Step { model: bm(format!("{}{i}", ui::T3_PROVIDER_PREFIX), claude_id.clone()), why: "another Claude Code account" }); }
    }
    // ---- public-t3 ---- nobody's Mac is sure to have a Claude account: the other agents T3 lists, each on its small model.
    if crate::edition::PUBLIC && crate::edition::RELAY_ONLY && !tools { out.extend(other_agents(&crate::background_call::t3::instances())); }
    // ---- t3native ---- Heimdall T3 has no ChatGPT sign-in, OpenCode Go, engine or API key (review F28): another
    // Claude Code account is its only fallback, and a tool loop has none (Suggestions is none there: `tool_task`).
    if !crate::edition::RELAY_ONLY {
        let codex = if w.shared.provider == agent::provider::CHATGPT { w.shared.id.clone() } else { CODEX_DEFAULT.to_owned() };
        out.push(Step { model: bm(agent::provider::CHATGPT, codex), why: "Codex" });
        if let Some(id) = &w.opencode { out.push(Step { model: bm(agent::provider::OPENCODE_GO, id.clone()), why: "OpenCode Go" }); }
        if w.engine { out.push(Step { model: bm(ui::LOCAL_ENGINE, ""), why: "the local engine" }); }
        if w.paid { out.push(Step { model: bm(agent::provider::ANTHROPIC, claude_id), why: "the Anthropic API key (paid)" }); }
    }
    // One step per backend: the pick's own place wins.
    let mut seen: Vec<BackgroundModel> = Vec::new();
    out.retain(|s| { let new = !seen.contains(&s.model); seen.push(s.model.clone()); new });
    out.retain(|s| s.model == pick || quota_ok(&s.model, w));
    out
}

/// ---- public-t3 ---- A step on each T3 agent that is not Claude, on its small model (by the usual names) or its first.
pub fn other_agents(instances: &[ui::T3Instance]) -> Vec<Step> {
    let small = |id: &str| ["luna", "mini", "flash", "fast", "small"].iter().any(|w| id.contains(w));
    instances.iter().filter(|i| !i.driver.to_ascii_lowercase().contains("claude")).filter_map(|i| {
        let m = i.models.iter().find(|m| small(&m.id)).or(i.models.first())?;
        Some(Step { model: bm(format!("{}{}", ui::T3_PROVIDER_PREFIX, i.instance), m.id.clone()), why: "another T3 Code agent" })
    }).collect()
}

/// The first step that is configured (`endpoint` gives a credential) and usable (`usable`: no episode, quota left).
pub fn choose(steps: &[Step], w: &World, endpoint: &dyn Fn(&BackgroundModel) -> Endpoint, usable: &dyn Fn(&str) -> bool) -> Option<(Step, Endpoint)> {
    steps.iter().find_map(|s| {
        if restricted(&s.model) { return None; }
        if !quota_ok(&s.model, w) || !account_ok(&s.model, w.now_ms) { return None }
        let e = endpoint(&s.model);
        (e.key.is_some() && usable(e.provider)).then(|| (s.clone(), e))
    })
}

// ---------------------------------------------------------------------------------------------------------
// The app's state.

/// The tasks off their pick: (the pick it left, what it runs on now).
type Routes = BTreeMap<Task, (BackgroundModel, BackgroundModel)>;
/// Where a change of routes goes (the pipeline sends `UiUpdate::BackgroundRoutes`).
pub type Sink = Arc<dyn Fn(Vec<(Task, String, String)>) + Send + Sync>;

#[cfg(not(test))]
mod state {
    use super::*;
    // ---- night1130 accounts-routing ----
    static NOTICE: std::sync::RwLock<Option<NoticeSink>> = std::sync::RwLock::new(None);
    static TOLD: std::sync::Mutex<BTreeMap<Task, String>> = std::sync::Mutex::new(BTreeMap::new());
    static GLIMMER_TOLD: std::sync::Mutex<std::collections::BTreeSet<(String, bool)>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    pub fn notice() -> Option<NoticeSink> { NOTICE.read().unwrap().clone() }
    pub fn set_notice(s: NoticeSink) { *NOTICE.write().unwrap() = Some(s) }
    pub fn told<T>(f: impl FnOnce(&mut BTreeMap<Task, String>) -> T) -> T { f(&mut TOLD.lock().unwrap()) }
    pub fn glimmer_told<T>(f: impl FnOnce(&mut std::collections::BTreeSet<(String, bool)>) -> T) -> T {
        f(&mut GLIMMER_TOLD.lock().unwrap())
    }
    // ---- end night1130 accounts-routing ----
    static ROUTES: std::sync::Mutex<Routes> = std::sync::Mutex::new(BTreeMap::new());
    static SINK: std::sync::RwLock<Option<Sink>> = std::sync::RwLock::new(None);
    static BOARD: std::sync::RwLock<Option<Arc<accounts::Board>>> = std::sync::RwLock::new(None);
    pub fn routes<T>(f: impl FnOnce(&mut Routes) -> T) -> T { f(&mut ROUTES.lock().unwrap()) }
    pub fn sink() -> Option<Sink> { SINK.read().unwrap().clone() }
    pub fn set_sink(s: Sink) { *SINK.write().unwrap() = Some(s) }
    pub fn board() -> Option<Arc<accounts::Board>> { BOARD.read().unwrap().clone() }
    pub fn set_board(b: Arc<accounts::Board>) { *BOARD.write().unwrap() = Some(b) }
}
// Tests: per thread, like the published model.
#[cfg(test)]
mod state {
    use super::*;
    // ---- night1130 accounts-routing ----
    thread_local! {
        static NOTICE: std::cell::RefCell<Option<NoticeSink>> = const { std::cell::RefCell::new(None) };
        static TOLD: std::cell::RefCell<BTreeMap<Task, String>> = const { std::cell::RefCell::new(BTreeMap::new()) };
        static GLIMMER_TOLD: std::cell::RefCell<std::collections::BTreeSet<(String, bool)>> =
            const { std::cell::RefCell::new(std::collections::BTreeSet::new()) };
    }
    pub fn notice() -> Option<NoticeSink> { NOTICE.with(|s| s.borrow().clone()) }
    pub fn set_notice(s: NoticeSink) { NOTICE.with(|c| *c.borrow_mut() = Some(s)) }
    pub fn told<T>(f: impl FnOnce(&mut BTreeMap<Task, String>) -> T) -> T { TOLD.with(|t| f(&mut t.borrow_mut())) }
    pub fn glimmer_told<T>(f: impl FnOnce(&mut std::collections::BTreeSet<(String, bool)>) -> T) -> T {
        GLIMMER_TOLD.with(|t| f(&mut t.borrow_mut()))
    }
    // ---- end night1130 accounts-routing ----
    thread_local! {
        static ROUTES: std::cell::RefCell<Routes> = const { std::cell::RefCell::new(BTreeMap::new()) };
        static SINK: std::cell::RefCell<Option<Sink>> = const { std::cell::RefCell::new(None) };
        static BOARD: std::cell::RefCell<Option<Arc<accounts::Board>>> = const { std::cell::RefCell::new(None) };
    }
    pub fn routes<T>(f: impl FnOnce(&mut Routes) -> T) -> T { ROUTES.with(|r| f(&mut r.borrow_mut())) }
    pub fn sink() -> Option<Sink> { SINK.with(|s| s.borrow().clone()) }
    pub fn set_sink(s: Sink) { SINK.with(|c| *c.borrow_mut() = Some(s)) }
    pub fn board() -> Option<Arc<accounts::Board>> { BOARD.with(|b| b.borrow().clone()) }
    pub fn set_board(b: Arc<accounts::Board>) { BOARD.with(|c| *c.borrow_mut() = Some(b)) }
}

/// The pipeline's `UiUpdate::BackgroundRoutes`.
pub fn set_routes_sink(s: Sink) { state::set_sink(s) }

// ---- night1130 accounts-routing ----
/// Where a paused job's one notice goes: (notice id, text), the app's notice to the agent.
pub type NoticeSink = Arc<dyn Fn(String, String) + Send + Sync>;
pub fn set_notice_sink(s: NoticeSink) {
    state::set_notice(s);
    state::glimmer_told(|t| t.clear());
}
/// True when a local Glimmer error indicates the local server is unloaded/unreachable rather than a bad prompt.
pub(crate) fn glimmer_unreachable(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}").to_ascii_lowercase();
    [
        "error sending request",
        "connection refused",
        "timed out",
        "timeout",
        "could not start",
        "not running",
        "unavailable",
        "connection reset",
        "broken pipe",
    ]
    .iter()
    .any(|needle| msg.contains(needle))
}

/// Clears the one-shot Glimmer failure notice once a Glimmer call succeeds again.
pub(crate) fn glimmer_succeeded(job: &str) {
    state::glimmer_told(|s| {
        s.retain(|(j, _)| j != job);
    });
}

/// Keep model text and local job inputs out of the relay. The job receives
/// the detailed error. Sends at most one notice per `(job, stopped)` until Glimmer recovers,
/// preventing repeated failure spam when local Glimmer is unloaded.
pub(crate) fn glimmer_failed(job: &str, stopped: bool) {
    let first = state::glimmer_told(|s| s.insert((job.to_owned(), stopped)));
    if !first {
        return;
    }
    if let Some(sink) = state::notice() {
        let why = if stopped { "did not return a usable answer" } else { "could not complete the request" };
        sink(format!("background-glimmer:{job}:{}", agent::now_ms() / 300_000),
            format!("Background job {job} failed. Muse Code’s local Glimmer model {why}. No other account was tried."));
    }
}

/// Candidate fast T3 fallback steps when local Glimmer is unreachable/unloaded (prefers non-Muse allowed fast models).
pub(crate) fn glimmer_offline_steps(instances: &[ui::T3Instance]) -> Vec<Step> {
    let small = |id: &str| ["flash", "luna", "mini", "fast", "small", "lite"].iter().any(|w| id.to_ascii_lowercase().contains(w));
    instances
        .iter()
        .filter(|i| !i.driver.to_ascii_lowercase().contains("muse") && i.instance != "muse")
        .filter_map(|i| {
            let m = i.models.iter().find(|m| small(&m.id)).or(i.models.first())?;
            Some(Step {
                model: bm(format!("{}{}", ui::T3_PROVIDER_PREFIX, i.instance), m.id.clone()),
                why: "an allowed fast account while local Glimmer is offline",
            })
        })
        .collect()
}
/// The agent's one notice when an account is seen dead (`agent::accounts::set_gone_listener`; Toby 12:00-12:02: never
/// removed, never "remove it" asked of him; Heimdall skips it and says so once).
pub fn gone_text(instance: &str, g: &accounts::Gone) -> String {
    let name = ::t3::failover::account_name(instance);
    format!(
        "Heimdall skips {name} ({instance}) from now on: {} (\"{}\"). It stays in T3 Code and on {}'s allowed accounts; tasks, the crew, background jobs and the relay use the other allowed accounts, and Heimdall tries {name} again by itself about every {} minutes and uses it as soon as it answers. Tell {} once; nothing to remove.",
        g.reason.said(), g.why, agent::identity::user(), accounts::GONE_RECHECK_MS / 60_000, agent::identity::user()
    )
}
/// The task runs again (on its pick or elsewhere): a later pause is news again.
fn told_clear(task: Option<Task>) {
    if let Some(t) = task { state::told(|m| m.remove(&t)); }
}
/// Bug note 2026-11-30T07-13-55 (Toby, 07:06: "if it's failing and we are not switching it, then it should be just
/// stopped and you should be informed so we can make a decision on that"): `task` cannot run anywhere, so it pauses
/// (no call) until its pick is back; the agent hears it once per pause, with why and what Toby can do.
fn tell_paused(task: Task, pick: &BackgroundModel, now_ms: u64) {
    let (until, kind) = crate::background_gate::episode(&pick.provider, now_ms).map_or((None, "barred"), |(u, k)| (Some(u), k));
    let account = t3(pick).map(str::to_owned);
    let mark = format!("{}/{}:{kind}", pick.provider, pick.id);
    if state::told(|m| m.get(&task) == Some(&mark)) { return }
    state::told(|m| m.insert(task, mark));
    let name = account.as_deref().map_or_else(|| pick.provider.clone(), ::t3::failover::account_name);
    let gone = account.as_deref().and_then(accounts::gone_record);
    let why = match (kind, &gone) {
        (_, Some(g)) => format!("{name} cannot answer: {} ({})", g.reason.said(), g.why),
        ("spent", _) => format!("{name} has spent its quota"),
        _ if !glimmer(&pick.provider, &pick.id) && account.as_deref().is_some_and(|i| !accounts::allowed(i)) => format!("{name} is not on the accounts the user allowed"),
        _ => format!("{name} cannot answer"),
    };
    let next = until.filter(|u| *u != u64::MAX).map_or(String::new(), |u| format!(" It tries again at {} and runs as soon as that works.", clock(u)));
    let elsewhere = if glimmer(&pick.provider, &pick.id) { "; local Glimmer jobs stay on the selected account" } else if falls_back(pick) { ", and no other allowed account can run it" } else { "; a Custom model is never moved to another account" };
    let text = format!(
        "Background job {} is paused: {why}{elsewhere}.{next} {} can move it (settings background_model, item {}) or turn it off (settings background_task, item {}, false).",
        task.title(), agent::identity::user(), task.key(), task.key()
    );
    eprintln!("Background tasks · {}: paused, the agent is told ({why})", task.title());
    if let Some(sink) = state::notice() { sink(format!("background-paused:{}:{now_ms}", task.key()), text); }
}
// ---- end night1130 accounts-routing ----
/// The accounts' quota reader (the personal edition's `Tools/subscription_quota.py`).
pub fn set_quota_board(b: Arc<accounts::Board>) { state::set_board(b) }
/// The same reader for the relay's account choice (`emergency::T3Cover::quotas`): one script run serves both.
pub fn quota_board() -> Option<Arc<accounts::Board>> { state::board() }
/// The tasks off their pick and what each runs on now.
#[cfg(test)]
pub fn routes() -> Vec<(Task, String, String)> { state::routes(|r| listed(r)) }
fn listed(r: &Routes) -> Vec<(Task, String, String)> { r.iter().map(|(t, (_, m))| (*t, m.provider.clone(), m.id.clone())).collect() }

/// Changes the routes and, when they changed, sends the new list from inside the same lock: lists go out in the order
/// the changes happened, so an older one never arrives last (review 30 Oct).
fn change(f: impl FnOnce(&mut Routes) -> bool) {
    state::routes(|r| { if f(r) { if let Some(s) = state::sink() { s(listed(r)) } } });
}

fn set_route(task: Option<Task>, now: Option<(&BackgroundModel, &BackgroundModel)>) {
    let Some(task) = task else { return };
    change(|r| match now {
        Some((pick, m)) if r.get(&task).map(|(_, x)| x) != Some(m) => { r.insert(task, (pick.clone(), m.clone())); true }
        None => r.remove(&task).is_some(),
        _ => false,
    });
}

/// Drops the routes that no longer hold, without waiting for the task's next call (review 30 Oct: a stale sign): the
/// task turned off, its pick changed (a new choice), or its pick usable again (a probe succeeded,
/// `background_gate::quota_back`). Called on every settings change and when a backend answers again.
pub fn refresh_routes() {
    let now = agent::now_ms();
    change(|r| {
        let before = r.len();
        r.retain(|task, (pick, _)| {
            let keep = crate::background_model::enabled(*task) && norm(&crate::background_model::task_model(*task)) == *pick
                && !crate::background_gate::usable(&pick.provider, now);
            if !keep { eprintln!("Background tasks · {}: back on its pick, {}/{}", task.title(), pick.provider, pick.id); }
            keep
        });
        r.len() != before
    });
}

/// The app's state, without the accounts' quota (`with_quota` adds it only when the choice depends on it).
fn world(now_ms: u64) -> World {
    let mut claude: Vec<String> = crate::background_call::t3::instances().into_iter().filter(|i| i.driver.to_ascii_lowercase().contains("claude")).map(|i| i.instance).collect();
    if claude.is_empty() { claude = CLAUDE_ACCOUNTS.iter().map(|s| s.to_string()).collect(); }
    World { claude, quota: None, shared: crate::background_model::current(), opencode: crate::background_model::opencode_model(),
        engine: crate::background_model::engine_on(), paid: crate::background_model::fallback_paid(), now_ms }
}

/// Whether the quota reading could change this choice (review 30 Oct: the script starts two `claude` and a `codex`
/// process): the step chosen without it is a Claude account with another Claude account beside it, or Codex.
pub fn quota_matters(steps: &[Step], chosen: &Step) -> bool {
    let accounts = steps.iter().filter(|s| s.why == "another Claude Code account").count();
    (chosen.why == "another Claude Code account" && accounts >= 2) || chosen.model.provider == agent::provider::CHATGPT
}

fn clock(ms: u64) -> String {
    if ms == u64::MAX { return "it is back".into() }
    chrono::DateTime::from_timestamp_millis(ms as i64).map(|t| t.with_timezone(&chrono::Local).format("%H:%M").to_string()).unwrap_or_default()
}
fn label(task: Option<Task>) -> &'static str { task.map_or("Background Tasks ▸ Model", |t| t.title()) }

/// The endpoint `task`'s next call goes to: its pick when it is configured and usable (the fast path, nothing else
/// read), else the first usable step of its `chain`; nothing usable: an endpoint without a credential (no call). Blocking
/// (a ChatGPT token may be refreshed): call it where jobs resolve their endpoint, off the async runtime.
pub fn route(task: Option<Task>, pick: BackgroundModel, tools: bool) -> Endpoint {
    if restricted(&pick) {
        let now = agent::now_ms();
        let mut direct = crate::background_call::t3::endpoint(&pick.provider, &pick.id);
        if tools { direct.key = None; }
        if glimmer(&pick.provider, &pick.id) {
            let down = crate::background_gate::episode(&pick.provider, now).is_some();
            if direct.key.is_some() && !down {
                set_route(task, None);
                told_clear(task);
                return direct;
            }
            // Local Glimmer is unloaded/unreachable: try an allowed fast T3 account if available, otherwise pause quietly once.
            if !tools {
                let w = world(now);
                let steps = glimmer_offline_steps(&crate::background_call::t3::instances());
                let resolve = |m: &BackgroundModel| crate::background_model::endpoint_for(m.clone());
                let usable = |p: &str| crate::background_gate::usable(p, now);
                if let Some((step, e)) = choose(&steps, &w, &resolve, &usable) {
                    told_clear(task);
                    let already = state::routes(|r| task.and_then(|t| r.get(&t).map(|(_, m)| m.clone()))) == Some(step.model.clone());
                    if !already {
                        eprintln!(
                            "Background tasks · {}: {}/{} is offline; its calls run on {}/{} ({}) until it is back",
                            label(task), pick.provider, pick.id, step.model.provider, step.model.id, step.why
                        );
                    }
                    set_route(task, Some((&pick, &step.model)));
                    return e;
                }
            }
            set_route(task, None);
            if let Some(task) = task { tell_paused(task, &pick, now); }
            return Endpoint { key: None, ..direct };
        }
        set_route(task, None);
        return direct;
    }
    let resolve = |m: &BackgroundModel| crate::background_model::endpoint_for(m.clone());
    if pick.is_none() { return resolve(&pick) }
    let now = agent::now_ms();
    let pick = norm(&pick);
    let on_t3 = t3(&pick).is_some();
    let own = resolve(&pick);
    let episode = crate::background_gate::episode(own.provider, now);
    let blocked = episode.map(|(until, _)| until);
    // ---- night1130 accounts-routing ---- a pick on an account Toby did not allow, or one seen dead, moves like a
    // spent one.
    let barred = !account_ok(&pick, now);
    if own.key.is_some() && blocked.is_none() && !barred && !(tools && on_t3) {
        if state::routes(|r| task.is_some_and(|t| r.contains_key(&t))) {
            eprintln!("Background tasks · {}: back on its pick, {}/{}", label(task), pick.provider, pick.id);
        }
        set_route(task, None);
        told_clear(task);
        return own;
    }
    // A pick that was never connected (no key, signed out) is Toby's to fix: no call, as before. T3 not connected is T3
    // being unavailable, and falls back.
    if own.key.is_none() && !on_t3 {
        set_route(task, None);
        return own;
    }
    let mut w = world(now);
    // The last quota reading as it is (free); a new one only when the choice depends on it (read at most every 20
    // minutes, on its own thread).
    w.quota = state::board().and_then(|b| b.cached());
    // ---- night1130 accounts-routing ---- a read that failed on billing or sign-in marks that account.
    if let Some(q) = &w.quota { accounts::gone_from_reading(q, now); }
    let mut steps = chain(&pick, tools, &w);
    let usable = |p: &str| crate::background_gate::usable(p, now);
    let mut chosen = choose(&steps, &w, &resolve, &usable);
    if chosen.as_ref().is_some_and(|(s, _)| quota_matters(&steps, s)) {
        if let Some(q) = state::board().and_then(|b| b.snapshot(now)) {
            w.quota = Some(q);
            steps = chain(&pick, tools, &w);
            chosen = choose(&steps, &w, &resolve, &usable);
        }
    }
    match chosen {
        Some((step, e)) if step.model == pick => { set_route(task, None); told_clear(task); e }
        Some((step, e)) => {
            told_clear(task);
            let already = state::routes(|r| task.and_then(|t| r.get(&t).map(|(_, m)| m.clone()))) == Some(step.model.clone());
            if !already {
                let why = match blocked {
                    _ if barred && t3(&pick).is_some_and(|i| !accounts::allowed(i)) => "is on an account the user did not allow".into(),
                    Some(at) if episode.is_some_and(|(_, k)| k == "spent") => format!("has spent its quota until {}", clock(at)),
                    Some(at) => format!("is {} (next try {})", episode.map_or("down", |(_, k)| k), clock(at)),
                    None if tools && on_t3 => "is on T3, where a tool loop cannot run".into(),
                    None if own.key.is_none() => "is not connected".into(),
                    None => "has no quota left".into(),
                };
                eprintln!("Background tasks · {}: {}/{} {why}; its calls run on {}/{} ({}) until it is back",
                    label(task), pick.provider, pick.id, step.model.provider, step.model.id, step.why);
            }
            set_route(task, Some((&pick, &step.model)));
            e
        }
        None => {
            let had = state::routes(|r| task.is_some_and(|t| r.contains_key(&t)));
            set_route(task, None);
            // Nowhere else to go: a pick that is only down (not spent) is tried again, as before the fallback; being
            // down matters only when there is somewhere else to go.
            if own.key.is_some() && !barred && crate::background_gate::spent_until(own.provider, now).is_none() && !(tools && on_t3) {
                told_clear(task);
                return own;
            }
            if had { eprintln!("Background tasks · {}: {}/{} cannot run and no other backend is usable; no call", label(task), pick.provider, pick.id); }
            // ---- night1130 accounts-routing ---- bug note 2026-11-30T07-13-55: the job pauses (no call) and the agent
            // hears it once, so Toby decides: move it, or leave it off.
            if let Some(task) = task { tell_paused(task, &pick, now); }
            Endpoint { key: None, ..own }
        }
    }
}

// ---- one more try on the new route (bug note 2026-11-08T02-03-51) ----
// 00:49:10 and 01:08:34 on 8 Nov: right after each restart the island agent's call was the first to reach the main
// Claude account, spent since 6 Nov; the call failed on the weekly limit and its update was lost, while Goals, which
// called a little later, already found the account marked and ran on Claude code 2. Every task's next call moves
// (`route`); this lets the call that found the limit move too, once, instead of waiting for the task's next pass.

/// Resolves a task's endpoint off the async runtime (`route` may refresh a ChatGPT token). Tests: on the calling thread,
/// where their per-thread state (the published model, the gate's episodes) lives.
pub async fn resolve_off_runtime(resolve: Arc<dyn Fn() -> Endpoint + Send + Sync>) -> anyhow::Result<Endpoint> {
    #[cfg(test)]
    return Ok(resolve());
    #[cfg(not(test))]
    Ok(tokio::task::spawn_blocking(move || resolve()).await?)
}

/// Whether a call on `first` that failed with `err` failed on its backend's own fault: the shared call path marked the
/// backend in `background_gate` (a spent account or plan, a backend down). A job's own failure (a bad answer, a 400)
/// or a pause is not one.
fn backend_failed(first: &Endpoint, err: &anyhow::Error) -> bool {
    !crate::background_gate::quiet(err) && crate::background_gate::episode(first.provider, agent::now_ms()).is_some()
}
/// Where the task routes now (`next`), when that is another backend with a credential.
fn elsewhere(first: &Endpoint, next: Endpoint, err: &anyhow::Error) -> Option<Endpoint> {
    let is_promo = |e: &Endpoint| {
        agent::routing::promo_only(
            ui::t3_instance(e.provider).unwrap_or(e.provider),
            e.model.as_deref().unwrap_or_default(),
        )
    };
    let next_glimmer = glimmer(next.provider, next.model.as_deref().unwrap_or_default());
    let first_glimmer = glimmer(first.provider, first.model.as_deref().unwrap_or_default());
    let first_glimmer_offline = first_glimmer
        && glimmer_unreachable(err)
        && crate::background_gate::episode(first.provider, agent::now_ms()).is_some();
    if is_promo(first) || is_promo(&next) || next_glimmer || (first_glimmer && !first_glimmer_offline) {
        return None;
    }
    if next.key.is_none() || (next.provider, &next.model) == (first.provider, &first.model) {
        return None;
    }
    eprintln!("Background tasks: a call on {} failed ({err:#}); it goes once more on {}", first.provider, next.provider);
    Some(next)
}

/// A task's call (`call`, on `first`, which `resolve` gave) that failed on its backend's own fault (`backend_failed`)
/// goes once more, at once, to where `resolve` routes the task now, when that is another backend with a credential.
/// Never more than once; any other failure is returned as it was. Returns the answer and the endpoint that gave it.
/// The island agent's calls (bug note 2026-11-08T02-03-51); `once_more_blocking` is the same for a blocking job.
pub async fn once_more<T, F, Fut>(first: Endpoint, resolve: Arc<dyn Fn() -> Endpoint + Send + Sync>, call: F) -> anyhow::Result<(T, Endpoint)>
where
    F: Fn(Endpoint) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<T>>,
{
    let err = match call(first.clone()).await {
        Ok(v) => return Ok((v, first)),
        Err(e) => e,
    };
    if !backend_failed(&first, &err) {
        return Err(err);
    }
    let Some(next) = elsewhere(&first, resolve_off_runtime(resolve).await?, &err) else { return Err(err) };
    Ok((call(next.clone()).await?, next))
}

/// `once_more` for a job that calls from a blocking thread (the day timeline). Night 8 Nov log sweep, finding 7: on
/// 6 Nov at 13:23, 13:37 and 14:08 the day timeline's naming failed on ChatGPT's "Subscription Sharing usage limit".
/// The limit was marked at the first failure, but that call was not tried again, and the limit names no reset, so the
/// gate's probes (10, then 20 minutes later) were the timeline's own passes, and failed too. Now each of those calls
/// goes once more on the fallback.
pub fn once_more_blocking<T>(first: Endpoint, resolve: &dyn Fn() -> Endpoint, call: impl Fn(&Endpoint) -> anyhow::Result<T>) -> anyhow::Result<T> {
    let err = match call(&first) {
        Ok(v) => return Ok(v),
        Err(e) => e,
    };
    if !backend_failed(&first, &err) {
        return Err(err);
    }
    let Some(next) = elsewhere(&first, resolve(), &err) else { return Err(err) };
    call(&next)
}
// ---- end one more try ----

// ---- limits the background calls met (bug note 2026-11-08T02-03-49) ----
/// The accounts' reading with the limits the background calls met themselves (`background_gate`): a Claude account
/// whose call just hit its limit counts as spent until then, though the reading (taken before) still shows quota. For
/// the T3 tasks' account choice (`mcp_actions`' accounts hook: `delegate_task`'s default account and its failover).
pub fn with_seen_limits(mut reading: Vec<AccountQuota>, now_ms: u64) -> Vec<AccountQuota> {
    for a in reading.iter_mut().filter(|a| a.kind == accounts::Kind::Claude && accounts::usable(a, now_ms)) {
        let Some(until) = crate::background_gate::spent_until(&format!("{}{}", ui::T3_PROVIDER_PREFIX, a.instance), now_ms) else { continue };
        a.windows.push(accounts::Window { name: "limit seen".into(), used_percent: Some(100.0), resets_at_ms: Some(until) });
    }
    reading
}
// ---- end limits the background calls met ----

#[cfg(test)]
#[path = "background_fallback_tests.rs"]
mod tests;
