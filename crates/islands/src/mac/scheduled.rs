//! Scheduled is a dated agenda: the user's reminders and plans, and Heimdall's own scheduled work, each row with its
//! owner, time and repeat. The pill reads "Scheduled", nothing of the rows (Toby 14 Dec 22:41). No proposal and no
//! acceptance is drawn, whatever an old file still holds (Toby 14 Dec 22:42). Aged plans are a folded view over the same
//! untouched records.
use std::collections::HashSet;

use crate::model::schedule::{self, Group};
use objc2::rc::Retained;
use objc2_quartz_core::CALayer;

use super::draw::CgPath;
use super::lists::{keyed, waiting_color};
use super::look::*;
use super::marks::*;
use super::parts::{Body, Control, HitRegion};
use super::world::Ctx;
use crate::model::due::Cal;
use crate::model::geometry::Rect;
use crate::model::onesys::{self, Guarantee};
use crate::model::{time, Island};
use crate::model::{Json, Plan, PlanItem, PlanList};

const TEXT_X: f64 = 68.0;
const OPEN_CAP: usize = 6;
pub const ALL_KEY: &str = "scheduled:all";
const HISTORY: &str = "scheduled:history";
const RING_D: f64 = 12.0;
const GU_TEXT_X: f64 = 24.0;
const CHIP_H: f64 = 26.0;
/// A promise row's tick ring: the width it takes at the row's right end.
const TICK_W: f64 = 26.0;

fn blue_accent() -> Retained<objc2_app_kit::NSColor> {
    rgb(0x0A84FF, 1.0)
}
fn sky_accent() -> Retained<objc2_app_kit::NSColor> {
    rgb(0x64D2FF, 1.0)
}
fn green_accent() -> Retained<objc2_app_kit::NSColor> {
    rgb(0x30D158, 1.0)
}

fn clean_title(s: &str) -> &str {
    let s = s.strip_prefix("Missed:").map(str::trim_start).unwrap_or(s);
    s.strip_prefix("Plan ·").map(str::trim_start).unwrap_or(s)
}

fn countdown_label(due: f64, now: f64) -> String {
    let d = (due - now).max(0.0);
    let mins = (d / 60.0).ceil() as i64;
    if mins <= 1 {
        "now".into()
    } else if mins < 60 {
        format!("in {mins} min")
    } else if mins < 24 * 60 {
        let h = mins / 60;
        let m = mins % 60;
        if m == 0 { format!("in {h} h") } else { format!("in {h} h {m} m") }
    } else {
        let days = (mins + 12 * 60) / (24 * 60);
        if days == 1 { "tomorrow".into() } else { format!("in {days} days") }
    }
}

fn overdue_label(due: f64, now: f64) -> String {
    let d = (now - due).max(0.0);
    let mins = (d / 60.0).floor() as i64;
    if mins < 60 {
        format!("{} min ago", mins.max(1))
    } else if mins < 24 * 60 {
        format!("{} h ago", mins / 60)
    } else {
        format!("{} d ago", mins / (24 * 60))
    }
}

fn day_header(d: f64, now: f64, cal: &Cal) -> String {
    match cal.days(now, d) {
        n if n <= 0 => "Today".into(),
        1 => format!("Tomorrow · {}", cal.day_month(d)),
        _ => format!("{} · {}", cal.weekday(d), cal.day_month(d)),
    }
}

#[allow(clippy::too_many_arguments)]
fn pill_button(
    parent: &CALayer,
    x: f64,
    y: f64,
    label: &str,
    bg: &objc2_app_kit::NSColor,
    fg: &objc2_app_kit::NSColor,
    scale: f64,
    max_w: f64,
) -> f64 {
    let f = system(12.5, Weight::Semibold);
    let t = text1(label, &f, fg, (max_w - 22.0).max(20.0), scale);
    let cw = (t.bounds().size.width + 22.0).min(max_w);
    parent.addSublayer(&boxed(x, y, cw, CHIP_H, bg, CHIP_H / 2.0));
    t.setPosition(pt(x + (cw - t.bounds().size.width) / 2.0, y + (CHIP_H - t.bounds().size.height) / 2.0));
    parent.addSublayer(&t);
    cw
}

/// The header, open and closed: the list's name only, never an item's date, title, count or state.
pub fn title(island: &Island) -> Option<&'static str> {
    (island.list().as_deref() == Some("scheduled")).then(|| PlanList::title("scheduled"))
}

/// What Scheduled draws from at `now`: the user's items and Heimdall's own work as one list (`schedule::items_at`, so
/// work past `assistant_work_until` is gone), with the guarantee beside them. A file's `proposals` are never read.
fn view(raw: &Json, now: f64) -> Json {
    let mut v = Json::new();
    v.insert("items".into(), serde_json::Value::Array(schedule::items_at(raw, now)));
    if let Some(g) = raw.get("guarantee") {
        v.insert("guarantee".into(), g.clone());
    }
    v
}

/// Whose row it is: `owner` "heimdall" is Heimdall's; anything else, or none, the user's. Never read from the title.
fn heimdall(i: &Json) -> bool {
    i.get("owner").and_then(|v| v.as_str()).is_some_and(|o| o.trim().eq_ignore_ascii_case("heimdall"))
}

/// Heimdall's work is read-only: no tick, no detail, nothing opens.
fn read_only(i: &Json) -> bool {
    heimdall(i) || i.get("kind").and_then(|v| v.as_str()) == Some("work")
}

/// A plan nothing will fire for. `kind` says so when written; an older row falls back to its wake link.
fn is_plan(i: &Json) -> bool {
    match i.get("kind").and_then(|v| v.as_str()) {
        Some("plan") => true,
        Some("reminder" | "work") => false,
        _ => schedule::plan(i),
    }
}

/// "Every week": the row's `repeat_label`, else its `repeat_ms` in words; `None` for a single occurrence.
fn repeats(i: &Json) -> Option<String> {
    if let Some(l) = i.get("repeat_label").and_then(|v| v.as_str()).map(str::trim).filter(|l| !l.is_empty()) {
        return Some(l.to_owned());
    }
    let m = i.get("repeat_ms").and_then(|v| v.as_u64()).filter(|n| *n > 0)? / 60_000;
    Some(match m {
        1440 => "Every day".into(),
        10080 => "Every week".into(),
        _ if m > 1440 && m % 1440 == 0 => format!("Every {} days", m / 1440),
        60 => "Every hour".into(),
        _ if m > 60 && m % 60 == 0 => format!("Every {} h", m / 60),
        0 => "Repeats".into(),
        _ => format!("Every {m} min"),
    })
}

/// The quiet line under a row's title: "You" or "Heimdall", then its repeat.
fn meta(i: &Json) -> String {
    let who = if heimdall(i) { "Heimdall" } else { "You" };
    match repeats(i) {
        Some(r) => format!("{who} · ↻ {r}"),
        None => who.into(),
    }
}

