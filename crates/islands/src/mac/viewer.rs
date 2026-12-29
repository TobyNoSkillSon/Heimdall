//! The viewer island's content: any file, rendered by type (`ViewerKind`): markdown rendered,
//! text and code monospaced with light colouring, images, PDF (every page, scrolling), audio (a player with a
//! waveform), video (AVPlayerView), HTML (WebKit), anything else through QuickLook; proposed-action buttons on top.
//! The size is known at once from cheap header reads; heavy loads (big text, PDF pages, waveforms) run off the main
//! thread.
//!
//! Viewer refresh (night 23 Oct, as Swift 9c9332a): a viewer remembers the file it loaded (`Stamp`: inode, size,
//! modification time in ns) and is stale when the file no longer matches. The watch is not here: the controller
//! watches the open viewer's file (`mac::filewatch`) and on a change, or on a new view of the same path, rebuilds a stale viewer: it reads
//! `scroll_offset`, tears the old one down, makes a new one with `set_restore_offset`, and reopens it. The restore is
//! applied once the content has a height (after layout, after async text, after the PDF document arrives), clamped
//! to the new length.
//!
//! WebKit, PDFKit, AVKit and QuickLookUI have no objc2 crates here: they are called through `msg_send!` on their
//! runtime classes and linked below.
#![allow(unused_unsafe)]

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{define_class, msg_send, AllocAnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, Message};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSBezierPath, NSBitmapImageRep, NSEvent, NSGraphicsContext, NSImage, NSImageView, NSLineBreakMode,
    NSScrollView, NSTextField, NSTextView, NSView,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::CGImage;
use objc2_foundation::{NSAttributedString, NSDictionary, NSNumber, NSString, NSURL};
use objc2_quartz_core::{CALayer, CATextLayer};

use super::confirm;
use super::draw::{self, Cf, Image, Ref};
use super::look::{self, any, cgr, ns};
use super::sys::{self, Work1};
use super::viewer_audio::{self, AudioPlayerView};
use super::viewer_text;
use crate::model::geometry::{Point, Rect, Size};
use crate::model::page_pinch;
use crate::model::viewer_loaded::{Outcome, HANDLER, LOAD_SCRIPT};
use crate::model::viewer_paint::{self as paint, Paint, Settle};
use crate::model::zoom::{self, Range};
use crate::model::{ViewerAction, ViewerKind};

#[link(name = "WebKit", kind = "framework")]
extern "C" {}
#[link(name = "PDFKit", kind = "framework")]
extern "C" {
    static PDFViewScaleChangedNotification: &'static NSString;
}
#[link(name = "AVKit", kind = "framework")]
extern "C" {}
#[link(name = "Quartz", kind = "framework")]
extern "C" {}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPDFDocumentCreateWithURL(url: Ref) -> Ref;
    fn CGPDFDocumentGetNumberOfPages(doc: Ref) -> usize;
    fn CGPDFDocumentGetPage(doc: Ref, n: usize) -> Ref;
    fn CGPDFPageGetBoxRect(page: Ref, b: i32) -> CGRect;
    fn CGPDFPageGetRotationAngle(page: Ref) -> i32;
    fn CGContextDrawPDFPage(c: Ref, page: Ref);
    fn CGContextSaveGState(c: Ref);
    fn CGContextRestoreGState(c: Ref);
    fn CGContextClipToRect(c: Ref, r: CGRect);
    fn CGContextSetFillColorWithColor(c: Ref, color: Ref);
    fn CGContextFillRect(c: Ref, r: CGRect);
    fn CGContextTranslateCTM(c: Ref, tx: f64, ty: f64);
    fn CGContextScaleCTM(c: Ref, sx: f64, sy: f64);
    fn CGContextDrawImage(c: Ref, r: CGRect, img: Ref);
    fn CGImageRetain(img: Ref) -> Ref;
}

const CROP_BOX: i32 = 1;
pub const PDF_INSET: f64 = 6.0;
pub const PDF_GAP: f64 = 10.0;
pub const ACTION_H: f64 = 34.0;
pub const ACTION_GAP: f64 = 8.0;

/// A value carried to another thread and back to the main thread without being touched there (Rc handles, views,
/// results made on a worker). It opens only with a `MainThreadMarker`; dropped off the main thread (a worker that
/// panicked before handing it back) it is leaked rather than released there.
pub struct MainOnly<T>(std::mem::ManuallyDrop<T>);
// SAFETY: the value is reachable only through `into_inner`, which needs the main thread, and is never dropped
// elsewhere (see `Drop`).
unsafe impl<T> Send for MainOnly<T> {}

impl<T> MainOnly<T> {
    /// # Safety
    /// The caller moves the value to another thread only to bring it back to the main thread unopened.
    pub unsafe fn new(v: T) -> MainOnly<T> {
        MainOnly(std::mem::ManuallyDrop::new(v))
    }

    pub fn into_inner(self, _mtm: MainThreadMarker) -> T {
        let mut me = std::mem::ManuallyDrop::new(self);
        // SAFETY: taken once; `me` is never dropped, so the value is not dropped twice.
        unsafe { std::mem::ManuallyDrop::take(&mut me.0) }
    }
}

impl<T> Drop for MainOnly<T> {
    fn drop(&mut self) {
        if MainThreadMarker::new().is_some() {
            // SAFETY: dropped once, on the main thread.
            unsafe { std::mem::ManuallyDrop::drop(&mut self.0) }
        }
    }
}

fn mtm() -> MainThreadMarker {
    MainThreadMarker::new().expect("the viewer runs on the main thread")
}

fn class(name: &std::ffi::CStr) -> Option<&'static AnyClass> {
    AnyClass::get(name)
}

/// A pinch over a PDF (Toby, 24 Nov 00:51: "as much as I want"): every event scales it by `1 + delta` within its
/// scale range (`apply_pdf_zoom` sets it to half to 8× its fit), and the page point under the event stays under it.
/// PDFView's own pinch (its inner scroll view's) anchored at the pointer it tracks, not the event's point; the panel
/// hands the event here first (`pinch`).
fn pdf_magnify(view: &NSView, e: &NSEvent) {
    unsafe {
        let s: f64 = msg_send![view, scaleFactor];
        let (lo, hi): (f64, f64) = (msg_send![view, minScaleFactor], msg_send![view, maxScaleFactor]);
        let to = zoom::pinch_step(s, e.magnification(), Range { min: lo.min(hi), max: hi.max(lo) });
        if (to - s).abs() < 1e-9 || s <= 0.0 {
            return;
        }
        let at = view.convertPoint_fromView(e.locationInWindow(), None);
        let page: Option<Retained<AnyObject>> = msg_send![view, pageForPoint: at, nearest: true];
        let on_page: Option<CGPoint> = page.as_ref().map(|pg| msg_send![view, convertPoint: at, toPage: &**pg]);
        let _: () = msg_send![view, setAutoScales: false];
        let _: () = msg_send![view, setScaleFactor: to];
        let (Some(pg), Some(pp)) = (page, on_page) else { return };
        let doc: Option<Retained<NSView>> = msg_send![view, documentView];
        let Some(doc) = doc else { return };
        let Some(sv) = doc.enclosingScrollView() else { return };
        // Where that page point is now and where the fingers are, in the document: scroll by the difference.
        let now: CGPoint = msg_send![view, convertPoint: pp, fromPage: &*pg];
        let (a, b) = (doc.convertPoint_fromView(now, Some(view)), doc.convertPoint_fromView(at, Some(view)));
        let clip = sv.contentView();
        let o = clip.bounds().origin;
        let to_origin = clip.constrainBoundsRect(CGRect::new(CGPoint::new(o.x + a.x - b.x, o.y + a.y - b.y), clip.bounds().size)).origin;
        clip.scrollToPoint(to_origin);
        sv.reflectScrolledClipView(&clip);
    }
}

fn file_url(p: &Path) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&ns(&p.to_string_lossy()))
}

/// The viewer's file: `file://` URLs and `~` accepted, `.` and `..` resolved (`ViewerKind.url(for:)`).
pub fn viewer_path(raw: &str) -> PathBuf {
    let u: Option<Retained<NSURL>> = if raw.starts_with("file://") {
        NSURL::URLWithString(&ns(raw))
    } else {
        let expanded = ns(raw).stringByExpandingTildeInPath();
        Some(NSURL::fileURLWithPath(&expanded))
    };
    // `URL.standardizedFileURL`: `URLByStandardizingPath` for file URLs (also drops a leading /private).
    let p = u.and_then(|u| if u.isFileURL() { u.URLByStandardizingPath() } else { u.standardizedURL() }).and_then(|u| u.path());
    p.map(|p| PathBuf::from(p.to_string())).unwrap_or_else(|| PathBuf::from(raw))
}

/// A file's identity and version as `stat` sees it: a rename-replace changes the inode, an
/// in-place write the size or modification time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub ino: u64,
    pub size: i64,
    pub mtime_ns: i64,
}

pub fn stamp(p: &Path) -> Option<Stamp> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(p).ok()?;
    Some(Stamp { ino: m.ino(), size: m.size() as i64, mtime_ns: m.mtime() * 1_000_000_000 + m.mtime_nsec() })
}

// MARK: Views

pub struct RootIvars {
    /// ⌘+ / ⌘− / ⌘0 (the viewer's zoom): true when taken.
    on_key: RefCell<Option<Rc<dyn Fn(&NSEvent) -> bool>>>,
    /// ⌘-scroll over the viewer (`command_scroll`), with the point in window coordinates: true when taken.
    on_zoom_scroll: RefCell<Option<Rc<dyn Fn(&NSEvent, CGPoint) -> bool>>>,
    /// A trackpad pinch over the viewer (`pinch`), before the view under it: true when taken.
    on_pinch: RefCell<Option<Rc<dyn Fn(&NSEvent) -> bool>>>,
}

define_class!(
    /// The viewer's root: y runs down. Key equivalents reach it while its panel is key, whatever holds the focus.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "FIViewerRoot"]
    #[ivars = RootIvars]
    pub struct ViewerRootView;

    impl ViewerRootView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, e: &NSEvent) -> bool {
            let f = self.ivars().on_key.borrow().clone();
            if f.is_some_and(|f| f(e)) {
                true
            } else if let Some(action) = edit_key(e) {
                // No main menu, no Edit menu: ⌘C and ⌘A go down the key panel's responder chain from here
                // (bug note 2026-11-05T03-17-56).
                let mtm = MainThreadMarker::from(self);
                let sel = objc2::runtime::Sel::register(&std::ffi::CString::new(action).unwrap());
                unsafe { objc2_app_kit::NSApplication::sharedApplication(mtm).sendAction_to_from(sel, None, Some(self)) }
            } else {
                unsafe { msg_send![super(self), performKeyEquivalent: e] }
            }
        }
    }
);

define_class!(
    /// A plain flipped view (the "Not found" message, the renders' host).
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "FIViewerFlipped"]
    pub struct FlippedView;

    impl FlippedView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
    }
);

pub struct PictureIvars {
    /// A double-click at a point (document coordinates).
    on_double: RefCell<Option<Rc<dyn Fn(CGPoint)>>>,
}

define_class!(
    /// A picture's document (bug note 2026-11-10T10-52-07): y runs down, so a tall picture opens at its top; it takes
    /// the clicks over the picture, a double-click zooms, a single click goes on as before.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "FIViewerPictureDoc"]
    #[ivars = PictureIvars]
    pub struct PictureDoc;

    impl PictureDoc {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(hitTest:))]
        fn hit_test(&self, p: CGPoint) -> *mut NSView {
            let r: *mut NSView = unsafe { msg_send![super(self), hitTest: p] };
            if r.is_null() {
                r
            } else {
                self as *const Self as *mut NSView
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, e: &NSEvent) {
            if e.clickCount() == 2 {
                let f = self.ivars().on_double.borrow().clone();
                if let Some(f) = f {
                    f(self.convertPoint_fromView(e.locationInWindow(), None));
                    return;
                }
            }
            unsafe { msg_send![super(self), mouseDown: e] }
        }
    }
);

impl PictureDoc {
    pub fn new(frame: CGRect) -> Retained<PictureDoc> {
        let this = Self::alloc(mtm()).set_ivars(PictureIvars { on_double: RefCell::new(None) });
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }
}

define_class!(
    /// A picture's clip view: zoomed out below the view, the picture sits in its middle instead of its corner.
    #[unsafe(super(objc2_app_kit::NSClipView, NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "FIViewerCenteringClip"]
    pub struct CenteringClip;

    impl CenteringClip {
        #[unsafe(method(constrainBoundsRect:))]
        fn constrain_bounds_rect(&self, proposed: CGRect) -> CGRect {
            let mut r: CGRect = unsafe { msg_send![super(self), constrainBoundsRect: proposed] };
            if let Some(doc) = self.documentView() {
                let f = doc.frame();
                if r.size.width > f.size.width {
                    r.origin.x = (f.size.width - r.size.width) / 2.0;
                }
                if r.size.height > f.size.height {
                    r.origin.y = (f.size.height - r.size.height) / 2.0;
                }
            }
            r
        }
    }
);

impl CenteringClip {
    pub fn new(frame: CGRect) -> Retained<CenteringClip> {
        unsafe { msg_send![Self::alloc(mtm()), initWithFrame: frame] }
    }
}

pub struct PinchIvars {
    /// The fingers lifted (a pinch's end): the viewer reads the zoom back.
    on_end: RefCell<Option<Rc<dyn Fn()>>>,
}

define_class!(
    /// A text's or picture's scroll view whose pinch follows the fingers (Toby, 24 Nov 00:51: "zoom in and zoom out by
    /// moving my fingers on the trackpad ... as much as I want"): every magnify event scales it by `1 + delta` about
    /// the event's own point, within its range, as it comes. AppKit's live magnify anchored at the pointer it tracks
    /// rather than the event's point and stretched past the range only to spring back.
    #[unsafe(super(NSScrollView, NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "FIViewerPinchScroll"]
    #[ivars = PinchIvars]
    pub struct PinchScroll;

    impl PinchScroll {
        #[unsafe(method(magnifyWithEvent:))]
        fn magnify_with_event(&self, e: &NSEvent) {
            if !self.allowsMagnification() {
                return unsafe { msg_send![super(self), magnifyWithEvent: e] };
            }
            let m = self.magnification();
            let r = Range { min: self.minMagnification(), max: self.maxMagnification() };
            let to = zoom::pinch_step(m, e.magnification(), r);
            if (to - m).abs() > 1e-9 {
                let at = self.contentView().convertPoint_fromView(e.locationInWindow(), None);
                self.setMagnification_centeredAtPoint(to, at);
            }
            let phase = e.phase();
            if phase.contains(objc2_app_kit::NSEventPhase::Ended) || phase.contains(objc2_app_kit::NSEventPhase::Cancelled) {
                let f = self.ivars().on_end.borrow().clone();
                if let Some(f) = f {
                    f();
                }
            }
        }
    }
);

impl PinchScroll {
    pub fn new(on_end: Rc<dyn Fn()>) -> Retained<NSScrollView> {
        let this = Self::alloc(mtm()).set_ivars(PinchIvars { on_end: RefCell::new(Some(on_end)) });
        let sv: Retained<PinchScroll> = unsafe { msg_send![super(this), init] };
        Retained::into_super(sv)
    }
}

/// The open viewer under a window point (`p` in window coordinates), if any.
fn viewer_root_at(window: &objc2_app_kit::NSWindow, p: CGPoint) -> Option<Retained<ViewerRootView>> {
    let content = window.contentView()?;
    let q = match unsafe { content.superview() } {
        Some(s) => s.convertPoint_fromView(p, None),
        None => p,
    };
    let mut v: Option<Retained<NSView>> = content.hitTest(q);
    while let Some(view) = v {
        if view.downcast_ref::<ViewerRootView>().is_some() {
            // SAFETY: just checked its class.
            return Some(unsafe { Retained::cast_unchecked(view) });
        }
        v = unsafe { view.superview() };
    }
    None
}

/// A trackpad pinch in an island's window: over an open viewer whose content would anchor it at the tracked pointer
/// (a PDF), the viewer takes it first. True when taken. Called from the panel's `sendEvent:`.
pub fn pinch(window: &objc2_app_kit::NSWindow, e: &NSEvent) -> bool {
    if e.r#type() != objc2_app_kit::NSEventType::Magnify {
        return false;
    }
    let Some(root) = viewer_root_at(window, e.locationInWindow()) else { return false };
    let hook = root.ivars().on_pinch.borrow().clone();
    hook.is_some_and(|h| h(e))
}

/// ⌘-scroll in an island's window (bug note 2026-11-10T10-52-07): over an open viewer it zooms, before any view
/// under it (a scroll view, PDFView, WebKit) takes it as a scroll. True when a viewer took it. Called from the
/// panel's `sendEvent:`, so the island's own scrolling never sees it.
pub fn command_scroll(window: &objc2_app_kit::NSWindow, e: &NSEvent) -> bool {
    use objc2_app_kit::{NSEventModifierFlags as F, NSEventType};
    if e.r#type() != NSEventType::ScrollWheel {
        return false;
    }
    let f = e.modifierFlags();
    if !f.contains(F::Command) || f.contains(F::Control) || f.contains(F::Option) {
        return false;
    }
    let Some(content) = window.contentView() else { return false };
    // An event made for another window (or none) carries a screen point.
    let p = match e.window(MainThreadMarker::from(window)) {
        Some(w) if std::ptr::eq(&*w, window) => e.locationInWindow(),
        _ => window.convertPointFromScreen(e.locationInWindow()),
    };
    let q = match unsafe { content.superview() } {
        Some(s) => s.convertPoint_fromView(p, None),
        None => p,
    };
    let mut v: Option<Retained<NSView>> = content.hitTest(q);
    while let Some(view) = v {
        if let Some(root) = view.downcast_ref::<ViewerRootView>() {
            let hook = root.ivars().on_zoom_scroll.borrow().clone();
            return hook.is_some_and(|h| h(e, p));
        }
        v = unsafe { view.superview() };
    }
    false
}

/// The editing action a key equivalent means in the viewer (`viewer_edit::edit_action`).
fn edit_key(e: &NSEvent) -> Option<&'static str> {
    let chars = e.charactersIgnoringModifiers().map(|s| s.to_string()).unwrap_or_default();
    let f = e.modifierFlags();
    let other = f.contains(objc2_app_kit::NSEventModifierFlags::Control) || f.contains(objc2_app_kit::NSEventModifierFlags::Option);
    super::viewer_edit::edit_action(&chars, f.contains(objc2_app_kit::NSEventModifierFlags::Command), other)
}

impl ViewerRootView {
    pub fn new(frame: CGRect) -> Retained<ViewerRootView> {
        let this = Self::alloc(mtm()).set_ivars(RootIvars { on_key: RefCell::new(None), on_zoom_scroll: RefCell::new(None), on_pinch: RefCell::new(None) });
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }
}

impl FlippedView {
    pub fn new(frame: CGRect) -> Retained<FlippedView> {
        unsafe { msg_send![Self::alloc(mtm()), initWithFrame: frame] }
    }
}

define_class!(
    /// The note over a blank page (`FileViewer::show_blank`): drawn, never hit, so clicks, scrolls and the pointer go
    /// to the page under it (review 15 Dec).
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "FIViewerBlankNote"]
    pub struct BlankNote;

    impl BlankNote {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(hitTest:))]
        fn hit_test(&self, _p: CGPoint) -> *mut NSView {
            std::ptr::null_mut()
        }
    }
);

impl BlankNote {
    pub fn new(frame: CGRect) -> Retained<BlankNote> {
        unsafe { msg_send![Self::alloc(mtm()), initWithFrame: frame] }
    }
}

/// The viewer's web content rules: every load over the network is blocked (WebKit's filters take no alternation,
/// so one rule per scheme; `^[a-z]+://` would block files too).
pub const OFFLINE_RULES: &str = r#"[{"trigger":{"url-filter":"^https?://"},"action":{"type":"block"}},{"trigger":{"url-filter":"^wss?://"},"action":{"type":"block"}},{"trigger":{"url-filter":"^ftp://"},"action":{"type":"block"}}]"#;

/// Report folders whose pages may show remote pictures and video, besides the islands folder's docs: Heimdall passes
/// its report folders (`supervisor.rs`), `:`-separated absolute paths.
pub const WEB_ROOTS_ENV: &str = "FLOATING_ISLANDS_WEB_ROOTS";

/// Only the generated tracker itself gets a Refresh control. Never grant the
/// whole Journal script access or let a linked file inherit the tracker path.
fn tracker_page(page: &Path, root: Option<&Path>) -> bool {
    let Some(root) = root.filter(|r| r.is_absolute() && r.parent().is_some()) else { return false };
    let Ok(root) = root.canonicalize() else { return false };
    let expected = root.join("Journal/Biography/CV/tracker/index.html");
    page.canonicalize().is_ok_and(|real| real == expected)
}

fn is_tracker(page: &Path) -> bool {
    let root = std::env::var_os(READ_ROOT_ENV).map(PathBuf::from);
    tracker_page(page, root.as_deref())
}

/// Imported documents render as static content. The panel store is a
/// separate script origin and never inherits report save privileges.
fn script_access(page:&Path,roots:&[PathBuf],panels:Option<&Path>)->bool {
    let Ok(real)=page.canonicalize() else {return false};
    if roots.iter().filter_map(|r|r.canonicalize().ok()).any(|r|real.starts_with(r)) {return true}
    let Some(store)=panels.and_then(|r|r.canonicalize().ok()) else {return false};
    let Some(parent)=real.parent() else {return false};
    parent.parent()==Some(store.as_path()) && parent.file_name()==real.file_stem() && real.extension().is_some_and(|e|e=="html")
}

/// The pages that may show HTTPS pictures and video: the islands folder's docs (pulled-out replies) and the report
/// folders in `WEB_ROOTS_ENV` (bug note 2026-11-04T00-46-09: a video report showed every video crossed out). A folder
/// that would trust too much is never taken (`trusted_root`).
pub fn web_roots() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let mut roots = vec![crate::model::Paths::root().join("docs")];
    if let Ok(v) = std::env::var(WEB_ROOTS_ENV) {
        roots.extend(v.split(':').map(PathBuf::from));
    }
    roots.retain(|r| trusted_root(r, &home));
    roots
}

