//! Setup's actions on the app side (the wizard itself is `ui::mac::setup`): when it opens by itself, the home
//! folder choice and move (through `crate::home_change`), T3 Code (detection, the Connect consent, install), the
//! coding agents set to work without asking (`crate::harness_autonomy`; the public edition's Set Up or Leave as Is), and
//! Vella (detection; a Homebrew install only on its button). The provider rows send the Add Provider menu's own
//! actions, handled where the menu's are.

use crate::pipeline::Pipeline;
use crate::home_change;
use heimdall_home::{Env, Location, MovePlan};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Whether Setup opens by itself at launch, and where: at the step a first Setup was on when Heimdall stopped
/// (`resume`; VM run 5 Nov: the watchdog relaunched it mid-Setup and the window vanished); else at Welcome, the whole
/// tour, until setup was requested (both editions); then, in the public edition only, the home step while no home
/// folder was chosen. The personal edition never opens it for its unmoved (legacy) profile; its owner opens it from the
/// menu.
pub fn first_launch(public: bool, setup_requested: bool, resume: Option<ui::SetupStep>, needs_choice: impl FnOnce() -> bool) -> Option<ui::SetupStep> {
    if resume.is_some() {
        return resume;
    }
    if !setup_requested {
        return Some(ui::SetupStep::Welcome);
    }
    (public && needs_choice()).then_some(ui::SetupStep::Home)
}

/// ---- agent install ---- A profile the user's agent set up (`Settings::setup_by_agent`) in a fresh home keeps that
/// home, as Setup's Keep does (`home_change::keep_in`), so no home page opens. True when the home is chosen now.
pub fn agent_keeps_home(s: &crate::settings::Settings, env: &heimdall_home::Env, loc: &heimdall_home::Location) -> bool {
    if !s.setup_by_agent || !loc.needs_choice() { return false }
    match crate::home_change::keep_in(env, loc) {
        Ok(()) => { eprintln!("setup: the agent's install keeps the home folder {}", loc.home.display()); true }
        Err(e) => { eprintln!("setup: the agent's install could not keep the home folder: {e}"); false }
    }
}

/// Whether Setup's recorded step is past the model consent page, whose Continue starts the model downloads.
pub(crate) fn past_model_consent(step: Option<&str>) -> bool {
    // ---- public-t3 ---- this edition's own order (Connect T3 Code comes before the listening page there).
    let order: &[ui::SetupStep] = if crate::edition::PUBLIC { ui::SetupStep::steps() } else { &ui::SetupStep::ALL };
    let at = |s: ui::SetupStep| order.iter().position(|x| *x == s);
    step.and_then(ui::SetupStep::from_key).is_some_and(|s| at(s) > at(if crate::edition::PUBLIC { ui::SetupStep::Voice } else { ui::SetupStep::Decider }))
}

/// Whether the model downloads are wanted at launch (public edition): after Setup's Allow All, or once Setup passed
/// the Voice page. Restoring Voice itself must still wait for Continue.
pub(crate) fn downloads_wanted(settings: &crate::settings::Settings) -> bool {
    settings.setup_requested || (past_model_consent(settings.setup_step.as_deref())
        && !(crate::edition::PUBLIC && settings.speech_voice.route() == crate::speech_voice::Route::None))
}

/// The first Setup has not been finished: never greeted and its Done not pressed yet.
pub fn setup_unfinished(s: &crate::settings::Settings) -> bool {
    s.first_run_greeted == Some(false) && !s.first_run_greeting_due
}

/// Where a relaunch reopens Setup (`first_launch`): the saved step, while the first Setup is not finished.
pub fn resume_step(s: &crate::settings::Settings) -> Option<ui::SetupStep> {
    s.setup_step.as_deref().filter(|_| setup_unfinished(s)).and_then(ui::SetupStep::from_key)
}

/// The one wake Setup's Done sends, once per profile (Toby, 28 Oct: "we just send it as a prompt"). Only the public
/// edition ships the `onboarding` skill. `check`: the installed CLI and Heimdall's data folder, when Setup set the
/// coding agents to work without asking (`harness_autonomy::wanted`); the agent verifies that once and reports it in a
/// sentence.
pub fn greeting(public: bool, check: Option<(&Path, &Path)>) -> String {
    // Toby, 5 Nov 04:11: the spoken greeting is the user's only sign that Heimdall started, so it is short and spoken.
    let mut text = String::from(GREETING);
    if public {
        // The tour waits until they ask for it (the `onboarding` skill's "First run").
        text.push_str(" A tour of what you can do waits until they ask (the `onboarding` skill).");
    }
    with_check(text, check)
}

/// The first message to the agent after Setup (Toby, 5 Nov 09:44): the user ended Setup by saying "…, show me what
/// you can do" (`pipeline::setup_phrase`), so the agent answers those words with a short spoken demo; without them
/// (Setup started without speaking, the personal edition) it is the greeting.
pub fn first_message(said: Option<&str>, public: bool, check: Option<(&Path, &Path)>) -> String {
    match said {
        Some(words) => with_check(format!("{} '{}'. {}", SAID, words.replace('\'', "’"), DEMO), check),
        None => greeting(public, check),
    }
}
pub const SAID: &str = "The user just finished setting you up and said:";
pub const DEMO: &str = "Answer with a short spoken demo of what you can do: a few sentences with `speak`, no long tour \
     (the `onboarding` skill's \"First run\").";

fn with_check(mut text: String, check: Option<(&Path, &Path)>) -> String {
    if let Some((cli, data)) = check {
        let quote = |p: &Path| format!("'{}'", p.display().to_string().replace('\'', "'\\''"));
        text.push_str(&format!(
            " Setup has set the coding agents on this Mac (Claude Code, T3 Code, Codex, OpenCode and Grok, whichever are \
             installed) to work without asking for permission. For Claude Code and T3 Code's Claude agents a short deny \
             list still refuses deletes outside the home folder, disk erasing, the Keychain and system settings; Codex, \
             OpenCode and Grok are not guarded by it. Verify it once with `{} --data-dir {} harness check` and tell them \
             in one sentence which agents are set, or what is not and why. Do not mention it again.",
            quote(cli),
            quote(data)
        ));
    }
    text
}

/// The first-run message's intent (Toby, 5 Nov 04:11), then what the reply is: the spoken greeting is the confirmation
/// that Heimdall started; nothing on screen says so.
pub const GREETING: &str = "The user just finished setting you up. Greet them and talk to them. Your first reply is a short \
     spoken welcome: a sentence or two with `speak`, no list of what you can do.";

/// The greeting goes to the agent once Setup's Done was pressed (`due`) on a profile never greeted
/// (`Settings::first_run_greeted`), and is then marked sent. A profile set up before it, or one already greeted, gets
/// nothing. A delivery that fails (Agent off) stays due for the agent's next start (`Pipeline::ensure_agent`).
/// Returns whether the settings changed (to be saved).
pub fn greet(greeted: &mut Option<bool>, due: &mut bool, text: &str, send: impl FnOnce(&str, &str) -> anyhow::Result<()>) -> bool {
    if *greeted != Some(false) {
        return std::mem::take(due);
    }
    if let Err(e) = send(agent::notice::FIRST_RUN, text) {
        crate::diagnostics::line("setup", &format!("first-run greeting not delivered yet: {e:#}"));
        return false;
    }
    *greeted = Some(true);
    *due = false;
    true
}

impl Pipeline {
    /// The first-run greeting, when Setup's Done is waiting for it (`greet`); saved when anything changed.
    pub(crate) fn greet_if_due(&mut self) {
        // Agent off, or its switch-on check still running: the greeting waits for the agent's start.
        if !self.settings.first_run_greeting_due || self.settings.dry_run || self.preflight_pending() {
            return;
        }
        let tools = self.tools.clone();
        let public = crate::edition::PUBLIC;
        let check = crate::harness_autonomy::wanted(public, self.settings.harness_autonomy).then(crate::harness_autonomy::bundled_cli).flatten();
        let text = first_message(self.settings.first_run_said.as_deref(), public, check.as_deref().map(|cli| (cli, self.data.as_path())));
        let s = &mut self.settings;
        if greet(&mut s.first_run_greeted, &mut s.first_run_greeting_due, &text, |id, text| tools.agent_enabled.permit().and_then(|permit| tools.notice(id, text, &permit))) {
            s.first_run_said = None;
            self.save_or_note();
        }
    }
}

