//! "Nothing ignored": a guarantee, not a list (Toby, 2 Nov; `docs/one-system.md`). One line on top of Scheduled,
//! written by Heimdall's sweep into `scheduled.json` as `guarantee: {checked, waiting, unsure}` and drawn by the
//! islands app, which says "Not sure" by itself when `checked` is older than 30 min (Heimdall stopped sweeping).
//! Only real blocks wait on Toby, each read from a fact on disk: an open ask in Goals, a job island waiting on him or
//! failed, a promise in Scheduled whose time passed 30 min ago unticked. Proposals never wait. Unsure: a running job
//! island not heard from for 15 min. The sweep runs every minute (`run`) and first retires any old proposal queue.

use super::files::Root;
use super::plan;
use anyhow::Result;
use serde_json::{json, Map, Value};

/// A running job island silent this long is not sure.
pub const SILENT_S: i64 = 15 * 60;
/// A promise this long past its time, unticked, is missed.
pub const MISSED_S: i64 = 30 * 60;
/// The guarantee is rewritten at least this often while it is unchanged (so "checked N min ago" stays near).
pub const REFRESH_S: i64 = 5 * 60;
/// The sweep's period.
pub const PERIOD: std::time::Duration = std::time::Duration::from_secs(60);

fn s<'a>(o: &'a Map<String, Value>, k: &str) -> &'a str { o.get(k).and_then(Value::as_str).unwrap_or("") }

/// A plan list (by id or `list`), never a job.
fn is_plan(id: &str, o: &Map<String, Value>) -> bool { plan::list_of(id, Some(o)).is_some() || s(o, "list") == "todo" || id == "todo" }

/// A job island: on the right, a state, not a plan list, viewer or note.
/// A nested worker's island hidden in place (`surface`) is no job of Toby's: it neither waits on him nor is unsure.
pub(crate) fn is_job(id: &str, o: &Map<String, Value>) -> bool {
    !super::surface::nested(o) && !is_plan(id, o) && !matches!(s(o, "preset"), "viewer" | "note" | "todo" | "list") && !s(o, "state").is_empty()
}

fn epoch(o: &Map<String, Value>, k: &str) -> Option<i64> { o.get(k).and_then(Value::as_f64).map(|f| f as i64) }

/// What waits on Toby and what is unsure, from the islands on disk at `now`.
pub fn compute(all: &[(String, Map<String, Value>)], now: i64) -> (Vec<Value>, Vec<Value>) {
    let mut waiting = Vec::new();
    let mut unsure = Vec::new();
    let get = |id: &str| all.iter().find(|(i, _)| i == id).map(|(_, o)| o);
    // Goals retired (23 Dec 2026 audit): only active job islands and missed Schedule reminders wait on Toby.
    // Job islands blocked on him or failed; running ones gone silent.
    for (id, o) in all.iter().filter(|(id, o)| is_job(id, o)) {
        let title = s(o, "title");
        match s(o, "state") {
            // Bug note 2026-12-13T00-19-34: a job that asks Heimdall does not wait on Toby, under a stage the island
            // agent renamed too (review of fa3ed5fb3).
            "waiting" if super::binding::asks_heimdall(o) => {}
            "waiting" => waiting.push(json!({"id": format!("job:{id}"), "title": format!("{title} waits on you"),
                "line": s(o, "stage"), "goal": s(o, "goal"), "choices": [], "source": {"island": id}})),
            "failed" => waiting.push(json!({"id": format!("job:{id}"), "title": format!("{title} failed"),
                "line": s(o, "stage"), "goal": s(o, "goal"), "choices": [], "source": {"island": id}})),
            "running" => {
                let heard = epoch(o, "updated").or_else(|| epoch(o, "started"));
                if let Some(h) = heard.filter(|h| now - h >= SILENT_S) {
                    unsure.push(json!({"id": format!("silent:{id}"), "title": title, "since": h, "source": {"island": id}}));
                }
            }
            _ => {}
        }
    }
    // Promises whose time passed unticked.
    if let Some(sc) = get("scheduled") {
        for i in plan::items(sc) {
            use super::wake_items::schedule;
            if schedule::group(&i, now as f64) != schedule::Group::Overdue || schedule::linked(&i) { continue }
            let Some(due) = schedule::due(&i).map(|d| d as i64) else { continue };
            if i.get("done").and_then(Value::as_bool) == Some(true) || now - due < MISSED_S { continue }
            // The waiting header replaces the ordinary Scheduled row. Keep its
            // plan marker and date, especially for old titles containing "tonight".
            let date = "%d %b %Y %H:%M";
            let at = chrono::DateTime::from_timestamp(due, 0).map(|d| d.with_timezone(&chrono::Local).format(date).to_string()).unwrap_or_default();
            // An Apple Reminders item is a set reminder, not a plan.
            let prefix = if schedule::plan(&i) { "Plan · " } else { "" };
            waiting.push(json!({"id": format!("missed:{}", s(&i, "id")), "title": format!("Missed: {prefix}{}", s(&i, "title")), "line": format!("was due {at}"),
                "goal": s(&i, "goal"), "choices": [{"label": "Done", "action": "done"}, {"label": "Drop", "action": "drop"}],
                "source": {"list": "scheduled", "id": s(&i, "id")}}));
        }
    }
    (waiting, unsure)
}

