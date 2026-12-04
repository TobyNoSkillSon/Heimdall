//! ---- t3native ---- `heimdall-ui-demo --t3native <dir>`: Heimdall T3's menu and Setup offscreen at real size (2×), with
//! fake T3 data, and the checks behind them: no Engine tile or section, Agent and Model holding only T3's models and
//! accounts, Background Tasks ▸ Model holding only T3's instances, no engine or provider words anywhere, the other
//! listener's line, and Setup's Connect T3 Code third with Continue gated. Nothing is ordered on screen.

use std::path::Path;

use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSControlStateValueOn, NSMenu};
use objc2_foundation::MainThreadMarker;

use super::offscreen::{demo_menu, full_menu, stack};
use crate::model::*;

/// T3's models the agent can run.
pub(crate) fn demo_relay_models() -> Vec<RelayModel> {
    [("claude-opus-5-5", "Claude Opus 5.5"), ("claude-fable-5-2", "Claude Fable 5.2"), ("gpt-6.2-sol", "GPT-6.2 Sol")]
        .map(|(id, name)| RelayModel { id: id.into(), name: name.into() }).to_vec()
}

/// T3's accounts (provider instances).
pub(crate) fn demo_relay_accounts() -> Vec<RelayAccount> {
    [("claudeAgent", "Claude"), ("claudeAgent_2", "Claude code 2"), ("codex", "Codex")]
        .map(|(id, name)| RelayAccount { id: id.into(), name: name.into() }).to_vec()
}

/// T3's instances with their models, for Background Tasks ▸ Model.
pub(crate) fn demo_t3_instances() -> Vec<T3Instance> {
    let efforts = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let claude = |id: &str, name: &str| T3Model { id: id.into(), name: name.into(), efforts: efforts(&["low", "medium", "high", "max"]), default_effort: Some("medium".into()) };
    let claude_models = || vec![claude("claude-opus-5-5", "Claude Opus 5.5"), claude("claude-fable-5-2", "Claude Fable 5.2"), claude("claude-haiku-5-5", "Claude Haiku 5.5")];
    vec![
        T3Instance { instance: "claudeAgent".into(), name: "Claude".into(), driver: "claudeAgent".into(), models: claude_models() },
        T3Instance { instance: "claudeAgent_2".into(), name: "Claude code 2".into(), driver: "claudeAgent".into(), models: claude_models() },
        T3Instance { instance: "codex".into(), name: "Codex".into(), driver: "codex".into(),
            models: vec![T3Model { id: "gpt-6.2-sol".into(), name: "GPT-6.2 Sol".into(), efforts: efforts(&["low", "medium", "high", "xhigh"]), default_effort: Some("high".into()) }] },
    ]
}

// ---- pub1204 picker ----
/// Every harness the user's T3 runs, for Agent and Model: the three above, Grok, Antigravity on Gemini, and an OpenCode
/// instance carrying its own model and a Custom endpoint's (`CUSTOM_OPENCODE_PROVIDER`, named as the user typed it).
pub(crate) fn demo_t3_instances_all() -> Vec<T3Instance> {
    let model = |id: &str, name: &str| T3Model { id: id.into(), name: name.into(), efforts: vec![], default_effort: None };
    let mut all = demo_t3_instances();
    all.push(T3Instance { instance: "grok".into(), name: "Grok".into(), driver: "grok".into(), models: vec![model("grok-4.7", "Grok 4.7"), model("grok-4.7-build-fast", "Grok 4.7 Fast")] });
    all.push(T3Instance { instance: "antigravity".into(), name: "Antigravity".into(), driver: "antigravity".into(), models: vec![model("gemini-4-neon", "Gemini 4 Neon")] });
    all.push(T3Instance { instance: "opencode".into(), name: "OpenCode".into(), driver: "opencode".into(),
        models: vec![model("opencode/big-pickle", "Big Pickle"), model("heimdall-custom/llama-4-70b", "Llama 4 70B (home server)")] });
    all
}

