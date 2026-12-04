//! The viewer's pinch through the island window's own event path ("I want to zoom in and zoom
//! out by moving my fingers on the trackpad ... as much as I want").
//!
//! A real `IslandPanel` holds a real viewer for each kind of file: a picture, a page, a PDF, Markdown. Trackpad
//! magnify events are made as the window server makes them (CGEvent gesture fields, the window's number and the point
//! in the window) and handed to the panel's `sendEvent:`, so a view that swallows the gesture, a hit test that misses
//! the content, a zoom held in steps or a range that stops short fails here. The panel is ordered in far off every
//! screen at alpha 0 (a window never ordered in drops gestures in `sendEvent:`), never key, in a process that cannot
//! activate. The real trackpad, cursor and screen are never touched. Runs on the main thread (`harness = false`).
//!   cargo test -p islands --test viewer_gestures            (ONLY=picture|page|pdf|markdown for one kind)

#![cfg(target_os = "macos")]

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use islands::mac::panel::IslandPanel;
use islands::mac::viewer::{FileViewer, FlippedView};
use islands::model::geometry::Size;
use objc2::rc::Retained;
use objc2::{class, msg_send, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSEvent, NSEventType, NSView};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSDate, NSRunLoop};

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventCreate(source: *const c_void) -> *mut c_void;
    fn CGEventSetType(e: *mut c_void, t: u32);
    fn CGEventSetIntegerValueField(e: *mut c_void, field: u32, v: i64);
    fn CGEventSetDoubleValueField(e: *mut c_void, field: u32, v: f64);
    fn CGEventSetLocation(e: *mut c_void, p: CGPoint);
    fn CGEventSetWindowLocation(e: *mut c_void, p: CGPoint);
    fn CFRelease(r: *mut c_void);
}

fn spin(secs: f64) {
    let until = NSDate::dateWithTimeIntervalSinceNow(secs);
    NSRunLoop::currentRunLoop().runUntilDate(&until);
}

/// Spins until `f` holds or `secs` pass.
fn wait_for(secs: f64, f: impl Fn() -> bool) -> bool {
    let end = std::time::Instant::now() + std::time::Duration::from_secs_f64(secs);
    while std::time::Instant::now() < end {
        if f() {
            return true;
        }
        spin(0.02);
    }
    f()
}

const BODY: Size = Size::new(900.0, 640.0);

struct Rig {
    panel: Retained<IslandPanel>,
    host: Retained<FlippedView>,
}

impl Rig {
    fn new(mtm: MainThreadMarker) -> Rig {
        let panel = IslandPanel::make(mtm);
        let size = CGSize::new(BODY.w + 40.0, BODY.h + 40.0);
        panel.setFrame_display(CGRect::new(CGPoint::new(-30000.0, -30000.0), size), false);
        let host = FlippedView::new(CGRect::new(CGPoint::new(0.0, 0.0), size));
        panel.setContentView(Some(&host));
        panel.setAlphaValue(0.0);
        panel.setIgnoresMouseEvents(true);
        panel.orderFrontRegardless();
        Rig { panel, host }
    }

    fn show(&self, v: &Rc<FileViewer>) -> Retained<NSView> {
        for s in self.host.subviews().iter() {
            s.removeFromSuperview();
        }
        let root = v.make_view(BODY);
        root.setFrame(CGRect::new(CGPoint::new(20.0, 20.0), CGSize::new(BODY.w, BODY.h)));
        self.host.addSubview(&root);
        v.layout(BODY);
        root
    }

