//! The Decider section's state (`ui::DeciderStatus`) and the decider hot-swap on the live loop (`decider_swap` is the
//! owner-thread half). A precision change (the menu, Setup, the settings file or the `settings` tool) or a version
//! change (`decider_model`, v8, v7, v6 or v5: the settings file or the `settings` tool) comes through `apply_menu_settings`;
//! this starts the swap and answers its outcome.
use super::*;
use decide::precision::{self, Pick, Precision};

/// What the decider is doing, as the menu shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Phase {
    /// Not loaded (Listening off, or before the first decision).
    #[default]
    Off,
    Loading,
    Ready,
    /// A load failed and nothing runs (it retries by itself).
    Failed(String),
}

impl Pipeline {
    /// The decider in settings: its version (`decider_model`) in its precision (`decider_precision`).
    pub(crate) fn decider_pick(&self) -> Pick {
        Pick::new(self.settings.decider_model, self.settings.decider_precision)
    }
    fn set_decider_pick(&mut self, p: Pick) {
        self.settings.decider_model = p.model;
        self.settings.decider_precision = p.precision;
    }

    /// The menu's and Setup's picture of the decider.
    pub(crate) fn decider_status(&self) -> ui::DeciderStatus {
        if !crate::edition::PUBLIC {
            return self.decider_versions_status();
        }
        let models = self.models.join("decide");
        let pick = Pick::new(decide::precision::DeciderModel::V13, Precision::Int8);
        let present = precision::present(&models, pick);
        let running = self.send_worker.as_ref().and_then(|w| w.choice.running()).map(|p| p.model.key().to_string());
        let state = match &self.decider_phase {
            Phase::Off => ui::DeciderState::Off,
            Phase::Loading => ui::DeciderState::Loading,
            Phase::Ready => ui::DeciderState::Ready,
            Phase::Failed(why) => ui::DeciderState::Failed(why.clone()),
        };
        let mut status = ui::DeciderStatus {
            version: decide::precision::DeciderModel::V13.label().into(),
            options: vec![ui::DeciderOption {
                key: "v13".into(),
                label: pick.label(),
                disk_bytes: pick.disk_bytes(),
                memory_bytes: pick.memory_bytes(),
                present,
            }],
            chosen: "v13".into(),
            running,
            fallback: None,
            reason: self.decider_reason.clone(),
            state,
            downloadable: true,
        };
        apply_engine_status(
            &mut status,
            external_active(),
            external_label().as_deref(),
            heimdall_engines::state(heimdall_engines::Capability::Decider),
            builtin_override(Precision::Int8),
        );
        status
    }

    // [night1208-ui] Decider version picker (bug note 2026-12-07T14-57-40). Toby, 7 Dec 14:56: "right now we have the
    // mmBERTs in 4-bit, 8-bit and 16-bit... That will be for the night pass." V9 runs its one 16-bit folder whatever
    // the precision setting says, so the menu's rows are the versions, V9 mmBERT and its rollback V8 (4-bit, the only
    // V8 that ships), each with its own memory; a version only the settings file names (V7, V6, V5) gets a row of its
    // own while it is chosen. A row's key is the version's settings name; `SetDeciderPrecision` takes it
    // (`version_pick`), so the menu's Confirm and Setup's choice need nothing new.
    pub(crate) fn decider_versions_status(&self) -> ui::DeciderStatus {
        let models = self.models.join("decide");
        let chosen = self.decider_pick();
        let running = self.send_worker.as_ref().and_then(|w| w.choice.running());
        let key = |p: Pick| p.model.key().to_string();
        let state = match (&self.decider_swapping, &self.decider_phase) {
            (Some((_, to)), _) => ui::DeciderState::Swapping { to: key(*to) },
            (None, Phase::Off) => ui::DeciderState::Off,
            (None, Phase::Loading) => ui::DeciderState::Loading,
            (None, Phase::Ready) => ui::DeciderState::Ready,
            (None, Phase::Failed(why)) => ui::DeciderState::Failed(why.clone()),
        };
        let resolved = precision::resolve(chosen, |p| precision::present(&models, p));
        let shown = running.unwrap_or(resolved.used);
        let row = |p: Pick| ui::DeciderOption {
            key: key(p),
            label: p.label(),
            disk_bytes: p.disk_bytes(),
            memory_bytes: p.memory_bytes(),
            present: precision::present(&models, p),
        };
        // The row of the version chosen (or running) is that pick (V8 at an 8-bit setting shows what it resolves to).
        let mut picks: Vec<Pick> = versions_offered().into_iter().map(|p| if p.model == chosen.model { chosen } else if p.model == shown.model { shown } else { p }).collect();
        for extra in [chosen, shown] {
            if !picks.iter().any(|p| p.model == extra.model) { picks.push(extra); }
        }
        // A version's row shows the folder that would run for it (V8 at any precision setting runs its 4-bit).
        let options = picks.into_iter().map(|p| row(precision::resolve(p, |q| q.model == p.model && precision::present(&models, q)).used)).collect();
        let mut status = ui::DeciderStatus {
            version: precision::version_label(shown),
            options,
            chosen: key(chosen),
            running: running.map(key),
            fallback: (resolved.model_fell_back() && self.decider_swapping.is_none()).then(|| key(resolved.used)),
            reason: self.decider_reason.clone(),
            state,
            downloadable: false,
        };
        apply_engine_status(
            &mut status,
            external_active(),
            external_label().as_deref(),
            heimdall_engines::state(heimdall_engines::Capability::Decider),
            builtin_override(chosen.precision),
        );
        status
    }

