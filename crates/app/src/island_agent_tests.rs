//! The island agent: when it is woken (a fake clock), what its answer may write, and one call end to end against a
//! fake model (no real call).
use super::*;
use crate::islands::train::{Status, Train};
use std::sync::Mutex;

/// Every thread verified direct (the synthetic control for the tests that are not about ancestry).
fn direct() -> Surface { Arc::new(|_: &str| Some(true)) }
fn triggers() -> Triggers { Triggers::new(direct()) }

fn snap(island: &str, stage: &str, state: &str) -> Snapshot {
    Snapshot {
        island: island.into(),
        thread: format!("t-{island}"),
        state: state.into(),
        signals: stages::Signals { run: "r1".into(), started: 0.0, now: 600.0, stage: stage.into(), stage_since: 300.0,
            changes: vec![(0.0, "Starting".into()), (300.0, stage.into())], ..Default::default() },
        raw: Default::default(),
        image: None,
        question: None,
        drawn: false,
    }
}

fn training(loss_n: usize, evals: usize) -> Train {
    Train { run: "decider-v5".into(), status: Some(Status::Live), step: Some(400), total: Some(2126), loss: (0..loss_n.min(48)).map(|i| 0.5 - i as f64 * 0.005).collect(),
        loss_n, last_loss: Some(0.31), tok_s: vec![3100.0, 3080.0, 3120.0], evals: (0..evals).map(|i| (400 * (i as u64 + 1), vec![("suggest_auc".into(), 0.877483)])).collect(), ..Default::default() }
}

#[test]
fn a_stage_change_calls_once_after_the_coalescing_window_and_not_again_within_two_minutes() {
    let mut t = triggers();
    t.observe(snap("a", "Starting", "running"), 0.0);
    assert_eq!(t.next(1000.0), None, "a new island at Starting has nothing to draw");
    t.observe(snap("a", "Reading", "running"), 10.0);
    assert_eq!(t.next(1000.0), None, "Reading is still Preparing: no call");
    t.observe(snap("a", "Testing", "running"), 20.0);
    assert_eq!(t.next(20.0 + COALESCE - 1.0), None, "changes coalesce for 90 s");
    t.observe(snap("a", "Sub-agents", "running"), 60.0);
    assert_eq!(t.next(20.0 + COALESCE), Some(("a".into(), Reason::Stage)), "the first reason's clock, not the latest");
    let s = t.begin("a", 110.0).unwrap();
    assert_eq!(s.signals.stage, "Sub-agents", "the call takes the newest snapshot");
    t.observe(snap("a", "Reviewing", "running"), 120.0);
    assert_eq!(t.next(120.0 + COALESCE), None, "at least two minutes between calls");
    assert_eq!(t.next(110.0 + MIN_GAP), Some(("a".into(), Reason::Stage)));
    assert_eq!(t.wake_at(), Some(110.0 + MIN_GAP));
}

#[test]
fn a_run_end_a_picture_and_an_eval_wake_it_and_loss_is_throttled() {
    let mut t = triggers();
    let mut s = snap("d", "Training", "running");
    s.signals.train = Some(training(10, 0));
    t.observe(s.clone(), 0.0);
    t.begin("d", 100.0).unwrap();
    // Three new loss points: not yet; five: yes, once per ten minutes.
    s.signals.train = Some(training(13, 0));
    t.observe(s.clone(), 200.0);
    assert_eq!(t.next(1000.0), None);
    s.signals.train = Some(training(15, 0));
    t.observe(s.clone(), 300.0);
    assert_eq!(t.next(1000.0), None, "the first call counted as the loss call: ten minutes");
    s.signals.train = Some(training(16, 0));
    t.observe(s.clone(), 100.0 + LOSS_EVERY);
    assert_eq!(t.next(100.0 + LOSS_EVERY + COALESCE), Some(("d".into(), Reason::Loss)));
    t.begin("d", 100.0 + LOSS_EVERY + COALESCE).unwrap();
    // A new eval wakes it at once (after the window).
    let at = 2000.0;
    s.signals.train = Some(training(17, 1));
    t.observe(s.clone(), at);
    assert_eq!(t.next(at + COALESCE), Some(("d".into(), Reason::Eval)));
    t.begin("d", at + COALESCE).unwrap();
    // A new picture.
    s.image = Some("/x/pictures/d-1.png".into());
    t.observe(s.clone(), 3000.0);
    assert_eq!(t.next(3000.0 + COALESCE), Some(("d".into(), Reason::Picture)));
    t.begin("d", 3000.0 + COALESCE).unwrap();
    // own1810: a helper finished is no news of the parent's: no wake.
    s.raw.children = vec![json!({"title": "Judge", "status": "completed", "settled": true})];
    t.observe(s.clone(), 3500.0);
    assert_eq!(t.next(3500.0 + COALESCE), None);
    // The run ends while another reason waits: the end wins.
    s.signals.stage = "Testing".into();
    t.observe(s.clone(), 4000.0);
    s.state = "done".into();
    t.observe(s.clone(), 4010.0);
    assert_eq!(t.next(4000.0 + COALESCE), Some(("d".into(), Reason::End)));
}

/// Islands audit, 17 Nov: 137 gaps over 30 minutes while the job kept working, and the same now line through 204 new
/// replies. Now something new said wakes the writer, and while the job works a heartbeat comes every ten minutes, with or
/// without a change; a job at rest gets none.
#[test]
fn the_heartbeat_comes_every_ten_minutes_while_the_job_works_and_never_at_rest() {
    let mut t = triggers();
    let mut s = snap("h", "Testing", "running");
    s.raw.read = json!({"thread": {"status": "running"}});
    t.observe(s.clone(), 0.0);
    t.begin("h", 100.0).unwrap();
    t.observe(s.clone(), 100.0 + HEARTBEAT - 60.0);
    assert_eq!(t.next(100.0 + HEARTBEAT - 60.0 + COALESCE), None, "not ten minutes yet");
    t.observe(s.clone(), 100.0 + HEARTBEAT + 10.0);
    assert_eq!(t.next(100.0 + HEARTBEAT + 10.0 + COALESCE), Some(("h".into(), Reason::Heartbeat)), "the job works: no change needed");
    // Deferred (no key, Islands off): looked at again after DEFER.
    t.defer("h", 5000.0);
    assert_eq!(t.next(5000.0 + DEFER - 1.0), None);
    assert_eq!(t.next(5000.0 + DEFER), Some(("h".into(), Reason::Heartbeat)));
    // At rest (its turn over, nothing known to run): no heartbeat, however long.
    let mut r = triggers();
    let mut rest = snap("r", "Testing", "running");
    rest.raw.read = json!({"thread": {"status": "completed"}});
    r.observe(rest.clone(), 0.0);
    r.begin("r", 100.0).unwrap();
    r.observe(rest.clone(), 100.0 + 3.0 * HEARTBEAT);
    assert_eq!(r.next(100.0 + 3.0 * HEARTBEAT + COALESCE), None);
    // A background command it started keeps it working.
    rest.signals.background_open = 1;
    r.observe(rest.clone(), 100.0 + 3.0 * HEARTBEAT + 1.0);
    assert_eq!(r.next(100.0 + 3.0 * HEARTBEAT + 1.0 + COALESCE), Some(("r".into(), Reason::Heartbeat)));
}

/// Review 18 Nov: a helper waiting on Toby is not work, and heartbeats stop after `QUIET_BEATS` in a row with the thread
/// unmoved (a background command left open), until the thread moves again.
#[test]
fn heartbeats_skip_waiting_helpers_and_stop_on_a_quiet_thread_until_it_moves() {
    use crate::islands::helpers::State;
    // Its turn over, one helper asking Toby: at rest.
    let mut w = snap("w", "Testing", "running");
    w.raw.read = json!({"thread": {"status": "completed"}});
    w.raw.children = vec![json!({"threadId": "c1", "title": "Ideas", "status": "waiting", "updatedAt": "2026-11-18T01:00:00Z"})];
    assert!(helpers_of(&w).iter().any(|h| h.state == State::Waiting), "{:?}", helpers_of(&w));
    let mut t = triggers();
    t.observe(w.clone(), 0.0);
    t.begin("w", 100.0).unwrap();
    t.observe(w.clone(), 100.0 + 3.0 * HEARTBEAT);
    assert_eq!(t.next(100.0 + 3.0 * HEARTBEAT + COALESCE), None, "a waiting helper is no heartbeat");
    // The same helper working is.
    w.raw.children[0]["status"] = json!("running");
    assert!(helpers_of(&w).iter().any(|h| h.state == State::Working));

    // A background command open, the thread unmoved: three heartbeats, then none.
    let mut q = snap("q", "Testing", "running");
    q.raw.read = json!({"thread": {"status": "completed", "itemCount": 40}, "items": [{"type": "command", "updatedAt": "2026-11-18T01:00:00Z"}]});
    q.signals.background_open = 1;
    let mut t = triggers();
    t.observe(q.clone(), 0.0);
    let mut now = 100.0;
    t.begin("q", now).unwrap();
    for beat in 1..=QUIET_BEATS {
        now += HEARTBEAT + 1.0;
        t.observe(q.clone(), now);
        assert_eq!(t.next(now + COALESCE), Some(("q".into(), Reason::Heartbeat)), "beat {beat}");
        now += COALESCE;
        t.begin("q", now).unwrap();
    }
    for _ in 0..3 {
        now += HEARTBEAT + 1.0;
        t.observe(q.clone(), now);
        assert_eq!(t.next(now + COALESCE), None, "quiet: no more heartbeats");
    }
    // The thread moves (a new item): heartbeats resume, and the count starts again.
    q.raw.read["thread"]["itemCount"] = json!(41);
    q.raw.read["items"].as_array_mut().unwrap().push(json!({"type": "command", "updatedAt": "2026-11-18T03:00:00Z"}));
    now += 1.0;
    t.observe(q.clone(), now);
    assert_eq!(t.next(now + COALESCE), Some(("q".into(), Reason::Heartbeat)), "resumes on a change");
    now += COALESCE;
    t.begin("q", now).unwrap();
    for beat in 1..=QUIET_BEATS {
        now += HEARTBEAT + 1.0;
        t.observe(q.clone(), now);
        assert_eq!(t.next(now + COALESCE), Some(("q".into(), Reason::Heartbeat)), "beat {beat} after the change");
        now += COALESCE;
        t.begin("q", now).unwrap();
    }
    now += HEARTBEAT + 1.0;
    t.observe(q.clone(), now);
    assert_eq!(t.next(now + COALESCE), None);
}

