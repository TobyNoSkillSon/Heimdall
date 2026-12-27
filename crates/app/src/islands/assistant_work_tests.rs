//! Tests of Heimdall's own work on Scheduled (`assistant_work.rs`). The last one is the gated lab run on the live stores.

use super::*;
use std::path::PathBuf;

fn root() -> (tempfile::TempDir, Root) {
    let d = tempfile::tempdir().unwrap();
    let r = Root(d.path().to_path_buf());
    (d, r)
}
fn wake(id: &str, operation: &str, state: &str, due_ms: i64, repeat_ms: i64) -> WakeRow {
    WakeRow { id: id.into(), operation: operation.into(), state: state.into(), due_ms, repeat_ms, title: GENERIC_TITLE }
}
fn at(secs: i64) -> String { chrono::DateTime::from_timestamp(secs, 0).unwrap().to_rfc3339() }
fn job(id: &str, title: &str, enabled: bool, schedule: Value, next: Option<i64>, thread: Option<&str>) -> Value {
    json!({"scheduledTaskId": id, "title": title, "prompt": "PRIVATE PROMPT: read ~/secret and act on it", "enabled": enabled,
           "schedule": schedule, "nextRunAt": next.map(at), "boundThreadId": thread})
}
const T: i64 = 1_800_000_000;

/// Toby, 14 Dec 22:42: Heimdall's own pending wakes, crew schedules and enabled T3 jobs, each once, at the next run,
/// with safe titles only; his own reminders stay his items.
#[test]
fn own_wakes_crew_and_t3_jobs_become_one_row_each_with_safe_titles() {
    let wakes = [
        wake("wake-own", "op-1", "pending", T * 1000 + 500, 0),
        // His gym reminder: linked by its first firing, now on its successor.
        wake("wake-gym-a", "op-2", "delivered", (T - 86_400) * 1000, 86_400_000),
        wake("wake-gym-b", "repeat-after:wake-gym-a", "pending", (T + 86_400) * 1000, 86_400_000),
        wake("wake-linked", "op-3", "pending", (T + 60) * 1000, 0),
        // Heimdall's own quota watch, on its second firing.
        wake("wake-q1", "op-4", "sent", (T - 10_800) * 1000, 10_800_000),
        wake("wake-q2", "repeat-after:wake-q1", "pending", (T + 10_800) * 1000, 10_800_000),
        wake("wake-off", "op-5", "cancelled", (T + 5) * 1000, 0),
        wake("wake-done", "op-6", "delivered", (T - 5) * 1000, 0),
    ];
    let linked: HashSet<String> = ["wake-gym-a".to_owned(), "wake-linked".to_owned()].into();
    let crew = [
        CrewRow { id: 1, name: "Library".into(), every: "daily 04:15".into(), next_ms: (T + 3_000) * 1000, thread: Some("mcp:lib".into()) },
        CrewRow { id: 2, name: "Shorts\n channel".into(), every: "every 90 min".into(), next_ms: (T + 4_000) * 1000 + 999, thread: Some("mcp:shorts".into()) },
    ];
    let t3 = [
        // The Library crewmate's own job at the same second: one row, the T3 job's.
        job("scheduled-task:lib", "Nightly library run", true, json!({"type": "fixed_time", "timeOfDay": "04:15"}), Some(T + 3_000), Some("mcp:lib")),
        // Bound to the Shorts thread at another time: its own row.
        job("scheduled-task:shorts", "Shorts numbers", true, json!({"type": "interval", "everyMs": 43_200_000}), Some(T + 9_000), Some("mcp:shorts")),
        job("scheduled-task:renew", "Phone signing renewal", true, json!({"type": "fixed_time", "timeOfDay": "03:40", "weekdays": [5, 1, 2, 3, 4]}), Some(T + 2_000), None),
        job("scheduled-task:renew", "Phone signing renewal", true, json!({"type": "fixed_time", "timeOfDay": "03:40", "weekdays": [5, 1, 2, 3, 4]}), Some(T + 2_000), None),
        job("scheduled-task:once", "  ", true, json!({"type": "once", "runAt": at(T + 7_000)}), Some(T + 7_000), None),
        job("scheduled-task:off", "Disabled job", false, json!({"type": "fixed_time", "timeOfDay": "05:10"}), Some(T + 1_000), None),
        job("scheduled-task:hook", "Chain alert", true, json!({"type": "webhook", "signature": null}), None, Some("mcp:relay")),
    ];
    let rows = project(&wakes, &crew, &t3, &linked);
    let got: Vec<(&str, &str, i64, Option<&str>)> = rows.iter().map(|r| (r.source, r.title.as_str(), r.due, r.repeat_label.as_deref())).collect();
    assert_eq!(got, [
        ("wake", GENERIC_TITLE, T, None),
        ("t3", "Phone signing renewal", T + 2_000, Some("Weekdays")),
        ("t3", "Nightly library run", T + 3_000, Some("Daily")),
        ("crew", "Shorts channel", T + 4_000, Some("Every 90 min")),
        ("t3", GENERIC_TITLE, T + 7_000, None),
        ("t3", "Shorts numbers", T + 9_000, Some("Every 12 h")),
        ("wake", GENERIC_TITLE, T + 10_800, Some("Every 3 h")),
    ]);
    // Opaque and stable: a repeating wake keeps its series' id, and no source id shows.
    assert_eq!(rows[6].id, opaque("wake:wake-q1"));
    assert_eq!(rows, project(&wakes, &crew, &t3, &linked));
    let published = serde_json::to_string(&rows.iter().map(Row::to_json).collect::<Vec<_>>()).unwrap();
    for leak in ["wake-", "scheduled-task", "mcp:", "PRIVATE", "secret", "source"] { assert!(!published.contains(leak), "{leak} in {published}") }
    for r in rows.iter().map(Row::to_json) {
        assert!(r["id"].as_str().unwrap().starts_with("aw-") && r["id"].as_str().unwrap().len() == 19);
        assert_eq!((r["owner"].as_str(), r["kind"].as_str()), (Some("heimdall"), Some("work")));
        assert_eq!(r.as_object().unwrap().len(), 5 + usize::from(r.get("repeat_label").is_some()), "{r}");
    }
    // Without links, his reminders would be Heimdall's rows: the link is what keeps them his.
    assert_eq!(project(&wakes, &crew, &t3, &HashSet::new()).iter().filter(|r| r.source == "wake").count(), 4);
}

