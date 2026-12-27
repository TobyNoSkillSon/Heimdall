//! Scheduled items for wakes that carry out the user's own request (bug note 2026-11-14T16-58-00). Toby, 16:57: "I
//! don't understand why is it not scheduled? Should be scheduled then." Heimdall had queued the work he asked for
//! only as its own `schedule_wake`, which he never sees.
//!
//! A `schedule_wake` with `user_asked` (their words) adds one Scheduled item from the same call: the title (`item`, or
//! the note's first line), the wake's time as `due`, their words as the yes, and `wake: <id>` linking the two. When the
//! wake is delivered or cancelled the item goes (bug note 2026-11-17T17-24-39: a delivered wake's item used to stay
//! ticked, and the quota watch Heimdall re-arms every two to three hours left about 45 "· done" lines in Scheduled).
//! A re-armed recurring wake (the same words of theirs, the same request) takes over its own item in place: one line,
//! at the new time. A wake without `user_asked` adds nothing.
//! The item's own "due" event says nothing to the agent (`responses.rs`): the wake brings the work.

#[path = "../../../islands/src/model/schedule.rs"]
pub(crate) mod schedule;

use super::{files::Root, plan};
use anyhow::Result;
use serde_json::{json, Map, Value};

/// Longest title taken from the note when the call gives no `item`.
const TITLE_CHARS: usize = 64;

/// The title for the item: `item`, else the note's first line, cut at a word to `TITLE_CHARS`.
pub fn title(item: Option<&str>, message: &str) -> String {
    if let Some(t) = item.map(str::trim).filter(|t| !t.is_empty()) {
        return t.chars().take(100).collect();
    }
    let first = message.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("Scheduled work");
    if first.chars().count() <= TITLE_CHARS { return first.to_owned() }
    let cut: String = first.chars().take(TITLE_CHARS - 1).collect();
    let cut = cut.rsplit_once(' ').map_or(cut.as_str(), |(head, _)| head).trim_end_matches([',', ';', ':', '-', ' ']);
    format!("{cut}…")
}

/// Add the Scheduled item for wake `wake` (due at `due_s`, Unix seconds) once: a replayed call finds it by the link
/// and adds nothing. Returns the line for the agent.
pub fn add(root: &Root, wake: &str, due_s: i64, title: &str, quote: &str, now: i64) -> Result<String> {
    let quote = crate::goals::ops::cap(quote.trim(), 200);
    plan::edit_list(root, "scheduled", |its| {
        if let Some(i) = its.iter().find(|i| i.get("wake").and_then(Value::as_str) == Some(wake)) {
            return Ok(format!("It is in {}'s Scheduled list as '{}'.", super::user(), i.get("title").and_then(Value::as_str).unwrap_or(title)));
        }
        // Bug note 2026-11-17T17-24-39: a re-armed recurring wake replaces its own item (same words, same request).
        if let Some(i) = its.iter_mut().find(|i| rearms(i, title, &quote)) {
            i.insert("title".into(), json!(title));
            i.insert("done".into(), json!(false));
            i.insert("due".into(), json!(due_s));
            i.insert("yes".into(), json!({"by": "voice", "at": now, "quote": quote}));
            i.insert("wake".into(), json!(wake));
            i.remove("told");
            i.remove("wake_state");
            i.remove("repeat_ms");
            return Ok(format!("It stays one line in {}'s Scheduled list as '{title}', now at the new time.", super::user()));
        }
        let mut new = Map::new();
        new.insert("id".into(), json!(plan::unique_id(title, its)));
        new.insert("title".into(), json!(title));
        new.insert("done".into(), json!(false));
        new.insert("due".into(), json!(due_s));
        new.insert("yes".into(), json!({"by": "voice", "at": now, "quote": quote}));
        new.insert("wake".into(), json!(wake));
        its.push(new);
        Ok(format!("It shows in {}'s Scheduled list as '{title}'.", super::user()))
    })
}

// ---- one line per recurring wake (bug note 2026-11-17T17-24-39) ----
/// The item is a wake's whose request this new wake re-arms: its wake is known for certain to be over without having
/// run (`wake_state` `failed`, or `missing` from the wake store), and both the title and the user's original words
/// match exactly once normalised. A pending, sending (`sent`) or unverified item (no state yet, or `unavailable`) is
/// never consumed, and similar but different wording is a separate request: "Shorts: post Mars helicopter at 12:00"
/// and "Shorts: post Venus at 15:00", said in one breath, are two, and so are "Decider v7" and "Decider v9".
fn rearms(i: &Map<String, Value>, title: &str, quote: &str) -> bool {
    use crate::goals::ops::normalise;
    if i.get("wake").and_then(Value::as_str).is_none_or(|w| w.trim().is_empty()) { return false }
    if !matches!(i.get("wake_state").and_then(Value::as_str), Some("failed" | "missing")) { return false }
    let old_quote = i.get("yes").and_then(|y| y.get("quote")).and_then(Value::as_str).unwrap_or("");
    let old_title = i.get("title").and_then(Value::as_str).unwrap_or("");
    let (quote, title) = (normalise(quote), normalise(title));
    !quote.is_empty() && !title.is_empty() && normalise(old_quote) == quote && normalise(old_title) == title
}

/// The wake left pending for good, `delivered` or `cancelled`: its item leaves Scheduled, which shows only what is
/// still ahead (the contract's "clears itself when the wake is delivered or cancelled"). Returns whether an item changed.
pub fn settle(root: &Root, wake: &str, state: &str) -> Result<bool> {
    if let Some(path) = live_store(root) {
        return sync(root, &path).map(|n| n > 0);
    }
    if !matches!(state, "delivered" | "cancelled") { return Ok(false) }
    let linked = |i: &Map<String, Value>| i.get("wake").and_then(Value::as_str) == Some(wake);
    if !root.read("scheduled").map(|o| plan::items(&o)).unwrap_or_default().iter().any(linked) { return Ok(false) }
    plan::edit_list(root, "scheduled", |its| {
        let before = its.len();
        its.retain(|i| !linked(i));
        Ok(its.len() != before)
    })
}