    pub(crate) fn publish_decider(&self) {
        self.ui(ui::UiUpdate::Decider(self.decider_status()));
    }

    /// The decider loaded, failed to, or started loading (`resilience::decider_loaded`, `prepare_decisions`).
    pub(super) fn decider_phase(&mut self, phase: Phase) {
        if self.decider_phase == phase { return; }
        self.decider_phase = phase;
        self.publish_decider();
    }

    /// Listening off unloaded it. A swap in flight went with the owner before its new decider answered: the setting
    /// goes back to the one that ran, so an untested decider never becomes the next load's by default.
    pub(super) fn decider_unloaded(&mut self) {
        if let Some((from, to)) = self.decider_swapping.take() {
            if self.decider_pick() == to {
                self.set_decider_pick(from);
                self.save_or_note();
            }
        }
        self.decider_phase = Phase::Off;
        self.publish_decider();
    }

    /// The setting changed from `from`: the running decider swaps to it. With no owner yet the next load reads it; while
    /// a swap runs, its completion starts the next one. While an external engine or builtin package profile is active,
    /// the legacy setting is stored without loading the heavyweight native model.
    pub(super) fn decider_pick_changed(&mut self, from: Pick) {
        let to = self.decider_pick();
        self.decider_reason = None;
        if external_active() || builtin_override(to.precision).is_some() {
            if let Some(owner) = self.send_worker.as_ref() {
                owner.choice.set_chosen(to);
            }
            self.publish_decider();
            return;
        }
        if self.decider_swapping.is_some() || from == to {
            self.publish_decider();
            return;
        }
        let Some(owner) = self.send_worker.as_ref() else {
            self.publish_decider();
            return;
        };
        if owner.choice.chosen() == to {
            self.publish_decider();
            return;
        }
        // Not on this Mac yet (the public edition downloads it): what runs is already the nearest one, so nothing
        // reloads; the owner's next load reads the new choice, and the download's landing swaps it in.
        let models = self.models.join("decide");
        if !precision::present(&models, to) && owner.choice.running() == Some(precision::resolve(to, |p| precision::present(&models, p)).used) {
            owner.choice.set_chosen(to);
            self.publish_decider();
            return;
        }
        let _ = self.index.evidence.event("decider_swap", "heimdall", &[], capture::host_now_ns(),
            serde_json::json!({"from":from.precision.key(),"to":to.precision.key(),"from_model":from.model.key(),"to_model":to.model.key(),"from_folder":from.name(),"to_folder":to.name()}));
        match owner.swap(from, to, move |p, out| { p.decider_swapped(from, to, out); Ok(()) }) {
            Ok(()) => self.decider_swapping = Some((from, to)),
            Err(e) => {
                // The owner refused it (its queue is full or it stopped): the setting goes back, the menu says why.
                self.set_decider_pick(from);
                self.decider_reason = Some(format!("{} didn\u{2019}t load: {e:#}", to.label()));
                self.save_or_note();
            }
        }
        self.publish_decider();
    }

    /// Runtime `engine.decider` selection changed (`external`, `builtin v8/v9`, or `legacy`): reconcile the live
    /// owner thread without restarting Heimdall (drops heavyweight native model immediately when external is active).
    #[allow(dead_code)]
    pub(crate) fn decider_engine_changed(&mut self) {
        self.decider_reason = None;
        if let Some(owner) = self.send_worker.as_ref() {
            let _ = owner.sync_engine(|p| {
                p.publish_decider();
                Ok(())
            });
        }
        self.publish_decider();
    }

