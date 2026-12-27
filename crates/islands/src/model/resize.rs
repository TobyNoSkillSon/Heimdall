//! The shared resize (`Ctl::morph`: every island's change of size or place) and the card pieces that ride it
//! (`Ctl::transition_rows`). Mac crew VM run 20261215T174158Z, frame 05 (Reduce Motion, +140 ms): a rewrite added a
//! step row, the job card's footer ("Testing · <1 min") sat at its new place at once while the shape still sprang
//! from its old height, so the edge cut it. The footer was no keyed piece, so no rewrite ever slid it, with or without
//! Reduce Motion; and the resize sprang under Reduce Motion. Pure rules here; the app applies them:
//! - Reduce Motion: a resize or move lands at once (`Motion::Instant`) and kept rows are at their places at once
//!   (fades stay). A hide or show keeps its own plain fade (`toggle`); an arrival out of a click or the notch, and a
//!   thrown island, keep their motion.
//! - Otherwise the footer is a keyed piece (`FOOT_KEY`) that slides on the shape's own spring, started in the same
//!   turn as the shape, so its bottom keeps its pad above the edge the whole way.

/// How the shared resize moves the shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Motion {
    Spring,
    Instant,
}

/// The job card's bottom row in `Body::rows` (no `row:` prefix: it is no plan or step row).
pub const FOOT_KEY: &str = "foot";

/// `arrival`: the island grows out of where it was clicked or out of the notch; `thrown`: it carries a drag's speed.
pub fn resize_motion(reduce: bool, arrival: bool, thrown: bool) -> Motion {
    if reduce && !arrival && !thrown { Motion::Instant } else { Motion::Spring }
}

/// Whether kept card rows slide from their old places (Reduce Motion: they are at their new places at once).
pub fn rows_slide(reduce: bool) -> bool {
    !reduce
}

/// Where a piece laid out from `from` to `to` shows at the shared spring's `progress` (0 at the start, 1 at rest, past
/// 1 in its overshoot): riding, on the edge's own curve; not riding, already at `to`.
pub fn shown_at(from: f64, to: f64, progress: f64, rides: bool) -> f64 {
    if rides { from + (to - from) * progress } else { to }
}

/// Whether a piece whose bottom is at `bottom` is cut by the shape's edge at `edge` (y down).
pub fn cut(bottom: f64, edge: f64) -> bool {
    bottom > edge + 1e-9
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shape's growth spring (`Spring::GROW`: response 0.3 s, damping 0.74) as a unit step, sampled at 120 Hz.
    fn grow_progress() -> Vec<f64> {
        let (response, z) = (0.3_f64, 0.74_f64);
        let w = 2.0 * std::f64::consts::PI / response;
        let wd = w * (1.0 - z * z).sqrt();
        (0..=120)
            .map(|k| {
                let t = k as f64 / 120.0;
                1.0 - (-z * w * t).exp() * ((wd * t).cos() + z / (1.0 - z * z).sqrt() * (wd * t).sin())
            })
            .collect()
    }

    const PAD: f64 = 16.0;
    const FOOT_H: f64 = 26.0;

    /// Frame 05: a step row of 41 pt added; the card's edge springs from 376 to 417 pt.
    fn footer_cut(rides: bool, progress: &[f64]) -> Vec<usize> {
        let (edge0, edge1) = (376.0, 417.0);
        let (foot0, foot1) = (edge0 - PAD - FOOT_H, edge1 - PAD - FOOT_H);
        progress
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                let p = **p;
                let edge = shown_at(edge0, edge1, p, true);
                cut(shown_at(foot0, foot1, p, rides) + FOOT_H, edge)
            })
            .map(|(k, _)| k)
            .collect()
    }

    #[test]
    fn the_spring_samples_overshoot_and_settle() {
        let p = grow_progress();
        assert_eq!(p[0], 0.0);
        assert!(p.iter().cloned().fold(0.0, f64::max) > 1.0, "one small living overshoot");
        assert!((p[120] - 1.0).abs() < 1e-3);
    }

    #[test]
    fn a_footer_laid_out_at_once_is_cut_while_the_card_grows() {
        // The old behaviour: the first ten samples (0 to 75 ms) show the footer's bottom under the edge.
        assert_eq!(footer_cut(false, &grow_progress()), (0..=9).collect::<Vec<_>>());
    }

    #[test]
    fn a_footer_riding_the_shapes_spring_is_never_cut_overshoot_included() {
        assert!(footer_cut(true, &grow_progress()).is_empty());
    }

    #[test]
    fn reduce_motion_lands_the_resize_and_the_rows_at_once() {
        assert_eq!(resize_motion(true, false, false), Motion::Instant);
        assert!(!rows_slide(true));
        // Both at rest in the same turn: progress 1, nothing cut.
        assert!(footer_cut(false, &[1.0]).is_empty() && footer_cut(true, &[1.0]).is_empty());
    }

    #[test]
    fn motion_keeps_its_spring_and_reduce_motion_keeps_arrivals_and_throws() {
        assert_eq!(resize_motion(false, false, false), Motion::Spring);
        assert_eq!(resize_motion(false, true, true), Motion::Spring);
        assert_eq!(resize_motion(true, true, false), Motion::Spring, "an arrival out of a click or the notch");
        assert_eq!(resize_motion(true, false, true), Motion::Spring, "a thrown island lands with its speed");
        assert!(rows_slide(false));
        assert!(!FOOT_KEY.starts_with("row:"), "no plan or step row (`row_order`, the step card's added rows)");
    }
}