/// Whether Heimdall may connect to T3 Code: the personal edition always (as before); the public edition only
/// after Setup's Connect, which is saved.
pub fn t3_allowed(public: bool, connect_saved: bool) -> bool {
    !public || connect_saved
}

static CONSENT: OnceLock<Arc<AtomicBool>> = OnceLock::new();

/// The switch every T3 client of this process checks (`t3::Client::with_consent`). Closed in the public edition
/// until the settings say otherwise.
pub fn t3_consent() -> Arc<AtomicBool> {
    // ---- t3native ---- the relay-only app connects only after Setup's Connect, as the public edition does.
    CONSENT.get_or_init(|| Arc::new(AtomicBool::new(t3_allowed(crate::edition::PUBLIC || crate::edition::RELAY_ONLY, carried_consent())))).clone()
}

/// At launch, from the saved settings.
pub fn load_consent(settings: &crate::settings::Settings) {
    t3_consent().store(t3_allowed(crate::edition::PUBLIC || crate::edition::RELAY_ONLY, settings.t3_connect_allowed || carried_consent()), Ordering::Release);
}
/// ---- t3native ---- After a switchover the copied profile's Setup is finished, so its Connect step never runs; the
/// installed Heimdall connected without asking (the personal edition always does), and that consent carries over in
/// memory only: `t3_connect_allowed` in the copied settings stays as he left it.
pub fn carried_consent() -> bool {
    crate::edition::COEXIST && heimdall_emergency::takeover::active()
}

/// The move shown in Setup, waiting for its confirm.
static PLAN: Mutex<Option<MovePlan>> = Mutex::new(None);
static INSTALLING: AtomicBool = AtomicBool::new(false);

pub fn home_state(loc: &Location, needs_choice: bool, pending: Option<&MovePlan>, error: Option<String>) -> ui::HomeState {
    ui::HomeState {
        home: loc.home.clone(),
        data: loc.data.clone(),
        needs_choice,
        pending: pending.map(|p| ui::HomeMove { to_home: p.to_home.clone(), to: p.to.clone(), bytes: p.bytes }),
        error,
    }
}

/// Choose…: what moving there will do (`home_change::plan`), or why not. Writes nothing.
pub fn choose(loc: &Location, planned: Result<MovePlan, String>) -> (Option<MovePlan>, ui::HomeState) {
    match planned {
        Ok(plan) => {
            let state = home_state(loc, loc.needs_choice(), Some(&plan), None);
            (Some(plan), state)
        }
        Err(e) => (None, home_state(loc, loc.needs_choice(), None, Some(e))),
    }
}

/// Setup's line when the move is recorded but Heimdall could not start its fresh copy.
pub const RESTART_FAILED: &str = "Heimdall couldn\u{2019}t restart. Quit and open it again to finish the move.";

/// The move shown was confirmed: recorded (`home_change::request`, which refuses a folder named at launch), then a
/// fresh copy is started (`home_change::relaunch`) and this one quits through the menu's Quit. A refusal or a
/// failed restart shows in Setup, and nothing quits.
pub fn confirm(
    loc: &Location,
    plan: Option<MovePlan>,
    request: impl FnOnce(&Path) -> Result<MovePlan, String>,
    relaunch: impl FnOnce() -> Result<(), String>,
) -> Vec<ui::UiUpdate> {
    let Some(plan) = plan else { return vec![] };
    if let Err(e) = request(&plan.to_home) {
        return vec![ui::UiUpdate::Home(home_state(loc, loc.needs_choice(), None, Some(e)))];
    }
    match relaunch() {
        Ok(()) => vec![ui::UiUpdate::Quit],
        Err(e) => {
            eprintln!("setup: home move recorded; the restart failed: {e}");
            // The reason goes to the log; Setup says what to do, on one line.
            vec![ui::UiUpdate::Home(home_state(loc, false, None, Some(RESTART_FAILED.into())))]
        }
    }
}

/// ---- pub1204 custom ---- A server's base URL as Setup's row names it: its host and port, never its path or key.
pub(crate) fn custom_host(base: &str) -> String {
    let rest = base.split_once("://").map_or(base, |(_, r)| r);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    host.rsplit_once('@').map_or(host, |(_, h)| h).to_owned()
}

/// T3 Code as Setup shows it.
pub fn t3_state(detection: &t3::install::Detection, connect_allowed: bool, install: ui::T3Install) -> ui::T3Setup {
    ui::T3Setup {
        found: detection.best().map(|a| ui::T3App { path: a.path.clone(), name: a.name.clone(), version: a.version.clone(), supports_v2: a.supports_v2() }),
        connect_allowed,
        install,
        harness_mcp: Vec::new(),
        relay_harness: None,
        unanswered: false,
        note: None,
        no_account: None,
        custom: None,
        ..Default::default()
    }
}

// ---- t3native ----
/// Relay-only MCP entries always carry the app profile across isolated homes.
pub(crate) fn t3_entry(cli: std::path::PathBuf, data: &Path) -> heimdall_emergency::harness::McpEntry {
    heimdall_emergency::harness::McpEntry { cli, data: data.to_path_buf(), default_data: data == edition_default_data(Env::current()) }
}
/// The data folder `heimdall-emergency mcp` serves without `--data-dir`: `env`'s, its `HEIMDALL_DATA` and
/// `HEIMDALL_HOME` (this run's `--data-dir`) left out.
pub(crate) fn edition_default_data(mut env: Env) -> std::path::PathBuf {
    env.data_override = None;
    env.home_override = None;
    heimdall_home::resolve_in(&env).data
}
/// Heimdall T3's MCP entry as Setup shows it, and whether it is the installed app's: the bundled `heimdall-emergency`,
/// else (a build folder) the one beside this binary, which is shown but never written (`write_harness_mcp`).
fn t3_mcp_entry(data: &Path) -> (heimdall_emergency::harness::McpEntry, bool) {
    let installed = crate::harness_autonomy::bundled_cli();
    let is_installed = installed.is_some();
    let cli = installed
        .or_else(|| std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.join("heimdall-emergency"))).filter(|p| p.exists()))
        .unwrap_or_else(|| std::path::PathBuf::from("heimdall-emergency"));
    (t3_entry(cli, data), is_installed)
}
/// Setup's line when a build that is not installed is asked to write (F13: a build folder's CLI is deleted with the
/// build, and would leave the harness's entry pointing at nothing).
pub const WRITE_NOT_INSTALLED: &str = if crate::edition::PUBLIC { "Only Heimdall Alpha installed in Applications writes its entry." }
    else { "Only Heimdall installed in Applications writes its entry." };
/// Setup ▸ Connect T3 Code's harness rows (the relay-only app: Heimdall T3 and the public edition; none elsewhere):
/// each coding agent T3 Code finds on this Mac (`t3_harnesses`), whether Heimdall's entry is there, and the by-hand line.
pub(crate) fn harness_mcp_rows(user: &Path, data: &Path) -> Vec<ui::HarnessMcpRow> {
    if !crate::edition::RELAY_ONLY { return Vec::new(); }
    let (entry, _) = t3_mcp_entry(data);
    let setup = heimdall_emergency::harness::Setup { user, hook_command: None, backups: None, mcp: Some(entry.clone()) };
    let found = t3_harnesses(user, Some(&search_path()));
    heimdall_emergency::harness::MCP_HARNESSES.iter().filter(|(id, _)| found.contains(id)).map(|(id, label)| ui::HarnessMcpRow {
        id: id.to_string(), label: label.to_string(),
        written: heimdall_emergency::harness::mcp_written(&setup, id),
        command: heimdall_emergency::harness::mcp_by_hand(&entry, id),
    }).collect()
}

