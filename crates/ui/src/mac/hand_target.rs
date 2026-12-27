//! Hand motions' highlight (Heimdall T3; `docs/personal/hands-motions.md`): when he pinches, a rounded ring around
//! what his gaze picked to click, so he sees what will be pressed before he lets go. Toby, 22 Nov 16:48: "I'm looking
//! at something like subscribe and then click".
//!
//! - What it draws: a rounded ring a few points outside the element's frame, Heimdall's blue over a dark rim so it
//!   reads on light and dark pages, the inside faintly tinted; at the click it fills for a moment. Watch-only: white,
//!   never the blue (nothing will be pressed).
//! - Drawing only, and only between a pinch and its end: the app sends `None` and the window is ordered out. Nothing
//!   runs while it is up (no timer, no animation).
//! - Never in the way: click-through, non-activating, on every Space, unshared, titled for Heimdall's own recording to
//!   leave out (`screen::EXCLUDED_WINDOW_TITLES`), made at launch, ordered out.
use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{msg_send, MainThreadOnly};
use objc2_app_kit::{NSBackingStoreType, NSColor, NSMainMenuWindowLevel, NSPanel, NSScreen, NSView, NSWindowAnimationBehavior, NSWindowSharingType, NSWindowStyleMask};
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{kCGColorSpaceSRGB, CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace, CGContext, CGImageAlphaInfo, CGImageByteOrderInfo, CGPath};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize, NSString};
use objc2_quartz_core::{CALayer, CATransaction};

use crate::island::hand_bar::HandTarget;
use crate::mac::util::overlay_behavior;

pub const WINDOW_TITLE: &str = crate::HAND_TARGET_WINDOW_TITLE;
/// Above windows and the menu bar, with the gaze marker.
const LEVEL: isize = NSMainMenuWindowLevel + 1;
/// The ring stands this far outside the element's frame, points.
pub(crate) const GAP: f64 = 4.0;
/// The blue line and the dark rim under it.
const LINE: f64 = 2.5;
const RIM: f64 = 5.0;
/// Room around the ring so its rim is not clipped.
pub(crate) const PAD: f64 = 4.0;
/// Corners: a control up to `CAPSULE` points tall gets a capsule (buttons, links, tabs: the shape most such controls
/// have, and the one a focus ring follows); a taller one a gentle `CORNER`. An element's own rounding is not known.
const CAPSULE: f64 = 48.0;
const CORNER: f64 = 12.0;
/// Heimdall's blue (`#0A84FF`).
const BLUE: (f64, f64, f64) = (10.0 / 255.0, 132.0 / 255.0, 1.0);

/// The window's size for an element `w` by `h` points.
pub(crate) fn size(w: f64, h: f64) -> (f64, f64) {
    (w + 2.0 * (GAP + PAD), h + 2.0 * (GAP + PAD))
}

/// The window's frame in AppKit's coordinates for a target in CoreGraphics' global points (top-left of the main
/// display), with the main display `main_height` points tall.
pub(crate) fn frame_for(target: &HandTarget, main_height: f64) -> NSRect {
    let [x, y, w, h] = target.frame.map(f64::from);
    let (sw, sh) = size(w, h);
    let m = GAP + PAD;
    NSRect::new(NSPoint::new(x - m, main_height - (y + h) - m), NSSize::new(sw, sh))
}

