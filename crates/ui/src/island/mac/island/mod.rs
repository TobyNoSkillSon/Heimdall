//! The island's AppKit side: `object::Island` painted by one layer tree (`paint`) in one window at the notch, its
//! click target and its clock (`host`), text measured with AppKit (`measure`), content drawn once per state
//! (`raster`), and the offscreen renders and checks (`checks`). Module paths stay `crate::mac::island::*`.
//!
//! The rest of the UI talks to the island only through `apply` (and `notice` for lines with a pull-down, whose body
//! it measures first); the island talks back through the sink (`UiAction`s) and the health handler.

pub(crate) mod bench;
pub(crate) mod checks;
pub(crate) mod copy;
pub(crate) mod field;
pub(crate) mod host;
pub(crate) mod loops;
pub(crate) mod measure;
pub(crate) mod paint;
pub(crate) mod raster;
#[cfg(feature = "lab")]
pub(crate) mod typing;

use objc2_foundation::MainThreadMarker;

pub(crate) use self::field::digit_pressed;
use self::host::{with_host, Host, Place, HOST};
use crate::agent_notice::{AgentNotice, Detail, NoticeKind};
use crate::island::object::Event;
use crate::island::{CommandCue, HealthControl, IslandReport};
use crate::model::UiAction;

/// Note drawings kept (the newest few): more than one turn holds (`MAX_TURN_NOTES`).
const MAX_NOTES: usize = crate::island::object::MAX_TURN_NOTES + 2;

/// Creates the island at launch (windows ordered out, so the capture filters can exclude them from the start).
pub(crate) fn install(mtm: MainThreadMarker) {
    if HOST.with(|h| h.borrow().is_some()) {
        return;
    }
    let place = super::util::pointer_screen(mtm).map(|s| Place::of(&s)).unwrap_or_else(Place::offscreen);
    let host = Host::new(mtm, place, false);
    HOST.with(|h| *h.borrow_mut() = Some(host));
    watch_displays(mtm);
    watch_digit_focus();
}

// A question can remain still across app switches. Release its global keys on entry
// to a game and restore only the current tab's keys on return.
fn watch_digit_focus() {
    use objc2_app_kit::{NSWorkspace, NSWorkspaceDidActivateApplicationNotification};
    let block = block2::RcBlock::new(|_: std::ptr::NonNull<objc2_foundation::NSNotification>| {
        refresh_digits();
    });
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    let observer = unsafe {
        center.addObserverForName_object_queue_usingBlock(Some(NSWorkspaceDidActivateApplicationNotification), None, None, &block)
    };
    std::mem::forget(observer);
}

fn refresh_digits() {
    if let Some(mtm) = MainThreadMarker::new() {
        if with_host(|h| h.refresh_digits(mtm)).is_some() || HOST.with(|h| h.try_borrow().is_ok()) {
            return;
        }
    }
    dispatch2::DispatchQueue::main().exec_async(refresh_digits);
}

// ---- islands display (night 1107: bug notes 2026-11-07T21-57-37, 2026-11-07T02-02-35) ----
/// The displays' names for the settings tool, now and at each display change, when the island is also laid out
/// again where it is (`Host::screens_changed`). One observer for the app's lifetime; nothing runs between changes.
fn watch_displays(mtm: MainThreadMarker) {
    publish_displays(mtm);
    let block = block2::RcBlock::new(|_: std::ptr::NonNull<objc2_foundation::NSNotification>| {
        // After AppKit's own handling of the change, on the next turn of the main queue.
        dispatch2::DispatchQueue::main().exec_async(|| {
            if let Some(mtm) = MainThreadMarker::new() {
                publish_displays(mtm);
            }
            reanchor();
        });
    });
    let center = objc2_foundation::NSNotificationCenter::defaultCenter();
    let observer = unsafe {
        center.addObserverForName_object_queue_usingBlock(Some(objc2_app_kit::NSApplicationDidChangeScreenParametersNotification), None, None, &block)
    };
    // Kept for the app's lifetime.
    std::mem::forget(observer);
}

