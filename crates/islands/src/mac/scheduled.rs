//! Scheduled, open: time ahead as a picture (bug note 2026-11-17T17-25-02, "Scheduled island is
//! broken… we need some better visual representation of what they actually do"; the one system:
//! `docs/one-system.md`).
//!
//! - The guarantee line only when it has something to say: an orange dot with the first thing that waits on the user
//!   (a missed promise, an approval), its line, its choices and "+N"; or "Not sure" with the quartered ring. When
//!   nothing waits it draws nothing (his rule: no reassurance lines).
//! - The week: seven day columns from today, midnight at the top and the next midnight at the bottom, the night hours
//!   shaded, faint rules at 06, 12 and 18, the part of today already gone dimmed above a white now line. A white mark per promise at its hour,
//!   an orange one for a missed promise (at the top of today), a dashed orange one where the front proposal would go (it waits on his yes); marks at one time
//!   sit side by side. Promises past the week stand as dots in a slim column on the right with "+N".
//! - The rows, as Today draws its own: the time, a bar in the mark's colour, the title (two lines at most). A missed
//!   promise the guarantee line already asks about is not drawn twice. Six rows, then "› N later", which unfolds.
//!
//! Done items never draw. The now line moves in half-hour steps on a one-shot timer; nothing moves at rest.

use std::collections::HashSet;

use objc2::rc::Retained;
use objc2_app_kit::NSColor;
use objc2_quartz_core::CALayer;

use super::draw::CgPath;
use super::lists::{keyed, waiting_color};
use super::look::*;
use super::marks::*;
use super::parts::{Body, Control, HitRegion};
use super::world::Ctx;
use crate::model::due::Cal;
use crate::model::geometry::Rect;
use crate::model::onesys::{self, Guarantee, Proposal};
use crate::model::runway::{self, DAYS, MISSED_AFTER};
use crate::model::{time, Island};

/// The rows' grid: the time, the bar and where titles start.
pub const LEAD_W: f64 = 74.0;
const BAR_X: f64 = 76.0;
const BAR_W: f64 = 3.0;
const TEXT_X: f64 = 90.0;
/// The week: its height (midnight to midnight), the gap between columns, the labels under it, the "later" column.
pub const WEEK_H: f64 = 84.0;
const COL_GAP: f64 = 4.0;
const LABELS_H: f64 = 20.0;
const LATER_W: f64 = 16.0;
/// A mark: its height and the least distance between two in a column.
const MARK_H: f64 = 5.0;
const MARK_PITCH: f64 = 6.5;
/// The night hours shaded in each column.
const NIGHT_END_H: f64 = 7.0;
const NIGHT_START_H: f64 = 22.0;
/// Rows before "N later".
const OPEN_CAP: usize = 6;
/// The open-items key that unfolds every row.
pub const ALL_KEY: &str = "scheduled:all";
/// The now line's step: the week is redrawn this often while open.
const TICK_STEP: f64 = 1800.0;
const RING_D: f64 = 14.0;
const GU_TEXT_X: f64 = 24.0;
const CHIP_H: f64 = 28.0;
/// A promise row's tick ring: the width it takes at the row's right end.
const TICK_W: f64 = 26.0;

fn title_f() -> Retained<objc2_app_kit::NSFont> {
    system(14.5, Weight::Medium)
}
fn line_f() -> Retained<objc2_app_kit::NSFont> {
    system(12.5, Weight::Regular)
}

/// What a mark and its row's bar say.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Ahead,
    /// Due within the hour or just now.
    Now,
    /// Due more than an hour ago, not done.
    Missed,
    /// The front proposal, at the place it would take.
    Ghost,
}

fn kind_color(k: Kind) -> Retained<NSColor> {
    match k {
        Kind::Ahead => white(0.42),
        Kind::Now => white(1.0),
        Kind::Missed => waiting_color(),
        Kind::Ghost => waiting_color(),
    }
}

fn mark_color(k: Kind) -> Retained<NSColor> {
    match k {
        Kind::Ahead => white(0.72),
        k => kind_color(k),
    }
}

fn kind_of(due: f64, now: f64) -> Kind {
    if due < now - MISSED_AFTER {
        Kind::Missed
    } else if due <= now + 3600.0 {
        Kind::Now
    } else {
        Kind::Ahead
    }
}

