//! Seeing's input journal: pointer position, clicks, scrolls and the active window with its title, on the screen
//! recorder's clock (capture's mach host time), written to the archive's `input_events` (`heimdall_archive::input`).
//!
//! - It runs only while the screen is recorded: `ScreenCapture::start_recording` starts it and dropping the capture
//!   (Seeing off, Quit) stops it. Seeing off journals nothing.
//! - Never what is typed: the macOS monitors ask for mouse events only (`MOUSE_ONLY`), and no `Raw` or archive event
//!   can carry a key.
//! - Idle costs nothing: the journal thread blocks on its channel and wakes only for an event or a deadline it set
//!   itself (a held pointer sample, a scroll sum, a window check, a batch), never on a timer of its own.
//!
//! This file is the platform-free part (what to keep, when), so the rules are tested without a display; the event
//! monitors and window lookups are in `input_mac.rs`.
use heimdall_archive::input::{Event, Record, Window};

/// The pointer is kept at most once per slot: ten a second.
pub const POINTER_SLOT_NS: u64 = 100_000_000;
/// Scrolling is summed over at most this long into one record.
pub const SCROLL_SLOT_NS: u64 = 100_000_000;
/// A scroll after this long without one starts a burst: its target window is looked up again.
pub const SCROLL_BURST_GAP_NS: u64 = 500_000_000;
/// The active window is checked again this long after a click (a click raises or opens a window).
pub const CLICK_WINDOW_CHECK_NS: u64 = 300_000_000;
/// While input arrives, the active window is checked at most this often (a title changed by navigation or a tab).
pub const ACTIVE_CHECK_NS: u64 = 1_000_000_000;
/// A batch goes to the archive this long after its first record, or at `BATCH_MAX` records.
pub const BATCH_NS: u64 = 1_000_000_000;
pub const BATCH_MAX: usize = 256;

/// What the monitors hand the journal thread, stamped when macOS delivered it. Positions are global points with a
/// top-left origin. There is no key event here, by design.
#[derive(Clone, Debug, PartialEq)]
pub enum Raw {
    Move { host_ns: u64, wall_ns: u64, x: f64, y: f64, drag: bool },
    Down { host_ns: u64, wall_ns: u64, x: f64, y: f64, button: u8, clicks: u8 },
    Scroll { host_ns: u64, wall_ns: u64, x: f64, y: f64, dx: f64, dy: f64, precise: bool, momentum: bool },
    /// Another app became active (NSWorkspace's notification).
    Activated { host_ns: u64, wall_ns: u64 },
}

/// The window lookups the journal needs, behind a trait so tests stand in for macOS.
pub trait Probe {
    /// The display under a point.
    fn display(&mut self, x: f64, y: f64) -> Option<u32>;
    /// The frontmost window under a point (its app, number, title, frame).
    fn under(&mut self, x: f64, y: f64) -> Option<Window>;
    /// The active app's frontmost window.
    fn active(&mut self) -> Option<Window>;
}

