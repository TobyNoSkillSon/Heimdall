//! Bug note 2026-12-11T15-30-29: finished islands cling on screen. The scenario Toby met on 11 Dec, on a fake clock.

use super::*;
use crate::islands::binding::{Retire, DONE_SHOWN_FOR};
use serde_json::json;

fn obj(v: Value) -> Map<String, Value> { v.as_object().unwrap().clone() }

fn host() -> (tempfile::TempDir, crate::islands::Host) {
    let d = tempfile::tempdir().unwrap();
    let h = crate::islands::Host::new(Root(d.path().join("fi")), None);
    (d, h)
}

fn page(d: &tempfile::TempDir, name: &str) -> String {
    let p = d.path().join(name);
    std::fs::write(&p, "<h1>r</h1>").unwrap();
    p.to_string_lossy().into_owned()
}

fn screen(h: &crate::islands::Host, open: &[(&str, bool)]) {
    let m: Map<String, Value> = open.iter().map(|(id, o)| (id.to_string(), json!({"open": o}))).collect();
    crate::islands::files::write_atomic(&h.root.state(), &json!({"islands": m})).unwrap();
}

const TICK: Duration = Duration::from_secs(15);

/// 11 Dec: "iDream staff perks" finished about 15:11 with a page, its result was told, and it was still up at 15:30 as
/// a report island. Now a told job with a delivered file leaves like any other: no report island is left behind, and
/// its page is in Settled.
#[test]
fn a_told_job_with_a_page_leaves_without_a_report_island() {
    let (d, h) = host();
    let p = page(&d, "perks.html");
    h.root.put("task-perks", &obj(json!({"title": "iDream staff perks", "state": "done", "open": p, "started": 1000.0}))).unwrap();
    h.bindings.bind("task-perks", "th-perks");
    h.bindings.told("th-perks", 1200.0);
    screen(&h, &[("task-perks", false)]);
    let (mut retire, mut linger) = (Retire::default(), Linger::default());
    let mut gone = vec![];
    for _ in 0..5 {
        gone.extend(retire.tick(&h.root, &h.bindings, || false, TICK).into_iter().map(|(id, _)| id));
        gone.extend(linger.tick(&h.root, &h.bindings, || false, TICK));
    }
    assert_eq!(gone, ["task-perks"], "gone within a minute and a quarter of the result being told");
    assert!(h.root.read("task-perks").is_none(), "no report island stays behind");
    let settled = crate::goals::ops::current(&h.root, crate::goals::settled::ID).unwrap();
    assert_eq!(settled["items"].as_array().unwrap().len(), 1, "its page is in Settled");
}

/// A job that ended before its result was told still turns into its report island (so the page is not lost); the
/// report leaves a minute after the result is told, and an untold one after ten minutes Toby could see it.
#[test]
fn a_report_island_leaves_a_minute_after_its_result_is_told_or_after_ten_minutes_seen() {
    let (d, h) = host();
    let p = page(&d, "r.html");
    for id in ["task-a", "task-b"] {
        h.root.put(id, &obj(json!({"title": id, "state": "done", "open": p}))).unwrap();
        h.bindings.bind(id, &format!("th-{id}"));
    }
    screen(&h, &[("task-a", false), ("task-b", false)]);
    // Two minutes seen, nothing told yet: both become report islands.
    assert_eq!(Retire::default().tick(&h.root, &h.bindings, || false, DONE_SHOWN_FOR).len(), 2);
    assert!(crate::islands::kept_report::is_report(&h.root.read("task-a").unwrap()));
    let mut linger = Linger::default();
    let at = h.root.read("task-a").unwrap()["report"]["at"].as_f64().unwrap();
    h.bindings.told("th-task-a", at + 5.0);
    let mut gone = vec![];
    for _ in 0..5 { gone.extend(linger.tick(&h.root, &h.bindings, || false, TICK)) }
    assert!(gone.is_empty(), "within the minute: {gone:?}");
    gone.extend(linger.tick(&h.root, &h.bindings, || false, TICK));
    assert_eq!(gone, ["task-a"], "a minute after its result was told");
    for _ in 0..(REPORT_SHOWN_FOR.as_secs() / TICK.as_secs() - 6) { gone.extend(linger.tick(&h.root, &h.bindings, || false, TICK)) }
    assert_eq!(gone, ["task-a"], "task-b is not yet ten minutes seen");
    gone.extend(linger.tick(&h.root, &h.bindings, || false, TICK));
    assert_eq!(gone, ["task-a", "task-b"], "ten minutes seen, never told");
}

/// Never while open; closing starts the clock again; time with Toby away or the islands hidden does not count.
#[test]
fn an_open_island_never_leaves_and_time_away_does_not_count() {
    let (d, h) = host();
    let p = page(&d, "r.html");
    h.root.put("task-r", &obj(json!({"preset": "result", "title": "R", "open": p, "report": {"thread": "th", "at": 0}}))).unwrap();
    h.root.put("view-r.html", &obj(json!({"title": "R", "preset": "viewer", "path": p}))).unwrap();
    let mut linger = Linger::default();
    screen(&h, &[("task-r", true), ("view-r.html", true)]);
    let hours = |n: u64| n * 3600 / TICK.as_secs();
    for _ in 0..hours(3) { assert!(linger.tick(&h.root, &h.bindings, || false, TICK).is_empty(), "open: stays") }
    screen(&h, &[("task-r", false), ("view-r.html", false)]);
    for _ in 0..hours(12) { assert!(linger.tick(&h.root, &h.bindings, || true, TICK).is_empty(), "away all night: stays") }
    let mut gone = vec![];
    for _ in 0..hours(1) { gone.extend(linger.tick(&h.root, &h.bindings, || false, TICK)) }
    assert_eq!(gone, ["task-r", "view-r.html"], "both gone within his first hour back");
}