    /// One trackpad magnify (phase: 1 began, 2 changed, 4 ended) at window point `p`, through `sendEvent:`.
    fn magnify(&self, p: CGPoint, m: f64, phase: i64) {
        let s = self.panel.convertPointToScreen(p);
        let main_h = objc2_app_kit::NSScreen::screens(MainThreadMarker::new().unwrap()).iter().next().map(|s| s.frame().size.height).unwrap_or(1117.0);
        let h = self.panel.frame().size.height;
        let e = unsafe { CGEventCreate(std::ptr::null()) };
        assert!(!e.is_null());
        unsafe {
            CGEventSetType(e, 29); // NSEventTypeGesture
            CGEventSetIntegerValueField(e, 110, 8); // HID type: zoom (a magnify)
            CGEventSetDoubleValueField(e, 113, m);
            CGEventSetIntegerValueField(e, 132, phase);
            CGEventSetLocation(e, CGPoint::new(s.x, main_h - s.y));
            // The window under the fingers and the point in it (from its top-left), as the window server stamps them.
            CGEventSetIntegerValueField(e, 51, self.panel.windowNumber() as i64);
            CGEventSetWindowLocation(e, CGPoint::new(p.x, h - p.y));
        }
        let ev: Option<Retained<NSEvent>> = unsafe { msg_send![class!(NSEvent), eventWithCGEvent: e as *mut objc2_core_graphics::CGEvent] };
        unsafe { CFRelease(e) };
        let ev = ev.expect("a magnify event");
        assert_eq!(ev.r#type(), NSEventType::Magnify);
        assert_eq!(ev.windowNumber(), self.panel.windowNumber());
        assert!((ev.locationInWindow().x - p.x).abs() < 0.5 && (ev.locationInWindow().y - p.y).abs() < 0.5);
        self.panel.sendEvent(&ev);
    }
}

/// The zoom the viewer shows over its fit (a picture: its magnification; a page: page zoom × magnification).
fn shown(v: &FileViewer) -> f64 {
    v.zoom_state().map(|(m, fit)| m / fit).unwrap_or(f64::NAN)
}

fn fixture(name: &str) -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../islands/lab/fixtures").join(name);
    p.canonicalize().unwrap_or(p)
}

struct Report {
    fails: Vec<String>,
    passes: usize,
}

impl Report {
    fn check(&mut self, name: &str, ok: bool, detail: String) {
        if ok {
            self.passes += 1;
            println!("ok   {name} ({detail})");
        } else {
            println!("FAIL {name} ({detail})");
            self.fails.push(name.to_owned());
        }
    }
}

/// A page's scroll and scale as its script sees them (`[scrollX, scrollY, visualViewport scale, pageLeft, pageTop]`).
fn page_view(w: &NSView) -> Option<Vec<f64>> {
    let out: Rc<std::cell::RefCell<Option<String>>> = Rc::default();
    let o = out.clone();
    let block = block2::RcBlock::new(move |v: *mut objc2::runtime::AnyObject, _e: *mut objc2::runtime::AnyObject| {
        if let Some(v) = unsafe { v.as_ref() } {
            let s: Retained<objc2_foundation::NSString> = unsafe { msg_send![v, description] };
            *o.borrow_mut() = Some(s.to_string());
        } else {
            *o.borrow_mut() = Some(String::new());
        }
    });
    let js = objc2_foundation::NSString::from_str("JSON.stringify([scrollX,scrollY,visualViewport.scale,visualViewport.pageLeft,visualViewport.pageTop])");
    let _: () = unsafe { msg_send![w, evaluateJavaScript: &*js, completionHandler: &*block] };
    wait_for(2.0, || out.borrow().is_some());
    let s = out.borrow().clone()?;
    serde_json::from_str(&s).ok()
}

/// The point under the fingers in the content's own coordinates (a picture's document, the text, a page's CSS
/// pixels), to check the pinch keeps it under them.
fn content_point(v: &FileViewer, p: CGPoint) -> Option<CGPoint> {
    if let Some(w) = v.web_view() {
        let at = w.convertPoint_fromView(p, None);
        let pv = page_view(&w)?;
        let (scale, left, top) = (pv[2], pv[3], pv[4]);
        return Some(CGPoint::new(left + at.x / scale, top + at.y / scale));
    }
    let sv = v.scroll_view()?;
    let doc = sv.documentView()?;
    Some(doc.convertPoint_fromView(p, None))
}

