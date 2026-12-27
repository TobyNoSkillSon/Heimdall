//! The open status menu above Heimdall's floating islands (bug note 2026-12-14T17-41-33: job islands covered the tall
//! menu's right edge).
//!
//! Islands live in a SkyLight space of their own at absolute level 100 (`overlay_space`, and the islands crate's
//! `OverlaySpace`), above every user Space, so no window level lifts a menu window over them: NSPopUpMenuWindowLevel is
//! compared only inside the user Space. While Heimdall's status menu tracks, each of its popup windows (the root and every
//! submenu) also joins one more space one level higher, and leaves it as soon as it hides. AppKit reuses popup windows
//! for unrelated menus, so a window never stays lifted past its own showing.
//!
//! The space is never trusted across openings: a display change or a wake can leave WindowServer without it while the
//! id stays cached. So it is made for an opening and destroyed when the menu closes; where SkyLight cannot destroy it,
//! it is kept and shown again at the next opening. Every showing of a window is checked (`CGSCopySpacesForWindows`);
//! a window found outside the space after joining it means the space was lost, and it is made again once with every
//! window of the open menu. A window shown again while still lifted is only checked, never added twice.
//!
//! Before the first window joins, the removal call is asked for (with no windows): without it a lifted popup window
//! would carry the next unrelated menu above the islands too, so the layer stays off and nothing is attached.
//!
//! SkyLight calls never activate the app, take key focus or move the window. A missing symbol or a failed step leaves
//! the menu where AppKit put it (under the islands, as before) and is logged once.

use super::overlay_space::{Conn, SkyLight, SpaceId, WindowId};

/// One above the islands' overlay space.
pub(crate) const LEVEL: i32 = super::overlay_space::LEVEL + 1;

pub(crate) struct Layer<S: SkyLight> {
    sky: S,
    space: Option<(Conn, SpaceId)>,
    off: bool,
    /// `CGSRemoveWindowsFromSpaces` answered (asked once, before any window joins).
    can_remove: bool,
    /// The space was shown (made or shown again) for the current opening.
    shown: bool,
    /// Windows in the space now, in lifting order.
    lifted: Vec<WindowId>,
    lines: Vec<String>,
}

enum Check {
    In,
    Unverified,
    Out,
}

impl<S: SkyLight> Layer<S> {
    pub(crate) fn new(sky: S) -> Self {
        Layer { sky, space: None, off: false, can_remove: false, shown: false, lifted: Vec::new(), lines: Vec::new() }
    }

    pub(crate) fn take_lines(&mut self) -> Vec<String> {
        std::mem::take(&mut self.lines)
    }

    #[cfg(test)]
    pub(crate) fn lifted(&self) -> &[WindowId] {
        &self.lifted
    }

    /// The space this opening uses: made when there is none, shown again once per opening when one was kept.
    fn ensure(&mut self) -> Option<(Conn, SpaceId)> {
        if self.off { return None }
        if let Some((conn, space)) = self.space {
            if !self.shown {
                self.sky.show(conn, space);
                self.shown = true;
            }
            return Some((conn, space));
        }
        if let Some(symbol) = self.sky.missing() {
            return self.fail(&format!("SkyLight has no {symbol}"));
        }
        let conn = self.sky.connection();
        if conn == 0 { return self.fail("no SkyLight connection") }
        let space = self.make(conn)?;
        if !self.can_remove {
            // Asked with no windows, before any joins: a window that cannot leave must never be attached.
            if !self.sky.remove(conn, &[], space) {
                self.discard();
                return self.fail("SkyLight has no CGSRemoveWindowsFromSpaces");
            }
            self.can_remove = true;
        }
        Some((conn, space))
    }

    /// create → level → show; `None` (and off) when no space was made.
    fn make(&mut self, conn: Conn) -> Option<SpaceId> {
        let space = self.sky.create(conn);
        if space == 0 {
            self.fail("CGSSpaceCreate made no space");
            return None;
        }
        self.sky.set_level(conn, space, LEVEL);
        self.sky.show(conn, space);
        self.space = Some((conn, space));
        self.shown = true;
        Some(space)
    }

    /// Hides and destroys the space (best effort). Kept, to be shown again at the next opening, when SkyLight cannot
    /// destroy it.
    fn discard(&mut self) {
        let Some((conn, space)) = self.space else { return };
        let _ = self.sky.hide(conn, space);
        if self.sky.destroy(conn, space) { self.space = None }
        self.shown = false;
    }

    fn fail(&mut self, why: &str) -> Option<(Conn, SpaceId)> {
        self.off = true;
        self.lines.push(format!("menu: status menu stays under the islands ({why})"));
        None
    }

