//! Background Tasks ▸ Model (Toby, 30 Oct: "must work exactly like the main agent's: providers and models expand and
//! collapse in place, with the reasoning/thinking level selectable per model. Allow API-key models too (e.g. Haiku on
//! spare Anthropic API credits)"). One level of rows that open in place: each provider, named with how Heimdall
//! reaches it (API, subscription, this Mac), opens to its models; a radio stages a switch for confirmation, and the chosen one shows its thinking selector under it, Agent
//! ▸ Model's own control. Providers: the built-in engine and the own engine (On This Mac), then the T3 instances
//! (`UiUpdate::T3Instances`: Claude Code and Codex subscriptions, one short T3 thread a call), the subscriptions and
//! API keys the app connected (`ApiProviders`: added models, Haiku on Anthropic's API always). A provider that cannot
//! run says why on its row and its models cannot be chosen. Add Model… opens Agent ▸ Model.
//!
//! The picker's content is computed first (`providers`, plain data, unit-tested); the rows are drawn from it
//! (`build`), and a change of content while the menu is open lays the rows again in place (`sync`).

use std::collections::BTreeMap;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::sel;
use objc2_app_kit::{NSButton, NSControlStateValueOff, NSControlStateValueOn, NSMenu, NSMenuItem, NSSegmentedControl};
use objc2_foundation::MainThreadMarker;

use super::controls;
use super::menu;
use super::util::*;
use super::State;
use crate::model::*;

/// How Heimdall reaches a provider, as its row says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
    /// Billed per call on a pasted key (Anthropic API, OpenRouter, a custom API).
    Api,
    /// A plan signed in to (Codex via Sign in with ChatGPT, OpenCode Go, Claude Code in T3).
    Subscription,
    /// The built-in engine and Toby's own engine.
    ThisMac,
}

impl Access {
    /// The words a provider's title carries for it.
    pub(crate) fn label(self) -> &'static str {
        match self { Access::Api => "API", Access::Subscription => "subscription", Access::ThisMac => "this Mac" }
    }
}

/// One provider row and the models it opens to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Provider {
    /// The row's own id (`LOCAL_ENGINE`, "anthropic", "t3:claudeAgent_claude_code_2"; a Custom group's
    /// "t3:opencode#custom"): what its disclosure's open state is kept by.
    pub id: String,
    /// The provider id its models' choices carry: the row's id, except a Custom group's, which runs through its OpenCode
    /// instance ("t3:opencode").
    pub route: String,
    /// "Anthropic API", "Claude Code subscription", "Local Splash Engine".
    pub title: String,
    /// In grey after the title: which T3 instance ("Claude code 2"), or "this Mac" for the own engine.
    pub via: Option<String>,
    /// The mark (`menu::provider_image`, else a symbol).
    pub icon: String,
    pub access: Access,
    /// Why it cannot run now ("Not connected", "Credits used up"); its models cannot be chosen then.
    pub reason: Option<String>,
    pub models: Vec<Model>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Model {
    pub id: String,
    pub name: String,
    /// Its thinking levels, least first, in the provider's names ("low" … "ultrathink"); empty: none to pick.
    pub levels: Vec<String>,
    /// What runs without a choice: T3's own default effort; `None` for API and local models (the job decides).
    pub default_level: Option<String>,
    /// Why this model cannot run when its provider can.
    pub reason: Option<String>,
}

/// Where a model row's radio sits: under its provider's title (Agent ▸ Model's `ENGINE_FACT_X`, its relay models).
const MODEL_X: f64 = 32.0;
/// A model row's title, after its radio.
const MODEL_TITLE_X: f64 = MODEL_X + 20.0;
/// Agent ▸ Model's disclosure column, from the row's right edge (`menu::DISCLOSURE_INSET`).
const DISCLOSURE_INSET: f64 = 30.0;
/// A provider's title, in the native rows' title column (Add Model…), its mark centred in their icon column.
const PROVIDER_X: f64 = 39.0;
const ICON_X: f64 = 22.25;
const THINKING: &str = "Thinking";

/// A T3 instance's provider title, mark and grey suffix by its driver: Claude Code or Codex subscription, then the
/// instance's own name ("Claude code 2"), or "T3 Code" when the title already says it ("Codex").
fn t3_title(i: &T3Instance) -> (String, String, String) {
    // ---- t3native ---- Heimdall T3 names each instance as T3 does ("Claude code 2"), as Agent and Model's accounts.
    if crate::RELAY_ONLY {
        return (i.name.clone(), driver_mark(&i.driver).into(), String::new());
    }
    let (title, icon) = match i.driver.as_str() {
        "claudeAgent" => (provider_title("claude", "Claude Code", true), "anthropic"),
        "codex" => (provider_title("openai", "Codex", true), "codex"),
        other => (provider_title("", &i.name, true), driver_mark(other)),
    };
    let via = if title.to_lowercase().contains(&i.name.to_lowercase()) { "T3 Code".to_string() } else { i.name.clone() };
    (title, icon.into(), via)
}

/// A T3 driver's mark (`menu::provider_image`'s name): each harness's own logo (Toby, 4 Dec 09:41: "there is no logo
/// for Grok and there is no logo for Gemini"); a harness without one gets the generic network symbol.
pub(crate) fn driver_mark(driver: &str) -> &'static str {
    match driver.to_ascii_lowercase().as_str() {
        "claudeagent" | "claude" => "anthropic",
        "codex" => "codex",
        "grok" => "grok",
        "muse" | "musecode" | "muse-code" | "muse_code" => "muse",
        "antigravity" => "antigravity",
        "gemini" => "gemini",
        "opencode" => "opencode",
        _ => "network",
    }
}

/// A provider's own problem inside its own row ("OpenCode Go: access rejected" → "access rejected").
fn without_name(problem: &str, name: &str) -> String {
    problem.strip_prefix(name).and_then(|p| p.strip_prefix(": ")).unwrap_or(problem).to_owned()
}

/// `t3:` alone stands for the default instance: the id its row carries.
fn normal(provider: &str) -> String {
    t3_instance(provider).map_or_else(|| provider.to_owned(), |i| format!("{T3_PROVIDER_PREFIX}{i}"))
}

/// The picker's providers and models, in order: On This Mac (the built-in engine's model, the own engine's), then
/// Cloud (T3's instances, the connected subscriptions, the API keys). Anthropic's API is always there with Claude
/// Haiku 5.5 (the default, for credits without a plan); a provider the choice names stays listed while it is gone
/// (its reason says so). A connected provider without a model is left out (Add Model… adds one).
pub(crate) fn providers(api: &ApiProviders, engine: &EngineStatus, t3: &[T3Instance], selected: &(String, String)) -> Vec<Provider> {
    // ---- t3native ---- Heimdall T3: T3's instances only (no engine, no subscriptions or API keys of its own).
    if crate::RELAY_ONLY { return t3_providers(t3, selected); }
    let chosen = (normal(&selected.0), selected.1.clone());
    let mut out = vec![];
    if let Some(m) = engine.models.iter().find(|m| m.id == engine.model_id).or(engine.models.first()) {
        out.push(Provider { id: LOCAL_ENGINE.into(), route: LOCAL_ENGINE.into(), title: LOCAL_ENGINE_TITLE.into(), via: None, icon: "local".into(), access: Access::ThisMac, reason: None,
            models: vec![Model { id: engine.model_id.clone(), name: EngineStatus::model_title(m), levels: LOCAL_THINKING.map(String::from).to_vec(), default_level: None, reason: None }] });
    }
    let api_row = |p: &ApiProviderRow| -> Option<Provider> {
        let listed = p.auth != ProviderAuth::Missing || p.id == BACKGROUND_DEFAULT.0 || p.id == chosen.0;
        if !listed { return None; }
        let mut models: Vec<Model> = api.models.iter().filter(|m| m.provider == p.id).map(|m| Model {
            id: m.id.clone(), name: m.name.clone(),
            // No level lit until one is chosen here: a job with no level runs its own default effort, not the agent's
            // level (code review, climb 2).
            levels: m.detail.as_ref().map(|d| d.thinking_levels.clone()).unwrap_or_default(), default_level: None, reason: m.unavailable.clone(),
        }).collect();
        let mut keep = |id: &str, fallback: &str| {
            if models.iter().any(|m| m.id == id) { return; }
            let name = api.catalog.iter().find(|r| r.provider == p.id && r.id == id).map_or_else(|| fallback.to_owned(), |r| r.name.clone());
            models.push(Model { id: id.into(), name, levels: vec![], default_level: None, reason: None });
        };
        if p.id == BACKGROUND_DEFAULT.0 { keep(BACKGROUND_DEFAULT.1, "Claude Haiku 5.5"); }
        if chosen.0 == p.id { keep(&chosen.1, &chosen.1); }
        if models.is_empty() { return None; }
        let reason = match &p.auth {
            ProviderAuth::Connected => None,
            ProviderAuth::Missing => Some("Not connected".to_string()),
            ProviderAuth::Checking => Some("Checking key…".to_string()),
            ProviderAuth::Problem(problem) => Some(without_name(problem, &p.name)),
        };
        let access = match p.group { ProviderGroup::OnThisMac => Access::ThisMac, ProviderGroup::Subscription => Access::Subscription, ProviderGroup::ApiKey => Access::Api };
        Some(Provider { id: p.id.clone(), route: p.id.clone(), title: p.title(), via: (access == Access::ThisMac).then(|| Access::ThisMac.label().to_string()),
            icon: p.icon.clone(), access, reason, models })
    };
    let group = |g: ProviderGroup| api.providers.iter().filter(move |p| p.group == g);
    out.extend(group(ProviderGroup::OnThisMac).filter_map(api_row));
    out.extend(t3_providers(t3, selected));
    out.extend(group(ProviderGroup::Subscription).filter_map(api_row));
    out.extend(group(ProviderGroup::ApiKey).filter_map(api_row));
    // The app's hub listed no Anthropic yet: its Haiku still shows, waiting for a key.
    if !out.iter().any(|p| p.id == BACKGROUND_DEFAULT.0) {
        out.push(Provider { id: BACKGROUND_DEFAULT.0.into(), route: BACKGROUND_DEFAULT.0.into(), title: "Anthropic API".into(), via: None, icon: "anthropic".into(), access: Access::Api,
            reason: Some("Not connected".into()), models: vec![Model { id: BACKGROUND_DEFAULT.1.into(), name: "Claude Haiku 5.5".into(), levels: vec![], default_level: None, reason: None }] });
    }
    out
}

/// T3's instances as providers, in T3's order, then each OpenCode instance's Custom endpoint models as their own Custom
/// group (`is_custom_model`: a generic mark, the names the user typed, routed through that instance), and a T3 choice
/// whose instance T3 has not listed (T3 Code closed, or its list not here yet): kept, and why.
fn t3_providers(t3: &[T3Instance], selected: &(String, String)) -> Vec<Provider> {
    let chosen = (normal(&selected.0), selected.1.clone());
    let mut out = vec![];
    let mut custom = vec![];
    for i in t3 {
        let (title, icon, via) = t3_title(i);
        let route = format!("{T3_PROVIDER_PREFIX}{}", i.instance);
        let model = |m: &T3Model, name: String| Model { id: m.id.clone(), name, levels: m.efforts.clone(), default_level: m.default_effort.clone(), reason: None };
        let (mine, theirs): (Vec<&T3Model>, Vec<&T3Model>) = i.models.iter().partition(|m| !is_custom_model(&i.driver, &m.id));
        if !theirs.is_empty() {
            let models = theirs.iter().map(|&m| model(m, custom_model_name(&m.id, &m.name))).collect();
            custom.push(Provider { id: custom_row_id(&route), route: route.clone(), title: CUSTOM_TITLE.into(), via: Some(i.name.clone()), icon: "custom".into(),
                access: Access::Api, reason: None, models });
        }
        // An OpenCode instance that only carries Custom models has no row of its own.
        if mine.is_empty() && !theirs.is_empty() { continue; }
        // Omit empty-model / unavailable T3 providers unless this row is the currently selected route.
        if mine.is_empty() && route != chosen.0 { continue; }
        let reason = mine.is_empty().then(|| "Unavailable".to_string());
        let models = mine.iter().map(|&m| model(m, m.name.clone())).collect();
        let via = (!via.is_empty()).then_some(via);
        out.push(Provider { id: route.clone(), route, title, via, icon, access: Access::Subscription, reason, models });
    }
    // One Custom group says nothing more; two (two OpenCode instances) name the instance each runs through.
    if custom.len() == 1 { custom[0].via = None; }
    out.extend(custom);
    if let Some(instance) = t3_instance(&selected.0).filter(|i| !t3.iter().any(|t| t.instance == *i)) {
        let known = T3Instance { instance: instance.into(), name: if instance == T3_DEFAULT_INSTANCE { T3_DEFAULT_NAME.into() } else { instance.into() }, driver: instance.split('_').next().unwrap_or(instance).into(), models: vec![] };
        let (title, icon, via) = t3_title(&known);
        let via = (!via.is_empty()).then_some(via);
        out.push(Provider { id: chosen.0.clone(), route: chosen.0.clone(), title, via, icon, access: Access::Subscription, reason: Some("T3 Code not running".into()),
            models: vec![Model { id: chosen.1.clone(), name: chosen.1.clone(), levels: vec![], default_level: None, reason: None }] });
    }
    out
}

