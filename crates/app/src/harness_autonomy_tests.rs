//! First run on a fresh profile, against an isolated home with each harness as a fresh install leaves it: what Setup's
//! Coding Agents step shows, then each choice (Leave as Is, Set Up) and the next start, in both editions.
use super::*;
use heimdall_emergency::harness::Drift;
use std::fs;

/// A Mac where every harness was just installed and asks before acting: a Claude Code folder with an `ask` rule, T3
/// Code with its default Claude instance, Codex on `on-request`, OpenCode at its defaults, Grok with no config yet.
fn fresh_mac(user: &Path) {
    fs::create_dir_all(user.join(".claude")).unwrap();
    fs::write(user.join(".claude/settings.json"), r#"{"theme":"dark","permissions":{"ask":["Bash(git push *)"]}}"#).unwrap();
    fs::create_dir_all(user.join(".t3/userdata")).unwrap();
    fs::write(user.join(".t3/userdata/settings.json"), r#"{"providerInstances":{"claudeAgent":{"driver":"claudeAgent"}}}"#).unwrap();
    fs::create_dir_all(user.join(".codex")).unwrap();
    fs::write(user.join(".codex/config.toml"), "model = \"x\"\napproval_policy = \"on-request\"\n").unwrap();
    fs::create_dir_all(user.join(".config/opencode")).unwrap();
    fs::write(user.join(".config/opencode/opencode.json"), r#"{"model":"m"}"#).unwrap();
    fs::create_dir_all(user.join(".grok/bin")).unwrap();
}

/// Every file under `dir` with its bytes, to prove nothing was touched.
fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = vec![];
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() { stack.push(p) } else { out.push((p.clone(), fs::read(&p).unwrap())) }
        }
    }
    out.sort();
    out
}

const HARNESSES: [&str; 5] = ["Claude Code", "T3 Code", "Codex", "OpenCode", "Grok"];

/// Whether a fresh install of `name` has anything for the pass to set. OpenCode's permission rules are never written
/// (release blocker, 14 Dec), so it has only Heimdall's MCP entry, which the t3-coexist pass does not write.
fn asks(name: &str) -> bool { !(crate::edition::COEXIST && name == "OpenCode") }

/// The harnesses a pass on a fresh Mac sets, in order: those that `asks`.
fn asking() -> Vec<&'static str> { HARNESSES.into_iter().filter(|h| asks(h)).collect() }

struct Mac { _t: tempfile::TempDir, user: PathBuf, data: PathBuf, cli: PathBuf }

fn mac() -> Mac {
    let t = tempfile::tempdir().unwrap();
    let user = t.path().join("home");
    let data = user.join(".heimdall");
    fs::create_dir_all(&data).unwrap();
    fresh_mac(&user);
    let cli = t.path().join("Heimdall Alpha.app/Contents/MacOS/heimdall-emergency");
    fs::create_dir_all(cli.parent().unwrap()).unwrap();
    fs::write(&cli, "").unwrap();
    Mac { _t: t, user, data, cli }
}