/// Whether `root` may be trusted with remote media: an absolute folder that is not `/`, not the home folder or a folder
/// above it, and not a place downloads or scratch files land (Downloads, temporary folders, a `Temp` folder), so a
/// downloaded page never gets a way to send what it reads out (review, 30 Oct).
pub fn trusted_root(root: &Path, home: &Path) -> bool {
    if !root.is_absolute() || root.parent().is_none() {
        return false;
    }
    if home.as_os_str().len() > 1 && home.starts_with(root) {
        return false;
    }
    let scratch = ["/tmp", "/private/tmp", "/private/var", "/var/folders"];
    if scratch.iter().any(|s| root.starts_with(s)) || root.starts_with(home.join("Downloads")) {
        return false;
    }
    !root.components().any(|c| matches!(c.as_os_str().to_str(), Some("Temp" | "tmp" | "Downloads")))
}

/// The viewer's content rules for pages under `trusted` (bug note 2026-11-04T00-46-09). Everything in
/// `OFFLINE_RULES` stays blocked for every page: scripts, fetch and XHR, sockets, frames, pings and plain http. A page
/// under a trusted folder may also load HTTPS pictures and video (`image`, `media`), as a report written there for
/// Toby embeds them; a page anywhere else (Downloads, a temporary folder) stays wholly offline, so a downloaded page
/// still cannot read its folder and send it out (review, 30 Oct). A symlinked root is matched both ways.
pub fn web_rules(trusted: &[PathBuf]) -> String {
    let mut rules: Vec<serde_json::Value> = serde_json::from_str(OFFLINE_RULES).expect("offline rules");
    let mut tops: Vec<String> = Vec::new();
    for root in trusted {
        let canonical = root.canonicalize().ok();
        for r in std::iter::once(root.clone()).chain(canonical) {
            for p in top_url_patterns(&r) {
                if !tops.contains(&p) {
                    tops.push(p);
                }
            }
        }
    }
    if !tops.is_empty() {
        rules.push(serde_json::json!({
            "trigger": {"url-filter": "^https://", "resource-type": ["image", "media"], "if-top-url": tops},
            "action": {"type": "ignore-previous-rules"},
        }));
    }
    serde_json::Value::Array(rules).to_string()
}

/// Content-rule patterns for every page under `root`: its `file://` URL as Foundation writes it (what the viewer
/// loads, `file_url`) and fully percent-encoded (WebKit may encode more), regex characters escaped, ending in `/` so a
/// sibling with a longer name never matches.
pub fn top_url_patterns(root: &Path) -> Vec<String> {
    let mut path = root.to_string_lossy().trim_end_matches('/').to_owned();
    path.push('/');
    let mut strict = String::from("file://");
    for b in path.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'~' | b'.' => strict.push(b as char),
            _ => strict.push_str(&format!("%{b:02X}")),
        }
    }
    let mut out = vec![];
    let foundation = file_url(Path::new(&path)).absoluteString().map(|s| s.to_string());
    for url in foundation.into_iter().chain([strict]) {
        let url = if url.ends_with('/') { url } else { url + "/" };
        let mut p = String::from("^");
        for c in url.chars() {
            if ".*+?^$()[]{}|\\".contains(c) {
                p.push('\\');
            }
            p.push(c);
        }
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// Heimdall's home folder (the Vault), whose local pages may read files anywhere inside it (`read_scope`); Heimdall
/// passes it (`supervisor.rs`). Unset: every page reads only its own folder.
pub const READ_ROOT_ENV: &str = "FLOATING_ISLANDS_READ_ROOT";

/// The folder a local page may read (bug note 2026-11-19T13-05-15: a listening page's players stayed empty because its
/// clips sit in sibling folders of the Vault). A page under `read_root` reads the whole of it, never the disk; a page
/// anywhere else, or in a scratch or download folder even inside it (`trusted_root` on its folder), reads only its own
/// folder, as before. A symlinked root or page is matched both ways.
pub fn read_scope(page: &Path, read_root: Option<&Path>, home: &Path) -> PathBuf {
    let own = page.parent().unwrap_or(Path::new("/")).to_path_buf();
    let Some(root) = read_root.filter(|r| trusted_root(r, home)) else { return own };
    if !trusted_root(&own, home) {
        return own;
    }
    let roots = [Some(root.to_path_buf()), root.canonicalize().ok()];
    let pages = [Some(page.to_path_buf()), page.canonicalize().ok()];
    for r in roots.iter().flatten() {
        if pages.iter().flatten().any(|p| p.starts_with(r)) {
            // The form that holds the page as loaded, so WebKit sees the page inside its read scope.
            return if page.starts_with(r) { r.clone() } else { root.canonicalize().unwrap_or_else(|_| root.to_path_buf()) };
        }
    }
    own
}

// ---- review 20 Nov (S4): a page that reads the Vault sends nothing to the web ----
/// What a local page may reach: the folder it may read, and the content rules it loads under.
#[derive(Clone, Debug, PartialEq)]
pub struct Access {
    pub scope: PathBuf,
    /// The page reads more than its own folder (the Vault): it then loads wholly offline (`OFFLINE_RULES`).
    pub wide: bool,
    pub rules: String,
}

/// A page's reach (review 20 Nov S4). A page under a report folder trusted with HTTPS pictures and video (`web`) reads
/// only its own folder, as before; any other Vault page may read the whole Vault (`read_scope`) and then loads
/// nothing from the web at all, so whatever its scripts read or probe (a Vault `.js` file, a clip's size) has no way
/// out. A page that reads only its own folder keeps `web_rules`.
pub fn page_access(page: &Path, read_root: Option<&Path>, home: &Path, web: &[PathBuf]) -> Access {
    let own = page.parent().unwrap_or(Path::new("/")).to_path_buf();
    let pages = [Some(page.to_path_buf()), page.canonicalize().ok()];
    let under_web = web.iter().flat_map(|r| [Some(r.clone()), r.canonicalize().ok()]).flatten().any(|r| pages.iter().flatten().any(|p| p.starts_with(&r)));
    let scope = if under_web { own.clone() } else { read_scope(page, read_root, home) };
    let wide = scope != own;
    let rules = if wide { OFFLINE_RULES.to_owned() } else { web_rules(web) };
    Access { scope, wide, rules }
}

/// `page_access` for the running viewer: the root from `READ_ROOT_ENV`, the report folders from `web_roots`.
pub fn viewer_access(page: &Path) -> Access {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let root = std::env::var_os(READ_ROOT_ENV).map(PathBuf::from).filter(|r| !r.as_os_str().is_empty());
    page_access(page, root.as_deref(), &home, &web_roots())
}

/// The folder the running viewer lets `page` read (`viewer_access`).
pub fn viewer_read_scope(page: &Path) -> PathBuf {
    viewer_access(page).scope
}

/// A web link in a page that reads the Vault opens in Toby's browser only on his own click (a mouse event being
/// handled now), never on the page's scripted `click()`, which could carry what it read in the link (review 20 Nov S4).
pub fn web_link_opens(wide: bool, clicked: bool, mouse_event_now: bool) -> bool {
    clicked && (!wide || mouse_event_now)
}
// ---- end review 20 Nov (S4) ----

/// A navigation the viewer's page may make: a local file or the blank page, nothing else.
pub fn web_navigation_allowed(url: &str) -> bool {
    url.starts_with("file://") || url == "about:blank" || url.starts_with("about:srcdoc")
}

pub struct WebIvars {
    loaded: RefCell<Option<Box<dyn Fn()>>>,
    /// The page's first load finished: from now on it may not reload itself (`model::viewer_refresh`).
    finished: Cell<bool>,
    /// The app itself reloads the page once (a lab probe, `FileViewer::allow_one_reload`).
    allow_next: Cell<bool>,
    /// The page failed to load: the failing URL (`None`: a navigation cancelled or refused before it showed anything,
    /// no failure), and whether it ended before showing anything (the page shown before, if any, stays) (load report,
    /// night 1120).
    failed: RefCell<Option<Box<dyn Fn(Option<String>, bool)>>>,
    /// The page reads the whole Vault (`Access::wide`, review 20 Nov S4).
    wide: Cell<bool>,
    /// The page's own scripts run (`script_access`); without them a script-built page draws nothing (`viewer_paint`).
    scripts_on: Cell<bool>,
    /// Bumped by each paint check and each new navigation: a late answer about an earlier load is dropped.
    paint_gen: Cell<u64>,
    /// A main-frame navigation started (review 15 Dec): its load report waits for its own paint verdict.
    started: RefCell<Option<Box<dyn Fn()>>>,
    /// The current navigation failed: its report stays not ok, whatever a later look finds.
    nav_failed: Cell<bool>,
    /// Looks the late-paint watch made that still found the page blank (`viewer_paint::watch_settle`).
    rechecks: Cell<u32>,
}

define_class!(
    /// Tells the viewer when a page has loaded (to measure its height).
    #[unsafe(super(objc2_foundation::NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FIViewerWebLoadWatcher"]
    #[ivars = WebIvars]
    pub struct WebLoadWatcher;

    impl WebLoadWatcher {
        #[unsafe(method(webView:didFinishNavigation:))]
        fn did_finish(&self, _web: &AnyObject, _nav: Option<&AnyObject>) {
            self.ivars().finished.set(true);
            if let Some(f) = self.ivars().loaded.borrow().as_ref() {
                f();
            }
        }

        /// Review 15 Dec: a new page (the first, the app's own reload, a link to another file) starts its own paint
        /// check; what was in flight for the previous one is dropped.
        #[unsafe(method(webView:didStartProvisionalNavigation:))]
        fn did_start(&self, _web: &AnyObject, _nav: Option<&AnyObject>) {
            if let Some(f) = self.ivars().started.borrow().as_ref() {
                f();
            }
        }

        // ---- load report (night 1120): a page that did not load says so ----
        #[unsafe(method(webView:didFailNavigation:withError:))]
        fn did_fail(&self, _web: &AnyObject, _nav: Option<&AnyObject>, err: &AnyObject) {
            self.load_failed(err, false);
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn did_fail_provisional(&self, _web: &AnyObject, _nav: Option<&AnyObject>, err: &AnyObject) {
            self.load_failed(err, true);
        }
        // ---- end load report ----

        /// The page stays a local file (review, 30 Oct: a downloaded page could read its folder and send it out): a
        /// navigation to anything but a file is cancelled; a web link Toby clicks opens in his browser instead.
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide(&self, web: &AnyObject, action: &AnyObject, decision: &block2::DynBlock<dyn Fn(isize)>) {
            let (url, kind, page) = unsafe {
                let req: Option<Retained<AnyObject>> = msg_send![action, request];
                let url: Option<Retained<objc2_foundation::NSURL>> = req.and_then(|r| msg_send![&*r, URL]);
                let kind: isize = msg_send![action, navigationType];
                let page: Option<Retained<objc2_foundation::NSURL>> = msg_send![web, URL];
                (url, kind, page)
            };
            let clicked = kind == crate::model::viewer_refresh::NAV_LINK;
            let abs = url.as_ref().and_then(|u| u.absoluteString()).map(|s| s.to_string()).unwrap_or_default();
            let page = page.as_ref().and_then(|u| u.absoluteString()).map(|s| s.to_string()).unwrap_or_default();
            // Night 1116: a loaded page does not reload itself under the user (a timer's `location.reload()`, a meta
            // refresh); the viewer's "updated" mark is the way to a new version.
            let own = crate::model::viewer_refresh::self_navigation_allowed(kind, &abs, &page, self.ivars().finished.get()) || self.ivars().allow_next.replace(false);
            if !own {
                super::island::debug(&format!("viewer: the page's own reload of {abs} refused"));
            }
            let allow = own && web_navigation_allowed(&abs);
            let mouse_now = objc2_app_kit::NSApplication::sharedApplication(mtm()).currentEvent().is_some_and(|e| {
                matches!(e.r#type(), objc2_app_kit::NSEventType::LeftMouseUp | objc2_app_kit::NSEventType::LeftMouseDown | objc2_app_kit::NSEventType::OtherMouseUp | objc2_app_kit::NSEventType::OtherMouseDown)
            });
            if !allow && web_link_opens(self.ivars().wide.get(), clicked, mouse_now) && (abs.starts_with("https://") || abs.starts_with("http://")) {
                if let Some(u) = &url { objc2_app_kit::NSWorkspace::sharedWorkspace().openURL(u); }
            }
            decision.call((if allow { 1 } else { 0 },));
        }
    }
);

impl WebLoadWatcher {
    fn new(f: Box<dyn Fn()>) -> Retained<WebLoadWatcher> {
        let this = Self::alloc(mtm()).set_ivars(WebIvars { loaded: RefCell::new(Some(f)), finished: Cell::new(false), allow_next: Cell::new(false), failed: RefCell::new(None), wide: Cell::new(false), scripts_on: Cell::new(false), paint_gen: Cell::new(0), started: RefCell::new(None), nav_failed: Cell::new(false), rechecks: Cell::new(0) });
        let w: Retained<WebLoadWatcher> = unsafe { msg_send![super(this), init] };
        // WebKit asks `conformsToProtocol:` of some delegates: declare it.
        unsafe {
            if let Some(p) = objc2::runtime::AnyProtocol::get(c"WKNavigationDelegate") {
                let cls = w.class() as *const AnyClass as *mut AnyClass;
                objc2::ffi::class_addProtocol(cls, p);
            }
        }
        w
    }

    // ---- load report (night 1120) ----
    fn set_on_failed(&self, f: Box<dyn Fn(Option<String>, bool)>) {
        *self.ivars().failed.borrow_mut() = Some(f);
    }

    fn set_on_started(&self, f: Box<dyn Fn()>) {
        *self.ivars().started.borrow_mut() = Some(f);
    }

    /// A refused or interrupted navigation (the page's own reload, a link) is not a failed load.
    fn load_failed(&self, err: &AnyObject, provisional: bool) {
        let (code, url) = unsafe {
            let code: isize = msg_send![err, code];
            let info: Option<Retained<NSDictionary<NSString, AnyObject>>> = msg_send![err, userInfo];
            let url = info.and_then(|d| d.objectForKey(&ns("NSErrorFailingURLStringKey"))).map(|u| {
                let s: Retained<NSString> = msg_send![&*u, description];
                s.to_string()
            });
            (code, url)
        };
        let ignored = crate::model::viewer_loaded::navigation_error_ignored(code);
        // A cancelled or refused navigation that had started still ends its wait (review 15 Dec): the page before stays.
        if ignored && !provisional {
            return;
        }
        if let Some(f) = self.ivars().failed.borrow().as_ref() {
            f(if ignored { None } else { Some(url.unwrap_or_default()) }, provisional);
        }
    }
    // ---- end load report ----
}

// MARK: The report bridge: a page in the viewer talks back to Heimdall (`docs/one-system.md`, Responses).

/// Defines `window.heimdall.send(action, value, label)` before the page's own scripts run, and tells the page it is
/// there with a `heimdall-ready` event (on `document` and `window`, at DOMContentLoaded or at once if later).
pub const BRIDGE_SCRIPT: &str = r#"(()=>{
let serial=Math.floor(Math.random()*2**48),lastTracker,genericRefresh;
const pending=new Map();
// The tracker predates receipt promises and sets Refreshing synchronously after send.
// Keep its last results intact and update only the initiating button.
function tracker(status){
 const button=document.querySelector('[data-act="applications.refresh"]');
 const label=button?.querySelector('span');
 if(!label)return;
 button.disabled=['sending','queued','accepted','unresolved'].includes(status);
 label.textContent=({sending:'Sending…',queued:'Queued',accepted:'Checking…',done:'Checked',
  failed:'Retry',refused:'Refused',unknown:'Retry',unresolved:'Outcome unknown'})[status];
}
const receipt=(id,status)=>{const entry=pending.get(id);if(!entry)return;
 clearTimeout(entry.timer);
 if(entry.tracker)queueMicrotask(()=>tracker(status));
 if(!entry.refresh||!['queued','accepted','unknown','unresolved'].includes(status)){
  pending.delete(id);
  if(entry===genericRefresh)genericRefresh=undefined;
 }
 const detail={id,status};entry.done(detail);window.dispatchEvent(new CustomEvent("heimdall-receipt",{detail}));};
Object.defineProperty(window,"__heimdallReceipt",{value:receipt});
window.heimdall=Object.freeze({send(action,value,label){
 // Only a repeat of the same action can share the durable receipt.
 const isRefresh=a=>{const s=String(a||'').trim().toLowerCase(),i=s.lastIndexOf('.'),v=i>=0?s.slice(i+1):s;return v==='refresh'||v==='refresh_now'||v==='reload'||v.startsWith('refresh_');};
 const trackerAct=action==='applications.refresh';
 const generic=!trackerAct&&isRefresh(action);
 const verb=String(action);
 if(generic&&genericRefresh){
  if(!genericRefresh.retry&&genericRefresh.verb!==verb){
   const detail={id:++serial,status:'busy'};
   window.dispatchEvent(new CustomEvent("heimdall-receipt",{detail}));
   return Promise.resolve(detail);
  }
  if(!genericRefresh.retry)return genericRefresh.promise;
  pending.delete(genericRefresh.id);
 }
 const id=++serial;
 const entry={id,verb,tracker:trackerAct,refresh:trackerAct||generic};
 entry.promise=new Promise(done=>{entry.done=done});
 pending.set(id,entry);
 if(generic){
  genericRefresh=entry;
  // A lost initial acknowledgement must still allow retry with the host's durable ID.
  entry.timer=setTimeout(()=>{
   entry.retry=true;
   receipt(id,'unknown');
  },10000);
 }
 if(entry.tracker){
  pending.delete(lastTracker);lastTracker=id;
  queueMicrotask(()=>tracker('sending'));
  entry.timer=setTimeout(()=>receipt(id,'unknown'),10000);
 }
 try{window.webkit.messageHandlers.heimdall.postMessage(JSON.stringify({id,action:String(action),value:value===undefined?null:value,label:label==null?null:String(label)}))}
 catch(e){receipt(id,"failed")}
 return entry.promise;
}});
const ready=()=>{for(const t of[document,window])t.dispatchEvent(new Event('heimdall-ready'))};
if(document.readyState==='loading')document.addEventListener('DOMContentLoaded',ready,{once:true});else ready();})();"#;

// This page sits outside the report roots. Leave document scripts disabled
// and bind only its Refresh button with the viewer's own main-frame script.
const TRACKER_SCRIPT: &str = r#"
document.addEventListener('DOMContentLoaded',()=>{
 const button=document.querySelector('[data-act="applications.refresh"]');
 if(!button||button.classList.contains('on'))return;
 button.classList.add('on');
 button.addEventListener('click',e=>{
  e.preventDefault();e.stopPropagation();
  if(!button.disabled)window.heimdall.send('applications.refresh',null,'Refresh applications');
 });
},{once:true});"#;

/// Whether a report action is a refresh request that uses a durable request ID and native receipt tracking
/// (`refresh`, `refresh_now`, `reload`, `refresh_*`, or `<page>.<verb>` with those verbs).
pub(crate) fn is_refresh_action(action: &str) -> bool {
    let a = action.trim().to_ascii_lowercase();
    let verb = a.rsplit_once('.').map_or(a.as_str(), |(_, v)| v);
    matches!(verb, "refresh" | "refresh_now" | "reload") || verb.starts_with("refresh_")
}

/// A retry before dispatch acknowledgement must reuse the durable ID. A
/// restarted viewer may have only the host's reservation to go on.
fn refresh_request(pending: Option<&str>, receipt: Option<&str>) -> String {
    pending.and_then(|key| key.strip_prefix("html-refresh:"))
        .or_else(|| receipt.and_then(|key| key.strip_prefix("html-pending:")))
        .map(str::to_owned).unwrap_or_else(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default().as_nanos().to_string())
}

/// What a report message does once received: (action, value, label).
pub type OnReport = Rc<dyn Fn(String, serde_json::Value, Option<String>) -> bool>;

type OnMessage = Rc<dyn Fn(serde_json::Value)>;

pub struct BridgeIvars {
    on_message: RefCell<Option<OnMessage>>,
}

define_class!(
    /// The `heimdall` script message handler: each message's body (a JSON string, or an object WebKit bridged) as JSON.
    #[unsafe(super(objc2_foundation::NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FIViewerReportBridge"]
    #[ivars = BridgeIvars]
    pub struct ReportBridge;

    impl ReportBridge {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn received(&self, _ucc: &AnyObject, message: &AnyObject) {
            let frame: Retained<AnyObject> = unsafe { msg_send![message, frameInfo] };
            let main: bool = unsafe { msg_send![&*frame, isMainFrame] };
            if !main { return }
            let body: Option<Retained<AnyObject>> = unsafe { msg_send![message, body] };
            let Some(v) = body.and_then(|b| json_of(&b)) else { return };
            let f = self.ivars().on_message.borrow().clone();
            if let Some(f) = f {
                f(v);
            }
        }
    }
);

impl ReportBridge {
    fn new(f: OnMessage) -> Retained<ReportBridge> {
        let this = Self::alloc(mtm()).set_ivars(BridgeIvars { on_message: RefCell::new(Some(f)) });
        let b: Retained<ReportBridge> = unsafe { msg_send![super(this), init] };
        unsafe {
            if let Some(p) = objc2::runtime::AnyProtocol::get(c"WKScriptMessageHandler") {
                let cls = b.class() as *const AnyClass as *mut AnyClass;
                objc2::ffi::class_addProtocol(cls, p);
            }
        }
        b
    }
}

/// A script message's body as JSON: a string stays a string (the bridge sends JSON text); anything else WebKit
/// bridged (dictionary, array, number) goes through NSJSONSerialization.
fn json_of(o: &AnyObject) -> Option<serde_json::Value> {
    unsafe {
        let is_str: bool = msg_send![o, isKindOfClass: objc2::class!(NSString)];
        if is_str {
            let s: &NSString = &*(o as *const AnyObject as *const NSString);
            return Some(serde_json::Value::String(s.to_string()));
        }
        let js = class(c"NSJSONSerialization")?;
        let ok: bool = msg_send![js, isValidJSONObject: o];
        if !ok {
            return None;
        }
        let data: Option<Retained<objc2_foundation::NSData>> = msg_send![js, dataWithJSONObject: o, options: 0usize, error: std::ptr::null_mut::<*mut AnyObject>()];
        serde_json::from_slice(&data?.to_vec()).ok()
    }
}

// MARK: Proposed actions: island buttons (34 pt capsules, at most three a row, the first one primary).

type Cap = (ViewerAction, Retained<CALayer>, Retained<CATextLayer>);

pub struct RowIvars {
    actions: Vec<ViewerAction>,
    on_action: RefCell<Option<Rc<dyn Fn(ViewerAction) -> bool>>>,
    caps: RefCell<Vec<Cap>>,
    chosen: RefCell<Option<String>>,
    receipt: RefCell<Option<(String,String)>>,
    pressed: Cell<Option<usize>>,
    reset_work: RefCell<Option<Work1>>,
    /// "Sure?" over the clicked button's row and the timer that puts the row back.
    confirming: RefCell<Option<(usize, confirm::Row, Work1)>>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "FIViewerActionRow"]
    #[ivars = RowIvars]
    pub struct ActionRow;

    impl ActionRow {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _e: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, e: &NSEvent) {
            let iv = self.ivars();
            if iv.chosen.borrow().is_some() || iv.confirming.borrow().is_some() {
                return;
            }
            iv.pressed.set(self.index_at(self.local(e)));
            self.restyle();
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, e: &NSEvent) {
            self.up(self.local(e));
            self.ivars().pressed.set(None);
            self.restyle();
        }
    }
);