/// ---- pub1204 custom ---- The Custom provider's row (docs/custom-provider.md): an OpenAI-compatible URL and key, which
/// the app hands to OpenCode in T3 Code; its models then come back in T3's list like any T3 model. It opens the connect
/// panel of `CUSTOM_PROVIDER_ID` (`connectProvider:`, tagged with its index in the providers).
pub(crate) const CUSTOM_ROW: &str = "Custom Provider\u{2026}";
/// The provider whose connect panel the row opens (`agent::provider::CUSTOM`).
pub(crate) const CUSTOM_PROVIDER_ID: &str = "openai-compatible";

/// ---- custom1204 ---- Whether a picker ends with Custom Provider…, and the connect panel's index in `api.providers`:
/// Heimdall T3's Background Tasks pickers, the shared one and each task's (Toby, 4 Dec 21:29: "why can't we add custom
/// provider to the background jobs?"; 09:41: the endpoint for the main agent and the background tasks alike). Agent
/// and Model adds its own row under its "nothing yet" row (`t3native_menu::agent_menu`).
pub(crate) fn custom_provider_row(api: &ApiProviders, scope: Scope, t3native: bool) -> Option<usize> {
    if !t3native || matches!(scope, Scope::Agent) { return None; }
    api.providers.iter().position(|p| p.id == CUSTOM_PROVIDER_ID)
}

/// A Custom group's row id beside its OpenCode instance's ("t3:opencode" → "t3:opencode#custom").
pub(crate) fn custom_row_id(route: &str) -> String { format!("{route}#custom") }

/// "Low", "XHigh", "Ultrathink": a level as the selector and the caption show it.
pub(crate) fn level_title(level: &str) -> String {
    let t = thinking_title(level);
    if level == "xhigh" { return "XHigh".into(); }
    if t != level { return t; }
    let mut c = level.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

/// The level Toby chose for a model in Background Tasks (`Settings::background_efforts`).
pub(crate) fn chosen_level<'a>(settings: &'a Settings, provider: &str, id: &str) -> Option<&'a str> {
    chosen_level_in(&settings.background_efforts, provider, id)
}

/// The level Toby chose for a model in `scope`: `agent_relay_efforts` for Main Agent, `background_efforts` otherwise.
pub(crate) fn chosen_level_for<'a>(scope: Scope, settings: &'a Settings, provider: &str, id: &str) -> Option<&'a str> {
    match scope {
        Scope::Agent => chosen_level_in(&settings.agent_relay_efforts, provider, id),
        Scope::Shared | Scope::Task(_) => chosen_level_in(&settings.background_efforts, provider, id),
    }
}

fn chosen_level_in<'a>(efforts: &'a [(String, String, String)], provider: &str, id: &str) -> Option<&'a str> {
    let provider = normal(provider);
    efforts.iter().find(|(p, i, _)| normal(p) == provider && i == id).map(|(_, _, l)| l.as_str())
}

/// Whether a row is the choice (`t3:` alone and the default instance are one; the engine's row is whatever it serves).
fn row_on(selected: &(String, String), provider: &str, id: &str) -> bool {
    menu::background_row_on(&(normal(&selected.0), selected.1.clone()), provider, id)
}

/// The section's caption: the model, where it runs and, once chosen, its level: "Claude Haiku 5.5 · Claude code 2 ·
/// Low", "Claude Haiku 5.5 · Anthropic". An API or local choice is named as `menu::background_caption` names it.
pub(crate) fn caption(api: &ApiProviders, engine: &EngineStatus, t3: &[T3Instance], settings: &Settings) -> String {
    caption_of(api, engine, t3, settings, &settings.background_model)
}

/// A choice's caption (`caption`): model, where it runs, the level once chosen.
fn caption_of(api: &ApiProviders, engine: &EngineStatus, t3: &[T3Instance], settings: &Settings, selected: &(String, String)) -> String {
    let base = match t3_instance(&selected.0) {
        Some(instance) => {
            let i = t3.iter().find(|i| i.instance == instance);
            let custom = i.is_some_and(|i| is_custom_model(&i.driver, &selected.1));
            let name = i.and_then(|i| i.models.iter().find(|m| m.id == selected.1))
                .map_or_else(|| selected.1.clone(), |m| if custom { custom_model_name(&m.id, &m.name) } else { m.name.clone() });
            // A Custom endpoint's model is named by its group, not the OpenCode instance it runs through.
            let place = if custom { CUSTOM_TITLE.to_string() } else {
                i.map_or_else(|| if instance == T3_DEFAULT_INSTANCE { T3_DEFAULT_NAME.to_string() } else { instance.to_string() }, |i| i.name.clone())
            };
            format!("{name} · {place}")
        }
        // ---- t3native ---- Only T3's instances run background jobs there: anything else is not a choice.
        None if crate::RELAY_ONLY => return menu::NOT_CHOSEN.to_string(),
        None => menu::background_caption(api, engine, selected),
    };
    match chosen_level(settings, &selected.0, &selected.1) {
        Some(level) if !selected.0.is_empty() => format!("{base} · {}", level_title(level)),
        _ => base,
    }
}

/// Which choice a picker sets: the shared Background Tasks model, or one task's own (Toby, 30 Oct 03:37: the island
/// agent on Claude Haiku 5.5 through T3, the other jobs on the shared model).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Scope {
    #[default]
    Shared,
    Task(BackgroundTask),
    /// ---- pub1204 picker ---- Agent and Model, the main agent's own picker in Heimdall T3 and the relay-only public
    /// edition (Toby, 4 Dec 09:41: "the background tasks menu is a lot better than the menu for the main agent"): the
    /// same providers and rows, every model of every T3 harness; Automatic first, where a task's picker has Use Default
    /// Model. A pick is the relay's account and model in one change (`UiAction::SelectRelayRoute`) after confirmation.
    Agent,
}

/// The agent's choice as a picker row: its account's T3 provider and its model (the account's first while none is
/// chosen, or the chosen one is not the account's); `None`: Automatic (T3 Code picks the account).
pub(crate) fn agent_choice(settings: &Settings, t3: &[T3Instance]) -> Option<(String, String)> {
    let account = settings.agent_relay_account.as_deref()?;
    let listed = t3.iter().find(|i| i.instance == account);
    let model = settings.agent_relay_model.clone()
        .filter(|m| listed.is_none_or(|i| i.models.is_empty() || i.models.iter().any(|x| &x.id == m)))
        .or_else(|| listed.and_then(|i| i.models.first()).map(|m| m.id.clone()))
        .unwrap_or_default();
    Some((format!("{T3_PROVIDER_PREFIX}{account}"), model))
}

pub(crate) fn relay_rows(state: &State) -> Vec<T3Instance> {
    state.relay_instances.clone().unwrap_or_else(|| agent_instances(&state.t3_instances, &state.relay_accounts))
}

/// The instances the agent can run on: T3's, less any the relay's own list leaves out when it has one (the relay asks
/// T3 for full access, background calls for less).
pub(crate) fn agent_instances(t3: &[T3Instance], accounts: &[RelayAccount]) -> Vec<T3Instance> {
    if accounts.is_empty() { return t3.to_vec(); }
    t3.iter().filter(|i| i.models.is_empty() || accounts.iter().any(|a| a.id == i.instance)).cloned().collect()
}

/// Agent and Model's first row: the relay on whichever account T3 Code picks.
pub(crate) const AUTOMATIC: &str = "Automatic";

/// A task's own model (`Settings::task_models`), if it has one.
pub(crate) fn task_choice(settings: &Settings, task: BackgroundTask) -> Option<(String, String)> {
    settings.task_models.iter().find(|(t, p, _)| *t == task && !p.is_empty()).map(|(_, p, i)| (normal(p), i.clone()))
}

impl Scope {
    /// The radios' choice: the shared model; a task's own, or none (its "Use Default Model" row); the agent's, or none
    /// (Automatic).
    fn chosen(self, settings: &Settings, t3: &[T3Instance]) -> Option<(String, String)> {
        match self {
            Scope::Shared => Some(settings.background_model.clone()),
            Scope::Task(t) => task_choice(settings, t),
            Scope::Agent => agent_choice(settings, t3),
        }
    }
    /// Whether its picker starts with a row of no choice of its own: Use Default Model, Automatic.
    fn first_row(self) -> Option<&'static str> {
        match self { Scope::Shared => None, Scope::Task(_) => Some(SAME_AS_SHARED), Scope::Agent => Some(AUTOMATIC) }
    }
    /// Whether its picker offers T3's instances: Suggestions is a tool loop, which a T3 thread cannot run (Toby, 30 Oct
    /// 07:37).
    pub(crate) fn t3(self) -> bool {
        // ---- t3native ---- T3's instances are all Heimdall T3 has: every picker offers them, Suggestions' too (the app
        // runs it there as two T3 calls with its searches between them, Toby 21 Nov).
        crate::RELAY_ONLY || self != Scope::Task(BackgroundTask::Suggestions)
    }
    // ---- pub1204 picker ---- `t3` is the instances the agent can run on (`agent_instances`) for Agent.
    /// The picker's content for this scope: T3's instances only where they can run, and no stand-in row for a T3
    /// choice they cannot.
    fn shape(self, api: &ApiProviders, engine: &EngineStatus, t3: &[T3Instance], settings: &Settings) -> Vec<Provider> {
        if self == Scope::Agent { return t3_providers(t3, &self.chosen(settings, t3).unwrap_or_default()); }
        let runs = self.runs(settings);
        if self.t3() { return providers(api, engine, t3, &runs); }
        providers(api, engine, &[], &if t3_instance(&runs.0).is_some() { Default::default() } else { runs })
    }
    /// The model the scope runs: a task without its own runs the shared one.
    fn runs(self, settings: &Settings) -> (String, String) {
        self.chosen(settings, &[]).unwrap_or_else(|| settings.background_model.clone())
    }
}

/// A task's own model row's title: "Use Default Model", first in its picker.
pub(crate) const SAME_AS_SHARED: &str = "Use Default Model";

/// One provider row's live parts: its disclosure and the model rows (indices into `Rows::models`) it shows.
pub(crate) struct ProviderRow {
    pub id: String,
    pub item: Retained<NSMenuItem>,
    pub disclosure: Retained<NSButton>,
    pub models: std::ops::Range<usize>,
}

/// One model's thinking row: the item, its selector (none for a single level) and the levels by segment.
pub(crate) struct ThinkingRow {
    pub item: Retained<NSMenuItem>,
    pub control: Option<Retained<NSSegmentedControl>>,
    pub levels: Vec<String>,
}

