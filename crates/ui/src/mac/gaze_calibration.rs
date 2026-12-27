//! Camera ▸ Calibrate Gaze… (personal edition; bug note 2026-11-20T17-12-13): the guided calibration's overlay. Toby,
//! 17:12: "Proper calibration exactly as they wanted for that model." The gaze worker runs the sequence (the model
//! authors' nine dots, then on into the least-covered places until Esc, two seconds each, `gaze::guided`) and sends
//! each dot and his live gaze here; this only draws.
//!
//! - A full-screen dark window over the display he is on (above the menu bar and the Dock), with one dot: a blue disc
//!   that shrinks while the dot is up (it draws the eye to its centre and shows how long is left) around a fixed white
//!   centre. The dot jumps to the next place, as the authors' does.
//! - How close it is (Toby, 22 Nov 16:49: "see in real time like how close are we?"): a thin white ring where the fit
//!   so far puts his gaze (`look`), and one quiet figure, the running held-out error in degrees ("2.9°"), small and grey
//!   at the bottom centre (the top when the dot is near it). Nothing else is written.
//! - A dot he was not looking at is skipped (`gaze::guided`, 22 Nov evening): as the next dot appears, a faint grey
//!   ring where the skipped one was fades out over `SKIP_FADE_S`. Its place comes again a little later.
//! - The ground and the correction (1-2 Dec; Toby, 1 Dec 22:58: "a little more than just black: a very dark green and
//!   maybe blue… it would be nice to see the grid stretching out, the mask, so we know how hard the mask is working to
//!   keep the gaze model correct"): a very dark blue at the top into a very dark green at the bottom; over it two
//!   grids. Blue, barely there: the gaze model's own grid, where its points fall before any correction. Green, quiet:
//!   the same grid moved by the calibration's correction for where he sits now (`CalibrationDot::warp`), so the gap
//!   between them is how hard the correction works. When a dot lands and the map changes, the green grid moves to
//!   the new map over `WARP_MOVE_S`; otherwise nothing moves. Without a correction it lies on the blue one.
//! - Each sector's error (the run puts its dots where the calibration is worst, `gaze::guided`): a small figure in
//!   each of the 3×3 sectors' top-left corner (the bottom-left when the dot is near), white and faint once the sector
//!   is under the target, amber while it is above. A sector with nothing measured shows nothing.
//! - Esc stops the run: the app saves what it took in. Clicks land on the overlay and go nowhere.
//! - Left out of every capture: `sharingType` none, and its title is in `screen::EXCLUDED_WINDOW_TITLES` (the window
//!   exists from launch, ordered out). Taken down (`apply(None)`) when the sequence finishes, is cancelled, or the camera
//!   stops: nothing stays drawn, nothing runs while it is down.
//! - Over full-screen apps and Heimdall's island: it joins the overlay space each time it is shown, for the reason
//!   given in `gaze_marker`, and stays the window made at launch.
use std::cell::RefCell;
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, MainThreadOnly};
use objc2_app_kit::{NSBackingStoreType, NSColor, NSEvent, NSFont, NSPanel, NSScreen, NSScreenSaverWindowLevel, NSTextField, NSView, NSWindowAnimationBehavior, NSWindowSharingType, NSWindowStyleMask};
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGColor, CGMutablePath, CGPath};
use objc2_foundation::{MainThreadMarker, NSArray, NSNumber, NSPoint, NSRect, NSSize, NSString};
use objc2_quartz_core::{CABasicAnimation, CAGradientLayer, CALayer, CAMediaTiming, CAMediaTimingFunction, CAShapeLayer, CATransaction};

use crate::mac::util::overlay_behavior;
use crate::model::{CalibrationDot, CALIBRATION_SECTORS, CALIBRATION_SECTOR_COLUMNS};