/// The marker of the one clean-up of done lines (`clean_done_once`), kept in `scheduled.json`.
const CLEANED_KEY: &str = "cleaned";
const CLEANED: &str = "done-lines-2026-11-19";

/// Review 19 Nov (S9): every item the clean-up removes is written here first, in the islands data folder beside
/// `scheduled.json`, so nothing is lost (`restore` it by copying items back into the list).
pub const CLEANUP_BACKUP: &str = "scheduled-cleanup-2026-11-19.json";
/// Review 19 Nov (S9): a tick of the user's own this recent is never cleaned up.
pub const OWN_TICK_KEEP_S: i64 = 24 * 3600;

/// Review 19 Nov (S9): the user may have ticked this item themself within `OWN_TICK_KEEP_S`: their click stamped it
/// (`ticked_by`/`ticked_at`, `plan::tick_by_user`), or an item that is not a wake's carries no stamp (ticked before
/// stamps existed) and was due within that time or has no time.
fn own_recent_tick(i: &Map<String, Value>, now: i64) -> bool {
    if i.get("ticked_by").and_then(Value::as_str) == Some(plan::TICKED_BY_USER) {
        return i.get("ticked_at").and_then(Value::as_f64).is_none_or(|t| now - (t as i64) < OWN_TICK_KEEP_S);
    }
    let wake = i.get("wake").and_then(Value::as_str).is_some_and(|w| !w.is_empty());
    !wake && i.get("ticked_at").is_none() && i.get("due").and_then(Value::as_f64).is_none_or(|d| now - (d as i64) < OWN_TICK_KEEP_S)
}

/// Once (marked in the list): the done lines the old settle left behind go, every ticked item whose time has passed.
/// An open item, any item still ahead even if ticked, and one the user may have ticked themself in the last 24 hours
/// (`own_recent_tick`) stay. Every item that goes is written to `CLEANUP_BACKUP` first; if that write fails nothing
/// goes (review 19 Nov, S9). Returns how many went.
pub fn clean_done_once(root: &Root, now: i64) -> Result<usize> {
    root.locked(|| {
        // The list on disk only: a closed list is cleaned at a later load, never rewritten from its kept copy here.
        let Some(mut o) = root.read("scheduled") else { return Ok(0) };
        if o.get(CLEANED_KEY).and_then(Value::as_str) == Some(CLEANED) { return Ok(0) }
        let (mut keep, mut gone_items) = (vec![], vec![]);
        for i in plan::items(&o) {
            let done = i.get("done").and_then(Value::as_bool) == Some(true);
            let ahead = i.get("due").and_then(Value::as_f64).is_some_and(|d| d as i64 > now);
            if !done || ahead || own_recent_tick(&i, now) { keep.push(i) } else { gone_items.push(i) }
        }
        let gone = gone_items.len();
        if gone > 0 {
            // Added to what an earlier, interrupted run kept, never over it.
            let path = root.0.join(CLEANUP_BACKUP);
            let mut kept: Vec<Value> = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .and_then(|v| v.get("items").and_then(Value::as_array).cloned()).unwrap_or_default();
            kept.extend(gone_items.into_iter().map(Value::Object));
            let body = serde_json::to_vec_pretty(&json!({"list": "scheduled", "removed_at": now, "why": "one-time clean-up of done lines (bug note 2026-11-17T17-24-39)", "items": kept}))?;
            let tmp = path.with_extension("json.tmp");
            std::fs::write(&tmp, &body).and_then(|_| std::fs::rename(&tmp, &path))
                .map_err(|e| anyhow::anyhow!("Scheduled clean-up backup {} not written, nothing removed: {e}", path.display()))?;
        }
        let its = keep;
        o.insert("items".into(), Value::Array(its.into_iter().map(Value::Object).collect()));
        o.insert(CLEANED_KEY.into(), json!(CLEANED));
        if gone > 0 { o.insert("updated".into(), json!(now)); }
        crate::goals::ops::write_list(root, "scheduled", &o)?;
        Ok(gone)
    })
}
// ---- end one line per recurring wake ----

/// Wakes settled before the islands host was up (a late delivery at startup): settled by `drain` at `install`
/// (night 1115 review S3), so the item does not sit open and overdue until the next wake tool call.
static EARLY: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

/// Remember a settle that came before the host (see `EARLY`).
pub fn queue_early(wake: &str, state: &str) {
    EARLY.lock().unwrap_or_else(|e| e.into_inner()).push((wake.to_owned(), state.to_owned()));
}

/// Settle what `queue_early` kept; returns how many items changed.
pub fn drain(root: &Root) -> usize {
    let early: Vec<_> = std::mem::take(&mut *EARLY.lock().unwrap_or_else(|e| e.into_inner()));
    early.into_iter().filter(|(w, st)| settle(root, w, st).unwrap_or_else(|e| { eprintln!("Scheduled item for wake {w}: {}", super::short_error(&e)); false })).count()
}

