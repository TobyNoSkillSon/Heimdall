//! Bug note 2026-12-15T00-00-49-2 ("the caret jumps and the line shifts horizontally instead of wrapping"): the
//! composer's text wraps, and the composer grows by a line of its font for each wrapped line the field reports
//! (`Event::ComposerLines`), up to `COMPOSER_LINES`; one line is the composer exactly as it was.

use super::{Approx, Event, Island, Target};
use crate::island::object::{Class, Content, Display, Rect, COMPOSER_LINES, COMPOSER_LINE_H};

fn island() -> Island {
    Island::new(Display::MBP16, Box::new(Approx))
}

fn open(i: &mut Island) {
    i.apply(Event::OpenChat, 0.0);
    i.apply(Event::Tick, 1.0);
    assert_eq!(i.class(), Class::Reply);
}

/// Runs the island's deadlines up to `t`, as the host's one-shot timer does, then ticks there. A wrap reported within
/// `MOTION_GAP` of the keystroke that started the last motion waits for its slot; ticking only at `t` would start that
/// motion at the very frame being read.
fn run_to(i: &mut Island, t: f64) {
    let mut fired = 0;
    while let Some(d) = i.deadline().filter(|d| *d <= t) {
        i.apply(Event::Tick, d);
        fired += 1;
        assert!(fired < 1_000, "a deadline that never moves on");
    }
    i.apply(Event::Tick, t);
}

/// The composer's fill, its field, its lock and the whole shape, settled at `t`.
fn parts(i: &mut Island, t: f64) -> (Rect, Rect, Rect, f64) {
    run_to(i, t);
    let f = i.frame(t);
    let slot = |pred: &dyn Fn(&str, &Content) -> bool| f.slots.iter().find(|s| !s.id.contains('~') && pred(&*s.id, &s.content)).map(|s| s.rect).expect("a composer part");
    let fill = slot(&|id, _| id == "reply.composer.fill");
    let field = slot(&|_, c| matches!(c, Content::Field { owner: Target::Composer | Target::ComposerSecret, .. }));
    let lock = slot(&|id, _| id.starts_with("reply.composer.lock"));
    (fill, field, lock, f.shape.h)
}

/// Settled layouts are compared to a hundredth of a point.
fn near(a: f64, b: f64) -> bool {
    (a - b).abs() < 0.01
}

fn same_rect(a: Rect, b: Rect) -> bool {
    near(a.x, b.x) && near(a.y, b.y) && near(a.w, b.w) && near(a.h, b.h)
}

fn same(a: (Rect, Rect, Rect, f64), b: (Rect, Rect, Rect, f64)) -> bool {
    same_rect(a.0, b.0) && same_rect(a.1, b.1) && same_rect(a.2, b.2) && near(a.3, b.3)
}

#[test]
fn one_line_is_the_composer_as_it_was() {
    let mut i = island();
    open(&mut i);
    let before = parts(&mut i, 2.0);
    i.apply(Event::ComposerEmpty(false), 2.1);
    i.apply(Event::ComposerLines(1), 2.1);
    let after = parts(&mut i, 3.0);
    assert!(same(before, after), "a one-line message changes nothing: {before:?} {after:?}");
    assert!(near(after.0.h, 36.0) && near(after.1.h, 22.0), "{after:?}");
}

#[test]
fn each_wrapped_line_grows_the_composer_and_its_field_by_one_line() {
    let mut i = island();
    open(&mut i);
    i.apply(Event::ComposerEmpty(false), 1.1);
    let (fill1, field1, lock1, h1) = parts(&mut i, 2.0);
    i.apply(Event::ComposerLines(3), 2.1);
    let (fill3, field3, lock3, h3) = parts(&mut i, 3.5);
    let grow = 2.0 * COMPOSER_LINE_H;
    assert!(near(fill3.h, fill1.h + grow), "the fill holds three lines: {fill1:?} -> {fill3:?}");
    assert!(near(field3.h, field1.h + grow), "the field shows all three: {field1:?} -> {field3:?}");
    assert!(near(fill3.y, fill1.y) && near(field3.y, field1.y) && near(fill3.w, fill1.w) && near(field3.w, field1.w), "it grows down, never sideways or up");
    assert!(near(h3, h1 + grow), "the pull-down grows with it: {h1} -> {h3}");
    assert!(near(lock3.y, lock1.y + grow), "the lock stays on the last line: {lock1:?} -> {lock3:?}");
    assert!(field3.y + field3.h <= fill3.y + fill3.h, "the field inside its fill: {field3:?} in {fill3:?}");
}

