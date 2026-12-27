//! Floating Islands in the live app (night 1022): `start` once at launch (main.rs), `binding_loop` with each agent
//! start (bridge/supervisor.rs, beside the T3 watcher), `shutdown` on the orderly quit (live_loop.rs).
//! Replays, lab modes and tests never call these.

use super::{files::Root, supervisor, watch, Class, Host};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

struct Running {
    watcher: Option<watch::Watcher>,
    /// The guarantee and proposal sweep's stop flag (`guarantee::run`).
    sweep: Arc<super::guarantee::Stop>,
    helper: Option<Arc<supervisor::Supervisor<supervisor::Native>>>,
}
static RUNNING: Mutex<Option<Running>> = Mutex::new(None);

/// The islands folder for a Heimdall data folder: `FLOATING_ISLANDS_DIR` when set; else the shared default for
/// Heimdall's default data folder; else (a lab run on its own `--data-dir`) a folder inside it, so a lab Heimdall
/// never takes over Toby's islands. Returns the folder and the `FLOATING_ISLANDS_DIR` the helper needs.
pub fn root_for(data: &Path, default_data: Option<&Path>) -> (Root, Option<PathBuf>) {
    if std::env::var_os("FLOATING_ISLANDS_DIR").is_some_and(|d| !d.is_empty()) {
        let r = Root::from_env();
        let dir = r.0.clone();
        return (r, Some(dir));
    }
    if default_data.is_some_and(|d| d == data) { return (Root::from_env(), None) }
    let dir = data.join("FloatingIslands");
    (Root(dir.clone()), Some(dir))
}

/// The edition's own islands folder, exported as `FLOATING_ISLANDS_DIR` at start (`home_change::start`) so the
/// helper, the `islands` CLI the agent runs and this process agree: the public edition keeps everything in its data
/// folder (`<data>/floating-islands`) and never shares the personal app's islands. The personal edition: None (the
/// helper's shared folder, as before).
pub fn edition_dir(public: bool, data: &Path) -> Option<PathBuf> {
    public.then(|| data.join("floating-islands"))
}

/// The line's outbox id: its class prefix and a fresh id (each click is its own notice).
pub fn notice_id(class: Class) -> String { format!("{}{}", class.prefix(), uuid::Uuid::new_v4()) }

/// Left-dock simplification (23 Dec 2026 audit): hide legacy `goals`, `settled`, and `crew` pills in place
/// without deleting any JSON/SQLite data files, and ensure `scheduled` carries the crisp `"Schedule"` title.
pub fn retire_legacy_left_dock(root: &Root) {
    for legacy in ["goals", "settled", "crew"] {
        if root.read(legacy).is_some() {
            let _ = root.patch(legacy, |o| {
                o.insert("hidden".into(), serde_json::Value::Bool(true));
                o.insert("expanded".into(), serde_json::Value::Bool(false));
            });
        }
    }
    if root.read("scheduled").is_some() {
        let _ = root.patch("scheduled", |o| {
            o.insert("title".into(), serde_json::Value::String("Schedule".into()));
            o.insert("order".into(), serde_json::json!(1));
        });
    }
}

