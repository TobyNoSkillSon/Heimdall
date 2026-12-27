//! Heimdall's UI: the menu-bar item and its menu, the live transcript, setup, the voice-name entry and
//! Speakers. Settings live in the menu, as Vella's do. Native AppKit through objc2, in Vella's visual language (dark native menu, SF Symbols, a green or
//! orange status line over a grey fact line, system fonts, the Models table's section labels and hairlines).
//!
//! Threads: `run` takes over the main thread. Any thread sends `UiUpdate`s through a `Ui` handle; they are applied
//! on the main queue (no polling). User actions arrive at the `on_action` callback, on the main thread.
//!
//! ```no_run
//! let ui = ui::Ui::handle();
//! std::thread::spawn(move || ui.send(ui::UiUpdate::Listen(ui::ListenState::Listening)));
//! ui::run(ui::Options::default(), |action| println!("{action:?}"));
//! ```
// The menu target's `define_class!` (crates/ui/src/mac/mod.rs) has more methods than the default macro recursion
// limit expands (Heimdall T3's menu actions and Camera ▸ Calibrate Gaze… took it past 128).
#![recursion_limit = "256"]

/// The island domain (one object: pill, notes, questions, pull-down, reader, drawing overlay, pointing) lives in
/// `src/island/` — its models here, its AppKit renderer in `src/island/mac/` (declared from `mac/mod.rs`).
pub mod island;
pub use island::{agent_notice, chat, drawing, drop, persona, reader};
pub use island::hand_bar; // hands (g1122/hand-motions)
pub mod agent_view;
pub mod agent_debug;
pub mod model;
// Heimdall's real memory: the app and every helper under it (26 Oct).
pub mod memory;
// Global shortcuts (24 Oct): the table, its labels and conflict checks.
pub mod shortcuts;
// Speaking ▸ the voice: Local or API (night 1022 menu).
pub mod speech_voice;
pub mod voice_packs;
// Personalise (26 Oct): the assistant's name (its wake word too), the user's name and the mark.
pub mod identity;
// Move to Applications: the launch offer of a public copy run from outside Applications (Foster item 9).
pub mod move_offer;
// ---- islands display (night 1107, bug note 2026-11-07T02-02-35) ----
// Settings `islands_display`: the islands follow the pointer, or stay on one named display.
pub mod islands_display;
// ---- end islands display ----
pub use island::{Activity, CommandCue, CommandKind, HealthControl, HealthCue, IslandReport, Part, ISLAND_WINDOW_TITLE};
pub use model::*;