/// The coding agents T3 Code finds on this Mac, as `harness::MCP_HARNESSES` ids, found the way T3 Code finds them (its
/// server, read 4 Dec 2026): every built-in driver has a default instance (settings `providers.<driver>`) beside the
/// ones in `providerInstances`; an instance counts unless `enabled` is false, and it is there when its `binaryPath`
/// (else the driver's own command) runs: a path, or a name on the login shell's PATH T3 Code cached
/// (`shell-environment-cache.json`), then the usual install folders in the home, then `path`. Codex set up by T3 Code ("managed")
/// and Antigravity without a path are T3's own downloads under `~/.t3/tools`. Reads only.
pub(crate) fn t3_harnesses(user: &Path, path: Option<&std::ffi::OsStr>) -> Vec<&'static str> {
    use serde_json::Value;
    let read = |rel: &str| -> Value {
        std::fs::read_to_string(user.join(rel)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null)
    };
    let settings = read(".t3/userdata/settings.json");
    let shell_path = read(".t3/userdata/shell-environment-cache.json")["environment"]["PATH"].as_str().map(str::to_owned);
    let mut dirs: Vec<std::path::PathBuf> = vec![];
    if let Some(p) = &shell_path { dirs.extend(std::env::split_paths(p)); }
    for d in [".local/bin", ".claude/local", ".bun/bin", ".npm-global/bin", ".opencode/bin", ".cargo/bin", ".grok/bin"] { dirs.push(user.join(d)); }
    if let Some(p) = path { dirs.extend(std::env::split_paths(p)); }
    let runs = |p: &Path| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    let resolves = |command: &str| {
        if command.contains('/') {
            let p = command.strip_prefix("~/").map_or_else(|| std::path::PathBuf::from(command), |rest| user.join(rest));
            return runs(&p);
        }
        dirs.iter().any(|d| runs(&d.join(command)))
    };
    let instances = settings["providerInstances"].as_object();
    let mut found: Vec<_> = heimdall_emergency::driver::DRIVERS.iter().map(|d| (d.id, d.t3, d.command)).filter(|(_, driver, default)| {
        if *driver == "muse" && heimdall_emergency::harness::profiles::file(user,"muse").is_none() { return false; }
        let mut configs: Vec<(bool, &Value)> = instances.into_iter().flatten()
            .filter(|(id, inst)| id.as_str() != "opencode_ultra" && inst["driver"] == *driver)
            .map(|(_, inst)| (inst["enabled"] != false, &inst["config"]))
            .collect();
        if !instances.is_some_and(|m| m.contains_key(*driver)) {
            let legacy = &settings["providers"][*driver];
            configs.push((legacy["enabled"] != false, legacy));
        }
        configs.into_iter().filter(|(enabled, _)| *enabled).any(|(_, config)| {
            if *driver == "codex" && config["setupMode"] == "managed" { return user.join(".t3/tools/codex").is_dir(); }
            match config["binaryPath"].as_str().map(str::trim).filter(|b| !b.is_empty()) {
                Some(b) => resolves(b),
                None if default.is_empty() => user.join(".t3/tools/antigravity-acp").is_dir(),
                None => resolves(default),
            }
        })
    }).map(|(id, _, _)| id).collect();
    if heimdall_emergency::harness::profiles::file(user,"opencode_ultra").is_some() { found.push("opencode_ultra"); }
    found
}

/// This process's PATH, then Homebrew's folders (an app opened from the Finder has a short PATH): `t3_harnesses`'s.
fn search_path() -> std::ffi::OsString {
    let mut dirs: Vec<std::path::PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(std::path::PathBuf::from));
    std::env::join_paths(dirs).unwrap_or_default()
}

/// The folder Heimdall writes a harness's entry into, made when T3 Code finds the harness but it never ran here yet (no
/// folder of its own), so its row's Write has somewhere to go. Antigravity's folders are T3's.
fn harness_config_dir(user: &Path, id: &str) -> Option<std::path::PathBuf> {
    match id {
        "claude" => Some(user.join(".claude")),
        "codex" => Some(user.join(".codex")),
        "grok" => Some(user.join(".grok")),
        "opencode" => Some(user.join(".config/opencode")),
        _ => None,
    }
}

/// Setup ▸ Connect T3 Code ▸ a harness's Write: Heimdall T3's entry into that harness only (backed up first).
pub(crate) fn write_harness_mcp(user: &Path, data: &Path, id: &str) -> Result<(), String> {
    let (entry, installed) = t3_mcp_entry(data);
    if !installed { return Err(WRITE_NOT_INSTALLED.into()); }
    if t3_harnesses(user, Some(&search_path())).contains(&id) {
        if let Some(dir) = harness_config_dir(user, id).filter(|d| !d.exists()) { let _ = std::fs::create_dir_all(dir); }
    }
    write_harness_mcp_with(user, data, id, entry)
}

/// Connect is the consent (VM run A of 0.2.0, 2 Dec: Setup said there was no agent while the entry was one page away;
/// Toby, 4 Dec: offload almost everything to the agent): each harness on the page whose entry is missing is written
/// once, without a Write click. `tried` keeps the ones already tried, so a failure is shown once and not retried every
/// poll. Returns the last failure as (harness id, the page's line).
pub(crate) fn write_missing(rows: &[ui::HarnessMcpRow], tried: &mut Vec<String>, mut write: impl FnMut(&str) -> Result<(), String>) -> Option<(String, String)> {
    let mut failed = None;
    for row in rows.iter().filter(|r| !r.written) {
        if tried.contains(&row.id) { continue; }
        tried.push(row.id.clone());
        if let Err(e) = write(&row.id) { failed = Some((row.id.clone(), format!("{} not written: {e}", row.label))); }
    }
    failed
}
static AUTO_TRIED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Whether the Connect step may write the missing entries by itself: the relay-only app, once T3 Code is connected;
/// in the public edition only after this version's own Connect, Write or Set Up click (`relay_entries_allowed`). A
/// consent carried from alpha.2 (`t3_connect_allowed` saved there) is not one: its Setup promised no entries (review
/// 1203 #6; review of the 0.2.0 merge, 4 Dec: the Connect page's poll wrote every harness with no click).
pub(crate) fn auto_write_allowed(relay_only: bool, public: bool, connected: bool, entries_allowed: bool) -> bool {
    relay_only && connected && (!public || entries_allowed)
}

/// `write_missing` for this install, once T3 Code is connected: only the installed app writes (as Write), and never
/// while standing in for the installed Heimdall beside a running one (as the start-up pass).
pub(crate) fn write_missing_now(data: &Path) {
    if cfg!(test) { return; }
    let entries = !crate::edition::PUBLIC
        || crate::settings::Settings::load(&data.join("settings.json")).is_ok_and(|s| crate::harness_autonomy::entries_allowed(true, &s));
    if !auto_write_allowed(crate::edition::RELAY_ONLY, crate::edition::PUBLIC, t3_consent().load(Ordering::Acquire), entries) { return; }
    if crate::harness_autonomy::takeover_blocked(heimdall_emergency::takeover::active(), crate::t3native_daily::other_now).is_some() { return; }
    let user = Env::current().user_home;
    let rows = harness_mcp_rows(&user, data);
    let mut tried = AUTO_TRIED.lock().unwrap();
    if let Some((id, line)) = write_missing(&rows, &mut tried, |id| write_harness_mcp(&user, data, id)) {
        eprintln!("setup: Heimdall's MCP entry for {id} not written at Connect: {line}");
        *WRITE_ERROR.lock().unwrap() = Some((id, line));
    }
}
fn write_harness_mcp_with(user: &Path, data: &Path, id: &str, entry: heimdall_emergency::harness::McpEntry) -> Result<(), String> {
    let backups = data.join("harness-backups");
    let setup = heimdall_emergency::harness::Setup { user, hook_command: None, backups: Some(&backups), mcp: Some(entry) };
    let r = heimdall_emergency::harness::ensure_mcp(&setup, id, true);
    if r.checked.is_empty() { return Err(format!("{id} is not installed on this Mac")); }
    if !r.errors.is_empty() { return Err(r.errors.join("; ")); }
    Ok(())
}