/// A picker's live rows. A radio's or selector's tag indexes `models`; a disclosure's, `providers`. A task's picker
/// starts with its Use Default Model radio (provider and id empty, outside every provider).
#[derive(Default)]
pub(crate) struct Rows {
    pub scope: Scope,
    pub pending: Option<Pending>,
    // AppKit only resolves enclosingMenuItem reliably while tracking a visible menu.
    model_items: Vec<Retained<NSMenuItem>>,
    /// (radio, provider, model id) per model row.
    pub models: Vec<(Retained<NSButton>, String, String)>,
    /// Each model row's thinking row, by the same index (`None`: the model has no level to pick).
    pub thinking: Vec<Option<ThinkingRow>>,
    pub providers: Vec<ProviderRow>,
    /// Toby's open or closed choice per provider this run (else: open while it holds the choice).
    pub open: BTreeMap<String, bool>,
    /// What the rows were drawn from: a change lays them again.
    pub shape: Vec<Provider>,
}

/// A task's own Model row in Background Tasks (under its toggle) and the picker it opens.
pub(crate) struct TaskPicker {
    pub task: BackgroundTask,
    pub item: Retained<NSMenuItem>,
    pub menu: Retained<NSMenu>,
    pub rows: Rows,
}

/// The tasks with a model of their own: every active task in Background Tasks.
pub(crate) const OWN_MODEL_TASKS: [BackgroundTask; 3] = BackgroundTask::ALL;

/// Builds the picker for the menu: the rows go into `state`, the caption follows.
pub(crate) fn menu(state: &mut State, target: Option<&AnyObject>, mtm: MainThreadMarker) -> Retained<NSMenu> {
    let open = std::mem::take(&mut state.background_rows.open);
    let (sub, mut rows) = build(&state.api, &state.engine, &state.t3_instances, &state.settings_value, &open, Scope::Shared, target, mtm);
    rows.open = open;
    state.background_rows = rows;
    sync_caption(state);
    sub
}

/// One row per task in the status menu (climb 2, Toby 30 Oct 21:11: Background Tasks "exploded in size"): its symbol
/// and name, what it runs as the grey value when that is not the shared model, "Off" when off. Its submenu holds all of
/// the task: its switch first (the menu's `CheckRow`, kept in `background_task_rows`), then its own picker (Toby, 30 Oct
/// 07:37). The rows go into `into` at the end.
pub(crate) fn add_task_rows(state: &mut State, into: &NSMenu, target: Option<&AnyObject>, mtm: MainThreadMarker) {
    let mut old: Vec<TaskPicker> = std::mem::take(&mut state.task_pickers);
    for task in OWN_MODEL_TASKS {
        let open = old.iter_mut().find(|p| p.task == task).map(|p| std::mem::take(&mut p.rows.open)).unwrap_or_default();
        let (sub, mut rows) = build(&state.api, &state.engine, &state.t3_instances, &state.settings_value, &open, Scope::Task(task), target, mtm);
        rows.open = open;
        let item = menu_item(task.title(), Some(task.icon()), None, "", None, mtm);
        sub.setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(&*state.controller)));
        item.setSubmenu(Some(&sub));
        into.addItem(&item);
        state.task_pickers.push(TaskPicker { task, item, menu: sub, rows });
    }
    for n in 0..state.task_pickers.len() { prepend_toggle(state, n); }
    show_menu_images(into);
    sync_task_rows(state);
}

/// The task's switch and a line at the top of its submenu; again after the picker is laid anew (`relay`).
fn prepend_toggle(state: &State, n: usize) {
    let p = &state.task_pickers[n];
    let Some((_, toggle)) = state.background_task_rows.iter().find(|(t, _)| *t == p.task) else { return };
    // The switch's own item, its action and tag kept (Return on the highlighted row runs it).
    let item = toggle.enclosingMenuItem().unwrap_or_else(|| {
        let target = state.target();
        let item = menu_item(p.task.title(), Some(p.task.icon()), Some(sel!(toggleBackgroundTask:)), "", Some(&*target), state.mtm);
        item.setTag(menu::background_task_row(p.task) as isize);
        item.setView(Some(&**toggle));
        item
    });
    if let Some(menu) = unsafe { item.menu() } { menu.removeItem(&item); }
    p.menu.insertItem_atIndex(&item, 0);
    p.menu.insertItem_atIndex(&NSMenuItem::separatorItem(state.mtm), 1);
}

/// The picker's menu and rows from its inputs (the menu and the offscreen renders build it the same way); `open`
/// holds Toby's open/closed choices; `scope` which choice its radios set.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build(api: &ApiProviders, engine: &EngineStatus, t3: &[T3Instance], settings: &Settings, open: &BTreeMap<String, bool>,
    scope: Scope, target: Option<&AnyObject>, mtm: MainThreadMarker) -> (Retained<NSMenu>, Rows) {
    let sub = NSMenu::new(mtm);
    sub.setAutoenablesItems(false);
    let chosen = scope.chosen(settings, t3);
    let selected = chosen.clone().unwrap_or_default();
    let shape = scope.shape(api, engine, t3, settings);
    let font = &*menu_font();
    let reason_width = |r: &Option<String>| r.as_ref().map_or(0.0, |u| text_width(&format!(" — {u}"), font));
    // Native width: the providers and model rows decide it; a level selector, shown under the chosen model, may widen
    // it, as an opened model's details widen Agent ▸ Model.
    let width = shape.iter().map(|p| PROVIDER_X + text_width(&p.title, font) + p.via.as_ref().map_or(0.0, |v| text_width(&format!(" · {v}"), font))
            + reason_width(&p.reason) + DISCLOSURE_INSET + 16.0)
        .chain(shape.iter().flat_map(|p| p.models.iter().map(move |m| MODEL_TITLE_X + text_width(&m.name, font) + reason_width(&m.reason) + 24.0)))
        .chain(matches!(scope, Scope::Task(_)).then(|| MODEL_X + 20.0 + text_width(&format!("{SAME_AS_SHARED}  {}", quiet(&caption(api, engine, t3, settings))), font) + 24.0))
        .chain((scope == Scope::Agent).then(|| MODEL_X + 20.0 + text_width(scope.first_row().unwrap_or(AUTOMATIC), font) + 24.0))
        .fold(menu::MIN_SUBMENU.max(196.0), f64::max).ceil();
    let choose = sel!(chooseBackgroundModel:);
    let mut rows = Rows { scope, ..Default::default() };
    // A task's picker: first, back to the shared model; the agent's: Automatic.
    if let Some(first) = scope.first_row() {
        let (line, radio) = menu::control_row(first, choose, chosen.is_none(), false, width, 0, target, mtm);
        radio.setFrame(rect(12.0, 2.0, width - 24.0, 24.0));
        sub.addItem(&line);
        rows.model_items.push(line);
        rows.models.push((radio, String::new(), String::new()));
        rows.thinking.push(None);
        sub.addItem(&NSMenuItem::separatorItem(mtm));
    }
    let mac = shape.iter().any(|p| p.access == Access::ThisMac);
    let mut cloud_header = false;
    if mac { sub.addItem(&NSMenuItem::sectionHeaderWithTitle(&ns(menu::ON_THIS_MAC), mtm)); }
    for p in &shape {
        if p.access != Access::ThisMac && !cloud_header {
            if mac { sub.addItem(&NSMenuItem::separatorItem(mtm)); }
            sub.addItem(&NSMenuItem::sectionHeaderWithTitle(&ns(menu::CLOUD), mtm));
            cloud_header = true;
        }
        let is_open = open.get(&p.id).copied().unwrap_or(p.models.iter().any(|m| row_on(&selected, &p.route, &m.id)));
        let (item, disclosure) = provider_item(p, is_open, rows.providers.len() as isize, width, target, mtm);
        sub.addItem(&item);
        let from = rows.models.len();
        for m in &p.models {
            let tag = rows.models.len() as isize;
            let on = row_on(&selected, &p.route, &m.id);
            let (line, radio) = menu::control_row(&m.name, choose, on, false, width, tag, target, mtm);
            radio.setFrame(rect(MODEL_X, 2.0, width - MODEL_X - 12.0, 24.0));
            let reason = if p.reason.is_some() { None } else { m.reason.as_deref() };
            radio.setAttributedTitle(&menu::model_title(&m.name, None, reason));
            radio.setEnabled(p.reason.is_none() && m.reason.is_none());
            line.setEnabled(radio.isEnabled());
            line.setHidden(!is_open);
            sub.addItem(&line);
            rows.model_items.push(line);
            rows.models.push((radio, p.route.clone(), m.id.clone()));
            let thinking = thinking_row(scope, m, settings, &p.route, width, tag, target, mtm);
            if let Some(t) = &thinking {
                t.item.setHidden(!(is_open && on));
                sub.addItem(&t.item);
            }
            rows.thinking.push(thinking);
        }
        rows.providers.push(ProviderRow { id: p.id.clone(), item, disclosure, models: from..rows.models.len() });
    }
    // ---- custom1204 ---- Custom Provider…, under a line: the endpoint's models then join this list.
    if let Some(index) = custom_provider_row(api, scope, crate::RELAY_ONLY) {
        sub.addItem(&NSMenuItem::separatorItem(mtm));
        let item = menu_item(CUSTOM_ROW, Some("server.rack"), Some(sel!(connectProvider:)), "", target, mtm);
        item.setTag(index as isize);
        sub.addItem(&item);
    }
    // [providers] No Add Provider here (all provider work lives in Agent ▸ Model): this row opens Agent ▸ Model under
    // the menu bar item.
    // ---- t3native ---- No Add Model…: T3 Code adds models, not Heimdall T3.
    if !crate::RELAY_ONLY && scope != Scope::Agent {
        sub.addItem(&NSMenuItem::separatorItem(mtm));
        sub.addItem(&menu_item(menu::BACKGROUND_ADD_MODEL, Some("plus.circle"), Some(sel!(openAgentModels:)), "", target, mtm));
    }
    menu::hide_group_headers(&sub);
    show_menu_images(&sub);
    rows.shape = shape;
    (sub, rows)
}

/// A provider's row: its mark and title (the instance, why it cannot run, in grey), and Agent ▸ Model's disclosure
/// at the right; a press anywhere on the row opens or closes it in place (`ControlRow` clicks its one button).
fn provider_item(p: &Provider, open: bool, tag: isize, width: f64, target: Option<&AnyObject>, mtm: MainThreadMarker) -> (Retained<NSMenuItem>, Retained<NSButton>) {
    let usable = p.reason.is_none() && !p.models.is_empty();
    let item = menu_item(&p.title, None, None, "", None, mtm);
    item.setEnabled(usable);
    let host = controls::ControlRow::new(rect(0.0, 0.0, width, 28.0), mtm);
    // The mark in the menu's icon column, tinted like a native item's image (a template follows the appearance).
    if let Some(image) = mark(&p.icon) {
        let view = objc2_app_kit::NSImageView::imageViewWithImage(&image, mtm);
        let tint = if usable { label() } else { secondary() };
        view.setContentTintColor(Some(&tint));
        view.setFrame(rect((ICON_X - 8.0).round(), 6.0, 16.0, 16.0));
        host.addSubview(&view);
    }
    let title = objc2_app_kit::NSTextField::labelWithAttributedString(&menu::model_title_via(&p.title, None, p.via.as_deref(), p.reason.as_deref()), mtm);
    title.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingTail);
    if !usable { title.setAlphaValue(0.6); }
    let height = title.intrinsicContentSize().height.ceil();
    // A label's text sits 2 pt inside its frame: the title starts in the native rows' title column.
    title.setFrame(rect(PROVIDER_X - 2.0, ((28.0 - height) / 2.0).round(), width - PROVIDER_X - DISCLOSURE_INSET - 6.0, height));
    title.setAutoresizingMask(objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable);
    host.addSubview(&title);
    let disclosure = unsafe { NSButton::buttonWithTitle_target_action(&ns(""), target, Some(sel!(toggleBackgroundProvider:)), mtm) };
    disclosure.setBezelStyle(objc2_app_kit::NSBezelStyle::Disclosure);
    disclosure.setButtonType(objc2_app_kit::NSButtonType::PushOnPushOff);
    disclosure.setTitle(&ns(""));
    disclosure.setState(if open { NSControlStateValueOn } else { NSControlStateValueOff });
    disclosure.setEnabled(usable);
    disclosure.setTag(tag);
    disclosure.setFrame(rect(width - 26.0, 4.0, 20.0, 20.0));
    disclosure.setAutoresizingMask(objc2_app_kit::NSAutoresizingMaskOptions::ViewMinXMargin);
    disclosure.setToolTip(Some(&ns("Models")));
    host.addSubview(&disclosure);
    item.setView(Some(&host));
    (item, disclosure)
}

