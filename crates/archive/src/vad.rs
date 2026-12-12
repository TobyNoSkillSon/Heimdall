//! Voice-detector (Silero) frames, stored one block per source per ~10 s instead of one evidence row per 32 ms frame
//! (bug notes 2026-12-08T00-06-09 item 1, 2026-12-07T23-41-40 item 1, 2026-12-07T23-44-24).
//!
//! Before: every frame was a `model_output` evidence row (four indexes) with its payload in `payloads`, whose key is
//! the SHA-256 of the body: two random-key B-trees per frame, about 21–24 KB of WAL for a 315-byte row, 94 rows a
//! second for three sources, then the same random pages again when `pack_evidence` moved them out a day later
//! (lab/ssd-review-1207/opus.md, fable.md: about 350–470 GB a day on the SSD).
//!
//! Now: the archive writer (`records::Writer`) holds each source's frames in memory and writes one `vad_blocks` row
//! per source per [`BLOCK_FRAMES`] frames (9.98 s): sequential `INTEGER PRIMARY KEY`, no payload row, no
//! `evidence_payload` entry. Every value of every frame is kept exactly:
//! - the probability as the exact `f32` Silero returned (the evidence row held that same `f32`, widened to f64 in
//!   JSON); f16 would have rounded it, and a reader could no longer get back the row it got before;
//! - the frame's input time (`start_ns`) and the record's `wall_ns`, both to the nanosecond;
//! - `utterance_start_ns` (null or a time) per frame, run-length coded;
//! - the source and the Silero generation (a block never mixes generations).
//!
//! The constant parts of the old payload (`end_ns` = start + 32 ms, rate, samples, context, the state note) and the
//! `utterance_ids` the listen hook derives from `utterance_start_ns` are rebuilt by [`record`], the one adapter every
//! reader uses. A frame goes into a block only if [`record`] rebuilds its record byte for byte (`frame_of`); anything
//! else (a future payload field, a NaN) is written as an evidence row exactly as before.
//!
//! `audio_activity` (the speech / non-speech runs compaction reads) is computed from the same frames with the same
//! rule as the per-frame code, in memory, and written once per block; `audio_activity_levels` adds each run's frame
//! count, peak and mean probability (the speech stretches' levels the bug note asks for).
//!
//! Old per-frame rows stay exactly as they are: they are never converted, moved or deleted, and readers see both forms
//! through [`record`] (`snapshot::View`, `Journal::records_between_wall`, `event_timeline`). Those readers first hand this
//! process's open blocks of their store to the writer ([`flush_open`]), so the newest frames are never missing.
use crate::Record;
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;
use std::collections::{BTreeMap, BinaryHeap, HashMap, VecDeque};

/// One Silero block: 512 samples at 16 kHz.
pub const FRAME_NS: u64 = 32_000_000;
/// Frames per stored block: 312 × 32 ms = 9.98 s.
pub const BLOCK_FRAMES: usize = 312;
/// A block's frames arrive within this much wall time; a stalled source's block is closed after it.
pub const MAX_WALL_SPAN_NS: u64 = 15_000_000_000;
/// Layout of `vad_blocks.data`: zstd of the frame columns (see `encode`).
pub const CODEC: &str = "silero-f32-v1";
/// The listen engine's note on Silero state, constant in every frame (`listen/src/engine.rs`).
const STATE: &str = "previous source/generation Silero state; zero on reset";
/// The speech level `audio_activity` splits runs at (compaction's non-speech ranges).
const ACTIVITY_SPEECH: f64 = 0.1;
/// Synthetic ids of frames read from blocks (readers that print an evidence id): far below every evidence id and the
/// `-rowid` ids `event_timeline` gives utterances.
const FRAME_ID_BASE: i64 = 1 << 52;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS vad_blocks(id INTEGER PRIMARY KEY, session INTEGER NOT NULL, source TEXT NOT NULL, generation INTEGER NOT NULL, start_ns INTEGER NOT NULL, frames INTEGER NOT NULL, wall_start_ns INTEGER NOT NULL, wall_end_ns INTEGER NOT NULL, codec TEXT NOT NULL, data BLOB NOT NULL);
CREATE INDEX IF NOT EXISTS vad_block_session ON vad_blocks(session, wall_start_ns);
CREATE INDEX IF NOT EXISTS vad_block_wall ON vad_blocks(wall_start_ns);
CREATE TABLE IF NOT EXISTS audio_activity_levels(session INTEGER NOT NULL, source TEXT NOT NULL, start_ns INTEGER NOT NULL, frames INTEGER NOT NULL, peak REAL NOT NULL, mean REAL NOT NULL, PRIMARY KEY(session, source, start_ns)) WITHOUT ROWID;
";

