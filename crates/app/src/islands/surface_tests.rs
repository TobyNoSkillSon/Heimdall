//! Only direct workers reach Toby (Toby, 14 Dec 18:10), through the binding with a fake T3 that knows each thread's
//! place: a parent kept with its real status, nested jobs at any depth hidden in place, unknown ancestry held back
//! until verified, reclassification both ways, manual bindings to top-level threads, Toby's hidden islands, and
//! restarts over bindings written before the rule, before T3's workers can answer.

use crate::islands::binding::{sync_one, sync_pass, Pick, Question, Retire, ThreadSource, ThreadView};
use crate::islands::files::Root;
use crate::islands::surface::{hold_stale, KEPT_HIDDEN_KEY, NESTED_KEY, UNVERIFIED_KEY};
use crate::islands::Host;
use anyhow::Result;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

fn obj(v: Value) -> Map<String, Value> { v.as_object().unwrap().clone() }

/// T3 as the islands see it: one view for every thread, each thread's place (`surface` from the record,
/// `check_surface` after asking), and what the binding asked of it.
#[derive(Default)]
struct Tree {
    view: Mutex<ThreadView>,
    record: Mutex<HashMap<String, Option<bool>>>,
    asked: Mutex<HashMap<String, Option<bool>>>,
    views: Mutex<Vec<String>>,
    cleared: Mutex<Vec<String>>,
    bound: Mutex<Vec<String>>,
    checks: AtomicUsize,
    /// What T3 says of each thread's parent link (`top_level`), and how often it was asked.
    top: Mutex<HashMap<String, Option<bool>>>,
    tops: AtomicUsize,
}

impl Tree {
    fn place(&self, thread: &str, record: Option<bool>, asked: Option<bool>) {
        self.record.lock().unwrap().insert(thread.into(), record);
        self.asked.lock().unwrap().insert(thread.into(), asked);
    }
    fn viewed(&self, thread: &str) -> bool { self.views.lock().unwrap().iter().any(|t| t == thread) }
    fn views_of(&self, thread: &str) -> usize { self.views.lock().unwrap().iter().filter(|t| *t == thread).count() }
}

#[async_trait::async_trait]
impl ThreadSource for Tree {
    async fn view(&self, thread: &str) -> Result<ThreadView> {
        self.views.lock().unwrap().push(thread.into());
        Ok(self.view.lock().unwrap().clone())
    }
    async fn answer(&self, _: &str, _: &Question, _: &[Pick]) -> Result<()> { Ok(()) }
    async fn cleared(&self, thread: &str) -> Result<Vec<String>> {
        self.cleared.lock().unwrap().push(thread.into());
        Ok(vec![])
    }
    fn bound(&self, threads: &[String]) { *self.bound.lock().unwrap() = threads.to_vec() }
    fn surface(&self, thread: &str) -> Option<bool> { self.record.lock().unwrap().get(thread).copied().flatten() }
    async fn check_surface(&self, thread: &str) -> Option<bool> {
        self.checks.fetch_add(1, Ordering::SeqCst);
        self.surface(thread).or_else(|| self.asked.lock().unwrap().get(thread).copied().flatten())
    }
    async fn top_level(&self, thread: &str) -> Option<bool> {
        self.tops.fetch_add(1, Ordering::SeqCst);
        self.top.lock().unwrap().get(thread).copied().flatten()
    }
}

fn held(o: &Map<String, Value>) -> bool { o.get(UNVERIFIED_KEY) == Some(&json!(true)) && o["hidden"] == true }

/// A job island on disk naming its thread, drawn on screen closed (as the helper records it).
fn job(h: &Host, id: &str, thread: &str, state: &str) {
    h.root.put(id, &obj(json!({"title": id, "state": state, "stage": if state == "done" { "Done" } else { "Editing" }, "started": 900.0, "thread": thread}))).unwrap();
    let mut s = h.root.screen_state();
    s.entry("islands").or_insert_with(|| json!({}))[id] = json!({"open": false});
    crate::islands::files::write_atomic(&h.root.state(), &Value::Object(s)).unwrap();
}