/// A provider's mark: its template image (`menu::provider_image`), else the symbol Agent ▸ Model draws for it.
fn mark(icon: &str) -> Option<Retained<objc2_app_kit::NSImage>> {
    if let Some(image) = menu::provider_image(icon) { return Some(image); }
    let name = match icon { "local" => "laptopcomputer", "custom" => "server.rack", "openrouter" => "arrow.triangle.branch", _ => "network" };
    let image = symbol_sized(name, 13.0, unsafe { objc2_app_kit::NSFontWeightRegular })?;
    image.setTemplate(true);
    Some(image)
}

/// A model's thinking row, under its radio's title: Agent ▸ Model's selector of its levels (`menu::thinking_item`), a
/// grey "Thinking Max" for a single level, nothing without levels. Selected: Toby's level, else T3's default.
#[allow(clippy::too_many_arguments)]
fn thinking_row(scope: Scope, m: &Model, settings: &Settings, provider: &str, width: f64, tag: isize, target: Option<&AnyObject>, mtm: MainThreadMarker) -> Option<ThinkingRow> {
    if m.levels.is_empty() { return None; }
    let current = chosen_level_for(scope, settings, provider, &m.id).map(str::to_owned).or_else(|| m.default_level.clone()).unwrap_or_default();
    if m.levels.len() == 1 && m.default_level.is_some() {
        let (item, row) = menu::label_item(MODEL_TITLE_X, mtm);
        row.set(&format!("{THINKING} {}", level_title(&m.levels[0])), false, false);
        return Some(ThinkingRow { item, control: None, levels: m.levels.clone() });
    }
    // A model with no default of its own gets a first "Default" segment: no level chosen, each job runs its own effort
    // (the app's empty level). It shows selected until a level is picked (climb 2: an unselected control read as broken,
    // and lighting the agent's level was false).
    let levels: Vec<String> = if m.default_level.is_none() { std::iter::once(String::new()).chain(m.levels.iter().cloned()).collect() } else { m.levels.clone() };
    let titles: Vec<String> = levels.iter().map(|l| if l.is_empty() { DEFAULT_LEVEL.to_string() } else { level_title(l) }).collect();
    let labels = text_width(THINKING, &menu_font()).ceil() + 8.0;
    let current_title = if current.is_empty() { DEFAULT_LEVEL.to_string() } else { level_title(&current) };
    let (item, control) = menu::thinking_item(&titles, &current_title, width, labels, sel!(backgroundEffort:), tag, target, mtm);
    if let Some(c) = &control { c.setSelectedSegment(levels.iter().position(|l| *l == current).map_or(-1, |i| i as isize)); }
    // Agent ▸ Model lays it under a top-level radio's title; here the radios sit one step in.
    let shift = MODEL_TITLE_X - MODEL_X;
    if let Some(host) = item.view() {
        for v in host.subviews().iter() {
            let mut f = v.frame();
            f.origin.x += shift;
            v.setFrame(f);
        }
        let right = control.as_ref().map_or(0.0, |c| c.frame().origin.x + c.frame().size.width) + 16.0;
        host.setFrameSize(objc2_foundation::NSSize::new(width.max(right).ceil(), host.frame().size.height));
    }
    Some(ThinkingRow { item, control, levels })
}

/// The thinking selector's first segment while no level is chosen for the jobs: each runs its own effort.
pub(crate) const DEFAULT_LEVEL: &str = "Default";

/// While the menu tracks: new content lays a picker's rows again in its own submenu (a T3 instance or a model
/// arrived); otherwise the radios, the selectors and which thinking row shows follow the choice, and the captions
/// follow. The shared picker, then each task's.
pub(crate) fn sync(state: &mut State) {
    let shape = providers(&state.api, &state.engine, &state.t3_instances, &state.settings_value.background_model);
    if shape != state.background_rows.shape {
        if let Some(sub) = state.background_menu.clone() {
            // What is open stays open.
            let rows = &mut state.background_rows;
            for p in &rows.providers { rows.open.insert(p.id.clone(), p.disclosure.state() == NSControlStateValueOn); }
            let (target, mtm) = (state.target(), state.mtm);
            let fresh = menu(state, Some(&*target), mtm);
            relay(&fresh, &sub);
        }
    } else {
        sync_rows(&state.background_rows, &state.settings_value, &state.t3_instances);
        discard_stale_pending(&mut state.background_rows, &state.settings_value, &state.t3_instances);
    }
    for n in 0..state.task_pickers.len() {
        let scope = state.task_pickers[n].rows.scope;
        let shape = scope.shape(&state.api, &state.engine, &state.t3_instances, &state.settings_value);
        if shape == state.task_pickers[n].rows.shape {
            sync_rows(&state.task_pickers[n].rows, &state.settings_value, &state.t3_instances);
            discard_stale_pending(&mut state.task_pickers[n].rows, &state.settings_value, &state.t3_instances);
            continue;
        }
        let rows = &mut state.task_pickers[n].rows;
        for p in &rows.providers { rows.open.insert(p.id.clone(), p.disclosure.state() == NSControlStateValueOn); }
        let open = std::mem::take(&mut rows.open);
        let target = state.target();
        let (fresh, mut rows) = build(&state.api, &state.engine, &state.t3_instances, &state.settings_value, &open, scope, Some(&*target), state.mtm);
        rows.open = open;
        relay(&fresh, &state.task_pickers[n].menu);
        state.task_pickers[n].rows = rows;
        prepend_toggle(state, n);
    }
    sync_agent(state);
    sync_caption(state);
    sync_task_rows(state);
}

/// Whether `menu` is one of the harness/model picker submenus (Agent and Model / Agent ▸ Model, Background
/// Tasks ▸ Default, or any task's own picker).
pub(crate) fn is_picker_menu(state: &State, menu: &NSMenu) -> bool {
    state.api_item.as_ref().and_then(|i| i.submenu()).is_some_and(|m| std::ptr::eq(&*m, menu))
        || state.background_menu.as_ref().is_some_and(|m| std::ptr::eq(&**m, menu))
        || state.task_pickers.iter().any(|p| std::ptr::eq(&*p.menu, menu))
}

// ---- pub1204 picker ----
/// Agent and Model while the menu tracks (Heimdall T3 and the relay-only public edition): new content lays its rows
/// again in place (`t3native_menu::relay`, what is open staying open); otherwise its radios follow the agent's choice.
fn sync_agent(state: &mut State) {
    if !crate::RELAY_ONLY || state.agent_rows.scope != Scope::Agent { return; }
    let t3 = relay_rows(state);
    let shape = Scope::Agent.shape(&state.api, &state.engine, &t3, &state.settings_value);
    if shape == state.agent_rows.shape {
        sync_rows(&state.agent_rows, &state.settings_value, &t3);
        discard_stale_pending(&mut state.agent_rows, &state.settings_value, &t3);
        return;
    }
    let rows = &mut state.agent_rows;
    for p in &rows.providers { rows.open.insert(p.id.clone(), p.disclosure.state() == NSControlStateValueOn); }
    relay_agent(state);
}

/// Agent and Model laid again whole in the open submenu (the edition's own `t3native_menu::relay`).
fn relay_agent(_state: &mut State) {
    #[cfg(feature = "relay-only")]
    super::t3native_menu::relay(_state);
}

/// Agent and Model's rows for the menu (`t3native_menu::agent_menu`): the agent picker's menu, its rows kept in
/// `state.agent_rows`, Toby's open and closed providers kept across rebuilds.
#[cfg_attr(not(feature = "relay-only"), allow(dead_code))]
pub(crate) fn agent_menu(state: &mut State, target: Option<&AnyObject>, mtm: MainThreadMarker) -> Retained<NSMenu> {
    let open = std::mem::take(&mut state.agent_rows.open);
    let t3 = relay_rows(state);
    let (sub, mut rows) = build(&state.api, &state.engine, &t3, &state.settings_value, &open, Scope::Agent, target, mtm);
    rows.open = open;
    state.agent_rows = rows;
    sub
}

/// A short-lived confirmation belongs to the exact controls in this menu generation.
/// Rebuilding the catalog drops it, so even a queued click cannot target a replacement row.
pub(crate) struct Pending {
    item: Retained<NSMenuItem>,
    pub confirm: Retained<NSButton>,
    pub cancel: Retained<NSButton>,
    choice: Option<(String, String)>,
    previous: Option<(String, String)>,
}

fn discard(rows: &mut Rows) {
    if let Some(p) = rows.pending.take() {
        if let Some(menu) = unsafe { p.item.menu() } { menu.removeItem(&p.item); }
    }
}

/// Drop a staged confirmation row if the active selection moved or the staged model became unavailable.
fn discard_stale_pending(rows: &mut Rows, settings: &Settings, t3: &[T3Instance]) {
    let stale = rows.pending.as_ref().is_some_and(|p| {
        if rows.scope.chosen(settings, t3) != p.previous { return true; }
        match &p.choice {
            Some((provider, id)) => !rows.shape.iter().any(|r| r.route == *provider && r.reason.is_none()
                && r.models.iter().any(|m| m.id == *id && m.reason.is_none())),
            None => false,
        }
    });
    if stale { discard(rows); }
}

pub(crate) fn dismiss(state: &mut State) {
    discard(&mut state.agent_rows);
    discard(&mut state.background_rows);
    for task in &mut state.task_pickers { discard(&mut task.rows); }
}

pub(crate) fn stage(state: &mut State, sender: &AnyObject) {
    // AppKit sends the radio for a mouse press and its enclosing item for keyboard activation.
    let Some((which, index)) = locate(state, |rows| rows.models.iter().zip(&rows.model_items).position(|((b, ..), item)| {
        sender.downcast_ref::<NSButton>().is_some_and(|x| same(x, b))
            || sender.downcast_ref::<NSMenuItem>().is_some_and(|x| same(x, item))
    })) else { return };
    let mtm = state.mtm;
    let target = state.target();
    let settings = state.settings_value.clone();
    let t3 = match which { Which::Agent => relay_rows(state), _ => state.t3_instances.clone() };
    let (radio, provider, id) = {
        let rows = rows_mut(state, which);
        sync_rows(rows, &settings, &t3);
        rows.models[index].clone()
    };
    if !radio.isEnabled() { return; }
    let choice = (!provider.is_empty()).then_some((provider, id));
    let previous = rows_mut(state, which).scope.chosen(&settings, &t3);
    if previous == choice || radio.state() == NSControlStateValueOn {
        discard(rows_mut(state, which));
        return;
    }
    if rows_mut(state, which).pending.as_ref().is_some_and(|p| p.choice == choice && p.previous == previous) {
        return;
    }
    // Keep at most one pending confirmation bar across all picker submenus.
    dismiss(state);
    let rows = rows_mut(state, which);
    let anchor = rows.model_items[index].clone();
    let Some(menu) = (unsafe { anchor.menu() }) else { return };
    let width = anchor.view().map_or(menu::MIN_SUBMENU, |v| v.frame().size.width).max(196.0);
    let item = NSMenuItem::new(mtm);
    let host = controls::ControlRow::new_exact(rect(0.0, 0.0, width, 32.0), mtm);
    host.setAutoresizingMask(objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable);
    let button = |title: &str, x: f64, primary: bool| {
        let b = unsafe { NSButton::buttonWithTitle_target_action(&ns(title), Some(&*target), Some(sel!(resolvePicker:)), mtm) };
        b.setBezelStyle(objc2_app_kit::NSBezelStyle::Push);
        if primary {
            b.setKeyEquivalent(&ns("\r"));
            b.setBezelColor(Some(&objc2_app_kit::NSColor::controlAccentColor()));
        } else {
            b.setKeyEquivalent(&ns("\u{1b}"));
        }
        b.setFrame(rect(x, 1.0, 82.0, 30.0));
        b.setAutoresizingMask(objc2_app_kit::NSAutoresizingMaskOptions::ViewMinXMargin);
        host.addSubview(&b);
        b
    };
    let cancel = button("Cancel", width - 178.0, false);
    let confirm = button("Confirm", width - 90.0, true);
    item.setView(Some(&host));
    menu.insertItem_atIndex(&item, menu.indexOfItem(&anchor) + 1);
    rows.pending = Some(Pending { item, confirm, cancel, choice, previous });
}