/// The window's title: Heimdall's screen capture leaves it out (`screen::EXCLUDED_WINDOW_TITLES`).
pub const WINDOW_TITLE: &str = crate::GAZE_CALIBRATION_WINDOW_TITLE;
/// The ground: opaque (a steady picture for the camera and for his eyes), a very dark blue at the top into a very dark
/// green at the bottom (1 Dec: "a little more than just black: a very dark green and maybe blue"); `BACKGROUND` is
/// their middle, the window's own fill.
pub(crate) const GROUND_TOP: (f64, f64, f64) = (0.027, 0.047, 0.078);
pub(crate) const GROUND_BOTTOM: (f64, f64, f64) = (0.020, 0.071, 0.055);
pub(crate) const BACKGROUND: (f64, f64, f64) = (0.0235, 0.059, 0.0665);
/// The grids: lines `width / GRID_COLUMNS` apart each way through the display's centre, reaching `GRID_OVERSCAN` of
/// the display past each edge (a correction that shrinks the model's points still fills the screen), this thick.
pub(crate) const GRID_COLUMNS: f64 = 12.0;
pub(crate) const GRID_OVERSCAN: f64 = 0.5;
pub(crate) const GRID_LINE: f64 = 1.0;
/// The gaze model's own grid: blue, barely there.
pub(crate) const RAW_GRID: (f64, f64, f64) = (0.35, 0.58, 1.0);
pub(crate) const RAW_GRID_ALPHA: f64 = 0.10;
/// The corrected grid: green, quiet.
pub(crate) const WARP_GRID: (f64, f64, f64) = (0.30, 0.86, 0.58);
pub(crate) const WARP_GRID_ALPHA: f64 = 0.16;
/// The corrected grid moves to a new map over this long when a dot lands; then nothing moves.
pub(crate) const WARP_MOVE_S: f64 = 0.6;
/// The sectors' figures: monospaced digits at this size, this far in from the sector's corner; white at
/// `SECTOR_ALPHA` once under the target, amber at `SECTOR_OVER_ALPHA` while above; moved to the sector's bottom-left
/// corner when the dot is within `SECTOR_AVOID` of the figure.
pub(crate) const SECTOR_SIZE: f64 = 11.0;
pub(crate) const SECTOR_INSET: f64 = 16.0;
pub(crate) const SECTOR_ALPHA: f64 = 0.30;
pub(crate) const SECTOR_OVER: (f64, f64, f64) = (1.0, 0.72, 0.40);
pub(crate) const SECTOR_OVER_ALPHA: f64 = 0.50;
pub(crate) const SECTOR_AVOID: f64 = 56.0;
/// The disc's radius when a dot appears, and the share of it left when the dot's time is over.
pub(crate) const DISC: f64 = 16.0;
pub(crate) const END_SCALE: f64 = 0.3;
/// The fixed white centre's radius.
pub(crate) const CENTRE: f64 = 2.5;
/// Heimdall's blue (`#0A84FF`).
pub(crate) const BLUE: (f64, f64, f64) = (10.0 / 255.0, 132.0 / 255.0, 1.0);
/// His live gaze: a ring this wide, this thick, white at this opacity (no fill: the dot shows through).
pub(crate) const LOOK_RADIUS: f64 = 9.0;
pub(crate) const LOOK_LINE: f64 = 1.5;
pub(crate) const LOOK_ALPHA: f64 = 0.55;
/// The running figure: monospaced digits at this size and weight, white at this opacity, this far from the bottom
/// (or top) edge; it moves to the top when the dot is within `FIGURE_AVOID` of it.
pub(crate) const FIGURE_SIZE: f64 = 13.0;
pub(crate) const FIGURE_ALPHA: f64 = 0.42;
pub(crate) const FIGURE_MARGIN: f64 = 28.0;
pub(crate) const FIGURE_AVOID: f64 = 160.0;
/// A skipped dot's mark: a ring the disc's size, this thick, white at this opacity, fading to nothing over this long.
pub(crate) const SKIP_LINE: f64 = 1.0;
pub(crate) const SKIP_ALPHA: f64 = 0.28;
pub(crate) const SKIP_FADE_S: f64 = 1.2;
const KEY_ESCAPE: u16 = 53;

/// The figure's text: tenths of a degree as "2.9°".
pub(crate) fn figure_text(tenths: u32) -> String {
    format!("{}.{}°", tenths / 10, tenths % 10)
}
/// The figure's font (monospaced digits, so it does not jitter as it changes).
pub(crate) fn figure_font() -> Retained<NSFont> {
    NSFont::monospacedDigitSystemFontOfSize_weight(FIGURE_SIZE, unsafe { objc2_app_kit::NSFontWeightMedium })
}
/// The figure's frame origin in the view (bottom-left origin) for text `size` in a `view` (w, h), the dot at `dot`:
/// centred, `FIGURE_MARGIN` above the bottom, or below the top when the dot is near the bottom place.
pub(crate) fn figure_origin(view: (f64, f64), size: (f64, f64), dot: (f64, f64)) -> (f64, f64) {
    let x = ((view.0 - size.0) / 2.0).round();
    let bottom = FIGURE_MARGIN;
    let near = ((dot.0 - view.0 / 2.0).powi(2) + (dot.1 - (bottom + size.1 / 2.0)).powi(2)).sqrt() < FIGURE_AVOID;
    (x, if near { (view.1 - FIGURE_MARGIN - size.1).round() } else { bottom })
}
/// A live gaze point (global points) in the view of `dot`'s display, `None` off that display.
pub(crate) fn look_in_view(dot: &CalibrationDot, [gx, gy]: [i32; 2]) -> Option<(f64, f64)> {
    let [x, y, w, h] = dot.frame.map(f64::from);
    let (gx, gy) = (gx as f64, gy as f64);
    (gx >= x && gx < x + w && gy >= y && gy < y + h).then(|| (gx - x, (y + h) - gy))
}

/// A skipped dot's place in the view of `dot`'s display (bottom-left origin), `None` when there is none or it is off
/// that display.
pub(crate) fn skipped_in_view(dot: &CalibrationDot) -> Option<(f64, f64)> {
    dot.skipped.and_then(|p| look_in_view(dot, p))
}
/// The skipped mark's opacity `elapsed_ms` after the next dot appeared: `SKIP_ALPHA`, falling linearly to 0.
pub(crate) fn skip_alpha(elapsed_ms: u64) -> f64 {
    SKIP_ALPHA * (1.0 - elapsed_ms as f64 / (SKIP_FADE_S * 1000.0)).clamp(0.0, 1.0)
}