/// Inventory only. Run outside AppKit's menu callbacks, without opening a capture session.
#[cfg(all(feature = "public", target_os = "macos"))]
pub fn camera_preferences() -> Cameras {
    use objc2_av_foundation::*;
    use objc2_foundation::NSArray;
    objc2::rc::autoreleasepool(|_| unsafe {
        let Some(media) = AVMediaTypeVideo else { return Cameras::default() };
        let types = NSArray::from_slice(&[
            AVCaptureDeviceTypeBuiltInWideAngleCamera,
            AVCaptureDeviceTypeContinuityCamera,
            AVCaptureDeviceTypeExternal,
        ]);
        let session = AVCaptureDeviceDiscoverySession::discoverySessionWithDeviceTypes_mediaType_position(
            &types, Some(media), AVCaptureDevicePosition::Unspecified);
        let devices = session.devices().iter().map(|d| CameraChoice {
            id: d.uniqueID().to_string(),
            name: d.localizedName().to_string(),
            built_in: d.deviceType().isEqualToString(AVCaptureDeviceTypeBuiltInWideAngleCamera)
                && !d.isContinuityCamera() && d.position() != AVCaptureDevicePosition::Back
                && d.transportType() == i32::from_be_bytes(*b"bltn"),
        }).collect();
        Cameras { devices, ..Default::default() }
    })
}
/// Camera ▸ Show Gaze's marker window (personal edition): Heimdall's screen capture leaves it out
/// (`screen::EXCLUDED_WINDOW_TITLES`, kept equal by a test in crates/app).
pub const GAZE_WINDOW_TITLE: &str = "Heimdall Gaze";
// ---- night1203 review-fixes (review 1203 #4) ----
static GAZE_CAPTURE_CHECK: std::sync::OnceLock<fn() -> bool> = std::sync::OnceLock::new();
/// The app hands the marker its screen capture's answer (`screen::gaze_window_excluded`): whether every running
/// Heimdall recording leaves the marker's window out. Only then is the marker shared with other apps' captures (his
/// streams); unset (a lab, a render) or false, it stays out of every capture.
pub fn set_gaze_capture_check(check: fn() -> bool) {
    let _ = GAZE_CAPTURE_CHECK.set(check);
}
/// The answer now; false when no check was set.
pub fn gaze_capture_excludes() -> bool {
    GAZE_CAPTURE_CHECK.get().is_some_and(|check| check())
}
// ---- end night1203 review-fixes ----
/// Camera ▸ Calibrate Gaze…'s overlay window (personal edition; bug note 2026-11-20T17-12-13): left out of Heimdall's
/// screen capture the same way.
pub const GAZE_CALIBRATION_WINDOW_TITLE: &str = "Heimdall Gaze Calibration";
/// Hand motions' ring round what his gaze and pinch picked (Heimdall T3): left out of the capture the same way.
pub const HAND_TARGET_WINDOW_TITLE: &str = "Heimdall Hand Target";
// ---- t3native ----
/// Heimdall T3 (the `t3native` feature): the personal edition's UI with no built-in agent, no local engine and no
/// provider settings; the agent is always a T3 Code relay thread (menu: no Engine tile or section, Agent and Model
/// lists T3's models and accounts; Setup: no Providers step, Connect T3 Code third and required).
// ---- public-t3 ---- The parts of t3native (docs/editions.md): (a) relay-only, the agent part above, which the public
// edition takes too; (b) t3-identity; (c) t3-coexist; and Heimdall T3 as a whole.
pub const RELAY_ONLY: bool = cfg!(feature = "relay-only");
pub const T3_IDENTITY: bool = cfg!(feature = "t3-identity");
pub const COEXIST: bool = cfg!(feature = "t3-coexist");
pub const T3_EDITION: bool = cfg!(feature = "t3native");
// ---- end public-t3 ----
/// The line Setup's Camera step shows about the gaze calibration copied from the installed Heimdall (set by the app at
/// its first run, before Setup opens).
#[cfg(feature = "t3-coexist")]
static CAMERA_NOTE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
#[cfg(feature = "t3-coexist")]
pub fn set_camera_note(note: Option<String>) { *CAMERA_NOTE.lock().unwrap_or_else(|e| e.into_inner()) = note; }
#[cfg(feature = "t3-coexist")]
pub fn camera_note() -> Option<String> { CAMERA_NOTE.lock().unwrap_or_else(|e| e.into_inner()).clone() }
// ---- end t3native ----
mod updates;

#[cfg(target_os = "macos")]
// Without `lab` the render harnesses are left out, and the helpers only they call (render-only accessors, the icon
// writer, previews) look unused: dead code is judged in the lab build, which the crate's tests and the demo use.
#[cfg_attr(not(feature = "lab"), allow(dead_code, unused_imports))]
mod mac;
#[cfg(target_os = "macos")]
pub use mac::permissions;
#[cfg(target_os = "macos")]
pub use mac::phone_pairing::{configure_pairing, request_phone_pairing};

/// Whether this Mac has an SF Symbol of that name (Personalise: the agent's icon choice is checked before it is saved).
#[cfg(target_os = "macos")]
pub fn sf_symbol_exists(name: &str) -> bool {
    mac::util::symbol(name).is_some()
}

use std::path::PathBuf;

/// Native pixel sizes of the active displays (the display mode's backing pixels, what crates/screen scales from).
/// Thread-safe; no permission.
#[cfg(target_os = "macos")]
pub fn display_sizes() -> Vec<(u32, u32)> {
    use std::ffi::c_void;
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
        fn CGDisplayCopyDisplayMode(display: u32) -> *mut c_void;
        fn CGDisplayModeGetPixelWidth(mode: *mut c_void) -> usize;
        fn CGDisplayModeGetPixelHeight(mode: *mut c_void) -> usize;
        fn CGDisplayModeRelease(mode: *mut c_void);
    }
    let mut ids = [0u32; 16];
    let mut count = 0u32;
    if unsafe { CGGetActiveDisplayList(16, ids.as_mut_ptr(), &mut count) } != 0 {
        return vec![];
    }
    ids[..count as usize]
        .iter()
        .filter_map(|id| unsafe {
            let mode = CGDisplayCopyDisplayMode(*id);
            if mode.is_null() {
                return None;
            }
            let size = (CGDisplayModeGetPixelWidth(mode) as u32, CGDisplayModeGetPixelHeight(mode) as u32);
            CGDisplayModeRelease(mode);
            Some(size)
        })
        .collect()
}