/// The quartered ring of "Not sure".
fn unsure_ring() -> Retained<CALayer> {
    let r = boxed(0.0, 0.0, RING_D, RING_D, &clear(), RING_D / 2.0);
    r.setBorderColor(Some(&cg(&white(0.55))));
    r.setBorderWidth(1.5);
    for start in [0.0, std::f64::consts::PI] {
        let p = CgPath::new();
        let c = RING_D / 2.0;
        p.move_to(c, c);
        p.arc(c, c, c, start - std::f64::consts::FRAC_PI_2, start, false);
        p.line_to(c, c);
        let s = objc2_quartz_core::CAShapeLayer::new();
        no_implicit(&s);
        s.setFrame(cgr(Rect::new(0.0, 0.0, RING_D, RING_D)));
        s.setPath(Some(p.cg()));
        s.setFillColor(Some(&cg(&white(0.55))));
        r.addSublayer(&s);
    }
    r.setOpacity(0.8);
    r
}

fn waiting_dot() -> Retained<CALayer> {
    let d = boxed(0.0, 0.0, RING_D, RING_D, &waiting_color(), RING_D / 2.0);
    glow(&d, &waiting_color(), 4.0, 0.5);
    d
}

/// The guarantee line, only when something waits or Heimdall is not sure. Returns where the week starts.
#[allow(clippy::too_many_arguments)]
fn guarantee(raw: &crate::model::Json, ctx: &Ctx, now: f64, root: &CALayer, y0: f64, w: f64, scale: f64, open_items: &HashSet<String>, body: &mut Body) -> f64 {
    let g = onesys::guarantee(raw, now);
    if matches!(g, Guarantee::Quiet { .. }) {
        return y0 + 2.0;
    }
    let row = keyed(y0, w, 0.0);
    let top = 2.0;
    let tw = w - GU_TEXT_X;
    let place_ring = |r: Retained<CALayer>| {
        r.setPosition(pt(0.0, top + 3.0));
        row.addSublayer(&r);
    };
    let mut h = top;
    let mut sig = vec![];
    // A heading and a quiet line under it (with "+N" on its right).
    let heading = |title: &str, symbol: Option<String>, line: String, more: usize, h: &mut f64| {
        let (t, th) = pitched(title, &title_f(), &ink(), tw, 2, 20.0, scale);
        t.setPosition(pt(GU_TEXT_X, *h));
        row.addSublayer(&t);
        *h += th;
        let pl = plus(more, scale);
        let pw = pl.as_ref().map(|p| p.bounds().size.width + 8.0).unwrap_or(0.0);
        let mut x = GU_TEXT_X;
        if let Some(s) = symbol {
            let sl = symbol_layer(&s, 11.0, &[white(0.55)], Weight::Medium, scale);
            sl.setPosition(pt(x + 5.5, *h + 9.0));
            row.addSublayer(&sl);
            x += 17.0;
        }
        if !line.is_empty() || pl.is_some() {
            if !line.is_empty() {
                let l = text1(&line, &line_f(), &white(0.55), w - x - pw, scale);
                l.setPosition(pt(x, *h + (18.0 - l.bounds().size.height) / 2.0));
                row.addSublayer(&l);
            }
            if let Some(p) = &pl {
                p.setPosition(pt(w - p.bounds().size.width, *h + (18.0 - p.bounds().size.height) / 2.0));
                row.addSublayer(p);
            }
            *h += 18.0;
        }
    };
    match &g {
        Guarantee::Quiet { .. } => {}
        Guarantee::Waiting { first, more } => {
            place_ring(waiting_dot());
            let goal = first.goal.as_deref().and_then(|g| ctx.goal(g));
            // "Missed: X" is said by the orange dot and the week; the title is the promise itself.
            let title = first.title.strip_prefix("Missed:").map(str::trim_start).unwrap_or(&first.title);
            let line = [goal.map(|g| g.title.clone()), first.line.clone()].into_iter().flatten().collect::<Vec<_>>().join(" · ");
            heading(title, goal.map(|g| g.symbol.clone()).filter(|s| symbol_exists(s)), line.clone(), *more, &mut h);
            // The choices, the first one primary (white); one shows what was picked until the sweep moves on.
            let chosen = first.choices.iter().find(|c| open_items.contains(&format!("chose:{}:{}", first.id, c.action)));
            if !first.choices.is_empty() {
                h += 9.0;
                let mut x = GU_TEXT_X;
                let f = system(13.0, Weight::Semibold);
                for (k, c) in first.choices.iter().enumerate() {
                    let picked = chosen.is_some_and(|p| p.action == c.action);
                    let primary = if chosen.is_some() { picked } else { k == 0 };
                    let t = text1(&c.label, &f, &*if primary { black() } else if chosen.is_some() { ink3() } else { white(1.0) }, w - x - 26.0, scale);
                    let cw = t.bounds().size.width + 26.0 + if picked { 16.0 } else { 0.0 };
                    if x + cw > w + 0.5 {
                        break;
                    }
                    row.addSublayer(&boxed(x, h, cw, CHIP_H, &*if primary { rgb(0xF5F5F5, 1.0) } else { track_fill() }, CHIP_H / 2.0));
                    let mut tx = x + 13.0;
                    if picked {
                        let ck = symbol_layer("checkmark", 11.0, &[black()], Weight::Bold, scale);
                        ck.setPosition(pt(tx + 5.0, h + CHIP_H / 2.0));
                        row.addSublayer(&ck);
                        tx += 16.0;
                    }
                    t.setPosition(pt(tx, h + (CHIP_H - t.bounds().size.height) / 2.0));
                    row.addSublayer(&t);
                    if chosen.is_none() {
                        body.regions.push(HitRegion { rect: Rect::new(x, y0 + h, cw, CHIP_H), control: Control::Waiting { id: first.id.clone(), action: c.action.clone(), label: c.label.clone() } });
                    }
                    x += cw + 7.0;
                }
                h += CHIP_H;
            }
            sig.push(format!("w{}|{title}|{line}|{more}|{:?}|{:?}", first.id, first.choices, chosen.map(|c| &c.action)));
        }
        Guarantee::Unsure { first, more } => {
            place_ring(unsure_ring());
            let text = first.text(now);
            heading("Not sure", None, text.clone(), *more, &mut h);
            sig.push(format!("u{text}|{more}"));
        }
        Guarantee::Stale { checked } => {
            place_ring(unsure_ring());
            let text = match checked {
                Some(c) => format!("Not checked for {}", onesys::minutes(now - c)),
                None => "Not checked yet".into(),
            };
            heading("Not sure", None, text.clone(), 0, &mut h);
            sig.push(format!("s{text}"));
        }
    }
    h += 14.0;
    row.setBounds(cgr(Rect::new(0.0, 0.0, w, h)));
    root.addSublayer(&row);
    sig.push(format!("{w:.0}"));
    body.rows.insert("guarantee".into(), (row, sig.join("\u{1}")));
    y0 + h + 4.0
}

