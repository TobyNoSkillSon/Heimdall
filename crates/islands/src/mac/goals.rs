//! Goals, open: direction and where each stands (bug note 2026-11-17T17-25-02, "we need some
//! better visual representation of what they actually do"; 15 Nov 20:52: "just kind of direction... I just point at
//! the goal and we just try to do it"). Short and calm, per active goal:
//! - its symbol on a dark disc (a loop for an ongoing goal; a thin blue ring while a job island of it runs);
//! - its name (two lines at most);
//! - its trail, read left to right: the last two weeks' finished steps as faint ticks on a hairline (one scale for
//!   every goal), the "here" node (blue while work of it runs, white when it moved in the last day, a grey disc when
//!   quiet), then a small grey dot per step still ahead (filled in hand, a ring queued) running to the goal's end, a flag (an
//!   arrow for an ongoing goal). The user removed the progress bars on 15 Nov, so no share is drawn;
//! - where it stands, one line (`now`, kept by Heimdall).
//! The `about` line is no longer drawn (his rule: no explanatory text; the strip says what the goal is doing). Asks
//! are not drawn here (a real block shows on Scheduled's guarantee line). Nothing moves at rest.

use std::collections::HashSet;

use objc2::rc::Retained;
use objc2_app_kit::NSFont;
use objc2_quartz_core::CALayer;

use super::lists::{empty_sign, keyed};
use super::look::*;
use super::marks::*;
use super::parts::Body;
use super::world::Ctx;
use crate::model::due::Cal;
use crate::model::geometry::Rect;
use crate::model::runway::{self, MOMENTUM_DAYS};
use crate::model::{time, Goal, GoalState, Goals, Island, TaskState};

/// The disc's diameter and where text starts.
pub const RING: f64 = 36.0;
pub const GOAL_TEXT_X: f64 = 50.0;
/// A goal's padding above and below.
const PAD_TOP: f64 = 6.0;
const PAD_BOTTOM: f64 = 10.0;
/// Lines a goal's name may take (a long name wraps once, then ends in an ellipsis).
const NAME_LINES: usize = 2;
/// The trail's height.
pub const STRIP_H: f64 = 16.0;
/// The effort ticks, the "here" node and the road's dots.
const TICK_W: f64 = 2.0;
const TICK_PITCH: f64 = 5.0;
const TICK_MAX: f64 = 7.0;
const NODE_D: f64 = 12.0;
const DOT_D: f64 = 7.0;
const DOT_PITCH: f64 = 11.0;
const DOTS_MAX: usize = 10;

fn title_font() -> Retained<NSFont> {
    system(15.5, Weight::Semibold)
}
fn now_font() -> Retained<NSFont> {
    system(13.0, Weight::Medium)
}

/// The open Goals list.
pub fn build(island: &Island, root: &CALayer, y0: f64, width: f64, scale: f64, _open_items: &HashSet<String>, body: &mut Body) -> f64 {
    let ctx = Ctx::current();
    let cal = Cal::current();
    let now = time::now();
    let goals: Vec<Goal> = Goals::parse(&island.raw).into_iter().filter(|g| g.state == GoalState::Active).collect();
    if goals.is_empty() {
        return empty_sign("flag", root, y0 + 8.0, width, scale, body);
    }
    let days: Vec<Vec<usize>> = goals.iter().map(|g| momentum(g, now, &cal)).collect();
    // One scale for every strip: the busiest day of any goal fills the strip.
    let most = days.iter().flatten().copied().max().unwrap_or(0);
    let mut y = y0;
    for (g, d) in goals.iter().zip(&days) {
        let gid = g.id.clone().unwrap_or_else(|| g.key.clone());
        let running = ctx.running.get(&gid).copied().unwrap_or(0);
        y = goal_block(g, d, most, running, now, root, y, width, scale, body);
    }
    y
}

/// Finished steps per day over the strip's two weeks.
pub fn momentum(g: &Goal, now: f64, cal: &Cal) -> Vec<usize> {
    let ats: Vec<f64> = g.tasks.iter().filter(|t| t.state == TaskState::Done).filter_map(|t| t.at).collect();
    runway::per_day(&ats, now, MOMENTUM_DAYS, cal)
}

