//! macOS side of Seeing's input journal (`input.rs`): global and local NSEvent monitors for mouse events only, the
//! active-app notification, and the window lookups (CGWindowList under the recorder's Screen Recording permission).
//!
//! - No permission is asked for: NSEvent's monitors deliver mouse events without one (keyboard events would need
//!   Accessibility, and are never asked for: `MOUSE_ONLY`).
//! - Monitors are added and removed on the main queue, where AppKit delivers them; the handler only stamps the event
//!   and hands it to the journal thread (`try_send`, dropped when the thread is 4,096 events behind).
use crate::input::{Journaler, Probe, Raw};
use anyhow::Result;
use block2::RcBlock;
use dispatch2::DispatchQueue;
use heimdall_archive::input::Window;
use objc2::{msg_send, rc::Retained, runtime::{AnyObject, ProtocolObject}};
use objc2_app_kit::{NSEvent, NSEventMask, NSEventType, NSRunningApplication, NSWorkspace, NSWorkspaceDidActivateApplicationNotification};
use objc2_core_graphics::*;
use objc2_foundation::{ns_string, NSNotification, NSObjectProtocol, NSPoint, NSString};
use std::{
    cell::RefCell,
    collections::HashMap,
    path::Path,
    ptr::NonNull,
    sync::{atomic::{AtomicBool, AtomicU64, Ordering}, Arc},
    thread::JoinHandle,
};

/// The only events the monitors ask macOS for: the pointer moving or dragging, a button going down, the scroll wheel.
/// No key, modifier or text event is in it, so nothing typed ever reaches Heimdall through the journal.
pub const MOUSE_ONLY: NSEventMask = NSEventMask::MouseMoved
    .union(NSEventMask::LeftMouseDragged)
    .union(NSEventMask::RightMouseDragged)
    .union(NSEventMask::OtherMouseDragged)
    .union(NSEventMask::LeftMouseDown)
    .union(NSEventMask::RightMouseDown)
    .union(NSEventMask::OtherMouseDown)
    .union(NSEventMask::ScrollWheel);

/// What an event type becomes; `None` for everything else (keys included), which is dropped unread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Move,
    Drag,
    Down,
    Scroll,
}
pub(crate) fn kind_of(t: NSEventType) -> Option<Kind> {
    match t {
        NSEventType::MouseMoved => Some(Kind::Move),
        NSEventType::LeftMouseDragged | NSEventType::RightMouseDragged | NSEventType::OtherMouseDragged => Some(Kind::Drag),
        NSEventType::LeftMouseDown | NSEventType::RightMouseDown | NSEventType::OtherMouseDown => Some(Kind::Down),
        NSEventType::ScrollWheel => Some(Kind::Scroll),
        _ => None,
    }
}

/// Cocoa's global point (bottom-left origin of the main display) in CoreGraphics' (top-left), the one window bounds
/// and display bounds use.
fn global(p: NSPoint) -> (f64, f64) {
    let main = CGDisplayBounds(CGMainDisplayID());
    (p.x, main.size.height - p.y)
}

