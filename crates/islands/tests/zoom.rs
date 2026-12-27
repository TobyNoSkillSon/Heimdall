//! The viewer's zoom (bug note 2026-11-04T19-07-48): range, ⌘ keys, steps, fit-to-width, layout width and the per-file
//! memory.

use std::path::{Path, PathBuf};

use islands::model::zoom::{self, Key, Memory, Range};

struct Dir(PathBuf);
impl Dir {
    fn new(tag: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("zoom-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

#[test]
fn zoom_stays_in_range_and_junk_is_one() {
    let r = Range::CONTENT;
    assert_eq!(r.clamp(0.1), 0.5);
    assert_eq!(r.clamp(9.0), 8.0);
    assert_eq!(r.clamp(1.3), 1.3);
    for junk in [f64::NAN, f64::INFINITY, 0.0, -2.0] {
        assert_eq!(r.clamp(junk), 1.0, "{junk}");
    }
    // A picture never goes below its fitted size.
    assert_eq!(Range::PICTURE.clamp(0.6), 1.0);
    assert_eq!(Range::PICTURE.clamp(9.0), 8.0);
}

#[test]
fn command_keys_map_to_zoom() {
    assert_eq!(zoom::key_for("=", true, false), Some(Key::In));
    assert_eq!(zoom::key_for("+", true, false), Some(Key::In));
    assert_eq!(zoom::key_for("-", true, false), Some(Key::Out));
    assert_eq!(zoom::key_for("_", true, false), Some(Key::Out));
    assert_eq!(zoom::key_for("0", true, false), Some(Key::Reset));
    // Without ⌘, or with ⌃ / ⌥, the keys are the text's.
    assert_eq!(zoom::key_for("=", false, false), None);
    assert_eq!(zoom::key_for("-", true, true), None);
    assert_eq!(zoom::key_for("a", true, false), None);
    assert_eq!(zoom::key_for("", true, false), None);
}

#[test]
fn steps_walk_like_a_browser() {
    let r = Range::CONTENT;
    assert_eq!(zoom::step_in(1.0, r), 1.1);
    assert_eq!(zoom::step_in(1.1, r), 1.25);
    assert_eq!(zoom::step_out(1.0, r), 0.9);
    assert_eq!(zoom::step_out(0.9, r), 0.8);
    // From between steps (after a pinch), the next step either way.
    assert_eq!(zoom::step_in(1.37, r), 1.5);
    assert_eq!(zoom::step_out(1.37, r), 1.25);
    // A pinch that landed a hair off a step still moves a whole step.
    assert_eq!(zoom::step_in(1.499, r), 1.75);
    // The ends hold.
    assert_eq!(zoom::step_in(4.0, r), 5.0);
    assert_eq!(zoom::step_in(8.0, r), 8.0);
    assert_eq!(zoom::step_out(0.5, r), 0.5);
    // A picture stops at its fit going out.
    assert_eq!(zoom::step_out(1.1, Range::PICTURE), 1.0);
    assert_eq!(zoom::step_out(1.0, Range::PICTURE), 1.0);
}

#[test]
fn every_step_is_reachable_and_in_order() {
    let r = Range::CONTENT;
    let mut z = r.min;
    let mut seen = vec![z];
    while z < r.max {
        let n = zoom::step_in(z, r);
        assert!(n > z, "{z} -> {n}");
        z = n;
        seen.push(z);
    }
    assert_eq!(seen, zoom::STEPS.to_vec());
    let mut back = vec![z];
    while z > r.min {
        z = zoom::step_out(z, r);
        back.push(z);
    }
    back.reverse();
    assert_eq!(back, zoom::STEPS.to_vec());
}

#[test]
fn apply_follows_the_key() {
    let r = Range::CONTENT;
    assert_eq!(zoom::apply(1.0, Key::In, r), 1.1);
    assert_eq!(zoom::apply(1.0, Key::Out, r), 0.9);
    assert_eq!(zoom::apply(2.7, Key::Reset, r), 1.0);
}

#[test]
fn fit_to_width_scales_with_the_viewport() {
    // Laid out at 700 points, shown at 1050: everything half again as big.
    assert!(near(zoom::fit_width(700.0, 1050.0), 1.5));
    assert!(near(zoom::fit_width(700.0, 350.0), 0.5));
    assert!(near(zoom::fit_width(700.0, 700.0), 1.0));
    for (n, v) in [(0.0, 500.0), (500.0, 0.0), (f64::NAN, 500.0), (-1.0, 500.0)] {
        assert_eq!(zoom::fit_width(n, v), 1.0, "{n} {v}");
    }
}

#[test]
fn effective_and_user_zoom_round_trip() {
    let r = Range::CONTENT;
    assert!(near(zoom::effective(1.5, 1.2), 1.8));
    assert!(near(zoom::user_zoom(1.8, 1.2, r), 1.5));
    // A pinch past the range keeps the chosen zoom in it.
    assert_eq!(zoom::user_zoom(10.0, 1.0, r), 8.0);
    // An unknown fit counts as 1.
    assert!(near(zoom::user_zoom(2.0, 0.0, r), 2.0));
}

#[test]
fn text_keeps_its_lines_zoomed_in_and_fills_zoomed_out() {
    // Zoomed in: the natural width (the view pans).
    assert_eq!(zoom::layout_width(700.0, 700.0, 2.0), 700.0);
    // Zoomed out to half: twice as wide, so the text still fills the viewport.
    assert_eq!(zoom::layout_width(700.0, 700.0, 0.5), 1400.0);
    // Fit to a wider viewport at zoom 1: the natural width, scaled up.
    assert_eq!(zoom::layout_width(700.0, 1050.0, 1.5), 700.0);
    assert_eq!(zoom::layout_width(700.0, 700.0, f64::NAN), 700.0);
}

#[test]
fn memory_remembers_per_file_and_forgets_one() {
    let mut m = Memory::default();
    assert_eq!(m.get("/a.md"), 1.0);
    m.set("/a.md", 1.5);
    m.set("/b.html", 0.75);
    assert_eq!(m.get("/a.md"), 1.5);
    assert_eq!(m.get("/b.html"), 0.75);
    // Back to 1 forgets the file.
    m.set("/a.md", 1.0);
    assert_eq!(m.get("/a.md"), 1.0);
    assert_eq!(m.len(), 1);
}

#[test]
fn memory_keeps_the_most_recent() {
    let mut m = Memory::default();
    for i in 0..zoom::KEEP + 5 {
        m.set(&format!("/f{i}.md"), 2.0);
    }
    assert_eq!(m.len(), zoom::KEEP);
    assert_eq!(m.get("/f0.md"), 1.0);
    assert_eq!(m.get("/f4.md"), 1.0);
    assert_eq!(m.get("/f5.md"), 2.0);
    // Zooming an old file again makes it recent.
    m.set("/f5.md", 3.0);
    m.set("/new.md", 2.0);
    assert_eq!(m.get("/f5.md"), 3.0);
    assert_eq!(m.get("/f6.md"), 1.0);
}

#[test]
fn memory_saves_and_loads() {
    let d = Dir::new("mem");
    let store = d.0.join("sub").join("viewer-zoom.json");
    let mut m = Memory::default();
    m.set("/Users/x/Reports/a.md", 1.75);
    m.set("/Users/x/b.pdf", 0.5);
    m.save(&store).unwrap();
    let back = Memory::load(&store);
    assert_eq!(back, m);
    assert_eq!(back.get("/Users/x/Reports/a.md"), 1.75);
}

#[test]
fn memory_survives_missing_and_broken_files() {
    let d = Dir::new("broken");
    assert!(Memory::load(&d.0.join("none.json")).is_empty());
    let p = d.0.join("viewer-zoom.json");
    std::fs::write(&p, b"{not json").unwrap();
    assert!(Memory::load(&p).is_empty());
    std::fs::write(&p, br#"{"files":[{"path":"/a.md","zoom":2},{"path":"/b.md"},{"path":"","zoom":2},{"path":"/c.md","zoom":-1},{"path":"/d.md","zoom":1.5}]}"#).unwrap();
    let m = Memory::load(&p);
    assert_eq!(m.len(), 2);
    assert_eq!(m.get("/a.md"), 2.0);
    assert_eq!(m.get("/d.md"), 1.5);
}

#[test]
fn remember_writes_only_on_change() {
    let d = Dir::new("remember");
    let store = d.0.join("viewer-zoom.json");
    let f = Path::new("/Users/x/Reports/r.md");
    assert_eq!(zoom::remembered(&store, f), 1.0);
    // Already 1: nothing written.
    assert!(!zoom::remember(&store, f, 1.0).unwrap());
    assert!(!store.exists());
    assert!(zoom::remember(&store, f, 1.5).unwrap());
    assert_eq!(zoom::remembered(&store, f), 1.5);
    // A pinch a hair off the same zoom writes nothing.
    assert!(!zoom::remember(&store, f, 1.501).unwrap());
    assert!(zoom::remember(&store, f, 1.0).unwrap());
    assert_eq!(zoom::remembered(&store, f), 1.0);
    // Another file is its own.
    assert!(zoom::remember(&store, Path::new("/other.md"), 2.0).unwrap());
    assert_eq!(zoom::remembered(&store, f), 1.0);
}

#[test]
fn the_memory_sits_in_the_islands_folder() {
    assert!(Memory::default_path().ends_with("viewer-zoom.json"));
    assert_eq!(Memory::default_path().parent(), islands::model::Paths::state().parent());
}

// Pictures (bug note 2026-11-10T10-52-07): a tall 1072×5559 PNG was shrunk to the island's height and could not be
// zoomed; it now fits the width and scrolls, zooms out to the whole of it, and ⌘-scroll and double-click zoom.

/// The note's picture: 1072×5559 px, 536×2779.5 points on a 2× screen.
const STRIP: (f64, f64) = (536.0, 2779.5);

#[test]
fn a_tall_picture_asks_for_its_width_and_caps_its_height() {
    // Room 728×800: as wide as its own points, as tall as the room (the rest scrolls), not shrunk to the height.
    let (w, h) = zoom::picture_content(STRIP.0, STRIP.1, 728.0, 800.0);
    assert_eq!((w, h), (536.0, 800.0));
    // Narrower room: the width fits it, the height is still the room's.
    assert_eq!(zoom::picture_content(STRIP.0, STRIP.1, 400.0, 800.0), (400.0, 800.0));
    // A wide picture that fits whole is unchanged: its points, or the room's width.
    assert_eq!(zoom::picture_content(800.0, 450.0, 728.0, 800.0), (728.0, 409.0));
    assert_eq!(zoom::picture_content(300.0, 200.0, 728.0, 800.0), (300.0, 200.0));
}

#[test]
fn a_tall_picture_fits_the_width_and_scrolls() {
    let f = zoom::picture_fit(STRIP.0, STRIP.1, 536.0, 807.0);
    assert!(near(f.shown_w, 536.0), "{f:?}");
    assert!(near(f.doc_w, 536.0) && near(f.doc_h, 2779.5), "{f:?}");
    assert!(f.doc_h > 807.0);
    assert!(near(f.whole, 807.0 / 2779.5), "{f:?}");
    // Narrower than its points: still the view's width.
    let f = zoom::picture_fit(STRIP.0, STRIP.1, 400.0, 807.0);
    assert!(near(f.shown_w, 400.0) && near(f.doc_h, 400.0 * STRIP.1 / STRIP.0), "{f:?}");
}

#[test]
fn a_picture_that_fits_whole_fills_as_before() {
    // A wide picture in a view of its shape: the document is the view, nothing scrolls, it cannot zoom out.
    let f = zoom::picture_fit(800.0, 450.0, 728.0, 409.0);
    assert!(near(f.doc_w, 728.0) && near(f.doc_h, 409.0) && near(f.whole, 1.0), "{f:?}");
    assert_eq!(zoom::picture_range(f.whole), Range::PICTURE);
    // A small picture is not blown up past its points to fill the width.
    let f = zoom::picture_fit(100.0, 100.0, 240.0, 100.0);
    assert!(near(f.shown_w, 100.0) && near(f.doc_h, 100.0), "{f:?}");
    // Junk sizes: the view, at 1.
    let f = zoom::picture_fit(0.0, f64::NAN, 300.0, 200.0);
    assert!(near(f.doc_w, 300.0) && near(f.doc_h, 200.0) && near(f.whole, 1.0), "{f:?}");
}

#[test]
fn a_tall_picture_zooms_out_to_the_whole_of_it() {
    let r = zoom::picture_range(0.29);
    assert!(near(r.min, 0.29) && near(r.max, zoom::MAX));
    // ⌘− walks the steps below 1, then stops at the whole picture.
    assert_eq!(zoom::step_out(1.0, r), 0.9);
    assert_eq!(zoom::step_out(0.5, r), 0.29);
    assert_eq!(zoom::step_out(0.29, r), 0.29);
    // A sliver never goes below the floor; junk is "fits whole".
    assert_eq!(zoom::picture_range(0.01).min, zoom::PICTURE_FLOOR);
    assert_eq!(zoom::picture_range(f64::NAN).min, 1.0);
}

#[test]
fn command_scroll_zooms_like_a_browser() {
    // Away from you (positive) zooms in, toward you out; nothing is no change.
    assert!(zoom::scroll_factor(10.0, true) > 1.0);
    assert!(zoom::scroll_factor(-10.0, true) < 1.0);
    assert_eq!(zoom::scroll_factor(0.0, true), 1.0);
    assert_eq!(zoom::scroll_factor(f64::NAN, false), 1.0);
    // A wheel notch is about a tenth; one event never more than doubles or halves.
    assert!(near(zoom::scroll_factor(1.0, false), 0.1f64.exp()));
    assert_eq!(zoom::scroll_factor(1000.0, true), 2.0);
    assert_eq!(zoom::scroll_factor(-1000.0, true), 0.5);
    // In and back out by the same amount comes home.
    assert!(near(zoom::scroll_factor(40.0, true) * zoom::scroll_factor(-40.0, true), 1.0));
}

#[test]
fn double_click_toggles_fit_and_two() {
    assert_eq!(zoom::double_click_zoom(1.0), 2.0);
    assert_eq!(zoom::double_click_zoom(1.001), 2.0);
    assert_eq!(zoom::double_click_zoom(2.0), 1.0);
    assert_eq!(zoom::double_click_zoom(0.4), 1.0);
}

#[test]
fn a_picture_loads_at_its_own_size_within_a_cap() {
    // The note's strip at its full 5559 px (it was 2400: half its width when fitted, soft).
    assert_eq!(zoom::picture_load_side(1072.0, 5559.0), 5559);
    // Small pictures still ask for 2400 (no upscaling happens in the decoder).
    assert_eq!(zoom::picture_load_side(800.0, 600.0), 2400);
    // A 100 MP photo is capped near 48 MP.
    let side = zoom::picture_load_side(12000.0, 8400.0) as f64;
    assert!(side * side * 8400.0 / 12000.0 <= zoom::PICTURE_MAX_PIXELS * 1.001, "{side}");
    assert_eq!(zoom::picture_load_side(0.0, 10.0), 2400);
}

// Toby, 24 Nov 00:27: a character sheet in the viewer was too small; zoom in like a browser.

#[test]
fn a_big_picture_zooms_to_sixteen_times_its_own_pixels() {
    // A 2400 px sheet fitted 728 pt wide on a 2× screen: its 100 % is 1200 / 728 of the fit.
    let native = zoom::picture_native(2400.0, 2.0, 728.0);
    assert!(near(native, 1200.0 / 728.0));
    let r = zoom::picture_range_native(1.0, native);
    assert!(near(r.max, 16.0 * native), "{r:?}");
    assert_eq!(r.min, 1.0);
    // A small picture still zooms 16× its fit; a huge one stops at the ceiling.
    assert_eq!(zoom::picture_range_native(1.0, 1.0).max, 16.0);
    assert_eq!(zoom::picture_range_native(1.0, 0.5).max, 16.0);
    assert_eq!(zoom::picture_range_native(1.0, 20.0).max, 320.0);
    assert_eq!(zoom::picture_range_native(1.0, 40.0).max, zoom::PICTURE_CEIL);
    // A tall picture still zooms out to the whole of it.
    assert_eq!(zoom::picture_range_native(0.29, native).min, 0.29);
    // Unknowns are 1 (no surprise range).
    assert_eq!(zoom::picture_native(0.0, 2.0, 700.0), 1.0);
    assert_eq!(zoom::picture_native(2400.0, f64::NAN, 700.0), 1.0);
    assert_eq!(zoom::picture_range_native(1.0, f64::NAN).max, 16.0);
    // A 1× display: its 100 % is twice the 2× one's.
    assert!(near(zoom::picture_native(2400.0, 1.0, 728.0), 2.0 * native));
}

#[test]
fn picture_keys_stop_at_its_hundred_percent_and_go_past_eight() {
    let native = 1.648;
    let steps = zoom::picture_steps(native);
    assert!(steps.windows(2).all(|w| w[0] < w[1]), "{steps:?}");
    // 1.5 and 1.75 are within 10 % of 1.648: the 100 % replaces them.
    assert!(steps.contains(&native) && !steps.contains(&1.75) && !steps.contains(&1.5), "{steps:?}");
    let r = zoom::picture_range_native(1.0, native);
    assert_eq!(zoom::apply_on(&steps, 1.5, Key::In, r), native);
    assert_eq!(zoom::apply_on(&steps, native, Key::In, r), 2.0);
    assert_eq!(zoom::apply_on(&steps, native, Key::Out, r), 1.25);
    assert_eq!(zoom::apply_on(&steps, 4.0, Key::In, r), 5.0);
    assert_eq!(zoom::apply_on(&steps, 8.0, Key::In, r), 10.0);
    assert_eq!(zoom::apply_on(&steps, 24.0, Key::In, r), r.max);
    assert_eq!(zoom::apply_on(&steps, r.max, Key::In, r), r.max);
    assert_eq!(zoom::apply_on(&steps, 1.0, Key::Out, r), 1.0);
    assert_eq!(zoom::apply_on(&steps, 5.0, Key::Reset, r), 1.0);
    // Content keeps the browser's steps.
    assert_eq!(zoom::apply_on(&zoom::STEPS, 4.0, Key::In, Range::CONTENT), 5.0);
    assert_eq!(zoom::apply_on(&zoom::STEPS, 8.0, Key::In, Range::CONTENT), 8.0);
}

#[test]
fn double_click_goes_to_a_pictures_hundred_percent_and_back() {
    assert_eq!(zoom::picture_double_click(1.0, 1.648), 1.648);
    // A small picture, already near its pixels at the fit: 2×.
    assert_eq!(zoom::picture_double_click(1.0, 1.0), 2.0);
    assert_eq!(zoom::picture_double_click(1.0, 1.2), 2.0);
    // Zoomed either way: back to the fit.
    assert_eq!(zoom::picture_double_click(1.648, 1.648), 1.0);
    assert_eq!(zoom::picture_double_click(0.4, 1.648), 1.0);
}

#[test]
fn a_zoom_keeps_the_point_under_the_pointer() {
    // Document point under the pointer before and after: origin + at / m.
    let under = |o: (f64, f64), at: (f64, f64), m: f64| (o.0 + at.0 / m, o.1 + at.1 / m);
    for (o, at, m0, m1) in [((0.0, 0.0), (200.0, 150.0), 1.0, 3.0), ((40.0, 900.0), (500.0, 20.0), 1.6, 0.8), ((10.0, 10.0), (0.0, 0.0), 1.0, 4.0)] {
        let o1 = zoom::anchored_origin(o, at, m0, m1);
        let (a, b) = (under(o, at, m0), under(o1, at, m1));
        assert!(near(a.0, b.0) && near(a.1, b.1), "{o:?} {at:?} {m0} {m1}");
    }
    // Zooming in and back out about the same point comes home.
    let o1 = zoom::anchored_origin((30.0, 60.0), (300.0, 200.0), 1.0, 2.5);
    let o2 = zoom::anchored_origin(o1, (300.0, 200.0), 2.5, 1.0);
    assert!(near(o2.0, 30.0) && near(o2.1, 60.0));
    // Junk magnifications leave it where it was.
    assert_eq!(zoom::anchored_origin((5.0, 5.0), (1.0, 1.0), 0.0, 2.0), (5.0, 5.0));
}

// Toby, 24 Nov 00:51: "zoom in and zoom out by moving my fingers on the trackpad ... as much as I want".

#[test]
fn a_pinch_step_follows_the_fingers_within_the_range() {
    let r = Range::CONTENT;
    assert!(near(zoom::pinch_step(1.0, 0.05, r), 1.05));
    assert!(near(zoom::pinch_step(2.0, -0.1, r), 1.8));
    // Past the ends it holds there; a wild event never flips or zeroes it.
    assert_eq!(zoom::pinch_step(7.9, 0.5, r), 8.0);
    assert_eq!(zoom::pinch_step(0.6, -5.0, r), 0.5);
    assert_eq!(zoom::pinch_step(1.5, f64::NAN, r), 1.5);
    // Small steps compound smoothly from half to 8x: about 57 steps of 5 % each way, none held.
    let mut z = 0.5;
    let mut n = 0;
    while z < 8.0 {
        let next = zoom::pinch_step(z, 0.05, r);
        assert!(next > z && next <= z * 1.0501, "{z} -> {next}");
        z = next;
        n += 1;
    }
    assert!((55..=60).contains(&n), "{n}");
}

#[test]
fn a_page_pinch_keeps_the_point_under_the_fingers() {
    // WebKit scrolls to (scroll − c) × ratio for the point c it is handed; the fingers' point at must stay put:
    // (scroll + at) × ratio − at.
    for (scroll, at, ratio) in [(0.0, 270.0, 1.05), (120.0, 40.0, 0.9), (300.0, 500.0, 2.0)] {
        let (c, _) = zoom::webkit_center(at, at, ratio);
        let webkit = (scroll - c) * ratio;
        let wanted = (scroll + at) * ratio - at;
        assert!(near(webkit, wanted), "{scroll} {at} {ratio}: {webkit} vs {wanted}");
    }
    assert_eq!(zoom::webkit_center(10.0, 10.0, 1.0), (0.0, 0.0));
    assert_eq!(zoom::webkit_center(10.0, 10.0, f64::NAN), (0.0, 0.0));
}
