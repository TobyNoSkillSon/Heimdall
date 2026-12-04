//! What Agent ▸ Model ▸ Claude Code subscription offers, from T3's live catalog (`orchestrator_capabilities`): the Claude models
//! the relay can run and the Claude accounts (T3 provider instances) it can run on. The menu draws them
//! (`UiUpdate::RelayModels`, `UiUpdate::RelayAccounts`) and the `settings` tool offers and checks the same lists
//! (`settings_tool::View::relay_models`, `relay_accounts`), so the tool never offers what the menu does not.
//!
//! Fetched when the supervisor connects to T3 and each time the menu opens (`UiAction::RefreshApiCatalog`).
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub struct RelayCatalog {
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
    let n = instance.to_ascii_lowercase();
    heimdall_emergency::harness::MCP_HARNESSES.iter().any(|(id, _)| n.contains(id))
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
        send(ui::UiUpdate::RelayModels(models));
        send(ui::UiUpdate::RelayAccounts(accounts));
    }
    // ---- t3native ----
    /// The account a picked model needs (Heimdall T3): `account` when it offers `model` (or nothing is known), else
    /// Automatic when a Claude account offers it (relay mode's own order starts with Claude), else the first account
    /// that offers it.
    pub fn account_for(&self, model: &str, account: Option<&str>) -> Option<String> {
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
    /// Asks T3 again in the background; nothing happens before the supervisor connected.
    pub fn refresh(self: &Arc<Self>, send: impl Fn(ui::UiUpdate) + Send + 'static) {
        let Some((client, runtime)) = self.source.lock().unwrap().clone() else { return };
        let me = self.clone();
        runtime.spawn(async move {
            match client.call("orchestrator_capabilities", serde_json::json!({})).await {
                Ok(catalog) => me.take(&catalog, send),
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
    fn a_picked_model_brings_the_account_that_offers_it() {
        let c = RelayCatalog::default();
        c.take(&serde_json::json!({"providers":[
            {"providerInstanceId":"claudeAgent","driverKind":"claudeAgent","displayName":"Claude","models":[{"id":"claude-opus-5-5","label":"Claude Opus 5.5"}],"constraints":[]},
            {"providerInstanceId":"codex","driverKind":"codex","displayName":"Codex","models":[{"id":"gpt-6.2-sol"}],"constraints":[]}
        ]}), |_| {});
        if crate::edition::RELAY_ONLY {
            assert_eq!(c.lists().1.len(), 2, "every T3 agent account");
            assert_eq!(c.account_for("gpt-6.2-sol", None), Some("codex".into()));
            assert_eq!(c.account_for("claude-opus-5-5", None), None, "Automatic starts with Claude");
            assert_eq!(c.account_for("claude-opus-5-5", Some("codex")), Some("claudeAgent".into()), "the account that offers it");
            assert_eq!(c.account_for("gpt-6.2-sol", Some("codex")), Some("codex".into()));
            assert!(!c.offers("codex", "claude-opus-5-5") && c.offers("claudeAgent", "claude-opus-5-5"));
        } else {
            assert_eq!(c.lists().1.len(), 1, "the personal edition lists Claude accounts only");
        }
    }
    /// ---- t3native ---- ("I would really like to test Neon as an orchestrator"): every provider T3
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
        assert_eq!(sent.borrow().len(), 2, "the menu hears both lists");
    }
}
