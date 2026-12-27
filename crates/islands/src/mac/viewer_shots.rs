//! Offscreen renders of the viewer, one PNG per file kind, at real size (2×), on a dark
//! backdrop with the island's chrome (black continuous-corner shape, hairline, symbol, title, close button). No window
//! is shown: the views live in a window that is never ordered in; WebKit content comes from its own snapshot, video
//! from its first frame.
//!   FloatingIslands --viewer-shots <out-dir> <fixtures-dir>
//! Then a refresh check (`viewer-refresh` lines in report.txt): a markdown viewer watching a lab copy of the plan,
//! rewritten in place, replaced by rename, removed and restored.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{msg_send, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSAppearanceCustomization, NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSImage, NSWindow, NSWindowStyleMask};
use objc2_core_foundation::{CGPoint, CGRect};
use objc2_foundation::NSArray;

use super::draw::{self, Bitmap, Cf, Image, Ref};
use super::look::{self, cgr, ns, Weight};
use super::sys;
use super::viewer::{FileViewer, FlippedView};
use crate::model::geometry::{Rect, Size};
use crate::model::{ViewerAction, ViewerKind};

struct Case {
    name: &'static str,
    title: &'static str,
    file: &'static str,
    actions: Vec<ViewerAction>,
    click: Option<usize>,
    /// A size Toby gave it by its edges (night 1107, bug note 2026-11-07T01-40-23): the content reflows to it.
    size: Option<Size>,
    /// Zoomed before the render (Toby, 24 Nov 00:27: zoom like in the browser).
    zoom: Option<ZoomTo>,
}

/// How a case is zoomed before its render.
#[derive(Clone, Copy)]
enum ZoomTo {
    /// The viewer's own zoom (⌘+ / ⌘−; a page's page zoom), about the middle.
    Value(f64),
    /// A picture at this many times its 100 % (one picture pixel on one screen pixel).
    Native(f64),
    /// A page magnified as a pinch does (WebKit's magnification), about the middle.
    Pinch(f64),
}

fn case(name: &'static str, title: &'static str, file: &'static str) -> Case {
    Case { name, title, file, actions: vec![], click: None, size: None, zoom: None }
}

/// The viewer of `file` at a size given by its edges, as `Ctl` lays it out after a resize.
fn resized(name: &'static str, title: &'static str, file: &'static str, size: Size) -> Case {
    Case { size: Some(size), ..case(name, title, file) }
}

fn plan_actions() -> Vec<ViewerAction> {
    vec![ViewerAction::new("Do all of it", "do-all"), ViewerAction::new("Only caches", "caches"), ViewerAction::new("Not now", "later")]
}

struct Run {
    out: PathBuf,
    fixtures: PathBuf,
    cases: Vec<Case>,
    next: Cell<usize>,
    host: Retained<FlippedView>,
    window: Retained<NSWindow>,
    report: RefCell<Vec<String>>,
    /// The lab's one report folder (`viewer::WEB_ROOTS_ENV`, set by the lab, never inherited): its pages' scripts run
    /// and the report bridge answers them. The bridge and load checks write their pages here.
    trusted: PathBuf,
    /// Outside every report folder (page scripts off, as the Jarvis report was on 15 Dec): the paint check's pages.
    untrusted: PathBuf,
}

const SCREEN: Size = Size::new(1728.0, 1117.0);
/// The MacBook's room for a viewer: under its row top (38 pt menu bar and notch, 6 pt under them), 8 pt in
/// (`Ctl::viewer_room`).
const ROOM: Size = Size::new(1712.0, 1117.0 - 38.0 - 6.0 - 8.0);

/// The island the controller opens (`Ctl::viewer_size`): the content's, and a page that asks for a size fitted to the room.
fn opened_size(v: &FileViewer) -> Size {
    let min = Size::new(320.0, look::BODY_TOP + look::BOTTOM_PAD + v.actions_height() + 80.0);
    crate::model::viewer_size::asked_island(v.island_size(SCREEN), v.page_ask(), min, ROOM)
}

pub fn run_viewer_shots(out: &str, fixtures: &str) -> ! {
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    let out = PathBuf::from(out);
    let _ = std::fs::create_dir_all(&out);
    // The zoom cases remember their zoom: never in the real islands folder.
    if std::env::var_os("FLOATING_ISLANDS_DIR").is_none() {
        std::env::set_var("FLOATING_ISLANDS_DIR", out.join("islands-data"));
    }
    // Trust is set here, never inherited (VM run 15 Dec: with the report folders unset the bridge and load pages sat
    // outside every trusted folder, so the bridge refused them and their scripts never ran). One lab report folder
    // under <out>, and one folder outside it for the pages that must run with scripts off; no panel store.
    let (trusted, untrusted) = lab_folders(&out);
    std::env::set_var(super::viewer::WEB_ROOTS_ENV, &trusted);
    std::env::remove_var("FLOATING_ISLANDS_PANEL_ROOT");
    let cases = vec![
        case("markdown", "Cleanup plan", "plan.md"),
        case("code", "sizes.rs", "sizes.rs"),
        case("image", "Dusk", "dusk.png"),
        case("pdf", "Report", "report.pdf"),
        case("audio", "Melody", "melody.m4a"),
        case("video", "Clip", "clip.mp4"),
        case("html", "Latency", "page.html"),
        case("quicklook", "Letter", "letter.docx"),
        case("missing", "Old notes", "gone.md"),
        Case { actions: plan_actions(), ..case("actions", "Cleanup plan", "plan.md") },
        Case { actions: plan_actions(), click: Some(1), ..case("actions-chosen", "Cleanup plan", "plan.md") },
        // Resized by hand (night 1107): wide and short, narrow and tall; text rewraps, the page refits.
        resized("markdown-resized-wide", "Cleanup plan", "plan.md", Size::new(1240.0, 520.0)),
        resized("markdown-resized-narrow", "Cleanup plan", "plan.md", Size::new(360.0, 760.0)),
        resized("html-resized-wide", "Latency", "page.html", Size::new(1300.0, 820.0)),
        // A page that asks for its size (13 Nov): two documents side by side, 1500 × 1000 asked.
        case("html-asks-wide", "Review", "wide.html"),
        // An inline SVG with no width in a narrow grid column (bug note 2026-11-30T09-58-03): drawn at its column's
        // 26 pt, as in Chromium, never across the page.
        case("html-svg-sizes", "Old rules", "svg-sizes.html"),
    ];
    let mut cases = cases;
    // Zoomed (24 Nov): a picture at 100 % and 300 % of its own pixels, a page at ⌘+ 150 % and pinched to 2×.
    let zoomed = |name, title, file, z| Case { zoom: Some(z), ..case(name, title, file) };
    cases.push(zoomed("image-100", "Dusk", "dusk.png", ZoomTo::Native(1.0)));
    cases.push(zoomed("image-300", "Dusk", "dusk.png", ZoomTo::Native(3.0)));
    cases.push(zoomed("html-zoom-150", "Latency", "page.html", ZoomTo::Value(1.5)));
    cases.push(zoomed("html-pinch-200", "Latency", "page.html", ZoomTo::Pinch(2.0)));
    // Pinched out to half and in to 8× (Toby, 24 Nov 00:51: "as much as I want"; WebKit's own pinch held 1×–3×).
    cases.push(zoomed("html-pinch-050", "Latency", "page.html", ZoomTo::Pinch(0.5)));
    cases.push(zoomed("html-pinch-800", "Latency", "page.html", ZoomTo::Pinch(8.0)));
    cases.push(zoomed("image-1600", "Dusk", "dusk.png", ZoomTo::Native(16.0)));
    // `VIEWER_SHOTS_IMAGE=/abs/picture.png`: one big picture at its fit, 100 % and 300 % (lab: a real sheet).
    if let Ok(img) = std::env::var("VIEWER_SHOTS_IMAGE") {
        if !img.is_empty() {
            let img: &'static str = Box::leak(img.into_boxed_str());
            cases.push(zoomed("big-fit", "Sheet", img, ZoomTo::Value(1.0)));
            cases.push(zoomed("big-100", "Sheet", img, ZoomTo::Native(1.0)));
            cases.push(zoomed("big-300", "Sheet", img, ZoomTo::Native(3.0)));
        }
    }
    // `VIEWER_SHOTS_PAGE=/abs/page.html`: one more page, as the viewer would open it (lab: a real page at its size).
    if let Ok(extra) = std::env::var("VIEWER_SHOTS_PAGE") {
        if !extra.is_empty() {
            cases.push(case("page", "Page", Box::leak(extra.into_boxed_str())));
        }
    }
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            cgr(Rect::new(-30000.0, -30000.0, 1800.0, 1200.0)),
            NSWindowStyleMask::Borderless,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { window.setReleasedWhenClosed(false) };
    if let Some(a) = objc2_app_kit::NSAppearance::appearanceNamed(unsafe { objc2_app_kit::NSAppearanceNameDarkAqua }) {
        window.setAppearance(Some(&a));
    }
    let host = FlippedView::new(cgr(Rect::new(0.0, 0.0, 1800.0, 1200.0)));
    window.setContentView(Some(&host));
    let run = Rc::new(Run {
        out,
        fixtures: PathBuf::from(fixtures),
        cases,
        next: Cell::new(0),
        host,
        window,
        report: RefCell::new(vec![]),
        trusted,
        untrusted,
    });
    let r = run.clone();
    sys::soon(move || next(r));
    app.run();
    std::process::exit(0)
}

