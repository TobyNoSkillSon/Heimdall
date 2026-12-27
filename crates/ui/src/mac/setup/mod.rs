//! Setup: one window, one step at a time with Back and Continue, drawn as the approved prototype
//! (`Projects/Heimdall/lab/setup-wizard`): Welcome, the user's name, a subscription or a local model, listening (Parakeet
//! and the decider's precision), the voice (Phonon S's presets), the four permissions with Allow All, the home folder,
//! T3 Code, the coding agents set to work without asking (public edition: Set Up or Leave as Is), Vella, any steps
//! other parts of Heimdall add (`extra_steps`), and Customise me, whose Start closes Setup (the first-run greeting).
//!
//! `kit` draws the pieces (tiles, cards, buttons, dots, the app tile); `pages` lays each step; `render` writes every
//! page and state offscreen at real size.

mod arsenal;
// Camera and gaze (personal edition, night 1120): Setup's Camera step.
#[cfg(not(feature = "public"))]
mod camera;
mod downloads;
mod microphone;
pub(crate) mod phrase;
pub(crate) mod prompt;
mod kit;
mod pages;
#[cfg(feature = "lab")]
mod render;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{sel, MainThreadOnly};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization as _, NSAppearanceNameDarkAqua, NSAutoresizingMaskOptions as Mask,
    NSBackingStoreType, NSView, NSWindow, NSWindowStyleMask, NSWindowTitleVisibility,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSSize};

use super::util::*;
use crate::identity::{Icon, Identity, IdentityAction};
use crate::model::*;
use crate::speech_voice::SpeechVoiceState;
use kit::{Dots, Pad};
use pages::*;
// ---- t3native ----
pub(crate) use pages::HARNESS_PICK;

#[cfg(feature = "lab")]
pub(crate) use render::{demo_decider, render};
// ---- t3native ----
#[cfg(all(feature = "lab", feature = "t3native"))]
pub(crate) use render::render_t3native;
// ---- public-t3 ---- the relay-only public edition's Connect T3 Code in every state (`heimdall-ui-demo --public-t3`).
#[cfg(all(feature = "lab", feature = "public", feature = "relay-only"))]
pub(crate) use render::render_public_t3;

/// `#win`: 780 × 648, resizable down to 640 × 520 (tight Apple proportions, zero clipping on 3-card T3 step).
pub(crate) const W: f64 = 780.0;
pub(crate) const H: f64 = 648.0;
pub(crate) const MIN: (f64, f64) = (640.0, 520.0);
/// `#titlebar` and `#footer`.
pub(crate) const TITLEBAR: f64 = 52.0;
pub(crate) const FOOTER: f64 = 68.0;
/// What a page has between them.
pub(crate) const PAGE_H: f64 = H - TITLEBAR - FOOTER;
/// `.page`'s side padding, and the cards' `max-width`.
pub(crate) const SIDE: f64 = 48.0;
pub(crate) const CARD: f64 = 760.0;

/// The Camera step's place among the extra pages (camera and gaze, night 1120).
#[cfg(not(feature = "public"))]
pub(crate) const CAMERA_EXTRA: usize = 100;

/// A step another part of Heimdall adds after the built-in ones: its page (`PAGE_H` tall, the window's width; resized
/// with the window).
pub struct ExtraStep {
    pub view: Retained<NSView>,
}

/// The place to append steps after Vella (the relay's fallback offer goes here). Their controls target `target`.
pub(crate) fn extra_steps(_target: &AnyObject, _mtm: MainThreadMarker) -> Vec<ExtraStep> {
    vec![]
}

/// "2.4 GB", "18 MB", "512 KB": a move's size.
pub(crate) fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    let mut value = bytes as f64 / 1000.0;
    let mut unit = 0;
    while value >= 1000.0 && unit + 1 < UNITS.len() {
        value /= 1000.0;
        unit += 1;
    }
    if bytes < 1000 {
        return format!("{bytes} bytes");
    }
    if value < 10.0 { format!("{value:.1} {}", UNITS[unit]) } else { format!("{value:.0} {}", UNITS[unit]) }
}

/// A path with the user's home folder as `~`.
pub(crate) fn tilde(path: &std::path::Path) -> String {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    match home.as_deref().and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// What a page is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PageKind {
    Builtin(SetupStep),
    Extra(usize),
}

/// What Continue does on the current page.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Advance {
    /// To the next page, after telling the app these (the home folder kept, a precision, the user's name…).
    Next(Vec<UiAction>),
    /// The last page: these, then Setup closes (and the app's first-run greeting follows `SetupDone`).
    Close(Vec<UiAction>),
    /// Nothing moves: the page shows why (a name that does not validate).
    Stay,
    /// These go to the app and the page stays until they finish (Vella's install).
    Wait(Vec<UiAction>),
}

/// The Name and Customise pages' Continue: the typed name sent when it is new and valid, nothing when it is empty or
/// unchanged, the reason when it would not validate (`personalise::commit`, the menu's own check).
pub(crate) fn leaving_name(identity: &Identity, field: super::personalise::Field, typed: &str) -> Result<Option<UiAction>, String> {
    if typed.trim().is_empty() {
        return Ok(None);
    }
    super::personalise::commit(identity, field, typed).map(|a| a.map(UiAction::Identity))
}

/// Start on Getting ready: every model downloaded and checked, and every readiness row green. Nothing reported yet
/// (the app has not sent its rows) is not ready.
pub(crate) fn start_allowed(downloads: &ModelDownloads, readiness: &SetupReadiness) -> bool {
    downloads.finished() && readiness.can_start()
}

/// Getting ready's row `index`, as the list draws it (`downloads::lines`): what its button does.
pub(crate) fn fix_at(downloads: &ModelDownloads, readiness: &SetupReadiness, index: usize) -> Option<ReadyFix> {
    downloads::lines(downloads, readiness).into_iter().nth(index).and_then(|(_, fix)| fix)
}

pub(crate) use crate::identity::{persona, PERSONAS};

/// What picking a mark on Customise sends, through the menu's own actions: the mark; its name, unless the name field
/// holds one the user typed (anything but empty or another mark's name is kept); its voice, unless the user picked a
/// voice on the Voice step (`voice_picked`), or Phonon S is not the voice, or its voice is not a mark's (chosen in the
/// menu: kept).
pub(crate) fn mark_choice(identity: &Identity, typed: &str, icon: &Icon, voice: &SpeechVoiceState, voice_picked: bool) -> Vec<UiAction> {
    let mut actions = vec![];
    if *icon != identity.icon {
        actions.push(UiAction::Identity(IdentityAction::SetIcon(icon.clone())));
    }
    let Some((name, preset)) = persona(icon) else { return actions };
    let typed = typed.trim();
    let own_name = !typed.is_empty() && !PERSONAS.iter().any(|(_, n, _)| *n == typed);
    if !own_name && identity.name != name {
        actions.push(UiAction::Identity(IdentityAction::SetName(name.into())));
    }
    let current = voice_chosen(voice);
    let follows = !voice_picked && current.is_some_and(|c| c.is_empty() || PERSONAS.iter().any(|(_, _, v)| *v == c));
    if follows && current != Some(preset) && voice_list(voice).iter().any(|p| p.name == preset) {
        actions.push(UiAction::SpeechVoice(crate::speech_voice::SpeechVoiceAction::SetPreset(preset.into())));
    }
    actions
}

/// Continue on the home page with nothing chosen yet and no move waiting: the folder shown is the choice.
pub(crate) fn leaving_home(home: &HomeState) -> Option<UiAction> {
    (home.needs_choice && home.pending.is_none()).then_some(UiAction::KeepHome)
}

/// Continue on the listening page: the precision picked there, when it is not the one in settings.
pub(crate) fn leaving_decider(decider: &DeciderStatus, choice: Option<&str>) -> Option<UiAction> {
    choice.filter(|c| *c != decider.chosen && decider.option(c).is_some_and(|o| o.present || decider.downloadable)).map(|c| UiAction::SetDeciderPrecision(c.to_string()))
}

/// The public wizard applies the precision here. Voice Continue starts the whole pipeline.
pub(crate) fn leaving_listening(decider: &DeciderStatus, choice: Option<&str>) -> Vec<UiAction> {
    leaving_decider(decider, choice).into_iter().chain((!cfg!(feature = "public")).then_some(UiAction::StartModelDownloads)).collect()
}

/// The precision the listening page shows chosen: the one picked there, else the one in settings, else 4-bit.
pub(crate) fn decider_checked(decider: &DeciderStatus, choice: Option<&str>) -> String {
    choice.map(str::to_string).or_else(|| (!decider.chosen.is_empty()).then(|| decider.chosen.clone())).unwrap_or_else(|| "4bit".into())
}

/// Continue on Allow with every permission already satisfied (Allow All hidden, so it can't be clicked) on a Mac where
/// setup was never requested: what Allow All sends, once, so the app records it and starts listening. With the grants
/// present no prompt appears. Nothing while one is missing (Allow All is the button), once Allow All was clicked, or
/// once setup was requested (Setup reopened later must not turn Heimdall back on).
pub(crate) fn leaving_permissions(all_granted: bool, mic_allowed: bool, allow_sent: bool, setup_requested: bool) -> Vec<UiAction> {
    if allow_sent || setup_requested {
        return vec![];
    }
    if all_granted {
        vec![UiAction::SetupAllowed, UiAction::RequestSystemAudio]
    } else if mic_allowed {
        vec![UiAction::SetupAllowed]
    } else {
        vec![]
    }
}

/// What Continue on Vella does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VellaLeave {
    /// Move on: Not now, Vella already here, an install running, or one that failed (its reason stays on the page).
    Next,
    /// Install with Homebrew and stay, the spinner on, until it finishes (then on) or fails (shown, then Continue).
    Install,
    /// No Homebrew: Vella's page opens and Setup moves on.
    OpenPage,
}

pub(crate) fn leaving_vella(vella: &VellaSetup, add: bool) -> VellaLeave {
    if !add || vella.found.is_some() || !matches!(vella.install, T3Install::Idle) {
        VellaLeave::Next
    } else if vella.brew {
        VellaLeave::Install
    } else {
        VellaLeave::OpenPage
    }
}

/// While Continue waits on Vella's install: `None` keeps waiting; `Some(true)` it finished, move on; `Some(false)` it
/// failed, stay with the reason.
pub(crate) fn vella_wait(vella: &VellaSetup) -> Option<bool> {
    match vella.install {
        T3Install::Working(_) => None,
        T3Install::Idle => Some(true),
        T3Install::Failed(_) => Some(false),
    }
}

/// Add Vella's default: chosen when Homebrew can install it, else Not now (Add would only open a web page).
pub(crate) fn vella_add_default(vella: &VellaSetup) -> bool {
    vella.brew
}

/// What Continue on Arsenal does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ArsenalLeave {
    /// Move on after telling the app these (Use it, or Not now while it was on).
    Next(Vec<UiAction>),
    /// Install with Homebrew and stay, the spinner on, until it is here (then Heimdall uses it) or fails.
    Install,
    /// No Homebrew: Arsenal's page opens and Setup moves on.
    OpenPage,
}

/// Continue on Arsenal with `add` (Add Arsenal or Use it) or Not now. Nothing installs any other way.
pub(crate) fn leaving_arsenal(a: &ArsenalSetup, add: bool) -> ArsenalLeave {
    match (add, &a.found, &a.install) {
        (false, _, _) => ArsenalLeave::Next(if a.on { vec![UiAction::SetArsenal(false)] } else { vec![] }),
        (true, Some(_), _) => ArsenalLeave::Next(if a.on { vec![] } else { vec![UiAction::SetArsenal(true)] }),
        (true, None, T3Install::Working(_) | T3Install::Failed(_)) => ArsenalLeave::Next(vec![]),
        (true, None, T3Install::Idle) if a.brew => ArsenalLeave::Install,
        (true, None, T3Install::Idle) => ArsenalLeave::OpenPage,
    }
}

/// Arsenal's default: Use it when it is already here (or on); otherwise Not now. Nothing is installed unless the user
/// picks Add Arsenal (Foster item 7, 3 Dec: Setup installed Arsenal before he knew what it was).
pub(crate) fn arsenal_add_default(a: &ArsenalSetup) -> bool {
    a.on || a.found.is_some()
}

/// Continue (titled Set Up) on Coding Agents while a harness still asks: set them all.
pub(crate) fn leaving_harnesses(harnesses: &HarnessSetup) -> Option<UiAction> {
    harnesses.pending().then_some(UiAction::SetHarnessAutonomy(true))
}

/// Whether Setup has the Coding Agents step: the public edition asks; the personal edition sets the harnesses itself
/// (Toby decided, 2 Nov; docs/harness-autonomy.md).
pub(crate) const HARNESS_STEP: bool = cfg!(feature = "public");

/// A provider tile's state, from what the menu knows (`provider_status`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ProviderStatus {
    /// Signed in, added, or (this Mac) in use.
    pub ready: bool,
    pub checking: bool,
    /// The provider's problem now, in its words.
    pub problem: Option<String>,
    /// This Mac: the engine's model, once it has one.
    pub model: Option<String>,
}

/// Each tile's state: the subscriptions from their sign-in, the Claude relay once added, this Mac while the engine is
/// in use. `api` is the menu's drawn copy (`model_choice::drawn`), with the relay and engine flags filled in.
pub(crate) fn provider_status(choice: ProviderChoice, api: &ApiProviders, engine: &EngineStatus) -> ProviderStatus {
    match choice.menu_action() {
        ProviderAction::Connect(id) => match api.provider(id).map(|p| &p.auth) {
            Some(ProviderAuth::Connected) => ProviderStatus { ready: true, ..Default::default() },
            Some(ProviderAuth::Problem(p)) => ProviderStatus { problem: Some(p.clone()), ..Default::default() },
            Some(ProviderAuth::Checking) => ProviderStatus { checking: true, ..Default::default() },
            _ => ProviderStatus::default(),
        },
        ProviderAction::ClaudeViaT3 => ProviderStatus { ready: api.relay_added || api.relay_on, ..Default::default() },
        ProviderAction::Engine => ProviderStatus {
            ready: super::provider_rows::engine_in_use(api, engine),
            model: (!engine.model_label.is_empty()).then(|| engine.model_label.clone()),
            ..Default::default()
        },
        ProviderAction::CustomKinds => {
            let auth = super::provider_rows::CUSTOM_KINDS.iter().filter_map(|(id, _)| api.provider(id).map(|p| &p.auth)).collect::<Vec<_>>();
            ProviderStatus {
                ready: auth.iter().any(|a| **a == ProviderAuth::Connected),
                problem: auth.iter().find_map(|a| match a { ProviderAuth::Problem(p) => Some(p.clone()), _ => None }),
                ..Default::default()
            }
        }
    }
}

