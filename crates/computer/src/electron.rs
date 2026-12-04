//! Electron and Chromium apps build their accessibility tree only when an assistive app asks for it (bug note
//! 2026-11-14T09-06-04: in Discord `find` saw no named control and `type` found no focused field).
//!
//! Before an app's tree is read: detect an Electron or Chromium app (its framework, or a known bundle id), set
//! `AXManualAccessibility` on its app element (Electron's documented switch), wait until its web content shows up, and
//! fall back to `AXEnhancedUserInterface` (VoiceOver's switch, the one older Chromium answers) when it does not.
//! A native app is never switched: `AXEnhancedUserInterface` breaks its window animations. An enhanced switch turned
//! on for a Chromium browser is turned off again when the call ends; on an Electron app it stays, since the app keeps
//! its tree only while it is on and the brief allows it there. What each pid needed is cached for the process, so the
//! wait is paid once per app launch, not per call.
//!
//! The logic runs over [`Switches`]; `mac::Mac` is the real one, the tests use a fake.
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

pub const MANUAL: &str = "AXManualAccessibility";
pub const ENHANCED: &str = "AXEnhancedUserInterface";
/// How often the tree is looked at again after a switch, and how long each switch gets to fill it.
pub const POLL: Duration = Duration::from_millis(100);
pub const PER_SWITCH: Duration = Duration::from_millis(1500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Ships `Electron Framework.framework` (Discord, Slack, VS Code, Notion, Obsidian…).
    Electron,
    /// A Chromium browser or a Chromium Embedded Framework app.
    Chromium,
    Native,
}

/// Electron apps known by bundle id, for an app whose framework could not be looked at.
const ELECTRON_IDS: [&str; 12] = [
    "com.hnc.discord", "com.tinyspeck.slackmacgap", "com.microsoft.vscode", "notion.id", "md.obsidian",
    "com.figma.desktop", "com.github.githubclient", "net.whatsapp.whatsapp", "org.whispersystems.signal-desktop",
    "com.microsoft.teams2", "com.todesktop.", "com.electron.",
];
/// Chromium-family browsers by bundle id prefix.
pub const CHROMIUM_IDS: [&str; 10] = [
    "com.google.chrome", "org.chromium.", "com.citrolabs.ego", "com.brave.browser", "com.microsoft.edgemac",
    "com.vivaldi.", "com.operasoftware.", "company.thebrowser.", "com.thebrowser.", "ru.yandex.desktop.yandex-browser",
];

/// What kind of app this is, from its bundle id and the names in its `Contents/Frameworks`.
pub fn kind(bundle_id: &str, frameworks: &[String]) -> Kind {
    if frameworks.iter().any(|f| f == "Electron Framework.framework") {
        return Kind::Electron;
    }
    let chromium_framework = |f: &String| {
        let f = f.to_ascii_lowercase();
        f.ends_with(".framework") && (f.contains("chromium") || f.contains("chrome framework") || f.contains("edge framework") || f.contains("browser framework"))
    };
    if frameworks.iter().any(chromium_framework) {
        return Kind::Chromium;
    }
    let id = bundle_id.to_ascii_lowercase();
    if CHROMIUM_IDS.iter().any(|p| id.starts_with(p)) {
        return Kind::Chromium;
    }
    if ELECTRON_IDS.iter().any(|p| if p.ends_with('.') { id.starts_with(p) } else { id == *p }) {
        return Kind::Electron;
    }
    Kind::Native
}

/// The calls the switch-on needs, on one app.
pub trait Switches {
    /// The switch's value on the app element; None when the app does not have it.
    fn get(&self, pid: i32, name: &str) -> Option<bool>;
    /// Sets the switch; true when the app took it.
    fn set(&self, pid: i32, name: &str, on: bool) -> bool;
    /// The web content is in the tree (a web area with children).
    fn ready(&self, pid: i32) -> bool;
    fn sleep(&self, d: Duration);
}

/// What one app needed, cached per pid (with its bundle id, against pid reuse).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prepared {
    pub bundle_id: String,
    /// The switch that filled the tree; None when no switch did (the tree is read as it is).
    pub switch: Option<&'static str>,
}

/// What `prepare` did in this call.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// The switch the tree is read under, if any.
    pub switch: Option<&'static str>,
    /// Switches this call turned on that must be turned off when it ends.
    pub undo: Vec<&'static str>,
    /// Answered from the cache: no wait.
    pub cached: bool,
}