#[test]
fn past_the_shown_lines_it_stops_growing() {
    let mut i = island();
    open(&mut i);
    i.apply(Event::ComposerEmpty(false), 1.1);
    i.apply(Event::ComposerLines(COMPOSER_LINES), 1.2);
    let most = parts(&mut i, 2.5);
    i.apply(Event::ComposerLines(40), 2.6);
    let more = parts(&mut i, 4.0);
    assert!(same(most, more), "forty lines take no more room than {COMPOSER_LINES}: the text scrolls inside the field");
    assert!(near(more.0.h, 36.0 + f64::from(COMPOSER_LINES - 1) * COMPOSER_LINE_H), "{more:?}");
}

#[test]
fn a_send_makes_it_one_line_again() {
    let mut i = island();
    open(&mut i);
    i.apply(Event::ComposerEmpty(false), 1.1);
    i.apply(Event::ComposerLines(4), 1.2);
    assert!(parts(&mut i, 2.5).0.h > 36.0);
    i.apply(Event::ComposerSent("a long message that wrapped onto four lines".into()), 2.6);
    let (fill, field, _, _) = parts(&mut i, 4.0);
    assert!(near(fill.h, 36.0) && near(field.h, 22.0), "{fill:?} {field:?}");
}

#[test]
fn the_secret_field_stays_one_line_and_the_plain_lines_come_back_on_unlock() {
    let mut i = island();
    open(&mut i);
    i.apply(Event::ComposerEmpty(false), 1.1);
    i.apply(Event::ComposerLines(3), 1.2);
    let grown = parts(&mut i, 2.5);
    i.apply(Event::Click(Target::ComposerLock), 2.6);
    let (fill, field, _, _) = parts(&mut i, 4.0);
    assert!(near(fill.h, 36.0) && near(field.h, 22.0), "locked: one line for a secret: {fill:?} {field:?}");
    i.apply(Event::Click(Target::ComposerLock), 4.1);
    assert!(same(parts(&mut i, 5.5), grown), "unlocked: the typed message's lines again");
}

/// The composer's fill, its field and the band's grabber as drawn at `t` (mid-motion: no settling first).
fn drawn(i: &mut Island, t: f64) -> (Rect, Rect, Rect, f64) {
    i.apply(Event::Tick, t);
    let f = i.frame(t);
    let slot = |pred: &dyn Fn(&str, &Content) -> bool| f.slots.iter().find(|s| !s.id.contains('~') && pred(&*s.id, &s.content)).map(|s| s.rect).expect("a composer part");
    let fill = slot(&|id, _| id == "reply.composer.fill");
    let field = slot(&|_, c| matches!(c, Content::Field { owner: Target::Composer, .. }));
    let grabber = slot(&|id, _| id == "reply.grabber");
    (fill, field, grabber, f.shape.h)
}