fn host(d: &tempfile::TempDir, bindings: Option<std::path::PathBuf>) -> Arc<Host> {
    Arc::new(Host::new(Root(d.path().join("fi")), bindings))
}

fn retire_minutes(h: &Host, mins: u64) -> Vec<(String, String)> {
    let mut r = Retire::default();
    (0..mins * 4).flat_map(|_| r.tick(&h.root, &h.bindings, || false, std::time::Duration::from_secs(15))).collect()
}

/// The parent the relay manages keeps its real status while its own delegated jobs work, and its island names none
/// of them and counts nothing.
#[tokio::test]
async fn a_parent_keeps_its_status_and_names_no_helper() {
    let d = tempfile::tempdir().unwrap();
    let h = host(&d, None);
    let t = Tree::default();
    t.place("parent", Some(true), None);
    job(&h, "task-parent", "parent", "running");
    h.bindings.bind("task-parent", "parent");
    let g = crate::islands::stages::Signals { run: "r1".into(), started: 0.0, now: 1000.0, stage: "Sub-agents".into(),
        changes: vec![(0.0, "Sub-agents".into())], ..Default::default() };
    let kid = json!({"type": "subagent", "itemId": "i-1", "title": "Fresh review of the parser", "status": "running", "startedAt": "2026-12-14T17:00:00Z", "updatedAt": "2026-12-14T17:05:00Z"});
    *t.view.lock().unwrap() = ThreadView { status: "completed".into(), run: "r1".into(), working_children: 1, signals: Some(g),
        raw: Some(crate::islands::digest::ThreadRaw { native: vec![kid], ..Default::default() }), ..Default::default() };
    assert!(!sync_one(&h.root, &h.bindings, &t, "task-parent").await.unwrap());
    let o = h.root.read("task-parent").unwrap();
    assert_eq!(o["state"], "running", "its turn ended, its own job works: still at work");
    assert!(o.get("hidden").is_none() && !crate::islands::surface::nested(&o));
    let band = o["parts"].as_array().unwrap().iter().find(|p| p["type"] == "band").unwrap();
    assert_eq!(band["helpers"], json!([]));
    assert!(band.get("counts").is_none());
    assert_eq!(band["working"], 1, "the working state stays");
    assert!(!serde_json::to_string(&o).unwrap().contains("Fresh review"), "no helper name anywhere on the island");
    assert_eq!(h.bindings.get("task-parent").unwrap().direct, Some(true));
}

/// A child and a grandchild (a worker's delegated job and its own) are hidden in place: never read, never ended,
/// retired, archived or reported, still bound, and nobody asks the relay about them; the parent and an unrelated
/// island stay as they are.
#[tokio::test]
async fn nested_jobs_at_any_depth_hide_in_place_and_nothing_of_them_ends() {
    let d = tempfile::tempdir().unwrap();
    let h = host(&d, None);
    let t = Arc::new(Tree::default());
    t.place("parent", Some(true), None);
    t.place("child", Some(false), None);
    t.place("grandchild", None, Some(false));
    job(&h, "task-parent", "parent", "running");
    job(&h, "task-child", "child", "running");
    job(&h, "task-grandchild", "grandchild", "done");
    h.root.put("view-notes", &obj(json!({"title": "Notes", "preset": "viewer", "path": "/tmp/n.html"}))).unwrap();
    let notes = h.root.read("view-notes").unwrap();
    // T3 says every thread was archived and completed: a direct island would end; a nested one must not.
    *t.view.lock().unwrap() = ThreadView { status: "completed".into(), archived: true, ..Default::default() };
    sync_pass(h.clone(), t.clone()).await;
    for (id, thread, state) in [("task-child", "child", "running"), ("task-grandchild", "grandchild", "done")] {
        let o = h.root.read(id).unwrap_or_else(|| panic!("{id} kept on disk"));
        assert!(crate::islands::surface::nested(&o) && o["hidden"] == true, "{id} hidden in place");
        assert_eq!(o["state"], state, "{id}: no false end");
        assert!(!t.viewed(thread), "{id}: its thread is not followed");
        assert_eq!(h.bindings.get(id).unwrap().direct, Some(false), "{id} stays bound, marked nested");
    }
    assert!(h.root.read("task-parent").is_none() || h.root.read("task-parent").unwrap().get("hidden").is_none(), "the parent is never hidden");
    assert!(t.viewed("parent"));
    // The next pass tells T3 only the direct threads (the parent's island left as archived and done, so none here).
    sync_pass(h.clone(), t.clone()).await;
    assert!(t.bound.lock().unwrap().iter().all(|b| b != "child" && b != "grandchild"), "{:?}", t.bound.lock().unwrap());
    assert!(retire_minutes(&h, 10).is_empty(), "a hidden done grandchild never retires into a report");
    assert!(h.root.read("task-grandchild").is_some());
    assert!(t.cleared.lock().unwrap().iter().all(|c| c != "child" && c != "grandchild"), "no child task archived");
    assert_eq!(h.root.read("view-notes").unwrap(), notes, "an unrelated island is untouched");
    let (waiting, unsure) = crate::islands::guarantee::compute(&h.root.all(), 100_000);
    assert!(waiting.iter().chain(unsure.iter()).all(|w| !w.to_string().contains("task-child") && !w.to_string().contains("task-grandchild")));
}

