//! The AppKit side: one main-thread `State`, one Objective-C `Controller` that receives every target/action and
//! delegate call, and the update queue.

mod agent;
// The island domain's renderer lives in src/island/mac/ (one folder per domain); module paths stay crate::mac::*.
#[cfg(feature = "lab")]
pub(crate) mod agent_render;
mod apple_events;
pub(crate) mod bugs;
/// Background Tasks greyed under one warning triangle in emergency mode (docs/claude-relay.md).
pub(crate) mod background_paused;
/// Background Tasks ▸ Model: providers opening in place to their models and thinking levels, and its renders.
pub(crate) mod background_picker;
#[cfg(feature = "lab")]
pub(crate) mod background_picker_render;
/// `--claude-relay`: the relay's menu renders and checks.
#[cfg(feature = "lab")]
pub(crate) mod relay_render;
// ---- t3native ---- `--t3native`: Heimdall T3's menu and Setup renders and checks.
#[cfg(all(feature = "lab", feature = "t3native"))]
pub(crate) mod t3native_render;
mod controls;
#[path = "../island/mac/draw/mod.rs"]
pub(crate) mod draw;
#[path = "../island/mac/drop/mod.rs"]
pub(crate) mod drop_target;
#[path = "../island/mac/gallery.rs"]
pub(crate) mod gallery;
mod helmet;
#[cfg(feature = "lab")]
pub(crate) mod offscreen;
#[path = "../island/mac/island/mod.rs"]
pub(crate) mod island;
#[path = "../island/mac/lab.rs"]
pub(crate) mod lab;
#[path = "../island/mac/space.rs"]
pub(crate) mod overlay_space;
pub(crate) mod menu;
mod session;
/// Camera ▸ Show Gaze's live marker (personal edition; bug note 2026-11-20T13-34-01).
#[cfg(not(feature = "public"))]
pub(crate) mod gaze_marker;
/// Camera ▸ Calibrate Gaze…'s overlay (personal edition; bug note 2026-11-20T17-12-13).
#[cfg(not(feature = "public"))]
pub(crate) mod gaze_calibration;
/// Hand motions' highlight around what his gaze and pinch picked (Heimdall T3; `docs/personal/hands-motions.md`).
#[cfg(not(feature = "public"))]
pub(crate) mod hand_target;
#[cfg(all(feature = "lab", not(feature = "public")))]
pub(crate) mod gaze_windows_check;
/// [chrome] Support the Developer's resting lighter row.
pub(crate) mod prominent;
/// [chrome] `--chrome`: the chrome's offscreen renders and checks.
#[cfg(feature = "lab")]
pub(crate) mod chrome_render;
#[cfg(feature = "lab")]
pub(crate) mod menu_rows;
pub mod permissions;
pub(crate) mod phone_pairing;
pub(crate) mod provider_key;
pub(crate) mod provider_rows;
pub(crate) mod model_choice;
// ---- t3native ---- Heimdall T3's Agent and Model list.
#[cfg(feature = "relay-only")]
pub(crate) mod t3native_menu;
pub(crate) mod accounts_menu; // night1130 accounts-routing: Agent ▸ Allowed Accounts, All Background Tasks
/// Agent ▸ Model ▸ On This Mac's precision rows.
pub(crate) mod engine_rows;
/// `--engine-models`: the Engine section's models and precisions, rendered and checked.
#[cfg(feature = "lab")]
pub(crate) mod engine_render;
/// The menu's Engine section: the engine's live state, the models on this Mac, Add Model ▸.
pub(crate) mod engine_section;
/// `--engine-section`: the Engine section's states, the Engine tile and the foldable sections, rendered and checked.
#[cfg(feature = "lab")]
pub(crate) mod engine_section_render;
/// The menu's Decider section: the decider's version and its precision, click-then-Confirm, hot-swapped.
pub(crate) mod decider_section;
/// Engine packages v1 menu choice rows and local code-trust approval dialog.
pub(crate) mod engine_packages;
/// `--decider-section`: the Decider section's states and Setup's Decider step, rendered and checked.
#[cfg(feature = "lab")]
pub(crate) mod decider_section_render;
/// `--model-choice`: Agent ▸ Model's click-then-confirm renders and checks.
#[cfg(feature = "lab")]
pub(crate) mod model_choice_render;
/// `--menu-climb`: the whole menu in every state the UX climb judges (lab/climb/menu-ux).
#[cfg(feature = "lab")]
pub(crate) mod menu_climb_render;
#[cfg(feature = "lab")]
mod render;
pub(crate) mod setup;
// Global shortcuts (24 Oct): Carbon registration, the menu's suspension, macOS's own shortcuts.
pub(crate) mod shortcuts;
mod speaker;
mod speakers;
// [speech] Speaking ▸ the voice rows and their target (night 1022 menu).
pub(crate) mod speaking_menu;
pub(crate) mod personalise;
#[path = "../island/mac/streams.rs"]
pub(crate) mod streams;
pub(crate) mod submenus_left;
/// The open status menu above the floating islands (bug note 2026-12-14T17-41-33).
pub(crate) mod status_layer;
#[cfg(feature = "lab")]
pub(crate) mod menu_live;
pub(crate) mod menu_motion;
pub(crate) mod menu_group;
mod transcript;
pub(crate) mod util;

use std::cell::RefCell;
use std::sync::{Mutex, OnceLock};

use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, sel, MainThreadOnly, Message};
use objc2_app_kit::{
    NSAppearance, NSAppearanceNameDarkAqua, NSApplication, NSApplicationActivationPolicy, NSButton, NSMenu,
    NSMenuDelegate, NSMenuItem, NSStatusBar, NSStatusItem, NSTextField, NSWindowDelegate,
    NSApplicationDelegate, NSApplicationTerminateReply, NSVariableStatusItemLength, NSWindow, NSAlertSecondButtonReturn, NSModalResponse,
};
use objc2_foundation::{MainThreadMarker, NSObject, NSObjectProtocol, NSTimer};

use crate::island::object::{Event, Switch};
use crate::model::*;
use crate::Options;

/// Everything the UI knows, owned by the main thread.
pub(crate) struct State {
    mtm: MainThreadMarker,
    controller: Retained<Controller>,
    options: Options,
    on_action: Box<dyn Fn(UiAction)>,
    /// None only in offscreen renders, which build the real menu with nothing in the menu bar.
    status_item: Option<Retained<NSStatusItem>>,
    /// What the menu-bar item last drew (`update_status_button`): a call that would draw the same skips AppKit.
    status_shown: RefCell<Option<StatusLook>>,
    menu: Retained<NSMenu>,
    menu_open: bool,
    /// The menu must be built again before it next shows: a change laid rows the in-place syncs cannot (Friends ▸, the
    /// voice rows, the model pickers, the Engine and Decider rows), or an open left something in place that must not
    /// outlive it (`close_rebuilds`). A change of values only leaves it clean: every open syncs (`open_work`). Bug note
    /// 2026-12-14T17-41-33: routine updates and every close marked it, and opens rebuilt 56 rows in 500 ms.
    menu_stale: bool,
    /// The device and update lists the menu was last built with (`menu::ListShape`): an open that finds them changed
    /// builds it again (`State::needs_rebuild`).
    built_shape: Option<menu::ListShape>,
    /// `menuNeedsUpdate:` did this open's work; `menuWillOpen:` syncs when it could not take the state.
    open_prepared: bool,
    /// Add Model's search filtered a provider's rows in this open: the filter does not outlive it.
    menu_filtered: bool,
    /// Background Tasks ▸ Model's submenu, laid again in place when its model set changes while the menu is open.
    background_menu: Option<Retained<NSMenu>>,
    /// The Agent submenu's radio buttons, in `Harness::ALL` order (kept in sync while the menu tracks).
    /// Microphone submenu controls: (button, is an extra-mic switch, device UID); a button's tag indexes this list.
    microphone_buttons: Vec<(Retained<NSButton>, bool, String)>,
    microphones: Microphones,
    /// App Audio submenu checkboxes: (button, app key); a button's tag indexes this list.
    app_buttons: Vec<(Retained<NSButton>, String)>,
    app_audio: AppAudio,
    /// Seeing ▸ Recording radio buttons: (button, its choice); a button's tag indexes this list.
    screen_buttons: Vec<(Retained<NSButton>, menu::ScreenChoice)>,
    /// The switch tiles, in `Tile::ALL` order.
    tile_views: Vec<Retained<controls::TileView>>,
    /// The last engine update (or the asked-for state after a tile click, until the app answers).
    engine: EngineStatus,
    /// The engine section's row (titled with the running model), its picker's radio buttons (button, model id; a
    /// button's tag indexes this list) and its fact lines, in `EngineStatus::facts` order.
    engine_item: Option<Retained<NSMenuItem>>,
    engine_buttons: Vec<(Retained<NSButton>, String)>,
    engine_facts: Vec<(Retained<NSMenuItem>, Retained<controls::LabelRow>)>,
    /// Inference Engine ▸ Thinking (the local model's level).
    engine_thinking: Option<Retained<objc2_app_kit::NSSegmentedControl>>,
    /// The Engine section's live rows (`engine_section`).
    pub(crate) engine_rows: engine_section::Rows,
    /// Decider ▸ the app's status (`UiUpdate::Decider`), the precision clicked and waiting for Confirm (dropped when the
    /// menu closes), and the section's rows.
    pub(crate) decider: crate::model::DeciderStatus,
    pub(crate) decider_pending: Option<String>,
    pub(crate) decider_rows: decider_section::Rows,
    /// Engine packages v1 (`UiUpdate::EnginePackages`): per-capability choice rows and submenu item.
    pub(crate) engine_packages: crate::model::EnginePackagesState,
    pub(crate) engine_packages_item: Option<Retained<NSMenuItem>>,
    pub(crate) engine_choice_tokens: std::collections::HashMap<isize, engine_packages::ChoiceToken>,
    pub(crate) engine_choice_gen: u64,
    pub(crate) next_engine_choice_tag: isize,
    /// Each foldable section's header and the rows it shows or hides (`menu::apply_sections`).
    pub(crate) sections: std::collections::BTreeMap<MenuSection, (Retained<controls::CheckRow>, Vec<Retained<NSMenuItem>>)>,
    /// The line under the tiles (hidden while there is nothing to say) and the Agent section's session line.
    status_line: Option<(Retained<NSMenuItem>, Retained<controls::LabelRow>)>,
    session_item: Option<(Retained<NSMenuItem>, Retained<controls::LabelRow>)>,
    caffeinated_row: Option<Retained<controls::CheckRow>>,
    login_row: Option<Retained<controls::CheckRow>>,
    /// Speaking ▸ Wake Sound (speech-policy, night 3).
    wake_sound_row: Option<Retained<controls::CheckRow>>,
    /// Background Tasks' toggles, one per job.
    background_task_rows: Vec<(crate::model::BackgroundTask, Retained<controls::CheckRow>)>,
    /// Their emergency-mode stand-in: the rows greyed under one warning triangle (`background_paused`).
    background_paused: Option<background_paused::Paused>,
    /// Who answers for the agent (`UiUpdate::AgentRelay`): the notch's emergency token and Background Tasks' pause.
    relay: crate::model::RelayIndicator,
    live_relay: Option<(String, String, String)>,
    /// Agent ▸ Model ▸ Claude Code subscription's radio.
    relay_row: Option<Retained<objc2_app_kit::NSButton>>,
    /// Agent ▸ Model's pending choice: clicked, not confirmed yet (`model_choice`). Dropped when the menu closes.
    pending_choice: Option<model_choice::Choice>,
    /// The Claude models the relay can run (`UiUpdate::RelayModels`), its rows (radio, model id) under Claude Code subscription,
    /// and that row's disclosure with the rows it shows.
    relay_models: Vec<crate::model::RelayModel>,
    /// The harness instances T3 runs (`UiUpdate::T3Instances`): Background Tasks ▸ Model's T3 providers.
    t3_instances: Vec<crate::model::T3Instance>,
    relay_instances: Option<Vec<crate::model::T3Instance>>,
    /// Background tasks the fallback moved off their pick (`UiUpdate::BackgroundRoutes`): Background Tasks' sign.
    background_routes: Vec<(crate::model::BackgroundTask, String, String)>,
    relay_model_rows: Vec<(Retained<objc2_app_kit::NSButton>, String)>,
    /// The Claude accounts the relay can run on (`UiUpdate::RelayAccounts`) and their rows (radio, instance id;
    /// `None`: Automatic), under the models.
    relay_accounts: Vec<crate::model::RelayAccount>,
    relay_account_rows: Vec<(Retained<objc2_app_kit::NSButton>, Option<String>)>,
    relay_detail: (Option<Retained<objc2_app_kit::NSButton>>, Vec<Retained<NSMenuItem>>),
    /// The glowing Confirm row under the pending choice.
    confirm_row: Option<(Retained<NSMenuItem>, Retained<model_choice::ConfirmView>)>,
    islands_shown_row: Option<Retained<controls::CheckRow>>,
    // ---- islands display (night 1107) ----
    /// Islands Display ▸ and the displays its rows name (a row's tag is the index).
    islands_display_item: Option<Retained<NSMenuItem>>,
    islands_display_names: Vec<String>,
    /// What its rows show now (the displays, the lock): refilled only when that changes.
    islands_display_shown: Option<(Vec<String>, Option<String>)>,
    /// The connected displays as last read (`islands_display::screen_names`): read once per build and again only after
    /// a display change (`menu::watch_displays_for_menu`), so the syncs of an open menu read no screens.
    displays_read: Option<Vec<String>>,
    // ---- end islands display ----
    /// Listening and Seeing as last told to the island (`sync_switches`), and whether the app has said how Listening is.
    switches_told: Option<(bool, bool)>,
    listen_known: bool,
    /// Shortcuts ▸ its items, for their checks (`menu::sync_shortcuts`).
    shortcut_items: Vec<(crate::shortcuts::Shortcut, Retained<NSMenuItem>)>,
    islands_on_streams_row: Option<Retained<controls::CheckRow>>,
    /// Camera ▸ Camera's switch row (camera and gaze, night 1120; its own menu since 20 Nov; personal edition only).
    camera_row: Option<Retained<controls::CheckRow>>,
    /// Camera ▸ the cameras' radio buttons: (button, camera id); a button's tag indexes this list (bug note
    /// 2026-11-20T13-35-29).
    camera_buttons: Vec<(Retained<NSButton>, String)>,
    cameras: crate::Cameras,
    /// Camera ▸ Show Gaze's row (bug note 2026-11-20T13-34-01).
    show_gaze_row: Option<Retained<controls::CheckRow>>,
    /// Camera ▸ Eye Tracking's row (22 Nov).
    eye_tracking_row: Option<Retained<controls::CheckRow>>,
    // ---- hands (n1122/gestures) ---- (Heimdall T3 only)
    #[cfg(feature = "t3native")]
    hand_bar_row: Option<Retained<controls::CheckRow>>,
    // ---- end hands ----
    /// Camera ▸ Calibrate Gaze…, Reset Gaze Calibration and the grey gaze line under them, synced while the menu is open
    /// (review 20 Nov, Neon 6).
    calibrate_gaze_item: Option<Retained<NSMenuItem>>,
    reset_gaze_item: Option<Retained<NSMenuItem>>,
    camera_caption_item: Option<Retained<NSMenuItem>>,
    /// Agent ▸ Control Apps (night1111 computer control).
    computer_control_row: Option<Retained<controls::CheckRow>>,
    // ---- night1130 accounts-routing ---- (`accounts_menu`)
    allowed_menu: Option<(Retained<NSMenuItem>, Retained<NSMenu>)>,
    allowed_account_rows: Vec<(Retained<objc2_app_kit::NSButton>, String)>,
    all_background_row: Option<Retained<controls::CheckRow>>,
    // ---- end night1130 accounts-routing ----
    speed_row: Option<Retained<controls::SpeedRow>>,
    /// The Speed row's note while its sample waits for Jarvis (`UiUpdate::VoiceSample`), kept across menu rebuilds.
    voice_sample_note: Option<String>,
    /// [speech] Speaking ▸ the voice (`UiUpdate::SpeechVoice`) and its rows (night 1022 menu).
    speech_voice: crate::speech_voice::SpeechVoiceState,
    speaking_rows: speaking_menu::Rows,
    /// Personalise ▸ (the mark grid and the name fields) while the menu is built.
    pub(crate) personalise_rows: personalise::Rows,
    /// Listening clicked, not yet confirmed by a `Listen` update: the tile shows the asked-for state meanwhile.
    listen_pending: Option<bool>,
    /// Render pass only: draw the menus in Aqua.
    render_light: bool,

    listen: ListenState,
    /// Clock time Heimdall was turned off, for the fact line.
    off_since: Option<String>,
    component_status: std::collections::BTreeMap<String, String>,
    // ---- t3native ----
    /// Another Heimdall edition listening on this Mac (`UiUpdate::OtherListener`): its name, for the status line.
    pub(crate) other_listener: Option<String>,
    sources: Vec<Source>,
    agent: AgentState,
    permissions: Vec<(Permission, PermissionState)>,
    speakers_list: Vec<KnownSpeaker>,
    settings_value: Settings,
    runtime_settings: RuntimeSettings,
    /// Inference Engine ▸ API Providers as the app last reported it (with the asked-for selection meanwhile).
    api: ApiProviders,
    api_rows: menu::ApiRows,
    /// API model rows whose details Toby opened; collapsed by default, kept for this run.
    api_expanded: std::collections::BTreeSet<(String, String)>,
    api_item: Option<Retained<NSMenuItem>>,
    key_panel: Option<provider_key::KeyPanel>,
    /// [menu lane] Each picker's Add Provider: Toby's open/closed choice this run, and the header with its rows.
    add_provider_choice: std::collections::BTreeMap<menu::Picker, bool>,
    /// The folded lists header presses sent that the app has not echoed yet, oldest first, with when each was sent.
    /// While one is unanswered the menu keeps its own list: an echo of an earlier press never folds or opens it again.
    sections_sent: std::collections::VecDeque<(std::time::Instant, Vec<MenuSection>)>,
    add_provider_rows: std::collections::BTreeMap<menu::Picker, (Retained<controls::CheckRow>, Vec<Retained<NSMenuItem>>)>,
    /// [providers] Offscreen only: Background Tasks ▸ Model ▸ Add Model… asked for Agent ▸ Model (the live app pops it up).
    pub(crate) agent_models_requested: bool,
    /// [menu lane] Background Tasks ▸ Model's radios and the section's caption.
    background_rows: background_picker::Rows,
    /// Background Tasks: a task's own Model row under its toggle and the picker it opens (Islands, 30 Oct 03:37).
    task_pickers: Vec<background_picker::TaskPicker>,
    /// ---- pub1204 picker ---- Agent and Model's rows (Heimdall T3, the relay-only public edition): the same picker as
    /// Background Tasks ▸ Model, `Scope::Agent`.
    agent_rows: background_picker::Rows,
    background_caption: Option<Retained<controls::LabelRow>>,

    agent_session: AgentSession,
    /// The live session's rows and run state, kept whether or not the window is open, so it opens on them.
    pub(crate) agent_view: crate::agent_view::AgentView,
    pub(crate) agent_window: Option<agent::AgentWindow>,
    /// Off in offscreen renders, which resize the window: its frame is not remembered.
    pub(crate) agent_autosave: bool,
    transcript: Option<transcript::TranscriptWindow>,
    setup: Option<setup::SetupWindow>,
    /// Setup's home and T3 Code states, kept so a wizard opened later starts on them.
    setup_home: HomeState,
    setup_t3: T3Setup,
    setup_choices: Vec<UiAction>,
    resume_t3: bool,
    setup_vella: VellaSetup,
    /// Setup ▸ Getting ready (`UiUpdate::ModelDownloads`).
    setup_downloads: ModelDownloads,
    /// Setup ▸ Arsenal (`UiUpdate::ArsenalSetup`).
    setup_arsenal: ArsenalSetup,
    /// The step last told to the app (`UiAction::SetupAt`).
    setup_reported: Option<SetupStep>,
    /// Setup ▸ Getting ready's readiness rows (`UiUpdate::SetupReadiness`).
    setup_readiness: SetupReadiness,
    /// Claude Code's tile was chosen while T3 Code was missing: it connects once its install lands.
    claude_waits_for_t3: bool,
    setup_harnesses: HarnessSetup,
    /// The updater's menu row, shown above Support the Developer (public edition; the app sends it).
    pub(crate) update_row: Option<UpdateRow>,
    speakers: Option<speakers::SpeakersWindow>,
    bug_notes: Vec<BugNote>,
    /// Renders only: the Memory row's reading, instead of this process's own tree (`crate::memory::current`).
    memory_demo: Option<crate::memory::MemoryReport>,
    /// The last reading of Heimdall's process tree (`crate::memory::current`, read off the main thread as the menu
    /// opens), the Memory row it fills, and whether a reading is under way (one at a time).
    memory_report: Option<crate::memory::MemoryReport>,
    memory_item: Option<Retained<NSMenuItem>>,
    memory_reading: bool,
    bug_window: Option<bugs::BugNotesWindow>,
    name_entry: speaker::NameEntry,
    setup_timer: Option<Retained<NSTimer>>,
    _activation_observer: Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// Runs `f` on the state now, or, if AppKit called back while the state is borrowed, on the next main-queue turn.
pub(crate) fn with_state(f: impl FnOnce(&mut State) + 'static) {
    let pending = STATE.with(|cell| match cell.try_borrow_mut() {
        Ok(mut guard) => {
            if let Some(state) = guard.as_mut() {
                f(state);
            }
            None
        }
        Err(_) => Some(f),
    });
    if let Some(f) = pending {
        let f = MainOnly(Box::new(f) as Box<dyn FnOnce(&mut State)>);
        DispatchQueue::main().exec_async(move || {
            let f = f;
            with_state(f.0)
        });
    }
}

/// Runs `f` on the state now; if AppKit called back while the state is borrowed, once more on the next main-queue turn,
/// then gives up. A delayed menu callback must not keep re-queuing itself while the menu tracks.
fn with_state_retry_once(f: impl FnOnce(&mut State) + 'static) {
    let pending = STATE.with(|cell| match cell.try_borrow_mut() {
        Ok(mut guard) => {
            if let Some(state) = guard.as_mut() {
                f(state);
            }
            None
        }
        Err(_) => Some(f),
    });
    if let Some(f) = pending {
        let f = MainOnly(Box::new(f) as Box<dyn FnOnce(&mut State)>);
        DispatchQueue::main().exec_async(move || {
            let f = f;
            with_state_now(f.0);
        });
    }
}

/// A press on a precision row's controls (`State::precision`).
#[derive(Clone, Copy, Debug)]
pub(crate) enum Press { Download, Stop, Trash, Delete }

/// Runs `f` on the state on the next main-queue turn: a model row's click re-lays the rows it sits among, so the
/// clicked control is never taken out of its menu while AppKit is still handling its event (review 28 Oct).
pub(crate) fn with_state_after_event(f: impl FnOnce(&mut State) + 'static) {
    let f = MainOnly(Box::new(f) as Box<dyn FnOnce(&mut State)>);
    DispatchQueue::main().exec_async(move || {
        let f = f;
        with_state(f.0)
    });
}

/// Runs `f` on the state now and returns its result; `None` if the state is borrowed (an AppKit re-entry).
pub(crate) fn with_state_now<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|cell| cell.try_borrow_mut().ok().and_then(|mut guard| guard.as_mut().map(f)))
}