/// Only a linked item with his words is his (the Mac hides one without them), so only its wake is left out here.
#[test]
fn only_his_confirmed_linked_items_take_a_wake_out_of_heimdall_s_work() {
    let list = json!({"items": [
        {"id": "gym", "title": "Gym", "wake": "wake-gym", "yes": {"quote": "remind me about the gym"}},
        {"id": "old", "title": "Own check", "wake": "wake-own"},
        {"id": "blank", "title": "Blank words", "wake": "wake-blank", "yes": {"quote": "  "}},
        {"id": "plan", "title": "A plan", "due": T},
    ]});
    let linked = linked_wakes(list.as_object());
    assert_eq!(linked, HashSet::from(["wake-gym".to_owned()]));
    assert!(linked_wakes(None).is_empty());
}

/// Toby, 14 Dec: the 23:52 health check showed as "Scheduled work". A wake's title is the task its note opens with, from
/// a fixed list only: no word of the note reaches the island.
#[test]
fn a_wake_is_titled_by_the_task_its_note_names_from_fixed_titles_only() {
    let cases = [
        ("Health check: are the T3 workers alive? Tell Toby only if one is stuck.", "Health check"),
        ("health-check the workers", "Health check"),
        ("Check the Claude subscription quota and tell Toby when it resets.", "Quota check"),
        ("Run the weekly skill audit (skill-audit skill), then report.", "Skill audit"),
        ("Daily archive update: run vault-archive-weekly and report problems.", "Archive update"),
        ("Weekly project run for Heimdall and Arsenal.", "Weekly project run"),
        ("Read new feedback and bug reports, then file them.", "Feedback check"),
        ("Tidy the inbox by the mail rule.", "Inbox check"),
        ("Start the night pass once Toby is asleep.", "Night pass"),
        ("Follow up on the delegate_task for the TTS research.", "Task follow-up"),
        ("Remind Toby about the dentist on Friday.", "Reminder"),
        // The opening sentence decides, before a stronger word later in the note.
        ("Check the build. If it failed, also look at the quota.", "Build check"),
        // Nothing in the first sentence: the first task anywhere, then the weak status words.
        ("Toby wanted this. Look at the archive afterwards.", "Archive update"),
        ("Toby's flat; check how it went", "Status check"),
        // Whole words only: no task in "nightingale", "builder" or "emailed".
        ("Nightingale builder emailed", GENERIC_TITLE),
        ("", GENERIC_TITLE),
        ("   \n\t ", GENERIC_TITLE),
    ];
    for (note, want) in cases { assert_eq!(wake_title(note), want, "{note:?}") }
    let allowed: HashSet<&str> = WAKE_TITLES.iter().map(|(t, _)| *t).chain([STATUS_TITLE.0, GENERIC_TITLE]).collect();
    assert_eq!(allowed.len(), WAKE_TITLES.len() + 2, "titles are distinct");
    for (_, keys) in WAKE_TITLES.iter().chain([&STATUS_TITLE]) {
        for k in *keys { assert!(k.chars().all(|c| c.is_ascii_lowercase() || c == ' ' || c == '-'), "{k}") }
    }
    // Privacy: a note full of private words yields one of the fixed titles and none of its own words, even when the
    // private text sits around the keyword or is a single long word.
    let long = "x".repeat(9_000);
    let private: [&str; 5] = [
        "PRIVATE: Toby's bank PIN 4417 is in ~/secret.txt; check it",
        "health ~/Documents/diagnosis-2026.pdf Dr. Kowalska",
        "sk-ant-api03-abcdefghijklmnopqrstuvwxyz",
        &long,
        "Zdrowie: sprawdź wyniki badań Toby'ego 🩺",
    ];
    for note in private {
        let t = wake_title(note);
        assert!(allowed.contains(t), "{t}");
        // Any word the title shares with the note is one of the allowlisted keywords, never the note's own.
        let title = t.to_lowercase();
        for w in note.split(|c: char| !c.is_alphanumeric()).filter(|w| w.len() >= 4).map(str::to_lowercase) {
            let keyword = WAKE_TITLES.iter().chain([&STATUS_TITLE]).any(|(_, ks)| ks.contains(&w.as_str()));
            assert!(keyword || !title.split(' ').any(|tw| tw == w), "{w} from {note:?} in {t}");
        }
    }
    // Into the island: the wake's row carries its template title, and the published JSON holds no note text.
    let mut w = wake("wake-hc", "op-hc", "pending", T * 1000, 0);
    w.title = wake_title("Health check: ask workers about ~/secret/plan.md");
    let rows = project(&[w], &[], &[], &HashSet::new());
    assert_eq!(rows[0].title, "Health check");
    let published = serde_json::to_string(&rows[0].to_json()).unwrap();
    for leak in ["secret", "plan.md", "workers", "wake-hc"] { assert!(!published.contains(leak), "{leak} in {published}") }
}

