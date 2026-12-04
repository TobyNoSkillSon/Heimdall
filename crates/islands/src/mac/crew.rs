//! The Crew island's body (the `crew` part, `model/crew.rs`): who is working on what (bug note
//! 2026-11-17T17-25-02; "the Crew island is much better than it used to be", so its share track,
//! rings and rows stay). First the share track (working blue, waiting on the user orange, failed red, idle grey) with a
//! dot and count per band. Then one row per crewmate at work, waiting on the user or failed, on To do's grid: the state
//! ring, its symbol, its name and under it what it is on (the first sentence of its latest words, two lines at most;
//! its role when it has none), its next schedule as a fixed clock on the right. Whoever waits on the user or failed comes first. The idle
//! and paused ones rest on the bench under the rows, a quiet chip each with its symbol and name; a click on one brings its row up (its role,
//! its last result), a click on that row puts it back. A click on a working row opens its last result in full.
//! Empty: the track empty and the crew's symbol, large and dim. Nothing moves at rest, and no label counts down.

use std::collections::HashSet;

use objc2::rc::Retained;
use objc2_app_kit::NSColor;
use objc2_quartz_core::CALayer;

use super::lists::{discussed_color, keyed, lines_layer, running_color, share_graphic, waiting_color, TODO_MARK_CX, TODO_RING_CX, TODO_TEXT_X};
use super::look::*;
use super::parts::{Body, Control, HitRegion};
use crate::model::crew::{next_label, Crew, Mate, MateState, SYMBOL};
use crate::model::runway::first_sentence;
use crate::model::due::Cal;
use crate::model::geometry::Rect;

const ROW_GAP: f64 = 10.0;
const GRAPHIC_GAP: f64 = 16.0;

fn band_color(s: MateState) -> Retained<NSColor> {
    match s {
        MateState::Working => running_color(),
        MateState::Waiting => waiting_color(),
        MateState::Failed => red(),
        MateState::Idle | MateState::Paused => discussed_color(),
    }
}

/// The state ring, as To do draws its own: dashed blue works, a lit orange ring waits on the user, red failed, a grey ring
/// is idle, a dim pause is paused.
fn ring(s: MateState, scale: f64) -> Retained<CALayer> {
    let (name, colors): (&str, Vec<Retained<NSColor>>) = match s {
        MateState::Working => ("circle.dashed", vec![running_color()]),
        MateState::Waiting => ("circle.inset.filled", vec![waiting_color()]),
        MateState::Failed => ("xmark.circle.fill", vec![white(1.0), red()]),
        MateState::Idle => ("circle", vec![discussed_color()]),
        MateState::Paused => ("pause.circle", vec![white(0.4)]),
    };
    sym(name, 17.0, &colors, scale)
}

/// The bench: a resting crewmate's chip, the gap between chips, and the air above the bench.
const CHIP_H: f64 = 26.0;
const CHIP_GAP: f64 = 6.0;
const BENCH_GAP: f64 = 16.0;
/// The longest "on" line kept (the row cuts it to one line).
const DOING_MAX: usize = 160;

fn resting(s: MateState) -> bool {
    matches!(s, MateState::Idle | MateState::Paused)
}

