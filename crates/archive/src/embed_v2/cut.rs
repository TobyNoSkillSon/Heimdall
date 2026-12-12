//! v2 cutters (SPEC §1): lines and long-line pieces, fixed audio chunks (batch and streamed), screen spans, time cuts.
//!
//! Everything here is pure: no database, no clock. `project.rs` feeds archive rows through these and writes items.
use super::params::{Detector, MotionRule, Params};
use serde::{Deserialize, Serialize};
use std::ops::Range;

/// One timed word of an utterance (`utterances.words`, in stored order).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Word {
    pub text: String,
    pub start_ns: u64,
    pub end_ns: u64,
}

/// The words of an utterance in stored order. Every entry of the JSON array becomes one word, so word indexes match the
/// stored array (the line anchor's `first_word`/`end_word`); an entry without times gets zeros (clamped later).
pub fn words_of(utterance_words_json: &str) -> Vec<Word> {
    let Ok(serde_json::Value::Array(a)) = serde_json::from_str::<serde_json::Value>(utterance_words_json) else { return vec![] };
    a.iter()
        .map(|w| Word {
            text: w["text"].as_str().unwrap_or("").to_owned(),
            start_ns: w["start_ns"].as_u64().unwrap_or(0),
            end_ns: w["end_ns"].as_u64().unwrap_or(0),
        })
        .collect()
}

/// Word times in word order with gaps clamped at zero: a word never starts before the previous one ended (2.9% of lines
/// have backwards word times), and never ends before it starts.
pub fn clamped(words: &[Word]) -> Vec<(u64, u64)> {
    let mut out = Vec::with_capacity(words.len());
    let mut at = 0u64;
    for (i, w) in words.iter().enumerate() {
        let s = if i == 0 { w.start_ns } else { w.start_ns.max(at) };
        let e = w.end_ns.max(s);
        out.push((s, e));
        at = e;
    }
    out
}

/// First word's start to last word's end, in word order, gaps clamped at zero.
pub fn word_span(words: &[Word]) -> Option<(u64, u64)> {
    let c = clamped(words);
    Some((c.first()?.0, c.last()?.1))
}

fn letters(words: &[Word]) -> usize { words.iter().map(|w| w.text.chars().filter(|c| c.is_alphabetic()).count()).sum() }
fn spoken(words: &[Word]) -> usize { words.iter().filter(|w| !w.text.trim().is_empty()).count() }
/// Characters of words `r` joined by single spaces (what the text model reads).
fn chars(words: &[Word], r: Range<usize>) -> usize {
    let n: usize = words[r.clone()].iter().map(|w| w.text.chars().count()).sum();
    n + r.len().saturating_sub(1)
}
/// The text of words `r`, joined by single spaces.
pub fn text_of(words: &[Word], r: Range<usize>) -> String {
    words[r].iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ")
}

/// A line gets a text vector when it has 3+ words or 12+ letters (SPEC §1).
pub fn line_qualifies(words: &[Word], p: &Params) -> bool {
    spoken(words) >= p.line_min_words || letters(words) >= p.line_min_letters
}

