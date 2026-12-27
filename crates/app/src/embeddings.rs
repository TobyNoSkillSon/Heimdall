//! Search indexing (embedding scheme v2, the only index since 9 Dec), outside the capture/pipeline threads: the live
//! tick and the conductor's ops. The old chunk index's passes are gone (Toby, 9 Dec 01:18: "we are keeping the new
//! way, so we can get rid of the old indexes").
use anyhow::Result;
use heimdall_archive::{embedding::Service, timeline};
use std::{path::{Path,PathBuf}, sync::{Arc,Mutex,Condvar}, time::Duration};
mod sleep;
mod optional;
pub(crate) use optional::{archive_command, available, KEYWORD_ONLY};

/// Background indexing runs only while Toby's sleep is confirmed (Toby, 14 Dec 20:52), on his Mac's personal and T3
/// builds: the v2 live tick and every op (history projection, backfill, the conductor's ops), the start-up and settings
/// apply that start them, and the compactor's timeline catch-up. Searches and lookups never ask. The public edition
/// indexes as before. `root` is the archive (`<data>/archive`); the grants are `<data>/night/indexing-sleep.json` and
/// the paired Library's `asleep.json` (`embeddings/sleep.rs`, docs/personal/indexing-sleep.md).
pub(crate) fn background_index_allowed(root: &Path) -> bool {
    if crate::edition::PUBLIC { return true; }
    root.parent().is_some_and(|data| sleep::verdict(data).is_ok())
}
/// Toby is awake: withdraws the Mac grant and the Library's at once, or as soon as the grant writer releases its lock;
/// never blocks the caller. `data` is the app's data folder (the archive's parent).
#[cfg_attr(not(test), allow(dead_code))] // the voice hook calls it
pub(crate) fn revoke_indexing_sleep(data: &Path) { sleep::revoke(data) }