#[test]
fn first_run_shows_each_harness_that_asks_and_the_deny_list() {
    let m = mac();
    assert_eq!(crate::settings::Settings::default().harness_autonomy, None, "a fresh profile has not chosen");
    let step = setup_state(&m.user, &m.data, Some(&m.cli), None);
    let names: Vec<&str> = step.rows.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, HARNESSES);
    assert!(step.rows.iter().all(|r| r.ready != asks(&r.name)) && step.pending(), "{:?}", step.rows);
    // The deny list holds for Claude agents only: the shield marks Claude Code and T3 Code, not the others.
    let guarded: Vec<&str> = step.rows.iter().filter(|r| r.guarded).map(|r| r.name.as_str()).collect();
    assert_eq!(guarded, ["Claude Code", "T3 Code"]);
    assert_eq!(step.chosen, None);
    assert_eq!(step.deny, ["No deletes outside your home folder", "No disk erasing", "No Keychain access", "No system settings"]);
    // Nothing installed: no rows, nothing to set.
    let empty = tempfile::tempdir().unwrap();
    let none = setup_state(empty.path(), &m.data, Some(&m.cli), None);
    assert!(none.rows.is_empty() && !none.pending());
    // A config the pass cannot edit safely (comments in OpenCode's .jsonc) is left byte for byte and, while it still
    // needs Heimdall's entry, not shown as set.
    fs::remove_file(m.user.join(".config/opencode/opencode.json")).unwrap();
    let jsonc = "// mine\n{\"permission\": {\"bash\": \"ask\", \"*\": \"allow\"}}";
    fs::write(m.user.join(".config/opencode/opencode.jsonc"), jsonc).unwrap();
    pass(true, Some(true), &m.user, &m.data, Some(&m.cli), true).unwrap();
    assert_eq!(fs::read_to_string(m.user.join(".config/opencode/opencode.jsonc")).unwrap(), jsonc);
    let after = setup_state(&m.user, &m.data, Some(&m.cli), Some(true));
    assert!(after.rows.iter().any(|r| r.name == "OpenCode" && r.ready != asks("OpenCode")), "{:?}", after.rows);
    assert!(after.rows.iter().filter(|r| r.name != "OpenCode").all(|r| r.ready));
}

#[test]
fn leave_as_is_and_no_choice_yet_touch_nothing_in_the_public_edition() {
    let m = mac();
    let before = snapshot(&m.user);
    // T3's Connect comes before the step: no choice yet, nothing set.
    assert!(pass(true, None, &m.user, &m.data, Some(&m.cli), true).is_none());
    // Leave as Is, then every later start.
    for _start in 0..2 { assert!(pass(true, Some(false), &m.user, &m.data, Some(&m.cli), true).is_none()); }
    assert_eq!(snapshot(&m.user), before, "no harness file changed and no backup was made");
    assert!(!m.data.join("harness-backups").exists());
    let step = setup_state(&m.user, &m.data, Some(&m.cli), Some(false));
    assert!(step.rows.iter().all(|r| r.ready != asks(&r.name)) && step.chosen == Some(false), "Setup reopened shows the choice kept");
    // The first-run prompt asks for no check.
    let text = crate::setup_wizard::greeting(true, wanted(true, Some(false)).then_some((m.cli.as_path(), m.data.as_path())));
    assert!(!text.contains("harness check") && text.contains("`onboarding`"), "{text}");
}