impl ActionRow {
    pub fn new(actions: Vec<ViewerAction>) -> Retained<ActionRow> {
        let this = Self::alloc(mtm()).set_ivars(RowIvars {
            actions,
            on_action: RefCell::new(None),
            caps: RefCell::new(vec![]),
            chosen: RefCell::new(None),
            receipt: RefCell::new(None),
            pressed: Cell::new(None),
            reset_work: RefCell::new(None),
            confirming: RefCell::new(None),
        });
        let v: Retained<ActionRow> = unsafe { msg_send![super(this), initWithFrame: CGRect::ZERO] };
        v.setWantsLayer(true);
        if let Some(l) = v.layer() {
            look::no_implicit(&l);
        }
        v
    }

    pub fn set_on_action(&self, f: Rc<dyn Fn(ViewerAction) -> bool>) {
        *self.ivars().on_action.borrow_mut() = Some(f);
    }

    fn scale(&self) -> f64 {
        self.window().map(|w| w.backingScaleFactor()).unwrap_or(2.0)
    }

    fn local(&self, e: &NSEvent) -> Point {
        let p = self.convertPoint_fromView(e.locationInWindow(), None);
        Point::new(p.x, p.y)
    }

    fn retained(&self) -> Retained<ActionRow> {
        unsafe { Retained::retain(self as *const Self as *mut Self) }.expect("self")
    }

    pub fn layout_buttons(&self) {
        self.cancel_confirm();
        let iv = self.ivars();
        for (_, c, t) in iv.caps.borrow_mut().drain(..) {
            c.removeFromSuperlayer();
            t.removeFromSuperlayer();
        }
        let Some(root) = self.layer() else { return };
        let width = self.bounds().size.width;
        let scale = self.scale();
        let mut y = 0.0;
        for row in ViewerAction::rows(&iv.actions) {
            let n = row.len() as f64;
            let w = (width - ACTION_GAP * (n - 1.0)) / n;
            for (k, a) in row.into_iter().enumerate() {
                let cap = look::layer();
                cap.setFrame(cgr(Rect::new(k as f64 * (w + ACTION_GAP), y, w, ACTION_H)));
                cap.setCornerRadius(ACTION_H / 2.0);
                look::continuous(&cap);
                let t = CATextLayer::new();
                look::no_implicit(&t);
                t.setContentsScale(scale);
                unsafe {
                    t.setAlignmentMode(objc2_quartz_core::kCAAlignmentCenter);
                    t.setTruncationMode(objc2_quartz_core::kCATruncationEnd);
                }
                root.addSublayer(&cap);
                root.addSublayer(&t);
                iv.caps.borrow_mut().push((a, cap, t));
            }
            y += ACTION_H + ACTION_GAP;
        }
        self.restyle();
    }

    fn restyle(&self) {
        let iv = self.ivars();
        let chosen = iv.chosen.borrow().clone();
        let font = look::button_font();
        let lh = look::line_height(&font) + 1.0;
        look::quiet(|| {
            for (i, (a, cap, t)) in iv.caps.borrow().iter().enumerate() {
                let primary = i == 0;
                let is_chosen = chosen.as_deref() == Some(a.action.as_str());
                let dim = chosen.is_some() && !is_chosen;
                let fill = if dim {
                    look::white(0.08)
                } else if is_chosen || primary {
                    look::white(1.0)
                } else {
                    look::white(0.16)
                };
                let ink = if dim {
                    look::white(0.35)
                } else if is_chosen || primary {
                    look::black()
                } else {
                    look::ink()
                };
                look::set_bg(cap, &fill);
                cap.setOpacity(if iv.pressed.get() == Some(i) { 0.7 } else { 1.0 });
                let receipt=iv.receipt.borrow();
                let state=receipt.as_ref().filter(|(k,_)| k==&a.action).map(|(_,status)|status.as_str());
                let label=match state {
                    Some("failed")=>format!("Retry · {}",a.label),
                    Some("done")=>format!("✓  {}",a.label),
                    Some("accepted")=>"Working…".into(),
                    Some("queued")=>"Queued".into(),
                    _ if is_chosen=>"Sent".into(),
                    _=>a.label.clone(),
                };
                let s = look::attributed(&label, &look::attrs(&font, &ink, None, false));
                unsafe { t.setString(Some(any(&*s))) };
                let f = cap.frame();
                t.setFrame(CGRect::new(
                    CGPoint::new(f.origin.x + 8.0, f.origin.y + f.size.height / 2.0 - lh / 2.0),
                    CGSize::new(f.size.width - 16.0, lh),
                ));
            }
        });
    }

    fn index_at(&self, p: Point) -> Option<usize> {
        self.ivars().caps.borrow().iter().position(|(_, c, _)| look::rect_of(c.frame()).contains(p))
    }

    fn up(&self, p: Point) {
        let iv = self.ivars();
        let confirming = iv.confirming.borrow().as_ref().map(|(i, row, _)| (*i, row.clone()));
        if let Some((i, row)) = confirming {
            match confirm::hit(&row, p, sys::uptime()) {
                confirm::Hit::Confirm => {
                    self.cancel_confirm();
                    self.send(i);
                }
                confirm::Hit::Cancel | confirm::Hit::Outside => self.cancel_confirm(),
                confirm::Hit::Ignored => {}
            }
            return;
        }
        if iv.chosen.borrow().is_some() {
            return;
        }
        if let Some(p0) = iv.pressed.get() {
            if self.index_at(p) == Some(p0) {
                self.click(p0);
            }
        }
    }

    /// A click (also the self-test's and the renders' path): an answer asks "Sure?" first; "Later" goes at once.
    pub fn click(&self, i: usize) {
        let action = match self.ivars().caps.borrow().get(i) {
            Some((a, _, _)) => a.action.clone(),
            None => return,
        };
        if confirm::needed(&action) {
            self.ask(i)
        } else {
            self.send(i)
        }
    }

    /// Lab: answer the "Sure?" row.
    pub fn confirm(&self, yes: bool) {
        let Some(i) = self.ivars().confirming.borrow().as_ref().map(|c| c.0) else { return };
        self.cancel_confirm();
        if yes {
            self.send(i);
        }
    }

    pub fn is_confirming(&self) -> bool {
        self.ivars().confirming.borrow().is_some()
    }

    /// The action whose choice is showing (for 1.6 s after a click).
    pub fn chosen(&self) -> Option<String> {
        self.ivars().chosen.borrow().clone()
    }

    fn ask(&self, i: usize) {
        self.cancel_confirm();
        let iv = self.ivars();
        let frames: Vec<Rect> = iv.caps.borrow().iter().map(|(_, c, _)| look::rect_of(c.frame())).collect();
        let Some(clicked) = frames.get(i).copied() else { return };
        let row = frames.iter().filter(|f| (f.min_y() - clicked.min_y()).abs() < 1.0).fold(clicked, |a, b| a.union(b));
        let r = confirm::row(row, clicked, &look::black(), self.scale());
        if let Some(l) = self.layer() {
            l.addSublayer(&r.layer);
        }
        let weak = objc2::rc::Weak::from_retained(&self.retained());
        let w = sys::after_cancellable(confirm::WINDOW, move || {
            if let Some(v) = weak.load() {
                v.cancel_confirm();
            }
        });
        *iv.confirming.borrow_mut() = Some((i, r, w));
    }

    fn cancel_confirm(&self) {
        let Some((_, row, w)) = self.ivars().confirming.borrow_mut().take() else { return };
        w.cancel();
        confirm::dismiss(&row);
    }

    /// Report it to the agent and show the choice for a moment.
    fn send(&self, i: usize) {
        let Some(a) = self.ivars().caps.borrow().get(i).map(|c| c.0.clone()) else { return };
        let f = self.ivars().on_action.borrow().clone();
        if self.ivars().receipt.borrow().as_ref().is_some_and(|(_,s)| matches!(s.as_str(),"queued"|"accepted")) {return}
        self.ivars().receipt.borrow_mut().take();
        if f.is_some_and(|f| f(a.clone())) { self.show_choice(&a.action); }
        else { self.receipt(&a.action,"failed"); }
    }

    pub fn receipt(&self,action:&str,status:&str) {
        *self.ivars().receipt.borrow_mut()=Some((action.into(),status.into()));
        self.restyle();
    }

    pub fn show_choice(&self, action: &str) {
        let iv = self.ivars();
        *iv.chosen.borrow_mut() = Some(action.to_owned());
        self.restyle();
        if let Some(w) = iv.reset_work.borrow_mut().take() {
            w.cancel();
        }
        let weak = objc2::rc::Weak::from_retained(&self.retained());
        let w = sys::after_cancellable(1.6, move || {
            if let Some(v) = weak.load() {
                *v.ivars().chosen.borrow_mut() = None;
                v.restyle();
            }
        });
        *iv.reset_work.borrow_mut() = Some(w);
    }

    /// A point of this row (y down) in its window's coordinates (AppKit, y up).
    pub fn to_window(&self, p: Point) -> Point {
        let q = self.convertPoint_toView(CGPoint::new(p.x, p.y), None);
        Point::new(q.x, q.y)
    }


    /// Button `i`'s frame in this row's coordinates (y down).
    #[cfg(feature = "lab")]
    pub fn button_frame(&self, i: usize) -> Option<Rect> {
        self.ivars().caps.borrow().get(i).map(|(_, c, _)| look::rect_of(c.frame()))
    }
}

// MARK: The viewer

pub struct FileViewer {
    me: Weak<FileViewer>,
    path: PathBuf,
    kind: RefCell<ViewerKind>,
    actions: Vec<ViewerAction>,
    on_action: RefCell<Option<Rc<dyn Fn(ViewerAction) -> bool>>>,
    /// A report page's messages (`window.heimdall.send`), after a `save` is written.
    on_report: RefCell<Option<OnReport>>,
    bridge: RefCell<Option<Retained<ReportBridge>>>,
    on_resize: RefCell<Option<Rc<dyn Fn()>>>,
    web_height: Cell<Option<f64>>,
    /// The size an HTML page asks for (`<meta name="heimdall-viewer">`, `model::viewer_size::page_ask`), read at `new`.
    page_ask: Option<crate::model::viewer_size::PageAsk>,
    web_watcher: RefCell<Option<Retained<WebLoadWatcher>>>,
    /// What the viewer showed, for `islands_view`'s answer (`model::viewer_loaded`, night 1120).
    load: RefCell<LoadReport>,
    /// A page that takes its own pinch (`model::page_pinch`, read when the page is built): the gesture's route and
    /// the magnify events held until the page answers a gesture's begin.
    pinch: RefCell<page_pinch::Router>,
    pinch_held: RefCell<Vec<Retained<NSEvent>>>,
    /// A page pinch's scroll error from WebKit rounding the centre to whole points (`zoom::webkit_center`), carried
    /// into the next step so the point under the fingers does not creep.
    web_pinch_err: Cell<(f64, f64)>,

    root: RefCell<Option<Retained<ViewerRootView>>>,
    content: RefCell<Option<Retained<NSView>>>,
    action_row: RefCell<Option<Retained<ActionRow>>>,
    action_receipt: RefCell<Option<(String,String,Option<String>)>>,
    report_path: String,
    pending_refresh: RefCell<Option<(String, u64, String)>>,
    audio: RefCell<Option<Retained<AudioPlayerView>>>,
    video: RefCell<Option<Retained<NSView>>>,
    poster: RefCell<Option<Image>>,
    web: RefCell<Option<Retained<NSView>>>,
    pdf: RefCell<Option<Retained<NSView>>>,
    quicklook: RefCell<Option<Retained<NSView>>>,
    image_view: RefCell<Option<Retained<NSImageView>>>,
    text_view: RefCell<Option<Retained<NSTextView>>>,
    loaded_text: RefCell<Option<Retained<NSAttributedString>>>,
    text_loading: Cell<bool>,
    image_info: Cell<Option<CGSize>>,
    pdf_page_sizes: RefCell<Option<Vec<CGSize>>>,
    video_aspect: Cell<Option<f64>>,
    /// The last text height measured, by width: a resize measures each width once.
    measured: RefCell<Option<(Retained<NSAttributedString>, f64, f64)>>,

    /// Async loads carry the generation they started in; teardown bumps it so late results are dropped.
    generation: Cell<u64>,
    /// What was loaded (`None`: no file), taken at `new`.
    stamp: Option<Stamp>,
    /// A scroll position to restore once the content is laid out (a reload keeps Toby's place).
    restore_offset: Cell<Option<CGPoint>>,

    /// Zoom (`model::zoom`): the zoom Toby chose (remembered per file), the one last saved, the width text was first
    /// laid out at (fit-to-width scales from it), the pinch/scale observer, and a picture's magnifying scroll view.
    zoom: Cell<f64>,
    saved_zoom: Cell<f64>,
    natural_w: Cell<Option<f64>>,
    zoom_observer: RefCell<Option<Retained<AnyObject>>>,
    image_scroll: RefCell<Option<Retained<NSScrollView>>>,
    /// Set while the zoom is applied to the view: its own scale notices are not a pinch.
    zoom_applying: Cell<bool>,
    /// The lowest a picture zooms now: the zoom that shows it whole (`zoom::picture_range`; 1 when it fits whole).
    picture_min: Cell<f64>,
    /// The most a picture zooms now (`zoom::picture_range_native`: 4× its own pixels, at least 4× its fit) and its
    /// 100 %: the zoom at which one picture pixel is one screen pixel (`zoom::picture_native`).
    picture_max: Cell<f64>,
    picture_native: Cell<f64>,
}

impl FileViewer {
    pub fn new(path: &str, actions: Vec<ViewerAction>) -> Rc<FileViewer> {
        let p = viewer_path(path);
        let st = stamp(&p);
        let kind = ViewerKind::detect(&p);
        // A picture may come back zoomed out (a tall one); its layout clamps it to the whole picture.
        let first = |r: Range| if matches!(kind, ViewerKind::Image) { Range { min: zoom::PICTURE_FLOOR, max: zoom::PICTURE_CEIL } } else { r };
        let ask = if matches!(kind, ViewerKind::Html) { crate::model::viewer_size::page_ask_of(&p) } else { None };
        let z = zoom_range(&kind).map(|r| first(r).clamp(zoom::remembered(&zoom::Memory::default_path(), &p))).unwrap_or(1.0);
        let v = Rc::new_cyclic(|me| FileViewer {
            me: me.clone(),
            path: p,
            kind: RefCell::new(kind),
            actions,
            on_action: RefCell::new(None),
            on_report: RefCell::new(None),
            bridge: RefCell::new(None),
            on_resize: RefCell::new(None),
            web_height: Cell::new(None),
            page_ask: ask,
            web_watcher: RefCell::new(None),
            load: RefCell::new(LoadReport::default()),
            pinch: RefCell::new(page_pinch::Router::new(false)),
            pinch_held: RefCell::new(vec![]),
            web_pinch_err: Cell::new((0.0, 0.0)),
            root: RefCell::new(None),
            content: RefCell::new(None),
            action_row: RefCell::new(None),
            action_receipt: RefCell::new(None),
            report_path: path.to_owned(),
            pending_refresh: RefCell::new(None),
            audio: RefCell::new(None),
            video: RefCell::new(None),
            poster: RefCell::new(None),
            web: RefCell::new(None),
            pdf: RefCell::new(None),
            quicklook: RefCell::new(None),
            image_view: RefCell::new(None),
            text_view: RefCell::new(None),
            loaded_text: RefCell::new(None),
            text_loading: Cell::new(false),
            image_info: Cell::new(None),
            pdf_page_sizes: RefCell::new(None),
            video_aspect: Cell::new(None),
            measured: RefCell::new(None),
            generation: Cell::new(0),
            stamp: st,
            restore_offset: Cell::new(None),
            zoom: Cell::new(z),
            saved_zoom: Cell::new(z),
            natural_w: Cell::new(None),
            zoom_observer: RefCell::new(None),
            image_scroll: RefCell::new(None),
            zoom_applying: Cell::new(false),
            picture_min: Cell::new(1.0),
            picture_max: Cell::new(zoom::MAX),
            picture_native: Cell::new(1.0),
        });
        v.read_now();
        v
    }

    /// Reads small text at once (the island's size is known before it opens).
    fn read_now(&self) {
        let kind = self.kind();
        if matches!(kind, ViewerKind::Markdown | ViewerKind::Text(_)) && self.file_size() <= viewer_text::SYNC_TEXT_LIMIT {
            *self.loaded_text.borrow_mut() = Some(Retained::into_super(viewer_text::read_text(&self.path, &kind)));
        }
    }