thread_local! {
    /// Updater alerts waiting for their timer (main thread only).
    static PENDING_ALERTS: std::cell::RefCell<std::collections::VecDeque<UpdateAlert>> = const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
    /// The updater alert on screen (non-modal) and whether its first button installs.
    static OPEN_ALERT: std::cell::RefCell<Option<(Retained<objc2_app_kit::NSAlert>, bool)>> = const { std::cell::RefCell::new(None) };
    /// Local custom engine executable approval prompts waiting for their timer (main thread only).
    static PENDING_ENGINE_APPROVALS: std::cell::RefCell<std::collections::VecDeque<engine_packages::ApprovalPrompt>> = const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
    /// The non-modal engine executable approval alert on screen and the prompt it approves.
    static OPEN_ENGINE_APPROVAL: std::cell::RefCell<Option<(Retained<objc2_app_kit::NSAlert>, engine_packages::ApprovalPrompt)>> = const { std::cell::RefCell::new(None) };
    /// Background `UiUpdate::ShowSetupUpdate` deferred while a game was frontmost.
    static PENDING_SETUP_UPDATE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a queued updater alert may steal focus and open now (bug note 2026-12-13T21-59-57).
fn should_show_update_alert(allow_front: bool, open: bool, pending: bool) -> bool {
    allow_front && !open && pending
}

/// Whether a background `UiUpdate::ShowSetupUpdate` may open and activate Setup now.
fn should_open_setup_update(allow_front: bool) -> bool {
    allow_front
}

/// Quits now. Updater alerts are non-modal (`showUpdateAlert:`); should any modal session be open, it is aborted
/// first and the quit retried on the next main-queue turn, so nothing on screen blocks Quit (VM finding P-01).
fn terminate(mtm: MainThreadMarker) {
    let app = NSApplication::sharedApplication(mtm);
    if app.modalWindow().is_some() {
        app.abortModal();
        DispatchQueue::main().exec_async(|| {
            if let Some(mtm) = MainThreadMarker::new() { terminate(mtm) }
        });
        return;
    }
    session::stop();
    TERMINATING.set(true);
    // A quit from outside (an Apple Event, a logout) waits on `TerminateLater`: answer it; else end now.
    if QUIT_ASKED.get() { app.replyToApplicationShouldTerminate(true) } else { app.terminate(None) }
}

thread_local! {
    /// The drained Quit is ending the app (`terminate`): AppKit's own terminate may go through now.
    static TERMINATING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// A quit asked from outside the menu is waiting on the drain (`applicationShouldTerminate:`).
    static QUIT_ASKED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// What AppKit's terminate request gets (`applicationShouldTerminate:`), and whether the menu's Quit starts now.
/// macOS 27.2 moved menu-bar items into MenuBarAgent, so the install could no longer click Heimdall's Quit through
/// System Events (5 Dec 19:24, Toby: "figure out how to do it yourself"): a plain quit event (`tell application id …
/// to quit`, a logout) now runs that same Quit, with the drain, and AppKit ends the app only once it answers.
fn should_terminate(terminating: bool, asked: bool) -> (NSApplicationTerminateReply, bool) {
    if terminating { (NSApplicationTerminateReply::TerminateNow, false) } else { (NSApplicationTerminateReply::TerminateLater, !asked) }
}

/// Moves main-thread-only values into a main-queue block. Only ever sent from the main thread to the main queue.
pub(crate) struct MainOnly<T>(pub T);
unsafe impl<T> Send for MainOnly<T> {}

pub(crate) fn post(update: UiUpdate) {
    if !updates().lock().unwrap().push(update) { return; }
    DispatchQueue::main().exec_async(|| {
        let pending = updates().lock().unwrap().drain();
        with_state(move |s| { for update in pending { s.apply(update); } });
    });
}

fn updates() -> &'static Mutex<crate::updates::UpdateQueue> {
    static UPDATES: OnceLock<Mutex<crate::updates::UpdateQueue>> = OnceLock::new();
    UPDATES.get_or_init(Default::default)
}

/// The island family follows Toby across Spaces: whatever is showing (the pill, the question card, a speaker prompt)
/// is ordered in again on the Space he moves to. Event-driven: nothing runs between Space changes. The observer lives
/// as long as the app.
pub(crate) fn watch_spaces() {
    let on_space = block2::RcBlock::new(|_: std::ptr::NonNull<objc2_foundation::NSNotification>| {
        DispatchQueue::main().exec_async(|| {
            island::space_changed();
            with_state(|s| s.name_entry.space_changed());
        });
    });
    let center = objc2_app_kit::NSWorkspace::sharedWorkspace().notificationCenter();
    let observer = unsafe {
        center.addObserverForName_object_queue_usingBlock(Some(objc2_app_kit::NSWorkspaceActiveSpaceDidChangeNotification), None, None, &on_space)
    };
    std::mem::forget(observer);
}

pub(crate) fn run(options: Options, on_action: Box<dyn Fn(UiAction)>) -> ! {
    let mtm = MainThreadMarker::new().expect("ui::run must be called on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    // Vella: NSApp.appearance = darkAqua.
    let dark = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua });
    app.setAppearance(dark.as_deref());

    // Every submenu opens to the left.
    submenus_left::install();
    menu_motion::install();
    menu_group::install();
    let controller = Controller::new(mtm);
    // A lab instance leaves the menu bar to Toby's own Heimdall.
    let lab = options.lab;
    let status_item = (!lab).then(|| NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength));
    let menu = NSMenu::new(mtm);
    menu.setAutoenablesItems(false);
    menu.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
    // A lab instance too: its quit event drains like Toby's (`should_terminate`). The state keeps the controller.
    app.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
    if let Some(item) = &status_item {
        if let Some(button) = item.button(mtm) { submenus_left::bind_status(&menu, &button); }
        item.setMenu(Some(&menu));
    }

    let render_dir = options.render_dir.clone();
    #[cfg(feature = "lab")]
    let checks_only = options.render_checks_only;
    let center = objc2_app_kit::NSWorkspace::sharedWorkspace().notificationCenter();
    let callback = block2::RcBlock::new(|note: std::ptr::NonNull<objc2_foundation::NSNotification>| {
        // Which app became active, for Setup's refocus after a permission prompt.
        let app = unsafe { note.as_ref() }.userInfo().and_then(|info| info.objectForKey(unsafe { objc2_app_kit::NSWorkspaceApplicationKey }))
            .and_then(|a| a.downcast::<objc2_app_kit::NSRunningApplication>().ok());
        let own = app.as_ref().is_some_and(|a| a.processIdentifier() == std::process::id() as i32);
        let bundle = app.and_then(|a| a.bundleIdentifier()).map(|b| b.to_string());
        DispatchQueue::main().exec_async(move || with_state(move |s| {
            if !s.options.fake_permissions { s.poll_permissions(); }
            if s.options.render_dir.is_none() {
                if let Some(w) = s.setup.as_mut() { w.app_activated(bundle, own); }
                s.drain_deferred_for_focus();
            }
        }));
    });
    let observer = unsafe { center.addObserverForName_object_queue_usingBlock(
        Some(objc2_app_kit::NSWorkspaceDidActivateApplicationNotification), None, None, &callback) };
    watch_spaces();
    // The island's windows join a SkyLight overlay space when ordered in; it follows display changes and goes at quit.
    overlay_space::watch();
    // One callback, shared with the island's reports and drawing mode's Send.
    let on_action: std::rc::Rc<dyn Fn(UiAction)> = std::rc::Rc::from(on_action);
    let action = on_action.clone();
    let on_action_for_drawing = on_action.clone();
    let profile = options.system_profile.clone();
    let mut state = State::new(mtm, controller, options, Box::new(move |a| action(a)), status_item, menu, Some(observer));
    if !state.options.fake_permissions {
        for (p,s) in permissions::status() { state.set_permission(p,s); }
        state.set_permission(Permission::SystemAudio, permissions::system_audio());
    }
    state.name_entry.hidden = state.options.render_dir.is_some();
    state.update_status_button();
    state.rebuild_menu();
    // The Memory row's first reading, off the main thread: the first open finds it (`read_memory`).
    state.read_memory();
    STATE.with(|cell| *cell.borrow_mut() = Some(state));
    // The island (one object: lines, the turn, the voice, questions, notes, the reader, drawing mode's keys and
    // light, pointing, health) exists from launch, its windows ordered out, so the screen capture filters can
    // exclude them. Its actions reach the app through `on_action`; a problem's fix button opens Settings or the
    // menu here first.
    island::install(mtm);
    // The drop target at the notch: ordered out until a drag starts anywhere (not in renders; a lab instance leaves
    // drags to Toby's own Heimdall).
    drop_target::install(mtm, render_dir.is_none() && !lab);
    if lab {
        lab::shareable();
    }
    island::set_sink(Box::new(move |a| on_action(a)));
    island::set_health_handler(Box::new(|key, control| {
        with_state(move |s| s.health_clicked(key, control));
    }));
    // Drawing mode and pointing: windows ordered out from launch (the capture filters exclude them), pictures
    // rendered ahead, the system profile read (measured on a build's first launch).
    let sent = on_action_for_drawing.clone();
    draw::install(profile.as_deref(), std::rc::Rc::new(move |shot| sent(UiAction::DrawingSent(shot))), mtm);
    // Camera ▸ Show Gaze's marker: ordered out from launch, so the capture filters exclude it (personal edition).
    #[cfg(not(feature = "public"))]
    gaze_marker::install(mtm);
    // The hands' target ring: the same, ordered out from launch.
    #[cfg(not(feature = "public"))]
    hand_target::install(mtm);
    // Camera ▸ Calibrate Gaze…'s overlay: the same, ordered out from launch; its Esc stops the run (saved) through the app.
    #[cfg(not(feature = "public"))]
    {
        let sent = on_action_for_drawing.clone();
        gaze_calibration::install(std::rc::Rc::new(move || sent(UiAction::StopGazeCalibration)), mtm);
    }
    // ⌃⌘. ⌃⌘/ ⌃⌘M ⌃⌘,, Toby's own Heimdall's: never in offscreen renders or a lab instance.
    if render_dir.is_none() && !lab {
        shortcuts::install(mtm);
    }

    #[cfg(feature = "lab")]
    if let Some(dir) = render_dir {
        render::start(dir, checks_only);
    }
    app.run();
    std::process::exit(0)
}

impl State {
    /// Everything at its launch value: the app's updates fill it in.
    pub(crate) fn new(
        mtm: MainThreadMarker,
        controller: Retained<Controller>,
        options: Options,
        on_action: Box<dyn Fn(UiAction)>,
        status_item: Option<Retained<NSStatusItem>>,
        menu: Retained<NSMenu>,
        _activation_observer: Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
    ) -> Self {
        State {
            mtm,
            controller,
            options,
            on_action,
            status_item,
            status_shown: RefCell::new(None),
            menu,
            menu_open: false,
            menu_stale: false,
            built_shape: None,
            open_prepared: false,
            menu_filtered: false,
            background_menu: None,
            microphone_buttons: Vec::new(),
            microphones: Microphones::default(),
            app_buttons: Vec::new(),
            app_audio: AppAudio::default(),
            screen_buttons: Vec::new(),
            tile_views: Vec::new(),
            engine: EngineStatus::default(),
            engine_item: None,
            engine_buttons: Vec::new(),
            engine_facts: Vec::new(),
            engine_thinking: None,
            engine_rows: Default::default(),
            decider: Default::default(),
            decider_pending: None,
            decider_rows: Default::default(),
            engine_packages: Default::default(),
            engine_packages_item: None,
            engine_choice_tokens: Default::default(),
            engine_choice_gen: 0,
            next_engine_choice_tag: 0,
            sections: Default::default(),
            status_line: None,
            session_item: None,
            caffeinated_row: None,
            login_row: None,
            wake_sound_row: None,
            background_task_rows: Vec::new(),
            background_paused: None,
            relay: crate::model::RelayIndicator::Off,
            live_relay: None,
            relay_row: None,
            pending_choice: None,
            relay_models: Vec::new(),
            t3_instances: Vec::new(),
            relay_instances: None,
            background_routes: Vec::new(),
            relay_model_rows: Vec::new(),
            relay_accounts: Vec::new(),
            relay_account_rows: Vec::new(),
            relay_detail: (None, Vec::new()),
            confirm_row: None,
            islands_shown_row: None,
            islands_display_item: None,
            islands_display_names: vec![],
            islands_display_shown: None,
            displays_read: None,
            switches_told: None,
            listen_known: false,
            shortcut_items: Vec::new(),
            islands_on_streams_row: None,
            camera_row: None,
            camera_buttons: Vec::new(),
            cameras: crate::Cameras::default(),
            show_gaze_row: None,
            eye_tracking_row: None,
            #[cfg(feature = "t3native")]
            hand_bar_row: None,
            calibrate_gaze_item: None,
            reset_gaze_item: None,
            camera_caption_item: None,
            computer_control_row: None, // night1111 computer control
            allowed_menu: None, allowed_account_rows: Vec::new(), all_background_row: None, // night1130 accounts-routing
            speed_row: None,
            voice_sample_note: None,
            speech_voice: Default::default(),
            speaking_rows: Default::default(),
            personalise_rows: Default::default(),
            listen_pending: None,
            render_light: false,
            listen: ListenState::Listening,
            off_since: None,
            component_status: Default::default(),
            other_listener: None,
            sources: Vec::new(),
            agent: AgentState { harness: Harness::Pi, session: SessionState::Starting },
            permissions: Permission::ALL.iter().map(|p| (*p, PermissionState::NotDetermined)).collect(),
            speakers_list: Vec::new(),
            settings_value: Settings::default(),
            runtime_settings: RuntimeSettings::default(),
            api: ApiProviders::default(),
            api_rows: Default::default(),
            api_expanded: Default::default(),
            add_provider_choice: Default::default(),
            sections_sent: Default::default(),
            add_provider_rows: Default::default(),
            agent_models_requested: false,
            background_rows: Default::default(),
            task_pickers: Vec::new(),
            agent_rows: Default::default(),
            background_caption: None,
            api_item: None,
            key_panel: None,
            agent_session: AgentSession { harness: Harness::Pi, model: None, session_id: None, agent_on: false, can_open: false },
            agent_view: Default::default(),
            agent_window: None,
            agent_autosave: true,
            transcript: None,
            setup: None,
            setup_home: HomeState::default(),
            setup_t3: T3Setup::default(),
            setup_choices: vec![],
            resume_t3: false,
            setup_vella: VellaSetup::default(),
            setup_downloads: ModelDownloads::default(),
            setup_arsenal: ArsenalSetup::default(),
            setup_reported: None,
            setup_readiness: SetupReadiness::default(),
            claude_waits_for_t3: false,
            setup_harnesses: HarnessSetup::default(),
            update_row: None,
            speakers: None,
            bug_notes: Vec::new(),
            memory_demo: None,
            memory_report: None,
            memory_item: None,
            memory_reading: false,
            bug_window: None,
            name_entry: speaker::NameEntry::default(),
            setup_timer: None,
            _activation_observer,
        }
    }

    pub(crate) fn emit(&self, action: UiAction) {
        (self.on_action)(action);
    }

