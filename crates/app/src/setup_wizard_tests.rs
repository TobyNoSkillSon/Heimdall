//! Setup's app-side rules, against temp folders and fixture T3 Code bundles.
use super::*;
use heimdall_home::Source;
use std::fs;

fn env(user_home: &Path, bundle_id: &str) -> Env {
    Env { user_home: user_home.to_path_buf(), bundle_id: bundle_id.into(), data_override: None, home_override: None }
}

#[test]
fn wizard_first_launch_rule_per_edition() {
    // Before setup was requested: the whole tour from Welcome, in both editions.
    assert_eq!(first_launch(false, false, None, || true), Some(ui::SetupStep::Welcome));
    assert_eq!(first_launch(true, false, None, || false), Some(ui::SetupStep::Welcome));
    // Public: the home step while no home folder was chosen.
    assert_eq!(first_launch(true, true, None, || true), Some(ui::SetupStep::Home));
    assert_eq!(first_launch(true, true, None, || false), None);
    // Personal: never by itself for the legacy profile, and the home question is not even asked.
    assert_eq!(first_launch(false, true, None, || panic!("the personal edition never checks the home choice")), None);
}

#[test]
fn wizard_personal_legacy_profile_needs_a_choice_but_does_not_open_setup() {
    let user = tempfile::tempdir().unwrap();
    fs::create_dir_all(user.path().join("Library/Application Support/Heimdall")).unwrap();
    let loc = heimdall_home::resolve_in(&env(user.path(), heimdall_home::PERSONAL_ID));
    assert_eq!(loc.source, Source::Legacy);
    assert!(loc.needs_choice());
    assert_eq!(first_launch(false, true, None, || loc.needs_choice()), None);
    // Kept as it is: home and data recorded, nothing moved, no question next time.
    home_change::keep_in(&env(user.path(), heimdall_home::PERSONAL_ID), &loc).unwrap();
    let after = heimdall_home::resolve_in(&env(user.path(), heimdall_home::PERSONAL_ID));
    assert_eq!((after.source, &after.data), (Source::Pointer, &loc.data));
    assert!(!after.needs_choice());
}

#[test]
fn wizard_public_fresh_profile_keeps_or_plans_a_move() {
    let user = tempfile::tempdir().unwrap();
    let e = env(user.path(), heimdall_home::PUBLIC_ID);
    let loc = heimdall_home::resolve_in(&e);
    assert_eq!(loc.source, Source::Fresh);
    fs::create_dir_all(&loc.data).unwrap();
    fs::write(loc.data.join("settings.json"), vec![b'x'; 1234]).unwrap();
    // A new folder: the move with its size, waiting for the confirm; nothing written yet.
    let docs = user.path().join("Documents");
    fs::create_dir_all(&docs).unwrap();
    let (plan, state) = choose(&loc, home_change::plan_in(&e, &loc, &docs));
    let shown = state.pending.unwrap();
    assert_eq!((shown.bytes, shown.to_home.file_name().unwrap().to_str().unwrap()), (1234, "Documents"));
    assert!(plan.is_some() && heimdall_home::read_pointer(&e).is_none());
    // A folder that cannot be home: the reason, no plan.
    let (plan, state) = choose(&loc, home_change::plan_in(&e, &loc, &user.path().join("missing")));
    assert!(plan.is_none() && state.error.unwrap().contains("does not exist"));
    // Continue instead: the user's home is the choice.
    home_change::keep_in(&e, &loc).unwrap();
    assert!(!heimdall_home::resolve_in(&e).needs_choice());
}

#[test]
fn wizard_confirmed_move_is_recorded_restarts_and_quits() {
    let user = tempfile::tempdir().unwrap();
    let e = env(user.path(), heimdall_home::PUBLIC_ID);
    let loc = heimdall_home::resolve_in(&e);
    fs::create_dir_all(&loc.data).unwrap();
    fs::write(loc.data.join("settings.json"), b"{}").unwrap();
    let docs = user.path().join("Documents");
    fs::create_dir_all(&docs).unwrap();
    let (plan, _) = choose(&loc, home_change::plan_in(&e, &loc, &docs));
    let to_home = plan.as_ref().unwrap().to_home.clone();
    // Nothing waiting for a confirm: nothing happens.
    assert!(confirm(&loc, None, |_| panic!("nothing to request"), || panic!("nothing to restart")).is_empty());
    let mut restarted = false;
    let updates = confirm(&loc, plan, |home| home_change::request_in(&e, &loc, home), || { restarted = true; Ok(()) });
    // The move is in the pointer for the next start, the fresh copy was started, then the normal Quit.
    assert_eq!(updates, [ui::UiUpdate::Quit]);
    assert!(restarted);
    let pending = heimdall_home::read_pointer(&e).unwrap().pending.unwrap();
    assert_eq!(pending.to_home, to_home);
}