pub type Cache = Mutex<HashMap<i32, Prepared>>;
/// The process-wide cache the real backend uses.
pub fn cache() -> &'static Cache {
    static CACHE: std::sync::OnceLock<Cache> = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// Polls `ready` for at most `PER_SWITCH`.
fn wait<S: Switches>(s: &S, pid: i32) -> bool {
    let mut waited = Duration::ZERO;
    loop {
        if s.ready(pid) {
            return true;
        }
        if waited >= PER_SWITCH {
            return false;
        }
        s.sleep(POLL);
        waited += POLL;
    }
}

/// Turns `name` on when it reads off. Some(turned_on_now) when it is on afterwards.
fn switch_on<S: Switches>(s: &S, pid: i32, name: &'static str) -> Option<bool> {
    if s.get(pid, name) == Some(true) {
        return Some(false);
    }
    s.set(pid, name, true).then_some(true)
}

/// Makes the app's tree readable before a walk. Native apps are left alone.
pub fn prepare<S: Switches>(s: &S, cache: &Cache, pid: i32, bundle_id: &str, kind: Kind) -> Outcome {
    if kind == Kind::Native {
        return Outcome::default();
    }
    let hit = cache.lock().ok().and_then(|c| c.get(&pid).cloned()).filter(|p| p.bundle_id == bundle_id);
    if let Some(p) = hit {
        match p.switch {
            // A browser's enhanced switch is on for one call at a time: on again now, off again when the call ends.
            Some(ENHANCED) if kind == Kind::Chromium => {
                if let Some(now) = switch_on(s, pid, ENHANCED) {
                    wait(s, pid);
                    return Outcome { switch: Some(ENHANCED), undo: if now { vec![ENHANCED] } else { vec![] }, cached: true };
                }
            }
            // The app still holds the switch: no wait. One that dropped it (a reload) gets it again.
            Some(name) => {
                if s.get(pid, name) == Some(true) || (s.set(pid, name, true) && wait(s, pid)) {
                    return Outcome { switch: Some(name), undo: vec![], cached: true };
                }
            }
            None => return Outcome { switch: None, undo: vec![], cached: true },
        }
        // The cached answer no longer holds: start over.
        if let Ok(mut c) = cache.lock() {
            c.remove(&pid);
        }
    }
    let remember = |switch: Option<&'static str>| {
        if let Ok(mut c) = cache.lock() {
            c.insert(pid, Prepared { bundle_id: bundle_id.into(), switch });
        }
    };
    let mut undo = vec![];
    if switch_on(s, pid, MANUAL).is_some() && wait(s, pid) {
        remember(Some(MANUAL));
        return Outcome { switch: Some(MANUAL), undo, cached: false };
    }
    if let Some(now) = switch_on(s, pid, ENHANCED) {
        // On a browser the enhanced switch is undone when the call ends (it slows its window animations).
        if now && kind == Kind::Chromium {
            undo.push(ENHANCED);
        }
        if wait(s, pid) {
            remember(Some(ENHANCED));
            return Outcome { switch: Some(ENHANCED), undo, cached: false };
        }
        // Neither switch filled the tree: it is read as it is, and the enhanced switch goes off again.
        if now && kind == Kind::Electron {
            undo.push(ENHANCED);
        }
    }
    // Remembered only when the manual switch is at least on: the next call then pays no wait for an app whose tree
    // simply has no web area (a window with only native views).
    let manual = s.get(pid, MANUAL) == Some(true);
    if manual {
        remember(Some(MANUAL));
    }
    Outcome { switch: manual.then_some(MANUAL), undo, cached: false }
}