/// Reconcile known deliveries and cancellations. Missing rows are never evidence of cancellation.
/// Failed reads leave their items open for retry. Finish the other lookups before reporting the first error.
pub fn reconcile(root: &Root, state: impl Fn(&str) -> Result<Option<String>>) -> Result<usize> {
    if let Some(path) = live_store(root) { return sync(root, &path) }
    let open: Vec<String> = root.read("scheduled").map(|o| plan::items(&o)).unwrap_or_default().into_iter()
        .filter(|i| i.get("done").and_then(Value::as_bool) != Some(true))
        .filter_map(|i| i.get("wake").and_then(Value::as_str).filter(|w| !w.trim().is_empty()).map(str::to_owned))
        .collect();
    let mut changed = 0;
    let mut first_error = None;
    for wake in open {
        let s = match state(&wake) {
            Ok(Some(s)) => s,
            Ok(None) => continue,
            Err(e) => {
                first_error.get_or_insert(e);
                continue;
            }
        };
        if s != "pending" && settle(root, &wake, &s)? { changed += 1 }
    }
    first_error.map_or(Ok(changed), Err)
}

/// Whether a Scheduled item is a wake's (its due time is the wake's, which tells the agent itself).
pub fn is_wake_item(root: &Root, item_id: &str) -> bool {
    root.read("scheduled").map(|o| plan::items(&o)).unwrap_or_default().into_iter()
        .any(|i| i.get("id").and_then(Value::as_str) == Some(item_id) && i.get("wake").and_then(Value::as_str).is_some_and(|w| !w.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> (tempfile::TempDir, Root) {
        let d = tempfile::tempdir().unwrap();
        let r = Root(d.path().to_path_buf());
        (d, r)
    }
    fn scheduled(r: &Root) -> Vec<Map<String, Value>> { r.read("scheduled").map(|o| plan::items(&o)).unwrap_or_default() }

    #[test]
    fn a_wake_for_his_request_shows_in_scheduled_with_his_words_and_time_once() {
        let (_d, r) = root();
        let t = title(None, "Run the Fluid Speech Pro test while the Mac is free\nthen report");
        assert_eq!(t, "Run the Fluid Speech Pro test while the Mac is free");
        add(&r, "wake-e04d08", 1_794_000_000, &t, "for the night when there is free time", 1_793_990_000).unwrap();
        add(&r, "wake-e04d08", 1_794_000_000, &t, "for the night when there is free time", 1_793_990_000).unwrap();
        let items = scheduled(&r);
        assert_eq!(items.len(), 1, "a replay adds nothing: {items:?}");
        assert_eq!(items[0]["title"], t);
        assert_eq!(items[0]["due"], 1_794_000_000);
        assert_eq!(items[0]["wake"], "wake-e04d08");
        assert_eq!(items[0]["yes"]["quote"], "for the night when there is free time");
        assert!(is_wake_item(&r, items[0]["id"].as_str().unwrap()));
    }

    #[test]
    fn reconcile_keeps_failed_pending_and_unlinked_items_and_retries() {
        let (_d, r) = root();
        for id in ["failed", "pending", "delivered", "missing"] {
            add(&r, id, 100, id, id, 0).unwrap();
        }
        plan::edit_list(&r, "scheduled", |items| {
            items.push(json!({"id":"plain", "title":"Plain", "done":false}).as_object().unwrap().clone());
            Ok(())
        }).unwrap();
        let err = reconcile(&r, |id| match id {
            "failed" => anyhow::bail!("store unavailable"),
            "pending" | "delivered" => Ok(Some(id.into())),
            "missing" => Ok(None),
            _ => panic!("unexpected lookup: {id}"),
        }).unwrap_err();
        assert_eq!(err.to_string(), "store unavailable");
        let left = scheduled(&r);
        assert_eq!(left.len(), 4);
        assert!(left.iter().any(|i| i.get("wake") == Some(&json!("failed"))));
        assert!(left.iter().any(|i| i.get("wake") == Some(&json!("pending"))));
        assert!(left.iter().any(|i| i["id"] == "plain"));
        assert_eq!(reconcile(&r, |id| Ok(Some(if id == "failed" { "delivered" } else { "pending" }.into()))).unwrap(), 1);
    }

    #[test]
    fn the_item_goes_when_the_wake_is_delivered_or_cancelled() {
        let (_d, r) = root();
        add(&r, "wake-aaaaaa", 1_794_000_000, "Decider: v7 run", "run v7 tonight", 0).unwrap();
        add(&r, "wake-bbbbbb", 1_794_000_100, "Kokoro: test", "try Kokoro later", 0).unwrap();
        add(&r, "wake-eeeeee", 1_794_000_150, "Arsenal: push", "push Arsenal later", 0).unwrap();
        assert!(settle(&r, "wake-aaaaaa", "delivered").unwrap());
        assert!(!settle(&r, "wake-aaaaaa", "delivered").unwrap(), "once");
        assert!(settle(&r, "wake-bbbbbb", "cancelled").unwrap());
        assert!(!settle(&r, "wake-eeeeee", "fired").unwrap(), "only a final state settles");
        let items = scheduled(&r);
        assert_eq!(items.len(), 1, "no done line stays behind: {items:?}");
        assert_eq!(items[0]["wake"], "wake-eeeeee");
        // A delivery missed while the host was down is caught up from the wake store.
        add(&r, "wake-cccccc", 1_794_000_200, "Vella: re-measure", "re-measure Vella", 0).unwrap();
        add(&r, "wake-dddddd", 1_794_000_300, "Klein: speed", "Klein speed later", 0).unwrap();
        let n = reconcile(&r, |w| Ok(Some(if w == "wake-cccccc" { "delivered" } else { "pending" }.into()))).unwrap();
        assert_eq!(n, 1);
        let left: Vec<_> = scheduled(&r).into_iter().map(|i| i["wake"].as_str().unwrap().to_owned()).collect();
        assert_eq!(left, ["wake-eeeeee", "wake-dddddd"]);
    }

    fn set_state(r: &Root, wake: &str, state: Option<&str>) {
        plan::edit_list(r, "scheduled", |its| {
            let i = its.iter_mut().find(|i| i["wake"] == wake).unwrap();
            match state { Some(st) => { i.insert("wake_state".into(), json!(st)); } None => { i.remove("wake_state"); } }
            Ok(())
        }).unwrap();
    }

    /// Bug note 2026-11-17T17-24-39, its real case, under the strict rule: the quota watch re-armed with the same
    /// title and the same words of Toby's takes over its own line once the old wake is known to have failed or gone
    /// missing; a reworded title is a separate line.
    #[test]
    fn a_re_armed_quota_watch_stays_one_line_at_the_new_time() {
        let (_d, r) = root();
        let q = "notify me if the quotas on the subscription on the second one go below four percent";
        let t = "Quota: warn when second account drops below 4%";
        add(&r, "wake-77e8d4", 1_794_746_762, t, q, 1_794_740_000).unwrap();
        set_state(&r, "wake-77e8d4", Some("failed"));
        add(&r, "wake-095c22", 1_794_747_972, "quota  WARN when second account drops below 4 %", &format!("  {}!", q.to_uppercase()), 1_794_746_800).unwrap();
        let items = scheduled(&r);
        assert_eq!(items.len(), 1, "{items:?}");
        assert_eq!((items[0]["wake"].as_str(), items[0]["due"].as_i64(), items[0]["done"].as_bool()), (Some("wake-095c22"), Some(1_794_747_972), Some(false)));
        assert!(items[0].get("wake_state").is_none(), "the new wake is unverified until the store says otherwise");
        assert_eq!(items[0]["yes"]["at"], 1_794_746_800);
        // A reworded title is another line, even with the same words and a missing wake.
        set_state(&r, "wake-095c22", Some("missing"));
        add(&r, "wake-b40f0a", 1_794_867_228, "Quota watch: second account below 4%", q, 1_794_747_000).unwrap();
        assert_eq!(scheduled(&r).len(), 2);
        // The old wake settling later changes nothing; the current one's delivery clears its line.
        assert!(!settle(&r, "wake-77e8d4", "delivered").unwrap());
        assert!(settle(&r, "wake-095c22", "delivered").unwrap());
        assert!(settle(&r, "wake-b40f0a", "delivered").unwrap());
        assert!(scheduled(&r).is_empty());
    }

    /// Review 14 Dec: only a reminder known to be over without running (failed, missing) is reused, and only for the
    /// exact title and the exact original words once normalised. Pending, sending and unverified ones are never taken.
    #[test]
    fn rearm_takes_only_a_failed_or_missing_reminder_with_the_same_title_and_words() {
        let (t, q) = ("Gym: leave for class", "remind me to leave for the gym class");
        for (n, state) in [None, Some("pending"), Some("sent"), Some("unavailable"), Some("delivered"), Some("cancelled"), Some("bogus")].into_iter().enumerate() {
            let (_d, r) = root();
            add(&r, "old", 1, t, q, 0).unwrap();
            set_state(&r, "old", state);
            add(&r, &format!("new-{n}"), 2, t, q, 1).unwrap();
            let wakes: Vec<_> = scheduled(&r).into_iter().map(|i| i["wake"].as_str().unwrap().to_owned()).collect();
            assert_eq!(wakes, ["old".to_owned(), format!("new-{n}")], "{state:?} must never be consumed");
            assert_eq!(scheduled(&r)[0].get("wake_state").and_then(Value::as_str), state, "{state:?} left as it was");
        }
        for state in ["failed", "missing"] {
            // Similar title, other words, an empty quote: each a separate line.
            for (title, quote) in [("Gym: leave for the class", q), ("Gym: leave", q), (t, "remind me to leave for the gym"), (t, "  "), ("", q)] {
                let (_d, r) = root();
                add(&r, "old", 1, t, q, 0).unwrap();
                if quote.trim().is_empty() || title.is_empty() {
                    // An empty quote or title on the old line never matches either.
                    plan::edit_list(&r, "scheduled", |its| { its[0].insert("yes".into(), json!({"quote": quote})); its[0].insert("title".into(), json!(title)); Ok(()) }).unwrap();
                }
                set_state(&r, "old", Some(state));
                add(&r, "new", 2, title, quote, 1).unwrap();
                assert_eq!(scheduled(&r).len(), 2, "{state} {title:?} {quote:?}");
            }
            let (_d, r) = root();
            add(&r, "old", 1, t, q, 0).unwrap();
            set_state(&r, "old", Some(state));
            add(&r, "new", 2, "GYM — leave for class.", "Remind me, to leave for the gym class!", 1).unwrap();
            let items = scheduled(&r);
            assert_eq!(items.len(), 1, "{state}: {items:?}");
            assert_eq!((items[0]["wake"].as_str(), items[0]["due"].as_i64()), (Some("new"), Some(2)));
            assert!(items[0].get("wake_state").is_none());
        }
    }

    #[test]
    fn old_gpu_plan_is_distinct_from_cancelled_and_pending_wakes() {
        use agent::wakes::{Source, Wakes, When};
        let (d, r) = root();
        let db = Wakes::open(&d.path().join("wakes.sqlite")).unwrap();
        let make = |op: &str, title: &str| {
            let (w, _) = db.schedule(op, &When::In { ms: 3_600_000 }, title, Source::Agent).unwrap();
            add(&r, &w.id, (w.due_ms / 1000) as i64, title, "run tonight", 1).unwrap();
            w
        };
        let old = make("old", "Tonight's GPU chain Decider v8");
        let current = make("current", "Tonight's GPU chain Decider v9");
        let now = (current.due_ms / 1000) as i64 - 3600;
        plan::edit_list(&r, "scheduled", |items| {
            items.push(json!({"id":"plan","title":"Tonight's GPU chain Decider v7",
                "due":now - 29 * 86400,"done":false}).as_object().unwrap().clone());
            Ok(())
        }).unwrap();
        db.cancel(&old.id).unwrap();
        assert_eq!(reconcile(&r, |id| db.state(id)).unwrap(), 1);
        let rows = scheduled(&r);
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|i| i.get("wake").and_then(Value::as_str) == Some(current.id.as_str())));
        let (waiting, _) = super::super::guarantee::compute(&r.all(), now);
        assert!(waiting.is_empty(), "old plan is history, pending wake is ahead");
    }

    #[test]
    fn versioned_gpu_chains_never_replace_one_another_by_title() {
        let (_d,r)=root();
        for v in [7,9] {add(&r,&format!("wake-{v}"),100,&format!("Tonight GPU chain Decider v{v}"),"run the queue",1).unwrap();}
        assert_eq!(scheduled(&r).len(),2);
        settle(&r,"wake-7","delivered").unwrap();
        assert_eq!(scheduled(&r)[0]["wake"],"wake-9");
    }
    #[test]
    fn different_requests_said_in_one_breath_stay_separate() {
        let (_d, r) = root();
        let q = "And of course schedule everything.";
        add(&r, "wake-d12e1b", 1_794_998_700, "Shorts: post Mars helicopter at 12:00", q, 0).unwrap();
        add(&r, "wake-d12e1c", 1_795_009_500, "Shorts: post Venus lander at 15:00", q, 0).unwrap();
        // The same title with other words of his is another request too.
        add(&r, "wake-f00001", 1_795_000_000, "Quota watch: second Claude account", "watch the second account", 0).unwrap();
        add(&r, "wake-f00002", 1_795_100_000, "Quota watch: second Claude account", "and the first one at ten percent", 0).unwrap();
        // A plain promise with the same words is not a wake's: never taken over.
        plan::edit_list(&r, "scheduled", |its| { its.push(json!({"id": "p", "title": "Shorts: post Mars helicopter at 12:00", "due": 1, "yes": {"quote": q}}).as_object().unwrap().clone()); Ok(()) }).unwrap();
        add(&r, "wake-d12e1d", 1_795_020_000, "Shorts: post Mars helicopter at 12:00", q, 0).unwrap();
        let wakes: Vec<_> = scheduled(&r).into_iter().map(|i| i.get("wake").and_then(Value::as_str).unwrap_or("-").to_owned()).collect();
        // The first Mars wake is unverified (no state from the store yet), so it is never consumed either.
        assert_eq!(wakes, ["wake-d12e1b", "wake-d12e1c", "wake-f00001", "wake-f00002", "-", "wake-d12e1d"]);
    }

    /// The real list of 17 Nov, in short: about 90 done lines go once; open promises, a missed one and a ticked
    /// item still ahead stay; the second load changes nothing.
    #[test]
    fn the_old_done_lines_go_once_and_nothing_ahead_or_open_goes() {
        let (_d, r) = root();
        let now = 1_795_053_639;
        let mut its = vec![
            json!({"id": "apps-pay-apple-s-99-developer-fee-for-no", "title": "Apps: pay Apple's $99 developer fee for notarisation", "done": false, "due": 1_794_819_600}),
            json!({"id": "vella-test-nemotron", "title": "Vella: test Nemotron for the model picker", "done": true, "due": 1_794_049_200}),
            json!({"id": "quota-watch-second-claude-account-20", "title": "Quota watch: second Claude account", "done": false, "due": 1_795_056_592, "wake": "wake-397ae5"}),
            json!({"id": "ticked-ahead", "title": "Phone: install build 22", "done": true, "due": now + 3600}),
            json!({"id": "worded", "title": "Release: someday", "done": false, "when": "Next week"}),
        ];
        for n in 1..=45 {
            its.push(json!({"id": format!("quota-warn-{n}"), "title": "Quota: warn when second account drops below 4%", "done": true,
                            "due": 1_794_746_762 + n * 3600, "wake": format!("wake-{n:06}")}));
        }
        r.ensure().unwrap();
        crate::goals::ops::write_list(&r, "scheduled", &json!({"id": "scheduled", "list": "scheduled", "items": its}).as_object().unwrap().clone()).unwrap();
        assert_eq!(clean_done_once(&r, now).unwrap(), 46);
        let left: Vec<_> = scheduled(&r).into_iter().map(|i| i["id"].as_str().unwrap().to_owned()).collect();
        assert_eq!(left, ["apps-pay-apple-s-99-developer-fee-for-no", "quota-watch-second-claude-account-20", "ticked-ahead", "worded"]);
        // Once: a later ticked line is not swept by a restart.
        plan::tick(&r, "scheduled", "worded", true).unwrap();
        assert_eq!(clean_done_once(&r, now).unwrap(), 0);
        assert_eq!(scheduled(&r).len(), 4);
        // No Scheduled list yet: nothing to clean, nothing written.
        let (_d2, empty) = root();
        assert_eq!(clean_done_once(&empty, now).unwrap(), 0);
        assert!(empty.read("scheduled").is_none());
    }

    /// Review 19 Nov (S9): nothing the clean-up removes is lost (each item is in the backup file first), and an item
    /// the user ticked themself in the last 24 hours stays, stamped by their click or, unstamped, due within that time.
    #[test]
    fn the_clean_up_keeps_a_backup_and_never_takes_a_recent_tick_of_the_users() {
        let (_d, r) = root();
        let now = 1_795_053_639;
        r.ensure().unwrap();
        let its = vec![
            json!({"id": "old-wake", "title": "Quota: warn", "done": true, "due": now - 5 * 86_400, "wake": "wake-000001"}),
            json!({"id": "old-plain", "title": "Vella: test Nemotron", "done": true, "due": now - 10 * 86_400}),
            json!({"id": "his-click", "title": "Phone: install build 21", "done": true, "due": now - 3 * 86_400, "ticked_by": "user", "ticked_at": now - 3_600}),
            json!({"id": "his-old-click", "title": "Arsenal: push", "done": true, "due": now - 4 * 86_400, "ticked_by": "user", "ticked_at": now - 2 * 86_400}),
            json!({"id": "due-today", "title": "Call the bank", "done": true, "due": now - 7_200}),
            json!({"id": "wake-today", "title": "Quota: warn again", "done": true, "due": now - 7_200, "wake": "wake-000002"}),
        ];
        crate::goals::ops::write_list(&r, "scheduled", &json!({"id": "scheduled", "list": "scheduled", "items": its.clone()}).as_object().unwrap().clone()).unwrap();
        assert_eq!(clean_done_once(&r, now).unwrap(), 4);
        let left: Vec<_> = scheduled(&r).into_iter().map(|i| i["id"].as_str().unwrap().to_owned()).collect();
        assert_eq!(left, ["his-click", "due-today"]);
        let backup: Value = serde_json::from_slice(&std::fs::read(r.0.join(CLEANUP_BACKUP)).unwrap()).unwrap();
        let saved: Vec<Value> = backup["items"].as_array().unwrap().clone();
        assert_eq!(saved.iter().map(|i| i["id"].as_str().unwrap()).collect::<Vec<_>>(), ["old-wake", "old-plain", "his-old-click", "wake-today"]);
        assert_eq!(saved[1], its[1], "each item whole");
        // A tick by his click is stamped as his.
        plan::edit_list(&r, "scheduled", |l| { l.push(json!({"id": "new", "title": "New", "done": false}).as_object().unwrap().clone()); Ok(()) }).unwrap();
        plan::tick_by_user(&r, "scheduled", "new", true, now).unwrap();
        let new = scheduled(&r).into_iter().find(|i| i["id"] == "new").unwrap();
        assert!(new["done"] == true && new["ticked_by"] == "user" && new["ticked_at"] == now, "{new:?}");
        // A backup that cannot be written removes nothing.
        let (_d2, r2) = root();
        r2.ensure().unwrap();
        crate::goals::ops::write_list(&r2, "scheduled", &json!({"id": "scheduled", "list": "scheduled", "items": [its[0].clone()]}).as_object().unwrap().clone()).unwrap();
        std::fs::create_dir_all(r2.0.join(CLEANUP_BACKUP).join("blocker")).unwrap();
        assert!(clean_done_once(&r2, now).is_err());
        assert_eq!(scheduled(&r2).len(), 1, "nothing removed");
    }

    #[test]
    fn a_plain_item_is_not_a_wake_s_and_long_notes_make_short_titles() {
        let (_d, r) = root();
        assert_eq!(settle(&r, "wake-none", "cancelled").unwrap(), false);
        assert_eq!(reconcile(&r, |_| Ok(None)).unwrap(), 0);
        assert!(scheduled(&r).is_empty());
        let t = title(None, &"word ".repeat(40));
        assert!(t.chars().count() <= TITLE_CHARS && t.ends_with('…'), "{t}");
        assert_eq!(title(Some("  Arsenal: push  "), "x"), "Arsenal: push");
    }
}

