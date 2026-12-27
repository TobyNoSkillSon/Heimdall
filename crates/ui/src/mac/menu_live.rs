//! Live check (`heimdall-ui-demo --menu-live <dir>`): the real menu, built on the demo's state, pops up on the main
//! display for a few seconds while code drives it. No mouse or key events are posted and the cursor never moves:
//! submenus open through NSMenu's own implementation object (as `submenus_left::check` does), a row's disclosure is
//! pressed with `performClick:`, and a view row gets its `mouseDown:` handed an event made for it (never posted).
//!
//! - Expansion: Speaking's Phonon S row opens and closes its Voice row; every frame AppKit gives the submenu window
//!   (`setFrame:display:`) is recorded with its time, and the window is sampled at every display refresh, so the
//!   report says how many distinct sizes the change showed and over how long (`<dir>/expand.json`).
//! - Stays open: Agent ▸ Model ▸ Add Provider ▸ Built-in Splash Engine, then Providers ▸ Built-in Splash Engine ▸
//!   Remove, each pressed as a click: the menu and its submenus are still on screen afterwards, and the action ran.
//!
//! Returns the failed checks.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

use std::time::Instant;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, Sel};
use objc2::{msg_send, sel};
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSButton, NSEvent, NSEventModifierFlags, NSEventType, NSMenu, NSMenuItem, NSScreen, NSView, NSWindow};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSRunLoop, NSRunLoopCommonModes, NSTimer};

use super::submenus_left::check::{composite, menu_windows};
thread_local! {
    static START: Cell<Option<Instant>> = const { Cell::new(None) };
    static RUN: RefCell<Option<Run>> = const { RefCell::new(None) };
}

fn now_ms() -> f64 {
    START.with(|s| s.get().map_or(0.0, |t| t.elapsed().as_secs_f64() * 1000.0))
}

/// Toggles a disclosure as a click does, without `performClick:`'s pressed-look delay.
fn toggle(button: &NSButton) {
    let on = button.state() == objc2_app_kit::NSControlStateValueOn;
    button.setState(if on { objc2_app_kit::NSControlStateValueOff } else { objc2_app_kit::NSControlStateValueOn });
    unsafe { button.sendAction_to(button.action(), button.target().as_deref()); }
}

/// One scripted step: returns true once done (the next step starts on the next tick).
type Step = Box<dyn FnMut(&mut Ctx) -> bool>;

struct Ctx {
    mtm: MainThreadMarker,
    root: Retained<NSMenu>,
    dir: PathBuf,
    /// When the current step began.
    since: f64,
    /// Menus opened by the script, the root first.
    open: Vec<Retained<NSMenu>>,
    /// Display-rate samples while recording: (ms, submenu window height).
    samples: Vec<(f64, f64)>,
    /// How long the press itself held the main thread.
    press_ms: f64,
    sampling: Option<Retained<NSWindow>>,
    report: Vec<String>,
    failures: Vec<String>,
}

struct Run {
    steps: Vec<Step>,
    at: usize,
    ctx: Ctx,
    /// When the current step began (its own clock: `record_*` restart `START`).
    began: Instant,
}

/// The longest one step may take (`wait_for_go` waits up to 20 s for the recorder): past it the step fails, the rest
/// are skipped and the menu closes, so a probe that cannot find its window ends instead of hanging the guest.
const STEP_LIMIT_S: f64 = 30.0;

/// The root menu's window, found from the root menu's own item views. No window list is asked first: lifted above
/// the islands (`status_layer`), the window is in no user Space. Only a root with no view rows falls back to the
/// first open menu window.
fn root_window(root: &NSMenu, mtm: MainThreadMarker) -> Option<Retained<NSWindow>> {
    root.itemArray().iter().filter_map(|i| i.view()?.window()).find(|w| w.isVisible())
        .or_else(|| menu_windows(mtm).into_iter().next())
}

/// Every open menu window, the root's first (for composites and counts).
fn open_windows(ctx: &Ctx) -> Vec<Retained<NSWindow>> {
    let mut all = menu_windows(ctx.mtm);
    if let Some(root) = root_window(&ctx.root, ctx.mtm) {
        all.retain(|w| !std::ptr::eq(&**w, &*root));
        all.insert(0, root);
    }
    all
}

fn check(ctx: &mut Ctx, name: &str, ok: bool, detail: String) {
    println!("{} {name}{}", if ok { "ok  " } else { "FAIL" }, if ok { String::new() } else { format!(": {detail}") });
    if !ok { ctx.failures.push(format!("{name}: {detail}")); }
}

/// The submenu path (item indexes) from `root` to `target`.
fn path_to(root: &NSMenu, target: &NSMenu) -> Option<Vec<isize>> {
    if std::ptr::eq(root, target) { return Some(vec![]) }
    for (i, item) in root.itemArray().iter().enumerate() {
        if let Some(sub) = item.submenu() {
            if let Some(mut rest) = path_to(&sub, target) {
                rest.insert(0, i as isize);
                return Some(rest);
            }
        }
    }
    None
}

/// The first item anywhere under `root` whose action is `action`.
fn find_action(root: &NSMenu, action: Sel) -> Option<Retained<NSMenuItem>> {
    for item in root.itemArray().iter() {
        // Only what can be reached: a hidden row's submenu cannot open.
        if item.isHidden() { continue }
        if item.action() == Some(action) { return Some(item) }
        if let Some(sub) = item.submenu() {
            if let Some(found) = find_action(&sub, action) { return Some(found) }
        }
    }
    None
}

/// Opens the submenu at `index` of `menu`, as the pointer resting on its row does.
fn open_submenu(menu: &NSMenu, index: isize) {
    unsafe {
        let imp: Option<Retained<AnyObject>> = msg_send![menu, _menuImpl];
        let Some(imp) = imp else { return };
        let _: () = msg_send![&*imp, highlightItemAtIndex: index];
        let _: Bool = msg_send![&*imp, openSubmenuFromHighlightedItem];
    }
}

/// A step that opens the menus down to `target()` one level per step, waiting for each window (and its fade).
fn open_to(target: impl Fn() -> Option<Retained<NSMenu>> + 'static) -> Step {
    Box::new(move |ctx| {
        let windows = menu_windows(ctx.mtm);
        if ctx.open.is_empty() {
            if windows.is_empty() { return false }
            ctx.open.push(ctx.root.clone());
        }
        // Each opened level's window is up and has settled.
        if windows.len() < ctx.open.len() || now_ms() - ctx.since < 350.0 { return false }
        let Some(target) = target() else { check(ctx, "the scripted row exists", false, "not found".into()); return true };
        // Close what is not on the way (a level opened for an earlier step).
        let Some(path) = path_to(&ctx.root, &target) else { check(ctx, "the scripted menu is in the tree", false, String::new()); return true };
        let keep = ctx.open.iter().enumerate().take_while(|(depth, menu)| {
            *depth == 0 || path_to(&ctx.root, menu).is_some_and(|p| p.len() == *depth && path.starts_with(&p))
        }).count();
        ctx.open.truncate(keep.max(1));
        let depth = ctx.open.len() - 1;
        if depth == path.len() { return true }
        let parent = ctx.open[depth].clone();
        let Some(sub) = parent.itemAtIndex(path[depth]).and_then(|i| i.submenu()) else { return true };
        open_submenu(&parent, path[depth]);
        ctx.open.push(sub);
        ctx.since = now_ms();
        false
    })
}

fn wait(ms: f64) -> Step {
    Box::new(move |ctx| now_ms() - ctx.since >= ms)
}

/// The window showing `menu` (the one with the most recent `setFrame`, else the topmost submenu window).
fn window_of(menu: &NSMenu, mtm: MainThreadMarker) -> Option<Retained<NSWindow>> {
    let view = menu.itemArray().iter().find_map(|i| i.view());
    if let Some(w) = view.and_then(|v| v.window()) { return Some(w) }
    menu_windows(mtm).into_iter().last()
}

/// Presses `view` as a click does: its `mouseDown:` with an event made for its window at its centre (never posted).
fn click_view(view: &NSView) -> bool {
    let Some(window) = view.window() else { return false };
    let b = view.bounds();
    let centre = view.convertPoint_toView(NSPoint::new(b.size.width / 2.0, b.size.height / 2.0), None);
    let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        NSEventType::LeftMouseDown, centre, NSEventModifierFlags(0), 0.0, window.windowNumber(), None, 0, 1, 1.0);
    let Some(event) = event else { return false };
    let target = view.hitTest(view.convertPoint_toView(centre, None)).unwrap_or_else(|| objc2::Message::retain(view));
    unsafe { let _: () = msg_send![&*target, mouseDown: &*event]; }
    true
}

/// Records the change one press makes to `menu`'s window: its frames from AppKit and a sample every display refresh.
fn record_press(name: &'static str, menu: impl Fn() -> Option<Retained<NSMenu>> + 'static, press: impl Fn() + 'static) -> Vec<Step> {
    let menu = std::rc::Rc::new(menu);
    let m = menu.clone();
    vec![
        Box::new(move |ctx| {
            let window = m().and_then(|m| window_of(&m, ctx.mtm));
            ctx.samples.clear();
            ctx.sampling = window;
            START.with(|s| s.set(Some(Instant::now())));
            ctx.since = 0.0;
            press();
            ctx.press_ms = now_ms();
            true
        }),
        Box::new(move |ctx| {
            if now_ms() < 900.0 { return false }
            ctx.sampling = None;
            // Distinct heights the window showed, sampled at display rate, and when they changed.
            let mut changes: Vec<(f64, f64)> = vec![];
            for (t, h) in &ctx.samples {
                if changes.last().is_none_or(|(_, last)| (last - h).abs() > 0.25) { changes.push((*t, *h)); }
            }
            // The longest the main thread went without a tick (a display refresh is 8.3 ms at 120 Hz).
            let mut ticks: Vec<f64> = vec![0.0];
            ticks.extend(ctx.samples.iter().map(|(t, _)| *t));
            let gap = ticks.windows(2).map(|w| w[1] - w[0]).fold(0.0, f64::max);
            let span = match (changes.get(1), changes.last()) { (Some(a), Some(b)) => b.0 - a.0, _ => 0.0 };
            let line = format!(
                "{{\"press\":\"{name}\",\"samples\":{},\"distinct_heights\":{},\"changes\":[{}],\"change_span_ms\":{span:.1},\"press_ms\":{:.1},\"max_gap_ms\":{gap:.1}}}",
                ctx.samples.len(),
                changes.len(),
                changes.iter().map(|(t, h)| format!("[{t:.1},{h:.1}]")).collect::<Vec<_>>().join(","),
                ctx.press_ms,
            );
            println!("{line}");
            ctx.report.push(line);
            let shot = ctx.dir.join(format!("{name}.png"));
            composite(&shot, &menu_windows(ctx.mtm));
            ctx.since = now_ms();
            true
        }),
    ]
}

fn with<R>(f: impl FnOnce(&mut super::State) -> R) -> Option<R> {
    super::with_state_now(f)
}