pub(crate) fn resolve(state: &mut State, sender: &NSButton) {
    let Some((which, _)) = locate(state, |r| r.pending.as_ref()
        .filter(|p| same(sender, &p.confirm) || same(sender, &p.cancel)).map(|_| 0)) else { return };
    let rows = rows_mut(state, which);
    let Some(p) = rows.pending.take() else { return };
    if let Some(menu) = unsafe { p.item.menu() } { menu.removeItem(&p.item); }
    if !same(sender, &p.confirm) { return; }
    let scope = rows.scope;
    let t3 = if scope == Scope::Agent { relay_rows(state) } else { state.t3_instances.clone() };
    if scope.chosen(&state.settings_value, &t3) != p.previous { return; }
    if let Some((provider, id)) = &p.choice {
        let shape = scope.shape(&state.api, &state.engine, &t3, &state.settings_value);
        if !shape.iter().any(|r| r.route == *provider && r.reason.is_none()
            && r.models.iter().any(|m| m.id == *id && m.reason.is_none())) { return; }
    }
    // Only the app's Settings acknowledgement changes the active radio, including on failure.
    match scope {
        Scope::Agent => for action in agent_actions(p.choice.as_ref()) { state.emit(action); },
        Scope::Shared => if let Some((provider, id)) = p.choice { state.emit(UiAction::SetBackgroundModel { provider, id }); },
        Scope::Task(task) => {
            let (provider, id) = p.choice.unwrap_or_default();
            state.emit(UiAction::SetTaskModel { task, provider, id });
        }
    }
}

/// What a pick in Agent and Model sends: a model row its account and model (`SelectRelayRoute`, relay mode on), Automatic
/// (`None`) the account alone.
pub(crate) fn agent_actions(wanted: Option<&(String, String)>) -> Vec<UiAction> {
    match wanted {
        Some((provider, id)) => match t3_instance(provider) {
            Some(account) => vec![UiAction::SelectRelayRoute { model: (!id.is_empty()).then(|| id.clone()), account: account.to_owned() }],
            None => vec![],
        },
        None => vec![UiAction::SelectRelayAccount(None)],
    }
}

/// The menu's copy of the settings after a pick, as the app will apply it: the agent's account and model (Automatic:
/// the account goes, the model stays), relay mode on.
pub(crate) fn apply_agent_choice(settings: &mut Settings, wanted: Option<&(String, String)>) {
    settings.agent_relay = true;
    match wanted {
        Some((provider, id)) => {
            if let Some(account) = t3_instance(provider) { settings.agent_relay_account = Some(account.to_owned()); }
            if !id.is_empty() { settings.agent_relay_model = Some(id.clone()); }
        }
        None => settings.agent_relay_account = None,
    }
}
// ---- end pub1204 picker ----

/// `fresh`'s items moved into the open `into`, in order: the submenu on screen stays the same object.
fn relay(fresh: &NSMenu, into: &NSMenu) {
    into.removeAllItems();
    for item in fresh.itemArray().iter() {
        fresh.removeItem(&item);
        into.addItem(&item);
    }
    show_menu_images(into);
}

/// One picker's radios, selectors and thinking rows follow the choice, in place.
pub(crate) fn sync_rows(rows: &Rows, settings: &Settings, t3: &[T3Instance]) {
    let chosen = rows.scope.chosen(settings, t3);
    let selected = chosen.clone().unwrap_or_default();
    if let Some((radio, ..)) = rows.models.first().filter(|(_, p, _)| p.is_empty()) {
        radio.setState(if chosen.is_none() { NSControlStateValueOn } else { NSControlStateValueOff });
    }
    for p in &rows.providers {
        let open = p.disclosure.state() == NSControlStateValueOn;
        for i in p.models.clone() {
            let (radio, provider, id) = &rows.models[i];
            let on = row_on(&selected, provider, id);
            radio.setState(if on { NSControlStateValueOn } else { NSControlStateValueOff });
            // By route and model: a Custom group shares its OpenCode instance's route.
            let usable = rows.shape.iter().any(|s| &s.route == provider && s.reason.is_none() && s.models.iter().any(|m| &m.id == id && m.reason.is_none()));
            radio.setEnabled(usable);
            if let Some(Some(t)) = rows.thinking.get(i) {
                t.item.setHidden(!(open && on));
                let level = chosen_level_for(rows.scope, settings, provider, id).map(str::to_owned)
                    .or_else(|| rows.shape.iter().filter(|s| &s.route == provider).find_map(|s| s.models.iter().find(|m| &m.id == id)).and_then(|m| m.default_level.clone()))
                    .unwrap_or_default();
                if let Some(c) = &t.control {
                    if let Some(at) = t.levels.iter().position(|x| *x == level) { c.setSelectedSegment(at as isize); }
                }
            }
        }
    }
}

/// The Default Model row: one line, its model as a quiet short name on the right ("Luna"; Toby, 3 Nov 18:28: "too
/// much text"); where it runs, its level and the tasks it serves are its tooltip. The old caption line stays hidden.
fn sync_caption(state: &State) {
    let line = caption(&state.api, &state.engine, &state.t3_instances, &state.settings_value);
    if let Some(row) = &state.background_caption {
        row.set(&menu::one_line(&line), false, false);
        if let Some(item) = row.enclosingMenuItem() { item.setHidden(true); }
    }
    let Some(sub) = &state.background_menu else { return };
    let Some(item) = state.menu.itemArray().iter().find(|i| i.submenu().is_some_and(|m| std::ptr::eq(&*m, &**sub))) else { return };
    // What it serves now: not the tasks a fallback moved off it, none while emergency mode pauses every task.
    let inheriting: Vec<BackgroundTask> = if state.relay.emergency() { vec![] } else {
        inheriting(&state.settings_value).into_iter().filter(|t| !state.background_routes.iter().any(|(r, ..)| r == t)).collect()
    };
    let (value, mark) = marked_value(&line, menu::BACKGROUND_MODEL_TITLE, mark_of(&state.api, &state.engine, &state.t3_instances, &state.settings_value, &state.settings_value.background_model));
    menu::set_value_marked(&item, Some(&value), mark.as_deref());
    menu::set_subtitle(&item, None);
    let names: Vec<&str> = inheriting.iter().map(|t| t.title()).collect();
    let tip = match names.as_slice() {
        [] => format!("{line}. No task runs it now"),
        [one] => format!("{line}. The default for {one}, which has no model of its own"),
        [rest @ .., last] => format!("{line}. The default for {} and {last}, which have no model of their own", rest.join(", ")),
    };
    item.setToolTip(Some(&ns(&tip)));
}

/// A caption's model as a row's quiet value: its name alone, short ("GPT-6 Luna · Codex subscription" → "Luna"), cut
/// at one width for every row of the section.
pub(crate) fn quiet(line: &str) -> String {
    quiet_after(line, "")
}

/// `quiet` after `prefix` (a fallback's "↪ "), the prefix's room coming off the name's: cut at one width in every task
/// row (the Default Model's longer title measures its own row, `marked_value`).
fn quiet_after(line: &str, prefix: &str) -> String {
    let titles: Vec<String> = OWN_MODEL_TASKS.iter().map(|t| format!("{}{prefix}", t.title())).collect();
    let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
    let name = menu::quiet_name(line.split(" \u{b7} ").next().unwrap_or_default());
    format!("{prefix}{}", menu::fit_value_beside(&titles, &name))
}

/// A row that chooses a model (`title`): its short name after the provider's mark, cut to the room left beside both.
fn marked_value(line: &str, title: &str, mark: Option<String>) -> (String, Option<String>) {
    let name = menu::quiet_name(line.split(" \u{b7} ").next().unwrap_or_default());
    // The mark stays (round 3: dropping it on a long name lost the row's sign); the name gives way around it.
    match mark {
        Some(mark) => (menu::fit_value_beside(&[&format!("{title}\u{2003}\u{2002}")], &name), Some(mark)),
        None => (menu::fit_value_beside(&[title], &name), None),
    }
}

/// The provider mark (`menu::provider_image`'s name) of a choice: Anthropic's for Claude through T3.
/// A T3 instance's is its driver's (`t3_title`), as the picker's own row shows it; a provider no longer listed still gets
/// a generic mark, so a chosen model never reads as an inherited one (code review).
fn mark_of(api: &ApiProviders, engine: &EngineStatus, t3: &[T3Instance], settings: &Settings, selected: &(String, String)) -> Option<String> {
    if selected.0.is_empty() { return None }
    if let Some(instance) = t3_instance(&selected.0) {
        if let Some(i) = t3.iter().find(|i| i.instance == instance) {
            return Some(if is_custom_model(&i.driver, &selected.1) { "custom".to_string() } else { t3_title(i).1 })
        }
        return Some(driver_mark(instance.split('_').next().unwrap_or(instance)).to_string());
    }
    let shape = Scope::Shared.shape(api, engine, t3, settings);
    Some(shape.into_iter().find(|p| p.id == normal(&selected.0)).map_or_else(|| "network".to_string(), |p| p.icon))
}

// ---- pub1204 picker ----
/// Agent and Model's row mark: the chosen model's provider row's (each harness's logo, Custom's generic one); none on
/// Automatic.
pub(crate) fn agent_mark(state: &State) -> Option<String> {
    let t3 = relay_rows(state);
    let (provider, id) = match &state.live_relay {
        Some((instance, _, model)) => (format!("{}{instance}", crate::model::T3_PROVIDER_PREFIX), model.clone()),
        None => agent_choice(&state.settings_value, &t3)?,
    };
    let shape = Scope::Agent.shape(&state.api, &state.engine, &t3, &state.settings_value);
    let provider = normal(&provider);
    shape.iter().find(|p| p.route == provider && p.models.iter().any(|m| m.id == id))
        .or_else(|| shape.iter().find(|p| p.route == provider))
        .map(|p| p.icon.clone())
}

/// Background Tasks' row values set again (after `menu::settle_width` moves the values' stop).
pub(crate) fn sync_values(state: &State) {
    sync_task_rows(state);
}

/// A task's model as the paused stand-ins show it (emergency mode): its short name, nothing while it is off.
pub(crate) fn paused_value(state: &State, task: BackgroundTask) -> Option<String> {
    (!state.settings_value.background_off.contains(&task)).then(|| quiet(&task_caption(&state.api, &state.engine, &state.t3_instances, &state.settings_value, task)))
}

/// The tasks that run the Default Model: on, and without a model of their own.
pub(crate) fn inheriting(settings: &Settings) -> Vec<BackgroundTask> {
    OWN_MODEL_TASKS.into_iter().filter(|t| !settings.background_off.contains(t) && task_choice(settings, *t).is_none()).collect()
}

/// A task's own Model row: the model it runs ("Claude Haiku 5.5 · Claude code 2"), a native row in the title
/// column under the task's toggle, its chevron to the picker; hidden while the task is off.
pub(crate) fn task_caption(api: &ApiProviders, engine: &EngineStatus, t3: &[T3Instance], settings: &Settings, task: BackgroundTask) -> String {
    caption_of(api, engine, t3, settings, &Scope::Task(task).runs(settings))
}

