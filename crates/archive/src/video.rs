//! Durable, per-display encoded video on capture's monotonic clock. Each sample
//! is an independently committed pack blob; a segment is a bounded codec epoch,
//! not a loose movie that needs a final trailer after a crash.
use crate::{compact, hash, store, DAY_NS};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[cfg(target_os = "macos")]
#[path = "video_native.rs"]
pub mod native;

pub const SEGMENT_NS: u64 = 60_000_000_000;
/// The reserved display number of Seeing's camera footage (personal edition): its epochs live beside the screen's in
/// `video_segments`, so the one `screen` forget cuts them the same way and the compactor tiers them; readers of the
/// screen (search's screen states, frames, clips) skip it. No CoreGraphics display has this number.
pub const CAMERA_DISPLAY: u32 = 0xFFFF_FFF0;
// The camera's footage is kept as it was recorded, for good: its size, its frame rate, its encoded bytes. Toby, 1 Dec
// 22:10: "let's just store the camera resolution fully from now on. Let's not compact it after some time, let's not
// lower the resolution… keep it fully in the archive. And then if the disk on the Mac is going to run full, then we'll
// think about doing something." This replaces his 17 Nov 22:45 rule (1080p 30 fps for a day, then 720p at 10 fps);
// footage already shrunk under it stays as it is. Tiering only moves a camera epoch's samples, byte for byte, from the
// hot pack into its month pack (`Kept::of` is `None`).
pub const MAX_SAMPLE_BYTES: usize = 32 << 20;
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Geometry {
    pub display: u32,
    pub x: f64,
    pub y: f64,
    pub width: u32,
    pub height: u32,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Format {
    pub width: u32,
    pub height: u32,
    pub hvcc: Vec<u8>,
    pub parameters: Vec<Vec<u8>>,
}
#[derive(Clone, Debug)]
pub struct Sample {
    pub host_ns: u64,
    pub end_ns: u64,
    pub key: bool,
    pub data: Vec<u8>,
}
#[derive(Clone, Debug)]
pub struct Segment {
    pub id: i64,
    pub session: i64,
    pub geometry: Geometry,
    pub format: Format,
    pub start_ns: u64,
    pub end_ns: u64,
    pub wall_ns: u64,
    pub fps: u32,
    pub tier: String,
    pub closed: bool,
}

pub fn schema() -> &'static str {
    "
CREATE TABLE IF NOT EXISTS video_segments(id INTEGER PRIMARY KEY,session INTEGER NOT NULL,display INTEGER NOT NULL,geometry TEXT NOT NULL,format TEXT NOT NULL,start_ns INTEGER NOT NULL,end_ns INTEGER NOT NULL,wall_ns INTEGER NOT NULL,fps INTEGER NOT NULL,tier TEXT NOT NULL,closed INTEGER NOT NULL DEFAULT 0,owner_pid INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS video_time ON video_segments(session,display,start_ns);
CREATE INDEX IF NOT EXISTS video_age ON video_segments(tier,closed,wall_ns);
CREATE TABLE IF NOT EXISTS video_samples(segment INTEGER NOT NULL,host_ns INTEGER NOT NULL,end_ns INTEGER NOT NULL,keyframe INTEGER NOT NULL,sha256 TEXT NOT NULL,pack TEXT NOT NULL,PRIMARY KEY(segment,host_ns)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS video_blob ON video_samples(sha256,pack);
CREATE TABLE IF NOT EXISTS video_gaps(id INTEGER PRIMARY KEY,session INTEGER NOT NULL,display INTEGER NOT NULL,host_ns INTEGER NOT NULL,reason TEXT NOT NULL);
"
}

pub fn key(sha: &str) -> String {
    format!("v/{sha}")
}
/// Per store (canonical root), bumped each time a forget (`forget.rs`) closes an epoch a recorder of this process may
/// still be writing. A recorder compares it with the value it began its epoch under and starts a new epoch (a new
/// keyframe) when it changed: the next sample of the old one would follow frames that are gone.
fn forgotten() -> &'static std::sync::Mutex<std::collections::HashMap<PathBuf, u64>> {
    static FORGOTTEN: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<PathBuf, u64>>> = std::sync::OnceLock::new();
    FORGOTTEN.get_or_init(Default::default)
}
pub fn forget_generation(root: &Path) -> u64 {
    let key = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    forgotten().lock().unwrap().get(&key).copied().unwrap_or(0)
}
pub(crate) fn bump_forget_generation(root: &Path) {
    let key = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    *forgotten().lock().unwrap().entry(key).or_default() += 1;
}
/// The recording's writes go through the store's writer (`live.rs`), batched (`Batch`): samples, coverage and their rows
/// wait in memory for about a second (`BATCH_NS`), then one writer job takes them all. Its preparation commits the
/// batch's blobs to the hot pack in one durable transaction, on the writer's thread, before the index transaction that
/// references them; the job re-checks each blob under the index write lock, like the audio and image writers. Until
/// 8 Dec every sample was a full-sync pack commit on the screen callback plus a full-sync index commit it waited for,
/// and every idle callback another one: about ten F_FULLFSYNC a second (bug notes 2026-12-08T00-06-09 item 6,
/// 2026-12-07T22-26-50 item 3). The batch's rows commit at `synchronous=NORMAL`: an app crash loses at most the batch
/// still in memory (about a second of frames); a power cut may also lose the rows of the last commits before the next
/// full-sync one. The screen callback waits for a batch's commit at most `live::COMMIT_WAIT`, once a second and only
/// while the writer keeps up; an epoch's first row waits at most `BEGIN_WAIT`. Readers in this process (`at`, `range`,
/// `samples`, `live::settle`) hand the batch over first, so they see every frame recorded so far.
/// Operation counters for offline regression fixtures (relaxed atomics; zero I/O or lock overhead).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WriteCounters {
    pub writer_opens: u64,
    pub sample_hashes: u64,
    pub sample_inserts: u64,
    pub sample_updates: u64,
    pub segment_end_updates: u64,
    pub segment_format_parses: u64,
    pub extend_db_ops: u64,
    pub hvs_file_opens: u64,
    pub timeline_relation_rewrites: u64,
    pub moment_refreshes: u64,
    pub image_hashes: u64,
    pub hevc_format_extractions: u64,
    pub tier_rgb_copies: u64,
    pub screen_event_json_parses: u64,
    pub project_sample_rows_scanned: u64,
    pub detector_grid_allocs: u64,
    pub backfill_rgb_copies: u64,
    pub frames_index_opens: u64,
    pub tier_420_fallbacks: u64,
}
impl WriteCounters {
    pub fn delta(self, before: Self) -> Self {
        Self {
            writer_opens: self.writer_opens.saturating_sub(before.writer_opens),
            sample_hashes: self.sample_hashes.saturating_sub(before.sample_hashes),
            sample_inserts: self.sample_inserts.saturating_sub(before.sample_inserts),
            sample_updates: self.sample_updates.saturating_sub(before.sample_updates),
            segment_end_updates: self.segment_end_updates.saturating_sub(before.segment_end_updates),
            segment_format_parses: self.segment_format_parses.saturating_sub(before.segment_format_parses),
            extend_db_ops: self.extend_db_ops.saturating_sub(before.extend_db_ops),
            hvs_file_opens: self.hvs_file_opens.saturating_sub(before.hvs_file_opens),
            timeline_relation_rewrites: self.timeline_relation_rewrites.saturating_sub(before.timeline_relation_rewrites),
            moment_refreshes: self.moment_refreshes.saturating_sub(before.moment_refreshes),
            image_hashes: self.image_hashes.saturating_sub(before.image_hashes),
            hevc_format_extractions: self.hevc_format_extractions.saturating_sub(before.hevc_format_extractions),
            tier_rgb_copies: self.tier_rgb_copies.saturating_sub(before.tier_rgb_copies),
            screen_event_json_parses: self.screen_event_json_parses.saturating_sub(before.screen_event_json_parses),
            project_sample_rows_scanned: self.project_sample_rows_scanned.saturating_sub(before.project_sample_rows_scanned),
            detector_grid_allocs: self.detector_grid_allocs.saturating_sub(before.detector_grid_allocs),
            backfill_rgb_copies: self.backfill_rgb_copies.saturating_sub(before.backfill_rgb_copies),
            frames_index_opens: self.frames_index_opens.saturating_sub(before.frames_index_opens),
            tier_420_fallbacks: self.tier_420_fallbacks.saturating_sub(before.tier_420_fallbacks),
        }
    }
}
mod metrics {
    use std::sync::atomic::{AtomicU64, Ordering};
    pub static WRITER_OPENS: AtomicU64 = AtomicU64::new(0);
    pub static SAMPLE_HASHES: AtomicU64 = AtomicU64::new(0);
    pub static SAMPLE_INSERTS: AtomicU64 = AtomicU64::new(0);
    pub static SAMPLE_UPDATES: AtomicU64 = AtomicU64::new(0);
    pub static SEGMENT_END_UPDATES: AtomicU64 = AtomicU64::new(0);
    pub static SEGMENT_FORMAT_PARSES: AtomicU64 = AtomicU64::new(0);
    pub static EXTEND_DB_OPS: AtomicU64 = AtomicU64::new(0);
    pub static HVS_FILE_OPENS: AtomicU64 = AtomicU64::new(0);
    pub static TIMELINE_RELATION_REWRITES: AtomicU64 = AtomicU64::new(0);
    pub static MOMENT_REFRESHES: AtomicU64 = AtomicU64::new(0);
    pub static IMAGE_HASHES: AtomicU64 = AtomicU64::new(0);
    pub static HEVC_FORMAT_EXTRACTIONS: AtomicU64 = AtomicU64::new(0);
    pub static TIER_RGB_COPIES: AtomicU64 = AtomicU64::new(0);
    pub static SCREEN_EVENT_JSON_PARSES: AtomicU64 = AtomicU64::new(0);
    pub static PROJECT_SAMPLE_ROWS_SCANNED: AtomicU64 = AtomicU64::new(0);
    pub static DETECTOR_GRID_ALLOCS: AtomicU64 = AtomicU64::new(0);
    pub static BACKFILL_RGB_COPIES: AtomicU64 = AtomicU64::new(0);
    pub static FRAMES_INDEX_OPENS: AtomicU64 = AtomicU64::new(0);
    pub static TIER_420_FALLBACKS: AtomicU64 = AtomicU64::new(0);
    pub static VIDEO_IDLE_PREPARE_SKIPS: AtomicU64 = AtomicU64::new(0);
    #[inline]
    pub fn bump(c: &AtomicU64) {
        c.fetch_add(1, Ordering::Relaxed);
    }
    #[inline]
    pub fn add(c: &AtomicU64, n: u64) {
        c.fetch_add(n, Ordering::Relaxed);
    }
    #[inline]
    pub fn get(c: &AtomicU64) -> u64 {
        c.load(Ordering::Relaxed)
    }
}
#[doc(hidden)]
pub fn write_counters() -> WriteCounters {
    WriteCounters {
        writer_opens: metrics::get(&metrics::WRITER_OPENS),
        sample_hashes: metrics::get(&metrics::SAMPLE_HASHES),
        sample_inserts: metrics::get(&metrics::SAMPLE_INSERTS),
        sample_updates: metrics::get(&metrics::SAMPLE_UPDATES),
        segment_end_updates: metrics::get(&metrics::SEGMENT_END_UPDATES),
        segment_format_parses: metrics::get(&metrics::SEGMENT_FORMAT_PARSES),
        extend_db_ops: metrics::get(&metrics::EXTEND_DB_OPS),
        hvs_file_opens: metrics::get(&metrics::HVS_FILE_OPENS),
        timeline_relation_rewrites: metrics::get(&metrics::TIMELINE_RELATION_REWRITES),
        moment_refreshes: metrics::get(&metrics::MOMENT_REFRESHES),
        image_hashes: metrics::get(&metrics::IMAGE_HASHES),
        hevc_format_extractions: metrics::get(&metrics::HEVC_FORMAT_EXTRACTIONS),
        tier_rgb_copies: metrics::get(&metrics::TIER_RGB_COPIES),
        screen_event_json_parses: metrics::get(&metrics::SCREEN_EVENT_JSON_PARSES),
        project_sample_rows_scanned: metrics::get(&metrics::PROJECT_SAMPLE_ROWS_SCANNED),
        detector_grid_allocs: metrics::get(&metrics::DETECTOR_GRID_ALLOCS),
        backfill_rgb_copies: metrics::get(&metrics::BACKFILL_RGB_COPIES),
        frames_index_opens: metrics::get(&metrics::FRAMES_INDEX_OPENS),
        tier_420_fallbacks: metrics::get(&metrics::TIER_420_FALLBACKS),
    }
}
/// A row write of the batched screen writer, counted in the process-wide counters and, in tests, by index file.
#[derive(Clone, Copy)]
enum RowWrite {
    SampleInsert,
    SampleUpdate,
    SegmentEndUpdate,
    Extend,
}
/// Counts one row write in transaction `tx` (`write_counters`). Tests also read it by the index file it went to
/// (`tx_counts`), so a test's counts are its own store's while other tests write theirs in parallel.
fn count_row_write(tx: &rusqlite::Connection, write: RowWrite) {
    metrics::bump(match write {
        RowWrite::SampleInsert => &metrics::SAMPLE_INSERTS,
        RowWrite::SampleUpdate => &metrics::SAMPLE_UPDATES,
        RowWrite::SegmentEndUpdate => &metrics::SEGMENT_END_UPDATES,
        RowWrite::Extend => &metrics::EXTEND_DB_OPS,
    });
    #[cfg(test)]
    if let Some(path) = tx.path() {
        let mut all = TX_COUNTS.lock().unwrap();
        let c = all.entry(path.to_owned()).or_default();
        match write {
            RowWrite::SampleInsert => c.sample_inserts += 1,
            RowWrite::SampleUpdate => c.sample_updates += 1,
            RowWrite::SegmentEndUpdate => c.segment_end_updates += 1,
            RowWrite::Extend => c.extend_db_ops += 1,
        }
    }
    #[cfg(not(test))]
    let _ = tx;
}
/// Tests only: `count_row_write`'s counts by index file (`Connection::path`).
#[cfg(test)]
static TX_COUNTS: std::sync::Mutex<std::collections::BTreeMap<String, WriteCounters>> = std::sync::Mutex::new(std::collections::BTreeMap::new());
/// Tests only: the row writes made in the index under `root` so far.
#[cfg(test)]
fn tx_counts(root: &Path) -> WriteCounters {
    let index = root.join(store::INDEX);
    let names: Vec<String> = [Some(index.clone()), index.canonicalize().ok()].into_iter().flatten().filter_map(|p| p.to_str().map(str::to_owned)).collect();
    TX_COUNTS.lock().unwrap().iter().filter(|(k, _)| names.iter().any(|n| n == *k)).fold(WriteCounters::default(), |mut sum, (_, c)| {
        sum.sample_inserts += c.sample_inserts;
        sum.sample_updates += c.sample_updates;
        sum.segment_end_updates += c.segment_end_updates;
        sum.extend_db_ops += c.extend_db_ops;
        sum
    })
}
pub(crate) fn count_sample_hash() { metrics::bump(&metrics::SAMPLE_HASHES); }
pub(crate) fn count_hvs_file_open() { metrics::bump(&metrics::HVS_FILE_OPENS); }
pub(crate) fn count_timeline_relation_rewrite() { metrics::bump(&metrics::TIMELINE_RELATION_REWRITES); }
pub(crate) fn count_moment_refresh() { metrics::bump(&metrics::MOMENT_REFRESHES); }
pub(crate) fn count_image_hash() { metrics::bump(&metrics::IMAGE_HASHES); }
#[cfg(target_os = "macos")]
pub(crate) fn count_hevc_format_extraction() { metrics::bump(&metrics::HEVC_FORMAT_EXTRACTIONS); }
pub(crate) fn count_screen_event_json_parse() { metrics::bump(&metrics::SCREEN_EVENT_JSON_PARSES); }
pub(crate) fn count_project_sample_rows(n: u64) { metrics::add(&metrics::PROJECT_SAMPLE_ROWS_SCANNED, n); }
pub(crate) fn count_detector_grid_alloc() { metrics::bump(&metrics::DETECTOR_GRID_ALLOCS); }
pub(crate) fn count_backfill_rgb_copy() { metrics::bump(&metrics::BACKFILL_RGB_COPIES); }
pub(crate) fn count_frames_index_open() { metrics::bump(&metrics::FRAMES_INDEX_OPENS); }