/// Reads an image the Agent window shows (an attachment's archive id) and returns its bytes, or `None` when the
/// archive no longer has it. Called off the main thread.
pub type AttachmentLoader = dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync;

/// Where the Agent window fetches attachment images: the archive, by id. Set once by the app before `run`; until
/// then (and in renders without one) an attachment shows as unavailable.
pub fn set_attachment_loader(loader: impl Fn(&str) -> Option<Vec<u8>> + Send + Sync + 'static) {
    *attachment_loader_slot().lock().unwrap() = Some(std::sync::Arc::new(loader));
}

/// An archived attachment's bytes through the loader the app set (`None` without one).
pub fn load_attachment(id: &str) -> Option<Vec<u8>> {
    attachment_loader().and_then(|l| l(id))
}

pub(crate) fn attachment_loader() -> Option<std::sync::Arc<AttachmentLoader>> {
    attachment_loader_slot().lock().unwrap().clone()
}

fn attachment_loader_slot() -> &'static std::sync::Mutex<Option<std::sync::Arc<AttachmentLoader>>> {
    static SLOT: std::sync::OnceLock<std::sync::Mutex<Option<std::sync::Arc<AttachmentLoader>>>> = std::sync::OnceLock::new();
    SLOT.get_or_init(Default::default)
}

/// How `run` starts.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Never call macOS permission APIs: setup shows the states the app sends and Allow only reports the click.
    /// The demo uses this, so it cannot trigger a permission prompt.
    pub fake_permissions: bool,
    /// Write PNG renders of the menu and every window into this directory, then quit.
    pub render_dir: Option<PathBuf>,
    /// With `render_dir`: only the in-process menu checks (tile and row clicks through the menu window's own
    /// event queue, keyboard navigation), with their renders. Exits 1 when a check fails.
    pub render_checks_only: bool,
    /// Where the system profile lives (`system.json` in Heimdall's data directory): measured on a build's first
    /// launch, read afterwards. `None` (the demo, renders): measured in memory, never written.
    pub system_profile: Option<PathBuf>,
    /// A lab instance (`heimdall --lab-scenario`: the post-install check on a lab profile, lab/postinstall/): no
    /// menu-bar item and no ⌃⌘M, so Toby's own Heimdall keeps both, and the island's windows shareable so the lab's
    /// recorder can capture them. Never set by a normal launch.
    pub lab: bool,
}

/// A cheap, `Send + Clone` handle for pushing updates from any thread.
#[derive(Clone, Copy, Debug)]
pub struct Ui {
    _private: (),
}

impl Ui {
    pub fn handle() -> Ui {
        Ui { _private: () }
    }

    /// Applied on the main thread. Pending state updates coalesce; events stay in order.
    /// Updates sent before `run` wait for it.
    pub fn send(&self, update: UiUpdate) {
        #[cfg(target_os = "macos")]
        mac::post(update);
        #[cfg(not(target_os = "macos"))]
        let _ = update;
    }

    /// Runs `f` on the main thread's queue, after the updates already sent. The watchdog uses it as the UI
    /// thread's heartbeat: `f` only runs while the main thread turns.
    pub fn on_main(&self, f: impl FnOnce() + Send + 'static) {
        #[cfg(target_os = "macos")]
        dispatch2::DispatchQueue::main().exec_async(f);
        #[cfg(not(target_os = "macos"))]
        f();
    }
}

/// Runs the UI on the main thread until the app quits. Must be called from `main`'s thread.
#[cfg(target_os = "macos")]
pub fn run(options: Options, on_action: impl Fn(UiAction) + 'static) -> ! {
    mac::run(options, Box::new(on_action))
}

