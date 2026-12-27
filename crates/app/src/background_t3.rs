//! A background job's call on a harness T3 runs (Background Tasks ▸ Model "t3:<instance>", docs/background-call.md):
//! Toby's Claude subscription through T3 Code, with no API key ("every background job is a short stateless call
//! through one shared call path whose backend is selectable", 30 Oct 01:08). `background_call::ask` comes here when the
//! endpoint's provider is a T3 instance; the jobs never see which backend ran.
//!
//! One call is one short-lived T3 thread:
//! - launched in the "Heimdall background" project (an empty folder under Heimdall's data folder, so no project's
//!   instructions reach the model and nothing lands in Toby's own projects; a client T3 does not let make projects
//!   falls back to the project holding Heimdall's home, as the relay uses), titled `[heimdall-bg] <job>`, on the
//!   instance with `modelSelection {instanceId, model, options {effort}}`;
//! - in `approval-required`, T3's most restrictive mode: nothing runs without a yes. Heimdall's permission hook
//!   declines a prompt in a thread Heimdall launched (the client records the launch), and any tool item or a wait on an
//!   approval or question stops the run here at once (interrupt, `Stopped`), so nothing ever waits for Toby;
//! - one message: the job's system prompt, the JSON schema and the whole prompt (stable parts first, so Claude Code's
//!   own prompt cache can reuse the prefix), with the instruction to use no tools and answer with only the JSON;
//! - followed with `t3_thread_wait` in short slices (the activity is read between them), its last assistant message
//!   read in full, the JSON cut out of it and checked against the schema's top-level shape;
//! - archived afterwards, whatever happened (T3 has no thread delete). The T3 observer never follows a
//!   `[heimdall-bg]` thread (`t3::observer::BACKGROUND_TITLE`), so no call wakes Heimdall's agent.
//!
//! Outcomes are the other wires': an answer, or `Stopped` (a tool request, no JSON, a malformed answer, the deadline)
//! so the job does not resend the same input; a harness error reply (`em::harness_error_reply`) or a failed run is a
//! plain error, retried on the next pass. A usage-limit reply starts the instance's quota episode
//! (`background_gate::quota_spent` under the provider id "t3:<instance>", with the reset Claude states), and the next
//! answer ends it. T3's own `system_notice` and `error` items are not tools: a spent account's run shows "Claude usage
//! limit reached …" as a notice, which read as "the model asked for a tool" and kept Goals and the island agent on a
//! spent account for five hours (bug note 2026-11-02T14-47-41); they are read as the run's failure
//! (`agent::limits`, with the reset T3 gives), so the task falls back. Emergency mode pauses these calls like every other background request (`background_gate::check`).
//! T3 reports no token counts: each call is one ledger line at $0 (`agent/background-runs.jsonl`), like the other
//! subscriptions. The whole call, archive included, stays within `background_call::TIMEOUT`.
//!
//! A rolling session (`Call::session`, the Goals shadow only; Toby 31 Oct, docs/background-call.md) keeps one thread per
//! session key instead: the first call launches it as above (title `[heimdall-bg] <job> <session> <tag>`) with the
//! whole history rendered into its first message, and each later call sends only the new turn into it
//! (`t3_thread_send`), followed the same way, so Claude Code's own cache serves the rest. The thread stays open after an
//! answer; anything else (a tool, no JSON, a failed run, the deadline) interrupts and archives it as above. A remembered
//! thread that has not answered exactly `history.len()` turns on the same instance, model, effort and prompt (a
//! restart, a fallback that ran elsewhere, a failed turn) is archived and a fresh one launched with the whole history;
//! a job's new session key (compaction) archives its old thread, and `end_session` does so on the job's word. The
//! session → thread map is in memory only: a restart relaunches once, and each session launch first archives the job's
//! session threads no session holds (`sweep`).
//!
//! Tool loops (deep search) are not offered on T3: their tools run in Heimdall's process and a T3 thread cannot call
//! them, so `ask_tools_blocking` answers `NoToolsOnT3` instead of faking a loop in text. The suggester on T3 is two
//! plain calls with its searches run in Heimdall between them (`suggester::t3`).
//!
//! The personal edition offers only Claude-driver instances (Toby: never start Codex agents for his work; the Codex
//! subscription's background calls go through the ChatGPT sign-in provider). The public edition and Heimdall T3 list
//! every usable one.

use crate::background_call::{wire, Answer, Call, Prompt, Run, Stopped, Usage, TIMEOUT};
use anyhow::{bail, Context, Result};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Every background thread's title starts with this; the T3 observer ignores such threads.
pub const TITLE: &str = ::t3::observer::BACKGROUND_TITLE;
/// The T3 project the threads live in.
pub const PROJECT_TITLE: &str = "Heimdall background";
/// Its folder under Heimdall's data folder (empty: nothing in it is the model's business).
pub const PROJECT_DIR: &str = "background-t3";
/// T3's most restrictive runtime mode (`approval-required`, `auto-accept-edits`, `auto`, `full-access`).
pub const RUNTIME_MODE: &str = "approval-required";

/// ---- review1214 ---- The runtime mode a job asks T3 for: `RUNTIME_MODE` on every driver, OpenCode included. These
/// jobs run unattended, use no tools and are stopped at the first tool item, so full access buys them nothing and
/// would let an unattended model act with no yes (independent review, 14 Dec). The relay and the threads Toby or
/// Heimdall's agent start keep their own modes; they are not launched here.
pub fn runtime_mode(_driver: &str) -> &'static str { RUNTIME_MODE }

/// A known instance's driver (`None` before T3's list is in).
fn driver_of(instance: &str) -> Option<String> {
    known().into_iter().flatten().find(|k| k.instance == instance).map(|k| k.driver)
}
/// Timeline items that are not a tool: the messages, thinking, and T3's own bookkeeping. T3 names a Claude thread's
/// compaction `compaction` (lab/compaction-hold/FINDING.md); `context_compaction` is kept for any other harness.
const BENIGN: [&str; 8] = ["user_message", "assistant_message", "reasoning", "checkpoint", "plan", "compaction", "context_compaction", "notice"];

/// T3's tools as a background call uses them: the app's `t3::Client`, a scripted fake in tests.
#[async_trait]
pub trait Calls: Send + Sync {
    async fn call(&self, name: &str, args: Value, deadline: Duration) -> Result<Value>;
}

struct Real(Arc<::t3::Client>);
#[async_trait]
impl Calls for Real {
    async fn call(&self, name: &str, args: Value, deadline: Duration) -> Result<Value> { self.0.call_deadline(name, args, deadline).await }
}

/// How long a call may take: its work (project, launch, waits, reads), each wait slice, and each cleanup call's own
/// deadline (interrupt, archive), outside the work's budget so a late run is still stopped and archived (review 30
/// Oct: cleanup deadlines as short as 50 ms). By default the work and both cleanup calls fit in `TIMEOUT`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    pub total: Duration,
    pub slice: Duration,
    pub cleanup: Duration,
}
impl Default for Limits {
    fn default() -> Self { Limits { total: TIMEOUT - Duration::from_secs(30), slice: Duration::from_secs(15), cleanup: Duration::from_secs(10) } }
}

#[derive(Clone)]
struct Registered {
    calls: Arc<dyn Calls>,
    /// The project's folder.
    folder: PathBuf,
    limits: Limits,
    /// The app's client: its calls run on this module's own long-lived runtime, never on a job's short-lived one
    /// (`ask_blocking` builds a runtime per call, and a connection pooled on a runtime that is gone fails the next
    /// request on it).
    own_runtime: bool,
}

#[cfg(not(test))]
static REGISTERED: std::sync::RwLock<Option<Registered>> = std::sync::RwLock::new(None);
#[cfg(not(test))]
fn registered() -> Option<Registered> { REGISTERED.read().unwrap().clone() }
#[cfg(not(test))]
fn register(r: Registered) { *REGISTERED.write().unwrap() = Some(r) }
// Tests: per thread, like the ledger and the gate.
#[cfg(test)]
thread_local! { static REGISTERED: std::cell::RefCell<Option<Registered>> = const { std::cell::RefCell::new(None) }; }
#[cfg(test)]
fn registered() -> Option<Registered> { REGISTERED.with(|r| r.borrow().clone()) }
#[cfg(test)]
fn register(r: Registered) { REGISTERED.with(|c| *c.borrow_mut() = Some(r)) }

/// The app's T3 client (registered where the app builds its T3 workers): background calls on a T3 instance use it,
/// with their project folder under `data`.
pub fn set_client(client: Arc<::t3::Client>, data: &Path) {
    register(Registered { calls: Arc::new(Real(client)), folder: data.join(PROJECT_DIR), limits: Limits::default(), own_runtime: true });
    start_stale_sweeps();
}

/// Tests and lab runs: any `Calls`, any folder and limits, on the caller's runtime.
#[cfg_attr(not(test), allow(dead_code))]
pub fn set_calls(calls: Arc<dyn Calls>, folder: PathBuf, limits: Limits) {
    register(Registered { calls, folder, limits, own_runtime: false });
}