/// One tick inside the menu's tracking loop (`menuLiveStep:`, every display refresh).
pub(crate) fn step() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let finished = RUN.with(|r| {
        let mut r = r.borrow_mut();
        let Some(run) = r.as_mut() else { return false };
        if let Some(w) = &run.ctx.sampling {
            let t = now_ms();
            let f = w.frame();
            run.ctx.samples.push((t, f.size.height));
            WIDTHS.with(|v| v.borrow_mut().push(f.size.width));
            TOPS.with(|v| v.borrow_mut().push(f.origin.y + f.size.height));
        }
        if run.at >= run.steps.len() { return true }
        if run.began.elapsed().as_secs_f64() > STEP_LIMIT_S {
            let line = format!("step {} of {} did not finish in {STEP_LIMIT_S:.0} s ({} menu windows, root {}); the rest skipped",
                run.at + 1, run.steps.len(), menu_windows(mtm).len(), if root_window(&run.ctx.root, mtm).is_some() { "found" } else { "not found" });
            eprintln!("FAIL {line}");
            run.ctx.failures.push(line);
            run.at = run.steps.len();
            return true;
        }
        if (run.steps[run.at])(&mut run.ctx) {
            if std::env::var_os("MENU_LIVE_TRACE").is_some() { eprintln!("step {} done at {:.0} ms, {} menu windows, {} opened", run.at + 1, now_ms(), menu_windows(mtm).len(), run.ctx.open.len()); }
            run.at += 1;
            run.began = Instant::now();
            run.ctx.since = now_ms();
        }
        run.at >= run.steps.len()
    });
    if finished {
        if let Some(menu) = RUN.with(|r| r.borrow().as_ref().map(|r| r.ctx.root.clone())) { menu.cancelTracking(); }
    }
}