/// Draws the menu-bar helmet in every state, the app icon at every size (and, with `icns`, builds the `.icns`
/// from them) and the menu's tile row with Listening on and off, all offscreen into `dir`: nothing appears on
/// screen. Returns what failed.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_offscreen(dir: &std::path::Path, icns: Option<&std::path::Path>) -> Vec<String> {
    mac::offscreen::render(dir, icns)
}

/// Memory ▸ (26 Oct) and the whole menu with its Memory row, dark and light, offscreen into `dir`; returns what failed.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_memory(dir: &std::path::Path) -> Vec<String> {
    mac::offscreen::memory(dir, objc2_foundation::MainThreadMarker::new().expect("render_memory runs on the main thread"))
}

/// The connect panels (API key, sign-in code, OpenAI-compatible, own engine) in every state, dark and light, drawn
/// offscreen as the key window into `dir`; returns what failed.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_forms(dir: &std::path::Path) -> Vec<String> {
    let mtm = objc2_foundation::MainThreadMarker::new().expect("render_forms runs on the main thread");
    objc2_app_kit::NSApplication::sharedApplication(mtm).setActivationPolicy(objc2_app_kit::NSApplicationActivationPolicy::Prohibited);
    mac::provider_key::render(dir, mtm)
}

/// Setup offscreen: every step and state at real size, dark (`mac::setup::render`); returns what failed.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_wizard(dir: &std::path::Path) -> Vec<String> {
    let mtm = objc2_foundation::MainThreadMarker::new().expect("render_wizard runs on the main thread");
    objc2_app_kit::NSApplication::sharedApplication(mtm).setActivationPolicy(objc2_app_kit::NSApplicationActivationPolicy::Prohibited);
    mac::setup::render(dir, mtm)
}

/// [speech] Speaking ▸ the voice rows offscreen (Local, API, the presets and ElevenLabs submenus); returns what failed.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_speaking(dir: &std::path::Path) -> Vec<String> {
    let mtm = objc2_foundation::MainThreadMarker::new().expect("render_speaking runs on the main thread");
    objc2_app_kit::NSApplication::sharedApplication(mtm).setActivationPolicy(objc2_app_kit::NSApplicationActivationPolicy::Prohibited);
    mac::speaking_menu::render(dir, mtm)
}

/// Personalise offscreen: the menu and its Name & Icon submenu for Heimdall and for Ivy with the leaf (and an invalid
/// name, and a custom SVG mark), the menu-bar mark in every state, the island speaking with the leaf, then the
/// Personalise checks; into `dir`. Returns what failed.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_personalise(dir: &std::path::Path) -> Vec<String> {
    let mtm = objc2_foundation::MainThreadMarker::new().expect("render_personalise runs on the main thread");
    objc2_app_kit::NSApplication::sharedApplication(mtm).setActivationPolicy(objc2_app_kit::NSApplicationActivationPolicy::Prohibited);
    mac::personalise::render(dir, mtm)
}

/// The animation gallery: renders every island card (or only the named ones; `object::gallery`) natively, frame by
/// frame, into `dir/anims/` for `lab/animation-gallery/gallery.html`, and judges every frame (symmetry, clipping,
/// smoothness, rest); nothing appears on screen. Returns what failed, judge findings included.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_gallery(dir: &std::path::Path, only: &[String], fps: f64) -> Vec<String> {
    mac::gallery::run(dir, only, fps)
}

/// Draws the Agent window in every run state and the island's questions offscreen into `dir` (nothing reaches the
/// screen), and drives their controls in-process (target/action, accessibility press, hit-testing, taps on the
/// island's click target). Returns what failed.
/// [chrome] Night 1022 stage 3: the menu's chrome (Agent caption, Debug Agent, the retry line, Support the Developer)
/// and the transcript's speaker naming, rendered and checked offscreen into `dir`. Returns the failed checks.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_chrome(dir: &std::path::Path) -> Vec<String> {
    mac::chrome_render::render(dir)
}

/// The Engine section's models: the quick-pick, Add Model's every Splash model and precision, download, progress and
/// trash, rendered and checked offscreen into `dir`; returns what failed.
#[cfg(feature = "lab")]
pub fn render_engine_models(dir: &std::path::Path) -> Vec<String> {
    mac::engine_render::render(dir)
}

