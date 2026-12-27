//! App engine picker and host initialization for Engine Packages v1.
//!
//! Owns:
//! - One-time host initialization (`init_host`) registering all first-party built-in providers
//!   before `heimdall_engines::init(data_root)`.
//! - Safe off-main switching, effective current option tracking, switching/ready/fallback state,
//!   and short safe error reporting (never leaking raw paths, prompts, arbitrary errors, sample
//!   data, asset names, or local defaults onto the phone wire).
//! - Live refresh/discovery without restart (manifest scan only, zero code execution).
//! - Single catalog projection feeding both the Mac menu (`ui::EnginePackagesState`) and the
//!   phone settings frame (`phone_items`), enforcing no executable trust grants from the phone.
//! - Local author documentation (overview, wire protocol and per-capability docs), bundled into the binary from
//!   `docs/engines/` and written fresh to `<data_root>/engine-docs/` when opened (never a stale or foreign copy).
//! - Local trust bound to the content the menu showed: every Mac switch goes through
//!   `heimdall_engines::select_checked` with the content hash the row or alert showed, and only an explicit local
//!   approval of a custom executable may grant trust. Plain selections never grant it; the phone stays on
//!   approved content only (`select(.., local = false)`) and never sees a hash.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use anyhow::{bail, Result};
use heimdall_engines::Capability;
use serde_json::{json, Value};

pub const LEGACY_OPTION: &str = "legacy";
pub const LEGACY_TITLE: &str = "Current setting";
pub const REFRESH_SETTING_ID: &str = "engine.refresh";
pub const ENGINE_PROTOCOL_VERSION: u64 = 1;
/// The package's files changed since the menu showed it (or while it was approved): nothing ran or was trusted.
pub const STALE_CHOICE: &str = "Engine changed; choose it again";

/// How a switch reaches the host: the phone's trusted-only select, or the Mac's checked select.
#[derive(Clone, Copy)]
enum Switch<'a> {
    Phone,
    Local { approve_custom: bool, expected_hash: Option<&'a str> },
}

pub const ALL_CAPABILITIES: [Capability; 5] = [
    Capability::Decider,
    Capability::Speech,
    Capability::Transcription,
    Capability::Gaze,
    Capability::Gesture,
];

/// Registers all host-supported built-in providers prior to `heimdall_engines::init`.
pub fn register_builtins() {
    heimdall_engines::register_builtin(Capability::Decider, "v8");
    heimdall_engines::register_builtin(Capability::Decider, "v9");
    heimdall_engines::register_builtin(Capability::Speech, "phonon");
    heimdall_engines::register_builtin(Capability::Speech, "pokka-mini");
    heimdall_engines::register_builtin(Capability::Speech, "pokka-full");
    #[cfg(not(feature = "public"))]
    heimdall_engines::register_builtin(Capability::Speech, "drama3");
    heimdall_engines::register_builtin(Capability::Transcription, "parakeet");
    #[cfg(not(feature = "public"))]
    heimdall_engines::register_builtin(Capability::Gaze, "native-gaze");

}

/// Initializes the shared process engine host once from `crates/app` with `data_root`.
/// Built-in providers are always registered before `init`.
///
/// Blocking: it scans and hashes every package and starts a saved, still-approved external engine (its process and
/// handshake). Only the live app calls it, through `start_host`, off the launch path; the replay, remote-lab and other
/// CLI modes never do, so nothing saved in a profile runs there (their engines stay `legacy`).
pub fn init_host(data_root: &Path) -> Result<()> {
    register_builtins();
    heimdall_engines::init(data_root)
}

/// Called after a capability's selection settled (a switch, a refused switch, or the host's start restoring a saved
/// choice): the live app sends `UiAction::EngineSettled` to its pipeline, which reconciles the decider without a
/// restart.
pub type SettledHook = Arc<dyn Fn(Capability) + Send + Sync>;

/// The live app's pipeline hook (`SettledHook`); attach it before `start_host`.
pub fn attach_pipeline(hook: SettledHook) {
    *live().settled.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
}

/// Starts the shared host on its own thread: launch and the UI never wait for the scan, the hashing or a saved
/// engine's handshake. Until it is ready every capability reads `switching` on the Mac (no click goes through), the
/// phone gets no engine items, choices are refused with a short 503, and Heimdall runs its current settings
/// (`legacy`). Ready, the menu and the phone get fresh snapshots and the pipeline is told each capability settled.
/// A failed start leaves the host uninitialized: everything stays `legacy`, which is the fallback.
pub fn start_host(data_root: PathBuf) {
    let picker = Arc::clone(live());
    picker.set_starting(true);
    picker.notify_attached();
    let worker = Arc::clone(&picker);
    let spawned = std::thread::Builder::new().name("engine-init".into()).spawn(move || {
        if let Err(e) = init_host(&data_root) {
            eprintln!("engines: host init failed; current settings stay: {e:#}");
        }
        worker.set_starting(false);
        worker.notify_attached();
        crate::remote_settings::notify_engine_changed();
        for cap in ALL_CAPABILITIES {
            if worker.is_available(cap) {
                worker.settled(cap);
            }
        }
    });
    if let Err(e) = spawned {
        eprintln!("engines: could not start the engine host thread; current settings stay: {e}");
        picker.set_starting(false);
        picker.notify_attached();
    }
}

/// Whether `cap` is available in this Heimdall build.
pub fn capability_available(cap: Capability) -> bool {
    match cap {
        Capability::Decider | Capability::Speech | Capability::Transcription => true,
        Capability::Gaze => cfg!(all(feature = "camera", not(feature = "public"))),
        Capability::Gesture => cfg!(all(feature = "t3native", feature = "camera", not(feature = "public"))),
    }
}

pub fn cap_index(cap: Capability) -> usize {
    match cap {
        Capability::Decider => 0,
        Capability::Speech => 1,
        Capability::Transcription => 2,
        Capability::Gaze => 3,
        Capability::Gesture => 4,
    }
}

pub fn capability_title(cap: Capability) -> &'static str {
    match cap {
        Capability::Decider => "Decider",
        Capability::Speech => "Speech",
        Capability::Transcription => "Transcription",
        Capability::Gaze => "Gaze",
        Capability::Gesture => "Gesture",
    }
}

pub fn phone_item_id(cap: Capability) -> String {
    format!("engine.{}", cap.key())
}

pub fn phone_item_title(cap: Capability) -> String {
    format!("{} engine", capability_title(cap))
}

pub fn parse_phone_item_id(id: &str) -> Option<Capability> {
    id.strip_prefix("engine.").and_then(Capability::from_key)
}

/// Thin seam over `heimdall_engines` public API so offline regression tests can exercise
/// off-main switching, refusal, fallback, refresh, and error sanitization without mutating
/// global process `OnceLock` state.
pub trait EngineHost: Send + Sync {
    fn refresh(&self) -> Result<()>;
    fn options(&self, cap: Capability, local: bool) -> Vec<(String, String)>;
    fn current(&self, cap: Capability) -> String;
    fn state(&self, cap: Capability) -> &'static str;
    fn revision(&self) -> u64;
    /// The phone's (trusted-only) switch; the picker always passes `local = false`.
    fn select(&self, cap: Capability, option: &str, local: bool) -> Result<()>;
    /// A Mac menu switch: the host verifies the package against `expected_hash` (the content the row or alert showed)
    /// and refuses other content; it grants new trust only when `approve_custom` is set (an explicit local approval of
    /// a custom executable). `legacy` and built-in profiles pass with no trust involved.
    /// A host without it (a phone-only test host) refuses every Mac switch, which runs and trusts nothing.
    fn select_checked(&self, _cap: Capability, _option: &str, _approve_custom: bool, _expected_hash: Option<&str>) -> Result<()> {
        bail!("checked engine selection unavailable")
    }
    /// The verified content pin of `option` (`pkg:<id>`) for `cap` in the current catalog; `None` for `legacy`, an
    /// unknown option, or another capability's package.
    fn pin(&self, _cap: Capability, _option: &str) -> Option<String> {
        None
    }
}

struct LiveHost;