    fn file_size(&self) -> u64 {
        std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0)
    }

    pub fn kind(&self) -> ViewerKind {
        self.kind.borrow().clone()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn actions(&self) -> &[ViewerAction] {
        &self.actions
    }

    pub fn set_on_report(&self, f: OnReport) {
        *self.on_report.borrow_mut() = Some(f);
    }

    /// A message from the page: `save` writes its data beside the page first (a bare `*.json` name only), then the
    /// owner hears of it (the island writes the `report` response).
    fn report(&self, body: serde_json::Value) {
        let body = match body {
            serde_json::Value::String(raw) => serde_json::from_str(&raw).unwrap_or_default(),
            v => v,
        };
        let reply = |status:&str| {
            if let (Some(id),Some(w)) = (body["id"].as_u64(),self.web_view()) {
                eval_bool(&w,&format!("window.__heimdallReceipt?.({id},'{status}');true"), |_|{});
            }
        };
        let Some((action, mut value, label)) = crate::model::onesys::report_message(&body) else { return reply("failed") };
        let source = self.web_view().and_then(|w| {
            let url:Option<Retained<objc2_foundation::NSURL>> = unsafe { msg_send![&*w, URL] };
            url.filter(|u|u.isFileURL())?.path().and_then(|p| PathBuf::from(p.to_string()).canonicalize().ok())
        });
        let Some(path)=source.filter(|p| self.path.canonicalize().ok().as_ref()==Some(p)) else { return reply("refused") };
        let trusted = web_roots().iter().filter_map(|r|r.canonicalize().ok()).any(|r|path.starts_with(r));
        if action == "applications.refresh" && is_tracker(&path) {
            // The recipe comes from the source directory, never from imported HTML.
            value = serde_json::Value::from(path.with_file_name("REFRESH.md").to_string_lossy().into_owned());
        } else if !trusted && !action.starts_with("panel.") { return reply("refused") }
        let save = action=="save";
        if action == "save" {
            if let Some(o)=value.as_object_mut() { o.remove("saved"); o.remove("refused"); }
            match crate::model::onesys::save_request(&value) {
                Some((file, data)) => match crate::model::onesys::save_beside(&self.path, &file, &data) {
                    Ok(p) => {
                        if let Some(o) = value.as_object_mut() {
                            o.insert("saved".into(), serde_json::Value::from(p.to_string_lossy().into_owned()));
                        }
                    }
                    Err(e) => eprintln!("viewer: report save failed: {e}"),
                },
                None => {
                    if let Some(o) = value.as_object_mut() {
                        o.insert("refused".into(), serde_json::Value::Bool(true));
                    }
                }
            }
        }
        let f = self.on_report.borrow().clone();
        if is_refresh_action(&action) {
            // The bridge id is page-local. Stamp a durable request here, after the
            // source check, and keep the original value separate from our metadata.
            let previous = self.pending_refresh.borrow().clone();
            // The JS map is lost on navigation. Keep the verb with the durable
            // request so a different button cannot take over its callback.
            let verb = action.trim().to_ascii_lowercase();
            if previous.as_ref().is_some_and(|p| p.2 != verb) { return reply("busy") }
            let active = self.action_receipt.borrow().clone();
            if let Some((key, status, _)) = active.as_ref().filter(|(_, s, _)| matches!(s.as_str(), "queued" | "accepted")) {
                if previous.is_none() { return reply("busy") }
                if key.starts_with("html-refresh:") {
                    *self.pending_refresh.borrow_mut() = Some((key.clone(), body["id"].as_u64().unwrap_or(0), verb));
                    return reply(status)
                }
                if let Some(id) = key.strip_prefix("html-pending:") {
                    *self.pending_refresh.borrow_mut() = Some((format!("html-refresh:{id}"), body["id"].as_u64().unwrap_or(0), verb));
                    return reply("unresolved")
                }
                return reply("failed")
            }
            // No acknowledgement yet. Resend only the same request ID, so a lost
            // response file is recoverable and a late delivery cannot run twice.
            let request = refresh_request(previous.as_ref().map(|p| p.0.as_str()), active.as_ref().map(|p| p.0.as_str()));
            let envelope = serde_json::json!({"request":request,"path":self.report_path,"payload":value});
            if !f.is_some_and(|f| f(action, envelope, label)) { return reply("failed") }
            *self.pending_refresh.borrow_mut() = Some((format!("html-refresh:{request}"), body["id"].as_u64().unwrap_or(0), verb));
            return
        }
        let saved = save && value["saved"].is_string();
        let queued = f.is_some_and(|f| f(action,value,label));
        reply(if saved { "saved" } else if save || !queued { "failed" } else { "queued" });
    }

    pub fn set_action_receipt(&self,key:&str,status:&str,request:Option<&str>) {
        let next = (key.to_owned(), status.to_owned(), request.map(str::to_owned));
        if self.action_receipt.borrow().as_ref() == Some(&next) { return }
        *self.action_receipt.borrow_mut() = Some(next);
        // Only a matching dispatch result (never the reservation) reaches JS.
        let pending = self.pending_refresh.borrow().clone();
        if let Some((_, id, _)) = pending.filter(|(expected, _, _)| expected == key) {
            let result = match status {
                "queued" | "accepted" => status,
                "failed" | "done" => {
                    self.pending_refresh.take();
                    status
                }
                _ => return,
            };
            if let Some(w) = self.web_view() {
                eval_bool(&w, &format!("window.__heimdallReceipt?.({id},'{result}');true"), |_| {});
            }
        }
        if let Some(row)=self.action_row() {row.receipt(key,status);}
    }

    pub fn set_on_action(&self, f: Box<dyn Fn(ViewerAction) -> bool>) {
        let f: Rc<dyn Fn(ViewerAction) -> bool> = Rc::from(f);
        *self.on_action.borrow_mut() = Some(f.clone());
        if let Some(r) = self.action_row.borrow().as_ref() {
            r.set_on_action(f);
        }
    }

    pub fn set_on_resize(&self, f: Box<dyn Fn()>) {
        *self.on_resize.borrow_mut() = Some(Rc::from(f));
    }

    fn resized(&self) {
        let f = self.on_resize.borrow().clone();
        if let Some(f) = f {
            f();
        }
    }

    // MARK: Size

    /// The pill's symbol for a kind of file.
    pub fn symbol(kind: &ViewerKind) -> &'static str {
        match kind {
            ViewerKind::Markdown => "doc.richtext",
            ViewerKind::Text(_) => "chevron.left.forwardslash.chevron.right",
            ViewerKind::Image => "photo",
            ViewerKind::Pdf => "doc.text",
            ViewerKind::Audio => "waveform",
            ViewerKind::Video => "play.rectangle",
            ViewerKind::Html => "globe",
            ViewerKind::Other => "doc",
            ViewerKind::Missing => "questionmark.folder",
        }
    }

    /// The widest the viewer gets for its kind on a screen this size.
    pub fn max_width(kind: &ViewerKind, screen: Size) -> f64 {
        match kind {
            ViewerKind::Audio => 460.0,
            ViewerKind::Missing => 320.0,
            ViewerKind::Html | ViewerKind::Video | ViewerKind::Pdf | ViewerKind::Other => (screen.w * 0.56).max(480.0).min(920.0),
            _ => (screen.w * 0.5).max(420.0).min(760.0),
        }
    }

    /// Height of the proposed-action rows plus the gap under them (0 without actions).
    pub fn actions_height(&self) -> f64 {
        let rows = ViewerAction::rows(&self.actions).len();
        if rows == 0 {
            0.0
        } else {
            rows as f64 * ACTION_H + (rows - 1) as f64 * ACTION_GAP + 14.0
        }
    }

    /// The size the page asks for (HTML only; `None` when it asks nothing).
    pub fn page_ask(&self) -> Option<crate::model::viewer_size::PageAsk> {
        self.page_ask
    }

    /// The open island's size on a screen this size: chrome (title row, padding), the action rows, the content. A page
    /// that asks for a size (`page_ask`) gets it, up to the screen; the controller fits it under the menu bar.
    pub fn island_size(&self, screen: Size) -> Size {
        let chrome = look::BODY_TOP + look::BOTTOM_PAD;
        let kind = self.kind();
        let extra = Size::new(2.0 * look::PAD, chrome + self.actions_height());
        let lim = crate::model::viewer_size::content_limits(
            self.page_ask,
            Self::max_width(&kind, screen) - extra.w,
            (screen.h * 0.78).max(240.0) - extra.h,
            screen,
            extra,
        );
        let (max_w, max_h) = (lim.w, lim.h);
        let c = self.content_size(max_w, max_h);
        let w = (c.w + 2.0 * look::PAD).max(if self.actions.is_empty() { 280.0 } else { 360.0 });
        Size::new(w.ceil(), (c.h + self.actions_height() + chrome).ceil())
    }

    /// Where the viewer's body sits in an open island of `size` (shape coordinates, y down).
    pub fn body_rect(size: Size) -> Rect {
        Rect::new(look::PAD, look::BODY_TOP, size.w - 2.0 * look::PAD, size.h - look::BODY_TOP - look::BOTTOM_PAD)
    }

    /// The content area's size (without the action rows), within `max_w` × `max_h`.
    pub fn content_size(&self, max_w: f64, max_h: f64) -> Size {
        let max_h = max_h.max(80.0);
        match self.kind() {
            ViewerKind::Missing => Size::new(max_w, 44.0),
            ViewerKind::Markdown | ViewerKind::Text(_) => {
                let Some(t) = self.loaded_text.borrow().clone() else { return Size::new(max_w, max_h) };
                // Zoomed, the text is as tall as it shows: laid out at its zoom's width, times the magnification.
                let natural = self.natural_w.get().unwrap_or(max_w);
                let m = zoom::effective(self.zoom.get(), zoom::fit_width(natural, max_w));
                let w = zoom::layout_width(natural, max_w, m) - 8.0;
                let cached = self.measured.borrow().as_ref().and_then(|(mt, mw, mh)| (Retained::as_ptr(mt) == Retained::as_ptr(&t) && *mw == w).then_some(*mh));
                let h = cached.unwrap_or_else(|| {
                    let h = viewer_text::text_height(&t, w);
                    *self.measured.borrow_mut() = Some((t.clone(), w, h));
                    h
                });
                Size::new(max_w, max_h.min(((h + 6.0) * m).max(44.0)).ceil())
            }
            ViewerKind::Image => {
                if self.image_info.get().is_none() {
                    self.image_info.set(draw::image_pixel_size(&self.path));
                }
                let Some(px) = self.image_info.get().filter(|p| p.width > 0.0 && p.height > 0.0) else {
                    return Size::new(max_w, max_h * 0.6);
                };
                // Never larger than the image's own points (a 2× screen); fitted to the width, a tall one scrolls
                // (bug note 2026-11-10T10-52-07: a 1072×5559 strip was shrunk to the island's height, unreadable).
                let (w, h) = zoom::picture_content(px.width / 2.0, px.height / 2.0, max_w, max_h);
                Size::new(w, h)
            }
            ViewerKind::Pdf => {
                if self.pdf_page_sizes.borrow().is_none() {
                    *self.pdf_page_sizes.borrow_mut() = Some(pdf_page_sizes(&self.path, 40));
                }
                let pages = self.pdf_page_sizes.borrow().clone().unwrap_or_default();
                let Some(p0) = pages.first().filter(|p| p.width > 0.0) else { return Size::new(max_w, max_h) };
                // The first page fits whole (a white page is a lot of light; it never fills a wide screen).
                let pw = (max_w - 2.0 * PDF_INSET).min((max_h - 2.0 * PDF_INSET) * p0.width / p0.height);
                let total = pages.iter().map(|p| p.height * pw / p.width.max(1.0) + PDF_GAP).sum::<f64>() + 2.0 * PDF_INSET - PDF_GAP;
                Size::new((pw + 2.0 * PDF_INSET).max(380.0).floor(), max_h.min(total).ceil())
            }
            ViewerKind::Audio => Size::new(max_w, viewer_audio::HEIGHT),
            ViewerKind::Video => {
                if self.video_aspect.get().is_none() {
                    self.video_aspect.set(Some(video_aspect(&self.path).unwrap_or(9.0 / 16.0)));
                }
                let a = self.video_aspect.get().unwrap_or(9.0 / 16.0);
                let (mut w, mut h) = (max_w, max_w * a);
                if h > max_h {
                    h = max_h;
                    w = h / a;
                }
                Size::new(w.max(320.0).floor(), h.floor())
            }
            // A page that asks a height gets it, whatever its body measures (a full-height layout measures its window).
            ViewerKind::Html if self.page_ask.is_some_and(|a| a.h.is_some()) => Size::new(max_w, max_h),
            ViewerKind::Html => Size::new(max_w, max_h.min(self.web_height.get().map(|h| h * self.zoom.get()).unwrap_or(max_h).max(160.0))),
            ViewerKind::Other => Size::new(max_w.min(720.0), max_h.min(540.0)),
        }
    }

    // MARK: Views

    /// The live view, built once: the action rows on top, the renderer under them. `size` is the whole body area.
    pub fn make_view(&self, size: Size) -> Retained<NSView> {
        if let Some(r) = self.root.borrow().clone() {
            self.layout(size);
            return Retained::into_super(r);
        }
        let r = ViewerRootView::new(cgr(Rect::new(0.0, 0.0, size.w, size.h)));
        if let Some(a) = NSAppearance::appearanceNamed(unsafe { objc2_app_kit::NSAppearanceNameDarkAqua }) {
            r.setAppearance(Some(&a));
        }
        let me = self.me.clone();
        *r.ivars().on_key.borrow_mut() = Some(Rc::new(move |e: &NSEvent| me.upgrade().is_some_and(|m| m.handle_key(e))));
        let me = self.me.clone();
        *r.ivars().on_zoom_scroll.borrow_mut() = Some(Rc::new(move |e: &NSEvent, p: CGPoint| me.upgrade().is_some_and(|m| m.zoom_scroll(e, p))));
        let me = self.me.clone();
        *r.ivars().on_pinch.borrow_mut() = Some(Rc::new(move |e: &NSEvent| {
            let Some(m) = me.upgrade() else { return false };
            let pdf = m.pdf.borrow().clone();
            match pdf {
                Some(v) if !v.isHidden() => {
                    pdf_magnify(&v, e);
                    true
                }
                _ => false,
            }
        }));
        *self.root.borrow_mut() = Some(r.clone());
        if !self.actions.is_empty() {
            let row = ActionRow::new(self.actions.clone());
            if let Some(f) = self.on_action.borrow().clone() {
                row.set_on_action(f);
            }
            if let Some((key,status,_))=self.action_receipt.borrow().as_ref() {
                row.receipt(key,status);
            }
            r.addSubview(&row);
            *self.action_row.borrow_mut() = Some(row);
        }
        let c = self.build_content();
        r.addSubview(&c);
        *self.content.borrow_mut() = Some(c);
        self.layout(size);
        self.report_drawn();
        Retained::into_super(r)
    }

    pub fn root(&self) -> Option<Retained<NSView>> {
        self.root.borrow().clone().map(Retained::into_super)
    }

    pub fn layout(&self, size: Size) {
        let Some(root) = self.root.borrow().clone() else { return };
        root.setFrameSize(CGSize::new(size.w, size.h));
        let top = self.actions_height();
        if let Some(row) = self.action_row.borrow().clone() {
            row.setFrame(cgr(Rect::new(0.0, 0.0, size.w, (top - 14.0).max(0.0))));
            row.layout_buttons();
        }
        let content = self.content.borrow().clone();
        if let Some(c) = content {
            let was_empty = look::rect_of(c.frame()).is_empty();
            c.setFrame(cgr(Rect::new(0.0, top, size.w, (size.h - top).max(0.0))));
            if was_empty {
                if let Some(pdf) = self.pdf.borrow().clone() {
                    to_top(&pdf);
                }
            }
        }
        self.apply_zoom(false);
        self.apply_restore();
    }

    fn build_content(&self) -> Retained<NSView> {
        let mtm = mtm();
        match self.kind() {
            ViewerKind::Missing => {
                let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                message_view("Not found", &name)
            }
            ViewerKind::Markdown | ViewerKind::Text(_) => self.build_text(),
            ViewerKind::Image => {
                let v = NSImageView::new(mtm);
                v.setImageScaling(objc2_app_kit::NSImageScaling::ScaleProportionallyUpOrDown);
                v.setAnimates(false);
                self.set_image(&v);
                // In a magnifying scroll view: pinch, ⌘-scroll, ⌘+ and a double-click zoom, two fingers pan; at 1 the
                // picture fits the width and a tall one scrolls (bug note 2026-11-10T10-52-07).
                let sv = zoom_scroll_view(self.pinch_ended());
                let doc = PictureDoc::new(CGRect::ZERO);
                let me = self.me.clone();
                *doc.ivars().on_double.borrow_mut() = Some(Rc::new(move |p: CGPoint| {
                    if let Some(m) = me.upgrade() {
                        m.double_click(p);
                    }
                }));
                doc.addSubview(&v);
                sv.setDocumentView(Some(&doc));
                sv.setWantsLayer(true);
                if let Some(l) = sv.layer() {
                    l.setCornerRadius(10.0);
                    look::continuous(&l);
                    l.setMasksToBounds(true);
                }
                // A two-finger double-tap is still AppKit's smart magnify: read its zoom back when it settles.
                self.observe_zoom(&sv, unsafe { objc2_app_kit::NSScrollViewDidEndLiveMagnifyNotification });
                *self.image_view.borrow_mut() = Some(v);
                *self.image_scroll.borrow_mut() = Some(sv.clone());
                Retained::into_super(sv)
            }
            ViewerKind::Pdf => {
                let cls = class(c"PDFView").expect("PDFKit");
                let v: Retained<NSView> = unsafe { msg_send![cls, new] };
                unsafe {
                    let _: () = msg_send![&*v, setAutoScales: true];
                    let _: () = msg_send![&*v, setDisplayMode: 1isize];
                    let _: () = msg_send![&*v, setDisplaysPageBreaks: true];
                    let _: () = msg_send![&*v, enablePageShadows: false];
                    let _: () = msg_send![&*v, setBackgroundColor: &*look::black()];
                    let m = objc2_foundation::NSEdgeInsets { top: PDF_GAP / 2.0, left: PDF_INSET, bottom: PDF_GAP / 2.0, right: PDF_INSET };
                    let _: () = msg_send![&*v, setPageBreakMargins: m];
                }
                *self.pdf.borrow_mut() = Some(v.clone());
                self.observe_zoom(&v, unsafe { PDFViewScaleChangedNotification });
                self.load_pdf(&v);
                v
            }
            ViewerKind::Audio => {
                let a = AudioPlayerView::new(&self.path, mtm);
                *self.audio.borrow_mut() = Some(a.clone());
                Retained::into_super(a)
            }
            ViewerKind::Video => {
                let cls = class(c"AVPlayerView").expect("AVKit");
                let v: Retained<NSView> = unsafe { msg_send![cls, new] };
                let player = unsafe { objc2_av_foundation::AVPlayer::playerWithURL(&file_url(&self.path), mtm) };
                unsafe {
                    player.setActionAtItemEnd(objc2_av_foundation::AVPlayerActionAtItemEnd::Pause);
                    if viewer_audio::muted_by_env() {
                        player.setMuted(true);
                    }
                    let _: () = msg_send![&*v, setControlsStyle: 1isize];
                    let _: () = msg_send![&*v, setVideoGravity: objc2_av_foundation::AVLayerVideoGravityResizeAspect];
                    let _: () = msg_send![&*v, setShowsFullScreenToggleButton: false];
                    let _: () = msg_send![&*v, setAllowsPictureInPicturePlayback: false];
                    let _: () = msg_send![&*v, setPlayer: &*player];
                }
                v.setWantsLayer(true);
                if let Some(l) = v.layer() {
                    l.setCornerRadius(10.0);
                    look::continuous(&l);
                    l.setMasksToBounds(true);
                }
                *self.video.borrow_mut() = Some(v.clone());
                let gen = self.generation.get();
                let path = self.path.clone();
                let back = unsafe { MainOnly::new(self.me.clone()) };
                std::thread::spawn(move || {
                    let img = unsafe { MainOnly::new(video_poster(&path)) };
                    sys::soon(move || {
                        let (back, img) = (back.into_inner(self::mtm()), img.into_inner(self::mtm()));
                        if let Some(me) = back.upgrade() {
                            if me.generation.get() == gen {
                                *me.poster.borrow_mut() = img;
                            }
                        }
                    });
                });
                v
            }
            ViewerKind::Html => {
                let w = self.build_web();
                *self.web.borrow_mut() = Some(w.clone());
                w
            }
            ViewerKind::Other => {
                let cls = class(c"QLPreviewView").expect("Quartz");
                let frame = cgr(Rect::new(0.0, 0.0, 400.0, 300.0));
                let q: Option<Retained<NSView>> = unsafe { msg_send![msg_send![cls, alloc], initWithFrame: frame, style: 0usize] };
                let q = q.unwrap_or_else(|| unsafe { msg_send![cls, new] });
                unsafe {
                    let _: () = msg_send![&*q, setShouldCloseWithWindow: false];
                    let _: () = msg_send![&*q, setAutostarts: false];
                    let _: () = msg_send![&*q, setPreviewItem: &*file_url(&self.path)];
                }
                *self.quicklook.borrow_mut() = Some(q.clone());
                q
            }
        }
    }

    fn set_image(&self, v: &NSImageView) {
        // At its own size (a tall strip at 2400 px was half its width, soft when fitted to the width and zoomed).
        if self.image_info.get().is_none() {
            self.image_info.set(draw::image_pixel_size(&self.path));
        }
        let side = self.image_info.get().map(|p| zoom::picture_load_side(p.width, p.height)).unwrap_or(2400);
        let img = draw::thumbnail(&self.path, side, false).map(|i| {
            NSImage::initWithCGImage_size(NSImage::alloc(), i.cg(), CGSize::new(0.0, 0.0))
        });
        v.setImage(img.as_deref());
    }

    /// PDFDocument parses lazily but can still take a while on a big file: open it off the main thread.
    fn load_pdf(&self, v: &Retained<NSView>) {
        let gen = self.generation.get();
        let path = self.path.clone();
        let back = unsafe { MainOnly::new((self.me.clone(), v.clone())) };
        std::thread::spawn(move || {
            let doc: Option<Retained<AnyObject>> = objc2::rc::autoreleasepool(|_| unsafe {
                let cls = AnyClass::get(c"PDFDocument")?;
                msg_send![msg_send![cls, alloc], initWithURL: &*file_url(&path)]
            });
            let doc = unsafe { MainOnly::new(doc) };
            sys::soon(move || {
                let (me, v) = back.into_inner(mtm());
                let doc = doc.into_inner(mtm());
                let Some(me) = me.upgrade() else { return };
                if me.generation.get() != gen {
                    return;
                }
                let drawn = doc.is_some();
                unsafe {
                    let _: () = msg_send![&*v, setDocument: doc.as_deref()];
                    let _: () = msg_send![&*v, setAutoScales: true];
                }
                me.apply_zoom(false);
                to_top(&v);
                me.apply_restore();
                me.load_done(Outcome::new(drawn, &ViewerKind::Pdf));
            });
        });
    }

    fn build_web(&self) -> Retained<NSView> {
        let cfg_cls = class(c"WKWebViewConfiguration").expect("WebKit");
        let cfg: Retained<AnyObject> = unsafe { msg_send![cfg_cls, new] };
        let scripts_on;
        unsafe {
            let _: () = msg_send![&*cfg, setSuppressesIncrementalRendering: true];
            let store=std::env::var_os("FLOATING_ISLANDS_PANEL_ROOT").map(PathBuf::from);
            scripts_on = script_access(&self.path,&web_roots(),store.as_deref());
            if !scripts_on {
                let preferences:Retained<AnyObject>=msg_send![&*cfg, defaultWebpagePreferences];
                let _:()=msg_send![&*preferences, setAllowsContentJavaScript:false];
            }
            if viewer_audio::muted_by_env() {
                // Lab runs: no page media starts on its own.
                let _: () = msg_send![&*cfg, setMediaTypesRequiringUserActionForPlayback: usize::MAX];
            }
        }
        // Its context menu's web search opens the default browser (`viewer_edit`).
        let cls = super::viewer_edit::web_view_class();
        let w: Retained<NSView> = unsafe { msg_send![msg_send![cls, alloc], initWithFrame: CGRect::ZERO, configuration: &*cfg] };
        unsafe {
            let _: () = msg_send![&*w, setValue: &*NSNumber::new_bool(false), forKey: &*ns("drawsBackground")];
            let _: () = msg_send![&*w, setUnderPageBackgroundColor: &*look::black()];
            // Pinch magnifies (two fingers pan); ⌘+ / ⌘− and the remembered zoom are the page zoom (it reflows).
            let _: () = msg_send![&*w, setAllowsMagnification: true];
            let _: () = msg_send![&*w, setPageZoom: self.zoom.get()];
        }
        // A page that says `pinch=page` gets the pinch first (`model::page_pinch`); any other magnifies with the
        // viewer's own pinch (`web_pinch`: WebKit's stopped at 3× and never went below 1×).
        let takes = page_pinch::page_pinch_of(&self.path);
        let renewed = self.pinch.borrow().renewed(takes);
        *self.pinch.borrow_mut() = renewed;
        self.pinch_held.borrow_mut().clear();
        let me = self.me.clone();
        super::viewer_edit::set_pinch_hook(
            &w,
            Some(Rc::new(move |v: &NSView, e: &NSEvent, smart: bool| {
                me.upgrade().is_some_and(|m| if takes { m.page_pinch(v, e, smart) } else { !smart && m.web_pinch(v, e) })
            })),
        );
        let me = self.me.clone();
        let web = objc2::rc::Weak::from_retained(&w);
        let watcher = WebLoadWatcher::new(Box::new(move || {
            let Some(w) = web.load() else { return };
            if let Some(me) = me.upgrade() {
                me.measure_web(&w);
                // Bug note 2026-12-15T00-36-27: a load is not paint; look at what the page shows before "loaded".
                me.check_paint();
            }
        }));
        unsafe {
            let _: () = msg_send![&*w, setNavigationDelegate: &*watcher];
        }
        self.add_load_report(&cfg, &watcher);
        // Offline (review, 30 Oct): every web load (pages, scripts, images, fetch, sockets) is blocked by a content rule
        // list before the page loads, so a page that reads its folder can send nothing out; local files still load.
        // A page under a trusted folder may show HTTPS pictures and video (`web_rules`, bug note 2026-11-04T00-46-09).
        // The page loads only once the rules are in place; rules that fail to compile leave it unloaded.
        let url = file_url(&self.path);
        // Read access: the page's folder, or the whole Vault for a page inside it (`read_scope`, bug note
        // 2026-11-19T13-05-15), never the disk.
        // Review 20 Nov (S4): a page that reads the Vault loads nothing from the web (`page_access`).
        let access = viewer_access(&self.path);
        if access.wide {
            eprintln!("viewer: {} may read files under {} and loads nothing from the web", self.path.display(), access.scope.display());
        }
        watcher.ivars().wide.set(access.wide);
        watcher.ivars().scripts_on.set(scripts_on);
        let dir = file_url(&access.scope);
        let (wv, ucc): (Retained<NSView>, Retained<AnyObject>) = (w.clone(), unsafe { msg_send![&*cfg, userContentController] });
        // The report bridge: `window.heimdall` before the page's scripts, its messages to the island's responses.
        unsafe {
            let me = self.me.clone();
            let bridge = ReportBridge::new(Rc::new(move |v| {
                if let Some(me) = me.upgrade() {
                    me.report(v);
                }
            }));
            let _: () = msg_send![&*ucc, addScriptMessageHandler: &*bridge, name: &*ns("heimdall")];
            if let Some(us_cls) = class(c"WKUserScript") {
                let script = if is_tracker(&self.path) { format!("{BRIDGE_SCRIPT}{TRACKER_SCRIPT}") } else { BRIDGE_SCRIPT.to_owned() };
                let us: Retained<AnyObject> = msg_send![msg_send![us_cls, alloc], initWithSource: &*ns(&script), injectionTime: 0isize, forMainFrameOnly: true];
                let _: () = msg_send![&*ucc, addUserScript: &*us];
                // Pages render as in a browser (bug note 2026-11-30T09-58-03): the defaults WebKit lacks, ahead of the
                // page's own styles (`model::viewer_kind::BROWSER_DEFAULTS_CSS`), in every frame.
                let css = crate::model::viewer_kind::browser_defaults_script();
                let us: Retained<AnyObject> = msg_send![msg_send![us_cls, alloc], initWithSource: &*ns(&css), injectionTime: 0isize, forMainFrameOnly: false];
                let _: () = msg_send![&*ucc, addUserScript: &*us];
            }
            *self.bridge.borrow_mut() = Some(bridge);
        }
        let me_rules = self.me.clone();
        let done = block2::RcBlock::new(move |list: *mut AnyObject, err: *mut AnyObject| {
            if list.is_null() {
                let why: String = if err.is_null() { String::new() } else { unsafe { let d: Retained<objc2_foundation::NSString> = msg_send![&*err, localizedDescription]; d.to_string() } };
                eprintln!("viewer: the offline rules did not compile ({why}); the page is not loaded");
                // Bug note 2026-12-15T00-36-27: never a silent black view; say so on screen and in the load report.
                if let Some(m) = me_rules.upgrade() {
                    m.not_opened(paint::BLANK_RULES);
                }
                return;
            }
            unsafe {
                let _: () = msg_send![&*ucc, addContentRuleList: &*list];
                let _: Option<Retained<AnyObject>> = msg_send![&*wv, loadFileURL: &*url, allowingReadAccessToURL: &*dir];
            }
        });
        unsafe {
            let store: Option<Retained<AnyObject>> = class(c"WKContentRuleListStore").and_then(|c| msg_send![c, defaultStore]);
            match store {
                Some(store) => {
                    // One identifier per rule set: two viewers compiling different lists never overwrite each other.
                    let id = if access.wide { "fi-viewer-offline" } else { "fi-viewer-web" };
                    let _: () = msg_send![&*store, compileContentRuleListForIdentifier: &*ns(id), encodedContentRuleList: &*ns(&access.rules), completionHandler: &*done];
                }
                None => {
                    eprintln!("viewer: no content rule store; the page is not loaded");
                    // The web view is stored once this returns: show the recovery just after.
                    let me = self.me.clone();
                    sys::soon(move || {
                        if let Some(m) = me.upgrade() {
                            m.not_opened(paint::BLANK_RULES);
                        }
                    });
                }
            }
        }
        *self.web_watcher.borrow_mut() = Some(watcher);
        w
    }

    /// A pinch over a page that does not take its own: the page zooms continuously, every event as it comes, from half
    /// to 8× (`Range::CONTENT`) (Toby, 24 Nov 00:51: "zoom in and zoom out by moving my fingers on the trackpad ... as
    /// much as I want"). WebKit's own pinch held a page between 1× and 3×. Above the page zoom it magnifies about the
    /// fingers; below it the page zoom itself goes down (it reflows, as ⌘− does), since a magnification under 1 leaves
    /// the rest of the view blank. The page zoom is what the viewer remembers; the magnification folds into it on the
    /// next key.
    fn web_pinch(&self, view: &NSView, e: &NSEvent) -> bool {
        let phase = e.phase();
        if phase.contains(objc2_app_kit::NSEventPhase::Began) {
            self.web_pinch_err.set((0.0, 0.0));
        }
        let d = e.magnification();
        let (pz, m): (f64, f64) = unsafe { (msg_send![view, pageZoom], msg_send![view, magnification]) };
        let pz = if pz > 0.0 { pz } else { 1.0 };
        let m = if m > 0.0 { m } else { 1.0 };
        let t = zoom::pinch_step(pz * m, if d.is_finite() { d } else { 0.0 }, Range::CONTENT);
        if (t - pz * m).abs() > 1e-6 {
            if t >= pz {
                let to = t / pz;
                let at = view.convertPoint_fromView(e.locationInWindow(), None);
                let ratio = to / m;
                let (cx, cy) = zoom::webkit_center(at.x, at.y, ratio);
                let (ex, ey) = self.web_pinch_err.get();
                let (wx, wy) = (cx + ex, cy + ey);
                // WebKit rounds the point to whole points; what that rounding moves the page goes into the next step.
                let (rx, ry) = (wx.round(), wy.round());
                self.web_pinch_err.set(((wx - rx) * ratio, (wy - ry) * ratio));
                let _: () = unsafe { msg_send![view, setMagnification: to, centeredAtPoint: CGPoint::new(rx, ry)] };
            } else {
                unsafe {
                    if !zoom::same(m, 1.0) {
                        let _: () = msg_send![view, setMagnification: 1.0f64, centeredAtPoint: CGPoint::new(0.0, 0.0)];
                    }
                    let _: () = msg_send![view, setPageZoom: t];
                }
                self.zoom.set(t);
            }
        }
        if phase.contains(objc2_app_kit::NSEventPhase::Ended) || phase.contains(objc2_app_kit::NSEventPhase::Cancelled) {
            let pz: f64 = unsafe { msg_send![view, pageZoom] };
            if !zoom::same(pz, self.saved_zoom.get()) {
                self.zoom.set(pz);
                self.remember_zoom();
                self.measure_web(view);
            }
        }
        true
    }

    /// A magnify (or, `smart`, a two-finger double-tap) over a page that takes its own pinch: routed by the page's
    /// answer to the gesture's begin (`page_pinch::Router`). False: WebKit's own magnify takes this event.
    fn page_pinch(&self, view: &NSView, e: &NSEvent, smart: bool) -> bool {
        let (x, y) = self.pinch_point(view, e);
        if smart {
            let Some(call) = self.pinch.borrow().double_tap(x, y) else { return false };
            // Not taken: the viewer's own smart zoom, with the same event.
            let (web, ev) = (objc2::rc::Weak::from_retained(&view.retain()), e.retain());
            eval_bool(view, &call.script(), move |taken| {
                if !taken {
                    if let Some(w) = web.load() {
                        unsafe { super::viewer_edit::webkit_magnify(&w, Retained::as_ptr(&ev) as *mut NSEvent, true) };
                    }
                }
            });
            return true;
        }
        let phase = page_pinch::Phase::from_bits(e.phase().0);
        let steps = self.pinch.borrow_mut().event(phase, e.magnification(), x, y);
        self.pinch_steps(view, Some(e), steps)
    }

    /// The page's answer to gesture `n`'s begin: the held events go to the side that has the gesture.
    fn pinch_answer(&self, n: u64, taken: bool) {
        let steps = self.pinch.borrow_mut().answer(n, taken);
        if let Some(w) = self.web.borrow().clone() {
            self.pinch_steps(&w, None, steps);
        }
    }

    fn pinch_steps(&self, view: &NSView, e: Option<&NSEvent>, steps: Vec<page_pinch::Step>) -> bool {
        use page_pinch::Step;
        for s in steps {
            match s {
                Step::View => return false,
                Step::Ask(call, n) => {
                    self.pinch_held.borrow_mut().extend(e.map(|e| e.retain()));
                    let me = self.me.clone();
                    eval_bool(view, &call.script(), move |taken| {
                        if let Some(m) = me.upgrade() {
                            m.pinch_answer(n, taken);
                        }
                    });
                }
                Step::Hold => self.pinch_held.borrow_mut().extend(e.map(|e| e.retain())),
                Step::Page(call) => unsafe {
                    let _: () = msg_send![view, evaluateJavaScript: &*ns(&call.script()), completionHandler: std::ptr::null::<AnyObject>()];
                },
                Step::ReplayHeld => {
                    let held = std::mem::take(&mut *self.pinch_held.borrow_mut());
                    for ev in held {
                        unsafe { super::viewer_edit::webkit_magnify(view, Retained::as_ptr(&ev) as *mut NSEvent, false) };
                    }
                }
                Step::DropHeld => self.pinch_held.borrow_mut().clear(),
            }
        }
        true
    }

    /// The event's pointer in the web view (points from its top-left) over the page zoom.
    fn pinch_point(&self, view: &NSView, e: &NSEvent) -> (f64, f64) {
        let p = view.convertPoint_fromView(e.locationInWindow(), None);
        let y = if view.isFlipped() { p.y } else { view.bounds().size.height - p.y };
        let pz: f64 = unsafe { msg_send![view, pageZoom] };
        let pz = if pz > 0.0 && pz.is_finite() { pz } else { 1.0 };
        (p.x / pz, y / pz)
    }

    /// Whether the pinch over this page goes to the page now (lab checks).
    #[cfg(feature = "lab")]
    pub fn page_has_pinch(&self) -> bool {
        self.pinch.borrow().page_has_it()
    }

    /// Whether this page takes its own pinch (`pinch=page`; known once the page is built).
    #[cfg(feature = "lab")]
    pub fn page_takes_pinch(&self) -> bool {
        self.pinch.borrow().takes()
    }

    /// The page's height (CSS pixels; shown times the page zoom): the island grows or shrinks to it.
    fn measure_web(&self, w: &NSView) {
        let me = self.me.clone();
        let block = block2::RcBlock::new(move |v: *mut AnyObject, _e: *mut AnyObject| {
            let Some(me) = me.upgrade() else { return };
            if v.is_null() {
                return;
            }
            let h: f64 = unsafe { msg_send![&*v, doubleValue] };
            if h > 0.0 && Some(h) != me.web_height.get() {
                me.web_height.set(Some(h));
                me.resized();
            }
        });
        let js = "(()=>{const b=document.body;if(!b)return 0;const c=getComputedStyle(b);return Math.ceil(b.getBoundingClientRect().height+parseFloat(c.marginTop)+parseFloat(c.marginBottom))})()";
        unsafe {
            let _: () = msg_send![w, evaluateJavaScript: &*ns(js), completionHandler: &*block];
        }
    }

    fn build_text(&self) -> Retained<NSView> {
        let mtm = mtm();
        let sv = PinchScroll::new(self.pinch_ended());
        sv.setDrawsBackground(false);
        sv.setHasVerticalScroller(true);
        sv.setScrollerStyle(objc2_app_kit::NSScrollerStyle::Overlay);
        sv.setScrollerKnobStyle(objc2_app_kit::NSScrollerKnobStyle::Light);
        sv.setAutohidesScrollers(true);
        // Zoom: pinch and ⌘+ / ⌘− magnify; zoomed in, the lines keep their breaks and two fingers pan.
        sv.setHasHorizontalScroller(true);
        sv.setAllowsMagnification(true);
        sv.setMinMagnification(zoom::MIN);
        sv.setMaxMagnification(zoom::MAX);
        // TextKit 1: code blocks and tables are text blocks (backgrounds, cells).
        let tv = super::viewer_edit::text_view(mtm);
        tv.setDrawsBackground(false);
        tv.setEditable(false);
        tv.setSelectable(true);
        tv.setTextContainerInset(CGSize::new(4.0, 2.0));
        if let Some(tc) = unsafe { tv.textContainer() } {
            tc.setWidthTracksTextView(true);
        }
        tv.setVerticallyResizable(true);
        tv.setMaxSize(CGSize::new(1.0e7, 1.0e7));
        // Its width is set by the zoom (`fit_text_width`): the natural width, or wider zoomed out.
        tv.setAutoresizingMask(objc2_app_kit::NSAutoresizingMaskOptions::ViewNotSizable);
        unsafe {
            let cursor = objc2_app_kit::NSCursor::pointingHandCursor();
            let blue = look::blue();
            let link = NSDictionary::<NSString, AnyObject>::from_slices(&[&*ns("NSColor"), &*ns("NSCursor")], &[any(&*blue), any(&*cursor)]);
            tv.setLinkTextAttributes(Some(&link));
            let sel_bg = look::white(0.22);
            let sel = NSDictionary::<NSString, AnyObject>::from_slices(&[&*ns("NSBackgroundColor")], &[any(&*sel_bg)]);
            tv.setSelectedTextAttributes(&sel);
        }
        sv.setDocumentView(Some(&tv));
        // A two-finger double-tap is still AppKit's smart magnify: read its zoom back when it settles.
        self.observe_zoom(&sv, unsafe { objc2_app_kit::NSScrollViewDidEndLiveMagnifyNotification });
        *self.text_view.borrow_mut() = Some(tv.clone());
        let loaded = self.loaded_text.borrow().clone();
        if let Some(t) = loaded {
            set_text(&tv, &t);
        } else if !self.text_loading.get() {
            self.load_text_async();
        }
        Retained::into_super(sv)
    }

    fn load_text_async(&self) {
        self.text_loading.set(true);
        let gen = self.generation.get();
        let path = self.path.clone();
        let kind = self.kind();
        let back = unsafe { MainOnly::new(self.me.clone()) };
        std::thread::spawn(move || {
            let t = objc2::rc::autoreleasepool(|_| unsafe { MainOnly::new(viewer_text::read_text(&path, &kind)) });
            sys::soon(move || {
                let (back, t) = (back.into_inner(mtm()), t.into_inner(mtm()));
                let Some(me) = back.upgrade() else { return };
                if me.generation.get() != gen {
                    return;
                }
                me.text_loading.set(false);
                let t: Retained<NSAttributedString> = Retained::into_super(t);
                *me.loaded_text.borrow_mut() = Some(t.clone());
                if let Some(tv) = me.text_view.borrow().clone() {
                    set_text(&tv, &t);
                }
                me.resized();
                me.apply_restore();
                me.report_drawn();
            });
        });
    }

    // MARK: Lifecycle

    /// A still of the viewer at `size` (shown while the shape flies open; also the offscreen renders).
    pub fn snapshot(&self, size: Size) -> Option<Image> {
        let r = self.make_view(size);
        r.layoutSubtreeIfNeeded();
        let rep: Retained<NSBitmapImageRep> = r.bitmapImageRepForCachingDisplayInRect(r.bounds())?;
        r.cacheDisplayInRect_toBitmapImageRep(r.bounds(), &rep);
        let rb = r.bounds();
        let kind = self.kind();
        let content = self.content.borrow().clone();
        if kind == ViewerKind::Pdf {
            if let (Some(v), Some(ctx)) = (content.as_ref(), NSGraphicsContext::graphicsContextWithBitmapImageRep(&rep)) {
                let url = file_url(&self.path);
                // SAFETY: CoreGraphics on a live bitmap context; the document is owned and released.
                unsafe {
                    if let Some(doc) = Cf::new(CGPDFDocumentCreateWithURL(&*url as *const NSURL as Ref)) {
                        let cg = &*ctx.CGContext() as *const _ as Ref;
                        let f = v.convertRect_toView(v.bounds(), Some(&r));
                        let box_y_up = CGRect::new(CGPoint::new(f.origin.x, rb.size.height - f.origin.y - f.size.height), f.size);
                        CGContextSaveGState(cg);
                        CGContextClipToRect(cg, box_y_up);
                        CGContextSetFillColorWithColor(cg, &*look::black().CGColor() as *const _ as Ref);
                        CGContextFillRect(cg, box_y_up);
                        let mut y = f.origin.y + PDF_INSET; // y down, in the root's coordinates
                        let pages = CGPDFDocumentGetNumberOfPages(doc.raw()).max(1);
                        for i in 1..=pages {
                            let page = CGPDFDocumentGetPage(doc.raw(), i);
                            if y >= f.origin.y + f.size.height || page.is_null() {
                                break;
                            }
                            let b = CGPDFPageGetBoxRect(page, CROP_BOX);
                            let w = f.size.width - 2.0 * PDF_INSET;
                            let h = b.size.height * w / b.size.width.max(1.0);
                            let pr = CGRect::new(CGPoint::new(f.origin.x + PDF_INSET, rb.size.height - y - h), CGSize::new(w, h));
                            CGContextSetFillColorWithColor(cg, &*look::white(1.0).CGColor() as *const _ as Ref);
                            CGContextFillRect(cg, pr);
                            CGContextSaveGState(cg);
                            CGContextTranslateCTM(cg, pr.origin.x, pr.origin.y);
                            CGContextScaleCTM(cg, w / b.size.width, h / b.size.height);
                            CGContextTranslateCTM(cg, -b.origin.x, -b.origin.y);
                            CGContextDrawPDFPage(cg, page);
                            CGContextRestoreGState(cg);
                            y += h + PDF_GAP;
                        }
                        CGContextRestoreGState(cg);
                        ctx.flushGraphics();
                    }
                }
            }
        }
        // Out-of-process or layer-only content does not draw through cacheDisplay: paint the first video frame.
        let poster = self.poster.borrow().clone();
        let video = self.video.borrow().clone();
        if let (Some(poster), Some(v), Some(ctx)) = (poster, video, NSGraphicsContext::graphicsContextWithBitmapImageRep(&rep)) {
            let f = v.convertRect_toView(v.bounds(), Some(&r));
            let flipped = CGRect::new(CGPoint::new(f.origin.x, rb.size.height - f.origin.y - f.size.height), f.size);
            let a = poster.height() as f64 / poster.width().max(1) as f64;
            let mut pr = flipped;
            if flipped.size.width * a > flipped.size.height {
                pr.size.width = flipped.size.height / a;
            } else {
                pr.size.height = flipped.size.width * a;
            }
            pr.origin = CGPoint::new(
                flipped.origin.x + flipped.size.width / 2.0 - pr.size.width / 2.0,
                flipped.origin.y + flipped.size.height / 2.0 - pr.size.height / 2.0,
            );
            NSGraphicsContext::saveGraphicsState_class();
            NSGraphicsContext::setCurrentContext(Some(&ctx));
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(flipped, 10.0, 10.0).addClip();
            unsafe { CGContextDrawImage(&*ctx.CGContext() as *const _ as Ref, pr, poster.0.raw()) };
            ctx.flushGraphics();
            NSGraphicsContext::restoreGraphicsState_class();
        }
        let cg: Option<Retained<CGImage>> = unsafe { msg_send![&*rep, CGImage] };
        // SAFETY: retain the rep's image; the Image owns that reference.
        cg.and_then(|c| Cf::new(unsafe { CGImageRetain(&*c as *const CGImage as Ref) })).map(Image)
    }

    /// The viewer closed to its pill: media stop (nothing plays or animates at rest).
    pub fn pause(&self) {
        self.zoom_from_view(true);
        if let Some(a) = self.audio.borrow().as_ref() {
            a.pause();
        }
        if let Some(v) = self.video.borrow().as_ref() {
            let p: Option<Retained<AnyObject>> = unsafe { msg_send![&**v, player] };
            if let Some(p) = p {
                let _: () = unsafe { msg_send![&*p, pause] };
            }
        }
        if let Some(w) = self.web.borrow().as_ref() {
            let js = ns("document.querySelectorAll('video,audio').forEach(m=>m.pause())");
            let _: () = unsafe { msg_send![&**w, evaluateJavaScript: &*js, completionHandler: std::ptr::null::<AnyObject>()] };
        }
    }

    /// Stops the current content's media and work, and forgets its views (the root stays).
    fn drop_content(&self) {
        self.pause();
        if let Some(t) = self.zoom_observer.borrow_mut().take() {
            let center: Retained<AnyObject> = unsafe { msg_send![objc2::class!(NSNotificationCenter), defaultCenter] };
            let _: () = unsafe { msg_send![&*center, removeObserver: &*t] };
        }
        self.image_scroll.borrow_mut().take();
        if let Some(a) = self.audio.borrow_mut().take() {
            a.teardown();
        }
        if let Some(v) = self.video.borrow_mut().take() {
            let p: Option<Retained<AnyObject>> = unsafe { msg_send![&*v, player] };
            if let Some(p) = p {
                let _: () = unsafe { msg_send![&*p, replaceCurrentItemWithPlayerItem: std::ptr::null::<AnyObject>()] };
            }
        }
        if let Some(w) = self.web.borrow_mut().take() {
            super::viewer_edit::set_pinch_hook(&w, None);
            self.pinch_held.borrow_mut().clear();
            unsafe {
                let _: () = msg_send![&*w, stopLoading];
                let _: () = msg_send![&*w, setNavigationDelegate: std::ptr::null::<AnyObject>()];
            }
        }
        self.web_watcher.borrow_mut().take();
        if let Some(q) = self.quicklook.borrow_mut().take() {
            let _: () = unsafe { msg_send![&*q, close] };
        }
        self.pdf.borrow_mut().take();
        self.image_view.borrow_mut().take();
        self.text_view.borrow_mut().take();
        self.poster.borrow_mut().take();
        if let Some(c) = self.content.borrow_mut().take() {
            c.removeFromSuperview();
        }
    }

    /// The island left or changed file: stop everything and drop the views.
    pub fn teardown(&self) {
        self.generation.set(self.generation.get() + 1);
        self.text_loading.set(false);
        self.drop_content();
        if let Some(row) = self.action_row.borrow_mut().take() {
            row.removeFromSuperview();
        }
        if let Some(r) = self.root.borrow_mut().take() {
            r.removeFromSuperview();
        }
    }

    pub fn show_choice(&self, action: &str) {
        if let Some(r) = self.action_row.borrow().as_ref() {
            r.show_choice(action);
        }
    }

    // MARK: Viewer refresh

    /// The file no longer matches what was loaded (inode, size or modification time; gone or come back).
    pub fn is_stale(&self) -> bool {
        stamp(&self.path) != self.stamp
    }

    /// The stamp taken when the viewer was made (`None`: no file then).
    pub fn stamp(&self) -> Option<Stamp> {
        self.stamp
    }

    /// The content's scroll view (text, markdown, PDF, a picture).
    pub fn scroll_view(&self) -> Option<Retained<NSScrollView>> {
        if let Some(tv) = self.text_view.borrow().as_ref() {
            return tv.enclosingScrollView();
        }
        if let Some(sv) = self.image_scroll.borrow().as_ref() {
            return Some(sv.clone());
        }
        if let Some(p) = self.pdf.borrow().as_ref() {
            let doc: Option<Retained<NSView>> = unsafe { msg_send![&**p, documentView] };
            return doc.and_then(|d| d.enclosingScrollView());
        }
        None
    }

    /// Where the content is scrolled to now (`None`: nothing scrolls).
    pub fn scroll_offset(&self) -> Option<CGPoint> {
        self.scroll_view().map(|sv| sv.contentView().bounds().origin)
    }

    /// The place a rebuilt viewer still has to restore (`None` once applied).
    pub fn restore_offset(&self) -> Option<CGPoint> {
        self.restore_offset.get()
    }

    /// A scroll position to restore once the content is laid out (set before `make_view` on a rebuilt viewer).
    pub fn set_restore_offset(&self, p: Option<CGPoint>) {
        self.restore_offset.set(p);
        self.apply_restore();
    }

    /// Scroll to the restore offset, clamped to the new length, once the document has a height.
    fn apply_restore(&self) {
        let Some(o) = self.restore_offset.get() else { return };
        let Some(sv) = self.scroll_view() else { return };
        let Some(doc) = sv.documentView() else { return };
        let tv = self.text_view.borrow().clone();
        if let Some(tv) = &tv {
            if unsafe { tv.textStorage() }.map(|s| s.length()).unwrap_or(0) == 0 {
                return;
            }
        }
        if let Some(p) = self.pdf.borrow().as_ref() {
            let d: Option<Retained<AnyObject>> = unsafe { msg_send![&**p, document] };
            if d.is_none() {
                return;
            }
        }
        if let Some(tv) = &tv {
            // The text's full height first: clamping against a half-laid-out document would lose the place.
            if sv.contentView().bounds().size.width <= 0.0 {
                return;
            }
            unsafe {
                if let (Some(lm), Some(tc)) = (tv.layoutManager(), tv.textContainer()) {
                    lm.ensureLayoutForTextContainer(&tc);
                }
            }
            tv.sizeToFit();
        }
        doc.layoutSubtreeIfNeeded();
        let clip = sv.contentView();
        let max_y = (doc.frame().size.height - clip.bounds().size.height).max(0.0);
        clip.scrollToPoint(CGPoint::new(0.0, o.y.max(0.0).min(max_y)));
        sv.reflectScrolledClipView(&clip);
        self.restore_offset.set(None);
    }

    // MARK: Lab hooks

    pub fn action_row(&self) -> Option<Retained<ActionRow>> {
        self.action_row.borrow().clone()
    }
    #[cfg(feature = "lab")]
    pub fn audio_player(&self) -> Option<Retained<AudioPlayerView>> {
        self.audio.borrow().clone()
    }
    #[cfg(feature = "lab")]
    pub fn has_text(&self) -> bool {
        self.loaded_text.borrow().is_some()
    }
    /// The text view's string, its first `n` characters (lab checks of a reload).
    pub fn text_prefix(&self, n: usize) -> Option<String> {
        let tv = self.text_view.borrow().clone()?;
        Some(tv.string().to_string().chars().take(n).collect())
    }
    /// Whether the root holds a scroll view (text and markdown render in one).
    #[cfg(feature = "lab")]
    pub fn has_scroll_view(&self) -> bool {
        let Some(r) = self.root.borrow().clone() else { return false };
        let cls = objc2::class!(NSScrollView);
        r.subviews().iter().any(|v| unsafe { msg_send![&*v, isKindOfClass: cls] })
    }
    #[cfg(feature = "lab")]
    /// The next reload of this page is the app's own (a lab probe), not the page's: let it through once.
    pub fn allow_one_reload(&self) {
        if let Some(w) = self.web_watcher.borrow().as_ref() {
            w.ivars().allow_next.set(true);
        }
    }
    pub fn web_view(&self) -> Option<Retained<NSView>> {
        self.web.borrow().clone()
    }
    /// A Markdown or text file's text view (the copy button copies its words, bug note 2026-12-07T15-36-29).
    pub fn text_view(&self) -> Option<Retained<NSTextView>> {
        self.text_view.borrow().clone()
    }
    /// A picture's 100 % (one picture pixel on one screen pixel, `zoom::picture_native`) and the most it zooms.
    pub fn picture_native(&self) -> (f64, f64) {
        (self.picture_native.get(), self.picture_max.get())
    }

    /// A picture's scroll view (lab checks of the zoom's anchor).
    pub fn picture_scroll(&self) -> Option<Retained<NSScrollView>> {
        self.image_scroll.borrow().clone()
    }

    /// A picture's width in its document at zoom 1 and the zoom that shows it whole (`zoom::picture_fit`).
    pub fn picture_fit(&self) -> Option<zoom::PictureFit> {
        let sv = self.image_scroll.borrow().clone()?;
        let px = self.image_info.get().filter(|p| p.width > 0.0 && p.height > 0.0)?;
        let s = sv.frame().size;
        Some(zoom::picture_fit(px.width / 2.0, px.height / 2.0, s.width, s.height))
    }
}

