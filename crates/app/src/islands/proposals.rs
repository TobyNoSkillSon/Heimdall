//! Proposals, retired. From 2 Nov to 14 Dec a promise with a time that Heimdall or the plan refresher wanted in
//! Scheduled was drafted as a proposal card that waited in a queue for Toby's Yes (a click or `plan_edit` accept).
//! Toby, 14 Dec 22:42: no schedule proposal cards, queued suggestions or clickable acceptance anywhere. A time worth
//! suggesting is said in the conversation, and it is recorded only once he agrees in his own words: `plan_edit` add
//! (list scheduled, due, quote) or `schedule_wake` with `user_asked`.
//!
//! Goals took none since 15 Nov (Toby, 20:52, after clicking away eleven in a row: "you don't propose it, you just
//! actually just add it when I say something"); Settled never did. So nothing drafts a proposal any more: `propose`
//! refuses every list, a queue left in a list's file goes to the record whole (outcome "retired", the sweep, once),
//! and a click on a card drawn before that changes nothing (`responses`). Promises, goals and items already in a list
//! are never touched here. The record (`<root>/record/proposals.jsonl`) keeps every old proposal.

use super::files::Root;
use crate::goals::ops::{current, write_list};
use anyhow::{bail, Result};
use serde_json::{json, Map, Value};

/// An unanswered proposal was archived this long after it first showed (readers of an old queue still use it).
pub const EXPIRE_S: i64 = 48 * 3600;
/// Why a Goals draft is refused (every writer that drafted one: the agent, the Goals job, the clean slate).
pub const NO_GOALS: &str = "Goals take no proposals: a goal is added only when the user points at one, from their own words (plan_edit add, list goals, item, quote)";
/// Why a Scheduled draft, a voice accept or a decline is refused (14 Dec).
pub const NO_SCHEDULED: &str = "Scheduled takes no proposals: say the time you suggest in one short line, and only once the user agrees in their own words add it (action add, list scheduled, item, due, quote: their exact words) or set schedule_wake with user_asked. Never put it on a card or button";

fn s<'a>(o: &'a Map<String, Value>, k: &str) -> &'a str { o.get(k).and_then(Value::as_str).unwrap_or("") }

/// A drafted item. Every draft is refused (`propose`); kept so old callers and records read the same.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Draft {
    pub list: String,
    pub kind: String,
    pub title: String,
    pub goal: String,
    pub due: Option<i64>,
    pub icon: String,
    pub about: String,
    pub why: String,
    pub by: String,
    pub ongoing: bool,
}

/// Is this proposal past its two days? Only one Toby has seen can be (`shown` absent: queued, or never drawn to him).
pub fn expired(p: &Map<String, Value>, now: i64) -> bool {
    p.get("shown").and_then(Value::as_i64).is_some_and(|t| now - t >= EXPIRE_S)
}

/// The list's queue as objects (an old one, until the sweep retires it).
pub fn queue(o: &Map<String, Value>) -> Vec<Map<String, Value>> {
    o.get("proposals").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_object).cloned().collect()
}

/// The first queued proposal not past its two days, and how many wait behind it.
pub fn front(o: &Map<String, Value>, now: i64) -> (Option<Map<String, Value>>, usize) {
    let live: Vec<Map<String, Value>> = queue(o).into_iter().filter(|p| !expired(p, now)).collect();
    let n = live.len().saturating_sub(1);
    (live.into_iter().next(), n)
}

pub fn record_dir(root: &Root) -> std::path::PathBuf { root.0.join("record") }
fn record_file(root: &Root) -> std::path::PathBuf { record_dir(root).join("proposals.jsonl") }

/// One line in the record: an archived, declined, stale or retired proposal.
pub fn record(root: &Root, list: &str, p: &Map<String, Value>, outcome: &str, now: i64) -> Result<()> {
    use std::io::Write;
    std::fs::create_dir_all(record_dir(root))?;
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(record_file(root))?;
    writeln!(f, "{}", json!({"list": list, "proposal": p, "outcome": outcome, "at": now}))?;
    Ok(())
}

/// Titles in the record for `list`.
pub fn recorded(root: &Root, list: &str) -> Vec<String> {
    let Ok(t) = std::fs::read_to_string(record_file(root)) else { return Vec::new() };
    t.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["list"] == list)
        .filter_map(|v| v["proposal"]["title"].as_str().map(str::to_owned)).collect()
}

/// The title of a proposal by its id, from the list's old queue or the record: what a click on an old card names.
pub fn title_of(root: &Root, list: &str, id: &str) -> Option<String> {
    if id.is_empty() { return None }
    if let Some(p) = root.read(list).iter().flat_map(queue).find(|p| s(p, "id") == id) { return Some(s(&p, "title").to_owned()) }
    let t = std::fs::read_to_string(record_file(root)).ok()?;
    t.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["list"] == list && v["proposal"]["id"] == id)
        .and_then(|v| v["proposal"]["title"].as_str().map(str::to_owned))
}