/// The handler's work: stamp the event on the recorder's clock and hand it over. Nothing once the journal stopped.
fn forward(e: NonNull<NSEvent>, tx: &crossbeam_channel::Sender<Raw>, alive: &AtomicBool) {
    if !alive.load(Ordering::Acquire) {
        return;
    }
    // SAFETY: AppKit hands the handler a live event for the call.
    let e = unsafe { e.as_ref() };
    let Some(kind) = kind_of(e.r#type()) else { return };
    let (host_ns, wall_ns) = (capture::host_now_ns(), heimdall_archive::wall_ns());
    let (x, y) = global(NSEvent::mouseLocation());
    let raw = match kind {
        Kind::Move | Kind::Drag => Raw::Move { host_ns, wall_ns, x, y, drag: kind == Kind::Drag },
        Kind::Down => Raw::Down { host_ns, wall_ns, x, y, button: e.buttonNumber().clamp(0, 255) as u8, clicks: e.clickCount().clamp(0, 255) as u8 },
        Kind::Scroll => Raw::Scroll {
            host_ns,
            wall_ns,
            x,
            y,
            dx: e.scrollingDeltaX(),
            dy: e.scrollingDeltaY(),
            precise: e.hasPreciseScrollingDeltas(),
            momentum: !e.momentumPhase().is_empty(),
        },
    };
    send(raw, tx, alive);
}
/// Hands `raw` to the journal thread while it runs; never blocks the main thread.
fn send(raw: Raw, tx: &crossbeam_channel::Sender<Raw>, alive: &AtomicBool) {
    if alive.load(Ordering::Acquire) {
        let _ = tx.try_send(raw);
    }
}

/// The monitors and observer one journal added, kept on the main thread until it stops.
struct Installed {
    monitors: Vec<Retained<AnyObject>>,
    observer: Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
}
thread_local! {
    static INSTALLED: RefCell<HashMap<u64, Installed>> = RefCell::new(HashMap::new());
}

/// On the main queue: adds the monitors for journal `id`, unless it stopped before the queue got here.
fn install(id: u64, tx: crossbeam_channel::Sender<Raw>, alive: Arc<AtomicBool>) {
    if !alive.load(Ordering::Acquire) {
        return;
    }
    let mut monitors = vec![];
    let (t, a) = (tx.clone(), alive.clone());
    let global = RcBlock::new(move |e: NonNull<NSEvent>| forward(e, &t, &a));
    if let Some(m) = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(MOUSE_ONLY, &global) {
        monitors.push(m);
    }
    // Heimdall's own windows (the agent window, the transcript): a global monitor does not see them.
    let (t, a) = (tx.clone(), alive.clone());
    let local = RcBlock::new(move |e: NonNull<NSEvent>| -> *mut NSEvent {
        forward(e, &t, &a);
        e.as_ptr()
    });
    // SAFETY: the block returns the event it was given, unchanged.
    if let Some(m) = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(MOUSE_ONLY, &local) } {
        monitors.push(m);
    }
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    let activated = RcBlock::new(move |_: NonNull<NSNotification>| {
        send(Raw::Activated { host_ns: capture::host_now_ns(), wall_ns: heimdall_archive::wall_ns() }, &tx, &alive);
    });
    // SAFETY: a system notification name; the block lives in the observer until `remove`.
    let observer = Some(unsafe { center.addObserverForName_object_queue_usingBlock(Some(NSWorkspaceDidActivateApplicationNotification), None, None, &activated) });
    INSTALLED.with(|i| i.borrow_mut().insert(id, Installed { monitors, observer }));
}
/// On the main queue: removes journal `id`'s monitors and observer.
fn remove(id: u64) {
    let Some(installed) = INSTALLED.with(|i| i.borrow_mut().remove(&id)) else { return };
    for m in &installed.monitors {
        // SAFETY: monitors NSEvent returned to `install`.
        unsafe { NSEvent::removeMonitor(m) };
    }
    if let Some(token) = &installed.observer {
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        // SAFETY: the token the center returned to `install`.
        unsafe { center.removeObserver(&*(Retained::as_ptr(token) as *const AnyObject)) };
    }
}