/// The latest sample of a moving value, kept at most once per slot. The first sample of a slot is kept at once; later
/// ones in the same slot wait, the newest replacing the one before, and the one left when the slot ends is kept with
/// its own time (the pointer has been there since). A pointer at rest sends nothing, so nothing is kept.
#[derive(Debug)]
pub struct Coalescer<T> {
    slot_ns: u64,
    /// When the current slot began (the last kept sample, or the end of the slot a held one was kept at).
    slot_start: Option<u64>,
    held: Option<(u64, T)>,
}
impl<T: PartialEq + Clone> Coalescer<T> {
    pub fn new(slot_ns: u64) -> Self {
        Self { slot_ns, slot_start: None, held: None }
    }
    /// A new sample at `t`: kept now (returned) or held until the slot ends.
    pub fn offer(&mut self, t: u64, value: T) -> Option<(u64, T)> {
        match self.slot_start {
            Some(start) if t < start + self.slot_ns => {
                self.held = Some((t, value));
                None
            }
            _ => {
                self.held = None;
                self.slot_start = Some(t);
                Some((t, value))
            }
        }
    }
    /// When the held sample is due.
    pub fn deadline(&self) -> Option<u64> {
        self.held.as_ref().and(self.slot_start).map(|s| s + self.slot_ns)
    }
    /// The held sample once its slot is over at `now` (or at once with `force`); the next slot starts at the slot's end.
    pub fn due(&mut self, now: u64, force: bool) -> Option<(u64, T)> {
        let deadline = self.deadline()?;
        if !force && now < deadline {
            return None;
        }
        self.slot_start = Some(deadline);
        self.held.take()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Point {
    x: f64,
    y: f64,
    drag: bool,
}

/// Scrolling summed over one slot.
#[derive(Clone, Debug)]
struct ScrollSum {
    host_ns: u64,
    x: f64,
    y: f64,
    dx: f64,
    dy: f64,
    precise: bool,
    momentum: bool,
}

/// What the journal thread does with each event and deadline. Pure: time comes in as host nanoseconds, records go out
/// through `take_batch`, windows come from the `Probe`.
pub struct Journaler<P: Probe> {
    probe: P,
    /// The host-to-wall offset of the newest event, for records stamped at a deadline.
    wall_offset: i128,
    pointer: Coalescer<Point>,
    /// The last kept position (identical samples are dropped).
    last_point: Option<(f64, f64)>,
    scroll: Option<ScrollSum>,
    last_scroll_ns: Option<u64>,
    scroll_target: Option<Window>,
    active: Option<Window>,
    /// When the active window is to be checked next (`None`: nothing asks for it).
    check_at: Option<u64>,
    last_check: Option<u64>,
    batch: Vec<Record>,
    batch_since: Option<u64>,
}
impl<P: Probe> Journaler<P> {
    pub fn new(probe: P) -> Self {
        Self {
            probe,
            wall_offset: 0,
            pointer: Coalescer::new(POINTER_SLOT_NS),
            last_point: None,
            scroll: None,
            last_scroll_ns: None,
            scroll_target: None,
            active: None,
            check_at: None,
            last_check: None,
            batch: vec![],
            batch_since: None,
        }
    }
    /// The first active window, when the journal starts.
    pub fn start(&mut self, host_ns: u64, wall_ns: u64) {
        self.wall_offset = wall_ns as i128 - host_ns as i128;
        self.check_active(host_ns);
    }
    fn wall(&self, host_ns: u64) -> u64 {
        (host_ns as i128 + self.wall_offset).max(0) as u64
    }
    fn push(&mut self, host_ns: u64, event: Event) {
        self.batch_since.get_or_insert(host_ns);
        let wall_ns = self.wall(host_ns);
        self.batch.push(Record { host_ns, wall_ns, event });
    }
    fn keep_point(&mut self, t: u64, p: Point) {
        if self.last_point == Some((p.x, p.y)) {
            return;
        }
        self.last_point = Some((p.x, p.y));
        let display = self.probe.display(p.x, p.y);
        self.push(t, Event::Pointer { x: p.x, y: p.y, display, drag: p.drag });
    }
    fn flush_pointer(&mut self, now: u64, force: bool) {
        if let Some((t, p)) = self.pointer.due(now, force) {
            self.keep_point(t, p);
        }
    }
    fn flush_scroll(&mut self, now: u64, force: bool) {
        let Some(s) = self.scroll.as_ref() else { return };
        if !force && now < s.host_ns + SCROLL_SLOT_NS {
            return;
        }
        let s = self.scroll.take().expect("checked above");
        let display = self.probe.display(s.x, s.y);
        let target = self.scroll_target.clone();
        self.push(s.host_ns, Event::Scroll { x: s.x, y: s.y, display, dx: s.dx, dy: s.dy, precise: s.precise, momentum: s.momentum, target });
    }
    fn check_active(&mut self, now: u64) {
        self.check_at = None;
        self.last_check = Some(now);
        let Some(window) = self.probe.active() else { return };
        if self.active.as_ref().is_some_and(|a| a.same(&window)) {
            return;
        }
        self.active = Some(window.clone());
        self.push(now, Event::Window { window });
    }
    /// Asks for an active-window check at `at` (the earlier of two requests wins).
    fn want_check(&mut self, at: u64) {
        self.check_at = Some(self.check_at.map_or(at, |c| c.min(at)));
    }
    /// Input keeps the active window fresh: checked at most every `ACTIVE_CHECK_NS` while events arrive.
    fn input_seen(&mut self, now: u64) {
        let due = self.last_check.map_or(now, |l| l + ACTIVE_CHECK_NS);
        self.want_check(due.max(now));
    }

    pub fn handle(&mut self, raw: Raw) {
        match raw {
            Raw::Move { host_ns, wall_ns, x, y, drag } => {
                self.wall_offset = wall_ns as i128 - host_ns as i128;
                if let Some((t, p)) = self.pointer.offer(host_ns, Point { x, y, drag }) {
                    self.keep_point(t, p);
                }
                self.input_seen(host_ns);
            }
            Raw::Down { host_ns, wall_ns, x, y, button, clicks } => {
                self.wall_offset = wall_ns as i128 - host_ns as i128;
                // The pointer's way to the click comes first.
                self.flush_pointer(host_ns, true);
                self.flush_scroll(host_ns, true);
                let display = self.probe.display(x, y);
                let target = self.probe.under(x, y);
                self.push(host_ns, Event::Click { x, y, display, button, clicks, target });
                self.want_check(host_ns + CLICK_WINDOW_CHECK_NS);
            }
            Raw::Scroll { host_ns, wall_ns, x, y, dx, dy, precise, momentum } => {
                self.wall_offset = wall_ns as i128 - host_ns as i128;
                if self.scroll.as_ref().is_some_and(|s| host_ns >= s.host_ns + SCROLL_SLOT_NS) {
                    self.flush_scroll(host_ns, true);
                }
                if self.last_scroll_ns.is_none_or(|l| host_ns.saturating_sub(l) >= SCROLL_BURST_GAP_NS) {
                    self.scroll_target = self.probe.under(x, y);
                }
                self.last_scroll_ns = Some(host_ns);
                let s = self.scroll.get_or_insert(ScrollSum { host_ns, x, y, dx: 0., dy: 0., precise, momentum: false });
                s.dx += dx;
                s.dy += dy;
                s.precise &= precise;
                s.momentum |= momentum;
                self.input_seen(host_ns);
            }
            Raw::Activated { host_ns, wall_ns } => {
                self.wall_offset = wall_ns as i128 - host_ns as i128;
                self.check_active(host_ns);
            }
        }
    }

    /// The earliest moment something is due; `None` while nothing waits (the thread then blocks until an event).
    pub fn deadline(&self) -> Option<u64> {
        [
            self.pointer.deadline(),
            self.scroll.as_ref().map(|s| s.host_ns + SCROLL_SLOT_NS),
            self.check_at,
            self.batch_since.map(|b| b + BATCH_NS),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Does what is due at `now`.
    pub fn tick(&mut self, now: u64) {
        self.flush_pointer(now, false);
        self.flush_scroll(now, false);
        if self.check_at.is_some_and(|c| now >= c) {
            self.check_active(now);
        }
    }

    /// The records to write now: a batch a second old or full, or everything with `all` (the journal stopping, after
    /// `finish`).
    pub fn take_batch(&mut self, now: u64, all: bool) -> Vec<Record> {
        let due = all || self.batch.len() >= BATCH_MAX || self.batch_since.is_some_and(|b| now >= b + BATCH_NS);
        if !due || self.batch.is_empty() {
            return vec![];
        }
        self.batch_since = None;
        std::mem::take(&mut self.batch)
    }

    /// The journal stops: what is held is kept now.
    pub fn finish(&mut self, now: u64) {
        self.flush_pointer(now, true);
        self.flush_scroll(now, true);
        self.check_at = None;
    }
}

/// The journal thread's loop: events from `rx`, deadlines from the journaler, batches to `write`. Blocks while nothing
/// is due. Ends when `stop` is dropped (Seeing off, Quit) or every sender is gone: the events already handed over
/// (they happened while Seeing was on; the monitors stop handing any over first) are handled, and what it holds is
/// written.
pub fn run<P: Probe>(
    mut journal: Journaler<P>,
    rx: crossbeam_channel::Receiver<Raw>,
    stop: crossbeam_channel::Receiver<()>,
    now: impl Fn() -> (u64, u64),
    mut write: impl FnMut(Vec<Record>),
) {
    let (host, wall) = now();
    journal.start(host, wall);
    loop {
        // `Some(Some(raw))` an event, `Some(None)` a deadline, `None` the end.
        let next = match journal.deadline() {
            None => crossbeam_channel::select! {
                recv(rx) -> m => m.ok().map(Some),
                recv(stop) -> _ => None,
            },
            Some(d) => crossbeam_channel::select! {
                recv(rx) -> m => m.ok().map(Some),
                recv(stop) -> _ => None,
                default(std::time::Duration::from_nanos(d.saturating_sub(now().0))) => Some(None),
            },
        };
        match next {
            Some(Some(raw)) => journal.handle(raw),
            Some(None) => {}
            None => break,
        }
        let t = now().0;
        journal.tick(t);
        let batch = journal.take_batch(t, false);
        if !batch.is_empty() {
            write(batch);
        }
    }
    while let Ok(raw) = rx.try_recv() {
        journal.handle(raw);
    }
    let t = now().0;
    journal.finish(t);
    let batch = journal.take_batch(t, true);
    if !batch.is_empty() {
        write(batch);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const MS: u64 = 1_000_000;
    const WALL: u64 = 1_755_000_000_000_000_000;

    #[derive(Default)]
    struct Fake {
        active: Option<Window>,
        under_calls: usize,
        active_calls: usize,
    }
    impl Probe for &mut Fake {
        fn display(&mut self, _x: f64, _y: f64) -> Option<u32> {
            Some(1)
        }
        fn under(&mut self, _x: f64, _y: f64) -> Option<Window> {
            self.under_calls += 1;
            Some(Window { app: Some("com.example.target".into()), window_id: Some(9), title: "Target".into(), frame: None })
        }
        fn active(&mut self) -> Option<Window> {
            self.active_calls += 1;
            self.active.clone()
        }
    }
    fn win(title: &str) -> Window {
        Window { app: Some("com.apple.Safari".into()), window_id: Some(1), title: title.into(), frame: Some([0., 0., 100., 100.]) }
    }
    fn mv(t: u64, x: f64) -> Raw {
        Raw::Move { host_ns: t, wall_ns: WALL + t, x, y: 0., drag: false }
    }
    fn kinds(records: &[Record]) -> Vec<&'static str> {
        records.iter().map(|r| r.event.kind()).collect()
    }

    #[test]
    fn a_coalescer_keeps_at_most_one_sample_a_slot_and_the_last_one_where_it_stopped() {
        let mut c = Coalescer::new(100);
        assert_eq!(c.offer(0, 'a'), Some((0, 'a')));
        assert_eq!(c.offer(10, 'b'), None);
        assert_eq!(c.offer(20, 'c'), None);
        assert_eq!(c.deadline(), Some(100));
        assert_eq!(c.due(99, false), None);
        assert_eq!(c.due(100, false), Some((20, 'c')), "where it stopped, with its own time");
        assert_eq!(c.deadline(), None, "nothing held: nothing to wake for");
        assert_eq!(c.offer(150, 'd'), None, "the slot after the held one began at 100");
        assert_eq!(c.offer(250, 'e'), Some((250, 'e')));
    }

    #[test]
    fn pointer_moves_at_a_thousand_a_second_keep_at_most_ten_a_second() {
        let mut fake = Fake { active: Some(win("A")), ..Default::default() };
        let mut j = Journaler::new(&mut fake);
        j.start(0, WALL);
        let _ = j.take_batch(0, true);
        for i in 0..1000u64 {
            let t = i * MS;
            j.tick(t);
            j.handle(mv(t, i as f64));
        }
        j.finish(1000 * MS);
        let pointers: Vec<Record> = j.take_batch(1000 * MS, true).into_iter().filter(|r| r.event.kind() == "pointer").collect();
        assert!(pointers.len() <= 11 && pointers.len() >= 9, "{} pointer records for 1 s of movement", pointers.len());
        assert!(matches!(pointers.last().unwrap().event, Event::Pointer { x, .. } if x == 999.), "the resting place is kept");
        for r in &pointers {
            assert_eq!(r.wall_ns, WALL + r.host_ns, "on the recorder's clock, with its wall time");
        }
    }

    #[test]
    fn a_still_pointer_keeps_nothing_and_asks_for_no_wakeup() {
        let mut fake = Fake { active: Some(win("A")), ..Default::default() };
        let mut j = Journaler::new(&mut fake);
        j.start(0, WALL);
        let _ = j.take_batch(0, true);
        assert_eq!(j.deadline(), None, "idle: the thread blocks");
        j.handle(mv(10 * MS, 5.));
        j.handle(mv(20 * MS, 5.));
        let mut t = 20 * MS;
        while let Some(d) = j.deadline() {
            t = d;
            j.tick(t);
            let _ = j.take_batch(t, false);
        }
        assert!(t < 3_000 * MS, "every deadline ends: nothing polls");
        j.handle(mv(t + 500 * MS, 5.));
        j.finish(t + 600 * MS);
        assert!(j.take_batch(t, true).iter().all(|r| r.event.kind() != "pointer"), "the same place is not kept again");
    }

    #[test]
    fn a_click_keeps_its_target_after_the_way_there_and_checks_the_window_after() {
        let mut fake = Fake { active: Some(win("A")), ..Default::default() };
        {
            let mut j = Journaler::new(&mut fake);
            j.start(0, WALL);
            j.handle(mv(0, 1.));
            j.handle(mv(10 * MS, 2.));
            j.handle(Raw::Down { host_ns: 20 * MS, wall_ns: WALL + 20 * MS, x: 2., y: 0., button: 1, clicks: 2 });
            assert_eq!(j.deadline(), Some(20 * MS + CLICK_WINDOW_CHECK_NS).min(Some(BATCH_NS)));
            let batch = j.take_batch(0, true);
            assert_eq!(kinds(&batch), ["window", "pointer", "pointer", "click"]);
            match &batch[3].event {
                Event::Click { button, clicks, target, .. } => {
                    assert_eq!((*button, *clicks), (1, 2));
                    assert_eq!(target.as_ref().unwrap().title, "Target");
                }
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(fake.under_calls, 1);
    }

    #[test]
    fn the_active_window_is_kept_only_when_it_changes() {
        let mut fake = Fake { active: Some(win("A")), ..Default::default() };
        let mut j = Journaler::new(&mut fake);
        j.start(0, WALL);
        j.handle(Raw::Activated { host_ns: 1, wall_ns: WALL + 1 });
        assert_eq!(kinds(&j.take_batch(1, true)), ["window"], "the same window again is not a change");
        drop(j);
        fake.active = Some(win("B"));
        let mut j = Journaler::new(&mut fake);
        j.handle(Raw::Activated { host_ns: 2, wall_ns: WALL + 2 });
        let batch = j.take_batch(2, true);
        assert!(matches!(&batch[0].event, Event::Window { window } if window.title == "B"));
    }

    #[test]
    fn scrolling_is_summed_a_tenth_of_a_second_at_a_time_with_one_lookup_a_burst() {
        let mut fake = Fake { active: Some(win("A")), ..Default::default() };
        {
            let mut j = Journaler::new(&mut fake);
            j.start(0, WALL);
            let _ = j.take_batch(0, true);
            for i in 0..30u64 {
                let t = i * 10 * MS;
                j.tick(t);
                j.handle(Raw::Scroll { host_ns: t, wall_ns: WALL + t, x: 5., y: 5., dx: 0., dy: -1., precise: true, momentum: i > 20 });
            }
            j.finish(400 * MS);
            let scrolls = j.take_batch(400 * MS, true);
            let scrolls: Vec<_> = scrolls.iter().filter(|r| r.event.kind() == "scroll").collect();
            assert_eq!(scrolls.len(), 3, "300 ms of scrolling: three sums");
            let total: f64 = scrolls.iter().map(|r| if let Event::Scroll { dy, .. } = r.event { dy } else { 0. }).sum();
            assert_eq!(total, -30., "nothing lost in the sums");
            assert!(matches!(scrolls[2].event, Event::Scroll { momentum: true, .. }));
        }
        assert_eq!(fake.under_calls, 1, "one target lookup for the burst");
    }

    #[test]
    fn the_loop_writes_what_came_before_the_stop_and_what_it_holds() {
        let mut fake = Fake { active: Some(win("A")), ..Default::default() };
        let (tx, rx) = crossbeam_channel::unbounded();
        let (stop_tx, stop) = crossbeam_channel::bounded::<()>(0);
        let clock = std::sync::atomic::AtomicU64::new(0);
        tx.send(mv(0, 1.)).unwrap();
        tx.send(mv(MS, 2.)).unwrap();
        // Seeing goes off with both events still queued: they came before it, so they are kept.
        drop(stop_tx);
        let mut written = vec![];
        run(Journaler::new(&mut fake), rx, stop, || {
            let t = clock.fetch_add(MS, std::sync::atomic::Ordering::Relaxed);
            (t, WALL + t)
        }, |b| written.extend(b));
        assert_eq!(kinds(&written), ["window", "pointer", "pointer"], "the held sample is written at the stop");
    }
}
