//! A single key window owns both the image and the bridge lease. Nothing in
//! UiUpdate, the agent transcript, a pasteboard or a restoration file carries it.
mod wire;
use super::util::{ns, rect, text_label};
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::{
    define_class, msg_send, rc::Retained, runtime::ProtocolObject, sel, AllocAnyThread,
    MainThreadOnly,
};
use objc2_app_kit::*;
use objc2_foundation::{
    MainThreadMarker, NSData, NSDistributedNotificationCenter, NSNotification,
    NSNotificationCenter, NSObject, NSObjectProtocol, NSURL,
};
use std::{
    cell::{Cell, OnceCell, RefCell},
    path::PathBuf,
    sync::OnceLock,
    time::{Duration, Instant},
};
use wire::{Event, Lease, Request};

static SOCKET: OnceLock<PathBuf> = OnceLock::new();
static CAPTURE: OnceLock<fn(bool)> = OnceLock::new();
pub fn configure_pairing(path: PathBuf, capture: fn(bool)) {
    if !cfg!(feature = "public") {
        let _ = CAPTURE.set(capture);
        let _ = SOCKET.set(path);
    }
}
thread_local! { static PANEL:OnceCell<Panel>=const {OnceCell::new()}; }

pub fn request_phone_pairing() {
    if cfg!(feature = "public") {
        return;
    }
    DispatchQueue::main().exec_async(|| {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        PANEL.with(|slot| slot.get_or_init(|| Panel::new(mtm)).show(mtm));
    });
}
fn current(f: impl FnOnce(&Panel)) {
    PANEL.with(|slot| {
        if let Some(panel) = slot.get() {
            f(panel)
        }
    });
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "HeimdallPhonePairing"]
    struct Delegate;
    unsafe impl NSObjectProtocol for Delegate {}
    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowDidResignKey:))]
        fn resign(&self,_note:&NSNotification){current(Panel::dismiss);}
        #[unsafe(method(windowWillClose:))]
        fn close(&self,_note:&NSNotification){current(Panel::clear);}
        #[unsafe(method(windowDidChangeOcclusionState:))]
        fn visibility(&self,_note:&NSNotification){
            current(|p|if p.started.get() && !p.front(){p.dismiss()});
        }
    }
    impl Delegate {
        #[unsafe(method(pairingInactive:))]
        fn inactive(&self,_note:&NSNotification){current(Panel::dismiss);}
        #[unsafe(method(pairingClick:))]
        fn clicked(&self,sender:&NSButton){current(|p|p.click(sender.tag()));}
    }
);

