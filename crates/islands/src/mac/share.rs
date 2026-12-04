//! The viewer's drag handle: the open file's own document icon in the title row, left of the close button (
//! "something at the top that I can drag into a chat, which copies the entire file"). Dragged, it hands any app a real
//! file (a file URL on the drag pasteboard: chats, Mail and Finder attach or copy it); clicked, it puts the same file on
//! the clipboard. An HTML page with local files goes as its self-contained copy (`model/share.rs`), never made on the
//! main thread (`model/share_build.rs`, review 22 Nov S11): a click before it is done copies when it is, the icon
//! pulsing meanwhile, and a drag starts at the first move after it is.
//!
//! At rest it is the quiet icon only; the pointer over it lifts it and shows a soft rounded backdrop (one tracking
//! area, events only, nothing runs at rest); a click turns it into a green check for a moment.

use std::cell::{Cell, RefCell};
use std::sync::mpsc;
use std::path::{Path, PathBuf};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{msg_send, AnyThread};
use objc2_app_kit::{
    NSDraggingItem, NSEvent, NSImage, NSPasteboard, NSPasteboardWriting, NSTrackingArea, NSTrackingAreaOptions, NSView,
    NSWorkspace,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSArray, NSString, NSURL};
use objc2_quartz_core::CALayer;

use super::look::*;
use super::sys::{self, Work1};
use crate::model::geometry::{Point, Rect};
use crate::model::share::{self, Shared};
use crate::model::share_build::{Builds, Made, SHORT_WAIT};
use crate::model::share_copy::{self, Answer, Clipboard, Copied};
use crate::model::Paths;

/// The handle's hit and hover box (points).
pub const SIZE: f64 = 26.0;
/// The document icon inside it.
const ICON: f64 = 20.0;
/// The icon's opacity at rest and under the pointer.
const REST: f32 = 0.45;
const LIFTED: f32 = 1.0;
/// Room the handle takes in the title row, left of the close button.
pub const ROOM: f64 = 30.0;

thread_local! {
    /// Lab: what the latest drag or copy handed over.
    #[cfg(feature = "lab")]
    pub static LAB_LAST: RefCell<Option<(String, PathBuf)>> = const { RefCell::new(None) };
    /// Lab: where the latest drag session ended (screen point) and the operation the target took (0: none).
    #[cfg(feature = "lab")]
    pub static LAB_ENDED: Cell<Option<(f64, f64, usize)>> = const { Cell::new(None) };
}

pub struct Handle {
    path: PathBuf,
    pub layer: Retained<CALayer>,
    backdrop: Retained<CALayer>,
    icon: Retained<CALayer>,
    check: Retained<CALayer>,
    tracking: RefCell<Option<Retained<NSTrackingArea>>>,
    hovered: std::rc::Rc<Cell<bool>>,
    /// Pressed at this view point; `None` once a drag began or the press ended.
    down: Cell<Option<Point>>,
    copied: std::rc::Rc<RefCell<Option<Work1>>>,
    /// The latest drag started a session.
    pub began: Cell<bool>,
    /// The latest copy made, with what it was made from: reused while those files are unchanged. Filled in the
    /// background when the pointer comes over the handle, so a drag of a large report starts at once.
    builds: Builds,
    /// A drag waiting for its copy: what the build answers on, then what it answered.
    drag_wait: RefCell<Option<mpsc::Receiver<Option<PathBuf>>>>,
    /// The press became a drag that has no session yet; its release copies nothing.
    dragging: Cell<bool>,
    /// A click waiting for its copy (checked on the main queue while the build runs).
    copy_wait: std::rc::Rc<RefCell<Option<Work1>>>,
}

/// What is handed over for `path`; off the main thread. A page that cannot be read goes as it is; one that may not
/// be shared gives nothing.
fn made(path: &Path) -> Option<Made> {
    // Night1203 islands (bug note 2026-12-02T11-09-23): a build that panics hands over the file as it is, like any other
    // failure, never nothing.
    let result = std::panic::catch_unwind(|| make(path))
        .unwrap_or_else(|_| Err(std::io::Error::other("the copy's build panicked")));
    match result {
        Ok(m) => Some(m),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            eprintln!("share: {} ({e}); nothing is handed over", path.display());
            None
        }
        Err(e) => {
            eprintln!("share: {} ({e}); the file goes as it is", path.display());
            let p = path.to_path_buf();
            Some(Made { stamps: share::fingerprint(std::slice::from_ref(&p)), path: p })
        }
    }
}