/// The grid's lines in the model's own fractions of the display: the columns' u, the rows' v (`GRID_COLUMNS`,
/// `GRID_OVERSCAN`), and the span each line runs over (u's then v's).
pub(crate) fn grid_fractions(view: (f64, f64)) -> (Vec<f64>, Vec<f64>) {
    let (w, h) = view;
    let du = 1.0 / GRID_COLUMNS;
    let dv = du * w / h.max(1.0);
    let reach = 0.5 + GRID_OVERSCAN;
    let n = (reach / du).ceil() as i32;
    let m = (reach / dv).ceil() as i32;
    ((-n..=n).map(|k| 0.5 + k as f64 * du).collect(), (-m..=m).map(|k| 0.5 + k as f64 * dv).collect())
}
/// The grid's segments in the view (bottom-left origin) for a `view` (w, h): each column then each row, end to end.
/// `warp` (view points: where the model's (0, 0), (1, 0) and (0, 1) land) moves every point by the correction;
/// `None` is the model's own grid. The count never depends on the warp, so one path animates into the other.
pub(crate) fn grid_segments(view: (f64, f64), warp: Option<[[f64; 2]; 3]>) -> Vec<[(f64, f64); 2]> {
    let (w, h) = view;
    let [o, a, b] = warp.unwrap_or([[0.0, h], [w, h], [0.0, 0.0]]);
    let at = |u: f64, v: f64| (o[0] + u * (a[0] - o[0]) + v * (b[0] - o[0]), o[1] + u * (a[1] - o[1]) + v * (b[1] - o[1]));
    let (us, vs) = grid_fractions(view);
    let (u0, u1) = (us[0], us[us.len() - 1]);
    let (v0, v1) = (vs[0], vs[vs.len() - 1]);
    us.iter().map(|&u| [at(u, v0), at(u, v1)]).chain(vs.iter().map(|&v| [at(u0, v), at(u1, v)])).collect()
}
/// The dot's correction in the view of its display (bottom-left origin), `None` when it has none.
pub(crate) fn warp_in_view(dot: &CalibrationDot) -> Option<[[f64; 2]; 3]> {
    let [x, y, _, h] = dot.frame.map(f64::from);
    dot.warp.map(|w| w.map(|[gx, gy]| [gx as f64 - x, (y + h) - gy as f64]))
}
/// A sector's figure: its colour and opacity (`SECTOR_OVER` above the target, else white).
pub(crate) fn sector_colour(tenths: u32, target_tenths: u32) -> ((f64, f64, f64), f64) {
    if tenths > target_tenths {
        (SECTOR_OVER, SECTOR_OVER_ALPHA)
    } else {
        ((1.0, 1.0, 1.0), SECTOR_ALPHA)
    }
}
/// A sector's figure's frame origin in a `view` (w, h; bottom-left origin) for text `size`, the dot at `dot`: the
/// sector's top-left corner, `SECTOR_INSET` in; its bottom-left when the dot is near the top-left place.
pub(crate) fn sector_origin(view: (f64, f64), sector: usize, size: (f64, f64), dot: (f64, f64)) -> (f64, f64) {
    let (w, h) = view;
    let rows = CALIBRATION_SECTORS / CALIBRATION_SECTOR_COLUMNS;
    let (sw, sh) = (w / CALIBRATION_SECTOR_COLUMNS as f64, h / rows as f64);
    let (col, row) = ((sector % CALIBRATION_SECTOR_COLUMNS) as f64, (sector / CALIBRATION_SECTOR_COLUMNS) as f64);
    let x = (col * sw + SECTOR_INSET).round();
    let top = h - row * sh;
    let y = (top - SECTOR_INSET - size.1).round();
    let near = ((dot.0 - (x + size.0 / 2.0)).powi(2) + (dot.1 - (y + size.1 / 2.0)).powi(2)).sqrt() < SECTOR_AVOID;
    (x, if near { (top - sh + SECTOR_INSET).round() } else { y })
}
/// The sectors' figures' font.
pub(crate) fn sector_font() -> Retained<NSFont> {
    NSFont::monospacedDigitSystemFontOfSize_weight(SECTOR_SIZE, unsafe { objc2_app_kit::NSFontWeightMedium })
}

/// The window's frame in AppKit's coordinates for a display frame in CoreGraphics' global points, with the main
/// display `main_height` points tall.
pub(crate) fn frame_for(display: [i32; 4], main_height: f64) -> NSRect {
    let [x, y, w, h] = display.map(f64::from);
    NSRect::new(NSPoint::new(x, main_height - (y + h)), NSSize::new(w, h))
}
/// The dot inside the window's view (bottom-left origin) for a dot in global points.
pub(crate) fn dot_in_view(dot: &CalibrationDot) -> (f64, f64) {
    let [x, y, _, h] = dot.frame.map(f64::from);
    (dot.x as f64 - x, (y + h) - dot.y as f64)
}
/// The disc's scale `elapsed` into a dot that stays `dwell` (both ms): 1 at the start, `END_SCALE` at the end.
pub(crate) fn disc_scale(elapsed_ms: u64, dwell_ms: u64) -> f64 {
    let t = if dwell_ms == 0 { 1.0 } else { (elapsed_ms as f64 / dwell_ms as f64).clamp(0.0, 1.0) };
    1.0 - (1.0 - END_SCALE) * t
}