/// Start the islands host: the watcher always (the agent's tools and Toby's clicks need it), the helper when it is
/// bundled and not switched off (`floating_islands_off`); `hidden` is Show Islands off, written before the helper starts.
pub fn start(data: &Path, helper_off: bool, hidden: bool, tools: &Arc<crate::bridge::Tools>) {
    let default = crate::settings::profile_data();
    let (root, dir) = root_for(data, default.as_deref());
    let host = Arc::new(Host::new(root.clone(), Some(data.join("islands-bindings.json"))));
    // The islands journal (17 Nov): every island state and click, kept in this data folder like the archive.
    match super::journal::Journal::in_data(data) {
        Ok(j) => host.set_journal(Some(Arc::new(j))),
        Err(e) => eprintln!("islands: journal not opened (islands run without it): {e:#}"),
    }
    let weak = Arc::downgrade(tools);
    // Report Refresh straight to its owner (`refresh`): each send asks the agent's own delivery permit.
    let gate = tools.agent_enabled.clone();
    host.refresh.set_permit(Arc::new(move || gate.permit()));
    // A thread's open request is answered on the notch card (binding.rs `card`), so the notch gets its updates.
    let notch = weak.clone();
    host.bindings.set_card_sink(Arc::new(move |update| {
        // Phone endpoint (remote_jobs.rs): the same card to the phone as the multi-question `ask`, and its close.
        crate::remote_jobs::card_update(&update);
        if let Some(tools) = notch.upgrade() { tools.send_notch(update) }
    }));
    host.set_deliver(Arc::new(move |class, text| {
        let Some(tools) = weak.upgrade() else { return super::Delivery::Unsent };
        let Ok(actions) = tools.mcp_actions.actions.as_ref() else { eprintln!("islands: not delivered (no action store)"); return super::Delivery::Unsent };
        let Ok(permit) = tools.agent_enabled.permit() else { eprintln!("islands: not delivered (Agent off)"); return super::Delivery::Unsent };
        // Like an `ask` click: into the durable outbox, then delivered at once when the agent is attached (the
        // T3 watcher's pass drains it otherwise).
        if let Err(e) = actions.enqueue(&notice_id(class), text, &permit) { eprintln!("islands: enqueue unconfirmed: {e:#}"); return super::Delivery::Uncertain }
        if let Err(e) = actions.drain(&permit) { eprintln!("islands: queued, delivery waits: {}", super::short_error(&e)) }
        super::Delivery::Queued
    }));
    if !super::install(host.clone()) { return }
    // Left-dock simplification (23 Dec 2026 audit): keep only Schedule and Today pinned on the left dock.
    // Retire Goals, Settled, and Crew pills by hiding them in place while preserving all data files untouched on disk.
    retire_legacy_left_dock(&root);
    super::visibility::set(hidden);
    // Only direct workers reach Toby (`surface`): a bound island never verified is held back before the helper's
    // first frame, while ancestry is unknown; the sync passes show again what T3 verifies.
    let held = super::surface::hold_stale(&root, &host.bindings);
    if held > 0 { eprintln!("islands: {held} island(s) of unverified threads held back until T3 places them") }
    // Show Islands on Streams, in the folder before the helper starts (it reads it at launch).
    super::streams::sync();
    // Islands Display (night 1107): the lock, in the folder before the helper starts.
    super::display::sync();
    // What waits on Toby (the guarantee line) and the two-day archive of proposals, every minute.
    let sweep = Arc::new(super::guarantee::Stop::default());
    {
        let (h, stop) = (host.clone(), sweep.clone());
        if let Err(e) = std::thread::Builder::new().name("islands-sweep".into()).spawn(move || super::guarantee::run(h, stop)) {
            eprintln!("islands: sweep not started: {e}");
        }
    }
    let watcher = match watch::Watcher::spawn(host, Arc::new(super::publish)) {
        Ok(w) => Some(w),
        Err(e) => { eprintln!("islands: watcher not started: {e:#}"); None }
    };
    let helper = if helper_off {
        eprintln!("islands: helper switched off in settings");
        None
    } else {
        match std::env::current_exe().ok().and_then(|exe| supervisor::bundled_helper(&exe)) {
            None => { eprintln!("islands: no bundled helper beside this build; not launching it"); None }
            Some(exe) => {
                let s = supervisor::Supervisor::new(supervisor::Native::new(exe, dir), root);
                let run = s.clone();
                match std::thread::Builder::new().name("islands-helper".into()).spawn(move || run.run()) {
                    Ok(_) => Some(s),
                    Err(e) => { eprintln!("islands: supervisor thread not started: {e}"); None }
                }
            }
        }
    };
    *RUNNING.lock().unwrap_or_else(|e| e.into_inner()) = Some(Running { watcher, sweep, helper });
}

/// The orderly quit: the helper is asked to quit (no relaunch) and the watcher stops.
pub fn shutdown() {
    let Some(mut r) = RUNNING.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    r.sweep.stop();
    if let Some(h) = r.helper.take() { h.quit() }
    if let Some(mut w) = r.watcher.take() { w.stop() }
}