    /// The chosen precision finished downloading while another one runs in its place: it swaps in, as a pick does.
    pub(super) fn decider_download_landed(&mut self) {
        let to = self.decider_pick();
        if external_active() || builtin_override(to.precision).is_some() {
            self.publish_decider();
            return;
        }
        let running = self.send_worker.as_ref().and_then(|w| w.choice.running());
        let Some(from) = running.filter(|r| *r != to && self.decider_swapping.is_none()) else {
            self.publish_decider();
            return;
        };
        let Some(owner) = self.send_worker.as_ref() else { return };
        let _ = self.index.evidence.event("decider_swap", "heimdall", &[], capture::host_now_ns(),
            serde_json::json!({"from":from.precision.key(),"to":to.precision.key(),"from_model":from.model.key(),"to_model":to.model.key(),"from_folder":from.name(),"to_folder":to.name(),"reason":"downloaded"}));
        if owner.swap(from, to, move |p, out| { p.decider_swapped(from, to, out); Ok(()) }).is_ok() {
            self.decider_swapping = Some((from, to));
        }
        self.publish_decider();
    }

    /// The owner's answer to a swap (`decider_swap::Outcome`).
    pub(super) fn decider_swapped(&mut self, from: Pick, to: Pick, out: decider_swap::Outcome) {
        self.decider_swapping = None;
        let _ = self.index.evidence.event("decider_swapped", "heimdall", &[], capture::host_now_ns(), match &out {
            decider_swap::Outcome::Swapped { used } => serde_json::json!({"to":to.precision.key(),"to_model":to.model.key(),"used":used.precision.key(),"used_folder":used.name(),"outcome":"swapped"}),
            decider_swap::Outcome::RolledBack { reason, used } => serde_json::json!({"to":to.precision.key(),"to_model":to.model.key(),"back_to":used.precision.key(),"back_to_folder":used.name(),"outcome":"rolled_back","reason":reason}),
            decider_swap::Outcome::Failed { reason } => serde_json::json!({"to":to.precision.key(),"to_model":to.model.key(),"outcome":"failed","reason":reason}),
        });
        match out {
            decider_swap::Outcome::Swapped { used } => {
                self.decider_reason = None;
                self.decider_phase = Phase::Ready;
                self.decider_loaded(Ok(()));
                // Another pick arrived while this one ran (a settings-file edit): it goes next.
                if self.decider_pick() != to {
                    self.decider_pick_changed(to);
                    return;
                }
                // The chosen one was missing and a fallback loaded, but it finished downloading meanwhile (its landing
                // found this swap in flight): it swaps in now.
                if swap_again(used, to, |p| precision::present(&self.models.join("decide"), p)) {
                    self.decider_download_landed();
                    return;
                }
            }
            decider_swap::Outcome::RolledBack { reason, .. } => {
                self.roll_back_precision(from, to);
                self.decider_reason = Some(reason);
                self.decider_phase = Phase::Ready;
                self.decider_loaded(Ok(()));
                if self.decider_pick() != from {
                    // A newer pick arrived meanwhile (the file, the settings tool): it goes next.
                    self.decider_pick_changed(from);
                    return;
                }
            }
            decider_swap::Outcome::Failed { reason } => {
                self.roll_back_precision(from, to);
                self.decider_reason = Some(reason.clone());
                // Nothing runs: commands are paused as for any failed load, and the owner loads `from` on its next request.
                self.decider_loaded(Err((reason, 1, 0)));
            }
        }
        self.publish_decider();
    }

    /// The setting back to `from` after a failed swap to `to`, unless a newer pick replaced `to` meanwhile.
    fn roll_back_precision(&mut self, from: Pick, to: Pick) {
        if self.decider_pick() == to {
            self.set_decider_pick(from);
            self.save_or_note();
        }
    }
}

/// Whether an external decider package is currently active in `heimdall-engines`.
fn external_active() -> bool {
    heimdall_engines::active(heimdall_engines::Capability::Decider)
}

/// Safe display label for the currently selected external decider package, if known.
fn external_label() -> Option<String> {
    if !external_active() {
        return None;
    }
    let current = heimdall_engines::current(heimdall_engines::Capability::Decider);
    heimdall_engines::options(heimdall_engines::Capability::Decider, true)
        .into_iter()
        .find(|(id, _)| *id == current)
        .map(|(_, label)| label)
}

/// Active first-party built-in decider profile (`v8` or `v9`), if selected in `heimdall-engines`.
fn builtin_override(fallback_precision: Precision) -> Option<decide::engine::BuiltinProfile> {
    if crate::edition::PUBLIC { return None; }
    let (id, defaults) = heimdall_engines::builtin(heimdall_engines::Capability::Decider)?;
    decide::engine::resolve_builtin(&id, &defaults, fallback_precision).ok()
}

