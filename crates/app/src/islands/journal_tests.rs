//! The islands journal on a temporary folder: states by change (the clock's own changes are none), closes by click or
//! by the app, clicks on the state they were made on, the export, and the watcher writing it.

use super::*;
use serde_json::json;

fn obj(v: Value) -> Map<String, Value> { v.as_object().unwrap().clone() }

fn job(stage: &str, secs: f64, updated: f64) -> Map<String, Value> {
    obj(json!({"id": "task-renders", "title": "Renders", "state": "running", "stage": stage, "updated": updated,
        "thread": {"id": "mcp:2908c865", "title": "Renders"}, "summaryRun": "r239",
        "parts": [{"type": "band", "code": true, "state": "running", "segments": [{"title": stage, "secs": secs}],
                   "helpers": [{"id": "g", "title": "space-series ideas with", "state": "replaced"}]}]}))
}

#[test]
fn a_state_is_a_change_of_anything_but_the_clock_and_each_close_says_how() {
    let d = tempfile::tempdir().unwrap();
    let j = Journal::open(&d.path().join(FILE)).unwrap();
    let list = obj(json!({"id": "goals", "title": "Goals", "items": []}));
    assert_eq!(j.observe(&[("task-renders".into(), job("Sub-agents", 60.0, 100.0)), ("goals".into(), list.clone())], 100.0).unwrap(), 2);
    // The band's clock and `updated` moved: no new state.
    assert_eq!(j.observe(&[("task-renders".into(), job("Sub-agents", 120.0, 160.0)), ("goals".into(), list.clone())], 160.0).unwrap(), 0);
    // The stage moved: a new state, the old one stamped changed.
    assert_eq!(j.observe(&[("task-renders".into(), job("Researching", 5.0, 200.0)), ("goals".into(), list.clone())], 200.0).unwrap(), 1);
    // A close click, then the island goes: closed by his click.
    j.interaction(&obj(json!({"island": "task-renders", "kind": "closed", "action": "close"})), 250.0).unwrap();
    assert_eq!(j.observe(&[("goals".into(), list.clone())], 251.0).unwrap(), 1);
    // Goals goes with no click: the app.
    j.observe(&[], 400.0).unwrap();
    // The same island back later: a new state.
    assert_eq!(j.observe(&[("goals".into(), list)], 500.0).unwrap(), 1);
    assert_eq!(j.counts().unwrap(), (4, 1));
    let mut out = Vec::new();
    assert_eq!(j.export(None, &mut out).unwrap(), 5);
    let lines: Vec<Value> = String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let states: Vec<&Value> = lines.iter().filter(|l| l["type"] == "state").collect();
    let renders: Vec<&&Value> = states.iter().filter(|s| s["island"] == "task-renders").collect();
    assert_eq!(renders.len(), 2);
    assert_eq!((renders[0]["shown_at"].clone(), renders[0]["changed_at"].clone(), renders[0]["closed_at"].clone()), (json!(100.0), json!(200.0), Value::Null));
    assert_eq!((renders[1]["closed_at"].clone(), renders[1]["closed_how"].clone()), (json!(251.0), json!("click")));
    assert_eq!(renders[0]["kind"], "job");
    assert_eq!(renders[0]["maker"], json!({"thread": "mcp:2908c865", "island_agent_run": "r239"}));
    assert_eq!(renders[0]["payload"]["parts"][0]["segments"][0]["secs"], 60.0, "the full payload, as first shown");
    assert_eq!(renders[0]["payload"]["parts"][0]["helpers"][0]["state"], "replaced");
    let goals: Vec<&&Value> = states.iter().filter(|s| s["island"] == "goals").collect();
    assert_eq!((goals[0]["kind"].clone(), goals[0]["closed_how"].clone(), goals[0]["closed_at"].clone()), (json!("list"), json!("app"), json!(400.0)));
    let click = lines.iter().find(|l| l["type"] == "interaction").unwrap();
    assert_eq!((click["kind"].clone(), click["action"].clone(), click["state_id"].clone()), (json!("closed"), json!("close"), renders[1]["id"].clone()));
    // The export is in time order; --since leaves the earlier rows out.
    let at: Vec<f64> = lines.iter().map(|l| l["shown_at"].as_f64().or(l["at"].as_f64()).unwrap()).collect();
    assert!(at.windows(2).all(|w| w[0] <= w[1]), "{at:?}");
    let mut late = Vec::new();
    assert_eq!(j.export(Some(450.0), &mut late).unwrap(), 1);
}

/// A close click handled after the island already went still marks that going as his.
#[test]
fn a_close_click_that_comes_after_the_island_went_still_counts() {
    let d = tempfile::tempdir().unwrap();
    let j = Journal::open(&d.path().join(FILE)).unwrap();
    j.observe(&[("notes".into(), obj(json!({"title": "Notes"})))], 10.0).unwrap();
    j.observe(&[], 20.0).unwrap();
    j.interaction(&obj(json!({"island": "notes", "kind": "closed", "action": "close"})), 20.5).unwrap();
    let mut out = Vec::new();
    j.export(None, &mut out).unwrap();
    let first: Value = serde_json::from_str(String::from_utf8(out).unwrap().lines().next().unwrap()).unwrap();
    assert_eq!(first["closed_how"], "click");
}

