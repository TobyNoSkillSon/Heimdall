//! The home folder from the app's side (docs/home.md): fixing it at start, and changing it from the setup wizard or
//! settings. UI-free. A change is planned (`plan`, shown to the user), requested (`request`, written into the pointer),
//! then the app starts a fresh copy of itself (`relaunch`) and quits; the new copy moves the folder before it opens it.

use heimdall_home::{Applied, Env, Location, MovePlan, Source};
use std::path::{Path, PathBuf};

/// Where home and Heimdall's own files are for this run. `source` says whether a home was picked
/// (`needs_choice()`): `Fresh` and `Legacy` show the wizard's home step.
pub fn current() -> Location {
    heimdall_home::current().clone()
}

/// What moving home to `new_home` would do (size, same volume, the link left behind). Writes nothing.
pub fn plan(new_home: &Path) -> Result<MovePlan, String> {
    plan_in(&Env::current(), heimdall_home::current(), new_home)
}

/// Records the move for the next start (or just the new home when nothing exists yet). The caller then calls
/// `relaunch` and quits.
pub fn request(new_home: &Path) -> Result<MovePlan, String> {
    request_in(&Env::current(), heimdall_home::current(), new_home)
}

/// Keeps the home shown as the choice, with nothing moved (the setup wizard's Continue).
pub fn keep() -> Result<(), String> {
    keep_in(&Env::current(), heimdall_home::current())
}

pub fn plan_in(env: &Env, loc: &Location, new_home: &Path) -> Result<MovePlan, String> {
    heimdall_home::plan_move(env, loc, new_home)
}

pub fn request_in(env: &Env, loc: &Location, new_home: &Path) -> Result<MovePlan, String> {
    // A profile named at launch (`--data-dir`, `HEIMDALL_DATA`: lab runs, tests) is not the pointer's to move.
    if loc.source == Source::Env {
        return Err("This Heimdall was started on a named data folder; its home can't be changed here.".into());
    }
    let plan = plan_in(env, loc, new_home)?;
    if heimdall_home::source_present(&plan)? {
        heimdall_home::request_move(env, loc, &plan)?;
    } else {
        heimdall_home::set_home(env, &plan.to_home)?;
    }
    Ok(plan)
}

/// A fresh profile records its home; the personal edition's legacy profile records its home and its current data
/// folder, so nothing moves. A home already chosen, or a folder named at launch, records nothing.
pub fn keep_in(env: &Env, loc: &Location) -> Result<(), String> {
    match loc.source {
        // ---- t3native ---- Heimdall T3's fresh files are in its own folder: kept there, never `<home>/.heimdall` (review
        // 20 Nov: that is the public edition's fresh folder, and everything written so far would be left behind).
        Source::Fresh if env.bundle_id == heimdall_home::T3_ID => heimdall_home::write_pointer(env, &heimdall_home::Pointer { home: loc.home.clone(), data: Some(loc.data.clone()), pending: None }),
        Source::Fresh => heimdall_home::set_home(env, &loc.home),
        Source::Legacy => heimdall_home::write_pointer(env, &heimdall_home::Pointer { home: loc.home.clone(), data: Some(loc.data.clone()), pending: None }),
        Source::Env | Source::Pointer => Ok(()),
    }
}

/// Starts a fresh copy of the running app once this process has exited (`open -n`, through LaunchServices, so the
/// new copy reads the pointer rather than this process's environment). The caller quits right after. Errors when
/// this binary is not inside an app bundle.
pub fn relaunch() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let app = bundle_of(&exe).ok_or_else(|| format!("{} is not inside an app; start it again by hand.", exe.display()))?;
    let launch = ["/usr/bin/open".to_string(), "-n".into(), app.to_string_lossy().into_owned()];
    crate::watchdog::spawn_relaunch(std::process::id(), &launch).map_err(|e| format!("{e:#}"))
}

/// `X.app` for `X.app/Contents/MacOS/<exe>` (also the move offer's, `relocate.rs`).
pub(crate) fn bundle_of(exe: &Path) -> Option<PathBuf> {
    exe.ancestors().nth(3).filter(|p| p.extension().is_some_and(|e| e == "app")).map(Path::to_path_buf)
}

pub type MoveOutcome = Option<Result<Option<Applied>, String>>;

// A failed move can be logged later only if the original profile is still safe to open.
// Check after recovery, before migration, folder setup or diagnostics can write anything.
fn prepare_profile(env: &Env, explicit: Option<&Path>) -> Result<MoveOutcome, String> {
    if explicit.is_some() || env.data_override.is_some() {
        return Ok(None);
    }
    let moved = heimdall_home::apply_pending(env);
    heimdall_home::ensure_available(env)?;
    Ok(Some(moved))
}

