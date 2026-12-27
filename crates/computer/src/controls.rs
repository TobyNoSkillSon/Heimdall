//! What hand motions do on the Mac (`docs/personal/hands-motions.md`): scroll the window under the pointer, switch
//! Space, and press what his gaze picks. Behind a trait: the app's tests drive fakes, and only `MacMotions` touches the
//! Mac. The pure parts are here.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Whether the one who asked still may act: not cancelled, actions still on. Asked again where the thing is really
/// done.
pub type Go = Arc<dyn Fn() -> bool + Send + Sync>;

/// `work`, done where it lands only if `go` still says so there.
pub fn gated(go: Go, work: impl FnOnce() + Send + 'static) -> impl FnOnce() + Send + 'static {
    move || {
        if go() {
            work();
        }
    }
}

/// Hands `work` to another thread by `queue` and says whether it was done. Not done by `wait`: it never is (a key must
/// not go out after the gesture was shown to fail).
pub fn queued(go: &Go, wait: Duration, queue: impl FnOnce(Box<dyn FnOnce() + Send>), work: impl FnOnce() -> bool + Send + 'static) -> bool {
    if !go() {
        return false;
    }
    let taken = Arc::new(AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::channel();
    let mine = taken.clone();
    queue(Box::new(gated(go.clone(), move || {
        if !mine.swap(true, Ordering::AcqRel) {
            let _ = tx.send(work());
        }
    })));
    match rx.recv_timeout(wait) {
        Ok(done) => done,
        // It began just now: its answer. Otherwise it is taken from it.
        Err(_) => taken.swap(true, Ordering::AcqRel) && rx.recv_timeout(wait).unwrap_or(false),
    }
}

/// A Space switch: toward his right is the Space on the right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toward {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// Posting events and reading other apps need Accessibility.
    Accessibility,
    Failed,
}

/// Something on screen his gaze picked to press: its frame in global points (top-left origin), what it is, and a
/// handle `press` knows it by.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub frame: [f64; 4],
    pub role: String,
    pub title: String,
    pub pid: i32,
    /// It has Accessibility's AXPress (always, for a picked target).
    pub pressable: bool,
    pub id: u64,
}

impl Target {
    pub fn centre(&self) -> [f64; 2] {
        [self.frame[0] + self.frame[2] / 2., self.frame[1] + self.frame[3] / 2.]
    }
}

/// How a target was pressed: Accessibility's AXPress, the only way (an element without it is never picked: a click
/// posted to an app can land in the wrong window, review of 22 Nov).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pressed {
    Press,
}

/// Every call may block a little (Accessibility, the event system); the app makes them on the hands' worker only.
pub trait Motions: Send + Sync {
    /// Scrolls the window under the pointer by `points`, positive moving the page up (scrolling down), as smooth pixel
    /// scroll-wheel events at the pointer's place. The pointer does not move.
    fn scroll(&self, points: f64, go: &Go) -> Result<(), Trouble>;
    /// Control-Left or Control-Right: macOS's "Move left/right a space".
    fn space(&self, toward: Toward, go: &Go) -> Result<(), Trouble>;
    /// The pressable thing nearest `at` within `radius` points (global points, top-left origin). Reads only.
    fn target(&self, at: [f64; 2], radius: f64) -> Result<Option<Target>, Trouble>;
    /// Presses what `target` found, if it is still there.
    fn press(&self, target: &Target, go: &Go) -> Result<Pressed, Trouble>;
    /// Unmutes a microphone by its Core Audio UID; false when it is away or would not.
    fn unmute_mic(&self, uid: &str) -> bool;
}

// ---- Scroll ----

/// One scroll event's pixel deltas for `points`: whole pixels, the remainder carried to the next.
pub fn scroll_pixels(points: f64, carry: &mut f64) -> i32 {
    let total = points + *carry;
    let whole = total.trunc();
    *carry = total - whole;
    // A scroll wheel's positive delta scrolls up (the page comes down): the page following his hand up is negative.
    -(whole as i32)
}

// ---- Space ----

/// The arrow key's virtual key code (kVK_LeftArrow, kVK_RightArrow).
pub fn arrow_key(toward: Toward) -> u16 {
    match toward {
        Toward::Left => 123,
        Toward::Right => 124,
    }
}
/// Control with the flags an arrow key carries (kCGEventFlagMaskControl | SecondaryFn | NumericPad): macOS's Space
/// shortcuts match the arrow keys' own flags.
pub const SPACE_FLAGS: u64 = 0x0004_0000 | 0x0080_0000 | 0x0020_0000;

// ---- Gaze target ----