/// Window lookups through CGWindowList (read-only; titles come with the recorder's Screen Recording permission).
#[derive(Default)]
pub(crate) struct MacProbe {
    bundles: HashMap<i32, Option<String>>,
}
impl MacProbe {
    fn bundle(&mut self, pid: i32) -> Option<String> {
        self.bundles
            .entry(pid)
            .or_insert_with(|| NSRunningApplication::runningApplicationWithProcessIdentifier(pid).and_then(|a| a.bundleIdentifier()).map(|s| s.to_string()))
            .clone()
    }
    /// Frontmost visible, non-excluded window containing `(x, y)` without materializing the full window list or
    /// allocating per-window `NSString` keys.
    fn find_window_under(&self, x: f64, y: f64, own: i32) -> Option<(i32, Option<u32>, String, Option<[f64; 4]>)> {
        #[allow(unused_unsafe)]
        let windows = unsafe {
            CGWindowListCopyWindowInfo(
                CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements,
                0,
            )
        }?;
        #[allow(unused_unsafe)]
        let count = unsafe { windows.count() };
        for i in 0..count {
            // SAFETY: CGWindowList's entries are dictionaries; read by static key only.
            unsafe {
                let dict = &*(windows.value_at_index(i) as *const AnyObject);
                let alpha = number_key(dict, ns_string!("kCGWindowAlpha")).unwrap_or(1.);
                if alpha <= 0. {
                    continue;
                }
                let frame = bounds_frame(dict);
                if !contains(&frame, x, y) {
                    continue;
                }
                let owner = number_key(dict, ns_string!("kCGWindowOwnerPID")).map_or(-1, |n| n as i32);
                let title = window_title(dict);
                if crate::is_excluded_window(Some(owner), own, Some(title.as_str())) {
                    continue;
                }
                let id = number_key(dict, ns_string!("kCGWindowNumber")).map(|n| n as u32);
                return Some((owner, id, title, frame));
            }
        }
        None
    }
    /// Frontmost normal-layer, non-excluded window of `pid` without materializing non-matching windows or allocating
    /// per-window `NSString` keys.
    fn find_active_window(&self, pid: i32, own: i32) -> Option<(Option<u32>, String, Option<[f64; 4]>)> {
        #[allow(unused_unsafe)]
        let windows = unsafe {
            CGWindowListCopyWindowInfo(
                CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements,
                0,
            )
        }?;
        #[allow(unused_unsafe)]
        let count = unsafe { windows.count() };
        for i in 0..count {
            // SAFETY: CGWindowList's entries are dictionaries; read by static key only.
            unsafe {
                let dict = &*(windows.value_at_index(i) as *const AnyObject);
                let owner = number_key(dict, ns_string!("kCGWindowOwnerPID")).map_or(-1, |n| n as i32);
                if owner != pid {
                    continue;
                }
                let layer = number_key(dict, ns_string!("kCGWindowLayer")).map_or(-1, |n| n as i32);
                if layer != 0 {
                    continue;
                }
                let title = window_title(dict);
                if crate::is_excluded_window(Some(owner), own, Some(title.as_str())) {
                    continue;
                }
                let id = number_key(dict, ns_string!("kCGWindowNumber")).map(|n| n as u32);
                let frame = bounds_frame(dict);
                return Some((id, title, frame));
            }
        }
        None
    }
}
/// The frontmost normal-layer window of `pid` in `windows` (front to back), skipping Heimdall's own windows that are
/// never captured (`is_excluded_window`), as `under` does (review 19 Nov, S4).
#[cfg(test)]
fn front_window(windows: Vec<(i32, i32, f64, Option<u32>, String, Option<[f64; 4]>)>, pid: i32, own: i32) -> Option<(i32, i32, f64, Option<u32>, String, Option<[f64; 4]>)> {
    windows.into_iter().find(|(owner, layer, _, _, title, _)| *owner == pid && *layer == 0 && !crate::is_excluded_window(Some(*owner), own, Some(title.as_str())))
}
/// A dictionary's number by a static Objective-C key (zero per-lookup `NSString` allocation).
unsafe fn number_key(dict: &AnyObject, key: &NSString) -> Option<f64> {
    let n: Option<Retained<AnyObject>> = msg_send![dict, objectForKey: key];
    n.map(|n| msg_send![&*n, doubleValue])
}
unsafe fn bounds_frame(dict: &AnyObject) -> Option<[f64; 4]> {
    let bounds: Option<Retained<AnyObject>> = msg_send![dict, objectForKey: ns_string!("kCGWindowBounds")];
    bounds.and_then(|b| {
        Some([
            number_key(&b, ns_string!("X"))?,
            number_key(&b, ns_string!("Y"))?,
            number_key(&b, ns_string!("Width"))?,
            number_key(&b, ns_string!("Height"))?,
        ])
    })
}
unsafe fn window_title(dict: &AnyObject) -> String {
    let name: Option<Retained<NSString>> = msg_send![dict, objectForKey: ns_string!("kCGWindowName")];
    name.map(|s| s.to_string()).unwrap_or_default()
}
fn contains(frame: &Option<[f64; 4]>, x: f64, y: f64) -> bool {
    frame.is_some_and(|[fx, fy, w, h]| x >= fx && x < fx + w && y >= fy && y < fy + h)
}
impl Probe for MacProbe {
    fn display(&mut self, x: f64, y: f64) -> Option<u32> {
        let (mut id, mut count) = (0u32, 0u32);
        // SAFETY: room for one display id and its count.
        let e = unsafe { CGGetDisplaysWithPoint(NSPoint::new(x, y), 1, &mut id, &mut count) };
        (e == CGError::Success && count > 0).then_some(id)
    }
    fn under(&mut self, x: f64, y: f64) -> Option<Window> {
        objc2::rc::autoreleasepool(|_| {
            let own = std::process::id() as i32;
            let (owner, window_id, title, frame) = self.find_window_under(x, y, own)?;
            Some(Window { app: self.bundle(owner), window_id, title, frame })
        })
    }
    fn active(&mut self) -> Option<Window> {
        objc2::rc::autoreleasepool(|_| {
            let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
            let pid = app.processIdentifier();
            let bundle = app.bundleIdentifier().map(|s| s.to_string());
            self.bundles.insert(pid, bundle.clone());
            let front = self.find_active_window(pid, std::process::id() as i32);
            Some(match front {
                Some((window_id, title, frame)) => Window { app: bundle, window_id, title, frame },
                None => Window { app: bundle, ..Default::default() },
            })
        })
    }
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Seeing's input journal while the screen is recorded: started with the recording, stopped (and its monitors
/// removed) when dropped. Nothing is journaled after the drop begins.
pub struct InputJournal {
    id: u64,
    alive: Arc<AtomicBool>,
    stop: Option<crossbeam_channel::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    #[cfg(test)]
    tx: crossbeam_channel::Sender<Raw>,
}
impl InputJournal {
    /// Journals into the archive of `session`.
    pub fn start(session: &Path) -> Result<Self> {
        Self::spawn(session, MacProbe::default(), true)
    }
    fn spawn<P: Probe + Send + 'static>(session: &Path, probe: P, monitors: bool) -> Result<Self> {
        let writer = heimdall_archive::input::Writer::open(session)?;
        let (tx, rx) = crossbeam_channel::bounded(4096);
        let (stop, stopped) = crossbeam_channel::bounded::<()>(0);
        let alive = Arc::new(AtomicBool::new(true));
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let thread = std::thread::Builder::new().name("heimdall-input-journal".into()).spawn(move || {
            // Background work: the journal never competes with the recorder or the UI.
            unsafe { libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0) };
            let mut failed = false;
            crate::input::run(Journaler::new(probe), rx, stopped, || (capture::host_now_ns(), heimdall_archive::wall_ns()), |batch| {
                match writer.append(batch) {
                    Ok(()) => failed = false,
                    Err(e) if !failed => {
                        failed = true;
                        eprintln!("Input journal: a batch was not written: {e:#}");
                    }
                    Err(_) => {}
                }
            });
        })?;
        if monitors {
            let (t, a) = (tx.clone(), alive.clone());
            DispatchQueue::main().exec_async(move || install(id, t, a));
        }
        #[cfg(not(test))]
        drop(tx);
        Ok(Self {
            id,
            alive,
            stop: Some(stop),
            thread: Some(thread),
            #[cfg(test)]
            tx,
        })
    }
}
impl Drop for InputJournal {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        let id = self.id;
        DispatchQueue::main().exec_async(move || remove(id));
        drop(self.stop.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use heimdall_archive::input::Event;

    #[test]
    fn the_monitors_ask_for_no_key_event_and_keys_become_nothing() {
        let keys = NSEventMask::KeyDown | NSEventMask::KeyUp | NSEventMask::FlagsChanged;
        assert!(!MOUSE_ONLY.intersects(keys), "no key, key-up or modifier event is asked for");
        for t in [NSEventType::KeyDown, NSEventType::KeyUp, NSEventType::FlagsChanged, NSEventType::ApplicationDefined, NSEventType::SystemDefined] {
            assert_eq!(kind_of(t), None, "{t:?} is dropped unread");
        }
        assert_eq!(kind_of(NSEventType::MouseMoved), Some(Kind::Move));
        assert_eq!(kind_of(NSEventType::RightMouseDown), Some(Kind::Down));
        assert_eq!(kind_of(NSEventType::ScrollWheel), Some(Kind::Scroll));
    }

    /// Review 19 Nov (S4): Heimdall's own uncaptured windows (the island, the pointer) are never the journal's active
    /// window, as they are never the window under a click.
    #[test]
    fn the_active_window_skips_heimdalls_excluded_windows() {
        let island = crate::EXCLUDED_WINDOW_TITLE.to_string();
        let windows = vec![(7, 0, 1., Some(1), island.clone(), None), (7, 0, 1., Some(2), "Transcript".to_string(), None), (9, 0, 1., Some(3), "Notes".to_string(), None)];
        assert_eq!(front_window(windows.clone(), 7, 7).map(|w| w.3), Some(Some(2)), "own excluded window skipped");
        assert_eq!(front_window(windows.clone(), 9, 7).map(|w| w.3), Some(Some(3)));
        let other = vec![(9, 0, 1., Some(4), island, None)];
        assert_eq!(front_window(other, 9, 7).map(|w| w.3), Some(Some(4)), "another app's window with the title is kept");
    }

    #[test]
    fn contains_respects_half_open_window_bounds() {
        let frame = Some([10., 20., 100., 50.]);
        assert!(contains(&frame, 10., 20.));
        assert!(contains(&frame, 109.9, 69.9));
        assert!(!contains(&frame, 110., 20.));
        assert!(!contains(&frame, 10., 70.));
        assert!(!contains(&None, 10., 20.));
    }

    struct Fixed;
    impl Probe for Fixed {
        fn display(&mut self, _x: f64, _y: f64) -> Option<u32> {
            Some(1)
        }
        fn under(&mut self, _x: f64, _y: f64) -> Option<Window> {
            None
        }
        fn active(&mut self) -> Option<Window> {
            Some(Window { app: Some("com.example.editor".into()), window_id: Some(4), title: "Notes".into(), frame: None })
        }
    }

    /// Seeing off: once the journal is dropped, nothing more reaches the archive, and what came before is kept.
    #[test]
    fn seeing_off_journals_nothing_more() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let session = dir.path().join("session-input-journal");
        let journal = InputJournal::spawn(&session, Fixed, false)?;
        let tx = journal.tx.clone();
        let alive = journal.alive.clone();
        let now = || (capture::host_now_ns(), heimdall_archive::wall_ns());
        let (h, w) = now();
        send(Raw::Move { host_ns: h, wall_ns: w, x: 10., y: 20., drag: false }, &tx, &alive);
        send(Raw::Down { host_ns: h + 1, wall_ns: w + 1, x: 10., y: 20., button: 0, clicks: 1 }, &tx, &alive);
        drop(journal);
        let (h, w) = now();
        send(Raw::Move { host_ns: h, wall_ns: w, x: 99., y: 99., drag: false }, &tx, &alive);
        send(Raw::Down { host_ns: h + 1, wall_ns: w + 1, x: 99., y: 99., button: 0, clicks: 1 }, &tx, &alive);
        assert!(tx.is_empty(), "nothing is handed over after Seeing off");
        let writer = heimdall_archive::input::Writer::open(&session)?;
        writer.settle()?;
        let db = heimdall_archive::store::open(dir.path())?;
        let records = heimdall_archive::input::range(&db, 0, u64::MAX >> 1, &[])?;
        // The thread's first window check may be stamped after the test's events: compare the kinds, not their order.
        let mut kinds: Vec<_> = records.iter().map(|r| r.event.kind()).collect();
        kinds.sort();
        assert_eq!(kinds, ["click", "pointer", "window"], "{records:?}");
        assert!(records.iter().all(|r| !matches!(r.event, Event::Pointer { x, .. } if x == 99.)));
        Ok(())
    }
}