/// Whether a T3 client is registered (none: a T3 choice makes no call).
pub fn available() -> bool { registered().is_some() }

fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RT.get_or_init(|| tokio::runtime::Builder::new_multi_thread().worker_threads(1).thread_name("heimdall-bg-t3").enable_all().build().expect("background T3 runtime"))
}

// ---------------------------------------------------------------------------------------------------------
// T3's catalog: the instances Background Tasks ▸ Model offers.

/// One model as the cache keeps it: the UI's row and the option its effort is set through ("effort" on Claude,
/// "reasoningEffort" on Codex).
#[derive(Clone, Debug, PartialEq)]
struct Known {
    instance: String,
    driver: String,
    model: ui::T3Model,
    option: Option<String>,
}

#[cfg(not(test))]
static KNOWN: std::sync::RwLock<Option<Vec<Known>>> = std::sync::RwLock::new(None);
#[cfg(not(test))]
fn known() -> Option<Vec<Known>> { KNOWN.read().unwrap().clone() }
#[cfg(not(test))]
fn set_known(k: Vec<Known>) { *KNOWN.write().unwrap() = Some(k) }
#[cfg(test)]
thread_local! { static KNOWN: std::cell::RefCell<Option<Vec<Known>>> = const { std::cell::RefCell::new(None) }; }
#[cfg(test)]
fn known() -> Option<Vec<Known>> { KNOWN.with(|k| k.borrow().clone()) }
#[cfg(test)]
fn set_known(k: Vec<Known>) { KNOWN.with(|c| *c.borrow_mut() = Some(k)) }

/// Whether this edition offers every T3 instance: the public edition, and Heimdall T3 (review F28: Background Tasks
/// lists all of T3's instances there, as Agent and Model does).
fn every_instance() -> bool { crate::edition::PUBLIC || crate::edition::RELAY_ONLY }

/// Whether an instance may be offered in this edition: the personal one never offers Codex.
pub fn offered(driver: &str, public: bool) -> bool {
    let d = driver.to_ascii_lowercase();
    if public { true } else { d.contains("claude") }
}

fn parse(catalog: &Value, public: bool) -> (Vec<ui::T3Instance>, Vec<Known>) {
    let mut out = Vec::new();
    let mut flat = Vec::new();
    for p in catalog["providers"].as_array().into_iter().flatten() {
        let Some(instance) = p["providerInstanceId"].as_str() else { continue };
        let driver = p["driverKind"].as_str().unwrap_or(instance).to_owned();
        let disabled = p["available"] == false || p["enabled"] == false || p["constraints"].as_array().into_iter().flatten().any(|c| c.as_str().is_some_and(|c| c.to_ascii_lowercase().contains("disabled")));
        // A thread must be able to run, in the mode these calls use (no list: every mode).
        let runs = p["canRunChildTask"] != false;
        let mode = p["runtimeModes"].as_array().is_none_or(|m| m.iter().any(|x| x == runtime_mode(&driver)));
        if disabled || !runs || !mode || !offered(&driver, public) { continue }
        let mut models = Vec::new();
        for m in p["models"].as_array().into_iter().flatten() {
            if m["enabled"] == false || m["available"] == false { continue; }
            let Some(id) = m["id"].as_str().filter(|id| !id.trim().is_empty()) else { continue };
            if instance == "opencode_ultra" && (id != "google-ai-plan/gemini-helium"
                || !::t3::client::ultra_permitted(catalog, true)) { continue; }
            let option = m["options"].as_array().and_then(|options| ::t3::text::effort_option(options));
            let choices = option.map(::t3::text::option_choices).unwrap_or_default();
            let efforts: Vec<String> = choices.iter()
                .filter_map(|(v, _)| v.as_str().filter(|s| *s != "t3:default").map(str::to_owned))
                .collect();
            let default_effort = choices.iter().find(|(_, d)| *d)
                .and_then(|(v, _)| v.as_str().filter(|s| *s != "t3:default").map(str::to_owned));
            let option_id = (!efforts.is_empty()).then(|| option.and_then(|o| o["id"].as_str()).map(str::to_owned)).flatten();
            let model = ui::T3Model { id: id.into(), name: m["label"].as_str().or(m["name"].as_str()).unwrap_or(id).into(), efforts, default_effort };
            flat.push(Known { instance: instance.into(), driver: driver.clone(), model: model.clone(), option: option_id });
            models.push(model);
        }
        if models.is_empty() { continue }
        out.push(ui::T3Instance { instance: instance.into(), name: p["displayName"].as_str().unwrap_or(instance).into(), driver, models });
    }
    (out, flat)
}

/// T3's live `orchestrator_capabilities` → the instances Background Tasks ▸ Model lists (every enabled one that can
/// run a thread in `RUNTIME_MODE` and lists models; the personal edition's Claude ones only), kept for the calls
/// (each model's effort option) and the menu's choices.
pub fn publish_catalog(catalog: &Value) -> Vec<ui::T3Instance> {
    let (list, mut flat) = parse(catalog, every_instance());
    let now = agent::now_ms();
    // The picker keeps unavailable harnesses in catalog order. Only usable
    // models reach the settings tool or become candidates for dispatch.
    let mut menu = Vec::new();
    for p in catalog["providers"].as_array().into_iter().flatten() {
        let Some(id) = p["providerInstanceId"].as_str() else { continue };
        let driver = p["driverKind"].as_str().unwrap_or(id);
        if !offered(driver, every_instance()) { continue }
        let ready = selectable(id, now);
        let models = list.iter().find(|i| i.instance == id && ready)
            .map(|i| i.models.clone()).unwrap_or_default();
        if models.is_empty() { flat.retain(|row| row.instance != id); }
        menu.push(ui::T3Instance { instance: id.into(), name: p["displayName"].as_str().unwrap_or(id).into(),
            driver: driver.into(), models });
    }
    set_known(flat);
    menu
}

pub fn catalog_unavailable() {
    if let Some(mut rows) = known() {
        rows.retain(|row| row.instance != "opencode_ultra" && row.instance != "muse");
        set_known(rows);
    }
}

/// The instances as last published, for the settings tool.
pub fn instances() -> Vec<ui::T3Instance> {
    let Some(k) = known() else { return vec![] };
    let mut out: Vec<ui::T3Instance> = Vec::new();
    for m in k {
        match out.iter_mut().find(|i| i.instance == m.instance) {
            Some(i) => i.models.push(m.model),
            None => out.push(ui::T3Instance { instance: m.instance.clone(), name: m.instance, driver: m.driver, models: vec![m.model] }),
        }
    }
    out
}

/// A model's effort levels as T3 lists them (empty: unknown, or none to pick).
pub fn efforts(instance: &str, model: &str) -> Vec<String> {
    known().into_iter().flatten().find(|k| k.instance == instance && k.model.id == model).map(|k| k.model.efforts).unwrap_or_default()
}

/// Manual menu picks and catalog rows must agree even if the quota changes while open.
pub(crate) fn selectable(instance: &str, now: u64) -> bool {
    agent::accounts::selectable(instance, now)
        && crate::background_gate::usable(&format!("t3:{instance}"), now)
        && crate::background_fallback::quota_board().and_then(|b| b.cached())
            .is_none_or(|rows| rows.iter().filter(|a| a.instance == instance).all(|a| agent::accounts::usable(a, now)))
}

pub(crate) fn menu_model_ok(instance: &str, model: &str) -> bool {
    choice_ok(instance) && selectable(instance, agent::now_ms()) &&
        known().is_none_or(|list| list.iter().any(|m| m.instance == instance && m.model.id == model))
}

/// Whether a menu choice is one this edition offers: a plausible instance id, and (once T3's list is known) a listed
/// instance this edition offers. Before the list loads the personal edition still refuses any Codex instance.
pub fn choice_ok(instance: &str) -> bool {
    let plain = !instance.is_empty() && instance.len() <= 128 && instance.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.');
    if !plain { return false }
    match known() {
        Some(k) => k.iter().any(|m| m.instance == instance && offered(&m.driver, every_instance())),
        _ => every_instance() || !instance.to_ascii_lowercase().contains("codex"),
    }
}

/// The effort a call asks T3 for: the level when the model lists it (or nothing is known); `"none"` maps to the lowest
/// listed level (so a canonical minimal job never jumps up to `"medium"`/`"high"` default); any other unlisted level
/// falls back to the model's default (`None`: T3 picks).
fn pick_effort(level: &str, listed: &[String], default: Option<&str>) -> Option<String> {
    if listed.is_empty() || listed.iter().any(|l| l == level) { return Some(level.to_owned()) }
    if level == "none" {
        if let Some(lowest) = wire::EFFORT_NAMES.iter().find(|n| listed.iter().any(|l| l == *n)) {
            return Some((*lowest).to_owned());
        }
    }
    default.map(str::to_owned)
}