fn make(path: &Path) -> std::io::Result<Made> {
    // Stamped before it is read: a change while it is made shows as stale next time.
    // What the viewer lets the page read is what the copy may carry (a Vault report's `../` sidecars too): the copy
    // holds what the user saw (bug note 2026-11-21T17-14-13).
    let scope = super::viewer::viewer_read_scope(path);
    let (s, deps) = share::shareable_with_deps_in(path, &Paths::shares(), Some(&scope))?;
    if let Shared::Bundled { inlined, left_out, .. } = &s {
        // What still would not load elsewhere (read back only for a copy small enough to scan at once).
        let left = std::fs::metadata(s.path())
            .ok()
            .filter(|m| m.len() <= 32 << 20)
            .and_then(|_| std::fs::read_to_string(s.path()).ok())
            .map(|h| share::left_local(&h));
        let left = match left {
            Some(l) if l.is_empty() => "nothing local left".to_owned(),
            Some(l) => format!("{} local loads left: {}", l.len(), l.iter().take(5).cloned().collect::<Vec<_>>().join(", ")),
            None => "not checked".to_owned(),
        };
        let big = if left_out.is_empty() {
            String::new()
        } else {
            format!(", {} too big to carry: {}", left_out.len(), left_out.iter().take(5).map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "))
        };
        super::island::debug(&format!("share: {inlined} files inlined into {}{big}, {left}", s.path().display()));
    }
    let out = s.path().to_path_buf();
    Ok(Made { stamps: share::fingerprint(&deps), path: out })
}

/// The file's own icon as Finder draws it (an HTML page shows its browser's document icon).
pub fn file_icon(path: &Path) -> Retained<NSImage> {
    NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str(&path.to_string_lossy()))
}

fn image_layer(img: &NSImage, size: f64, scale: f64) -> Retained<CALayer> {
    let l = layer();
    l.setBounds(cgr(Rect::new(0.0, 0.0, size, size)));
    // SAFETY: a framework constant.
    l.setContentsGravity(unsafe { objc2_quartz_core::kCAGravityResizeAspect });
    l.setContentsScale(scale);
    let c = img.layerContentsForContentsScale(scale);
    // SAFETY: layer contents from NSImage for this scale.
    unsafe { l.setContents(Some(&c)) };
    l
}