/// App start, single-threaded and before anything opens the data folder: performs a move asked for last run (only
/// the app on its own profile; never with `--data-dir` or an inherited `HEIMDALL_DATA`), fixes this process's
/// location (`explicit` wins) and exports it, so every child (agent, workers, CLIs, islands) uses the same folders;
/// in the public edition that includes the islands folder (`FLOATING_ISLANDS_DIR`).
/// Returns the move's outcome for the log, which is not open yet.
pub fn start(explicit: Option<&Path>) -> Result<MoveOutcome, String> {
    forget_inherited();
    forget_agent_session();
    let env = Env::current();
    let moved = prepare_profile(&env, explicit)?;
    // ---- rename (pub1204/rename) ---- Heimdall T3 became Heimdall (Toby, 4 Dec 09:58): its data folder `Heimdall T3`
    // is renamed in place to `Heimdall Data` once, with a link left at the old name, before anything resolves or opens
    // it (`heimdall_home::rename`). Only the live app on its own folder; a refused rename leaves it on `Heimdall T3`.
    if crate::edition::T3_IDENTITY && explicit.is_none() && env.data_override.is_none() {
        let outcome = heimdall_home::rename::migrate(&env);
        if matches!(outcome, heimdall_home::rename::Outcome::Renamed { .. }) {
            RENAMED_NOW.store(true, std::sync::atomic::Ordering::Release);
        }
        let _ = RENAME_LINE.set(outcome.line());
    }
    let mut loc = heimdall_home::resolve_in(&env);
    if let Some(data) = explicit {
        loc = Location { data: data.to_path_buf(), source: Source::Env, ..loc };
    }
    std::env::set_var("HEIMDALL_DATA", &loc.data);
    std::env::set_var("HEIMDALL_HOME", &loc.home);
    std::env::set_var(EXPORTED, "1");
    // The public edition's islands live in its own data folder; an inherited folder (a lab run) still wins.
    // ---- t3native ---- Heimdall T3's islands too: never the installed Heimdall's lists (review 20 Nov;
    // docs/t3native/one-folder.md).
    if let Some(dir) = crate::islands::live::edition_dir(crate::edition::PUBLIC || crate::edition::T3_IDENTITY, &loc.data) {
        if std::env::var_os("FLOATING_ISLANDS_DIR").is_none_or(|d| d.is_empty()) {
            std::env::set_var("FLOATING_ISLANDS_DIR", dir);
            std::env::set_var(EXPORTED_ISLANDS, "1");
        }
    }
    // ---- t3native: the one folder: its own paths after a move, the voice weights (docs/t3native/one-folder.md) ----
    #[cfg(feature = "t3-coexist")]
    crate::t3native_folder::start(&loc.data, &loc.home, &env.user_home, loc.source == Source::Env);
    // ---- end t3native ----
    heimdall_home::init(loc);
    Ok(moved)
}

/// ---- rename ---- What this start's data folder rename did, logged by `log_start` once the log is open.
static RENAME_LINE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
static RENAMED_NOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Whether this start renamed the data folder (the first start of a renamed build): the login item is registered once
/// more for the app's new bundle path (`main.rs`).
pub fn renamed_now() -> bool {
    RENAMED_NOW.load(std::sync::atomic::Ordering::Acquire)
}

/// Marks the folder variables this app exported for its children. A copy it relaunched (`open -n` keeps the
/// caller's environment, as do the updater's and the watchdog's restarts), or another Heimdall its agent opened,
/// inherits them; they name that run's folders, so the live app drops them before it reads anything. A
/// `HEIMDALL_DATA` set by hand or by a test carries no mark and still wins.
pub(crate) const EXPORTED: &str = "HEIMDALL_FOLDERS_EXPORTED";
const EXPORTED_ISLANDS: &str = "HEIMDALL_ISLANDS_EXPORTED";

/// Drops folder variables a Heimdall app exported (see `EXPORTED`). Live app start only; child modes keep them.
pub fn forget_inherited() {
    if std::env::var_os(EXPORTED).is_some() {
        for key in ["HEIMDALL_DATA", "HEIMDALL_HOME", EXPORTED] {
            std::env::remove_var(key);
        }
    }
    if std::env::var_os(EXPORTED_ISLANDS).is_some() {
        std::env::remove_var("FLOATING_ISLANDS_DIR");
        std::env::remove_var(EXPORTED_ISLANDS);
    }
}

