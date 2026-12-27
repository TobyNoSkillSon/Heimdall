//! ---- t3native ---- Heimdall T3 as Toby's daily Heimdall (parity gaps 1, 2, 9, 10; Toby, 21 Nov 01:29: the simplified
//! Heimdall should have "all of the features except the ones that we were talking about letting go").
//!
//! Two things on this Mac have exactly one owner: the phone's bridge (HeimdallRemote, with its pairing, port and lock in
//! `~/Library/Application Support/HeimdallRemote`) and the harnesses' deny-list and approval hook. While the installed
//! Heimdall (or Heimdall Alpha) runs, it owns both and Heimdall T3 leaves them alone, as when the two ran side by side.
//! When no other Heimdall runs, Heimdall T3 is the daily Heimdall and takes them:
//! - the phone: its endpoint, the bridge as its child on the same bridge folder (so the phone keeps its pairing), the
//!   phone's microphone and presence (`main.rs` hands the starts to [`watch_phone`]); the bridge's own `flock` still
//!   lets only one bridge run, so a Heimdall started later waits for the lock and never runs a second one;
//! - the hook: the harness pass writes `hook_command(Heimdall T3's CLI, Heimdall T3's data)`, so its deny list, the
//!   grants its cards write and its GO INSTALL are the ones Claude Code's hook reads. Each file is backed up under
//!   `<data>/harness-backups` before its first rewrite, and the hook found before is kept in
//!   `<data>/harness-backups/hook-before-t3.json`. Rollback: the installed Heimdall's own start pass writes its hook
//!   back (`harness_autonomy::setup`, personal edition), so opening it again restores the old hook.
//!
//! "Running" is the other edition's main process, read from the process list: its executable with no arguments.
//! A guardian child (`Heimdall --heimdall-guardian-root …`) or a lab run with `--data-dir` is not it. One shared
//! watcher thread (`daily-owner`) checks every [`RECHECK`] and drives both the phone and the hook from that single
//! reading.
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// How often Heimdall T3 looks again while checking for another Heimdall.
pub const RECHECK: Duration = Duration::from_secs(30);

pub use heimdall_emergency::daily::{keep_hook_before, HOOK_BEFORE, UNKNOWN};

/// Asks the process list now. `None` outside Heimdall T3 (the other editions never yield); a failed process-list read
/// counts as another Heimdall running.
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

fn set_daily_flag(v: bool) {
    DAILY.store(v, std::sync::atomic::Ordering::Release);
}

/// Consecutive checks with no other Heimdall before Heimdall T3 takes over while it was waiting: one gap between
/// checks (`RECHECK`) is not enough, so a watchdog relaunch or an install's quick restart of the installed Heimdall
/// never hands the phone or the hook over (review 21 Nov, 1).
pub const QUIET_CHECKS: u32 = 3;

pub(crate) struct PhoneSlot {
    what: &'static str,
    state: Watch,
    start: Option<Box<dyn FnOnce() + Send>>,
    release: Box<dyn Fn() + Send>,
    retake: Box<dyn Fn() + Send>,
    log: Box<dyn Fn(String) + Send>,
}

impl PhoneSlot {
    pub(crate) fn new(
        what: &'static str,
        start: impl FnOnce() + Send + 'static,
        release: impl Fn() + Send + 'static,
        retake: impl Fn() + Send + 'static,
        log: impl Fn(String) + Send + 'static,
    ) -> Self {
        Self {
            what,
            state: Watch::default(),
            start: Some(Box::new(start)),
            release: Box::new(release),
            retake: Box::new(retake),
            log: Box::new(log),
        }
    }

    pub(crate) fn apply(&mut self, running: Option<&'static str>) {
        let first = !self.state.checked;
        match self.state.step(running) {
            Step::Take => match self.start.take() {
                Some(start) => {
                    if !first {
                        (self.log)(format!("{}: no other Heimdall runs; Heimdall takes it now", self.what));
                    }
                    start();
                }
                None => {
                    (self.log)(format!("{}: no other Heimdall runs again; Heimdall takes it back", self.what));
                    (self.retake)();
                }
            },
            Step::Yield(name) => {
                (self.log)(format!("{}: {name} is running again; Heimdall lets it go", self.what));
                (self.release)();
            }
            Step::Stay if first => {
                if let Some(name) = running {
                    (self.log)(format!("{}: {name} is running and owns it; Heimdall takes it once {name} has quit", self.what));
                }
            }
            Step::Stay => {}
        }
    }
}