/// The Engine section in every engine state, the Engine tile beside it, This Mac in Agent ▸ Model, and the menu's
/// foldable sections, rendered and checked offscreen into `dir`; returns what failed.
#[cfg(feature = "lab")]
pub fn render_engine_section(dir: &std::path::Path) -> Vec<String> {
    mac::engine_section_render::render(dir)
}

/// Engine Packages ▸ with the VM mock fixture: every row's check, badge and click resolution, then a rescan applied in
/// place that must strand rows and approval alerts drawn for the old content; checked offscreen into `dir`.
#[cfg(feature = "lab")]
pub fn render_engine_packages(dir: &std::path::Path) -> Vec<String> {
    mac::engine_packages::render(dir)
}

/// The whole menu in every state the UX climb judges (lab/climb/menu-ux).
#[cfg(feature = "lab")]
pub fn render_menu_climb(dir: &std::path::Path) -> Vec<String> {
    mac::menu_climb_render::render(dir)
}

/// The Decider section in every state (at rest, a pick waiting for Confirm, swapping, failed, a missing folder), folded,
/// and Setup's Decider step, rendered and checked offscreen into `dir`; returns what failed.
#[cfg(feature = "lab")]
pub fn render_decider_section(dir: &std::path::Path) -> Vec<String> {
    mac::decider_section_render::render(dir)
}

/// Agent ▸ Model's click-then-confirm, the relay's models and the built-in engine's Add Provider, rendered and checked
/// offscreen into `dir`; returns what failed.
#[cfg(feature = "lab")]
pub fn render_model_choice(dir: &std::path::Path) -> Vec<String> {
    let mut failures = mac::model_choice_render::render(dir);
    // Every Heimdall menu: only a deliberate exit (a window, panel, Quit) closes it on a click.
    if let Some(mtm) = objc2_foundation::MainThreadMarker::new() { failures.extend(mac::menu_live::audit(mtm)); }
    failures
}

/// Background Tasks ▸ Model: providers opening in place to their models and thinking levels, T3's instances, rendered
/// and checked offscreen into `dir`; returns what failed.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_background_picker(dir: &std::path::Path) -> Vec<String> {
    mac::background_picker_render::render(dir)
}
/// Agent ▸ Model ▸ Claude Code subscription's account rows, rendered offscreen with their checks (`heimdall-ui-demo --relay-account`).
#[cfg(feature = "lab")]
pub fn render_relay_account(dir: &std::path::Path) -> Vec<String> {
    mac::model_choice_render::render_accounts(dir)
}

// ---- t3native ---- (Heimdall T3 only lab render)
/// Heimdall T3's menu (no Engine, Agent and Model, Background Tasks ▸ Model) and Setup's Connect T3 Code step, rendered
/// and checked offscreen into `dir` with fake T3 data (`heimdall-ui-demo --t3native`); returns what failed.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
#[cfg(feature = "t3native")]
pub fn render_t3native(dir: &std::path::Path) -> Vec<String> {
    mac::t3native_render::render(dir)
}

/// ---- public-t3 ---- The relay-only public edition's Connect T3 Code in every state, the no-account screen and the
/// update's one-page Setup, rendered and checked offscreen at real size (`heimdall-ui-demo --public-t3`).
#[cfg(target_os = "macos")]
#[cfg(all(feature = "lab", feature = "public", feature = "relay-only"))]
pub fn render_public_t3(dir: &std::path::Path) -> Vec<String> {
    let mtm = objc2_foundation::MainThreadMarker::new().expect("--public-t3 runs on the main thread");
    objc2_app_kit::NSApplication::sharedApplication(mtm).setActivationPolicy(objc2_app_kit::NSApplicationActivationPolicy::Prohibited);
    mac::setup::render_public_t3(dir, mtm)
}

/// The Claude relay's menu states (docs/claude-relay.md) rendered and checked offscreen into `dir`; returns what failed.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_claude_relay(dir: &std::path::Path) -> Vec<String> {
    mac::relay_render::render(dir)
}

/// [menu lane, night 1027] The menu's rows under synthetic pointer events and a model added while the menu is open,
/// checked and rendered offscreen into `dir`. Returns the failed checks.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_menu_rows(dir: &std::path::Path) -> Vec<String> {
    mac::menu_rows::render(dir)
}