    /// The menu's Quit: the app shuts down and answers with Terminate.
    fn quit(&self) {
        self.emit(UiAction::Quit);
        // A real client must drain audio and durable deliveries before Terminate.
        // Keep the fallback only for the looks-only demo, which has no components.
        // In the common modes: a quit event's `TerminateLater` runs the loop in the modal-panel mode, where a default-mode
        // timer never fires (review of 44004a96: a lab or replay instance hung on a quit event).
        if self.options.fake_permissions { unsafe {
            let timer = NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
                2.0, &self.controller, sel!(quitFallback:), None, false,
            );
            objc2_foundation::NSRunLoop::mainRunLoop().addTimer_forMode(&timer, objc2_foundation::NSRunLoopCommonModes);
        }}
    }

    /// Replays updater alerts and background Setup update prompts that waited while a game was frontmost.
    fn drain_deferred_for_focus(&mut self) {
        if !self.live() {
            return;
        }
        let pending = PENDING_ALERTS.with(|q| !q.borrow().is_empty());
        let engine = PENDING_ENGINE_APPROVALS.with(|q| !q.borrow().is_empty());
        if !pending && !engine && !PENDING_SETUP_UPDATE.get() { return; }
        let allow = island::field::frontmost_allows_focus();
        if should_show_update_alert(allow, OPEN_ENGINE_APPROVAL.with(|a| a.borrow().is_some()), engine) {
            unsafe {
                NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                    0.0, &self.controller, sel!(showEngineApproval:), None, false,
                );
            }
        }
        if should_open_setup_update(allow) && PENDING_SETUP_UPDATE.with(|p| p.get()) {
            self.show_setup_update();
        }
        let open = OPEN_ALERT.with(|a| a.borrow().is_some());
        if should_show_update_alert(allow, open, pending) {
            unsafe {
                NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                    0.0, &self.controller, sel!(showUpdateAlert:), None, false,
                );
            }
        }
    }

    fn show_setup_update(&mut self) {
        if self.live() && !should_open_setup_update(island::field::frontmost_allows_focus()) {
            PENDING_SETUP_UPDATE.with(|p| p.set(true));
            return;
        }
        PENDING_SETUP_UPDATE.with(|p| p.set(false));
        self.show_setup_at(Some(SetupStep::T3));
        if let Some(w) = self.setup.as_mut() { w.set_update_only(true); }
        self.sync_setup();
        self.report_setup_step();
    }

    /// An updater notice as a native alert, shown non-modally from a run-loop timer (`showUpdateAlert:`), so the menu
    /// and Quit keep working while it is up (VM finding P-01, 28 Oct). An offer's Update installs.
    fn update_alert(&self, alert: UpdateAlert) {
        if !self.live() { return; }
        PENDING_ALERTS.with(|q| q.borrow_mut().push_back(alert));
        unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                0.0, &self.controller, sel!(showUpdateAlert:), None, false,
            );
        }
    }

    /// Local explicit code-trust approval for an unapproved custom engine executable (non-modal, so Quit never blocks).
    fn engine_approval_alert(&self, prompt: engine_packages::ApprovalPrompt) {
        if !self.live() { return; }
        // One alert per exact content: a second click on the same row while its alert waits or shows adds nothing.
        let same = |p: &engine_packages::ApprovalPrompt| p.capability == prompt.capability && p.option_id == prompt.option_id && p.pin == prompt.pin;
        if OPEN_ENGINE_APPROVAL.with(|a| a.borrow().as_ref().is_some_and(|(_, p)| same(p))) { return; }
        let queued = PENDING_ENGINE_APPROVALS.with(|q| {
            let mut q = q.borrow_mut();
            if q.iter().any(same) { return false; }
            q.push_back(prompt.clone());
            true
        });
        if !queued { return; }
        unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                0.0, &self.controller, sel!(showEngineApproval:), None, false,
            );
        }
    }

    /// Engine Packages ▸ a capability's choice row clicked: resolves monotonic token against current generation
    /// so stale indices after a rescan are ignored; unapproved custom executables ask for explicit local approval first.
    pub(crate) fn choose_engine_option(&mut self, tag: isize) {
        match engine_packages::resolve_token_click(
            &self.engine_packages,
            &self.engine_choice_tokens,
            self.engine_choice_gen,
            tag,
        ) {
            engine_packages::ChoiceClick::Ignore => {}
            engine_packages::ChoiceClick::Switch(action) => self.emit(action),
            engine_packages::ChoiceClick::Approve(prompt) => self.engine_approval_alert(prompt),
        }
    }

    fn apply(&mut self, update: UiUpdate) {
        // Setup shows the providers' sign-in, the engine, the identity and the voice: it follows them after each.
        let setup_follows = matches!(update, UiUpdate::EnginePackages(_) | UiUpdate::ApiProviders(_) | UiUpdate::Engine { .. } | UiUpdate::Settings(_) | UiUpdate::Identity(_) | UiUpdate::SpeechVoice(_) | UiUpdate::RuntimeSettings(_));
        let reshapes = reshapes_closed_menu(&update);
        self.apply_update(update);
        if setup_follows { self.sync_setup(); }
        // Opens that find the menu clean only sync it: what changes its rows without `refresh_menu` marks it.
        if reshapes && !self.menu_open && !menu_on_screen(self.mtm) {
            self.menu_stale = true;
            if self.live() { prebuild_after_close(); }
        }
    }

    /// Setup's copies of what the menu knows: each provider tile's state, the identity, the voice.
    fn sync_setup(&mut self) {
        let Some(w) = self.setup.as_mut() else { return };
        let api = model_choice::drawn(&self.api, &self.settings_value, None);
        w.set_providers(ProviderChoice::ALL.iter().map(|c| (*c, setup::provider_status(*c, &api, &self.engine))).collect());
        let identity = crate::identity::current();
        if w.identity != identity { w.set_identity(&identity); }
        w.set_voice_packages(&self.engine_packages);
        if w.voice != self.speech_voice { w.set_voice(&self.speech_voice); }
        w.set_setup_requested(self.runtime_settings.setup_requested);
    }

    fn apply_update(&mut self, update: UiUpdate) {
        match update {
            UiUpdate::Engine { state, model_id, model_label, models, port, context_limit, cache_used_bytes, cache_limit_bytes, memory_limit_bytes } => {
                let engine = EngineStatus { state, model_id, model_label, models, port, context_limit, cache_used_bytes, cache_limit_bytes, memory_limit_bytes };
                if self.engine == engine { return; }
                // The engine running or stopping moves it between Add Provider and Providers in Agent ▸ Model (when it is
                // not added): that picker is laid again whole. The Engine section lays its rows again when a precision
                // arrived, left, or started or ended a download (`engine_section::relay`); anything else syncs in place.
                let in_use = |e: &EngineStatus| provider_rows::engine_in_use(&model_choice::drawn(&self.api, &self.settings_value, None), e);
                let moved = in_use(&self.engine) != in_use(&engine);
                // This Mac's row shows the loaded model's context stops and thinking: another model (or its window
                // reported) lays those rows again.
                let held = |e: &EngineStatus| (menu::loaded_label(e), e.model_id.clone(), e.context_limit);
                let rows = held(&self.engine) != held(&engine);
                self.engine = engine;
                if !self.menu_open && !menu_on_screen(self.mtm) {
                    // Shut: only a change that lays rows again (the picker moved, This Mac's rows, the Engine section's
                    // shape) waits for a rebuild; state, progress and cache figures follow in the open's sync.
                    if engine_relays(moved, rows, self.engine_rows.shape.as_ref(), &self.engine, &self.api_expanded) { self.menu_stale = true; }
                    return;
                }
                engine_section::relay(self);
                if moved { menu::relay_whole_agent_models(self); } else if rows { menu::relay_live_agent_models(self); }
                menu::sync_tracking(self);
            }
            UiUpdate::AgentWindow(update) => self.apply_agent_window(update),
            UiUpdate::AgentNotice(notice) => {
                // The full text stays in the Agent window; a question or Connect T3 takes the island's card; a
                // plain line is the island's own (icon, words, pull-down).
                let change = self.agent_view.notice(&notice, now_ms());
                if let Some(w) = &mut self.agent_window { w.apply(&change, &self.agent_view); }
                island::notice(notice);
            }
            UiUpdate::ClearAgentNotices => island::apply(Event::ClearNotices),
            UiUpdate::DismissAgentNotice(id) => island::apply(Event::NoticeClear(id)),
            UiUpdate::CloseQuestion { id, answer } => island::apply(Event::CloseQuestion { id, answer }),
            UiUpdate::AskSet { id, answer } => island::apply(Event::AskSet { id, answer }),
            UiUpdate::AgentSent => island::apply(Event::Sent),
            // The notch's emergency token and the menu's Background Tasks pause (docs/claude-relay.md).
            UiUpdate::LiveRelay(live) => {
                if self.live_relay == live { return; }
                self.live_relay = live;
                self.refresh_menu();
            }
            UiUpdate::AgentRelay(relay) => {
                if self.relay == relay { return; }
                let was = self.relay.emergency();
                self.relay = relay;
                if was != self.relay.emergency() { island::apply(Event::Emergency(self.relay.emergency())); }
                self.refresh_menu();
            }
            UiUpdate::RelayModels(models) => {
                if self.relay_models == models { return; }
                self.relay_models = models;
                self.rebuild_agent_models();
            }
            UiUpdate::RelayInstances(instances) => {
                if self.relay_instances.as_ref() == Some(&instances) { return; }
                self.relay_instances = Some(instances);
                self.refresh_menu();
            }
            UiUpdate::T3Instances(instances) => {
                if self.t3_instances == instances { return; }
                self.t3_instances = instances;
                // Background Tasks ▸ Model lists them: an open picker lays its rows again in place.
                self.refresh_menu();
            }
            UiUpdate::BackgroundRoutes(routes) => {
                if self.background_routes == routes { return; }
                self.background_routes = routes;
                self.refresh_menu();
            }
            UiUpdate::RelayAccounts(accounts) => {
                if self.relay_accounts == accounts { return; }
                self.relay_accounts = accounts;
                accounts_menu::relay(self); // night1130 accounts-routing
                self.rebuild_agent_models();
            }
            UiUpdate::IslandHold(ms) => island::apply(Event::Hold(ms.map_or(f64::INFINITY, |ms| f64::from(ms) / 1000.))),
            // `false` is the audio actually ending (the speaking look ends with it).
            UiUpdate::HeimdallSpeaking(on) => island::apply(Event::Speaking(on)),
            UiUpdate::HeimdallSpeechCut => island::apply(Event::SpeechCut),
            UiUpdate::SpokenText(text) => island::apply(Event::SpokenText(text)),
            UiUpdate::SpokenByPersona(on) => island::apply(Event::SpokenByPersona(on)),
            UiUpdate::PublishedReply(text,id) => island::apply(Event::PublishedReply(text,id)),
            UiUpdate::LastReply(text) => island::apply(Event::LastReply(text)),
            UiUpdate::WithdrawReply(text) => island::apply(Event::WithdrawReply(text)),
            UiUpdate::Chat(history) => island::apply(Event::Chat(history)),
            UiUpdate::Persona(view) => island::apply(Event::Persona(view)),
            UiUpdate::FloatingNudge { question } => island::apply(Event::Nudge { question }),
            UiUpdate::Vella { on, keys } => island::apply(Event::Vella { on, keys }),
            // ---- hands (n1122/gestures) ----
            UiUpdate::HandBar(bar) => island::apply(Event::HandBar(bar)),
            UiUpdate::HandAction(action) => island::apply(Event::HandAction(action)),
            #[cfg(not(feature = "public"))]
            UiUpdate::HandTarget(target) => hand_target::apply(target, self.mtm),
            #[cfg(feature = "public")]
            UiUpdate::HandTarget(_) => {}
            // ---- end hands ----
            UiUpdate::SpeechLevel(level) => island::apply(Event::SpeechLevel(level as f32 / 1000.)),
            UiUpdate::VoiceSample(note) => {
                if let Some(row) = &self.speed_row { row.set_note(note.as_deref()); }
                self.voice_sample_note = note;
            }
            // [speech] night 1022 menu.
            UiUpdate::SpeechVoice(voice) => {
                if self.speech_voice == voice { return; }
                self.speech_voice = voice;
                speaking_menu::sync(self);
                // A folded Personalisation header names the voice.
                menu::apply_sections(self);
            }
            UiUpdate::Decider(decider) => {
                if self.decider == decider { return; }
                // Another set of precisions (a new update's) lays the menu again; anything else syncs in place.
                let keys: Vec<String> = decider.options.iter().map(|o| o.key.clone()).collect();
                let relaid = keys != self.decider_rows.keys;
                // A pick waiting for Confirm that is now what runs, or no longer a pick, goes.
                if let Some(p) = self.decider_pending.clone() {
                    if decider_section::click(&decider, &p).is_none() { self.decider_pending = None; }
                }
                if let Some(w) = self.setup.as_mut() { w.set_decider(&decider); }
                self.decider = decider;
                if relaid { self.menu_stale = true; if !self.menu_open { return; } }
                self.refresh_decider();
            }
            UiUpdate::Identity(identity) => {
                if crate::identity::current() == identity { return; }
                crate::identity::set(identity);
                self.update_status_button();
                self.refresh_menu();
            }
            UiUpdate::Listen(listen) => {
                if self.listen_pending.take().is_some() { self.refresh_menu(); }
                self.listen_known = true;
                if self.listen == listen { self.sync_switches(None); return; }
                self.off_since = (listen == ListenState::Paused).then(clock_now);
                if listen != ListenState::Listening { island::apply(Event::ListeningOff); }
                self.listen = listen;
                self.sync_switches(None);
                self.update_status_button();
                self.refresh_menu();
            }
            UiUpdate::ComponentStatus { component, message } => {
                if self.component_status.get(&component) == message.as_ref() { return; }
                if let Some(message) = message { self.component_status.insert(component, message); }
                else { self.component_status.remove(&component); }
                self.refresh_menu();
            }
            // ---- t3native ----
            UiUpdate::OtherListener(name) => {
                if self.other_listener == name { return; }
                self.other_listener = name;
                self.refresh_menu();
            }
            UiUpdate::Sources(sources) => {
                if self.sources == sources { return; }
                self.sources = sources;
                self.update_status_button();
                self.refresh_menu();
            }
            UiUpdate::Agent(agent) => {
                if self.agent == agent { return; }
                self.agent = agent;
                self.refresh_menu();
            }
            UiUpdate::TranscriptRuns {id,lines} => {self.transcript_window().upsert_runs(id,&lines);}
            UiUpdate::Transcript(line) => {
                let window = self.transcript_window();
                window.upsert(&line);
            }
            UiUpdate::VoiceNameEntry { code, quote } => {
                let (mtm, target) = (self.mtm, self.target());
                self.name_entry.show(code, &quote, &target, mtm);
            }
            UiUpdate::EnginePackages(packages) => {
                if self.engine_packages == packages { return; }
                let presence_changed = self.engine_packages.capabilities.is_empty() != packages.capabilities.is_empty();
                self.engine_packages = packages;
                // An open approval alert whose package changed, vanished or began switching closes: Allow could no
                // longer approve what it names.
                let stale = OPEN_ENGINE_APPROVAL.with(|a| a.borrow().as_ref().is_some_and(|(_, p)| !engine_packages::approval_is_live(&self.engine_packages, p)));
                if stale {
                    if let Some((panel, _)) = OPEN_ENGINE_APPROVAL.with(|a| a.borrow_mut().take()) {
                        panel.window().orderOut(None);
                        let keep = MainOnly(panel);
                        DispatchQueue::main().exec_async(move || drop(keep));
                    }
                    if PENDING_ENGINE_APPROVALS.with(|q| !q.borrow().is_empty()) {
                        unsafe {
                            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                                0.0, &self.controller, sel!(showEngineApproval:), None, false,
                            );
                        }
                    }
                }
                if presence_changed {
                    self.menu_stale = true;
                    if self.menu_open || menu_on_screen(self.mtm) {
                        self.rebuild_menu();
                    }
                } else if self.engine_packages_item.is_some() {
                    engine_packages::sync(self);
                }
            }
            UiUpdate::Speakers(list) => {
                // A call sends the same list on every diarization frame: rebuild only a change on screen (opening rebuilds).
                let visible = self.speakers.as_ref().is_some_and(|w| w.window.isVisible());
                let rebuild = speakers::rebuilds(&self.speakers_list, &list, visible);
                self.speakers_list = list;
                if let (true, Some(w)) = (rebuild, &mut self.speakers) {
                    w.show(&self.speakers_list, &self.controller, self.mtm);
                }
            }
            UiUpdate::Permissions(states) => {
                let mut changed = false;
                for (permission, state) in states {
                    changed |= self.set_permission(permission, state);
                }
                if changed { self.after_permissions_changed(); }
            }
            UiUpdate::Settings(mut settings) => {
                // At most one big section open (`menu::one_open`), whatever was saved.
                settings.collapsed = menu::one_open(&settings.collapsed);
                // A header press not yet answered: the menu's own list holds (an echo of an earlier press, or of
                // another setting saved meanwhile, carries the list from before it).
                settings.collapsed = menu::echoed_sections(&mut self.sections_sent, settings.collapsed, &self.settings_value.collapsed, std::time::Instant::now());
                if self.settings_value == settings { return; }
                streams::set(settings.islands_on_streams);
                island::lock_display(settings.islands_display.clone()); // Islands Display (night 1107)
                // The relay added or removed (or on or off) moves it between Add Provider and the picker: Agent ▸ Model is
                // laid again whole. A section opened elsewhere shows its rows again.
                let relay_moved = (self.settings_value.agent_relay, self.settings_value.relay_added) != (settings.agent_relay, settings.relay_added);
                let opened: Vec<MenuSection> = self.settings_value.collapsed.iter().filter(|s| !settings.collapsed.contains(s)).copied().collect();
                self.settings_value = settings;
                // Show Gaze off (here or by voice): the marker goes at once; tracking is unaffected.
                #[cfg(not(feature = "public"))]
                if !self.settings_value.show_gaze { gaze_marker::apply(false, None, self.mtm); }
                for section in opened { self.show_section_rows(section); }
                let open = self.menu_open || menu_on_screen(self.mtm);
                self.batched(|s| {
                    accounts_menu::sync(s); // night1130 accounts-routing
                    if open { menu::apply_sections(s); }
                });
                self.refresh_menu();
                if relay_moved { self.rebuild_whole_agent_models(); }
            }
            UiUpdate::ApiProviders(api) => {
                if self.api == api { return; }
                // A provider connected or disconnected moves between Providers and Add Provider: the open Agent ▸
                // Model is rebuilt whole (Disconnect keeps the menu open); any other change syncs its rows.
                let connected = |a: &crate::ApiProviders| a.providers.iter().map(|p| (p.id.clone(), p.auth == ProviderAuth::Missing)).collect::<Vec<_>>();
                let moved = connected(&self.api) != connected(&api);
                // A provider's Add Model list or status changed ("Loading models…" filled): an open menu refills those
                // submenus in place; a shut one is built again as it opens (`menu::ListShape` holds them).
                let lists = menu::provider_shape(&self.api) != menu::provider_shape(&api);
                self.api = api;
                if moved { self.rebuild_whole_agent_models(); } else {
                    if lists && (self.menu_open || menu_on_screen(self.mtm)) { menu::relay_provider_menus(self); }
                    self.refresh_menu();
                }
            }
            UiUpdate::ProviderLogin { provider, code, url } => {
                let Some(panel) = self.key_panel.as_mut().filter(|p| p.provider == provider && p.mode == provider_key::Mode::SignIn) else { return };
                panel.show_code(&code, &url);
                self.open_url(&url);
            }
            UiUpdate::ProviderConnected { provider, result } => {
                let Some(panel) = self.key_panel.as_mut().filter(|p| p.provider == provider) else { return };
                match result {
                    Ok(()) => panel.panel.close(),
                    Err(reason) => {
                        panel.set_busy(false);
                        panel.set_status(Some((&reason, true)));
                        // A spent code: the browser button restarts the sign-in instead of opening a dead link.
                        if panel.mode == provider_key::Mode::SignIn { panel.sign_in_failed(); }
                    }
                }
            }
            UiUpdate::RuntimeSettings(settings) => {
                if self.runtime_settings == settings { return; }
                // Setup finished elsewhere (`Heimdall setup --finish`): its window closes as Start closes it.
                let finished = settings.setup_done && !self.runtime_settings.setup_done;
                self.runtime_settings=settings; self.sync_switches(None); self.refresh_menu();
                if finished {
                    if let Some(w) = self.setup.as_mut().filter(|w| w.is_visible()) { w.close(); w.go_to(SetupStep::Permissions); }
                }
            },
            UiUpdate::Microphones(microphones) => {
                if let Some(w) = self.setup.as_mut() { w.set_microphones(&microphones); }
                if self.microphones == microphones { return; }
                self.microphones = microphones;
                self.refresh_menu();
            }
            // Camera ▸ the cameras and the grey gaze line (personal edition; bug note 2026-11-20T13-35-29).
            UiUpdate::Cameras(cameras) => {
                if self.cameras == cameras { return; }
                self.cameras = cameras;
                self.refresh_menu();
            }
            // The live gaze marker: drawn only while Show Gaze is on (bug note 2026-11-20T13-34-01).
            UiUpdate::GazeMark(_mark) => {
                #[cfg(not(feature = "public"))]
                gaze_marker::apply(self.settings_value.show_gaze && self.settings_value.eye_tracking, _mark, self.mtm);
            }
            // The guided calibration's dots; `None` takes the overlay down (bug note 2026-11-20T17-12-13).
            UiUpdate::GazeCalibration(_dot) => {
                #[cfg(not(feature = "public"))]
                gaze_calibration::apply(_dot, self.mtm);
            }
            // His live gaze on the calibration overlay (22 Nov): drawn only while it is up.
            UiUpdate::GazeCalibrationLook(_look) => {
                #[cfg(not(feature = "public"))]
                gaze_calibration::look(_look);
            }
            UiUpdate::AppAudio(apps) => {
                if self.app_audio == apps { return; }
                self.app_audio = apps;
                self.refresh_menu();
            }
            UiUpdate::AgentSession(session) => {
                if self.agent_session == session { return; }
                self.agent_session = session;
                if let Some(w) = &mut self.agent_window { w.set_session(&self.agent_session); }
            }
            // The original viewer's feed. The window draws the live stream (`AgentWindow`), which carries the same
            // entries with stable ids; drawing both would show every finalized entry twice.
            UiUpdate::AgentHistory(_) | UiUpdate::AgentEntries(_) => {}
            UiUpdate::BugNotes(notes) => {
                if self.bug_notes == notes { return; }
                self.bug_notes = notes;
                if let Some(w) = &self.bug_window { w.show(&self.bug_notes); }
                self.refresh_menu();
            }
            // Listening off shows nothing.
            UiUpdate::Command(cue) => if self.listen == ListenState::Listening { island::apply(Event::Command(cue)) } else { island::not_taken(&cue, "listening off") },
            // Health shows whatever Listening is; a held problem turns the helmet red.
            UiUpdate::Health(cue) => {
                island::apply(Event::Health(cue.named()));
                self.update_status_button();
            }
            UiUpdate::ShowTranscript => self.show_transcript(),
            UiUpdate::ShowSetup => self.show_setup(),
            UiUpdate::ShowSetupAt(step) => self.show_setup_at(Some(step)),
            // ---- public-t3 ---- an alpha.2 update: Connect T3 Code alone.
            UiUpdate::ShowSetupUpdate => self.show_setup_update(),
            // The phrase was heard: Setup closes as Start would (its first message is the app's).
            UiUpdate::SetupHeard => {
                if let Some(advance) = self.setup.as_mut().filter(|w| w.is_visible()).map(|w| w.finish()) {
                    self.after_setup_advance(advance);
                }
            }
            UiUpdate::Home(home) => {
                if let Some(w) = self.setup.as_mut() { w.set_home(&home); }
                self.setup_home = home;
            }
            UiUpdate::T3Setup(t3) => {
                if let Some(w) = self.setup.as_mut() { w.set_t3(&t3); }
                // Install & Connect T3 Code (or Claude Code tile): once T3 Code lands, connect automatically.
                if self.claude_waits_for_t3 && t3.ready() {
                    self.claude_waits_for_t3 = false;
                    if !t3.connect_allowed { self.emit(UiAction::ConnectT3); }
                }
                self.setup_t3 = t3;
                if self.resume_t3 && self.setup_t3.onboarding.rechecked && self.setup_t3.repaired() {
                    self.resume_t3 = false;
                    if let Some(w) = self.setup.as_mut().filter(|w| w.is_visible() && w.current() == setup::PageKind::Builtin(SetupStep::T3)) {
                        let advance = w.advance();
                        self.after_setup_advance(advance);
                    }
                }
            }
            UiUpdate::VellaSetup(vella) => {
                if let Some(w) = self.setup.as_mut() { w.set_vella(&vella); }
                self.setup_vella = vella;
            }
            UiUpdate::ArsenalSetup(arsenal) => {
                // An install Continue waited for has landed: Heimdall uses Arsenal now.
                let landed = self.setup.as_mut().is_some_and(|w| w.set_arsenal(&arsenal));
                self.setup_arsenal = arsenal;
                if landed { self.emit(UiAction::SetArsenal(true)); }
            }
            UiUpdate::SetupReadiness(readiness) => {
                if let Some(w) = self.setup.as_mut() { w.set_readiness(&readiness); }
                self.setup_readiness = readiness;
            }
            UiUpdate::ModelDownloads(downloads) => {
                if let Some(w) = self.setup.as_mut() { w.set_downloads(&downloads); }
                self.setup_downloads = downloads;
            }
            UiUpdate::HarnessSetup(harnesses) => {
                if let Some(w) = self.setup.as_mut() { w.set_harnesses(&harnesses); }
                self.setup_harnesses = harnesses;
            }
            UiUpdate::Terminate => terminate(self.mtm),
            UiUpdate::Quit => self.quit(),
            UiUpdate::UpdateRow(row) => {
                if self.update_row == row { return; }
                self.update_row = row;
                self.refresh_menu();
            }
            UiUpdate::UpdateAlert(alert) => self.update_alert(alert),
            UiUpdate::FastRead(update) => island::apply(Event::Reader(update)),
        }
    }

    /// A tile click: the opposite of what it shows, through the same actions the menu rows used. Agent emits
    /// before anything else, so the app's callback closes delivery synchronously (the stop latch).
    fn toggle_tile(&mut self, tile: Tile) {
        // Every tile always switches (`tile_available`); the guard stays for a future unavailable state.
        if !self.tile_available(tile) {
            return;
        }
        let on = self.tile_on(tile);
        match tile {
            // On shows Starting at once (loading takes a while); Off drops the figures the engine reported.
            Tile::Engine => {
                self.emit(tile.toggle(on));
                // On with a model it can load: starting; with none picked on this Mac: waiting for a pick at once.
                let pick = !self.engine.model_id.is_empty() && engine_section::picks(&self.engine).iter().any(|p| p.loaded && p.fits);
                self.engine.state = if on { EngineState::Off } else if pick { EngineState::Starting } else { EngineState::Waiting };
                self.engine.context_limit = None;
                self.engine.cache_used_bytes = None;
                self.engine.cache_limit_bytes = None;
            }
            Tile::Agent => {
                self.emit(tile.toggle(on));
                self.runtime_settings.dry_run = on;
            }
            Tile::Listening => {
                // The clicked state shows until the app's next Listen, even an unchanged one.
                updates().lock().unwrap().expect_listen();
                self.emit(tile.toggle(on));
                self.listen_pending = Some(!on);
            }
            Tile::Seeing => {
                self.runtime_settings.seeing = !on;
                self.emit(tile.toggle(on));
            }
            Tile::Speaking => {
                self.settings_value.speak_replies = !on;
                self.emit(tile.toggle(on));
            }
        }
        match tile {
            Tile::Listening => self.sync_switches(Some(Switch::Listening)),
            Tile::Seeing => self.sync_switches(Some(Switch::Seeing)),
            _ => {}
        }
        self.refresh_menu();
    }

    /// Listening and Seeing as the island's token holds them (24 Oct: Toby sees Heimdall is deaf or blind); `moment`:
    /// the one Toby just turned, which shows its glyph turning. Nothing is told before the app's first Listen.
    fn sync_switches(&mut self, moment: Option<Switch>) {
        if self.switches_told.is_none() && moment.is_none() && !self.listen_known {
            return;
        }
        let now = (self.tile_on(Tile::Listening), self.tile_on(Tile::Seeing));
        let was = self.switches_told;
        for (switch, on, before) in [(Switch::Listening, now.0, was.map(|w| w.0)), (Switch::Seeing, now.1, was.map(|w| w.1))] {
            let m = moment == Some(switch);
            if m || before != Some(on) {
                island::apply(Event::Switch { switch, on, moment: m });
            }
        }
        self.switches_told = Some(now);
    }

    /// Whether a tile can be switched now: always. The five switches are independent, each turning off only
    /// itself, so Listening off leaves Seeing, Speaking and Agent switchable.
    fn tile_available(&self, _tile: Tile) -> bool {
        true
    }

    /// Whether a tile counts as on: its setting, or a Listening click the app has not confirmed yet.
    pub(crate) fn tile_on(&self, tile: Tile) -> bool {
        match (tile, self.listen_pending) {
            (Tile::Listening, Some(pending)) => pending,
            _ => tile.is_on(&self.listen, &self.runtime_settings, &self.settings_value, &self.engine.state),
        }
    }

    /// What a tile shows: on or off, and for the engine also Starting or a problem.
    fn tile_look(&self, tile: Tile) -> TileLook {
        match tile {
            Tile::Engine => self.engine.state.look(),
            // Emergency mode (the agent failed, cover not yet answering): the Agent tile says so, as its row does.
            Tile::Agent if self.tile_on(tile) && menu::finding_cover(self) => TileLook::Problem,
            _ if self.tile_on(tile) => TileLook::On,
            _ => TileLook::Off,
        }
    }

    /// A section's header: folded to it, or open again, in place; the choice goes to the app, which keeps it.
    pub(crate) fn toggle_section(&mut self, section: MenuSection) {
        let folded = !self.settings_value.collapsed.contains(&section);
        // The rows about to fold, while they still show: the menu on screen moves its rows with its window
        // (`menu_motion::will_change`).
        let next = menu::folded_after_click(section, folded);
        menu::announce_folds(self, &next);
        // One big section open at a time (UX climb, 30 Oct). The whole folded list goes in one action, saved and echoed
        // once: sent a fold at a time, the app echoed the list between them (every section folded) and the open menu
        // folded, then grew again, on every press that opened a section (31 Oct, recorded live).
        self.settings_value.collapsed = next;
        self.sections_sent.push_back((std::time::Instant::now(), self.settings_value.collapsed.clone()));
        self.emit(UiAction::SetSectionsCollapsed(self.settings_value.collapsed.clone()));
        // One relayout for the whole change, not one per row shown or hidden (climb 2, measured live: a header click
        // held the main thread 20-75 ms). MENU_UNBATCHED keeps AppKit's per-row updates, for the before measurement.
        let batch = std::env::var_os("MENU_UNBATCHED").is_none();
        #[allow(deprecated)]
        if batch { self.menu.setMenuChangedMessagesEnabled(false); }
        if !folded { self.show_section_rows(section); }
        // The syncs put back what an open section hides by itself (Agent off's caption, a paused task) and fold the rest.
        menu::sync_tracking(self);
        #[allow(deprecated)]
        if batch { self.menu.setMenuChangedMessagesEnabled(true); }
        // The open section's panel on the rows AppKit has now, and once more after it lays out the rows it added (the
        // syncs above repainted before the batch reached AppKit).
        if let Some(window) = self.sections.values().find_map(|(h, _)| h.window()) { menu_group::repaint_soon(&window); }
    }

    /// An opening section's rows all show; reset stretched custom row widths before unhiding so AppKit never
    /// feeds previous menu padding back into its width calculation.
    fn show_section_rows(&self, section: MenuSection) {
        if let Some((_, items)) = self.sections.get(&section) {
            for item in items {
                if let Some(view) = item.view() {
                    let intrinsic = view.intrinsicContentSize();
                    let cur = view.frame().size;
                    let target_w = if intrinsic.width > 0.0 {
                        intrinsic.width.min(controls::TILE_ROW_WIDTH)
                    } else {
                        cur.width.min(controls::TILE_ROW_WIDTH)
                    };
                    if (cur.width - target_w).abs() > 0.5 {
                        view.setFrameSize(objc2_foundation::NSSize::new(target_w, cur.height));
                    }
                }
                item.setHidden(false);
            }
        }
    }

    fn toggle_launch_at_login(&mut self) {
        self.settings_value.launch_at_login = !self.settings_value.launch_at_login;
        self.emit(UiAction::SetLaunchAtLogin(self.settings_value.launch_at_login));
        self.refresh_menu();
    }
    /// [menu lane] A picker's Add Provider header: its rows show or hide in place; the choice holds for this run.
    pub(crate) fn toggle_add_provider(&mut self, picker: menu::Picker) {
        let Some((row, items)) = self.add_provider_rows.get(&picker) else { return };
        let open = !row.is_on();
        row.set_on(open);
        // Its group labels stay hidden, as the pickers' (Toby's rules: no eyebrow labels).
        for item in items { item.setHidden(!open || item.isSectionHeader()); }
        self.add_provider_choice.insert(picker, open);
    }
    // ---- night1130 accounts-routing ----
    /// Background Tasks ▸ All Background Tasks.
    fn toggle_background_all(&mut self) {
        self.settings_value.background_all_off = !self.settings_value.background_all_off;
        accounts_menu::sync(self);
        self.emit(UiAction::SetBackgroundAll(!self.settings_value.background_all_off));
        self.refresh_menu();
    }
    /// Agent ▸ Allowed Accounts ▸ an account's checkbox (row `index`).
    fn toggle_allowed_account(&mut self, index: usize) {
        let Some((_, id)) = self.allowed_account_rows.get(index).cloned() else { return };
        let all: Vec<String> = self.relay_accounts.iter().map(|a| a.id.clone()).collect();
        self.settings_value.allowed_accounts = accounts_menu::toggled(&self.settings_value.allowed_accounts, &all, &id);
        accounts_menu::sync(self);
        self.emit(UiAction::SetAllowedAccounts(self.settings_value.allowed_accounts.clone()));
    }
    // ---- end night1130 accounts-routing ----
    /// Background Tasks ▸ a job's toggle.
    fn toggle_background_task(&mut self, task: crate::model::BackgroundTask) {
        let on = self.settings_value.background_off.contains(&task);
        if on { self.settings_value.background_off.retain(|t| *t != task); } else { self.settings_value.background_off.push(task); }
        self.emit(UiAction::SetBackgroundTask { task, on });
        self.refresh_menu();
    }

    /// Speaking ▸ Wake Sound (speech-policy, night 3).
    fn toggle_wake_sound(&mut self) {
        self.settings_value.wake_sound = !self.settings_value.wake_sound;
        self.emit(UiAction::SetWakeSound(self.settings_value.wake_sound));
        self.refresh_menu();
    }

    /// Show Islands and ⌃⌘,: every floating island hidden or shown at once.
    pub(crate) fn toggle_islands_shown(&mut self) {
        self.settings_value.islands_shown = !self.settings_value.islands_shown;
        self.emit(UiAction::SetIslandsShown(self.settings_value.islands_shown));
        island::apply(Event::Switch { switch: Switch::Islands, on: self.settings_value.islands_shown, moment: true });
        self.refresh_menu();
    }

    // ---- islands display (night 1107, bug note 2026-11-07T02-02-35) ----
    /// Islands Display ▸ a row: Follow Cursor (`menu::FOLLOW_TAG`) or a connected display (its index). The notch island
    /// moves at once; the app saves it and tells the floating islands.
    fn select_islands_display(&mut self, tag: isize) {
        let display = if tag == menu::FOLLOW_TAG {
            None
        } else {
            let Some(name) = usize::try_from(tag).ok().and_then(|i| self.islands_display_names.get(i)).cloned() else { return };
            Some(name)
        };
        self.settings_value.islands_display = display.clone();
        island::lock_display(display.clone());
        self.emit(UiAction::SetIslandsDisplay(display));
        self.refresh_menu();
    }
    // ---- end islands display ----

    /// Agent ▸ Control Apps: the app saves it, gates the `computer` tool with it and, turned on without
    /// Accessibility, asks macOS for it.
    pub(crate) fn toggle_computer_control(&mut self) {
        self.settings_value.computer_control = !self.settings_value.computer_control;
        self.emit(UiAction::SetComputerControl(self.settings_value.computer_control));
        self.refresh_menu();
    }

    /// Camera ▸ Camera (camera and gaze, night 1120): the app starts or stops the camera and saves it.
    pub(crate) fn toggle_camera(&mut self) {
        self.settings_value.camera = !self.settings_value.camera;
        self.emit(UiAction::SetCamera(self.settings_value.camera));
        self.refresh_menu();
    }

    // ---- hands (n1122/gestures) ----
    /// Camera ▸ Hand Bar: the app attaches the hands to the running camera, or takes them off.
    pub(crate) fn toggle_hand_bar(&mut self) {
        self.settings_value.hand_bar = !self.settings_value.hand_bar;
        self.emit(UiAction::SetHandBar(self.settings_value.hand_bar));
        self.refresh_menu();
    }
    // ---- end hands ----

    /// Camera ▸ Eye Tracking (Toby, 22 Nov 19:41): the app starts or stops gaze on the running camera; off also takes
    /// the marker down at once (no point comes while it is off).
    pub(crate) fn toggle_eye_tracking(&mut self) {
        self.settings_value.eye_tracking = !self.settings_value.eye_tracking;
        #[cfg(not(feature = "public"))]
        if !self.settings_value.eye_tracking {
            gaze_marker::apply(false, None, self.mtm);
        }
        self.emit(UiAction::SetEyeTracking(self.settings_value.eye_tracking));
        self.refresh_menu();
    }

    /// Camera ▸ Show Gaze (bug note 2026-11-20T13-34-01): the marker drawn or not; the app saves it and sends points
    /// only while it is on. Off takes the marker down at once.
    pub(crate) fn toggle_show_gaze(&mut self) {
        self.settings_value.show_gaze = !self.settings_value.show_gaze;
        #[cfg(not(feature = "public"))]
        if !self.settings_value.show_gaze {
            gaze_marker::apply(false, None, self.mtm);
        }
        self.emit(UiAction::SetShowGaze(self.settings_value.show_gaze));
        self.refresh_menu();
    }

    /// Camera ▸ a camera's row (bug note 2026-11-20T13-35-29): the built-in camera is saved as `None`, the default.
    pub(crate) fn choose_camera(&mut self, index: usize) {
        let Some((_, id)) = self.camera_buttons.get(index).cloned() else { return };
        let Some(camera) = self.cameras.devices.iter().find(|c| c.id == id) else { self.refresh_menu(); return };
        let pick = (!camera.built_in).then(|| id.clone());
        if self.settings_value.camera_device != pick {
            self.settings_value.camera_device = pick.clone();
            self.emit(UiAction::SelectCamera(pick));
        }
        self.refresh_menu();
    }

    /// Show Islands on Streams: applied to the island's windows at once, then saved by the app.
    pub(crate) fn toggle_islands_on_streams(&mut self) {
        self.settings_value.islands_on_streams = !self.settings_value.islands_on_streams;
        streams::set(self.settings_value.islands_on_streams);
        self.emit(UiAction::SetIslandsOnStreams(self.settings_value.islands_on_streams));
        self.refresh_menu();
    }

    fn target(&self) -> Retained<AnyObject> {
        Retained::into_super(Retained::into_super(self.controller.clone()))
    }

    fn set_permission(&mut self, permission: Permission, state: PermissionState) -> bool {
        if let Some(entry) = self.permissions.iter_mut().find(|(p, _)| *p == permission) {
            if entry.1 == state { return false; }
            entry.1 = state;
            return true;
        }
        false
    }

    pub(crate) fn permission(&self, permission: Permission) -> PermissionState {
        self.permissions.iter().find(|(p, _)| *p == permission).map(|e| e.1).unwrap_or(PermissionState::NotDetermined)
    }

    fn all_granted(&self) -> bool {
        self.permissions.iter().all(|(_, s)| s.satisfied())
    }

    fn after_permissions_changed(&mut self) {
        if let Some(w) = self.setup.as_mut() {
            w.show(&self.permissions);
        }
        self.refresh_menu();
    }

    fn update_status_button(&self) {
        let Some(button) = self.status_item.as_ref().and_then(|i| i.button(self.mtm)) else { return };
        // A paused or blocked Heimdall, or one with every source off, crosses out its helmet at full contrast, the way
        // the system shows Wi-Fi or a microphone off: greying alone was too faint to read at a glance.
        let hearing = matches!(self.listen, ListenState::Listening) && self.sources.iter().any(|s| s.enabled);
        // Something Heimdall cannot fix by itself: the helmet in bright red until it is fixed.
        let alerting = island::alerting();
        // Idle CPU, 17 Nov ("it's way too laggy"): this ran on every health cue, identity echo and click, and each
        // call built a fresh image and set it, so the menu bar and WindowServer redrew an unchanged helmet. Now only
        // a change of what is shown reaches AppKit.
        let look = StatusLook {
            hearing,
            alerting,
            tooltip: status_tooltip(&crate::identity::name(), &self.listen, alerting),
            mark: helmet::mark_key(),
        };
        if !status_needs_redraw(self.status_shown.borrow().as_ref(), &look) { return; }
        let image = if alerting { helmet::menu_bar_attention_image() } else { helmet::menu_bar_image(!hearing) };
        button.setImage(Some(&image));
        button.setToolTip(Some(&util::ns(&look.tooltip)));
        *self.status_shown.borrow_mut() = Some(look);
    }

    /// The island's red pill was clicked (it already collapsed to its glyph). Settings and the menu open here; crates/app
    /// hears every click and acts on relaunch, login and the archive.
    pub(crate) fn health_clicked(&mut self, key: String, control: crate::island::HealthControl) {
        use crate::island::HealthControl;
        match control {
            HealthControl::OpenSettings(permission) if !self.options.fake_permissions => permissions::open_system_settings(permission),
            // ---- t3native ---- Heimdall T3's agent is its relay thread in T3 Code (parity gap 13, 21 Nov).
            HealthControl::OpenAgent => match open_agent_emits(crate::RELAY_ONLY) { Some(a) => self.emit(a), None => self.show_agent() },
            HealthControl::OpenMenu => {
                // A menu that needs a build gets it before it opens, in case menuNeedsUpdate: cannot take the state; a
                // clean one is left for that open's sync (`open_work`), with no rebuild before its first frame.
                if self.needs_rebuild() { self.rebuild_menu(); }
                if let Some(button) = self.status_item.as_ref().and_then(|i| i.button(self.mtm)) {
                    // The status item's own click, after the state is released: the menu opens under the helmet, as when
                    // Toby clicks it.
                    let button = MainOnly(button);
                    DispatchQueue::main().exec_async(move || {
                        let button = button;
                        unsafe { button.0.performClick(None) };
                    });
                }
            }
            _ => {}
        }
        self.emit(UiAction::Health { key, control });
        self.update_status_button();
    }

    /// A model row clicked in Agent ▸ Model (`model_choice`): another row than the agent's choice becomes the
    /// pending one, its details open and Confirm glows under them; the choice itself only opens or closes its
    /// details. `key` names the row's details in `api_expanded`.
    fn choose(&mut self, clicked: model_choice::Choice, key: (String, String)) {
        let now = match clicked {
            model_choice::Choice::RelayAccount(_) => model_choice::current_account(&self.settings_value),
            _ => model_choice::current(&self.api, &self.settings_value),
        };
        let relay_default = self.relay_models.first().map(|m| m.id.clone());
        let pending = model_choice::click(now.as_ref(), clicked, relay_default.as_deref());
        if pending.is_some() {
            // Only the proposed row stands open: the rows an earlier click opened fold again.
            self.api_expanded.clear();
            self.api_expanded.insert(key);
        } else if self.pending_choice.is_none() && !self.api_expanded.remove(&key) {
            self.api_expanded.insert(key);
        }
        self.pending_choice = pending;
        self.rebuild_agent_models();
    }

    /// A press on precision row `index` of Engine ▸ Add Model (`engine_rows`).
    pub(crate) fn precision(&mut self, index: usize, press: Press) {
        let Some(p) = self.engine_rows.precisions.get(index) else { return };
        let (id, quant) = (p.id.clone(), p.quant.clone());
        match press {
            Press::Download => self.emit(UiAction::DownloadEngineModel { id, quant, then_select: false }),
            Press::Stop => self.emit(UiAction::CancelEngineDownload { id }),
            Press::Trash => {
                // Asks once: one trash armed at a time, shown as the red Delete pill.
                self.api_expanded.retain(|(k, _)| k != menu::TRASH_ARMED);
                self.api_expanded.insert((menu::TRASH_ARMED.to_string(), format!("{id}:{quant}")));
                self.relay_engine_section();
            }
            Press::Delete => {
                self.api_expanded.retain(|(k, _)| k != menu::TRASH_ARMED);
                self.emit(UiAction::DeleteEngineModel { id, quant });
                self.relay_engine_section();
            }
        }
    }

    /// A quick-pick row of the Engine section: that precision loads (the engine turns on); the agent keeps its model.
    /// The row Toby clicked shows as the engine's at once, on its way; the app's update follows.
    pub(crate) fn load_pick(&mut self, index: usize) {
        // The row's precision as the engine reports it now, not as the row was laid: another pick loaded while the
        // menu stayed open, or the memory ceiling moved (a row gone since does nothing).
        let Some(e) = self.engine_rows.picks.get(index).and_then(|p| engine_section::current_pick(&self.engine, &p.entry)) else { return };
        if e.kind != engine_section::PickKind::OnDisk || !e.fits { return; }
        if e.loaded && self.engine.state.holds_model() { self.refresh_menu(); return; }
        self.emit(UiAction::LoadEngineModel { id: e.id.clone(), quant: e.quant.clone() });
        if let Some(m) = self.engine.models.iter_mut().find(|m| m.id == e.id) { m.quant = e.quant.clone(); }
        self.engine.model_id = e.id.clone();
        self.engine.model_label = e.label.clone();
        self.engine.state = EngineState::Starting;
        self.engine.context_limit = None;
        self.refresh_menu();
    }

    /// The Engine section's rows laid again in place (an armed trash, a delete), then synced.
    fn relay_engine_section(&mut self) {
        if !self.menu_open && !menu_on_screen(self.mtm) {
            self.menu_stale = true;
            return;
        }
        engine_section::relay(self);
        menu::sync_tracking(self);
    }

    /// Confirm: the pending choice goes to the app and the menu shows it as the agent's at once.
    pub(crate) fn confirm_choice(&mut self) {
        let Some(choice) = self.pending_choice.take() else { return };
        let relay_was = self.settings_value.agent_relay;
        match &choice {
            model_choice::Choice::Local => {
                self.api.selected = None;
                self.api.unchosen = false;
                self.settings_value.agent_relay = false;
            }
            model_choice::Choice::Api { provider, id } => {
                self.api.selected = Some((provider.clone(), id.clone()));
                self.settings_value.agent_relay = false;
            }
            model_choice::Choice::Relay(model) => {
                self.settings_value.agent_relay = true;
                if model.is_some() { self.settings_value.agent_relay_model = model.clone(); }
            }
            model_choice::Choice::RelayAccount(account) => {
                self.settings_value.agent_relay = true;
                self.settings_value.agent_relay_account = account.clone();
            }
        }
        for action in model_choice::actions(&choice) { self.emit(action); }
        // The relay becoming the agent (or ending) greys or frees its Remove under Providers: the picker whole.
        if relay_was != self.settings_value.agent_relay { self.rebuild_whole_agent_models(); } else { self.rebuild_agent_models(); }
    }

    /// Agent ▸ Model's model rows laid again in place (a pending choice, its Confirm row, the relay's models), the
    /// providers and pickers below them kept.
    /// `rebuild_agent_models` for a change to the providers themselves: every section of the open Agent ▸ Model.
    fn rebuild_whole_agent_models(&mut self) {
        if !self.menu_open && !menu_on_screen(self.mtm) {
            self.menu_stale = true;
            return;
        }
        menu::relay_whole_agent_models(self);
        menu::sync_tracking(self);
    }

    fn rebuild_agent_models(&mut self) {
        if !self.menu_open && !menu_on_screen(self.mtm) {
            self.menu_stale = true;
            return;
        }
        menu::relay_live_agent_models(self);
        menu::sync_tracking(self);
    }

    /// A state change syncs an open menu's rows in place. A rebuild costs 15–40 ms on the main thread in a render and
    /// about 500 ms with Toby's 56 rows (bug note 2026-12-14T17-41-33), the in-place sync about 0.2 ms, and agent state
    /// changes arrive exactly when the island starts moving (lab/postinstall, 19 Oct). While the menu is closed nothing
    /// is done and nothing is marked (night 1027): every open syncs (`open_work`), and one whose device or update lists
    /// changed is built again (`State::needs_rebuild`).
    fn refresh_menu(&mut self) {
        // A menu on screen counts as open even if `menuWillOpen:` could not take the state to say so.
        if !self.menu_open && !menu_on_screen(self.mtm) {
            return;
        }
        // ---- menu-jump (bug note 2026-11-27T16-02-43) ----
        // One relayout for the whole sync, as a header press has (`toggle_section`): the syncs show rows a folded
        // section then hides again (`apply_sections`), and unbatched AppKit relaid the open menu and asked its window for
        // a taller size and back once per such row, each update while the menu was open.
        self.batched(menu::sync_tracking);
    }

    /// Memory ▸'s reading of Heimdall's process tree (`crate::memory::current` walks every helper's footprint, path
    /// and children), taken off the main thread so an open never waits on it: the row fills in place when it lands
    /// (`memory_arrived`). One reading at a time. Renders keep `memory_demo`; an instance without the status item
    /// reads in place as the menu builds (`menu::build`).
    pub(crate) fn read_memory(&mut self) {
        if self.memory_demo.is_some() || self.memory_reading || !self.live() { return; }
        self.memory_reading = true;
        let spawned = std::thread::Builder::new().name("heimdall-menu-memory".into()).spawn(|| {
            let report = crate::memory::current();
            DispatchQueue::main().exec_async(move || with_state(move |s| s.memory_arrived(report)));
        });
        if spawned.is_err() { self.memory_reading = false; }
    }

    /// A reading landed: the Memory row (open or not) shows it; an unchanged reading touches nothing.
    fn memory_arrived(&mut self, report: crate::memory::MemoryReport) {
        self.memory_reading = false;
        if !menu::memory_lands(self.memory_report.as_ref(), &report) { return; }
        if let Some(item) = &self.memory_item { menu::sync_memory(item, &report, self.mtm); }
        self.memory_report = Some(report);
    }

    /// `f` with AppKit's per-item change messages held, so the menu lays out once for the net change (MENU_UNBATCHED:
    /// AppKit's per-row updates, for the before measurement).
    pub(crate) fn batched(&mut self, f: impl FnOnce(&mut Self)) {
        let batch = std::env::var_os("MENU_UNBATCHED").is_none();
        // Already held by a caller (a header press): nested, the outer re-enable lays out.
        #[allow(deprecated)]
        let held = batch && self.menu.menuChangedMessagesEnabled();
        #[allow(deprecated)]
        if held { self.menu.setMenuChangedMessagesEnabled(false); }
        f(self);
        #[allow(deprecated)]
        if held { self.menu.setMenuChangedMessagesEnabled(true); }
    }
    // ---- /menu-jump ----

    /// Brings a window forward and activates Heimdall (Toby opened it from the menu). Render mode only orders it in,
    /// so rendering never takes focus from the app Toby is using.
    fn present(&self, window: &NSWindow) {
        if self.options.render_dir.is_some() {
            window.setAlphaValue(0.0);
            window.setIgnoresMouseEvents(true);
            window.orderFront(None);
            return;
        }
        window.makeKeyAndOrderFront(None);
        #[allow(deprecated)]
        NSApplication::sharedApplication(self.mtm).activateIgnoringOtherApps(true);
    }

    fn transcript_window(&mut self) -> &mut transcript::TranscriptWindow {
        let mtm = self.mtm;
        self.transcript.get_or_insert_with(|| transcript::TranscriptWindow::new(mtm))
    }

    fn apply_agent_window(&mut self, update: AgentWindowUpdate) {
        match update {
            AgentWindowUpdate::State(state) => {
                if self.agent_view.state.as_ref() == Some(&state) { return; }
                // The turn ended (or the agent stopped): a resting working glyph goes.
                island::apply(Event::Activity(crate::island::Activity::of(&state.state)));
                // The menu's Agent caption says "Stopping after compaction…" while Agent off waits (menu::sync_session).
                let stopping = |s: Option<&AgentWindowState>| s.is_some_and(|s| matches!(s.state, AgentRunState::Stopping { .. }));
                let menu = stopping(self.agent_view.state.as_ref()) || stopping(Some(&state));
                self.agent_view.state = Some(state);
                if let Some(w) = &mut self.agent_window { w.set_state(&self.agent_view); }
                if menu { self.refresh_menu(); }
            }
            AgentWindowUpdate::History(entries) => {
                let changes = self.agent_view.history(entries);
                if let Some(w) = &mut self.agent_window { w.apply_changes(&changes, &self.agent_view); }
            }
            AgentWindowUpdate::Entries(entries) => {
                for change in self.agent_view.entries(entries) {
                    if let Some(w) = &mut self.agent_window { w.apply(&change, &self.agent_view); }
                }
            }
            AgentWindowUpdate::Session(stats) => {
                self.agent_view.session = Some(stats);
                if let Some(w) = &mut self.agent_window { w.refresh_telemetry(&self.agent_view); }
            }
        }
    }

    /// The Agent window, made on first use with everything known so far: its first frame shows the current
    /// state and history.
    pub(crate) fn ensure_agent_window(&mut self) -> &mut agent::AgentWindow {
        if self.agent_window.is_none() {
            let mut w = agent::AgentWindow::new(self.mtm, self.agent_autosave);
            w.set_session(&self.agent_session);
            w.reset(&self.agent_view);
            agent::observe_resize(&w);
            self.agent_window = Some(w);
        }
        self.agent_window.as_mut().unwrap()
    }

    fn show_agent(&mut self) {
        let session = self.agent_session.clone();
        let w = self.ensure_agent_window();
        w.set_session(&session);
        let window = w.window.clone();
        // A timeline that missed updates while closed is caught up before its first frame (Debug Agent catch-up).
        if let Some(w) = self.agent_window.as_mut() { w.reopen(&self.agent_view) }
        self.present(&window);
    }

    pub(crate) fn agent_send(&mut self, steer: bool) {
        let Some(action) = self.agent_window.as_mut().and_then(|w| w.send(steer)) else { return };
        self.emit(action);
    }

    pub(crate) fn agent_stop(&mut self) {
        if self.agent_window.as_ref().is_some_and(|w| w.can_stop()) {
            self.emit(UiAction::AgentWindow(AgentWindowAction::Stop));
        }
    }

    pub(crate) fn agent_reload(&mut self) {
        if self.agent_window.as_ref().is_some_and(|w| w.can_reload()) {
            self.emit(UiAction::AgentWindow(AgentWindowAction::Reload {
                reason: format!("{} reloaded the agent from the Agent window at {}", crate::identity::user_subject(), clock_now()),
                abort: false,
            }));
        }
    }

    /// The pending reload's Reload Now (Debug Agent window): stop the turn and reload at once.
    pub(crate) fn agent_reload_now(&mut self) {
        let pending = self.agent_view.state.as_ref().is_some_and(|s| s.can_reload && s.reload.is_some());
        if pending {
            self.emit(UiAction::AgentWindow(AgentWindowAction::Reload {
                reason: format!("{} reloaded the agent now from the Debug Agent window at {}", crate::identity::user_subject(), clock_now()),
                abort: true,
            }));
        }
    }

    pub(crate) fn agent_edit(&mut self, key: &str) {
        let Some(w) = self.agent_window.as_mut() else { return };
        w.begin_edit(key, &self.agent_view);
    }

    pub(crate) fn agent_resolve(&mut self, completed: bool) {
        let Some(action) = self.agent_window.as_mut().and_then(|w| w.resolve(completed)) else { return };
        self.emit(action);
    }

    pub(crate) fn agent_image_loaded(&mut self, id: &str, bytes: Option<Vec<u8>>) {
        if let Some(w) = &mut self.agent_window { w.image_loaded(id, bytes, &self.agent_view); }
    }

    /// Real app only: the offscreen renders and checks never open a browser or read the clipboard.
    fn live(&self) -> bool {
        self.status_item.is_some() && self.options.render_dir.is_none()
    }

    fn open_url(&self, url: &str) {
        if !self.live() { return; }
        if let Some(url) = objc2_foundation::NSURL::URLWithString(&util::ns(url)) {
            objc2_app_kit::NSWorkspace::sharedWorkspace().openURL(&url);
        }
    }

    /// The clipboard's text, read only for the key field as it opens and never offscreen.
    fn clipboard(&self) -> Option<String> {
        if !self.live() { return None; }
        objc2_app_kit::NSPasteboard::generalPasteboard().stringForType(unsafe { objc2_app_kit::NSPasteboardTypeString }).map(|s| s.to_string())
    }

    /// Connect: the panel in sign-in mode; the app starts the sign-in and answers with the code (`ProviderLogin`).
    pub(crate) fn show_sign_in_panel(&mut self, index: usize) {
        let Some(p) = self.api.providers.get(index).cloned() else { return };
        self.menu.cancelTracking();
        if self.key_panel.as_ref().is_none_or(|k| k.provider != p.id) {
            let target = self.target();
            self.key_panel = Some(provider_key::KeyPanel::new(&p.id, &p.name, p.custom_url.then_some(p.key_required), &target, self.mtm));
            self.watch_key_panel();
        }
        if p.custom_url {
            // [providers] An OpenAI-compatible server or Toby's own engine: its URL (the saved one to change) and key.
            let clipboard = self.clipboard();
            let panel = self.key_panel.as_mut().unwrap();
            panel.reset(clipboard.as_deref());
            panel.set_url(p.endpoint.as_deref().unwrap_or(""));
            let window = panel.panel.clone();
            self.present(&window);
            return;
        }
        if !p.sign_in {
            // A key-only provider (Anthropic): its API-keys page in the browser, and the paste field, filled from
            // the clipboard only while this panel is open (now, and whenever Toby comes back to it).
            let clipboard = self.clipboard();
            let panel = self.key_panel.as_mut().unwrap();
            panel.reset(clipboard.as_deref());
            let window = panel.panel.clone();
            self.present(&window);
            self.open_url(&p.console_url);
            return;
        }
        let panel = self.key_panel.as_mut().unwrap();
        // [providers] ChatGPT: the consent finishes in the browser by itself; there is no code and no key to paste.
        if !p.key_fallback { panel.browser_only(); }
        panel.start_sign_in();
        let window = panel.panel.clone();
        self.present(&window);
        self.emit(UiAction::StartProviderLogin { provider: p.id });
    }

    /// Coming back to the key panel (after copying the key in the browser) fills an empty field from the clipboard.
    fn watch_key_panel(&mut self) {
        let Some(panel) = self.key_panel.as_mut() else { return };
        let window = panel.panel.clone();
        let block = block2::RcBlock::new(move |_: std::ptr::NonNull<objc2_foundation::NSNotification>| {
            with_state(|s| {
                let clipboard = s.clipboard();
                if let Some(panel) = s.key_panel.as_mut().filter(|p| p.mode == provider_key::Mode::Key && p.key().trim().is_empty()) {
                    panel.fill_from(clipboard.as_deref());
                }
            });
        });
        let center = objc2_foundation::NSNotificationCenter::defaultCenter();
        let observer = unsafe { center.addObserverForName_object_queue_usingBlock(Some(objc2_app_kit::NSWindowDidBecomeKeyNotification), Some(&window), None, &block) };
        panel.observer = Some(observer);
    }

    fn show_bug_notes(&mut self) {
        let mtm = self.mtm;
        let w = self.bug_window.get_or_insert_with(|| bugs::BugNotesWindow::new(mtm, true));
        w.show(&self.bug_notes);
        let window = w.window.clone();
        self.present(&window);
    }

    fn show_transcript(&mut self) {
        let window = self.transcript_window().window.clone();
        self.present(&window);
    }

    fn show_setup(&mut self) {
        self.show_setup_at(None);
    }

    /// What Continue, Start or Leave as Is decided: the page's actions sent (the names through Personalise, as the
    /// menu applies them), and on the last page Setup closed and done.
    fn after_setup_advance(&mut self, advance: setup::Advance) {
        let (actions, close) = match advance {
            setup::Advance::Next(actions) | setup::Advance::Wait(actions) => (actions, false),
            setup::Advance::Close(actions) => (actions, true),
            setup::Advance::Stay => return,
        };
        for action in actions {
            match action {
                UiAction::Identity(change) => personalise::apply(self, change),
                // Vella's install: Homebrew runs it; without Homebrew, Vella's page.
                UiAction::InstallVella if !self.setup_vella.brew => self.open_url(VELLA_PAGE),
                // Arsenal without Homebrew: its page (releases and the installer).
                UiAction::InstallArsenal if !self.setup_arsenal.brew => self.open_url(ARSENAL_PAGE),
                other => self.emit(other),
            }
        }
        self.sync_setup();
        self.report_setup_step();
        if close {
            // Opened again later (the status line's Set Up… for a permission taken away): the permissions, not the tour.
            if let Some(w) = self.setup.as_mut() { w.close(); w.set_update_only(false); w.go_to(SetupStep::Permissions); }
            self.emit(UiAction::SetupDone);
        }
    }

    /// The app keeps Setup's current step until it is done (`UiAction::SetupAt`): a relaunch reopens it there.
    fn report_setup_step(&mut self) {
        let Some(w) = self.setup.as_ref().filter(|w| w.is_visible()) else { return };
        let setup::PageKind::Builtin(step) = w.current() else { return };
        if self.setup_reported == Some(step) { return; }
        self.resume_t3 = false;
        self.setup_reported = Some(step);
        self.emit(UiAction::SetupAt(step));
    }

    /// Setup at `step` (the menu's Home Folder…, a public first launch), or where it was (first: Welcome).
    fn show_setup_at(&mut self, step: Option<SetupStep>) {
        // Setup is a window: it never opens behind a menu that stays open (e.g. the Listening tile before setup).
        self.menu.cancelTracking();
        let (mtm, target) = (self.mtm, self.target());
        let created = self.setup.is_none();
        let setup = self.setup.get_or_insert_with(|| setup::SetupWindow::new(&target, mtm));
        // On the visible screen every time it shows: centred when new, else kept where the user put it if on screen.
        setup.place(created);
        if created {
            setup.set_home(&self.setup_home);
            setup.set_t3(&self.setup_t3);
            setup.set_vella(&self.setup_vella);
            setup.set_downloads(&self.setup_downloads);
            setup.set_readiness(&self.setup_readiness);
            setup.set_microphones(&self.microphones);
            setup.set_arsenal(&self.setup_arsenal);
            setup.set_harnesses(&self.setup_harnesses);
            setup.set_decider(&self.decider);
        }
        setup.show(&self.permissions);
        self.sync_setup();
        let Some(setup) = self.setup.as_mut() else { return };
        // ---- public-t3 ---- the step is told again at each opening, so Connect T3 Code's rows are read again.
        if cfg!(feature = "public") { self.setup_reported = None; }
        // ---- public-t3 ---- any other opening shows the whole tour (`ShowSetupUpdate` sets the one page after this).
        if setup.update_only { setup.set_update_only(false); }
        if let Some(step) = step {
            setup.go_to(step);
        }
        let window = setup.window.clone();
        self.present(&window);
        // Heimdall's own menu bar while Setup shows (renders stay offscreen and change nothing).
        if self.options.render_dir.is_none() {
            setup::enter_app_mode(self.mtm, &self.target());
            if let Some(w) = self.setup.as_mut() { w.watch_prompts(); }
        }
        self.report_setup_step();
        self.emit(UiAction::SetupOpened);
        self.start_setup_polling();
    }


    fn show_speakers(&mut self) {
        let mtm = self.mtm;
        if self.speakers.is_none() {
            self.speakers = Some(speakers::SpeakersWindow::new(mtm));
        }
        let w = self.speakers.as_mut().unwrap();
        w.show(&self.speakers_list, &self.controller, mtm);
        let window = w.window.clone();
        self.present(&window);
        // No name starts selected: renaming begins with a click.
        window.makeFirstResponder(None);
    }

    /// TCC lacks general grant notifications: a five-second check exists only while unresolved Setup is open.
    fn start_setup_polling(&mut self) {
        if self.options.fake_permissions || self.setup_timer.is_some() {
            return;
        }
        let timer = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                5.0,
                &self.controller,
                sel!(setupPoll:),
                None,
                true,
            )
        };
        self.setup_timer = Some(timer);
        self.poll_permissions();
    }

    fn poll_permissions(&mut self) {
        let setup_visible = self.setup.as_ref().is_some_and(|w| w.is_visible());
        // Unconfirmed System Audio keeps the poll (and its tap retry below) running while Setup is open.
        let settled = self.all_granted() && self.permission(Permission::SystemAudio) == PermissionState::Granted;
        if !setup_visible || settled {
            if let Some(timer) = self.setup_timer.take() {
                timer.invalidate();
            }
        }
        let mut changed = false;
        for (permission, state) in permissions::status() {
            updates().lock().unwrap().observe_permission(permission, state);
            if self.permission(permission) != state {
                self.set_permission(permission, state);
                changed = true;
            }
        }
        if changed {
            self.emit(UiAction::PermissionsChanged(self.permissions.clone()));
            self.after_permissions_changed();
        }
        // Recovery is a separate action, never a synthetic permission/status transition.
        if matches!(self.permission(Permission::SystemAudio), PermissionState::Unconfirmed | PermissionState::Denied) {
            self.emit(UiAction::RetrySystemAudio);
        }
    }
}