/// What Goals shows by the clock (its redraw signature): the day the trails end on, and which goals moved in the last
/// day.
pub fn label_sig(raw: &crate::model::Json, now: f64, cal: &Cal) -> String {
    let moved: Vec<bool> = Goals::parse(raw).iter().map(|g| g.moved_recently(now)).collect();
    format!("{:.0}|{moved:?}", cal.start_of_day(now))
}

/// When Goals next reads differently by the clock: the next local midnight (the trails move on), a goal's move turning
/// a day old, or a proposal expiring.
pub fn next_change(raw: &crate::model::Json, now: f64, cal: &Cal) -> Option<f64> {
    let midnight = cal.add_days(1, cal.start_of_day(now));
    let aged = Goals::parse(raw).iter().filter_map(|g| g.moved.map(|m| m + crate::model::goals::RECENT)).filter(|t| *t > now).fold(None, |a: Option<f64>, b| Some(a.map_or(b, |a| a.min(b))));
    [midnight, aged, crate::model::onesys::next_expiry(raw, now)].into_iter().flatten().fold(None, |a: Option<f64>, b| Some(a.map_or(b, |a| a.min(b))))
}

/// The looping icon an ongoing goal shows in its disc ("no completion ring and a looping icon").
pub const ONGOING_SYMBOL: &str = "arrow.triangle.2.circlepath";

/// The goal's disc: its symbol (or the loop) on a dark face; a thin blue ring while work of it runs.
fn disc(symbol: &str, ongoing: bool, running: bool, scale: f64) -> Retained<CALayer> {
    let r = boxed(0.0, 0.0, RING, RING, &track_fill(), RING / 2.0);
    if running {
        r.setBorderColor(Some(&cg(&run_blue())));
        r.setBorderWidth(2.0);
    }
    let inner = boxed(4.0, 4.0, RING - 8.0, RING - 8.0, &rgb(0x141416, 1.0), (RING - 8.0) / 2.0);
    r.addSublayer(&inner);
    let (name, color) = if ongoing { (ONGOING_SYMBOL, run_blue()) } else { (symbol, white(0.92)) };
    let s = symbol_layer(name, 16.0, &[color], Weight::Medium, scale);
    s.setPosition(pt(RING / 2.0, RING / 2.0));
    r.addSublayer(&s);
    r
}

/// Where a goal stands on its trail: work of it running now (blue), moved in the last day (white), quiet (a grey
/// disc). Green stays for finished work only.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Here {
    Running,
    Moved,
    Quiet,
}

/// The trail, `STRIP_H` tall, read left to right: the last two weeks' finished steps as faint ticks on a hairline
/// (one per day, as tall as that day's count on one scale for every goal), the "here" node, then the road ahead, one
/// dot per step still to do (grey: filled in hand, a ring queued; "+N" past ten), ending at the goal's end: a flag, or an
/// arrow for an ongoing goal. Returns its signature.
#[allow(clippy::too_many_arguments)]
fn strip(row: &CALayer, days: &[usize], most: usize, here: Here, in_hand: usize, queued: usize, ongoing: bool, x0: f64, y0: f64, width: f64, scale: f64) -> String {
    let n = days.len();
    let base = y0 + STRIP_H / 2.0;
    let trail_w = n as f64 * TICK_PITCH - (TICK_PITCH - TICK_W);
    row.addSublayer(&boxed(x0, base - 0.5, trail_w, 1.0, &white(0.16), 0.5));
    for (k, c) in days.iter().enumerate() {
        if *c == 0 {
            continue;
        }
        let x = x0 + k as f64 * TICK_PITCH;
        let h = (2.0 + (TICK_MAX - 2.0) * *c as f64 / most.max(1) as f64).min(TICK_MAX);
        row.addSublayer(&boxed(x, base - h, TICK_W, h, &white(if k + 1 == n { 0.7 } else { 0.38 }), 1.0));
    }
    let cx = x0 + trail_w + 6.0 + NODE_D / 2.0;
    let node = match here {
        Here::Running => {
            let d = dot(cx, base, NODE_D, &run_blue());
            glow(&d, &run_blue(), 4.0, 0.6);
            d
        }
        Here::Moved => dot(cx, base, NODE_D, &white(0.95)),
        Here::Quiet => dot(cx, base, NODE_D, &white(0.3)),
    };
    row.addSublayer(&node);
    // The road ahead: a dot per step still to do.
    let mut x = cx + NODE_D / 2.0 + 7.0;
    let total = in_hand + queued;
    let shown = total.min(DOTS_MAX);
    for k in 0..shown {
        let c = x + DOT_D / 2.0;
        // Grey, so the here node is the one bright mark: in hand filled, queued a ring.
        row.addSublayer(&*if k < in_hand { dot(c, base, DOT_D, &white(0.42)) } else { open_dot(c, base, DOT_D, &white(0.3)) });
        x += DOT_PITCH;
    }
    if let Some(p) = plus(total - shown, scale) {
        p.setPosition(pt(x, base - p.bounds().size.height / 2.0));
        row.addSublayer(&p);
        x += p.bounds().size.width + 4.0;
    }
    if total == 0 {
        // Nothing queued: a faint stretch of road, so the direction still shows.
        row.addSublayer(&boxed(x, base - 0.5, 18.0, 1.0, &white(0.16), 0.5));
        x += 22.0;
    }
    let end = symbol_layer(if ongoing { "arrow.right" } else { "flag.fill" }, 11.0, &[white(if total > 0 { 0.7 } else { 0.3 })], Weight::Semibold, scale);
    if x + 12.0 <= width {
        end.setPosition(pt(x + 6.0, base));
        row.addSublayer(&end);
    }
    format!("{days:?}/{most}/{here:?}/{in_hand}/{queued}/{ongoing}")
}