pub struct Jobs {
    stop:Arc<(Mutex<bool>,Condvar)>,
    thread:Option<std::thread::JoinHandle<()>>,
    status:Arc<Mutex<Option<String>>>,
    search:Arc<std::sync::atomic::AtomicU8>,
}
/// Whether memory search runs here (Setup's row, `setup_ready::memory_row`).
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum Search {
    /// Nothing embedded yet this run.
    NotYet,
    /// The worker loaded and embedded.
    Running,
    /// The worker refused to load: too little free memory (`embedding::ADMISSION_GIB`; VM run 5 Nov 05:43, a 16 GB Mac).
    NoMemory,
}
/// Indexing gives way: Arsenal asked for room, or another job holds the night pass's GPU lock (bug note
/// 2026-12-13T04-05-43). The model is unloaded and indexing waits; it catches up after the release. Searches the agent
/// asks for are not background work and still run.
fn background_yield() -> bool {
    speak::compute_flag::yield_asked() || crate::gpu_lock::held()
}
/// A worker's refusal for memory, as it words it (`embedding/worker.py`, `Worker.swift`).
pub(crate) fn memory_refusal(cause:&str)->bool {cause.contains("admission needs")}
impl Jobs {
    pub fn start(root:PathBuf,service:Arc<Service>,floor:Arc<std::sync::atomic::AtomicU64>) -> Result<Self> {
        let stop=Arc::new((Mutex::new(false),Condvar::new()));let state=stop.clone();
        let status=Arc::new(Mutex::new(None));let report=status.clone();
        let search=Arc::new(std::sync::atomic::AtomicU8::new(0));let seen=search.clone();
        let mark=move|s:Search| seen.store(s as u8,std::sync::atomic::Ordering::Release);
        wakers().lock().unwrap().push(Arc::downgrade(&stop)); // ---- embedding v2 ---- a published block wakes the loop
        let thread=std::thread::Builder::new().name("heimdall-embeddings".into()).spawn(move|| {
            let _=heimdall_night::gate::background_thread();
            let mut v2=V2::new(root.clone());
            loop {
                let alive=|| !*state.0.lock().unwrap() && crate::archive::free_bytes(&root).is_ok_and(|n|n>floor.load(std::sync::atomic::Ordering::Acquire)+16*1024*1024);
                // Toby's confirmed sleep (embeddings/sleep.rs), asked first on every turn, also while indexing yields, waits
                // or has nothing to do: input since the confirmation withdraws both grants within one tick.
                let asleep=v2.allowed();
                // Stay dormant until the downloader has verified every file. No worker, index or retries.
                if !available() {
                    v2.pause(&service);
                    *report.lock().unwrap() = None;
                    mark(Search::NotYet);
                    if rest(&state, V2_TICK, &v2, asleep) { break; }
                    continue;
                }
                // arsenal-yield (docs/personal/arsenal-yield.md): while a job asks Heimdall for room, the indexer's model is
                // unloaded and indexing waits; it catches up after the release.
                if !*state.0.lock().unwrap() && background_yield() {
                    if let Ok(mut provider)=service.0.try_lock() {if provider.running() {provider.unload();}}
                    if rest(&state,Duration::from_secs(2),&v2,asleep) {break;}
                    continue;
                }
                // Awake (no confirmed sleep): nothing indexes and nothing starts; the worker indexing loaded is unloaded,
                // a search's stays. The queue, the cursors and a pending op wait in the archive for the next sleep.
                if !*state.0.lock().unwrap() && !asleep {
                    v2.pause(&service);
                    *report.lock().unwrap()=None;
                    if rest(&state,V2_TICK,&v2,false) {break;}
                    continue;
                }
                // v2 on (T_cut set): the live tick, then a slice of a pending op. Dark (the in-memory media gate held it
                // off), a pending op still runs alone; nothing else indexes.
                if !*state.0.lock().unwrap() {
                    v2.refresh(&service);
                    if v2.on() {
                        let turn=v2.turn(&service,&alive);
                        if turn==Turn::Busy {mark(Search::Running);}
                        // An outage (worker down or not answering) reads as the model; an item v2 retires never does.
                        let cause=v2.outage_cause.clone();
                        if cause.as_deref().is_some_and(memory_refusal) {mark(Search::NoMemory);}
                        *report.lock().unwrap()=v2_health(turn,cause.as_deref());
                        let wait=match turn {Turn::Busy=>V2_BUSY_WAIT,Turn::Idle=>V2_TICK,Turn::Outage=>V2_OUTAGE_WAIT};
                        if rest(&state,wait,&v2,true) {break;}
                        continue;
                    }
                    *report.lock().unwrap()=Some(DARK.into());
                    // A slice cut short by `alive()` (disk under its floor) also reads as running: that waits 30 s below
                    // instead of spinning at 10 Hz (review, 8 Dec).
                    if v2.op.is_some() && v2.turn(&service,&alive)==Turn::Busy && alive() {
                        if rest(&state,V2_BUSY_WAIT,&v2,true) {break;}
                        continue;
                    }
                }
                if rest(&state,Duration::from_secs(30),&v2,asleep) {break;}
            }
            v2.shutdown(); // held pieces and open runs flush at a clean stop
            if let Ok(mut provider)=service.0.lock() {provider.unload();}
        })?;
        Ok(Self{stop,thread:Some(thread),status,search})
    }
    pub fn status(&self)->Option<String> {self.status.lock().unwrap().clone()}
    pub fn search(&self)->Search {
        match self.search.load(std::sync::atomic::Ordering::Acquire) {1=>Search::Running,2=>Search::NoMemory,_=>Search::NotYet}
    }
}
impl Drop for Jobs {
    fn drop(&mut self) {
        *self.stop.0.lock().unwrap()=true;self.stop.1.notify_all();
        if let Some(thread)=self.thread.take() {let _=thread.join();}
    }
}

