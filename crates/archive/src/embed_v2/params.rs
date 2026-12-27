//! v2 tunables. Each is a constant with the SPEC default, overridable at run time from the app's settings block
//! (`embedding_v2.params`, docs/embedding-v2.md) so the conductor can apply the night check's
//! `lab/embedding-v2-night/<date>/params.json` without a rebuild. Unknown keys are rejected.
use serde::{Deserialize, Serialize};
use std::sync::{OnceLock, RwLock};

const S: u64 = 1_000_000_000;

/// Batch size: at most this many same-kind items per model call (SPEC §0, lane "media" `embed_batch` ≤ 8).
pub const BATCH: usize = 8;
/// A batch goes when `BATCH` items of a kind are due or the oldest due item waited this long.
pub const BATCH_WAIT_NS: u64 = 30 * S;
/// Item-specific failure backoff, doubling; retired after `RETIRE_AFTER` attempts.
pub const BACKOFF_NS: u64 = 300 * S;
pub const RETIRE_AFTER: i64 = 5;
/// Night reads are sliced: at most this many rows per read statement.
pub const SLICE_ROWS: usize = 512;
/// Night write transactions hold at most this many rows (and cleanup batches at most this many ids).
pub const WRITE_ROWS: usize = 2_000;
/// A sliced night step that spends longer than this in one statement aborts and resumes later.
pub const SLICE_ABORT_NS: u64 = 5 * S;

/// Detector mode for significant screen change (SPEC §1 "Screen spans"; set by the night check's detector replay).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Detector {
    /// Today's grid rule alone (≥ `grid_fraction` of cells changed).
    Grid,
    /// Grid rule AND dHash ≥ `dhash_bits`.
    And,
    /// Grid rule OR dHash ≥ `dhash_bits`.
    Or,
}