struct Panel {
    _delegate: Retained<Delegate>,
    window: Retained<NSWindow>,
    label: Retained<NSTextField>,
    image: Retained<NSImageView>,
    devices: Retained<NSPopUpButton>,
    names: RefCell<Vec<String>>,
    primary: Retained<NSButton>,
    secondary: Retained<NSButton>,
    lease: RefCell<Option<Lease>>,
    generation: Cell<u64>,
    started: Cell<bool>,
    waiting: Cell<Option<Instant>>,
}
impl Panel {
    fn new(mtm: MainThreadMarker) -> Self {
        let this = Delegate::alloc(mtm).set_ivars(());
        let target: Retained<Delegate> = unsafe { msg_send![super(this), init] };
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect(0., 0., 360., 388.),
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&ns("Pair iPhone"));
        window.setRestorable(false);
        window.setExcludedFromWindowsMenu(true);
        window.setSharingType(NSWindowSharingType::None);
        window.setAppearance(
            NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }).as_deref(),
        );
        window.setDelegate(Some(ProtocolObject::from_ref(&*target)));
        let view = window.contentView().unwrap();
        let label = text_label(
            "",
            &NSFont::systemFontOfSize(16.),
            &NSColor::labelColor(),
            mtm,
        );
        label.setAlignment(NSTextAlignment::Center);
        label.setFrame(rect(10., 341., 340., 24.));
        view.addSubview(&label);
        let image = NSImageView::initWithFrame(NSImageView::alloc(mtm), rect(44., 56., 272., 272.));
        image.setEditable(false);
        image.setAllowsCutCopyPaste(false);
        image.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        view.addSubview(&image);
        let devices = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(mtm),
            rect(32., 220., 296., 32.),
            false,
        );
        view.addSubview(&devices);
        let button = |title: &str, tag: isize, y: f64| {
            let b = unsafe {
                NSButton::buttonWithTitle_target_action(
                    &ns(title),
                    Some(&target),
                    Some(sel!(pairingClick:)),
                    mtm,
                )
            };
            b.setTag(tag);
            b.setFrame(rect(68., y, 224., 34.));
            view.addSubview(&b);
            b
        };
        let primary = button("", 1, 165.);
        let secondary = button("", 2, 123.);
        if store().is_some() {
            button("View on the App Store", 3, 10.);
        }
        unsafe {
            let action = sel!(pairingInactive:);
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                &target,
                action,
                Some(NSApplicationWillResignActiveNotification),
                None,
            );
            let center = NSWorkspace::sharedWorkspace().notificationCenter();
            for name in [
                NSWorkspaceWillSleepNotification,
                NSWorkspaceScreensDidSleepNotification,
                NSWorkspaceSessionDidResignActiveNotification,
            ] {
                center.addObserver_selector_name_object(&target, action, Some(name), None);
            }
            NSDistributedNotificationCenter::defaultCenter().addObserver_selector_name_object(
                &target,
                action,
                Some(&ns("com.apple.screenIsLocked")),
                None,
            );
        }
        Self {
            _delegate: target,
            window,
            label,
            image,
            devices,
            names: RefCell::default(),
            primary,
            secondary,
            lease: RefCell::default(),
            generation: Cell::new(0),
            started: Cell::new(false),
            waiting: Cell::new(None),
        }
    }
    fn front(&self) -> bool {
        self.window.isKeyWindow()
            && self.window.isVisible()
            && self
                .window
                .occlusionState()
                .contains(NSWindowOcclusionState::Visible)
            && NSApplication::sharedApplication(self.window.mtm()).isActive()
    }
    fn erase(&self) {
        if self.image.image().is_some() {
            self.image.setImage(None);
            self.image.displayIfNeeded();
            if let Some(capture) = CAPTURE.get() {
                capture(false);
            }
        }
    }
    fn clear(&self) {
        self.lease.take();
        self.generation.set(self.generation.get().wrapping_add(1));
        self.waiting.set(None);
        self.started.set(false);
        self.erase();
        self.devices.removeAllItems();
        self.names.borrow_mut().clear();
    }
    fn dismiss(&self) {
        if !self.started.get() && self.waiting.get().is_none() {
            return;
        }
        self.clear();
        self.window.orderOut(None);
    }
    fn show(&self, mtm: MainThreadMarker) {
        if self.front() && self.started.get() {
            return;
        }
        self.clear();
        self.message("Connecting…", None);
        self.waiting
            .set(Some(Instant::now() + Duration::from_secs(2)));
        self.window.center();
        #[allow(deprecated)]
        NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
        self.window.makeKeyAndOrderFront(None);
        self.schedule();
    }
    fn message(&self, text: &str, button: Option<(&str, isize)>) {
        self.erase();
        self.label.setStringValue(&ns(text));
        self.devices.setHidden(true);
        self.secondary.setHidden(true);
        self.primary.setHidden(button.is_none());
        if let Some((title, tag)) = button {
            self.primary.setTitle(&ns(title));
            self.primary.setTag(tag);
        }
    }
    fn click(&self, tag: isize) {
        if !self.front() || !self.started.get() {
            self.dismiss();
            return;
        }
        if tag == 3 {
            self.dismiss();
            if let Some(url) = store() {
                NSWorkspace::sharedWorkspace().openURL(&url);
            }
            return;
        }
        if self.lease.borrow().is_some() {
            return;
        }
        match tag {
            1 | 2 => {
                let Some(device) = self
                    .names
                    .borrow()
                    .get(self.devices.indexOfSelectedItem() as usize)
                    .cloned()
                else {
                    return;
                };
                // Freeze the exact target through confirmation. A changed bridge
                // roster must fail at the bridge, never fall back to another phone.
                self.devices.setEnabled(false);
                self.label.setStringValue(&ns(if tag == 1 {
                    "Replace this iPhone?"
                } else {
                    "Revoke this iPhone’s access?"
                }));
                self.primary.setTitle(&ns(if tag == 1 {
                    "Replace iPhone"
                } else {
                    "Revoke Access"
                }));
                self.primary.setTag(tag + 10);
                self.secondary.setTitle(&ns("Cancel"));
                self.secondary.setTag(4);
                self.names.replace(vec![device]);
            }
            11 | 12 => {
                let Some(device) = self.names.borrow().first().cloned() else {
                    return;
                };
                self.start(if tag == 11 {
                    Request::Replace(device)
                } else {
                    Request::Revoke(device)
                });
            }
            4 => self.start(Request::Status),
            5 => self.dismiss(),
            _ => {}
        }
    }
    fn start(&self, request: Request) {
        if !self.front() {
            self.dismiss();
            return;
        }
        self.message("Connecting…", None);
        let lease = SOCKET.get().and_then(|path| Lease::start(path, request));
        self.lease.replace(lease);
        if self.lease.borrow().is_some() {
            self.schedule();
        } else {
            self.failed();
        }
    }
    fn failed(&self) {
        self.lease.take();
        self.message("Pairing unavailable", Some(("Try Again", 4)));
    }
    fn schedule(&self) {
        let generation = self.generation.get();
        let Ok(when) = DispatchTime::try_from(Duration::from_millis(50)) else {
            self.dismiss();
            return;
        };
        let _ = DispatchQueue::main().after(when, move || {
            current(|p| {
                if generation == p.generation.get() {
                    p.tick()
                }
            })
        });
    }
    fn tick(&self) {
        let now = Instant::now();
        if let Some(end) = self.waiting.get() {
            if now >= end {
                self.dismiss();
                return;
            }
            if !self.front() {
                self.schedule();
                return;
            }
            self.waiting.set(None);
            self.started.set(true);
            self.start(Request::Status);
            return;
        }
        if !self.front() {
            self.dismiss();
            return;
        }
        let result = self
            .lease
            .borrow_mut()
            .as_mut()
            .ok_or(())
            .and_then(|lease| lease.poll(now));
        match result {
            Ok(None) => self.schedule(),
            Ok(Some(Event::Code(uri))) => {
                let Some(image) = qr(&uri) else {
                    self.failed();
                    return;
                };
                self.label.setStringValue(&ns("Scan with your iPhone"));
                let Some(capture) = CAPTURE.get() else {
                    self.failed();
                    return;
                };
                capture(true);
                self.image.setImage(Some(&image));
                self.schedule();
            }
            Ok(Some(event)) => {
                self.lease.take();
                match event {
                    Event::Devices(list) if list.is_empty() => self.start(Request::Open),
                    Event::Devices(list) => {
                        self.message("Paired iPhone", Some(("Replace…", 1)));
                        self.devices.removeAllItems();
                        for name in &list {
                            self.devices.addItemWithTitle(&ns(name));
                        }
                        self.names.replace(list);
                        self.devices.setEnabled(true);
                        self.devices.setHidden(false);
                        self.secondary.setTitle(&ns("Revoke Access…"));
                        self.secondary.setTag(2);
                        self.secondary.setHidden(false);
                    }
                    Event::Paired => self.message("iPhone paired", Some(("Done", 5))),
                    Event::Revoked => self.message("Access revoked", Some(("Pair iPhone", 4))),
                    Event::Code(_) => unreachable!(),
                }
            }
            Err(()) => self.failed(),
        }
    }
}