/// Typing sweep, 15 Dec VM (`typing-03-edge-crossed`): the native text is on two lines the moment the wrapping key
/// lands, but the field it sits in grew with the island's spring, so for the length of the motion the editor scrolled
/// the top line half out (36 pt of text in a field 25 pt tall, 8.4 pt cut). From the first frame the field is its new
/// height and its fill holds it (the field's foot plus its 1.5 pt text shift inside the fill), clear of the band's
/// grabber and of the pin and copy that ride 3 pt above it, inside the shape. `lines`: how many lines' room the field
/// has from the first frame on.
fn room_from_the_first_frame(i: &mut Island, at: f64, lines: u8, before: Rect) {
    let want = before.h + f64::from(lines - 1) * COMPOSER_LINE_H;
    for k in 0..=36 {
        let t = at + f64::from(k) / 60.0;
        sound_each_frame(i, t, 0, want, &format!("a wrapped line, frame {k}"));
        let (fill, field, grabber, shape_h) = drawn(i, t);
        assert!(field.h >= want - 0.01, "frame {k}: the field is {:.1} pt tall for {lines} lines ({want:.1} pt)", field.h);
        assert!(field.max_y() + 1.5 <= fill.max_y() + 0.01, "frame {k}: the field {field:?} inside its fill {fill:?}");
        assert!(fill.max_y() <= grabber.y - 3.0 + 0.01, "frame {k}: the fill {fill:?} clear of the band {grabber:?}");
        assert!(fill.max_y() <= shape_h + 0.01, "frame {k}: the fill {fill:?} inside the shape ({shape_h:.1})");
    }
}

#[test]
fn a_wrapped_line_has_its_room_from_the_first_frame() {
    let mut i = island();
    open(&mut i);
    i.apply(Event::ComposerEmpty(false), 1.1);
    let (_, field1, _, _) = parts(&mut i, 2.0);
    i.apply(Event::ComposerLines(2), 2.1);
    room_from_the_first_frame(&mut i, 2.1, 2, field1);
    // The next wrap, from two lines to three.
    let (_, field2, _, _) = parts(&mut i, 3.0);
    i.apply(Event::ComposerLines(3), 3.1);
    room_from_the_first_frame(&mut i, 3.1, 2, field2);
    // A paste that wraps onto four lines at once: at least one more line from the first frame (all the band's margin
    // holds), never past the band or the shape, and all four once the shape has grown.
    i.apply(Event::ComposerSent("sent".into()), 4.0);
    i.apply(Event::ComposerEmpty(false), 5.0);
    let (_, field1, _, _) = parts(&mut i, 6.0);
    i.apply(Event::ComposerLines(4), 6.1);
    room_from_the_first_frame(&mut i, 6.1, 2, field1);
    assert!(near(parts(&mut i, 7.5).1.h, field1.h + 3.0 * COMPOSER_LINE_H));
}

#[test]
fn a_wrap_right_after_another_motion_does_not_wait_for_its_slot() {
    let mut i = island();
    open(&mut i);
    let (_, field1, _, _) = parts(&mut i, 1.0);
    // The first key starts a motion (the placeholder leaves); the key that wraps lands within `MOTION_GAP` of it.
    i.apply(Event::ComposerEmpty(false), 1.1);
    i.apply(Event::ComposerLines(2), 1.15);
    room_from_the_first_frame(&mut i, 1.15, 2, field1);
}

/// Whether the composer's drawn hint (or a leaving copy of it) is in the frame at `t`.
fn hint_drawn(i: &Island, t: f64) -> bool {
    i.frame(t).slots.iter().any(|s| s.id.starts_with("reply.composer.placeholder"))
}

/// Typing polish 15 Dec (`typing-02`, "hi" over the hint): the hint leaves with the first key, at that key's frame,
/// not by fading out behind the typed text (nor by waiting for the next motion's slot while the opening runs).
#[test]
fn the_first_key_takes_the_hint_away_at_once() {
    let mut i = island();
    i.apply(Event::OpenChat, 0.0);
    i.apply(Event::ComposerEmpty(false), 0.1);
    for k in 0..=30 {
        let t = 0.1 + f64::from(k) / 60.0;
        i.apply(Event::Tick, t);
        assert!(!hint_drawn(&i, t), "typed during the opening, frame {k}: no hint under the text");
    }
    i.apply(Event::ComposerEmpty(true), 2.0);
    run_to(&mut i, 3.0);
    assert!(hint_drawn(&i, 3.0), "empty again: the hint is back");
    i.apply(Event::ComposerEmpty(false), 3.0);
    for k in 0..=30 {
        let t = 3.0 + f64::from(k) / 60.0;
        i.apply(Event::Tick, t);
        assert!(!hint_drawn(&i, t), "typed, frame {k}: the hint does not fade out under the text");
    }
}