/// Something new the agent said wakes the writer (after the coalescing window and two minutes after the last call); the
/// same sentence again does not.
#[test]
fn something_new_the_agent_said_wakes_the_writer() {
    let mut t = triggers();
    let mut s = snap("s", "Testing", "running");
    s.signals.say = Some("Reading the transcript of the channel.".into());
    t.observe(s.clone(), 0.0);
    t.begin("s", 100.0).unwrap();
    t.observe(s.clone(), 200.0);
    assert_eq!(t.next(1000.0), None, "the same sentence");
    s.signals.say = Some("Writing the channel notes.".into());
    t.observe(s.clone(), 300.0);
    assert_eq!(t.next(300.0 + COALESCE), Some(("s".into(), Reason::Said)));
    // own1810: a helper stopped is not the parent's news: no wake.
    t.begin("s", 400.0).unwrap();
    s.raw.native = vec![json!({"type": "subagent", "itemId": "i1", "title": "Ideas", "status": "interrupted", "updatedAt": "2026-11-17T11:22:43Z"})];
    t.observe(s.clone(), 450.0);
    assert_eq!(t.next(450.0 + COALESCE + MIN_GAP), None);
}

#[test]
fn the_longest_waiting_island_goes_first() {
    let mut t = triggers();
    t.observe(snap("b", "Testing", "running"), 50.0);
    t.observe(snap("a", "Testing", "running"), 10.0);
    assert_eq!(t.next(500.0).unwrap().0, "a");
}

fn png(dir: &std::path::Path, name: &str) -> String {
    let p = dir.join(name);
    std::fs::write(&p, b"\x89PNG\r\n\x1a\n0000000000").unwrap();
    p.to_string_lossy().into_owned()
}

fn answer(over: Value) -> String {
    let mut a = json!({"title": "Decider V5", "icon": "brain", "state": "running", "stage": "Training", "summary": "Training; step 400 is the new best"});
    for (k, v) in over.as_object().unwrap() { a[k] = v.clone(); }
    a.to_string()
}

#[test]
fn the_signals_carry_the_contracts_fields_and_the_pictures_age() {
    let mut s = snap("d", "Training", "running");
    s.signals.train = Some(training(30, 1));
    s.signals.brief = Some("Train Decider V5 on the new data".into());
    s.signals.recent = vec![(500.0, "said: Step 400 eval is the best so far.".into())];
    s.signals.picture_at = Some(300.0);
    s.image = Some("/x/pictures/d-1.png".into());
    let island = json!({"title": "Decider V5", "sent": "Train Decider V5 on the new data"}).as_object().unwrap().clone();
    let v = signals(&s, &island, Some(&json!({"title": "Decider V5", "icon": "brain"})));
    for k in ["task", "goal", "now", "elapsed_min", "state_hint", "stage", "history", "recent", "counters", "metrics", "previous_island", "sent"] {
        assert!(v.get(k).is_some(), "{k} in {v}");
    }
    assert!(v.get("subagents").is_none() && v.get("helper_counts").is_none(), "own1810: no helper in the signals");
    assert_eq!(v["counters"]["latest_picture"], "/x/pictures/d-1.png");
    assert_eq!(v["counters"]["picture_min_ago"], json!(5.0), "named at 300 s, now 600 s");
    assert_eq!(v["metrics"]["evals_percent"]["suggest_auc"], json!(87.7));
    assert_eq!(v["elapsed_min"], json!(10.0));
    assert!(message(&v).starts_with("<signals>\n{") && message(&v).ends_with("</signals>\n\nDraw the island for this moment."));
    // A failed job's history ends in a red Failed stage; a question is Asks Heimdall.
    let mut f = snap("d", "Testing", "failed");
    f.signals.changes.push((500.0, "Failed".into()));
    let h = signals(&f, &island, None)["history"].clone();
    assert_eq!(h.as_array().unwrap().last().unwrap()[0], "Failed");
    let mut q = snap("d", "Testing", "waiting");
    q.question = Some(binding::Question { request: "r".into(), items: vec![binding::Item { id: "q1".into(), header: Some("Dangerous rm".into()), text: "rm -rf /tmp/x".into(),
        multi_select: false, allow_other: false, options: vec![binding::Opt { label: "Allow".into(), description: None }, binding::Opt { label: "Deny".into(), description: None }] }] });
    let v = signals(&q, &island, None);
    // Bug note 2026-12-13T00-19-34: Heimdall's to answer, so no options to draw as buttons.
    assert_eq!((v["stage"].as_str(), v["question"]["prompt"].as_str(), v["question"]["to"].as_str(), v["question"].get("options")), (Some("Asks Heimdall"), Some("rm -rf /tmp/x"), Some("Heimdall"), None));
}

#[test]
fn checks_catch_long_lines_banned_counters_invented_numbers_and_unreal_paths() {
    let d = tempfile::tempdir().unwrap();
    let (shot, stray) = (png(d.path(), "shot.png"), png(d.path(), "stray.png"));
    let page = d.path().join("report.html");
    std::fs::write(&page, "<h1>r</h1>").unwrap();
    let mut s = snap("d", "Training", "running");
    s.image = Some(shot.clone());
    s.signals.train = Some(training(30, 1));
    let sig = signals(&s, &Map::new(), None);
    let loss: Vec<f64> = s.signals.train.as_ref().unwrap().loss.clone();
    let c = check(&answer(json!({"parts": [{"type": "line", "points": loss, "unit": "loss"}, {"type": "bars", "unit": "%", "max": 100,
        "items": [{"label": "Suggest AUC", "value": 87.7}, {"label": "Made up", "value": 55}, {"label": "Steps", "value": 2126}]}]})), &sig, &s);
    assert!(c.failures.is_empty(), "{:?}", c.failures);
    assert_eq!(c.parts.len(), 2);
    assert_eq!(c.parts[1]["items"].as_array().unwrap().len(), 2, "an invented bar is left out");
    assert_eq!(c.summary.as_deref(), Some("Training; step 400 is the new best"));
    // Over-long lines and banned counters are failures (the repair turn), and are never written.
    let c = check(&answer(json!({"title": "The Decider V5 training run", "stage": "Running the e2e check", "summary": "Training the decider and checking each eval as it lands",
        "parts": [{"type": "stat", "value": "7", "unit": "sources read"}, {"type": "stat", "value": "0", "unit": "tests passed"}, {"type": "stat", "value": "12", "unit": "files changed"}]})), &sig, &s);
    let f = c.failures.join(" | ");
    for want in ["title", "stage", "summary 55 characters", "sources read", "a counter of 0", "files changed"] { assert!(f.contains(want), "{want} in {f}") }
    assert!(c.parts.is_empty() && c.summary.is_none() && c.title.is_none());
    // Pictures: only the island's stored latest picture; open targets must exist.
    let c = check(&answer(json!({"parts": [{"type": "image", "path": stray}, {"type": "image", "path": shot, "open": shot}], "open": page.to_string_lossy()})), &sig, &s);
    assert_eq!(c.parts, vec![json!({"type": "image", "path": shot, "open": shot, OWN_PART: true})]);
    assert!(c.failures.iter().any(|f| f.contains("not the latest picture")));
    assert_eq!(c.open.as_deref(), Some(page.to_str().unwrap()));
    assert!(check(&answer(json!({"open": "/nowhere/x.html"})), &sig, &s).failures.iter().any(|f| f.contains("does not exist")));
    // Text and buttons are the binding's; more than two graphics is a failure; a fenced answer still parses.
    let c = check(&format!("```json\n{}\n```", answer(json!({"parts": [{"type": "text", "value": "rm -rf x"}, {"type": "button", "label": "Allow", "action": "allow"}]}))), &sig, &s);
    assert!(c.parts.is_empty() && c.failures.is_empty());
    assert_eq!(check("not json", &sig, &s).failures, vec!["not one JSON object".to_string()]);
    // State: code's (islands audit, 17 Nov). An answer's state, even an odd one, is no failure and is never written.
    assert!(check(&answer(json!({"state": "exploded"})), &sig, &s).failures.is_empty());
    // Words only: an answer without state or stage passes.
    let c = check(&json!({"title": "Decider V5", "icon": "brain", "summary": "Training; step 400 is the new best"}).to_string(), &sig, &s);
    assert!(c.failures.is_empty(), "{:?}", c.failures);
    assert_eq!(c.summary.as_deref(), Some("Training; step 400 is the new best"));
    // own1810: helpers' names in an answer are accepted and dropped, never a failure and never kept.
    let mut h = s.clone();
    h.raw.children = vec![json!({"title": "Fresh review of the fix", "status": "running"}), json!({"title": "Curate the models", "status": "completed", "settled": true})];
    let hsig = signals(&h, &Map::new(), None);
    let c = check(&answer(json!({"helpers": [{"id": "a", "title": "Curate models", "state": "now"}, {"id": "b", "title": "Fresh review"}]})), &hsig, &h);
    assert!(c.failures.is_empty(), "{:?}", c.failures);
    assert_eq!(c.helpers, Some(vec![]));
}

#[test]
fn applying_writes_the_checked_island_and_hands_the_now_line_to_the_agent() {
    let d = tempfile::tempdir().unwrap();
    let root = Root(d.path().to_path_buf());
    root.put("d", json!({"title": "Task", "state": "running", "summary": "Code's first sentence", "thread": {"id": "t", "title": "Task"}, "parts": [
        {"type": "text", "value": "Which?", "t3q": true},
        {"type": "bars", "items": [], "refresher": true},
        {"type": "stat", "value": "1", OWN_PART: true},
        {"type": "band", "code": true, "segments": []}]}).as_object().unwrap()).unwrap();
    let c = Checked { title: Some("Decider V5".into()), icon: Some("brain".into()), summary: Some("Training; step 400 is the new best".into()),
        parts: vec![json!({"type": "line", "points": [1.0, 0.5], "unit": "loss", OWN_PART: true})], helpers: Some(vec![json!({"title": "Fresh review", "state": "now"})]), ..Default::default() };
    assert!(apply(&root, "d", "run-1", "Training", "", None, &c).unwrap());
    let o = root.read("d").unwrap();
    let types: Vec<&str> = o["parts"].as_array().unwrap().iter().map(|p| p["type"].as_str().unwrap()).collect();
    assert_eq!(types, ["line", "text", "band"], "its graphic first, the question, the band last; the refresher's and its old part go");
    assert_eq!((o["title"].as_str(), o["icon"].as_str()), (Some("Decider V5"), Some("brain")), "an island still called Task takes the agent's title");
    assert_eq!((o["summary"].as_str(), o["summaryRun"].as_str(), o["summaryStage"].as_str()), (Some("Training; step 400 is the new best"), Some("run-1"), Some("Training")));
    assert!(o.get("helpers").is_none(), "own1810: a helper name handed to apply is never written");
    assert_eq!(o["state"], "running", "state is code's");
    assert!(!apply(&root, "d", "run-1", "Training", "", None, &c).unwrap(), "unchanged: not rewritten");
    // The now line's first writing is kept with it (`summaryAt`); the same line again keeps its time.
    let at = root.read("d").unwrap()["summaryAt"].as_f64().unwrap();
    assert!(at > 0.0);
    // A done island stays done whatever the answer said (the state is code's, islands audit 17 Nov).
    root.patch("d", |o| { o.insert("state".into(), json!("done")); }).unwrap();
    apply(&root, "d", "run-1", "end", "", None, &Checked { summary: Some("Stopped at the usage limit".into()), ..c.clone() }).unwrap();
    assert_eq!(root.read("d").unwrap()["state"], "done");
    assert!(root.read("d").unwrap()["summaryAt"].as_f64().unwrap() >= at, "a new line, a new time");
    assert!(!apply(&root, "d", "run-1", "Training", "", None, &c).unwrap(), "late working answer after completion");
    root.patch("d", |o| { o.insert("boundRun".into(), json!("run-2")); }).unwrap();
    assert!(!apply(&root, "d", "run-1", "end", "", None, &c).unwrap(), "old run");
    assert!(!apply(&root, "gone", "run-1", "Training", "", None, &c).unwrap(), "a removed island stays removed");
    // Bug note 2026-11-06T12-02-01: the title is code's, from the task; an agent naming it after its latest lines
    // ("Talkie CVs" on a four-CV task) changes nothing.
    root.put("cvs", json!({"title": "CVs", "state": "running", "thread": {"id": "t2", "title": "CVs"}}).as_object().unwrap()).unwrap();
    apply(&root, "cvs", "run-1", "Editing", "", None, &Checked { title: Some("Talkie CVs".into()), ..c.clone() }).unwrap();
    assert_eq!(root.read("cvs").unwrap()["title"], "CVs");
}