/// How a screen span closes during continuous motion (scrolling, video), where a candidate never settles. The night
/// check of 8 Dec (lab/embedding-v2-night/2026-12-08/log.md) found the 60 s cap leaves up to a minute on a stale
/// vector (miss 7.3–13.8% against a 4.02% limit); these variants exist to re-test that.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MotionRule {
    /// SPEC as written: at most one span per `motion_min_gap_ns` of unsettled motion.
    Cap,
    /// The vector rule: during unsettled motion the candidate in hand opens a span every `motion_probe_ns`; its
    /// embedding then decides (the fold: cosine ≥ `fold_cosine` to the open span in the same app merges it, a real
    /// change keeps it). Costs a model call per probe during motion.
    Vector,
    /// Periodic re-anchor: any open span re-anchors on the next observed frame once it is `reanchor_ns` old, changed
    /// or not; the fold merges unchanged pictures. Frames are observed where the recorder wrote a
    /// `video_screen_events` row (a change or a segment's first frame), so the period is a lower bound.
    Periodic,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Params {
    // Audio chunks
    /// Fixed chunk length (20 s; night check may pick 10 s or 30 s).
    pub chunk_ns: u64,
    /// A run tail at least this long stands alone; shorter joins the held piece and the two are halved.
    pub chunk_tail_min_ns: u64,
    /// Presence runs shorter than this are dropped.
    pub presence_min_ns: u64,
    /// History presence: word gaps over this split a run.
    pub word_gap_split_ns: u64,
    /// A chunk waits at most this much transcriber running time for words (the cap deadline).
    pub cap_deadline_ns: u64,
    /// Watermark register persisted at most this often.
    pub watermark_persist_ns: u64,
    /// Sound without words becomes chunks (night check: sound questions beat the sound floor).
    pub sound_only: bool,
    /// The mic sound-only gate (on only if the night check measures < 5% of 24 h of mic time).
    pub mic_gate: bool,
    pub mic_gate_dbfs: f32,
    pub mic_gate_over_floor_db: f32,
    pub mic_gate_min_ns: u64,
    pub mic_gate_frame_share: f32,
    pub mic_gate_hour_cap: f32,
    /// A mic speech chunk sharing at least this share of words with an overlapping app chunk is not embedded.
    pub mic_bleed_share: f32,
    // Lines
    pub line_min_words: usize,
    pub line_min_letters: usize,
    /// Lines whose words span more than this are cut into pieces.
    pub line_piece_max_ns: u64,
    /// Pieces are cut at the largest word gap near each mark between `line_piece_min_ns` and `line_piece_max_ns`.
    pub line_piece_min_ns: u64,
    pub line_piece_chars: usize,
    /// A tail piece under this joins the previous piece and the pair is halved at its largest gap.
    pub line_tail_min_ns: u64,
    // Screen spans
    pub detector: Detector,
    pub grid_fraction: f32,
    pub dhash_bits: u32,
    /// A candidate holding this long opens the span.
    pub settle_ns: u64,
    /// Continuous motion opens at most one span per this long (`MotionRule::Cap`).
    pub motion_min_gap_ns: u64,
    /// The span-closing rule during continuous motion.
    pub motion_rule: MotionRule,
    /// `MotionRule::Vector`: during motion a span opens at most this often and the vector rule keeps or folds it.
    pub motion_probe_ns: u64,
    /// `MotionRule::Periodic`: an open span re-anchors once this old.
    pub reanchor_ns: u64,
    /// Fold: a new span whose vector has at least this cosine to the open span's anchor (same app) extends it.
    pub fold_cosine: f32,
    /// Reuse: each display keeps the fingerprints of its last this many embedded anchors.
    pub reuse_window: usize,
    /// Reuse thresholds (equal to stored cosine ≥ 0.97, from the night check).
    pub reuse_dhash_bits: u32,
    pub reuse_grid_fraction: f32,
    /// Held not-yet-embedded anchors (count and bytes) before falling back to archive decode.
    pub anchors_held: usize,
    pub anchors_held_bytes: usize,
    // Time
    /// Host/wall jump that cuts every span and run.
    pub jump_cut_ns: u64,
    // Search
    pub worded_candidates_lines: usize,
    pub worded_candidates_chunks: usize,
    pub screen_candidates: usize,
    pub sound_candidates: usize,
    pub screens_returned: usize,
    pub sounds_returned: usize,
    pub worded_floor: f32,
    pub worded_floor_gap: f32,
    pub rerank_keep: usize,
    /// Absolute floors from the night check (90th percentile of best score over the 60 spoken questions).
    pub screen_floor: f32,
    pub sound_floor: f32,
}
impl Default for Params {
    fn default() -> Self {
        Params {
            chunk_ns: 20 * S,
            chunk_tail_min_ns: 10 * S,
            presence_min_ns: 1_500_000_000,
            word_gap_split_ns: S,
            cap_deadline_ns: 600 * S,
            watermark_persist_ns: 60 * S,
            sound_only: true,
            mic_gate: true,
            mic_gate_dbfs: -38.0,
            mic_gate_over_floor_db: 15.0,
            mic_gate_min_ns: 2 * S,
            mic_gate_frame_share: 0.75,
            mic_gate_hour_cap: 0.15,
            mic_bleed_share: 0.5,
            line_min_words: 3,
            line_min_letters: 12,
            line_piece_max_ns: 45 * S,
            line_piece_min_ns: 30 * S,
            line_piece_chars: 1_400,
            line_tail_min_ns: 15 * S,
            detector: Detector::Grid,
            grid_fraction: 0.15,
            dhash_bits: 10,
            settle_ns: 2 * S,
            motion_min_gap_ns: 60 * S,
            // Day re-run of the night check (8 Dec, lab/embedding-v2-day/2026-12-08): the cap rule missed 6.3% of screen
            // time on 7 Dec (limit 4.0%); periodic, a 5 s probe in motion and a re-anchor every 60 s, missed 3.1-3.9%
            // on 4-7 Dec, within each day's limit, at 2,253 calls on 7 Dec with the reuse below (ceiling 2,726).
            motion_rule: MotionRule::Periodic,
            motion_probe_ns: 5 * S,
            reanchor_ns: 60 * S,
            fold_cosine: 0.92,
            reuse_window: 32,
            reuse_dhash_bits: 6,
            reuse_grid_fraction: 0.10,
            anchors_held: 64,
            anchors_held_bytes: 128 << 20,
            jump_cut_ns: 2 * S,
            worded_candidates_lines: 250,
            worded_candidates_chunks: 250,
            screen_candidates: 100,
            sound_candidates: 30,
            screens_returned: 5,
            sounds_returned: 3,
            worded_floor: 0.70,
            worded_floor_gap: 0.05,
            rerank_keep: 10,
            // The night check's p90 of the spoken questions' best screen and sound; they mark the best entry weak, never
            // hide it (search.rs §4).
            screen_floor: 0.7656,
            sound_floor: 0.7394,
        }
    }
}
impl Params {
    /// Reject values that would break the cutters (zero lengths, shares outside 0..=1).
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(self.chunk_ns >= 5 * S && self.chunk_ns <= 30 * S, "chunk_ns must be 5..30 s");
        anyhow::ensure!(self.chunk_tail_min_ns > 0 && self.chunk_tail_min_ns <= self.chunk_ns, "chunk_tail_min_ns");
        anyhow::ensure!(self.line_piece_min_ns > 0 && self.line_piece_min_ns <= self.line_piece_max_ns, "line piece marks");
        anyhow::ensure!(self.line_piece_chars >= 100, "line_piece_chars");
        anyhow::ensure!(self.settle_ns > 0 && self.jump_cut_ns > 0, "settle_ns/jump_cut_ns");
        anyhow::ensure!(self.motion_min_gap_ns >= S && self.motion_probe_ns >= S && self.reanchor_ns >= S, "motion gaps ≥ 1 s");
        for (name, v) in [("grid_fraction", self.grid_fraction), ("fold_cosine", self.fold_cosine),
            ("reuse_grid_fraction", self.reuse_grid_fraction), ("mic_gate_frame_share", self.mic_gate_frame_share),
            ("mic_gate_hour_cap", self.mic_gate_hour_cap), ("mic_bleed_share", self.mic_bleed_share)] {
            anyhow::ensure!((0.0..=1.0).contains(&v), "{name} must be within 0..1");
        }
        anyhow::ensure!(self.dhash_bits <= 64 && self.reuse_dhash_bits <= 64, "dhash bits ≤ 64");
        anyhow::ensure!(self.reuse_window >= 1 && self.reuse_window <= 256, "reuse_window");
        Ok(())
    }
}