/// The `modelSelection` of a call, generalized across all T3 drivers (Claude/Haiku, Codex/Luna/Astra, Antigravity/Neon,
/// Muse/Glimmer, OpenCode, Pi) both when T3's catalog is loaded and on a cold probe before the catalog arrives.
pub(crate) fn selection(instance: &str, model: &str, effort: &str) -> Value {
    let k = known().into_iter().flatten().find(|k| k.instance == instance && k.model.id == model);
    if let Some(k) = k {
        let mut s = json!({"instanceId": instance, "model": model});
        // ---- custom1204 ---- A model T3 lists with no effort option gets none: T3 refuses an unknown option.
        let Some(option) = k.option else { return s };
        if let Some(e) = pick_effort(effort, &k.model.efforts, k.model.default_effort.as_deref()) {
            s["options"] = json!({ option: e });
        }
        return s;
    }
    // Cold probe (catalog not yet loaded): infer option name and safe level range from the driver family so no harness
    // (Haiku, Luna, Astra, Neon, Glimmer, OpenCode, Pi) ever gets a rejected option name or unsupported effort level.
    let lower = instance.to_ascii_lowercase();
    if lower.contains("antigravity") {
        let level = match effort { "none" | "minimal" | "low" => "low", "medium" | "high" | "xhigh" => effort, _ => "low" };
        return json!({"instanceId": instance, "model": model, "options": {"thought_level": level}});
    }
    if lower.contains("codex") {
        let level = match effort { "none" | "minimal" | "low" => "low", "medium" | "high" | "xhigh" | "max" => effort, _ => "low" };
        return json!({"instanceId": instance, "model": model, "options": {"reasoningEffort": level}});
    }
    if instance == "muse" {
        if model.starts_with("meta-models/Muse-Glimmer-") {
            let level = match effort { "none" | "minimal" => "minimal", "low" | "medium" | "high" | "xhigh" => effort, _ => "high" };
            return json!({"instanceId": instance, "model": model, "options": {"reasoningEffort": level}});
        }
        return json!({"instanceId": instance, "model": model});
    }
    if lower.contains("opencode") || lower == "pi" || model.starts_with(&format!("{}/", crate::custom_opencode::PROVIDER_ID)) {
        return json!({"instanceId": instance, "model": model});
    }
    // Claude / Haiku default cold probe: Claude CLI never accepts `"none"` or `"minimal"` (minimum is `"low"`).
    let level = match effort { "none" | "minimal" => "low", other => other };
    json!({"instanceId": instance, "model": model, "options": {"effort": level}})
}

// ---------------------------------------------------------------------------------------------------------
// The endpoint.

/// "t3:" alone is the default instance: one provider id per instance.
fn interned(provider: &str) -> &'static str {
    static IDS: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let id = match ui::t3_instance(provider) { Some(i) => format!("{}{i}", ui::T3_PROVIDER_PREFIX), None => provider.to_owned() };
    let mut ids = IDS.lock().unwrap();
    if let Some(s) = ids.iter().find(|s| **s == id) { return s }
    let s: &'static str = Box::leak(id.into_boxed_str());
    ids.push(s);
    s
}

// A stale endpoint, default account or another model on the same driver is not an Ultra grant.
fn allowed_route(provider: &str, model: &str) -> bool {
    let instance = ui::t3_instance(provider).unwrap_or(provider);
    if crate::background_fallback::glimmer(provider, model) {
        let now = agent::now_ms();
        return instance == "muse" && selectable(instance, now)
            && known().is_none_or(|rows| rows.iter().any(|k| k.instance == instance && k.model.id == model));
    }
    if !agent::routing::promo_only(instance, model) { return true; }
    let now = agent::now_ms();
    let shared = crate::background_model::current();
    shared.provider == provider && shared.id == model
        && crate::edition::RELAY_ONLY && provider == "t3:opencode_ultra"
        && model == "google-ai-plan/gemini-helium"
        && known().is_some_and(|rows| rows.iter().any(|k|
            k.instance == instance && k.driver == "opencode" && k.model.id == model))
        && agent::accounts::routable(instance, now)
        && crate::background_gate::usable(provider, now)
        && crate::background_fallback::quota_board().and_then(|b| b.cached())
            .is_none_or(|rows| rows.iter().filter(|a| a.instance == instance).all(|a| agent::accounts::usable(a, now)))
}

/// A background choice on a T3 instance as an endpoint (`background_model::endpoint_for`): the provider id
/// "t3:<instance>", the model, no key but the marker that a client is there (no client, or an instance this edition
/// does not offer: no call). Unpriced (`Loop::for_endpoint`: not Anthropic), reasoning, the model's listed efforts.
pub fn endpoint(provider: &str, model: &str) -> crate::background_call::Endpoint {
    let instance = ui::t3_instance(provider).unwrap_or(ui::T3_DEFAULT_INSTANCE);
    let ok = allowed_route(provider, model) && available() && choice_ok(instance) && !model.trim().is_empty();
    crate::background_call::Endpoint {
        base: format!("t3://{instance}"),
        key: ok.then(|| agent::provider::NO_KEY.into()),
        timeout: TIMEOUT,
        model: Some(model.into()),
        provider: interned(provider),
        reasoning: true,
        efforts: efforts(instance, model),
        ..Default::default()
    }
}

// ---------------------------------------------------------------------------------------------------------
// One call.

/// `ask_tools_blocking` on a T3 instance: the tools run in Heimdall and a T3 thread cannot call them.
#[derive(Debug)]
pub struct NoToolsOnT3 { pub job: &'static str }
impl std::fmt::Display for NoToolsOnT3 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} needs tool calls, which a T3 background thread cannot make: not on T3 (pick an API or local model in Background Tasks ▸ Model for it)", self.job)
    }
}
impl std::error::Error for NoToolsOnT3 {}

/// The one message a call's thread gets (a rolling session's: its first, `session_message`).
pub fn message(c: &Call) -> String {
    if c.session.is_some() || !c.history.is_empty() { return session_message(c) }
    format!("{TITLE} A one-time, stateless background call from Heimdall (job: {job}). Use no tools at all: read no files, run no \
commands, search nothing, call nothing; everything you need is below. Answer with only one JSON value that matches the JSON \
schema below: no other text, no Markdown fence.\n\n<instructions>\n{system}\n</instructions>\n\n<json_schema>\n{schema}\n</json_schema>\n\n\
<input>\n{prompt}\n</input>\n\nAnswer now with only the JSON.",
        job = c.job, system = c.system, schema = c.schema, prompt = c.prompt.text())
}

/// A rolling session's first message: the same rules and parts as `message`, the earlier turns (each its input and
/// the answer given), then the new input. Later turns get `next_message` alone.
pub fn session_message(c: &Call) -> String {
    let mut earlier = String::new();
    if !c.history.is_empty() {
        earlier.push_str("<earlier_turns>\n");
        for t in &c.history { earlier.push_str(&format!("<turn>\n<input>\n{}\n</input>\n<answer>\n{}\n</answer>\n</turn>\n", t.user.text(), t.assistant)); }
        earlier.push_str("</earlier_turns>\n\n");
    }
    format!("{TITLE} A rolling background session from Heimdall (job: {job}): each later message in this thread brings the next \
input. Use no tools at all: read no files, run no commands, search nothing, call nothing; everything you need is in this \
conversation. Answer every input with only one JSON value that matches the JSON schema below: no other text, no Markdown \
fence.\n\n<instructions>\n{system}\n</instructions>\n\n<json_schema>\n{schema}\n</json_schema>\n\n{earlier}<input>\n{prompt}\n\
</input>\n\nAnswer now with only the JSON.",
        job = c.job, system = c.system, schema = c.schema, prompt = c.prompt.text())
}

/// A rolling session's later turn: the new input alone.
pub fn next_message(c: &Call) -> String { format!("<input>\n{}\n</input>\n\nAnswer now with only the JSON.", c.prompt.text()) }

/// The JSON in a reply: the whole text (after a fence or `</think>`), else from its first `{`/`[` to its last `}`/`]`.
pub fn extract(text: &str) -> Option<Value> {
    let t = wire::json_text(text);
    if let Ok(v) = serde_json::from_str::<Value>(&t) { return Some(v) }
    let start = t.find(['{', '['])?;
    let end = t.rfind(['}', ']'])?;
    (end > start).then(|| serde_json::from_str(&t[start..=end]).ok()).flatten()
}

fn type_ok(v: &Value, t: &str) -> bool {
    match t {
        "object" => v.is_object(),
        "array" => v.is_array(),
        "string" => v.is_string(),
        "boolean" => v.is_boolean(),
        "number" => v.is_number(),
        "integer" => v.is_i64() || v.is_u64(),
        "null" => v.is_null(),
        _ => true,
    }
}
fn types_ok(v: &Value, t: &Value) -> bool {
    match t {
        Value::String(t) => type_ok(v, t),
        Value::Array(ts) => ts.iter().filter_map(Value::as_str).any(|t| type_ok(v, t)),
        _ => true,
    }
}