define_class!(
    /// Target of every control and delegate of the menu.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "HeimdallUIController"]
    pub(crate) struct Controller;

    unsafe impl NSObjectProtocol for Controller {}

    /// The Setup window's delegate (only it): closed before the first Setup is finished, Heimdall asks to quit, since
    /// a half-set-up Heimdall is no state to leave (Toby, 5 Nov 02:36). Cancel keeps Setup open.
    unsafe impl NSWindowDelegate for Controller {
        #[unsafe(method(windowShouldClose:))]
        fn window_should_close(&self, _sender: &NSWindow) -> objc2::runtime::Bool {
            let unfinished = with_state_now(|s| !s.runtime_settings.setup_done).unwrap_or(false);
            if !unfinished { return objc2::runtime::Bool::YES; }
            let quit = with_state_now(|s| s.mtm).is_some_and(|mtm| setup::confirm_quit(mtm));
            if quit { with_state(|s| { if let Some(w) = s.setup.as_mut() { w.closed(); } s.quit(); }); }
            objc2::runtime::Bool::NO
        }

        /// Setup closed by its own button (finished): back to a menu-bar app.
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _note: &objc2_foundation::NSNotification) {
            if let Some(mtm) = MainThreadMarker::new() { setup::leave_app_mode(mtm) }
            // Its level meter's input stream goes with it.
            with_state(|s| if let Some(w) = s.setup.as_mut() { w.closed() });
        }
    }

    /// The app's delegate for one thing: a quit from outside the menu drains like the menu's Quit (`should_terminate`).
    unsafe impl NSApplicationDelegate for Controller {
        #[unsafe(method(applicationShouldTerminate:))]
        fn application_should_terminate(&self, _sender: &NSApplication) -> NSApplicationTerminateReply {
            let (reply, start) = should_terminate(TERMINATING.get(), QUIT_ASKED.get());
            // A receipt: a quit that never reaches here and one waiting on the drain look alike from outside.
            if !TERMINATING.get() {
                eprintln!("quit event: {}", if start { "the menu's drained Quit starts" } else { "asked again while the Quit drains" });
            }
            if start {
                QUIT_ASKED.set(true);
                with_state(|s| s.quit());
            }
            reply
        }
    }

    unsafe impl NSMenuDelegate for Controller {
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            let menu = MainOnly(menu.retain());
            with_state_retry_once(move |s| {
                if std::ptr::eq(&*menu.0, &*s.menu) && !s.menu_open {
                    // The open's work holds the main thread before the menu's first frame: a slow one is logged
                    // (bug note 2026-12-14T17-41-33 had no timing to go on).
                    let start = std::time::Instant::now();
                    let work = open_work(s.needs_rebuild());
                    match work {
                        OpenWork::Rebuild => s.rebuild_menu(),
                        // Nothing reshaped it since its last build: what changed while it was shut (values only) follows
                        // in place, as an open menu's rows do.
                        OpenWork::Sync => s.batched(menu::sync_tracking),
                    }
                    s.open_prepared = true;
                    if let Some(line) = slow_open_line(start.elapsed(), s.menu.numberOfItems(), work) { eprintln!("{line}"); }
                }
            });
        }

        #[unsafe(method(menuWillOpen:))]
        fn menu_will_open(&self, menu: &NSMenu) {
            // While it is open, an Apple event (the install's quit) waiting behind its tracking closes it.
            submenus_left::tracking(menu, true);
            apple_events::menu_opened(menu, self);
            let menu = MainOnly(menu.retain());
            with_state_retry_once(move |s| {
                // SAFETY: reads the menu's parent; Heimdall's menus are alive on the main thread.
                let submenu = unsafe { menu.0.supermenu() }.is_some_and(|m| std::ptr::eq(&*m, &*s.menu));
                if std::ptr::eq(&*menu.0, &*s.menu) {
                    s.menu_open = true;
                    // menuNeedsUpdate: could not take the state (it was busy): what changed while closed is synced in
                    // place now, the rows kept; a mark stays, so the build after the close still runs.
                    if !std::mem::take(&mut s.open_prepared) { s.batched(menu::sync_tracking); }
                    menu::log_lit_support(s);
                    // The spinners the close stopped (a rebuild started its own).
                    for p in engine_section::indicators(s).iter().chain(&decider_section::indicators(s)).filter(|p| p.isIndeterminate()) { unsafe { p.startAnimation(None) }; }
                    shortcuts::menu_opened();
                    s.emit(UiAction::RefreshApiCatalog);
                    // Memory ▸ is read as the menu opens, off the main thread; the row fills in place.
                    s.read_memory();
                } else if background_picker::is_picker_menu(s, &menu.0) {
                    // Opening any model picker submenu refreshes harness models even if the main menu stayed open.
                    s.emit(UiAction::RefreshHarnessModels { provider: String::new() });
                }
                // Drawing Mode chosen in the menu draws over a still of it (and of the submenu it is in). Only the
                // menu and Shortcuts ▸ hold Drawing Mode: another submenu (Name & Icon ▸) takes no display capture.
                let main = std::ptr::eq(&*menu.0, &*s.menu);
                // SAFETY: reads a live item's menu on the main thread.
                let shortcuts = submenu && s.shortcut_items.first().and_then(|(_, i)| unsafe { i.menu() }).is_some_and(|m| std::ptr::eq(&*m, &*menu.0));
                if main || shortcuts {
                    draw::still::menu_opened(main, s.mtm);
                }
            });
        }

        #[unsafe(method(menuDidClose:))]
        fn menu_did_close(&self, menu: &NSMenu) {
            submenus_left::tracking(menu, false);
            // Any top-level menu of Heimdall's closing ends a menu still's life, even when the state is busy.
            // SAFETY: reads the menu's parent on the main thread.
            if unsafe { menu.supermenu() }.is_none() {
                draw::still::menu_closed();
            }
            // No row keeps the pointer's highlight past its menu (a press that closes it gets no exit).
            controls::menu_closed(menu);
            apple_events::menu_closed(menu);
            let menu = MainOnly(menu.retain());
            with_state(move |s| {
                if std::ptr::eq(&*menu.0, &*s.menu) || background_picker::is_picker_menu(s, &menu.0) {
                    background_picker::dismiss(s);
                }
                if std::ptr::eq(&*menu.0, &*s.menu) {
                    s.menu_open = false;
                    s.open_prepared = false;
                    // What the open left in place does not outlive it: an unconfirmed click switches nothing (Toby,
                    // 28 Oct 17:30), nor does a precision clicked in Decider without Confirm (Escape closes the menu
                    // too); an armed trash and a search's filter go. Only these mark the menu for a build.
                    let armed = s.api_expanded.iter().any(|(k, _)| k == menu::TRASH_ARMED);
                    let leftovers = close_rebuilds(s.pending_choice.take().is_some(), s.decider_pending.take().is_some(), armed, std::mem::take(&mut s.menu_filtered));
                    if leftovers { s.menu_stale = true; }
                    s.api_expanded.retain(|(k, _)| k != menu::TRASH_ARMED);
                    // Nothing animates in a closed menu: its spinners and bars stop until it opens again.
                    for p in engine_section::indicators(s).into_iter().chain(decider_section::indicators(s)) { unsafe { p.stopAnimation(None) }; }
                    shortcuts::menu_closed();
                    s.listen_pending = None;
                    // A menu that needs a build (left behind above, or reshaped while it was open: a microphone that
                    // arrived, a role that changed) gets it soon after the close, not as it next opens. A plain look
                    // at the menu leaves it clean: no build, and a reopen at once only syncs.
                    if s.needs_rebuild() { prebuild_after_close(); }
                }
            });
        }
    }

    impl Controller {
        /// Agent ▸ Model ▸ This Mac ▸ Local Splash Engine: proposes the agent on the local engine (Confirm switches).
        #[unsafe(method(chooseLocalEngine:))]
        fn choose_local_engine(&self, _sender: &NSButton) {
            with_state_after_event(move |s| {
                let key = (menu::LOCAL_DETAIL.0.to_string(), menu::LOCAL_DETAIL.1.to_string());
                s.choose(model_choice::Choice::Local, key);
            });
        }

        /// Decider ▸ a precision: marked for Confirm, or the mark cleared (`State::pick_decider`).
        #[unsafe(method(pickDeciderPrecision:))]
        fn pick_decider_precision(&self, sender: &NSMenuItem) {
            let index = sender.tag() as usize;
            with_state_after_event(move |s| s.pick_decider(index));
        }

        /// Engine ▸ a model on this Mac: it loads (`State::load_pick`).
        #[unsafe(method(loadEnginePick:))]
        fn load_engine_pick(&self, sender: &NSMenuItem) {
            let index = sender.tag() as usize;
            with_state_after_event(move |s| s.load_pick(index));
        }

        /// Providers ▸ Claude Code subscription ▸ Remove: back in Add Provider (never while it is the agent).
        #[unsafe(method(removeClaudeViaT3:))]
        fn remove_claude_via_t3(&self, _sender: &NSMenuItem) {
            with_state(|s| {
                if s.settings_value.agent_relay { return; }
                s.settings_value.relay_added = false;
                // A relay click waiting for Confirm goes with its row.
                if matches!(s.pending_choice, Some(model_choice::Choice::Relay(_))) { s.pending_choice = None; }
                s.emit(UiAction::RemoveClaudeViaT3);
            });
            with_state_after_event(|s| s.rebuild_whole_agent_models());
        }

        /// API Providers ▸ an added model: the agent's model from now on. A model that cannot run is refused
        /// (its row says why); the selected one stays selected.
        #[unsafe(method(chooseApiModel:))]
        fn choose_api_model(&self, sender: &AnyObject) {
            let index: isize = unsafe { objc2::msg_send![sender, tag] };
            with_state_after_event(move |s| {
                let Some((_, provider, id)) = s.api_rows.models.get(index as usize).cloned() else { return };
                let available = s.api.models.iter().any(|m| m.provider == provider && m.id == id && m.unavailable.is_none());
                // A model that cannot run is never proposed; its row says why.
                if !available { s.refresh_menu(); return; }
                s.choose(model_choice::Choice::Api { provider: provider.clone(), id: id.clone() }, (provider, id));
            });
        }

        /// Agent ▸ Model ▸ Claude Code subscription: proposes the relay on its current model (or T3's first).
        #[unsafe(method(chooseAgentRelay:))]
        fn choose_agent_relay(&self, _sender: &AnyObject) {
            with_state_after_event(|s| {
                let model = s.settings_value.agent_relay_model.clone().or_else(|| s.relay_models.first().map(|m| m.id.clone()));
                s.choose(model_choice::Choice::Relay(model), (model_choice::RELAY_KEY.0.into(), model_choice::RELAY_KEY.1.into()));
            });
        }

        /// A precision's download (its size first): it starts now; the menu shows its progress.
        #[unsafe(method(downloadPrecision:))]
        fn download_precision(&self, sender: &NSButton) {
            let index = sender.tag() as usize;
            with_state_after_event(move |s| s.precision(index, Press::Download));
        }

        /// A download's stop.
        #[unsafe(method(cancelPrecisionDownload:))]
        fn cancel_precision_download(&self, sender: &NSButton) {
            let index = sender.tag() as usize;
            with_state_after_event(move |s| s.precision(index, Press::Stop));
        }

        /// A precision's trash, pressed once: it turns into the red Delete pill (one trash armed at a time).
        #[unsafe(method(trashPrecision:))]
        fn trash_precision(&self, sender: &NSButton) {
            let index = sender.tag() as usize;
            with_state_after_event(move |s| s.precision(index, Press::Trash));
        }

        /// The red Delete pill: that precision's files go (the app refuses while the engine serves it).
        #[unsafe(method(deletePrecision:))]
        fn delete_precision(&self, sender: &NSButton) {
            let index = sender.tag() as usize;
            with_state_after_event(move |s| s.precision(index, Press::Delete));
        }

        /// Agent ▸ Model ▸ Claude Code subscription ▸ a model: proposes the relay on it.
        #[unsafe(method(chooseRelayModel:))]
        fn choose_relay_model(&self, sender: &NSButton) {
            let index = sender.tag() as usize;
            with_state_after_event(move |s| {
                let Some((_, id)) = s.relay_model_rows.get(index).cloned() else { return };
                s.choose(model_choice::Choice::Relay(Some(id)), (model_choice::RELAY_KEY.0.into(), model_choice::RELAY_KEY.1.into()));
            });
        }

        /// Agent ▸ Model ▸ Claude Code subscription ▸ an account (Automatic or a T3 Claude instance): proposes the relay on it.
        #[unsafe(method(chooseRelayAccount:))]
        fn choose_relay_account(&self, sender: &NSButton) {
            let index = sender.tag() as usize;
            with_state_after_event(move |s| {
                let Some((_, id)) = s.relay_account_rows.get(index).cloned() else { return };
                s.choose(model_choice::Choice::RelayAccount(id), (model_choice::RELAY_KEY.0.into(), model_choice::RELAY_KEY.1.into()));
            });
        }

        /// Claude Code subscription's disclosure: its T3 models and accounts show or hide in place.
        #[unsafe(method(toggleRelayDetail:))]
        fn toggle_relay_detail(&self, sender: &NSButton) {
            let open = sender.state() == objc2_app_kit::NSControlStateValueOn;
            with_state(move |s| {
                let key = (model_choice::RELAY_KEY.0.to_string(), model_choice::RELAY_KEY.1.to_string());
                if open { s.api_expanded.insert(key); } else { s.api_expanded.remove(&key); }
                for item in &s.relay_detail.1 { item.setHidden(!open); }
                if open { s.emit(UiAction::RefreshHarnessModels { provider: "relay".into() }); }
            });
        }

        /// API Providers ▸ Add Model ▸ a model: checked adds it to the list, unchecked removes it.
        #[unsafe(method(toggleApiModel:))]
        fn toggle_api_model(&self, sender: &AnyObject) {
            let index: isize = unsafe { objc2::msg_send![sender, tag] };
            // The button already flipped when clicked directly; Return on the item flips it here.
            let direct = sender.downcast_ref::<NSButton>().is_some();
            with_state(move |s| {
                let Some((button, provider, id)) = s.api_rows.catalog.get(index as usize).cloned() else { return };
                let Some(row) = s.api.catalog.iter_mut().find(|r| r.provider == provider && r.id == id) else { return };
                let on = if direct { button.state() == objc2_app_kit::NSControlStateValueOn } else { !row.added };
                if on == row.added || (on && row.unavailable.is_some()) { s.refresh_menu(); return; }
                row.added = on;
                s.emit(UiAction::SetApiModelAdded { provider, id, on });
                s.refresh_menu();
            });
        }

        /// A model row's disclosure: its context slider and price, shown or hidden in place while the menu stays open.
        #[unsafe(method(toggleApiDetail:))]
        fn toggle_api_detail(&self, sender: &NSButton) {
            let index = sender.tag() as usize;
            let open = sender.state() == objc2_app_kit::NSControlStateValueOn;
            with_state(move |s| {
                let Some((_, provider, id)) = s.api_rows.models.get(index).cloned() else { return };
                if open { s.api_expanded.insert((provider, id)); } else { s.api_expanded.remove(&(provider, id)); }
                if let Some((_, items)) = s.api_rows.details.get(index) {
                    for item in items { item.setHidden(!open); }
                }
            });
        }

        /// A context slider: the label follows the knob; the choice goes to the app when the knob is let go (or set
        /// by keyboard or accessibility), not on every step of a drag.
        #[unsafe(method(apiContextSlider:))]
        fn api_context_slider(&self, sender: &objc2_app_kit::NSSlider) {
            let index = sender.tag() as usize;
            let stop = sender.integerValue().max(0) as usize;
            let dragging = objc2_app_kit::NSApplication::sharedApplication(MainThreadMarker::from(self)).currentEvent()
                .is_some_and(|e| matches!(e.r#type(), objc2_app_kit::NSEventType::LeftMouseDragged | objc2_app_kit::NSEventType::LeftMouseDown));
            with_state(move |s| {
                let Some(Some((_, field, steps))) = s.api_rows.sliders.get(index) else { return };
                field.setStringValue(&util::ns(&menu::slider_label(steps, stop)));
                let tokens = steps[stop.min(steps.len() - 1)];
                let Some((_, provider, id)) = s.api_rows.models.get(index).cloned() else { return };
                if dragging { return; }
                let Some(row) = s.api.models.iter_mut().find(|m| m.provider == provider && m.id == id) else { return };
                let Some(detail) = row.detail.as_mut().filter(|d| d.context != tokens) else { return };
                detail.context = tokens;
                s.emit(UiAction::SetApiModelContext { provider, id, tokens });
            });
        }

        /// A model's thinking selector: the level goes to the app at once (it applies from the agent's next request).
        #[unsafe(method(apiThinking:))]
        fn api_thinking(&self, sender: &objc2_app_kit::NSSegmentedControl) {
            let index = sender.tag() as usize;
            let segment = sender.selectedSegment();
            with_state(move |s| {
                let Some(Some((_, levels))) = s.api_rows.thinking.get(index) else { return };
                let Some(level) = usize::try_from(segment).ok().and_then(|i| levels.get(i)).cloned() else { return };
                let Some((_, provider, id)) = s.api_rows.models.get(index).cloned() else { return };
                let Some(row) = s.api.models.iter_mut().find(|m| m.provider == provider && m.id == id) else { return };
                let Some(detail) = row.detail.as_mut().filter(|d| d.thinking != level) else { return };
                detail.thinking = level.clone();
                s.emit(UiAction::SetApiModelThinking { provider, id, level });
            });
        }

        /// [menu lane] The built-in engine row's disclosure: its context slider and thinking, in place.
        #[unsafe(method(toggleEngineDetail:))]
        fn toggle_engine_detail(&self, sender: &NSButton) {
            let open = sender.state() == objc2_app_kit::NSControlStateValueOn;
            with_state(move |s| {
                for item in &s.api_rows.engine_detail.1 { item.setHidden(!open); }
                let key = (menu::LOCAL_DETAIL.0.to_string(), menu::LOCAL_DETAIL.1.to_string());
                if open { s.api_expanded.insert(key); } else { s.api_expanded.remove(&key); }
            });
        }

        /// [menu lane] The built-in engine's context slider: the label follows the knob; the stop goes to the app when
        /// let go (a running local agent restarts inside the new window).
        #[unsafe(method(engineContextSlider:))]
        fn engine_context_slider(&self, sender: &objc2_app_kit::NSSlider) {
            let stop = sender.integerValue().max(0) as usize;
            let dragging = objc2_app_kit::NSApplication::sharedApplication(MainThreadMarker::from(self)).currentEvent()
                .is_some_and(|e| matches!(e.r#type(), objc2_app_kit::NSEventType::LeftMouseDragged | objc2_app_kit::NSEventType::LeftMouseDown));
            with_state(move |s| {
                let Some((_, field, steps)) = &s.api_rows.engine_slider else { return };
                field.setStringValue(&util::ns(&menu::slider_label(steps, stop)));
                let tokens = steps[stop.min(steps.len() - 1)];
                if dragging || menu::engine_budget(steps, s.settings_value.engine_context) == tokens { return; }
                s.settings_value.engine_context = Some(tokens);
                s.emit(UiAction::SetEngineContext(tokens));
            });
        }

        #[unsafe(method(chooseBackgroundModel:))]
        fn choose_background_model(&self, sender: &AnyObject) {
            let sender = MainOnly(sender.retain());
            with_state(move |s| background_picker::stage(s, &sender.0));
        }

        #[unsafe(method(resolvePicker:))]
        fn resolve_picker(&self, sender: &NSButton) {
            let sender = sender.retain();
            with_state(move |s| background_picker::resolve(s, &sender));
        }

        /// Background Tasks ▸ Model ▸ a provider's disclosure (or a press on its row): its models show or hide in place.
        #[unsafe(method(toggleBackgroundProvider:))]
        fn toggle_background_provider(&self, sender: &NSButton) {
            let open = sender.state() == objc2_app_kit::NSControlStateValueOn;
            let sender = sender.retain();
            with_state(move |s| background_picker::toggle(s, &sender, open));
        }

        /// Background Tasks ▸ Model ▸ the chosen model's thinking selector: its level for background jobs, at once.
        #[unsafe(method(backgroundEffort:))]
        fn background_effort(&self, sender: &objc2_app_kit::NSSegmentedControl) {
            let sender = sender.retain();
            with_state(move |s| background_picker::level_picked(s, &sender));
        }

        /// Inference Engine ▸ Thinking for the local model.
        #[unsafe(method(engineThinking:))]
        fn engine_thinking(&self, sender: &objc2_app_kit::NSSegmentedControl) {
            let segment = sender.selectedSegment();
            with_state(move |s| {
                let Some(level) = usize::try_from(segment).ok().and_then(|i| crate::model::LOCAL_THINKING.get(i)).map(|l| l.to_string()) else { return };
                if s.settings_value.engine_thinking == level { return; }
                s.settings_value.engine_thinking = level.clone();
                s.emit(UiAction::SetEngineThinking(level));
            });
        }

        /// [providers] Add Model's search field: the provider's list filters as Toby types.
        #[unsafe(method(apiModelSearch:))]
        fn api_model_search(&self, sender: &objc2_app_kit::NSSearchField) {
            let index = sender.tag() as usize;
            let query = sender.stringValue().to_string();
            with_state(move |s| {
                let Some(provider) = s.api.providers.get(index).map(|p| p.id.clone()) else { return };
                menu::filter_picker(&s.api_rows, &provider, &query);
                s.menu_filtered = true;
            });
        }

        /// [providers] Background Tasks ▸ Model ▸ Add Model…: the menu closes, then Agent ▸ Model opens on its own under the menu
        /// bar item (a default-mode timer fires only once the menu's tracking has ended).
        #[unsafe(method(openAgentModels:))]
        fn open_agent_models(&self, _sender: &AnyObject) {
            with_state(|s| {
                s.menu.cancelTracking();
                if !s.live() { s.agent_models_requested = true; return; }
                unsafe {
                    NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(0.0, &s.controller, sel!(popUpAgentModels:), None, false);
                }
            });
        }

        /// `heimdall-ui-demo --submenus-left`: the next step inside the open menu.
        #[unsafe(method(submenusLeftStep:))]
        fn submenus_left_step(&self, _timer: &NSTimer) {
            #[cfg(feature = "lab")]
            submenus_left::check::step();
        }

        /// `heimdall-ui-demo --menu-live`: the next step inside the open menu.
        #[unsafe(method(menuLiveStep:))]
        fn menu_live_step(&self, _timer: &NSTimer) {
            #[cfg(feature = "lab")]
            menu_live::step();
        }

        #[unsafe(method(popUpAgentModels:))]
        fn pop_up_agent_models(&self, _timer: &NSTimer) {
            let Some((menu, button)) = with_state_now(|s| {
                let target = s.target();
                let menu = menu::agent_model_menu(s, Some(&target), s.mtm);
                menu.setDelegate(Some(ProtocolObject::from_ref(&*s.controller)));
                s.menu_open = true;
                (menu, s.status_item.as_ref().and_then(|i| i.button(s.mtm)))
            }) else { return };
            let Some(button) = button else { return };
            // Where the status menu itself opens, under the helmet; blocks until it closes.
            let height = button.bounds().size.height;
            menu.popUpMenuPositioningItem_atLocation_inView(None, objc2_foundation::NSPoint::new(0.0, height + 4.0), Some(&button));
            // The pop-up closed: an unconfirmed click in it switches nothing and does not come back in the menu.
            // Its build took over the model rows the status menu syncs: the status menu is built again.
            with_state(|s| { s.menu_open = false; s.pending_choice = None; s.menu_stale = true; });
        }

        /// Connect <provider>… / Sign In Again…: the browser sign-in starts and the panel shows its code.
        #[unsafe(method(connectProvider:))]
        fn connect_provider(&self, sender: &objc2_app_kit::NSMenuItem) {
            let index = sender.tag() as usize;
            with_state(move |s| s.show_sign_in_panel(index));
        }

        /// Add Provider ▸ Local Splash Engine: it joins On This Mac and Providers; the agent's model stays (28 Oct
        /// 17:26: this turned the engine on and made its model the agent's, which then waited for a 27B to load).
        #[unsafe(method(addBuiltInEngine:))]
        fn add_built_in_engine(&self, _sender: &objc2_app_kit::NSMenuItem) {
            with_state(|s| {
                s.settings_value.engine_added = true;
                s.emit(UiAction::AddBuiltInEngine);
            });
            // The menu stays open: the provider moves between Add Provider and Providers in place, once the press that
            // asked for it has left the row it replaces.
            with_state_after_event(|s| s.rebuild_whole_agent_models());
        }

        /// Providers ▸ Local Splash Engine ▸ Remove.
        #[unsafe(method(removeBuiltInEngine:))]
        fn remove_built_in_engine(&self, _sender: &objc2_app_kit::NSMenuItem) {
            with_state(|s| {
                s.settings_value.engine_added = false;
                s.emit(UiAction::RemoveBuiltInEngine);
            });
            // The menu stays open: the provider moves between Add Provider and Providers in place, once the press that
            // asked for it has left the row it replaces.
            with_state_after_event(|s| s.rebuild_whole_agent_models());
        }

        /// Add Provider ▸ Claude Code subscription: the relay becomes the agent and leaves Add Provider.
        #[unsafe(method(claudeViaT3:))]
        fn claude_via_t3(&self, _sender: &objc2_app_kit::NSMenuItem) {
            // The Claude relay added as a provider (Settings::relay_added, docs/claude-relay.md): its row joins Agent ▸
            // Model's Cloud list and it leaves Add Provider; the agent keeps its model until Toby picks the relay there.
            with_state(|s| {
                s.settings_value.relay_added = true;
                s.emit(UiAction::ClaudeViaT3);
            });
            // The menu stays open, as for the built-in engine: the row leaves Add Provider once the press has left it.
            with_state_after_event(|s| s.rebuild_whole_agent_models());
        }

        /// Local Splash Engine ▸ Licence…: the model's bundled licence text; outside the app bundle, nothing.
        #[unsafe(method(openModelLicence:))]
        fn open_model_licence(&self, sender: &objc2_app_kit::NSMenuItem) {
            let index = sender.tag() as usize;
            with_state(move |s| {
                let Some((_, file)) = s.engine.models.get(index).and_then(|m| provider_rows::model_licence(&m.id)) else { return };
                if !s.live() { return; }
                let bundle = objc2_foundation::NSBundle::mainBundle();
                let (Some(resources), path) = (bundle.resourcePath(), bundle.bundlePath()) else { return };
                let Some(file) = provider_rows::licence_path(std::path::Path::new(&path.to_string()), std::path::Path::new(&resources.to_string()), file) else { return };
                let url = objc2_foundation::NSURL::fileURLWithPath(&util::ns(&file.to_string_lossy()));
                objc2_app_kit::NSWorkspace::sharedWorkspace().openURL(&url);
            });
        }

        /// The panel's Use API Key…: stop the sign-in and take a pasted key instead.
        #[unsafe(method(providerUseKey:))]
        fn provider_use_key(&self, _sender: &AnyObject) {
            with_state(|s| {
                let Some(provider) = s.key_panel.as_ref().map(|p| p.provider.clone()) else { return };
                s.emit(UiAction::CancelProviderLogin { provider });
                let clipboard = s.clipboard();
                if let Some(panel) = s.key_panel.as_mut() { panel.reset(clipboard.as_deref()); }
            });
        }

        /// The panel's Open Browser: the pending sign-in's page again; after a failure, Try Again restarts it.
        #[unsafe(method(providerLoginOpen:))]
        fn provider_login_open(&self, _sender: &AnyObject) {
            with_state(|s| {
                let Some(panel) = s.key_panel.as_mut() else { return };
                match panel.url.clone() {
                    Some(url) => s.open_url(&url),
                    None => {
                        let provider = panel.provider.clone();
                        panel.start_sign_in();
                        s.emit(UiAction::StartProviderLogin { provider });
                    }
                }
            });
        }

        #[unsafe(method(disconnectProvider:))]
        fn disconnect_provider(&self, sender: &objc2_app_kit::NSMenuItem) {
            let index = sender.tag() as usize;
            with_state(move |s| {
                let Some(p) = s.api.providers.get(index) else { return };
                s.emit(UiAction::DisconnectProvider { provider: p.id.clone() });
            });
        }

        #[unsafe(method(providerKeyConnect:))]
        fn provider_key_connect(&self, _sender: &AnyObject) {
            with_state(|s| {
                let Some(panel) = &s.key_panel else { return };
                let key = panel.key();
                let provider = panel.provider.clone();
                // [providers] A provider on Toby's own URL connects with the URL and (unless keyless) the key.
                if let Some(key_required) = panel.custom {
                    let url = panel.url();
                    if url.trim().is_empty() { panel.set_status(Some(("Enter the server's URL", true))); return; }
                    if key_required && key.trim().is_empty() { panel.set_status(Some(("Paste an API key", true))); return; }
                    panel.set_status(Some(("Checking…", false)));
                    panel.set_busy(true);
                    s.emit(UiAction::ConnectProviderEndpoint { provider, url, key });
                    return;
                }
                if key.trim().is_empty() { panel.set_status(Some(("Paste an API key", true))); return; }
                panel.set_status(Some(("Checking…", false)));
                panel.set_busy(true);
                s.emit(UiAction::ConnectProviderKey { provider, key });
            });
        }

        #[unsafe(method(providerKeyCancel:))]
        fn provider_key_cancel(&self, _sender: &AnyObject) {
            with_state(|s| {
                let Some((provider, mode)) = s.key_panel.as_ref().map(|p| (p.provider.clone(), p.mode)) else { return };
                if mode == provider_key::Mode::SignIn { s.emit(UiAction::CancelProviderLogin { provider }); }
                if let Some(panel) = &s.key_panel { panel.panel.close(); }
            });
        }

        #[unsafe(method(providerKeyConsole:))]
        fn provider_key_console(&self, _sender: &AnyObject) {
            with_state(|s| {
                let Some(provider) = s.key_panel.as_ref().map(|p| p.provider.clone()) else { return };
                // [menu lane] ElevenLabs is a speech provider, not in the API list: its keys page.
                let url = if provider == crate::speech_voice::ELEVENLABS { Some(crate::speech_voice::ELEVENLABS_KEYS_URL.to_string()) } else { s.api.provider(&provider).map(|p| p.console_url.clone()) };
                if let Some(url) = url { s.open_url(&url); }
            });
        }

        #[unsafe(method(chooseMicrophone:))]
        fn choose_microphone(&self, sender: &NSButton) {
            let index = sender.tag() as usize;
            with_state(move |s| {
                let Some((_, false, id)) = s.microphone_buttons.get(index).cloned() else { return };
                let Some(device) = s.microphones.devices.iter().find(|m| m.id == id).cloned() else { return };
                if !device.connected { s.refresh_menu(); return; }
                let primary = (cfg!(feature = "public") || !device.built_in).then(|| id.clone());
                if s.microphones.primary != primary || s.microphones.in_use.as_deref() != Some(id.as_str()) {
                    s.microphones.primary = primary;
                    s.microphones.in_use = Some(id.clone());
                    s.emit(UiAction::SelectMicrophone { id });
                }
                s.refresh_menu();
            });
        }

        #[unsafe(method(toggleMicrophone:))]
        fn toggle_microphone(&self, sender: &NSButton) {
            let index = sender.tag() as usize;
            with_state(move |s| {
                let Some((_, true, id)) = s.microphone_buttons.get(index).cloned() else { return };
                let on = !s.microphones.extras.contains(&id);
                if on { s.microphones.extras.push(id.clone()); } else { s.microphones.extras.retain(|e| e != &id); }
                s.emit(UiAction::SetMicrophoneOn { id, on });
                s.refresh_menu();
            });
        }

        /// App Audio ▸ a checkbox: record this app from now on, or stop tapping it.
        #[unsafe(method(toggleApp:))]
        fn toggle_app(&self, sender: &NSButton) {
            let index = sender.tag() as usize;
            with_state(move |s| {
                let Some((_, id)) = s.app_buttons.get(index).cloned() else { return };
                let Some(app) = s.app_audio.apps.iter_mut().find(|a| a.id == id) else { return };
                app.recorded = !app.recorded;
                let on = app.recorded;
                s.emit(UiAction::SetAppRecorded { id, on });
                s.refresh_menu();
            });
        }

        #[unsafe(method(reload:))]
        fn reload(&self, _sender: &AnyObject) {
            with_state(|s| { if !s.runtime_settings.pending_reload.is_empty() { s.emit(UiAction::Reload); } });
        }

        #[unsafe(method(openAgent:))]
        fn open_agent(&self, _sender: &AnyObject) {
            // ---- t3native ---- Heimdall T3's Debug Agent is the relay's T3 thread (`UiAction::OpenRelayThread`).
            with_state(|s| if crate::RELAY_ONLY { s.menu.cancelTracking(); s.emit(UiAction::OpenRelayThread) } else { s.show_agent() });
        }

        #[unsafe(method(chooseScreen:))]
        fn choose_screen(&self, sender: &NSButton) {
            let index = sender.tag() as usize;
            with_state(move |s| {
                let Some((_, choice)) = s.screen_buttons.get(index) else { return };
                let mut screen = s.runtime_settings.screen;
                match *choice {
                    menu::ScreenChoice::Resolution(r) => screen.resolution = r,
                    menu::ScreenChoice::Fps(fps) => screen.fps = fps,
                }
                if screen != s.runtime_settings.screen {
                    s.runtime_settings.screen = screen;
                    s.emit(UiAction::SetScreenRecording(screen));
                }
                s.refresh_menu();
            });
        }

        #[unsafe(method(openTranscript:))]
        fn open_transcript(&self, _sender: &AnyObject) {
            with_state(|s| s.show_transcript());
        }

        #[unsafe(method(openBugNotes:))]
        fn open_bug_notes(&self, _sender: &AnyObject) {
            with_state(|s| s.show_bug_notes());
        }

        #[unsafe(method(openSpeakers:))]
        fn open_speakers(&self, _sender: &AnyObject) {
            with_state(|s| s.show_speakers());
        }

        #[unsafe(method(toggleCaffeinated:))]
        fn toggle_caffeinated(&self, _sender: &AnyObject) {
            check_row_clicked(menu::CAFFEINATED_ROW);
        }

        #[unsafe(method(checkSparkle:))]
        fn check_sparkle(&self, sender: &objc2_app_kit::NSMenuItem) {
            session::check(sender);
        }

        /// Launch at Login's item action (`performActionForItemAtIndex`); a click goes through `check_row_clicked`.
        #[unsafe(method(toggleLaunchAtLogin:))]
        fn toggle_launch_at_login(&self, _sender: &AnyObject) {
            with_state(|s| s.toggle_launch_at_login());
        }
        /// Show Islands on Streams' item action; a click goes through `check_row_clicked`.
        #[unsafe(method(toggleIslandsOnStreams:))]
        fn toggle_islands_on_streams(&self, _sender: &AnyObject) {
            with_state(|s| s.toggle_islands_on_streams());
        }

        /// Camera ▸ Camera's item action (camera and gaze, night 1120); a click goes through `check_row_clicked`.
        #[unsafe(method(toggleCamera:))]
        fn toggle_camera(&self, _sender: &AnyObject) {
            with_state(|s| s.toggle_camera());
        }

        /// Camera ▸ Show Gaze's item action; a click goes through `check_row_clicked`.
        // ---- hands (n1122/gestures) ----
        #[unsafe(method(toggleHandBar:))]
        fn toggle_hand_bar(&self, _sender: &AnyObject) {
            with_state(|s| s.toggle_hand_bar());
        }
        // ---- end hands ----
        #[unsafe(method(toggleShowGaze:))]
        fn toggle_show_gaze(&self, _sender: &AnyObject) {
            with_state(|s| s.toggle_show_gaze());
        }

        /// Camera ▸ Eye Tracking's item action; a click goes through `check_row_clicked`.
        #[unsafe(method(toggleEyeTracking:))]
        fn toggle_eye_tracking(&self, _sender: &AnyObject) {
            with_state(|s| s.toggle_eye_tracking());
        }

        /// Camera ▸ Calibrate Gaze… (bug note 2026-11-20T17-12-13): the app starts the dots on the display he is on.
        #[unsafe(method(calibrateGaze:))]
        fn calibrate_gaze(&self, _sender: &AnyObject) {
            with_state(|s| s.emit(UiAction::CalibrateGaze));
        }

        /// Camera ▸ Reset Gaze Calibration (22 Nov): the app clears every stored calibration point.
        #[unsafe(method(resetGazeCalibration:))]
        fn reset_gaze_calibration(&self, _sender: &AnyObject) {
            with_state(|s| s.emit(UiAction::ResetGazeCalibration));
        }

        /// Camera ▸ a camera's radio row (its tag indexes `camera_buttons`).
        #[unsafe(method(chooseCamera:))]
        fn choose_camera(&self, sender: &AnyObject) {
            let index: isize = unsafe { objc2::msg_send![sender, tag] };
            with_state(move |s| s.choose_camera(index as usize));
        }

        /// Agent ▸ Control Apps' item action (night1111 computer control); a click goes through `check_row_clicked`.
        #[unsafe(method(toggleComputerControl:))]
        fn toggle_computer_control(&self, _sender: &AnyObject) {
            with_state(|s| s.toggle_computer_control());
        }

        /// Speaking ▸ Wake Sound's item action; a click goes through `check_row_clicked`.
        /// Shortcuts ▸ an action (its tag is the shortcut's id): the same as its key.
        #[unsafe(method(runShortcut:))]
        fn run_shortcut(&self, sender: &NSMenuItem) {
            let Some(s) = crate::shortcuts::Shortcut::from_id(sender.tag() as u32) else { return };
            if s == crate::shortcuts::Shortcut::Drawing {
                draw::still::chosen_in_menu();
            }
            if let Some(mtm) = MainThreadMarker::new() {
                shortcuts::run(s, mtm);
            }
        }

        #[unsafe(method(toggleIslandsShown:))]
        fn toggle_islands_shown(&self, _sender: &AnyObject) {
            with_state(|s| s.toggle_islands_shown());
        }

        /// Islands Display ▸ a row (night 1107).
        #[unsafe(method(selectIslandsDisplay:))]
        fn select_islands_display(&self, sender: &NSMenuItem) {
            let tag = sender.tag();
            with_state(move |s| s.select_islands_display(tag));
        }

        #[unsafe(method(toggleWakeSound:))]
        fn toggle_wake_sound(&self, _sender: &AnyObject) {
            with_state(|s| s.toggle_wake_sound());
        }

        // ---- night1130 accounts-routing ----
        /// Background Tasks ▸ All Background Tasks' item action; a click goes through `check_row_clicked`.
        #[unsafe(method(toggleBackgroundAll:))]
        fn toggle_background_all(&self, _sender: &NSMenuItem) {
            with_state(|s| s.toggle_background_all());
        }
        /// Agent ▸ Allowed Accounts ▸ an account (its tag is its row).
        #[unsafe(method(toggleAllowedAccount:))]
        fn toggle_allowed_account(&self, sender: &NSButton) {
            let index = sender.tag() as usize;
            with_state_after_event(move |s| s.toggle_allowed_account(index));
        }
        // ---- end night1130 accounts-routing ----
        /// Background Tasks ▸ a job's item action (its tag is the row); a click goes through `check_row_clicked`.
        #[unsafe(method(toggleBackgroundTask:))]
        fn toggle_background_task(&self, sender: &NSMenuItem) {
            let Some(task) = menu::background_task_from_row(sender.tag() as usize) else { return };
            with_state(move |s| s.toggle_background_task(task));
        }

        #[unsafe(method(quit:))]
        fn quit(&self, _sender: &AnyObject) {
            with_state(|s| { if let Some(w) = s.setup.as_mut() { w.closed(); } s.quit(); });
        }

        /// The updater's row (public edition): Check for Updates…, or Update to X… once one is offered.
        #[unsafe(method(updateRow:))]
        fn update_row(&self, _sender: &AnyObject) {
            with_state(|s| s.emit(UiAction::UpdateRow));
        }

        /// The next queued updater alert (`State::update_alert`), as a NON-modal window: during a modal session AppKit
        /// holds the status menu's actions, so Quit did nothing while the alert was up and the install tool gave up on
        /// the app quitting (VM finding P-01, 28 Oct; a timer-run modal still failed in the VM). One alert at a time.
        #[unsafe(method(showUpdateAlert:))]
        fn show_update_alert(&self, _timer: &NSTimer) {
            let mtm = self.mtm();
            let open = OPEN_ALERT.with(|a| a.borrow().is_some());
            let pending = PENDING_ALERTS.with(|q| !q.borrow().is_empty());
            if !should_show_update_alert(island::field::frontmost_allows_focus(), open, pending) {
                return;
            }
            let Some(alert) = PENDING_ALERTS.with(|q| q.borrow_mut().pop_front()) else { return };
            let panel = objc2_app_kit::NSAlert::new(mtm);
            panel.setMessageText(&util::ns(&alert.title));
            panel.setInformativeText(&util::ns(&alert.message));
            panel.addButtonWithTitle(&util::ns(if alert.offer { "Update" } else { "OK" }));
            if alert.offer {
                // Escape is Later: the alert has no close button.
                panel.addButtonWithTitle(&util::ns("Later")).setKeyEquivalent(&util::ns("\u{1b}"));
            }
            panel.layout();
            for (i, button) in panel.buttons().iter().enumerate() {
                unsafe {
                    button.setTarget(Some(self));
                    button.setAction(Some(sel!(updateAlertButton:)));
                }
                button.setTag(i as isize);
            }
            let window = panel.window();
            // Above Setup and other app windows, which open later at the same centre and hid it in the VM.
            window.setLevel(objc2_app_kit::NSFloatingWindowLevel);
            window.center();
            #[allow(deprecated)]
            NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
            window.makeKeyAndOrderFront(None);
            OPEN_ALERT.with(|a| *a.borrow_mut() = Some((panel, alert.offer)));
        }

        /// A button of the open updater alert: the offer's Update (tag 0) installs; every button closes it and shows
        /// the next queued alert.
        #[unsafe(method(updateAlertButton:))]
        fn update_alert_button(&self, sender: &NSButton) {
            let Some((panel, offer)) = OPEN_ALERT.with(|a| a.borrow_mut().take()) else { return };
            panel.window().orderOut(None);
            // Released on the next main-queue turn, never inside its own button's action (AppKit is still tracking it).
            let keep = MainOnly(panel);
            DispatchQueue::main().exec_async(move || drop(keep));
            if offer && sender.tag() == 0 {
                with_state(|s| s.emit(UiAction::InstallUpdate));
            }
            if PENDING_ALERTS.with(|q| !q.borrow().is_empty()) {
                unsafe {
                    NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                        0.0, self, sel!(showUpdateAlert:), None, false,
                    );
                }
            }
        }

        /// Engine Packages ▸ a capability option clicked.
        #[unsafe(method(chooseEngineOption:))]
        fn choose_engine_option(&self, sender: &NSMenuItem) {
            let tag = sender.tag();
            with_state_after_event(move |s| s.choose_engine_option(tag));
        }

        /// Engine Packages ▸ Refresh Engines (manifest rescan without restart or code execution).
        #[unsafe(method(refreshEnginePackages:))]
        fn refresh_engine_packages(&self, _sender: &NSMenuItem) {
            with_state_after_event(|s| s.emit(UiAction::RefreshEngines));
        }

        /// Engine Packages ▸ Open Engines Folder.
        #[unsafe(method(openEnginesFolder:))]
        fn open_engines_folder(&self, _sender: &NSMenuItem) {
            with_state(|s| s.emit(UiAction::OpenEnginesFolder));
        }

        /// Engine Packages ▸ Author Docs ▸ Protocol or capability doc.
        #[unsafe(method(openEngineDoc:))]
        fn open_engine_doc(&self, sender: &NSMenuItem) {
            let tag = sender.tag();
            with_state(move |s| {
                if let Some(action) = engine_packages::doc_action_for_tag(tag) {
                    s.emit(action);
                }
            });
        }

        /// Non-modal local code-trust approval alert for an unapproved custom engine executable.
        #[unsafe(method(showEngineApproval:))]
        fn show_engine_approval(&self, _timer: &NSTimer) {
            let mtm = self.mtm();
            if !island::field::frontmost_allows_focus() || OPEN_ENGINE_APPROVAL.with(|a| a.borrow().is_some()) { return }
            // A prompt queued before a rescan that changed, removed or began switching its package is dropped unshown:
            // an alert only ever names the content the catalog holds now.
            let Some(prompt) = PENDING_ENGINE_APPROVALS.with(|q| {
                let mut q = q.borrow_mut();
                while let Some(p) = q.pop_front() {
                    // Borrowed state (an AppKit re-entry): show it; Allow checks the live catalog again before emitting.
                    if with_state_now(|s| engine_packages::approval_is_live(&s.engine_packages, &p)).unwrap_or(true) { return Some(p) }
                }
                None
            }) else { return };
            let panel = objc2_app_kit::NSAlert::new(mtm);
            panel.setMessageText(&util::ns(&prompt.title));
            panel.setInformativeText(&util::ns(&prompt.message));
            panel.addButtonWithTitle(&util::ns("Allow & Switch"));
            panel.addButtonWithTitle(&util::ns("Cancel")).setKeyEquivalent(&util::ns("\u{1b}"));
            panel.layout();
            for (i, button) in panel.buttons().iter().enumerate() {
                unsafe {
                    button.setTarget(Some(self));
                    button.setAction(Some(sel!(engineApprovalButton:)));
                }
                button.setTag(i as isize);
            }
            let window = panel.window();
            window.setLevel(objc2_app_kit::NSFloatingWindowLevel);
            window.center();
            #[allow(deprecated)]
            NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
            window.makeKeyAndOrderFront(None);
            OPEN_ENGINE_APPROVAL.with(|a| *a.borrow_mut() = Some((panel, prompt)));
        }

        /// Handles Allow & Switch (tag 0) or Cancel (tag 1) on the local custom engine approval alert.
        #[unsafe(method(engineApprovalButton:))]
        fn engine_approval_button(&self, sender: &NSButton) {
            let Some((panel, prompt)) = OPEN_ENGINE_APPROVAL.with(|a| a.borrow_mut().take()) else { return };
            panel.window().orderOut(None);
            let keep = MainOnly(panel);
            DispatchQueue::main().exec_async(move || drop(keep));
            if sender.tag() == 0 {
                with_state(move |s| {
                    if let Some(action) = engine_packages::confirm_approval(&s.engine_packages, &prompt) {
                        s.emit(action);
                    }
                });
            }
            if PENDING_ENGINE_APPROVALS.with(|q| !q.borrow().is_empty()) {
                unsafe {
                    NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                        0.0, self, sel!(showEngineApproval:), None, false,
                    );
                }
            }
        }

        /// An open menu's look at the Apple event port (`apple_events`).
        #[unsafe(method(appleEventWatch:))]
        fn apple_event_watch(&self, _timer: &NSTimer) {
            apple_events::tick();
        }

        #[unsafe(method(quitFallback:))]
        fn quit_fallback(&self, _timer: &NSTimer) {
            terminate(self.mtm());
        }

        // The floating name entry's typed name.
        #[unsafe(method(voiceNameConfirm:))]
        fn voice_name_confirm(&self, _sender: &AnyObject) {
            with_state(|s| match s.name_entry.answer() {
                Some((speaker::Purpose::Voice(code), name)) => s.emit(UiAction::NameVoice { code, name }),
                None => {}
            });
        }

        #[unsafe(method(voiceNameCancel:))]
        fn voice_name_cancel(&self, _sender: &AnyObject) {
            with_state(|s| s.name_entry.close());
        }

        // [chrome] The transcript's "Who is Speaker 2?" sheet.
        #[unsafe(method(transcriptNameConfirm:))]
        fn transcript_name_confirm(&self, _sender: &AnyObject) {
            with_state(|s| {
                let named = s.transcript.as_mut().and_then(|t| t.finish_naming(true));
                if let Some((span, name)) = named {
                    s.emit(UiAction::NameTranscriptSpeaker { line_id: span.line_id, source: span.source, speaker: span.speaker, name });
                }
            });
        }

        #[unsafe(method(transcriptNameCancel:))]
        fn transcript_name_cancel(&self, _sender: &AnyObject) {
            with_state(|s| { if let Some(t) = s.transcript.as_mut() { t.finish_naming(false); } });
        }

        /// Ask Again on an ignored voice: it leaves the list and is prompted for the next time it is heard.
        #[unsafe(method(speakerUnignore:))]
        fn speaker_unignore(&self, sender: &NSButton) {
            let index = sender.tag() as usize;
            with_state(move |s| {
                let Some(known) = s.speakers_list.get(index).filter(|k| k.ignored) else { return };
                let id = known.id.clone();
                s.speakers_list.remove(index);
                s.emit(UiAction::UnignoreSpeaker { id });
                let (mtm, controller) = (s.mtm, s.controller.clone());
                if let Some(w) = &mut s.speakers {
                    w.show(&s.speakers_list, &controller, mtm);
                }
            });
        }

        /// A row's listen switch: on, Heimdall acts on that voice's requests until it is turned off.
        #[unsafe(method(speakerListen:))]
        fn speaker_listen(&self, sender: &NSButton) {
            let index = sender.tag() as usize;
            let on = sender.state() == objc2_app_kit::NSControlStateValueOn;
            let switch = sender.retain();
            with_state(move |s| {
                let Some(known) = s.speakers_list.get_mut(index).filter(|k| matches!(k.listen, Listen::On | Listen::Off)) else { return };
                known.listen = if on { Listen::On } else { Listen::Off };
                switch.setToolTip(Some(&util::ns(&speakers::listen_tip(&known.name, known.listen))));
                let id = known.id.clone();
                s.emit(UiAction::ListenToSpeaker { id, on });
            });
        }

        // Speakers window.
        #[unsafe(method(speakerRenamed:))]
        fn speaker_renamed(&self, sender: &NSTextField) {
            let index = sender.tag() as usize;
            let name = sender.stringValue().to_string().trim().to_string();
            with_state(move |s| {
                let Some(known) = s.speakers_list.get_mut(index) else { return };
                if name.is_empty() || name == known.name {
                    return;
                }
                known.name = name.clone();
                let id = known.id.clone();
                s.emit(UiAction::RenameSpeaker { id, name });
            });
        }

        #[unsafe(method(speakerEdit:))]
        fn speaker_edit(&self, sender: &NSButton) {
            let index = sender.tag() as usize;
            with_state(move |s| {
                if let Some(w) = &s.speakers {
                    w.edit(index);
                }
            });
        }

        /// Forget asks first (Vella confirms deletions with an NSAlert), as a sheet on the Speakers window.
        #[unsafe(method(speakerForget:))]
        fn speaker_forget(&self, sender: &NSButton) {
            let index = sender.tag() as usize;
            with_state(move |s| {
                let Some(known) = s.speakers_list.get(index) else { return };
                let Some(window) = s.speakers.as_ref().map(|w| w.window.clone()) else { return };
                let id = known.id.clone();
                let alert = speakers::forget_alert(&known.name, s.mtm);
                let handler = block2::RcBlock::new(move |response: NSModalResponse| {
                    if response != NSAlertSecondButtonReturn {
                        return;
                    }
                    let id = id.clone();
                    with_state(move |s| {
                        let Some(index) = s.speakers_list.iter().position(|k| k.id == id) else { return };
                        s.speakers_list.remove(index);
                        s.emit(UiAction::ForgetSpeaker { id });
                        let (mtm, controller) = (s.mtm, s.controller.clone());
                        if let Some(w) = &mut s.speakers {
                            w.show(&s.speakers_list, &controller, mtm);
                        }
                    });
                });
                alert.beginSheetModalForWindow_completionHandler(&window, Some(&handler));
            });
        }

        /// Allow ▸ Microphone row button: requests Microphone-only when undetermined, opens Microphone Settings when denied.
        #[unsafe(method(setupAllowMic:))]
        fn setup_allow_mic(&self, _sender: &AnyObject) {
            with_state(|s| {
                if s.options.fake_permissions {
                    s.set_permission(Permission::Microphone, PermissionState::Granted);
                    s.after_permissions_changed();
                    return;
                }
                match permissions::microphone() {
                    PermissionState::Denied => permissions::open_system_settings(Permission::Microphone),
                    PermissionState::Granted => s.after_permissions_changed(),
                    _ => {
                        permissions::request_at_launch(true, false, false);
                        s.after_permissions_changed();
                    }
                }
            });
        }

        // Setup window.
        #[unsafe(method(setupAllow:))]
        fn setup_allow(&self, _sender: &AnyObject) {
            with_state(|s| {
                if s.all_granted() {
                    return;
                }
                // Heimdall On is ordered at the click, before any dialog: an Off clicked while the permission
                // dialogs are up is newer and wins. The completion below carries no On/Off intent.
                if let Some(w) = s.setup.as_mut() { w.allow_clicked(); }
                s.emit(UiAction::SetupAllowed);
                if s.options.fake_permissions {
                    // Looks-only: grant every permission so the demo shows the finished state.
                    for permission in Permission::ALL {
                        s.set_permission(permission, PermissionState::Granted);
                    }
                    s.emit(UiAction::RequestSystemAudio);
                    s.after_permissions_changed();
                    return;
                }
                permissions::request_all(|| post_action(UiAction::RequestSystemAudio));
                s.after_permissions_changed();
            });
        }

        /// Continue: the next step (the home folder kept, the user's name…), or on the last page Start: Setup closes and
        /// the first-run greeting follows.
        #[unsafe(method(setupNext:))]
        fn setup_next(&self, _sender: &AnyObject) {
            with_state(|s| {
                let Some(advance) = s.setup.as_mut().map(|w| w.advance()) else { return };
                s.after_setup_advance(advance);
            });
        }

        /// Setup ▸ Coding Agents ▸ Leave as Is: the next step; nothing is touched.
        #[unsafe(method(setupLeaveHarnesses:))]
        fn setup_leave_harnesses(&self, _sender: &AnyObject) {
            with_state(|s| {
                let Some(advance) = s.setup.as_mut().map(|w| w.leave_harnesses()) else { return };
                s.after_setup_advance(advance);
            });
        }

        #[unsafe(method(setupVoicePreview:))]
        fn setup_preview_voice(&self, _sender: &NSButton) {
            with_state(|s| {
                if let Some(w) = s.setup.as_ref() {
                    w.preview_voice();
                }
                // Trigger live synthesis preview for the active Pokka/Phonon voice as well.
                let v = &s.speech_voice;
                if v.local.is_pokka() && !v.pokka_voice.is_empty() {
                    let act = crate::speech_voice::SpeechVoiceAction::SetPokkaVoice {
                        full: v.local == crate::speech_voice::LocalVoice::PokkaFull,
                        id: v.pokka_voice.clone(),
                    };
                    s.emit(UiAction::SpeechVoice(act));
                } else if !v.preset.is_empty() {
                    s.emit(UiAction::SpeechVoice(crate::speech_voice::SpeechVoiceAction::SetPreset(v.preset.clone())));
                }
            });
        }

        #[unsafe(method(setupVoicePack:))]
        fn setup_voice_pack(&self, sender: &objc2_app_kit::NSPopUpButton) {
            let index = sender.indexOfSelectedItem() as usize;
            with_state(move |s| {
                if let Some(w) = s.setup.as_mut() { w.browse_voice(index); }
            });
        }

        #[unsafe(method(setupActivateVoice:))]
        fn setup_activate_voice(&self, _sender: &NSButton) {
            with_state(|s| {
                let Some(w) = s.setup.as_mut() else { return };
                let key = w.pack_key().to_owned();
                w.voice_clicked();
                if key == "legacy" {
                    let preset = w.first_phonon();
                    let Some(name) = preset else { return };
                    speaking_menu::choose(s, crate::speech_voice::SpeechVoiceAction::SetPreset(name));
                    if let Some(w) = s.setup.as_mut() { w.set_voice(&s.speech_voice); }
                }
                let Some(row) = s.engine_packages.capabilities.iter().find(|r| r.capability == "speech") else { return };
                let Some(o) = row.options.iter().find(|o| o.id == key) else { return };
                let token = engine_packages::ChoiceToken { generation: 1, capability: row.capability.clone(),
                    option_id: o.id.clone(), expected_needs_approval: o.needs_approval, pin: o.pin.clone() };
                let tokens = std::collections::HashMap::from([(0, token)]);
                match engine_packages::resolve_token_click(&s.engine_packages, &tokens, 1, 0) {
                    engine_packages::ChoiceClick::Switch(action) => s.emit(action),
                    engine_packages::ChoiceClick::Approve(prompt) => s.engine_approval_alert(prompt),
                    engine_packages::ChoiceClick::Ignore => {}
                }
            });
        }

        /// Setup ▸ How should I sound? ▸ a voice: Phonon S with that preset, as Speaking's menu chooses it.
        #[unsafe(method(setupVoice:))]
        fn setup_voice(&self, sender: &NSButton) {
            let index = sender.tag() as usize;
            with_state(move |s| {
                if let Some(w) = s.setup.as_mut() { w.voice_clicked(); }
                if let Some(action) = s.setup.as_ref().and_then(|w| w.stock_action(index)) {
                    s.emit(action);
                    return;
                }
                let Some(action) = s.setup.as_ref().and_then(|w| w.voice_action(index)) else { return };
                speaking_menu::choose(s, action);
                let voice = s.speech_voice.clone();
                if let Some(w) = s.setup.as_mut() { w.set_voice(&voice); }
            });
        }

        /// Setup ▸ Customise me ▸ a mark: the mark, and the name and voice that follow it (`setup::mark_choice`), applied
        /// at once as Personalise's grid and Speaking's menu apply them.
        #[unsafe(method(setupMark:))]
        fn setup_mark(&self, sender: &NSButton) {
            let index = sender.tag() as usize;
            with_state(move |s| {
                let actions = s.setup.as_mut().map(|w| w.choose_mark(index)).unwrap_or_default();
                for action in actions {
                    match action {
                        UiAction::Identity(change) => personalise::apply(s, change),
                        UiAction::SpeechVoice(change) => speaking_menu::choose(s, change),
                        other => s.emit(other),
                    }
                }
                s.sync_setup();
            });
        }

        /// A tile that only shows the choice (listening's This Mac): nothing to do.
        #[unsafe(method(setupNothing:))]
        fn setup_nothing(&self, _sender: &AnyObject) {}

        /// Setup ▸ How should I listen? ▸ the decider's precision: chosen; Continue applies it.
        #[unsafe(method(setupDecider:))]
        fn setup_decider(&self, sender: &objc2_app_kit::NSSegmentedControl) {
            let segment = sender.selectedSegment();
            with_state(move |s| {
                let Some(w) = s.setup.as_mut() else { return };
                match w.decider_option_at(segment) {
                    Some(index) => w.choose_decider(index),
                    None => w.choose_decider(usize::MAX),
                }
            });
        }

        #[unsafe(method(setupBack:))]
        fn setup_back(&self, _sender: &AnyObject) {
            with_state(|s| { if let Some(w) = s.setup.as_mut() { w.back() } s.report_setup_step(); });
        }

        #[unsafe(method(setupSkip:))]
        fn setup_skip(&self, _sender: &AnyObject) {
            with_state(|s| {
                let Some(advance) = s.setup.as_mut().map(|w| w.skip()) else { return };
                s.after_setup_advance(advance);
            });
        }

        /// Home ▸ Choose…: a folder picker on the Setup window (folders only; New Folder allowed).
        #[unsafe(method(setupChooseHome:))]
        fn setup_choose_home(&self, _sender: &AnyObject) {
            with_state(|s| {
                let Some(window) = s.setup.as_ref().map(|w| w.window.clone()) else { return };
                if !s.live() { return; }
                let panel = objc2_app_kit::NSOpenPanel::openPanel(s.mtm);
                panel.setCanChooseDirectories(true);
                panel.setCanChooseFiles(false);
                panel.setCanCreateDirectories(true);
                panel.setAllowsMultipleSelection(false);
                panel.setPrompt(Some(&util::ns("Choose")));
                let home = s.setup_home.home.to_string_lossy().into_owned();
                let url = objc2_foundation::NSURL::fileURLWithPath(&util::ns(&home));
                panel.setDirectoryURL(Some(&url));
                let chosen = panel.clone();
                let handler = block2::RcBlock::new(move |response: objc2_app_kit::NSModalResponse| {
                    if response != objc2_app_kit::NSModalResponseOK { return; }
                    let Some(path) = chosen.URL().and_then(|u| u.path()) else { return };
                    let path = std::path::PathBuf::from(path.to_string());
                    with_state(move |s| s.emit(UiAction::ChooseHome(path)));
                });
                panel.beginSheetModalForWindow_completionHandler(&window, &handler);
            });
        }

        #[unsafe(method(setupConfirmMove:))]
        fn setup_confirm_move(&self, _sender: &AnyObject) {
            with_state(|s| s.emit(UiAction::ConfirmHomeMove));
        }

        /// Providers ▸ a tile clicked: selects the provider (shows its card + guidance without auto-downloading weights
        /// for `This Mac`; Toby, 24 Dec 01:55). Clicking a card row's action button (`setupProviderAction:`) runs it.
        #[unsafe(method(setupProvider:))]
        fn setup_provider(&self, sender: &NSButton) {
            let Some(choice) = ProviderChoice::ALL.get(sender.tag() as usize).copied() else { return };
            let kinds = with_state_now(move |s| {
                if let Some(w) = s.setup.as_mut() { w.choose_provider(choice); }
                match choice.menu_action() {
                    // Selecting "This Mac" shows the local-model recommendations & agent prompt first — never downloads weights unasked.
                    ProviderAction::Engine => {}
                    // Claude Code: the relay, with T3 Code installed when missing and connected (the click is the consent).
                    ProviderAction::ClaudeViaT3 => {
                        s.emit(UiAction::ClaudeViaT3);
                        if !s.setup_t3.ready() {
                            s.claude_waits_for_t3 = true;
                            if !matches!(s.setup_t3.install, T3Install::Working(_)) { s.emit(UiAction::InstallT3); }
                        } else if !s.setup_t3.connect_allowed {
                            s.emit(UiAction::ConnectT3);
                        }
                    }
                    ProviderAction::Connect(id) => {
                        if let Some(index) = s.api.providers.iter().position(|p| p.id == id) { s.show_sign_in_panel(index) }
                    }
                    ProviderAction::CustomKinds => {
                        let target = s.target();
                        return s.live().then(|| provider_rows::custom_kinds_menu(&s.api, false, Some(&target), s.mtm)).flatten();
                    }
                }
                None
            }).flatten();
            if let Some(menu) = kinds {
                let height = sender.bounds().size.height;
                menu.popUpMenuPositioningItem_atLocation_inView(None, objc2_foundation::NSPoint::new(0.0, height + 4.0), Some(sender));
            }
        }

        /// Providers ▸ card row action button (e.g. "Use" for This Mac, "Sign In…", "Connect…"): explicit user confirmation.
        #[unsafe(method(setupProviderAction:))]
        fn setup_provider_action(&self, sender: &NSButton) {
            let Some(choice) = ProviderChoice::ALL.get(sender.tag() as usize).copied() else { return };
            let kinds = with_state_now(move |s| {
                if let Some(w) = s.setup.as_mut() { w.choose_provider(choice); }
                match choice.menu_action() {
                    ProviderAction::Engine => {
                        s.emit(UiAction::SetEngine(true));
                        if let Some(m) = s.engine.models.first().filter(|m| !m.ready() && m.download.is_none()) {
                            s.emit(UiAction::DownloadEngineModel { id: m.id.clone(), quant: m.quant.clone(), then_select: true });
                        }
                    }
                    ProviderAction::ClaudeViaT3 => {
                        s.emit(UiAction::ClaudeViaT3);
                        if !s.setup_t3.ready() {
                            s.claude_waits_for_t3 = true;
                            if !matches!(s.setup_t3.install, T3Install::Working(_)) { s.emit(UiAction::InstallT3); }
                        } else if !s.setup_t3.connect_allowed {
                            s.emit(UiAction::ConnectT3);
                        }
                    }
                    ProviderAction::Connect(id) => {
                        if let Some(index) = s.api.providers.iter().position(|p| p.id == id) { s.show_sign_in_panel(index) }
                    }
                    ProviderAction::CustomKinds => {
                        let target = s.target();
                        return s.live().then(|| provider_rows::custom_kinds_menu(&s.api, false, Some(&target), s.mtm)).flatten();
                    }
                }
                None
            }).flatten();
            if let Some(menu) = kinds {
                let height = sender.bounds().size.height;
                menu.popUpMenuPositioningItem_atLocation_inView(None, objc2_foundation::NSPoint::new(0.0, height + 4.0), Some(sender));
            }
        }

        /// T3 Code's button: Connect, Install & Connect (carries connect intent through install completion), or Download Page.
        #[unsafe(method(setupT3:))]
        fn setup_t3(&self, _sender: &AnyObject) {
            with_state(|s| {
                let t3 = s.setup_t3.clone();
                if t3.ready() {
                    s.emit(UiAction::ConnectT3);
                } else if matches!(t3.install, T3Install::Failed(_)) {
                    s.open_url(T3_DOWNLOAD_PAGE);
                } else {
                    s.claude_waits_for_t3 = true;
                    s.emit(UiAction::InstallT3);
                }
            });
        }

        /// ---- public-t3 ---- Connect T3 Code ▸ Open T3 Code (no agent account yet): T3 Code comes forward, where the
        /// user signs in to an agent (the same action as Debug Agent).
        #[unsafe(method(setupT3Options:))]
        fn setup_t3_options(&self, sender: &NSButton) {
            let tag = sender.tag();
            let popup = with_state_now(|s| {
                let o = &s.setup_t3.onboarding;
                if tag == 3 {
                    s.resume_t3 = true;
                    s.emit(UiAction::SetupT3Retry);
                    return None;
                }
                if tag == 4 {
                    if let Some(link) = &o.link { s.open_url(link); return None }
                }
                let mut entries = vec![];
                if tag == 2 {
                    for (id, name) in [("codex","Install or sign in to Codex"), ("claude","Sign in to installed Claude Code"), ("antigravity","Open installed Antigravity CLI")] {
                        if !o.routes.iter().any(|r| r.0.to_ascii_lowercase().starts_with(id)) {
                            entries.push((name.to_owned(),UiAction::SetupT3Login(id.into())));
                        }
                    }
                } else {
                    for (a,m,label) in &o.routes {
                        if tag == 4 {
                            entries.push((format!("Ask {label}"),UiAction::SetupT3Help(a.clone(),m.clone())));
                        } else {
                            entries.push((label.clone(),UiAction::SetupT3Pick{account:a.clone(),model:m.clone(),background:tag==1}));
                        }
                    }
                }
                let menu = NSMenu::new(s.mtm);
                s.setup_choices.clear();
                for (title,action) in entries {
                    let item = util::menu_item(&title, None, Some(sel!(setupT3Select:)), "", Some(&s.target()), s.mtm);
                    item.setTag(s.setup_choices.len() as isize);
                    s.setup_choices.push(action);
                    menu.addItem(&item);
                }
                Some(menu)
            }).flatten();
            if let Some(menu) = popup {
                menu.popUpMenuPositioningItem_atLocation_inView(None, objc2_foundation::NSPoint::new(0.0, sender.bounds().size.height + 4.0), Some(sender));
            }
        }

        #[unsafe(method(setupT3Select:))]
        fn setup_t3_select(&self, sender: &NSMenuItem) {
            let tag=sender.tag() as usize;
            with_state(move |s| {
                if let Some(action)=s.setup_choices.get(tag).cloned() {
                    if matches!(action,UiAction::SetupT3Help(..)) { s.resume_t3=true; }
                    s.emit(action);
                }
            });
        }

        #[unsafe(method(setupT3Account:))]
        fn setup_t3_account(&self, _sender: &AnyObject) {
            with_state(|s| s.emit(UiAction::OpenRelayThread));
        }

        /// ---- pub1204 custom ---- Connect T3 Code ▸ Your own model server: the Custom Provider panel (an
        /// OpenAI-compatible link and key), the same one the pickers' Custom Provider… opens.
        #[unsafe(method(setupCustom:))]
        fn setup_custom(&self, _sender: &AnyObject) {
            with_state(|s| {
                if let Some(index) = s.api.providers.iter().position(|p| p.id == background_picker::CUSTOM_PROVIDER_ID) {
                    s.show_sign_in_panel(index);
                }
            });
        }

        // ---- t3native ----
        /// Connect T3 Code ▸ a harness row (tag: its row, `pages::HARNESS_PICK` added for a click on its name): Write
        /// sends `UiAction::WriteHarnessMcp` and picks it; a name click only picks it (its by-hand command shows).
        #[unsafe(method(setupHarness:))]
        fn setup_harness(&self, sender: &NSButton) {
            let tag = sender.tag() as usize;
            with_state(move |s| {
                let Some(w) = s.setup.as_mut() else { return };
                if let Some(index) = tag.checked_sub(setup::HARNESS_PICK) { w.pick_harness(index); return; }
                if let Some(action) = w.write_harness(tag) { s.emit(action); }
            });
        }

        /// Arsenal's tiles: Add Arsenal or Use it (tag 0), Not now (1); Continue acts on the choice.
        #[unsafe(method(setupArsenal:))]
        fn setup_arsenal(&self, sender: &NSButton) {
            let add = sender.tag() == 0;
            with_state(move |s| {
                if let Some(w) = s.setup.as_mut() { w.choose_arsenal(add) }
            });
        }

        /// Setup ▸ Microphone ▸ the pop-up: the input chosen, as the menu's Microphone choice applies it.
        #[unsafe(method(setupMicrophone:))]
        fn setup_microphone(&self, _sender: &AnyObject) {
            with_state(|s| {
                if let Some(id) = s.setup.as_ref().and_then(|w| w.picked_microphone()) { s.emit(UiAction::SelectMicrophone { id }) }
            });
        }

        /// Welcome ▸ Let my agent set it up: the line to paste into a coding agent.
        #[unsafe(method(setupLetAgent:))]
        fn setup_let_agent(&self, _sender: &AnyObject) {
            if let Some(mtm) = MainThreadMarker::new() { setup::show_agent_line(mtm) }
        }

        /// Welcome ▸ Agent Setup Prompt checkbox row toggled.
        #[unsafe(method(setupPromptToggle:))]
        fn setup_prompt_toggle(&self, sender: &NSButton) {
            let index = sender.tag() as usize;
            with_state(move |s| {
                if let Some(w) = s.setup.as_mut() { w.toggle_prompt(index); }
            });
        }

        /// Welcome ▸ Copy Agent Setup Prompt to clipboard.
        #[unsafe(method(setupCopyPrompt:))]
        fn setup_copy_prompt(&self, _sender: &AnyObject) {
            with_state(|s| {
                if let Some(w) = s.setup.as_mut() { let _ = w.copy_prompt(); }
            });
        }

        /// T3 ▸ Copy Local Prompt (always includes Muse Glimmer 1.5 + Splash regardless of Welcome checkboxes).
        #[unsafe(method(setupCopyLocalPrompt:))]
        fn setup_copy_local_prompt(&self, _sender: &AnyObject) {
            with_state(|s| {
                if let Some(w) = s.setup.as_mut() { let _ = w.copy_local_prompt(); }
            });
        }

        /// Voice ▸ Level-1 language pill clicked (filters Level-2 speakers to that language).
        #[unsafe(method(setupVoiceLang:))]
        fn setup_voice_lang(&self, sender: &NSButton) {
            let index = sender.tag() as usize;
            with_state(move |s| {
                let action = s.setup.as_mut().and_then(|w| w.choose_voice_lang(index));
                if let Some(act) = action {
                    speaking_menu::choose(s, act);
                    let voice = s.speech_voice.clone();
                    if let Some(w) = s.setup.as_mut() { w.set_voice(&voice); }
                }
            });
        }

        /// Voice ▸ Pokka Mini (tag 0) or Pokka Full (tag 1) card clicked.
        #[unsafe(method(setupPokkaPack:))]
        fn setup_pokka_pack(&self, sender: &NSButton) {
            let full = sender.tag() == 1;
            with_state(move |s| {
                let Some(action) = s.setup.as_mut().map(|w| w.choose_pokka_pack(full)) else { return };
                speaking_menu::choose(s, action);
                let voice = s.speech_voice.clone();
                if let Some(w) = s.setup.as_mut() { w.set_voice(&voice); }
            });
        }

        /// Voice ▸ Custom voice / Set up later: opens the custom TTS engine panel (or lets user configure later).
        #[unsafe(method(setupCustomVoice:))]
        fn setup_custom_voice(&self, _sender: &AnyObject) {
            with_state(|s| {
                let Some(mtm) = MainThreadMarker::new() else { return };
                let target: Retained<AnyObject> = Retained::into_super(Retained::into_super(s.controller.clone()));
                if s.key_panel.as_ref().is_none_or(|k| k.provider != crate::speech_voice::OWN_VOICE) {
                    s.key_panel = Some(provider_key::KeyPanel::new(
                        crate::speech_voice::OWN_VOICE,
                        crate::speech_voice::OWN_VOICE_NAME,
                        Some(false),
                        &target,
                        mtm,
                    ));
                }
                if let Some(panel) = s.key_panel.as_mut() {
                    panel.reset(None);
                    panel.panel.makeKeyAndOrderFront(None);
                }
            });
        }

        /// Getting ready ▸ a row's fix: its action (Retry, Download, Check Again) or the step to go back to.
        #[unsafe(method(setupReadyFix:))]
        fn setup_ready_fix(&self, sender: &NSButton) {
            let index = sender.tag() as usize;
            with_state(move |s| {
                let Some(fix) = s.setup.as_ref().and_then(|w| w.fix_at(index)) else { return };
                match fix {
                    ReadyFix::Action { action, .. } => s.emit(*action),
                    ReadyFix::Step { step, .. } => {
                        if let Some(w) = s.setup.as_mut() { w.go_to(step); }
                        s.report_setup_step();
                    }
                }
            });
        }

        /// Getting ready's phrase card ▸ its microphone fix (Retry, Choose…), shown only when the microphone failed.
        #[unsafe(method(setupPhraseFix:))]
        fn setup_phrase_fix(&self, _sender: &AnyObject) {
            with_state(|s| {
                let Some(fix) = s.setup.as_ref().and_then(|w| w.phrase_fix()) else { return };
                match fix {
                    ReadyFix::Action { action, .. } => s.emit(*action),
                    ReadyFix::Step { step, .. } => {
                        if let Some(w) = s.setup.as_mut() { w.go_to(step); }
                        s.report_setup_step();
                    }
                }
            });
        }

        /// Getting ready's phrase card ▸ Start without speaking: only while the microphone has failed.
        #[unsafe(method(setupStartSilent:))]
        fn setup_start_silent(&self, _sender: &AnyObject) {
            with_state(|s| {
                let Some(advance) = s.setup.as_mut().filter(|w| w.phrase_fix_offered()).map(|w| w.finish()) else { return };
                s.after_setup_advance(advance);
            });
        }

        /// The Camera step's tiles (camera and gaze, night 1120; personal edition): Allow Camera or Not now.
        #[unsafe(method(setupCamera:))]
        fn setup_camera(&self, sender: &NSButton) {
            let allow = sender.tag() == 0;
            #[cfg(not(feature = "public"))]
            with_state(move |s| {
                if let Some(w) = s.setup.as_mut() { w.choose_camera(allow) }
            });
            #[cfg(feature = "public")]
            let _ = allow;
        }

        /// Vella's tiles: Add Vella (the default) or Not now; Continue acts on the choice.
        #[unsafe(method(setupVella:))]
        fn setup_vella(&self, sender: &NSButton) {
            let add = sender.tag() == 0;
            with_state(move |s| {
                if let Some(w) = s.setup.as_mut() { w.choose_vella(add) }
            });
        }

        /// The menu's Home Folder…: Setup at its home step.
        #[unsafe(method(openPhonePairing:))]
        fn open_phone_pairing(&self, _sender: &AnyObject) { phone_pairing::request_phone_pairing(); }

        #[unsafe(method(openHomeFolder:))]
        fn open_home_folder(&self, _sender: &AnyObject) {
            with_state(|s| s.show_setup_at(Some(SetupStep::Home)));
        }

        #[unsafe(method(openSetup:))]
        fn open_setup(&self, _sender: &AnyObject) {
            with_state(|s| s.show_setup_at(Some(SetupStep::Welcome)));
        }

        #[unsafe(method(setupOpenSettings:))]
        fn setup_open_settings(&self, sender: &NSButton) {
            let index = sender.tag() as usize;
            with_state(move |s| {
                if s.options.fake_permissions {
                    return;
                }
                // System Audio Recording has no settings switch until macOS asked once: the app asks first.
                match Permission::ALL.get(index) {
                    Some(Permission::SystemAudio) => s.emit(UiAction::AskSystemAudio),
                    Some(permission) => permissions::open_system_settings(*permission),
                    None => {}
                }
            });
        }

        #[unsafe(method(setupPoll:))]
        fn setup_poll(&self, _timer: &NSTimer) {
            with_state(|s| s.poll_permissions());
        }


        /// [chrome] Support the Developer: the website, in the default browser.
        #[unsafe(method(supportDeveloper:))]
        fn support_developer(&self, _sender: &AnyObject) {
            if let Some(url) = objc2_foundation::NSURL::URLWithString(&util::ns(menu::SUPPORT_URL)) {
                objc2_app_kit::NSWorkspace::sharedWorkspace().openURL(&url);
            }
        }

        #[unsafe(method(showArchive:))]
        fn show_archive(&self, _sender: &AnyObject) {
            with_state(|s| s.emit(UiAction::ShowArchive));
        }

        #[unsafe(method(renderStep:))]
        fn render_step(&self, _timer: &NSTimer) {
            #[cfg(feature = "lab")]
            render::step();
        }
    }
);

impl Controller {
    pub(crate) fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        unsafe { msg_send![super(this), init] }
    }
}