/// Bug notes 2026-11-10T17-12-35, 17-13-24, 18-32-39: the island agent names the thing and corrects it as the work
/// changes; Heimdall's own name (islands_put) sticks; a name never repeats another island's; and a name given to a
/// thread's island comes back when a new run re-makes the island after it retired.
#[test]
fn the_island_agent_names_the_island_and_heimdalls_name_sticks_through_new_runs() {
    let d = tempfile::tempdir().unwrap();
    let h = crate::islands::Host::new(Root(d.path().to_path_buf()), None);
    let root = h.root.clone();
    let task = "Rebuild the office AI hardware page (Opus 5.5, same brief)";
    crate::islands::binding::task_island(&h, "th-office", task, "").unwrap();
    let id = "task-office-ai-hardware";
    let o = root.read(id).unwrap();
    assert_eq!((o["title"].as_str(), o["titleBy"].as_str()), (Some("Office AI hardware"), Some("task")), "the placeholder, marked as code's");
    // Review 1111 S2: Heimdall re-sending the placeholder with an update is not a naming; the worker may still rename.
    crate::islands::tools::put(&h, &json!({"id": id, "title": " Office AI hardware", "stage": "Reading"})).unwrap();
    let o = root.read(id).unwrap();
    assert_eq!((o["title"].as_str(), o["titleBy"].as_str(), o["stage"].as_str()), (Some("Office AI hardware"), Some("task"), Some("Reading")));
    assert!(crate::islands::names::named(&root, "th-office").is_none());
    let named = |t: &str| Checked { title: Some(t.into()), ..Default::default() };
    // The worker's first update names it; a later one corrects it when the work changed.
    assert!(apply(&root, id, "run-1", "Building", task, None, &named("Hardware page")).unwrap());
    assert_eq!((root.read(id).unwrap()["title"].as_str(), root.read(id).unwrap()["titleBy"].as_str()), (Some("Hardware page"), Some("worker")));
    apply(&root, id, "run-1", "Building", task, None, &named("Hardware bench")).unwrap();
    assert_eq!(root.read(id).unwrap()["title"], "Hardware bench");
    // Never a name another island shows.
    root.put("other", json!({"title": "Heimdall bench", "state": "running"}).as_object().unwrap()).unwrap();
    apply(&root, id, "run-1", "Building", task, None, &named("heimdall bench")).unwrap();
    assert_eq!(root.read(id).unwrap()["title"], "Hardware bench");
    // Heimdall renames it: the worker copies that from now on and cannot overwrite it.
    crate::islands::tools::put(&h, &json!({"id": id, "title": "AI hardware website"})).unwrap();
    assert_eq!(root.read(id).unwrap()["titleBy"], "agent");
    apply(&root, id, "run-2", "Building", task, None, &named("Hardware page")).unwrap();
    assert_eq!(root.read(id).unwrap()["title"], "AI hardware website");
    let mut sn = snap(id, "Building", "running");
    sn.island = id.into();
    let sig = signals(&sn, &root.read(id).unwrap(), None);
    assert_eq!(sig["title_fixed"], true);
    let c = check(&answer(json!({"title": "Hardware page"})), &sig, &sn);
    assert!(c.failures.iter().any(|f| f.contains("copy it exactly")), "{:?}", c.failures);
    // Bug note 2026-12-12T15-17-44: the thread is sent new work after Heimdall named it; the name is free again and
    // the island agent renames it. A follow-up older than the name leaves it fixed.
    let named_at = root.read(id).unwrap()["titleAt"].as_f64().expect("Heimdall's name carries when it was given");
    sn.signals.toby_at = Some(named_at - 5.0);
    assert_eq!(signals(&sn, &root.read(id).unwrap(), None)["title_fixed"], true);
    apply(&root, id, "run-2", "Building", task, Some(named_at - 5.0), &named("Hardware page")).unwrap();
    assert_eq!(root.read(id).unwrap()["title"], "AI hardware website");
    sn.signals.toby_at = Some(named_at + 5.0);
    assert!(signals(&sn, &root.read(id).unwrap(), None).get("title_fixed").is_none());
    assert!(apply(&root, id, "run-2", "Building", task, Some(named_at + 5.0), &named("Release 0.2.2")).unwrap());
    assert_eq!((root.read(id).unwrap()["title"].as_str(), root.read(id).unwrap()["titleBy"].as_str()), (Some("Release 0.2.2"), Some("worker")));
    crate::islands::tools::put(&h, &json!({"id": id, "title": "AI hardware website"})).unwrap();
    // The island retires after Toby saw it done; a message starts a new run and the island is made again: Heimdall's
    // name comes back, not the task title's.
    root.remove(id).unwrap();
    h.bindings.unbind(id);
    crate::islands::binding::task_island(&h, "th-office", task, "").unwrap();
    let back: Vec<_> = root.all().into_iter().filter(|(_, o)| crate::islands::names::thread_of(o) == Some("th-office")).collect();
    assert_eq!(back.len(), 1);
    assert_eq!((back[0].1["title"].as_str(), back[0].1["titleBy"].as_str()), (Some("AI hardware website"), Some("agent")));
    // The same for a name the worker gave.
    crate::islands::binding::task_island(&h, "th-bench", "Report: how to build a Heimdall benchmark", "").unwrap();
    let bench = root.all().into_iter().find(|(_, o)| crate::islands::names::thread_of(o) == Some("th-bench")).unwrap();
    assert_eq!(bench.1["title"], "Heimdall benchmark");
    apply(&root, &bench.0, "run-1", "Running", "Report: how to build a Heimdall benchmark", None, &named("Bench run")).unwrap();
    root.remove(&bench.0).unwrap();
    h.bindings.unbind(&bench.0);
    crate::islands::binding::task_island(&h, "th-bench", "Report: how to build a Heimdall benchmark", "").unwrap();
    let again = root.all().into_iter().find(|(_, o)| crate::islands::names::thread_of(o) == Some("th-bench")).unwrap();
    assert_eq!((again.1["title"].as_str(), again.1["titleBy"].as_str()), (Some("Bench run"), Some("worker")));
}

#[test]
fn the_input_is_the_goal_a_recent_window_each_sub_agent_and_the_previous_island() {
    let mut s = snap("p", "Sub-agents", "running");
    s.signals.brief = Some(format!("Prepare the Arsenal promo for X.\n\nRun a beauty climb with two judges. {}", "x".repeat(2000)));
    let now = chrono::Utc::now();
    let at = |min: i64| (now - chrono::Duration::minutes(min)).to_rfc3339();
    s.raw.children = vec![
        json!({"title": "Opus judge round 1", "status": "completed", "settled": true, "updatedAt": at(20), "model": "claude-opus-5-5"}),
        json!({"title": "Sol judge round 2 [heimdall:abc]", "status": "running", "updatedAt": at(1), "model": "gpt-6.1-sol"}),
        json!({"title": "Opus judge round 2", "status": "failed", "updatedAt": at(3)}),
    ];
    let prev = json!({"title": "Arsenal promo", "summary": "Judging round 1", "html": "<x-line series=\"6.1\"></x-line>", "parts": [{"type": "stat", "value": "6"}], "helpers": [], "sent": "x"});
    let v = signals(&s, &Map::new(), Some(&prev));
    let goal = v["goal"].as_str().unwrap();
    assert!(goal.starts_with("Prepare the Arsenal promo for X. Run a beauty climb") && goal.chars().count() <= GOAL_CHARS, "{goal}");
    // own1810: no sub-agent reaches the parent's signals: no name, state, model or count; the parent still works.
    let text = v.to_string();
    for leak in ["judge round", "gpt-6.1-sol", "claude-opus-5-5", "subagents", "helper_counts", "helpers_at_work"] { assert!(!text.contains(leak), "{leak} in {text}") }
    assert_eq!(v["job"]["state"], "working", "a helper at work keeps the parent working");
    assert_eq!(v["stage"], "Sub-agents", "the parent's own stage stays");
    assert_eq!(v["previous_island"], json!({"title": "Arsenal promo", "summary": "Judging round 1", "html": "<x-line series=\"6.1\"></x-line>"}), "the history it carries, without its fallback");
    assert_eq!(v["counters"], json!({}), "no zero counters");
}

/// F7 (10 Nov) grounded "4 sub-agents, 3 done" in the `subagents` list. own1810 (Toby, 14 Dec 18:10): that list is gone,
/// so no helper count is grounded; a list the signals still carry is counted, and a number no list or field carries
/// still fails.
#[test]
fn counts_of_the_signals_lists_are_grounded_and_invented_numbers_still_fail() {
    let mut s = snap("p", "Sub-agents", "running");
    let now = chrono::Utc::now().to_rfc3339();
    s.raw.children = vec![
        json!({"title": "Port parser", "status": "completed", "settled": true, "updatedAt": now}),
        json!({"title": "Port solver", "status": "completed", "settled": true, "updatedAt": now}),
        json!({"title": "Port tests", "status": "completed", "settled": true, "updatedAt": now}),
        json!({"title": "Fresh review", "status": "running", "updatedAt": now}),
    ];
    let sig = signals(&s, &Map::new(), None);
    // own1810: the helpers are not counted in the signals at all (no count the writer could draw).
    assert!(sig.get("helper_counts").is_none() && sig.get("subagents").is_none() && sig["job"].get("helpers_at_work").is_none(), "{sig}");
    assert!(!sig.to_string().contains("Port "), "no helper name: {sig}");
    // A list the signals do carry is still counted (`implied_counts`): the parent's own recent lines.
    let mut r = s.clone();
    r.signals.recent = vec![(500.0, "said: a".into()), (510.0, "said: b".into()), (520.0, "said: c".into())];
    let rsig = signals(&r, &Map::new(), None);
    assert!(implied_counts(&rsig).contains(&3.0));
    let c = check(&answer(json!({"summary": "Reviewing the solver port", "html": "<p>57 sub-agents</p>"})), &sig, &s);
    assert_eq!(c.failures, vec!["the html's 57 is not in the signals".to_string()]);
}