impl EngineHost for LiveHost {
    fn refresh(&self) -> Result<()> {
        heimdall_engines::refresh()
    }
    fn options(&self, cap: Capability, local: bool) -> Vec<(String, String)> {
        heimdall_engines::options(cap, local)
    }
    fn current(&self, cap: Capability) -> String {
        heimdall_engines::current(cap)
    }
    fn state(&self, cap: Capability) -> &'static str {
        heimdall_engines::state(cap)
    }
    fn revision(&self) -> u64 {
        heimdall_engines::revision()
    }
    fn select(&self, cap: Capability, option: &str, local: bool) -> Result<()> {
        heimdall_engines::select(cap, option, local)
    }
    fn select_checked(&self, cap: Capability, option: &str, approve_custom: bool, expected_hash: Option<&str>) -> Result<()> {
        heimdall_engines::select_checked(cap, option, approve_custom, expected_hash)
    }
    fn pin(&self, cap: Capability, option: &str) -> Option<String> {
        let id = option.strip_prefix(heimdall_engines::PKG_PREFIX)?;
        heimdall_engines::catalog()
            .get(id)
            .filter(|e| e.manifest.capability == cap)
            .map(|e| e.content_hash.clone())
    }
}

/// Maps any raw host/transport/IO error to an HTTP status and a short, safe, static message.
/// Never forwards raw paths, prompts, arbitrary error text, sample data, or asset names.
pub fn classify_error(err: &anyhow::Error) -> (u16, &'static str) {
    let msg = format!("{err:#}").to_ascii_lowercase();
    if msg.contains("approv") || msg.contains("trust") {
        (403, "Approve this engine on your Mac first")
    } else if msg.contains("modified") || msg.contains("changed") || msg.contains("digest") || msg.contains("hash") {
        // The files differ from the catalog's (the host refuses before running anything): pick it again after a rescan.
        (409, STALE_CHOICE)
    } else if msg.contains("unknown")
        || msg.contains("not found")
        || msg.contains("missing")
        || msg.contains("unavailable")
    {
        (400, "Engine option is unavailable")
    } else if msg.contains("timeout") || msg.contains("timed out") {
        (503, "Engine timed out; keeping current setting")
    } else if msg.contains("handshake") || msg.contains("protocol") || msg.contains("manifest") {
        (409, "Engine failed validation; keeping current setting")
    } else {
        (409, "Could not switch engine; keeping current setting")
    }
}

/// Sanitizes an option label so control characters or overly long strings never reach the menu or phone.
pub fn safe_label(id: &str, raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(64)
        .collect();
    if id == LEGACY_OPTION && (cleaned.is_empty() || cleaned.eq_ignore_ascii_case(LEGACY_OPTION)) {
        LEGACY_TITLE.to_owned()
    } else if cleaned.is_empty() {
        if id == LEGACY_OPTION {
            LEGACY_TITLE.to_owned()
        } else {
            "Custom engine".to_owned()
        }
    } else {
        cleaned
    }
}

fn normalize_current(raw: String) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        LEGACY_OPTION.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn normalize_state(raw: &str) -> &'static str {
    match raw {
        "switching" => "switching",
        "fallback" => "fallback",
        _ => "ready",
    }
}

#[derive(Default)]
struct CapTrack {
    switching_gen: Option<u64>,
    last_error: Option<String>,
    error_rev: u64,
}

#[derive(Default)]
struct PickerInner {
    caps: [CapTrack; 5],
    next_gen: u64,
    ui_epoch: u64,
}

#[derive(Default)]
struct UiSink {
    ui: Option<ui::Ui>,
    data_root: Option<PathBuf>,
}

/// Coordinates off-main switching, live refresh, and consistent Mac/phone projections over one host.
pub struct Picker {
    host: Arc<dyn EngineHost>,
    available: fn(Capability) -> bool,
    inner: Mutex<PickerInner>,
    switch_locks: [Mutex<()>; 5],
    sink: Mutex<UiSink>,
    /// The host is being started (`start_host`): nothing is selectable yet.
    starting: AtomicBool,
    settled: Mutex<Option<SettledHook>>,
}

static LIVE: LazyLock<Arc<Picker>> =
    LazyLock::new(|| Arc::new(Picker::new(Arc::new(LiveHost), capability_available)));

/// Process-wide live picker backed by `heimdall_engines`.
pub fn live() -> &'static Arc<Picker> {
    &LIVE
}

/// Attaches the Mac UI handle and data root so switches/refreshes from either the Mac or phone
/// push updated menu rows without restart.
pub fn attach_ui(ui: ui::Ui, data_root: PathBuf) {
    let mut sink = live().sink.lock().unwrap_or_else(|e| e.into_inner());
    sink.ui = Some(ui);
    sink.data_root = Some(data_root);
}

impl Picker {
    pub fn new(host: Arc<dyn EngineHost>, available: fn(Capability) -> bool) -> Self {
        Self {
            host,
            available,
            inner: Mutex::new(PickerInner::default()),
            switch_locks: std::array::from_fn(|_| Mutex::new(())),
            sink: Mutex::new(UiSink::default()),
            starting: AtomicBool::new(false),
            settled: Mutex::new(None),
        }
    }

    pub fn is_starting(&self) -> bool {
        self.starting.load(Ordering::SeqCst)
    }

    fn set_starting(&self, on: bool) {
        self.starting.store(on, Ordering::SeqCst);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !on {
            // Refusals while it started ("still starting") say nothing about the host now ready.
            for cap in &mut inner.caps {
                cap.last_error = None;
            }
        }
        inner.ui_epoch = inner.ui_epoch.wrapping_add(1);
    }

    /// Tells the attached pipeline (if any) that `cap`'s selection settled. Called with no lock held.
    fn settled(&self, cap: Capability) {
        let hook = self.settled.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(hook) = hook {
            hook(cap);
        }
    }

    pub fn is_available(&self, cap: Capability) -> bool {
        (self.available)(cap)
    }

    /// Cheap change-detection key combining core catalog revision and local switching/error epoch.
    pub fn state_key(&self) -> String {
        let rev = self.host.revision();
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut states = String::new();
        for cap in ALL_CAPABILITIES {
            if !(self.available)(cap) {
                continue;
            }
            let t = &inner.caps[cap_index(cap)];
            let sw = if t.switching_gen.is_some() { "s" } else { "r" };
            states.push_str(sw);
            states.push(':');
            states.push_str(self.host.state(cap));
            states.push(',');
        }
        format!("{rev}:{}:{}:{states}", inner.ui_epoch, self.is_starting())
    }

