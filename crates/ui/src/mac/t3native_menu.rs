//! ---- t3native ---- Heimdall T3's Agent and Model (and the relay-only public edition's): the agent's own picker,
//! the same component as Background Tasks ▸ Model (`background_picker`, `Scope::Agent`; Toby, 4 Dec 09:41: "the
//! background tasks menu is a lot better than the menu for the main agent… in the main agent I can only choose the
//! [one thing], that's stupid"). Each T3 harness account is a provider row with its mark, opening in place to its
//! models; a Custom endpoint's models are their own group; Automatic comes first. A pick sends the relay's account and
//! model together (`SelectRelayRoute`), after confirmation. No engine, Add Provider, thinking or
//! context rows: the agent is always a T3 Code relay thread.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::sel;
use objc2_app_kit::{NSMenu, NSMenuItem};
use objc2_foundation::MainThreadMarker;

use super::util::*;
use super::State;
use crate::model::{RelayAccount, RelayModel, Settings};

/// The caption's place when no account is chosen (Automatic): T3 Code picks it.
pub(crate) const AUTOMATIC_PLACE: &str = "T3 Code";
/// The one row while T3 Code has listed nothing (not connected, or its list not here yet).
pub(crate) const NOTHING_YET: &str = "No T3 models yet";
/// ---- pub1204 custom ---- The Custom provider's row, shared with Background Tasks' pickers (`background_picker`).
pub(crate) use super::background_picker::{CUSTOM_PROVIDER_ID, CUSTOM_ROW};

/// What the agent runs, as the Agent caption and the row's value say it: the chosen T3 model (else T3's first) and the
/// chosen account (Automatic: "T3 Code"): "Claude Opus 5.5 · Claude code 2". Never an engine or provider.
pub(crate) fn caption(settings: &Settings, models: &[RelayModel], accounts: &[RelayAccount]) -> String {
    let chosen = settings.agent_relay_model.as_deref();
    let model = chosen.and_then(|id| models.iter().find(|m| m.id == id)).or_else(|| if chosen.is_none() { models.first() } else { None }).map(|m| m.name.clone())
        .or_else(|| chosen.map(str::to_owned));
    let place = settings.agent_relay_account.as_deref().map(|id| accounts.iter().find(|a| a.id == id).map_or_else(|| id.to_owned(), |a| a.name.clone()))
        .unwrap_or_else(|| AUTOMATIC_PLACE.to_owned());
    match model { Some(name) => format!("{name} \u{b7} {place}"), None => place }
}

/// A model's mark by its family: Claude's for Claude models, OpenAI's for GPT and Codex models, xAI's for Grok,
/// Gemini's for Gemini; none otherwise.
#[cfg(test)]
pub(crate) fn model_mark(name: &str) -> Option<&'static str> {
    let n = name.to_lowercase();
    if n.starts_with("muse") || n.contains("glimmer") { Some("muse") }
    else if n.starts_with("claude") { Some("anthropic") }
    else if n.starts_with("gpt") || n.contains("codex") { Some("openai") }
    else if n.starts_with("grok") { Some("grok") }
    else if n.starts_with("gemini") { Some("gemini") }
    else { None }
}

/// An account's mark by its T3 driver (the instance id's prefix, "claudeAgent_…", "codex…", "grok", "antigravity");
/// none for Automatic.
#[cfg(test)]
pub(crate) fn account_mark(id: Option<&str>) -> Option<&'static str> {
    let id = id?.to_lowercase();
    if id.starts_with("muse") { Some("muse") }
    else if id.starts_with("claude") { Some("anthropic") }
    else if id.starts_with("codex") { Some("openai") }
    else if id.starts_with("grok") { Some("grok") }
    else if id.starts_with("antigravity") { Some("antigravity") }
    else { None }
}

