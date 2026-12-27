//! Camera ▸ Show Gaze (personal edition; bug note 2026-11-20T13-34-01): a small live marker where the gaze estimate is,
//! so Toby can compare it with where he really looks. Toby, 20 Nov 13:35: "Visible on the screen, of course. And of
//! course when I turn off the visibility of it, eye tracking still works. It's just that it's not drawing on the screen."
//!
//! - What it draws (22 Nov, Toby: "right now I could only click on like a massive area"): a small precise point, a
//!   blue dot with a white rim and a thin dark halo so it reads on light and dark pages, and only a faint hairline
//!   where his gaze falls 9 times in 10 (the calibration's held-out misses). Until 22 Nov the circle was a bold ring
//!   with a tinted area, 450 pt in radius after his evening calibration, which drew the eye more than the point.
//! - Drawing only: the switch changes nothing in tracking or recording; off, nothing is drawn, the window is ordered
//!   out and nothing runs (no timer, no redraw). The app sends points only while it is on.
//! - Motion only from gaze updates: each point moves the window; the picture is drawn again only when the radius
//!   changes. No implicit animation, nothing idle.
//! - Never in the way: click-through (`ignoresMouseEvents`), non-activating, on every Space.
//! - In his screen shares and streams, out of Heimdall's own recording (bug note 2026-12-02T14-12-23; Toby, 2 Dec 14:12,
//!   sharing his screen on Discord, his friends could not see the dot: "the gaze should show it on the stream."):
//!   `sharingType` read-only, so Discord, OBS and macOS capture see it. Until 2 Dec it was none ("the marker is for his
//!   eyes only", 20 Nov), which also hid it from Heimdall's capture; that capture leaves it out by its title instead
//!   (`screen::EXCLUDED_WINDOW_TITLES`; the window exists from launch, ordered out, so every recording's and every
//!   `look`'s filter finds it), so the archive, `look` and anything read from them never see the dot.
//!   Review 1203 #4: the live loop can start the recording before the UI makes this window, and that recording's filter
//!   then lacks it. So the window is made unshared, and each time a point shows it, it is shared read-only only when
//!   the capture says every running recording leaves it out (`crate::gaze_capture_excludes`, the app's
//!   `screen::gaze_window_excluded`); the recorder rebuilds a filter that lacks it within 30 s.
//! - Over full-screen apps: it joins the overlay space each time it is shown. `overlay_behavior()` alone is not enough:
//!   ordered out, a window's list of Spaces can shrink (on 22 Nov this one was in 2 of 5). Unlike the notch's
//!   catcher it is never made afresh: the recorder's filter holds this very window, and a new one would be recorded.
use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{msg_send, MainThreadOnly};
use objc2_app_kit::{NSBackingStoreType, NSColor, NSMainMenuWindowLevel, NSPanel, NSScreen, NSView, NSWindowAnimationBehavior, NSWindowSharingType, NSWindowStyleMask};
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{kCGColorSpaceSRGB, CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace, CGContext, CGImageAlphaInfo, CGImageByteOrderInfo};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize, NSString};
use objc2_quartz_core::{CALayer, CATransaction};

use crate::model::GazeMark;
use crate::mac::util::overlay_behavior;

/// The window's title: Heimdall's screen capture leaves it out (`screen::EXCLUDED_WINDOW_TITLES`, kept equal by a test
/// in crates/app).
pub const WINDOW_TITLE: &str = crate::GAZE_WINDOW_TITLE;
/// How other apps' captures see the window once Heimdall's capture leaves it out (bug note 2026-12-02T14-12-23):
/// read-only, so his screen shares show it.
pub(crate) const SHARING: NSWindowSharingType = NSWindowSharingType::ReadOnly;

