//! Hand motions on this Mac: smooth pixel scroll events at the pointer's place, the Space keys, and Accessibility's
//! element under his gaze, pressed with AXPress. Built only for the app's hands (`hand-bar`); tests use fakes. Nothing
//! here moves the pointer or posts a click.
use super::{arrow_key, best, pressable, probe_points, scroll_pixels, search, Go, Motions, Pressed, Probe, Target, Toward, Trouble, AX_TIMEOUT, CLIMB, SEARCH_BUDGET, SPACE_FLAGS, STOP_ROLES};
use std::time::Instant;
use objc2_foundation::NSString;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

type CF = *const c_void;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Point {
    x: f64,
    y: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Size {
    w: f64,
    h: f64,
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXUIElementCreateSystemWide() -> CF;
    fn AXUIElementCopyElementAtPosition(application: CF, x: f32, y: f32, element: *mut CF) -> i32;
    fn AXUIElementCopyAttributeValue(element: CF, attribute: CF, value: *mut CF) -> i32;
    fn AXUIElementCopyActionNames(element: CF, names: *mut CF) -> i32;
    fn AXUIElementPerformAction(element: CF, action: CF) -> i32;
    fn AXUIElementGetPid(element: CF, pid: *mut i32) -> i32;
    fn AXUIElementSetMessagingTimeout(element: CF, seconds: f32) -> i32;
    fn AXValueGetValue(value: CF, kind: u32, out: *mut c_void) -> bool;
    fn CGEventCreateScrollWheelEvent2(source: CF, units: u32, count: u32, wheel1: i32, wheel2: i32, wheel3: i32) -> CF;
    fn CGEventCreateKeyboardEvent(source: CF, key: u16, down: bool) -> CF;
    fn CGEventSetFlags(event: CF, flags: u64);
    fn CGEventSetIntegerValueField(event: CF, field: u32, value: i64);
    fn CGEventPost(tap: u32, event: CF);
}
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: CF);
    fn CFEqual(a: CF, b: CF) -> bool;
    fn CFGetTypeID(cf: CF) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFArrayGetCount(array: CF) -> isize;
    fn CFArrayGetValueAtIndex(array: CF, index: isize) -> CF;
}

const HID_TAP: u32 = 0;
const PIXELS: u32 = 0;
/// kCGScrollWheelEventIsContinuous: a trackpad's smooth scroll, not a wheel's notches.
const CONTINUOUS: u32 = 88;
const AX_POINT: u32 = 1;
const AX_SIZE: u32 = 2;

/// A Core Foundation object this code owns: released once.
struct Owned(CF);
impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: created or copied by a Create/Copy call, released exactly once here.
            unsafe { CFRelease(self.0) }
        }
    }
}
// SAFETY: AXUIElement and CGEvent references are immutable handles; Accessibility may be asked from any thread.
unsafe impl Send for Owned {}

fn key(name: &str) -> objc2::rc::Retained<NSString> {
    NSString::from_str(name)
}
fn as_cf(s: &NSString) -> CF {
    (s as *const NSString).cast()
}

fn copy(element: CF, attribute: &str) -> Option<Owned> {
    let name = key(attribute);
    let mut value: CF = std::ptr::null();
    // SAFETY: a valid element and a CFString (toll-free NSString); the value is ours to release.
    (unsafe { AXUIElementCopyAttributeValue(element, as_cf(&name), &mut value) } == 0 && !value.is_null()).then(|| Owned(value))
}

/// `Err` when the app did not answer in time; `Ok(None)` when it has no such attribute.
fn copy_status(element: CF, attribute: &str) -> Result<Option<Owned>, ()> {
    let name = key(attribute);
    let mut value: CF = std::ptr::null();
    // SAFETY: as `copy`.
    match unsafe { AXUIElementCopyAttributeValue(element, as_cf(&name), &mut value) } {
        AX_CANNOT_COMPLETE => Err(()),
        0 if !value.is_null() => Ok(Some(Owned(value))),
        _ => Ok(None),
    }
}

