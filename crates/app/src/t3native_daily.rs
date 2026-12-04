//! ---- t3native ---- Heimdall T3 as the user's daily Heimdall (parity gaps 1, 2, 9, 10; The simplified
//! Heimdall should have "all of the features except the ones that we were talking about letting go").
//!
//! Two things on this Mac have exactly one owner: the phone's bridge (HeimdallPhone, with its pairing, port and lock in
//! `~/Library/Application Support/HeimdallPhone`) and the harnesses' deny-list and approval hook. While the installed
//! Heimdall (or Heimdall Alpha) runs, it owns both and Heimdall T3 leaves them alone, as when the two ran side by side.
//! When no other Heimdall runs, Heimdall T3 is the daily Heimdall and takes them:
//! - the phone: its endpoint, the bridge as its child on the same bridge folder (so the phone keeps its pairing), the
//!   phone's microphone and presence (`main.rs` hands the starts to [`when_daily`]); the bridge's own `flock` still
//!   lets only one bridge run, so a Heimdall started later waits for the lock and never runs a second one;
//! - the hook: the harness pass writes `hook_command(Heimdall T3's CLI, Heimdall T3's data)`, so its deny list, the
//!   grants its cards write and its GO INSTALL are the ones Claude Code's hook reads. Each file is backed up under
//!   `<data>/harness-backups` before its first rewrite, and the hook found before is kept in
//!   `<data>/harness-backups/hook-before-t3.json`. Rollback: the installed Heimdall's own start pass writes its hook
//!   back (`harness_autonomy::setup`, personal edition), so opening it again restores the old hook.
//!
//! "Running" is the other edition's main process, read from the process list (`ps`): its executable with no arguments.
//! A guardian child (`Heimdall --heimdall-guardian-root …`) or a lab run with `--data-dir` is not it. The check repeats
//! every [`RECHECK`] until Heimdall T3 takes over; once it has, it keeps the phone and the hook for its life.
use std::time::Duration;

/// How often Heimdall T3 looks again while another Heimdall runs.
pub const RECHECK: Duration = Duration::from_secs(30);

pub use heimdall_emergency::daily::{keep_hook_before, HOOK_BEFORE, UNKNOWN};

/// Asks the process list now. `None` outside Heimdall T3 (the other editions never yield); a failed `ps` counts as
/// another Heimdall running.
pub fn other_now() -> Option<&'static str> {
    if !crate::edition::COEXIST { return None; }
    heimdall_emergency::daily::other_now()
}

/// Whether Heimdall T3 holds the hook now, as the hook watcher last set it (no process list read: Setup's step asks this
/// on the menu's thread). Always true outside Heimdall T3.
pub fn daily_cached() -> bool {
    !crate::edition::COEXIST || DAILY.load(std::sync::atomic::Ordering::Acquire)
}
static DAILY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Consecutive checks with no other Heimdall before Heimdall T3 takes over while it was waiting: one gap between
/// checks (`RECHECK`) is not enough, so a watchdog relaunch or an install's quick restart of the installed Heimdall
/// never hands the phone or the hook over (review 21 Nov, 1).
pub const QUIET_CHECKS: u32 = 3;

/// The phone for Heimdall T3's whole life (round 3 review, sol B8): `start` (the endpoint, the bridge, presence) runs
/// once Heimdall T3 is the daily Heimdall; when another Heimdall comes back, `release` lets the bridge go (its folder
/// lock frees, so that Heimdall's own bridge takes the phone on the same pairing); after that one has quit for
/// [`QUIET_CHECKS`] checks in a row, `retake` starts the bridge again. Checks every [`RECHECK`] on a thread of its own.
pub fn watch_phone(start: impl FnOnce() + Send + 'static, release: impl Fn() + Send + 'static, retake: impl Fn() + Send + 'static) {
    watch("phone", RECHECK, other_now, start, release, retake, &|l| eprintln!("{l}"));
}

