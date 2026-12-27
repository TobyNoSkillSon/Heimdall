//! Every submenu opens to the left of its parent, at every level ("All of the Heimdall menus
//! should open to the left. Not to the right."). AppKit has no setting for the side: a submenu opens right unless
//! the right has no room, and `confinementRectForMenu:onScreen:` is never asked for a submenu
//! (lab/menus-left/README.md). So the menu window class's `setFrame:display:` is wrapped: when AppKit places a
//! submenu on its parent's right, the frame is mirrored to the parent's left with the same overlap, before the
//! window is first ordered in, so it never shows on the right first. Where the left has no room the frame stays
//! where AppKit put it. Only `NSPopupMenuWindow` changes; a macOS without that class or selector keeps the native
//! side.
//!
//! Only a window AppKit presents as a submenu moves: `presentAsSubmenuRelativeToView:animated:
//! fromParentBoundsInWindow:withDelay:` names the row it opens from, just before the frame is set. The record goes
//! when AppKit sets the window up for a menu again (`setupWithImpl:`, every use, before present and frame; menu
//! windows are reused) and when it hides it (`_setVisible:` NO). Only the main status menu is also anchored vertically. Other top-level menus keep native placement. Order of calls measured on 24 Oct, macOS 27
//! (lab/menus-left/probe.swift, `trace`).

use std::cell::RefCell;
use std::ffi::c_char;
use std::sync::OnceLock;

use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, NSObjectProtocol, Sel};
use objc2::{msg_send, sel};
use objc2_app_kit::{NSMenu, NSScreen, NSView, NSWindow, NSWindowNumberListOptions};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect};

const MENU_WINDOW: &std::ffi::CStr = c"NSPopupMenuWindow";

type Animated = unsafe extern "C-unwind" fn(&NSWindow, Sel, NSRect, Bool, Bool);
type SetPoint = unsafe extern "C-unwind" fn(&NSWindow, Sel, NSPoint);
static ANIMATED: OnceLock<Animated> = OnceLock::new();
static SET_ORIGIN: OnceLock<SetPoint> = OnceLock::new();
static SET_TOP_LEFT: OnceLock<SetPoint> = OnceLock::new();
static REPOSITION: OnceLock<SetPoint> = OnceLock::new();

unsafe extern "C-unwind" fn animate_frame(this: &NSWindow, cmd: Sel, frame: NSRect, display: Bool, animate: Bool) {
    if let Some(old) = ANIMATED.get() {
        old(this, cmd, placed_frame(this, frame), display, animate);
    }
}

unsafe extern "C-unwind" fn set_origin(this: &NSWindow, cmd: Sel, point: NSPoint) {
    let current = this.frame();
    let placed = placed_frame(this, NSRect::new(point, current.size));
    if let Some(old) = SET_ORIGIN.get() {
        old(this, cmd, placed.origin);
    }
}

unsafe extern "C-unwind" fn set_top_left(this: &NSWindow, cmd: Sel, point: NSPoint) {
    let current = this.frame();
    let requested = NSRect::new(NSPoint::new(point.x, point.y - current.size.height), current.size);
    let placed = placed_frame(this, requested);
    let top_left = NSPoint::new(placed.origin.x, placed.origin.y + placed.size.height);
    if let Some(old) = SET_TOP_LEFT.get() {
        old(this, cmd, top_left);
    }
}

unsafe extern "C-unwind" fn reposition_with_offset(this: &NSWindow, cmd: Sel, offset: NSPoint) {
    if let Some(old) = REPOSITION.get() {
        old(this, cmd, offset);
    }
    let current = this.frame();
    let placed = placed_frame(this, current);
    if !rect_close(current, placed) {
        if let Some(old_sf) = SET_FRAME.get() {
            old_sf(this, sel!(setFrame:display:), placed, Bool::YES);
        }
    }
}

type SetFrame = unsafe extern "C-unwind" fn(&NSWindow, Sel, NSRect, Bool);
type Present = unsafe extern "C-unwind" fn(&NSWindow, Sel, Option<&NSView>, Bool, NSRect, Bool);
type Setup = unsafe extern "C-unwind" fn(&NSWindow, Sel, *mut objc2::runtime::AnyObject);
type SetVisible = unsafe extern "C-unwind" fn(&NSWindow, Sel, Bool);

static SET_FRAME: OnceLock<SetFrame> = OnceLock::new();
static PRESENT: OnceLock<Present> = OnceLock::new();
static SETUP: OnceLock<Setup> = OnceLock::new();
static SET_VISIBLE: OnceLock<SetVisible> = OnceLock::new();

thread_local! {
    /// Open submenu windows and the window each opens from, as AppKit presented them.
    static PARENTS: RefCell<Vec<(Weak<NSWindow>, Weak<NSWindow>)>> = const { RefCell::new(Vec::new()) };
}

/// Wraps the menu window's frame setter once per process; menus made before or after both follow it.
pub(crate) fn install() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let Some(class) = AnyClass::get(MENU_WINDOW) else { return };
        unsafe {
            // These three or none: a frame is only moved for a submenu recorded since the window's last set-up.
            let sels = [
                sel!(presentAsSubmenuRelativeToView:animated:fromParentBoundsInWindow:withDelay:),
                sel!(setupWithImpl:),
                sel!(setFrame:display:),
            ];
            if sels.iter().any(|s| class.instance_method(*s).is_none()) { return }
            if let Some(old) = replace(class, sels[1], std::mem::transmute::<Setup, Imp>(setup)) {
                SETUP.set(std::mem::transmute::<Imp, Setup>(old)).ok();
            }
            if let Some(old) = replace(class, sel!(_setVisible:), std::mem::transmute::<SetVisible, Imp>(set_visible)) {
                SET_VISIBLE.set(std::mem::transmute::<Imp, SetVisible>(old)).ok();
            }
            if let Some(old) = replace(class, sels[0], std::mem::transmute::<Present, Imp>(present)) {
                PRESENT.set(std::mem::transmute::<Imp, Present>(old)).ok();
            }
            if let Some(old) = replace(class, sel!(setFrame:display:animate:), std::mem::transmute::<Animated, Imp>(animate_frame)) {
                ANIMATED.set(std::mem::transmute::<Imp, Animated>(old)).ok();
            }
            if let Some(old) = replace(class, sel!(setFrameOrigin:), std::mem::transmute::<SetPoint, Imp>(set_origin)) {
                SET_ORIGIN.set(std::mem::transmute::<Imp, SetPoint>(old)).ok();
            }
            if let Some(old) = replace(class, sel!(setFrameTopLeftPoint:), std::mem::transmute::<SetPoint, Imp>(set_top_left)) {
                SET_TOP_LEFT.set(std::mem::transmute::<Imp, SetPoint>(old)).ok();
            }
            if let Some(old) = replace(class, sel!(repositionWithOffset:), std::mem::transmute::<SetPoint, Imp>(reposition_with_offset)) {
                REPOSITION.set(std::mem::transmute::<Imp, SetPoint>(old)).ok();
            }
            if let Some(old) = replace(class, sels[2], std::mem::transmute::<SetFrame, Imp>(set_frame)) {
                SET_FRAME.set(std::mem::transmute::<Imp, SetFrame>(old)).ok();
            }
        }
    });
}

/// Puts `imp` on `class` itself (an override when the method is inherited, so `NSWindow`'s stays as it is) and
/// returns the implementation it stands in for.
pub(crate) unsafe fn replace(class: &AnyClass, sel: Sel, imp: Imp) -> Option<Imp> {
    let method = class.instance_method(sel)?;
    let old = method.implementation();
    let types: *const c_char = objc2::ffi::method_getTypeEncoding(method);
    if objc2::ffi::class_addMethod(class as *const AnyClass as *mut AnyClass, sel, imp, types).as_bool() {
        Some(old)
    } else {
        Some(method.set_implementation(imp))
    }
}

fn is(weak: &Weak<NSWindow>, window: &NSWindow) -> bool {
    weak.load().is_some_and(|w| std::ptr::eq(&*w, window))
}

unsafe extern "C-unwind" fn present(this: &NSWindow, cmd: Sel, view: Option<&NSView>, animated: Bool, bounds: NSRect, delay: Bool) {
    if let Some(parent) = view.and_then(|v| v.window()) {
        PARENTS.with(|p| {
            let mut p = p.borrow_mut();
            p.retain(|(c, w)| !is(c, this) && c.load().is_some() && w.load().is_some());
            p.push((Weak::new(this), Weak::from_retained(&parent)));
        });
    }
    if let Some(old) = PRESENT.get() {
        old(this, cmd, view, animated, bounds, delay);
    }
}

