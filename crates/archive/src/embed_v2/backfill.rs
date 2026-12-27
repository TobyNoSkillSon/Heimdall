//! Night B step B2: the backfill (SPEC §4, §6 B2). Inside the app, through its writer and its one worker, never the
//! daytime idle gate. It embeds the history items the projection queued with `reason='backfill'`, reuse first, in warm
//! batches of 8 (`queue::run_burst` with `force`), and refuses to start on the file media path (SPEC §0 Dependencies:
//! on today's temporary files the backfill would write ≈48 GB in one night).
//!
//! Order: `run_burst` takes due rows oldest `ready_wall_ns` first and batches them per kind. The projection queues
//! history rows with `ready_wall_ns` = the item's start wall time, so the backfill walks each day in time order and
//! a display's spans come in their own order (which the fingerprint reuse relies on).
//!
//! Each call does a bounded slice of work (`SLICE_NS`, about a minute) and returns, so the caller interleaves live
//! work, writes `status.json` and checks AC power and swap between calls. A worker outage stops the call without
//! counting against any item; the next call resumes from the queue (nothing is held outside it).
use super::queue::{self, Source, Writer};
use super::Embedder;
use anyhow::Result;
use rusqlite::Connection;
use std::time::{Duration, Instant};

/// Work per call before returning to the caller.
pub const SLICE: Duration = Duration::from_secs(60);

#[derive(Default, Debug, Clone, serde::Serialize)]
pub struct BackfillStats {
    pub batches: u64,
    pub embedded: u64,
    pub reused: u64,
    pub folded: u64,
    pub skipped: u64,
    pub failed: u64,
    pub retired: u64,
    pub vectors_replaced: u64,
    /// Backfill rows still waiting (not retired) after this call.
    pub queued_left: u64,
    /// Nothing left to backfill (only retired rows remain).
    pub done: bool,
    /// Why the backfill did not start (file media path); nothing was embedded.
    pub refused: Option<String>,
}

/// Backfill rows not yet embedded and not retired.
pub fn queued(db: &Connection) -> Result<u64> {
    Ok(db.query_row(
        "SELECT count(*) FROM main.embed_queue WHERE reason=?1 AND retired=0",
        [queue::BACKFILL],
        |r| r.get::<_, i64>(0),
    )? as u64)
}

/// Run one bounded slice of the backfill. Stops when `more()` says so, after `SLICE`, on an outage, or when no
/// backfill row is due. Resumable: call again until `done`.
pub fn backfill(
    db: &Connection,
    writer: &dyn Writer,
    embedder: &mut dyn Embedder,
    source: &mut dyn Source,
    more: &mut dyn FnMut() -> bool,
) -> Result<BackfillStats> {
    backfill_for(db, writer, embedder, source, more, SLICE, &mut crate::wall_ns)
}

/// `backfill` with an explicit slice length and clock (tests).
pub fn backfill_for(
    db: &Connection,
    writer: &dyn Writer,
    embedder: &mut dyn Embedder,
    source: &mut dyn Source,
    more: &mut dyn FnMut() -> bool,
    slice: Duration,
    now: &mut dyn FnMut() -> u64,
) -> Result<BackfillStats> {
    let mut stats = BackfillStats::default();
    if !embedder.in_memory_media() {
        stats.refused = Some(format!(
            "backfill refused: the embedder sends media through temporary files ({}); it needs the in-memory media path",
            embedder.runtime()
        ));
        stats.queued_left = queued(db)?;
        return Ok(stats);
    }
    if !embedder.bulk_allowed() {
        stats.queued_left = queued(db)?;
        stats.done = stats.queued_left == 0;
        return Ok(stats);
    }
    let started = Instant::now();
    let mut go = || more() && started.elapsed() < slice;
    embedder.set_bulk(true);
    let run = (|| -> Result<()> {
        loop {
            if !go() {
                break;
            }
            let burst = queue::run_burst(db, writer, embedder, source, now, true, &mut go)?;
            stats.batches += burst.batches as u64;
            stats.embedded += burst.embedded as u64;
            stats.reused += burst.reused as u64;
            stats.folded += burst.folded as u64;
            stats.skipped += burst.skipped as u64;
            stats.failed += burst.failed as u64;
            stats.retired += burst.retired as u64;
            stats.vectors_replaced += burst.vectors_replaced as u64;
            let progressed = burst.embedded + burst.reused + burst.folded + burst.skipped + burst.failed;
            // An outage, or a burst that only waited (reuse sources not yet committed elsewhere): stop this slice.
            if burst.outage.is_some() || progressed == 0 {
                break;
            }
        }
        Ok(())
    })();
    embedder.set_bulk(false);
    run?;
    stats.queued_left = queued(db)?;
    stats.done = stats.queued_left == 0;
    Ok(stats)
}
