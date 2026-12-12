//! v2 search (SPEC §2): full detail, every range, three lists by raw cosine, never mixed by a calibrated score.
//!
//! 1. Range: an id set selected in SQL against `embed_items` (`embed_items_time`); an open item ends "now".
//! 2. Candidates: the best `worded_candidates_lines` line texts (and commands) and the best `worded_candidates_chunks`
//!    worded chunks, merged to one row per line (a chunk scores to the line with most words inside it, through
//!    `embed_item_lines`); `screen_candidates` screens and `sound_candidates` sound-only chunks. Quotas count distinct
//!    vectors: items sharing one reused vector count once.
//! 3. Lists: worded (the app reorders it with the reranker), the best `screens_returned` screens (each its own entry
//!    naming the lines spoken during it, "seen N times" for a reused picture), the best `sounds_returned` sounds.
//! 4. Floors: worded, today's (`worded_floor`, `worded_floor_gap` below the best) but never cutting the first
//!    `rerank_keep` rows; screens and sounds an absolute floor each. The best screen and the best sound are always
//!    returned, marked `weak` under their floor; the rest of each list stops at the floor. (Night check 8 Dec, day
//!    re-run: raw cosine does not separate a picture or sound question from a spoken one. The user's own screen search
//!    "dark chapel with green light in a cemetery at night" found its right answer at 0.740, under a floor of 0.766
//!    set at the 90th percentile of spoken questions; a floor relative to the worded best fails the same way. So a
//!    floor marks, never hides, the best of each list.)
//! 5. No chaining: a worded result is one line or piece with its chunk, and names the screen under it.
//!
//! Scoring uses the v2 search copy (`vector_index`, `Scheme::V2`) and re-scores its best rows exactly from SQLite's
//! float32 vectors; a database without a file (or a copy that fails) scans `embed_vectors` instead. Read-only.
use super::{Item, Kind, Params};
use crate::vector_index as vi;
use anyhow::{bail, ensure, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::collections::{HashMap, HashSet};

pub const WORDED: &str = "worded";
pub const SCREEN: &str = "screen";
pub const SOUND: &str = "sound";
/// Lines a screen hit names (the first ones spoken during it).
pub const SCREEN_LINES: usize = 6;
/// Characters of each line a screen hit names.
pub const LINE_TEXT_CHARS: usize = 100;
/// The deepest the exact re-score goes per list before trusting the order.
const RESCORE_MAX: usize = 8_000;

/// One v2 search. `vector` is the query embedding (today's `embedding::Service::query`, same `MODEL_VERSION`);
/// `text` is the question when the vector came from words (it sets today's fixed 0.70 minimum, like a text query
/// does today). `kinds` are today's kinds (text, speech_audio, other_audio, moment, screen); `limit` caps the worded
/// list.
#[derive(Clone, Debug, Default)]
pub struct Query {
    pub vector: Vec<f32>,
    pub text: Option<String>,
    pub start_wall_ns: Option<u64>,
    pub end_wall_ns: Option<u64>,
    pub kinds: Vec<String>,
    pub limit: usize,
}

/// One result. `list` is `worded`, `screen` or `sound`.
#[derive(Clone, Debug, Serialize)]
pub struct Hit {
    pub list: &'static str,
    pub item_id: String,
    pub kind: String,
    /// Raw cosine.
    pub similarity: f32,
    pub start_wall_ns: u64,
    pub end_wall_ns: Option<u64>,
    /// Worded: the line's words. Screen: the window title.
    pub text: Option<String>,
    /// Worded: the screen span under the line's start.
    pub screen: Option<String>,
    /// Screen: line items spoken during it, in time order (at most `SCREEN_LINES`).
    pub lines: Vec<String>,
    /// Screen: items showing this same picture (a reused vector); 1 otherwise.
    pub seen: u32,
    /// Screen: returned under its floor because a range or kinds filter asked for screens.
    pub weak: bool,
    pub session: i64,
    pub source: String,
    pub speaker: Option<String>,
    /// Screen: the app (bundle id) from the anchor. Worded: the app of the screen under it.
    pub app: Option<String>,
    /// Worded: the window title of the screen under it.
    pub screen_title: Option<String>,
    /// Worded: the audio chunk holding the line.
    pub chunk: Option<String>,
    /// Screen: the words of `lines`.
    pub line_texts: Vec<String>,
    pub vector_id: String,
}

/// The three lists before floors: worded by raw cosine (up to `limit`), screens and sounds by raw cosine, one entry
/// per distinct vector, cut to `screens_returned` / `sounds_returned` (a split search merges them with the old
/// index's before `pick`).
#[derive(Clone, Debug, Default)]
pub struct Lists {
    pub worded: Vec<Hit>,
    pub screens: Vec<Hit>,
    pub sounds: Vec<Hit>,
}

/// Today's kinds to the lists they ask for: text/speech_audio → worded; screen → screen; other_audio → sound;
/// moment → worded and screen. None: all three. Returns (worded, screen, sound).
pub fn lists_for(kinds: &[String]) -> Result<(bool, bool, bool)> {
    if kinds.is_empty() {
        return Ok((true, true, true));
    }
    let (mut w, mut s, mut so) = (false, false, false);
    for k in kinds {
        match k.as_str() {
            "text" | "speech_audio" => w = true,
            "screen" => s = true,
            "other_audio" => so = true,
            "moment" => { w = true; s = true; }
            _ => bail!("unknown chunk kind"),
        }
    }
    Ok((w, s, so))
}

/// v2 only: the three lists with floors, concatenated worded → screen → sound.
pub fn search(db: &Connection, q: &Query, p: &Params, now_wall: u64) -> Result<Vec<Hit>> {
    let l = lists(db, q, p, now_wall)?;
    let sims: Vec<f32> = l.worded.iter().map(|h| h.similarity).collect();
    let keep = worded_keep(&sims, p, q.text.is_some());
    let mut out: Vec<Hit> = l.worded.into_iter().zip(keep).filter(|(_, k)| *k).map(|(h, _)| h).collect();
    out.extend(pick(l.screens, p.screens_returned, p.screen_floor, true));
    out.extend(pick(l.sounds, p.sounds_returned, p.sound_floor, true));
    Ok(out)
}

/// Which worded rows (in their final order: the reranker's, or raw cosine) pass today's floor: at least
/// `worded_floor` (only when the vector came from words, like today) and at most `worded_floor_gap` below the best.
/// The first `rerank_keep` rows always pass.
pub fn worded_keep(similarities: &[f32], p: &Params, by_text: bool) -> Vec<bool> {
    let Some(best) = similarities.iter().copied().reduce(f32::max) else { return vec![] };
    let floor = if by_text { p.worded_floor.max(best - p.worded_floor_gap) } else { best - p.worded_floor_gap };
    similarities.iter().enumerate().map(|(i, s)| i < p.rerank_keep || *s >= floor).collect()
}

/// The best `returned` of a screen or sound list over its absolute floor. With `keep_best` (v2 search always) the best
/// one is returned even under the floor, marked weak.
pub fn pick(mut list: Vec<Hit>, returned: usize, floor: f32, keep_best: bool) -> Vec<Hit> {
    list.sort_by(|a, b| b.similarity.total_cmp(&a.similarity).then_with(|| a.item_id.cmp(&b.item_id)));
    let mut out = vec![];
    for (i, mut h) in list.into_iter().enumerate() {
        if out.len() >= returned { break; }
        if h.similarity >= floor {
            out.push(h);
        } else if i == 0 && keep_best {
            h.weak = true;
            out.push(h);
        } else {
            break;
        }
    }
    out
}

/// The three lists before floors (see `Lists`).
pub fn lists(db: &Connection, q: &Query, p: &Params, now_wall: u64) -> Result<Lists> {
    ensure!(!q.vector.is_empty() && q.vector.iter().all(|v| v.is_finite()), "invalid query vector");
    ensure!((1..=crate::timeline::VECTOR_LIMIT).contains(&q.limit), "invalid chunk search bounds");
    ensure!(q.start_wall_ns.zip(q.end_wall_ns).is_none_or(|(a, b)| a <= b), "reversed search interval");
    let (want_worded, want_screen, want_sound) = lists_for(&q.kinds)?;
    let s = Scorer::new(db, q, now_wall);
    let mut out = Lists::default();
    if want_worded {
        let lines = s.best(&[Kind::LineText.name(), Kind::CommandText.name()], None, p.worded_candidates_lines)?;
        let chunks = s.best(&[Kind::AudioChunk.name()], Some(true), p.worded_candidates_chunks)?;
        out.worded = worded(db, lines, chunks, q.limit, now_wall)?;
    }
    if want_screen {
        let screens = s.best(&[Kind::ScreenSpan.name()], None, p.screen_candidates)?;
        out.screens = distinct(screens).into_iter().take(p.screens_returned).map(|c| screen_hit(db, c, now_wall)).collect::<Result<_>>()?;
    }
    if want_sound && p.sound_candidates > 0 {
        let sounds = s.best(&[Kind::AudioChunk.name()], Some(false), p.sound_candidates)?;
        out.sounds = distinct(sounds).into_iter().take(p.sounds_returned).map(|c| sound_hit(db, c)).collect::<Result<_>>()?;
    }
    Ok(out)
}

/// One scored item.
#[derive(Clone, Debug)]
struct Cand {
    item: String,
    vector: String,
    similarity: f32,
}

/// One entry per distinct vector (the best-ranked item showing it), best first.
fn distinct(cands: Vec<Cand>) -> Vec<Cand> {
    let mut seen = HashSet::new();
    cands.into_iter().filter(|c| seen.insert(c.vector.clone())).collect()
}

struct Scorer<'a> {
    db: &'a Connection,
    q: &'a Query,
    now: u64,
    model: crate::timeline::Model,
}
impl<'a> Scorer<'a> {
    fn new(db: &'a Connection, q: &'a Query, now: u64) -> Self {
        let mut model = crate::embedding::model();
        model.dimensions = q.vector.len();
        Scorer { db, q, now, model }
    }
    /// Ids of `kinds` overlapping the query's range (None: no range). Indexed on (kind, end_wall_ns, start_wall_ns).
    fn range(&self, kinds: &[&str]) -> Result<Option<HashSet<String>>> {
        let (start, end) = (self.q.start_wall_ns, self.q.end_wall_ns);
        if start.is_none() && end.is_none() { return Ok(None); }
        let clamp = |v: u64| v.min(i64::MAX as u64) as i64;
        // A missing bound is neutral (0, i64::MAX); an open item (no end) ends "now".
        let mut stmt = self.db.prepare_cached("SELECT id FROM main.embed_items WHERE kind=?1 AND (end_wall_ns>=?2 OR (end_wall_ns IS NULL AND ?4>=?2)) AND start_wall_ns<=?3")?;
        let mut set = HashSet::new();
        for kind in kinds {
            let rows = stmt.query_map(params![kind, clamp(start.unwrap_or(0)), clamp(end.unwrap_or(u64::MAX)), clamp(self.now)], |r| r.get::<_, String>(0))?;
            for id in rows { set.insert(id?); }
        }
        Ok(Some(set))
    }
    /// The best items of `kinds` (audio chunks: `worded` picks chunks with or without linked lines) until `need`
    /// distinct vectors are in, best first (exact cosine, ties by item id). Items sharing an included vector stay.
    fn best(&self, kinds: &[&str], worded: Option<bool>, need: usize) -> Result<Vec<Cand>> {
        if need == 0 { return Ok(vec![]); }
        let ids = self.range(kinds)?;
        if ids.as_ref().is_some_and(|s| s.is_empty()) { return Ok(vec![]); }
        let codes: Vec<u8> = kinds.iter().filter_map(|k| vi::v2_kind_code(k, worded.unwrap_or(true))).collect();
        let key = vi::Key::v2(&self.model);
        let copy = vi::with(self.db, &key, |index, _| self.from_copy(index, &codes, ids.clone(), worded, need));
        let mut out = match copy {
            Ok(Some(c)) => c,
            Ok(None) => self.scan(kinds, worded, ids.as_ref())?,
            Err(e) if interrupted(&e) => return Err(e),
            Err(e) => {
                eprintln!("v2 search copy unavailable ({e:#}); scanning");
                vi::reset_one(self.db);
                self.scan(kinds, worded, ids.as_ref())?
            }
        };
        out.sort_by(|a, b| b.similarity.total_cmp(&a.similarity).then_with(|| a.item.cmp(&b.item)));
        let mut vectors = HashSet::new();
        out.retain(|c| vectors.contains(&c.vector) || (vectors.len() < need && vectors.insert(c.vector.clone())));
        Ok(out)
    }
    fn exact(&self, item: &str) -> Result<Option<(String, f32)>> {
        let vector: Option<String> = self.db
            .prepare_cached("SELECT vector_id FROM main.embed_vectors WHERE item_id=?1 AND model_id=?2 AND model_version=?3 AND dimensions=?4")?
            .query_row(params![item, self.model.id, self.model.version, self.model.dimensions as i64], |r| r.get(0))
            .optional()?;
        let Some(vector) = vector else { return Ok(None) };
        let values = crate::records::vector_values(self.db, &vector)?;
        ensure!(values.len() == self.q.vector.len(), "stored embedding dimension mismatch");
        Ok(Some((vector, crate::timeline::cosine(&self.q.vector, &values)? as f32)))
    }
    /// Whether a chunk passes the worded / sound-only test (its line links, checked now, not at copy time).
    fn accept(&self, item: &str, worded: Option<bool>) -> Result<bool> {
        let Some(want) = worded else { return Ok(true) };
        Ok(has_lines(self.db, item)? == want)
    }
    fn from_copy(&self, index: &vi::Index, codes: &[u8], ids: Option<HashSet<String>>, worded: Option<bool>, need: usize) -> Result<Vec<Cand>> {
        let filter = vi::Filter { kinds: codes.to_vec(), session: None, ids };
        let pool = (4 * need).max(crate::timeline::RESCORE_POOL);
        let (mut out, mut seen, mut skip, mut error) = (Vec::<Cand>::new(), HashSet::new(), 0, 0f64);
        loop {
            let cands = index.top_after(&self.q.vector, skip, pool, &filter)?;
            for c in &cands {
                if !seen.insert(c.id.clone()) || !self.accept(&c.id, worded)? { continue; }
                let Some((vector, similarity)) = self.exact(&c.id)? else { continue };
                error = error.max((similarity as f64 - c.approx as f64).abs());
                out.push(Cand { item: c.id.clone(), vector, similarity });
            }
            skip += cands.len();
            if cands.len() < pool || skip >= RESCORE_MAX { break; }
            // Done when the need-th distinct vector's exact score beats anything left outside could reach.
            let mut best: HashMap<&str, f32> = HashMap::new();
            for c in &out { let e = best.entry(c.vector.as_str()).or_insert(c.similarity); *e = e.max(c.similarity); }
            if best.len() >= need {
                let mut scores: Vec<f32> = best.into_values().collect();
                scores.sort_by(|a, b| b.total_cmp(a));
                let reach = cands.last().map_or(f64::NEG_INFINITY, |c| c.approx as f64) + 2. * error + 0.005;
                if scores[need - 1] as f64 > reach { break; }
            }
        }
        Ok(out)
    }
    /// No copy (a database without a file): every vector of these kinds read and scored.
    fn scan(&self, kinds: &[&str], worded: Option<bool>, ids: Option<&HashSet<String>>) -> Result<Vec<Cand>> {
        let mut stmt = self.db.prepare_cached(
            "SELECT e.item_id,e.vector_id FROM main.embed_vectors e JOIN main.embed_items i ON i.id=e.item_id WHERE i.kind=?1 AND e.model_id=?2 AND e.model_version=?3 AND e.dimensions=?4 ORDER BY e.item_id",
        )?;
        let mut scores: HashMap<String, f32> = HashMap::new();
        let mut out = vec![];
        for kind in kinds {
            let rows = stmt
                .query_map(params![kind, self.model.id, self.model.version, self.model.dimensions as i64], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (item, vector) in rows {
                if ids.is_some_and(|s| !s.contains(&item)) || !self.accept(&item, worded)? { continue; }
                let similarity = match scores.get(&vector) {
                    Some(s) => *s,
                    None => {
                        let values = crate::records::vector_values(self.db, &vector)?;
                        ensure!(values.len() == self.q.vector.len(), "stored embedding dimension mismatch");
                        let s = crate::timeline::cosine(&self.q.vector, &values)? as f32;
                        scores.insert(vector.clone(), s);
                        s
                    }
                };
                out.push(Cand { item, vector, similarity });
            }
        }
        Ok(out)
    }
}

fn interrupted(e: &anyhow::Error) -> bool {
    e.chain().any(|c| matches!(c.downcast_ref::<rusqlite::Error>(), Some(rusqlite::Error::SqliteFailure(f, _)) if f.code == rusqlite::ErrorCode::OperationInterrupted))
}

pub fn has_lines(db: &Connection, item: &str) -> Result<bool> {
    Ok(db.prepare_cached("SELECT EXISTS(SELECT 1 FROM main.embed_item_lines WHERE item_id=?1)")?.query_row([item], |r| r.get(0))?)
}

/// A line item's anchor: (session, utterance id, first word, end word).
fn line_anchor(item: &Item) -> Option<(i64, String, usize, usize)> {
    let a: serde_json::Value = serde_json::from_str(item.anchor.as_deref()?).ok()?;
    Some((
        a["session"].as_i64().unwrap_or(item.session),
        a["utterance"].as_str()?.to_owned(),
        a["first_word"].as_u64().unwrap_or(0) as usize,
        a["end_word"].as_u64().map(|n| n as usize).unwrap_or(usize::MAX),
    ))
}

/// The words of a line or piece (its word range of the utterance) and the utterance's speaker. Commands: their
/// title, when the projection stored one.
pub fn item_text(db: &Connection, item: &Item) -> Result<(Option<String>, Option<String>)> {
    if item.kind == Kind::CommandText {
        return Ok((item.title.clone(), None));
    }
    if item.kind != Kind::LineText { return Ok((None, None)); }
    let Some((session, utterance, first, end)) = line_anchor(item) else { return Ok((None, None)) };
    let row: Option<(Option<String>, Option<String>, Option<String>)> = db
        .prepare_cached("SELECT words,text,speaker FROM main.utterances WHERE session=?1 AND id=?2")?
        .query_row(params![session, utterance], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let Some((words, text, speaker)) = row else { return Ok((None, None)) };
    let words: Vec<String> = words
        .and_then(|w| serde_json::from_str::<serde_json::Value>(&w).ok())
        .and_then(|w| w.as_array().map(|a| a.iter().filter_map(|w| w["text"].as_str().map(str::to_owned)).collect()))
        .unwrap_or_default();
    let text = if words.is_empty() {
        text.filter(|_| first == 0)
    } else {
        let piece = words.get(first.min(words.len())..end.min(words.len())).unwrap_or(&[]).join(" ");
        (!piece.trim().is_empty()).then_some(piece)
    };
    Ok((text, speaker.filter(|s| !s.is_empty())))
}

/// The screen span under a moment (any display; the latest started).
pub fn screen_at(db: &Connection, wall: u64, now: u64) -> Result<Option<Item>> {
    let id: Option<String> = db
        .prepare_cached("SELECT id FROM main.embed_items WHERE kind='screen_span' AND start_wall_ns<=?1 AND (end_wall_ns>=?1 OR (end_wall_ns IS NULL AND ?2>=?1)) ORDER BY start_wall_ns DESC,id LIMIT 1")?
        .query_row(params![wall.min(i64::MAX as u64) as i64, now.min(i64::MAX as u64) as i64], |r| r.get(0))
        .optional()?;
    id.map(|id| Item::load(db, &id)).transpose().map(Option::flatten)
}

/// A screen span's app from its anchor.
pub fn anchor_app(item: &Item) -> Option<String> {
    let a: serde_json::Value = serde_json::from_str(item.anchor.as_deref()?).ok()?;
    a["app"].as_str().map(str::to_owned)
}

/// The line a chunk scores to: of its linked line items, the one with most words inside the chunk (by the share of
/// the line's word span inside the chunk); ties go to the earlier line.
fn chunk_line(db: &Connection, chunk: &Item) -> Result<Option<String>> {
    let rows: Vec<String> = db
        .prepare_cached("SELECT l.line_id FROM main.embed_item_lines l JOIN main.embed_items i ON i.id=l.line_id WHERE l.item_id=?1 AND i.kind='line_text' ORDER BY l.line_id")?
        .query_map([&chunk.id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let (c_start, c_end) = (chunk.start_ns, chunk.end_ns.unwrap_or(u64::MAX));
    let mut best: Option<(f64, String)> = None;
    for id in rows {
        let Some(line) = Item::load(db, &id)? else { continue };
        let (start, end) = (line.start_ns, line.end_ns.unwrap_or(line.start_ns).max(line.start_ns));
        let words = line_anchor(&line).map_or(1, |(_, _, f, e)| if e == usize::MAX { 1 } else { e.saturating_sub(f).max(1) }) as f64;
        let inside = if end == start {
            if (c_start..=c_end).contains(&start) { words } else { 0. }
        } else {
            let overlap = end.min(c_end).saturating_sub(start.max(c_start)) as f64;
            words * overlap / (end - start) as f64
        };
        if best.as_ref().is_none_or(|(b, _)| inside > *b) { best = Some((inside, id)); }
    }
    Ok(best.map(|(_, id)| id))
}

/// The chunk holding a line (the first linked).
fn line_chunk(db: &Connection, line: &str) -> Result<Option<String>> {
    Ok(db
        .prepare_cached("SELECT l.item_id FROM main.embed_item_lines l JOIN main.embed_items i ON i.id=l.item_id WHERE l.line_id=?1 AND i.kind='audio_chunk' ORDER BY l.item_id LIMIT 1")?
        .query_row([line], |r| r.get(0))
        .optional()?)
}

fn base_hit(list: &'static str, item: &Item, c: &Cand) -> Hit {
    Hit {
        list,
        item_id: item.id.clone(),
        kind: item.kind.name().to_owned(),
        similarity: c.similarity,
        start_wall_ns: item.start_wall_ns,
        end_wall_ns: item.end_wall_ns,
        text: None,
        screen: None,
        lines: vec![],
        seen: 1,
        weak: false,
        session: item.session,
        source: item.source.clone(),
        speaker: None,
        app: None,
        screen_title: None,
        chunk: None,
        line_texts: vec![],
        vector_id: c.vector.clone(),
    }
}

/// Lines and chunks merged to one row per line (its best score of its own and its chunks'), best first.
fn worded(db: &Connection, lines: Vec<Cand>, chunks: Vec<Cand>, limit: usize, now: u64) -> Result<Vec<Hit>> {
    // target id → (best candidate, chunk named)
    let mut rows: HashMap<String, (Cand, Option<String>)> = HashMap::new();
    for c in lines {
        let e = rows.entry(c.item.clone()).or_insert_with(|| (c.clone(), None));
        if c.similarity > e.0.similarity { e.0 = c; }
    }
    for c in chunks {
        let Some(chunk) = Item::load(db, &c.item)? else { continue };
        let target = chunk_line(db, &chunk)?.unwrap_or_else(|| c.item.clone());
        match rows.get_mut(&target) {
            Some(e) => {
                if e.1.is_none() { e.1 = Some(c.item.clone()); }
                if c.similarity > e.0.similarity { e.0 = Cand { item: target.clone(), ..c }; }
            }
            None => { rows.insert(target.clone(), (Cand { item: target.clone(), ..c.clone() }, Some(c.item.clone()))); }
        }
    }
    let mut ranked: Vec<(Cand, Option<String>)> = rows.into_values().collect();
    ranked.sort_by(|a, b| b.0.similarity.total_cmp(&a.0.similarity).then_with(|| a.0.item.cmp(&b.0.item)));
    ranked.truncate(limit);
    let mut out = Vec::with_capacity(ranked.len());
    for (c, chunk) in ranked {
        let Some(item) = Item::load(db, &c.item)? else { continue };
        let mut h = base_hit(WORDED, &item, &c);
        let (text, speaker) = item_text(db, &item)?;
        h.text = text;
        h.speaker = speaker;
        h.chunk = match chunk {
            Some(c) => Some(c),
            None if item.kind == Kind::LineText => line_chunk(db, &item.id)?,
            None => None,
        };
        if let Some(screen) = screen_at(db, item.start_wall_ns, now)? {
            h.app = anchor_app(&screen);
            h.screen_title = screen.title.clone();
            h.screen = Some(screen.id);
        }
        out.push(h);
    }
    Ok(out)
}

fn screen_hit(db: &Connection, c: Cand, now: u64) -> Result<Hit> {
    let item = Item::load(db, &c.item)?.ok_or_else(|| anyhow::anyhow!("screen span {} vanished", c.item))?;
    let mut h = base_hit(SCREEN, &item, &c);
    h.text = item.title.clone();
    h.app = anchor_app(&item);
    let end = item.end_wall_ns.unwrap_or(now.max(item.start_wall_ns));
    let lines: Vec<String> = db
        .prepare_cached("SELECT id FROM main.embed_items WHERE kind='line_text' AND start_wall_ns<=?2 AND coalesce(end_wall_ns,start_wall_ns)>=?1 ORDER BY start_wall_ns,id LIMIT ?3")?
        .query_map(params![item.start_wall_ns as i64, end.min(i64::MAX as u64) as i64, SCREEN_LINES as i64], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for id in &lines {
        if let Some(line) = Item::load(db, id)? {
            if let (Some(t), speaker) = item_text(db, &line)? {
                let t = if t.chars().count() > LINE_TEXT_CHARS { format!("{}…", t.chars().take(LINE_TEXT_CHARS).collect::<String>()) } else { t };
                h.line_texts.push(match speaker { Some(s) => format!("{s}: {t}"), None => t });
            }
        }
    }
    h.lines = lines;
    h.seen = db
        .prepare_cached("SELECT count(*) FROM main.embed_vectors e JOIN main.embed_items i ON i.id=e.item_id WHERE e.vector_id=?1 AND i.kind='screen_span'")?
        .query_row([&c.vector], |r| r.get::<_, i64>(0))?
        .max(1) as u32;
    Ok(h)
}

fn sound_hit(db: &Connection, c: Cand) -> Result<Hit> {
    let item = Item::load(db, &c.item)?.ok_or_else(|| anyhow::anyhow!("sound chunk {} vanished", c.item))?;
    let mut h = base_hit(SOUND, &item, &c);
    // App sound: its source is the app's bundle id.
    if !(item.source == "mic" || item.source.starts_with("mic:") || item.source.starts_with("phone")) {
        h.app = Some(item.source.clone());
    }
    Ok(h)
}

/// What the timeline page shows for a v2 item: today's kind for its label (line/command → text, worded chunk →
/// speech_audio, sound chunk → other_audio, screen → screen), times, source, speaker, app and words.
#[derive(Clone, Debug, Serialize)]
pub struct Described {
    pub id: String,
    pub kind: &'static str,
    pub v2_kind: &'static str,
    pub session: i64,
    pub source: String,
    pub start_wall_ns: u64,
    pub end_wall_ns: u64,
    pub speaker: Option<String>,
    pub app: Option<String>,
    pub text: String,
}
/// Whether an id names a v2 item (`span:`, `chunk:`, `line:`, `command:`; today's chunk ids start with a session
/// number).
pub fn is_v2_id(id: &str) -> bool {
    ["span:", "chunk:", "line:", "command:"].iter().any(|p| id.starts_with(p))
}
pub fn describe(db: &Connection, id: &str, now: u64) -> Result<Option<Described>> {
    if !is_v2_id(id) { return Ok(None); }
    let Some(item) = Item::load(db, id)? else { return Ok(None) };
    let (text, speaker) = item_text(db, &item)?;
    let (kind, app, text) = match item.kind {
        Kind::LineText | Kind::CommandText => ("text", None, text.unwrap_or_default()),
        Kind::AudioChunk => {
            let app = (!(item.source == "mic" || item.source.starts_with("mic:") || item.source.starts_with("phone"))).then(|| item.source.clone());
            (if has_lines(db, id)? { "speech_audio" } else { "other_audio" }, app, String::new())
        }
        Kind::ScreenSpan => ("screen", anchor_app(&item), item.title.clone().unwrap_or_default()),
    };
    Ok(Some(Described {
        id: item.id.clone(),
        kind,
        v2_kind: item.kind.name(),
        session: item.session,
        source: item.source.clone(),
        start_wall_ns: item.start_wall_ns,
        end_wall_ns: item.end_wall_ns.unwrap_or(now.max(item.start_wall_ns)),
        speaker,
        app,
        text,
    }))
}
