//! A job island's run, drawn as the reference's status card (islands redesign, 22 Nov;
//! `lab/islands-redesign/reference.md`) from the `band` part Heimdall's code writes: the helper rows (when the part
//! carries them), a meta row (the model on the left, how long on the right), a thin segmented bar (one segment per
//! stage, widths by time, the stage in hand lit) and the step list (a glyph, the stage in words, past tense once
//! finished, its length on the right; the newest at the bottom, the oldest leaving at the top).
//!
//! Bug note 2026-12-07T21-30-06 ("they should just have more details"): under the now line, the
//! plan's step in hand (`plan`: "3/5  Benchmark 32 lines"), the last few things the job did (`log`: "Edited
//! pocket_engine.mm"), one compact row each, and how much it did on the meta row beside the model (`tally`: "42 tools ·
//! 6 files"). Each only when the band carries it; with a log the step list keeps at most three rows.
//!
//! Neutral like the band before it: white and greys; orange only while the user must answer, red for a
//! failure, green once done. Each row, the meta row and the bar are keyed layers (`row:step<n>`, `row:meta`,
//! `row:bar`), so an update slides kept rows, raises a new step in from below and cross-fades a row whose words
//! changed (`Ctl::transition_rows`). Native layers; nothing moves at rest.

use objc2::rc::Retained;
use objc2_app_kit::NSColor;
use objc2_quartz_core::CALayer;

use super::look::*;
use super::parts::{band_mark, band_segments, Body, Control, HitRegion, MarkTone};
use crate::model::geometry::Rect;
use crate::model::provider::{glyph, past, step_len};
use crate::model::{j, time, Island, Json};

/// Row heights and gaps (points).
const META_H: f64 = 16.0;
const BAR_H: f64 = 3.0;
const BAR_GAP: f64 = 3.0;
const ROW_H: f64 = 24.0;
/// A plan or log row.
const WORK_H: f64 = 19.0;
/// One step's segment on the bar when no share is measured.
const TALLY_W: f64 = 22.0;

/// One step as the list shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    /// Its place among the run's stages (stable while the run goes on: the row's key).
    pub index: usize,
    pub stage: String,
    pub secs: f64,
    pub kind: Kind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Past,
    Now,
    Waiting,
    Failed,
    Paused,
}

impl Step {
    /// The words on its row: finished stages in the past tense.
    pub fn label(&self) -> String {
        match self.kind {
            Kind::Past => past(&self.stage),
            _ => self.stage.clone(),
        }
    }
}

/// The run's steps from a band part's segments and the job's state: the last stage is the one in hand while the
/// job is not over; at most `max` rows, the newest kept.
pub fn steps(p: &Json, state: &str, max: usize) -> Vec<Step> {
    let segs = band_segments(
        j::objs(p.get("segments"))
            .unwrap_or_default()
            .into_iter()
            .map(|o| (j::str(o.get("title")).unwrap_or("").to_owned(), j::num(o.get("secs")).unwrap_or(0.0).max(0.0)))
            .filter(|(n, _)| !n.is_empty())
            .collect(),
    );
    let last = segs.len().saturating_sub(1);
    let over = matches!(state, "done" | "failed");
    let all: Vec<Step> = segs
        .into_iter()
        .enumerate()
        .map(|(i, (stage, secs))| {
            let kind = if stage == "Failed" || stage == "Stopped" {
                Kind::Failed
            } else if i != last || state == "done" {
                Kind::Past
            } else if stage == "Paused" {
                Kind::Paused
            } else if state == "waiting" {
                Kind::Waiting
            } else if state == "failed" {
                Kind::Failed
            } else if over {
                Kind::Past
            } else {
                Kind::Now
            };
            Step { index: i, stage, secs, kind }
        })
        .collect();
    let skip = all.len().saturating_sub(max.max(1));
    all.into_iter().skip(skip).collect()
}

/// How many rows the list keeps: five, three under the island agent's graphic.
pub fn max_rows(has_graphic: bool) -> usize {
    if has_graphic { 3 } else { 5 }
}