#[test]
fn wizard_failed_restart_shows_in_setup_and_does_not_quit() {
    let user = tempfile::tempdir().unwrap();
    let e = env(user.path(), heimdall_home::PUBLIC_ID);
    let loc = heimdall_home::resolve_in(&e);
    fs::create_dir_all(&loc.data).unwrap();
    let docs = user.path().join("Documents");
    fs::create_dir_all(&docs).unwrap();
    let (plan, _) = choose(&loc, home_change::plan_in(&e, &loc, &docs));
    let updates = confirm(&loc, plan, |home| home_change::request_in(&e, &loc, home), || Err("/tmp/heimdall is not inside an app; start it again by hand.".into()));
    let [ui::UiUpdate::Home(state)] = updates.as_slice() else { panic!("one Home state, no Quit: {updates:?}") };
    assert_eq!(state.error.as_deref(), Some(RESTART_FAILED));
    assert!(state.pending.is_none() && !state.needs_choice);
    // The move stays recorded: it happens at the next start.
    assert!(heimdall_home::read_pointer(&e).unwrap().pending.is_some());
}

#[test]
fn wizard_move_of_a_folder_named_at_launch_is_refused_without_a_restart() {
    let user = tempfile::tempdir().unwrap();
    let lab = user.path().join("lab");
    fs::create_dir_all(&lab).unwrap();
    let e = Env { data_override: Some(lab), ..env(user.path(), heimdall_home::PUBLIC_ID) };
    let loc = heimdall_home::resolve_in(&e);
    assert_eq!(loc.source, Source::Env);
    let docs = user.path().join("Documents");
    fs::create_dir_all(&docs).unwrap();
    let plan = home_change::plan_in(&e, &loc, &docs).ok();
    let updates = confirm(&loc, plan, |home| home_change::request_in(&e, &loc, home), || panic!("a refused move never restarts"));
    let [ui::UiUpdate::Home(state)] = updates.as_slice() else { panic!("{updates:?}") };
    assert!(state.error.as_deref().unwrap().contains("named data folder"));
    assert!(!e.pointer_path().exists());
    // Continue records nothing for it either.
    home_change::keep_in(&e, &loc).unwrap();
    assert!(!e.pointer_path().exists());
}

#[test]
fn wizard_t3_detection_states_from_fixture_bundles() {
    let user = tempfile::tempdir().unwrap();
    let apps = user.path().join("Applications");
    let dirs = vec![apps.clone()];
    let missing = t3_state(&t3::install::detect(user.path(), &dirs), false, ui::T3Install::Idle);
    assert!(missing.found.is_none() && !missing.ready());
    let bundle = |name: &str, version: &str| {
        let app = apps.join(format!("{name}.app"));
        fs::create_dir_all(app.join("Contents")).unwrap();
        fs::write(app.join("Contents/Info.plist"), format!("<plist><dict><key>CFBundleIdentifier</key><string>com.t3tools.t3code</string><key>CFBundleName</key><string>{name}</string><key>CFBundleShortVersionString</key><string>{version}</string></dict></plist>")).unwrap();
    };
    bundle("T3 Code (Alpha)", "0.0.45");
    let old = t3_state(&t3::install::detect(user.path(), &dirs), false, ui::T3Install::Idle);
    assert!(!old.ready() && old.found.as_ref().is_some_and(|a| a.version == "0.0.45"));
    bundle("T3 Code", "0.1.3");
    let found = t3_state(&t3::install::detect(user.path(), &dirs), true, ui::T3Install::Idle);
    assert!(found.ready() && found.connect_allowed);
    assert_eq!(found.found.unwrap().name, "T3 Code");
}

#[test]
fn wizard_t3_consent_gate_per_edition() {
    // Personal: connects as before. Public: only after Setup's Connect.
    assert!(t3_allowed(false, false));
    assert!(!t3_allowed(true, false));
    assert!(t3_allowed(true, true));
    let saved = crate::settings::Settings { t3_connect_allowed: true, ..Default::default() };
    load_consent(&saved);
    assert!(t3_consent().load(Ordering::Acquire));
    load_consent(&crate::settings::Settings::default());
    // ---- t3native ---- the relay-only app waits for Setup's Connect too.
    assert_eq!(t3_consent().load(Ordering::Acquire), !crate::edition::PUBLIC && !crate::edition::RELAY_ONLY);
    // The choice is saved only when made: a default settings file never carries it.
    let json = serde_json::to_string(&crate::settings::Settings::default()).unwrap();
    assert!(!json.contains("t3_connect_allowed"));
}