// Only the installed host has a corresponding live wake store. Replays and
// detached test profiles must never fall back to the user's database.
fn live_store(root: &Root) -> Option<std::path::PathBuf> {
    super::host().filter(|h| h.root.0 == root.0)
        .map(|_| heimdall_home::data_dir().join("agent/wakes.sqlite"))
}

/// Never fails its caller: a wake store or list that cannot be read or written leaves Scheduled as it was (logged),
/// so the guarantee sweep and `plan_edit show` still run on what is on disk.
pub fn refresh(root: &Root) -> Result<()> {
    refresh_from(root, live_store(root).as_deref());
    Ok(())
}

fn refresh_from(root: &Root, store: Option<&std::path::Path>) {
    if let Some(Err(e)) = store.map(|path| sync(root, path)) {
        eprintln!("Scheduled: wake states not refreshed: {}", super::short_error(&e));
    }
}

// The heartbeat inserts the successor with operation repeat-after:<id> in
// the same transaction as the claim. Follow only that exact chain, including
// firings missed while the helper was down. Never infer a series from text.
// A read the store refuses only for now (SQLITE_BUSY or SQLITE_LOCKED: the
// heartbeat is writing) keeps each item's last verified state for the next
// refresh. Any other failure is shown as `unavailable` and logged, never hidden.
fn transient(e: &rusqlite::Error) -> bool {
    matches!(e.sqlite_error_code(), Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked))
}