/// The job's length for the meta row: running, since it started (refreshed by the body's clock); over, start to end.
fn length(island: &Island, born: Option<f64>) -> Option<(Box<dyn Fn() -> String>, bool)> {
    let started = island.started().or(born)?;
    if matches!(island.state(), "done" | "failed") {
        let end = island.ended().or(island.updated()).unwrap_or(started);
        let s = step_len(end - started);
        return Some((Box::new(move || s.clone()), false));
    }
    Some((Box::new(move || step_len(time::now() - started)), true))
}

/// A keyed layer for one piece of the card at `y`, opaque on the island's black (a row sliding over another covers
/// it cleanly), recorded in `body.rows` with what it shows.
fn keyed_row(root: &CALayer, body: &mut Body, key: &str, sig: String, y: f64, w: f64, h: f64) -> Retained<CALayer> {
    let l = layer();
    l.setAnchorPoint(pt(0.0, 0.0));
    l.setFrame(cgr(Rect::new(0.0, y, w, h)));
    set_bg(&l, &island_fill());
    root.addSublayer(&l);
    body.rows.insert(format!("row:{key}"), (l.clone(), sig));
    l
}

/// Draws the card's run part into `root` from `y0`; returns the y under it.
#[allow(clippy::too_many_arguments)]
pub fn build(island: &Island, p: &Json, root: &CALayer, y0: f64, w: f64, scale: f64, born: Option<f64>, max: usize, body: &mut Body) -> f64 {
    let state = j::str(p.get("state")).unwrap_or(island.state());
    let state = if island.state() == "done" { "done" } else { state };
    // What it is doing now, or why it failed, opens the card (bug notes 2026-11-30T09-45-54 and 09-46-45): the pill
    // keeps one line and says only "Failed"; the reason is here, whole, up to three lines, one click away.
    let mut y = y0;
    if let Some((text, tone)) = subtitle(island).filter(|(_, t)| *t != Tone::Green) {
        let colour = match tone {
            Tone::Quiet => white(0.75),
            Tone::Old => white(0.45),
            Tone::Amber => orange(),
            Tone::Green => green(),
            Tone::Red => red(),
        };
        let t = text_layer(&text, &system(13.0, Weight::Regular), &colour, w, 3, Align::Left, false, scale);
        let th = t.bounds().size.height.ceil();
        let row = keyed_row(root, body, "now", format!("{tone:?}|{text}"), y, w, th);
        t.setPosition(pt(0.0, 0.0));
        row.addSublayer(&t);
        y += th + 10.0;
    }
    let mut y = helper_rows(p, root, y, w, scale);
    y = work_rows(p, root, y, w, scale, body);
    let has_log = j::arr(p.get("log")).is_some_and(|l| !l.is_empty());
    let rows = steps(p, state, if has_log { max.min(3) } else { max });
    let question = island.raw.get("attention").and_then(serde_json::Value::as_str) == Some("question");
    // The meta row: the model on the left, how long on the right.
    // How much it did beside the model ("Gemini 4 Neon · 42 tools · 6 files").
    let label = match (island.model_label(), tally_words(p)) {
        (Some(m), Some(t)) => Some(format!("{m} \u{b7} {t}")),
        (m, t) => m.or(t),
    };
    let len = length(island, born);
    if label.is_some() || len.is_some() {
        let meta_font = system(11.5, Weight::Regular);
        let tint = white(0.5);
        let clock_text = len.as_ref().map(|(f, _)| f()).unwrap_or_default();
        let row = keyed_row(root, body, "meta", format!("{}|{}", label.clone().unwrap_or_default(), len.as_ref().is_some_and(|(_, live)| *live)), y, w, META_H);
        if let Some(l) = &label {
            let t = text1(l, &meta_font, &tint, (w - 110.0).max(w * 0.6), scale);
            t.setPosition(pt(0.0, (META_H - t.bounds().size.height) / 2.0));
            row.addSublayer(&t);
        }
        if let Some(v) = island.progress().filter(|_| state == "running") {
            // The measured share, before the clock, in the same grey digits.
            let pc = text1(&format!("{}%", (v * 100.0).round() as i64), &digits(11.5, Weight::Medium), &white(0.85), 60.0, scale);
            let cw = len.as_ref().map_or(0.0, |(f, _)| text_width(&f(), &digits(11.5, Weight::Regular)) + 10.0);
            pc.setPosition(pt(w - cw - pc.bounds().size.width, (META_H - pc.bounds().size.height) / 2.0));
            row.addSublayer(&pc);
        }
        if let Some((f, live)) = len {
            let cw = 90.0;
            let t = text_layer(&clock_text, &digits(11.5, Weight::Regular), &tint, cw, 1, Align::Right, false, scale);
            let th = t.bounds().size.height;
            t.setBounds(cgr(Rect::new(0.0, 0.0, cw, th)));
            t.setPosition(pt(w - cw, (META_H - th) / 2.0));
            row.addSublayer(&t);
            if live {
                body.clock = Some((t, f));
            }
        }
        y += META_H + 7.0;
    }
    // The bar answers "how far" (climb round 2, 22 Nov). A measured share: one continuous track filled to it, the
    // number on the meta row. Otherwise one equal segment per step so far, finished ones a quiet grey, the one in
    // hand white (orange waiting, red failed); done, all a neutral grey: the check already says done.
    let all = steps(p, state, usize::MAX);
    if !all.is_empty() {
        let progress = island.progress().filter(|_| state == "running");
        let row = keyed_row(root, body, "bar", format!("{}|{state}|{}", all.len(), progress.map_or(-1, |v| (v * 20.0).round() as i64)), y, w, BAR_H + 2.0);
        if let Some(v) = progress {
            row.addSublayer(&boxed(0.0, 1.0, w, BAR_H, &white(0.16), BAR_H / 2.0));
            row.addSublayer(&boxed(0.0, 1.0, (w * v).max(BAR_H), BAR_H, &white(0.95), BAR_H / 2.0));
        } else {
            // Truth fix after climb round 4 (both judges): with no measured share the bar claims no denominator. It
            // is a tally of the steps so far, short segments of one width from the left with no track behind them;
            // only a run with too many steps to fit shrinks them to the width.
            let n = all.len() as f64;
            let sw = TALLY_W.min(((w - BAR_GAP * (n - 1.0)) / n).max(2.0));
            for (k, s) in all.iter().enumerate() {
                let colour: Retained<NSColor> = match (state, s.kind) {
                    ("done", _) => white(0.42),
                    (_, Kind::Failed) => red(),
                    (_, Kind::Waiting) => orange(),
                    (_, Kind::Now) => white(0.95),
                    (_, Kind::Paused) => white(0.4),
                    _ => white(0.34),
                };
                row.addSublayer(&boxed(k as f64 * (sw + BAR_GAP), 1.0, sw, BAR_H, &colour, BAR_H / 2.0));
            }
        }
        y += BAR_H + 2.0;
        if !rows.is_empty() {
            y += 10.0;
        }
    } else if label.is_some() || island.started().or(born).is_some() {
        // The meta row alone: no gap under it.
        y -= 7.0;
    }
    // The steps, newest at the bottom.
    let font = system(13.0, Weight::Regular);
    let now_font = system(13.0, Weight::Medium);
    let len_font = digits(12.0, Weight::Regular);
    for s in &rows {
        let (g, gc, tc, lc): (&str, Retained<NSColor>, Retained<NSColor>, Retained<NSColor>) = match s.kind {
            // Finished steps a quieter grey, so the step in hand leads (climb round 3).
            Kind::Past => (glyph(&s.stage), white(0.36), white(0.58), white(0.36)),
            Kind::Now => (glyph(&s.stage), white(0.95), white(0.95), white(0.55)),
            // Anything waiting on the user is amber, a question too (colour carries the state).
            Kind::Waiting if question => ("questionmark.circle.fill", orange(), orange(), white(0.55)),
            Kind::Waiting => ("bell.fill", orange(), orange(), white(0.55)),
            Kind::Failed => ("xmark", red(), red(), white(0.4)),
            Kind::Paused => ("pause", white(0.55), white(0.6), white(0.4)),
        };
        let label = s.label();
        // What the job is doing now is the line under the title (`subtitle`), so the steps
        // carry no second line of their own.
        let dh = 0.0;
        let row = keyed_row(root, body, &format!("step{}", s.index), format!("{label}|{:?}", s.kind), y, w, ROW_H);
        let g = if symbol_exists(g) { g } else { "circle.dotted" };
        let gl = symbol_layer(g, 11.5, &[gc], Weight::Medium, scale);
        gl.setPosition(pt(7.0, ROW_H / 2.0));
        row.addSublayer(&gl);
        let lt = text1(&step_len(s.secs), &len_font, &lc, 70.0, scale);
        let lw = lt.bounds().size.width;
        lt.setPosition(pt(w - lw, (ROW_H - lt.bounds().size.height) / 2.0));
        let t = text1(&label, if s.kind == Kind::Now { &now_font } else { &font }, &tc, w - 24.0 - lw - 10.0, scale);
        t.setPosition(pt(22.0, (ROW_H - t.bounds().size.height) / 2.0));
        row.addSublayer(&t);
        // A failure has no length worth saying.
        if s.kind != Kind::Failed {
            row.addSublayer(&lt);
        }
        // Bug note 2026-11-20T17-56-51, kept: a real wait opens its thread in T3 at the question or approval.
        if s.kind == Kind::Waiting {
            if let Some(link) = island.raw.get("t3link").and_then(serde_json::Value::as_str).filter(|l| crate::model::island::t3_thread_link(l)) {
                body.regions.push(HitRegion { rect: Rect::new(0.0, y, w, ROW_H + dh), control: Control::Open { target: link.to_owned(), from: None, image: None } });
            }
        }
        y += ROW_H + dh;
    }
    y
}