fn store() -> Option<Retained<NSURL>> {
    NSURL::URLWithString(&ns(&wire::store_url(option_env!(
        "HEIMDALL_PHONE_APP_STORE_ID"
    ))?))
}
fn qr(uri: &str) -> Option<Retained<NSImage>> {
    let bytes = qr_png(uri)?;
    NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(&bytes))
}
fn qr_png(uri: &str) -> Option<Vec<u8>> {
    let code = qrcode::QrCode::new(uri.as_bytes()).ok()?;
    let side = code.width() + 8;
    let scale = 544 / side;
    let width = side * scale;
    let mut pixels = vec![255u8; width * width];
    for (i, color) in code.to_colors().into_iter().enumerate() {
        if color == qrcode::Color::Dark {
            let x = (i % code.width() + 4) * scale;
            let y = (i / code.width() + 4) * scale;
            for row in y..y + scale {
                pixels[row * width + x..row * width + x + scale].fill(0);
            }
        }
    }
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, width as u32, width as u32);
        encoder.set_color(png::ColorType::Grayscale);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .ok()?
            .write_image_data(&pixels)
            .ok()?;
    }
    Some(bytes)
}

#[test]
fn qr_has_four_white_modules_around_the_symbol() {
    let uri = "heimdall://pair?host=fixture&port=1&code=fake&k=fake";
    let bytes = qr_png(uri).unwrap();
    let mut reader = png::Decoder::new(std::io::Cursor::new(bytes))
        .read_info()
        .unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut pixels).unwrap();
    let size = info.width as usize;
    let code = qrcode::QrCode::new(uri).unwrap();
    let scale = size / (code.width() + 8);
    assert_eq!(size, info.height as usize);
    assert!(scale >= 4);
    for (i, pixel) in pixels.iter().enumerate() {
        let x = i % size / scale;
        let y = i / size / scale;
        let dark = (4..code.width() + 4).contains(&x)
            && (4..code.width() + 4).contains(&y)
            && code[(x - 4, y - 4)] == qrcode::Color::Dark;
        assert_eq!(*pixel, if dark { 0 } else { 255 });
    }
}
