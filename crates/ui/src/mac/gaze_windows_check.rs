//! `heimdall-ui-demo --gaze-windows <dir>` (night 1122): the gaze dot and the calibration overlay are in the overlay
//! space each time they are shown. A window ordered out keeps a list of Spaces that can shrink (the notch's catcher,
//! bug note 2026-11-22T02-15-35; on 22 Nov both gaze windows were in `[4, 1058]` while the user was in 822). Alpha 0 and off every display, with the joins recorded: nothing is seen, takes the keyboard or reaches SkyLight.

use objc2_foundation::MainThreadMarker;

use super::island::checks::Checks;
use super::{gaze_calibration, gaze_marker, overlay_space};
use crate::{CalibrationDot, GazeMark};

const FAR: i32 = -60_000;

pub(crate) fn run(dir: &std::path::Path) -> Vec<String> {
    let mtm = MainThreadMarker::new().expect("checks run on the main thread");
    objc2_app_kit::NSApplication::sharedApplication(mtm).setActivationPolicy(objc2_app_kit::NSApplicationActivationPolicy::Prohibited);
    std::fs::create_dir_all(dir).ok();
    let mut c = Checks::new();

    gaze_marker::install(mtm);
    gaze_calibration::install(std::rc::Rc::new(|| {}), mtm);
    let (dot, overlay) = (gaze_marker::panel().expect("installed"), gaze_calibration::panel().expect("installed"));
    for panel in [&dot, &overlay] {
        panel.setAlphaValue(0.0);
        panel.setIgnoresMouseEvents(true);
    }
    // The numbers the recorder's filter was built from at launch.
    let (dot_number, overlay_number) = (dot.windowNumber() as i64, overlay.windowNumber() as i64);

    let mark = GazeMark { x: FAR, y: FAR, radius: 60 };
    let mut shown = true;
    let joins = overlay_space::recording(|| {
        for _ in 0..2 {
            gaze_marker::apply(true, Some(mark), mtm);
            gaze_marker::apply(true, Some(GazeMark { x: FAR + 5, ..mark }), mtm);
            shown &= dot.isVisible();
            gaze_marker::apply(true, None, mtm);
            shown &= !dot.isVisible();
        }
    });
    c.check(shown, "the dot comes and goes");
    c.check(joins == [dot_number; 2], &format!("the dot joins the overlay space each time it is shown, not as it moves (got {joins:?})"));

    let mut shown = true;
    let joins = overlay_space::recording(|| {
        for _ in 0..2 {
            for index in 0..2 {
                let at = CalibrationDot { frame: [FAR, FAR, 100, 100], x: FAR + 50, y: FAR + 50, index, count: 9, dwell_ms: 2000, figure_tenths: Some(29), ..Default::default() };
                gaze_calibration::apply(Some(at), mtm);
            }
            shown &= overlay.isVisible() && !overlay.isKeyWindow();
            gaze_calibration::apply(None, mtm);
            shown &= !overlay.isVisible();
        }
    });
    c.check(shown, "the calibration comes and goes, and at alpha 0 never takes the keyboard");
    c.check(joins == [overlay_number; 2], &format!("the calibration joins the overlay space each time it is shown (got {joins:?})"));

    let same = gaze_marker::panel().is_some_and(|p| p.windowNumber() as i64 == dot_number)
        && gaze_calibration::panel().is_some_and(|p| p.windowNumber() as i64 == overlay_number);
    c.check(same, "both keep the windows made at launch, the ones the recorder leaves out");
    std::fs::write(dir.join("gaze-windows-checks.txt"), &c.report).ok();
    c.failed
}