#[test]
fn wizard_vella_detection_and_install_command() {
    let user = tempfile::tempdir().unwrap();
    let apps = user.path().join("Applications");
    let dirs = vec![apps.clone()];
    assert_eq!(find_vella(&dirs), None);
    let bundle = |name: &str, id: &str| {
        let app = apps.join(format!("{name}.app"));
        fs::create_dir_all(app.join("Contents")).unwrap();
        fs::write(app.join("Contents/Info.plist"), format!("<plist><dict><key>CFBundleIdentifier</key><string>{id}</string><key>CFBundleShortVersionString</key><string>2.1.2</string></dict></plist>")).unwrap();
        app
    };
    // Another app named Vella is not Vella; the bundle ID decides.
    bundle("Vella", "com.example.vella");
    assert_eq!(find_vella(&dirs), None);
    let real = bundle("Vella Dictation", VELLA_ID);
    assert_eq!(find_vella(&dirs), Some(ui::VellaApp { path: real, version: "2.1.2".into() }));
    // Homebrew: the first that exists; none means the page opens instead.
    let brew = user.path().join("brew");
    assert_eq!(find_brew(&[&user.path().join("none"), &brew]), None);
    fs::write(&brew, "").unwrap();
    assert_eq!(find_brew(&[&user.path().join("none"), &brew]), Some(brew.clone()));
    // The command the button runs, built but never run here.
    let command = vella_install_command(&brew);
    assert_eq!(command.get_program(), brew.as_os_str());
    assert_eq!(command.get_args().collect::<Vec<_>>(), ["install", "--cask", "tobynoskillson/tap/vella"]);
}

/// Arsenal: found by its bundle ID with its MCP bridge inside; Homebrew installs its cask (built, never run here); Use it
/// keeps the found bridge's path for Pi's extension, Not now clears it.
#[test]
fn wizard_arsenal_detection_install_command_and_use_it() {
    let user = tempfile::tempdir().unwrap();
    let apps = user.path().join("Applications");
    let dirs = vec![apps.clone()];
    assert_eq!(find_arsenal(&dirs), None);
    let app = apps.join("Arsenal.app");
    fs::create_dir_all(app.join("Contents")).unwrap();
    fs::write(app.join("Contents/Info.plist"), "<plist><dict><key>CFBundleIdentifier</key><string>dev.arsenal.app</string><key>CFBundleShortVersionString</key><string>1.0.2</string></dict></plist>").unwrap();
    assert_eq!(find_arsenal(&dirs), None, "no bridge inside: not an Arsenal Heimdall can use");
    fs::create_dir_all(app.join("Contents/Helpers")).unwrap();
    fs::write(app.join(ARSENAL_BRIDGE), "").unwrap();
    let found = find_arsenal(&dirs).unwrap();
    assert_eq!(found, ui::ArsenalApp { path: app.clone(), version: "1.0.2".into() });
    let command = arsenal_install_command(Path::new("/opt/homebrew/bin/brew"));
    assert_eq!(command.get_args().collect::<Vec<_>>(), ["install", "--cask", "tobynoskillson/tap/arsenal"]);
    let mut s = crate::settings::Settings::default();
    assert!(!set_arsenal(&mut s, true, None), "nothing found: nothing to use");
    assert!(set_arsenal(&mut s, true, Some(&found)));
    assert_eq!(s.arsenal_mcp.as_deref(), Some(app.join("Contents/Helpers/arsenal-mcp").as_path()));
    assert!(!set_arsenal(&mut s, true, Some(&found)), "already on");
    assert!(set_arsenal(&mut s, false, Some(&found)));
    assert_eq!(s.arsenal_mcp, None);
}

/// VM run 5 Nov: a relaunch in the middle of the first Setup reopens it at the step it was on (setup_requested was
/// already true, so before this the window vanished); Done ends that, and a Setup opened later is never resumed.
#[test]
fn wizard_a_relaunch_mid_setup_reopens_it_where_it_was() {
    let mut s = crate::settings::Settings { setup_requested: true, first_run_greeted: Some(false), ..Default::default() };
    s.setup_step = Some(ui::SetupStep::Models.key());
    assert_eq!(resume_step(&s), Some(ui::SetupStep::Models));
    assert_eq!(first_launch(true, true, resume_step(&s), || false), Some(ui::SetupStep::Models));
    assert_eq!(first_launch(false, true, resume_step(&s), || false), Some(ui::SetupStep::Models), "both editions");
    // Done pressed (the greeting due) or greeted: never resumed.
    let done = crate::settings::Settings { first_run_greeting_due: true, ..s.clone() };
    assert_eq!(resume_step(&done), None);
    let greeted = crate::settings::Settings { first_run_greeted: Some(true), ..s.clone() };
    assert_eq!(resume_step(&greeted), None);
    assert!(!setup_unfinished(&greeted));
    for step in ui::SetupStep::ALL {
        assert_eq!(ui::SetupStep::from_key(&step.key()), Some(step));
    }
    assert_eq!(ui::SetupStep::from_key("nonsense"), None);
}