/// Turns the switches in `undo` off again.
pub fn finish<S: Switches>(s: &S, pid: i32, undo: &[&'static str]) {
    for name in undo {
        s.set(pid, name, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// One app: which switches it takes, and after how many looks under a switch its web content is there.
    #[derive(Default)]
    struct App {
        takes_manual: bool,
        takes_enhanced: bool,
        /// Looks needed under manual / enhanced before the tree is ready (None: never).
        manual_after: Option<u32>,
        enhanced_after: Option<u32>,
        on: RefCell<HashMap<&'static str, bool>>,
        looks: Cell<u32>,
        slept: Cell<Duration>,
        log: RefCell<Vec<String>>,
    }
    impl App {
        fn electron() -> Self {
            App { takes_manual: true, takes_enhanced: true, manual_after: Some(3), enhanced_after: Some(1), ..Default::default() }
        }
        fn calls(&self) -> Vec<String> {
            self.log.borrow().clone()
        }
    }
    fn name(n: &str) -> &'static str {
        if n == MANUAL { MANUAL } else { ENHANCED }
    }
    impl Switches for App {
        fn get(&self, _: i32, n: &str) -> Option<bool> {
            let takes = if n == MANUAL { self.takes_manual } else { self.takes_enhanced };
            takes.then(|| self.on.borrow().get(n).copied().unwrap_or(false))
        }
        fn set(&self, _: i32, n: &str, on: bool) -> bool {
            self.log.borrow_mut().push(format!("set {n} {on}"));
            let takes = if n == MANUAL { self.takes_manual } else { self.takes_enhanced };
            if takes {
                self.on.borrow_mut().insert(name(n), on);
                self.looks.set(0);
            }
            takes
        }
        fn ready(&self, _: i32) -> bool {
            let on = |n| self.on.borrow().get(n).copied().unwrap_or(false);
            let looks = self.looks.get();
            self.looks.set(looks + 1);
            (on(MANUAL) && self.manual_after.is_some_and(|k| looks >= k)) || (on(ENHANCED) && self.enhanced_after.is_some_and(|k| looks >= k))
        }
        fn sleep(&self, d: Duration) {
            self.slept.set(self.slept.get() + d);
        }
    }
    fn fresh() -> Cache {
        Mutex::new(HashMap::new())
    }

    #[test]
    fn detects_electron_chromium_and_native() {
        let fw = |names: &[&str]| names.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(kind("com.example.whatever", &fw(&["Electron Framework.framework", "Squirrel.framework"])), Kind::Electron);
        assert_eq!(kind("com.hnc.Discord", &[]), Kind::Electron, "known bundle id when the framework cannot be read");
        assert_eq!(kind("com.tinyspeck.slackmacgap", &[]), Kind::Electron);
        assert_eq!(kind("com.google.Chrome", &fw(&["Google Chrome Framework.framework"])), Kind::Chromium);
        assert_eq!(kind("com.brave.Browser", &[]), Kind::Chromium);
        assert_eq!(kind("com.example.cef", &fw(&["Chromium Embedded Framework.framework"])), Kind::Chromium);
        assert_eq!(kind("com.apple.Safari", &fw(&["Sparkle.framework"])), Kind::Native);
        assert_eq!(kind("com.apple.TextEdit", &[]), Kind::Native);
        assert_eq!(kind("com.hnc.Discord.helper", &[]), Kind::Native, "exact ids only, not prefixes");
    }

    #[test]
    fn native_app_is_never_switched() {
        let app = App::electron();
        let out = prepare(&app, &fresh(), 7, "com.apple.TextEdit", Kind::Native);
        assert_eq!(out, Outcome::default());
        assert!(app.calls().is_empty(), "{:?}", app.calls());
    }

    #[test]
    fn electron_gets_manual_and_waits_until_the_tree_fills() {
        let app = App::electron();
        let cache = fresh();
        let out = prepare(&app, &cache, 501, "com.hnc.Discord", Kind::Electron);
        assert_eq!(out, Outcome { switch: Some(MANUAL), undo: vec![], cached: false });
        assert_eq!(app.calls(), vec![format!("set {MANUAL} true")], "no enhanced switch when manual works");
        assert_eq!(app.slept.get(), POLL * 3, "looked again until the web content showed up");
        assert_eq!(cache.lock().unwrap().get(&501).unwrap().switch, Some(MANUAL));
    }

    #[test]
    fn second_call_is_cached_with_no_wait() {
        let app = App::electron();
        let cache = fresh();
        prepare(&app, &cache, 501, "com.hnc.Discord", Kind::Electron);
        let slept = app.slept.get();
        let out = prepare(&app, &cache, 501, "com.hnc.Discord", Kind::Electron);
        assert!(out.cached);
        assert_eq!(app.slept.get(), slept, "no wait the second time");
        assert_eq!(app.calls().len(), 1, "no second set: {:?}", app.calls());
    }

    #[test]
    fn cache_ignores_a_reused_pid() {
        let app = App::electron();
        let cache = fresh();
        prepare(&app, &cache, 501, "com.hnc.Discord", Kind::Electron);
        let out = prepare(&app, &cache, 501, "com.tinyspeck.slackmacgap", Kind::Electron);
        assert!(!out.cached);
        assert_eq!(cache.lock().unwrap().get(&501).unwrap().bundle_id, "com.tinyspeck.slackmacgap");
    }

    #[test]
    fn cached_app_that_dropped_the_switch_gets_it_again() {
        let app = App::electron();
        let cache = fresh();
        prepare(&app, &cache, 501, "com.hnc.Discord", Kind::Electron);
        app.on.borrow_mut().insert(MANUAL, false); // a reload
        let out = prepare(&app, &cache, 501, "com.hnc.Discord", Kind::Electron);
        assert_eq!(out.switch, Some(MANUAL));
        assert!(out.cached);
        assert_eq!(app.calls().iter().filter(|c| *c == &format!("set {MANUAL} true")).count(), 2);
    }

    #[test]
    fn falls_back_to_enhanced_when_manual_is_refused() {
        let app = App { takes_manual: false, ..App::electron() };
        let cache = fresh();
        let out = prepare(&app, &cache, 501, "com.example.oldelectron", Kind::Electron);
        assert_eq!(out.switch, Some(ENHANCED));
        assert!(out.undo.is_empty(), "an Electron app keeps the enhanced switch");
        assert_eq!(app.calls(), vec![format!("set {MANUAL} true"), format!("set {ENHANCED} true")]);
        assert_eq!(cache.lock().unwrap().get(&501).unwrap().switch, Some(ENHANCED));
    }

    #[test]
    fn falls_back_to_enhanced_when_manual_never_fills_the_tree() {
        let app = App { manual_after: None, ..App::electron() };
        let out = prepare(&app, &fresh(), 501, "com.hnc.Discord", Kind::Electron);
        assert_eq!(out.switch, Some(ENHANCED));
        assert!(app.slept.get() >= PER_SWITCH, "manual got its whole wait first");
    }

    #[test]
    fn browser_enhanced_switch_is_undone_after_the_call() {
        let app = App { takes_manual: false, ..App::electron() };
        let cache = fresh();
        let out = prepare(&app, &cache, 900, "com.google.Chrome", Kind::Chromium);
        assert_eq!(out.switch, Some(ENHANCED));
        assert_eq!(out.undo, vec![ENHANCED]);
        finish(&app, 900, &out.undo);
        assert_eq!(app.on.borrow().get(ENHANCED), Some(&false));
        // The next call turns it on again for itself and off again after.
        let out = prepare(&app, &cache, 900, "com.google.Chrome", Kind::Chromium);
        assert!(out.cached);
        assert_eq!(out.undo, vec![ENHANCED]);
    }

    #[test]
    fn enhanced_left_on_by_someone_else_is_not_turned_off() {
        let app = App { takes_manual: false, ..App::electron() };
        app.on.borrow_mut().insert(ENHANCED, true); // VoiceOver turned it on
        let out = prepare(&app, &fresh(), 900, "com.google.Chrome", Kind::Chromium);
        assert_eq!(out.switch, Some(ENHANCED));
        assert!(out.undo.is_empty());
    }

    #[test]
    fn nothing_fills_the_tree_reads_it_as_it_is_and_undoes_enhanced() {
        let app = App { manual_after: None, enhanced_after: None, ..App::electron() };
        let cache = fresh();
        let out = prepare(&app, &cache, 501, "com.hnc.Discord", Kind::Electron);
        assert_eq!(out.switch, Some(MANUAL), "manual stays on: harmless, and the next call pays no wait");
        assert_eq!(out.undo, vec![ENHANCED], "enhanced is not left on when it did nothing");
        assert!(app.slept.get() <= PER_SWITCH * 2 + POLL * 2, "bounded wait: {:?}", app.slept.get());
        let slept = app.slept.get();
        finish(&app, 501, &out.undo);
        assert!(prepare(&app, &cache, 501, "com.hnc.Discord", Kind::Electron).cached);
        assert_eq!(app.slept.get(), slept);
    }

    #[test]
    fn app_with_no_switches_is_read_as_it_is() {
        let app = App { takes_manual: false, takes_enhanced: false, ..App::electron() };
        let cache = fresh();
        let out = prepare(&app, &cache, 501, "com.hnc.Discord", Kind::Electron);
        assert_eq!(out, Outcome::default());
        assert_eq!(app.slept.get(), Duration::ZERO, "no wait when no switch was taken");
        assert!(cache.lock().unwrap().is_empty());
    }
}
