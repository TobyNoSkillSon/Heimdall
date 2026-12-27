use anyhow::{anyhow, bail, Result};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Duration;

use crate::manifest::{
    compute_large_asset_samples, is_valid_builtin_id, load_local_overrides, merge_defaults,
    revalidate_package_in_root, scan_catalog_with_limits, Catalog, Engine, EngineKind, ScanLimits,
};
use crate::stage::{stage_executable, sweep_stale_runs, StageError, StagedExecutable};
use crate::store::{is_valid_option_id, PersistedState, TrustStore};
use crate::{
    Capability, LEGACY_LABEL, LEGACY_OPTION, PKG_PREFIX, STATE_FALLBACK, STATE_READY,
    STATE_SWITCHING,
};

const MAX_REASON_CHARS: usize = 120;

pub(crate) trait EngineSession: Send {
    fn request(
        &mut self,
        data: Value,
        timeout: Duration,
        cancelled: &dyn Fn() -> bool,
        chunk: &mut dyn FnMut(Value) -> Result<()>,
    ) -> Result<Value>;
}

impl EngineSession for crate::transport::Session {
    fn request(
        &mut self,
        data: Value,
        timeout: Duration,
        cancelled: &dyn Fn() -> bool,
        chunk: &mut dyn FnMut(Value) -> Result<()>,
    ) -> Result<Value> {
        crate::transport::Session::request(self, data, timeout, cancelled, chunk)
    }
}

/// Starts an engine process from a staged, verified private executable copy.
pub(crate) trait SessionLauncher: Send + Sync {
    fn start(
        &self,
        target: &StagedExecutable,
        cap: Capability,
        defaults: &Value,
    ) -> Result<Box<dyn EngineSession>>;
}

pub(crate) struct TransportLauncher;

impl SessionLauncher for TransportLauncher {
    fn start(
        &self,
        target: &StagedExecutable,
        cap: Capability,
        defaults: &Value,
    ) -> Result<Box<dyn EngineSession>> {
        #[cfg(unix)]
        let session = crate::transport::Session::start_in_dir_fd(
            target.program(),
            target.package_dir_fd(),
            cap,
            defaults,
        )?;
        #[cfg(not(unix))]
        let session = crate::transport::Session::start(target.program(), cap, defaults)?;
        Ok(Box::new(session))
    }
}

/// A running session plus the private executable copy it was started from. Fields
/// drop in order: the process stops first, then its copy is removed.
struct StagedSession {
    session: Box<dyn EngineSession>,
    _staged: StagedExecutable,
}

impl EngineSession for StagedSession {
    fn request(
        &mut self,
        data: Value,
        timeout: Duration,
        cancelled: &dyn Fn() -> bool,
        chunk: &mut dyn FnMut(Value) -> Result<()>,
    ) -> Result<Value> {
        self.session.request(data, timeout, cancelled, chunk)
    }
}

/// How a selection may treat trust and what it must verify.
#[derive(Clone, Copy)]
struct SelectMode<'a> {
    /// May write a trust pin for this exact content (explicit approval on the Mac).
    grant: bool,
    /// Detailed errors for the Mac; short generic ones for remote callers.
    detailed: bool,
    /// Content hash shown to the user; only these exact bytes may be trusted or launched.
    expected_hash: Option<&'a str>,
    /// Approval without a shown hash is refused (`select_checked`).
    grant_needs_hash: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EngineState {
    Ready,
    Switching,
    Fallback,
}

impl EngineState {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => STATE_READY,
            Self::Switching => STATE_SWITCHING,
            Self::Fallback => STATE_FALLBACK,
        }
    }
}

struct ActiveExternal {
    option_id: String,
    manifest_id: String,
    content_hash: String,
    generation: u64,
    cancelled: AtomicBool,
    alive: AtomicBool,
    session: Mutex<Option<Box<dyn EngineSession>>>,
}

#[derive(Clone, Debug)]
struct ActiveBuiltin {
    manifest_id: String,
    provider: String,
    defaults: Value,
}

struct CapabilitySlot {
    current_option: String,
    state: EngineState,
    generation: u64,
    active_external: Option<Arc<ActiveExternal>>,
    active_builtin: Option<ActiveBuiltin>,
    last_error: Option<String>,
    persisted_option: String,
    explicitly_selected: bool,
}

impl CapabilitySlot {
    fn new() -> Self {
        Self {
            current_option: LEGACY_OPTION.to_string(),
            state: EngineState::Ready,
            generation: 0,
            active_external: None,
            active_builtin: None,
            last_error: None,
            persisted_option: LEGACY_OPTION.to_string(),
            explicitly_selected: false,
        }
    }
}

struct ManagerInner {
    catalog: Catalog,
    overrides: BTreeMap<String, Value>,
    trust: TrustStore,
    persisted: PersistedState,
    builtins: BTreeSet<(Capability, String)>,
    slots: [CapabilitySlot; 5],
    revision: u64,
}

/// Transactional host manager for external engine processes and built-in profiles.
pub struct EngineManager {
    data_root: PathBuf,
    engines_dir: PathBuf,
    limits: ScanLimits,
    switch_locks: [Mutex<()>; 5],
    persist_lock: Mutex<()>,
    launcher: Arc<dyn SessionLauncher>,
    inner: RwLock<ManagerInner>,
}

struct SwitchingRollbackGuard<'a> {
    manager: &'a EngineManager,
    cap: Capability,
    prev_state: EngineState,
    expected_gen: u64,
    committed: bool,
}

impl<'a> SwitchingRollbackGuard<'a> {
    fn commit(mut self) {
        self.committed = true;
    }
}

impl Drop for SwitchingRollbackGuard<'_> {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let mut inner = write_rw(&self.manager.inner);
        let slot = &mut inner.slots[self.cap.index()];
        if slot.state == EngineState::Switching && slot.generation == self.expected_gen {
            slot.state = self.prev_state;
            inner.revision = inner.revision.wrapping_add(1);
        }
    }
}

fn lock_mutex<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn read_rw<T>(rw: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    rw.read().unwrap_or_else(|e| e.into_inner())
}

fn write_rw<T>(rw: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    rw.write().unwrap_or_else(|e| e.into_inner())
}

fn supported_in_edition(cap: Capability) -> bool {
    cap != Capability::Gesture && (!cfg!(feature = "public") || cap != Capability::Gaze)
}

fn sanitize_reason(reason: &str) -> String {
    let cleaned: String = reason
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_REASON_CHARS)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "invalid engine output".to_string()
    } else {
        trimmed.to_string()
    }
}

impl EngineManager {
    /// Opens an engine manager rooted at `data_root`, scanning `<data_root>/engines`
    /// and restoring any previously persisted and approved selections.
    pub fn open(data_root: &Path) -> Result<Self> {
        Self::open_with_builtins(data_root, BTreeSet::new())
    }

    pub(crate) fn open_with_builtins(
        data_root: &Path,
        builtins: BTreeSet<(Capability, String)>,
    ) -> Result<Self> {
        Self::open_with_launcher_and_limits(
            data_root,
            builtins,
            Arc::new(TransportLauncher),
            ScanLimits::default(),
        )
    }

    pub(crate) fn open_with_launcher_and_limits(
        data_root: &Path,
        builtins: BTreeSet<(Capability, String)>,
        launcher: Arc<dyn SessionLauncher>,
        limits: ScanLimits,
    ) -> Result<Self> {
        if data_root.as_os_str().is_empty() {
            bail!("data_root cannot be empty");
        }
        if data_root.exists() {
            if !data_root.is_dir() {
                bail!("data_root must be a directory");
            }
        } else {
            fs::create_dir_all(data_root)?;
        }
        let canon_root = fs::canonicalize(data_root)?;
        let engines_dir = canon_root.join("engines");
        // Private executable copies left by a crashed process (never this one's).
        sweep_stale_runs(&canon_root);

        let trust = TrustStore::load(&canon_root);
        let persisted = PersistedState::load(&canon_root);
        let overrides = load_local_overrides(&canon_root);
        let catalog = scan_catalog_with_limits(&engines_dir, limits);

        let manager = Self {
            data_root: canon_root,
            engines_dir,
            limits,
            switch_locks: [
                Mutex::new(()),
                Mutex::new(()),
                Mutex::new(()),
                Mutex::new(()),
                Mutex::new(()),
            ],
            persist_lock: Mutex::new(()),
            launcher,
            inner: RwLock::new(ManagerInner {
                catalog,
                overrides,
                trust,
                persisted,
                builtins,
                slots: [
                    CapabilitySlot::new(),
                    CapabilitySlot::new(),
                    CapabilitySlot::new(),
                    CapabilitySlot::new(),
                    CapabilitySlot::new(),
                ],
                revision: 1,
            }),
        };

        for cap in Capability::ALL {
            if supported_in_edition(cap) { manager.restore_persisted(cap); }
        }

        Ok(manager)
    }

    pub fn data_root(&self) -> &Path {
        &self.data_root
    }

    pub fn catalog(&self) -> Catalog {
        read_rw(&self.inner).catalog.clone()
    }

    pub fn is_approved(&self, manifest_id: &str) -> bool {
        let inner = read_rw(&self.inner);
        let Some(engine) = inner.catalog.get(manifest_id) else {
            return false;
        };
        match &engine.kind {
            EngineKind::External { .. } => inner.trust.is_approved_for_discovery(engine),
            EngineKind::Builtin { provider } => inner
                .builtins
                .contains(&(engine.manifest.capability, provider.clone())),
        }
    }

    pub fn last_error(&self, cap: Capability) -> Option<String> {
        read_rw(&self.inner).slots[cap.index()].last_error.clone()
    }

    /// Re-scans `<data_root>/engines` without running code, copying weights, or granting trust.
    pub fn refresh(&self) -> Result<()> {
        let new_catalog = scan_catalog_with_limits(&self.engines_dir, self.limits);
        let new_overrides = load_local_overrides(&self.data_root);

        let _g0 = lock_mutex(&self.switch_locks[0]);
        let _g1 = lock_mutex(&self.switch_locks[1]);
        let _g2 = lock_mutex(&self.switch_locks[2]);
        let _g3 = lock_mutex(&self.switch_locks[3]);
        let _g4 = lock_mutex(&self.switch_locks[4]);

        let mut to_drop: Vec<Arc<ActiveExternal>> = Vec::new();
        {
            let mut inner = write_rw(&self.inner);
            inner.catalog = new_catalog;
            inner.overrides = new_overrides;

            for cap in Capability::ALL {
                let idx = cap.index();
                if let Some(active) = inner.slots[idx].active_external.clone() {
                    let still_valid = inner
                        .catalog
                        .get(&active.manifest_id)
                        .map(|eng| {
                            eng.manifest.capability == cap
                                && eng.is_external()
                                && eng.content_hash == active.content_hash
                                && inner.trust.is_approved_for_discovery(eng)
                        })
                        .unwrap_or(false);

                    if !still_valid {
                        active.cancelled.store(true, Ordering::SeqCst);
                        let slot = &mut inner.slots[idx];
                        slot.active_external = None;
                        slot.current_option = LEGACY_OPTION.to_string();
                        slot.state = EngineState::Fallback;
                        slot.last_error = Some("engine changed or removed".to_string());
                        slot.generation = slot.generation.wrapping_add(1);
                        to_drop.push(active);
                    }
                } else if let Some(active_b) = inner.slots[idx].active_builtin.clone() {
                    let refreshed = inner.catalog.get(&active_b.manifest_id).and_then(|eng| {
                        if eng.manifest.capability == cap
                            && eng.builtin_provider() == Some(active_b.provider.as_str())
                            && inner.builtins.contains(&(cap, active_b.provider.clone()))
                        {
                            Some(merge_defaults(
                                &eng.manifest.defaults,
                                inner.overrides.get(&active_b.manifest_id),
                            ))
                        } else {
                            None
                        }
                    });

                    if let Some(merged_defaults) = refreshed {
                        if let Some(b) = inner.slots[idx].active_builtin.as_mut() {
                            b.defaults = merged_defaults;
                        }
                    } else {
                        let slot = &mut inner.slots[idx];
                        slot.active_builtin = None;
                        slot.current_option = LEGACY_OPTION.to_string();
                        slot.state = EngineState::Fallback;
                        slot.last_error = Some("builtin engine profile unavailable".to_string());
                        slot.generation = slot.generation.wrapping_add(1);
                    }
                }
            }

            inner.revision = inner.revision.wrapping_add(1);
        }

        drop(_g4);
        drop(_g3);
        drop(_g2);
        drop(_g1);
        drop(_g0);
        drop(to_drop);
        Ok(())
    }