    fn check(&mut self, conn: Conn, space: SpaceId, window: WindowId) -> Check {
        match self.sky.spaces_of(conn, window) {
            None => Check::Unverified,
            Some(spaces) if spaces.contains(&space) => Check::In,
            Some(_) => Check::Out,
        }
    }

    /// The status menu began tracking: a new opening. Windows a missed close left lifted leave first, and the kept
    /// space (if any) is shown again before the first window joins.
    pub(crate) fn opened(&mut self) {
        for w in self.lifted.clone() { self.lower(w); }
        self.shown = false;
    }

    /// A popup window of the open status menu was ordered in (again). Each showing is checked; a window still lifted
    /// is not added again unless it fell out of the space.
    pub(crate) fn lift(&mut self, window: WindowId) {
        if window <= 0 { return }
        let Some((conn, space)) = self.ensure() else { return };
        if self.lifted.contains(&window) {
            if !matches!(self.check(conn, space, window), Check::Out) { return }
        } else {
            self.lifted.push(window);
        }
        self.sky.add(conn, &[window], space);
        if !matches!(self.check(conn, space, window), Check::Out) { return }
        // Joined but not in it: the space was lost (display change, wake). Made again once, with every lifted window.
        let old = space;
        if self.sky.destroy(conn, old) { self.space = None }
        let Some(space) = self.make(conn) else {
            self.lifted.clear();
            return;
        };
        let windows = self.lifted.clone();
        self.sky.add(conn, &windows, space);
        if matches!(self.check(conn, space, window), Check::Out) {
            let _ = self.sky.remove(conn, &windows, space);
            self.lifted.clear();
            self.discard();
            self.fail(&format!("window {window} is not in space {space} after joining it"));
            return;
        }
        self.lines.push(format!("menu: lift space {old} was lost; made space {space} for {} window(s)", windows.len()));
    }

    /// The window hid: it leaves the space (AppKit may show it next for another menu).
    pub(crate) fn lower(&mut self, window: WindowId) {
        let Some(at) = self.lifted.iter().position(|w| *w == window) else { return };
        self.lifted.remove(at);
        let Some((conn, space)) = self.space else { return };
        if !self.sky.remove(conn, &[window], space) {
            // Without a way out, a lifted window would carry the next unrelated menu above the islands too: stop lifting.
            self.off = true;
            self.lines.push("menu: status menu stays under the islands (SkyLight has no CGSRemoveWindowsFromSpaces)".into());
        }
    }

    /// The status menu closed: every window it lifted leaves and the space goes, so no space id outlives the opening
    /// it was made for.
    pub(crate) fn lower_all(&mut self) {
        for w in self.lifted.clone() { self.lower(w); }
        self.discard();
    }
}

#[cfg(target_os = "macos")]
mod live {
    use super::super::overlay_space::real::Real;
    use super::Layer;
    use std::cell::RefCell;
    use std::io::Write;

    thread_local! {
        static LAYER: RefCell<Option<Layer<Real>>> = const { RefCell::new(None) };
    }

    /// `make`: load SkyLight on first use (a lift); anything else before any lift has nothing to do.
    fn with(make: bool, f: impl FnOnce(&mut Layer<Real>)) {
        let lines = LAYER.with(|l| {
            // Re-entry (a SkyLight call never calls back into AppKit, so this is only a guard): skip, never panic.
            let Ok(mut l) = l.try_borrow_mut() else { return Vec::new() };
            if l.is_none() && !make { return Vec::new() }
            let l = l.get_or_insert_with(|| Layer::new(Real::load()));
            f(l);
            l.take_lines()
        });
        for line in lines {
            let _ = std::io::stderr().lock().write_all(format!("{line}\n").as_bytes());
        }
    }

    /// The status menu began tracking (before its windows are ordered in).
    pub(crate) fn opened() {
        with(false, |l| l.opened());
    }

    pub(crate) fn lift(window: &objc2_app_kit::NSWindow) {
        let n = window.windowNumber() as super::WindowId;
        with(true, |l| l.lift(n));
    }

    pub(crate) fn lower(window: &objc2_app_kit::NSWindow) {
        let n = window.windowNumber() as super::WindowId;
        with(false, |l| l.lower(n));
    }

    pub(crate) fn lower_all() {
        with(false, |l| l.lower_all());
    }

    /// Whether `window` is in the lifted space now (lab checks; asks WindowServer, never the bookkeeping).
    #[cfg(feature = "lab")]
    pub(crate) fn is_lifted(window: &objc2_app_kit::NSWindow) -> Option<bool> {
        use super::super::overlay_space::SkyLight;
        let n = window.windowNumber() as super::WindowId;
        LAYER.with(|l| {
            let mut l = l.try_borrow_mut().ok()?;
            let l = l.as_mut()?;
            let (conn, space) = l.space?;
            Some(l.sky.spaces_of(conn, n)?.contains(&space))
        })
    }
}