/// The Return key's button: Allow All while permissions are missing, Leave as Is when that was the saved choice, else
/// Continue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReturnKey {
    Allow,
    Leave,
    Next,
}

// ---- t3native ----
/// Heimdall T3's page order from the built-in one: Providers goes and Connect T3 Code comes third, after Welcome and
/// Name (`SetupStep::T3NATIVE`). Both Personal and Public manual setup keep the full set of real screens
/// (including Files/Archive, Unified Listening, Voice + Custom/Later, Permissions & Mic, Arsenal, Vella, Customise, Ready;
/// Toby, 24 Dec 01:53).
pub(crate) fn t3native_flow<T>(pages: &mut Vec<(PageKind, T)>) {
    pages.retain(|(k, _)| *k != PageKind::Builtin(SetupStep::Providers));
    if let Some(i) = pages.iter().position(|(k, _)| *k == PageKind::Builtin(SetupStep::T3)) {
        let t3 = pages.remove(i);
        let at = pages.iter().position(|(k, _)| *k == PageKind::Builtin(SetupStep::Name)).map_or(0, |n| n + 1);
        pages.insert(at, t3);
    }
}

pub struct SetupWindow {
    pub window: Retained<NSWindow>,
    pages: Vec<(PageKind, Retained<NSView>)>,
    current: usize,
    /// The personal edition's Camera step (camera and gaze, night 1120); `None` in the public edition's flow.
    #[cfg(not(feature = "public"))]
    camera: Option<camera::CameraPage>,
    welcome: WelcomePage,
    name: NamePage,
    brain: BrainPage,
    listen: ListenPage,
    voice_page: VoicePage,
    pipeline_summary: Option<Retained<objc2_app_kit::NSTextField>>,
    allow_page: AllowPage,
    mic_page: microphone::MicPage,
    home_page: HomePage,
    t3_page: T3Page,
    harness_page: HarnessPage,
    vella_page: VellaPage,
    arsenal_page: arsenal::ArsenalPage,
    downloads_page: downloads::DownloadsPage,
    /// Getting ready's last card: the phrase the user says (`phrase`), and since when it is silent.
    phrase_card: phrase::PhraseCard,
    phrase_quiet_since: Option<std::time::Instant>,
    phrase_hearing: bool,
    custom: CustomPage,
    pub(crate) allow: Retained<Pad>,
    all_granted: bool,
    permissions: Vec<(Permission, PermissionState)>,
    pub(crate) home: HomeState,
    pub(crate) chosen: Option<ProviderChoice>,
    providers: Vec<(ProviderChoice, ProviderStatus)>,
    pub(crate) decider: DeciderStatus,
    pub(crate) decider_choice: Option<String>,
    pub(crate) voice: SpeechVoiceState,
    pub(crate) identity: Identity,
    pub(crate) harnesses: HarnessSetup,
    pub(crate) vella: VellaSetup,
    pub(crate) downloads: ModelDownloads,
    pub(crate) readiness: SetupReadiness,
    pub(crate) microphones: Microphones,
    /// The Microphone step's level meter, while that step is on screen and the microphone is allowed.
    meter: Option<microphone::Meter>,
    mic_allowed: bool,
    pub(crate) arsenal: ArsenalSetup,
    /// Add Arsenal (Use it) or Not now as clicked; `None`: the default (`arsenal_add_default`).
    arsenal_choice: Option<bool>,
    /// Continue started Arsenal's install: the page waits for it.
    arsenal_waiting: bool,
    /// Add Vella or Not now as clicked; `None`: the default (`vella_add_default`). Continue acts on it.
    vella_choice: Option<bool>,
    /// Continue started Vella's install: the page waits for it (`vella_wait`).
    vella_waiting: bool,
    /// The app recorded that setup was requested (`RuntimeSettings::setup_requested`).
    setup_requested: bool,
    /// Allow All was clicked, or Continue already sent what it sends (`leaving_permissions`).
    allow_sent: bool,
    /// When Allow All was clicked (`refocus_after`).
    allowed_at: Option<std::time::Instant>,
    /// The app active before the latest activation (`app_activated`).
    last_front: Option<String>,
    /// The watch for macOS's prompts while Setup shows (`prompt_tick`), and whether one was on screen at its last tick.
    prompt_watch: Option<Retained<objc2_foundation::NSTimer>>,
    prompt_up: bool,
    /// A voice was clicked on the Voice step: a mark's voice no longer replaces it (`mark_choice`).
    voice_picked: bool,
    /// Dynamic Copy Agent Setup Prompt state (Welcome & T3 local card).
    pub(crate) prompt: prompt::PromptBuilder,
    pub(crate) t3: T3Setup,
    // ---- t3native ---- The harness picked on Connect T3 Code (its command shows); `None`: `pages::harness_shown`'s.
    pub(crate) harness_picked: Option<String>,
    /// ---- public-t3 ---- Setup shows Connect T3 Code alone (`UiUpdate::ShowSetupUpdate`, an alpha.2 update): no Back,
    /// no dots, and its Done closes Setup.
    pub(crate) update_only: bool,
    back: Retained<Pad>,
    /// Subtle Skip button on optional stages (Voice, Providers/T3, Harnesses, Vella, Arsenal, Customise, Extra).
    skip_btn: Retained<Pad>,
    /// Coding Agents' Leave as Is, left of Set Up (Continue retitled) while a harness still asks.
    leave: Retained<Pad>,
    /// Welcome's Let my agent set it up, left of Set Up: the one line to paste into a coding agent (docs/setup.md).
    pub(crate) agent: Retained<Pad>,
    pub(crate) next: Retained<Pad>,
    dots: Retained<Dots>,
    footer: Retained<FlippedView>,
    mtm: MainThreadMarker,
}

/// The footer's buttons: 22 pt from the right edge, 10 pt apart.
const FOOTER_PAD: f64 = 22.0;
const BUTTON_GAP: f64 = 10.0;
const PRIMARY_MIN: f64 = 110.0;

impl SetupWindow {
    pub fn new(target: &AnyObject, mtm: MainThreadMarker) -> Self {
        Self::build(target, mtm, HARNESS_STEP)
    }