#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub start_ns: u64,
    pub wall_ns: u64,
    pub probability: f32,
    pub utterance_start_ns: Option<u64>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub source: String,
    pub generation: u64,
    pub frames: Vec<Frame>,
}
impl Block {
    fn wall_range(&self) -> (u64, u64) {
        let walls = self.frames.iter().map(|f| f.wall_ns);
        (walls.clone().min().unwrap_or(0), walls.max().unwrap_or(0))
    }
}

/// The JSON bytes of a frame's payload, exactly as the evidence row stored them (`serde_json::to_vec` of the listen
/// engine's value).
pub fn payload_bytes(source: &str, generation: u64, f: &Frame) -> Vec<u8> {
    serde_json::to_vec(&json!({"model":"silero","input":{"source":source,"start_ns":f.start_ns,"end_ns":f.start_ns.wrapping_add(FRAME_NS),"rate":16000,"samples":512,"context_samples":64,"state":STATE},"generation":generation,"probability":f.probability,"utterance_start_ns":f.utterance_start_ns}))
        .expect("a frame payload serializes")
}
/// The record a stored frame stands for, exactly as a reader got it from its evidence row: the listen engine's record
/// (`listen/src/engine.rs` `push_source`, `app/src/pipeline/mod.rs` `install_listen_evidence`) with its payload parsed
/// from the stored bytes, as the row's reader parsed it (without serde_json's `float_roundtrip` a parse can move a
/// probability by one f64 ulp; the same parse of the same bytes gives the same value). Every reader of block frames
/// goes through this.
pub fn record(source: &str, generation: u64, f: &Frame) -> Record {
    Record {
        kind: "model_output".into(),
        source: source.into(),
        utterance_ids: f.utterance_start_ns.map(|s| vec![format!("listen:{source}:{s}")]).unwrap_or_default(),
        host_ns: f.start_ns,
        wall_ns: f.wall_ns,
        payload: serde_json::from_slice(&payload_bytes(source, generation, f)).expect("a frame payload parses"),
    }
}
/// The frame (and its generation) of a Silero `model_output` record as it is handed to the archive, only when the
/// block form gives back the same record: the same utterance ids and host time, and payload bytes equal byte for byte
/// to what its evidence row would have stored. Otherwise `None` and the record is stored as an evidence row as before.
pub fn frame_of(r: &Record) -> Option<(u64, Frame)> {
    if r.kind != "model_output" || r.payload["model"] != "silero" {
        return None;
    }
    let p = &r.payload;
    let generation = p["generation"].as_u64()?;
    let probability = p["probability"].as_f64()?;
    let utterance_start_ns = match &p["utterance_start_ns"] {
        serde_json::Value::Null => None,
        v => Some(v.as_u64()?),
    };
    let frame = Frame { start_ns: p["input"]["start_ns"].as_u64()?, wall_ns: r.wall_ns, probability: probability as f32, utterance_start_ns };
    let ids = frame.utterance_start_ns.map(|s| vec![format!("listen:{}:{s}", r.source)]).unwrap_or_default();
    let same = ids == r.utterance_ids && frame.start_ns == r.host_ns && payload_bytes(&r.source, generation, &frame) == serde_json::to_vec(p).ok()?;
    same.then_some((generation, frame))
}

fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}
fn zigzag(out: &mut Vec<u8>, v: u64) {
    let v = v as i64;
    varint(out, ((v << 1) ^ (v >> 63)) as u64);
}
struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}
impl Reader<'_> {
    fn byte(&mut self) -> Result<u8> {
        let b = *self.data.get(self.at).context("VAD block truncated")?;
        self.at += 1;
        Ok(b)
    }
    fn varint(&mut self) -> Result<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.byte()?;
            v |= ((b & 0x7f) as u64) << shift;
            if b < 0x80 {
                return Ok(v);
            }
        }
        bail!("VAD block varint too long")
    }
    fn zigzag(&mut self) -> Result<u64> {
        let v = self.varint()?;
        Ok(((v >> 1) as i64 ^ -((v & 1) as i64)) as u64)
    }
}

/// `data` of a block: zstd of [version 1, n, the n probabilities as little-endian f32 split into four byte planes,
/// start times (first, then the difference from the previous start + 32 ms, zigzag), wall times (first, then the
/// difference from the previous, zigzag), utterance runs (count, then each: length, 0 = null or 1 + the time)].
/// Every difference wraps, so any u64 values round-trip.
pub fn encode(b: &Block) -> Result<Vec<u8>> {
    let n = b.frames.len();
    ensure!(n > 0, "empty VAD block");
    let mut raw = Vec::with_capacity(8 + n * 8);
    raw.push(1u8);
    varint(&mut raw, n as u64);
    let bits: Vec<[u8; 4]> = b.frames.iter().map(|f| f.probability.to_le_bytes()).collect();
    for plane in 0..4 {
        raw.extend(bits.iter().map(|x| x[plane]));
    }
    let mut prev = None;
    for f in &b.frames {
        match prev {
            None => varint(&mut raw, f.start_ns),
            Some(p) => zigzag(&mut raw, f.start_ns.wrapping_sub(u64::wrapping_add(p, FRAME_NS))),
        }
        prev = Some(f.start_ns);
    }
    let mut prev = None;
    for f in &b.frames {
        match prev {
            None => varint(&mut raw, f.wall_ns),
            Some(p) => zigzag(&mut raw, f.wall_ns.wrapping_sub(p)),
        }
        prev = Some(f.wall_ns);
    }
    let mut runs: Vec<(u64, Option<u64>)> = vec![];
    for f in &b.frames {
        match runs.last_mut() {
            Some((len, v)) if *v == f.utterance_start_ns => *len += 1,
            _ => runs.push((1, f.utterance_start_ns)),
        }
    }
    varint(&mut raw, runs.len() as u64);
    for (len, v) in runs {
        varint(&mut raw, len);
        match v {
            None => raw.push(0),
            Some(v) => {
                raw.push(1);
                varint(&mut raw, v);
            }
        }
    }
    Ok(zstd::bulk::compress(&raw, 3)?)
}
pub fn decode(source: &str, generation: u64, frames: usize, codec: &str, data: &[u8]) -> Result<Block> {
    ensure!(codec == CODEC, "unknown VAD block codec {codec}");
    ensure!((1..=65_536).contains(&frames), "VAD block frame count {frames}");
    let raw = zstd::bulk::decompress(data, 32 + frames * 40)?;
    let mut r = Reader { data: &raw, at: 0 };
    ensure!(r.byte()? == 1, "VAD block layout");
    let n = r.varint()? as usize;
    ensure!(n == frames, "VAD block holds {n} frames, catalogue says {frames}");
    ensure!(raw.len() >= r.at + 4 * n, "VAD block truncated");
    let planes = &raw[r.at..r.at + 4 * n];
    r.at += 4 * n;
    let probability: Vec<f32> = (0..n).map(|i| f32::from_le_bytes([planes[i], planes[n + i], planes[2 * n + i], planes[3 * n + i]])).collect();
    let mut start = Vec::with_capacity(n);
    for i in 0..n {
        start.push(if i == 0 { r.varint()? } else { u64::wrapping_add(start[i - 1], FRAME_NS).wrapping_add(r.zigzag()?) });
    }
    let mut wall = Vec::with_capacity(n);
    for i in 0..n {
        wall.push(if i == 0 { r.varint()? } else { u64::wrapping_add(wall[i - 1], r.zigzag()?) });
    }
    let mut utterance = Vec::with_capacity(n);
    for _ in 0..r.varint()? {
        let len = r.varint()? as usize;
        let v = match r.byte()? {
            0 => None,
            1 => Some(r.varint()?),
            t => bail!("VAD block utterance tag {t}"),
        };
        ensure!(utterance.len() + len <= n, "VAD block utterance runs overrun");
        utterance.extend(std::iter::repeat_n(v, len));
    }
    ensure!(utterance.len() == n && r.at == raw.len(), "VAD block geometry");
    let frames = (0..n)
        .map(|i| Frame { start_ns: start[i], wall_ns: wall[i], probability: probability[i], utterance_start_ns: utterance[i] })
        .collect();
    Ok(Block { source: source.into(), generation, frames })
}