    pub fn options(&self, cap: Capability, local: bool) -> Vec<(String, String)> {
        if !supported_in_edition(cap) { return vec![]; }
        let inner = read_rw(&self.inner);
        let mut out = vec![(LEGACY_OPTION.to_string(), LEGACY_LABEL.to_string())];
        for engine in inner.catalog.for_capability(cap) {
            match &engine.kind {
                EngineKind::Builtin { provider } => {
                    if inner.builtins.contains(&(cap, provider.clone())) {
                        out.push((engine.option_id(), engine.manifest.title.clone()));
                    }
                }
                EngineKind::External { .. } => {
                    if local || inner.trust.is_approved_for_discovery(engine) {
                        out.push((engine.option_id(), engine.manifest.title.clone()));
                    }
                }
            }
        }
        out
    }

    pub fn current(&self, cap: Capability) -> String {
        read_rw(&self.inner).slots[cap.index()]
            .current_option
            .clone()
    }

    pub fn state(&self, cap: Capability) -> &'static str {
        read_rw(&self.inner).slots[cap.index()].state.as_str()
    }

    pub fn revision(&self) -> u64 {
        read_rw(&self.inner).revision
    }

    pub fn active(&self, cap: Capability) -> bool {
        read_rw(&self.inner).slots[cap.index()]
            .active_external
            .is_some()
    }

    pub fn builtin(&self, cap: Capability) -> Option<(String, Value)> {
        read_rw(&self.inner).slots[cap.index()]
            .active_builtin
            .as_ref()
            .map(|b| (b.provider.clone(), b.defaults.clone()))
    }

    pub fn register_builtin(&self, cap: Capability, id: &str) {
        if !is_valid_builtin_id(id) {
            return;
        }
        let _switch = lock_mutex(&self.switch_locks[cap.index()]);

        let pending_restore: Option<(Engine, Option<Value>, String)> = {
            let mut inner = write_rw(&self.inner);
            let inserted = inner.builtins.insert((cap, id.to_string()));
            let has_match = inner
                .catalog
                .for_capability(cap)
                .any(|e| e.builtin_provider() == Some(id));
            if inserted && has_match {
                inner.revision = inner.revision.wrapping_add(1);
            }

            let slot = &inner.slots[cap.index()];
            if !slot.explicitly_selected
                && slot.state == EngineState::Fallback
                && slot.current_option == LEGACY_OPTION
            {
                slot.persisted_option
                    .strip_prefix(PKG_PREFIX)
                    .and_then(|manifest_id| {
                        let eng = inner.catalog.get(manifest_id)?;
                        if eng.manifest.capability == cap && eng.builtin_provider() == Some(id) {
                            Some((
                                eng.clone(),
                                inner.overrides.get(manifest_id).cloned(),
                                slot.persisted_option.clone(),
                            ))
                        } else {
                            None
                        }
                    })
            } else {
                None
            }
        };

        if let Some((engine, override_val, option_id)) = pending_restore {
            if let Ok(fresh) = revalidate_package_in_root(&self.engines_dir, &engine, self.limits) {
                if fresh.content_hash == engine.content_hash {
                    let merged = merge_defaults(&fresh.manifest.defaults, override_val.as_ref());
                    let mut inner = write_rw(&self.inner);
                    let slot = &mut inner.slots[cap.index()];
                    if !slot.explicitly_selected
                        && slot.state == EngineState::Fallback
                        && slot.persisted_option == option_id
                    {
                        slot.active_builtin = Some(ActiveBuiltin {
                            manifest_id: fresh.manifest.id,
                            provider: id.to_string(),
                            defaults: merged,
                        });
                        slot.current_option = option_id;
                        slot.state = EngineState::Ready;
                        slot.last_error = None;
                        slot.generation = slot.generation.wrapping_add(1);
                        inner.revision = inner.revision.wrapping_add(1);
                    }
                }
            }
        }
    }

    /// Transactionally switches `cap` to `option` (`"legacy"` or `"pkg:<id>"`).
    /// Blocking; run off the main thread. `local = true` grants trust for the content
    /// found on disk now; prefer `select_checked` from a UI that showed a version.
    pub fn select(&self, cap: Capability, option: &str, local: bool) -> Result<()> {
        self.select_with(
            cap,
            option,
            SelectMode {
                grant: local,
                detailed: local,
                expected_hash: None,
                grant_needs_hash: false,
            },
        )
    }

    /// Switches `cap` to `option` only if the package still has exactly the
    /// `expected_hash` content the user was shown. A custom engine runs only with
    /// an existing valid trust pin for that content, unless `approve_custom` is set,
    /// in which case the pin for exactly that content is written after the engine
    /// starts and checks out. Approval needs `expected_hash`. `"legacy"` always works;
    /// built-in profiles need no trust and are checked against `expected_hash` when given.
    pub fn select_checked(
        &self,
        cap: Capability,
        option: &str,
        approve_custom: bool,
        expected_hash: Option<&str>,
    ) -> Result<()> {
        self.select_with(
            cap,
            option,
            SelectMode {
                grant: approve_custom,
                detailed: true,
                expected_hash,
                grant_needs_hash: true,
            },
        )
    }

    fn select_with(&self, cap: Capability, option: &str, mode: SelectMode<'_>) -> Result<()> {
        if !supported_in_edition(cap) { bail!("engine unavailable in this edition"); }
        let local = mode.detailed;
        if !is_valid_option_id(option) {
            bail!("invalid engine option");
        }

        let _switch = lock_mutex(&self.switch_locks[cap.index()]);

        if option == LEGACY_OPTION {
            let old_ext = {
                let _persist = lock_mutex(&self.persist_lock);
                let mut persisted_clone = read_rw(&self.inner).persisted.clone();
                persisted_clone.set_selection(cap, LEGACY_OPTION.to_string());
                if let Err(err) = persisted_clone.save(&self.data_root) {
                    if !local {
                        bail!("failed to save engine selection");
                    }
                    return Err(err);
                }

                let mut inner = write_rw(&self.inner);
                inner.persisted = persisted_clone;
                let slot = &mut inner.slots[cap.index()];
                let old = slot.active_external.take();
                if let Some(ref ext) = old {
                    ext.cancelled.store(true, Ordering::SeqCst);
                }
                slot.active_builtin = None;
                slot.current_option = LEGACY_OPTION.to_string();
                slot.persisted_option = LEGACY_OPTION.to_string();
                slot.state = EngineState::Ready;
                slot.last_error = None;
                slot.explicitly_selected = true;
                slot.generation = slot.generation.wrapping_add(1);
                inner.revision = inner.revision.wrapping_add(1);
                old
            };
            drop(old_ext);
            return Ok(());
        }

        let manifest_id = option
            .strip_prefix(PKG_PREFIX)
            .ok_or_else(|| anyhow!("invalid engine option"))?;

        let (engine, override_val, prev_state, expected_gen, already_running_hash) = {
            let mut inner = write_rw(&self.inner);
            let Some(engine) = inner.catalog.get(manifest_id).cloned() else {
                bail!("engine not available");
            };
            if engine.manifest.capability != cap {
                bail!("engine not available");
            }
            if let Some(shown) = mode.expected_hash {
                if engine.content_hash != shown {
                    if !local {
                        bail!("engine package changed; re-approve on Mac");
                    }
                    bail!("engine changed since it was shown; refresh and choose again");
                }
            }
            match &engine.kind {
                EngineKind::Builtin { provider } => {
                    if !inner.builtins.contains(&(cap, provider.clone())) {
                        bail!("engine not available");
                    }
                }
                EngineKind::External { .. } => {
                    if mode.grant && mode.grant_needs_hash && mode.expected_hash.is_none() {
                        bail!("approving an engine needs the version that was shown; refresh and choose again");
                    }
                    if !mode.grant && !inner.trust.is_approved_for_discovery(&engine) {
                        if !local {
                            bail!("engine requires local approval on Mac");
                        }
                        bail!("engine is not approved; approve it on this Mac first");
                    }
                }
            }

            let override_val = inner.overrides.get(manifest_id).cloned();
            let slot = &mut inner.slots[cap.index()];
            let already_running_hash = if slot.current_option == option
                && slot.state == EngineState::Ready
            {
                slot.active_external
                    .as_ref()
                    .filter(|ext| {
                        ext.option_id == option
                            && ext.alive.load(Ordering::SeqCst)
                            && !ext.cancelled.load(Ordering::SeqCst)
                    })
                    .map(|ext| ext.content_hash.clone())
            } else {
                None
            };

            let prev_state = slot.state;
            let expected_gen = slot.generation;
            slot.state = EngineState::Switching;
            inner.revision = inner.revision.wrapping_add(1);
            (
                engine,
                override_val,
                prev_state,
                expected_gen,
                already_running_hash,
            )
        };

        let rollback = SwitchingRollbackGuard {
            manager: self,
            cap,
            prev_state,
            expected_gen,
            committed: false,
        };

        // Re-validate package files on disk before activation/launch.
        let fresh = match revalidate_package_in_root(&self.engines_dir, &engine, self.limits) {
            Ok(f) => f,
            Err(err) => {
                if !local {
                    bail!("engine package changed; re-approve on Mac");
                }
                bail!("engine package validation failed: {err}");
            }
        };

        if fresh.content_hash != engine.content_hash
            || mode.expected_hash.is_some_and(|shown| fresh.content_hash != shown)
        {
            if !local {
                bail!("engine package changed; re-approve on Mac");
            }
            bail!("engine package changed on disk; refresh before selecting");
        }

        match &fresh.kind {
            EngineKind::Builtin { provider } => {
                let merged = merge_defaults(&fresh.manifest.defaults, override_val.as_ref());
                let old_ext = {
                    let _persist = lock_mutex(&self.persist_lock);
                    if !read_rw(&self.inner)
                        .builtins
                        .contains(&(cap, provider.clone()))
                    {
                        bail!("engine not available");
                    }
                    let mut persisted_clone = read_rw(&self.inner).persisted.clone();
                    persisted_clone.set_selection(cap, option.to_string());
                    if let Err(err) = persisted_clone.save(&self.data_root) {
                        if !local {
                            bail!("failed to save engine selection");
                        }
                        return Err(err);
                    }

                    let mut inner = write_rw(&self.inner);
                    inner.persisted = persisted_clone;
                    let slot = &mut inner.slots[cap.index()];
                    let old = slot.active_external.take();
                    if let Some(ref ext) = old {
                        ext.cancelled.store(true, Ordering::SeqCst);
                    }
                    slot.active_builtin = Some(ActiveBuiltin {
                        manifest_id: fresh.manifest.id.clone(),
                        provider: provider.clone(),
                        defaults: merged,
                    });
                    slot.current_option = option.to_string();
                    slot.persisted_option = option.to_string();
                    slot.state = EngineState::Ready;
                    slot.last_error = None;
                    slot.explicitly_selected = true;
                    slot.generation = slot.generation.wrapping_add(1);
                    inner.revision = inner.revision.wrapping_add(1);
                    rollback.commit();
                    old
                };
                drop(old_ext);
                Ok(())
            }
            EngineKind::External { .. } => {
                // O(1) bounded sample check on any large data-only shards (no full weight scan).
                let large_samples = match compute_large_asset_samples(&self.engines_dir, &fresh, self.limits) {
                    Ok(s) => s,
                    Err(err) => {
                        if !local {
                            bail!("engine package changed; re-approve on Mac");
                        }
                        bail!("engine asset verification failed: {err}");
                    }
                };

                if !mode.grant
                    && !read_rw(&self.inner)
                        .trust
                        .is_approved_for_launch(&fresh, &large_samples)
                {
                    if !local {
                        bail!("engine package changed; re-approve on Mac");
                    }
                    bail!("engine changed since approval; approve it again on this Mac");
                }

                // If the exact same verified external engine is still running and healthy, keep it.
                let samples_match_trust = read_rw(&self.inner)
                    .trust
                    .is_approved_for_launch(&fresh, &large_samples);
                if already_running_hash.as_deref() == Some(fresh.content_hash.as_str())
                    && samples_match_trust
                {
                    let _persist = lock_mutex(&self.persist_lock);
                    let still_same_live = {
                        let inner = read_rw(&self.inner);
                        let slot = &inner.slots[cap.index()];
                        slot.generation == expected_gen
                            && slot
                                .active_external
                                .as_ref()
                                .map(|ext| {
                                    ext.option_id == option
                                        && ext.alive.load(Ordering::SeqCst)
                                        && !ext.cancelled.load(Ordering::SeqCst)
                                })
                                .unwrap_or(false)
                    };
                    if still_same_live {
                        let mut persisted_clone = read_rw(&self.inner).persisted.clone();
                        if persisted_clone.selection_for(cap) != option {
                            persisted_clone.set_selection(cap, option.to_string());
                            if let Err(err) = persisted_clone.save(&self.data_root) {
                                if !local {
                                    bail!("failed to save engine selection");
                                }
                                return Err(err);
                            }
                        }

                        let mut inner = write_rw(&self.inner);
                        let slot = &mut inner.slots[cap.index()];
                        if slot.generation == expected_gen && slot.active_external.is_some() {
                            inner.persisted = persisted_clone;
                            let slot = &mut inner.slots[cap.index()];
                            slot.state = EngineState::Ready;
                            slot.persisted_option = option.to_string();
                            slot.explicitly_selected = true;
                            inner.revision = inner.revision.wrapping_add(1);
                            rollback.commit();
                            return Ok(());
                        }
                    }
                }

                // Exactly the validated executable bytes run: a private copy whose
                // SHA-256 matches the digest inside `fresh.content_hash`.
                let staged = match stage_executable(&self.data_root, &self.engines_dir, &fresh, self.limits) {
                    Ok(staged) => staged,
                    Err(StageError::Changed) => {
                        if !local {
                            bail!("engine package changed; re-approve on Mac");
                        }
                        bail!("engine package changed on disk; refresh before selecting");
                    }
                    Err(err) => {
                        if !local {
                            bail!("engine failed to start");
                        }
                        bail!("engine failed to start: {err}");
                    }
                };

                let merged = merge_defaults(&fresh.manifest.defaults, override_val.as_ref());
                let new_session = match self.launcher.start(&staged, cap, &merged) {
                    Ok(s) => s,
                    Err(err) => {
                        if !local {
                            bail!("engine failed to start");
                        }
                        bail!("engine failed to start: {err}");
                    }
                };
                let new_session: Box<dyn EngineSession> = Box::new(StagedSession {
                    session: new_session,
                    _staged: staged,
                });
                // The package changed while the copy was starting (for example an
                // asset): the session is dropped and nothing is published or pinned.
                if !self.unchanged_since_validation(&fresh, &large_samples) {
                    drop(new_session);
                    if !local {
                        bail!("engine package changed; re-approve on Mac");
                    }
                    bail!("engine package changed while starting; refresh before selecting");
                }

                let old_ext = {
                    let _persist = lock_mutex(&self.persist_lock);
                    let (mut trust_clone, mut persisted_clone) = {
                        let inner = read_rw(&self.inner);
                        (inner.trust.clone(), inner.persisted.clone())
                    };

                    if mode.grant {
                        trust_clone.grant(
                            manifest_id.to_string(),
                            cap,
                            fresh.content_hash.clone(),
                            large_samples,
                        );
                        if let Err(err) = trust_clone.save(&self.data_root) {
                            drop(new_session);
                            return Err(err);
                        }
                    }

                    persisted_clone.set_selection(cap, option.to_string());
                    if let Err(err) = persisted_clone.save(&self.data_root) {
                        drop(new_session);
                        if !local {
                            bail!("failed to save engine selection");
                        }
                        return Err(err);
                    }

                    let mut inner = write_rw(&self.inner);
                    if mode.grant {
                        inner.trust = trust_clone;
                    }
                    inner.persisted = persisted_clone;
                    let slot = &mut inner.slots[cap.index()];
                    let old = slot.active_external.take();
                    if let Some(ref ext) = old {
                        ext.cancelled.store(true, Ordering::SeqCst);
                    }
                    slot.active_builtin = None;
                    slot.generation = slot.generation.wrapping_add(1);
                    let new_gen = slot.generation;
                    slot.active_external = Some(Arc::new(ActiveExternal {
                        option_id: option.to_string(),
                        manifest_id: manifest_id.to_string(),
                        content_hash: fresh.content_hash,
                        generation: new_gen,
                        cancelled: AtomicBool::new(false),
                        alive: AtomicBool::new(true),
                        session: Mutex::new(Some(new_session)),
                    }));
                    slot.current_option = option.to_string();
                    slot.persisted_option = option.to_string();
                    slot.state = EngineState::Ready;
                    slot.last_error = None;
                    slot.explicitly_selected = true;
                    inner.revision = inner.revision.wrapping_add(1);
                    rollback.commit();
                    old
                };

                drop(old_ext);
                Ok(())
            }
        }
    }

    pub fn stock_speaker(&self, option: &str, pin: &str) -> Option<String> {
        let inner = read_rw(&self.inner);
        let (id, hash, name) = inner.persisted.stock.as_ref()?;
        (id == option && hash == pin).then(|| name.clone())
    }

    pub fn choose_stock_speaker(&self, option: &str, pin: &str, speaker: &str) -> Result<()> {
        let cap = Capability::Speech;
        let _switch = lock_mutex(&self.switch_locks[cap.index()]);
        let _persist = lock_mutex(&self.persist_lock);
        let mut inner = write_rw(&self.inner);
        let active = inner.slots[cap.index()].active_external.as_ref()
            .filter(|a| a.option_id == option && a.content_hash == pin && !a.cancelled.load(Ordering::SeqCst))
            .ok_or_else(|| anyhow!("speech package changed"))?;
        let valid = inner.catalog.get(&active.manifest_id)
            .filter(|e| e.content_hash == pin).and_then(crate::stock::inventory)
            .is_some_and(|v| v.speakers.iter().any(|s| s == speaker));
        if !valid { bail!("stock speaker unavailable") }
        let mut next = inner.persisted.clone();
        next.stock = Some((option.into(), pin.into(), speaker.into()));
        next.save(&self.data_root)?;
        inner.persisted = next;
        inner.revision += 1;
        Ok(())
    }

    pub fn request(
        &self,
        cap: Capability,
        data: Value,
        timeout: Duration,
        cancelled: &dyn Fn() -> bool,
        chunk: &mut dyn FnMut(Value) -> Result<()>,
    ) -> Result<Value> {
        if !data.is_object() {
            bail!("engine request data must be a JSON object");
        }
        if timeout.is_zero() {
            bail!("engine request timeout must be positive");
        }
        if cancelled() {
            bail!("engine request cancelled");
        }

        let active = read_rw(&self.inner).slots[cap.index()]
            .active_external
            .clone()
            .ok_or_else(|| anyhow!("no active external engine for {}", cap.key()))?;

        if active.cancelled.load(Ordering::SeqCst) {
            bail!("stale engine reply rejected");
        }

        let mut data = data;
        if cap == Capability::Speech {
            if let Some(voice) = data.get_mut("voice").and_then(Value::as_object_mut) {
                if !voice.contains_key("preset") && !voice.contains_key("id") {
                    if let Some(name) = self.stock_speaker(&active.option_id, &active.content_hash) {
                        voice.insert("preset".into(), Value::String(name));
                    }
                }
            }
        }
        let mut session_guard = lock_mutex(&active.session);
        if cancelled() {
            bail!("engine request cancelled");
        }
        if active.cancelled.load(Ordering::SeqCst) {
            bail!("stale engine reply rejected");
        }

        let Some(session) = session_guard.as_mut() else {
            drop(session_guard);
            bail!("engine session is no longer active");
        };

        let mut streamed = false;
        let mut chunk_callback_failed = false;
        let mut chunk_protocol_failed = false;
        let combined_cancel = || cancelled() || active.cancelled.load(Ordering::SeqCst);

        let mut wrapped_chunk = |val: Value| -> Result<()> {
            if combined_cancel() {
                bail!("engine request cancelled");
            }
            if !val.is_object() {
                chunk_protocol_failed = true;
                bail!("engine chunk data must be a JSON object");
            }
            streamed = true;
            if let Err(err) = chunk(val) {
                chunk_callback_failed = true;
                return Err(err);
            }
            Ok(())
        };

        let result = session.request(data, timeout, &combined_cancel, &mut wrapped_chunk);

        let caller_cancelled = cancelled();
        let superseded = active.cancelled.load(Ordering::SeqCst);

        if caller_cancelled {
            drop(session_guard);
            bail!("engine request cancelled");
        }
        if superseded {
            drop(session_guard);
            bail!("stale engine reply rejected");
        }

        match result {
            Ok(val) => {
                if !val.is_object() {
                    active.alive.store(false, Ordering::SeqCst);
                    *session_guard = None;
                    drop(session_guard);
                    self.fallback_after_failure(cap, active.generation, "invalid engine output");
                    bail!("engine response data must be a JSON object");
                }
                drop(session_guard);

                let current_gen = read_rw(&self.inner).slots[cap.index()].generation;
                if active.cancelled.load(Ordering::SeqCst) || current_gen != active.generation {
                    bail!("stale engine reply rejected");
                }
                Ok(val)
            }
            Err(err) => {
                if chunk_callback_failed && !chunk_protocol_failed {
                    drop(session_guard);
                    return Err(err);
                }

                // Transport crash, timeout, or protocol violation: tear down and recover.
                active.alive.store(false, Ordering::SeqCst);
                *session_guard = None;
                drop(session_guard);
                self.fallback_after_failure(cap, active.generation, "engine transport failure");
                if streamed {
                    bail!("engine failed after stream began: {err}");
                }
                Err(err)
            }
        }
    }

    pub fn invalidate(&self, cap: Capability, reason: &str) {
        let safe_reason = sanitize_reason(reason);
        let old_ext = {
            let mut inner = write_rw(&self.inner);
            let slot = &mut inner.slots[cap.index()];
            let had_custom = slot.active_external.is_some()
                || slot.active_builtin.is_some()
                || slot.current_option != LEGACY_OPTION;
            if !had_custom {
                return;
            }
            let old = slot.active_external.take();
            if let Some(ref ext) = old {
                ext.cancelled.store(true, Ordering::SeqCst);
            }
            slot.active_builtin = None;
            slot.current_option = LEGACY_OPTION.to_string();
            slot.state = EngineState::Fallback;
            slot.last_error = Some(safe_reason);
            slot.generation = slot.generation.wrapping_add(1);
            inner.revision = inner.revision.wrapping_add(1);
            old
        };
        drop(old_ext);
    }

    fn fallback_after_failure(&self, cap: Capability, expected_generation: u64, reason: &str) {
        let safe_reason = sanitize_reason(reason);
        let old_ext = {
            let mut inner = write_rw(&self.inner);
            let slot = &mut inner.slots[cap.index()];
            if slot.generation != expected_generation {
                return;
            }
            let old = slot.active_external.take();
            if let Some(ref ext) = old {
                ext.cancelled.store(true, Ordering::SeqCst);
            }
            slot.active_builtin = None;
            slot.current_option = LEGACY_OPTION.to_string();
            slot.state = EngineState::Fallback;
            slot.last_error = Some(safe_reason);
            slot.generation = slot.generation.wrapping_add(1);
            inner.revision = inner.revision.wrapping_add(1);
            old
        };
        drop(old_ext);
    }

    fn restore_persisted(&self, cap: Capability) {
        let saved = {
            let mut inner = write_rw(&self.inner);
            let saved = inner.persisted.selection_for(cap).to_string();
            inner.slots[cap.index()].persisted_option = saved.clone();
            saved
        };

        if saved == LEGACY_OPTION {
            return;
        }

        let Some(manifest_id) = saved.strip_prefix(PKG_PREFIX) else {
            self.mark_startup_fallback(cap, "saved engine option invalid");
            return;
        };

        let (engine, override_val, builtin_registered, discovery_approved) = {
            let inner = read_rw(&self.inner);
            let Some(engine) = inner.catalog.get(manifest_id).cloned() else {
                drop(inner);
                self.mark_startup_fallback(cap, "saved engine missing");
                return;
            };
            if engine.manifest.capability != cap {
                drop(inner);
                self.mark_startup_fallback(cap, "saved engine capability mismatch");
                return;
            }
            let override_val = inner.overrides.get(manifest_id).cloned();
            let builtin_registered = match &engine.kind {
                EngineKind::Builtin { provider } => inner.builtins.contains(&(cap, provider.clone())),
                EngineKind::External { .. } => false,
            };
            let discovery_approved = inner.trust.is_approved_for_discovery(&engine);
            (engine, override_val, builtin_registered, discovery_approved)
        };

        let Ok(fresh) = revalidate_package_in_root(&self.engines_dir, &engine, self.limits) else {
            self.mark_startup_fallback(cap, "saved engine invalid");
            return;
        };
        if fresh.content_hash != engine.content_hash {
            self.mark_startup_fallback(cap, "saved engine changed on disk");
            return;
        }

        match &fresh.kind {
            EngineKind::Builtin { provider } => {
                if !builtin_registered {
                    self.mark_startup_fallback(cap, "builtin provider not registered");
                    return;
                }
                let merged = merge_defaults(&fresh.manifest.defaults, override_val.as_ref());
                let mut inner = write_rw(&self.inner);
                let slot = &mut inner.slots[cap.index()];
                slot.active_builtin = Some(ActiveBuiltin {
                    manifest_id: fresh.manifest.id,
                    provider: provider.clone(),
                    defaults: merged,
                });
                slot.current_option = saved;
                slot.state = EngineState::Ready;
                slot.last_error = None;
                slot.generation = slot.generation.wrapping_add(1);
                inner.revision = inner.revision.wrapping_add(1);
            }
            EngineKind::External { .. } => {
                if !discovery_approved {
                    self.mark_startup_fallback(cap, "saved engine requires approval");
                    return;
                }
                let Ok(large_samples) = compute_large_asset_samples(&self.engines_dir, &fresh, self.limits) else {
                    self.mark_startup_fallback(cap, "saved engine assets invalid");
                    return;
                };
                if !read_rw(&self.inner)
                    .trust
                    .is_approved_for_launch(&fresh, &large_samples)
                {
                    self.mark_startup_fallback(cap, "saved engine requires approval");
                    return;
                }
                let staged = match stage_executable(&self.data_root, &self.engines_dir, &fresh, self.limits) {
                    Ok(staged) => staged,
                    Err(StageError::Changed) => {
                        self.mark_startup_fallback(cap, "saved engine changed on disk");
                        return;
                    }
                    Err(_) => {
                        self.mark_startup_fallback(cap, "saved engine cannot start safely");
                        return;
                    }
                };
                let merged = merge_defaults(&fresh.manifest.defaults, override_val.as_ref());
                let Ok(session) = self.launcher.start(&staged, cap, &merged) else {
                    self.mark_startup_fallback(cap, "saved engine failed to start");
                    return;
                };
                let session: Box<dyn EngineSession> = Box::new(StagedSession {
                    session,
                    _staged: staged,
                });
                if !self.unchanged_since_validation(&fresh, &large_samples) {
                    drop(session);
                    self.mark_startup_fallback(cap, "saved engine changed on disk");
                    return;
                }
                let mut inner = write_rw(&self.inner);
                let slot = &mut inner.slots[cap.index()];
                slot.generation = slot.generation.wrapping_add(1);
                let new_gen = slot.generation;
                slot.active_external = Some(Arc::new(ActiveExternal {
                    option_id: saved.clone(),
                    manifest_id: manifest_id.to_string(),
                    content_hash: fresh.content_hash,
                    generation: new_gen,
                    cancelled: AtomicBool::new(false),
                    alive: AtomicBool::new(true),
                    session: Mutex::new(Some(session)),
                }));
                slot.current_option = saved;
                slot.state = EngineState::Ready;
                slot.last_error = None;
                inner.revision = inner.revision.wrapping_add(1);
            }
        }
    }

    /// Re-reads the package after its process started. Any change to the manifest,
    /// executable, small assets, large-shard metadata (size, inode, mtime, ctime in ns)
    /// or large-shard samples since validation fails closed.
    fn unchanged_since_validation(
        &self,
        validated: &Engine,
        samples: &BTreeMap<String, String>,
    ) -> bool {
        let Ok(again) = revalidate_package_in_root(&self.engines_dir, validated, self.limits) else {
            return false;
        };
        if again.content_hash != validated.content_hash {
            return false;
        }
        matches!(
            compute_large_asset_samples(&self.engines_dir, &again, self.limits),
            Ok(ref s) if s == samples
        )
    }

    fn mark_startup_fallback(&self, cap: Capability, reason: &str) {
        let mut inner = write_rw(&self.inner);
        let slot = &mut inner.slots[cap.index()];
        slot.active_external = None;
        slot.active_builtin = None;
        slot.current_option = LEGACY_OPTION.to_string();
        slot.state = EngineState::Fallback;
        slot.last_error = Some(sanitize_reason(reason));
        slot.generation = slot.generation.wrapping_add(1);
        inner.revision = inner.revision.wrapping_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{scan_catalog, AssetVerification};
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;
    use std::thread;
    use tempfile::TempDir;

    #[cfg(unix)]
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};

    type StartFn = dyn Fn(&Path, Capability, &Value) -> Result<Box<dyn EngineSession>> + Send + Sync;
    type ReqFn = dyn Fn(
            Value,
            Duration,
            &dyn Fn() -> bool,
            &mut dyn FnMut(Value) -> Result<()>,
        ) -> Result<Value>
        + Send
        + Sync;

    struct FnLauncher {
        start_fn: Box<StartFn>,
    }

    impl FnLauncher {
        fn new<F>(f: F) -> Arc<Self>
        where
            F: Fn(&Path, Capability, &Value) -> Result<Box<dyn EngineSession>>
                + Send
                + Sync
                + 'static,
        {
            Arc::new(Self {
                start_fn: Box::new(f),
            })
        }
    }

    impl SessionLauncher for FnLauncher {
        fn start(
            &self,
            target: &StagedExecutable,
            cap: Capability,
            defaults: &Value,
        ) -> Result<Box<dyn EngineSession>> {
            (self.start_fn)(target.program(), cap, defaults)
        }
    }

    struct FnSession {
        req_fn: Box<ReqFn>,
        drops: Option<Arc<AtomicUsize>>,
    }

    impl FnSession {
        fn new<F>(f: F) -> Box<dyn EngineSession>
        where
            F: Fn(
                    Value,
                    Duration,
                    &dyn Fn() -> bool,
                    &mut dyn FnMut(Value) -> Result<()>,
                ) -> Result<Value>
                + Send
                + Sync
                + 'static,
        {
            Box::new(Self {
                req_fn: Box::new(f),
                drops: None,
            })
        }

        fn with_drop_counter<F>(drops: Arc<AtomicUsize>, f: F) -> Box<dyn EngineSession>
        where
            F: Fn(
                    Value,
                    Duration,
                    &dyn Fn() -> bool,
                    &mut dyn FnMut(Value) -> Result<()>,
                ) -> Result<Value>
                + Send
                + Sync
                + 'static,
        {
            Box::new(Self {
                req_fn: Box::new(f),
                drops: Some(drops),
            })
        }
    }

    impl Drop for FnSession {
        fn drop(&mut self) {
            if let Some(counter) = &self.drops {
                counter.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    impl EngineSession for FnSession {
        fn request(
            &mut self,
            data: Value,
            timeout: Duration,
            cancelled: &dyn Fn() -> bool,
            chunk: &mut dyn FnMut(Value) -> Result<()>,
        ) -> Result<Value> {
            (self.req_fn)(data, timeout, cancelled, chunk)
        }
    }

    fn write_external_pkg(
        root: &Path,
        dir_name: &str,
        id: &str,
        title: &str,
        cap: &str,
        exec_bytes: &[u8],
        assets: &[(&str, &[u8])],
        defaults: Value,
    ) -> PathBuf {
        let pkg = root.join("engines").join(dir_name);
        let bin_dir = pkg.join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let exec_path = bin_dir.join("engine");
        fs::write(&exec_path, exec_bytes).unwrap();
        #[cfg(unix)]
        {
            let mut perms = fs::metadata(&exec_path).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&exec_path, perms).unwrap();
        }
        let mut asset_names = Vec::new();
        for (rel, content) in assets {
            let p = pkg.join(rel);
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&p, content).unwrap();
            asset_names.push((*rel).to_string());
        }
        let manifest = json!({
            "schema": 1,
            "id": id,
            "title": title,
            "capability": cap,
            "protocol": 1,
            "executable": "bin/engine",
            "assets": asset_names,
            "defaults": defaults,
        });
        fs::write(
            pkg.join("manifest.json"),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        pkg
    }

    fn write_builtin_pkg(
        root: &Path,
        dir_name: &str,
        id: &str,
        title: &str,
        cap: &str,
        provider: &str,
        defaults: Value,
    ) -> PathBuf {
        let pkg = root.join("engines").join(dir_name);
        fs::create_dir_all(&pkg).unwrap();
        let manifest = json!({
            "schema": 1,
            "id": id,
            "title": title,
            "capability": cap,
            "protocol": 1,
            "builtin": provider,
            "assets": [],
            "defaults": defaults,
        });
        fs::write(
            pkg.join("manifest.json"),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        pkg
    }

    fn echo_launcher() -> Arc<FnLauncher> {
        FnLauncher::new(|_exe, _cap, defaults| {
            let defaults_clone = defaults.clone();
            Ok(FnSession::new(move |data, _timeout, _cancel, _chunk| {
                Ok(json!({ "echo": data, "defaults": defaults_clone }))
            }))
        })
    }

    fn open_test_mgr(root: &Path, launcher: Arc<dyn SessionLauncher>) -> EngineManager {
        EngineManager::open_with_launcher_and_limits(
            root,
            BTreeSet::new(),
            launcher,
            ScanLimits::default(),
        )
        .unwrap()
    }

    #[test]
    fn scan_rejects_symlinks_traversal_duplicates_and_bad_metadata() {
        let tmp = TempDir::new().unwrap();
        let engines = tmp.path().join("engines");
        fs::create_dir_all(&engines).unwrap();

        write_external_pkg(
            tmp.path(),
            "valid",
            "example.valid",
            "Valid Engine",
            "decider",
            b"#!/bin/sh\necho ok\n",
            &[("weights/a.bin", b"abc")],
            json!({}),
        );

        // Traversal in executable
        let trav = engines.join("traversal");
        fs::create_dir_all(&trav).unwrap();
        fs::write(
            trav.join("manifest.json"),
            serde_json::to_vec(&json!({
                "schema": 1,
                "id": "bad.trav",
                "title": "Bad Trav",
                "capability": "decider",
                "protocol": 1,
                "executable": "../valid/bin/engine",
                "assets": [],
                "defaults": {}
            }))
            .unwrap(),
        )
        .unwrap();

        // Unsupported protocol
        let proto = engines.join("bad-proto");
        fs::create_dir_all(proto.join("bin")).unwrap();
        fs::write(proto.join("bin/engine"), b"x").unwrap();
        fs::write(
            proto.join("manifest.json"),
            serde_json::to_vec(&json!({
                "schema": 1,
                "id": "bad.proto",
                "title": "Bad Proto",
                "capability": "decider",
                "protocol": 2,
                "executable": "bin/engine",
                "assets": [],
                "defaults": {}
            }))
            .unwrap(),
        )
        .unwrap();

        // Both executable and builtin
        let both = engines.join("both");
        fs::create_dir_all(both.join("bin")).unwrap();
        fs::write(both.join("bin/engine"), b"x").unwrap();
        fs::write(
            both.join("manifest.json"),
            serde_json::to_vec(&json!({
                "schema": 1,
                "id": "bad.both",
                "title": "Bad Both",
                "capability": "decider",
                "protocol": 1,
                "executable": "bin/engine",
                "builtin": "fast",
                "assets": [],
                "defaults": {}
            }))
            .unwrap(),
        )
        .unwrap();

        // Duplicate IDs across two folders: BOTH must be rejected
        write_external_pkg(
            tmp.path(),
            "dup_a",
            "dup.same",
            "Dup A",
            "speech",
            b"#!/bin/sh\n",
            &[],
            json!({}),
        );
        write_external_pkg(
            tmp.path(),
            "dup_b",
            "dup.same",
            "Dup B",
            "speech",
            b"#!/bin/sh\n",
            &[],
            json!({}),
        );

        #[cfg(unix)]
        {
            let outside = tmp.path().join("secret.txt");
            fs::write(&outside, b"secret").unwrap();
            let sym_pkg = engines.join("sym-asset");
            fs::create_dir_all(sym_pkg.join("bin")).unwrap();
            fs::write(sym_pkg.join("bin/engine"), b"x").unwrap();
            symlink(&outside, sym_pkg.join("leak.bin")).unwrap();
            fs::write(
                sym_pkg.join("manifest.json"),
                serde_json::to_vec(&json!({
                    "schema": 1,
                    "id": "bad.sym",
                    "title": "Bad Sym",
                    "capability": "decider",
                    "protocol": 1,
                    "executable": "bin/engine",
                    "assets": ["leak.bin"],
                    "defaults": {}
                }))
                .unwrap(),
            )
            .unwrap();

            symlink(engines.join("valid"), engines.join("sym-dir")).unwrap();
        }

        let catalog = scan_catalog(&engines);
        assert_eq!(catalog.engines.len(), 1);
        assert_eq!(catalog.engines[0].manifest.id, "example.valid");
        assert!(catalog.rejected.len() >= 5);
        assert!(catalog.get("dup.same").is_none());
    }

    #[test]
    fn large_asset_shards_use_metadata_only_discovery_and_invalidate_on_mutation() {
        let tmp = TempDir::new().unwrap();
        // Tiny fixture with reduced thresholds: 256-byte shard crosses 64-byte threshold,
        // 12-byte config stays below threshold. Zero real model weights scanned.
        let tiny_limits = ScanLimits {
            full_hash_asset_threshold: 64,
            large_asset_sample_bytes: 16,
            max_asset_bytes: 4096,
            max_total_package_bytes: 8192,
            ..ScanLimits::default()
        };

        let shard_v1 = vec![0x42u8; 256];
        let pkg = write_external_pkg(
            tmp.path(),
            "sharded",
            "example.sharded",
            "Sharded Model",
            "decider",
            b"#!/bin/sh\n#v1\n",
            &[
                ("config/meta.json", b"{\"v\":1}"),
                ("weights/shard-0001.bin", &shard_v1),
            ],
            json!({}),
        );

        let starts = Arc::new(AtomicUsize::new(0));
        let starts_c = starts.clone();
        let launcher = FnLauncher::new(move |_, _, _| {
            starts_c.fetch_add(1, Ordering::SeqCst);
            Ok(FnSession::new(|d, _, _, _| Ok(d)))
        });

        let mgr = EngineManager::open_with_launcher_and_limits(
            tmp.path(),
            BTreeSet::new(),
            launcher.clone(),
            tiny_limits,
        )
        .unwrap();

        // Confirm discovery classified small asset as FullHash and large shard as MetadataOnly.
        let cat = mgr.catalog();
        let eng = cat.get("example.sharded").unwrap();
        assert_eq!(eng.assets.len(), 2);
        assert!(matches!(
            eng.assets[0].verification,
            AssetVerification::FullHash { .. }
        ));
        assert!(matches!(
            eng.assets[1].verification,
            AssetVerification::MetadataOnly { .. }
        ));

        // Phone cannot see or launch unapproved sharded engine (starts stays 0).
        assert_eq!(mgr.options(Capability::Decider, false).len(), 1);
        assert!(mgr
            .select(Capability::Decider, "pkg:example.sharded", false)
            .is_err());
        assert_eq!(starts.load(Ordering::SeqCst), 0);

        // Local approval pins metadata + O(1) edge sample and launches once.
        mgr.select(Capability::Decider, "pkg:example.sharded", true)
            .unwrap();
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        assert_eq!(mgr.options(Capability::Decider, false).len(), 2);

        // Running requests do not re-launch or mutate files.
        let res = mgr
            .request(
                Capability::Decider,
                json!({ "ping": true }),
                Duration::from_secs(5),
                &|| false,
                &mut |_| Ok(()),
            )
            .unwrap();
        assert_eq!(res, json!({ "ping": true }));

        // Switch to legacy, then mutate shard size -> phone selection MUST NOT launch.
        mgr.select(Capability::Decider, "legacy", false).unwrap();
        let shard_path = pkg.join("weights/shard-0001.bin");
        let mut shard_v2 = vec![0x42u8; 260];
        shard_v2[0] = 0x99;
        fs::write(&shard_path, &shard_v2).unwrap();

        let err = mgr
            .select(Capability::Decider, "pkg:example.sharded", false)
            .unwrap_err();
        assert_eq!(err.to_string(), "engine package changed; re-approve on Mac");
        assert_eq!(starts.load(Ordering::SeqCst), 1);

        // Rescan must NOT auto-trust mutated shard.
        mgr.refresh().unwrap();
        assert_eq!(mgr.options(Capability::Decider, false).len(), 1);
        assert!(mgr
            .select(Capability::Decider, "pkg:example.sharded", false)
            .is_err());
        assert_eq!(starts.load(Ordering::SeqCst), 1);

        // Re-approve locally so shard_v2 is pinned, then test in-place byte mutation
        // with preserved size & mtime (caught by O(1) sample pin on phone & restart!).
        mgr.select(Capability::Decider, "pkg:example.sharded", true)
            .unwrap();
        assert_eq!(starts.load(Ordering::SeqCst), 2);
        drop(mgr);

        // Overwrite head bytes in place, restoring original mtime on Unix so only sample differs.
        #[cfg(unix)]
        let orig_times = {
            let m = fs::metadata(&shard_path).unwrap();
            (m.atime(), m.atime_nsec(), m.mtime(), m.mtime_nsec())
        };
        let mut shard_in_place = shard_v2.clone();
        shard_in_place[0] ^= 0xff;
        {
            use std::io::Write;
            let mut f = fs::OpenOptions::new()
                .write(true)
                .open(&shard_path)
                .unwrap();
            f.write_all(&shard_in_place).unwrap();
            f.sync_all().unwrap();
        }
        #[cfg(unix)]
        unsafe {
            use std::os::unix::ffi::OsStrExt;
            let cpath = std::ffi::CString::new(shard_path.as_os_str().as_bytes()).unwrap();
            let times = [
                libc::timespec {
                    tv_sec: orig_times.0 as libc::time_t,
                    tv_nsec: orig_times.1 as libc::c_long,
                },
                libc::timespec {
                    tv_sec: orig_times.2 as libc::time_t,
                    tv_nsec: orig_times.3 as libc::c_long,
                },
            ];
            let _ = libc::utimensat(libc::AT_FDCWD, cpath.as_ptr(), times.as_ptr(), 0);
        }

        // Restart with saved stale choice: MUST NOT launch, MUST fall back to legacy!
        let starts_before_restart = starts.load(Ordering::SeqCst);
        let mgr2 = EngineManager::open_with_launcher_and_limits(
            tmp.path(),
            BTreeSet::new(),
            launcher.clone(),
            tiny_limits,
        )
        .unwrap();
        assert_eq!(starts.load(Ordering::SeqCst), starts_before_restart);
        assert!(!mgr2.active(Capability::Decider));
        assert_eq!(mgr2.current(Capability::Decider), "legacy");
        assert_eq!(mgr2.state(Capability::Decider), "fallback");

        // Phone select MUST ALSO refuse and MUST NOT launch!
        assert!(mgr2
            .select(Capability::Decider, "pkg:example.sharded", false)
            .is_err());
        assert_eq!(starts.load(Ordering::SeqCst), starts_before_restart);
    }

    #[test]
    fn remote_cannot_grant_trust_and_asset_tamper_revokes_trust() {
        let tmp = TempDir::new().unwrap();
        let pkg = write_external_pkg(
            tmp.path(),
            "echo",
            "example.echo",
            "Example Echo",
            "decider",
            b"#!/bin/sh\nexit 0\n",
            &[("assets/prompt.txt", b"v1")],
            json!({"temp": 0.1}),
        );

        let starts = Arc::new(AtomicUsize::new(0));
        let starts_c = starts.clone();
        let launcher = FnLauncher::new(move |_exe, _cap, defaults| {
            starts_c.fetch_add(1, Ordering::SeqCst);
            let defaults_clone = defaults.clone();
            Ok(FnSession::new(move |data, _timeout, _cancel, _chunk| {
                Ok(json!({ "echo": data, "defaults": defaults_clone }))
            }))
        });

        let mgr = open_test_mgr(tmp.path(), launcher);

        // Remote options omit unapproved external engines; local options include them.
        assert_eq!(mgr.options(Capability::Decider, false).len(), 1);
        assert_eq!(mgr.options(Capability::Decider, true).len(), 2);

        // Remote select must refuse without granting trust or launching.
        let err = mgr
            .select(Capability::Decider, "pkg:example.echo", false)
            .unwrap_err();
        assert_eq!(err.to_string(), "engine requires local approval on Mac");
        assert_eq!(starts.load(Ordering::SeqCst), 0);
        assert!(!mgr.active(Capability::Decider));
        assert_eq!(mgr.current(Capability::Decider), "legacy");

        // Local select grants trust for exact content hash and activates.
        mgr.select(Capability::Decider, "pkg:example.echo", true)
            .unwrap();
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        assert!(mgr.active(Capability::Decider));
        assert_eq!(mgr.current(Capability::Decider), "pkg:example.echo");
        assert_eq!(mgr.state(Capability::Decider), "ready");
        assert_eq!(mgr.options(Capability::Decider, false).len(), 2);

        // Remote can switch back to legacy and back to the approved package.
        mgr.select(Capability::Decider, "legacy", false).unwrap();
        assert!(!mgr.active(Capability::Decider));
        mgr.select(Capability::Decider, "pkg:example.echo", false)
            .unwrap();
        assert!(mgr.active(Capability::Decider));
        assert_eq!(starts.load(Ordering::SeqCst), 2);

        // Tamper with an asset file while active -> refresh deactivates and falls back!
        fs::write(pkg.join("assets/prompt.txt"), b"v2-tampered").unwrap();
        mgr.refresh().unwrap();
        assert!(!mgr.active(Capability::Decider));
        assert_eq!(mgr.current(Capability::Decider), "legacy");
        assert_eq!(mgr.state(Capability::Decider), "fallback");
        assert_eq!(mgr.options(Capability::Decider, false).len(), 1);

        // Remote select after rescan must STILL refuse (no automatic trust on rescan).
        assert!(mgr
            .select(Capability::Decider, "pkg:example.echo", false)
            .is_err());
        assert_eq!(starts.load(Ordering::SeqCst), 2);

        // Fresh local selection approves the new content hash.
        mgr.select(Capability::Decider, "pkg:example.echo", true)
            .unwrap();
        assert!(mgr.active(Capability::Decider));
        assert_eq!(mgr.options(Capability::Decider, false).len(), 2);
    }

    #[test]
    fn stock_speaker_is_bound_to_the_running_package_and_survives_restart() {
        let tmp = TempDir::new().unwrap();
        let meta = br#"{"model":"fixture.wave.v1","version":"1.0.0","kind":"local","speakers":["Low","High"],"cloning":false}"#;
        let pkg = write_external_pkg(tmp.path(), "wave", "fixture.wave", "Wave", "speech",
            b"#!/bin/sh\n", &[("voice.json", meta)], json!({}));
        let mgr = open_test_mgr(tmp.path(), echo_launcher());
        let cap = Capability::Speech;
        let option = "pkg:fixture.wave";
        let pin = mgr.catalog().get("fixture.wave").unwrap().content_hash.clone();
        assert!(mgr.choose_stock_speaker(option, &pin, "High").is_err());
        mgr.select(cap, option, true).unwrap();
        assert!(mgr.choose_stock_speaker(option, "stale", "Low").is_err());
        assert!(mgr.choose_stock_speaker(option, &pin, "Other").is_err());
        mgr.choose_stock_speaker(option, &pin, "High").unwrap();
        drop(mgr);
        let mgr = open_test_mgr(tmp.path(), echo_launcher());
        let send = |voice: Value| mgr.request(cap, json!({"voice":voice}), Duration::from_secs(1),
            &|| false, &mut |_| Ok(())).unwrap()["echo"]["voice"].clone();
        assert_eq!(send(json!({})), json!({"preset":"High"}));
        assert_eq!(send(json!({"preset":"Low"})), json!({"preset":"Low"}));
        assert_eq!(send(json!({"id":"one"})), json!({"id":"one"}));
        fs::write(pkg.join("voice.json"), b"{}").unwrap();
        assert!(mgr.choose_stock_speaker(option, &pin, "Low").is_err());
        assert!(mgr.stock_speaker(option, "stale").is_none());
    }

    #[test]
    fn executable_tamper_detected_on_restart_falls_back_to_legacy() {
        let tmp = TempDir::new().unwrap();
        let pkg = write_external_pkg(
            tmp.path(),
            "echo",
            "example.echo",
            "Example Echo",
            "decider",
            b"#!/bin/sh\n#v1\n",
            &[],
            json!({}),
        );

        let mgr = open_test_mgr(tmp.path(), echo_launcher());
        mgr.select(Capability::Decider, "pkg:example.echo", true)
            .unwrap();
        assert!(mgr.active(Capability::Decider));
        drop(mgr);

        // Normal restart restores approved engine.
        let mgr2 = open_test_mgr(tmp.path(), echo_launcher());
        assert!(mgr2.active(Capability::Decider));
        assert_eq!(mgr2.current(Capability::Decider), "pkg:example.echo");
        assert_eq!(mgr2.state(Capability::Decider), "ready");
        drop(mgr2);

        // Tamper with executable before next restart.
        fs::write(pkg.join("bin/engine"), b"#!/bin/sh\n#tampered\n").unwrap();
        let starts = Arc::new(AtomicUsize::new(0));
        let starts_c = starts.clone();
        let counting = FnLauncher::new(move |_exe, _cap, _defaults| {
            starts_c.fetch_add(1, Ordering::SeqCst);
            Ok(FnSession::new(|d, _, _, _| Ok(d)))
        });

        let mgr3 = open_test_mgr(tmp.path(), counting);
        assert_eq!(starts.load(Ordering::SeqCst), 0);
        assert!(!mgr3.active(Capability::Decider));
        assert_eq!(mgr3.current(Capability::Decider), "legacy");
        assert_eq!(mgr3.state(Capability::Decider), "fallback");
    }

    #[test]
    fn transactional_switch_keeps_last_good_on_candidate_failure_and_rejects_stale_reply() {
        let tmp = TempDir::new().unwrap();
        write_external_pkg(
            tmp.path(),
            "good",
            "pkg.good",
            "Good",
            "decider",
            b"#!/bin/sh\n#good\n",
            &[],
            json!({}),
        );
        write_external_pkg(
            tmp.path(),
            "bad",
            "pkg.bad",
            "Bad",
            "decider",
            b"#!/bin/sh\n#bad\n",
            &[],
            json!({}),
        );
        write_external_pkg(
            tmp.path(),
            "next",
            "pkg.next",
            "Next",
            "decider",
            b"#!/bin/sh\n#next\n",
            &[],
            json!({}),
        );

        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let entered_tx = Arc::new(Mutex::new(Some(entered_tx)));
        let release_rx = Arc::new(Mutex::new(release_rx));
        let good_drops = Arc::new(AtomicUsize::new(0));
        let good_drops_c = good_drops.clone();

        let launcher = FnLauncher::new(move |exe, _cap, _defaults| {
            let s = exe.to_string_lossy();
            if s.contains("/bad/") {
                bail!("handshake rejected");
            }
            if s.contains("/good/") {
                let etx = entered_tx.clone();
                let rrx = release_rx.clone();
                return Ok(FnSession::with_drop_counter(
                    good_drops_c.clone(),
                    move |data, _, _cancel, _| {
                        if data.get("hold").and_then(Value::as_bool) == Some(true) {
                            if let Some(tx) = etx.lock().unwrap().take() {
                                let _ = tx.send(());
                            }
                            let _ = rrx.lock().unwrap().recv();
                        }
                        Ok(json!({ "from": "good" }))
                    },
                ));
            }
            Ok(FnSession::new(|_, _, _, _| Ok(json!({ "from": "next" }))))
        });

        let mgr = Arc::new(open_test_mgr(tmp.path(), launcher));

        mgr.select(Capability::Decider, "pkg:pkg.good", true)
            .unwrap();
        assert_eq!(mgr.current(Capability::Decider), "pkg:pkg.good");

        // Switching to failing candidate preserves `pkg.good` and does NOT grant trust to `pkg.bad`.
        assert!(mgr
            .select(Capability::Decider, "pkg:pkg.bad", true)
            .is_err());
        assert_eq!(mgr.current(Capability::Decider), "pkg:pkg.good");
        assert_eq!(mgr.state(Capability::Decider), "ready");
        assert!(!mgr.is_approved("pkg.bad"));

        // Start an in-flight request on `pkg.good`, switch to `pkg.next` mid-flight,
        // then let `pkg.good` finish returning a value: the stale reply MUST be rejected.
        let mgr_req = mgr.clone();
        let req_handle = thread::spawn(move || {
            mgr_req.request(
                Capability::Decider,
                json!({ "hold": true }),
                Duration::from_secs(5),
                &|| false,
                &mut |_| Ok(()),
            )
        });

        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        mgr.select(Capability::Decider, "pkg:pkg.next", true)
            .unwrap();
        assert_eq!(mgr.current(Capability::Decider), "pkg:pkg.next");
        release_tx.send(()).unwrap();

        let stale_res = req_handle.join().unwrap();
        assert!(stale_res.is_err());
        assert_eq!(good_drops.load(Ordering::SeqCst), 1);

        let next_res = mgr
            .request(
                Capability::Decider,
                json!({ "q": 1 }),
                Duration::from_secs(5),
                &|| false,
                &mut |_| Ok(()),
            )
            .unwrap();
        assert_eq!(next_res, json!({ "from": "next" }));
    }

    #[test]
    fn cancel_does_not_fallback_while_crash_and_invalidate_do() {
        let tmp = TempDir::new().unwrap();
        write_external_pkg(
            tmp.path(),
            "speech",
            "example.speech",
            "Speech",
            "speech",
            b"#!/bin/sh\n",
            &[],
            json!({}),
        );

        let launcher = FnLauncher::new(|_, _, _| {
            Ok(FnSession::new(|data, _, cancelled, chunk| {
                if cancelled() {
                    bail!("cancelled");
                }
                if data.get("stream_then_crash").and_then(Value::as_bool) == Some(true) {
                    chunk(json!({ "pcm_b64": "AAAA", "sample_rate": 24000 }))?;
                    bail!("process died");
                }
                if data.get("bad_response").and_then(Value::as_bool) == Some(true) {
                    return Ok(json!("not-an-object"));
                }
                Ok(json!({ "pcm_b64": "BBBB", "sample_rate": 24000 }))
            }))
        });

        let mgr = open_test_mgr(tmp.path(), launcher);
        mgr.select(Capability::Speech, "pkg:example.speech", true)
            .unwrap();

        // Cancel must NOT trigger fallback.
        let cancelled_err = mgr
            .request(
                Capability::Speech,
                json!({ "text": "hi" }),
                Duration::from_secs(5),
                &|| true,
                &mut |_| Ok(()),
            )
            .unwrap_err();
        assert!(cancelled_err.to_string().contains("cancelled"));
        assert!(mgr.active(Capability::Speech));
        assert_eq!(mgr.state(Capability::Speech), "ready");

        // Non-object response falls back cleanly.
        assert!(mgr
            .request(
                Capability::Speech,
                json!({ "bad_response": true }),
                Duration::from_secs(5),
                &|| false,
                &mut |_| Ok(()),
            )
            .is_err());
        assert!(!mgr.active(Capability::Speech));
        assert_eq!(mgr.current(Capability::Speech), "legacy");
        assert_eq!(mgr.state(Capability::Speech), "fallback");

        // Re-select and invalidate: drops active engine and falls back to legacy.
        mgr.select(Capability::Speech, "pkg:example.speech", false)
            .unwrap();
        mgr.invalidate(Capability::Speech, "bad pcm payload");
        assert!(!mgr.active(Capability::Speech));
        assert_eq!(mgr.current(Capability::Speech), "legacy");
        assert_eq!(mgr.state(Capability::Speech), "fallback");

        // Re-select and crash after streaming began: receives chunk once, reports error, falls back.
        mgr.select(Capability::Speech, "pkg:example.speech", false)
            .unwrap();
        let mut chunks = Vec::new();
        let err = mgr
            .request(
                Capability::Speech,
                json!({ "stream_then_crash": true }),
                Duration::from_secs(5),
                &|| false,
                &mut |c| {
                    chunks.push(c);
                    Ok(())
                },
            )
            .unwrap_err();
        assert_eq!(chunks.len(), 1);
        assert!(err.to_string().contains("stream began"));
        assert!(!mgr.active(Capability::Speech));
        assert_eq!(mgr.current(Capability::Speech), "legacy");
        assert_eq!(mgr.state(Capability::Speech), "fallback");
    }

    #[cfg(feature = "public")]
    #[test]
    fn public_host_rejects_tracking_even_outside_the_picker() {
        let tmp = TempDir::new().unwrap();
        let mgr = open_test_mgr(tmp.path(), echo_launcher());
        for cap in [Capability::Gesture, Capability::Gaze] {
            assert!(mgr.options(cap, true).is_empty());
            assert!(mgr.options(cap, false).is_empty());
            assert!(mgr.select(cap, LEGACY_OPTION, true).is_err());
            assert!(!mgr.active(cap));
        }
    }

    #[test]
    fn concurrent_select_and_corrupt_state_recovery() {
        let tmp = TempDir::new().unwrap();
        write_external_pkg(
            tmp.path(),
            "dec",
            "pkg.dec",
            "Dec",
            "decider",
            b"#!/bin/sh\n#dec\n",
            &[],
            json!({}),
        );
        write_external_pkg(
            tmp.path(),
            "speech",
            "pkg.speech",
            "Speech",
            "speech",
            b"#!/bin/sh\n#speech\n",
            &[],
            json!({}),
        );

        let mgr = Arc::new(open_test_mgr(tmp.path(), echo_launcher()));
        let m1 = mgr.clone();
        let m2 = mgr.clone();
        let t1 = thread::spawn(move || m1.select(Capability::Decider, "pkg:pkg.dec", true));
        let t2 = thread::spawn(move || m2.select(Capability::Speech, "pkg:pkg.speech", true));
        t1.join().unwrap().unwrap();
        t2.join().unwrap().unwrap();
        drop(mgr);

        // Restart confirms both concurrent selections and trust grants persisted atomically.
        let mgr2 = open_test_mgr(tmp.path(), echo_launcher());
        assert_eq!(mgr2.current(Capability::Decider), "pkg:pkg.dec");
        assert_eq!(mgr2.current(Capability::Speech), "pkg:pkg.speech");
        drop(mgr2);

        // Corrupt state & trust files -> safe startup fallback without executing anything.
        fs::write(tmp.path().join("engines-state.json"), b"{broken json").unwrap();
        fs::write(tmp.path().join("engines-trust.json"), b"not json").unwrap();
        let starts = Arc::new(AtomicUsize::new(0));
        let starts_c = starts.clone();
        let counting = FnLauncher::new(move |_, _, _| {
            starts_c.fetch_add(1, Ordering::SeqCst);
            Ok(FnSession::new(|d, _, _, _| Ok(d)))
        });
        let mgr3 = open_test_mgr(tmp.path(), counting);
        assert_eq!(starts.load(Ordering::SeqCst), 0);
        assert_eq!(mgr3.current(Capability::Decider), "legacy");
        assert_eq!(mgr3.current(Capability::Speech), "legacy");
    }

    #[test]
    fn builtin_profiles_defaults_merging_and_late_registration() {
        let tmp = TempDir::new().unwrap();
        write_builtin_pkg(
            tmp.path(),
            "fast",
            "builtin.fast",
            "Fast Built-in",
            "transcription",
            "apple-fast",
            json!({ "beam": 2, "nested": { "a": 1, "b": 2 } }),
        );
        fs::write(
            tmp.path().join("engines-overrides.json"),
            serde_json::to_vec(&json!({
                "builtin.fast": { "nested": { "b": 99 }, "local_only": true }
            }))
            .unwrap(),
        )
        .unwrap();

        let mgr = open_test_mgr(tmp.path(), echo_launcher());

        // Unregistered builtin is hidden and cannot be selected.
        assert_eq!(mgr.options(Capability::Transcription, true).len(), 1);
        assert!(mgr
            .select(Capability::Transcription, "pkg:builtin.fast", true)
            .is_err());

        // Register builtin: now visible on both local and remote, active() stays false.
        mgr.register_builtin(Capability::Transcription, "apple-fast");
        assert_eq!(mgr.options(Capability::Transcription, false).len(), 2);
        mgr.select(Capability::Transcription, "pkg:builtin.fast", false)
            .unwrap();
        assert!(!mgr.active(Capability::Transcription));
        assert_eq!(mgr.current(Capability::Transcription), "pkg:builtin.fast");
        assert_eq!(mgr.state(Capability::Transcription), "ready");

        let (provider, defaults) = mgr.builtin(Capability::Transcription).unwrap();
        assert_eq!(provider, "apple-fast");
        assert_eq!(
            defaults,
            json!({ "beam": 2, "nested": { "a": 1, "b": 99 }, "local_only": true })
        );
        drop(mgr);

        // Restart BEFORE registering builtin -> falls back temporarily, then auto-restores when registered!
        let mgr2 = open_test_mgr(tmp.path(), echo_launcher());
        assert_eq!(mgr2.current(Capability::Transcription), "legacy");
        assert_eq!(mgr2.state(Capability::Transcription), "fallback");

        mgr2.register_builtin(Capability::Transcription, "apple-fast");
        assert_eq!(mgr2.current(Capability::Transcription), "pkg:builtin.fast");
        assert_eq!(mgr2.state(Capability::Transcription), "ready");
        assert!(!mgr2.active(Capability::Transcription));
        assert!(mgr2.builtin(Capability::Transcription).is_some());
    }

    #[cfg(unix)]
    fn restore_atime_mtime(path: &Path, before: &fs::Metadata) {
        use std::os::unix::ffi::OsStrExt;
        let cpath = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        let times = [
            libc::timespec {
                tv_sec: before.atime() as libc::time_t,
                tv_nsec: before.atime_nsec() as libc::c_long,
            },
            libc::timespec {
                tv_sec: before.mtime() as libc::time_t,
                tv_nsec: before.mtime_nsec() as libc::c_long,
            },
        ];
        let rc = unsafe { libc::utimensat(libc::AT_FDCWD, cpath.as_ptr(), times.as_ptr(), 0) };
        assert_eq!(rc, 0, "utimensat failed");
    }

    fn counting_launcher(starts: Arc<AtomicUsize>) -> Arc<FnLauncher> {
        FnLauncher::new(move |_, _, _| {
            starts.fetch_add(1, Ordering::SeqCst);
            Ok(FnSession::new(|d, _, _, _| Ok(d)))
        })
    }

    /// A write that lands outside every sampled window, with size, inode, atime and mtime
    /// put back, leaves the O(1) samples identical. The pin must still refuse it because the
    /// kernel-owned ctime (nanoseconds) moved. Proves the large-shard pin does not rely on
    /// sampling alone. Tiny fixture, no weights.
    #[cfg(unix)]
    #[test]
    fn unsampled_interior_shard_write_with_restored_mtime_is_refused_by_ctime_pin() {
        let tmp = TempDir::new().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let engines_dir = root.join("engines");
        let tiny_limits = ScanLimits {
            full_hash_asset_threshold: 64,
            large_asset_sample_bytes: 16,
            max_asset_bytes: 4096,
            max_total_package_bytes: 8192,
            ..ScanLimits::default()
        };
        // 256-byte shard: sampled windows are [0,16), [120,136) and [240,256).
        let shard: Vec<u8> = (0..256u32).map(|i| i as u8).collect();
        let interior = 60usize;
        assert!(interior >= 16 && interior < 120);
        let pkg = write_external_pkg(
            &root,
            "sharded",
            "example.sharded",
            "Sharded Model",
            "decider",
            b"#!/bin/sh\n#v1\n",
            &[("weights/shard-0001.bin", &shard)],
            json!({}),
        );
        let shard_path = pkg.join("weights/shard-0001.bin");

        let starts = Arc::new(AtomicUsize::new(0));
        let launcher = counting_launcher(starts.clone());
        let mgr = EngineManager::open_with_launcher_and_limits(
            &root,
            BTreeSet::new(),
            launcher.clone(),
            tiny_limits,
        )
        .unwrap();
        mgr.select(Capability::Decider, "pkg:example.sharded", true)
            .unwrap();
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        let pinned = read_rw(&mgr.inner)
            .trust
            .approved
            .get("example.sharded")
            .cloned()
            .unwrap();
        assert_eq!(pinned.large_asset_samples.len(), 1);

        let before = fs::metadata(&shard_path).unwrap();
        thread::sleep(Duration::from_millis(20));
        {
            use std::io::{Seek, SeekFrom, Write};
            let mut f = fs::OpenOptions::new().write(true).open(&shard_path).unwrap();
            f.seek(SeekFrom::Start(interior as u64)).unwrap();
            f.write_all(&[shard[interior] ^ 0xff]).unwrap();
            f.sync_all().unwrap();
        }
        restore_atime_mtime(&shard_path, &before);
        let after = fs::metadata(&shard_path).unwrap();
        assert_eq!(after.len(), before.len());
        assert_eq!(after.ino(), before.ino());
        assert_eq!(
            (after.mtime(), after.mtime_nsec()),
            (before.mtime(), before.mtime_nsec())
        );
        assert_ne!(
            (after.ctime(), after.ctime_nsec()),
            (before.ctime(), before.ctime_nsec())
        );
        assert_ne!(fs::read(&shard_path).unwrap(), shard);

        // Samples alone cannot see the write...
        let rescanned = scan_catalog_with_limits(&engines_dir, tiny_limits);
        let fresh = rescanned.get("example.sharded").unwrap();
        let samples = compute_large_asset_samples(&engines_dir, fresh, tiny_limits).unwrap();
        assert_eq!(samples, pinned.large_asset_samples);
        // ...the ctime-bound content pin does.
        assert_ne!(fresh.content_hash, pinned.content_hash);

        // Live engine: refresh drops it to legacy without a new launch or new trust.
        mgr.refresh().unwrap();
        assert!(!mgr.active(Capability::Decider));
        assert_eq!(mgr.current(Capability::Decider), "legacy");
        assert_eq!(mgr.state(Capability::Decider), "fallback");
        assert_eq!(mgr.options(Capability::Decider, false).len(), 1);
        let err = mgr
            .select(Capability::Decider, "pkg:example.sharded", false)
            .unwrap_err();
        assert_eq!(err.to_string(), "engine requires local approval on Mac");
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        drop(mgr);

        // Restart with the saved choice: nothing runs, legacy serves.
        let mgr2 = EngineManager::open_with_launcher_and_limits(
            &root,
            BTreeSet::new(),
            launcher,
            tiny_limits,
        )
        .unwrap();
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        assert!(!mgr2.active(Capability::Decider));
        assert_eq!(mgr2.current(Capability::Decider), "legacy");
        assert_eq!(mgr2.state(Capability::Decider), "fallback");
    }

    /// An approved package whose executable is later replaced by a symlink (even to
    /// identical bytes) never runs again, from the phone, the Mac or a restart.
    #[cfg(unix)]
    #[test]
    fn executable_replaced_by_symlink_after_approval_fails_closed() {
        let tmp = TempDir::new().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let body: &[u8] = b"#!/bin/sh\n#same\n";
        let pkg = write_external_pkg(
            &root,
            "echo",
            "example.echo",
            "Example Echo",
            "decider",
            body,
            &[],
            json!({}),
        );
        let starts = Arc::new(AtomicUsize::new(0));
        let mgr = open_test_mgr(&root, counting_launcher(starts.clone()));
        mgr.select(Capability::Decider, "pkg:example.echo", true)
            .unwrap();
        mgr.select(Capability::Decider, "legacy", false).unwrap();
        assert_eq!(starts.load(Ordering::SeqCst), 1);

        let outside = root.join("outside-engine");
        fs::write(&outside, body).unwrap();
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_file(pkg.join("bin/engine")).unwrap();
        symlink(&outside, pkg.join("bin/engine")).unwrap();

        assert_eq!(
            mgr.select(Capability::Decider, "pkg:example.echo", false)
                .unwrap_err()
                .to_string(),
            "engine package changed; re-approve on Mac"
        );
        assert!(mgr
            .select(Capability::Decider, "pkg:example.echo", true)
            .is_err());
        mgr.refresh().unwrap();
        assert!(mgr.catalog().get("example.echo").is_none());
        assert_eq!(mgr.options(Capability::Decider, true).len(), 1);
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        assert_eq!(mgr.current(Capability::Decider), "legacy");

        // Saved choice pointing at it after restart: nothing runs.
        mgr.select(Capability::Decider, "legacy", true).unwrap();
        drop(mgr);
        let mut state = PersistedState::load(&root);
        state.set_selection(Capability::Decider, "pkg:example.echo".to_string());
        state.save(&root).unwrap();
        let mgr2 = open_test_mgr(&root, counting_launcher(starts.clone()));
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        assert!(!mgr2.active(Capability::Decider));
        assert_eq!(mgr2.state(Capability::Decider), "fallback");
    }

    /// The executable changes between validation and the handshake: the new process is
    /// dropped, nothing is pinned, and the previous engine keeps serving.
    #[test]
    fn package_changed_while_starting_is_not_published_or_pinned() {
        let tmp = TempDir::new().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        write_external_pkg(
            &root,
            "good",
            "pkg.good",
            "Good",
            "decider",
            b"#!/bin/sh\n#good\n",
            &[],
            json!({}),
        );
        let racy = write_external_pkg(
            &root,
            "racy",
            "pkg.racy",
            "Racy",
            "decider",
            b"#!/bin/sh\n#racy-v1\n",
            &[],
            json!({}),
        );
        let racy_exe = racy.join("bin/engine");
        let racy_drops = Arc::new(AtomicUsize::new(0));
        let racy_drops_c = racy_drops.clone();
        let launcher = FnLauncher::new(move |exe, _, _| {
            if exe.to_string_lossy().contains("/racy/") {
                fs::write(&racy_exe, b"#!/bin/sh\n#racy-v2-swapped\n").unwrap();
                return Ok(FnSession::with_drop_counter(racy_drops_c.clone(), |d, _, _, _| {
                    Ok(d)
                }));
            }
            Ok(FnSession::new(|_, _, _, _| Ok(json!({ "from": "good" }))))
        });
        let mgr = open_test_mgr(&root, launcher);
        mgr.select(Capability::Decider, "pkg:pkg.good", true)
            .unwrap();

        let err = mgr
            .select(Capability::Decider, "pkg:pkg.racy", true)
            .unwrap_err();
        assert!(err.to_string().contains("changed"));
        assert_eq!(racy_drops.load(Ordering::SeqCst), 1);
        assert!(!mgr.is_approved("pkg.racy"));
        assert_eq!(mgr.current(Capability::Decider), "pkg:pkg.good");
        assert_eq!(mgr.state(Capability::Decider), "ready");
        let still_good = mgr
            .request(
                Capability::Decider,
                json!({}),
                Duration::from_secs(5),
                &|| false,
                &mut |_| Ok(()),
            )
            .unwrap();
        assert_eq!(still_good, json!({ "from": "good" }));
        let trust = TrustStore::load(&root);
        assert!(!trust.approved.contains_key("pkg.racy"));
    }

    /// Synthetic `/bin/sh` engine: drops `marker` when it runs, then completes the
    /// v1 handshake and idles. Proves which bytes actually executed.
    #[cfg(unix)]
    fn marker_engine(marker: &Path) -> Vec<u8> {
        format!(
            "#!/bin/sh\n: > '{}'\nIFS= read -r hello\nprintf '%s\\n' '{{\"v\":1,\"id\":\"hello-1\",\"type\":\"ready\",\"data\":{{\"capability\":\"decider\"}}}}'\nwhile IFS= read -r line; do :; done\n",
            marker.display()
        )
        .into_bytes()
    }

    /// Real transport launcher that, when armed, overwrites the package executable
    /// after staging and immediately before `exec`: the worst-case swap window.
    #[cfg(unix)]
    struct SwapBeforeExec {
        armed: AtomicBool,
        package_exe: PathBuf,
        replacement: Vec<u8>,
        starts: AtomicUsize,
    }

    #[cfg(unix)]
    impl SessionLauncher for SwapBeforeExec {
        fn start(
            &self,
            target: &StagedExecutable,
            cap: Capability,
            defaults: &Value,
        ) -> Result<Box<dyn EngineSession>> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            if self.armed.swap(false, Ordering::SeqCst) {
                fs::write(&self.package_exe, &self.replacement).unwrap();
            }
            TransportLauncher.start(target, cap, defaults)
        }
    }

    /// The package executable is replaced between validation and exec. For a local
    /// approval, an already-approved remote selection and a saved selection at
    /// startup, only the verified bytes ever run; the replacement never executes,
    /// and the changed package is neither published nor pinned.
    #[cfg(unix)]
    #[test]
    fn swap_before_exec_never_runs_the_replacement() {
        let tmp = TempDir::new().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let verified_ran = root.join("verified-ran");
        let swapped_ran = root.join("swapped-ran");
        let verified = marker_engine(&verified_ran);
        let swapped = marker_engine(&swapped_ran);
        let pkg = write_external_pkg(
            &root,
            "swap",
            "pkg.swap",
            "Swap",
            "decider",
            &verified,
            &[("data/notes.txt", b"package-relative data")],
            json!({}),
        );
        let exe = pkg.join("bin/engine");
        let launcher = Arc::new(SwapBeforeExec {
            armed: AtomicBool::new(false),
            package_exe: exe.clone(),
            replacement: swapped.clone(),
            starts: AtomicUsize::new(0),
        });
        let mgr = open_test_mgr(&root, launcher.clone());

        // 1. Local approval with a swap before exec: the verified copy runs once,
        //    the post-start check sees the changed package, nothing is pinned.
        launcher.armed.store(true, Ordering::SeqCst);
        let err = mgr
            .select(Capability::Decider, "pkg:pkg.swap", true)
            .unwrap_err();
        assert!(err.to_string().contains("changed"), "{err}");
        assert!(verified_ran.exists(), "the verified copy is what ran");
        assert!(!swapped_ran.exists(), "the replacement must never run");
        assert!(!mgr.is_approved("pkg.swap"));
        assert!(!TrustStore::load(&root).approved.contains_key("pkg.swap"));
        assert_eq!(mgr.current(Capability::Decider), "legacy");

        // 2. Restore the verified bytes and approve for real; the launch copy is cleaned up.
        fs::write(&exe, &verified).unwrap();
        mgr.refresh().unwrap();
        fs::remove_file(&verified_ran).unwrap();
        mgr.select(Capability::Decider, "pkg:pkg.swap", true).unwrap();
        assert!(verified_ran.exists());
        assert!(mgr.active(Capability::Decider));
        mgr.select(Capability::Decider, "legacy", true).unwrap();
        let leftovers: Vec<_> = fs::read_dir(root.join(crate::stage::RUN_DIR))
            .unwrap()
            .collect();
        assert!(leftovers.is_empty(), "stopping a session removes its copy");

        // 3. Already-approved remote selection with a swap before exec.
        fs::remove_file(&verified_ran).unwrap();
        launcher.armed.store(true, Ordering::SeqCst);
        assert_eq!(
            mgr.select(Capability::Decider, "pkg:pkg.swap", false)
                .unwrap_err()
                .to_string(),
            "engine package changed; re-approve on Mac"
        );
        assert!(verified_ran.exists());
        assert!(!swapped_ran.exists());
        assert!(!mgr.active(Capability::Decider));

        // 4. Saved selection at startup with a swap before exec: fallback, replacement never runs.
        fs::write(&exe, &verified).unwrap();
        drop(mgr);
        let mut state = PersistedState::load(&root);
        state.set_selection(Capability::Decider, "pkg:pkg.swap".to_string());
        state.save(&root).unwrap();
        fs::remove_file(&verified_ran).unwrap();
        launcher.armed.store(true, Ordering::SeqCst);
        let mgr2 = open_test_mgr(&root, launcher.clone());
        assert!(verified_ran.exists());
        assert!(!swapped_ran.exists());
        assert!(!mgr2.active(Capability::Decider));
        assert_eq!(mgr2.state(Capability::Decider), "fallback");
        assert_eq!(launcher.starts.load(Ordering::SeqCst), 4);
    }

    /// The picker showed content A. The package is rewritten to B under the same id
    /// and rescanned. A checked selection of A neither launches nor trusts B, and
    /// a custom engine without approval needs an existing pin for exactly its content.
    #[test]
    fn select_checked_runs_and_trusts_only_the_shown_content() {
        let tmp = TempDir::new().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let pkg = write_external_pkg(
            &root,
            "pinned",
            "pkg.pinned",
            "Pinned",
            "decider",
            b"#!/bin/sh\n#content-a\n",
            &[],
            json!({}),
        );
        write_builtin_pkg(&root, "profile", "pkg.profile", "Profile", "decider", "v9", json!({}));
        let starts = Arc::new(AtomicUsize::new(0));
        let mut builtins = BTreeSet::new();
        builtins.insert((Capability::Decider, "v9".to_string()));
        let mgr = EngineManager::open_with_launcher_and_limits(
            &root,
            builtins,
            counting_launcher(starts.clone()),
            ScanLimits::default(),
        )
        .unwrap();
        let shown_a = mgr.catalog().get("pkg.pinned").unwrap().content_hash.clone();

        // Approval needs the shown version; no trust without it.
        assert!(mgr
            .select_checked(Capability::Decider, "pkg:pkg.pinned", true, None)
            .is_err());
        // Without approval, a custom engine needs an existing pin.
        assert!(mgr
            .select_checked(Capability::Decider, "pkg:pkg.pinned", false, Some(&shown_a))
            .unwrap_err()
            .to_string()
            .contains("not approved"));
        assert_eq!(starts.load(Ordering::SeqCst), 0);

        // Rewritten to B on disk, not yet rescanned: revalidation refuses A's approval.
        fs::write(pkg.join("bin/engine"), b"#!/bin/sh\n#content-b\n").unwrap();
        assert!(mgr
            .select_checked(Capability::Decider, "pkg:pkg.pinned", true, Some(&shown_a))
            .is_err());
        // Rescanned to B under the same id: the shown hash A no longer matches.
        mgr.refresh().unwrap();
        let shown_b = mgr.catalog().get("pkg.pinned").unwrap().content_hash.clone();
        assert_ne!(shown_a, shown_b);
        let err = mgr
            .select_checked(Capability::Decider, "pkg:pkg.pinned", true, Some(&shown_a))
            .unwrap_err();
        assert!(err.to_string().contains("changed since it was shown"), "{err}");
        assert_eq!(starts.load(Ordering::SeqCst), 0, "B must not launch");
        assert!(!mgr.is_approved("pkg.pinned"));
        assert!(!TrustStore::load(&root).approved.contains_key("pkg.pinned"));
        assert_eq!(mgr.current(Capability::Decider), "legacy");

        // Approving the version now shown (B) works and pins exactly B.
        mgr.select_checked(Capability::Decider, "pkg:pkg.pinned", true, Some(&shown_b))
            .unwrap();
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        let pinned = TrustStore::load(&root);
        assert_eq!(pinned.approved["pkg.pinned"].content_hash, shown_b);

        // Legacy always works; re-selecting B without approval uses the existing pin
        // and does not rewrite it.
        mgr.select_checked(Capability::Decider, "legacy", false, None).unwrap();
        mgr.select_checked(Capability::Decider, "pkg:pkg.pinned", false, Some(&shown_b))
            .unwrap();
        assert_eq!(starts.load(Ordering::SeqCst), 2);
        assert_eq!(TrustStore::load(&root), pinned);

        // Built-in profiles need no trust; a stale shown hash is still refused.
        let profile_hash = mgr.catalog().get("pkg.profile").unwrap().content_hash.clone();
        assert!(mgr
            .select_checked(Capability::Decider, "pkg:pkg.profile", false, Some(&shown_a))
            .is_err());
        mgr.select_checked(Capability::Decider, "pkg:pkg.profile", false, Some(&profile_hash))
            .unwrap();
        assert_eq!(mgr.builtin(Capability::Decider).map(|(p, _)| p), Some("v9".to_string()));
        mgr.select_checked(Capability::Decider, "pkg:pkg.profile", true, None)
            .unwrap();
        assert_eq!(mgr.current(Capability::Decider), "pkg:pkg.profile");
        assert_eq!(starts.load(Ordering::SeqCst), 2);
    }
}