/// The schema's top-level shape: the type, the required keys, and each present property's own type.
pub fn check_shape(v: &Value, schema: &Value) -> std::result::Result<(), String> {
    if !types_ok(v, &schema["type"]) { return Err(format!("it is not a JSON {}", schema["type"].as_str().unwrap_or("value of the schema's type"))) }
    let Some(o) = v.as_object() else { return Ok(()) };
    for key in schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if !o.contains_key(key) { return Err(format!("it lacks \"{key}\"")) }
    }
    for (key, value) in o {
        let t = &schema["properties"][key]["type"];
        if !types_ok(value, t) { return Err(format!("\"{key}\" is not {}", t)) }
    }
    Ok(())
}

/// The reset a usage-limit reply states ("Claude AI usage limit reached|1793066649": seconds).
pub fn stated_reset(reply: &str) -> Option<u64> {
    let (_, rest) = reply.split_once('|')?;
    let digits: String = rest.trim().chars().take_while(char::is_ascii_digit).collect();
    let n: u64 = digits.parse().ok()?;
    Some(if n < 100_000_000_000 { n * 1000 } else { n })
}

/// One thread's run, as followed.
#[derive(Debug, PartialEq)]
enum Follow {
    /// Completed, with its last assistant message.
    Reply(Option<String>),
    /// A tool item, or a wait on an approval or question.
    Tool(String),
    /// Failed, interrupted, cancelled: the status and any reply.
    Failed(String, Option<String>),
}

/// A call's job, owned (the work runs on another runtime).
struct Job {
    job: &'static str,
    provider: &'static str,
    instance: String,
    model: String,
    effort: String,
    message: String,
    schema: Value,
    hash: u64,
    /// A rolling session's key, the turns before this one, and the new turn alone (`next_message`).
    session: Option<String>,
    turns: usize,
    next: String,
}

/// A rolling session's thread, in memory only.
#[derive(Clone, Debug)]
struct Session {
    key: String,
    job: &'static str,
    thread: String,
    /// The turns it has answered.
    turns: usize,
    /// The last timeline position read: the next turn reads only its own items.
    after: Option<u64>,
    /// The run of the last answered turn: a send that names no run never follows that one again.
    run: Option<String>,
    /// Instance, model, effort, prompt hash and project it runs on: any change relaunches.
    on: (String, String, String, u64, String),
}

#[cfg(not(test))]
static SESSIONS: std::sync::Mutex<Vec<Session>> = std::sync::Mutex::new(Vec::new());
#[cfg(not(test))]
fn sessions<T>(f: impl FnOnce(&mut Vec<Session>) -> T) -> T { f(&mut SESSIONS.lock().unwrap()) }
#[cfg(test)]
thread_local! { static SESSIONS: std::cell::RefCell<Vec<Session>> = const { std::cell::RefCell::new(Vec::new()) }; }
#[cfg(test)]
fn sessions<T>(f: impl FnOnce(&mut Vec<Session>) -> T) -> T { SESSIONS.with(|s| f(&mut s.borrow_mut())) }

/// The sessions `gone` picks, taken out of the map.
fn take_sessions(gone: impl Fn(&Session) -> bool) -> Vec<Session> {
    sessions(|all| {
        let (out, kept): (Vec<Session>, Vec<Session>) = std::mem::take(all).into_iter().partition(|s| gone(s));
        *all = kept;
        out
    })
}

/// The job is done with a rolling session (`Call::session`): its thread, if one is open, is archived. A later call with
/// the same key launches anew.
pub fn end_session(session: &str) {
    let gone = take_sessions(|s| s.key == session);
    if gone.is_empty() { return }
    let Some(r) = registered() else { return };
    let own = r.own_runtime;
    let work = async move { for s in gone { cleanup(&r, s.job, &s.thread, false).await } };
    if own { runtime().spawn(work); return }
    match tokio::runtime::Handle::try_current() {
        Ok(h) => { h.spawn(work); }
        Err(_) => match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(rt) => rt.block_on(work),
            Err(err) => eprintln!("Background tasks: the session {session}'s T3 thread was not archived: {err:#}"),
        },
    }
}

/// One call on `e`'s T3 instance (`background_call::ask`).
pub async fn ask(e: &crate::background_call::Endpoint, c: &Call<'_>) -> Result<Answer> {
    let account = ui::t3_instance(e.provider).unwrap_or(ui::T3_DEFAULT_INSTANCE);
    if crate::background_fallback::glimmer(e.provider, e.model.as_deref().unwrap_or_default())
        || crate::background_fallback::glimmer(e.provider, &c.model) {
        anyhow::ensure!(e.key.is_some() && e.model.as_deref() == Some(c.model.as_str())
            && allowed_route(e.provider, &c.model), "Muse Glimmer background selection unavailable");
    }
    if agent::routing::promo_only(account, &c.model)
        || agent::routing::promo_only(account, e.model.as_deref().unwrap_or_default()) {
        anyhow::ensure!(e.key.is_some() && e.model.as_deref() == Some(c.model.as_str())
            && allowed_route(e.provider, &c.model), "Ultra background selection unavailable");
    }
    // Setup's agent check asks before Agent is on (setup_ready.rs).
    if c.job != crate::pipeline::setup_ready::AGENT_CHECK_JOB { crate::background_gate::check()?; }
    crate::background_gate::quota_check(e.provider, agent::now_ms())?;
    let r = registered().context("T3 is not connected: no T3 background call")?;
    let instance = ui::t3_instance(e.provider).unwrap_or(ui::T3_DEFAULT_INSTANCE).to_owned();
    // Review 1201 #1: only while this instance's own provider's host is down.
    if c.job != crate::pipeline::setup_ready::AGENT_CHECK_JOB { crate::background_gate::network_check(&instance)?; }
    anyhow::ensure!(choice_ok(&instance), "the T3 instance {instance} is not offered for background tasks");
    // Bug note 2026-11-21T19-15-58-2: a message over T3's cap is fitted under it, never refused whole.
    let job = Job { job: c.job, provider: interned(e.provider), instance, model: c.model.clone(), effort: c.effort.to_owned(), message: fit(c, message),
        schema: c.schema.clone(), hash: crate::background_call::prompt_hash(c), session: c.session.clone().filter(|s| !s.is_empty() && !agent::routing::promo_only(account, &c.model)), turns: c.history.len(),
        // A later turn carries the new input alone: no earlier turns to leave out.
        next: fit(&Call { history: Vec::new(), ..c.clone() }, next_message) };
    let result = if r.own_runtime { runtime().spawn(run(r, job)).await.context("the background T3 call stopped")? } else { run(r, job).await };
    if crate::background_fallback::glimmer(e.provider, &c.model) {
        match &result {
            Ok(_) => crate::background_fallback::glimmer_succeeded(c.job),
            Err(err) => {
                if !err.is::<Stopped>() && crate::background_fallback::glimmer_unreachable(err) {
                    crate::background_gate::backend_down(e.provider, &format!("{err:#}"), agent::now_ms());
                }
                crate::background_fallback::glimmer_failed(c.job, err.is::<Stopped>());
            }
        }
    }
    result
}

fn line(j: &Job, outcome: &'static str) {
    crate::background_call::record(&Run { job: j.job, model: format!("{}/{}", j.provider, j.model), hash: j.hash, usage: Usage::default(), usd: 0.0, outcome, at_ms: agent::now_ms() });
}

fn stopped(reason: String) -> anyhow::Error { Stopped { usage: Usage::default(), usd: 0.0, reason }.into() }