#[cfg(target_os = "macos")]
pub(crate) use live::{lift, lower, lower_all, opened};
#[cfg(all(target_os = "macos", feature = "lab"))]
pub(crate) use live::is_lifted;

#[cfg(test)]
mod tests {
    use super::*;

    /// WindowServer as the layer sees it: spaces are numbered from 900, a lost space (display change, wake) keeps no
    /// windows, and each optional call can be missing.
    #[derive(Default)]
    struct Fake {
        missing: Option<&'static str>,
        no_remove: bool,
        no_destroy: bool,
        no_spaces_of: bool,
        made: u64,
        /// Spaces WindowServer no longer has.
        lost: Vec<SpaceId>,
        calls: Vec<String>,
        held: Vec<(WindowId, SpaceId)>,
    }

    impl Fake {
        fn lose(&mut self, space: SpaceId) {
            self.lost.push(space);
            self.held.retain(|(_, s)| *s != space);
        }
        fn windows_in(&self, space: SpaceId) -> Vec<WindowId> {
            self.held.iter().filter(|(_, s)| *s == space).map(|(w, _)| *w).collect()
        }
        fn count(&self, prefix: &str) -> usize {
            self.calls.iter().filter(|c| c.starts_with(prefix)).count()
        }
    }

    impl SkyLight for Fake {
        fn missing(&self) -> Option<&'static str> { self.missing }
        fn connection(&mut self) -> Conn { self.calls.push("connection".into()); 7 }
        fn create(&mut self, _: Conn) -> SpaceId {
            self.calls.push("create".into());
            self.made += 1;
            899 + self.made
        }
        fn set_level(&mut self, _: Conn, space: SpaceId, level: i32) { self.calls.push(format!("level {space} {level}")); }
        fn show(&mut self, _: Conn, space: SpaceId) { self.calls.push(format!("show {space}")); }
        fn add(&mut self, _: Conn, w: &[WindowId], space: SpaceId) {
            self.calls.push(format!("add {w:?} {space}"));
            if self.lost.contains(&space) { return }
            for w in w {
                if !self.held.contains(&(*w, space)) { self.held.push((*w, space)); }
            }
        }
        fn spaces_of(&mut self, _: Conn, w: WindowId) -> Option<Vec<SpaceId>> {
            if self.no_spaces_of { return None }
            Some(self.held.iter().filter(|(h, _)| *h == w).map(|(_, s)| *s).collect())
        }
        fn remove(&mut self, _: Conn, w: &[WindowId], space: SpaceId) -> bool {
            if self.no_remove { return false }
            self.calls.push(format!("remove {w:?} {space}"));
            self.held.retain(|(h, s)| !(w.contains(h) && *s == space));
            true
        }
        fn hide(&mut self, _: Conn, space: SpaceId) -> bool { self.calls.push(format!("hide {space}")); true }
        fn destroy(&mut self, _: Conn, space: SpaceId) -> bool {
            if self.no_destroy { return false }
            self.calls.push(format!("destroy {space}"));
            self.lose(space);
            true
        }
    }

    /// Bug note 2026-12-14T17-41-33: the open menu (root, then a submenu) sits one space level above the islands',
    /// each window added once however often AppKit orders it in, and leaves when it hides; on close the space goes.
    #[test]
    fn the_open_status_menu_sits_one_level_above_the_islands_and_leaves_on_close() {
        assert!(LEVEL > crate::mac::overlay_space::LEVEL);
        let mut l = Layer::new(Fake::default());
        l.opened();
        l.lift(31);
        l.lift(31);
        l.lift(44);
        assert_eq!(l.sky.calls, ["connection", "create", "level 900 101", "show 900", "remove [] 900", "add [31] 900", "add [44] 900"]);
        l.lower(44);
        assert_eq!(l.lifted(), [31]);
        l.lower(55);
        l.lower_all();
        assert!(l.lifted().is_empty());
        assert!(l.sky.held.is_empty(), "a recycled popup window never stays lifted");
        assert!(l.sky.calls.ends_with(&["remove [31] 900".into(), "hide 900".into(), "destroy 900".into()]));
        assert!(l.space.is_none(), "no space id outlives its opening");
        assert!(l.take_lines().is_empty());
    }