fn detect_t3() -> t3::install::Detection {
    let home = Env::current().user_home;
    t3::install::detect(&home, &t3::install::app_dirs(&home))
}

/// ---- t3native ---- T3's catalog asked before the agent runtime runs (Setup's Connect T3 Code comes before
/// Permissions): a client of Setup's own on a runtime of its own, until the supervisor connects its own (F10). Never in a
/// lab run or a test.
pub(crate) fn t3native_catalog(tools: &crate::bridge::Tools) {
    if !crate::edition::RELAY_ONLY || cfg!(test) || tools.mcp_actions.lab() { return; }
    static RUNTIME: std::sync::OnceLock<Option<tokio::runtime::Runtime>> = std::sync::OnceLock::new();
    tools.relay_catalog.connect_if_unset(|| {
        let rt = RUNTIME.get_or_init(|| tokio::runtime::Builder::new_multi_thread().worker_threads(1).thread_name("setup-t3").enable_all().build().ok()).as_ref()?;
        let client = t3::Client::local(std::sync::Arc::new(t3::Keychain)).ok()?.with_consent(t3_consent()).with_launch_record(heimdall_home::data_dir());
        Some((std::sync::Arc::new(client), rt.handle().clone()))
    });
}

/// ---- public-t3 ---- The relay-only public edition cannot read the T3 pairing another build saved (alpha.2's, or an
/// earlier ad-hoc update's): Connect T3 Code asks for the click again, which pairs anew (`t3::client::pair_over_unreadable`).
/// Never true in the other editions.
fn t3_pairing_unreadable() -> bool {
    crate::edition::PUBLIC && crate::edition::RELAY_ONLY
        && keychain::store().problem(t3::client::KEYCHAIN_SERVICE) == Some(keychain::Cause::Unreadable)
}

pub(crate) fn current_t3(install: ui::T3Install) -> ui::T3Setup {
    let mut state = t3_state(&detect_t3(), t3_consent().load(Ordering::Acquire) && !t3_pairing_unreadable(), install);
    // ---- t3native ---- the harness rows (empty in the other editions), the relay's harness, T3 Code's answer and
    // the line under the card.
    if crate::edition::RELAY_ONLY {
        state.harness_mcp = harness_mcp_rows(&Env::current().user_home, &heimdall_home::data_dir());
        let relay = RELAY.lock().unwrap().clone();
        let mut accounts: Vec<String> = relay.as_ref().map(|r| r.catalog.lists().1.into_iter().map(|a| a.id).collect()).unwrap_or_default();
        if crate::edition::PUBLIC {
            if let Some(r) = relay.as_ref() {
                onboarding::populate(&mut state, r);
                accounts = state.onboarding.routes.iter().map(|(a,_,_)| a.clone()).collect();
            }
        }
        state.relay_harness = relay.as_ref().and_then(|r| relay_harness(r.account.as_deref(), &r.order, &accounts)).map(str::to_owned);
        // A lab run never asks T3 (`McpActions::lab`): nothing to wait for.
        state.unanswered = relay.as_ref().is_some_and(|r| !r.lab) && accounts.is_empty() && state.connected();
        // ---- public-t3 ---- T3 Code answered with no agent that can run: the page says what to sign in to.
        if crate::edition::PUBLIC {
            let none = !accounts.iter().any(|a| crate::relay_catalog::supported(a));
            if let Some(r) = relay.as_ref().filter(|r| !r.lab && r.catalog.answered() && none && state.connected()) {
                state.no_account = Some(no_account_line(&r.catalog.unusable()));
                state.unanswered = false;
            }
        }
        let mut error = WRITE_ERROR.lock().unwrap();
        // A harness written since (by hand, or a later Write) ends its error.
        if error.as_ref().is_some_and(|(id, _)| state.harness_mcp.iter().any(|h| &h.id == id && h.written)) { *error = None; }
        state.note = t3_note(&state, error.as_ref().map(|(_, e)| e.as_str()));
        // ---- pub1204 custom ---- the user's own model server, as OpenCode holds it (its host).
        if crate::custom_opencode::ROUTED && !cfg!(test) {
            state.custom = crate::custom_opencode::saved_in_opencode(&Env::current().user_home).map(|(base, _, _)| custom_host(&base));
        }
    }
    state
}

// ---- t3native ----
/// What Connect T3 Code needs from the relay's settings: the picked account, the relay order, T3's catalog and whether
/// this is a lab run. Set at each Setup action (`note_relay`), read by `current_t3` (also on the install and poll
/// threads).
#[derive(Clone)]
struct RelaySource { model: Option<String>, background: (String,String), account: Option<String>, order: Vec<String>, catalog: Arc<crate::relay_catalog::RelayCatalog>, lab: bool }
static RELAY: Mutex<Option<RelaySource>> = Mutex::new(None);
/// The last failed Write: (harness id, the line Setup shows), until that harness is written.
static WRITE_ERROR: Mutex<Option<(String, String)>> = Mutex::new(None);

pub(crate) fn note_relay(p: &Pipeline) {
    let order = if p.settings.relay_order.is_empty() { agent::emergency::default_order() } else { p.settings.relay_order.clone() };
    *RELAY.lock().unwrap() = Some(RelaySource { model:p.settings.agent_relay_model.clone(), background:(p.settings.background_model.provider.clone(),p.settings.background_model.id.clone()), account: p.settings.agent_relay_account.clone(), order, catalog: p.tools.relay_catalog.clone(), lab: p.tools.mcp_actions.lab() });
}

/// The harness Heimdall T3's relay runs on, as a `harness::MCP_HARNESSES` id (review 20 Nov, F10), as
/// `agent::routing::initial` picks it: the picked relay account's (`account`, while T3 lists it or nothing is known),
/// else the first driver in `order` that T3 lists an account for (`accounts`, T3's provider instance ids; none known
/// yet: the first named). A driver is known by its instance id ("claudeAgent_2" is Claude Code). None: a harness
/// Setup has no row for (Cursor), so any written one will do.
pub(crate) fn relay_harness(account: Option<&str>, order: &[String], accounts: &[String]) -> Option<&'static str> {
    let harness_of = |name: &str| heimdall_emergency::driver::profile(name);
    if let Some(a) = account.filter(|a| accounts.is_empty() || accounts.iter().any(|x| x.as_str() == *a)) { return harness_of(a); }
    let excluded = |a: &str| order.iter().filter_map(|o| o.strip_prefix('-')).any(|x| a.to_ascii_lowercase().contains(&x.to_ascii_lowercase()));
    let listed: Vec<&String> = accounts.iter().filter(|a| !excluded(a.as_str())).collect();
    for o in order.iter().filter(|o| !o.starts_with('-')) {
        let o = o.to_ascii_lowercase();
        // Any other driver: T3's first account (none of the drivers before it has one).
        if o == "*" { return listed.first().and_then(|a| harness_of(a.as_str())); }
        if accounts.is_empty() || listed.iter().any(|a| a.to_ascii_lowercase().contains(&o)) { return harness_of(o.as_str()); }
    }
    None
}