/// Review 5 Nov (merge): quit on Voice or Allow and relaunch, and the downloads never started (only Allow All's
/// launch flag resumed them). Past the page whose Continue starts them, a launch resumes them too.
#[test]
fn a_launch_past_model_consent_resumes_the_downloads() {
    let at = |step: Option<&str>| crate::settings::Settings { setup_requested: false, setup_step: step.map(Into::into), ..Default::default() };
    assert!(!downloads_wanted(&at(None)) && !downloads_wanted(&at(Some("welcome"))) && !downloads_wanted(&at(Some("decider"))));
    assert_eq!(downloads_wanted(&at(Some("voice"))), !crate::edition::PUBLIC);
    for step in ["permissions", "microphone", "models"] { assert!(downloads_wanted(&at(Some(step))), "{step}"); }
    assert!(downloads_wanted(&crate::settings::Settings { setup_requested: true, ..at(None) }), "after Allow All");
    assert!(!past_model_consent(Some("not-a-step")));
}

// ---- t3native ----
fn order() -> Vec<String> { agent::emergency::default_order() }
fn ids(list: &[&str]) -> Vec<String> { list.iter().map(|s| s.to_string()).collect() }

/// Review 20 Nov (F10): the harness Setup requires is the one the relay starts on.
#[test]
fn the_relays_harness_is_the_picked_accounts_else_the_first_in_relay_order() {
    // Nothing known yet: Claude Code, first in the default order.
    assert_eq!(relay_harness(None, &order(), &[]), Some("claude"));
    // T3 lists Claude accounts: Claude Code; only Codex: Codex (Automatic falls through the order).
    assert_eq!(relay_harness(None, &order(), &ids(&["claudeAgent_2", "codex"])), Some("claude"));
    assert_eq!(relay_harness(None, &order(), &ids(&["codex", "grok"])), Some("codex"));
    assert_eq!(relay_harness(None, &order(), &ids(&["grok"])), Some("grok"), "`*`: T3's first other account");
    // ---- pub1204 custom ---- OpenCode has its row now (the Custom provider runs there).
    assert_eq!(relay_harness(None, &order(), &ids(&["opencode"])), Some("opencode"), "`*`: OpenCode, T3's only account");
    assert_eq!(relay_harness(None, &order(), &ids(&["cursor"])), None, "a harness Setup has no row for");
    // The picked account leads, while T3 lists it (or nothing is known).
    assert_eq!(relay_harness(Some("codex"), &order(), &[]), Some("codex"));
    assert_eq!(relay_harness(Some("codex"), &order(), &ids(&["claudeAgent", "codex"])), Some("codex"));
    assert_eq!(relay_harness(Some("codex"), &order(), &ids(&["claudeAgent"])), Some("claude"), "a picked account T3 no longer lists");
    // Toby's own order, a driver left out.
    assert_eq!(relay_harness(None, &ids(&["-claude", "*"]), &ids(&["claudeAgent", "grok"])), Some("grok"));
}

/// Review 20 Nov (F11, F15): the line under the harness card says why Continue waits, or what Write failed on.
#[test]
fn connect_t3_codes_line_says_why_continue_waits() {
    let row = |id: &str, label: &str, written: bool| ui::HarnessMcpRow { id: id.into(), label: label.into(), written, command: String::new() };
    let app = ui::T3App { path: "/Applications/T3 Code.app".into(), name: "T3 Code".into(), version: "0.1.3".into(), supports_v2: true };
    let mut s = ui::T3Setup { found: Some(app), connect_allowed: true, harness_mcp: vec![row("claude", "Claude Code", false), row("codex", "Codex", true)], relay_harness: Some("claude".into()), ..Default::default() };
    assert_eq!(t3_note(&s, None).as_deref(), Some("Heimdall\u{2019}s agent runs on Claude Code first: write its entry there."));
    assert_eq!(t3_note(&s, Some("Codex not written: denied")).as_deref(), Some("Codex not written: denied"), "a failed Write first");
    s.unanswered = true;
    assert!(t3_note(&s, None).is_some_and(|n| n.contains("Waiting for T3 Code")));
    s.unanswered = false;
    s.harness_mcp[0].written = true;
    assert_eq!(t3_note(&s, None), None, "nothing waits");
    s.connect_allowed = false;
    s.harness_mcp[0].written = false;
    assert_eq!(t3_note(&s, None), None, "before Connect the rows say it all");
}

/// Review 20 Nov (F09): Heimdall T3's agent is on when its first Setup finishes; a later Done keeps an Off.
#[test]
fn t3_setup_done_turns_the_agent_on_once() {
    assert!(t3_agent_on_at_done(true, true, true));
    assert!(!t3_agent_on_at_done(true, false, true), "a later Setup's Done keeps the Off chosen since");
    assert!(!t3_agent_on_at_done(true, true, false), "already on");
    assert!(!t3_agent_on_at_done(false, true, true), "the other editions as before");
    // The first finish is the Done before the greeting was marked due, on a profile never greeted.
    let fresh = crate::settings::Settings::default();
    assert!(setup_unfinished(&fresh) && fresh.dry_run, "a fresh profile: Setup unfinished, the agent off");
    let done = crate::settings::Settings { first_run_greeting_due: true, ..Default::default() };
    assert!(!setup_unfinished(&done));
}