/// Unknown ancestry is never read as direct: the island is held back hidden, its state untouched and its thread not
/// followed (no end even when T3 says archived). Verified direct, it shows again as it was; from then on an unknown
/// read (an outage) keeps following it.
#[tokio::test]
async fn unknown_ancestry_is_held_back_until_verified() {
    let d = tempfile::tempdir().unwrap();
    let h = host(&d, None);
    let t = Tree::default();
    t.place("who", None, None);
    job(&h, "task-who", "who", "running");
    h.bindings.bind("task-who", "who");
    let before = h.root.read("task-who").unwrap();
    *t.view.lock().unwrap() = ThreadView { status: "interrupted".into(), archived: true, ..Default::default() };
    assert!(!sync_one(&h.root, &h.bindings, &t, "task-who").await.unwrap());
    let o = h.root.read("task-who").unwrap();
    assert!(held(&o) && crate::islands::surface::nested(&o), "held back hidden");
    for k in ["state", "stage", "started", "thread"] { assert_eq!(o[k], before[k], "{k} untouched: no false end") }
    assert!(!t.viewed("who") && t.checks.load(Ordering::SeqCst) == 1, "T3 asked once, the thread not read");
    assert_eq!(h.bindings.get("task-who").unwrap().direct, None);
    assert!(retire_minutes(&h, 10).is_empty() && h.root.read("task-who").is_some(), "held back, never retired");
    // T3 confirms it direct: shown again exactly as it was, then followed.
    t.place("who", Some(true), None);
    *t.view.lock().unwrap() = ThreadView { status: "running".into(), ..Default::default() };
    sync_one(&h.root, &h.bindings, &t, "task-who").await.unwrap();
    let o = h.root.read("task-who").unwrap();
    assert!(!crate::islands::surface::nested(&o) && o.get("hidden").is_none() && o.get(UNVERIFIED_KEY).is_none());
    assert_eq!(h.bindings.get("task-who").unwrap().direct, Some(true));
    // An outage: still followed, still shown.
    t.place("who", None, None);
    *t.view.lock().unwrap() = ThreadView { status: "waiting".into(), pending: 1, ..Default::default() };
    sync_one(&h.root, &h.bindings, &t, "task-who").await.unwrap();
    assert_eq!(t.views.lock().unwrap().len(), 2, "still followed through the unknown read");
    let o = h.root.read("task-who").unwrap();
    assert_eq!(o["state"], "waiting");
    assert!(o.get("hidden").is_none());
}