impl Handle {
    pub fn new(path: &Path, scale: f64) -> Handle {
        let l = layer();
        l.setBounds(cgr(Rect::new(0.0, 0.0, SIZE, SIZE)));
        let backdrop = boxed(0.0, 0.0, SIZE, SIZE, &white(0.12), 7.0);
        backdrop.setOpacity(0.0);
        l.addSublayer(&backdrop);
        let icon = image_layer(&file_icon(path), ICON, scale);
        icon.setPosition(pt(SIZE / 2.0, SIZE / 2.0));
        icon.setOpacity(REST);
        l.addSublayer(&icon);
        let check = sym("checkmark", 15.0, &[green()], scale);
        check.setPosition(pt(SIZE / 2.0, SIZE / 2.0));
        check.setOpacity(0.0);
        l.addSublayer(&check);
        Handle {
            path: path.to_path_buf(),
            layer: l,
            backdrop,
            icon,
            check,
            tracking: RefCell::new(None),
            hovered: std::rc::Rc::new(Cell::new(false)),
            down: Cell::new(None),
            copied: std::rc::Rc::new(RefCell::new(None)),
            began: Cell::new(false),
            builds: Builds::default(),
            drag_wait: RefCell::new(None),
            dragging: Cell::new(false),
            copy_wait: std::rc::Rc::new(RefCell::new(None)),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The handle in the island view's coordinates (flipped), given the shape's frame there.
    pub fn frame_in_view(&self, shape: CGRect) -> Rect {
        rect_of(self.layer.frame()).offset(shape.origin.x, shape.origin.y)
    }

    /// Hover follows one tracking area over the handle (re-made when the island moves within its window or resizes).
    pub fn track(&self, view: &NSView, frame: Rect) {
        if let Some(t) = self.tracking.borrow_mut().take() {
            view.removeTrackingArea(&t);
        }
        let opts = NSTrackingAreaOptions::MouseEnteredAndExited | NSTrackingAreaOptions::ActiveAlways;
        // SAFETY: the view owns the area; it is removed with the handle.
        let t = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(NSTrackingArea::alloc(), ns_rect_of(frame), opts, Some(view), None)
        };
        view.addTrackingArea(&t);
        *self.tracking.borrow_mut() = Some(t);
    }

    /// The pointer came into `area`: the handle's own area, not the island-wide hover area (review 23 Nov).
    pub fn owns(&self, area: Option<&NSTrackingArea>) -> bool {
        same_area(area, self.tracking.borrow().as_deref())
    }

    pub fn untrack(&self, view: &NSView) {
        if let Some(t) = self.tracking.borrow_mut().take() {
            view.removeTrackingArea(&t);
        }
        self.set_hover(false);
    }

    pub fn set_hover(&self, on: bool) {
        if self.hovered.replace(on) == on {
            return;
        }
        if on && self.builds.current().is_none() {
            let path = self.path.clone();
            self.builds.start(move || made(&path), Box::new(|_| {}));
        }
        fade(&self.backdrop, if on { 1.0 } else { 0.0 }, if on { 0.12 } else { 0.2 }, 0.0);
        if self.check.opacity() == 0.0 {
            fade(&self.icon, if on { LIFTED } else { REST }, if on { 0.12 } else { 0.2 }, 0.0);
        }
    }

    pub fn hovered(&self) -> bool {
        self.hovered.get()
    }

    pub fn press(&self, p: Point) {
        self.down.set(Some(p));
        self.dragging.set(false);
        self.began.set(false);
        self.drag_wait.borrow_mut().take();
    }

    pub fn pressed(&self) -> bool {
        self.down.get().is_some()
    }

    /// A press moved: past 3 points it becomes the file drag (true: the handle took the event; `began` says whether a
    /// session started). While the copy is still being made the press is held, and a later move starts the session.
    pub fn dragged(&self, view: &NSView, e: &NSEvent, p: Point, frame: Rect) -> bool {
        let Some(d) = self.down.get() else { return false };
        if !self.dragging.get() && (p.x - d.x).hypot(p.y - d.y) < 3.0 {
            return true;
        }
        // Waited on briefly at the first move only; after that each move just looks.
        let first = !self.dragging.replace(true);
        let answer = if first {
            match self.ready_or_started() {
                Ok(path) => Some(Some(path)),
                Err(rx) => {
                    let got = rx.recv_timeout(SHORT_WAIT);
                    match got {
                        Ok(path) => Some(path),
                        Err(_) => {
                            *self.drag_wait.borrow_mut() = Some(rx);
                            fade(&self.icon, REST / 2.0, 0.1, 0.0);
                            None
                        }
                    }
                }
            }
        } else {
            let got = self.drag_wait.borrow().as_ref().map(|rx| rx.try_recv());
            match got {
                Some(Ok(path)) => Some(path),
                Some(Err(mpsc::TryRecvError::Empty)) => None,
                Some(Err(mpsc::TryRecvError::Disconnected)) | None => Some(None),
            }
        };
        let Some(path) = answer else { return true };
        self.drag_wait.borrow_mut().take();
        fade(&self.icon, LIFTED, 0.1, 0.0);
        self.down.set(None);
        self.dragging.set(false);
        self.began.set(path.is_some_and(|path| self.begin_drag(view, e, frame, path)));
        true
    }

    /// The press ended without a drag: the file goes on the clipboard. A drag let go before its copy was done copies
    /// nothing: his clipboard is not what he asked to change.
    pub fn released(&self) -> bool {
        if self.down.take().is_none() {
            return false;
        }
        if self.dragging.replace(false) {
            self.drag_wait.borrow_mut().take();
            fade(&self.icon, if self.hovered.get() { LIFTED } else { REST }, 0.2, 0.0);
        } else {
            self.copy();
        }
        true
    }

    /// The copy if it is current, else the build's answer to come.
    fn ready_or_started(&self) -> Result<PathBuf, mpsc::Receiver<Option<PathBuf>>> {
        if let Some(p) = self.builds.current() {
            return Ok(p);
        }
        let (tx, rx) = mpsc::channel();
        let path = self.path.clone();
        self.builds.start(move || made(&path), Box::new(move |p| drop(tx.send(p))));
        Err(rx)
    }

    /// Lab: what goes out for the file now, waited for (the app itself never waits).
    #[cfg(feature = "lab")]
    pub fn shared(&self) -> PathBuf {
        match self.ready_or_started() {
            Ok(p) => p,
            Err(rx) => rx.recv().ok().flatten().unwrap_or_else(|| self.path.clone()),
        }
    }

    /// The real drag: one item, the file's URL, its icon as the drag image starting from the handle.
    fn begin_drag(&self, view: &NSView, e: &NSEvent, frame: Rect, path: PathBuf) -> bool {
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        let writer: &ProtocolObject<dyn NSPasteboardWriting> = ProtocolObject::from_ref(&*url);
        let item = NSDraggingItem::initWithPasteboardWriter(NSDraggingItem::alloc(), writer);
        let img = file_icon(&path);
        let side = 40.0;
        let f = CGRect::new(CGPoint::new(frame.mid_x() - side / 2.0, frame.mid_y() - side / 2.0), CGSize::new(side, side));
        // SAFETY: an NSImage as the item's contents.
        unsafe { item.setDraggingFrame_contents(f, Some(&*img as &AnyObject)) };
        let Some(source) = super::panel::drag_source(view) else { return false };
        let items = NSArray::from_retained_slice(&[item]);
        // AppKit may refuse a session (another drag is still running): nothing is dragged then. Not the generated
        // binding, which panics on nil.
        // SAFETY: the documented signature; the result may be nil.
        let s: Option<Retained<objc2_app_kit::NSDraggingSession>> = unsafe { msg_send![view, beginDraggingSessionWithItems: &*items, event: e, source: source] };
        let Some(s) = s else {
            eprintln!("share: no drag session for {}", path.display());
            return false;
        };
        s.setAnimatesToStartingPositionsOnCancelOrFail(true);
        #[cfg(feature = "lab")]
        LAB_LAST.with(|l| *l.borrow_mut() = Some(("drag".into(), path)));
        self.set_hover(false);
        true
    }

    /// The file on the clipboard as a file URL (what Finder's Copy puts there and chats paste as a file), then a check.
    pub fn copy(&self) {
        if let Some(old) = self.copy_wait.borrow_mut().take() {
            old.cancel();
        }
        // Night1203 islands (bug note 2026-12-02T11-09-23): every answer ends on the clipboard or in the log; a lost
        // build copies the file itself (it did nothing before, silently).
        let rx = match self.ready_or_started() {
            Ok(path) => return self.paste_out().deliver(Answer::Made(path), None),
            Err(rx) => rx,
        };
        match rx.recv_timeout(SHORT_WAIT) {
            Ok(Some(path)) => self.paste_out().deliver(Answer::Made(path), None),
            Ok(None) => self.paste_out().deliver(Answer::Refused, None),
            Err(mpsc::RecvTimeoutError::Disconnected) => self.paste_out().deliver(Answer::Lost, None),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                fade(&self.icon, REST / 2.0, 0.1, 0.0);
                copy_when_made(self.paste_out(), rx, self.copy_wait.clone(), pasteboard().changeCount(), false);
            }
        }
    }