fn next(run: Rc<Run>) {
    let i = run.next.get();
    if i >= run.cases.len() {
        run.report.borrow_mut().extend(trust_lines(&run));
        let r2 = run.clone();
        refresh_check(run.clone(), Box::new(move |lines| {
            r2.report.borrow_mut().extend(lines);
            events_check(r2.clone(), Box::new(move |lines| {
            run.report.borrow_mut().extend(lines);
            let run3 = run.clone();
            bridge_check(run.clone(), Box::new(move |lines| {
            let run = run3;
            run.report.borrow_mut().extend(lines);
            let run4 = run.clone();
            load_check(run.clone(), Box::new(move |lines| {
            let run = run4;
            run.report.borrow_mut().extend(lines);
            let run5 = run.clone();
            paint_check(run.clone(), Box::new(move |lines| {
            let run = run5;
            run.report.borrow_mut().extend(lines);
            let text = run.report.borrow().join("\n") + "\n";
            let _ = std::fs::write(run.out.join("report.txt"), &text);
            print!("{text}");
            std::process::exit(0);
        }));
        }));
        }));
        }));
        }));
        return;
    }
    run.next.set(i + 1);
    let c = &run.cases[i];
    let v = FileViewer::new(&run.fixtures.join(c.file).to_string_lossy(), c.actions.clone());
    let clicked: Rc<RefCell<Option<String>>> = Rc::default();
    let k = clicked.clone();
    v.set_on_action(Box::new(move |a| { *k.borrow_mut() = Some(a.action); true }));
    let resized = Rc::new(Cell::new(false));
    let rz = resized.clone();
    v.set_on_resize(Box::new(move || rz.set(true)));
    // A resized case opens at its content's size first, as the live viewer does, and is resized once loaded.
    let size = opened_size(&v);
    let body = FileViewer::body_rect(size);
    for s in run.host.subviews().iter() {
        s.removeFromSuperview();
    }
    let root = v.make_view(body.size());
    root.setFrame(cgr(Rect::new(20.0, 20.0, body.w, body.h)));
    run.host.addSubview(&root);
    if let (Some(k), Some(row)) = (c.click, v.action_row()) {
        row.click(k);
        row.confirm(true);
    }
    // Let async loads land (text, PDF, waveform, poster, page load).
    let wait = if matches!(v.kind(), ViewerKind::Html | ViewerKind::Other | ViewerKind::Video | ViewerKind::Pdf) { 2.5 } else { 0.8 };
    sys::after(wait, move || {
        let c = &run.cases[i];
        let size = if let Some(s) = c.size { s } else if resized.get() { opened_size(&v) } else { size };
        let body = FileViewer::body_rect(size);
        if resized.get() || c.size.is_some() {
            // Resized by its edges: the text is laid out again at the new width (`Ctl::apply_resize`).
            if c.size.is_some() {
                v.reflow();
            }
            root.setFrame(cgr(Rect::new(20.0, 20.0, body.w, body.h)));
            v.layout(body.size());
        }
        let zoom_note = c.zoom.map(|z| zoom_case(&v, z)).unwrap_or_default();
        let settle = if c.zoom.is_some() && v.web_view().is_some() { 1.0 } else { 0.0 };
        let run = run.clone();
        let v = v.clone();
        let clicked = clicked.clone();
        sys::after(settle, move || {
        let c = &run.cases[i];
        let r2 = run.clone();
        let v2 = v.clone();
        finish(&v, c.title, size, body, Box::new(move |img| {
            let c = &r2.cases[i];
            let png = r2.out.join(format!("viewer-{}.png", c.name));
            if let Some(img) = &img {
                draw::write_png(img, &png);
            }
            let mut line = format!("{}: kind={} island={}x{} actions={}", c.name, v2.kind().name(), size.w as i64, size.h as i64, c.actions.len());
            if let Some(a) = clicked.borrow().as_ref() {
                line += &format!(" clicked={a}");
            }
            line += &zoom_note;
            if img.is_none() {
                line += " FAILED";
            }
            r2.report.borrow_mut().push(line);
            v2.teardown();
            next(r2);
        }));
        });
    });
}