    /// `harness_step`: the public edition's own steps (Coding Agents, Getting ready).
    pub(crate) fn build(target: &AnyObject, mtm: MainThreadMarker, harness_step: bool) -> Self {
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect(0.0, 0.0, W, H),
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable | NSWindowStyleMask::Resizable | NSWindowStyleMask::FullSizeContentView,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        // `#titlebar`: the traffic lights on the window's own colour, no title drawn (VoiceOver still reads it).
        window.setTitle(&ns(&format!("Set Up {}", crate::identity::app_title())));
        window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        window.setTitlebarAppearsTransparent(true);
        window.setAppearance(NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }).as_deref());
        window.setBackgroundColor(Some(&kit::hex(kit::BACKGROUND, 1.0)));
        window.setContentMinSize(NSSize::new(MIN.0, MIN.1));
        // An empty unified toolbar gives the 52-pt titlebar, the lights centred in it as the prototype draws them.
        let toolbar = objc2_app_kit::NSToolbar::initWithIdentifier(objc2_app_kit::NSToolbar::alloc(mtm), &ns("HeimdallSetup"));
        window.setToolbar(Some(&toolbar));
        window.setToolbarStyle(objc2_app_kit::NSWindowToolbarStyle::Unified);
        let root = FlippedView::new(rect(0.0, 0.0, W, H), mtm);
        let backdrop = kit::AmbientBackdrop::new(rect(0.0, 0.0, W, H), mtm);
        root.addSubview(&backdrop);
        window.setContentView(Some(&root));
        // Closing before Setup is finished asks to quit (the Controller's `windowShouldClose:`).
        if let Some(delegate) = target.downcast_ref::<super::Controller>() {
            window.setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(delegate)));
        }

        let identity = crate::identity::current();
        let welcome = WelcomePage::build(&identity, target, mtm);
        let name = NamePage::build(&identity, mtm);
        let brain = BrainPage::build(target, mtm);
        let listen = ListenPage::build(target, mtm);
        let voice_page = VoicePage::build(target, mtm);
        let pipeline_summary = pipeline_rows(&voice_page.frame.doc, mtm);
        let allow_page = AllowPage::build(target, mtm);
        let mic_page = microphone::MicPage::build(target, mtm);
        let home_page = HomePage::build(target, mtm);
        let t3_page = T3Page::build(target, mtm);
        let harness_page = HarnessPage::build(target, mtm);
        let vella_page = VellaPage::build(target, mtm);
        let downloads_page = downloads::DownloadsPage::build(target, mtm);
        let phrase_card = phrase::PhraseCard::build(&downloads_page.frame.doc, downloads::ACTS_WIDTH, target, mtm);
        let arsenal_page = arsenal::ArsenalPage::build(target, mtm);
        let custom = CustomPage::build(target, &identity, mtm);
        // The page keeps the delegate (it is weak).
        unsafe { name.field.setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(&*custom.watch))) };
        let mut pages: Vec<(PageKind, Retained<NSView>)> = vec![
            (PageKind::Builtin(SetupStep::Welcome), welcome.frame.view.clone()),
            (PageKind::Builtin(SetupStep::Name), name.frame.view.clone()),
            (PageKind::Builtin(SetupStep::Providers), brain.frame.view.clone()),
            (PageKind::Builtin(SetupStep::Decider), listen.frame.view.clone()),
            (PageKind::Builtin(SetupStep::Voice), voice_page.frame.view.clone()),
            (PageKind::Builtin(SetupStep::Permissions), allow_page.frame.view.clone()),
            (PageKind::Builtin(SetupStep::Microphone), mic_page.frame.view.clone()),
            (PageKind::Builtin(SetupStep::Home), home_page.frame.view.clone()),
            (PageKind::Builtin(SetupStep::T3), t3_page.frame.view.clone()),
        ];
        if harness_step {
            pages.push((PageKind::Builtin(SetupStep::Harnesses), harness_page.frame.view.clone()));
        }
        pages.push((PageKind::Builtin(SetupStep::Vella), vella_page.frame.view.clone()));
        // Arsenal stays available in both Personal and Public manual setup (with clean Install / Not now; Toby, 24 Dec 01:51).
        pages.push((PageKind::Builtin(SetupStep::Arsenal), arsenal_page.frame.view.clone()));
        for (i, extra) in extra_steps(target, mtm).into_iter().enumerate() {
            pages.push((PageKind::Extra(i), extra.view));
        }
        // Camera and gaze (personal edition, night 1120): the Camera step, in the personal edition's flow only.
        #[cfg(not(feature = "public"))]
        let camera = (!harness_step).then(|| {
            let page = camera::CameraPage::build(target, mtm);
            page.sync(super::permissions::camera(), false);
            pages.push((PageKind::Extra(CAMERA_EXTRA), page.frame.view.clone()));
            page
        });
        pages.push((PageKind::Builtin(SetupStep::Customise), custom.frame.view.clone()));
        // Getting ready is the last step: Start waits there until every row is green.
        if harness_step {
            pages.push((PageKind::Builtin(SetupStep::Models), downloads_page.frame.view.clone()));
        }
        // ---- t3native ---- Put Connect T3 Code third in relay-only flows while keeping all real manual steps.
        if crate::RELAY_ONLY { t3native_flow(&mut pages); }
        for (_, view) in &pages {
            view.setFrame(rect(0.0, TITLEBAR, W, PAGE_H));
            view.setAutoresizingMask(Mask::ViewWidthSizable | Mask::ViewHeightSizable);
            view.setHidden(true);
            root.addSubview(view);
        }

        // `#footer`: the dots centred, Back and the primary button at the right.
        let footer = FlippedView::new(rect(0.0, H - FOOTER, W, FOOTER), mtm);
        // Flipped root: the flexible margin is the top one (its minimum y), so the footer keeps to the bottom.
        footer.setAutoresizingMask(Mask::ViewWidthSizable | Mask::ViewMinYMargin);
        root.addSubview(&footer);
        let dots = Dots::new(rect(0.0, (FOOTER - 10.0) / 2.0, W, 10.0), pages.len(), mtm);
        dots.setAutoresizingMask(Mask::ViewWidthSizable);
        footer.addSubview(&dots);
        let next = Pad::button("Continue", true, false, PRIMARY_MIN, target, sel!(setupNext:), mtm);
        let back = Pad::button("Back", false, false, 0.0, target, sel!(setupBack:), mtm);
        let skip_btn = Pad::button("Skip", false, false, 0.0, target, sel!(setupSkip:), mtm);
        let leave = Pad::button("Leave as Is", false, false, 0.0, target, sel!(setupLeaveHarnesses:), mtm);
        let agent = Pad::button(AGENT_BUTTON, false, false, 0.0, target, sel!(setupLetAgent:), mtm);
        for b in [&next, &back, &skip_btn, &leave, &agent] {
            b.setAutoresizingMask(Mask::ViewMinXMargin);
            footer.addSubview(b);
        }
        leave.setHidden(true);
        skip_btn.setHidden(true);

        let allow = allow_page.allow.clone();
        let mut setup = SetupWindow {
            window,
            pages,
            current: 0,
            welcome,
            name,
            brain,
            listen,
            voice_page,
            pipeline_summary,
            allow_page,
            mic_page,
            home_page,
            t3_page,
            harness_page,
            vella_page,
            arsenal_page,
            downloads_page,
            phrase_card,
            phrase_quiet_since: None,
            phrase_hearing: false,
            custom,
            allow,
            all_granted: false,
            permissions: vec![],
            home: HomeState::default(),
            chosen: None,
            providers: vec![],
            decider: DeciderStatus::default(),
            decider_choice: None,
            voice: SpeechVoiceState::default(),
            identity,
            harnesses: HarnessSetup::default(),
            vella: VellaSetup::default(),
            downloads: ModelDownloads::default(),
            readiness: SetupReadiness::default(),
            microphones: Microphones::default(),
            meter: None,
            mic_allowed: false,
            arsenal: ArsenalSetup::default(),
            arsenal_choice: None,
            arsenal_waiting: false,
            vella_choice: None,
            vella_waiting: false,
            setup_requested: false,
            allow_sent: false,
            allowed_at: None,
            last_front: None,
            prompt_watch: None,
            prompt_up: false,
            voice_picked: false,
            prompt: prompt::PromptBuilder::default(),
            #[cfg(not(feature = "public"))]
            camera,
            t3: T3Setup::default(),
            harness_picked: None,
            update_only: false,
            back,
            skip_btn,
            leave,
            agent,
            next,
            dots,
            footer,
            mtm,
        };
        setup.sync_decider();
        setup.identity_views();
        setup.brain.sync(None, &[]);
        setup.go(0);
        setup.place(true);
        setup
    }

    pub(crate) fn current(&self) -> PageKind {
        self.pages[self.current].0
    }

    pub(crate) fn current_view(&self) -> &NSView {
        &self.pages[self.current].1
    }

    /// Opens at a built-in step.
    pub fn go_to(&mut self, step: SetupStep) {
        if let Some(i) = self.pages.iter().position(|(k, _)| *k == PageKind::Builtin(step)) {
            self.go(i);
        }
    }

    fn go(&mut self, index: usize) {
        let from = self.current;
        self.current = index.min(self.pages.len() - 1);
        for (i, (_, view)) in self.pages.iter().enumerate() {
            view.setHidden(i != self.current);
            view.setAlphaValue(1.0);
            let f = view.frame();
            view.setFrameOrigin(NSPoint::new(0.0, f.origin.y));
        }
        // Motion only on arrival, and only on screen: sequenced directional glide + fade matching `set_transition_frame`.
        if self.window.isVisible() && from != self.current {
            arrive_sequenced(&self.pages[from].1, &self.pages[self.current].1, self.current > from);
        }
        self.dots.set_current(self.current);
        self.back.setAlphaValue(1.0);
        self.back.setHidden(self.current == 0 || self.update_only);
        self.dots.setHidden(self.update_only);
        if self.current() == PageKind::Builtin(SetupStep::Name) {
            self.window.makeFirstResponder(Some(&self.name.field));
        }
        self.sync_focus();
        self.sync_phrase();
        self.sync_buttons();
        self.sync_meter();
    }

    /// The Microphone step's inputs from the app (the menu's list): the card, the pop-up, the meter's input.
    pub fn set_microphones(&mut self, microphones: &Microphones) {
        self.microphones = microphones.clone();
        self.mic_page.sync(microphones);
        self.sync_meter();
    }

    /// The meter runs only on screen, on the Microphone step, with the microphone allowed, on the input shown.
    fn sync_meter(&mut self) {
        // The Microphone step's meter, and the phrase card's indicator while it listens (not once the microphone failed).
        let phrase = self.current() == PageKind::Builtin(SetupStep::Models) && phrase::card_shown(&self.downloads, &self.readiness)
            && phrase::mic_failure(&self.readiness).is_none();
        let wanted = meter_wanted(self.window.isVisible(), self.current() == PageKind::Builtin(SetupStep::Microphone) || phrase, self.mic_allowed, &self.microphones);
        if self.meter.as_ref().map(|m| &m.uid) == wanted.as_ref() { return; }
        self.meter = None;
        self.mic_page.set_level(0.0);
        if let Some(uid) = wanted { self.meter = microphone::Meter::start(&uid); }
    }

    /// The meter's poll: the level moves while sound comes in; nothing changes (or draws) otherwise.
    pub(crate) fn mic_tick(&mut self) {
        let Some(db) = self.meter.as_ref().and_then(|m| m.power()) else { return };
        let share = microphone::level_share(db);
        self.mic_page.set_level(share);
        if self.phrase_card.state.is_some() {
            let hearing = share >= phrase::HEARD;
            if hearing { self.phrase_quiet_since = Some(std::time::Instant::now()); }
            if hearing != self.phrase_hearing { self.phrase_hearing = hearing; self.sync_phrase(); }
            if hearing { self.phrase_card.set_level(share); }
        }
    }

    /// Getting ready's recovery card: hidden on all-green Ready (Toby, 24 Dec 00:31: clicking Start <Name>
    /// automatically prompts Heimdall to greet the user). Shown only if microphone failed and needs recovery.
    fn sync_phrase(&mut self) {
        let mic_failed = phrase::mic_failure(&self.readiness).is_some();
        let shown = self.current() == PageKind::Builtin(SetupStep::Models) && mic_failed && phrase::card_shown(&self.downloads, &self.readiness);
        if !shown {
            if self.phrase_card.state.is_some() { self.phrase_card.hide(); }
            self.phrase_quiet_since = None;
            self.phrase_hearing = false;
            return;
        }
        let quiet = self.phrase_quiet_since.get_or_insert_with(std::time::Instant::now).elapsed();
        let state = phrase::card_state(&self.readiness, self.phrase_hearing, quiet);
        let y = self.downloads_page.below();
        // The name the user gave on Customise, as Start would have said it, else the saved one.
        let typed = self.custom.field.stringValue().to_string();
        let name = if typed.trim().is_empty() { self.identity.name.clone() } else { typed.trim().to_string() };
        // Arriving, or moved by rows above it changing (not on every level change: the user may have scrolled).
        let arriving = self.phrase_card.state.is_none() || (self.phrase_card.band.frame().origin.y - y).abs() > 0.5;
        self.phrase_card.sync(y, &phrase::phrase(&name), &state);
        self.downloads_page.frame.set_height(y + phrase::PhraseCard::height());
        // The card is what the page asks for next: when it arrives it is on screen, whole, even in a short window.
        if arriving { self.downloads_page.frame.reveal(y + phrase::PhraseCard::height()); }
    }

    /// The card's state follows the clock too (the hint after `phrase::HINT_AFTER` of silence): the prompt watch's tick.
    fn phrase_tick(&mut self) {
        if let Some(state) = self.phrase_card.state.clone() {
            let quiet = self.phrase_quiet_since.map_or(std::time::Duration::ZERO, |t| t.elapsed());
            if phrase::card_state(&self.readiness, self.phrase_hearing, quiet) != state { self.sync_phrase(); }
        }
    }

    /// Setup ends now (the phrase heard, or Start without speaking): as Start did.
    pub(crate) fn finish(&mut self) -> Advance {
        Advance::Close(vec![])
    }

    /// The phrase card's microphone fix, while the microphone has failed.
    pub(crate) fn phrase_fix(&self) -> Option<ReadyFix> {
        phrase::mic_failure(&self.readiness).and_then(|(_, fix)| fix)
    }

    /// Whether the card offers Start without speaking now (only a failed microphone).
    pub(crate) fn phrase_fix_offered(&self) -> bool {
        matches!(self.phrase_card.state, Some(phrase::CardState::Failed { .. }))
    }

    /// The Microphone step's pop-up: the input picked there, when it is not the one in use.
    pub(crate) fn picked_microphone(&self) -> Option<String> {
        self.mic_page.picked().filter(|id| self.microphones.in_use.as_ref() != Some(id))
    }

    /// The offscreen renders' level (the meter needs a real input and the screen).
    pub(crate) fn show_level(&mut self, share: f64) {
        self.mic_page.set_level(share);
    }

    /// Back: the previous page.
    pub fn back(&mut self) {
        if self.current > 0 {
            self.go(self.current - 1);
        }
    }

    /// Continue: what leaving this page tells the app, and whether Setup moves on, closes, or stays to show why not.
    pub fn advance(&mut self) -> Advance {
        let tell: Vec<UiAction> = match self.current() {
            PageKind::Builtin(SetupStep::Name) => {
                let typed = self.name.field.stringValue().to_string();
                match leaving_name(&self.identity, super::personalise::Field::UserName, &typed) {
                    Ok(action) => {
                        self.name.show_error(None);
                        action.into_iter().collect()
                    }
                    Err(reason) => {
                        self.name.show_error(Some(&reason));
                        return Advance::Stay;
                    }
                }
            }
            PageKind::Builtin(SetupStep::Customise) => {
                let typed = self.custom.field.stringValue().to_string();
                match leaving_name(&self.identity, super::personalise::Field::Name, &typed) {
                    Ok(action) => {
                        self.custom.show_error(None);
                        action.into_iter().collect()
                    }
                    Err(reason) => {
                        self.custom.show_error(Some(&reason));
                        return Advance::Stay;
                    }
                }
            }
            PageKind::Builtin(SetupStep::Permissions) => {
                let tell = leaving_permissions(self.all_granted, self.mic_allowed, self.allow_sent, self.setup_requested);
                self.allow_sent |= !tell.is_empty();
                tell
            }
            PageKind::Builtin(SetupStep::Vella) => match leaving_vella(&self.vella, self.vella_add()) {
                VellaLeave::Next => vec![],
                VellaLeave::OpenPage => vec![UiAction::InstallVella],
                VellaLeave::Install => {
                    self.vella_waiting = true;
                    return Advance::Wait(vec![UiAction::InstallVella]);
                }
            },
            PageKind::Builtin(SetupStep::Arsenal) => match leaving_arsenal(&self.arsenal, self.arsenal_add()) {
                ArsenalLeave::Next(tell) => {
                    // Moving on (Not now while an install runs, too): a landing install no longer turns it on.
                    self.arsenal_waiting = false;
                    tell
                }
                ArsenalLeave::OpenPage => vec![UiAction::InstallArsenal],
                ArsenalLeave::Install => {
                    self.arsenal_waiting = true;
                    return Advance::Wait(vec![UiAction::InstallArsenal]);
                }
            },
            // Getting ready ends when the phrase is heard, or when Start <Name> is clicked once all checks are green.
            PageKind::Builtin(SetupStep::Models) => {
                if self.start_ready() {
                    return Advance::Close(vec![]);
                }
                return Advance::Stay;
            }
            PageKind::Builtin(SetupStep::Home) => leaving_home(&self.home).into_iter().collect(),
            PageKind::Builtin(SetupStep::Voice) if cfg!(feature = "public") => {
                // Reopening Setup after initial completion only triggers downloads if the user changed voice/pack.
                if !self.setup_requested || self.voice_picked {
                    vec![UiAction::StartModelDownloads]
                } else {
                    vec![]
                }
            }
            PageKind::Builtin(SetupStep::Decider) => leaving_listening(&self.decider, self.decider_choice.as_deref()),
            PageKind::Builtin(SetupStep::Harnesses) => leaving_harnesses(&self.harnesses).into_iter().collect(),
            // ---- t3native ---- Required: T3 Code connected and one harness written (Return too).
            PageKind::Builtin(SetupStep::T3) if crate::RELAY_ONLY && !self.t3.may_continue() => return Advance::Stay,
            _ => vec![],
        };
        // ---- public-t3 ---- the update's Setup is this one page: its Done closes it.
        if self.update_only && self.current() == PageKind::Builtin(SetupStep::T3) {
            return Advance::Close(tell);
        }
        if self.current + 1 >= self.pages.len() {
            return Advance::Close(tell);
        }
        self.go(self.current + 1);
        Advance::Next(tell)
    }

    /// Optional stages that may be skipped (Toby, 24 Dec 00:34: Listening/Decider & essential mic/permissions
    /// cannot be skipped; Voice, Providers, T3 when not yet connected, Harnesses, Customise, and Extra can;
    /// Vella & Arsenal already have dedicated "Not now" cards so they don't show a duplicate Skip button).
    pub(crate) fn can_skip_current(&self) -> bool {
        if self.update_only {
            return false;
        }
        match self.current() {
            PageKind::Builtin(SetupStep::T3) => !self.t3.connect_allowed,
            PageKind::Builtin(
                SetupStep::Providers
                    | SetupStep::Voice
                    | SetupStep::Harnesses
                    | SetupStep::Customise,
            )
            | PageKind::Extra(_) => true,
            _ => false,
        }
    }

    /// Skip the current optional stage cleanly without firing blocking installs.
    /// Skipping Voice sets voice cleanly to `LocalVoice::None` (silent mode; changeable later in Personalisation).
    pub fn skip(&mut self) -> Advance {
        if !self.can_skip_current() {
            return Advance::Stay;
        }
        let mut tell = vec![];
        if self.current() == PageKind::Builtin(SetupStep::Voice) {
            self.voice.local = crate::speech_voice::LocalVoice::None;
            self.voice.pokka_voice.clear();
            self.voice.preset.clear();
            self.voice_picked = false;
            self.voice_page.sync(&self.voice, self.mtm);
            tell.push(UiAction::SpeechVoice(crate::speech_voice::SpeechVoiceAction::SetLocal(
                crate::speech_voice::LocalVoice::None,
            )));
        }
        if self.current + 1 >= self.pages.len() {
            return Advance::Close(tell);
        }
        self.go(self.current + 1);
        Advance::Next(tell)
    }

    /// Coding Agents ▸ Leave as Is: nothing is touched, and the choice is saved.
    pub fn leave_harnesses(&mut self) -> Advance {
        if self.current() != PageKind::Builtin(SetupStep::Harnesses) {
            return Advance::Stay;
        }
        let tell = vec![UiAction::SetHarnessAutonomy(false)];
        if self.current + 1 >= self.pages.len() {
            return Advance::Close(tell);
        }
        self.go(self.current + 1);
        Advance::Next(tell)
    }

    /// The primary button's title on this page.
    pub(crate) fn primary_title(&self) -> String {
        let last = self.current + 1 >= self.pages.len();
        match self.current() {
            PageKind::Builtin(SetupStep::Welcome) => "Set Up".into(),
            PageKind::Builtin(SetupStep::Harnesses) if self.harnesses.pending() => "Set Up".into(),
            // ---- public-t3 ---- the update's one page; and going on before an agent can answer says so.
            PageKind::Builtin(SetupStep::T3) if self.update_only => if self.t3.t3native_continue() { "Done" } else { "Not Now" }.into(),
            PageKind::Builtin(SetupStep::T3) if cfg!(feature = "public") && crate::RELAY_ONLY && !self.t3.t3native_continue() => "Continue Without Agent".into(),
            _ if last => {
                let typed = self.custom.field.stringValue().to_string();
                format!("Start {}", if typed.trim().is_empty() { self.identity.name.as_str() } else { typed.trim() })
            }
            _ => "Continue".into(),
        }
    }

    pub(crate) fn return_key(&self) -> ReturnKey {
        let choosing = self.current() == PageKind::Builtin(SetupStep::Harnesses) && self.harnesses.pending();
        if self.current() == PageKind::Builtin(SetupStep::Permissions) && !self.all_granted {
            ReturnKey::Allow
        } else if choosing && self.harnesses.chosen == Some(false) {
            // After Leave as Is (Setup reopened later), Return keeps that choice; Set Up needs its click.
            ReturnKey::Leave
        } else {
            ReturnKey::Next
        }
    }

    fn sync_buttons(&self) {
        let choosing = self.current() == PageKind::Builtin(SetupStep::Harnesses) && self.harnesses.pending();
        let width = self.footer.frame().size.width;
        // On Allow, while Microphone is still required and ungranted, disable Continue so the required action is unmistakable (`V1`, `E2`).
        let mic_blocks = self.current() == PageKind::Builtin(SetupStep::Permissions) && !self.mic_allowed;
        let allow_primary = self.current() == PageKind::Builtin(SetupStep::Permissions) && !self.all_granted;
        self.next.set_look(kit::Look::Button { title: self.primary_title(), primary: !allow_primary, small: false });
        self.next.fit(PRIMARY_MIN);
        self.next.setEnabled(!mic_blocks
            && (self.current() != PageKind::Builtin(SetupStep::Models) || self.start_ready())
            // ---- t3native ---- Connect T3 Code is required.
            && !(crate::RELAY_ONLY && self.current() == PageKind::Builtin(SetupStep::T3) && !self.t3.may_continue()));
        // On Welcome, the Hero "Set up with an AI Agent" card and the quiet "Set up manually" button below it own the
        // page's actions so there is no competing blue button in the footer (Toby, 24 Dec 01:51).
        let on_welcome = self.current() == PageKind::Builtin(SetupStep::Welcome);
        self.next.setHidden(on_welcome);
        let key = self.return_key();
        self.allow.setKeyEquivalent(&ns(if key == ReturnKey::Allow { "\r" } else { "" }));
        self.leave.setKeyEquivalent(&ns(if key == ReturnKey::Leave { "\r" } else { "" }));
        self.next.setKeyEquivalent(&ns(if !on_welcome && key == ReturnKey::Next { "\r" } else { "" }));
        self.leave.setHidden(!choosing);
        // Optional stages show a clean Skip button (Voice reads "Skip (silent)" alongside "Custom voice / Set up later").
        let skip_title = if self.current() == PageKind::Builtin(SetupStep::Voice) { "Skip (silent)" } else { "Skip" };
        self.skip_btn.retitle(skip_title, 0.0);
        self.skip_btn.setHidden(choosing || !self.can_skip_current());
        self.dots.set_optional(self.can_skip_current());
        // Welcome now has the inline Dynamic Agent Setup Prompt card with Copy button; keep footer clean.
        self.agent.setHidden(true);
        // Right to left from the primary button: Leave as Is when shown, then Skip, then Back.
        let y = ((FOOTER - 32.0) / 2.0).round();
        let mut x = width - FOOTER_PAD;
        for b in [&self.next, &self.leave, &self.skip_btn, &self.agent, &self.back] {
            if b.isHidden() {
                continue;
            }
            let w = b.frame().size.width;
            b.setFrameOrigin(NSPoint::new(x - w, y));
            x -= w + BUTTON_GAP;
        }
        self.dots.set_reserve(width - x - BUTTON_GAP);
    }

    pub fn show(&mut self, permissions: &[(Permission, PermissionState)]) {
        self.permissions = permissions.to_vec();
        self.mic_allowed = permissions.iter().any(|(p, s)| *p == Permission::Microphone && *s == PermissionState::Granted);
        self.sync_meter();
        self.all_granted = permissions.iter().all(|(_, s)| s.satisfied());
        self.allow_page.sync(permissions, self.all_granted, super::permissions::request_in_flight());
        self.sync_buttons();
    }

    /// The assistant's name and mark, and the user's name: every page that shows them.
    pub fn set_identity(&mut self, identity: &Identity) {
        let user_changed = identity.user_name != self.identity.user_name;
        let name_changed = identity.name != self.identity.name;
        self.identity = identity.clone();
        self.identity_views();
        // A field the user is not typing in follows the saved value.
        if user_changed && !self.is_editing(&self.name.field) {
            self.name.field.setStringValue(&ns(&user_name_shown(identity)));
        }
        if name_changed && !self.is_editing(&self.custom.field) {
            self.custom.field.setStringValue(&ns(&identity.name));
        }
        // A name still being typed keeps the title and Welcome when the mark changes.
        self.typed_views();
        self.sync_buttons();
    }

    /// Every view that shows the identity: the window's title, Welcome, Allow, Customise, Vella's diagram.
    fn identity_views(&mut self) {
        let identity = self.identity.clone();
        self.window.setTitle(&ns(&format!("Set Up {}", crate::identity::title_for(&identity.name))));
        self.welcome.sync(&identity);
        self.allow_page.title.setStringValue(&ns(&SetupStep::Permissions.title(&identity.name)));
        self.custom.sync(&identity, self.mtm);
        self.vella_page.diagram_heimdall.set_icon(&identity.icon);
    }

    fn is_editing(&self, field: &objc2_app_kit::NSTextField) -> bool {
        field.currentEditor().is_some()
    }

    /// Customise ▸ the name being typed: the wake word, the greeting, Start, the window's title and Welcome follow it
    /// before it is committed.
    pub(crate) fn name_typed(&mut self) {
        let typed = self.custom.field.stringValue().to_string();
        self.custom.preview_name(&self.identity, &typed);
        self.custom.show_error(None);
        self.typed_views();
        self.sync_buttons();
    }

    /// The window's title, Welcome and Allow's title with the name as typed on Customise (the saved one when empty).
    fn typed_views(&mut self) {
        let typed = self.custom.field.stringValue().to_string();
        let shown = Identity { name: if typed.trim().is_empty() { self.identity.name.clone() } else { typed.trim().to_string() }, ..self.identity.clone() };
        self.window.setTitle(&ns(&format!("Set Up {}", crate::identity::title_for(&shown.name))));
        self.welcome.sync(&shown);
        self.allow_page.title.setStringValue(&ns(&SetupStep::Permissions.title(&shown.name)));
    }

    /// Customise ▸ a mark (`index` in the strip): what it sends (`mark_choice`). A name that follows the mark goes into
    /// the field at once; the rest shows when the app's identity and voice come back.
    pub(crate) fn choose_mark(&mut self, index: usize) -> Vec<UiAction> {
        let Some((icon, _)) = self.custom.marks.get(index).cloned() else { return vec![] };
        let typed = self.custom.field.stringValue().to_string();
        let actions = mark_choice(&self.identity, &typed, &icon, &self.voice, self.voice_picked);
        for a in &actions {
            if let UiAction::Identity(IdentityAction::SetName(name)) = a {
                // A field being edited keeps its editor's text over a new value, so the chip and the greeting read
                // the old name one click behind (VM run 5 Nov): the editing ends first.
                if self.is_editing(&self.custom.field) {
                    self.window.makeFirstResponder(None);
                }
                self.custom.field.setStringValue(&ns(name));
                self.name_typed();
            }
        }
        actions
    }

    /// The Voice step's tile was clicked: from now on the voice is the user's.
    pub(crate) fn voice_clicked(&mut self) {
        self.voice_picked = true;
    }

    /// Each name field's ring follows whether it is being edited (first responder).
    pub(crate) fn sync_focus(&mut self) {
        kit::focus_well(&self.name.well, self.is_editing(&self.name.field));
        kit::focus_well(&self.custom.well, self.is_editing(&self.custom.field));
    }

    /// Customise ▸ a mark: what the menu's mark click sends.
    pub(crate) fn mark_action(&self, index: usize) -> Option<UiAction> {
        let (icon, _) = self.custom.marks.get(index)?;
        (*icon != self.identity.icon).then(|| UiAction::Identity(IdentityAction::SetIcon(icon.clone())))
    }

    pub(crate) fn marks(&self) -> Vec<Icon> {
        self.custom.marks.iter().map(|(i, _)| i.clone()).collect()
    }

    pub fn set_home(&mut self, home: &HomeState) {
        self.home = home.clone();
        self.home_page.sync(home);
    }

    /// A provider tile clicked: it shows as chosen (nothing is chosen until then), its card under the tiles.
    pub fn choose_provider(&mut self, choice: ProviderChoice) {
        self.chosen = Some(choice);
        self.brain.sync(self.chosen, &self.providers);
    }

    /// What each provider tile shows: signed in, added, in use.
    pub fn set_providers(&mut self, statuses: Vec<(ProviderChoice, ProviderStatus)>) {
        if statuses == self.providers {
            return;
        }
        self.providers = statuses;
        self.brain.sync(self.chosen, &self.providers);
    }

    /// The decider's precisions from the app: each one's figures, the missing ones greyed, the chosen one.
    pub fn set_decider(&mut self, decider: &DeciderStatus) {
        // The page's pick is applied (now the setting) or was rolled back (a reason): the app's word holds from here.
        if self.decider_choice.as_deref() == Some(decider.chosen.as_str()) || (decider.reason.is_some() && decider.reason != self.decider.reason) {
            self.decider_choice = None;
        }
        self.decider = decider.clone();
        self.sync_decider();
    }

    /// A precision picked (`index` in `DeciderStatus::options`): it shows as the choice; Continue applies it.
    pub fn choose_decider(&mut self, index: usize) {
        let Some(o) = self.decider.options.get(index).filter(|o| o.present || self.decider.downloadable) else {
            self.sync_decider();
            return;
        };
        self.decider_choice = Some(o.key.clone());
        self.sync_decider();
    }

    /// The segmented control's segment `segment` as an index in `DeciderStatus::options`.
    pub(crate) fn decider_option_at(&self, segment: isize) -> Option<usize> {
        let segments = decider_segments(&self.decider);
        let key = &segments.get(usize::try_from(segment).ok()?)?.key;
        self.decider.options.iter().position(|o| &o.key == key)
    }

    fn sync_decider(&self) {
        let key = decider_checked(&self.decider, self.decider_choice.as_deref());
        self.listen.sync(&self.decider, &key);
        sync_pipeline(self.pipeline_summary.as_ref(), &key);
    }

    /// Speaking's state from the app: the presets in the grid, the chosen one.
    pub fn set_voice(&mut self, voice: &SpeechVoiceState) {
        self.voice = voice.clone();
        self.voice_page.sync(voice, self.mtm);
        self.custom.set_voice(voice_name(voice).as_deref());
    }

    pub(crate) fn set_voice_packages(&mut self, state: &EnginePackagesState) {
        let controls = &mut self.voice_page.packs;
        if controls.state == *state { return; }
        let first = controls.state.capabilities.is_empty();
        controls.state = state.clone();
        if first {
            if let Some(current) = controls.row().map(|r| r.current.clone()) { controls.key = current; }
        }
        self.voice_page.sync(&self.voice, self.mtm);
    }

    pub(crate) fn browse_voice(&mut self, index: usize) {
        self.voice_page.packs.browse(index);
        self.voice_page.sync(&self.voice, self.mtm);
    }

    pub(crate) fn first_phonon(&self) -> Option<String> { voice_list(&self.voice).first().map(|p| p.name.clone()) }

    pub(crate) fn preview_voice(&self) {
        let c = &self.voice_page.packs;
        if !c.active() { return; }
        let Some(p) = c.pack() else { return };
        let Some(root) = &p.preview_root else { return };
        let Ok(app) = std::env::current_exe() else { return };
        let helper = app.with_file_name("heimdall-voice-preview");
        match std::process::Command::new(helper).arg(&p.option).arg(root).spawn() {
            Ok(mut child) => { std::thread::spawn(move || { let _ = child.wait(); }); }
            Err(_) => eprintln!("Setup: voice preview helper unavailable"),
        }
    }

    pub(crate) fn pack_key(&self) -> &str { &self.voice_page.packs.key }

    pub(crate) fn stock_action(&self, index: usize) -> Option<UiAction> {
        let controls = &self.voice_page.packs;
        if !controls.active() { return None; }
        let pack = controls.pack()?;
        let speaker = pack.speakers.get(index)?.clone();
        Some(UiAction::ChooseStockSpeaker { option: pack.option.clone(), pin: pack.pin.clone(), speaker })
    }

    /// The voice tile at `index`: resolves directly from `self.voice_page.tiles` so filtered Pokka Mini grids never
    /// mismatch indices against the unfiltered list.
    pub(crate) fn voice_action(&self, index: usize) -> Option<crate::speech_voice::SpeechVoiceAction> {
        if self.pack_key() != "legacy" || !self.voice_page.packs.active() { return None; }
        let (name, _) = self.voice_page.tiles.get(index)?;
        if voice_chosen(&self.voice) == Some(name.as_str()) {
            return None;
        }
        if self.voice.local.is_pokka() || (self.voice.local == crate::speech_voice::LocalVoice::None && !self.voice.pokka_voices.is_empty()) {
            Some(crate::speech_voice::SpeechVoiceAction::SetPokkaVoice {
                full: self.voice.local == crate::speech_voice::LocalVoice::PokkaFull,
                id: name.clone(),
            })
        } else {
            Some(crate::speech_voice::SpeechVoiceAction::SetPreset(name.clone()))
        }
    }

    /// ---- public-t3 ---- Connect T3 Code alone (`on`), or the whole tour again (Setup closed, or opened from the menu).
    pub fn set_update_only(&mut self, on: bool) {
        self.update_only = on;
        if on { self.go_to(SetupStep::T3) } else { self.go(self.current) }
    }

    pub fn set_t3(&mut self, t3: &T3Setup) {
        self.t3 = t3.clone();
        self.t3_page.sync(t3, self.harness_picked.as_deref());
        // ---- t3native ---- Continue follows the connection and the written harnesses.
        if crate::RELAY_ONLY { self.sync_buttons(); }
    }

    // ---- t3native ----
    /// Connect T3 Code ▸ a harness row clicked (`index` in `T3Setup::harness_mcp`): its command shows.
    pub(crate) fn pick_harness(&mut self, index: usize) {
        let Some(id) = self.t3.harness_mcp.get(index).map(|h| h.id.clone()) else { return };
        self.harness_picked = Some(id);
        self.t3_page.sync(&self.t3, self.harness_picked.as_deref());
    }

    /// Connect T3 Code ▸ a harness's Write: it becomes the picked one, and what the click sends.
    pub(crate) fn write_harness(&mut self, index: usize) -> Option<UiAction> {
        let id = self.t3.harness_mcp.get(index).map(|h| h.id.clone())?;
        self.pick_harness(index);
        Some(UiAction::WriteHarnessMcp(id))
    }

    pub fn set_harnesses(&mut self, harnesses: &HarnessSetup) {
        self.harnesses = harnesses.clone();
        self.harness_page.sync(harnesses);
        self.sync_buttons();
    }

    pub fn set_vella(&mut self, vella: &VellaSetup) {
        self.vella = vella.clone();
        self.vella_page.sync(vella, self.vella_add(), &self.identity);
        if !self.vella_waiting {
            return;
        }
        match vella_wait(vella) {
            None => {}
            Some(done) => {
                self.vella_waiting = false;
                if done && self.current() == PageKind::Builtin(SetupStep::Vella) && self.current + 1 < self.pages.len() {
                    self.go(self.current + 1);
                }
            }
        }
    }

    /// Arsenal's state from the app. Returns true when an install Continue waited for has landed: Heimdall uses it
    /// now (the caller sends `SetArsenal(true)`), and the page moves on.
    pub fn set_arsenal(&mut self, a: &ArsenalSetup) -> bool {
        self.arsenal = a.clone();
        self.arsenal_page.sync(a, self.arsenal_add());
        if !self.arsenal_waiting {
            return false;
        }
        match (&a.found, &a.install) {
            (None, T3Install::Working(_)) => false,
            (found, _) => {
                self.arsenal_waiting = false;
                let landed = found.is_some();
                if landed && self.current() == PageKind::Builtin(SetupStep::Arsenal) && self.current + 1 < self.pages.len() {
                    self.go(self.current + 1);
                }
                landed && !a.on && self.arsenal_add()
            }
        }
    }

    fn arsenal_add(&self) -> bool {
        self.arsenal_choice.unwrap_or_else(|| arsenal_add_default(&self.arsenal))
    }

    /// Arsenal's tiles: Add Arsenal / Use it (true) or Not now. Only the choice; Continue acts on it.
    pub(crate) fn choose_arsenal(&mut self, add: bool) {
        self.arsenal_choice = Some(add);
        self.arsenal_page.sync(&self.arsenal, add);
    }

    fn effective_assistant_name(&self) -> String {
        let typed = self.custom.field.stringValue().to_string();
        if typed.trim().is_empty() { self.identity.name.clone() } else { typed.trim().to_string() }
    }

    /// Getting ready's rows from the app.
    pub fn set_downloads(&mut self, downloads: &ModelDownloads) {
        self.downloads = downloads.clone();
        let name = self.effective_assistant_name();
        self.downloads_page.sync(downloads, &self.readiness, &name, &self.identity.icon);
        self.sync_phrase();
        self.sync_buttons();
        self.sync_meter();
    }

    /// Getting ready's other rows (the voice, listening, the decider, This Mac's model, the agent).
    pub fn set_readiness(&mut self, readiness: &SetupReadiness) {
        self.readiness = readiness.clone();
        let name = self.effective_assistant_name();
        self.downloads_page.sync(&self.downloads, readiness, &name, &self.identity.icon);
        self.sync_phrase();
        self.sync_buttons();
        self.sync_meter();
    }

    /// Toggles one checkbox section of the Dynamic Copy Agent Setup Prompt on Welcome.
    pub(crate) fn toggle_prompt(&mut self, index: usize) {
        if let Some(sec) = prompt::PromptSection::from_index(index) {
            self.prompt.toggle(sec);
            self.welcome.sync_prompt(&self.prompt);
        }
    }

    /// Dynamically assembles and copies the full agent setup prompt to the clipboard.
    pub(crate) fn copy_prompt(&mut self) -> String {
        let exe = std::env::current_exe().unwrap_or_else(|_| "/Applications/Heimdall.app/Contents/MacOS/Heimdall".into());
        let text = self.prompt.assemble(&exe);
        self.prompt.copied = prompt::copy_to_clipboard(&text);
        self.welcome.sync_prompt(&self.prompt);
        text
    }

    /// Copies the focused 2-phase Local Model Agent Prompt (from BrainPage "This Mac" or T3Page).
    pub(crate) fn copy_local_prompt(&mut self) -> String {
        let exe = std::env::current_exe().unwrap_or_else(|_| "/Applications/Heimdall.app/Contents/MacOS/Heimdall".into());
        let text = self.prompt.assemble_local(&exe);
        let ok = prompt::copy_to_clipboard(&text);
        self.prompt.local_copied = ok;
        self.brain.set_local_copied(ok);
        if ok {
            self.t3_page.local_copy.retitle("Copied \u{2713}", 0.0);
        }
        text
    }

    /// Selects a language in Level 1 of the Voice picker, filters Level 2 speakers to that language,
    /// and auto-selects the first speaker in that language.
    pub(crate) fn choose_voice_lang(&mut self, index: usize) -> Option<crate::speech_voice::SpeechVoiceAction> {
        let code = self.voice_page.lang_pills.get(index)?.0.clone();
        self.voice_page.selected_lang = code.clone();
        self.voice_picked = true;
        let is_full = self.voice.local == crate::speech_voice::LocalVoice::PokkaFull;
        if self.voice.local == crate::speech_voice::LocalVoice::None {
            self.voice.local = if is_full {
                crate::speech_voice::LocalVoice::PokkaFull
            } else {
                crate::speech_voice::LocalVoice::PokkaMini
            };
        }
        let first_id = self
            .voice
            .pokka_voices
            .iter()
            .find(|p| pages::voice_lang_badge(p).as_deref() == Some(code.as_str()))
            .map(|p| p.name.clone());
        if let Some(id) = first_id {
            self.voice.pokka_voice = id.clone();
            self.voice_page.sync(&self.voice, self.mtm);
            return Some(crate::speech_voice::SpeechVoiceAction::SetPokkaVoice { full: is_full, id });
        }
        self.voice_page.sync(&self.voice, self.mtm);
        None
    }

    /// Switches between Pokka Mini (`full = false`) and Pokka Full (`full = true`) on the Voice page.
    /// Validates the active speaker against the target pack so Full -> Mini never keeps a Full-only voice selected.
    pub(crate) fn choose_pokka_pack(&mut self, full: bool) -> crate::speech_voice::SpeechVoiceAction {
        self.prompt.pokka_full = full;
        self.prompt.copied = false;
        self.welcome.sync_prompt(&self.prompt);
        self.voice_picked = true;
        let current = self.voice.pokka_voice.as_str();
        let valid_in_target = self.voice.pokka_voices.iter().find(|p| p.name == current).is_some_and(|p| {
            full || !pages::is_full_only_lang(pages::voice_lang_badge(p).as_deref())
        });
        let id = if valid_in_target && !current.is_empty() {
            current.to_string()
        } else if let Some(first) = self.voice.pokka_voices.iter().find(|p| full || !pages::is_full_only_lang(pages::voice_lang_badge(p).as_deref())) {
            first.name.clone()
        } else if full {
            "pl".to_string()
        } else {
            "en-us-f".to_string()
        };
        crate::speech_voice::SpeechVoiceAction::SetPokkaVoice { full, id }
    }

    /// Offscreen transition sampler for frame-by-frame motion strip verification (Next/Back directional cross-glide).
    /// Outgoing glides out & fades over t ∈ [0.0, 0.42]; incoming glides in & fades over t ∈ [0.28, 1.0] from the
    /// opposite side so there is zero dark midpoint trough and zero text collision.
    /// Offscreen transition sampler for frame-by-frame motion strip verification (Next/Back directional push+crossfade).
    /// Outgoing glides 96pt opposite the travel direction while fading out over t ∈ [0.0, 0.56]; incoming glides in
    /// 96pt from the travel side while fading in over t ∈ [0.32, 1.0]; footer progress interpolates continuously and
    /// Back button alpha fades smoothly so there is zero blank frame and unmistakable forward vs backward directionality.
    #[cfg(feature = "lab")]
    pub(crate) fn set_transition_frame(&mut self, from: usize, to: usize, t: f64) {
        let t = t.clamp(0.0, 1.0);
        let forward = to >= from;
        let shift = 96.0;
        let active_step = if t >= 0.45 { to } else { from };
        self.current = active_step;
        for (i, (_, view)) in self.pages.iter().enumerate() {
            let y = view.frame().origin.y;
            if i == from && from != to && t < 0.56 {
                let p = (t / 0.56).clamp(0.0, 1.0);
                let ease = p * p * (3.0 - 2.0 * p);
                view.setHidden(false);
                view.setAlphaValue((1.0 - ease).clamp(0.0, 1.0));
                let dx = if forward { -shift * ease } else { shift * ease };
                view.setFrameOrigin(NSPoint::new(dx, y));
            } else if i == to && t >= 0.32 {
                let p = ((t - 0.32) / 0.68).clamp(0.0, 1.0);
                let ease = 1.0 - (1.0 - p).powi(3);
                view.setHidden(false);
                view.setAlphaValue(ease.clamp(0.0, 1.0));
                let dx = if forward { shift * (1.0 - ease) } else { -shift * (1.0 - ease) };
                view.setFrameOrigin(NSPoint::new(dx, y));
            } else {
                view.setHidden(true);
                view.setAlphaValue(1.0);
                view.setFrameOrigin(NSPoint::new(0.0, y));
            }
        }
        let n = self.pages.len().max(1) as f64;
        let f_from = (from + 1) as f64 / n;
        let f_to = (to + 1) as f64 / n;
        let ease_t = t * t * (3.0 - 2.0 * t);
        self.dots.set_transition_progress(active_step, f_from + (f_to - f_from) * ease_t);
        if from == 0 && to > 0 {
            self.back.setHidden(false);
            self.back.setAlphaValue(ease_t);
        } else if to == 0 && from > 0 {
            self.back.setHidden(t >= 0.99);
            self.back.setAlphaValue(1.0 - ease_t);
        } else {
            self.back.setHidden(active_step == 0 || self.update_only);
            self.back.setAlphaValue(1.0);
        }
        self.sync_buttons();
    }

    /// Start may close Setup: every model in place and every readiness row green (Getting ready is the last step).
    pub(crate) fn start_ready(&self) -> bool {
        start_allowed(&self.downloads, &self.readiness)
    }

    /// The fix of Getting ready's row at `index` (a model's Retry, or the readiness row's own).
    /// The phrase card wholly on screen, as the page is scrolled now (render checks).
    #[cfg(feature = "lab")]
    pub(crate) fn phrase_card_in_view(&self) -> bool {
        let card = self.phrase_card.band.frame();
        let seen = self.downloads_page.frame.visible();
        !self.phrase_card.band.isHidden() && card.origin.y >= seen.origin.y - 0.5
            && card.origin.y + card.size.height <= seen.origin.y + seen.size.height + 0.5
    }

    pub(crate) fn fix_at(&self, index: usize) -> Option<ReadyFix> {
        fix_at(&self.downloads, &self.readiness, index)
    }

    fn vella_add(&self) -> bool {
        self.vella_choice.unwrap_or_else(|| vella_add_default(&self.vella))
    }

    /// The Camera step's tiles (camera and gaze, night 1120): Allow Camera asks macOS (or opens its pane after a
    /// refusal); Not now leaves it. Neither turns the camera on.
    #[cfg(not(feature = "public"))]
    pub(crate) fn choose_camera(&mut self, allow: bool) {
        let Some(page) = &self.camera else { return };
        if !allow {
            page.sync(super::permissions::camera(), true);
            return;
        }
        super::permissions::request_camera(|_| {
            super::with_state(|s| {
                if let Some(page) = s.setup.as_ref().and_then(|w| w.camera.as_ref()) { page.sync(super::permissions::camera(), false) }
            });
        });
    }

    /// Vella's tiles: Add (true) or Not now. Only the choice; Continue acts on it (`leaving_vella`).
    pub(crate) fn choose_vella(&mut self, add: bool) {
        self.vella_choice = Some(add);
        self.vella_page.sync(&self.vella, add, &self.identity);
    }

    /// The app's word on whether setup was requested (`RuntimeSettings`).
    pub(crate) fn set_setup_requested(&mut self, requested: bool) {
        self.setup_requested = requested;
        if requested {
            self.voice_picked = false;
        }
    }

    /// Allow All was clicked: Continue sends nothing more.
    pub(crate) fn allow_clicked(&mut self) {
        self.allow_sent = true;
        self.allowed_at = Some(std::time::Instant::now());
    }

    /// Another app became active (`bundle`; `own`: Heimdall itself): Setup comes back in front, key, when a permission
    /// prompt hands activation on (`refocus_after`).
    pub(crate) fn app_activated(&mut self, bundle: Option<String>, own: bool) {
        let previous = std::mem::replace(&mut self.last_front, if own { None } else { bundle.clone() });
        if own || !self.window.isVisible() { return; }
        let on_permission_steps = matches!(self.current(), PageKind::Builtin(SetupStep::Permissions | SetupStep::Microphone));
        if refocus_after(previous.as_deref(), bundle.as_deref(), self.allowed_at.map(|t| t.elapsed()), on_permission_steps) {
            self.refocus();
        }
    }

    /// Heimdall active and Setup key, so its menu bar shows and Return reaches it.
    pub(crate) fn refocus(&self) {
        if !self.window.isVisible() { return; }
        let app = objc2_app_kit::NSApplication::sharedApplication(self.mtm);
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
        self.window.makeKeyAndOrderFront(None);
    }

    /// On the primary screen's visible frame (VM run 5 Nov: it once opened at y = 1068 on a 1080-high display, 12 pt
    /// showing behind the Dock): centred when `centre`, and always inside it, shrunk to fit if the screen is smaller.
    pub fn place(&self, centre: bool) {
        let screen = objc2_app_kit::NSScreen::screens(self.mtm).firstObject().or_else(|| objc2_app_kit::NSScreen::mainScreen(self.mtm));
        let Some(screen) = screen else { return };
        let frame = placed(self.window.frame(), screen.visibleFrame(), centre);
        self.window.setFrame_display(frame, false);
    }

    pub fn is_visible(&self) -> bool {
        self.window.isVisible()
    }

    pub fn close(&mut self) {
        self.window.orderOut(None);
        self.closed();
        leave_app_mode(self.mtm);
    }

    /// Every way the window goes (Start, its close button, Quit): the meter's input and the prompt watch stop.
    pub(crate) fn closed(&mut self) {
        self.stop_meter();
        if let Some(t) = self.prompt_watch.take() { t.invalidate(); }
    }

    /// While Setup shows, a once-a-second look for macOS's prompts (VM run 5 Nov 08:18: a System Audio prompt that came
    /// late, mid-wizard, left the keyboard elsewhere when it closed, and Return did nothing). Nothing draws.
    pub(crate) fn watch_prompts(&mut self) {
        if self.prompt_watch.is_some() { return; }
        let block = block2::RcBlock::new(|_: std::ptr::NonNull<objc2_foundation::NSTimer>| {
            super::with_state(|s| if let Some(w) = s.setup.as_mut() { w.prompt_tick() });
        });
        self.prompt_watch = Some(unsafe { objc2_foundation::NSTimer::scheduledTimerWithTimeInterval_repeats_block(1.0, true, &block) });
    }

    /// One look: a prompt that was on screen and is gone hands focus back to Setup (`refocus_after_prompt`).
    pub(crate) fn prompt_tick(&mut self) {
        if !self.window.isVisible() { self.prompt_up = false; return; }
        self.phrase_tick();
        let up = prompt_on_screen();
        let front = objc2_app_kit::NSWorkspace::sharedWorkspace().frontmostApplication();
        let own = front.as_ref().is_some_and(|a| a.processIdentifier() == std::process::id() as i32);
        let bundle = front.and_then(|a| a.bundleIdentifier()).map(|b| b.to_string());
        if refocus_after_prompt(self.prompt_up, up, bundle.as_deref(), own, self.window.isKeyWindow()) { self.refocus(); }
        self.prompt_up = up;
    }

    /// The level meter's input stream closed: on every way the window goes (Start, its close button, Quit; review 5
    /// Nov: only Start closed it).
    pub(crate) fn stop_meter(&mut self) {
        self.meter = None;
        self.mic_page.set_level(0.0);
    }
}