fn sync_task_rows(state: &State) {
    sync_caption(state);
    // Each task picker's Use Default Model row names the default after it, in grey (climb round 3: which model it was
    // meant opening another submenu).
    let default = quiet(&caption(&state.api, &state.engine, &state.t3_instances, &state.settings_value));
    for p in &state.task_pickers {
        let Some((radio, ..)) = p.rows.models.first() else { continue };
        let text = objc2_foundation::NSMutableAttributedString::new();
        text.appendAttributedString(&super::util::attributed(SAME_AS_SHARED, &menu_font(), &super::util::label()));
        text.appendAttributedString(&super::util::attributed(&format!("  {default}"), &menu_font(), &super::util::secondary()));
        let wanted = if state.settings_value.background_model.0.is_empty() { SAME_AS_SHARED.to_string() } else { format!("{SAME_AS_SHARED}  {default}") };
        if state.settings_value.background_model.0.is_empty() { text.mutableString().setString(&ns(SAME_AS_SHARED)); }
        if radio.attributedTitle().string().to_string() != wanted { radio.setAttributedTitle(&text); }
    }
    let emergency = state.relay.emergency();
    for p in &state.task_pickers {
        let off = state.settings_value.background_off.contains(&p.task);
        // A task that is off answers on nothing, whatever route the app last reported for it.
        let route = state.background_routes.iter().find(|(t, ..)| *t == p.task && !off).map(|(_, provider, id)| (provider.clone(), id.clone()));
        let own = Scope::Task(p.task).chosen(&state.settings_value, &state.t3_instances).is_some();
        let caption = task_caption(&state.api, &state.engine, &state.t3_instances, &state.settings_value, p.task);
        // One line (Toby, 3 Nov 18:28): the row's value is the model it really runs, as a quiet short name: off; on a
        // fallback, the arrow and what answers now; its own model after its provider's mark; the Default Model's
        // plain, so a model of its own stands out without a "Default" word. Where it runs is the tooltip.
        let (value, mark) = if off { (Some(OFF.to_string()), None) } else {
            match &route {
                // What answers now, by its model's name like every other row (both judges, climb 3 Nov round 0: "↪ Claude"
                // named a place, not a model); the orange arrow says it changed, the tooltip where it runs and why.
                Some(now) => {
                    let line = caption_of(&state.api, &state.engine, &state.t3_instances, &state.settings_value, now);
                    (Some(quiet_after(&line, "\u{21aa} ")), None)
                }
                None if own => {
                    let (value, mark) = marked_value(&caption, p.task.title(), mark_of(&state.api, &state.engine, &state.t3_instances, &state.settings_value, &Scope::Task(p.task).runs(&state.settings_value)));
                    (Some(value), mark)
                }
                None => (Some(quiet(&caption)), None),
            }
        };
        menu::set_subtitle(&p.item, None);
        // Off: "Off" as the value; the title keeps its ink, the row being the way to switch it on again.
        menu::set_value_marked(&p.item, value.as_deref(), mark.as_deref());
        let tip = match route {
            Some(r) => fallback_tip(&state.api, &state.engine, &state.t3_instances, &state.settings_value, p.task, &r),
            None if off => format!("{} is off", p.task.title()),
            None if own => caption.clone(),
            None if state.settings_value.background_model.0.is_empty() => "No default model chosen".to_string(),
            None => format!("{caption}, the default model"),
        };
        p.item.setToolTip(Some(&ns(&tip)));
        // Emergency mode: the greyed stand-ins take the rows' place.
        p.item.setHidden(emergency);
    }
}

/// A task row's value while the task is off.
pub(crate) const OFF: &str = "Off";

/// The sign's tooltip: the pick it stands in for, why that cannot run when the picker knows (its provider's
/// reason), and what runs instead.
fn fallback_tip(api: &ApiProviders, engine: &EngineStatus, t3: &[T3Instance], settings: &Settings, task: BackgroundTask, now: &(String, String)) -> String {
    let scope = Scope::Task(task);
    let pick = scope.runs(settings);
    let why = scope.shape(api, engine, t3, settings).into_iter().find(|p| p.id == normal(&pick.0)).and_then(|p| p.reason)
        .or_else(|| (!scope.t3() && t3_instance(&pick.0).is_some()).then(|| "T3 cannot run its tools".to_string()));
    let pick = caption_of(api, engine, t3, settings, &pick);
    let why = why.map_or_else(String::new, |w| format!(" ({w})"));
    format!("{} runs on {} while {pick} cannot{why}", task.title(), caption_of(api, engine, t3, settings, now))
}

/// Which picker's rows: the shared one, a task's (by index), or Agent and Model's.
#[derive(Clone, Copy)]
enum Which { Shared, Task(usize), Agent }

/// The picker holding `found`, and the index `found` gave.
fn locate(state: &State, found: impl Fn(&Rows) -> Option<usize>) -> Option<(Which, usize)> {
    if let Some(i) = found(&state.background_rows) { return Some((Which::Shared, i)); }
    if let Some(i) = found(&state.agent_rows) { return Some((Which::Agent, i)); }
    state.task_pickers.iter().enumerate().find_map(|(n, p)| found(&p.rows).map(|i| (Which::Task(n), i)))
}

fn rows_mut(state: &mut State, which: Which) -> &mut Rows {
    match which { Which::Shared => &mut state.background_rows, Which::Task(n) => &mut state.task_pickers[n].rows, Which::Agent => &mut state.agent_rows }
}

fn same<T: objc2::Message>(a: &T, b: &T) -> bool { std::ptr::eq(a, b) }

/// A provider's disclosure (`sender`): its models (and the chosen one's thinking row) show or hide in place; the
/// choice holds for this run.
pub(crate) fn toggle(state: &mut State, sender: &NSButton, open: bool) {
    let Some((which, index)) = locate(state, |r| r.providers.iter().position(|p| same(&*p.disclosure, sender))) else { return };
    let settings = state.settings_value.clone();
    let t3 = match which { Which::Agent => relay_rows(state), _ => state.t3_instances.clone() };
    let rows = rows_mut(state, which);
    if !sender.isEnabled() { return; }
    if !open { discard(rows); }
    let id = rows.providers[index].id.clone();
    rows.open.insert(id.clone(), open);
    let p = &rows.providers[index];
    if p.disclosure.state() != if open { NSControlStateValueOn } else { NSControlStateValueOff } {
        p.disclosure.setState(if open { NSControlStateValueOn } else { NSControlStateValueOff });
    }
    let selected = rows.scope.chosen(&settings, &t3).unwrap_or_default();
    for i in p.models.clone() {
        let (_, provider, id) = &rows.models[i];
        rows.model_items[i].setHidden(!open);
        if let Some(Some(t)) = rows.thinking.get(i) { t.item.setHidden(!(open && row_on(&selected, provider, id))); }
    }
    if open {
        state.emit(UiAction::RefreshHarnessModels { provider: id });
    }
}

/// A model's level picked on its selector (`sender`): kept and sent to the app (one level per model, whichever
/// picker shows it); the captions name it.
pub(crate) fn level_picked(state: &mut State, sender: &NSSegmentedControl) {
    let found = locate(state, |r| r.thinking.iter().position(|t| t.as_ref().and_then(|t| t.control.as_ref()).is_some_and(|c| same(&**c, sender))));
    let Some((which, index)) = found else { return };
    let rows = rows_mut(state, which);
    let Some(Some(t)) = rows.thinking.get(index) else { return };
    let Some(level) = usize::try_from(sender.selectedSegment()).ok().and_then(|i| t.levels.get(i)).cloned() else { return };
    let Some((_, provider, id)) = rows.models.get(index).cloned() else { return };
    let is_agent = matches!(which, Which::Agent);
    let scope = if is_agent { Scope::Agent } else { Scope::Shared };
    if chosen_level_for(scope, &state.settings_value, &provider, &id).unwrap_or_default() == level { return; }
    let efforts = if is_agent { &mut state.settings_value.agent_relay_efforts } else { &mut state.settings_value.background_efforts };
    efforts.retain(|(p, i, _)| !(normal(p) == provider && *i == id));
    // Default (the empty level): no level kept, back to default effort.
    if !level.is_empty() { efforts.push((provider.clone(), id.clone(), level.clone())); }
    if is_agent {
        state.emit(UiAction::SetAgentRelayEffort { provider, id, level });
    } else {
        state.emit(UiAction::SetBackgroundEffort { provider, id, level });
        sync_caption(state);
        sync_task_rows(state);
    }
}