async fn run(r: Registered, j: Job) -> Result<Answer> {
    let start = tokio::time::Instant::now();
    let work_until = start + r.limits.total;
    let left = |cap: Duration| work_until.saturating_duration_since(tokio::time::Instant::now()).min(cap);
    let project = match tokio::time::timeout_at(work_until, project(&*r.calls, &r.folder)).await {
        Ok(p) => p.inspect_err(|e| { t3_down(e); })?,
        Err(_) => bail!("T3 did not answer in time (the background project)"),
    };
    let on = (j.instance.clone(), j.model.clone(), j.effort.clone(), j.hash, project.clone());
    // A rolling session: the job's other segments are over (compaction); its own thread takes the new turn alone when it
    // has answered every earlier one on the same instance, model, effort and prompt, else it is replaced.
    let mut resumed = None;
    if let Some(key) = &j.session {
        for old in take_sessions(|s| s.job == j.job && s.key != *key) { cleanup(&r, j.job, &old.thread, false).await; }
        for s in take_sessions(|s| s.key == *key) {
            if resumed.is_none() && s.turns == j.turns && s.on == on { resumed = Some(s) } else { cleanup(&r, j.job, &s.thread, false).await; }
        }
    }
    // The thread this call works on is never swept while the call runs (night review, 6 Nov): a resumed session is out
    // of the session list until it answers.
    let mut in_flight = InFlight(None);
    if let Some(s) = &resumed { in_flight.hold(&s.thread) }
    let resumed = match resumed {
        Some(s) => match send(&*r.calls, &s.thread, &j.next, left(Duration::from_secs(60))).await {
            Ok(run_id) => Some((s, run_id)),
            // A thread that no longer takes a turn (archived or gone in T3) is replaced by a fresh launch.
            Err(err) => {
                eprintln!("Background tasks · {}: the session's T3 thread {} took no turn ({err:#}); a new one starts with the whole history", j.job, s.thread);
                cleanup(&r, j.job, &s.thread, true).await;
                if t3_down(&err) { return Err(err.context(format!("T3 did not take the {} turn", j.job))) }
                None
            }
        },
        None => None,
    };
    let (thread, mut run_id, mut after, stale) = match resumed {
        Some((s, run_id)) => (s.thread, run_id, s.after, s.run),
        None => {
            // A session's thread left open by an earlier process (the map is in memory) or an archive that failed.
            if j.session.is_some() { sweep(&r, j.job, &project).await; }
            let (t, run_id) = launch(&r, &j, &project, left(Duration::from_secs(60))).await?;
            (t, run_id, None, None)
        }
    };
    in_flight.hold(&thread);
    let followed = tokio::time::timeout_at(work_until, follow(&*r.calls, &thread, &mut run_id, stale.as_deref(), r.limits.slice, &mut after)).await;
    // A run that still works is stopped, and the thread is archived, but a rolling session's thread that answered.
    let still_running = !matches!(followed, Ok(Ok(Follow::Reply(_) | Follow::Failed(..))));
    let answer = judge(&r, &j, followed);
    match (&j.session, &answer) {
        (Some(key), Ok(_)) => {
            let s = Session { key: key.clone(), job: j.job, thread, turns: j.turns + 1, after, run: run_id, on };
            // A call of the same session that ran meanwhile left its own thread: the newest answer's stays.
            for old in take_sessions(|o| o.key == *key) { cleanup(&r, j.job, &old.thread, false).await; }
            sessions(|all| all.push(s));
        }
        _ => cleanup(&r, j.job, &thread, still_running).await,
    }
    answer
}

/// T3's cap on a `t3_thread_launch` message, in characters as T3 counts them: JavaScript string length, UTF-16 code
/// units (an emoji is two).
pub const LAUNCH_MAX_CHARS: usize = 120_000;

/// A message's length as T3 measures it.
pub fn t3_len(s: &str) -> usize { s.encode_utf16().count() }

// ---- n1122/misc: fitting a message under T3's cap (bug note 2026-11-21T19-15-58-2) ----

/// What a fitted message stays under: T3's cap less room for the cut's own marker and rounding.
pub const FIT_MAX_CHARS: usize = LAUNCH_MAX_CHARS - 2_000;

/// `render(c)` (the launch's `message` or a later turn's `next_message`), fitted under T3's cap. The Plan refresher's
/// 170,627-character message was refused whole on 21 Nov; now every background job's call is cut instead: a rolling
/// session's oldest earlier turns go first, then the input loses its middle, the head (headers, the summary, the
/// setting) and the tail (the newest lines, the live state, the instruction) kept. A job that knows its own input
/// better trims it first (the refresher drops its oldest conversation lines); this is the guard under every job.
/// The rules, schema and wrapper are never cut: a message still over the cap after this is refused by `too_long`.
pub fn fit(c: &Call, render: fn(&Call) -> String) -> String {
    let whole = render(c);
    let n = t3_len(&whole);
    if n <= LAUNCH_MAX_CHARS { return whole }
    let mut c = c.clone();
    let mut dropped = 0;
    while !c.history.is_empty() && t3_len(&render(&c)) > FIT_MAX_CHARS {
        c.history.remove(0);
        dropped += 1;
    }
    let mut out = render(&c);
    let over = t3_len(&out).saturating_sub(FIT_MAX_CHARS);
    if over > 0 {
        let text = c.prompt.text();
        c.prompt = Prompt::from(cut_middle(&text, over).as_str());
        out = render(&c);
    }
    eprintln!("Background tasks · {}: the message was {n} characters, over T3's {LAUNCH_MAX_CHARS}; cut to {}{}", c.job, t3_len(&out),
        if dropped > 0 { format!(" ({dropped} earlier turns left out)") } else { String::new() });
    out
}

/// `text` less at least `cut` UTF-16 units from its middle, at line ends where it can: a quarter of what stays is the
/// head, the rest the tail, and a marker says how much went.
pub fn cut_middle(text: &str, cut: usize) -> String {
    let total = t3_len(text);
    let marker = |n: usize| format!("\n[… {n} characters cut here: the input was over T3's {LAUNCH_MAX_CHARS}-character limit …]\n");
    let room = marker(total).encode_utf16().count();
    let keep = total.saturating_sub(cut + room);
    let head_units = keep / 4;
    let tail_units = keep - head_units;
    // Byte offsets: the head ends at `h`, the tail starts at `t`.
    let mut h = 0;
    let mut used = 0;
    for (i, ch) in text.char_indices() {
        if used + ch.len_utf16() > head_units { break }
        used += ch.len_utf16();
        h = i + ch.len_utf8();
    }
    let mut t = text.len();
    let mut used = 0;
    for (i, ch) in text.char_indices().rev() {
        if used + ch.len_utf16() > tail_units { break }
        used += ch.len_utf16();
        t = i;
    }
    if t < h { t = h }
    // Whole lines: the head back to its last line end, the tail on from its first (when one is near).
    if let Some(nl) = text[..h].rfind('\n').filter(|&nl| nl + 1 >= h / 2) { h = nl + 1 }
    if let Some(nl) = text[t..].find('\n').filter(|&nl| nl <= (text.len() - t) / 2) { t += nl + 1 }
    let gone = t3_len(&text[h..t]);
    format!("{}{}{}", &text[..h], marker(gone), &text[t..])
}

// ---- end n1122/misc ----

/// A message T3 would refuse for its length: the call is stopped, not retried (the same input is refused every time;
/// 8 Nov, Goals retried one 18 times).
fn too_long(message: &str) -> Option<anyhow::Error> {
    let n = t3_len(message);
    (n > LAUNCH_MAX_CHARS).then(|| stopped(format!("the message is {n} characters, over T3's {LAUNCH_MAX_CHARS}")))
}

/// T3 refused the call's arguments (its schema's validation: "Invalid parameters for tool …", a value too long): the
/// same input fails the same way every time, so the call is settled, never retried unchanged (bug note
/// 2026-11-08T02-03-41: the refusal itself was retried 18 times).
pub fn rejected_arguments(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("invalid parameters for tool") || lower.contains("expected a value with a length")
}

/// The launch of a call's thread in `project`: its id and run.
async fn launch(r: &Registered, j: &Job, project: &str, deadline: Duration) -> Result<(String, Option<String>)> {
    if let Some(e) = too_long(&j.message) { return Err(e) }
    // The title carries the request's own tag, so a launch whose answer was lost can still be found and cleaned up.
    let request = uuid::Uuid::new_v4().simple().to_string();
    let tag = &request[..12];
    let title = match &j.session { Some(key) => format!("{TITLE} {} {key} {tag}", j.job), None => format!("{TITLE} {} {tag}", j.job) };
    // Search the exact slug again immediately before dispatch. The broad list is capped,
    // and is only a menu snapshot. Neither a stale allow nor a failed read grants a turn.
    if agent::routing::promo_only(&j.instance, &j.model) {
        let fresh = r.calls.call("orchestrator_capabilities", json!({"search":j.model}), deadline).await?;
        let (_, rows) = parse(&fresh, every_instance());
        anyhow::ensure!(rows.iter().any(|k| k.instance == j.instance && k.driver == "opencode"
            && k.model.id == j.model), "Ultra unavailable in current T3 catalog");
    }
    let args = json!({"projectId": project, "title": title, "generateTitle": false, "message": j.message,
        "modelSelection": selection(&j.instance, &j.model, &j.effort), "runtimeMode": runtime_mode(&driver_of(&j.instance).unwrap_or_else(|| j.instance.clone())), "interactionMode": "default",
        "workspaceStrategy": {"type": "root"}, "clientRequestId": request});
    anyhow::ensure!(allowed_route(j.provider, &j.model), "{} / {} unavailable before launch", j.instance, j.model);
    let launched = r.calls.call("t3_thread_launch", args, deadline).await;
    match launched.as_ref().ok().and_then(|v| v["threadId"].as_str()) {
        Some(t) => Ok((t.to_owned(), launched.as_ref().ok().and_then(|v| v["runId"].as_str()).map(str::to_owned))),
        None => {
            // T3 may have made the thread before the answer was lost (a timeout, a dropped connection, an answer without
            // its id): found by its tag, it is stopped and archived like any other.
            if let Some(t) = find_launched(&*r.calls, project, tag, r.limits.cleanup).await { cleanup(r, j.job, &t, true).await; }
            Err(match launched {
                Err(err) => {
                    // T3 down: every instance. A refused launch (T3_TOOL_FAILED: a project, an argument) is this job's
                    // failure and changes no backend (review 30 Oct).
                    t3_down(&err);
                    let text = format!("{err:#}");
                    if text.to_ascii_lowercase().contains("project") { forget_project(&r.folder); }
                    if rejected_arguments(&text) {
                        line(j, "rejected");
                        return Err(stopped(format!("T3 did not start the {} thread: it refused the arguments ({})", j.job, bounded(&text, 300))));
                    }
                    err.context(format!("T3 did not start the {} thread", j.job))
                }
                Ok(_) => anyhow::anyhow!("T3 launch lacks a thread id"),
            })
        }
    }
}