fn forget(window: &NSWindow) {
    PARENTS.with(|p| p.borrow_mut().retain(|(c, _)| !is(c, window)));
    // A resize under way (menu_motion) ends with the menu the window showed.
    super::menu_motion::forget(window);
}

/// Set up for a menu (each use of a reused window): not a submenu until presented as one.
unsafe extern "C-unwind" fn setup(this: &NSWindow, cmd: Sel, implementation: *mut objc2::runtime::AnyObject) {
    forget(this);
    if let Some(old) = SETUP.get() {
        old(this, cmd, implementation);
    }
}

/// Hidden: no longer anyone's submenu.
unsafe extern "C-unwind" fn set_visible(this: &NSWindow, cmd: Sel, visible: Bool) {
    if !visible.as_bool() {
        forget(this);
    } else {
        // Anchor before ordering in (using associatedImpl.menu even before item views attach).
        let current = this.frame();
        let placed = status_frame(this, current);
        if !rect_close(current, placed) { this.setFrame_display(placed, false); }
    }
    if let Some(old) = SET_VISIBLE.get() {
        old(this, cmd, visible);
    }
    // Ordered in (its window number is live now): any popup window while the status menu tracks, root or submenu, goes
    // above the islands (checked at every showing). Hidden: it leaves at once, since AppKit reuses it for unrelated menus.
    if !visible.as_bool() {
        super::status_layer::lower(this);
    } else if TRACKING.get() {
        super::status_layer::lift(this);
        let current = this.frame();
        let placed = status_frame(this, current);
        if !rect_close(current, placed) { this.setFrame_display(placed, true); }
    }
}

// AppKit can synchronously re-enter the frame setter while a section change
// holds State. Keep only weak references to the actual root and button, never a
// popup window number (AppKit reuses the same window for unrelated menus).
thread_local! {
    static TRACKING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static STATUS: RefCell<Option<(Weak<NSMenu>, Weak<NSView>)>> = const { RefCell::new(None) };
}

/// One display's placement geometry in AppKit screen coordinates (y up, points).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayGeometry {
    pub frame: NSRect,
    pub visible: NSRect,
    pub safe_top: f64,
    pub scale: f64,
}

pub(crate) fn display_of(screen: &NSScreen) -> DisplayGeometry {
    DisplayGeometry {
        frame: screen.frame(),
        visible: screen.visibleFrame(),
        safe_top: screen.safeAreaInsets().top.max(0.0),
        scale: screen.backingScaleFactor(),
    }
}

/// The status button's own screen rectangle (preferring the button's bounds converted to screen coordinates over the
/// hosting window's frame, which on newer macOS releases can include extra padding).
pub(crate) fn button_screen_rect(button: &NSView) -> Option<NSRect> {
    let bar = button.window()?;
    let bounds = button.bounds();
    if bounds.size.width > 0.0 && bounds.size.height > 0.0 {
        let in_window = button.convertRect_toView(bounds, None);
        let rect = bar.convertRectToScreen(in_window);
        if rect.size.width > 0.0 && rect.size.height > 0.0 {
            return Some(rect);
        }
    }
    let f = bar.frame();
    (f.size.width > 0.0 && f.size.height > 0.0).then_some(f)
}

fn rect_close(a: NSRect, b: NSRect) -> bool {
    (a.origin.x - b.origin.x).abs() < 1e-3
        && (a.origin.y - b.origin.y).abs() < 1e-3
        && (a.size.width - b.size.width).abs() < 1e-3
        && (a.size.height - b.size.height).abs() < 1e-3
}

fn snap_floor(v: f64, scale: f64) -> f64 {
    if scale.is_finite() && scale >= 1.0 {
        (v * scale).floor() / scale
    } else {
        v
    }
}

fn snap_round(v: f64, scale: f64) -> f64 {
    if scale.is_finite() && scale >= 1.0 {
        (v * scale).round() / scale
    } else {
        v
    }
}

pub(super) fn bind_status(menu: &NSMenu, button: &NSView) {
    STATUS.with(|slot| slot.replace(Some((Weak::new(menu), Weak::new(button)))));
}

pub(super) fn tracking(menu: &NSMenu, open: bool) {
    if !STATUS.with(|slot| slot.borrow().as_ref().and_then(|b| b.0.load())
        .is_some_and(|root| std::ptr::eq(&*root, menu))) { return }
    TRACKING.set(open);
    if !open {
        super::status_layer::lower_all();
        return;
    }
    // A new opening, before its windows are ordered in: nothing lifted earlier carries over, and the space is made or
    // shown again for it (a display change or wake may have dropped the one from last time).
    super::status_layer::opened();
    // On the first open the status item can finish layout after the popup.
    // Re-read both objects on the next main turn, never move a cached window.
    dispatch2::DispatchQueue::main().exec_async(|| {
        if !TRACKING.get() { return }
        let menu = STATUS.with(|slot| slot.borrow().as_ref()?.0.load());
        let Some(menu) = menu else { return };
        let window = menu.itemArray().iter().find_map(|i| i.view()?.window());
        if let Some(w) = window.filter(|w| w.isVisible()) {
            // A window shown before `_setVisible:` was wrapped (or by another path) is lifted here; one already lifted
            // is only checked, never added again.
            super::status_layer::lift(&w);
            let frame = w.frame();
            let target = status_frame(&w, frame);
            if !rect_close(target, frame) { w.setFrame_display(target, true); }
        }
    });
}

fn is_status_menu_window(this: &NSWindow, menu: &NSMenu) -> bool {
    if parent_of(this).is_some() {
        return false;
    }
    if NSObjectProtocol::respondsToSelector(this, sel!(associatedImpl)) {
        let imp: Option<Retained<AnyObject>> = unsafe { msg_send![this, associatedImpl] };
        if let Some(imp) = imp {
            let has_menu: bool = unsafe { msg_send![&*imp, respondsToSelector: sel!(menu)] };
            if has_menu {
                let attached: Option<Retained<NSMenu>> = unsafe { msg_send![&*imp, menu] };
                if let Some(attached) = attached {
                    return std::ptr::eq(&*attached, menu);
                }
            }
        }
    }
    menu.itemArray().iter().filter_map(|i| i.view()).any(|v|
        v.window().is_some_and(|w| std::ptr::eq(&*w, this)))
}

pub(super) fn is_status_window(this: &NSWindow) -> bool {
    if !TRACKING.get() { return false }
    let menu = STATUS.with(|slot| slot.borrow().as_ref().and_then(|(m, _)| m.load()));
    menu.is_some_and(|m| is_status_menu_window(this, &m))
}

pub(super) fn status_frame(this: &NSWindow, frame: NSRect) -> NSRect {
    if !TRACKING.get() { return frame }
    let binding = STATUS.with(|slot| {
        let guard = slot.borrow();
        let (menu, button) = guard.as_ref()?;
        Some((menu.load()?, button.load()?))
    });
    let Some((menu, button)) = binding else { return frame };
    if !is_status_menu_window(this, &menu) { return frame }
    let anchor = button_screen_rect(&button);
    let bar_screen = button.window().and_then(|w| w.screen()).map(|s| display_of(&s));
    let win_screen = this.screen().map(|s| display_of(&s));
    let screens: Vec<DisplayGeometry> = MainThreadMarker::new()
        .map(|mtm| NSScreen::screens(mtm).iter().map(|s| display_of(&s)).collect())
        .unwrap_or_default();
    place_status_for_screens(frame, anchor, &screens, bar_screen, win_screen)
}

/// Whether `anchor` lies horizontally inside `display` and vertically inside its top menu-bar strip.
pub(crate) fn anchor_in_display_bar(anchor: NSRect, display: DisplayGeometry) -> bool {
    if anchor.size.width <= 0.0 || anchor.size.height <= 0.0
        || display.frame.size.width <= 0.0 || display.frame.size.height <= 0.0
    {
        return false;
    }
    let left = display.frame.origin.x;
    let right = left + display.frame.size.width;
    let bottom = display.frame.origin.y;
    let top = bottom + display.frame.size.height;
    let visible_top = display.visible.origin.y + display.visible.size.height;
    let cx = anchor.origin.x + anchor.size.width * 0.5;
    let cy = anchor.origin.y + anchor.size.height * 0.5;
    let anchor_top = anchor.origin.y + anchor.size.height;
    let bar_band = (top - visible_top).max(display.safe_top).max(anchor.size.height).max(48.0) + 24.0;
    cx >= left - 0.5
        && cx <= right + 0.5
        && cy >= bottom
        && cy <= top + 1.0
        && anchor_top <= top + 2.0
        && top - anchor.origin.y <= bar_band
}