/// Zooms a case's viewer as Toby would (a key, a double-click's 100 %, a pinch) and says what it shows.
fn zoom_case(v: &Rc<FileViewer>, z: ZoomTo) -> String {
    match z {
        ZoomTo::Value(z) => {
            v.set_zoom(z);
        }
        ZoomTo::Native(k) => {
            let (native, _) = v.picture_native();
            let anchor = anchor_check(v, native * k);
            v.set_zoom(native * k);
            return format!("{}{anchor}", shown_note(v));
        }
        // Pinched below the page zoom, the page zoom itself goes down (`FileViewer::web_pinch`).
        ZoomTo::Pinch(m) if m < 1.0 => {
            v.set_zoom(m);
        }
        ZoomTo::Pinch(m) => {
            v.set_zoom(1.0);
            if let Some(w) = v.web_view() {
                let b = w.bounds();
                // About the middle (WebKit's centre point is not the point that stays put: `zoom::webkit_center`).
                let (cx, cy) = crate::model::zoom::webkit_center(b.size.width / 2.0, b.size.height / 2.0, m);
                let _: () = unsafe { msg_send![&*w, setMagnification: m, centeredAtPoint: CGPoint::new(cx.round(), cy.round())] };
            }
        }
    }
    shown_note(v)
}

/// A pinch's anchor: zoomed from the fit to `m` about a point off the middle (as a pinch, ⌘-scroll or double-click
/// does), the picture's point under it stays under it (AppKit's own magnify, checked against `zoom::anchored_origin`).
fn anchor_check(v: &Rc<FileViewer>, m: f64) -> String {
    let Some(sv) = v.picture_scroll() else { return " anchor=none".into() };
    let Some(doc) = sv.documentView() else { return " anchor=none".into() };
    let clip = sv.contentView();
    v.set_zoom(1.0);
    let b0 = clip.bounds();
    let m0 = sv.magnification();
    // A point a third in from the left, two fifths down, in the document.
    let p = CGPoint::new(b0.origin.x + b0.size.width * 0.33, b0.origin.y + b0.size.height * 0.4);
    let before = sv.convertPoint_fromView(p, Some(&doc));
    sv.setMagnification_centeredAtPoint(m, p);
    let after = sv.convertPoint_fromView(p, Some(&doc));
    let b1 = clip.bounds();
    let at = ((p.x - b0.origin.x) * m0, (p.y - b0.origin.y) * m0);
    let want = crate::model::zoom::anchored_origin((b0.origin.x, b0.origin.y), at, m0, sv.magnification());
    let drift = ((after.x - before.x).powi(2) + (after.y - before.y).powi(2)).sqrt();
    let model = ((b1.origin.x - want.0).powi(2) + (b1.origin.y - want.1).powi(2)).sqrt();
    format!(" anchor-drift={drift:.2}pt model-diff={model:.2}pt{}", if drift < 0.5 { " anchor=PASS" } else { " anchor=MOVED" })
}

fn shown_note(v: &Rc<FileViewer>) -> String {
    let (native, max) = v.picture_native();
    let shown = v.zoom_state().map(|(m, f)| m / f).unwrap_or(0.0);
    let mut s = format!(" zoom={shown:.3}");
    if v.kind() == ViewerKind::Image {
        s += &format!(" native={native:.3} max={max:.2}");
    }
    s
}

pub(super) fn finish(v: &Rc<FileViewer>, title: &str, size: Size, body: Rect, done: Box<dyn FnOnce(Option<Image>)>) {
    let Some(content) = v.snapshot(body.size()) else { return done(None) };
    let kind = v.kind();
    let title = title.to_owned();
    if let Some(web) = v.web_view() {
        let cfg: Retained<AnyObject> = unsafe { msg_send![objc2::class!(WKSnapshotConfiguration), new] };
        let frame = web.frame();
        unsafe {
            let _: () = msg_send![&*cfg, setRect: web.bounds()];
        }
        let done = RefCell::new(Some(done));
        let block = block2::RcBlock::new(move |img: *mut NSImage, _e: *mut AnyObject| {
            let overlay = if img.is_null() {
                None
            } else {
                let img: &NSImage = unsafe { &*img };
                let cg: *mut objc2_core_graphics::CGImage = unsafe {
                    msg_send![img, CGImageForProposedRect: std::ptr::null_mut::<CGRect>(), context: std::ptr::null::<AnyObject>(), hints: std::ptr::null::<AnyObject>()]
                };
                retain_image(cg).map(|i| (i, frame))
            };
            if let Some(d) = done.borrow_mut().take() {
                d(compose(&title, &kind, size, body, &content, overlay));
            }
        });
        unsafe {
            let _: () = msg_send![&*web, takeSnapshotWithConfiguration: &*cfg, completionHandler: &*block];
        }
        return;
    }
    done(compose(&title, &kind, size, body, &content, None))
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGImageRetain(img: Ref) -> Ref;
}

fn retain_image(cg: *mut objc2_core_graphics::CGImage) -> Option<Image> {
    if cg.is_null() {
        return None;
    }
    // SAFETY: a live image owned by its NSImage; we take our own reference.
    Cf::new(unsafe { CGImageRetain(cg as Ref) }).map(Image)
}

fn palette_symbol(name: &str, point: f64, colors: &[Retained<objc2_app_kit::NSColor>]) -> Option<Retained<NSImage>> {
    use objc2_app_kit::NSImageSymbolConfiguration;
    let img = NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns(name), None)?;
    let cfg = NSImageSymbolConfiguration::configurationWithPointSize_weight(point, Weight::Semibold.ns());
    let pal = NSImageSymbolConfiguration::configurationWithPaletteColors(&NSArray::from_retained_slice(colors));
    img.imageWithSymbolConfiguration(&cfg.configurationByApplyingConfiguration(&pal))
}

fn draw_symbol(img: &NSImage, r: CGRect) {
    unsafe {
        let _: () = msg_send![img, drawInRect: r, fromRect: CGRect::ZERO, operation: 2usize, fraction: 1.0f64, respectFlipped: true, hints: std::ptr::null::<AnyObject>()];
    }
}

