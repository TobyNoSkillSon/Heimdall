//! Helper states against the islands audit's real cases (`lab/islands-audit/updates.jsonl`, 17 Nov), then the rules
//! one by one.

use super::*;
use serde_json::json;

fn at(t: &str) -> f64 { epoch(&json!(t)).unwrap() }

fn item(title: &str, status: &str, started: &str, updated: &str) -> Value {
    json!({"type": "subagent", "itemId": format!("item-{title}"), "title": title, "status": status, "startedAt": started, "updatedAt": updated})
}

fn thread(title: &str, status: &str, created: &str, updated: &str, settled: bool) -> Value {
    json!({"threadId": format!("t-{title}"), "parentThreadId": "p", "relationshipToParent": "subagent", "title": title, "status": status,
           "settled": settled, "createdAt": created, "updatedAt": updated})
}

/// The live case (island task-mediadesk-renders, thread mcp:2908c865-3462-4abc-810b-3ae52e381e42, 17 Nov): "Haiku:
/// space-series ideas with primary sources" ran 11:22:32-11:22:43Z and ended interrupted; 8 s later "Haiku: map of
/// space missions and moments" started. The updates at 12:23, 12:25, 12:27 and 12:30 local showed a red ✗ (the writer
/// was told "failed") and code's band said done. Now: replaced, never failed or done. The other helpers' start times
/// are illustrative; their states are the audit's truth at 11:23:09Z.
#[test]
fn the_space_series_helper_stopped_by_a_steer_is_replaced_never_failed_or_done() {
    let items = vec![
        item("Builder test: Opus on Ingenuity (same brief)", "completed", "2026-11-17T10:57:00Z", "2026-11-17T11:10:00Z"),
        item("Asset library: free CC0 models, materials, HDRIs (Haiku xhigh)", "completed", "2026-11-17T10:36:00Z", "2026-11-17T10:58:00Z"),
        item("Asset re-climb: Colosseum (Haiku xhigh)", "completed", "2026-11-17T11:09:00Z", "2026-11-17T11:15:00Z"),
        item("Asset re-climb: Eiffel (Haiku xhigh)", "completed", "2026-11-17T11:11:00Z", "2026-11-17T11:16:00Z"),
        item("Opus: finish the Mars helicopter Short", "running", "2026-11-17T11:20:10Z", "2026-11-17T11:23:00Z"),
        item("Opus: Eiffel Tower with real materials", "running", "2026-11-17T11:20:40Z", "2026-11-17T11:23:05Z"),
        item("Haiku: space-series ideas with primary sources", "interrupted", "2026-11-17T11:22:32Z", "2026-11-17T11:22:43Z"),
        item("Haiku: map of space missions and moments", "running", "2026-11-17T11:22:51Z", "2026-11-17T11:23:08Z"),
    ];
    // The sub-agent list said "interrupted" for it too (the writer's input mapped that to "failed").
    let threads = vec![thread("Haiku: space-series ideas with primary sources", "interrupted", "2026-11-17T11:22:32Z", "2026-11-17T11:22:43Z", true)];
    let hs = read(&items, &threads);
    assert_eq!(hs.len(), 8, "one helper per sub-agent: the list entry is the item's twin");
    let space = hs.iter().find(|h| h.title.starts_with("Haiku: space-series")).unwrap();
    assert_eq!(space.state, State::Replaced, "{space:?}");
    let now = at("2026-11-17T11:23:09Z");
    // The writer is told "replaced".
    let w = for_writer(&hs, now);
    let row = w.iter().find(|v| v["name"].as_str().unwrap().starts_with("Haiku: space-series")).unwrap();
    assert_eq!(row["state"], "replaced");
    assert!(w.iter().all(|v| v["state"] != "failed"), "{w:?}");
    // The band: the three working helpers lit, then the replaced one; no cross, and no tick on it.
    let rows = band_rows(&hs, now, 5.0 * 60.0, None);
    let marks: Vec<(&str, &str)> = rows.iter().map(|r| (r["title"].as_str().unwrap(), r["state"].as_str().unwrap())).collect();
    assert_eq!(marks, [("finish the Mars", "now"), ("Eiffel Tower with", "now"), ("map of space", "now"), ("space-series ideas with", "replaced")]);
    // At 12:30 local (11:30Z) the band still never says failed or done for it.
    let later = band_rows(&hs, at("2026-11-17T11:30:00Z"), 5.0 * 60.0, None);
    assert!(later.iter().all(|r| !(r["title"].as_str().unwrap().starts_with("space-series") && matches!(r["state"].as_str(), Some("failed" | "done")))), "{later:?}");
    // Counted in code: three working, four finished, one replaced, eight in all.
    assert_eq!(counts(&hs), json!({"working": 3, "finished": 4, "replaced": 1, "total": 8}));
}