    fn paste_out(&self) -> PasteOut {
        PasteOut { file: self.path.clone(), icon: self.icon.clone(), check: self.check.clone(), hovered: self.hovered.clone(), copied: self.copied.clone() }
    }

    pub fn teardown(&self, view: &NSView) {
        self.untrack(view);
        self.drag_wait.borrow_mut().take();
        // A click still waiting for its copy copies all the same: he asked before he closed it.
        if let Some(w) = self.copied.borrow_mut().take() {
            w.cancel();
        }
        self.layer.removeFromSuperlayer();
    }
}

/// The main queue's look at a click's build, every quarter second, the icon pulsing until it answers. His own copy
/// made meanwhile wins: the clipboard is then left alone.
fn copy_when_made(out: PasteOut, rx: mpsc::Receiver<Option<PathBuf>>, slot: std::rc::Rc<RefCell<Option<Work1>>>, before: isize, bright: bool) {
    let next = slot.clone();
    let w = sys::after_cancellable(0.25, move || match rx.try_recv() {
        Err(mpsc::TryRecvError::Empty) => {
            fade(&out.icon, if bright { LIFTED } else { REST / 2.0 }, 0.22, 0.0);
            copy_when_made(out, rx, next, before, !bright);
        }
        got => {
            next.borrow_mut().take();
            let answer = match got {
                Ok(Some(path)) => Answer::Made(path),
                Ok(None) => Answer::Refused,
                _ => Answer::Lost,
            };
            out.deliver(answer, Some(before));
        }
    });
    *slot.borrow_mut() = Some(w);
}

/// What a finished copy changes: the clipboard, then the handle's check.
struct PasteOut {
    /// The viewer's file: what goes when its copy could not be made.
    file: PathBuf,
    icon: Retained<CALayer>,
    check: Retained<CALayer>,
    hovered: std::rc::Rc<Cell<bool>>,
    copied: std::rc::Rc<RefCell<Option<Work1>>>,
}

