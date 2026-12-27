//! Offscreen, silent verification harness for the Mac task island Stop button (bug note 2026-12-15T14-52-46).
//!
//! Runs completely offscreen (`NSApplicationActivationPolicy::Prohibited`, no window ordered on screen, no live input,
//! no real task cancellation). Drives real AppKit `NSEvent` mouse and keyboard events through the island panel's own
//! event path, captures first and consecutive frames at 2×, asserts pixel-level visual changes and response payloads,
//! and writes both individual PNGs and labeled contact sheets.
//!   FLOATING_ISLANDS_DIR=<lab dir> FloatingIslands --render-job-stop <out dir>
//! Set FLOATING_ISLANDS_REDUCE_MOTION=1 to verify reduced-motion behavior.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use objc2::msg_send;
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_quartz_core::CATransaction;
use serde_json::Value;

use super::app::app;
use super::draw::{self, Bitmap};
use super::island::{reduce_motion, Ctl};
use super::look::*;
use super::render::{clear_folder, put, Render};
use super::selftest::Checks;
use super::sys;
use crate::jobj;
use crate::model::geometry::Rect;
use crate::model::job_control::ControlKind;
use crate::model::{Island, IslandFile, Json, Paths};

const SCALE: f64 = 2.0;

fn send_mouse(c: &Ctl, ty: NSEventType, p: CGPoint) {
    let e = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        ty,
        p,
        NSEventModifierFlags::empty(),
        sys::uptime(),
        c.panel.windowNumber(),
        None,
        0,
        1,
        if ty == NSEventType::LeftMouseUp { 0.0 } else { 1.0 },
    );
    // Straight into the island view's own handlers (an offscreen panel drops events sent through the window).
    if let Some(e) = e {
        match ty {
            NSEventType::LeftMouseDown => c.view.mouseDown(&e),
            NSEventType::LeftMouseDragged => c.view.mouseDragged(&e),
            NSEventType::LeftMouseUp => c.view.mouseUp(&e),
            _ => c.view.mouseMoved(&e),
        }
    }
}

fn send_key(c: &Ctl, key_code: u16, chars: &str, mods: NSEventModifierFlags) {
    let e = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown,
        CGPoint::new(0.0, 0.0),
        mods,
        sys::uptime(),
        c.panel.windowNumber(),
        None,
        &ns(chars),
        &ns(chars),
        false,
        key_code,
    );
    if let Some(e) = e {
        c.view.keyDown(&e);
    }
}

fn read_responses() -> Vec<Json> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(Paths::responses()) {
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            if let Some(o) = IslandFile::read(&e.path()) {
                out.push(o);
            }
        }
    }
    out
}