/// T3 changes its mind: a job verified direct turns out nested (its parent proved a task) and hides in place with
/// nothing ended; proved direct again, it shows as it was. Each verdict is saved.
#[tokio::test]
async fn a_reclassified_job_hides_and_shows_with_nothing_ended() {
    let d = tempfile::tempdir().unwrap();
    let h = host(&d, None);
    let t = Tree::default();
    t.place("flip", Some(true), None);
    job(&h, "task-flip", "flip", "running");
    h.bindings.bind("task-flip", "flip");
    *t.view.lock().unwrap() = ThreadView { status: "running".into(), ..Default::default() };
    sync_one(&h.root, &h.bindings, &t, "task-flip").await.unwrap();
    let shown = h.root.read("task-flip").unwrap();
    assert!(shown.get("hidden").is_none());
    t.place("flip", Some(false), None);
    *t.view.lock().unwrap() = ThreadView { status: "completed".into(), archived: true, ..Default::default() };
    sync_one(&h.root, &h.bindings, &t, "task-flip").await.unwrap();
    let o = h.root.read("task-flip").unwrap();
    assert!(o[NESTED_KEY] == true && o["hidden"] == true && o["state"] == shown["state"], "hidden, not ended");
    assert_eq!(h.bindings.get("task-flip").unwrap().direct, Some(false));
    assert_eq!(t.views_of("flip"), 1, "not followed once nested");
    // An unknown read never softens the nested verdict.
    t.place("flip", None, None);
    sync_one(&h.root, &h.bindings, &t, "task-flip").await.unwrap();
    let o = h.root.read("task-flip").unwrap();
    assert!(o[NESTED_KEY] == true && o.get(UNVERIFIED_KEY).is_none() && t.tops.load(Ordering::SeqCst) == 0);
    t.place("flip", Some(true), None);
    *t.view.lock().unwrap() = ThreadView { status: "running".into(), ..Default::default() };
    sync_one(&h.root, &h.bindings, &t, "task-flip").await.unwrap();
    let o = h.root.read("task-flip").unwrap();
    assert!(o.get("hidden").is_none() && !crate::islands::surface::nested(&o) && o["state"] == shown["state"], "shown again as it was");
    assert_eq!(h.bindings.get("task-flip").unwrap().direct, Some(true));
}

/// A manual binding: the relay follows a top-level thread no worker record knows. T3 proves it top level, so it keeps
/// syncing (never held back for good), the proof is saved, and an outage later neither hides it nor asks again.
#[tokio::test]
async fn a_manual_binding_to_a_top_level_thread_keeps_syncing() {
    let d = tempfile::tempdir().unwrap();
    let file = d.path().join("bindings.json");
    let h = host(&d, Some(file.clone()));
    let t = Tree::default();
    t.place("mine", None, None);
    t.top.lock().unwrap().insert("mine".into(), Some(true));
    job(&h, "task-mine", "mine", "running");
    h.bindings.bind("task-mine", "mine");
    *t.view.lock().unwrap() = ThreadView { status: "running".into(), ..Default::default() };
    sync_one(&h.root, &h.bindings, &t, "task-mine").await.unwrap();
    assert!(t.viewed("mine") && h.root.read("task-mine").unwrap().get("hidden").is_none());
    let b = h.bindings.get("task-mine").unwrap();
    assert!(b.top_level && b.direct.is_none(), "proved top level, not called a worker");
    t.top.lock().unwrap().insert("mine".into(), None);
    sync_one(&h.root, &h.bindings, &t, "task-mine").await.unwrap();
    assert_eq!((t.views_of("mine"), t.tops.load(Ordering::SeqCst)), (2, 1), "followed through the outage, asked once");
    // After a restart the proof holds, before any worker answers.
    drop(h);
    let h = host(&d, Some(file));
    assert!(h.bindings.get("task-mine").unwrap().top_level);
    assert_eq!(hold_stale(&h.root, &h.bindings), 0);
    assert!(h.root.read("task-mine").unwrap().get("hidden").is_none());
    // A thread T3 shows with a parent it cannot place is not top level: held back.
    t.place("kid", None, None);
    t.top.lock().unwrap().insert("kid".into(), Some(false));
    job(&h, "task-kid", "kid", "running");
    h.bindings.bind("task-kid", "kid");
    sync_one(&h.root, &h.bindings, &t, "task-kid").await.unwrap();
    assert!(held(&h.root.read("task-kid").unwrap()) && !t.viewed("kid"));
}