fn read_text(element: CF, attribute: &str) -> Result<Option<String>, ()> {
    Ok(copy_status(element, attribute)?.and_then(|value| {
        // SAFETY: checked to be a CFString before it is read as one.
        unsafe { (CFGetTypeID(value.0) == CFStringGetTypeID()).then(|| (*(value.0 as *const NSString)).to_string()) }
    }))
}

fn text(element: CF, attribute: &str) -> Option<String> {
    let value = copy(element, attribute)?;
    // SAFETY: checked to be a CFString before it is read as one.
    unsafe { (CFGetTypeID(value.0) == CFStringGetTypeID()).then(|| (*(value.0 as *const NSString)).to_string()) }
}

fn frame(element: CF) -> Option<[f64; 4]> {
    let (at, size) = (copy(element, "AXPosition")?, copy(element, "AXSize")?);
    let (mut p, mut s) = (Point::default(), Size::default());
    // SAFETY: AXValues of the CGPoint and CGSize kinds, read into their own types.
    let ok = unsafe { AXValueGetValue(at.0, AX_POINT, (&mut p as *mut Point).cast()) && AXValueGetValue(size.0, AX_SIZE, (&mut s as *mut Size).cast()) };
    ok.then_some([p.x, p.y, s.w, s.h])
}

fn actions(element: CF) -> Vec<String> {
    let mut names: CF = std::ptr::null();
    // SAFETY: the array is ours to release; its items are CFStrings it owns.
    unsafe {
        if AXUIElementCopyActionNames(element, &mut names) != 0 || names.is_null() {
            return vec![];
        }
        let names = Owned(names);
        (0..CFArrayGetCount(names.0)).map(|i| (*(CFArrayGetValueAtIndex(names.0, i) as *const NSString)).to_string()).collect()
    }
}

fn pid(element: CF) -> i32 {
    let mut pid = 0;
    // SAFETY: an out-parameter.
    unsafe { AXUIElementGetPid(element, &mut pid) };
    pid
}

fn trusted() -> Result<(), Trouble> {
    // SAFETY: no arguments.
    if unsafe { AXIsProcessTrusted() } {
        Ok(())
    } else {
        Err(Trouble::Accessibility)
    }
}

fn post(event: CF) -> Result<(), Trouble> {
    if event.is_null() {
        return Err(Trouble::Failed);
    }
    let event = Owned(event);
    // SAFETY: a valid event, posted and then released.
    unsafe { CGEventPost(HID_TAP, event.0) };
    Ok(())
}

/// The real motions. Keeps the one element the last search picked, until the next.
#[derive(Default)]
pub struct MacMotions {
    carry: Mutex<f64>,
    picked: Mutex<Option<(u64, Owned)>>,
    ids: AtomicU64,
}

/// kAXErrorCannotComplete: the app did not answer within its messaging timeout.
const AX_CANNOT_COMPLETE: i32 = -25204;

