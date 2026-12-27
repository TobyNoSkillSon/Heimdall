//! Every agent harness stays in its no-prompt mode (Toby, 2 Nov 22:46; docs/harness-autonomy.md). At each start, and
//! when setup finishes or T3 is connected, `heimdall_emergency::harness::ensure` checks Claude Code (every config
//! folder), T3 Code's Claude launch variable, Codex, OpenCode and Grok, and writes back whatever an update or a
//! settings screen changed, Heimdall's MCP entry in each included. Anything set back is one island line naming the harnesses; nothing drifted, nothing shown.
//!
//! The personal edition always does it (Toby decided, 2 Nov 23:20: "make sure it's set up that way for users"). The
//! public edition asks once, in Setup's Coding Agents step (`Settings::harness_autonomy`): Set Up sets them and keeps
//! them so at each start; Leave as Is never touches them. Only the installed app writes (an app bundle with its
//! `heimdall-emergency` beside it): a lab or test build never touches the harnesses' real settings, and the hooks
//! always point at the installed CLI.
use heimdall_emergency::harness::{self, McpEntry, Report, Setup};
use std::path::{Path, PathBuf};

/// The island line's id: one line however many harnesses drifted.
const NOTICE: &str = "harness-autonomy";

/// The bundled CLI beside this app's binary, when this is an installed bundle.
pub fn bundled_cli() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let home = PathBuf::from(std::env::var_os("HOME")?);
    if !installed_bundle(&exe, &home) { return None; }
    exe.parent().map(|p| p.join("heimdall-emergency")).filter(|p| p.exists())
}

/// An app binary in an Applications folder (`~/Applications` or `/Applications`), the only places Heimdall installs.
/// A candidate in `dist/` or a lab bundle started with the real home never points the hooks at itself (fresh review,
/// 3 Nov: deleted, it would leave every Claude session's hooks failing until the installed app started again).
pub fn installed_bundle(exe: &Path, home: &Path) -> bool {
    let s = exe.to_string_lossy();
    let parent_ok = [home.join("Applications"), PathBuf::from("/Applications")].iter()
        .any(|apps| exe.parent().and_then(Path::parent).and_then(Path::parent).and_then(Path::parent) == Some(apps.as_path()));
    s.contains(".app/Contents/MacOS/") && parent_ok
}

/// Whether this install sets the harnesses: the personal edition always; the public edition after Set Up only.
pub fn wanted(public: bool, choice: Option<bool>) -> bool {
    !public || choice == Some(true)
}

/// The hooks and Heimdall's MCP server, both from the installed CLI (Toby, 19 Nov 15:31: every harness T3 runs reaches
/// Heimdall through `heimdall-emergency mcp`). No `--data-dir` when `data` is Heimdall's default folder, as `mcp install`.
fn setup<'a>(user: &'a Path, data: &Path, cli: &Path, backups: &'a Path, daily: bool) -> Setup<'a> {
    let mcp = McpEntry { cli: cli.to_path_buf(), data: data.to_path_buf(), default_data: data == heimdall_emergency::default_data() };
    // ---- t3native ---- Heimdall T3 points the harnesses' deny-list and approval hook at its own CLI and data folder only
    // while it is the daily Heimdall (`daily`: no other Heimdall runs; parity gap 2, 21 Nov, `t3native_daily`), so its
    // deny list, card grants and GO INSTALL are the ones the hook reads; beside a running Heimdall it leaves that app's
    // hook alone. Its `heimdall_t3` entries are Setup's and `t3_refresh`'s, never this pass. (t3-coexist: the public
    // relay-only edition has no other Heimdall beside it and keeps the pass it had.)
    if crate::edition::COEXIST {
        let hook_command = daily.then(|| heimdall_emergency::approvals::hook_command(cli, data));
        return Setup { user, hook_command, backups: Some(backups), mcp: None };
    }
    let _ = daily;
    Setup { user, hook_command: Some(heimdall_emergency::approvals::hook_command(cli, data)), backups: Some(backups), mcp: Some(mcp) }
}

/// One pass over `user`'s harnesses, the same at first run and at every start: None when nothing may be touched (not
/// wanted, or no installed CLI for the hooks); else what was found and set back. Each file is backed up under
/// `<data>/harness-backups` before its first rewrite.
pub fn pass(public: bool, choice: Option<bool>, user: &Path, data: &Path, cli: Option<&Path>, daily: bool) -> Option<Report> {
    if !wanted(public, choice) { return None; }
    let backups = data.join("harness-backups");
    let cli = cli?;
    // ---- t3native ---- the hook found before Heimdall T3 first takes it, kept for a hand rollback.
    if crate::edition::COEXIST && daily { let _ = crate::t3native_daily::keep_hook_before(&user.join(".claude/settings.json"), &backups); }
    Some(harness::ensure(&setup(user, data, cli, &backups, daily), true))
}