struct Case {
    name: &'static str,
    file: &'static str,
    /// Least it must reach in to (over its fit), and most it must reach out to.
    max_at_least: f64,
    min_at_most: f64,
    /// Whether the point under the fingers is checked to stay put, and by how much it may move (content points:
    /// each step rounds to whole device pixels; WebKit also rounds its scroll).
    anchored: bool,
    anchor_slack: f64,
}

fn loaded(v: &FileViewer) -> bool {
    if !shown(v).is_finite() {
        return false;
    }
    match v.web_view() {
        Some(w) => {
            let loading: bool = unsafe { msg_send![&*w, isLoading] };
            let progress: f64 = unsafe { msg_send![&*w, estimatedProgress] };
            !loading && progress >= 1.0
        }
        None => true,
    }
}

fn run_case(rig: &Rig, c: &Case, r: &mut Report) {
    let v = FileViewer::new(&fixture(c.file).to_string_lossy(), vec![]);
    let root = rig.show(&v);
    let ready = wait_for(8.0, || loaded(&v));
    spin(0.4);
    v.layout(BODY);
    if !ready {
        r.check(&format!("{}: loads", c.name), false, "never laid out".into());
        return;
    }
    let b = root.bounds();
    // Off-centre, so a zoom about the middle would show.
    let p = root.convertPoint_toView(CGPoint::new(b.size.width * 0.3, b.size.height * 0.35), None);
    let z0 = shown(&v);

    // In: a begin, then small changes as a trackpad sends them.
    rig.magnify(p, 0.0, 1);
    rig.magnify(p, 0.05, 2);
    spin(0.03);
    let z1 = shown(&v);
    r.check(&format!("{}: the first change of the first pinch zooms (no click first)", c.name), z1 > z0 * 1.02, format!("{z0:.3} -> {z1:.3}"));
    let a0 = content_point(&v, p);
    let (mut held, mut jumps, mut last, mut drift) = (0, 0, z1, 0.0f64);
    for _ in 0..200 {
        rig.magnify(p, 0.05, 2);
        spin(0.008);
        let z = shown(&v);
        // Up to the top of the range: past it a scroll view stretches and springs back, a page holds.
        if last >= c.max_at_least * 0.999 {
            break;
        }
        if z <= last * 1.001 {
            held += 1;
        } else if z > last * 1.2 {
            jumps += 1;
        }
        if std::env::var_os("DIAG").is_some() {
            if let Some(w) = v.web_view() {
                let m: f64 = unsafe { msg_send![&*w, magnification] };
                println!("  z={z:.3} m={m:.3} page={:?} p_in_web={:?}", page_view(&w), w.convertPoint_fromView(p, None));
            }
        }
        if let (Some(a0), Some(a)) = (a0, content_point(&v, p)) {
            if std::env::var_os("DIAG").is_some() {
                println!("  z={z:.3} doc={:.1},{:.1}", a.x, a.y);
            }
            // In the content's own points (a point at the fit): rounding to whole device pixels at each step leaves
            // well under one.
            drift = drift.max((a.x - a0.x).hypot(a.y - a0.y));
        }
        last = z;
    }
    rig.magnify(p, 0.0, 4);
    spin(0.3);
    let top = shown(&v);
    let _ = last;
    r.check(&format!("{}: pinching in reaches {:.1}x its fit", c.name, c.max_at_least), top >= c.max_at_least * 0.999, format!("reached {top:.2}"));
    r.check(&format!("{}: every change moves the zoom smoothly (none held, none jumps)", c.name), held == 0 && jumps == 0, format!("{held} held, {jumps} jumps"));
    if c.anchored {
        r.check(&format!("{}: the point under the fingers stays under them", c.name), drift < c.anchor_slack, format!("moved {drift:.2} content pt"));
    }
    // The island lays the viewer out again (a settle, a resize): the zoom stays where the fingers left it.
    v.layout(BODY);
    spin(0.1);
    let kept = shown(&v);
    r.check(&format!("{}: the zoom stays after the fingers lift and a layout", c.name), (kept / top - 1.0).abs() < 0.01, format!("{top:.2} -> {kept:.2}"));

    // Out: past the fit, as far as it goes, every change moving it.
    rig.magnify(p, 0.0, 1);
    let (mut held, mut last) = (0, shown(&v));
    for _ in 0..400 {
        rig.magnify(p, -0.05, 2);
        spin(0.004);
        let z = shown(&v);
        if z <= c.min_at_most * 1.001 {
            break;
        }
        if z >= last * 0.999 {
            held += 1;
        }
        last = z;
    }
    rig.magnify(p, 0.0, 4);
    spin(0.3);
    let low = shown(&v);
    r.check(&format!("{}: pinching out goes down to {:.2}x its fit", c.name, c.min_at_most), low <= c.min_at_most * 1.001, format!("reached {low:.3}"));
    r.check(&format!("{}: every change of the pinch out moves the zoom", c.name), held == 0, format!("{held} held"));
    v.layout(BODY);
    spin(0.1);
    let kept = shown(&v);
    r.check(&format!("{}: zoomed out, the zoom stays after a layout", c.name), (kept / low - 1.0).abs() < 0.01, format!("{low:.3} -> {kept:.3}"));
    v.teardown();
}