impl PasteOut {
    fn rest(&self) {
        fade(&self.icon, if self.hovered.get() { LIFTED } else { REST }, 0.2, 0.0);
    }

    /// The build's answer on the clipboard (`model::share_copy`), logged; the check when something went.
    fn deliver(&self, answer: Answer, asked_at: Option<isize>) {
        let copied = share_copy::deliver(&Pasteboard(pasteboard()), answer, &self.file, asked_at);
        // Always logged (Heimdall keeps the helper's stderr): the 2 Dec click left no line at all.
        eprintln!("{}", share_copy::line(&self.file, &copied));
        match copied {
            Copied::Put(path) => self.put(&path),
            Copied::Refused | Copied::HisOwnSince => self.rest(),
        }
    }

    /// The check, once the file is on the clipboard.
    fn put(&self, path: &Path) {
        #[cfg(feature = "lab")]
        LAB_LAST.with(|l| *l.borrow_mut() = Some(("copy".into(), path.to_path_buf())));
        #[cfg(not(feature = "lab"))]
        let _ = path;
        fade(&self.icon, 0.0, 0.1, 0.0);
        fade(&self.check, 1.0, 0.1, 0.0);
        let (icon, check, hovered) = (self.icon.clone(), self.check.clone(), self.hovered.clone());
        let w = sys::after_cancellable(1.2, move || {
            fade(&check, 0.0, 0.25, 0.0);
            fade(&icon, if hovered.get() { LIFTED } else { REST }, 0.25, 0.0);
        });
        if let Some(old) = self.copied.borrow_mut().replace(w) {
            old.cancel();
        }
    }
}

fn ns_rect_of(r: Rect) -> CGRect {
    CGRect::new(CGPoint::new(r.x, r.y), CGSize::new(r.w, r.h))
}

/// The general clipboard; a lab run (FLOATING_ISLANDS_DIR) gets a pasteboard of its own, never the user's.
pub fn pasteboard() -> Retained<NSPasteboard> {
    match std::env::var("FLOATING_ISLANDS_DIR") {
        Ok(d) if !d.is_empty() => NSPasteboard::pasteboardWithName(&NSString::from_str("FloatingIslands.lab")),
        _ => NSPasteboard::generalPasteboard(),
    }
}

/// The app's clipboard for `model::share_copy`.
struct Pasteboard(Retained<NSPasteboard>);

impl Clipboard for Pasteboard {
    fn change_count(&self) -> isize {
        self.0.changeCount()
    }
    fn put_file(&self, path: &Path) {
        write_file(&self.0, path);
    }
}

/// Puts `path` on `pb` as a file.
pub fn write_file(pb: &NSPasteboard, path: &Path) {
    pb.clearContents();
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    let writer: Retained<ProtocolObject<dyn NSPasteboardWriting>> = ProtocolObject::from_retained(url);
    pb.writeObjects(&NSArray::from_retained_slice(&[writer]));
}

/// The file URLs on a pasteboard, as a drop target or a paste reads them.
#[cfg(feature = "lab")]
pub fn read_files(pb: &NSPasteboard) -> Vec<PathBuf> {
    let Some(items) = pb.pasteboardItems() else { return vec![] };
    items
        .iter()
        // SAFETY: a framework constant.
        .filter_map(|i| i.stringForType(unsafe { objc2_app_kit::NSPasteboardTypeFileURL }))
        .filter_map(|s| NSURL::URLWithString(&s))
        .filter_map(|u| u.path())
        .map(|p| PathBuf::from(p.to_string()))
        .collect()
}

/// Both are the same tracking area (by identity); `None` is never one.
pub fn same_area(a: Option<&NSTrackingArea>, b: Option<&NSTrackingArea>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if std::ptr::eq(a, b))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Review 23 Nov: entering the island-wide hover area must not light the share handle; only its own area does.
    #[test]
    fn only_the_handles_own_area_counts_as_entering_it() {
        let make = || unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(10.0, 10.0)),
                NSTrackingAreaOptions::MouseEnteredAndExited | NSTrackingAreaOptions::ActiveAlways,
                None,
                None,
            )
        };
        let (handle, island) = (make(), make());
        assert!(same_area(Some(&handle), Some(&handle)));
        assert!(!same_area(Some(&island), Some(&handle)), "the island's hover area is not the handle's");
        assert!(!same_area(None, Some(&handle)) && !same_area(Some(&handle), None) && !same_area(None, None));
    }
}