pub struct Writer {
    root: PathBuf,
    canonical_root: PathBuf,
    session: i64,
    queue: crate::live::Queue,
}
/// Host time a batch spans before it is handed over (or `BATCH_WALL` of wall time, or `BATCH_BYTES` of samples).
/// Raised from 1 s to 5 s (audit 25 Dec 2026) to reduce index WAL write amplification 5x while keeping memory bounded.
pub const BATCH_NS: u64 = 5_000_000_000;
pub const BATCH_WALL: std::time::Duration = std::time::Duration::from_secs(5);
pub const BATCH_BYTES: usize = 16 << 20;
type BatchJob = Box<dyn FnMut(&rusqlite::Connection) -> Result<()> + Send>;
/// Whose write a batched job is: an epoch's ID, or a display's gap (`gap_owner`). A hand-over returns an error only to
/// the write's owner; the screen and the camera share one batch, and one's error never fails the other.
type Owner = i64;
fn gap_owner(display: u32) -> Owner {
    -1 - display as i64
}
struct AppendItem {
    segment: i64,
    session: i64,
    host_ns: u64,
    end_ns: u64,
    keyframe: bool,
    sha: String,
    job_blob: String,
    job_data: std::sync::Arc<Vec<u8>>,
    at: std::sync::Arc<std::sync::OnceLock<String>>,
    generation: u64,
    observation: Option<crate::timeline::recording::Observation>,
}
struct ExtendItem {
    segment: i64,
    session: i64,
    max_end_ns: u64,
    observations: Vec<(u64, Option<u64>, crate::timeline::recording::Observation)>,
}
enum BatchItem {
    Append(AppendItem),
    Extend(ExtendItem),
    Job(BatchJob),
}
/// One store's screen writes not yet handed to the writer, in order.
#[derive(Default)]
struct Batch {
    blobs: Vec<Pending>,
    bytes: usize,
    jobs: Vec<(Owner, BatchItem)>,
    /// Index in `jobs` of the trailing `BatchItem::Extend` for each segment, so consecutive idle
    /// extensions for the same segment coalesce even when multiple displays interleave.
    trailing_extend: std::collections::HashMap<i64, usize>,
    first_ns: Option<u64>,
    since: Option<std::time::Instant>,
    /// Hand-overs of this batch the writer refused so far (kept for at most `REQUEUE_TRIES`).
    refused: u32,
}
/// One sample waiting in a batch: its epoch (whose file it goes to), blob key, bytes, and where the batch's preparation
/// put them (`at`: a `video_file` location, set once, so a batch the writer refused and took again is not appended twice).
#[derive(Clone)]
struct Pending {
    segment: i64,
    key: String,
    data: std::sync::Arc<Vec<u8>>,
    at: std::sync::Arc<std::sync::OnceLock<String>>,
}
/// The open epochs' sample files in this process, by store and epoch (`video_file::Appender`). An epoch's appender is
/// made when it begins and dropped when it closes; at most `APPENDERS` stay open per store (the oldest goes first, and
/// its later samples go to the hot pack).
type Appenders = std::sync::Mutex<std::collections::BTreeMap<(PathBuf, i64), crate::video_file::Appender>>;
fn appenders() -> &'static Appenders {
    static ALL: std::sync::OnceLock<Appenders> = std::sync::OnceLock::new();
    ALL.get_or_init(Default::default)
}
const APPENDERS: usize = 8;
fn store_key(root: &Path) -> PathBuf {
    root.canonicalize().unwrap_or_else(|_| root.to_path_buf())
}
/// Whether this process still appends to `file` (`video_file::release` keeps it).
pub fn appending(root: &Path, file: &str) -> bool {
    let key = store_key(root);
    appenders().lock().unwrap().iter().any(|((r, _), a)| *r == key && a.name() == file)
}
/// Drops an epoch's appender; returns its file's name.
fn drop_appender(root: &Path, segment: i64) -> Option<String> {
    appenders().lock().unwrap().remove(&(store_key(root), segment)).map(|a| a.name().to_owned())
}
/// Appends the batch's samples not yet placed to their epochs' files, one sync per file (in the writer, before the index
/// transaction that commits their rows). A sample whose epoch has no file, or whose append failed, stays unplaced and
/// goes into the hot pack as before.
fn place(root: &Path, pending: &[Pending]) {
    if pending.is_empty() {
        return;
    }
    let key = store_key(root);
    let mut by_epoch: std::collections::BTreeMap<i64, Vec<&Pending>> = std::collections::BTreeMap::new();
    for p in pending.iter().filter(|p| p.at.get().is_none()) {
        by_epoch.entry(p.segment).or_default().push(p);
    }
    let mut all = appenders().lock().unwrap();
    for (segment, samples) in by_epoch {
        let Some(appender) = all.get_mut(&(key.clone(), segment)) else { continue };
        match appender.append_raw(&samples.iter().map(|p| p.data.as_slice()).collect::<Vec<_>>()) {
            Ok(placed) => {
                for (p, &(offset, len)) in samples.iter().zip(&placed) {
                    let _ = p.at.set(crate::video_file::location_raw(appender.name(), offset, len));
                }
            }
            Err(e) => eprintln!("Screen recording: epoch {segment}'s samples not appended to its file ({e:#}); they go to the hot pack"),
        }
    }
}
/// Per store (canonical root): its batch, and the lock a hand-over holds from taking the batch until the writer has it,
/// so two hand-overs never reach the writer out of order.
#[derive(Default)]
struct Batching {
    batch: std::sync::Mutex<Batch>,
    handing: std::sync::Mutex<()>,
    /// A flusher hand-over is running for this store (one at a time, each on its own short thread, so a store whose
    /// writer is held never delays another's).
    flushing: std::sync::atomic::AtomicBool,
}
type AllBatches = std::sync::Mutex<std::collections::HashMap<PathBuf, std::sync::Arc<Batching>>>;
fn all_batches() -> &'static AllBatches {
    static ALL: std::sync::OnceLock<AllBatches> = std::sync::OnceLock::new();
    ALL.get_or_init(Default::default)
}
fn batching_canonical(key: &Path) -> std::sync::Arc<Batching> {
    let mut all = all_batches().lock().unwrap();
    if let Some(b) = all.get(key) {
        return b.clone();
    }
    all.entry(key.to_path_buf()).or_default().clone()
}
fn batching(root: &Path) -> std::sync::Arc<Batching> {
    let key = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    batching_canonical(&key)
}
/// A batch this old is handed over by the flusher thread even when no frame, close, reader or settle comes (a capture
/// stall, the Mac going to sleep mid-batch): a crash loses at most about this much, and other processes see the frames.
pub const FLUSH_AGE: std::time::Duration = std::time::Duration::from_secs(2);
/// Fallback retry delay only if spawning the store flush helper thread fails transiently.
const FLUSH_STEP: std::time::Duration = std::time::Duration::from_millis(250);
#[derive(Default)]
struct FlusherState {
    pending: bool,
    epoch: u64,
}
/// Whether any batch may hold writes; the flusher thread sleeps on it while none does (no wakes at rest), and sleeps
/// until the earliest batch's `FLUSH_AGE` deadline while active instead of polling every 250 ms.
fn flusher() -> &'static (std::sync::Mutex<FlusherState>, std::sync::Condvar) {
    static FLUSHER: std::sync::OnceLock<(std::sync::Mutex<FlusherState>, std::sync::Condvar)> = std::sync::OnceLock::new();
    FLUSHER.get_or_init(|| {
        std::thread::Builder::new()
            .name("heimdall-video-flush".into())
            .spawn(flush_loop)
            .expect("video batch flusher thread");
        (std::sync::Mutex::new(FlusherState::default()), std::sync::Condvar::new())
    })
}
/// Called after a write remains in a batch: wakes the flusher if it was parked.
fn pending_now() {
    let (state, wake) = flusher();
    let mut s = state.lock().unwrap();
    if !s.pending {
        s.pending = true;
        s.epoch = s.epoch.wrapping_add(1);
        wake.notify_all();
    }
}
/// Wakes the flusher after a store flush thread finishes so any newly queued batch is timed promptly.
fn wake_flusher() {
    let (state, wake) = flusher();
    let mut s = state.lock().unwrap();
    s.epoch = s.epoch.wrapping_add(1);
    wake.notify_all();
}
/// Exact duration until the earliest pending non-flushing batch reaches `FLUSH_AGE`, or `None` when idle.
fn next_flush_wait(batches: &[(Option<std::time::Instant>, bool)], now: std::time::Instant) -> Option<std::time::Duration> {
    let mut earliest: Option<std::time::Duration> = None;
    let mut any_flushing = false;
    for &(since, flushing) in batches {
        if flushing {
            any_flushing = true;
            continue;
        }
        if let Some(t) = since {
            let left = FLUSH_AGE.saturating_sub(now.saturating_duration_since(t));
            earliest = Some(match earliest {
                Some(cur) => cur.min(left),
                None => left,
            });
        }
    }
    earliest.or_else(|| any_flushing.then_some(FLUSH_AGE))
}
fn flush_loop() {
    let (state, wake) = flusher();
    loop {
        let seen_epoch = {
            let mut s = state.lock().unwrap();
            while !s.pending {
                s = wake.wait(s).unwrap();
            }
            s.epoch
        };
        let stores: Vec<(PathBuf, std::sync::Arc<Batching>)> = all_batches().lock().unwrap().iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        let mut states: Vec<(Option<std::time::Instant>, bool)> = Vec::with_capacity(stores.len());
        let mut spawn_failed = false;
        let now = std::time::Instant::now();
        for (root, b) in &stores {
            if !root.exists() {
                // The store is gone (a removed folder): nothing of its batch can be written.
                *b.batch.lock().unwrap() = Batch::default();
                all_batches().lock().unwrap().remove(root);
                continue;
            }
            let since = b.batch.lock().unwrap().since;
            let old = since.is_some_and(|t| now.saturating_duration_since(t) >= FLUSH_AGE);
            if old && !b.flushing.swap(true, std::sync::atomic::Ordering::AcqRel) {
                let (root, mine) = (root.clone(), b.clone());
                let spawned = std::thread::Builder::new().name("heimdall-video-flush-store".into()).spawn(move || {
                    flush_pending(&root);
                    mine.flushing.store(false, std::sync::atomic::Ordering::Release);
                    wake_flusher();
                });
                if spawned.is_err() {
                    b.flushing.store(false, std::sync::atomic::Ordering::Release);
                    spawn_failed = true;
                    states.push((since, false));
                } else {
                    states.push((since, true));
                }
            } else if old {
                states.push((since, true));
            } else {
                let flushing = b.flushing.load(std::sync::atomic::Ordering::Acquire);
                states.push((since, flushing));
            }
        }
        if let Some(mut wait) = next_flush_wait(&states, std::time::Instant::now()) {
            if spawn_failed {
                wait = wait.max(FLUSH_STEP);
            }
            if !wait.is_zero() {
                let s = state.lock().unwrap();
                if s.epoch == seen_epoch {
                    let _ = wake.wait_timeout(s, wait).unwrap();
                }
            }
            continue;
        }
        // Asleep again only when every batch is empty, decided under the flag's lock (a write entering a batch sets
        // the flag under it after the write is in).
        let mut s = state.lock().unwrap();
        if s.epoch == seen_epoch
            && all_batches()
                .lock()
                .unwrap()
                .values()
                .all(|b| b.batch.lock().unwrap().jobs.is_empty() && !b.flushing.load(std::sync::atomic::Ordering::Acquire))
        {
            s.pending = false;
        }
    }
}
/// Hands the store's batched screen writes to its writer now (a reader, `live::settle`, Quit) without waiting for the
/// commit. Errors are logged.
pub fn flush_pending(root: &Path) {
    let b = batching(root);
    if b.batch.lock().unwrap().jobs.is_empty() {
        return;
    }
    let Ok(queue) = crate::live::Queue::shared(root) else { return };
    if let Err(e) = hand_over(root, &queue, &b, None) {
        eprintln!("Screen recording: batch handed over with an error: {e:#}");
    }
}
/// Takes the batch and hands it to the writer as one relaxed job, waiting for its commit at most `live::COMMIT_WAIT`
/// (while the writer keeps up). With `owner`, returns the first error of that owner's writes; every other write's
/// error is logged. A batch the writer refused (its queue full, or stopped) goes back to the front of the store's batch.
fn hand_over(root: &Path, queue: &crate::live::Queue, b: &Batching, owner: Option<Owner>) -> Result<()> {
    if crate::live::on_writer() || crate::live::in_turn() {
        pending_now();
        return Ok(());
    }
    let _handing = b.handing.lock().unwrap();
    let batch = std::mem::take(&mut *b.batch.lock().unwrap());
    if batch.jobs.is_empty() {
        return Ok(());
    }
    let has_blobs = !batch.blobs.is_empty();
    let blobs = std::sync::Arc::new(batch.blobs);
    // One durable pack transaction for the batch's blobs, before the index transaction (a failure leaves each job to
    // write its own blob). Idle-only batches (`Extend`/`Job` with no new blobs) skip preparation entirely.
    let prepare: Option<crate::live::Prepare> = if has_blobs {
        let r = root.to_path_buf();
        let prepared = blobs.clone();
        Some(Box::new(move |_db| {
            // Each sample written once, to its epoch's file (`video_file`); only what has no file goes to the hot pack.
            place(&r, &prepared);
            let items: Vec<(String, &[u8])> = prepared.iter().filter(|p| p.at.get().is_none()).map(|p| (p.key.clone(), p.data.as_slice())).collect();
            if let Err(e) = store::put(&r, store::HOT, &items) {
                eprintln!("Screen recording: batch blobs not written ahead ({e:#}); each sample writes its own");
            }
        }))
    } else {
        metrics::bump(&metrics::VIDEO_IDLE_PREPARE_SKIPS);
        None
    };
    // Each write's own error, by owner, from the run that committed.
    let failed = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(Owner, String)>::new()));
    let ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let jobs = std::sync::Arc::new(std::sync::Mutex::new(batch.jobs));
    let (errors, started, held, run_root) = (failed.clone(), ran.clone(), jobs.clone(), root.to_path_buf());
    let written = queue.write_relaxed_prepared(prepare, move |tx| {
        started.store(true, std::sync::atomic::Ordering::Release);
        let mut errors = errors.lock().unwrap();
        errors.clear();
        let mut items = held.lock().unwrap();
        run_batch_items(tx, &run_root, &mut items, &mut errors)
    });
    let written = match written {
        Ok(w) => w,
        Err(e) => {
            // Kept for a later hand-over up to `REQUEUE_BYTES`; past that (a writer stopped for good) the batch goes,
            // as a refused write did before.
            let kept = b.batch.lock().unwrap().bytes + blobs.iter().map(|p| p.data.len()).sum::<usize>();
            if !ran.load(std::sync::atomic::Ordering::Acquire) && kept <= REQUEUE_BYTES && batch.refused < REQUEUE_TRIES {
                // Refused before it ran: nothing is lost; the writes go back, ahead of any batched since.
                {
                    let mut back = std::mem::take(&mut *jobs.lock().unwrap());
                    let mut batch_now = b.batch.lock().unwrap();
                    back.append(&mut batch_now.jobs);
                    batch_now.jobs = back;
                    batch_now.trailing_extend.clear();
                    let mut blobs_back = std::sync::Arc::try_unwrap(blobs).unwrap_or_else(|a| (*a).clone());
                    blobs_back.append(&mut batch_now.blobs);
                    batch_now.bytes = blobs_back.iter().map(|p| p.data.len()).sum();
                    batch_now.blobs = blobs_back;
                    batch_now.first_ns = batch.first_ns.or(batch_now.first_ns);
                    batch_now.since = batch.since.or(batch_now.since);
                    batch_now.refused = batch.refused + 1;
                }
                pending_now();
            } else if !ran.load(std::sync::atomic::Ordering::Acquire) {
                crate::live::lost_write();
                eprintln!("Screen recording: the writer refused {kept} bytes of batched frames; they are dropped ({e:#})");
            }
            return Err(e);
        }
    };
    if written == crate::live::Written::Now {
        let mut mine = None;
        for (o, e) in failed.lock().unwrap().drain(..) {
            if owner == Some(o) && mine.is_none() {
                mine = Some(e);
            } else {
                eprintln!("Screen recording: a batched write was dropped: {e}");
            }
        }
        if let Some(e) = mine {
            anyhow::bail!("{e}");
        }
    }
    Ok(())
}
/// Per-segment state cached within one writer transaction attempt (never persisted across retries). Cloned before each
/// item so an item that fails alone (its savepoint rolled back) puts back exactly what the earlier items left, their
/// pending segment end included.
#[derive(Clone)]
struct SegCache {
    session: i64,
    start_ns: u64,
    wall_ns: u64,
    fps: u32,
    closed: bool,
    hot: bool,
    format_json: String,
    decodes_alone: Option<bool>,
    /// Last committed `(host_ns, end_ns)` in `video_samples` for this segment.
    last_sample: Option<(u64, u64)>,
    /// Current `video_segments.end_ns` in memory; flushed once per batch (or before observe/close/gap).
    seg_end_ns: u64,
    seg_end_dirty: bool,
    /// When an intra-batch sample was pre-clipped to the next sample's `host_ns` to avoid an immediate
    /// `UPDATE video_samples` overwrite, store `(host_ns, original_end_ns)` so it is restored if the
    /// following sample fails or is dropped.
    deferred_unclip: Option<(u64, u64)>,
}

fn load_seg<'a>(
    tx: &rusqlite::Connection,
    segs: &'a mut std::collections::HashMap<i64, Option<SegCache>>,
    segment: i64,
) -> Result<Option<&'a mut SegCache>> {
    if !segs.contains_key(&segment) {
        let meta: Option<(i64, u64, u64, u64, u32, String, bool, String)> = tx
            .prepare_cached("SELECT session,start_ns,end_ns,wall_ns,fps,tier,closed,format FROM video_segments WHERE id=?1")?
            .query_row([segment], |r| {
                Ok((
                    r.get(0)?,
                    r.get::<_, i64>(1)? as u64,
                    r.get::<_, i64>(2)? as u64,
                    r.get::<_, i64>(3)? as u64,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            })
            .optional()?;
        let entry = match meta {
            Some((session, start_ns, end_ns, wall_ns, fps, tier, closed, format_json)) => {
                let last_sample: Option<(u64, u64)> = tx
                    .prepare_cached("SELECT host_ns,end_ns FROM video_samples WHERE segment=?1 ORDER BY host_ns DESC LIMIT 1")?
                    .query_row([segment], |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64)))
                    .optional()?;
                Some(SegCache {
                    session,
                    start_ns,
                    wall_ns,
                    fps,
                    closed,
                    hot: tier == "hot",
                    format_json,
                    decodes_alone: None,
                    last_sample,
                    seg_end_ns: end_ns,
                    seg_end_dirty: false,
                    deferred_unclip: None,
                })
            }
            None => None,
        };
        segs.insert(segment, entry);
    }
    Ok(segs.get_mut(&segment).and_then(|o| o.as_mut()))
}

fn flush_seg_end(tx: &rusqlite::Connection, seg: &mut SegCache, segment: i64) -> Result<()> {
    if seg.seg_end_dirty {
        count_row_write(tx, RowWrite::SegmentEndUpdate);
        tx.prepare_cached("UPDATE video_segments SET end_ns=?2 WHERE id=?1")?
            .execute(params![segment, seg.seg_end_ns as i64])?;
        seg.seg_end_dirty = false;
    }
    Ok(())
}

fn flush_all_seg_ends(
    tx: &rusqlite::Connection,
    segs: &mut std::collections::HashMap<i64, Option<SegCache>>,
) -> Result<()> {
    for (&segment, entry) in segs.iter_mut() {
        if let Some(seg) = entry.as_mut() {
            flush_seg_end(tx, seg, segment)?;
        }
    }
    Ok(())
}

fn restore_unclip_sql(tx: &rusqlite::Connection, segment: i64, prev_host: u64, orig_end: u64) -> Result<()> {
    count_row_write(tx, RowWrite::SampleUpdate);
    tx.prepare_cached("UPDATE video_samples SET end_ns=?3 WHERE segment=?1 AND host_ns=?2")?
        .execute(params![segment, prev_host as i64, orig_end as i64])?;
    count_row_write(tx, RowWrite::SegmentEndUpdate);
    tx.prepare_cached("UPDATE video_segments SET end_ns=max(end_ns,?2) WHERE id=?1")?
        .execute(params![segment, orig_end as i64])?;
    Ok(())
}

fn seg_decodes_alone(seg: &mut SegCache) -> bool {
    *seg.decodes_alone.get_or_insert_with(|| {
        metrics::bump(&metrics::SEGMENT_FORMAT_PARSES);
        serde_json::from_str::<Format>(&seg.format_json).is_ok_and(|f| f.parameters.is_empty())
    })
}

fn forgotten_from_origin(
    tx: &rusqlite::Connection,
    start: u64,
    wall: u64,
    from: u64,
    to: u64,
) -> Result<Option<u64>> {
    let lo = wall.saturating_add(from.saturating_sub(start));
    let hi = wall.saturating_add(to.saturating_sub(start));
    if hi <= lo {
        return Ok(None);
    }
    let ranges = crate::input::forgotten_screen_ranges_between(tx, lo, hi - 1)?;
    Ok(ranges
        .iter()
        .filter(|(a, b)| *a < hi && *b > lo)
        .map(|(a, _)| start.saturating_add((*a).max(lo) - wall))
        .min())
}

fn next_append_host(items: &[(Owner, BatchItem)], after_idx: usize, segment: i64, cur_host: u64) -> Option<u64> {
    for (owner, item) in &items[after_idx + 1..] {
        if matches!(item, BatchItem::Job(_)) {
            return None;
        }
        if *owner != segment {
            continue;
        }
        return match item {
            BatchItem::Append(next) if next.host_ns > cur_host => Some(next.host_ns),
            _ => None,
        };
    }
    None
}

fn run_batch_items(
    tx: &rusqlite::Connection,
    root: &Path,
    items: &mut [(Owner, BatchItem)],
    errors: &mut Vec<(Owner, String)>,
) -> Result<()> {
    let has_screen_forgets = crate::input::has_forgotten_screen_ranges(tx)?;
    let mut segs: std::collections::HashMap<i64, Option<SegCache>> = std::collections::HashMap::new();
    let len = items.len();
    for idx in 0..len {
        let owner = items[idx].0;
        let is_job = matches!(items[idx].1, BatchItem::Job(_));
        if is_job {
            flush_all_seg_ends(tx, &mut segs)?;
            segs.clear();
            tx.execute_batch("SAVEPOINT video_item")?;
            let outcome = match &mut items[idx].1 {
                BatchItem::Job(job) => job(tx),
                _ => unreachable!(),
            };
            match outcome {
                Ok(()) => tx.execute_batch("RELEASE video_item")?,
                Err(e) if crate::live::transient(&e) => return Err(e),
                Err(e) => {
                    tx.execute_batch("ROLLBACK TO video_item; RELEASE video_item")?;
                    errors.push((owner, format!("{e:#}")));
                }
            }
            continue;
        }
        let next_host = match &items[idx].1 {
            BatchItem::Append(a) if a.observation.is_none() && !has_screen_forgets => {
                next_append_host(items, idx, a.segment, a.host_ns)
            }
            _ => None,
        };
        // What the earlier items of this batch left for the segment (its rows are in the transaction; its pending end
        // only here): put back as it was if this item fails alone.
        let before = segs.get(&owner).cloned();
        tx.execute_batch("SAVEPOINT video_item")?;
        let outcome = match &items[idx].1 {
            BatchItem::Append(item) => run_append_item(tx, root, item, next_host, has_screen_forgets, &mut segs),
            BatchItem::Extend(item) => run_extend_item(tx, item, has_screen_forgets, &mut segs),
            BatchItem::Job(_) => unreachable!(),
        };
        match outcome {
            Ok(()) => tx.execute_batch("RELEASE video_item")?,
            Err(e) if crate::live::transient(&e) => return Err(e),
            Err(e) => {
                tx.execute_batch("ROLLBACK TO video_item; RELEASE video_item")?;
                // The rollback undid this item's rows: the segment's cached state goes back to what the earlier items
                // left (its pending end is still written at the batch's end: a failed frame never loses the coverage
                // the frames before it committed). A predecessor pre-clipped to this item's start gets its own end back.
                match before {
                    Some(entry) => {
                        segs.insert(owner, entry);
                    }
                    None => {
                        segs.remove(&owner);
                    }
                }
                if let Some(seg) = segs.get_mut(&owner).and_then(|o| o.as_mut()) {
                    if let Some((prev_host, orig_end)) = seg.deferred_unclip.take() {
                        restore_unclip_sql(tx, owner, prev_host, orig_end)?;
                        if seg.last_sample.is_some_and(|(h, _)| h == prev_host) {
                            seg.last_sample = Some((prev_host, orig_end));
                        }
                        seg.seg_end_ns = seg.seg_end_ns.max(orig_end);
                    }
                }
                errors.push((owner, format!("{e:#}")));
            }
        }
    }
    flush_all_seg_ends(tx, &mut segs)?;
    Ok(())
}

