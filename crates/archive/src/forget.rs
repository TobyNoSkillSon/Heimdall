//! Forgetting a wall-clock range on its owner's request: the screen recording, screen states, screenshots and what
//! search derived from them, without anyone looking at it (17 Nov: "delete the last five minutes of seeing footage
//! without looking at it").
//!
//! The archive never deletes content for age; this is the one removal of content by request. It follows the store's
//! rules: catalogue rows go first, in one writer job (a background job, so live writes keep their order), and blobs
//! are only queued in `gc_blobs`, then collected under the exclusive lifetime lock and the index write lock
//! (`store::collect_secure`). A crash between the two leaves queued blobs nothing references, which the next forget or
//! the compactor's next pass collects; no catalogue row ever points at a removed blob.
//!
//! What a `screen` forget removes (docs/archive.md, "Forget a range"):
//! - every `video_samples` row whose coverage overlaps the range, and the samples of the same epoch after it that
//!   cannot decode without them (an HEVC epoch decodes from its first keyframe); an epoch with samples before the
//!   range keeps them and ends there, one with a keyframe after the range keeps that part as a new epoch, one with
//!   nothing left is removed. An open epoch is closed: its recorder starts a new one (`video::forget_generation`).
//! - the epochs' `video_screen_events` from the first removed sample on, and `timeline_screen_detector` states analysed
//!   from those frames;
//! - screen chunks overlapping the range (one that began before it ends where it begins), screen chunks whose
//!   representative frame is gone, and through them the moments' screen content: moments are projections of their
//!   member chunks (`timeline::refresh_moment`), so removing the members rebuilds them without screen content, or
//!   removes them when nothing else was in them;
//! - the embeddings of every removed or changed chunk, the vectors nothing else references, and the 8-bit vector copies
//!   (`vector_index::drop_copies`);
//! - `images` stored in the range (screenshots, look frames and any image handed to the agent then), with a tombstone
//!   in `forgotten_images`: payloads keep their image ids, and every such id resolves to "forgotten"
//!   (`records::image_bytes`), never to a missing row;
//! - Seeing's input journal in the range: pointer samples, clicks, scrolls and active-window changes (`input.rs`);
//! - Seeing's camera in the range: its footage (epochs of [`video::CAMERA_DISPLAY`], cut like the screen's), and the
//!   gaze track derived from it: gaze samples, gaps, calibration anchors and face counts (`gaze.rs`), and the guided
//!   gaze calibrations whose face measurements were taken in the range (`gaze::forget_calibrations`, a file beside the
//!   catalogue, edited after the catalogue step commits). The camera lives under Seeing, so the one `screen` forget
//!   takes it; no kind of its own to name.
//!
//! Every forget leaves one row in `forgotten_ranges`: the range, the kinds, who asked (a role, never words) and the rows
//! and bytes removed per table. Nothing of the content is read for this beyond rows, ids and blob lengths.
use crate::{store, timeline, video, wall_ns};
use anyhow::{bail, ensure, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::{Duration, Instant},
};

/// The longest range one forget takes: its catalogue step is one writer transaction (about 18,000 frames per display at
/// 5 fps over an hour, deleted in well under a second, measured on nothing yet: tonight's run times it).
pub const MAX_RANGE_NS: u64 = 2 * 3_600_000_000_000;
/// The error code an image reference answers once its image was forgotten.
pub const IMAGE_FORGOTTEN: &str = "IMAGE_FORGOTTEN";
/// How long a forget waits for the archive's readers to let go before it leaves blobs queued for the compactor.
pub const COLLECT_WAIT: Duration = Duration::from_secs(60);
/// A screen state is at most this long (`timeline::SCREEN_MAX_NS`), plus slack: how far before the range one may begin.
const CHUNK_REACH_NS: u64 = timeline::SCREEN_MAX_NS + 1_000_000_000;

pub(crate) fn schema() -> &'static str {
    "
CREATE TABLE IF NOT EXISTS forgotten_ranges(id INTEGER PRIMARY KEY, start_wall_ns INTEGER NOT NULL, end_wall_ns INTEGER NOT NULL, kinds TEXT NOT NULL, asked_by TEXT NOT NULL, asked_wall_ns INTEGER NOT NULL, done_wall_ns INTEGER, counts TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS forgotten_images(id TEXT PRIMARY KEY, range_id INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS image_first_stored(id TEXT PRIMARY KEY, wall_ns INTEGER NOT NULL) WITHOUT ROWID;
"
}

/// True when `id` names an image a forget removed (and nothing stored it again since).
pub(crate) fn image_forgotten(db: &Connection, id: &str) -> bool {
    db.query_row("SELECT EXISTS(SELECT 1 FROM main.forgotten_images WHERE id=?1)", [id], |r| r.get(0)).unwrap_or(false)
}

/// What a forget takes. Only the screen today; audio and the transcript are refused, never half done.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// The screen recording, screen states, screenshots, and what search derived from them.
    Screen,
}
impl Kind {
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim() {
            "screen" => Ok(Kind::Screen),
            "audio" | "transcript" => bail!("forgetting {} is not built yet; only screen can be forgotten", s.trim()),
            other => bail!("unknown kind {other:?}; use screen"),
        }
    }
    /// A comma-separated list ("screen"); empty means screen.
    pub fn parse_list(s: &str) -> Result<Vec<Self>> {
        let mut kinds = s.split(',').filter(|k| !k.trim().is_empty()).map(Kind::parse).collect::<Result<Vec<_>>>()?;
        if kinds.is_empty() {
            kinds.push(Kind::Screen);
        }
        kinds.sort();
        kinds.dedup();
        Ok(kinds)
    }
    pub fn name(self) -> &'static str {
        match self {
            Kind::Screen => "screen",
        }
    }
}