#[test]
fn repeat_labels_and_titles_read_plainly() {
    assert_eq!(every_ms_label(0), None);
    assert_eq!(every_ms_label(86_400_000).as_deref(), Some("Daily"));
    assert_eq!(every_ms_label(604_800_000).as_deref(), Some("Weekly"));
    assert_eq!(every_ms_label(3_600_000).as_deref(), Some("Hourly"));
    assert_eq!(every_ms_label(2 * 86_400_000).as_deref(), Some("Every 2 days"));
    assert_eq!(every_ms_label(90_000).as_deref(), Some("Every 90 s"));
    assert_eq!(crew_repeat("weekly MON 09:00").as_deref(), Some("Weekly"));
    assert_eq!(crew_repeat("weekdays 08:30").as_deref(), Some("Weekdays"));
    assert_eq!(crew_repeat("every 2 h").as_deref(), Some("Every 2 h"));
    assert_eq!(crew_repeat("once 2026-12-20 10:00"), None);
    assert_eq!(crew_repeat("whenever"), None);
    assert_eq!(t3_repeat(&json!({"type": "fixed_time", "timeOfDay": "09:00", "weekdays": [0, 6]})).as_deref(), Some("Weekends"));
    assert_eq!(t3_repeat(&json!({"type": "fixed_time", "timeOfDay": "09:00", "weekdays": [3]})).as_deref(), Some("Weekly"));
    assert_eq!(t3_repeat(&json!({"type": "fixed_time", "timeOfDay": "09:00", "weekdays": [1, 3, 5]})).as_deref(), Some("3 days a week"));
    assert_eq!(t3_repeat(&json!({"type": "fixed_time", "timeOfDay": "09:00", "weekdays": null})).as_deref(), Some("Daily"));
    assert_eq!(t3_repeat(&json!({"type": "once"})), None);
    assert_eq!(safe_title(None), GENERIC_TITLE);
    assert_eq!(safe_title(Some(" a\tb\n c ")), "a b c");
    let long = safe_title(Some("word ".repeat(40).as_str()));
    assert!(long.chars().count() <= TITLE_CHARS && long.ends_with('…'), "{long}");
}