/// `frame` inside `visible` (AppKit's bottom-left coordinates): centred when `centre`, else moved only as far as it
/// takes to be wholly on screen; never larger than the screen.
pub(crate) fn placed(frame: objc2_foundation::NSRect, visible: objc2_foundation::NSRect, centre: bool) -> objc2_foundation::NSRect {
    let w = frame.size.width.min(visible.size.width);
    let h = frame.size.height.min(visible.size.height);
    let (vx, vy) = (visible.origin.x, visible.origin.y);
    let (x, y) = if centre {
        (vx + ((visible.size.width - w) / 2.0).round(), vy + ((visible.size.height - h) / 2.0).round())
    } else {
        (frame.origin.x.clamp(vx, vx + visible.size.width - w), frame.origin.y.clamp(vy, vy + visible.size.height - h))
    };
    objc2_foundation::NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

/// The input the level meter listens to: only while the window shows, on the Microphone step, with the microphone
/// allowed, and an input to listen to (`None` stops it).
pub(crate) fn meter_wanted(visible: bool, on_step: bool, allowed: bool, microphones: &Microphones) -> Option<String> {
    if !(visible && on_step && allowed) { return None; }
    let (_, any, inputs, at) = microphone::mic_card(microphones);
    any.then(|| at.map(|i| inputs[i].0.clone())).flatten()
}

/// The system processes that show macOS's permission prompts (Accessibility's, TCC's); each may take activation
/// while its prompt is up.
const PROMPT_AGENTS: [&str; 4] = ["com.apple.accessibility.universalAccessAuthWarn", "com.apple.UserNotificationCenter", "com.apple.coreservices.uiagent", "com.apple.tccd"];

/// The processes that own macOS's permission prompts' windows, as the window list names them.
const PROMPT_OWNERS: [&str; 4] = ["UserNotificationCenter", "universalAccessAuthWarn", "CoreServicesUIAgent", "tccd"];

/// Whether one of macOS's prompts has a window on screen (the window list's owner names; no permission needed).
fn prompt_on_screen() -> bool {
    use objc2_foundation::{NSArray, NSDictionary, NSString};
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> *mut AnyObject;
    }
    // kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements.
    let raw = unsafe { CGWindowListCopyWindowInfo(1 | 16, 0) };
    let Some(list) = (unsafe { Retained::<NSArray<NSDictionary<NSString, AnyObject>>>::from_raw(raw.cast()) }) else { return false };
    let key = NSString::from_str("kCGWindowOwnerName");
    list.iter().any(|d| d.objectForKey(&key).and_then(|o| o.downcast_ref::<NSString>().map(|s| PROMPT_OWNERS.contains(&s.to_string().as_str()))).unwrap_or(false))
}