/// Review 20 Nov (F13): the entry carries `--data-dir` unless the folder is the one the CLI finds alone, judged without
/// this run's `--data-dir`; a build that is not installed never writes its own CLI into a harness's config.
#[test]
fn the_entrys_folder_is_judged_without_this_runs_data_dir_and_a_build_never_writes() {
    let user = tempfile::tempdir().unwrap();
    let mut e = env(user.path(), heimdall_home::T3_ID);
    e.data_override = Some(user.path().join("lab"));
    assert_eq!(edition_default_data(e), user.path().join(heimdall_home::T3_DATA));
    // This test binary is no installed bundle: Write refuses and touches nothing.
    fs::create_dir_all(user.path().join(".codex")).unwrap();
    fs::write(user.path().join(".codex/config.toml"), "model = \"x\"\n").unwrap();
    assert_eq!(write_harness_mcp(user.path(), &user.path().join("data"), "codex"), Err(WRITE_NOT_INSTALLED.to_string()));
    assert_eq!(fs::read_to_string(user.path().join(".codex/config.toml")).unwrap(), "model = \"x\"\n");
    // The write itself, given an installed CLI.
    let entry = heimdall_emergency::harness::McpEntry { cli: "/Applications/Heimdall T3.app/Contents/MacOS/heimdall-emergency".into(), data: user.path().join("data"), default_data: false };
    assert_eq!(write_harness_mcp_with(user.path(), &user.path().join("data"), "codex", entry.clone()), Ok(()));
    let setup = heimdall_emergency::harness::Setup { user: user.path(), hook_command: None, backups: None, mcp: Some(entry) };
    assert!(heimdall_emergency::harness::mcp_written(&setup, "codex"));
    assert!(write_harness_mcp_with(user.path(), &user.path().join("data"), "grok", setup.mcp.clone().unwrap()).is_err_and(|e| e.contains("not installed")));
}

/// Foster item 8 (3 Dec): while Homebrew installs, Setup shows its steps (updating itself, downloading with its share,
/// installing, moving into Applications), not one fixed line.
#[test]
fn homebrews_steps_show_while_it_installs() {
    assert_eq!(brew_stage("==> Auto-updating Homebrew...", "Arsenal").as_deref(), Some("Updating Homebrew\u{2026}"));
    assert_eq!(brew_stage("==> Downloading https://github.com/TobyNoSkillSon/Arsenal/releases/download/v1.0.2/Arsenal.zip", "Arsenal").as_deref(), Some("Downloading Arsenal\u{2026}"));
    assert_eq!(brew_stage("######################################################################### 45.6%", "Arsenal").as_deref(), Some("Downloading Arsenal\u{2026} 46%"));
    assert_eq!(brew_stage("==> Installing Cask arsenal", "Arsenal").as_deref(), Some("Installing Arsenal\u{2026}"));
    assert_eq!(brew_stage("==> Moving App 'Arsenal.app' to '/Applications/Arsenal.app'", "Arsenal").as_deref(), Some("Moving Arsenal to Applications\u{2026}"));
    assert_eq!(brew_stage("arsenal was successfully installed!", "Arsenal").as_deref(), Some("Arsenal is installed"));
    assert_eq!(brew_stage("Warning: some note", "Arsenal"), None);
    // A fake brew: its steps arrive in order, each once, from stdout and stderr, curl's \r updates included.
    let mut fake = std::process::Command::new("/bin/sh");
    fake.args(["-c", "echo '==> Downloading https://x/a.zip'; printf '##### 10.0%%\\r##### 10.0%%\\r########## 90.0%%\\n'; echo '==> Installing Cask arsenal' >&2; echo 'Error-free' >&2; exit 0"]);
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let s2 = seen.clone();
    let (status, stderr) = run_brew(fake, "Arsenal", move |s| s2.lock().unwrap().push(s)).unwrap();
    assert!(status.success() && stderr.contains("Installing Cask"));
    let seen = seen.lock().unwrap().clone();
    let pos = |t: &str| seen.iter().position(|s| s == t).unwrap_or_else(|| panic!("{t} in {seen:?}"));
    assert!(pos("Downloading Arsenal\u{2026}") < pos("Downloading Arsenal\u{2026} 10%") && pos("Downloading Arsenal\u{2026} 10%") < pos("Downloading Arsenal\u{2026} 90%"));
    assert_eq!(seen.iter().filter(|s| s.as_str() == "Downloading Arsenal\u{2026} 10%").count(), 1, "a repeated step is shown once");
    assert!(seen.contains(&"Installing Arsenal\u{2026}".to_string()));
}