fn title_f() -> Retained<objc2_app_kit::NSFont> {
    system(14.5, Weight::Medium)
}
fn line_f() -> Retained<objc2_app_kit::NSFont> {
    system(12.5, Weight::Regular)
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

/// Live alerts follow the dated commitments.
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
            // The alert already carries the due date.
            let title = first.title.strip_prefix("Missed:").map(str::trim_start).unwrap_or(&first.title);
            let line = [goal.map(|g| g.title.clone()), first.line.clone()]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" · ");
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
                    let t = text1(
                        &c.label,
                        &f,
                        &*if primary {
                            black()
                        } else if chosen.is_some() {
                            ink3()
                        } else {
                            white(1.0)
                        },
                        w - x - 26.0,
                        scale,
                    );
                    let cw = t.bounds().size.width + 26.0 + if picked { 16.0 } else { 0.0 };
                    if x + cw > w + 0.5 {
                        break;
                    }
                    row.addSublayer(&boxed(
                        x,
                        h,
                        cw,
                        CHIP_H,
                        &*if primary { rgb(0xF5F5F5, 1.0) } else { track_fill() },
                        CHIP_H / 2.0,
                    ));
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
                        body.regions.push(HitRegion {
                            rect: Rect::new(x, y0 + h, cw, CHIP_H),
                            control: Control::Waiting {
                                id: first.id.clone(),
                                action: c.action.clone(),
                                label: c.label.clone(),
                            },
                        });
                    }
                    x += cw + 7.0;
                }
                h += CHIP_H;
            }
            sig.push(format!(
                "w{}|{title}|{line}|{more}|{:?}|{:?}",
                first.id,
                first.choices,
                chosen.map(|c| &c.action)
            ));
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

/// The one original row of the island file a Scheduled tick may change, by the drawn row's stable id (`key`) and its
/// drawn `title`: its index in the file's `items` and the row as Scheduled projects it. `None`, so nothing is written,
/// unless exactly one row in `items` and none in `assistant_work` carries that id, written exactly as the key (a
/// padded id that only trims to it, or two that trim alike, are a collision), the row is the user's, unlinked and not
/// work, and it still projects to the drawn title outside Review, History and the finished rows.
pub fn tick_target(raw: &Json, key: &str, title: &str, now: f64) -> Option<(usize, serde_json::Value)> {
    use serde_json::Value;
    let rows = |k: &str| raw.get(k).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    let trims_to = |v: &Value| match v.get("id") {
        Some(Value::String(s)) => s.trim() == key,
        Some(Value::Number(n)) => n.to_string() == key,
        _ => false,
    };
    if key.trim().is_empty() || key.trim() != key || rows("assistant_work").iter().any(trims_to) {
        return None;
    }
    let mut same = rows("items").iter().enumerate().filter(|(_, v)| trims_to(*v));
    let (index, row) = same.next()?;
    if same.next().is_some() {
        return None;
    }
    let o = row.as_object()?;
    let exact = match o.get("id") {
        Some(Value::String(s)) => s == key,
        Some(Value::Number(n)) => n.to_string() == key,
        _ => false,
    };
    if !exact || read_only(o) || schedule::linked(o) || !schedule::confirmed(o) {
        return None;
    }
    let mut one = Json::new();
    one.insert("items".into(), Value::Array(vec![row.clone()]));
    let projected = schedule::items_at(&one, now).pop()?;
    let p = projected.as_object()?;
    let eligible = p.get("id").and_then(Value::as_str) == Some(key)
        && p.get("title").and_then(Value::as_str) == Some(title)
        && p.get("owner").and_then(Value::as_str) == Some("user")
        && !read_only(p)
        && !matches!(schedule::group(p, now), Group::Hidden | Group::History | Group::Review);
    eligible.then_some((index, projected))
}

/// A tick on a drawn Scheduled row, applied to the file as it is now (`file`): marks done only the one original row
/// `tick_target` finds, and only when that row projects as it did in what was drawn (`drawn`). A row that went stale
/// or was rebound to another row, a duplicate id, a linked wake or Heimdall's work changes nothing, and no other row
/// is ever touched. True when the row was ticked.
pub fn tick(drawn: &Json, file: &mut Json, key: &str, title: &str, now: f64) -> bool {
    let Some((_, before)) = tick_target(drawn, key, title, now) else { return false };
    let Some((index, after)) = tick_target(file, key, title, now) else { return false };
    if before != after {
        return false;
    }
    let Some(row) = file.get_mut("items").and_then(|v| v.as_array_mut()).and_then(|a| a.get_mut(index)).and_then(|v| v.as_object_mut()) else {
        return false;
    };
    row.insert("done".into(), serde_json::Value::Bool(true));
    true
}

/// `raw` is a `view`: its `items` index the rows.
fn agenda(raw: &Json, now: f64) -> Vec<(Group, PlanItem)> {
    let mut rows = Plan::items(raw)
        .into_iter()
        .filter_map(|mut p| {
            let item = raw.get("items")?.get(p.index);
            let g = item.and_then(|v| v.as_object()).map_or(Group::Undated, |i| {
                p.due = schedule::due(i);
                schedule::group(i, now)
            });
            (g != Group::Hidden).then_some((g, p))
        })
        .collect::<Vec<_>>();
    rows.sort_by(|(a, x), (b, y)| {
        a.cmp(b).then_with(|| {
            let cmp = x.due.unwrap_or(f64::MAX).total_cmp(&y.due.unwrap_or(f64::MAX));
            if *a == Group::History {
                cmp.reverse()
            } else {
                cmp
            }
        })
    });
    rows
}

fn date(d: f64, now: f64, cal: &Cal) -> String {
    let day = cal.day_month(d);
    if cal.year(d) == cal.year(now) {
        day
    } else {
        format!("{day} {}", cal.year(d))
    }
}

fn clock(d: f64, cal: &Cal) -> String {
    let (h, m) = cal.hour_minute(d);
    format!("{h:02}:{m:02}")
}