/// Draws the ring for an element `w` by `h` into `ctx` (origin bottom-left).
pub(crate) fn draw(ctx: &CGContext, w: f64, h: f64, pressed: bool, watch: bool) {
    let rect = CGRect::new(CGPoint::new(PAD, PAD), CGSize::new(w + 2.0 * GAP, h + 2.0 * GAP));
    let half = rect.size.width.min(rect.size.height) / 2.0;
    let corner = if h <= CAPSULE { half } else { CORNER.min(half) };
    let path = unsafe { CGPath::with_rounded_rect(rect, corner, corner, std::ptr::null()) };
    let ctx = Some(ctx);
    let (r, g, b) = if watch { (1.0, 1.0, 1.0) } else { BLUE };
    // The inside: faint, or filled for the moment of the click.
    CGContext::add_path(ctx, Some(&path));
    CGContext::set_rgb_fill_color(ctx, r, g, b, if pressed { 0.2 } else { 0.06 });
    CGContext::fill_path(ctx);
    // A dark rim under the line: readable on white pages and dark ones.
    CGContext::add_path(ctx, Some(&path));
    CGContext::set_line_width(ctx, RIM);
    CGContext::set_rgb_stroke_color(ctx, 0.0, 0.0, 0.0, 0.35);
    CGContext::stroke_path(ctx);
    CGContext::add_path(ctx, Some(&path));
    CGContext::set_line_width(ctx, LINE);
    CGContext::set_rgb_stroke_color(ctx, r, g, b, 0.95);
    CGContext::stroke_path(ctx);
}

/// A transparent bitmap context the window's size at `scale`, with the ring drawn in it.
pub(crate) fn bitmap(target: &HandTarget, scale: f64) -> Option<CFRetained<CGContext>> {
    let [_, _, w, h] = target.frame.map(f64::from);
    let (sw, sh) = size(w, h);
    let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))?;
    let info = CGImageAlphaInfo::PremultipliedLast.0 | CGImageByteOrderInfo::Order32Big.0;
    let ctx = unsafe { CGBitmapContextCreate(std::ptr::null_mut(), (sw * scale).ceil() as usize, (sh * scale).ceil() as usize, 8, 0, Some(&space), info) }?;
    CGContext::scale_ctm(Some(&ctx), scale, scale);
    draw(&ctx, w, h, target.pressed, target.watch);
    Some(ctx)
}

struct State {
    panel: Retained<NSPanel>,
    layer: Retained<CALayer>,
}
thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// Creates the window at launch, ordered out and empty, so the capture filters find it before it is ever shown.
pub(crate) fn install(mtm: MainThreadMarker) {
    if STATE.with(|s| s.borrow().is_some()) {
        return;
    }
    let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(40.0, 40.0));
    let panel: Retained<NSPanel> = unsafe { msg_send![NSPanel::alloc(mtm), initWithContentRect: frame, styleMask: style, backing: NSBackingStoreType::Buffered, defer: false] };
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setTitle(&NSString::from_str(WINDOW_TITLE));
    panel.setSharingType(NSWindowSharingType::None);
    panel.setLevel(LEVEL);
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(false);
    // Display-only: the click it shows goes to the app below.
    panel.setIgnoresMouseEvents(true);
    panel.setHidesOnDeactivate(false);
    panel.setAnimationBehavior(NSWindowAnimationBehavior::None);
    panel.setCollectionBehavior(overlay_behavior());
    let view: Retained<NSView> = unsafe { msg_send![NSView::alloc(mtm), initWithFrame: frame] };
    view.setWantsLayer(true);
    let layer = CALayer::new();
    layer.setFrame(CGRect::new(CGPoint::new(0.0, 0.0), frame.size));
    view.layer().expect("layer-backed").addSublayer(&layer);
    panel.setContentView(Some(&view));
    STATE.with(|s| *s.borrow_mut() = Some(State { panel, layer }));
}

/// The window (checks read its properties).
#[cfg_attr(not(feature = "lab"), allow(dead_code))]
pub(crate) fn panel() -> Option<Retained<NSPanel>> {
    STATE.with(|s| s.borrow().as_ref().map(|s| s.panel.clone()))
}

#[cfg(feature = "lab")]
pub(crate) fn visible() -> bool {
    panel().is_some_and(|p| p.isVisible())
}