/// One active goal: disc, name, momentum, where it stands.
#[allow(clippy::too_many_arguments)]
fn goal_block(g: &Goal, days: &[usize], most: usize, running: usize, now: f64, root: &CALayer, y0: f64, width: f64, scale: f64, body: &mut Body) -> f64 {
    let tw = width - GOAL_TEXT_X;
    let top = y0 + PAD_TOP;
    let row = keyed(top, width, 0.0);
    let symbol = Some(g.symbol()).filter(|s| symbol_exists(s)).unwrap_or_else(|| "flag".into());
    let d = disc(&symbol, g.ongoing, running > 0, scale);
    d.setPosition(pt(0.0, 0.0));
    row.addSublayer(&d);
    let (t, th) = pitched(&g.title, &title_font(), &ink(), tw, NAME_LINES, 20.0, scale);
    t.setPosition(pt(GOAL_TEXT_X, 0.0));
    row.addSublayer(&t);
    let mut h = th + 5.0;
    let in_hand = g.tasks.iter().filter(|t| t.state == TaskState::Now).count();
    let queued = g.tasks.iter().filter(|t| t.state == TaskState::Next).count();
    let here = if running > 0 { Here::Running } else if g.moved_recently(now) || days.last().is_some_and(|d| *d > 0) { Here::Moved } else { Here::Quiet };
    let ssig = strip(&row, days, most, here, in_hand, queued, g.ongoing, GOAL_TEXT_X, h, width, scale);
    h += STRIP_H;
    if let Some(n) = &g.now {
        // Where it stands, in words (the node already says whether it moved).
        h += 4.0;
        let l = text1(n, &now_font(), &white(0.78), tw, scale);
        l.setPosition(pt(GOAL_TEXT_X, h + (18.0 - l.bounds().size.height) / 2.0));
        row.addSublayer(&l);
        h += 18.0;
    }
    let block_h = h.max(RING);
    row.setBounds(cgr(Rect::new(0.0, 0.0, width, block_h)));
    root.addSublayer(&row);
    let sig = [g.title.clone(), g.ongoing.to_string(), ssig, g.now.clone().unwrap_or_default(),
               g.moved_recently(now).to_string(), (running > 0).to_string(), symbol, format!("{width:.0}")].join("\u{1}");
    body.rows.insert(format!("goal:{}", g.key), (row, sig));
    top + block_h + PAD_BOTTOM
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::jobj;

    /// Bug note 2026-11-17T17-25-02: each active goal is its name, its momentum (finished steps per day, one scale
    /// for all goals), dots for the steps in hand and ahead, and where it stands. No about line, no bar, no proposal
    /// ghosts or Yes/No, whatever an old file still holds. Paused goals are not drawn.
    /// Run by `mac::tests::appkit_renders`, in one process with the other AppKit renders (TST-11).
    pub(crate) fn goals_draw_name_momentum_steps_and_status() {
        let now = time::now();
        let day0 = Cal::current().start_of_day(now);
        let (a, b) = (day0 + (now - day0) * 0.5, day0 + (now - day0) * 0.25);
        let island = Island::new("goals", jobj! {"preset": "todo", "list": "goals", "goals": [
            {"id": "g-ship", "title": "Ship Heimdall publicly", "about": "The public release", "now": "Designing the lists", "tasks": [
                {"id": "t1", "title": "Done one", "state": "done", "at": a}, {"id": "t0", "title": "Done two", "state": "done", "at": b},
                {"id": "t2", "title": "Build day columns", "state": "now"}, {"id": "t3", "title": "Shadow job", "state": "next"}]},
            {"id": "g-plain", "title": "Get a job"},
            {"id": "g-old", "title": "Paused", "state": "paused"}],
            "proposals": [{"id": "p1", "title": "Prepare CV drafts", "kind": "step", "goal": "g-ship"}, {"id": "g-new", "title": "New goal", "kind": "goal"}]});
        let root = layer();
        let mut body = Body::empty();
        build(&island, &root, 0.0, 328.0, 2.0, &HashSet::new(), &mut body);
        let mut keys: Vec<&str> = body.rows.keys().map(|s| s.as_str()).collect();
        keys.sort();
        assert_eq!(keys, ["goal:g-plain", "goal:g-ship"]);
        assert!(body.regions.is_empty(), "nothing to click: no Yes, No or why");
        let sig = |k: &str| body.rows[k].1.split('\u{1}').map(str::to_owned).collect::<Vec<_>>();
        let ship = sig("goal:g-ship");
        assert!(ship[2].ends_with(", 2]/2/Moved/1/1/false"), "two finished today on the shared scale, moved, one step in hand, one queued: {}", ship[2]);
        assert_eq!(ship[3], "Designing the lists");
        assert!(!body.rows["goal:g-ship"].1.contains("The public release"), "no about line");
        // A goal with nothing finished is its name and a flat strip; where it stands adds one line.
        let h = |k: &str| body.rows[k].0.bounds().size.height;
        assert_eq!(h("goal:g-plain"), 20.0 + 5.0 + STRIP_H);
        assert_eq!(h("goal:g-ship"), 20.0 + 5.0 + STRIP_H + 4.0 + 18.0);
        // The trails move on at midnight: the timer wakes then at the latest, and the signature names the day.
        let cal = Cal::current();
        assert!(next_change(&island.raw, now, &cal).is_some_and(|t| t > now && t <= cal.add_days(1, cal.start_of_day(now)).unwrap() + 0.5));
        assert!(label_sig(&island.raw, now, &cal).starts_with(&format!("{:.0}|", cal.start_of_day(now))));
    }

    /// An ongoing goal draws the loop in its disc; nothing at all is the empty sign; a long name wraps to two lines at
    /// most.
    /// Run by `mac::tests::appkit_renders`, in one process with the other AppKit renders (TST-11).
    pub(crate) fn an_ongoing_goal_draws_a_loop_a_long_name_wraps_twice_and_none_is_the_empty_sign() {
        let island = Island::new("goals", jobj! {"preset": "todo", "list": "goals", "goals": [
            {"id": "g-better", "title": "Improve Heimdall and Arsenal", "ongoing": true, "now": "Menu lag cut"},
            {"id": "g-long", "title": "The long shot: I set direction, my shadow carries the iterations and the crew improves everything my way, every day"}]});
        let parsed = Goals::parse(&island.raw);
        assert!(parsed[0].ongoing && !parsed[1].ongoing);
        let mut body = Body::empty();
        build(&island, &layer(), 0.0, 328.0, 2.0, &HashSet::new(), &mut body);
        assert_eq!(body.rows["goal:g-better"].1.split('\u{1}').nth(1), Some("true"));
        assert_eq!(body.rows["goal:g-long"].0.bounds().size.height, 40.0 + 5.0 + STRIP_H, "two name lines at most");
        let empty = Island::new("goals", jobj! {"preset": "todo", "list": "goals", "goals": [], "proposals": [{"id": "g-job", "title": "Get a job", "kind": "goal"}]});
        let mut body = Body::empty();
        build(&empty, &layer(), 0.0, 328.0, 2.0, &HashSet::new(), &mut body);
        assert!(body.rows.contains_key("empty") && body.rows.len() == 1, "a leftover proposal draws nothing");
    }
}