/// Pieces of one line as word-index ranges (SPEC §1 "Line text"). A line up to `line_piece_max_ns` (45 s) and
/// `line_piece_chars` (1,400) is one piece. A longer one is cut at the largest word gap among the boundaries where the
/// piece has reached `line_piece_min_ns` (30 s) or two thirds of the character limit, without passing 45 s or 1,400
/// characters; with no such boundary, at the last one that still fits. A tail under `line_tail_min_ns` (15 s) joins the
/// previous piece and the pair is halved at its largest gap within its middle half (both halves still fitting).
pub fn line_pieces(words: &[Word], p: &Params) -> Vec<Range<usize>> {
    let n = words.len();
    if n == 0 {
        return vec![];
    }
    let t = clamped(words);
    let dur = |r: &Range<usize>| t[r.end - 1].1.saturating_sub(t[r.start].0);
    let fits = |r: &Range<usize>| dur(r) <= p.line_piece_max_ns && chars(words, r.clone()) <= p.line_piece_chars;
    let gap = |b: usize| t[b].0.saturating_sub(t[b - 1].1);
    if fits(&(0..n)) {
        return vec![0..n];
    }
    let soft_chars = p.line_piece_chars * 2 / 3;
    let mut pieces = vec![];
    let mut i0 = 0;
    while i0 < n {
        if fits(&(i0..n)) {
            pieces.push(i0..n);
            break;
        }
        let allowed: Vec<usize> = (i0 + 1..n).filter(|&b| fits(&(i0..b))).collect();
        let preferred: Vec<usize> = allowed
            .iter()
            .copied()
            .filter(|&b| dur(&(i0..b)) >= p.line_piece_min_ns || chars(words, i0..b) >= soft_chars)
            .collect();
        let b = if let Some(b) = preferred.iter().copied().max_by_key(|&b| (gap(b), b)) {
            b
        } else if let Some(b) = allowed.last().copied() {
            b
        } else {
            i0 + 1
        };
        pieces.push(i0..b);
        i0 = b;
    }
    // Tail rule.
    if pieces.len() >= 2 && dur(pieces.last().unwrap()) < p.line_tail_min_ns {
        let last = pieces.pop().unwrap();
        let prev = pieces.pop().unwrap();
        let pair = prev.start..last.end;
        let (a, z) = (t[pair.start].0, t[pair.end - 1].1);
        let span = z.saturating_sub(a);
        let valid: Vec<usize> = (pair.start + 1..pair.end).filter(|&b| fits(&(pair.start..b)) && fits(&(b..pair.end))).collect();
        let middle: Vec<usize> = valid
            .iter()
            .copied()
            .filter(|&b| {
                let at = t[b].0.saturating_sub(a);
                at >= span / 4 && at <= span - span / 4
            })
            .collect();
        let mid = a + span / 2;
        let pick = middle
            .iter()
            .copied()
            .max_by_key(|&b| (gap(b), std::cmp::Reverse(t[b].0.abs_diff(mid))))
            .or_else(|| valid.iter().copied().min_by_key(|&b| t[b].0.abs_diff(mid)));
        match pick {
            Some(b) => {
                pieces.push(pair.start..b);
                pieces.push(b..pair.end);
            }
            None => {
                pieces.push(prev);
                pieces.push(last);
            }
        }
    }
    pieces
}

/// The final cut of a closed presence run (SPEC §1 "Cut, streamed"): fixed `chunk_ns` pieces from the run start; a
/// tail of at least `chunk_tail_min_ns` stands alone, a shorter one joins the last full piece and the two are halved;
/// a run of at most one piece is one chunk.
pub fn chunk_cuts(run_start: u64, run_end: u64, p: &Params) -> Vec<(u64, u64)> {
    if run_end <= run_start {
        return vec![];
    }
    let len = run_end - run_start;
    let c = p.chunk_ns;
    if len <= c {
        return vec![(run_start, run_end)];
    }
    let full = len / c;
    let rem = len % c;
    let mut out: Vec<(u64, u64)> = (0..full).map(|k| (run_start + k * c, run_start + (k + 1) * c)).collect();
    if rem == 0 {
        return out;
    }
    if rem >= p.chunk_tail_min_ns {
        out.push((run_start + full * c, run_end));
    } else {
        let (s, _) = out.pop().unwrap();
        let mid = s + (run_end - s) / 2;
        out.push((s, mid));
        out.push((mid, run_end));
    }
    out
}