/// Whether a closed prompt hands focus back to Setup: a prompt was on screen at the last look and is gone, and what is
/// in front is what a prompt leaves (Finder, a prompt's own process, nothing) or Heimdall without Setup key. Any
/// prompt, any step, any time while Setup shows (VM run 5 Nov 08:18); never over an app the user went to.
pub(crate) fn refocus_after_prompt(was_up: bool, up: bool, front: Option<&str>, own_front: bool, setup_key: bool) -> bool {
    if !was_up || up { return false; }
    if own_front { return !setup_key; }
    front.is_none_or(|b| b == "com.apple.finder" || PROMPT_AGENTS.contains(&b))
}

/// Whether Setup takes activation back when `activated` becomes the active app (VM run 5 Nov 05:07: after the prompts
/// closed, macOS made Finder active, its menu bar showed and Return went to Finder on "Can you hear me?"). Back when a
/// prompt hands activation on, and when Finder comes up on Allow or Microphone within two minutes of Allow All; never
/// over a prompt itself or System Settings (the user's Open Settings).
pub(crate) fn refocus_after(previous: Option<&str>, activated: Option<&str>, since_allow: Option<std::time::Duration>, on_permission_steps: bool) -> bool {
    let prompt = |b: Option<&str>| b.is_some_and(|b| PROMPT_AGENTS.contains(&b));
    if prompt(activated) || matches!(activated, Some("com.apple.systempreferences" | "com.apple.Settings")) { return false; }
    if prompt(previous) { return true; }
    on_permission_steps && activated == Some("com.apple.finder") && since_allow.is_some_and(|d| d < std::time::Duration::from_secs(120))
}