impl MacMotions {
    /// The nearest element with AXPress up from the one at `p` (its parents, at most `CLIMB`), with what is known of
    /// it; `TimedOut` when an app did not answer (the search stops) or the deadline passed.
    fn pressable_at(&self, system: CF, p: [f64; 2], mine: i32, until: Instant) -> Probe<(Owned, [f64; 4], String, String)> {
        let mut hit: CF = std::ptr::null();
        // SAFETY: the system-wide element; the hit is ours to release.
        let status = unsafe { AXUIElementCopyElementAtPosition(system, p[0] as f32, p[1] as f32, &mut hit) };
        if status == AX_CANNOT_COMPLETE {
            return Probe::TimedOut;
        }
        if status != 0 || hit.is_null() {
            return Probe::Nothing;
        }
        let mut element = Owned(hit);
        if pid(element.0) == mine {
            // Heimdall's own windows (the gaze marker, this highlight) are never the target.
            return Probe::Nothing;
        }
        for _ in 0..=CLIMB {
            if Instant::now() >= until {
                return Probe::TimedOut;
            }
            // Each app's element gets the short timeout itself: the system-wide one's covers only the hit test.
            unsafe { AXUIElementSetMessagingTimeout(element.0, AX_TIMEOUT.as_secs_f32()) };
            let role = match read_text(element.0, "AXRole") {
                Err(()) => return Probe::TimedOut,
                Ok(role) => role.unwrap_or_default(),
            };
            if STOP_ROLES.contains(&role.as_str()) {
                return Probe::Nothing;
            }
            let acts = actions(element.0);
            // AXPress only: an element without it is never picked.
            if pressable(&role, &acts) && acts.iter().any(|a| a == "AXPress") {
                let Some(at) = frame(element.0) else { return Probe::Nothing };
                let title = text(element.0, "AXTitle").filter(|t| !t.is_empty()).or_else(|| text(element.0, "AXDescription")).unwrap_or_default();
                return Probe::Found((element, at, role, title));
            }
            match copy_status(element.0, "AXParent") {
                Ok(Some(parent)) => element = parent,
                Ok(None) => return Probe::Nothing,
                Err(()) => return Probe::TimedOut,
            }
        }
        Probe::Nothing
    }
}

impl Motions for MacMotions {
    fn scroll(&self, points: f64, go: &Go) -> Result<(), Trouble> {
        trusted()?;
        let pixels = scroll_pixels(points, &mut self.carry.lock().unwrap_or_else(|e| e.into_inner()));
        if pixels == 0 || !go() {
            return Ok(());
        }
        // SAFETY: a pixel scroll event of one axis; the field set is the continuity flag.
        let event = unsafe { CGEventCreateScrollWheelEvent2(std::ptr::null(), PIXELS, 1, pixels, 0, 0) };
        if !event.is_null() {
            unsafe { CGEventSetIntegerValueField(event, CONTINUOUS, 1) };
        }
        post(event)
    }

    fn space(&self, toward: Toward, go: &Go) -> Result<(), Trouble> {
        trusted()?;
        // Both or neither: a key is never left down.
        let make = |down: bool| {
            // SAFETY: a keyboard event with the arrow keys' own flags and Control.
            let event = unsafe { CGEventCreateKeyboardEvent(std::ptr::null(), arrow_key(toward), down) };
            if !event.is_null() {
                unsafe { CGEventSetFlags(event, SPACE_FLAGS) };
            }
            Owned(event)
        };
        let (down, up) = (make(true), make(false));
        if down.0.is_null() || up.0.is_null() {
            return Err(Trouble::Failed);
        }
        if !go() {
            return Ok(());
        }
        // SAFETY: valid events; `Owned` releases them.
        unsafe {
            CGEventPost(HID_TAP, down.0);
            CGEventPost(HID_TAP, up.0);
        }
        Ok(())
    }

    fn target(&self, at: [f64; 2], radius: f64) -> Result<Option<Target>, Trouble> {
        trusted()?;
        let until = Instant::now() + SEARCH_BUDGET;
        // SAFETY: the system-wide element, released by `Owned`.
        let system = Owned(unsafe { AXUIElementCreateSystemWide() });
        if system.0.is_null() {
            return Err(Trouble::Failed);
        }
        unsafe { AXUIElementSetMessagingTimeout(system.0, AX_TIMEOUT.as_secs_f32()) };
        let mine = std::process::id() as i32;
        let mut found: Vec<(Owned, [f64; 4], String, String)> = vec![];
        for candidate in search(&probe_points(at, radius), SEARCH_BUDGET, |p| self.pressable_at(system.0, p, mine, until)) {
            // SAFETY: two valid elements compared.
            if !found.iter().any(|f| unsafe { CFEqual(f.0 .0, candidate.0 .0) }) {
                found.push(candidate);
            }
        }
        let frames: Vec<[f64; 4]> = found.iter().map(|f| f.1).collect();
        let Some(k) = best(&frames, at, radius) else { return Ok(None) };
        let (element, frame, role, title) = found.swap_remove(k);
        let id = self.ids.fetch_add(1, Ordering::Relaxed) + 1;
        let target = Target { frame, role, title, pid: pid(element.0), pressable: true, id };
        *self.picked.lock().unwrap_or_else(|e| e.into_inner()) = Some((id, element));
        Ok(Some(target))
    }