    /// Re-scans package manifests from disk without running any code or granting trust.
    pub fn refresh(&self) -> Result<()> {
        self.host.refresh()?;
        let rev = self.host.revision();
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            for cap in &mut inner.caps {
                if cap.error_rev != rev {
                    cap.last_error = None;
                }
            }
            inner.ui_epoch = inner.ui_epoch.wrapping_add(1);
        }
        self.notify_attached();
        Ok(())
    }

    /// Runs `refresh()` on a background thread so neither the UI main thread nor the live loop blocks.
    pub fn refresh_async(self: &Arc<Self>, data_root: PathBuf, ui: Option<ui::Ui>) {
        let picker = Arc::clone(self);
        let _ = std::thread::Builder::new()
            .name("engine-refresh".into())
            .spawn(move || {
                if let Err(e) = picker.refresh() {
                    eprintln!("engines: refresh failed: {e:#}");
                    return;
                }
                if let Some(u) = ui {
                    u.send(ui::UiUpdate::EnginePackages(picker.ui_state(&data_root)));
                }
                crate::remote_settings::notify_engine_changed();
            });
    }

    /// Validates an option against the current catalog without running any code or granting trust.
    /// When `local == false` (phone), unapproved custom packages are refused with 403.
    pub fn validate_choice(
        &self,
        cap: Capability,
        option: &str,
        local: bool,
    ) -> std::result::Result<(), (u16, &'static str)> {
        if !(self.available)(cap) {
            return Err((400, "Engine capability is unavailable on this Mac"));
        }
        if self.is_starting() {
            return Err((503, "Engines are still starting"));
        }
        if option == LEGACY_OPTION {
            return Ok(());
        }
        let allowed = self.host.options(cap, local);
        if allowed.iter().any(|(id, _)| id == option) {
            return Ok(());
        }
        if !local {
            let local_opts = self.host.options(cap, true);
            if local_opts.iter().any(|(id, _)| id == option) {
                return Err((403, "Approve this engine on your Mac first"));
            }
        }
        Err((400, "Unknown engine option"))
    }

    /// A phone (or any non-Mac) choice: never grants executable trust (`local = false`). Blocking; runs on the
    /// phone's HTTP worker, off the main thread.
    pub fn select_phone_sync(&self, cap: Capability, option: &str) -> std::result::Result<(), (u16, &'static str)> {
        self.switch_sync(cap, option, Switch::Phone)
    }

    /// Blocking switch intended to run off the main thread (phone HTTP worker or switch thread).
    /// Marks the capability as `"switching"` while in flight; pending selection is never reported
    /// as success (`current` remains the previous effective option until `select` succeeds).
    /// Private: the phone's switch is trusted-only, and a Mac switch is reached only through `select_local_sync`'s
    /// gate and goes to the host's checked select. The trusting `select(.., local = true)` is never called.
    fn switch_sync(
        &self,
        cap: Capability,
        option: &str,
        how: Switch<'_>,
    ) -> std::result::Result<(), (u16, &'static str)> {
        let local = !matches!(how, Switch::Phone);
        self.validate_choice(cap, option, local)?;

        let idx = cap_index(cap);
        let my_gen = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.next_gen = inner.next_gen.wrapping_add(1).max(1);
            let g = inner.next_gen;
            inner.caps[idx].switching_gen = Some(g);
            inner.caps[idx].last_error = None;
            inner.ui_epoch = inner.ui_epoch.wrapping_add(1);
            g
        };
        self.notify_attached();
        crate::remote_settings::notify_engine_changed();

        let _cap_guard = self.switch_locks[idx].lock().unwrap_or_else(|e| e.into_inner());
        let outcome = match how {
            Switch::Phone => self.host.select(cap, option, false),
            Switch::Local { approve_custom, expected_hash } => {
                self.host.select_checked(cap, option, approve_custom, expected_hash)
            }
        };

        let result = match outcome {
            Ok(()) => {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                if inner.caps[idx].switching_gen == Some(my_gen) {
                    inner.caps[idx].switching_gen = None;
                    inner.caps[idx].last_error = None;
                }
                inner.ui_epoch = inner.ui_epoch.wrapping_add(1);
                Ok(())
            }
            Err(e) => {
                eprintln!(
                    "engines: switch {} -> {} (local={}) failed: {e:#}",
                    cap.key(),
                    option,
                    local
                );
                let (status, safe_msg) = classify_error(&e);
                let rev = self.host.revision();
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                if inner.caps[idx].switching_gen == Some(my_gen) {
                    inner.caps[idx].switching_gen = None;
                    inner.caps[idx].last_error = Some(safe_msg.to_owned());
                    inner.caps[idx].error_rev = rev;
                }
                inner.ui_epoch = inner.ui_epoch.wrapping_add(1);
                Err((status, safe_msg))
            }
        };

        self.notify_attached();
        crate::remote_settings::notify_engine_changed();
        self.settled(cap);
        result
    }

    fn record_error(&self, cap: Capability, msg: &'static str) {
        let rev = self.host.revision();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let idx = cap_index(cap);
        inner.caps[idx].last_error = Some(msg.to_owned());
        inner.caps[idx].error_rev = rev;
        inner.ui_epoch = inner.ui_epoch.wrapping_add(1);
    }

    /// The checks a local (Mac menu) choice passes before any switch, none of which runs code:
    /// - the option exists for an available capability (`validate_choice`);
    /// - the package's content is still the content the row or alert showed (`pin`), else it is stale;
    /// - an unapproved custom executable runs only on an explicit approval (`approve_custom`) that names its content.
    ///
    /// `heimdall_engines::select(.., local = true)` trusts whatever content it verifies, so a plain click must never
    /// reach it for an unapproved package.
    pub fn local_gate(
        &self,
        cap: Capability,
        option: &str,
        approve_custom: bool,
        pin: Option<&str>,
    ) -> std::result::Result<(), (u16, &'static str)> {
        self.validate_choice(cap, option, true)?;
        if option == LEGACY_OPTION {
            return Ok(());
        }
        let live = self.host.pin(cap, option);
        if pin.is_some() && live.as_deref() != pin {
            return Err((409, STALE_CHOICE));
        }
        let approved = self.host.options(cap, false).iter().any(|(id, _)| id == option);
        if approved {
            return Ok(());
        }
        if !approve_custom {
            return Err((403, "Approve this engine first"));
        }
        if pin.is_none() || live.is_none() {
            // An approval must name the content it approves.
            return Err((409, STALE_CHOICE));
        }
        Ok(())
    }

    /// A Mac menu choice: `local_gate`, then the host's checked select with the content hash the row or alert showed.
    /// The host verifies the files against that hash itself, so content changed by a rescan before or during the
    /// switch is refused there (nothing runs, nothing is trusted, the previous choice stays). Trust is granted only for
    /// `approve_custom`, which the UI sets after an explicit local approval of a custom executable. Nothing is rolled
    /// back by hand: a refused switch leaves the host as it was. Blocking; run off the main thread.
    pub fn select_local_sync(
        &self,
        cap: Capability,
        option: &str,
        approve_custom: bool,
        pin: Option<&str>,
    ) -> std::result::Result<(), (u16, &'static str)> {
        if let Err(e) = self.local_gate(cap, option, approve_custom, pin) {
            self.record_error(cap, e.1);
            self.notify_attached();
            crate::remote_settings::notify_engine_changed();
            return Err(e);
        }
        // `legacy` carries no hash; a package always carries the one it was shown with (the gate checked it).
        let expected_hash = if option == LEGACY_OPTION { None } else { pin };
        // Approval reaches the host only for a custom executable that still needs it; an approved package or a
        // built-in profile is switched plainly, granting nothing.
        let needs_trust = option != LEGACY_OPTION && !self.host.options(cap, false).iter().any(|(id, _)| id == option);
        self.switch_sync(cap, option, Switch::Local { approve_custom: approve_custom && needs_trust, expected_hash })
    }

    /// Spawns a dedicated off-main worker thread to run the switch (`select_local_sync` for the Mac menu,
    /// `select_phone_sync` otherwise), pushing both the immediate `"switching"` state and the settled
    /// state to `ui`.
    #[allow(clippy::too_many_arguments)]
    pub fn select_async(
        self: &Arc<Self>,
        cap: Capability,
        option: String,
        local: bool,
        approve_custom: bool,
        pin: Option<String>,
        data_root: PathBuf,
        ui: Option<ui::Ui>,
    ) {
        let gate = if local {
            self.local_gate(cap, &option, approve_custom, pin.as_deref())
        } else {
            self.validate_choice(cap, &option, false)
        };
        if let Err((_status, safe_msg)) = gate {
            let idx = cap_index(cap);
            let rev = self.host.revision();
            {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                inner.caps[idx].last_error = Some(safe_msg.to_owned());
                inner.caps[idx].error_rev = rev;
                inner.ui_epoch = inner.ui_epoch.wrapping_add(1);
            }
            if let Some(u) = ui {
                u.send(ui::UiUpdate::EnginePackages(self.ui_state(&data_root)));
            }
            crate::remote_settings::notify_engine_changed();
            return;
        }

        let picker = Arc::clone(self);
        // The worker gets its own copy: on a failed spawn the menu is still refreshed below from `data_root`.
        let worker_root = data_root.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("engine-switch-{}", cap.key()))
            .spawn(move || {
                let _ = if local {
                    picker.select_local_sync(cap, &option, approve_custom, pin.as_deref())
                } else {
                    picker.select_phone_sync(cap, &option)
                };
                if let Some(u) = ui {
                    u.send(ui::UiUpdate::EnginePackages(picker.ui_state(&worker_root)));
                }
            });
        if let Err(e) = spawned {
            eprintln!("engines: could not spawn switch thread for {}: {e}", cap.key());
            let idx = cap_index(cap);
            let rev = self.host.revision();
            {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                inner.caps[idx].last_error = Some("Could not switch engine; keeping current setting".into());
                inner.caps[idx].error_rev = rev;
                inner.ui_epoch = inner.ui_epoch.wrapping_add(1);
            }
            if let Some(u) = ui {
                u.send(ui::UiUpdate::EnginePackages(self.ui_state(&data_root)));
            }
            crate::remote_settings::notify_engine_changed();
        }
    }

    fn effective_state_and_error(&self, cap: Capability) -> (&'static str, Option<String>) {
        let idx = cap_index(cap);
        let rev = self.host.revision();
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let track = &inner.caps[idx];
        if track.switching_gen.is_some() || self.is_starting() {
            return ("switching", None);
        }
        let state = normalize_state(self.host.state(cap));
        if state == "switching" {
            return ("switching", None);
        }
        let err = track
            .last_error
            .as_ref()
            .filter(|_| track.error_rev == rev)
            .cloned()
            .or_else(|| {
                (state == "fallback").then(|| "Engine unavailable; using current setting".to_owned())
            });
        (state, err)
    }

    fn notify_attached(&self) {
        let (ui, data_root) = {
            let sink = self.sink.lock().unwrap_or_else(|e| e.into_inner());
            (sink.ui, sink.data_root.clone())
        };
        if let (Some(u), Some(root)) = (ui, data_root) {
            u.send(ui::UiUpdate::EnginePackages(self.ui_state(&root)));
        }
    }

    /// Builds the Mac UI snapshot (`ui::EnginePackagesState`) from the single host catalog.
    /// Marks unapproved custom executables with `needs_approval = true` by comparing `local=true`
    /// against `local=false`.
    pub fn ui_state(&self, _data_root: &Path) -> ui::EnginePackagesState {
        let mut capabilities = Vec::new();
        let mut has_custom = false;

        for cap in ALL_CAPABILITIES {
            if !(self.available)(cap) {
                continue;
            }
            let local_opts = self.host.options(cap, true);
            let approved_opts = self.host.options(cap, false);
            let current = normalize_current(self.host.current(cap));
            let (state, error) = self.effective_state_and_error(cap);

            let mut options: Vec<ui::EngineChoiceOption> = Vec::new();
            let mut saw_legacy = false;
            for (id, label) in local_opts {
                if id == LEGACY_OPTION {
                    saw_legacy = true;
                }
                let needs_approval =
                    id != LEGACY_OPTION && !approved_opts.iter().any(|(a, _)| a == &id);
                let title = safe_label(&id, &label);
                if id != LEGACY_OPTION {
                    has_custom = true;
                }
                let pin = (id != LEGACY_OPTION).then(|| self.host.pin(cap, &id)).flatten();
                options.push(ui::EngineChoiceOption {
                    id,
                    title,
                    needs_approval,
                    pin,
                });
            }
            if !saw_legacy {
                options.insert(
                    0,
                    ui::EngineChoiceOption {
                        id: LEGACY_OPTION.to_owned(),
                        title: LEGACY_TITLE.to_owned(),
                        needs_approval: false,
                        pin: None,
                    },
                );
            }
            if !options.iter().any(|o| o.id == current) {
                let title = safe_label(&current, &current);
                let pin = self.host.pin(cap, &current);
                options.push(ui::EngineChoiceOption {
                    id: current.clone(),
                    title,
                    needs_approval: false,
                    pin,
                });
            }
            if current != LEGACY_OPTION {
                has_custom = true;
            }

            capabilities.push(ui::EngineCapabilityRow {
                capability: cap.key().to_owned(),
                title: capability_title(cap).to_owned(),
                current,
                state: state.to_owned(),
                error,
                options,
            });
        }

        let catalog = heimdall_engines::catalog();
        let voices = capabilities.iter().filter(|c| c.capability == "speech")
            .flat_map(|c| c.options.iter()).filter_map(|o| {
                let pin = o.pin.as_ref()?;
                let e = catalog.get(o.id.strip_prefix("pkg:")?)?;
                if &e.content_hash != pin { return None }
                let v = heimdall_engines::stock::inventory(e)?;
                let selected = heimdall_engines::stock_speaker(&o.id, pin)
                    .or_else(|| e.manifest.defaults.get("speaker")?.as_str().map(str::to_owned))
                    .filter(|s| v.speakers.contains(s)).or_else(|| v.speakers.first().cloned());
                Some(ui::voice_packs::Pack {
                    preview_root: v.cloning.then(|| ui::voice_packs::preview_root(&o.id, &v.version, e.executable_sha256.as_deref(), &e.package_dir)).flatten(),
                    option: o.id.clone(), pin: pin.clone(), model: v.model, version: v.version,
                    speakers: v.speakers, selected, claims_clone: v.cloning,
                })
            }).collect();
        ui::EnginePackagesState {
            voices,
            capabilities,
            has_custom,
            // The author docs are compiled into this binary (`BUNDLED_DOCS`): always there to open.
            docs_available: true,
        }
    }

    /// Builds the phone settings `engine.<capability>` items per `contract-v1.md`:
    /// - Only for available capabilities with custom choices (`local=false`) or a saved override / non-ready state.
    /// - `options` uses `local=false` (approved only; never unapproved custom executables).
    /// - `value` is the effective option (`current`); pending switch is not success (`applied: false`).
    /// - Never sends paths, prompts, arbitrary errors, sample data, asset names, or local defaults.
    pub fn phone_items(&self) -> Vec<Value> {
        let mut out = Vec::new();
        // Until the host is ready nothing is known about saved or custom choices: no engine items (a fresh snapshot
        // follows when it is).
        if self.is_starting() {
            return out;
        }
        for cap in ALL_CAPABILITIES {
            if !(self.available)(cap) {
                continue;
            }
            let approved = self.host.options(cap, false);
            let current = normalize_current(self.host.current(cap));
            let (state, error) = self.effective_state_and_error(cap);

            let has_custom = approved.iter().any(|(id, _)| id != LEGACY_OPTION);
            let has_override = current != LEGACY_OPTION || state != "ready" || error.is_some();
            if !has_custom && !has_override {
                continue;
            }

            let mut options: Vec<Value> = Vec::new();
            let mut saw_legacy = false;
            let mut saw_current = false;
            for (id, label) in approved {
                if id == LEGACY_OPTION {
                    saw_legacy = true;
                }
                if id == current {
                    saw_current = true;
                }
                let title = safe_label(&id, &label);
                options.push(json!({"id": id, "title": title}));
            }
            if !saw_legacy {
                options.insert(0, json!({"id": LEGACY_OPTION, "title": LEGACY_TITLE}));
                if current == LEGACY_OPTION {
                    saw_current = true;
                }
            }
            if !saw_current {
                let title = safe_label(&current, &current);
                options.push(json!({"id": current, "title": title}));
            }

            let applied = state == "ready" && error.is_none();
            let mut item = json!({
                "id": phone_item_id(cap),
                "title": phone_item_title(cap),
                "kind": "choice",
                "value": current,
                "options": options,
                "applied": applied,
                "engine_state": state,
            });
            if let Some(err) = error {
                item["error"] = json!(err);
            }
            out.push(item);
        }
        out
    }
}

