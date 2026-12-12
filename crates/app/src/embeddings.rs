//! Search indexing (embedding scheme v2, the only index since 9 Dec), outside the capture/pipeline threads: the live
//! tick and the conductor's ops. The old chunk index's passes are gone.
use anyhow::Result;
use heimdall_archive::{embedding::Service, timeline};
use std::{path::PathBuf, sync::{Arc,Mutex,Condvar}, time::Duration};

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
                // arsenal-yield (docs/personal/arsenal-yield.md): while a job asks Heimdall for room, the indexer's model is
                // unloaded and indexing waits; it catches up after the release.
                if !*state.0.lock().unwrap() && speak::compute_flag::yield_asked() {
                    if let Ok(mut provider)=service.0.try_lock() {if provider.running() {provider.unload();}}
                    let guard=state.0.lock().unwrap();if *guard {break;}
                    let (guard,_)=state.1.wait_timeout(guard,Duration::from_secs(2)).unwrap();
                    if *guard {break;}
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
                        let guard=state.0.lock().unwrap();if *guard {break;}
                        let (guard,_)=state.1.wait_timeout(guard,wait).unwrap();
                        if *guard {break;}
                        continue;
                    }
                    *report.lock().unwrap()=Some(DARK.into());
                    // A slice cut short by `alive()` (disk under its floor) also reads as running: that waits 30 s below
                    // instead of spinning at 10 Hz (review, 8 Dec).
                    if v2.op.is_some() && v2.turn(&service,&alive)==Turn::Busy && alive() {
                        let guard=state.0.lock().unwrap();if *guard {break;}
                        let (guard,_)=state.1.wait_timeout(guard,V2_BUSY_WAIT).unwrap();
                        if *guard {break;}
                        continue;
                    }
                }
                let guard=state.0.lock().unwrap();if *guard {break;}
                let (guard,_)=state.1.wait_timeout(guard,Duration::from_secs(30)).unwrap();
                if *guard {break;}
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
fn live_more(alive: bool, same_block: bool, query_waits: bool, yield_asked: bool, in_slice: bool) -> bool {
    slice_more(heimdall_archive::embed_v2::queue::in_model_call(), alive, same_block, query_waits, yield_asked, in_slice)
}
/// A v2 slice's `more`. Between batches every reason ends it; while a batch is at the model only shutdown (or the disk
/// floor) and Arsenal's request for room do: a cancel mid-call kills the worker, so the slice timer, a settings change
/// and a waiting query wait for the batch (8 Dec: the worker reloaded every slice; the query then waited for a reload).
fn slice_more(in_call: bool, alive: bool, same_block: bool, query_waits: bool, yield_asked: bool, in_slice: bool) -> bool {
    if in_call { return alive && !yield_asked; }
    alive && same_block && !query_waits && !yield_asked && in_slice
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
/// settings block (a public profile; the user's night conductor writes one and runs these ops itself) the app projects the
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
}
impl V2 {
    fn new(root: PathBuf) -> Self {
        V2 { root, writer: None, seen: 0, started: false, presence: Default::default(), op: None, outage_cause: None, auto_settled: false }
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
        self.refresh_block(service);
        if self.op.is_none() && self.on() && current_v2().1.is_null() && !self.auto_settled {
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
        let Some(writer) = self.writer() else { return Turn::Idle };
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
                // One live burst holds the worker at most `V2_SLICE` and stops between batches for a waiting query or
                // Arsenal's request for room (review 8 Dec: a backlog after a memory pause held searches for minutes).
                let until = std::time::Instant::now() + V2_SLICE;
                let mut more = || live_more(alive(), generation_v2() == generation, service.queries_waiting(), speak::compute_flag::yield_asked(), std::time::Instant::now() < until);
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
        let until = std::time::Instant::now() + V2_SLICE;
        // As the live burst's, with a waiting query too: a backfill slice gives way to a search between batches.
        let mut more = || live_more(alive(), generation_v2() == generation, service.queries_waiting(), speak::compute_flag::yield_asked(), std::time::Instant::now() < until);
        let mut query = |text: &str| service.query(text, &mut || alive()).map(|v| v.values);
        let result = if op.name == "backfill" {
            match service.try_index() {
                Ok(Some(mut provider)) => {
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
    fn shutdown(&mut self) {
        if !self.on() { return; }
        if let Some(writer) = self.writer() {
            if let Err(e) = control::shutdown(&self.root, &writer, heimdall_archive::wall_ns()) { eprintln!("embedding v2: tails not flushed: {e:#}"); }
        }
    }
}
// ---- end embedding v2 ----

#[cfg(test)]
mod tests {
    // ---- embedding v2 ----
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
        let mut v2 = super::V2::new(root.clone());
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
        assert!(super::live_more(true, true, false, false, true));
        assert!(!super::live_more(true, true, true, false, true), "a waiting query");
        assert!(!super::live_more(true, true, false, true, true), "Arsenal asks for room");
        assert!(!super::live_more(true, true, false, false, false), "the slice is over");
        assert!(!super::live_more(false, true, false, false, true));
        assert!(!super::live_more(true, false, false, false, true));
        // At the model, only shutdown and Arsenal end the call; the rest wait for the batch.
        assert!(super::slice_more(true, true, false, true, false, false), "a slice end, a settings change and a query wait");
        assert!(!super::slice_more(true, false, true, false, false, true), "shutdown");
        assert!(!super::slice_more(true, true, true, false, true, true), "Arsenal asks for room");
    }
    /// The app's adapter sends media in memory (lane "media"): the T_cut flip and the backfill may run.
    #[test]
    fn embeddings_v2_adapter_is_the_memory_path() {
        let d = tempfile::tempdir().unwrap();
        let service = heimdall_archive::embedding::Service::new(d.path());
        assert!(super::v2_media_in_memory(&service));
    }
}