/// A tile's click or accessibility press (main thread, inside the menu's tracking loop).
/// Everything the menu-bar item draws from: the crossed-out and red states, the tooltip (which carries the name the
/// image's accessibility description uses) and the configured mark (`helmet::mark_key`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StatusLook {
    pub(crate) hearing: bool,
    pub(crate) alerting: bool,
    pub(crate) tooltip: String,
    pub(crate) mark: u64,
}

/// Whether the menu-bar item must be drawn again: nothing drawn yet, or anything it shows changed.
pub(crate) fn status_needs_redraw(shown: Option<&StatusLook>, next: &StatusLook) -> bool {
    shown != Some(next)
}

/// The menu-bar item's tooltip: the assistant's name and what it is doing ("Heimdall · listening").
pub(crate) fn status_tooltip(name: &str, listen: &ListenState, alerting: bool) -> String {
    let what = match listen {
        _ if alerting => "needs attention",
        ListenState::Listening => "listening",
        ListenState::Paused => "off",
        ListenState::NeedsSetup => "setup needed",
        ListenState::Failed(_) => "stopped",
    };
    format!("{name} · {what}")
}

/// What a status-menu open does before its first frame: build it again (something reshaped it while it was closed),
/// or only sync its values in place (`menu::sync_tracking`, about 0.2 ms against a rebuild's 15–40 ms).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpenWork { Rebuild, Sync }

