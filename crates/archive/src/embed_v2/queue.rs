//! The v2 embed queue (SPEC §3 "Queue", "Batching", "Writes").
//!
//! Rows are inserted at cut or ready time and deleted in the vector's own transaction. An idle poll reads one index
//! page (`embed_queue_due`). Only item-specific failures count as attempts (backoff 300 s doubling, retired after 5);
//! worker outages, memory pauses, Arsenal yields and busy writers never count (`Outage`). A batch goes when 8 items of
//! a kind are due or the oldest due item waited 30 s; batches run back to back while work remains (a warm burst).
//! Each batch's vectors, `embed_vectors`, `embed_changes` and queue deletes commit in one transaction; an in-memory
//! in-flight set prevents double embedding.
use super::{params as v2params, Embedder, Input, Item, Kind};
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

/// A failure that is not the item's fault: the worker is down or reloading, memory paused it, Arsenal asked for room,
/// the writer is busy. Never counts as an attempt and never retires anything.
#[derive(Debug)]
pub struct Outage(pub String);
impl std::fmt::Display for Outage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "embedding outage: {}", self.0) }
}
impl std::error::Error for Outage {}
/// Whether `e` is an outage rather than the item's own failure.
pub fn outage(e: &anyhow::Error) -> bool {
    let text = format!("{e:#}");
    e.chain().any(|c| c.is::<Outage>())
        || crate::embedding::deferred(e)
        || crate::embedding::memory_paused(&text)
        || crate::embedding::database_busy(e)
        || text.contains("embedding cancelled")
        || text.contains("not running")
        || text.contains("worker exited")
        || text.contains("timed out")
}

/// Whether a model call's error is the item's own fault. The worker reports an item's failure as
/// `EmbeddingGemma 2: <error>` (`embedding::MlxEmbedder`, per-item `errors` and `error` replies); anything else from
/// the model call (assets missing, the worker not starting, disconnected, identity mismatch, the service lock, temp
/// files, timeouts) is the worker's, an outage. Review finding 1 (8 Dec): those used to count as attempts, so a worker
/// that could not start retired every live item within about 75 minutes.
pub fn item_fault(e: &anyhow::Error) -> bool {
    let text = format!("{e:#}");
    !outage(e) && (text.contains("EmbeddingGemma 2:") || text.contains(INPUT_FAULT))
}
/// Context on an item's input that could not be turned into worker parts: the item's own fault (it counts an attempt
/// and retires), never an outage that stalls the burst on the same item every turn (review 8 Dec).
pub const INPUT_FAULT: &str = "v2 input could not be built";

/// Queue reasons.
pub const WATERMARK: &str = "watermark";
pub const READY: &str = "ready";
pub const WORDS: &str = "words";
pub const BACKFILL: &str = "backfill";
pub const FORGET: &str = "forget";

/// Insert an item's queue row (at cut time). A replay keeps the existing row, and an item that already has its vector
/// is not queued again (a replayed projection never spends a model call).
pub fn enqueue(db: &Connection, item_id: &str, ready_wall_ns: u64, reason: &str) -> Result<()> {
    db.execute(
        "INSERT OR IGNORE INTO main.embed_queue(item_id,ready_wall_ns,reason) SELECT ?1,?2,?3 WHERE NOT EXISTS(SELECT 1 FROM main.embed_vectors WHERE item_id=?1)",
        params![item_id, ready_wall_ns as i64, reason],
    )?;
    Ok(())
}
/// Re-queue an embedded item once (the words re-embed): UPSERT with `reason='words'`, due now.
pub fn requeue_words(db: &Connection, item_id: &str, now: u64) -> Result<()> {
    db.execute(
        "INSERT INTO main.embed_queue(item_id,ready_wall_ns,reason) VALUES(?1,?2,'words') ON CONFLICT(item_id) DO UPDATE SET ready_wall_ns=excluded.ready_wall_ns,reason='words',retired=0",
        params![item_id, now as i64],
    )?;
    Ok(())
}
/// The watermark passed this item's end: due now (only if it was waiting for later).
pub fn mark_ready(db: &Connection, item_id: &str, now: u64) -> Result<()> {
    db.execute("UPDATE main.embed_queue SET ready_wall_ns=?2 WHERE item_id=?1 AND ready_wall_ns>?2 AND retired=0", params![item_id, now as i64])?;
    Ok(())
}
/// A transcriber pause pushes every waiting deadline of `reason='watermark'` rows by `by_ns`.
pub fn push_deadlines(db: &Connection, now: u64, by_ns: u64) -> Result<usize> {
    Ok(db.execute(
        "UPDATE main.embed_queue SET ready_wall_ns=ready_wall_ns+?2 WHERE retired=0 AND reason='watermark' AND ready_wall_ns>?1",
        params![now as i64, by_ns as i64],
    )?)
}