/// The relay's harness as words, "Antigravity via T3" (bug note 2026-12-03T18-42-25: "Claude via T3" was printed for
/// every relay, Antigravity on gemini-4-neon too). The harness is the picked account's, else the first driver of the
/// relay order (`order`, empty: the edition's), as `setup_wizard::relay_harness` picks it; an account no harness
/// matches is named as it is.
pub(crate) fn relay_via(account: Option<&str>, order: &[String]) -> String {
    let default_order;
    let order = if order.is_empty() { default_order = agent::emergency::default_order(); &default_order } else { order };
    let label = relay_harness(account, order, &[])
        .and_then(|id| heimdall_emergency::harness::MCP_HARNESSES.iter().find(|(h, _)| *h == id).map(|(_, l)| (*l).to_string()));
    match (label, account) {
        (Some(l), _) => format!("{l} via T3"),
        (None, Some(a)) => format!("{a} via T3"),
        (None, None) => "the relay via T3".to_string(),
    }
}

/// Connect T3 Code's line when T3 Code finds no coding agent on this Mac.
pub const NO_HARNESS: &str = "No coding agent found. Add one in T3 Code.";
/// The line under Connect T3 Code's harness card: a failed Write (F15), else why Continue waits: T3 Code connected but
/// silent (F11), or the relay's harness unwritten while another is (F10). None when nothing waits.
pub(crate) fn t3_note(state: &ui::T3Setup, write_error: Option<&str>) -> Option<String> {
    if let Some(e) = write_error { return Some(e.to_owned()); }
    // ---- public-t3 ---- a pairing this build cannot read, or a Connect click that did not pair (both public only).
    if let Some(line) = pairing_line(t3_pairing_unreadable(), t3::client::pair_failed()) { return Some(line); }
    if !state.connected() { return None; }
    // ---- public-t3 ---- (never set in Heimdall T3)
    if let Some(line) = &state.no_account { return Some(line.clone()); }
    if state.unanswered { return Some("Waiting for T3 Code to answer. Keep it open.".into()); }
    if state.harness_mcp.is_empty() { return Some(NO_HARNESS.into()); }
    let relay = state.relay_harness.as_deref().and_then(|id| state.harness_mcp.iter().find(|h| h.id == id))?;
    (!relay.written && state.harness_mcp.iter().any(|h| h.written)).then(|| format!("Heimdall\u{2019}s agent runs on {} first: write its entry there.", relay.label))
}

// ---- public-t3 (t3pub/edition, 28 Nov) ----
/// The agents Heimdall's relay runs on in T3 Code (`harness::MCP_HARNESSES`), named when T3's catalog lists none of them.
pub(crate) const T3_AGENTS: [&str; 4] = ["Claude Code", "Codex", "Grok", "Antigravity"];
/// Connect T3 Code's line when T3 Code answered with no agent account (the public edition): exactly what to sign in to
/// (the agents T3 lists that cannot run, else the agents it runs), and that Heimdall goes on meanwhile.
pub(crate) fn no_account_line(unusable: &[String]) -> String {
    let names: Vec<&str> = if unusable.is_empty() { T3_AGENTS.to_vec() } else { unusable.iter().map(String::as_str).collect() };
    let names = match names.as_slice() {
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
        [] => unreachable!("never empty"),
    };
    format!("Sign in to {names} in T3 Code. Heimdall keeps listening meanwhile.")
}
/// Connect T3 Code's line over a T3 pairing this build cannot read (`unreadable`): why it asks again, or why the last
/// click did not pair.
pub(crate) fn pairing_line(unreadable: bool, failed: Option<String>) -> Option<String> {
    match (unreadable, failed) {
        (true, Some(why)) => Some(format!("T3 Code did not connect: {why}")),
        (true, None) => Some("This version can\u{2019}t read the old T3 Code connection. Connect again.".into()),
        (false, _) => None,
    }
}
/// Whether Setup opens on Connect T3 Code alone at launch (`UiUpdate::ShowSetupUpdate`): the relay-only public
/// edition (`relay_public`), a profile whose first Setup was finished (an alpha.2 update), and Connect T3 Code not done
/// since (`relay_setup_done`).
pub(crate) fn update_setup_due(relay_public: bool, s: &crate::settings::Settings) -> bool {
    relay_public && !setup_unfinished(s) && !s.relay_setup_done
}
// ---- end public-t3 ----

/// Heimdall T3's Setup ends with its agent on (Toby, 20 Nov; review F09): the relay is its only agent. Only the Done
/// that finishes the first Setup turns it on, so an Off chosen since is never undone by a later Done.
pub(crate) fn t3_agent_on_at_done(t3: bool, first_finish: bool, dry_run: bool) -> bool {
    t3 && first_finish && dry_run
}

/// Connect T3 Code is on screen (`UiAction::SetupAt`). While it shows, its rows are read again every few seconds, so a
/// by-hand command, an edit elsewhere or T3 Code's first answer turns Continue on without a click (review 20 Nov,
/// F15); T3's catalog is asked again while T3 Code is silent.
mod onboarding;
static T3_SHOWN: AtomicBool = AtomicBool::new(false);
static T3_POLLING: AtomicBool = AtomicBool::new(false);
const T3_POLL: std::time::Duration = std::time::Duration::from_secs(3);
/// The poll's hard end, however long the step stays open.
const T3_POLL_MAX: std::time::Duration = std::time::Duration::from_secs(30 * 60);

fn poll_t3(tools: Arc<crate::bridge::Tools>) {
    // Never in a test: it reads the real home's harness configs and talks to the UI.
    if cfg!(test) || T3_POLLING.swap(true, Ordering::AcqRel) { return; }
    let spawned = std::thread::Builder::new().name("setup-t3-poll".into()).spawn(move || {
        let started = std::time::Instant::now();
        let mut last: Option<ui::T3Setup> = None;
        let mut ticks: u32 = 0;
        while T3_SHOWN.load(Ordering::Acquire) && started.elapsed() < T3_POLL_MAX {
            if !INSTALLING.load(Ordering::Acquire) {
                // A harness installed or signed in while the page shows gets its entry too, once (Connect given).
                write_missing_now(&heimdall_home::data_dir());
                let state = current_t3(ui::T3Install::Idle);
                // (`no_account`, public-t3: T3 is asked again, so signing in shows without a click.)
                if (state.unanswered || state.no_account.is_some() || (crate::edition::PUBLIC && state.connected() && !tools.mcp_actions.lab())) && ticks % 4 == 0 { t3native_catalog(&tools); tools.refresh_relay_catalog(); }
                if last.as_ref() != Some(&state) {
                    ui::Ui::handle().send(ui::UiUpdate::T3Setup(state.clone()));
                    last = Some(state);
                }
            }
            ticks = ticks.wrapping_add(1);
            std::thread::sleep(T3_POLL);
        }
        T3_POLLING.store(false, Ordering::Release);
    });
    if spawned.is_err() { T3_POLLING.store(false, Ordering::Release); }
}
// ---- end t3native ----

pub const VELLA_ID: &str = "dev.vella.dictation";
pub const VELLA_CASK: &str = "tobynoskillson/tap/vella";
static VELLA_INSTALLING: AtomicBool = AtomicBool::new(false);

/// Vella in these folders: an `.app` whose Info.plist names Vella's bundle ID.
pub fn find_vella(dirs: &[std::path::PathBuf]) -> Option<ui::VellaApp> {
    find_app(dirs, VELLA_ID).map(|(path, version)| ui::VellaApp { path, version })
}

/// The first `.app` in these folders whose Info.plist names `id`: its path and version.
fn find_app(dirs: &[std::path::PathBuf], id: &str) -> Option<(std::path::PathBuf, String)> {
    let read = |plist: &str, key: &str| -> Option<String> {
        let after = &plist[plist.find(&format!("<key>{key}</key>"))?..];
        let start = after.find("<string>")? + "<string>".len();
        Some(after[start..start + after[start..].find("</string>")?].trim().to_string())
    };
    dirs.iter().filter_map(|d| std::fs::read_dir(d).ok()).flat_map(|d| d.flatten()).map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "app"))
        .find_map(|path| {
            let plist = std::fs::read_to_string(path.join("Contents/Info.plist")).ok()?;
            (read(&plist, "CFBundleIdentifier")? == id).then(|| (path, read(&plist, "CFBundleShortVersionString").unwrap_or_default()))
        })
}