fn run_append_item(
    tx: &rusqlite::Connection,
    root: &Path,
    item: &AppendItem,
    next_host: Option<u64>,
    has_screen_forgets: bool,
    segs: &mut std::collections::HashMap<i64, Option<SegCache>>,
) -> Result<()> {
    let pack = match item.at.get() {
        Some(location) => location.clone(),
        None => {
            store::ensure_blob(root, store::HOT, &item.job_blob, &item.job_data)?;
            store::HOT.to_owned()
        }
    };
    let mut seg = load_seg(tx, segs, item.segment)?;
    if forget_generation(root) != item.generation
        && seg.as_ref().is_none_or(|s| s.session != item.session || s.closed)
    {
        if let Some((prev_host, orig_end)) = seg.as_mut().and_then(|s| s.deferred_unclip.take()) {
            restore_unclip_sql(tx, item.segment, prev_host, orig_end)?;
        }
        store::queue_gc(tx, &pack, &item.job_blob)?;
        return Ok(());
    }
    if has_screen_forgets {
        if let Some(s) = seg.as_mut() {
            if forgotten_from_origin(tx, s.start_ns, s.wall_ns, item.host_ns, item.end_ns.max(item.host_ns + 1))?.is_some() {
                if let Some((prev_host, orig_end)) = s.deferred_unclip.take() {
                    restore_unclip_sql(tx, item.segment, prev_host, orig_end)?;
                }
                store::queue_gc(tx, &pack, &item.job_blob)?;
                let alone = seg_decodes_alone(s);
                if !alone && !s.closed {
                    if tx.prepare_cached("UPDATE video_segments SET closed=1 WHERE id=?1 AND closed=0")?.execute([item.segment])? > 0 {
                        s.closed = true;
                        bump_forget_generation(root);
                    }
                }
                return Ok(());
            }
        }
    }
    let Some(s) = seg else {
        anyhow::bail!("video segment closed or sample regressed");
    };
    let empty = s.last_sample.is_none();
    ensure!(
        s.session == item.session
            && !s.closed
            && s.hot
            && s.last_sample.is_none_or(|(h, _)| h < item.host_ns),
        "video segment closed or sample regressed"
    );
    let keyframe = item.keyframe || (empty && seg_decodes_alone(s));
    ensure!(!empty || keyframe, "a video epoch must begin with a keyframe");
    #[cfg(test)]
    {
        let mine = BEFORE_VIDEO_WRITE
            .lock()
            .unwrap()
            .take_if(|(path, _)| tx.path().is_some_and(|p| std::path::Path::new(p) == path.as_path()));
        if let Some((_, hook)) = mine {
            hook();
        }
    }
    if let Some((prev_host, prev_end)) = s.last_sample {
        if prev_end > item.host_ns {
            count_row_write(tx, RowWrite::SampleUpdate);
            tx.prepare_cached("UPDATE video_samples SET end_ns=?3 WHERE segment=?1 AND host_ns=?2")?
                .execute(params![item.segment, prev_host as i64, item.host_ns as i64])?;
        }
    }
    let (insert_end, next_unclip) = match next_host {
        Some(nh) if nh < item.end_ns => (nh, Some((item.host_ns, item.end_ns))),
        _ => (item.end_ns, None),
    };
    count_row_write(tx, RowWrite::SampleInsert);
    tx.prepare_cached("INSERT INTO video_samples VALUES(?1,?2,?3,?4,?5,?6)")?
        .execute(params![item.segment, item.host_ns as i64, insert_end as i64, keyframe, item.sha, pack])?;
    s.last_sample = Some((item.host_ns, insert_end));
    s.deferred_unclip = next_unclip;
    s.seg_end_ns = item.end_ns;
    s.seg_end_dirty = true;
    if let Some(o) = &item.observation {
        flush_seg_end(tx, s, item.segment)?;
        crate::timeline::recording::observe(tx, item.segment, item.host_ns, o)?;
    }
    Ok(())
}

fn run_extend_item(
    tx: &rusqlite::Connection,
    item: &ExtendItem,
    has_screen_forgets: bool,
    segs: &mut std::collections::HashMap<i64, Option<SegCache>>,
) -> Result<()> {
    let Some(s) = load_seg(tx, segs, item.segment)? else {
        return Ok(());
    };
    if s.session != item.session || s.closed {
        return Ok(());
    }
    if let Some((prev_host, orig_end)) = s.deferred_unclip.take() {
        restore_unclip_sql(tx, item.segment, prev_host, orig_end)?;
        if s.last_sample.is_some_and(|(h, _)| h == prev_host) {
            s.last_sample = Some((prev_host, orig_end));
        }
        // Still flushed at the batch's end: a pending end past `orig_end` is never dropped here.
        s.seg_end_ns = s.seg_end_ns.max(orig_end);
    }
    count_row_write(tx, RowWrite::Extend);
    let reach = s.last_sample.map_or(s.seg_end_ns, |(_, e)| e);
    let end = if has_screen_forgets {
        match forgotten_from_origin(tx, s.start_ns, s.wall_ns, reach, item.max_end_ns)? {
            Some(cut) => item.max_end_ns.min(cut),
            None => item.max_end_ns,
        }
    } else {
        item.max_end_ns
    };
    if let Some((last_host, last_end)) = s.last_sample {
        if end > last_end {
            count_row_write(tx, RowWrite::SampleUpdate);
            tx.prepare_cached("UPDATE video_samples SET end_ns=?3 WHERE segment=?1 AND host_ns=?2")?
                .execute(params![item.segment, last_host as i64, end as i64])?;
            s.last_sample = Some((last_host, end));
        }
    }
    if end > s.seg_end_ns {
        s.seg_end_ns = end;
        s.seg_end_dirty = true;
    }
    if !item.observations.is_empty() {
        flush_seg_end(tx, s, item.segment)?;
        let fps = s.fps.max(1) as u64;
        let (start_ns, wall_ns) = (s.start_ns, s.wall_ns);
        let mut kept = Vec::with_capacity(item.observations.len());
        for (obs_end, obs_host, o) in &item.observations {
            let at = obs_host.unwrap_or_else(|| obs_end.saturating_sub(1_000_000_000 / fps));
            if !has_screen_forgets || forgotten_from_origin(tx, start_ns, wall_ns, at, at + 1)?.is_none() {
                kept.push((at, o));
            }
        }
        if !kept.is_empty() {
            crate::timeline::recording::observe_many(tx, item.segment, &kept)?;
        }
    }
    Ok(())
}