/// The relay's accounts and models for `demo_t3_instances_all`.
pub(crate) fn demo_relay_all() -> (Vec<RelayAccount>, Vec<RelayModel>) {
    let t3 = demo_t3_instances_all();
    let accounts = t3.iter().map(|i| RelayAccount { id: i.instance.clone(), name: i.name.clone() }).collect();
    let mut models: Vec<RelayModel> = vec![];
    for m in t3.iter().flat_map(|i| &i.models) { if !models.iter().any(|x| x.id == m.id) { models.push(RelayModel { id: m.id.clone(), name: m.name.clone() }); } }
    (accounts, models)
}

/// Agent and Model's rows as the picker holds them: (provider row id, mark, open), in order.
fn agent_providers(state: &super::State) -> Vec<(String, String, bool)> {
    state.agent_rows.providers.iter().map(|p| {
        let icon = state.agent_rows.shape.iter().find(|s| s.id == p.id).map(|s| s.icon.clone()).unwrap_or_default();
        (p.id.clone(), icon, p.disclosure.state() == NSControlStateValueOn)
    }).collect()
}

/// The row index of (provider route, model id) in Agent and Model.
fn agent_row(state: &super::State, route: &str, id: &str) -> Option<isize> {
    state.agent_rows.models.iter().position(|(_, p, m)| p == route && m == id).map(|i| i as isize)
}

/// The agent picker's checked rows as (route, model id).
fn agent_on(state: &super::State) -> Vec<(String, String)> {
    state.agent_rows.models.iter().filter(|(b, ..)| b.state() == NSControlStateValueOn).map(|(_, p, m)| (p.clone(), m.clone())).collect()
}
// ---- end pub1204 picker ----

/// Setup ▸ Connect T3 Code's harness rows, the by-hand lines exactly as the app writes them
/// (`heimdall_emergency::harness::mcp_by_hand` for the installed app on its default data folder).
pub(crate) fn demo_harness_rows(written: &[&str]) -> Vec<HarnessMcpRow> {
    let cli = "/Applications/Heimdall.app/Contents/MacOS/heimdall-emergency";
    [
        ("claude", "Claude Code", format!("claude mcp add --scope user heimdall_t3 -- '{cli}' mcp")),
        ("codex", "Codex", format!("# ~/.codex/config.toml\n[mcp_servers.heimdall_t3]\ncommand = \"{cli}\"\nargs = [\"mcp\"]\nenv_vars = [\"T3CODE_THREAD_ID\"]")),
        ("grok", "Grok", format!("# ~/.grok/config.toml\n[mcp_servers.heimdall_t3]\ncommand = \"{cli}\"\nargs = [\"mcp\"]\nenabled = true")),
        ("antigravity", "Antigravity", format!("# ~/.gemini/config/mcp_config.json\n{{\n  \"mcpServers\": {{\n    \"heimdall_t3\": {{\n      \"args\": [\n        \"mcp\"\n      ],\n      \"command\": \"{cli}\",\n      \"env\": {{}}\n    }}\n  }}\n}}")),
        ("opencode", "OpenCode", format!("# ~/.config/opencode/opencode.json\n{{\n  \"mcp\": {{\n    \"heimdall_t3\": {{\n      \"command\": [\n        \"{cli}\",\n        \"mcp\"\n      ],\n      \"enabled\": true,\n      \"type\": \"local\"\n    }}\n  }}\n}}")),
    ]
    .into_iter()
    .map(|(id, label, command)| HarnessMcpRow { id: id.into(), label: label.into(), written: written.contains(&id), command })
    .collect()
}