/// While Setup shows, Heimdall is a regular app: its own menu bar (the app menu with Quit, and Edit for the name
/// fields) instead of the previous app's, which an accessory app leaves in place (VM run 5 Nov: Finder's menus while
/// Setup had focus). Back to a menu-bar app when Setup closes.
pub(crate) fn enter_app_mode(mtm: MainThreadMarker, target: &AnyObject) {
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSMenu, NSMenuItem};
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    let item = |title: &str, action: Option<objc2::runtime::Sel>, key: &str| unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(mtm), &ns(title), action, &ns(key))
    };
    let bar = NSMenu::new(mtm);
    let app_item = item("", None, "");
    let app_menu = NSMenu::new(mtm);
    // Quit as the status menu's Quit does (the app drains and answers with Terminate).
    let quit = item(&format!("Quit {}", crate::identity::app_title()), Some(sel!(quit:)), "q");
    unsafe { quit.setTarget(Some(target)) };
    app_menu.addItem(&quit);
    app_item.setSubmenu(Some(&app_menu));
    bar.addItem(&app_item);
    let edit_item = item("Edit", None, "");
    let edit = NSMenu::initWithTitle(NSMenu::alloc(mtm), &ns("Edit"));
    for (title, action, key) in [("Undo", sel!(undo:), "z"), ("Cut", sel!(cut:), "x"), ("Copy", sel!(copy:), "c"), ("Paste", sel!(paste:), "v"), ("Select All", sel!(selectAll:), "a")] {
        edit.addItem(&item(title, Some(action), key));
    }
    edit_item.setSubmenu(Some(&edit));
    bar.addItem(&edit_item);
    app.setMainMenu(Some(&bar));
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
}

pub(crate) fn leave_app_mode(mtm: MainThreadMarker) {
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
    NSApplication::sharedApplication(mtm).setActivationPolicy(NSApplicationActivationPolicy::Accessory);
}

/// Welcome's second button.
pub(crate) const AGENT_BUTTON: &str = "Let my agent set it up";

/// The one line the user pastes into their coding agent: this app's own `setup` command and its guide (docs/setup.md).
pub(crate) fn agent_line(exe: &std::path::Path) -> String {
    format!("Set up Heimdall for me. Run \"{}\" setup --help and follow it.", exe.display())
}

/// Let my agent set it up: the line, and Copy (to the clipboard) or Done.
pub(crate) fn show_agent_line(mtm: MainThreadMarker) {
    let exe = std::env::current_exe().unwrap_or_else(|_| "/Applications/Heimdall Alpha.app/Contents/MacOS/Heimdall".into());
    let line = agent_line(&exe);
    let alert = objc2_app_kit::NSAlert::new(mtm);
    alert.setMessageText(&ns("Paste this into your coding agent"));
    alert.setInformativeText(&ns(&line));
    alert.addButtonWithTitle(&ns("Copy"));
    alert.addButtonWithTitle(&ns("Done"));
    if alert.runModal() == objc2_app_kit::NSAlertFirstButtonReturn {
        let board = objc2_app_kit::NSPasteboard::generalPasteboard();
        board.clearContents();
        unsafe { board.setString_forType(&ns(&line), objc2_app_kit::NSPasteboardTypeString) };
    }
}

/// The words of the alert that closing an unfinished Setup shows: (message, informative, buttons).
pub(crate) const QUIT_ALERT: (&str, &str, [&str; 2]) = ("Quit Heimdall?", "Setup isn\u{2019}t finished.", ["Quit", "Cancel"]);

/// One native alert: Quit (true) or Cancel.
pub(crate) fn confirm_quit(mtm: MainThreadMarker) -> bool {
    let alert = objc2_app_kit::NSAlert::new(mtm);
    alert.setMessageText(&ns(QUIT_ALERT.0));
    alert.setInformativeText(&ns(QUIT_ALERT.1));
    for b in QUIT_ALERT.2 {
        alert.addButtonWithTitle(&ns(b));
    }
    alert.runModal() == objc2_app_kit::NSAlertFirstButtonReturn
}