/// The vertical top edge (AppKit screen coordinates, y up) directly below the display's menu bar and notch/safe area.
pub(crate) fn status_ceiling(display: DisplayGeometry, anchor: Option<NSRect>) -> f64 {
    let screen_top = display.frame.origin.y + display.frame.size.height;
    let visible_top = display.visible.origin.y + display.visible.size.height;
    let safe_top = screen_top - display.safe_top.max(0.0);
    let base = visible_top.min(safe_top);
    let raw = if screen_top - visible_top > 1.0 {
        // Permanently visible menu bar: `visibleFrame` already excludes the bar, so an oversized hosting window
        // extending below it never pushes the menu down into a gap.
        base
    } else if let Some(bar) = anchor {
        // Auto-hidden menu bar: hang flush under the revealed status button without overlapping any top safe area.
        bar.origin.y.min(base)
    } else {
        base
    };
    snap_floor(raw, display.scale)
}

fn contains_point(rect: NSRect, p: NSPoint) -> bool {
    p.x >= rect.origin.x
        && p.x < rect.origin.x + rect.size.width
        && p.y >= rect.origin.y
        && p.y < rect.origin.y + rect.size.height
}

fn intersection_area(a: NSRect, b: NSRect) -> f64 {
    let w = ((a.origin.x + a.size.width).min(b.origin.x + b.size.width) - a.origin.x.max(b.origin.x)).max(0.0);
    let h = ((a.origin.y + a.size.height).min(b.origin.y + b.size.height) - a.origin.y.max(b.origin.y)).max(0.0);
    w * h
}

/// Picks the display that owns the status menu now, preferring the display containing the live status button (even if
/// `bar.screen()` still reports a previous display after a screen change) and falling back to the window's display
/// when the button rect is unavailable or unplaced.
pub(crate) fn select_display(
    frame: NSRect,
    anchor: Option<NSRect>,
    screens: &[DisplayGeometry],
    bar_screen: Option<DisplayGeometry>,
    window_screen: Option<DisplayGeometry>,
) -> Option<(DisplayGeometry, Option<NSRect>)> {
    if let Some(a) = anchor {
        if let Some(&s) = screens.iter().find(|s| anchor_in_display_bar(a, **s)) {
            return Some((s, Some(a)));
        }
        if let Some(s) = bar_screen.filter(|s| anchor_in_display_bar(a, *s)) {
            return Some((s, Some(a)));
        }
    }
    let center = NSPoint::new(frame.origin.x + frame.size.width * 0.5, frame.origin.y + frame.size.height * 0.5);
    if let Some(s) = window_screen {
        if contains_point(s.frame, center) || screens.is_empty() {
            return Some((s, None));
        }
    }
    if let Some(&s) = screens.iter().find(|s| contains_point(s.frame, center)) {
        return Some((s, None));
    }
    if let Some(&s) = screens
        .iter()
        .filter(|s| intersection_area(s.frame, frame) > 0.0)
        .max_by(|a, b| intersection_area(a.frame, frame).total_cmp(&intersection_area(b.frame, frame)))
    {
        return Some((s, None));
    }
    window_screen.or(bar_screen).or_else(|| screens.first().copied()).map(|s| (s, None))
}

pub(crate) fn place_status_for_screens(
    frame: NSRect,
    anchor: Option<NSRect>,
    screens: &[DisplayGeometry],
    bar_screen: Option<DisplayGeometry>,
    window_screen: Option<DisplayGeometry>,
) -> NSRect {
    let Some((display, valid_anchor)) = select_display(frame, anchor, screens, bar_screen, window_screen) else {
        return frame;
    };
    place_status_in(frame, display, valid_anchor)
}

pub(crate) fn place_status_in(mut frame: NSRect, display: DisplayGeometry, anchor: Option<NSRect>) -> NSRect {
    if frame.size.width <= 0.0 || frame.size.height <= 0.0
        || display.visible.size.width <= 0.0 || display.visible.size.height <= 0.0
        || display.frame.size.width <= 0.0 || display.frame.size.height <= 0.0
    {
        return frame;
    }
    let ceiling = status_ceiling(display, anchor);
    let visible_bottom = display.visible.origin.y;
    let screen_bottom = display.frame.origin.y;
    let visible_room = ceiling - visible_bottom;
    let screen_room = ceiling - screen_bottom;
    if visible_room <= 0.0 || screen_room <= 0.0 {
        return frame;
    }
    // Never shrink `frame.size.height`: let AppKit build its native scrolling viewport when the menu is taller than
    // the available room. If AppKit already placed a tall menu over the Dock band (and it fits on screen below the
    // bar), lift its top flush to the bar without resizing it.
    let fits_visible = frame.size.height <= visible_room + 1e-6;
    let fits_over_dock = !fits_visible && frame.size.height <= screen_room + 1e-6 && frame.origin.y < visible_bottom;
    if !fits_visible && !fits_over_dock {
        return frame;
    }
    // Preserve AppKit's horizontal alignment when it stays inside the visible display and covers the button; otherwise
    // retarget onto the live button (changed display, first layout, or left/right Dock).
    let left = display.visible.origin.x;
    let right = left + display.visible.size.width;
    if frame.size.width <= display.visible.size.width {
        if let Some(bar) = anchor {
            let center = bar.origin.x + bar.size.width * 0.5;
            let outside_display = frame.origin.x < left || frame.origin.x + frame.size.width > right;
            let misses_button = center < frame.origin.x || center > frame.origin.x + frame.size.width;
            if outside_display || misses_button {
                let target_x = bar.origin.x.clamp(left, right - frame.size.width);
                frame.origin.x = snap_round(target_x, display.scale).clamp(left, right - frame.size.width);
            }
        } else if frame.origin.x < left || frame.origin.x + frame.size.width > right {
            let target_x = frame.origin.x.clamp(left, right - frame.size.width);
            frame.origin.x = snap_round(target_x, display.scale).clamp(left, right - frame.size.width);
        }
    }
    let min_y = if fits_visible { visible_bottom } else { screen_bottom };
    let y = snap_floor(ceiling - frame.size.height, display.scale);
    frame.origin.y = y.max(min_y);
    frame
}

#[cfg(test)]
fn place_status(frame: NSRect, visible: NSRect, bar: NSRect) -> NSRect {
    let bar_top = bar.origin.y + bar.size.height;
    let display = DisplayGeometry {
        frame: NSRect::new(
            visible.origin,
            objc2_foundation::NSSize::new(visible.size.width, (bar_top - visible.origin.y).max(visible.size.height)),
        ),
        visible,
        safe_top: 0.0,
        scale: 1.0,
    };
    if !anchor_in_display_bar(bar, display) {
        return frame;
    }
    place_status_in(frame, display, Some(bar))
}

fn placed_frame(this: &NSWindow, frame: NSRect) -> NSRect {
    parent_of(this)
        .and_then(|(parent, others)| {
            let screen = parent.screen().map(|s| s.visibleFrame())?;
            leftward(parent.frame(), frame, screen, &others)
        })
        .unwrap_or_else(|| status_frame(this, frame))
}

unsafe extern "C-unwind" fn set_frame(this: &NSWindow, cmd: Sel, frame: NSRect, display: Bool) {
    let frame = placed_frame(this, frame);
    if let Some(old) = SET_FRAME.get() {
        old(this, cmd, frame, display);
    }
}