/// Why a draft is refused: always. Goals since 15 Nov, Scheduled since 14 Dec, Settled never took one.
fn refuse(d: &Draft) -> String {
    match d.list.as_str() {
        "goals" => NO_GOALS.into(),
        "scheduled" => NO_SCHEDULED.into(),
        l => format!("{l} takes no proposals (Settled fills only from proof)"),
    }
}

/// The one door every writer that drafted a proposal went through (the agent's `plan_edit`, the plan refresher, the
/// Goals job, the slate). It refuses every draft, so nothing queues a suggestion, whoever calls it.
pub fn propose(_root: &Root, d: &Draft, _now: i64) -> Result<(String, bool)> {
    bail!("{}", refuse(d))
}

/// `propose` on a list already in hand: refused the same way, and `o` is left as it was.
pub fn push_in(_o: &mut Map<String, Value>, d: &Draft, _recorded: &[String], _now: i64) -> Result<(String, bool)> {
    bail!("{}", refuse(d))
}

/// Takes a queue left in a list (under the caller's folder lock; the caller writes `o`): every entry goes to the
/// record as "stale" and nothing in the list's items, goals or tasks changes. Returns the titles that left.
pub fn prune_stale_in(root: &Root, o: &mut Map<String, Value>, list: &str, now: i64) -> Vec<String> {
    let q = queue(o);
    if q.is_empty() { return Vec::new() }
    o.remove("proposals");
    q.iter().map(|p| { let _ = record(root, list, p, "stale", now); s(p, "title").to_owned() }).collect()
}

/// A queue left in `list`'s file goes to the record whole, outcome "retired", never shown or answered; the list's
/// promises, goals and items stay exactly as they are. Goals read through their closed copy as before (15 Nov);
/// Scheduled only from its own file, so a closed list is never rewritten or reopened. Returns the titles that left.
pub fn retire(root: &Root, list: &str, now: i64) -> Result<Vec<String>> {
    root.locked(|| {
        let found = if list == "goals" { current(root, list) } else { root.read(list) };
        let Some(mut o) = found else { return Ok(Vec::new()) };
        let q = queue(&o);
        if q.is_empty() { return Ok(Vec::new()) }
        for p in &q { record(root, list, p, "retired", now)? }
        o.remove("proposals");
        write_list(root, list, &o)?;
        Ok(q.iter().map(|p| s(p, "title").to_owned()).collect())
    })
}

/// What one sweep retired on a list.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Swept { pub retired: Vec<String> }

/// The sweep (`guarantee::run`): an old queue in Goals or Scheduled is retired into the record. Writes only a list
/// that held one. Returns per list what left.
pub fn sweep(root: &Root, now: i64) -> Result<Vec<(&'static str, Swept)>> {
    let mut out = Vec::new();
    for l in ["goals", "scheduled"] {
        let retired = retire(root, l, now)?;
        if !retired.is_empty() { out.push((l, Swept { retired })) }
    }
    Ok(out)
}