/// Typing polish 15 Dec (`typing-22`): a draft cleared from five lines is one line with its hint in the same change,
/// before the field's own report of one line arrives.
#[test]
fn an_emptied_draft_is_one_line_with_its_hint() {
    let mut i = island();
    open(&mut i);
    let one = parts(&mut i, 1.5);
    i.apply(Event::ComposerEmpty(false), 1.6);
    i.apply(Event::ComposerLines(COMPOSER_LINES), 2.0);
    assert!(parts(&mut i, 3.0).0.h > one.0.h + 1.0);
    i.apply(Event::ComposerEmpty(true), 3.1);
    let cleared = parts(&mut i, 4.5);
    assert!(same(cleared, one), "cleared: the one-line composer again, without a lines report: {cleared:?} {one:?}");
    assert!(hint_drawn(&i, 4.5));
}

/// Every drawn frame from `at` for `frames` frames: the composer's field at least `want` tall (all the lines the
/// native text shows), inside its fill; the fill inside the shape and clear of the band (its grabber, and the copy
/// and pin 3 pt above it), the band inside the shape; the lock inside the displayed fill. Strict true geometry, not a
/// spring's progress (`typing-17`, `-19`, `-20`, `-23`: the fill ran behind the band, the lock off the fill).
fn sound_each_frame(i: &mut Island, at: f64, frames: u32, want: f64, what: &str) {
    for k in 0..=frames {
        let t = at + f64::from(k) / 60.0;
        i.apply(Event::Tick, t);
        let f = i.frame(t);
        let slot = |pred: &dyn Fn(&str) -> bool| f.slots.iter().find(|s| !s.id.contains('~') && pred(&*s.id)).map(|s| s.rect);
        let fill = slot(&|id| id == "reply.composer.fill").expect("the fill");
        let field = f.slots.iter().find(|s| matches!(*s.content, Content::Field { owner: Target::Composer | Target::ComposerSecret, .. })).map(|s| s.rect).expect("the field");
        let grabber = slot(&|id| id == "reply.grabber").expect("the band");
        let lock = slot(&|id| id.starts_with("reply.composer.lock")).expect("the lock");
        let h = f.shape.h;
        assert!(field.h >= want - 0.01, "{what}, frame {k}: the field is {:.1} pt tall, the text needs {want:.1}", field.h);
        assert!(field.y >= fill.y - 0.01 && field.max_y() + 1.5 <= fill.max_y() + 0.01, "{what}, frame {k}: the field {field:?} inside its fill {fill:?}");
        assert!(fill.max_y() <= grabber.y - 3.0 + 0.01, "{what}, frame {k}: the fill {fill:?} clear of the band {grabber:?}");
        assert!(grabber.max_y() <= h + 0.01 && fill.max_y() <= h + 0.01, "{what}, frame {k}: the fill {fill:?} and band {grabber:?} inside the shape ({h:.1})");
        assert!(lock.y >= fill.y - 0.01 && lock.max_y() <= fill.max_y() + 0.01 && lock.x >= fill.x && lock.max_x() <= fill.max_x(), "{what}, frame {k}: the lock {lock:?} inside the fill {fill:?}");
    }
}

/// The field's height for `lines` lines (capped at the most it shows).
fn field_for(one: Rect, lines: u8) -> f64 {
    one.h + f64::from(lines.clamp(1, COMPOSER_LINES) - 1) * COMPOSER_LINE_H
}

