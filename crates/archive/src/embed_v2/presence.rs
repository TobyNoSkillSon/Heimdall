//! Presence runs per stable source (SPEC §1 "Audio chunks"): where audio is present, before it is cut into chunks.
//!
//! Live presence comes from an implementation of `Presence` over the VAD lane's run boundaries (that lane owns VAD
//! storage; the projector never reads VAD evidence directly). History presence (`HistoryPresence`) is word timestamps
//! unioned with app sound ranges. Heimdall's own voice is never a presence source.
use super::cut::{clamped, words_of};
use super::Params;
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use std::collections::HashMap;

/// Heimdall's own process tap (capture `own_process`: app key `dev.heimdall.app`): its speech, never presence.
pub const HEIMDALL_APP: &str = "app:dev.heimdall.app";

/// One presence run of one stable source, `[start_ns, end_ns)` on the session's host clock. `rule` is the stored
/// `presence_rule`: `vad`, `words`, `app_sound`, `words+app_sound` or `mic_gate`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub session: i64,
    pub source: String,
    pub start_ns: u64,
    pub end_ns: u64,
    pub rule: &'static str,
}

/// Presence of one stable source. Contract (the projector relies on it):
/// - `runs` returns the runs overlapping `[from_ns, to_ns)`, clipped to that window, sorted, not overlapping.
/// - A run still going at `to_ns` is returned ending exactly at `to_ns` (an open run); a run that ended before `to_ns`
///   is closed and must come back identically on later calls (same start, same end).
/// - Closed runs shorter than `Params::presence_min_ns` are left out; an open run is returned however short it is.
/// - Heimdall's own voice is never presence.
pub trait Presence {
    fn runs(&mut self, db: &Connection, session: i64, source: &str, from_ns: u64, to_ns: u64) -> Result<Vec<Run>>;
    /// How far this presence has looked at `source` (host ns). The projector asks for runs only up to the smaller of
    /// this and the committed audio. `None`: as far as the audio is committed.
    fn covered(&mut self, _db: &Connection, _session: i64, _source: &str) -> Result<Option<u64>> { Ok(None) }
}