/// [`watch_phone`] with the check, the pause and the log given (tests).
pub fn watch(
    what: &'static str,
    every: Duration,
    other: fn() -> Option<&'static str>,
    start: impl FnOnce() + Send + 'static,
    release: impl Fn() + Send + 'static,
    retake: impl Fn() + Send + 'static,
    log: &'static (dyn Fn(String) + Sync),
) {
    let _ = std::thread::Builder::new().name(format!("daily-{what}")).spawn(move || {
        let mut state = Watch::default();
        let mut start = Some(start);
        loop {
            let first = !state.checked;
            match state.step(other()) {
                Step::Take => match start.take() {
                    Some(start) => { if !first { log(format!("{what}: no other Heimdall runs; Heimdall takes it now")); } start(); }
                    None => { log(format!("{what}: no other Heimdall runs again; Heimdall takes it back")); retake(); }
                },
                Step::Yield(name) => { log(format!("{what}: {name} is running again; Heimdall lets it go")); release(); }
                Step::Stay if first => if let Some(name) = other() { log(format!("{what}: {name} is running and owns it; Heimdall takes it once {name} has quit")); },
                Step::Stay => {}
            }
            std::thread::sleep(every);
        }
    });
}

/// The hook's owner for Heimdall T3's whole life (review 21 Nov, 1): `take` runs at once when no other Heimdall runs,
/// and again each time another Heimdall that had come back (and written its own hook at its start) has quit for
/// [`QUIET_CHECKS`] checks in a row, so the hook never stays with a Heimdall that is gone. `pass(true)` is the pass with
/// the hook; the first check runs `pass(false)` (the pass without it) when another Heimdall runs, so the start's
/// no-prompt pass still runs at once, on the same thread (never two passes over the same files at once). `pass` says
/// whether its writes went through: a failed one is tried again at the next check, never taken as held (round 3
/// review, sol S7). When another Heimdall comes back, `hand_back` gives it the hook from before if the hook is still
/// Heimdall T3's (round 3 review, sol B7: a write that landed just after that Heimdall's own start pass). One watcher
/// per process: returns whether this call started it (a later call runs nothing).
pub fn watch_hook(pass: impl Fn(bool) -> bool + Send + 'static, hand_back: impl Fn() + Send + 'static) -> bool {
    static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if STARTED.swap(true, std::sync::atomic::Ordering::AcqRel) { return false; }
    let _ = std::thread::Builder::new().name("daily-hook".into()).spawn(move || {
        let mut state = Watch::default();
        loop {
            let other = other_now();
            let first = !state.checked;
            match state.step(other) {
                Step::Take => {
                    DAILY.store(true, std::sync::atomic::Ordering::Release);
                    eprintln!("deny-list hook: Heimdall is the daily Heimdall; it holds the hook");
                    if !pass(true) {
                        state.failed();
                        DAILY.store(false, std::sync::atomic::Ordering::Release);
                        eprintln!("deny-list hook: not written; Heimdall tries again at the next check");
                    }
                }
                Step::Yield(name) => {
                    DAILY.store(false, std::sync::atomic::Ordering::Release);
                    hand_back();
                    eprintln!("deny-list hook: {name} is running again and writes its own hook; Heimdall takes it back once {name} has quit");
                }
                Step::Stay if first => { pass(false); }
                Step::Stay => {}
            }
            std::thread::sleep(RECHECK);
        }
    });
    true
}