pub(crate) fn open_work(stale: bool) -> OpenWork {
    if stale { OpenWork::Rebuild } else { OpenWork::Sync }
}

/// Updates that lay the menu's rows as it is built, with no in-place sync for a shut menu: a closed menu is marked for
/// a rebuild. Personalisation lays its voice rows as it is built.
/// (`refresh_menu`'s values need no mark: every open syncs them.)
pub(crate) fn reshapes_closed_menu(update: &UiUpdate) -> bool {
    matches!(update, UiUpdate::SpeechVoice(_))
}

/// Whether a shut menu must be built before it shows: it was marked, it was never built, or its device and update
/// lists (`menu::ListShape`) differ from the build's, so rows and their tags match what it lists.
pub(crate) fn rebuild_needed(stale: bool, built: Option<&menu::ListShape>, now: &menu::ListShape) -> bool {
    stale || built != Some(now)
}

/// Whether a closing menu is marked for a build: only for what its open left in place (an unconfirmed model pick, a
/// Decider precision without Confirm, an armed trash, a search's filter). A plain look leaves it clean.
pub(crate) fn close_rebuilds(pending_choice: bool, decider_pending: bool, armed_trash: bool, filtered: bool) -> bool {
    pending_choice || decider_pending || armed_trash || filtered
}

