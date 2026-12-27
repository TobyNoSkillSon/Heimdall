//! The queue's `Source` for real archives (SPEC §1): model inputs built in memory at embed time, reuse first, and the
//! screen fold target. Also the screen frame port (the worker's 280-token size and its integer bicubic, bit-exact),
//! the fingerprints (9×8 grey dHash, today's 32×18 grid) and the adapter that runs v2 over today's file-based worker.
//!
//! Reuse first, before any decode or model call:
//! - a whole line (≤ 45 s, ≤ 1,400 chars) reuses today's `text/utterance` vector when its stored text is the line's;
//! - a command reuses today's `text/command` vector;
//! - an audio chunk equal to one whole line's audio within 0.5 s reuses today's `speech_audio/utterance` vector;
//! - a history span whose anchor is an untitled old screen state's representative frame reuses that state's vector;
//! - a span whose frame matches one of its display's last `reuse_window` own-embedded anchors (dHash, grid, app)
//!   reuses that anchor's vector (origin = that anchor's item, never a reuser), or waits until it commits.
//!
//! Input order follows today's chunks, because the worker builds its prompt in part order and the parity checks (N1)
//! and the night check's chunk test built inputs that way: an audio chunk is its words first, then its audio.
use super::{params as tunables, queue::Plan, Input, Item, Kind, Media, Params};
use crate::{audio, compact, store, timeline};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const S: u64 = 1_000_000_000;
/// The worker's image token budget for a still (`Worker.swift`: `imageRequests.append((path, 280))`).
pub const IMAGE_BUDGET: i64 = 280;
/// A reused chunk vector's input may differ from the chunk by up to this much at each end (SPEC §1 Identity).
pub const REUSE_TOLERANCE_NS: u64 = 500_000_000;
/// Words of a chunk come from utterances starting at most this long before it (long lines span chunks).
const LINE_LOOKBACK_NS: u64 = 30 * 60 * S;
/// Slack for utterance rows whose stored start is later than their first word (the inflated-start bug).
const LINE_SLACK_NS: u64 = 60 * S;
/// Grid cells differ when their summed RGB difference reaches this (today's `screen_timeline::Detector`).
pub const GRID_CELL_THRESHOLD: u32 = 72;
pub const GRID_W: usize = 32;
pub const GRID_H: usize = 18;

// ---------------------------------------------------------------------------------------------------------------
// Frame port: the worker's target size and integer bicubic (`Media.swift`).

/// The worker's 280-token target size (`Media.targetSize`): 960×624 for 3456×2234.
pub fn model_size(width: u32, height: u32) -> (u32, u32) {
    let (width, height) = (width.max(1) as i64, height.max(1) as i64);
    let budget = IMAGE_BUDGET;
    let scale = ((budget * 9 * 16 * 16) as f64 / (width * height) as f64).sqrt();
    let mut h = (scale * height as f64 / 48.0).floor() as i64;
    let mut w = (scale * width as f64 / 48.0).floor() as i64;
    if h == 0 {
        h = 1;
        w = 1.max((width / height.max(1)).min(budget));
    }
    if w == 0 {
        w = 1;
        h = 1.max((height / width.max(1)).min(budget));
    }
    ((w * 48) as u32, (h * 48) as u32)
}

/// Pillow's separable uint8 bicubic as `Media.weights`: per output sample its first input index and 22-bit taps.
fn weights(input: usize, output: usize) -> Vec<(usize, Vec<i64>)> {
    let scale = input as f64 / output as f64;
    let fs = scale.max(1.0);
    fn cubic(x: f64) -> f64 {
        let x = x.abs();
        if x < 1.0 {
            ((1.5 * x - 2.5) * x) * x + 1.0
        } else if x < 2.0 {
            (((x - 5.0) * x + 8.0) * x - 4.0) * -0.5
        } else {
            0.0
        }
    }
    (0..output)
        .map(|i| {
            let center = (i as f64 + 0.5) * scale;
            // Swift `Int(Double)` truncates toward zero, as `as i64` does.
            let first = ((center - 2.0 * fs + 0.5) as i64).max(0) as usize;
            let last = ((center + 2.0 * fs + 0.5) as i64).min(input as i64).max(first as i64) as usize;
            let taps: Vec<f64> = (first..last).map(|j| cubic((j as f64 - center + 0.5) / fs)).collect();
            let total = taps.iter().fold(0.0f64, |a, b| a + b);
            let taps = taps
                .iter()
                .map(|tap| {
                    let value = tap / total * (1u64 << 22) as f64;
                    (if value < 0.0 { value - 0.5 } else { value + 0.5 }) as i64
                })
                .collect();
            (first, taps)
        })
        .collect()
}

/// Bit-exact port of `Media.imagePixels`' resample (horizontal pass first, 22-bit coefficients, uint8 rounding
/// between the passes) over tightly packed RGB8. Returns RGB8 at `out_w`×`out_h` (the worker then scales by 1/255).
pub fn resize_bicubic(rgb: &[u8], w: u32, h: u32, out_w: u32, out_h: u32) -> Vec<u8> {
    let (w, h, ow, oh) = (w as usize, h as usize, out_w as usize, out_h as usize);
    assert!(w > 0 && h > 0 && ow > 0 && oh > 0 && rgb.len() == w * h * 3, "resize geometry");
    let columns = weights(w, ow);
    let rows = weights(h, oh);
    let mut horizontal = vec![0u8; h * ow * 3];
    let lanes = std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 8);
    let per = h.div_ceil(lanes);
    std::thread::scope(|s| {
        for (lane, out) in horizontal.chunks_mut(per * ow * 3).enumerate() {
            let columns = &columns;
            s.spawn(move || {
                for (dy, row) in out.chunks_mut(ow * 3).enumerate() {
                    let y = lane * per + dy;
                    for (x, (first, taps)) in columns.iter().enumerate() {
                        let mut acc = [1i64 << 21; 3];
                        let mut at = (y * w + first) * 3;
                        for t in taps {
                            acc[0] += rgb[at] as i64 * t;
                            acc[1] += rgb[at + 1] as i64 * t;
                            acc[2] += rgb[at + 2] as i64 * t;
                            at += 3;
                        }
                        for c in 0..3 {
                            row[x * 3 + c] = (acc[c] >> 22).clamp(0, 255) as u8;
                        }
                    }
                }
            });
        }
    });
    // The vertical pass in lanes too (each output row is independent; the bytes are the same as one lane's).
    let mut out = vec![0u8; ow * oh * 3];
    let per = oh.div_ceil(lanes);
    std::thread::scope(|s| {
        for (lane, part) in out.chunks_mut(per * ow * 3).enumerate() {
            let (rows, horizontal) = (&rows, &horizontal);
            s.spawn(move || {
                for (dy, row) in part.chunks_mut(ow * 3).enumerate() {
                    let (first, taps) = &rows[lane * per + dy];
                    for x in 0..ow {
                        let mut acc = [1i64 << 21; 3];
                        let mut at = (first * ow + x) * 3;
                        for t in taps {
                            acc[0] += horizontal[at] as i64 * t;
                            acc[1] += horizontal[at + 1] as i64 * t;
                            acc[2] += horizontal[at + 2] as i64 * t;
                            at += ow * 3;
                        }
                        for c in 0..3 {
                            row[x * 3 + c] = (acc[c] >> 22).clamp(0, 255) as u8;
                        }
                    }
                }
            });
        }
    });
    out
}

// ---------------------------------------------------------------------------------------------------------------
// Fingerprints, exactly as the night check computed them (`lab/embedding-v2-night/2026-12-08/nightprep`), so its
// reuse thresholds apply.