/// Bug note 2026-12-14T17-41-33 alone: the menu's open, close and warm-open work through the real delegate selectors
/// and row buttons, offscreen (`mac::offscreen::menu_open_work_checks`), without the rest of `--offscreen`, whose API
/// Providers checks expect provider controls a relay-only (T3) build leaves out by design. Returns what failed.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn check_menu_open_work() -> Vec<String> {
    let Some(mtm) = objc2_foundation::MainThreadMarker::new() else { return vec!["check_menu_open_work runs on the main thread".into()] };
    objc2_app_kit::NSApplication::sharedApplication(mtm).setActivationPolicy(objc2_app_kit::NSApplicationActivationPolicy::Prohibited);
    mac::offscreen::menu_open_work_checks(mtm)
}

/// [menu lane, night 1027] Times the open menu's sync with 30 apps, before and after the title cache, and a closed
/// menu's state change, offscreen; prints the numbers.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn bench_menu_sync() -> Vec<String> {
    mac::menu_rows::bench()
}

/// The Bug Notes window offscreen with synthesized notes (open, fixed, closed, unknown class, evidence open; narrow,
/// default and wide), and a click on a card's evidence row. Returns the failed checks.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_bug_notes(dir: &std::path::Path) -> Vec<String> {
    mac::bugs::render(dir)
}

#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_agent(dir: &std::path::Path) -> Vec<String> {
    mac::agent_render::render(dir)
}

/// The question card's grant well for reviewed batches of deletes, drawn offscreen into `dir` (bug note
/// 2026-11-17T12-10-53). Returns the failed checks.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_grants(dir: &std::path::Path) -> Vec<String> {
    mac::agent_render::render_grants(dir)
}

// ---- night1206 secret ----
/// Heimdall's secret card (`ask_secret`, bug note 2026-12-06T23-47-01) drawn offscreen into `dir`, and its OK and
/// Cancel driven through the island host. Returns the failed checks.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_secret_card(dir: &std::path::Path) -> Vec<String> {
    mac::agent_render::render_secret_card(dir)
}
// ---- end night1206 secret ----

/// The island checked offscreen: stills of every card's states (`island-*.png` in `dir`), its windows' properties,
/// clicks through its real event path, and its cost at rest. Returns the failed checks.
/// The island chat's composer and ⌃⌘H checked offscreen (renders into `dir`). Returns the failed checks.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_composer(dir: &std::path::Path) -> Vec<String> {
    mac::island::checks::render_composer(dir)
}

/// Lab, notch typing (bug note 2026-12-15T00-00-49-2): the composer typed into a key a frame through every state the
/// pull-down passes while Toby types, measured and rendered at real size into `dir` (`lab/notch-typing-1215`).
/// Returns the failed checks.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_typing(dir: &std::path::Path) -> Vec<String> {
    mac::island::typing::render(dir)
}

/// Lab only, synthetic: Reduce Motion on for the rest of this process, whatever the system says (the demo binary's
/// `HEIMDALL_LAB_REDUCE_MOTION=1` before `--typing` or `--gallery`). Never called by Heimdall.app.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn force_lab_reduce_motion() {
    mac::island::paint::force_lab_reduce_motion()
}

/// The island's looping content (thinking dots, the loading spinner) offscreen: stills at eight points of its cycle
/// from the model and from the layers' own animation, and the main thread's ticks and commits a second while it
/// loops on a live clock. Returns the failed checks.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_island_loops(dir: &std::path::Path) -> Vec<String> {
    mac::island::loops::run(dir)
}

#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_island(dir: &std::path::Path) -> Vec<String> {
    mac::island::checks::render(dir)
}

/// `heimdall-ui-demo --relay-activity <dir>`: the pulled-down conversation while the agent's turn works and when it
/// has ended, for a Pi turn and a relay turn (bug note 30 Oct 03:00), offscreen at real size. Returns the failures.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_relay_activity(dir: &std::path::Path) -> Vec<String> {
    mac::island::checks::render_relay_activity(dir)
}

/// `heimdall-ui-demo --recovery-countdown <dir>`: the quota recovery card with its countdown (0:47, 0:00) and the same
/// card without one, offscreen at real size. Returns the failures.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_recovery_countdown(dir: &std::path::Path) -> Vec<String> {
    mac::island::checks::render_recovery_countdown(dir)
}