/// Setup's Coding Agents step: each harness found, whether it already works without asking and whether the deny list
/// guards it, the deny list, and the saved choice. Reads only. Without the installed CLI (a lab build) the hooks are not
/// judged.
pub fn setup_state(user: &Path, data: &Path, cli: Option<&Path>, chosen: Option<bool>) -> ui::HarnessSetup {
    let backups = data.join("harness-backups");
    let s = match cli {
        Some(cli) => setup(user, data, cli, &backups, crate::t3native_daily::daily_cached()),
        None => Setup { user, hook_command: None, backups: None, mcp: None },
    };
    ui::HarnessSetup {
        rows: harness::status(&s).into_iter().map(|(h, ready)| ui::HarnessRow { name: h.to_string(), ready, guarded: harness::GUARDED.contains(&h) }).collect(),
        deny: heimdall_emergency::deny::SUMMARY.iter().map(|s| s.to_string()).collect(),
        chosen,
    }
}

/// The island line for what was set back, or None when nothing was.
pub fn notice_text(report: &Report) -> Option<String> {
    let fixed: Vec<&str> = report.harnesses().into_iter().filter(|h| report.drift.iter().any(|d| d.harness == *h && d.fixed)).collect();
    (!fixed.is_empty()).then(|| format!("No-prompt mode restored · {}", fixed.join(", ")))
}

fn user_home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Setup's Coding Agents step as this Mac is now.
pub fn current(data: &Path, chosen: Option<bool>) -> ui::HarnessSetup {
    user_home().map(|u| setup_state(&u, data, bundled_cli().as_deref(), chosen)).unwrap_or_default()
}

/// Checks and re-applies on its own thread; nothing waits for it. `choice` is `Settings::harness_autonomy`. Setup's
/// step is refreshed afterwards. `announce`: the island line for what was set back (not for Set Up itself, where
/// nothing was "restored").
pub fn start(data: &Path, choice: Option<bool>, announce: bool) {
    // ---- t3native ---- its own MCP entries refreshed and the relay's harness checked (review 20 Nov, F10); relay-only.
    if crate::edition::RELAY_ONLY { t3_start(data, announce); }
    let public = crate::edition::PUBLIC;
    if !wanted(public, choice) { return; }
    let Some(cli) = bundled_cli() else { return };
    let data = data.to_path_buf();
    // ---- t3native ---- Heimdall T3 (review 21 Nov, 1 and 6): the pass runs at once as before, with the hook only while
    // it holds it (`daily_cached`); the hook watcher runs it again, with the hook, each time Heimdall T3 becomes the
    // daily Heimdall (at start when nobody else runs, and after another Heimdall has quit). One watcher per process.
    // Round 3 review (sol B7, S7): the owner is asked again just before the write (another Heimdall may have started since
    // the last check), and once more after it: one that started meanwhile gets the hook from before back. The run says
    // whether its writes went through, so the watcher tries a failed take again.
    let (hb_data, hb_cli) = (data.clone(), cli.clone());
    let hand_back = move || {
        let Some(user) = user_home() else { return };
        let ours = heimdall_emergency::approvals::hook_command(&hb_cli, &hb_data);
        match heimdall_emergency::daily::hand_back(&user.join(".claude/settings.json"), &hb_data.join("harness-backups"), &ours) {
            Ok(true) => eprintln!("deny-list hook: handed back to the Heimdall that came back"),
            Ok(false) => {}
            Err(e) => eprintln!("deny-list hook: not handed back: {e}"),
        }
    };
    let after = hand_back.clone();
    let run = move |daily: bool| -> bool {
        let Some(user) = user_home() else { return false };
        let daily = daily && (!crate::edition::COEXIST || crate::t3native_daily::other_now().is_none());
        let Some(report) = pass(public, choice, &user, &data, Some(&cli), daily) else { return true };
        if crate::edition::COEXIST && daily && crate::t3native_daily::other_now().is_some() { after(); }
        // The warnings (Antigravity's two configs drifting, bug note 2026-11-26T01-17-46) reach the log too.
        if !report.drift.is_empty() || !report.errors.is_empty() || !report.warnings.is_empty() { eprintln!("harness autonomy:\n{}", report.lines()); }
        let ui = ui::Ui::handle();
        if let Some(text) = notice_text(&report).filter(|_| announce) {
            ui.send(ui::UiUpdate::AgentNotice(ui::agent_notice::AgentNotice::line(NOTICE, text, ui::agent_notice::NoticeKind::Info)));
        }
        ui.send(ui::UiUpdate::HarnessSetup(setup_state(&user, &data, Some(&cli), choice)));
        report.errors.is_empty()
    };
    if crate::edition::COEXIST && crate::t3native_daily::watch_hook(run.clone(), hand_back) { return; }
    let _ = std::thread::Builder::new().name("harness-autonomy".into()).spawn(move || { run(crate::t3native_daily::daily_cached()); });
}