/// The window's sharing when Heimdall's capture does (`true`) or may not (`false`) leave it out (review 1203 #4).
pub(crate) fn sharing(capture_excludes: bool) -> NSWindowSharingType {
    if capture_excludes { SHARING } else { NSWindowSharingType::None }
}
/// Above windows and the menu bar, under Heimdall's pointing (`NSMainMenuWindowLevel + 2`).
const LEVEL: isize = NSMainMenuWindowLevel + 1;
/// The dot's radius, its white rim and the dark halo round both, in points.
pub(crate) const DOT: f64 = 4.0;
const DOT_RIM: f64 = 1.5;
const DOT_HALO: f64 = 1.0;
/// The faint 9-in-10 hairline: a light line over a slightly wider dark one, both mostly transparent.
const RING: f64 = 1.0;
const RING_RIM: f64 = 2.0;
const RING_ALPHA: f64 = 0.28;
const RING_RIM_ALPHA: f64 = 0.12;
/// Room around the ring so its rim is not clipped.
pub(crate) const PAD: f64 = 4.0;
/// The smallest circle drawn: the calibration never claims less than 100 pt, but a tiny ring would hide the dot.
const MIN_RADIUS: f64 = 12.0;
/// Heimdall's blue (`#0A84FF`, the pointing ink).
const BLUE: (f64, f64, f64) = (10.0 / 255.0, 132.0 / 255.0, 1.0);

/// The marker's side in points for a 9-in-10 radius: the circle's diameter plus its rim.
pub(crate) fn side(radius: f64) -> f64 {
    2.0 * (radius.max(MIN_RADIUS) + PAD)
}

/// The window's frame in AppKit's coordinates (bottom-left of the main display) for a mark in CoreGraphics' global
/// points (top-left of the main display), with the main display `main_height` points tall.
pub(crate) fn frame_for(mark: GazeMark, main_height: f64) -> NSRect {
    let s = side(mark.radius as f64);
    let (x, y) = (mark.x as f64, main_height - mark.y as f64);
    NSRect::new(NSPoint::new(x - s / 2.0, y - s / 2.0), NSSize::new(s, s))
}

/// Draws the marker for `radius` into `ctx`, `side(radius)` points square (its origin bottom-left).
pub(crate) fn draw(ctx: &CGContext, radius: f64) {
    let r = radius.max(MIN_RADIUS);
    let c = r + PAD;
    let circle = |half: f64| CGRect::new(CGPoint::new(c - half, c - half), CGSize::new(2.0 * half, 2.0 * half));
    let ctx = Some(ctx);
    // Where his gaze falls 9 times in 10: a hairline only, no area, so the point leads.
    CGContext::set_line_width(ctx, RING_RIM);
    CGContext::set_rgb_stroke_color(ctx, 0.0, 0.0, 0.0, RING_RIM_ALPHA);
    CGContext::stroke_ellipse_in_rect(ctx, circle(r));
    CGContext::set_line_width(ctx, RING);
    CGContext::set_rgb_stroke_color(ctx, 1.0, 1.0, 1.0, RING_ALPHA);
    CGContext::stroke_ellipse_in_rect(ctx, circle(r));
    // The point: a dark halo, a white rim, the blue dot.
    CGContext::set_rgb_fill_color(ctx, 0.0, 0.0, 0.0, 0.35);
    CGContext::fill_ellipse_in_rect(ctx, circle(DOT + DOT_RIM + DOT_HALO));
    CGContext::set_rgb_fill_color(ctx, 1.0, 1.0, 1.0, 1.0);
    CGContext::fill_ellipse_in_rect(ctx, circle(DOT + DOT_RIM));
    CGContext::set_rgb_fill_color(ctx, BLUE.0, BLUE.1, BLUE.2, 1.0);
    CGContext::fill_ellipse_in_rect(ctx, circle(DOT));
}

/// A transparent bitmap context `side(radius)` points square at `scale`, with the marker drawn in it.
pub(crate) fn bitmap(radius: f64, scale: f64) -> Option<CFRetained<CGContext>> {
    let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))?;
    let info = CGImageAlphaInfo::PremultipliedLast.0 | CGImageByteOrderInfo::Order32Big.0;
    let px = (side(radius) * scale).ceil() as usize;
    let ctx = unsafe { CGBitmapContextCreate(std::ptr::null_mut(), px, px, 8, 0, Some(&space), info) }?;
    CGContext::scale_ctm(Some(&ctx), scale, scale);
    draw(&ctx, radius);
    Some(ctx)
}