fn clear_responses() {
    if let Ok(rd) = std::fs::read_dir(Paths::responses()) {
        for e in rd.flatten() {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

fn job_json(stage: &str, extra: Json) -> Json {
    let mut o = jobj! {
        "title": "History review",
        "state": "running",
        "stage": stage,
        "provider": "claudeAgent",
        "model": "claude-haiku-5-5",
        "jobThread": "mcp:fixture-stop-1",
        "expanded": true,
        "parts": [{
            "type": "band",
            "code": true,
            "working": true,
            "state": "running",
            "segments": [
                {"title": "Reading", "secs": 18},
                {"title": stage, "secs": 9}
            ]
        }]
    };
    o.extend(extra);
    o
}

fn image_rgba(img: &draw::Image) -> Vec<u8> {
    let (w, h) = (img.width(), img.height());
    let Some(b) = Bitmap::new(w, h) else { return vec![] };
    b.draw(img, CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w as f64, h as f64)));
    b.pixels().map(|(px, _)| px.to_vec()).unwrap_or_default()
}

/// Number of pixels whose RGB channels differ by at least `tol`.
fn diff_pixels(a: &draw::Image, b: &draw::Image, tol: u8) -> usize {
    if a.width() != b.width() || a.height() != b.height() {
        return a.width() * a.height();
    }
    let pa = image_rgba(a);
    let pb = image_rgba(b);
    pa.chunks_exact(4)
        .zip(pb.chunks_exact(4))
        .filter(|(x, y)| {
            x[0].abs_diff(y[0]) >= tol || x[1].abs_diff(y[1]) >= tol || x[2].abs_diff(y[2]) >= tol
        })
        .count()
}

fn write_labeled_sheet(r: &Render, name: &str, frames: &[(String, draw::Image)], cols: usize) {
    if frames.is_empty() {
        return;
    }
    let cw = frames.iter().map(|(_, i)| i.width()).max().unwrap_or(1) as f64;
    let ch = frames.iter().map(|(_, i)| i.height()).max().unwrap_or(1) as f64;
    let rows = frames.len().div_ceil(cols);
    let gap = 16.0 * SCALE;
    let label = 26.0 * SCALE;
    let w = (gap + cols as f64 * (cw + gap)).ceil() as usize;
    let h = (gap + rows as f64 * (ch + label + gap)).ceil() as usize;
    let Some(b) = Bitmap::new(w, h) else { return };
    b.fill(CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w as f64, h as f64)), &rgb(0x13151A, 1.0).CGColor());
    b.with_appkit(false, || {
        for (k, (title, img)) in frames.iter().enumerate() {
            let (col, row) = (k % cols, k / cols);
            let x = gap + col as f64 * (cw + gap);
            let y_top = h as f64 - gap - row as f64 * (ch + label + gap);
            let iw = img.width() as f64;
            let ih = img.height() as f64;
            b.draw(img, CGRect::new(CGPoint::new(x, y_top - label - ih), CGSize::new(iw, ih)));
            let s = ns(title);
            let a = attrs(&digits(11.5 * SCALE, Weight::Medium), &white(0.85), None, false);
            let p = CGPoint::new(x + 2.0 * SCALE, y_top - label + 5.0 * SCALE);
            let _: () = unsafe { msg_send![&*s, drawAtPoint: p, withAttributes: &*a] };
        }
    });
    if let Some(img) = b.image() {
        r.write(&img, name);
    }
}

fn capture(r: &Render, id: &str, crop: Rect, name: &str, out: &Rc<RefCell<Vec<(String, draw::Image)>>>, label: &str) -> draw::Image {
    CATransaction::flush();
    let img = r.image(crop).expect("render image");
    r.write(&img, name);
    out.borrow_mut().push((label.to_owned(), img.clone()));
    if let Some(c) = app().ctl(id) {
        println!("frame {name}: {}", c.job_control_debug());
    }
    img
}

/// Padding (points) around the card for the whole-card frames of the Stop transition.
const WHOLE_PAD: f64 = 24.0;

/// One whole-card sample of the Stop transition: seconds after the Stop click, the card's shape as shown (presentation)
/// and as laid out (target).
struct Grow {
    name: String,
    t: f64,
    shown: Rect,
    target: Rect,
}

/// A whole-card frame of the Stop transition, beside the scenario's fixed-crop frames (those keep the first crop,
/// which the card outgrows once the 05 rewrite adds a row: 06–08 were cut off). The crop is chosen at the first call
/// (frame 05, after the rewrite) around the card's window, its shape as shown and its laid-out shape, padded; later
/// frames keep it, so they compare, and widen it only if the card reaches past it (never narrowed or clipped to the
/// card, so a clipped footer stays in view as clipped). Logs shown vs target and the time since the click.
#[allow(clippy::too_many_arguments)]
fn capture_whole(
    r: &Render,
    id: &str,
    crop0: &Rc<Cell<Option<Rect>>>,
    t_click: f64,
    name: &str,
    label: &str,
    out: &Rc<RefCell<Vec<(String, draw::Image)>>>,
    log: &Rc<RefCell<Vec<Grow>>>,
) {
    let Some(ctl) = app().ctl(id) else {
        println!("frame {name}: missing controller");
        return;
    };
    CATransaction::flush();
    let t = sys::uptime() - t_click;
    let (shown, target) = (ctl.visible_shape_rect(), ctl.shape_rect());
    let card = r.around(&[id], WHOLE_PAD).union(&shown.inset(-WHOLE_PAD, -WHOLE_PAD)).union(&target.inset(-WHOLE_PAD, -WHOLE_PAD)).integral();
    let crop = match crop0.get() {
        Some(c) if c.contains_rect(&card) => c,
        Some(c) => {
            println!("frame {name}: card reaches past the 05 crop {c:?}; widened to hold {card:?}");
            c.union(&card).integral()
        }
        None => {
            crop0.set(Some(card));
            card
        }
    };
    let Some(img) = r.image(crop) else {
        println!("frame {name}: no image");
        return;
    };
    r.write(&img, name);
    println!(
        "frame {name}: t={:.0}ms shown h={:.1} y={:.1} target h={:.1} y={:.1} crop={crop:?} {}",
        t * 1000.0, shown.h, shown.y, target.h, target.y, ctl.job_control_debug()
    );
    out.borrow_mut().push((format!("{label} +{:.0}ms", t * 1000.0), img));
    log.borrow_mut().push(Grow { name: name.to_owned(), t, shown, target });
}