/// Applies runtime `heimdall-engines` selection metadata onto the menu's `DeciderStatus` without
/// mutating legacy settings or leaking paths/errors.
fn apply_engine_status(
    status: &mut ui::DeciderStatus,
    external: bool,
    ext_label: Option<&str>,
    engine_state: &str,
    builtin: Option<decide::engine::BuiltinProfile>,
) {
    if external {
        status.version = ext_label.unwrap_or("External decider").to_owned();
        status.running = None;
        status.fallback = None;
        if engine_state == "switching" && !matches!(status.state, ui::DeciderState::Off) {
            status.state = ui::DeciderState::Loading;
        }
    } else if let Some(profile) = builtin {
        status.version = precision::version_label(profile.pick);
    }
}

/// After a swap to `to` loaded `used`: whether `to` should load now (a fallback ran, and `to` is here by now).
pub(super) fn swap_again(used: Pick, to: Pick, present: impl Fn(Pick) -> bool) -> bool {
    used != to && present(to)
}

#[cfg(test)]
mod swap_again_tests {
    use super::*;

    /// Review 5 Nov: a decider that lands while another swap is in flight swaps in once that swap ends.
    #[test]
    fn a_decider_that_landed_during_a_swap_loads_after_it() {
        let (v6_4, v6_8) = (Pick::new(decide::precision::DeciderModel::V6, Precision::Int4), Pick::new(decide::precision::DeciderModel::V6, Precision::Int8));
        assert!(swap_again(v6_4, v6_8, |p| p == v6_8), "8-bit landed while the 4-bit fallback loaded");
        assert!(!swap_again(v6_4, v6_8, |_| false), "still downloading: the landing swaps it in later");
        assert!(!swap_again(v6_8, v6_8, |_| true), "it loaded itself");
    }

    #[test]
    fn engine_status_overlay_reflects_external_and_builtin_v8_v9_without_touching_legacy() {
        let base = ui::DeciderStatus {
            version: "Decider V9 mmBERT".into(),
            options: vec![],
            chosen: "v9".into(),
            running: Some("v9".into()),
            fallback: Some("v8".into()),
            reason: None,
            state: ui::DeciderState::Ready,
            downloadable: false,
        };

        // Legacy leaves status untouched.
        let mut legacy = base.clone();
        apply_engine_status(&mut legacy, false, None, "ready", None);
        assert_eq!(legacy.version, "Decider V9 mmBERT");
        assert_eq!(legacy.running.as_deref(), Some("v9"));

        // External hides legacy running/fallback and shows safe label.
        let mut ext = base.clone();
        apply_engine_status(&mut ext, true, Some("Example Echo"), "switching", None);
        assert_eq!(ext.version, "Example Echo");
        assert_eq!(ext.running, None);
        assert_eq!(ext.fallback, None);
        assert_eq!(ext.state, ui::DeciderState::Loading);

        // Builtin V8 shows Decider V8 without overwriting chosen legacy key.
        let v8 = decide::engine::resolve_builtin("v8", &serde_json::json!({}), Precision::Int4).unwrap();
        let mut b8 = base.clone();
        apply_engine_status(&mut b8, false, None, "ready", Some(v8));
        assert_eq!(b8.version, "Decider V8");
        assert_eq!(b8.chosen, "v9");
    }
}

// [night1208-ui] Decider version picker (bug note 2026-12-07T14-57-40).
/// The versions the personal edition's menu offers, newest first: V9 mmBERT and its rollback V8 (4-bit).
pub(crate) fn versions_offered() -> Vec<Pick> {
    use decide::precision::DeciderModel::*;
    let mut rows=vec![Pick::new(V9,Precision::Int4),Pick::new(V8,Precision::Int4)];
    if cfg!(feature="t3native") {
        rows.insert(0, Pick::new(V10, Precision::Int8));
        rows.insert(0, Pick::new(V11, Precision::Int8));
        rows.insert(0, Pick::new(V13, Precision::Int8));
    }
    rows
}

/// A version row's key (`decider_versions_status`) as the pick it sets: the version, and V8's one shipped precision;
/// V9 keeps the precision setting it has (its one folder answers every one). None for a precision key or an unknown one.
pub(crate) fn version_pick(key: &str, current: Precision) -> Option<Pick> {
    if crate::edition::PUBLIC { return None; }
    let model = decide::precision::DeciderModel::from_key(key)?;
    let precision = if model.is_encoder() { current } else { versions_offered().into_iter().find(|p| p.model == model).map_or(current, |p| p.precision) };
    Some(Pick::new(model, precision))
}