struct State {
    panel: Retained<CalibrationPanel>,
    /// The view that takes Esc: the panel's first responder (review 20 Nov, Neon 1).
    view: Retained<CalibrationView>,
    root: Retained<CALayer>,
    disc: Retained<CALayer>,
    centre: Retained<CALayer>,
    /// His live gaze, and the running figure.
    look: Retained<CALayer>,
    figure: Retained<NSTextField>,
    /// A skipped dot's fading mark.
    skip: Retained<CALayer>,
    /// The ground, the model's own grid, the corrected grid, and the sectors' figures.
    ground: Retained<CAGradientLayer>,
    raw_grid: Retained<CAShapeLayer>,
    grid: Retained<CAShapeLayer>,
    sectors: Vec<Retained<NSTextField>>,
    /// The dot shown now (`None`: the overlay is down).
    shown: Option<CalibrationDot>,
    cancel: Rc<dyn Fn()>,
}
thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn as_object<T>(r: &T) -> &AnyObject {
    unsafe { &*(r as *const T as *const AnyObject) }
}
/// Segments as one path.
fn segments_path(segments: &[[(f64, f64); 2]]) -> CFRetained<CGMutablePath> {
    let p = CGMutablePath::new();
    let m = Some(&*p);
    let t = std::ptr::null();
    for [(x0, y0), (x1, y1)] in segments {
        unsafe {
            CGMutablePath::move_to_point(m, t, *x0, *y0);
            CGMutablePath::add_line_to_point(m, t, *x1, *y1);
        }
    }
    p
}
fn grid_layer((r, g, b): (f64, f64, f64), alpha: f64) -> Retained<CAShapeLayer> {
    let layer = CAShapeLayer::new();
    layer.setFillColor(None);
    layer.setStrokeColor(Some(&CGColor::new_srgb(r, g, b, alpha)));
    layer.setLineWidth(GRID_LINE);
    layer
}

fn circle(radius: f64, (r, g, b): (f64, f64, f64)) -> Retained<CALayer> {
    let layer = CALayer::new();
    layer.setBounds(CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(2.0 * radius, 2.0 * radius)));
    layer.setCornerRadius(radius);
    layer.setBackgroundColor(Some(&CGColor::new_srgb(r, g, b, 1.0)));
    layer
}

/// Creates the window at launch, ordered out and empty, so the capture filters find it before it is ever shown. `cancel`
/// is called on Esc.
pub(crate) fn install(cancel: Rc<dyn Fn()>, mtm: MainThreadMarker) {
    if STATE.with(|s| s.borrow().is_some()) {
        return;
    }
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(100.0, 100.0));
    let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
    let panel: Retained<CalibrationPanel> = unsafe { msg_send![CalibrationPanel::alloc(mtm), initWithContentRect: frame, styleMask: style, backing: NSBackingStoreType::Buffered, defer: false] };
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setTitle(&NSString::from_str(WINDOW_TITLE));
    // Never in a capture: the dots are for his eyes only.
    panel.setSharingType(NSWindowSharingType::None);
    // Above the menu bar, the Dock and Heimdall's own windows: the whole display is the calibration's.
    panel.setLevel(NSScreenSaverWindowLevel);
    panel.setOpaque(true);
    panel.setBackgroundColor(Some(&NSColor::colorWithSRGBRed_green_blue_alpha(BACKGROUND.0, BACKGROUND.1, BACKGROUND.2, 1.0)));
    panel.setHasShadow(false);
    panel.setHidesOnDeactivate(false);
    panel.setAnimationBehavior(NSWindowAnimationBehavior::None);
    panel.setCollectionBehavior(overlay_behavior());
    let view: Retained<CalibrationView> = unsafe { msg_send![CalibrationView::alloc(mtm), initWithFrame: frame] };
    view.setWantsLayer(true);
    let root = view.layer().expect("layer-backed");
    root.setBackgroundColor(Some(&CGColor::new_srgb(BACKGROUND.0, BACKGROUND.1, BACKGROUND.2, 1.0)));
    root.setMasksToBounds(true);
    // The ground: the layer's unit space starts at the bottom (green) and ends at the top (blue).
    let ground = CAGradientLayer::new();
    let bottom = CGColor::new_srgb(GROUND_BOTTOM.0, GROUND_BOTTOM.1, GROUND_BOTTOM.2, 1.0);
    let top = CGColor::new_srgb(GROUND_TOP.0, GROUND_TOP.1, GROUND_TOP.2, 1.0);
    let colours = NSArray::<AnyObject>::from_slice(&[as_object(&*bottom), as_object(&*top)]);
    unsafe { ground.setColors(Some(&colours)) };
    let raw_grid = grid_layer(RAW_GRID, RAW_GRID_ALPHA);
    let grid = grid_layer(WARP_GRID, WARP_GRID_ALPHA);
    root.addSublayer(&ground);
    root.addSublayer(&raw_grid);
    root.addSublayer(&grid);
    let disc = circle(DISC, BLUE);
    let centre = circle(CENTRE, (1.0, 1.0, 1.0));
    let look = CALayer::new();
    look.setBounds(CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(2.0 * LOOK_RADIUS, 2.0 * LOOK_RADIUS)));
    look.setCornerRadius(LOOK_RADIUS);
    look.setBorderWidth(LOOK_LINE);
    look.setBorderColor(Some(&CGColor::new_srgb(1.0, 1.0, 1.0, LOOK_ALPHA)));
    disc.setHidden(true);
    centre.setHidden(true);
    look.setHidden(true);
    let skip = CALayer::new();
    skip.setBounds(CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(2.0 * DISC, 2.0 * DISC)));
    skip.setCornerRadius(DISC);
    skip.setBorderWidth(SKIP_LINE);
    skip.setBorderColor(Some(&CGColor::new_srgb(1.0, 1.0, 1.0, 1.0)));
    skip.setOpacity(0.0);
    skip.setHidden(true);
    root.addSublayer(&skip);
    root.addSublayer(&disc);
    root.addSublayer(&centre);
    root.addSublayer(&look);
    let figure = NSTextField::labelWithString(&NSString::from_str(""), mtm);
    figure.setFont(Some(&figure_font()));
    figure.setTextColor(Some(&NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 1.0, 1.0, FIGURE_ALPHA)));
    figure.setHidden(true);
    view.addSubview(&figure);
    let sectors: Vec<Retained<NSTextField>> = (0..CALIBRATION_SECTORS)
        .map(|_| {
            let label = NSTextField::labelWithString(&NSString::from_str(""), mtm);
            label.setFont(Some(&sector_font()));
            label.setHidden(true);
            view.addSubview(&label);
            label
        })
        .collect();
    panel.setContentView(Some(&view));
    // The view takes the keyboard from the start: without this the panel itself stays first responder and an Esc
    // pressed before any click on the overlay goes nowhere (review 20 Nov, Neon 1).
    panel.setInitialFirstResponder(Some(&view));
    panel.makeFirstResponder(Some(&view));
    STATE.with(|s| *s.borrow_mut() = Some(State { panel, view, root: root.clone(), disc, centre, look, figure, skip, ground, raw_grid, grid, sectors, shown: None, cancel }));
}