/// The audit's second case (island task-social-hub, 14 Nov): "Comments that sound like the user" was interrupted at 14:18
/// local and no helper took its place; the island kept a red ✗ for it until at least 17:11 (the writer's input said
/// "failed", code's band "done"). Now: stopped, from the list entry alone.
#[test]
fn the_comments_helper_interrupted_on_14_nov_is_stopped_not_a_red_cross_for_three_hours() {
    let threads = vec![
        thread("Comments that sound like User", "interrupted", "2026-11-14T13:02:00Z", "2026-11-14T13:18:00Z", true),
        thread("Fix the Vella Short counter", "completed", "2026-11-14T14:40:00Z", "2026-11-14T15:21:00Z", true),
        thread("MediaDesk YouTube Shorts: Heimdall and Arsenal", "running", "2026-11-14T15:58:00Z", "2026-11-14T16:11:00Z", false),
    ];
    let hs = read(&[], &threads);
    let comments = hs.iter().find(|h| h.title.starts_with("Comments")).unwrap();
    assert_eq!(comments.state, State::Stopped);
    let now = at("2026-11-14T16:11:25Z");
    let w = for_writer(&hs, now);
    assert_eq!(w.iter().find(|v| v["name"].as_str().unwrap().starts_with("Comments")).unwrap()["state"], "stopped");
    assert!(w.iter().all(|v| v["state"] != "failed"));
    let rows = band_rows(&hs, now, 5.0 * 60.0, None);
    assert_eq!(rows[0]["state"], "now", "the Shorts helper works");
    assert!(rows.iter().all(|r| r["state"] != "failed"), "{rows:?}");
    let row = rows.iter().find(|r| r["title"].as_str().unwrap().starts_with("Comments")).unwrap();
    assert_eq!(row["state"], "stopped");
}

/// No clock decides a state: a helper thread idle and not settled is unknown however fresh; one T3 runs is working
/// however long ago it last changed; settled idle is finished; a question is waiting.
#[test]
fn list_entries_say_working_finished_failed_stopped_waiting_or_unknown_without_a_clock() {
    let k = |status: &str, settled: bool, extra: Value| {
        let mut v = json!({"status": status, "settled": settled, "updatedAt": "2026-10-22T12:29:59Z"});
        for (a, b) in extra.as_object().unwrap() { v[a] = b.clone() }
        v
    };
    assert_eq!(thread_state(&k("running", false, json!({"updatedAt": "2026-10-22T08:00:00Z"}))), State::Working);
    assert_eq!(thread_state(&k("idle", false, json!({}))), State::Unknown, "idle between turns: the data cannot tell");
    assert_eq!(thread_state(&k("idle", true, json!({}))), State::Finished);
    assert_eq!(thread_state(&k("completed", true, json!({"pendingRequestCount": 1}))), State::Finished, "a leftover request on a finished helper");
    assert_eq!(thread_state(&k("waiting", false, json!({}))), State::Waiting);
    // Bug note 2026-11-21T20-08-01: a helper whose turn ended while its own sub-agents run is working, not asking.
    assert_eq!(thread_state(&k("waiting", false, json!({"pendingBackgroundTasks": [{"kind": "subagent"}]}))), State::Working);
    assert_eq!(thread_state(&k("waiting", false, json!({"pendingBackgroundTasks": []}))), State::Working);
    assert_eq!(thread_state(&k("waiting", false, json!({"pendingRequestCount": 1, "pendingBackgroundTasks": [{"kind": "subagent"}]}))), State::Waiting);
    assert_eq!(thread_state(&k("failed", true, json!({}))), State::Failed);
    assert_eq!(thread_state(&k("cancelled", true, json!({}))), State::Stopped);
    assert_eq!(thread_state(&k("interrupted", true, json!({}))), State::Stopped);
    assert_eq!(thread_state(&k("strange", false, json!({}))), State::Unknown);
    assert_eq!(item_state("running"), State::Working);
    assert_eq!(item_state("interrupted"), State::Stopped);
    assert_eq!(item_state("completed"), State::Finished);
    assert_eq!(item_state("failed"), State::Failed);
    assert_eq!(item_state(""), State::Unknown);
}