/// `heimdall-ui-demo --catching-up <dir>`: Heimdall catching up (`HealthCue::Busy`): its arrival, the count falling
/// in place, its token at rest, a restart over it and cleared, offscreen at real size. Returns the failures.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_catching_up(dir: &std::path::Path) -> Vec<String> {
    mac::island::checks::render_catching_up(dir)
}

/// Show Islands on Streams, in process: the switch over every island window, and a stand-in island window
/// captured by macOS's `screencapture` with it on (in the capture) and off (absent). Returns the failed checks.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_streams(dir: &std::path::Path) -> Vec<String> {
    mac::streams::check(dir)
}

/// Islands Display ▸ (night 1107, bug note 2026-11-07T02-02-35), offscreen into `dir`: the window rows with its row,
/// and its submenu following the pointer, locked to the MSI, and locked to the MSI while it is unplugged. Returns
/// what failed.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_islands_display(dir: &std::path::Path) -> Vec<String> {
    mac::offscreen::islands_display(dir)
}

/// Camera ▸ (bug notes 2026-11-20T13-35-29, 13-34-01), offscreen into `dir`: the submenu in its states and the whole
/// menu with Camera below Recording, the gaze marker at real size over a dark and a light page, and the marker window's
/// checks (never shown). Personal edition only. Returns what failed.
#[cfg(target_os = "macos")]
#[cfg(all(feature = "lab", not(feature = "public")))]
pub fn render_camera(dir: &std::path::Path) -> Vec<String> {
    mac::offscreen::camera(dir)
}

/// The real menu popped up for a few seconds (no events, the cursor never moves): a row's expansion recorded frame by
/// frame, and clicks inside the menu that must keep it open. Returns the failed checks.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_menu_live(dir: &std::path::Path) -> Vec<String> {
    mac::menu_live::run(dir)
}

#[cfg(target_os = "macos")]
/// LIVE: the whole menu on screen a few seconds, its sections opened and folded by code, each change on real frames.
#[cfg(feature = "lab")]
pub fn render_menu_sections_live(dir: &std::path::Path) -> Vec<String> {
    mac::menu_live::sections(dir)
}

/// Every submenu opens to the left, on the real menu popped up for about a second per scenario (no events, the
/// cursor never moves); screenshots of the nested levels into `dir`. Returns the failed checks.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_submenus_left(dir: &std::path::Path) -> Vec<String> {
    mac::submenus_left::check::run(dir)
}

/// Drawing mode and pointing, in process: the overlay's window properties, strokes and keys through AppKit's event
/// path, Send by a tap through the overlay and through the island's click target (also while the island moves), a
/// Send end to end through a stand-in capture, and the light and marks on the island's clock. Nothing reaches the
/// screen. Returns the failed checks.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_drawing(dir: &std::path::Path) -> Vec<String> {
    mac::draw::check::run(dir)
}

/// Drawing mode over an open menu, live on the main display for `seconds` (a lab check: brief, no pointer events);
/// `own` opens this process's own status menu first, otherwise another app's menu must be open. Prints each change.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn drawing_over_menu(own: bool, seconds: f64) -> ! {
    mac::draw::check::live_over_menu(own, seconds)
}

/// The drop target at the notch, offscreen: synthetic pasteboards through a fake drag session, what the app
/// receives, the island's confirmation, rest, and the motion's contact sheet (`drop-sheet.png` in `dir`). Returns the
/// failed checks.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_drop(dir: &std::path::Path) -> Vec<String> {
    mac::drop_target::check::run(dir)
}

/// A drop on the open pull-down, offscreen: through the click target, the catcher and the composer's field; the
/// attachment rendered into `dir`. Returns the failed checks.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_pulldown_drop(dir: &std::path::Path) -> Vec<String> {
    mac::drop_target::check::run_pulldown(dir)
}

/// The gaze dot and calibration overlay join the overlay space whenever shown, at alpha 0 with the joins recorded.
/// Returns the failed checks.
#[cfg(target_os = "macos")]
#[cfg(all(feature = "lab", not(feature = "public")))]
pub fn check_gaze_windows(dir: &std::path::Path) -> Vec<String> {
    mac::gaze_windows_check::run(dir)
}