/// One forget: a wall-clock range `[start, end)` in Unix ns, its kinds, and who asked, as a role ("agent tool",
/// "lab command"), never their words.
#[derive(Clone, Debug)]
pub struct Request {
    pub start_wall_ns: u64,
    pub end_wall_ns: u64,
    pub kinds: Vec<Kind>,
    pub asked_by: String,
}
impl Request {
    pub fn new(start_wall_ns: u64, end_wall_ns: u64, kinds: &[Kind], asked_by: &str) -> Result<Self> {
        ensure!(end_wall_ns > start_wall_ns, "the range ends before it starts");
        ensure!(end_wall_ns - start_wall_ns <= MAX_RANGE_NS, "a range is at most two hours; forget a longer one in parts");
        let mut kinds = kinds.to_vec();
        if kinds.is_empty() {
            kinds.push(Kind::Screen);
        }
        kinds.sort();
        kinds.dedup();
        let asked_by = asked_by.trim().to_owned();
        ensure!(!asked_by.is_empty() && asked_by.chars().count() <= 64, "asked_by names who asked, as a role in a few words");
        Ok(Self { start_wall_ns, end_wall_ns, kinds, asked_by })
    }
    /// The range with its end at most `now`: nothing after now exists yet.
    fn clamped(&self, now: u64) -> Result<(u64, u64)> {
        let end = self.end_wall_ns.min(now);
        ensure!(end > self.start_wall_ns, "the range starts in the future");
        Ok((self.start_wall_ns, end))
    }
}

/// Rows, and bytes of the content they referenced (unique blobs, as stored), of one table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Count {
    pub rows: u64,
    pub bytes: u64,
}

/// What a forget removed, or what a dry run finds a forget would remove now (the same counts). Counts only: no
/// content, no ids.
///
/// Table keys: `video_samples` (frames whose coverage overlaps the range), `video_samples_after` (frames after the range
/// that cannot decode without them), `video_screen_events`, `timeline_screen_detector`, `timeline_chunks` (screen
/// states removed), `timeline_chunks_trimmed` (screen states that began before the range, ended at its start),
/// `moments` (moments rebuilt without their screen content from the range), `moments_removed` (of them, those left
/// with nothing), `chunk_embeddings`, `vectors`, `images`, `video_tier_failures`, `input_events` (Seeing's pointer,
/// click, scroll and active-window records, `input.rs`), `camera_samples` and `camera_samples_after` (the camera's
/// frames, as `video_samples` and `video_samples_after` are the screen's), `gaze_samples`, `gaze_gaps`,
/// `gaze_anchors`, `face_counts` (`gaze.rs`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Report {
    pub dry_run: bool,
    /// The `forgotten_ranges` row (a forget only).
    pub range_id: Option<i64>,
    pub start_wall_ns: u64,
    pub end_wall_ns: u64,
    pub kinds: Vec<Kind>,
    pub tables: BTreeMap<String, Count>,
    /// Epochs with frames in the range; of them removed whole, split around the range, and open ones closed.
    pub epochs_cut: u64,
    pub epochs_removed: u64,
    pub epochs_split: u64,
    pub open_epochs_closed: u64,
    /// Blobs queued for collection by this forget, and blobs removed from the packs by its collection (blobs another
    /// row still references stay).
    pub blobs_queued: u64,
    pub blobs_collected: u64,
    /// Blobs still queued store-wide after this call: 0 once everything was collected.
    pub blobs_waiting: u64,
    /// 8-bit vector copies (side files) deleted.
    pub vector_copies_dropped: u64,
    /// Packs that held removed content (reclaimed after collection).
    #[serde(skip)]
    packs: BTreeSet<String>,
}
impl Report {
    pub(crate) fn count(&mut self, table: &str, rows: u64, bytes: u64) {
        if rows > 0 || bytes > 0 {
            let c = self.tables.entry(table.to_owned()).or_default();
            c.rows += rows;
            c.bytes += bytes;
        }
    }
    pub fn rows(&self, table: &str) -> u64 {
        self.tables.get(table).map_or(0, |c| c.rows)
    }
    pub fn bytes(&self, table: &str) -> u64 {
        self.tables.get(table).map_or(0, |c| c.bytes)
    }
    /// Rows of every table together: for a dry run after a forget, 0.
    pub fn total_rows(&self) -> u64 {
        self.tables.values().map(|c| c.rows).sum()
    }
    /// One line of counts for the agent and the command line; the caller adds the range in its own time zone.
    pub fn line(&self) -> String {
        let mb = |b: u64| format!("{:.1} MB", b as f64 / 1e6);
        let mut parts = vec![format!(
            "{} recorded frames ({})",
            self.rows("video_samples") + self.rows("video_samples_after"),
            mb(self.bytes("video_samples") + self.bytes("video_samples_after"))
        )];
        if self.rows("video_samples_after") > 0 {
            parts.push(format!("{} of them just after the range, which could not play without the rest", self.rows("video_samples_after")));
        }
        parts.push(format!(
            "{} one-minute recording pieces touched ({} gone whole, {} split, {} still being recorded)",
            self.epochs_cut, self.epochs_removed, self.epochs_split, self.open_epochs_closed
        ));
        parts.push(format!("{} screen states removed and {} shortened", self.rows("timeline_chunks"), self.rows("timeline_chunks_trimmed")));
        parts.push(format!("{} moments without their screen part ({} emptied)", self.rows("moments"), self.rows("moments_removed")));
        parts.push(format!("{} screenshots ({})", self.rows("images"), mb(self.bytes("images"))));
        parts.push(format!("{} search entries and {} vectors", self.rows("chunk_embeddings"), self.rows("vectors")));
        parts.push(format!("{} pointer, click, scroll and active-window records", self.rows("input_events")));
        let camera = self.rows("camera_samples") + self.rows("camera_samples_after");
        let gaze = self.rows("gaze_samples");
        if camera > 0 || gaze > 0 || self.rows("face_counts") > 0 {
            parts.push(format!(
                "{camera} camera frames ({}), {gaze} gaze samples, {} calibration clicks and {} face counts",
                mb(self.bytes("camera_samples") + self.bytes("camera_samples_after")),
                self.rows("gaze_anchors"),
                self.rows("face_counts")
            ));
        }
        if self.rows("gaze_calibrations") > 0 {
            parts.push(format!("{} stored gaze calibrations", self.rows("gaze_calibrations")));
        }
        let what = parts.join(", ");
        if self.dry_run {
            format!("In the range now: {what}; {} blobs waiting for collection store-wide. Nothing was changed.", self.blobs_waiting)
        } else {
            format!(
                "Forgotten: {what}; {} blobs removed from disk, {} still waiting for collection.",
                self.blobs_collected, self.blobs_waiting
            )
        }
    }
}

