//! An Apple event waiting while one of Heimdall's menus is open closes the menu, so the event is answered.
//!
//! AppKit dispatches Apple events only from its ordinary event loop, never while a menu tracks. On 8 Dec the status
//! menu stayed open from 23:32:40 (its last open) until Toby's Quit in it at 00:05:44; the install's documented quit
//! (`tell application id "dev.heimdall.t3app" to quit`) sent at 23:47 and 23:48 sat unanswered on Heimdall's Apple
//! event port, the main thread idle in the menu's loop, and timed out (-1712) with nothing in the log (bug note
//! 2026-12-08T23-52-35). Lab check (AppKit app, main thread in the event-tracking mode): the quit waited on the port
//! (`mps_msgcount` 2) and was handled the instant the loop left that mode.
//!
//! While a menu of Heimdall's is open, a timer in the common modes (it fires inside the menu's tracking) reads the
//! port's queue; an event waiting there closes the open menus, and AppKit then dispatches it as usual: a quit runs the
//! menu's own drained Quit (`applicationShouldTerminate:`).

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{sel, Message};
use objc2_app_kit::NSMenu;
use objc2_foundation::{NSRunLoop, NSRunLoopCommonModes, NSTimer};

/// How often an open menu looks at the port: a waiting quit is answered within this of arriving.
const POLL_S: f64 = 0.25;

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    /// The Mach port this process receives Apple events on (AE.framework, AEMach.h).
    fn AEGetRegisteredMachPort() -> libc::mach_port_t;
}

unsafe extern "C" {
    fn mach_port_get_attributes(
        task: libc::mach_port_t,
        name: libc::mach_port_t,
        flavor: libc::c_int,
        info: *mut libc::c_int,
        count: *mut libc::c_uint,
    ) -> libc::c_int;
}

/// `mach_port_status_t` (mach/port.h): ten 32-bit fields.
#[repr(C)]
#[derive(Default)]
struct PortStatus {
    pset: u32,
    seqno: u32,
    mscount: u32,
    qlimit: u32,
    msgcount: u32,
    sorights: u32,
    srights: i32,
    pdrequest: i32,
    nsrequest: i32,
    flags: u32,
}
const MACH_PORT_RECEIVE_STATUS: libc::c_int = 2;

/// Apple events queued on this process's port and not yet dispatched (0 when the port cannot be read).
pub(crate) fn waiting() -> u32 {
    let mut status = PortStatus::default();
    let mut count = (std::mem::size_of::<PortStatus>() / 4) as libc::c_uint;
    // SAFETY: plain Mach calls on this task's own port, into a buffer of `count` words.
    #[allow(deprecated)]
    let r = unsafe {
        mach_port_get_attributes(
            libc::mach_task_self(),
            AEGetRegisteredMachPort(),
            MACH_PORT_RECEIVE_STATUS,
            (&mut status as *mut PortStatus).cast(),
            &mut count,
        )
    };
    if r == 0 { status.msgcount } else { 0 }
}

/// Whether the open menus close now: some are open and an Apple event waits behind them.
fn closes(open: usize, waiting: u32) -> bool {
    open > 0 && waiting > 0
}

thread_local! {
    /// Heimdall's top-level menus now open (main thread only), and the timer watching the port while any is.
    static OPEN: RefCell<(Vec<Retained<NSMenu>>, Option<Retained<NSTimer>>)> = const { RefCell::new((Vec::new(), None)) };
}

/// A menu of Heimdall's opened (`menuWillOpen:`); a top-level one starts the watch. `target` answers `selector` with
/// `tick` (the controller's `appleEventWatch:`).
pub(crate) fn menu_opened(menu: &NSMenu, target: &AnyObject) {
    // SAFETY: reads the menu's parent on the main thread.
    if unsafe { menu.supermenu() }.is_some() { return }
    OPEN.with(|o| {
        let mut o = o.borrow_mut();
        if !o.0.iter().any(|m| std::ptr::eq(&**m, menu)) { o.0.push(menu.retain()); }
        if o.1.is_none() {
            // SAFETY: a repeating timer on the main run loop, in the common modes (they include menu tracking).
            let timer = unsafe {
                NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(POLL_S, target, sel!(appleEventWatch:), None, true)
            };
            unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
            o.1 = Some(timer);
        }
    });
}