struct FakeModel { answers: Mutex<Vec<String>>, messages: Mutex<Vec<String>> }
#[async_trait::async_trait]
impl Model for FakeModel {
    async fn ask(&self, _: &crate::background_call::Endpoint, message: String) -> Result<String> {
        self.messages.lock().unwrap().push(message);
        let mut a = self.answers.lock().unwrap();
        Ok(if a.len() > 1 { a.remove(0) } else { a[0].clone() })
    }
}

fn lab_cfg(root: &Root, model: Arc<FakeModel>, on: Arc<std::sync::atomic::AtomicBool>, key: Arc<Mutex<Option<String>>>) -> Config {
    Config {
        root: root.clone(),
        endpoint: Arc::new(move || crate::background_call::Endpoint { key: key.lock().unwrap().clone(), ..Default::default() }),
        enabled: Arc::new(move || on.load(std::sync::atomic::Ordering::Acquire)),
        model,
        surface: direct(),
    }
}

#[tokio::test]
async fn one_call_carries_the_signals_a_failed_check_gets_one_repair_turn_and_nothing_runs_without_a_key_or_while_off() {
    let d = tempfile::tempdir().unwrap();
    let root = Root(d.path().to_path_buf());
    root.put("d", json!({"title": "Task", "state": "running", "stage": "Training", "thread": {"id": "t-d"}}).as_object().unwrap()).unwrap();
    let mut s = snap("d", "Training", "running");
    s.signals.train = Some(training(20, 1));
    let loss = s.signals.train.as_ref().unwrap().loss.clone();
    let long = answer(json!({"summary": "Training the decider and checking each eval as it lands", "parts": [{"type": "stat", "value": "7", "unit": "sources read"}]}));
    let good = answer(json!({"parts": [{"type": "line", "points": loss, "unit": "loss"}]}));
    let model = Arc::new(FakeModel { answers: Mutex::new(vec![long.clone(), good.clone()]), messages: Mutex::new(vec![]) });
    let (on, key) = (Arc::new(std::sync::atomic::AtomicBool::new(false)), Arc::new(Mutex::new(None::<String>)));
    let cfg = lab_cfg(&root, model.clone(), on.clone(), key.clone());
    let mut t = triggers();
    t.observe(s, 0.0);
    // Islands off, then no credential: no call, looked at later.
    assert_eq!(run_one(&cfg, &mut t, "d", Reason::Stage, 100.0).await.unwrap(), None);
    on.store(true, std::sync::atomic::Ordering::Release);
    assert_eq!(out_line(&root), None, "Islands off is Toby's choice, not an outage");
    assert_eq!(run_one(&cfg, &mut t, "d", Reason::Stage, 100.0).await.unwrap(), None);
    assert!(model.messages.lock().unwrap().is_empty());
    // Night 1111 lane I: no usable account is said once, on Scheduled's guarantee, not left silent.
    assert_eq!(out_line(&root).as_deref(), Some("Island updates paused: no model account is usable"));
    crate::islands::guarantee::write(&root, 1000).unwrap();
    let g = crate::goals::ops::current(&root, "scheduled").unwrap()["guarantee"].clone();
    assert_eq!((g["unsure"][0]["id"].as_str(), g["unsure"][0]["line"].as_str()), (Some("island-agent"), Some("Island updates paused: no model account is usable")));
    *key.lock().unwrap() = Some("k".into());
    assert_eq!(run_one(&cfg, &mut t, "d", Reason::Eval, 1000.0).await.unwrap(), Some(true));
    assert_eq!(out_line(&root), None, "a call that goes through clears the line");
    let msgs = model.messages.lock().unwrap().clone();
    assert_eq!(msgs.len(), 2, "one call and one repair turn, never more");
    assert!(msgs[0].starts_with("<signals>") && msgs[0].contains("\"stage\": \"Training\""));
    assert!(msgs[1].starts_with(&msgs[0]) && msgs[1].contains(&long) && msgs[1].contains("summary 55 characters") && msgs[1].contains("sources read"),
        "the repair carries the whole input, the answer and the failures");
    let o = root.read("d").unwrap();
    assert_eq!((o["parts"][0]["type"].as_str(), o["title"].as_str(), o["icon"].as_str()), (Some("line"), Some("Decider V5"), Some("brain")));
    // Still failing after the repair: what fails is not written, and no third call.
    model.messages.lock().unwrap().clear();
    *model.answers.lock().unwrap() = vec![long.clone()];
    let mut s2 = snap("d", "Reviewing", "running");
    s2.signals.train = Some(training(20, 1));
    t.observe(s2, 2000.0);
    run_one(&cfg, &mut t, "d", Reason::Stage, 2200.0).await.unwrap();
    assert_eq!(model.messages.lock().unwrap().len(), 2);
    let o = root.read("d").unwrap();
    assert_ne!(o["summary"].as_str(), Some("Training the decider and checking each eval as it lands"));
    assert!(o["parts"].as_array().is_none_or(|p| p.iter().all(|x| x["unit"] != "sources read")), "a banned counter is never written");
    assert!(model.messages.lock().unwrap()[0].contains("\"previous_island\""), "the next call sees what it drew");
}

/// Bug note 2026-11-08T02-03-51 (00:49:10, 01:08:34): right after a restart the island agent's call was the first to
/// reach the main Claude account, spent since 6 Nov, and its update was lost on the weekly limit while Goals ran on
/// Claude code 2. Now the call that meets the limit goes once more on the route Goals uses (`background_fallback`),
/// at once, and the island is written; the next call starts on account 2 directly.
#[tokio::test]
async fn a_call_that_meets_a_spent_account_runs_once_more_on_the_other_account() {
    use crate::background_call::t3 as bt3;
    use crate::background_model::{self as bm, BackgroundModel, Task};
    const ACCT1: &str = "t3:claudeAgent";
    const HAIKU: &str = "claude-haiku-5-5";
    struct Quiet;
    #[async_trait::async_trait]
    impl bt3::Calls for Quiet {
        async fn call(&self, name: &str, _: Value, _: std::time::Duration) -> anyhow::Result<Value> { anyhow::bail!("{name}: not expected") }
    }
    bt3::set_calls(Arc::new(Quiet), std::env::temp_dir().join("heimdall-island-failover-test"), bt3::Limits::default());
    bm::publish(&BackgroundModel { provider: "openai".into(), id: "gpt-6-luna".into() }, &[]);
    bm::publish_tasks(&bm::with_task_model(&[], Task::Islands, Some(BackgroundModel { provider: ACCT1.into(), id: HAIKU.into() })));
    // The model as the shared call path behaves: account 1 fails on its weekly limit and is marked spent.
    struct Accounts { asked: Mutex<Vec<String>>, good: String }
    #[async_trait::async_trait]
    impl Model for Accounts {
        async fn ask(&self, e: &crate::background_call::Endpoint, _: String) -> Result<String> {
            self.asked.lock().unwrap().push(e.provider.to_owned());
            if e.provider == ACCT1 {
                crate::background_gate::quota_spent(e.provider, Some(agent::now_ms() + 36 * 3_600_000), agent::now_ms());
                anyhow::bail!("the T3 run on claudeAgent ended failed: You've hit your weekly limit · resets Nov 9 at 1pm (Europe/Warsaw)");
            }
            Ok(self.good.clone())
        }
    }
    let d = tempfile::tempdir().unwrap();
    let root = Root(d.path().to_path_buf());
    root.put("p", json!({"title": "Task", "state": "running", "stage": "Writing", "thread": {"id": "t-p"}}).as_object().unwrap()).unwrap();
    let model = Arc::new(Accounts { asked: Mutex::new(vec![]), good: answer(json!({})) });
    let cfg = Config {
        root: root.clone(),
        endpoint: Arc::new(|| bm::task_endpoint(Task::Islands)),
        enabled: Arc::new(|| true),
        model: model.clone(),
        surface: direct(),
    };
    let mut t = triggers();
    t.observe(snap("p", "Writing", "running"), 0.0);
    assert_eq!(run_one(&cfg, &mut t, "p", Reason::Stage, 100.0).await.unwrap(), Some(true), "the island is written");
    let other = "t3:claudeAgent_claude_code_2";
    let asked = model.asked.lock().unwrap().clone();
    assert_eq!(asked[..2], [ACCT1, other], "account 1 once, then account 2 at once");
    assert!(asked[2..].iter().all(|p| p == other), "the repair turn stays on account 2: {asked:?}");
    assert_eq!(bm::task_endpoint(Task::Islands).provider, other, "the next call starts on account 2");
    // A job's own failure (no backend marked) is not tried again.
    model.asked.lock().unwrap().clear();
    let e = bm::task_endpoint(Task::Islands);
    let r = crate::background_fallback::once_more(e, cfg.endpoint.clone(), |_| async { anyhow::bail!("bad answer") as Result<()> }).await;
    assert!(r.is_err());
}

#[test]
fn the_schema_is_the_prompts_output_contract() {
    let s = schema();
    // Islands audit, 17 Nov: the model writes words; state and stage are code's (accepted, not required).
    assert_eq!(s["required"], json!(["title", "icon", "summary"]));
    for k in ["parts", "helpers", "open", "progress", "sent"] { assert!(s["properties"].get(k).is_some(), "{k}") }
    let text = s.to_string();
    for banned in ["minLength", "maxLength", "minItems", "maxItems", "minimum", "maximum"] { assert!(!text.contains(banned), "{banned}") }
}

/// Night 8 Nov log sweep, finding 2: an answer with `"progress": null` (the prompt says progress only when the
/// signals give a count) was rejected whole by the shape check; null is accepted as absent, a string still is not.
#[test]
fn a_null_progress_passes_the_shape_check() {
    let answer = json!({"title": "Job search", "icon": "briefcase", "state": "running", "stage": "Searching", "summary": "Reading new listings", "progress": null});
    assert_eq!(crate::background_call::t3::check_shape(&answer, &schema()), Ok(()));
    let mut counted = answer.clone();
    counted["progress"] = json!(0.4);
    assert_eq!(crate::background_call::t3::check_shape(&counted, &schema()), Ok(()));
    counted["progress"] = json!("half");
    assert!(crate::background_call::t3::check_shape(&counted, &schema()).is_err());
}