pub(crate) struct HookSlot {
    state: Watch,
    pass: Box<dyn Fn(bool) -> bool + Send>,
    hand_back: Box<dyn Fn() + Send>,
    set_daily: Box<dyn Fn(bool) + Send>,
    log: Box<dyn Fn(String) + Send>,
}

impl HookSlot {
    pub(crate) fn new(
        pass: impl Fn(bool) -> bool + Send + 'static,
        hand_back: impl Fn() + Send + 'static,
        set_daily: impl Fn(bool) + Send + 'static,
        log: impl Fn(String) + Send + 'static,
    ) -> Self {
        Self {
            state: Watch::default(),
            pass: Box::new(pass),
            hand_back: Box::new(hand_back),
            set_daily: Box::new(set_daily),
            log: Box::new(log),
        }
    }

    pub(crate) fn apply(&mut self, running: Option<&'static str>) {
        let first = !self.state.checked;
        match self.state.step(running) {
            Step::Take => {
                (self.set_daily)(true);
                (self.log)("deny-list hook: Heimdall is the daily Heimdall; it holds the hook".into());
                if !(self.pass)(true) {
                    self.state.failed();
                    (self.set_daily)(false);
                    (self.log)("deny-list hook: not written; Heimdall tries again at the next check".into());
                }
            }
            Step::Yield(name) => {
                (self.set_daily)(false);
                (self.hand_back)();
                (self.log)(format!("deny-list hook: {name} is running again and writes its own hook; Heimdall takes it back once {name} has quit"));
            }
            Step::Stay if first => {
                (self.pass)(false);
            }
            Step::Stay => {}
        }
    }
}

/// Coordinates the phone and deny-list hook watchers from one `other` reading per scheduled tick.
#[derive(Default)]
pub(crate) struct Coordinator {
    phones: Vec<PhoneSlot>,
    hook: Option<HookSlot>,
}

impl Coordinator {
    #[cfg(test)]
    pub(crate) fn add_phone(&mut self, slot: PhoneSlot) {
        self.phones.push(slot);
    }

    #[cfg(test)]
    pub(crate) fn set_hook(&mut self, slot: HookSlot) {
        self.hook = Some(slot);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.phones.is_empty() && self.hook.is_none()
    }

    pub(crate) fn has_unchecked(&self) -> bool {
        self.hook.as_ref().is_some_and(|h| !h.state.checked) || self.phones.iter().any(|p| !p.state.checked)
    }

    /// Scheduled tick: reads `other` once and advances every registered watcher.
    pub(crate) fn tick_all(&mut self, other: &mut impl FnMut() -> Option<&'static str>) {
        if self.is_empty() { return; }
        let running = other();
        if let Some(hook) = self.hook.as_mut() {
            hook.apply(running);
        }
        for phone in &mut self.phones {
            phone.apply(running);
        }
    }

    /// Immediate initial check for newly-registered watchers without advancing already-checked watchers' quiet counts.
    pub(crate) fn tick_pending(&mut self, other: &mut impl FnMut() -> Option<&'static str>) -> bool {
        if !self.has_unchecked() { return false; }
        let running = other();
        if let Some(hook) = self.hook.as_mut() {
            if !hook.state.checked {
                hook.apply(running);
            }
        }
        for phone in &mut self.phones {
            if !phone.state.checked {
                phone.apply(running);
            }
        }
        true
    }
}

#[derive(Default)]
struct Inbox {
    phones: Vec<PhoneSlot>,
    hook: Option<HookSlot>,
    shutdown: bool,
}