/// `frame` mirrored to `parent`'s left when AppKit put it on the right, keeping AppKit's overlap and height, held
/// inside `screen` (the parent's display) vertically; `None` when it is already on the left (AppKit's own flip, a
/// placeholder frame), the left has no room in `screen`, or it would cover one of the parent's ancestors (`others`:
/// after a fallback to the right near the left edge, deeper levels keep going right).
pub(crate) fn leftward(parent: NSRect, frame: NSRect, screen: NSRect, others: &[NSRect]) -> Option<NSRect> {
    let mid = |r: NSRect| r.origin.x + r.size.width / 2.0;
    if frame.size.width <= 0.0 || mid(frame) < mid(parent) {
        return None;
    }
    let overlap = parent.origin.x + parent.size.width - frame.origin.x;
    let x = parent.origin.x + overlap - frame.size.width;
    // AppKit fitted the height to the display it chose on the right; on the parent's display, keep it inside.
    let top = screen.origin.y + screen.size.height;
    let y = if frame.size.height <= screen.size.height {
        frame.origin.y.min(top - frame.size.height).max(screen.origin.y)
    } else {
        frame.origin.y
    };
    let left = NSRect::new(NSPoint::new(x, y), frame.size);
    (x >= screen.origin.x && !others.iter().any(|o| covers(&left, o))).then_some(left)
}

/// `a` and `b` overlap by more than a submenu's usual 5 pt overlap.
pub(crate) fn covers(a: &NSRect, b: &NSRect) -> bool {
    let w = (a.origin.x + a.size.width).min(b.origin.x + b.size.width) - a.origin.x.max(b.origin.x);
    let h = (a.origin.y + a.size.height).min(b.origin.y + b.size.height) - a.origin.y.max(b.origin.y);
    w > 8.0 && h > 0.0
}

/// For a window AppKit presented as a submenu: the open window it opens from, and the frames of that window's own
/// ancestors (its parent's parent and up to the top-level menu). A sibling submenu still fading out is not among
/// them, so it never blocks the mirror. `None` for every other window, top-level menus included.
fn parent_of(window: &NSWindow) -> Option<(Retained<NSWindow>, Vec<NSRect>)> {
    let recorded = |w: &NSWindow| PARENTS.with(|p| p.borrow().iter().find(|(c, _)| is(c, w)).and_then(|(_, p)| p.load()));
    let parent = recorded(window).filter(|p| p.isVisible())?;
    let mut ancestors = vec![];
    let mut at = parent.clone();
    // Menus nest a handful deep; the bound only guards a cycle.
    for _ in 0..16 {
        let Some(up) = recorded(&at).filter(|w| w.isVisible()) else { break };
        ancestors.push(up.frame());
        at = up;
    }
    Some((parent, ancestors))
}

/// Submenu windows on record (the check's: none once every menu has closed).
pub(crate) fn recorded() -> usize {
    PARENTS.with(|p| p.borrow().iter().filter(|(c, _)| c.load().is_some()).count())
}