/// Shows the ring around `target`; `None` orders it out (nothing drawn).
pub(crate) fn apply(target: Option<HandTarget>, mtm: MainThreadMarker) {
    let Some(target) = target.filter(|t| t.frame[2] >= 1 && t.frame[3] >= 1) else {
        if let Some(p) = panel() {
            if p.isVisible() {
                p.orderOut(None);
            }
        }
        return;
    };
    install(mtm);
    let screens = NSScreen::screens(mtm);
    let Some(main) = screens.iter().next() else { return };
    let frame = frame_for(&target, main.frame().size.height);
    let centre = (frame.origin.x + frame.size.width / 2.0, frame.origin.y + frame.size.height / 2.0);
    let scale = screens
        .iter()
        .find(|s| {
            let f = s.frame();
            centre.0 >= f.origin.x && centre.0 < f.origin.x + f.size.width && centre.1 >= f.origin.y && centre.1 < f.origin.y + f.size.height
        })
        .map_or(main.backingScaleFactor(), |s| s.backingScaleFactor());
    STATE.with(|s| {
        let s = s.borrow();
        let Some(s) = s.as_ref() else { return };
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        if let Some(image) = bitmap(&target, scale).and_then(|ctx| CGBitmapContextCreateImage(Some(&ctx))) {
            s.layer.setFrame(CGRect::new(CGPoint::new(0.0, 0.0), frame.size));
            s.layer.setContentsScale(scale);
            unsafe { s.layer.setContents(Some(&*(CFRetained::as_ptr(&image).as_ptr() as *const AnyObject))) };
        }
        CATransaction::commit();
        s.panel.setFrame_display(frame, false);
        if !s.panel.isVisible() {
            s.panel.orderFrontRegardless();
            crate::mac::overlay_space::join(&s.panel, WINDOW_TITLE);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_core_graphics::{CGBitmapContextGetBytesPerRow, CGBitmapContextGetData};

    /// RGBA at (x, y) points from the bottom-left, at 2×, in a bitmap `h_px` rows tall.
    fn pixel(ctx: &CGContext, x: f64, y: f64, h_px: usize) -> [u8; 4] {
        let (px, py) = ((x * 2.0) as usize, (y * 2.0) as usize);
        let row = h_px - 1 - py;
        let stride = CGBitmapContextGetBytesPerRow(Some(ctx));
        let data = CGBitmapContextGetData(Some(ctx)) as *const u8;
        let at = unsafe { data.add(row * stride + px * 4) };
        unsafe { [*at, *at.add(1), *at.add(2), *at.add(3)] }
    }

    #[test]
    fn the_ring_goes_round_the_element_blue_when_acting_white_when_watching() {
        let button = HandTarget { frame: [100, 200, 90, 30], pressed: false, watch: false };
        let ctx = bitmap(&button, 2.0).unwrap();
        let (w, h) = size(90., 30.);
        let h_px = (h * 2.0).ceil() as usize;
        let edge = pixel(&ctx, w / 2.0, PAD, h_px);
        assert!(edge[2] > 180 && edge[0] < 120 && edge[3] > 200, "a blue line on the ring: {edge:?}");
        let inside = pixel(&ctx, w / 2.0, h / 2.0, h_px);
        assert!(inside[3] > 0 && inside[3] < 40, "faint inside: {inside:?}");
        assert_eq!(pixel(&ctx, 0.5, 0.5, h_px)[3], 0, "nothing outside the ring's corner");
        let pressed = bitmap(&HandTarget { pressed: true, ..button }, 2.0).unwrap();
        assert!(pixel(&pressed, w / 2.0, h / 2.0, h_px)[3] > 40, "filled at the click");
        let watching = bitmap(&HandTarget { watch: true, ..button }, 2.0).unwrap();
        let line = pixel(&watching, w / 2.0, PAD, h_px);
        assert!(line[0] > 200 && line[1] > 200 && line[2] > 200, "white when watch-only: {line:?}");
    }

    #[test]
    fn the_window_sits_round_the_element_in_appkit_coordinates() {
        let t = HandTarget { frame: [100, 200, 90, 30], pressed: false, watch: false };
        let f = frame_for(&t, 1117.0);
        let m = GAP + PAD;
        assert_eq!((f.origin.x, f.size.width, f.size.height), (100. - m, 90. + 2. * m, 30. + 2. * m));
        assert_eq!(f.origin.y, 1117.0 - 230.0 - m, "CoreGraphics' top-left points flipped to AppKit's");
    }
}