fn sync(root: &Root, path: &std::path::Path) -> Result<usize> {
    use rusqlite::{Connection, OpenFlags, OptionalExtension};
    let eligible = |i: &Map<String, Value>| schedule::linked(i)
        && i.get("done") != Some(&Value::Bool(true))
        && !matches!(i.get("wake_state").and_then(Value::as_str), Some("delivered" | "cancelled"));
    let Some(list) = root.read("scheduled") else { return Ok(0) };
    if !plan::items(&list).iter().any(eligible) { return Ok(0) }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).and_then(|db| {
        db.busy_timeout(std::time::Duration::from_millis(50))?;
        Ok(db)
    });
    root.locked(|| {
        let Some(mut list) = root.read("scheduled") else { return Ok(0) };
        let mut changed = 0;
        let mut logged = false;
        for i in list.get_mut("items").and_then(Value::as_array_mut).into_iter().flatten()
            .filter_map(Value::as_object_mut).filter(|i| eligible(i)) {
            let previous = i.clone();
            let id = i["wake"].as_str().unwrap();
            let why = |e: &rusqlite::Error| (transient(e), e.to_string());
            let row = db.as_ref().map_err(why).and_then(|db| {
                db.query_row("WITH RECURSIVE series(id,state,due_ms,repeat_ms,depth) AS (
                    SELECT id,state,due_ms,repeat_ms,0 FROM wakes WHERE id=?1
                    UNION ALL SELECT w.id,w.state,w.due_ms,w.repeat_ms,s.depth+1
                    FROM series s JOIN wakes w ON w.operation='repeat-after:' || s.id
                    WHERE s.repeat_ms>0 AND s.state IN ('sent','delivered') AND s.depth<10000)
                    SELECT id,state,due_ms,repeat_ms FROM series ORDER BY depth DESC LIMIT 1", [id],
                    |r| Ok((r.get::<_,String>(0)?, r.get::<_,String>(1)?, r.get::<_,i64>(2)?, r.get::<_,i64>(3)?)))
                    .optional().map_err(|e| why(&e))
            });
            match row {
                Ok(Some((next, state, due, repeat))) => {
                    if next != id || schedule::due(i) != Some((due / 1000) as f64) { i.remove("told"); }
                    i.insert("wake".into(), json!(next));
                    i.insert("due".into(), json!(due / 1000));
                    i.insert("repeat_ms".into(), json!(repeat));
                    let state = match state.as_str() {
                        "sent" | "delivered" if repeat > 0 => "missing",
                        "sent" | "delivered" | "cancelled" | "pending" | "failed" => &state,
                        _ => "unavailable",
                    };
                    i.insert("wake_state".into(), json!(state));
                }
                Ok(None) => { i.insert("wake_state".into(), json!("missing")); }
                Err((true, _)) => {}
                Err((false, e)) => {
                    if !logged { eprintln!("Scheduled: wake store not read: {e}"); logged = true; }
                    i.insert("wake_state".into(), json!("unavailable"));
                }
            }
            if *i != previous { changed += 1; }
        }
        if changed > 0 { crate::goals::ops::write_list(root, "scheduled", &list)?; }
        Ok(changed)
    })
}