/// Streams `chunk_cuts` while a run grows: a piece is fixed (returned once, never re-cut) as soon as a later full piece
/// exists; the newest full piece is held because a short tail may still join it. `fixed_to` is where the unfixed part
/// starts: the start of the run's open item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamCutter {
    pub run_start: u64,
    pub fixed_to: u64,
}
impl StreamCutter {
    pub fn new(run_start: u64) -> Self { StreamCutter { run_start, fixed_to: run_start } }
    /// Start of the part not yet fixed (the held piece and the growing tail).
    pub fn fixed_to(&self) -> u64 { self.fixed_to }
    /// Audio is present up to `covered_to`: the newly fixed chunks.
    pub fn advance(&mut self, covered_to: u64, p: &Params) -> Vec<(u64, u64)> {
        let c = p.chunk_ns;
        let k = covered_to.saturating_sub(self.fixed_to) / c;
        let mut out = vec![];
        for _ in 1..k {
            out.push((self.fixed_to, self.fixed_to + c));
            self.fixed_to += c;
        }
        out
    }
    /// The run ended at `run_end`: the remaining chunks (the held piece and the tail, by the batch rule).
    pub fn finish(&mut self, run_end: u64, p: &Params) -> Vec<(u64, u64)> {
        let out = chunk_cuts(self.fixed_to, run_end.max(self.fixed_to), p);
        self.fixed_to = run_end.max(self.fixed_to);
        out
    }
}

/// A host/wall jump over `jump_cut_ns` (sleep stops the host clock while the wall clock runs on; a clock step moves
/// the wall clock alone): the clocks disagree on the time between two instants, or either went backwards.
pub fn is_cut_jump(prev_host: u64, prev_wall: u64, host: u64, wall: u64, p: &Params) -> bool {
    if host < prev_host || wall.saturating_add(p.jump_cut_ns) < prev_wall {
        return true;
    }
    let dh = (host - prev_host) as i128;
    let dw = wall as i128 - prev_wall as i128;
    (dw - dh).unsigned_abs() > p.jump_cut_ns as u128
}

// ---------------------------------------------------------------------------------------------------------------
// Screen spans

/// One observed frame of one display (history: one `video_screen_events` row; live: the same rows as they commit).
/// `grid_changed`: today's grid rule fired for this frame (≥ 15% of the 32×18 cells against the detector's baseline).
/// `dhash`: the frame's 64-bit dHash when the detector mode needs it and a probe supplied it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenObs {
    pub segment: i64,
    pub host_ns: u64,
    pub app: Option<String>,
    pub window_id: Option<i64>,
    pub title: Option<String>,
    pub grid_changed: bool,
    pub dhash: Option<u64>,
}

/// What a `SpanCutter` asks its caller to write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpanEvent {
    /// A span opens at its anchor frame (`anchor.host_ns` is the span's start). Written as an open item.
    Open { anchor: ScreenObs },
    /// The span anchored at `anchor` ends at `end_ns` (written once).
    Close { anchor: ScreenObs, end_ns: u64 },
}