/// Replaced needs a new start within 30 s of the stop; a stop with nothing after it, or a start a minute later, stays
/// stopped; a helper that started before the stopped one never replaces it.
#[test]
fn replaced_is_a_new_start_within_thirty_seconds_of_the_stop() {
    let items = |second_start: &str| vec![
        item("A", "interrupted", "2026-11-17T10:00:00Z", "2026-11-17T10:05:00Z"),
        item("B", "running", second_start, "2026-11-17T10:06:00Z"),
    ];
    let state_of_a = |second_start: &str| read(&items(second_start), &[]).into_iter().find(|h| h.title == "A").unwrap().state;
    assert_eq!(state_of_a("2026-11-17T10:05:20Z"), State::Replaced);
    assert_eq!(state_of_a("2026-11-17T10:04:50Z"), State::Replaced, "a start just before the stop's record counts too");
    assert_eq!(state_of_a("2026-11-17T10:06:00Z"), State::Stopped, "a minute later is no replacement");
    assert_eq!(state_of_a("2026-11-17T09:59:00Z"), State::Stopped, "an older helper replaces nothing");
    assert_eq!(read(&[item("A", "cancelled", "2026-11-17T10:00:00Z", "2026-11-17T10:05:00Z")], &[])[0].state, State::Stopped);
}

/// An item re-read by id is fresher than a list entry that says only idle; a list entry that asks wins; between a
/// working and an ended word the newer change wins.
#[test]
fn an_item_and_its_thread_merge_into_one_helper() {
    let one = |it: Value, th: Value| { let hs = read(&[it], &[th]); assert_eq!(hs.len(), 1, "{hs:?}"); hs[0].state };
    let it = |status: &str, updated: &str| item("Fresh review", status, "2026-11-17T10:00:00Z", updated);
    let th = |status: &str, updated: &str, settled: bool| thread("Fresh review", status, "2026-11-17T10:00:01Z", updated, settled);
    assert_eq!(one(it("running", "2026-11-17T10:01:00Z"), th("idle", "2026-11-17T10:09:00Z", false)), State::Working, "T3 lists native sub-agents idle while they work");
    assert_eq!(one(it("running", "2026-11-17T10:01:00Z"), th("completed", "2026-11-17T10:09:00Z", true)), State::Finished, "the newer end wins");
    assert_eq!(one(it("completed", "2026-11-17T10:09:00Z"), th("running", "2026-11-17T10:01:00Z", false)), State::Finished);
    assert_eq!(one(it("running", "2026-11-17T10:01:00Z"), th("waiting", "2026-11-17T10:02:00Z", false)), State::Waiting);
    // Two helpers of one name are two helpers.
    let hs = read(&[item("Judge", "completed", "2026-11-17T10:00:00Z", "2026-11-17T10:10:00Z"), item("Judge", "running", "2026-11-17T10:20:00Z", "2026-11-17T10:21:00Z")], &[]);
    assert_eq!(hs.iter().map(|h| (h.id.as_str(), h.state)).collect::<Vec<_>>(), [("a", State::Finished), ("b", State::Working)]);
}

/// The band: rows only while one works, waits or is unknown, or one ended within the linger; four rows at most; the
/// writer's names by id, never by position; the writer gets every helper (no cap of eight).
#[test]
fn the_band_shows_four_rows_by_id_and_the_writer_sees_every_helper() {
    let items: Vec<Value> = (0..11).map(|n| item(&format!("Lane {n}: audit area {n}"), if n < 7 { "completed" } else { "running" },
        &format!("2026-11-13T19:{:02}:00Z", 10 + n), &format!("2026-11-13T19:{:02}:00Z", 30 + n))).collect();
    let hs = read(&items, &[]);
    let now = at("2026-11-13T19:45:00Z");
    assert_eq!(for_writer(&hs, now).len(), 11, "every helper, no cap");
    assert_eq!(counts(&hs), json!({"working": 4, "finished": 7, "total": 11}));
    let names = json!([{"id": "i", "title": "Lane nine"}, {"title": "no id: ignored"}]);
    let rows = band_rows(&hs, now, 300.0, Some(&names));
    assert_eq!(rows.len(), BAND_ROWS);
    assert_eq!(rows.iter().map(|r| r["state"].as_str().unwrap()).collect::<Vec<_>>(), ["now"; 4]);
    assert_eq!(rows[1]["title"], "Lane nine", "the writer's name lands on its own helper");
    assert_eq!(rows[0]["title"], "audit area 7", "code's short name elsewhere");
    // All ended, the last over an hour ago: no rows.
    let done: Vec<Value> = (0..3).map(|n| item(&format!("D{n}"), "completed", "2026-11-13T18:00:00Z", "2026-11-13T18:30:00Z")).collect();
    assert!(band_rows(&read(&done, &[]), now, 300.0, None).is_empty());
    // A helper the data cannot read keeps the rows up, marked unknown.
    let unknown = read(&[], &[thread("Delegated lane", "idle", "2026-11-13T18:00:00Z", "2026-11-13T18:30:00Z", false)]);
    assert_eq!(band_rows(&unknown, now, 300.0, None)[0]["state"], "unknown");
}

#[test]
fn ids_are_letters_so_they_ground_no_number() {
    assert_eq!([0, 1, 25, 26, 27, 51, 52].map(letter_id), ["a", "b", "z", "ba", "bb", "bz", "ca"]);
}