/// The island as it looks open: backdrop, black shape, hairline, header, then the body bitmap.
fn compose(title: &str, kind: &ViewerKind, size: Size, body: Rect, content: &Image, overlay: Option<(Image, CGRect)>) -> Option<Image> {
    let (margin, s) = (28.0, 2.0);
    let (w, h) = (size.w + 2.0 * margin, size.h + 2.0 * margin);
    let b = Bitmap::new((w * s) as usize, (h * s) as usize)?;
    b.scale(s, s);
    // Flip to y-down so everything below reads like the island's own coordinates.
    b.translate(0.0, h);
    b.scale(1.0, -1.0);
    b.fill(cgr(Rect::new(0.0, 0.0, w, h)), &objc2_app_kit::NSColor::colorWithSRGBRed_green_blue_alpha(0.17, 0.18, 0.21, 1.0).CGColor());
    let shape = cgr(Rect::new(margin, margin, size.w, size.h));
    let radius = look::radius(size.h);
    b.rounded_path(shape, radius);
    b.fill_path(&look::black().CGColor());
    b.with_appkit(true, || {
        // Header: symbol, title, close.
        let mut title_x = margin + look::PAD + 28.0;
        if let Some(sym) = palette_symbol(FileViewer::symbol(kind), look::ICON_SIZE, &[look::white(1.0)]) {
            let ss = sym.size();
            title_x = margin + look::PAD + ss.width.max(22.0) + look::HEADER_GAP;
            draw_symbol(&sym, CGRect::new(CGPoint::new(margin + look::PAD, margin + (look::PILL_H - ss.height) / 2.0 + 4.0), ss));
        }
        let a = look::attrs(&look::title_font(), &look::ink(), None, false);
        unsafe {
            let _: () = msg_send![&*ns(title), drawAtPoint: CGPoint::new(title_x, margin + 12.0), withAttributes: &*a];
        }
        if let Some(x) = palette_symbol("xmark.circle.fill", 18.0, &[look::white(0.9), look::white(0.18)]) {
            let xs = x.size();
            let r = CGRect::new(
                CGPoint::new(margin + size.w - look::PAD - 4.0 - xs.width / 2.0, margin + look::PILL_H / 2.0 + 4.0 - xs.height / 2.0),
                xs,
            );
            draw_symbol(&x, r);
        }
    });
    // Body (bitmaps are y-up: draw them flipped back).
    let draw_image = |img: &Image, r: CGRect| {
        b.save();
        b.translate(r.origin.x, r.origin.y + r.size.height);
        b.scale(1.0, -1.0);
        b.draw(img, CGRect::new(CGPoint::new(0.0, 0.0), r.size));
        b.restore();
    };
    b.save();
    b.rounded_path(shape, radius);
    b.clip_path();
    let bo = body.offset(margin, margin);
    draw_image(content, cgr(bo));
    if let Some((img, frame)) = overlay {
        draw_image(&img, CGRect::new(CGPoint::new(frame.origin.x + bo.x, frame.origin.y + bo.y), frame.size));
    }
    b.restore();
    b.rounded_path(shape, radius);
    b.stroke_path(&look::hairline(), look::HAIRLINE_WIDTH);
    b.image()
}

// MARK: Refresh check

/// The controller's rebuild, as Swift's `reloadViewer`: offset → teardown → a new viewer with the restore offset.
fn rebuild(run: &Run, old: &Rc<FileViewer>) -> Rc<FileViewer> {
    let offset = old.scroll_offset();
    let path = old.path().to_string_lossy().into_owned();
    old.teardown();
    let v = FileViewer::new(&path, vec![]);
    v.set_restore_offset(offset);
    show(run, &v);
    v
}

fn show(run: &Run, v: &Rc<FileViewer>) {
    let body = FileViewer::body_rect(v.island_size(SCREEN));
    for s in run.host.subviews().iter() {
        s.removeFromSuperview();
    }
    let root = v.make_view(body.size());
    root.setFrame(cgr(Rect::new(20.0, 20.0, body.w, body.h)));
    run.host.addSubview(&root);
    root.layoutSubtreeIfNeeded();
    v.layout(body.size());
}

/// Viewer refresh, the viewer's half (the watch is the controller's): a markdown viewer on a lab file, scrolled to
/// 400, then the file replaced by rename (stale, rebuilt, place kept), written in place (stale, same inode), made
/// shorter (scroll clamped), removed ("Not found") and restored (markdown again). Synchronous text: no waiting.
fn refresh_check(run: Rc<Run>, done: Box<dyn FnOnce(Vec<String>)>) {
    let dir = run.out.join("refresh-lab");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    let file = dir.join("notes.md");
    let lines_of = |tag: &str, n: usize| -> String {
        let mut s = format!("# {tag}\n\n");
        s += &(1..=n).map(|i| format!("Line {i} of {tag}.")).collect::<Vec<_>>().join("\n\n");
        s
    };
    let mut out = vec![];
    let mut check = |name: &str, ok: bool, detail: String| {
        out.push(format!("viewer-refresh {}: {name} {detail}", if ok { "PASS" } else { "FAIL" }));
    };
    let _ = std::fs::write(&file, lines_of("First", 120));
    let v = FileViewer::new(&file.to_string_lossy(), vec![]);
    show(&run, &v);
    let sv = v.scroll_view();
    if let Some(sv) = &sv {
        sv.contentView().scrollToPoint(CGPoint::new(0.0, 400.0));
        sv.reflectScrolledClipView(&sv.contentView());
    }
    check("viewer shows its text in a scroll view", v.text_prefix(5).as_deref() == Some("First") && sv.is_some(), String::new());
    check("an unchanged file is not stale", !v.is_stale(), String::new());
    // Replaced by rename (editors and agents save this way): a new inode.
    let tmp = dir.join("notes.md.tmp");
    let _ = std::fs::write(&tmp, lines_of("Second", 120));
    let _ = std::fs::rename(&tmp, &file);
    check("a rename-replace makes it stale", v.is_stale(), String::new());
    let v = rebuild(&run, &v);
    let y = v.scroll_offset().map(|p| p.y).unwrap_or(-1.0);
    check("the rebuilt viewer shows the new text", v.text_prefix(6).as_deref() == Some("Second"), v.text_prefix(6).unwrap_or_default());
    check("a re-render keeps the scroll position", (y - 400.0).abs() < 2.0, format!("{y:.0}"));
    // Written in place: the same inode, a new size and time.
    let ino = v.stamp().map(|s| s.ino);
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().write(true).truncate(true).open(&file).unwrap();
        let _ = f.write_all(lines_of("Third", 110).as_bytes());
    }
    check("an in-place write makes it stale", v.is_stale() && super::viewer::stamp(&file).map(|s| s.ino) == ino, String::new());
    let v = rebuild(&run, &v);
    let y = v.scroll_offset().map(|p| p.y).unwrap_or(-1.0);
    check("in-place write re-renders, place kept", v.text_prefix(5).as_deref() == Some("Third") && (y - 400.0).abs() < 2.0, format!("{y:.0}"));
    // Much shorter: the place clamps to the new length.
    let _ = std::fs::write(&file, lines_of("Fourth", 34));
    let v = rebuild(&run, &v);
    let (y, max) = match v.scroll_view() {
        Some(sv) => (
            sv.contentView().bounds().origin.y,
            sv.documentView().map(|d| d.frame().size.height).unwrap_or(0.0) - sv.contentView().bounds().size.height,
        ),
        None => (-1.0, 0.0),
    };
    check("scroll clamped to a shorter file", v.text_prefix(6).as_deref() == Some("Fourth") && max > 0.0 && max < 400.0 && (y - max).abs() < 1.0, format!("{y:.0} of {max:.0}"));
    // Removed: "Not found"; back: markdown again.
    let _ = std::fs::remove_file(&file);
    check("a removed file makes it stale", v.is_stale(), String::new());
    let v = rebuild(&run, &v);
    check("a removed file shows Not found", v.kind() == ViewerKind::Missing && v.stamp().is_none(), v.kind().name());
    let _ = std::fs::write(&file, lines_of("Fifth", 3));
    check("a returning file makes it stale", v.is_stale(), String::new());
    let v = rebuild(&run, &v);
    check("a returning file comes back", v.kind() == ViewerKind::Markdown && v.text_prefix(5).as_deref() == Some("Fifth"), v.kind().name());
    v.teardown();
    let _ = std::fs::remove_dir_all(&dir);
    done(out);
}