pub fn run(out: &str) {
    let r = Render::new(out);
    let _ = std::fs::create_dir_all(&r.out);
    clear_folder();

    let id = "task-stop-fixture";
    put(id, job_json("Reading", Default::default()));

    let checks = Checks::new();
    let rm = reduce_motion();
    let success_frames: Rc<RefCell<Vec<(String, draw::Image)>>> = Rc::new(RefCell::new(vec![]));
    let error_frames: Rc<RefCell<Vec<(String, draw::Image)>>> = Rc::new(RefCell::new(vec![]));
    let kbd_frames: Rc<RefCell<Vec<(String, draw::Image)>>> = Rc::new(RefCell::new(vec![]));

    let at = |t: f64, f: Box<dyn FnOnce()>| sys::after(t, f);
    // Each scenario starts when the one before has finished (fixed start times overlapped when timers ran late).
    let queue: Rc<RefCell<std::collections::VecDeque<Box<dyn FnOnce()>>>> = Rc::new(RefCell::new(Default::default()));
    let chain = |q: &Rc<RefCell<std::collections::VecDeque<Box<dyn FnOnce()>>>>| {
        let next = q.borrow_mut().pop_front();
        if let Some(f) = next {
            sys::after(0.15, f);
        }
    };
    let q1 = queue.clone();

    // Scenario 1: Single-click press -> immediate Frame 1 Stopping -> consecutive frames + unrelated rewrite ->
    // repeated click dedup -> delayed confirmed Stopped -> post-stop click dedup.
    let (r1, c1, sf1) = (r.clone(), checks.clone(), success_frames.clone());
    at(0.55, Box::new(move || {
        let Some(ctl) = app().ctl(id) else {
            c1.check("fixture island mounted", false, "missing controller");
            return;
        };
        let crop = r1.around(&[id], 16.0);
        let Some(stop_pt) = ctl.job_control_window_point(ControlKind::Stop) else {
            c1.check("stop button positioned", false, "missing stop point");
            return;
        };
        clear_responses();

        let img_ready = capture(&r1, id, crop, "01-ready", &sf1, "1. Ready");

        // Hover over Stop
        send_mouse(&ctl, NSEventType::MouseMoved, stop_pt);
        let img_hover = capture(&r1, id, crop, "02-hover", &sf1, "2. Hover");
        let d_hover = diff_pixels(&img_ready, &img_hover, 6);
        c1.check("hover produces visible change", d_hover >= 12, format!("diff_px={d_hover}"));

        // Press down on Stop (must show immediate native press response BEFORE mouseUp!)
        send_mouse(&ctl, NSEventType::LeftMouseDown, stop_pt);
        let img_press = capture(&r1, id, crop, "03-press", &sf1, "3. Press down");
        let d_press = diff_pixels(&img_ready, &img_press, 8);
        let d_press_hover = diff_pixels(&img_hover, &img_press, 8);
        c1.check("mouse-down gives immediate visible press response", d_press >= 20 && d_press_hover >= 12, format!("vs_ready={d_press} vs_hover={d_press_hover}"));
        c1.check("no premature response sent on mouse-down", read_responses().is_empty(), format!("count={}", read_responses().len()));

        // Drag out and release outside -> must cancel cleanly with zero responses!
        let outside = CGPoint::new(stop_pt.x - 140.0, stop_pt.y);
        send_mouse(&ctl, NSEventType::LeftMouseDragged, outside);
        send_mouse(&ctl, NSEventType::LeftMouseUp, outside);
        c1.check("drag-out cancels without sending stop", read_responses().is_empty(), format!("count={}", read_responses().len()));

        // Now real single click: mouse-down -> mouse-up inside Stop!
        send_mouse(&ctl, NSEventType::LeftMouseDown, stop_pt);
        send_mouse(&ctl, NSEventType::LeftMouseUp, stop_pt);
        let t_click = sys::uptime();
        let img_f1 = capture(&r1, id, crop, "04-stopping-f1", &sf1, "4. Stopping (frame 1)");
        // Whole-card frames of the growth after the 05 rewrite (sheet-stop-growth-whole), their shown/target log, the
        // card's height before the rewrite and the crop chosen at 05.
        let wf: Rc<RefCell<Vec<(String, draw::Image)>>> = Rc::default();
        let grow: Rc<RefCell<Vec<Grow>>> = Rc::default();
        let pre_h: Rc<Cell<f64>> = Rc::default();
        let crop0: Rc<Cell<Option<Rect>>> = Rc::default();
        let d_f1 = diff_pixels(&img_ready, &img_f1, 8);
        let resps = read_responses();
        let req1 = resps.first().and_then(|o| o.get("request")).and_then(Value::as_str).unwrap_or("").to_owned();
        c1.check("single click sends exactly one jobControl stop", resps.len() == 1 && resps[0]["kind"] == "jobControl" && resps[0]["action"] == "stop" && !req1.is_empty(), format!("resps={resps:?}"));
        let dbg_f1 = ctl.job_control_debug();
        c1.check("frame 1 enters Stopping truthfully", dbg_f1.contains("model=Stopping") && dbg_f1.contains("ring_op=1.00") && d_f1 >= 40, format!("{dbg_f1} diff_px={d_f1}"));
        if rm {
            c1.check("reduced motion disables spinner rotation on frame 1", dbg_f1.contains("spin=false") && dbg_f1.contains("stop_scale=1.00"), dbg_f1.clone());
        } else {
            c1.check("normal motion spins stopping arc on frame 1", dbg_f1.contains("spin=true"), dbg_f1.clone());
        }

        // Consecutive frames while backend is still delayed + unrelated stage rewrite lands.
        let (r2, c2, sf2, req1_a) = (r1.clone(), c1.clone(), sf1.clone(), req1.clone());
        let (w2, g2, p2, k2) = (wf.clone(), grow.clone(), pre_h.clone(), crop0.clone());
        at(0.14, Box::new(move || {
            let ctl = app().ctl(id).unwrap();
            p2.set(ctl.visible_shape_rect().h);
            // Simulate unrelated background sync rewriting stage while Stop is in flight.
            ctl.update(Island::new(id, job_json("Testing", Default::default())));
            let img_f2 = capture(&r2, id, crop, "05-stopping-f2", &sf2, "5. Stopping (+140ms)");
            // The rewrite adds a step row: the card grows from here with its spring, so this frame shows the shape at
            // its old height (the footer still under its edge). Frames after it keep this scenario's first crop, which
            // the grown card outgrows: the settled check below looks at the whole card.
            println!("frame 05-stopping-f2: shown h={:.1} target h={:.1}", ctl.visible_shape_rect().h, ctl.shape_rect().h);
            let dbg_f2 = ctl.job_control_debug();
            c2.check("unrelated rewrite keeps truthful Stopping state", dbg_f2.contains("model=Stopping"), dbg_f2);
            let _ = img_f2;
            // Last in this callback, so the scenario's own frames and checks keep their timing.
            capture_whole(&r2, id, &k2, t_click, "05w-stopping-f2-whole", "5. Row added, whole", &w2, &g2);
        }));
        // Growth samples between 05 and 06, whole card only (no fixed-crop frame, no check of their own).
        for (dt, name, label) in [(0.19, "05x-growth-whole", "5x. Growing"), (0.235, "05y-growth-whole", "5y. Growing")] {
            let (rg, wg, gg, kg) = (r1.clone(), wf.clone(), grow.clone(), crop0.clone());
            at(dt, Box::new(move || capture_whole(&rg, id, &kg, t_click, name, label, &wg, &gg)));
        }

        let (r3, c3, sf3) = (r1.clone(), c1.clone(), sf1.clone());
        let (w3, g3, k3) = (wf.clone(), grow.clone(), crop0.clone());
        at(0.28, Box::new(move || {
            let ctl = app().ctl(id).unwrap();
            let _ = capture(&r3, id, crop, "06-stopping-f3", &sf3, "6. Stopping (+280ms)");
            // Repeated click while Stopping -> must NOT send a second stop response!
            let stop_pt = ctl.job_control_window_point(ControlKind::Stop).unwrap();
            send_mouse(&ctl, NSEventType::LeftMouseDown, stop_pt);
            send_mouse(&ctl, NSEventType::LeftMouseUp, stop_pt);
            let _ = capture(&r3, id, crop, "07-repeat-click", &sf3, "7. Repeat click (dedup)");
            c3.check("repeated click while Stopping sends no duplicate", read_responses().len() == 1, format!("count={}", read_responses().len()));
            // One whole frame for 06–07 (taken within ms of each other), after both so the repeat click keeps its time.
            capture_whole(&r3, id, &k3, t_click, "06-07w-stopping-whole", "6–7. Stopping, whole", &w3, &g3);
        }));
        {
            let (rg, wg, gg, kg) = (r1.clone(), wf.clone(), grow.clone(), crop0.clone());
            at(0.36, Box::new(move || capture_whole(&rg, id, &kg, t_click, "07x-growth-whole", "7x. Growing", &wg, &gg)));
        }

        // Delayed backend confirmation arrives!
        let (r4, c4, sf4, img_f1_ref) = (r1.clone(), c1.clone(), sf1.clone(), img_f1.clone());
        let (w4, g4, p4, k4) = (wf.clone(), grow.clone(), pre_h.clone(), crop0.clone());
        at(0.45, Box::new(move || {
            let ctl = app().ctl(id).unwrap();
            let confirmed = job_json("Stopped", jobj! {
                "state": "waiting",
                "jobHold": "stop",
                "jobControl": {"action": "stop", "request": req1_a, "status": "confirmed"},
                "parts": [{
                    "type": "band",
                    "code": true,
                    "working": false,
                    "state": "waiting",
                    "segments": [
                        {"title": "Reading", "secs": 18},
                        {"title": "Stopped", "secs": 0}
                    ]
                }]
            });
            ctl.update(Island::new(id, confirmed));
            let img_stopped = capture(&r4, id, crop, "08-stopped", &sf4, "8. Confirmed Stopped");
            let dbg = ctl.job_control_debug();
            let d_vs_f1 = diff_pixels(&img_f1_ref, &img_stopped, 8);
            c4.check("delayed confirmation transitions to Stopped visually", dbg.contains("model=Stopped") && dbg.contains("ring_op=0.00") && d_vs_f1 >= 30, format!("{dbg} diff_px={d_vs_f1}"));

            // Clicking Stop once confirmed Stopped sends no duplicate!
            let stop_pt = ctl.job_control_window_point(ControlKind::Stop).unwrap();
            send_mouse(&ctl, NSEventType::LeftMouseDown, stop_pt);
            send_mouse(&ctl, NSEventType::LeftMouseUp, stop_pt);
            c4.check("clicking Stop when already Stopped sends no duplicate", read_responses().len() == 1, format!("count={}", read_responses().len()));

            // Mac crew, 15 Dec (Reduce Motion +140 ms): the footer looked clipped. Once the growth settles the shape
            // shown is the shape laid out, and a crop taken now holds the whole card with its footer.
            let (r5, c5, sf5, q5) = (r4.clone(), c4.clone(), sf4.clone(), q1.clone());
            let (w5, g5) = (w4.clone(), g4.clone());
            at(1.0, Box::new(move || {
                let ctl = app().ctl(id).unwrap();
                let (shown, target) = (ctl.visible_shape_rect(), ctl.shape_rect());
                let settled = (shown.h - target.h).abs() < 0.5 && (shown.y - target.y).abs() < 0.5;
                c5.check("grown card settles whole (no clipped footer at rest)", settled, format!("shown={shown:?} target={target:?}"));
                let full = r5.around(&[id], 16.0);
                let img_08b = capture(&r5, id, full, "08b-stopped-settled", &sf5, "8b. Settled, whole card");
                write_labeled_sheet(&r5, "sheet-stop-success", &sf5.borrow(), 4);
                // The whole-card growth sheet: 05 (row added) through 08, then 08b as it rests.
                w5.borrow_mut().push(("8b. Settled, whole card".to_owned(), img_08b));
                write_labeled_sheet(&r5, "sheet-stop-growth-whole", &w5.borrow(), 4);
                let g = g5.borrow();
                let pre = p4.get();
                let at_target = |s: &Grow| (s.shown.h - s.target.h).abs() < 0.5 && (s.shown.y - s.target.y).abs() < 0.5;
                // The new layout is present once the laid-out height differs from the height before the rewrite.
                let new_layout = |s: &Grow| (s.target.h - pre).abs() >= 0.5;
                let old_height = |s: &Grow| (s.shown.h - pre).abs() < 0.5;
                // bottom_gap: the shown shape's bottom edge above the laid-out one (points, y up); > 0.5 means the bottom
                // of the laid-out card, where the footer sits, is outside the shape as shown. Shape geometry only: the
                // footer's own drawn position has no accessor in shared coordinates, so its pixels are inspected in the
                // whole-card frames.
                let gap = |s: &Grow| s.shown.min_y() - s.target.min_y();
                let samples = g.iter().map(|s| format!("{} t={:.0}ms shown_h={:.1} target_h={:.1} dy={:.1} bottom_gap={:.1}{}", s.name, s.t * 1000.0, s.shown.h, s.target.h, s.shown.y - s.target.y, gap(s), if new_layout(s) { "" } else { " old-layout" })).collect::<Vec<_>>().join("; ");
                println!("growth: before rewrite h={pre:.1}; {samples}");
                c5.check("whole-card transition samples taken 05 through 08", g.len() == 6, format!("{} samples", g.len()));
                // 05 drawn entirely from the old layout (laid-out height still the old one): reported for inspection,
                // apart from the spring check, which covers every sample with the new layout present.
                if let Some(s) = g.first().filter(|s| !new_layout(s)) {
                    println!("growth 05: entirely old frame (old layout, old content) at t={:.0}ms h={:.1}: inspect {}.png", s.t * 1000.0, s.shown.h, s.name);
                }
                let clipped: Vec<&str> = g.iter().filter(|s| gap(s) > 0.5).map(|s| s.name.as_str()).collect();
                println!("growth bottom edge: laid-out bottom outside the shown shape in [{}] (shape geometry; footer pixels: inspect the whole-card frames and sheet-stop-growth-whole.png)", clipped.join(", "));
                if reduce_motion() {
                    // Every sample with the new layout present, 05w included, is at its target: shown == target.
                    let off: Vec<String> = g.iter().filter(|s| new_layout(s) && !at_target(s)).map(|s| {
                        format!("{}{}", s.name, if old_height(s) { " (OLD HEIGHT under the new layout)" } else { " (between old and target: spring)" })
                    }).collect();
                    if let Some(s) = g.first().filter(|s| new_layout(s) && old_height(s)) {
                        println!("growth 05 FLAG: reduced motion, {} shows the old height h={:.1} while the new layout h={:.1} is present", s.name, s.shown.h, s.target.h);
                    }
                    c5.check("reduced motion: the card takes its new size without a spring", !g.is_empty() && off.is_empty(), format!("off target: [{}]; before h={pre:.1}; {samples}", off.join(", ")));
                }
                chain(&q5);
            }));
            // After the 08 frame, its checks and the 08b timer, so none of them moves.
            capture_whole(&r4, id, &k4, t_click, "08w-stopped-whole", "8. Confirmed Stopped, whole", &w4, &g4);
        }));
    }));

    // Scenario 2: Delayed failure -> recoverable error visual -> retry click -> delayed confirmation.
    let (r_err, c_err, ef) = (r.clone(), checks.clone(), error_frames.clone());
    let q2 = queue.clone();
    queue.borrow_mut().push_back(Box::new(move || {
        let ctl = app().ctl(id).unwrap();
        clear_responses();
        // Reset card to running (resumed).
        ctl.update(Island::new(id, job_json("Building", Default::default())));
        let crop = r_err.around(&[id], 16.0);
        let stop_pt = ctl.job_control_window_point(ControlKind::Stop).unwrap();

        let _ = capture(&r_err, id, crop, "09a-err-ready", &ef, "1. Ready");
        send_mouse(&ctl, NSEventType::LeftMouseDown, stop_pt);
        send_mouse(&ctl, NSEventType::LeftMouseUp, stop_pt);
        let img_stopping = capture(&r_err, id, crop, "09b-err-stopping", &ef, "2. Stopping");
        let resps = read_responses();
        let req_fail = resps.first().and_then(|o| o.get("request")).and_then(Value::as_str).unwrap_or("").to_owned();
        c_err.check("error scenario sent stop request", resps.len() == 1 && !req_fail.is_empty(), format!("{resps:?}"));

        // Delayed backend error arrives!
        let (r_e2, c_e2, ef2) = (r_err.clone(), c_err.clone(), ef.clone());
        at(0.18, Box::new(move || {
            let ctl = app().ctl(id).unwrap();
            let failed = job_json("Building", jobj! {
                "jobControl": {
                    "action": "stop",
                    "request": req_fail,
                    "status": "failed",
                    "error": "T3 connection timed out"
                }
            });
            ctl.update(Island::new(id, failed));
            let img_failed = capture(&r_e2, id, crop, "09-failed", &ef2, "3. Failed (retryable)");
            let dbg = ctl.job_control_debug();
            let d = diff_pixels(&img_stopping, &img_failed, 8);
            c_e2.check("delayed failure enters recoverable Failed state visually", dbg.contains("model=Failed") && d >= 30, format!("{dbg} diff_px={d}"));

            // The card's first line cross-fades; look at it once settled, then retry.
            at(0.45, Box::new(move || {
            let ctl = app().ctl(id).unwrap();
            let _ = capture(&r_e2, id, crop, "09c-failed-settled", &ef2, "3b. Failed (settled)");
            // Retry single click on Stop!
            let stop_pt = ctl.job_control_window_point(ControlKind::Stop).unwrap();
            send_mouse(&ctl, NSEventType::LeftMouseDown, stop_pt);
            send_mouse(&ctl, NSEventType::LeftMouseUp, stop_pt);
            let _ = capture(&r_e2, id, crop, "10-retry-stopping", &ef2, "4. Retry Stopping");
            let resps = read_responses();
            let req_retry = resps.last().and_then(|o| o.get("request")).and_then(Value::as_str).unwrap_or("").to_owned();
            c_e2.check("retry click sends new stop request", resps.len() == 2 && !req_retry.is_empty() && req_retry != req_fail, format!("count={} req1={req_fail} req2={req_retry}", resps.len()));

            // Delayed confirmation of retry!
            let (r_e3, c_e3, ef3) = (r_e2.clone(), c_e2.clone(), ef2.clone());
            at(0.18, Box::new(move || {
                let ctl = app().ctl(id).unwrap();
                let ok = job_json("Stopped", jobj! {
                    "state": "waiting",
                    "jobHold": "stop",
                    "jobControl": {"action": "stop", "request": req_retry, "status": "confirmed"},
                    "parts": [{
                        "type": "band",
                        "code": true,
                        "working": false,
                        "state": "waiting",
                        "segments": [{"title": "Building", "secs": 12}, {"title": "Stopped", "secs": 0}]
                    }]
                });
                ctl.update(Island::new(id, ok));
                let _ = capture(&r_e3, id, crop, "11-retry-stopped", &ef3, "5. Retry Confirmed");
                c_e3.check("retry confirmation reaches Stopped", ctl.job_control_debug().contains("model=Stopped"), ctl.job_control_debug());
                write_labeled_sheet(&r_e3, "sheet-stop-error-retry", &ef3.borrow(), 3);
                chain(&q2);
            }));
            }));
        }));
    }));

    // Scenario 3: Keyboard navigation (Tab -> focus ring -> Space activates Stop) + Cmd+. shortcut.
    let (r_k, c_k, kf) = (r.clone(), checks.clone(), kbd_frames.clone());
    queue.borrow_mut().push_back(Box::new(move || {
        let ctl = app().ctl(id).unwrap();
        clear_responses();
        ctl.update(Island::new(id, job_json("Testing", Default::default())));
        let crop = r_k.around(&[id], 16.0);

        let img_base = capture(&r_k, id, crop, "12a-kbd-base", &kf, "1. Unfocused");
        // Tab 1 -> Toggle focused; Tab 2 -> Stop focused.
        send_key(&ctl, 48, "\t", NSEventModifierFlags::empty());
        let _ = capture(&r_k, id, crop, "12b-kbd-focus-toggle", &kf, "2. Tab -> Pause");
        send_key(&ctl, 48, "\t", NSEventModifierFlags::empty());
        let img_focus = capture(&r_k, id, crop, "12-kbd-focus-stop", &kf, "3. Tab -> Stop");
        let dbg_focus = ctl.job_control_debug();
        let d_focus = diff_pixels(&img_base, &img_focus, 8);
        c_k.check("keyboard Tab shows visible focus ring on Stop", dbg_focus.contains("focus=(0.0,1.0)") && d_focus >= 12, format!("{dbg_focus} diff_px={d_focus}"));

        // Space activates Stop!
        send_key(&ctl, 49, " ", NSEventModifierFlags::empty());
        let _ = capture(&r_k, id, crop, "13-kbd-stopping", &kf, "4. Space -> Stopping");
        let resps = read_responses();
        c_k.check("keyboard Space triggers Stop and enters Stopping", resps.len() == 1 && resps[0]["action"] == "stop" && ctl.job_control_debug().contains("model=Stopping"), format!("resps={resps:?} dbg={}", ctl.job_control_debug()));

        // Reset and test Command+. shortcut directly.
        clear_responses();
        ctl.update(Island::new(id, job_json("Running", jobj! {"jobControl": {"action": "stop", "request": "old", "status": "confirmed"}})));
        ctl.update(Island::new(id, job_json("Running", Default::default())));
        // Use a fresh island id to test Cmd+. cleanly without stale local pending.
        let id2 = "task-stop-cmd-dot";
        put(id2, job_json("Running", Default::default()));
        let (r_k2, c_k2, kf2) = (r_k.clone(), c_k.clone(), kf.clone());
        at(0.35, Box::new(move || {
            if let Some(ctl2) = app().ctl(id2) {
                clear_responses();
                send_key(&ctl2, 47, ".", NSEventModifierFlags::Command);
                let resps2 = read_responses();
                c_k2.check("keyboard Cmd+. triggers Stop immediately", resps2.len() == 1 && resps2[0]["action"] == "stop" && ctl2.job_control_debug().contains("model=Stopping"), format!("resps={resps2:?} dbg={}", ctl2.job_control_debug()));
                let crop2 = r_k2.around(&[id2], 16.0);
                let _ = capture(&r_k2, id2, crop2, "14-cmd-dot-stopping", &kf2, "5. Cmd+. -> Stopping");
            } else {
                c_k2.check("cmd-dot fixture mounted", false, "missing controller");
            }
            write_labeled_sheet(&r_k2, "sheet-stop-keyboard", &kf2.borrow(), 3);
            let ok = c_k2.report(if rm { "job-stop-reduced-motion" } else { "job-stop" });
            std::process::exit(if ok { 0 } else { 1 });
        }));
    }));
}