/// SPEC §1 "Screen spans" for one display. Feed frames in host order with `observe`; tell it time passed with no
/// change with `tick` (history rows exist only at changes); cut it at gaps, jumps and `T_cut` with `cut`.
///
/// A frame that changes significantly against the open span's anchor (app or window id changed, or the visual test of
/// `params.detector`) becomes the candidate; a frame changing again against the candidate replaces it; a candidate
/// that holds `settle_ns` closes the open span at the candidate's time and opens a new one anchored on it. Continuous
/// motion (candidates replacing each other) opens at most one span per `motion_min_gap_ns`: the candidate in hand when
/// that much motion has passed opens a span at once. After a cut the first frame is a candidate too.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpanCutter {
    pub anchor: Option<ScreenObs>,
    pub candidate: Option<ScreenObs>,
    /// When the current stretch of unsettled motion began (or the last span opened inside it).
    pub motion_since: Option<u64>,
}
impl SpanCutter {
    pub fn new() -> Self { Self::default() }
    /// Significant change of `to` against `from`.
    pub fn significant(from: &ScreenObs, to: &ScreenObs, p: &Params) -> bool {
        if from.app != to.app || from.window_id != to.window_id {
            return true;
        }
        let dh = match (from.dhash, to.dhash) {
            (Some(a), Some(b)) => Some((a ^ b).count_ones()),
            _ => None,
        };
        match (p.detector, dh) {
            (Detector::Grid, _) | (_, None) => to.grid_changed,
            (Detector::And, Some(d)) => to.grid_changed && d >= p.dhash_bits,
            (Detector::Or, Some(d)) => to.grid_changed || d >= p.dhash_bits,
        }
    }
    /// How much unsettled motion opens a span (`params.motion_rule`).
    pub fn motion_gap(p: &Params) -> u64 {
        match p.motion_rule {
            MotionRule::Cap => p.motion_min_gap_ns,
            MotionRule::Vector | MotionRule::Periodic => p.motion_probe_ns,
        }
    }
    fn open(&mut self, at: ScreenObs, out: &mut Vec<SpanEvent>) {
        if let Some(old) = self.anchor.take() {
            out.push(SpanEvent::Close { anchor: old, end_ns: at.host_ns });
        }
        self.anchor = Some(at.clone());
        out.push(SpanEvent::Open { anchor: at });
    }
    /// Open a span at `obs` at once, with no settling (the seam: the screen as it stood at `T_cut`).
    pub fn open_now(&mut self, obs: ScreenObs) -> Vec<SpanEvent> {
        let mut out = vec![];
        self.candidate = None;
        self.motion_since = None;
        self.open(obs, &mut out);
        out
    }
    /// Time passed to `host_ns` with no change: a candidate that held `settle_ns` opens its span.
    pub fn tick(&mut self, host_ns: u64, p: &Params) -> Vec<SpanEvent> {
        let mut out = vec![];
        if let Some(c) = &self.candidate {
            if host_ns.saturating_sub(c.host_ns) >= p.settle_ns {
                let c = self.candidate.take().unwrap();
                self.motion_since = None;
                self.open(c, &mut out);
            }
        }
        out
    }
    /// One frame, in host order.
    pub fn observe(&mut self, obs: ScreenObs, p: &Params) -> Vec<SpanEvent> {
        let mut out = self.tick(obs.host_ns, p);
        match (&self.candidate, &self.anchor) {
            (Some(c), _) => {
                if Self::significant(c, &obs, p) {
                    let since = self.motion_since.unwrap_or(c.host_ns);
                    if obs.host_ns.saturating_sub(since) >= Self::motion_gap(p) {
                        // Continuous motion: at most one span per motion gap (`params.motion_rule`).
                        self.candidate = None;
                        self.motion_since = Some(obs.host_ns);
                        self.open(obs, &mut out);
                    } else {
                        self.candidate = Some(obs);
                    }
                } else if let Some(c) = &mut self.candidate {
                    // Same picture as the candidate: keep its anchor frame, refresh the title it carries.
                    if obs.title.is_some() && c.title.is_none() {
                        c.title = obs.title;
                    }
                }
            }
            (None, Some(a)) => {
                if p.motion_rule == MotionRule::Periodic && obs.host_ns.saturating_sub(a.host_ns) >= p.reanchor_ns {
                    // Periodic re-anchor: the current frame anchors a new span; the fold merges an unchanged picture.
                    self.motion_since = None;
                    self.open(obs, &mut out);
                } else if Self::significant(a, &obs, p) {
                    if self.motion_since.is_none() {
                        self.motion_since = Some(obs.host_ns);
                    }
                    self.candidate = Some(obs);
                }
            }
            (None, None) => {
                self.motion_since = Some(obs.host_ns);
                self.candidate = Some(obs);
            }
        }
        out
    }
    /// A cut at `end_ns` (gap, jump, segment break, `T_cut`, session end): a candidate that held `settle_ns` by then
    /// opens first; the open span closes at `end_ns`; the next frame starts fresh.
    pub fn cut(&mut self, end_ns: u64, p: &Params) -> Vec<SpanEvent> {
        let mut out = self.tick(end_ns, p);
        self.candidate = None;
        self.motion_since = None;
        if let Some(a) = self.anchor.take() {
            let end = end_ns.max(a.host_ns);
            out.push(SpanEvent::Close { anchor: a, end_ns: end });
        }
        out
    }
    /// Whether a span is open.
    pub fn is_open(&self) -> bool { self.anchor.is_some() }
}