// ---- pub1204 setup ----
fn tool(dir: &Path, name: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(dir).unwrap();
    let p = dir.join(name);
    fs::write(&p, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
}

/// Toby, 4 Dec: Setup picks up the coding agents already installed, the way T3 Code finds them: each driver's default
/// instance and those in `providerInstances`, unless off, whose binary runs (its `binaryPath`, else the driver's own
/// command on T3's cached login PATH or the given PATH); Antigravity and managed Codex are T3's own downloads.
#[test]
fn setup_finds_the_coding_agents_t3_code_finds() {
    let user = tempfile::tempdir().unwrap();
    let u = user.path();
    let nothing = std::ffi::OsString::from(u.join("empty-path"));
    assert!(t3_harnesses(u, Some(&nothing)).is_empty(), "no T3 settings, nothing on PATH");
    // Claude Code on the PATH T3 Code cached from the login shell.
    tool(&u.join("shell-bin"), "claude");
    fs::create_dir_all(u.join(".t3/userdata")).unwrap();
    fs::write(u.join(".t3/userdata/shell-environment-cache.json"), serde_json::json!({"version": 1, "environment": {"PATH": u.join("shell-bin")}}).to_string()).unwrap();
    assert_eq!(t3_harnesses(u, Some(&nothing)), vec!["claude"]);
    // Codex on the process PATH; Grok at the path its instance names; OpenCode installed but turned off in T3.
    tool(&u.join("proc-bin"), "codex");
    tool(&u.join("proc-bin"), "opencode");
    tool(&u.join("tools/grok-cli"), "grok-x");
    fs::write(u.join(".t3/userdata/settings.json"), serde_json::json!({
        "providerInstances": {
            "grok": {"driver": "grok", "enabled": true, "config": {"binaryPath": u.join("tools/grok-cli/grok-x")}},
        },
        "providers": {"opencode": {"enabled": false}},
    }).to_string()).unwrap();
    let path = std::ffi::OsString::from(u.join("proc-bin"));
    assert_eq!(t3_harnesses(u, Some(&path)), vec!["claude", "codex", "grok"]);
    // An explicit instance under the driver's own id replaces the default one: off, so Claude Code is not found.
    fs::write(u.join(".t3/userdata/settings.json"), serde_json::json!({
        "providerInstances": {"claudeAgent": {"driver": "claudeAgent", "enabled": false}},
    }).to_string()).unwrap();
    assert_eq!(t3_harnesses(u, Some(&path)), vec!["codex", "opencode"]);
    // A second Claude instance that is on finds it again; a binary path that does not run does not count.
    fs::write(u.join(".t3/userdata/settings.json"), serde_json::json!({
        "providerInstances": {
            "claudeAgent": {"driver": "claudeAgent", "enabled": false},
            "claudeAgent_2": {"driver": "claudeAgent", "config": {"homePath": "~/.claude-2"}},
            "grok": {"driver": "grok", "config": {"binaryPath": "~/nowhere/grok"}},
        },
    }).to_string()).unwrap();
    assert_eq!(t3_harnesses(u, Some(&path)), vec!["claude", "codex", "opencode"]);
    // Antigravity: T3's own runtime; Codex set up by T3 Code: its own download, whatever is on PATH.
    fs::create_dir_all(u.join(".t3/tools/antigravity-acp/darwin-arm64")).unwrap();
    fs::write(u.join(".t3/userdata/settings.json"), serde_json::json!({"providers": {"codex": {"setupMode": "managed"}}}).to_string()).unwrap();
    assert_eq!(t3_harnesses(u, Some(&path)), vec!["claude", "antigravity", "opencode"], "managed Codex not downloaded yet");
    fs::create_dir_all(u.join(".t3/tools/codex")).unwrap();
    assert_eq!(t3_harnesses(u, Some(&path)), vec!["claude", "codex", "antigravity", "opencode"]);
}

/// VM run A of 0.2.0 (2 Dec): Setup said there was no agent at a moment its entry was simply one page away. Connect is
/// the consent: each harness found whose entry is missing is written then, once, and a failure is shown once.
#[test]
fn connect_writes_every_missing_entry_once() {
    let row = |id: &str, label: &str, written: bool| ui::HarnessMcpRow { id: id.into(), label: label.into(), written, command: String::new() };
    let rows = vec![row("claude", "Claude Code", false), row("codex", "Codex", true), row("grok", "Grok", false)];
    let mut tried = vec![];
    let mut wrote = vec![];
    let failed = write_missing(&rows, &mut tried, |id| { wrote.push(id.to_string()); if id == "grok" { Err("denied".into()) } else { Ok(()) } });
    assert_eq!(wrote, ["claude", "grok"], "the written one is left alone");
    assert_eq!(failed, Some(("grok".into(), "Grok not written: denied".into())));
    // The next poll tries nothing again; a harness found since is written.
    let mut again = vec![];
    let rows = vec![row("claude", "Claude Code", true), row("grok", "Grok", false), row("opencode", "OpenCode", false)];
    assert_eq!(write_missing(&rows, &mut tried, |id| { again.push(id.to_string()); Ok(()) }), None);
    assert_eq!(again, ["opencode"]);
}

/// With no coding agent found, Continue waits and the page says what to do.
#[test]
fn connect_t3_code_says_so_when_no_coding_agent_is_found() {
    let app = ui::T3App { path: "/Applications/T3 Code.app".into(), name: "T3 Code".into(), version: "0.1.3".into(), supports_v2: true };
    let s = ui::T3Setup { found: Some(app), connect_allowed: true, ..Default::default() };
    assert_eq!(t3_note(&s, None).as_deref(), Some(NO_HARNESS));
    assert_eq!(t3_note(&ui::T3Setup { connect_allowed: false, ..s.clone() }, None), None, "before Connect");
}

/// Homebrew 7 refuses casks from an untrusted tap, so both installs trust the tap first: run against a fake `brew` that
/// logs its arguments. An old Homebrew without `trust` still installs; any other trust failure stops before installing.
#[test]
fn installs_trust_the_tap_first() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let brew = dir.path().join("brew");
    let fake = |trust: &str| {
        fs::write(&brew, format!("#!/bin/sh\necho \"$*\" >> '{}'\nif [ \"$1\" = trust ]; then {trust}; fi\nexit 0\n", log.display())).unwrap();
        fs::set_permissions(&brew, fs::Permissions::from_mode(0o755)).unwrap();
        let _ = fs::remove_file(&log);
    };
    assert_eq!(tap_trust_command(&brew).get_args().collect::<Vec<_>>(), ["trust", "--tap", "tobynoskillson/tap"]);
    for (install, cask) in [(vella_install_command(&brew), VELLA_CASK), (arsenal_install_command(&brew), ARSENAL_CASK)] {
        fake("exit 0");
        let (status, _) = install_from_tap(&brew, install, "App", |_| {}).unwrap();
        assert!(status.success());
        assert_eq!(fs::read_to_string(&log).unwrap(), format!("trust --tap tobynoskillson/tap\ninstall --cask {cask}\n"));
    }
    // Homebrew before 7: no `trust`, every tap loads; the install runs.
    fake("echo 'Error: Invalid usage: Unknown command: brew trust' >&2; exit 1");
    let (status, _) = install_from_tap(&brew, vella_install_command(&brew), "Vella", |_| {}).unwrap();
    assert!(status.success());
    assert_eq!(fs::read_to_string(&log).unwrap(), format!("trust --tap tobynoskillson/tap\ninstall --cask {VELLA_CASK}\n"));
    // Trust itself failed: its error comes back and nothing is installed.
    fake("echo 'Error: Permission denied @ rb_sysopen - trust.json' >&2; exit 1");
    let (status, err) = install_from_tap(&brew, arsenal_install_command(&brew), "Arsenal", |_| {}).unwrap();
    assert!(!status.success());
    assert!(err.contains("Permission denied"), "{err}");
    assert_eq!(fs::read_to_string(&log).unwrap(), "trust --tap tobynoskillson/tap\n");
}

