//! ---- t3native (relay-only) ---- The relay-only agent's harness engine on each pass (`t3::harness`, the harness lane): every `PASS` the relay
//! thread acting as the agent and every active crewmate thread get one `Harness::step`, which detects a failed run, a
//! usage limit or T3 closed and moves the thread in place through T3 (another Claude account, then Codex or Grok),
//! checks the move and undoes a bad one. Its live-work check is the app's own background-work guard
//! (`Workers::live_work`: a move never kills a thread's sub-agents or background commands), its records go to the
//! journal (`t3::harness::Journal::append` → crates/journal), and what it must say reaches the user as an island line.
//! While it runs, the relay's own failover in `emergency.rs` stands aside (`owns_relay`): one owner of a relay's
//! trouble; a run it starts on the relay goes back to the relay's controller, which follows it and speaks its answer
//! (`hand_back`). A crewmate's plain failure is the crew's to resume; the engine moves crew threads on usage limits. Started by the supervisor beside the other passes, never in a lab run or the test build; only `relay-only`
//! builds (Heimdall T3, the public edition from 0.2) compile it.
#![cfg_attr(test, allow(dead_code))]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use t3::harness::{ClientPort, Harness, Outcome, Role, Started};

/// How often each thread is looked at (a failed run waits at most this long; a check within `CHECK_MS`).
pub const PASS: Duration = Duration::from_secs(30);
/// The quota reading is believed this long (the relay's choice reads at most every 5 minutes,
/// `pipeline::background_fallback`); it is read only when a decision needs it (integration review 21 Nov, F22).
pub const QUOTA_TTL: Duration = Duration::from_secs(300);

/// Engines started and not yet ended (integration review 21 Nov, F15): `owns_relay` holds while any is alive, and a
/// panic still counts it out (`Alive`'s drop).
static ALIVE: AtomicUsize = AtomicUsize::new(0);
/// Held by the engine that acts: an agent restart's new engine waits until the old one has finished its step, so two
/// never act on one failed run or write `harness/state.json` over each other.
static ACTING: Mutex<()> = Mutex::new(());

// ---- night1126 crew-switchover (bug note 2026-11-24T08-09-51) ----
/// At 07:59:25 on 24 Nov the relay's run failed on claude_code_2's weekly limit; the engine moved it at 08:00:15, 50 s
/// later, because a pass waits `PASS` after stepping every thread, and the user had already picked the account himself at
/// 07:59:46. The emergency controller sees a relay failure the moment it lands and wakes the pass (`wake`).
static WAKE: std::sync::LazyLock<tokio::sync::Notify> = std::sync::LazyLock::new(tokio::sync::Notify::new);
/// Starts the engine's next pass now instead of after `PASS` (one stored wake when no pass is waiting).
pub(crate) fn wake() { WAKE.notify_one(); }
// ---- end night1126 crew-switchover ----

// ---- night1130 relay-switch (bug note 2026-11-30T07-24-00 item 4) ----
/// The relay waits for a check-in (a move waits for its check, or its outage is open), as the last pass saw it.
static CHECKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// After a Heimdall tool call answers, the MCP proxy writes its client record (`emergency/client.json`) once the
/// answer is back: the pass looks at once and again after these, so the check sees it.
const CHECK_IN_LOOKS: [Duration; 2] = [Duration::from_millis(300), Duration::from_millis(1_500)];
/// A Heimdall tool call of the relay answered (`emergency::Own::record`). While a check-in is awaited the engine's pass
/// starts now, not at its next `PASS`: on 30 Nov the check-in at 06:57:58 was seen at 06:58:19, 21 s later.
pub(crate) fn tool_answered() -> bool {
    if !CHECKING.load(Ordering::Acquire) { return false; }
    wake();
    let _ = std::thread::Builder::new().name("check-in-look".into()).spawn(|| for d in CHECK_IN_LOOKS { std::thread::sleep(d); wake(); });
    true
}
// ---- end night1130 relay-switch ----

/// Whether the harness engine looks after the relay now (the emergency failover then stands aside).
pub(crate) fn owns_relay() -> bool {
    ALIVE.load(Ordering::Acquire) > 0
}

/// Counts one engine alive from its spawn to its end, a panic included.
pub(crate) struct Alive;
impl Alive {
    pub(crate) fn new() -> Alive { ALIVE.fetch_add(1, Ordering::AcqRel); Alive }
}
impl Drop for Alive {
    fn drop(&mut self) { ALIVE.fetch_sub(1, Ordering::AcqRel); }
}