// ---- embedding v2 ---- (lab/embedding-map-1207/SPEC.md; docs/embedding-v2.md)
use heimdall_archive::embed_v2::{self, control, Embedder as _};
/// Live v2 ticks while idle, and the pause between op slices while work remains.
const V2_TICK: Duration = Duration::from_secs(5);
const V2_BUSY_WAIT: Duration = Duration::from_millis(100);
/// After a worker outage (memory pause, worker not starting): the old loop's 30 s, not a spin (review finding 2).
const V2_OUTAGE_WAIT: Duration = Duration::from_secs(30);
/// What one v2 turn asks of the loop: come back at once, at the normal tick, or after an outage pause.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Turn { Busy, Idle, Outage }
/// What the menu says while v2 is not on (the media gate or the night check held the flip off).
const DARK: &str = "Search indexing is off.";
/// Search health while v2 runs: an outage reads by its cause (a memory pause as a pause); a busy or idle turn is healthy.
/// Whether the live burst may send another batch.
fn live_more(alive: bool, same_block: bool, query_waits: bool, yield_asked: bool, in_slice: bool, asleep: bool) -> bool {
    slice_more(heimdall_archive::embed_v2::queue::in_model_call(), alive, same_block, query_waits, yield_asked, in_slice, asleep)
}
/// A v2 slice's `more`. Between batches every reason ends it; while a batch is at the model only shutdown (or the disk
/// floor) and Arsenal's request for room do: a cancel mid-call kills the worker, so the slice timer, a settings change
/// and a waiting query wait for the batch (8 Dec: the worker reloaded every slice; the query then waited for a reload).
/// Toby's sleep ending (`asleep` false) stops it between batches too: the batch at the model (at most 8 items) finishes.
fn slice_more(in_call: bool, alive: bool, same_block: bool, query_waits: bool, yield_asked: bool, in_slice: bool, asleep: bool) -> bool {
    if in_call { return alive && !yield_asked; }
    alive && same_block && !query_waits && !yield_asked && in_slice && asleep
}
/// Waits `wait` (until stop, or a published block wakes it), asking the sleep gate at least every `V2_TICK` while
/// indexing is allowed: the grant ending cuts the wait short, so the worker pauses within one tick even during an
/// outage's or the disk's 30 s wait. Returns whether the thread is stopping.
fn rest(state: &(Mutex<bool>, Condvar), wait: Duration, v2: &V2, asleep: bool) -> bool {
    let until = std::time::Instant::now() + wait;
    loop {
        let left = until.saturating_duration_since(std::time::Instant::now());
        let guard = state.0.lock().unwrap();
        if *guard { return true; }
        if left.is_zero() { return false; }
        let (guard, timeout) = state.1.wait_timeout(guard, left.min(V2_TICK)).unwrap();
        if *guard { return true; }
        if !timeout.timed_out() { return false; } // a published block
        drop(guard);
        if asleep && std::time::Instant::now() < until && !v2.allowed() { return false; }
    }
}
fn v2_health(turn: Turn, cause: Option<&str>) -> Option<String> {
    if turn != Turn::Outage { return None; }
    let cause = cause.filter(|c| !c.is_empty()).unwrap_or("embedding worker not responding");
    // A memory pause is a pause, not the model failing (the old loop's no-memory state).
    if heimdall_archive::embedding::memory_paused(cause) { return Some("Search indexing is paused while memory is low.".into()); }
    Some(timeline::embedding_failure_status(cause))
}
/// A night op slice runs at most this long before live work gets the next turn.
const V2_SLICE: Duration = Duration::from_secs(5);
/// The block the settings last published and its generation (0: none published yet).
fn published() -> &'static Mutex<(u64, serde_json::Value)> {
    static P: std::sync::OnceLock<Mutex<(u64, serde_json::Value)>> = std::sync::OnceLock::new();
    P.get_or_init(|| Mutex::new((0, serde_json::Value::Null)))
}
fn wakers() -> &'static Mutex<Vec<std::sync::Weak<(Mutex<bool>, Condvar)>>> {
    static W: std::sync::OnceLock<Mutex<Vec<std::sync::Weak<(Mutex<bool>, Condvar)>>>> = std::sync::OnceLock::new();
    W.get_or_init(Default::default)
}
/// Hands the settings' `embedding_v2` block to the embedding thread (at launch and on every settings apply). A block
/// equal to the last one changes nothing; a new one wakes the thread, which applies it (`control::apply`).
pub fn publish_v2(block: Option<&serde_json::Value>) {
    let value = block.cloned().unwrap_or(serde_json::Value::Null);
    {
        let mut p = published().lock().unwrap();
        if p.0 > 0 && p.1 == value { return; }
        p.0 += 1;
        p.1 = value;
    }
    let mut w = wakers().lock().unwrap();
    w.retain(|w| w.strong_count() > 0);
    for pair in w.iter().filter_map(std::sync::Weak::upgrade) { pair.1.notify_all(); }
}
fn current_v2() -> (u64, serde_json::Value) { published().lock().unwrap().clone() }
fn generation_v2() -> u64 { published().lock().unwrap().0 }
/// Ids of the history migration the app runs by itself (`auto_history_op`).
const AUTO_PROJECT: &str = "auto-project-1";
const AUTO_BACKFILL: &str = "auto-backfill-1";
/// Meaning search reads the v2 index alone, and v2 starts at `T_cut`: without this, a profile updated from a build with
/// the old index (public 0.2.1) would find nothing recorded before the update (review of the 0.2.2 merge, 12 Dec). With no
/// settings block (a public profile; Toby's night conductor writes one and runs these ops itself) the app projects the
/// history before `T_cut` and backfills its vectors, once each, in that order, under fixed ids, so a restart resumes
/// them. A step already done (under any id) is skipped; a step another op holds, or one of ours that failed or was
/// refused, is left alone (no retry loop: the status file keeps the reason).
fn auto_history_op(steps: &serde_json::Value) -> Option<control::Op> {
    for (name, id) in [("project", AUTO_PROJECT), ("backfill", AUTO_BACKFILL)] {
        let step = &steps[name];
        match step["state"].as_str() {
            Some("done") => continue,
            None => return Some(control::Op { id: id.into(), name: name.into(), ..Default::default() }),
            Some("running" | "waiting") if step["op_id"] == id => return Some(control::Op { id: id.into(), name: name.into(), ..Default::default() }),
            _ => return None,
        }
    }
    None
}
/// The v2 embedder over the locked worker: media in memory (lane "media"), never temporary files.
fn v2_embedder(p: &mut heimdall_archive::embedding::MlxEmbedder) -> impl embed_v2::Embedder + '_ {
    embed_v2::source::MemoryMediaAdapter(p)
}
/// Whether the adapter sends media in memory (the `T_cut` flip and the backfill refuse on the file path).
fn v2_media_in_memory(service: &Service) -> bool {
    service.0.lock().map(|mut p| v2_embedder(&mut p).in_memory_media()).unwrap_or(false)
}
/// The embedding thread's v2 state: the archive writer, the applied generation, the live presence and a pending op.
struct V2 {
    root: PathBuf,
    writer: Option<heimdall_archive::live::Queue>,
    seen: u64,
    started: bool,
    presence: embed_v2::presence::HistoryPresence,
    op: Option<control::Op>,
    /// The last outage's cause (a burst's outage text or a failed live tick), for search health.
    outage_cause: Option<String>,
    /// The no-block history migration has nothing more to start this run (`auto_history_op` returned None).
    auto_settled: bool,
    /// Toby's confirmed sleep (`background_index_allowed` on this archive); tests pass their own.
    gate: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Indexing took the worker since the last pause: the pause unloads only what indexing loaded.
    used: bool,
    /// A live tick ran in this process, so it may hold tails for `shutdown` to flush.
    projected: bool,
}
impl V2 {
    fn new(root: PathBuf) -> Self {
        let archive = root.clone();
        Self::with_gate(root, Arc::new(move || background_index_allowed(&archive)))
    }
    fn with_gate(root: PathBuf, gate: Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        V2 { root, writer: None, seen: 0, started: false, presence: Default::default(), op: None, outage_cause: None, auto_settled: false, gate, used: false, projected: false }
    }
    fn allowed(&self) -> bool { (self.gate)() }
    /// Toby is awake: the worker indexing loaded is unloaded once; a worker a search loaded stays (its scratch trims
    /// after `IDLE_TRIM`, as the live tick did). A search holding or waiting for the worker wins: nothing here waits.
    fn pause(&mut self, service: &Service) {
        let Ok(Some(mut provider)) = service.try_index() else { return };
        if std::mem::take(&mut self.used) {
            if provider.running() {
                provider.unload();
                eprintln!("embedding v2: paused until confirmed sleep; the indexing worker is unloaded");
            }
        } else {
            provider.trim_if_idle(heimdall_archive::embedding::IDLE_TRIM);
        }
    }
    fn writer(&mut self) -> Option<heimdall_archive::live::Queue> {
        if self.writer.is_none() {
            match heimdall_archive::live::Queue::shared(&self.root) {
                Ok(q) => self.writer = Some(q),
                Err(e) => eprintln!("embedding v2: no archive writer: {e:#}"),
            }
        }
        self.writer.clone()
    }
    /// Startup once (cache T_cut, close orphaned items), then apply a newly published block; with no block, the
    /// history migration (`auto_history_op`) once v2 is on.
    fn refresh(&mut self, service: &Service) {
        // Awake: no start-up (orphan closing), no settings apply (the `T_cut` flip, a new op) and no migration op. A
        // published block stays published and applies at the next confirmed sleep, after a restart too.
        if !self.allowed() { return; }
        self.refresh_block(service);
        if self.op.is_none() && self.on() && current_v2().1.is_null() && !self.auto_settled
            && (!crate::edition::PUBLIC || optional::requested(&self.root)) {
            let steps = embed_v2::state::read_status(&self.root)["steps"].clone();
            match auto_history_op(&steps) {
                Some(op) => { eprintln!("embedding v2: history migration: {} ({})", op.name, op.id); self.op = Some(op); }
                None => {
                    self.auto_settled = true;
                    let state = |n: &str| steps[n]["state"].as_str().unwrap_or("none").to_owned();
                    eprintln!("embedding v2: history migration settled (project {}, backfill {})", state("project"), state("backfill"));
                }
            }
        }
    }
    fn refresh_block(&mut self, service: &Service) {
        let (generation, block) = current_v2();
        if self.started && generation == self.seen { return; }
        let Some(writer) = self.writer() else { return };
        if !self.started {
            match control::startup(&self.root, &writer) {
                Ok(_) => self.started = true,
                Err(e) => { eprintln!("embedding v2: startup failed (retried): {e:#}"); return; }
            }
        }
        // No block and T_cut stored: only the stored T_cut is cached, so the adapter is not asked anything. Dark, v2
        // switches itself on when the adapter sends media in memory (`control::apply`).
        let media = (!block.is_null() || !self.on()) && v2_media_in_memory(service);
        match control::apply(&self.root, &writer, &block, media, heimdall_archive::wall_ns()) {
            Ok(applied) => {
                self.seen = generation;
                for e in &applied.errors { eprintln!("embedding v2: {e}"); }
                if let Some(op) = applied.op { eprintln!("embedding v2: op {} ({}) starts", op.id, op.name); self.op = Some(op); }
            }
            Err(e) => eprintln!("embedding v2: settings block not applied (retried): {e:#}"),
        }
    }
    fn on(&self) -> bool { embed_v2::state::cached_t_cut(&self.root).is_some() }
    /// One live tick, then one slice of the pending op. Query waiters win: the worker is taken only through
    /// `try_index`, and an op slice ends after `V2_SLICE`, on a new block, on stop or when Arsenal asks for room.
    /// Returns whether work remains for an immediate next turn.
    fn turn(&mut self, service: &Service, alive: &dyn Fn() -> bool) -> Turn {
        // Awake: no live tick (projection or burst) and no op slice; the op stays pending.
        if !self.allowed() { return Turn::Idle; }
        let Some(writer) = self.writer() else { return Turn::Idle };
        let gate = self.gate.clone();
        // While a backfill runs (its rows drain through the live burst and the op slice alike), the turn runs at
        // utility QoS: at background QoS the thread sat on the efficiency cores and the GPU waited half the time.
        // Its worker calls run at normal priority too (`embedding::Foreground`): in the Darwin background state the
        // resident worker held audio at 4 chunks a second.
        let _fast = self.op.as_ref().is_some_and(|o| o.name == "backfill")
            .then(|| (heimdall_night::gate::Utility::raise(), heimdall_archive::embedding::Foreground::enter()));
        // The night's reading ops (the evidence scan reads every evidence chunk, ~146 GB on 9 Dec) also run at utility
        // QoS: at background QoS their reads are throttled. Only the night conductor's block starts these ops.
        let _reading = self.op.as_ref().is_some_and(|o| matches!(o.name.as_str(), "evidence_set" | "cleanup" | "delete_old"))
            .then(heimdall_night::gate::Utility::raise);
        let generation = self.seen;
        let mut busy = false;
        let mut outage = false;
        // The live tick runs only with T_cut set; dark, `turn` runs a pending op's slice alone.
        if self.on() { match service.try_index() {
            Ok(Some(mut provider)) => {
                self.used = true;
                self.projected = true;
                // One live burst holds the worker at most `V2_SLICE` and stops between batches for a waiting query,
                // Arsenal's request for room or Toby waking (review 8 Dec: a backlog after a memory pause held searches
                // for minutes).
                let until = std::time::Instant::now() + V2_SLICE;
                let mut more = || live_more(alive(), generation_v2() == generation, service.queries_waiting(), background_yield(), std::time::Instant::now() < until, gate());
                let tick = {
                    let mut adapter = v2_embedder(&mut provider);
                    control::live_tick(&self.root, &writer, &mut adapter, &mut self.presence, heimdall_archive::wall_ns(), &mut more)
                };
                self.outage_cause = None;
                match tick {
                    Ok(v) => {
                        outage = !v["burst"]["outage"].is_null();
                        if outage { self.outage_cause = Some(v["burst"]["outage"].as_str().unwrap_or_default().to_owned()); }
                        busy = !outage && (v["burst"]["embedded"].as_u64().unwrap_or(0) > 0 || v["burst"]["reused"].as_u64().unwrap_or(0) > 0);
                    }
                    Err(e) if heimdall_archive::embedding::database_busy(&e) => {}
                    Err(e) => {
                        // A tick that fails is not healthy: it reads on the menu by its cause and waits as an outage.
                        eprintln!("embedding v2: live tick failed: {e:#}");
                        outage = true;
                        self.outage_cause = Some(format!("{e:#}"));
                    }
                }
                if !busy { provider.trim_if_idle(heimdall_archive::embedding::IDLE_TRIM); }
            }
            Ok(None) => return Turn::Busy, // a query waits: it wins this turn
            Err(e) => eprintln!("embedding v2: {e:#}"),
        } }
        let idle = if outage { Turn::Outage } else if busy { Turn::Busy } else { Turn::Idle };
        let Some(op) = self.op.clone() else { return idle };
        // Toby woke during the live burst: the op slice does not start.
        if !gate() { return idle; }
        let until = std::time::Instant::now() + V2_SLICE;
        // As the live burst's, with a waiting query too: a backfill slice gives way to a search between batches, and
        // every op slice ends between batches when Toby wakes.
        let mut more = || live_more(alive(), generation_v2() == generation, service.queries_waiting(), background_yield(), std::time::Instant::now() < until, gate());
        let mut query = |text: &str| service.query(text, &mut || alive()).map(|v| v.values);
        let result = if op.name == "backfill" {
            match service.try_index() {
                Ok(Some(mut provider)) => {
                    self.used = true;
                    let mut adapter = v2_embedder(&mut provider);
                    control::run_op(&self.root, &writer, Some(&mut adapter as &mut dyn embed_v2::Embedder), &op, &mut more, &mut query)
                }
                Ok(None) => return Turn::Busy,
                Err(e) => Err(e),
            }
        } else {
            control::run_op(&self.root, &writer, None, &op, &mut more, &mut query)
        };
        match result {
            Ok(v) if v["state"] == "running" => Turn::Busy,
            // Nothing to do yet (backoff, a reuse source, an outage): keep the op, come back at the normal tick.
            Ok(v) if v["state"] == "waiting" => idle,
            Ok(v) => {
                eprintln!("embedding v2: op {} ({}) {}{}", op.id, op.name, v["state"], v["error"].as_str().map(|e| format!(": {e}")).unwrap_or_default());
                self.op = None;
                idle
            }
            Err(e) => {
                eprintln!("embedding v2: op {} ({}) failed: {e:#}", op.id, op.name);
                self.op = None;
                idle
            }
        }
    }
    /// No model and bounded. Only tails this process holds: with no live tick here (no confirmed sleep this run) nothing
    /// is flushed, and the open runs wait for the next sleep's live tick or `close_orphans`. The public edition flushes
    /// as before.
    fn shutdown(&mut self) {
        if !self.on() || !(self.projected || crate::edition::PUBLIC) { return; }
        if let Some(writer) = self.writer() {
            if let Err(e) = control::shutdown(&self.root, &writer, heimdall_archive::wall_ns()) { eprintln!("embedding v2: tails not flushed: {e:#}"); }
        }
    }
}
// ---- end embedding v2 ----

