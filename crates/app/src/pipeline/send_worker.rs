//! Single asynchronous d1 owner. Commands precede queued send work; the suggest question follows each send answer.
use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize};

pub(super) type Answer = Result<(decide::send::Fitted, decide::send::Prediction)>;
pub(super) type Completion = Box<dyn FnOnce(&mut Pipeline) -> Result<()> + Send>;
pub struct PendingSend {
    pub(super) final_: AgentFinal,
    pub(super) snapshot: decide::send::Snapshot,
    pub(super) explicit: Option<decide::send::Trigger>,
    pub(super) permit: Option<agent::delivery::DeliveryPermit>,
    pub(super) audio: serde_json::Value,
    pub(super) admitted: Instant,
    /// ---- night1206 silentsend ---- His line came within his turn still open after a decider send: d1's send or
    /// wait steers that run (pipeline/silent_send.rs).
    pub(super) steers: bool,
}
pub struct CompletedSend {
    pub(super) job: PendingSend,
    pub(super) result: Answer,
    pub(super) prompt: Option<serde_json::Value>,
    /// The tab question after a "send" (`tab_switch`), asked only of a decider that reads tabs.
    pub(super) tabs: Option<super::tab_switch::TabRound>,
}
struct Ticket(Arc<AtomicUsize>);
impl Drop for Ticket {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}
const CAPACITY: usize = 32;
// Attempts own neither admission tickets nor the callback. Retrying preserves
// the original sentence; a late abandoned attempt cannot consume its callback.
type RepeatTask = Arc<dyn Fn(&mut OwnerState) -> Completion + Send + Sync>;
struct Work {
    task: RepeatTask,
    tokens: usize,
    _ticket: Ticket,
    _lane: Ticket,
}
pub(super) trait EngineSelector: Send + Sync {
    fn revision(&self) -> u64;
    fn active(&self) -> bool;
    fn current(&self) -> String;
    fn builtin(&self) -> Option<(String, serde_json::Value)>;
    fn transport(&self) -> Arc<dyn decide::engine::ExternalTransport>;
}
struct HostEngineSelector;
impl EngineSelector for HostEngineSelector {
    fn revision(&self) -> u64 {
        heimdall_engines::revision()
    }
    fn active(&self) -> bool {
        heimdall_engines::active(heimdall_engines::Capability::Decider)
    }
    fn current(&self) -> String {
        heimdall_engines::current(heimdall_engines::Capability::Decider)
    }
    fn builtin(&self) -> Option<(String, serde_json::Value)> {
        heimdall_engines::builtin(heimdall_engines::Capability::Decider)
    }
    fn transport(&self) -> Arc<dyn decide::engine::ExternalTransport> {
        decide::engine::host_transport()
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
enum EngineTarget {
    Legacy,
    Builtin {
        id: &'static str,
        pick: decide::precision::Pick,
        warm_up: Option<bool>,
    },
    External {
        id: String,
    },
}
pub(super) struct OwnerState {
    decider: Option<decide::LocalDecider>,
    load: Arc<dyn Fn() -> Result<decide::LocalDecider> + Send + Sync>,
    loading: Arc<AtomicBool>,
    retry: Option<Instant>,
    /// The watchdog pause this owner started with (`owner_pause`, a replacement for a stuck owner). Switching the
    /// engine target forgets the old target's load backoff but never shortens this pause.
    pause: Option<Instant>,
    failures: u32,
    events: crossbeam_channel::Sender<Internal>,
    pub(super) urgent: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    errors: u32,
    /// Successful loads, read by the watchdog to give the next requests the cold allowance.
    loads: Arc<AtomicUsize>,
    /// A replacement for an owner that stopped answering: "Commands OK" waits for its first model answer, not its load.
    recovering: bool,
    /// Owner threads still running, abandoned ones included (`LiveOwner`).
    alive: Arc<AtomicUsize>,
    /// The precision the loader loads, and the one loaded (`decider_swap`).
    pub(super) choice: Arc<super::decider_swap::Choice>,
    /// Runtime engine catalog selection (`heimdall-engines` v1; mockable in tests).
    selector: Arc<dyn EngineSelector>,
    /// Last engine catalog revision synchronized on this owner thread.
    seen_revision: u64,
    /// Last effective engine target applied on this owner thread.
    active_target: Option<EngineTarget>,
}
/// Owner threads that may hold a loaded decider at once: the live one and two abandoned ones still inside a model
/// call. Past this a replacement does not load another copy; it waits for an abandoned one to finish.
const MAX_OWNERS: usize = 3;
struct LiveOwner(Arc<AtomicUsize>);
impl Drop for LiveOwner {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}
/// The pause before a replacement owner loads again, by failures in the last 10 minutes: none for the first two,
/// then 30 s doubling to 5 min. The decider never takes Heimdall down with it (bug 2026-10-26T15-49-44: three
/// owner timeouts relaunched the app mid-answer); while paused its requests fail at once, as an unloaded
/// decider's do, and the agent stays reachable by name.
pub(super) fn owner_pause(attempt: u32) -> Option<std::time::Duration> {
    (attempt >= 3).then(|| std::time::Duration::from_secs((30u64 << (attempt - 3).min(4)).min(300)))
}
impl OwnerState {
    /// The engine target changed: the previous target's load failures and backoff no longer apply, so the new one
    /// loads at its next request. A watchdog pause still running stays (`pause`).
    fn forget_load_backoff(&mut self) {
        self.retry = self.pause.filter(|at| Instant::now() < *at);
        self.failures = 0;
        self.errors = 0;
    }
    /// A decider was just loaded: its first requests run cold (`COLD_REQUESTS`).
    pub(super) fn mark_loaded(&self) {
        self.loads.fetch_add(1, Ordering::AcqRel);
    }
    pub(super) fn outcome(&mut self, ok: bool) {
        if ok {
            self.errors = 0;
            if std::mem::take(&mut self.recovering) {
                // The replacement answered: commands are back.
                let stopped = self.stop.clone();
                let _ = self.events.send(Internal::Inference(Box::new(move |p| {
                    if !stopped.load(Ordering::Acquire) {
                        p.decider_loaded(Ok(()));
                    }
                    Ok(())
                })));
            }
            return;
        }
        if self.decider.is_none() {
            return;
        }
        self.errors += 1;
        if self.errors >= 3 {
            self.errors = 0;
            self.decider.take();
            let stopped = self.stop.clone();
            let _ = self.events.send(Internal::Inference(Box::new(move |p| {
                if !stopped.load(Ordering::Acquire) {
                    let _ = p.index.evidence.event(
                        "decider_reloaded",
                        "heimdall",
                        &[],
                        capture::host_now_ns(),
                        serde_json::json!({"after_errors":3}),
                    );
                }
                Ok(())
            })));
        }
    }
    fn resolve_target(&self) -> EngineTarget {
        // Old engine selections cannot substitute a V8/V9 profile or a package
        // for the public V11 pick. Its loader fails closed until supported.
        if !cfg!(feature = "t3native") && self.choice.chosen().model == decide::precision::DeciderModel::V11 {
            return EngineTarget::Legacy;
        }
        if self.selector.active() {
            return EngineTarget::External {
                id: self.selector.current(),
            };
        }
        if let Some((id, defaults)) = self.selector.builtin() {
            match decide::engine::resolve_builtin(&id, &defaults, self.choice.chosen().precision) {
                Ok(profile) => {
                    return EngineTarget::Builtin {
                        id: profile.id,
                        pick: profile.pick,
                        warm_up: profile.warm_up,
                    };
                }
                Err(_) => {
                    crate::diagnostics::line(
                        "decider",
                        "unsupported builtin decider profile; falling back to legacy setting",
                    );
                }
            }
        }
        EngineTarget::Legacy
    }
    /// Reconciles the owner thread with the current `heimdall-engines` decider selection without restarting.
    /// Drops any heavyweight native MLX decider immediately when switching to an external engine or another pick.
    pub(super) fn sync_engine_selection(&mut self) {
        let rev = self.selector.revision();
        let desired = self.resolve_target();
        let changed = self.active_target.as_ref() != Some(&desired)
            || (rev != self.seen_revision && matches!(desired, EngineTarget::External { .. }));
        if !changed {
            return;
        }
        self.seen_revision = rev;
        match &desired {
            EngineTarget::External { id } => {
                let had_native = self.decider.as_ref().is_some_and(|d| d.has_native());
                if had_native || self.active_target.as_ref() != Some(&desired) {
                    drop(self.decider.take());
                    self.choice.set_override(None);
                    self.choice.set_running(None);
                    self.forget_load_backoff();
                    crate::diagnostics::line("decider", &format!("switched to external decider ({id})"));
                }
            }
            EngineTarget::Builtin { id, pick, warm_up } => {
                self.choice.set_override(Some((*pick, *warm_up)));
                let already_running = self.decider.as_ref().is_some_and(|d| d.has_native())
                    && self.choice.loaded_for() == Some(*pick);
                if !already_running {
                    drop(self.decider.take());
                    self.choice.set_running(None);
                    self.forget_load_backoff();
                    crate::diagnostics::line(
                        "decider",
                        &format!("switched to builtin decider ({id}, {})", pick.label()),
                    );
                }
            }
            EngineTarget::Legacy => {
                self.choice.set_override(None);
                let want = self.choice.chosen();
                let already_running = self.decider.as_ref().is_some_and(|d| d.has_native())
                    && self.choice.loaded_for() == Some(want);
                // A switch from another target counts even when nothing is held: a failed builtin or external
                // load leaves no decider but its backoff, which must not keep the legacy decider from loading.
                // (`changed` with a target already applied means it was a different one.)
                let switched = self.active_target.is_some();
                if !already_running && (self.decider.is_some() || switched) {
                    drop(self.decider.take());
                    self.choice.set_running(None);
                    self.forget_load_backoff();
                    crate::diagnostics::line("decider", &format!("switched to legacy decider ({})", want.label()));
                }
            }
        }
        self.active_target = Some(desired);
    }
    /// A decider swap on this owner thread (`decider_swap`): the decider in memory dropped, `to` loaded and asked a
    /// short decision, the previous one back if that fails.
    /// `from` is the live loop's: a swap retried on a replacement owner keeps the real previous one.
    pub(super) fn swap_to(&mut self, from: decide::precision::Pick, to: decide::precision::Pick) -> super::decider_swap::Outcome {
        // While an external engine or builtin profile override is active, keep the legacy pick updated without
        // forcing a heavyweight native load.
        if !matches!(self.resolve_target(), EngineTarget::Legacy) {
            self.choice.set_chosen(to);
            return super::decider_swap::Outcome::Swapped { used: to };
        }
        // As `decider()`: past the stuck-owner bound no further copy loads; nothing changes.
        let owners = self.alive.load(Ordering::Acquire);
        if owners > MAX_OWNERS {
            let reason = format!("{} didn\u{2019}t load: {} earlier decider threads are still stuck", to.label(), owners - 1);
            return match self.decider { Some(_) => super::decider_swap::Outcome::RolledBack { reason, used: from }, None => super::decider_swap::Outcome::Failed { reason } };
        }
        let load = self.load.clone();
        let out = swap_on_owner(&self.choice, &self.loading, &self.loads, &self.stop, &mut self.decider, from, to, || load(), probe);
        self.after_swap(&out);
        out
    }
    /// A swap that left a decider loaded clears the reload backoff; one that left none lets the next request retry.
    pub(super) fn after_swap(&mut self, out: &super::decider_swap::Outcome) {
        self.errors = 0;
        if !matches!(out, super::decider_swap::Outcome::Failed { .. }) {
            self.retry = None;
            self.failures = 0;
        }
    }
    pub(super) fn decider(&mut self) -> Result<&mut decide::LocalDecider> {
        self.sync_engine_selection();
        if self.decider.is_none() {
            if matches!(self.active_target, Some(EngineTarget::External { .. })) {
                // A watchdog pause (`owner_pause`) holds for the external engine too: while it runs, requests fail
                // at once, as an unloaded decider's do; no engine request and no native fallback load.
                if let Some(at) = self.pause.filter(|at| Instant::now() < *at) {
                    anyhow::bail!(
                        "decider paused after stuck owners; next try in {} s",
                        at.duration_since(Instant::now()).as_secs() + 1
                    );
                }
                let load = self.load.clone();
                let loading = self.loading.clone();
                let loads = self.loads.clone();
                let stop = self.stop.clone();
                let pause = self.pause;
                let alive = self.alive.clone();
                let fallback = Arc::new(move || -> Result<decide::LocalDecider> {
                    // The native fallback is a native load like `decider()`'s: never during the watchdog pause,
                    // never past the stuck-owner bound (`MAX_OWNERS`).
                    if let Some(at) = pause.filter(|at| Instant::now() < *at) {
                        anyhow::bail!(
                            "native decider fallback paused after stuck owners; next try in {} s",
                            at.duration_since(Instant::now()).as_secs() + 1
                        );
                    }
                    let owners = alive.load(Ordering::Acquire);
                    if owners > MAX_OWNERS {
                        anyhow::bail!(
                            "native decider fallback not loaded: {} earlier owners are still stuck",
                            owners - 1
                        );
                    }
                    loading.store(true, Ordering::Release);
                    let res = load();
                    loading.store(false, Ordering::Release);
                    match res {
                        Ok(mut d) => {
                            d.set_cancel_flag(stop.clone());
                            loads.fetch_add(1, Ordering::AcqRel);
                            Ok(d)
                        }
                        Err(e) => Err(e),
                    }
                });
                let mut d = decide::LocalDecider::external_with_transport(
                    self.selector.transport(),
                    fallback,
                );
                d.set_cancel_flag(self.stop.clone());
                self.decider = Some(d);
                self.mark_loaded();
                self.retry = None;
                self.failures = 0;
                if self.recovering {
                    return Ok(self.decider.as_mut().unwrap());
                }
                let stopped = self.stop.clone();
                let _ = self.events.send(Internal::Inference(Box::new(move |p| {
                    if !stopped.load(Ordering::Acquire) {
                        p.decider_loaded(Ok(()));
                    }
                    Ok(())
                })));
                return Ok(self.decider.as_mut().unwrap());
            }
            if let Some(at) = self.retry.filter(|at| Instant::now() < *at) {
                anyhow::bail!(
                    "decider not loaded; next try in {} s",
                    at.duration_since(Instant::now()).as_secs() + 1
                );
            }
            let owners = self.alive.load(Ordering::Acquire);
            if owners > MAX_OWNERS {
                self.retry = Some(Instant::now() + std::time::Duration::from_secs(60));
                anyhow::bail!("decider not loaded: {} earlier owners are still stuck; next try in 60 s", owners - 1);
            }
            self.loading.store(true, Ordering::Release);
            let loaded = (self.load)();
            self.loading.store(false, Ordering::Release);
            match loaded {
                Ok(mut d) => {
                    d.set_cancel_flag(self.stop.clone());
                    self.decider = Some(d);
                    self.mark_loaded();
                    self.retry = None;
                    self.failures = 0;
                    if self.recovering {
                        return Ok(self.decider.as_mut().unwrap());
                    }
                    let stopped = self.stop.clone();
                    let _ = self.events.send(Internal::Inference(Box::new(move |p| {
                        if !stopped.load(Ordering::Acquire) {
                            p.decider_loaded(Ok(()));
                        }
                        Ok(())
                    })));
                }
                Err(e) => {
                    self.failures += 1;
                    let wait = (5u64 << self.failures.min(6)).min(300);
                    self.retry = Some(Instant::now() + std::time::Duration::from_secs(wait));
                    let detail = format!("{e:#}");
                    let attempt = self.failures;
                    let stopped = self.stop.clone();
                    let _ = self.events.send(Internal::Inference(Box::new(move |p| {
                        if !stopped.load(Ordering::Acquire) {
                            p.decider_loaded(Err((detail, attempt, wait)));
                        }
                        Ok(())
                    })));
                    return Err(e);
                }
            }
        }
        Ok(self.decider.as_mut().unwrap())
    }
}

/// The log line naming the decider that loaded, at launch and after every swap (the integrator's check after an
/// install): "d1-2B-heimdall-v6-4bit (Decider V6, 4-bit) loaded in 1.9 s".
pub(super) fn loaded_line(used: decide::precision::Pick, took: std::time::Duration, on_gpu: Option<bool>) -> String {
    let suffix = if on_gpu == Some(false) { " [CPU fallback]" } else { "" };
    format!("{}{} loaded in {:.1} s", used.describe(), suffix, took.as_secs_f64())
}

/// Deterministic prompt/window/preemption errors are not engine crashes and must never trigger a model unload/reload storm.
pub(super) fn counts_as_engine_error(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}").to_ascii_lowercase();
    ![
        "preempted",
        "exceed window",
        "exceeds window",
        "prompt too long",
        "decider not loaded",
        "decider paused after stuck owners",
    ]
    .iter()
    .any(|needle| msg.contains(needle))
}

#[test]
fn deterministic_prompt_errors_do_not_count_as_engine_crashes() {
    assert!(!counts_as_engine_error(&anyhow::anyhow!("V11 protected turns exceed window")));
    assert!(!counts_as_engine_error(&anyhow::anyhow!("send state exceeds window")));
    assert!(!counts_as_engine_error(&anyhow::anyhow!("request preempted")));
    assert!(!counts_as_engine_error(&anyhow::anyhow!("decider not loaded; next try in 5 s")));
    assert!(counts_as_engine_error(&anyhow::anyhow!("metal command buffer failed")));
    assert!(counts_as_engine_error(&anyhow::anyhow!("native decider timed out")));
}

#[test]
fn loaded_line_marks_cpu_fallback_explicitly() {
    let pick = decide::precision::Pick::new(decide::precision::DeciderModel::V13, decide::precision::Precision::Int8);
    let dt = std::time::Duration::from_millis(1600);
    assert_eq!(loaded_line(pick, dt, Some(true)), "mmbert-heimdall-v13 (W8A8-hybrid3) loaded in 1.6 s");
    assert_eq!(loaded_line(pick, dt, Some(false)), "mmbert-heimdall-v13 (W8A8-hybrid3) [CPU fallback] loaded in 1.6 s");
}

/// [night1208-ui] Which loads get a warm-up decision: Decider V9 mmBERT (its first decision took 1,294 ms against
/// 45-47 ms warm, 7 Dec 2026). The d1-2B deciders load as before.
pub(super) fn warms_up(used: decide::precision::Pick) -> bool {
    used.model.is_encoder()
}

/// Asks a freshly loaded decider one short send decision: it has answered once this returns Ok.
fn probe(d: &mut decide::LocalDecider) -> Result<()> {
    let mut c = decide::send::Conversation::default();
    c.append("User", "Okay.", true);
    d.send_decision_interruptible(&c.snapshot(), &AtomicUsize::new(0)).map(|_| ())
}

/// The swap's owner-thread steps for any decider type (the fakes in the tests too): the precision the loader reads set
/// for each attempt, the loading flag up (the watchdog's load allowance, the drop included) and a load counted (the
/// cold allowance for the probe that follows). The chosen precision ends as what holds: `to`, or `from` after a rollback
/// or a double failure. An owner the watchdog retired (`retired`) loads nothing more and leaves the shared choice to its
/// replacement, which runs the same swap again.
#[allow(clippy::too_many_arguments)]
pub(super) fn swap_on_owner<D>(
    choice: &super::decider_swap::Choice,
    loading: &AtomicBool,
    loads: &AtomicUsize,
    retired: &AtomicBool,
    held: &mut Option<D>,
    from: decide::precision::Pick,
    to: decide::precision::Pick,
    load: impl Fn() -> Result<D>,
    probe: impl FnMut(&mut D) -> Result<()>,
) -> super::decider_swap::Outcome {
    loading.store(true, Ordering::Release);
    let out = super::decider_swap::swap(held, from, to, |p| {
        anyhow::ensure!(!retired.load(Ordering::Acquire), "the decider thread was replaced");
        choice.set_chosen(p);
        loading.store(true, Ordering::Release);
        let loaded = load();
        loading.store(false, Ordering::Release);
        let d = loaded?;
        loads.fetch_add(1, Ordering::AcqRel);
        Ok((d, choice.running().unwrap_or(p)))
    }, probe);
    loading.store(false, Ordering::Release);
    if retired.load(Ordering::Acquire) { return out; }
    if !matches!(out, super::decider_swap::Outcome::Swapped { .. }) { choice.set_chosen(from); }
    if held.is_none() { choice.set_running(None); }
    out
}

pub(super) struct InferenceOwner {
    tx: [crossbeam_channel::Sender<Work>; 4],
    pub(super) outstanding: Arc<AtomicUsize>,
    lanes: [Arc<AtomicUsize>; 4],
    stop: Arc<AtomicBool>,
    urgent: Arc<AtomicUsize>,
    wake: crossbeam_channel::Sender<()>,
    held: Arc<AtomicUsize>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// The precision this owner loads (`decider_swap::Choice`).
    pub(super) choice: Arc<super::decider_swap::Choice>,
}
pub(super) struct Hold {
    held: Arc<AtomicUsize>,
    wake: crossbeam_channel::Sender<()>,
}
impl Drop for Hold {
    fn drop(&mut self) {
        self.held.fetch_sub(1, Ordering::AcqRel);
        let _ = self.wake.try_send(());
    }
}
static RETIRED: std::sync::Mutex<Vec<std::thread::JoinHandle<()>>> =
    std::sync::Mutex::new(Vec::new());
pub(super) fn join_retired() {
    for thread in std::mem::take(&mut *RETIRED.lock().unwrap()) {
        let _ = thread.join();
    }
}
impl Drop for InferenceOwner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.urgent.fetch_add(1, Ordering::AcqRel);
        let _ = self.wake.try_send(());
        if let Some(thread) = self.thread.take() {
            RETIRED.lock().unwrap().push(thread);
        }
    }
}
// Full 2k forwards take tens of ms on an idle GPU, but mmbert-heimdall-v13
// (W8A8-hybrid3) can take 1.3–3.7 s even at 0% GPU load and 5–6+ s under heavy
// MLX training or on slower MacBooks (bugs 2026-12-25T10-07-35, 2026-12-25T19-52-42).
// Keep the warm deadline generous (10–20 s) so a slow Metal queue wait never
// triggers a destructive 9–17 s kill-and-reload; cold requests get 30 s and
// loading gets 45 s.
const LOADING: usize = usize::MAX;
const COLD: usize = usize::MAX - 1;
/// Requests after each load that get the cold allowance, and how long after the load it lasts at most.
const COLD_REQUESTS: u32 = 3;
const COLD_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);
fn request_deadline(tokens: usize) -> std::time::Duration {
    match tokens {
        LOADING => std::time::Duration::from_secs(45),
        COLD => std::time::Duration::from_secs(30),
        _ => std::time::Duration::from_millis(10_000 + (tokens.min(decide::send::WINDOW) as u64) * 5),
    }
}
/// One owner thread's cold allowance: armed by each load, spent by requests, gone after `COLD_WINDOW`.
#[derive(Default)]
struct Cold {
    seen: usize,
    left: u32,
    until: Option<Instant>,
}
impl Cold {
    fn watch(&mut self, loads: usize, now: Instant) {
        if loads != self.seen {
            self.seen = loads;
            self.left = COLD_REQUESTS;
            self.until = Some(now + COLD_WINDOW);
        }
    }
    fn applies(&self, now: Instant) -> bool {
        self.left > 0 && self.until.is_some_and(|u| now < u)
    }
}
const WATCH_TICK: std::time::Duration = std::time::Duration::from_millis(100);
/// With no job (or while held) the watchdog sleeps until `wake` (every submit, a `Hold`'s drop and the owner's drop
/// send one); this is only a safety net. It woke every `WATCH_TICK`, 10 times a second for the whole run once d1 had
/// started (bug note 2026-12-05T15-54-06: idle wakeups). Jobs in flight keep `WATCH_TICK`.
const IDLE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
struct Worker {
    tx: crossbeam_channel::Sender<RepeatTask>,
    rx: crossbeam_channel::Receiver<std::thread::Result<Completion>>,
    stop: Arc<AtomicBool>,
    loading: Arc<AtomicBool>,
    loads: Arc<AtomicUsize>,
    thread: std::thread::JoinHandle<()>,
}
impl Worker {
    /// `paused_until`: no load before then (`owner_pause`); `recovering`: it replaces an owner that failed.
    fn start(
        load: Arc<dyn Fn() -> Result<decide::LocalDecider> + Send + Sync>,
        events: crossbeam_channel::Sender<Internal>,
        urgent: Arc<AtomicUsize>,
        alive: Arc<AtomicUsize>,
        paused_until: Option<Instant>,
        recovering: bool,
        choice: Arc<super::decider_swap::Choice>,
        selector: Arc<dyn EngineSelector>,
    ) -> Result<Self> {
        let (tx, requests) = crossbeam_channel::unbounded::<RepeatTask>();
        let (responses, rx) = crossbeam_channel::unbounded();
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let loading = Arc::new(AtomicBool::new(false));
        let phase = loading.clone();
        let loads = Arc::new(AtomicUsize::new(0));
        let loaded = loads.clone();
        alive.fetch_add(1, Ordering::AcqRel);
        let owner = LiveOwner(alive.clone());
        let thread = std::thread::Builder::new()
            .name("heimdall-d1-owner".into())
            .spawn(move || {
                let _owner = owner;
                // No Rust lifetime mutex: an abandoned thread must not hold the
                // replacement hostage. Native handles retain native isolation.
                let mut state = OwnerState {
                    decider: None,
                    load,
                    loading: phase,
                    retry: paused_until,
                    pause: paused_until,
                    failures: 0,
                    events,
                    urgent,
                    stop: stopping.clone(),
                    errors: 0,
                    loads: loaded,
                    recovering,
                    alive,
                    choice,
                    selector,
                    seen_revision: 0,
                    active_target: None,
                };
                while let Ok(task) = requests.recv() {
                    if stopping.load(Ordering::Acquire) {
                        break;
                    }
                    let result =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| task(&mut state)));
                    let failed = result.is_err();
                    if responses.send(result).is_err() || failed {
                        break;
                    }
                }
            })?;
        Ok(Self {
            tx,
            rx,
            stop,
            loading,
            loads,
            thread,
        })
    }
    fn retire(self) {
        self.stop.store(true, Ordering::Release);
        // Rust cannot kill a stuck FFI call. Do not join one on the live loop
        // or Quit. Stuck owners are bounded by `MAX_OWNERS`, never by a relaunch.
        drop(self.tx);
        if self.thread.is_finished() {
            let _ = self.thread.join();
        }
    }
}
impl InferenceOwner {
    pub(super) fn start(
        models: PathBuf,
        archive: PathBuf,
        session: PathBuf,
        writer: heimdall_archive::records::Writer,
        events: crossbeam_channel::Sender<Internal>,
        pick: decide::precision::Pick,
    ) -> Result<Self> {
        // Training rows are written on their own thread, outside the request deadline (`DecisionArchive`).
        let rows = super::DecisionArchive::start(session, writer)?;
        let choice = Arc::new(super::decider_swap::Choice::new(pick));
        let loader = choice.clone();
        Self::supervised_with(events, choice, Arc::new(move || {
            // The effective decider (builtin v8/v9 profile override or legacy setting), or the nearest folder on this Mac.
            let (effective, warm_up_override) = loader.effective_chosen();
            let resolved = decide::precision::resolve(effective, |p| decide::precision::present(&models, p));
            if let Some(why) = resolved.reason() { crate::diagnostics::line("decider", &why); }
            let started = Instant::now();
            // The log names the folder; the error stays bare, as the menu's swap reason already names the decider.
            let mut d = decide::LocalDecider::load_pick(&models, &archive, resolved.used)
                .inspect_err(|e| crate::diagnostics::line("decider", &format!("{} did not load: {e:#}", resolved.used.name())))?;
            crate::diagnostics::line("decider", &loaded_line(resolved.used, started.elapsed(), d.on_gpu()));
            // [night1208-ui] Decider V9 warm-up (bug note 2026-12-07T14-58-30): one throwaway decision here, on the
            // owner thread inside the load (Listening's start does not wait for it), so the first real one is warm.
            if warm_up_override.unwrap_or_else(|| warms_up(resolved.used)) {
                match d.warm_up() {
                    Ok(took) => crate::diagnostics::line("decider", &format!("warmed up in {} ms", took.as_millis())),
                    Err(e) => crate::diagnostics::line("decider", &format!("warm-up failed (the first decision pays the setup): {e:#}")),
                }
            }
            loader.set_running(Some(resolved.used));
            loader.set_loaded_for(Some(effective));
            let rows = rows.clone();
            d.set_archive_sink(Box::new(move |input, decision, error, outputs| {
                rows.queue(input, decision, error, outputs);
                Ok(())
            }));
            Ok(d)
        }), request_deadline, owner_pause)
    }
    #[cfg(test)]
    fn supervised(
        events: crossbeam_channel::Sender<Internal>,
        load: Arc<dyn Fn() -> Result<decide::LocalDecider> + Send + Sync>,
        deadline: fn(usize) -> std::time::Duration,
        pause_after: fn(u32) -> Option<std::time::Duration>,
    ) -> Result<Self> {
        Self::supervised_with(events, Arc::new(super::decider_swap::Choice::new(decide::precision::Pick::DEFAULT)), load, deadline, pause_after)
    }
    pub(super) fn supervised_with(
        events: crossbeam_channel::Sender<Internal>,
        choice: Arc<super::decider_swap::Choice>,
        load: Arc<dyn Fn() -> Result<decide::LocalDecider> + Send + Sync>,
        deadline: fn(usize) -> std::time::Duration,
        pause_after: fn(u32) -> Option<std::time::Duration>,
    ) -> Result<Self> {
        Self::supervised_with_selector(
            events,
            choice,
            load,
            deadline,
            pause_after,
            Arc::new(HostEngineSelector),
        )
    }
    pub(super) fn supervised_with_selector(
        events: crossbeam_channel::Sender<Internal>,
        choice: Arc<super::decider_swap::Choice>,
        load: Arc<dyn Fn() -> Result<decide::LocalDecider> + Send + Sync>,
        deadline: fn(usize) -> std::time::Duration,
        pause_after: fn(u32) -> Option<std::time::Duration>,
        selector: Arc<dyn EngineSelector>,
    ) -> Result<Self> {
        let owner_choice = choice.clone();
        let pairs: [_; 4] = std::array::from_fn(|_| crossbeam_channel::bounded::<Work>(CAPACITY));
        let tx = std::array::from_fn(|i| pairs[i].0.clone());
        let rx: Vec<_> = pairs.into_iter().map(|p| p.1).collect();
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let urgent = Arc::new(AtomicUsize::new(0));
        let urgency = urgent.clone();
        let held = Arc::new(AtomicUsize::new(0));
        let holding = held.clone();
        let (wake, notified) = crossbeam_channel::bounded(1);
        let alive = Arc::new(AtomicUsize::new(0));
        let mut worker = Worker::start(load.clone(), events.clone(), urgency.clone(), alive.clone(), None, false, choice.clone(), selector.clone())?;
        let thread = std::thread::Builder::new()
            .name("heimdall-d1-watchdog".into())
            .spawn(move || {
                let mut restarts = VecDeque::<Instant>::new();
                let mut retry: Option<(usize, Work)> = None;
                // Per owner thread: a replacement starts with none and arms it at its own load.
                let mut cold = Cold::default();
                while !stopping.load(Ordering::Acquire) {
                    if holding.load(Ordering::Acquire) > 0 {
                        let _ = notified.recv_timeout(IDLE_WAIT);
                        continue;
                    }
                    let job = (0..4).rev().find_map(|i| {
                        if retry.as_ref().is_some_and(|(priority, _)| *priority == i) {
                            retry.take()
                        } else {
                            rx[i].try_recv().ok().map(|w| (i, w))
                        }
                    });
                    let Some((priority, work)) = job else {
                        let _ = notified.recv_timeout(IDLE_WAIT);
                        continue;
                    };
                    if priority >= 2 {
                        urgency.fetch_sub(1, Ordering::AcqRel);
                    }
                    let mut phase_began = Instant::now();
                    let mut was_loading = false;
                    let mut was_cold = false;
                    let submitted = worker.tx.send(work.task.clone()).is_ok();
                    let result = loop {
                        if stopping.load(Ordering::Acquire) {
                            worker.retire();
                            return;
                        }
                        if !submitted {
                            break Err("owner exited".to_string());
                        }
                        match worker.rx.recv_timeout(WATCH_TICK) {
                            Ok(Ok(completion)) => break Ok(completion),
                            Ok(Err(panic)) => {
                                let reason = panic
                                    .downcast_ref::<&str>()
                                    .copied()
                                    .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
                                    .unwrap_or("unknown panic");
                                break Err(format!("owner panicked: {reason}"));
                            }
                            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                                break Err("owner exited".into())
                            }
                            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                        }
                        let loading = worker.loading.load(Ordering::Acquire);
                        if loading != was_loading {
                            phase_began = Instant::now();
                            was_loading = loading;
                        }
                        let now = Instant::now();
                        cold.watch(worker.loads.load(Ordering::Acquire), now);
                        let allowed = if loading {
                            deadline(LOADING)
                        } else if was_cold || cold.applies(now) {
                            // Once cold, a request keeps the allowance to its end (the window may close meanwhile).
                            was_cold = true;
                            deadline(work.tokens).max(deadline(COLD))
                        } else {
                            deadline(work.tokens)
                        };
                        if phase_began.elapsed() > allowed {
                            break Err(format!(
                                "owner hung: no answer within {} ms for <= {} tokens",
                                allowed.as_millis(),
                                work.tokens
                            ));
                        }
                    };
                    cold.watch(worker.loads.load(Ordering::Acquire), Instant::now());
                    if was_cold || cold.applies(Instant::now()) {
                        cold.left = cold.left.saturating_sub(1);
                    }
                    match result {
                        Ok(completion) => {
                            let global = stopping.clone();
                            let _ = events.send(Internal::Inference(Box::new(move |p| {
                                drop(work);
                                if !global.load(Ordering::Acquire) {
                                    completion(p)?;
                                }
                                Ok(())
                            })));
                        }
                        Err(error) => {
                            worker.retire();
                            let now = Instant::now();
                            while restarts.front().is_some_and(|t| {
                                now.duration_since(*t) > std::time::Duration::from_secs(600)
                            }) {
                                restarts.pop_front();
                            }
                            restarts.push_back(now);
                            let attempt = restarts.len() as u32;
                            let pause = pause_after(attempt);
                            let global = stopping.clone();
                            let _ = events.send(Internal::Inference(Box::new(move |p| {
                                if !global.load(Ordering::Acquire) {
                                    p.decider_owner_failed(error, attempt, pause.map(|d| d.as_secs()));
                                }
                                Ok(())
                            })));
                            // Always a replacement, paused past the second failure: the in-flight request and the
                            // queue get answers (errors while paused), never a relaunch.
                            match Worker::start(load.clone(), events.clone(), urgency.clone(), alive.clone(), pause.map(|d| now + d), true, owner_choice.clone(), selector.clone()) {
                                Ok(next) => {
                                    worker = next;
                                    cold = Cold::default();
                                }
                                Err(e) => {
                                    let global = stopping.clone();
                                    let _ = events.send(Internal::Inference(Box::new(move |p| {
                                        if !global.load(Ordering::Acquire) {
                                            p.decider_owner_stopped(format!("replacement could not start: {e}"));
                                        }
                                        Ok(())
                                    })));
                                    // Keep trying: queued requests keep their callbacks and run once one starts.
                                    loop {
                                        let _ = notified.recv_timeout(std::time::Duration::from_secs(5));
                                        if stopping.load(Ordering::Acquire) {
                                            return;
                                        }
                                        if let Ok(next) = Worker::start(load.clone(), events.clone(), urgency.clone(), alive.clone(), None, true, owner_choice.clone(), selector.clone()) {
                                            worker = next;
                                            cold = Cold::default();
                                            break;
                                        }
                                    }
                                }
                            }
                            if priority >= 2 {
                                urgency.fetch_add(1, Ordering::AcqRel);
                            }
                            retry = Some((priority, work));
                        }
                    }
                }
                worker.retire();
            })?;
        Ok(Self {
            tx,
            outstanding: Arc::new(AtomicUsize::new(0)),
            lanes: std::array::from_fn(|_| Arc::new(AtomicUsize::new(0))),
            stop,
            urgent,
            wake,
            held,
            thread: Some(thread),
            choice,
        })
    }
    /// Swaps the decider to `to` on the owner thread, after the decision in flight and ahead of queued sends (the top
    /// lane); `done` gets the outcome on the live loop (`decider_swap`).
    pub(super) fn swap(
        &self,
        from: decide::precision::Pick,
        to: decide::precision::Pick,
        done: impl FnOnce(&mut Pipeline, super::decider_swap::Outcome) -> Result<()> + Send + 'static,
    ) -> Result<()> {
        self.request(3, 0, move |state| state.swap_to(from, to), done)
    }
    /// Applies a runtime engine package change (`external`, `builtin v8/v9`, or `legacy`) on the owner thread
    /// without restarting Heimdall. Drops any heavyweight legacy instance immediately when switching to external.
    pub(super) fn sync_engine(
        &self,
        done: impl FnOnce(&mut Pipeline) -> Result<()> + Send + 'static,
    ) -> Result<()> {
        self.request(
            3,
            0,
            |state| {
                state.sync_engine_selection();
                let _ = state.decider();
            },
            move |p, ()| done(p),
        )
    }
    pub(super) fn hold(&self) -> Hold {
        self.held.fetch_add(1, Ordering::AcqRel);
        Hold {
            held: self.held.clone(),
            wake: self.wake.clone(),
        }
    }
    // One-shot coordination barriers only. Product inference uses request().
    #[cfg(test)]
    pub(super) fn task(
        &self,
        priority: usize,
        task: impl FnOnce(&mut OwnerState) -> Completion + Send + 'static,
    ) -> Result<()> {
        let task = std::sync::Mutex::new(Some(task));
        self.enqueue(
            priority,
            decide::send::WINDOW,
            Arc::new(move |state| {
                let task = task.lock().unwrap().take();
                match task {
                    Some(task) => task(state),
                    None => Box::new(|_| Ok(())),
                }
            }),
        )
    }
    pub(super) fn request<T: Send + 'static>(
        &self,
        priority: usize,
        tokens: usize,
        infer: impl Fn(&mut OwnerState) -> T + Send + Sync + 'static,
        complete: impl FnOnce(&mut Pipeline, T) -> Result<()> + Send + 'static,
    ) -> Result<()> {
        let complete = Arc::new(std::sync::Mutex::new(Some(complete)));
        self.enqueue(
            priority,
            tokens,
            Arc::new(move |state| {
                let result = infer(state);
                let complete = complete.clone();
                Box::new(move |p| {
                    let callback = complete.lock().unwrap().take();
                    match callback {
                        Some(done) => done(p, result),
                        None => Ok(()),
                    }
                })
            }),
        )
    }
    fn enqueue(&self, priority: usize, tokens: usize, task: RepeatTask) -> Result<()> {
        self.lanes[priority]
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < CAPACITY).then_some(n + 1)
            })
            .map_err(|_| anyhow::anyhow!("d1 backlog full; input retained"))?;
        self.outstanding.fetch_add(1, Ordering::AcqRel);
        let work = Work {
            task,
            tokens,
            _ticket: Ticket(self.outstanding.clone()),
            _lane: Ticket(self.lanes[priority].clone()),
        };
        if priority >= 2 {
            self.urgent.fetch_add(1, Ordering::AcqRel);
        }
        if self.tx[priority].try_send(work).is_err() {
            if priority >= 2 {
                self.urgent.fetch_sub(1, Ordering::AcqRel);
            }
            anyhow::bail!("d1 owner stopped");
        }
        let _ = self.wake.try_send(());
        Ok(())
    }
    /// Sentences waiting for or in a send decision: the suggest question waits for an idle send lane.
    pub(super) fn send_busy(&self) -> bool {
        self.lanes[1].load(Ordering::Acquire) > 0
    }
    pub(super) fn send_full(&self) -> bool {
        self.lanes[1].load(Ordering::Acquire) >= CAPACITY
    }
    pub(super) fn submit(&self, job: PendingSend) -> Result<()> {
        let snapshot = job.snapshot.clone();
        // A line already sent by name or "send it" never gets the tab question (`tab_switch`).
        let explicit = job.explicit.is_some();
        self.request(
            1,
            snapshot.token_bound(),
            move |state| {
                let urgent = state.urgent.clone();
                let result = state
                    .decider()
                    .and_then(|d| d.send_decision_interruptible(&snapshot, &urgent));
                let prompt = state
                    .decider
                    .as_ref()
                    .and_then(|d| d.last_send_request())
                    .map(|f| f.request.clone());
                // Ego Lite's tabs and the tab question, only for a decider that reads tabs (none shipped yet).
                let model = state.choice.running().map(|p| p.model).filter(|_| !explicit);
                let tabs = super::tab_switch::round(model, &result, &super::tab_switch::EgoLite, |list| {
                    state.decider().and_then(|d| d.tab_decision_interruptible(&snapshot, list, &urgent))
                });
                if result.as_ref().err().is_none_or(counts_as_engine_error) {
                    state.outcome(result.is_ok());
                }
                (result, prompt, tabs)
            },
            move |p, (result, prompt, tabs)| {
                p.complete_send(CompletedSend {
                    job,
                    result,
                    prompt,
                    tabs,
                })
            },
        )
    }
}
impl Pipeline {
    /// A call is going on at `end` (host ns). Night 1115: one call timer, the speech policy's live conversation
    /// (`SpeechPolicy::in_conversation`), not the decider's former two minutes after any call-app line.
    pub(super) fn in_call_at(&self, end: u64) -> bool {
        // A call line that ended after this line (its words came in first) counts: now as well as at its end.
        self.tools.speech_policy.in_conversation(end) || self.tools.speech_policy.in_conversation(capture::host_now_ns())
    }
    /// A goodbye in the call ended at `end_ns`: the call and the conversation hold are over.
    pub(super) fn call_goodbye(&mut self, end_ns: u64) {
        self.tools.speech_policy.farewell(end_ns);
    }
    /// `speaker`: whose line the decision sent (`agent::Speaker`, night review 9).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn dispatch_pending(
        &mut self,
        source: &str,
        text: &str,
        through: u64,
        observation: &str,
        speaker: agent::Speaker,
        permit: Option<agent::delivery::DeliveryPermit>,
        for_heimdall: bool,
        ack: super::ack::AckPlan,
    ) -> Result<()> {
        let Some(permit) = permit else {
            return Ok(());
        };
        if permit.check().is_err()
            || self.agent.is_none()
            || self.dispatched_through >= through
            || !self
                .tools
                .send_context
                .lock()
                .unwrap()
                .has_pending_through(through)
        {
            return Ok(());
        }
        // Speech d1, his name or "send it" sent to Heimdall may close a question card at this wake (bridge/questions.rs).
        if for_heimdall { self.tools.spoke_to_heimdall(through); }
        // Who this wake carries, for `listen_to` (pipeline/listen_to.rs): Toby's own lines riding it, or a guest's.
        if speaker == agent::Speaker::Toby {
            self.toby_wake(source, through, text, observation);
            // Night 1115 (Toby 14 Nov 19:03, bug note 2026-11-14T11-58-47): his words woke or steered this run, so he is
            // talking to Heimdall: on a call its answer is spoken (after a pause in the others' talk, or at once with
            // the agent's `now`), not held silent. Before, only his address by name opened speech on a call.
            self.tools.speech_policy.addressed_wake();
        } else {
            self.tools.speech_policy.guest_woke();
        }
        self.expire_attachments(capture::host_now_ns());
        let mut images = vec![];
        let mut kept = vec![];
        let mut stamps = vec![];
        for (image, stamp) in std::mem::take(&mut self.attachment_batch)
            .into_iter()
            .zip(std::mem::take(&mut self.attachment_stamps))
        {
            if stamp.0 <= through {
                images.push(image);
            } else {
                kept.push(image);
                stamps.push(stamp);
            }
        }
        self.attachment_batch = kept;
        self.attachment_stamps = stamps;
        // The instant acknowledgement (pipeline/ack.rs), before the wake so the wake can say it was said.
        let later = ack == super::ack::AckPlan::Later;
        // ---- night1206 silentsend ---- his line steering his open turn: no sound of its own (pipeline/silent_send.rs).
        let steer = ack == super::ack::AckPlan::Silent(super::silent_send::TURN_STEER);
        // The island's arrow and dots wait for the same moment ("That is an animation, but also speech").
        if speaker == agent::Speaker::Toby && !self.settings.dry_run { self.hold_island(source); }
        let acked = speaker == agent::Speaker::Toby && self.instant_ack_with(source, through, observation, text, ack);
        let result = self
            .agent
            .as_ref()
            .context("agent stopped before send")?
            .wake_reserved(
                images,
                false,
                through,
                Some(observation.to_owned()),
                speaker,
                permit.clone(),
                (speaker == agent::Speaker::Toby && !steer).then(|| self.tools.speech_policy.mic_decision()),
            );
        if acked && (result.is_err() || permit.check().is_err()) {
            // The wake did not go out: its ack line is never told to a later one.
            self.tools.ack_said.lock().unwrap().take();
        }
        // ---- phone endpoint: a wake of Toby's that never went out ends its Mac turn (remote.rs) ----
        if speaker == agent::Speaker::Toby && (result.is_err() || permit.check().is_err()) { crate::remote::mac_turn_failed(); }
        if permit.check().is_ok() {
            result?;
            self.dispatched_through = self.dispatched_through.max(through);
            self.hotkeys.sent(capture::host_now_ns()); // the wake key just after confirms it (bug note 2026-11-21T20-13-04)
            self.pending_text.clear();
            // The line this run answers: the island's Stop labels it (pipeline/hotkeys.rs).
            self.tools.speech_policy.line_woke(observation);
            // speech-policy (night 3): a spoken wake went to the agent: the wake sound (bridge/speech_policy.rs).
            // Agent off sends nothing, so it stays quiet.
            // An acknowledgement already says it was sent: no second sound.
            // Decider v3, a wake sent before d1 answered: the sound waits for d1's line or its moment (pipeline/ack.rs).
            let deferred = later && speaker == agent::Speaker::Toby && !self.settings.dry_run
                && self.defer_ack(source, through, observation, text);
            // ---- night1206 silentsend ---- while his turn after a decider send is open the sound waits for its end; a
            // line that steers that turn has none of its own (pipeline/silent_send.rs).
            if !self.settings.dry_run && !acked && !deferred {
                if steer { self.tools.speech_policy.wake_skipped(super::silent_send::TURN_STEER); }
                else if self.tools.toby.turn_open() { self.wake_sound_after_turn(); }
                else { self.tools.speech_policy.wake_sent(capture::host_now_ns()); }
            }
            // The send arrow comes from the agent thread once the wake is actually delivered (bridge/).
        }
        Ok(())
    }
    pub(super) fn complete_send(&mut self, completed: CompletedSend) -> Result<()> {
        let preempted = completed
            .result
            .as_ref()
            .is_err_and(|e| e.to_string().contains("preempted"));
        if preempted {
            let job = &completed.job;
            let retry = job.explicit.is_none()
                && self.decider_eligible(&job.final_.source, &job.final_.observation.id)
                && job.permit.as_ref().is_some_and(|p| p.check().is_ok())
                && self.dispatched_through < job.snapshot.through
                && self
                    .tools
                    .send_context
                    .lock()
                    .unwrap()
                    .has_pending_through(job.snapshot.through);
            self.index.evidence.event(
                "send_decision_preempted", &job.final_.source,
                std::slice::from_ref(&job.final_.observation.id), job.final_.end,
                serde_json::json!({"through":job.snapshot.through,
                    "outcome":if retry {"retry"} else if job.explicit.is_some() {"already_sent"} else {"superseded_by_barrier"},
                    "prompt":completed.prompt,"latency_ms":job.admitted.elapsed().as_secs_f64()*1000.}),
            )?;
            if retry {
                // Same snapshot, sentence and permission; never reacquire authority
                // or append the observation again. Foreground lanes still win.
                self.inference()?.submit(completed.job)?;
                return Ok(());
            }
            // Finalize superseded/explicit rows too: no perpetual decision_pending
            // status, and the original explicit trigger remains in the journal.
        }
        let CompletedSend {
            job,
            result,
            prompt,
            tabs,
        } = completed;
        self.finish_send(job, Some(result), prompt, tabs, preempted)
    }

    /// None means admission skipped inference. Keep journaling, delivery and hotkeys
    /// on the ordinary completion path without inventing a prediction or an error.
    pub(super) fn finish_send(&mut self, job: PendingSend, result: Option<Answer>,
        prompt: Option<serde_json::Value>, tabs: Option<super::tab_switch::TabRound>, preempted: bool,
    ) -> Result<()> {
        let skipped = result.is_none();
        let PendingSend {
            final_,
            snapshot,
            explicit,
            permit,
            audio,
            admitted,
            steers,
            ..
        } = job;
        let AgentFinal {
            audio_error: _,
            observation,
            source,
            start,
            end,
            turn,
            audio_spans,
            forced,
            end_of_turn_probability,
            ..
        } = final_;
        let mut trigger = explicit;
        // Decider v3: the verdict, and the ack line it picked with its send (pipeline/ack.rs `AckPlan`).
        let mut decided_line: Option<Option<String>> = None;
        let mut d1_gate = None;
        // Toby's own line (mic, labelled Toby): while a question card is up, d1's verdict follows bridge/questions.rs.
        let card = if self.toby_line(&source, &observation.id) && snapshot.pending.iter().any(|t| t.seq == snapshot.through && t.speaker == "User") {
            self.tools.card_state(start, end)
        } else {
            crate::bridge::questions::CardState::None
        };
        let mut record = match result {
            None => {
                self.decisions += 1;
                d1_gate = Some(serde_json::json!({"gate":"not_user","stage":"before_inference"}));
                serde_json::json!({"schema":1,"inference_skipped":true})
            }
            Some(Ok((fitted, prediction))) => {
                self.tools
                    .send_context
                    .lock()
                    .unwrap()
                    .trim_history(&snapshot, fitted.dropped_turns);
                self.component_status("decision", None);
                self.decisions += 1;
                decided_line = Some(prediction.ack.clone());
                if trigger.is_none() {
                    let text = snapshot.pending.iter().find(|t| t.seq == snapshot.through).map_or("", |t| t.text.as_str());
                    // Night pass 1022: call and app-audio lines never wake by d1 alone; a near-tie sends
                    // (decide::send::d1_gate). Night 1115 (Toby 14 Nov 19:03): his lines get the same verdict in a call.
                    // His own line, or a listened guest's (listen_to.rs); never another voice on his microphone
                    // (mic_voice.rs).
                    let toby = self.decider_eligible(&source, &observation.id);
                    let argmax_send = prediction.choice == decide::send::Choice::Send;
                    use crate::bridge::questions::CardState;
                    // A listened guest's line (listen_to.rs) is never woken by d1, which learned only his wakes: the
                    // guest wakes by name or "send it", as before.
                    let guest = toby && !self.toby_line(&source, &observation.id);
                    let gate = if guest { decide::send::D1Gate::InCall } else { decide::send::d1_gate(toby, card == CardState::Answering, card == CardState::None,
                        &prediction.probabilities, argmax_send) };
                    trigger = match gate {
                        decide::send::D1Gate::Open => crate::bridge::questions::card_verdict(card, text, argmax_send,
                            prediction.probabilities.get("send").copied().unwrap_or(0.)),
                        decide::send::D1Gate::NearTie => Some(decide::send::Trigger::D1),
                        decide::send::D1Gate::NotUser | decide::send::D1Gate::InCall => None,
                    };
                    if gate != decide::send::D1Gate::Open {
                        d1_gate = Some(serde_json::json!({"gate":gate,"argmax_send":argmax_send,"near_tie":decide::send::NEAR_TIE}));
                    }
                    // Toby, 5 Nov 09:44 (the VM's background chat woke the agent): until the user's voice is known, only
                    // the wake name wakes; d1 alone never does, as no voice on the microphone is known to be theirs.
                    if trigger.is_some() && !self.user_voice_known() {
                        trigger = None;
                        d1_gate = Some(serde_json::json!({"gate":"no_user_voice","argmax_send":argmax_send}));
                    }
                }
                serde_json::json!({"schema":1,"prompt":fitted.request,"context_tokens":fitted.context_tokens,
                    "input_tokens":prediction.input_tokens,"probabilities":prediction.probabilities,"choice":prediction.choice,
                    "dropped_turns":fitted.dropped_turns,"pending_truncated":fitted.pending_truncated,"model_output":prediction.output,
                    "ack_line":prediction.ack})
            }
            Some(Err(e)) => {
                if !preempted {
                    self.errors += 1;
                    self.fail(&format!("Decision failed; transcript retained: {e}"));
                }
                serde_json::json!({"schema":1,"error":format!("{e:#}"),"prompt":prompt,"context":snapshot.turns,"pending":snapshot.pending})
            }
        };
        // ---- night1206 silentsend ---- his line within his open turn: d1's send or wait (an addition still forming)
        // steers that run; not_for_heimdall leaves it as before (pipeline/silent_send.rs).
        let steer = steers && explicit.is_none() && matches!(record["choice"].as_str(), Some("send" | "wait"));
        if steer { trigger = Some(decide::send::Trigger::OpenTurn); record["turn_hold"] = serde_json::json!("steer"); }
        // ---- end ----
        // Persona mode: the decider never wakes the agent (Toby, 25 Nov 07:39; `persona_on`); the line stays context.
        let persona_held = trigger.is_some() && self.persona_on();
        if persona_held { trigger = None; }
        let would_wake = trigger.is_some() && !self.own_audio(&source);
        // A tab-reading decider picked one of Ego Lite's tabs for his line: switched, with no agent turn (tab_switch.rs).
        let mut tab_switched = false;
        if let Some(round) = &tabs {
            // Only a line still waiting alone (no earlier speech riding the next wake, not already carried to the agent by
            // a name wake or cleared by a stop), with delivery authority, on his own line.
            let alone = snapshot.pending.len() == 1 && snapshot.pending[0].seq == snapshot.through;
            let still_pending = self.dispatched_through < snapshot.through
                && self.tools.send_context.lock().unwrap().has_pending_through(snapshot.through);
            if would_wake && explicit.is_none() && !steer && !self.settings.dry_run && alone && still_pending
                && permit.as_ref().is_some_and(|p| p.check().is_ok()) && self.toby_line(&source, &observation.id) {
                let (handled, evidence) = super::tab_switch::act(round, &super::tab_switch::EgoLite);
                tab_switched = handled;
                record["tab_switch"] = evidence;
            } else {
                record["tab_switch"] = serde_json::json!({"outcome":"not_acted","tabs":round.list.offered().len()});
            }
        }
        if tab_switched {
            // Handled: the line never rides a later wake.
            self.tools.send_context.lock().unwrap().handled(snapshot.through);
            self.dispatched_through = self.dispatched_through.max(snapshot.through);
            self.pending_text.clear();
        }
        record["trigger"] = serde_json::json!(trigger);
        let held_by_gate = d1_gate.as_ref().and_then(|g| g["gate"].as_str().map(str::to_owned)).filter(|g| g != "near_tie");
        if let Some(gate) = d1_gate { record["d1_gate"] = gate; }
        if card != crate::bridge::questions::CardState::None { record["question_card"] = serde_json::json!(format!("{card:?}").to_lowercase()); }
        record["outcome"] = serde_json::json!(if tab_switched {
            "tab_switched"
        } else if would_wake {
            "send"
        } else if persona_held {
            "held_persona"
        } else if skipped {
            "held_not_user"
        } else if let (Some(gate), true) = (held_by_gate.as_deref(), record["choice"] == "send") {
            // Night pass 1022: d1 said send, the gate kept it as context.
            match gate { "not_user" => "held_not_user", "no_user_voice" => "held_no_user_voice", _ => "held_in_call" }
        } else if trigger.is_none() && record["choice"] == "send" {
            // d1 sent a filler while a question card was up: held (bridge/questions.rs).
            "filler_held"
        } else {
            record["choice"].as_str().unwrap_or("wait")
        });
        // ---- night1206 silentsend ---- d1's send of his own line opens his turn (pipeline/silent_send.rs).
        let opens_turn = would_wake && explicit.is_none() && !steer && !tab_switched && self.opens_turn(&source, &observation.id, end);
        if opens_turn { record["turn_hold"] = serde_json::json!("opened"); }
        record["latency_ms"] = serde_json::json!(admitted.elapsed().as_secs_f64() * 1000.);
        if !self.replay { crate::latency::decided(&turn.id, record["trigger"].as_str()); } // Latency map (lab/latency).
        // Dispatch to the agent FIRST so SQLite evidence/zstd/journal writes never sit on the
        // voice_end -> request critical path. Persistence still completes immediately after dispatch
        // (even on dispatch error) so archive/journal row parity and crash safety are preserved.
        let mut dispatch_result = Ok(());
        if would_wake && explicit.is_none() && !tab_switched {
            // d1 sent it: for Heimdall, so it may close a card (bridge/questions.rs).
            let speaker = if self.toby_line(&source, &observation.id) { agent::Speaker::Toby } else { agent::Speaker::Other };
            let ack = if steer {
                // ---- night1206 silentsend ---- its wake drops no line waiting for the turn's end (bridge/hold.rs).
                self.tools.toby.mark_steer(snapshot.through);
                super::ack::AckPlan::Silent(super::silent_send::TURN_STEER)
            } else {
                self.ack_plan_for(decided_line.as_ref().map(Option::as_deref), &observation.text)
            };
            // His words: the run may answer aloud on a call (`dispatch_pending`).
            // ---- night1206 silentsend ---- the agent starts now; nothing is heard until his turn has really ended.
            if opens_turn { self.tools.toby.open_turn(); }
            dispatch_result = self.dispatch_pending(&source, &observation.text, snapshot.through, &turn.id, speaker, permit, true, ack);
            if opens_turn && self.dispatched_through < snapshot.through { self.tools.toby.close_turn("its send did not go out"); }
        }
        record["audio"] = audio;
        self.index.evidence.event(
            "send_decision",
            &source,
            std::slice::from_ref(&observation.id),
            end,
            record.clone(),
        )?;
        record["would_wake"] = serde_json::json!(would_wake);
        record["given_to_agent"] = serde_json::json!(true);
        if !audio_spans.is_empty() {
            record["agent_audio_spans"] = serde_json::json!(audio_spans);
        }
        self.index.decision(&observation.id, &record)?;
        // ---- t3native: journal (verdict) ----
        #[cfg(feature = "relay-only")]
        heimdall_journal::hook::verdict_at(&observation.id, &record, observation.timestamp_ms, end.saturating_sub(start));
        // 16 Nov: the chat (Mac panel and phone) shows his line now, not when the agent's answer is written.
        crate::chat_history::voice_decided(agent::now_ms());
        // His line to someone else makes the call audio around it a live conversation (night 1115, `call_line`). Any
        // line of his that did not wake Heimdall counts, not only `not_for_heimdall`: short talk with an unnamed friend
        // is often `wait` (night 1115 review S2). A stream with him silent, or talking only to Heimdall, stays app audio.
        if !would_wake && record["choice"] != "send" && self.toby_line(&source, &observation.id) {
            self.tools.speech_policy.toby_talked_to_others(end);
        }
        // 13 Nov: the decider's verdict on a line from the phone's live microphone, in the log (no words).
        if self.phone_source(&source) {
            let send = record["probabilities"]["send"].as_f64().map_or("-".to_owned(), |p| format!("{p:.2}"));
            eprintln!("phone mic: line {} decider {} (send {send}, trigger {}): {}", observation.id, record["choice"].as_str().unwrap_or("none"),
                record["trigger"].as_str().unwrap_or("none"), record["outcome"].as_str().unwrap_or("?"));
        }
        // ⌃⌘\ and ⌃⌘' label what V5 saw for this line (hotkeys.rs).
        self.hotkey_decided(&source, &snapshot, &observation.id, &record);
        crate::diagnostics::event_stream(&serde_json::json!({"event":"final","dry_run":self.settings.dry_run,"id":observation.id,"source":observation.source,"speaker":observation.speaker,"text":observation.text,"forced":forced,"end_of_turn_probability":end_of_turn_probability,"decision":record,"would_wake":would_wake}));
        if explicit.is_some() {
            // Decider v3: these words already woke the agent (his name, "send it", a drop or a guest); d1's verdict
            // picks their ack, or nothing (pipeline/ack.rs `late_ack`).
            self.late_ack(snapshot.through, decided_line.as_ref().map(Option::as_deref));
        }
        dispatch_result?;
        // Decider V5 learned three jobs (wake, suggest, screen commands): no fixed-command or end-of-turn reply-line
        // question follows the send any more (29 Oct). Suggest asks V5 next (pipeline/suggest.rs).
        if !preempted && !skipped {
            let _ = (&source, &snapshot, &record);
        }
        // A turn of his that woke Heimdall, outside a call, with Heimdall silent since it began, is a sample of the
        // user's voice for barge-in (pipeline/heimdall_voice.rs `UserVoice`).
        let in_call = self.in_call_at(end);
        let heimdall_heard = self.tools.heimdall_speaking() || self.tools.send_context.lock().unwrap().finished_ns.is_some_and(|f| f >= start);
        // Speaker identity across microphones (heimdall_voice.rs `UserVoice`): his print is never widened on voice
        // alone. Support besides the voice: he addressed Heimdall by name, d1 sent it, and no app was talking around it
        // (playback can say "Heimdall" too).
        let device = self.sources.get(&source).map(|i| i.label.clone()).unwrap_or_default();
        let support = if record["choice"] == "send" && decide::send::addressed_by_name(&observation.text) && !self.app_audible(start, end) {
            heimdall_voice::Support::Addressed
        } else {
            heimdall_voice::Support::Voice
        };
        // Once identified, only learn from the exact clean window we
        // scored. Re-embedding the middle of a whole turn could teach the
        // bank a guest, even after the final vetoed a mixed line.
        let sample = self.take_voice_sample(&source, &observation.id);
        if self.voice_judged(&source) && !in_call && !heimdall_heard
            && !self.heimdall_voice.user_pending && !self.app_audible(start, end) {
            let mine = self.toby_line(&source, &observation.id);
            if would_wake && mine {
                let how = heimdall_voice::Sample::Wake { device, support };
                if !self.heimdall_voice.user.identified() {
                    self.user_voice_heard(&turn.audio.samples, how);
                } else if let Some((heimdall_voice::MicVoice::Owner, e)) = sample {
                    self.user_voice_embedded(Ok(e), how);
                }
            } else if !mine && self.user_source(&source) && support == heimdall_voice::Support::Addressed
                && heimdall_voice::personal_device(&device)
                && !matches!(self.line_voice(&observation.id), Some(super::mic_voice::Line::Guest(_))) {
                if let Some((heimdall_voice::MicVoice::Unknown | heimdall_voice::MicVoice::Unverified, e)) = sample {
                    self.user_voice_embedded(Ok(e), heimdall_voice::Sample::Held { device });
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "send_worker_tests/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "send_worker_tests/admission_tests.rs"]
mod admission_tests;

#[cfg(test)]
#[path = "send_worker_tests/watchdog_tests.rs"]
mod watchdog_tests;
#[cfg(test)]
#[path = "send_worker_tests/decider_swap_tests.rs"]
mod decider_swap_tests;
#[cfg(test)]
#[path = "send_worker_tests/bounded_foreground_tests.rs"]
mod bounded_foreground_tests;

#[cfg(test)]
mod engine_v1_tests {
    use super::*;
    use crate::pipeline::plumbing_tests::{rig, turn, Detect};
    use decide::precision::{DeciderModel, Pick, Precision};
    use serde_json::{json, Value};
    use std::sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Mutex,
    };
    use std::time::Duration;

    struct FakeTransport {
        active: Arc<AtomicBool>,
        current: Arc<Mutex<String>>,
        reply: Arc<Mutex<Result<Value>>>,
        chunks: Arc<Mutex<Vec<Value>>>,
        invalidations: Arc<Mutex<Vec<String>>>,
        calls: Arc<AtomicUsize>,
    }

    impl decide::engine::ExternalTransport for FakeTransport {
        fn is_active(&self) -> bool {
            self.active.load(Ordering::Acquire)
        }
        fn current_id(&self) -> String {
            self.current.lock().unwrap().clone()
        }
        fn request(
            &self,
            _data: Value,
            _timeout: Duration,
            cancelled: &dyn Fn() -> bool,
            chunk: &mut dyn FnMut(Value) -> Result<()>,
        ) -> Result<Value> {
            self.calls.fetch_add(1, Ordering::AcqRel);
            for c in self.chunks.lock().unwrap().clone() {
                if cancelled() {
                    anyhow::bail!("cancelled");
                }
                chunk(c)?;
            }
            if cancelled() {
                anyhow::bail!("cancelled");
            }
            match &*self.reply.lock().unwrap() {
                Ok(v) => Ok(v.clone()),
                Err(e) => Err(anyhow::anyhow!("{e:#}")),
            }
        }
        fn invalidate(&self, reason: &str) {
            self.invalidations.lock().unwrap().push(reason.to_owned());
        }
    }

    struct FakeSelector {
        revision: AtomicU64,
        active: Arc<AtomicBool>,
        current: Arc<Mutex<String>>,
        builtin: Mutex<Option<(String, Value)>>,
        transport: Arc<FakeTransport>,
    }

    impl FakeSelector {
        fn external(id: &str, reply: Result<Value>) -> Arc<Self> {
            let active = Arc::new(AtomicBool::new(true));
            let current = Arc::new(Mutex::new(id.to_owned()));
            let transport = Arc::new(FakeTransport {
                active: active.clone(),
                current: current.clone(),
                reply: Arc::new(Mutex::new(reply)),
                chunks: Arc::new(Mutex::new(Vec::new())),
                invalidations: Arc::new(Mutex::new(Vec::new())),
                calls: Arc::new(AtomicUsize::new(0)),
            });
            Arc::new(Self {
                revision: AtomicU64::new(1),
                active,
                current,
                builtin: Mutex::new(None),
                transport,
            })
        }
        fn switch_to_builtin(&self, id: &str, defaults: Value) {
            self.active.store(false, Ordering::Release);
            *self.current.lock().unwrap() = format!("pkg:builtin.{id}");
            *self.builtin.lock().unwrap() = Some((id.to_owned(), defaults));
            self.revision.fetch_add(1, Ordering::AcqRel);
        }
        fn switch_to_legacy(&self) {
            self.active.store(false, Ordering::Release);
            *self.current.lock().unwrap() = "legacy".to_owned();
            *self.builtin.lock().unwrap() = None;
            self.revision.fetch_add(1, Ordering::AcqRel);
        }
        fn switch_to_external(&self, id: &str) {
            *self.builtin.lock().unwrap() = None;
            *self.current.lock().unwrap() = id.to_owned();
            self.active.store(true, Ordering::Release);
            self.revision.fetch_add(1, Ordering::AcqRel);
        }
    }

    impl EngineSelector for FakeSelector {
        fn revision(&self) -> u64 {
            self.revision.load(Ordering::Acquire)
        }
        fn active(&self) -> bool {
            self.active.load(Ordering::Acquire)
        }
        fn current(&self) -> String {
            self.current.lock().unwrap().clone()
        }
        fn builtin(&self) -> Option<(String, Value)> {
            self.builtin.lock().unwrap().clone()
        }
        fn transport(&self) -> Arc<dyn decide::engine::ExternalTransport> {
            self.transport.clone()
        }
    }

    fn pump_until(app: &mut Pipeline, mut done: impl FnMut(&Pipeline) -> bool) {
        let until = Instant::now() + Duration::from_secs(10);
        while !done(app) {
            let event = app
                .internal
                .1
                .recv_timeout(until.saturating_duration_since(Instant::now()))
                .expect("send_worker stalled");
            app.internal(event).unwrap();
        }
    }

    /// When an external decider is active at startup, `send_worker` answers send decisions through
    /// the external engine, preserves all host safety gates, and NEVER loads the heavyweight legacy engine.
    #[test]
    fn external_active_avoids_loading_heavyweight_legacy_engine_and_preserves_safety_gates() {
        let (_temp, mut app, mic) = rig(false);
        app.hooks.no_user_voice = true;
        let legacy_loads = Arc::new(AtomicUsize::new(0));
        let loads = legacy_loads.clone();
        let selector = FakeSelector::external(
            "pkg:example.custom",
            Ok(json!({
                "task": "send",
                "choice": "send",
                "probabilities": {"send": 0.9, "wait": 0.05, "not_for_heimdall": 0.05},
                "ack": "on_it",
                "input_tokens": 18
            })),
        );
        *selector.transport.chunks.lock().unwrap() = vec![
            json!({"stage": "score", "progress": 0.5, "partial_choice": "send"}),
        ];
        app.send_worker = Some(
            InferenceOwner::supervised_with_selector(
                app.internal.0.clone(),
                Arc::new(crate::pipeline::decider_swap::Choice::new(Pick::DEFAULT)),
                Arc::new(move || {
                    loads.fetch_add(1, Ordering::AcqRel);
                    anyhow::bail!("legacy MLX must not load while external is active")
                }),
                request_deadline,
                owner_pause,
                selector.clone(),
            )
            .unwrap(),
        );

        turn(
            &mut app,
            &mic,
            10_000_000_000,
            "Please check the status of the build",
            Detect::Final,
            0,
            None,
            0,
            |_| {},
        );
        pump_until(&mut app, |p| p.decisions >= 1);
        assert_eq!(legacy_loads.load(Ordering::Acquire), 0, "legacy engine was never loaded");
        assert_eq!(selector.transport.calls.load(Ordering::Acquire), 1);
        assert_eq!(app.decider_phase, crate::pipeline::decider::Phase::Ready);
        let records = app.index.evidence.records().unwrap();
        let send = records
            .iter()
            .find(|r| r.kind == "send_decision")
            .expect("send_decision recorded");
        assert_eq!(send.payload["choice"], "send");
        assert_eq!(send.payload["outcome"], "held_no_user_voice", "host safety gate still holds unknown-voice wakes");
        assert_eq!(send.payload["ack_line"], "en_on_it");
        assert_eq!(send.payload["model_output"]["backend"], "external");
        assert_eq!(send.payload["model_output"]["chunks"], 1);
    }

    /// Switching between external, first-party builtin `v8`, builtin `v9`, and `legacy` happens on
    /// the live owner thread without restart, without overwriting legacy settings, and without
    /// loading legacy while external is active.
    #[test]
    fn runtime_switching_between_external_v8_v9_and_legacy_works_without_restart() {
        let (_temp, mut app, _) = rig(false);
        let choice = Arc::new(crate::pipeline::decider_swap::Choice::new(Pick::new(DeciderModel::V9, Precision::Int8)));
        let loaded_picks: Arc<Mutex<Vec<(Pick, Option<bool>)>>> = Default::default();
        let seen = loaded_picks.clone();
        let loader_choice = choice.clone();
        let selector = FakeSelector::external(
            "pkg:example.ext",
            Ok(json!({
                "choice": "wait",
                "probabilities": {"send": 0.1, "wait": 0.8, "not_for_heimdall": 0.1}
            })),
        );
        app.send_worker = Some(
            InferenceOwner::supervised_with_selector(
                app.internal.0.clone(),
                choice.clone(),
                Arc::new(move || {
                    seen.lock().unwrap().push(loader_choice.effective_chosen());
                    anyhow::bail!("no model weights in unit test")
                }),
                request_deadline,
                owner_pause,
                selector.clone(),
            )
            .unwrap(),
        );

        let sync = |app: &mut Pipeline| {
            let done = Arc::new(AtomicBool::new(false));
            let mark = done.clone();
            app.send_worker
                .as_ref()
                .unwrap()
                .sync_engine(move |_| {
                    mark.store(true, Ordering::Release);
                    Ok(())
                })
                .unwrap();
            pump_until(app, |_| done.load(Ordering::Acquire));
        };

        // 1. Start external -> zero native loads.
        sync(&mut app);
        assert!(loaded_picks.lock().unwrap().is_empty());
        assert_eq!(choice.chosen(), Pick::new(DeciderModel::V9, Precision::Int8));

        // 2. Switch to builtin V8 -> native loader targets V8 4-bit; legacy setting untouched.
        selector.switch_to_builtin("v8", json!({"precision": "4bit", "warm_up": false}));
        sync(&mut app);
        assert_eq!(
            *loaded_picks.lock().unwrap(),
            [(Pick::new(DeciderModel::V8, Precision::Int4), Some(false))]
        );
        assert_eq!(choice.chosen(), Pick::new(DeciderModel::V9, Precision::Int8), "legacy setting preserved");

        // 3. Switch to builtin V9 -> native loader targets V9 with local warm_up default.
        selector.switch_to_builtin("v9", json!({"warm_up": true}));
        sync(&mut app);
        assert_eq!(
            loaded_picks.lock().unwrap().last().copied(),
            Some((Pick::new(DeciderModel::V9, Precision::Int8), Some(true)))
        );

        // 4. Switch back to legacy -> override cleared, native loader uses legacy setting.
        selector.switch_to_legacy();
        sync(&mut app);
        assert_eq!(
            loaded_picks.lock().unwrap().last().copied(),
            Some((Pick::new(DeciderModel::V9, Precision::Int8), None))
        );
        assert_eq!(choice.override_pick(), None);

        // 5. Switch back to external -> no further native load.
        let count_before = loaded_picks.lock().unwrap().len();
        selector.switch_to_external("pkg:example.ext2");
        sync(&mut app);
        assert_eq!(loaded_picks.lock().unwrap().len(), count_before);
    }

    /// An owner state on the test thread with a loader that always fails and records the pick it was asked for.
    fn bare_owner(
        selector: Arc<FakeSelector>,
        pause: Option<std::time::Instant>,
    ) -> (OwnerState, Arc<Mutex<Vec<(Pick, Option<bool>)>>>, crossbeam_channel::Receiver<Internal>) {
        let choice = Arc::new(crate::pipeline::decider_swap::Choice::new(Pick::new(DeciderModel::V9, Precision::Int8)));
        let asked: Arc<Mutex<Vec<(Pick, Option<bool>)>>> = Default::default();
        let seen = asked.clone();
        let loader_choice = choice.clone();
        let (events, events_rx) = crossbeam_channel::unbounded();
        let state = OwnerState {
            decider: None,
            load: Arc::new(move || -> Result<decide::LocalDecider> {
                seen.lock().unwrap().push(loader_choice.effective_chosen());
                anyhow::bail!("no model weights in unit test")
            }),
            loading: Arc::new(AtomicBool::new(false)),
            retry: pause,
            pause,
            failures: 0,
            events,
            urgent: Arc::new(AtomicUsize::new(0)),
            stop: Arc::new(AtomicBool::new(false)),
            errors: 0,
            loads: Arc::new(AtomicUsize::new(0)),
            recovering: pause.is_some(),
            alive: Arc::new(AtomicUsize::new(1)),
            choice,
            selector,
            seen_revision: 0,
            active_target: None,
        };
        (state, asked, events_rx)
    }

    /// Campaign-7 regression: a builtin load that failed left no decider but a 10 s backoff, and switching to legacy
    /// skipped its reset because nothing was held, so legacy never loaded. A switch forgets the old target's backoff.
    #[test]
    fn switching_to_legacy_after_a_failed_builtin_load_loads_legacy_now() {
        let selector = FakeSelector::external("pkg:example.ext", Ok(json!({})));
        selector.switch_to_builtin("v9", json!({"warm_up": true}));
        let (mut state, asked, _events) = bare_owner(selector.clone(), None);

        assert!(state.decider().is_err());
        assert_eq!(*asked.lock().unwrap(), [(Pick::new(DeciderModel::V9, Precision::Int8), Some(true))]);
        assert!(state.retry.is_some(), "the failed builtin load backs off");
        // Within the backoff the same target does not load again.
        assert!(state.decider().is_err());
        assert_eq!(asked.lock().unwrap().len(), 1);

        selector.switch_to_legacy();
        assert!(state.decider().is_err());
        assert_eq!(
            asked.lock().unwrap().last().copied(),
            Some((Pick::new(DeciderModel::V9, Precision::Int8), None)),
            "legacy loads at once with the legacy setting and no builtin warm-up override"
        );
        assert_eq!(asked.lock().unwrap().len(), 2);
        assert_eq!(state.choice.override_pick(), None);
    }

    /// A replacement owner started under a watchdog pause (`owner_pause`) keeps that pause through target switches:
    /// switching to a builtin profile or to legacy must not load before it ends.
    #[test]
    fn a_target_switch_never_shortens_a_replacement_owners_pause() {
        let selector = FakeSelector::external("pkg:example.ext", Ok(json!({})));
        selector.switch_to_builtin("v9", json!({}));
        let paused_until = std::time::Instant::now() + Duration::from_secs(300);
        let (mut state, asked, _events) = bare_owner(selector.clone(), Some(paused_until));

        let err = state.decider().err().expect("paused owner does not load").to_string();
        assert!(err.contains("next try"), "{err}");
        selector.switch_to_builtin("v8", json!({"precision": "4bit"}));
        assert!(state.decider().is_err());
        selector.switch_to_legacy();
        assert!(state.decider().is_err());
        assert!(asked.lock().unwrap().is_empty(), "no load during the watchdog pause");
        assert_eq!(state.retry, Some(paused_until));
    }

    /// A replacement owner under a watchdog pause that is switched to an external engine fails at once: no engine
    /// request and no native load. When the pause ends the external engine answers normally, and its native fallback
    /// still loads no copy past the stuck-owner bound.
    #[test]
    fn an_external_switch_during_a_watchdog_pause_fails_at_once_then_recovers() {
        let selector = FakeSelector::external(
            "pkg:example.ext",
            Ok(json!({
                "task": "send",
                "choice": "send",
                "probabilities": {"send": 0.9, "wait": 0.05, "not_for_heimdall": 0.05},
                "ack": "on_it",
                "input_tokens": 18
            })),
        );
        selector.switch_to_legacy();
        let paused_until = std::time::Instant::now() + Duration::from_secs(300);
        let (mut state, asked, _events) = bare_owner(selector.clone(), Some(paused_until));
        assert!(state.decider().is_err(), "legacy waits out the pause");

        selector.switch_to_external("pkg:example.ext");
        let err = state.decider().err().expect("paused owner does not start the external engine").to_string();
        assert!(err.contains("next try"), "{err}");
        assert!(state.decider.is_none());
        assert_eq!(selector.transport.calls.load(Ordering::Acquire), 0, "no engine request during the pause");
        assert!(asked.lock().unwrap().is_empty(), "no native load during the pause");
        assert_eq!(state.choice.chosen(), Pick::new(DeciderModel::V9, Precision::Int8), "legacy setting untouched");

        // The pause ends: the next request reaches the external engine, with no native load.
        state.pause = Some(std::time::Instant::now());
        let mut conv = decide::send::Conversation::default();
        conv.append("User", "Check the logs", true);
        let decided = state
            .decider()
            .expect("external engine starts once the pause is over")
            .send_decision_interruptible(&conv.snapshot(), &AtomicUsize::new(0))
            .map(|_| ())
            .map_err(|e| format!("{e:#}"));
        assert_eq!(decided, Ok(()));
        assert_eq!(selector.transport.calls.load(Ordering::Acquire), 1);
        assert!(asked.lock().unwrap().is_empty());

        // A failing engine falls back to native, but not past the stuck-owner bound.
        *selector.transport.reply.lock().unwrap() = Err(anyhow::anyhow!("process exited"));
        state.alive.store(MAX_OWNERS + 1, Ordering::Release);
        let failed = state
            .decider()
            .unwrap()
            .send_decision_interruptible(&conv.snapshot(), &AtomicUsize::new(0));
        assert!(failed.is_err());
        assert!(asked.lock().unwrap().is_empty(), "no native copy past the stuck-owner bound");
        assert!(!state.loading.load(Ordering::Acquire));

        // Below the bound the same failure falls back to the native loader.
        state.alive.store(1, Ordering::Release);
        let _ = state
            .decider()
            .unwrap()
            .send_decision_interruptible(&conv.snapshot(), &AtomicUsize::new(0));
        assert_eq!(asked.lock().unwrap().len(), 1, "native fallback runs once the bound allows it");
    }

    /// Invalid external output triggers `invalidate(Decider, "invalid_decider_output")` and attempts
    /// lazy legacy fallback on the same request; preemption cancels without invalidation or fallback.
    #[test]
    fn invalid_output_invalidates_and_falls_back_while_preemption_never_falls_back() {
        let (_temp, mut app, _) = rig(false);
        let legacy_loads = Arc::new(AtomicUsize::new(0));
        let loads = legacy_loads.clone();
        let selector = FakeSelector::external(
            "pkg:example.bad",
            Ok(json!({"choice": "send", "probabilities": {"send": 0.9, "wait": 0.9, "not_for_heimdall": 0.9}})),
        );
        app.send_worker = Some(
            InferenceOwner::supervised_with_selector(
                app.internal.0.clone(),
                Arc::new(crate::pipeline::decider_swap::Choice::new(Pick::DEFAULT)),
                Arc::new(move || {
                    loads.fetch_add(1, Ordering::AcqRel);
                    anyhow::bail!("no legacy model in test")
                }),
                request_deadline,
                owner_pause,
                selector.clone(),
            )
            .unwrap(),
        );

        // First: preempted request -> no fallback, no invalidation.
        let preempted = Arc::new(AtomicBool::new(false));
        let flag = preempted.clone();
        app.send_worker
            .as_ref()
            .unwrap()
            .request(
                1,
                20,
                |state| {
                    let mut c = decide::send::Conversation::default();
                    c.append("User", "Hold on", true);
                    let urgent = AtomicUsize::new(1);
                    state
                        .decider()
                        .and_then(|d| d.send_decision_interruptible(&c.snapshot(), &urgent))
                        .is_err_and(|e| e.to_string().contains("preempted"))
                },
                move |_, was_preempted| {
                    flag.store(was_preempted, Ordering::Release);
                    Ok(())
                },
            )
            .unwrap();
        pump_until(&mut app, |_| preempted.load(Ordering::Acquire));
        assert_eq!(legacy_loads.load(Ordering::Acquire), 0);
        assert!(selector.transport.invalidations.lock().unwrap().is_empty());

        // Second: non-cancelled invalid output -> invalidate + lazy legacy fallback attempted.
        let done = Arc::new(AtomicBool::new(false));
        let flag = done.clone();
        app.send_worker
            .as_ref()
            .unwrap()
            .request(
                1,
                20,
                |state| {
                    let mut c = decide::send::Conversation::default();
                    c.append("User", "Check that", true);
                    let urgent = AtomicUsize::new(0);
                    state
                        .decider()
                        .and_then(|d| d.send_decision_interruptible(&c.snapshot(), &urgent))
                        .is_err()
                },
                move |_, failed| {
                    assert!(failed);
                    flag.store(true, Ordering::Release);
                    Ok(())
                },
            )
            .unwrap();
        pump_until(&mut app, |_| done.load(Ordering::Acquire));
        assert_eq!(legacy_loads.load(Ordering::Acquire), 1);
        assert_eq!(
            *selector.transport.invalidations.lock().unwrap(),
            [decide::engine::REASON_INVALID_OUTPUT]
        );
    }
}