/// Never in items, never stale: a fresh list only when there is work, unchanged rows not rewritten until their stamp
/// ages, a failed refresh empties the array, and the host's start clears it.
#[test]
fn published_beside_items_renewed_and_cleared_never_stale() {
    let now = T;
    let own = [wake("wake-own", "op-1", "pending", (now + 600) * 1000, 0)];
    // No list and no work: nothing written.
    let (_d0, empty) = root();
    assert_eq!(publish(&empty, &[], &[], &[], now).unwrap(), 0);
    assert!(empty.read(LIST).is_none());
    // No list (scheduled.json absent) and work: a fresh Scheduled list with no items.
    let (_d1, fresh) = root();
    assert_eq!(publish(&fresh, &own, &[], &[], now).unwrap(), 1);
    let o = fresh.read(LIST).unwrap();
    assert_eq!((o["preset"].as_str(), o["items"].as_array().map(Vec::len)), (Some("todo"), Some(0)));
    assert_eq!((o[KEY].as_array().map(Vec::len), o[UNTIL_KEY].as_i64()), (Some(1), Some(now + TTL_S)));

    let (_d, r) = root();
    super::super::wake_items::add(&r, "wake-gym", now + 3_600, "Gym class", "remind me to leave for the gym", now).unwrap();
    let wakes = [own[0].clone(), wake("wake-gym", "op-2", "pending", (now + 3_600) * 1000, 0)];
    let items_before = plan::items(&r.read(LIST).unwrap());
    assert_eq!(publish(&r, &wakes, &[], &[], now).unwrap(), 1, "his reminder stays his item, only");
    let file = r.file(LIST);
    let written = std::fs::read(&file).unwrap();
    let o = r.read(LIST).unwrap();
    assert_eq!(plan::items(&o), items_before, "items untouched");
    assert_eq!(o[KEY][0]["title"], GENERIC_TITLE);
    // Unchanged and fresh: not rewritten (each write wakes the islands app).
    assert_eq!(publish(&r, &wakes, &[], &[], now + 10).unwrap(), 1);
    assert_eq!(std::fs::read(&file).unwrap(), written);
    // In the second half of its life the stamp is renewed.
    publish(&r, &wakes, &[], &[], now + TTL_S / 2 + 1).unwrap();
    assert_eq!(r.read(LIST).unwrap()[UNTIL_KEY].as_i64(), Some(now + TTL_S / 2 + 1 + TTL_S));
    // Every source failed (each gives nothing): the old rows go, nothing stale stays.
    assert_eq!(publish(&r, &[], &[], &[], now + 20).unwrap(), 0);
    assert_eq!(r.read(LIST).unwrap()[KEY], json!([]));
    assert_eq!(plan::items(&r.read(LIST).unwrap()), items_before);
    // A restart clears what an earlier run left, kept copy included.
    publish(&r, &wakes, &[], &[], now + 30).unwrap();
    assert!(clear(&r).unwrap());
    let o = r.read(LIST).unwrap();
    assert!(o.get(KEY).is_none() && o.get(UNTIL_KEY).is_none());
    assert_eq!(crate::goals::ops::kept(&r, LIST).unwrap().get(KEY), None);
    assert_eq!(plan::items(&o), items_before);
    assert!(!clear(&r).unwrap(), "once");
    assert!(!clear(&empty).unwrap(), "no list, nothing to clear");
}