/// Runs `js` in the web view `w`; `done` hears whether it returned exactly `true` (an error or anything else: false).
fn eval_bool(w: &NSView, js: &str, done: impl Fn(bool) + 'static) {
    let block = block2::RcBlock::new(move |v: *mut AnyObject, _e: *mut AnyObject| {
        let taken = !v.is_null() && unsafe {
            let is_num: bool = msg_send![&*v, isKindOfClass: objc2::class!(NSNumber)];
            is_num && { let b: bool = msg_send![&*v, boolValue]; b }
        };
        done(taken);
    });
    unsafe {
        let _: () = msg_send![w, evaluateJavaScript: &*ns(js), completionHandler: &*block];
    }
}

// MARK: Zoom (bug note 2026-11-04T19-07-48)

/// The zoom range for a kind of file (`None`: it does not zoom: audio, video, Quick Look, a missing file).
pub fn zoom_range(kind: &ViewerKind) -> Option<Range> {
    match kind {
        ViewerKind::Markdown | ViewerKind::Text(_) | ViewerKind::Pdf | ViewerKind::Html => Some(Range::CONTENT),
        ViewerKind::Image => Some(Range::PICTURE),
        _ => None,
    }
}

/// A picture's scroll view: it magnifies (pinch, ⌘-scroll, ⌘+) and pans; nothing shows at rest. Zoomed out below
/// the width, the picture sits in the middle (`CenteringClip`).
fn zoom_scroll_view(on_end: Rc<dyn Fn()>) -> Retained<NSScrollView> {
    let sv = PinchScroll::new(on_end);
    let clip = CenteringClip::new(CGRect::ZERO);
    clip.setDrawsBackground(false);
    sv.setContentView(&clip);
    sv.setDrawsBackground(false);
    sv.setHasVerticalScroller(true);
    sv.setHasHorizontalScroller(true);
    sv.setScrollerStyle(objc2_app_kit::NSScrollerStyle::Overlay);
    sv.setScrollerKnobStyle(objc2_app_kit::NSScrollerKnobStyle::Light);
    sv.setAutohidesScrollers(true);
    sv.setAllowsMagnification(true);
    sv.setMinMagnification(Range::PICTURE.min);
    sv.setMaxMagnification(zoom::PICTURE_CEIL);
    sv
}