fn current_cell() -> &'static RwLock<Params> {
    static CELL: OnceLock<RwLock<Params>> = OnceLock::new();
    CELL.get_or_init(|| RwLock::new(Params::default()))
}
/// The parameters in force (the defaults until the app applies a settings block).
pub fn current() -> Params { current_cell().read().unwrap().clone() }
/// Apply a settings block's overrides (a partial JSON object over the defaults). Invalid values keep the previous set.
pub fn set_overrides(overrides: &serde_json::Value) -> anyhow::Result<Params> {
    let mut base = serde_json::to_value(Params::default())?;
    if let (Some(b), Some(o)) = (base.as_object_mut(), overrides.as_object()) {
        for (k, v) in o {
            anyhow::ensure!(b.contains_key(k), "unknown embedding_v2 parameter {k}");
            b.insert(k.clone(), v.clone());
        }
    } else if !overrides.is_null() {
        anyhow::bail!("embedding_v2.params must be an object");
    }
    let p: Params = serde_json::from_value(base)?;
    p.validate()?;
    *current_cell().write().unwrap() = p.clone();
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn defaults_follow_the_spec_and_overrides_apply_partially() {
        let d = Params::default();
        assert_eq!((d.chunk_ns, d.fold_cosine, d.line_min_words, d.line_min_letters), (20 * S, 0.92, 3, 12));
        // The night check measured the mic gate at 0.01% of 24 h of mic time (limit 5%): on.
        assert!(d.mic_gate && d.sound_only, "mic gate and sound-only chunks on (night check 8 Dec; Toby 7 Dec 22:38)");
        d.validate().unwrap();
        let p = set_overrides(&serde_json::json!({"chunk_ns": 10_000_000_000u64, "detector": "and", "dhash_bits": 12})).unwrap();
        assert_eq!((p.chunk_ns, p.detector, p.dhash_bits, p.fold_cosine), (10 * S, Detector::And, 12, 0.92));
        assert!(set_overrides(&serde_json::json!({"nope": 1})).is_err());
        assert!(set_overrides(&serde_json::json!({"fold_cosine": 2.0})).is_err());
        set_overrides(&serde_json::Value::Null).unwrap();
        assert_eq!(current(), Params::default());
    }
}