/// A menu of Heimdall's closed (`menuDidClose:`); the last top-level one ends the watch.
pub(crate) fn menu_closed(menu: &NSMenu) {
    OPEN.with(|o| {
        let mut o = o.borrow_mut();
        o.0.retain(|m| !std::ptr::eq(&**m, menu));
        if o.0.is_empty() { if let Some(t) = o.1.take() { t.invalidate() } }
    });
}

/// The watch's timer: an Apple event waiting closes every open menu of Heimdall's.
pub(crate) fn tick() {
    let open = OPEN.with(|o| o.borrow().0.clone());
    if open.is_empty() {
        OPEN.with(|o| if let Some(t) = o.borrow_mut().1.take() { t.invalidate() });
        return;
    }
    let n = waiting();
    if !closes(open.len(), n) { return }
    eprintln!("menu: closed for {n} waiting Apple event(s) (a quit or a script); AppKit answers them once it is shut");
    // Outside the borrow: closing calls `menuDidClose:`, which takes it.
    for menu in open { menu.cancelTrackingWithoutAnimation() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[link(name = "CoreServices", kind = "framework")]
    unsafe extern "C" {
        fn AECreateDesc(kind: u32, data: *const libc::c_void, size: isize, out: *mut [usize; 2]) -> i16;
        fn AECreateAppleEvent(class: u32, id: u32, target: *const [usize; 2], ret: i16, tx: i32, out: *mut [usize; 2]) -> i16;
        fn AESendMessage(event: *const [usize; 2], reply: *mut [usize; 2], mode: i32, timeout: libc::c_long) -> i32;
        fn AEDisposeDesc(desc: *mut [usize; 2]) -> i16;
    }
    const fn code(s: &[u8; 4]) -> u32 { u32::from_be_bytes(*s) }

    /// Sends one Apple event to `pid` and waits for no reply.
    fn send_to(pid: i32) {
        let (mut target, mut event, mut reply) = ([0usize; 2], [0usize; 2], [0usize; 2]);
        unsafe {
            assert_eq!(AECreateDesc(code(b"kpid"), (&pid as *const i32).cast(), 4, &mut target), 0);
            assert_eq!(AECreateAppleEvent(code(b"hmdl"), code(b"test"), &target, -1, 0, &mut event), 0);
            // kAENoReply: nothing waits for a handler, as the quit waited behind the menu.
            assert_eq!(AESendMessage(&event, &mut reply, 0x1, -1), 0);
            AEDisposeDesc(&mut event);
            AEDisposeDesc(&mut target);
        }
    }

    /// The other process of `an_undispatched_apple_event_shows_as_waiting` (an event to one's own process is dispatched
    /// at once, never queued): run by that test with `HEIMDALL_AE_TEST_TARGET`; alone it does nothing.
    #[test]
    fn apple_event_sender() {
        if let Some(pid) = std::env::var("HEIMDALL_AE_TEST_TARGET").ok().and_then(|p| p.parse().ok()) { send_to(pid) }
    }

    /// Bug note 2026-12-08T23-52-35: the quit event sat on the Apple event port while the menu tracked. What the
    /// watch reads is that port's queue: an event another process sent here, not yet dispatched, shows there.
    #[test]
    fn an_undispatched_apple_event_shows_as_waiting() {
        assert_eq!(waiting(), 0, "nothing sent yet");
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "mac::apple_events::tests::apple_event_sender", "--nocapture"])
            .env("HEIMDALL_AE_TEST_TARGET", std::process::id().to_string())
            .output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while waiting() == 0 && std::time::Instant::now() < until { std::thread::sleep(std::time::Duration::from_millis(5)) }
        assert!(waiting() >= 1, "the event sent to this process waits on its port");
    }

    #[test]
    fn only_a_waiting_event_closes_an_open_menu() {
        assert!(closes(1, 1) && closes(2, 3));
        assert!(!closes(0, 1), "no menu open: AppKit dispatches it itself");
        assert!(!closes(1, 0), "a menu with nothing waiting stays open");
    }
}