/// One sweep's write: the guarantee into Scheduled when what it says changed, or every `REFRESH_S` (under the lock).
/// Returns true when it wrote.
pub fn write(root: &Root, now: i64) -> Result<bool> {
    // Never fails: an unreadable wake store leaves the wake states as they were, and the sweep still runs.
    super::wake_items::refresh(root)?;
    root.locked(|| {
        let (waiting, mut unsure) = compute(&root.all(), now);
        // The islands worker out of every account says so here, first (night 1111, lane I).
        if let Some(l) = crate::island_agent::out_line(root) { unsure.insert(0, json!({"id": "island-agent", "title": "Island updates", "line": l})) }
        let mut o = crate::goals::ops::current(root, "scheduled").unwrap_or_else(|| plan::fresh("scheduled"));
        let old = o.get("guarantee").cloned().unwrap_or(Value::Null);
        let same = old["waiting"] == json!(waiting) && old["unsure"] == json!(unsure);
        let fresh = old["checked"].as_i64().is_some_and(|c| now - c < REFRESH_S && now >= c);
        if same && fresh { return Ok(false) }
        o.insert("guarantee".into(), json!({"checked": now, "waiting": waiting, "unsure": unsure}));
        crate::goals::ops::write_list(root, "scheduled", &o)?;
        Ok(true)
    })
}

/// Toby's click on a choice of the guarantee line (`kind: "waiting"`): applied to its source. Returns the line the
/// agent hears.
pub fn choose(root: &Root, waiting_id: &str, action: &str) -> Result<String> {
    let who = super::user_cap();
    let sched = root.read("scheduled").unwrap_or_default();
    let entry = sched.get("guarantee").and_then(|g| g.get("waiting")).and_then(Value::as_array).into_iter().flatten()
        .find(|w| w["id"] == waiting_id).cloned();
    let Some(w) = entry else { return Ok(format!("{who} chose {action} on '{waiting_id}', which no longer waits; nothing was done.")) };
    let title = w["title"].as_str().unwrap_or(waiting_id).to_owned();
    let label = w["choices"].as_array().into_iter().flatten().find(|c| c["action"] == action)
        .and_then(|c| c["label"].as_str()).unwrap_or(action).to_owned();
    let src_id = w["source"]["id"].as_str().unwrap_or("").to_owned();
    let line = match w["source"]["list"].as_str() {
        Some("goals") => {
            plan::approve(root, "goals", &src_id, action)?;
            format!("{who} chose {label} on '{title}' (it waited on him).")
        }
        Some("scheduled") => {
            let item = plan::items(&sched).into_iter().find(|i| i.get("id").and_then(Value::as_str) == Some(src_id.as_str()));
            plan::edit_list(root, "scheduled", |its| { its.retain(|i| i.get("id").and_then(Value::as_str) != Some(src_id.as_str())); Ok(()) })?;
            // His click is his word: a kept promise that serves a goal settles with it as proof.
            if let (true, Some(i)) = (action == "done", item) {
                let goal = i.get("goal").and_then(Value::as_str).unwrap_or("").to_owned();
                let now = crate::islands::tools::now_s() as i64;
                let quote = format!("Done, clicked by {}", super::user());
                let e = crate::goals::settled::Entry { title: i.get("title").and_then(Value::as_str).unwrap_or("").into(), kind: "shipped", goal, task: String::new(),
                    at: now, proof: Some(crate::goals::proof::quote(&quote, now)), quote };
                root.locked(|| crate::goals::settled::record_locked(root, &[e], now))?;
            }
            if action == "done" { format!("{who} says the missed promise '{title}' is done; it left Scheduled.") }
            else { format!("{who} dropped the missed promise '{title}'; it left Scheduled.") }
        }
        _ => format!("{who} chose {label} on '{title}'."),
    };
    write(root, crate::islands::tools::now_s() as i64)?;
    Ok(line)
}