/// The most batched sample bytes kept in memory while the writer refuses hand-overs.
const REQUEUE_BYTES: usize = 4 * BATCH_BYTES;
/// The most hand-overs of one batch the writer may refuse before it goes (a writer stopped for good).
const REQUEUE_TRIES: u32 = 8;
/// Readers in this process see every frame recorded so far: the batch is handed over and committed first (at most
/// `READ_WAIT`; a writer far behind leaves the newest second out, as a queued write did before).
pub fn visible(root: &Path) {
    let b = batching(root);
    if crate::live::on_writer() || crate::live::in_turn() {
        return;
    }
    // A hand-over in flight (the recorder took the batch and is submitting it) finishes, and commits, first.
    let in_flight = matches!(b.handing.try_lock(), Err(std::sync::TryLockError::WouldBlock));
    if in_flight {
        drop(b.handing.lock().unwrap());
    }
    if b.batch.lock().unwrap().jobs.is_empty() {
        if in_flight {
            if let Ok(queue) = crate::live::Queue::shared(root) {
                queue.settle(READ_WAIT);
            }
        }
        return;
    }
    if let Ok(queue) = crate::live::Queue::shared(root) {
        if let Err(e) = hand_over(root, &queue, &b, None) {
            eprintln!("Screen recording: batch handed over with an error: {e:#}");
        }
        queue.settle(READ_WAIT);
    }
}
/// `visible` for a read of one epoch: nothing to do unless the batch holds that epoch's writes (or a hand-over is in
/// flight).
pub(crate) fn visible_segment(root: &Path, segment: i64) {
    let b = batching(root);
    let in_flight = matches!(b.handing.try_lock(), Err(std::sync::TryLockError::WouldBlock));
    if !in_flight && !b.batch.lock().unwrap().jobs.iter().any(|(owner, _)| *owner == segment) {
        return;
    }
    visible(root);
}
const READ_WAIT: std::time::Duration = std::time::Duration::from_secs(1);
/// The longest `begin` waits for its epoch row (it needs the row's ID).
pub const BEGIN_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
impl Writer {
    pub fn open(session: &Path) -> Result<Self> {
        metrics::bump(&metrics::WRITER_OPENS);
        let (root, name) = store::locate(session)?;
        let queue = crate::live::Queue::shared(&root)?;
        let db = store::open(&root)?;
        let session = store::ensure_session(&db, &name)?;
        let canonical_root = store_key(&root);
        Ok(Self { root, canonical_root, session, queue })
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    /// This store's forget generation using the writer's cached canonical root (no `canonicalize` syscall).
    pub fn forget_generation(&self) -> u64 {
        forgotten().lock().unwrap().get(&self.canonical_root).copied().unwrap_or(0)
    }
    pub fn recover_previous(&self) -> Result<()> {
        let db = store::open(&self.root)?;
        let owners = db
            .prepare(
                "SELECT DISTINCT owner_pid FROM video_segments WHERE closed=0 AND session<>?1",
            )?
            .query_map([self.session], |r| r.get::<_, i32>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for pid in owners {
            if pid > 0
                && unsafe { libc::kill(pid, 0) } == -1
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                let session = self.session;
                self.queue.call(move |db| Ok(db.execute("UPDATE video_segments SET closed=1 WHERE closed=0 AND owner_pid=?1 AND session<>?2",params![pid,session])?))?;
            }
        }
        Ok(())
    }
    pub fn begin(
        &self,
        geometry: &Geometry,
        format: &Format,
        host_ns: u64,
        wall_ns: u64,
        fps: u32,
    ) -> Result<i64> {
        ensure!(
            format.width > 0 && format.height > 0 && (1..=30).contains(&fps),
            "invalid video format"
        );
        // The batch first: an epoch's rows keep their order with the epochs before it. Its rows' own errors were the
        // previous epoch's; they are said, and this epoch still begins.
        if let Err(e) = self.hand_over(None) {
            eprintln!("Screen recording: the previous batch was handed over with an error: {e:#}");
        }
        let (session, display, geometry, format) = (self.session, geometry.display, serde_json::to_string(geometry)?, serde_json::to_string(format)?);
        // A begin its caller gave up on still commits later: then as a closed epoch, never an open one nobody appends to.
        let abandoned = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let gave_up = abandoned.clone();
        let id = self.queue.call_within(BEGIN_WAIT, move |db| {
            let closed = abandoned.load(std::sync::atomic::Ordering::Acquire);
            db.execute("INSERT INTO video_segments(session,display,geometry,format,start_ns,end_ns,wall_ns,fps,tier,owner_pid,closed) VALUES(?1,?2,?3,?4,?5,?5,?6,?7,'hot',?8,?9)",
                params![session, display, geometry, format, host_ns as i64, wall_ns as i64, fps, std::process::id(), closed])?;
            Ok(db.last_insert_rowid())
        });
        if id.is_err() {
            gave_up.store(true, std::sync::atomic::Ordering::Release);
        }
        if let (Ok(id), true) = (&id, crate::video_file::enabled()) {
            let key = store_key(&self.root);
            // An appender left under this ID (an epoch ID used again) belongs to another epoch: never append to it.
            drop_appender(&self.root, *id);
            let origin = crate::video_file::Origin { session: self.session, display, start_ns: host_ns };
            match crate::video_file::Appender::create(&self.root, &crate::video_file::name(*id), origin) {
                Ok(a) => {
                    let mut all = appenders().lock().unwrap();
                    all.insert((key.clone(), *id), a);
                    loop {
                        // Never the one just made (a reused low ID sorts first).
                        let mine: Vec<(PathBuf, i64)> = all.keys().filter(|(r, e)| *r == key && *e != *id).cloned().collect();
                        if mine.len() < APPENDERS {
                            break;
                        }
                        all.remove(&mine[0]);
                    }
                }
                Err(e) => eprintln!("Screen recording: epoch {id} has no sample file ({e:#}); its samples go to the hot pack"),
            }
        }
        id
    }
    pub fn append(&self, segment: i64, sample: &Sample) -> Result<()> {
        self.append_screen(segment, sample, None)
    }
    pub fn append_screen(
        &self,
        segment: i64,
        sample: &Sample,
        observation: Option<&crate::timeline::recording::Observation>,
    ) -> Result<()> {
        ensure!(
            sample.end_ns > sample.host_ns
                && !sample.data.is_empty()
                && sample.data.len() <= MAX_SAMPLE_BYTES,
            "invalid encoded video sample"
        );
        // After a forget in this process, a closed epoch refuses its next sample at once, as an unbatched write did.
        let generation = self.forget_generation();
        if generation != 0 && !open_after_forget(&self.root, &self.canonical_root, segment, self.session, generation)? {
            anyhow::bail!("video segment closed by a forget");
        }
        metrics::bump(&metrics::SAMPLE_HASHES);
        let sha = hash(&sample.data);
        let blob = key(&sha);
        let data = std::sync::Arc::new(sample.data.clone());
        let pending = Pending { segment, key: blob.clone(), data: data.clone(), at: Default::default() };
        let at = pending.at.clone();
        let item = AppendItem {
            segment,
            session: self.session,
            host_ns: sample.host_ns,
            end_ns: sample.end_ns,
            keyframe: sample.key,
            sha,
            job_blob: blob,
            job_data: data,
            at,
            generation,
            observation: observation.cloned(),
        };
        self.batch_item(segment, Some(pending), sample.host_ns, BatchItem::Append(item))
    }
    /// Adds one write to the store's batch, and hands the batch over once it spans `BATCH_NS` of host time,
    /// `BATCH_WALL` or `BATCH_BYTES`.
    fn batch_item(&self, owner: Owner, blob: Option<Pending>, ns: u64, item: BatchItem) -> Result<()> {
        let b = batching_canonical(&self.canonical_root);
        let due = {
            let mut batch = b.batch.lock().unwrap();
            if let Some(p) = blob {
                batch.bytes += p.data.len();
                batch.blobs.push(p);
            }
            match &item {
                BatchItem::Extend(_) => {
                    let idx = batch.jobs.len();
                    batch.trailing_extend.insert(owner, idx);
                }
                BatchItem::Append(_) => {
                    batch.trailing_extend.remove(&owner);
                }
                BatchItem::Job(_) => {
                    if owner < 0 {
                        batch.trailing_extend.clear();
                    } else {
                        batch.trailing_extend.remove(&owner);
                    }
                }
            }
            batch.jobs.push((owner, item));
            let first = *batch.first_ns.get_or_insert(ns);
            let since = *batch.since.get_or_insert_with(std::time::Instant::now);
            ns.saturating_sub(first) >= BATCH_NS || since.elapsed() >= BATCH_WALL || batch.bytes >= BATCH_BYTES
        };
        if due {
            self.hand_over(Some(owner))?;
        } else {
            pending_now();
        }
        Ok(())
    }
    /// Hands this store's batch to the writer now; with `owner`, returns the first error of that owner's writes.
    fn hand_over(&self, owner: Option<Owner>) -> Result<()> {
        hand_over(&self.root, &self.queue, &batching_canonical(&self.canonical_root), owner)
    }
    /// An idle SCK sample extends coverage, without another encode or blob.
    pub fn extend(&self, segment: i64, end_ns: u64) -> Result<()> {
        self.extend_screen(segment, end_ns, None)
    }
    pub fn extend_screen(
        &self,
        segment: i64,
        end_ns: u64,
        observation: Option<&crate::timeline::recording::Observation>,
    ) -> Result<()> {
        self.extend_screen_at(segment,end_ns,observation,None)
    }
    pub fn extend_screen_at(&self,segment:i64,end_ns:u64,observation:Option<&crate::timeline::recording::Observation>,host_ns:Option<u64>)->Result<()> {
        let ns = host_ns.unwrap_or(end_ns);
        let b = batching_canonical(&self.canonical_root);
        let due = {
            let mut batch = b.batch.lock().unwrap();
            // Coalesced only into this segment's own trailing extension; anything else (an index that no longer names
            // one) is a new extension, never a dropped one.
            let merged = match batch.trailing_extend.get(&segment).copied() {
                Some(idx) => match batch.jobs.get_mut(idx) {
                    Some((owner, BatchItem::Extend(ext))) if *owner == segment && ext.segment == segment => {
                        ext.max_end_ns = ext.max_end_ns.max(end_ns);
                        if let Some(o) = observation {
                            ext.observations.push((end_ns, host_ns, o.clone()));
                        }
                        true
                    }
                    _ => false,
                },
                None => false,
            };
            if !merged {
                let idx = batch.jobs.len();
                batch.jobs.push((
                    segment,
                    BatchItem::Extend(ExtendItem {
                        segment,
                        session: self.session,
                        max_end_ns: end_ns,
                        observations: observation
                            .map(|o| vec![(end_ns, host_ns, o.clone())])
                            .unwrap_or_default(),
                    }),
                ));
                batch.trailing_extend.insert(segment, idx);
            }
            let first = *batch.first_ns.get_or_insert(ns);
            let since = *batch.since.get_or_insert_with(std::time::Instant::now);
            ns.saturating_sub(first) >= BATCH_NS || since.elapsed() >= BATCH_WALL || batch.bytes >= BATCH_BYTES
        };
        if due {
            self.hand_over(Some(segment))?;
        } else {
            pending_now();
        }
        Ok(())
    }
    pub fn close(&self, segment: i64) -> Result<()> {
        self.close_at(segment,i64::MAX as u64)
    }
    /// Rotation clips the outgoing jitter tail at the incoming epoch's first frame.
    pub fn close_at(&self,segment:i64,end_ns:u64)->Result<()> {
        let (session, root) = (self.session, self.root.clone());
        // After the epoch's batched samples, and handed over now: a closed epoch is never left waiting in memory.
        self.batch_item(segment, None, 0, BatchItem::Job(Box::new(move |tx| {
            // Every sample of the epoch was placed before this job (batches keep their order): its file takes no more.
            // An epoch that kept no sample leaves no file (its header alone).
            if let Some(file) = drop_appender(&root, segment) {
                let empty: bool = tx.prepare_cached("SELECT NOT EXISTS(SELECT 1 FROM video_samples WHERE segment=?1)")?.query_row([segment], |r| r.get(0))?;
                if empty {
                    crate::video_file::discard_empty(&root, &file);
                }
            }
            tx.prepare_cached("UPDATE video_samples SET end_ns=min(end_ns,?3) WHERE segment=?1 AND end_ns>?3 AND EXISTS(SELECT 1 FROM video_segments WHERE id=?1 AND session=?2 AND closed=0)")?.execute(params![segment,session,end_ns as i64])?;
            tx.prepare_cached("UPDATE video_segments SET end_ns=min(end_ns,?3) WHERE id=?1 AND session=?2 AND closed=0 AND end_ns>?3")?.execute(params![segment,session,end_ns as i64])?;
            tx.prepare_cached("UPDATE video_segments SET closed=1 WHERE id=?1 AND session=?2")?.execute(params![segment, session])?;
            let known: bool = tx.prepare_cached("SELECT EXISTS(SELECT 1 FROM video_screen_events WHERE segment=?1)")?.query_row([segment], |r| r.get(0))?;
            if known {
                crate::timeline::recording::project(tx, segment)?;
            }
            Ok(())
        })))?;
        self.hand_over(Some(segment))
    }
    pub fn gap(&self, display: u32, host_ns: u64, reason: &str) -> Result<()> {
        let (session, reason) = (self.session, reason.to_owned());
        self.batch_item(gap_owner(display), None, 0, BatchItem::Job(Box::new(move |tx| {
            tx.prepare_cached("UPDATE video_samples SET end_ns=min(end_ns,?3) WHERE end_ns>?3 AND segment IN (SELECT id FROM video_segments WHERE session=?1 AND display=?2 AND closed=0)")?.execute(params![session,display,host_ns as i64])?;
            tx.prepare_cached("UPDATE video_segments SET end_ns=min(end_ns,?3) WHERE session=?1 AND display=?2 AND closed=0 AND end_ns>?3")?.execute(params![session,display,host_ns as i64])?;
            let ids:Vec<i64>=tx.prepare_cached("SELECT id FROM video_segments s WHERE session=?1 AND display=?2 AND EXISTS(SELECT 1 FROM video_screen_events WHERE segment=s.id) ORDER BY start_ns DESC LIMIT 1")?.query_map(params![session,display],|r|r.get(0))?.collect::<rusqlite::Result<_>>()?;
            for id in ids {
                crate::timeline::recording::project(tx, id)?;
            }
            // The state ends at the gap even when a projection already published coverage past it.
            crate::timeline::recording::stop_at(tx, session, display, Some(host_ns))?;
            tx.prepare_cached("INSERT INTO video_gaps(session,display,host_ns,reason) VALUES(?1,?2,?3,?4)")?.execute(params![session, display, host_ns as i64, reason])?;
            Ok(())
        })))?;
        self.hand_over(Some(gap_owner(display)))
    }
}
/// Whether `segment` may take samples as far as forgets go: true until a forget runs in this process, then read once
/// per epoch and forget (one indexed read, not a write).
fn open_after_forget(root: &Path, canonical_root: &Path, segment: i64, session: i64, generation: u64) -> Result<bool> {
    static CHECKED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<(PathBuf, i64), u64>>> = std::sync::OnceLock::new();
    if generation == 0 {
        return Ok(true);
    }
    let key = (canonical_root.to_path_buf(), segment);
    let checked = CHECKED.get_or_init(Default::default);
    if checked.lock().unwrap().get(&key) == Some(&generation) {
        return Ok(true);
    }
    let open = open_epoch(&store::read_index(root)?, segment, session)?;
    // Remembered only when no forget began meanwhile (its generation moves before its transaction commits).
    if open && forget_generation(root) == generation {
        checked.lock().unwrap().insert(key, generation);
    }
    Ok(open)
}
/// Whether `segment` is an open epoch of `session`.
fn open_epoch(tx: &rusqlite::Connection, segment: i64, session: i64) -> Result<bool> {
    Ok(tx
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM video_segments WHERE id=?1 AND session=?2 AND closed=0)")?
        .query_row(params![segment, session], |r| r.get(0))?)
}
/// A sample's rows, in the writer's transaction (used by the per-frame lab baseline test).
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn append_rows(tx: &rusqlite::Connection, segment: i64, session: i64, host_ns: u64, end_ns: u64, keyframe: bool, sha: &str, pack: &str, observation: Option<&crate::timeline::recording::Observation>) -> Result<()> {
    {
        let valid: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM video_segments WHERE id=?1 AND session=?2 AND closed=0 AND tier='hot' AND (SELECT max(host_ns) FROM video_samples WHERE segment=?1)<?3) OR EXISTS(SELECT 1 FROM video_segments WHERE id=?1 AND session=?2 AND closed=0 AND tier='hot' AND NOT EXISTS(SELECT 1 FROM video_samples WHERE segment=?1))", params![segment,session,host_ns as i64], |r| r.get(0))?;
        ensure!(valid, "video segment closed or sample regressed");
        let empty: bool = tx.query_row("SELECT NOT EXISTS(SELECT 1 FROM video_samples WHERE segment=?1)", [segment], |r| r.get(0))?;
        ensure!(!empty || keyframe, "a video epoch must begin with a keyframe");
        #[cfg(test)]
        {
            let mine = BEFORE_VIDEO_WRITE.lock().unwrap().take_if(|(path, _)| tx.path().is_some_and(|p| std::path::Path::new(p) == path.as_path()));
            if let Some((_, hook)) = mine {
                hook();
            }
        }
        tx.execute("UPDATE video_samples SET end_ns=min(end_ns,?2) WHERE segment=?1 AND host_ns=(SELECT max(host_ns) FROM video_samples WHERE segment=?1)", params![segment,host_ns as i64])?;
        tx.execute("INSERT INTO video_samples VALUES(?1,?2,?3,?4,?5,?6)", params![segment, host_ns as i64, end_ns as i64, keyframe, sha, pack])?;
        tx.execute("UPDATE video_segments SET end_ns=?2 WHERE id=?1", params![segment, end_ns as i64])?;
        if let Some(o) = observation {
            crate::timeline::recording::observe(tx, segment, host_ns, o)?;
        }
    }
    Ok(())
}
pub(crate) fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Segment> {
    let parse = |col| -> rusqlite::Result<String> { r.get(col) };
    let convert =
        |e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e));
    Ok(Segment {
        id: r.get(0)?,
        session: r.get(1)?,
        geometry: serde_json::from_str(&parse(2)?).map_err(convert)?,
        format: serde_json::from_str(&parse(3)?).map_err(convert)?,
        start_ns: r.get::<_, i64>(4)? as u64,
        end_ns: r.get::<_, i64>(5)? as u64,
        wall_ns: r.get::<_, i64>(6)? as u64,
        fps: r.get(7)?,
        tier: r.get(8)?,
        closed: r.get(9)?,
    })
}
pub fn segments(root: &Path, session: i64) -> Result<Vec<Segment>> {
    range(root, session, 0, i64::MAX as u64)
}
pub fn range(root: &Path, session: i64, from: u64, to: u64) -> Result<Vec<Segment>> {
    visible(root);
    let db = store::read_index(root)?;
    let mut s=db.prepare("SELECT id,session,geometry,format,start_ns,end_ns,wall_ns,fps,tier,closed FROM video_segments WHERE session=?1 AND end_ns>?2 AND start_ns<=?3 ORDER BY display,start_ns,id")?;
    let rows = s
        .query_map(
            params![session, from as i64, to.min(i64::MAX as u64) as i64],
            row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}
/// Largest compressed sample the streaming decoder accepts (a full-resolution HEVC keyframe is a few MB).
pub const SAMPLE_BOUND: usize = 64 << 20;
#[cfg(test)]
thread_local!(static TEST_SAMPLE_BOUND: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) });
/// `SAMPLE_BOUND`, lowered by a test on its own thread.
pub(crate) fn sample_bound() -> usize {
    #[cfg(test)]
    if let Some(b) = TEST_SAMPLE_BOUND.with(|b| b.get()) { return b; }
    SAMPLE_BOUND
}
pub fn samples(root: &Path, segment: i64, through_ns: u64) -> Result<Vec<Sample>> {
    visible_segment(root, segment);
    let db = store::read_index(root)?;
    let mut stmt=db.prepare("SELECT host_ns,end_ns,keyframe,sha256,pack FROM video_samples WHERE segment=?1 AND host_ns<=?2 ORDER BY host_ns")?;
    let rows = stmt
        .query_map(params![segment, through_ns as i64], |r| {
            Ok((
                r.get::<_, i64>(0)? as u64,
                r.get::<_, i64>(1)? as u64,
                r.get::<_, bool>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut packs = std::collections::BTreeMap::new();
    let mut hvs_files = std::collections::BTreeMap::new();
    let mut out = Vec::new();
    let mut bytes = 0;
    for (host_ns, end_ns, key, sha, pack) in rows {
        // Retrieval never initializes/schema-writes a content pack. Keep one
        // read-only connection per pack and one open handle per `.hvs` file for the bounded epoch.
        let data = sample_blob(&mut packs, &mut hvs_files, root, &pack, &sha)?;
        bytes += data.len();
        ensure!(
            bytes <= 128 << 20,
            "video segment exceeds decode memory bound"
        );
        out.push(Sample {
            host_ns,
            end_ns,
            key,
            data,
        });
    }
    Ok(out)
}
/// Select from committed coverage only; idle coverage is explicit, never invented
/// across a lock/sleep/error gap. `now` does not age out earlier recorded footage.
pub fn at(session: &Path, display: u32, host_ns: u64) -> Result<Option<(Segment, Vec<Sample>)>> {
    let (root, name) = store::locate(session)?;
    visible(&root);
    let _guard = compact::reader_lock(&root)?;
    let db = store::read_index(&root)?;
    let id = store::find_session(&db, &name)?.context("video session missing")?;
    let seg=db.query_row("SELECT id,session,geometry,format,start_ns,end_ns,wall_ns,fps,tier,closed FROM video_segments WHERE session=?1 AND display=?2 AND start_ns<=?3 AND end_ns>?3 ORDER BY start_ns DESC,id DESC LIMIT 1",params![id,display,host_ns as i64],row).optional()?;
    match seg {
        Some(s) => {
            let frames = samples(&root, s.id, host_ns)?;
            Ok(frames.last().is_some_and(|f| host_ns < f.end_ns).then_some((s, frames)))
        }
        None => Ok(None),
    }
}
/// Resolve a durable representative against the current hot/cold codec epoch.
/// Re-encoding may replace the exact original timestamp; select its covering sample.
pub fn representative_png(root:&Path,session:i64,id:i64,host:u64,path:&Path,more:&mut dyn FnMut()->bool)->Result<()> {
    Frames::default().png(root,session,id,host,path,more)
}
/// Bytes of one committed sample from its pack or `.hvs` file, checked against its hash. `packs` and `hvs_files` keep
/// one read-only handle per pack/file for the caller's bounded read.
fn sample_blob(
    packs: &mut std::collections::BTreeMap<String, rusqlite::Connection>,
    hvs_files: &mut std::collections::BTreeMap<String, std::fs::File>,
    root: &Path,
    pack: &str,
    sha: &str,
) -> Result<Vec<u8>> {
    if crate::video_file::is_location(pack) {
        return crate::video_file::read_cached(hvs_files, root, pack, sha)?
            .with_context(|| format!("archive video sample {pack} missing"));
    }
    if !packs.contains_key(pack) {
        let reader = rusqlite::Connection::open_with_flags(
            store::pack_path(root, pack)?,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        reader.busy_timeout(store::BUSY)?;
        packs.insert(pack.to_owned(), reader);
    }
    let data: Vec<u8> = packs[pack]
        .query_row("SELECT data FROM blobs WHERE key=?1", [key(sha)], |r| r.get(0))
        .optional()?
        .with_context(|| format!("archive blob {pack}/{} missing", key(sha)))?;
    ensure!(hash(&data) == sha, "archive blob {pack}/{} checksum mismatch", key(sha));
    Ok(data)
}
/// Representative frames for one embedding job (a group of screen states, or one moment's screens). An HEVC frame
/// decodes from its epoch's first sample; asked in rising time order, one decoder runs forward through the epoch once
/// instead of starting again for every frame. Sample of the installed app (13 Nov 14:50, 20 s): 320 of the indexing
/// thread's 428 busy samples waited on VideoToolbox inside `representative_png`, and 9 in 10 of those decoded the
/// frames before the one wanted; a screen state sat about 62 samples into its epoch, and a moment carried about 9.5
/// screen frames, each decoded from the epoch's start. Pixels are those of a fresh decode: the decoder sees the same
/// samples in the same order, and resumes only while the epoch still holds the very samples it decoded.
#[derive(Default)]
pub struct Frames {
    /// Cached read-only index connection for `root`, avoiding repeated SQLite open/prepare across multi-frame reads.
    /// Reused only while it is still the same index: the same root, the same file (`IndexFile`) and no forget since.
    index_db: Option<(IndexFile, rusqlite::Connection)>,
    #[cfg(target_os="macos")]
    open: Option<OpenEpoch>,
    /// Last decoded synthetic/PNG sample `(segment, sha256, image)`, avoiding re-decoding identical static samples.
    png_cache: Option<(i64, String, image::RgbImage)>,
    /// Compressed samples read and decoded so far.
    pub decoded: usize,
}
/// Which index a kept connection reads: its root, the index file's identity (device and inode: a file replaced at
/// the same path is another index, which a kept connection would never see) and this process's forget generation.
#[derive(Clone, Debug, PartialEq, Eq)]
struct IndexFile {
    root: PathBuf,
    file: (u64, u64),
    forgotten: u64,
}
impl IndexFile {
    fn of(root: &Path) -> Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(root.join(store::INDEX))?;
        Ok(Self { root: root.to_path_buf(), file: (meta.dev(), meta.ino()), forgotten: forget_generation(root) })
    }
}
#[cfg(target_os="macos")]
struct OpenEpoch {
    segment: i64,
    parameters: Vec<Vec<u8>>,
    decoder: native::Decoder,
    /// Hashes of the samples decoded, in order: the epoch's first `shas.len()` samples.
    shas: Vec<String>,
    /// Pixels of the last sample decoded, when it was a wanted frame.
    rgb: Option<Vec<u8>>,
    /// Open `.hvs` handles for this epoch, closed when the epoch changes or `Frames` drops.
    hvs_files: std::collections::BTreeMap<String, std::fs::File>,
}
impl Frames {
    /// Writes the representative frame of epoch `id` at `host` to `path` as PNG (lab tools and tests; the embedder
    /// takes `rgb` in memory and never writes a file).
    pub fn png(&mut self,root:&Path,session:i64,id:i64,host:u64,path:&Path,more:&mut dyn FnMut()->bool)->Result<()> {
        let image=self.rgb(root,session,id,host,more)?;
        image.save_with_format(path,image::ImageFormat::Png)?;
        Ok(())
    }
    /// The representative frame of epoch `id` at `host`, full resolution, as decoded RGB in memory: the pixels the
    /// PNG of `png` holds (SSD-write bug note 2026-12-08T00-06-09 item 2: no temporary file per frame).
    pub fn rgb(&mut self,root:&Path,session:i64,id:i64,host:u64,more:&mut dyn FnMut()->bool)->Result<image::RgbImage> {
        self.rgb_with_sample(root, session, id, host, more).map(|(img, _, _)| img)
    }
    /// Like `rgb`, also returning the covering sample's `(host_ns, end_ns)` so multi-frame readers (`screen_frames`)
    /// can advance one decoder forward across ascending timestamps in the same epoch without re-decoding from sample 0.
    pub fn rgb_with_sample(
        &mut self,
        root: &Path,
        session: i64,
        id: i64,
        host: u64,
        more: &mut dyn FnMut() -> bool,
    ) -> Result<(image::RgbImage, u64, u64)> {
        // The recorder's batched second committed first (`visible`): a frame of the open epoch is found.
        visible_segment(root, id);
        let _reader = compact::reader_lock(root)?;
        // A kept connection is reused only on the very index it opened: another root, an index file replaced at the
        // same path, or a forget since, opens it again, and nothing decoded through the old one is reused.
        let file = IndexFile::of(root);
        let current = matches!((&self.index_db, &file), (Some((kept, _)), Ok(now)) if kept == now);
        if !current {
            if self.index_db.take().is_some() {
                *self = Frames { decoded: self.decoded, ..Frames::default() };
            }
            count_frames_index_open();
            let db = store::read_index(root)?;
            self.index_db = Some((file?, db));
        }
        let (segment, rows) = {
            let db = &self.index_db.as_ref().unwrap().1;
            let segment = db
                .prepare_cached("SELECT id,session,geometry,format,start_ns,end_ns,wall_ns,fps,tier,closed FROM video_segments WHERE id=?1 AND session=?2")?
                .query_row(params![id, session], row)?;
            let rows: Vec<(u64, u64, bool, String, String)> = db
                .prepare_cached("SELECT host_ns,end_ns,keyframe,sha256,pack FROM video_samples WHERE segment=?1 AND host_ns<=?2 ORDER BY host_ns")?
                .query_map(params![id, host as i64], |r| {
                    Ok((
                        r.get::<_, i64>(0)? as u64,
                        r.get::<_, i64>(1)? as u64,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                    ))
                })?
                .collect::<rusqlite::Result<_>>()?;
            (segment, rows)
        };
        let last=rows.last().context("representative video frame missing")?;
        ensure!(host<last.1,"representative video frame outside coverage");
        let (sample_host, sample_end) = (last.0, last.1);
        let mut packs=std::collections::BTreeMap::new();
        let image=if segment.format.parameters.is_empty() {
            if let Some((cached_seg, cached_sha, cached_img)) = &self.png_cache {
                if *cached_seg == id && *cached_sha == last.3 {
                    ensure!(more(), "embedding video preparation cancelled");
                    return Ok((cached_img.clone(), sample_host, sample_end));
                }
            }
            let mut hvs_files = std::collections::BTreeMap::new();
            let data=sample_blob(&mut packs, &mut hvs_files, root, &last.4, &last.3)?;
            self.decoded+=1;
            let img = image::load_from_memory(&data)?.to_rgb8();
            self.png_cache = Some((id, last.3.clone(), img.clone()));
            img
        } else {
            #[cfg(target_os="macos")]
            {
                // Resume only an epoch whose decoded samples are still its first ones (re-encoding changes them).
                let resume=self.open.take().filter(|o| o.segment==id && o.parameters==segment.format.parameters
                    && o.shas.len()<=rows.len() && o.shas.iter().zip(&rows).all(|(sha,r)|*sha==r.3)
                    && (o.shas.len()<rows.len() || o.rgb.is_some()));
                let mut open=match resume {
                    Some(open)=>open,
                    None=>OpenEpoch{segment:id,parameters:segment.format.parameters.clone(),decoder:native::Decoder::new(&segment.format)?,shas:vec![],rgb:None,hvs_files:std::collections::BTreeMap::new()},
                };
                for (i,(host_ns,end_ns,key,sha,pack)) in rows.iter().enumerate().skip(open.shas.len()) {
                    ensure!(more(),"embedding video preparation cancelled");
                    let data=sample_blob(&mut packs, &mut open.hvs_files, root, pack, sha)?;
                    // One sample is held at a time (the decoder keeps pictures, never compressed bytes), so the bound
                    // is per sample. Until 8 Dec it counted every byte streamed since the epoch's first sample, and a
                    // busy 60 s epoch (300 samples, 162 MB, keyframes only at its ends) failed for ever from its
                    // 243rd frame on: 74 screen and moment chunks retried hourly (bug note 2026-12-08T05-11-32).
                    ensure!(data.len()<=sample_bound(),"video sample exceeds decode memory bound");
                    let sample=Sample{host_ns:*host_ns,end_ns:*end_ns,key:*key,data};
                    self.decoded+=1;
                    open.rgb=None;
                    if i+1==rows.len() {open.rgb=Some(open.decoder.decode(&sample)?);} else {open.decoder.advance(&sample)?;}
                    open.shas.push(sha.clone());
                }
                let rgb=open.rgb.clone().context("decoded video frame")?;
                self.open=Some(open);
                image::RgbImage::from_raw(segment.format.width,segment.format.height,rgb).context("decoded video geometry")?
            }
            #[cfg(not(target_os="macos"))]
            anyhow::bail!("HEVC representative requires macOS");
        };
        ensure!(more(),"embedding video preparation cancelled");
        Ok((image, sample_host, sample_end))
    }
}
/// Close abandoned epochs at startup; their committed samples remain reconstructible.
pub fn recover(root: &Path) -> Result<()> {
    let db = store::open(root)?;
    store::written(&db, |db| Ok(db.execute("UPDATE video_segments SET closed=1 WHERE closed=0 AND session IN (SELECT id FROM sessions WHERE complete_wall_ns IS NOT NULL)",[])?))?;
    Ok(())
}

/// Epochs one compaction pass tiers at most before metadata packing and the caller's gate get a turn. The gate is
/// asked between frames as well, so a larger budget never delays a stop; 4 left the pass loop's own overhead
/// (audio scan, chunk packing, timeline catch-up) between every four epochs of a 5,513-epoch backlog (12 Nov).
pub const PASS_EPOCHS: usize = 16;
/// Closed empty epochs one writer job retires at most.
pub const RETIRE_EPOCHS: usize = 512;
/// An epoch whose tiering failed is not tried again in this process for this long; the next ones go on meanwhile.
pub const FAILED_RETRY: std::time::Duration = std::time::Duration::from_secs(3600);
/// An epoch whose tiering failed this many times (each `FAILED_RETRY` apart, across restarts: `video_tier_failures`)
/// is parked: it keeps its hot footage, is reported once with its reason and is not tried again (review of the night
/// pass, 13 Nov, non-blocker 5: a bad epoch was decoded again every hour and its error came back each pass).
/// `DELETE FROM video_tier_failures` lets parked epochs try again.
pub const PARK_AFTER: i64 = 3;
/// What one tiering call did.
#[derive(Debug, Default)]
pub struct Tiering {
    /// Epochs re-encoded into their month pack.
    pub tiered: usize,
    /// Closed epochs without a sample, older than a day, marked `archive` (nothing to re-encode).
    pub retired: usize,
    /// One line per epoch that failed; it keeps its hot footage and is retried after `FAILED_RETRY`, until it is
    /// parked (`PARK_AFTER`), which its last line says.
    pub errors: Vec<String>,
    /// Epochs parked by this call (`PARK_AFTER`).
    pub parked: usize,
}
fn failed() -> &'static std::sync::Mutex<std::collections::HashMap<(PathBuf, i64), std::time::Instant>> {
    static FAILED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<(PathBuf, i64), std::time::Instant>>> = std::sync::OnceLock::new();
    FAILED.get_or_init(Default::default)
}
/// Marks closed hot epochs without a sample whose span ended before `cutoff` as `archive`, `RETIRE_EPOCHS` per writer
/// job. An epoch whose first row met a busy archive is left closed and empty (`docs/screen.md`); before 13 Nov tiering
/// skipped such rows without retiring them, and from 2 Nov 15:51 four of them filled every slot of the oldest-first
/// selection, so no epoch was tiered for ten days and hot.sqlite grew to 90 GB (disk audit, 12 Nov).
pub fn retire_empty(queue: &crate::live::Queue, cutoff: u64) -> Result<usize> {
    let mut retired = 0;
    loop {
        let n = queue.background(move |tx| {
            Ok(tx.execute(
                "UPDATE video_segments SET tier='archive' WHERE id IN (SELECT id FROM video_segments s WHERE tier='hot' AND closed=1 AND wall_ns+(end_ns-start_ns)<=?1 AND NOT EXISTS(SELECT 1 FROM video_samples WHERE segment=s.id) LIMIT ?2)",
                params![cutoff as i64, RETIRE_EPOCHS as i64],
            )?)
        })?;
        retired += n;
        if n < RETIRE_EPOCHS {
            return Ok(retired);
        }
    }
}
/// How long tiering waits for the archive's readers to let go, at an epoch's start and again at its swap, before it
/// leaves the epoch hot for the next pass. A reader holds the lifetime lock for one bounded step; the search indexer
/// took it back within a third of a second all day on 13 Nov, and a pass that gave up at its first refused probe
/// tiered nothing from 10:22 to 20:03 while the backlog grew from 117 to 229 epochs.
pub const HELD_WAIT: std::time::Duration = std::time::Duration::from_secs(30);
/// How often a waiting pass probes the lock again, and how often it asks the caller's gate meanwhile (the app's asks
/// the power source and idle time).
const HELD_POLL: std::time::Duration = std::time::Duration::from_millis(50);
const HELD_ASK: std::time::Duration = std::time::Duration::from_secs(1);
/// Waits up to `wait` until no reader holds the archive (true), or `more()` refuses. The lock itself is not kept:
/// holding it would make every new reader wait for this pass.
fn readers_gone(root: &Path, wait: std::time::Duration, more: &mut dyn FnMut() -> bool) -> Result<bool> {
    let started = std::time::Instant::now();
    let mut asked = started;
    loop {
        if compact::exclusive_lock(root)?.is_some() {
            return Ok(true);
        }
        if started.elapsed() >= wait {
            return Ok(false);
        }
        if asked.elapsed() >= HELD_ASK {
            if !more() {
                return Ok(false);
            }
            asked = std::time::Instant::now();
        }
        std::thread::sleep(HELD_POLL);
    }
}
/// Tiers closed epochs older than a day, oldest first, up to `max` per call, behind the same lifetime and power gate as
/// audio. Every new sample is verified to decode before the hot references are replaced in one writer job. Empty
/// epochs are retired first; an epoch that fails, or that a pinned command keeps hot, is passed over for the next one,
/// so no epoch can hold the queue. After each tiered epoch its hot blobs are collected and the hot pack gives back the
/// pages, as the audio and image paths do.
#[cfg(target_os = "macos")]
pub fn tier_while(root: &Path, now: u64, max: usize, more: &mut dyn FnMut() -> bool) -> Result<Tiering> {
    tier_waiting(root, now, max, HELD_WAIT, more)
}
#[cfg(target_os = "macos")]
fn tier_waiting(root: &Path, now: u64, max: usize, wait: std::time::Duration, more: &mut dyn FnMut() -> bool) -> Result<Tiering> {
    let mut result = Tiering::default();
    let Some(_owner) = compact::owner(root)? else {
        return Ok(result);
    };
    let queue = crate::live::Queue::shared(root)?;
    let db = store::open(root)?;
    let cutoff = now.saturating_sub(DAY_NS);
    result.retired = retire_empty(&queue, cutoff)?;
    let key_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    failed().lock().unwrap().retain(|_, at| at.elapsed() < FAILED_RETRY);
    let (mut after_wall, mut after_id) = (i64::MIN, i64::MIN);
    let (mut seen, mut stopped, mut kept_hot) = (0usize, false, 0usize);
    let mut holder = None;
    while result.tiered < max {
        if !more() {
            stopped = true;
            break;
        }
        let Some(candidate) = db
            .prepare_cached("SELECT id,session,geometry,format,start_ns,end_ns,wall_ns,fps,tier,closed FROM video_segments s WHERE tier='hot' AND closed=1 AND wall_ns+(end_ns-start_ns)<=?1 AND (wall_ns>?2 OR (wall_ns=?2 AND id>?3)) AND NOT EXISTS(SELECT 1 FROM video_tier_failures f WHERE f.segment=s.id AND f.failures>=?4) ORDER BY wall_ns,id LIMIT 1")?
            .query_row(params![cutoff as i64, after_wall, after_id, PARK_AFTER], row)
            .optional()?
        else {
            break;
        };
        (after_wall, after_id) = (candidate.wall_ns as i64, candidate.id);
        seen += 1;
        if failed().lock().unwrap().contains_key(&(key_root.clone(), candidate.id)) {
            continue;
        }
        match tier_epoch(root, &db, &queue, candidate.id, wait, more) {
            Ok(Epoch::Tiered) => result.tiered += 1,
            Ok(Epoch::Retired) => result.retired += 1,
            Ok(Epoch::KeptHot) => kept_hot += 1,
            // A reader held the archive through the whole wait (a pinned screen command, a clip export): every later
            // epoch would be decoded and re-encoded only to find the same lock at its swap. The next pass tries again
            // (review, 13 Nov).
            Ok(Epoch::Held(readers)) => {
                kept_hot += 1;
                holder = Some(readers);
                break;
            }
            Ok(Epoch::Stopped) => {
                stopped = true;
                break;
            }
            Err(e) => {
                let text = format!("{e:#}");
                if compact::interrupted(&text) {
                    return Err(e);
                }
                failed().lock().unwrap().insert((key_root.clone(), candidate.id), std::time::Instant::now());
                let (id, reason) = (candidate.id, text.clone());
                let failures = queue.background(move |tx| {
                    tx.execute(
                        "INSERT INTO video_tier_failures VALUES(?1,1,?2,?3) ON CONFLICT(segment) DO UPDATE SET failures=failures+1,reason=?2,wall_ns=?3",
                        params![id, reason, crate::wall_ns() as i64],
                    )?;
                    Ok(tx.query_row("SELECT failures FROM video_tier_failures WHERE segment=?1", [id], |r| r.get::<_, i64>(0))?)
                });
                match failures {
                    Ok(n) if n >= PARK_AFTER => {
                        result.parked += 1;
                        result.errors.push(format!("video epoch {id}: {text} (failed {n} times; parked with its hot footage, not tried again)"));
                    }
                    Ok(_) => result.errors.push(format!("video epoch {id}: {text}")),
                    Err(e) => result.errors.push(format!("video epoch {id}: {text} (its failure count was not kept: {e:#})")),
                }
            }
        }
    }
    if result.tiered == 0 && seen > 0 && !stopped {
        let eligible: i64 = db.query_row("SELECT count(*) FROM video_segments WHERE tier='hot' AND closed=1 AND wall_ns+(end_ns-start_ns)<=?1", [cutoff as i64], |r| r.get(0))?;
        report_stall(&format!(
            "Archive video tiering tiered none of {eligible} epochs older than a day ({} failed, {kept_hot} kept hot by a reader or a pinned command, {} waiting to retry after a failure){}",
            result.errors.len(),
            failed().lock().unwrap().keys().filter(|(r, _)| *r == key_root).count(),
            holder.map(|h| format!("; the archive was held by {h}")).unwrap_or_default(),
        ));
    }
    Ok(result)
}
/// Logs a stall at most once an hour per process: passes with nothing to do run every five minutes.
fn report_stall(line: &str) {
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    let mut last = LAST.lock().unwrap();
    if last.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(3600)) {
        eprintln!("{line}");
        *last = Some(std::time::Instant::now());
    }
}
#[cfg(target_os = "macos")]
enum Epoch {
    Tiered,
    Retired,
    KeptHot,
    /// A reader held the lifetime lock through `wait` before any work started: who (`compact::readers_held`).
    Held(String),
    Stopped,
}
/// What an epoch older than a day is re-encoded to: the screen at its own size, one frame a second, quality 0.5. The
/// camera is never re-encoded (`None`): its samples move to the month pack as recorded (Toby, 1 Dec 22:10).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Kept {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub quality: f64,
}
impl Kept {
    pub fn of(seg: &Segment) -> Option<Self> {
        (seg.geometry.display != CAMERA_DISPLAY).then(|| Kept { width: seg.format.width, height: seg.format.height, fps: 1, quality: 0.5 })
    }
}
/// Resamples packed RGB8 from `sw`×`sh` to `dw`×`dh` by area averaging (each output pixel the mean of the source area
/// it covers, fractional edges weighted).
pub fn scale_rgb(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let (sw, sh, dw, dh) = (sw as usize, sh as usize, dw as usize, dh as usize);
    assert!(src.len() == sw * sh * 3 && dw > 0 && dh > 0, "scale_rgb: frame size");
    // Weights of the source cells under each destination cell along one axis.
    fn spans(s: usize, d: usize) -> Vec<Vec<(usize, f32)>> {
        let ratio = s as f64 / d as f64;
        (0..d)
            .map(|i| {
                let (a, b) = (i as f64 * ratio, (i + 1) as f64 * ratio);
                let mut out = vec![];
                let mut j = a.floor() as usize;
                while (j as f64) < b && j < s {
                    let w = (b.min(j as f64 + 1.) - a.max(j as f64)) / ratio;
                    if w > 0. {
                        out.push((j, w as f32));
                    }
                    j += 1;
                }
                out
            })
            .collect()
    }
    let (xs, ys) = (spans(sw, dw), spans(sh, dh));
    // Horizontal pass into f32 rows, then vertical.
    let mut mid = vec![0f32; dw * sh * 3];
    for y in 0..sh {
        let row = &src[y * sw * 3..(y + 1) * sw * 3];
        for (x, span) in xs.iter().enumerate() {
            let mut acc = [0f32; 3];
            for &(j, w) in span {
                for c in 0..3 {
                    acc[c] += row[j * 3 + c] as f32 * w;
                }
            }
            mid[(y * dw + x) * 3..(y * dw + x) * 3 + 3].copy_from_slice(&acc);
        }
    }
    let mut out = vec![0u8; dw * dh * 3];
    for (y, span) in ys.iter().enumerate() {
        for x in 0..dw {
            let mut acc = [0f32; 3];
            for &(j, w) in span {
                for c in 0..3 {
                    acc[c] += mid[(j * dw + x) * 3 + c] * w;
                }
            }
            for c in 0..3 {
                out[(y * dw + x) * 3 + c] = acc[c].round().clamp(0., 255.) as u8;
            }
        }
    }
    out
}
/// One closed <=60 s epoch: decode, re-encode (`Kept`: the screen at 1 fps), verify, store cold, swap references,
/// collect, reclaim. A camera epoch skips the re-encode: its recorded samples are stored cold unchanged.
#[cfg(target_os = "macos")]
fn tier_epoch(root: &Path, db: &rusqlite::Connection, queue: &crate::live::Queue, id: i64, wait: std::time::Duration, more: &mut dyn FnMut() -> bool) -> Result<Epoch> {
    // The swap needs the exclusive lifetime lock; while a reader holds it, decoding would be wasted. Probed before this
    // epoch's own shared lock (flock locks are per open file, so a held shared lock here would refuse the probe).
    if !readers_gone(root, wait, more)? {
        if !more() {
            return Ok(Epoch::Stopped);
        }
        return Ok(Epoch::Held(compact::readers_held()));
    }
    let reader = compact::reader_lock(root)?;
    let Some(seg)=db.query_row("SELECT id,session,geometry,format,start_ns,end_ns,wall_ns,fps,tier,closed FROM video_segments WHERE id=?1 AND tier='hot' AND closed=1",[id],row).optional()? else {return Ok(Epoch::KeptHot)};
    let old = samples(root, seg.id, u64::MAX >> 1)?;
    if old.is_empty() {
        drop(reader);
        let n = queue.background(move |tx| Ok(tx.execute("UPDATE video_segments SET tier='archive' WHERE id=?1 AND tier='hot' AND closed=1 AND NOT EXISTS(SELECT 1 FROM video_samples WHERE segment=?1)", [id])?))?;
        return Ok(if n == 1 { Epoch::Retired } else { Epoch::KeptHot });
    }
    let hot_bytes: usize = old.iter().map(|s| s.data.len()).sum();
    let (cold, format, fps) = match Kept::of(&seg) {
        Some(kept) => match reencode(&seg, &old, kept, more)? {
            Some((cold, format)) => (cold, format, kept.fps),
            None => return Ok(Epoch::Stopped),
        },
        // The camera, as recorded (Toby, 1 Dec 22:10): the same bytes, size and rate, in the month pack.
        None => (old, seg.format.clone(), seg.fps),
    };
    if !more() {return Ok(Epoch::Stopped);}
    let pack = store::month(seg.wall_ns);
    let cold_shas: Vec<String> = cold
        .iter()
        .map(|s| {
            metrics::bump(&metrics::SAMPLE_HASHES);
            hash(&s.data)
        })
        .collect();
    let items: Vec<_> = cold
        .iter()
        .zip(&cold_shas)
        .map(|(s, sha)| (key(sha), s.data.as_slice()))
        .collect();
    store::put(root, &pack, &items)?;
    let (cold_keys, cold_pack): (Vec<String>, String) = (items.iter().map(|(k, _)| k.clone()).collect(), pack.clone());
    drop(reader);
    if !more() {return Ok(Epoch::Stopped);}
    // The reference swap is one writer job. It runs only while no reader holds the archive (a pinned command
    // keeps its frames hot), re-checks the epoch, and queues the hot blobs for collection. A reader met at the swap
    // is waited out (`HELD_WAIT`) and the job sent again, outside the writer, so live writes never wait for a reader.
    let (format, cold, cold_shas) = (
        serde_json::to_string(&format)?,
        std::sync::Arc::new(cold),
        std::sync::Arc::new(cold_shas),
    );
    let swap_started = std::time::Instant::now();
    let swapped = loop {
        let (r, format, cold, shas, pack) = (
            root.to_path_buf(),
            format.clone(),
            cold.clone(),
            cold_shas.clone(),
            pack.clone(),
        );
        let span = (seg.start_ns, seg.end_ns);
        let swapped = queue.background(move |tx| swap(tx, &r, id, span, &pack, &format, &cold, &shas, fps))?;
        if let Some(swapped) = swapped {
            break Some(swapped);
        }
        #[cfg(test)]
        SWAPS_REFUSED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let left = wait.saturating_sub(swap_started.elapsed());
        if left.is_zero() || !readers_gone(root, left, more)? {
            // Readers outlasted the wait: the next epochs would meet them too (review, 13 Nov).
            break None;
        }
    };
    if swapped != Some(true) {
        // The cold blobs just written to the month pack are referenced by nothing (review of the night pass, 13 Nov,
        // non-blocker 6): queue them for collection, which deletes only blobs no row references (`store::referenced`),
        // so a blob another epoch shares stays, and a later pass writes them again.
        if let Err(e) = queue.background(move |tx| {
            for k in &cold_keys {
                store::queue_gc(tx, &cold_pack, k)?;
            }
            Ok(())
        }) {
            eprintln!("Archive video epoch {id} kept hot; its unused cold blobs are swept later: {e:#}");
        }
        if swapped.is_none() && more() {
            return Ok(Epoch::Held(compact::readers_held()));
        }
        return Ok(Epoch::KeptHot);
    }
    // The hot blobs go now and their pages back to the disk: before 13 Nov only the audio path reclaimed the hot pack
    // (8192 pages per audio group), so freed video pages were only reused, never returned.
    // The epoch is tiered whatever happens here; a failure only delays the space (the next pass collects again).
    // Since 8 Dec the pages are given back only when the disk is nearly full (`store::routine_reclaim`); otherwise the
    // next epochs reuse them (bug note 2026-12-08T00-06-09 item 4).
    let reclaimed = compact::collect_all(queue, root, more).and_then(|_| {
        if store::routine_reclaim(root) {
            store::reclaim_pack(root, store::HOT, ((hot_bytes / 4096) as u32).saturating_add(1024).max(8192))
        } else {
            Ok(())
        }
    });
    if let Err(e) = reclaimed {
        eprintln!("Archive video epoch {id} tiered; its hot space is reclaimed later: {e:#}");
    }
    Ok(Epoch::Tiered)
}

/// The screen's re-encode of one epoch (`Kept`): every frame due at its rate decoded, encoded and the result checked to
/// decode; `None` when `more()` refused on the way.
#[cfg(target_os = "macos")]
fn reencode(seg: &Segment, old: &[Sample], kept: Kept, more: &mut dyn FnMut() -> bool) -> Result<Option<(Vec<Sample>, Format)>> {
    let same_size = (kept.width, kept.height) == (seg.format.width, seg.format.height);
    let direct_420 = same_size && seg.format.width % 2 == 0 && seg.format.height % 2 == 0;
    if direct_420 {
        match reencode_pass(seg, old, kept, more, true) {
            Ok(done) => return Ok(done),
            // The 4:2:0 hand-off failed, at its decoder or midway through the epoch: the epoch is transcoded again from
            // its first sample on the 32BGRA path that worked before it, with a fresh decoder, encoder and output, so
            // nothing of the failed pass is kept twice. A refusal (`more`) is never a failure: it stops both passes.
            Err(e) => {
                metrics::bump(&metrics::TIER_420_FALLBACKS);
                #[cfg(test)]
                TEST_420_FALLBACKS.with(|n| n.set(n.get() + 1));
                eprintln!("Video tiering: epoch {} not transcoded in 4:2:0 ({e:#}); transcoded on the 32BGRA path", seg.id);
            }
        }
    }
    reencode_pass(seg, old, kept, more, false)
}
/// Tests only: the 4:2:0 transcode fails at `step` (0: creating its decoder; n: its n-th decoder call, a decode or an
/// advance), as hardware without that output, or one that refuses it midway, would.
#[cfg(all(test, target_os = "macos"))]
thread_local!(static TEST_FAIL_420_AT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) });
/// Tests only: transcodes done again on the 32BGRA path after the 4:2:0 one failed.
#[cfg(all(test, target_os = "macos"))]
thread_local!(static TEST_420_FALLBACKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) });
#[cfg(target_os = "macos")]
fn fault_420(step: usize) -> Result<()> {
    #[cfg(test)]
    if TEST_FAIL_420_AT.with(|f| f.get()) == Some(step) {
        anyhow::bail!("test: no 4:2:0 output at step {step}");
    }
    let _ = step;
    Ok(())
}
/// One transcode of the epoch: `direct_420` decodes straight to the encoder's 4:2:0 input, otherwise to 32BGRA (the
/// path before 15 Dec).
#[cfg(target_os = "macos")]
fn reencode_pass(seg: &Segment, old: &[Sample], kept: Kept, more: &mut dyn FnMut() -> bool, direct_420: bool) -> Result<Option<(Vec<Sample>, Format)>> {
    let same_size = (kept.width, kept.height) == (seg.format.width, seg.format.height);
    let mut calls = 0usize;
    let mut decoder = if direct_420 {
        fault_420(calls)?;
        native::Decoder::new_420(&seg.format)?
    } else {
        native::Decoder::new(&seg.format)?
    };
    let mut encoder = native::Encoder::new(kept.width, kept.height, kept.fps, kept.quality)?;
    let mut cold = vec![];
    let mut format = None;
    let mut next = seg.start_ns;
    for sample in old {
        if !more() {
            return Ok(None);
        }
        if direct_420 {
            calls += 1;
            fault_420(calls)?;
        }
        if sample.host_ns >= next || cold.last().is_none_or(|s: &Sample|sample.host_ns>s.end_ns) {
            let mut s = if same_size {
                // Direct CVPixelBuffer hand-off: zero CPU BGRA->RGB->BGRA conversion per tiered frame.
                let pixel = decoder.decode_pixel_buffer(sample)?;
                native::untag(&pixel);
                if format.is_none() {
                    let (f, s) = encoder.encode_pixels(&pixel, sample.host_ns, sample.end_ns)?;
                    format = Some(f);
                    s
                } else {
                    encoder.encode_pixels_sample(&pixel, sample.host_ns, sample.end_ns)?
                }
            } else {
                metrics::bump(&metrics::TIER_RGB_COPIES);
                let rgb = decoder.decode(sample)?;
                let rgb = scale_rgb(&rgb, seg.format.width, seg.format.height, kept.width, kept.height);
                metrics::bump(&metrics::TIER_RGB_COPIES);
                let (f, s) = encoder.encode(&rgb, sample.host_ns, sample.end_ns)?;
                format = Some(f);
                s
            };
            if let Some(prev) = cold.last_mut() {
                let prev: &mut Sample = prev;
                prev.end_ns = prev.end_ns.min(s.host_ns);
            }
            s.end_ns = sample.end_ns;
            cold.push(s);
            // A tenth of slack: a 30 fps frame lands a hair before each tenth of a second (33,333,333 ns steps).
            let step = 1_000_000_000 / kept.fps as u64;
            next = sample.host_ns + step - step / 10;
        } else {
            decoder.advance(sample)?;
            cold.last_mut().unwrap().end_ns = sample.end_ns;
        }
    }
    let format = format.context("empty archival epoch")?;
    let mut check = native::Decoder::new(&format)?;
    for s in &cold {
        if !more() {return Ok(None);}
        // Hardware-decode every cold frame and verify its coded geometry without allocating/copying RGB.
        check.verify(s, format.width, format.height)?;
    }
    Ok(Some((cold, format)))
}
/// One epoch's reference swap inside a writer job: `None` while a reader holds the archive, `Some(false)` when the
/// epoch changed meanwhile, `Some(true)` once its samples point at the cold blobs.
#[cfg(target_os = "macos")]
#[allow(clippy::too_many_arguments)]
fn swap(tx: &rusqlite::Connection, root: &Path, id: i64, span: (u64, u64), pack: &str, format: &str, cold: &[Sample], shas: &[String], fps: u32) -> Result<Option<bool>> {
    let Some(_lock) = compact::exclusive_lock(root)? else { return Ok(None) };
    // The epoch's span as it was decoded: a forget that cut it meanwhile (`forget.rs`) changed its end, and the cold
    // samples would bring the forgotten frames back.
    let unchanged: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM video_segments WHERE id=?1 AND tier='hot' AND closed=1 AND start_ns=?2 AND end_ns=?3)", params![id, span.0 as i64, span.1 as i64], |r| r.get(0))?;
    if !unchanged {
        return Ok(Some(false));
    }
    let refs = tx
        .prepare("SELECT pack,sha256 FROM video_samples WHERE segment=?1")?
        .query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (p, sha) in refs {
        store::queue_gc(tx, &p, &key(&sha))?;
    }
    tx.execute("DELETE FROM video_samples WHERE segment=?1", [id])?;
    for (s, sha) in cold.iter().zip(shas) {
        ensure!(store::has(root, pack, &key(sha))?, "archival video blob missing");
        tx.prepare_cached("INSERT INTO video_samples VALUES(?1,?2,?3,?4,?5,?6)")?.execute(params![id, s.host_ns as i64, s.end_ns as i64, s.key, sha, pack])?;
    }
    tx.execute("UPDATE video_segments SET tier='archive',fps=?3,format=?2 WHERE id=?1", params![id, format, fps])?;
    Ok(Some(true))
}