/// 64-bit dHash of a 9×8 grey image: each cell the mean of a 16×16 lattice of point samples (integer luma
/// 299/587/114), bit `cy*8+cx` set when a cell is brighter than its right neighbour.
pub fn dhash(rgb: &[u8], w: u32, h: u32) -> u64 {
    let (width, height) = (w as usize, h as usize);
    assert!(width > 0 && height > 0 && rgb.len() >= width * height * 3, "dhash geometry");
    let mut g = [[0f32; 9]; 8];
    for (cy, row) in g.iter_mut().enumerate() {
        for (cx, cell) in row.iter_mut().enumerate() {
            let mut s = 0u32;
            for j in 0..16 {
                for i in 0..16 {
                    let px = ((cx * 16 + i) * width / (9 * 16) + width / (9 * 32)).min(width - 1);
                    let py = ((cy * 16 + j) * height / (8 * 16) + height / (8 * 32)).min(height - 1);
                    let p = &rgb[(py * width + px) * 3..(py * width + px) * 3 + 3];
                    s += (p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114) / 1000;
                }
            }
            *cell = s as f32 / 256.;
        }
    }
    let mut out = 0u64;
    for (cy, row) in g.iter().enumerate() {
        for cx in 0..8 {
            if row[cx] > row[cx + 1] {
                out |= 1 << (cy * 8 + cx);
            }
        }
    }
    out
}
/// Today's 32×18 screen grid (`screen_timeline::Detector::observe`): each cell the mean of four point samples.
pub fn grid(rgb: &[u8], w: u32, h: u32) -> Vec<[u8; 3]> {
    let (width, height) = (w as usize, h as usize);
    assert!(width > 0 && height > 0 && rgb.len() >= width * height * 3, "grid geometry");
    let mut out = vec![[0u8; 3]; GRID_W * GRID_H];
    for y in 0..GRID_H {
        for x in 0..GRID_W {
            for c in 0..3 {
                let mut sum = 0u32;
                for dy in [1, 3] {
                    for dx in [1, 3] {
                        let px = ((x * 4 + dx) * width / (GRID_W * 4)).min(width - 1);
                        let py = ((y * 4 + dy) * height / (GRID_H * 4)).min(height - 1);
                        sum += rgb[(py * width + px) * 3 + c] as u32;
                    }
                }
                out[y * GRID_W + x][c] = (sum / 4) as u8;
            }
        }
    }
    out
}
/// Share of cells whose summed RGB difference is at least today's threshold (72).
pub fn grid_diff(a: &[[u8; 3]], b: &[[u8; 3]]) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return 1.0;
    }
    let changed = a
        .iter()
        .zip(b)
        .filter(|(a, b)| a.iter().zip(b.iter()).map(|(x, y)| x.abs_diff(*y) as u32).sum::<u32>() >= GRID_CELL_THRESHOLD)
        .count();
    changed as f32 / a.len() as f32
}

// ---------------------------------------------------------------------------------------------------------------
// Frames from the archive, in memory.