/// Magnify to `m` (no change, no work). `anchor_top_left`: text keeps the top-left of what shows where it is (the
/// line being read stays put; a fit or zoom at the top keeps the title); else a key zooms about the middle.
fn set_magnification(sv: &NSScrollView, m: f64, centered: bool, anchor_top_left: bool) {
    if (sv.magnification() - m).abs() < 1e-4 {
        return;
    }
    let b = sv.contentView().bounds();
    if anchor_top_left {
        sv.setMagnification_centeredAtPoint(m, b.origin);
    } else if centered {
        sv.setMagnification_centeredAtPoint(m, CGPoint::new(b.origin.x + b.size.width / 2.0, b.origin.y + b.size.height / 2.0));
    } else {
        sv.setMagnification(m);
    }
}

impl FileViewer {
    /// Resized by hand (night 1107, bug note 2026-11-07T01-40-23): text is laid out again at the new width, so it
    /// rewraps there instead of scaling (`apply_text_zoom` takes the next width as its own); the zoom stays.
    pub fn reflow(&self) {
        self.natural_w.set(None);
        *self.measured.borrow_mut() = None;
    }

    /// The zoom Toby chose for this file (1: as first laid out).
    pub fn zoom(&self) -> f64 {
        self.zoom.get()
    }

    /// What the view shows now and its fit: (magnification or scale, fit-to-width factor); `None` before it is laid
    /// out or for kinds that do not zoom. Text and pictures: the scroll view's magnification; PDF: its scale over the
    /// size-to-fit scale; a page: page zoom × pinch magnification.
    pub fn zoom_state(&self) -> Option<(f64, f64)> {
        match self.kind() {
            ViewerKind::Markdown | ViewerKind::Text(_) => {
                let sv = self.text_view.borrow().as_ref()?.enclosingScrollView()?;
                let vw = sv.frame().size.width;
                let natural = self.natural_w.get()?;
                Some((sv.magnification(), zoom::fit_width(natural, vw)))
            }
            ViewerKind::Image => Some((self.image_scroll.borrow().as_ref()?.magnification(), 1.0)),
            ViewerKind::Pdf => {
                let v = self.pdf.borrow().clone()?;
                let doc: Option<Retained<AnyObject>> = unsafe { msg_send![&*v, document] };
                doc?;
                let auto: bool = unsafe { msg_send![&*v, autoScales] };
                if auto {
                    return Some((1.0, 1.0));
                }
                let fit: f64 = unsafe { msg_send![&*v, scaleFactorForSizeToFit] };
                let scale: f64 = unsafe { msg_send![&*v, scaleFactor] };
                (fit > 0.0).then_some((scale, fit))
            }
            ViewerKind::Html => {
                let w = self.web.borrow().clone()?;
                let (pz, m): (f64, f64) = unsafe { (msg_send![&*w, pageZoom], msg_send![&*w, magnification]) };
                Some((pz * m, 1.0))
            }
            _ => None,
        }
    }


    /// ⌘+ / ⌘− / ⌘0 while the viewer's panel is key.
    fn handle_key(&self, e: &NSEvent) -> bool {
        let chars = e.charactersIgnoringModifiers().map(|s| s.to_string()).unwrap_or_default();
        let f = e.modifierFlags();
        let other = f.contains(objc2_app_kit::NSEventModifierFlags::Control) || f.contains(objc2_app_kit::NSEventModifierFlags::Option);
        match zoom::key_for(&chars, f.contains(objc2_app_kit::NSEventModifierFlags::Command), other) {
            Some(k) => self.zoom_key(k),
            None => false,
        }
    }

    /// A zoom key: from what the view shows now (a pinch included), one step. False for kinds that do not zoom.
    pub fn zoom_key(&self, k: zoom::Key) -> bool {
        let Some(r) = self.range() else { return false };
        self.zoom_from_view(false);
        let z = if matches!(self.kind(), ViewerKind::Image) {
            zoom::apply_on(&zoom::picture_steps(self.picture_native.get()), self.zoom.get(), k, r)
        } else {
            zoom::apply(self.zoom.get(), k, r)
        };
        self.set_zoom(z)
    }

    /// Zoom to `z` (within the kind's range), remember it for the file, and let the island follow the height.
    pub fn set_zoom(&self, z: f64) -> bool {
        let kind = self.kind();
        let Some(r) = self.range() else { return false };
        self.zoom.set(r.clamp(z));
        self.apply_zoom(true);
        self.remember_zoom();
        if matches!(kind, ViewerKind::Markdown | ViewerKind::Text(_)) {
            self.resized();
        }
        true
    }

    /// The chosen zoom onto the view: `zoom × fit` where the content scales with the viewer's width.
    fn apply_zoom(&self, centered: bool) {
        self.zoom_applying.set(true);
        match self.kind() {
            ViewerKind::Markdown | ViewerKind::Text(_) => self.apply_text_zoom(centered),
            ViewerKind::Image => self.apply_image_zoom(centered),
            ViewerKind::Pdf => self.apply_pdf_zoom(),
            ViewerKind::Html => self.apply_web_zoom(),
            _ => {}
        }
        self.zoom_applying.set(false);
    }

    /// Text: laid out once at the viewer's first width (`natural_w`); a wider or narrower viewer scales it (fit to
    /// width) instead of reflowing it.
    fn apply_text_zoom(&self, centered: bool) {
        let Some(tv) = self.text_view.borrow().clone() else { return };
        let Some(sv) = tv.enclosingScrollView() else { return };
        let vw = sv.frame().size.width;
        if vw <= 0.0 {
            return;
        }
        let natural = match self.natural_w.get() {
            Some(n) => n,
            None => {
                self.natural_w.set(Some(vw));
                vw
            }
        };
        let fit = zoom::fit_width(natural, vw);
        sv.setMinMagnification(Range::CONTENT.min * fit);
        sv.setMaxMagnification(Range::CONTENT.max * fit);
        set_magnification(&sv, zoom::effective(self.zoom.get(), fit), centered, true);
        self.fit_text_width(&tv, &sv);
    }

    /// The text's width for the magnification: natural zoomed in (it pans), wider zoomed out (it still fills).
    fn fit_text_width(&self, tv: &NSTextView, sv: &NSScrollView) {
        let vw = sv.frame().size.width;
        let natural = self.natural_w.get().unwrap_or(vw);
        let w = zoom::layout_width(natural, vw, sv.magnification()).floor().max(1.0);
        let f = tv.frame();
        if (f.size.width - w).abs() > 0.5 {
            tv.setFrameSize(CGSize::new(w, f.size.height));
            tv.sizeToFit();
        }
    }

    /// A picture at 1 fits its scroll view's width (`zoom::picture_fit`): a tall one is a taller document that
    /// scrolls from the top; zoomed in, it is magnified and pans; zoomed out, down to the whole picture.
    fn apply_image_zoom(&self, centered: bool) {
        let (Some(sv), Some(iv)) = (self.image_scroll.borrow().clone(), self.image_view.borrow().clone()) else { return };
        let Some(doc) = sv.documentView() else { return };
        let size = sv.frame().size;
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let px = self.image_info.get().filter(|p| p.width > 0.0 && p.height > 0.0);
        let fit = match px {
            Some(px) => zoom::picture_fit(px.width / 2.0, px.height / 2.0, size.width, size.height),
            None => zoom::picture_fit(0.0, 0.0, size.width, size.height),
        };
        let want = CGSize::new(fit.doc_w, fit.doc_h.ceil());
        if doc.frame().size != want {
            doc.setFrame(CGRect::new(CGPoint::new(0.0, 0.0), want));
        }
        if iv.frame().size != want {
            iv.setFrame(CGRect::new(CGPoint::new(0.0, 0.0), want));
        }
        let backing = iv.window().map(|w| w.backingScaleFactor()).filter(|b| *b > 0.0).unwrap_or(2.0);
        let native = px.map(|px| zoom::picture_native(px.width, backing, fit.shown_w)).unwrap_or(1.0);
        let r = zoom::picture_range_native(fit.whole, native);
        self.picture_min.set(r.min);
        self.picture_max.set(r.max);
        self.picture_native.set(native);
        sv.setMinMagnification(r.min);
        sv.setMaxMagnification(r.max);
        self.zoom.set(r.clamp(self.zoom.get()));
        set_magnification(&sv, self.zoom.get(), centered, false);
    }

    /// The zoom range for this viewer: a picture's goes out to the whole picture (`zoom::picture_range`).
    fn range(&self) -> Option<Range> {
        let kind = self.kind();
        let r = zoom_range(&kind)?;
        Some(if matches!(kind, ViewerKind::Image) { Range { min: self.picture_min.get(), max: self.picture_max.get() } } else { r })
    }

    /// A picture's double-click at `p` (document points): at its fit, in to its 100 % there (2× for a small one);
    /// zoomed, back to the fit.
    pub fn double_click(&self, p: CGPoint) {
        let Some(sv) = self.image_scroll.borrow().clone() else { return };
        let Some(r) = self.range() else { return };
        self.zoom_from_view(false);
        self.zoom.set(r.clamp(zoom::picture_double_click(self.zoom.get(), self.picture_native.get())));
        self.zoom_applying.set(true);
        if zoom::same(self.zoom.get(), 1.0) {
            set_magnification(&sv, 1.0, true, false);
        } else {
            sv.setMagnification_centeredAtPoint(self.zoom.get(), p);
        }
        self.zoom_applying.set(false);
        self.remember_zoom();
    }

    /// ⌘-scroll over the viewer (`command_scroll`; `p` in window coordinates): zooms about the pointer where the view
    /// can (text, pictures, pages), else about the middle (PDF). True when taken: nothing under it scrolls.
    pub fn zoom_scroll(&self, e: &NSEvent, p: CGPoint) -> bool {
        let kind = self.kind();
        let Some(r) = self.range() else { return false };
        let (phase, momentum) = (e.phase(), e.momentumPhase());
        let ended = phase.contains(objc2_app_kit::NSEventPhase::Ended) || phase.contains(objc2_app_kit::NSEventPhase::Cancelled);
        let precise = e.hasPreciseScrollingDeltas();
        // Momentum after the fingers lift does not keep zooming (it is hard to stop where you meant).
        let f = if momentum.is_empty() { zoom::scroll_factor(e.scrollingDeltaY(), precise) } else { 1.0 };
        if !zoom::same(f, 1.0) {
            match kind {
                ViewerKind::Image | ViewerKind::Markdown | ViewerKind::Text(_) => {
                    let sv = if matches!(kind, ViewerKind::Image) {
                        self.image_scroll.borrow().clone()
                    } else {
                        self.text_view.borrow().as_ref().and_then(|t| t.enclosingScrollView())
                    };
                    let Some(sv) = sv else { return false };
                    let m = (sv.magnification() * f).clamp(sv.minMagnification(), sv.maxMagnification());
                    let at = sv.contentView().convertPoint_fromView(p, None);
                    sv.setMagnification_centeredAtPoint(m, at);
                    self.zoom_from_view(false);
                    if !matches!(kind, ViewerKind::Image) {
                        if let Some(tv) = self.text_view.borrow().clone() {
                            self.fit_text_width(&tv, &sv);
                        }
                    }
                }
                ViewerKind::Html => {
                    let Some(w) = self.web.borrow().clone() else { return false };
                    let (pz, m): (f64, f64) = unsafe { (msg_send![&*w, pageZoom], msg_send![&*w, magnification]) };
                    let pz = if pz > 0.0 { pz } else { 1.0 };
                    let to = r.clamp(pz * m * f) / pz;
                    let at: CGPoint = w.convertPoint_fromView(p, None);
                    let _: () = unsafe { msg_send![&*w, setMagnification: to, centeredAtPoint: at] };
                    self.zoom_from_view(false);
                }
                ViewerKind::Pdf => {
                    self.zoom_from_view(false);
                    self.zoom.set(r.clamp(self.zoom.get() * f));
                    self.apply_zoom(false);
                }
                _ => return false,
            }
        }
        if ended || !precise {
            self.remember_zoom();
            // Text's island follows its height once, at the end (as after a pinch), not on every step.
            if matches!(kind, ViewerKind::Markdown | ViewerKind::Text(_)) {
                self.resized();
            }
        }
        true
    }

    /// PDF: at 1 PDFView fits the page width itself (`autoScales`); zoomed, the scale is that fit times the zoom.
    fn apply_pdf_zoom(&self) {
        let Some(v) = self.pdf.borrow().clone() else { return };
        let doc: Option<Retained<AnyObject>> = unsafe { msg_send![&*v, document] };
        if doc.is_none() {
            return;
        }
        let z = self.zoom.get();
        unsafe {
            let fit: f64 = msg_send![&*v, scaleFactorForSizeToFit];
            // PDFView's own pinch stops at the viewer's range, so what the fingers leave is what a layout keeps
            // (it went to PDFView's 8.5× and sprang back to 4× on the next layout).
            if fit > 0.0 {
                let _: () = msg_send![&*v, setMinScaleFactor: fit * Range::CONTENT.min];
                let _: () = msg_send![&*v, setMaxScaleFactor: fit * Range::CONTENT.max];
            }
            if zoom::same(z, 1.0) {
                let auto: bool = msg_send![&*v, autoScales];
                if !auto {
                    let _: () = msg_send![&*v, setAutoScales: true];
                }
                return;
            }
            if fit <= 0.0 {
                return;
            }
            let _: () = msg_send![&*v, setAutoScales: false];
            let cur: f64 = msg_send![&*v, scaleFactor];
            if (cur - fit * z).abs() > 1e-4 {
                let _: () = msg_send![&*v, setScaleFactor: fit * z];
            }
        }
    }

    /// A page: the page zoom (it reflows, as a browser's ⌘+); a pinch's magnification folds into it on the next key.
    fn apply_web_zoom(&self) {
        let Some(w) = self.web.borrow().clone() else { return };
        let z = self.zoom.get();
        let pz: f64 = unsafe { msg_send![&*w, pageZoom] };
        if zoom::same(pz, z) {
            return;
        }
        unsafe {
            let _: () = msg_send![&*w, setMagnification: 1.0f64, centeredAtPoint: CGPoint::new(0.0, 0.0)];
            let _: () = msg_send![&*w, setPageZoom: z];
        }
        self.measure_web(&w);
    }

    /// The chosen zoom read back from the view (after a pinch); `save` writes it to the file's memory.
    fn zoom_from_view(&self, save: bool) {
        if self.zoom_applying.get() {
            return;
        }
        let Some(r) = self.range() else { return };
        if let Some((shown, fit)) = self.zoom_state() {
            self.zoom.set(zoom::user_zoom(shown, fit, r));
        }
        if save {
            self.remember_zoom();
        }
    }

    /// Writes the zoom for this file when it changed since the last write (`viewer-zoom.json`).
    fn remember_zoom(&self) {
        if zoom_range(&self.kind()).is_none() || zoom::same(self.zoom.get(), self.saved_zoom.get()) {
            return;
        }
        match zoom::remember(&zoom::Memory::default_path(), &self.path, self.zoom.get()) {
            Ok(_) => self.saved_zoom.set(self.zoom.get()),
            Err(e) => eprintln!("viewer: zoom not saved: {e}"),
        }
    }