/// The prompt's reference islands parse; the public copy carries nothing of Toby's. (The frozen copy of the 30 Oct
/// agent prompt ended 6 Nov 12:03, when Toby asked for structured design guidance in its place.)
#[test]
fn the_prompt_is_the_final_agent_prompt_and_its_reference_islands_parse() {
    let public = include_str!("../prompt/public/island-agent.md");
    for private in ["Toby", "Vault", "Arsenal", "Allegro", "iPad", "zł", "night pass", "B-29", "DDColor", "TrainingLab", concat!("toby", "noskillson")] {
        assert!(!public.contains(private), "public island agent prompt carries {private:?}");
    }
    for text in [SYSTEM, public] {
        let mut islands: Vec<Map<String, Value>> = text.split("```json").skip(1).filter_map(|b| parse(b.split("```").next().unwrap()).ok()).filter(|o| o.contains_key("summary")).collect();
        for line in text.lines() {
            if let Some(j) = line.trim().strip_prefix('`').and_then(|s| s.strip_suffix('`')) {
                if j.starts_with('{') {
                    if let Ok(o) = parse(j) {
                        if o.contains_key("summary") { islands.push(o) }
                    }
                }
            }
        }
        assert!(islands.len() >= 6, "{}", islands.len());
        for o in islands {
            for k in ["title", "icon", "summary"] { assert!(o.contains_key(k), "{k} in {o:?}") }
            assert!(!o.contains_key("state"), "the reference islands leave the state to code: {o:?}");
            assert!(o["summary"].as_str().unwrap().chars().count() <= SUMMARY_CHARS, "{o:?}");
        }
    }
}

#[test]
fn numbers_read_thousands_and_json_arrays_alike() {
    assert_eq!(numbers("[0.3269,0.3294] 3,100 tok/s, 83% and 1.5."), vec![0.3269, 0.3294, 3100.0, 83.0, 1.5]);
}

/// Review, 30 Oct: the now line's numbers must be in the signals too; the banned list is the prompt's counter phrases
/// and applies only to parts that are written (a "Commit the fix" row, or a question's text, is no counter).
#[test]
fn the_now_lines_numbers_are_checked_and_only_written_counters_are_banned() {
    let mut s = snap("d", "Training", "running");
    s.signals.train = Some(training(30, 1));
    let sig = signals(&s, &Map::new(), None);
    let c = check(&answer(json!({"summary": "Training; step 900 is the new best"})), &sig, &s);
    assert!(c.summary.is_none() && c.failures.iter().any(|f| f.contains("900")), "{:?}", c.failures);
    assert!(check(&answer(json!({"summary": "Training; step 400 is the new best"})), &sig, &s).failures.is_empty());
    let c = check(&answer(json!({"parts": [{"type": "list", "items": [{"title": "Commit the fix", "value": "next"}]},
        {"type": "text", "value": "3 files changed, 2 commits"}]})), &sig, &s);
    assert!(c.failures.is_empty(), "{:?}", c.failures);
    assert_eq!(c.parts.len(), 1);
    assert!(!check(&answer(json!({"parts": [{"type": "stat", "value": "2", "unit": "commits"}]})), &sig, &s).failures.is_empty());
}

/// Review, 30 Oct: after a restart every island was called once on first sight. A settled one is not; a running one
/// only when it does not already show this moment's line.
#[test]
fn first_sight_after_a_restart_calls_only_running_islands_that_need_it() {
    let mut t = triggers();
    t.observe(snap("done", "Testing", "done"), 0.0);
    t.observe(snap("failed", "Testing", "failed"), 0.0);
    let mut drawn = snap("drawn", "Testing", "running");
    drawn.drawn = true;
    t.observe(drawn, 0.0);
    t.observe(snap("fresh", "Testing", "running"), 0.0);
    assert_eq!(t.next(1000.0), Some(("fresh".into(), Reason::Stage)));
    t.begin("fresh", 1000.0);
    assert_eq!(t.next(5000.0), None, "the settled and the already-drawn islands are not called");
}

/// Review, 30 Oct: the stage word is code's and given to the agent as the island shows it; the checks accept every
/// code stage word (the final prompt is not rewritten).
#[test]
fn every_code_stage_word_is_given_and_accepted() {
    for stage in ["Downloading", "Labelling", "Drafting", "Background", "Needs approval", "Sub-agents", "Asks Heimdall"] {
        let mut s = snap("d", "Reading", if stage == "Needs approval" || stage == "Asks Heimdall" { "waiting" } else { "running" });
        s.signals.train = None;
        let island = json!({"title": "Task", "stage": stage}).as_object().unwrap().clone();
        let sig = signals(&s, &island, None);
        assert_eq!(sig["stage"], stage, "the island's stage word goes to the agent as it is");
        let c = check(&json!({"title": "Task", "icon": "gearshape.2", "state": "running", "stage": stage, "summary": "Getting the weights ready"}).to_string(), &sig, &s);
        assert!(c.failures.is_empty(), "{stage}: {:?}", c.failures);
    }
}

