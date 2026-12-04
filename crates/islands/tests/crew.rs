//! The Crew island's data (`model/crew.rs`): the part read from the file, the rows' order, the graphic's counts, the
//! symbols, the fixed next-schedule clock, what counts as news while islands are hidden, and closing it.

use islands::jobj;
use islands::model::crew::{news, next_label, Crew, MateState, ISLAND};
use islands::model::due::Cal;
use islands::model::{Json, PlanList};
use serde_json::json;

fn crew(mates: serde_json::Value) -> Crew {
    Crew::parse(&jobj! {"type": "crew", "mates": mates}).expect("a crew part")
}
fn names(c: &Crew) -> Vec<&str> {
    c.rows().iter().map(|m| m.name.as_str()).collect()
}

/// Tonight's crew (15 Nov), as the registry has it.
fn tonight() -> serde_json::Value {
    json!([
        {"name": "Heimdall app", "role": "The app, its islands and voice", "state": "working"},
        {"name": "MediaDesk", "role": "Notes, becoming the one social manager", "state": "idle", "next": 1_800_000_000},
        {"name": "MediaDesk builder", "role": "Folding into MediaDesk", "state": "paused"},
        {"name": "YouTube channel", "role": "Shorts; folding into MediaDesk", "state": "idle"},
        {"name": "TrainingRig", "role": "Decider v7; Tiny Jarvis and taste models fold in", "state": "working"},
        {"name": "Library", "role": "The library, filed and searched", "state": "waiting", "last": "Should I re-index the arXiv shelf?"},
        {"name": "HeimdallPhone", "role": "The phone app", "state": "failed"},
        {"name": "3D spaces", "role": "Rooms rebuilt from photos", "state": "idle"},
    ])
}

#[test]
fn rows_put_whoever_needs_owner_first_and_keep_crew_order_otherwise() {
    let c = crew(tonight());
    assert_eq!(
        names(&c),
        ["Library", "HeimdallPhone", "Heimdall app", "MediaDesk", "MediaDesk builder", "YouTube channel", "TrainingRig", "3D spaces"]
    );
    // A crewmate starting or finishing work keeps its place.
    let mut v = tonight();
    v[1]["state"] = json!("working");
    v[0]["state"] = json!("idle");
    assert_eq!(names(&crew(v))[2..4], ["Heimdall app", "MediaDesk"]);
}

#[test]
fn the_graphic_counts_working_waiting_failed_and_idle_with_paused_as_idle() {
    assert_eq!(crew(tonight()).counts(), [2, 1, 1, 4]);
    assert_eq!(crew(json!([])).counts(), [0, 0, 0, 0]);
}

#[test]
fn the_part_reads_what_it_can_and_leaves_out_the_rest() {
    let c = crew(json!([
        {"name": "  Library  ", "role": "The   library\n filed", "state": "RUNNING", "next": 1_800_000_000_000i64},
        {"name": "library", "role": "a second Library is the same crewmate"},
        {"role": "no name"},
        {"name": "", "state": "working"},
        {"name": "Odd", "state": "sleeping", "last": "   "},
    ]));
    assert_eq!(c.mates.len(), 2);
    let l = &c.mates[0];
    assert_eq!((l.name.as_str(), l.role.as_deref(), l.state), ("Library", Some("The library filed"), MateState::Working));
    assert_eq!(l.next, Some(1_800_000_000.0), "milliseconds read as seconds");
    assert_eq!(c.mates[1].state, MateState::Idle, "an unknown state is idle");
    assert!(!c.mates[1].discloses(), "a blank result opens nothing");
    assert!(Crew::parse(&jobj! {"type": "timeline"}).is_none());
    let many: Vec<_> = (0..40).map(|k| json!({"name": format!("Mate {k}")})).collect();
    assert_eq!(crew(json!(many)).mates.len(), islands::model::crew::MAX_MATES);
}