fn main() {
    // cargo-nextest lists a test binary first (`--list --format terse`): this custom harness is one test.
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--list") {
        if !args.iter().any(|a| a == "--ignored") {
            println!("viewer_gestures: test");
        }
        return;
    }
    // Its picture, page, PDF and Markdown fixtures live in islands/lab, which is not part of this source release.
    if !fixture("").is_dir() {
        println!("viewer gestures: skipped (no islands/lab/fixtures in this checkout)");
        return;
    }
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    // The zoom memory goes to a lab folder, never the real islands folder.
    let lab = std::env::temp_dir().join(format!("viewer-gestures-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&lab);
    std::env::set_var("FLOATING_ISLANDS_DIR", &lab);
    let rig = Rig::new(mtm);
    let mut r = Report { fails: vec![], passes: 0 };

    // A picture: at least 16x its own pixels and 16x its fit; out to the whole picture.
    let pic = FileViewer::new(&fixture("dusk.png").to_string_lossy(), vec![]);
    rig.show(&pic);
    spin(0.2);
    let (native, _) = pic.picture_native();
    let whole = pic.picture_fit().map(|f| f.whole).unwrap_or(1.0);
    pic.teardown();
    let only = std::env::var("ONLY").ok();
    let cases = [
        Case { name: "picture", file: "dusk.png", max_at_least: (16.0 * native).max(16.0), min_at_most: whole.min(1.0), anchored: true, anchor_slack: 1.0 },
        Case { name: "page", file: "page.html", max_at_least: 8.0, min_at_most: 0.5, anchored: true, anchor_slack: 2.0 },
        Case { name: "pdf", file: "report.pdf", max_at_least: 8.0, min_at_most: 0.5, anchored: true, anchor_slack: 1.0 },
        Case { name: "markdown", file: "plan.md", max_at_least: 8.0, min_at_most: 0.5, anchored: true, anchor_slack: 1.0 },
    ];
    for c in cases.iter().filter(|c| only.as_deref().is_none_or(|o| o == c.name)) {
        run_case(&rig, c, &mut r);
    }
    rig.panel.orderOut(None);
    let _ = std::fs::remove_dir_all(&lab);
    println!("viewer gestures: {} passed, {} failed", r.passes, r.fails.len());
    if !r.fails.is_empty() {
        std::process::exit(1);
    }
}