/// Live check (`heimdall-ui-demo --submenus-left <dir>`): the real menu, built on the demo's state, pops up on the
/// main display for about a second per scenario while submenus open through NSMenu's own implementation object
/// (`_menuImpl`'s `highlightItemAtIndex:` and `openSubmenuFromHighlightedItem`, test-only private calls). No mouse or
/// key events are posted and the cursor never moves. Each open menu window's frame is read back, and the frame each
/// submenu had when it was ordered in; `<scenario>.png` draws the open menus from their own views. Returns the failed
/// checks.
#[cfg(feature = "lab")]
pub(crate) mod check {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{msg_send, sel};
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSMenu, NSScreen};
    use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSRunLoop, NSRunLoopCommonModes, NSTimer};

    use super::*;

    /// Where the menu opens and the submenus to open in turn: a title, or `None` for the first row with a submenu; a
    /// title starting with `^` is a sibling in the menu the previous submenu opened from (the pointer moving down a
    /// menu from one submenu row to the next).
    struct Scenario {
        name: &'static str,
        anchor: fn(NSRect) -> NSPoint,
        path: Vec<Option<&'static str>>,
        /// Every child opens left of its parent (else: the left had no room, so each stays on screen).
        left: bool,
    }

    struct Run {
        menu: Retained<NSMenu>,
        path: Vec<Option<&'static str>>,
        /// Menus open now, the main menu first.
        open: Vec<Retained<NSMenu>>,
        /// Path steps taken.
        step: usize,
        ticks: usize,
        frames: Vec<NSRect>,
        shot: Option<PathBuf>,
    }

    thread_local! {
        static RUN: RefCell<Option<Run>> = const { RefCell::new(None) };
        /// Each submenu window's frame, and its parent's, at the moment it is ordered in: what the first frame shows.
        static ORDERED: RefCell<Vec<(NSRect, NSRect)>> = const { RefCell::new(Vec::new()) };
    }

    type Order = unsafe extern "C-unwind" fn(&NSWindow, Sel, isize, isize);
    static RECORD_ORDER: OnceLock<Order> = OnceLock::new();

    unsafe extern "C-unwind" fn record_order(this: &NSWindow, cmd: Sel, place: isize, relative: isize) {
        if place != 0 {
            if let Some((parent, _)) = parent_of(this) {
                ORDERED.with(|o| o.borrow_mut().push((this.frame(), parent.frame())));
            }
        }
        if let Some(old) = RECORD_ORDER.get() {
            old(this, cmd, place, relative);
        }
    }

    /// Open menu windows, back to front (the main menu first while nothing is lifted). A popup window of the status
    /// menu lifted into its space above the islands (`status_layer`) is in no user Space, so WindowServer's list for
    /// the current Space misses it (day 14 guest: the probe waited forever); every Space is asked, then the app's own
    /// window list adds what WindowServer still leaves out, after the listed ones. Callers that need the root menu's
    /// window find it from the root menu's own views (`menu_live::root_window`), never from the order here.
    pub(crate) fn menu_windows(mtm: MainThreadMarker) -> Vec<Retained<NSWindow>> {
        let Some(class) = AnyClass::get(MENU_WINDOW) else { return vec![] };
        let app = NSApplication::sharedApplication(mtm);
        let open = |w: &NSWindow| w.isVisible() && w.isKindOfClass(class);
        let mut windows: Vec<Retained<NSWindow>> = NSWindow::windowNumbersWithOptions(NSWindowNumberListOptions::AllSpaces, mtm)
            .map(|numbers| numbers.iter().filter_map(|n| app.windowWithWindowNumber(n.integerValue())).filter(|w| open(w)).collect())
            .unwrap_or_default();
        windows.reverse();
        for w in app.windows().iter() {
            if open(&w) && !windows.iter().any(|x| std::ptr::eq(&**x, &*w)) { windows.push(w); }
        }
        windows
    }

    pub(crate) fn run(dir: &Path) -> Vec<String> {
        let mtm = MainThreadMarker::new().expect("the left-opening check runs on the main thread");
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        std::fs::create_dir_all(dir).ok();
        install();
        if let Some(class) = AnyClass::get(MENU_WINDOW) {
            if let Some(old) = unsafe { replace(class, sel!(orderWindow:relativeTo:), std::mem::transmute::<Order, Imp>(record_order)) } {
                RECORD_ORDER.set(unsafe { std::mem::transmute::<Imp, Order>(old) }).ok();
            }
        }
        let state = crate::mac::offscreen::demo_menu(mtm, |_| {});
        print_tree(&state.menu, 0);
        let width = state.menu.size().width;
        let scenarios = [
            Scenario { name: "model-two-levels", anchor: |v| NSPoint::new(v.origin.x + v.size.width * 0.62, v.origin.y + v.size.height * 0.92), path: vec![Some("Model"), None], left: true },
            // Model ▸ open, then Voice ▸ below it: Model's submenu closes as Voice's opens, and Voice's still opens left.
            Scenario { name: "right-edge-model-then-voice", anchor: |v| NSPoint::new(v.origin.x + v.size.width - 316.0, v.origin.y + v.size.height), path: vec![Some("Model"), Some("^Voice")], left: true },
            Scenario { name: "right-edge-voice", anchor: |v| NSPoint::new(v.origin.x + v.size.width - 316.0, v.origin.y + v.size.height), path: vec![Some("Voice")], left: true },
            // Under the menu bar at the right edge, where the status item's menu opens on the notch display.
            Scenario { name: "right-edge-model", anchor: |v| NSPoint::new(v.origin.x + v.size.width - 316.0, v.origin.y + v.size.height), path: vec![Some("Model"), None], left: true },
            Scenario { name: "right-edge-shortcuts", anchor: |v| NSPoint::new(v.origin.x + v.size.width - 316.0, v.origin.y + v.size.height), path: vec![Some("Shortcuts")], left: true },
            Scenario { name: "right-edge-recording", anchor: |v| NSPoint::new(v.origin.x + v.size.width - 316.0, v.origin.y + v.size.height), path: vec![Some("Recording")], left: true },
            Scenario { name: "right-edge-microphone", anchor: |v| NSPoint::new(v.origin.x + v.size.width - 316.0, v.origin.y + v.size.height), path: vec![Some("Microphone")], left: true },
            // No room on the left: the submenu stays where AppKit puts it, on screen.
            Scenario { name: "left-edge-model", anchor: |v| NSPoint::new(v.origin.x + 4.0, v.origin.y + v.size.height), path: vec![Some("Model"), None], left: false },
        ];
        let mut failures = vec![];
        for sc in scenarios {
            let Some(screen) = NSScreen::mainScreen(mtm) else { failures.push("no main screen".into()); break };
            let visible = screen.visibleFrame();
            let shot = sc.left.then(|| dir.join(format!("{}.png", sc.name)));
            // A second try when the menu closed before it was read: a click elsewhere on the screen ends tracking.
            let mut frames = vec![];
            for _ in 0..2 {
                ORDERED.with(|o| o.borrow_mut().clear());
                RUN.with(|r| *r.borrow_mut() = Some(Run { menu: state.menu.clone(), path: sc.path.clone(), open: vec![], step: 0, ticks: 0, frames: vec![], shot: shot.clone() }));
                let timer = unsafe { NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(0.3, &state.controller, sel!(submenusLeftStep:), None, true) };
                unsafe { NSRunLoop::currentRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
                // Blocks in the menu's tracking loop until the last step cancels it.
                state.menu.popUpMenuPositioningItem_atLocation_inView(None, (sc.anchor)(visible), None);
                timer.invalidate();
                frames = RUN.with(|r| r.borrow_mut().take()).map(|r| r.frames).unwrap_or_default();
                if !frames.is_empty() { break }
                eprintln!("{}: the menu closed before it was read; once more", sc.name);
            }
            let fmt = |f: &NSRect| format!("({:.0}, {:.0}, {:.0}×{:.0})", f.origin.x, f.origin.y, f.size.width, f.size.height);
            let levels = sc.path.iter().filter(|p| !p.is_some_and(|t| t.starts_with('^'))).count() + 1;
            let mut ok = frames.len() == levels;
            for pair in frames.windows(2) {
                let (parent, child) = (pair[0], pair[1]);
                let is_left = child.origin.x + child.size.width <= parent.origin.x + 8.0;
                let on_screen = child.origin.x >= visible.origin.x - 0.5 && child.origin.x + child.size.width <= visible.origin.x + visible.size.width + 0.5;
                ok &= on_screen && (!sc.left || is_left);
            }
            // First frames: every submenu was already on its parent's left when it was ordered in (no right-hand flash).
            let ordered = ORDERED.with(|o| o.borrow().clone());
            ok &= ordered.len() >= levels - 1
                && (!sc.left || ordered.iter().all(|(f, p)| f.origin.x + f.size.width <= p.origin.x + 8.0));
            // Closed: no submenu stays on record (a top-level menu reusing its window is never moved).
            let left_over = recorded();
            ok &= left_over == 0;
            // No submenu covers a menu other than its parent.
            for (i, child) in frames.iter().enumerate().skip(2) {
                ok &= !frames[..i - 1].iter().any(|o| covers(child, o));
            }
            let line = format!("{}: {} levels of {levels}, {} ordered in on the left, {left_over} on record after closing, at x {:.0}, main menu {width:.0} wide: {}", sc.name, frames.len(),
                ordered.iter().filter(|(f, p)| f.origin.x + f.size.width <= p.origin.x + 8.0).count(),
                (sc.anchor)(visible).x, frames.iter().map(fmt).collect::<Vec<_>>().join(" → "));
            eprintln!("check {line}: {}", if ok { "ok" } else { "FAILED" });
            if !ok { failures.push(line); }
        }
        failures
    }

    fn windows_now(mtm: MainThreadMarker) -> Vec<Retained<NSWindow>> { menu_windows(mtm) }

    /// Each open menu window drawn from its own views (`cacheDisplayInRect`, as the menu renders do: no screen
    /// capture, so nothing else on the screen), laid out at its screen position on a flat dark ground.
    pub(crate) fn composite(path: &Path, windows: &[Retained<NSWindow>]) -> bool {
        use objc2::AllocAnyThread as _;
        use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSColor, NSCompositingOperation, NSGraphicsContext, NSRectFill};
        use objc2_foundation::{NSDictionary, NSSize, NSString};
        let pad = 16.0;
        let frames: Vec<NSRect> = windows.iter().map(|w| w.frame()).collect();
        let Some(first) = frames.first() else { return false };
        let (mut x0, mut y0, mut x1, mut y1) = (first.origin.x, first.origin.y, first.origin.x + first.size.width, first.origin.y + first.size.height);
        for f in &frames {
            x0 = x0.min(f.origin.x); y0 = y0.min(f.origin.y);
            x1 = x1.max(f.origin.x + f.size.width); y1 = y1.max(f.origin.y + f.size.height);
        }
        let scale = windows[0].backingScaleFactor();
        let size = NSSize::new(x1 - x0 + 2.0 * pad, y1 - y0 + 2.0 * pad);
        let Some(out) = (unsafe {
            NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
                NSBitmapImageRep::alloc(), std::ptr::null_mut(), (size.width * scale) as isize, (size.height * scale) as isize, 8, 4, true, false,
                objc2_app_kit::NSDeviceRGBColorSpace, 0, 0)
        }) else { return false };
        out.setSize(size);
        // Each window's frame view (title-less: the menu's material and rows), drawn into its own bitmap first.
        let reps: Vec<_> = windows.iter().filter_map(|w| {
            let view = w.contentView().and_then(|c| unsafe { c.superview() }).or_else(|| w.contentView())?;
            let rep = view.bitmapImageRepForCachingDisplayInRect(view.bounds())?;
            view.cacheDisplayInRect_toBitmapImageRep(view.bounds(), &rep);
            Some(rep)
        }).collect();
        let Some(context) = NSGraphicsContext::graphicsContextWithBitmapImageRep(&out) else { return false };
        NSGraphicsContext::saveGraphicsState_class();
        NSGraphicsContext::setCurrentContext(Some(&context));
        NSColor::colorWithWhite_alpha(0.3, 1.0).set();
        NSRectFill(NSRect::new(NSPoint::new(0.0, 0.0), size));
        for (rep, f) in reps.iter().zip(&frames) {
            let at = NSRect::new(NSPoint::new(f.origin.x - x0 + pad, f.origin.y - y0 + pad), f.size);
            unsafe { rep.drawInRect_fromRect_operation_fraction_respectFlipped_hints(at, NSRect::ZERO, NSCompositingOperation::SourceOver, 1.0, true, None) };
        }
        NSGraphicsContext::restoreGraphicsState_class();
        let data = unsafe { out.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) };
        reps.len() == windows.len() && data.is_some_and(|d| d.writeToFile_atomically(&NSString::from_str(&path.to_string_lossy()), true))
    }

    fn print_tree(menu: &NSMenu, depth: usize) {
        if depth > 2 { return }
        for item in menu.itemArray().iter() {
            if let Some(sub) = item.submenu() {
                eprintln!("{}{} ▸", "  ".repeat(depth), item.title());
                print_tree(&sub, depth + 1);
            }
        }
    }

    /// One step inside the tracking loop (the controller's `submenusLeftStep:` timer).
    pub(crate) fn step() {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let done = RUN.with(|r| {
            let mut r = r.borrow_mut();
            let run = r.as_mut()?;
            run.ticks += 1;
            let windows = menu_windows(mtm);
            if run.open.is_empty() && !windows.is_empty() { run.open.push(run.menu.clone()); }
            let depth = run.open.len();
            // Done once every step is taken and exactly the open menus show (a closed sibling has faded).
            if run.ticks > 20 || (run.step == run.path.len() && windows.len() == depth) {
                run.frames = windows.iter().map(|w| w.frame()).collect();
                return Some((run.menu.clone(), run.shot.take(), run.frames.clone()));
            }
            // Wait for the last opened submenu's window.
            if depth == 0 || windows.len() < depth || run.step == run.path.len() { return None }
            let sibling = run.path[run.step].and_then(|t| t.strip_prefix('^'));
            if sibling.is_some() {
                run.open.pop();
            }
            let menu = run.open[run.open.len() - 1].clone();
            let index = match sibling.or(run.path[run.step]) {
                // A row's own title, without its value (climb 2, `menu::row_title`).
                Some(title) => menu.itemArray().iter().position(|i| crate::mac::menu::row_title(&i) == title && i.submenu().is_some()),
                None => menu.itemArray().iter().position(|i| i.submenu().is_some()),
            };
            run.step += 1;
            let Some(index) = index else { run.ticks = 99; return None };
            let item = menu.itemAtIndex(index as isize)?;
            unsafe {
                let imp: Option<Retained<AnyObject>> = msg_send![&*menu, _menuImpl];
                let Some(imp) = imp else { run.ticks = 99; return None };
                let _: () = msg_send![&*imp, highlightItemAtIndex: index as isize];
                let _: Bool = msg_send![&*imp, openSubmenuFromHighlightedItem];
            }
            run.open.push(item.submenu()?);
            None
        });
        if let Some((menu, shot, frames)) = done {
            if let (Some(path), false) = (shot, frames.is_empty()) {
                let ok = composite(&path, &windows_now(mtm));
                eprintln!("render {} {}", path.display(), if ok { "ok" } else { "FAILED" });
            }
            menu.cancelTracking();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_foundation::NSSize;

    fn r(x: f64, y: f64, w: f64, h: f64) -> NSRect { NSRect::new(NSPoint::new(x, y), NSSize::new(w, h)) }
    const SCREEN: NSRect = NSRect { origin: NSPoint { x: 0.0, y: 0.0 }, size: NSSize { width: 1728.0, height: 1080.0 } };

    #[test]
    fn mirrors_a_right_hand_submenu_with_the_same_overlap() {
        // Measured on 24 Oct: the parent at x 900, 127 wide; AppKit's submenu at 1022 (5 pt overlap), 143 wide.
        let left = leftward(r(900.0, 997.0, 127.0, 82.0), r(1022.0, 997.0, 143.0, 58.0), SCREEN, &[]).unwrap();
        assert_eq!((left.origin.x, left.origin.y, left.size.width), (762.0, 997.0, 143.0));
    }

    #[test]
    fn leaves_appkits_own_left_flip_and_placeholders() {
        assert!(leftward(r(1500.0, 900.0, 200.0, 80.0), r(1305.0, 900.0, 200.0, 58.0), SCREEN, &[]).is_none());
        assert!(leftward(r(900.0, 997.0, 127.0, 82.0), r(0.0, -10.0, 10.0, 10.0), SCREEN, &[]).is_none());
    }

    #[test]
    fn never_covers_another_open_menu() {
        // Measured on 24 Oct at the left edge: the main menu at 6, Model ▸ fell back right to 313; its submenu would
        // have mirrored onto the main menu at 21.
        let main = r(6.0, 124.0, 312.0, 959.0);
        assert!(leftward(r(313.0, 607.0, 272.0, 121.0), r(580.0, 472.0, 297.0, 169.0), SCREEN, &[main]).is_none());
        // Ancestors on the right, as in a leftward cascade, leave the left free.
        let left = leftward(r(804.0, 520.0, 272.0, 121.0), r(1071.0, 385.0, 297.0, 169.0), SCREEN, &[r(1071.0, 37.0, 312.0, 965.0)]);
        assert_eq!(left.map(|l| l.origin.x), Some(512.0));
    }

    #[test]
    fn keeps_a_mirrored_submenu_inside_the_parents_display_vertically() {
        // AppKit fitted the submenu to a taller display on the right; mirrored onto the parent's, it is pulled down
        // under the menu bar, and up off the bottom.
        let high = leftward(r(900.0, 900.0, 312.0, 100.0), r(1207.0, 1000.0, 200.0, 300.0), SCREEN, &[]).unwrap();
        assert_eq!((high.origin.x, high.origin.y), (705.0, 780.0));
        let low = leftward(r(900.0, 0.0, 312.0, 100.0), r(1207.0, -150.0, 200.0, 300.0), SCREEN, &[]).unwrap();
        assert_eq!(low.origin.y, 0.0);
    }

    #[test]
    fn stays_right_when_the_left_has_no_room() {
        assert!(leftward(r(60.0, 900.0, 200.0, 80.0), r(255.0, 900.0, 220.0, 58.0), SCREEN, &[]).is_none());
        // The room is the parent's display's: one whose frame starts left of zero has it.
        let wide = r(-1920.0, 0.0, 1920.0 + 1728.0, 1080.0);
        assert_eq!(leftward(r(60.0, 900.0, 200.0, 80.0), r(255.0, 900.0, 220.0, 58.0), wide, &[]).unwrap().origin.x, -155.0);
    }
}

#[cfg(test)]
pub(super) fn anchored(mut frame:NSRect,visible:NSRect)->NSRect {
    let center=frame.origin.x+frame.size.width*0.5;
    if frame.size.height>0.0 && frame.size.height<=visible.size.height &&
        center>=visible.origin.x && center<visible.origin.x+visible.size.width {
        frame.origin.y=visible.origin.y+visible.size.height-frame.size.height;
    }
    frame
}

#[test]
fn status_menu_follows_the_owning_display_through_a_fold() {
    use objc2_foundation::NSSize;
    for (x,y) in [(0.,0.),(-1920.,-180.),(1440.,450.)] {
        let display=NSRect::new(NSPoint::new(x,y),NSSize::new(1440.,870.));
        for height in [300.,740.,870.] {
            let frame=NSRect::new(NSPoint::new(x+920.,y+17.),NSSize::new(310.,height));
            let out=anchored(frame,display);
            assert_eq!(out.origin.y+height,y+870.);
            assert_eq!(out.origin.x,frame.origin.x);
            assert_eq!(out.size,frame.size);
        }
    }
}

#[test]
fn status_retargets_the_live_button_and_preserves_native_scroll_layout() {
    use objc2_foundation::NSSize;
    for (x, y) in [(-1440., 0.), (0., 1080.), (0., -900.)] {
        let visible = NSRect::new(NSPoint::new(x, y), NSSize::new(1440., 700.));
        let button = NSRect::new(NSPoint::new(x + 1350., y + 700.), NSSize::new(40., 33.));
        let mut stale = NSRect::new(NSPoint::new(1720., 0.), NSSize::new(312., 695.));
        let target = place_status(stale, visible, button);
        assert_eq!(target.origin, NSPoint::new(x + 1128., y + 5.));
        assert_eq!(place_status(target, visible, button), target);
        stale.size.height = 900.;
        assert_eq!(place_status(stale, visible, button), stale);
    }
}

/// Bug note 2026-12-14T17-41-33 (edbf3269): Toby's tall menu, Agent expanded, 849 pt high, hung 33 pt under the menu
/// bar. On his 1728 × 1117 pt display it fits, so its top goes to the bar's lower edge at once and stays there when the
/// same frame is asked for again (a reopen, a fold's resize).
#[test]
fn the_reported_tall_menu_hangs_from_the_bar_without_a_gap() {
    use objc2_foundation::NSSize;
    let visible = NSRect::new(NSPoint::new(0., 0.), NSSize::new(1728., 1079.));
    let button = NSRect::new(NSPoint::new(1290., 1079.), NSSize::new(40., 38.));
    let reported = NSRect::new(NSPoint::new(1150., 1079. - 33. - 849.), NSSize::new(312., 849.));
    let placed = place_status(reported, visible, button);
    assert_eq!(placed.origin.y + placed.size.height, 1079.);
    assert_eq!((placed.origin.x, placed.size), (reported.origin.x, reported.size));
    assert_eq!(place_status(placed, visible, button), placed);
}

#[cfg(test)]
mod status_anchor_tests {
    use super::*;
    use objc2_foundation::NSSize;

    fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
        NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
    }

    fn display(frame: NSRect, visible: NSRect, safe_top: f64, scale: f64) -> DisplayGeometry {
        DisplayGeometry { frame, visible, safe_top, scale }
    }

    /// 15 Dec 2026 screenshot (`fec2a013`): Personalisation expanded to 823 pt on the 1728 × 1117 @ 2x notched display
    /// (33 pt visible bar, 32 pt notch safe area) hung 16 pt below the bar, and an oversized status hosting window or
    /// missing button window must never push the menu down or leave it detached.
    #[test]
    fn actual_status_anchor_and_personalisation_expand_hang_flush() {
        let mbp = display(rect(0., 0., 1728., 1117.), rect(0., 0., 1728., 1084.), 32., 2.);
        let button = rect(1162., 1084., 40., 33.);
        // Folded (694 pt) -> Personalisation expanded (823 pt) with 16 pt detachment reported in screenshot.
        let folded = rect(1150., 1084. - 694., 312., 694.);
        let detached_personalisation = rect(1150., 1084. - 16. - 823., 312., 823.);
        let placed = place_status_for_screens(detached_personalisation, Some(button), &[mbp], Some(mbp), Some(mbp));
        assert_eq!(placed.origin.y + placed.size.height, 1084.);
        assert_eq!(placed.origin.x, 1150.);
        assert_eq!(placed.size, detached_personalisation.size);
        assert_eq!(place_status_for_screens(placed, Some(button), &[mbp], Some(mbp), Some(mbp)), placed);
        assert_eq!(place_status_for_screens(folded, Some(button), &[mbp], Some(mbp), Some(mbp)), folded);

        // Oversized status hosting frame extending 16 pt below the visible menu bar still anchors to the bar edge (1084), not 1068.
        let padded_bar = rect(1162., 1068., 40., 49.);
        let placed_padded = place_status_for_screens(detached_personalisation, Some(padded_bar), &[mbp], Some(mbp), Some(mbp));
        assert_eq!(placed_padded.origin.y + placed_padded.size.height, 1084.);

        // Remote/unavailable status button (`None` or unplaced `(0, -30)`) falls back to the owning display's bar edge.
        let placed_none = place_status_for_screens(detached_personalisation, None, &[mbp], None, Some(mbp));
        assert_eq!(placed_none.origin.y + placed_none.size.height, 1084.);
        let unplaced_bar = rect(0., -30., 50., 30.);
        let placed_unplaced = place_status_for_screens(detached_personalisation, Some(unplaced_bar), &[mbp], None, Some(mbp));
        assert_eq!(placed_unplaced.origin.y + placed_unplaced.size.height, 1084.);
    }

    /// Multi-display setups with negative, nonzero, and vertically stacked origins: each status button selects its own
    /// display and anchors flush beneath that display's bar.
    #[test]
    fn multi_display_nonzero_negative_and_stacked_origins() {
        let left_neg = display(rect(-1920., -180., 1920., 1080.), rect(-1920., -110., 1920., 980.), 0., 1.);
        let main_mbp = display(rect(0., 0., 1728., 1117.), rect(0., 0., 1728., 1084.), 32., 2.);
        let right_pos = display(rect(1728., 220., 2560., 1440.), rect(1728., 220., 2560., 1410.), 0., 2.);
        let stacked_top = display(rect(0., 1117., 1440., 900.), rect(0., 1117., 1440., 870.), 0., 2.);
        let screens = [left_neg, main_mbp, right_pos, stacked_top];

        // Negative left display (top = 900, visible top = 870, bottom Dock to -110).
        let neg_btn = rect(-220., 870., 40., 30.);
        let neg_req = rect(-320., 870. - 33. - 823., 312., 823.);
        let neg_out = place_status_for_screens(neg_req, Some(neg_btn), &screens, Some(left_neg), Some(left_neg));
        assert_eq!(neg_out.origin.y + neg_out.size.height, 870.);
        assert_eq!(neg_out.origin.x, -320.);
        assert!(neg_out.origin.y >= left_neg.visible.origin.y);

        // Positive nonzero right display (top = 1660, visible top = 1630).
        let pos_btn = rect(3900., 1630., 40., 30.);
        let pos_req = rect(3800., 1630. - 16. - 849., 312., 849.);
        let pos_out = place_status_for_screens(pos_req, Some(pos_btn), &screens, Some(right_pos), Some(right_pos));
        assert_eq!(pos_out.origin.y + pos_out.size.height, 1630.);
        assert_eq!(pos_out.origin.x, 3800.);

        // Vertically stacked displays: lower display button selects `main_mbp` (1084), upper selects `stacked_top` (1987).
        let lower_btn = rect(1200., 1084., 40., 33.);
        let lower_out = place_status_for_screens(rect(1100., 200., 312., 823.), Some(lower_btn), &screens, Some(main_mbp), Some(main_mbp));
        assert_eq!(lower_out.origin.y + lower_out.size.height, 1084.);

        let upper_btn = rect(1200., 1987., 40., 30.);
        let upper_out = place_status_for_screens(rect(1100., 1120., 312., 823.), Some(upper_btn), &screens, Some(stacked_top), Some(stacked_top));
        assert_eq!(upper_out.origin.y + upper_out.size.height, 1987.);
    }

    /// Bottom, left, and right Docks: menu respects visible Dock bounds while staying flush under the bar, including
    /// when the status button sits in the menu bar directly above a right-edge Dock.
    #[test]
    fn dock_bottom_left_and_right_keep_menu_anchored_and_clear() {
        // Bottom 90 pt Dock.
        let bottom_dock = display(rect(0., 0., 1920., 1080.), rect(0., 90., 1920., 960.), 0., 1.);
        let btn = rect(1610., 1050., 40., 30.);
        let out = place_status_for_screens(rect(1600., 170., 312., 849.), Some(btn), &[bottom_dock], Some(bottom_dock), Some(bottom_dock));
        assert_eq!(out.origin.y + out.size.height, 1050.);
        assert!(out.origin.y >= 90.);

        // Left 72 pt Dock: a menu AppKit put off the visible left edge (x = 20, over the Dock) retargets onto its live
        // button at x = 90, which is already clear of the Dock (90 >= 72) with room to its right (90 + 312 <= 1440), and
        // stays flush at top. (The earlier expectation of 72 ignored the button: the menu hangs under its item.)
        let left_dock = display(rect(0., 0., 1440., 900.), rect(72., 0., 1368., 870.), 0., 2.);
        let lbtn = rect(90., 870., 40., 30.);
        let lout = place_status_for_screens(rect(20., 10., 312., 823.), Some(lbtn), &[left_dock], Some(left_dock), Some(left_dock));
        assert_eq!(lout.origin.x, 90.);
        assert!(lout.origin.x >= 72.);
        assert!(lbtn.origin.x + lbtn.size.width * 0.5 <= lout.origin.x + lout.size.width);
        assert_eq!(lout.origin.y + lout.size.height, 870.);
        // A button over the Dock band (x = 40..80): the menu clamps to the Dock's edge, x = 72, and stays flush at top.
        let lbtn_over = rect(40., 870., 40., 30.);
        let lout_over = place_status_for_screens(rect(20., 10., 312., 823.), Some(lbtn_over), &[left_dock], Some(left_dock), Some(left_dock));
        assert_eq!(lout_over.origin.x, 72.);
        assert_eq!(lout_over.origin.y + lout_over.size.height, 870.);

        // Right 72 pt Dock: status button sits above the right Dock (`x = 1380 > visible right 1368`), menu clamps left
        // of the Dock (`1368 - 312 = 1056`) and still hangs flush from the bar.
        let right_dock = display(rect(0., 0., 1440., 900.), rect(0., 0., 1368., 870.), 0., 2.);
        let rbtn = rect(1380., 870., 40., 30.);
        let rout = place_status_for_screens(rect(1128., 10., 312., 823.), Some(rbtn), &[right_dock], Some(right_dock), Some(right_dock));
        assert_eq!(rout.origin.x, 1056.);
        assert_eq!(rout.origin.y + rout.size.height, 870.);
        assert_eq!(place_status_for_screens(rout, Some(rbtn), &[right_dock], Some(right_dock), Some(right_dock)), rout);
    }

    /// Notch safe areas and auto-hidden menu bars: menu never overlaps the notch/safe area and hangs flush beneath a
    /// revealed auto-hidden bar.
    #[test]
    fn safe_areas_notch_and_autohide_bar() {
        // Safe area taller than visible bar inset: safe_top (1117 - 38 = 1079) wins.
        let deep_notch = display(rect(0., 0., 1728., 1117.), rect(0., 0., 1728., 1084.), 38., 2.);
        let btn = rect(1200., 1084., 40., 33.);
        let out = place_status_for_screens(rect(1150., 200., 312., 823.), Some(btn), &[deep_notch], Some(deep_notch), Some(deep_notch));
        assert_eq!(out.origin.y + out.size.height, 1079.);

        // Auto-hidden menu bar on a notched display (`visible.maxY == frame.maxY == 1117`, `safe_top = 32` -> 1085).
        let autohide_notch = display(rect(0., 0., 1728., 1117.), rect(0., 0., 1728., 1117.), 32., 2.);
        // Revealed 33 pt bar below notch -> hangs at 1084.
        let revealed = rect(1200., 1084., 40., 33.);
        let out_rev = place_status_for_screens(rect(1150., 200., 312., 823.), Some(revealed), &[autohide_notch], Some(autohide_notch), Some(autohide_notch));
        assert_eq!(out_rev.origin.y + out_rev.size.height, 1084.);
        // Small 24 pt status button centered inside the notch strip (`y = 1086 > safe_top 1085`) -> clamped to safe_top 1085.
        let centered_in_notch = rect(1200., 1086., 40., 24.);
        let out_safe = place_status_for_screens(rect(1150., 200., 312., 823.), Some(centered_in_notch), &[autohide_notch], Some(autohide_notch), Some(autohide_notch));
        assert_eq!(out_safe.origin.y + out_safe.size.height, 1085.);

        // Auto-hidden menu bar on a non-notch display (`safe_top = 0`): hangs directly under the revealed bar button.
        let autohide_flat = display(rect(0., 0., 1920., 1080.), rect(0., 0., 1920., 1080.), 0., 1.);
        let flat_btn = rect(1600., 1050., 40., 30.);
        let out_flat = place_status_for_screens(rect(1550., 180., 312., 823.), Some(flat_btn), &[autohide_flat], Some(autohide_flat), Some(autohide_flat));
        assert_eq!(out_flat.origin.y + out_flat.size.height, 1050.);
    }

    /// Tall menus on short displays: never shrink the window height (preserving native scroll viewport), anchor once
    /// AppKit provides the scrolled height, and still close gaps when AppKit extends a tall menu into the Dock band.
    #[test]
    fn tall_menu_preserves_native_scroll_and_anchors_when_fitted() {
        // 1280 × 800 with 30 pt bar and 78 pt Dock (`visible_room = 692`, `screen_room = 770`).
        let short = display(rect(0., 0., 1280., 800.), rect(0., 78., 1280., 692.), 0., 1.);
        let btn = rect(1100., 770., 40., 30.);
        // Un-scrolled 849 pt request exceeds both visible and screen room: leave untouched so AppKit builds scroll arrows.
        let unscrolled = rect(960., 78., 312., 849.);
        assert_eq!(place_status_for_screens(unscrolled, Some(btn), &[short], Some(short), Some(short)), unscrolled);
        // Once AppKit clamps to a 685 pt scrolling viewport, anchor flush to 770 (above Dock at 78).
        let scrolled = rect(960., 770. - 16. - 685., 312., 685.);
        let out_scrolled = place_status_for_screens(scrolled, Some(btn), &[short], Some(short), Some(short));
        assert_eq!(out_scrolled.size.height, 685.);
        assert_eq!(out_scrolled.origin.y + out_scrolled.size.height, 770.);
        assert!(out_scrolled.origin.y >= 78.);

        // Tall menu (823 pt) on 1440 × 900 with 90 pt Dock (`visible_room = 780`, `screen_room = 870`): if AppKit
        // already placed it over the Dock band (`origin.y = 31 < 90`) with a 16 pt bar gap, lift it flush to 870
        // without changing height (`origin.y = 47 >= 0`, strictly less Dock overlap).
        let dock90 = display(rect(0., 0., 1440., 900.), rect(0., 90., 1440., 780.), 0., 2.);
        let btn90 = rect(1200., 870., 40., 30.);
        let over_dock = rect(1100., 870. - 16. - 823., 312., 823.);
        let lifted = place_status_for_screens(over_dock, Some(btn90), &[dock90], Some(dock90), Some(dock90));
        assert_eq!(lifted.size.height, 823.);
        assert_eq!(lifted.origin.y + lifted.size.height, 870.);
        assert_eq!(lifted.origin.y, 47.);
    }

    /// Backing scale factors (1x, 2x Retina, 3x): pixel-aligned origins never overlap the menu bar by a sub-pixel.
    #[test]
    fn scale_alignment_holds_across_1x_2x_and_3x() {
        // 2x Retina with half-point bar edge and half-point height.
        let retina = display(rect(0., 0., 1728., 1117.), rect(0., 0., 1728., 1079.5), 37.5, 2.);
        let btn2 = rect(1200., 1079.5, 40., 37.5);
        let out2 = place_status_for_screens(rect(1150., 200., 312., 787.5), Some(btn2), &[retina], Some(retina), Some(retina));
        assert_eq!(out2.origin.y, 292.0);
        assert_eq!(out2.origin.y + out2.size.height, 1079.5);

        // 1x display with fractional bar edge floors cleanly to an integer pixel without overlapping the bar.
        let non_retina = display(rect(0., 0., 1920., 1080.), rect(0., 0., 1920., 1049.5), 0., 1.);
        let btn1 = rect(1600., 1049.5, 40., 30.5);
        let out1 = place_status_for_screens(rect(1550., 100., 312., 823.), Some(btn1), &[non_retina], Some(non_retina), Some(non_retina));
        assert_eq!(out1.origin.y, out1.origin.y.floor());
        assert_eq!(out1.origin.y + out1.size.height, 1049.0);
        assert!(out1.origin.y + out1.size.height <= 1049.5);

        // 3x display aligns to 1/3 pt backing pixels without crossing the bar.
        let scale3 = display(rect(0., 0., 1280., 960.), rect(0., 0., 1280., 927.5), 0., 3.);
        let btn3 = rect(1000., 927.5, 40., 32.5);
        let out3 = place_status_for_screens(rect(950., 50., 312., 800.), Some(btn3), &[scale3], Some(scale3), Some(scale3));
        assert!((out3.origin.y * 3.0 - (out3.origin.y * 3.0).round()).abs() < 1e-9);
        assert!(out3.origin.y + out3.size.height <= 927.5 + 1e-9);
        assert!(927.5 - (out3.origin.y + out3.size.height) < 1.0 / 3.0 + 1e-9);
    }

    /// Changed screen: moving the status item to another display (even while `bar.screen()` and the menu frame still
    /// carry the previous display's coordinates, or after switching back) retargets to the active display immediately.
    #[test]
    fn changed_screen_retargets_from_stale_display_and_back() {
        let mbp = display(rect(0., 0., 1728., 1117.), rect(0., 0., 1728., 1084.), 32., 2.);
        let ext = display(rect(-1440., 120., 1440., 900.), rect(-1440., 190., 1440., 800.), 0., 1.);
        let screens = [mbp, ext];

        // Status button moved to external display (`top = 1020`, `visible top = 990`), while `bar.screen()` and the
        // menu's frame still carry `mbp` coordinates.
        let ext_btn = rect(-110., 990., 40., 30.);
        let stale_on_mbp = rect(1150., 1084. - 823., 312., 823.);
        let moved = place_status_for_screens(stale_on_mbp, Some(ext_btn), &screens, Some(mbp), Some(mbp));
        // Menu height 823 > ext visible_room (800), fits in screen_room (870) only once AppKit scrolls or places over Dock.
        // With a 740 pt menu that fits above ext's Dock (`740 <= 800`), it retargets horizontally and vertically onto `ext`.
        let stale_fit = rect(1150., 1084. - 740., 312., 740.);
        let moved_fit = place_status_for_screens(stale_fit, Some(ext_btn), &screens, Some(mbp), Some(mbp));
        assert_eq!(moved_fit.origin.x, -312.);
        assert_eq!(moved_fit.origin.y + moved_fit.size.height, 990.);
        assert!(moved_fit.origin.y >= ext.visible.origin.y);
        assert_eq!(moved, stale_on_mbp, "unscrolled tall menu stays untouched until AppKit scrolls it for the shorter display");

        // Switching back to built-in notched display while frame still sits on `ext`.
        let mbp_btn = rect(1290., 1084., 40., 33.);
        let back = place_status_for_screens(moved_fit, Some(mbp_btn), &screens, Some(ext), Some(ext));
        assert_eq!(back.origin.x, 1290.);
        assert_eq!(back.origin.y + back.size.height, 1084.);

        // Screen change with temporarily unplaced button falls back to the window's new screen (`ext`).
        let fallback = place_status_for_screens(rect(-350., 190., 312., 740.), Some(rect(0., -30., 40., 30.)), &screens, None, Some(ext));
        assert_eq!(fallback.origin.y + fallback.size.height, 990.);
    }
}
