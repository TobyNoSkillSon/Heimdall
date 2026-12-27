//! Shared engine package catalog, trust pinning, and transactional host for Heimdall.
//!
//! External engine packages live as direct children of `<data_root>/engines/` with a
//! `manifest.json`. Discovery is strictly data-only: no package code is executed during
//! `init`, `refresh`, or catalog scans, and large data-only asset shards (such as model
//! weights) are validated in place by metadata without copying or full-file hashing.
//!
//! Only an explicit local `select(cap, option, true)` on the Mac grants execution trust
//! for an external engine's verified content pin (full SHA-256 of manifest, executable,
//! and small assets plus metadata and O(1) edge samples of large shards). Remote calls
//! (`local = false`) and saved startup selections never grant trust and never launch
//! mutated or unapproved packages.

pub mod manifest;
mod manager;
mod stage;
mod store;
pub mod transport;

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

pub use manager::EngineManager;
pub use manifest::{
    inspect_package_dir, revalidate_package, revalidate_package_with_limits, scan_catalog,
    scan_catalog_with_limits, AssetEntry, AssetVerification, Catalog, Engine, EngineKind, Manifest,
    RejectedPackage, ScanLimits, FULL_HASH_ASSET_THRESHOLD, LARGE_ASSET_SAMPLE_BYTES, MAX_ASSETS,
    MAX_ASSET_BYTES, MAX_DEFAULTS_BYTES, MAX_DEFAULTS_DEPTH, MAX_EXECUTABLE_BYTES, MAX_ID_BYTES,
    MAX_MANIFEST_BYTES, MAX_PACKAGES, MAX_TITLE_CHARS, MAX_TOTAL_PACKAGE_BYTES,
};
pub use transport::Session;

/// Reserved option ID selecting the existing built-in setting.
pub const LEGACY_OPTION: &str = "legacy";
/// Display label paired with `LEGACY_OPTION`.
pub const LEGACY_LABEL: &str = "Current setting";
/// Option ID prefix for manifest-backed engine packages (`pkg:<manifest id>`).
pub const PKG_PREFIX: &str = "pkg:";
/// Supported manifest schema version.
pub const SUPPORTED_SCHEMA: u32 = 1;
/// Supported wrapper NDJSON protocol version.
pub const SUPPORTED_PROTOCOL: u32 = 1;
/// Wire protocol level advertised on settings snapshots (`engine_protocol: 1`).
pub const ENGINE_PROTOCOL: u32 = 1;

pub const STATE_READY: &str = "ready";
pub const STATE_SWITCHING: &str = "switching";
pub const STATE_FALLBACK: &str = "fallback";

/// Capabilities that may be routed to an external engine package or first-party profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Capability {
    Decider,
    Speech,
    Transcription,
    Gaze,
    Gesture,
}

impl Capability {
    pub const ALL: [Capability; 5] = [
        Self::Decider,
        Self::Speech,
        Self::Transcription,
        Self::Gaze,
        Self::Gesture,
    ];

    pub const fn key(self) -> &'static str {
        match self {
            Self::Decider => "decider",
            Self::Speech => "speech",
            Self::Transcription => "transcription",
            Self::Gaze => "gaze",
            Self::Gesture => "gesture",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "decider" => Some(Self::Decider),
            "speech" => Some(Self::Speech),
            "transcription" => Some(Self::Transcription),
            "gaze" => Some(Self::Gaze),
            "gesture" => Some(Self::Gesture),
            _ => None,
        }
    }

    pub const fn setting_id(self) -> &'static str {
        match self {
            Self::Decider => "engine.decider",
            Self::Speech => "engine.speech",
            Self::Transcription => "engine.transcription",
            Self::Gaze => "engine.gaze",
            Self::Gesture => "engine.gesture",
        }
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::Decider => "Decider engine",
            Self::Speech => "Speech engine",
            Self::Transcription => "Transcription engine",
            Self::Gaze => "Gaze engine",
            Self::Gesture => "Gesture engine",
        }
    }

    pub(crate) const fn index(self) -> usize {
        match self {
            Self::Decider => 0,
            Self::Speech => 1,
            Self::Transcription => 2,
            Self::Gaze => 3,
            Self::Gesture => 4,
        }
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.key())
    }
}

struct GlobalHost {
    init_lock: Mutex<()>,
    builtins: Mutex<BTreeSet<(Capability, String)>>,
    manager: RwLock<Option<Arc<EngineManager>>>,
}

impl GlobalHost {
    fn new() -> Self {
        Self {
            init_lock: Mutex::new(()),
            builtins: Mutex::new(BTreeSet::new()),
            manager: RwLock::new(None),
        }
    }