/// The threads one pass steps: the relay acting as the agent, then each active crewmate's thread, then any other thread
/// with a move asked for (a task asked to follow a dead sign-in; bug note 2026-11-22T13-30-45).
pub(crate) fn threads(relay: Option<String>, crew: &[t3::crew::Mate], asked: &[String]) -> Vec<(String, Role)> {
    let mut out: Vec<(String, Role)> = relay.into_iter().map(|t| (t, Role::Relay)).collect();
    for m in crew.iter().filter(|m| m.retired_ms.is_none()) {
        if let Some(t) = &m.thread {
            if !out.iter().any(|(o, _)| o == t) {
                out.push((t.clone(), Role::Crew));
            }
        }
    }
    for t in asked {
        if !out.iter().any(|(o, _)| o == t) {
            out.push((t.clone(), Role::Crew));
        }
    }
    out
}

/// What a step's outcome says to the user (an island line), if anything.
pub(crate) fn said(outcome: &Outcome) -> Option<String> {
    match outcome {
        Outcome::Reopened(s) | Outcome::Unreachable(s) | Outcome::MovedBack(s) | Outcome::TellOwner(s) => Some(s.clone()),
        // A dead sign-in's followers are logged and journaled (`t3::harness::evacuate`).
        Outcome::Switched { .. } | Outcome::Retried | Outcome::Verified { .. } | Outcome::SignedOut { .. } => None,
    }
}

/// Whether the pass should stop now: the agent runtime stopped (its stop was set, or its sender is gone).
fn stopped(stop: &tokio::sync::watch::Receiver<bool>) -> bool {
    *stop.borrow() || stop.has_changed().is_err()
}

/// The runs a step started on the relay go back to the relay's controller, which follows each to its end and speaks
/// its answer like any relay reply (integration review 21 Nov, F03); a crewmate's are the crew's.
pub(crate) fn hand_back(emergency: &crate::emergency::Emergency, started: Vec<Started>) {
    for s in started.into_iter().filter(|s| s.role == Role::Relay) {
        emergency.follow_moved(s.thread, s.run, s.after, s.on.instance, s.on.model);
    }
}

/// Starts the pass on its own thread; it ends when `stop` changes (the agent runtime stops).
pub(crate) fn spawn_live(data: &Path, workers: Arc<t3::workers::Workers>, emergency: Arc<crate::emergency::Emergency>, ui: Option<ui::Ui>, stop: tokio::sync::watch::Receiver<bool>) {
    let data = data.to_path_buf();
    let alive = Alive::new();
    let spawned = std::thread::Builder::new().name("harness-pass".into()).spawn(move || {
        let _alive = alive;
        let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(rt) => rt,
            Err(e) => return eprintln!("harness: not started: {e:#}"),
        };
        let _acting = ACTING.lock().unwrap_or_else(|e| e.into_inner());
        if stopped(&stop) { return; }
        rt.block_on(run(data, workers, emergency, ui, stop));
    });
    if let Err(e) = spawned {
        eprintln!("harness: not started: {e:#}");
    }
}

/// Ends a task with its owner.
struct Abort(tokio::task::JoinHandle<()>);
impl Drop for Abort { fn drop(&mut self) { self.0.abort(); } }