#[test]
fn the_stores_are_read_without_notes_and_never_created() {
    use agent::wakes::{Source, Wakes, When};
    let d = tempfile::tempdir().unwrap();
    let missing = d.path().join("agent/wakes.sqlite");
    assert!(read_wakes(&missing).unwrap().is_empty() && read_crew(&d.path().join("agent/crew.sqlite")).unwrap().is_empty());
    assert!(!missing.exists() && !d.path().join("agent").exists(), "a read creates nothing");

    let path = d.path().join("wakes.sqlite");
    let db = Wakes::open(&path).unwrap();
    let (once, _) = db.schedule("a", &When::In { ms: 3_600_000 }, "private note: check ~/secret", Source::Agent).unwrap();
    let (daily, _) = db.schedule_repeating("b", &When::In { ms: 7_200_000 }, "another private note", Source::Cli, 86_400_000).unwrap();
    let rows = read_wakes(&path).unwrap();
    assert_eq!(rows.len(), 2);
    let find = |id: &str| rows.iter().find(|w| w.id == id).unwrap().clone();
    assert_eq!((find(&once.id).state.as_str(), find(&once.id).due_ms, find(&once.id).repeat_ms), ("pending", once.due_ms as i64, 0));
    assert_eq!(find(&daily.id).repeat_ms, 86_400_000);
    // Only a template title is kept from a note; one naming no task is generic.
    assert_eq!((find(&once.id).title, find(&daily.id).title), ("Status check", GENERIC_TITLE));
    let (health, _) = db.schedule("c", &When::In { ms: 600_000 }, "Health check: ask the workers about ~/secret/plan.md", Source::Agent).unwrap();
    db.cancel(&health.id).unwrap();
    let rows = read_wakes(&path).unwrap();
    assert_eq!(rows.iter().find(|w| w.id == health.id).unwrap().title, GENERIC_TITLE, "a settled wake's note is not read");

    let crew_path = d.path().join("crew.sqlite");
    drop(t3::crew::CrewStore::open(&crew_path).unwrap());
    let c = Connection::open(&crew_path).unwrap();
    c.execute_batch(
        "INSERT INTO crew(name,role,model,effort,thread,paused,retired_ms,created_ms) VALUES
           ('Library','r','m','e','mcp:lib',0,NULL,0),('Paused','r','m','e',NULL,1,NULL,0),('Gone','r','m','e',NULL,0,5,0);
         INSERT INTO schedules(name,every,message,next_ms,created_ms) VALUES
           ('Library','daily 04:15','private crew brief',1800000000000,0),('Paused','daily 05:00','x',1800000001000,0),
           ('Gone','daily 06:00','y',1800000002000,0);",
    ).unwrap();
    let crew = read_crew(&crew_path).unwrap();
    assert_eq!(crew.len(), 1, "a paused or retired crewmate's schedule does not fire: {crew:?}");
    assert_eq!((crew[0].name.as_str(), crew[0].every.as_str(), crew[0].next_ms, crew[0].thread.as_deref()), ("Library", "daily 04:15", 1_800_000_000_000, Some("mcp:lib")));
    assert!(t3_tasks(&json!({"error": "x"})).is_err());
    assert_eq!(t3_tasks(&json!({"tasks": []})).unwrap().len(), 0);
}

/// The wake notes of pending wakes, read-only and in memory only: the lab's privacy check compares, never prints.
fn pending_notes(path: &Path) -> Vec<String> {
    let Ok(Some(db)) = open_ro(path) else { return vec![] };
    let Ok(mut q) = db.prepare("SELECT message FROM wakes WHERE state='pending'") else { return vec![] };
    let notes = q.query_map([], |r| r.get::<_, String>(0)).map(|rows| rows.flatten().collect()).unwrap_or_default();
    notes
}