/// An island Toby hid stays hidden whatever T3 says: held back and nested marks come off, `hidden` stays.
#[tokio::test]
async fn an_island_toby_hid_stays_hidden_after_any_verdict() {
    let d = tempfile::tempdir().unwrap();
    let h = host(&d, None);
    let t = Tree::default();
    job(&h, "task-shut", "shut", "running");
    h.root.patch("task-shut", |o| { o.insert("hidden".into(), json!(true)); }).unwrap();
    h.bindings.bind("task-shut", "shut");
    let before = h.root.read("task-shut").unwrap();
    t.place("shut", None, None);
    sync_one(&h.root, &h.bindings, &t, "task-shut").await.unwrap();
    let o = h.root.read("task-shut").unwrap();
    assert!(held(&o) && o[KEPT_HIDDEN_KEY] == true);
    t.place("shut", Some(false), None);
    sync_one(&h.root, &h.bindings, &t, "task-shut").await.unwrap();
    assert!(h.root.read("task-shut").unwrap()[KEPT_HIDDEN_KEY] == true);
    t.place("shut", Some(true), None);
    *t.view.lock().unwrap() = ThreadView { status: "running".into(), ..Default::default() };
    sync_one(&h.root, &h.bindings, &t, "task-shut").await.unwrap();
    let o = h.root.read("task-shut").unwrap();
    assert_eq!(o["hidden"], true, "still hidden as Toby left it");
    assert!(!crate::islands::surface::nested(&o) && o.get(KEPT_HIDDEN_KEY).is_none());
    assert_eq!(o["state"], before["state"]);
}

/// A restart before T3's workers can answer: before the helper's first frame, every bound island never verified is
/// held back (state untouched), a nested one hidden, a verified direct job and an unthreaded job left as they were,
/// Toby's hidden island kept hidden. Passes while T3 cannot say keep it so and keep following the verified parent;
/// T3's later verdicts show what they verify.
#[tokio::test]
async fn a_restart_before_workers_answer_holds_back_only_the_unverified() {
    let d = tempfile::tempdir().unwrap();
    let file = d.path().join("bindings.json");
    std::fs::write(&file, serde_json::to_vec(&json!({
        "task-old": {"thread": "old", "question": null, "run": "r1"},
        "task-parent": {"thread": "parent", "question": null, "run": "r2", "direct": true},
        "task-kid": {"thread": "kid", "question": null, "run": "r3", "direct": false},
        "task-shut": {"thread": "shut", "question": null, "run": "r4"},
    })).unwrap()).unwrap();
    let h = host(&d, Some(file));
    for (id, thread, state) in [("task-old", "old", "running"), ("task-parent", "parent", "running"), ("task-kid", "kid", "done"), ("task-shut", "shut", "running")] {
        job(&h, id, thread, state);
    }
    h.root.patch("task-shut", |o| { o.insert("hidden".into(), json!(true)); }).unwrap();
    // A job island the relay wrote with no thread, and one naming a thread not bound yet (adopted at start).
    h.root.put("job-plain", &obj(json!({"title": "Plain", "state": "running", "stage": "Editing"}))).unwrap();
    job(&h, "task-unbound", "unbound", "running");
    let before: HashMap<String, Map<String, Value>> = h.root.all().into_iter().collect();
    assert_eq!(hold_stale(&h.root, &h.bindings), 4, "old, kid, shut and unbound");
    let after: HashMap<String, Map<String, Value>> = h.root.all().into_iter().collect();
    for id in ["task-old", "task-unbound"] {
        assert!(held(&after[id]), "{id} held back before the first frame");
        for k in ["state", "stage", "thread"] { assert_eq!(after[id][k], before[id][k]) }
    }
    assert!(after["task-kid"][NESTED_KEY] == true && after["task-kid"]["state"] == "done");
    assert!(held(&after["task-shut"]) && after["task-shut"][KEPT_HIDDEN_KEY] == true);
    assert_eq!(after["task-parent"], before["task-parent"], "verified direct: as it was");
    assert_eq!(after["job-plain"], before["job-plain"], "no thread: never held back");
    assert_eq!(hold_stale(&h.root, &h.bindings), 0, "a second start writes nothing");
    // T3's workers not up yet: nothing placed, nothing proved.
    let t = Arc::new(Tree::default());
    *t.view.lock().unwrap() = ThreadView { status: "running".into(), ..Default::default() };
    sync_pass(h.clone(), t.clone()).await;
    assert!(t.viewed("parent") && h.root.read("task-parent").unwrap().get("hidden").is_none(), "the verified parent keeps its status");
    for (id, thread) in [("task-old", "old"), ("task-unbound", "unbound"), ("task-kid", "kid"), ("task-shut", "shut")] {
        assert!(!t.viewed(thread), "{thread} not followed");
        assert!(crate::islands::surface::nested(&h.root.read(id).unwrap()), "{id} still held back");
    }
    assert!(retire_minutes(&h, 10).is_empty() && t.cleared.lock().unwrap().is_empty(), "nothing retired or archived");
    // T3 verifies: the old job direct, the unbound one nested, Toby's hidden one direct.
    t.place("old", Some(true), None);
    t.place("unbound", Some(false), None);
    t.place("shut", Some(true), None);
    sync_pass(h.clone(), t.clone()).await;
    let o = h.root.read("task-old").unwrap();
    assert!(o.get("hidden").is_none() && !crate::islands::surface::nested(&o) && t.viewed("old"));
    let o = h.root.read("task-unbound").unwrap();
    assert!(o[NESTED_KEY] == true && o.get(UNVERIFIED_KEY).is_none() && o["state"] == "running");
    let o = h.root.read("task-shut").unwrap();
    assert!(o["hidden"] == true && !crate::islands::surface::nested(&o), "Toby's hidden island stays hidden");
    assert!(h.root.read("job-plain").is_some());
}

