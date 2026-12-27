//! Promises kept by delivered work (bug note 2026-11-17T17-24-39). "Waiting on Toby: Missed" listed promises that
//! were in fact finished (the Arsenal cleanup night of 15 Nov, the Fluid Speech Pro test of 14 Nov): a Scheduled
//! promise without a wake settled only by Toby's click, and nothing marked it kept when the night job's result came.
//!
//! A task's result, once delivered, becomes a Settled `shipped` row (the Goals job reads every delivered result and
//! writes it there, dated, with its proof). So the sweep (`guarantee::run`, every minute, and once at `install`) looks
//! for each Scheduled promise whose time has passed, unticked and not a wake's, a shipped row of the same work dated
//! after the promise was made and no earlier than `BEFORE_DUE_S` before its time. Such a promise is kept: it leaves
//! Scheduled (the row in Settled is the record) and so never shows as missed. A wake's item settles with its wake
//! (`wake_items`); a promise with no matching row still waits on Toby's Done or Drop.

use super::files::Root;
use super::plan;
use anyhow::Result;
use serde_json::{Map, Value};

/// Work settled this long before a promise's time can still be what kept it (a night job started early).
pub const BEFORE_DUE_S: i64 = 12 * 3600;

fn s<'a>(o: &'a Map<String, Value>, k: &str) -> &'a str { o.get(k).and_then(Value::as_str).unwrap_or("") }

/// The past-due open promises (not a wake's) that a shipped Settled row shows kept, with that row's title.
pub fn kept(scheduled: &Map<String, Value>, settled: &Map<String, Value>, now: i64) -> Vec<(String, String, String)> {
    let rows = plan::items(settled);
    let mut out = Vec::new();
    for i in plan::items(scheduled) {
        let Some(due) = i.get("due").and_then(Value::as_f64).map(|d| d as i64) else { continue };
        if due > now || i.get("done").and_then(Value::as_bool) == Some(true) || !s(&i, "wake").is_empty() { continue }
        let made = i.get("yes").and_then(|y| y.get("at")).and_then(Value::as_f64).map_or(0, |a| a as i64);
        let from = made.max(due - BEFORE_DUE_S);
        let found = rows.iter().find(|r| {
            let at = r.get("at").and_then(Value::as_f64).map_or(0, |a| a as i64);
            s(r, "kind") == "shipped" && at >= from && at <= now && !s(&i, "id").is_empty()
                && s(r, "scheduled_id") == s(&i, "id")
                && r.get("proof").is_some_and(|p| {
                    let Some(value)=p["value"].as_str() else {return false};
                    match p["kind"].as_str() {
                        Some("file")=>super::kept_report::file_of(value).is_some(),
                        Some("commit")=>crate::goals::proof::commit_exists(value),
                        _=>false,
                    }
                })
        });
        if let Some(r) = found { out.push((s(&i, "id").to_owned(), s(&i, "title").to_owned(), s(r, "title").to_owned())) }
    }
    out
}