/// The phone's `task` frame for a task the relay started that T3 verified direct (`remote_jobs::DIRECT`).
fn task_started(thread: &str, title: &str) -> serde_json::Value {
    serde_json::json!({"taskId": thread, "title": title, "state": "working", "ownership": crate::remote_jobs::DIRECT})
}

/// pins1215: the name the phone's `task` frame may carry for `thread`: the visible title of the one job island bound
/// exactly to it, as the notch proves it (`names::public_proofs`), so a pinned name shows, never the run's task title.
/// A hidden, nested, mismatched, re-used, ambiguous, stale, unavailable or missing island names nothing: "A worker".
fn shown_title(h: &super::Host, thread: &str) -> String {
    match super::names::public_proofs(&h.root, &h.bindings, &[thread.to_owned()]).remove(thread) {
        Some(super::names::NotchProof::Public(t)) => t,
        _ => crate::worker_names::UNNAMED.to_owned(),
    }
}

/// T3 confirmed `thread` a direct worker as the task started (`on_task_started`): recorded on its one exactly bound
/// island (as `binding::follow_surface` would on its next pass), so the proof can name it now. Two bindings, a padded
/// one or none: nothing recorded, and the proof stays private or absent.
fn confirm_direct(h: &super::Host, thread: &str) {
    let near: Vec<(String, super::binding::Binding)> = h.bindings.all().into_iter().filter(|(_, b)| b.thread.trim() == thread.trim()).collect();
    if let [(id, b)] = near.as_slice() {
        if b.thread == thread { h.bindings.set_direct(id, true); }
    }
}