/// The idle check: the earliest not-retired row whose item exists (one index page plus one key lookup). Returns its
/// ready time. A row whose item is gone is never counted (it would make the loop spin while `due` skips it).
pub fn next_due(db: &Connection) -> Result<Option<u64>> {
    Ok(db
        .prepare_cached("SELECT q.ready_wall_ns FROM main.embed_queue q WHERE q.retired=0 AND EXISTS(SELECT 1 FROM main.embed_items i WHERE i.id=q.item_id) ORDER BY q.ready_wall_ns LIMIT 1")?
        .query_row([], |r| r.get::<_, i64>(0))
        .optional()?
        .map(|n| n as u64))
}

/// One due queue row.
#[derive(Clone, Debug)]
pub struct Due {
    pub item: Item,
    pub ready_wall_ns: u64,
    pub reason: String,
    pub attempts: i64,
}
/// Up to `limit` due rows with their items: live and other rows first (oldest first, `embed_queue_live`), then backfill
/// rows in the room left. Rows whose item is gone are skipped. Before 8 Dec one list ordered by ready time put every
/// line Toby spoke during the backfill behind the whole history (enqueued at the backfill's start): 43 of 62 live
/// lines waited over an hour for their vector.
pub fn due(db: &Connection, now: u64, limit: usize) -> Result<Vec<Due>> {
    let mut out = due_of(db, now, limit, false)?;
    if out.len() < limit {
        out.extend(due_of(db, now, limit - out.len(), true)?);
    }
    Ok(out)
}
fn due_of(db: &Connection, now: u64, limit: usize, backfill: bool) -> Result<Vec<Due>> {
    let mut stmt = db.prepare_cached(if backfill {
        "SELECT q.ready_wall_ns,q.reason,q.attempts,i.id,i.kind,i.session,i.source,i.start_ns,i.end_ns,i.start_wall_ns,i.end_wall_ns,i.anchor,i.title,i.presence_rule,i.words_missing,i.state,i.embed_key FROM main.embed_queue q JOIN main.embed_items i ON i.id=q.item_id WHERE q.retired=0 AND q.reason='backfill' AND q.ready_wall_ns<=?1 ORDER BY q.ready_wall_ns LIMIT ?2"
    } else {
        "SELECT q.ready_wall_ns,q.reason,q.attempts,i.id,i.kind,i.session,i.source,i.start_ns,i.end_ns,i.start_wall_ns,i.end_wall_ns,i.anchor,i.title,i.presence_rule,i.words_missing,i.state,i.embed_key FROM main.embed_queue q JOIN main.embed_items i ON i.id=q.item_id WHERE q.retired=0 AND q.reason<>'backfill' AND q.ready_wall_ns<=?1 ORDER BY q.ready_wall_ns LIMIT ?2"
    })?;
    let rows = stmt.query_map(params![now as i64, limit as i64], |r| {
        let kind: String = r.get(4)?;
        Ok(Due {
            ready_wall_ns: r.get::<_, i64>(0)? as u64,
            reason: r.get(1)?,
            attempts: r.get(2)?,
            item: Item {
                id: r.get(3)?,
                kind: Kind::parse(&kind).map_err(|e| rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, e.into()))?,
                session: r.get(5)?,
                source: r.get(6)?,
                start_ns: r.get::<_, i64>(7)? as u64,
                end_ns: r.get::<_, Option<i64>>(8)?.map(|n| n as u64),
                start_wall_ns: r.get::<_, i64>(9)? as u64,
                end_wall_ns: r.get::<_, Option<i64>>(10)?.map(|n| n as u64),
                anchor: r.get(11)?,
                title: r.get(12)?,
                presence_rule: r.get(13)?,
                words_missing: r.get::<_, i64>(14)? != 0,
                state: r.get(15)?,
                embed_key: r.get(16)?,
            },
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// What to do with one due item, decided by its kind's source before any model call.
pub enum Plan {
    /// Embed this input. `origin_item` is the item whose input it is (itself unless a source says otherwise).
    Embed { input: Input, input_span: Option<(u64, u64)>, words_missing: bool },
    /// Reuse an existing vector (reuse first): no model call. `origin_item` names the item whose input made it.
    Reuse { vector_id: String, origin_item: String, input_span: Option<(u64, u64)>, shared_with_old: bool },
    /// The reuse source has no vector yet: wait (resolved when its vector commits).
    Wait,
    /// Not embedded (mic bleed, a Heimdall-only mic chunk, a sound-only chunk while sound-only is off). The queue
    /// row goes; the item stays (literal search, range search).
    Skip(&'static str),
}
/// A kind's input builder and fold rule. The app supplies one per archive (media decoding, words at embed time).
pub trait Source {
    fn plan(&mut self, db: &Connection, item: &Item) -> Result<Plan>;
    /// Screen spans only: the open span of the same display and app this one may fold into, with its anchor vector.
    fn fold_target(&mut self, _db: &Connection, _item: &Item) -> Result<Option<(String, Vec<f32>)>> { Ok(None) }
    /// Plan a batch of items (one kind); the default plans them in order.
    fn plan_many(&mut self, db: &Connection, items: &[&Item]) -> Vec<Result<Plan>> { items.iter().map(|i| self.plan(db, i)).collect() }
    /// End of a burst: let go of anything held across items (open views and their reader locks).
    fn release(&mut self) {}
}

/// The writer v2 commits through. The app passes its store writer (`live::Queue`); tests pass a connection.
pub trait Writer {
    fn write(&self, job: Box<dyn FnMut(&Connection) -> Result<()> + Send>) -> Result<()>;
}
impl Writer for crate::live::Queue {
    fn write(&self, mut job: Box<dyn FnMut(&Connection) -> Result<()> + Send>) -> Result<()> {
        self.call(move |db| crate::timeline::transaction(db, || job(db)))
    }
}
/// A plain connection as writer (tests, lab): each job in its own transaction.
pub struct Direct<'a>(pub &'a Connection);
impl Writer for Direct<'_> {
    fn write(&self, mut job: Box<dyn FnMut(&Connection) -> Result<()> + Send>) -> Result<()> {
        let db = self.0;
        db.execute_batch("BEGIN IMMEDIATE")?;
        match job(db) {
            Ok(()) => { db.execute_batch("COMMIT")?; Ok(()) }
            Err(e) => { let _ = db.execute_batch("ROLLBACK"); Err(e) }
        }
    }
}

fn in_flight() -> &'static Mutex<HashSet<String>> {
    static F: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    F.get_or_init(Default::default)
}
/// Holds item ids in the in-flight set for one batch; released on drop.
struct Claim(Vec<String>);
impl Claim {
    fn take(ids: impl IntoIterator<Item = String>) -> Claim {
        let mut f = in_flight().lock().unwrap();
        Claim(ids.into_iter().filter(|id| f.insert(id.clone())).collect())
    }
}
impl Drop for Claim {
    fn drop(&mut self) {
        let mut f = in_flight().lock().unwrap();
        for id in &self.0 { f.remove(id); }
    }
}

/// Counters of one burst (also the metric `vectors_replaced`).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct Burst {
    pub batches: usize,
    pub embedded: usize,
    pub reused: usize,
    pub folded: usize,
    pub skipped: usize,
    pub failed: usize,
    pub retired: usize,
    pub waited: usize,
    /// Rows of `embed_vectors` replaced (only the one allowed words re-embed may do this).
    pub vectors_replaced: usize,
    /// An outage stopped the burst (nothing counted against items).
    pub outage: Option<String>,
}

/// Whether a batch of `kind` should go now: `min(limit, BATCH)` due (so audio at limit=1 goes at once and live text
/// still fires at 8 instead of waiting for 32), or the oldest due waited `BATCH_WAIT_NS`.
fn batch_ready(rows: &[&Due], now: u64, force: bool, limit: usize) -> bool {
    force || rows.len() >= limit.min(v2params::BATCH) || rows.iter().any(|d| now.saturating_sub(d.ready_wall_ns) >= v2params::BATCH_WAIT_NS)
}

/// Run one warm burst: batches back to back while due work remains. `force` sends partial batches at once (the
/// backfill, a shutdown flush). `more` stops between batches and is passed to the model call.
pub fn run_burst(
    db: &Connection,
    writer: &dyn Writer,
    embedder: &mut dyn Embedder,
    source: &mut dyn Source,
    now: &mut dyn FnMut() -> u64,
    force: bool,
    more: &mut dyn FnMut() -> bool,
) -> Result<Burst> {
    let burst = burst_of(db, writer, embedder, source, now, force, more);
    source.release();
    burst
}
fn burst_of(
    db: &Connection,
    writer: &dyn Writer,
    embedder: &mut dyn Embedder,
    source: &mut dyn Source,
    now: &mut dyn FnMut() -> u64,
    force: bool,
    more: &mut dyn FnMut() -> bool,
) -> Result<Burst> {
    let mut burst = Burst::default();
    let model = embedder.model();
    let runtime = embedder.runtime();
    let mut stuck: HashSet<String> = HashSet::new();
    'burst: loop {
        if !more() { break; }
        let t = now();
        use crate::embedding_power::Workload;
        let rows = match embedder.workload() {
            Some(Workload::Live) => due_of(db, t, 256, false)?,
            Some(Workload::Bulk) if !embedder.bulk_allowed() => break,
            Some(Workload::Bulk) => due_of(db, t, 256, true)?,
            None => due(db, t, 256)?,
        };
        let rows: Vec<Due> = rows.into_iter().filter(|d| !stuck.contains(&d.item.id)).collect();
        if rows.is_empty() { break; }
        let mut sent = false;
        for kind in Kind::ALL {
            let of_kind: Vec<&Due> = rows.iter().filter(|d| d.item.kind == kind).collect();
            if of_kind.is_empty() { continue; }
            let limit = embedder.batch_limit(kind).max(1);
            if !batch_ready(&of_kind, t, force, limit) { continue; }
            let batch: Vec<&Due> = of_kind.into_iter().take(limit).collect();
            if batch.iter().any(|d| d.reason == BACKFILL) && !embedder.bulk_allowed() { break 'burst; }
            // In-flight keys name the index too: two archives in one process (Heimdall's and Loki's) may share ids.
            let scope = db.path().unwrap_or("").to_owned();
            let claim = Claim::take(batch.iter().map(|d| format!("{scope}\0{}", d.item.id)));
            let batch: Vec<&Due> = batch.into_iter().filter(|d| claim.0.contains(&format!("{scope}\0{}", d.item.id))).collect();
            if batch.is_empty() { continue; }
            sent = true;
            // Plan each item: reuse first, then the model for the rest.
            let mut writes: Vec<Write> = vec![];
            let mut to_embed: Vec<(&Due, Input, Option<(u64, u64)>, bool)> = vec![];
            let items: Vec<&Item> = batch.iter().map(|d| &d.item).collect();
            for (d, plan) in batch.iter().zip(source.plan_many(db, &items)) {
                match plan {
                    Ok(Plan::Embed { input, input_span, words_missing }) => to_embed.push((d, input, input_span, words_missing)),
                    Ok(Plan::Reuse { vector_id, origin_item, input_span, shared_with_old }) => writes.push(Write::Vector {
                        item: d.item.id.clone(), key: d.item.embed_key.clone(), vector_id, data: None, origin_item, input_span,
                        shared_with_old, words_missing: None, replace: d.reason == WORDS,
                    }),
                    Ok(Plan::Wait) => { burst.waited += 1; stuck.insert(d.item.id.clone()); }
                    Ok(Plan::Skip(why)) => writes.push(Write::Skip { item: d.item.id.clone(), why }),
                    Err(e) if outage(&e) => { burst.outage = Some(format!("{e:#}")); break 'burst; }
                    Err(e) => writes.push(Write::Failure { item: d.item.id.clone(), attempts: d.attempts, error: format!("{e:#}") }),
                }
            }
            if !to_embed.is_empty() {
                let inputs: Vec<Input> = to_embed.iter().map(|(_, i, _, _)| i.clone()).collect();
                // While the batch is at the model, `in_model_call()` is true: the app's `more` then stops only for
                // shutdown or Arsenal's request for room, and the slice timer and queries wait for the answer. A cancel
                // during the call kills the worker, so a 5 s slice ending while the GPU worked reloaded the model every
                // slice (8 Dec, 18:07: the worker restarted every 3-25 s and audio ran at 2.9 a second).
                let results = { let _call = ModelCall::enter(); embedder.embed_batch(kind, &inputs, more) };
                burst.batches += 1;
                for ((d, _, span, words_missing), result) in to_embed.iter().zip(results) {
                    match result.and_then(|v| check(&v, model.dimensions).map(|()| v)) {
                        Ok(values) => {
                            // Fold (screen spans): after the model call, before the item row would count, a span whose
                            // vector matches the open span's anchor in the same app extends that span instead.
                            if kind == Kind::ScreenSpan {
                                if let Some((into, anchor)) = source.fold_target(db, &d.item)? {
                                    if super::cosine(&values, &anchor) >= v2params::current().fold_cosine {
                                        writes.push(Write::Fold { item: d.item.id.clone(), into, end_ns: d.item.end_ns, end_wall_ns: d.item.end_wall_ns });
                                        continue;
                                    }
                                }
                            }
                            let bytes = crate::audio::pcm_bytes(&values);
                            let vector_id = crate::hash(&bytes);
                            let data = zstd::bulk::compress(&bytes, 1)?;
                            writes.push(Write::Vector {
                                item: d.item.id.clone(), key: d.item.embed_key.clone(), vector_id, data: Some(data),
                                origin_item: d.item.id.clone(), input_span: *span, shared_with_old: false,
                                words_missing: Some(*words_missing), replace: d.reason == WORDS,
                            });
                        }
                        Err(e) if !item_fault(&e) => { burst.outage = Some(format!("{e:#}")); }
                        Err(e) => writes.push(Write::Failure { item: d.item.id.clone(), attempts: d.attempts, error: format!("{e:#}") }),
                    }
                }
            }
            let tally = commit(writer, &model, &runtime, writes, now())?;
            burst.embedded += tally.embedded;
            burst.reused += tally.reused;
            burst.folded += tally.folded;
            burst.skipped += tally.skipped;
            burst.failed += tally.failed;
            burst.retired += tally.retired;
            burst.vectors_replaced += tally.vectors_replaced;
            drop(claim);
            if burst.outage.is_some() || !more() { break 'burst; }
        }
        if !sent { break; }
    }
    Ok(burst)
}
thread_local! { static IN_MODEL_CALL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
/// Whether this thread is inside a burst's model call (a `more` callback asked from the embedder, not between batches).
pub fn in_model_call() -> bool { IN_MODEL_CALL.with(|c| c.get()) }
struct ModelCall(bool);
impl ModelCall {
    fn enter() -> Self { ModelCall(IN_MODEL_CALL.with(|c| c.replace(true))) }
}
impl Drop for ModelCall {
    fn drop(&mut self) { IN_MODEL_CALL.with(|c| c.set(self.0)); }
}
fn check(v: &[f32], dims: usize) -> Result<()> {
    anyhow::ensure!(v.len() == dims && v.iter().all(|x| x.is_finite()), "embedding result geometry/nonfinite values");
    anyhow::ensure!(v.iter().any(|x| *x != 0.0), "zero embedding");
    Ok(())
}

/// One write of a batch's transaction.
#[derive(Clone, Debug)]
pub enum Write {
    Vector {
        item: String,
        key: String,
        vector_id: String,
        /// None: reuse of an existing blob.
        data: Option<Vec<u8>>,
        origin_item: String,
        input_span: Option<(u64, u64)>,
        shared_with_old: bool,
        /// Some: set the item's `words_missing` flag to this.
        words_missing: Option<bool>,
        /// The words re-embed: replaces the item's row (the one allowed `vectors_replaced`).
        replace: bool,
    },
    Fold { item: String, into: String, end_ns: Option<u64>, end_wall_ns: Option<u64> },
    Skip { item: String, why: &'static str },
    Failure { item: String, attempts: i64, error: String },
}
#[derive(Default, Debug)]
pub struct Tally {
    pub embedded: usize,
    pub reused: usize,
    pub folded: usize,
    pub skipped: usize,
    pub failed: usize,
    pub retired: usize,
    pub vectors_replaced: usize,
}
/// Commit one batch's writes in one transaction through `writer`.
pub fn commit(writer: &dyn Writer, model: &crate::timeline::Model, runtime: &str, writes: Vec<Write>, now: u64) -> Result<Tally> {
    if writes.is_empty() { return Ok(Tally::default()); }
    let (model_id, version, dims, runtime) = (model.id.clone(), model.version.clone(), model.dimensions as i64, runtime.to_owned());
    let out = std::sync::Arc::new(Mutex::new(Tally::default()));
    let tally = out.clone();
    writer.write(Box::new(move |db| {
        let mut t = Tally::default();
        for w in &writes {
            match w {
                Write::Vector { item, key, vector_id, data, origin_item, input_span, shared_with_old, words_missing, replace } => {
                    // The item may have been forgotten during inference: nothing to attach to.
                    let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM main.embed_items WHERE id=?1)", [item], |r| r.get(0))?;
                    if !exists {
                        db.execute("DELETE FROM main.embed_queue WHERE item_id=?1", [item])?;
                        continue;
                    }
                    let mut shared = *shared_with_old;
                    match data {
                        Some(bytes) => {
                            let added = db.execute("INSERT OR IGNORE INTO main.vectors VALUES(?1,?2,?3)", params![vector_id, dims, bytes])?;
                            if added == 0 { shared = true; }
                        }
                        None => {
                            // Reuse: the blob must still exist (a forget may have removed it since planning).
                            // Count it as a failed attempt so the burst does not plan the same row again forever.
                            let present: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM main.vectors WHERE id=?1)", [vector_id], |r| r.get(0))?;
                            if !present {
                                db.execute("UPDATE main.embed_queue SET attempts=attempts+1,error='reused vector vanished',retired=(attempts+1>=?3),ready_wall_ns=?2 WHERE item_id=?1",
                                    params![item, now.saturating_add(v2params::BACKOFF_NS) as i64, v2params::RETIRE_AFTER])?;
                                t.failed += 1;
                                continue;
                            }
                        }
                    }
                    let (s, e) = input_span.map(|(s, e)| (Some(s as i64), Some(e as i64))).unwrap_or((None, None));
                    let sql = if *replace {
                        "INSERT OR REPLACE INTO main.embed_vectors(item_id,model_id,model_version,dimensions,runtime,embed_key,vector_id,origin_item,input_start_ns,input_end_ns,shared_with_old,created_wall_ns) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)"
                    } else {
                        "INSERT OR IGNORE INTO main.embed_vectors(item_id,model_id,model_version,dimensions,runtime,embed_key,vector_id,origin_item,input_start_ns,input_end_ns,shared_with_old,created_wall_ns) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)"
                    };
                    let had: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM main.embed_vectors WHERE item_id=?1 AND model_version=?2)", params![item, version], |r| r.get(0))?;
                    let n = db.execute(sql, params![item, model_id, version, dims, runtime, key, vector_id, origin_item, s, e, shared as i64, now as i64])?;
                    if n > 0 {
                        if had { t.vectors_replaced += 1; }
                        db.execute("INSERT INTO main.embed_changes(item_id,op) VALUES(?1,'put')", [item])?;
                        if data.is_some() { t.embedded += 1; } else { t.reused += 1; }
                        if let Some(m) = words_missing {
                            db.execute("UPDATE main.embed_items SET words_missing=?2 WHERE id=?1", params![item, *m as i64])?;
                        }
                    }
                    db.execute("DELETE FROM main.embed_queue WHERE item_id=?1", [item])?;
                }
                Write::Fold { item, into, end_ns, end_wall_ns } => {
                    // A candidate still open (its end not yet known) cannot hand its stretch to the matched span:
                    // deleting it would leave that stretch with no span. It keeps its row and points at the matched
                    // span's vector instead (a reuse, origin = that vector's own origin): no blob, no model output kept.
                    if end_ns.is_none() {
                        let target: Option<(String, String, String)> = db.query_row(
                            "SELECT vector_id,origin_item,embed_key FROM main.embed_vectors WHERE item_id=?1 AND model_version=?2",
                            params![into, version], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
                        if let Some((vector_id, origin, _)) = target {
                            let key: String = db.query_row("SELECT embed_key FROM main.embed_items WHERE id=?1", [item], |r| r.get(0)).optional()?.unwrap_or_default();
                            let n = db.execute("INSERT OR IGNORE INTO main.embed_vectors(item_id,model_id,model_version,dimensions,runtime,embed_key,vector_id,origin_item,input_start_ns,input_end_ns,shared_with_old,created_wall_ns) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,NULL,NULL,0,?9)",
                                params![item, model_id, version, dims, runtime, key, vector_id, origin, now as i64])?;
                            if n > 0 { db.execute("INSERT INTO main.embed_changes(item_id,op) VALUES(?1,'put')", [item])?; }
                            db.execute("DELETE FROM main.embed_queue WHERE item_id=?1", [item])?;
                            t.folded += 1;
                            continue;
                        }
                        // The matched span lost its vector meanwhile: try this one again shortly.
                        db.execute("UPDATE main.embed_queue SET ready_wall_ns=?2 WHERE item_id=?1", params![item, now.saturating_add(v2params::BATCH_WAIT_NS) as i64])?;
                        continue;
                    }
                    // The folded candidate's row is derived data: it goes, and the span it matched grows.
                    if let (Some(e), Some(w)) = (end_ns, end_wall_ns) {
                        db.execute("UPDATE main.embed_items SET end_ns=max(coalesce(end_ns,0),?2),end_wall_ns=max(coalesce(end_wall_ns,0),?3) WHERE id=?1 AND state<>'open'", params![into, *e as i64, *w as i64])?;
                    }
                    db.execute("DELETE FROM main.embed_item_lines WHERE item_id=?1", [item])?;
                    db.execute("DELETE FROM main.embed_items WHERE id=?1 AND NOT EXISTS(SELECT 1 FROM main.embed_vectors WHERE item_id=?1)", [item])?;
                    db.execute("DELETE FROM main.embed_queue WHERE item_id=?1", [item])?;
                    t.folded += 1;
                }
                Write::Skip { item, why } => {
                    // Once per reason: a live chunk re-queued by new words was skipped again and again (8 Dec: one rule
                    // had grown to 620 characters of " skip:mic_bleed").
                    db.execute("UPDATE main.embed_items SET presence_rule=coalesce(presence_rule,'')||?2 WHERE id=?1 AND instr(coalesce(presence_rule,''),?2)=0", params![item, format!(" skip:{why}")])?;
                    db.execute("DELETE FROM main.embed_queue WHERE item_id=?1", [item])?;
                    t.skipped += 1;
                }
                Write::Failure { item, attempts, error } => {
                    let attempts = attempts + 1;
                    let retire = attempts >= v2params::RETIRE_AFTER;
                    let backoff = v2params::BACKOFF_NS.saturating_mul(1u64 << (attempts - 1).clamp(0, 16));
                    let error: String = error.chars().take(1024).collect();
                    db.execute(
                        "UPDATE main.embed_queue SET attempts=?2,error=?3,retired=?4,ready_wall_ns=?5 WHERE item_id=?1",
                        params![item, attempts, error, retire as i64, now.saturating_add(backoff).min(i64::MAX as u64) as i64],
                    )?;
                    t.failed += 1;
                    if retire { t.retired += 1; }
                }
            }
        }
        *tally.lock().unwrap() = t;
        Ok(())
    }))?;
    let t = std::mem::take(&mut *out.lock().unwrap());
    Ok(t)
}

/// Retire an item at once (media that failed to decode twice under the compaction reader lock with a freshly
/// resolved pack).
pub fn retire(db: &Connection, item_id: &str, error: &str) -> Result<()> {
    db.execute("UPDATE main.embed_queue SET retired=1,error=?2 WHERE item_id=?1", params![item_id, error])?;
    Ok(())
}