/// Typing sweep 15 Dec (`typing-17`, `-19`, `-20`): a draft that grows past the shown lines takes the whole capped
/// layout as a fitting paste does: the field all its lines from the first frame, the fill, the lock and the band with
/// it, on every frame; from four lines (one more line), from one line (a burst), and right after a clear while the
/// composer is still shrinking (no stale shape).
#[test]
fn an_overflowing_draft_takes_its_capped_layout_at_once() {
    let mut i = island();
    open(&mut i);
    i.apply(Event::ComposerEmpty(false), 1.1);
    let (_, one, _, _) = parts(&mut i, 2.0);
    let most = field_for(one, COMPOSER_LINES);
    // Four lines, then a burst past five.
    i.apply(Event::ComposerLines(4), 2.1);
    sound_each_frame(&mut i, 2.1, 40, field_for(one, 4), "four lines");
    run_to(&mut i, 3.5);
    i.apply(Event::ComposerLines(7), 3.5);
    sound_each_frame(&mut i, 3.5, 40, most, "four to seven");
    assert!(near(parts(&mut i, 5.0).1.h, most));
    // Cleared, and 0.3 s later (still shrinking) a burst of twelve lines.
    i.apply(Event::ComposerEmpty(true), 5.0);
    i.apply(Event::ComposerLines(1), 5.0);
    sound_each_frame(&mut i, 5.0, 18, one.h, "cleared");
    i.apply(Event::ComposerEmpty(false), 5.3);
    i.apply(Event::ComposerLines(12), 5.3);
    sound_each_frame(&mut i, 5.3, 60, most, "a burst right after a clear");
    // Home and End in the overflow change nothing.
    sound_each_frame(&mut i, 6.4, 10, most, "overflow at rest");
    // From one line, settled, straight to twenty.
    i.apply(Event::ComposerSent("sent".into()), 7.0);
    run_to(&mut i, 8.5);
    i.apply(Event::ComposerEmpty(false), 8.5);
    i.apply(Event::ComposerLines(20), 8.5);
    sound_each_frame(&mut i, 8.5, 60, most, "one to twenty");
}

/// Typing sweep 15 Dec (`typing-23-persona-typed`): after a draft of many lines is cleared and the conversation pulled
/// up and down again, the next words type into a one-line composer whose lock is inside its fill on every frame (no
/// stale five-line shape for the lock, the fill or the band).
#[test]
fn after_a_cleared_overflow_the_lock_stays_in_the_one_line_fill() {
    let mut i = island();
    open(&mut i);
    i.apply(Event::ComposerEmpty(false), 1.1);
    let (_, one, _, _) = parts(&mut i, 2.0);
    i.apply(Event::ComposerLines(12), 2.1);
    run_to(&mut i, 3.5);
    // Pulled up with the draft kept, a persona takes the conversation (its tinted composer), opened again.
    i.apply(Event::OpenChat, 3.5);
    run_to(&mut i, 4.0);
    let persona = crate::island::persona::PersonaView { name: "Alexandra Wójcik-Nowak".into(), accent: crate::island::persona::LOKI_ACCENT, thinking: false, lines: vec![] };
    i.apply(Event::Persona(Some(persona)), 4.0);
    run_to(&mut i, 4.5);
    i.apply(Event::OpenChat, 4.5);
    run_to(&mut i, 5.5);
    sound_each_frame(&mut i, 5.5, 4, field_for(one, COMPOSER_LINES), "opened again with the draft");
    // Cleared: within 0.3 s the first key of a new line.
    i.apply(Event::ComposerEmpty(true), 5.6);
    sound_each_frame(&mut i, 5.6, 18, one.h, "cleared from overflow");
    i.apply(Event::ComposerEmpty(false), 5.9);
    i.apply(Event::ComposerLines(1), 5.9);
    sound_each_frame(&mut i, 5.9, 40, one.h, "one line typed after the clear");
    let (fill, field, lock, _) = parts(&mut i, 7.5);
    assert!(near(fill.h, 36.0) && near(field.h, one.h), "settled: one line {fill:?} {field:?}");
    assert!(lock.y >= fill.y && lock.max_y() <= fill.max_y(), "settled: the lock {lock:?} in the fill {fill:?}");
}