#[test]
fn recurring_wake_follows_its_exact_successor_and_failed_reads_keep_the_link() {
    let dir = tempfile::tempdir().unwrap();
    let r = Root(dir.path().into());
    let path = dir.path().join("wakes.sqlite");
    add(&r, "a", 1, "Gym", "remind me", 0).unwrap();
    sync(&r, &path).unwrap();
    assert_eq!(r.read("scheduled").unwrap()["items"][0]["wake_state"], "unavailable");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE wakes(id TEXT PRIMARY KEY,operation TEXT UNIQUE,state TEXT,due_ms INTEGER,repeat_ms INTEGER);
        INSERT INTO wakes VALUES ('a','start','delivered',1000,60000),('b','repeat-after:a','sent',61000,60000),
        ('c','repeat-after:b','pending',121000,60000),('d','other','pending',2000,60000);").unwrap();
    assert_eq!(sync(&r, &path).unwrap(), 1);
    let list = r.read("scheduled").unwrap();
    let current = &list["items"][0];
    assert_eq!(current["wake"], "c");
    assert_eq!(current["due"], 121);
    assert_eq!(current["done"], false);
    assert!(!rearms(current.as_object().unwrap(), "Gym", "remind me"));
    assert_eq!(sync(&r, &path).unwrap(), 0);
    db.execute_batch("UPDATE wakes SET state='failed' WHERE id='c'").unwrap();
    sync(&r, &path).unwrap();
    assert_eq!(r.read("scheduled").unwrap()["items"][0]["wake_state"], "failed");
}