    /// A pinch ended (text, pictures) or PDFView's scale moved: read the zoom back.
    fn observe_zoom(&self, view: &NSView, name: &NSString) {
        let me = self.me.clone();
        let block = block2::RcBlock::new(move |_n: *mut AnyObject| {
            if let Some(me) = me.upgrade() {
                me.zoom_noticed();
            }
        });
        unsafe {
            let center: Retained<AnyObject> = msg_send![objc2::class!(NSNotificationCenter), defaultCenter];
            let t: Retained<AnyObject> = msg_send![&*center, addObserverForName: name, object: view, queue: std::ptr::null::<AnyObject>(), usingBlock: &*block];
            *self.zoom_observer.borrow_mut() = Some(t);
        }
    }

    /// What a text's or picture's scroll view calls when the fingers lift (`PinchScroll`).
    fn pinch_ended(&self) -> Rc<dyn Fn()> {
        let me = self.me.clone();
        Rc::new(move || {
            if let Some(me) = me.upgrade() {
                me.zoom_noticed();
            }
        })
    }

    fn zoom_noticed(&self) {
        match self.kind() {
            // Every step of a PDF pinch: kept, written when the viewer closes or on a key.
            ViewerKind::Pdf => self.zoom_from_view(false),
            ViewerKind::Markdown | ViewerKind::Text(_) => {
                self.zoom_from_view(true);
                let tv = self.text_view.borrow().clone();
                if let Some(tv) = tv {
                    if let Some(sv) = tv.enclosingScrollView() {
                        self.fit_text_width(&tv, &sv);
                    }
                }
                self.resized();
            }
            _ => self.zoom_from_view(true),
        }
    }
}

fn set_text(tv: &NSTextView, t: &NSAttributedString) {
    if let Some(s) = unsafe { tv.textStorage() } {
        s.setAttributedString(t);
    }
}

fn message_view(title: &str, detail: &str) -> Retained<NSView> {
    let mtm = mtm();
    let v = FlippedView::new(CGRect::ZERO);
    let t = NSTextField::labelWithString(&ns(title), mtm);
    t.setFont(Some(&look::body_strong()));
    t.setTextColor(Some(&look::ink()));
    let d = NSTextField::labelWithString(&ns(detail), mtm);
    d.setFont(Some(&look::small_font()));
    d.setTextColor(Some(&look::ink2()));
    d.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
    t.setFrame(cgr(Rect::new(0.0, 0.0, 280.0, 20.0)));
    d.setFrame(cgr(Rect::new(0.0, 22.0, 280.0, 18.0)));
    d.setAutoresizingMask(objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable);
    t.setAutoresizingMask(objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable);
    v.addSubview(&t);
    v.addSubview(&d);
    Retained::into_super(v)
}

/// The first page's top, whatever scale or frame PDFView settled on.
fn to_top(v: &NSView) {
    unsafe {
        let _: () = msg_send![v, layoutDocumentView];
        let doc: Option<Retained<AnyObject>> = msg_send![v, document];
        let Some(doc) = doc else { return };
        let page: Option<Retained<AnyObject>> = msg_send![&*doc, pageAtIndex: 0usize];
        let Some(page) = page else { return };
        let box_kind: isize = msg_send![v, displayBox];
        let b: CGRect = msg_send![&*page, boundsForBox: box_kind];
        let r = CGRect::new(CGPoint::new(b.origin.x, b.origin.y + b.size.height - 1.0), CGSize::new(1.0, 1.0));
        let _: () = msg_send![v, goToRect: r, onPage: &*page];
    }
}