/// One mark on the week: when, what it says.
struct Mark {
    due: f64,
    kind: Kind,
}

/// The week: seven day columns, the night shaded, today's past dimmed under the now line, a mark per promise;
/// a slim column of dots for what lies past the week. Returns its bottom.
#[allow(clippy::too_many_arguments)]
fn week(marks: &[Mark], later: usize, now: f64, cal: &Cal, root: &CALayer, y0: f64, w: f64, scale: f64, body: &mut Body) -> f64 {
    let g = keyed(y0, w, WEEK_H + LABELS_H);
    let days_w = if later > 0 { w - LATER_W - COL_GAP - 2.0 } else { w };
    let cw = (days_w - COL_GAP * (DAYS - 1) as f64) / DAYS as f64;
    let today = cal.start_of_day(now);
    let now_y = WEEK_H * runway::day_frac(now, cal);
    let mut sig = vec![format!("{now_y:.0}"), format!("{w:.0}")];
    for d in 0..DAYS {
        let x = d as f64 * (cw + COL_GAP);
        let col = boxed(x, 0.0, cw, WEEK_H, &white(0.11), 6.0);
        col.setMasksToBounds(true);
        let night = rgb(0x000000, 0.62);
        // Hours placed by the day's true length, as the marks are (a clock-change day is 23 or 25 hours).
        let day = cal.add_days(d as i64, today).unwrap_or(today + d as f64 * 86400.0);
        let y_of = |hr: f64| WEEK_H * cal.at_time(hr as i64, 0, 0, day + 12.0 * 3600.0).map(|t| runway::day_frac(t, cal)).unwrap_or(hr / 24.0);
        let (n1, n2) = (y_of(NIGHT_END_H), y_of(NIGHT_START_H));
        col.addSublayer(&boxed(0.0, 0.0, cw, n1, &night, 0.0));
        col.addSublayer(&boxed(0.0, n2, cw, WEEK_H - n2, &night, 0.0));
        for hr in [6.0, 12.0, 18.0] {
            col.addSublayer(&boxed(0.0, y_of(hr), cw, 1.0, &white(0.07), 0.0));
        }
        if d == 0 {
            // What is gone of today, dimmed (every column keeps one midnight-to-midnight scale).
            col.addSublayer(&boxed(0.0, 0.0, cw, now_y, &rgb(0x000000, 0.4), 0.0));
        }
        g.addSublayer(&col);
        // The column's marks, by hour; a missed promise from an earlier day sits at the top of today.
        let mine: Vec<&Mark> = marks
            .iter()
            .filter(|m| match m.kind {
                // Anything due before today (missed, or just past midnight) sits at the top of today.
                _ if m.due < today => d == 0,
                _ => runway::day_index(m.due, now, cal) == Some(d),
            })
            .collect();
        let want: Vec<f64> = mine.iter().map(|m| if m.due < today { 0.0 } else { WEEK_H * runway::day_frac(m.due, cal) }).collect();
        let half = MARK_H / 2.0 + 1.0;
        // Marks at one time sit side by side at that hour; the rows of them stay apart and inside the column.
        let (row_want, place) = runway::side_by_side(&want, MARK_PITCH, 4);
        let row_ys = runway::stack(&row_want, MARK_PITCH, half, WEEK_H - half);
        for (m, (r, k, n)) in mine.iter().zip(place) {
            let y = row_ys[r];
            let gap = 2.0;
            let mw = (cw - 8.0 - gap * (n - 1) as f64) / n as f64;
            let mx = x + 4.0 + k as f64 * (mw + gap);
            if m.kind == Kind::Ghost {
                g.addSublayer(&dashed_box(mx, y - MARK_H / 2.0, mw, MARK_H, MARK_H / 2.0, &mark_color(m.kind), 1.0, (2.0, 1.5)));
            } else {
                let b = boxed(mx, y - MARK_H / 2.0, mw, MARK_H, &mark_color(m.kind), MARK_H / 2.0);
                if m.kind == Kind::Missed {
                    glow(&b, &waiting_color(), 3.0, 0.45);
                }
                g.addSublayer(&b);
            }
            sig.push(format!("{d}:{y:.0}:{:?}", m.kind));
        }
        let name = if d == 0 { "Today".to_owned() } else { cal.weekday(cal.add_days(d as i64, today).unwrap_or(today) + 12.0 * 3600.0) };
        let f = system(11.0, if d == 0 { Weight::Semibold } else { Weight::Medium });
        let l = text1(&name, &f, &white(if d == 0 { 0.96 } else { 0.42 }), cw + COL_GAP, scale);
        l.setPosition(pt(x + (cw - l.bounds().size.width) / 2.0, WEEK_H + 16.0 - f.ascender()));
        g.addSublayer(&l);
        sig.push(name);
    }
    // Now: a white line across today's column with a dot on its left edge.
    g.addSublayer(&boxed(0.0, now_y - 0.75, cw, 1.5, &white(1.0), 0.75));
    g.addSublayer(&dot(0.0, now_y, 6.0, &white(1.0)));
    if later > 0 {
        let x = w - LATER_W;
        let n = later.min(8);
        for k in 0..n {
            g.addSublayer(&dot(x + LATER_W / 2.0, 6.0 + k as f64 * 8.0, 5.0, &white(0.55)));
        }
        if let Some(p) = plus(later, scale) {
            p.setPosition(pt(x + (LATER_W - p.bounds().size.width) / 2.0, WEEK_H + 16.0 - digits(11.5, Weight::Semibold).ascender()));
            g.addSublayer(&p);
        }
        sig.push(format!("later{later}"));
    }
    root.addSublayer(&g);
    body.rows.insert("week".into(), (g, sig.join("\u{1}")));
    y0 + WEEK_H + LABELS_H
}