/// What a dry run of `request` finds in the archive at `root` now, by table: the forget's own catalogue step, run in
/// the store's writer and rolled back, so its counts are exactly what a forget run now would remove. Nothing is kept:
/// no row, no journal entry, no queued blob, and no recorder is told to start a new epoch.
pub fn dry_run(root: &Path, request: &Request) -> Result<Report> {
    let (from, to) = request.clamped(wall_ns())?;
    if !store::exists(root) {
        return Ok(Report { dry_run: true, start_wall_ns: from, end_wall_ns: to, kinds: request.kinds.clone(), ..Default::default() });
    }
    crate::video::visible(root);
    let queue = crate::live::Queue::shared(root)?;
    let clear = legacy_clear(&store::read_index(root)?, root, from, to)?;
    let (r, req) = (root.to_path_buf(), request.clone());
    let mut report = background(&queue, move |db| {
        db.execute_batch("SAVEPOINT forget_dry_run")?;
        let counted = catalogue(db, &r, &req, from, to, false, &clear);
        db.execute_batch("ROLLBACK TO forget_dry_run; RELEASE forget_dry_run")?;
        let mut report = counted?;
        report.blobs_waiting = db.query_row("SELECT count(*) FROM gc_blobs", [], |r| r.get::<_, i64>(0))? as u64;
        Ok(report)
    })?;
    if request.kinds.contains(&Kind::Screen) {
        report.count("gaze_calibrations", crate::gaze::forget_calibrations(root, from, to, false)?, 0);
        let (runs, bytes) = crate::gaze::forget_training(root, from, to, false)?;
        report.count("gaze_training", runs, bytes);
    }
    report.dry_run = true;
    report.range_id = None;
    report.packs.clear();
    Ok(report)
}

/// Forgets `request` in the archive at `root`, then (with `collect`) removes its blobs from the packs and gives their
/// pages back. Safe while the app records: it runs as the store's writer's background job. Running it again finds
/// nothing left and records a row with zero counts.
pub fn run(root: &Path, request: &Request, collect: bool) -> Result<Report> {
    ensure!(store::exists(root), "no archive at {}", root.display());
    // The screen recorder's batched frames (about a second, `video::Batch`) committed first: a frame taken before the
    // forget is forgotten with the rest, never committed after it.
    crate::video::visible(root);
    let (from, to) = request.clamped(wall_ns())?;
    let queue = crate::live::Queue::shared(root)?;
    let clear = legacy_clear(&store::read_index(root)?, root, from, to)?;
    let mut report = {
        let (r, req) = (root.to_path_buf(), request.clone());
        background(&queue, move |db| secure(db, |db| catalogue(db, &r, &req, from, to, true, &clear)))?
    };
    // The guided gaze calibrations taken in the range (a file, after the catalogue committed its `forgotten_ranges` row,
    // which tells a running gaze worker to drop them from memory too).
    if request.kinds.contains(&Kind::Screen) {
        report.count("gaze_calibrations", crate::gaze::forget_calibrations(root, from, to, true)?, 0);
        // The guided runs kept whole for training (bug note 2026-12-01T10-26-07): his face, the same rule.
        let (runs, bytes) = crate::gaze::forget_training(root, from, to, true)?;
        report.count("gaze_training", runs, bytes);
    }
    report.vector_copies_dropped = drop_vector_copies(root)? as u64;
    if collect {
        let (collected, waiting) = collect_blobs(root, &queue)?;
        report.blobs_collected = collected;
        report.blobs_waiting = waiting;
        for pack in report.packs.clone() {
            if let Err(e) = give_back(root, &pack) {
                eprintln!("Forget: pack {pack} keeps its free pages until the next reclaim: {e:#}");
            }
        }
    } else {
        report.blobs_waiting = background(&queue, |db| Ok(db.query_row("SELECT count(*) FROM gc_blobs", [], |r| r.get::<_, i64>(0))? as u64))?;
    }
    if let Some(id) = report.range_id {
        let counts = serde_json::to_string(&report)?;
        let done = collect.then(|| wall_ns() as i64);
        background(&queue, move |db| {
            db.execute("UPDATE forgotten_ranges SET counts=?2,done_wall_ns=coalesce(?3,done_wall_ns) WHERE id=?1", params![id, counts, done])?;
            Ok(())
        })?;
    }
    Ok(report)
}

/// Collects every queued blob now, zeroing the pages it frees (a forget's, and whatever else was queued). For a forget
/// that stopped after its catalogue step, and for the night's check. Returns (removed, still queued).
pub fn collect(root: &Path) -> Result<(u64, u64)> {
    ensure!(store::exists(root), "no archive at {}", root.display());
    let queue = crate::live::Queue::shared(root)?;
    let packs = store::packs(root)?;
    let out = collect_blobs(root, &queue)?;
    for pack in packs {
        if let Err(e) = give_back(root, &pack) {
            eprintln!("Forget: pack {pack} keeps its free pages until the next reclaim: {e:#}");
        }
    }
    Ok(out)
}

/// A background job, tried again while another process holds the index (a held lock comes back at once).
fn background<T: Send + 'static>(queue: &crate::live::Queue, f: impl FnOnce(&Connection) -> Result<T> + Send + Clone + 'static) -> Result<T> {
    let mut tries = 0;
    loop {
        match queue.background(f.clone()) {
            Err(e) if tries < 20 && locked(&e) => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(250));
            }
            other => return other,
        }
    }
}
fn locked(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        matches!(c.downcast_ref::<rusqlite::Error>(), Some(rusqlite::Error::SqliteFailure(f, _))
            if matches!(f.code, rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked))
    })
}
/// Runs `f` with SQLite's `secure_delete` on, so the index pages the forget frees are zeroed; then puts it back.
fn secure<T>(db: &Connection, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    let before: i64 = db.query_row("PRAGMA secure_delete", [], |r| r.get(0))?;
    db.execute_batch("PRAGMA secure_delete=ON")?;
    let out = f(db);
    db.execute_batch(match before {
        0 => "PRAGMA secure_delete=OFF",
        2 => "PRAGMA secure_delete=FAST",
        _ => "PRAGMA secure_delete=ON",
    })?;
    out
}

/// One frame of an epoch, as the catalogue holds it.
#[derive(Clone, Debug)]
struct Frame {
    host_ns: u64,
    sha: String,
    pack: String,
}
/// One epoch with frames in the range, and what a forget does to it.
#[derive(Debug)]
struct Cut {
    id: i64,
    session: i64,
    display: i64,
    open: bool,
    /// The end of the last frame kept before the range; `None`: nothing before it.
    prefix_end: Option<u64>,
    /// The first removed frame's host time: events and detector states from here on go.
    first_host: u64,
    /// Frames whose coverage overlaps the range.
    removed: Vec<Frame>,
    /// Frames after the range that cannot decode without the removed ones (those before its next keyframe).
    after: Vec<Frame>,
    /// Where the part kept after the range begins (a keyframe), as a new epoch.
    suffix_start: Option<u64>,
}

