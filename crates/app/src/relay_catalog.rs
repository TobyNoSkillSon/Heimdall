//! What Agent ▸ Model ▸ Claude Code subscription offers, from T3's live catalog (`orchestrator_capabilities`): the Claude models
//! the relay can run and the Claude accounts (T3 provider instances) it can run on. The menu draws them
//! (`UiUpdate::RelayModels`, `UiUpdate::RelayAccounts`) and the `settings` tool offers and checks the same lists
//! (`settings_tool::View::relay_models`, `relay_accounts`), so the tool never offers what the menu does not.
//!
//! Fetched when the supervisor connects to T3 and each time the menu opens (`UiAction::RefreshApiCatalog`).
use std::sync::{Arc, Mutex};

/// Per-model effort option metadata from T3's live catalog for Main Agent (`RelayCatalog`).
#[derive(Clone, Debug, PartialEq, Eq)]
struct KnownEffort {
    instance: String,
    model: String,
    option: Option<String>,
    efforts: Vec<String>,
    default_effort: Option<String>,
}

#[cfg(not(test))]
static KNOWN_EFFORTS: std::sync::RwLock<Option<Vec<KnownEffort>>> = std::sync::RwLock::new(None);
#[cfg(not(test))]
fn known_efforts() -> Option<Vec<KnownEffort>> { KNOWN_EFFORTS.read().unwrap().clone() }
#[cfg(not(test))]
fn set_known_efforts(rows: Vec<KnownEffort>) { *KNOWN_EFFORTS.write().unwrap() = Some(rows); }

#[cfg(test)]
thread_local! { static KNOWN_EFFORTS: std::cell::RefCell<Option<Vec<KnownEffort>>> = const { std::cell::RefCell::new(None) }; }
#[cfg(test)]
fn known_efforts() -> Option<Vec<KnownEffort>> { KNOWN_EFFORTS.with(|k| k.borrow().clone()) }
#[cfg(test)]
fn set_known_efforts(rows: Vec<KnownEffort>) { KNOWN_EFFORTS.with(|k| *k.borrow_mut() = Some(rows)); }

#[cfg(not(test))]
static RELAY_EFFORTS: std::sync::RwLock<Vec<crate::background_model::BackgroundEffort>> = std::sync::RwLock::new(Vec::new());
#[cfg(not(test))]
pub fn publish_efforts(efforts: &[crate::background_model::BackgroundEffort]) { *RELAY_EFFORTS.write().unwrap() = efforts.to_vec(); }
#[cfg(not(test))]
fn relay_efforts() -> Vec<crate::background_model::BackgroundEffort> { RELAY_EFFORTS.read().unwrap().clone() }

#[cfg(test)]
thread_local! { static RELAY_EFFORTS: std::cell::RefCell<Vec<crate::background_model::BackgroundEffort>> = const { std::cell::RefCell::new(Vec::new()) }; }
#[cfg(test)]
pub fn publish_efforts(efforts: &[crate::background_model::BackgroundEffort]) { RELAY_EFFORTS.with(|e| *e.borrow_mut() = efforts.to_vec()); }
#[cfg(test)]
fn relay_efforts() -> Vec<crate::background_model::BackgroundEffort> { RELAY_EFFORTS.with(|e| e.borrow().clone()) }

/// Extracts `(option_id, efforts, default_effort)` for `(instance, model_id)` from T3's `orchestrator_capabilities`.
pub(crate) fn model_effort_spec(catalog: &serde_json::Value, instance: &str, model_id: &str) -> (Option<String>, Vec<String>, Option<String>) {
    let model = catalog["providers"].as_array().into_iter().flatten()
        .find(|p| p["providerInstanceId"].as_str() == Some(instance))
        .and_then(|p| p["models"].as_array())
        .into_iter().flatten()
        .find(|m| m["id"].as_str() == Some(model_id));
    let option = model.and_then(|m| m["options"].as_array()).and_then(|opts| t3::text::effort_option(opts));
    let choices = option.map(t3::text::option_choices).unwrap_or_default();
    let efforts: Vec<String> = choices.iter()
        .filter_map(|(v, _)| v.as_str().filter(|s| *s != "t3:default").map(str::to_owned))
        .collect();
    let default_effort = choices.iter().find(|(_, d)| *d)
        .and_then(|(v, _)| v.as_str().filter(|s| *s != "t3:default").map(str::to_owned));
    let option_id = (!efforts.is_empty()).then(|| option.and_then(|o| o["id"].as_str()).map(str::to_owned)).flatten();
    (option_id, efforts, default_effort)
}