    fn current_manager(&self) -> Option<Arc<EngineManager>> {
        self.manager
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

static HOST: OnceLock<GlobalHost> = OnceLock::new();

fn host() -> &'static GlobalHost {
    HOST.get_or_init(GlobalHost::new)
}

/// Initializes the shared process host once from `app` with Heimdall's `data_root`.
/// Calling again with the same canonical `data_root` is a no-op.
pub fn init(data_root: &Path) -> Result<()> {
    if data_root.as_os_str().is_empty() {
        bail!("data_root cannot be empty");
    }
    let h = host();
    let _init_guard = h.init_lock.lock().unwrap_or_else(|e| e.into_inner());

    if data_root.exists() {
        if !data_root.is_dir() {
            bail!("data_root must be a directory");
        }
    } else {
        fs::create_dir_all(data_root)?;
    }
    let canon_root = fs::canonicalize(data_root)?;

    if let Some(existing) = h.current_manager() {
        if existing.data_root() == canon_root {
            return Ok(());
        }
    }

    let builtins = h.builtins.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mgr = Arc::new(EngineManager::open_with_builtins(&canon_root, builtins)?);
    let old = {
        let mut guard = h.manager.write().unwrap_or_else(|e| e.into_inner());
        guard.replace(mgr)
    };
    drop(old);
    Ok(())
}

/// Re-scans `<data_root>/engines` without running code or granting trust.
pub fn refresh() -> Result<()> {
    let Some(mgr) = host().current_manager() else {
        bail!("engine host not initialized");
    };
    mgr.refresh()
}

/// Returns `(option_id, safe_label)` pairs for `cap`, always starting with `("legacy", "Current setting")`.
/// When `local == false`, external packages are restricted to already-approved content pins.
pub fn options(cap: Capability, local: bool) -> Vec<(String, String)> {
    match host().current_manager() {
        Some(mgr) => mgr.options(cap, local),
        None => vec![(LEGACY_OPTION.to_string(), LEGACY_LABEL.to_string())],
    }
}

/// Returns the effective option ID for `cap` (`"legacy"` or `"pkg:<id>"`).
pub fn current(cap: Capability) -> String {
    match host().current_manager() {
        Some(mgr) => mgr.current(cap),
        None => LEGACY_OPTION.to_string(),
    }
}

/// Returns the current engine state for `cap`: `"ready"`, `"switching"`, or `"fallback"`.
pub fn state(cap: Capability) -> &'static str {
    match host().current_manager() {
        Some(mgr) => mgr.state(cap),
        None => STATE_READY,
    }
}

/// Monotonically increasing host revision bumped on catalog, state, or selection changes.
pub fn revision() -> u64 {
    match host().current_manager() {
        Some(mgr) => mgr.revision(),
        None => 0,
    }
}

/// Transactionally switches `cap` to `option`. Blocking; run off the main thread.
/// `local = true` is an explicit trust grant for that exact package content on the Mac.
/// `local = false` never grants trust and returns short safe errors only.
pub fn select(cap: Capability, option: &str, local: bool) -> Result<()> {
    let Some(mgr) = host().current_manager() else {
        bail!("engine host not initialized");
    };
    mgr.select(cap, option, local)
}

/// Switches `cap` to `option` only if the package still has exactly `expected_hash`,
/// the content hash the picker showed (`Engine::content_hash`). The hash is checked
/// inside the transaction before any trust is written or any process starts, and the
/// launched executable is a private copy of exactly those bytes.
/// - `"legacy"` always works; `expected_hash` is ignored for it.
/// - Built-in profiles need no trust; a given `expected_hash` must still match.
/// - A custom engine with `approve_custom == false` needs an existing valid trust pin
///   for that content and never writes one.
/// - `approve_custom == true` requires `expected_hash` and pins exactly that content
///   only after the engine started and the package was re-checked unchanged.
/// Blocking; run off the main thread.
pub fn select_checked(
    cap: Capability,
    option: &str,
    approve_custom: bool,
    expected_hash: Option<&str>,
) -> Result<()> {
    let Some(mgr) = host().current_manager() else {
        bail!("engine host not initialized");
    };
    mgr.select_checked(cap, option, approve_custom, expected_hash)
}

/// Returns `true` only when `cap` is currently routed to an active external engine process.
pub fn active(cap: Capability) -> bool {
    match host().current_manager() {
        Some(mgr) => mgr.active(cap),
        None => false,
    }
}

/// Sends a request to the active external engine for `cap`.
/// Callers should check `active(cap)` first and bypass when inactive.
pub fn request(
    cap: Capability,
    data: Value,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
    chunk: &mut dyn FnMut(Value) -> Result<()>,
) -> Result<Value> {
    let Some(mgr) = host().current_manager() else {
        bail!("engine host not initialized");
    };
    mgr.request(cap, data, timeout, cancelled, chunk)
}

/// Marks the active custom engine for `cap` invalid using a short generic reason,
/// shutting it down and falling back to `"legacy"` (`state == "fallback"`).
pub fn invalidate(cap: Capability, reason: &str) {
    if let Some(mgr) = host().current_manager() {
        mgr.invalidate(cap, reason);
    }
}

/// Registers a host-supported first-party built-in provider ID for `cap`.
pub fn register_builtin(cap: Capability, id: &str) {
    if !manifest::is_valid_builtin_id(id) {
        return;
    }
    let h = host();
    {
        let mut builtins = h.builtins.lock().unwrap_or_else(|e| e.into_inner());
        builtins.insert((cap, id.to_string()));
    }
    if let Some(mgr) = h.current_manager() {
        mgr.register_builtin(cap, id);
    }
}

/// Returns `(provider_id, merged_defaults)` when a registered first-party built-in profile
/// is active for `cap`, or `None` for `"legacy"` or an external engine.
pub fn builtin(cap: Capability) -> Option<(String, Value)> {
    host().current_manager().and_then(|mgr| mgr.builtin(cap))
}

/// Returns a snapshot of the current discovered engine catalog.
pub fn catalog() -> Catalog {
    match host().current_manager() {
        Some(mgr) => mgr.catalog(),
        None => Catalog::default(),
    }
}

pub mod stock;

pub fn stock_speaker(option: &str, pin: &str) -> Option<String> {
    host().current_manager()?.stock_speaker(option, pin)
}

pub fn choose_stock_speaker(option: &str, pin: &str, speaker: &str) -> Result<()> {
    host().current_manager().ok_or_else(|| anyhow::anyhow!("engine host unavailable"))?
        .choose_stock_speaker(option, pin, speaker)
}