/// Epochs whose wall span overlaps `[from, to)` and have frames in it. An epoch's wall time at host `h` is
/// `wall_ns + (h - start_ns)`.
fn plan(db: &Connection, from: u64, to: u64) -> Result<Vec<Cut>> {
    type Row = (i64, i64, i64, i64, i64, i64, bool, String);
    let epochs: Vec<Row> = db
        .prepare("SELECT id,session,display,start_ns,end_ns,wall_ns,closed,format FROM video_segments WHERE wall_ns<?2 AND wall_ns+(end_ns-start_ns)>?1 ORDER BY session,display,start_ns,id")?
        .query_map(params![from as i64, to as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut cuts = vec![];
    for (id, session, display, start, _end, wall, closed, format) in epochs {
        let (start, wall) = (start as u64, wall as u64);
        let h_from = start + from.saturating_sub(wall);
        let h_to = start + to.saturating_sub(wall);
        // Frames that decode alone (PNG epochs: no HEVC parameter sets) need no keyframe after the range.
        let independent = serde_json::from_str::<video::Format>(&format).is_ok_and(|f| f.parameters.is_empty());
        let frames: Vec<(u64, u64, bool, String, String)> = db
            .prepare_cached("SELECT host_ns,end_ns,keyframe,sha256,pack FROM video_samples WHERE segment=?1 ORDER BY host_ns")?
            .query_map([id], |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64, r.get(2)?, r.get(3)?, r.get(4)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let (mut prefix_end, mut removed, mut after, mut keys) = (None, vec![], vec![], vec![]);
        for (host_ns, end_ns, key, sha, pack) in frames {
            let frame = Frame { host_ns, sha, pack };
            if host_ns >= h_to {
                keys.push(key);
                after.push(frame);
            } else if end_ns > h_from {
                removed.push(frame);
            } else {
                prefix_end = Some(end_ns);
            }
        }
        let Some(first_host) = removed.first().map(|f| f.host_ns) else { continue };
        // The part after the range plays from its first keyframe (any frame of an epoch that decodes alone), open epoch
        // or closed: the recorder of an open one starts a new epoch at its next frame and never appends to this one.
        let keep_from = if independent { (!after.is_empty()).then_some(0) } else { keys.iter().position(|k| *k) };
        let suffix = match keep_from {
            Some(k) => after.split_off(k),
            None => vec![],
        };
        cuts.push(Cut { id, session, display, open: !closed, prefix_end, first_host, removed, after, suffix_start: suffix.first().map(|f| f.host_ns) });
    }
    Ok(cuts)
}

/// Bytes of one blob as stored, without reading it (SQLite's `length` of a BLOB reads only its header); 0 when gone.
fn blob_len(root: &Path, pack: &str, key: &str) -> Result<u64> {
    if crate::video_file::is_location(pack) {
        return crate::video_file::stored_len(root, pack);
    }
    if !store::pack_path(root, pack)?.is_file() {
        return Ok(0);
    }
    store::with_pack(root, pack, |p| {
        Ok(p.prepare_cached("SELECT length(data) FROM blobs WHERE key=?1")?.query_row([key], |r| r.get::<_, i64>(0)).optional()?.unwrap_or(0) as u64)
    })
}
/// Bytes of the frames' blobs, each blob once (`seen` spans the whole forget).
fn frame_bytes(root: &Path, frames: &[Frame], seen: &mut BTreeSet<(String, String)>) -> Result<u64> {
    let mut bytes = 0;
    for f in frames {
        let key = video::key(&f.sha);
        if seen.insert((f.pack.clone(), key.clone())) {
            bytes += blob_len(root, &f.pack, &key)?;
        }
    }
    Ok(bytes)
}
/// Events of a cut epoch that go: from its first removed frame to where its kept part after the range begins.
fn events_between(cut: &Cut) -> (i64, i64) {
    (cut.first_host as i64, cut.suffix_start.map_or(i64::MAX, |s| s as i64))
}
/// The earliest removed frame per (session, display): detector states analysed through it or later go.
fn detector_floors(cuts: &[Cut]) -> BTreeMap<(i64, i64), u64> {
    let mut floors = BTreeMap::new();
    for c in cuts {
        let f = floors.entry((c.session, c.display)).or_insert(c.first_host);
        *f = (*f).min(c.first_host);
    }
    floors
}
/// Screen chunks a forget looks at: those overlapping `[from, to)` by wall time, those of the cut epochs, and those
/// whose image is in `images`.
fn screen_candidates(db: &Connection, from: u64, to: u64, epochs: &[i64], images: &[String]) -> Result<BTreeSet<String>> {
    let mut ids: BTreeSet<String> = db
        .prepare("SELECT id FROM timeline_chunks WHERE kind='screen' AND start_wall_ns>=?1 AND start_wall_ns<?3 AND (end_wall_ns>?2 OR start_wall_ns>=?2)")?
        .query_map(params![from.saturating_sub(CHUNK_REACH_NS) as i64, from as i64, to as i64], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut linked = db.prepare_cached("SELECT chunk_id FROM chunk_links WHERE relation=?1 AND target=?2")?;
    for id in epochs {
        ids.extend(linked.query_map(params!["video_segment", id.to_string()], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?);
    }
    for id in images {
        ids.extend(linked.query_map(params!["image", id], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?);
    }
    Ok(ids)
}
fn overlaps(c: &timeline::Chunk, from: u64, to: u64) -> bool {
    c.start_wall_ns < to && (c.end_wall_ns > from || c.start_wall_ns >= from)
}
/// Whether a screen chunk's representative frame (or image) is still in the archive.
fn resolves(db: &Connection, c: &timeline::Chunk) -> Result<bool> {
    let rep = &c.details["representative"];
    if let (Some(segment), Some(host)) = (rep["segment"].as_i64(), rep["host_ns"].as_u64()) {
        let found: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM video_samples WHERE segment=?1 AND host_ns<=?2 AND end_ns>?2)",
            params![segment, host as i64],
            |r| r.get(0),
        )?;
        if !found {
            return Ok(false);
        }
    }
    for l in c.links.iter().filter(|l| l.relation == "image") {
        if !db.query_row("SELECT EXISTS(SELECT 1 FROM images WHERE id=?1)", [&l.target], |r| r.get::<_, bool>(0))? {
            return Ok(false);
        }
    }
    Ok(true)
}
/// Moments that hold any of `chunks` as a member.
fn moments_of(db: &Connection, chunks: &BTreeSet<String>) -> Result<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    let mut members = db.prepare_cached("SELECT chunk_id FROM chunk_links WHERE relation='member' AND target=?1")?;
    for id in chunks {
        out.extend(members.query_map([id], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?);
    }
    Ok(out)
}
/// (chunk, model, version, vector) of every embedding of `chunks`.
fn embeddings_of(db: &Connection, chunks: &BTreeSet<String>) -> Result<Vec<(String, String, String, String)>> {
    let mut out = vec![];
    let mut rows = db.prepare_cached("SELECT chunk_id,model_id,model_version,vector_id FROM chunk_embeddings WHERE chunk_id=?1")?;
    for id in chunks {
        out.extend(rows.query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<rusqlite::Result<Vec<_>>>()?);
    }
    Ok(out)
}
/// Evidence kinds whose payload's `image_id` is a capture of the screen (the agent's screenshot, a screenshot the owner
/// marked, the agent's look): the images a screen forget takes. Images handed to the agent otherwise (attachments,
/// pictures in messages) are not the screen and stay.
const SCREEN_IMAGE_KINDS: &[&str] = &["screenshot", "marked_screenshot", "agent_look"];
/// Evidence kinds whose payloads can name an archived image (`image_id`, `image_ids`, `archive_image_id`, a decision's
/// media): an image one of them names outside the range stays.
const IMAGE_REFERENCE_KINDS: &[&str] = &["screenshot", "marked_screenshot", "agent_look", "agent_wake", "agent_steer", "agent_send", "d1_question"];

fn kinds_sql(kinds: &[&str]) -> String {
    kinds.iter().map(|k| format!("'{k}'")).collect::<Vec<_>>().join(",")
}
/// Calls `each` with the decoded payload of every evidence row of `kinds` whose wall time is in `[from, to)` (`inside`)
/// or outside it; `each` returns false to stop. Only ids are looked for in them; nothing is kept or printed.
fn evidence_payloads(db: &Connection, root: &Path, kinds: &[&str], from: u64, to: u64, inside: bool, mut each: impl FnMut(&[u8]) -> bool) -> Result<()> {
    let when = if inside { "e.wall_ns>=?1 AND e.wall_ns<?2" } else { "(e.wall_ns<?1 OR e.wall_ns>=?2)" };
    let mut stmt = db.prepare(&format!(
        "SELECT e.payload_id,COALESCE(p.raw_bytes,0),COALESCE(p.data,X''),COALESCE(p.codec,'json-packed-v1') FROM main.evidence e LEFT JOIN main.payloads p ON p.id=e.payload_id WHERE e.kind IN ({}) AND {when}",
        kinds_sql(kinds)
    ))?;
    let mut rows = stmt.query(params![from as i64, to as i64])?;
    let mut dec = zstd::bulk::Decompressor::with_dictionary(crate::records::DICTIONARY)?;
    while let Some(r) = rows.next()? {
        let id: String = r.get(0)?;
        let body = crate::records::payload_body(db, root, &id, r.get::<_, i64>(1)? as usize, &r.get::<_, String>(3)?, r.get(2)?, &mut dec)?;
        if !each(&body) {
            break;
        }
    }
    Ok(())
}
/// Ids of the screen's images in `[from, to)`: named by a screen capture's evidence there, or linked from a screen state
/// that begins there; each with its catalogue row last stored in the range (one stored again since is in use later).
fn screen_images(db: &Connection, root: &Path, from: u64, to: u64) -> Result<BTreeSet<String>> {
    let mut named = BTreeSet::new();
    evidence_payloads(db, root, SCREEN_IMAGE_KINDS, from, to, true, |body| {
        if let Some(id) = serde_json::from_slice::<serde_json::Value>(body).ok().and_then(|v| v["image_id"].as_str().map(str::to_owned)) {
            named.insert(id);
        }
        true
    })?;
    named.extend(
        db.prepare("SELECT l.target FROM chunk_links l JOIN timeline_chunks c ON c.id=l.chunk_id WHERE l.relation='image' AND c.kind='screen' AND c.start_wall_ns>=?1 AND c.start_wall_ns<?2")?
            .query_map(params![from as i64, to as i64], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?,
    );
    let mut stored = db.prepare_cached("SELECT EXISTS(SELECT 1 FROM images WHERE id=?1 AND cold_checked IN (0,1) AND wall_ns>=?2 AND wall_ns<?3)")?;
    let mut out = BTreeSet::new();
    for id in named {
        if stored.query_row(params![id, from as i64, to as i64], |r| r.get::<_, bool>(0))? {
            out.insert(id);
        }
    }
    Ok(out)
}
/// Whether image `id` is known to be in use outside `[from, to)` without reading payloads: linked from a timeline row
/// (not a moment, which only gathers its members) that begins outside it, or first stored before it. `None`: its first
/// store was not recorded (an image stored before 18 Nov), so only the evidence can tell (`legacy_clear`).
fn used_outside(db: &Connection, id: &str, from: u64, to: u64) -> Result<Option<bool>> {
    let linked: bool = db.prepare_cached("SELECT EXISTS(SELECT 1 FROM chunk_links l JOIN timeline_chunks c ON c.id=l.chunk_id WHERE l.relation='image' AND l.target=?1 AND c.kind<>'moment' AND (c.start_wall_ns<?2 OR c.start_wall_ns>=?3))")?
        .query_row(params![id, from as i64, to as i64], |r| r.get(0))?;
    if linked {
        return Ok(Some(true));
    }
    let first: Option<i64> = db.prepare_cached("SELECT wall_ns FROM image_first_stored WHERE id=?1")?.query_row([id], |r| r.get(0)).optional()?;
    Ok(first.map(|w| (w as u64) < from))
}
/// Of the screen's images in the range whose first store is unknown, those no evidence outside the range names: read
/// before the catalogue step, outside the writer (it decodes payloads of the image-carrying kinds across the archive).
fn legacy_clear(db: &Connection, root: &Path, from: u64, to: u64) -> Result<BTreeSet<String>> {
    let mut legacy = BTreeSet::new();
    for id in screen_images(db, root, from, to)? {
        if used_outside(db, &id, from, to)?.is_none() {
            legacy.insert(id);
        }
    }
    if legacy.is_empty() {
        return Ok(legacy);
    }
    let mut clear = legacy.clone();
    evidence_payloads(db, root, IMAGE_REFERENCE_KINDS, from, to, false, |body| {
        clear.retain(|id| !body.windows(id.len()).any(|w| w == id.as_bytes()));
        !clear.is_empty()
    })?;
    Ok(clear)
}

/// The forget's catalogue step, one writer transaction: every row of the range goes and its blobs are queued. `forget`
/// false: a dry run, which its caller rolls back; the recorder is not told to start a new epoch.
fn catalogue(db: &Connection, root: &Path, request: &Request, from: u64, to: u64, forget: bool, clear: &BTreeSet<String>) -> Result<Report> {
    let mut report = Report { start_wall_ns: from, end_wall_ns: to, kinds: request.kinds.clone(), ..Default::default() };
    let kinds = serde_json::to_string(&request.kinds)?;
    db.execute(
        "INSERT INTO forgotten_ranges(start_wall_ns,end_wall_ns,kinds,asked_by,asked_wall_ns,counts) VALUES(?1,?2,?3,?4,?5,'{}')",
        params![from as i64, to as i64, kinds, request.asked_by, wall_ns() as i64],
    )?;
    let range_id = db.last_insert_rowid();
    report.range_id = Some(range_id);
    if !request.kinds.contains(&Kind::Screen) {
        return Ok(report);
    }
    // Seeing's input journal (pointer, clicks, scrolls, the active window) in the range: plain rows, no blobs.
    let (rows, bytes) = crate::input::forget(db, from, to)?;
    report.count("input_events", rows, bytes);
    // Seeing's gaze track in the range: plain rows, no blobs. Its footage goes with the epochs below.
    for (table, rows, bytes) in crate::gaze::forget(db, from, to)? {
        report.count(table, rows, bytes);
    }
    let cuts = plan(db, from, to)?;
    // The recorder of an open epoch starts a new one at its next frame (before this job commits, so it rarely sends
    // one more frame to the epoch closed here; that frame is dropped, `screen::ScreenBuffer::push`).
    if forget && cuts.iter().any(|c| c.open) {
        video::bump_forget_generation(root);
    }
    let mut queued: BTreeSet<(String, String)> = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let epochs: Vec<i64> = cuts.iter().map(|c| c.id).collect();
    for c in &cuts {
        // The camera's frames are counted apart from the screen's: same tables, its own display.
        let (frames, after) = if c.display == video::CAMERA_DISPLAY as i64 { ("camera_samples", "camera_samples_after") } else { ("video_samples", "video_samples_after") };
        let bytes = frame_bytes(root, &c.removed, &mut seen)?;
        report.count(frames, c.removed.len() as u64, bytes);
        let bytes = frame_bytes(root, &c.after, &mut seen)?;
        report.count(after, c.after.len() as u64, bytes);
        for f in c.removed.iter().chain(&c.after) {
            let key = video::key(&f.sha);
            if queued.insert((f.pack.clone(), key.clone())) {
                store::queue_gc(db, &f.pack, &key)?;
                // A sample in an epoch's file is zeroed in place by the collection; there are no pack pages to give back.
                if !crate::video_file::is_location(&f.pack) {
                    report.packs.insert(f.pack.clone());
                }
            }
            db.prepare_cached("DELETE FROM video_samples WHERE segment=?1 AND host_ns=?2")?.execute(params![c.id, f.host_ns as i64])?;
        }
        let (a, b) = events_between(c);
        let n = db.execute("DELETE FROM video_screen_events WHERE segment=?1 AND host_ns>=?2 AND host_ns<?3", params![c.id, a, b])?;
        report.count("video_screen_events", n as u64, 0);
        if let Some(s) = c.suffix_start {
            // The part after the range, from its keyframe, as an epoch of its own: closed, its wall time moved with it,
            // its events with it. The backfill projects it again (it has no checkpoint yet).
            db.execute(
                "INSERT INTO video_segments(session,display,geometry,format,start_ns,end_ns,wall_ns,fps,tier,closed,owner_pid) SELECT session,display,geometry,format,?2,end_ns,wall_ns+(?2-start_ns),fps,tier,1,owner_pid FROM video_segments WHERE id=?1",
                params![c.id, s as i64],
            )?;
            let new = db.last_insert_rowid();
            db.execute("UPDATE video_samples SET segment=?2 WHERE segment=?1 AND host_ns>=?3", params![c.id, new, s as i64])?;
            db.execute("UPDATE video_screen_events SET segment=?2 WHERE segment=?1 AND host_ns>=?3", params![c.id, new, s as i64])?;
            // An epoch begins with a keyframe (`video::Writer::append`): the first kept frame of one whose frames decode
            // alone is one (an HEVC part already begins on its keyframe).
            db.execute("UPDATE video_samples SET keyframe=1 WHERE segment=?1 AND host_ns=?2", params![new, s as i64])?;
            report.epochs_split += 1;
        }
        match c.prefix_end {
            // The part before the range stays as the epoch, closed where its last kept frame ends; its projection
            // checkpoint never reaches past that.
            Some(end) => {
                db.execute("UPDATE video_segments SET end_ns=?2,closed=1 WHERE id=?1", params![c.id, end as i64])?;
                db.execute("UPDATE timeline_video_backfill SET end_ns=min(end_ns,?2) WHERE segment=?1", params![c.id, end as i64])?;
            }
            None => {
                let n = db.execute("DELETE FROM video_screen_events WHERE segment=?1", [c.id])?;
                report.count("video_screen_events", n as u64, 0);
                db.execute("DELETE FROM timeline_video_backfill WHERE segment=?1", [c.id])?;
                let n = db.execute("DELETE FROM video_tier_failures WHERE segment=?1", [c.id])?;
                report.count("video_tier_failures", n as u64, 0);
                db.execute("DELETE FROM video_segments WHERE id=?1", [c.id])?;
                // With a part after the range kept (under a new id), the epoch was split, not removed.
                report.epochs_removed += u64::from(c.suffix_start.is_none());
            }
        }
        report.epochs_cut += 1;
        report.open_epochs_closed += u64::from(c.open);
    }
    for ((session, display), floor) in detector_floors(&cuts) {
        let n = db.execute("DELETE FROM timeline_screen_detector WHERE session=?1 AND display=?2 AND end_ns>=?3", params![session, display, floor as i64])?;
        report.count("timeline_screen_detector", n as u64, 0);
    }
    // The screen's images in the range: their rows go, a tombstone answers for their ids. One in use outside the range
    // stays (`used_outside`; an image whose first store is unknown only when `clear` found no evidence naming it outside).
    let mut images = vec![];
    for id in screen_images(db, root, from, to)? {
        let gone = match used_outside(db, &id, from, to)? {
            Some(used) => !used,
            None => clear.contains(&id),
        };
        if gone {
            images.push(db.query_row("SELECT id,mime,pack FROM images WHERE id=?1", [&id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?);
        }
    }
    for (id, mime, pack) in &images {
        if let Ok(key) = store::image_key(id, mime) {
            let bytes = blob_len(root, pack, &key)?;
            if queued.insert((pack.clone(), key.clone())) {
                store::queue_gc(db, pack, &key)?;
                report.packs.insert(pack.clone());
            }
            report.count("images", 1, bytes);
        } else {
            report.count("images", 1, 0);
        }
        db.execute("DELETE FROM images WHERE id=?1", [id])?;
        db.execute("DELETE FROM image_first_stored WHERE id=?1", [id])?;
        db.execute("DELETE FROM image_text WHERE id=?1", [id])?;
        db.execute("INSERT OR IGNORE INTO forgotten_images VALUES(?1,?2)", params![id, range_id])?;
    }
    // Screen states, and the moments and embeddings built from them.
    let ids: Vec<String> = images.iter().map(|i| i.0.clone()).collect();
    let candidates = screen_candidates(db, from, to, &epochs, &ids)?;
    let mut moments: BTreeSet<String> = db
        .prepare("SELECT id FROM timeline_chunks WHERE kind='moment' AND start_wall_ns<?2 AND end_wall_ns>?1")?
        .query_map(params![from.saturating_sub(timeline::MOMENT_NS) as i64, to.saturating_add(timeline::MOMENT_NS) as i64], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    moments.extend(moments_of(db, &candidates)?);
    let mut hashes = BTreeMap::new();
    for id in &moments {
        if let Some(c) = timeline::find(db, id)? {
            hashes.insert(id.clone(), c.content_hash);
        }
    }
    let watched: BTreeSet<String> = candidates.union(&moments).cloned().collect();
    let embedded = embeddings_of(db, &watched)?;
    for id in &candidates {
        let Some(c) = timeline::find(db, id)? else { continue };
        if c.kind != "screen" {
            continue;
        }
        let over = overlaps(&c, from, to);
        let found = resolves(db, &c)?;
        if over && c.start_wall_ns < from && found {
            timeline::trim_screen_chunk(db, id, from)?;
            report.count("timeline_chunks_trimmed", 1, 0);
        } else if over || !found {
            timeline::forget_chunk(db, id)?;
            report.count("timeline_chunks", 1, 0);
        }
    }
    for (id, hash) in &hashes {
        match timeline::find(db, id)? {
            None => {
                db.execute("DELETE FROM timeline_ingestion WHERE chunk_id=?1", [id])?;
                report.count("moments", 1, 0);
                report.count("moments_removed", 1, 0);
            }
            Some(c) if c.content_hash != *hash => report.count("moments", 1, 0),
            Some(_) => {}
        }
    }
    // Embeddings that went with their chunk's content, and the vectors no embedding references any more.
    let mut gone = 0;
    let mut still = db.prepare_cached("SELECT EXISTS(SELECT 1 FROM chunk_embeddings WHERE chunk_id=?1 AND model_id=?2 AND model_version=?3 AND vector_id=?4)")?;
    let mut vectors = BTreeSet::new();
    for (chunk, model, version, vector) in &embedded {
        if !still.query_row(params![chunk, model, version, vector], |r| r.get::<_, bool>(0))? {
            gone += 1;
            vectors.insert(vector.clone());
        }
    }
    report.count("chunk_embeddings", gone, 0);
    // Both schemes in this one transaction (embedding v2 SPEC §3 "Forget"): the v2 items of the range, then the blobs
    // whose old embeddings went. A vector goes only under the full rule: 768 wide, unit norm, named by no
    // `chunk_embeddings` row, no `embed_vectors` row and no evidence (`embed_v2::cleanup::GUARD_SQL`), so evidence
    // tensors and speaker vectors in `vectors` are never touched.
    crate::embed_v2::forget::forget_range(db, from, to, &request.kinds, &mut report)?;
    crate::embed_v2::forget::forget_old_vectors(db, &vectors, &mut report)?;
    report.blobs_queued = queued.len() as u64;
    db.execute("UPDATE forgotten_ranges SET counts=?2 WHERE id=?1", params![range_id, serde_json::to_string(&report)?])?;
    Ok(report)
}

/// Deletes the 8-bit vector copies of this archive (every model with embeddings here), after the catalogue step.
fn drop_vector_copies(root: &Path) -> Result<usize> {
    let index = root.join(store::INDEX);
    let db = store::read_index(root)?;
    let keys: Vec<crate::vector_index::Key> = db
        .prepare("SELECT DISTINCT model_id,model_version,dimensions FROM chunk_embeddings")?
        .query_map([], |r| Ok(crate::vector_index::Key { model_id: r.get(0)?, model_version: r.get(1)?, dimensions: r.get::<_, i64>(2)? as usize, scheme: crate::vector_index::Scheme::Chunks }))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(crate::vector_index::drop_copies(&index, &keys))
}

/// Collects queued blobs with zeroed pages, `store::COLLECT_KEYS` per writer job, waiting up to `COLLECT_WAIT` while a
/// reader holds the archive. Returns (removed, still queued).
fn collect_blobs(root: &Path, queue: &crate::live::Queue) -> Result<(u64, u64)> {
    let started = Instant::now();
    let mut removed = 0u64;
    let mut last_left = u64::MAX;
    loop {
        let r = root.to_path_buf();
        let (n, left) = background(queue, move |db| {
            let n = store::collect_secure(db, &r, store::COLLECT_KEYS)?;
            let left: i64 = db.query_row("SELECT count(*) FROM gc_blobs", [], |r| r.get(0))?;
            Ok((n as u64, left as u64))
        })?;
        removed += n;
        if left == 0 {
            return Ok((removed, 0));
        }
        // No progress: a reader holds the lifetime lock.
        if left >= last_left {
            if started.elapsed() >= COLLECT_WAIT {
                return Ok((removed, left));
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        last_left = left;
    }
}

/// Gives a pack's free pages back to the disk and checkpoints its WAL, so the zeroed pages replace the old ones.
fn give_back(root: &Path, pack: &str) -> Result<()> {
    if crate::video_file::is_location(pack) {
        return Ok(());
    }
    store::reclaim_pack(root, pack, u32::MAX)?;
    if store::pack_path(root, pack)?.is_file() {
        // TRUNCATE: the zeroed pages replace the old ones in the pack and the WAL, which may still hold frames of the
        // forgotten blobs as written, is emptied. A reader still in the pack leaves it to the next checkpoint.
        let busy: i64 = store::with_pack(root, pack, |p| Ok(p.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?))?;
        ensure!(busy == 0, "a reader held the pack; its WAL is emptied at the next checkpoint");
    }
    Ok(())
}

// ---- t3native ---- Heimdall T3's journal (crates/journal) keeps the screenshots its T3 items carried in this store's
// `images` table, named by no evidence here. A screen forget of the journal hands back the ids only its forgotten records
// named (round 3 review, 21 Nov: sol B2, opus B1, neon B1.1), and they go as a screen image of the range would: row,
// first-store row, a tombstone in `forgotten_images`, the blob queued and collected. One still in use outside the range
// stays: linked from a timeline row there, first stored before the range, or named by evidence outside it. The personal
// and public editions never call this.
/// Removes `ids` (images only forgotten journal records named) as part of the forget `range_id` of `[from, to)` (Unix
/// ns). Returns the rows and bytes removed (or, `dry_run`, that would be).
pub fn forget_images(root: &Path, ids: &[String], from: u64, to: u64, range_id: Option<i64>, dry_run: bool) -> Result<Count> {
    let mut out = Count::default();
    if ids.is_empty() || !store::exists(root) {
        return Ok(out);
    }
    let gone = {
        let db = store::read_index(root)?;
        let mut gone = BTreeSet::new();
        for id in ids {
            let stored: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM images WHERE id=?1)", [id], |r| r.get(0))?;
            if stored && used_outside(&db, id, from, to)? != Some(true) {
                gone.insert(id.clone());
            }
        }
        if !gone.is_empty() {
            evidence_payloads(&db, root, IMAGE_REFERENCE_KINDS, from, to, false, |body| {
                gone.retain(|id| !body.windows(id.len()).any(|w| w == id.as_bytes()));
                !gone.is_empty()
            })?;
        }
        gone
    };
    if gone.is_empty() {
        return Ok(out);
    }
    let queue = crate::live::Queue::shared(root)?;
    let r = root.to_path_buf();
    let (count, packs) = background(&queue, move |db| {
        let job = |db: &Connection| -> Result<(Count, BTreeSet<String>)> {
            let (mut count, mut packs) = (Count::default(), BTreeSet::new());
            for id in &gone {
                let row: Option<(String, String)> = db.query_row("SELECT mime,pack FROM images WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
                let Some((mime, pack)) = row else { continue };
                count.rows += 1;
                if let Ok(key) = store::image_key(id, &mime) {
                    count.bytes += blob_len(&r, &pack, &key)?;
                    if !dry_run {
                        store::queue_gc(db, &pack, &key)?;
                        packs.insert(pack);
                    }
                }
                if !dry_run {
                    db.execute("DELETE FROM images WHERE id=?1", [id])?;
                    db.execute("DELETE FROM image_first_stored WHERE id=?1", [id])?;
                    db.execute("DELETE FROM image_text WHERE id=?1", [id])?;
                    db.execute("INSERT OR IGNORE INTO forgotten_images VALUES(?1,?2)", params![id, range_id.unwrap_or(0)])?;
                }
            }
            Ok((count, packs))
        };
        if dry_run { job(db) } else { secure(db, job) }
    })?;
    out = count;
    if !dry_run && out.rows > 0 {
        collect_blobs(root, &queue)?;
        for pack in packs {
            if let Err(e) = give_back(root, &pack) {
                eprintln!("Forget: pack {pack} keeps its free pages until the next reclaim: {e:#}");
            }
        }
    }
    Ok(out)
}

/// Every forgotten range of the screen, `(start_wall_ns, end_wall_ns)`, oldest first: Heimdall T3's journal follows the
/// archive's forgets it has not applied yet (a crash between the two stores, a journal step that failed).
pub fn screen_ranges(root: &Path) -> Result<Vec<(u64, u64)>> {
    if !store::exists(root) {
        return Ok(vec![]);
    }
    let db = store::read_index(root)?;
    let rows: Vec<(i64, i64, String)> = db
        .prepare("SELECT start_wall_ns,end_wall_ns,kinds FROM forgotten_ranges ORDER BY id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows
        .into_iter()
        .filter(|(_, _, k)| serde_json::from_str::<Vec<Kind>>(k).is_ok_and(|k| k.contains(&Kind::Screen)))
        .map(|(a, b, _)| (a as u64, b as u64))
        .collect())
}
// ---- end t3native ----

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn kinds_parse_and_refuse_what_is_not_built() {
        assert_eq!(Kind::parse_list("").unwrap(), vec![Kind::Screen]);
        assert_eq!(Kind::parse_list("screen, screen").unwrap(), vec![Kind::Screen]);
        assert!(Kind::parse_list("screen,audio").unwrap_err().to_string().contains("not built yet"));
        assert!(Kind::parse("video").is_err());
    }
    #[test]
    fn a_request_is_bounded_and_names_a_role() {
        let s = 1_000_000_000u64;
        assert!(Request::new(10 * s, 5 * s, &[], "lab command").is_err());
        assert!(Request::new(0, MAX_RANGE_NS + 1, &[], "lab command").is_err());
        assert!(Request::new(0, 60 * s, &[], "").is_err());
        let r = Request::new(0, 60 * s, &[], "lab command").unwrap();
        assert_eq!(r.kinds, vec![Kind::Screen]);
        assert_eq!(r.clamped(30 * s).unwrap(), (0, 30 * s), "nothing after now");
        assert!(Request::new(40 * s, 60 * s, &[], "x").unwrap().clamped(30 * s).is_err());
    }
}
