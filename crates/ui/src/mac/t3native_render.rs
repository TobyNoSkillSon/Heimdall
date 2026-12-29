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
    [("claudeAgent", "Claude"), ("claudeAgent_claude_code_2", "Claude code 2"), ("codex", "Codex")]
        .map(|(id, name)| RelayAccount { id: id.into(), name: name.into() }).to_vec()
}

/// T3's instances with their models, for Background Tasks ▸ Model.
pub(crate) fn demo_t3_instances() -> Vec<T3Instance> {
    let efforts = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let claude = |id: &str, name: &str| T3Model { id: id.into(), name: name.into(), efforts: efforts(&["low", "medium", "high", "max"]), default_effort: Some("medium".into()) };
    let claude_models = || vec![claude("claude-opus-5-5", "Claude Opus 5.5"), claude("claude-fable-5-2", "Claude Fable 5.2"), claude("claude-haiku-5-5", "Claude Haiku 5.5")];
    vec![
        T3Instance { instance: "claudeAgent".into(), name: "Claude".into(), driver: "claudeAgent".into(), models: claude_models() },
        T3Instance { instance: "claudeAgent_claude_code_2".into(), name: "Claude code 2".into(), driver: "claudeAgent".into(), models: claude_models() },
        T3Instance { instance: "codex".into(), name: "Codex".into(), driver: "codex".into(),
            models: vec![T3Model { id: "gpt-6.2-sol".into(), name: "GPT-6.2 Sol".into(), efforts: efforts(&["low", "medium", "high", "xhigh"]), default_effort: Some("high".into()) }] },
    ]
}

// ---- pub1204 picker ----
/// Every harness Toby's T3 runs, for Agent and Model: the three above, Grok, Antigravity on Gemini, and an OpenCode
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
    s.settings_value.agent_relay_account = Some("claudeAgent_claude_code_2".into());
    s.settings_value.background_model = ("t3:claudeAgent_claude_code_2".into(), "claude-haiku-5-5".into());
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