/// 12 Dec: the Applications viewer was up 24 hours. A viewer closed and untouched for an hour Toby could see it leaves;
/// Heimdall showing the page again starts it over; a viewer on a bound island (none today) is `Retire`'s.
#[test]
fn a_viewer_untouched_for_an_hour_leaves_and_showing_it_again_starts_it_over() {
    let (d, h) = host();
    let p = page(&d, "tracker.html");
    h.root.put("view-tracker.html", &obj(json!({"title": "Applications", "preset": "viewer", "path": p, "updated": 1.0}))).unwrap();
    h.root.put("goals", &obj(json!({"title": "Goals", "preset": "todo"}))).unwrap();
    screen(&h, &[("view-tracker.html", false), ("goals", false)]);
    let mut linger = Linger::default();
    let minutes = |n: u64| n * 60 / TICK.as_secs();
    for _ in 0..minutes(50) { assert!(linger.tick(&h.root, &h.bindings, || false, TICK).is_empty()) }
    h.root.put("view-tracker.html", &obj(json!({"updated": 2.0}))).unwrap();
    for _ in 0..minutes(50) { assert!(linger.tick(&h.root, &h.bindings, || false, TICK).is_empty(), "shown again: an hour from now") }
    let mut gone = vec![];
    for _ in 0..minutes(11) { gone.extend(linger.tick(&h.root, &h.bindings, || false, TICK)) }
    assert_eq!(gone, ["view-tracker.html"]);
    assert!(h.root.read("goals").is_some(), "plan lists are not touched");
}

/// Fresh review: a night job told to an empty room keeps its page as a report island until Toby has been back ten
/// minutes; the told grace never counts while he is away.
#[test]
fn a_job_told_while_toby_is_away_keeps_its_report_until_he_has_seen_it() {
    let (d, h) = host();
    let p = page(&d, "night.html");
    h.root.put("task-night", &obj(json!({"title": "Night run", "state": "done", "open": p, "started": 1000.0}))).unwrap();
    h.bindings.bind("task-night", "th-night");
    h.bindings.told("th-night", 1200.0);
    screen(&h, &[("task-night", false)]);
    let (mut retire, mut linger) = (Retire::default(), Linger::default());
    let mut gone = vec![];
    for _ in 0..5 { gone.extend(retire.tick(&h.root, &h.bindings, || true, TICK)) }
    assert_eq!(gone.len(), 1, "the job island leaves a minute after it was told");
    assert!(crate::islands::kept_report::is_report(&h.root.read("task-night").unwrap()), "its page stays as the report island");
    for _ in 0..(8 * 3600 / TICK.as_secs()) { assert!(linger.tick(&h.root, &h.bindings, || true, TICK).is_empty(), "away: stays") }
    let mut gone = vec![];
    for _ in 0..(REPORT_SHOWN_FOR.as_secs() / TICK.as_secs() - 1) { gone.extend(linger.tick(&h.root, &h.bindings, || false, TICK)) }
    assert!(gone.is_empty(), "the minute's grace does not apply: told before he was back");
    gone.extend(linger.tick(&h.root, &h.bindings, || false, TICK));
    assert_eq!(gone, ["task-night"], "ten minutes after he is back");
}

/// Fresh review: a reply Toby pulled out of the notch and a viewer he placed by hand are his to close.
#[test]
fn a_kept_reply_and_a_viewer_placed_by_hand_stay() {
    let (d, h) = host();
    let p = page(&d, "a.html");
    h.root.put("reply-1792596000123", &obj(json!({"title": "Reply", "preset": "viewer", "path": p, "origin": {"from": "notch"}}))).unwrap();
    h.root.put("view-left.html", &obj(json!({"title": "Pinned", "preset": "viewer", "path": p, "side": "left"}))).unwrap();
    h.root.put("view-placed.html", &obj(json!({"title": "Placed", "preset": "viewer", "path": p, "edgeY": 0.4}))).unwrap();
    h.root.put("view-plain.html", &obj(json!({"title": "Plain", "preset": "viewer", "path": p, "side": "right"}))).unwrap();
    screen(&h, &[("reply-1792596000123", false), ("view-left.html", false), ("view-placed.html", false), ("view-plain.html", false)]);
    let mut linger = Linger::default();
    let mut gone = vec![];
    for _ in 0..(3 * 3600 / TICK.as_secs()) { gone.extend(linger.tick(&h.root, &h.bindings, || false, TICK)) }
    assert_eq!(gone, ["view-plain.html"]);
}

#[test]
fn no_hardware_idle_query_without_a_viewer_or_report() {
    let (_d,h)=host();
    assert!(Linger::default().tick(&h.root,&h.bindings,||panic!("idle query"),TICK).is_empty());
}