fn pop_up(steps: Vec<Step>, root: Retained<NSMenu>, dir: &Path, controller: &AnyObject, mtm: MainThreadMarker) -> (Vec<String>, Vec<String>) {
    let ctx = Ctx { mtm, root: root.clone(), dir: dir.into(), since: 0.0, open: vec![], samples: vec![], press_ms: 0.0, sampling: None, report: vec![], failures: vec![] };
    START.with(|s| s.set(Some(Instant::now())));
    RUN.with(|r| *r.borrow_mut() = Some(Run { steps, at: 0, ctx, began: Instant::now() }));
    let timer = unsafe { NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(1.0 / 240.0, controller, sel!(menuLiveStep:), None, true) };
    unsafe { NSRunLoop::currentRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
    // Where the status item's menu hangs: under the menu bar at the main display's right edge. MENU_LIVE_DROP_PT lowers
    // the menu's top below the menu bar (default 8): a menu popped up right at the menu bar comes up scrolled, its scroll
    // arrows over the tiles (31 Oct), which the status item's menu never is. (A status item of the demo's own is no
    // help: with a full menu bar AppKit hides it and its menu opens at the screen's left edge, out of the recording.)
    let drop = std::env::var("MENU_LIVE_DROP_PT").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(8.0);
    let anchor = NSScreen::mainScreen(mtm).map(|s| s.visibleFrame()).map(|v| NSPoint::new(v.origin.x + v.size.width - 316.0, v.origin.y + v.size.height - drop)).unwrap_or(NSPoint::new(800.0, 800.0));
    // Blocks in the menu's tracking loop until the last step cancels it.
    if let Some(item) = with(|s| s.status_item.clone()).flatten().filter(|_| status_probe()) {
        // VM only. Use AppKit's own status-item presentation, without pointer events.
        unsafe { let _: () = msg_send![&*item, popUpStatusItemMenu: &*root]; }
    } else {
        root.popUpMenuPositioningItem_atLocation_inView(None, anchor, None);
    }
    timer.invalidate();
    let run = RUN.with(|r| r.borrow_mut().take());
    run.map(|r| {
        let mut failures = r.ctx.failures;
        if r.at < r.steps.len() { failures.push(format!("the menu closed at step {} of {}", r.at + 1, r.steps.len())); }
        (r.ctx.report, failures)
    }).unwrap_or_default()
}

pub(crate) fn run(dir: &Path) -> Vec<String> {
    let mtm = MainThreadMarker::new().expect("--menu-live runs on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    std::fs::create_dir_all(dir).ok();
    super::submenus_left::install();
    // MENU_LIVE_BEFORE: AppKit's own resize, for the before measurement.
    if std::env::var_os("MENU_LIVE_BEFORE").is_none() { super::menu_motion::install(); super::menu_group::install(); }
    let (a, b) = twice(|| expansion(dir, mtm));
    let (c, d) = twice(|| stays_open(dir, mtm));
    std::fs::write(dir.join("expand.json"), format!("[\n{}\n]\n", a.iter().chain(&c).cloned().collect::<Vec<_>>().join(",\n"))).ok();
    b.into_iter().chain(d).collect()
}

/// The demo menu in a state with Phonon's presets and the built-in engine not yet added, as the live state.
fn live_state(mtm: MainThreadMarker) -> (Retained<NSMenu>, Retained<AnyObject>, Option<super::State>) {
    let mut state = super::offscreen::demo_menu(mtm, |s| {
        s.speech_voice = crate::speech_voice::demo_speech_voice(false, crate::speech_voice::LocalVoice::Phonon, true);
        s.api = super::model_choice_render::providers();
        s.engine.state = crate::EngineState::Off;
        s.settings_value.engine_added = false;
        s.add_provider_choice.insert(super::menu::Picker::Agent, true);
        // One big section open at a time (climb 1): Personalisation, where the voice rows the expansion presses live.
        s.settings_value.collapsed = crate::model::MenuSection::ALL.iter().copied().filter(|x| *x != crate::model::MenuSection::Personalisation).collect();
    });
    state.on_action = Box::new(|_| {});
    let root = state.menu.clone();
    let controller: Retained<AnyObject> = Retained::into_super(Retained::into_super(state.controller.clone()));
    let previous = super::STATE.with(|s| s.replace(Some(state)));
    (root, controller, previous)
}

/// A step that opens `section` as its header's click does (the one open section the next steps need).
fn open_section(section: crate::model::MenuSection) -> Step {
    Box::new(move |ctx| {
        let open = with(|s| !s.settings_value.collapsed.contains(&section)).unwrap_or(false);
        if !open { super::check_row_clicked(super::menu::section_row(section)); }
        ctx.open.truncate(1);
        true
    })
}

fn expansion(dir: &Path, mtm: MainThreadMarker) -> (Vec<String>, Vec<String>) {
    let (root, controller, previous) = live_state(mtm);
    let mut failures = vec![];
    let mut report = vec![];

    // 1. Phonon S opens its Voice row, then closes it.
    let phonon = || with(|s| s.speaking_rows.phonon_disclosure()).flatten();
    let phonon_menu = move || phonon().and_then(|b| b.enclosingMenuItem()).and_then(|i| unsafe { i.menu() });
    let mut steps: Vec<Step> = vec![open_to(phonon_menu), wait(300.0)];
    // MENU_LIVE_CYCLES: more rounds, for a screen recording of the motion.
    let cycles = std::env::var("MENU_LIVE_CYCLES").ok().and_then(|c| c.parse().ok()).unwrap_or(1);
    for _ in 0..cycles {
        steps.extend(record_press("phonon-expand", phonon_menu, move || { if let Some(b) = phonon() { toggle(&b); } }));
        steps.push(wait(200.0));
        steps.extend(record_press("phonon-collapse", phonon_menu, move || { if let Some(b) = phonon() { toggle(&b); } }));
        steps.push(wait(200.0));
    }
    let (r, f) = pop_up(steps, root.clone(), dir, &controller, mtm);
    report.extend(r);
    failures.extend(f);
    super::STATE.with(|s| *s.borrow_mut() = previous);
    (report, failures)
}

/// Runs a scenario, once more if the menu was closed from outside before it finished (a click elsewhere on the
/// screen ends any menu's tracking).
fn twice(scenario: impl Fn() -> (Vec<String>, Vec<String>)) -> (Vec<String>, Vec<String>) {
    let first = scenario();
    if !first.1.iter().any(|f| f.starts_with("the menu closed")) { return first }
    eprintln!("the menu closed before the script ended; once more");
    scenario()
}

fn stays_open(dir: &Path, mtm: MainThreadMarker) -> (Vec<String>, Vec<String>) {
    let (root, controller, previous) = live_state(mtm);
    let mut report = vec![];
    let mut failures = vec![];
    // 2. Add Provider ▸ Built-in Splash Engine, then Providers ▸ Built-in Splash Engine ▸ Remove: the menu stays open.
    // Agent ▸ Model as it is on screen (the menu the live relay updates, `menu::relay_live_agent_models`).
    let agent = |s: &super::State| s.api_rows.models.first().map(|(b, _, _)| b).or(s.api_rows.local.as_ref())
        .and_then(|b| b.enclosingMenuItem()).and_then(|i| unsafe { i.menu() })
        .or_else(|| s.api_item.as_ref().and_then(|i| i.submenu()));
    let add_item = move || with(|s| agent(s).and_then(|m| find_action(&m, sel!(addBuiltInEngine:)))).flatten();
    let remove_item = move || with(|s| agent(s).and_then(|m| find_action(&m, sel!(removeBuiltInEngine:)))).flatten();
    let speaking = |s: &super::State| s.speaking_rows.phonon_disclosure().and_then(|b| b.enclosingMenuItem()).and_then(|i| unsafe { i.menu() });
    let refresh_item = move || with(|s| speaking(s).and_then(|m| find_action(&m, sel!(speechRefresh:)))).flatten();
    let disconnect_item = move || with(|s| speaking(s).and_then(|m| find_action(&m, sel!(speechDisconnect:)))).flatten();
    let press = |item: Option<Retained<NSMenuItem>>| -> bool { item.and_then(|i| i.view()).is_some_and(|v| click_view(&v)) };
    let steps: Vec<Step> = vec![
        open_section(crate::model::MenuSection::Agent),
        wait(300.0),
        open_to(move || add_item().and_then(|i| unsafe { i.menu() })),
        Box::new(move |ctx| {
            let item = add_item();
            let ok = press(item);
            check(ctx, "Add Provider ▸ Built-in Splash Engine is a row that takes the click itself", ok, "a native item: AppKit closes the menu on its click".into());
            true
        }),
        wait(500.0),
        Box::new(move |ctx| {
            let up = menu_windows(ctx.mtm).len();
            let added = with(|s| s.settings_value.engine_added).unwrap_or(false);
            check(ctx, "after Built-in Splash Engine: the menu and Agent ▸ Model are still open, the engine added", up >= 2 && added, format!("{up} menu windows, added {added}"));
            composite(&ctx.dir.join("after-add.png"), &menu_windows(ctx.mtm));
            ctx.open.truncate(1);
            true
        }),
        open_to(move || remove_item().and_then(|i| unsafe { i.menu() })),
        Box::new(move |ctx| {
            let ok = press(remove_item());
            check(ctx, "Providers ▸ Built-in Splash Engine ▸ Remove is a row that takes the click itself", ok, "a native item".into());
            true
        }),
        wait(500.0),
        Box::new(move |ctx| {
            let up = menu_windows(ctx.mtm).len();
            let added = with(|s| s.settings_value.engine_added).unwrap_or(true);
            check(ctx, "after Remove: the menu is still open, the engine removed", up >= 2 && !added, format!("{up} menu windows, added {added}"));
            composite(&ctx.dir.join("after-remove.png"), &menu_windows(ctx.mtm));
            ctx.open.truncate(1);
            true
        }),
        // 3. Speaking ▸ Model ▸ ElevenLabs ▸ Refresh Voices, then Disconnect: the submenus stay open (Refresh), the menu
        // stays open and the picker drops ElevenLabs (Disconnect).
        open_section(crate::model::MenuSection::Personalisation),
        wait(300.0),
        open_to(move || refresh_item().and_then(|i| unsafe { i.menu() })),
        Box::new(move |ctx| {
            ctx.since = menu_windows(ctx.mtm).len() as f64;
            let ok = press(refresh_item());
            check(ctx, "ElevenLabs ▸ Refresh Voices is a row that takes the click itself", ok, "a native item".into());
            true
        }),
        wait(500.0),
        Box::new(move |ctx| {
            let up = menu_windows(ctx.mtm).len();
            check(ctx, "after Refresh Voices: the menu and both submenus are still open", up >= 3, format!("{up} menu windows"));
            true
        }),
        Box::new(move |ctx| {
            let ok = press(disconnect_item());
            check(ctx, "ElevenLabs ▸ Disconnect is a row that takes the click itself", ok, "a native item".into());
            true
        }),
        wait(500.0),
        Box::new(move |ctx| {
            let up = menu_windows(ctx.mtm).len();
            let connected = with(|s| s.speech_voice.elevenlabs.connected).unwrap_or(true);
            // ElevenLabs is no longer offered (Toby, 22:40): disconnected, it leaves the open picker's Providers.
            let listed = disconnect_item().is_some();
            check(ctx, "after Disconnect: the menu is still open, ElevenLabs gone from Providers in place", up >= 2 && !connected && !listed, format!("{up} menu windows, connected {connected}, still listed {listed}"));
            composite(&ctx.dir.join("after-disconnect.png"), &menu_windows(ctx.mtm));
            true
        }),
    ];
    let (r, f) = pop_up(steps, root, dir, &controller, mtm);
    report.extend(r);
    failures.extend(f);
    super::STATE.with(|s| *s.borrow_mut() = previous);
    (report, failures)
}


/// Actions that deliberately leave the menu: each opens a window, panel, the browser or Finder, quits, or (Shortcuts ▸)
/// does what its global key does. Every other click inside a Heimdall menu keeps it open.
pub(crate) const LEAVING: &[&str] = &[
    "connectProvider:", "inviteFriend:", "openAgent:", "openAgentModels:", "openBugNotes:", "openHomeFolder:",
    "openModelLicence:", "openSpeakers:", "openTranscript:", "quit:", "showArchive:", "speechConnect:",
    "speechOwnConnect:", "supportDeveloper:", "runShortcut:", "updateRow:", "checkSparkle:",
];

/// Items under `menu` a click would close the menu on: native rows (no view of their own) with an action, enabled,
/// that open no submenu, as (title, action).
pub(crate) fn closing_items(menu: &NSMenu) -> Vec<(String, String)> {
    let mut out = vec![];
    for item in menu.itemArray().iter() {
        if let Some(sub) = item.submenu() {
            out.extend(closing_items(&sub));
            continue;
        }
        let Some(action) = item.action() else { continue };
        if item.view().is_some() || item.isSeparatorItem() { continue }
        out.push((item.title().to_string(), action.name().to_str().unwrap_or("").to_string()));
    }
    out
}

/// Offscreen: in the demo menu with every provider and voice row present, only `LEAVING` actions close the menu, and
/// the in-place rows send their action with the menu left open. Returns the failed checks.
pub(crate) fn audit(mtm: MainThreadMarker) -> Vec<String> {
    let mut failures = vec![];
    for engine_added in [false, true] {
        let state = super::offscreen::demo_menu(mtm, |s| {
            s.speech_voice = crate::speech_voice::demo_speech_voice(false, crate::speech_voice::LocalVoice::Phonon, true);
            s.api = super::model_choice_render::providers();
            s.engine.state = crate::EngineState::Off;
            s.settings_value.engine_added = engine_added;
            s.add_provider_choice.insert(super::menu::Picker::Agent, true);
        });
        let closing: Vec<_> = closing_items(&state.menu).into_iter().filter(|(_, a)| !LEAVING.contains(&a.as_str())).collect();
        let ok = closing.is_empty();
        println!("{} engine added {engine_added}: no click inside the menu closes it but a deliberate exit{}", if ok { "ok  " } else { "FAIL" }, if ok { String::new() } else { format!(": {closing:?}") });
        if !ok { failures.push(format!("closing items: {closing:?}")) }
        // The rows Toby named are in-place rows.
        let action = if engine_added { sel!(removeBuiltInEngine:) } else { sel!(addBuiltInEngine:) };
        let row = find_action(&state.menu, action).and_then(|i| i.view()).and_then(|v| v.downcast::<super::prominent::ProminentRow>().ok());
        let ok = row.is_some_and(|r| r.is_in_place());
        println!("{} {} keeps the menu open", if ok { "ok  " } else { "FAIL" }, if engine_added { "Remove" } else { "Add Provider ▸ Built-in Splash Engine" });
        if !ok { failures.push(format!("{action:?} is not an in-place row")) }
    }
    failures
}

fn status_probe() -> bool {
    std::env::var("MENU_LIVE_STATUS").as_deref() == Ok("guest") &&
        std::path::Path::new("/Users/tester/status-menu-fixture").exists()
}

/// The VM-only mock engine picker (`engine_packages::vm_demo_fixture`) in the live status menu: only inside the
/// guest probe, and only with `HEIMDALL_MENU_ENGINES_FIXTURE=1`.
fn engines_fixture() -> bool {
    status_probe() && std::env::var("HEIMDALL_MENU_ENGINES_FIXTURE").as_deref() == Ok("1")
}

/// The live status menu's Engine Packages ▸ against the fixture: every row's check, badge, enabled state and click
/// resolution, read from the menu AppKit is showing (no click, no alert). `<dir>/engine-picker.txt` lists the rows.
fn verify_engine_picker() -> Step {
    Box::new(|ctx| {
        let found = with(|s| {
            let sub = s.engine_packages_item.as_ref().and_then(|i| i.submenu())?;
            let failures = super::engine_packages::audit_picker(&s.engine_packages, &s.engine_choice_tokens, s.engine_choice_gen, &sub);
            Some((rows_text(&sub), failures))
        }).flatten();
        match found {
            Some((rows, failures)) => {
                std::fs::write(ctx.dir.join("engine-picker.txt"), rows).ok();
                let ok = failures.is_empty();
                check(ctx, "Engine Packages picker in the live status menu", ok, format!("{failures:?}"));
            }
            None => check(ctx, "Engine Packages picker in the live status menu", false, "no Engine Packages row".into()),
        }
        true
    })
}

/// The status item's button (its own bounds, or its host window's frame), when it lies inside the menu bar strip of
/// one of `screens` (each display's frame and visible frame): no part above the display's top, its bottom no lower
/// than the strip's bottom, and across that display horizontally. The strip is the band `visibleFrame` leaves above
/// itself, or, with an auto-hidden bar (no band), the top 40 pt (taller than any notch bar). The button's own bounds
/// sit inset in the bar (15 Dec guest: 1622,1054 34×22 inside the 30 pt bar 1050..1080, host window 1614,1050 50×30),
/// so its top need not meet the display's top. A status item AppKit has not placed yet (day 14 guest: (0, −30) at the
/// first open, so the menu opened at the screen's left edge; 15 Dec guest: 1622,1084, above the display) is not.
pub(crate) fn in_menu_bar(button: NSRect, screens: &[(NSRect, NSRect)]) -> bool {
    button.size.width > 0. && button.size.height > 0. && screens.iter().any(|(frame, visible)| {
        let top = frame.origin.y + frame.size.height;
        let visible_top = visible.origin.y + visible.size.height;
        let strip_bottom = if top - visible_top >= 1. { visible_top } else { top - 40. };
        button.origin.y + button.size.height <= top + 1.
            && button.origin.y >= strip_bottom - 1.
            && button.origin.x >= frame.origin.x - 0.5
            && button.origin.x + button.size.width <= frame.origin.x + frame.size.width + 0.5
    })
}

fn screens(mtm: MainThreadMarker) -> Vec<(NSRect, NSRect)> {
    NSScreen::screens(mtm).iter().map(|s| (s.frame(), s.visibleFrame())).collect()
}

fn status_button(mtm: MainThreadMarker) -> Option<NSRect> {
    with(|s| s.status_item.as_ref()?.button(mtm).and_then(|b| super::submenus_left::button_screen_rect(&b))).flatten()
}

thread_local! {
    /// The root window's height at each status measurement, by label, across both openings; and the height the
    /// display leaves under its bar (`room`), from the first.
    static HEIGHTS: RefCell<Vec<(&'static str, f64)>> = const { RefCell::new(Vec::new()) };
    static ROOM: Cell<f64> = const { Cell::new(0.0) };
    /// Deterministic JSON records of every live status placement measurement (`<dir>/placement.json`).
    static PLACEMENTS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Bug note 2026-12-14T17-41-33: Toby's menu with Agent expanded was 849 pt tall (MENU_LIVE_EXPECT_PT changes it; 0
/// turns the check off).
const REPORTED_PT: f64 = 849.0;

/// What the heights measured across the status probe say is wrong: the first frame is not the reported menu's height
/// (only where the display has room for it; a shorter display scrolls it), folding Agent does not shorten it, and
/// expanding it again or opening it again does not give the first height back.
pub(crate) fn height_failures(heights: &[(&str, f64)], expect: Option<f64>, room: f64) -> Vec<String> {
    let at = |label: &str| heights.iter().rev().find(|(l, _)| *l == label).map(|(_, h)| *h);
    let mut out = vec![];
    let Some(first) = at("first") else { return vec!["first: no first frame was measured".into()] };
    match expect {
        Some(e) if room + 0.5 >= e => if (first - e).abs() > 1.0 {
            out.push(format!("first: the menu is {first:.0} pt tall, the reported Agent-expanded menu {e:.0} pt (see rows.txt)"));
        },
        Some(e) => eprintln!("STATUS height check skipped: the display has {room:.0} pt under its bar, the reported menu needs {e:.0}"),
        None => {}
    }
    match (at("folded"), at("expanded")) {
        (Some(f), Some(x)) => {
            if f >= x - 1.0 { out.push(format!("folded: Agent folded is {f:.0} pt, not shorter than expanded {x:.0} pt")); }
            if (x - first).abs() > 1.0 { out.push(format!("expanded: {x:.0} pt after folding and expanding again, {first:.0} pt at first")); }
        }
        _ => out.push("folded/expanded: not measured".into()),
    }
    for label in ["reopened", "reopened-settled", "warm"] {
        match at(label) {
            Some(h) if (h - first).abs() > 1.0 => out.push(format!("{label}: {h:.0} pt on a later opening, {first:.0} pt on the first")),
            Some(_) => {}
            None => out.push(format!("{label}: not measured")),
        }
    }
    out
}

/// Checks that expanding Personalisation in the live status menu genuinely grew the menu (when display room permits)
/// and folding Personalisation returned to the folded height.
pub(crate) fn personalisation_height_failures(heights: &[(&str, f64)], room: f64) -> Vec<String> {
    let at = |label: &str| heights.iter().rev().find(|(l, _)| *l == label).map(|(_, h)| *h);
    let mut out = vec![];
    match (at("folded"), at("personalisation-expanded"), at("personalisation-folded")) {
        (Some(folded), Some(p_open), Some(p_folded)) => {
            if room > folded + 20.0 {
                if p_open <= folded + 1.0 {
                    out.push(format!("personalisation-expanded: {p_open:.0} pt, not taller than folded {folded:.0} pt"));
                }
                if p_folded >= p_open - 1.0 {
                    out.push(format!("personalisation-folded: {p_folded:.0} pt, not shorter than personalisation-expanded {p_open:.0} pt"));
                }
            }
            if (p_folded - folded).abs() > 1.0 {
                out.push(format!("personalisation-folded: {p_folded:.0} pt, folded baseline was {folded:.0} pt"));
            }
        }
        _ => out.push("personalisation-expanded/personalisation-folded: not measured".into()),
    }
    out
}

/// The cold opening in the drop's state (`personalisation-first`, Personalisation open): its first frame is the height
/// the same menu reached by pressing Personalisation open (`personalisation-expanded`), its settled frame does not
/// move from it, and it fits the room under the bar (a taller menu would run into the Dock or scroll).
pub(crate) fn personalisation_first_failures(heights: &[(&str, f64)], room: f64) -> Vec<String> {
    let at = |label: &str| heights.iter().rev().find(|(l, _)| *l == label).map(|(_, h)| *h);
    let mut out = vec![];
    let (Some(first), Some(settled)) = (at("personalisation-first"), at("personalisation-first-settled")) else {
        return vec!["personalisation-first: not measured".into()];
    };
    if let Some(pressed) = at("personalisation-expanded") {
        if (first - pressed).abs() > 1.0 {
            out.push(format!("personalisation-first: {first:.0} pt, the pressed-open menu was {pressed:.0} pt"));
        }
    }
    if (settled - first).abs() > 1.0 {
        out.push(format!("personalisation-first-settled: {settled:.0} pt, its first frame was {first:.0} pt"));
    }
    if room > 0.0 && first > room + 1.0 {
        out.push(format!("personalisation-first: {first:.0} pt, taller than the {room:.0} pt under the bar"));
    }
    out
}

/// Whether the live sections run draws the open menu into a picture after each press (`record_root`'s `<name>.png`).
/// VM run 20261215T174158Z: in all five runs (candidate, matched baseline, engine fixture) every press's screen changed
/// once more 0.79–0.81 s after it, when that picture was taken (700 ms, then the drawing), and nowhere else; after the
/// Personalisation press the folded rows showed over the open ones until the next press, while the picture itself was
/// clean. `MENU_LIVE_SNAPSHOT=off` takes none (the A/B arm); unset or anything else keeps the picture as before.
fn snapshots() -> bool {
    std::env::var("MENU_LIVE_SNAPSHOT").as_deref() != Ok("off")
}

/// One row of the open menu's table at rest, as AppKit has it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RestRow {
    pub title: String,
    /// Its item's index in the root menu (`None`: the row holds no root item).
    pub index: Option<usize>,
    /// Its item is hidden.
    pub hidden: bool,
    /// Its row view's top and height in the table (y down).
    pub y: f64,
    pub h: f64,
    /// Where its layer shows its top, in the same coordinates (`None`: no layer, or one under another parent).
    pub layer_y: Option<f64>,
    /// A layer offset or mask left on it (`menu_motion` clears both at rest).
    pub moved: bool,
}

/// The open menu's rows at rest: the rows the table shows (top first), the root items that should show (index, title;
/// separators left out), the table's height, the visible height of the view clipping it and how far it is scrolled,
/// and the picture bands (`menu_motion`) still over the rows.
#[derive(Clone, Debug, Default)]
pub(crate) struct RestTable {
    pub rows: Vec<RestRow>,
    pub expected: Vec<(usize, String)>,
    pub table_h: f64,
    pub clip_h: f64,
    pub scrolled: f64,
    pub bands: usize,
}

/// What is wrong with the open menu's rows once a change has settled (`settled_rows`): a row of a hidden item, a row of
/// no root item, rows out of menu order or drawn over each other, a layer showing elsewhere than its row is laid out,
/// motion left on a row, a picture band left over the rows, a root item with no row, and, where the menu fits
/// (`fits`: shorter than the room under the bar), rows scrolled, cut off below the window or ending well above it.
/// The folded-over-open overlap of VM run 20261215T174158Z is the overlap case, if AppKit's views show it.
pub(crate) fn rest_failures(label: &str, t: &RestTable, fits: bool) -> Vec<String> {
    let mut out = vec![];
    for r in &t.rows {
        if r.hidden { out.push(format!("{label}: \"{}\" is drawn though its item is hidden", r.title)); }
        if r.index.is_none() { out.push(format!("{label}: a row holds no item of the menu (\"{}\")", r.title)); }
        if let Some(ly) = r.layer_y {
            if (ly - r.y).abs() > 1.0 { out.push(format!("{label}: \"{}\" shows at {ly:.1} pt, laid out at {:.1} pt", r.title, r.y)); }
        }
        if r.moved { out.push(format!("{label}: \"{}\" keeps a motion offset or mask at rest", r.title)); }
    }
    for pair in t.rows.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        if b.y < a.y + a.h - 0.5 {
            out.push(format!("{label}: \"{}\" ({:.1}+{:.1}) overlaps \"{}\" ({:.1}+{:.1})", b.title, b.y, b.h, a.title, a.y, a.h));
        }
        if let (Some(i), Some(j)) = (a.index, b.index) {
            if j <= i { out.push(format!("{label}: \"{}\" shows below \"{}\", out of menu order", b.title, a.title)); }
        }
    }
    if t.bands > 0 { out.push(format!("{label}: {} picture band(s) left over the rows", t.bands)); }
    let shown: Vec<usize> = t.rows.iter().filter_map(|r| r.index).collect();
    let missing: Vec<&str> = t.expected.iter().filter(|(i, _)| !shown.contains(i)).map(|(_, title)| title.as_str()).collect();
    if fits && !missing.is_empty() { out.push(format!("{label}: no row for {missing:?}")); }
    if fits {
        if t.scrolled.abs() > 0.5 { out.push(format!("{label}: the rows are scrolled {:.1} pt in a menu that fits", t.scrolled)); }
        let bottom = t.rows.iter().map(|r| r.y + r.h).fold(0.0, f64::max);
        if bottom > t.clip_h + 0.5 { out.push(format!("{label}: the rows run to {bottom:.1} pt, below the window's {:.1} pt", t.clip_h)); }
        // A menu's own inset under its last row is a few points; a band the height of a row or more is rows missing.
        if !t.rows.is_empty() && t.clip_h - bottom > 12.0 { out.push(format!("{label}: the rows end at {bottom:.1} pt, {:.1} pt above the window's bottom", t.clip_h - bottom)); }
    }
    out
}

/// Before a reopening: the menu must be clean, or that opening rebuilds every row before its first frame (`open_work`;
/// bug note 2026-12-14T17-41-33). `reopened` comes at once after a close that only looked and folded; `warm` after
/// value updates made while it was shut, and after any build after the close has had its time.
pub(crate) fn reopen_failure(label: &str, needs_rebuild: bool) -> Option<String> {
    needs_rebuild.then(|| format!("{label}: the menu needed a rebuild as it opened again"))
}

/// The root menu's visible rows, top to bottom (title, or the view's class), with each view row's height: what to
/// set beside the reported screenshot when the height differs.
fn rows_text(root: &NSMenu) -> String {
    let mut out = String::new();
    for item in root.itemArray().iter() {
        if item.isHidden() { continue }
        if item.isSeparatorItem() { out.push_str("---\n"); continue }
        let title = super::menu::row_title(&item);
        match item.view() {
            Some(v) => out.push_str(&format!("{:.1}\t{}\t{}\n", v.frame().size.height, v.class().name().to_string_lossy(), title)),
            None => out.push_str(&format!("native\t{}{}\n", title, if item.hasSubmenu() { " ▸" } else { "" })),
        }
    }
    out
}

// In the disposable guest, measure AppKit's actual window, including a second
// layout request while the state is borrowed (the disclosure click path). The frame read is the window's own, never
// a corrected one; the only move is the injected displacement, which the anchor must undo.
fn measure_status(label: &'static str, inject: bool) -> Step {
    Box::new(move |ctx| {
        let Some(w) = root_window(&ctx.root, ctx.mtm) else { return false };
        let Some(screen) = w.screen() else { return false };
        let display = super::submenus_left::display_of(&screen);
        let v = display.visible;
        let item = status_button(ctx.mtm);
        let valid_item = item.filter(|b| super::submenus_left::anchor_in_display_bar(*b, display));
        let ceiling = super::submenus_left::status_ceiling(display, valid_item);
        if inject {
            with(|_| {
                let mut f = w.frame();
                f.origin.y = ceiling - f.size.height - 33.0;
                w.setFrame_display(f, true);
            });
        }
        let f = w.frame();
        let gap = ceiling - (f.origin.y + f.size.height);
        let bar = item.is_some_and(|b| in_menu_bar(b, &screens(ctx.mtm)));
        let personalisation_open = with(|s| !s.settings_value.collapsed.contains(&crate::model::MenuSection::Personalisation)).unwrap_or(false);
        eprintln!("STATUS {label} actual={f:?} screen={v:?} safe_top={} scale={} button={item:?} in_bar={bar} ceiling={ceiling} gap={gap} personalisation_open={personalisation_open}",
            display.safe_top, display.scale);
        let btn_json = match item {
            Some(b) => format!("[{:.2},{:.2},{:.2},{:.2}]", b.origin.x, b.origin.y, b.size.width, b.size.height),
            None => "null".into(),
        };
        PLACEMENTS.with(|p| p.borrow_mut().push(format!(
            "{{\"label\":\"{label}\",\"frame\":[{:.2},{:.2},{:.2},{:.2}],\"screen\":[{:.2},{:.2},{:.2},{:.2}],\"visible\":[{:.2},{:.2},{:.2},{:.2}],\"safe_top\":{:.2},\"scale\":{:.2},\"button\":{btn_json},\"in_bar\":{bar},\"ceiling\":{ceiling:.2},\"gap\":{gap:.2},\"personalisation_open\":{personalisation_open}}}",
            f.origin.x, f.origin.y, f.size.width, f.size.height,
            display.frame.origin.x, display.frame.origin.y, display.frame.size.width, display.frame.size.height,
            v.origin.x, v.origin.y, v.size.width, v.size.height,
            display.safe_top, display.scale,
        )));
        match item {
            Some(b) if bar => {
                let x = b.origin.x + b.size.width / 2.;
                let v_right = v.origin.x + v.size.width;
                if x >= v.origin.x && x <= v_right && (x < f.origin.x || x > f.origin.x + f.size.width) {
                    ctx.failures.push(format!("{label} wrong horizontal position"));
                }
            }
            _ => ctx.failures.push(format!("{label}: the status item is not in the menu bar ({item:?}); the anchor was not exercised")),
        }
        if f.origin.y < v.origin.y - 1. { ctx.failures.push(format!("{label} below visible screen")); }
        if gap.abs() > 1.0 { ctx.failures.push(format!("{label} gap {gap}")); }
        HEIGHTS.with(|h| h.borrow_mut().push((label, f.size.height)));
        if label == "first" { ROOM.set(ceiling - v.origin.y); }
        std::fs::write(ctx.dir.join(label), format!("{gap}")).ok();
        true
    })
}

/// Presses a section's live `CheckRow` inside the open status menu via its accessibility press action (no posted
/// mouse/cursor events, cursor untouched), verifying the row is live, visible, and attached to a window.
fn press_status_header(section: crate::model::MenuSection) -> Result<(), String> {
    let row = with(|s| s.sections.get(&section).map(|(h, _)| h.clone())).flatten()
        .ok_or_else(|| format!("{section:?}: section header row missing"))?;
    if row.isHidden() {
        return Err(format!("{section:?}: section header row is hidden"));
    }
    if row.window().is_none() {
        return Err(format!("{section:?}: section header row has no window"));
    }
    let ok: Bool = unsafe { msg_send![&*row, accessibilityPerformPress] };
    if !ok.as_bool() {
        return Err(format!("{section:?}: accessibilityPerformPress returned NO"));
    }
    Ok(())
}

/// Verifies that expanding Personalisation in the live status menu actually exposed its live rows (`Speed`, `Wake Sound`).
fn verify_personalisation_open() -> Step {
    Box::new(|ctx| {
        let detail = with(|s| {
            let open = !s.settings_value.collapsed.contains(&crate::model::MenuSection::Personalisation);
            let visible_rows = s.sections.get(&crate::model::MenuSection::Personalisation)
                .map(|(_, items)| items.iter().filter(|i| !i.isHidden()).count())
                .unwrap_or(0);
            let speed_attached = s.speed_row.as_ref().and_then(|r| r.window()).is_some();
            let wake_attached = s.wake_sound_row.as_ref().and_then(|r| r.window()).is_some();
            (open, visible_rows, speed_attached, wake_attached)
        });
        let ok = detail.is_some_and(|(open, rows, speed, wake)| open && rows >= 3 && speed && wake);
        check(ctx, "Personalisation expanded in live status menu", ok, format!("{detail:?}"));
        std::fs::write(ctx.dir.join("personalisation-expanded-rows.txt"), rows_text(&ctx.root)).ok();
        true
    })
}

/// The open root menu's rows as AppKit has them now, read only (no layout, no drawing): each row view of its table
/// with its item, frame and layer, the root items that should show, and the table's clip.
fn rest_table(root: &NSMenu, window: &NSWindow) -> Option<RestTable> {
    use objc2_app_kit::NSTableRowView;
    let table = super::menu_motion::table_of(window)?;
    let items = root.itemArray();
    let index_of = |item: &NSMenuItem| items.iter().position(|i| std::ptr::eq(&*i, item));
    let host = table.layer();
    let flipped = host.as_ref().is_some_and(|h| h.contentsAreFlipped());
    let table_h = table.bounds().size.height;
    let mut views: Vec<*const objc2_quartz_core::CALayer> = vec![];
    let mut rows: Vec<RestRow> = table.subviews().iter().filter_map(|v| {
        if let Some(l) = v.layer() { views.push(Retained::as_ptr(&l)); }
        let view = v.downcast::<NSTableRowView>().ok()?;
        // A hidden or zero-height row view draws nothing (however AppKit keeps the rows of hidden items).
        if view.isHidden() || view.frame().size.height < 0.5 { return None }
        let holder = view.subviews().firstObject()?;
        if !objc2_foundation::NSObjectProtocol::respondsToSelector(&*holder, sel!(menuItem)) { return None }
        let item: Option<Retained<NSMenuItem>> = unsafe { msg_send![&*holder, menuItem] };
        let item = item?;
        let f = view.frame();
        let layer = view.layer();
        let index = index_of(&*item);
        let layer_y = layer.as_ref().and_then(|l| {
            let parent: Option<Retained<objc2_quartz_core::CALayer>> = unsafe { msg_send![&**l, superlayer] };
            let same = parent.as_ref().zip(host.as_ref()).is_some_and(|(p, h)| std::ptr::eq(&**p, &**h));
            same.then(|| { let lf = l.frame(); if flipped { lf.origin.y } else { table_h - lf.origin.y - lf.size.height } })
        });
        let moved = layer.as_ref().is_some_and(|l| {
            let t = l.affineTransform();
            (t.a - 1.0).abs() > 1e-6 || t.b.abs() > 1e-6 || t.c.abs() > 1e-6 || (t.d - 1.0).abs() > 1e-6 || t.tx.abs() > 0.01 || t.ty.abs() > 0.01
                || l.mask().is_some()
        });
        Some(RestRow { title: super::menu::row_title(&item), index, hidden: item.isHidden(), y: f.origin.y, h: f.size.height, layer_y, moved })
    }).collect();
    rows.sort_by(|a, b| a.y.total_cmp(&b.y));
    // `menu_motion`'s bands: a clipping layer straight on the table's layer, holding a picture, with height.
    let bands = host.as_ref().map_or(0, |h| unsafe { h.sublayers() }.map_or(0, |subs| subs.iter().filter(|s| {
        !views.contains(&Retained::as_ptr(s)) && !s.isHidden() && s.masksToBounds() && s.frame().size.height >= 1.0
            && unsafe { s.sublayers() }.is_some_and(|c| c.count() > 0)
    }).count()));
    let expected = items.iter().enumerate().filter(|(_, i)| !i.isHidden() && !i.isSeparatorItem())
        .map(|(n, i)| (n, super::menu::row_title(&i))).collect();
    let (clip_h, scrolled) = table.enclosingScrollView().map(|s| { let b = s.contentView().bounds(); (b.size.height, b.origin.y) })
        .unwrap_or((table_h, 0.0));
    Some(RestTable { rows, expected, table_h, clip_h, scrolled, bands })
}

/// The open menu's rows once a change has settled, read without touching them (`rest_failures`), at `uptime` on the
/// recorder's clock so the frame recorded then can be set beside it. `<dir>/<label>-table.txt` lists every row (with
/// MENU_LIVE_DUMP, `<label>-views.txt` the window's whole view tree).
fn settled_rows(label: impl Into<String>) -> Step {
    let label: String = label.into();
    Box::new(move |ctx| {
        let label = label.as_str();
        let at = uptime();
        let Some(window) = root_window(&ctx.root, ctx.mtm) else { return false };
        let room = ROOM.get();
        let fits = room <= 0.0 || window.frame().size.height < room - 1.0;
        let table = rest_table(&ctx.root, &window);
        let failures = match &table {
            Some(t) => rest_failures(label, t, fits),
            None => vec![format!("{label}: the open menu has no table of rows")],
        };
        if let Some(t) = &table {
            let mut text = format!("table {:.1} clip {:.1} scrolled {:.1} bands {} fits {fits}\n", t.table_h, t.clip_h, t.scrolled, t.bands);
            for r in &t.rows {
                text.push_str(&format!("{:.1}\t{:.1}\t{}\t{:?}\t{}{}\t{}\n", r.y, r.h, r.layer_y.map_or("-".into(), |y| format!("{y:.1}")), r.index,
                    if r.hidden { "HIDDEN " } else { "" }, if r.moved { "MOVED" } else { "" }, r.title));
            }
            std::fs::write(ctx.dir.join(format!("{label}-table.txt")), text).ok();
        }
        if std::env::var_os("MENU_LIVE_DUMP").is_some() {
            let mut out = String::new();
            if let Some(frame_view) = window.contentView().and_then(|c| unsafe { c.superview() }) { dump_views(&frame_view, 0, &mut out); }
            std::fs::write(ctx.dir.join(format!("{label}-views.txt")), out).ok();
        }
        let line = format!("{{\"settled\":\"{label}\",\"uptime\":{at:.6},\"snapshots\":{},\"rows\":{},\"expected\":{},\"failures\":{}}}",
            snapshots(), table.as_ref().map_or(0, |t| t.rows.len()), table.as_ref().map_or(0, |t| t.expected.len()), failures.len());
        println!("{line}");
        ctx.report.push(line);
        check(ctx, &format!("{label}: the rows at rest"), failures.is_empty(), failures.join("; "));
        true
    })
}

/// The first tick the menu is on screen after `pop_up` (each opening's rebuild included): how long the open took
/// (`<dir>/<label>.ms`), and its first frame measured as `measure_status` does, anchored before any correction.
fn first_frame(label: &'static str) -> Step {
    let mut measure = measure_status(label, false);
    Box::new(move |ctx| {
        if root_window(&ctx.root, ctx.mtm).is_none() { return false }
        let ms = now_ms();
        if !measure(ctx) { return false }
        if ctx.open.is_empty() { ctx.open.push(ctx.root.clone()); }
        eprintln!("STATUS {label} open_ms={ms:.1}");
        std::fs::write(ctx.dir.join(format!("{label}.ms")), format!("{ms:.1}")).ok();
        std::fs::write(ctx.dir.join(format!("{label}-rows.txt")), rows_text(&ctx.root)).ok();
        ctx.report.push(format!("{{\"open\":\"{label}\",\"first_frame_ms\":{ms:.1}}}"));
        true
    })
}

/// The root menu window is in the space above the islands' (asked of WindowServer).
fn lifted_check(label: &'static str) -> Step {
    Box::new(move |ctx| {
        let lifted = root_window(&ctx.root, ctx.mtm).and_then(|w| super::status_layer::is_lifted(&w));
        eprintln!("STATUS {label} above_islands={lifted:?}");
        if lifted != Some(true) { ctx.failures.push(format!("{label}: menu not above the islands ({lifted:?})")); }
        true
    })
}

thread_local! {
    static STAND_IN: RefCell<Option<Retained<NSWindow>>> = const { RefCell::new(None) };
}

/// A job island's stand-in: a red pill in the islands' overlay space (level 100, as `island.rs` joins its panels),
/// across the menu's right edge halfway down, where the report's islands sat. `show` false orders it out. It never
/// takes focus (ordered in without activating; not key).
fn stand_in_island(show: bool) -> Step {
    Box::new(move |ctx| {
        if !show {
            STAND_IN.with(|s| if let Some(w) = s.borrow_mut().take() { w.orderOut(None) });
            return true;
        }
        use objc2::MainThreadOnly as _;
        let Some(menu) = root_window(&ctx.root, ctx.mtm) else { return false };
        let m = menu.frame();
        let rect = objc2_foundation::NSRect::new(NSPoint::new(m.origin.x + m.size.width - 120.0, m.origin.y + m.size.height * 0.5),
            objc2_foundation::NSSize::new(320.0, 44.0));
        let w = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(NSWindow::alloc(ctx.mtm), rect,
                objc2_app_kit::NSWindowStyleMask::Borderless, objc2_app_kit::NSBackingStoreType::Buffered, false)
        };
        unsafe { w.setReleasedWhenClosed(false) };
        w.setBackgroundColor(Some(&objc2_app_kit::NSColor::systemRedColor()));
        w.setLevel(objc2_app_kit::NSStatusWindowLevel + 1);
        w.setIgnoresMouseEvents(true);
        w.orderFrontRegardless();
        super::overlay_space::join(&w, "Menu fixture island");
        eprintln!("STATUS island stand-in at {:?}", w.frame());
        STAND_IN.with(|s| *s.borrow_mut() = Some(w));
        let mut check = lifted_check("first");
        check(ctx)
    })
}

/// Live (`heimdall-ui-demo --menu-sections-live <dir>`): the whole menu on Toby's setup (`menu_climb_render::toby`,
/// Agent open) pops up on the main display, and its section headers are pressed by code as a click does
/// (`check_row_clicked`), each change recorded on the root menu window at every display refresh: its width and height,
/// how long the press held the main thread, the longest gap between ticks. Toby, 30 Oct 21:11: opening Background Tasks
/// lags "because it gets longer and also wider"; the width must never change. Writes `<dir>/sections.json`.
pub(crate) fn sections(dir: &Path) -> Vec<String> {
    let mtm = MainThreadMarker::new().expect("--menu-sections-live runs on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    std::fs::create_dir_all(dir).ok();
    super::submenus_left::install();
    if std::env::var_os("MENU_LIVE_BEFORE").is_none() { super::menu_motion::install(); super::menu_group::install(); }
    let (report, failures) = twice(|| {
        let mut state = super::offscreen::demo_menu(mtm, |s| {
            super::menu_climb_render::toby(s);
            s.settings_value.collapsed = crate::model::MenuSection::ALL.iter().copied().filter(|x| *x != crate::model::MenuSection::Agent).collect();
            if status_probe() {
                // Toby's two T3 Claude instances (the fixtures' names): Agent ▸ Allowed Accounts shows, as on his menu.
                s.relay_accounts = [("claudeAgent", "Claude"), ("claudeAgent_claude_code_2", "Claude Code 2")]
                    .map(|(id, name)| crate::model::RelayAccount { id: id.into(), name: name.into() }).to_vec();
                if engines_fixture() { s.engine_packages = super::engine_packages::vm_demo_fixture(); }
            }
        });
        state.on_action = app_echo(state.settings_value.clone());
        if status_probe() {
            use objc2_app_kit::NSStatusBar;
            use objc2::runtime::ProtocolObject;
            let item = NSStatusBar::systemStatusBar().statusItemWithLength(34.0);
            item.setVisible(true);
            item.button(mtm).unwrap().setTitle(&objc2_foundation::NSString::from_str("H"));
            state.menu.setDelegate(Some(ProtocolObject::from_ref(&*state.controller)));
            if let Some(button) = item.button(mtm) { super::submenus_left::bind_status(&state.menu, &button); }
            item.setMenu(Some(&state.menu));
            state.status_item = Some(item.clone());
            // The menu opens from the status item only once AppKit has put its button in the menu bar (bounded: 10 s).
            let placed = |item: &objc2_app_kit::NSStatusItem| item.button(mtm).and_then(|b| super::submenus_left::button_screen_rect(&b));
            let deadline = Instant::now() + std::time::Duration::from_secs(10);
            let mut waited = 0.0;
            loop {
                objc2_foundation::NSRunLoop::currentRunLoop().runUntilDate(&objc2_foundation::NSDate::dateWithTimeIntervalSinceNow(0.05));
                waited += 0.05;
                if waited >= 0.35 && placed(&item).is_some_and(|b| in_menu_bar(b, &screens(mtm))) { break }
                if Instant::now() > deadline { break }
            }
            let button = placed(&item);
            let in_bar = button.is_some_and(|b| in_menu_bar(b, &screens(mtm)));
            let host = item.button(mtm).and_then(|b| b.window()).map(|w| w.frame());
            eprintln!("STATUS item button={button:?} host={host:?} in_bar={in_bar} after {waited:.2} s");
            if !in_bar {
                // Opened from an item outside the bar, AppKit puts the menu at the screen's edge: nothing to measure.
                NSStatusBar::systemStatusBar().removeStatusItem(&item);
                state.status_item = None;
                drop(state);
                return (vec![], vec![format!("the status item never reached the menu bar in 10 s ({button:?}); nothing measured")]);
            }
        }
        let root = state.menu.clone();
        let controller: Retained<AnyObject> = Retained::into_super(Retained::into_super(state.controller.clone()));
        let previous = super::STATE.with(|s| s.replace(Some(state)));
        use crate::model::MenuSection::*;
        // MENU_LIVE_PRESS=click: a header pressed as a real click is, a mouse-down and a mouse-up posted to this app's
        // own event queue at the header's centre (never a system event, the cursor untouched), so the menu's tracking
        // sees the mouse-up wherever the rows have moved by then; otherwise `check_row_clicked`, as accessibility does.
        let clicks = std::env::var("MENU_LIVE_PRESS").is_ok_and(|p| p == "click");
        let header = move |section: crate::model::MenuSection| move || {
            if clicks { click_header(section) } else { super::check_row_clicked(super::menu::section_row(section)) }
        };
        let mut steps: Vec<Step> = vec![Box::new(|ctx: &mut Ctx| { if root_window(&ctx.root, ctx.mtm).is_none() { return false } ctx.open.push(ctx.root.clone()); true }), wait_for_go(), wait(400.0)];
        if status_probe() {
            HEIGHTS.with(|h| h.borrow_mut().clear());
            PLACEMENTS.with(|p| p.borrow_mut().clear());
            // Cold: the tall menu (Toby's setup, Agent expanded) measured on its very first frame, with a stand-in job
            // island in the islands' overlay space across its right edge (bug note 2026-12-14T17-41-33).
            let mut steps: Vec<Step> = vec![first_frame("first"), stand_in_island(true), wait_for_go(), wait(400.0)];
            // The rows at the first opening, before any press or picture: the check's own baseline (a failure here,
            // on a screen that shows the menu right, is the check misreading AppKit, not the menu).
            steps.extend([measure_status("opened", false), settled_rows("opened-settled"), wait(400.0), measure_status("borrowed", true), wait(500.0)]);
            // In status_probe mode, drive each live section CheckRow directly via accessibilityPerformPress (never
            // posting mouse/cursor events, which causes AppKit's status-menu tracking to close when the cursor sits
            // outside the menu). Exercises Agent fold, Personalisation expand + row verification + fold, and Agent expand.
            for (name, section, verify_personalisation) in [
                ("folded", Agent, false),
                ("personalisation-expanded", Personalisation, true),
                ("personalisation-folded", Personalisation, false),
                ("expanded", Agent, false),
            ] {
                steps.extend(record_root(name, move |ctx| {
                    if let Err(err) = press_status_header(section) {
                        check(ctx, name, false, err);
                    }
                }));
                steps.push(wait(300.0));
                if verify_personalisation {
                    steps.push(verify_personalisation_open());
                }
                // Late: the rows once more just before the next press, ~1.6 s after this one (the 17:41Z overlap
                // showed from ~0.8 s until the next press).
                steps.extend([measure_status(name, false), wait(600.0), settled_rows(format!("{name}-late"))]);
            }
            if engines_fixture() { steps.push(verify_engine_picker()); }
            let (mut report, mut failures) = pop_up(steps, root.clone(), dir, &controller, mtm);
            // Warm: the same menu opened again at once, Agent still expanded; its first frame anchored and above the
            // island. The first open only looked and folded, so its close left the menu clean: this open only syncs
            // (the 18:32 guest run, before the fix, rebuilt 57 rows in 498 ms here; bug note 2026-12-14T17-41-33).
            if let Some(line) = reopen_failure("reopened", with(|s| s.needs_rebuild()).unwrap_or(true)) {
                println!("FAIL {line}");
                failures.push(line);
            }
            let again: Vec<Step> = vec![first_frame("reopened"), wait(400.0), measure_status("reopened-settled", false),
                lifted_check("reopened-settled"), settled_rows("reopened-settled"), stand_in_island(false)];
            let (r, f) = pop_up(again, root.clone(), dir, &controller, mtm);
            report.extend(r);
            failures.extend(f);
            // Between the warm opens, what changes all day while the menu is shut: an app's sound starting or stopping,
            // the open bug count. Neither may mark the menu (both used to); the next open syncs them. Neither changes a
            // row's height, so the warm opening is measured against the first as before.
            let _ = with(|s| {
                let mut apps = s.app_audio.clone();
                if let Some(a) = apps.apps.first_mut() { a.playing = !a.playing; }
                s.apply(crate::UiUpdate::AppAudio(apps));
                s.apply(crate::UiUpdate::BugNotes(crate::demo_bug_notes()));
            });
            // Warm: once any build after the close has had its time, the open must only sync; its first frame is timed.
            let settle = super::PREBUILD_AFTER_CLOSE.as_secs_f64() + 0.4;
            objc2_foundation::NSRunLoop::currentRunLoop().runUntilDate(&objc2_foundation::NSDate::dateWithTimeIntervalSinceNow(settle));
            if let Some(line) = reopen_failure("warm", with(|s| s.needs_rebuild()).unwrap_or(true)) {
                println!("FAIL {line}");
                failures.push(line);
            }
            let warm: Vec<Step> = vec![first_frame("warm"), wait(400.0), lifted_check("warm"), settled_rows("warm-settled")];
            let (r, f) = pop_up(warm, root.clone(), dir, &controller, mtm);
            report.extend(r);
            failures.extend(f);
            // The 15 Dec drop's state (same route in the candidate and the matched baseline): opened cold with
            // Personalisation expanded, the menu lifted over the job islands; its very first frame hangs flush from the
            // bar, before any correction runs. The menu keeps one big section open (`menu::one_open`, Agent first in
            // menu order), so asking for Agent and Personalisation both built Agent alone (VM run 16:58Z: 849 pt, no
            // Personalisation rows). The drop's menu was 823 pt: Personalisation open, Agent folded, which is what is
            // asked for here; the build's own accordion still decides, and a build that folds it fails below.
            let built_open = with(|s| {
                s.settings_value.collapsed = crate::model::MenuSection::ALL.iter().copied().filter(|x| *x != Personalisation).collect();
                s.rebuild_menu();
                !s.settings_value.collapsed.contains(&Personalisation)
            });
            if built_open != Some(true) {
                let line = format!("personalisation-first: the menu was built without Personalisation open ({built_open:?})");
                println!("FAIL {line}");
                failures.push(line);
            }
            // Late as well: the rows still right 1.2 s after the opening, with no picture taken in this opening.
            let drop_open: Vec<Step> = vec![first_frame("personalisation-first"), verify_personalisation_open(), wait(400.0),
                measure_status("personalisation-first-settled", false), lifted_check("personalisation-first-settled"),
                settled_rows("personalisation-first-settled"), wait(800.0), settled_rows("personalisation-first-late")];
            let (r, f) = pop_up(drop_open, root, dir, &controller, mtm);
            report.extend(r);
            failures.extend(f);
            STAND_IN.with(|s| if let Some(w) = s.borrow_mut().take() { w.orderOut(None) });
            // Content, fold, Personalisation expand/fold and reopen across both openings (only when both ran to the end: a cut run already failed).
            if !failures.iter().any(|f| f.starts_with("the menu closed") || f.starts_with("step ")) {
                let expect = std::env::var("MENU_LIVE_EXPECT_PT").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(REPORTED_PT);
                let heights = HEIGHTS.with(|h| h.borrow().clone());
                eprintln!("STATUS heights {heights:?} room={:.0}", ROOM.get());
                for line in height_failures(&heights, (expect > 0.0).then_some(expect), ROOM.get())
                    .into_iter()
                    .chain(personalisation_height_failures(&heights, ROOM.get()))
                    .chain(personalisation_first_failures(&heights, ROOM.get()))
                {
                    println!("FAIL {line}");
                    failures.push(line);
                }
            }
            let placements = PLACEMENTS.with(|p| p.borrow().clone());
            std::fs::write(dir.join("placement.json"), format!("[\n{}\n]\n", placements.join(",\n"))).ok();
            let _ = with(|s| {
                if let Some(item) = s.status_item.take() {
                    objc2_app_kit::NSStatusBar::systemStatusBar().removeStatusItem(&item);
                }
            });
            super::STATE.with(|s| *s.borrow_mut() = previous);
            return (report, failures);
        }
        // Every section opened from another open section (the app echoes each fold), folded, and opened from all folded.
        for (name, section) in [("open-background", Background), ("fold-background", Background), ("open-engine", Engine),
            ("open-decider", Decider), ("fold-decider", Decider), ("open-personalisation", Personalisation), ("open-agent", Agent),
            ("fold-agent", Agent), ("reopen-background", Background), ("switch-engine", Engine), ("fold-engine", Engine),
            ("reopen-personalisation", Personalisation), ("fold-personalisation", Personalisation), ("reopen-decider", Decider),
            ("reopen-agent", Agent)] {
            let press = header(section);
            steps.extend(record_root(name, move |_| press()));
            steps.push(wait(250.0));
        }
        let out = pop_up(steps, root, dir, &controller, mtm);
        super::STATE.with(|s| *s.borrow_mut() = previous);
        out
    });
    std::fs::write(dir.join("sections.json"), format!("[\n{}\n]\n", report.join(",\n"))).ok();
    failures
}

/// As `record_press`, on the root menu's window, its width and top edge with its height.
fn record_root(name: &'static str, press: impl Fn(&mut Ctx) + 'static) -> Vec<Step> {
    vec![
        Box::new(move |ctx| {
            ctx.sampling = root_window(&ctx.root, ctx.mtm);
            ctx.samples.clear();
            WIDTHS.with(|w| w.borrow_mut().clear());
            TOPS.with(|t| t.borrow_mut().clear());
            START.with(|s| s.set(Some(Instant::now())));
            ctx.since = 0.0;
            PRESS_UPTIME.with(|p| p.set(uptime()));
            press(ctx);
            ctx.press_ms = now_ms();
            true
        }),
        Box::new(move |ctx| {
            if now_ms() < 700.0 { return false }
            ctx.sampling = None;
            let widths = WIDTHS.with(|w| w.borrow().clone());
            let tops = TOPS.with(|t| t.borrow().clone());
            let mut changes: Vec<(f64, f64)> = vec![];
            for (t, h) in &ctx.samples {
                if changes.last().is_none_or(|(_, last)| (last - h).abs() > 0.25) { changes.push((*t, *h)); }
            }
            let mut ticks: Vec<f64> = vec![0.0];
            ticks.extend(ctx.samples.iter().map(|(t, _)| *t));
            let gap = ticks.windows(2).map(|w| w[1] - w[0]).fold(0.0, f64::max);
            let span = match (changes.get(1), changes.last()) { (Some(a), Some(b)) => b.0 - a.0, _ => 0.0 };
            let (wmin, wmax) = widths.iter().fold((f64::MAX, 0.0f64), |(a, b), w| (a.min(*w), b.max(*w)));
            let (tmin, tmax) = if tops.is_empty() {
                (0.0, 0.0)
            } else {
                tops.iter().fold((f64::MAX, f64::MIN), |(a, b), y| (a.min(*y), b.max(*y)))
            };
            let top_drift = (tmax - tmin).max(0.0);
            if status_probe() && top_drift > 1.0 {
                check(ctx, name, false, format!("top edge drifted {top_drift:.1} pt during resize ({tmin:.1}..{tmax:.1})"));
            }
            let line = format!(
                "{{\"press\":\"{name}\",\"uptime\":{:.6},\"samples\":{},\"distinct_heights\":{},\"from\":{:.1},\"to\":{:.1},\"change_span_ms\":{span:.1},\"press_ms\":{:.1},\"max_gap_ms\":{gap:.1},\"width_min\":{wmin:.1},\"width_max\":{wmax:.1},\"top_min\":{tmin:.1},\"top_max\":{tmax:.1},\"top_drift\":{top_drift:.2},\"changes\":[{}]}}",
                PRESS_UPTIME.with(|p| p.get()), ctx.samples.len(), changes.len(), changes.first().map_or(0.0, |c| c.1), changes.last().map_or(0.0, |c| c.1), ctx.press_ms,
                changes.iter().map(|(t, h)| format!("[{t:.1},{h:.1}]")).collect::<Vec<_>>().join(","),
            );
            println!("{line}");
            ctx.report.push(line);
            // In the guest: the rows read once the change has settled, before any picture is taken of them.
            if status_probe() { let mut rest = settled_rows(format!("{name}-settled")); rest(ctx); }
            if snapshots() {
                // The picture draws the live window (`cacheDisplayInRect`); its time on the recorder's clock, so the
                // frames recorded around it can be told from the press's own.
                let start = uptime();
                composite(&ctx.dir.join(format!("{name}.png")), &open_windows(ctx));
                let line = format!("{{\"snapshot\":\"{name}\",\"uptime_start\":{start:.6},\"uptime_end\":{:.6}}}", uptime());
                println!("{line}");
                ctx.report.push(line);
            }
            ctx.since = now_ms();
            true
        }),
        // The rows again on the next tick, after the picture (none taken: the same rows a tick later).
        Box::new(move |ctx| {
            if status_probe() { let mut rest = settled_rows(format!("{name}-after-snapshot")); rest(ctx); }
            true
        }),
    ]
}

thread_local! {
    /// The root window's width at each tick while `record_root` samples.
    static WIDTHS: RefCell<Vec<f64>> = const { RefCell::new(Vec::new()) };
    /// The root window's top edge (origin.y + height) at each tick while `record_root` samples.
    static TOPS: RefCell<Vec<f64>> = const { RefCell::new(Vec::new()) };
    /// When the current press began, on CLOCK_UPTIME_RAW (the frame recorder's clock).
    static PRESS_UPTIME: Cell<f64> = const { Cell::new(0.0) };
}

/// The menu window's view tree (MENU_LIVE_DUMP): class, frame, layer, and the item a view belongs to.
fn dump_views(view: &NSView, depth: usize, out: &mut String) {
    let f = view.frame();
    let layer: bool = view.wantsLayer() || view.layer().is_some();
    let flipped = view.isFlipped();
    let hidden = view.isHidden();
    let item: Option<Retained<NSMenuItem>> = if objc2_foundation::NSObjectProtocol::respondsToSelector(view, sel!(menuItem)) { unsafe { msg_send![view, menuItem] } } else { None };
    out.push_str(&format!("{}{} ({:.1},{:.1} {:.1}x{:.1}) layer={layer} flipped={flipped}{}{}\n", "  ".repeat(depth), view.class().name().to_string_lossy(),
        f.origin.x, f.origin.y, f.size.width, f.size.height, if hidden { " HIDDEN" } else { "" }, item.map(|i| format!(" item=\"{}\"", i.title())).unwrap_or_default()));
    for sub in view.subviews().iter() { dump_views(&sub, depth + 1, out); }
}

fn uptime() -> f64 {
    let mut ts: libc::timespec = unsafe { std::mem::zeroed() };
    unsafe { libc::clock_gettime(libc::CLOCK_UPTIME_RAW, &mut ts) };
    ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9
}

/// MENU_LIVE_GO=<file>: the presses wait (up to 20 s) for the frame recorder to create the file once it captures. The
/// root menu window's frame goes first to `<file>.frame` (x, top from the main display's top, width, height, in points),
/// where the recorder finds which strip of the display to capture. The root window is found from the root menu's own
/// views (`root_window`), so a window lifted above the islands is found too; 20 s without it, or without the file,
/// is a failure and the script goes on.
fn wait_for_go() -> Step {
    const LIMIT_MS: f64 = 20_000.0;
    let go = std::env::var_os("MENU_LIVE_GO").map(PathBuf::from);
    let mut told = false;
    let mut began: Option<Instant> = None;
    Box::new(move |ctx| {
        let Some(go) = &go else { return true };
        let waited = began.get_or_insert_with(Instant::now).elapsed().as_secs_f64() * 1000.0;
        if !told {
            let Some(window) = root_window(&ctx.root, ctx.mtm) else {
                if waited <= LIMIT_MS { return false }
                check(ctx, "the root menu window is found for the recorder", false, format!("none in {LIMIT_MS:.0} ms"));
                return true;
            };
            let f = window.frame();
            let top = NSScreen::screens(ctx.mtm).firstObject().map_or(0.0, |s| s.frame().size.height) - (f.origin.y + f.size.height);
            let mut name = go.clone().into_os_string();
            name.push(".frame");
            std::fs::write(PathBuf::from(name), format!("{} {} {} {}", f.origin.x, top, f.size.width, f.size.height)).ok();
            if std::env::var_os("MENU_LIVE_DUMP").is_some() {
                let mut out = String::new();
                if let Some(frame_view) = window.contentView().and_then(|c| unsafe { c.superview() }) { dump_views(&frame_view, 0, &mut out); }
                std::fs::write(ctx.dir.join("views.txt"), out).ok();
            }
            told = true;
        }
        if go.exists() { return true }
        if waited <= LIMIT_MS { return false }
        check(ctx, "the frame recorder started", false, format!("{} did not appear in {LIMIT_MS:.0} ms", go.display()));
        true
    })
}

/// The app's side of a header press (crates/app pipeline/actions.rs), so the live menu meets the echoes the app sends:
/// each `SetSectionsCollapsed` saved and the whole settings published back after the save (MENU_ECHO_MS, default 2 ms)
/// from another thread through the app's own update path (`Ui::send`, which coalesces only what is still pending).
/// MENU_NO_ECHO: none. (The before build's harness echoes main cc9afdc2's one action per section the same way.)
fn app_echo(base: crate::model::Settings) -> Box<dyn Fn(crate::model::UiAction)> {
    use crate::model::UiAction;
    if std::env::var_os("MENU_NO_ECHO").is_some() { return Box::new(|_| {}) }
    let delay = std::time::Duration::from_secs_f64(std::env::var("MENU_ECHO_MS").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(2.0) / 1000.0);
    let (tx, rx) = std::sync::mpsc::channel::<UiAction>();
    std::thread::spawn(move || {
        for action in rx {
            let UiAction::SetSectionsCollapsed(list) = action else { continue };
            std::thread::sleep(delay);
            let mut settings = base.clone();
            settings.collapsed = list;
            crate::Ui::handle().send(crate::model::UiUpdate::Settings(settings));
        }
    });
    Box::new(move |action| { let _ = tx.send(action); })
}

/// A header's click as the menu's tracking meets it: a mouse-down at the row's centre, the mouse-up 90 ms later at the
/// same place on screen, both posted to this app's own queue (no system event; the cursor never moves).
fn click_header(section: crate::model::MenuSection) {
    let Some(row) = with(|s| s.sections.get(&section).map(|(h, _)| h.clone())).flatten() else { return };
    let Some(window) = row.window() else { return };
    let b = row.bounds();
    let at = row.convertPoint_toView(NSPoint::new(b.size.width / 2.0, b.size.height / 2.0), None);
    let screen = window.convertPointToScreen(at);
    let post = move |kind: NSEventType, window: &NSWindow| {
        let local = window.convertPointFromScreen(screen);
        let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            kind, local, NSEventModifierFlags(0), objc2_foundation::NSProcessInfo::processInfo().systemUptime(), window.windowNumber(), None, 0, 1, 1.0);
        if let (Some(event), Some(mtm)) = (event, MainThreadMarker::new()) { NSApplication::sharedApplication(mtm).postEvent_atStart(&event, false); }
    };
    post(NSEventType::LeftMouseDown, &window);
    let window = window.clone();
    let up = block2::RcBlock::new(move |_: std::ptr::NonNull<NSTimer>| post(NSEventType::LeftMouseUp, &window));
    let timer = unsafe { NSTimer::timerWithTimeInterval_repeats_block(0.09, false, &up) };
    unsafe { NSRunLoop::currentRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_foundation::NSSize;

    fn r(x: f64, y: f64, w: f64, h: f64) -> NSRect { NSRect::new(NSPoint::new(x, y), NSSize::new(w, h)) }

    /// Day 14 guest, 1920 × 1080 with a 30 pt bar: the status button AppKit had not placed yet sat at (0, −30), and
    /// the menu opened at the screen's left edge; placed, it sits in the bar strip.
    #[test]
    fn a_status_button_counts_only_in_the_menu_bar() {
        let guest = [(r(0., 0., 1920., 1080.), r(0., 90., 1920., 960.))];
        assert!(!in_menu_bar(r(0., -30., 50., 30.), &guest));
        assert!(in_menu_bar(r(1700., 1050., 34., 30.), &guest));
        // Past the display's right edge, or with no size: not placed.
        assert!(!in_menu_bar(r(1900., 1050., 34., 30.), &guest));
        assert!(!in_menu_bar(r(1700., 1050., 0., 0.), &guest));
        // Toby's 1728 × 1117 display with its 38 pt bar, and a second display stacked above: each one's own bar.
        let two = [(r(0., 0., 1728., 1117.), r(0., 0., 1728., 1079.)), (r(0., 1117., 1440., 900.), r(0., 1117., 1440., 870.))];
        assert!(in_menu_bar(r(1290., 1079., 40., 38.), &two));
        assert!(in_menu_bar(r(1300., 1987., 40., 30.), &two));
        // Halfway down a display is no menu bar.
        assert!(!in_menu_bar(r(1290., 600., 40., 38.), &two));
    }

    /// 15 Dec guest (stage1-foreground, matched-stage1): the placed button's own bounds 1622,1054 34×22 sit inset in
    /// the 30 pt bar (host window 1614,1050 50×30) and were rejected for not touching the display's top, so nothing
    /// was measured; the unplaced button at 1622,1084 (above the 1080 pt display) must still be rejected.
    #[test]
    fn an_inset_button_inside_the_bar_counts_and_one_above_the_display_does_not() {
        let guest = [(r(0., 0., 1920., 1080.), r(0., 90., 1920., 960.))];
        assert!(in_menu_bar(r(1622., 1054., 34., 22.), &guest));
        assert!(in_menu_bar(r(1614., 1050., 50., 30.), &guest));
        assert!(!in_menu_bar(r(1622., 1084., 34., 22.), &guest));
        // Hanging below the bar strip, even partly: not in the bar.
        assert!(!in_menu_bar(r(1622., 1040., 34., 22.), &guest));
        // Auto-hidden bar (visible frame reaches the top): the top 40 pt count, lower does not.
        let hidden = [(r(0., 0., 1920., 1080.), r(0., 90., 1920., 990.))];
        assert!(in_menu_bar(r(1622., 1054., 34., 22.), &hidden));
        assert!(!in_menu_bar(r(1622., 1000., 34., 22.), &hidden));
        assert!(!in_menu_bar(r(1622., 1084., 34., 22.), &hidden));
        // A second display with a nonzero, negative origin keeps its own strip.
        let left = [(r(0., 0., 1920., 1080.), r(0., 90., 1920., 960.)), (r(-1440., -200., 1440., 900.), r(-1440., -200., 1440., 870.))];
        assert!(in_menu_bar(r(-300., 674., 34., 22.), &left));
        assert!(!in_menu_bar(r(-300., 704., 34., 22.), &left));
    }

    fn all(first: f64, folded: f64, expanded: f64, reopened: f64) -> Vec<(&'static str, f64)> {
        vec![("first", first), ("opened", first), ("borrowed", first), ("folded", folded), ("expanded", expanded),
            ("reopened", reopened), ("reopened-settled", reopened), ("warm", reopened)]
    }

    #[test]
    fn a_reopening_must_find_the_menu_clean() {
        assert_eq!(reopen_failure("warm", false), None);
        assert_eq!(reopen_failure("reopened", false), None);
        let line = reopen_failure("reopened", true).expect("a menu that still needs a build fails");
        assert_eq!(line, "reopened: the menu needed a rebuild as it opened again");
        // The warm opening is measured like the others: missing or at another height, it fails.
        let f = height_failures(&all(849., 560., 849., 849.)[..7], Some(849.), 960.);
        assert_eq!(f, vec!["warm: not measured".to_string()]);
        let mut h = all(849., 560., 849., 849.);
        h[7].1 = 801.;
        assert_eq!(height_failures(&h, Some(849.), 960.), vec!["warm: 801 pt on a later opening, 849 pt on the first".to_string()]);
    }

    #[test]
    fn the_reported_menu_folds_and_reopens_at_its_own_height() {
        assert!(height_failures(&all(849., 560., 849., 849.), Some(849.), 960.).is_empty());
        // The day 14 guest's menu was 801 pt: not the reported content.
        let short = height_failures(&all(801., 560., 801., 801.), Some(849.), 960.);
        assert_eq!(short.len(), 1, "{short:?}");
        assert!(short[0].starts_with("first: the menu is 801 pt"));
        // A display too short for 849 pt scrolls the menu: no content check there, the rest still holds.
        assert!(height_failures(&all(692., 560., 692., 692.), Some(849.), 692.).is_empty());
        assert!(height_failures(&all(801., 560., 801., 801.), None, 960.).is_empty());
    }

    #[test]
    fn a_fold_that_does_not_shorten_or_a_reopen_that_changes_height_fails() {
        let f = height_failures(&all(849., 849., 849., 849.), Some(849.), 960.);
        assert!(f.iter().any(|l| l.starts_with("folded:")), "{f:?}");
        let f = height_failures(&all(849., 560., 825., 849.), Some(849.), 960.);
        assert!(f.iter().any(|l| l.starts_with("expanded:")), "{f:?}");
        let f = height_failures(&all(849., 560., 849., 801.), Some(849.), 960.);
        assert_eq!(f.iter().filter(|l| l.starts_with("reopened")).count(), 2, "{f:?}");
        // Steps that never ran are named, never passed.
        let f = height_failures(&[("first", 849.)], Some(849.), 960.);
        assert!(f.iter().any(|l| l.contains("not measured")), "{f:?}");
        assert_eq!(height_failures(&[], Some(849.), 960.), vec!["first: no first frame was measured".to_string()]);
    }

    #[test]
    fn personalisation_expansion_and_fold_heights_are_verified() {
        let ok = [("folded", 694.), ("personalisation-expanded", 823.), ("personalisation-folded", 694.)];
        assert!(personalisation_height_failures(&ok, 960.).is_empty());
        // Short display where both states hit the scroll cap still requires both measurements and consistent fold height.
        let short = [("folded", 685.), ("personalisation-expanded", 685.), ("personalisation-folded", 685.)];
        assert!(personalisation_height_failures(&short, 692.).is_empty());
        // No growth on a display with plenty of room fails.
        let flat = [("folded", 694.), ("personalisation-expanded", 694.), ("personalisation-folded", 694.)];
        assert!(!personalisation_height_failures(&flat, 960.).is_empty());
        // Missing Personalisation steps fail.
        assert!(!personalisation_height_failures(&[("folded", 694.)], 960.).is_empty());
        // The cold Personalisation opening: the pressed-open height (VM 16:58Z: 823 pt), not Agent's 849 pt, and
        // within the room under the bar.
        let cold = |first: f64, settled: f64| vec![("personalisation-expanded", 823.), ("personalisation-first", first), ("personalisation-first-settled", settled)];
        assert!(personalisation_first_failures(&cold(823., 823.), 960.).is_empty());
        assert!(!personalisation_first_failures(&cold(849., 849.), 960.).is_empty(), "Agent's menu is not the drop's");
        assert!(!personalisation_first_failures(&cold(823., 849.), 960.).is_empty(), "the settled frame moved");
        assert!(!personalisation_first_failures(&cold(823., 823.), 800.).is_empty(), "taller than the room");
        assert!(!personalisation_first_failures(&[("personalisation-expanded", 823.)], 960.).is_empty(), "not measured");
    }

    fn row(title: &str, index: usize, y: f64, h: f64) -> RestRow {
        RestRow { title: title.into(), index: Some(index), hidden: false, y, h, layer_y: Some(y), moved: false }
    }

    /// Personalisation open as the 17:41Z run's composite drew it: Agent, Decider, Personalisation and its four rows,
    /// then Background Tasks under its separator; the window's clip ends under the last row.
    fn open_rows() -> RestTable {
        let rows = vec![row("Agent", 7, 260., 24.), row("Decider", 8, 284., 24.), row("Personalisation", 9, 308., 24.),
            row("Voice", 10, 332., 24.), row("", 11, 356., 46.), row("Wake Sound", 12, 402., 24.), row("Name & Icon", 13, 426., 24.),
            row("", 14, 450., 11.), row("Background Tasks", 15, 461., 24.)];
        let expected = rows.iter().filter(|r| r.index != Some(14)).map(|r| (r.index.unwrap(), r.title.clone())).collect();
        RestTable { rows, expected, table_h: 485., clip_h: 489., scrolled: 0., bands: 0 }
    }

    #[test]
    fn settled_rows_in_order_pass() {
        assert_eq!(rest_failures("personalisation-expanded-late", &open_rows(), true), Vec::<String>::new());
    }

    /// VM run 20261215T174158Z f000102 (candidate), f000095 (baseline), f000104 (engines): ~0.8 s after Personalisation
    /// opened, Background Tasks showed over Voice and the window's bottom stood empty, until the next press.
    #[test]
    fn folded_rows_drawn_over_open_ones_fail() {
        let mut t = open_rows();
        t.rows.last_mut().unwrap().y = 332.;
        t.rows.sort_by(|a, b| a.y.total_cmp(&b.y));
        let f = rest_failures("personalisation-expanded-after-snapshot", &t, true);
        assert!(f.iter().any(|l| l.contains("overlaps")), "{f:?}");
        assert!(f.iter().any(|l| l.contains("out of menu order")), "{f:?}");
        // A taller window over the same rows: the empty band at the bottom.
        let mut t = open_rows();
        t.clip_h = 600.;
        assert!(rest_failures("x", &t, true).iter().any(|l| l.contains("above the window's bottom")));
        // The rows drawn where their layers were left, not where they are laid out.
        let mut t = open_rows();
        t.rows[3].layer_y = Some(461.);
        assert!(rest_failures("x", &t, true).iter().any(|l| l.contains("shows at 461.0")));
    }

    #[test]
    fn hidden_missing_stale_and_moved_rows_fail() {
        let mut t = open_rows();
        t.rows[3].hidden = true;
        assert!(rest_failures("x", &t, true).iter().any(|l| l.contains("hidden")));
        let mut t = open_rows();
        t.rows.remove(3);
        assert!(rest_failures("x", &t, true).iter().any(|l| l.contains("no row for [\"Voice\"]")));
        // A short display scrolls the menu: rows below the clip are not missing there.
        assert!(!rest_failures("x", &t, false).iter().any(|l| l.contains("no row for")));
        let mut t = open_rows();
        t.rows[0].index = None;
        assert!(rest_failures("x", &t, true).iter().any(|l| l.contains("no item of the menu")));
        let mut t = open_rows();
        t.rows[2].moved = true;
        t.bands = 1;
        let f = rest_failures("x", &t, true);
        assert!(f.iter().any(|l| l.contains("motion offset")) && f.iter().any(|l| l.contains("picture band")), "{f:?}");
        let mut t = open_rows();
        t.scrolled = 40.;
        assert!(rest_failures("x", &t, true).iter().any(|l| l.contains("scrolled")));
        let mut t = open_rows();
        t.clip_h = 400.;
        assert!(rest_failures("x", &t, true).iter().any(|l| l.contains("below the window")));
    }
}