struct State {
    panel: Retained<NSPanel>,
    layer: Retained<CALayer>,
    /// The radius and scale the layer's picture was drawn for.
    drawn: Option<(i32, f64)>,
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
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(side(MIN_RADIUS), side(MIN_RADIUS)));
    let panel: Retained<NSPanel> = unsafe { msg_send![NSPanel::alloc(mtm), initWithContentRect: frame, styleMask: style, backing: NSBackingStoreType::Buffered, defer: false] };
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setTitle(&NSString::from_str(WINDOW_TITLE));
    // Out of every capture until a point shows it and Heimdall's capture leaves it out (the module's note).
    panel.setSharingType(sharing(false));
    panel.setLevel(LEVEL);
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(false);
    // Display-only: every click, scroll and key goes to the apps below.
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
    STATE.with(|s| *s.borrow_mut() = Some(State { panel, layer, drawn: None }));
}

/// The window (checks read its properties).
#[cfg_attr(not(feature = "lab"), allow(dead_code))]
pub(crate) fn panel() -> Option<Retained<NSPanel>> {
    STATE.with(|s| s.borrow().as_ref().map(|s| s.panel.clone()))
}

/// Whether the marker is on screen now (the renders' checks).
#[cfg(feature = "lab")]
pub(crate) fn visible() -> bool {
    panel().is_some_and(|p| p.isVisible())
}

/// Shows the marker at `mark` when Show Gaze is on and there is a point; otherwise orders it out (nothing drawn).
pub(crate) fn apply(show: bool, mark: Option<GazeMark>, mtm: MainThreadMarker) {
    let Some(mark) = mark.filter(|_| show) else {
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
    let frame = frame_for(mark, main.frame().size.height);
    let scale = NSScreen::screens(mtm).iter().find(|s| contains(s.frame(), frame)).map_or(main.backingScaleFactor(), |s| s.backingScaleFactor());
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        let Some(s) = s.as_mut() else { return };
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        if s.drawn != Some((mark.radius, scale)) {
            if let Some(image) = bitmap(mark.radius as f64, scale).and_then(|ctx| CGBitmapContextCreateImage(Some(&ctx))) {
                s.layer.setFrame(CGRect::new(CGPoint::new(0.0, 0.0), frame.size));
                s.layer.setContentsScale(scale);
                unsafe { s.layer.setContents(Some(&*(CFRetained::as_ptr(&image).as_ptr() as *const AnyObject))) };
                s.drawn = Some((mark.radius, scale));
            }
        }
        CATransaction::commit();
        // Shared with his streams only while every Heimdall recording leaves it out (review 1203 #4).
        let want = sharing(crate::gaze_capture_excludes());
        if s.panel.sharingType() != want { s.panel.setSharingType(want); }
        s.panel.setFrame_display(frame, false);
        if !s.panel.isVisible() {
            s.panel.orderFrontRegardless();
            // Ordered out, its list of Spaces can shrink (the module's note): the overlay space is over all of them.
            crate::mac::overlay_space::join(&s.panel, WINDOW_TITLE);
        }
    });
}