/// The band's `tally` in words: "42 tools · 6 files" (one tool, one file), only what is there.
pub fn tally_words(p: &Json) -> Option<String> {
    let t = j::obj(p.get("tally"))?;
    let mut parts = Vec::new();
    for (k, one, many) in [("tools", "tool", "tools"), ("files", "file", "files")] {
        if let Some(n) = j::num(t.get(k)).filter(|n| *n >= 1.0) {
            parts.push(format!("{} {}", n as i64, if n as i64 == 1 { one } else { many }));
        }
    }
    (!parts.is_empty()).then(|| parts.join(" \u{b7} "))
}

/// The plan's step in hand as its row says it: ("3/5", "Benchmark 32 lines").
pub fn plan_words(p: &Json) -> Option<(String, String)> {
    let pl = j::obj(p.get("plan"))?;
    let title = j::nonempty(pl.get("title"))?.trim().to_owned();
    let (i, n) = (j::num(pl.get("step"))?, j::num(pl.get("total"))?);
    (i >= 1.0 && n >= i).then(|| (format!("{}/{}", i as i64, n as i64), title))
}

/// The band's `log`: its lines, oldest first, at most three.
pub fn log_lines(p: &Json) -> Vec<String> {
    let all: Vec<String> = j::arr(p.get("log")).map(|a| a.iter().filter_map(|v| v.as_str()).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect()).unwrap_or_default();
    let skip = all.len().saturating_sub(3);
    all.into_iter().skip(skip).collect()
}