/// `Host::screens_changed`; a busy host is laid out on the next turn of the main queue, until it is (as `pin`).
fn reanchor() {
    let done = with_host(|h| h.screens_changed());
    if done.is_none() && HOST.with(|h| h.try_borrow_mut().is_err()) {
        dispatch2::DispatchQueue::main().exec_async(reanchor);
    }
}

fn publish_displays(mtm: MainThreadMarker) {
    // Twins numbered by the panel, as the menu lists them and the lock matches (`islands_display::screen_names`).
    crate::islands_display::set_connected(crate::islands_display::screen_names(mtm));
}

/// Settings `islands_display`: the display the notch island stays on (`None`: it follows the pointer). A showing island
/// moves at once; a resting one opens there next.
pub(crate) fn lock_display(name: Option<String>) {
    if host::set_locked(name) {
        lock_changed();
    }
}

/// `Host::lock_changed`; a busy host on the next turn of the main queue, until it is (as `pin`).
fn lock_changed() {
    let done = with_host(|h| h.lock_changed());
    if done.is_none() && HOST.with(|h| h.try_borrow_mut().is_err()) {
        dispatch2::DispatchQueue::main().exec_async(lock_changed);
    }
}
// ---- end islands display ----

/// Creates the island for checks and renders: never on a display, on a virtual clock starting at 0.
pub(crate) fn install_offscreen(mtm: MainThreadMarker) {
    let mut host = Host::new(mtm, Place::offscreen(), true);
    host.clock = Some(0.0);
    HOST.with(|h| *h.borrow_mut() = Some(host));
}

/// Where the island's actions go (crates/app, as `UiAction`s).
pub(crate) fn set_sink(sink: Box<dyn Fn(UiAction)>) {
    host::set_sink(sink);
}

/// Who opens Settings or the menu for a problem's fix button (the UI state), and tells the app.
pub(crate) fn set_health_handler(h: Box<dyn Fn(String, HealthControl)>) {
    host::set_health(h);
}

/// Events that arrived while `HOST` was already borrowed (AppKit re-entrancy inside `Host::render`):
/// kept in strict FIFO order and drained on the next main-queue turn, so `Event::Chat`, `Event::Speaking`,
/// `Event::SpokenText`, and `Event::LastReply` are never silently dropped.
enum Pending {
    Event(Event),
    Notice(AgentNotice),
}