/// The search circle: his gaze's 9-in-10 radius, at least `TARGET_MIN` and at most `TARGET_MAX` points. A gaze wider
/// than `TARGET_REFUSE` (uncalibrated, 500) is no aim at all.
pub const TARGET_MIN: f64 = 40.;
pub const TARGET_MAX: f64 = 160.;
pub const TARGET_REFUSE: f64 = 300.;
/// Parents climbed from the element under a point to something pressable (a link's text is in the link).
pub const CLIMB: usize = 6;

/// The search radius for a gaze whose 9-in-10 circle is `radius`, or `None` when it is too wide to aim with.
pub fn search_radius(radius: f64) -> Option<f64> {
    (radius.is_finite() && radius <= TARGET_REFUSE).then(|| radius.clamp(TARGET_MIN, TARGET_MAX))
}

/// Where Accessibility is asked: the centre, then 8 points at half the radius and 16 on it.
pub fn probe_points(at: [f64; 2], radius: f64) -> Vec<[f64; 2]> {
    let mut points = vec![at];
    for (ring, n) in [(0.5, 8), (1.0, 16)] {
        for k in 0..n {
            let a = std::f64::consts::TAU * k as f64 / n as f64;
            points.push([at[0] + radius * ring * a.cos(), at[1] + radius * ring * a.sin()]);
        }
    }
    points
}

/// Roles that are pressed (any other with AXPress counts too).
pub const PRESSABLE_ROLES: [&str; 11] =
    ["AXButton", "AXLink", "AXCheckBox", "AXRadioButton", "AXPopUpButton", "AXMenuButton", "AXMenuItem", "AXMenuBarItem", "AXTab", "AXDisclosureTriangle", "AXSegment"];
/// Climbing stops here: past them nothing is a control he looked at.
pub const STOP_ROLES: [&str; 4] = ["AXWindow", "AXApplication", "AXWebArea", "AXScrollArea"];

pub fn pressable(role: &str, actions: &[String]) -> bool {
    PRESSABLE_ROLES.contains(&role) || actions.iter().any(|a| a == "AXPress")
}

/// The whole search's time: an app that does not answer costs a pinch this, never the worker's hung limit (2 s).
pub const SEARCH_BUDGET: Duration = Duration::from_millis(300);
/// One Accessibility question to one app's element may take this long.
pub const AX_TIMEOUT: Duration = Duration::from_millis(100);

/// What asking at one point gave.
pub enum Probe<T> {
    Found(T),
    Nothing,
    /// An app did not answer in time: the search stops here.
    TimedOut,
}

/// Asks at each point in turn until the points run out, an app times out, or `budget` is spent.
pub fn search<T>(points: &[[f64; 2]], budget: Duration, mut probe: impl FnMut([f64; 2]) -> Probe<T>) -> Vec<T> {
    let began = std::time::Instant::now();
    let mut found = vec![];
    for &p in points {
        if began.elapsed() >= budget {
            return vec![];
        }
        match probe(p) {
            Probe::Found(t) => found.push(t),
            Probe::Nothing => {}
            Probe::TimedOut => return vec![],
        }
    }
    found
}

/// Distance from `p` to the rectangle `[x, y, w, h]`: zero inside.
pub fn distance_to(frame: [f64; 4], p: [f64; 2]) -> f64 {
    let dx = (frame[0] - p[0]).max(0.).max(p[0] - (frame[0] + frame[2]));
    let dy = (frame[1] - p[1]).max(0.).max(p[1] - (frame[1] + frame[3]));
    dx.hypot(dy)
}

/// A direct hit beats a nearby control. Snap across a gap only if exactly one candidate is in reach.
/// A nested button is more specific than its containing row. Overlapping peers are ambiguous.
pub fn best(frames: &[[f64; 4]], at: [f64; 2], radius: f64) -> Option<usize> {
    if !at.iter().all(|v| v.is_finite()) || !radius.is_finite() || radius < 0. { return None }
    let candidates: Vec<_> = frames.iter().enumerate()
        .filter(|(_, f)| f.iter().all(|v| v.is_finite()) && f[2] >= 1. && f[3] >= 1. && distance_to(**f, at) <= radius)
        .collect();
    if candidates.len() == 1 { return Some(candidates[0].0) }
    let direct: Vec<_> = candidates.into_iter().filter(|(_, f)| distance_to(**f, at) == 0.).collect();
    direct.iter().find(|(i, f)| direct.iter().all(|(j, outer)| i == j || (f != outer &&
        f[0] >= outer[0] && f[1] >= outer[1] && f[0]+f[2] <= outer[0]+outer[2] && f[1]+f[3] <= outer[1]+outer[3])))
        .map(|(i, _)| *i)
}