/// The author docs bundled into this binary from `docs/engines/`, by `OpenEngineDoc` key (`None` = overview).
pub const BUNDLED_DOCS: [(Option<&str>, &str, &str); 7] = [
    (None, "README.md", include_str!("../../../docs/engines/README.md")),
    (Some("protocol"), "protocol.md", include_str!("../../../docs/engines/protocol.md")),
    (Some("decider"), "decider.md", include_str!("../../../docs/engines/decider.md")),
    (Some("speech"), "speech.md", include_str!("../../../docs/engines/speech.md")),
    (Some("transcription"), "transcription.md", include_str!("../../../docs/engines/transcription.md")),
    (Some("gaze"), "gaze.md", include_str!("../../../docs/engines/gaze.md")),
    (Some("gesture"), "gesture.md", include_str!("../../../docs/engines/gesture.md")),
];

/// The folder the opened docs are written to: beside the engines folder, never inside it (the scan would list it).
pub fn docs_dir(data_root: &Path) -> PathBuf {
    data_root.join("engine-docs")
}

/// Writes this build's author doc for `capability` (`None` = overview, `"protocol"` or a capability key) to
/// `<data_root>/engine-docs/<file>.md` and returns its path. Only the bundled text is ever written or opened: no
/// working-directory or build-machine path is consulted, and a copy left by another build (or edited) is replaced,
/// so what opens is always the doc of the Heimdall that is running. A link planted at the path is replaced, not
/// followed.
pub fn resolve_or_materialize_doc(data_root: &Path, capability: Option<&str>) -> Result<PathBuf> {
    let Some((_, filename, body)) = BUNDLED_DOCS.iter().find(|(key, _, _)| *key == capability) else {
        bail!("unknown engine doc");
    };
    let dir = docs_dir(data_root);
    std::fs::create_dir_all(&dir)?;
    let target = dir.join(filename);
    let is_link = std::fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_symlink());
    let current = (!is_link).then(|| std::fs::read(&target).ok()).flatten();
    if current.as_deref() != Some(body.as_bytes()) {
        let tmp = dir.join(format!(".{filename}.tmp"));
        let _ = std::fs::remove_file(&tmp);
        std::fs::write(&tmp, body)?;
        std::fs::rename(&tmp, &target)?;
    }
    Ok(target)
}

