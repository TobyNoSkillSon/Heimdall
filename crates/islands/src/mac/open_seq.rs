//! Lab: an island opening (and closing) drawn frame by frame, in real time, with the rest of the dock around it
//! (bug 23 Nov 22:21: an opened job island lost its header and white bars showed under the islands).
//!   FLOATING_ISLANDS_DIR=<lab dir> FLOATING_ISLANDS_RENDER_EXISTING=1 FLOATING_ISLANDS_RENDER_SEQ=<id> FloatingIslands --render <out>
//! FLOATING_ISLANDS_RENDER_SEQ_EVENTS="update@0.12,neighbour@0.2,close@1.4,open@2.2" adds a data update of the
//! island, a neighbour that changes size, a close and an open again at those seconds after the first open. Frames
//! every 16 ms go to `<out>/seq/frame-NNNN.png` (cropped to the right-hand column) with one probe line each in
//! `<out>/seq/probe.txt`: the header's opacity, title and subtitle as drawn, so a test reads what the eye sees.

use std::cell::RefCell;
use std::rc::Rc;

use objc2_core_foundation::{CGPoint, CGRect, CGSize};

use super::app::app;
use super::render::{screen, Render};
use super::sys;
use crate::model::geometry::Rect;
use crate::model::{Island, IslandFile};

const STEP: f64 = 0.016;

fn set_open(id: &str, open: bool) {
    let Some(c) = app().ctl(id) else { return };
    if let Some(o) = IslandFile::patch(id, |o| {
        o.insert("expanded".into(), serde_json::Value::Bool(open));
    }) {
        c.update(Island::new(id, o));
    }
}

/// The island's data changes under it (what the binding writes every few seconds while a job runs).
fn data_update(id: &str) {
    let Some(c) = app().ctl(id) else { return };
    if let Some(o) = IslandFile::patch(id, |o| {
        let now = crate::model::time::now();
        o.insert("updated".into(), serde_json::Value::from(now));
        if let Some(parts) = o.get_mut("parts").and_then(|p| p.as_array_mut()) {
            for p in parts.iter_mut() {
                if p.get("type").and_then(|t| t.as_str()) == Some("band") {
                    if let Some(segs) = p.get_mut("segments").and_then(|s| s.as_array_mut()) {
                        if let Some(last) = segs.last_mut() {
                            let s = last.get("secs").and_then(|v| v.as_f64()).unwrap_or(0.0) + 7.0;
                            last["secs"] = serde_json::Value::from(s);
                        }
                    }
                }
            }
        }
    }) {
        c.update(Island::new(id, o));
    }
}

/// Another island in the column changes size: its title grows.
fn neighbour(id: &str) {
    let Some(other) = app().all().into_iter().find(|c| c.id != id && c.island().side() == Some("right".into()) && !c.expanded()) else { return };
    let oid = other.id.clone();
    if let Some(o) = IslandFile::patch(&oid, |o| {
        let t = o.get("title").and_then(|v| v.as_str()).unwrap_or("").to_owned();
        o.insert("title".into(), serde_json::Value::from(format!("{t} and more")));
    }) {
        other.update(Island::new(&oid, o));
    }
}

pub fn run(r: Rc<Render>, id: String) {
    let _ = std::fs::create_dir_all(r.out.join("seq"));
    let probe: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(vec![]));
    let events: Vec<(String, f64)> = std::env::var("FLOATING_ISLANDS_RENDER_SEQ_EVENTS")
        .unwrap_or_default()
        .split(',')
        .filter_map(|e| e.split_once('@').and_then(|(k, t)| t.parse().ok().map(|t| (k.trim().to_owned(), t))))
        .collect();
    let end = events.iter().map(|e| e.1).fold(0.0, f64::max) + 1.4;
    let r2 = r.clone();
    sys::after(2.0, move || {
        let col = column();
        r2.shot("seq-before", None, Some(col));
        set_open(&id, true);
        for (k, t) in events {
            let id = id.clone();
            sys::after(t, move || match k.as_str() {
                "update" => data_update(&id),
                "neighbour" => neighbour(&id),
                "close" => set_open(&id, false),
                "open" => set_open(&id, true),
                // The pointer comes over the provider mark, leaves it, and clicks it (code, not events).
                "hover" => { if let Some(c) = app().ctl(&id) { c.set_logo_hover(true) } }
                "unhover" => { if let Some(c) = app().ctl(&id) { c.pointer_exited() } }
                "click" => { if let Some(c) = app().ctl(&id) { println!("render: logo click opened {:?}", c.lab_click_logo()) } }
                _ => {}
            });
        }
        let t0 = sys::media_time();
        let n = (end / STEP).ceil() as usize;
        for k in 0..=n {
            let (r3, id, probe) = (r2.clone(), id.clone(), probe.clone());
            sys::after(k as f64 * STEP, move || {
                // What the app set since the last frame is committed first, as the run loop would before the screen
                // draws (offscreen, a frame could otherwise show a stale tree).
                objc2_quartz_core::CATransaction::flush();
                let t = sys::media_time() - t0;
                if let Some(img) = r3.image(screen()) {
                    let s = screen();
                    if let Some(part) = img.crop(CGRect::new(
                        CGPoint::new((col.min_x() - s.min_x()) * 2.0, (s.max_y() - col.max_y()) * 2.0),
                        CGSize::new(col.w * 2.0, col.h * 2.0),
                    )) {
                        r3.write(&part, &format!("seq/frame-{:04}", (t * 1000.0).round() as i64));
                    }
                }
                let shapes: Vec<String> = app()
                    .all()
                    .iter()
                    .filter(|c| app().on_screen(&c.id))
                    .map(|c| {
                        let v = c.visible_shape_rect();
                        format!("{}:{:.0},{:.0},{:.0},{:.0}", c.id, v.x - col.x, col.max_y() - v.max_y(), v.w, v.h)
                    })
                    .collect();
                let line = app().ctl(&id).map(|c| c.lab_probe()).unwrap_or_default();
                probe.borrow_mut().push(format!("{:.3} {line} shapes={}", t, shapes.join(";")));
                if k == n {
                    let _ = std::fs::write(r3.out.join("seq/probe.txt"), probe.borrow().join("\n"));
                    r3.shot("seq-after", None, Some(col));
                }
            });
        }
    });
}

/// The right-hand column of the main screen (where job islands dock).
fn column() -> Rect {
    let s = screen();
    Rect::new(s.max_x() - 460.0, s.min_y(), 460.0, s.h)
}