/// The sweep's stop, set once on the orderly quit: a sweep waiting out its period ends at once.
#[derive(Default)]
pub struct Stop { stopped: std::sync::Mutex<bool>, wake: std::sync::Condvar }
impl Stop {
    pub fn stop(&self) {
        *self.stopped.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.wake.notify_all();
    }
    pub fn stopped(&self) -> bool { *self.stopped.lock().unwrap_or_else(|e| e.into_inner()) }
    /// Waits `d` or until stopped; true when stopped.
    pub fn wait(&self, d: std::time::Duration) -> bool {
        let g = self.stopped.lock().unwrap_or_else(|e| e.into_inner());
        *self.wake.wait_timeout_while(g, d, |s| !*s).unwrap_or_else(|e| e.into_inner()).0
    }
}

/// The sweep, every `PERIOD` until `stop`: an old proposal queue goes to the record (no list takes proposals since
/// 14 Dec), then the guarantee. Runs on its own thread in the live app (`islands::live::start`).
pub fn run(host: std::sync::Arc<super::Host>, stop: std::sync::Arc<Stop>) {
    while !stop.stopped() {
        let now = crate::islands::tools::now_s() as i64;
        match super::proposals::sweep(&host.root, now) {
            // Toby, 14 Dec 22:42: no queued suggestions anywhere. An old queue is retired silently: nobody is told.
            Ok(moved) => for (list, w) in moved {
                for t in &w.retired { eprintln!("islands: old {list} proposal '{t}' retired into the record (no list takes proposals)") }
            },
            Err(e) => eprintln!("islands: proposal sweep: {}", super::short_error(&e)),
        }
        // Bug note 2026-11-17T17-24-39: a promise whose work was delivered (a shipped Settled row) is kept, not missed.
        match super::kept_promises::settle(&host.root, now) {
            Ok(kept) => for (t, r) in kept { eprintln!("islands: promise '{t}' kept by '{r}'; it left Scheduled") },
            Err(e) => eprintln!("islands: kept promises not settled: {}", super::short_error(&e)),
        }
        if let Err(e) = write(&host.root, now) { eprintln!("islands: guarantee not written: {}", super::short_error(&e)) }
        if stop.wait(PERIOD) { return }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cleanup 14 Nov (ISL-16): the sweep waits out its minute on a condvar, and a quit ends the wait at once.
    #[test]
    fn a_stop_ends_the_wait_at_once() {
        let stop = std::sync::Arc::new(Stop::default());
        assert!(!stop.wait(std::time::Duration::from_millis(10)), "not stopped: the wait runs out");
        let s = stop.clone();
        let t = std::time::Instant::now();
        let waiter = std::thread::spawn(move || s.wait(std::time::Duration::from_secs(60)));
        std::thread::sleep(std::time::Duration::from_millis(50));
        stop.stop();
        assert!(waiter.join().unwrap());
        assert!(t.elapsed() < std::time::Duration::from_secs(5), "{:?}", t.elapsed());
        assert!(stop.stopped() && stop.wait(std::time::Duration::from_secs(60)), "stopped stays stopped");
    }

    fn o(v: Value) -> Map<String, Value> { v.as_object().unwrap().clone() }

    #[test]
    fn quiet_when_nothing_waits_and_proposals_never_wait() {
        let all = vec![
            ("goals".to_owned(), o(json!({"list": "goals", "items": [], "goals": [], "proposals": [{"id": "g-job", "title": "Get a job", "kind": "goal", "shown": 0}]}))),
            ("scheduled".to_owned(), o(json!({"list": "scheduled", "items": [{"id": "s-1", "title": "Later", "due": 10_000}], "proposals": [{"id": "s-2", "title": "P", "due": 5}]}))),
            ("task-done".to_owned(), o(json!({"title": "Done job", "state": "done"}))),
        ];
        assert_eq!(compute(&all, 1000), (vec![], vec![]));
    }

    #[test]
    fn real_blocks_wait_an_answered_ask_does_not_and_silence_is_unsure() {
        let all = vec![
            ("goals".to_owned(), o(json!({"list": "goals", "goals": [], "items": [
                {"id": "a-1", "title": "Approve the Metal toolchain download", "detail": "blocks Arsenal 1.0", "goal": "g-arsenal",
                 "proposal": {"text": "", "actions": [{"label": "Allow", "action": "yes"}, {"label": "Not now", "action": "later"}]}},
                {"id": "a-2", "title": "Answered", "chosen": "yes"},
                {"id": "a-3", "title": "Ania's", "next": "ania"}]}))),
            ("scheduled".to_owned(), o(json!({"list": "scheduled", "items": [{"id": "s-1", "title": "Dentist", "due": 1}, {"id": "s-2", "title": "Ticked", "due": 0, "done": true}]}))),
            ("task-a".to_owned(), o(json!({"title": "Arsenal 1.0", "state": "failed", "stage": "Build broke", "goal": "g-arsenal"}))),
            ("task-b".to_owned(), o(json!({"title": "Picks", "state": "running", "updated": 100.0}))),
            ("task-c".to_owned(), o(json!({"title": "Fresh", "state": "running", "updated": 3000.0}))),
            ("v".to_owned(), o(json!({"preset": "viewer", "title": "Report", "state": "failed"}))),
        ];
        let (w, u) = compute(&all, 3000);
        let ids: Vec<&str> = w.iter().map(|x| x["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["job:task-a", "missed:s-1"]);
        assert_eq!(u.len(), 1);
        assert_eq!((u[0]["title"].as_str(), u[0]["since"].as_i64()), (Some("Picks"), Some(100)));
    }

    /// A missed plan says "Plan"; a missed Apple reminder does not; a linked wake, a delivered or cancelled one and
    /// old history never wait.
    #[test]
    fn missed_plans_are_marked_and_settled_or_linked_rows_never_wait() {
        let now = 1_797_263_406;
        let all = vec![("scheduled".to_owned(), o(json!({"list": "scheduled", "items": [
            {"id": "plan", "title": "Gym", "due": now - 7200},
            {"id": "apple", "title": "Dentist", "due": now - 7200, "source": "reminders"},
            {"id": "linked", "title": "Quota", "due": now - 7200, "wake": "wake-1", "wake_state": "pending"},
            {"id": "sent", "title": "Delivered", "due": now - 7200, "wake": "wake-2", "wake_state": "delivered"},
            {"id": "off", "title": "Cancelled", "due": now - 7200, "wake": "wake-3", "wake_state": "cancelled"},
            {"id": "old", "title": "Tonight's GPU chain", "due": now - 30 * 86400}]})))];
        let (w, _) = compute(&all, now);
        let got: Vec<(&str, &str)> = w.iter().map(|x| (x["id"].as_str().unwrap(), x["title"].as_str().unwrap())).collect();
        assert_eq!(got, [("missed:plan", "Missed: Plan · Gym"), ("missed:apple", "Missed: Dentist")]);
    }

    /// Review of fa3ed5fb3 (bug note 2026-12-13T00-19-34): a worker's question under a stage the island agent renamed
    /// ("Picking a voice") is still the relay's, never "waits on you"; a secret card's "Needs you" still waits on Toby.
    #[test]
    fn a_question_under_a_renamed_stage_asks_heimdall_not_toby() {
        let all = vec![
            ("task-q".to_owned(), o(json!({"title": "Voices", "state": "waiting", "stage": "Picking a voice",
                "parts": [{"type": "text", "value": "Which voice?", "t3q": true}]}))),
            ("task-s".to_owned(), o(json!({"title": "Sign-in", "state": "waiting", "stage": "Needs you", "attention": "waiting",
                "parts": [{"type": "openButton", "target": "t3code://threads/e/t", "t3q": true}]}))),
        ];
        let (w, _) = compute(&all, 3000);
        let ids: Vec<&str> = w.iter().map(|x| x["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["job:task-s"], "{w:?}");
    }

    #[test]
    fn the_line_is_rewritten_only_when_it_changes_or_grows_old_and_a_choice_reaches_its_source() {
        let d = tempfile::tempdir().unwrap();
        let r = Root(d.path().to_path_buf());
        r.ensure().unwrap();
        let now = 10_000i64;
        crate::goals::ops::write_list(&r, "scheduled", &o(json!({"id": "scheduled", "list": "scheduled", "items": [
            {"id": "s-1", "title": "Pick the cut", "due": now - 3600}]}))).unwrap();
        assert!(write(&r, now).unwrap());
        assert!(!write(&r, now + 60).unwrap());
        assert!(write(&r, now + REFRESH_S).unwrap());
        let line = choose(&r, "missed:s-1", "drop").unwrap();
        assert!(line.contains("dropped the missed promise"), "{line}");
        assert!(plan::items(&r.read("scheduled").unwrap()).is_empty(), "the dropped item leaves");
        assert!(r.read("scheduled").unwrap()["guarantee"]["waiting"].as_array().unwrap().is_empty());
        assert!(choose(&r, "missed:gone", "drop").unwrap().contains("no longer waits"));
    }
}