// ---- t3native ----
/// The island line and health cue of Heimdall T3's MCP entries.
const MCP_NOTICE: &str = "harness-mcp-t3";

/// What Heimdall T3's start-up pass over its MCP entries did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct T3Refresh {
    /// The harnesses whose entry was written again ("Codex").
    pub repaired: Vec<String>,
    pub errors: Vec<String>,
    /// The relay's harness has Heimdall T3's entry as this install wants it (true when no relay harness is known).
    pub relay_ok: bool,
}

/// Heimdall T3 at each start (review 20 Nov, F10): each of its own entries (`mcp::NAME`, `heimdall_t3`) that exists but
/// differs from `entry` (a moved app, a rollback copy, a disabled Codex entry) is written again, backed up first. A
/// harness with no entry gets one only when it is in `add` (parity gap 3, 21 Nov: Setup finished, as with settings
/// copied from the installed Heimdall, so Setup's Connect step never runs: the relay's harness and Claude Code get
/// theirs at start); the rest get none (Setup writes them), and nothing else is touched: no hook, no other server, so the
/// installed Heimdall's `heimdall` entry and deny-list hook stay as they are. `relay`: the harness the relay runs on
/// (`harness::MCP_HARNESSES` id), checked after.
pub fn t3_refresh(user: &Path, entry: McpEntry, backups: &Path, relay: Option<&str>, add: &[&str]) -> T3Refresh {
    let setup = Setup { user, hook_command: None, backups: Some(backups), mcp: Some(entry) };
    let mut out = T3Refresh { relay_ok: true, ..Default::default() };
    for (id, label) in harness::MCP_HARNESSES {
        if harness::mcp_written(&setup, id) || !(harness::mcp_present(&setup, id) || add.contains(&id)) { continue; }
        let r = harness::ensure_mcp(&setup, id, true);
        if r.errors.is_empty() && r.drift.iter().any(|d| d.fixed) { out.repaired.push(label.to_string()); }
        out.errors.extend(r.errors);
    }
    if let Some(id) = relay { out.relay_ok = harness::mcp_written(&setup, id); }
    out
}

/// The health cue for the relay's harness: red while the first Setup is finished and the harness the relay runs on
/// (`label`) has no working Heimdall T3 entry; otherwise cleared.
pub fn t3_mcp_cue(label: Option<&str>, relay_ok: bool, setup_done: bool) -> ui::HealthCue {
    match label {
        Some(label) if !relay_ok && setup_done => ui::HealthCue::Problem {
            key: MCP_NOTICE.into(),
            part: ui::Part::Agent,
            label: format!("{label} can\u{2019}t reach Heimdall"),
            action: "Open Setup \u{25b8} Connect T3 Code to write its entry".into(),
            control: ui::HealthControl::OpenMenu,
        },
        _ => ui::HealthCue::Clear { key: MCP_NOTICE.into() },
    }
}

/// `t3_refresh` on its own thread with this install's entry: only the installed app (a build folder's CLI never goes
/// into a harness's config), then the island line for what was set back (`announce`) and the relay's health cue.
fn t3_start(data: &Path, announce: bool) {
    let Some(cli) = bundled_cli() else { return };
    let data = data.to_path_buf();
    let _ = std::thread::Builder::new().name("harness-mcp-t3".into()).spawn(move || {
        let Some(user) = user_home() else { return };
        // ---- t3native ---- standing in for the installed Heimdall (`takeover`), the entry is the installed Heimdall's
        // `heimdall`: written only while no other Heimdall runs, the deny-list hook's rule; beside a running Heimdall
        // that app's entry stays its own.
        if let Some(other) = takeover_blocked(heimdall_emergency::takeover::active(), crate::t3native_daily::other_now) {
            eprintln!("harness mcp: {other} is running and keeps its heimdall entry; Heimdall writes it at its next start");
            return;
        }
        let settings = crate::settings::Settings::load(&data.join("settings.json")).unwrap_or_default();
        if !entries_allowed(crate::edition::PUBLIC, &settings) { return; }
        let order = if settings.relay_order.is_empty() { agent::emergency::default_order() } else { settings.relay_order.clone() };
        let relay = crate::setup_wizard::relay_harness(settings.agent_relay_account.as_deref(), &order, &[]);
        let setup_done = !crate::setup_wizard::setup_unfinished(&settings);
        // ---- public-t3 ---- in public, a harness is known only once its account is picked (T3's accounts are not read
        // here): on Automatic nothing is added or warned about, and `ensure_relay_entry` writes the one the relay takes.
        let relay = relay.filter(|_| !crate::edition::PUBLIC || settings.agent_relay_account.is_some());
        let add = if crate::edition::PUBLIC { relay.filter(|_| setup_done).into_iter().collect() } else { t3_add(relay, setup_done) };
        let out = t3_refresh(&user, crate::setup_wizard::t3_entry(cli, &data), &data.join("harness-backups"), relay, &add);
        if !out.repaired.is_empty() || !out.errors.is_empty() { eprintln!("harness mcp: repaired {:?}; errors {:?}", out.repaired, out.errors); }
        let ui = ui::Ui::handle();
        if announce && !out.repaired.is_empty() {
            let text = format!("Heimdall\u{2019}s MCP entry restored \u{b7} {}", out.repaired.join(", "));
            ui.send(ui::UiUpdate::AgentNotice(ui::agent_notice::AgentNotice::line(MCP_NOTICE, text, ui::agent_notice::NoticeKind::Info)));
        }
        let label = relay.and_then(|id| harness::MCP_HARNESSES.iter().find(|(h, _)| *h == id)).map(|(_, l)| *l);
        ui.send(ui::UiUpdate::Health(t3_mcp_cue(label, out.relay_ok, setup_done)));
    });
}