/// Writes one block and its `audio_activity` runs inside the caller's transaction (a writer job).
pub(crate) fn insert_block(db: &Connection, session: i64, b: &Block) -> Result<()> {
    let data = encode(b)?;
    let (wall_start, wall_end) = b.wall_range();
    db.prepare_cached("INSERT INTO main.vad_blocks(session,source,generation,start_ns,frames,wall_start_ns,wall_end_ns,codec,data) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)")?
        .execute(params![session, b.source, b.generation as i64, b.frames[0].start_ns as i64, b.frames.len() as i64, wall_start as i64, wall_end as i64, CODEC, data])?;
    activity(db, session, &b.source, b.frames.iter().map(|f| (f.start_ns, f.start_ns.wrapping_add(FRAME_NS), f.probability as f64)))
}

/// One `audio_activity` run as the per-frame code kept it, plus its levels while they are known from its first frame.
#[derive(Clone, Copy)]
struct Run {
    end: u64,
    speech: bool,
    levels: Option<(u64, f64, f64)>,
    dirty: bool,
}
/// `audio_activity` for a sequence of frames (start, end, probability) of one source, by the rule of the per-frame code
/// before 8 Dec (a frame extends the run with the greatest start when it has the same class and starts within 62.5 µs
/// of that run's end, else `INSERT OR REPLACE`s a new run at its start), computed in memory and written once: the table
/// ends exactly as it would have frame by frame. Levels (`audio_activity_levels`: frames, peak, mean probability) are
/// kept for runs whose first frame came through here; a run begun before this build has none.
pub(crate) fn activity(db: &Connection, session: i64, source: &str, frames: impl Iterator<Item = (u64, u64, f64)>) -> Result<()> {
    let mut runs: BTreeMap<u64, Run> = BTreeMap::new();
    let prior: Option<(i64, i64, bool)> = db
        .prepare_cached("SELECT start_ns,end_ns,speech FROM main.audio_activity WHERE session=?1 AND source=?2 ORDER BY start_ns DESC LIMIT 1")?
        .query_row(params![session, source], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    if let Some((a, b, speech)) = prior {
        let levels: Option<(i64, f64, f64)> = db
            .prepare_cached("SELECT frames,peak,mean FROM main.audio_activity_levels WHERE session=?1 AND source=?2 AND start_ns=?3")?
            .query_row(params![session, source, a], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()?;
        let levels = levels.map(|(n, peak, mean)| (n as u64, peak, mean * n as f64));
        runs.insert(a as u64, Run { end: b as u64, speech, levels, dirty: false });
    }
    for (start, end, p) in frames {
        if !p.is_finite() || end <= start {
            continue;
        }
        let speech = p >= ACTIVITY_SPEECH;
        if let Some((_, run)) = runs.iter_mut().next_back().filter(|(_, run)| run.speech == speech && start.abs_diff(run.end) <= 62_500) {
            run.end = end;
            run.dirty = true;
            if let Some((n, peak, sum)) = &mut run.levels {
                *n += 1;
                *peak = peak.max(p);
                *sum += p;
            }
            continue;
        }
        runs.insert(start, Run { end, speech, levels: Some((1, p, p)), dirty: true });
    }
    for (start, run) in runs.into_iter().filter(|(_, r)| r.dirty) {
        db.prepare_cached("INSERT OR REPLACE INTO main.audio_activity VALUES(?1,?2,?3,?4,?5)")?
            .execute(params![session, source, start as i64, run.end as i64, run.speech])?;
        match run.levels {
            Some((n, peak, sum)) => db
                .prepare_cached("INSERT OR REPLACE INTO main.audio_activity_levels VALUES(?1,?2,?3,?4,?5,?6)")?
                .execute(params![session, source, start as i64, n as i64, peak, sum / n as f64])?,
            None => db
                .prepare_cached("DELETE FROM main.audio_activity_levels WHERE session=?1 AND source=?2 AND start_ns=?3")?
                .execute(params![session, source, start as i64])?,
        };
    }
    Ok(())
}

/// The synthetic id of frame `index` of block `block`, for readers that print an evidence id.
pub fn frame_id(block: i64, index: usize) -> i64 {
    -(FRAME_ID_BASE + block * 1024 + index as i64)
}
/// The block of a synthetic frame id.
pub fn frame_block(id: i64) -> Option<i64> {
    let x = id.checked_neg()?.checked_sub(FRAME_ID_BASE)?;
    (x >= 0).then_some(x / 1024)
}
pub(crate) fn has_blocks(db: &Connection) -> Result<bool> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='vad_blocks')", [], |r| r.get(0))?)
}
fn decode_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<(i64, Result<Block>)> {
    let (id, source, generation, frames, codec, data): (i64, String, i64, i64, String, Vec<u8>) =
        (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?);
    Ok((id, decode(&source, generation as u64, frames as usize, &codec, &data)))
}
const COLUMNS: &str = "id,source,generation,frames,codec,data";
/// A frame read from a block: synthetic id, session, source, generation, the frame.
pub type StoredFrame = (i64, i64, String, u64, Frame);
/// Frames of blocks of `session` (every session when `None`) with wall time in `[from, to]`, ordered by wall time (each
/// block's frames in their own order).
pub fn frames_between(db: &Connection, session: Option<i64>, from: u64, to: u64) -> Result<Vec<StoredFrame>> {
    if !has_blocks(db)? {
        return Ok(vec![]);
    }
    let lower = from.saturating_sub(MAX_WALL_SPAN_NS) as i64;
    let sql = format!(
        "SELECT {COLUMNS},session FROM main.vad_blocks WHERE (?1 IS NULL OR session=?1) AND wall_start_ns>=?2 AND wall_start_ns<=?3 AND wall_end_ns>=?4 ORDER BY wall_start_ns,id"
    );
    let blocks: Vec<(i64, i64, Result<Block>)> = db
        .prepare(&sql)?
        .query_map(params![session, lower, to.min(i64::MAX as u64) as i64, from.min(i64::MAX as u64) as i64], |r| {
            let (id, block) = decode_row(r)?;
            Ok((id, r.get(6)?, block))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = vec![];
    for (id, session, block) in blocks {
        let block = block?;
        for (i, f) in block.frames.iter().enumerate() {
            if f.wall_ns >= from && f.wall_ns <= to {
                out.push((f.wall_ns, id, i, session, block.source.clone(), block.generation, f.clone()));
            }
        }
    }
    out.sort_by_key(|(wall, id, i, ..)| (*wall, *id, *i));
    Ok(out.into_iter().map(|(_, id, i, session, source, generation, f)| (frame_id(id, i), session, source, generation, f)).collect())
}
/// `frames_between` as (synthetic id, session, record).
pub fn records_between(db: &Connection, session: Option<i64>, from: u64, to: u64) -> Result<Vec<(i64, i64, Record)>> {
    Ok(frames_between(db, session, from, to)?.into_iter().map(|(id, session, source, generation, f)| (id, session, record(&source, generation, &f))).collect())
}

/// A session's block frames in wall-time order, read a page of blocks at a time (a day of three sources is millions
/// of frames): each block's frames keep their order, blocks are merged by their current frame's wall time.
pub struct Frames {
    session: i64,
    /// Frames at or before this wall time are skipped (a resumed scan).
    after_wall: Option<u64>,
    /// Keyset position of the last block fetched: (wall_start_ns, id).
    next_key: (i64, i64),
    fetched_all: bool,
    waiting: VecDeque<(i64, u64, Block)>,
    open: HashMap<i64, (Block, usize)>,
    heap: BinaryHeap<std::cmp::Reverse<(u64, i64)>>,
    present: bool,
}
impl Frames {
    pub fn new(db: &Connection, session: i64, after_wall: Option<u64>) -> Result<Self> {
        Ok(Self {
            session,
            after_wall,
            next_key: (i64::MIN, i64::MIN),
            fetched_all: false,
            waiting: VecDeque::new(),
            open: HashMap::new(),
            heap: BinaryHeap::new(),
            present: has_blocks(db)?,
        })
    }
    fn fetch(&mut self, db: &Connection) -> Result<()> {
        if self.fetched_all || !self.present || !self.waiting.is_empty() {
            return Ok(());
        }
        let sql = format!(
            "SELECT {COLUMNS},wall_start_ns FROM main.vad_blocks WHERE session=?1 AND (wall_start_ns,id)>(?2,?3) ORDER BY wall_start_ns,id LIMIT 64"
        );
        let rows: Vec<(i64, i64, Result<Block>)> = db
            .prepare_cached(&sql)?
            .query_map(params![self.session, self.next_key.0, self.next_key.1], |r| {
                let (id, block) = decode_row(r)?;
                Ok((id, r.get::<_, i64>(6)?, block))
            })?
            .collect::<rusqlite::Result<_>>()?;
        if rows.len() < 64 {
            self.fetched_all = true;
        }
        for (id, wall, block) in rows {
            self.next_key = (wall, id);
            self.waiting.push_back((id, wall as u64, block?));
        }
        Ok(())
    }
    /// Opens every waiting block that may hold a frame before the open frontier.
    fn settle(&mut self, db: &Connection) -> Result<()> {
        loop {
            self.fetch(db)?;
            let Some((_, wall_start, _)) = self.waiting.front() else { return Ok(()) };
            if self.heap.peek().is_some_and(|std::cmp::Reverse((top, _))| *wall_start > *top) {
                return Ok(());
            }
            let (id, _, block) = self.waiting.pop_front().unwrap();
            self.heap.push(std::cmp::Reverse((block.frames[0].wall_ns, id)));
            self.open.insert(id, (block, 0));
        }
    }
    /// The next frame whose wall time is before `before` (all remaining ones when `None`).
    pub fn next_before(&mut self, db: &Connection, before: Option<u64>) -> Result<Option<(i64, Record)>> {
        loop {
            self.settle(db)?;
            let Some(std::cmp::Reverse((wall, id))) = self.heap.peek().copied() else { return Ok(None) };
            if before.is_some_and(|b| wall >= b) {
                return Ok(None);
            }
            self.heap.pop();
            let (block, at) = self.open.get_mut(&id).unwrap();
            let i = *at;
            let out = record(&block.source, block.generation, &block.frames[i]);
            *at += 1;
            if *at < block.frames.len() {
                self.heap.push(std::cmp::Reverse((block.frames[*at].wall_ns, id)));
            } else {
                self.open.remove(&id);
            }
            if self.after_wall.is_some_and(|a| out.wall_ns <= a) {
                continue;
            }
            return Ok(Some((frame_id(id, i), out)));
        }
    }
}

/// The writer's frames not yet stored, one open block per source (`records::Writer`). Frames reach the index when
/// their block fills (9.98 s), closes (a new generation, a stalled source) or the writer flushes or drops; a crash
/// loses at most the open blocks, about 10 s of each source's frame values (the audio itself is unaffected).
pub(crate) struct Batcher {
    open: std::sync::Mutex<HashMap<String, Block>>,
    queue: crate::live::Queue,
    session: i64,
    drops: std::sync::Arc<std::sync::atomic::AtomicU64>,
    backlog: usize,
}
impl Batcher {
    pub(crate) fn new(queue: crate::live::Queue, session: i64, drops: std::sync::Arc<std::sync::atomic::AtomicU64>, backlog: usize) -> Self {
        Self { open: Default::default(), queue, session, drops, backlog }
    }
    /// Adds a frame to its source's block. Closed blocks are handed to the writer under the lock, so one source's blocks
    /// reach it in order even when a `flush` runs at the same time (`activity` needs a source's frames in order).
    pub(crate) fn push(&self, source: &str, generation: u64, frame: Frame) {
        let now = frame.wall_ns;
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(b) = open.get(source) {
            // A block's wall times stay within `MAX_WALL_SPAN_NS` of each other, also when the clock steps back: the
            // wall-window readers look that far back for blocks that reach into their window.
            let (first, last) = b.wall_range();
            if b.generation != generation || b.frames.len() >= BLOCK_FRAMES || now.max(last) - now.min(first) > MAX_WALL_SPAN_NS {
                let closed = open.remove(source).unwrap();
                self.submit(closed);
            }
        }
        open.entry(source.to_owned())
            .or_insert_with(|| Block { source: source.to_owned(), generation, frames: Vec::with_capacity(BLOCK_FRAMES) })
            .frames
            .push(frame);
        for b in Self::stale(&mut open, now) {
            self.submit(b);
        }
    }
    /// Closes blocks of sources that stopped sending (another record's wall time `now`).
    pub(crate) fn close_stale(&self, now: u64) {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        for b in Self::stale(&mut open, now) {
            self.submit(b);
        }
    }
    fn stale(open: &mut HashMap<String, Block>, now: u64) -> Vec<Block> {
        let old: Vec<String> = open.iter().filter(|(_, b)| now.saturating_sub(b.wall_range().0) > MAX_WALL_SPAN_NS).map(|(s, _)| s.clone()).collect();
        old.into_iter().filter_map(|s| open.remove(&s)).collect()
    }
    /// Hands every open block to the writer.
    pub(crate) fn flush(&self) {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        for (_, b) in open.drain() {
            self.submit(b);
        }
    }
    /// Hands a closed block to the writer (never waits: a note).
    fn submit(&self, block: Block) {
        use std::sync::atomic::Ordering;
        let n = block.frames.len() as u64;
        if self.queue.notes() >= self.backlog {
            self.drops.fetch_add(n, Ordering::Relaxed);
            crate::live::lost_write();
            return;
        }
        let session = self.session;
        if self.queue.enqueue(move |db| insert_block(db, session, &block)).is_err() {
            self.drops.fetch_add(n, Ordering::Relaxed);
            crate::live::lost_write();
        }
    }
}
/// Every live batcher of this process, by its store (canonical root): readers flush them first (`flush_open`).
type Registry = std::sync::Mutex<Vec<(std::path::PathBuf, std::sync::Weak<Batcher>)>>;
fn batchers() -> &'static Registry {
    static OPEN: std::sync::OnceLock<Registry> = std::sync::OnceLock::new();
    OPEN.get_or_init(Default::default)
}
fn canonical(root: &std::path::Path) -> std::path::PathBuf {
    root.canonicalize().unwrap_or_else(|_| root.to_path_buf())
}
/// Makes `batcher` (a writer's, on store `root`) reachable from readers of that store in this process.
pub(crate) fn register(root: &std::path::Path, batcher: &std::sync::Arc<Batcher>) {
    let mut all = batchers().lock().unwrap_or_else(|e| e.into_inner());
    all.retain(|(_, b)| b.strong_count() > 0);
    all.push((canonical(root), std::sync::Arc::downgrade(batcher)));
}
/// Hands every open block of store `root` held in this process to its writer, then waits for the writer (at most
/// `wait`): a reader that runs right after an event (a bug note's window) sees the newest frames, not only those whose
/// ~10 s block had closed. Never called on the writer's thread (a job cannot wait for the writer). True when settled.
pub fn flush_open(root: &std::path::Path, wait: std::time::Duration) -> bool {
    if crate::live::on_writer() {
        return false;
    }
    let key = canonical(root);
    let open: Vec<std::sync::Arc<Batcher>> =
        batchers().lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|(r, _)| *r == key).filter_map(|(_, b)| b.upgrade()).collect();
    if open.is_empty() {
        return true;
    }
    for b in &open {
        b.flush();
    }
    drop(open);
    crate::live::settle(root, wait)
}
impl Drop for Batcher {
    fn drop(&mut self) {
        self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn frame(i: u64, p: f32, utt: Option<u64>) -> Frame {
        Frame { start_ns: 5_000_000_000 + i * FRAME_NS, wall_ns: 1_765_000_000_000_000_000 + i * 31_999_917 + (i % 3) * 7, probability: p, utterance_start_ns: utt }
    }
    #[test]
    fn a_block_round_trips_every_value_exactly() {
        let mut frames: Vec<Frame> = (0..BLOCK_FRAMES as u64)
            .map(|i| frame(i, (i as f32 * 0.618_034).fract() * if i % 7 == 0 { 1e-6 } else { 1.0 }, (i > 40 && i < 200).then_some(4_900_000_000)))
            .collect();
        // Odd values: a non-contiguous start, a wall clock that steps back, extreme probabilities.
        frames[10].start_ns += 62_500;
        frames[20].wall_ns -= 3_000_000_000;
        frames[30].probability = f32::MIN_POSITIVE;
        frames[31].probability = 0.999_999_9;
        frames[32].probability = 0.0;
        let block = Block { source: "mic:test".into(), generation: 7, frames };
        let data = encode(&block).unwrap();
        let back = decode("mic:test", 7, BLOCK_FRAMES, CODEC, &data).unwrap();
        assert_eq!(back, block);
        for (a, b) in back.frames.iter().zip(&block.frames) {
            assert_eq!(a.probability.to_bits(), b.probability.to_bits());
        }
        assert!(data.len() < BLOCK_FRAMES * 6, "{} bytes for {BLOCK_FRAMES} frames", data.len());
    }
    #[test]
    fn only_records_the_adapter_rebuilds_byte_for_byte_go_into_blocks() {
        let f = frame(3, 0.42, Some(4_900_000_000));
        let r = record("mic:test", 2, &f);
        assert_eq!(frame_of(&r), Some((2, f.clone())));
        let mut extra = r.clone();
        extra.payload["new_field"] = json!(1);
        assert_eq!(frame_of(&extra), None);
        let mut ids = r.clone();
        ids.utterance_ids.clear();
        assert_eq!(frame_of(&ids), None);
        let mut wide = r.clone();
        wide.payload["probability"] = json!(0.1f64); // not an f32 value
        assert_eq!(frame_of(&wide), None);
        let mut end = r.clone();
        end.payload["input"]["end_ns"] = json!(f.start_ns + 1);
        assert_eq!(frame_of(&end), None);
        let mut parakeet = r;
        parakeet.payload["model"] = json!("parakeet");
        assert_eq!(frame_of(&parakeet), None);
    }
}
