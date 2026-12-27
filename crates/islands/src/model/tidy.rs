//! The right-hand column tidies itself (bug notes 2026-11-30T09-45-54 and 2026-11-30T09-46-45). Toby, 30 Nov 09:45,
//! over twelve pills of five widths, days-old viewers and raw red error text: "btw this is ugluy"; 09:48: "a nicer
//! islands allocation on the sidebar, allocation that is automatic without mine or yours intervention".
//!
//! - Ageing: a closed finished or failed job leaves by itself once nobody has touched it for a while (`idle_for`).
//!   Touched means its file changed: Heimdall rewrote it, or Toby opened or closed it (each click writes `expanded`).
//!   Documents never age: a viewer or report island goes only when Toby closes it or tells Heimdall to (Toby, 30 Nov
//!   12:49: "I want them to disappear only when I close them or I tell you to close them. I don't want them to just
//!   vanish."). Running and waiting work, anything open, asking for attention, or placed by hand never ages.
//! - Every island always shows: no folding into a summary pill (Toby, 30 Nov 18:15: "I want all of the islands to be
//!   always shown").
//!
//! Pure: the helper (`mac/app.rs`) asks it what leaves when.

use super::{Attention, Island};

/// How long an untouched closed job island stays, by its state (seconds). Heimdall closes a finished job itself within minutes (`binding::RESULT_GRACE`, `DONE_SHOWN_FOR`); this is the
/// backstop for one it lost track of.
pub const DONE_IDLE: f64 = 30.0 * 60.0;
/// A failure stays long enough to be seen, then goes: the thread keeps the reason.
pub const FAILED_IDLE: f64 = 2.0 * 3600.0;

/// What an island is, for tidying.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Viewer,
    Report,
    Done,
    Failed,
    /// Running or waiting work, plan lists, notes and anything else: never ages.
    Keep,
}

pub fn kind(i: &Island) -> Kind {
    match (i.look(), i.preset(), i.state()) {
        ("viewer", _, _) => Kind::Viewer,
        ("failed", _, _) => Kind::Failed,
        ("result", "task", "done") => Kind::Done,
        ("result", _, _) => Kind::Report,
        _ => Kind::Keep,
    }
}

/// A closed island standing in the right column's turn: not open, asking, hidden or placed by hand.
fn resting(i: &Island) -> bool {
    !(i.expanded() || i.hidden() || Attention::of(i).is_some() || i.position().is_some() || i.edge_y().is_some() || i.side().as_deref() != Some("right"))
}

/// How long it may sit untouched, closed; `None`: it stays until closed (every document, and all work in hand).
pub fn idle_for(i: &Island) -> Option<f64> {
    if !resting(i) {
        return None;
    }
    match kind(i) {
        Kind::Done => Some(DONE_IDLE),
        Kind::Failed => Some(FAILED_IDLE),
        Kind::Viewer | Kind::Report | Kind::Keep => None,
    }
}

/// When it leaves (epoch seconds), last touched at `touched`; `None`: it stays.
pub fn leaves_at(i: &Island, touched: f64) -> Option<f64> {
    idle_for(i).map(|d| touched + d)
}

/// The height a dock keeps for an island thrown to it (`edgeY`): the left dock keeps it; the right column packs from
/// its top in dock order, so no thrown island leaves a gap above the rest (Toby, 30 Nov 18:15, "Job hunt" pinned high
/// over an empty stretch: "That's ugly as fuck").
pub fn pin(side: &str, edge_y: Option<f64>) -> Option<f64> {
    if side == "right" { None } else { edge_y }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobj;

    fn i(id: &str, raw: crate::model::Json) -> Island {
        Island::new(id, raw)
    }

    #[test]
    fn what_ages_and_how_long() {
        let viewer = i("v", jobj! {"preset": "viewer", "title": "Job hunt", "path": "/tmp/a.html"});
        let report = i("r", jobj! {"preset": "result", "state": "done", "title": "Bielik 11B"});
        let done = i("d", jobj! {"preset": "task", "state": "done", "title": "Tests"});
        let failed = i("f", jobj! {"preset": "task", "state": "failed", "title": "Library index", "summary": "Claude Code can't use your Claude account"});
        let running = i("w", jobj! {"preset": "task", "state": "running", "title": "Build"});
        let waiting = i("q", jobj! {"preset": "task", "state": "waiting", "title": "Ask"});
        let goals = i("goals", jobj! {"preset": "todo", "list": "goals", "title": "Goals"});
        assert_eq!(leaves_at(&done, 100.0), Some(100.0 + DONE_IDLE));
        assert_eq!(leaves_at(&failed, 100.0), Some(100.0 + FAILED_IDLE));
        for keep in [&viewer, &report, &running, &waiting, &goals] {
            assert_eq!(leaves_at(keep, 100.0), None, "{}", keep.id);
        }
    }

    /// Toby, 30 Nov 12:49: "I want them to disappear only when I close them or I tell you to close them. I don't want
    /// them to just vanish." A viewer or report island, never opened or opened and closed again, never leaves by
    /// itself, however long it sits.
    #[test]
    fn a_document_island_never_leaves_by_itself() {
        let kept = i("task-renders", jobj! {"preset": "result", "title": "Renders", "open": "/tmp/r.html", "expanded": false,
            "report": {"thread": "mcp:r", "at": 1}});
        let viewed = i("view-plan", jobj! {"preset": "viewer", "title": "Fix-round plan", "path": "/tmp/p.html", "expanded": false});
        for d in [&kept, &viewed] {
            assert_eq!(kind(d), if d.id == "view-plan" { Kind::Viewer } else { Kind::Report });
            assert_eq!(leaves_at(d, 0.0), None, "{} never ages", d.id);
        }
    }

    #[test]
    fn open_asking_or_placed_by_hand_never_ages() {
        for raw in [
            jobj! {"preset": "task", "state": "failed", "expanded": true},
            jobj! {"preset": "task", "state": "done", "attention": "waiting"},
            jobj! {"preset": "task", "state": "failed", "position": {"x": 20, "y": 160}},
            jobj! {"preset": "task", "state": "failed", "edgeY": 300},
            jobj! {"preset": "task", "state": "done", "side": "left"},
        ] {
            assert_eq!(leaves_at(&i("x", raw.clone()), 0.0), None, "{raw:?}");
        }
    }

    /// Toby's 18:15 column: "Job hunt" once thrown high, four islands under it. Packed, each starts 8 pt under the last.
    #[test]
    fn the_right_column_packs_from_its_top_whatever_was_thrown_high() {
        use crate::model::geometry::Size;
        let sizes = vec![Size::new(130.0, 36.0), Size::new(200.0, 36.0), Size::new(230.0, 36.0), Size::new(240.0, 36.0), Size::new(280.0, 36.0)];
        let thrown = [Some(180.0), None, None, None, None];
        let pins: Vec<Option<f64>> = thrown.iter().map(|p| pin("right", *p)).collect();
        let slots = crate::model::edge_column(&sizes, &pins, 1728.0, 447.0, 44.0, 1079.0, 8.0, 8.0, &[]);
        for w in slots.windows(2) {
            assert!((w[1].min_y() - w[0].max_y() - 8.0).abs() < 0.5, "no gap: {:?} then {:?}", w[0], w[1]);
        }
        // Right-aligned, each as wide as it is.
        for (r, s) in slots.iter().zip(&sizes) {
            assert_eq!((r.w, r.max_x()), (s.w, 1728.0 - 8.0));
        }
        assert_eq!(pin("left", Some(180.0)), Some(180.0), "the left dock keeps a thrown height");
    }
}