fn contains(screen: NSRect, marker: NSRect) -> bool {
    let (x, y) = (marker.origin.x + marker.size.width / 2.0, marker.origin.y + marker.size.height / 2.0);
    x >= screen.origin.x && x < screen.origin.x + screen.size.width && y >= screen.origin.y && y < screen.origin.y + screen.size.height
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_core_graphics::{CGBitmapContextGetBytesPerRow, CGBitmapContextGetData};

    /// Bug note 2026-12-02T14-12-23: Toby's friends on Discord could not see the dot (2 Dec 14:12, "the gaze should
    /// show it on the stream"). The window is shared read-only with other apps' captures; Heimdall's own capture still
    /// leaves it out, by the title its filters match.
    #[test]
    fn the_marker_shows_in_streams_and_only_heimdalls_capture_leaves_it_out() {
        assert_eq!(SHARING, NSWindowSharingType::ReadOnly);
        // Review 1203 #4: shared only once Heimdall's recording leaves it out; until then, and with no check set, out of
        // every capture.
        assert_eq!(sharing(true), NSWindowSharingType::ReadOnly);
        assert_eq!(sharing(false), NSWindowSharingType::None);
        assert!(!crate::gaze_capture_excludes(), "no check set: never shared");
        assert_eq!(WINDOW_TITLE, "Heimdall Gaze", "the title in screen::EXCLUDED_WINDOW_TITLES (kept equal by crates/app's plumbing test)");
    }

    /// RGBA of the pixel at (x, y) points from the bottom-left, at 2×.
    fn pixel(ctx: &CGContext, x: f64, y: f64, side_px: usize) -> [u8; 4] {
        let (px, py) = ((x * 2.0) as usize, (y * 2.0) as usize);
        let row = side_px - 1 - py; // bitmap memory is top row first
        let stride = CGBitmapContextGetBytesPerRow(Some(ctx));
        let data = CGBitmapContextGetData(Some(ctx)) as *const u8;
        let at = unsafe { data.add(row * stride + px * 4) };
        unsafe { [*at, *at.add(1), *at.add(2), *at.add(3)] }
    }

    /// Toby, 22 Nov: "right now I could only click on like a massive area": the point leads, the 9-in-10 circle is a
    /// faint hairline with nothing filled inside it.
    #[test]
    fn the_marker_draws_a_precise_point_and_only_a_faint_nine_in_ten_hairline() {
        let radius = 120.0;
        let ctx = bitmap(radius, 2.0).unwrap();
        let side_px = (side(radius) * 2.0) as usize;
        assert_eq!(side_px, ((2.0 * (120.0 + PAD)) * 2.0) as usize, "the circle's diameter plus its rim");
        let c = radius + PAD;
        let centre = pixel(&ctx, c, c, side_px);
        assert!(centre[2] > 200 && centre[0] < 60 && centre[3] == 255, "the point is a solid blue dot: {centre:?}");
        let rim = pixel(&ctx, c + DOT + 0.75, c, side_px);
        assert!(rim[0] > 200 && rim[1] > 200 && rim[2] > 200 && rim[3] == 255, "a white rim round the dot: {rim:?}");
        let halo = pixel(&ctx, c + DOT + DOT_RIM + 0.5, c, side_px);
        assert!(halo[3] > 60 && halo[0] < 40, "a thin dark halo outside the rim: {halo:?}");
        let clear = pixel(&ctx, c + DOT + DOT_RIM + DOT_HALO + 2.0, c, side_px);
        assert_eq!(clear[3], 0, "the point is small: nothing just outside it: {clear:?}");
        let ring = pixel(&ctx, c + radius, c, side_px);
        assert!(ring[3] > 20 && ring[3] < 110, "a faint hairline at the 9-in-10 radius: {ring:?}");
        let inside = pixel(&ctx, c + radius / 2.0, c, side_px);
        assert_eq!(inside[3], 0, "nothing filled inside the circle: {inside:?}");
        let outside = pixel(&ctx, 0.5, 0.5, side_px);
        assert_eq!(outside[3], 0, "nothing outside the ring");
        let beyond = pixel(&ctx, c + radius + RING_RIM + 1.0, c, side_px);
        assert_eq!(beyond[3], 0, "the ring ends at its radius: {beyond:?}");
    }

    #[test]
    fn the_marker_is_centred_on_the_estimate_in_appkit_coordinates() {
        let f = frame_for(GazeMark { x: 800, y: 300, radius: 150 }, 1117.0);
        let s = side(150.0);
        assert_eq!((f.size.width, f.size.height), (s, s));
        assert_eq!((f.origin.x + s / 2.0, f.origin.y + s / 2.0), (800.0, 1117.0 - 300.0), "CoreGraphics' top-left points flipped to AppKit's");
        assert_eq!(side(1.0), side(MIN_RADIUS), "a tiny radius never hides the dot");
    }
}