/// The plan's step in hand and the last few actions, one compact row each (keyed `row:plan`, `row:log<n>`): the plan
/// row a list glyph, its place in grey digits and the step in white; the log rows small and grey, the newest the
/// brightest, under a hairline that starts each.
fn work_rows(p: &Json, root: &CALayer, y0: f64, w: f64, scale: f64, body: &mut Body) -> f64 {
    let mut y = y0;
    if let Some((place, title)) = plan_words(p) {
        let row = keyed_row(root, body, "plan", format!("{place}|{title}"), y, w, WORK_H);
        let g = symbol_layer("list.bullet", 10.5, &[white(0.55)], Weight::Medium, scale);
        g.setPosition(pt(7.0, WORK_H / 2.0));
        row.addSublayer(&g);
        let pf = digits(12.0, Weight::Medium);
        let pt_ = text1(&place, &pf, &white(0.55), 60.0, scale);
        pt_.setPosition(pt(22.0, (WORK_H - pt_.bounds().size.height) / 2.0));
        row.addSublayer(&pt_);
        let x = 22.0 + pt_.bounds().size.width + 7.0;
        let t = text1(&title, &system(13.0, Weight::Regular), &white(0.88), w - x, scale);
        t.setPosition(pt(x, (WORK_H - t.bounds().size.height) / 2.0));
        row.addSublayer(&t);
        y += WORK_H;
    }
    let lines = log_lines(p);
    let n = lines.len();
    for (k, line) in lines.iter().enumerate() {
        // Oldest dimmest: the eye lands on the newest, at the bottom.
        let a = match n - 1 - k { 0 => 0.72, 1 => 0.52, _ => 0.4 };
        let row = keyed_row(root, body, &format!("log{k}"), line.clone(), y, w, WORK_H);
        let tick = boxed(10.0, (WORK_H - 1.5) / 2.0, 5.0, 1.5, &white(a * 0.8), 0.75);
        row.addSublayer(&tick);
        let t = text1(line, &system(12.0, Weight::Regular), &white(a), w - 22.0, scale);
        t.setPosition(pt(22.0, (WORK_H - t.bounds().size.height) / 2.0));
        row.addSublayer(&t);
        y += WORK_H;
    }
    if y > y0 { y += 9.0 }
    y
}