/// Review 14 Dec: a wake store busy or locked by the heartbeat keeps the last verified state; a store that cannot be
/// read for good shows `unavailable` and is not mistaken for a passing lock.
#[test]
fn a_busy_or_locked_store_keeps_the_verified_state_and_a_broken_one_shows() {
    let dir = tempfile::tempdir().unwrap();
    let r = Root(dir.path().into());
    let path = dir.path().join("wakes.sqlite");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE wakes(id TEXT PRIMARY KEY,operation TEXT UNIQUE,state TEXT,due_ms INTEGER,repeat_ms INTEGER);
        INSERT INTO wakes VALUES ('a','start','pending',5000,0);").unwrap();
    add(&r, "a", 5, "Gym", "remind me", 0).unwrap();
    assert_eq!(sync(&r, &path).unwrap(), 1);
    let state = |r: &Root| r.read("scheduled").unwrap()["items"][0]["wake_state"].clone();
    assert_eq!(state(&r), "pending");
    // The heartbeat holds an exclusive lock while it writes: readers get SQLITE_BUSY.
    db.execute_batch("BEGIN EXCLUSIVE; UPDATE wakes SET state='failed' WHERE id='a';").unwrap();
    assert_eq!(sync(&r, &path).unwrap(), 0, "nothing changes while the store is busy");
    assert_eq!(state(&r), "pending");
    db.execute_batch("COMMIT").unwrap();
    assert_eq!(sync(&r, &path).unwrap(), 1);
    assert_eq!(state(&r), "failed");
    // Any other failure (here: not a database) is shown, not kept as the old state.
    let broken = dir.path().join("broken.sqlite");
    std::fs::write(&broken, b"not a database, not for a moment either").unwrap();
    assert_eq!(sync(&r, &broken).unwrap(), 1);
    assert_eq!(state(&r), "unavailable");
    let busy = rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY), None);
    let locked = rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_LOCKED), None);
    let corrupt = rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT), None);
    assert!(transient(&busy) && transient(&locked) && !transient(&corrupt));
}