/// Page sizes from the PDF's page dictionaries (no rendering).
pub fn pdf_page_sizes(path: &Path, limit: usize) -> Vec<CGSize> {
    let url = file_url(path);
    // SAFETY: CoreGraphics reads; the document is owned and released.
    unsafe {
        let Some(doc) = Cf::new(CGPDFDocumentCreateWithURL(&*url as *const NSURL as Ref)) else { return vec![] };
        let n = CGPDFDocumentGetNumberOfPages(doc.raw()).min(limit);
        (1..=n)
            .filter_map(|i| {
                let p = CGPDFDocumentGetPage(doc.raw(), i);
                if p.is_null() {
                    return None;
                }
                let b = CGPDFPageGetBoxRect(p, CROP_BOX);
                Some(if CGPDFPageGetRotationAngle(p) % 180 == 0 { b.size } else { CGSize::new(b.size.height, b.size.width) })
            })
            .collect()
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Affine {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    tx: f64,
    ty: f64,
}

unsafe impl objc2::Encode for Affine {
    const ENCODING: objc2::Encoding = objc2::Encoding::Struct(
        "CGAffineTransform",
        &[f64::ENCODING, f64::ENCODING, f64::ENCODING, f64::ENCODING, f64::ENCODING, f64::ENCODING],
    );
}

/// Height over width of the first video track, as shown (its transform applied).
pub fn video_aspect(path: &Path) -> Option<f64> {
    objc2::rc::autoreleasepool(|_| unsafe {
        let asset_cls = AnyClass::get(c"AVURLAsset")?;
        let asset: Retained<AnyObject> = msg_send![asset_cls, URLAssetWithURL: &*file_url(path), options: std::ptr::null::<AnyObject>()];
        let tracks: Retained<objc2_foundation::NSArray<AnyObject>> = msg_send![&*asset, tracksWithMediaType: objc2_av_foundation::AVMediaTypeVideo?];
        let t = tracks.firstObject()?;
        let s: CGSize = msg_send![&*t, naturalSize];
        let m: Affine = msg_send![&*t, preferredTransform];
        let (w, h) = ((m.a * s.width + m.c * s.height).abs(), (m.b * s.width + m.d * s.height).abs());
        (w > 0.0).then(|| h / w)
    })
}

/// The first frame of a video, as shown (its transform applied), at most 1800 px.
pub fn video_poster(path: &Path) -> Option<Image> {
    objc2::rc::autoreleasepool(|_| unsafe {
        let asset_cls = AnyClass::get(c"AVURLAsset")?;
        let asset: Retained<AnyObject> = msg_send![asset_cls, URLAssetWithURL: &*file_url(path), options: std::ptr::null::<AnyObject>()];
        let g: Retained<AnyObject> = msg_send![AnyClass::get(c"AVAssetImageGenerator")?, assetImageGeneratorWithAsset: &*asset];
        let _: () = msg_send![&*g, setAppliesPreferredTrackTransform: true];
        let _: () = msg_send![&*g, setMaximumSize: CGSize::new(1800.0, 1800.0)];
        let zero = objc2_core_media::kCMTimeZero;
        let img: *mut CGImage = msg_send![&*g, copyCGImageAtTime: zero, actualTime: std::ptr::null_mut::<objc2_core_media::CMTime>(), error: std::ptr::null_mut::<*mut AnyObject>()];
        Cf::new(img as Ref).map(Image)
    })
}

// ---- load report (night 1120, `model::viewer_loaded`): what the viewer actually showed, told to the island ----

#[derive(Default)]
struct LoadReport {
    /// The last outcome reported, or one held for its paint verdict (`awaiting_paint`).
    outcome: Option<Outcome>,
    on_loaded: Option<Rc<dyn Fn()>>,
    bridge: Option<Retained<ReportBridge>>,
    /// The late-paint watch's handler (`viewer_paint::WATCH_HANDLER`).
    watch: Option<Retained<ReportBridge>>,
    /// What was reported for the page shown before the navigation in flight (`paint_restart`).
    before_nav: Option<Outcome>,
}

impl FileViewer {
    /// Called each time what the viewer shows is known (or changes: a page resource that fails later).
    pub fn set_on_loaded(&self, f: Rc<dyn Fn()>) {
        self.load.borrow_mut().on_loaded = Some(f);
    }

    /// What was reported; `None` while a page's report is held for its paint verdict (review 15 Dec: nothing reads a
    /// held "ok" before the look).
    pub fn load_outcome(&self) -> Option<Outcome> {
        self.load.borrow().outcome.clone().filter(|o| !o.awaiting_paint)
    }

    fn load_done(&self, o: Outcome) {
        let f = {
            let mut l = self.load.borrow_mut();
            l.outcome = Some(o);
            l.on_loaded.clone()
        };
        if let Some(f) = f {
            f();
        }
    }

    /// Content drawn at once (text read, a picture, a player, QuickLook) is reported here; a PDF reports when its
    /// document opens, text read later when it arrives, a page from its load script or a failed navigation.
    fn report_drawn(&self) {
        let kind = self.kind();
        let ok = match kind {
            ViewerKind::Markdown | ViewerKind::Text(_) => {
                if self.loaded_text.borrow().is_none() {
                    return;
                }
                true
            }
            ViewerKind::Image => self.image_view.borrow().as_ref().is_some_and(|v| v.image().is_some()),
            ViewerKind::Audio | ViewerKind::Video | ViewerKind::Other => true,
            ViewerKind::Missing => false,
            ViewerKind::Pdf | ViewerKind::Html => return,
        };
        if self.load.borrow().outcome.as_ref().is_some_and(|o| o.ok == ok) {
            return;
        }
        self.load_done(Outcome::new(ok, &kind));
    }

    /// The load script (`viewer_loaded::LOAD_SCRIPT`) and its handler; navigation starts and failures from `watcher`;
    /// the late-paint watch's handler, in its own script world (`viewer_paint::WATCH_WORLD`), out of the page's reach.
    fn add_load_report(&self, cfg: &AnyObject, watcher: &WebLoadWatcher) {
        let me = self.me.clone();
        watcher.set_on_started(Box::new(move || {
            if let Some(m) = me.upgrade() {
                m.paint_restart();
            }
        }));
        let me = self.me.clone();
        watcher.set_on_failed(Box::new(move |url, provisional| {
            if let Some(m) = me.upgrade() {
                m.navigation_failed(url.as_deref(), provisional);
            }
        }));
        let me = self.me.clone();
        let bridge = ReportBridge::new(Rc::new(move |v| {
            if let Some(m) = me.upgrade() {
                let nav_failed = m.web_watcher.borrow().as_ref().is_some_and(|w| w.ivars().nav_failed.get());
                let mut o = m.current_outcome().filter(|o| o.kind == "html").unwrap_or_else(|| Outcome::new(true, &ViewerKind::Html));
                // A page judged blank stays not ok (bug note 2026-12-15T00-36-27): its load script ran, nothing drew.
                // So does a page whose navigation failed.
                o.ok = !nav_failed && o.blank.is_none();
                o.add_script_report(&v);
                if m.current_outcome().as_ref() != Some(&o) {
                    m.report_or_hold(o);
                }
            }
        }));
        let me = self.me.clone();
        let watch = ReportBridge::new(Rc::new(move |v| {
            if let Some(m) = me.upgrade() {
                m.paint_poked(&v);
            }
        }));
        unsafe {
            let ucc: Retained<AnyObject> = msg_send![cfg, userContentController];
            let _: () = msg_send![&*ucc, addScriptMessageHandler: &*bridge, name: &*ns(HANDLER)];
            if let Some(world) = paint_world() {
                let _: () = msg_send![&*ucc, addScriptMessageHandler: &*watch, contentWorld: &*world, name: &*ns(paint::WATCH_HANDLER)];
            }
            if let Some(us_cls) = class(c"WKUserScript") {
                let us: Retained<AnyObject> = msg_send![msg_send![us_cls, alloc], initWithSource: &*ns(LOAD_SCRIPT), injectionTime: 0isize, forMainFrameOnly: true];
                let _: () = msg_send![&*ucc, addUserScript: &*us];
            }
        }
        let mut l = self.load.borrow_mut();
        l.bridge = Some(bridge);
        l.watch = Some(watch);
    }

    // ---- paint check (bug notes 2026-12-15T00-36-27, 00-44-34; review 15 Dec; `model::viewer_paint`) ----

    /// The outcome as it stands, a held one included (`load_outcome` shows only what was reported).
    fn current_outcome(&self) -> Option<Outcome> {
        self.load.borrow().outcome.clone()
    }

    /// A page outcome waiting for its paint verdict is kept, not reported: "loaded" only once something was seen.
    fn report_or_hold(&self, o: Outcome) {
        if o.awaiting_paint {
            self.load.borrow_mut().outcome = Some(o);
        } else {
            self.load_done(o);
        }
    }

    /// Review 15 Dec: a main-frame navigation started (the first load, the app's own reload, a link to another file).
    /// Checks in flight and the late-paint watch of the page before are dropped (their generation is past), and this
    /// page's report is held from now on, so a load-script message that beats `didFinish` cannot say "loaded" before
    /// the look. What was reported before is kept aside: a navigation that never shows anything leaves it on screen.
    fn paint_restart(&self) {
        let Some(watcher) = self.web_watcher.borrow().clone() else { return };
        let iv = watcher.ivars();
        iv.paint_gen.set(iv.paint_gen.get() + 1);
        iv.nav_failed.set(false);
        iv.rechecks.set(0);
        let mut l = self.load.borrow_mut();
        if let Some(shown) = l.outcome.take().filter(|o| !o.awaiting_paint) {
            l.before_nav = Some(shown);
        }
        let mut o = Outcome::new(true, &ViewerKind::Html);
        o.awaiting_paint = true;
        l.outcome = Some(o);
    }

    /// A navigation ended without its page (`url` `None`: refused or cancelled, not a failure; empty: the failing URL
    /// is unknown). One that ended before showing anything leaves the page before on screen: that page is looked at
    /// again, with the failure named. Any other failure is reported at once, not ok, and nothing held waits for a
    /// `didFinish` that will not come.
    fn navigation_failed(&self, url: Option<&str>, provisional: bool) {
        let Some(watcher) = self.web_watcher.borrow().clone() else { return };
        let iv = watcher.ivars();
        let url = url.map(|u| if u.is_empty() { self.path.to_str().unwrap_or("the page").to_owned() } else { u.to_owned() });
        let before = if provisional { self.load.borrow_mut().before_nav.take() } else { None };
        if let Some(mut o) = before {
            if let Some(u) = &url {
                o.add_failed(u);
            }
            iv.nav_failed.set(!o.ok && o.blank.is_none());
            self.load.borrow_mut().outcome = Some(o);
            return self.check_paint();
        }
        // Cancelled with nothing shown before: the navigation that replaced it starts its own wait.
        let Some(url) = url else { return };
        iv.paint_gen.set(iv.paint_gen.get() + 1);
        iv.nav_failed.set(true);
        let mut o = self.current_outcome().filter(|o| o.kind == "html").unwrap_or_else(|| Outcome::new(false, &ViewerKind::Html));
        o.add_failed(&url);
        o.ok = false;
        o.awaiting_paint = false;
        self.load_done(o);
    }

    /// The page finished loading: hold its report and look at it (`FIRST_LOOK`, then `SECOND_LOOK` if WebKit drew
    /// nothing yet); a check that never answers releases the report unchecked after `GIVE_UP`.
    fn check_paint(&self) {
        let Some(watcher) = self.web_watcher.borrow().clone() else { return };
        let gen = watcher.ivars().paint_gen.get() + 1;
        watcher.ivars().paint_gen.set(gen);
        if let Some(w) = self.web_view() {
            clear_blank(&w);
        }
        {
            let mut l = self.load.borrow_mut();
            l.before_nav = None;
            let o = l.outcome.get_or_insert_with(|| Outcome::new(true, &ViewerKind::Html));
            o.awaiting_paint = true;
        }
        let me = self.me.clone();
        sys::after(paint::FIRST_LOOK, move || {
            if let Some(m) = me.upgrade() {
                m.paint_look(gen, false);
            }
        });
        let me = self.me.clone();
        sys::after(paint::GIVE_UP, move || {
            if let Some(m) = me.upgrade() {
                m.paint_settled(gen, None, None);
            }
        });
    }

    fn paint_current(&self, gen: u64) -> bool {
        self.web_view().is_some() && self.web_watcher.borrow().as_ref().is_some_and(|w| w.ivars().paint_gen.get() == gen)
    }

    /// One look: what the page has visible (`PROBE_SCRIPT`, run by the viewer, so it works with page scripts off),
    /// then what WebKit drew (a snapshot of the view, read as pixels in memory and dropped).
    fn paint_look(&self, gen: u64, last: bool) {
        if !self.paint_current(gen) {
            return;
        }
        let Some(w) = self.web_view() else { return };
        let me = self.me.clone();
        let web = w.clone();
        let block = block2::RcBlock::new(move |v: *mut AnyObject, _e: *mut AnyObject| {
            let probe = if v.is_null() {
                None
            } else {
                // SAFETY: WebKit's result object, alive for this call.
                let v: &AnyObject = unsafe { &*v };
                json_of(v).and_then(|j| paint::Probe::parse(&j))
            };
            if let Some(m) = me.upgrade() {
                m.paint_snapshot(&web, gen, last, probe);
            }
        });
        unsafe {
            let _: () = msg_send![&*w, evaluateJavaScript: &*ns(paint::PROBE_SCRIPT), completionHandler: &*block];
        }
    }

    /// The snapshot counts as "nothing drawn" only from a view really on screen, before and after it was taken
    /// (`viewer_paint::pixels_seen`, review 15 Dec): off the current Space, hidden or covered, WebKit need not draw.
    fn paint_snapshot(&self, w: &NSView, gen: u64, last: bool, probe: Option<paint::Probe>) {
        if !self.paint_current(gen) {
            return;
        }
        let b = w.bounds();
        if b.size.width < paint::MIN_VIEW || b.size.height < paint::MIN_VIEW {
            return self.paint_judged(gen, last, probe, None);
        }
        let Some(cfg_cls) = class(c"WKSnapshotConfiguration") else { return self.paint_judged(gen, last, probe, None) };
        let cfg: Retained<AnyObject> = unsafe { msg_send![cfg_cls, new] };
        unsafe {
            let _: () = msg_send![&*cfg, setRect: b];
        }
        let shown = view_on_screen(w);
        let me = self.me.clone();
        let block = block2::RcBlock::new(move |img: *mut objc2_app_kit::NSImage, _e: *mut AnyObject| {
            let drawn = if img.is_null() { None } else { snapshot_painted(unsafe { &*img }) };
            if let Some(m) = me.upgrade() {
                let still = m.web_view().is_some_and(|v| view_on_screen(&v));
                m.paint_judged(gen, last, probe, paint::pixels_seen(drawn, shown && still));
            }
        });
        unsafe {
            let _: () = msg_send![w, takeSnapshotWithConfiguration: &*cfg, completionHandler: &*block];
        }
    }

    fn paint_judged(&self, gen: u64, last: bool, probe: Option<paint::Probe>, pixels: Option<bool>) {
        let scripts_on = self.web_watcher.borrow().as_ref().is_some_and(|w| w.ivars().scripts_on.get());
        // VM run 15 Dec: with page scripts off WebKit keeps no script elements, so an empty page with scripts reads
        // the file's own tags to say why (only the count is kept).
        let probe = probe.map(|p| {
            if scripts_on || p.has_content(false) || p.scripts > 0 {
                return p;
            }
            p.with_source_scripts(self.shown_page().map_or(0, |f| source_scripts(&f)))
        });
        match paint::judge(probe, pixels, scripts_on, last) {
            Some(p) => self.paint_settled(gen, Some(p), pixels),
            None => {
                let me = self.me.clone();
                sys::after(paint::SECOND_LOOK, move || {
                    if let Some(m) = me.upgrade() {
                        m.paint_look(gen, true);
                    }
                });
            }
        }
    }

    /// The verdict lands in the load report (`blank`, `painted`; a blank page is not ok) and a blank page shows why
    /// on screen, with the late-paint watch armed under it. `None`: the give-up, which only releases a report still
    /// held. A look the watch asked for that could not see anything (`Unchecked`) changes nothing and watches on.
    /// Only counts and the verdict are kept.
    fn paint_settled(&self, gen: u64, verdict: Option<Paint>, pixels: Option<bool>) {
        if !self.paint_current(gen) {
            return;
        }
        let prev = self.current_outcome().filter(|o| o.kind == "html");
        let held = prev.as_ref().is_some_and(|o| o.awaiting_paint);
        // The page itself failed to load (a failed navigation): it stays not ok, whatever the look found.
        let nav_failed = self.web_watcher.borrow().as_ref().is_some_and(|w| w.ivars().nav_failed.get());
        let (blank, ok) = match paint::settle(verdict.as_ref(), held, prev.as_ref().is_some_and(|o| o.blank.is_some()), nav_failed) {
            Settle::Ignore => return,
            Settle::Rewatch => return self.watch_paint(gen),
            Settle::Report { blank, ok } => (blank, ok),
        };
        let mut o = prev.unwrap_or_else(|| Outcome::new(true, &ViewerKind::Html));
        let was_blank = o.blank.take();
        o.awaiting_paint = false;
        o.painted = pixels;
        o.blank = blank.map(str::to_owned);
        o.ok = ok;
        match &o.blank {
            Some(why) => {
                if was_blank.as_ref() != Some(why) || !self.blank_shown() {
                    super::island::debug(&format!("viewer: {} opened blank: {why}", self.path.display()));
                    self.show_blank(why);
                }
                self.watch_paint(gen);
            }
            None => {
                if let Some(w) = self.web_view() {
                    clear_blank(&w);
                }
                if was_blank.is_some() {
                    super::island::debug(&format!("viewer: {} painted after it was judged blank", self.path.display()));
                }
            }
        }
        if held || self.current_outcome().as_ref() != Some(&o) {
            self.load_done(o);
        }
    }

    /// Arms the late-paint watch (`viewer_paint::watch_script`) over a page judged blank, in the viewer's own script
    /// world: it posts once when the page changes in a way that can bring paint, and nothing runs until then.
    fn watch_paint(&self, gen: u64) {
        let Some(w) = self.web_view() else { return };
        let Some(world) = paint_world() else { return };
        let looks = self.web_watcher.borrow().as_ref().map_or(0, |w| w.ivars().rechecks.get());
        let src = paint::watch_script(gen, paint::watch_settle(looks));
        let done = block2::RcBlock::new(|_v: *mut AnyObject, _e: *mut AnyObject| {});
        unsafe {
            let _: () = msg_send![&*w, evaluateJavaScript: &*ns(&src), inFrame: std::ptr::null::<AnyObject>(), inContentWorld: &*world, completionHandler: &*done];
        }
    }

    /// The watch saw a change on a page judged blank: one more look, at once and final. A post about another load or
    /// a page that is no longer blank is dropped.
    fn paint_poked(&self, v: &serde_json::Value) {
        let posted = paint::watch_gen(v);
        let current = self.web_watcher.borrow().as_ref().map(|w| w.ivars().paint_gen.get());
        let reported_blank = self.current_outcome().is_some_and(|o| o.blank.is_some() && !o.awaiting_paint);
        let Some(gen) = current.filter(|g| self.web_view().is_some() && paint::watch_post_counts(posted, *g, reported_blank)) else { return };
        if let Some(w) = self.web_watcher.borrow().as_ref() {
            let n = &w.ivars().rechecks;
            n.set(n.get().saturating_add(1));
        }
        self.paint_look(gen, true);
    }

    /// The page was never opened (its offline rules did not compile): say so on screen and in the report.
    fn not_opened(&self, why: &str) {
        self.show_blank(why);
        let mut o = Outcome::new(false, &ViewerKind::Html);
        o.blank = Some(why.to_owned());
        self.load_done(o);
    }

    /// Over a blank page: what happened, in two lines, on a small dark card at its top. The card is see-through
    /// around its edges and takes no clicks, scrolls or focus (`BlankNote`), so a page that paints late is never
    /// hidden or blocked by it; the watch takes it away when the page paints.
    fn show_blank(&self, why: &str) {
        let Some(w) = self.web_view() else { return };
        clear_blank(&w);
        let mtm = mtm();
        let (title, detail) = paint::recovery_text(why);
        let b = w.bounds();
        let (margin, h) = (12.0, 70.0);
        let width = (b.size.width - 2.0 * margin).max(120.0);
        let flipped = w.isFlipped();
        let y = if flipped { margin } else { (b.size.height - margin - h).max(0.0) };
        let card = BlankNote::new(cgr(Rect::new(margin, y, width, h)));
        let top = if flipped { objc2_app_kit::NSAutoresizingMaskOptions::ViewMaxYMargin } else { objc2_app_kit::NSAutoresizingMaskOptions::ViewMinYMargin };
        card.setAutoresizingMask(objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable | top);
        card.setWantsLayer(true);
        if let Some(l) = card.layer() {
            l.setBackgroundColor(Some(&look::black().colorWithAlphaComponent(0.88).CGColor()));
            l.setCornerRadius(12.0);
        }
        let inner = (width - 28.0).max(90.0);
        let t = NSTextField::labelWithString(&ns(title), mtm);
        t.setFont(Some(&look::body_strong()));
        t.setTextColor(Some(&look::ink()));
        t.setFrame(cgr(Rect::new(14.0, 10.0, inner, 20.0)));
        let d = NSTextField::wrappingLabelWithString(&ns(&detail), mtm);
        d.setFont(Some(&look::small_font()));
        d.setTextColor(Some(&look::ink2()));
        d.setSelectable(false);
        d.setFrame(cgr(Rect::new(14.0, 32.0, inner, 32.0)));
        for f in [&t, &d] {
            f.setAutoresizingMask(objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable);
            card.addSubview(f);
        }
        unsafe {
            let _: () = msg_send![&*card, setIdentifier: &*ns(BLANK_ID)];
        }
        w.addSubview(&card);
    }

    /// The recovery shown over the page now, if any (lab checks).
    pub fn blank_shown(&self) -> bool {
        self.web_view().is_some_and(|w| blank_cover(&w).is_some())
    }

    /// The local file the web view shows now (a link may have taken it off `self.path`).
    fn shown_page(&self) -> Option<PathBuf> {
        let w = self.web_view()?;
        let url: Option<Retained<NSURL>> = unsafe { msg_send![&*w, URL] };
        let url = url.filter(|u| u.isFileURL())?;
        url.path().map(|p| PathBuf::from(p.to_string()))
    }

    /// Whether this page's own scripts run (`script_access`); `None` before its web view is built (lab checks).
    #[cfg(feature = "lab")]
    pub fn page_scripts_on(&self) -> Option<bool> {
        self.web_watcher.borrow().as_ref().map(|w| w.ivars().scripts_on.get())
    }

    /// Whether the late-paint watch is armed over this page now, asked in its own world (lab checks).
    #[cfg(feature = "lab")]
    pub fn paint_watch_armed(&self, done: impl FnOnce(bool) + 'static) {
        let js = "JSON.stringify({armed:typeof window.__fiPaintStop==='function'})";
        self.lab_eval(paint_world(), js, move |v| done(v.and_then(|v| v.get("armed").and_then(serde_json::Value::as_bool)).unwrap_or(false)));
    }

    /// Runs `js` in a script world of the lab's own (`fi-viewer-lab`), apart from the page's and the watch's: a lab
    /// change to the page (its DOM) that needs no page script, so it works with page scripts off.
    #[cfg(feature = "lab")]
    pub fn lab_change_page(&self, js: &str, done: impl FnOnce(Option<serde_json::Value>) + 'static) {
        let world: Option<Retained<AnyObject>> = class(c"WKContentWorld").and_then(|cls| unsafe { msg_send![cls, worldWithName: &*ns("fi-viewer-lab")] });
        self.lab_eval(world, js, done);
    }

    #[cfg(feature = "lab")]
    fn lab_eval(&self, world: Option<Retained<AnyObject>>, js: &str, done: impl FnOnce(Option<serde_json::Value>) + 'static) {
        let (Some(w), Some(world)) = (self.web_view(), world) else { return done(None) };
        let done = RefCell::new(Some(done));
        let block = block2::RcBlock::new(move |v: *mut AnyObject, _e: *mut AnyObject| {
            let got = if v.is_null() { None } else { json_of(unsafe { &*v }) };
            let got = got.map(|g| match g {
                serde_json::Value::String(s) => serde_json::from_str(&s).unwrap_or(serde_json::Value::String(s)),
                g => g,
            });
            if let Some(f) = done.borrow_mut().take() {
                f(got);
            }
        });
        unsafe {
            let _: () = msg_send![&*w, evaluateJavaScript: &*ns(js), inFrame: std::ptr::null::<AnyObject>(), inContentWorld: &*world, completionHandler: &*block];
        }
    }
    // ---- end paint check ----
}

/// The script tags in a page's file (`viewer_paint::scripts_in_source`), its first `MAX_SOURCE` bytes; 0 unreadable.
fn source_scripts(page: &Path) -> u64 {
    use std::io::Read;
    let mut src = Vec::new();
    match std::fs::File::open(page).and_then(|f| f.take(paint::MAX_SOURCE).read_to_end(&mut src)) {
        Ok(_) => paint::scripts_in_source(&src),
        Err(_) => 0,
    }
}

const BLANK_ID: &str = "fi-viewer-blank";

fn blank_cover(w: &NSView) -> Option<Retained<NSView>> {
    w.subviews().iter().find(|s| {
        let id: Option<Retained<NSString>> = unsafe { msg_send![&**s, identifier] };
        id.is_some_and(|i| i.to_string() == BLANK_ID)
    })
}

fn clear_blank(w: &NSView) {
    while let Some(c) = blank_cover(w) {
        c.removeFromSuperview();
    }
}

/// Whether a WebKit snapshot holds paint (`viewer_paint::painted`), read at `SAMPLE` pixels a side; `None` when it
/// cannot be read. The pixels stay in this function.
fn snapshot_painted(img: &objc2_app_kit::NSImage) -> Option<bool> {
    let cg: *mut CGImage = unsafe {
        msg_send![img, CGImageForProposedRect: std::ptr::null_mut::<CGRect>(), context: std::ptr::null::<AnyObject>(), hints: std::ptr::null::<AnyObject>()]
    };
    if cg.is_null() {
        return None;
    }
    // SAFETY: a live image owned by its NSImage; we take our own reference.
    let image = Cf::new(unsafe { CGImageRetain(cg as Ref) }).map(Image)?;
    let n = paint::SAMPLE;
    let bm = draw::Bitmap::new(n, n)?;
    bm.draw(&image, CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(n as f64, n as f64)));
    let (px, stride) = bm.pixels()?;
    Some(paint::painted(px, n, n, stride))
}

/// Whether WebKit draws this view now: shown in a window that is ordered in, opaque enough, on the current Space and
/// not fully covered (`occlusionState`), with room to draw. Otherwise its snapshot proves nothing (review 15 Dec).
fn view_on_screen(w: &NSView) -> bool {
    if w.isHiddenOrHasHiddenAncestor() {
        return false;
    }
    let Some(win) = w.window() else { return false };
    if !win.isVisible() || win.alphaValue() < 0.05 || !win.occlusionState().contains(objc2_app_kit::NSWindowOcclusionState::Visible) {
        return false;
    }
    let r = w.visibleRect();
    r.size.width >= paint::MIN_VIEW && r.size.height >= paint::MIN_VIEW
}

/// The viewer's own script world for the late-paint watch: isolated from the page's scripts (`viewer_paint::WATCH_WORLD`).
fn paint_world() -> Option<Retained<AnyObject>> {
    let cls = class(c"WKContentWorld")?;
    unsafe { msg_send![cls, worldWithName: &*ns(paint::WATCH_WORLD)] }
}
// ---- end load report ----

#[cfg(test)]
mod tests {
    use super::*;

    /// Review, 30 Oct: a page in the viewer stays local. Its navigations stay on files; every network load is blocked.
    #[test]
    fn a_viewer_page_stays_local() {
        for ok in ["file:///Users/x/report.html", "file:///Users/x/other.html#a", "about:blank"] { assert!(web_navigation_allowed(ok), "{ok}") }
        for no in ["https://evil.example/?d=x", "http://127.0.0.1:8765/", "data:text/html,x", "javascript:alert(1)", "ftp://x", "blob:file:///1"] {
            assert!(!web_navigation_allowed(no), "{no}");
        }
        let rules: serde_json::Value = serde_json::from_str(OFFLINE_RULES).unwrap();
        let filters: Vec<String> = rules.as_array().unwrap().iter().map(|r| { assert_eq!(r["action"]["type"], "block"); r["trigger"]["url-filter"].as_str().unwrap().to_owned() }).collect();
        for f in &filters { assert!(!f.contains('|') && !f.contains("file"), "WebKit takes no alternation; files still load: {f}") }
        for url in ["https://x", "http://x", "wss://x", "ws://x", "ftp://x"] {
            assert!(filters.iter().any(|f| url.starts_with(&f.replace("^", "").replace("s?", "s")) || url.starts_with(&f.replace("^", "").replace("s?", ""))), "{url} blocked");
        }
    }

    /// Bug note 2026-11-04T00-46-09: a report under a trusted folder shows its HTTPS pictures and video; every other
    /// load stays blocked for it, and a page elsewhere stays wholly offline.
    #[test]
    fn a_trusted_page_shows_https_pictures_and_video_and_nothing_else() {
        let rules: serde_json::Value = serde_json::from_str(&web_rules(&[PathBuf::from("/Users/x/My Workspace")])).unwrap();
        let rules = rules.as_array().unwrap();
        let offline: serde_json::Value = serde_json::from_str(OFFLINE_RULES).unwrap();
        assert_eq!(&rules[..3], offline.as_array().unwrap().as_slice(), "the offline rules come first, unchanged");
        let allow = rules.last().unwrap();
        assert_eq!(allow["action"]["type"], "ignore-previous-rules");
        assert_eq!(allow["trigger"]["url-filter"], "^https://", "https only: plain http, sockets and ftp stay blocked");
        assert_eq!(allow["trigger"]["resource-type"], serde_json::json!(["image", "media"]), "no scripts, fetch, XHR, frames or pings");
        let tops: Vec<&str> = allow["trigger"]["if-top-url"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
        assert_eq!(tops, ["^file:///Users/x/My%20Workspace/"], "a missing folder has no canonical twin; both encodings agree");
        // Nothing trusted: the offline rules alone.
        assert_eq!(serde_json::from_str::<serde_json::Value>(&web_rules(&[])).unwrap(), offline);
    }

    #[test]
    fn applications_refresh_reuses_unacknowledged_request_across_loss() {
        let first = refresh_request(None, None);
        let pending = format!("html-refresh:{first}");
        assert_eq!(refresh_request(Some(&pending), None), first);
        assert_eq!(refresh_request(None, Some(&format!("html-pending:{first}"))), first);
        assert_ne!(refresh_request(None, Some("html-refresh:11")), "11");
    }

    #[test]
    fn refresh_action_predicate_matches_dotted_and_suffixed_refresh_verbs() {
        for ok in [
            "refresh",
            "Refresh",
            "REFRESH",
            "refresh_now",
            "refresh_full",
            "reload",
            "applications.refresh",
            "report_job.refresh_now",
            "v13.refresh_full",
            "report.reload",
        ] {
            assert!(is_refresh_action(ok), "expected refresh action: {ok}");
        }
        for no in ["save", "pick", "keep", "report.delete", "applications.prepare_cv", "refreshing", "panel.act"] {
            assert!(!is_refresh_action(no), "unexpected refresh action: {no}");
        }
    }

    #[test]
    fn applications_refresh_only_on_the_exact_tracker_without_enabling_imported_scripts() {
        let root = std::env::temp_dir().join(format!("fi-tracker-{}", std::process::id()));
        let dir = root.join("Journal/Biography/CV/tracker");
        std::fs::create_dir_all(&dir).unwrap();
        let page = dir.join("index.html");
        let other = dir.join("copy.html");
        std::fs::write(&page, "fixture").unwrap();
        std::fs::write(&other, "fixture").unwrap();
        assert!(tracker_page(&page, Some(&root)));
        assert!(!tracker_page(&page, None));
        assert!(!tracker_page(&other, Some(&root)));
        assert!(!script_access(&page, &[], None));
        std::fs::remove_file(&page).unwrap();
        std::os::unix::fs::symlink(&other, &page).unwrap();
        assert!(!tracker_page(&page, Some(&root)));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn imported_scripts_cannot_borrow_a_report_path() {
        let dir=std::env::temp_dir().join(format!("fi-script-access-{}",std::process::id()));
        let reports=dir.join("Reports");
        std::fs::create_dir_all(&reports).unwrap();
        let outside=dir.join("import.html");
        std::fs::write(&outside,"").unwrap();
        let link=reports.join("link.html");
        std::os::unix::fs::symlink(&outside,&link).unwrap();
        let roots=vec![reports.clone()];
        assert!(!script_access(&link,&roots,None));
        let page=reports.join("page.html");
        std::fs::write(&page,"").unwrap();
        assert!(script_access(&page,&roots,None));
        std::fs::remove_dir_all(dir).unwrap();
    }
    /// A folder that would trust too much is never trusted: `/`, the home folder or above it, Downloads, scratch.
    #[test]
    fn only_report_folders_are_trusted_with_remote_media() {
        let home = Path::new("/Users/x");
        for ok in ["/Users/x/Workspace/Assistant/Research", "/Users/x/Workspace/Reports", "/Users/x/Library/Application Support/FloatingIslands/docs"] {
            assert!(trusted_root(Path::new(ok), home), "{ok}");
        }
        for no in ["/", "/Users", "/Users/x", "/Users/x/", "/Users/x/Downloads", "/Users/x/Downloads/r", "/Users/x/Workspace/Assistant/Temp/a", "/tmp/r", "/private/var/folders/r", "relative/r"] {
            assert!(!trusted_root(Path::new(no), home), "{no}");
        }
    }

    /// Bug note 2026-11-19T13-05-15: a listening page in one Vault folder plays clips from sibling folders, so a page
    /// inside the Vault reads the whole Vault; never the disk, and a page outside it or in scratch reads only its folder.
    #[test]
    fn a_vault_page_reads_the_vault_and_nothing_wider() {
        let home = Path::new("/Users/x");
        let vault = Path::new("/Users/x/Workspace");
        let page = Path::new("/Users/x/Workspace/Projects/TrainingLab/lab/tiny-voca-jarvis/listen/blind.html");
        assert_eq!(read_scope(page, Some(vault), home), vault);
        // Its clips: a sibling folder and another project, both inside the scope.
        for clip in ["/Users/x/Workspace/Projects/TrainingLab/lab/tiny-voca-jarvis/eval/ft1/clips/listen00.wav", "/Users/x/Workspace/Projects/Heimdall/lab/tiny-jarvis/clips/a.wav"] {
            assert!(Path::new(clip).starts_with(read_scope(page, Some(vault), home)), "{clip}");
        }
        // Outside the Vault, in scratch inside it, or with no root given: the page's own folder, as before.
        assert_eq!(read_scope(Path::new("/Users/x/Desktop/p.html"), Some(vault), home), Path::new("/Users/x/Desktop"));
        assert_eq!(read_scope(Path::new("/Users/x/Workspace/Assistant/Temp/p.html"), Some(vault), home), Path::new("/Users/x/Workspace/Assistant/Temp"));
        assert_eq!(read_scope(Path::new("/Users/x/Workspace/Downloads/p.html"), Some(vault), home), Path::new("/Users/x/Workspace/Downloads"));
        assert_eq!(read_scope(page, None, home), page.parent().unwrap());
        // A root that would open too much (the home folder, `/`, relative) is refused.
        for wide in ["/Users/x", "/", "/Users", "Vault"] {
            assert_eq!(read_scope(page, Some(Path::new(wide)), home), page.parent().unwrap(), "{wide}");
        }
        // A sibling with a longer name is not inside.
        assert_eq!(read_scope(Path::new("/Users/x/VaultOther/p.html"), Some(vault), home), Path::new("/Users/x/VaultOther"));
    }

    /// Review 20 Nov (S4): a Vault page plays a clip from a sibling folder, and while it reads the Vault it loads
    /// nothing remote; a report under a trusted report folder keeps its HTTPS pictures and reads only its own folder.
    #[test]
    fn a_page_that_reads_the_vault_loads_nothing_remote() {
        let home = Path::new("/Users/x");
        let vault = Path::new("/Users/x/Workspace");
        let web = [PathBuf::from("/Users/x/Workspace/Reports"), PathBuf::from("/Users/x/Workspace/Assistant/Research")];
        let page = Path::new("/Users/x/Workspace/Projects/TrainingLab/lab/listen/blind.html");
        let a = page_access(page, Some(vault), home, &web);
        assert!(a.wide && a.scope == vault, "{a:?}");
        assert!(Path::new("/Users/x/Workspace/Projects/TrainingLab/lab/eval/clips/listen00.wav").starts_with(&a.scope), "the sibling clip plays");
        let rules: serde_json::Value = serde_json::from_str(&a.rules).unwrap();
        assert_eq!(rules, serde_json::from_str::<serde_json::Value>(OFFLINE_RULES).unwrap(), "wholly offline");
        assert!(!a.rules.contains("ignore-previous-rules"), "no remote exemption");
        let blocked = |url: &str| rules.as_array().unwrap().iter().any(|r| r["action"]["type"] == "block" && regex_lite_prefix(r["trigger"]["url-filter"].as_str().unwrap(), url));
        for url in ["https://example.com/p.png?d=secret", "http://example.com/x", "wss://example.com/s"] {
            assert!(blocked(url), "{url}");
        }
        // A report under a trusted report folder: its own folder only, with HTTPS pictures and video as before.
        let report = Path::new("/Users/x/Workspace/Assistant/Research/night/report.html");
        let r = page_access(report, Some(vault), home, &web);
        assert!(!r.wide && r.scope == report.parent().unwrap(), "{r:?}");
        assert!(r.rules.contains("ignore-previous-rules"));
        // No read root: own folder, the usual rules.
        let own = page_access(page, None, home, &web);
        assert!(!own.wide && own.scope == page.parent().unwrap());
        // His click opens a web link from a wide page; the page's scripted click does not.
        assert!(web_link_opens(true, true, true));
        assert!(!web_link_opens(true, true, false));
        assert!(web_link_opens(false, true, false), "an own-folder page keeps today's link behaviour");
        assert!(!web_link_opens(false, false, true));
    }

    /// The offline rules' url-filters are `^scheme` prefixes with an optional `s?`.
    fn regex_lite_prefix(filter: &str, url: &str) -> bool {
        let f = filter.trim_start_matches('^');
        match f.split_once("s?") {
            Some((a, b)) => url.starts_with(&format!("{a}{b}")) || url.starts_with(&format!("{a}s{b}")),
            None => url.starts_with(f),
        }
    }

    #[test]
    fn a_top_url_pattern_matches_only_pages_under_its_folder() {
        assert_eq!(top_url_patterns(Path::new("/Users/x/Workspace/")), ["^file:///Users/x/Workspace/"]);
        assert_eq!(top_url_patterns(Path::new("/Users/x/Library/Application Support/Floating.Islands")), ["^file:///Users/x/Library/Application%20Support/Floating\\.Islands/"]);
        // Foundation leaves `(`, `)` and `+` in a file URL; the strict form encodes them. Regex characters are escaped.
        assert_eq!(top_url_patterns(Path::new("/a/(b)+c")), ["^file:///a/\\(b\\)\\+c/", "^file:///a/%28b%29%2Bc/"]);
        // A symlinked root (/tmp on macOS) is matched both as given and resolved.
        let dir = std::env::temp_dir().join(format!("fi-web-roots-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let rules: serde_json::Value = serde_json::from_str(&web_rules(std::slice::from_ref(&dir))).unwrap();
        let tops = rules.as_array().unwrap().last().unwrap()["trigger"]["if-top-url"].as_array().unwrap().len();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(tops >= 1);
    }

    #[test]
    fn stamps_tell_versions_apart() {
        let dir = std::env::temp_dir().join(format!("fi-viewer-stamp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.md");
        assert_eq!(stamp(&p), None);
        std::fs::write(&p, "one").unwrap();
        let a = stamp(&p).unwrap();
        // Same size, replaced by rename (as editors save): a new inode.
        let tmp = dir.join("a.md.tmp");
        std::fs::write(&tmp, "two").unwrap();
        std::fs::rename(&tmp, &p).unwrap();
        let b = stamp(&p).unwrap();
        assert_ne!(a, b);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn paths_expand_and_standardize() {
        let home = std::env::var("HOME").unwrap();
        assert_eq!(viewer_path("~/x/../y.md"), PathBuf::from(format!("{home}/y.md")));
        assert_eq!(viewer_path("file:///tmp/a%20b.md"), PathBuf::from("/tmp/a b.md"));
        // As Swift's standardizedFileURL: an existing /private path loses the prefix.
        assert_eq!(viewer_path("/private/tmp"), PathBuf::from("/tmp"));
    }

    #[test]
    fn symbols_per_kind() {
        assert_eq!(FileViewer::symbol(&ViewerKind::Markdown), "doc.richtext");
        assert_eq!(FileViewer::symbol(&ViewerKind::Missing), "questionmark.folder");
        assert_eq!(FileViewer::body_rect(Size::new(400.0, 200.0)), Rect::new(16.0, 48.0, 368.0, 136.0));
    }
}