#[test]
fn each_crewmate_gets_a_symbol_from_its_name() {
    let c = crew(tonight());
    let sym = |n: &str| c.mates.iter().find(|m| m.name == n).unwrap().symbol();
    assert_eq!(sym("Heimdall app"), "eye");
    assert_eq!(sym("MediaDesk"), "bubble.left.and.bubble.right");
    assert_eq!(sym("YouTube channel"), "play.rectangle");
    assert_eq!(sym("TrainingRig"), "chart.line.uptrend.xyaxis");
    assert_eq!(sym("Library"), "books.vertical");
    assert_eq!(sym("HeimdallPhone"), "iphone", "from its role: the phone app");
    assert_eq!(sym("3D spaces"), "cube");
    let own = crew(json!([{"name": "Zed", "icon": "star"}, {"name": "Zed two"}]));
    assert_eq!((own.mates[0].symbol().as_str(), own.mates[1].symbol().as_str()), ("star", "person"));
}

#[test]
fn the_next_schedule_is_a_clock_that_stays_true() {
    let cal = Cal::fixed("Europe/Warsaw", "en_GB");
    let now = cal.local(2026, 11, 15, 22, 0, 0).unwrap();
    assert_eq!(next_label(cal.local(2026, 11, 15, 23, 30, 0).unwrap(), now, &cal), "23:30");
    assert_eq!(next_label(cal.local(2026, 11, 16, 7, 0, 0).unwrap(), now, &cal), "Mon 07:00");
    assert_eq!(next_label(cal.local(2026, 11, 21, 10, 0, 0).unwrap(), now, &cal), "Sat 10:00");
    assert_eq!(next_label(cal.local(2026, 11, 26, 9, 0, 0).unwrap(), now, &cal), "26 Nov");
}

#[test]
fn only_a_crewmate_newly_failed_or_waiting_on_owner_is_news() {
    let parts = |v: serde_json::Value| -> Vec<Json> { vec![jobj! {"type": "crew", "mates": v}] };
    let base = parts(json!([{"name": "A", "state": "idle"}, {"name": "B", "state": "idle"}]));
    assert_eq!(news(&base, &parts(json!([{"name": "A", "state": "working"}, {"name": "B", "state": "idle"}]))), None);
    assert_eq!(news(&base, &parts(json!([{"name": "A", "state": "waiting"}, {"name": "B", "state": "idle"}]))), Some(false));
    assert_eq!(news(&base, &parts(json!([{"name": "A", "state": "waiting"}, {"name": "B", "state": "failed"}]))), Some(true));
    let waiting = parts(json!([{"name": "A", "state": "waiting"}]));
    assert_eq!(news(&waiting, &waiting), None, "still waiting is not new");
    assert_eq!(news(&waiting, &parts(json!([{"name": "A", "state": "idle"}]))), None, "answered is not news");
}

#[test]
fn closing_the_crew_island_hides_it_instead_of_removing_it() {
    let raw = jobj! {"id": ISLAND, "preset": "note", "title": "Crew", "expanded": true};
    let closed = PlanList::closed(ISLAND, &raw).expect("kept");
    assert_eq!((closed["hidden"].as_bool(), closed["expanded"].as_bool()), (Some(true), Some(false)));
    assert!(PlanList::closed("task-x", &jobj! {"preset": "note"}).is_none());
}

#[test]
fn a_crew_island_rewrite_flashes_only_for_news() {
    use islands::model::flash::{news as flash_news, News};
    use islands::model::Island;
    let isl = |state: &str| Island::new("crew", jobj! {"preset": "note", "title": "Crew", "parts": [{"type": "crew", "mates": [{"name": "A", "state": state}]}]});
    assert_eq!(flash_news(Some(&isl("idle")), &isl("working")), None);
    assert_eq!(flash_news(Some(&isl("idle")), &isl("waiting")), Some(News::Waiting));
    assert_eq!(flash_news(Some(&isl("working")), &isl("failed")), Some(News::Result));
}