/// Decodes recorded frames to RGB under the compaction reader lock: from the nearest keyframe at or before the
/// frame (the encoder runs without frame reordering, so a sync sample resets every reference and the pixels equal a
/// decode from the epoch's start, which is what today's `video::Frames` gave the history vectors). Asked in rising
/// time order within one epoch, the decoder resumes instead of starting again.
struct FrameReader {
    root: PathBuf,
    #[cfg(target_os = "macos")]
    open: Option<OpenEpoch>,
    /// Compressed samples decoded (tests and status).
    decoded: usize,
}
#[cfg(target_os = "macos")]
struct OpenEpoch {
    segment: i64,
    parameters: Vec<Vec<u8>>,
    /// Index of the first decoded sample (a keyframe) and the hashes decoded from it, in order.
    start: usize,
    shas: Vec<String>,
    decoder: crate::video::native::Decoder,
    rgb: Option<Vec<u8>>,
}
type SampleRow = (u64, u64, bool, String, String);
impl FrameReader {
    fn new(root: &Path) -> Self {
        FrameReader {
            root: root.to_owned(),
            #[cfg(target_os = "macos")]
            open: None,
            decoded: 0,
        }
    }
    /// RGB8 of the frame of `segment` showing at `host`, or None outside the segment's committed coverage.
    fn rgb(&mut self, session: i64, segment: i64, host: u64) -> Result<Option<(Vec<u8>, u32, u32)>> {
        // The recorder's 2 s screen batch commits first, so an anchor still in it is found (as `video::samples`).
        crate::video::visible_segment(&self.root, segment);
        let _reader = compact::reader_lock(&self.root)?;
        let db = store::read_index(&self.root)?;
        let format: Option<String> = db
            .query_row("SELECT format FROM video_segments WHERE id=?1 AND session=?2", params![segment, session], |r| r.get(0))
            .optional()?;
        let Some(format) = format else { return Ok(None) };
        let format: crate::video::Format = serde_json::from_str(&format).context("video segment format")?;
        let rows: Vec<SampleRow> = db
            .prepare_cached("SELECT host_ns,end_ns,keyframe,sha256,pack FROM video_samples WHERE segment=?1 AND host_ns<=?2 ORDER BY host_ns")?
            .query_map(params![segment, host as i64], |r| {
                Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let Some(last) = rows.last() else { return Ok(None) };
        if host >= last.1 {
            return Ok(None);
        }
        let mut packs = BTreeMap::new();
        if format.parameters.is_empty() {
            // A still epoch: each sample is an encoded image.
            let data = sample_blob(&mut packs, &self.root, &last.4, &last.3)?;
            self.decoded += 1;
            let image = image::load_from_memory(&data)?.to_rgb8();
            let (w, h) = image.dimensions();
            return Ok(Some((image.into_raw(), w, h)));
        }
        #[cfg(target_os = "macos")]
        {
            let target = rows.len() - 1;
            let key = rows.iter().rposition(|r| r.2).unwrap_or(0);
            let resume = self.open.take().filter(|o| {
                o.segment == segment
                    && o.parameters == format.parameters
                    && o.start == key
                    && o.start + o.shas.len() <= rows.len()
                    && o.shas.iter().zip(&rows[o.start..]).all(|(sha, r)| *sha == r.3)
                    && (o.start + o.shas.len() <= target || o.rgb.is_some())
            });
            let mut open = match resume {
                Some(open) => open,
                None => OpenEpoch {
                    segment,
                    parameters: format.parameters.clone(),
                    start: key,
                    shas: vec![],
                    decoder: crate::video::native::Decoder::new(&format)?,
                    rgb: None,
                },
            };
            for i in open.start + open.shas.len()..=target {
                let (host_ns, end_ns, key, sha, pack) = &rows[i];
                let data = sample_blob(&mut packs, &self.root, pack, sha)?;
                // One sample is held at a time: the bound is per sample (a cumulative bound failed busy epochs for
                // ever, bug note 2026-12-08T05-11-32).
                ensure!(data.len() <= crate::video::SAMPLE_BOUND, "video sample exceeds decode memory bound");
                let sample = crate::video::Sample { host_ns: *host_ns, end_ns: *end_ns, key: *key, data };
                self.decoded += 1;
                open.rgb = None;
                if i == target {
                    open.rgb = Some(open.decoder.decode(&sample)?);
                } else {
                    open.decoder.advance(&sample)?;
                }
                open.shas.push(sha.clone());
            }
            let rgb = open.rgb.clone().context("decoded video frame")?;
            ensure!(rgb.len() == format.width as usize * format.height as usize * 3, "decoded video geometry");
            self.open = Some(open);
            Ok(Some((rgb, format.width, format.height)))
        }
        #[cfg(not(target_os = "macos"))]
        anyhow::bail!("HEVC frames require macOS")
    }
}
/// One committed sample's bytes from its pack, read-only, checked against its hash (as `video::sample_blob`).
fn sample_blob(packs: &mut BTreeMap<String, Connection>, root: &Path, pack: &str, sha: &str) -> Result<Vec<u8>> {
    if crate::video_file::is_location(pack) {
        // A sample written once to its epoch's file (8 Dec).
        return crate::video_file::read(root, pack, sha)?.with_context(|| format!("archive video sample {pack} missing"));
    }
    if !packs.contains_key(pack) {
        let reader = Connection::open_with_flags(store::pack_path(root, pack)?, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        reader.busy_timeout(store::BUSY)?;
        packs.insert(pack.to_owned(), reader);
    }
    let key = crate::video::key(sha);
    let data: Vec<u8> = packs[pack]
        .query_row("SELECT data FROM blobs WHERE key=?1", [&key], |r| r.get(0))
        .optional()?
        .with_context(|| format!("archive blob {pack}/{key} missing"))?;
    ensure!(crate::hash(&data) == sha, "archive blob {pack}/{key} checksum mismatch");
    Ok(data)
}

/// The screen detector's frame probe over the archive: dHash of the frame at `host_ns`.
pub struct ArchiveFrames {
    reader: FrameReader,
}
impl ArchiveFrames {
    pub fn new(root: &Path) -> Self { ArchiveFrames { reader: FrameReader::new(root) } }
    /// Compressed samples decoded so far.
    pub fn decoded(&self) -> usize { self.reader.decoded }
}
impl super::FrameProbe for ArchiveFrames {
    fn dhash(&mut self, session: i64, segment: i64, host_ns: u64) -> Result<Option<u64>> {
        Ok(self.reader.rgb(session, segment, host_ns)?.map(|(rgb, w, h)| dhash(&rgb, w, h)))
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The source.

#[derive(Clone, Debug)]
struct Fingerprint {
    item: String,
    dhash: u64,
    grid: Vec<[u8; 3]>,
    app: Option<String>,
}
/// A not-yet-embedded anchor held in memory: its fingerprint (from the full frame) and the model-size frame.
struct Held {
    dhash: u64,
    grid: Vec<[u8; 3]>,
    rgb: Arc<Vec<u8>>,
    width: u32,
    height: u32,
}
impl Held {
    fn of(rgb: &[u8], w: u32, h: u32) -> Held {
        let (ow, oh) = model_size(w, h);
        let small = if (ow, oh) == (w, h) { rgb.to_vec() } else { resize_bicubic(rgb, w, h, ow, oh) };
        Held { dhash: dhash(rgb, w, h), grid: grid(rgb, w, h), rgb: Arc::new(small), width: ow, height: oh }
    }
    fn bytes(&self) -> usize { self.rgb.len() + self.grid.len() * 3 + 64 }
}
enum Origin {
    Committed(String),
    Pending,
    Gone,
}

/// The input builder and fold rule over one archive (`<root>` holds `heimdall.sqlite` and the packs).
pub struct ArchiveSource {
    root: PathBuf,
    /// The parameters in force for this source (`params::current()` at construction).
    pub params: Params,
    frames: FrameReader,
    held: HashMap<String, Held>,
    held_order: VecDeque<String>,
    held_bytes: usize,
    /// Per display (`screen_span` source): fingerprints of its last `reuse_window` own-embedded anchors, oldest first.
    recent: HashMap<String, VecDeque<Fingerprint>>,
    /// Audio chunks plan here one at a time, or in `lanes` (each its own read connection) when a batch of chunks
    /// plans at once (`Source::plan_many`). Both are let go at the end of a burst (`Source::release`).
    audio: AudioLane,
    lanes: Vec<(Connection, AudioLane)>,
}
/// How many threads plan a batch of audio chunks (8 Dec: planning on one thread kept the GPU waiting 93% of the time).
const AUDIO_LANES: usize = tunables::BATCH;
/// Plans audio chunks on one connection. Keeps the session view it captured through for the rest of the burst: a
/// view per chunk parsed the archive schema each time, a third of a chunk's planning (8 Dec).
struct AudioLane {
    root: PathBuf,
    view: Option<(String, crate::View)>,
}
impl ArchiveSource {
    pub fn new(root: &Path) -> Self { Self::with_params(root, tunables::current()) }
    pub fn with_params(root: &Path, params: Params) -> Self {
        ArchiveSource {
            root: root.to_owned(),
            params,
            frames: FrameReader::new(root),
            held: HashMap::new(),
            held_order: VecDeque::new(),
            held_bytes: 0,
            recent: HashMap::new(),
            audio: AudioLane { root: root.to_owned(), view: None },
            lanes: vec![],
        }
    }
    /// Hold a not-yet-embedded anchor frame (RGB8, `w`×`h`) the recorder already has in memory. Its fingerprint is
    /// taken from the full frame and the frame is kept at the model's size, so 64 anchors fit the 128 MB cap. The
    /// oldest held anchors go first when the count or byte cap is exceeded; those fall back to an archive decode.
    pub fn hold_anchor(&mut self, item_id: &str, rgb: Vec<u8>, w: u32, h: u32) {
        if w == 0 || h == 0 || rgb.len() != w as usize * h as usize * 3 || self.params.anchors_held == 0 {
            return;
        }
        let held = Held::of(&rgb, w, h);
        self.keep(item_id, held);
    }
    fn keep(&mut self, item_id: &str, held: Held) {
        self.unhold(item_id);
        self.held_bytes += held.bytes();
        self.held.insert(item_id.to_owned(), held);
        self.held_order.push_back(item_id.to_owned());
        while self.held.len() > self.params.anchors_held || (self.held_bytes > self.params.anchors_held_bytes && self.held.len() > 1) {
            let Some(old) = self.held_order.pop_front() else { break };
            if let Some(h) = self.held.remove(&old) {
                self.held_bytes -= h.bytes();
            }
        }
    }
    /// Anchors held in memory now.
    pub fn held(&self) -> usize { self.held.len() }
    /// Compressed video samples decoded so far (an archive decode happened).
    pub fn decoded_samples(&self) -> usize { self.frames.decoded }
    fn unhold(&mut self, item_id: &str) {
        if let Some(h) = self.held.remove(item_id) {
            self.held_bytes -= h.bytes();
            self.held_order.retain(|i| i != item_id);
        }
    }
    /// Drop held anchors whose item has its vector or no longer exists.
    fn purge_held(&mut self, db: &Connection) -> Result<()> {
        if self.held.is_empty() {
            return Ok(());
        }
        let ids: Vec<String> = self.held.keys().cloned().collect();
        let mut stmt = db.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM main.embed_vectors WHERE item_id=?1) OR NOT EXISTS(SELECT 1 FROM main.embed_items WHERE id=?1)",
        )?;
        for id in ids {
            if stmt.query_row([&id], |r| r.get::<_, bool>(0))? {
                self.unhold(&id);
            }
        }
        Ok(())
    }

    // -- screen spans ------------------------------------------------------------------------------------------
    fn plan_span(&mut self, db: &Connection, item: &Item) -> Result<Plan> {
        let anchor: Value = serde_json::from_str(item.anchor.as_deref().context("screen span without anchor")?)?;
        let segment = anchor["segment"].as_i64().context("span anchor segment")?;
        let host = anchor["host_ns"].as_u64().context("span anchor host_ns")?;
        let app = anchor["app"].as_str().map(str::to_owned);
        if let Some(plan) = old_screen_reuse(db, item.session, segment, host)? {
            self.unhold(&item.id);
            return Ok(plan);
        }
        self.purge_held(db)?;
        let mut decoded = None;
        let (fp_dhash, fp_grid, rgb, width, height) = match self.held.get(&item.id) {
            Some(h) => (h.dhash, h.grid.clone(), h.rgb.clone(), h.width, h.height),
            None => {
                let (rgb, w, h) = self
                    .frames
                    .rgb(item.session, segment, host)?
                    .with_context(|| format!("anchor frame of {} outside recorded coverage", item.id))?;
                let held = Held::of(&rgb, w, h);
                let out = (held.dhash, held.grid.clone(), held.rgb.clone(), held.width, held.height);
                decoded = Some(held);
                out
            }
        };
        let (bits, share, window) = (self.params.reuse_dhash_bits, self.params.reuse_grid_fraction, self.params.reuse_window.max(1));
        let (hit, pending) = {
            let recent = self.recent.entry(item.source.clone()).or_default();
            let mut gone = vec![];
            let mut pending = false;
            let mut hit = None;
            for fp in recent.iter().rev() {
                if fp.item == item.id || fp.app != app {
                    continue;
                }
                if (fp.dhash ^ fp_dhash).count_ones() > bits || grid_diff(&fp.grid, &fp_grid) >= share {
                    continue;
                }
                match origin(db, &fp.item)? {
                    Origin::Committed(vector_id) => {
                        hit = Some((vector_id, fp.item.clone()));
                        break;
                    }
                    Origin::Pending => pending = true,
                    Origin::Gone => gone.push(fp.item.clone()),
                }
            }
            recent.retain(|f| !gone.contains(&f.item));
            (hit, pending)
        };
        if let Some((vector_id, origin_item)) = hit {
            self.unhold(&item.id);
            return Ok(Plan::Reuse { vector_id, origin_item, input_span: None, shared_with_old: false });
        }
        if pending {
            // Resolved when that anchor's vector commits (or it retires, then this span embeds its own frame). A
            // frame decoded for this plan is held meanwhile, so the retry needs no second decode.
            if let Some(held) = decoded {
                self.keep(&item.id, held);
            }
            return Ok(Plan::Wait);
        }
        // Own frame: it joins the display's list of embedded anchors (a reuser never does: no chains).
        let recent = self.recent.entry(item.source.clone()).or_default();
        if !recent.iter().any(|f| f.item == item.id) {
            recent.push_back(Fingerprint { item: item.id.clone(), dhash: fp_dhash, grid: fp_grid, app });
            while recent.len() > window {
                recent.pop_front();
            }
        }
        Ok(Plan::Embed { input: Input { parts: vec![Media::Image { rgb, width, height }] }, input_span: None, words_missing: false })
    }

    // -- lines -------------------------------------------------------------------------------------------------
    fn plan_line(&mut self, db: &Connection, item: &Item) -> Result<Plan> {
        let anchor: Value = serde_json::from_str(item.anchor.as_deref().context("line without anchor")?)?;
        let utterance = anchor["utterance"].as_str().context("line anchor utterance")?;
        let session = anchor["session"].as_i64().unwrap_or(item.session);
        let row: Option<(String, String)> = db
            .query_row(
                "SELECT coalesce(words,'[]'),coalesce(text,'') FROM main.utterances WHERE session=?1 AND id=?2",
                params![session, utterance],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((words, fallback)) = row else { return Ok(Plan::Skip("utterance_gone")) };
        let words: Value = serde_json::from_str(&words).unwrap_or(Value::Null);
        let words = words.as_array().cloned().unwrap_or_default();
        let first = anchor["first_word"].as_u64().unwrap_or(0) as usize;
        let end = anchor["end_word"].as_u64().map_or(words.len(), |e| e as usize).min(words.len());
        // As today's quote: the timed words joined by spaces (bracketed action notes live only in `text`); a row
        // with no timed words falls back to its text, as today's projection does.
        let text = if words.is_empty() {
            fallback
        } else {
            ensure!(first < end, "line piece [{first},{end}) is empty");
            words[first..end].iter().filter_map(|w| w["text"].as_str()).collect::<Vec<_>>().join(" ")
        };
        ensure!(!text.trim().is_empty(), "line has no words");
        let whole = first == 0 && (words.is_empty() || end == words.len());
        let span = item.end_ns.unwrap_or(item.start_ns).saturating_sub(item.start_ns);
        if whole && span <= self.params.line_piece_max_ns && text.chars().count() <= self.params.line_piece_chars {
            let old = format!("{session}:text:utterance:{utterance}");
            if let Some(vector_id) = old_vector(db, &old, Some(&text))? {
                return Ok(Plan::Reuse { vector_id, origin_item: old, input_span: None, shared_with_old: true });
            }
        }
        Ok(Plan::Embed { input: Input::text(&text), input_span: None, words_missing: false })
    }

    // -- commands ----------------------------------------------------------------------------------------------
    fn plan_command(&mut self, db: &Connection, item: &Item) -> Result<Plan> {
        let anchor: Value = serde_json::from_str(item.anchor.as_deref().context("command without anchor")?)?;
        let evidence = anchor["evidence_id"].as_i64().context("command anchor evidence_id")?;
        let old = format!("{}:text:command:{evidence}", item.session);
        let c = timeline::find(db, &old)?.with_context(|| format!("command chunk {old} missing"))?;
        if let Some(vector_id) = old_vector(db, &old, None)? {
            return Ok(Plan::Reuse { vector_id, origin_item: old, input_span: None, shared_with_old: true });
        }
        Ok(Plan::Embed { input: command_input(&c), input_span: None, words_missing: false })
    }

    // -- audio chunks ------------------------------------------------------------------------------------------

}

impl AudioLane {
    fn plan_chunk(&mut self, db: &Connection, params: &Params, item: &Item) -> Result<Plan> {
        let end = item.end_ns.context("audio chunk still open")?;
        let anchor: Value = item.anchor.as_deref().map(serde_json::from_str::<Value>).transpose()?.unwrap_or(Value::Null);
        let session = anchor["session"].as_i64().unwrap_or(item.session);
        let mut source_ids: Vec<String> =
            anchor["source_ids"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_owned)).collect();
        if source_ids.is_empty() {
            source_ids.push(item.source.clone());
        }
        let rule = item.presence_rule.clone().unwrap_or_default();
        let sound_only = !rule.contains("words") && !rule.contains("vad");
        if sound_only && !params.sound_only {
            return Ok(Plan::Skip("sound_only_off"));
        }
        let mic = source_ids.iter().any(|s| source_kind(db, session, s).as_deref() == Some("InputDevice"))
            || (!source_ids.iter().any(|s| source_kind(db, session, s).is_some()) && (rule.contains("vad") || rule.contains("mic_gate")));
        let all = words_in(db, session, &source_ids, item.start_ns, end)?;
        if mic && !all.is_empty() && all.iter().all(|w| w.heimdall) {
            return Ok(Plan::Skip("heimdall"));
        }
        // Heimdall's own voice on a mic is its echo: its words never describe the chunk.
        let words: Vec<Word> = if mic { all.into_iter().filter(|w| !w.heimdall).collect() } else { all };
        if mic && !words.is_empty() && mic_bleed(db, item, session, &words, params.mic_bleed_share)? {
            return Ok(Plan::Skip("mic_bleed"));
        }
        let reason: Option<String> =
            db.query_row("SELECT reason FROM main.embed_queue WHERE item_id=?1", [&item.id], |r| r.get(0)).optional()?;
        let words_missing = reason.as_deref() == Some(super::queue::WATERMARK) && !watermark_passed(db, item, session, &source_ids, end)?;
        let text = if words_missing { String::new() } else { words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ") };
        if !words_missing && source_ids.len() == 1 {
            if let Some(plan) = whole_line_reuse(db, session, &source_ids[0], item.start_ns, end, &words, &text)? {
                return Ok(plan);
            }
        }
        let parts = self.chunk_audio(db, session, &source_ids, item, end)?;
        if parts.is_empty() {
            return Err(crate::embedding::NoCapturedAudio { chunk: item.id.clone(), source: item.source.clone(), start_ns: item.start_ns, end_ns: end }.into());
        }
        let mut input = Input::default();
        if !text.is_empty() {
            input.parts.push(Media::Text(text));
        }
        for (_, samples) in parts {
            input.parts.push(Media::Audio { samples: Arc::new(samples), rate: 16_000 });
        }
        Ok(Plan::Embed { input, input_span: None, words_missing })
    }
    /// The chunk's captured audio as mono 16 kHz parts, one per contiguous stretch (a gap, discontinuity, format
    /// or segment change ends a part; nothing is filled). Read under the compaction reader lock, as today.
    fn chunk_audio(&mut self, db: &Connection, session: i64, source_ids: &[String], item: &Item, end: u64) -> Result<Vec<(u64, Vec<f32>)>> {
        let name: String = db.query_row("SELECT name FROM main.sessions WHERE id=?1", [session], |r| r.get(0))?;
        let _reader = compact::reader_lock(&self.root)?;
        let start = item.start_ns;
        let mut out = vec![];
        for source in source_ids {
            if self.view.as_ref().is_none_or(|(n, _)| *n != name) {
                self.view = None;
                // Without a lock of its own: the reader lock above is held per chunk, as before, so tiering and
                // collection find their gaps between chunks (review of 0d9728f4: a view kept for a burst held it 5 s).
                self.view = Some((name.clone(), crate::View::session_locked(&self.root.join(&name))?));
            }
            let view = &self.view.as_ref().expect("view opened above").1;
            view.reset_capture()?;
            view.capture_span_while(source, start, end, &mut || true)?;
            let clip = timeline::Chunk {
                id: item.id.clone(),
                session,
                kind: "speech_audio".into(),
                role: "chunk".into(),
                source: source.clone(),
                start_ns: start,
                end_ns: end,
                start_wall_ns: item.start_wall_ns,
                end_wall_ns: item.end_wall_ns.unwrap_or(item.start_wall_ns),
                text: String::new(),
                details: Value::Null,
                tags: vec![],
                links: vec![],
                content_hash: String::new(),
                similarity: None,
                rerank: None,
            };
            let refs = timeline::audio_refs_from_view(&view, &clip)?;
            let mut cache = audio::ObjectCache::default();
            let (mut at, mut samples, mut format, mut segment, mut part_start) = (0u64, Vec::<f32>::new(), (16_000u32, 1u16), Value::Null, 0u64);
            let mut flush = |samples: &mut Vec<f32>, format: (u32, u16), part_start: u64| -> Result<()> {
                if !samples.is_empty() {
                    out.push((part_start, audio::mono_16k(samples, format.0, format.1)?));
                    samples.clear();
                }
                Ok(())
            };
            for reference in refs {
                let host = reference["host_ns"].as_u64().context("audio reference clock")?;
                let pcm = audio::read_block_cached(&view.db, reference["block_id"].as_i64().context("block id")?, &mut cache)?;
                let frames = pcm.samples.len() / pcm.channels.max(1) as usize;
                let a = start.max(host).max(at);
                let b = end.min(host + frames as u64 * S / pcm.rate.max(1) as u64);
                if b <= a {
                    continue;
                }
                let first = ((a - host) as u128 * pcm.rate as u128 / S as u128) as usize;
                let last = (((b - host) as u128 * pcm.rate as u128 / S as u128) as usize).min(frames);
                if first >= last {
                    continue;
                }
                if at != 0 && (host > at + 1_000_000 || format != (pcm.rate, pcm.channels) || segment != reference["segment"] || reference["discontinuity"] == true) {
                    flush(&mut samples, format, part_start)?;
                }
                if samples.is_empty() {
                    part_start = a;
                }
                format = (pcm.rate, pcm.channels);
                segment = reference["segment"].clone();
                samples.extend_from_slice(&pcm.samples[first * pcm.channels as usize..last * pcm.channels as usize]);
                at = b;
            }
            flush(&mut samples, format, part_start)?;
        }
        out.sort_by_key(|p| p.0);
        Ok(out)
    }
}

impl super::queue::Source for ArchiveSource {
    fn plan(&mut self, db: &Connection, item: &Item) -> Result<Plan> {
        match item.kind {
            Kind::ScreenSpan => self.plan_span(db, item),
            Kind::LineText => self.plan_line(db, item),
            Kind::CommandText => self.plan_command(db, item),
            Kind::AudioChunk => self.audio.plan_chunk(db, &self.params, item),
        }
    }
    /// A batch of audio chunks plans on `AUDIO_LANES` threads, each with its own read connection and view (every
    /// read is of committed rows; the plans are the ones one thread makes). Any other batch plans in order.
    fn plan_many(&mut self, db: &Connection, items: &[&Item]) -> Vec<Result<Plan>> {
        if items.len() < 2 || items.iter().any(|i| i.kind != Kind::AudioChunk) {
            return items.iter().map(|i| self.plan(db, i)).collect();
        }
        while self.lanes.len() < AUDIO_LANES.min(items.len()) {
            match crate::store::open(&self.root) {
                Ok(c) => self.lanes.push((c, AudioLane { root: self.root.clone(), view: None })),
                Err(_) => break,
            }
        }
        let n = self.lanes.len().min(items.len());
        if n < 2 {
            return items.iter().map(|i| self.plan(db, i)).collect();
        }
        let params = &self.params;
        let mut out: Vec<Option<Result<Plan>>> = (0..items.len()).map(|_| None).collect();
        std::thread::scope(|s| {
            let lanes: Vec<_> = self.lanes[..n]
                .iter_mut()
                .enumerate()
                .map(|(lane, (conn, audio))| {
                    std::thread::Builder::new().name("heimdall-embeddings-plan".into()).spawn_scoped(s, move || {
                        items.iter().enumerate().filter(|(i, _)| i % n == lane).map(|(i, item)| (i, audio.plan_chunk(conn, params, item))).collect::<Vec<_>>()
                    })
                })
                .collect();
            for lane in lanes.into_iter().flatten() {
                if let Ok(plans) = lane.join() {
                    for (i, plan) in plans { out[i] = Some(plan); }
                }
            }
        });
        out.into_iter().map(|p| p.unwrap_or_else(|| Err(anyhow::anyhow!("audio planning lane panicked")))).collect()
    }
    fn release(&mut self) {
        self.audio.view = None;
        self.lanes.clear();
    }
    /// The previous span of the same session and display, when it shows the same app (anchor JSON) and its vector
    /// has committed: the span a new candidate folds into.
    fn fold_target(&mut self, db: &Connection, item: &Item) -> Result<Option<(String, Vec<f32>)>> {
        if item.kind != Kind::ScreenSpan {
            return Ok(None);
        }
        let app = |anchor: Option<&str>| -> Option<String> {
            anchor.and_then(|a| serde_json::from_str::<Value>(a).ok()).and_then(|v| v["app"].as_str().map(str::to_owned))
        };
        let floor = format!("span:{}:", item.session);
        let prev: Option<(String, Option<String>)> = db
            // By primary key (`+kind` keeps the planner off `embed_items_time`: 47 ms a span with a temp sort, 8 Dec, against
            // 0.004 ms; the id prefix already names the kind).
            .prepare_cached(FOLD_PREV_SQL)?
            .query_row(params![item.id, floor, item.source], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let Some((prev, prev_anchor)) = prev else { return Ok(None) };
        if app(prev_anchor.as_deref()) != app(item.anchor.as_deref()) {
            return Ok(None);
        }
        let vector: Option<String> = db
            .query_row(
                "SELECT vector_id FROM main.embed_vectors WHERE item_id=?1 AND model_version=?2",
                params![prev, crate::embedding::MODEL_VERSION],
                |r| r.get(0),
            )
            .optional()?;
        let Some(vector) = vector else { return Ok(None) };
        Ok(Some((prev, super::vector_values(db, &vector)?)))
    }
}

/// Today's command input (`embedding::prepare_chunk`): the transcript, then the structured decision fields.
pub fn command_input(c: &timeline::Chunk) -> Input {
    let mut input = Input::default();
    if !c.text.is_empty() {
        input.parts.push(Media::Text(c.text.clone()));
    }
    let d = &c.details;
    let fields = json!({"phase":d["phase"],"phrase":d["candidate"]["phrase_guess"],"approved":d["approved"],"intent":d["intent"],"selection":d["selection"]});
    input.parts.push(Media::Text(format!("\n{fields}")));
    input
}

/// Today's vector of old chunk `chunk_id`, when it is current: the current model, the chunk's current content hash,
/// the blob present, and (when given) the chunk's stored text equal to `text`.
pub fn old_vector(db: &Connection, chunk_id: &str, text: Option<&str>) -> Result<Option<String>> {
    let row: Option<(String, String)> = db
        .prepare_cached(
            "SELECT e.vector_id,c.text FROM main.chunk_embeddings e JOIN main.timeline_chunks c ON c.id=e.chunk_id WHERE e.chunk_id=?1 AND e.model_id=?2 AND e.model_version=?3 AND e.content_hash=c.content_hash AND EXISTS(SELECT 1 FROM main.vectors v WHERE v.id=e.vector_id AND v.dimensions=?4)",
        )?
        .query_row(
            params![chunk_id, crate::embedding::MODEL_ID, crate::embedding::MODEL_VERSION, crate::embedding::DIMENSIONS as i64],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row.filter(|(_, stored)| text.is_none_or(|t| t == stored)).map(|(v, _)| v))
}

/// A history span whose anchor is an old screen state's representative frame, stored without a title (so today's
/// input was that frame alone), reuses the state's vector.
fn old_screen_reuse(db: &Connection, session: i64, segment: i64, host: u64) -> Result<Option<Plan>> {
    let target = json!({"segment":segment,"host_ns":host}).to_string();
    let rows: Vec<(String, String)> = db
        .prepare_cached("SELECT c.id,c.details FROM main.chunk_links l JOIN main.timeline_chunks c ON c.id=l.chunk_id WHERE l.relation='video_frame' AND l.target=?1 AND c.kind='screen' AND c.session=?2")?
        .query_map(params![target, session], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, details) in rows {
        let details: Value = serde_json::from_str(&details).unwrap_or(Value::Null);
        if details["window_title"].as_str().is_some_and(|t| !t.is_empty()) {
            continue;
        }
        let frames: i64 = db.query_row(
            "SELECT count(*) FROM main.chunk_links WHERE chunk_id=?1 AND relation IN ('image','video_frame')",
            [&id],
            |r| r.get(0),
        )?;
        if frames != 1 {
            continue;
        }
        if let Some(vector_id) = old_vector(db, &id, None)? {
            return Ok(Some(Plan::Reuse { vector_id, origin_item: id, input_span: None, shared_with_old: true }));
        }
    }
    Ok(None)
}

/// Where a fingerprint's anchor stands: its own vector committed, still queued, or gone (folded, forgotten,
/// retired, skipped).
fn origin(db: &Connection, item: &str) -> Result<Origin> {
    let v: Option<(String, String)> = db
        .query_row(
            "SELECT vector_id,origin_item FROM main.embed_vectors WHERE item_id=?1 AND model_version=?2",
            params![item, crate::embedding::MODEL_VERSION],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((vector, origin)) = v {
        return Ok(if origin == item { Origin::Committed(vector) } else { Origin::Gone });
    }
    let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM main.embed_items WHERE id=?1)", [item], |r| r.get(0))?;
    if !exists {
        return Ok(Origin::Gone);
    }
    let retired: Option<bool> =
        db.query_row("SELECT retired FROM main.embed_queue WHERE item_id=?1", [item], |r| r.get(0)).optional()?;
    Ok(match retired {
        Some(false) => Origin::Pending,
        _ => Origin::Gone,
    })
}

/// The capture kind of a source (`InputDevice`, `Process`, …) from its newest metadata in the session.
fn source_kind(db: &Connection, session: i64, source: &str) -> Option<String> {
    let meta: String = db
        .prepare_cached("SELECT s.metadata_json FROM main.sources s JOIN main.segments g ON s.segment=g.id WHERE g.session=?1 AND s.id=?2 ORDER BY s.added_ns DESC LIMIT 1")
        .ok()?
        .query_row(params![session, source], |r| r.get(0))
        .optional()
        .ok()??;
    let v: Value = serde_json::from_str(&meta).ok()?;
    v["kind"].as_object().and_then(|o| o.keys().next().cloned())
}

#[derive(Clone, Debug)]
struct Word {
    text: String,
    heimdall: bool,
    utterance: String,
    /// Index in the utterance's `words`.
    index: usize,
    /// The utterance's first word time (orders lines; words keep their line's order).
    line_start: u64,
}
/// Words of `source_ids` whose start falls in `[start, end)`: a word straddling a boundary belongs to the chunk
/// holding its start. Lines keep their own word order (2.9% of lines have backwards word times).
fn words_in(db: &Connection, session: i64, source_ids: &[String], start: u64, end: u64) -> Result<Vec<Word>> {
    let mut stmt = db.prepare_cached(
        "SELECT id,coalesce(source_id,''),coalesce(speaker,''),coalesce(words,'[]'),coalesce(end_ns,0) FROM main.utterances WHERE session=?1 AND start_ns>=?2 AND start_ns<?3",
    )?;
    let rows = stmt.query_map(
        params![session, start.saturating_sub(LINE_LOOKBACK_NS) as i64, end.saturating_add(LINE_SLACK_NS).min(i64::MAX as u64) as i64],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, i64>(4)?)),
    )?;
    let mut out = vec![];
    for row in rows {
        let (id, source, speaker, words, utterance_end) = row?;
        if !source_ids.iter().any(|s| *s == source) || (utterance_end.max(0) as u64).saturating_add(LINE_SLACK_NS) <= start {
            continue;
        }
        let words: Value = serde_json::from_str(&words).unwrap_or(Value::Null);
        let Some(words) = words.as_array() else { continue };
        let line_start = words.iter().filter_map(|w| w["start_ns"].as_u64()).min().unwrap_or(0);
        for (index, w) in words.iter().enumerate() {
            let (Some(text), Some(at)) = (w["text"].as_str(), w["start_ns"].as_u64()) else { continue };
            if at >= start && at < end {
                out.push(Word { text: text.to_owned(), heimdall: speaker == timeline::HEIMDALL_SPEAKER, utterance: id.clone(), index, line_start });
            }
        }
    }
    out.sort_by(|a, b| (a.line_start, &a.utterance, a.index).cmp(&(b.line_start, &b.utterance, b.index)));
    Ok(out)
}
fn norm(word: &str) -> String { word.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect() }
/// The span before a span on the same display, by primary key.
const FOLD_PREV_SQL: &str = "SELECT id,anchor FROM main.embed_items WHERE id<?1 AND id>?2 AND source=?3 AND +kind='screen_span' ORDER BY id DESC LIMIT 1";
/// Audio chunks overlapping a chunk, by primary-key range.
const BLEED_SQL: &str = "SELECT source,start_ns,end_ns,anchor FROM main.embed_items WHERE id>=?5 AND id<=?6 AND +kind='audio_chunk' AND session=?1 AND id<>?2 AND coalesce(end_wall_ns,?4)>?3 AND start_wall_ns<?4";
/// How far before a chunk's start an overlapping chunk may begin (chunks are at most 30 s; host and wall time drift
/// within a session is far below this).
const BLEED_MARGIN_NS: u64 = 120 * S;
/// Mic bleed: the mic chunk's words repeat an overlapping app chunk's words (share ≥ `share` of the mic words).
fn mic_bleed(db: &Connection, item: &Item, session: i64, words: &[Word], share: f32) -> Result<bool> {
    let mic: Vec<String> = words.iter().map(|w| norm(&w.text)).filter(|w| !w.is_empty()).collect();
    if mic.is_empty() {
        return Ok(false);
    }
    let end_wall = item.end_wall_ns.unwrap_or(u64::MAX).min(i64::MAX as u64);
    // Overlapping chunks start within `BLEED_MARGIN_NS` of this one (chunks are at most 30 s): an id range on the primary
    // key, the wall filter exact as before. Until 8 Dec the kind index scanned every audio chunk: 505 ms a mic chunk.
    let lo = super::chunk_id(session, "", item.start_ns.saturating_sub(BLEED_MARGIN_NS));
    let hi = super::chunk_id(session, "\u{10FFFF}", item.end_ns.unwrap_or(item.start_ns).saturating_add(BLEED_MARGIN_NS));
    let others: Vec<(String, u64, Option<i64>, Option<String>)> = db
        .prepare_cached(BLEED_SQL)?
        .query_map(params![session, item.id, item.start_wall_ns as i64, end_wall as i64, lo, hi], |r| {
            Ok((r.get(0)?, r.get::<_, i64>(1)? as u64, r.get(2)?, r.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    for (source, start, end, anchor) in others {
        let anchor: Value = anchor.as_deref().and_then(|a| serde_json::from_str(a).ok()).unwrap_or(Value::Null);
        let mut ids: Vec<String> = anchor["source_ids"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_owned)).collect();
        if ids.is_empty() {
            ids.push(source);
        }
        if ids.iter().any(|s| source_kind(db, session, s).as_deref() == Some("InputDevice")) {
            continue;
        }
        let end = end.map_or(u64::MAX, |e| e.max(0) as u64);
        let mut app: HashMap<String, usize> = HashMap::new();
        for w in words_in(db, session, &ids, start, end)? {
            *app.entry(norm(&w.text)).or_default() += 1;
        }
        let shared = mic
            .iter()
            .filter(|w| match app.get_mut(*w) {
                Some(n) if *n > 0 => {
                    *n -= 1;
                    true
                }
                _ => false,
            })
            .count();
        if shared as f32 >= share * mic.len() as f32 {
            return Ok(true);
        }
    }
    Ok(false)
}
/// The transcript has consumed the chunk: the persisted watermark passed its end, or a later line exists.
fn watermark_passed(db: &Connection, item: &Item, session: i64, source_ids: &[String], end: u64) -> Result<bool> {
    let mark: Option<i64> = db
        .query_row("SELECT host_ns FROM main.embed_watermark WHERE source=?1 AND session=?2", params![item.source, session], |r| r.get(0))
        .optional()?;
    if mark.is_some_and(|m| m.max(0) as u64 >= end) {
        return Ok(true);
    }
    let mut stmt = db.prepare_cached("SELECT coalesce(source_id,'') FROM main.utterances WHERE session=?1 AND start_ns>=?2 LIMIT 64")?;
    let later = stmt
        .query_map(params![session, end as i64], |r| r.get::<_, String>(0))?
        .filter_map(|s| s.ok())
        .any(|s| source_ids.contains(&s));
    Ok(later)
}
/// A chunk whose words are exactly one whole line and whose bounds are that line's within 0.5 s reuses today's
/// `speech_audio/utterance` vector (its input was that line's words then its audio), recording the real input span.
fn whole_line_reuse(db: &Connection, session: i64, source: &str, start: u64, end: u64, words: &[Word], text: &str) -> Result<Option<Plan>> {
    let Some(first) = words.first() else { return Ok(None) };
    if words.iter().any(|w| w.utterance != first.utterance) {
        return Ok(None);
    }
    let count: Option<String> =
        db.query_row("SELECT coalesce(words,'[]') FROM main.utterances WHERE session=?1 AND id=?2", params![session, first.utterance], |r| r.get(0)).optional()?;
    let total = count.and_then(|w| serde_json::from_str::<Value>(&w).ok()).and_then(|v| v.as_array().map(Vec::len)).unwrap_or(0);
    if total != words.len() {
        return Ok(None);
    }
    let old = format!("{session}:speech_audio:utterance:{}", first.utterance);
    let bounds: Option<(String, i64, i64)> = db
        .query_row("SELECT source,start_ns,end_ns FROM main.timeline_chunks WHERE id=?1", [&old], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let Some((old_source, s, e)) = bounds else { return Ok(None) };
    let (s, e) = (s.max(0) as u64, e.max(0) as u64);
    if old_source != source || s.abs_diff(start) > REUSE_TOLERANCE_NS || e.abs_diff(end) > REUSE_TOLERANCE_NS {
        return Ok(None);
    }
    Ok(old_vector(db, &old, Some(text))?.map(|vector_id| Plan::Reuse { vector_id, origin_item: old, input_span: Some((s, e)), shared_with_old: true }))
}

// ---------------------------------------------------------------------------------------------------------------
// Today's worker as a v2 embedder.

/// v2 over today's worker: in-memory media written to temporary files (PNG and `.f32`) for one request. Exists so
/// text works on today's build; the backfill and the `T_cut` flip refuse on it (`in_memory_media` is false). A
/// model-size frame passes the worker's resize unchanged (its target size of 960×624 is 960×624 and the taps at
/// scale 1 are the identity), so the pixels the model sees are the port's.
pub struct FileMediaAdapter<'a>(pub &'a mut crate::embedding::MlxEmbedder);
impl super::Embedder for FileMediaAdapter<'_> {
    fn runtime(&self) -> String {
        format!("{}; batch<={}; media=temp-files (PNG, f32)", crate::embedding::MODEL_VERSION, tunables::BATCH)
    }
    fn in_memory_media(&self) -> bool { false }
    fn batch_limit(&mut self, kind: Kind) -> usize {
        let shape = self.0.active_shape();
        match kind {
            Kind::AudioChunk => 1,
            // ANE vision runs 1 screen at a time (292 ms, fits 22 MB ANE SRAM); GPU bulk caps screens at 32 frames
            // (~57 MB uncompressed RGB, well below StdinReader.maxBlobBytes) while text/passages use full `rows` (128).
            Kind::ScreenSpan if shape.backend == crate::embedding_power::Backend::Ane => 1,
            Kind::ScreenSpan => shape.rows.min(32),
            _ => shape.rows,
        }
    }
    fn workload(&self) -> Option<crate::embedding_power::Workload> { Some(self.0.workload()) }
    fn bulk_allowed(&self) -> bool { self.0.ac_power() }
    fn set_bulk(&mut self, bulk: bool) {
        self.0.set_bulk(bulk);
    }
    fn embed_batch(&mut self, kind: Kind, inputs: &[Input], more: &mut dyn FnMut() -> bool) -> Vec<Result<Vec<f32>>> {
        let dir = match tempfile::tempdir() {
            Ok(d) => d,
            Err(e) => return inputs.iter().map(|_| Err(anyhow::anyhow!("embedding temp dir: {e}"))).collect(),
        };
        let items: Vec<Result<Vec<crate::embedding::Input>>> =
            inputs.iter().enumerate().map(|(i, input)| file_input(dir.path(), i, input).map(|x| vec![x])).collect();
        let out = if kind == Kind::AudioChunk && items.len() > 1 {
            items.into_iter().flat_map(|item| self.0.embed_inputs_many(vec![item], more)).collect()
        } else {
            self.0.embed_inputs_many(items, more)
        };
        drop(dir);
        out
    }
}
/// v2 over today's worker with media in memory (lane "media", 8 Dec): frames go as model-size RGB (`Part::Pixels`,
/// already resized by the bit-exact port), audio as mono 16 kHz samples (`Part::Pcm`), words as text, through the
/// worker's framed batch protocol. Nothing is written to disk, so the backfill and the `T_cut` flip may run.
pub struct MemoryMediaAdapter<'a>(pub &'a mut crate::embedding::MlxEmbedder);
impl super::Embedder for MemoryMediaAdapter<'_> {
    fn runtime(&self) -> String {
        crate::embedding::runtime(crate::embedding::WORKER_RUNTIME, tunables::BATCH, "memory")
    }
    fn in_memory_media(&self) -> bool { true }
    fn batch_limit(&mut self, kind: Kind) -> usize {
        let shape = self.0.active_shape();
        match kind {
            Kind::AudioChunk => 1,
            // ANE vision runs 1 screen at a time (292 ms, fits 22 MB ANE SRAM); GPU bulk caps screens at 32 frames
            // (~57 MB uncompressed RGB, well below StdinReader.maxBlobBytes) while text/passages use full `rows` (128).
            Kind::ScreenSpan if shape.backend == crate::embedding_power::Backend::Ane => 1,
            Kind::ScreenSpan => shape.rows.min(32),
            _ => shape.rows,
        }
    }
    fn workload(&self) -> Option<crate::embedding_power::Workload> { Some(self.0.workload()) }
    fn bulk_allowed(&self) -> bool { self.0.ac_power() }
    fn set_bulk(&mut self, bulk: bool) {
        self.0.set_bulk(bulk);
    }
    fn embed_batch(&mut self, kind: Kind, inputs: &[Input], more: &mut dyn FnMut() -> bool) -> Vec<Result<Vec<f32>>> {
        let items: Vec<Result<Vec<crate::embedding::Input>>> =
            inputs.iter().map(|input| memory_input(input).map(|x| vec![x]).context(super::queue::INPUT_FAULT)).collect();
        if kind == Kind::AudioChunk && items.len() > 1 {
            items.into_iter().flat_map(|item| self.0.embed_inputs_many(vec![item], more)).collect()
        } else {
            self.0.embed_inputs_many(items, more)
        }
    }
}
/// One v2 input as worker parts held in memory (the same bytes `file_input` writes to its files).
pub fn memory_input(input: &Input) -> Result<crate::embedding::Input> {
    use crate::embedding::Part;
    let mut parts = vec![];
    for part in &input.parts {
        match part {
            Media::Text(t) => parts.push(Part::Text { text: t.clone() }),
            Media::Image { rgb, width, height } => {
                let (w, h) = (*width as usize, *height as usize);
                ensure!(rgb.len() == w * h * 3, "v2 image geometry");
                // The size rule is not idempotent for some wide frames (2560×1080 → 1200×480 → 1248×480, review 8 Dec):
                // the file path's worker resized such a PNG a second time, so this does the same, bit for bit.
                if crate::embedding_media::target_size(w, h, crate::embedding_media::IMAGE_BUDGET) == (w, h) {
                    parts.push(Part::Pixels { width: w, height: h, rgb: rgb.clone() });
                } else {
                    parts.push(Part::frame(w, h, rgb)?);
                }
            }
            Media::Audio { samples, rate } => {
                let mono = if *rate == 16_000 { samples.clone() } else { Arc::new(audio::mono_16k(samples, *rate, 1)?) };
                parts.push(Part::Pcm { samples: mono });
            }
        }
    }
    ensure!(!parts.is_empty(), "empty v2 input");
    Ok(crate::embedding::Input { parts, query: false, weight: 1.0 })
}
fn file_input(dir: &Path, n: usize, input: &Input) -> Result<crate::embedding::Input> {
    use crate::embedding::Part;
    let mut parts = vec![];
    for (i, part) in input.parts.iter().enumerate() {
        match part {
            Media::Text(t) => parts.push(Part::Text { text: t.clone() }),
            Media::Image { rgb, width, height } => {
                let path = dir.join(format!("image-{n}-{i}.png"));
                let image = image::RgbImage::from_raw(*width, *height, rgb.to_vec()).context("v2 image geometry")?;
                image.save_with_format(&path, image::ImageFormat::Png)?;
                parts.push(Part::Image { path });
            }
            Media::Audio { samples, rate } => {
                let path = dir.join(format!("audio-{n}-{i}.f32"));
                let mono = if *rate == 16_000 { samples.to_vec() } else { audio::mono_16k(samples, *rate, 1)? };
                std::fs::write(&path, audio::pcm_bytes(&mono))?;
                parts.push(Part::Audio { path });
            }
        }
    }
    ensure!(!parts.is_empty(), "empty v2 input");
    Ok(crate::embedding::Input { parts, query: false, weight: 1.0 })
}

#[cfg(test)]
mod tests {
    use super::*;
    /// The app's v2 adapter: model-size frames go as pixels, audio as mono 16 kHz samples, words as text, all in
    /// memory; a frame not at the model's size is refused rather than sent for the worker to resize.
    #[test]
    fn memory_input_holds_media_in_memory_at_the_model_size() {
        use crate::embedding::Part;
        let rgb = Arc::new(vec![7u8; 960 * 624 * 3]);
        let audio = Arc::new(vec![0.25f32; 32_000]);
        let input = Input { parts: vec![Media::Text("hi".into()), Media::Image { rgb: rgb.clone(), width: 960, height: 624 }, Media::Audio { samples: audio.clone(), rate: 16_000 }] };
        let got = memory_input(&input).unwrap();
        assert!(matches!(&got.parts[0], Part::Text { text } if text == "hi"));
        assert!(matches!(&got.parts[1], Part::Pixels { width: 960, height: 624, rgb: r } if Arc::ptr_eq(r, &rgb)));
        assert!(matches!(&got.parts[2], Part::Pcm { samples } if Arc::ptr_eq(samples, &audio)));
        assert_eq!(crate::embedding::media_path(&[got]), "memory");
        let at48 = Input { parts: vec![Media::Audio { samples: Arc::new(vec![0.0; 48_000]), rate: 48_000 }] };
        assert!(matches!(&memory_input(&at48).unwrap().parts[0], Part::Pcm { samples } if samples.len() == 16_000));
        let bad = Input { parts: vec![Media::Image { rgb: Arc::new(vec![0; 10]), width: 960, height: 624 }] };
        assert!(memory_input(&bad).is_err());
        // An ultrawide frame's model size is not a fixed point of the size rule (2560×1080 → 1200×480 → 1248×480): it
        // is resized again, as the worker resized the file path's PNG, instead of refusing the item every turn.
        let (w, h) = model_size(2560, 1080);
        assert_eq!((w, h), (1200, 480));
        let wide = Input { parts: vec![Media::Image { rgb: Arc::new(vec![9; w as usize * h as usize * 3]), width: w, height: h }] };
        let again = crate::embedding_media::target_size(w as usize, h as usize, crate::embedding_media::IMAGE_BUDGET);
        assert_ne!(again, (w as usize, h as usize));
        assert!(matches!(&memory_input(&wide).unwrap().parts[0], Part::Pixels { width, height, rgb } if (*width, *height) == again && rgb.len() == again.0 * again.1 * 3));
    }
    /// The per-item reads of the backfill use the primary key, never the kind index with a temp sort (8 Dec: 47 ms a
    /// span and 505 ms a mic chunk on Toby's archive).
    #[test]
    fn per_item_reads_use_the_primary_key() {
        let t = tempfile::tempdir().unwrap();
        let db = crate::store::open(t.path()).unwrap();
        for sql in [FOLD_PREV_SQL, BLEED_SQL] {
            let n = (1..=9).filter(|i| sql.contains(&format!("?{i}"))).count();
            let args: Vec<i64> = (0..n as i64).collect();
            let plan: Vec<String> = db
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap()
                .query_map(rusqlite::params_from_iter(args.iter()), |r| r.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            assert!(plan.iter().all(|l| !l.contains("embed_items_time") && !l.contains("TEMP B-TREE")), "{plan:?}");
            assert!(plan.iter().any(|l| l.contains("PRIMARY KEY") || l.contains("sqlite_autoindex_embed_items")), "{plan:?}");
        }
    }
    /// The laned vertical pass gives the bytes one lane gave (any size, odd rows).
    #[test]
    fn the_laned_resize_is_bit_exact() {
        let (w, h) = (333u32, 217u32);
        let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        let got = resize_bicubic(&rgb, w, h, 97, 61);
        // Reference: the vertical pass by hand, one lane.
        let (cols, rows) = (weights(w as usize, 97), weights(h as usize, 61));
        let mut hz = vec![0u8; h as usize * 97 * 3];
        for y in 0..h as usize {
            for (x, (first, taps)) in cols.iter().enumerate() {
                let mut acc = [1i64 << 21; 3];
                let mut at = (y * w as usize + first) * 3;
                for t in taps { for c in 0..3 { acc[c] += rgb[at + c] as i64 * t; } at += 3; }
                for c in 0..3 { hz[(y * 97 + x) * 3 + c] = (acc[c] >> 22).clamp(0, 255) as u8; }
            }
        }
        let mut want = vec![0u8; 97 * 61 * 3];
        for (y, (first, taps)) in rows.iter().enumerate() {
            for x in 0..97 {
                let mut acc = [1i64 << 21; 3];
                let mut at = (first * 97 + x) * 3;
                for t in taps { for c in 0..3 { acc[c] += hz[at + c] as i64 * t; } at += 97 * 3; }
                for c in 0..3 { want[(y * 97 + x) * 3 + c] = (acc[c] >> 22).clamp(0, 255) as u8; }
            }
        }
        assert_eq!(got, want);
    }
    #[test]
    fn an_input_that_cannot_be_built_is_the_items_fault() {
        let bad = Input { parts: vec![Media::Image { rgb: Arc::new(vec![0; 10]), width: 960, height: 624 }] };
        let e = memory_input(&bad).context(super::super::queue::INPUT_FAULT).unwrap_err();
        assert!(super::super::queue::item_fault(&e));
    }
    #[test]
    fn target_size_matches_the_worker_rule() {
        assert_eq!(model_size(3456, 2234), (960, 624));
        // A model-size frame maps onto itself, so the file adapter's PNG passes the worker's resize unchanged.
        assert_eq!(model_size(960, 624), (960, 624));
        let w = weights(960, 960);
        assert!(w.iter().enumerate().all(|(i, (first, taps))| {
            let j = i - first;
            taps.iter().enumerate().all(|(k, t)| *t == if k == j { 1 << 22 } else { 0 })
        }));
    }
    #[test]
    fn fingerprints_are_stable() {
        let (w, h) = (64u32, 36u32);
        let rgb: Vec<u8> = (0..w * h).flat_map(|i| { let x = (i % w) as u8; [x * 4, x * 2, 255 - x * 4] }).collect();
        assert_eq!(dhash(&rgb, w, h), dhash(&rgb, w, h));
        assert_eq!(grid_diff(&grid(&rgb, w, h), &grid(&rgb, w, h)), 0.0);
        let inv: Vec<u8> = rgb.iter().map(|v| 255 - v).collect();
        assert!(grid_diff(&grid(&rgb, w, h), &grid(&inv, w, h)) > 0.5);
        assert!((dhash(&rgb, w, h) ^ dhash(&inv, w, h)).count_ones() > 16);
    }
}