#[cfg(test)]
mod tests {
    use super::*;
    const S: u64 = 1_000_000_000;
    fn w(text: &str, s: u64, e: u64) -> Word { Word { text: text.into(), start_ns: s, end_ns: e } }

    fn obs(host: u64, changed: bool) -> ScreenObs {
        ScreenObs { segment: 1, host_ns: host, app: Some("a".into()), window_id: Some(1), title: None, grid_changed: changed, dhash: None }
    }
    /// Opens over 120 s of a frame changing every second (continuous scrolling) after a settled start.
    fn opens_in_motion(p: &Params) -> usize {
        let mut c = SpanCutter::new();
        let mut opens = 0;
        let mut count = |ev: Vec<SpanEvent>| opens += ev.iter().filter(|e| matches!(e, SpanEvent::Open { .. })).count();
        count(c.open_now(obs(0, false)));
        for t in 1..=120u64 { count(c.observe(obs(t * S, true), p)); }
        opens - 1
    }
    #[test]
    fn the_motion_rule_is_pluggable() {
        let mut p = Params::default();
        // The day re-run of the night check (8 Dec) chose periodic: a 5 s probe in motion, a re-anchor every 60 s.
        assert_eq!((p.motion_rule, p.motion_probe_ns, p.reanchor_ns), (MotionRule::Periodic, 5 * S, 60 * S));
        p.reanchor_ns = 30 * S;
        p.motion_rule = MotionRule::Cap;
        assert_eq!(opens_in_motion(&p), 1, "cap: one span per 60 s of motion (at 61 s)");
        p.motion_rule = MotionRule::Vector;
        assert_eq!(opens_in_motion(&p), 23, "vector rule: a probe every 5 s (6, 11, ... 116 s), the fold decides");
        // Periodic: a still screen re-anchors every 30 s; a settled candidate still opens as usual.
        p.motion_rule = MotionRule::Periodic;
        let mut c = SpanCutter::new();
        c.open_now(obs(0, false));
        let opens: usize = (1..=95u64).map(|t| c.observe(obs(t * S, false), &p).iter().filter(|e| matches!(e, SpanEvent::Open { .. })).count()).sum();
        assert_eq!(opens, 3, "re-anchored at 30, 60 and 90 s");
        let mut cap = p.clone();
        cap.motion_rule = MotionRule::Cap;
        let mut c = SpanCutter::new();
        c.open_now(obs(0, false));
        let opens: usize = (1..=95u64).map(|t| c.observe(obs(t * S, false), &cap).len()).sum();
        assert_eq!(opens, 0, "cap: a still screen keeps its span");
    }

    #[test]
    fn spans_clamp_backwards_word_times() {
        let words = vec![w("a", 10, 20), w("b", 5, 8), w("c", 30, 40)];
        assert_eq!(word_span(&words), Some((10, 40)));
        assert_eq!(clamped(&words), vec![(10, 20), (20, 20), (30, 40)]);
        assert_eq!(word_span(&[]), None);
    }

    #[test]
    fn short_lines_do_not_qualify() {
        let p = Params::default();
        assert!(!line_qualifies(&[w("ok", 0, 1), w("yes", 1, 2)], &p));
        assert!(line_qualifies(&[w("one", 0, 1), w("two", 1, 2), w("three", 2, 3)], &p));
        assert!(line_qualifies(&[w("extraordinarily", 0, 1)], &p));
    }