/// Drops what an agent session's shell left in this process (bug 24 Nov 11:43): `open` keeps the caller's
/// environment, so a Heimdall a Claude Code agent restarted (the night install, 04:04) carried that agent's
/// `CLAUDE_CONFIG_DIR=~/.claude-account2` and session markers, and every `claude` child (the persona sessions) ran on
/// that one account. Heimdall's children choose their account themselves. Live app start only.
pub fn forget_agent_session() {
    for key in agent_session_keys(std::env::vars_os().filter_map(|(k, _)| k.into_string().ok())) {
        std::env::remove_var(key);
    }
}

/// Which of `keys` `forget_agent_session` drops: `CLAUDE_CONFIG_DIR` always; when an agent session's markers are there
/// (`CLAUDECODE`, `CLAUDE_CODE_*`), the rest of that session's variables too.
pub fn agent_session_keys(keys: impl Iterator<Item = String>) -> Vec<String> {
    let keys: Vec<String> = keys.collect();
    let session = keys.iter().any(|k| k == "CLAUDECODE" || k.starts_with("CLAUDE_CODE_"));
    keys.into_iter().filter(|k| k == "CLAUDE_CONFIG_DIR" || (session && (k == "CLAUDECODE" || k.starts_with("CLAUDE_CODE_")
        || ["CLAUDE_PID", "CLAUDE_AGENT_SDK_VERSION", "CLAUDE_EFFORT", "AI_AGENT", "ANTHROPIC_SMALL_FAST_MODEL"].contains(&k.as_str())
        || k.starts_with("ANTHROPIC_DEFAULT_")))).collect()
}

/// The start's log lines: where Heimdall lives, and what a pending move did.
pub fn log_start(moved: MoveOutcome) {
    let loc = heimdall_home::current();
    eprintln!("Heimdall home: {} (data {}, {:?})", loc.home.display(), loc.data.display(), loc.source);
    match moved {
        Some(Ok(Some(applied))) => eprintln!("Heimdall home: moved: {applied:?}"),
        Some(Err(e)) => eprintln!("Heimdall home: the move did not happen; the files stay where they were: {e}"),
        _ => {}
    }
    if let Some(Some(line)) = RENAME_LINE.get() {
        eprintln!("{line}");
    }
    for line in crate::t3native_folder::take_lines() {
        eprintln!("{line}");
    }
    // ---- t3native ---- the installed Heimdall's gaze calibration, on the first run only (`t3native_gaze`).
    #[cfg(feature = "t3-coexist")]
    if let Some(line) = crate::t3native_gaze::first_run(&loc.data, &heimdall_home::Env::current().user_home, loc.source == Source::Env) {
        eprintln!("{line}");
    }
}

#[cfg(test)]
#[path = "home_change_tests.rs"]
mod tests;

#[cfg(test)]
#[test]
fn unavailable_pending_profile_blocks_start_until_the_original_returns() {
    use std::fs;
    let user = tempfile::tempdir().unwrap();
    let mut env = Env {
        user_home: user.path().to_owned(), bundle_id: heimdall_home::PUBLIC_ID.into(),
        data_override: None, home_override: None,
    };
    let loc = heimdall_home::resolve_in(&env);
    fs::create_dir_all(&loc.data).unwrap();
    fs::write(loc.data.join("settings.json"), b"original").unwrap();
    let destination = user.path().join("destination");
    fs::create_dir(&destination).unwrap();
    let plan = request_in(&env, &loc, &destination).unwrap();
    let pointer = fs::read(env.pointer_path()).unwrap();
    let offline = user.path().join("offline");
    fs::rename(&plan.from, &offline).unwrap();

    assert!(prepare_profile(&env, None).is_err());
    assert!(!plan.from.exists());
    assert_eq!(fs::read(env.pointer_path()).unwrap(), pointer);
    assert_eq!(fs::read_dir(&destination).unwrap().count(), 0);

    fs::create_dir(&plan.from).unwrap();
    assert!(prepare_profile(&env, None).is_err());
    let lab = user.path().join("lab");
    assert_eq!(prepare_profile(&env, Some(&lab)), Ok(None));
    env.data_override = Some(lab);
    assert_eq!(prepare_profile(&env, None), Ok(None));
    env.data_override = None;
    assert_eq!(fs::read_dir(&plan.from).unwrap().count(), 0);
    assert_eq!(fs::read_dir(&destination).unwrap().count(), 0);
    assert_eq!(fs::read(env.pointer_path()).unwrap(), pointer);

    fs::rename(&plan.from, user.path().join("replacement")).unwrap();
    fs::rename(&offline, &plan.from).unwrap();
    assert!(matches!(prepare_profile(&env, None), Ok(Some(Ok(Some(_))))));
    let after = heimdall_home::resolve_in(&env);
    assert_eq!(after.home, plan.to_home);
    assert_eq!(fs::read(after.data.join("settings.json")).unwrap(), b"original");
    assert!(heimdall_home::read_pointer(&env).unwrap().pending.is_none());
}