// Ignore a cached missed alert after a reschedule, tick or move to history.
// Only the first visible alert replaces a row. The others still need dates.
fn alerts(raw: &Json, rows: &[(Group, PlanItem)]) -> Json {
    let mut out = Json::new();
    if let Some(mut g) = raw.get("guarantee").cloned() {
        if let Some(waiting) = g.get_mut("waiting").and_then(|v| v.as_array_mut()) {
            waiting.retain(|v| {
                let Some(id) = v["id"].as_str().and_then(|s| s.strip_prefix("missed:")) else {
                    return true;
                };
                rows.iter().any(|(group, p)| {
                    *group == Group::Overdue && p.id.as_deref() == Some(id) && !raw["items"][p.index].as_object().is_some_and(schedule::linked)
                })
            });
        }
        out.insert("guarantee".into(), g);
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn section(root: &CALayer, body: &mut Body, y: f64, w: f64, scale: f64, label: &str, key: &str, open: Option<bool>) -> f64 {
    let row = keyed(y, w, 28.0);
    let t = text1(label, &system(13.0, Weight::Semibold), &ink2(), w - 24.0, scale);
    t.setPosition(pt(0.0, 16.0 - t.bounds().size.height / 2.0));
    row.addSublayer(&t);
    if let Some(shown) = open {
        let ch = symbol_layer(if shown { "chevron.down" } else { "chevron.right" }, 10.0, &[ink2()], Weight::Semibold, scale);
        ch.setPosition(pt(w - 12.0, 16.0));
        row.addSublayer(&ch);
        body.regions.push(HitRegion {
            rect: Rect::new(0.0, y, w, 28.0),
            control: Control::Disclose { key: key.into() },
        });
    }
    root.addSublayer(&row);
    body.rows.insert(key.into(), (row, format!("{label}{open:?}")));
    y + 28.0
}

#[allow(clippy::too_many_arguments)]
pub fn build(island: &Island, root: &CALayer, y0: f64, w: f64, scale: f64, open_items: &HashSet<String>, body: &mut Body, cal: &Cal) -> f64 {
    let now = time::now();
    let raw = &view(&island.raw, now);
    let rows = agenda(raw, now);
    let filtered = alerts(raw, &rows);
    let g_state = onesys::guarantee(&filtered, now);
    let asked = match &g_state {
        Guarantee::Waiting { first, .. } => first.id.strip_prefix("missed:").map(str::to_owned),
        _ => None,
    };
    let mut y = y0;

    let upcoming: Vec<&PlanItem> = rows.iter().filter(|(g, _)| *g == Group::Upcoming).map(|(_, p)| p).collect();
    let review: Vec<&PlanItem> = rows.iter().filter(|(g, _)| *g == Group::Review).map(|(_, p)| p).collect();
    let overdue: Vec<&PlanItem> = rows
        .iter()
        .filter(|(g, p)| *g == Group::Overdue && !(asked.is_some() && p.id == asked))
        .map(|(_, p)| p)
        .collect();
    let undated: Vec<&PlanItem> = rows.iter().filter(|(g, _)| *g == Group::Undated).map(|(_, p)| p).collect();
    let history_items: Vec<&PlanItem> = rows.iter().filter(|(g, _)| *g == Group::History).map(|(_, p)| p).collect();

    // 1. Unified top-pinned warm-amber Overdue / Waiting band (when anything waits or is overdue).
    let has_waiting = matches!(&g_state, Guarantee::Waiting { .. });
    let overdue_total = usize::from(has_waiting) + overdue.len() + review.len();
    if overdue_total > 0 {
        let pad_x = 14.0;
        let inner_x = pad_x + 10.0;
        let inner_w = w - inner_x - pad_x;
        let card = keyed(y, w, 0.0);
        let mut cy = 12.0;

        // Band header: amber dot + "Overdue" + count
        let dot = boxed(inner_x, cy + 4.0, 8.0, 8.0, &waiting_color(), 4.0);
        card.addSublayer(&dot);
        let hdr = text1("Overdue", &system(13.0, Weight::Semibold), &waiting_color(), 120.0, scale);
        hdr.setPosition(pt(inner_x + 14.0, cy));
        card.addSublayer(&hdr);
        let cnt = text1(&overdue_total.to_string(), &digits(13.0, Weight::Bold), &ink(), 40.0, scale);
        cnt.setPosition(pt(inner_x + 14.0 + hdr.bounds().size.width + 6.0, cy));
        card.addSublayer(&cnt);
        cy += 22.0;

        let mut drawn_in_band = 0usize;
        if let Guarantee::Waiting { first, more } = &g_state {
            let title = clean_title(&first.title);
            let (tl, th) = pitched(title, &system(15.0, Weight::Semibold), &ink(), inner_w, 2, 20.0, scale);
            tl.setPosition(pt(inner_x, cy));
            card.addSublayer(&tl);
            cy += th + 2.0;
            if let Some(line) = &first.line {
                let ll = text1(line, &digits(12.0, Weight::Regular), &ink2(), inner_w, scale);
                ll.setPosition(pt(inner_x, cy));
                card.addSublayer(&ll);
                cy += ll.bounds().size.height + 8.0;
            } else {
                cy += 6.0;
            }
            // Interactive Done · Now · Drop pills (consistent order across all overdue rows)
            let chosen = first.choices.iter().find(|c| open_items.contains(&format!("chose:{}:{}", first.id, c.action)));
            let mut bx = inner_x;
            if let Some(done_c) = first.choices.iter().find(|c| c.action == "done").or_else(|| first.choices.first()) {
                let picked = chosen.is_some_and(|p| p.action == done_c.action);
                let primary = if chosen.is_some() { picked } else { true };
                let bg = if primary { waiting_color() } else { white(0.10) };
                let fg = if primary { black() } else { ink() };
                let cw = pill_button(&card, bx, cy, &done_c.label, &bg, &fg, scale, w - pad_x - bx);
                if chosen.is_none() {
                    body.regions.push(HitRegion {
                        rect: Rect::new(bx, y + cy, cw, CHIP_H),
                        control: Control::Waiting { id: first.id.clone(), action: done_c.action.clone(), label: done_c.label.clone() },
                    });
                }
                bx += cw + 8.0;
            }
            if chosen.is_none() && w - pad_x - bx >= 52.0 {
                let cw = pill_button(&card, bx, cy, "Now", &white(0.15), &ink(), scale, w - pad_x - bx);
                body.regions.push(HitRegion {
                    rect: Rect::new(bx, y + cy, cw, CHIP_H),
                    control: Control::Button { id: format!("now:{}", first.id), label: "Now".into() },
                });
                bx += cw + 8.0;
            }
            for c in first.choices.iter().filter(|c| c.action != "done") {
                if w - pad_x - bx < 48.0 { break; }
                let picked = chosen.is_some_and(|p| p.action == c.action);
                let bg = if picked { waiting_color() } else { white(0.09) };
                let fg = if picked { black() } else { ink2() };
                let cw = pill_button(&card, bx, cy, &c.label, &bg, &fg, scale, w - pad_x - bx);
                if chosen.is_none() {
                    body.regions.push(HitRegion {
                        rect: Rect::new(bx, y + cy, cw, CHIP_H),
                        control: Control::Waiting { id: first.id.clone(), action: c.action.clone(), label: c.label.clone() },
                    });
                }
                bx += cw + 8.0;
            }
            cy += CHIP_H + 10.0;
            let sig = format!("w{}|{title}|{:?}|{more}|{:?}", first.id, first.line, first.choices);
            body.rows.insert("guarantee".into(), (layer(), sig));
            drawn_in_band += 1;
        }

        for p in overdue.iter().chain(review.iter()) {
            if drawn_in_band > 0 {
                card.addSublayer(&boxed(inner_x, cy, inner_w, 1.0, &white(0.09), 0.0));
                cy += 10.0;
            }
            let v = &raw["items"][p.index];
            let empty = Json::new();
            let o = v.as_object().unwrap_or(&empty);
            let linked = schedule::linked(o);
            let fixed = read_only(o);
            let tick = !linked && !fixed && tick_target(&island.raw, &p.key, &p.title, now).is_some();
            let title = clean_title(&p.title);
            let (tl, th) = pitched(title, &system(14.5, Weight::Semibold), &ink(), inner_w, 2, 19.0, scale);
            tl.setPosition(pt(inner_x, cy));
            card.addSublayer(&tl);
            cy += th + 2.0;
            let sub_s = match p.due {
                Some(d) => format!("{} · {} · {}", clock(d, cal), overdue_label(d, now), meta(o)),
                None => meta(o),
            };
            let sl = text1(&sub_s, &digits(12.0, Weight::Regular), &ink2(), inner_w, scale);
            sl.setPosition(pt(inner_x, cy));
            card.addSublayer(&sl);
            cy += sl.bounds().size.height + 8.0;
            let mut bx = inner_x;
            if tick {
                let cw = pill_button(&card, bx, cy, "Done", &waiting_color(), &black(), scale, w - pad_x - bx);
                body.regions.push(HitRegion {
                    rect: Rect::new(bx, y + cy, cw, CHIP_H),
                    control: Control::Tick { key: p.key.clone(), title: p.title.clone() },
                });
                bx += cw + 8.0;
            }
            if !fixed && w - pad_x - bx >= 52.0 {
                let cw = pill_button(&card, bx, cy, "Now", &white(0.14), &ink(), scale, w - pad_x - bx);
                body.regions.push(HitRegion {
                    rect: Rect::new(bx, y + cy, cw, CHIP_H),
                    control: Control::Button { id: format!("now:{}", p.key), label: "Now".into() },
                });
                bx += cw + 8.0;
            }
            if !fixed && w - pad_x - bx >= 54.0 {
                let cw = pill_button(&card, bx, cy, "Drop", &white(0.08), &ink2(), scale, w - pad_x - bx);
                body.regions.push(HitRegion {
                    rect: Rect::new(bx, y + cy, cw, CHIP_H),
                    control: Control::Button { id: format!("drop:{}", p.key), label: "Drop".into() },
                });
            }
            cy += CHIP_H + 8.0;
            body.rows.insert(format!("row:{}", p.key), (layer(), format!("{title}|{}|overdue", meta(o))));
            drawn_in_band += 1;
        }

        let card_h = cy + 4.0;
        let bg = boxed(0.0, 0.0, w, card_h, &rgb(0xFF9F0A, 0.13), 14.0);
        bg.setBorderColor(Some(&cg(&rgb(0xFF9F0A, 0.28))));
        bg.setBorderWidth(1.0);
        let rail = boxed(8.0, 12.0, 3.5, (card_h - 24.0).max(16.0), &waiting_color(), 2.0);
        card.insertSublayer_atIndex(&bg, 0);
        card.addSublayer(&rail);
        card.setBounds(cgr(Rect::new(0.0, 0.0, w, card_h)));
        root.addSublayer(&card);
        body.rows.insert("overdue_band".into(), (card, format!("overdue:{overdue_total}")));
        y += card_h + 14.0;
    } else if matches!(&g_state, Guarantee::Unsure { .. } | Guarantee::Stale { .. }) {
        y = guarantee(&filtered, &Ctx::current(), now, root, y, w, scale, open_items, body);
    }

    // 2. Empty state when nothing upcoming and nothing overdue.
    if upcoming.is_empty() && overdue_total == 0 && undated.is_empty() {
        let h = 92.0;
        let card = keyed(y, w, h);
        let bg = boxed(0.0, 0.0, w, h, &rgb(0x30D158, 0.10), 14.0);
        bg.setBorderColor(Some(&cg(&rgb(0x30D158, 0.28))));
        bg.setBorderWidth(1.0);
        card.addSublayer(&bg);
        card.addSublayer(&boxed(8.0, 14.0, 3.5, h - 28.0, &green_accent(), 2.0));
        let ico = symbol_layer("calendar.badge.checkmark", 24.0, &[green_accent()], Weight::Semibold, scale);
        ico.setPosition(pt(38.0, h / 2.0));
        card.addSublayer(&ico);
        let t1 = text1("All clear", &system(16.5, Weight::Semibold), &ink(), w - 76.0, scale);
        t1.setPosition(pt(64.0, 23.0));
        card.addSublayer(&t1);
        let t2 = text1("No upcoming wakes or reminders", &system(13.0, Weight::Regular), &rgb(0xC7C7CC, 1.0), w - 76.0, scale);
        t2.setPosition(pt(64.0, 48.0));
        card.addSublayer(&t2);
        root.addSublayer(&card);
        body.rows.insert("empty".into(), (card, "All clear".into()));
        return y + h;
    }

    // 3. Focal "Next Up" Hero Band (first upcoming item when no overdue band took the top slot).
    let all = open_items.contains(ALL_KEY);
    let cap = if all { upcoming.len() } else { OPEN_CAP.min(upcoming.len()) };
    let mut list_start = 0usize;
    if !upcoming.is_empty() && overdue_total == 0 {
        let p = upcoming[0];
        let v = &raw["items"][p.index];
        let empty = Json::new();
        let o = v.as_object().unwrap_or(&empty);
        let linked = schedule::linked(o);
        let fixed = read_only(o);
        let tick = !linked && !fixed && tick_target(&island.raw, &p.key, &p.title, now).is_some();
        let title = clean_title(&p.title);
        let accent = if heimdall(o) { sky_accent() } else { blue_accent() };
        let bg_tint = if heimdall(o) { rgb(0x64D2FF, 0.10) } else { rgb(0x0A84FF, 0.11) };

        let pad_x = 14.0;
        let inner_x = pad_x + 10.0;
        let inner_w = w - inner_x - pad_x;
        let hero = keyed(y, w, 0.0);
        let mut hy = 12.0;

        // Top meta row: "Next up" on left, exact clock on right
        let lbl = text1("Next up", &system(12.0, Weight::Semibold), &accent, 100.0, scale);
        lbl.setPosition(pt(inner_x, hy));
        hero.addSublayer(&lbl);
        if let Some(d) = p.due {
            let clk = text1(&format!("{} · {}", day_header(d, now, cal), clock(d, cal)), &digits(12.0, Weight::Medium), &ink2(), inner_w - 80.0, scale);
            clk.setPosition(pt(w - pad_x - clk.bounds().size.width, hy));
            hero.addSublayer(&clk);
        }
        hy += 18.0;

        // Focal countdown digits (26pt bold tabular) + Now action pill on right
        let cd_s = p.due.map(|d| countdown_label(d, now)).unwrap_or_else(|| "Soon".into());
        let cd = text1(&cd_s, &digits(26.0, Weight::Bold), &ink(), inner_w - 72.0, scale);
        cd.setPosition(pt(inner_x, hy));
        hero.addSublayer(&cd);
        if !fixed {
            let bw = 58.0;
            let bx = w - pad_x - bw;
            let by = hy + (cd.bounds().size.height - CHIP_H) / 2.0;
            let cw = pill_button(&hero, bx, by, "Now", &accent, &ink(), scale, bw);
            body.regions.push(HitRegion {
                rect: Rect::new(bx, y + by, cw, CHIP_H),
                control: Control::Button { id: format!("now:{}", p.key), label: "Now".into() },
            });
        }
        hy += cd.bounds().size.height + 6.0;

        // Title + meta line (+ tick ring if unlinked user plan)
        let title_room = inner_w - if tick { TICK_W } else { 0.0 };
        let (tl, th) = pitched(title, &system(15.5, Weight::Semibold), &ink(), title_room, 2, 20.0, scale);
        tl.setPosition(pt(inner_x, hy));
        hero.addSublayer(&tl);
        if tick {
            let ring = sym("circle", 16.0, &[white(0.45)], scale);
            ring.setPosition(pt(w - pad_x - TICK_W / 2.0, hy + th / 2.0));
            hero.addSublayer(&ring);
            body.regions.push(HitRegion {
                rect: Rect::new(w - pad_x - TICK_W, y + hy - 2.0, TICK_W, th + 8.0),
                control: Control::Tick { key: p.key.clone(), title: p.title.clone() },
            });
        }
        hy += th + 2.0;
        let line = meta(o);
        let ml = text1(&line, &line_f(), &ink2(), inner_w, scale);
        ml.setPosition(pt(inner_x, hy));
        hero.addSublayer(&ml);
        hy += ml.bounds().size.height + 12.0;

        let bg = boxed(0.0, 0.0, w, hy, &bg_tint, 14.0);
        bg.setBorderColor(Some(&cg(&accent.colorWithAlphaComponent(0.28))));
        bg.setBorderWidth(1.0);
        let rail = boxed(8.0, 12.0, 3.5, (hy - 24.0).max(16.0), &accent, 2.0);
        hero.insertSublayer_atIndex(&bg, 0);
        hero.addSublayer(&rail);
        hero.setBounds(cgr(Rect::new(0.0, 0.0, w, hy)));
        root.addSublayer(&hero);
        body.rows.insert(format!("row:{}", p.key), (hero, format!("{title}|{line}|hero|{cd_s}")));
        y += hy + 14.0;
        list_start = 1;
    }

    // 4. Upcoming rows grouped by day (no repeated dates).
    let mut last_day: Option<String> = None;
    for p in upcoming.iter().take(cap).skip(list_start) {
        let v = &raw["items"][p.index];
        let empty = Json::new();
        let o = v.as_object().unwrap_or(&empty);
        let linked = schedule::linked(o);
        let fixed = read_only(o);
        let tick = !linked && !fixed && tick_target(&island.raw, &p.key, &p.title, now).is_some();
        if let Some(d) = p.due {
            let dh = day_header(d, now, cal);
            if last_day.as_deref() != Some(dh.as_str()) {
                if last_day.is_some() {
                    y += 8.0;
                }
                let sh = keyed(y, w, 20.0);
                let lt = text1(&dh, &system(11.5, Weight::Semibold), &ink3(), w, scale);
                lt.setPosition(pt(0.0, 2.0));
                sh.addSublayer(&lt);
                root.addSublayer(&sh);
                body.rows.insert(format!("day:{dh}"), (sh, dh.clone()));
                y += 22.0;
                last_day = Some(dh);
            }
        }
        let title = clean_title(&p.title);
        let key = format!("scheduled:item:{}", p.key);
        let expanded = !fixed && open_items.contains(&key);
        let room = w - TEXT_X - if tick { TICK_W } else { 0.0 };
        let text = if expanded {
            Retained::into_super(text_block(title, &title_f(), &ink(), room, scale))
        } else {
            pitched(title, &title_f(), &ink(), room, 2, 19.0, scale).0
        };
        let th = text.bounds().size.height;
        let line = meta(o);
        let ml = text1(&line, &line_f(), &ink3(), room, scale);
        let block = th + 16.0;
        let h = block.max(36.0) + 6.0;
        let row = keyed(y, w, h);

        if let Some(d) = p.due {
            let at = clock(d, cal);
            let at_label = text1(&at, &digits(13.0, Weight::Semibold), &ink2(), 48.0, scale);
            at_label.setPosition(pt(0.0, 4.0));
            row.addSublayer(&at_label);
        }
        let bar_c = if heimdall(o) {
            sky_accent()
        } else if linked {
            blue_accent()
        } else {
            white(0.28)
        };
        row.addSublayer(&boxed(54.0, 4.0, 3.5, (h - 10.0).max(16.0), &bar_c, 2.0));
        text.setPosition(pt(TEXT_X, 2.0));
        row.addSublayer(&text);
        ml.setPosition(pt(TEXT_X, 2.0 + th + 2.0));
        row.addSublayer(&ml);

        if tick {
            let ring = sym("circle", 15.0, &[white(0.42)], scale);
            ring.setPosition(pt(w - TICK_W / 2.0, h / 2.0));
            row.addSublayer(&ring);
            body.regions.push(HitRegion {
                rect: Rect::new(w - TICK_W, y, TICK_W, h),
                control: Control::Tick { key: p.key.clone(), title: p.title.clone() },
            });
        }
        let mut total = h;
        let detail = p.detail.as_ref().filter(|_| !fixed);
        if expanded {
            if let Some(detail) = detail {
                let note = text_block(detail, &note_font(), &ink2(), w - TEXT_X, scale);
                note.setPosition(pt(TEXT_X, h));
                total += note.bounds().size.height + 6.0;
                row.addSublayer(&note);
            }
        }
        if !fixed && (detail.is_some() || th >= 38.0 || expanded) {
            body.regions.push(HitRegion {
                rect: Rect::new(0.0, y, TEXT_X + room, total),
                control: Control::Disclose { key },
            });
        }
        row.setBounds(cgr(Rect::new(0.0, 0.0, w, total)));
        root.addSublayer(&row);
        body.rows.insert(format!("row:{}", p.key), (row, format!("{title}|{line}|upcoming|{expanded}|{tick}")));
        y += total + 4.0;
    }

    if upcoming.len() > OPEN_CAP {
        let label = if all { "Show fewer".into() } else { format!("{} later", upcoming.len() - OPEN_CAP) };
        y = section(root, body, y, w, scale, &label, ALL_KEY, Some(all));
    }

    // 5. Undated & History (kept quiet at bottom).
    if !undated.is_empty() {
        y += 6.0;
        y = section(root, body, y, w, scale, "No date", "undated", None);
        for p in undated {
            let v = &raw["items"][p.index];
            let empty = Json::new();
            let o = v.as_object().unwrap_or(&empty);
            let linked = schedule::linked(o);
            let fixed = read_only(o);
            let tick = !linked && !fixed && tick_target(&island.raw, &p.key, &p.title, now).is_some();
            let room = w - TEXT_X - if tick { TICK_W } else { 0.0 };
            let title = clean_title(&p.title);
            let (text, th) = pitched(title, &title_f(), &ink(), room, 2, 19.0, scale);
            let h = (th + 14.0).max(34.0);
            let row = keyed(y, w, h);
            let when = text1(p.when.as_deref().unwrap_or("—"), &line_f(), &ink3(), 48.0, scale);
            when.setPosition(pt(0.0, (h - when.bounds().size.height) / 2.0));
            row.addSublayer(&when);
            row.addSublayer(&boxed(54.0, 6.0, 3.5, (h - 12.0).max(14.0), &white(0.22), 2.0));
            text.setPosition(pt(TEXT_X, (h - th) / 2.0));
            row.addSublayer(&text);
            if tick {
                let ring = sym("circle", 15.0, &[white(0.42)], scale);
                ring.setPosition(pt(w - TICK_W / 2.0, h / 2.0));
                row.addSublayer(&ring);
                body.regions.push(HitRegion {
                    rect: Rect::new(w - TICK_W, y, TICK_W, h),
                    control: Control::Tick { key: p.key.clone(), title: p.title.clone() },
                });
            }
            root.addSublayer(&row);
            body.rows.insert(format!("row:{}", p.key), (row, format!("{title}|undated")));
            y += h + 2.0;
        }
    }

    if !history_items.is_empty() {
        let history = open_items.contains(HISTORY);
        y = section(root, body, y, w, scale, &format!("History · {}", history_items.len()), HISTORY, Some(history));
        if history {
            for p in history_items {
                let title = clean_title(&p.title);
                let (text, th) = pitched(title, &title_f(), &ink2(), w - TEXT_X, 2, 19.0, scale);
                let h = (th + 10.0).max(30.0);
                let row = keyed(y, w, h);
                if let Some(d) = p.due {
                    let dl = text1(&date(d, now, cal), &line_f(), &ink3(), 50.0, scale);
                    dl.setPosition(pt(0.0, (h - dl.bounds().size.height) / 2.0));
                    row.addSublayer(&dl);
                }
                text.setPosition(pt(TEXT_X, (h - th) / 2.0));
                row.addSublayer(&text);
                root.addSublayer(&row);
                body.rows.insert(format!("row:{}", p.key), (row, format!("{title}|history")));
                y += h + 2.0;
            }
        }
    }
    y
}

/// What the open list reads by the clock at `now`, over the same rows `build` draws (`items_at`), so Heimdall's work
/// leaving at `assistant_work_until` or at its own time changes it.
pub fn label_sig(raw: &Json, now: f64, cal: &Cal) -> String {
    let groups: Vec<_> = schedule::items_at(raw, now)
        .iter()
        .filter_map(|v| v.as_object())
        .map(|i| (i.get("id").and_then(|v| v.as_str()).unwrap_or_default().to_owned(), schedule::group(i, now), is_plan(i), schedule::actionable(i, now)))
        .collect();
    let g = match onesys::guarantee(raw, now) {
        Guarantee::Stale { checked: Some(c) } => onesys::minutes(now - c),
        Guarantee::Unsure { first, .. } => first.text(now),
        other => format!("{other:?}"),
    };
    format!("{groups:?}|{g}|{}", cal.start_of_day(now))
}

/// The next moment the open list reads differently: a row's time or its move to history, Heimdall's work expiring
/// (`assistant_work_until`, while any of it shows), the sweep, an expiry or midnight. The closed pill reads
/// "Scheduled" whatever the clock, so the island asks this only while open (`next_label_change`).
pub fn next_change(raw: &Json, now: f64, cal: &Cal) -> Option<f64> {
    let rows = schedule::items_at(raw, now);
    let work_until = rows
        .iter()
        .any(|v| v.get("owner").and_then(|o| o.as_str()) == Some("heimdall"))
        .then(|| raw.get(schedule::WORK_UNTIL_KEY).and_then(|v| v.as_f64()))
        .flatten();
    let ages: Vec<f64> = rows
        .iter()
        .filter_map(|v| v.as_object())
        .filter_map(schedule::due)
        .flat_map(|d| [d, d + schedule::HISTORY_AFTER])
        .collect();
    let sweep = match onesys::guarantee(raw, now) {
        Guarantee::Quiet { checked } => Some(checked + onesys::SWEEP_STALE + 1.0),
        _ => onesys::guarantee_next(raw, now),
    };
    ages.into_iter()
        .chain(sweep)
        .chain(work_until)
        .chain(onesys::next_expiry(raw, now))
        .chain(cal.add_days(1, cal.start_of_day(now)))
        .filter(|t| *t > now)
        .min_by(f64::total_cmp)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::jobj;

    #[test]
    fn the_pill_reads_scheduled_whatever_the_rows_hold() {
        let cal = Cal::fixed("Europe/Warsaw", "en_GB");
        let now = cal.local(2026, 12, 14, 16, 50, 0).unwrap();
        let gym = cal.local(2027, 1, 15, 10, 0, 0).unwrap();
        let long = "Call the clinic about the private test results and ask Anna whether the 6 pm slot still works ".repeat(4);
        let with = |extra: serde_json::Value| {
            let mut o = jobj! {"preset": "todo", "list": "scheduled"};
            o.extend(extra.as_object().unwrap().clone());
            Island::new("scheduled", o)
        };
        for island in [
            with(serde_json::json!({})),
            with(serde_json::json!({"items": []})),
            with(serde_json::json!({"title": "Gym with Anna at 6", "items": [{"id":"gym","title":"Gym reminder","due":gym}]})),
            with(serde_json::json!({"items": [{"id":"f","title":"Private failure","due":now+1.0,"wake":"w","wake_state":"failed","yes":{"quote":"tell me"}}]})),
            with(serde_json::json!({"items": [{"id":"l","title":long,"due":now+60.0,"repeat_ms":86_400_000u64}]})),
            with(serde_json::json!({"items": [{"id":"m","title":"Missed thing","due":now-3600.0,"wake":"w","wake_state":"pending","yes":{"quote":"tell me"}}],
                "proposals": [{"id":"p","title":"Secret idea","due":now+900.0}]})),
            with(serde_json::json!({"assistant_work_until": now + 300.0,
                "assistant_work": [{"id":"a","title":"Night pass","due":now+3600.0,"owner":"heimdall","kind":"work"}]})),
        ] {
            assert_eq!(title(&island), Some("Schedule"), "{:?}", island.raw);
        }
        // Another list keeps its own title.
        assert_eq!(title(&Island::new("goals", jobj! {"preset": "todo", "list": "goals"})), None);

        let island = with(serde_json::json!({"items": [
            {"id":"old","title":"GPU chain","due":1794693600},
            {"id":"gym","title":"Gym reminder","due":gym},
            {"id":"failed","title":"Failed","due":now+1.0,"wake_state":"failed"}]}));
        let rows = agenda(&view(&island.raw, now), now);
        assert_eq!(rows.iter().map(|(g, p)| (*g, p.key.as_str())).collect::<Vec<_>>(),
            [(Group::Upcoming, "gym"), (Group::Review, "failed"), (Group::History, "old")], "failures and past items stay outside Upcoming");
        let plan = with(serde_json::json!({"items": [{"id":"gym","title":"Gym reminder","due":gym}]}));
        let linked = with(serde_json::json!({"items": [{"id":"gym","title":"Gym reminder","due":gym,"wake":"wake-1","wake_state":"pending",
            "yes":{"quote":"remind me about the gym"}}]}));
        assert_eq!(schedule::items(&linked.raw).len(), 1, "the user's confirmed wake is a row");
        assert_ne!(label_sig(&plan.raw, now, &cal), label_sig(&linked.raw, now, &cal), "linking a wake redraws the open list");
        let dst = cal.local(2027, 3, 28, 3, 15, 0).unwrap();
        assert_eq!(clock(dst, &cal), "03:15");
    }

    #[test]
    fn owner_and_repeat_come_from_their_fields_never_the_title() {
        let o = |v: serde_json::Value| v.as_object().unwrap().clone();
        assert_eq!(meta(&o(serde_json::json!({"title": "Heimdall: night pass"}))), "You", "missing owner is the user's");
        assert_eq!(meta(&o(serde_json::json!({"title": "Gym", "owner": "user", "repeat_ms": 604_800_000u64}))), "You · ↻ Every week");
        assert_eq!(meta(&o(serde_json::json!({"owner": "heimdall", "kind": "work", "repeat_label": "Weekdays at 05:00"}))), "Heimdall · ↻ Weekdays at 05:00");
        assert_eq!(meta(&o(serde_json::json!({"owner": "heimdall", "repeat_label": "  ", "repeat_ms": 86_400_000u64}))), "Heimdall · ↻ Every day");
        for (ms, words) in [(3_600_000u64, "Every hour"), (10_800_000, "Every 3 h"), (1_800_000, "Every 30 min"), (172_800_000, "Every 2 days"), (1_000, "Repeats")] {
            assert_eq!(repeats(&o(serde_json::json!({"repeat_ms": ms}))).as_deref(), Some(words));
        }
        assert!(repeats(&o(serde_json::json!({"repeat_ms": 0}))).is_none());
        assert!(read_only(&o(serde_json::json!({"owner": "heimdall"}))) && read_only(&o(serde_json::json!({"kind": "work"}))));
        assert!(!read_only(&o(serde_json::json!({"owner": "user", "kind": "reminder"}))));
        assert!(!is_plan(&o(serde_json::json!({"kind": "reminder"}))) && is_plan(&o(serde_json::json!({"kind": "plan", "wake": "w"}))));
        assert!(is_plan(&o(serde_json::json!({}))) && !is_plan(&o(serde_json::json!({"wake": "w"}))), "older rows fall back to the wake link");
    }

    /// A tick reaches exactly one unchanged, eligible original row of the user's by its stable id, or writes nothing.
    #[test]
    fn a_tick_changes_only_the_one_unchanged_eligible_row() {
        let now = 1_800_000_000.0;
        let file = |v: serde_json::Value| v.as_object().unwrap().clone();
        let base = serde_json::json!({"items": [
            {"id": "a", "title": "Call the gym", "due": now + 3600.0, "detail": "kept"},
            {"id": "b", "title": "Buy milk", "due": now + 7200.0},
            {"id": 7, "title": "Numbered", "due": now + 60.0}],
            "assistant_work_until": now + 300.0,
            "assistant_work": [{"id": "w", "title": "Night pass", "owner": "heimdall", "kind": "work", "due": now + 60.0}]});
        let drawn = file(base.clone());

        // The plain case: only row a changes, and only by `done`.
        let mut f = drawn.clone();
        assert!(tick(&drawn, &mut f, "a", "Call the gym", now));
        assert_eq!(f["items"][0], serde_json::json!({"id": "a", "title": "Call the gym", "due": now + 3600.0, "detail": "kept", "done": true}));
        assert_eq!(f["items"][1], base["items"][1]);
        assert_eq!(f["items"][2], base["items"][2]);
        assert_eq!(f["assistant_work"], base["assistant_work"]);
        let mut f = drawn.clone();
        assert!(tick(&drawn, &mut f, "7", "Numbered", now), "a numeric id is still its stable id");
        assert_eq!(f["items"][2]["done"], true);

        // Every way to fail closed leaves the file exactly as it was.
        let refused = |drawn: &Json, now_file: serde_json::Value, key: &str, title: &str, why: &str| {
            let before = file(now_file);
            let mut f = before.clone();
            assert!(!tick(drawn, &mut f, key, title, now), "{why}");
            assert_eq!(f, before, "{why}: nothing written");
        };
        // Stale: the row's words changed since it was drawn; the click names the old title.
        refused(&drawn, serde_json::json!({"items": [{"id": "a", "title": "Cancel the gym", "due": now + 3600.0}]}), "a", "Call the gym", "renamed");
        refused(&drawn, serde_json::json!({"items": [{"id": "a", "title": "Call the gym", "due": now + 90_000.0}, {"id": "b", "title": "Buy milk"}]}), "a", "Call the gym", "moved in time");
        // Rebound: the id now names another row, or the drawn row moved and another took its place in the array.
        refused(&drawn, serde_json::json!({"items": [{"id": "b", "title": "Buy milk", "due": now + 7200.0}, {"id": "a", "title": "Call the vet", "due": now + 3600.0}]}), "a", "Call the gym", "rebound");
        refused(&drawn, serde_json::json!({"items": [{"id": "a", "title": "Call the gym", "due": now + 3600.0, "wake": "wake-a", "yes": {"quote": "remind me"}}]}), "a", "Call the gym", "now linked");
        refused(&drawn, serde_json::json!({"items": [{"id": "a", "title": "Call the gym", "due": now + 3600.0, "owner": "heimdall"}]}), "a", "Call the gym", "now Heimdall's");
        refused(&drawn, serde_json::json!({"items": [{"id": "a", "title": "Call the gym", "due": now + 3600.0, "done": true}]}), "a", "Call the gym", "already done");
        refused(&drawn, serde_json::json!({"items": [{"id": "b", "title": "Buy milk", "due": now + 7200.0}]}), "a", "Call the gym", "gone");
        // Duplicates and trimmed collisions, in the file or in what was drawn.
        refused(&drawn, serde_json::json!({"items": [{"id": "a", "title": "Call the gym", "due": now + 3600.0}, {"id": "a", "title": "Call the gym", "due": now + 3600.0}]}), "a", "Call the gym", "duplicate id");
        refused(&drawn, serde_json::json!({"items": [{"id": "a", "title": "Call the gym", "due": now + 3600.0}, {"id": " a ", "title": "Other", "due": now + 60.0}]}), "a", "Call the gym", "trimmed collision");
        refused(&drawn, serde_json::json!({"items": [{"id": "a", "title": "Call the gym", "due": now + 3600.0}], "assistant_work": [{"id": "a", "title": "Work", "owner": "heimdall"}]}), "a", "Call the gym", "Heimdall's work shares the id");
        let padded = file(serde_json::json!({"items": [{"id": " a", "title": "Call the gym", "due": now + 3600.0}]}));
        refused(&padded, serde_json::Value::Object(padded.clone()), "a", "Call the gym", "a padded id only trims to the key");
        // Never a linked row, Heimdall's work or a row due for review, even unchanged.
        let linked = file(serde_json::json!({"items": [{"id": "l", "title": "Gym class", "due": now + 3600.0, "wake": "wake-l", "yes": {"quote": "remind me"}}]}));
        refused(&linked, serde_json::Value::Object(linked.clone()), "l", "Gym class", "linked wake");
        refused(&drawn, base.clone(), "w", "Night pass", "Heimdall's work");
        let mine_but_work = file(serde_json::json!({"items": [{"id": "k", "title": "Kind work", "kind": "work", "due": now + 60.0}]}));
        refused(&mine_but_work, serde_json::Value::Object(mine_but_work.clone()), "k", "Kind work", "a work row in items");
        let failed = file(serde_json::json!({"items": [{"id": "x", "title": "Failed", "due": now + 60.0, "status": "failed"}]}));
        refused(&failed, serde_json::Value::Object(failed.clone()), "x", "Failed", "a row under review");
        // A drawn copy that never held the row (an old frame) writes nothing either.
        refused(&file(serde_json::json!({"items": []})), base.clone(), "a", "Call the gym", "not drawn");
    }

    /// Heimdall's work holds only until `assistant_work_until`: the open list's rows, its clock signature and its next
    /// timer all read the same `items_at(raw, now)`, so work leaves the list at that moment and no timer is set for it
    /// afterwards, nor for work that was never fresh.
    #[test]
    fn heimdalls_work_leaves_the_open_list_when_its_hold_runs_out() {
        let cal = Cal::fixed("Europe/Warsaw", "en_GB");
        let now = cal.local(2026, 12, 14, 16, 50, 0).unwrap();
        let until = now + 300.0;
        let raw = |until: Option<f64>| {
            let mut o = serde_json::json!({
                "items": [{"id": "gym", "title": "Gym reminder", "due": now + 86_400.0}],
                "assistant_work": [{"id": "w", "title": "Night pass", "due": now + 7200.0, "owner": "heimdall", "kind": "work"}]});
            if let Some(t) = until {
                o["assistant_work_until"] = t.into();
            }
            o.as_object().unwrap().clone()
        };
        let keys = |raw: &Json, at: f64| agenda(&view(raw, at), at).into_iter().map(|(_, p)| p.key).collect::<Vec<_>>();
        let fresh = raw(Some(until));
        assert_eq!(keys(&fresh, now), ["w", "gym"], "fresh work is a row beside the user's");
        assert_eq!(keys(&fresh, until), ["gym"], "gone at the hold's end, not a frame later");
        assert_eq!(keys(&raw(None), now), ["gym"], "no hold: no work");
        assert_eq!(keys(&raw(Some(now - 1.0)), now), ["gym"], "a past hold: no work");
        // The timer fires at the hold's end while work shows, and the signature differs on either side of it.
        assert_eq!(next_change(&fresh, now, &cal), Some(until));
        assert_ne!(label_sig(&fresh, until - 1.0, &cal), label_sig(&fresh, until, &cal), "the open list redraws when work leaves");
        assert_eq!(label_sig(&fresh, until, &cal), label_sig(&raw(None), until, &cal), "after the hold it reads as if no work was written");
        // After the hold, or with no work showing, the hold is no reason to wake: the next change is the user's row.
        let after = next_change(&fresh, until, &cal).unwrap();
        assert!(after > until && after != now + 7200.0, "the expired work's own time sets no timer: {after}");
        assert_eq!(next_change(&raw(None), now, &cal), next_change(&raw(Some(now - 1.0)), now, &cal));
        let mut idle = raw(Some(until));
        idle.insert("assistant_work".into(), serde_json::json!([]));
        assert_ne!(next_change(&idle, now, &cal), Some(until), "a hold with no work behind it sets no timer");
        // A tick target is read at the same `now`; Heimdall's work never becomes one, fresh or expired.
        assert!(tick_target(&fresh, "w", "Night pass", now).is_none() && tick_target(&fresh, "w", "Night pass", until).is_none());
        assert!(tick_target(&fresh, "gym", "Gym reminder", until).is_some());
    }

    pub(crate) fn scheduled_draws_the_week_and_rows_by_time_and_no_done_line() {
        let now = time::now();
        let cal = Cal::current();
        let island = Island::new(
            "scheduled",
            jobj! {"preset": "todo", "list": "scheduled",
            "guarantee": {"checked": now - 120.0, "waiting": [], "unsure": []},
            "items": [{"id": "a", "title": "Later one", "due": now + 50.0 * 3600.0}, {"id": "b", "title": "No time"}, {"id": "c", "title": "Soon", "due": now + 1800.0},
                      {"id": "d", "title": "Quota watch · done", "due": now + 7200.0, "done": true}, {"id": "e", "title": "Far", "due": now + 20.0 * 86400.0},
                      {"id": "f", "title": "Gym class", "due": now + 3600.0, "wake": "wake-f", "wake_state": "pending", "repeat_ms": 604_800_000u64,
                       "yes": {"by": "voice", "quote": "remind me about the gym class every week"}}],
            "assistant_work_until": now + 300.0,
            "assistant_work": [{"id": "w", "title": "Night pass", "due": now + 2.0 * 3600.0, "owner": "heimdall", "kind": "work",
                                "repeat_label": "Every night", "detail": "raw args --private"}],
            // A legacy queue: never drawn, never answerable.
            "proposals": [{"id": "p", "title": "Release: check model licences", "due": now + 20.0 * 3600.0, "why": "Toby said", "shown": now}]},
        );
        let mut body = Body::empty();
        build(&island, &layer(), 0.0, 328.0, 2.0, &HashSet::new(), &mut body, &cal);
        let mut rows: Vec<(f64, String)> = body
            .rows
            .iter()
            .filter(|(k, _)| k.starts_with("row:"))
            .map(|(k, r)| (r.0.frame().origin.y, k.clone()))
            .collect();
        rows.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        assert_eq!(
            rows.iter().map(|r| r.1.as_str()).collect::<Vec<_>>(),
            ["row:c", "row:f", "row:w", "row:a", "row:e", "row:b"],
            "upcoming by time, the user's and Heimdall's together, undated last"
        );
        assert!(body.rows["row:c"].1.starts_with("Soon|You|"), "{}", body.rows["row:c"].1);
        assert!(body.rows["row:f"].1.starts_with("Gym class|You · ↻ Every week|"), "a set reminder is not a plan: {}", body.rows["row:f"].1);
        assert!(body.rows["row:w"].1.starts_with("Night pass|Heimdall · ↻ Every night|"), "{}", body.rows["row:w"].1);
        assert!(!body.rows["row:w"].1.contains("raw args"), "Heimdall's work shows no detail");
        assert!(body.rows["row:b"].1.starts_with("No time|"), "undated");
        // Foster item 12: every promise of the user's ticks off from its ring; Heimdall's work has no control at all.
        let mut ticks: Vec<&str> = body
            .regions
            .iter()
            .filter_map(|r| match &r.control {
                Control::Tick { key, .. } => Some(key.as_str()),
                _ => None,
            })
            .collect();
        ticks.sort();
        assert_eq!(ticks, ["a", "b", "c", "e"]);
        assert!(!body.rows.contains_key("guarantee"), "nothing waits: no reassurance line");
        assert!(!body.rows.keys().any(|k| k.starts_with("proposal")), "no proposal row");
        assert!(!body.regions.iter().any(|r| matches!(&r.control, Control::Yes { .. })), "no acceptance anywhere");
        let w = body.rows["row:w"].0.frame();
        assert!(!body.regions.iter().any(|r| r.rect.y >= w.origin.y - 0.5 && r.rect.y < w.origin.y + w.size.height - 0.5),
            "Heimdall's row has no region");
        let mut opened = Body::empty();
        build(&island, &layer(), 0.0, 328.0, 2.0, &["scheduled:item:w".to_owned()].into(), &mut opened, &cal);
        assert!(!opened.rows["row:w"].1.contains("raw args"), "nor when its key is in the open set");
        assert!(next_change(&island.raw, now, &cal).is_some_and(|t| t > now && t <= now + 1801.0));
    }

    /// Only the first missed promise is replaced by the alert. Many upcoming rows fold after six.
    /// Run by `mac::tests::appkit_renders`, in one process with the other AppKit renders (TST-11).
    pub(crate) fn a_missed_promise_is_asked_once_and_many_rows_fold() {
        let now = time::now();
        let cal = Cal::current();
        let mut items = vec![serde_json::json!({"id": "m", "title": "Apps: pay the developer fee", "due": now - 30.0 * 3600.0})];
        for k in 0..10 {
            items.push(serde_json::json!({"id": format!("i{k}"), "title": format!("Item {k}"), "due": now + (k as f64 + 2.0) * 3600.0}));
        }
        let island = Island::new(
            "scheduled",
            jobj! {"preset": "todo", "list": "scheduled", "items": items,
            "guarantee": {"checked": now - 60.0, "waiting": [{"id": "missed:m", "title": "Missed: Apps: pay the developer fee", "line": "was due yesterday",
                "source": {"id": "m", "list": "scheduled"}, "choices": [{"label": "Done", "action": "done"}, {"label": "Drop", "action": "drop"}]}, {"id": "w2", "title": "x"}]}},
        );
        let mut body = Body::empty();
        build(&island, &layer(), 0.0, 328.0, 2.0, &HashSet::new(), &mut body, &cal);
        let choices: Vec<&str> = body
            .regions
            .iter()
            .filter_map(|r| match &r.control {
                Control::Waiting { id, action, .. } if id == "missed:m" => Some(action.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(choices, ["done", "drop"]);
        assert!(
            body.rows["guarantee"].1.contains("|Apps: pay the developer fee|"),
            "the title without 'Missed:'"
        );
        assert!(!body.rows.contains_key("row:m"), "not drawn twice");

        assert_eq!(body.rows.keys().filter(|k| k.starts_with("row:")).count(), OPEN_CAP);
        assert!(body.rows[ALL_KEY].1.starts_with("4 later"));
        let mut body = Body::empty();
        build(&island, &layer(), 0.0, 328.0, 2.0, &[ALL_KEY.to_owned()].into(), &mut body, &cal);
        assert_eq!(body.rows.keys().filter(|k| k.starts_with("row:")).count(), 10);
        let stale = Island::new(
            "scheduled",
            jobj! {"preset": "todo", "list": "scheduled", "guarantee": {"checked": now - 2400.0}},
        );
        let mut body = Body::empty();
        build(&stale, &layer(), 0.0, 328.0, 2.0, &HashSet::new(), &mut body, &cal);
        assert!(body.rows["guarantee"].1.starts_with("sNot checked for 40 min"), "{}", body.rows["guarantee"].1);
        assert!(
            body.rows.contains_key("empty") && !body.rows.keys().any(|k| k.starts_with("row:")),
            "no upcoming commitments"
        );
    }
}