#[cfg(test)]
mod tests {
    // ---- embedding v2 ----
    /// A gate that always allows: Toby asleep, as these tests need the archive's own behaviour.
    fn asleep() -> std::sync::Arc<dyn Fn() -> bool + Send + Sync> { std::sync::Arc::new(|| true) }
    /// Awake (the gate closed): no start-up, no settings apply, no live tick and no op slice, and nothing written; the
    /// work starts once sleep is confirmed, and a pending op stays pending through the next waking.
    #[test]
    fn embeddings_v2_indexes_only_during_confirmed_sleep_and_keeps_its_work() {
        use std::sync::{atomic::{AtomicBool, Ordering}, Arc};
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("archive");
        let service = heimdall_archive::embedding::Service::new(d.path());
        let sleeping = Arc::new(AtomicBool::new(false));
        let gate = sleeping.clone();
        let mut v2 = super::V2::with_gate(root.clone(), Arc::new(move || gate.load(Ordering::SeqCst)));
        v2.refresh(&service);
        assert!(!v2.started && !v2.on() && v2.op.is_none(), "awake: nothing starts");
        assert_eq!(v2.turn(&service, &|| true), super::Turn::Idle);
        assert!(!heimdall_archive::embed_v2::files_dir(&root).join("status.json").exists(), "awake: nothing written");
        assert!(!v2.used && !v2.projected);
        sleeping.store(true, Ordering::SeqCst);
        v2.refresh(&service);
        assert!(v2.started && v2.on(), "asleep: v2 starts");
        let pending = v2.op.clone();
        sleeping.store(false, Ordering::SeqCst);
        assert_eq!(v2.turn(&service, &|| true), super::Turn::Idle);
        assert_eq!(v2.op, pending, "Toby woke: the op waits, kept");
        assert!(!v2.projected, "no live tick ran");
        v2.op = None;
        heimdall_archive::embed_v2::state::cache_t_cut(&root, None);
    }
    /// Searches are never gated: a search holding the worker is neither waited for nor unloaded by the pause, and the
    /// pause unloads only after indexing used the worker. No search path asks the sleep gate.
    #[test]
    fn embeddings_v2_pause_leaves_searches_alone() {
        let d = tempfile::tempdir().unwrap();
        let service = heimdall_archive::embedding::Service::new(d.path());
        let mut v2 = super::V2::with_gate(d.path().join("archive"), std::sync::Arc::new(|| false));
        v2.used = true;
        {
            let _search = service.0.lock().unwrap();
            v2.pause(&service);
            assert!(v2.used, "the search wins; the pause comes back for the worker later");
        }
        v2.pause(&service);
        assert!(!v2.used);
        for (name, source) in [("index.rs", include_str!("index.rs")), ("mcp_timeline.rs", include_str!("mcp_timeline.rs")), ("fast_read.rs", include_str!("fast_read.rs"))] {
            assert!(!source.contains("background_index_allowed") && !source.contains("revoke_indexing_sleep"), "{name} asks the sleep gate");
        }
    }
    /// The compactor's catch-up gate (pipeline wiring) and the embedding thread ask the same grants: none here, so
    /// nothing indexes; the public edition indexes as before.
    #[test]
    fn embeddings_background_index_waits_without_a_grant() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(super::background_index_allowed(&d.path().join("archive")), crate::edition::PUBLIC);
    }
    /// The voice hook's revoke, with the real clock and the lock free, removes both halves at once.
    #[test]
    fn embeddings_revoke_indexing_sleep_withdraws_both_grants() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let data = d.path().canonicalize().unwrap();
        let (night, state) = (data.join("night"), data.join("state"));
        for dir in [&night, &state] {
            std::fs::create_dir(dir).unwrap();
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let (c, e) = (now - 60, now + 3600);
        let files = [
            (night.join("library-state.path"), format!("{}\n", state.display())),
            (night.join("indexing-sleep.json"), format!("{{\"v\": 1, \"confirmed_at\": {c}, \"expires_at\": {e}}}\n")),
            (state.join("asleep.json"), format!("{{\"until\": {e}, \"confirmed_at\": {c}, \"by\": \"Heimdall\", \"why\": \"explicit sleep confirmation\"}}\n")),
        ];
        for (path, text) in &files {
            std::fs::write(path, text).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        super::revoke_indexing_sleep(&data);
        assert!(!files[1].0.exists() && !files[2].0.exists(), "both grants withdrawn");
        assert!(files[0].0.exists(), "the pointer stays");
        assert_eq!(super::background_index_allowed(&data.join("archive")), crate::edition::PUBLIC);
    }
    /// One test (the published block is process-wide): equal blocks do not wake the thread again, a change or its
    /// removal bumps the generation; with no block v2 switches itself on (the in-memory adapter, 9 Dec: v2 is the only
    /// index) and a published op runs its slice.
    #[test]
    fn embeddings_v2_block_publishes_once_per_change_and_switches_on_without_one() {
        let block = serde_json::json!({"on": true});
        super::publish_v2(Some(&block));
        let (g1, v1) = super::current_v2();
        assert_eq!(v1["on"], true);
        super::publish_v2(Some(&block));
        assert_eq!(super::generation_v2(), g1, "same block: no new generation");
        super::publish_v2(None);
        let (g2, v2) = super::current_v2();
        assert!(g2 > g1 && v2.is_null());
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("archive");
        let service = heimdall_archive::embedding::Service::new(d.path());
        let mut v2 = super::V2::with_gate(root.clone(), asleep());
        v2.refresh(&service);
        assert!(v2.started && v2.on(), "no block: v2 switches itself on");
        let read = || -> serde_json::Value { serde_json::from_slice(&std::fs::read(heimdall_archive::embed_v2::files_dir(&root).join("status.json")).unwrap()).unwrap() };
        assert_eq!(read()["steps"]["apply"]["flipped_on"], true);
        // ... and starts the history migration: the projection first (an empty archive has nothing before T_cut).
        assert_eq!(v2.op.as_ref().map(|o| o.id.as_str()), Some(super::AUTO_PROJECT));
        let turn = v2.turn(&service, &|| true);
        assert_ne!(turn, super::Turn::Outage);
        assert_eq!(read()["steps"]["project"]["state"], "done", "{}", read());
        v2.refresh(&service);
        assert_eq!(v2.op.as_ref().map(|o| o.id.as_str()), Some(super::AUTO_BACKFILL), "then the backfill");
        v2.op = None;
        super::publish_v2(Some(&serde_json::json!({"op": {"id": "s-on-1", "name": "status"}})));
        v2.refresh(&service);
        assert!(v2.on() && v2.op.is_some(), "the op is pending");
        let turn = v2.turn(&service, &|| true);
        assert_ne!(turn, super::Turn::Outage);
        assert!(v2.op.is_none(), "the status op ran and finished");
        let status = read();
        assert_eq!(status["steps"]["status"]["op_id"], "s-on-1");
        assert_eq!(status["steps"]["status"]["state"], "done");
        super::publish_v2(None);
        heimdall_archive::embed_v2::state::cache_t_cut(&root, None);
    }
    /// A profile with no block (public 0.2.1 users after the update) gets its history projected, then backfilled, once
    /// each; a done step is skipped, our unfinished step resumes, a failed one or another op's is left alone.
    #[test]
    fn embeddings_v2_history_migration_runs_project_then_backfill_once() {
        use serde_json::json;
        let pick = |steps: serde_json::Value| super::auto_history_op(&steps).map(|o| (o.name, o.id));
        let p = Some(("project".to_owned(), super::AUTO_PROJECT.to_owned()));
        let b = Some(("backfill".to_owned(), super::AUTO_BACKFILL.to_owned()));
        assert_eq!(pick(json!(null)), p, "nothing ran yet: project first");
        assert_eq!(pick(json!({"project": {"op_id": "auto-project-1", "state": "running"}})), p, "ours resumes");
        assert_eq!(pick(json!({"project": {"op_id": "auto-project-1", "state": "waiting"}})), p);
        assert_eq!(pick(json!({"project": {"op_id": "auto-project-1", "state": "done"}})), b, "then backfill");
        assert_eq!(pick(json!({"project": {"op_id": "b1-1", "state": "done"}, "backfill": {"op_id": "auto-backfill-1", "state": "running"}})), b);
        assert_eq!(pick(json!({"project": {"state": "done"}, "backfill": {"op_id": "b2-3", "state": "done"}})), None, "all done");
        assert_eq!(pick(json!({"project": {"op_id": "auto-project-1", "state": "failed"}})), None, "a failure is not retried");
        assert_eq!(pick(json!({"project": {"state": "done"}, "backfill": {"op_id": "auto-backfill-1", "state": "refused"}})), None);
        assert_eq!(pick(json!({"project": {"op_id": "b1-1", "state": "running"}})), None, "another op holds it");
    }
    /// After T_cut, search health is v2's: an outage reads as the model, a busy or idle turn is healthy.
    #[test]
    fn embeddings_v2_health_names_only_an_outage() {
        assert_eq!(super::v2_health(super::Turn::Idle, None), None);
        assert_eq!(super::v2_health(super::Turn::Busy, Some("worker exited")), None);
        assert_eq!(super::v2_health(super::Turn::Outage, None).as_deref(), Some("Search indexing is failing because the search model is not responding correctly."));
        let memory = heimdall_archive::embedding::low_memory_refusal();
        assert_eq!(super::v2_health(super::Turn::Outage, Some(&memory)).as_deref(), Some("Search indexing is paused while memory is low."));
        assert_eq!(super::v2_health(super::Turn::Outage, Some("no space left on device")).as_deref(), Some("Search indexing is failing because the disk is full."));
    }
    /// A live burst stops between batches for a waiting query, Arsenal's request for room and the end of its slice.
    #[test]
    fn embeddings_v2_live_burst_yields_to_queries_and_arsenal() {
        assert!(super::live_more(true, true, false, false, true, true));
        assert!(!super::live_more(true, true, true, false, true, true), "a waiting query");
        assert!(!super::live_more(true, true, false, true, true, true), "Arsenal asks for room");
        assert!(!super::live_more(true, true, false, false, false, true), "the slice is over");
        assert!(!super::live_more(false, true, false, false, true, true));
        assert!(!super::live_more(true, false, false, false, true, true));
        assert!(!super::live_more(true, true, false, false, true, false), "Toby woke");
        // At the model, only shutdown and Arsenal end the call; the rest wait for the batch (at most 8 items).
        assert!(super::slice_more(true, true, false, true, false, false, true), "a slice end, a settings change and a query wait");
        assert!(super::slice_more(true, true, true, false, false, true, false), "Toby woke: the batch at the model finishes");
        assert!(!super::slice_more(true, false, true, false, false, true, true), "shutdown");
        assert!(!super::slice_more(true, true, true, false, true, true, true), "Arsenal asks for room");
    }
    /// The app's adapter sends media in memory (lane "media"): the T_cut flip and the backfill may run.
    #[test]
    fn embeddings_v2_adapter_is_the_memory_path() {
        let d = tempfile::tempdir().unwrap();
        let service = heimdall_archive::embedding::Service::new(d.path());
        assert!(super::v2_media_in_memory(&service));
    }
}