pub fn agenda_text(o: &Map<String, Value>, now: i64) -> String {
    use schedule::Group;
    let mut groups = std::collections::BTreeMap::new();
    for item in plan::items(o) {
        let group = schedule::group(&item, now as f64);
        if group == Group::Hidden { continue }
        let due = schedule::due(&item).map(|v| v as i64);
        let field = |key| item.get(key).and_then(Value::as_str).unwrap_or("");
        let date = due.and_then(|t| chrono::DateTime::from_timestamp(t, 0))
            .map(|t| t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_else(|| field("when").to_owned());
        // A plan nothing will fire for says so; a set reminder carries its wake below.
        let plan = if schedule::plan(&item) && matches!(group, Group::Upcoming | Group::Overdue) { "Plan · " } else { "" };
        let mut line = format!("- {} · {} · {plan}{}", field("id"), date, field("title"));
        if schedule::linked(&item) { line.push_str(&format!(" · {} {}", field("wake"), field("wake_state"))); }
        if !field("status").is_empty() { line.push_str(&format!(" · {}", field("status"))); }
        if let Some(ms) = item.get("repeat_ms").and_then(Value::as_u64).filter(|n| *n > 0) {
            line.push_str(&format!(" · repeats every {} min", ms / 60000));
        }
        groups.entry(group).or_insert_with(Vec::new).push((due, line));
    }
    let mut out = String::from("Scheduled (on screen)");
    if !groups.contains_key(&Group::Upcoming) { out.push_str("\nNothing upcoming"); }
    for (group, mut rows) in groups {
        let label = match group {
            Group::Upcoming => "Upcoming",
            Group::Review => "Check status",
            Group::Overdue => "Due or overdue",
            Group::Undated => "No date",
            Group::History => "History (no completion inferred)",
            Group::Hidden => continue,
        };
        rows.sort_by_key(|r| r.0.unwrap_or(i64::MAX));
        if group == Group::History { rows.reverse(); }
        out.push_str(&format!("\n{label}"));
        for (_, line) in rows { out.push('\n'); out.push_str(&line); }
    }
    let mut proposed = o.clone();
    if let Some(q) = proposed.get_mut("proposals").and_then(Value::as_array_mut) {
        q.retain(|p| p.as_object().and_then(schedule::due).is_some_and(|t| t > now as f64));
    }
    let props = super::proposals::text(&proposed, now);
    if !props.is_empty() { out.push_str(&format!("\nProposals (waiting for {}'s yes):\n{}", super::user(), props.trim_end())); }
    out
}

#[test]
fn december_show_separates_history_and_unapproved_work_from_january() {
    let v = json!({"items":[{"id":"gpu","title":"GPU chain","due":1794693600},
        {"id":"gym","title":"Gym","due":1800000000},{"id":"miss","title":"Call","due":1797260000}],
        "guarantee":{"waiting":[{"title":"Missed: GPU chain"}]},
        "proposals":[{"id":"expired","title":"Expired","due":1794693600},
                     {"id":"idea","title":"Idea","due":1797270000}]});
    let text = agenda_text(v.as_object().unwrap(), 1797263406);
    assert!(text.find("Gym").unwrap() < text.find("Call").unwrap());
    assert!(text.find("History").unwrap() < text.find("GPU chain").unwrap());
    assert!(!text.contains("Missed:") && !text.contains("Expired") && text.contains("proposal idea"));
}

#[test]
fn plans_say_plan_and_set_reminders_do_not_and_settled_rows_stay_out() {
    let gym = chrono::NaiveDate::from_ymd_opt(2027, 1, 15).unwrap().and_hms_opt(10, 0, 0).unwrap()
        .and_local_timezone(chrono::Local).unwrap().timestamp();
    let now = gym - 32 * 86400;
    let v = json!({"items":[{"id":"gym","title":"Gym reminder","due":gym},
        {"id":"class","title":"Gym class","due":gym + 3600,"wake":"wake-1","wake_state":"pending"},
        {"id":"done","title":"Delivered wake","due":now + 60,"wake":"wake-2","wake_state":"delivered"},
        {"id":"off","title":"Cancelled wake","due":now + 60,"wake":"wake-3","wake_state":"cancelled"},
        {"id":"bad","title":"Quota check","due":now + 600,"wake":"wake-4","wake_state":"failed"}]});
    let text = agenda_text(v.as_object().unwrap(), now);
    assert!(text.contains("- gym · 2027-01-15 10:00 · Plan · Gym reminder"), "{text}");
    assert!(text.contains("· Gym class · wake-1 pending") && !text.contains("Plan · Gym class"), "{text}");
    assert!(!text.contains("Delivered wake") && !text.contains("Cancelled wake"), "{text}");
    assert!(text.contains("Check status\n- bad") && text.contains("wake-4 failed"), "{text}");
}

#[test]
#[cfg(unix)]
fn a_refresh_that_cannot_write_leaves_the_list_and_does_not_fail() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let r = Root(dir.path().into());
    add(&r, "wake-a", 1_900_000_000, "Gym", "remind me", 0).unwrap();
    let before = std::fs::read(r.file("scheduled")).unwrap();
    std::fs::set_permissions(r.islands(), std::fs::Permissions::from_mode(0o555)).unwrap();
    let missing = dir.path().join("no-such/wakes.sqlite");
    refresh_from(&r, Some(missing.as_path()));
    std::fs::set_permissions(r.islands(), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(std::fs::read(r.file("scheduled")).unwrap(), before, "nothing changed, nothing lost");
    assert!(refresh(&r).is_ok());
}