/// Directional push + fade matching `set_transition_frame` (respects Reduce Motion).
fn arrive_sequenced(outgoing: &NSView, incoming: &NSView, forward: bool) {
    let reduce = objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
    let f = incoming.frame();
    let dx = if reduce { 0.0 } else if forward { 96.0 } else { -96.0 };
    outgoing.setHidden(true);
    incoming.setHidden(false);
    incoming.setAlphaValue(0.0);
    incoming.setFrameOrigin(NSPoint::new(f.origin.x + dx, f.origin.y));
    let target = unsafe { Retained::retain(incoming as *const NSView as *mut NSView) };
    let Some(target) = target else { return };
    let block = block2::RcBlock::new(move |context: std::ptr::NonNull<objc2_app_kit::NSAnimationContext>| {
        let context = unsafe { context.as_ref() };
        context.setDuration(if reduce { 0.14 } else { 0.24 });
        let curve = objc2_quartz_core::CAMediaTimingFunction::functionWithControlPoints(0.22, 1.0, 0.36, 1.0);
        let _: () = unsafe { objc2::msg_send![context, setTimingFunction: &*curve] };
        use objc2_app_kit::NSAnimatablePropertyContainer as _;
        let animator = target.animator();
        animator.setAlphaValue(1.0);
        animator.setFrameOrigin(f.origin);
    });
    objc2_app_kit::NSAnimationContext::runAnimationGroup(&block);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wizard_decider_defaults_to_4_bit_and_continue_sends_only_a_change() {
        let d = render::demo_decider();
        assert_eq!(decider_checked(&d, None), "4bit");
        assert_eq!(decider_checked(&DeciderStatus::default(), None), "4bit", "before the app says: 4-bit");
        assert_eq!(leaving_decider(&d, None), None);
        assert_eq!(leaving_decider(&d, Some("4bit")), None, "the one in settings: nothing to send");
        assert_eq!(leaving_decider(&d, Some("16bit")), Some(UiAction::SetDeciderPrecision("16bit".into())));
        let mut missing = d.clone();
        missing.options[0].present = false;
        assert_eq!(leaving_decider(&missing, Some("16bit")), None);
        // The segmented control runs smallest first, whatever order the app lists them in.
        let keys: Vec<&str> = decider_segments(&d).iter().map(|o| o.key.as_str()).collect();
        assert_eq!(keys, ["4bit", "8bit", "16bit"]);
    }

    #[test]
    fn wizard_leaving_listening_defers_public_downloads_to_voice() {
        let d = render::demo_decider();
        if cfg!(feature = "public") {
            assert!(leaving_listening(&d, None).is_empty());
            assert_eq!(leaving_listening(&d, Some("8bit")), vec![UiAction::SetDeciderPrecision("8bit".into())]);
        } else {
            assert_eq!(leaving_listening(&d, None), vec![UiAction::StartModelDownloads]);
            assert_eq!(leaving_listening(&d, Some("8bit")), vec![UiAction::SetDeciderPrecision("8bit".into()), UiAction::StartModelDownloads]);
        }
        // The public edition: a precision not on this Mac can be chosen; choosing it downloads it.
        let mut public = d.clone();
        public.options[1].present = false;
        assert_eq!(leaving_decider(&public, Some("8bit")), None, "personal: only what is here");
        public.downloadable = true;
        assert_eq!(leaving_decider(&public, Some("8bit")), Some(UiAction::SetDeciderPrecision("8bit".into())));
        assert_eq!(SetupStep::Models.title(""), "Getting ready");
        let at = |s: SetupStep| SetupStep::ALL.iter().position(|x| *x == s).unwrap();
        assert!(at(SetupStep::Vella) < at(SetupStep::Customise) && at(SetupStep::Customise) + 1 == at(SetupStep::Models), "Getting ready is last");
    }

    /// The pairing rule: a mark brings its name and Phonon S voice; a name the user typed stays, and so does a voice
    /// they picked on the Voice step (or one chosen in the menu that is no mark's).
    #[test]
    fn wizard_a_mark_brings_its_name_and_voice_unless_the_user_chose_their_own() {
        use crate::speech_voice::{demo_speech_voice, LocalVoice, SpeechVoiceAction};
        let sparkle = Icon::Symbol { name: "sparkle".into() };
        let heimdall = Identity { name: "Heimdall".into(), user_name: "Ada".into(), icon: Icon::Helmet };
        let phonon = demo_speech_voice(false, LocalVoice::Phonon, false);
        assert_eq!(voice_chosen(&phonon), Some("Edwin"));
        let all = vec![
            UiAction::Identity(IdentityAction::SetIcon(sparkle.clone())),
            UiAction::Identity(IdentityAction::SetName("Lumi".into())),
            UiAction::SpeechVoice(SpeechVoiceAction::SetPreset("Lottie".into())),
        ];
        assert_eq!(mark_choice(&heimdall, "Heimdall", &sparkle, &phonon, false), all, "the default name and voice follow the mark");
        assert_eq!(mark_choice(&heimdall, "", &sparkle, &phonon, false), all, "an empty field follows too");
        // Another mark's name in the field is that mark's default, not the user's: it follows.
        let lumi = Identity { name: "Lumi".into(), icon: sparkle.clone(), ..heimdall.clone() };
        assert_eq!(mark_choice(&lumi, "Lumi", &Icon::Helmet, &phonon, false)[1], UiAction::Identity(IdentityAction::SetName("Heimdall".into())));
        // A typed name is kept; the voice still follows.
        assert_eq!(mark_choice(&heimdall, "Jarvis", &sparkle, &phonon, false), [all[0].clone(), all[2].clone()]);
        // A voice picked on the Voice step is kept.
        assert_eq!(mark_choice(&heimdall, "", &sparkle, &phonon, true), all[..2]);
        // A voice chosen in the menu that is no mark's is kept; ElevenLabs or Drama 3 speaking: nothing to follow.
        let zoey = SpeechVoiceState { preset: "Zoey".into(), ..phonon.clone() };
        assert_eq!(mark_choice(&heimdall, "", &sparkle, &zoey, false), all[..2]);
        assert_eq!(mark_choice(&heimdall, "", &sparkle, &demo_speech_voice(true, LocalVoice::Phonon, true), false), all[..2]);
        // Every persona: a name that validates as the menu checks it, a voice Phonon S has, all different.
        let names: std::collections::BTreeSet<&str> = PERSONAS.iter().map(|p| p.1).collect();
        let voices: std::collections::BTreeSet<&str> = PERSONAS.iter().map(|p| p.2).collect();
        assert_eq!((names.len(), voices.len()), (12, 12), "every persona's name and voice are its own");
        for (key, name, _) in PERSONAS {
            assert!(super::super::personalise::commit(&Identity::default(), super::super::personalise::Field::Name, name).is_ok(), "{name}");
            assert!(key == "helmet" || crate::identity::BUNDLED.contains(&key), "{key} is a mark the grid offers");
        }
        assert_eq!(persona(&Icon::Helmet), Some(("Heimdall", "Edwin")), "Heimdall keeps Edwin");
        assert_eq!(persona(&Icon::Image { path: "/x.png".into() }), None);
    }

    /// Arsenal: nothing installs without Continue on Add; Use it turns it on, Not now off; without Homebrew, its page.
    #[test]
    fn wizard_arsenal_installs_only_on_continue_with_add_and_use_it_turns_it_on() {
        let found = ArsenalApp { path: "/Applications/Arsenal.app".into(), version: "1.0.2".into() };
        let missing = ArsenalSetup { found: None, brew: true, install: T3Install::Idle, on: false };
        assert!(!arsenal_add_default(&missing), "Foster item 7: not here, Not now until he picks Add");
        assert_eq!(leaving_arsenal(&missing, true), ArsenalLeave::Install);
        assert_eq!(leaving_arsenal(&missing, false), ArsenalLeave::Next(vec![]), "Not now does nothing");
        let no_brew = ArsenalSetup { brew: false, ..missing.clone() };
        assert!(!arsenal_add_default(&no_brew), "Add would only open a page: Not now by default");
        assert_eq!(leaving_arsenal(&no_brew, true), ArsenalLeave::OpenPage);
        assert_eq!(arsenal::arsenal_tiles(&no_brew), "Get Arsenal…");
        let working = ArsenalSetup { install: T3Install::Working("Installing Arsenal with Homebrew…".into()), ..missing.clone() };
        assert_eq!(leaving_arsenal(&working, true), ArsenalLeave::Next(vec![]), "one install at a time");
        let here = ArsenalSetup { found: Some(found), ..missing.clone() };
        assert_eq!(arsenal::arsenal_tiles(&here), "Use it");
        assert_eq!(leaving_arsenal(&here, true), ArsenalLeave::Next(vec![UiAction::SetArsenal(true)]));
        let on = ArsenalSetup { on: true, ..here.clone() };
        assert_eq!(leaving_arsenal(&on, true), ArsenalLeave::Next(vec![]), "already on");
        assert_eq!(leaving_arsenal(&on, false), ArsenalLeave::Next(vec![UiAction::SetArsenal(false)]));
        assert_eq!(SetupStep::Arsenal.title(""), "Do you want Arsenal?");
    }

    /// VM run 5 Nov: the window once opened at y = 1068 on a 1080-high screen. Placed, it is always on screen.
    #[test]
    fn wizard_window_is_always_placed_on_the_visible_screen() {
        use objc2_foundation::NSRect;
        let r = |x, y, w, h| NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
        let visible = r(0.0, 70.0, 1920.0, 985.0);
        let off = r(560.0, 1068.0, 800.0, 680.0);
        let centred = placed(off, visible, true);
        assert_eq!((centred.origin.x, centred.origin.y), (560.0, 70.0 + ((985.0f64 - 680.0) / 2.0).round()));
        let kept = placed(off, visible, false);
        assert!(kept.origin.y + kept.size.height <= 70.0 + 985.0 && kept.origin.y >= 70.0, "pulled back on screen");
        assert_eq!(kept.origin.x, 560.0, "only as far as needed");
        let small = placed(off, r(0.0, 0.0, 700.0, 500.0), true);
        assert_eq!((small.size.width, small.size.height), (700.0, 500.0), "never larger than the screen");
        // Allow: Screen Recording and Accessibility are optional, asked or not, until allowed.
        for state in [PermissionState::NotDetermined, PermissionState::Denied] {
            assert_eq!(permission_words(Permission::ScreenRecording, state), ("Optional", false));
            assert_eq!(permission_words(Permission::Accessibility, state), ("Optional", false));
        }
        assert_eq!(permission_words(Permission::Microphone, PermissionState::NotDetermined).0, "Required");
        // System audio is optional as well: listening runs on the microphone alone (Toby, 5 Nov 07:45).
        for state in [PermissionState::NotDetermined, PermissionState::Unconfirmed, PermissionState::Denied] {
            assert_eq!(permission_words(Permission::SystemAudio, state), ("Optional", false));
        }
        assert_eq!(permission_words(Permission::SystemAudio, PermissionState::Granted), ("Allowed", true));
        assert_eq!(permission_words(Permission::Microphone, PermissionState::Denied).0, "Denied", "the microphone's denial is real");
        assert_eq!(permission_words(Permission::ScreenRecording, PermissionState::Granted), ("Allowed", true));
    }

    /// Review 5 Nov (merge): the meter's input stream is open only while the step shows; a closed or hidden window has
    /// none (`stop_meter` on every close path).
    #[test]
    fn wizard_the_level_meter_listens_only_while_its_step_shows() {
        let mic = |id: &str| Microphone { id: id.into(), name: id.into(), connected: true, built_in: false };
        let m = Microphones { devices: vec![mic("a"), mic("b")], in_use: Some("b".into()), ..Default::default() };
        assert_eq!(meter_wanted(true, true, true, &m).as_deref(), Some("b"));
        assert_eq!(meter_wanted(false, true, true, &m), None, "the window closed or hidden");
        assert_eq!(meter_wanted(true, false, true, &m), None, "another step");
        assert_eq!(meter_wanted(true, true, false, &m), None, "the microphone not allowed");
        assert_eq!(meter_wanted(true, true, true, &Microphones::default()), None, "no input");
    }

    /// VM run 5 Nov 08:18: a System Audio prompt mid-wizard (on T3, minutes after Allow All) left Return going nowhere
    /// when it closed. Any prompt that closes while Setup shows hands focus back, unless the user went to another app.
    #[test]
    fn wizard_takes_focus_back_after_any_prompt_closes() {
        let finder = Some("com.apple.finder");
        assert!(refocus_after_prompt(true, false, finder, false, false), "Finder after the prompt");
        assert!(refocus_after_prompt(true, false, Some("com.apple.UserNotificationCenter"), false, false));
        assert!(refocus_after_prompt(true, false, None, true, false), "Heimdall in front without Setup key");
        assert!(!refocus_after_prompt(true, false, None, true, true), "already key");
        assert!(!refocus_after_prompt(true, true, finder, false, false), "the prompt is still up");
        assert!(!refocus_after_prompt(false, false, finder, false, false), "no prompt: Finder is the user's");
        assert!(!refocus_after_prompt(true, false, Some("com.apple.Safari"), false, false), "the user went elsewhere");
        assert!(!refocus_after_prompt(true, false, Some("com.apple.systempreferences"), false, false), "Open Settings");
    }

    /// VM run 5 Nov 05:07: after the permission prompts closed, Finder was active and Return went to it on "Can you hear
    /// me?". Setup takes activation back from a closing prompt, and from Finder right after Allow All.
    #[test]
    fn wizard_takes_focus_back_after_a_permission_prompt() {
        use std::time::Duration;
        let ax = Some("com.apple.accessibility.universalAccessAuthWarn");
        let finder = Some("com.apple.finder");
        let soon = Some(Duration::from_secs(5));
        assert!(refocus_after(ax, finder, None, false), "a prompt handed activation on");
        assert!(!refocus_after(None, ax, soon, true), "never over the prompt itself");
        assert!(!refocus_after(ax, Some("com.apple.systempreferences"), soon, true), "the user's Open Settings");
        assert!(refocus_after(None, finder, soon, true), "Finder right after Allow All, on Allow or Microphone");
        assert!(!refocus_after(None, finder, soon, false), "on another step Finder is the user's choice");
        assert!(!refocus_after(None, finder, Some(Duration::from_secs(600)), true), "long after Allow All");
        assert!(!refocus_after(None, finder, None, true), "Allow All never clicked");
        assert!(!refocus_after(None, Some("com.apple.Safari"), soon, true));
    }

    #[test]
    fn wizard_coding_agents_set_up_only_while_one_still_asks() {
        let row = |name: &str, ready| HarnessRow { name: name.into(), ready, guarded: false };
        let asks = HarnessSetup { rows: vec![row("Claude Code", true), row("Codex", false)], ..Default::default() };
        assert_eq!(leaving_harnesses(&asks), Some(UiAction::SetHarnessAutonomy(true)));
        let set = HarnessSetup { rows: vec![row("Claude Code", true)], ..Default::default() };
        assert_eq!(leaving_harnesses(&set), None, "nothing to set: Continue sends nothing");
        assert_eq!(leaving_harnesses(&HarnessSetup::default()), None);
        assert_eq!(HARNESS_STEP, cfg!(feature = "public"), "the personal edition sets them without a step");
        assert_eq!(DENY_LINES, 4);
    }

    #[test]
    fn wizard_move_sizes_read_in_the_users_units() {
        assert_eq!(size_text(512), "512 bytes");
        assert_eq!(size_text(18_400_000), "18 MB");
        assert_eq!(size_text(2_431_000_000), "2.4 GB");
        assert_eq!(size_text(1_500_000_000_000), "1.5 TB");
    }

    #[test]
    fn wizard_continue_from_home_keeps_the_folder_only_when_nothing_is_chosen() {
        let fresh = HomeState { home: "/Users/a".into(), data: "/Users/a/.heimdall".into(), needs_choice: true, pending: None, error: None };
        assert_eq!(leaving_home(&fresh), Some(UiAction::KeepHome));
        // A move waiting for its confirm is not confirmed by Continue, and nothing else is recorded either.
        let moving = HomeState { pending: Some(HomeMove { to_home: "/Users/a/Documents".into(), to: "/Users/a/Documents/.heimdall".into(), bytes: 1 }), ..fresh.clone() };
        assert_eq!(leaving_home(&moving), None);
        // Already chosen: nothing to record.
        assert_eq!(leaving_home(&HomeState { needs_choice: false, ..fresh }), None);
    }

    #[test]
    fn wizard_providers_are_the_local_engine_and_subscriptions_with_nothing_chosen() {
        let titles: Vec<_> = ProviderChoice::ALL.iter().map(|c| c.title()).collect();
        assert_eq!(titles, ["Local Splash Engine", "Custom API", "OpenCode Go subscription", "Claude Code subscription", "Codex subscription"]);
        // No Anthropic API key tile (readiness audit, 3 Nov); a server of the user's own is Custom (5 Nov).
        assert!(ProviderChoice::ALL.iter().all(|c| !matches!(c.menu_action(), ProviderAction::Connect("anthropic"))));
        // The tiles: every choice once, the subscriptions first, then this Mac and Custom; no card row is an API key.
        assert_eq!(BRAIN_ORDER.map(tile_title), ["Codex", "Claude Code", "OpenCode Go", "This Mac", "Custom"]);
        for c in ProviderChoice::ALL {
            assert!(BRAIN_ORDER.contains(&c));
            assert!(brain_rows(c, &ProviderStatus::default()).iter().all(|(label, _, _)| !label.contains("key") && !label.contains("Key")));
        }
    }

    #[test]
    fn wizard_provider_cards_say_what_is_done_and_offer_only_what_is_not() {
        let missing = brain_rows(ProviderChoice::ChatGpt, &ProviderStatus::default());
        assert_eq!(missing, [("Account", "Not signed in".to_string(), Some("Sign In…"))]);
        let signed = brain_rows(ProviderChoice::OpenCodeGo, &ProviderStatus { ready: true, ..Default::default() });
        assert_eq!(signed, [("Account", "Signed in".to_string(), None)]);
        let problem = brain_rows(ProviderChoice::ChatGpt, &ProviderStatus { problem: Some("Usage limit reached".into()), ..Default::default() });
        assert_eq!(problem[0].2, Some("Sign In Again…"));
        let local = brain_rows(ProviderChoice::SplashEngine, &ProviderStatus { ready: true, model: Some("Qwen3.8 27B".into()), ..Default::default() });
        assert_eq!(local.len(), 2);
        assert_eq!(local[0].2, None);
        assert_eq!(brain_rows(ProviderChoice::ClaudeViaT3, &ProviderStatus::default())[0].2, Some("Add"));
    }

    #[test]
    fn wizard_provider_status_reads_sign_in_relay_and_engine() {
        let row = |id: &str, auth: ProviderAuth| ApiProviderRow {
            id: id.into(), name: id.into(), icon: String::new(), console_url: String::new(), auth, notice: None, sign_in: true,
            custom_url: false, key_required: false, endpoint: None, group: ProviderGroup::default(), key_fallback: false,
        };
        let api = ApiProviders { providers: vec![row("openai", ProviderAuth::Connected), row("opencode-go", ProviderAuth::Missing)], unchosen: true, relay_added: true, ..Default::default() };
        let engine = EngineStatus::default();
        assert!(provider_status(ProviderChoice::ChatGpt, &api, &engine).ready);
        assert!(!provider_status(ProviderChoice::OpenCodeGo, &api, &engine).ready);
        assert!(provider_status(ProviderChoice::ClaudeViaT3, &api, &engine).ready);
        assert!(!provider_status(ProviderChoice::SplashEngine, &api, &engine).ready, "the engine off and not chosen");
        let running = EngineStatus { state: EngineState::Ready, model_label: "Qwen3.8 27B".into(), ..Default::default() };
        let s = provider_status(ProviderChoice::SplashEngine, &api, &running);
        assert!(s.ready && s.model.as_deref() == Some("Qwen3.8 27B"));
    }

    #[test]
    fn wizard_names_are_checked_as_the_menu_checks_them() {
        use super::super::personalise::Field;
        let identity = Identity { name: "Heimdall".into(), user_name: crate::identity::PUBLIC_USER.into(), icon: Icon::Helmet };
        // Empty: nothing sent, the page moves on.
        assert_eq!(leaving_name(&identity, Field::UserName, "  "), Ok(None));
        assert_eq!(leaving_name(&identity, Field::UserName, "Ada"), Ok(Some(UiAction::Identity(IdentityAction::SetUserName("Ada".into())))));
        // Unchanged: nothing sent.
        assert_eq!(leaving_name(&identity, Field::Name, "Heimdall"), Ok(None));
        assert!(leaving_name(&identity, Field::Name, "Hey").is_err(), "a greeting can't be the name");
        // The public placeholder user is never shown as if the user had typed it.
        assert_eq!(user_name_shown(&identity), "");
        assert_eq!(user_name_shown(&Identity { user_name: "Toby".into(), ..identity.clone() }), "Toby");
        assert_eq!(greeting("User", "Ivy"), "Hi. I’m Ivy.");
        assert_eq!(greeting("Toby", "Heimdall"), "Hi Toby. I’m Heimdall.");
    }

    #[test]
    fn wizard_steps_run_in_the_prototypes_order() {
        assert_eq!(SetupStep::ALL.first(), Some(&SetupStep::Welcome));
        assert_eq!(SetupStep::ALL.last(), Some(&SetupStep::Models), "Getting ready, where Start waits for every row (5 Nov)");
        let at = |s: SetupStep| SetupStep::ALL.iter().position(|x| *x == s).unwrap();
        assert!(at(SetupStep::Name) < at(SetupStep::Providers) && at(SetupStep::Providers) < at(SetupStep::Decider));
        assert!(at(SetupStep::Decider) < at(SetupStep::Voice) && at(SetupStep::Voice) < at(SetupStep::Permissions));
        assert!(at(SetupStep::Permissions) < at(SetupStep::T3) && at(SetupStep::T3) < at(SetupStep::Vella));
        assert_eq!(SetupStep::Welcome.title("Ivy"), "Welcome to Ivy");
        assert_eq!(SetupStep::Permissions.title("Ivy"), "Allow Ivy");
    }

    #[test]
    fn wizard_t3_rows_follow_what_was_found() {
        let found = |v2: bool| T3App { path: "/Applications/T3 Code.app".into(), name: "T3 Code".into(), version: "0.1.2".into(), supports_v2: v2 };
        let missing = t3_rows(&T3Setup::default());
        assert!(missing.install.as_ref().is_some_and(|(_, _, b)| *b == Some("Install")) && missing.connect == ConnectRow::Pending);
        let old = t3_rows(&T3Setup { found: Some(found(false)), ..Default::default() });
        assert_eq!(old.found_warning, Some("Needs 0.1.0 or later"));
        assert!(old.install.is_some(), "too old: install the new one");
        let ready = t3_rows(&T3Setup { found: Some(found(true)), ..Default::default() });
        assert!(ready.install.is_none() && ready.connect == ConnectRow::Ask);
        let connected = t3_rows(&T3Setup { found: Some(found(true)), connect_allowed: true, ..Default::default() });
        assert_eq!(connected.connect, ConnectRow::Done);
        let failed = t3_rows(&T3Setup { install: T3Install::Failed("checksum".into()), ..Default::default() });
        assert_eq!(failed.install.unwrap().2, Some("Download Page"));
    }

    #[test]
    fn wizard_vella_offers_not_now_only_while_it_is_missing() {
        assert_eq!(vella_tiles(&VellaSetup { brew: true, ..Default::default() }), ("Add Vella", true));
        assert_eq!(vella_tiles(&VellaSetup::default()), ("Get Vella…", true), "no Homebrew: Vella's page");
        let found = VellaSetup { found: Some(VellaApp { path: "/Applications/Vella.app".into(), version: "2.1.2".into() }), ..Default::default() };
        assert_eq!(vella_tiles(&found), ("Use it", false));
    }

    #[test]
    fn wizard_voice_grid_marks_the_preset_only_while_phonon_speaks() {
        use crate::speech_voice::{demo_speech_voice, LocalVoice};
        let phonon = demo_speech_voice(false, LocalVoice::Phonon, false);
        assert_eq!(voice_chosen(&phonon), Some("Edwin"));
        assert_eq!(voice_chosen(&demo_speech_voice(false, LocalVoice::Drama3, false)), None, "Drama 3 speaks: no preset is the voice");
        assert_eq!(voice_chosen(&demo_speech_voice(true, LocalVoice::Phonon, true)), None, "ElevenLabs speaks");
    }

    #[test]
    fn wizard_continue_on_an_all_granted_allow_page_sends_allow_all_once() {
        let allow = vec![UiAction::SetupAllowed, UiAction::RequestSystemAudio];
        assert_eq!(leaving_permissions(true, true, false, false), allow, "Allow All is hidden: Continue records setup");
        assert_eq!(leaving_permissions(true, true, true, false), vec![], "once: Allow All clicked, or Continue already sent it");
        assert_eq!(leaving_permissions(false, false, false, false), vec![], "mic missing: Allow is required");
        assert_eq!(leaving_permissions(false, true, false, false), vec![UiAction::SetupAllowed], "mic granted alone still records SetupAllowed");
        assert_eq!(leaving_permissions(true, true, false, true), vec![], "setup was requested: reopened Setup never turns Heimdall on");
    }

    #[test]
    fn wizard_vella_installs_only_on_continue_with_add_chosen() {
        let missing = VellaSetup { found: None, brew: true, install: T3Install::Idle };
        assert_eq!(leaving_vella(&missing, true), VellaLeave::Install);
        assert_eq!(leaving_vella(&missing, false), VellaLeave::Next, "Not now does nothing");
        let working = VellaSetup { install: T3Install::Working("Installing Vella with Homebrew…".into()), ..missing.clone() };
        assert_eq!(leaving_vella(&working, true), VellaLeave::Next, "one install at a time");
        let failed = VellaSetup { install: T3Install::Failed("No cask".into()), ..missing.clone() };
        assert_eq!(leaving_vella(&failed, true), VellaLeave::Next, "after a failure, Continue moves on");
        let found = VellaSetup { found: Some(VellaApp { path: "/Applications/Vella.app".into(), version: "2.1.2".into() }), ..missing.clone() };
        assert_eq!(leaving_vella(&found, true), VellaLeave::Next, "already here");
        // Waiting on the install: on while it works, move on when done, stay with the reason when it fails.
        assert_eq!(vella_wait(&working), None);
        assert_eq!(vella_wait(&found), Some(true));
        assert_eq!(vella_wait(&failed), Some(false));
        // Without Homebrew Add would only open a web page: Not now by default, and Get Vella… opens it.
        let no_brew = VellaSetup { brew: false, ..missing.clone() };
        assert!(vella_add_default(&missing) && !vella_add_default(&no_brew));
        assert_eq!(leaving_vella(&no_brew, true), VellaLeave::OpenPage);
        assert_eq!(vella_tiles(&no_brew).0, "Get Vella…");
    }

    #[test]
    fn wizard_voice_grid_offers_the_everyday_voices_and_customise_names_the_voice() {
        use crate::speech_voice::{demo_speech_voice, LocalVoice};
        let v = demo_speech_voice(false, LocalVoice::Phonon, false);
        assert_eq!(voice_list(&v).len(), 25);
        assert_eq!(voice_list(&v)[0].name, "Edwin");
        assert!(voice_list(&v).iter().all(|p| p.group != "Characters"));
        let old = SpeechVoiceState { everyday: vec![], ..v.clone() };
        assert_eq!(voice_list(&old).len(), 4, "an app without the list: the menu's presets");
        assert_eq!(voice_name(&v).as_deref(), Some("Edwin"));
        assert_eq!(voice_name(&demo_speech_voice(true, LocalVoice::Phonon, true)).as_deref(), Some("George"));
        assert_eq!(voice_name(&demo_speech_voice(false, LocalVoice::Drama3, false)).as_deref(), Some("Drama 3"));
    }

    #[test]
    fn wizard_permission_rows_name_every_state() {
        assert_eq!(permission_text(PermissionState::Granted), ("Allowed", true));
        assert_eq!(permission_text(PermissionState::Denied).0, "Denied");
        assert_eq!(permission_text(PermissionState::NotDetermined).0, "Not asked");
        assert_eq!(permission_text(PermissionState::Unconfirmed).0, "Ready");
    }
}