/// The menu's state for the renders: listening, the agent on Opus 5.5 through Claude code 2, background jobs on Haiku
/// through Claude code 2, `open` the one section open.
fn setup(s: &mut super::State, open: MenuSection) {
    let all = crate::Permission::ALL.iter().map(|p| (*p, crate::PermissionState::Granted)).collect();
    s.apply(UiUpdate::Permissions(all));
    s.api = ApiProviders::default();
    s.engine.state = EngineState::Off;
    s.relay_models = demo_relay_models();
    s.relay_accounts = demo_relay_accounts();
    s.t3_instances = demo_t3_instances();
    s.settings_value.agent_relay_model = Some("claude-opus-5-5".into());
    s.settings_value.agent_relay_account = Some("claudeAgent_2".into());
    s.settings_value.background_model = ("t3:claudeAgent_2".into(), "claude-haiku-5-5".into());
    s.settings_value.collapsed = MenuSection::ALL.iter().copied().filter(|x| *x != open).collect();
    // Memory without the Pi agent's line (Heimdall T3 has none).
    if let Some(m) = s.memory_demo.as_mut() {
        m.parts.retain(|p| p.label != "Agent" && p.label != "Local Model");
        m.total = m.parts.iter().map(|p| p.bytes).sum();
    }
}

/// Every visible title of `menu` and its submenus (row views' buttons and labels included), for the word checks.
fn words(menu: &NSMenu, out: &mut Vec<String>) {
    for item in menu.itemArray().iter() {
        out.push(item.title().to_string());
        if let Some(v) = item.view() { view_words(&v, out); }
        if let Some(sub) = item.submenu() { words(&sub, out); }
    }
}

/// Every button title and text field under `v` (Setup's renders use it too).
pub(crate) fn view_words_of(v: &objc2_app_kit::NSView, out: &mut Vec<String>) { view_words(v, out) }
fn view_words(v: &objc2_app_kit::NSView, out: &mut Vec<String>) {
    if let Some(b) = v.downcast_ref::<objc2_app_kit::NSButton>() { out.push(b.attributedTitle().string().to_string()); }
    if let Some(t) = v.downcast_ref::<objc2_app_kit::NSTextField>() { out.push(t.stringValue().to_string()); }
    for s in v.subviews().iter() { view_words(&s, out); }
}

