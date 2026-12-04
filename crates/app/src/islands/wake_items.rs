//! Scheduled items for wakes that carry out the user's own request (bug note 2026-11-14T16-58-00). The user, 16:57: "I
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
/// The item is a wake's whose request this new wake re-arms: linked to a wake, the same words of theirs (normalised),
/// and the same request by its title (equal, or sharing half the shorter title's words once the project prefix and
/// numbers are set aside: "Quota: warn when second account drops below 4%" and "Quota watch: second Claude account"
/// are one watch; "Shorts: post Mars helicopter at 12:00" and "Shorts: post Venus at 15:00", said in one breath, are two).
fn rearms(i: &Map<String, Value>, title: &str, quote: &str) -> bool {
    use crate::goals::ops::normalise;
    if i.get("wake").and_then(Value::as_str).is_none_or(str::is_empty) { return false }
    let old_quote = i.get("yes").and_then(|y| y.get("quote")).and_then(Value::as_str).unwrap_or("");
    if normalise(quote).is_empty() || normalise(old_quote) != normalise(quote) { return false }
    let old_title = i.get("title").and_then(Value::as_str).unwrap_or("");
    if normalise(old_title) == normalise(title) { return true }
    let body = |t: &str| -> Vec<String> {
        let b = t.split_once(':').map_or(t, |(_, b)| b);
        crate::goals::settled::words(b).into_iter().filter(|w| !w.chars().all(|c| c.is_ascii_digit())).collect()
    };
    let (a, b) = (body(old_title), body(title));
    let shared = a.iter().filter(|w| b.contains(w)).count();
    let short = a.len().min(b.len());
    short > 0 && shared >= 2.min(short) && shared * 2 >= short
}

/// The wake left pending for good, `delivered` or `cancelled`: its item leaves Scheduled, which shows only what is
/// still ahead (the contract's "clears itself when the wake is delivered or cancelled"). Returns whether an item changed.
pub fn settle(root: &Root, wake: &str, state: &str) -> Result<bool> {
    if !matches!(state, "delivered" | "sent" | "cancelled") { return Ok(false) }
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

/// Settle every open linked item whose wake is no longer pending (`state` reads the wake store; `None`: no such wake,
/// treated as cancelled). Catches up on a delivery or cancel that came while the islands host was not running.
pub fn reconcile(root: &Root, state: impl Fn(&str) -> Option<String>) -> Result<usize> {
    let open: Vec<String> = root.read("scheduled").map(|o| plan::items(&o)).unwrap_or_default().into_iter()
        .filter(|i| i.get("done").and_then(Value::as_bool) != Some(true))
        .filter_map(|i| i.get("wake").and_then(Value::as_str).map(str::to_owned))
        .collect();
    let mut changed = 0;
    for wake in open {
        let s = state(&wake).unwrap_or_else(|| "cancelled".into());
        if s != "pending" && settle(root, &wake, &s)? { changed += 1 }
    }
    Ok(changed)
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
        let n = reconcile(&r, |w| Some(if w == "wake-cccccc" { "delivered" } else { "pending" }.into())).unwrap();
        assert_eq!(n, 1);
        let left: Vec<_> = scheduled(&r).into_iter().map(|i| i["wake"].as_str().unwrap().to_owned()).collect();
        assert_eq!(left, ["wake-eeeeee", "wake-dddddd"]);
    }

    /// Bug note 2026-11-17T17-24-39, its real case: the quota watch re-armed every two to three hours with the same
    /// words of the user's, under three wordings of its title, stays one line at the newest time.
    #[test]
    fn a_re_armed_quota_watch_stays_one_line_at_the_new_time() {
        let (_d, r) = root();
        let q = "notify me if the quotas on the subscription on the second one go below four percent";
        add(&r, "wake-77e8d4", 1_794_746_762, "Quota: warn when second account drops below 4%", q, 1_794_740_000).unwrap();
        settle(&r, "wake-77e8d4", "delivered").unwrap();
        add(&r, "wake-095c22", 1_794_747_972, "Quota: warn when second account drops below 4%", q, 1_794_746_800).unwrap();
        // Re-armed before the old one settled: the item takes the new wake in place.
        add(&r, "wake-b40f0a", 1_794_867_228, "Quota watch: second account below 4%", q, 1_794_747_000).unwrap();
        add(&r, "wake-5ba7b5", 1_794_984_871, "Quota watch: second Claude account", q, 1_794_870_000).unwrap();
        let items = scheduled(&r);
        assert_eq!(items.len(), 1, "{items:?}");
        assert_eq!((items[0]["wake"].as_str(), items[0]["due"].as_i64(), items[0]["done"].as_bool()), (Some("wake-5ba7b5"), Some(1_794_984_871), Some(false)));
        assert_eq!(items[0]["title"], "Quota watch: second Claude account");
        assert_eq!(items[0]["yes"]["at"], 1_794_870_000);
        // The old wakes settling later change nothing; the current one's delivery clears the line.
        assert!(!settle(&r, "wake-095c22", "delivered").unwrap());
        assert!(!settle(&r, "wake-b40f0a", "delivered").unwrap());
        assert!(settle(&r, "wake-5ba7b5", "delivered").unwrap());
        assert!(scheduled(&r).is_empty());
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
        assert_eq!(wakes, ["wake-d12e1d", "wake-d12e1c", "wake-f00001", "wake-f00002", "-"]);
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
        assert_eq!(reconcile(&r, |_| None).unwrap(), 0);
        assert!(scheduled(&r).is_empty());
        let t = title(None, &"word ".repeat(40));
        assert!(t.chars().count() <= TITLE_CHARS && t.ends_with('…'), "{t}");
        assert_eq!(title(Some("  Arsenal: push  "), "x"), "Arsenal: push");
    }
}