    fn press(&self, target: &Target, go: &Go) -> Result<Pressed, Trouble> {
        trusted()?;
        let picked = self.picked.lock().unwrap_or_else(|e| e.into_inner());
        let Some((_, element)) = picked.as_ref().filter(|(id, _)| *id == target.id) else { return Err(Trouble::Failed) };
        // Layout may have changed after the probe. Never press a control
        // whose process or bounds no longer match the visible highlight.
        if !go() || pid(element.0)!=target.pid || frame(element.0)!=Some(target.frame) || !go() {
            return Err(Trouble::Failed);
        }
        let action = key("AXPress");
        // SAFETY: a valid element and a CFString.
        if unsafe { AXUIElementPerformAction(element.0, as_cf(&action)) } == 0 { Ok(Pressed::Press) } else { Err(Trouble::Failed) }
    }

    fn unmute_mic(&self, uid: &str) -> bool {
        audio::unmute_input(uid)
    }
}

/// Core Audio, only to pay back a mute the Hand Bar of 22 Nov left (`hand-bar-mute.json`).
mod audio {
    use objc2_foundation::NSString;
    use std::ffi::c_void;

    #[repr(C)]
    struct Address {
        selector: u32,
        scope: u32,
        element: u32,
    }
    const fn code(s: &[u8; 4]) -> u32 {
        u32::from_be_bytes(*s)
    }
    const SYSTEM: u32 = 1;
    const DEVICE_OF_UID: Address = Address { selector: code(b"uidd"), scope: code(b"glob"), element: 0 };
    const INPUT_MUTE: Address = Address { selector: code(b"mute"), scope: code(b"inpt"), element: 0 };

    #[link(name = "CoreAudio", kind = "framework")]
    unsafe extern "C" {
        fn AudioObjectGetPropertyData(object: u32, address: *const Address, qualifier_size: u32, qualifier: *const c_void, size: *mut u32, data: *mut c_void) -> i32;
        fn AudioObjectSetPropertyData(object: u32, address: *const Address, qualifier_size: u32, qualifier: *const c_void, size: u32, data: *const c_void) -> i32;
    }

    pub fn unmute_input(uid: &str) -> bool {
        let uid = NSString::from_str(uid);
        let qualifier: *const NSString = &*uid;
        let (mut device, mut size) = (0u32, 4u32);
        // SAFETY: the qualifier is a pointer to a CFString reference alive across the call; the answer is a u32.
        let found = unsafe {
            AudioObjectGetPropertyData(SYSTEM, &DEVICE_OF_UID, std::mem::size_of::<*const NSString>() as u32, (&qualifier as *const *const NSString).cast(), &mut size, (&mut device as *mut u32).cast())
        };
        if found != 0 || device == 0 {
            return false;
        }
        let off = 0u32;
        // SAFETY: the input mute is a u32.
        unsafe { AudioObjectSetPropertyData(device, &INPUT_MUTE, 0, std::ptr::null(), 4, (&off as *const u32).cast()) == 0 }
    }
}

/// Lab only: Accessibility's search around a point, reading only (nothing is pressed, scrolled or posted).
#[cfg(test)]
mod lab {
    use super::*;

    #[test]
    #[ignore = "lab only: reads this Mac's Accessibility tree under a point"]
    fn the_search_reads_what_is_under_a_point() {
        let at: Vec<f64> = std::env::var("HEIMDALL_TARGET_AT").unwrap_or_else(|_| "400,300".into()).split(',').map(|v| v.parse().unwrap()).collect();
        let mac = MacMotions::default();
        let t = std::time::Instant::now();
        let found = mac.target([at[0], at[1]], 96.);
        println!("{:?} in {:.0} ms", found, t.elapsed().as_secs_f64() * 1000.);
    }
}