async fn run(data: PathBuf, workers: Arc<t3::workers::Workers>, emergency: Arc<crate::emergency::Emergency>, ui: Option<ui::Ui>, mut stop: tokio::sync::watch::Receiver<bool>) {
    let mut harness = Harness::open(&data);
    // Bug note 2026-11-29T07-16-27: the app asks where the relay goes, and warns before an account runs out.
    harness.ask_relay();
    let warner = emergency.clone();
    let _watch = Abort(tokio::spawn(crate::account_watch::watch(data.clone(), move |id, text| warner.warn(id, text))));
    // ---- night1201 network (bug note 2026-11-30T16-06-00) ---- one reachability watcher per provider (`agent::net`;
    // review 1201 #1: each provider's own host), and every change one sees starts the next pass at once: the relay
    // goes on within seconds of its provider's host answering. Each watcher stays idle until a call fails as a drop.
    // ---- fix1203 net ---- one reader of the Mac's own link (configd), every watcher following it: no name is resolved
    // while the Mac is offline (bug note 2026-12-03T18-42-22).
    let _mac = Abort(tokio::spawn(async { agent::net::watch_mac(&agent::net::SystemPath).await }));
    let _nets: Vec<Abort> = agent::net::Provider::ALL.into_iter().flat_map(|p| {
        let net = agent::net::of(p);
        [Abort(tokio::spawn(async move { net.watch(agent::net::mac().subscribe(), &agent::net::TcpProbe, &agent::clock::SystemClock).await })),
         Abort(tokio::spawn(async move {
            let mut changes = net.subscribe();
            while changes.changed().await.is_ok() {
                let state = *changes.borrow_and_update();
                crate::background_gate::network_changed(state);
                wake();
            }
        }))]
    }).collect();
    let user_home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let crew_db = data.join("agent/crew.sqlite");
    let mut store: Option<t3::crew::CrewStore> = None;
    let read_quota = || crate::background_fallback::quota_board().and_then(|board| board.fresh(QUOTA_TTL, Duration::from_secs(5))).unwrap_or_default();
    loop {
        if store.is_none() && crew_db.exists() {
            store = t3::crew::CrewStore::open(&crew_db).ok();
        }
        // ---- night1130 review 1130 #3 ---- the relay hopped to another app off a dead account: everyone on it follows.
        for (dead, to, why) in t3::harness::take_follows() {
            let mut port = ClientPort::new(&workers.client, data.clone(), &user_home);
            port.workers = Some(workers.as_ref());
            if let Err(e) = harness.follow(&port, &dead, &to, &why, &read_quota(), agent::now_ms()).await { eprintln!("harness: the crew on {dead} did not follow the relay: {e:#}"); }
        }
        let crew = store.as_ref().and_then(|s| s.all(false).ok()).unwrap_or_default();
        let todo = threads(emergency.covering_thread(), &crew, &t3::harness::asked_threads());
        if !todo.is_empty() {
            let mut port = ClientPort::new(&workers.client, data.clone(), &user_home);
            port.workers = Some(workers.as_ref());
            for (thread, role) in todo {
                // Nothing more once the runtime stopped, and the relay only while it is still the one acting.
                if stopped(&stop) { return; }
                if role == Role::Relay && emergency.covering_thread().as_deref() != Some(thread.as_str()) { continue; }
                let result = harness.step_reading(&port, &thread, role, &read_quota, agent::now_ms()).await;
                hand_back(&emergency, harness.take_started());
                // After the runs it started: they take over their failed run's input first.
                if role == Role::Relay {
                    emergency.relay_down(thread.clone(), harness.relay_down(&thread));
                    // ---- night1201 network ---- the relay's wait for the network, after every pass.
                    emergency.relay_net(thread.clone(), harness.net_hold(&thread));
                    // night1130 relay-switch: a check-in is looked for at once while one is awaited.
                    CHECKING.store(harness.checking(&thread), Ordering::Release);
                }
                match result {
                    Ok(outcomes) => for o in outcomes {
                        eprintln!("harness: {thread}: {o:?}");
                        if let (Some(line), Some(ui)) = (said(&o), ui) {
                            let update = ui::UiUpdate::AgentNotice(ui::agent_notice::AgentNotice::line(format!("harness:{thread}:{}", agent::now_ms()), line, ui::agent_notice::NoticeKind::Warning));
                            crate::diagnostics::journal_shown(&update);
                            ui.send(update);
                        }
                    },
                    Err(e) => eprintln!("harness: {thread}: the pass failed: {e:#}"),
                }
            }
        }
        tokio::select! {
            _ = stop.changed() => return,
            _ = tokio::time::sleep(PASS) => {}
            // night1126 crew-switchover: a relay failure starts the next pass at once.
            _ = WAKE.notified() => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mate(name: &str, thread: Option<&str>, retired: bool) -> t3::crew::Mate {
        t3::crew::Mate { name: name.into(), thread: thread.map(str::to_owned), retired_ms: retired.then_some(1), ..Default::default() }
    }

    #[test]
    fn a_pass_steps_the_relay_then_each_active_crewmate_once() {
        let crew = [mate("a", Some("t-a"), false), mate("b", None, false), mate("c", Some("t-c"), true), mate("d", Some("relay"), false)];
        assert_eq!(threads(Some("relay".into()), &crew, &[]), vec![("relay".to_string(), Role::Relay), ("t-a".to_string(), Role::Crew)]);
        assert_eq!(threads(None, &[], &[]), vec![]);
        // Bug note 2026-11-22T13-30-45: a task asked to follow a dead sign-in is stepped too, once.
        let asked = ["t-task".to_string(), "t-a".to_string()];
        assert_eq!(threads(Some("relay".into()), &crew, &asked), vec![("relay".to_string(), Role::Relay), ("t-a".to_string(), Role::Crew), ("t-task".to_string(), Role::Crew)]);
    }

    #[test]
    fn only_lines_meant_for_owner_are_said() {
        assert_eq!(said(&Outcome::TellOwner("No account is left".into())), Some("No account is left".into()));
        assert_eq!(said(&Outcome::Retried), None);
        assert_eq!(said(&Outcome::Verified { to: t3::harness::Selection { instance: "codex".into(), model: "m".into() }, client: None }), None);
    }

    #[test]
    fn the_relay_stays_owned_while_any_engine_lives_and_a_panic_lets_go() {
        // Integration review 21 Nov (F15): an agent restart's old engine ending cleared the flag while the new one ran,
        // and a panic left it set for good.
        assert!(!owns_relay());
        let old = Alive::new();
        let new = Alive::new();
        drop(old);
        assert!(owns_relay(), "the new engine still owns the relay");
        drop(new);
        assert!(!owns_relay());
        let r = std::panic::catch_unwind(|| { let _a = Alive::new(); panic!("a step panicked"); });
        assert!(r.is_err());
        assert!(!owns_relay(), "a panicking engine lets the relay go");
    }

    /// Bug note 2026-11-24T08-09-51: a relay failure wakes the engine's pass at once, even when it lands while no
    /// pass waits (the wake is kept for the next wait).
    #[test]
    fn a_relay_failure_wakes_the_engine_at_once() {
        let _one = WAKE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        wake();
        let woke = rt.block_on(async { tokio::time::timeout(Duration::from_millis(200), WAKE.notified()).await.is_ok() });
        assert!(woke, "the stored wake starts the pass without waiting PASS");
        let idle = rt.block_on(async { tokio::time::timeout(Duration::from_millis(50), WAKE.notified()).await.is_ok() });
        assert!(!idle, "no wake, no early pass");
    }

    /// The tests of the one process-wide wake run one at a time.
    static WAKE_TESTS: Mutex<()> = Mutex::new(());
    /// Bug note 2026-11-30T07-24-00 item 4: while the relay waits for its check-in, a Heimdall tool call wakes the pass
    /// at once (and looks again once the proxy has written its record); otherwise a call wakes nothing.
    #[test]
    fn a_check_in_wakes_the_engine_at_once_only_while_one_is_awaited() {
        let _one = WAKE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        // Any wake an earlier test stored is used up first.
        let _ = rt.block_on(async { tokio::time::timeout(Duration::from_millis(20), WAKE.notified()).await });
        CHECKING.store(false, Ordering::Release);
        assert!(!tool_answered());
        let idle = rt.block_on(async { tokio::time::timeout(Duration::from_millis(50), WAKE.notified()).await.is_ok() });
        assert!(!idle, "no check-in awaited: no early pass");
        CHECKING.store(true, Ordering::Release);
        assert!(tool_answered());
        let now = rt.block_on(async { tokio::time::timeout(Duration::from_millis(100), WAKE.notified()).await.is_ok() });
        assert!(now, "the pass starts at once");
        let again = rt.block_on(async { tokio::time::timeout(Duration::from_millis(1_000), WAKE.notified()).await.is_ok() });
        assert!(again, "and looks again once the proxy wrote its record");
        CHECKING.store(false, Ordering::Release);
        let _ = rt.block_on(async { tokio::time::timeout(Duration::from_millis(1_700), async { loop { WAKE.notified().await } }).await });
    }

    #[test]
    fn a_stopped_runtime_is_seen_whether_it_said_stop_or_went_away() {
        let (tx, rx) = tokio::sync::watch::channel(false);
        assert!(!stopped(&rx));
        tx.send(true).unwrap();
        assert!(stopped(&rx));
        let (tx, rx) = tokio::sync::watch::channel(false);
        drop(tx);
        assert!(stopped(&rx));
    }
}