/// Night1130 (bug note 2026-11-30T09-45-54): an island the islands app let go untouched (`aged`) was no click of his.
#[test]
fn an_aged_island_is_closed_by_the_app_not_by_a_click() {
    let d = tempfile::tempdir().unwrap();
    let j = Journal::open(&d.path().join(FILE)).unwrap();
    j.observe(&[("view-job-hunt".into(), obj(json!({"title": "Job hunt", "preset": "viewer"})))], 10.0).unwrap();
    j.observe(&[], 20.0).unwrap();
    j.interaction(&obj(json!({"island": "view-job-hunt", "kind": "closed", "action": "aged", "value": 180})), 20.5).unwrap();
    let mut out = Vec::new();
    j.export(None, &mut out).unwrap();
    let first: Value = serde_json::from_str(String::from_utf8(out).unwrap().lines().next().unwrap()).unwrap();
    assert_eq!(first["closed_how"], "app");
}

/// After a restart the islands already journaled are not written again; answers on the notch card are kept with their
/// picks.
#[test]
fn a_restart_writes_nothing_new_and_answers_are_kept() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join(FILE);
    {
        let j = Journal::open(&path).unwrap();
        j.observe(&[("task-renders".into(), job("Sub-agents", 60.0, 100.0))], 100.0).unwrap();
    }
    let j = Journal::open(&path).unwrap();
    assert_eq!(j.observe(&[("task-renders".into(), job("Sub-agents", 900.0, 1000.0))], 1000.0).unwrap(), 0);
    j.answer("task-renders", "req-1", &json!([{"question": "q1", "labels": ["Allow"], "other": null}]), 1001.0).unwrap();
    let mut out = Vec::new();
    j.export(None, &mut out).unwrap();
    let text = String::from_utf8(out).unwrap();
    let answer: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
    assert_eq!((answer["kind"].clone(), answer["action"].clone(), answer["payload"]["picks"][0]["labels"][0].clone()), (json!("answer"), json!("req-1"), json!("Allow")));
}