/// Swaps refused because a reader held the archive (tests).
#[cfg(test)]
static SWAPS_REFUSED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Runs inside the next sample's writer transaction, before its rows (tests).
#[cfg(test)]
static BEFORE_VIDEO_WRITE: std::sync::Mutex<Option<(PathBuf, Box<dyn FnOnce() + Send>)>> = std::sync::Mutex::new(None);

#[cfg(test)]
mod tests {
    use super::*;
    /// Makes one committed sample unreadable where it is stored: zeroed in its epoch's file, or deleted from its pack.
    fn lose(root: &Path, sha: &str) {
        let db = store::open(root).unwrap();
        let pack: String = db.query_row("SELECT pack FROM video_samples WHERE sha256=?1", [sha], |r| r.get(0)).unwrap();
        if crate::video_file::is_location(&pack) {
            // The file cut short before the sample: its bytes are missing.
            let (file, offset, _) = crate::video_file::parse(&pack).unwrap();
            std::fs::OpenOptions::new().write(true).open(crate::video_file::path(root, &file)).unwrap().set_len(offset).unwrap();
        } else {
            store::with_pack(root, &pack, |p| Ok(p.execute("DELETE FROM blobs WHERE key=?1", [key(sha)])?)).unwrap();
        }
    }
    /// A committed sample's bytes, wherever they are stored.
    fn stored(root: &Path, pack: &str, sha: &str) -> Option<Vec<u8>> {
        if crate::video_file::is_location(pack) {
            crate::video_file::read(root, pack, sha).unwrap()
        } else {
            store::get(root, pack, &key(sha)).unwrap()
        }
    }
    fn fixture(root: &Path) -> (Writer, i64) {
        let writer = Writer::open(&root.join("session-video")).unwrap();
        let geometry = Geometry {
            display: 1,
            x: 0.,
            y: 0.,
            width: 64,
            height: 32,
        };
        let format = Format {
            width: 64,
            height: 32,
            hvcc: vec![],
            parameters: vec![],
        };
        let segment = writer
            .begin(&geometry, &format, 1_000_000_000, 1, 5)
            .unwrap();
        (writer, segment)
    }
    #[test]
    fn video_reserves_the_writer_before_its_snapshot_and_retrieval_remains_read_only() {
        let root = tempfile::tempdir().unwrap();
        let (writer, id) = fixture(root.path());
        let mut stale = store::open(root.path()).unwrap();
        let other = store::open(root.path()).unwrap();
        // Reproduce the historical read -> other writer commit -> write race.
        let tx = stale.transaction().unwrap();
        tx.query_row("SELECT closed FROM video_segments WHERE id=?1", [id], |r| r.get::<_, bool>(0)).unwrap();
        other.execute("INSERT INTO sessions(name,started_wall_ns) VALUES('audio-race',0)", []).unwrap();
        let error = tx.execute("UPDATE video_segments SET end_ns=end_ns WHERE id=?1", [id]).unwrap_err();
        assert!(matches!(error, rusqlite::Error::SqliteFailure(e, _) if e.extended_code == 517), "expected SQLITE_BUSY_SNAPSHOT: {error}");
        tx.rollback().unwrap();

        let path = root.path().join(store::INDEX);
        let index = path.canonicalize().unwrap();
        *BEFORE_VIDEO_WRITE.lock().unwrap() = Some((index, Box::new(move || {
            let rival = rusqlite::Connection::open(path).unwrap();
            rival.busy_timeout(std::time::Duration::ZERO).unwrap();
            let error = rival.execute("INSERT INTO sessions(name,started_wall_ns) VALUES('competing-evidence',0)", []).unwrap_err();
            assert!(matches!(error, rusqlite::Error::SqliteFailure(e, _) if e.code == rusqlite::ErrorCode::DatabaseBusy));
        })));
        writer.append(id, &Sample { host_ns:1_000_000_000, end_ns:1_200_000_000, key:true, data:vec![1,2,3] }).unwrap();
        other.execute("INSERT INTO sessions(name,started_wall_ns) VALUES('competing-evidence',0)", []).unwrap();
        writer.append(id, &Sample { host_ns:1_200_000_000, end_ns:1_400_000_000, key:false, data:vec![4,5,6] }).unwrap();
        // The batch (`Writer`) commits before another process takes the hot pack's write lock.
        assert!(crate::live::Queue::shared(root.path()).unwrap().settle(std::time::Duration::from_secs(10)));
        store::with_pack(root.path(), store::HOT, |_| Ok(())).unwrap();
        let pack = rusqlite::Connection::open(store::pack_path(root.path(), store::HOT).unwrap()).unwrap();
        pack.execute_batch("BEGIN IMMEDIATE").unwrap();
        let (segment, samples) = at(&root.path().join("session-video"), 1, 1_300_000_000).unwrap().unwrap();
        assert_eq!(segment.id,id);
        assert_eq!(samples.last().unwrap().data,[4,5,6], "screenshot retrieval beside an active pack writer");
        pack.execute_batch("ROLLBACK").unwrap();
    }