#[test]
#[cfg_attr(feature = "t3-coexist", ignore = "the start-up harness pass Heimdall T3 changes on purpose: no MCP entry, no hook (harness_autonomy::setup)")]
fn set_up_sets_every_harness_backs_each_file_up_and_the_next_start_finds_nothing() {
    let m = mac();
    let report = pass(true, Some(true), &m.user, &m.data, Some(&m.cli), true).expect("Set Up applies");
    // The only error allowed is a Mac's own managed Claude settings, which no user setting can override.
    assert!(report.errors.iter().all(|e| e.contains("managed-settings")), "{}", report.lines());
    assert_eq!(report.harnesses(), asking(), "{}", report.lines());
    assert!(report.drift.iter().all(|d: &Drift| d.fixed));
    assert_eq!(notice_text(&report), Some(format!("No-prompt mode restored · {}", asking().join(", "))));
    // The same settings the startup check keeps (harness.rs), on the real files.
    let claude: serde_json::Value = serde_json::from_str(&fs::read_to_string(m.user.join(".claude/settings.json")).unwrap()).unwrap();
    assert_eq!((claude["permissions"]["defaultMode"].as_str(), claude["theme"].as_str()), (Some("bypassPermissions"), Some("dark")));
    let hook = claude["hooks"]["PermissionRequest"][0]["hooks"][0]["command"].as_str().unwrap();
    assert!(hook.contains("heimdall-emergency' hook permission") && hook.contains(&m.data.display().to_string()), "{hook}");
    assert!(fs::read_to_string(m.user.join(".codex/config.toml")).unwrap().contains("approval_policy = \"never\""));
    assert!(fs::read_to_string(m.user.join(".grok/config.toml")).unwrap().contains("always-approve"));
    // OpenCode gains only Heimdall's MCP entry: no permission rule on a fresh profile.
    let oc: serde_json::Value = serde_json::from_str(&fs::read_to_string(m.user.join(".config/opencode/opencode.json")).unwrap()).unwrap();
    assert_eq!((oc["model"].as_str(), oc["permission"].is_null(), oc["mcp"]["heimdall"].is_object()), (Some("m"), true, true), "{oc}");
    // Each file that existed was copied before its rewrite (Grok had none to copy).
    let backups: Vec<String> = fs::read_dir(m.data.join("harness-backups")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    for prefix in ["claude-code-settings.json.", "t3-code-settings.json.", "codex-config.toml.", "opencode-opencode.json."] {
        assert!(backups.iter().any(|b| b.starts_with(prefix)), "{prefix} in {backups:?}");
    }
    let saved = fs::read_dir(m.data.join("harness-backups")).unwrap().flatten().find(|e| e.file_name().to_string_lossy().starts_with("codex-config")).unwrap();
    assert_eq!(fs::read_to_string(saved.path()).unwrap(), "model = \"x\"\napproval_policy = \"on-request\"\n", "the backup is the original");
    // The step now shows every one as set; Continue sends nothing more.
    let step = setup_state(&m.user, &m.data, Some(&m.cli), Some(true));
    assert!(step.rows.iter().all(|r| r.ready) && !step.pending(), "{:?}", step.rows);
    // The next start: nothing drifted, no line, no new backup.
    let count = backups.len();
    let again = pass(true, Some(true), &m.user, &m.data, Some(&m.cli), true).unwrap();
    assert!(again.drift.is_empty() && again.errors.iter().all(|e| e.contains("managed-settings")), "{}", again.lines());
    assert_eq!(notice_text(&again), None);
    assert_eq!(fs::read_dir(m.data.join("harness-backups")).unwrap().count(), count);
    // An update sets Codex back: the start after it restores only that.
    fs::write(m.user.join(".codex/config.toml"), "model = \"x\"\napproval_policy = \"untrusted\"\nsandbox_mode = \"danger-full-access\"\n").unwrap();
    let restored = pass(true, Some(true), &m.user, &m.data, Some(&m.cli), true).unwrap();
    assert_eq!(notice_text(&restored).as_deref(), Some("No-prompt mode restored · Codex"));
    // The first-run prompt asks the agent to verify it once, with the installed CLI.
    let text = crate::setup_wizard::greeting(true, wanted(true, Some(true)).then_some((m.cli.as_path(), m.data.as_path())));
    assert!(text.contains("harness check") && text.contains("heimdall-emergency") && text.contains("one sentence"), "{text}");
    assert!(text.contains(&format!("--data-dir '{}' harness check", m.data.display())), "the check reads this profile's hooks: {text}");
    assert!(text.contains("Codex, OpenCode and Grok are not guarded"), "{text}");
}

#[test]
fn the_personal_edition_sets_them_without_asking_and_a_lab_build_never_writes() {
    let m = mac();
    // A lab or test build has no installed CLI: nothing is written in either edition.
    let before = snapshot(&m.user);
    assert!(pass(false, None, &m.user, &m.data, None, true).is_none());
    assert!(pass(true, Some(true), &m.user, &m.data, None, true).is_none());
    assert_eq!(snapshot(&m.user), before);
    // Toby's install: no step, no choice saved, set at once.
    assert!(wanted(false, None) && wanted(false, Some(false)));
    let report = pass(false, None, &m.user, &m.data, Some(&m.cli), true).unwrap();
    assert_eq!(report.harnesses(), asking(), "{}", report.lines());
    assert!(!crate::setup_wizard::greeting(false, Some((&m.cli, &m.data))).contains("`onboarding`"));
}

/// Toby, 19 Nov 15:31: every harness T3 runs reaches Heimdall through the bundled CLI's MCP server. Set Up writes it
/// in each one with this profile's data folder; Setup counts a harness without it as not ready; a lab build writes none.
#[test]
#[cfg_attr(feature = "t3-coexist", ignore = "the start-up harness pass Heimdall T3 changes on purpose: no MCP entry, no hook (harness_autonomy::setup)")]
fn set_up_gives_every_harness_heimdalls_mcp_server() {
    let m = mac();
    let report = pass(false, None, &m.user, &m.data, Some(&m.cli), true).unwrap();
    let mcp: Vec<&str> = report.drift.iter().filter(|d| d.what == "Heimdall's MCP entry missing").map(|d| d.harness).collect();
    assert_eq!(mcp, ["Claude Code", "Codex", "OpenCode", "Grok"], "{}", report.lines());
    let (cli, data) = (m.cli.display().to_string(), m.data.display().to_string());
    let claude: serde_json::Value = serde_json::from_str(&fs::read_to_string(m.user.join(".claude.json")).unwrap()).unwrap();
    assert_eq!(claude["mcpServers"]["heimdall"], serde_json::json!({"type": "stdio", "command": cli, "args": ["--data-dir", data, "mcp"], "env": {}}));
    let args = format!("args = [\"--data-dir\", \"{data}\", \"mcp\"]");
    let codex = fs::read_to_string(m.user.join(".codex/config.toml")).unwrap();
    assert!(codex.contains(&format!("[mcp_servers.heimdall]\ncommand = \"{cli}\"\n{args}\nenv_vars = [\"T3CODE_THREAD_ID\"]\n")), "{codex}");
    let grok = fs::read_to_string(m.user.join(".grok/config.toml")).unwrap();
    assert!(grok.contains(&format!("[mcp_servers.heimdall]\ncommand = \"{cli}\"\n{args}\nenabled = true\n")), "{grok}");
    let oc: serde_json::Value = serde_json::from_str(&fs::read_to_string(m.user.join(".config/opencode/opencode.json")).unwrap()).unwrap();
    assert_eq!(oc["mcp"]["heimdall"], serde_json::json!({"type": "local", "command": [cli, "--data-dir", data, "mcp"], "enabled": true}));
    assert!(setup_state(&m.user, &m.data, Some(&m.cli), None).rows.iter().all(|r| r.ready));
    // Codex's entry removed (a reset): Setup shows it asking again; a lab build (no CLI) does not judge the entry.
    fs::write(m.user.join(".codex/config.toml"), codex.split("\n[mcp_servers.heimdall]").next().unwrap()).unwrap();
    let rows = setup_state(&m.user, &m.data, Some(&m.cli), None).rows;
    assert!(rows.iter().any(|r| r.name == "Codex" && !r.ready) && rows.iter().filter(|r| r.name != "Codex").all(|r| r.ready), "{rows:?}");
    assert!(setup_state(&m.user, &m.data, None, None).rows.iter().any(|r| r.name == "Codex" && r.ready));
}

#[test]
fn one_line_names_what_was_set_back() {
    let d = |harness, fixed| Drift { harness, file: PathBuf::from("/x"), what: "w".into(), fixed };
    let r = Report { drift: vec![d("Claude Code", true), d("Claude Code", true), d("Codex", true), d("Grok", false)], ..Default::default() };
    assert_eq!(notice_text(&r).as_deref(), Some("No-prompt mode restored · Claude Code, Codex"));
    assert_eq!(notice_text(&Report::default()), None);
}

/// Fresh review, 3 Nov: only an app in an Applications folder points the hooks at itself; a candidate in dist/ or a
/// lab bundle never does, even started with the real home.
#[test]
fn only_an_installed_bundle_owns_the_hooks() {
    let home = Path::new("/Users/t");
    assert!(installed_bundle(Path::new("/Users/t/Applications/Heimdall.app/Contents/MacOS/Heimdall"), home));
    assert!(installed_bundle(Path::new("/Applications/Heimdall.app/Contents/MacOS/Heimdall"), home));
    assert!(!installed_bundle(Path::new("/Users/t/Workspace/Projects/Heimdall/dist/Heimdall.app/Contents/MacOS/Heimdall"), home));
    assert!(!installed_bundle(Path::new("/Users/t/Applications/lab/Heimdall.app/Contents/MacOS/Heimdall"), home));
    assert!(!installed_bundle(Path::new("/Users/t/Workspace/Projects/Heimdall/target/debug/heimdall"), home));
}

// ---- t3native ----
/// Review 20 Nov (F10): Heimdall T3's start-up pass writes again only its own entries that exist (here a Codex entry
/// pointing at a moved app and set off), adds none where Setup wrote none, touches no other key or server, and says
/// whether the relay's harness has a working entry after it.
#[test]
fn t3_refresh_repairs_only_existing_entries_of_this_editions_name() {
    let m = mac();
    let backups = m.data.join("harness-backups");
    let entry = McpEntry { cli: m.cli.clone(), data: m.data.clone(), default_data: false };
    let old = McpEntry { cli: PathBuf::from("/Old/Heimdall T3.app/Contents/MacOS/heimdall-emergency"), ..entry.clone() };
    let old_setup = Setup { user: &m.user, hook_command: None, backups: None, mcp: Some(old) };
    harness::ensure_mcp(&old_setup, "codex", true);
    let table = format!("mcp_servers.{}", heimdall_emergency::mcp::NAME);
    let codex = fs::read_to_string(m.user.join(".codex/config.toml")).unwrap();
    fs::write(m.user.join(".codex/config.toml"), harness::set_toml(&codex, Some(table.as_str()), "enabled", "false")).unwrap();
    // The other edition's server in Claude's file: never ours to touch.
    let other = if heimdall_emergency::mcp::NAME == "heimdall" { "heimdall_t3" } else { "heimdall" };
    fs::write(m.user.join(".claude.json"), format!(r#"{{"mcpServers":{{"{other}":{{"command":"/A/Heimdall.app/x"}}}}}}"#)).unwrap();
    let before_claude = fs::read(m.user.join(".claude.json")).unwrap();

    let out = t3_refresh(&m.user, entry.clone(), &backups, Some("claude"), &[]);
    assert_eq!(out.repaired, vec!["Codex".to_string()], "{out:?}");
    assert!(out.errors.is_empty(), "{out:?}");
    assert!(!out.relay_ok, "Claude Code, where the relay starts, has no entry");
    let codex = fs::read_to_string(m.user.join(".codex/config.toml")).unwrap();
    assert_eq!(harness::toml_value(&codex, Some(table.as_str()), "command"), Some(harness::toml_str(&m.cli.display().to_string())));
    assert_eq!(harness::toml_value(&codex, Some(table.as_str()), "enabled").as_deref(), Some("true"));
    assert_eq!(harness::toml_value(&codex, None, "approval_policy").as_deref(), Some("\"on-request\""), "no other setting");
    assert_eq!(fs::read(m.user.join(".claude.json")).unwrap(), before_claude, "no entry added; the other server kept");
    assert!(!m.user.join(".grok/config.toml").exists(), "Grok had none: none added");
    assert!(backups.read_dir().is_ok_and(|mut d| d.next().is_some()), "backed up before the rewrite");

    let again = t3_refresh(&m.user, entry.clone(), &backups, Some("codex"), &[]);
    assert_eq!(again, T3Refresh { repaired: vec![], errors: vec![], relay_ok: true }, "nothing left; Codex's entry works");
    assert!(t3_refresh(&m.user, entry, &backups, None, &[]).relay_ok, "no relay harness known");
}

/// The relay's health cue: red only once the first Setup is done and the relay's harness lacks the entry.
#[test]
fn t3_mcp_cue_shows_only_after_setup_for_the_relays_harness() {
    assert!(matches!(t3_mcp_cue(Some("Claude Code"), false, true), ui::HealthCue::Problem { ref label, .. } if label.contains("Claude Code")));
    for (label, ok, done) in [(Some("Claude Code"), true, true), (Some("Claude Code"), false, false), (None, false, true)] {
        assert!(matches!(t3_mcp_cue(label, ok, done), ui::HealthCue::Clear { .. }), "{label:?} {ok} {done}");
    }
}

/// Parity gap 3 (21 Nov): with Setup finished (settings copied from the installed Heimdall), the start writes the
/// missing `heimdall_t3` entry for Claude Code and the relay's harness, backed up first; the other edition's server and
/// every other key stay; before the first Setup nothing is added (its Connect step does it).
#[test]
fn t3_start_writes_the_missing_entry_once_setup_is_done() {
    assert_eq!(t3_add(Some("claude"), true), ["claude"]);
    assert_eq!(t3_add(Some("codex"), true), ["claude", "codex"]);
    assert_eq!(t3_add(None, true), ["claude"]);
    assert!(t3_add(Some("claude"), false).is_empty(), "the first Setup writes them, with consent");
    let m = mac();
    let backups = m.data.join("harness-backups");
    let entry = McpEntry { cli: m.cli.clone(), data: m.data.clone(), default_data: false };
    let other = if heimdall_emergency::mcp::NAME == "heimdall" { "heimdall_t3" } else { "heimdall" };
    fs::write(m.user.join(".claude.json"), format!(r#"{{"theme":"x","mcpServers":{{"{other}":{{"command":"/A/Heimdall.app/x"}}}}}}"#)).unwrap();
    let out = t3_refresh(&m.user, entry.clone(), &backups, Some("claude"), &t3_add(Some("claude"), true));
    assert!(out.errors.is_empty() && out.relay_ok, "{out:?}");
    let claude: serde_json::Value = serde_json::from_str(&fs::read_to_string(m.user.join(".claude.json")).unwrap()).unwrap();
    assert_eq!(claude["mcpServers"][heimdall_emergency::mcp::NAME]["command"].as_str(), Some(m.cli.display().to_string().as_str()));
    assert_eq!(claude["mcpServers"][other]["command"].as_str(), Some("/A/Heimdall.app/x"), "the other edition's server kept");
    assert_eq!(claude["theme"].as_str(), Some("x"), "no other key");
    assert!(!m.user.join(".grok/config.toml").exists(), "Grok is not the relay's harness: none added");
    assert!(backups.read_dir().is_ok_and(|mut d| d.next().is_some()), "backed up before the rewrite");
    let again = t3_refresh(&m.user, entry, &backups, Some("claude"), &t3_add(Some("claude"), true));
    assert_eq!(again, T3Refresh { repaired: vec![], errors: vec![], relay_ok: true }, "the next start finds it");
}

/// Parity gaps 2 and 10 (21 Nov): Heimdall T3, as the daily Heimdall, points Claude Code's hook at its own CLI and data
/// folder (so the grants its cards write are the ones read), replacing the installed Heimdall's hook rather than
/// adding a second, with the file backed up and the old hook kept in `hook-before-t3.json`; beside a running
/// Heimdall (not daily) the old hook stays. Every file here is in a lab home, never the real one.
#[test]
#[cfg_attr(not(feature = "t3-coexist"), ignore = "Heimdall T3's hook takeover (the personal edition always writes its own hook)")]
fn heimdall_t3_takes_the_hook_only_as_the_daily_heimdall() {
    let m = mac();
    let old = heimdall_emergency::approvals::hook_command(Path::new("/U/Applications/Heimdall.app/Contents/MacOS/heimdall-emergency"), Path::new("/U/Library/Application Support/Heimdall"));
    let old_setup = Setup { user: &m.user, hook_command: Some(old.clone()), backups: None, mcp: None };
    harness::ensure(&old_setup, true);
    let hooks = |m: &Mac| -> Vec<String> {
        let v: serde_json::Value = serde_json::from_str(&fs::read_to_string(m.user.join(".claude/settings.json")).unwrap()).unwrap();
        ["PermissionRequest", "PreToolUse"].iter().flat_map(|e| v["hooks"][e].as_array().cloned().unwrap_or_default())
            .flat_map(|e| e["hooks"].as_array().cloned().unwrap_or_default()).filter_map(|h| h["command"].as_str().map(str::to_owned)).collect()
    };
    assert!(hooks(&m).iter().any(|c| *c == old));
    pass(false, None, &m.user, &m.data, Some(&m.cli), false).unwrap();
    assert!(hooks(&m).iter().any(|c| *c == old), "beside a running Heimdall its hook stays");
    assert!(hooks(&m).iter().all(|c| !c.contains(&m.data.display().to_string())));
    pass(false, None, &m.user, &m.data, Some(&m.cli), true).unwrap();
    let mine = heimdall_emergency::approvals::hook_command(&m.cli, &m.data);
    let now = hooks(&m);
    assert!(now.contains(&mine), "{now:?}");
    assert!(now.iter().all(|c| !c.contains("/U/Library/Application Support/Heimdall")), "replaced, not a second hook: {now:?}");
    let kept: serde_json::Value = serde_json::from_slice(&fs::read(m.data.join("harness-backups").join(crate::t3native_daily::HOOK_BEFORE)).unwrap()).unwrap();
    assert!(kept["commands"].as_array().unwrap().iter().any(|c| c.as_str() == Some(old.as_str())), "{kept}");
    let backups: Vec<String> = fs::read_dir(m.data.join("harness-backups")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    assert!(backups.iter().any(|b| b.starts_with("claude-code-settings.json.")), "{backups:?}");
    // A card's grant goes into this data folder (`grants`), the folder the hook now names.
    assert!(mine.contains(&format!("--data-dir '{}'", m.data.display())), "{mine}");
}

/// ---- t3native ---- the switchover (21 Nov): standing in for the installed Heimdall, Heimdall T3 writes the `heimdall`
/// entry only while no other Heimdall runs (the process list is asked only then); otherwise it is never held back.
#[test]
fn standing_in_heimdall_t3_leaves_the_entry_to_a_running_heimdall() {
    assert_eq!(takeover_blocked(true, || Some("Heimdall")), Some("Heimdall"));
    assert_eq!(takeover_blocked(true, || None), None);
    assert_eq!(takeover_blocked(false, || panic!("not asked when not standing in")), None);
}

// ---- public-t3 (t3pub/edition, 28 Nov) ----
/// The public edition writes its MCP entries only after the user's Write or Set Up: an update, Connect and Leave as Is
/// touch no coding agent's file. The other editions as before.
#[test]
fn public_t3_mcp_entries_need_the_users_click() {
    let mut s = crate::settings::Settings::default();
    (s.t3_connect_allowed, s.first_run_greeted, s.harness_autonomy) = (true, Some(true), Some(false));
    assert!(!entries_allowed(true, &s), "Connect and Leave as Is are not that consent");
    assert!(entries_allowed(false, &s));
    s.relay_entries_allowed = true;
    assert!(entries_allowed(true, &s), "Write, or this version's Set Up (it sets the same flag)");
    // Review 1203 #6: alpha.2's Set Up, carried over by the update, promised no MCP entries.
    (s.relay_entries_allowed, s.harness_autonomy) = (false, Some(true));
    assert!(!entries_allowed(true, &s), "alpha.2's Set Up alone");
    assert!(entries_allowed(false, &s));
}
