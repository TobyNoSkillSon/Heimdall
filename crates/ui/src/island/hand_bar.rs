//! Hand motions as the island shows them (`docs/personal/hands-motions.md`): the state the app sends, and the moments.
//! Platform-neutral; the island's `object` lays it out and nothing else draws it. The module keeps the Hand Bar's
//! name (its switch is still `hand_bar`).

/// Whether his left hand has the hands armed. The newest replaces any before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandBar {
    Off,
    /// His left hand is up: the raised hand rests in the ears. `watch`: watch-only, with the eye.
    Armed { watch: bool },
}

impl HandBar {
    /// The armed hand as ears: the raised hand, and the eye (watch-only) or the pointing hand (acting).
    pub(crate) fn ears(self) -> Option<(&'static str, &'static str)> {
        match self {
            HandBar::Off => None,
            HandBar::Armed { watch: true } => Some(("hand.raised.fill", "eye")),
            HandBar::Armed { watch: false } => Some(("hand.raised.fill", "hand.point.up.left.fill")),
        }
    }
}

/// A motion's result, shown for a moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandAction {
    SpaceLeft,
    SpaceRight,
    Clicked,
    /// Nothing pressable under his gaze.
    NoTarget,
    /// No gaze to aim with: the camera's gaze is not calibrated on this display, or not looking now.
    NoGaze,
    NeedsAccessibility,
    Unavailable,
    // Watch-only: what it would have done.
    WouldScrollUp,
    WouldScrollDown,
    WouldSpaceLeft,
    WouldSpaceRight,
    WouldClick,
}

impl HandAction {
    pub(crate) fn look(self) -> (&'static str, &'static str) {
        match self {
            HandAction::SpaceLeft => ("rectangle.lefthalf.inset.filled.arrow.left", "Space Left"),
            HandAction::SpaceRight => ("rectangle.righthalf.inset.filled.arrow.right", "Space Right"),
            HandAction::Clicked => ("hand.tap.fill", "Clicked"),
            HandAction::WouldScrollUp => ("eye", "Would Scroll Up"),
            HandAction::WouldScrollDown => ("eye", "Would Scroll Down"),
            HandAction::WouldSpaceLeft => ("eye", "Would Switch Left"),
            HandAction::WouldSpaceRight => ("eye", "Would Switch Right"),
            HandAction::WouldClick => ("eye", "Would Click"),
            // Outlined: filled, one colour swallows the exclamation mark.
            HandAction::NoTarget => ("scope", "Nothing to Click"),
            HandAction::NoGaze => ("exclamationmark.triangle", "Calibrate Gaze"),
            HandAction::NeedsAccessibility => ("exclamationmark.triangle", "Needs Accessibility"),
            HandAction::Unavailable => ("exclamationmark.triangle", "Unavailable"),
        }
    }
    pub(crate) fn trouble(self) -> bool {
        matches!(self, HandAction::NoGaze | HandAction::NeedsAccessibility | HandAction::Unavailable)
    }
}

/// What his gaze and pinch picked, drawn around it on the screen (`mac::hand_target`): global points, top-left origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HandTarget {
    /// x, y, width, height in whole points.
    pub frame: [i32; 4],
    /// Clicked: filled for a moment.
    pub pressed: bool,
    /// Watch-only: a white ring, never Heimdall's blue (nothing will be pressed).
    pub watch: bool,
}
