//! The v2 projection (SPEC §1, §4): archive rows → v2 items + queue rows, live after `T_cut` and history before it.
//!
//! The archive is the source of truth ("Archive first, v2 derived"): items are projected from committed rows, never
//! from hooks in the capture threads.
//! - Lines and pieces from `utterances` (finals), commands from `command_decision` evidence (history: today's
//!   `text/command` timeline rows, which hold the same payload and also cover evidence already packed cold).
//! - Screen spans from `video_segments` + `video_screen_events` + `video_gaps` through `cut::SpanCutter`.
//! - Audio chunks from presence runs (`presence::Presence`) per stable source, cut by `cut::StreamCutter` (live) or
//!   `cut::chunk_cuts` (history, the same rule).
//!
//! Live (`project_live`, every few seconds on the embedding thread): cursors in `embed_v2_state` under `live_cursor:`
//! (utterance rowid, evidence id, block id, one JSON state per display stream and per stable audio source). History
//! (`project_history`, Night B step B1): one `history_cursor` JSON, sliced reads (≤ 512 rows a statement, a statement
//! over 5 s aborts and the step resumes next call). Ids are deterministic and every insert is `INSERT OR IGNORE`, so
//! any replay writes nothing new. Write transactions hold at most `WRITE_ROWS` rows.
//!
//! The seam: content belongs to the side of `T_cut` (wall ns) it starts on; a line belongs to the side holding its first
//! word; spans and runs crossing `T_cut` are cut there (history clips at `T_cut`, live starts at it).
//!
//! Item states: line/command `ready`; live chunk `open` while it is the held piece, `cut` once fixed (queued
//! `watermark`); span `open` until its end is written once, then `closed`; history chunks `ready`.
use super::cut::{self, clamped, is_cut_jump, line_pieces, line_qualifies, text_of, words_of, ScreenObs, SpanCutter, SpanEvent, StreamCutter};
use super::presence::{self, Presence, Stable, HEIMDALL_APP};
use super::queue::{self, Writer};
use super::{params as v2params, state, FrameProbe, Item, Kind, Params};
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

const S: u64 = 1_000_000_000;
/// A live audio source with no new block for this long (wall) has stopped: its open run closes at its last block.
pub const SOURCE_IDLE_NS: u64 = 30 * S;
/// Live per-call bounds (a call with more waiting returns `done=false`).
const LIVE_ROWS: usize = v2params::SLICE_ROWS;
const LIVE_BLOCKS: usize = v2params::WRITE_ROWS;
const LIVE_SEGMENTS: usize = 64;
/// History screen slice: segments per read.
const HISTORY_SEGMENTS: usize = 64;
/// History chunk windows (host ns) per stable source.
const HISTORY_WINDOW_NS: u64 = 1_800 * S;