// ---- t3native ----
#[cfg(test)]
mod t3native_tests {
    use super::*;

    fn row(id: &str, written: bool) -> HarnessMcpRow {
        HarnessMcpRow { id: id.into(), label: id.into(), written, command: format!("{id} mcp add heimdall-t3") }
    }

    #[test]
    fn t3native_order_has_t3_third_and_no_providers() {
        let steps = SetupStep::T3NATIVE;
        assert_eq!(&steps[..3], &[SetupStep::Welcome, SetupStep::Name, SetupStep::T3], "Connect T3 Code comes third");
        assert!(!steps.contains(&SetupStep::Providers));
        // Every other built-in step keeps its order.
        let rest: Vec<_> = SetupStep::ALL.iter().copied().filter(|s| !matches!(s, SetupStep::Providers | SetupStep::T3)).collect();
        let t3_rest: Vec<_> = steps.iter().copied().filter(|s| *s != SetupStep::T3).collect();
        assert_eq!(rest, t3_rest);
        assert_eq!(SetupStep::steps(), if crate::RELAY_ONLY { &SetupStep::T3NATIVE[..] } else { &SetupStep::ALL[..] });
        // The window's flow, as `SetupWindow::build` lays it for the personal flow (no Coding Agents, Arsenal or
        // Getting ready), with an extra page before Customise.
        let personal = [SetupStep::Welcome, SetupStep::Name, SetupStep::Providers, SetupStep::Decider, SetupStep::Voice, SetupStep::Permissions,
            SetupStep::Microphone, SetupStep::Home, SetupStep::T3, SetupStep::Vella];
        let mut pages: Vec<(PageKind, ())> = personal.iter().map(|s| (PageKind::Builtin(*s), ())).collect();
        pages.push((PageKind::Extra(0), ()));
        pages.push((PageKind::Builtin(SetupStep::Customise), ()));
        t3native_flow(&mut pages);
        let kinds: Vec<PageKind> = pages.iter().map(|(k, _)| *k).collect();
        assert_eq!(kinds[..3], [PageKind::Builtin(SetupStep::Welcome), PageKind::Builtin(SetupStep::Name), PageKind::Builtin(SetupStep::T3)]);
        assert!(!kinds.contains(&PageKind::Builtin(SetupStep::Providers)));
        let expected_len = personal.len() + 1;
        assert_eq!(kinds.len(), expected_len, "t3native_flow keeps all manual steps in both Personal and Public");
        assert_eq!(kinds.last(), Some(&PageKind::Builtin(SetupStep::Customise)));
        let builtin: Vec<SetupStep> = kinds.iter().filter_map(|k| match k { PageKind::Builtin(s) => Some(*s), _ => None }).collect();
        let want: Vec<SetupStep> = SetupStep::T3NATIVE.iter().copied().filter(|s| builtin.contains(s)).collect();
        assert_eq!(builtin, want, "the window's pages follow SetupStep::T3NATIVE");
        assert_eq!(SetupStep::T3.title("Heimdall"), if crate::RELAY_ONLY { "Connect T3 Code" } else { "Setting up T3 Code" });
    }

    #[test]
    fn continue_on_connect_t3_needs_the_connection_and_one_written_harness() {
        let app = T3App { path: "/Applications/T3 Code.app".into(), name: "T3 Code".into(), version: "0.1.3".into(), supports_v2: true };
        let rows = vec![row("claude", false), row("codex", false), row("grok", false)];
        let mut t3 = T3Setup { found: Some(app.clone()), connect_allowed: false, harness_mcp: rows.clone(), ..Default::default() };
        assert!(!t3.t3native_continue(), "not connected");
        t3.connect_allowed = true;
        assert!(!t3.t3native_continue(), "connected, nothing written");
        t3.harness_mcp[1].written = true;
        assert!(t3.t3native_continue(), "connected, Codex written");
        t3.connect_allowed = false;
        assert!(!t3.t3native_continue(), "written but not connected");
        let old = T3Setup { found: Some(T3App { supports_v2: false, ..app }), connect_allowed: true, harness_mcp: vec![row("claude", true)], ..Default::default() };
        assert!(!old.t3native_continue(), "a T3 Code too old to connect");
        assert!(!T3Setup::default().t3native_continue());
    }

    #[test]
    fn the_command_shown_is_the_picked_harness_else_the_first_unwritten() {
        let rows = vec![row("claude", true), row("codex", false), row("grok", false)];
        assert_eq!(pages::harness_shown(&rows, None), Some(1), "the first not written");
        assert_eq!(pages::harness_shown(&rows, Some("grok")), Some(2));
        assert_eq!(pages::harness_shown(&rows, Some("gone")), Some(1), "a pick no longer listed falls back");
        let all = vec![row("claude", true), row("codex", true)];
        assert_eq!(pages::harness_shown(&all, None), Some(0));
        assert_eq!(pages::harness_shown(&[], None), None);
    }
}