/// Agent and Model's list (`background_picker::agent_menu`), or one quiet row while T3 Code has listed nothing. The
/// old relay rows, Confirm and pending choice are not used here; their state slots are emptied so nothing syncs them.
pub(crate) fn agent_menu(state: &mut State, target: Option<&AnyObject>, mtm: MainThreadMarker) -> Retained<NSMenu> {
    let sub = super::background_picker::agent_menu(state, target, mtm);
    if state.agent_rows.providers.is_empty() {
        let item = menu_item(NOTHING_YET, None, None, "", None, mtm);
        item.setEnabled(false);
        sub.addItem(&item);
    }
    // ---- pub1204 custom ---- Custom Provider…, under a line.
    if let Some(index) = state.api.providers.iter().position(|p| p.id == CUSTOM_PROVIDER_ID) {
        sub.addItem(&NSMenuItem::separatorItem(mtm));
        let item = menu_item(CUSTOM_ROW, Some("server.rack"), Some(sel!(connectProvider:)), "", target, mtm);
        item.setTag(index as isize);
        sub.addItem(&item);
    }
    state.relay_model_rows.clear();
    state.relay_account_rows.clear();
    state.relay_detail = (None, vec![]);
    state.relay_row = None;
    state.api_rows = Default::default();
    state.engine_buttons.clear();
    state.engine_facts.clear();
    state.engine_thinking = None;
    state.confirm_row = None;
    state.pending_choice = None;
    show_menu_images(&sub);
    sub
}

/// The open list laid again in place (a pending choice, Confirm, T3's models or accounts changed): the submenu on
/// screen stays the same object.
pub(crate) fn relay(state: &mut State) {
    let Some(live) = state.api_item.as_ref().and_then(|i| i.submenu()) else { return };
    let target = state.target();
    let fresh = agent_menu(state, Some(&*target), state.mtm);
    live.removeAllItems();
    for item in fresh.itemArray().iter() {
        fresh.removeItem(&item);
        live.addItem(&item);
    }
    show_menu_images(&live);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn models() -> Vec<RelayModel> {
        [("claude-opus-5-5", "Claude Opus 5.5"), ("claude-fable-5-2", "Claude Fable 5.2"), ("gpt-6.2-sol", "GPT-6.2 Sol")]
            .map(|(id, name)| RelayModel { id: id.into(), name: name.into() }).to_vec()
    }
    fn accounts() -> Vec<RelayAccount> {
        [("claudeAgent", "Claude"), ("claudeAgent_claude_code_2", "Claude code 2"), ("codex", "Codex")]
            .map(|(id, name)| RelayAccount { id: id.into(), name: name.into() }).to_vec()
    }

    #[test]
    fn the_caption_names_the_t3_model_and_account_never_an_engine() {
        let s = Settings::default();
        assert_eq!(caption(&s, &models(), &accounts()), "Claude Opus 5.5 \u{b7} T3 Code", "nothing chosen: T3's first, Automatic");
        let s = Settings { agent_relay_model: Some("gpt-6.2-sol".into()), agent_relay_account: Some("codex".into()), ..Default::default() };
        assert_eq!(caption(&s, &models(), &accounts()), "GPT-6.2 Sol \u{b7} Codex");
        let s = Settings { agent_relay_account: Some("claudeAgent_claude_code_2".into()), ..Default::default() };
        assert_eq!(caption(&s, &models(), &accounts()), "Claude Opus 5.5 \u{b7} Claude code 2");
        let missing = Settings { agent_relay_account: Some("muse".into()), agent_relay_model: Some("Glimmer".into()), ..Default::default() };
        assert_eq!(caption(&missing, &models(), &accounts()), "Glimmer · muse");
        assert_eq!(caption(&Settings::default(), &[], &[]), AUTOMATIC_PLACE, "T3 has listed nothing yet");
        for line in [caption(&Settings::default(), &[], &[]), caption(&Settings::default(), &models(), &accounts())] {
            assert!(!line.contains("Engine") && !line.contains("Splash") && !line.contains("subscription"), "{line}");
        }
    }

    #[test]
    fn marks_follow_the_family_and_the_driver() {
        assert_eq!(model_mark("Glimmer 1.5 · Local"), Some("muse"));
        assert_eq!(account_mark(Some("muse")), Some("muse"));
        assert_eq!(model_mark("Claude Fable 5.2"), Some("anthropic"));
        assert_eq!(model_mark("GPT-6.2 Sol"), Some("openai"));
        assert_eq!(model_mark("Grok 5"), Some("grok"), "Grok's own mark (Toby, 4 Dec: there was none)");
        assert_eq!(model_mark("Gemini 4 Neon"), Some("gemini"));
        assert_eq!(model_mark("Kimi K3"), None);
        assert_eq!(account_mark(Some("grok")), Some("grok"));
        assert_eq!(account_mark(Some("antigravity")), Some("antigravity"));
        assert_eq!(account_mark(Some("claudeAgent_claude_code_2")), Some("anthropic"));
        assert_eq!(account_mark(Some("codex")), Some("openai"));
        assert_eq!(account_mark(None), None, "Automatic has no mark");
    }
}