/// Archives the job's session threads (`[heimdall-bg] <job> <key> <tag>`) that no session holds: a restart lost the
/// map, or an archive failed while T3 was away. Read before each session launch (once a segment); a stateless call's
/// title (`[heimdall-bg] <job> <tag>`) is never taken for one.
///
/// T3's list has no archived filter, so it may bring back threads long archived: those it marks (`archived`,
/// `archivedAt`) and those this process archived are skipped, at most `SWEEP_MAX` are archived a sweep, and the whole
/// sweep has one cleanup deadline (review 31 Oct: up to 50 re-archives, each with its own deadline, ate the launch's
/// budget). What is left over goes at the next session launch.
async fn sweep(r: &Registered, job: &'static str, project: &str) {
    if tokio::time::timeout(r.limits.cleanup, sweep_within(r, job, project)).await.is_err() {
        eprintln!("Background tasks · {job}: the sweep of old session threads stopped at its {} ms; the rest goes next launch", r.limits.cleanup.as_millis());
    }
}

/// Session threads archived a sweep, at most.
const SWEEP_MAX: usize = 5;

async fn sweep_within(r: &Registered, job: &'static str, project: &str) {
    let prefix = format!("{TITLE} {job} ");
    let Ok(page) = r.calls.call("t3_thread_list", json!({"projectId": project, "titleContains": prefix, "limit": 50}), r.limits.cleanup).await else { return };
    let held: Vec<String> = sessions(|all| all.iter().map(|s| s.thread.clone()).collect());
    let mut done = 0;
    for t in page["threads"].as_array().into_iter().flatten() {
        if done == SWEEP_MAX { break }
        let (Some(id), Some(title)) = (t["threadId"].as_str(), t["title"].as_str()) else { continue };
        let rest: Vec<&str> = title.strip_prefix(&prefix).map(|r| r.split(' ').collect()).unwrap_or_default();
        let session_title = rest.len() == 2 && rest[1].len() == 12 && rest[1].bytes().all(|b| b.is_ascii_hexdigit());
        let gone = t["archived"] == true || t["archivedAt"].as_str().is_some_and(|a| !a.is_empty()) || was_archived(id);
        if !session_title || gone || held.iter().any(|h| h == id) { continue }
        let running = ["preparing", "queued", "starting", "running", "waiting"].contains(&t["status"].as_str().unwrap_or(""));
        cleanup(r, job, id, running).await;
        done += 1;
    }
}

/// Threads this process archived (the newest `ARCHIVED_KEEP`), so a sweep never archives them again.
const ARCHIVED_KEEP: usize = 512;
#[cfg(not(test))]
static ARCHIVED: std::sync::Mutex<std::collections::VecDeque<String>> = std::sync::Mutex::new(std::collections::VecDeque::new());
#[cfg(not(test))]
fn archived<T>(f: impl FnOnce(&mut std::collections::VecDeque<String>) -> T) -> T { f(&mut ARCHIVED.lock().unwrap()) }
#[cfg(test)]
thread_local! { static ARCHIVED: std::cell::RefCell<std::collections::VecDeque<String>> = const { std::cell::RefCell::new(std::collections::VecDeque::new()) }; }
#[cfg(test)]
fn archived<T>(f: impl FnOnce(&mut std::collections::VecDeque<String>) -> T) -> T { ARCHIVED.with(|a| f(&mut a.borrow_mut())) }
fn was_archived(thread: &str) -> bool { archived(|a| a.iter().any(|t| t == thread)) }
fn mark_archived(thread: &str) {
    archived(|a| {
        if a.len() == ARCHIVED_KEEP { a.pop_front(); }
        a.push_back(thread.to_owned());
    })
}

/// A rolling session's next turn into its open thread: the run it started.
async fn send(calls: &dyn Calls, thread: &str, message: &str, deadline: Duration) -> Result<Option<String>> {
    let r = calls.call("t3_thread_send", json!({"threadId": thread, "message": message, "mode": "auto", "clientRequestId": uuid::Uuid::new_v4().to_string()}), deadline).await?;
    Ok(r["runId"].as_str().map(str::to_owned))
}

/// The followed run as the call's outcome, its ledger line written.
fn judge(r: &Registered, j: &Job, followed: std::result::Result<Result<Follow>, tokio::time::error::Elapsed>) -> Result<Answer> {
    let followed = match followed {
        Err(_) => { line(j, "timed out"); return Err(stopped(format!("the T3 thread did not answer within {} s", r.limits.total.as_secs()))) }
        Ok(f) => f.inspect_err(|err| { t3_down(err); line(j, "failed"); })?,
    };
    let reply = match followed {
        Follow::Tool(what) => { line(j, "refused"); return Err(stopped(format!("the model asked for a tool ({what}); a T3 background call uses none, so the run was stopped"))) }
        Follow::Failed(status, reply) => {
            // The provider's error as the reply, or T3's own notes about the run ("title: text [item id]", `follow`).
            if let Some(text) = reply.as_deref().filter(|t| t.lines().any(|l| agent::emergency::harness_error_reply(l) || l.ends_with(']'))) { spent(j, text); }
            line(j, "failed");
            bail!("the T3 run on {} ended {status}{}", j.instance, reply.map(|t| format!(": {}", bounded(&t, 300))).unwrap_or_default());
        }
        Follow::Reply(reply) => reply,
    };
    let Some(text) = reply.filter(|t| !t.trim().is_empty()) else { line(j, "failed"); return Err(stopped("the answer has no text".into())) };
    if agent::emergency::harness_error_reply(&text) {
        spent(j, &text);
        line(j, "failed");
        bail!("{} could not run: {}", j.instance, bounded(&text, 300));
    }
    crate::background_gate::quota_back(j.provider);
    let Some(v) = extract(&text) else { line(j, "failed"); return Err(stopped("the answer is not JSON".into())) };
    if let Err(why) = check_shape(&v, &j.schema) {
        // Night 8 Nov log sweep, finding 2: the rejected answer itself, so the next failure can be read.
        eprintln!("Background tasks · {}: the answer fails the schema ({why}): {}", j.job, bounded(&text, 600));
        line(j, "failed");
        return Err(stopped(format!("the answer is not the JSON the schema asks for: {why}")));
    }
    line(j, "answered");
    Ok(Answer { text: v.to_string(), usage: Usage::default(), usd: 0.0 })
}

/// Interrupt (when it may still run) and archive a call's thread, each with the cleanup deadline of its own.
async fn cleanup(r: &Registered, job: &str, thread: &str, interrupt: bool) {
    if interrupt {
        if let Err(err) = r.calls.call("t3_thread_interrupt", json!({"threadId": thread}), r.limits.cleanup).await {
            eprintln!("Background tasks · {job}: the T3 thread {thread} was not interrupted: {err:#}");
        }
    }
    match r.calls.call("t3_thread_organize", json!({"threadId": thread, "action": "archive"}), r.limits.cleanup).await {
        Ok(_) => mark_archived(thread),
        // Archived already (by Toby, or an earlier sweep): done, never swept again.
        Err(err) if format!("{err:#}").contains("already archived") => mark_archived(thread),
        Err(err) => eprintln!("Background tasks · {job}: the T3 thread {thread} was not archived: {err:#}"),
    }
}

// ---- stale background threads (bug note 2026-11-06T02-06-02) ----
// 3 Nov 18:43: T3 hung, the island agent's launch timed out ("T3 did not start the island agent thread: T3_TIMEOUT …
// A mutation may have been accepted"), T3 made the thread anyway, `find_launched` could not see it in time, and the
// thread sat "preparing" for 55 hours as an agent at work. A one-call thread's state is in memory only and `sweep`
// covers session threads, so nothing reaped it, nor any call's thread a quit cut short. Now the app sweeps every
// `[heimdall-bg]` thread still active past every call's deadline: interrupted and archived (T3 has no delete).

/// A background thread still active this long after its last change is past every call's deadline (`TIMEOUT`, with
/// room for its cleanup): no call of any process follows it any more.
pub const STALE_AFTER: Duration = Duration::from_secs(TIMEOUT.as_secs() + 120);