/// [menu lane] `heimdall-ui-demo --background-picker`'s data, matching T3's live `orchestrator_capabilities` of 30 Oct:
/// Claude code 2 (Opus, Sonnet, Fable, Haiku 5.5, efforts low … ultrathink, Haiku's default medium) and Codex
/// (GPT-6 Luna, low … max).
#[doc(hidden)]
pub(crate) fn demo_t3() -> Vec<T3Instance> {
    let efforts = |extra: bool| { let mut e = vec!["low", "medium", "high", "xhigh", "max"]; if extra { e.push("ultracode"); } e.push("ultrathink"); e.into_iter().map(String::from).collect::<Vec<_>>() };
    let claude = |id: &str, name: &str, extra: bool, default: &str| T3Model { id: id.into(), name: name.into(), efforts: efforts(extra), default_effort: Some(default.into()) };
    vec![
        T3Instance { instance: T3_DEFAULT_INSTANCE.into(), name: "Claude code 2".into(), driver: "claudeAgent".into(), models: vec![
            claude("claude-opus-5-5", "Claude Opus 5.5", true, "medium"),
            claude("claude-sonnet-5-5", "Claude Sonnet 5.5", false, "high"),
            claude("claude-fable-5-1", "Claude Fable 5.1", true, "medium"),
            claude("claude-haiku-5-5", "Claude Haiku 5.5", false, "medium"),
        ] },
        T3Instance { instance: "codex".into(), name: "Codex".into(), driver: "codex".into(), models: vec![
            T3Model { id: "gpt-6-luna".into(), name: "GPT-6 Luna".into(), efforts: ["low", "medium", "high", "xhigh", "max"].map(String::from).to_vec(), default_effort: Some("medium".into()) },
        ] },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(feature = "relay-only"))] // ---- t3native ---- only the tests with providers of their own use it
    fn haiku() -> (String, String) { (BACKGROUND_DEFAULT.0.into(), BACKGROUND_DEFAULT.1.into()) }

    // ---- t3native ---- its providers are T3's only (t3native_render, menu_rows)
    #[cfg(not(feature = "relay-only"))]
    #[test]
    fn providers_say_how_they_are_reached_in_the_menus_order() {
        let api = crate::demo_all_providers(ProviderAuth::Connected);
        let engine = EngineStatus { model_id: "qwen".into(), models: vec![EngineModel { id: "qwen".into(), label: "Qwen3.8 27B".into(), ..Default::default() }], ..Default::default() };
        let all = providers(&api, &engine, &demo_t3(), &haiku());
        let titles: Vec<(String, Option<String>, Access)> = all.iter().map(|p| (p.title.clone(), p.via.clone(), p.access)).collect();
        let at = |t: &str| titles.iter().position(|(x, ..)| x == t).unwrap_or_else(|| panic!("{t} missing from {titles:?}"));
        assert_eq!(titles[0], (LOCAL_ENGINE_TITLE.to_string(), None, Access::ThisMac));
        assert_eq!(titles[at("Claude Code subscription")].1.as_deref(), Some("Claude code 2"));
        assert_eq!(titles[at("Codex subscription")].1.as_deref(), Some("T3 Code"), "the T3 Codex instance, named once");
        assert!(at("Claude Code subscription") < at("Anthropic API") && at("OpenCode Go subscription") < at("Anthropic API"));
        assert!(all.iter().all(|p| p.title.contains(p.access.label()) || p.via.as_deref() == Some("this Mac") || p.id == LOCAL_ENGINE), "{titles:?}");
        let t3 = all.iter().find(|p| p.id == "t3:claudeAgent_claude_code_2").unwrap();
        let names: Vec<&str> = t3.models.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["Claude Opus 5.5", "Claude Sonnet 5.5", "Claude Fable 5.1", "Claude Haiku 5.5"]);
        assert_eq!(t3.models[3].levels.last().map(String::as_str), Some("ultrathink"));
    }

    // ---- t3native ---- its providers are T3's only (t3native_render, menu_rows)
    #[cfg(not(feature = "relay-only"))]
    #[test]
    fn haiku_on_anthropic_api_is_always_listed_and_a_missing_key_says_so() {
        let api = crate::demo_anthropic_providers(ProviderAuth::Missing);
        let all = providers(&api, &EngineStatus::default(), &[], &haiku());
        let anthropic = all.iter().find(|p| p.id == "anthropic").unwrap();
        assert_eq!(anthropic.reason.as_deref(), Some("Not connected"));
        assert!(anthropic.models.iter().any(|m| m.id == BACKGROUND_DEFAULT.1));
        // Nothing listed by the app at all: the default still shows.
        let all = providers(&ApiProviders::default(), &EngineStatus::default(), &[], &haiku());
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].models[0].name, "Claude Haiku 5.5");
        // A connected provider without models is left out; a missing one is not offered.
        assert!(!providers(&crate::demo_anthropic_providers(ProviderAuth::Connected), &EngineStatus::default(), &[], &haiku()).iter().any(|p| p.id == "openai"));
    }

    #[test]
    fn a_t3_choice_t3_has_not_listed_stays_with_its_reason() {
        let chosen = ("t3:".to_string(), "claude-haiku-5-5".to_string());
        let all = providers(&ApiProviders::default(), &EngineStatus::default(), &[], &chosen);
        let t3 = all.iter().find(|p| p.id == format!("t3:{T3_DEFAULT_INSTANCE}")).unwrap();
        if crate::RELAY_ONLY {
            // ---- t3native ---- The instance's own name is the title.
            assert_eq!((t3.reason.as_deref(), t3.title.as_str(), t3.via.as_deref()), (Some("T3 Code not running"), T3_DEFAULT_NAME, None));
        } else {
            assert_eq!((t3.reason.as_deref(), t3.via.as_deref()), (Some("T3 Code not running"), Some(T3_DEFAULT_NAME)));
        }
        // Listed: no stand-in row, the real one.
        let all = providers(&ApiProviders::default(), &EngineStatus::default(), &demo_t3(), &chosen);
        assert_eq!(all.iter().filter(|p| p.id.starts_with(T3_PROVIDER_PREFIX)).count(), 2);
    }

    // ---- t3native ---- its providers are T3's only (t3native_render, menu_rows)
    #[cfg(not(feature = "relay-only"))]
    #[test]
    fn the_caption_names_the_t3_instance_and_the_chosen_level() {
        let mut settings = Settings { background_model: ("t3:claudeAgent_claude_code_2".into(), "claude-haiku-5-5".into()), ..Default::default() };
        let api = ApiProviders::default();
        assert_eq!(caption(&api, &EngineStatus::default(), &demo_t3(), &settings), "Claude Haiku 5.5 · Claude code 2");
        settings.background_efforts.push(("t3:claudeAgent_claude_code_2".into(), "claude-haiku-5-5".into(), "low".into()));
        assert_eq!(caption(&api, &EngineStatus::default(), &demo_t3(), &settings), "Claude Haiku 5.5 · Claude code 2 · Low");
        // `t3:` alone is the default instance, for the level too.
        settings.background_model.0 = "t3:".into();
        assert_eq!(caption(&api, &EngineStatus::default(), &demo_t3(), &settings), "Claude Haiku 5.5 · Claude code 2 · Low");
        // An API choice keeps the menu's naming (every provider says API or subscription, menu branch 30 Oct); its level
        // follows.
        let settings = Settings { background_efforts: vec![("anthropic".into(), "claude-haiku-5-5".into(), "xhigh".into())], ..Default::default() };
        assert_eq!(caption(&crate::demo_anthropic_providers(ProviderAuth::Connected), &EngineStatus::default(), &[], &settings), "Claude Haiku 5.5 · Anthropic API · XHigh");
    }

    #[test]
    fn the_default_model_serves_the_tasks_without_their_own_model() {
        // Active Background Tasks: Islands on its own Haiku, Voice Names off; DayTimeline inherits.
        let own = |t| (t, ISLANDS_DEFAULT.0.to_string(), ISLANDS_DEFAULT.1.to_string());
        let settings = Settings { task_models: vec![own(BackgroundTask::Islands)], background_off: vec![BackgroundTask::VoiceNames], ..Default::default() };
        assert_eq!(inheriting(&settings), [BackgroundTask::DayTimeline]);
        // An own entry with no provider is "Use Default Model": it inherits.
        let settings = Settings { task_models: vec![(BackgroundTask::DayTimeline, String::new(), String::new())], ..Default::default() };
        assert!(inheriting(&settings).contains(&BackgroundTask::DayTimeline));
    }

    #[test]
    fn levels_read_as_words() {
        let titles: Vec<String> = ["off", "low", "xhigh", "max", "ultracode", "ultrathink"].iter().map(|l| level_title(l)).collect();
        assert_eq!(titles, ["Off", "Low", "XHigh", "Max", "Ultracode", "Ultrathink"]);
    }
}

// ---- pub1204 picker ----
#[cfg(test)]
mod agent_picker_tests {
    use super::*;

    fn model(id: &str, name: &str) -> T3Model { T3Model { id: id.into(), name: name.into(), efforts: vec![], default_effort: None } }
    fn instance(id: &str, name: &str, driver: &str, models: &[(&str, &str)]) -> T3Instance {
        T3Instance { instance: id.into(), name: name.into(), driver: driver.into(), models: models.iter().map(|(i, n)| model(i, n)).collect() }
    }
    /// Toby's T3 on 4 Dec: Claude, Codex, Grok, Antigravity on Gemini, and OpenCode with a Custom endpoint beside its own model.
    fn every_harness() -> Vec<T3Instance> {
        vec![
            instance("claudeAgent", "Claude", "claudeAgent", &[("claude-opus-5-5", "Claude Opus 5.5"), ("claude-haiku-5-5", "Claude Haiku 5.5")]),
            instance("codex", "Codex", "codex", &[("gpt-6.2-sol", "GPT-6.2 Sol")]),
            instance("grok", "Grok", "grok", &[("grok-4.7", "Grok 4.7")]),
            instance("antigravity", "Antigravity", "antigravity", &[("gemini-4-neon", "Gemini 4 Neon")]),
            instance("opencode", "OpenCode", "opencode", &[("opencode/big-pickle", "Big Pickle"), ("heimdall-custom/llama-4-70b", "Llama 4 70B")]),
        ]
    }
    fn agent_shape(t3: &[T3Instance], settings: &Settings) -> Vec<Provider> {
        Scope::Agent.shape(&ApiProviders::default(), &EngineStatus::default(), t3, settings)
    }

    #[test]
    fn the_agent_picker_offers_every_model_of_every_harness_with_its_mark() {
        let shape = agent_shape(&every_harness(), &Settings::default());
        let rows: Vec<(&str, &str)> = shape.iter().map(|p| (p.id.as_str(), p.icon.as_str())).collect();
        assert_eq!(rows, [("t3:claudeAgent", "anthropic"), ("t3:codex", "codex"), ("t3:grok", "grok"), ("t3:antigravity", "antigravity"),
            ("t3:opencode", "opencode"), ("t3:opencode#custom", "custom")]);
        let models: usize = shape.iter().map(|p| p.models.len()).sum();
        assert_eq!(models, 7, "every model T3 lists is a row");
        assert!(shape.iter().all(|p| p.reason.is_none()), "nothing listed is refused");
        // The background picker shows the same marks (one component, one look).
        let background = Scope::Shared.shape(&ApiProviders::default(), &EngineStatus::default(), &every_harness(), &Settings::default());
        for p in background.iter().filter(|p| p.id.starts_with(T3_PROVIDER_PREFIX)) {
            let agent = shape.iter().find(|a| a.id == p.id).unwrap_or_else(|| panic!("{} missing from the agent's picker", p.id));
            assert_eq!((&agent.icon, &agent.models), (&p.icon, &p.models), "{}", p.id);
        }
    }

    #[test]
    fn background_pickers_offer_custom_provider_like_the_agent_picker() {
        // Toby, 4 Dec 21:29: "why can't we add custom provider to the background jobs?"
        let custom = |id: &str| ApiProviderRow { id: id.into(), name: "Custom".into(), icon: "custom".into(), console_url: String::new(), auth: ProviderAuth::Missing,
            notice: None, sign_in: false, custom_url: true, key_required: false, endpoint: None, group: ProviderGroup::ApiKey, key_fallback: false };
        let api = ApiProviders { providers: vec![custom("openrouter"), custom(CUSTOM_PROVIDER_ID)], ..Default::default() };
        assert_eq!(custom_provider_row(&api, Scope::Shared, true), Some(1), "the shared Background Tasks picker opens the Custom panel");
        assert_eq!(custom_provider_row(&api, Scope::Task(BackgroundTask::Islands), true), Some(1), "and each task's own picker");
        assert_eq!(custom_provider_row(&api, Scope::Agent, true), None, "Agent and Model adds its own row");
        assert_eq!(custom_provider_row(&api, Scope::Shared, false), None, "the Pi editions connect it in Agent ▸ Model");
        assert_eq!(custom_provider_row(&ApiProviders::default(), Scope::Shared, true), None, "no Custom provider, no row");
    }

    #[test]
    fn a_splash_endpoints_model_is_a_choice_in_every_picker() {
        // T3's OpenCode instance on 4 Dec 21:43 after the paste of http://127.0.0.1:8124/v1 (Splash serving Qwen4).
        let qwen = "heimdall-custom/unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M";
        let t3 = vec![instance("claudeAgent", "Claude", "claudeAgent", &[("claude-opus-5-5", "Claude Opus 5.5")]),
            instance("opencode", "OpenCode", "opencode", &[("opencode-go/glm-5.3-flash", "GLM-5.3-Flash"), (qwen, "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M")])];
        for scope in [Scope::Shared, Scope::Task(BackgroundTask::Islands), Scope::Agent] {
            let shape = scope.shape(&ApiProviders::default(), &EngineStatus::default(), &t3, &Settings::default());
            let custom = shape.iter().find(|p| p.id == "t3:opencode#custom").unwrap_or_else(|| panic!("{scope:?}: no Custom group"));
            assert_eq!((custom.route.as_str(), custom.models[0].id.as_str(), custom.models[0].name.as_str()), ("t3:opencode", qwen, "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M"), "{scope:?}");
            assert!(custom.reason.is_none() && custom.models[0].reason.is_none(), "{scope:?}: it can be chosen");
        }
    }

    #[test]
    fn custom_endpoint_models_are_their_own_group_routed_through_opencode() {
        assert!(is_custom_model("opencode", "heimdall-custom/llama-4-70b"));
        assert!(!is_custom_model("opencode", "opencode/big-pickle"));
        assert!(!is_custom_model("claudeAgent", "heimdall-custom/llama-4-70b"), "only OpenCode carries them");
        assert!(!is_custom_model("opencode", "heimdall-custom/") && !is_custom_model("opencode", "heimdall-customer/x"));
        assert_eq!(custom_model_name("heimdall-custom/llama-4-70b", "heimdall-custom/llama-4-70b"), "llama-4-70b", "no label: the bare id");
        let shape = agent_shape(&every_harness(), &Settings::default());
        let custom = shape.iter().find(|p| p.id == "t3:opencode#custom").expect("the Custom group");
        assert_eq!((custom.title.as_str(), custom.route.as_str(), custom.icon.as_str(), custom.via.as_deref()), (CUSTOM_TITLE, "t3:opencode", "custom", None));
        assert_eq!(custom.models.iter().map(|m| (m.id.as_str(), m.name.as_str())).collect::<Vec<_>>(), [("heimdall-custom/llama-4-70b", "Llama 4 70B")]);
        let opencode = shape.iter().find(|p| p.id == "t3:opencode").expect("OpenCode's own row");
        assert_eq!(opencode.models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["opencode/big-pickle"]);
        // An OpenCode that carries only Custom models has no row of its own; two Custom groups name their instance.
        let only = vec![instance("opencode", "OpenCode", "opencode", &[("heimdall-custom/a", "A")]), instance("opencode_2", "OpenCode 2", "opencode", &[("heimdall-custom/b", "B")])];
        let shape = agent_shape(&only, &Settings::default());
        let rows: Vec<(&str, Option<&str>)> = shape.iter().map(|p| (p.id.as_str(), p.via.as_deref())).collect();
        assert_eq!(rows, [("t3:opencode#custom", Some("OpenCode")), ("t3:opencode_2#custom", Some("OpenCode 2"))]);
        // Chosen in Background Tasks: its caption names it by the typed name and its group, its mark is Custom's.
        let settings = Settings { background_model: ("t3:opencode".into(), "heimdall-custom/llama-4-70b".into()), ..Default::default() };
        assert_eq!(caption(&ApiProviders::default(), &EngineStatus::default(), &every_harness(), &settings), "Llama 4 70B \u{b7} Custom");
        assert_eq!(mark_of(&ApiProviders::default(), &EngineStatus::default(), &every_harness(), &settings, &settings.background_model).as_deref(), Some("custom"));
    }