/// Whether an engine update to a shut menu marks it for a build: the agent's picker moved between Providers and Add
/// Provider, This Mac's rows hold another model or window, or the Engine section's rows would be laid again
/// (`engine_section::relay`, by its shape). Its state, progress and cache figures follow in the open's sync. A menu
/// with no Engine section (Heimdall T3) has no shape to lay.
pub(crate) fn engine_relays(moved: bool, rows: bool, laid: Option<&engine_section::Shape>, engine: &EngineStatus, expanded: &std::collections::BTreeSet<(String, String)>) -> bool {
    moved || rows || laid.is_some_and(|l| *l != engine_section::shape(engine, &engine_section::armed(expanded)))
}

/// How soon after the status menu closes it is built again, when it needs one (its item's action, a window opening,
/// goes first).
pub(crate) const PREBUILD_AFTER_CLOSE: std::time::Duration = std::time::Duration::from_millis(600);

/// Whether the build after a close runs: the menu is still shut (no menu of Heimdall's on screen) and still needs it.
pub(crate) fn prebuilds(shown: bool, needed: bool) -> bool {
    !shown && needed
}

/// The status menu built again soon after a close (or a background update while shut) that left it needing one,
/// so its next open finds it clean and only syncs (`open_work`). Debounced via `PREBUILD_QUEUED`: at most one
/// pending prebuild at a time, never a loop.
fn prebuild_after_close() {
    static PREBUILD_QUEUED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if PREBUILD_QUEUED
        .compare_exchange(false, true, std::sync::atomic::Ordering::AcqRel, std::sync::atomic::Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let Ok(when) = dispatch2::DispatchTime::try_from(PREBUILD_AFTER_CLOSE) else {
        PREBUILD_QUEUED.store(false, std::sync::atomic::Ordering::Release);
        return;
    };
    let _ = DispatchQueue::main().after(when, || {
        PREBUILD_QUEUED.store(false, std::sync::atomic::Ordering::Release);
        with_state(|s| {
            if prebuilds(s.menu_open || menu_on_screen(s.mtm), s.needs_rebuild()) { s.rebuild_menu(); }
        });
    });
}

/// The log line for a menu open whose work held the main thread past one 60 Hz frame; `None` for a quick one.
pub(crate) fn slow_open_line(took: std::time::Duration, items: isize, work: OpenWork) -> Option<String> {
    let ms = took.as_secs_f64() * 1000.0;
    let did = match work { OpenWork::Rebuild => "rebuilt", OpenWork::Sync => "synced" };
    (took > std::time::Duration::from_micros(16_700)).then(|| format!("menu: open {did} {items} rows in {ms:.0} ms before its first frame"))
}

/// Whether one of Heimdall's menus is on screen (its window is visible).
fn menu_on_screen(mtm: MainThreadMarker) -> bool {
    NSApplication::sharedApplication(mtm).windows().iter().any(|w| w.isVisible() && w.class().name().to_string_lossy().contains("Menu"))
}

pub(crate) fn tile_clicked(index: usize) {
    let Some(tile) = Tile::ALL.get(index).copied() else { return };
    with_state(move |s| s.toggle_tile(tile));
}

/// The status line's Set Up…: the menu closes and Setup opens, as the native row did.
pub(crate) fn status_clicked() {
    // [chrome] The line also retries settings that did not apply (the old Reload row's job).
    with_state(|s| {
        // Only Set Up… leaves the menu (Setup is a window); a retry happens in place.
        match menu::status_click(s) {
            menu::StatusClick::Setup => {
                s.menu.cancelTracking();
                DispatchQueue::main().exec_async(|| with_state(|s| s.show_setup()))
            }
            menu::StatusClick::Retry => s.emit(UiAction::Reload),
            menu::StatusClick::Nothing => {}
        }
    });
}

/// [chrome] A double-click on an unidentified speaker in the transcript: ask who it is.
pub(crate) fn transcript_name_requested(span: transcript::SpeakerSpan) {
    with_state(move |s| {
        let (mtm, target) = (s.mtm, s.target());
        s.transcript_window().begin_naming(span, &target, mtm);
    });
}

/// A `CheckRow`'s click or accessibility press.
pub(crate) fn check_row_clicked(row: usize) {
    if row == menu::CAFFEINATED_ROW {
        with_state(|s| {
            if let Some(row) = &s.caffeinated_row {
                session::toggle();
                row.set_on(session::active());
            }
        });
    } else if row == menu::LOGIN_ROW {
        with_state(|s| s.toggle_launch_at_login());
    } else if row == menu::WAKE_SOUND_ROW {
        with_state(|s| s.toggle_wake_sound());
    } else if row == accounts_menu::ALL_BACKGROUND_ROW {
        with_state(|s| s.toggle_background_all()); // night1130 accounts-routing
    } else if let Some(task) = menu::background_task_from_row(row) {
        with_state(move |s| s.toggle_background_task(task));
    } else if row == menu::ISLANDS_SHOWN_ROW {
        with_state(|s| s.toggle_islands_shown());
    } else if row == menu::ISLANDS_ON_STREAMS_ROW {
        with_state(|s| s.toggle_islands_on_streams());
    } else if row == menu::COMPUTER_CONTROL_ROW {
        with_state(|s| s.toggle_computer_control()); // night1111 computer control
    } else if row == menu::CAMERA_ROW {
        with_state(|s| s.toggle_camera()); // camera and gaze (night 1120)
    } else if row == menu::SHOW_GAZE_ROW {
        with_state(|s| s.toggle_show_gaze()); // Show Gaze (bug note 2026-11-20T13-34-01)
    } else if row == menu::EYE_TRACKING_ROW {
        with_state(|s| s.toggle_eye_tracking()); // Eye Tracking (22 Nov)
    } else if row == menu::HAND_BAR_ROW {
        with_state(|s| s.toggle_hand_bar()); // hands (n1122/gestures)
    } else if let Some(section) = menu::section_from_row(row) {
        with_state(move |s| s.toggle_section(section));
    } else if let Some(picker) = menu::Picker::from_row(row) {
        with_state(move |s| s.toggle_add_provider(picker));
    }
}

/// Speaking ▸ Speed released (or stepped by accessibility): keep it and tell the app, which saves it and plays a
/// sample at that speed.
pub(crate) fn voice_speed_released(percent: u16) {
    with_state(move |s| {
        s.settings_value.voice_speed_percent = percent;
        s.emit(UiAction::SetVoiceSpeed(percent));
    });
}

/// Emits an action from a completion handler that may run on any thread.
fn post_action(action: UiAction) {
    DispatchQueue::main().exec_async(move || with_state(move |s| s.emit(action)));
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Local "14:05".
fn clock_now() -> String {
    let date = objc2_foundation::NSDate::now();
    let formatter = objc2_foundation::NSDateFormatter::new();
    formatter.setDateFormat(Some(&util::ns("HH:mm")));
    formatter.stringFromDate(&date).to_string()
}

#[cfg(test)]
mod quit_event_tests {
    use super::{should_terminate, NSApplicationTerminateReply as R};

    /// 5 Dec (macOS 27.2: no menu to click from outside): a quit event starts the menu's drained Quit once and waits;
    /// a second event while it drains starts nothing more; the drained Quit's own terminate goes through.
    #[test]
    fn a_quit_event_runs_the_drained_quit_once_and_only_its_end_terminates() {
        assert_eq!(should_terminate(false, false), (R::TerminateLater, true));
        assert_eq!(should_terminate(false, true), (R::TerminateLater, false));
        assert_eq!(should_terminate(true, false), (R::TerminateNow, false));
        assert_eq!(should_terminate(true, true), (R::TerminateNow, false));
    }
}

#[cfg(test)]
mod slow_open_tests {
    use std::time::Duration;

    /// A rebuild within one frame stays out of heimdall.log; a slower one says how long and how many rows.
    #[test]
    fn only_an_open_that_holds_the_first_frame_is_logged() {
        use super::OpenWork::{Rebuild, Sync};
        assert_eq!(super::slow_open_line(Duration::from_millis(9), 40, Rebuild), None);
        assert_eq!(super::slow_open_line(Duration::from_micros(16_700), 40, Rebuild), None);
        assert_eq!(super::slow_open_line(Duration::from_millis(42), 58, Rebuild).as_deref(),
            Some("menu: open rebuilt 58 rows in 42 ms before its first frame"));
        assert_eq!(super::slow_open_line(Duration::from_millis(20), 58, Sync).as_deref(),
            Some("menu: open synced 58 rows in 20 ms before its first frame"));
    }

    /// An open rebuilds only a menu something reshaped while it was shut; a clean one syncs its values in place.
    #[test]
    fn a_clean_open_syncs_and_a_marked_one_rebuilds() {
        assert_eq!(super::open_work(true), super::OpenWork::Rebuild);
        assert_eq!(super::open_work(false), super::OpenWork::Sync);
    }

    /// The build after a close runs only while the menu stays shut and still needs it: a reopen within the delay
    /// does its own work, and a menu already clean is left alone.
    #[test]
    fn the_build_after_a_close_waits_for_a_shut_marked_menu() {
        assert!(super::prebuilds(false, true));
        assert!(!super::prebuilds(true, true), "open again: its own open did the work");
        assert!(!super::prebuilds(false, false), "already clean");
        assert!(super::PREBUILD_AFTER_CLOSE >= Duration::from_millis(300), "the clicked item's window opens first");
    }

    /// Bug note 2026-12-14T17-41-33 (opens at 00:50:53 and :54 both rebuilt 56 rows in 515 ms): a close after a
    /// plain look, a header fold or a switch flipped leaves the menu clean, so a reopen a second later only syncs; an
    /// unconfirmed pick, a Decider precision without Confirm, an armed trash or a search's filter still mark it.
    #[test]
    fn a_close_marks_the_menu_only_for_what_its_open_left_behind() {
        assert!(!super::close_rebuilds(false, false, false, false), "a plain look");
        assert_eq!(super::open_work(super::close_rebuilds(false, false, false, false)), super::OpenWork::Sync);
        assert!(super::close_rebuilds(true, false, false, false), "an unconfirmed model pick");
        assert!(super::close_rebuilds(false, true, false, false), "a Decider precision without Confirm");
        assert!(super::close_rebuilds(false, false, true, false), "an armed trash");
        assert!(super::close_rebuilds(false, false, false, true), "Add Model's search filtered rows");
    }

    /// A shut menu is built again only when marked, never built, or its device and update lists moved; otherwise the
    /// open syncs whatever values changed.
    #[test]
    fn a_shut_menu_rebuilds_only_when_marked_or_its_lists_moved() {
        let now = shape(&mics(&["builtin"], None, &[]), &apps(&[("com.apple.Music", false, false)]), None);
        assert!(!super::rebuild_needed(false, Some(&now), &now));
        assert!(super::rebuild_needed(true, Some(&now), &now), "marked");
        assert!(super::rebuild_needed(false, None, &now), "never built");
        let more = shape(&mics(&["builtin", "usb"], None, &[]), &apps(&[("com.apple.Music", false, false)]), None);
        assert!(super::rebuild_needed(false, Some(&now), &more), "a microphone arrived");
    }

    fn mic(id: &str) -> crate::Microphone {
        crate::Microphone { id: id.into(), name: format!("{id} mic"), connected: true, built_in: id == "builtin" }
    }

    fn mics(ids: &[&str], primary: Option<&str>, extras: &[&str]) -> crate::Microphones {
        crate::Microphones { devices: ids.iter().map(|i| mic(i)).collect(), primary: primary.map(Into::into),
            in_use: Some(primary.unwrap_or("builtin").into()), extras: extras.iter().map(|e| e.to_string()).collect() }
    }

    fn apps(list: &[(&str, bool, bool)]) -> crate::AppAudio {
        crate::AppAudio { apps: list.iter().map(|(id, playing, recorded)| crate::App { id: id.to_string(),
            name: id.rsplit('.').next().unwrap_or(id).into(), icon_path: None, playing: *playing, recorded: *recorded }).collect() }
    }

    fn shape(m: &crate::Microphones, a: &crate::AppAudio, update: Option<&crate::UpdateRow>) -> super::menu::ListShape {
        super::menu::list_shape(m, a, &crate::Cameras::default(), None, &crate::ScreenRecording::default(), &[(3456, 2234)], update, &crate::ApiProviders::default())
    }

    /// What changes many times a minute keeps the list shape (the open only syncs it); what adds, removes or moves a
    /// row changes it (that open rebuilds, so every row's tag names a device the menu lists: no stale action).
    #[test]
    fn routine_device_changes_keep_the_list_shape_and_new_rows_change_it() {
        let base_apps = [("com.apple.Music", false, false), ("com.hnc.Discord", false, true)];
        let base = shape(&mics(&["builtin", "usb"], None, &[]), &apps(&base_apps), None);
        // An app starting or stopping sound, a checkbox flipped, an extra microphone switched on: values only.
        let playing = shape(&mics(&["builtin", "usb"], None, &["usb"]), &apps(&[("com.apple.Music", true, true), ("com.hnc.Discord", false, true)]), None);
        assert_eq!(base, playing);
        // Recording's choice among the rows it offers: a check moves, no row comes or goes.
        let fps = super::menu::list_shape(&mics(&["builtin", "usb"], None, &[]), &apps(&base_apps), &crate::Cameras::default(), None,
            &crate::ScreenRecording { fps: 10, ..Default::default() }, &[(3456, 2234)], None, &crate::ApiProviders::default());
        assert_eq!(base, fps);
        // A new app heard, a microphone plugged in or out, the primary moved to USB: rows come, go or change role.
        assert_ne!(base, shape(&mics(&["builtin", "usb"], None, &[]), &apps(&[("com.apple.Music", false, false), ("com.apple.Safari", true, false), ("com.hnc.Discord", false, true)]), None));
        assert_ne!(base, shape(&mics(&["builtin", "usb", "airpods"], None, &[]), &apps(&base_apps), None));
        assert_ne!(base, shape(&mics(&["builtin"], None, &[]), &apps(&base_apps), None));
        assert_ne!(base, shape(&mics(&["builtin", "usb"], Some("usb"), &[]), &apps(&base_apps), None));
        // The updater's row is built, never synced: its offer arriving rebuilds.
        let offer = crate::UpdateRow { title: "Update to 0.2.3…".into(), enabled: true };
        assert_ne!(base, shape(&mics(&["builtin", "usb"], None, &[]), &apps(&base_apps), Some(&offer)));
    }

    /// Review of the open-work fix: Providers ▸ a provider ▸ Add Model is laid only as the menu is built, so a shut
    /// menu whose provider lists changed must be built again as it opens ("Loading models…" would stay, and its
    /// checkboxes' tags would name models it no longer lists). A model added or removed, or a selection, only moves a
    /// check or a model row the open's sync handles.
    #[test]
    fn a_provider_list_that_changes_reshapes_the_menu_and_a_check_does_not() {
        use crate::{ApiModelRow, ApiProviderRow, ApiProviders, ProviderAuth};
        let provider = ApiProviderRow { id: "anthropic".into(), name: "Anthropic".into(), icon: "anthropic".into(), console_url: String::new(),
            auth: ProviderAuth::Connected, notice: None, sign_in: false, custom_url: false, key_required: true, endpoint: None,
            group: Default::default(), key_fallback: false };
        let row = |id: &str, added: bool| ApiModelRow { provider: "anthropic".into(), id: id.into(), name: id.to_uppercase(), added, unavailable: None, detail: None };
        let shape = |api: &ApiProviders| super::menu::list_shape(&mics(&["builtin"], None, &[]), &apps(&[]), &crate::Cameras::default(), None,
            &crate::ScreenRecording::default(), &[(3456, 2234)], None, api);
        let loading = ApiProviders { providers: vec![provider.clone()], ..Default::default() };
        let filled = ApiProviders { catalog: vec![row("haiku", false), row("opus", false)], ..loading.clone() };
        let built = shape(&loading);
        let differs = |api: &ApiProviders| super::rebuild_needed(false, Some(&built), &shape(api));
        if crate::RELAY_ONLY {
            assert!(!differs(&filled), "Heimdall T3 lists no providers");
            return;
        }
        assert!(differs(&filled), "Loading models… filled");
        let from_filled = |api: &ApiProviders| super::rebuild_needed(false, Some(&shape(&filled)), &shape(api));
        assert!(from_filled(&ApiProviders { catalog: vec![row("haiku", false)], ..filled.clone() }), "a model left the list");
        assert!(from_filled(&ApiProviders { catalog_problem: Some("Anthropic unreachable".into()), catalog: vec![], ..filled.clone() }), "the list failed");
        let mut unusable = filled.clone();
        unusable.catalog[1].unavailable = Some("Needs a paid plan".into());
        assert!(from_filled(&unusable), "a row's reason is part of its title");
        let mut checking = filled.clone();
        checking.providers[0].auth = ProviderAuth::Checking;
        assert!(from_filled(&checking), "the provider's status line");
        // Values the open syncs: a model added from the list (its check and the model rows above), the selection.
        let added = ApiProviders { catalog: vec![row("haiku", true), row("opus", false)], models: vec![row("haiku", true)],
            selected: Some(("anthropic".into(), "haiku".into())), ..filled.clone() };
        assert!(!from_filled(&added));
    }

    /// An engine update to a shut menu: state, progress and cache figures leave it clean (the open syncs them); a
    /// precision that arrives on disk lays the Engine section's rows again, and the picker or This Mac's rows moving
    /// marks it as before. A menu with no Engine section (Heimdall T3) is never marked by its shape.
    #[test]
    fn engine_figures_leave_a_shut_menu_clean_and_new_rows_mark_it() {
        use crate::model::{EngineModel, EngineQuant, EngineState, EngineStatus};
        let quant = |q: &str, downloaded| EngineQuant { quant: q.into(), source: format!("repo:{q}"), downloaded, ..Default::default() };
        let engine = EngineStatus {
            state: EngineState::Ready, model_id: "m".into(), model_label: "M".into(), port: 8100,
            models: vec![EngineModel { id: "m".into(), label: "M".into(), quant: "4bit".into(), quants: vec![quant("4bit", true), quant("8bit", false)], ..Default::default() }],
            cache_used_bytes: Some(1 << 30), ..Default::default()
        };
        let none = std::collections::BTreeSet::new();
        let laid = super::engine_section::shape(&engine, &[]);
        let figures = EngineStatus { state: EngineState::Idle, cache_used_bytes: Some(3 << 30), ..engine.clone() };
        assert!(!super::engine_relays(false, false, Some(&laid), &figures, &none), "state and cache figures");
        let mut arrived = engine.clone();
        arrived.models[0].quants[1].downloaded = true;
        assert!(super::engine_relays(false, false, Some(&laid), &arrived, &none), "a precision on disk");
        assert!(super::engine_relays(true, false, Some(&laid), &figures, &none), "the picker moved");
        assert!(super::engine_relays(false, true, Some(&laid), &figures, &none), "This Mac's rows");
        assert!(!super::engine_relays(false, false, None, &arrived, &none), "no Engine section");
    }

    /// Voice rows change without `refresh_menu`, so a shut menu is marked for them; island-only
    /// updates leave a clean menu clean.
    #[test]
    fn voice_marks_a_shut_menu_and_island_updates_do_not() {
        use crate::UiUpdate;
        assert!(super::reshapes_closed_menu(&UiUpdate::SpeechVoice(Default::default())));
        assert!(!super::reshapes_closed_menu(&UiUpdate::SpeechLevel(500)));
        assert!(!super::reshapes_closed_menu(&UiUpdate::HeimdallSpeaking(true)));
    }
}

#[cfg(test)]
mod status_look_tests {
    use super::{status_needs_redraw, status_tooltip, StatusLook};
    use crate::model::ListenState;

    fn look(hearing: bool, alerting: bool, listen: &ListenState, mark: u64) -> StatusLook {
        StatusLook { hearing, alerting, tooltip: status_tooltip("Heimdall", listen, alerting), mark }
    }

    /// Idle CPU, 17 Nov: a health cue or echo that changes nothing shown leaves the menu bar alone; the first draw and
    /// every visible change (crossed out, red, tooltip, name, mark) still draw.
    #[test]
    fn the_menu_bar_item_draws_only_when_what_it_shows_changes() {
        let on = look(true, false, &ListenState::Listening, 1);
        assert!(status_needs_redraw(None, &on), "first draw");
        assert!(!status_needs_redraw(Some(&on), &on.clone()), "a repeated health cue");
        assert!(status_needs_redraw(Some(&on), &look(false, false, &ListenState::Paused, 1)), "listening off");
        assert!(status_needs_redraw(Some(&on), &look(true, true, &ListenState::Listening, 1)), "a held problem turns it red");
        assert!(status_needs_redraw(Some(&on), &look(true, false, &ListenState::Listening, 2)), "a new mark");
        let renamed = StatusLook { tooltip: status_tooltip("Ivy", &ListenState::Listening, false), ..on.clone() };
        assert!(status_needs_redraw(Some(&on), &renamed), "a new name");
        // Every source off keeps Listening but crosses the helmet out.
        assert!(status_needs_redraw(Some(&on), &StatusLook { hearing: false, ..on.clone() }));
    }
}

// ---- t3native ----
/// What the red pill's "open agent" (and Debug Agent) emits instead of opening the Agent window: Heimdall T3's relay
/// thread in T3 Code (parity gap 13, 21 Nov: the Agent window is Pi's, empty in Heimdall T3); `None` elsewhere.
pub(crate) fn open_agent_emits(t3: bool) -> Option<UiAction> {
    t3.then_some(UiAction::OpenRelayThread)
}
#[cfg(test)]
mod t3_open_agent_tests {
    #[test]
    fn the_red_pills_open_agent_opens_the_relay_thread_in_heimdall_t3() {
        assert_eq!(super::open_agent_emits(true), Some(crate::UiAction::OpenRelayThread));
        assert_eq!(super::open_agent_emits(false), None, "the other editions open the Agent window");
    }
}
// ---- end t3native ----

#[cfg(test)]
mod game_focus_defer_tests {
    use super::island::field::allow_front;
    use super::{should_open_setup_update, should_show_update_alert};

    #[test]
    fn update_alerts_and_setup_update_wait_for_non_game_foreground() {
        let game = allow_front(Some("Sikarugir"), None);
        let wine = allow_front(Some("Other"), Some("/Applications/Sikarugir.app/Contents/SharedSupport/wine/bin/wine"));
        let desktop = allow_front(Some("Finder"), None);

        assert!(!should_show_update_alert(game, false, true));
        assert!(!should_show_update_alert(wine, false, true));
        assert!(!should_show_update_alert(desktop, true, true));
        assert!(!should_show_update_alert(desktop, false, false));
        assert!(should_show_update_alert(desktop, false, true));

        assert!(!should_open_setup_update(game));
        assert!(!should_open_setup_update(wine));
        assert!(should_open_setup_update(desktop));
    }
}