/// Whether the overlay is on screen now (the renders' checks).
#[cfg_attr(not(feature = "lab"), allow(dead_code))]
pub(crate) fn visible() -> bool {
    STATE.with(|s| s.borrow().as_ref().is_some_and(|s| s.panel.isVisible()))
}
/// The window (checks read its properties).
#[cfg_attr(not(feature = "lab"), allow(dead_code))]
pub(crate) fn panel() -> Option<Retained<NSPanel>> {
    STATE.with(|s| s.borrow().as_ref().map(|s| Retained::into_super(s.panel.clone())))
}

/// Shows `dot` (the overlay over its display, taking the keyboard for Esc), or takes the overlay down with `None`.
pub(crate) fn apply(dot: Option<CalibrationDot>, mtm: MainThreadMarker) {
    let Some(dot) = dot else {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            let Some(s) = s.as_mut() else { return };
            s.shown = None;
            s.disc.removeAllAnimations();
            s.disc.setHidden(true);
            s.centre.setHidden(true);
            s.look.setHidden(true);
            s.figure.setHidden(true);
            s.skip.removeAllAnimations();
            s.skip.setHidden(true);
            s.grid.removeAllAnimations();
            for label in &s.sectors {
                label.setHidden(true);
            }
            if s.panel.isVisible() {
                s.panel.orderOut(None);
            }
        });
        return;
    };
    let screens = NSScreen::screens(mtm);
    let Some(main) = screens.iter().next() else { return };
    let frame = frame_for(dot.frame, main.frame().size.height);
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        let Some(s) = s.as_mut() else { return };
        let view = (frame.size.width, frame.size.height);
        let moved = s.shown.is_none_or(|d| d.frame != dot.frame);
        if moved {
            s.panel.setFrame_display(frame, false);
            s.root.setFrame(CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(view.0, view.1)));
        }
        let (x, y) = dot_in_view(&dot);
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        if moved {
            let whole = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(view.0, view.1));
            s.ground.setFrame(whole);
            s.raw_grid.setFrame(whole);
            s.grid.setFrame(whole);
            let raw = segments_path(&grid_segments(view, None));
            let p: &CGPath = &raw;
            s.raw_grid.setPath(Some(p));
        }
        // The corrected grid: set at once on a new display or the first dot; moved to a new map over `WARP_MOVE_S`
        // when a dot landed and the map changed (on the render server: nothing redraws here after it).
        let new_path = segments_path(&grid_segments(view, warp_in_view(&dot)));
        let new: &CGPath = &new_path;
        let changed = s.shown.is_none_or(|d| d.warp != dot.warp);
        if moved {
            s.grid.removeAllAnimations();
            s.grid.setPath(Some(new));
        } else if changed {
            let old = s.grid.path();
            s.grid.removeAllAnimations();
            s.grid.setPath(Some(new));
            if let Some(old) = old {
                let move_to = CABasicAnimation::animationWithKeyPath(Some(&NSString::from_str("path")));
                unsafe {
                    move_to.setFromValue(Some(as_object(&*old)));
                    move_to.setToValue(Some(as_object(new)));
                    move_to.setTimingFunction(Some(&CAMediaTimingFunction::functionWithName(objc2_quartz_core::kCAMediaTimingFunctionEaseInEaseOut)));
                }
                move_to.setDuration(WARP_MOVE_S);
                s.grid.addAnimation_forKey(&move_to, Some(&NSString::from_str("warp")));
            }
        }
        s.disc.setPosition(CGPoint::new(x, y));
        s.centre.setPosition(CGPoint::new(x, y));
        s.disc.setHidden(false);
        s.centre.setHidden(false);
        // The disc shrinks over the dot's time on the render server; nothing is redrawn here until the next dot.
        s.disc.removeAllAnimations();
        let shrink = CABasicAnimation::animationWithKeyPath(Some(&NSString::from_str("transform.scale")));
        unsafe {
            shrink.setFromValue(Some(&NSNumber::new_f64(1.0)));
            shrink.setToValue(Some(&NSNumber::new_f64(END_SCALE)));
        }
        shrink.setDuration(dot.dwell_ms as f64 / 1000.0);
        shrink.setFillMode(unsafe { objc2_quartz_core::kCAFillModeForwards });
        shrink.setRemovedOnCompletion(false);
        s.disc.addAnimation_forKey(&shrink, Some(&NSString::from_str("shrink")));
        // The dot before was skipped: its place fades out on the render server, then nothing draws.
        s.skip.removeAllAnimations();
        match skipped_in_view(&dot) {
            Some((sx, sy)) => {
                s.skip.setPosition(CGPoint::new(sx, sy));
                s.skip.setHidden(false);
                let fade = CABasicAnimation::animationWithKeyPath(Some(&NSString::from_str("opacity")));
                unsafe {
                    fade.setFromValue(Some(&NSNumber::new_f64(SKIP_ALPHA)));
                    fade.setToValue(Some(&NSNumber::new_f64(0.0)));
                }
                fade.setDuration(SKIP_FADE_S);
                fade.setFillMode(unsafe { objc2_quartz_core::kCAFillModeForwards });
                fade.setRemovedOnCompletion(false);
                s.skip.addAnimation_forKey(&fade, Some(&NSString::from_str("fade")));
            }
            None => s.skip.setHidden(true),
        }
        CATransaction::commit();
        // The running figure, once a dot was measured; moved out of the dot's way.
        match dot.figure_tenths {
            Some(tenths) => {
                s.figure.setStringValue(&NSString::from_str(&figure_text(tenths)));
                s.figure.sizeToFit();
                let size = s.figure.frame().size;
                let (fx, fy) = figure_origin((frame.size.width, frame.size.height), (size.width, size.height), (x, y));
                s.figure.setFrameOrigin(NSPoint::new(fx, fy));
                s.figure.setHidden(false);
            }
            None => s.figure.setHidden(true),
        }
        // Each sector's error: faint white under the target, amber above, nothing where none was measured.
        for (i, label) in s.sectors.iter().enumerate() {
            match dot.sectors[i] {
                Some(tenths) => {
                    let ((r, g, b), a) = sector_colour(tenths, dot.target_tenths);
                    label.setTextColor(Some(&NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, a)));
                    label.setStringValue(&NSString::from_str(&figure_text(tenths)));
                    label.sizeToFit();
                    let size = label.frame().size;
                    let (lx, ly) = sector_origin(view, i, (size.width, size.height), (x, y));
                    label.setFrameOrigin(NSPoint::new(lx, ly));
                    label.setHidden(false);
                }
                None => label.setHidden(true),
            }
        }
        if moved {
            s.look.setHidden(true);
        }
        s.shown = Some(dot);
        if !s.panel.isVisible() {
            s.panel.orderFrontRegardless();
            // Before it takes the keyboard (the module's note).
            crate::mac::overlay_space::join(&s.panel, WINDOW_TITLE);
            s.panel.makeFirstResponder(Some(&s.view));
            // Checks show it at alpha 0: never Toby's keyboard.
            if s.panel.alphaValue() > 0.0 {
                s.panel.makeKeyWindow();
            }
        }
    });
}