// MARK: Events check

/// A mouse event at a window point, delivered to the view under it.
fn click(run: &Run, p: crate::model::geometry::Point, kind: objc2_app_kit::NSEventType) {
    let e = objc2_app_kit::NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        kind,
        CGPoint::new(p.x, p.y),
        objc2_app_kit::NSEventModifierFlags::empty(),
        sys::uptime(),
        run.window.windowNumber(),
        None,
        0,
        1,
        1.0,
    );
    // A window never ordered in drops mouse events in `sendEvent`; do what it does for a visible one: the view
    // under the point (hitTest from the frame view) gets mouseDown:/mouseUp:. The real panel path is the self-test's.
    let (Some(e), Some(cv)) = (e, run.window.contentView()) else { return };
    let frame_view = unsafe { cv.superview() }.unwrap_or(cv.clone());
    let q = frame_view.convertPoint_fromView(CGPoint::new(p.x, p.y), None);
    let Some(hit) = frame_view.hitTest(q) else { return };
    unsafe {
        if kind == objc2_app_kit::NSEventType::LeftMouseDown {
            let _: () = msg_send![&*hit, mouseDown: &*e];
        } else {
            let _: () = msg_send![&*hit, mouseUp: &*e];
        }
    }
}

fn press(run: &Run, p: crate::model::geometry::Point) {
    click(run, p, objc2_app_kit::NSEventType::LeftMouseDown);
    click(run, p, objc2_app_kit::NSEventType::LeftMouseUp);
}

// ---- lab trust (VM run 15 Dec): trusted and untrusted pages side by side in one run ----
/// `<out>/trusted` (made fresh) and `<out>/untrusted`, absolute: a report folder must be absolute (`trusted_root`).
fn lab_folders(out: &std::path::Path) -> (PathBuf, PathBuf) {
    let out = if out.is_absolute() { out.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(out) };
    let (trusted, untrusted) = (out.join("trusted"), out.join("untrusted"));
    for d in [&trusted, &untrusted] {
        let _ = std::fs::remove_dir_all(d);
        let _ = std::fs::create_dir_all(d);
    }
    let real = |p: PathBuf| p.canonicalize().unwrap_or(p);
    (real(trusted), real(untrusted))
}

/// The run's trust as the viewer sees it (`viewer-lab` lines): the lab folder is a report folder, the untrusted one is
/// under none, and no other folder is trusted but the lab islands folder's docs. A folder `trusted_root` refuses (an
/// <out> under a tmp, Temp or Downloads folder) fails here by name, not later as a bridge or load symptom.
fn trust_lines(run: &Run) -> Vec<String> {
    let roots: Vec<PathBuf> = super::viewer::web_roots().into_iter().map(|r| r.canonicalize().unwrap_or(r)).collect();
    let docs = crate::model::Paths::root().join("docs");
    let docs = docs.canonicalize().unwrap_or(docs);
    let mut lines = vec![];
    let mut check = |name: &str, ok: bool, detail: String| lines.push(format!("viewer-lab {}: {name} {detail}", if ok { "PASS" } else { "FAIL" }));
    check("the lab's trusted folder is a report folder", roots.contains(&run.trusted), run.trusted.display().to_string());
    check("the untrusted folder is under no report folder", !roots.iter().any(|r| run.untrusted.starts_with(r)), run.untrusted.display().to_string());
    check("nothing else is trusted", roots.iter().all(|r| r == &run.trusted || r == &docs), format!("{roots:?}"));
    lines
}
// ---- end lab trust ----

/// The proposed actions and the audio player driven by mouse events: a click asks "Sure?", a second click on the
/// same button after the settle time sends it; the player (muted: lab runs only with FI_MUTE=1) plays on a click,
/// scrubs on a waveform click, and stops on pause.
/// The report bridge (`docs/one-system.md`): `report-bridge.html`, copied into the lab's report folder, loads offscreen;
/// `window.heimdall` is there, a pick reaches the island's handler, a save writes `picks.json` beside the page and a
/// path outside the folder is refused.
fn bridge_check(run: Rc<Run>, done: Box<dyn FnOnce(Vec<String>)>) {
    let dir = run.trusted.join("bridge");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    let page = dir.join("report-bridge.html");
    if std::fs::copy(run.fixtures.join("report-bridge.html"), &page).is_err() {
        return done(vec!["viewer-bridge FAIL: no fixture report-bridge.html".into()]);
    }
    // A save to `../evil.json` would land beside the bridge folder: none may be left from an earlier run.
    let outside = run.trusted.join("evil.json");
    let _ = std::fs::remove_file(&outside);
    let v = FileViewer::new(&page.to_string_lossy(), vec![]);
    type Got = Vec<(String, serde_json::Value, Option<String>)>;
    let got: Rc<RefCell<Got>> = Rc::default();
    let g2 = got.clone();
    v.set_on_report(Rc::new(move |a, val, l| { g2.borrow_mut().push((a, val, l)); true }));
    let body = FileViewer::body_rect(v.island_size(SCREEN));
    for s in run.host.subviews().iter() {
        s.removeFromSuperview();
    }
    let root = v.make_view(body.size());
    root.setFrame(cgr(Rect::new(20.0, 20.0, body.w, body.h)));
    run.host.addSubview(&root);
    let scripts = v.page_scripts_on();
    sys::after(2.0, move || {
        if let Some(w) = v.web_view() {
            let js = "window.heimdall.send('pick','b','Take B');window.heimdall.send('save',{file:'picks.json',data:{take:'b'}},'Save picks');window.heimdall.send('save',{file:'../evil.json',data:1});window.webkit.messageHandlers.heimdall.postMessage({action:'raw',value:{n:2}});";
            let _: () = unsafe { msg_send![&*w, evaluateJavaScript: &*ns(js), completionHandler: std::ptr::null::<AnyObject>()] };
        }
        sys::after(0.8, move || {
            let g = got.borrow();
            let mut lines = vec![];
            let mut check = |name: &str, ok: bool, detail: String| lines.push(format!("viewer-bridge {}: {name} {detail}", if ok { "PASS" } else { "FAIL" }));
            check("the bridge page is in the lab's report folder, its scripts on", scripts == Some(true), format!("{scripts:?}"));
            check("a pick reaches the island", g.first().is_some_and(|m| m.0 == "pick" && m.1 == "b" && m.2.as_deref() == Some("Take B")), format!("{:?}", g.first()));
            let saved: Option<serde_json::Value> = std::fs::read_to_string(dir.join("picks.json")).ok().and_then(|t| serde_json::from_str(&t).ok());
            check("save writes picks.json beside the page", saved == Some(serde_json::json!({"take": "b"})) && g.get(1).is_some_and(|m| m.0 == "save"), format!("{saved:?}"));
            check("a path outside the folder is refused", !outside.exists() && !run.out.join("evil.json").exists() && g.get(2).is_some_and(|m| m.1.get("refused") == Some(&serde_json::Value::Bool(true))), format!("{:?}", g.get(2)));
            check("a raw postMessage object arrives too", g.get(3).is_some_and(|m| m.0 == "raw" && m.1 == serde_json::json!({"n": 2})), format!("{:?}", g.get(3)));
            drop(g);
            v.teardown();
            let _ = std::fs::remove_dir_all(&dir);
            done(lines);
        });
    });
}