/// A restart over bindings saved before the rule (no `direct`): a stale nested island, done on screen, hides in place
/// at the first pass with nothing ended or archived; the verdict is saved, so after another restart an unknown read
/// keeps it hidden; and should T3 ever confirm it direct, it shows again as it was.
#[tokio::test]
async fn a_stale_nested_island_hides_safely_after_a_restart() {
    let d = tempfile::tempdir().unwrap();
    let file = d.path().join("bindings.json");
    std::fs::write(&file, serde_json::to_vec(&json!({"task-kid": {"thread": "kid", "question": null, "run": "r9"}})).unwrap()).unwrap();
    let h = host(&d, Some(file.clone()));
    job(&h, "task-kid", "kid", "done");
    assert_eq!(h.bindings.get("task-kid").unwrap().direct, None, "an old binding loads without a verdict");
    let t = Arc::new(Tree::default());
    t.place("kid", Some(false), None);
    *t.view.lock().unwrap() = ThreadView { status: "completed".into(), archived: true, ..Default::default() };
    sync_pass(h.clone(), t.clone()).await;
    let o = h.root.read("task-kid").unwrap();
    assert!(crate::islands::surface::nested(&o) && o["state"] == "done" && o["stage"] == "Done", "hidden as it was");
    assert!(retire_minutes(&h, 10).is_empty() && t.cleared.lock().unwrap().is_empty(), "no retire, report or archive");
    // Another restart: the saved verdict holds while T3 cannot say.
    drop(h);
    let h = host(&d, Some(file));
    assert_eq!(h.bindings.get("task-kid").unwrap().direct, Some(false));
    let t2 = Arc::new(Tree::default());
    sync_pass(h.clone(), t2.clone()).await;
    assert!(crate::islands::surface::nested(&h.root.read("task-kid").unwrap()) && !t2.viewed("kid"));
    // T3 confirms it direct after all: shown again, followed.
    t2.place("kid", Some(true), None);
    *t2.view.lock().unwrap() = ThreadView { status: "running".into(), ..Default::default() };
    sync_pass(h.clone(), t2.clone()).await;
    let o = h.root.read("task-kid").unwrap();
    assert!(!crate::islands::surface::nested(&o) && o.get("hidden").is_none() && t2.viewed("kid"));
}

#[test]
fn without_t3_workers_every_thread_is_unknown() {
    assert_eq!(crate::islands::worker_surface("mcp:anything"), None);
}