/// The thread-binding loop for one agent start, beside the T3 watcher, restarted if it dies; ends with `stop`. Nothing when the live
/// host is not running (replays, tests).
pub fn binding_loop(workers: Arc<t3::Workers>, stop: tokio::sync::watch::Receiver<bool>) -> Option<tokio::task::JoinHandle<()>> {
    let host = super::host()?;
    // Other readers ask `islands::worker_surface` of these workers from now on (`surface`).
    super::surface::set_workers(&workers);
    // Ownership answers from now on, with no island written: the phone's feed looks again (`remote_jobs`).
    crate::remote_jobs::ownership_changed();
    // Every task Heimdall starts gets its job island before the tool call returns (night 1023), when T3 confirms it
    // a worker the relay manages directly (Toby, 14 Dec 18:10: no nested job on his islands or phone). Confirmed
    // nested: nothing. Unknown: checked once more with T3; the island and the phone's frame come only on a yes.
    let h = host.clone();
    let weak = Arc::downgrade(&workers);
    workers.on_task_started(Arc::new(move |thread, title, brief| {
        let shown = |h: &Arc<super::Host>, thread: &str, title: &str, brief: &str| {
            let note = super::binding::task_island(h, thread, title, brief);
            // Phone endpoint (remote.rs): a task Heimdall started, as the phone's `task` frame, under the name its job
            // island shows (pins1215: a pinned name, never the run's task title, which on a crewmate's new run or
            // replaced body is its current errand).
            // T3's yes for this exact thread is the only direct authority read here (`Some(true)` below).
            confirm_direct(h, thread);
            crate::remote::publish("task", task_started(thread, &shown_title(h, thread)));
            note
        };
        let Some(w) = weak.upgrade() else { return None };
        match super::surface::read(w.worker_surface(thread), thread) {
            Some(true) => shown(&h, thread, title, brief),
            Some(false) => None,
            None => {
                let Ok(rt) = tokio::runtime::Handle::try_current() else {
                    eprintln!("islands: thread {thread} not confirmed a direct worker and no runtime to check it; no job island");
                    return None;
                };
                let (h, weak) = (h.clone(), weak.clone());
                let (thread, title, brief) = (thread.to_owned(), title.to_owned(), brief.to_owned());
                rt.spawn(async move {
                    let Some(w) = weak.upgrade() else { return };
                    let r = w.check_worker_surface(&thread).await;
                    drop(w);
                    match super::surface::read(r, &thread) {
                        Some(true) => { let _ = shown(&h, &thread, &title, &brief); }
                        Some(false) => {}
                        None => eprintln!("islands: thread {thread} not confirmed a direct worker; no job island"),
                    }
                });
                None
            }
        }
    }));
    // Bug note 2026-11-13T12-27-46: a task's result delivered to Heimdall starts its job island's short grace (`binding::RESULT_GRACE`)
    // and folds the completed direct worker into Today's zero-token Shipped Today feed (23 Dec 2026 audit).
    let h = host.clone();
    workers.on_result_delivered(Arc::new(move |thread| {
        let now = super::tools::now_s();
        h.bindings.told(thread, now);
        if let Some((island_id, _)) = h.bindings.all().into_iter().find(|(_, b)| b.thread == thread && b.direct == Some(true)) {
            if let Some(o) = h.root.read(&island_id) {
                let title = o.get("title").and_then(serde_json::Value::as_str).unwrap_or(&island_id).to_owned();
                let outcome = o.get("summary").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                let open = o.get("open").and_then(serde_json::Value::as_str).map(str::to_owned);
                crate::day_timeline::record_shipped_live(
                    &h.root,
                    crate::day_timeline::ShippedItem { id: thread.to_owned(), title, outcome, at: now as i64, open },
                    now as i64,
                );
            }
        }
    }));
    let passes = workers.passes();
    // Crew pill retired (23 Dec 2026 audit): T3 workers replace Crew; crew.sqlite stays untouched on disk.
    // Report Refresh straight to its owner, on these workers, from now on; requests a restart left open go again, and
    // open requests expire on the host's own timer while this binding loop runs.
    super::refresh::Refresh::start_live(&host, &workers, stop.clone());
    let src: Arc<dyn super::binding::ThreadSource> = Arc::new(super::binding::T3Source::new(workers));
    // Kept alive: a run that panics or ends is logged and started again (bug note 2026-11-07T13-12-26).
    Some(tokio::spawn(super::binding::supervise(host, src, passes, stop, super::binding::RESTART_FIRST)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// pins1215: the phone's `task` frame for a new run names the thread's job island as the notch proves it (a pinned
    /// name), never the run's task title ("Mac mic hotfix" on the phone crew's thread), and the frame keeps its shape.
    #[test]
    fn the_phone_task_frame_takes_the_islands_pinned_name() {
        let d = tempfile::tempdir().unwrap();
        let h = Host::new(Root(d.path().join("fi")), None);
        super::super::binding::task_island(&h, "mcp:phone-1", "Crew · phone", "").unwrap();
        let id = h.bindings.all().into_iter().find(|(_, b)| b.thread == "mcp:phone-1").unwrap().0;
        super::super::tools::put(&h, &serde_json::json!({"id": id, "title": "Heimdall iPhone", "pin_title": true})).unwrap();
        assert_eq!(shown_title(&h, "mcp:phone-1"), "A worker", "bound but not yet confirmed direct: unavailable");
        confirm_direct(&h, "mcp:phone-1");
        let frame = task_started("mcp:phone-1", &shown_title(&h, "mcp:phone-1"));
        assert_eq!(frame, serde_json::json!({"taskId": "mcp:phone-1", "title": "Heimdall iPhone", "state": "working",
            "ownership": crate::remote_jobs::DIRECT}), "the same frame, under the pinned name");
        assert_eq!(shown_title(&h, "mcp:none"), "A worker", "no island: never the task's own title");
        assert_eq!(shown_title(&h, "mcp:phone-1 "), "A worker", "only the exact thread");
        confirm_direct(&h, "mcp:phone-1 ");
        assert_eq!(h.bindings.all().iter().filter(|(_, b)| b.direct == Some(true)).count(), 1, "a padded id confirms nothing");
    }

    /// pins1215: a frame never carries a private island's title: hidden, held back, re-used for another thread,
    /// ambiguous (two islands or bindings), or stale (unbound, or its file gone); each falls back to "A worker".
    #[test]
    fn the_phone_task_frame_never_names_a_private_island() {
        let d = tempfile::tempdir().unwrap();
        let h = Host::new(Root(d.path().join("fi")), None);
        let put = |id: &str, v: serde_json::Value| h.root.put(id, v.as_object().unwrap()).unwrap();
        let shown = || task_started("mcp:7", &shown_title(&h, "mcp:7"))["title"].as_str().unwrap().to_owned();
        put("task-secret", serde_json::json!({"title": "Lawyer letter", "state": "running", "thread": {"id": "mcp:7"}}));
        h.bindings.bind("task-secret", "mcp:7");
        confirm_direct(&h, "mcp:7");
        assert_eq!(shown(), "Lawyer letter", "visible, exact, direct: its title");
        // Hidden, or kept hidden before the worker was confirmed.
        put("task-secret", serde_json::json!({"hidden": true}));
        assert_eq!(shown(), "A worker", "hidden");
        put("task-secret", serde_json::json!({"hidden": null, "hiddenBeforeWorker": true}));
        assert_eq!(shown(), "A worker", "held back");
        put("task-secret", serde_json::json!({"hiddenBeforeWorker": null}));
        assert_eq!(shown(), "Lawyer letter");
        // The island re-used for another thread: the old binding is no proof.
        put("task-secret", serde_json::json!({"thread": {"id": "mcp:8"}}));
        assert_eq!(shown(), "A worker", "mismatched thread");
        put("task-secret", serde_json::json!({"thread": {"id": "mcp:7"}}));
        // A second island on the thread, bound or not: ambiguous.
        put("task-other", serde_json::json!({"title": "Other job", "state": "running", "thread": {"id": "mcp:7"}}));
        assert_eq!(shown(), "A worker", "an unbound second island");
        h.bindings.bind("task-other", "mcp:7");
        confirm_direct(&h, "mcp:7");
        assert_eq!(shown(), "A worker", "two bindings: nothing confirmed, nothing named");
        assert_eq!(h.bindings.get("task-other").unwrap().direct, None);
        h.bindings.unbind("task-other");
        h.root.remove("task-other").unwrap();
        assert_eq!(shown(), "Lawyer letter");
        // Stale: the file gone while still bound, then an unbound island still following the thread.
        h.root.remove("task-secret").unwrap();
        assert_eq!(shown(), "A worker", "bound, file gone: unavailable");
        h.bindings.unbind("task-secret");
        put("task-stale", serde_json::json!({"title": "Lawyer letter", "state": "done", "thread": {"id": "mcp:7"}}));
        assert_eq!(shown(), "A worker", "an unbound stale island");
    }

    #[test]
    fn a_lab_data_folder_gets_its_own_islands_and_the_default_shares_toby_s() {
        if std::env::var_os("FLOATING_ISLANDS_DIR").is_some() { return } // the explicit folder wins; covered by Root::from_env
        let default = PathBuf::from("/Users/x/Library/Application Support/Heimdall");
        let (r, dir) = root_for(&default, Some(&default));
        assert!(r.0.ends_with("Library/Application Support/FloatingIslands"));
        assert_eq!(dir, None);
        let lab = PathBuf::from("/tmp/lab-data");
        let (r, dir) = root_for(&lab, Some(&default));
        assert_eq!(r.0, lab.join("FloatingIslands"));
        assert_eq!(dir, Some(lab.join("FloatingIslands")));
    }

    #[test]
    fn the_public_edition_keeps_its_islands_in_its_data_folder() {
        let data = PathBuf::from("/Users/ana/Notes/.heimdall");
        assert_eq!(edition_dir(true, &data), Some(data.join("floating-islands")));
        assert_eq!(edition_dir(false, &data), None);
    }

    #[test]
    fn the_task_hook_s_phone_frame_names_its_ownership() {
        let f = task_started("mcp:t1", "Map of space");
        assert_eq!(f, serde_json::json!({"taskId": "mcp:t1", "title": "Map of space", "state": "working", "ownership": "direct"}));
    }

    #[test]
    fn notice_ids_carry_their_class() {
        assert!(notice_id(Class::Answer).starts_with("islands-answer:"));
        assert!(notice_id(Class::Context).starts_with("islands-context:"));
        assert_ne!(notice_id(Class::Answer), notice_id(Class::Answer));
    }
}