// ---- public-t3 (t3pub/edition, 28 Nov) ----
/// No agent account in T3 Code: the line names what to sign in to (T3's own unusable agents, else the ones it runs) and
/// says Heimdall goes on.
#[test]
fn public_t3_no_account_line_names_what_to_sign_in_to() {
    let line = no_account_line(&[]);
    assert_eq!(line, "Sign in to Claude Code, Codex, Grok or Antigravity in T3 Code. Heimdall keeps listening meanwhile.");
    assert!(no_account_line(&["Claude".into()]).starts_with("Sign in to Claude in T3 Code."));
    assert!(no_account_line(&["Claude".into(), "Codex".into(), "Grok".into()]).starts_with("Sign in to Claude, Codex or Grok in T3 Code."));
}

/// The update's one-page Setup: only the relay-only public edition, only a finished first Setup (alpha.2's), only until
/// Connect T3 Code was done.
#[test]
fn public_t3_update_setup_opens_once_for_a_finished_profile() {
    let mut s = crate::settings::Settings::default();
    s.first_run_greeted = Some(true);
    assert!(update_setup_due(true, &s));
    assert!(!update_setup_due(false, &s), "the personal edition and Heimdall T3 never");
    s.relay_setup_done = true;
    assert!(!update_setup_due(true, &s), "done once");
    let mut fresh = crate::settings::Settings::default();
    fresh.first_run_greeted = Some(false);
    assert!(!update_setup_due(true, &fresh), "a first Setup still running shows the whole tour instead");
}

