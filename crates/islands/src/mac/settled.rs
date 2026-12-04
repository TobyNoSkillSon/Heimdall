//! Settled, open: finished work with its proof (bug note 2026-11-17T17-25-02; the one system: `docs/one-system.md`).
//! Nothing settles without proof (a commit, a test run, a file, an install, the user's own quote); a finished piece without
//! one is claimed.
//!
//! - The mosaic: seven day columns, the last today. One tile per finished piece since the clean slate, filled green
//!   when proved, a hollow outline when only claimed, laid from the bottom up; the tiles shrink together so the
//!   busiest day fits (a real week holds about 300). An empty day keeps a dim baseline.
//! - Today's newest rows, as Today draws its own: the time, a green bar (dashed for a claim), the title, and under it
//!   the proof itself (the file's name, the commit, the test count, an install, the user's words in quotes) with its
//!   symbol. A click on the proof shows it whole under the row; a file proof also opens. Four rows, then
//!   "› N earlier today", which unfolds.
//!
//! No count with a caption, no chips: the mosaic is the measure. Nothing moves at rest.

use std::collections::HashSet;

use objc2::rc::Retained;
use objc2_quartz_core::CALayer;

use super::lists::keyed;
use super::look::*;
use super::marks::*;
use super::parts::{Body, Control, HitRegion};
use crate::model::due::Cal;
use crate::model::geometry::Rect;
use crate::model::onesys::{self, Proof, SettledItem};
use crate::model::runway::{self, DAYS};

/// The mosaic's height (labels under it) and the gap between columns.
const MOSAIC_H: f64 = 64.0;
const LABELS_H: f64 = 20.0;
const COL_GAP: f64 = 6.0;
/// The rows' grid: the time, the bar, where titles start.
const LEAD_W: f64 = 46.0;
const BAR_X: f64 = 50.0;
const BAR_W: f64 = 3.0;
const TEXT_X: f64 = 64.0;
/// Today's rows before "N earlier today".
const OPEN_CAP: usize = 4;
/// The open-items key that unfolds today's every row.
pub const ALL_KEY: &str = "settled:all";