/// Whether a listed thread is a background call's thread left active past `STALE_AFTER` (its newest of `createdAt` and
/// `updatedAt`). A thread without a readable time is never taken for one.
pub fn stale(t: &Value, now_ms: u64) -> bool {
    let ms = |k: &str| t[k].as_str().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.timestamp_millis().max(0) as u64);
    let active = ["preparing", "queued", "starting", "running", "waiting"].contains(&t["status"].as_str().unwrap_or(""));
    let ours = t["title"].as_str().is_some_and(|x| x.starts_with(TITLE));
    let archived = t["archived"] == true || t["archivedAt"].as_str().is_some_and(|a| !a.is_empty());
    let last = ms("createdAt").max(ms("updatedAt"));
    ours && active && !archived && last.is_some_and(|l| now_ms.saturating_sub(l) >= STALE_AFTER.as_millis() as u64)
}

/// Threads a call is working on right now: the sweep leaves them alone.
fn in_flight<T>(f: impl FnOnce(&mut std::collections::HashSet<String>) -> T) -> T {
    static IN_FLIGHT: std::sync::Mutex<Option<std::collections::HashSet<String>>> = std::sync::Mutex::new(None);
    f(IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default))
}
/// Holds one thread in `in_flight` until the call ends (dropped on every return path).
struct InFlight(Option<String>);
impl InFlight {
    fn hold(&mut self, thread: &str) {
        if self.0.as_deref() == Some(thread) { return }
        if let Some(old) = self.0.take() { in_flight(|s| s.remove(&old)); }
        in_flight(|s| s.insert(thread.to_owned()));
        self.0 = Some(thread.to_owned());
    }
}
impl Drop for InFlight {
    fn drop(&mut self) {
        if let Some(t) = self.0.take() { in_flight(|s| s.remove(&t)); }
    }
}

/// One sweep: at most `SWEEP_MAX` stale threads (`stale`) of any project interrupted and archived, never a session's
/// own thread nor one this process archived. Returns how many; a list call that fails is the error, logged by the
/// periodic sweep (night review H5, 6 Nov: it returned 0 silently, so the log could not say whether a sweep ran).
async fn sweep_stale(r: &Registered) -> Result<usize> {
    let args = json!({"allProjects": true, "titleContains": TITLE, "statuses": ["preparing", "queued", "starting", "running", "waiting"], "limit": 50});
    let page = r.calls.call("t3_thread_list", args, r.limits.cleanup).await.context("the stale-thread sweep could not list T3's threads")?;
    let held: Vec<String> = sessions(|all| all.iter().map(|s| s.thread.clone()).collect());
    let now = agent::now_ms();
    let mut done = 0;
    for t in page["threads"].as_array().into_iter().flatten() {
        if done == SWEEP_MAX { break }
        let Some(id) = t["threadId"].as_str() else { continue };
        if !stale(t, now) || held.iter().any(|h| h == id) || in_flight(|s| s.contains(id)) || was_archived(id) { continue }
        eprintln!("Background tasks: the T3 thread {id} ('{}') was still {} past every call's deadline; interrupted and archived",
            bounded(t["title"].as_str().unwrap_or(""), 80), t["status"].as_str().unwrap_or("?"));
        cleanup(r, "stale sweep", id, true).await;
        done += 1;
    }
    Ok(done)
}

/// The app's periodic sweep (`set_client`), on this module's own runtime, for the life of the process.
#[cfg(not(test))]
fn start_stale_sweeps() {
    /// The first sweep this long after T3 is connected, then one every `STALE_EVERY`.
    const STALE_FIRST: Duration = Duration::from_secs(60);
    const STALE_EVERY: Duration = Duration::from_secs(10 * 60);
    static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if STARTED.swap(true, std::sync::atomic::Ordering::SeqCst) { return }
    runtime().spawn(async {
        tokio::time::sleep(STALE_FIRST).await;
        loop {
            if let Some(r) = registered() {
                match tokio::time::timeout(Duration::from_secs(120), sweep_stale(&r)).await {
                    Ok(Ok(_)) => {}
                    Ok(Err(e)) => eprintln!("Background tasks: {e:#}; trying again in {} min", STALE_EVERY.as_secs() / 60),
                    Err(_) => eprintln!("Background tasks: the stale-thread sweep took over 120 s and was stopped; trying again in {} min", STALE_EVERY.as_secs() / 60),
                }
            }
            tokio::time::sleep(STALE_EVERY).await;
        }
    });
}
#[cfg(test)]
fn start_stale_sweeps() {}
// ---- end stale background threads ----

/// The thread a launch made whose answer was lost: the project's thread whose title has the request's tag (two looks,
/// a moment apart, as T3 may still be making it).
async fn find_launched(calls: &dyn Calls, project: &str, tag: &str, deadline: Duration) -> Option<String> {
    for attempt in 0..2 {
        if attempt > 0 { tokio::time::sleep(Duration::from_millis(500)).await; }
        let Ok(page) = calls.call("t3_thread_list", json!({"projectId": project, "titleContains": tag, "limit": 5}), deadline).await else { continue };
        let found = page["threads"].as_array().into_iter().flatten()
            .find(|t| t["title"].as_str().is_some_and(|x| x.contains(tag))).and_then(|t| t["threadId"].as_str()).map(str::to_owned);
        if found.is_some() { return found }
    }
    None
}

/// A harness error reply, classified like the API wires' (`background_gate::fault`): a usage limit, a 429 or spent
/// credit starts the instance's quota episode (its stated reset when there is one); overloaded, a 5xx, no connection or
/// the sign-in lost marks it down; anything else ("prompt is too long", a 400) is this job's failure and changes nothing.
fn spent(j: &Job, text: &str) {
    let now = agent::now_ms();
    // T3's limit report (`agent::limits`): spent, with the reset it names ("resets 1pm", the notice's own reset).
    let limit = agent::limits::parse(text, now);
    let fault = if limit.is_some() { Some(crate::background_gate::Fault::Spent) } else { crate::background_gate::fault(None, text) };
    crate::background_gate::mark_fault(j.provider, fault, stated_reset(text).or(limit.and_then(|l| l.reset_ms)), &bounded(text, 80), now);
}

/// T3 itself did not answer (not running, not connected): every T3 instance falls back until it does. True when so.
fn t3_down(err: &anyhow::Error) -> bool {
    let text = format!("{err:#}");
    let down = ["T3_UNAVAILABLE", "T3_AUTH_REQUIRED", "T3_TRANSPORT_ERROR"].iter().any(|c| text.contains(c));
    if down { crate::background_gate::backend_down(crate::background_gate::T3_ALL, "T3 is not running or not connected", agent::now_ms()); }
    down
}

fn bounded(s: &str, chars: usize) -> String { s.chars().take(chars).collect() }

/// The run until it ends, a tool appears, or it waits on Toby.
/// `after`: the last position already read (a rolling session's earlier turns), moved on as items are read. `stale`: the
/// previous turn's run, never taken for this one when the send named none (T3 queued it).
async fn follow(calls: &dyn Calls, thread: &str, run: &mut Option<String>, stale: Option<&str>, slice: Duration, after: &mut Option<u64>) -> Result<Follow> {
    let mut last: Option<String> = None;
    // T3's notices and errors for this run (a usage limit, a provider error): the failure's own words.
    let mut notes: Vec<String> = Vec::new();
    let mut saw_error = false;
    loop {
        let mut args = json!({"threadId": thread, "timeoutMs": slice.as_millis() as u64});
        if let Some(r) = run.as_ref() { args["runId"] = json!(r); }
        let w = calls.call("t3_thread_wait", args, slice + Duration::from_secs(15)).await?;
        let (tool, waiting, latest) = read_activity(calls, thread, after, &mut last, &mut notes, &mut saw_error).await?;
        if let Some(kind) = tool { return Ok(Follow::Tool(kind)) }
        if waiting { return Ok(Follow::Tool("an approval or question".into())) }
        // A usage-limit notice (its id) while the run still waits ("paused until the 7-day limit resets"): the
        // account is spent now, not after the call's whole deadline (review 2 Nov).
        if w["timedOut"] == true && notes.iter().any(|n| agent::limits::parse(n, 0).is_some_and(|l| l.reset_ms.is_some())) {
            return Ok(Follow::Failed("paused on a usage limit".into(), Some(notes.join("\n"))));
        }
        if w["timedOut"] == true { continue }
        // Without a run of its own, a wait may answer for the previous turn's, already over: the new one is not yet.
        if run.is_none() && stale.is_some() && w["runId"].as_str() == stale {
            tokio::time::sleep(slice).await;
            continue;
        }
        let status = w["status"].as_str().unwrap_or("");
        return Ok(match status {
            // Some providers finish without an assistant message. Preserve the
            // actual failure instead of reporting empty text or polling idle forever.
            "completed" | "idle" if last.as_deref().is_none_or(|s| s.trim().is_empty()) && !notes.is_empty()
                && (status == "completed" || saw_error) =>
                Follow::Failed("without an answer".into(), Some(notes.join("\n"))),
            "completed" => Follow::Reply(last),
            // Idle: the launched run has not started yet (a wait without its run id answers at once), or it ended and
            // the thread rests. With a reply, it ended; without one, the wait goes on for the run it launched.
            "idle" if last.is_some() => Follow::Reply(last),
            "idle" => {
                if run.is_none() { *run = latest.filter(|l| Some(l.as_str()) != stale); }
                tokio::time::sleep(slice).await;
                continue;
            }
            "running" | "preparing" | "queued" | "starting" | "waiting" => continue,
            // T3's notes, with the reply only when it is the provider's error (a model's prose about limits is no
            // limit, review 2 Nov).
            other => Follow::Failed(other.to_owned(), match notes.is_empty() {
                true => last,
                false => Some(last.filter(|t| agent::emergency::harness_error_reply(t)).into_iter().chain(notes).collect::<Vec<_>>().join("\n")),
            }),
        });
    }
}