/// Typing sweep 15 Dec (`typing-18-paste-multiline`): a paste onto three lines, right after the draft was cleared,
/// shows all three from its first frame (the native text lays them out at once; the field had room for two, and the
/// editor scrolled the first out by 16.6 pt), its fill and the band laid out with it, inside the shape.
#[test]
fn a_paste_of_three_lines_shows_them_all_from_the_first_frame() {
    let mut i = island();
    open(&mut i);
    i.apply(Event::ComposerEmpty(false), 1.1);
    i.apply(Event::ComposerLines(COMPOSER_LINES), 1.2);
    run_to(&mut i, 2.5);
    // Cleared: one line again.
    i.apply(Event::ComposerEmpty(true), 2.6);
    let (_, one, _, _) = parts(&mut i, 4.0);
    i.apply(Event::ComposerEmpty(false), 4.0);
    // The paste's lines land at its first key's instant, within that key's motion slot.
    i.apply(Event::ComposerLines(3), 4.0);
    room_from_the_first_frame(&mut i, 4.0, 3, one);
    assert!(near(parts(&mut i, 5.5).1.h, one.h + 2.0 * COMPOSER_LINE_H));
}

/// Typing sweep 15 Dec (`typing-23`): the field's report of the lines it wrapped onto, made inside a frame before the
/// draft was cleared, arrives after the clear: the empty composer stays one line, and so does the first word typed
/// into it (no stale five-line shape for the fill, the lock or the band).
#[test]
fn a_report_from_before_the_clear_leaves_the_composer_one_line() {
    let mut i = island();
    open(&mut i);
    i.apply(Event::ComposerEmpty(false), 1.1);
    let (_, one, _, _) = parts(&mut i, 2.0);
    i.apply(Event::ComposerLines(10), 2.1);
    run_to(&mut i, 3.5);
    i.apply(Event::ComposerEmpty(true), 3.5);
    i.apply(Event::ComposerLines(10), 3.52);
    sound_each_frame(&mut i, 3.52, 18, one.h, "cleared, a stale report after it");
    let (fill, field, _, _) = parts(&mut i, 5.0);
    assert!(near(fill.h, 36.0) && near(field.h, one.h), "empty: one line, the stale report ignored: {fill:?} {field:?}");
    i.apply(Event::ComposerEmpty(false), 5.0);
    i.apply(Event::ComposerLines(1), 5.0);
    sound_each_frame(&mut i, 5.0, 60, one.h, "typed after the clear");
    let (fill, field, lock, _) = parts(&mut i, 6.5);
    assert!(near(fill.h, 36.0) && near(field.h, one.h), "one line: {fill:?} {field:?}");
    assert!(lock.y >= fill.y && lock.max_y() <= fill.max_y(), "the lock {lock:?} in the fill {fill:?}");
}

/// The lock on the composer as drawn, every frame of the pull-down opening and of a lock and unlock.
#[test]
fn the_lock_is_on_the_drawn_fill_through_every_motion() {
    let mut i = island();
    let check = |i: &mut Island, from: f64, what: &str| {
        for k in 0..=60 {
            let t = from + f64::from(k) / 60.0;
            i.apply(Event::Tick, t);
            let f = i.frame(t);
            let fill = f.slots.iter().find(|s| &*s.id == "reply.composer.fill").map(|s| s.rect);
            for lock in f.slots.iter().filter(|s| s.id.starts_with("reply.composer.lock") && !s.id.contains('~') && s.opacity > 0.05) {
                let fill = fill.expect("a lock drawn without its fill");
                let r = lock.rect;
                assert!(r.y >= fill.y - 0.01 && r.max_y() <= fill.max_y() + 0.01 && r.x >= fill.x - 0.01 && r.max_x() <= fill.max_x() + 0.01, "{what}, frame {k}: the lock {r:?} on the fill {fill:?}");
            }
        }
    };
    i.apply(Event::OpenChat, 0.0);
    check(&mut i, 0.0, "opening");
    i.apply(Event::ComposerEmpty(false), 1.1);
    i.apply(Event::ComposerLines(3), 1.1);
    check(&mut i, 1.1, "three lines");
    i.apply(Event::Click(Target::ComposerLock), 2.2);
    check(&mut i, 2.2, "locked");
    i.apply(Event::Click(Target::ComposerLock), 3.3);
    check(&mut i, 3.3, "unlocked");
}