/// Draws `crew` from `y0` in `root`, `width` wide. Returns the new bottom.
#[allow(clippy::too_many_arguments)]
pub fn build(crew: &Crew, now: f64, cal: &Cal, root: &CALayer, y0: f64, width: f64, scale: f64, open_items: &HashSet<String>, body: &mut Body) -> f64 {
    let c = crew.counts();
    let bands: Vec<(usize, Retained<NSColor>)> = crate::model::crew::BANDS.iter().zip(c).map(|(s, n)| (n, band_color(*s))).collect();
    let mut y = share_graphic("crew", &bands, root, y0, width, scale, body);
    if crew.mates.is_empty() {
        return super::lists::empty_sign(SYMBOL, root, y + 8.0, width, scale, body);
    }
    y += GRAPHIC_GAP;
    let lead = line_height(&body_strong());
    let (rows, bench): (Vec<&Mate>, Vec<&Mate>) = crew.rows().into_iter().partition(|m| !resting(m.state) || open_items.contains(&m.key()));
    for (k, m) in rows.iter().enumerate() {
        if k > 0 {
            y += ROW_GAP;
        }
        let key = m.key();
        let rest = resting(m.state);
        let open = (m.discloses() || rest) && open_items.contains(&key);
        let row = keyed(y, width, 0.0);
        // The next schedule on the right of the name: a small clock and a time that stays true.
        let next = m.next.map(|t| next_label(t, now, cal));
        let mut trailing_w = 0.0;
        if let Some(n) = &next {
            let t = text1(n, &digits(12.0, Weight::Medium), &ink3(), 90.0, scale);
            let tw = t.bounds().size.width;
            t.setPosition(pt(width - tw, (lead - t.bounds().size.height) / 2.0));
            row.addSublayer(&t);
            let clock = symbol_layer("clock", 10.5, &[ink3()], Weight::Medium, scale);
            clock.setPosition(pt(width - tw - 9.0, lead / 2.0));
            row.addSublayer(&clock);
            trailing_w = tw + 24.0;
        }
        let title_c = if m.state == MateState::Paused { ink2() } else { ink() };
        let t = text1(&m.name, &body_strong(), &title_c, width - TODO_TEXT_X - trailing_w, scale);
        t.setPosition(pt(TODO_TEXT_X, (lead - t.bounds().size.height) / 2.0));
        row.addSublayer(&t);
        let mut ry = lead;
        // What it is on, while at work; its role at rest (or with nothing said yet).
        let doing = if rest { None } else { m.last.as_deref().and_then(|l| first_sentence(l, DOING_MAX)) };
        let line = if open && !rest { None } else { doing.clone().or_else(|| m.role.clone()) };
        if let Some(line) = &line {
            let c = if doing.is_some() { white(0.8) } else { ink2() };
            // What it is on may take two lines; a role stays one.
            let l = lines_layer(line, &note_font(), &c, width - TODO_TEXT_X, if doing.is_some() { 2 } else { 1 }, scale);
            l.setPosition(pt(TODO_TEXT_X, ry + 2.0));
            row.addSublayer(&l);
            ry += 2.0 + l.bounds().size.height;
        }
        if open {
            if let Some(last) = &m.last {
                let d = lines_layer(last, &note_font(), &ink(), width - TODO_TEXT_X, 8, scale);
                d.setPosition(pt(TODO_TEXT_X, ry + 6.0));
                row.addSublayer(&d);
                ry += 6.0 + d.bounds().size.height;
            }
        }
        let r = ring(m.state, scale);
        r.setPosition(pt(TODO_RING_CX, lead / 2.0));
        row.addSublayer(&r);
        let symbol = Some(m.symbol()).filter(|s| symbol_exists(s)).unwrap_or_else(|| "person".into());
        let mark = symbol_layer(&symbol, 13.0, &[ink3()], Weight::Medium, scale);
        mark.setPosition(pt(TODO_MARK_CX, lead / 2.0));
        row.addSublayer(&mark);
        row.setBounds(cgr(Rect::new(0.0, 0.0, width, ry)));
        root.addSublayer(&row);
        let sig = [m.name.as_str(), line.as_deref().unwrap_or(""), m.state.name(), next.as_deref().unwrap_or(""), &symbol, if open { m.last.as_deref().unwrap_or("") } else { "" }].join("\u{1}");
        body.rows.insert(format!("row:{key}"), (row, sig));
        if m.discloses() || rest {
            body.regions.push(HitRegion { rect: Rect::new(0.0, y, width, ry), control: Control::Disclose { key } });
        }
        y += ry;
    }
    if !bench.is_empty() {
        if !rows.is_empty() {
            y += BENCH_GAP;
        }
        // The bench: one quiet chip per resting crewmate, its symbol and name, wrapping.
        let g = keyed(y, width, 0.0);
        let f = system(12.0, Weight::Medium);
        let (mut x, mut by) = (0.0, 0.0);
        let mut sig = vec![];
        for m in &bench {
            let symbol = Some(m.symbol()).filter(|s| symbol_exists(s)).unwrap_or_else(|| "person".into());
            let a = if m.state == MateState::Paused { 0.35 } else { 0.62 };
            let (c, cw) = super::marks::chip(&symbol, &m.name, &f, &white(a), &white(a * 0.9), &rgb(0x1C1C1E, 1.0), CHIP_H, 10.0, width, scale);
            if x > 0.0 && x + cw > width {
                x = 0.0;
                by += CHIP_H + CHIP_GAP;
            }
            c.setPosition(pt(x, by));
            g.addSublayer(&c);
            body.regions.push(HitRegion { rect: Rect::new(x, y + by, cw, CHIP_H), control: Control::Disclose { key: m.key() } });
            sig.push(format!("{}:{}:{symbol}", m.name, m.state.name()));
            x += cw + CHIP_GAP;
        }
        let bh = by + CHIP_H;
        g.setBounds(cgr(Rect::new(0.0, 0.0, width, bh)));
        sig.push(format!("{width:.0}"));
        root.addSublayer(&g);
        body.rows.insert("bench".into(), (g, sig.join("\u{1}")));
        y += bh;
    }
    y
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::jobj;

    fn part(mates: serde_json::Value) -> Crew {
        Crew::parse(&jobj! {"type": "crew", "mates": mates}).unwrap()
    }

    /// Bug note 2026-11-17T17-25-02: who is working on what. Whoever waits on the user or failed first, then whoever works,
    /// each saying what it is on (the first sentence of its latest words, else its role); the idle rest on the bench,
    /// one disc each, and a click brings one up as a row. Only rows with a result open.
    pub fn crew_rows_say_what_each_is_on_and_the_idle_rest_on_the_bench() {
        let crew = part(serde_json::json!([
            {"name": "Heimdall app", "role": "The app itself", "state": "working", "last": "**Build 27** is on the phone. Two bugs fixed."},
            {"name": "Library", "role": "The library", "state": "idle", "last": "Filed three entries."},
            {"name": "3D spaces", "role": "Rooms", "state": "paused"},
            {"name": "MediaDesk", "role": "Notes", "state": "waiting", "next": 1_800_000_000}]));
        let root = layer();
        let mut body = Body::empty();
        let cal = Cal::fixed("Europe/Warsaw", "en_GB");
        let h = build(&crew, 1_799_990_000.0, &cal, &root, 0.0, 328.0, 2.0, &HashSet::new(), &mut body);
        assert!(h > 100.0, "graphic, two rows and the bench: {h}");
        let y = |k: &str| body.rows[k].0.frame().origin.y;
        assert!(y("row:crew:mediadesk") < y("row:crew:heimdall app") && y("row:crew:heimdall app") < y("bench"));
        assert!(!body.rows.contains_key("row:crew:library"), "idle rests on the bench");
        assert_eq!(body.rows["row:crew:heimdall app"].1.split('\u{1}').nth(1), Some("Build 27 is on the phone"));
        assert_eq!(body.rows["row:crew:mediadesk"].1.split('\u{1}').nth(1), Some("Notes"), "nothing said yet: its role");
        assert!(body.rows["bench"].1.starts_with("Library:idle:") && body.rows["bench"].1.contains("3D spaces:paused:"));
        let opens: Vec<&str> = body.regions.iter().filter_map(|r| match &r.control { Control::Disclose { key } => Some(key.as_str()), _ => None }).collect();
        assert_eq!(opens, ["crew:heimdall app", "crew:library", "crew:3d spaces"], "the working row with a result, and each bench chip");
        assert!(body.rows["graphic"].1.contains("[1, 1, 0, 2]"));
        // A bench disc clicked: its row comes up with its role and last result, and the bench keeps the rest.
        let mut body = Body::empty();
        build(&crew, 1_799_990_000.0, &cal, &root, 0.0, 328.0, 2.0, &["crew:library".to_owned()].into(), &mut body);
        assert!(body.rows["row:crew:library"].1.ends_with("Filed three entries."));
        assert!(!body.rows["bench"].1.contains("Library"));
        let empty = part(serde_json::json!([]));
        let mut body = Body::empty();
        build(&empty, 0.0, &cal, &root, 0.0, 328.0, 2.0, &HashSet::new(), &mut body);
        assert!(body.rows.contains_key("empty"));
    }
}