/// Opens the engines folder (`<data_root>/engines`), creating it first if needed.
pub fn ensure_engines_dir(data_root: &Path) -> Result<PathBuf> {
    let dir = data_root.join("engines");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[cfg(test)]
pub(crate) fn test_host_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Barrier;

    struct FakeHost {
        state: Mutex<FakeState>,
        select_barrier: Mutex<Option<Arc<Barrier>>>,
        scan_exec_count: AtomicUsize,
        local_grant_calls: AtomicUsize,
        /// Every `select_checked` call: (option, approve_custom, expected_hash).
        checked_calls: Mutex<Vec<(String, bool, Option<String>)>>,
    }

    struct FakeState {
        revision: u64,
        /// (id, title, is_custom_executable)
        packages: HashMap<Capability, Vec<(String, String, bool)>>,
        approved: HashSet<(Capability, String)>,
        current: HashMap<Capability, String>,
        cap_state: HashMap<Capability, &'static str>,
        fail_next: HashMap<Capability, String>,
        /// Content version per package id: bumping it is the files changing on disk (and the rescan seeing it).
        content: HashMap<String, u32>,
        /// Bumped by the next `select` before it verifies: the files changing between the gate and the switch.
        change_during_select: Option<String>,
        /// Ids whose approval belongs to a content version (`approved` holds the id; this the version approved).
        approved_version: HashMap<String, u32>,
    }

    impl FakeHost {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                state: Mutex::new(FakeState {
                    revision: 1,
                    packages: HashMap::new(),
                    approved: HashSet::new(),
                    current: HashMap::new(),
                    cap_state: HashMap::new(),
                    fail_next: HashMap::new(),
                    content: HashMap::new(),
                    change_during_select: None,
                    approved_version: HashMap::new(),
                }),
                select_barrier: Mutex::new(None),
                scan_exec_count: AtomicUsize::new(0),
                local_grant_calls: AtomicUsize::new(0),
                checked_calls: Mutex::new(Vec::new()),
            })
        }

        fn add_package(&self, cap: Capability, id: &str, title: &str, custom_exec: bool) {
            let mut s = self.state.lock().unwrap();
            s.packages
                .entry(cap)
                .or_default()
                .push((id.into(), title.into(), custom_exec));
            s.revision += 1;
        }

        fn approve(&self, cap: Capability, id: &str) {
            let mut s = self.state.lock().unwrap();
            s.approved.insert((cap, id.into()));
            let v = s.content.get(id).copied().unwrap_or(0);
            s.approved_version.insert(id.into(), v);
            s.revision += 1;
        }

        /// The package's files change on disk and a rescan sees it: a trust pin for the old content no longer holds.
        fn change_content(&self, id: &str) {
            let mut s = self.state.lock().unwrap();
            *s.content.entry(id.into()).or_insert(0) += 1;
            s.revision += 1;
        }

        fn is_approved(s: &FakeState, cap: Capability, id: &str) -> bool {
            s.approved.contains(&(cap, id.to_owned()))
                && s.approved_version.get(id).copied().unwrap_or(0) == s.content.get(id).copied().unwrap_or(0)
        }

        fn set_cap_state(&self, cap: Capability, st: &'static str) {
            let mut s = self.state.lock().unwrap();
            s.cap_state.insert(cap, st);
            s.revision += 1;
        }

        fn fail_next_select(&self, cap: Capability, raw_err: &str) {
            self.state.lock().unwrap().fail_next.insert(cap, raw_err.into());
        }
    }

    impl EngineHost for FakeHost {
        fn refresh(&self) -> Result<()> {
            let mut s = self.state.lock().unwrap();
            s.revision += 1;
            // Scanning manifests NEVER runs code and NEVER auto-approves packages.
            assert_eq!(self.scan_exec_count.load(Ordering::SeqCst), 0);
            Ok(())
        }

        fn options(&self, cap: Capability, local: bool) -> Vec<(String, String)> {
            let s = self.state.lock().unwrap();
            let mut out = vec![(LEGACY_OPTION.into(), LEGACY_TITLE.into())];
            if let Some(list) = s.packages.get(&cap) {
                for (id, title, custom_exec) in list {
                    let is_approved = !*custom_exec || Self::is_approved(&s, cap, id);
                    if local || is_approved {
                        out.push((id.clone(), title.clone()));
                    }
                }
            }
            out
        }

        fn current(&self, cap: Capability) -> String {
            self.state
                .lock()
                .unwrap()
                .current
                .get(&cap)
                .cloned()
                .unwrap_or_else(|| LEGACY_OPTION.into())
        }

        fn state(&self, cap: Capability) -> &'static str {
            self.state
                .lock()
                .unwrap()
                .cap_state
                .get(&cap)
                .copied()
                .unwrap_or("ready")
        }

        fn revision(&self) -> u64 {
            self.state.lock().unwrap().revision
        }

        fn pin(&self, cap: Capability, option: &str) -> Option<String> {
            let s = self.state.lock().unwrap();
            s.packages
                .get(&cap)?
                .iter()
                .find(|(id, _, _)| id == option)
                .map(|(id, _, _)| format!("sha256:{id}#{}", s.content.get(id).copied().unwrap_or(0)))
        }

        fn select(&self, cap: Capability, option: &str, local: bool) -> Result<()> {
            // The picker never calls the trusting local select: Mac switches go through `select_checked`.
            assert!(!local, "the picker called select(.., local = true)");
            self.switch(cap, option, false, None)
        }

        fn select_checked(&self, cap: Capability, option: &str, approve_custom: bool, expected_hash: Option<&str>) -> Result<()> {
            self.checked_calls.lock().unwrap().push((option.to_owned(), approve_custom, expected_hash.map(str::to_owned)));
            self.switch(cap, option, approve_custom, Some(expected_hash))
        }
    }

    impl FakeHost {
        /// As the core host: `checked` is `Some(expected)` for `select_checked` (the files are verified against the
        /// expected hash at switch time, and trust is granted only for `approve_custom`), `None` for the phone's
        /// trusted-only select. A refused switch leaves the current choice as it was.
        fn switch(&self, cap: Capability, option: &str, approve_custom: bool, checked: Option<Option<&str>>) -> Result<()> {
            let barrier = self.select_barrier.lock().unwrap().clone();
            if let Some(b) = barrier {
                b.wait();
                b.wait();
            }
            let mut s = self.state.lock().unwrap();
            // A rescan lands while the switch is in flight: the files the host verifies now are other content.
            if s.change_during_select.as_deref() == Some(option) {
                s.change_during_select = None;
                *s.content.entry(option.into()).or_insert(0) += 1;
                s.revision += 1;
            }
            if let Some(raw_err) = s.fail_next.remove(&cap) {
                bail!("{raw_err}");
            }
            if option == LEGACY_OPTION {
                s.current.insert(cap, LEGACY_OPTION.into());
                s.cap_state.insert(cap, "ready");
                s.revision += 1;
                return Ok(());
            }
            let found = s
                .packages
                .get(&cap)
                .and_then(|l| l.iter().find(|(id, _, _)| id == option))
                .cloned();
            let Some((id, _, custom_exec)) = found else {
                bail!("unknown engine package {option}");
            };
            let verified = format!("sha256:{id}#{}", s.content.get(&id).copied().unwrap_or(0));
            if let Some(Some(expected)) = checked {
                if expected != verified {
                    bail!("engine package changed on disk; expected hash differs");
                }
            }
            if custom_exec && !Self::is_approved(&s, cap, option) {
                let grant = approve_custom && matches!(checked, Some(Some(_)));
                if !grant {
                    bail!("untrusted executable requires local approval");
                }
                self.local_grant_calls.fetch_add(1, Ordering::SeqCst);
                s.approved.insert((cap, option.into()));
                let v = s.content.get(option).copied().unwrap_or(0);
                s.approved_version.insert(option.into(), v);
            }
            s.current.insert(cap, option.into());
            s.cap_state.insert(cap, "ready");
            s.revision += 1;
            Ok(())
        }
    }

    fn all_available(_: Capability) -> bool {
        true
    }

    #[test]
    fn phone_items_omit_capabilities_without_custom_choices_or_override() {
        let host = FakeHost::new();
        let picker = Picker::new(host, all_available);
        assert!(picker.phone_items().is_empty());
    }

    #[test]
    fn unapproved_custom_executable_shows_needs_approval_locally_and_is_hidden_and_refused_on_phone() {
        let host = FakeHost::new();
        host.add_package(Capability::Decider, "pkg:example.echo", "Example Echo", true);
        let picker = Picker::new(host.clone(), all_available);
        let dir = tempfile::tempdir().unwrap();

        // Phone sees no approved custom choices yet -> item omitted.
        assert!(picker.phone_items().is_empty());

        // Phone attempt to select unapproved package is refused with 403 and NEVER grants trust.
        let err = picker
            .select_phone_sync(Capability::Decider, "pkg:example.echo")
            .unwrap_err();
        assert_eq!(err, (403, "Approve this engine on your Mac first"));
        assert_eq!(host.local_grant_calls.load(Ordering::SeqCst), 0);

        // Local UI sees the package clearly flagged as needs_approval without executing anything.
        let ui = picker.ui_state(dir.path());
        let dec = ui.capabilities.iter().find(|c| c.capability == "decider").unwrap();
        let opt = dec.options.iter().find(|o| o.id == "pkg:example.echo").unwrap();
        assert!(opt.needs_approval);
        assert_eq!(dec.current, "legacy");

        // Refresh never auto-approves or runs code.
        picker.refresh().unwrap();
        assert!(picker.phone_items().is_empty());
        assert_eq!(host.local_grant_calls.load(Ordering::SeqCst), 0);

        // Explicit local approval of the shown content grants trust and switches; phone now sees it as approved.
        let shown = opt.pin.clone();
        assert!(shown.is_some(), "a custom row carries its content pin");
        picker
            .select_local_sync(Capability::Decider, "pkg:example.echo", true, shown.as_deref())
            .unwrap();
        assert_eq!(host.local_grant_calls.load(Ordering::SeqCst), 1);

        let phone = picker.phone_items();
        assert_eq!(phone.len(), 1);
        assert_eq!(phone[0]["id"], "engine.decider");
        assert_eq!(phone[0]["title"], "Decider engine");
        assert_eq!(phone[0]["kind"], "choice");
        assert_eq!(phone[0]["value"], "pkg:example.echo");
        assert_eq!(phone[0]["applied"], true);
        assert_eq!(phone[0]["engine_state"], "ready");
        assert!(phone[0].get("error").is_none());
    }

    #[test]
    fn off_main_switching_keeps_effective_value_and_marks_pending_not_applied() {
        let host = FakeHost::new();
        host.add_package(Capability::Decider, "pkg:example.echo", "Example Echo", true);
        host.approve(Capability::Decider, "pkg:example.echo");
        let barrier = Arc::new(Barrier::new(2));
        *host.select_barrier.lock().unwrap() = Some(barrier.clone());

        let picker = Arc::new(Picker::new(host.clone(), all_available));
        let bg = picker.clone();
        let done = Arc::new(AtomicBool::new(false));
        let done_bg = done.clone();
        let handle = std::thread::spawn(move || {
            bg.select_phone_sync(Capability::Decider, "pkg:example.echo")
                .unwrap();
            done_bg.store(true, Ordering::SeqCst);
        });

        // Wait until the worker is mid-switch inside host.select().
        barrier.wait();
        assert!(!done.load(Ordering::SeqCst));
        let mid = picker.phone_items();
        assert_eq!(mid.len(), 1);
        assert_eq!(mid[0]["value"], "legacy", "pending selection must not appear as effective value");
        assert_eq!(mid[0]["engine_state"], "switching");
        assert_eq!(mid[0]["applied"], false, "pending selection is not success");

        // Release the worker and verify final settled state.
        barrier.wait();
        handle.join().unwrap();
        let after = picker.phone_items();
        assert_eq!(after[0]["value"], "pkg:example.echo");
        assert_eq!(after[0]["engine_state"], "ready");
        assert_eq!(after[0]["applied"], true);
    }

    #[test]
    fn raw_paths_prompts_and_asset_names_never_leak_into_phone_errors() {
        let host = FakeHost::new();
        host.add_package(Capability::Speech, "pkg:custom.voice", "Custom Voice", true);
        host.approve(Capability::Speech, "pkg:custom.voice");
        host.fail_next_select(
            Capability::Speech,
            "spawn /Users/toby/secret/bin/engine failed: prompt='private words' asset=jarvis_ref.wav",
        );
        let picker = Picker::new(host, all_available);

        let err = picker
            .select_phone_sync(Capability::Speech, "pkg:custom.voice")
            .unwrap_err();
        assert_eq!(err.0, 409);
        assert!(!err.1.contains("/Users"));
        assert!(!err.1.contains("private words"));
        assert!(!err.1.contains("jarvis_ref.wav"));

        let items = picker.phone_items();
        let speech = items.iter().find(|i| i["id"] == "engine.speech").unwrap();
        assert_eq!(speech["value"], "legacy");
        assert_eq!(speech["applied"], false);
        let wire_err = speech["error"].as_str().unwrap();
        assert_eq!(wire_err, err.1);
        assert!(!wire_err.contains("/Users") && !wire_err.contains("jarvis_ref"));
    }

    #[test]
    fn fallback_state_reports_not_applied_with_safe_error() {
        let host = FakeHost::new();
        host.set_cap_state(Capability::Transcription, "fallback");
        let picker = Picker::new(host, all_available);

        let items = picker.phone_items();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["id"], "engine.transcription");
        assert_eq!(items[0]["value"], "legacy");
        assert_eq!(items[0]["engine_state"], "fallback");
        assert_eq!(items[0]["applied"], false);
        assert_eq!(items[0]["error"], "Engine unavailable; using current setting");
    }

    #[test]
    fn unavailable_capabilities_are_excluded_from_menu_and_phone_and_refused() {
        let host = FakeHost::new();
        host.add_package(Capability::Gaze, "pkg:custom.gaze", "Custom Gaze", false);
        let no_gaze = |c: Capability| c != Capability::Gaze;
        let picker = Picker::new(host, no_gaze);
        let dir = tempfile::tempdir().unwrap();

        assert!(picker.phone_items().is_empty());
        assert!(!picker
            .ui_state(dir.path())
            .capabilities
            .iter()
            .any(|c| c.capability == "gaze"));
        let err = picker
            .select_phone_sync(Capability::Gaze, "pkg:custom.gaze")
            .unwrap_err();
        assert_eq!(err.0, 400);
    }

    #[test]
    fn local_author_docs_resolve_for_protocol_and_every_capability_and_reject_traversal() {
        let dir = tempfile::tempdir().unwrap();
        for cap in [
            None,
            Some("protocol"),
            Some("decider"),
            Some("speech"),
            Some("transcription"),
            Some("gaze"),
            Some("gesture"),
        ] {
            let p = resolve_or_materialize_doc(dir.path(), cap).unwrap();
            assert!(p.is_file(), "missing doc for {cap:?}: {}", p.display());
            assert!(p.starts_with(docs_dir(dir.path())), "docs open from the data root's engine-docs: {}", p.display());
            let body = std::fs::read_to_string(&p).unwrap();
            let bundled = BUNDLED_DOCS.iter().find(|(k, _, _)| *k == cap).unwrap().2;
            assert_eq!(body, bundled, "the opened doc is this build's bundled text for {cap:?}");
            assert!(body.starts_with('#'));
        }
        assert!(resolve_or_materialize_doc(dir.path(), Some("../secrets")).is_err());
        assert!(resolve_or_materialize_doc(dir.path(), Some("unknown")).is_err());
        // Never written inside the engines folder, where a rescan would list it as a rejected package.
        assert!(!dir.path().join("engines").exists());
    }

    /// No stale pickup: a copy an older build left (or Toby edited) is replaced by this build's text, and a link planted
    /// at the doc's path is replaced, never written through.
    #[test]
    fn author_docs_replace_stale_copies_and_never_follow_links() {
        let dir = tempfile::tempdir().unwrap();
        let docs = docs_dir(dir.path());
        std::fs::create_dir_all(&docs).unwrap();
        std::fs::write(docs.join("decider.md"), "# old build's decider doc\n").unwrap();
        let p = resolve_or_materialize_doc(dir.path(), Some("decider")).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), BUNDLED_DOCS[2].2);

        #[cfg(unix)]
        {
            let outside = dir.path().join("outside.txt");
            std::fs::write(&outside, "keep me").unwrap();
            let link = docs.join("speech.md");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            let p = resolve_or_materialize_doc(dir.path(), Some("speech")).unwrap();
            assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep me");
            assert!(!std::fs::symlink_metadata(&p).unwrap().file_type().is_symlink());
            assert_eq!(std::fs::read_to_string(&p).unwrap(), BUNDLED_DOCS[3].2);
        }
        let picker = Picker::new(FakeHost::new(), all_available);
        assert!(picker.ui_state(dir.path()).docs_available);
    }

    /// A plain Mac click (no approval) on an unapproved custom executable never reaches the host's trusting
    /// `select(.., local = true)`: refused before anything runs, with nothing trusted.
    #[test]
    fn a_plain_local_click_never_grants_trust() {
        let host = FakeHost::new();
        host.add_package(Capability::Decider, "pkg:example.echo", "Example Echo", true);
        let picker = Picker::new(host.clone(), all_available);
        let pin = host.pin(Capability::Decider, "pkg:example.echo");
        let err = picker
            .select_local_sync(Capability::Decider, "pkg:example.echo", false, pin.as_deref())
            .unwrap_err();
        assert_eq!(err, (403, "Approve this engine first"));
        assert_eq!(host.local_grant_calls.load(Ordering::SeqCst), 0);
        assert_eq!(picker.host.current(Capability::Decider), LEGACY_OPTION);
        // An approval that names no content is refused too.
        let err = picker
            .select_local_sync(Capability::Decider, "pkg:example.echo", true, None)
            .unwrap_err();
        assert_eq!(err, (409, STALE_CHOICE));
        assert_eq!(host.local_grant_calls.load(Ordering::SeqCst), 0);
        // The refusal shows on the Mac row as a short safe line.
        let dir = tempfile::tempdir().unwrap();
        let ui = picker.ui_state(dir.path());
        assert_eq!(ui.capabilities[0].error.as_deref(), Some(STALE_CHOICE));
    }

    /// Local trust is tied to the package Toby was shown: content changed after the alert (or the row) was drawn is
    /// refused before anything runs; content changed while it switches is refused by the host's checked select.
    #[test]
    fn local_approval_is_bound_to_the_displayed_content() {
        let host = FakeHost::new();
        host.add_package(Capability::Decider, "pkg:example.echo", "Example Echo", true);
        host.add_package(Capability::Decider, "pkg:profile.v9", "Decider V9 Profile", false);
        let picker = Picker::new(host.clone(), all_available);
        let dir = tempfile::tempdir().unwrap();
        let shown = |p: &Picker, id: &str| {
            p.ui_state(dir.path()).capabilities[0].options.iter().find(|o| o.id == id).and_then(|o| o.pin.clone())
        };
        assert_eq!(picker.ui_state(dir.path()).capabilities[0].options[0].pin, None, "legacy carries no pin");

        // Shown, then the files change and a rescan sees it; the alert's Allow arrives with the old pin.
        let old = shown(&picker, "pkg:example.echo").unwrap();
        host.change_content("pkg:example.echo");
        let err = picker
            .select_local_sync(Capability::Decider, "pkg:example.echo", true, Some(&old))
            .unwrap_err();
        assert_eq!(err, (409, STALE_CHOICE));
        assert_eq!(host.local_grant_calls.load(Ordering::SeqCst), 0);
        assert_eq!(picker.host.current(Capability::Decider), LEGACY_OPTION);

        // The new content, shown and approved: trusted once, and the phone can now choose it.
        let new = shown(&picker, "pkg:example.echo").unwrap();
        assert_ne!(new, old);
        picker
            .select_local_sync(Capability::Decider, "pkg:example.echo", true, Some(&new))
            .unwrap();
        assert_eq!(host.local_grant_calls.load(Ordering::SeqCst), 1);
        assert_eq!(picker.host.current(Capability::Decider), "pkg:example.echo");

        // Approved content changes again: the approval no longer holds, a plain click asks again, nothing runs.
        host.change_content("pkg:example.echo");
        picker.select_local_sync(Capability::Decider, LEGACY_OPTION, false, None).unwrap();
        let again = shown(&picker, "pkg:example.echo").unwrap();
        assert!(picker.ui_state(dir.path()).capabilities[0].options.iter().any(|o| o.id == "pkg:example.echo" && o.needs_approval));
        assert_eq!(
            picker.select_local_sync(Capability::Decider, "pkg:example.echo", false, Some(&again)).unwrap_err(),
            (403, "Approve this engine first")
        );
        assert_eq!(host.local_grant_calls.load(Ordering::SeqCst), 1);

        // A built-in profile row clicked with a stale pin: ignored as stale, not switched.
        let profile = shown(&picker, "pkg:profile.v9").unwrap();
        host.change_content("pkg:profile.v9");
        assert_eq!(
            picker.select_local_sync(Capability::Decider, "pkg:profile.v9", false, Some(&profile)).unwrap_err(),
            (409, STALE_CHOICE)
        );
        assert_eq!(picker.host.current(Capability::Decider), LEGACY_OPTION);

        // A rescan lands during the switch (between the gate and the host's verification): the host refuses the
        // other content against the shown hash; nothing is trusted and the previous choice stays, with no rollback.
        let fresh = shown(&picker, "pkg:example.echo").unwrap();
        host.state.lock().unwrap().change_during_select = Some("pkg:example.echo".into());
        assert_eq!(
            picker.select_local_sync(Capability::Decider, "pkg:example.echo", true, Some(&fresh)).unwrap_err(),
            (409, STALE_CHOICE)
        );
        assert_eq!(picker.host.current(Capability::Decider), LEGACY_OPTION);
        assert_eq!(host.local_grant_calls.load(Ordering::SeqCst), 1, "changed content is never trusted");
        // Every Mac switch reached the host as a checked select with the shown hash (legacy with none); approval only
        // on the explicit confirmations of an unapproved custom executable.
        let calls = host.checked_calls.lock().unwrap().clone();
        assert!(calls.iter().all(|(id, _, hash)| (id == LEGACY_OPTION) == hash.is_none()));
        assert!(calls.iter().filter(|(_, approve, _)| *approve).all(|(id, _, _)| id == "pkg:example.echo"));
        assert_eq!(calls.iter().filter(|(_, approve, _)| *approve).count(), 2);
    }

    /// A plain click never grants trust, even when an approved custom executable's files change while it switches
    /// (its approval no longer holds): the host refuses, no rollback runs, and the previous engine stays.
    #[test]
    fn a_plain_switch_never_grants_trust_when_content_changes_mid_switch() {
        let host = FakeHost::new();
        host.add_package(Capability::Speech, "pkg:custom.voice", "Custom Voice", true);
        host.add_package(Capability::Speech, "pkg:profile.speech.phonon", "Phonon Profile", false);
        host.approve(Capability::Speech, "pkg:custom.voice");
        let picker = Picker::new(host.clone(), all_available);
        let phonon = host.pin(Capability::Speech, "pkg:profile.speech.phonon");
        picker.select_local_sync(Capability::Speech, "pkg:profile.speech.phonon", false, phonon.as_deref()).unwrap();

        let voice = host.pin(Capability::Speech, "pkg:custom.voice");
        host.state.lock().unwrap().change_during_select = Some("pkg:custom.voice".into());
        assert_eq!(
            picker.select_local_sync(Capability::Speech, "pkg:custom.voice", false, voice.as_deref()).unwrap_err(),
            (409, STALE_CHOICE)
        );
        assert_eq!(host.local_grant_calls.load(Ordering::SeqCst), 0);
        assert_eq!(picker.host.current(Capability::Speech), "pkg:profile.speech.phonon", "the previous engine stays");
        // An approved package switches plainly: approval is never asked of the host for it, nor for a profile.
        let calls = host.checked_calls.lock().unwrap().clone();
        assert!(calls.iter().all(|(_, approve, _)| !approve));
        // The changed package now needs approval again; the phone cannot choose it and never sees a hash.
        assert_eq!(picker.select_phone_sync(Capability::Speech, "pkg:custom.voice").unwrap_err().0, 403);
        let frame = serde_json::to_string(&picker.phone_items()).unwrap();
        assert!(!frame.contains("sha256") && !frame.contains('#'), "no content hash on the phone: {frame}");
        // Legacy and a built-in profile still switch, granting nothing.
        picker.select_local_sync(Capability::Speech, LEGACY_OPTION, false, None).unwrap();
        picker.select_local_sync(Capability::Speech, "pkg:profile.speech.phonon", false, phonon.as_deref()).unwrap();
        assert_eq!(host.local_grant_calls.load(Ordering::SeqCst), 0);
    }

    /// While the host starts (scan, hashing, a saved engine's handshake on its own thread) nothing is selectable,
    /// the Mac reads `switching`, the phone gets no items; ready, the picker reads the host again.
    #[test]
    fn nothing_is_selectable_until_the_host_is_ready() {
        let host = FakeHost::new();
        host.add_package(Capability::Decider, "pkg:profile.v9", "Decider V9 Profile", false);
        let picker = Picker::new(host.clone(), all_available);
        let dir = tempfile::tempdir().unwrap();
        let before = picker.state_key();
        picker.set_starting(true);
        assert_ne!(picker.state_key(), before, "the phone frame changes when the host starts");
        assert!(picker.phone_items().is_empty());
        assert!(picker.ui_state(dir.path()).capabilities.iter().all(|c| c.state == "switching"));
        assert_eq!(picker.select_phone_sync(Capability::Decider, LEGACY_OPTION).unwrap_err(), (503, "Engines are still starting"));
        let pin = host.pin(Capability::Decider, "pkg:profile.v9");
        assert_eq!(
            picker.select_local_sync(Capability::Decider, "pkg:profile.v9", false, pin.as_deref()).unwrap_err().0,
            503
        );
        assert_eq!(picker.host.current(Capability::Decider), LEGACY_OPTION);
        picker.set_starting(false);
        assert!(picker.ui_state(dir.path()).capabilities.iter().all(|c| c.state == "ready" && c.error.is_none()));
        picker.select_local_sync(Capability::Decider, "pkg:profile.v9", false, pin.as_deref()).unwrap();
        assert_eq!(picker.host.current(Capability::Decider), "pkg:profile.v9");
    }

    /// Every settled selection reaches the pipeline (`EngineSettled` in the live app): a Mac switch, a phone switch,
    /// and a refused host switch; a choice refused before any switch does not.
    #[test]
    fn settled_selections_reach_the_pipeline_hook() {
        let host = FakeHost::new();
        host.add_package(Capability::Decider, "pkg:profile.v9", "Decider V9 Profile", false);
        host.add_package(Capability::Speech, "pkg:custom.voice", "Custom Voice", true);
        host.approve(Capability::Speech, "pkg:custom.voice");
        let picker = Picker::new(host.clone(), all_available);
        let seen: Arc<Mutex<Vec<Capability>>> = Arc::default();
        let sink = seen.clone();
        *picker.settled.lock().unwrap() = Some(Arc::new(move |cap: Capability| sink.lock().unwrap().push(cap)));

        let pin = host.pin(Capability::Decider, "pkg:profile.v9");
        picker.select_local_sync(Capability::Decider, "pkg:profile.v9", false, pin.as_deref()).unwrap();
        picker.select_phone_sync(Capability::Speech, "pkg:custom.voice").unwrap();
        host.fail_next_select(Capability::Decider, "handshake failed");
        assert!(picker.select_phone_sync(Capability::Decider, LEGACY_OPTION).is_err());
        assert_eq!(*seen.lock().unwrap(), [Capability::Decider, Capability::Speech, Capability::Decider]);

        // Refused before a switch (unknown option): nothing settled.
        assert!(picker.select_phone_sync(Capability::Decider, "pkg:nope").is_err());
        assert_eq!(seen.lock().unwrap().len(), 3);

        // A switch the host refuses for changed content settles once (no rollback switch follows).
        let fresh = host.pin(Capability::Decider, "pkg:profile.v9");
        picker.select_local_sync(Capability::Decider, LEGACY_OPTION, false, None).unwrap();
        host.state.lock().unwrap().change_during_select = Some("pkg:profile.v9".into());
        assert!(picker.select_local_sync(Capability::Decider, "pkg:profile.v9", false, fresh.as_deref()).is_err());
        assert_eq!(picker.host.current(Capability::Decider), LEGACY_OPTION);
        assert_eq!(seen.lock().unwrap().len(), 5);
    }

    #[test]
    fn host_errors_for_changed_files_read_as_stale_not_as_approval() {
        assert_eq!(classify_error(&anyhow::anyhow!("engine package changed on disk; refresh before selecting")), (409, STALE_CHOICE));
        assert_eq!(classify_error(&anyhow::anyhow!("engine package changed; re-approve on Mac")).0, 403);
        assert_eq!(classify_error(&anyhow::anyhow!("engine requires local approval on Mac")).0, 403);
    }

    /// Real end-to-end offline check of `init_host` (register_builtin before init) + manifest
    /// discovery + demo fixtures + no auto-trust on refresh + phone refusal of unapproved custom
    /// executable. Kept in one test so process-global `heimdall_engines::init` runs once.
    #[test]
    fn host_init_registers_builtins_and_discovers_demo_fixtures_without_executing_on_scan() {
        let _lock = test_host_lock();
        let dir = tempfile::tempdir().unwrap();
        let engines_dir = dir.path().join("engines");
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/engines");

        // Ensure global catalog is restored to empty/legacy before `dir` is dropped even on panic.
        struct Cleanup<'a>(&'a Path);
        impl Drop for Cleanup<'_> {
            fn drop(&mut self) {
                let _ = heimdall_engines::select(Capability::Decider, LEGACY_OPTION, true);
                let _ = heimdall_engines::select(Capability::Speech, LEGACY_OPTION, true);
                if let Ok(entries) = std::fs::read_dir(self.0) {
                    for entry in entries.flatten() {
                        let _ = std::fs::remove_dir_all(entry.path());
                    }
                }
                let _ = heimdall_engines::refresh();
            }
        }
        let _cleanup = Cleanup(&engines_dir);

        // Copy first-party builtin profile fixture (decider v9) and custom executable fixture (example.echo).
        copy_dir_recursive(&fixtures.join("profile-v9-fast"), &engines_dir.join("profile-v9-fast"));
        copy_dir_recursive(&fixtures.join("example-echo"), &engines_dir.join("example-echo"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let bin = engines_dir.join("example-echo/bin/engine");
            let mut perms = std::fs::metadata(&bin).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&bin, perms).unwrap();
        }

        // Initialize the real shared host with all 7 builtins registered prior to init.
        init_host(dir.path()).unwrap();

        // Both the builtin profile and the custom package are discovered on scan without running code.
        let local_opts = heimdall_engines::options(Capability::Decider, true);
        assert!(local_opts.iter().any(|(id, _)| id == LEGACY_OPTION));
        assert!(
            local_opts.iter().any(|(id, _)| id == "pkg:profile.decider.v9"),
            "builtin profile manifest must be accepted after register_builtin(Decider, v9): {local_opts:?}"
        );
        assert!(
            local_opts.iter().any(|(id, _)| id == "pkg:example.echo"),
            "custom executable manifest must be listed locally: {local_opts:?}"
        );

        // Phone view (local=false) excludes unapproved custom executable.
        let phone_opts = heimdall_engines::options(Capability::Decider, false);
        assert!(
            !phone_opts.iter().any(|(id, _)| id == "pkg:example.echo"),
            "unapproved custom executable must not be offered to phone: {phone_opts:?}"
        );

        // Phone selection of unapproved custom executable is refused.
        assert!(heimdall_engines::select(Capability::Decider, "pkg:example.echo", false).is_err());

        // Dynamic refresh discovers a newly added builtin profile (speech phonon) without restart.
        copy_dir_recursive(
            &fixtures.join("profile-speech-phonon"),
            &engines_dir.join("profile-speech-phonon"),
        );
        heimdall_engines::refresh().unwrap();
        let speech_opts = heimdall_engines::options(Capability::Speech, true);
        assert!(
            speech_opts.iter().any(|(id, _)| id == "pkg:profile.speech.phonon"),
            "refresh must discover newly added package without restart: {speech_opts:?}"
        );
        // Unapproved custom executable is STILL unapproved after refresh.
        assert!(!heimdall_engines::options(Capability::Decider, false)
            .iter()
            .any(|(id, _)| id == "pkg:example.echo"));

        // Selecting a builtin profile works and legacy selection resets cleanly.
        heimdall_engines::select(Capability::Decider, "pkg:profile.decider.v9", true).unwrap();
        assert_eq!(heimdall_engines::current(Capability::Decider), "pkg:profile.decider.v9");
        heimdall_engines::select(Capability::Decider, LEGACY_OPTION, true).unwrap();
        assert_eq!(heimdall_engines::current(Capability::Decider), LEGACY_OPTION);
    }

    fn copy_dir_recursive(src: &Path, dst: &Path) {
        std::fs::create_dir_all(dst).unwrap();
        for entry in std::fs::read_dir(src).unwrap() {
            let entry = entry.unwrap();
            let ty = entry.file_type().unwrap();
            let to = dst.join(entry.file_name());
            if ty.is_dir() {
                copy_dir_recursive(&entry.path(), &to);
            } else {
                std::fs::copy(entry.path(), to).unwrap();
            }
        }
    }
}