/// The Main Agent thinking level Toby chose for `(instance, model)`, if any.
pub fn effort_for(instance: &str, model: &str) -> Option<String> {
    relay_efforts().into_iter()
        .find(|e| ui::t3_instance(&e.provider).unwrap_or(e.provider.as_str()) == instance && e.id == model && !e.level.is_empty())
        .map(|e| e.level)
}

/// Builds the T3 `modelSelection` payload for a Main Agent relay thread (`t3_thread_launch` / `t3_thread_configure`).
/// Includes `options: { <effort_option_id>: <level> }` when Toby selected an effort for `(instance, model)` and the
/// model supports it (including OpenCode's `"variant"`, Antigravity's `"thought_level"`, Codex's `"reasoningEffort"`,
/// and Claude's `"effort"`). Omits `options` when no effort is chosen so T3 uses its default.
pub fn model_selection(instance: &str, model: &str) -> serde_json::Value {
    let mut s = serde_json::json!({"instanceId": instance, "model": model});
    let Some(level) = effort_for(instance, model) else { return s };
    if let Some(list) = known_efforts() {
        if let Some(k) = list.into_iter().find(|k| k.instance == instance && k.model == model) {
            let Some(option) = k.option else { return s };
            let chosen = if k.efforts.is_empty() {
                Some(level)
            } else {
                k.efforts.iter().find(|e| **e == level)
                    .or_else(|| k.efforts.iter().find(|e| e.eq_ignore_ascii_case(&level)))
                    .cloned()
                    .or(k.default_effort)
            };
            if let Some(v) = chosen {
                s["options"] = serde_json::json!({ option: v });
            }
            return s;
        }
    }
    // Cold start before T3's catalog arrives: infer the harness's effort option id safely.
    let lower = instance.to_ascii_lowercase();
    let option = if lower.contains("antigravity") {
        Some("thought_level")
    } else if lower.contains("codex") || lower == "muse" {
        Some("reasoningEffort")
    } else if lower.contains("opencode") {
        Some("variant")
    } else if lower.contains("claude") {
        Some("effort")
    } else {
        None
    };
    if let Some(opt) = option {
        s["options"] = serde_json::json!({ opt: level });
    }
    s
}

/// Records every `(instance, model)` effort spec from `catalog` for `model_selection`.
fn record_known_efforts(catalog: &serde_json::Value) {
    let mut rows = Vec::new();
    for p in catalog["providers"].as_array().into_iter().flatten() {
        let Some(instance) = p["providerInstanceId"].as_str() else { continue };
        for m in p["models"].as_array().into_iter().flatten() {
            let Some(id) = m["id"].as_str().filter(|id| !id.trim().is_empty()) else { continue };
            let option = m["options"].as_array().and_then(|opts| t3::text::effort_option(opts));
            let choices = option.map(t3::text::option_choices).unwrap_or_default();
            let efforts: Vec<String> = choices.iter()
                .filter_map(|(v, _)| v.as_str().filter(|s| *s != "t3:default").map(str::to_owned))
                .collect();
            let default_effort = choices.iter().find(|(_, d)| *d)
                .and_then(|(v, _)| v.as_str().filter(|s| *s != "t3:default").map(str::to_owned));
            let option_id = (!efforts.is_empty()).then(|| option.and_then(|o| o["id"].as_str()).map(str::to_owned)).flatten();
            rows.push(KnownEffort { instance: instance.to_owned(), model: id.to_owned(), option: option_id, efforts, default_effort });
        }
    }
    set_known_efforts(rows);
}