/// The tone of the line under a job's title: the state at a glance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Quiet,
    Old,
    Amber,
    Green,
    Red,
}

/// The first line of a job's open card ("oh, we are doing this"; under the title until the slim
/// pill of night1130): what it
/// does now while it runs (the measured share first), what it waits on, how long it took, or why it failed.
pub fn subtitle(island: &Island) -> Option<(String, Tone)> {
    let state = island.state();
    let stage = island.stage().filter(|s| !s.trim().is_empty());
    match state {
        "done" => {
            let took = island.started().zip(island.ended().or(island.updated())).map(|(a, b)| step_len(b - a));
            Some((took.map_or_else(|| "Done".to_owned(), |t| format!("Done in {t}")), Tone::Green))
        }
        "failed" => Some((island.summary().or(stage).unwrap_or_else(|| "Failed".to_owned()), Tone::Red)),
        "waiting" => detail_of(island, Kind::Waiting).map(|(d, _)| d).or(stage).map(|d| (d, Tone::Amber)),
        _ => {
            let (line, tone) = match detail_of(island, Kind::Now) {
                Some((d, old)) => (Some(d), if old { Tone::Old } else { Tone::Quiet }),
                None => (stage, Tone::Quiet),
            };
            let line = match (island.progress(), line) {
                (Some(v), Some(l)) => Some(format!("{}% \u{b7} {l}", (v * 100.0).round() as i64)),
                (Some(v), None) => Some(format!("{}%", (v * 100.0).round() as i64)),
                (None, l) => l,
            };
            // When it should end, when Heimdall had a basis for it (bug note 2026-12-07T14-32-33).
            let eta = island.eta().and_then(|(at, basis)| eta_words(at, &basis, time::now(), &crate::model::due::Cal::current()));
            match (line, eta) {
                (Some(l), Some(e)) => Some((format!("{l} \u{b7} {e}"), tone)),
                (l, e) => l.or(e).map(|t| (t, tone)),
            }
        }
    }
}

/// A running job's expected end as the card says it: "done ~15:40" today, "done ~Tue 09:10" on a later day, "by past
/// runs" when only past runs of its commands give it. Nothing once the time has passed (the job outran it).
pub fn eta_words(at: f64, basis: &str, now: f64, cal: &crate::model::due::Cal) -> Option<String> {
    if at <= now { return None }
    let (h, m) = cal.hour_minute(at);
    let day = if cal.days(now, at) >= 1 { format!("{} ", cal.weekday(at)) } else { String::new() };
    let tail = if basis == "history" { " by past runs" } else { "" };
    Some(format!("done ~{day}{h:02}:{m:02}{tail}"))
}

/// The second line of the stage in hand, and whether it is old (dimmed with its age, islands audit 17 Nov): the
/// question or command Heimdall's binding wrote (`t3q` text parts) while it waits, else the agent's now line.
pub fn detail_of(island: &Island, kind: Kind) -> Option<(String, bool)> {
    use crate::model::onesys;
    if kind == Kind::Waiting {
        if let Some(t) = island.parts().iter().find(|q| j::str(q.get("type")) == Some("text") && j::boolean(q.get("t3q")) == Some(true)) {
            return j::str(t.get("value")).filter(|v| !v.trim().is_empty()).map(|v| (v.to_owned(), false));
        }
    }
    if !matches!(kind, Kind::Now | Kind::Waiting | Kind::Failed) {
        return None;
    }
    let s = island.summary()?;
    match onesys::line_age(island, time::now()) {
        Some(a) => Some((format!("{s} \u{b7} {}", onesys::minutes(a)), true)),
        None => Some((s, false)),
    }
}