/// ---- t3native ---- Whether Heimdall T3's start leaves the MCP entries alone: standing in for the installed Heimdall
/// (`active`) while another Heimdall runs (`other`, asked only then). The name of the one running, if so.
pub fn takeover_blocked(active: bool, other: impl FnOnce() -> Option<&'static str>) -> Option<&'static str> {
    if active { other() } else { None }
}

/// ---- t3native ---- Before the relay runs on `instance` (a launch, or Toby's pick moving it in place), that harness's
/// Heimdall entry is written when it is missing: Antigravity's is written no other way (Toby, 21 Nov 17:22: any provider
/// signed into T3 Code). Only the installed app writes, and standing in for the installed Heimdall only while no other
/// Heimdall runs. Blocking file work; the harness of an instance is resolved by the same driver registry as Setup.
#[cfg_attr(not(feature = "relay-only"), allow(dead_code))]
pub fn ensure_relay_entry(data: &Path, instance: &str) {
    // ---- public-t3 ---- never without the user's consent (Write or Set Up).
    if crate::edition::PUBLIC && !entries_allowed(true, &crate::settings::Settings::load(&data.join("settings.json")).unwrap_or_default()) { return; }
    let Some(id) = heimdall_emergency::driver::profile(instance) else { return };
    let Some(cli) = bundled_cli() else { return };
    if takeover_blocked(heimdall_emergency::takeover::active(), crate::t3native_daily::other_now).is_some() { return; }
    let Some(user) = user_home() else { return };
    let backups = data.join("harness-backups");
    let setup = Setup { user: &user, hook_command: None, backups: Some(&backups), mcp: Some(crate::setup_wizard::t3_entry(cli, data)) };
    if harness::mcp_written(&setup, id) { return; }
    let r = harness::ensure_mcp(&setup, id, true);
    if r.errors.is_empty() && harness::mcp_written(&setup,id) { eprintln!("harness mcp: Heimdall's entry written for {id} before the relay runs there"); } else { eprintln!("harness mcp: {id}: {:?}", r.errors); }
}

/// ---- public-t3 ---- Whether Heimdall may write its MCP entries into the coding agents' configs by itself: in the
/// public edition only after the user's own click in this version, Write on Connect T3 Code or Coding Agents ▸ Set Up
/// (both set `relay_entries_allowed`); Leave as Is and an update touch nothing (docs/harness-autonomy.md). Review 1203
/// #6: alpha.2's Set Up (`harness_autonomy` carried over) promised no MCP entries, so it is not that consent. The other
/// editions as before.
pub fn entries_allowed(public: bool, s: &crate::settings::Settings) -> bool {
    !public || s.relay_entries_allowed
}

/// The harnesses whose missing `heimdall_t3` entry the start writes: none before the first Setup (its Connect step
/// writes them, with consent); after it, the relay's harness and Claude Code (parity gap 3, 21 Nov).
pub fn t3_add(relay: Option<&'static str>, setup_done: bool) -> Vec<&'static str> {
    if !setup_done { return vec![]; }
    let mut add = vec!["claude"];
    if let Some(r) = relay.filter(|r| *r != "claude") { add.push(r); }
    add
}
// ---- end t3native ----

#[cfg(test)]
#[path = "harness_autonomy_tests.rs"]
mod tests;