/// What one check of the hook watcher does.
#[derive(Debug, PartialEq, Eq)]
pub enum Step { Take, Yield(&'static str), Stay }
/// The hook watcher's state: whether Heimdall T3 holds the hook, the checks in a row with no other Heimdall, and
/// whether a check was made yet (the first check takes at once).
#[derive(Default)]
pub struct Watch { owned: bool, quiet: u32, checked: bool }
impl Watch {
    pub fn step(&mut self, other: Option<&'static str>) -> Step {
        let first = !std::mem::replace(&mut self.checked, true);
        match other {
            Some(name) => {
                self.quiet = 0;
                if std::mem::replace(&mut self.owned, false) { Step::Yield(name) } else { Step::Stay }
            }
            None => {
                self.quiet += 1;
                if !self.owned && (first || self.quiet >= QUIET_CHECKS) { self.owned = true; Step::Take } else { Step::Stay }
            }
        }
    }
    /// The take did not go through: not held, and taken again at the next quiet check.
    pub fn failed(&mut self) {
        self.owned = false;
        self.quiet = QUIET_CHECKS - 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    /// Review 21 Nov (1): the hook is taken at once when nobody else runs, given up while the installed Heimdall is
    /// back, and taken again only after it has been gone for several checks in a row (a quick restart hands nothing).
    #[test]
    fn the_hook_watcher_takes_yields_and_takes_back_after_quiet_checks() {
        let mut w = Watch::default();
        assert_eq!(w.step(None), Step::Take, "nobody else at start: at once");
        assert_eq!(w.step(None), Step::Stay);
        assert_eq!(w.step(Some("Heimdall")), Step::Yield("Heimdall"));
        assert_eq!(w.step(Some("Heimdall")), Step::Stay);
        assert_eq!(w.step(None), Step::Stay, "one gap is a restart, not a quit");
        assert_eq!(w.step(Some("Heimdall")), Step::Stay);
        for _ in 1..QUIET_CHECKS { assert_eq!(w.step(None), Step::Stay); }
        assert_eq!(w.step(None), Step::Take, "gone for QUIET_CHECKS checks in a row");
        let mut late = Watch::default();
        assert_eq!(late.step(Some(UNKNOWN)), Step::Stay, "a failed process list takes nothing");
        for _ in 1..QUIET_CHECKS { assert_eq!(late.step(None), Step::Stay); }
        assert_eq!(late.step(None), Step::Take);
    }

    /// Round 3 review (sol S7): a take whose write failed is not held: it is taken again at the next check.
    #[test]
    fn a_failed_take_is_tried_again_at_the_next_check() {
        let mut w = Watch::default();
        assert_eq!(w.step(None), Step::Take);
        w.failed();
        assert_eq!(w.step(None), Step::Take, "the next check tries again");
        assert_eq!(w.step(None), Step::Stay, "held once written");
    }

    static OTHER: Mutex<Option<&'static str>> = Mutex::new(None);
    fn other() -> Option<&'static str> { *OTHER.lock().unwrap() }

    /// Parity gap 1 (21 Nov): never two bridges. While the installed Heimdall runs the phone does not start; once it
    /// has quit, it starts, once. Round 3 review (sol B8): when it comes back, Heimdall T3 lets the bridge go, and takes
    /// it back after it has quit again.
    #[test]
    fn the_phone_starts_once_no_other_heimdall_runs_and_is_let_go_when_it_comes_back() {
        static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
        *OTHER.lock().unwrap() = Some("Heimdall");
        let (started, released, retaken) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (s, r, t) = (started.clone(), released.clone(), retaken.clone());
        watch("phone", Duration::from_millis(10), other, move || { s.fetch_add(1, Ordering::SeqCst); }, move || { r.fetch_add(1, Ordering::SeqCst); }, move || { t.fetch_add(1, Ordering::SeqCst); }, &|x| LINES.lock().unwrap().push(x));
        let wait = |n: &AtomicUsize, want: usize| {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while n.load(Ordering::SeqCst) < want && std::time::Instant::now() < deadline { std::thread::sleep(Duration::from_millis(5)); }
        };
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(started.load(Ordering::SeqCst), 0, "not while the installed Heimdall runs");
        assert!(LINES.lock().unwrap()[0].contains("Heimdall is running"), "{:?}", LINES.lock().unwrap());
        *OTHER.lock().unwrap() = None;
        wait(&started, 1);
        assert_eq!(started.load(Ordering::SeqCst), 1, "started once it quit");
        *OTHER.lock().unwrap() = Some("Heimdall");
        wait(&released, 1);
        assert_eq!((released.load(Ordering::SeqCst), retaken.load(Ordering::SeqCst)), (1, 0), "let go while it is back");
        *OTHER.lock().unwrap() = None;
        wait(&retaken, 1);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!((started.load(Ordering::SeqCst), released.load(Ordering::SeqCst), retaken.load(Ordering::SeqCst)), (1, 1, 1), "taken back, never started twice");
    }

    #[test]
    fn the_hook_from_before_is_kept_once() {
        let t = tempfile::tempdir().unwrap();
        let settings = t.path().join("settings.json");
        let old = "'/A/Heimdall.app/Contents/MacOS/heimdall-emergency' hook permission --data-dir '/old'";
        std::fs::write(&settings, serde_json::json!({"hooks":{"PermissionRequest":[{"matcher":"*","hooks":[{"type":"command","command":old}]}]}}).to_string()).unwrap();
        let backups = t.path().join("harness-backups");
        assert!(keep_hook_before(&settings, &backups).unwrap());
        let kept: serde_json::Value = serde_json::from_slice(&std::fs::read(backups.join(HOOK_BEFORE)).unwrap()).unwrap();
        assert_eq!(kept["commands"], serde_json::json!([old]));
        std::fs::write(&settings, "{}").unwrap();
        assert!(!keep_hook_before(&settings, &backups).unwrap(), "never overwritten");
        let none = t.path().join("none");
        assert!(!keep_hook_before(&t.path().join("missing.json"), &none).unwrap() && !none.exists());
    }
}