/// His live gaze on the overlay (whole global points), or `None` to hide the ring. Nothing happens while the overlay
/// is down, or for a point off its display.
pub(crate) fn look(at: Option<[i32; 2]>) {
    STATE.with(|s| {
        let s = s.borrow();
        let Some(s) = s.as_ref() else { return };
        let Some(dot) = s.shown else { return };
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        match at.and_then(|p| look_in_view(&dot, p)) {
            Some((x, y)) => {
                s.look.setPosition(CGPoint::new(x, y));
                s.look.setHidden(false);
            }
            None => s.look.setHidden(true),
        }
        CATransaction::commit();
    });
}

/// The renders' check (review 20 Nov, Neon 1): an Esc key-down sent to the window while a dot is up reaches the
/// cancel, with the panel never shown. `responder_is_view` false first makes the panel itself the first responder (the
/// state before the fix). Returns whether the cancel ran.
#[cfg(feature = "lab")]
pub(crate) fn escape_cancels(responder_is_view: bool) -> bool {
    let Some(panel) = STATE.with(|s| s.borrow().as_ref().map(|s| s.panel.clone())) else { return false };
    let view = STATE.with(|s| s.borrow().as_ref().map(|s| s.view.clone())).expect("installed");
    if responder_is_view {
        panel.makeFirstResponder(Some(&view));
    } else {
        panel.makeFirstResponder(None);
    }
    let ran = std::rc::Rc::new(std::cell::Cell::new(false));
    let (old, armed) = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let s = s.as_mut().expect("installed");
        let r = ran.clone();
        let old = std::mem::replace(&mut s.cancel, std::rc::Rc::new(move || r.set(true)));
        let armed = s.shown.replace(CalibrationDot { frame: [0, 0, 100, 100], x: 50, y: 50, index: 0, count: 9, dwell_ms: 2000, ..Default::default() });
        (old, armed)
    });
    let esc = NSString::from_str("\u{1b}");
    let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        objc2_app_kit::NSEventType::KeyDown,
        NSPoint::new(0.0, 0.0),
        objc2_app_kit::NSEventModifierFlags::empty(),
        0.0,
        panel.windowNumber(),
        None,
        &esc,
        &esc,
        false,
        KEY_ESCAPE,
    )
    .expect("a key event");
    panel.sendEvent(&event);
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        let s = s.as_mut().expect("installed");
        s.cancel = old;
        s.shown = armed;
    });
    panel.makeFirstResponder(Some(&view));
    ran.get()
}