/// The proof as a short line: a file's name, a commit's short hash, the user's words in quotes, else its label or value.
pub fn proof_line(p: &Proof) -> String {
    let base = |v: &str| std::path::Path::new(v).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_else(|| v.to_owned());
    let s = match p.kind.as_str() {
        "file" => p.label.clone().filter(|l| !l.is_empty()).unwrap_or_else(|| base(&p.value)),
        "commit" => {
            let v = p.value.trim();
            let short = if v.len() >= 7 && v.chars().all(|c| c.is_ascii_hexdigit()) { &v[..7] } else { v };
            match &p.label {
                Some(l) if !l.is_empty() && l != short => format!("{short} {l}"),
                _ => short.to_owned(),
            }
        }
        "quote" => format!("\u{201C}{}\u{201D}", p.value.trim()),
        _ => p.label.clone().filter(|l| !l.is_empty()).unwrap_or_else(|| p.value.trim().to_owned()),
    };
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The mosaic and its day names.
fn mosaic(cols: &[onesys::DayColumn], cal: &Cal, w: f64, scale: f64) -> (Retained<CALayer>, f64, String) {
    let g = layer();
    g.setAnchorPoint(pt(0.0, 0.0));
    let cw = (w - COL_GAP * (DAYS - 1) as f64) / DAYS as f64;
    let most = cols.iter().map(|c| c.proved + c.claimed).max().unwrap_or(0);
    let (s, gap, per) = runway::mosaic(cw, MOSAIC_H, most.max(1));
    // As tall as the busiest day's tiles (a quiet week leaves no empty band above them).
    let mh = runway::mosaic_height(s, gap, per, most);
    let grid_w = per as f64 * (s + gap) - gap;
    let mut sig = vec![format!("{s}/{per}")];
    for (d, c) in cols.iter().enumerate() {
        let x = d as f64 * (cw + COL_GAP);
        let today = d == cols.len() - 1;
        let n = c.proved + c.claimed;
        if n == 0 {
            g.addSublayer(&boxed(x, mh - 2.0, cw, 2.0, &white(0.12), 1.0));
        }
        // Proved first (the base), the claims on top; each row of tiles centred in the column.
        let x0 = x + (cw - grid_w) / 2.0;
        for k in 0..n {
            let (row, col) = (k / per, k % per);
            let tx = x0 + col as f64 * (s + gap);
            let ty = mh - (row as f64 + 1.0) * (s + gap) + gap;
            let r = (s * 0.28).max(0.6);
            if k < c.proved {
                let t = boxed(tx, ty, s, s, &proof_green(), r);
                t.setOpacity(if today { 0.95 } else { 0.62 });
                g.addSublayer(&t);
            } else {
                let lw = if s >= 4.0 { 1.0 } else { 0.75 };
                let t = boxed(tx, ty, s, s, &clear(), r);
                t.setBorderColor(Some(&cg(&white(if today { 0.6 } else { 0.4 }))));
                t.setBorderWidth(lw);
                g.addSublayer(&t);
            }
        }
        let name = if today { "Today".to_owned() } else { cal.weekday(c.start + 12.0 * 3600.0) };
        let f = system(11.0, if today { Weight::Semibold } else { Weight::Medium });
        let l = text1(&name, &f, &white(if today { 0.96 } else { 0.42 }), cw + COL_GAP, scale);
        l.setPosition(pt(x + (cw - l.bounds().size.width) / 2.0, mh + 16.0 - f.ascender()));
        g.addSublayer(&l);
        sig.push(format!("{name}{}/{}{}", c.proved, c.claimed, if c.before_slate { "b" } else { "" }));
    }
    g.setBounds(cgr(Rect::new(0.0, 0.0, w, mh + LABELS_H)));
    (g, mh + LABELS_H, sig.join(","))
}

/// Settled's whole body.
#[allow(clippy::too_many_arguments)]
pub fn build(raw: &crate::model::Json, now: f64, cal: &Cal, root: &CALayer, y0: f64, w: f64, scale: f64, open_items: &HashSet<String>, body: &mut Body) -> f64 {
    let slate = onesys::slate(raw);
    let items: Vec<SettledItem> = onesys::settled_items(raw, now).into_iter().filter(|i| slate.is_none_or(|s| i.at >= s)).collect();
    let count = onesys::settled_count(&items, slate, now, cal);
    let cols = onesys::day_columns(&items, slate, now, cal);
    let (chart, hh, csig) = mosaic(&cols, cal, w, scale);
    let top = y0 + 4.0;
    let head = keyed(top, w, 0.0);
    head.addSublayer(&chart);
    chart.setPosition(pt(0.0, 0.0));
    head.setBounds(cgr(Rect::new(0.0, 0.0, w, hh)));
    root.addSublayer(&head);
    body.rows.insert("graphic".into(), (head, format!("{}|{}|{}|{csig}|{w:.0}", count.proved, count.claimed, count.since_slate)));
    let mut y = top + hh + 10.0;

    // Today's rows, newest first.
    let today = cols[DAYS - 1].start;
    let mut day: Vec<&SettledItem> = items.iter().filter(|i| i.at >= today).collect();
    day.reverse();
    if day.is_empty() {
        return y - 10.0;
    }
    let all = open_items.contains(ALL_KEY);
    let shown = if all || day.len() <= OPEN_CAP + 1 { day.len() } else { OPEN_CAP };
    let tf = system(14.5, Weight::Medium);
    let pf = system(12.0, Weight::Regular);
    for it in day.iter().take(shown) {
        let (t, th) = pitched(&it.title, &tf, &*if it.proof.is_some() { ink() } else { white(0.6) }, w - TEXT_X, 2, 19.0, scale);
        let row = keyed(y, w, 0.0);
        let (hr, mi) = cal.hour_minute(it.at);
        let lead = text1(&format!("{hr:02}:{mi:02}"), &digits(12.5, Weight::Medium), &white(0.55), LEAD_W, scale);
        lead.setPosition(pt(0.0, 3.0 + (19.0 - lead.bounds().size.height) / 2.0));
        row.addSublayer(&lead);
        t.setPosition(pt(TEXT_X, 3.0));
        row.addSublayer(&t);
        let mut h = 3.0 + th;
        // The proof itself under the title: its symbol and its short line.
        let mut proof_rect = None;
        if let Some(p) = &it.proof {
            let line = proof_line(p);
            let s = symbol_layer(Proof::symbol(&p.kind), 10.5, &[white(0.5)], Weight::Medium, scale);
            s.setPosition(pt(TEXT_X + 6.0, h + 10.0));
            row.addSublayer(&s);
            let pc = if p.kind == "quote" { white(0.62) } else { white(0.5) };
            let l = text1(&line, &pf, &pc, w - TEXT_X - 18.0, scale);
            l.setPosition(pt(TEXT_X + 17.0, h + 10.0 - l.bounds().size.height / 2.0));
            row.addSublayer(&l);
            proof_rect = Some(Rect::new(TEXT_X, y + h, 17.0 + l.bounds().size.width + 6.0, 20.0));
            h += 20.0;
        }
        let bar_h = h - 6.0;
        if it.proof.is_some() {
            let b = boxed(BAR_X, 5.0, BAR_W, bar_h, &proof_green(), BAR_W / 2.0);
            b.setOpacity(0.9);
            row.addSublayer(&b);
        } else {
            row.addSublayer(&dashed_box(BAR_X, 5.0, BAR_W, bar_h, BAR_W / 2.0, &white(0.5), 1.0, (2.0, 1.5)));
        }
        let pkey = format!("proof:{}", it.key);
        let open = open_items.contains(&pkey);
        let mut total = h + 7.0;
        if let (true, Some(p)) = (open, &it.proof) {
            let label = p.label.clone().unwrap_or_else(|| super::parts::capitalized(&p.kind));
            let lb = text1(&label, &system(12.0, Weight::Semibold), &ink(), w - TEXT_X - 24.0, scale);
            let vl = text_block(&p.value, &system(12.0, Weight::Regular), &ink2(), w - TEXT_X - 24.0, scale);
            let lbh = lb.bounds().size.height;
            let bh = lbh + 2.0 + vl.bounds().size.height + 16.0;
            let by = h + 4.0;
            row.addSublayer(&boxed(TEXT_X, by, w - TEXT_X, bh, &white(0.08), 10.0));
            lb.setPosition(pt(TEXT_X + 12.0, by + 8.0));
            row.addSublayer(&lb);
            vl.setPosition(pt(TEXT_X + 12.0, by + 10.0 + lbh));
            row.addSublayer(&vl);
            total = by + bh + 8.0;
        }
        row.setBounds(cgr(Rect::new(0.0, 0.0, w, total)));
        root.addSublayer(&row);
        if let (Some(p), Some(r)) = (&it.proof, proof_rect) {
            let file = (p.kind == "file" && !p.value.is_empty()).then(|| p.value.clone());
            body.regions.push(HitRegion { rect: r, control: Control::Proof { key: it.key.clone(), open: file } });
        }
        let sig = [it.title.clone(), format!("{hr:02}:{mi:02}"), format!("{:?}", it.proof), open.to_string(), format!("{w:.0}")].join("\u{1}");
        body.rows.insert(format!("row:{}", it.key), (row, sig));
        y += total;
    }
    if day.len() > OPEN_CAP + 1 {
        let row = keyed(y, w, 0.0);
        let ch = symbol_layer(if all { "chevron.up" } else { "chevron.right" }, 9.0, &[white(0.5)], Weight::Semibold, scale);
        ch.setPosition(pt(TEXT_X + 4.5, 12.0));
        row.addSublayer(&ch);
        let label = if all { String::new() } else { format!("{} earlier today", day.len() - OPEN_CAP) };
        let t = text1(&label, &system(13.0, Weight::Medium), &white(0.55), w - TEXT_X, scale);
        t.setPosition(pt(TEXT_X + 15.0, 12.0 - t.bounds().size.height / 2.0));
        row.addSublayer(&t);
        row.setBounds(cgr(Rect::new(0.0, 0.0, w, 24.0)));
        root.addSublayer(&row);
        body.rows.insert("settled:more".into(), (row, format!("{label}\u{1}{all}")));
        body.regions.push(HitRegion { rect: Rect::new(TEXT_X - 4.0, y, w - TEXT_X + 4.0, 24.0), control: Control::Disclose { key: ALL_KEY.into() } });
        y += 24.0;
    }
    y
}

/// What Settled shows by the clock (its days move on at midnight; the slate turns a week old).
pub fn label_sig(raw: &crate::model::Json, now: f64, cal: &Cal) -> String {
    let c = onesys::settled_count(&onesys::settled_items(raw, now), onesys::slate(raw), now, cal);
    format!("{:.0}|{}", cal.start_of_day(now), c.since_slate)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::jobj;

    /// Bug note 2026-11-17T17-25-02: finished work with its proof. One tile per piece in the mosaic, today's newest
    /// four rows with the proof itself under each title, then "N earlier today"; a claim is drawn, never counted as
    /// proved.
    /// Run by `mac::tests::appkit_renders`, in one process with the other AppKit renders (TST-11).
    pub(crate) fn today_shows_four_rows_with_their_proof_then_earlier() {
        let cal = Cal::current();
        let now = crate::model::time::now();
        let day0 = cal.start_of_day(now);
        let at = |k: f64| day0 + (now - day0) * k;
        let mut items = vec![];
        for k in 0..7 {
            items.push(serde_json::json!({"id": format!("p{k}"), "title": format!("Proved {k}"), "at": at(0.1 + k as f64 * 0.1), "proof": {"kind": "file", "value": "/tmp/x.html"}}));
        }
        items.push(serde_json::json!({"id": "c", "title": "Claimed", "at": at(0.95)}));
        let raw = jobj! {"slate": day0 - 3600.0, "items": items};
        let mut body = Body::empty();
        build(&raw, now, &cal, &layer(), 0.0, 328.0, 2.0, &HashSet::new(), &mut body);
        assert!(body.rows["graphic"].1.starts_with("7|1|true|"), "{}", body.rows["graphic"].1);
        assert!(body.rows["graphic"].1.contains("Today7/1"), "{}", body.rows["graphic"].1);
        assert_eq!(body.rows.keys().filter(|k| k.starts_with("row:")).count(), OPEN_CAP);
        assert!(body.rows.contains_key("row:c"), "the newest first, a claim among them");
        assert!(body.rows["settled:more"].1.starts_with("4 earlier today"));
        assert!(body.regions.iter().any(|r| matches!(&r.control, Control::Proof { key, open: Some(f) } if key == "p6" && f == "/tmp/x.html")));
        let mut body = Body::empty();
        build(&raw, now, &cal, &layer(), 0.0, 328.0, 2.0, &[ALL_KEY.to_owned()].into(), &mut body);
        assert_eq!(body.rows.keys().filter(|k| k.starts_with("row:")).count(), 8);
        // Nothing yet: the mosaic alone.
        let mut body = Body::empty();
        build(&jobj! {"slate": day0, "items": []}, now, &cal, &layer(), 0.0, 328.0, 2.0, &HashSet::new(), &mut body);
        assert_eq!(body.rows.keys().collect::<Vec<_>>(), ["graphic"]);
        assert!(body.rows["graphic"].1.starts_with("0|0|true|"));
    }

    #[test]
    fn the_proof_line_is_the_proof_itself() {
        let p = |kind: &str, value: &str, label: Option<&str>| Proof { kind: kind.into(), value: value.into(), label: label.map(str::to_owned) };
        assert_eq!(proof_line(&p("file", "/Users/x/Research/2026-11-14-llm/index.html", None)), "index.html");
        assert_eq!(proof_line(&p("file", "/a/b.html", Some("report.html"))), "report.html");
        assert_eq!(proof_line(&p("commit", "e0ce0267aa11bb", None)), "e0ce026");
        assert_eq!(proof_line(&p("commit", "e0ce0267aa11bb", Some("islands: week"))), "e0ce026 islands: week");
        assert_eq!(proof_line(&p("quote", " all of the tasks\n go through you ", Some("User, Sat 17:13"))), "\u{201C}all of the tasks go through you\u{201D}");
        assert_eq!(proof_line(&p("test", "312/312", None)), "312/312");
        assert_eq!(proof_line(&p("install", "/Applications/Arsenal.app", Some("Arsenal 1.0.4"))), "Arsenal 1.0.4");
    }
}