/// Arsenal (github.com/TobyNoSkillSon/Arsenal): its bundle ID, its Homebrew cask (the public tap), and the MCP bridge
/// inside the app, which finds the running app and its access token on its own (Arsenal's README, "Connect an agent
/// over MCP").
pub const ARSENAL_ID: &str = "dev.arsenal.app";
pub const ARSENAL_CASK: &str = "tobynoskillson/tap/arsenal";
pub const ARSENAL_BRIDGE: &str = "Contents/Helpers/arsenal-mcp";
static ARSENAL_INSTALLING: AtomicBool = AtomicBool::new(false);

/// Arsenal in these folders (`/Applications`, `~/Applications`), when its bridge is inside.
pub fn find_arsenal(dirs: &[std::path::PathBuf]) -> Option<ui::ArsenalApp> {
    find_app(dirs, ARSENAL_ID).filter(|(path, _)| path.join(ARSENAL_BRIDGE).is_file()).map(|(path, version)| ui::ArsenalApp { path, version })
}

pub fn arsenal_install_command(brew: &Path) -> std::process::Command {
    let mut command = std::process::Command::new(brew);
    command.args(["install", "--cask", ARSENAL_CASK]).stdin(std::process::Stdio::null());
    command
}

pub fn current_arsenal(install: ui::T3Install, settings: &crate::settings::Settings) -> ui::ArsenalSetup {
    let home = Env::current().user_home;
    let brews: Vec<&Path> = BREWS.iter().map(Path::new).collect();
    let found = find_arsenal(&t3::install::app_dirs(&home));
    let on = settings.arsenal_mcp.as_deref().is_some_and(Path::is_file);
    ui::ArsenalSetup { found, brew: find_brew(&brews).is_some(), install, on }
}

/// Setup ▸ Arsenal ▸ Use it (or an install that landed): the bridge of the Arsenal found; Not now: none. Returns
/// whether the setting changed.
pub fn set_arsenal(settings: &mut crate::settings::Settings, on: bool, found: Option<&ui::ArsenalApp>) -> bool {
    let next = if on { found.map(|a| a.path.join(ARSENAL_BRIDGE)) } else { None };
    if settings.arsenal_mcp == next { return false; }
    settings.arsenal_mcp = next;
    true
}

/// ---- Foster item 8 (3 Dec): Homebrew's progress shown while it installs ----
/// What a line of `brew install` output means for the person waiting: Homebrew updating itself, the download (with its
/// share when curl prints one), the install, the move into Applications. Other lines change nothing shown.
pub fn brew_stage(line: &str, app: &str) -> Option<String> {
    let l = line.trim();
    if l.is_empty() {
        return None;
    }
    if let Some(pct) = l.strip_suffix('%').and_then(|t| t.rsplit([' ', '#']).next()).and_then(|n| n.trim().parse::<f64>().ok()) {
        return Some(format!("Downloading {app}\u{2026} {:.0}%", pct.clamp(0.0, 100.0)));
    }
    let lower = l.to_lowercase();
    let stage = if lower.contains("updating homebrew") {
        "Updating Homebrew\u{2026}".to_string()
    } else if lower.starts_with("==> tapping") {
        "Adding the Homebrew tap\u{2026}".to_string()
    } else if lower.starts_with("==> downloading") || lower.starts_with("==> fetching") {
        format!("Downloading {app}\u{2026}")
    } else if lower.starts_with("==> installing") {
        format!("Installing {app}\u{2026}")
    } else if lower.starts_with("==> moving") {
        format!("Moving {app} to Applications\u{2026}")
    } else if lower.contains("was successfully installed") {
        format!("{app} is installed")
    } else {
        return None;
    };
    Some(stage)
}

/// Runs a `brew install`, telling `stage` each new step as its output arrives (stdout and stderr, curl's `\r` updates
/// included). Returns its exit status and its stderr, as `output()` would.
pub fn run_brew(mut command: std::process::Command, app: &str, stage: impl Fn(String) + Send + Sync + 'static) -> std::io::Result<(std::process::ExitStatus, String)> {
    use std::io::Read;
    use std::process::Stdio;
    command.stdout(Stdio::piped()).stderr(Stdio::piped()).env("HOMEBREW_NO_ENV_HINTS", "1");
    let mut child = command.spawn()?;
    let stage = std::sync::Arc::new(stage);
    let read = |mut from: Box<dyn Read + Send>, keep: bool| {
        // Each stream keeps its own last step: a line on the other stream between two repeats is not a new step.
        let (stage, last, app) = (stage.clone(), std::sync::Arc::new(std::sync::Mutex::new(String::new())), app.to_string());
        std::thread::spawn(move || {
            let mut all = Vec::new();
            let mut buf = [0u8; 4096];
            let mut line = Vec::new();
            loop {
                // ---- fix1203 review ---- an interrupted read is retried: stopping there left brew blocked on a full
                // pipe and setup waiting on it for ever.
                let n = match from.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                };
                if keep { all.extend_from_slice(&buf[..n]); }
                for &b in &buf[..n] {
                    if b == b'\n' || b == b'\r' {
                        if let Some(s) = brew_stage(&String::from_utf8_lossy(&line), &app) {
                            let mut l = last.lock().unwrap();
                            if *l != s { *l = s.clone(); drop(l); stage(s); }
                        }
                        line.clear();
                    } else {
                        line.push(b);
                    }
                }
            }
            String::from_utf8_lossy(&all).into_owned()
        })
    };
    let out = child.stdout.take().map(|o| read(Box::new(o), false));
    let err = child.stderr.take().map(|e| read(Box::new(e), true));
    let status = child.wait()?;
    if let Some(o) = out { let _ = o.join(); }
    let stderr = err.and_then(|e| e.join().ok()).unwrap_or_default();
    Ok((status, stderr))
}
/// ---- end Foster item 8 ----

/// Homebrew, where its installer puts it (Apple silicon first).
pub fn find_brew(candidates: &[&Path]) -> Option<std::path::PathBuf> {
    candidates.iter().find(|p| p.is_file()).map(|p| p.to_path_buf())
}

const BREWS: [&str; 2] = ["/opt/homebrew/bin/brew", "/usr/local/bin/brew"];

/// The tap Vella's and Arsenal's casks live in.
pub const TAP: &str = "tobynoskillson/tap";

/// `brew trust --tap tobynoskillson/tap`: Homebrew 7 refuses casks from a third-party tap it has not been told to trust
/// ("untrusted tap"), so Setup trusts the tap before each install. Trusting works before the tap is tapped.
pub fn tap_trust_command(brew: &Path) -> std::process::Command {
    let mut command = std::process::Command::new(brew);
    command.args(["trust", "--tap", TAP]).stdin(std::process::Stdio::null()).env("HOMEBREW_NO_ENV_HINTS", "1");
    command
}

/// Trusts the tap, then runs `install` through `run_brew`. A Homebrew older than 7 has no `trust` command and loads
/// every tap, so "Unknown command" there goes straight on to the install; any other trust failure is returned as the
/// install's would be, without installing.
pub fn install_from_tap(brew: &Path, install: std::process::Command, app: &str, stage: impl Fn(String) + Send + Sync + 'static) -> std::io::Result<(std::process::ExitStatus, String)> {
    let trust = tap_trust_command(brew).output()?;
    if !trust.status.success() {
        let err = String::from_utf8_lossy(&trust.stderr).into_owned();
        if !err.contains("Unknown command") {
            eprintln!("setup: brew trust --tap {TAP} failed: {err}");
            return Ok((trust.status, err));
        }
    }
    run_brew(install, app, stage)
}

/// The one command the Install button runs.
pub fn vella_install_command(brew: &Path) -> std::process::Command {
    let mut command = std::process::Command::new(brew);
    command.args(["install", "--cask", VELLA_CASK]).stdin(std::process::Stdio::null());
    command
}