/// The band's helper rows (a lit white dot for one working now, a grey mark for one ended, names only), for a band
/// part that carries them; a job island sent to do something counts them on its fact line instead (`nohelpers`).
fn helper_rows(p: &Json, root: &CALayer, y0: f64, w: f64, scale: f64) -> f64 {
    let helpers: Vec<&Json> = if j::boolean(p.get("nohelpers")) == Some(true) { vec![] } else { j::objs(p.get("helpers")).unwrap_or_default().into_iter().take(4).collect() };
    let mut y = y0;
    for h in &helpers {
        let title = j::str(h.get("title")).unwrap_or("").to_owned();
        let cy = y + 13.0;
        let state = j::str(h.get("state")).unwrap_or("done");
        if state == "now" || state == "waiting" {
            let c = if state == "waiting" { orange() } else { ink() };
            let dot = boxed(4.0, cy - 4.0, 8.0, 8.0, &c, 4.0);
            root.addSublayer(&dot);
            let t = text1(&title, &system(14.0, Weight::Semibold), &ink(), w - 24.0, scale);
            t.setPosition(pt(22.0, cy - t.bounds().size.height / 2.0));
            root.addSublayer(&t);
        } else {
            let (symbol, tone) = band_mark(state);
            let colour = match tone { MarkTone::Red => red(), MarkTone::Grey => white(0.4) };
            let tick = sym(symbol, 10.0, std::slice::from_ref(&colour), scale);
            tick.setPosition(pt(8.0, cy));
            root.addSublayer(&tick);
            let t = text1(&title, &system(13.0, Weight::Regular), &white(0.4), w - 24.0, scale);
            t.setPosition(pt(22.0, cy - t.bounds().size.height / 2.0));
            root.addSublayer(&t);
        }
        y += 26.0;
    }
    if !helpers.is_empty() {
        y += 8.0;
    }
    y
}

#[cfg(test)]
mod tests {
    use super::*;

    fn band(segs: &[(&str, f64)]) -> Json {
        crate::jobj! {"type": "band", "segments": segs.iter().map(|(t, s)| serde_json::json!({"title": t, "secs": s})).collect::<Vec<_>>()}
    }

    #[test]
    fn the_stage_in_hand_is_the_last_and_finished_ones_read_in_the_past() {
        let p = band(&[("Reading", 59.0), ("Reading", 3.0), ("Editing", 95.0), ("Testing", 40.0)]);
        let s = steps(&p, "running", 5);
        assert_eq!(s.iter().map(|s| (s.label(), s.kind)).collect::<Vec<_>>(), [("Read".to_string(), Kind::Past), ("Edited".into(), Kind::Past), ("Testing".into(), Kind::Now)]);
        assert_eq!(s[0].secs, 62.0, "a stage that runs on is one step");
        let done = steps(&p, "done", 5);
        assert!(done.iter().all(|s| s.kind == Kind::Past), "{done:?}");
        assert_eq!(steps(&p, "waiting", 5).last().unwrap().kind, Kind::Waiting);
        assert_eq!(steps(&band(&[("Reading", 5.0), ("Failed", 0.0)]), "failed", 5).last().unwrap().kind, Kind::Failed);
    }

    /// 18:52-18:54: the line under the title says what the job does, in its state's colour.
    #[test]
    fn the_line_under_the_title_says_what_it_does_in_its_states_colour() {
        let i = |o: Json| Island::new("j", o);
        assert_eq!(subtitle(&i(crate::jobj! {"state": "running", "stage": "Testing", "summary": "Running the tests"})), Some(("Running the tests".into(), Tone::Quiet)));
        assert_eq!(subtitle(&i(crate::jobj! {"state": "running", "stage": "Downloading", "progress": 0.42})), Some(("42% \u{b7} Downloading".into(), Tone::Quiet)));
        let wait = crate::jobj! {"state": "waiting", "stage": "Needs approval", "parts": [{"type": "text", "value": "git push", "t3q": true}]};
        assert_eq!(subtitle(&i(wait)), Some(("git push".into(), Tone::Amber)));
        assert_eq!(subtitle(&i(crate::jobj! {"state": "done", "started": 1000.0, "ended": 1180.0})), Some(("Done in 3 min".into(), Tone::Green)));
        assert_eq!(subtitle(&i(crate::jobj! {"state": "failed", "summary": "The signing step refused"})), Some(("The signing step refused".into(), Tone::Red)));
    }