/// The sweep's step: kept promises leave Scheduled (under the folder lock). Returns (promise, row) titles.
pub fn settle(root: &Root, now: i64) -> Result<Vec<(String, String)>> {
    root.locked(|| {
        let (Some(mut sched), Some(settled)) = (root.read("scheduled"), root.read(crate::goals::settled::ID)) else { return Ok(Vec::new()) };
        let found = kept(&sched, &settled, now);
        if found.is_empty() { return Ok(Vec::new()) }
        let ids: Vec<&str> = found.iter().map(|(id, _, _)| id.as_str()).collect();
        let its: Vec<Value> = plan::items(&sched).into_iter().filter(|i| !ids.contains(&s(i, "id"))).map(Value::Object).collect();
        sched.insert("items".into(), Value::Array(its));
        sched.insert("updated".into(), serde_json::json!(now));
        crate::goals::ops::write_list(root, "scheduled", &sched)?;
        Ok(found.into_iter().map(|(_, t, r)| (t, r)).collect())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn o(v: Value) -> Map<String, Value> { v.as_object().unwrap().clone() }

    /// The note's real cases (scheduled.json and settled.json of 17 Nov): two promises kept by shipped rows leave,
    /// the two with no such row stay, a promise still ahead and a wake's item are never touched.
    fn real() -> (Map<String, Value>, Map<String, Value>) {
        let sched = o(json!({"id": "scheduled", "list": "scheduled", "items": [
            {"id": "arsenal-cleanup-night-like-heimdall-s", "title": "Arsenal: cleanup night like Heimdall's", "done": false, "due": 1794780000,
             "yes": {"at": 1794666317, "by": "voice", "quote": "And you can do the same cleanup on Arsenal."}},
            {"id": "vella-test-fluid-speech-pro-against-the", "title": "Vella: test Fluid Speech Pro against the default, tonight", "done": false,
             "due": 1794693600, "yes": {"at": 1794671863, "by": "voice", "quote": "Should be scheduled then."}},
            {"id": "tonight-s-gpu-chain-decider-v7-taste-run", "title": "Tonight's GPU chain: Decider v7, taste runs, Kokoro, Klein speed", "done": false,
             "due": 1794693600, "yes": {"at": 1794671864, "by": "voice", "quote": "Should be scheduled then."}},
            {"id": "shadow-toby-deep-research-report-on-digi", "title": "Shadow Toby: deep research report on digital twins", "done": false,
             "due": 1794812400, "yes": {"at": 1794770627, "by": "voice", "quote": "run a deep, deep research in the night"}},
            {"id": "apps-weekly-release-of-heimdall-arsenal", "title": "Apps: weekly release of Heimdall, Arsenal and Vella prepared", "done": false,
             "due": 1795251600, "yes": {"at": 1794746228, "by": "voice", "quote": "every single week"}},
            {"id": "quota-watch-second-claude-account-20", "title": "Quota watch: second Claude account", "done": false, "due": 1795056592,
             "wake": "wake-397ae5", "yes": {"at": 1795051192, "by": "voice", "quote": "notify me if the quotas"}}]}));
        let settled = o(json!({"id": "settled", "list": "settled", "items": [
            {"title": "Decider v7 training started, memory ceiling raised", "kind": "shipped", "at": 1794688781},
            {"scheduled_id":"vella-test-fluid-speech-pro-against-the","proof":{"kind":"file","value":concat!(env!("CARGO_MANIFEST_DIR"),"/Cargo.toml")}, "title": "Fluid Speech Pro compared: no gain over Vella default", "kind": "shipped", "at": 1794711014},
            {"title": "Kokoro stopped cleanly at 55% for resume", "kind": "shipped", "at": 1794730146},
            {"title": "Shadow Toby data report delivered", "kind": "shipped", "at": 1794754555},
            {"title": "Tonight's training chain runs in order, GPU one job at a time", "kind": "decided", "at": 1794773952},
            {"title": "Kokoro Jarvis fine-tune finished, val loss 0.342", "kind": "shipped", "at": 1794779771},
            {"scheduled_id":"arsenal-cleanup-night-like-heimdall-s","proof":{"kind":"file","value":concat!(env!("CARGO_MANIFEST_DIR"),"/Cargo.toml")}, "title": "Arsenal cleanup merged, 2,657 tests pass", "kind": "shipped", "at": 1794781933},
            {"title": "Shadow Toby v0 trained past crash", "kind": "shipped", "at": 1794783044},
            {"title": "Arsenal: session slots free within half a second", "kind": "shipped", "at": 1794826136},
            {"title": "Shadow Toby: clean v3 report, 28% reason", "kind": "shipped", "at": 1795003005},
            {"title": "Twin: corpus sized, v4 plan written", "kind": "shipped", "at": 1794950438}]}));
        (sched, settled)
    }

    #[test]
    fn finished_night_jobs_are_kept_and_leave_the_missed_line() {
        let (sched, settled) = real();
        let now = 1795053639; // the sweep of 17 Nov 17:20
        let ids: Vec<String> = kept(&sched, &settled, now).into_iter().map(|(id, _, _)| id).collect();
        assert_eq!(ids, ["arsenal-cleanup-night-like-heimdall-s", "vella-test-fluid-speech-pro-against-the"]);
        // The guarantee then lists only what still has no proof of being done.
        let d = tempfile::tempdir().unwrap();
        let r = Root(d.path().to_path_buf());
        r.ensure().unwrap();
        crate::goals::ops::write_list(&r, "scheduled", &sched).unwrap();
        crate::goals::ops::write_list(&r, "settled", &settled).unwrap();
        let gone = settle(&r, now).unwrap();
        assert_eq!(gone.len(), 2);
        assert_eq!(gone[0], ("Arsenal: cleanup night like Heimdall's".to_owned(), "Arsenal cleanup merged, 2,657 tests pass".to_owned()));
        let left: Vec<String> = plan::items(&r.read("scheduled").unwrap()).into_iter().map(|i| i["id"].as_str().unwrap().to_owned()).collect();
        assert_eq!(left, ["tonight-s-gpu-chain-decider-v7-taste-run", "shadow-toby-deep-research-report-on-digi",
                          "apps-weekly-release-of-heimdall-arsenal", "quota-watch-second-claude-account-20"]);
        let (waiting, _) = super::super::guarantee::compute(&r.all(), now);
        let missed: Vec<&str> = waiting.iter().filter_map(|w| w["id"].as_str()).collect();
        assert_eq!(missed, ["missed:tonight-s-gpu-chain-decider-v7-taste-run", "missed:shadow-toby-deep-research-report-on-digi"]);
        assert!(settle(&r, now).unwrap().is_empty(), "once");
    }

    #[test]
    fn work_done_before_the_promise_or_long_before_its_time_does_not_keep_it() {
        let sched = o(json!({"items": [{"id": "p", "title": "Arsenal: cleanup night", "due": 1_000_000, "yes": {"at": 990_000}}]}));
        let row = |at: i64| o(json!({"items": [{"scheduled_id":"p","proof":{"kind":"file","value":concat!(env!("CARGO_MANIFEST_DIR"),"/Cargo.toml")}, "title": "Arsenal cleanup merged", "kind": "shipped", "at": at}]}));
        assert!(kept(&sched, &row(985_000), 1_100_000).is_empty(), "before the promise was made");
        assert_eq!(kept(&sched, &row(995_000), 1_100_000).len(), 1);
        assert!(kept(&sched, &row(995_000), 999_000).is_empty(), "not yet due: the promise waits for its time");
        let decided = o(json!({"items": [{"title": "Arsenal cleanup merged", "kind": "decided", "at": 995_000}]}));
        assert!(kept(&sched, &decided, 1_100_000).is_empty(), "a decision is not work done");
    }

    #[test]
    fn a_missing_file_or_unverified_commit_leaves_the_promise_open() {
        let (scheduled,mut settled)=real();
        for row in settled["items"].as_array_mut().unwrap() {
            if row["scheduled_id"]=="arsenal-cleanup-night-like-heimdall-s" {row["proof"]=json!({"kind":"commit","value":"invalid"});}
            else {row["proof"]=json!({"kind":"file","value":"/nonexistent/fixture"});}
        }
        assert!(kept(&scheduled,&settled,1795053639).is_empty());
    }
    #[test]
    fn a_matching_title_or_an_unproved_claim_cannot_close_a_promise() {
        let (scheduled, mut settled) = real();
        for row in settled["items"].as_array_mut().unwrap() {
            if row["scheduled_id"] == "arsenal-cleanup-night-like-heimdall-s" { row["proof"] = Value::Null; }
            else { row["scheduled_id"] = Value::Null; }
        }
        assert!(kept(&scheduled, &settled, 1795053639).is_empty());
    }
}