#[derive(Default)]
pub struct RelayCatalog {
    next_request: std::sync::atomic::AtomicU64,
    published: Mutex<u64>,
    lists: Mutex<(Vec<ui::RelayModel>, Vec<ui::RelayAccount>)>,
    /// ---- t3native ---- each account's model ids (Heimdall T3 lists every T3 agent, not only Claude).
    owners: Mutex<Vec<(String, Vec<String>)>>,
    /// The app's T3 client and the runtime that calls it (set by the supervisor once it runs).
    source: Mutex<Option<(Arc<t3::Client>, tokio::runtime::Handle)>>,
    /// ---- public-t3 ---- T3 answered at least once (an empty list then means no agent account, not "not yet").
    answered: std::sync::atomic::AtomicBool,
    /// ---- public-t3 ---- The agents T3 lists that cannot run now (not signed in, disabled), by their names.
    unusable: Mutex<Vec<String>>,
}

/// ---- public-t3 ---- Whether Heimdall's MCP entry can be written for the harness of T3's `instance` (an agent without
/// one, Cursor or OpenCode, would run the relay without Heimdall's tools).
pub(crate) fn supported(instance: &str) -> bool {
    heimdall_emergency::driver::adapter(instance).is_some()
}

/// ---- public-t3 ---- The agents Heimdall supports (`supported`) that T3's catalog lists and the relay cannot run on:
/// their names (`displayName`, else the instance id), each once, in T3's order.
pub(crate) fn unusable_agents(catalog: &serde_json::Value, accounts: &[ui::RelayAccount]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for p in catalog["providers"].as_array().into_iter().flatten() {
        let Some(id) = p["providerInstanceId"].as_str() else { continue };
        if !supported(id) || accounts.iter().any(|a| a.id == id) { continue; }
        let name = p["displayName"].as_str().filter(|n| !n.is_empty()).unwrap_or(id).to_owned();
        if !out.contains(&name) { out.push(name); }
    }
    out
}