/// Maps a capture source id to its stable source (SPEC §1 "Stable source: mic device, phone, app bundle id"):
/// - `mic:<uid>:<generation>` → `mic:<uid>` (a USB uid may hold colons: only a numeric last part is dropped);
/// - `phone:<kind>:<generation>` → `phone:<kind>`;
/// - `process:<pid>:<birth>:<generation>` → `app:<key>`, the key App Audio uses: the owner app's bundle id, else its
///   path, else the process's bundle id, else its name (from `sources.metadata_json`);
/// - anything else (legacy and fixture ids such as `mic`, `call`, `discord`) stays as it is.
///
/// A source re-added mid-run (a new generation or a relaunched app) maps to the same stable source, so it stays one run.
pub fn stable_source_from(source_id: &str, metadata_json: Option<&str>) -> String {
    if let Some(meta) = metadata_json.and_then(|m| serde_json::from_str::<Value>(m).ok()) {
        let process = meta.pointer("/kind/Process");
        if let Some(pr) = process {
            let pick = |v: Option<&Value>| v.and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
            if let Some(key) = pick(pr.pointer("/owner/bundle_id"))
                .or_else(|| pick(pr.pointer("/owner/path")))
                .or_else(|| pick(pr.get("bundle_id")))
                .or_else(|| pick(pr.get("name")))
            {
                return format!("app:{key}");
            }
        }
    }
    for prefix in ["mic:", "phone:"] {
        if let Some(rest) = source_id.strip_prefix(prefix) {
            if let Some((head, gen)) = rest.rsplit_once(':') {
                if !head.is_empty() && !gen.is_empty() && gen.bytes().all(|b| b.is_ascii_digit()) {
                    return format!("{prefix}{head}");
                }
            }
            return source_id.to_owned();
        }
    }
    source_id.to_owned()
}
/// `stable_source_from` with the source's metadata looked up in the session's capture segments.
pub fn stable_source(db: &Connection, session: i64, source_id: &str) -> Result<String> {
    if source_id.starts_with("mic:") || source_id.starts_with("phone:") {
        return Ok(stable_source_from(source_id, None));
    }
    let meta: Option<String> = db
        .prepare_cached("SELECT s.metadata_json FROM main.sources s JOIN main.segments g ON s.segment=g.id WHERE g.session=?1 AND s.id=?2 ORDER BY s.added_ns DESC LIMIT 1")?
        .query_row(params![session, source_id], |r| r.get(0))
        .optional()?;
    Ok(stable_source_from(source_id, meta.as_deref()))
}
/// A per-call cache of `stable_source`.
#[derive(Default)]
pub struct Stable(HashMap<(i64, String), String>);
impl Stable {
    pub fn of(&mut self, db: &Connection, session: i64, source_id: &str) -> Result<String> {
        if let Some(s) = self.0.get(&(session, source_id.to_owned())) {
            return Ok(s.clone());
        }
        let s = stable_source(db, session, source_id)?;
        self.0.insert((session, source_id.to_owned()), s.clone());
        Ok(s)
    }
}
/// Microphones and the phone: speech sources (no app sound rule; sound-only presence only through the mic gate).
pub fn is_mic(stable: &str) -> bool { stable == "mic" || stable.starts_with("mic:") || stable.starts_with("phone:") }
/// Every capture source id of the session that maps to `stable`.
pub fn raw_sources(db: &Connection, session: i64, stable: &str) -> Result<Vec<String>> {
    let rows: Vec<(String, String)> = db
        .prepare_cached("SELECT DISTINCT s.id,s.metadata_json FROM main.sources s JOIN main.segments g ON s.segment=g.id WHERE g.session=?1")?
        .query_map([session], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out: Vec<String> = rows.into_iter().filter(|(id, m)| stable_source_from(id, Some(m)) == stable).map(|(id, _)| id).collect();
    if !out.iter().any(|s| s == stable) {
        out.push(stable.to_owned());
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// One interval with the clock offset (wall − host) of the record it came from, so a union never bridges a sleep.
#[derive(Clone, Copy, Debug)]
struct Piece {
    start: u64,
    end: u64,
    offset: i128,
    words: bool,
}

/// History presence (SPEC §1 "Presence, history"): word timestamps (first to last word in word order, gaps clamped at
/// zero, split at gaps over `word_gap_split_ns`) unioned per stable source with app sound ranges (`other_audio`
/// chunks' `details.sound_ranges_ns`, plus hot audio blocks that are not exact zero: today's exact-zero rule).
/// Pieces closer than `word_gap_split_ns` join, unless their clocks disagree by more than `jump_cut_ns` (a sleep).
/// Mic lines labelled `HEIMDALL_SPEAKER` and Heimdall's own app source are never presence. Without `sound_only`, a run
/// with no words is dropped. Closed runs under `presence_min_ns` are dropped. No mic gate here (no audio decoding):
/// mic and phone presence is words only.
pub struct HistoryPresence {
    pub params: Params,
}
/// The parameters in force (`params::current()`).
impl Default for HistoryPresence {
    fn default() -> Self { HistoryPresence { params: super::params::current() } }
}
impl HistoryPresence {
    pub fn new(params: Params) -> Self { HistoryPresence { params } }
    fn words(&self, db: &Connection, session: i64, raw: &[String], from: u64, to: u64, out: &mut Vec<Piece>) -> Result<()> {
        // Finals' start_ns may be inflated (SPEC §1) and word times may run past end_ns: a generous window, then words.
        const SLACK: u64 = 600_000_000_000;
        let mut stmt = db.prepare_cached(
            "SELECT source_id,coalesce(speaker,''),coalesce(end_ns,start_ns,0),coalesce(wall_ms,0),coalesce(words,'[]') FROM main.utterances WHERE session=?1 AND start_ns<?2 AND start_ns>=?4 AND coalesce(end_ns,start_ns)>?3",
        )?;
        let rows = stmt.query_map(params![session, to.saturating_add(SLACK).min(i64::MAX as u64) as i64, from.saturating_sub(SLACK) as i64, from.saturating_sub(2 * SLACK) as i64], |r| {
            Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?, r.get::<_, String>(4)?))
        })?;
        for row in rows {
            let (source_id, speaker, end, wall_ms, words) = row?;
            if speaker == crate::timeline::HEIMDALL_SPEAKER || !raw.iter().any(|s| Some(s) == source_id.as_ref()) {
                continue;
            }
            let words = words_of(&words);
            let t = clamped(&words);
            if t.is_empty() {
                continue;
            }
            let offset = if wall_ms > 0 { wall_ms as i128 * 1_000_000 - end as i128 } else { i128::MIN };
            let mut a = t[0].0;
            let mut b = t[0].1;
            for &(s, e) in &t[1..] {
                if s.saturating_sub(b) > self.params.word_gap_split_ns {
                    out.push(Piece { start: a, end: b, offset, words: true });
                    a = s;
                }
                b = b.max(e);
            }
            out.push(Piece { start: a, end: b, offset, words: true });
        }
        Ok(())
    }
    fn sound(&self, db: &Connection, session: i64, raw: &[String], from: u64, to: u64, out: &mut Vec<Piece>) -> Result<()> {
        for source in raw {
            let rows: Vec<(i64, i64, String)> = db
                .prepare_cached("SELECT start_ns,start_wall_ns,details FROM main.timeline_chunks WHERE session=?1 AND source=?2 AND kind='other_audio' AND start_ns<?4 AND end_ns>?3")?
                .query_map(params![session, source, from as i64, to as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?;
            for (start, wall, details) in rows {
                let offset = wall as i128 - start as i128;
                let v: Value = serde_json::from_str(&details).unwrap_or(Value::Null);
                for r in v["sound_ranges_ns"].as_array().into_iter().flatten() {
                    if let (Some(a), Some(b)) = (r[0].as_u64(), r[1].as_u64()) {
                        if b > a {
                            out.push(Piece { start: a, end: b, offset, words: false });
                        }
                    }
                }
            }
            let segments: Vec<i64> = db.prepare_cached("SELECT id FROM main.segments WHERE session=?1")?.query_map([session], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            for seg in segments {
                // Blocks are at most a few seconds long: the index range on host_ns bounds the read.
                let rows: Vec<(i64, i64, i64, i64)> = db
                    .prepare_cached("SELECT host_ns,frames,rate,wall_ns FROM main.blocks WHERE segment=?1 AND source_id=?2 AND host_ns<?3 AND host_ns>=?4 AND codec<>'zero' ORDER BY host_ns")?
                    .query_map(params![seg, source, to as i64, from.saturating_sub(60_000_000_000) as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                for (host, frames, rate, wall) in rows {
                    let end = host as u64 + (frames.max(0) as u64).saturating_mul(1_000_000_000) / rate.max(1) as u64;
                    if end > from {
                        out.push(Piece { start: host as u64, end, offset: wall as i128 - host as i128, words: false });
                    }
                }
            }
        }
        Ok(())
    }
}
impl Presence for HistoryPresence {
    fn runs(&mut self, db: &Connection, session: i64, source: &str, from_ns: u64, to_ns: u64) -> Result<Vec<Run>> {
        if to_ns <= from_ns || source == HEIMDALL_APP {
            return Ok(vec![]);
        }
        let p = self.params.clone();
        let raw = raw_sources(db, session, source)?;
        let mut pieces = vec![];
        self.words(db, session, &raw, from_ns, to_ns, &mut pieces)?;
        if !is_mic(source) {
            self.sound(db, session, &raw, from_ns, to_ns, &mut pieces)?;
        }
        Ok(union_runs(session, source, pieces, from_ns, to_ns, &p))
    }
}

fn union_runs(session: i64, source: &str, mut pieces: Vec<Piece>, from: u64, to: u64, p: &Params) -> Vec<Run> {
    pieces.retain(|x| x.end > from && x.start < to);
    pieces.sort_by_key(|x| (x.start, x.end));
    struct Acc {
        start: u64,
        end: u64,
        offset: i128,
        words: bool,
        sound: bool,
    }
    let mut acc: Vec<Acc> = vec![];
    for x in pieces {
        let (s, e) = (x.start.max(from), x.end.min(to));
        if let Some(last) = acc.last_mut() {
            let same_clock = last.offset == i128::MIN || x.offset == i128::MIN || (last.offset - x.offset).unsigned_abs() <= p.jump_cut_ns as u128;
            if s <= last.end.saturating_add(p.word_gap_split_ns) && same_clock {
                last.end = last.end.max(e);
                last.words |= x.words;
                last.sound |= !x.words;
                if last.offset == i128::MIN {
                    last.offset = x.offset;
                }
                continue;
            }
        }
        acc.push(Acc { start: s, end: e, offset: x.offset, words: x.words, sound: !x.words });
    }
    acc.into_iter()
        .filter(|a| a.words || p.sound_only)
        .filter(|a| a.end >= to || a.end - a.start >= p.presence_min_ns)
        .map(|a| Run {
            session,
            source: source.to_owned(),
            start_ns: a.start,
            end_ns: a.end,
            rule: match (a.words, a.sound) {
                (true, true) => "words+app_sound",
                (true, false) => "words",
                _ => "app_sound",
            },
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------------------------
// The strict mic gate (SPEC §1 "Presence, live"). Pure; the live VAD adapter runs it only when `p.mic_gate`.

/// 250 ms frames.
pub const GATE_FRAME_NS: u64 = 250_000_000;

/// The 10th percentile of frame levels (dBFS): the noise floor over the frames given (the caller passes 10 minutes).
pub fn noise_floor(frames_dbfs: &[f32]) -> f32 {
    let mut v: Vec<f32> = frames_dbfs.iter().copied().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return -120.0;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[(v.len() - 1) / 10]
}

/// Frame ranges `[a, b)` of sound without speech: frames at least `mic_gate_dbfs` and `mic_gate_over_floor_db` over the
/// floor; a range lasts at least `mic_gate_min_ns` with at least `mic_gate_frame_share` of its frames above, and starts
/// and ends on frames above.
pub fn mic_gate(frames_dbfs: &[f32], noise_floor_dbfs: f32, p: &Params) -> Vec<(usize, usize)> {
    let above: Vec<bool> = frames_dbfs.iter().map(|&f| f >= p.mic_gate_dbfs && f >= noise_floor_dbfs + p.mic_gate_over_floor_db).collect();
    let min_frames = (p.mic_gate_min_ns.div_ceil(GATE_FRAME_NS)) as usize;
    let mut out = vec![];
    let mut s = 0;
    while s < above.len() {
        if !above[s] {
            s += 1;
            continue;
        }
        let (mut count, mut best) = (0usize, s);
        let mut i = s;
        while i < above.len() {
            if above[i] {
                count += 1;
                if count as f32 >= p.mic_gate_frame_share * (i - s + 1) as f32 {
                    best = i;
                }
            }
            if i - best > min_frames.max(1) {
                break;
            }
            i += 1;
        }
        if best + 1 - s >= min_frames {
            out.push((s, best + 1));
            s = best + 1;
        } else {
            s += 1;
        }
    }
    out
}

/// The hour cap: keeps ranges (host ns, in order) while each clock hour holds at most `mic_gate_hour_cap` of that hour;
/// the range that crosses the cap is cut short. Returns what is kept.
pub fn cap_per_hour(ranges: &[(u64, u64)], p: &Params) -> Vec<(u64, u64)> {
    const HOUR: u64 = 3_600_000_000_000;
    let cap = (HOUR as f64 * p.mic_gate_hour_cap as f64) as u64;
    let mut used: HashMap<u64, u64> = HashMap::new();
    let mut out = vec![];
    for &(a, b) in ranges {
        let mut at = a;
        while at < b {
            let hour = at / HOUR;
            let end = b.min((hour + 1) * HOUR);
            let u = used.entry(hour).or_default();
            let take = (end - at).min(cap.saturating_sub(*u));
            if take > 0 {
                *u += take;
                if let Some(last) = out.last_mut().filter(|l: &&mut (u64, u64)| l.1 == at) {
                    last.1 = at + take;
                } else {
                    out.push((at, at + take));
                }
            }
            at = end;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stable_sources() {
        assert_eq!(stable_source_from("mic:AppleUSBAudioEngine:Shure:MV7:1:3", None), "mic:AppleUSBAudioEngine:Shure:MV7:1");
        assert_eq!(stable_source_from("phone:airpods:7", None), "phone:airpods");
        let meta = r#"{"kind":{"Process":{"name":"helper","bundle_id":"helper.id","pid":1,"birth_us":2,"owner":{"name":"Discord","bundle_id":"com.hnc.Discord","path":"/A"},"output_devices":[]}}}"#;
        assert_eq!(stable_source_from("process:1:2:3", Some(meta)), "app:com.hnc.Discord");
        assert_eq!(stable_source_from("discord", None), "discord");
    }
    #[test]
    fn gate_floor_and_cap() {
        let p = Params::default();
        let mut f = vec![-60.0f32; 40];
        for x in f.iter_mut().take(30).skip(10) {
            *x = -20.0;
        }
        f[15] = -60.0; // one dip stays inside (≥ 75% above)
        let floor = noise_floor(&f);
        assert_eq!(floor, -60.0);
        assert_eq!(mic_gate(&f, floor, &p), vec![(10, 30)]);
        let short = { let mut g = vec![-60.0f32; 20]; g[3] = -10.0; g[4] = -10.0; g };
        assert!(mic_gate(&short, -60.0, &p).is_empty(), "under 2 s");
        let h = 3_600_000_000_000u64;
        let kept = cap_per_hour(&[(0, h / 10), (h / 5, h / 2)], &p);
        let total: u64 = kept.iter().map(|(a, b)| b - a).sum();
        assert!(total.abs_diff(h / 100 * 15) < 1_000_000, "{total}");
    }
}