#[cfg(all(target_os = "macos", feature = "hand-bar"))]
#[path = "controls_mac.rs"]
mod imp;
#[cfg(all(target_os = "macos", feature = "hand-bar"))]
pub use imp::MacMotions;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hand_moving_up_scrolls_down_in_whole_pixels_with_nothing_lost() {
        let mut carry = 0.;
        let sent: Vec<i32> = [10.4, 10.4, 10.4, -3.].iter().map(|p| scroll_pixels(*p, &mut carry)).collect();
        assert_eq!(sent, [-10, -10, -11, 2], "the page follows the hand; 31.2 then -2.8 points");
        assert!((carry + 0.8).abs() < 1e-9, "{carry}");
    }

    #[test]
    fn spaces_are_controls_arrow_keys() {
        assert_eq!([arrow_key(Toward::Left), arrow_key(Toward::Right)], [123, 124]);
        assert_ne!(SPACE_FLAGS & 0x0004_0000, 0, "control");
    }

    #[test]
    fn the_search_follows_his_gaze_circle_and_refuses_an_uncalibrated_one() {
        assert_eq!(search_radius(96.), Some(96.), "his calibration of 22 Nov: 96 pt");
        assert_eq!(search_radius(10.), Some(TARGET_MIN));
        assert_eq!(search_radius(250.), Some(TARGET_MAX));
        assert_eq!(search_radius(500.), None, "not calibrated");
        assert_eq!(search_radius(f64::NAN), None);
        let points = probe_points([100., 100.], 80.);
        assert_eq!(points.len(), 25);
        assert!(points.iter().all(|p| (p[0] - 100.).hypot(p[1] - 100.) <= 80.0001));
    }

    #[test]
    fn the_search_stops_at_a_timeout_and_at_its_budget() {
        let points = probe_points([0., 0.], 80.);
        let mut asked = 0;
        let found = search(&points, SEARCH_BUDGET, |_| {
            asked += 1;
            if asked == 3 { Probe::TimedOut } else { Probe::Found(asked) }
        });
        assert_eq!((found, asked), (vec![], 3), "a partial search cannot establish an unambiguous target");
        let t = std::time::Instant::now();
        let found = search(&points, Duration::from_millis(60), |_| {
            std::thread::sleep(Duration::from_millis(25));
            Probe::<()>::Nothing
        });
        assert!(found.is_empty() && t.elapsed() < Duration::from_millis(120), "{:?}", t.elapsed());
    }

    #[test]
    fn the_nearest_pressable_wins_and_the_smaller_on_a_tie() {
        let at = [500., 300.];
        let subscribe = [470., 290., 90., 30.];
        let row = [0., 250., 1000., 120.];
        let far = [700., 300., 40., 40.];
        assert_eq!(best(&[row, subscribe, far], at, 100.), Some(1), "both contain it: the button, not the row");
        assert_eq!(best(&[far], at, 100.), None, "out of the circle");
        let near = [560., 280., 40., 40.];
        assert_eq!(best(&[near, [431., 280., 40., 40.]], at, 100.), None, "two snap targets");
        assert_eq!(best(&[subscribe, subscribe], at, 100.), None, "two controls at one point");
        assert_eq!(best(&[near], [f64::NAN, 300.], 100.), None);
        assert_eq!(best(&[far, near], at, 100.), Some(1));
        assert_eq!(best(&[[500., 300., 0., 0.]], at, 100.), None, "no size");
        assert!(pressable("AXLink", &[]) && pressable("AXGroup", &["AXPress".into()]) && !pressable("AXStaticText", &[]));
    }

    /// Re-review SF4 of the Hand Bar, kept: the queued key was posted after he switched off.
    #[test]
    fn handed_off_work_asks_again_where_it_lands() {
        use std::sync::atomic::AtomicUsize;
        let wait = Duration::from_millis(40);
        let on = Arc::new(AtomicBool::new(true));
        let o = on.clone();
        let go: Go = Arc::new(move || o.load(Ordering::Acquire));
        let done = Arc::new(AtomicUsize::new(0));
        let work = || {
            let d = done.clone();
            move || d.fetch_add(1, Ordering::AcqRel) < usize::MAX
        };
        assert!(queued(&go, wait, |job| job(), work()), "the thread is free");
        assert!(!queued(&go, wait, |job| {
            on.store(false, Ordering::Release);
            job();
        }, work()), "switched off while it waited");
        on.store(true, Ordering::Release);
        let mut late = None;
        assert!(!queued(&go, wait, |job| late = Some(job), work()), "the thread was busy");
        (late.unwrap())();
        assert_eq!(done.load(Ordering::Acquire), 1, "and it is never done late");
        assert!(!queued(&go, wait, |job| job(), || false), "no event could be made: not sent");
        on.store(false, Ordering::Release);
        assert!(!queued(&go, wait, |_| panic!("queued while off"), work()));
    }
}