// ---- load report (night 1120, `model::viewer_loaded`) ----
/// The viewer's load report in real WebKit: a page with a missing picture, a sound outside its folder and a script
/// error reports those (`viewer-load` lines); a clean page reports loaded with nothing failed; a markdown file reports
/// at once.
fn load_check(run: Rc<Run>, done: Box<dyn FnOnce(Vec<String>)>) {
    use crate::model::viewer_loaded::Outcome;
    let dir = run.trusted.join("load");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(dir.join("page"));
    let broken = dir.join("page/broken.html");
    let clean = dir.join("page/clean.html");
    let notes = dir.join("page/notes.md");
    let _ = std::fs::write(&broken, "<!doctype html><body><p>Broken</p><img src=\"missing.png\"><audio src=\"../outside/a.mp3\" preload=\"auto\"></audio><script>throw new Error('boom')</script></body>");
    let _ = std::fs::write(&clean, "<!doctype html><body><p>Clean</p></body>");
    let _ = std::fs::write(&notes, "# Notes\n\nHello.");
    let mut lines = vec![];
    let md = FileViewer::new(&notes.to_string_lossy(), vec![]);
    let got_md: Rc<RefCell<Vec<Outcome>>> = Rc::default();
    let g = got_md.clone();
    let m2 = Rc::downgrade(&md);
    md.set_on_loaded(Rc::new(move || if let Some(o) = m2.upgrade().and_then(|m| m.load_outcome()) { g.borrow_mut().push(o) }));
    show(&run, &md);
    let o = got_md.borrow().last().cloned();
    lines.push(format!("viewer-load {}: markdown reports at once {o:?}", if o.as_ref().is_some_and(|o| o.ok && o.kind == "markdown") { "PASS" } else { "FAIL" }));
    md.teardown();
    // Each outcome is kept with the seconds since its page's viewer was made (just before its view), so the report says
    // when the first outcome came and whether the old fixed 3 s sample would have seen it (VM run 15 Dec 18:41: both
    // pages had no outcome at 3 s when `bridge_check` ran first).
    let watch = |page: &PathBuf| -> (Rc<FileViewer>, Rc<RefCell<Vec<Outcome>>>, Rc<RefCell<Vec<f64>>>) {
        let t0 = std::time::Instant::now();
        let v = FileViewer::new(&page.to_string_lossy(), vec![]);
        let got: Rc<RefCell<Vec<Outcome>>> = Rc::default();
        let at: Rc<RefCell<Vec<f64>>> = Rc::default();
        let (g, a, w) = (got.clone(), at.clone(), Rc::downgrade(&v));
        v.set_on_loaded(Rc::new(move || if let Some(o) = w.upgrade().and_then(|m| m.load_outcome()) {
            g.borrow_mut().push(o);
            a.borrow_mut().push(t0.elapsed().as_secs_f64());
        }));
        (v, got, at)
    };
    let (b, got_b, at_b) = watch(&broken);
    let body = FileViewer::body_rect(b.island_size(SCREEN));
    let rb = b.make_view(body.size());
    rb.setFrame(cgr(Rect::new(20.0, 20.0, body.w, body.h)));
    run.host.addSubview(&rb);
    let (c, got_c, at_c) = watch(&clean);
    let rc = c.make_view(body.size());
    rc.setFrame(cgr(Rect::new(20.0, 20.0, body.w, body.h)));
    run.host.addSubview(&rc);
    let scripts = (b.page_scripts_on(), c.page_scripts_on());
    // Outcome-driven wait in place of the fixed 3 s sample: done once both pages have an outcome and neither has had a
    // new one for SETTLE s (a later outcome may add failures; the last one is judged, as before), or at LIMIT s. A page
    // with no outcome by then still fails every check that needs one.
    const LIMIT: f64 = 10.0;
    const SETTLE: f64 = 0.5;
    const OLD_SAMPLE: f64 = 3.0;
    let started = std::time::Instant::now();
    let (wb, wc) = (at_b.clone(), at_c.clone());
    let ready = Rc::new(move || {
        let now = started.elapsed().as_secs_f64();
        let (lb, lc) = (wb.borrow().last().copied(), wc.borrow().last().copied());
        // `at_*` count from each viewer's own start, a few ms before `started`; the quiet time uses the newer of the two.
        let quiet = |l: Option<f64>| l.is_some_and(|l| now - l >= SETTLE);
        quiet(lb) && quiet(lc)
    });
    wait_until(started, LIMIT, ready, Box::new(move || {
        let waited = started.elapsed().as_secs_f64();
        let timing = |at: &Rc<RefCell<Vec<f64>>>| match at.borrow().first() {
            Some(&t) => format!("first outcome {t:.2} s ({} within the old {OLD_SAMPLE:.0} s sample), {} outcome(s), last {:.2} s",
                if t <= OLD_SAMPLE { "yes" } else { "no" }, at.borrow().len(), at.borrow().last().copied().unwrap_or(t)),
            None => format!("no outcome in {LIMIT:.0} s"),
        };
        let (tb, tc) = (timing(&at_b), timing(&at_c));
        lines.push(format!("viewer-load timing: broken page {tb}; clean page {tc}; waited {waited:.2} s"));
        let ob = got_b.borrow().last().cloned();
        let oc = got_c.borrow().last().cloned();
        let names = ob.as_ref().map(|o| o.failed.iter().map(|u| u.rsplit('/').next().unwrap_or("").to_owned()).collect::<Vec<_>>()).unwrap_or_default();
        let mut check = |name: &str, ok: bool, detail: String| lines.push(format!("viewer-load {}: {name} {detail}", if ok { "PASS" } else { "FAIL" }));
        check("its pages are in the lab's report folder, their scripts on", scripts == (Some(true), Some(true)), format!("{scripts:?}"));
        check("a broken page loads and names its missing picture", ob.as_ref().is_some_and(|o| o.ok && o.kind == "html") && names.iter().any(|n| n == "missing.png"), format!("{ob:?} [{tb}]"));
        check("a sound outside the page's folder is named", names.iter().any(|n| n == "a.mp3"), format!("{names:?} [{tb}]"));
        check("its script error is counted", ob.as_ref().is_some_and(|o| o.js_errors >= 1), format!("[{tb}]"));
        check("a clean page reports loaded with nothing failed", oc.as_ref().is_some_and(|o| o.ok && o.failed.is_empty() && o.js_errors == 0), format!("{oc:?} [{tc}]"));
        b.teardown();
        c.teardown();
        let _ = std::fs::remove_dir_all(&dir);
        done(lines);
    }));
}