    #[test]
    fn the_agents_choice_is_its_account_and_model_and_automatic_is_none() {
        let t3 = every_harness();
        assert_eq!(agent_choice(&Settings::default(), &t3), None, "no account: Automatic");
        let on = |account: &str, model: Option<&str>| Settings { agent_relay_account: Some(account.into()), agent_relay_model: model.map(String::from), ..Default::default() };
        assert_eq!(agent_choice(&on("grok", Some("grok-4.7")), &t3), Some(("t3:grok".into(), "grok-4.7".into())));
        assert_eq!(agent_choice(&on("grok", None), &t3), Some(("t3:grok".into(), "grok-4.7".into())), "no model: the account's first");
        assert_eq!(agent_choice(&on("antigravity", Some("claude-opus-5-5")), &t3), Some(("t3:antigravity".into(), "gemini-4-neon".into())),
            "a model the account does not offer: its first, as the app runs it");
        assert_eq!(agent_choice(&on("gone", Some("x")), &t3), Some(("t3:gone".into(), "x".into())), "an account T3 has not listed keeps the model");
        // Its rows: exactly one on, under the account's provider.
        let shape = agent_shape(&t3, &on("grok", Some("grok-4.7")));
        let selected = agent_choice(&on("grok", Some("grok-4.7")), &t3).unwrap();
        let sel = &selected;
        let lit: Vec<(&str, &str)> = shape.iter().flat_map(|p| p.models.iter().filter(move |m| row_on(sel, &p.route, &m.id)).map(move |m| (p.id.as_str(), m.id.as_str()))).collect();
        assert_eq!(lit, [("t3:grok", "grok-4.7")]);
    }

    #[test]
    fn a_pick_sends_the_account_and_model_together_and_automatic_the_account_alone() {
        let pick = ("t3:grok".to_string(), "grok-4.7".to_string());
        assert_eq!(agent_actions(Some(&pick)), [UiAction::SelectRelayRoute { model: Some("grok-4.7".into()), account: "grok".into() }]);
        let custom = ("t3:opencode".to_string(), "heimdall-custom/llama-4-70b".to_string());
        assert_eq!(agent_actions(Some(&custom)), [UiAction::SelectRelayRoute { model: Some("heimdall-custom/llama-4-70b".into()), account: "opencode".into() }]);
        assert_eq!(agent_actions(None), [UiAction::SelectRelayAccount(None)]);
        assert!(agent_actions(Some(&("anthropic".to_string(), "claude-haiku-5-5".to_string()))).is_empty(), "only T3 accounts run the agent here");
        let mut s = Settings { agent_relay_account: Some("claudeAgent".into()), agent_relay_model: Some("claude-opus-5-5".into()), ..Default::default() };
        apply_agent_choice(&mut s, Some(&pick));
        assert_eq!((s.agent_relay, s.agent_relay_account.as_deref(), s.agent_relay_model.as_deref()), (true, Some("grok"), Some("grok-4.7")));
        apply_agent_choice(&mut s, None);
        assert_eq!((s.agent_relay_account.as_deref(), s.agent_relay_model.as_deref()), (None, Some("grok-4.7")), "Automatic keeps the model, as the app does");
    }

    #[test]
    fn the_agent_lists_only_the_accounts_the_relay_can_run() {
        let t3 = every_harness();
        assert_eq!(agent_instances(&t3, &[]).len(), t3.len(), "no relay list yet: T3's whole list");
        let accounts = vec![RelayAccount { id: "claudeAgent".into(), name: "Claude".into() }, RelayAccount { id: "grok".into(), name: "Grok".into() }];
        let ids: Vec<String> = agent_instances(&t3, &accounts).into_iter().map(|i| i.instance).collect();
        assert_eq!(ids, ["claudeAgent", "grok"]);
    }

    #[test]
    fn explicit_muse_is_independent_of_automatic_accounts_and_unavailable_claude() {
        let id = "meta-models/Muse-Glimmer-1.5-30B-GGUF:INT4-Q4_K";
        let t3 = vec![instance("claudeAgent", "Claude", "claudeAgent", &[]),
            instance("muse", "Muse Code", "muse", &[(id, "Glimmer 1.5 · Local")])];
        let settings = Settings { allowed_accounts: vec!["codex".into()], ..Default::default() };
        let shape = agent_shape(&t3, &settings);
        assert_eq!(shape.len(), 1, "unselected empty-model T3 providers are omitted");
        assert_eq!(shape[0].icon, "muse");
        assert_eq!(agent_actions(Some(&(shape[0].route.clone(), shape[0].models[0].id.clone()))),
            [UiAction::SelectRelayRoute { account: "muse".into(), model: Some(id.into()) }]);
        assert_eq!(Scope::Shared.shape(&Default::default(), &Default::default(), &t3, &settings)
            .iter().find(|p| p.route == "t3:muse").unwrap().icon, "muse");
        // When an empty-model provider IS the currently selected route, it is kept with Unavailable reason.
        let selected_settings = Settings { agent_relay_account: Some("claudeAgent".into()), ..Default::default() };
        let selected_shape = agent_shape(&t3, &selected_settings);
        assert_eq!(selected_shape.len(), 2);
        assert_eq!(selected_shape[0].route, "t3:claudeAgent");
        assert_eq!(selected_shape[0].reason.as_deref(), Some("Unavailable"));
    }

    #[test]
    fn each_harness_has_its_mark() {
        let marks: Vec<&str> = ["claudeAgent", "codex", "grok", "antigravity", "opencode", "muse", "musecode", "muse-code", "muse_code", "cursor"].iter().map(|d| driver_mark(d)).collect();
        assert_eq!(marks, ["anthropic", "codex", "grok", "antigravity", "opencode", "muse", "muse", "muse", "muse", "network"]);
        assert!(super::menu::provider_image("muse").is_some(), "verbatim Muse Code provider icon must decode");
    }

    #[test]
    fn agent_choice_follows_authoritative_relay_catalog_over_background_catalog() {
        let id = "meta-models/Muse-Glimmer-1.5-30B-GGUF:INT4-Q4_K";
        let relay = vec![
            instance("opencode_ultra", "OpenCode Ultra", "opencode", &[("google-ai-plan/gemini-4-neon", "Gemini 4 Neon")]),
            instance("muse", "Muse Code", "muse", &[(id, "Glimmer 1.5 · Local")]),
        ];
        let bg = vec![
            instance("opencode_ultra", "OpenCode Ultra", "opencode", &[("google-ai-plan/gemini-helium", "Gemini Helium")]),
            instance("muse", "Muse Code", "muse", &[(id, "Glimmer 1.5 · Local")]),
        ];
        let settings = Settings {
            agent_relay: true,
            agent_relay_account: Some("opencode_ultra".into()),
            agent_relay_model: None,
            ..Default::default()
        };
        assert_eq!(agent_choice(&settings, &relay), Some(("t3:opencode_ultra".into(), "google-ai-plan/gemini-4-neon".into())));
        assert_eq!(agent_choice(&settings, &bg), Some(("t3:opencode_ultra".into(), "google-ai-plan/gemini-helium".into())));
    }

    #[test]
    fn agent_scope_renders_thinking_row_and_reads_agent_relay_efforts() {
        let t3 = vec![T3Instance {
            instance: "opencode_ultra".into(),
            name: "OpenCode Ultra".into(),
            driver: "opencode".into(),
            models: vec![
                T3Model {
                    id: "google-ai-plan/gemini-4-neon".into(),
                    name: "Gemini 4 Neon".into(),
                    efforts: vec!["low".into(), "medium".into(), "high".into()],
                    default_effort: Some("medium".into()),
                },
                T3Model {
                    id: "google-ai-plan/gemini-helium".into(),
                    name: "Gemini Helium".into(),
                    efforts: vec!["high".into()],
                    default_effort: None,
                },
            ],
        }];
        let settings = Settings {
            agent_relay: true,
            agent_relay_account: Some("opencode_ultra".into()),
            agent_relay_model: Some("google-ai-plan/gemini-4-neon".into()),
            agent_relay_efforts: vec![("t3:opencode_ultra".into(), "google-ai-plan/gemini-4-neon".into(), "high".into())],
            background_efforts: vec![("t3:opencode_ultra".into(), "google-ai-plan/gemini-4-neon".into(), "low".into())],
            ..Default::default()
        };
        assert_eq!(chosen_level_for(Scope::Agent, &settings, "t3:opencode_ultra", "google-ai-plan/gemini-4-neon"), Some("high"));
        assert_eq!(chosen_level_for(Scope::Shared, &settings, "t3:opencode_ultra", "google-ai-plan/gemini-4-neon"), Some("low"));
        // Build the AppKit menu on the main thread when available (unit tests on macOS).
        if let Some(mtm) = MainThreadMarker::new() {
            let (_menu, rows) = build(&ApiProviders::default(), &EngineStatus::default(), &t3, &settings, &BTreeMap::new(), Scope::Agent, None, mtm);
            // Index 0 is Automatic, 1 is gemini-4-neon (selected), 2 is gemini-helium (unselected).
            let neon_thinking = rows.thinking[1].as_ref().expect("selected Scope::Agent model must have a thinking row");
            assert!(!neon_thinking.item.isHidden(), "selected model's thinking row must be visible");
            assert_eq!(neon_thinking.levels, ["low", "medium", "high"]);
            assert_eq!(neon_thinking.control.as_ref().unwrap().selectedSegment(), 2, "agent_relay_efforts 'high' must be selected");
            let helium_thinking = rows.thinking[2].as_ref().expect("unselected Scope::Agent model with efforts must still have a thinking row");
            assert!(helium_thinking.item.isHidden(), "unselected model's thinking row stays hidden");
            assert!(helium_thinking.control.is_some(), "single explicit variant with no default must still render a Default/variant selector");
            assert_eq!(helium_thinking.levels, ["", "high"], "no default_effort prepends Default segment");
        }
    }
}

// ---- t3native ----
#[cfg(test)]
mod t3native_tests {
    use super::*;

    #[test]
    fn background_providers_are_t3_instances_only_in_heimdall_t3() {
        let t3 = vec![T3Instance { instance: "codex".into(), name: "Codex".into(), driver: "codex".into(),
            models: vec![T3Model { id: "gpt-6.2-sol".into(), name: "GPT-6.2 Sol".into(), efforts: vec![], default_effort: None }] }];
        let engine = EngineStatus { models: vec![EngineModel { id: "qwen".into(), label: "Qwen".into(), ..Default::default() }], model_id: "qwen".into(), ..Default::default() };
        let shape = providers(&ApiProviders::default(), &engine, &t3, &(BACKGROUND_DEFAULT.0.to_string(), BACKGROUND_DEFAULT.1.to_string()));
        let ids: Vec<&str> = shape.iter().map(|p| p.id.as_str()).collect();
        if crate::RELAY_ONLY {
            assert_eq!(ids, ["t3:codex"], "no engine, no Anthropic API");
            assert!(Scope::Task(BackgroundTask::Suggestions).t3(), "every picker offers T3's instances");
        } else {
            assert!(ids.contains(&LOCAL_ENGINE) && ids.contains(&"t3:codex") && ids.contains(&BACKGROUND_DEFAULT.0), "{ids:?}");
        }
    }
}
