//! Main-thread, process-local activities. No preference or automatic update check.
use super::util::ns;
use objc2::{msg_send, rc::{Allocated, Retained}, runtime::{AnyClass, AnyObject}};
use objc2_app_kit::NSMenuItem;
use objc2_foundation::NSBundle;
use std::cell::{OnceCell, RefCell};

struct Awake(Retained<AnyObject>, Retained<AnyObject>);
impl Drop for Awake {
    fn drop(&mut self) {
        unsafe { let _: () = msg_send![&*self.0, endActivity: &*self.1]; }
    }
}

thread_local! {
    static AWAKE: RefCell<Option<Awake>> = const { RefCell::new(None) };
    static CONTROLLER: OnceCell<Option<Retained<AnyObject>>> = const { OnceCell::new() };
}

pub(super) fn stop() {
    AWAKE.with(|slot| drop(slot.take()));
}

pub(super) fn active() -> bool {
    AWAKE.with(|slot| slot.borrow().is_some())
}

fn flip<T>(slot: &RefCell<Option<T>>, begin: impl FnOnce() -> Option<T>) {
    if slot.take().is_none() {
        slot.replace(begin());
    }
}

pub(super) fn toggle() {
    AWAKE.with(|slot| flip(slot, || unsafe {
        if cfg!(test) { return None; }
        let info: Retained<AnyObject> = msg_send![objc2::class!(NSProcessInfo), processInfo];
        // NSActivityIdleSystemSleepDisabled only. No display or system preference change.
        let token: Option<Retained<AnyObject>> = msg_send![&*info, beginActivityWithOptions: 1usize << 20, reason: &*ns("Caffeinated — keep remote connections available")];
        token.map(|t| Awake(info, t))
    }));
}

#[test]
fn off_and_exit_each_release_once_without_power_calls() {
    use std::cell::Cell;
    struct Fake<'a>(&'a Cell<u8>);
    impl Drop for Fake<'_> {
        fn drop(&mut self) { self.0.set(self.0.get() + 1); }
    }
    let count = Cell::new(0);
    let slot = RefCell::new(None);
    flip(&slot, || None);
    assert!(slot.borrow().is_none());
    flip(&slot, || Some(Fake(&count)));
    assert!(slot.borrow().is_some());
    flip(&slot, || panic!("off must not acquire"));
    assert_eq!(count.get(), 1);
    flip(&slot, || Some(Fake(&count)));
    drop(slot.take());
    drop(slot.take());
    assert_eq!(count.get(), 2);
}

pub(super) fn sparkle() -> bool {
    cfg!(feature = "public") && std::env::var("HEIMDALL_UPDATE").as_deref() != Ok("0")
        && NSBundle::mainBundle().objectForInfoDictionaryKey(&ns("SUPublicEDKey")).is_some()
}

fn controller() -> Option<Retained<AnyObject>> {
    let app = NSBundle::mainBundle();
    let path = ns(&format!("{}/Sparkle.framework", app.privateFrameworksPath()?));
    let framework = NSBundle::bundleWithPath(&path)?;
    // Only the embedded, signed Sparkle 2 framework staged by bundle.sh.
    unsafe {
        if !framework.load() { return None; }
        let class = AnyClass::get(c"SPUStandardUpdaterController")?;
        let obj: Allocated<AnyObject> = msg_send![class, alloc];
        let nil = std::ptr::null::<AnyObject>();
        let controller: Retained<AnyObject> = msg_send![obj, initWithStartingUpdater: false, updaterDelegate: nil, userDriverDelegate: nil];
        let updater: Retained<AnyObject> = msg_send![&*controller, updater];
        let started: bool = msg_send![&*updater, startUpdater: std::ptr::null_mut::<*mut AnyObject>()];
        started.then_some(controller)
    }
}

pub(super) fn check(item: &NSMenuItem) {
    if !sparkle() { return; }
    CONTROLLER.with(|slot| {
        if let Some(controller) = slot.get_or_init(controller) {
            unsafe { let _: () = msg_send![&**controller, checkForUpdates: item]; }
        } else {
            item.setTitle(&ns("Updater unavailable — reinstall the signed app"));
            item.setEnabled(false);
        }
    });
}