/// Calls `then` once `ready` holds or `limit` s after `start`, checking every 0.1 s on the main run loop.
fn wait_until(start: std::time::Instant, limit: f64, ready: Rc<dyn Fn() -> bool>, then: Box<dyn FnOnce()>) {
    if ready() || start.elapsed().as_secs_f64() >= limit {
        then();
        return;
    }
    sys::after(0.1, move || wait_until(start, limit, ready, then));
}
// ---- end load report ----

// ---- paint check (bug notes 2026-12-15T00-36-27, 00-44-34; `model::viewer_paint`) ----
/// In real WebKit, outside every report folder (page scripts off, as the Jarvis progress report was on 15 Dec 00:35):
/// a page whose body a script builds is reported blank with the scripts reason and shows the recovery over it; an empty
/// page is blank as empty; a static page is drawn, with WebKit's pixels as proof. The same script-built page in the
/// lab's report folder runs its script and is drawn. A hidden page judged blank (review 15 Dec) is first blank, then,
/// once the lab shows its content by a DOM change from a script world of its own, drawn and ok with the note gone
/// (`viewer-paint` lines). VM run 15 Dec: a CSS fade never ran in the offscreen window (WebKit suspends animations in
/// a view never on screen), so the late content comes from a change the lab makes, not from a timer. The blank viewer
/// is saved as `paint-blank.png` to look at.
fn paint_check(run: Rc<Run>, done: Box<dyn FnOnce(Vec<String>)>) {
    use crate::model::viewer_loaded::Outcome;
    use crate::model::viewer_paint as paint;
    let (dir, trusted_dir) = (run.untrusted.join("paint"), run.trusted.join("paint"));
    for d in [&dir, &trusted_dir] {
        let _ = std::fs::remove_dir_all(d);
        let _ = std::fs::create_dir_all(d);
    }
    const SCRIPTED: &str = "<!doctype html><html><body><main id=\"app\"></main><script>document.getElementById('app').innerHTML='<h1>Jarvis progress</h1><p>Built by a script.</p>'</script></body></html>";
    // (name, folder is the lab's report folder, page)
    let pages = [
        ("scripted", false, SCRIPTED),
        ("empty", false, "<!doctype html><html><body></body></html>"),
        ("static", false, "<!doctype html><html><body><h1>Static report</h1><p>Drawn without scripts.</p></body></html>"),
        // Hidden until the lab adds `shown` (`LATE_CHANGE`), long after both looks: only the late-paint watch recovers it.
        ("late", false, "<!doctype html><html><head><style>main{opacity:0}main.shown{opacity:1}</style></head><body><main><h1>Late report</h1><p>Shown by a later change.</p></main></body></html>"),
        ("scripted-trusted", true, SCRIPTED),
    ];
    for s in run.host.subviews().iter() {
        s.removeFromSuperview();
    }
    type Seen = Rc<RefCell<Vec<Outcome>>>;
    let mut views: Vec<(&'static str, bool, Rc<FileViewer>, Seen)> = vec![];
    for (i, (name, in_trusted, html)) in pages.iter().enumerate() {
        let page = (if *in_trusted { &trusted_dir } else { &dir }).join(format!("{name}.html"));
        let _ = std::fs::write(&page, html);
        let v = FileViewer::new(&page.to_string_lossy(), vec![]);
        let got: Seen = Rc::default();
        let (g, w) = (got.clone(), Rc::downgrade(&v));
        v.set_on_loaded(Rc::new(move || if let Some(o) = w.upgrade().and_then(|m| m.load_outcome()) { g.borrow_mut().push(o) }));
        let body = FileViewer::body_rect(Size::new(560.0, 360.0));
        let root = v.make_view(body.size());
        // Three a row: the host is 1800 wide.
        root.setFrame(cgr(Rect::new(20.0 + 580.0 * (i % 3) as f64, 20.0 + (body.h + 20.0) * (i / 3) as f64, body.w, body.h)));
        run.host.addSubview(&root);
        views.push((*name, *in_trusted, v, got));
    }
    let views = Rc::new(views);
    let lines: Rc<RefCell<Vec<String>>> = Rc::default();
    let check = {
        let lines = lines.clone();
        Rc::new(move |name: &str, ok: bool, detail: String| lines.borrow_mut().push(format!("viewer-paint {}: {name} {detail}", if ok { "PASS" } else { "FAIL" })))
    };
    // The trust each page really got, before anything about paint is judged.
    let trust: Vec<_> = views.iter().map(|v| (v.0, v.1, v.2.page_scripts_on())).collect();
    check(
        "the script-off pages are under no report folder and the trusted page is in the lab's",
        trust.iter().all(|(_, in_trusted, on)| *on == Some(*in_trusted)),
        format!("{trust:?}"),
    );
    let (views2, check2) = (views.clone(), check.clone());
    sys::after(paint::GIVE_UP + 0.8, move || {
        let (views, check) = (views2, check2);
        // (viewer, last outcome reported, whether any report ever said ok)
        let last = |n: &str| views.iter().find(|v| v.0 == n).map(|v| (v.2.clone(), v.3.borrow().last().cloned(), v.3.borrow().iter().any(|o| o.ok)));
        let body = FileViewer::body_rect(Size::new(560.0, 360.0));
        if let Some((v, o, any_ok)) = last("scripted") {
            check("a script-built page outside the report folders is reported blank, not loaded",
                o.as_ref().is_some_and(|o| !o.ok && o.blank.as_deref() == Some(paint::BLANK_SCRIPTED)), format!("{o:?}"));
            check("no \"loaded\" report ever went out for it", !any_ok, String::new());
            check("the recovery is shown over it", v.blank_shown(), String::new());
            let png = run.out.join("paint-blank.png");
            let saved = v.snapshot(body.size()).is_some_and(|img| draw::write_png(&img, &png));
            check("the blank viewer is saved to look at", saved, png.display().to_string());
        }
        if let Some((v, o, _)) = last("empty") {
            check("an empty page is blank as empty", o.as_ref().is_some_and(|o| !o.ok && o.blank.as_deref() == Some(paint::BLANK_EMPTY)), format!("{o:?}"));
            check("its recovery is shown", v.blank_shown(), String::new());
        }
        if let Some((v, o, _)) = last("static") {
            check("a static page is drawn, with WebKit's pixels as proof", o.as_ref().is_some_and(|o| o.ok && o.blank.is_none() && o.painted == Some(true)), format!("{o:?}"));
            check("no recovery covers a drawn page", !v.blank_shown(), String::new());
        }
        if let Some((v, o, _)) = last("scripted-trusted") {
            check("the same script-built page in the lab's report folder runs its script and is drawn", o.as_ref().is_some_and(|o| o.ok && o.blank.is_none()), format!("{o:?}"));
            check("no recovery covers it", !v.blank_shown(), String::new());
        }
        let Some((late, late_seen)) = views.iter().find(|v| v.0 == "late").map(|v| (v.2.clone(), v.3.clone())) else {
            check("the late page was opened", false, String::new());
            return finish_paint(&views, &dir, &trusted_dir, &lines, done);
        };
        let blank_first = late_seen.borrow().iter().any(|o| !o.ok && o.blank.as_deref() == Some(paint::BLANK_EMPTY));
        check("a page hidden at both looks is first reported blank", blank_first, format!("{:?}", late_seen.borrow().last()));
        check("no \"loaded\" report went out for it before it changed", !late_seen.borrow().iter().any(|o| o.ok), String::new());
        let (late2, seen2, views2, check2, lines2) = (late.clone(), late_seen.clone(), views.clone(), check.clone(), lines.clone());
        late.paint_watch_armed(move |armed| {
            check2("the late-paint watch is armed over it", armed, String::new());
            let (late, check) = (late2.clone(), check2.clone());
            late2.lab_change_page(LATE_CHANGE, move |changed| {
                check("the lab shows its content by a DOM change, page scripts still off", changed == Some(serde_json::json!({"shown": true})), format!("{changed:?}"));
                let seen = seen2.clone();
                let drawn: Rc<dyn Fn() -> bool> = Rc::new(move || seen.borrow().last().is_some_and(|o| o.ok && o.blank.is_none()));
                let late3 = late.clone();
                wait_for(drawn, 0.25, LATE_WAIT, 0.0, Box::new(move |got, waited| {
                    let o = seen2.borrow().last().cloned();
                    check("once it paints it is reported drawn and ok", got, format!("after {waited:.2} s {o:?}"));
                    check("the note is gone from the page that painted late", !late3.blank_shown(), String::new());
                    let check = check.clone();
                    late3.paint_watch_armed(move |armed| {
                        check("its watch posted once and stopped", !armed, String::new());
                        finish_paint(&views2, &dir, &trusted_dir, &lines2, done);
                    });
                }));
            });
        });
    });
}

/// The lab's change to the late page: what a page's own fade-in script would do, made from the lab's script world.
const LATE_CHANGE: &str = "document.querySelector('main').classList.add('shown');JSON.stringify({shown:document.querySelector('main').classList.contains('shown')})";
/// How long the late page may take to be reported drawn after the change: the watch's 0.3 s settle, then its look,
/// with room for WebKit's timer throttling in a view never on screen (about 1 s steps).
const LATE_WAIT: f64 = 10.0;

/// Lab only: `then(true, waited)` once `cond` holds, looking every `step` s; `then(false, waited)` after `limit` s.
fn wait_for(cond: Rc<dyn Fn() -> bool>, step: f64, limit: f64, waited: f64, then: Box<dyn FnOnce(bool, f64)>) {
    if cond() {
        return then(true, waited);
    }
    if waited >= limit {
        return then(false, waited);
    }
    sys::after(step, move || wait_for(cond, step, limit, waited + step, then));
}

fn finish_paint(views: &[(&'static str, bool, Rc<FileViewer>, Rc<RefCell<Vec<crate::model::viewer_loaded::Outcome>>>)], dir: &std::path::Path, trusted_dir: &std::path::Path, lines: &Rc<RefCell<Vec<String>>>, done: Box<dyn FnOnce(Vec<String>)>) {
    for (_, _, v, _) in views {
        v.teardown();
    }
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(trusted_dir);
    done(std::mem::take(&mut *lines.borrow_mut()));
}
// ---- end paint check ----

fn events_check(run: Rc<Run>, done: Box<dyn FnOnce(Vec<String>)>) {
    let lines: Rc<RefCell<Vec<String>>> = Rc::default();
    let check = {
        let lines = lines.clone();
        move |name: &str, ok: bool, detail: String| {
            lines.borrow_mut().push(format!("viewer-events {}: {name} {detail}", if ok { "PASS" } else { "FAIL" }));
        }
    };
    if !super::viewer_audio::muted_by_env() {
        check("skipped: needs FI_MUTE=1", true, String::new());
        let out = lines.borrow().clone();
        return done(out);
    }
    let v = FileViewer::new(&run.fixtures.join("plan.md").to_string_lossy(), plan_actions());
    let sent: Rc<RefCell<Option<String>>> = Rc::default();
    let s2 = sent.clone();
    v.set_on_action(Box::new(move |a| { *s2.borrow_mut() = Some(a.action); true }));
    let body = FileViewer::body_rect(v.island_size(SCREEN));
    for s in run.host.subviews().iter() {
        s.removeFromSuperview();
    }
    let root = v.make_view(body.size());
    root.setFrame(cgr(Rect::new(20.0, 20.0, body.w, body.h)));
    run.host.addSubview(&root);
    check("viewer shows its text in a scroll view", v.has_scroll_view() && v.has_text(), String::new());
    let Some(row) = v.action_row() else {
        check("viewer shows its proposed actions", false, String::new());
        let out = lines.borrow().clone();
        return done(out);
    };
    let b0 = row.button_frame(0).unwrap_or_default();
    let p = row.to_window(crate::model::geometry::Point::new(b0.mid_x(), b0.mid_y()));
    press(&run, p);
    check("an action asks before it sends", row.is_confirming() && sent.borrow().is_none(), String::new());
    let (c2, run2) = (check.clone(), run.clone());
    sys::after(0.45, move || {
        press(&run2, p);
        c2("a second click on it sends", sent.borrow().as_deref() == Some("do-all") && !row.is_confirming(), format!("{:?}", sent.borrow()));
        c2("the choice shows", row.chosen().as_deref() == Some("do-all"), String::new());
        v.teardown();
        // Audio.
        let a = FileViewer::new(&run2.fixtures.join("melody.m4a").to_string_lossy(), vec![]);
        let body = FileViewer::body_rect(a.island_size(SCREEN));
        for s in run2.host.subviews().iter() {
            s.removeFromSuperview();
        }
        let root = a.make_view(body.size());
        root.setFrame(cgr(Rect::new(20.0, 20.0, body.w, body.h)));
        run2.host.addSubview(&root);
        let (c3, run3) = (c2.clone(), run2.clone());
        sys::after(0.8, move || {
            let Some(p) = a.audio_player() else {
                c3("audio viewer shows its player", false, String::new());
                let out = lines.borrow().clone();
                return done(out);
            };
            c3("the player is muted (FI_MUTE)", p.is_muted(), String::new());
            c3("the waveform is read", p.has_peaks(), String::new());
            press(&run3, p.button_centre_in_window());
            c3("audio plays on a click", p.is_playing(), String::new());
            press(&run3, p.wave_point_in_window(0.5));
            let c4 = c3.clone();
            sys::after(0.15, move || {
                let s = p.seconds();
                c4("a click on the waveform scrubs to the middle", (s - 3.03) > -0.1 && (s - 3.03) < 0.4, format!("{s:.2} s"));
                a.pause();
                c4("closing pauses it", !p.is_playing(), String::new());
                a.teardown();
                let out = lines.borrow().clone();
                done(out);
            });
        });
    });
}