/// The thread's new timeline items: the first tool among them, whether it waits on an approval or question, and its
/// latest run id; the latest assistant message's whole text into `last`. An item still running is read again next time.
async fn read_activity(calls: &dyn Calls, thread: &str, after: &mut Option<u64>, last: &mut Option<String>, notes: &mut Vec<String>, saw_error: &mut bool) -> Result<(Option<String>, bool, Option<String>)> {
    let mut waiting = false;
    let mut latest = None;
    for _ in 0..20 {
        let mut args = json!({"threadId": thread, "view": "activity", "limit": 100, "maxCharsPerItem": 50_000, "runLimit": 1});
        if let Some(p) = after { args["afterPosition"] = json!(p); }
        let page = calls.call("t3_thread_read", args, Duration::from_secs(15)).await?;
        let t = &page["thread"];
        // A thread waiting only on its own sub-agents or background work asks nothing (bug note 2026-11-21T20-08-01).
        waiting |= (t["status"] == "waiting" && !t3::threads::waits_on_own_work(t)) || t["pendingRequestCount"].as_u64().unwrap_or(0) > 0;
        if let Some(r) = t["latestRunId"].as_str() { latest = Some(r.to_owned()); }
        for item in page["items"].as_array().into_iter().flatten() {
            let Some(at) = item["position"].as_u64() else { continue };
            let kind = item["type"].as_str().unwrap_or("");
            let text = item["text"].as_str().unwrap_or("");
            // T3's own notice or error about the run (a usage limit, a provider error): its failure, never a tool.
            if matches!(kind, "system_notice" | "error") {
                *saw_error |= kind == "error";
                notes.push(format!("{}: {text} [{}]", item["title"].as_str().unwrap_or(kind), item["itemId"].as_str().unwrap_or("")));
                *after = Some(at);
                continue;
            }
            let tool = !BENIGN.contains(&kind) && !(kind == "command_execution" && text.starts_with("$ Preparing workspace"));
            if tool { return Ok((Some(if kind.is_empty() { "an unnamed item".into() } else { kind.replace('_', " ") }), waiting, latest)) }
            if item["status"] == "running" || item["status"] == "in_progress" { return Ok((None, waiting, latest)) }
            if kind == "assistant_message" { *last = Some(whole_text(calls, thread, item).await?); }
            *after = Some(at);
        }
        if page["hasMore"] != true { break }
    }
    Ok((None, waiting, latest))
}

/// An item's text, continued while T3 cut it off.
async fn whole_text(calls: &dyn Calls, thread: &str, item: &Value) -> Result<String> {
    let mut text = item["text"].as_str().unwrap_or("").to_owned();
    let mut cur = item.clone();
    for _ in 0..40 {
        if cur["textTruncated"] != true { break }
        let Some(offset) = cur["nextTextOffset"].as_u64() else { break };
        let r = calls.call("t3_thread_read", json!({"threadId": thread, "view": "activity", "itemId": cur["itemId"], "textOffset": offset, "limit": 1, "maxCharsPerItem": 50_000, "runLimit": 1}), Duration::from_secs(15)).await?;
        let Some(next) = r["items"].as_array().and_then(|a| a.first()).cloned() else { break };
        if next["nextTextOffset"].as_u64().is_some_and(|n| n <= offset) { break }
        text.push_str(next["text"].as_str().unwrap_or(""));
        cur = next;
    }
    Ok(text)
}

// ---------------------------------------------------------------------------------------------------------
// The project.

static PROJECTS: std::sync::Mutex<Vec<(PathBuf, String)>> = std::sync::Mutex::new(Vec::new());
static PROJECT_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn forget_project(folder: &Path) { PROJECTS.lock().unwrap().retain(|(f, _)| f != folder) }

/// The "Heimdall background" project's id: the registered project at `folder`, else a new one (created once, the
/// folder with it).
async fn project(calls: &dyn Calls, folder: &Path) -> Result<String> {
    if let Some((_, id)) = PROJECTS.lock().unwrap().iter().find(|(f, _)| f == folder) { return Ok(id.clone()) }
    let _one = PROJECT_LOCK.lock().await;
    if let Some((_, id)) = PROJECTS.lock().unwrap().iter().find(|(f, _)| f == folder) { return Ok(id.clone()) }
    // The file system off the async runtime (review 30 Oct): the folder made and resolved, each listed root resolved.
    let made = folder.to_owned();
    let root = blocking(move || {
        std::fs::create_dir_all(&made).with_context(|| format!("the background project folder {} could not be made", made.display()))?;
        Ok(std::fs::canonicalize(&made)?)
    }).await?;
    let mut cursor = Value::Null;
    let mut found = None;
    for _ in 0..10 {
        let mut args = json!({"limit": 100});
        if !cursor.is_null() { args["cursor"] = cursor.clone(); }
        let page = calls.call("t3_project_list", args, Duration::from_secs(15)).await?;
        let roots = resolved_roots(&page).await?;
        found = roots.into_iter().find(|(_, r)| *r == root).map(|(id, _)| id);
        cursor = page["nextCursor"].clone();
        if found.is_some() || cursor.is_null() { break }
    }
    let id = match found {
        Some(id) => id,
        None => match create(calls, &root).await {
            Ok(id) => id,
            // Only a full-access client may make a project (T3: "Changing projects … needs … a full-access client"):
            // the threads go to the project holding Heimdall's home instead, as the relay's do.
            Err(err) => {
                eprintln!("Background tasks: T3 did not make the background project ({err:#}); its threads go to Heimdall's home project");
                home_project(calls).await.context("no T3 project for background threads")?
            }
        },
    };
    PROJECTS.lock().unwrap().push((folder.to_owned(), id.clone()));
    Ok(id)
}

async fn create(calls: &dyn Calls, root: &Path) -> Result<String> {
    let r = calls.call("t3_project_create", json!({"title": PROJECT_TITLE, "workspaceRoot": root.display().to_string(), "createWorkspaceRootIfMissing": true}), Duration::from_secs(30)).await?;
    created_id(&r).context("T3 made the background project but named no id")
}

/// The id in `t3_project_create`'s answer (the relay's own project reads it too, public-t3).
pub(crate) fn created_id(r: &Value) -> Option<String> {
    [&r["projectId"], &r["id"], &r["project"]["id"], &r["project"]["projectId"]].into_iter().find_map(|v| v.as_str()).map(str::to_owned)
}

/// The deepest registered project containing Heimdall's home folder (`emergency::T3Cover`'s rule).
async fn home_project(calls: &dyn Calls) -> Result<String> {
    let home = blocking(|| Ok(std::fs::canonicalize(heimdall_home::home_dir())?)).await?;
    let page = calls.call("t3_project_list", json!({"limit": 100}), Duration::from_secs(15)).await?;
    resolved_roots(&page).await?.into_iter()
        .filter(|(_, root)| home.starts_with(root))
        .max_by_key(|(_, root)| root.as_os_str().len())
        .map(|(id, _)| id).context("PROJECT_NOT_FOUND: no T3 project contains Heimdall's home folder")
}

/// A project page's (id, resolved root) pairs; the roots resolved on a blocking thread.
async fn resolved_roots(page: &Value) -> Result<Vec<(String, PathBuf)>> {
    let listed: Vec<(String, String)> = page["projects"].as_array().into_iter().flatten()
        .filter_map(|p| Some((p["id"].as_str().or(p["projectId"].as_str())?.to_owned(), p["workspaceRoot"].as_str()?.to_owned()))).collect();
    blocking(move || Ok(listed.into_iter().filter_map(|(id, r)| Some((id, std::fs::canonicalize(r).ok()?))).collect())).await
}

/// File-system work off the async runtime.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await.context("a background file-system step stopped")?
}

#[cfg(test)]
#[path = "background_t3_tests.rs"]
mod tests;