/// Toby, 30 Oct 07:48: a job island's open target goes to the island viewer on click; the agent may name it with
/// `~/` (expanded) and any kind the viewer shows.
#[test]
fn an_open_target_under_home_is_accepted() {
    let home = std::env::var("HOME").unwrap();
    let d = std::path::PathBuf::from(&home).join(format!(".island-agent-open-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("report.pdf"), b"%PDF-1.4").unwrap();
    let s = snap("d", "Writing", "running");
    let sig = signals(&s, &Map::new(), None);
    let rel = format!("~/{}/report.pdf", d.file_name().unwrap().to_string_lossy());
    let c = check(&answer(json!({"open": rel})), &sig, &s);
    assert_eq!(c.open.as_deref(), Some(rel.as_str()), "{:?}", c.failures);
    let _ = std::fs::remove_dir_all(&d);
}

/// Review, 30 Oct: a prompt in a job thread must not make one click launch anything. The agent's open target is a page
/// the work served, or an absolute or `~/` path to a folder or a file the viewer shows, never an app, an installer, a
/// script, an executable, an unknown type or a relative path.
#[test]
fn open_targets_that_could_launch_something_are_refused() {
    use std::os::unix::fs::PermissionsExt;
    let d = tempfile::tempdir().unwrap();
    let at = |n: &str| d.path().join(n).to_string_lossy().into_owned();
    std::fs::write(at("report.html"), "<h1>r</h1>").unwrap();
    std::fs::create_dir_all(at("Tool.app")).unwrap();
    std::fs::create_dir_all(at("results")).unwrap();
    for n in ["setup.pkg", "run.command", "do.sh", "noext", "go.scpt", "page.webloc"] { std::fs::write(at(n), "x").unwrap() }
    std::fs::write(at("tool.png"), "x").unwrap();
    std::fs::set_permissions(at("tool.png"), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(safe_open_path(&at("report.html")) && safe_open_path(&at("results")));
    for bad in ["Tool.app", "setup.pkg", "run.command", "do.sh", "noext", "go.scpt", "page.webloc", "tool.png"] {
        assert!(!safe_open_path(&at(bad)), "{bad}");
    }
    assert!(!safe_open_path("report.html"), "relative");
    let s = snap("d", "Writing", "running");
    let sig = signals(&s, &Map::new(), None);
    let c = check(&answer(json!({"open": at("Tool.app")})), &sig, &s);
    assert!(c.open.is_none() && !c.failures.is_empty());
    assert!(check(&answer(json!({"open": "x-apple.systempreferences:com.apple.preference.security"})), &sig, &s).open.is_none());
}

/// Bug note 2026-11-01T05-50-57: a job island says in one line what the agent was sent to do, set once, apart from the
/// changing now line. An island without it is asked for it (from the task and brief) and gets it once; one that has it
/// is never asked and never rewritten; the line is held to one plain errand.
#[test]
fn an_island_without_its_errand_gets_one_sent_line_once_and_keeps_it() {
    let d = tempfile::tempdir().unwrap();
    let root = Root(d.path().to_path_buf());
    root.put("d", json!({"title": "Decider V5", "state": "running", "thread": {"id": "t", "title": "Decider V5"}}).as_object().unwrap()).unwrap();
    let mut s = snap("d", "Training", "running");
    s.signals.brief = Some("Train Decider V5 on the new data and report its test score".into());
    let v = signals(&s, &root.read("d").unwrap(), None);
    assert_eq!(v["sent"], "");
    assert!(message(&v).ends_with(SENT_ASK), "asked while there is none");
    for (bad, why) in [("Training the decider on the new data", "status"), ("Train", "one word"), ("Train it from /Users/x/data", "path"),
                       (&"Train the decider on the new data ".repeat(5)[..], "characters"), ("Train Decider V5 on 900 new rows", "not in the signals")] {
        let c = check(&answer(json!({"sent": bad, "summary": "Training the decider"})), &v, &s);
        assert!(c.sent.is_none() && c.failures.iter().any(|f| f.contains(why)), "{bad}: {:?}", c.failures);
    }
    let c = check(&answer(json!({"sent": "Train Decider V5 on the new data", "summary": "Training the decider"})), &v, &s);
    assert!(c.failures.is_empty(), "{:?}", c.failures);
    assert_eq!(c.sent.as_deref(), Some("Train Decider V5 on the new data"));
    assert!(apply(&root, "d", "run-1", "Training", "", None, &c).unwrap());
    let o = root.read("d").unwrap();
    assert_eq!((o["sent"].as_str(), o["summary"].as_str()), (Some("Train Decider V5 on the new data"), Some("Training the decider")), "apart from the now line");
    // Once it has one: not asked, an answer's other line is ignored, and nothing rewrites it.
    let v = signals(&s, &o, None);
    assert_eq!(v["sent"], "Train Decider V5 on the new data");
    assert!(!message(&v).contains("`sent`"));
    let c = check(&answer(json!({"sent": "Report the test score", "summary": "Training the decider"})), &v, &s);
    assert!(c.sent.is_none() && c.failures.is_empty());
    apply(&root, "d", "run-1", "Testing", "", None, &Checked { sent: Some("Report the test score".into()), ..c }).unwrap();
    assert_eq!(root.read("d").unwrap()["sent"], "Train Decider V5 on the new data", "written once");
}

/// The HTML body (3 Nov): a climb's status file reaches the signals, its numbers carry the HTML, and the app's own
/// gate refuses what it would not draw.
#[test]
fn a_status_file_reaches_the_signals_and_wakes_the_island() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("island-status.json");
    std::fs::write(&path, json!({"kind": "climb", "progress": {"done": 11, "total": 16, "unit": "rounds"}, "target": {"value": 8.5},
        "series": [{"name": "Opus", "points": [5.79, 6.38]}], "values": [{"label": "mean, round 11", "value": 6.09}]}).to_string()).unwrap();
    let text = format!("$ mv /tmp/s.json {}", path.display());
    assert_eq!(stages::status_in(&text).as_deref(), Some(path.to_str().unwrap()));
    assert_eq!(stages::status_in("cat notes/island-status.json"), None, "only an absolute path");
    let mut s = snap("c", "Reviewing", "running");
    s.signals.status = Some(path.to_string_lossy().into_owned());
    let sig = signals(&s, &Map::new(), None);
    assert_eq!(sig["status"]["values"][0]["value"], 6.09);
    let mut t = triggers();
    t.observe(s.clone(), 0.0);
    t.begin("c", 100.0).unwrap();
    std::fs::write(&path, json!({"kind": "climb", "values": [{"label": "mean, round 12", "value": 6.4}]}).to_string()).unwrap();
    t.observe(s.clone(), 300.0);
    assert_eq!(t.next(300.0 + COALESCE), Some(("c".into(), Reason::Status)), "a rewritten status file is news");
    std::fs::write(&path, "x".repeat(STATUS_BYTES as usize + 1)).unwrap();
    assert!(signals(&s, &Map::new(), None).get("status").is_none(), "an oversized status file is left out");
}

#[test]
fn html_is_checked_by_the_apps_gate_and_its_numbers_by_the_signals() {
    let mut s = snap("c", "Reviewing", "running");
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("island-status.json");
    std::fs::write(&path, json!({"progress": {"done": 5.2, "total": 17.96, "unit": "GB"}, "series": [{"name": "Opus", "points": [5.79, 6.38]}],
        "target": {"value": 8.5}, "values": [{"label": "mean, round 11", "value": 6.09}, {"label": "rate", "value": 4.8, "unit": "MB/s"}]}).to_string()).unwrap();
    s.signals.status = Some(path.to_string_lossy().into_owned());
    let sig = signals(&s, &Map::new(), None);
    let ok = r#"<div class="row"><span class="big">6.09</span><span class="unit">mean, round 11</span></div><x-line series="5.79 6.38" target="8.5" ends="1"></x-line><x-ring done="5.2" total="17.96" label="29%"></x-ring>"#;
    let c = check(&answer(json!({"summary": "Judging the next README round", "html": ok, "parts": [{"type": "stat", "value": "6.09", "unit": "mean"}]})), &sig, &s);
    assert!(c.failures.is_empty(), "{:?}", c.failures);
    assert_eq!(c.html.as_deref(), Some(ok));
    for (bad, why) in [
        (r#"<span class="big">743.2</span>"#, "not in the signals"),
        (r#"<x-line series="5.79 777.7"></x-line>"#, "not in the signals"),
        (r#"<p>6.09</p><script>alert(1)</script>"#, "do not draw"),
        (r#"<img src="https://example.com/a.png">"#, "do not draw"),
        (&"<br>".repeat(700), "refused"),
        ("<x-ring\n value=\"0.93\" label=\"93%\"></x-ring>", "not in the signals"),
        (r#"<div class="bar"><i style="width:62%"></i></div>"#, "not in the signals"),
        (r#"<span>6.09</span> <span>117 jobs left</span>"#, "bookkeeping"),
        (r#"<img src="/etc/hosts.png">"#, "do not draw"),
    ] {
        let c = check(&answer(json!({"summary": "Judging the next README round", "html": bad})), &sig, &s);
        assert!(c.html.is_none() && c.failures.iter().any(|f| f.contains(why)), "{bad}: {:?}", c.failures);
    }
}

#[test]
fn html_is_written_first_with_the_parts_as_its_fallback() {
    let d = tempfile::tempdir().unwrap();
    let root = Root(d.path().to_path_buf());
    root.put("c", json!({"title": "Climb", "state": "running", "parts": [{"type": "band", "code": true, "segments": []}]}).as_object().unwrap()).unwrap();
    let c = Checked { html: Some("<p>6.09</p>".into()), parts: vec![json!({"type": "stat", "value": "6.09", OWN_PART: true})], ..Default::default() };
    assert!(apply(&root, "c", "run-1", "Reviewing", "", None, &c).unwrap());
    let o = root.read("c").unwrap();
    assert_eq!(o["parts"][0]["type"], "html");
    assert_eq!(o["parts"][0]["fallback"][0]["value"], "6.09");
    assert_eq!(o["parts"][1]["type"], "band");
    // The next answer without HTML replaces it (it is this job's own part).
    let plain = Checked { parts: vec![json!({"type": "stat", "value": "7", OWN_PART: true})], ..Default::default() };
    apply(&root, "c", "run-1", "Reviewing", "", None, &plain).unwrap();
    let types: Vec<String> = root.read("c").unwrap()["parts"].as_array().unwrap().iter().map(|p| p["type"].as_str().unwrap().to_owned()).collect();
    assert_eq!(types, ["stat", "band"]);
}

#[test]
fn the_design_guide_follows_the_prompt_and_its_examples_pass_the_gate() {
    assert!(SYSTEM.starts_with(include_str!("../prompt/island-agent.md")));
    for text in [include_str!("../prompt/island-agent.md"), include_str!("../prompt/public/island-agent.md")] {
        let mut checked = 0usize;
        for line in text.lines() {
            let trimmed = line.trim();
            if let Some(json_str) = trimmed.strip_prefix('`').and_then(|s| s.strip_suffix('`')) {
                if json_str.starts_with('{') {
                    let obj = parse(json_str).expect("prompt example must be valid JSON");
                    if let Some(html) = obj.get("html").and_then(Value::as_str) {
                        let c = island_html::sanitize(html, &|_| true).unwrap();
                        assert!(c.stripped.is_empty(), "stripped: {:?}", c.stripped);
                        checked += 1;
                    }
                }
            }
        }
        assert!(checked >= 5, "expected at least 5 HTML examples, got {checked}");
    }
    let public_all = concat!(include_str!("../prompt/public/island-agent.md"), "\n", include_str!("../prompt/public/island-agent-html.md"));
    for private in ["Toby", "Vault", "Arsenal", concat!("toby", "noskillson"), "Sikarugir", "JobRadar"] {
        assert!(!public_all.contains(private), "{private}");
    }
    for text in [SYSTEM, public_all] {
        for rule in ["Match Form to Signal Shape", "One Fact, One Home", "Semantic Color Discipline"] {
            assert!(text.contains(rule), "{rule}");
        }
        assert!(!text.contains("x-steps"), "no pill rows to copy");
    }
}

#[test]
fn local_endpoint_uses_faster_refresh_cadence_and_run_end_is_immediate() {
    let mut t = triggers();
    t.set_local(true);
    t.observe(snap("l", "Testing", "running"), 10.0);
    assert_eq!(t.next(10.0 + LOCAL_COALESCE - 1.0), None);
    assert_eq!(t.next(10.0 + LOCAL_COALESCE), Some(("l".into(), Reason::Stage)));
    t.begin("l", 10.0 + LOCAL_COALESCE).unwrap();
    t.observe(snap("l", "Reviewing", "running"), 20.0);
    assert_eq!(t.next(10.0 + LOCAL_COALESCE + LOCAL_MIN_GAP - 1.0), None);
    assert_eq!(t.next(10.0 + LOCAL_COALESCE + LOCAL_MIN_GAP), Some(("l".into(), Reason::Stage)));
    t.begin("l", 10.0 + LOCAL_COALESCE + LOCAL_MIN_GAP).unwrap();
    // Run end fires immediately (0s coalesce) once min_gap has elapsed.
    t.observe(snap("l", "Done", "done"), 200.0);
    assert_eq!(t.next(200.0), Some(("l".into(), Reason::End)));
}

/// Night review H3, 6 Nov: the sleep pass's island needed a repair turn on 5 of 7 wakes after the install ("stat \"3\"
/// is not in the signals; the html's 3 is not in the signals", 20:41:26). The 3 was the task's own words, "Heimdall's
/// three fixes" (its 20:15 line), which the check did not read as a number. Spelled-out counts in the signals are
/// grounded; a count nobody said still fails.
#[test]
fn a_count_the_signals_spell_out_is_grounded() {
    let mut s = snap("task-sleep-pass-6", "Sub-agents", "running");
    s.signals.recent = vec![
        (300.0, "The fix round is running: Vella's text and test fixes on its release branch, and Heimdall's three fixes followed by its full check.".into()),
        (420.0, "The Vella fixes are done in two local commits.".into()),
    ];
    let sig = signals(&s, &Map::new(), None);
    let three = json!({"summary": "Fix round running", "html": r#"<div class="row"><span class="big">3</span><span class="unit">Heimdall fixes</span></div>"#,
        "parts": [{"type": "stat", "value": "3", "unit": "Heimdall fixes"}]});
    let c = check(&answer(three), &sig, &s);
    assert!(c.failures.is_empty(), "{:?}", c.failures);
    assert!(c.html.is_some() && c.parts.len() == 1);
    let c = check(&answer(json!({"summary": "Fix round running", "html": r#"<span class="big">17</span><span class="unit">fixes</span>"#})), &sig, &s);
    assert!(c.failures.iter().any(|f| f == "the html's 17 is not in the signals"), "{:?}", c.failures);
    assert_eq!(word_numbers("Three fixes, two commits; someone, often, twenty-one"), vec![1.0, 2.0, 3.0, 20.0]);
}

/// Islands audit, 17 Nov, the live case (island task-socialhub-renders, thread
/// mcp:2908c865-3462-4abc-810b-3ae52e381e42): "Haiku: space-series ideas with primary sources" was interrupted at
/// 11:22:43Z and "Haiku: map of space missions and moments" started 8 s later. The writer was told "failed" and drew
/// "Space-idea agent failed; two Opus builds run" with a red ✗ row. Now it is told "replaced", and a cross is refused.
#[test]
fn the_space_series_helper_reaches_the_writer_as_replaced_and_a_cross_for_it_is_refused() {
    let mut s = snap("task-socialhub-renders", "Sub-agents", "running");
    let it = |title: &str, status: &str, started: &str, updated: &str| json!({"type": "subagent", "itemId": title, "title": title, "status": status, "startedAt": started, "updatedAt": updated});
    s.raw.native = vec![
        it("Opus: finish the Mars helicopter Short", "running", "2026-11-17T11:20:10Z", "2026-11-17T11:23:00Z"),
        it("Opus: Eiffel Tower with real materials", "running", "2026-11-17T11:20:40Z", "2026-11-17T11:23:05Z"),
        it("Haiku: space-series ideas with primary sources", "interrupted", "2026-11-17T11:22:32Z", "2026-11-17T11:22:43Z"),
        it("Haiku: map of space missions and moments", "running", "2026-11-17T11:22:51Z", "2026-11-17T11:23:08Z"),
    ];
    s.raw.children = vec![json!({"title": "Haiku: space-series ideas with primary sources", "status": "interrupted", "settled": true,
        "createdAt": "2026-11-17T11:22:32Z", "updatedAt": "2026-11-17T11:22:43Z"})];
    let sig = signals(&s, &Map::new(), None);
    // own1810: none of the four reaches the parent's signals.
    assert!(sig.get("subagents").is_none() && sig.get("helper_counts").is_none() && !sig.to_string().contains("space-series"), "{sig}");
    // The 12:23 island's body, with its ✗ row: refused (the repair turn), so it is never written.
    let html = r#"<div class="rows"><div class="r now"><span class="dot"></span>Eiffel with real materials</div><div class="r"><span class="bad">✗</span>Space-series ideas</div></div>"#;
    let c = check(&answer(json!({"summary": "Mapping space missions", "html": html})), &sig, &s);
    assert!(c.failures.iter().any(|f| f.contains("where nothing failed")), "{:?}", c.failures);
    assert!(c.html.is_none());
    // The same rows with the code's word: accepted.
    let ok = r#"<div class="rows"><div class="r now"><span class="dot"></span>Eiffel with real materials</div><div class="r wait"><span class="hollow"></span>Space-series ideas<span class="v">replaced</span></div></div>"#;
    let c = check(&answer(json!({"summary": "Mapping space missions", "html": ok})), &sig, &s);
    assert!(c.failures.is_empty(), "{:?}", c.failures);
    // own1810: a helper that really failed is still not the parent's failure: no cross on the parent.
    s.raw.native[2]["status"] = json!("failed");
    let sig = signals(&s, &Map::new(), None);
    assert!(check(&answer(json!({"summary": "Mapping space missions", "html": html})), &sig, &s).failures.iter().any(|f| f.contains("where nothing failed")));
    // The parent's own failure may carry it.
    let mut f = s.clone();
    f.state = "failed".into();
    let fsig = signals(&f, &Map::new(), None);
    assert!(check(&answer(json!({"summary": "Mapping space missions", "html": html})), &fsig, &f).failures.is_empty());
}

/// Islands audit, 17 Nov: the job's own state is code's, from the thread: T3's run, the helpers at work, background
/// commands; unknown when nothing says (its turn ended and no helper or command is known to run).
#[test]
fn the_jobs_state_comes_from_the_run_its_helpers_and_its_background_commands() {
    let job = |run: &str, state: &str, children: Vec<Value>, background: usize| {
        let mut s = snap("j", "Testing", state);
        s.raw.read = json!({"thread": {"status": run}});
        s.raw.children = children;
        s.signals.background_open = background;
        job_of(&s, &helpers_of(&s))
    };
    assert_eq!(job("running", "running", vec![], 0), json!({"state": "working", "run": "running"}));
    assert_eq!(job("completed", "running", vec![json!({"title": "Judge", "status": "running"})], 0), json!({"state": "working", "run": "completed"}), "own1810: working, never how many helpers");
    assert_eq!(job("completed", "running", vec![], 2), json!({"state": "working", "run": "completed", "background_commands": 2}));
    assert_eq!(job("completed", "running", vec![json!({"title": "Delegated", "status": "idle", "settled": false})], 0), json!({"state": "unknown", "run": "completed"}));
    assert_eq!(job("completed", "done", vec![], 0)["state"], "finished");
    assert_eq!(job("interrupted", "failed", vec![], 0)["state"], "stopped");
    assert_eq!(job("failed", "failed", vec![], 0)["state"], "failed");
    assert_eq!(job("running", "waiting", vec![], 0)["state"], "waiting");
}

/// Islands audit, 17 Nov: the last island is what was shown, not what is true now. The writer gets its age, and `old`
/// once its line is ten minutes old.
#[test]
fn the_previous_island_carries_its_age_and_an_old_line_is_marked() {
    let s = snap("p", "Testing", "running");
    let prev = json!({"title": "Build", "summary": "Building the Ingenuity and Eiffel renders"});
    let mut v = signals(&s, &Map::new(), Some(&prev));
    age_previous(&mut v, 4.0 * 60.0);
    assert_eq!((v["previous_island"]["age_min"].clone(), v["previous_island"].get("old").cloned()), (json!(4.0), None));
    age_previous(&mut v, 11.0 * 60.0);
    assert_eq!((v["previous_island"]["age_min"].clone(), v["previous_island"]["old"].clone()), (json!(11.0), json!(true)));
    let mut none = signals(&s, &Map::new(), None);
    age_previous(&mut none, 600.0);
    assert!(none.get("previous_island").is_none());
    // The loop records when the drawn island was drawn.
    let mut t = triggers();
    t.observe(snap("p", "Testing", "running"), 0.0);
    t.begin("p", 100.0).unwrap();
    t.drew("p", prev.clone());
    assert_eq!(t.previous_at("p"), Some(100.0));
}

/// Bug note 2026-11-22T23-51-34, back on 24 Nov 01:54: the "Heimdall T3" island said "Waiting for T3 to quit to swap in"
/// with its rows "Swap in · waiter armed" while no waiter ran. The crewmate thread's first brief (the 22 Nov install
/// errand, its waiter and "when Heimdall T3 quits") stays the `goal` for every later run, and `sent` and the title name it
/// too; the model drew progress toward it. The sequence: the install wait is live, the install is done, later runs are
/// tests and other work: the wait may show only while the newest lines say it.
#[test]
fn a_quit_wait_shows_only_while_the_newest_lines_say_it() {
    let brief = "Task: install the staged Heimdall T3 build NOW. Staged: commit 72b6b91f, all tests passed, signature checked. \
                 A waiter (pid 5410) swaps it in when Heimdall T3 quits; then write the handshake file.";
    let island = json!({"title": "Heimdall T3", "sent": "install staged Heimdall T3 now", "state": "running", "stage": "Testing"});
    let previous = json!({"title": "Heimdall T3", "summary": "Waiting for T3 to quit to swap in",
        "html": "<div class=\"rows\"><div class=\"r now\">Swap in<span class=\"v\">waiter armed</span></div><div class=\"r wait\">Installed</div></div>"});
    let wait_answer = answer(json!({"title": "Heimdall T3", "icon": "arrow.down.circle", "stage": "Testing", "summary": "Waiting for T3 to quit to swap in",
        "html": "<div class=\"rows\"><div class=\"r now\"><span class=\"dot\"></span>Swap in<span class=\"v\">waiter armed</span></div></div>"}));
    let moment = |recent: Vec<(f64, &str)>| {
        let mut s = snap("task-heimdall-t3-build", "Testing", "running");
        s.signals.brief = Some(brief.into());
        s.signals.recent = recent.into_iter().map(|(t, l)| (t, l.to_owned())).collect();
        let sig = signals(&s, island.as_object().unwrap(), Some(&previous));
        (s, sig)
    };
    // 1. The wait is live: the agent just armed the waiter.
    let (s, sig) = moment(vec![(500.0, "said: The build is staged and the quit waiter is armed; it swaps in when Heimdall T3 quits.")]);
    let c = check(&wait_answer, &sig, &s);
    assert!(c.failures.is_empty(), "{:?}", c.failures);
    assert_eq!(c.summary.as_deref(), Some("Waiting for T3 to quit to swap in"));
    assert!(c.html.is_some());
    // 2. The install is done, and 3. later runs are tests and other work: the goal, `sent`, the title and the previous
    // island still name the wait, the newest lines do not.
    for recent in [
        vec![(500.0, "said: The waiter swapped the build in when Heimdall T3 quit."), (540.0, "said: Installed and checked: d8082ff3 answers, hears and speaks."),
             (560.0, "said: Merging the settings fix with pinch zoom."), (570.0, "test: cargo nextest run -p heimdall --features t3native"),
             (580.0, "said: Loki's worker is still on its comparison test run."), (590.0, "said: Loki is under a last re-review.")],
        vec![(590.0, "said: Command \"Full in-process run without Loki tests\" finished.")],
        vec![],
    ] {
        let (s, sig) = moment(recent);
        assert!(sig["goal"].as_str().unwrap().contains("quits"), "the goal still names the wait");
        let c = check(&wait_answer, &sig, &s);
        assert_eq!(c.summary, None, "no stale wait line");
        assert_eq!(c.html, None, "no stale waiter rows");
        assert!(c.failures.iter().any(|f| f.contains("waits for an app to quit")), "{:?}", c.failures);
        // What the newest lines show stands.
        let c = check(&answer(json!({"title": "Heimdall T3", "icon": "arrow.down.circle", "stage": "Testing", "summary": "Re-reviewing the Loki fixes"})), &sig, &s);
        assert!(c.failures.is_empty(), "{:?}", c.failures);
        assert_eq!(c.summary.as_deref(), Some("Re-reviewing the Loki fixes"));
    }
}

/// Bug note 2026-12-07T21-28-57: the Neon task's island stayed in the Preparing stages (Reading, Editing, Building)
/// and showed no picture, so its writer was never called (no first call, so no heartbeat after it): "Reading" alone for
/// 80 minutes. A working job is drawn once it has something to show; then its heartbeat and its plan's steps follow.
#[test]
fn a_working_job_that_never_leaves_preparing_is_drawn_once_it_has_work_to_show() {
    let mut t = triggers();
    let mut s = snap("n", "Reading", "running");
    s.raw.read = json!({"thread": {"status": "running"}});
    t.observe(s.clone(), 0.0);
    assert_eq!(t.next(1000.0), None, "nothing to show yet");
    s.signals.thought = Some("Compilation yielded a clean 123 KB binary".into());
    s.signals.actions = vec![(90.0, "Compiled pocket_kernels.metal".into())];
    t.observe(s.clone(), 100.0);
    assert_eq!(t.next(100.0 + COALESCE), Some(("n".into(), Reason::Work)));
    t.begin("n", 100.0 + COALESCE).unwrap();
    let beat = 100.0 + COALESCE + HEARTBEAT + 1.0;
    t.observe(s.clone(), beat);
    assert_eq!(t.next(beat + COALESCE), Some(("n".into(), Reason::Heartbeat)), "then the heartbeat while it works");
    t.begin("n", beat + COALESCE).unwrap();
    s.signals.plan = vec![("Optimize FlowLM".into(), "done".into()), ("Optimize Mimi".into(), "now".into())];
    t.observe(s.clone(), beat + 200.0);
    assert_eq!(t.next(beat + 200.0 + COALESCE), Some(("n".into(), Reason::Plan)), "a new plan step is news");
    // A job at rest with something to show is not called on first sight (its turn is over).
    let mut r = triggers();
    let mut rest = s.clone();
    rest.raw.read = json!({"thread": {"status": "completed"}});
    r.observe(rest, 0.0);
    assert_eq!(r.next(1000.0), None);
}

/// Bug note 2026-12-07T21-30-06: the writer reads what the job did lately, its plan, its reasoning and its counts.
#[test]
fn the_writer_reads_the_actions_the_plan_the_reasoning_and_the_counts() {
    let mut s = snap("n", "Building", "running");
    s.signals.thought = Some("Initial custom engine execution yields a correlation of 0.999992".into());
    s.signals.actions = vec![(60.0, "Edited pocket_engine.mm".into()), (120.0, "Compiled pocket_kernels.metal".into())];
    s.signals.plan = vec![("Optimize FlowLM".into(), "done".into()), ("Optimize Mimi".into(), "now".into()), ("Benchmark".into(), "todo".into())];
    s.signals.tools = 42;
    s.signals.files = 6;
    let v = signals(&s, &Map::new(), None);
    assert_eq!(v["thinking"], "Initial custom engine execution yields a correlation of 0.999992");
    assert_eq!(v["actions"].as_array().unwrap().len(), 2);
    assert!(v["actions"][1].as_str().unwrap().ends_with("Compiled pocket_kernels.metal"));
    assert_eq!(v["plan"]["now"], "Optimize Mimi");
    assert_eq!((v["plan"]["step"].clone(), v["plan"]["done"].clone(), v["plan"]["total"].clone()), (json!(2), json!(1), json!(3)));
    assert_eq!((v["counters"]["tool_calls"].clone(), v["counters"]["files_touched"].clone()), (json!(42), json!(6)));
    // Nothing empty: a job with none of it carries none of the keys.
    let bare = signals(&snap("b", "Building", "running"), &Map::new(), None);
    assert!(bare.get("thinking").is_none() && bare.get("plan").is_none() && bare["counters"].get("tool_calls").is_none());
    assert!(bare.get("actions").is_none());
}

// ---- own1810 (Toby, 14 Dec 18:10): only the workers the relay manages directly reach Toby ----
// The thread's place comes from a synthetic surface (T3's record of ancestry, injected): no title or text is read for it.

/// A synthetic record of ancestry the test changes as it goes.
fn places(init: &[(&str, Option<bool>)]) -> (Surface, Arc<Mutex<HashMap<String, Option<bool>>>>) {
    let m: Arc<Mutex<HashMap<String, Option<bool>>>> = Arc::new(Mutex::new(init.iter().map(|(t, v)| (t.to_string(), *v)).collect()));
    let r = m.clone();
    (Arc::new(move |t: &str| r.lock().unwrap().get(t).copied().flatten()), m)
}

#[test]
fn a_nested_thread_is_never_due_and_a_queued_wake_goes_once_it_proves_nested() {
    // snap("x", ..) follows thread "t-x".
    let (surface, place) = places(&[("t-direct", Some(true)), ("t-nested", Some(false))]);
    let mut t = Triggers::new(surface);
    t.observe(snap("direct", "Testing", "running"), 0.0);
    t.observe(snap("nested", "Testing", "running"), 0.0);
    t.observe(snap("unknown", "Testing", "running"), 0.0);
    assert_eq!(t.next(1000.0), Some(("direct".into(), Reason::Stage)));
    t.begin("direct", 1000.0).unwrap();
    assert_eq!(t.next(5000.0), None, "nested and never-verified unknown threads are never due");
    assert!(t.begin("nested", 5000.0).is_none() && t.begin("unknown", 5000.0).is_none(), "nothing kept for them");
    // A wake queued for a direct thread, then T3 says the thread is nested: the queued wake goes with it.
    place.lock().unwrap().insert("t-q".into(), Some(true));
    t.observe(snap("q", "Testing", "running"), 6000.0);
    assert!(t.wake_at().is_some());
    place.lock().unwrap().insert("t-q".into(), Some(false));
    assert!(!t.admits("q", "t-q"));
    assert_eq!(t.next(9000.0), None);
    assert!(t.begin("q", 9000.0).is_none());
    // Verified direct once, a later unknown keeps it followed (a slow lookup never freezes a parent).
    place.lock().unwrap().insert("t-direct".into(), None);
    let mut d = snap("direct", "Reviewing", "running");
    d.signals.say = Some("Checking the fix.".into());
    t.observe(d, 9000.0);
    assert_eq!(t.next(9000.0 + COALESCE), Some(("direct".into(), Reason::Stage)));
    t.begin("direct", 9000.0 + COALESCE).unwrap();
    // Unknown before it was ever verified, then verified: first sight then.
    place.lock().unwrap().insert("t-unknown".into(), Some(true));
    t.observe(snap("unknown", "Testing", "running"), 9500.0);
    assert_eq!(t.next(9500.0 + COALESCE), Some(("unknown".into(), Reason::Stage)));
}

#[test]
fn a_helper_moving_wakes_no_parent_and_keeps_no_heartbeat_going() {
    let mut t = triggers();
    let mut p = snap("p", "Sub-agents", "running");
    p.raw.read = json!({"thread": {"status": "completed", "itemCount": 10}});
    p.raw.children = vec![json!({"threadId": "c1", "title": "Port parser", "status": "running", "itemCount": 1, "updatedAt": "2026-12-14T18:00:00Z"})];
    t.observe(p.clone(), 0.0);
    let mut now = 100.0;
    t.begin("p", now).unwrap();
    // The parent works while its helper works (its real status): heartbeats, until its own thread stays quiet.
    for _ in 1..=QUIET_BEATS {
        now += HEARTBEAT + 1.0;
        t.observe(p.clone(), now);
        assert_eq!(t.next(now + COALESCE), Some(("p".into(), Reason::Heartbeat)));
        now += COALESCE;
        t.begin("p", now).unwrap();
    }
    // Only the child moves: no news of the parent's, no more heartbeats.
    for n in 2..5 {
        now += HEARTBEAT + 1.0;
        p.raw.children[0]["itemCount"] = json!(n);
        p.raw.children[0]["updatedAt"] = json!(format!("2026-12-14T18:0{n}:00Z"));
        t.observe(p.clone(), now);
        assert_eq!(t.next(now + COALESCE), None, "a child's move is no wake of the parent's");
    }
    // A child finishing is none either.
    p.raw.children[0]["status"] = json!("completed");
    p.raw.children[0]["settled"] = json!(true);
    now += 10.0;
    t.observe(p.clone(), now);
    assert_eq!(t.next(now + COALESCE + MIN_GAP), None);
}

#[test]
fn the_parents_signals_keep_its_task_status_and_metrics_and_name_no_helper() {
    let mut s = snap("parent", "Training", "running");
    s.raw.read = json!({"thread": {"title": "Train Decider V5", "status": "running"}});
    s.signals.train = Some(training(20, 1));
    s.signals.brief = Some("Train Decider V5 on the new data".into());
    s.signals.actions = vec![(60.0, "Started 3 helpers".into()), (90.0, "Started a review".into()), (100.0, "Started a helper".into()),
        (110.0, "Started 2 reviews".into()), (120.0, "Compiled pocket_kernels.metal".into())];
    s.raw.children = vec![json!({"threadId": "c1", "title": "Fresh review of the trainer", "status": "running", "model": "claude-opus-5-5"})];
    s.raw.native = vec![json!({"type": "subagent", "itemId": "i1", "title": "Curate eval set", "status": "completed", "updatedAt": "2026-12-14T18:00:00Z"})];
    let v = signals(&s, &Map::new(), None);
    let msg = message(&v);
    for leak in ["Fresh review", "Curate eval", "claude-opus-5-5", "Started 3 helpers", "Started a review", "Started a helper", "Started 2 reviews",
        "subagents", "helper_counts", "helpers_at_work"] {
        assert!(!msg.contains(leak), "{leak} reaches the writer: {msg}");
    }
    assert_eq!(v["task"], "Train Decider V5", "the top-level task");
    assert_eq!(v["job"], json!({"state": "working", "run": "running"}), "the parent's real status");
    assert_eq!(v["metrics"]["step"], json!(400));
    assert_eq!(v["stage"], "Training");
    assert_eq!(v["actions"].as_array().unwrap().len(), 1, "its own work stays: {}", v["actions"]);
    // Only the work log's own helper wording is left out, nothing that merely starts alike.
    for (line, helper) in [("Started a helper", true), ("Started 12 reviews", true), ("Started the build", false), ("Started 3 ports", false), ("Started  helpers", false)] {
        assert_eq!(helper_action(line), helper, "{line}");
    }
}

#[test]
fn an_island_hidden_as_nested_is_never_written() {
    let d = tempfile::tempdir().unwrap();
    let root = Root(d.path().to_path_buf());
    root.put("n", json!({"title": "Task", "state": "running", "thread": {"id": "t-n"}, "hidden": true, crate::islands::surface::NESTED_KEY: true}).as_object().unwrap()).unwrap();
    let before = root.read("n").unwrap();
    let c = Checked { title: Some("Port parser".into()), summary: Some("Porting the parser".into()), ..Default::default() };
    assert!(!apply(&root, "n", "run-1", "Testing", "", None, &c).unwrap());
    assert_eq!(root.read("n").unwrap(), before, "untouched: hidden in place, no line, no name");
}

/// A model that, while it answers, lets T3 learn the thread is nested (the in-flight case).
struct Flip { place: Arc<Mutex<HashMap<String, Option<bool>>>>, thread: String, asked: Mutex<u32>, answer: String }
#[async_trait::async_trait]
impl Model for Flip {
    async fn ask(&self, _: &crate::background_call::Endpoint, _: String) -> Result<String> {
        *self.asked.lock().unwrap() += 1;
        self.place.lock().unwrap().insert(self.thread.clone(), Some(false));
        Ok(self.answer.clone())
    }
}

#[tokio::test]
async fn a_queued_or_in_flight_update_of_a_thread_that_proves_nested_is_never_published() {
    let d = tempfile::tempdir().unwrap();
    let root = Root(d.path().to_path_buf());
    let fresh = |id: &str| root.put(id, json!({"title": "Task", "state": "running", "stage": "Testing", "thread": {"id": format!("t-{id}")}}).as_object().unwrap()).unwrap();
    fresh("q");
    fresh("f");
    fresh("h");
    let (surface, place) = places(&[("t-q", Some(true)), ("t-f", Some(true)), ("t-h", Some(true))]);
    let model = Arc::new(FakeModel { answers: Mutex::new(vec![answer(json!({"summary": "Porting the parser"}))]), messages: Mutex::new(vec![]) });
    let mut cfg = lab_cfg(&root, model.clone(), Arc::new(std::sync::atomic::AtomicBool::new(true)), Arc::new(Mutex::new(Some("k".into()))));
    cfg.surface = surface.clone();
    let mut t = Triggers::new(surface.clone());
    // Queued while direct; T3 then says nested: no call, nothing written.
    t.observe(snap("q", "Testing", "running"), 0.0);
    place.lock().unwrap().insert("t-q".into(), Some(false));
    assert_eq!(run_one(&cfg, &mut t, "q", Reason::Stage, 100.0).await.unwrap(), None);
    assert!(model.messages.lock().unwrap().is_empty(), "no call for a nested thread");
    assert!(root.read("q").unwrap().get("summary").is_none());
    assert_eq!(t.next(10_000.0), None, "and nothing queued for it after");
    // The binding hid the island as nested (the record not yet updated here): no call either.
    t.observe(snap("h", "Testing", "running"), 0.0);
    root.patch("h", |o| { crate::islands::surface::hide(o); }).unwrap();
    assert_eq!(run_one(&cfg, &mut t, "h", Reason::Stage, 100.0).await.unwrap(), None);
    assert!(model.messages.lock().unwrap().is_empty());
    // In flight: the call ran while direct, the thread proved nested before the answer came: not written.
    let flip = Arc::new(Flip { place: place.clone(), thread: "t-f".into(), asked: Mutex::new(0), answer: answer(json!({"summary": "Porting the parser"})) });
    let mut cfg2 = cfg.clone();
    cfg2.model = flip.clone();
    t.observe(snap("f", "Testing", "running"), 0.0);
    assert_eq!(run_one(&cfg2, &mut t, "f", Reason::Stage, 100.0).await.unwrap(), None);
    assert_eq!(*flip.asked.lock().unwrap(), 1, "one call, no repair");
    let o = root.read("f").unwrap();
    assert!(o.get("summary").is_none() && o["title"] == "Task", "the answer is dropped: {o:?}");
    // The direct parent beside them is still drawn.
    fresh("p");
    place.lock().unwrap().insert("t-p".into(), Some(true));
    t.observe(snap("p", "Testing", "running"), 0.0);
    assert_eq!(run_one(&cfg, &mut t, "p", Reason::Stage, 100.0).await.unwrap(), Some(true));
    assert_eq!(root.read("p").unwrap()["summary"], "Porting the parser");
}