    /// Bug note 2026-12-07T14-32-33: a running job with a basis says when it should end; without one, or once that
    /// time has passed, or once it is done, nothing is said.
    #[test]
    fn a_running_job_says_when_it_should_end_only_with_a_basis() {
        let cal = crate::model::due::Cal::fixed("Europe/Warsaw", "en_GB");
        // 7 Dec 2026 14:30 in Warsaw (13:30 UTC).
        let now = 1_796_650_200.0;
        assert_eq!(eta_words(now + 70.0 * 60.0, "progress", now, &cal).as_deref(), Some("done ~15:40"));
        assert_eq!(eta_words(now + 30.0 * 60.0, "history", now, &cal).as_deref(), Some("done ~15:00 by past runs"));
        assert!(eta_words(now + 24.0 * 3600.0, "stated", now, &cal).unwrap().starts_with("done ~"), "a later day names it");
        assert_ne!(eta_words(now + 24.0 * 3600.0, "stated", now, &cal).as_deref(), Some("done ~14:30"));
        assert_eq!(eta_words(now - 60.0, "stated", now, &cal), None, "passed: no estimate");
        let i = |o: Json| Island::new("j", o);
        let soon = time::now() + 3600.0;
        let line = subtitle(&i(crate::jobj! {"state": "running", "stage": "Downloading", "progress": 0.42, "eta": soon, "etaBasis": "progress"})).unwrap().0;
        assert!(line.starts_with("42% \u{b7} Downloading \u{b7} done ~"), "{line}");
        assert_eq!(subtitle(&i(crate::jobj! {"state": "running", "stage": "Downloading"})).unwrap().0, "Downloading", "no basis, no estimate");
        assert!(subtitle(&i(crate::jobj! {"state": "done", "started": 1000.0, "ended": 1180.0, "eta": soon})).unwrap().0.starts_with("Done in"));
    }

    /// Bug note 2026-12-07T21-30-06: the plan's step, the last actions and the counts read compactly, only when there.
    #[test]
    fn the_card_says_the_plan_step_the_last_actions_and_the_counts_only_when_there() {
        let p = crate::jobj! {"type": "band", "plan": {"step": 3, "total": 5, "title": "Benchmark 32 lines"}, "tally": {"tools": 42, "files": 1},
            "log": ["Read task-1.log", "Edited a.mm", "Compiled pocket_kernels.metal", "Edited pocket_engine.mm"]};
        assert_eq!(plan_words(&p), Some(("3/5".into(), "Benchmark 32 lines".into())));
        assert_eq!(tally_words(&p).as_deref(), Some("42 tools \u{b7} 1 file"));
        assert_eq!(log_lines(&p), ["Edited a.mm", "Compiled pocket_kernels.metal", "Edited pocket_engine.mm"], "the newest three");
        let empty = crate::jobj! {"type": "band", "plan": {"step": 0, "total": 5, "title": "x"}, "tally": {"tools": 0}, "log": []};
        assert_eq!((plan_words(&empty), tally_words(&empty), log_lines(&empty).len()), (None, None, 0), "nothing empty");
    }

    #[test]
    fn the_list_keeps_the_newest_rows_with_stable_keys() {
        let p = band(&[("Reading", 1.0), ("Editing", 1.0), ("Testing", 1.0), ("Building", 1.0), ("Checking", 1.0), ("Committing", 1.0)]);
        let s = steps(&p, "running", 5);
        assert_eq!(s.iter().map(|s| s.index).collect::<Vec<_>>(), [1, 2, 3, 4, 5], "the oldest leaves at the top");
        assert_eq!(steps(&p, "running", 3).first().unwrap().stage, "Building");
        assert_eq!(max_rows(true), 3);
        assert_eq!(max_rows(false), 5);
        assert!(steps(&band(&[]), "running", 5).is_empty());
    }
}