/// Where island state already flows: the watcher's pass journals what it sees and every response it consumes.
#[test]
fn the_watchers_pass_writes_the_journal() {
    let d = tempfile::tempdir().unwrap();
    let h = super::super::Host::new(super::super::files::Root(d.path().join("islands-root")), None);
    let j = std::sync::Arc::new(Journal::open(&d.path().join(FILE)).unwrap());
    h.set_journal(Some(j.clone()));
    h.root.put("tests", json!({"title": "Tests"}).as_object().unwrap()).unwrap();
    h.root.ensure().unwrap();
    std::fs::write(h.root.responses().join("tests-100-1-1.json"), r#"{"island":"tests","kind":"open","value":"/tmp/x.html"}"#).unwrap();
    let mut last = None;
    super::super::watch::step(&h, &mut last, &|_: &super::super::IslandsEvent| {});
    assert_eq!(j.counts().unwrap(), (1, 1));
    // The same islands again: nothing new.
    super::super::watch::step(&h, &mut last, &|_: &super::super::IslandsEvent| {});
    assert_eq!(j.counts().unwrap(), (1, 1));
}

#[test]
fn the_export_command_needs_export_and_a_journal() {
    let d = tempfile::tempdir().unwrap();
    let data = d.path().to_path_buf();
    assert!(cli(&["list".into()], || Ok(data.clone())).is_err());
    assert!(cli(&["export".into()], || Ok(data.clone())).unwrap_err().to_string().contains("no islands journal"));
    Journal::in_data(&data).unwrap().observe(&[("a".into(), obj(json!({"title": "A"})))], 5.0).unwrap();
    let out = data.join("out.jsonl");
    let line = cli(&["export".into(), "--since".into(), "1970-01-01".into(), "--out".into(), out.to_string_lossy().into_owned()], || Ok(data.clone())).unwrap();
    assert_eq!(line, format!("1 lines to {}", out.display()));
    assert_eq!(std::fs::read_to_string(&out).unwrap().lines().count(), 1);
    assert!(cli(&["export".into(), "--since".into(), "17 Nov".into()], || Ok(data.clone())).is_err());
}

/// Review 18 Nov: each pass reads the open states through the partial index, not the whole table, and a journal made
/// before the index gets it when opened.
#[test]
fn the_open_states_are_read_through_their_index_even_in_an_old_journal() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join(FILE);
    {
        let db = Connection::open(&path).unwrap();
        db.execute_batch(&SCHEMA.replace("CREATE INDEX IF NOT EXISTS states_open ON states(island, fingerprint) WHERE changed_at IS NULL AND closed_at IS NULL;", "")).unwrap();
        let n: i64 = db.query_row("SELECT COUNT(*) FROM sqlite_master WHERE name = 'states_open'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "the old schema has no such index");
    }
    let j = Journal::open(&path).unwrap();
    j.observe(&[("task-renders".into(), job("Sub-agents", 60.0, 100.0))], 100.0).unwrap();
    j.observe(&[("task-renders".into(), job("Researching", 5.0, 200.0))], 200.0).unwrap();
    let db = j.db.lock().unwrap();
    let plan: Vec<String> = db.prepare(&format!("EXPLAIN QUERY PLAN {OPEN}")).unwrap()
        .query_map([], |r| r.get::<_, String>(3)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
    assert!(plan.iter().any(|p| p.contains("states_open")), "{plan:?}");
    let open: i64 = db.query_row(&format!("SELECT COUNT(*) FROM ({OPEN})"), [], |r| r.get(0)).unwrap();
    assert_eq!(open, 1, "one open state per island");
}

/// Guarantee and assistant_work heartbeats (`guarantee.checked` every 5 min, `assistant_work_until` every 2.5 min)
/// move only with the clock: unchanged Scheduled content must not insert redundant journal rows.
#[test]
fn guarantee_checked_and_assistant_work_until_heartbeats_do_not_add_journal_rows() {
    let d = tempfile::tempdir().unwrap();
    let j = Journal::open(&d.path().join(FILE)).unwrap();
    let sched = |checked: i64, until: i64, waiting: Value, work: Value| obj(json!({
        "id": "scheduled", "list": "scheduled", "title": "Scheduled", "items": [],
        "guarantee": {"checked": checked, "waiting": waiting, "unsure": []},
        "assistant_work": work, "assistant_work_until": until
    }));
    let w0 = json!([{"id": "aw-1", "title": "Health check", "due": 5000, "owner": "heimdall", "kind": "work"}]);
    assert_eq!(j.observe(&[("scheduled".into(), sched(100, 400, json!([]), w0.clone()))], 100.0).unwrap(), 1);
    // Five minutes later: only `guarantee.checked` and `assistant_work_until` moved -> zero new rows.
    assert_eq!(j.observe(&[("scheduled".into(), sched(400, 700, json!([]), w0.clone()))], 400.0).unwrap(), 0);
    assert_eq!(j.observe(&[("scheduled".into(), sched(700, 1000, json!([]), w0.clone()))], 700.0).unwrap(), 0);
    // Real content change in `guarantee.waiting` or `assistant_work` still records a new state.
    let ask = json!([{"id": "ask:a-1", "title": "Approve download"}]);
    assert_eq!(j.observe(&[("scheduled".into(), sched(760, 1060, ask.clone(), w0.clone()))], 760.0).unwrap(), 1);
    let w1 = json!([{"id": "aw-1", "title": "Health check", "due": 8600, "owner": "heimdall", "kind": "work"}]);
    assert_eq!(j.observe(&[("scheduled".into(), sched(820, 1120, ask, w1))], 820.0).unwrap(), 1);
    assert_eq!(j.counts().unwrap(), (3, 0));
    // Stored payloads keep the original `guarantee.checked` and `assistant_work_until` intact.
    let mut out = Vec::new();
    assert_eq!(j.export(None, &mut out).unwrap(), 3);
    let first: Value = serde_json::from_str(String::from_utf8(out).unwrap().lines().next().unwrap()).unwrap();
    assert_eq!(first["payload"]["guarantee"]["checked"], 100);
    assert_eq!(first["payload"]["assistant_work_until"], 400);
}

#[test]
fn training_history_requires_a_continuous_visible_same_run_binding() {
    let dir = tempfile::tempdir().unwrap();
    let j = Journal::in_data(dir.path()).unwrap();
    let add = |t:f64, summary:&str, hidden:bool, run:&str| {
        let o=obj(json!({"thread":{"id":"fixture"},"jobThread":"fixture","state":"running",
            "boundRun":run,"summaryRun":run,"summary":summary,"hidden":hidden,"progress":t,
            "helper":"private","question":"never return this"}));
        j.observe(&[("job".to_owned(),o)], t).unwrap();
    };
    add(1.,"Earlier run",false,"old");
    add(2.,"Before hide",false,"new");
    add(3.,"Hidden",true,"new");
    add(4.,"Preparing",false,"new");
    add(5.,"Preparing",false,"new");
    add(6.,"Checking export",false,"new");
    assert_eq!(j.phone_updates("job","fixture","new").unwrap(),vec![(4000,"Preparing".into()),(6000,"Checking export".into())]);
    assert!(j.phone_updates("job","other","new").unwrap().is_empty());
    assert!(j.phone_updates("job","fixture","old").unwrap().is_empty());
    j.observe(&[],7.).unwrap();
    assert!(j.phone_updates("job","fixture","new").unwrap().is_empty());
}