/// A row's time: "23:00" today, "Fri 10:00" within the week, then "12 Dec"; a missed one keeps its own time.
fn lead(due: f64, kind: Kind, now: f64, cal: &Cal) -> String {
    let (h, m) = cal.hour_minute(due);
    match kind {
        Kind::Missed if cal.days(due, now) == 0 => format!("{h:02}:{m:02}"),
        Kind::Missed if cal.days(due, now) < 7 => format!("{} {h:02}:{m:02}", cal.weekday(due)),
        Kind::Missed => cal.day_month(due),
        _ => onesys::sched_lead(due, now, cal),
    }
}

enum Row<'a> {
    Promise(&'a crate::model::PlanItem),
    Ghost(&'a Proposal, usize),
}

/// The open Scheduled list.
#[allow(clippy::too_many_arguments)]
pub fn build(island: &Island, root: &CALayer, y0: f64, w: f64, scale: f64, open_items: &HashSet<String>, body: &mut Body, cal: &Cal) -> f64 {
    let ctx = Ctx::current();
    let now = time::now();
    let raw = &island.raw;
    let mut y = guarantee(raw, &ctx, now, root, y0, w, scale, open_items, body);
    let promises = onesys::promises(raw);
    let front = onesys::front(raw, now);
    let week_end = cal.add_days(DAYS as i64, cal.start_of_day(now)).unwrap_or(now + DAYS as f64 * 86400.0);
    let mut marks: Vec<Mark> = promises.iter().filter_map(|p| p.due).filter(|d| *d < week_end).map(|d| Mark { due: d, kind: kind_of(d, now) }).collect();
    if let Some(d) = front.as_ref().and_then(|f| f.0.due).filter(|d| *d >= now && *d < week_end) {
        marks.push(Mark { due: d, kind: Kind::Ghost });
    }
    let later = promises.iter().filter_map(|p| p.due).filter(|d| *d >= week_end).count();
    y = week(&marks, later, now, cal, root, y, w, scale, body) + 12.0;

    let asked = runway::asked_sources(raw);
    // Items with no time (Morgan item 12, 3 Dec: reminders imported from macOS Reminders without a date never drew,
    // so half of what the agent put here could not be seen) stand after the dated ones, with no time in the lead.
    let undated = onesys::undated(raw);
    let mut rows: Vec<(f64, Row)> = promises
        .iter()
        .chain(undated.iter())
        .filter(|p| !(p.due.is_some_and(|d| kind_of(d, now) == Kind::Missed) && p.id.as_ref().is_some_and(|id| asked.contains(id))))
        .map(|p| (p.due.unwrap_or(f64::MAX), Row::Promise(p)))
        .collect();
    if let Some((p, n)) = &front {
        rows.push((p.due.unwrap_or(f64::MAX), Row::Ghost(p, *n)));
    }
    rows.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    if rows.is_empty() {
        return y - 12.0;
    }
    let all = open_items.contains(ALL_KEY);
    let shown = if all || rows.len() <= OPEN_CAP + 1 { rows.len() } else { OPEN_CAP };
    let mut last_day: Option<i64> = None;
    for (due, r) in rows.iter().take(shown) {
        let due = *due;
        let (key, title, ghost) = match r {
            Row::Promise(p) => (p.key.clone(), p.title.clone(), None),
            Row::Ghost(p, n) => (p.id.clone(), p.title.clone(), Some((*p, *n))),
        };
        let kind = if ghost.is_some() { Kind::Ghost } else { kind_of(due, now) };
        // A new day opens with a little air.
        let day = if due < f64::MAX { cal.days(now, due).max(0) } else { i64::MAX };
        if last_day.is_some_and(|d| d != day) {
            y += 6.0;
        }
        last_day = Some(day);
        let lead_s = if due < f64::MAX { lead(due, kind, now, cal) } else { String::new() };
        let answered = ghost.is_some_and(|(p, _)| open_items.contains(&format!("yes:{}", p.id)));
        let why_open = ghost.is_some_and(|(p, _)| p.why.is_some() && open_items.contains(&format!("why:{}", p.id)));
        let yes = ghost.map(|_| yes_chip(answered, scale));
        let pl = ghost.and_then(|(_, n)| plus(n, scale));
        let pw = pl.as_ref().map(|p| p.bounds().size.width + 7.0).unwrap_or(0.0);
        let right = w - pw;
        let yw = yes.as_ref().map(|y| y.1 + 7.0).unwrap_or(0.0);
        // A promise's tick ring at the row's right end (Morgan item 12): his click ticks it off, and it leaves.
        let tick_w = if ghost.is_none() { TICK_W } else { 0.0 };
        let yw = yw + tick_w;
        let title_c = match kind {
            Kind::Ghost => white(0.78),
            _ => ink(),
        };
        let (t, th) = pitched(&title, &title_f(), &title_c, right - yw - TEXT_X, 2, 19.0, scale);
        let inner = th.max(19.0).max(if ghost.is_some() { YES_H } else { 0.0 });
        let h = inner + 9.0;
        let row = keyed(y, w, 0.0);
        let mid = 4.5 + inner / 2.0;
        let lead_c = match kind {
            Kind::Missed => waiting_color(),
            Kind::Now => ink(),
            _ => white(0.55),
        };
        let lf = digits(12.5, if kind == Kind::Now { Weight::Semibold } else { Weight::Medium });
        let l = text1(&lead_s, &lf, &lead_c, LEAD_W, scale);
        l.setPosition(pt(0.0, mid - l.bounds().size.height / 2.0));
        row.addSublayer(&l);
        // The bar, as long as the title, in the mark's colour; a proposal's is dashed.
        let bar_h = inner - 4.0;
        if kind == Kind::Ghost {
            row.addSublayer(&dashed_box(BAR_X, 6.5, BAR_W, bar_h, BAR_W / 2.0, &kind_color(kind), 1.0, (2.0, 1.5)));
        } else {
            row.addSublayer(&boxed(BAR_X, 6.5, BAR_W, bar_h, &kind_color(kind), BAR_W / 2.0));
        }
        t.setPosition(pt(TEXT_X, mid - th / 2.0));
        row.addSublayer(&t);
        if let Row::Promise(p) = r {
            let ring = sym("circle", 16.0, &[white(0.45)], scale);
            ring.setPosition(pt(right - TICK_W / 2.0, mid));
            row.addSublayer(&ring);
            body.regions.push(HitRegion { rect: Rect::new(right - TICK_W, y, TICK_W, h), control: Control::Tick { key: p.key.clone(), title: p.title.clone() } });
        }
        let mut total = h;
        if let Some((c, cw)) = &yes {
            c.setPosition(pt(right - cw, mid - YES_H / 2.0));
            row.addSublayer(c);
            if !answered {
                body.regions.push(HitRegion { rect: Rect::new(right - cw - 2.0, y, cw + 4.0, h), control: Control::Yes { list: "scheduled".into(), id: key.clone() } });
            }
        }
        if let Some(p) = &pl {
            p.setPosition(pt(w - p.bounds().size.width, mid - p.bounds().size.height / 2.0));
            row.addSublayer(p);
        }
        if let Some((p, _)) = ghost {
            if p.why.is_some() {
                body.regions.push(HitRegion { rect: Rect::new(0.0, y, right - yw - 4.0, h), control: Control::Disclose { key: format!("why:{}", p.id) } });
            }
            if let (true, Some(why)) = (why_open, &p.why) {
                let wl = text_block(why, &note_font(), &ink2(), w - TEXT_X, scale);
                wl.setPosition(pt(TEXT_X, h + 2.0));
                row.addSublayer(&wl);
                total += 2.0 + wl.bounds().size.height + 6.0;
            }
        }
        row.setBounds(cgr(Rect::new(0.0, 0.0, w, total)));
        root.addSublayer(&row);
        let sig = [title, lead_s, format!("{kind:?}"), answered.to_string(), why_open.to_string(), ghost.map(|g| g.1).unwrap_or(0).to_string(), format!("{w:.0}")].join("\u{1}");
        body.rows.insert(format!("row:{key}"), (row, sig));
        y += total;
    }
    if rows.len() > OPEN_CAP + 1 {
        y += 4.0;
        let row = keyed(y, w, 0.0);
        let ch = symbol_layer(if all { "chevron.up" } else { "chevron.right" }, 9.0, &[white(0.5)], Weight::Semibold, scale);
        ch.setPosition(pt(TEXT_X + 4.5, 12.0));
        row.addSublayer(&ch);
        let label = if all { String::new() } else { format!("{} later", rows.len() - OPEN_CAP) };
        let t = text1(&label, &system(13.0, Weight::Medium), &white(0.55), w - TEXT_X, scale);
        t.setPosition(pt(TEXT_X + 15.0, 12.0 - t.bounds().size.height / 2.0));
        row.addSublayer(&t);
        row.setBounds(cgr(Rect::new(0.0, 0.0, w, 24.0)));
        root.addSublayer(&row);
        body.rows.insert("scheduled:more".into(), (row, format!("{label}\u{1}{all}")));
        body.regions.push(HitRegion { rect: Rect::new(TEXT_X - 4.0, y, w - TEXT_X + 4.0, 24.0), control: Control::Disclose { key: ALL_KEY.into() } });
        y += 24.0;
    }
    y
}

/// What Scheduled's open body shows by the clock now (its redraw signature) and when that next changes.
pub fn label_sig(raw: &crate::model::Json, now: f64, cal: &Cal) -> String {
    let g = match onesys::guarantee(raw, now) {
        // Nothing is drawn while quiet, so its age is no reason to redraw.
        Guarantee::Quiet { .. } => "quiet".to_owned(),
        Guarantee::Stale { checked: Some(c) } => onesys::minutes(now - c),
        Guarantee::Stale { checked: None } => "stale".to_owned(),
        Guarantee::Unsure { first, .. } => first.text(now),
        Guarantee::Waiting { first, more } => format!("{}+{more}", first.id),
    };
    let leads: Vec<String> = onesys::promises(raw).iter().filter_map(|p| p.due).map(|d| format!("{}{:?}", onesys::sched_lead(d, now, cal), kind_of(d, now))).collect();
    let front = onesys::front(raw, now).map(|(p, n)| format!("{}+{n}", p.id)).unwrap_or_default();
    format!("{g}|{}|{front}|{:.0}|{:.0}", leads.join(","), cal.start_of_day(now), (now / TICK_STEP).floor())
}

pub fn next_change(raw: &crate::model::Json, now: f64, cal: &Cal) -> Option<f64> {
    let promises = onesys::promises(raw);
    let leads = promises.iter().filter_map(|p| p.due).filter_map(|d| onesys::sched_lead_next(d, now, cal)).fold(None, |a: Option<f64>, b| Some(a.map_or(b, |a| a.min(b))));
    // A promise turns "now" an hour before it is due and missed an hour after.
    let kinds = promises.iter().filter_map(|p| p.due).flat_map(|d| [d - 3600.0, d + MISSED_AFTER]).filter(|t| *t > now).fold(None, |a: Option<f64>, b| Some(a.map_or(b, |a| a.min(b))));
    let midnight = cal.add_days(1, cal.start_of_day(now));
    let tick = Some(((now / TICK_STEP).floor() + 1.0) * TICK_STEP);
    let guarantee = match onesys::guarantee(raw, now) {
        Guarantee::Quiet { checked } => Some(checked + onesys::SWEEP_STALE + 1.0),
        _ => onesys::guarantee_next(raw, now),
    };
    [guarantee, onesys::next_expiry(raw, now), leads, kinds, midnight, tick].into_iter().flatten().fold(None, |a: Option<f64>, b| Some(a.map_or(b, |a| a.min(b))))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::jobj;

    /// Bug note 2026-11-17T17-25-02: Scheduled is time ahead. Done items never draw; the quiet guarantee draws
    /// nothing; every promise is a mark on the week and a row by time, the proposal a ghost at its place.
    /// Run by `mac::tests::appkit_renders`, in one process with the other AppKit renders (TST-11).
    pub(crate) fn scheduled_draws_the_week_and_rows_by_time_and_no_done_line() {
        let now = time::now();
        let cal = Cal::current();
        let island = Island::new("scheduled", jobj! {"preset": "todo", "list": "scheduled",
            "guarantee": {"checked": now - 120.0, "waiting": [], "unsure": []},
            "items": [{"id": "a", "title": "Later one", "due": now + 50.0 * 3600.0}, {"id": "b", "title": "No time"}, {"id": "c", "title": "Soon", "due": now + 1800.0},
                      {"id": "d", "title": "Quota watch · done", "due": now + 7200.0, "done": true}, {"id": "e", "title": "Far", "due": now + 20.0 * 86400.0}],
            "proposals": [{"id": "p", "title": "Release: check model licences", "due": now + 20.0 * 3600.0, "why": "User said", "shown": now}]});
        let mut body = Body::empty();
        build(&island, &layer(), 0.0, 328.0, 2.0, &HashSet::new(), &mut body, &cal);
        let mut rows: Vec<(f64, String)> = body.rows.iter().filter(|(k, _)| k.starts_with("row:")).map(|(k, r)| (r.0.frame().origin.y, k.clone())).collect();
        rows.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        assert_eq!(rows.iter().map(|r| r.1.as_str()).collect::<Vec<_>>(), ["row:c", "row:p", "row:a", "row:e", "row:b"], "by time, the ghost at its place, no done row, one without a time last");
        // Morgan item 12: every promise ticks off from its ring; the proposal answers with Yes instead.
        let mut ticks: Vec<&str> = body.regions.iter().filter_map(|r| match &r.control { Control::Tick { key, .. } => Some(key.as_str()), _ => None }).collect();
        ticks.sort();
        assert_eq!(ticks, ["a", "b", "c", "e"]);
        assert!(!body.rows.contains_key("guarantee"), "nothing waits: no reassurance line");
        let week = &body.rows["week"].1;
        assert!(week.contains("Now") && week.contains("Ghost") && week.contains("later1"), "{week}");
        assert!(body.regions.iter().any(|r| matches!(&r.control, Control::Yes { list, id } if list == "scheduled" && id == "p")));
        assert!(next_change(&island.raw, now, &cal).is_some_and(|t| t > now && t <= now + TICK_STEP + 1.0));
    }

    /// A missed promise the guarantee line asks about is drawn once, in the line with its choices; it stands orange in
    /// today's past on the week. Stale says "Not sure". Many rows fold after six.
    /// Run by `mac::tests::appkit_renders`, in one process with the other AppKit renders (TST-11).
    pub(crate) fn a_missed_promise_is_asked_once_and_many_rows_fold() {
        let now = time::now();
        let cal = Cal::current();
        let mut items = vec![serde_json::json!({"id": "m", "title": "Apps: pay the developer fee", "due": now - 30.0 * 3600.0})];
        for k in 0..10 {
            items.push(serde_json::json!({"id": format!("i{k}"), "title": format!("Item {k}"), "due": now + (k as f64 + 2.0) * 3600.0}));
        }
        let island = Island::new("scheduled", jobj! {"preset": "todo", "list": "scheduled", "items": items,
            "guarantee": {"checked": now - 60.0, "waiting": [{"id": "missed:m", "title": "Missed: Apps: pay the developer fee", "line": "was due yesterday",
                "source": {"id": "m", "list": "scheduled"}, "choices": [{"label": "Done", "action": "done"}, {"label": "Drop", "action": "drop"}]}, {"id": "w2", "title": "x"}]}});
        let mut body = Body::empty();
        build(&island, &layer(), 0.0, 328.0, 2.0, &HashSet::new(), &mut body, &cal);
        let choices: Vec<&str> = body.regions.iter().filter_map(|r| match &r.control { Control::Waiting { id, action, .. } if id == "missed:m" => Some(action.as_str()), _ => None }).collect();
        assert_eq!(choices, ["done", "drop"]);
        assert!(body.rows["guarantee"].1.contains("|Apps: pay the developer fee|"), "the title without 'Missed:'");
        assert!(!body.rows.contains_key("row:m"), "not drawn twice");
        assert!(body.rows["week"].1.contains("Missed"));
        assert_eq!(body.rows.keys().filter(|k| k.starts_with("row:")).count(), OPEN_CAP);
        assert!(body.rows["scheduled:more"].1.starts_with("4 later"));
        let mut body = Body::empty();
        build(&island, &layer(), 0.0, 328.0, 2.0, &[ALL_KEY.to_owned()].into(), &mut body, &cal);
        assert_eq!(body.rows.keys().filter(|k| k.starts_with("row:")).count(), 10);
        let stale = Island::new("scheduled", jobj! {"preset": "todo", "list": "scheduled", "guarantee": {"checked": now - 2400.0}});
        let mut body = Body::empty();
        build(&stale, &layer(), 0.0, 328.0, 2.0, &HashSet::new(), &mut body, &cal);
        assert!(body.rows["guarantee"].1.starts_with("sNot checked for 40 min"), "{}", body.rows["guarantee"].1);
        assert!(body.rows.contains_key("week") && !body.rows.keys().any(|k| k.starts_with("row:")), "an empty week is the picture");
    }
}