    #[test]
    fn stream_equals_batch_for_every_length_and_step() {
        let p = Params::default();
        // Runs from 0.3 s to 120 s in 0.9 s steps.
        for len_ds in (1..=400u64).step_by(3) {
            for step in [S / 4, S, 3 * S, 7 * S] {
                let start = 1_000 * S;
                let end = start + len_ds * 3 * S / 10;
                let mut c = StreamCutter::new(start);
                let mut got = vec![];
                let mut at = start;
                while at < end {
                    at = (at + step).min(end);
                    let fixed = c.advance(at, &p);
                    for f in &fixed {
                        assert!(got.last().map_or(true, |l: &(u64, u64)| l.1 <= f.0), "re-cut");
                    }
                    got.extend(fixed);
                }
                got.extend(c.finish(end, &p));
                assert_eq!(got, chunk_cuts(start, end, &p), "len {}", end - start);
            }
        }
    }

    #[test]
    fn jumps() {
        let p = Params::default();
        assert!(!is_cut_jump(0, 100 * S, S, 101 * S, &p));
        assert!(is_cut_jump(0, 100 * S, S, 200 * S, &p), "sleep: host stopped, wall ran");
        assert!(is_cut_jump(10 * S, 100 * S, 5 * S, 101 * S, &p), "host backwards");
    }

    #[test]
    fn span_settles_against_candidate_and_limits_motion() {
        let p = Params { motion_rule: MotionRule::Cap, ..Params::default() };
        let o = |t: u64, app: &str, ch: bool| ScreenObs { segment: 1, host_ns: t, app: Some(app.into()), window_id: Some(1), title: None, grid_changed: ch, dhash: None };
        let mut c = SpanCutter::new();
        let mut ev = c.observe(o(0, "a", true), &p);
        ev.extend(c.tick(3 * S, &p));
        assert_eq!(ev.len(), 1, "first frame settles into a span");
        // A change that is replaced within 2 s, then settles.
        ev = c.observe(o(10 * S, "a", true), &p);
        ev.extend(c.observe(o(11 * S, "a", true), &p));
        ev.extend(c.tick(14 * S, &p));
        assert_eq!(ev, vec![SpanEvent::Close { anchor: o(0, "a", true), end_ns: 11 * S }, SpanEvent::Open { anchor: o(11 * S, "a", true) }]);
        // Continuous motion for 5 minutes, a frame per second: at most one span a minute.
        let mut opens = 0;
        for t in 20..320 {
            opens += c.observe(o(t * S, "a", true), &p).iter().filter(|e| matches!(e, SpanEvent::Open { .. })).count();
        }
        assert!((4..=5).contains(&opens), "{opens}");
        // An unchanged frame is never a candidate.
        let mut d = SpanCutter::new();
        d.open_now(o(0, "a", false));
        assert!(d.observe(o(S, "a", false), &p).is_empty());
        assert!(d.candidate.is_none());
        let cut = d.cut(5 * S, &p);
        assert_eq!(cut, vec![SpanEvent::Close { anchor: o(0, "a", false), end_ns: 5 * S }]);
    }
    /// The chosen rule (day re-run, 8 Dec): continuous motion opens a span every 5 s for the fold to judge, and a
    /// screen whose recorded changes never settle a candidate still re-anchors after 60 s.
    #[test]
    fn the_default_rule_probes_motion_every_5_s_and_re_anchors_after_60_s() {
        let p = Params::default();
        let o = |t: u64, ch: bool| ScreenObs { segment: 1, host_ns: t, app: Some("a".into()), window_id: Some(1), title: None, grid_changed: ch, dhash: None };
        let mut c = SpanCutter::new();
        c.open_now(o(0, false));
        let opens: usize = (1..=60u64).map(|t| c.observe(o(t * S, true), &p).iter().filter(|e| matches!(e, SpanEvent::Open { .. })).count()).sum();
        assert!((10..=12).contains(&opens), "a probe every 5 s of motion: {opens}");
        let mut d = SpanCutter::new();
        d.open_now(o(0, false));
        // Recorded events that do not change the picture (a title, an unchanged row) every 10 s for 3 minutes.
        let opens: usize = (1..=18u64).map(|t| d.observe(o(t * 10 * S, false), &p).iter().filter(|e| matches!(e, SpanEvent::Open { .. })).count()).sum();
        assert_eq!(opens, 3, "re-anchored at 60, 120 and 180 s");
    }
}