fn cancel() {
    let cancel = STATE.with(|s| s.borrow().as_ref().filter(|s| s.shown.is_some()).map(|s| s.cancel.clone()));
    if let Some(cancel) = cancel {
        cancel();
    }
}

define_class!(
    /// A borderless panel that can become key without activating the app, so Esc reaches it.
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[name = "HeimdallGazeCalibrationPanel"]
    pub(crate) struct CalibrationPanel;

    impl CalibrationPanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            true
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main(&self) -> bool {
            false
        }

        #[unsafe(method(cancelOperation:))]
        fn cancel_operation(&self, _sender: Option<&objc2::runtime::AnyObject>) {
            cancel();
        }

        /// Esc that reaches the panel itself (its view lost the first responder) cancels too.
        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if event.keyCode() == KEY_ESCAPE {
                cancel();
            }
        }
    }
);

define_class!(
    /// The overlay's view: takes the keyboard (Esc cancels) and every click (they go nowhere).
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "HeimdallGazeCalibrationView"]
    pub(crate) struct CalibrationView;

    impl CalibrationView {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if event.keyCode() == KEY_ESCAPE {
                cancel();
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _event: &NSEvent) {}

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, _event: &NSEvent) {}
    }
);

#[cfg(test)]
mod tests {
    use super::*;

    fn dot(index: usize) -> CalibrationDot {
        CalibrationDot { frame: [1728, -200, 2560, 1440], x: 1728 + 256, y: -200 + 1296, index, count: 9, dwell_ms: 2000, ..Default::default() }
    }

    #[test]
    fn the_overlay_covers_the_display_and_places_the_dot_in_it() {
        // The external display above-right of a 1117 pt main display: AppKit's bottom-left frame.
        let f = frame_for(dot(6).frame, 1117.0);
        assert_eq!((f.origin.x, f.origin.y, f.size.width, f.size.height), (1728.0, 1117.0 - (-200.0 + 1440.0), 2560.0, 1440.0));
        let (x, y) = dot_in_view(&dot(6));
        assert!((x - 256.0).abs() < 1e-9 && (y - 144.0).abs() < 1e-9, "the bottom-left dot, 10% in: {x} {y}");
    }

    #[test]
    fn the_disc_shrinks_from_full_to_its_end_over_the_dot() {
        assert_eq!(disc_scale(0, 2000), 1.0);
        assert!((disc_scale(1000, 2000) - 0.65).abs() < 1e-9);
        assert!((disc_scale(2000, 2000) - END_SCALE).abs() < 1e-12);
        assert!((disc_scale(9000, 2000) - END_SCALE).abs() < 1e-12, "never below its end");
        assert!(DISC * END_SCALE > CENTRE, "the white centre stays inside the disc to the end");
    }

    /// 22 Nov ("see in real time like how close are we"): the figure reads in degrees and keeps out of the dot's way;
    /// his gaze lands in the display's own view and nowhere off it.
    #[test]
    fn the_figure_and_his_gaze_are_placed_out_of_the_dots_way() {
        assert_eq!(figure_text(29), "2.9°");
        assert_eq!(figure_text(120), "12.0°");
        assert_eq!(figure_text(4), "0.4°");
        let view = (1728.0, 1117.0);
        let size = (34.0, 16.0);
        let (x, y) = figure_origin(view, size, (172.8, 1005.3));
        assert_eq!((x, y), (847.0, FIGURE_MARGIN), "the bottom centre while the dot is elsewhere");
        let (_, y) = figure_origin(view, size, (864.0, 40.0));
        assert_eq!(y, 1117.0 - FIGURE_MARGIN - 16.0, "the top when the dot is at the bottom centre");
        let d = dot(0);
        assert_eq!(look_in_view(&d, [1728 + 100, -200 + 40]), Some((100.0, 1400.0)));
        assert_eq!(look_in_view(&d, [500, 500]), None, "another display: no ring");
    }