/// `relay_setup_done` is written only once true: alpha.2's and Heimdall T3's files never gain the key from it.
#[test]
fn public_t3_relay_setup_done_is_written_only_when_true() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("settings.json");
    let mut s = crate::settings::Settings::default();
    s.save(&path).unwrap();
    assert!(!fs::read_to_string(&path).unwrap().contains("relay_setup_done"));
    s.relay_setup_done = true;
    s.save(&path).unwrap();
    assert!(crate::settings::Settings::load_and_migrate(&path).unwrap().relay_setup_done);
}

/// A pairing this build cannot read asks for Connect again and says why a click did not pair; otherwise no line.
#[test]
fn public_t3_pairing_line_says_why_connect_is_asked_again() {
    assert!(pairing_line(true, None).unwrap().ends_with("Connect again."));
    assert_eq!(pairing_line(true, Some("T3 CLI timed out".into())).unwrap(), "T3 Code did not connect: T3 CLI timed out");
    assert_eq!(pairing_line(false, Some("old".into())), None);
}

/// Connect T3 Code comes before the listening page in the public relay-only order, so reaching it starts no download.
#[test]
fn public_t3_downloads_start_after_model_consent_in_this_editions_order() {
    if crate::edition::PUBLIC && crate::edition::RELAY_ONLY { assert!(!past_model_consent(Some("t3"))); }
    assert!(!past_model_consent(Some("decider")));
    assert_eq!(past_model_consent(Some("voice")), !crate::edition::PUBLIC);
}

/// Review of the 0.2.0 merge (4 Dec): an alpha.2 profile carries `t3_connect_allowed`, so the update's Connect page was
/// connected at once and its poll wrote Heimdall's entry into every coding agent with no click. In the public edition
/// only this version's Connect, Write or Set Up (`relay_entries_allowed`) lets the page write; elsewhere the connection
/// alone, as main has it. Nothing is written before T3 Code is connected, or outside the relay-only app.
#[test]
fn connect_page_writes_without_a_click_only_on_this_versions_consent() {
    assert!(!auto_write_allowed(true, true, true, false), "public, alpha.2's carried Connect: no write");
    assert!(auto_write_allowed(true, true, true, true), "public, after this version's click");
    assert!(auto_write_allowed(true, false, true, false), "Heimdall T3: Connect is the consent");
    assert!(!auto_write_allowed(true, true, false, true) && !auto_write_allowed(true, false, false, true), "not connected");
    assert!(!auto_write_allowed(false, false, true, true), "the personal edition has no Connect step");
}

/// ---- pub1204 custom ---- Setup's own-server row names the host and port, never the path, a key or a login.
#[test]
fn the_custom_row_names_only_the_servers_host() {
    assert_eq!(custom_host("http://127.0.0.1:8766/v1"), "127.0.0.1:8766");
    assert_eq!(custom_host("https://user:secret@example.com/v1?x=1"), "example.com");
    assert_eq!(custom_host("llm.example.com:8080/v1"), "llm.example.com:8080");
}

/// ---- agent install ---- A fresh profile the user's agent set up keeps its home (the pointer written, as Setup's Keep),
/// so the first launch opens no home page; a profile Setup set up, or one whose home is chosen, is left alone.
#[test]
fn an_agent_install_keeps_its_fresh_home() {
    let dir = tempfile::tempdir().unwrap();
    let env = heimdall_home::Env { user_home: dir.path().to_path_buf(), bundle_id: heimdall_home::PUBLIC_ID.into(), data_override: None, home_override: None };
    let fresh = heimdall_home::resolve_in(&env);
    assert!(fresh.needs_choice());
    let mut s = crate::settings::Settings::default();
    assert!(!agent_keeps_home(&s, &env, &fresh), "not the agent's install: Setup asks");
    assert!(heimdall_home::read_pointer(&env).is_none());
    s.setup_by_agent = true;
    assert!(agent_keeps_home(&s, &env, &fresh));
    assert_eq!(heimdall_home::read_pointer(&env).map(|p| p.home), Some(dir.path().to_path_buf()));
    let chosen = heimdall_home::resolve_in(&env);
    assert!(!chosen.needs_choice() && !agent_keeps_home(&s, &env, &chosen), "chosen now: nothing more");
}

#[cfg(feature = "public")]
#[test]
fn silent_skip_defers_downloads_until_listening_is_requested() {
    let mut settings = crate::settings::Settings { setup_step: Some("permissions".into()), setup_requested: false, ..Default::default() };
    settings.speech_voice.apply(&ui::speech_voice::SpeechVoiceAction::SetLocal(ui::speech_voice::LocalVoice::None));
    assert!(!downloads_wanted(&settings));
    settings.setup_requested = true;
    assert!(downloads_wanted(&settings));
}