/// One shared watcher thread (`daily-owner`) serving both `watch_phone` and `watch_hook`.
pub(crate) struct SharedWatcher {
    state: Arc<(Mutex<Inbox>, Condvar)>,
    #[cfg(test)]
    handle: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl SharedWatcher {
    pub(crate) fn spawn(
        name: &'static str,
        every: Duration,
        mut other: impl FnMut() -> Option<&'static str> + Send + 'static,
    ) -> Self {
        let state = Arc::new((Mutex::new(Inbox::default()), Condvar::new()));
        let worker = state.clone();
        let spawned = std::thread::Builder::new().name(name.into()).spawn(move || {
            let (lock, cvar) = &*worker;
            let mut coord = Coordinator::default();
            let mut next_tick: Option<Instant> = None;
            loop {
                let stop = {
                    let mut inbox = lock.lock().unwrap_or_else(|e| e.into_inner());
                    coord.phones.append(&mut inbox.phones);
                    if let Some(h) = inbox.hook.take() {
                        coord.hook = Some(h);
                    }
                    inbox.shutdown
                };
                if stop { break; }
                if !coord.is_empty() {
                    let now = Instant::now();
                    match next_tick {
                        None => {
                            coord.tick_all(&mut other);
                            next_tick = Some(Instant::now() + every);
                        }
                        Some(due) if now >= due => {
                            coord.tick_all(&mut other);
                            next_tick = Some(Instant::now() + every);
                        }
                        Some(_) => {
                            coord.tick_pending(&mut other);
                        }
                    }
                }
                let inbox = lock.lock().unwrap_or_else(|e| e.into_inner());
                if inbox.shutdown { break; }
                if !inbox.phones.is_empty() || inbox.hook.is_some() { continue; }
                match next_tick {
                    Some(due) => {
                        let wait = due.saturating_duration_since(Instant::now());
                        if !wait.is_zero() {
                            drop(cvar.wait_timeout(inbox, wait));
                        }
                    }
                    None => {
                        drop(cvar.wait(inbox));
                    }
                }
            }
        });
        #[cfg(test)]
        let handle = Mutex::new(spawned.ok());
        #[cfg(not(test))]
        let _ = spawned;
        Self {
            state,
            #[cfg(test)]
            handle,
        }
    }

    pub(crate) fn register_phone(&self, slot: PhoneSlot) {
        let (lock, cvar) = &*self.state;
        lock.lock().unwrap_or_else(|e| e.into_inner()).phones.push(slot);
        cvar.notify_one();
    }

    pub(crate) fn register_hook(&self, slot: HookSlot) {
        let (lock, cvar) = &*self.state;
        lock.lock().unwrap_or_else(|e| e.into_inner()).hook = Some(slot);
        cvar.notify_one();
    }

    #[cfg(test)]
    pub(crate) fn shutdown(&self) {
        let (lock, cvar) = &*self.state;
        lock.lock().unwrap_or_else(|e| e.into_inner()).shutdown = true;
        cvar.notify_all();
        if let Some(h) = self.handle.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = h.join();
        }
    }
}

fn shared() -> &'static SharedWatcher {
    static SHARED: std::sync::OnceLock<SharedWatcher> = std::sync::OnceLock::new();
    SHARED.get_or_init(|| SharedWatcher::spawn("daily-owner", RECHECK, other_now))
}

/// The phone for Heimdall T3's whole life (round 3 review, sol B8): `start` (the endpoint, the bridge, presence) runs
/// once Heimdall T3 is the daily Heimdall; when another Heimdall comes back, `release` lets the bridge go (its folder
/// lock frees, so that Heimdall's own bridge takes the phone on the same pairing); after that one has quit for
/// [`QUIET_CHECKS`] checks in a row, `retake` starts the bridge again. Shares the single `daily-owner` watcher thread
/// with [`watch_hook`] (one process-list check every [`RECHECK`]).
pub fn watch_phone(start: impl FnOnce() + Send + 'static, release: impl Fn() + Send + 'static, retake: impl Fn() + Send + 'static) {
    shared().register_phone(PhoneSlot::new("phone", start, release, retake, |l| eprintln!("{l}")));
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
        let mut slot = PhoneSlot::new(what, start, release, retake, move |l| log(l));
        loop {
            slot.apply(other());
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
/// per process: returns whether this call started it (a later call runs nothing). Shares the single `daily-owner`
/// watcher thread with [`watch_phone`].
pub fn watch_hook(pass: impl Fn(bool) -> bool + Send + 'static, hand_back: impl Fn() + Send + 'static) -> bool {
    static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if STARTED.swap(true, std::sync::atomic::Ordering::AcqRel) { return false; }
    shared().register_hook(HookSlot::new(pass, hand_back, set_daily_flag, |l| eprintln!("{l}")));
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
#[path = "t3native_daily_tests.rs"]
mod tests;