thread_local! {
    static PENDING: std::cell::RefCell<std::collections::VecDeque<Pending>> = const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
    static DRAIN_SCHEDULED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn enqueue_pending(item: Pending) {
    PENDING.with(|q| q.borrow_mut().push_back(item));
    schedule_drain();
}

fn schedule_drain() {
    if !DRAIN_SCHEDULED.replace(true) {
        dispatch2::DispatchQueue::main().exec_async(drain_pending);
    }
}

fn drain_pending() {
    DRAIN_SCHEDULED.set(false);
    loop {
        if HOST.with(|h| h.try_borrow_mut().is_err()) {
            schedule_drain();
            return;
        }
        let next = PENDING.with(|q| q.borrow_mut().pop_front());
        match next {
            Some(Pending::Event(ev)) => apply_now(ev),
            Some(Pending::Notice(n)) => notice_now(n),
            None => return,
        }
    }
}

fn host_busy() -> bool {
    HOST.with(|h| h.try_borrow_mut().is_err()) || PENDING.with(|q| !q.borrow().is_empty())
}

fn apply_now(ev: Event) {
    with_host(|h| h.apply(ev));
}

fn notice_now(notice: AgentNotice) {
    with_host(|h| {
        let body = notice.detail.as_ref().and_then(|d| {
            let log = matches!(d, Detail::Text(_)) && notice.kind == NoticeKind::Error;
            let doc = raster::note(d, log, crate::island::object::note_max_w(&h.place.display), h.place.display.scale)?;
            let size = (doc.w, doc.h);
            h.tree.rasters.keep_note(&notice.id, doc, MAX_NOTES);
            Some(size)
        });
        h.apply(Event::Notice { notice, body });
    });
}

/// Anything that happens to the island.
pub(crate) fn apply(ev: Event) {
    if host_busy() {
        enqueue_pending(Pending::Event(ev));
        return;
    }
    apply_now(ev);
}

/// An agent notice. A line with a pull-down has its body drawn first (as wide as its content needs, up to what the
/// display allows), so the island knows its size.
pub(crate) fn notice(notice: AgentNotice) {
    if host_busy() {
        enqueue_pending(Pending::Notice(notice));
        return;
    }
    notice_now(notice);
}

/// ⌃⌘H: the conversation pulled down with its composer focused (again, while Toby types in it, pulls it up).
pub(crate) fn open_chat() {
    with_host(|h| h.open_chat());
}

/// Something needs Toby: the menu-bar helmet is red.
pub(crate) fn alerting() -> bool {
    with_host(|h| h.island.alerting()).unwrap_or(false)
}

/// The active Space changed: a showing island is ordered in again there.
pub(crate) fn space_changed() {
    with_host(|h| {
        let now = h.now();
        if h.island.frame(now).visible && !h.offscreen {
            let (panel, control) = h.panels();
            panel.orderFrontRegardless();
            h.join_overlay(&panel, crate::island::ISLAND_WINDOW_TITLE);
            if control.isVisible() {
                control.orderFrontRegardless();
                h.join_overlay(&control, host::CONTROL_WINDOW_TITLE);
            }
        }
    });
}

/// A command cue the island never received (Listening off): reported, not shown.
pub(crate) fn not_taken(cue: &CommandCue, why: &'static str) {
    if let Some(r) = IslandReport::not_taken(cue, why) {
        host::emit(UiAction::Island(r));
    }
}

/// Drawing mode keeps the island on its display, and above its overlay (which sits above menus) while it is up.
/// Pointing rises with them. A busy host is pinned on the next turn of the main queue, so the windows never part.
pub(crate) fn pin(display: Option<u32>) {
    let done = with_host(|h| {
        h.pinned = display;
        let (island, control) = host::levels(display.is_some());
        let (panel, target) = h.panels();
        panel.setLevel(island);
        target.setLevel(control);
        if let Some(pointer) = super::draw::point::panel() {
            pointer.setLevel(if display.is_some() { super::draw::overlay::LEVEL } else { super::draw::point::LEVEL });
        }
    });
    let busy = done.is_none() && HOST.with(|h| h.try_borrow_mut().is_err());
    if busy {
        dispatch2::DispatchQueue::main().exec_async(move || pin(display));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bug note 2026-12-17T14-25-56: while `HOST` is borrowed (re-entrancy), `apply` must not silently drop
    /// `Event::Chat` or speech events; it queues them in strict FIFO order so `drain_pending` applies them once free.
    #[test]
    fn reentrant_events_queue_in_fifo_order_instead_of_dropping() {
        PENDING.with(|q| q.borrow_mut().clear());
        DRAIN_SCHEDULED.set(true); // keep dispatch from touching the run loop in a unit test
        // A shared host borrow also prevents with_host from delivering a mutable update.
        HOST.with(|host| {
            let _guard = host.borrow();
            apply(Event::Speaking(true));
        });
        assert!(host_busy(), "non-empty queue forces later events behind queued ones");
        apply(Event::SpokenText(Some("Hello.".into())));
        apply(Event::Chat(vec![]));
        let order: Vec<&'static str> = PENDING.with(|q| {
            q.borrow_mut()
                .drain(..)
                .map(|p| match p {
                    Pending::Event(Event::Speaking(true)) => "speaking",
                    Pending::Event(Event::SpokenText(_)) => "spoken",
                    Pending::Event(Event::Chat(_)) => "chat",
                    _ => "other",
                })
                .collect()
        });
        DRAIN_SCHEDULED.set(false);
        assert_eq!(order, vec!["speaking", "spoken", "chat"]);
        assert!(!host_busy());
    }
}