    #[test]
    fn committed_samples_survive_abrupt_writer_end_and_idle_is_one_blob() {
        let root = tempfile::tempdir().unwrap();
        let (writer, id) = fixture(root.path());
        writer
            .append(
                id,
                &Sample {
                    host_ns: 1_000_000_000,
                    end_ns: 1_200_000_000,
                    key: true,
                    data: vec![1, 2, 3],
                },
            )
            .unwrap();
        writer.extend(id, 10_200_000_000).unwrap();
        drop(writer);
        let (segment, samples) = at(&root.path().join("session-video"), 1, 10_000_000_000)
            .unwrap()
            .unwrap();
        assert!(!segment.closed);
        assert_eq!(samples.len(), 1);
        assert_eq!(samples[0].end_ns, 10_200_000_000);
        assert!(at(&root.path().join("session-video"), 1, 10_200_000_000)
            .unwrap()
            .is_none());
        let db = store::open(root.path()).unwrap();
        let pack: String = db.query_row("SELECT pack FROM video_samples WHERE segment=?1", [id], |r| r.get(0)).unwrap();
        assert!(crate::video_file::is_location(&pack), "{pack}");
        assert!(store::referenced(&db, &pack, &key(&hash(&[1, 2, 3]))).unwrap());
        assert_eq!(stored(root.path(), &pack, &hash(&[1, 2, 3])).unwrap(), [1, 2, 3]);
        store::ensure_blob(root.path(), "hot", "v/unpublished", &[9]).unwrap();
        assert!(!store::referenced(&db, "hot", "v/unpublished").unwrap());
    }
    #[test]
    #[ignore = "only invoked by the crash-safety parent with an isolated root"]
    fn crash_writer_child() {
        // A helper the crash test runs as a subprocess; on its own (`--run-ignored all`) it has nothing to do.
        let Some(root) = std::env::var_os("HEIMDALL_VIDEO_CRASH_ROOT") else { return };
        let (writer, id) = fixture(Path::new(&root));
        writer
            .append(
                id,
                &Sample {
                    host_ns: 1_000_000_000,
                    end_ns: 1_200_000_000,
                    key: true,
                    data: vec![4, 5, 6],
                },
            )
            .unwrap();
        // Handed over and committed (the batch's commit, at NORMAL).
        assert!(crate::live::settle(Path::new(&root), std::time::Duration::from_secs(10)));
        // Still in the batch when the process dies: lost, as the note accepts (at most about a second).
        writer.append(id, &Sample { host_ns: 1_200_000_000, end_ns: 1_400_000_000, key: false, data: vec![7, 8, 9] }).unwrap();
        unsafe { libc::raise(libc::SIGKILL) };
    }
    #[test]
    fn killed_writer_preserves_committed_tail_and_recovery_never_closes_live_owner() {
        use std::os::unix::process::ExitStatusExt;
        let root = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "video::tests::crash_writer_child"])
            .env("HEIMDALL_VIDEO_CRASH_ROOT", root.path())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert_eq!(status.signal(), Some(libc::SIGKILL));
        let session = root.path().join("session-video");
        let (old, samples) = at(&session, 1, 1_000_000_000).unwrap().unwrap();
        assert_eq!(samples[0].data, [4, 5, 6]);
        assert!(!old.closed);
        // Batched commits after a kill (bug note 2026-12-08T00-06-09): the committed batch is whole, the one still in
        // memory is gone without a trace, and no row names a blob that is not there.
        let db = store::open(root.path()).unwrap();
        let rows: Vec<(String, String)> = db.prepare("SELECT sha256,pack FROM video_samples").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(|r| r.unwrap()).collect();
        assert_eq!(rows.len(), 1, "{rows:?}");
        for (sha, pack) in &rows {
            assert_eq!(stored(root.path(), pack, sha).map(|d| hash(&d)).as_deref(), Some(sha.as_str()));
        }
        drop(db);
        let next = Writer::open(&root.path().join("session-next")).unwrap();
        next.recover_previous().unwrap();
        assert!(at(&session, 1, 1_000_000_000).unwrap().unwrap().0.closed);
        let (_, live) = fixture(root.path());
        next.recover_previous().unwrap();
        let db = store::open(root.path()).unwrap();
        assert!(!db
            .query_row(
                "SELECT closed FROM video_segments WHERE id=?1",
                [live],
                |r| r.get::<_, bool>(0)
            )
            .unwrap());
    }
    /// Bug notes 2026-12-08T00-06-09 item 6 and 2026-12-07T22-26-50 item 3: the screen recorder's samples and idle
    /// coverage wait in a batch and reach the index together about once a second (one pack transaction, one relaxed
    /// index commit), not one full-sync pack commit plus one full-sync index commit per frame on the capture callback.
    /// Readers in this process see every frame at once; every frame is kept, in order.
    #[test]
    fn screen_writes_are_batched_once_a_second_and_every_frame_is_kept() {
        let root = tempfile::tempdir().unwrap();
        let (writer, id) = fixture(root.path());
        let raw = |root: &Path| -> i64 {
            store::read_index(root).unwrap().query_row("SELECT count(*) FROM video_samples WHERE segment=?1", [id], |r| r.get(0)).unwrap()
        };
        let frame = |i: u64| Sample { host_ns: 1_000_000_000 + i * 200_000_000, end_ns: 1_200_000_000 + i * 200_000_000, key: i == 0, data: vec![i as u8, 7, 7] };
        for i in 0..5 {
            writer.append(id, &frame(i)).unwrap();
        }
        writer.extend(id, frame(4).host_ns + 100_000_000).unwrap();
        assert_eq!(raw(root.path()), 0, "800 ms of frames still in the batch");
        writer.append(id, &frame(5)).unwrap();
        assert_eq!(raw(root.path()), 6, "a second's frames committed together");
        writer.append(id, &frame(6)).unwrap();
        assert_eq!(raw(root.path()), 6);
        let all = samples(root.path(), id, u64::MAX >> 1).unwrap();
        assert_eq!(all.iter().map(|s| s.data[0]).collect::<Vec<_>>(), (0..7).collect::<Vec<u8>>(), "a reader sees every frame");
        writer.close(id).unwrap();
        let (closed, end): (bool, i64) = store::read_index(root.path()).unwrap().query_row("SELECT closed,end_ns FROM video_segments WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert!(closed && end == frame(6).end_ns as i64);
        // A sample for a closed epoch fails alone and the rest of its batch is kept. Its error reaches only its own
        // epoch's writer: the other epoch's hand-over succeeds, and the closed epoch's next hand-over says so.
        let (w2, next) = (Writer::open(&root.path().join("session-video")).unwrap(), fixture(root.path()).1);
        w2.append(next, &Sample { key: true, ..frame(10) }).unwrap();
        w2.append(id, &frame(11)).unwrap();
        w2.append(next, &frame(15)).unwrap();
        assert_eq!(samples(root.path(), next, u64::MAX >> 1).unwrap().len(), 2);
        assert_eq!(samples(root.path(), id, u64::MAX >> 1).unwrap().len(), 7);
        w2.append(id, &frame(20)).unwrap();
        let error = w2.close(id).unwrap_err();
        assert!(format!("{error:#}").contains("video segment closed"), "{error:#}");
        assert_eq!(samples(root.path(), id, u64::MAX >> 1).unwrap().len(), 7);
    }
    /// Review, 8 Dec: with no next frame, close, reader or settle (a capture stall, sleep), the batch was held in memory
    /// indefinitely. The flusher hands it over once it is `FLUSH_AGE` old.
    #[test]
    fn a_batch_nobody_touches_is_committed_within_a_few_seconds() {
        let root = tempfile::tempdir().unwrap();
        let (writer, id) = fixture(root.path());
        writer.append(id, &Sample { host_ns: 1_000_000_000, end_ns: 1_200_000_000, key: true, data: vec![1, 2, 3] }).unwrap();
        let raw = || -> i64 { store::read_index(root.path()).unwrap().query_row("SELECT count(*) FROM video_samples WHERE segment=?1", [id], |r| r.get(0)).unwrap() };
        assert_eq!(raw(), 0, "still in the batch");
        let started = std::time::Instant::now();
        while raw() == 0 && started.elapsed() < std::time::Duration::from_secs(10) {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        // Within the 10 s waited: `FLUSH_AGE` plus the writer's commit, longer while a parallel suite loads the Mac.
        assert_eq!(raw(), 1, "committed by the flusher alone");
    }
    /// Write-byte estimate for the batching (lab, run on demand): 25 s of 5 fps screen samples of 60 KB, through today's
    /// batch and through the old per-frame path (blob put plus a waiting full-sync write each), measured with this
    /// process's own disk counters (`proc_pid_rusage`: logical writes, and bytes the disk wrote).
    #[test]
    #[ignore = "lab measurement: cargo test -p heimdall-archive --lib video::tests::screen_write_bytes -- --ignored --nocapture"]
    fn screen_write_bytes_batched_vs_per_frame() {
        let run = |batched: bool| -> (u64, u64) {
            let root = tempfile::tempdir().unwrap();
            let (writer, id) = fixture(root.path());
            let queue = crate::live::Queue::shared(root.path()).unwrap();
            let before = store::process_disk_writes().unwrap();
            let mut x = 0x9e3779b9u32;
            for i in 0..125u64 {
                let data: Vec<u8> = (0..60_000).map(|_| { x ^= x << 13; x ^= x >> 17; x ^= x << 5; x as u8 }).collect();
                let sample = Sample { host_ns: 1_000_000_000 + i * 200_000_000, end_ns: 1_200_000_000 + i * 200_000_000, key: i == 0, data };
                if batched {
                    writer.append(id, &sample).unwrap();
                } else {
                    let sha = hash(&sample.data);
                    store::ensure_blob(root.path(), store::HOT, &key(&sha), &sample.data).unwrap();
                    let (session, s) = (writer.session, sample.clone());
                    queue.write(move |tx| append_rows(tx, id, session, s.host_ns, s.end_ns, s.key, &sha, store::HOT, None)).unwrap();
                }
            }
            assert!(queue.settle(std::time::Duration::from_secs(30)));
            let _ = store::open(root.path()).unwrap().execute_batch("PRAGMA wal_checkpoint(PASSIVE)");
            let _ = store::with_pack(root.path(), store::HOT, |p| Ok(p.execute_batch("PRAGMA wal_checkpoint(PASSIVE)")?));
            let after = store::process_disk_writes().unwrap();
            assert_eq!(samples(root.path(), id, u64::MAX >> 1).unwrap().len(), 125);
            (after.0 - before.0, after.1 - before.1)
        };
        let old = run(false);
        let new = run(true);
        eprintln!("screen 25 s at 5 fps, 60 KB samples: per-frame hot pack logical {:.1} MB physical {:.1} MB; batched into the epoch's file logical {:.1} MB physical {:.1} MB",
            old.0 as f64 / 1e6, old.1 as f64 / 1e6, new.0 as f64 / 1e6, new.1 as f64 / 1e6);
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn hardware_roundtrip_and_cold_tier_are_reconstructible() {
        let root = tempfile::tempdir().unwrap();
        let session = root.path().join("session-codec");
        let writer = Writer::open(&session).unwrap();
        let mut encoder = native::Encoder::new(64, 32, 5, 0.8).unwrap();
        let rgb: Vec<_> = (0..64 * 32)
            .flat_map(|i| [if i % 2 == 0 { 20 } else { 220 }; 3])
            .collect();
        let (format, sample) = encoder.encode(&rgb, 1_000_000_000, 1_200_000_000).unwrap();
        assert!(sample.key);
        assert!(!format.hvcc.is_empty());
        let id = writer
            .begin(
                &Geometry {
                    display: 1,
                    x: 0.,
                    y: 0.,
                    width: 64,
                    height: 32,
                },
                &format,
                sample.host_ns,
                1,
                5,
            )
            .unwrap();
        writer.append(id, &sample).unwrap();
        for i in 1..10 {
            let (_, s) = encoder
                .encode(
                    &rgb,
                    1_000_000_000 + i * 200_000_000,
                    1_200_000_000 + i * 200_000_000,
                )
                .unwrap();
            writer.append(id, &s).unwrap();
        }
        writer.close(id).unwrap();
        let hot = at(&session, 1, 2_800_000_000).unwrap().unwrap();
        // Every sample once, in the epoch's file: nothing of it in the hot pack (8 Dec).
        let file = crate::video_file::path(root.path(), &crate::video_file::of_epoch(root.path(), id).expect("the epoch's file"));
        let payload: u64 = hot.1.iter().map(|s| s.data.len() as u64).sum();
        assert_eq!(std::fs::metadata(&file).unwrap().len(), crate::video_file::HEADER + payload);
        let in_hot: i64 = store::with_pack(root.path(), store::HOT, |p| Ok(p.query_row("SELECT count(*) FROM blobs WHERE key LIKE 'v/%'", [], |r| r.get(0))?)).unwrap();
        assert_eq!(in_hot, 0);
        let mut decoder = native::Decoder::new(&hot.0.format).unwrap();
        let mut decoded = vec![];
        for s in &hot.1 {
            decoded = decoder.decode(s).unwrap();
        }
        assert_eq!(decoded.len(), rgb.len());
        let mean_error = decoded
            .iter()
            .zip(&rgb)
            .map(|(a, b)| (*a as f64 - *b as f64).abs())
            .sum::<f64>()
            / rgb.len() as f64;
        assert!(mean_error < 20., "codec error {mean_error}");
        assert_eq!(
            tier_while(root.path(), DAY_NS + 5_000_000_000, PASS_EPOCHS, &mut || false).unwrap().tiered,
            0
        );
        assert_eq!(
            tier_while(root.path(), DAY_NS + 5_000_000_000, PASS_EPOCHS, &mut || true).unwrap().tiered,
            1
        );
        let cold = at(&session, 1, 2_800_000_000).unwrap().unwrap();
        assert_eq!(cold.0.tier, "archive");
        assert_eq!(cold.0.fps, 1);
        assert_eq!(cold.1.len(), 2);
        let mut decoder = native::Decoder::new(&cold.0.format).unwrap();
        for s in &cold.1 {
            assert_eq!(decoder.decode(s).unwrap().len(), rgb.len());
        }
        compact::collect_now(root.path()).unwrap();
        assert!(at(&session, 1, 2_800_000_000).unwrap().is_some());
        assert!(!file.exists(), "the tiered epoch's hot file is removed whole");
    }
    /// One closed epoch of `frames` noise frames at 5 fps starting at `host_ns` (wall time 1 s), on display 1.
    #[cfg(target_os = "macos")]
    fn noise_epoch(writer: &Writer, host_ns: u64, frames: u64, seed: u32) -> i64 {
        let (w, h) = (256u32, 128u32);
        let mut encoder = native::Encoder::new(w, h, 5, 0.8).unwrap();
        let mut x = seed.wrapping_mul(2654435761).max(1);
        let mut id = None;
        for i in 0..frames {
            let rgb: Vec<u8> = (0..w * h * 3).map(|_| { x ^= x << 13; x ^= x >> 17; x ^= x << 5; x as u8 }).collect();
            let (format, sample) = encoder.encode(&rgb, host_ns + i * 200_000_000, host_ns + (i + 1) * 200_000_000).unwrap();
            let id = *id.get_or_insert_with(|| writer.begin(&Geometry { display: 1, x: 0., y: 0., width: w, height: h }, &format, sample.host_ns, 1, 5).unwrap());
            writer.append(id, &sample).unwrap();
        }
        let id = id.unwrap();
        writer.close(id).unwrap();
        id
    }
    /// Toby, 1 Dec 22:10 (bug note 2026-12-01T22-11-07): "let's just store the camera resolution fully from now on.
    /// Let's not compact it after some time, let's not lower the resolution". Two seconds of camera footage at 1080p
    /// 30 fps, older than a day, come out of tiering in the month pack byte for byte: 1080p, 30 frames a second, every
    /// sample, decodable; a screen epoch beside it keeps its own rule. Before, it came out at 720p and 10 fps.
    #[cfg(target_os = "macos")]
    #[test]
    fn camera_epochs_older_than_a_day_are_kept_as_recorded() {
        let root = tempfile::tempdir().unwrap();
        let writer = Writer::open(&root.path().join("session-camera")).unwrap();
        let (w, h) = (1920u32, 1080u32);
        let mut encoder = native::Encoder::new(w, h, 30, 0.8).unwrap();
        let mut id = None;
        let start = 1_000_000_000u64;
        let frame_ns = 1_000_000_000 / 30;
        let mut recorded = vec![];
        for i in 0..60u64 {
            // A gradient that moves, so frames differ as a person's would.
            let rgb: Vec<u8> = (0..(w * h) as usize).flat_map(|p| {
                let (x, y) = (p % w as usize, p / w as usize);
                [((x + i as usize * 8) % 256) as u8, ((y + i as usize * 4) % 256) as u8, 90]
            }).collect();
            let (format, sample) = encoder.encode(&rgb, start + i * frame_ns, start + (i + 1) * frame_ns).unwrap();
            let id = *id.get_or_insert_with(|| writer.begin(&Geometry { display: CAMERA_DISPLAY, x: 0., y: 0., width: w, height: h }, &format, sample.host_ns, 1, 30).unwrap());
            writer.append(id, &sample).unwrap();
            recorded.push(sample);
        }
        let id = id.unwrap();
        writer.close(id).unwrap();
        let screen = noise_epoch(&writer, 10_000_000_000, 2, 3);
        let t = tier_while(root.path(), DAY_NS + 100_000_000_000, PASS_EPOCHS, &mut || true).unwrap();
        assert_eq!((t.tiered, t.errors.len()), (2, 0), "{t:?}");
        let db = store::open(root.path()).unwrap();
        let seg = db.query_row("SELECT id,session,geometry,format,start_ns,end_ns,wall_ns,fps,tier,closed FROM video_segments WHERE id=?1", [id], row).unwrap();
        assert_eq!((seg.format.width, seg.format.height, seg.fps, seg.tier.as_str()), (1920, 1080, 30, "archive"));
        assert_eq!(seg.geometry.display, CAMERA_DISPLAY);
        let packs: Vec<String> = db.prepare("SELECT DISTINCT pack FROM video_samples WHERE segment=?1").unwrap().query_map([id], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(packs, [store::month(seg.wall_ns)], "moved out of the hot pack");
        let kept = samples(root.path(), id, u64::MAX >> 1).unwrap();
        assert_eq!(kept.len(), recorded.len(), "every frame, thirty a second");
        for (k, r) in kept.iter().zip(&recorded) {
            assert_eq!((k.host_ns, k.end_ns, k.key, &k.data), (r.host_ns, r.end_ns, r.key, &r.data), "the recorded bytes, unchanged");
        }
        let mut decoder = native::Decoder::new(&seg.format).unwrap();
        assert_eq!(decoder.decode(&kept[0]).unwrap().len(), 1920 * 1080 * 3);
        let screen_seg = db.query_row("SELECT id,session,geometry,format,start_ns,end_ns,wall_ns,fps,tier,closed FROM video_segments WHERE id=?1", [screen], row).unwrap();
        assert_eq!((screen_seg.format.width, screen_seg.fps), (256, 1), "the screen keeps its size at one frame a second");
    }
    #[test]
    fn the_camera_is_never_re_encoded_and_the_screen_drops_to_one_frame_a_second() {
        let seg = |display, w, h, fps| Segment {
            id: 1,
            session: 1,
            geometry: Geometry { display, x: 0., y: 0., width: w, height: h },
            format: Format { width: w, height: h, hvcc: vec![], parameters: vec![] },
            start_ns: 0,
            end_ns: 1,
            wall_ns: 0,
            fps,
            tier: "hot".into(),
            closed: true,
        };
        assert_eq!(Kept::of(&seg(CAMERA_DISPLAY, 1920, 1080, 30)), None);
        assert_eq!(Kept::of(&seg(CAMERA_DISPLAY, 640, 480, 5)), None);
        assert_eq!(Kept::of(&seg(1, 3456, 2234, 5)), Some(Kept { width: 3456, height: 2234, fps: 1, quality: 0.5 }));
    }
    #[test]
    fn area_scaling_keeps_flat_colour_and_averages_detail() {
        let flat = vec![200u8; 6 * 4 * 3];
        assert_eq!(scale_rgb(&flat, 6, 4, 4, 2), vec![200u8; 4 * 2 * 3]);
        // A one-pixel checkerboard averages to grey.
        let checker: Vec<u8> = (0..6 * 6).flat_map(|p| { let v = if (p % 6 + p / 6) % 2 == 0 { 255 } else { 0 }; [v, v, v] }).collect();
        let out = scale_rgb(&checker, 6, 6, 3, 3);
        assert!(out.iter().all(|v| (120..=135).contains(v)), "{out:?}");
        assert_eq!(scale_rgb(&flat, 6, 4, 6, 4), flat, "same size is a copy");
    }
    fn tier_of(root: &Path, id: i64) -> String {
        store::open(root).unwrap().query_row("SELECT tier FROM video_segments WHERE id=?1", [id], |r| r.get(0)).unwrap()
    }
    /// Disk audit 12 Nov: from 2 Nov 15:51 four closed, empty epochs (an epoch whose first row met a busy archive) were
    /// the four oldest hot rows; tiering took the oldest four, skipped each without retiring it, and tiered nothing
    /// for ten days while hot.sqlite grew to 90 GB. Five empty epochs ahead of one real one: the real one is tiered,
    /// the empty ones retired, and the hot pack gives its pages back.
    #[cfg(target_os = "macos")]
    #[test]
    fn empty_epochs_never_block_tiering_and_the_hot_pack_shrinks() {
        let root = tempfile::tempdir().unwrap();
        let writer = Writer::open(&root.path().join("session-empty")).unwrap();
        let geometry = Geometry { display: 1, x: 0., y: 0., width: 256, height: 128 };
        let format = Format { width: 256, height: 128, hvcc: vec![], parameters: vec![] };
        let empty: Vec<i64> = (0..5)
            .map(|i| {
                let id = writer.begin(&geometry, &format, 1_000_000_000 + i * 10_000_000, 0, 5).unwrap();
                writer.close(id).unwrap();
                id
            })
            .collect();
        let real = noise_epoch(&writer, 2_000_000_000, 15, 7);
        // Its batched samples committed (into its epoch's file) before the files are measured.
        assert!(writer.queue.settle(std::time::Duration::from_secs(10)));
        let (before, files) = crate::video_file::usage(root.path());
        assert!(before > 0 && files == 1, "the empty epochs leave no file: {files} files, {before} bytes");
        // A nearly full disk: tiering gives the pages back (otherwise they stay for reuse, bug note 2026-12-08T00-06-09).
        store::set_reclaim_below_for_tests(Some(u64::MAX));
        // The old selection, unchanged: the oldest four hot epochs are all empty.
        let oldest: Vec<i64> = store::open(root.path()).unwrap()
            .prepare("SELECT id FROM video_segments WHERE tier='hot' AND closed=1 ORDER BY wall_ns LIMIT 4").unwrap()
            .query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        assert!(oldest.iter().all(|id| empty.contains(id)), "fixture: empty epochs come first");
        let t = tier_while(root.path(), DAY_NS + 20_000_000_000, PASS_EPOCHS, &mut || true).unwrap();
        store::set_reclaim_below_for_tests(None);
        assert_eq!((t.tiered, t.retired, t.errors.len()), (1, 5, 0), "{t:?}");
        assert_eq!(tier_of(root.path(), real), "archive");
        for id in &empty {
            assert_eq!(tier_of(root.path(), *id), "archive");
        }
        // The real epoch's file goes once its samples are cold.
        assert_eq!(crate::video_file::of_epoch(root.path(), real), None, "the tiered epoch's file is removed");
        let (after, _) = crate::video_file::usage(root.path());
        assert!(after < before, "hot video files {before} -> {after} bytes");
        let cold = at(&root.path().join("session-empty"), 1, 2_100_000_000).unwrap().unwrap();
        assert_eq!((cold.0.tier.as_str(), cold.0.fps), ("archive", 1));
        // Nothing left: a second call does nothing and retires nothing.
        let again = tier_while(root.path(), DAY_NS + 20_000_000_000, PASS_EPOCHS, &mut || true).unwrap();
        assert_eq!((again.tiered, again.retired), (0, 0));
    }
    /// Review, 13 Nov: while a reader held the archive, every epoch of the backlog was decoded, re-encoded and written
    /// cold only to be refused at its swap. A reader held through the whole wait stops the pass before any work; it
    /// writes nothing and tiers after the reader.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_held_archive_stops_the_pass_before_any_work() {
        let root = tempfile::tempdir().unwrap();
        let writer = Writer::open(&root.path().join("session-held")).unwrap();
        let ids: Vec<i64> = (0..3).map(|i| noise_epoch(&writer, 1_000_000_000 + i * 2_000_000_000, 2, i as u32 + 1)).collect();
        let now = DAY_NS + 100_000_000_000;
        let reader = compact::reader_lock(root.path()).unwrap();
        let t = tier_waiting(root.path(), now, PASS_EPOCHS, std::time::Duration::from_millis(200), &mut || true).unwrap();
        assert_eq!((t.tiered, t.errors.len()), (0, 0), "{t:?}");
        let month = store::month(1);
        assert!(!store::pack_path(root.path(), &month).unwrap().exists(), "nothing was encoded into the month pack");
        drop(reader);
        let t = tier_while(root.path(), now, PASS_EPOCHS, &mut || true).unwrap();
        assert_eq!(t.tiered, ids.len(), "{t:?}");
    }
    /// 13 Nov: the search indexer held the archive's reader lock almost without a break (it let go for under a third
    /// of a second between groups), and a pass gave up at its first refused probe, so from 10:22 to 20:03 no epoch
    /// was tiered while the backlog grew to 229. A reader met at an epoch's start and again at its swap now only
    /// delays the pass.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_reader_that_comes_and_goes_delays_tiering_but_never_stops_it() {
        let root = tempfile::tempdir().unwrap();
        let writer = Writer::open(&root.path().join("session-busy")).unwrap();
        let ids: Vec<i64> = (0..3).map(|i| noise_epoch(&writer, 1_000_000_000 + i * 2_000_000_000, 2, i as u32 + 1)).collect();
        let hold = |lock: compact::ReaderLock| {
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(300));
                drop(lock);
            })
        };
        // Held when the pass starts.
        let first = hold(compact::reader_lock(root.path()).unwrap());
        // Taken again between the cold write and the swap.
        let (r, month) = (root.path().to_path_buf(), store::month(1));
        let mut second = None;
        let mut more = || {
            if second.is_none() && store::pack_path(&r, &month).unwrap().exists() {
                second = Some(hold(compact::reader_lock(&r).unwrap()));
            }
            true
        };
        let refused = SWAPS_REFUSED.load(std::sync::atomic::Ordering::Relaxed);
        let t = tier_while(root.path(), DAY_NS + 100_000_000_000, PASS_EPOCHS, &mut more).unwrap();
        assert_eq!((t.tiered, t.errors.len()), (ids.len(), 0), "{t:?}");
        assert!(second.is_some(), "a reader came back before the swap");
        assert!(SWAPS_REFUSED.load(std::sync::atomic::Ordering::Relaxed) > refused, "the swap met the reader and was sent again");
        first.join().unwrap();
        second.unwrap().join().unwrap();
        for id in ids {
            assert_eq!(tier_of(root.path(), id), "archive");
        }
    }
    /// Review of the night pass (13 Nov), non-blocker 5: an epoch that keeps failing is parked after `PARK_AFTER`
    /// failures, reported once with its reason, and never decoded again; its hot footage stays.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_epoch_that_keeps_failing_is_parked_and_reported_once() {
        let root = tempfile::tempdir().unwrap();
        let writer = Writer::open(&root.path().join("session-park")).unwrap();
        let bad = noise_epoch(&writer, 1_000_000_000, 2, 1);
        {
            let db = store::open(root.path()).unwrap();
            let sha: String = db.query_row("SELECT sha256 FROM video_samples WHERE segment=?1 ORDER BY host_ns LIMIT 1", [bad], |r| r.get(0)).unwrap();
            lose(root.path(), &sha);
        }
        let now = DAY_NS + 200_000_000_000;
        let key_root = root.path().canonicalize().unwrap();
        let mut lines = vec![];
        for _ in 0..PARK_AFTER + 2 {
            // `FAILED_RETRY` has passed.
            failed().lock().unwrap().retain(|(r, _), _| *r != key_root);
            lines.extend(tier_while(root.path(), now, PASS_EPOCHS, &mut || true).unwrap().errors);
        }
        assert_eq!(lines.len(), PARK_AFTER as usize, "{lines:?}");
        assert!(lines.last().unwrap().contains("parked") && lines.last().unwrap().contains("missing"), "{lines:?}");
        assert!(!lines[0].contains("parked"));
        assert_eq!(tier_of(root.path(), bad), "hot", "a parked epoch keeps its hot footage");
        let db = store::open(root.path()).unwrap();
        let (n, reason): (i64, String) = db.query_row("SELECT failures,reason FROM video_tier_failures WHERE segment=?1", [bad], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(n, PARK_AFTER);
        assert!(reason.contains("missing"), "{reason}");
    }
    /// Review of the night pass (13 Nov), non-blocker 6: a swap refused after the cold blobs were written queues them
    /// for collection, and collection removes only those nothing references.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_refused_swap_queues_its_cold_blobs_for_collection() {
        let root = tempfile::tempdir().unwrap();
        let writer = Writer::open(&root.path().join("session-refused")).unwrap();
        let id = noise_epoch(&writer, 1_000_000_000, 2, 1);
        let queue = crate::live::Queue::shared(root.path()).unwrap();
        let db = store::open(root.path()).unwrap();
        // A reader takes the archive between the cold write and the swap: the swap's exclusive lock is refused.
        let mut reader = None;
        let mut asked = 0;
        let r = root.path().to_path_buf();
        let month = store::month(1);
        let mut more = || {
            asked += 1;
            if reader.is_none() && store::pack_path(&r, &month).unwrap().exists() {
                reader = Some(compact::reader_lock(&r).unwrap());
            }
            true
        };
        assert!(matches!(tier_epoch(root.path(), &db, &queue, id, std::time::Duration::from_millis(200), &mut more).unwrap(), Epoch::Held(_)));
        assert!(asked > 0);
        drop(reader);
        assert_eq!(tier_of(root.path(), id), "hot");
        let queued: i64 = db.query_row("SELECT count(*) FROM gc_blobs WHERE pack=?1", [&month], |r| r.get(0)).unwrap();
        assert!(queued > 0, "the unreferenced cold blobs are queued");
        compact::collect_all(&queue, root.path(), &mut || true).unwrap();
        let left: i64 = rusqlite::Connection::open(store::pack_path(root.path(), &month).unwrap()).unwrap()
            .query_row("SELECT count(*) FROM blobs", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0, "collected");
        // The epoch still tiers on the next pass.
        let t = tier_while(root.path(), DAY_NS + 100_000_000_000, PASS_EPOCHS, &mut || true).unwrap();
        assert_eq!(t.tiered, 1, "{t:?}");
    }
    /// An epoch that cannot be tiered (here a hot blob gone) is reported and passed over; later epochs still tier,
    /// and it is not tried again within `FAILED_RETRY`.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_failing_epoch_is_reported_and_passed_over() {
        let root = tempfile::tempdir().unwrap();
        let writer = Writer::open(&root.path().join("session-bad")).unwrap();
        let bad: Vec<i64> = (0..PASS_EPOCHS as u64 + 1).map(|i| noise_epoch(&writer, 1_000_000_000 + i * 2_000_000_000, 2, i as u32 + 1)).collect();
        let good = noise_epoch(&writer, 100_000_000_000, 3, 99);
        {
            let db = store::open(root.path()).unwrap();
            for id in &bad {
                let sha: String = db.query_row("SELECT sha256 FROM video_samples WHERE segment=?1 ORDER BY host_ns LIMIT 1", [id], |r| r.get(0)).unwrap();
                lose(root.path(), &sha);
            }
        }
        let now = DAY_NS + 200_000_000_000;
        let t = tier_while(root.path(), now, PASS_EPOCHS, &mut || true).unwrap();
        assert_eq!(t.tiered, 1, "{t:?}");
        assert_eq!(t.errors.len(), bad.len(), "{:?}", t.errors);
        assert!(t.errors[0].contains("missing"), "{}", t.errors[0]);
        assert_eq!(tier_of(root.path(), good), "archive");
        assert!(bad.iter().all(|id| tier_of(root.path(), *id) == "hot"), "a failed epoch keeps its hot rows");
        let again = tier_while(root.path(), now, PASS_EPOCHS, &mut || true).unwrap();
        assert_eq!((again.tiered, again.errors.len()), (0, 0), "failed epochs wait for their retry");
    }

    /// Bug note 2026-12-08T05-11-32: the streaming decoder held one sample at a time but bounded the bytes streamed
    /// since the epoch's first sample, so a busy 60 s epoch (162 MB) failed for ever from its 243rd frame. The bound is
    /// per sample: an epoch streaming many times the bound decodes its last frame; one sample over the bound fails.
    #[cfg(target_os = "macos")]
    #[test]
    fn frames_bound_each_sample_not_the_bytes_streamed_through_an_epoch() {
        let root = tempfile::tempdir().unwrap();
        let writer = Writer::open(&root.path().join("session-video")).unwrap();
        let geometry = Geometry { display: 1, x: 0., y: 0., width: 64, height: 32 };
        const S: u64 = 200_000_000;
        let mut encoder = native::Encoder::new(64, 32, 5, 0.8).unwrap();
        let start = 1_000_000_000;
        let (mut id, mut sizes) = (0, vec![]);
        for i in 0..24u64 {
            let rgb: Vec<u8> = (0..64 * 32u64).flat_map(|p| [((p * 31 + i * 57) % 251) as u8, ((p * 17 + i * 13) % 241) as u8, ((p * i) % 239) as u8]).collect();
            let (format, sample) = encoder.encode(&rgb, start + i * S, start + (i + 1) * S).unwrap();
            if i == 0 { id = writer.begin(&geometry, &format, start, 1, 5).unwrap(); }
            sizes.push(sample.data.len());
            writer.append(id, &sample).unwrap();
        }
        let session = segments(root.path(), 1).map(|s| s[0].session).unwrap_or(1);
        let (largest, total) = (*sizes.iter().max().unwrap(), sizes.iter().sum::<usize>());
        assert!(total > 4 * largest, "the epoch streams several bounds' worth of bytes");
        TEST_SAMPLE_BOUND.with(|b| b.set(Some(largest)));
        let last = start + 23 * S + S / 2;
        let mut frames = Frames::default();
        frames.rgb(root.path(), session, id, last, &mut || true).expect("an epoch streaming more than the bound decodes");
        assert_eq!(frames.decoded, 24);
        TEST_SAMPLE_BOUND.with(|b| b.set(Some(largest - 1)));
        let err = Frames::default().rgb(root.path(), session, id, last, &mut || true).unwrap_err();
        assert!(format!("{err:#}").contains("exceeds decode memory bound"), "{err:#}");
        TEST_SAMPLE_BOUND.with(|b| b.set(None));
    }
    /// Representative frames asked in time order decode their epoch forward once, with the pixels of a fresh decode
    /// per frame; a frame earlier than the decoder, another epoch, or a re-encoded epoch starts a new decoder.
    #[cfg(target_os = "macos")]
    #[test]
    fn frames_decode_an_epoch_forward_once_with_fresh_decode_pixels() {
        let root = tempfile::tempdir().unwrap();
        let writer = Writer::open(&root.path().join("session-video")).unwrap();
        let geometry = Geometry { display: 1, x: 0., y: 0., width: 64, height: 32 };
        const S: u64 = 200_000_000;
        let mut epochs = vec![];
        for epoch in 0..2u64 {
            let mut encoder = native::Encoder::new(64, 32, 5, 0.8).unwrap();
            let start = 1_000_000_000 + epoch * 100 * S;
            let mut id = 0;
            for i in 0..12u64 {
                let rgb: Vec<u8> = (0..64 * 32u64).flat_map(|p| [(i * 20 + epoch * 7) as u8, (p % 64 * 4) as u8, (p / 64 * 8) as u8]).collect();
                let (format, sample) = encoder.encode(&rgb, start + i * S, start + (i + 1) * S).unwrap();
                if i == 0 { id = writer.begin(&geometry, &format, start, 1, 5).unwrap(); }
                writer.append(id, &sample).unwrap();
            }
            epochs.push((id, start));
        }
        let session = segments(root.path(), 1).map(|s| s[0].session).unwrap_or(1);
        let out = tempfile::tempdir().unwrap();
        let fresh = |id: i64, host: u64| {
            let path = out.path().join(format!("fresh-{id}-{host}.png"));
            representative_png(root.path(), session, id, host, &path, &mut || true).unwrap();
            image::open(path).unwrap().to_rgb8()
        };
        let mut frames = Frames::default();
        let got = |frames: &mut Frames, id: i64, host: u64| {
            let path = out.path().join(format!("shared-{id}-{host}.png"));
            frames.png(root.path(), session, id, host, &path, &mut || true).unwrap();
            image::open(path).unwrap().to_rgb8()
        };
        let (a, start) = epochs[0];
        // Frames 3, 3 again, 7 and 11 of one epoch: 12 samples decoded, not 4 + 4 + 8 + 12.
        for (n, decoded) in [(3, 4), (3, 4), (7, 8), (11, 12)] {
            let host = start + n * S + S / 2;
            assert_eq!(got(&mut frames, a, host), fresh(a, host), "frame {n}");
            assert_eq!(frames.decoded, decoded, "frame {n}");
        }
        // Behind the decoder: a new decoder from the epoch's start.
        assert_eq!(got(&mut frames, a, start + 2 * S), fresh(a, start + 2 * S));
        assert_eq!(frames.decoded, 15);
        // Another epoch: its own decoder.
        let (b, start_b) = epochs[1];
        assert_eq!(got(&mut frames, b, start_b + 5 * S), fresh(b, start_b + 5 * S));
        assert_eq!(frames.decoded, 21);
        // A re-encoded epoch holds other samples: the decoder is not resumed over them.
        let db = store::open(root.path()).unwrap();
        db.execute("UPDATE video_samples SET sha256='0'||substr(sha256,2) WHERE segment=?1 AND host_ns=?2", params![b, (start_b + 2 * S) as i64]).unwrap();
        let resumed = frames.png(root.path(), session, b, start_b + 8 * S, &out.path().join("changed.png"), &mut || true);
        let error = format!("{:#}", resumed.unwrap_err());
        assert!(error.contains("missing") || error.contains("checksum"), "the changed sample is read again, not skipped: {error}");
    }
    /// A tiering pass that read an epoch before a forget cut it (`forget.rs`) swaps nothing in: its cold samples, made
    /// from frames the forget removed, would bring them back. The epoch keeps only the hot frames before the range.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_tier_swap_of_an_epoch_a_forget_cut_since_it_was_read_writes_nothing() {
        const S: u64 = 1_000_000_000;
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let writer = Writer::open(&root.join("session-tier-forget")).unwrap();
        let geometry = Geometry { display: 1, x: 0., y: 0., width: 8, height: 8 };
        let format = Format { width: 8, height: 8, hvcc: vec![], parameters: vec![] };
        let wall = crate::wall_ns() - 600 * S;
        let id = writer.begin(&geometry, &format, 0, wall, 5).unwrap();
        for i in 0..10u64 {
            writer.append(id, &Sample { host_ns: i * S, end_ns: (i + 1) * S, key: true, data: vec![i as u8 + 1; 16] }).unwrap();
        }
        writer.close(id).unwrap();
        let queue = crate::live::Queue::shared(root).unwrap();
        // The pass read the epoch (its span) and wrote its cold blob to the month pack.
        let span: (u64, u64) = store::open(root).unwrap().query_row("SELECT start_ns,end_ns FROM video_segments WHERE id=?1", [id], |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64))).unwrap();
        assert_eq!(span, (0, 10 * S));
        let cold = vec![Sample { host_ns: 0, end_ns: 10 * S, key: true, data: b"cold stand-in".to_vec() }];
        let pack = store::month(wall);
        store::put(root, &pack, &[(key(&hash(&cold[0].data)), cold[0].data.as_slice())]).unwrap();
        // Meanwhile a forget takes 5-10 s.
        let request = crate::forget::Request::new(wall + 5 * S, wall + 10 * S, &[], "test").unwrap();
        let report = crate::forget::run(root, &request, false).unwrap();
        assert_eq!(report.rows("video_samples"), 5);
        let shas: std::sync::Arc<Vec<String>> = std::sync::Arc::new(cold.iter().map(|s| hash(&s.data)).collect());
        let (r, p, c, s) = (root.to_path_buf(), pack.clone(), std::sync::Arc::new(cold), shas);
        let swapped = queue.background(move |tx| swap(tx, &r, id, span, &p, "{}", &c, &s, 1)).unwrap();
        assert_eq!(swapped, Some(false), "the epoch changed since it was read");
        let rows: Vec<(i64, String)> = store::open(root).unwrap()
            .prepare("SELECT host_ns,pack FROM video_samples WHERE segment=?1 ORDER BY host_ns").unwrap()
            .query_map([id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
            .collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(rows.iter().map(|r| r.0).collect::<Vec<_>>(), (0..5).map(|i| (i * S) as i64).collect::<Vec<_>>(), "only the hot frames before the range");
        assert!(rows.iter().all(|r| r.1.starts_with(&format!("hvs:{id}-"))), "{rows:?}");
        assert_eq!(tier_of(root, id), "hot");
    }

    // ---- Capture to the index (campaign 15 Dec, "Mac capture to database"): the batched writer's rows by count and
    // by content. Each runs one batch in its own transaction on its own store, so its counts are its own
    // (`tx_counts`), whatever other tests write meanwhile. ----
    const MS: u64 = 1_000_000;
    /// One frame of epoch `segment` as the batch holds it: `[host_ms, end_ms)`, a keyframe or not, of `session`.
    fn frame_item(writer: &Writer, segment: i64, session: i64, (host_ms, end_ms): (u64, u64), keyframe: bool) -> (Owner, BatchItem) {
        let data = std::sync::Arc::new(vec![(host_ms / 100) as u8, 7, 7, 7]);
        let sha = hash(&data);
        (segment, BatchItem::Append(AppendItem {
            segment, session, host_ns: host_ms * MS, end_ns: end_ms * MS, keyframe, job_blob: key(&sha), sha, job_data: data,
            at: Default::default(), generation: forget_generation(&writer.root), observation: None,
        }))
    }
    /// Runs `items` as the writer runs one hand-over: one transaction, each item alone on failure.
    fn run_one_batch(root: &Path, items: &mut [(Owner, BatchItem)]) -> Vec<(Owner, String)> {
        let mut db = store::open(root).unwrap();
        let tx = db.transaction().unwrap();
        let mut errors = vec![];
        run_batch_items(&tx, root, items, &mut errors).unwrap();
        tx.commit().unwrap();
        errors
    }
    /// The epoch's samples `[host, end)` in ms, and its end in ms, as committed.
    fn committed(root: &Path, segment: i64) -> (Vec<(u64, u64)>, u64) {
        let db = store::open(root).unwrap();
        let rows: Vec<(u64, u64)> = db.prepare("SELECT host_ns,end_ns FROM video_samples WHERE segment=?1 ORDER BY host_ns").unwrap()
            .query_map([segment], |r| Ok((r.get::<_, i64>(0)? as u64 / MS, r.get::<_, i64>(1)? as u64 / MS))).unwrap()
            .collect::<rusqlite::Result<_>>().unwrap();
        let end: i64 = db.query_row("SELECT end_ns FROM video_segments WHERE id=?1", [segment], |r| r.get(0)).unwrap();
        (rows, end as u64 / MS)
    }
    /// Five 5 fps frames whose coverage overlaps the next by 100 ms, then an idle extension, in one batch: every frame
    /// kept, each ending where the next begins, the last reaching the extension. Counted: five inserts, no update of a
    /// frame for its successor (pre-clipped in the batch), one update for the extension, one segment end for the
    /// whole batch. A change that writes per frame again shows here.
    #[test]
    fn a_batch_of_frames_writes_each_row_once_and_keeps_every_frame() {
        let root = tempfile::tempdir().unwrap();
        let (writer, id) = fixture(root.path());
        let session = writer.session;
        let mut items: Vec<(Owner, BatchItem)> = (0..5u64).map(|i| frame_item(&writer, id, session, (1000 + i * 200, 1300 + i * 200), i == 0)).collect();
        items.push((id, BatchItem::Extend(ExtendItem { segment: id, session, max_end_ns: 2500 * MS, observations: vec![] })));
        let before = tx_counts(root.path());
        assert!(run_one_batch(root.path(), &mut items).is_empty());
        let counts = tx_counts(root.path()).delta(before);
        assert_eq!(committed(root.path(), id), (vec![(1000, 1200), (1200, 1400), (1400, 1600), (1600, 1800), (1800, 2500)], 2500));
        assert_eq!((counts.sample_inserts, counts.sample_updates, counts.segment_end_updates, counts.extend_db_ops), (5, 1, 1, 1), "{counts:?}");
    }
    /// One frame of a batch fails alone (its epoch's session is not this writer's: "closed or regressed"). The frames
    /// before it stay exactly as committed, never cut short to the failed frame's start nor left without their epoch's
    /// end; a frame after it is kept too. Before this fix (15 Dec) a failure dropped the epoch's pending end, so an epoch
    /// whose last kept frame was followed by a failed one kept the end it had before the batch (here its start, 1000 ms,
    /// not 1400).
    #[test]
    fn a_frame_that_fails_alone_loses_nothing_of_the_frames_around_it() {
        // (case, the failed frame, a good frame after it, the samples kept, the epoch's end, inserts, sample updates,
        // segment end updates)
        type Case = (&'static str, (u64, u64), Option<(u64, u64)>, Vec<(u64, u64)>, u64, (u64, u64, u64));
        let cases: [Case; 3] = [
            ("after a pause", (1600, 1800), None, vec![(1000, 1200), (1200, 1400)], 1400, (2, 0, 1)),
            ("overlapping its predecessor", (1400, 1700), None, vec![(1000, 1200), (1200, 1500)], 1500, (2, 1, 2)),
            ("then a good frame", (1400, 1700), Some((1600, 1900)), vec![(1000, 1200), (1200, 1500), (1600, 1900)], 1900, (3, 1, 2)),
        ];
        for (case, failed, next, want, end, (inserts, updates, ends)) in cases {
            let root = tempfile::tempdir().unwrap();
            let (writer, id) = fixture(root.path());
            let session = writer.session;
            let b_end = if case == "after a pause" { 1400 } else { 1500 };
            let mut items = vec![
                frame_item(&writer, id, session, (1000, 1300), true),
                frame_item(&writer, id, session, (1200, b_end), false),
                frame_item(&writer, id, session + 1000, failed, false),
            ];
            items.extend(next.map(|n| frame_item(&writer, id, session, n, false)));
            let before = tx_counts(root.path());
            let errors = run_one_batch(root.path(), &mut items);
            let counts = tx_counts(root.path()).delta(before);
            assert_eq!(errors.len(), 1, "{case}: {errors:?}");
            assert!(errors[0].0 == id && errors[0].1.contains("closed or sample regressed"), "{case}: {errors:?}");
            assert_eq!(committed(root.path(), id), (want, end), "{case}");
            assert_eq!((counts.sample_inserts, counts.sample_updates, counts.segment_end_updates), (inserts, updates, ends), "{case}: {counts:?}");
        }
    }
    /// Idle callbacks for one epoch while its batch waits become one extension, whatever the batch holds besides; a
    /// trailing index that no longer names that extension starts a new one and never drops the callback's coverage.
    #[test]
    fn idle_extensions_coalesce_and_none_is_dropped() {
        let root = tempfile::tempdir().unwrap();
        let (writer, id) = fixture(root.path());
        writer.append(id, &Sample { host_ns: 1000 * MS, end_ns: 1300 * MS, key: true, data: vec![1, 2, 3] }).unwrap();
        for i in 1..=4u64 {
            writer.extend_screen_at(id, (1300 + i * 100) * MS, None, Some((1000 + i * 100) * MS)).unwrap();
        }
        let b = batching(&writer.canonical_root);
        let extensions = |b: &Batching| b.batch.lock().unwrap().jobs.iter().filter(|(o, j)| *o == id && matches!(j, BatchItem::Extend(_))).count();
        // At most one per batch (a hand-over the second's batch or the flusher made meanwhile may have taken some).
        assert!(extensions(&b) <= 1);
        b.batch.lock().unwrap().trailing_extend.insert(id, usize::MAX);
        writer.extend_screen_at(id, 1900 * MS, None, Some(1600 * MS)).unwrap();
        flush_pending(root.path());
        assert!(crate::live::Queue::shared(root.path()).unwrap().settle(std::time::Duration::from_secs(10)));
        assert_eq!(committed(root.path(), id), (vec![(1000, 1900)], 1900), "the last callback's coverage is kept");
    }

    // ---- Capture correctness after the 4:2:0 transcode and the kept index connection (15 Dec) ----
    /// The tiering transcode's 4:2:0 hand-off failing (no such output on this hardware, or refused midway) never costs
    /// the epoch: it is transcoded again whole on the 32BGRA path that worked before, with the same cold frames as a
    /// clean pass and none twice. A refusal is not a failure: during the 4:2:0 pass it stops without a second pass,
    /// during the second pass it stops that one.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_failing_420_transcode_is_redone_whole_on_the_bgra_path_and_a_refusal_still_stops_it() {
        let root = tempfile::tempdir().unwrap();
        let session = root.path().join("session-420-fallback");
        let writer = Writer::open(&session).unwrap();
        let mut encoder = native::Encoder::new(64, 32, 5, 0.8).unwrap();
        let mut id = None;
        for i in 0..10u64 {
            let rgb: Vec<u8> = (0..64 * 32u64).flat_map(|p| [((p * 7 + i * 29) % 251) as u8, ((p * 3 + i * 11) % 241) as u8, 120]).collect();
            let (format, sample) = encoder.encode(&rgb, 1_000_000_000 + i * 200_000_000, 1_200_000_000 + i * 200_000_000).unwrap();
            let id = *id.get_or_insert_with(|| writer.begin(&Geometry { display: 1, x: 0., y: 0., width: 64, height: 32 }, &format, sample.host_ns, 1, 5).unwrap());
            writer.append(id, &sample).unwrap();
        }
        let id = id.unwrap();
        writer.close(id).unwrap();
        let (seg, old) = at(&session, 1, 2_800_000_000).unwrap().unwrap();
        assert_eq!(old.len(), 10);
        let kept = Kept::of(&seg).unwrap();
        assert_eq!((kept.width, kept.height), (64, 32), "a screen epoch keeps its size: the 4:2:0 path is taken");
        // (fault, refuse after this many asks) -> (result, asks, second passes)
        let run = |fault: Option<usize>, refuse_after: Option<usize>| {
            TEST_FAIL_420_AT.with(|f| f.set(fault));
            TEST_420_FALLBACKS.with(|n| n.set(0));
            let mut asked = 0usize;
            let out = reencode(&seg, &old, kept, &mut || {
                asked += 1;
                refuse_after.is_none_or(|n| asked <= n)
            });
            TEST_FAIL_420_AT.with(|f| f.set(None));
            (out.unwrap(), asked, TEST_420_FALLBACKS.with(|n| n.get()))
        };
        let frames = |cold: &[Sample]| cold.iter().map(|s| (s.host_ns, s.end_ns, s.key)).collect::<Vec<_>>();
        let (clean, _, second) = run(None, None);
        let (clean, clean_format) = clean.expect("a clean pass");
        assert_eq!(second, 0, "a clean 4:2:0 pass is the only pass");
        assert_eq!(clean.len(), 2, "one second of frames at 1 fps over 1.0-3.0 s");
        // At the decoder, at the first frame, and midway (the 6th decoder call: the 2.0 s frame, after the 1.0 s frame
        // was already encoded and four frames advanced).
        for fault in [0, 1, 6] {
            let (out, _, second) = run(Some(fault), None);
            let (cold, format) = out.unwrap_or_else(|| panic!("fault {fault}: transcoded"));
            assert_eq!(second, 1, "fault {fault}: one second pass");
            assert_eq!(frames(&cold), frames(&clean), "fault {fault}: the clean pass's frames, none twice");
            assert_eq!((format.width, format.height), (clean_format.width, clean_format.height), "fault {fault}");
            let mut check = native::Decoder::new(&format).unwrap();
            for s in &cold {
                assert_eq!(check.decode(s).unwrap().len(), 64 * 32 * 3, "fault {fault}: decodable");
            }
        }
        // Refused at the 4th ask, before the fault at the 6th frame: stopped, no second pass.
        let (out, asked, second) = run(Some(6), Some(3));
        assert!(out.is_none() && asked == 4 && second == 0, "{asked} {second}");
        // The fault at the 6th frame, then refused at the second pass's second ask: the second pass stops too.
        let (out, asked, second) = run(Some(6), Some(7));
        assert!(out.is_none() && asked == 8 && second == 1, "{asked} {second}");
        // Through tiering: the epoch tiers once, with the clean pass's cold rows.
        TEST_FAIL_420_AT.with(|f| f.set(Some(6)));
        let t = tier_while(root.path(), DAY_NS + 5_000_000_000, PASS_EPOCHS, &mut || true).unwrap();
        TEST_FAIL_420_AT.with(|f| f.set(None));
        assert_eq!((t.tiered, t.errors.len()), (1, 0), "{t:?}");
        assert_eq!(tier_of(root.path(), id), "archive");
        let cold = samples(root.path(), id, u64::MAX >> 1).unwrap();
        assert_eq!(frames(&cold), frames(&clean));
    }
    /// One closed 8x8 PNG epoch of four one-second frames (grey 40, 90, 140, 190) in archive `root`, recorded 10 min
    /// ago: (session, epoch, wall start).
    fn grey_epoch(root: &Path) -> (i64, i64, u64) {
        const S: u64 = 1_000_000_000;
        let png = |v: u8| {
            let mut c = std::io::Cursor::new(vec![]);
            image::RgbImage::from_pixel(8, 8, image::Rgb([v; 3])).write_to(&mut c, image::ImageFormat::Png).unwrap();
            c.into_inner()
        };
        let writer = Writer::open(&root.join("session-frames-kept")).unwrap();
        let wall = crate::wall_ns() - 600 * S;
        let format = Format { width: 8, height: 8, hvcc: vec![], parameters: vec![] };
        let id = writer.begin(&Geometry { display: 1, x: 0., y: 0., width: 8, height: 8 }, &format, 0, wall, 5).unwrap();
        for i in 0..4u64 {
            writer.append(id, &Sample { host_ns: i * S, end_ns: (i + 1) * S, key: true, data: png(40 + i as u8 * 50) }).unwrap();
        }
        writer.close(id).unwrap();
        visible(root);
        let session = store::find_session(&store::read_index(root).unwrap(), "session-frames-kept").unwrap().unwrap();
        (session, id, wall)
    }
    /// The grey a `Frames` reads at `host`, or its error; and the same read by a fresh `Frames` (a new connection), which
    /// must agree: the kept connection never sees an index a fresh reader does not.
    fn kept_and_fresh(frames: &mut Frames, root: &Path, session: i64, id: i64, host: u64) -> std::result::Result<u8, String> {
        let read = |f: &mut Frames| f.rgb(root, session, id, host, &mut || true).map(|i| i.get_pixel(0, 0).0[0]).map_err(|e| format!("{e:#}"));
        let (kept, fresh) = (read(frames), read(&mut Frames::default()));
        assert_eq!(kept, fresh, "the kept connection and a fresh reader at {host}");
        kept
    }
    /// A `Frames` keeps its index connection across frames, but never reads through it once the archive's index is
    /// another one. The replacement is a valid one: the whole archive moves aside with its index's WAL and
    /// shared-memory sidecars (and the files its live writer holds open), and another archive's index takes its path.
    /// (Renaming only `heimdall.sqlite` over a live WAL index is not: SQLite opens a `-wal` it finds beside any file,
    /// so every reader, fresh or kept, read the old WAL's pages; the 15 Dec fixture failed so, not by the kept
    /// connection.) Before, a connection kept by path read the moved archive's file through its open descriptor.
    #[test]
    fn frames_never_read_a_replaced_index_through_a_kept_connection() {
        const S: u64 = 1_000_000_000;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("archive");
        let (session, id, _) = grey_epoch(&root);
        let mut frames = Frames::default();
        let at = 3 * S + S / 2;
        assert_eq!(kept_and_fresh(&mut frames, &root, session, id, at), Ok(190), "read once, the connection kept");
        std::fs::rename(&root, dir.path().join("moved-aside")).unwrap();
        crate::private_dir(&root).unwrap();
        {
            let db = rusqlite::Connection::open(root.join(store::INDEX)).unwrap();
            db.execute_batch("PRAGMA journal_mode=DELETE;
                CREATE TABLE video_segments(id INTEGER PRIMARY KEY,session INTEGER,geometry TEXT,format TEXT,start_ns INTEGER,end_ns INTEGER,wall_ns INTEGER,fps INTEGER,tier TEXT,closed INTEGER);
                CREATE TABLE video_samples(segment INTEGER,host_ns INTEGER,end_ns INTEGER,keyframe INTEGER,sha256 TEXT,pack TEXT);").unwrap();
        }
        let sidecars: Vec<_> = std::fs::read_dir(&root).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).filter(|n| n.contains("-wal") || n.contains("-shm")).collect();
        assert!(sidecars.is_empty(), "the replacement carries no sidecar of the old index: {sidecars:?}");
        let epochs: i64 = store::read_index(&root).unwrap().query_row("SELECT count(*) FROM video_segments", [], |r| r.get(0)).unwrap();
        assert_eq!(epochs, 0, "a fresh connection sees the replacement");
        let err = kept_and_fresh(&mut frames, &root, session, id, at).unwrap_err();
        assert!(err.contains("no rows"), "the replaced index has no such epoch: {err}");
    }
    /// A frame a forget took is gone for a `Frames` that read it before (never served from its decoded image or its
    /// kept connection), and the frames the forget kept still read, as a fresh reader sees them.
    #[test]
    fn frames_never_serve_a_forgotten_frame_through_a_kept_connection() {
        const S: u64 = 1_000_000_000;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("archive");
        let (session, id, wall) = grey_epoch(&root);
        let mut frames = Frames::default();
        let at = 3 * S + S / 2;
        assert_eq!(kept_and_fresh(&mut frames, &root, session, id, at), Ok(190), "read once, the connection kept");
        let request = crate::forget::Request::new(wall + 3 * S, wall + 4 * S, &[], "test").unwrap();
        crate::forget::run(&root, &request, false).unwrap();
        assert!(kept_and_fresh(&mut frames, &root, session, id, at).is_err(), "the forgotten frame is gone");
        assert_eq!(kept_and_fresh(&mut frames, &root, session, id, 2 * S + S / 2), Ok(140), "the kept frames still read");
    }
    #[test]
    fn next_flush_wait_schedules_exact_earliest_deadline_without_polling() {
        let base = std::time::Instant::now();
        let now = base + std::time::Duration::from_secs(10);
        assert_eq!(next_flush_wait(&[], now), None);
        assert_eq!(next_flush_wait(&[(None, false), (None, false)], now), None);
        let young = now - std::time::Duration::from_millis(300);
        assert_eq!(next_flush_wait(&[(Some(young), false)], now), Some(FLUSH_AGE - std::time::Duration::from_millis(300)));
        let older = now - std::time::Duration::from_millis(1_200);
        assert_eq!(
            next_flush_wait(&[(Some(young), false), (Some(older), false)], now),
            Some(FLUSH_AGE - std::time::Duration::from_millis(1_200))
        );
        let expired = now - FLUSH_AGE - std::time::Duration::from_millis(50);
        assert_eq!(next_flush_wait(&[(Some(young), false), (Some(expired), false)], now), Some(std::time::Duration::ZERO));
        assert_eq!(next_flush_wait(&[(Some(expired), true)], now), Some(FLUSH_AGE));
        assert_eq!(
            next_flush_wait(&[(Some(expired), true), (Some(young), false)], now),
            Some(FLUSH_AGE - std::time::Duration::from_millis(300))
        );
    }
    #[test]
    fn idle_extend_batches_skip_blob_preparation_and_preserve_coverage() {
        const S: u64 = 1_000_000_000;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("archive");
        let writer = Writer::open(&root.join("session-idle-skip")).unwrap();
        let format = Format { width: 8, height: 8, hvcc: vec![], parameters: vec![] };
        let id = writer
            .begin(&Geometry { display: 1, x: 0., y: 0., width: 8, height: 8 }, &format, 0, crate::wall_ns(), 5)
            .unwrap();
        let mut png = std::io::Cursor::new(vec![]);
        image::RgbImage::from_pixel(8, 8, image::Rgb([70; 3]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        writer
            .append(id, &Sample { host_ns: 0, end_ns: S / 5, key: true, data: png.into_inner() })
            .unwrap();
        visible(&root);
        let skips_before = metrics::get(&metrics::VIDEO_IDLE_PREPARE_SKIPS);
        writer.extend(id, S / 2).unwrap();
        writer.extend(id, 2 * S).unwrap();
        visible(&root);
        assert!(
            metrics::get(&metrics::VIDEO_IDLE_PREPARE_SKIPS) > skips_before,
            "idle-only batch skipped blob preparation"
        );
        let rows = samples(&root, id, u64::MAX >> 1).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].end_ns, 2 * S);
    }
}