    /// A display change or wake between openings cannot leave the menu in a dead space: each opening makes its own,
    /// and the removal call is asked for only once.
    #[test]
    fn every_opening_gets_a_live_space_even_after_a_wake() {
        let mut l = Layer::new(Fake::default());
        l.opened();
        l.lift(31);
        l.lower_all();
        l.sky.lose(900); // already destroyed; a wake changes nothing for the next opening
        l.opened();
        l.lift(31);
        assert_eq!(l.sky.windows_in(901), [31]);
        assert_eq!(l.sky.count("remove []"), 1);
        assert!(l.take_lines().is_empty());
    }

    /// Where SkyLight cannot destroy a space, the kept one is shown again at each opening, and if WindowServer lost it
    /// (display change, wake), the first window that finds itself outside makes it again with every open window.
    #[test]
    fn a_kept_space_is_shown_again_each_opening_and_made_again_when_lost() {
        let mut l = Layer::new(Fake { no_destroy: true, ..Fake::default() });
        l.opened();
        l.lift(31);
        l.lower_all();
        assert_eq!(l.space.map(|s| s.1), Some(900), "kept when it cannot be destroyed");
        l.opened();
        l.lift(31);
        assert_eq!(l.sky.count("show 900"), 2, "shown again for the new opening");
        assert_eq!(l.sky.count("create"), 1);
        assert_eq!(l.sky.windows_in(900), [31]);
        // A wake while the menu is open drops the space; the next submenu shown finds itself outside.
        l.sky.lose(900);
        l.lift(44);
        assert_eq!(l.sky.count("create"), 2);
        let mut both = l.sky.windows_in(901);
        both.sort();
        assert_eq!(both, [31, 44], "every open window joins the new space");
        assert_eq!(l.take_lines().len(), 1);
        // A window shown again while still lifted is checked, not added again; one that fell out joins again.
        let adds = l.sky.count("add");
        l.lift(44);
        assert_eq!(l.sky.count("add"), adds);
        l.sky.held.retain(|(w, _)| *w != 31);
        l.lift(31);
        assert_eq!(l.sky.count("add"), adds + 1);
        assert_eq!(l.sky.count("create"), 2);
    }

    /// A close AppKit never reported leaves windows lifted: the next opening lowers them before anything joins.
    #[test]
    fn a_missed_close_is_cleaned_up_by_the_next_opening() {
        let mut l = Layer::new(Fake { no_destroy: true, ..Fake::default() });
        l.opened();
        l.lift(31);
        l.lift(44);
        l.opened();
        assert!(l.lifted().is_empty());
        assert!(l.sky.windows_in(900).is_empty(), "a reused popup window is not carried into an unrelated menu");
    }

    #[test]
    fn without_skylight_the_menu_stays_where_appkit_put_it_and_says_so_once() {
        let mut l = Layer::new(Fake { missing: Some("CGSSpaceCreate"), ..Fake::default() });
        l.lift(31);
        l.lift(32);
        assert!(l.sky.calls.is_empty());
        assert!(l.lifted().is_empty());
        assert_eq!(l.take_lines().len(), 1);
        // No way out of the space: found before any window joins, so nothing is ever attached and the space goes.
        let mut l = Layer::new(Fake { no_remove: true, ..Fake::default() });
        l.lift(31);
        l.lower_all();
        l.lift(40);
        assert!(l.sky.held.is_empty());
        assert_eq!(l.sky.count("add"), 0);
        assert_eq!(l.sky.count("destroy 900"), 1);
        assert_eq!(l.take_lines().len(), 1);
        // Invalid window numbers (not yet ordered in) are ignored.
        let mut l = Layer::new(Fake::default());
        l.lift(0);
        l.lift(-1);
        assert!(l.sky.calls.is_empty());
    }

    /// A space made again that still does not hold the window: the layer stops, takes every window out and says so.
    #[test]
    fn a_space_that_never_holds_its_window_turns_the_layer_off() {
        let mut l = Layer::new(Fake::default());
        l.lift(31);
        // From now on every space WindowServer makes is dead on arrival.
        l.sky.lose(900);
        l.sky.lost.extend([901, 902]);
        l.lift(44);
        assert!(l.lifted().is_empty());
        assert!(l.sky.held.is_empty());
        assert_eq!(l.take_lines().len(), 1);
        l.opened();
        l.lift(50);
        assert_eq!(l.sky.count("create"), 2, "off: no more spaces");
    }

    /// Without `CGSCopySpacesForWindows` nothing can be checked: windows join once each and the space is never
    /// treated as lost.
    #[test]
    fn unverifiable_windows_join_once_each() {
        let mut l = Layer::new(Fake { no_spaces_of: true, ..Fake::default() });
        l.lift(31);
        l.lift(31);
        assert_eq!(l.sky.count("add"), 1);
        assert_eq!(l.sky.count("create"), 1);
        assert!(l.take_lines().is_empty());
    }
}