    /// 22 Nov evening: a skipped dot is marked faintly where it was as the next appears, and the mark fades to nothing.
    #[test]
    fn a_skipped_dot_is_marked_where_it_was_and_fades() {
        let mut d = dot(12);
        assert_eq!(skipped_in_view(&d), None, "no dot skipped: no mark");
        d.skipped = Some([1728 + 256, -200 + 144]);
        assert_eq!(skipped_in_view(&d), Some((256.0, 1296.0)));
        d.skipped = Some([100, 100]);
        assert_eq!(skipped_in_view(&d), None, "off this display: no mark");
        assert_eq!(skip_alpha(0), SKIP_ALPHA);
        assert!((skip_alpha(600) - SKIP_ALPHA / 2.0).abs() < 1e-12);
        assert_eq!(skip_alpha(5000), 0.0, "gone after its fade");
        assert!(SKIP_ALPHA < LOOK_ALPHA, "quieter than his gaze's ring");
    }

    /// Toby, 1 Dec 22:58: "see the grid stretching out, the mask". The corrected grid follows the map: with no
    /// correction it lies on the model's own grid; a correction that doubles the width doubles the columns' spacing
    /// about its centre and moves rows not at all; its segment count never changes (one path animates into the next).
    #[test]
    fn the_grid_warp_follows_the_map() {
        let view = (1728.0, 1117.0);
        let raw = grid_segments(view, None);
        assert_eq!(raw, grid_segments(view, Some([[0.0, 1117.0], [1728.0, 1117.0], [0.0, 0.0]])), "the identity is the model's own grid");
        let (us, vs) = grid_fractions(view);
        assert_eq!(raw.len(), us.len() + vs.len());
        assert!(us.contains(&0.5) && vs.contains(&0.5), "lines through the centre");
        assert!(us[0] <= -GRID_OVERSCAN + 1e-9 && *us.last().unwrap() >= 1.0 + GRID_OVERSCAN - 1e-9, "past both edges: {us:?}");
        // The columns are 144 pt apart and so are the rows (square cells).
        assert!((raw[1][0].0 - raw[0][0].0 - 144.0).abs() < 1e-9);
        let rows = &raw[us.len()..];
        assert!(((rows[1][0].1 - rows[0][0].1).abs() - 144.0).abs() < 1e-9);
        // Twice as wide about the centre (the model reached only half the width).
        let wide = grid_segments(view, Some([[-864.0, 1117.0], [2592.0, 1117.0], [-864.0, 0.0]]));
        assert_eq!(wide.len(), raw.len());
        for (w, r) in wide.iter().zip(&raw).take(us.len()) {
            let want = 864.0 + 2.0 * (r[0].0 - 864.0);
            assert!((w[0].0 - want).abs() < 1e-9 && (w[1].0 - want).abs() < 1e-9, "{w:?} vs {want}");
        }
        for (w, r) in wide.iter().zip(&raw).skip(us.len()) {
            assert!((w[0].1 - r[0].1).abs() < 1e-9, "rows stay: {w:?} {r:?}");
        }
        // The dot's correction (global points) lands in its own display's view, bottom-left origin.
        let mut d = dot(14);
        assert_eq!(warp_in_view(&d), None);
        d.warp = Some([[1728 - 100, -200 - 50], [1728 + 2660, -200 - 40], [1728 - 110, -200 + 1500]]);
        assert_eq!(warp_in_view(&d), Some([[-100.0, 1490.0], [2660.0, 1480.0], [-110.0, -60.0]]));
    }

    /// Each sector's figure sits in its own sector's top-left corner, out of the dot's way, amber above the target and
    /// faint white under it.
    #[test]
    fn each_sectors_error_sits_in_its_corner_coloured_by_the_target() {
        let view = (1728.0, 1117.0);
        let size = (28.0, 14.0);
        let far = (864.0, 558.0);
        assert_eq!(sector_origin(view, 0, size, far), (SECTOR_INSET, (1117.0 - SECTOR_INSET - 14.0f64).round()));
        let (x, y) = sector_origin(view, 5, size, far);
        assert_eq!((x, y), ((1152.0 + SECTOR_INSET).round(), (1117.0 * 2.0 / 3.0 - SECTOR_INSET - 14.0f64).round()), "middle row, right column");
        let (_, y8) = sector_origin(view, 8, size, far);
        assert!(y8 < 1117.0 / 3.0, "bottom row");
        // A corner dot on the top-left figure: the figure goes to the sector's bottom-left.
        let corner = (36.0, 1117.0 - 36.0);
        let (_, moved) = sector_origin(view, 0, size, corner);
        assert_eq!(moved, (1117.0 * 2.0 / 3.0 + SECTOR_INSET).round());
        assert_eq!(sector_colour(16, 15).0, SECTOR_OVER, "above target: amber");
        assert_eq!(sector_colour(15, 15), ((1.0, 1.0, 1.0), SECTOR_ALPHA), "at or under: faint white");
        assert!(SECTOR_ALPHA < FIGURE_ALPHA && WARP_GRID_ALPHA < SECTOR_ALPHA && RAW_GRID_ALPHA < WARP_GRID_ALPHA, "quieter than the running figure; the grids quieter still");
    }
}