/// `plan_edit show`'s lines for an old queue still in a list (empty once the sweep has run).
pub fn text(o: &Map<String, Value>, now: i64) -> String {
    let (f, _) = front(o, now);
    let mut out = String::new();
    for p in queue(o).iter().filter(|p| !expired(p, now)) {
        let on = f.as_ref().is_some_and(|f| f["id"] == p["id"]);
        let mut l = format!("- proposal {} · {}", s(p, "id"), s(p, "title"));
        if !s(p, "kind").is_empty() { l.push_str(&format!(" · {}", s(p, "kind"))) }
        if !s(p, "goal").is_empty() { l.push_str(&format!(" · goal {}", s(p, "goal"))) }
        if let Some(d) = p.get("due").and_then(Value::as_i64).and_then(|d| chrono::DateTime::from_timestamp(d, 0)) {
            l.push_str(&format!(" · due {}", d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M")));
        }
        l.push_str(if on { " · on screen" } else { " · queued" });
        out.push_str(&l);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> (tempfile::TempDir, Root) {
        let d = tempfile::tempdir().unwrap();
        let r = Root(d.path().to_path_buf());
        r.ensure().unwrap();
        (d, r)
    }
    fn goal(title: &str) -> Draft { Draft { list: "goals".into(), kind: "goal".into(), title: title.into(), icon: "briefcase".into(), by: "heimdall".into(), ..Draft::default() } }
    fn promise(title: &str, due: i64) -> Draft { Draft { list: "scheduled".into(), title: title.into(), due: Some(due), by: "heimdall".into(), ..Draft::default() } }

    /// Toby, 15 Nov 20:52 ("you don't propose it, you just actually just add it when I say something"): nobody can
    /// draft a Goals proposal (a goal or a step, from the agent, the Goals job or the slate), and a queue left from
    /// before is retired into the record by the sweep, once, the goals untouched.
    #[test]
    fn goals_take_no_proposals_and_an_old_queue_is_retired_into_the_record() {
        let (_d, r) = root();
        r.put("goals", json!({"preset": "todo", "list": "goals", "items": [],
            "goals": [{"id": "g-job", "title": "Get a job", "state": "active", "tasks": [{"id": "t1", "title": "CV sent", "state": "done"}]}],
            "proposals": [{"id": "t-1", "title": "Prepare CV drafts", "kind": "step", "goal": "g-job", "proposed": 1, "front": 1},
                          {"id": "g-x", "title": "Learn Polish cooking", "kind": "goal", "proposed": 2}]}).as_object().unwrap()).unwrap();
        for d in [goal("Ship Vireo"), Draft { kind: "step".into(), goal: "g-job".into(), title: "Mock interview".into(), ..goal("") },
                  Draft { kind: "complete".into(), goal: "g-job".into(), title: "Get a job looks done: close it?".into(), ..goal("") }] {
            assert_eq!(propose(&r, &d, 10).unwrap_err().to_string(), NO_GOALS, "{d:?}");
        }
        let out = sweep(&r, 20).unwrap();
        assert_eq!(out, [("goals", Swept { retired: vec!["Prepare CV drafts".into(), "Learn Polish cooking".into()] })]);
        let o = r.read("goals").unwrap();
        assert!(queue(&o).is_empty() && o.get("proposals").is_none());
        assert_eq!(o["goals"][0]["tasks"][0]["title"], "CV sent", "the goals and their history stay");
        let rec = std::fs::read_to_string(record_file(&r)).unwrap();
        assert_eq!(rec.lines().filter(|l| l.contains("\"retired\"")).count(), 2);
        assert!(sweep(&r, 21).unwrap().is_empty(), "once");
    }

    /// Toby, 14 Dec 22:42: no schedule proposal cards, queued suggestions or clickable acceptance anywhere. Every
    /// draft for Scheduled is refused, whoever drafts it and whatever it carries, and nothing is written.
    #[test]
    fn scheduled_takes_no_proposals_from_anyone() {
        let (_d, r) = root();
        for by in ["heimdall", "refresher", "goals", "slate"] {
            let d = Draft { by: by.into(), why: "Toby said tomorrow".into(), ..promise("Release: check model licences", 9_000_000_000) };
            assert_eq!(propose(&r, &d, 100).unwrap_err().to_string(), NO_SCHEDULED, "{by}");
        }
        let mut o = crate::islands::plan::fresh("scheduled");
        let before = o.clone();
        assert!(push_in(&mut o, &promise("Dentist", 9_000_000_000), &[], 100).is_err());
        assert_eq!(o, before, "nothing queued in a list in hand");
        assert!(propose(&r, &Draft { list: "settled".into(), title: "Done".into(), ..Draft::default() }, 0).is_err());
        assert!(r.read("scheduled").is_none() && recorded(&r, "scheduled").is_empty(), "nothing written");
    }

    /// An old Scheduled queue is retired into the record by the sweep, once; the confirmed promises beside it (a
    /// spoken yes, a wake Toby asked for) keep every field. A closed Scheduled list is not rewritten.
    #[test]
    fn an_old_scheduled_queue_is_retired_and_confirmed_promises_stay() {
        let (_d, r) = root();
        let items = json!([
            {"id": "s-gym", "title": "Gym", "done": false, "due": 9_000_000_000_i64, "yes": {"by": "voice", "at": 5, "quote": "put the gym at six"}},
            {"id": "w-1", "title": "Check the build", "done": false, "due": 9_000_000_100_i64, "wake": "wake-1"}]);
        r.put("scheduled", json!({"preset": "todo", "list": "scheduled", "items": items,
            "proposals": [{"id": "s-a", "title": "Send the invoice", "due": 9_000_000_000_i64, "proposed": 1, "front": 1, "shown": 2},
                          {"id": "s-b", "title": "Call the bank", "due": 9_000_000_000_i64, "proposed": 3}]}).as_object().unwrap()).unwrap();
        let out = sweep(&r, 50).unwrap();
        assert_eq!(out, [("scheduled", Swept { retired: vec!["Send the invoice".into(), "Call the bank".into()] })]);
        let o = r.read("scheduled").unwrap();
        assert!(o.get("proposals").is_none());
        assert_eq!(o["items"], items, "confirmed promises keep every field");
        assert_eq!(recorded(&r, "scheduled"), ["Send the invoice", "Call the bank"]);
        assert_eq!(title_of(&r, "scheduled", "s-b").as_deref(), Some("Call the bank"), "an old card's title is still found");
        assert!(sweep(&r, 51).unwrap().is_empty(), "once");
        // Nothing there, nothing written: an untouched list keeps its bytes.
        let bytes = std::fs::read(r.file("scheduled")).unwrap();
        assert!(sweep(&r, 52).unwrap().is_empty());
        assert_eq!(std::fs::read(r.file("scheduled")).unwrap(), bytes);
    }

    #[test]
    fn prune_takes_an_old_queue_into_the_record_and_leaves_the_goals() {
        let (_d, r) = root();
        let mut o = json!({"goals": [{"id": "g", "title": "Ship"}], "proposals": [{"id": "t-1", "title": "Old step"}]}).as_object().unwrap().clone();
        assert_eq!(prune_stale_in(&r, &mut o, "goals", 7), ["Old step"]);
        assert!(o.get("proposals").is_none() && o["goals"][0]["title"] == "Ship");
        assert!(prune_stale_in(&r, &mut o, "goals", 8).is_empty());
    }
}