/// Links dropped on the notch, several at once and taken late, on private pasteboards, offscreen; nothing is
/// rendered. Returns the failed checks.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn check_drop_links(dir: &std::path::Path) -> Vec<String> {
    mac::drop_target::check::run_links(dir)
}

/// The real drop target over the notch for `seconds`, watching real drags from other apps; each drop printed, never
/// sent. Live checks only (a second drop target over Toby's notch).
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn drop_live(seconds: f64) -> ! {
    mac::drop_target::check::live(seconds)
}

/// The conversation bench (`heimdall-ui-demo --bench-chat N`, `--bench-layout N`).
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn bench_chat(n: usize, layout_only: bool) -> String {
    if layout_only {
        mac::island::bench::layout_variants(n)
    } else {
        mac::island::bench::run(n)
    }
}

/// The visual judge alone: every island card played at 120 Hz and its frames judged (`dir/anims/judge.json`, with the
/// main thread's cost per frame). Returns a report and the number of findings.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_motion(dir: &std::path::Path) -> (String, usize) {
    let mtm = objc2_foundation::MainThreadMarker::new().expect("render_motion runs on the main thread");
    objc2_app_kit::NSApplication::sharedApplication(mtm).setActivationPolicy(objc2_app_kit::NSApplicationActivationPolicy::Prohibited);
    let failures = mac::gallery::judge_all(dir, 120.0);
    let n = failures.len();
    (failures.iter().map(|f| format!("FAILED: {f}\n")).collect(), n)
}

/// A contact sheet of a simulated island sequence (`--seed N`, `--grid a,b,phase` or `--card name`): its key frames
/// on Toby's desktop crop, labelled, offscreen. Returns the sheet's path or why not.
#[cfg(target_os = "macos")]
#[cfg(feature = "lab")]
pub fn render_sheet(dir: &std::path::Path, what: &str, arg: &str) -> Result<std::path::PathBuf, String> {
    let mtm = objc2_foundation::MainThreadMarker::new().ok_or("render_sheet runs on the main thread")?;
    objc2_app_kit::NSApplication::sharedApplication(mtm).setActivationPolicy(objc2_app_kit::NSApplicationActivationPolicy::Prohibited);
    mac::gallery::sheet(dir, what, arg)
}

/// Lab-only hooks for `heimdall --lab-scenario` (lab/postinstall/). Main thread only; a normal launch never calls them.
#[cfg(target_os = "macos")]
pub mod lab {
    use std::path::Path;

    pub use crate::island::object::{Target, Token};

    /// Starts the island's frame log (JSONL); returns the island clock's zero on CLOCK_UPTIME_RAW.
    pub fn frame_log(path: &Path) -> Result<f64, String> {
        crate::mac::lab::frame_log(path)
    }
    pub fn flush_log() {
        crate::mac::lab::flush_log()
    }
    /// Both island windows ordered in at alpha 0 (`true`) or out again: the recorder's window-sharing set-up happens
    /// before the timeline instead of in its first motion.
    pub fn capture_prime(on: bool) {
        crate::mac::lab::capture_prime(on)
    }
    /// A tap on `target` through the island's click target window (AppKit dispatch, the island's own hit test).
    pub fn tap(target: &Target) -> bool {
        crate::mac::lab::tap(target)
    }
    pub fn targets() -> Vec<String> {
        crate::mac::lab::targets()
    }
    pub fn class() -> String {
        crate::mac::lab::class()
    }
    pub fn idle() -> bool {
        crate::mac::lab::idle()
    }
    pub fn animating() -> bool {
        crate::mac::lab::animating()
    }
    pub fn clock() -> String {
        crate::mac::lab::clock()
    }
    pub fn stats() -> (usize, usize, Vec<f64>) {
        crate::mac::lab::stats()
    }
    pub fn windows() -> Vec<(String, [f64; 4])> {
        crate::mac::lab::windows()
    }
    pub fn draw_open() -> Result<(), String> {
        crate::mac::lab::draw_open()
    }
    pub fn draw_stroke(points: &[(f64, f64)]) -> bool {
        crate::mac::lab::draw_stroke(points)
    }
    pub fn draw_strokes() -> usize {
        crate::mac::lab::draw_strokes()
    }
    pub fn draw_at_rest() -> bool {
        crate::mac::lab::draw_at_rest()
    }
}