fn confirm_agent(s: &mut super::State, index: isize) {
    use super::background_picker as picker;
    let (b, provider, id) = s.agent_rows.models[index as usize].clone();
    picker::stage(s, &b);
    let Some(button) = s.agent_rows.pending.as_ref().map(|p| p.confirm.clone()) else { return };
    picker::resolve(s, &button);
    let mut settings = s.settings_value.clone();
    picker::apply_agent_choice(&mut settings, (!provider.is_empty()).then_some((provider, id)).as_ref());
    s.apply(UiUpdate::Settings(settings));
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
    if std::env::var_os("HEIMDALL_LAB_GLIMMER").is_some() {
        glimmer_frames(dir, mtm, &mut check);
        return failures;
    }
    const BANNED: [&str; 8] = ["Engine", "Splash", "Provider", "Add Model", "Thinking", "Context", "subscription", "Paused"];
    const BANNED_BACKGROUND: [&str; 7] = ["Engine", "Splash", "Provider", "Add Model", "Context", "subscription", "Paused"];

    // The whole menu, Agent open, then Background Tasks open.
    for (name, open) in [("menu-agent-open", MenuSection::Agent), ("menu-background-open", MenuSection::Background)] {
        let path = dir.join(format!("t3native-{name}.png"));
        let ok = full_menu(&path, true, mtm, |s| setup(s, open));
        check(&path.display().to_string(), ok, "not written".into());
    }
    // Keep an offscreen record of the temporary host, with the original choice intact.
    let path = dir.join("t3native-live-fallback.png");
    let ok = full_menu(&path, true, mtm, |s| {
        setup(s, MenuSection::Agent);
        s.apply(UiUpdate::LiveRelay(Some(("antigravity".into(), "Antigravity".into(), "gemini-4-neon-high".into()))));
    });
    check("live fallback menu snapshot", ok, "not written".into());
    let state = demo_menu(mtm, |s| setup(s, MenuSection::Agent));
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

    // ---- pub1204 picker ---- Agent and Model is Background Tasks ▸ Model's picker (Toby, 4 Dec 09:41): Automatic, then
    // each T3 account with its mark, the chosen one open on its models; Opus on Claude code 2 checked.
    let sub = row.as_ref().and_then(|i| i.submenu()).unwrap();
    check("Agent and Model is the background picker, scoped to the agent", state.agent_rows.scope == super::background_picker::Scope::Agent, String::new());
    let rows = agent_providers(&state);
    let ids: Vec<&str> = rows.iter().map(|(id, ..)| id.as_str()).collect();
    check("Agent and Model lists every T3 account, in T3's order", ids == ["t3:claudeAgent", "t3:claudeAgent_claude_code_2", "t3:codex"], format!("{ids:?}"));
    let open: Vec<&str> = rows.iter().filter(|(.., o)| *o).map(|(id, ..)| id.as_str()).collect();
    check("only the chosen account stands open", open == ["t3:claudeAgent_claude_code_2"], format!("{open:?}"));
    check("Automatic first, off while an account is chosen", state.agent_rows.models.first().is_some_and(|(b, p, _)| p.is_empty() && b.state() != NSControlStateValueOn), String::new());
    let on = agent_on(&state);
    check("the agent's model on its account is checked, nothing else", on == [("t3:claudeAgent_claude_code_2".to_string(), "claude-opus-5-5".to_string())], format!("{on:?}"));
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
    let selected = agent_on(&all);
    all.menu_open = true; // Exercise the same tracked-menu refresh as a visible picker.
    all.apply(UiUpdate::LiveRelay(Some(("antigravity".into(), "Antigravity".into(), "gemini-4-neon-high".into()))));
    check("fallback names the running model without changing the configured account",
        super::menu::agent_model_line(&all) == "gemini-4-neon-high · Antigravity"
            && super::background_picker::agent_mark(&all).as_deref() == Some("antigravity")
            && agent_on(&all) == selected, super::menu::agent_model_line(&all));
    check("fallback variant fits without truncation", all.api_item.as_ref().and_then(|i| super::menu::value_of(i)).is_some_and(|s| s.starts_with("Neon High")), format!("{:?}", all.api_item.as_ref().and_then(|i| super::menu::value_of(i))));
    all.apply(UiUpdate::LiveRelay(None));
    all.menu_open = false;
    check("after fallback the configured model returns", !super::menu::agent_model_line(&all).contains("neon-high"), String::new());
    let rows = agent_providers(&all);
    let marks: Vec<(&str, &str)> = rows.iter().map(|(id, icon, _)| (id.as_str(), icon.as_str())).collect();
    check("each harness has its own mark, Custom the generic one", marks == [("t3:claudeAgent", "anthropic"), ("t3:claudeAgent_claude_code_2", "anthropic"), ("t3:codex", "codex"),
        ("t3:grok", "grok"), ("t3:antigravity", "antigravity"), ("t3:opencode", "opencode"), ("t3:opencode#custom", "custom")], format!("{marks:?}"));
    let drawn: Vec<&str> = ["anthropic", "codex", "grok", "gemini", "antigravity", "opencode", "muse"].into_iter().filter(|m| super::menu::provider_image(m).is_none()).collect();
    check("every harness mark decodes from its asset", drawn.is_empty(), format!("{drawn:?}"));
    let custom = all.agent_rows.shape.iter().find(|p| p.id == "t3:opencode#custom");
    check("the Custom group: its title, the typed name, routed through OpenCode", custom.is_some_and(|p| p.title == CUSTOM_TITLE && p.route == "t3:opencode" && p.via.is_none()
        && p.models.iter().map(|m| m.name.as_str()).collect::<Vec<_>>() == ["Llama 4 70B (home server)"]), format!("{custom:?}"));
    let sent: std::rc::Rc<std::cell::RefCell<Vec<UiAction>>> = Default::default();
    let log = sent.clone();
    all.on_action = Box::new(move |a| log.borrow_mut().push(a));
    all.menu_open = true;
    let all_sub = all.api_item.as_ref().and_then(|i| i.submenu()).unwrap();
    // A Grok model: its account and model in one change, after Confirm, and the row value follows.
    let grok = agent_row(&all, "t3:grok", "grok-4.7");
    check("Grok's models are rows", grok.is_some(), String::new());
    if let Some(i) = grok { confirm_agent(&mut all, i); }
    check("a Grok pick sends its account and model together after confirmation", sent.borrow().as_slice() == [UiAction::SelectRelayRoute { model: Some("grok-4.7".into()), account: "grok".into() }], format!("{:?}", sent.borrow()));
    check("…and the menu shows it as the agent's", agent_on(&all) == [("t3:grok".to_string(), "grok-4.7".to_string())], format!("{:?}", agent_on(&all)));
    let tip = all.api_item.as_ref().and_then(|i| i.toolTip()).map(|t| t.to_string()).unwrap_or_default();
    check("the row value names Grok 4.7 on Grok", tip == "Grok 4.7 \u{b7} Grok", tip);
    // Open Antigravity and Custom too, as Toby would, for the render; each uncollapse refreshes that harness.
    sent.borrow_mut().clear();
    for id in ["t3:antigravity", "t3:opencode#custom"] {
        if let Some(p) = all.agent_rows.providers.iter().find(|p| p.id == id) {
            let d = p.disclosure.clone();
            d.setState(NSControlStateValueOn);
            super::background_picker::toggle(&mut all, &d, true);
        }
    }
    check("agent picker uncollapse refreshes each opened harness",
        sent.borrow().as_slice() == [
            UiAction::RefreshHarnessModels { provider: "t3:antigravity".into() },
            UiAction::RefreshHarnessModels { provider: "t3:opencode#custom".into() },
        ],
        format!("{:?}", sent.borrow()));
    let path = dir.join("t3native-agent-and-model-every-harness.png");
    let ok = stack(&path, &all_sub, true, mtm);
    check(&path.display().to_string(), ok, "not written".into());
    let path = dir.join("t3native-agent-and-model-every-harness-light.png");
    let ok = stack(&path, &all_sub, false, mtm);
    check(&path.display().to_string(), ok, "not written".into());
    // Updating T3Instances with a newly added OpenCode model (Mistral 5 Nano) refreshes the open Agent and Loki pickers in place.
    let mut updated = demo_t3_instances_all();
    if let Some(oc) = updated.iter_mut().find(|i| i.instance == "opencode") {
        oc.models.push(T3Model { id: "splash-mistral5/mistral5-nano".into(), name: "Mistral 5 Nano".into(), efforts: vec![], default_effort: None });
    }
    all.t3_instances = updated;
    super::background_picker::sync(&mut all);
    check("new OpenCode model appears in open Agent picker",
        agent_row(&all, "t3:opencode", "splash-mistral5/mistral5-nano").is_some(),
        "missing splash-mistral5/mistral5-nano".into());
    // A Custom model: through the OpenCode instance, by its full id.
    sent.borrow_mut().clear();
    if let Some(i) = agent_row(&all, "t3:opencode", "heimdall-custom/llama-4-70b") { confirm_agent(&mut all, i); }
    check("a Custom pick runs through OpenCode", sent.borrow().as_slice() == [UiAction::SelectRelayRoute { model: Some("heimdall-custom/llama-4-70b".into()), account: "opencode".into() }], format!("{:?}", sent.borrow()));
    // The same row again sends nothing; Automatic sends the account alone.
    sent.borrow_mut().clear();
    if let Some(i) = agent_row(&all, "t3:opencode", "heimdall-custom/llama-4-70b") { confirm_agent(&mut all, i); }
    check("the agent's own row sends nothing", sent.borrow().is_empty(), format!("{:?}", sent.borrow()));
    confirm_agent(&mut all, 0);
    check("Automatic sends the account alone", sent.borrow().as_slice() == [UiAction::SelectRelayAccount(None)] && all.settings_value.agent_relay_account.is_none(), format!("{:?}", sent.borrow()));
    check("…and is checked", all.agent_rows.models.first().is_some_and(|(b, ..)| b.state() == NSControlStateValueOn), String::new());
    // ---- end pub1204 picker ----

    // Background Tasks ▸ Default: T3's instances only.
    let bg = state.background_menu.clone().unwrap();
    let mut bg_words = vec![];
    words(&bg, &mut bg_words);
    let providers: Vec<String> = state.background_rows.shape.iter().map(|p| p.id.clone()).collect();
    check("Background Tasks ▸ Model lists T3's instances only", providers == ["t3:claudeAgent", "t3:claudeAgent_claude_code_2", "t3:codex"], format!("{providers:?}"));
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

    // ---- night1130 accounts-routing ---- Agent ▸ Allowed Accounts (Toby allowed only the main account), and Background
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

/// Drive actual AppKit controls with an isolated state. Capture the native menu views at
/// each event boundary, restoring them because offscreen::stacked detaches them.
fn glimmer_frames(dir: &Path, mtm: MainThreadMarker, check: &mut dyn FnMut(&str, bool, String)) {
    use super::background_picker as picker;
    use objc2::MainThreadOnly;
    use objc2_app_kit::NSView;
    const ID: &str = "meta-models/Muse-Glimmer-1.5-30B-GGUF:INT4-Q4_K";
    fn now<R>(f: impl FnOnce(&mut super::State) -> R) -> R { super::with_state_now(f).unwrap() }
    fn rows(s: &super::State, main: bool) -> &picker::Rows {
        if main { &s.agent_rows } else { &s.background_rows }
    }
    for main in [true, false] {
        let name = if main { "agent" } else { "background" };
        let mut state = demo_menu(mtm, |s| {
            setup(s, if main { MenuSection::Agent } else { MenuSection::Background });
            s.settings_value.allowed_accounts = vec!["codex".into()];
            s.settings_value.agent_relay_account = Some("codex".into());
            s.settings_value.agent_relay_model = Some("gpt-6.3-astra".into());
            s.settings_value.background_model = ("t3:codex".into(), "gpt-6.3-astra".into());
            s.t3_instances = [
                ("codex", "Codex", "gpt-6.3-astra", "GPT-6.3 Astra"),
                ("claudeAgent", "Claude", "", ""),
                ("muse", "Muse Code", ID, "Glimmer 1.5 · Local"),
                ("grok", "Grok", "", ""),
            ].into_iter().map(|(key, name, id, label)| T3Instance {
                instance: key.into(), driver: key.into(), name: name.into(),
                models: (!id.is_empty()).then(|| T3Model { id: id.into(), name: label.into(),
                    efforts: if key == "muse" { ["minimal", "low", "medium", "high", "xhigh"].map(String::from).to_vec() } else { vec![] },
                    default_effort: (key == "muse").then(|| "high".into()) }).into_iter().collect(),
            }).collect();
            s.relay_accounts = s.t3_instances.iter().filter(|i| !i.models.is_empty()).map(|i| RelayAccount { id: i.instance.clone(), name: i.name.clone() }).collect();
            s.relay_models = s.t3_instances.iter().flat_map(|i| &i.models).map(|m| RelayModel { id: m.id.clone(), name: m.name.clone() }).collect();
        });
        state.menu_open = true;
        let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let log = sent.clone();
        state.on_action = Box::new(move |a| log.borrow_mut().push(a));
        let menu = if main { state.api_item.as_ref().unwrap().submenu().unwrap() } else { state.background_menu.clone().unwrap() };
        let previous = super::STATE.with(|s| s.replace(Some(state)));
        let capture_named = |file: &str, dark: bool| {
            let views: Vec<_> = menu.itemArray().iter().filter_map(|i| i.view().map(|v| (i, v.clone(), v.frame()))).collect();
            let width = views.iter().map(|(_, _, f)| f.size.width).fold(240.0, f64::max);
            let panel = super::offscreen::stacked(&menu, width, (6.0, 6.0), dark, mtm);
            let canvas = NSView::initWithFrame(NSView::alloc(mtm), super::util::rect(0.0, 0.0, width, 360.0));
            panel.setFrameOrigin(objc2_foundation::NSPoint::new(0.0, 360.0 - panel.frame().size.height));
            canvas.addSubview(&panel);
            let ok = super::offscreen::capture(&dir.join(file), &canvas, dark);
            for (i, v, f) in views { v.removeFromSuperview(); v.setFrame(f); i.setView(Some(&v)); }
            assert!(ok);
        };
        let frame = |n: usize| capture_named(&format!("{name}-{n:03}.png"), true);
        let disclosure = || now(|s| rows(s, main).providers.iter().find(|p| p.id == "t3:muse").unwrap().disclosure.clone());
        let radio = || now(|s| rows(s, main).models.iter().find(|(_, p, id)| p == "t3:muse" && id == ID).unwrap().0.clone());
        let active = || now(|s| rows(s, main).models.iter().filter(|(b, ..)| b.state() == NSControlStateValueOn).map(|(_, p, _)| p.clone()).collect::<Vec<_>>());
        let button = |yes| now(|s| rows(s, main).pending.as_ref().map(|p| if yes { p.confirm.clone() } else { p.cancel.clone() }).unwrap());
        check("unselected unavailable providers omitted", now(|s| {
            let ids: Vec<&str> = rows(s, main).providers.iter().map(|p| p.id.as_str()).collect();
            ids == ["t3:codex", "t3:muse"]
        }), name.into());
        check("Muse Code icon wired in picker", now(|s| {
            rows(s, main).shape.iter().find(|p| p.id == "t3:muse").is_some_and(|p| p.icon == "muse")
                && super::menu::provider_image("muse").is_some()
        }), name.into());
        frame(0);
        unsafe { disclosure().performClick(None) };
        sent.borrow_mut().clear();
        frame(1);
        unsafe { radio().performClick(None) };
        frame(2);
        capture_named(&format!("{name}-staged-light.png"), false);
        check("stage keeps Codex", active() == ["t3:codex"] && sent.borrow().is_empty(), name.into());
        // Re-clicking the already-staged row is idempotent and preserves pending confirmation.
        let staged_confirm = button(true);
        unsafe { radio().performClick(None) };
        check("re-clicking staged row keeps pending bar", now(|s| rows(s, main).pending.as_ref().is_some_and(|p| std::ptr::eq(&*p.confirm, &*staged_confirm)))
            && sent.borrow().is_empty(), name.into());
        unsafe { button(false).performClick(None) };
        frame(3);
        check("cancel keeps Codex", active() == ["t3:codex"] && sent.borrow().is_empty() && now(|s| rows(s, main).pending.is_none()), name.into());
        unsafe { radio().performClick(None) };
        frame(4);
        let stale = button(true);
        unsafe { stale.performClick(None) };
        frame(5);
        let expected = if main { UiAction::SelectRelayRoute { account: "muse".into(), model: Some(ID.into()) } }
            else { UiAction::SetBackgroundModel { provider: "t3:muse".into(), id: ID.into() } };
        check("confirm sends exact route once, no optimistic change", sent.borrow().as_slice() == [expected] && active() == ["t3:codex"], name.into());
        // Simulated switch failure: app re-publishes unchanged Codex settings; Codex stays active.
        now(|s| { let same = s.settings_value.clone(); s.apply(UiUpdate::Settings(same)); });
        check("failed switch preserves Codex selection", active() == ["t3:codex"] && now(|s| rows(s, main).pending.is_none()), name.into());
        sent.borrow_mut().clear();
        unsafe { radio().performClick(None) };
        let obsolete = button(true);
        let old_radio = radio();
        now(|s| { let mut t3 = s.t3_instances.clone(); t3.reverse(); s.apply(UiUpdate::RelayInstances(t3.clone())); s.apply(UiUpdate::T3Instances(t3)); });
        now(|s| { picker::resolve(s, &obsolete); picker::stage(s, &old_radio); });
        check("stale controls after refresh cannot switch", sent.borrow().is_empty() && now(|s| rows(s, main).pending.is_none()), name.into());
        frame(6);
        unsafe { disclosure().performClick(None) };
        frame(7);
        unsafe { disclosure().performClick(None) };
        frame(8);
        now(|s| {
            let mut settings = s.settings_value.clone();
            if main { settings.agent_relay_account = Some("muse".into()); settings.agent_relay_model = Some(ID.into()); }
            else { settings.background_model = ("t3:muse".into(), ID.into()); }
            s.apply(UiUpdate::Settings(settings));
        });
        frame(9);
        check("only acknowledgement moves selection to Muse", active() == ["t3:muse"], name.into());
        super::STATE.with(|s| *s.borrow_mut() = previous);

        // Selected unavailable provider (e.g. saved Claude while unavailable): shown disabled as "Unavailable".
        let unavail = demo_menu(mtm, |s| {
            setup(s, if main { MenuSection::Agent } else { MenuSection::Background });
            s.settings_value.agent_relay_account = Some("claudeAgent".into());
            s.settings_value.agent_relay_model = Some("claude-opus-5-5".into());
            s.settings_value.background_model = ("t3:claudeAgent".into(), "claude-opus-5-5".into());
            s.t3_instances = [
                ("claudeAgent", "Claude", "", ""),
                ("codex", "Codex", "gpt-6.3-astra", "GPT-6.3 Astra"),
                ("muse", "Muse Code", ID, "Glimmer 1.5 · Local"),
            ].into_iter().map(|(key, label, id, mlabel)| T3Instance {
                instance: key.into(), driver: key.into(), name: label.into(),
                models: (!id.is_empty()).then(|| T3Model { id: id.into(), name: mlabel.into(), efforts: vec![], default_effort: None }).into_iter().collect(),
            }).collect();
            s.relay_instances = Some(s.t3_instances.clone());
        });
        let r = rows(&unavail, main);
        let claude = r.providers.iter().find(|p| p.id == "t3:claudeAgent");
        check("selected unavailable provider is disabled", claude.is_some_and(|p| !p.disclosure.isEnabled() && !p.item.isEnabled())
            && r.shape.iter().any(|p| p.id == "t3:claudeAgent" && p.reason.as_deref() == Some("Unavailable")), name.into());
        let sub = if main { unavail.api_item.as_ref().unwrap().submenu().unwrap() } else { unavail.background_menu.clone().unwrap() };
        let ok = stack(&dir.join(format!("{name}-unavailable-disabled.png")), &sub, true, mtm);
        check(&format!("render {name}-unavailable-disabled.png"), ok, "not written".into());

        // Main menu parent row showing Muse icon beside the selected Glimmer model.
        let menu_ok = full_menu(&dir.join(format!("menu-{name}-muse.png")), true, mtm, |s| {
            setup(s, if main { MenuSection::Agent } else { MenuSection::Background });
            s.settings_value.agent_relay_account = Some("muse".into());
            s.settings_value.agent_relay_model = Some(ID.into());
            s.settings_value.background_model = ("t3:muse".into(), ID.into());
            s.t3_instances = vec![
                T3Instance { instance: "codex".into(), driver: "codex".into(), name: "Codex".into(),
                    models: vec![T3Model { id: "gpt-6.3-astra".into(), name: "GPT-6.3 Astra".into(), efforts: vec![], default_effort: None }] },
                T3Instance { instance: "muse".into(), driver: "muse".into(), name: "Muse Code".into(),
                    models: vec![T3Model { id: ID.into(), name: "Glimmer 1.5 · Local".into(), efforts: vec!["low".into(), "high".into()], default_effort: Some("high".into()) }] },
            ];
            s.relay_instances = Some(s.t3_instances.clone());
        });
        check(&format!("render menu-{name}-muse.png"), menu_ok, "not written".into());
    }

    // Main-thread regression check: Scope::Agent staging, confirmation, parent row label, and stale-pending
    // dismissal when authoritative `relay_instances` differs from background `t3_instances`.
    let relay = vec![
        T3Instance {
            instance: "opencode_ultra".into(), driver: "opencode".into(), name: "OpenCode Ultra".into(),
            models: vec![T3Model { id: "google-ai-plan/gemini-4-neon".into(), name: "Gemini 4 Neon".into(), efforts: vec![], default_effort: None }],
        },
        T3Instance {
            instance: "muse".into(), driver: "muse".into(), name: "Muse Code".into(),
            models: vec![T3Model { id: ID.into(), name: "Glimmer 1.5 · Local".into(), efforts: vec![], default_effort: None }],
        },
    ];
    let bg = vec![
        T3Instance {
            instance: "opencode_ultra".into(), driver: "opencode".into(), name: "OpenCode Ultra".into(),
            models: vec![T3Model { id: "google-ai-plan/gemini-helium".into(), name: "Gemini Helium".into(), efforts: vec![], default_effort: None }],
        },
        T3Instance {
            instance: "muse".into(), driver: "muse".into(), name: "Muse Code".into(),
            models: vec![T3Model { id: ID.into(), name: "Glimmer 1.5 · Local".into(), efforts: vec![], default_effort: None }],
        },
    ];
    let mut split = demo_menu(mtm, |s| {
        setup(s, MenuSection::Agent);
        s.relay_instances = Some(relay.clone());
        s.t3_instances = bg.clone();
        s.settings_value.agent_relay = true;
        s.settings_value.agent_relay_account = Some("opencode_ultra".into());
        // Saved model exists only in background catalog, not in authoritative relay catalog.
        s.settings_value.agent_relay_model = Some("google-ai-plan/gemini-helium".into());
    });
    check("parent label matches relay catalog, never background-only model",
        super::menu::agent_model_line(&split) == "Gemini 4 Neon · OpenCode Ultra",
        super::menu::agent_model_line(&split));
    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let log = sent.clone();
    split.on_action = Box::new(move |a| log.borrow_mut().push(a));
    split.menu_open = true;
    let muse_radio = split.agent_rows.models.iter().find(|(_, p, m)| p == "t3:muse" && m == ID).unwrap().0.clone();
    picker::stage(&mut split, &muse_radio);
    let confirm = split.agent_rows.pending.as_ref().map(|p| p.confirm.clone());
    check("agent stage succeeds when relay_instances differs from t3_instances",
        confirm.is_some() && sent.borrow().is_empty(), String::new());
    if let Some(confirm) = confirm {
        picker::resolve(&mut split, &confirm);
    }
    check("agent confirm emits exact Muse route across differing catalogs",
        sent.borrow().as_slice() == [UiAction::SelectRelayRoute { account: "muse".into(), model: Some(ID.into()) }]
            && split.agent_rows.pending.is_none(),
        format!("{:?}", sent.borrow()));
    // External settings change while staged discards stale pending bar.
    picker::stage(&mut split, &muse_radio);
    let was_pending = split.agent_rows.pending.is_some();
    let mut updated = split.settings_value.clone();
    updated.agent_relay_account = Some("muse".into());
    updated.agent_relay_model = Some(ID.into());
    split.apply(UiUpdate::Settings(updated));
    check("external settings update discards stale pending bar",
        was_pending && split.agent_rows.pending.is_none(), String::new());
}