#[derive(Default, Debug, Clone, serde::Serialize)]
pub struct ProjectStats {
    pub spans: u64,
    pub chunks: u64,
    pub lines: u64,
    pub pieces: u64,
    pub commands: u64,
    pub closed: u64,
    pub done: bool,
}
impl ProjectStats {
    fn add(&mut self, o: &ProjectStats) {
        self.spans += o.spans;
        self.chunks += o.chunks;
        self.lines += o.lines;
        self.pieces += o.pieces;
        self.commands += o.commands;
        self.closed += o.closed;
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Writes

#[derive(Clone, Copy, Debug)]
enum Count {
    Span,
    Chunk,
    Line,
    Piece,
    Command,
    None,
}
#[derive(Clone, Debug)]
enum Op {
    Insert(Item, Count),
    /// Close an open item once: its end (and, for chunks, its final `embed_key`) is written.
    Close { id: String, end_ns: u64, end_wall_ns: u64, key: Option<String>, state: &'static str },
    Enqueue { id: String, ready: u64, reason: &'static str },
    Link { chunk: String, line: String },
    MarkReady { id: String, now: u64 },
    RequeueWords { id: String, now: u64 },
    State { key: String, value: Option<String> },
    Watermark { source: String, session: i64, host_ns: u64 },
}
fn apply(db: &Connection, op: &Op, t: &mut ProjectStats) -> Result<()> {
    match op {
        Op::Insert(item, count) => {
            if item.insert(db)? {
                match count {
                    Count::Span => t.spans += 1,
                    Count::Chunk => t.chunks += 1,
                    Count::Line => t.lines += 1,
                    Count::Piece => t.pieces += 1,
                    Count::Command => t.commands += 1,
                    Count::None => {}
                }
            }
        }
        Op::Close { id, end_ns, end_wall_ns, key, state } => {
            let n = db.execute(
                "UPDATE main.embed_items SET end_ns=?2,end_wall_ns=?3,state=?4,embed_key=coalesce(?5,embed_key) WHERE id=?1 AND state='open'",
                params![id, *end_ns as i64, *end_wall_ns as i64, state, key],
            )?;
            t.closed += n as u64;
        }
        Op::Enqueue { id, ready, reason } => queue::enqueue(db, id, *ready, reason)?,
        Op::Link { chunk, line } => {
            db.execute("INSERT OR IGNORE INTO main.embed_item_lines(item_id,line_id) VALUES(?1,?2)", params![chunk, line])?;
        }
        Op::MarkReady { id, now } => queue::mark_ready(db, id, *now)?,
        Op::RequeueWords { id, now } => queue::requeue_words(db, id, *now)?,
        Op::State { key, value } => match value {
            Some(v) => state::set(db, key, v)?,
            None => state::clear(db, key)?,
        },
        Op::Watermark { source, session, host_ns } => {
            db.execute(
                "INSERT INTO main.embed_watermark(source,session,host_ns) VALUES(?1,?2,?3) ON CONFLICT(source) DO UPDATE SET session=excluded.session,host_ns=excluded.host_ns",
                params![source, session, *host_ns as i64],
            )?;
        }
    }
    Ok(())
}
/// The write buffer: flushed through the writer in transactions of at most `WRITE_ROWS` rows.
struct Out<'a> {
    writer: &'a dyn Writer,
    ops: Vec<Op>,
    stats: ProjectStats,
}
impl<'a> Out<'a> {
    fn new(writer: &'a dyn Writer) -> Self { Out { writer, ops: vec![], stats: ProjectStats::default() } }
    fn push(&mut self, op: Op) -> Result<()> {
        self.ops.push(op);
        if self.ops.len() >= v2params::WRITE_ROWS {
            self.flush()?;
        }
        Ok(())
    }
    fn flush(&mut self) -> Result<()> {
        if self.ops.is_empty() {
            return Ok(());
        }
        let ops = std::mem::take(&mut self.ops);
        let tally = Arc::new(Mutex::new(ProjectStats::default()));
        let shared = tally.clone();
        self.writer.write(Box::new(move |db| {
            let mut t = ProjectStats::default();
            for op in &ops {
                apply(db, op, &mut t)?;
            }
            *shared.lock().unwrap() = t;
            Ok(())
        }))?;
        let t = tally.lock().unwrap().clone();
        self.stats.add(&t);
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Time

/// Wall ns of host instant `host_ns` (SPEC §1 "Time"): for `display:<n>`, that display's nearest video segment start at
/// or before it; for an audio source (capture id or stable source), the nearest block of that source at or before it
/// (each block's own wall stamp), unless a capture segment origin or a video segment start lies nearer (the clock pair
/// after a sleep). Falls back to the session's nearest clock pair (`timeline::wall_at`).
pub fn wall_at(db: &Connection, session: i64, source_or_display: &str, host_ns: u64) -> Result<Option<u64>> {
    Walls::default().at(db, session, source_or_display, host_ns)
}
#[derive(Default)]
struct Walls {
    raw: HashMap<(i64, String), Vec<String>>,
    segments: HashMap<i64, Vec<i64>>,
}
impl Walls {
    fn at(&mut self, db: &Connection, session: i64, source: &str, host: u64) -> Result<Option<u64>> {
        if let Some(d) = source.strip_prefix("display:") {
            let d: i64 = d.parse().unwrap_or(-1);
            let pair: Option<(i64, i64)> = db
                .prepare_cached("SELECT wall_ns,start_ns FROM main.video_segments WHERE session=?1 AND display=?2 AND start_ns<=?3 AND wall_ns>0 ORDER BY start_ns DESC LIMIT 1")?
                .query_row(params![session, d, host as i64], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            if let Some((w, h)) = pair {
                return Ok(Some((w as u64).saturating_add(host.saturating_sub(h as u64))));
            }
            return crate::timeline::wall_at(db, session, host);
        }
        let key = (session, source.to_owned());
        if !self.raw.contains_key(&key) {
            let raw = presence::raw_sources(db, session, source)?;
            self.raw.insert(key.clone(), raw);
        }
        if let std::collections::hash_map::Entry::Vacant(e) = self.segments.entry(session) {
            let segs: Vec<i64> = db.prepare_cached("SELECT id FROM main.segments WHERE session=?1")?.query_map([session], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            e.insert(segs);
        }
        let mut best: Option<(u64, u64)> = None; // (host, wall)
        for seg in &self.segments[&session] {
            for raw in &self.raw[&key] {
                let pair: Option<(i64, i64)> = db
                    .prepare_cached("SELECT host_ns,wall_ns FROM main.blocks WHERE segment=?1 AND source_id=?2 AND host_ns<=?3 ORDER BY host_ns DESC LIMIT 1")?
                    .query_row(params![seg, raw, host as i64], |r| Ok((r.get(0)?, r.get(1)?)))
                    .optional()?;
                if let Some((h, w)) = pair {
                    if best.is_none_or(|b| h as u64 > b.0) {
                        best = Some((h as u64, w as u64));
                    }
                }
            }
        }
        // A clock pair nearer than the nearest block (a capture or video segment that began after it) wins.
        let pair: Option<(i64, i64)> = db.query_row(
            "SELECT host,wall FROM (SELECT host_origin_ns AS host,wall_unix_ns AS wall FROM main.segments WHERE session=?1 AND host_origin_ns<=?2 UNION ALL SELECT start_ns,wall_ns FROM main.video_segments WHERE session=?1 AND start_ns<=?2 AND wall_ns>0) ORDER BY host DESC LIMIT 1",
            params![session, host as i64],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional()?;
        if let Some((h, w)) = pair {
            if best.is_none_or(|b| h as u64 > b.0) {
                best = Some((h as u64, w as u64));
            }
        }
        Ok(best.map(|(h, w)| w.saturating_add(host.saturating_sub(h))))
    }
}
/// The host instant of wall `t_cut` in a stretch whose clock offset is `wall − host` at (host, wall).
fn host_at(host: u64, wall: u64, t_cut: u64) -> u64 { (host as i128 + t_cut as i128 - wall as i128).max(0) as u64 }

// ---------------------------------------------------------------------------------------------------------------
// Lines

struct Utt {
    rowid: i64,
    session: i64,
    id: String,
    source_id: String,
    end: i64,
    wall_ms: i64,
    words: String,
}
fn read_utts(db: &Connection, after: i64, limit: usize) -> Result<Vec<Utt>> {
    Ok(db
        .prepare_cached("SELECT rowid,session,id,coalesce(source_id,''),coalesce(end_ns,start_ns,0),coalesce(wall_ms,0),coalesce(words,'[]') FROM main.utterances WHERE rowid>?1 ORDER BY rowid LIMIT ?2")?
        .query_map(params![after, limit as i64], |r| {
            Ok(Utt { rowid: r.get(0)?, session: r.get(1)?, id: r.get(2)?, source_id: r.get(3)?, end: r.get(4)?, wall_ms: r.get(5)?, words: r.get(6)? })
        })?
        .collect::<rusqlite::Result<_>>()?)
}
/// Wall ns of a host instant of an utterance: its `wall_ms` is the wall time its speech ended (`end_ns`), so a late
/// batch keeps the time it was said; a row without one uses the source's clock pair.
fn utt_wall(db: &Connection, walls: &mut Walls, u: &Utt, host: u64) -> Result<u64> {
    if u.wall_ms > 0 {
        return Ok((u.wall_ms as i128 * 1_000_000 - u.end as i128 + host as i128).max(0) as u64);
    }
    Ok(walls.at(db, u.session, &u.source_id, host)?.unwrap_or(0))
}
#[derive(Clone, Copy, PartialEq)]
enum Side {
    Live,
    History,
}
impl Side {
    fn holds(self, wall: u64, t_cut: u64) -> bool {
        match self {
            Side::Live => wall >= t_cut,
            Side::History => wall < t_cut,
        }
    }
}
/// Items of one final: one per piece, all on the side of `T_cut` holding the line's first word. Returns the newest word
/// end (for the watermark) when the line has words.
#[allow(clippy::too_many_arguments)]
fn line_ops(db: &Connection, walls: &mut Walls, stable: &mut Stable, u: &Utt, side: Side, t_cut: u64, now: u64, reason: &'static str, p: &Params, out: &mut Out) -> Result<Option<u64>> {
    let words = words_of(&u.words);
    if words.is_empty() {
        return Ok(None);
    }
    let t = clamped(&words);
    let last_end = t.last().map(|x| x.1);
    if !line_qualifies(&words, p) {
        return Ok(last_end);
    }
    let first_wall = utt_wall(db, walls, u, t[0].0)?;
    if !side.holds(first_wall, t_cut) {
        return Ok(last_end);
    }
    let pieces = line_pieces(&words, p);
    let multi = pieces.len() > 1;
    let line_stable = stable.of(db, u.session, &u.source_id)?;
    for r in pieces {
        let (s, e) = (t[r.start].0, t[r.end - 1].1);
        let text = text_of(&words, r.clone());
        let id = super::line_id(u.session, &u.id, r.start, s);
        let item = Item {
            id: id.clone(),
            kind: Kind::LineText,
            session: u.session,
            source: u.source_id.clone(),
            start_ns: s,
            end_ns: Some(e),
            start_wall_ns: utt_wall(db, walls, u, s)?,
            end_wall_ns: Some(utt_wall(db, walls, u, e)?),
            anchor: Some(json!({"session":u.session,"utterance":u.id,"first_word":r.start,"end_word":r.end}).to_string()),
            title: None,
            presence_rule: None,
            words_missing: false,
            state: "ready".into(),
            embed_key: super::line_key(&u.id, r.start, &text),
        };
        out.push(Op::Insert(item, if multi { Count::Piece } else { Count::Line }))?;
        out.push(Op::Enqueue { id: id.clone(), ready: now, reason })?;
        if side == Side::Live {
            for chunk in chunks_holding(db, stable, u.session, &line_stable, s)? {
                out.push(Op::Link { chunk, line: id.clone() })?;
            }
        }
    }
    Ok(last_end)
}
/// Closed chunk items of `stable` in `session` holding host `h` (start ≤ h < end), by id range (ids sort by start).
fn chunks_holding(db: &Connection, stable: &mut Stable, session: i64, source: &str, h: u64) -> Result<Vec<String>> {
    let lo = super::item_id(Kind::AudioChunk, session, h.saturating_sub(60 * S), "");
    let hi = super::item_id(Kind::AudioChunk, session, h, "\u{10FFFF}");
    let rows: Vec<(String, String, i64, Option<i64>)> = db
        .prepare_cached("SELECT id,source,start_ns,end_ns FROM main.embed_items WHERE id>=?1 AND id<=?2 AND state<>'open'")?
        .query_map(params![lo, hi], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let _ = stable;
    Ok(rows
        .into_iter()
        .filter(|(_, src, s, e)| src == source && (*s as u64) <= h && e.is_some_and(|e| h < e as u64))
        .map(|(id, ..)| id)
        .collect())
}
/// Line items whose first word lies in `[s, e)` and whose utterance source maps to `source` (chunk → lines links).
fn lines_in(db: &Connection, stable: &mut Stable, session: i64, source: &str, s: u64, e: u64) -> Result<Vec<String>> {
    let lo = super::item_id(Kind::LineText, session, s, "");
    let hi = super::item_id(Kind::LineText, session, e, "");
    let rows: Vec<(String, String)> = db
        .prepare_cached("SELECT id,source FROM main.embed_items WHERE id>=?1 AND id<?2")?
        .query_map(params![lo, hi], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = vec![];
    for (id, src) in rows {
        if stable.of(db, session, &src)? == source {
            out.push(id);
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------------------------
// Commands

/// The text a command decision is embedded from, as today (`embedding.rs`): its transcript, then its structured fields.
pub fn command_text(payload: &Value) -> String {
    let transcript = payload["transcript"].as_str().unwrap_or("");
    let fields = json!({"phase":payload["phase"],"phrase":payload["candidate"]["phrase_guess"],"approved":payload["approved"],"intent":payload["intent"],"selection":payload["selection"]});
    format!("{transcript}\n{fields}")
}
#[allow(clippy::too_many_arguments)]
fn command_item(session: i64, evidence: i64, source: &str, start: u64, end: u64, start_wall: u64, text: &str) -> Item {
    let id = super::command_id(session, &evidence.to_string(), start);
    Item {
        id,
        kind: Kind::CommandText,
        session,
        source: source.to_owned(),
        start_ns: start,
        end_ns: Some(end),
        start_wall_ns: start_wall,
        end_wall_ns: Some(start_wall + (end - start)),
        anchor: Some(json!({"evidence_id": evidence}).to_string()),
        title: None,
        presence_rule: None,
        words_missing: false,
        state: "ready".into(),
        embed_key: super::command_key(&evidence.to_string(), text),
    }
}
/// A command decision's payload from its evidence row (hot body, or the chunk a packed body lives in).
fn evidence_payload(db: &Connection, root: &std::path::Path, payload_id: &str, dec: &mut zstd::bulk::Decompressor<'_>) -> Result<Value> {
    let row: Option<(i64, String, Vec<u8>)> = db
        .prepare_cached("SELECT raw_bytes,codec,data FROM main.payloads WHERE id=?1")?
        .query_row([payload_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let body = match row {
        Some((raw, codec, data)) => crate::records::payload_body(db, root, payload_id, raw.max(0) as usize, &codec, data, dec)?,
        None => crate::chunks::packed_body(db, root, payload_id)?,
    };
    Ok(serde_json::from_slice(&body)?)
}

// ---------------------------------------------------------------------------------------------------------------
// Screen streams (one display of one session)

#[derive(Clone, Debug)]
struct Seg {
    id: i64,
    session: i64,
    display: i64,
    start: u64,
    end: u64,
    wall: u64,
    closed: bool,
}
fn seg_row(r: &rusqlite::Row) -> rusqlite::Result<Seg> {
    Ok(Seg {
        id: r.get(0)?,
        session: r.get(1)?,
        display: r.get(2)?,
        start: r.get::<_, i64>(3)? as u64,
        end: r.get::<_, i64>(4)? as u64,
        wall: r.get::<_, i64>(5)? as u64,
        closed: r.get::<_, i64>(6)? != 0,
    })
}
const SEG_COLS: &str = "id,session,display,start_ns,end_ns,wall_ns,closed";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Stream {
    session: i64,
    display: i64,
    /// Last segment fed, its start/end/wall.
    seg: i64,
    seg_start: u64,
    seg_end: u64,
    seg_wall: u64,
    /// Events of `seg` up to this host ns are done.
    at: Option<u64>,
    cutter: SpanCutter,
    /// History: the stream reached `T_cut` (or live: the seam is set up).
    done: bool,
}
fn display_source(d: i64) -> String { format!("display:{d}") }
fn obs_of(seg: i64, host: u64, context: &str, change: &str) -> ScreenObs {
    let ctx: crate::timeline::recording::Context = serde_json::from_str(context).unwrap_or_default();
    let change: String = serde_json::from_str(change).unwrap_or_default();
    ScreenObs {
        segment: seg,
        host_ns: host,
        app: ctx.app,
        window_id: ctx.window_id.map(i64::from),
        title: Some(ctx.window_title).filter(|t| !t.is_empty()),
        // The detector re-baselines on every recorded change. A page load (title or window id) is recorded without a
        // grid comparison; it counts as a visual change (the fold check merges a span that looks the same).
        grid_changed: change != "unchanged",
        dhash: None,
    }
}
impl Stream {
    /// Feed segment `seg`'s events with host < `limit` (and the gaps among them), then tick to the covered end.
    /// Returns false when the segment's events did not fit one read (call again).
    #[allow(clippy::too_many_arguments)]
    fn feed<'p>(&mut self, db: &Connection, seg: &Seg, limit: u64, p: &Params, mut probe: Option<&mut (dyn FrameProbe + 'p)>, ev: &mut Vec<(SpanEvent, i64)>) -> Result<bool> {
        if self.seg != seg.id {
            if self.seg != 0 {
                // A capture break between segments (a hole, or the clocks disagreeing: a sleep) cuts; a plain rotation
                // does not.
                let prev_wall_end = self.seg_wall + self.seg_end.saturating_sub(self.seg_start);
                if seg.start > self.seg_end + p.jump_cut_ns || is_cut_jump(self.seg_end, prev_wall_end, seg.start.max(self.seg_end), seg.wall, p) {
                    for e in self.cutter.cut(self.seg_end, p) {
                        ev.push((e, self.seg));
                    }
                }
                for g in gaps(db, seg.session, seg.display, self.seg_end.saturating_sub(1), seg.start)? {
                    for e in self.cutter.cut(g.min(self.seg_end), p) {
                        ev.push((e, self.seg));
                    }
                }
            }
            self.session = seg.session;
            self.display = seg.display;
            self.seg = seg.id;
            self.seg_start = seg.start;
            self.seg_wall = seg.wall;
            self.at = None;
        }
        self.seg_end = seg.end;
        let after = self.at.map(|a| a as i64).unwrap_or(-1);
        let rows: Vec<(i64, String, String)> = db
            .prepare_cached("SELECT host_ns,context,change FROM main.video_screen_events WHERE segment=?1 AND host_ns>?2 AND host_ns<?3 ORDER BY host_ns LIMIT ?4")?
            .query_map(params![seg.id, after, limit.min(i64::MAX as u64) as i64, v2params::SLICE_ROWS as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let partial = rows.len() >= v2params::SLICE_ROWS;
        let upto = if partial { rows.last().map(|r| r.0 as u64).unwrap_or(0) } else { seg.end.min(limit) };
        let gap_list = gaps(db, seg.session, seg.display, self.at.unwrap_or(seg.start.saturating_sub(1)), upto)?;
        let mut gi = 0;
        for (host, context, change) in rows {
            let host = host as u64;
            while gi < gap_list.len() && gap_list[gi] <= host {
                for e in self.cutter.cut(gap_list[gi], p) {
                    ev.push((e, seg.id));
                }
                gi += 1;
            }
            let mut obs = obs_of(seg.id, host, &context, &change);
            if p.detector != v2params::Detector::Grid && obs.grid_changed {
                if let Some(pr) = probe.as_deref_mut() {
                    obs.dhash = pr.dhash(seg.session, seg.id, host)?;
                }
            }
            for e in self.cutter.observe(obs, p) {
                ev.push((e, seg.id));
            }
            self.at = Some(host);
        }
        for &g in &gap_list[gi..] {
            for e in self.cutter.cut(g, p) {
                ev.push((e, seg.id));
            }
        }
        if !partial {
            for e in self.cutter.tick(upto, p) {
                ev.push((e, seg.id));
            }
            if upto > 0 {
                self.at = Some(self.at.unwrap_or(0).max(upto.saturating_sub(1)));
            }
        }
        Ok(!partial)
    }
}
fn gaps(db: &Connection, session: i64, display: i64, after: u64, upto: u64) -> Result<Vec<u64>> {
    Ok(db
        .prepare_cached("SELECT host_ns FROM main.video_gaps WHERE session=?1 AND display=?2 AND host_ns>?3 AND host_ns<=?4 ORDER BY host_ns")?
        .query_map(params![session, display, after as i64, upto.min(i64::MAX as u64) as i64], |r| Ok(r.get::<_, i64>(0)? as u64))?
        .collect::<rusqlite::Result<_>>()?)
}
/// Write a span event: an open item (queued at once: its anchor is settled) or the one close of an open item.
fn span_ops(db: &Connection, walls: &mut Walls, session: i64, display: i64, e: SpanEvent, now: u64, reason: &'static str, out: &mut Out) -> Result<()> {
    let source = display_source(display);
    match e {
        SpanEvent::Open { anchor } => {
            let id = super::span_id(session, &source, anchor.host_ns);
            let wall = walls.at(db, session, &source, anchor.host_ns)?.unwrap_or(0);
            let item = Item {
                id: id.clone(),
                kind: Kind::ScreenSpan,
                session,
                source: source.clone(),
                start_ns: anchor.host_ns,
                end_ns: None,
                start_wall_ns: wall,
                end_wall_ns: None,
                anchor: Some(json!({"segment":anchor.segment,"host_ns":anchor.host_ns,"display":display,"app":anchor.app,"window_id":anchor.window_id}).to_string()),
                title: anchor.title.clone(),
                presence_rule: None,
                words_missing: false,
                state: "open".into(),
                embed_key: super::span_key(session, &source, anchor.segment, anchor.host_ns),
            };
            out.push(Op::Insert(item, Count::Span))?;
            out.push(Op::Enqueue { id, ready: now, reason })?;
        }
        SpanEvent::Close { anchor, end_ns } => {
            let id = super::span_id(session, &source, anchor.host_ns);
            let wall = walls.at(db, session, &source, end_ns)?.unwrap_or(0);
            out.push(Op::Close { id, end_ns, end_wall_ns: wall, key: None, state: "closed" })?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------
// Audio runs → chunks (one stable source of one session)

#[derive(Clone, Debug, Serialize, Deserialize)]
struct OpenRun {
    start: u64,
    rule: String,
    cutter: StreamCutter,
    /// The open run's newest end seen.
    seen: u64,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Track {
    session: i64,
    source: String,
    source_ids: Vec<String>,
    /// Live: capture segment, end host, offset (wall − host) and wall of the last block.
    segment: i64,
    last_end: u64,
    offset: i64,
    last_wall: u64,
    /// Presence consumed up to here (when no run is open).
    processed_to: u64,
    open: Option<OpenRun>,
    /// End of the newest closed run, the newest final's last word, the watermark (and when it was persisted).
    last_run_end: u64,
    last_final: u64,
    watermark: u64,
    wm_persisted_wall: u64,
    /// History: cut points (capture segment origins, gaps, source removals, listening boundaries), not persisted.
    #[serde(skip)]
    cuts: Vec<u64>,
}
/// How chunk items are written.
#[derive(Clone, Copy)]
struct ChunkMode {
    live: bool,
    now: u64,
    cap: u64,
}
impl Track {
    fn open_key(&self, start: u64) -> String { format!("chunk:{}:{}:{start}:open", self.session, self.source) }
    fn anchor(&self) -> String { json!({"session":self.session,"source_ids":self.source_ids}).to_string() }
    #[allow(clippy::too_many_arguments)]
    fn emit_closed(&self, db: &Connection, walls: &mut Walls, stable: &mut Stable, s: u64, e: u64, rule: &str, mode: ChunkMode, out: &mut Out) -> Result<()> {
        let id = super::chunk_id(self.session, &self.source, s);
        let key = super::chunk_key(self.session, &self.source, s, e);
        let sw = walls.at(db, self.session, &self.source, s)?.unwrap_or(0);
        let ew = walls.at(db, self.session, &self.source, e)?.map(|w| w.max(sw)).unwrap_or(sw + (e - s));
        let item = Item {
            id: id.clone(),
            kind: Kind::AudioChunk,
            session: self.session,
            source: self.source.clone(),
            start_ns: s,
            end_ns: Some(e),
            start_wall_ns: sw,
            end_wall_ns: Some(ew),
            anchor: Some(self.anchor()),
            title: None,
            presence_rule: Some(rule.to_owned()),
            words_missing: false,
            state: if mode.live { "cut" } else { "ready" }.into(),
            embed_key: key.clone(),
        };
        out.push(Op::Insert(item, Count::Chunk))?;
        if mode.live {
            out.push(Op::Close { id: id.clone(), end_ns: e, end_wall_ns: ew, key: Some(key), state: "cut" })?;
            out.push(Op::Enqueue { id: id.clone(), ready: mode.now.saturating_add(mode.cap), reason: queue::WATERMARK })?;
        } else {
            out.push(Op::Enqueue { id: id.clone(), ready: mode.now, reason: queue::BACKFILL })?;
        }
        for line in lines_in(db, stable, self.session, &self.source, s, e)? {
            out.push(Op::Link { chunk: id.clone(), line })?;
        }
        Ok(())
    }
    fn emit_open(&self, db: &Connection, walls: &mut Walls, s: u64, rule: &str, out: &mut Out) -> Result<()> {
        let sw = walls.at(db, self.session, &self.source, s)?.unwrap_or(0);
        let item = Item {
            id: super::chunk_id(self.session, &self.source, s),
            kind: Kind::AudioChunk,
            session: self.session,
            source: self.source.clone(),
            start_ns: s,
            end_ns: None,
            start_wall_ns: sw,
            end_wall_ns: None,
            anchor: Some(self.anchor()),
            title: None,
            presence_rule: Some(rule.to_owned()),
            words_missing: false,
            state: "open".into(),
            // Provisional until the one close writes the final key; an open item is never queued or embedded.
            embed_key: self.open_key(s),
        };
        out.push(Op::Insert(item, Count::None))
    }
    /// Close the open run at `end`.
    fn finish(&mut self, db: &Connection, walls: &mut Walls, stable: &mut Stable, end: u64, p: &Params, mode: ChunkMode, out: &mut Out) -> Result<()> {
        if let Some(mut o) = self.open.take() {
            let end = end.max(o.cutter.fixed_to());
            if end.saturating_sub(o.start) < p.presence_min_ns && o.cutter.fixed_to() == o.start {
                // Never reached the minimum: nothing was written for it.
            } else {
                for (s, e) in o.cutter.finish(end, p) {
                    self.emit_closed(db, walls, stable, s, e, &o.rule, mode, out)?;
                }
            }
            self.last_run_end = self.last_run_end.max(end);
            self.processed_to = self.processed_to.max(end);
        }
        Ok(())
    }
    /// Split runs at the cut points.
    fn split(&self, runs: Vec<presence::Run>, to: u64) -> Vec<(u64, u64, &'static str, bool)> {
        let mut out = vec![];
        for r in runs {
            let mut a = r.start_ns;
            for &c in self.cuts.iter().filter(|&&c| c > r.start_ns && c < r.end_ns) {
                out.push((a, c, r.rule, true));
                a = c;
            }
            out.push((a, r.end_ns, r.rule, r.end_ns < to));
        }
        out
    }
    /// Consume presence up to `to`: closed runs are cut and written; the open run advances (fixed chunks written, the
    /// held piece kept as an open item in live mode).
    #[allow(clippy::too_many_arguments)]
    fn step(&mut self, db: &Connection, presence: &mut dyn Presence, walls: &mut Walls, stable: &mut Stable, to: u64, p: &Params, mode: ChunkMode, out: &mut Out) -> Result<()> {
        let from = self.open.as_ref().map(|o| o.start).unwrap_or(self.processed_to);
        if to <= from {
            return Ok(());
        }
        let runs = presence.runs(db, self.session, &self.source, from, to)?;
        let runs = self.split(runs, to);
        let mut matched = self.open.is_none();
        for (start, end, rule, closed) in runs {
            let continues = !matched && self.open.as_ref().is_some_and(|o| start <= o.start + p.word_gap_split_ns && end >= o.cutter.fixed_to());
            if continues {
                matched = true;
                if closed {
                    self.open.as_mut().unwrap().seen = end;
                    self.finish(db, walls, stable, end, p, mode, out)?;
                } else {
                    let o = self.open.as_mut().unwrap();
                    o.seen = end;
                    let before = o.cutter.fixed_to();
                    let rule = o.rule.clone();
                    let fixed = o.cutter.advance(end, p);
                    let after = o.cutter.fixed_to();
                    for (s, e) in fixed {
                        self.emit_closed(db, walls, stable, s, e, &rule, mode, out)?;
                    }
                    if mode.live && after != before {
                        self.emit_open(db, walls, after, &rule, out)?;
                    }
                }
                continue;
            }
            if !matched {
                // The open run is gone from presence: it ended where it was last seen.
                let seen = self.open.as_ref().map(|o| o.seen).unwrap_or(0);
                self.finish(db, walls, stable, seen, p, mode, out)?;
                matched = true;
            }
            let start = start.max(self.processed_to);
            if end <= start {
                continue;
            }
            if closed {
                if end - start >= p.presence_min_ns {
                    for (s, e) in cut::chunk_cuts(start, end, p) {
                        self.emit_closed(db, walls, stable, s, e, rule, mode, out)?;
                    }
                    self.last_run_end = self.last_run_end.max(end);
                }
                self.processed_to = end;
            } else {
                let mut c = StreamCutter::new(start);
                if end - start < p.presence_min_ns {
                    // Too short so far: asked again from its start next time.
                    self.processed_to = start;
                    break;
                }
                let fixed = c.advance(end, p);
                for (s, e) in fixed {
                    self.emit_closed(db, walls, stable, s, e, rule, mode, out)?;
                }
                if mode.live {
                    self.emit_open(db, walls, c.fixed_to(), rule, out)?;
                }
                self.open = Some(OpenRun { start, rule: rule.to_owned(), cutter: c, seen: end });
            }
        }
        if !matched {
            let seen = self.open.as_ref().map(|o| o.seen).unwrap_or(0);
            self.finish(db, walls, stable, seen, p, mode, out)?;
        }
        if self.open.is_none() {
            self.processed_to = self.processed_to.max(to);
        }
        Ok(())
    }
}
fn track_key(session: i64, source: &str) -> String { format!("live_cursor:audio:{session}:{source}") }
fn load_prefixed<T: for<'de> Deserialize<'de>>(db: &Connection, prefix: &str) -> Result<BTreeMap<String, T>> {
    let rows: Vec<(String, String)> = db
        .prepare_cached("SELECT key,value FROM main.embed_v2_state WHERE key>=?1 AND key<?2")?
        .query_map(params![prefix, format!("{prefix}\u{10FFFF}")], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows.into_iter().filter_map(|(k, v)| serde_json::from_str(&v).ok().map(|t| (k, t))).collect())
}
fn get_num(db: &Connection, key: &str) -> Result<Option<i64>> { Ok(state::get(db, key)?.and_then(|v| v.parse().ok())) }

// ---------------------------------------------------------------------------------------------------------------
// Live

const LC_UTT: &str = "live_cursor:utterances";
const LC_EVIDENCE: &str = "live_cursor:evidence";
const LC_BLOCKS: &str = "live_cursor:blocks";
const LC_SEG_FROM: &str = "live_cursor:screen_from";
const LC_SCREEN: &str = "live_cursor:screen:";
const LC_AUDIO: &str = "live_cursor:audio:";

/// Project archive rows committed since the live cursors, only content at or after `T_cut`, into items and queue rows.
/// Called every few seconds by the app's embedding thread while `T_cut` is set. `presence` is the live presence (the VAD
/// lane's adapter); `probe` gives frame dHashes when the detector mode needs them. Returns `done=false` while rows
/// remain beyond this call's bounds.
pub fn project_live(db: &Connection, writer: &dyn Writer, t_cut: u64, now_wall: u64, presence: &mut dyn Presence, probe: Option<&mut dyn FrameProbe>) -> Result<ProjectStats> {
    let p = v2params::current();
    let mut out = Out::new(writer);
    let mut walls = Walls::default();
    let mut stable = Stable::default();
    let mut done = true;
    let mut finals: HashMap<(i64, String), u64> = HashMap::new();

    // Lines.
    let cursor = match get_num(db, LC_UTT)? {
        Some(c) => c,
        None => db
            .query_row("SELECT min(rowid) FROM main.utterances WHERE wall_ms>=?1", [(t_cut / 1_000_000) as i64 - 600_000], |r| r.get::<_, Option<i64>>(0))?
            .map(|r| r - 1)
            .unwrap_or_else(|| db.query_row("SELECT coalesce(max(rowid),0) FROM main.utterances", [], |r| r.get(0)).unwrap_or(0)),
    };
    let rows = read_utts(db, cursor, LIVE_ROWS)?;
    done &= rows.len() < LIVE_ROWS;
    let mut last = cursor;
    for u in &rows {
        if let Some(end) = line_ops(db, &mut walls, &mut stable, u, Side::Live, t_cut, now_wall, queue::READY, &p, &mut out)? {
            let key = (u.session, stable.of(db, u.session, &u.source_id)?);
            let f = finals.entry(key).or_default();
            *f = (*f).max(end);
        }
        last = u.rowid;
    }
    out.push(Op::State { key: LC_UTT.into(), value: Some(last.to_string()) })?;
    out.flush()?;

    // Commands.
    let cursor = match get_num(db, LC_EVIDENCE)? {
        Some(c) => c,
        None => db.query_row("SELECT coalesce(max(id),0) FROM main.evidence WHERE wall_ns<?1", [t_cut.saturating_sub(600 * S) as i64], |r| r.get(0))?,
    };
    let rows: Vec<(i64, i64, String, i64, i64, String)> = db
        .prepare_cached("SELECT id,session,source,host_ns,wall_ns,payload_id FROM main.evidence WHERE kind='command_decision' AND id>?1 ORDER BY id LIMIT ?2")?
        .query_map(params![cursor, LIVE_ROWS as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?
        .collect::<rusqlite::Result<_>>()?;
    done &= rows.len() < LIVE_ROWS;
    let mut last = cursor;
    if !rows.is_empty() {
        let root = crate::store::root_of(db)?;
        let mut dec = zstd::bulk::Decompressor::with_dictionary(crate::records::DICTIONARY)?;
        for (eid, session, source, host, wall, payload_id) in rows {
            last = eid;
            let payload = match evidence_payload(db, &root, &payload_id, &mut dec) {
                Ok(v) => v,
                Err(_) => continue,
            };
            let (host, wall) = (host as u64, wall as u64);
            let start = payload["phrase_start_ns"].as_u64().unwrap_or(host);
            let end = payload["decider_text"]["end_ns"].as_u64().unwrap_or(host).max(start);
            let start_wall = wall.saturating_sub(host.saturating_sub(start));
            if start_wall < t_cut {
                continue;
            }
            let text = command_text(&payload);
            let item = command_item(session, eid, &source, start, end, start_wall, &text);
            let id = item.id.clone();
            out.push(Op::Insert(item, Count::Command))?;
            out.push(Op::Enqueue { id, ready: now_wall, reason: queue::READY })?;
        }
    }
    out.push(Op::State { key: LC_EVIDENCE.into(), value: Some(last.to_string()) })?;
    out.flush()?;

    // Screen spans.
    done &= live_screen(db, &mut out, &mut walls, t_cut, now_wall, &p, probe)?;
    out.flush()?;

    // Audio chunks.
    done &= live_audio(db, &mut out, &mut walls, &mut stable, presence, t_cut, now_wall, &p, &finals)?;
    out.flush()?;
    let mut stats = out.stats.clone();
    stats.done = done;
    Ok(stats)
}

fn live_screen(db: &Connection, out: &mut Out, walls: &mut Walls, t_cut: u64, now: u64, p: &Params, mut probe: Option<&mut dyn FrameProbe>) -> Result<bool> {
    let from = match get_num(db, LC_SEG_FROM)? {
        Some(f) => f,
        None => db
            .query_row("SELECT min(id) FROM main.video_segments WHERE wall_ns+(end_ns-start_ns)>=?1", [t_cut as i64], |r| r.get::<_, Option<i64>>(0))?
            .unwrap_or_else(|| db.query_row("SELECT coalesce(max(id),0)+1 FROM main.video_segments", [], |r| r.get(0)).unwrap_or(1)),
    };
    let segs: Vec<Seg> = db
        .prepare_cached(&format!("SELECT {SEG_COLS} FROM main.video_segments WHERE id>=?1 ORDER BY id LIMIT ?2"))?
        .query_map(params![from, LIVE_SEGMENTS as i64], seg_row)?
        .collect::<rusqlite::Result<_>>()?;
    let mut done = segs.len() < LIVE_SEGMENTS;
    let mut streams: BTreeMap<String, Stream> = load_prefixed(db, LC_SCREEN)?;
    let mut touched: BTreeMap<String, ()> = BTreeMap::new();
    let mut newest: HashMap<String, i64> = HashMap::new();
    let mut resume: Option<i64> = None;
    for seg in &segs {
        let key = format!("{LC_SCREEN}{}:{}", seg.session, seg.display);
        newest.insert(key.clone(), seg.id);
        let s = streams.entry(key.clone()).or_default();
        if s.seg > seg.id {
            continue;
        }
        let mut ev = vec![];
        if !s.done {
            // First sight of this display since T_cut: the seam.
            s.done = true;
            s.session = seg.session;
            s.display = seg.display;
            let seg_wall_end = seg.wall + (seg.end - seg.start);
            if seg.wall <= t_cut && t_cut <= seg_wall_end.max(seg.wall) {
                let cut_host = host_at(seg.start, seg.wall, t_cut);
                let ctx: Option<(String, String)> = db
                    .prepare_cached("SELECT context,change FROM main.video_screen_events WHERE segment=?1 ORDER BY (host_ns<=?2) DESC, CASE WHEN host_ns<=?2 THEN -host_ns ELSE host_ns END LIMIT 1")?
                    .query_row(params![seg.id, cut_host as i64], |r| Ok((r.get(0)?, r.get(1)?)))
                    .optional()?;
                s.seg = seg.id;
                s.seg_start = seg.start;
                s.seg_end = seg.end;
                s.seg_wall = seg.wall;
                s.at = Some(cut_host);
                if let Some((c, _)) = ctx {
                    let mut obs = obs_of(seg.id, cut_host, &c, "\"unchanged\"");
                    obs.grid_changed = false;
                    for e in s.cutter.open_now(obs) {
                        ev.push((e, seg.id));
                    }
                }
            } else if seg_wall_end < t_cut {
                // Wholly before T_cut: history's.
                s.seg = seg.id;
                s.seg_start = seg.start;
                s.seg_end = seg.end;
                s.seg_wall = seg.wall;
                s.at = Some(seg.end);
                touched.insert(key.clone(), ());
                continue;
            }
        }
        let complete = s.feed(db, seg, u64::MAX, p, probe.as_deref_mut(), &mut ev)?;
        if !complete {
            done = false;
            resume = Some(seg.id);
        }
        // A closed last segment with nothing after it for a while: recording stopped; the open span ends there.
        let seg_wall_end = seg.wall + (seg.end - seg.start);
        if complete && seg.closed && now.saturating_sub(seg_wall_end) > 10 * S {
            let later: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM main.video_segments WHERE session=?1 AND display=?2 AND id>?3)", params![seg.session, seg.display, seg.id], |r| r.get(0))?;
            if !later {
                for e in s.cutter.cut(seg.end, p) {
                    ev.push((e, seg.id));
                }
            }
        }
        let (session, display) = (s.session, s.display);
        for (e, _) in ev {
            span_ops(db, walls, session, display, e, now, queue::READY, out)?;
        }
        touched.insert(key, ());
        if !complete {
            break;
        }
    }
    for key in touched.keys() {
        out.push(Op::State { key: key.clone(), value: Some(serde_json::to_string(&streams[key])?) })?;
    }
    // Next call starts at the oldest segment still growing (a stopped stream no longer holds the cursor back).
    let mut next = segs.last().map(|s| s.id + if done { 1 } else { 0 }).unwrap_or(from);
    for seg in &segs {
        if !seg.closed && newest.get(&format!("{LC_SCREEN}{}:{}", seg.session, seg.display)) == Some(&seg.id) {
            next = next.min(seg.id);
        }
    }
    if let Some(r) = resume {
        next = next.min(r);
    }
    out.push(Op::State { key: LC_SEG_FROM.into(), value: Some(next.max(from).to_string()) })?;
    Ok(done)
}

#[allow(clippy::too_many_arguments)]
fn live_audio(db: &Connection, out: &mut Out, walls: &mut Walls, stable: &mut Stable, presence: &mut dyn Presence, t_cut: u64, now: u64, p: &Params, finals: &HashMap<(i64, String), u64>) -> Result<bool> {
    let mode = ChunkMode { live: true, now, cap: p.cap_deadline_ns };
    let cursor = match get_num(db, LC_BLOCKS)? {
        Some(c) => c,
        None => db.query_row("SELECT coalesce(max(id),0) FROM main.blocks WHERE wall_ns<?1", [t_cut.saturating_sub(60 * S) as i64], |r| r.get(0))?,
    };
    #[allow(clippy::type_complexity)]
    let rows: Vec<(i64, i64, i64, String, i64, i64, i64, bool, i64)> = db
        .prepare_cached("SELECT b.id,g.session,b.segment,b.source_id,b.host_ns,b.frames,b.rate,b.discontinuity,b.wall_ns FROM main.blocks b JOIN main.segments g ON g.id=b.segment WHERE b.id>?1 ORDER BY b.id LIMIT ?2")?
        .query_map(params![cursor, LIVE_BLOCKS as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let done = rows.len() < LIVE_BLOCKS;
    let mut tracks: BTreeMap<String, Track> = load_prefixed(db, LC_AUDIO)?;
    let mut touched: BTreeMap<String, ()> = BTreeMap::new();
    let mut last = cursor;
    for (id, session, segment, source_id, host, frames, rate, discontinuity, wall) in rows {
        last = id;
        let st = stable.of(db, session, &source_id)?;
        if st == HEIMDALL_APP {
            continue;
        }
        let (host, wall) = (host as u64, wall as u64);
        let end = host + (frames.max(0) as u64).saturating_mul(S) / rate.max(1) as u64;
        if wall + (end - host) < t_cut {
            continue;
        }
        let key = track_key(session, &st);
        let fresh = !tracks.contains_key(&key);
        let t = tracks.entry(key.clone()).or_insert_with(|| Track { session, source: st.clone(), ..Default::default() });
        if !t.source_ids.contains(&source_id) {
            t.source_ids.push(source_id.clone());
            t.source_ids.sort();
        }
        let offset = wall as i64 - host as i64;
        if fresh || t.last_end == 0 {
            t.segment = segment;
            t.processed_to = host.max(if wall < t_cut { host_at(host, wall, t_cut) } else { host });
        } else {
            // Several capture ids of one stable source (an app's processes) may overlap: only a hole, a jump, a
            // discontinuity or a new capture segment cuts.
            let hole = host > t.last_end + p.jump_cut_ns;
            let jump = host >= t.last_end && is_cut_jump(t.last_end, t.last_wall, host, wall, p);
            if t.segment != segment || discontinuity || hole || jump {
                // A cut: everything present so far ends at the last block.
                let to = t.last_end;
                t.step(db, presence, walls, stable, to, p, mode, out)?;
                t.finish(db, walls, stable, to, p, mode, out)?;
                t.segment = segment;
                t.processed_to = host;
            }
        }
        t.last_end = t.last_end.max(end);
        t.offset = offset;
        t.last_wall = wall + (end - host);
        touched.insert(key, ());
    }
    out.push(Op::State { key: LC_BLOCKS.into(), value: Some(last.to_string()) })?;
    for (key, t) in tracks.iter_mut() {
        let before = serde_json::to_string(&*t)?;
        if let Some(f) = finals.get(&(t.session, t.source.clone())) {
            t.last_final = t.last_final.max(*f);
        }
        let covered = presence.covered(db, t.session, &t.source)?.map(|c| c.min(t.last_end)).unwrap_or(t.last_end);
        t.step(db, presence, walls, stable, covered, p, mode, out)?;
        // A source that stopped (removed, or silent for SOURCE_IDLE_NS of wall time): its open run ends at its last block.
        if t.open.is_some() && (now.saturating_sub(t.last_wall) > SOURCE_IDLE_NS || source_removed(db, t)?) {
            let to = t.last_end;
            t.finish(db, walls, stable, to, p, mode, out)?;
        }
        // The watermark: the newest final's end; past it, all present audio is transcribed when no run is open and the
        // newest closed run ended by that final (audio with no words is consumed).
        let mut wm = t.last_final.min(t.last_end);
        if t.open.is_none() && t.last_final + p.word_gap_split_ns >= t.last_run_end {
            wm = wm.max(t.processed_to.min(t.last_end));
        }
        if wm > t.watermark {
            let prev = t.watermark;
            t.watermark = wm;
            // Chunks cut in this call must be committed before the query that makes them due.
            out.flush()?;
            watermark_passed(db, t, prev, now, out)?;
            if now.saturating_sub(t.wm_persisted_wall) >= p.watermark_persist_ns {
                t.wm_persisted_wall = now;
                out.push(Op::Watermark { source: t.source.clone(), session: t.session, host_ns: wm })?;
            }
        }
        if serde_json::to_string(&*t)? != before || touched.contains_key(key) {
            out.push(Op::State { key: key.clone(), value: Some(serde_json::to_string(&*t)?) })?;
        }
    }
    Ok(done)
}
fn source_removed(db: &Connection, t: &Track) -> Result<bool> {
    if t.source_ids.is_empty() {
        return Ok(false);
    }
    let mut all = true;
    for id in &t.source_ids {
        let removed: Option<Option<i64>> = db
            .prepare_cached("SELECT removed_ns FROM main.sources WHERE segment=?1 AND id=?2")?
            .query_row(params![t.segment, id], |r| r.get(0))
            .optional()?;
        all &= matches!(removed, Some(Some(_)));
    }
    Ok(all)
}
/// The watermark passed `t.watermark`: waiting chunks it passed are due now; chunks embedded at their cap without words
/// are re-queued once for the words re-embed.
fn watermark_passed(db: &Connection, t: &Track, _prev: u64, now: u64, out: &mut Out) -> Result<()> {
    let ids: Vec<String> = db
        .prepare_cached("SELECT q.item_id FROM main.embed_queue q JOIN main.embed_items i ON i.id=q.item_id WHERE q.retired=0 AND q.reason='watermark' AND q.ready_wall_ns>?1 AND i.session=?2 AND i.source=?3 AND i.end_ns<=?4")?
        .query_map(params![now as i64, t.session, t.source, t.watermark as i64], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for id in ids {
        out.push(Op::MarkReady { id, now })?;
    }
    let ids: Vec<String> = db
        .prepare_cached("SELECT i.id FROM main.embed_items i WHERE i.kind='audio_chunk' AND i.end_wall_ns>?1 AND i.words_missing=1 AND i.session=?2 AND i.source=?3 AND i.end_ns<=?4 AND NOT EXISTS(SELECT 1 FROM main.embed_queue q WHERE q.item_id=i.id) AND EXISTS(SELECT 1 FROM main.embed_vectors v WHERE v.item_id=i.id)")?
        .query_map(params![now.saturating_sub(7_200 * S) as i64, t.session, t.source, t.watermark as i64], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for id in ids {
        out.push(Op::RequeueWords { id, now })?;
    }
    Ok(())
}

/// Clean shutdown: every live audio source's open run (its held piece and growing tail) is cut and written at its last
/// block, and every open span closes at the end of its display's last segment. Returns the items closed or written.
pub fn flush_tails(db: &Connection, writer: &dyn Writer, now_wall: u64) -> Result<u64> {
    let p = v2params::current();
    let mut out = Out::new(writer);
    let mut walls = Walls::default();
    let mut stable = Stable::default();
    let mode = ChunkMode { live: true, now: now_wall, cap: p.cap_deadline_ns };
    let mut tracks: BTreeMap<String, Track> = load_prefixed(db, LC_AUDIO)?;
    for (key, t) in tracks.iter_mut() {
        if t.open.is_some() {
            let to = t.open.as_ref().map(|o| o.seen).unwrap_or(t.last_end).min(t.last_end.max(1));
            t.finish(db, &mut walls, &mut stable, to, &p, mode, &mut out)?;
        }
        // The watermark register is written at clean shutdown whatever its 60 s schedule says.
        if t.watermark > 0 {
            t.wm_persisted_wall = now_wall;
            out.push(Op::Watermark { source: t.source.clone(), session: t.session, host_ns: t.watermark })?;
        }
        out.push(Op::State { key: key.clone(), value: Some(serde_json::to_string(&*t)?) })?;
    }
    let mut streams: BTreeMap<String, Stream> = load_prefixed(db, LC_SCREEN)?;
    for (key, s) in streams.iter_mut() {
        if s.cutter.is_open() {
            let (session, display, end) = (s.session, s.display, s.seg_end);
            for e in s.cutter.cut(end, &p) {
                span_ops(db, &mut walls, session, display, e, now_wall, queue::READY, &mut out)?;
            }
            out.push(Op::State { key: key.clone(), value: Some(serde_json::to_string(&*s)?) })?;
        }
    }
    out.flush()?;
    Ok(out.stats.closed + out.stats.chunks)
}

/// Startup: an open span whose segment's owner process is gone closes at the end of its display's last video segment
/// of that owner; an open chunk run whose source stopped closes at its last block (cut by the batch rule from the live
/// state, so the tail rule holds). Returns the items closed or written.
pub fn close_orphans(db: &Connection, writer: &dyn Writer) -> Result<u64> {
    let p = v2params::current();
    let mut out = Out::new(writer);
    let mut walls = Walls::default();
    let mut stable = Stable::default();
    let now = crate::wall_ns();
    let me = std::process::id() as i64;
    let open: Vec<(String, String, i64, String, i64, Option<String>)> = db
        .prepare("SELECT id,kind,session,source,start_ns,anchor FROM main.embed_items WHERE state='open' AND kind IN ('screen_span','audio_chunk')")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut streams: BTreeMap<String, Stream> = load_prefixed(db, LC_SCREEN)?;
    let mut tracks: BTreeMap<String, Track> = load_prefixed(db, LC_AUDIO)?;
    for (id, kind, session, source, start, anchor) in open {
        let anchor: Value = anchor.as_deref().and_then(|a| serde_json::from_str(a).ok()).unwrap_or(Value::Null);
        if kind == "screen_span" {
            let Some(seg) = anchor["segment"].as_i64() else { continue };
            let row: Option<(i64, i64)> = db.query_row("SELECT owner_pid,display FROM main.video_segments WHERE id=?1", [seg], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            let Some((pid, display)) = row else { continue };
            if pid == me || alive(pid) {
                continue;
            }
            let last: Option<(i64, i64, i64)> = db
                .query_row("SELECT end_ns,start_ns,wall_ns FROM main.video_segments WHERE session=?1 AND display=?2 AND owner_pid=?3 ORDER BY end_ns DESC LIMIT 1", params![session, display, pid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .optional()?;
            let Some((end, s0, w0)) = last else { continue };
            let end = (end as u64).max(start as u64);
            let wall = (w0 as u64).saturating_add(end.saturating_sub(s0 as u64));
            out.push(Op::Close { id, end_ns: end, end_wall_ns: wall, key: None, state: "closed" })?;
            let key = format!("{LC_SCREEN}{session}:{display}");
            if let Some(s) = streams.get_mut(&key) {
                s.cutter = SpanCutter::default();
                out.push(Op::State { key, value: Some(serde_json::to_string(&*s)?) })?;
            }
        } else {
            let ids: Vec<String> = anchor["source_ids"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()).unwrap_or_default();
            let mut last: Option<(u64, u64, i64)> = None; // (end host, end wall, segment)
            for raw in &ids {
                let row: Option<(i64, i64, i64, i64, i64)> = db
                    .query_row(
                        "SELECT b.host_ns,b.frames,b.rate,b.wall_ns,b.segment FROM main.blocks b JOIN main.segments g ON g.id=b.segment WHERE g.session=?1 AND b.source_id=?2 ORDER BY b.host_ns DESC LIMIT 1",
                        params![session, raw],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                    )
                    .optional()?;
                if let Some((h, f, rate, w, seg)) = row {
                    let d = (f.max(0) as u64).saturating_mul(S) / rate.max(1) as u64;
                    if last.is_none_or(|l| h as u64 + d > l.0) {
                        last = Some((h as u64 + d, w as u64 + d, seg));
                    }
                }
            }
            let Some((end, end_wall, _seg)) = last else { continue };
            if now.saturating_sub(end_wall) <= SOURCE_IDLE_NS {
                continue; // still flowing: the live projector owns it
            }
            let key = track_key(session, &source);
            let mode = ChunkMode { live: true, now, cap: p.cap_deadline_ns };
            match tracks.get_mut(&key) {
                Some(t) if t.open.is_some() => {
                    t.last_end = t.last_end.max(end);
                    t.finish(db, &mut walls, &mut stable, end, &p, mode, &mut out)?;
                    out.push(Op::State { key, value: Some(serde_json::to_string(&*t)?) })?;
                }
                _ => {
                    let end = end.max(start as u64);
                    let wall = walls.at(db, session, &source, end)?.unwrap_or(end_wall);
                    let ckey = super::chunk_key(session, &source, start as u64, end);
                    out.push(Op::Close { id: id.clone(), end_ns: end, end_wall_ns: wall, key: Some(ckey), state: "cut" })?;
                    out.push(Op::Enqueue { id, ready: now, reason: queue::WATERMARK })?;
                }
            }
        }
    }
    out.flush()?;
    Ok(out.stats.closed + out.stats.chunks)
}
fn alive(pid: i64) -> bool {
    if pid <= 0 || pid > i32::MAX as i64 {
        return false;
    }
    unsafe { libc::kill(pid as i32, 0) == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) }
}

/// The hard cut (SPEC §4 "Cutover seam"): every open v2 item closes at `T_cut` (its end is the host instant of `T_cut`
/// on the item's own clock offset), chunks get their final key and a watermark queue row, and the live cursors are
/// cleared so the live projector starts again from `T_cut`. Returns the items closed.
pub fn close_at_cut(db: &Connection, writer: &dyn Writer, t_cut: u64) -> Result<u64> {
    let p = v2params::current();
    let mut out = Out::new(writer);
    let open: Vec<(String, String, i64, String, i64, i64)> = db
        .prepare("SELECT id,kind,session,source,start_ns,start_wall_ns FROM main.embed_items WHERE state='open'")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, kind, session, source, start, start_wall) in open {
        let (start, start_wall) = (start as u64, start_wall as u64);
        let end = start + t_cut.saturating_sub(start_wall);
        let end_wall = t_cut.max(start_wall);
        if kind == "audio_chunk" {
            out.push(Op::Close { id: id.clone(), end_ns: end, end_wall_ns: end_wall, key: Some(super::chunk_key(session, &source, start, end)), state: "cut" })?;
            out.push(Op::Enqueue { id, ready: t_cut.saturating_add(p.cap_deadline_ns), reason: queue::WATERMARK })?;
        } else {
            out.push(Op::Close { id, end_ns: end, end_wall_ns: end_wall, key: None, state: "closed" })?;
        }
    }
    let keys: Vec<String> = db
        .prepare("SELECT key FROM main.embed_v2_state WHERE key>='live_cursor:' AND key<'live_cursor;'")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for key in keys {
        out.push(Op::State { key, value: None })?;
    }
    out.flush()?;
    Ok(out.stats.closed)
}

// ---------------------------------------------------------------------------------------------------------------
// History (Night B, B1)

const HISTORY_CURSOR: &str = "history_cursor";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct HistoryCursor {
    /// 0 lines, 1 commands, 2 screen, 3 chunks, 4 done.
    phase: u8,
    rowid: i64,
    cmd_wall: i64,
    cmd_id: String,
    /// Screen: the last segment fed (session, display, start, id) and its stream.
    seg_key: (i64, i64, i64, i64),
    stream: Option<Stream>,
    /// Chunks: session, its stable sources, the one in hand, the next window start, the open run carried.
    session: i64,
    sources: Vec<String>,
    source_idx: usize,
    window_from: u64,
    hi: u64,
    track: Option<Track>,
}

/// Runs `f` with the 5 s statement bound (SPEC §4): a statement still running after `SLICE_ABORT_NS` is interrupted and
/// `None` comes back (the step resumes from its cursor next call).
fn bounded<T>(db: &Connection, f: impl FnOnce() -> Result<T>) -> Result<Option<T>> {
    let started = std::time::Instant::now();
    let limit = std::time::Duration::from_nanos(v2params::SLICE_ABORT_NS);
    db.progress_handler(10_000, Some(move || started.elapsed() > limit))?;
    let r = f();
    db.progress_handler(0, None::<fn() -> bool>)?;
    match r {
        Ok(v) => Ok(Some(v)),
        Err(e) if format!("{e:#}").contains("interrupted") => Ok(None),
        Err(e) => Err(e),
    }
}

/// B1: project everything before `T_cut` (clipped at `T_cut`) into items queued `backfill` (ready now). Sliced reads
/// (≤ 512 rows), write transactions ≤ 2,000 rows, a statement over 5 s aborts and the next call resumes from the cursor.
/// `more` is asked between slices. Idempotent: deterministic ids and `INSERT OR IGNORE`, so a second full run writes
/// nothing. `done` once every phase finished.
pub fn project_history(db: &Connection, writer: &dyn Writer, t_cut: u64, more: &mut dyn FnMut() -> bool) -> Result<ProjectStats> {
    let p = v2params::current();
    let mut out = Out::new(writer);
    let mut walls = Walls::default();
    let mut stable = Stable::default();
    let mut c: HistoryCursor = state::get(db, HISTORY_CURSOR)?.and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default();
    let mut presence = presence::HistoryPresence::new(p.clone());
    let now = crate::wall_ns();
    let mut done = false;
    while more() {
        let progressed = bounded(db, || history_slice(db, &mut out, &mut walls, &mut stable, &mut presence, &mut c, t_cut, now, &p))?;
        match progressed {
            None => break,
            Some(()) => {
                out.push(Op::State { key: HISTORY_CURSOR.into(), value: Some(serde_json::to_string(&c)?) })?;
                out.flush()?;
                if c.phase >= 4 {
                    done = true;
                    break;
                }
            }
        }
    }
    out.flush()?;
    let mut stats = out.stats.clone();
    stats.done = done;
    Ok(stats)
}

#[allow(clippy::too_many_arguments)]
fn history_slice(db: &Connection, out: &mut Out, walls: &mut Walls, stable: &mut Stable, presence: &mut dyn Presence, c: &mut HistoryCursor, t_cut: u64, now: u64, p: &Params) -> Result<()> {
    match c.phase {
        0 => {
            let rows = read_utts(db, c.rowid, v2params::SLICE_ROWS)?;
            for u in &rows {
                line_ops(db, walls, stable, u, Side::History, t_cut, now, queue::BACKFILL, p, out)?;
                c.rowid = u.rowid;
            }
            if rows.len() < v2params::SLICE_ROWS {
                c.phase = 1;
            }
        }
        1 => {
            #[allow(clippy::type_complexity)]
            let rows: Vec<(String, i64, String, i64, i64, i64, String)> = db
                .prepare_cached("SELECT id,session,source,start_ns,end_ns,start_wall_ns,details FROM main.timeline_chunks WHERE kind='text' AND role='command' AND start_wall_ns<?1 AND (start_wall_ns>?2 OR (start_wall_ns=?2 AND id>?3)) ORDER BY start_wall_ns,id LIMIT ?4")?
                .query_map(params![t_cut as i64, c.cmd_wall, c.cmd_id, v2params::SLICE_ROWS as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)))?
                .collect::<rusqlite::Result<_>>()?;
            for (id, session, source, start, end, start_wall, details) in &rows {
                c.cmd_wall = *start_wall;
                c.cmd_id = id.clone();
                let Some(evidence) = id.rsplit(':').next().and_then(|e| e.parse::<i64>().ok()) else { continue };
                let payload: Value = serde_json::from_str(details).unwrap_or(Value::Null);
                let text = command_text(&payload);
                let (start, end) = (*start as u64, (*end as u64).max(*start as u64));
                let item = command_item(*session, evidence, source, start, end, *start_wall as u64, &text);
                let iid = item.id.clone();
                out.push(Op::Insert(item, Count::Command))?;
                out.push(Op::Enqueue { id: iid, ready: now, reason: queue::BACKFILL })?;
            }
            if rows.len() < v2params::SLICE_ROWS {
                c.phase = 2;
            }
        }
        2 => {
            let (s0, d0, st0, id0) = c.seg_key;
            let segs: Vec<Seg> = db
                .prepare_cached(&format!("SELECT {SEG_COLS} FROM main.video_segments WHERE (session,display,start_ns,id)>(?1,?2,?3,?4) ORDER BY session,display,start_ns,id LIMIT ?5"))?
                .query_map(params![s0, d0, st0, id0, HISTORY_SEGMENTS as i64], seg_row)?
                .collect::<rusqlite::Result<_>>()?;
            let mut ev: Vec<(SpanEvent, i64)> = vec![];
            let flush_ev = |out: &mut Out, walls: &mut Walls, ev: &mut Vec<(SpanEvent, i64)>, session: i64, display: i64| -> Result<()> {
                for (e, _) in ev.drain(..) {
                    span_ops(db, walls, session, display, e, now, queue::BACKFILL, out)?;
                }
                Ok(())
            };
            for seg in &segs {
                let same = c.stream.as_ref().is_some_and(|s| s.session == seg.session && s.display == seg.display);
                if !same {
                    if let Some(mut s) = c.stream.take() {
                        if !s.done {
                            for e in s.cutter.cut(s.seg_end, p) {
                                ev.push((e, s.seg));
                            }
                        }
                        flush_ev(out, walls, &mut ev, s.session, s.display)?;
                    }
                    c.stream = Some(Stream { session: seg.session, display: seg.display, ..Default::default() });
                }
                let s = c.stream.as_mut().unwrap();
                if !s.done {
                    if seg.wall >= t_cut {
                        // Starts after T_cut: the stream ends at the previous coverage (the cut lies in a gap).
                        for e in s.cutter.cut(s.seg_end.max(s.seg_start), p) {
                            ev.push((e, s.seg));
                        }
                        s.done = true;
                    } else {
                        let seg_wall_end = seg.wall + (seg.end - seg.start);
                        let limit = if seg_wall_end >= t_cut { host_at(seg.start, seg.wall, t_cut) } else { u64::MAX };
                        // The whole segment's events are read (≤ 512 per statement, looping on the rare longer one).
                        while !s.feed(db, seg, limit, p, None, &mut ev)? {}
                        if limit != u64::MAX {
                            for e in s.cutter.cut(limit, p) {
                                ev.push((e, seg.id));
                            }
                            s.done = true;
                        }
                    }
                }
                let (session, display) = (s.session, s.display);
                flush_ev(out, walls, &mut ev, session, display)?;
                c.seg_key = (seg.session, seg.display, seg.start as i64, seg.id);
            }
            if segs.len() < HISTORY_SEGMENTS {
                if let Some(mut s) = c.stream.take() {
                    if !s.done {
                        for e in s.cutter.cut(s.seg_end, p) {
                            ev.push((e, s.seg));
                        }
                    }
                    flush_ev(out, walls, &mut ev, s.session, s.display)?;
                }
                c.phase = 3;
                c.session = 0;
            }
        }
        3 => {
            if c.sources.is_empty() || c.source_idx >= c.sources.len() {
                // Next session.
                let next: Option<(i64, i64)> = db
                    .query_row("SELECT id,started_wall_ns FROM main.sessions WHERE id>?1 ORDER BY id LIMIT 1", [c.session], |r| Ok((r.get(0)?, r.get(1)?)))
                    .optional()?;
                let Some((session, started)) = next else {
                    c.phase = 4;
                    return Ok(());
                };
                c.session = session;
                c.sources.clear();
                c.source_idx = 0;
                c.track = None;
                if started as u64 >= t_cut {
                    return Ok(());
                }
                let mut ids: Vec<String> = db
                    .prepare_cached("SELECT DISTINCT source_id FROM main.utterances WHERE session=?1 AND source_id IS NOT NULL")?
                    .query_map([session], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                ids.extend(
                    db.prepare_cached("SELECT DISTINCT s.id FROM main.sources s JOIN main.segments g ON g.id=s.segment WHERE g.session=?1")?
                        .query_map([session], |r| r.get::<_, String>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?,
                );
                let mut sources = vec![];
                for id in ids {
                    let st = stable.of(db, session, &id)?;
                    if st != HEIMDALL_APP && !sources.contains(&st) {
                        sources.push(st);
                    }
                }
                sources.sort();
                c.sources = sources;
                return Ok(());
            }
            let session = c.session;
            let source = c.sources[c.source_idx].clone();
            let mode = ChunkMode { live: false, now, cap: 0 };
            if c.track.is_none() {
                // Host range of this source's presence in the session, clipped at T_cut.
                let raw = presence::raw_sources(db, session, &source)?;
                let (mut lo, mut hi) = (u64::MAX, 0u64);
                for r in &raw {
                    let (a, b): (Option<i64>, Option<i64>) = db.query_row("SELECT min(start_ns),max(coalesce(end_ns,start_ns)) FROM main.utterances WHERE session=?1 AND source_id=?2", params![session, r], |x| Ok((x.get(0)?, x.get(1)?)))?;
                    let (e, f): (Option<i64>, Option<i64>) = db.query_row("SELECT min(start_ns),max(end_ns) FROM main.timeline_chunks WHERE session=?1 AND source=?2 AND kind='other_audio'", params![session, r], |x| Ok((x.get(0)?, x.get(1)?)))?;
                    for v in [a, e].into_iter().flatten() {
                        lo = lo.min((v.max(0) as u64).saturating_sub(600 * S));
                    }
                    for v in [b, f].into_iter().flatten() {
                        hi = hi.max(v.max(0) as u64 + 600 * S);
                    }
                }
                let host_cut = history_host_cut(db, session, t_cut)?;
                hi = hi.min(host_cut);
                if lo >= hi {
                    c.source_idx += 1;
                    return Ok(());
                }
                c.window_from = lo;
                c.hi = hi;
                c.track = Some(Track { session, source: source.clone(), source_ids: raw, processed_to: lo, ..Default::default() });
            }
            let mut t = c.track.take().unwrap();
            t.cuts = history_cuts(db, session, &t.source_ids, c.hi)?;
            let to = (c.window_from + HISTORY_WINDOW_NS).min(c.hi);
            t.step(db, presence, walls, stable, to, p, mode, out)?;
            c.window_from = to;
            if to >= c.hi {
                let end = t.open.as_ref().map(|o| o.seen).unwrap_or(to).min(c.hi);
                t.finish(db, walls, stable, end, p, mode, out)?;
                c.source_idx += 1;
                c.track = None;
            } else {
                c.track = Some(t);
            }
        }
        _ => {}
    }
    Ok(())
}
/// The host instant of `T_cut` in `session` (from its newest clock pair at or before `T_cut`); `u64::MAX` when the
/// session has none (it ended long before).
fn history_host_cut(db: &Connection, session: i64, t_cut: u64) -> Result<u64> {
    let pair: Option<(i64, i64)> = db
        .query_row(
            "SELECT host,wall FROM (SELECT host_origin_ns AS host,wall_unix_ns AS wall FROM main.segments WHERE session=?1 AND wall_unix_ns<=?2 UNION ALL SELECT start_ns,wall_ns FROM main.video_segments WHERE session=?1 AND wall_ns>0 AND wall_ns<=?2) ORDER BY wall DESC LIMIT 1",
            params![session, t_cut as i64],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(pair.map(|(h, w)| host_at(h as u64, w as u64, t_cut)).unwrap_or(u64::MAX))
}
/// Cut points of a source's runs in history: capture segment starts, its gaps and removals, listening boundaries.
fn history_cuts(db: &Connection, session: i64, raw: &[String], hi: u64) -> Result<Vec<u64>> {
    let mut cuts: Vec<u64> = db
        .prepare_cached("SELECT host_origin_ns FROM main.segments WHERE session=?1")?
        .query_map([session], |r| Ok(r.get::<_, i64>(0)? as u64))?
        .collect::<rusqlite::Result<_>>()?;
    for r in raw {
        cuts.extend(
            db.prepare_cached("SELECT g.host_ns FROM main.gaps g JOIN main.segments s ON s.id=g.segment WHERE s.session=?1 AND (g.source_id=?2 OR g.source_id IS NULL)")?
                .query_map(params![session, r], |x| Ok(x.get::<_, i64>(0)? as u64))?
                .collect::<rusqlite::Result<Vec<_>>>()?,
        );
        cuts.extend(
            db.prepare_cached("SELECT s.removed_ns FROM main.sources s JOIN main.segments g ON g.id=s.segment WHERE g.session=?1 AND s.id=?2 AND s.removed_ns IS NOT NULL")?
                .query_map(params![session, r], |x| Ok(x.get::<_, i64>(0)? as u64))?
                .collect::<rusqlite::Result<Vec<_>>>()?,
        );
    }
    cuts.extend(
        db.prepare_cached("SELECT host_ns FROM main.timeline_state WHERE session=?1 AND key='boundary'")?
            .query_map([session], |r| Ok(r.get::<_, i64>(0)? as u64))?
            .collect::<rusqlite::Result<Vec<_>>>()?,
    );
    if hi != u64::MAX {
        cuts.push(hi);
    }
    cuts.sort();
    cuts.dedup();
    Ok(cuts)
}