impl RelayCatalog {
    /// What the menu lists now: (models, accounts). Empty until T3 answered once.
    pub(crate) fn setup_checkpoint(&self) -> u64 {
        self.next_request.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(crate) fn answered_after(&self, checkpoint:u64) -> bool {
        *self.published.lock().unwrap() > checkpoint
    }

    pub(crate) fn setup_source(&self) -> Option<(Arc<t3::Client>, tokio::runtime::Handle)> {
        self.source.lock().unwrap().clone()
    }

    pub(crate) fn setup_routes(&self) -> Vec<(String,String,String)> {
        let (models,accounts) = self.lists();
        let owners = self.owners.lock().unwrap();
        let mut routes = vec![];
        for account in accounts.into_iter().filter(|a| supported(&a.id)) {
            let Some((_, ids)) = owners.iter().find(|(id,_)| id == &account.id) else { continue };
            for model in &models {
                if ids.contains(&model.id) {
                    routes.push((account.id.clone(),model.id.clone(),format!("{} · {}",account.name,model.name)));
                }
            }
        }
        routes
    }

    pub fn lists(&self) -> (Vec<ui::RelayModel>, Vec<ui::RelayAccount>) {
        self.lists.lock().unwrap().clone()
    }
    /// T3's catalog read into the menu's lists; `send` tells the menu.
    pub fn take(&self, catalog: &serde_json::Value, send: impl Fn(ui::UiUpdate)) {
        let (models, accounts) = if crate::edition::RELAY_ONLY {
            // ---- t3native ---- Agent and Model: every T3 agent account that can run, and every model they offer.
            let routes = agent::emergency::relay_routes(catalog);
            let mut models: Vec<ui::RelayModel> = vec![];
            for (_, _, list) in &routes {
                for (id, name) in list { if !models.iter().any(|m| &m.id == id) { models.push(ui::RelayModel { id: id.clone(), name: name.clone() }); } }
            }
            *self.owners.lock().unwrap() = routes.iter().map(|(id, _, list)| (id.clone(), list.iter().map(|m| m.0.clone()).collect())).collect();
            (models, routes.into_iter().map(|(id, name, _)| ui::RelayAccount { id, name }).collect::<Vec<_>>())
        } else {
            (agent::emergency::relay_models(catalog).into_iter().map(|(id, name)| ui::RelayModel { id, name }).collect::<Vec<_>>(),
             agent::emergency::relay_accounts(catalog).into_iter().map(|(id, name)| ui::RelayAccount { id, name }).collect::<Vec<_>>())
        };
        *self.lists.lock().unwrap() = (models.clone(), accounts.clone());
        // ---- public-t3 ---- what Connect T3 Code needs to say "no agent account" (read only in the public edition).
        *self.unusable.lock().unwrap() = unusable_agents(catalog, &accounts);
        self.answered.store(true, std::sync::atomic::Ordering::Release);
        record_known_efforts(catalog);
        send(ui::UiUpdate::RelayModels(models));
        send(ui::UiUpdate::RelayAccounts(accounts));
        if crate::edition::RELAY_ONLY {
            let rows = crate::background_call::t3::publish_catalog(catalog);
            let mut relay = rows.clone();
            let now = agent::now_ms();
            let routes = agent::emergency::relay_routes(catalog);
            for row in &mut relay {
                row.models.clear();
                if !crate::background_call::t3::selectable(&row.instance, now) { continue; }
                if let Some((_, _, models)) = routes.iter().find(|(id, _, _)| id == &row.instance) {
                    row.models = models.iter().map(|(id, name)| {
                        let (_, efforts, default_effort) = model_effort_spec(catalog, &row.instance, id);
                        ui::T3Model { id: id.clone(), name: name.clone(), efforts, default_effort }
                    }).collect();
                }
            }
            send(ui::UiUpdate::RelayInstances(relay));
            send(ui::UiUpdate::T3Instances(rows));
        }
    }
    // ---- t3native ----
    /// The account a picked model needs (Heimdall T3): `account` when it offers `model` (or nothing is known), else
    /// Automatic when a Claude account offers it (relay mode's own order starts with Claude), else the first account
    /// that offers it.
    pub fn account_for(&self, model: &str, account: Option<&str>) -> Option<String> {
        // Never silently move a restricted pick to an account offering the same ID.
        if agent::routing::promo_only(account.unwrap_or_default(), model) {
            return account.map(String::from);
        }
        let owners = self.owners.lock().unwrap();
        let offers = |id: &str| owners.iter().any(|(a, m)| a == id && m.iter().any(|x| x == model));
        match account {
            Some(a) if offers(a) || owners.is_empty() => Some(a.to_owned()),
            None if owners.is_empty() || owners.iter().any(|(a, m)| a.to_ascii_lowercase().starts_with("claude") && m.iter().any(|x| x == model)) => None,
            _ => owners.iter().find(|(_, m)| m.iter().any(|x| x == model)).map(|(a, _)| a.clone()).or_else(|| account.map(str::to_owned)),
        }
    }
    /// Whether `account` offers `model` (true when nothing is known).
    pub fn offers(&self, account: &str, model: &str) -> bool {
        let owners = self.owners.lock().unwrap();
        owners.is_empty() || owners.iter().any(|(a, m)| a == account && m.iter().any(|x| x == model))
    }
    pub fn connect(&self, client: Arc<t3::Client>, runtime: tokio::runtime::Handle) {
        *self.source.lock().unwrap() = Some((client, runtime));
    }
    /// ---- t3native ---- Connected with `make`'s client when nothing connected it yet: Heimdall T3's Setup asks T3 at
    /// Connect T3 Code, which comes before Permissions starts the agent runtime that connects it (integration review
    /// 21 Nov, F10: T3's answer was never asked for, so Continue waited for good). The supervisor's connection replaces
    /// it later. Whether `make` ran.
    pub fn connect_if_unset(&self, make: impl FnOnce() -> Option<(Arc<t3::Client>, tokio::runtime::Handle)>) -> bool {
        let mut source = self.source.lock().unwrap();
        if source.is_some() { return false; }
        *source = make();
        true
    }
    // A selector open and the post-reload probe can finish out of order.
    // Order successful answers only: a failed reload must not discard a good list.
    fn publish(&self, request: u64, catalog: &serde_json::Value, send: impl Fn(ui::UiUpdate)) {
        let mut published = self.published.lock().unwrap();
        if request <= *published { return; }
        *published = request;
        self.take(catalog, send);
    }
    /// Asks T3 again in the background; nothing happens before the supervisor connected.
    pub fn refresh(self: &Arc<Self>, send: impl Fn(ui::UiUpdate) + Send + 'static) {
        let Some((client, runtime)) = self.source.lock().unwrap().clone() else { return };
        let request = self.next_request.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let me = self.clone();
        runtime.spawn(async move {
            match crate::custom_opencode::capabilities(&client).await {
                Ok(catalog) => me.publish(request, &catalog, send),
                Err(e) => eprintln!("relay: T3's catalog unavailable: {e:#}"),
            }
        });
    }
    /// ---- public-t3 ---- T3 answered at least once since start.
    pub fn answered(&self) -> bool {
        self.answered.load(std::sync::atomic::Ordering::Acquire)
    }
    /// ---- public-t3 ---- The agents T3 lists that cannot run now, by name (empty: none listed).
    pub fn unusable(&self) -> Vec<String> {
        self.unusable.lock().unwrap().clone()
    }
    /// Whether the supervisor connected it to T3 (never in a lab run, `McpActions::lab`).
    #[cfg(test)]
    pub fn connected(&self) -> bool {
        self.source.lock().unwrap().is_some()
    }
    #[cfg(test)]
    pub fn set(&self, models: Vec<ui::RelayModel>, accounts: Vec<ui::RelayAccount>) {
        *self.lists.lock().unwrap() = (models, accounts);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// ---- public-t3 ---- The agents T3 lists that the relay cannot run on, by name, each once.
    #[test]
    fn public_t3_unusable_agents_are_the_listed_ones_without_an_account() {
        let catalog = serde_json::json!({"providers": [
            {"providerInstanceId": "claudeAgent", "displayName": "Claude", "models": []},
            {"providerInstanceId": "codex", "displayName": "Codex", "models": [{"id": "gpt"}]},
            {"providerInstanceId": "cursor", "models": []},
            {"providerInstanceId": "grok", "models": []},
            {"providerInstanceId": "claudeAgent_2", "displayName": "Claude", "models": []}]});
        let accounts = vec![ui::RelayAccount { id: "codex".into(), name: "Codex".into() }];
        assert_eq!(unusable_agents(&catalog, &accounts), ["Claude", "grok"], "never Cursor: Heimdall has no MCP entry for it");
        let c = RelayCatalog::default();
        assert!(!c.answered(), "not answered before T3's first catalog");
        c.take(&serde_json::json!({"providers": []}), |_| {});
        assert!(c.answered() && c.lists().1.is_empty(), "answered with no account is not the same as not answered");
    }
    #[test]
    fn setup_connects_the_catalog_only_while_nothing_else_did() {
        // Integration review 21 Nov (F10).
        let c = RelayCatalog::default();
        assert!(c.connect_if_unset(|| None), "asked while unconnected");
        assert!(!c.connected(), "a client that could not be made connects nothing");
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let dir = tempfile::tempdir().unwrap();
        struct None_;
        impl t3::CredentialStore for None_ {
            fn load(&self) -> anyhow::Result<Option<t3::client::Credential>> { Ok(None) }
            fn save(&self, _: &t3::client::Credential) -> anyhow::Result<()> { anyhow::bail!("read-only") }
        }
        let client = Arc::new(t3::Client::new(dir.path().join("runtime.json"), Arc::new(None_)).unwrap());
        assert!(c.connect_if_unset(|| Some((client.clone(), rt.handle().clone()))));
        assert!(c.connected());
        let mut asked = false;
        assert!(!c.connect_if_unset(|| { asked = true; None }));
        assert!(!asked && c.connected(), "a connected catalog is left as it is");
    }
    // ---- t3native ----
    #[test]
    fn slow_pre_reload_list_cannot_erase_a_new_model() {
        let c = RelayCatalog::default();
        let data = |id: &str| serde_json::json!({"providers":[
            {"providerInstanceId":"claudeAgent","driverKind":"claudeAgent","displayName":"Claude","models":[{"id":id,"label":id}],"constraints":[]}
        ]});
        c.publish(2, &data("new"), |_| {});
        c.publish(1, &data("old"), |_| panic!("old menu update emitted"));
        assert_eq!(c.lists().0[0].id, "new");
        c.publish(3, &data("next"), |_| {});
        assert_eq!(c.lists().0[0].id, "next");
    }
    #[test]
    fn a_picked_model_brings_the_account_that_offers_it() {
        let c = RelayCatalog::default();
        c.take(&serde_json::json!({"providers":[
            {"providerInstanceId":"claudeAgent","driverKind":"claudeAgent","displayName":"Claude","models":[{"id":"claude-opus-5-5","label":"Claude Opus 5.5"}],"constraints":[]},
            {"providerInstanceId":"codex","driverKind":"codex","displayName":"Codex","models":[{"id":"gpt-6.2-sol"}],"constraints":[]}
        ]}), |_| {});
        if crate::edition::RELAY_ONLY {
            assert_eq!(c.lists().1.len(), 2, "every T3 agent account");
            assert_eq!(c.account_for("gpt-6.2-sol", Some("opencode_ultra")), Some("opencode_ultra".into()));
            assert_eq!(c.account_for("gpt-6.2-sol", None), Some("codex".into()));
            assert_eq!(c.account_for("claude-opus-5-5", None), None, "Automatic starts with Claude");
            assert_eq!(c.account_for("claude-opus-5-5", Some("codex")), Some("claudeAgent".into()), "the account that offers it");
            assert_eq!(c.account_for("gpt-6.2-sol", Some("codex")), Some("codex".into()));
            assert!(!c.offers("codex", "claude-opus-5-5") && c.offers("claudeAgent", "claude-opus-5-5"));
        } else {
            assert_eq!(c.lists().1.len(), 1, "the personal edition lists Claude accounts only");
        }
    }
    /// ---- t3native ---- Toby, 21 Nov 17:22 ("I would really like to test Neon as an orchestrator"): every provider T3
    /// lists that can run a full-access thread is offered, from T3's own list (Antigravity with its thought level among
    /// them); a disabled or read-only one is not; picking Gemini 4 Neon brings Antigravity's account.
    #[test]
    fn every_provider_t3_lists_is_offered_antigravity_too() {
        let c = RelayCatalog::default();
        let sent = std::cell::RefCell::new(vec![]);
        c.take(&serde_json::json!({"providers":[
            {"providerInstanceId":"claudeAgent","driverKind":"claudeAgent","displayName":"Claude","models":[{"id":"claude-opus-5-5","label":"Claude Opus 5.5"}],"constraints":[]},
            {"providerInstanceId":"antigravity","driverKind":"antigravity","displayName":"Antigravity","runtimeModes":["full-access","approval-required"],
             "models":[{"id":"gemini-4-neon","label":"Gemini 4 Neon","options":[{"id":"thought_level","type":"select","options":[{"id":"low"},{"id":"high","isDefault":true}]}]}],"constraints":[]},
            {"providerInstanceId":"kiro","driverKind":"kiro","displayName":"Kiro","models":[{"id":"k1"}],"constraints":["disabled in settings"]},
            {"providerInstanceId":"muse","driverKind":"muse","displayName":"Muse","models":[{"id":"m1"}],"runtimeModes":["approval-required"],"constraints":[]}
        ]}), |u| sent.borrow_mut().push(u));
        if !crate::edition::RELAY_ONLY { return; }
        let (models, accounts) = c.lists();
        assert_eq!(accounts.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), ["claudeAgent", "antigravity"]);
        assert!(models.iter().any(|m| m.id == "gemini-4-neon" && m.name == "Gemini 4 Neon"));
        assert_eq!(c.account_for("gemini-4-neon", None), Some("antigravity".into()));
        assert!(c.offers("antigravity", "gemini-4-neon") && !c.offers("claudeAgent", "gemini-4-neon"));
        let sent = sent.borrow();
        assert!(matches!(&sent[..], [ui::UiUpdate::RelayModels(_), ui::UiUpdate::RelayAccounts(_),
            ui::UiUpdate::RelayInstances(_), ui::UiUpdate::T3Instances(_)]));
        let ui::UiUpdate::RelayInstances(relay) = &sent[2] else { unreachable!() };
        let ui::UiUpdate::T3Instances(bg) = &sent[3] else { unreachable!() };
        assert!(relay.iter().find(|r| r.instance=="muse").unwrap().models.is_empty());
        assert_eq!(bg.iter().find(|r| r.instance=="muse").unwrap().models[0].id, "m1");
        assert!(relay.iter().any(|r| r.instance=="antigravity" && r.models[0].id=="gemini-4-neon"
            && r.models[0].efforts == ["low", "high"] && r.models[0].default_effort.as_deref() == Some("high")));
    }

    #[test]
    fn relay_catalog_populates_efforts_including_opencode_variant_and_builds_model_selection() {
        let c = RelayCatalog::default();
        let sent = std::cell::RefCell::new(vec![]);
        let catalog = serde_json::json!({"providers":[
            {"providerInstanceId":"claudeAgent","driverKind":"claudeAgent","displayName":"Claude","runtimeModes":["full-access"],
             "models":[{"id":"claude-opus-5-5","label":"Claude Opus 5.5","options":[{"id":"effort","values":["low","medium","high","max"],"default":"medium"}]}]},
            {"providerInstanceId":"codex","driverKind":"codex","displayName":"Codex","runtimeModes":["full-access"],
             "models":[{"id":"gpt-6.3-astra","label":"GPT-6.3 Astra","options":[{"id":"reasoningEffort","values":["low","medium","high","xhigh"],"default":"medium"}]}]},
            {"providerInstanceId":"antigravity","driverKind":"antigravity","displayName":"Antigravity","runtimeModes":["full-access"],
             "models":[{"id":"gemini-4-neon","label":"Gemini 4 Neon","options":[{"id":"thought_level","type":"select","options":[{"id":"low"},{"id":"high","isDefault":true}]}]}]},
            {"providerInstanceId":"opencode_ultra","driverKind":"opencode","displayName":"OpenCode Ultra","runtimeModes":["full-access"],
             "models":[{"id":"google-ai-plan/gemini-4-neon","label":"Gemini 4 Neon","options":[{"id":"variant","values":["t3:default","low","medium","high","xhigh"],"default":"t3:default"}]}]},
            {"providerInstanceId":"opencode","driverKind":"opencode","displayName":"OpenCode","runtimeModes":["full-access"],
             "models":[
                {"id":"splash-mistral5/mistral5-nano","label":"Mistral 5 Nano","options":[{"id":"variant","values":["low","high"]}]},
                {"id":"heimdall-custom/default-only","label":"Default Only","options":[{"id":"variant","values":["t3:default"],"default":"t3:default"}]},
                {"id":"heimdall-custom/mixed","label":"Mixed","options":[{"id":"variant","values":["t3:default","Deep.Think"],"default":"t3:default"}]},
                {"id":"heimdall-custom/plain","label":"Plain","options":[]}
             ]}
        ]});
        c.take(&catalog, |u| sent.borrow_mut().push(u));
        if crate::edition::RELAY_ONLY {
            let sent = sent.borrow();
            let ui::UiUpdate::RelayInstances(relay) = &sent[2] else { panic!("expected RelayInstances") };
            let ultra = relay.iter().find(|r| r.instance == "opencode_ultra").unwrap();
            assert_eq!(ultra.models[0].efforts, ["low", "medium", "high", "xhigh"]);
            assert_eq!(ultra.models[0].default_effort, None, "t3:default sentinel maps to None so picker shows Default");
            let oc = relay.iter().find(|r| r.instance == "opencode").unwrap();
            let nano = oc.models.iter().find(|m| m.id == "splash-mistral5/mistral5-nano").unwrap();
            assert_eq!(nano.efforts, ["low", "high"]);
            assert_eq!(nano.default_effort, None);
            let ag = relay.iter().find(|r| r.instance == "antigravity").unwrap();
            assert_eq!(ag.models[0].efforts, ["low", "high"]);
            assert_eq!(ag.models[0].default_effort.as_deref(), Some("high"));
        }
        // Without any selected effort, model_selection omits options (T3 default).
        publish_efforts(&[]);
        assert_eq!(model_selection("opencode_ultra", "google-ai-plan/gemini-4-neon"),
            serde_json::json!({"instanceId": "opencode_ultra", "model": "google-ai-plan/gemini-4-neon"}));
        // With selected efforts, each harness gets its exact option id (including "variant").
        publish_efforts(&[
            crate::background_model::BackgroundEffort { provider: "t3:opencode_ultra".into(), id: "google-ai-plan/gemini-4-neon".into(), level: "high".into() },
            crate::background_model::BackgroundEffort { provider: "t3:opencode".into(), id: "splash-mistral5/mistral5-nano".into(), level: "low".into() },
            crate::background_model::BackgroundEffort { provider: "t3:opencode".into(), id: "heimdall-custom/default-only".into(), level: "high".into() },
            crate::background_model::BackgroundEffort { provider: "t3:opencode".into(), id: "heimdall-custom/mixed".into(), level: "Deep.Think".into() },
            crate::background_model::BackgroundEffort { provider: "t3:opencode".into(), id: "heimdall-custom/plain".into(), level: "high".into() },
            crate::background_model::BackgroundEffort { provider: "t3:antigravity".into(), id: "gemini-4-neon".into(), level: "low".into() },
            crate::background_model::BackgroundEffort { provider: "t3:codex".into(), id: "gpt-6.3-astra".into(), level: "xhigh".into() },
            crate::background_model::BackgroundEffort { provider: "t3:claudeAgent".into(), id: "claude-opus-5-5".into(), level: "max".into() },
        ]);
        assert_eq!(model_selection("opencode_ultra", "google-ai-plan/gemini-4-neon"),
            serde_json::json!({"instanceId": "opencode_ultra", "model": "google-ai-plan/gemini-4-neon", "options": {"variant": "high"}}));
        assert_eq!(model_selection("opencode", "splash-mistral5/mistral5-nano"),
            serde_json::json!({"instanceId": "opencode", "model": "splash-mistral5/mistral5-nano", "options": {"variant": "low"}}));
        assert_eq!(model_selection("opencode", "heimdall-custom/default-only"),
            serde_json::json!({"instanceId": "opencode", "model": "heimdall-custom/default-only"}),
            "t3:default-only models never send unsupported variant overrides");
        assert_eq!(model_selection("opencode", "heimdall-custom/mixed"),
            serde_json::json!({"instanceId": "opencode", "model": "heimdall-custom/mixed", "options": {"variant": "Deep.Think"}}),
            "mixed-case and dotted provider variant ids are preserved");
        assert_eq!(model_selection("opencode", "heimdall-custom/plain"),
            serde_json::json!({"instanceId": "opencode", "model": "heimdall-custom/plain"}),
            "models with no effort option never receive options");
        assert_eq!(model_selection("antigravity", "gemini-4-neon"),
            serde_json::json!({"instanceId": "antigravity", "model": "gemini-4-neon", "options": {"thought_level": "low"}}));
        assert_eq!(model_selection("codex", "gpt-6.3-astra"),
            serde_json::json!({"instanceId": "codex", "model": "gpt-6.3-astra", "options": {"reasoningEffort": "xhigh"}}));
        assert_eq!(model_selection("claudeAgent", "claude-opus-5-5"),
            serde_json::json!({"instanceId": "claudeAgent", "model": "claude-opus-5-5", "options": {"effort": "max"}}));
    }
}

#[cfg(all(test,feature="relay-only"))]
#[test]
fn setup_pairs_only_owned_models_and_waits_for_a_new_answer() {
    let c = RelayCatalog::default();
    let fixture = serde_json::json!({"providers":[
        {"providerInstanceId":"codex","models":[{"id":"a"}]},
        {"providerInstanceId":"claudeAgent","models":[{"id":"b"}]},
        {"providerInstanceId":"opencode_ultra","models":[{"id":"google-ai-plan/gemini-4-neon"}]},
        {"providerInstanceId":"opencode","models":[{"id":"google-ai-plan/anything"},{"id":"local"}]},
        {"providerInstanceId":"grok","canRunChildTask":false,"models":[{"id":"x"}]}
    ]});
    c.publish(1,&fixture, |_|{});
    let routes=c.setup_routes();
    assert_eq!(routes.iter().map(|(a,m,_)|(a.as_str(),m.as_str())).collect::<Vec<_>>(),
        [("codex","a"),("claudeAgent","b"),("opencode_ultra","google-ai-plan/gemini-4-neon"),("opencode","google-ai-plan/anything"),("opencode","local")]);
    assert!(!c.answered_after(1));
    c.publish(2,&fixture, |_|{});
    assert!(c.answered_after(1));
}