fn current_vella(install: ui::T3Install) -> ui::VellaSetup {
    let home = Env::current().user_home;
    let brews: Vec<&Path> = BREWS.iter().map(Path::new).collect();
    ui::VellaSetup { found: find_vella(&t3::install::app_dirs(&home)), brew: find_brew(&brews).is_some(), install }
}

/// Handles one Setup action; returns what the UI shows next.
pub fn action(p: &mut Pipeline, a: ui::UiAction) -> Vec<ui::UiUpdate> {
    let loc = &home_change::current();
    // ---- t3native ---- Connect T3 Code reads the relay's account, order and catalog as they are now.
    if crate::edition::RELAY_ONLY { note_relay(p); }
    match a {
        ui::UiAction::SetupOpened => {
            let pending = PLAN.lock().unwrap().clone();
            let install = if INSTALLING.load(Ordering::Acquire) { ui::T3Install::Working("Installing T3 Code…".into()) } else { ui::T3Install::Idle };
            let vella = if VELLA_INSTALLING.load(Ordering::Acquire) { ui::T3Install::Working("Installing Vella with Homebrew…".into()) } else { ui::T3Install::Idle };
            let arsenal = if ARSENAL_INSTALLING.load(Ordering::Acquire) { ui::T3Install::Working("Installing Arsenal with Homebrew…".into()) } else { ui::T3Install::Idle };
            vec![
                ui::UiUpdate::Home(home_state(loc, loc.needs_choice(), pending.as_ref(), None)),
                ui::UiUpdate::T3Setup(current_t3(install)),
                ui::UiUpdate::VellaSetup(current_vella(vella)),
                ui::UiUpdate::ArsenalSetup(current_arsenal(arsenal, &p.settings)),
                ui::UiUpdate::HarnessSetup(crate::harness_autonomy::current(&p.data, p.settings.harness_autonomy)),
            ]
        }
        ui::UiAction::ChooseHome(path) => {
            let (plan, state) = choose(loc, home_change::plan(&path));
            *PLAN.lock().unwrap() = plan;
            vec![ui::UiUpdate::Home(state)]
        }
        ui::UiAction::ConfirmHomeMove => {
            let plan = PLAN.lock().unwrap().take();
            confirm(loc, plan, home_change::request, home_change::relaunch)
        }
        ui::UiAction::KeepHome => match home_change::keep() {
            Ok(()) => vec![ui::UiUpdate::Home(home_state(loc, false, None, None))],
            Err(e) => vec![ui::UiUpdate::Home(home_state(loc, loc.needs_choice(), None, Some(e)))],
        },
        // The step on screen, kept only while the first Setup is not done. A step past the model consent page with no
        // download begun (a relaunch, the CLI) starts them, so Getting ready lists every model.
        ui::UiAction::SetupAt(step) => {
            if setup_unfinished(&p.settings) && p.settings.setup_step.as_deref() != Some(step.key().as_str()) {
                p.settings.setup_step = Some(step.key());
                p.save_or_note();
            }
            if past_model_consent(Some(&step.key())) && downloads_wanted(&p.settings) && crate::model_store::global().is_some_and(|d| d.rows().is_empty()) {
                p.start_model_downloads();
            }
            // ---- t3native ---- Connect T3 Code re-reads its rows while it shows.
            if crate::edition::RELAY_ONLY {
                T3_SHOWN.store(step == ui::SetupStep::T3, Ordering::Release);
                if step == ui::SetupStep::T3 {
                    if crate::edition::PUBLIC && !cfg!(test) && !p.tools.mcp_actions.lab() { onboarding::check_update(); }
                    poll_t3(p.tools.clone());
                } else { onboarding::reset(); }
            }
            vec![]
        }
        ui::UiAction::SetupDone => {
            // ---- t3native ---- whether this Done finishes the first Setup (read before the greeting is marked due).
            let first_finish = setup_unfinished(&p.settings);
            T3_SHOWN.store(false, Ordering::Release);
            onboarding::reset();
            if p.settings.setup_step.take().is_some() { p.save_or_note(); }
            // Start: the agent was checked on Getting ready; it starts now, so its first-run greeting can go.
            if crate::edition::PUBLIC && p.settings.dry_run && matches!(p.agent_check, crate::pipeline::setup_ready::AgentCheck::Passed(_)) {
                crate::setup_cli::send(&p.tools, ui::UiAction::SetDryRun(false));
            }
            // ---- t3native ---- Heimdall T3's agent is on when its first Setup finishes, through the menu's Agent on.
            if t3_agent_on_at_done(crate::edition::RELAY_ONLY, first_finish, p.settings.dry_run) {
                crate::setup_cli::send(&p.tools, ui::UiAction::SetDryRun(false));
            }
            // ---- public-t3 ---- Connect T3 Code seen and answered (connected, or gone on without an agent): the update's
            // one-page Setup opens once, not at every launch; the menu's Set Up… and the agent's own cues lead back.
            if crate::edition::PUBLIC && crate::edition::RELAY_ONLY && !p.settings.relay_setup_done {
                p.settings.relay_setup_done = true;
                p.save_or_note();
            }
            // Saved before the send, so a greeting that cannot go yet still goes at the agent's next start.
            if p.settings.first_run_greeted == Some(false) && !p.settings.first_run_greeting_due {
                p.settings.first_run_greeting_due = true;
                p.save_or_note();
            }
            // A fresh setup ends with every agent harness in its no-prompt mode (docs/harness-autonomy.md): always in the
            // personal edition, after Set Up in the public one. After the save above, so Heimdall T3's pass reads Setup
            // as finished (its relay health cue).
            crate::harness_autonomy::start(&p.data, p.settings.harness_autonomy, true);
            p.greet_if_due();
            // Closing Setup no longer quits (the menu's copy of `setup_done`).
            p.runtime_settings_ui();
            vec![]
        }
        // ---- t3native ---- Setup ▸ Connect T3 Code ▸ a harness's Write (Heimdall T3 only sends it).
        ui::UiAction::WriteHarnessMcp(id) => {
            if crate::edition::RELAY_ONLY {
                match write_harness_mcp(&Env::current().user_home, &p.data, &id) {
                    Ok(()) => {
                        *WRITE_ERROR.lock().unwrap() = None;
                        // ---- public-t3 ---- the click is the consent for the relay's own entries.
                        if crate::edition::PUBLIC && !p.settings.relay_entries_allowed {
                            p.settings.relay_entries_allowed = true;
                            p.save_or_note();
                        }
                    }
                    Err(e) => {
                        p.note_line(&format!("Setup: Heimdall's MCP entry for {id} not written: {e}"));
                        // Shown on the page too (review 20 Nov, F15).
                        let label = heimdall_emergency::harness::MCP_HARNESSES.iter().find(|(h, _)| *h == id).map_or(id.as_str(), |(_, l)| *l);
                        *WRITE_ERROR.lock().unwrap() = Some((id.clone(), format!("{label} not written: {e}")));
                    }
                }
            }
            vec![ui::UiUpdate::T3Setup(current_t3(ui::T3Install::Idle))]
        }
        ui::UiAction::ConnectT3 => {
            // ---- public-t3 ---- the click pairs again over a pairing this build cannot read.
            if t3_pairing_unreadable() { t3::client::pair_over_unreadable(); }
            p.settings.t3_connect_allowed = true;
            // ---- public-t3 ---- this version's Connect says it writes Heimdall's entry into each coding agent found, so
            // its click is that consent (the Write and Set Up clicks set the same); alpha.2's saved Connect never was.
            if crate::edition::PUBLIC { p.settings.relay_entries_allowed = true; }
            p.save_or_note();
            t3_consent().store(true, Ordering::Release);
            crate::harness_autonomy::start(&p.data, p.settings.harness_autonomy, true);
            // ---- t3native ---- the relay waiting for T3 starts now (review 20 Nov), and T3's catalog is asked, so
            // Continue knows T3 Code answered (F11).
            if crate::edition::RELAY_ONLY { p.tools.emergency.retry_now(); t3native_catalog(&p.tools); p.tools.refresh_relay_catalog(); }
            // ---- t3native ---- the click is the consent: every harness found gets Heimdall's entry now.
            write_missing_now(&p.data);
            vec![ui::UiUpdate::T3Setup(current_t3(ui::T3Install::Idle))]
        }
        // Coding Agents: Set Up sets every harness found now and at each start; Leave as Is touches nothing. Saved.
        ui::UiAction::SetHarnessAutonomy(on) => {
            p.settings.harness_autonomy = Some(on);
            // ---- public-t3 ---- review 1203 #6: this version's Set Up says it keeps Heimdall's MCP entries too, so its
            // click is that consent; a Set Up carried from alpha.2 (whose text promised no entries) is not.
            if on && crate::edition::PUBLIC { p.settings.relay_entries_allowed = true; }
            p.save_or_note();
            crate::harness_autonomy::start(&p.data, Some(on), false);
            vec![]
        }
        ui::UiAction::SetupT3Help(..) | ui::UiAction::SetupT3Retry | ui::UiAction::SetupT3Login(_) => {
            if !crate::edition::PUBLIC || !crate::edition::RELAY_ONLY || cfg!(test) || p.tools.mcp_actions.lab() { return vec![]; }
            let state = current_t3(ui::T3Install::Idle);
            if !state.connected() { return vec![]; }
            match a {
                ui::UiAction::SetupT3Help(account,model) => onboarding::help(&state, &p.tools.relay_catalog, account, model),
                ui::UiAction::SetupT3Login(id) => onboarding::login(&id, &state),
                _ => { onboarding::retry(&p.tools.relay_catalog); write_missing_now(&heimdall_home::data_dir()); }
            }
            t3native_catalog(&p.tools);
            p.tools.refresh_relay_catalog();
            poll_t3(p.tools.clone());
            vec![ui::UiUpdate::T3Setup(current_t3(ui::T3Install::Idle))]
        }
        ui::UiAction::InstallT3 => {
            if INSTALLING.swap(true, Ordering::AcqRel) {
                return vec![];
            }
            crate::setup_cli::note_t3_install(None);
            let ui_handle = p.ui;
            std::thread::Builder::new()
                .name("t3-install".into())
                .spawn(move || {
                    let send = |u: ui::UiUpdate| if let Some(h) = &ui_handle { h.send(u) };
                    let user_apps = Env::current().user_home.join("Applications");
                    let progress = |stage: t3::install::Stage| {
                        let text = match stage {
                            t3::install::Stage::Checking => "Finding the newest T3 Code…",
                            t3::install::Stage::Downloading => "Downloading T3 Code…",
                            t3::install::Stage::Verifying => "Checking T3 Code's signature…",
                            t3::install::Stage::Copying => "Installing T3 Code…",
                        };
                        send(ui::UiUpdate::T3Setup(current_t3(ui::T3Install::Working(text.into()))));
                    };
                    let result = t3::install::install(&t3::install::Https, t3::install::FEED, t3::install::arch(), &user_apps, &t3::install::official_requirement(), &progress);
                    INSTALLING.store(false, Ordering::Release);
                    crate::setup_cli::note_t3_install(result.as_ref().err().map(|e| e.to_string()));
                    match result {
                        Ok(app) => {
                            eprintln!("setup: T3 Code installed at {}", app.display());
                            send(ui::UiUpdate::T3Setup(current_t3(ui::T3Install::Idle)));
                        }
                        Err(e) => {
                            eprintln!("setup: T3 Code install failed: {e}");
                            send(ui::UiUpdate::T3Setup(current_t3(ui::T3Install::Failed(e))));
                        }
                    }
                })
                .ok();
            vec![ui::UiUpdate::T3Setup(current_t3(ui::T3Install::Working("Finding the newest T3 Code…".into())))]
        }
        ui::UiAction::InstallArsenal => {
            let brews: Vec<&Path> = BREWS.iter().map(Path::new).collect();
            let Some(brew) = find_brew(&brews) else { return vec![ui::UiUpdate::ArsenalSetup(current_arsenal(ui::T3Install::Idle, &p.settings))] };
            if ARSENAL_INSTALLING.swap(true, Ordering::AcqRel) {
                return vec![];
            }
            let ui_handle = p.ui;
            let settings = p.settings.clone();
            std::thread::Builder::new()
                .name("arsenal-install".into())
                .spawn(move || {
                    // Homebrew's steps show under the card as they come (Foster item 8).
                    let (stage_ui, stage_settings) = (ui_handle, settings.clone());
                    let result = install_from_tap(&brew, arsenal_install_command(&brew), "Arsenal", move |stage| {
                        if let Some(h) = &stage_ui { h.send(ui::UiUpdate::ArsenalSetup(current_arsenal(ui::T3Install::Working(stage), &stage_settings))) }
                    });
                    ARSENAL_INSTALLING.store(false, Ordering::Release);
                    let home = Env::current().user_home;
                    let install = match result {
                        // Installed where Heimdall does not find it with its bridge: said, not retried silently.
                        Ok((status, _)) if status.success() && find_arsenal(&t3::install::app_dirs(&home)).is_none() => {
                            ui::T3Install::Failed("Arsenal installed, but its MCP bridge was not found.".into())
                        }
                        Ok((status, _)) if status.success() => ui::T3Install::Idle,
                        Ok((_, err)) => {
                            eprintln!("setup: brew install --cask {ARSENAL_CASK} failed: {err}");
                            ui::T3Install::Failed(err.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("Homebrew could not install Arsenal.").trim().to_string())
                        }
                        Err(e) => ui::T3Install::Failed(format!("Homebrew did not start: {e}")),
                    };
                    // Setup sends Use it (`SetArsenal(true)`) when it sees Arsenal here.
                    if let Some(h) = &ui_handle { h.send(ui::UiUpdate::ArsenalSetup(current_arsenal(install, &settings))) }
                })
                .ok();
            vec![ui::UiUpdate::ArsenalSetup(current_arsenal(ui::T3Install::Working("Installing Arsenal with Homebrew…".into()), &p.settings))]
        }
        ui::UiAction::InstallVella => {
            let brews: Vec<&Path> = BREWS.iter().map(Path::new).collect();
            let Some(brew) = find_brew(&brews) else { return vec![ui::UiUpdate::VellaSetup(current_vella(ui::T3Install::Idle))] };
            if VELLA_INSTALLING.swap(true, Ordering::AcqRel) {
                return vec![];
            }
            let ui_handle = p.ui;
            std::thread::Builder::new()
                .name("vella-install".into())
                .spawn(move || {
                    let stage_ui = ui_handle;
                    let result = install_from_tap(&brew, vella_install_command(&brew), "Vella", move |stage| {
                        if let Some(h) = &stage_ui { h.send(ui::UiUpdate::VellaSetup(current_vella(ui::T3Install::Working(stage)))) }
                    });
                    VELLA_INSTALLING.store(false, Ordering::Release);
                    let install = match result {
                        Ok((status, _)) if status.success() => ui::T3Install::Idle,
                        Ok((_, err)) => {
                            eprintln!("setup: brew install --cask {VELLA_CASK} failed: {err}");
                            ui::T3Install::Failed(err.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("Homebrew could not install Vella.").trim().to_string())
                        }
                        Err(e) => ui::T3Install::Failed(format!("Homebrew did not start: {e}")),
                    };
                    if let Some(h) = &ui_handle { h.send(ui::UiUpdate::VellaSetup(current_vella(install))) }
                })
                .ok();
            vec![ui::UiUpdate::VellaSetup(current_vella(ui::T3Install::Working("Installing Vella with Homebrew…".into())))]
        }
        _ => vec![],
    }
}

#[cfg(test)]
#[path = "setup_wizard_tests.rs"]
mod tests;