pub(crate) fn render(dir: &Path) -> Vec<String> {
    let mtm = MainThreadMarker::new().expect("--t3native runs on the main thread");
    NSApplication::sharedApplication(mtm).setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    std::fs::create_dir_all(dir).ok();
    let mut failures = vec![];
    let mut check = |name: &str, ok: bool, detail: String| {
        println!("{} {name}{}", if ok { "ok  " } else { "FAIL" }, if ok { String::new() } else { format!(": {detail}") });
        if !ok { failures.push(name.to_owned()) }
    };
    const BANNED: [&str; 8] = ["Engine", "Splash", "Provider", "Add Model", "Thinking", "Context", "subscription", "Paused"];
    const BANNED_BACKGROUND: [&str; 7] = ["Engine", "Splash", "Provider", "Add Model", "Context", "subscription", "Paused"];

    // The whole menu, Agent open, then Background Tasks open.
    for (name, open) in [("menu-agent-open", MenuSection::Agent), ("menu-background-open", MenuSection::Background)] {
        let path = dir.join(format!("t3native-{name}.png"));
        let ok = full_menu(&path, true, mtm, |s| setup(s, open));
        check(&path.display().to_string(), ok, "not written".into());
    }
    let mut state = demo_menu(mtm, |s| setup(s, MenuSection::Agent));
    check("tiles: four, no Engine", state.tile_views.len() == 4 && !Tile::ALL.contains(&Tile::Engine), format!("{}", state.tile_views.len()));
    check("sections: no Engine section", !state.sections.contains_key(&MenuSection::Engine) && state.sections.len() == 4, format!("{:?}", state.sections.keys().collect::<Vec<_>>()));
    check("no emergency paused row", state.background_paused.is_none(), String::new());
    // The Agent and Background Tasks sections, with their submenus: no engine or provider words (Personalisation's
    // voice keeps its own providers); T3's effort levels stay in Background Tasks, no thinking row in the agent's list.
    for (section, banned) in [(MenuSection::Agent, &BANNED[..]), (MenuSection::Background, &BANNED_BACKGROUND[..])] {
        let mut all = vec![];
        let items = state.sections.get(&section).map(|(_, items)| items.clone()).unwrap_or_default();
        for item in &items {
            all.push(item.title().to_string());
            if let Some(v) = item.view() { view_words(&v, &mut all); }
            if let Some(sub) = item.submenu() { words(&sub, &mut all); }
        }
        let bad: Vec<&String> = all.iter().filter(|w| banned.iter().any(|b| w.contains(b))).collect();
        check(&format!("{section:?}: no engine, provider or thinking words"), bad.is_empty(), format!("{bad:?}"));
    }
    let row = state.api_item.clone();
    check("the Agent section's row is Agent and Model", row.as_ref().is_some_and(|i| super::menu::row_title(i) == super::menu::AGENT_AND_MODEL_TITLE), String::new());
    let tip = row.as_ref().and_then(|i| i.toolTip()).map(|t| t.to_string()).unwrap_or_default();
    check("its value names the T3 model and account", tip == "Claude Opus 5.5 \u{b7} Claude code 2", tip);
    check("Debug Agent stays, same selector", state.menu.itemArray().iter().any(|i| i.title().to_string() == super::menu::DEBUG_AGENT_TITLE && i.action() == Some(objc2::sel!(openAgent:))), String::new());

    // ---- pub1204 picker ---- Agent and Model is Background Tasks ▸ Model's picker: Automatic, then
    // each T3 account with its mark, the chosen one open on its models; Opus on Claude code 2 checked.
    let sub = row.as_ref().and_then(|i| i.submenu()).unwrap();
    check("Agent and Model is the background picker, scoped to the agent", state.agent_rows.scope == super::background_picker::Scope::Agent, String::new());
    let rows = agent_providers(&state);
    let ids: Vec<&str> = rows.iter().map(|(id, ..)| id.as_str()).collect();
    check("Agent and Model lists every T3 account, in T3's order", ids == ["t3:claudeAgent", "t3:claudeAgent_2", "t3:codex"], format!("{ids:?}"));
    let open: Vec<&str> = rows.iter().filter(|(.., o)| *o).map(|(id, ..)| id.as_str()).collect();
    check("only the chosen account stands open", open == ["t3:claudeAgent_2"], format!("{open:?}"));
    check("Automatic first, off while an account is chosen", state.agent_rows.models.first().is_some_and(|(b, p, _)| p.is_empty() && b.state() != NSControlStateValueOn), String::new());
    let on = agent_on(&state);
    check("the agent's model on its account is checked, nothing else", on == [("t3:claudeAgent_2".to_string(), "claude-opus-5-5".to_string())], format!("{on:?}"));
    let every: usize = state.t3_instances.iter().map(|i| i.models.len()).sum();
    check("every model of every account is a row", state.agent_rows.models.len() == every + 1, format!("{} rows for {every} models", state.agent_rows.models.len()));
    let path = dir.join("t3native-agent-and-model.png");
    let ok = stack(&path, &sub, true, mtm);
    check(&path.display().to_string(), ok, "not written".into());

    // Every harness (Grok, Antigravity, OpenCode with a Custom endpoint): each with its own mark, Custom its own group.
    let mut all = demo_menu(mtm, |s| {
        setup(s, MenuSection::Agent);
        s.t3_instances = demo_t3_instances_all();
        (s.relay_accounts, s.relay_models) = demo_relay_all();
    });
    let rows = agent_providers(&all);
    let marks: Vec<(&str, &str)> = rows.iter().map(|(id, icon, _)| (id.as_str(), icon.as_str())).collect();
    check("each harness has its own mark, Custom the generic one", marks == [("t3:claudeAgent", "anthropic"), ("t3:claudeAgent_2", "anthropic"), ("t3:codex", "codex"),
        ("t3:grok", "grok"), ("t3:antigravity", "antigravity"), ("t3:opencode", "opencode"), ("t3:opencode#custom", "custom")], format!("{marks:?}"));
    let drawn: Vec<&str> = ["anthropic", "codex", "grok", "gemini", "antigravity", "opencode"].into_iter().filter(|m| super::menu::provider_image(m).is_none()).collect();
    check("every harness mark decodes from its asset", drawn.is_empty(), format!("{drawn:?}"));
    let custom = all.agent_rows.shape.iter().find(|p| p.id == "t3:opencode#custom");
    check("the Custom group: its title, the typed name, routed through OpenCode", custom.is_some_and(|p| p.title == CUSTOM_TITLE && p.route == "t3:opencode" && p.via.is_none()
        && p.models.iter().map(|m| m.name.as_str()).collect::<Vec<_>>() == ["Llama 4 70B (home server)"]), format!("{custom:?}"));
    let sent: std::rc::Rc<std::cell::RefCell<Vec<UiAction>>> = Default::default();
    let log = sent.clone();
    all.on_action = Box::new(move |a| log.borrow_mut().push(a));
    all.menu_open = true;
    let all_sub = all.api_item.as_ref().and_then(|i| i.submenu()).unwrap();
    // A Grok model: its account and model in one change, at once (no Confirm), and the row value follows.
    let grok = agent_row(&all, "t3:grok", "grok-4.7");
    check("Grok's models are rows", grok.is_some(), String::new());
    if let Some(i) = grok { super::background_picker::agent_chosen(&mut all, i); }
    check("a Grok pick sends its account and model together, at once", sent.borrow().as_slice() == [UiAction::SelectRelayRoute { model: Some("grok-4.7".into()), account: "grok".into() }], format!("{:?}", sent.borrow()));
    check("…and the menu shows it as the agent's", agent_on(&all) == [("t3:grok".to_string(), "grok-4.7".to_string())], format!("{:?}", agent_on(&all)));
    let tip = all.api_item.as_ref().and_then(|i| i.toolTip()).map(|t| t.to_string()).unwrap_or_default();
    check("the row value names Grok 4.7 on Grok", tip == "Grok 4.7 \u{b7} Grok", tip);
    // Open Antigravity and Custom too, as the user would, for the render.
    for id in ["t3:antigravity", "t3:opencode#custom"] {
        if let Some(p) = all.agent_rows.providers.iter().find(|p| p.id == id) {
            let d = p.disclosure.clone();
            d.setState(NSControlStateValueOn);
            super::background_picker::toggle(&mut all, &d, true);
        }
    }
    let path = dir.join("t3native-agent-and-model-every-harness.png");
    let ok = stack(&path, &all_sub, true, mtm);
    check(&path.display().to_string(), ok, "not written".into());
    let path = dir.join("t3native-agent-and-model-every-harness-light.png");
    let ok = stack(&path, &all_sub, false, mtm);
    check(&path.display().to_string(), ok, "not written".into());
    // A Custom model: through the OpenCode instance, by its full id.
    sent.borrow_mut().clear();
    if let Some(i) = agent_row(&all, "t3:opencode", "heimdall-custom/llama-4-70b") { super::background_picker::agent_chosen(&mut all, i); }
    check("a Custom pick runs through OpenCode", sent.borrow().as_slice() == [UiAction::SelectRelayRoute { model: Some("heimdall-custom/llama-4-70b".into()), account: "opencode".into() }], format!("{:?}", sent.borrow()));
    // The same row again sends nothing; Automatic sends the account alone.
    sent.borrow_mut().clear();
    if let Some(i) = agent_row(&all, "t3:opencode", "heimdall-custom/llama-4-70b") { super::background_picker::agent_chosen(&mut all, i); }
    check("the agent's own row sends nothing", sent.borrow().is_empty(), format!("{:?}", sent.borrow()));
    super::background_picker::agent_chosen(&mut all, 0);
    check("Automatic sends the account alone", sent.borrow().as_slice() == [UiAction::SelectRelayAccount(None)] && all.settings_value.agent_relay_account.is_none(), format!("{:?}", sent.borrow()));
    check("…and is checked", all.agent_rows.models.first().is_some_and(|(b, ..)| b.state() == NSControlStateValueOn), String::new());
    // ---- end pub1204 picker ----

    // Background Tasks ▸ Default: T3's instances only.
    let bg = state.background_menu.clone().unwrap();
    let mut bg_words = vec![];
    words(&bg, &mut bg_words);
    let providers: Vec<String> = state.background_rows.shape.iter().map(|p| p.id.clone()).collect();
    check("Background Tasks ▸ Model lists T3's instances only", providers == ["t3:claudeAgent", "t3:claudeAgent_2", "t3:codex"], format!("{providers:?}"));
    check("…and no Add Model…", !bg_words.iter().any(|w| w.contains("Add Model")), format!("{bg_words:?}"));
    let path = dir.join("t3native-background-model.png");
    let ok = stack(&path, &bg, true, mtm);
    check(&path.display().to_string(), ok, "not written".into());

    // Memory ▸ without engine or Pi lines.
    let memory = super::menu::memory_item(state.memory_demo.as_ref().unwrap(), mtm).submenu().unwrap();
    let path = dir.join("t3native-memory.png");
    let ok = stack(&path, &memory, true, mtm);
    check(&path.display().to_string(), ok, "not written".into());

    // Another edition listening: one plain line under the tiles.
    let path = dir.join("t3native-menu-other-listener.png");
    let ok = full_menu(&path, true, mtm, |s| { setup(s, MenuSection::Agent); s.other_listener = Some("Heimdall".into()); });
    check(&path.display().to_string(), ok, "not written".into());
    let other = demo_menu(mtm, |s| { setup(s, MenuSection::Agent); s.other_listener = Some("Heimdall".into()); });
    let line = super::menu::status_line(&other);
    check("the other listener's line", line == Some(("Heimdall is listening; this one stays quiet".into(), false)), format!("{line:?}"));
    // An engine problem from the app never reaches Heimdall T3's line.
    let quiet = demo_menu(mtm, |s| { setup(s, MenuSection::Agent); s.component_status.insert("engine".into(), "Engine off".into()); });
    check("an engine problem stays off the status line", super::menu::status_line(&quiet).is_none(), format!("{:?}", super::menu::status_line(&quiet)));

    // ---- night1130 accounts-routing ---- Agent ▸ Allowed Accounts (the user allowed only the main account), and Background
    // Tasks with All Background Tasks off: its switch off and each job's dimmed.
    let mut allowed = demo_menu(mtm, |s| { setup(s, MenuSection::Agent); s.settings_value.allowed_accounts = vec!["claudeAgent".into()]; });
    let sub = allowed.allowed_menu.as_ref().map(|(_, m)| m.clone());
    let shown = allowed.allowed_menu.as_ref().is_some_and(|(i, _)| !i.isHidden());
    check("Allowed Accounts lists T3's accounts", shown && allowed.allowed_account_rows.len() == 3, format!("{}", allowed.allowed_account_rows.len()));
    let on: Vec<bool> = allowed.allowed_account_rows.iter().map(|(b, _)| b.state() == NSControlStateValueOn).collect();
    check("only the allowed account is checked", on == [true, false, false], format!("{on:?}"));
    if let Some(sub) = sub {
        let path = dir.join("t3native-allowed-accounts.png");
        let ok = stack(&path, &sub, true, mtm);
        check(&path.display().to_string(), ok, "not written".into());
    }
    allowed.toggle_allowed_account(2);
    check("checking Codex adds it", allowed.settings_value.allowed_accounts == ["claudeAgent", "codex"], format!("{:?}", allowed.settings_value.allowed_accounts));
    let path = dir.join("t3native-menu-background-all-off.png");
    let ok = full_menu(&path, true, mtm, |s| { setup(s, MenuSection::Background); s.settings_value.background_all_off = true; });
    check(&path.display().to_string(), ok, "not written".into());
    let off = demo_menu(mtm, |s| { setup(s, MenuSection::Background); s.settings_value.background_all_off = true; });
    check("All Background Tasks shows off", off.all_background_row.as_ref().is_some_and(|r| !r.is_on()), String::new());
    // ---- end night1130 accounts-routing ----

    // Setup ▸ Connect T3 Code.
    failures.extend(super::setup::render_t3native(dir, mtm));
    for f in &failures { eprintln!("FAILED {f}"); }
    failures
}