/// Lab (gated, read-only): the production projection over the live stores into an isolated islands folder, with
/// aggregate counts only. `HEIMDALL_LAB_ASSISTANT_WORK_OUT` (required): a new or empty folder, never the real islands
/// folder; the output is its `islands/scheduled.json`. `HEIMDALL_LAB_T3_LISTING` (optional): a file holding T3's
/// `list_scheduled_tasks({})` answer as JSON (without it the T3 source is skipped). `HEIMDALL_LAB_DATA_DIR` and
/// `HEIMDALL_LAB_ISLANDS_DIR` override the installed data and islands folders. The stores open read-only, Toby's
/// Scheduled list is read without the folder lock, and nothing is written outside the output folder.
/// `cargo test -p app --bin heimdall assistant_work::tests::lab_live_projection_read_only -- --ignored --nocapture`
#[test]
#[ignore = "lab: reads the live stores read-only; needs HEIMDALL_LAB_ASSISTANT_WORK_OUT"]
fn lab_live_projection_read_only() {
    let Some(out) = std::env::var_os("HEIMDALL_LAB_ASSISTANT_WORK_OUT").filter(|v| !v.is_empty()).map(PathBuf::from) else {
        eprintln!("lab skipped: set HEIMDALL_LAB_ASSISTANT_WORK_OUT to a new, empty folder");
        return;
    };
    let real = std::env::var_os("HEIMDALL_LAB_ISLANDS_DIR").map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").expect("HOME")).join("Library/Application Support/FloatingIslands"));
    let data = std::env::var_os("HEIMDALL_LAB_DATA_DIR").map(PathBuf::from).unwrap_or_else(heimdall_home::data_dir);
    assert!(!out.exists() || std::fs::read_dir(&out).unwrap().next().is_none(), "the lab output must be a new or empty folder");
    std::fs::create_dir_all(&out).unwrap();
    let out = std::fs::canonicalize(&out).unwrap();
    let real_c = std::fs::canonicalize(&real).unwrap_or_else(|_| real.clone());
    assert!(!out.starts_with(&real_c) && !real_c.starts_with(&out), "never inside the real islands folder");
    let (lab, live) = (Root(out.clone()), Root(real));
    let theirs = live.read(LIST);
    lab.ensure().unwrap();
    if let Some(list) = &theirs { crate::goals::ops::write_list(&lab, LIST, list).unwrap() }

    let wakes_path = data.join("agent/wakes.sqlite");
    let wakes = read_wakes(&wakes_path).expect("wake store, read-only");
    let crew = read_crew(&data.join("agent/crew.sqlite")).expect("crew store, read-only");
    let listing: Option<Value> = std::env::var_os("HEIMDALL_LAB_T3_LISTING")
        .map(|p| serde_json::from_slice(&std::fs::read(p).expect("T3 listing file")).expect("T3 listing JSON"));
    let t3 = listing.as_ref().map(|l| t3_tasks(l).expect("a tasks array")).unwrap_or_default();
    let now = super::super::tools::now_s() as i64;
    let n = publish(&lab, &wakes, &crew, &t3, now).unwrap();
    let written = lab.read(LIST).unwrap_or_default();

    let rows = project(&wakes, &crew, &t3, &linked_wakes(theirs.as_ref()));
    let mut safe: HashSet<String> = HashSet::from([GENERIC_TITLE.to_owned(), STATUS_TITLE.0.to_owned()]);
    safe.extend(WAKE_TITLES.iter().map(|(t, _)| (*t).to_owned()));
    safe.extend(crew.iter().map(|c| safe_title(Some(c.name.as_str()))));
    safe.extend(t3.iter().map(|t| safe_title(t["title"].as_str())));
    let unsafe_titles = rows.iter().filter(|r| !safe.contains(&r.title)).count();
    let shown = rows.iter().map(|r| r.title.as_str()).collect::<Vec<_>>().join("\n");
    let probe = |text: &str| -> Option<String> { let p: String = text.trim().chars().take(24).collect(); (p.chars().count() >= 12).then_some(p) };
    let note_leaks = pending_notes(&wakes_path).iter().filter_map(|m| probe(m.as_str())).filter(|p| shown.contains(p.as_str())).count();
    let prompt_leaks = t3.iter()
        .filter_map(|t| Some((probe(t["prompt"].as_str()?)?, safe_title(t["title"].as_str()))))
        .filter(|(p, title)| shown.contains(p.as_str()) && !title.contains(p.as_str()))
        .count();
    let by = |s: &str| rows.iter().filter(|r| r.source == s).count();
    let pending = wakes.iter().filter(|w| w.state == "pending").count();
    let items_untouched = theirs.as_ref().map(plan::items).unwrap_or_default() == plan::items(&written);
    eprintln!("{}", json!({
        "sources": {"wakes_pending": pending, "crew_schedules": crew.len(), "t3_read": listing.is_some(), "t3_total": t3.len(),
                    "t3_enabled": t3.iter().filter(|t| t["enabled"] == true).count()},
        "rows": {"total": n, "wake": by("wake"), "wakes_left_out_as_his_items": pending - by("wake"), "crew": by("crew"), "t3": by("t3"),
                 "repeating": rows.iter().filter(|r| r.repeat_label.is_some()).count(),
                 "generic_title": rows.iter().filter(|r| r.title == GENERIC_TITLE).count(),
                 "past_due": rows.iter().filter(|r| r.due < now).count()},
        "items_untouched": items_untouched,
        "privacy": {"titles_not_from_a_safe_source": unsafe_titles, "wake_note_leaks": note_leaks, "t3_prompt_leaks": prompt_leaks},
        "until": written.get(UNTIL_KEY),
        "output": out.join("islands/scheduled.json"),
    }));
    assert_eq!((n, unsafe_titles, note_leaks, prompt_leaks), (rows.len(), 0, 0, 0));
    assert!(items_untouched);
    assert_eq!(written.get(KEY).and_then(Value::as_array).map_or(0, Vec::len), n);
}
