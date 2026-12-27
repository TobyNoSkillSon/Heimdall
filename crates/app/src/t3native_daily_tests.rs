use super::*;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Review 21 Nov (1): the hook is taken at once when nobody else runs, given up while the installed Heimdall is
/// back, and taken again only after it has been gone for several checks in a row (a quick restart hands nothing).
#[test]
fn the_hook_watcher_takes_yields_and_takes_back_after_quiet_checks() {
    let mut w = Watch::default();
    assert_eq!(w.step(None), Step::Take, "nobody else at start: at once");
    assert_eq!(w.step(None), Step::Stay);
    assert_eq!(w.step(Some("Heimdall")), Step::Yield("Heimdall"));
    assert_eq!(w.step(Some("Heimdall")), Step::Stay);
    assert_eq!(w.step(None), Step::Stay, "one gap is a restart, not a quit");
    assert_eq!(w.step(Some("Heimdall")), Step::Stay);
    for _ in 1..QUIET_CHECKS { assert_eq!(w.step(None), Step::Stay); }
    assert_eq!(w.step(None), Step::Take, "gone for QUIET_CHECKS checks in a row");
    let mut late = Watch::default();
    assert_eq!(late.step(Some(UNKNOWN)), Step::Stay, "a failed process list takes nothing");
    for _ in 1..QUIET_CHECKS { assert_eq!(late.step(None), Step::Stay); }
    assert_eq!(late.step(None), Step::Take);
}

/// Round 3 review (sol S7): a take whose write failed is not held: it is taken again at the next check.
#[test]
fn a_failed_take_is_tried_again_at_the_next_check() {
    let mut w = Watch::default();
    assert_eq!(w.step(None), Step::Take);
    w.failed();
    assert_eq!(w.step(None), Step::Take, "the next check tries again");
    assert_eq!(w.step(None), Step::Stay, "held once written");
}

static OTHER: Mutex<Option<&'static str>> = Mutex::new(None);
fn other() -> Option<&'static str> { *OTHER.lock().unwrap() }

/// Parity gap 1 (21 Nov): never two bridges. While the installed Heimdall runs the phone does not start; once it
/// has quit, it starts, once. Round 3 review (sol B8): when it comes back, Heimdall T3 lets the bridge go, and takes
/// it back after it has quit again.
#[test]
fn the_phone_starts_once_no_other_heimdall_runs_and_is_let_go_when_it_comes_back() {
    static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
    *OTHER.lock().unwrap() = Some("Heimdall");
    let (started, released, retaken) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (s, r, t) = (started.clone(), released.clone(), retaken.clone());
    watch("phone", Duration::from_millis(10), other, move || { s.fetch_add(1, Ordering::SeqCst); }, move || { r.fetch_add(1, Ordering::SeqCst); }, move || { t.fetch_add(1, Ordering::SeqCst); }, &|x| LINES.lock().unwrap().push(x));
    let wait = |n: &AtomicUsize, want: usize| {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while n.load(Ordering::SeqCst) < want && std::time::Instant::now() < deadline { std::thread::sleep(Duration::from_millis(5)); }
    };
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(started.load(Ordering::SeqCst), 0, "not while the installed Heimdall runs");
    assert!(LINES.lock().unwrap()[0].contains("Heimdall is running"), "{:?}", LINES.lock().unwrap());
    *OTHER.lock().unwrap() = None;
    wait(&started, 1);
    assert_eq!(started.load(Ordering::SeqCst), 1, "started once it quit");
    *OTHER.lock().unwrap() = Some("Heimdall");
    wait(&released, 1);
    assert_eq!((released.load(Ordering::SeqCst), retaken.load(Ordering::SeqCst)), (1, 0), "let go while it is back");
    *OTHER.lock().unwrap() = None;
    wait(&retaken, 1);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!((started.load(Ordering::SeqCst), released.load(Ordering::SeqCst), retaken.load(Ordering::SeqCst)), (1, 1, 1), "taken back, never started twice");
}

#[test]
fn the_hook_from_before_is_kept_once() {
    let t = tempfile::tempdir().unwrap();
    let settings = t.path().join("settings.json");
    let old = "'/A/Heimdall.app/Contents/MacOS/heimdall-emergency' hook permission --data-dir '/old'";
    std::fs::write(&settings, serde_json::json!({"hooks":{"PermissionRequest":[{"matcher":"*","hooks":[{"type":"command","command":old}]}]}}).to_string()).unwrap();
    let backups = t.path().join("harness-backups");
    assert!(keep_hook_before(&settings, &backups).unwrap());
    let kept: serde_json::Value = serde_json::from_slice(&std::fs::read(backups.join(HOOK_BEFORE)).unwrap()).unwrap();
    assert_eq!(kept["commands"], serde_json::json!([old]));
    std::fs::write(&settings, "{}").unwrap();
    assert!(!keep_hook_before(&settings, &backups).unwrap(), "never overwritten");
    let none = t.path().join("none");
    assert!(!keep_hook_before(&t.path().join("missing.json"), &none).unwrap() && !none.exists());
}

/// Regression: PhoneSlot's first tick when another Heimdall runs logs its name from the single probe result
/// without calling `other()` a second time.
#[test]
fn phone_first_tick_logs_from_single_probe_without_double_read() {
    let logs = Arc::new(Mutex::new(Vec::new()));
    let started = Arc::new(AtomicUsize::new(0));
    let (l, s) = (logs.clone(), started.clone());
    let mut coord = Coordinator::default();
    coord.add_phone(PhoneSlot::new(
        "phone",
        move || { s.fetch_add(1, Ordering::Relaxed); },
        || {},
        || {},
        move |line| l.lock().unwrap().push(line),
    ));

    let probes = AtomicUsize::new(0);
    let mut probe = || {
        probes.fetch_add(1, Ordering::Relaxed);
        Some("Old Heimdall")
    };
    coord.tick_all(&mut probe);
    assert_eq!(probes.load(Ordering::Relaxed), 1, "exactly one probe on first tick, not two");
    assert_eq!(started.load(Ordering::Relaxed), 0);
    let captured = logs.lock().unwrap();
    assert_eq!(captured.len(), 1);
    assert!(captured[0].contains("Old Heimdall is running and owns it"), "{:?}", *captured);
}

/// Matched counter regression: unifying phone and hook under Coordinator runs exactly 1 probe per scheduled tick
/// (halving steady-state probes vs two threads) while preserving QUIET_CHECKS thresholds, yield, retake, and hand_back.
#[test]
fn coordinator_shares_one_probe_per_tick_across_phone_and_hook_with_thresholds() {
    let phone_start = Arc::new(AtomicUsize::new(0));
    let phone_release = Arc::new(AtomicUsize::new(0));
    let phone_retake = Arc::new(AtomicUsize::new(0));
    let hook_passes = Arc::new(Mutex::new(Vec::<bool>::new()));
    let hook_hand_back = Arc::new(AtomicUsize::new(0));
    let hook_daily = Arc::new(AtomicBool::new(false));

    let (ps, pr, pt) = (phone_start.clone(), phone_release.clone(), phone_retake.clone());
    let (hp, hb, hd) = (hook_passes.clone(), hook_hand_back.clone(), hook_daily.clone());

    let mut coord = Coordinator::default();
    coord.set_hook(HookSlot::new(
        move |daily| { hp.lock().unwrap().push(daily); true },
        move || { hb.fetch_add(1, Ordering::Relaxed); },
        move |v| hd.store(v, Ordering::Relaxed),
        |_| {},
    ));
    coord.add_phone(PhoneSlot::new(
        "phone",
        move || { ps.fetch_add(1, Ordering::Relaxed); },
        move || { pr.fetch_add(1, Ordering::Relaxed); },
        move || { pt.fetch_add(1, Ordering::Relaxed); },
        |_| {},
    ));

    // Script:
    // 1. None -> both take immediately.
    // 2. None -> both stay.
    // 3. Some("Old Heimdall") -> both yield (release + hand_back).
    // 4..5. None x (QUIET_CHECKS - 1 = 2) -> below threshold, stay released.
    // 6. Some("Old Heimdall") -> resets quiet counter!
    // 7..8. None x (QUIET_CHECKS - 1 = 2) -> still below threshold.
    // 9. None (QUIET_CHECKS-th in a row) -> both take back (retake + pass(true)).
    // 10. None -> stay owned.
    let mut script: VecDeque<Option<&'static str>> = VecDeque::from([
        None,
        None,
        Some("Old Heimdall"),
        None,
        None,
        Some("Old Heimdall"),
        None,
        None,
        None,
        None,
    ]);
    let total_ticks = script.len();
    let probes = AtomicUsize::new(0);
    let mut probe = || {
        probes.fetch_add(1, Ordering::Relaxed);
        script.pop_front().unwrap()
    };

    // Tick 1: immediate take.
    coord.tick_all(&mut probe);
    assert_eq!((phone_start.load(Ordering::Relaxed), phone_release.load(Ordering::Relaxed), phone_retake.load(Ordering::Relaxed)), (1, 0, 0));
    assert_eq!(*hook_passes.lock().unwrap(), vec![true]);
    assert!(hook_daily.load(Ordering::Relaxed));

    // Tick 2: stay.
    coord.tick_all(&mut probe);
    assert_eq!(*hook_passes.lock().unwrap(), vec![true]);

    // Tick 3: yield.
    coord.tick_all(&mut probe);
    assert_eq!((phone_release.load(Ordering::Relaxed), hook_hand_back.load(Ordering::Relaxed)), (1, 1));
    assert!(!hook_daily.load(Ordering::Relaxed));

    // Ticks 4..=5: 2 quiet checks (< QUIET_CHECKS = 3) -> still yielded.
    for _ in 1..QUIET_CHECKS {
        coord.tick_all(&mut probe);
        assert_eq!(phone_retake.load(Ordering::Relaxed), 0);
        assert!(!hook_daily.load(Ordering::Relaxed));
    }
    // Tick 6: interruption resets quiet count.
    coord.tick_all(&mut probe);
    assert_eq!((phone_release.load(Ordering::Relaxed), hook_hand_back.load(Ordering::Relaxed)), (1, 1));

    // Ticks 7..=8: still below QUIET_CHECKS.
    for _ in 1..QUIET_CHECKS {
        coord.tick_all(&mut probe);
        assert_eq!(phone_retake.load(Ordering::Relaxed), 0);
        assert!(!hook_daily.load(Ordering::Relaxed));
    }
    // Tick 9: hits QUIET_CHECKS -> both retake!
    coord.tick_all(&mut probe);
    assert_eq!((phone_start.load(Ordering::Relaxed), phone_release.load(Ordering::Relaxed), phone_retake.load(Ordering::Relaxed)), (1, 1, 1));
    assert_eq!(*hook_passes.lock().unwrap(), vec![true, true]);
    assert!(hook_daily.load(Ordering::Relaxed));

    // Tick 10: steady state stay.
    coord.tick_all(&mut probe);
    assert_eq!((phone_start.load(Ordering::Relaxed), phone_release.load(Ordering::Relaxed), phone_retake.load(Ordering::Relaxed)), (1, 1, 1));
    assert_eq!(*hook_passes.lock().unwrap(), vec![true, true]);

    // Exact matched counter: 10 ticks -> 10 probes total (1 per tick across both watchers, vs 20 before).
    assert_eq!(probes.load(Ordering::Relaxed), total_ticks);
}

/// Regression: registering phone shortly after hook runs `tick_pending` for phone only and never advances hook's
/// QUIET_CHECKS counter prematurely; also verifies UNKNOWN error + failed pass(true) retry isolation.
#[test]
fn coordinator_handles_late_registration_unknown_errors_and_failed_hook_writes() {
    let phone_start = Arc::new(AtomicUsize::new(0));
    let hook_passes = Arc::new(Mutex::new(Vec::<bool>::new()));
    let hook_daily = Arc::new(AtomicBool::new(false));
    let allow_write = Arc::new(AtomicBool::new(false));

    let (ps, hp, hd, aw) = (phone_start.clone(), hook_passes.clone(), hook_daily.clone(), allow_write.clone());
    let mut coord = Coordinator::default();
    coord.set_hook(HookSlot::new(
        move |daily| {
            hp.lock().unwrap().push(daily);
            !daily || aw.load(Ordering::Relaxed)
        },
        || {},
        move |v| hd.store(v, Ordering::Relaxed),
        |_| {},
    ));

    let probes = AtomicUsize::new(0);
    // Tick 0: process list read fails (UNKNOWN) -> hook runs pass(false), stays unowned.
    coord.tick_all(&mut || {
        probes.fetch_add(1, Ordering::Relaxed);
        Some(UNKNOWN)
    });
    assert_eq!(*hook_passes.lock().unwrap(), vec![false]);
    assert!(!hook_daily.load(Ordering::Relaxed));

    // Phone registers before the next scheduled tick; `tick_pending` checks phone (sees None -> starts once),
    // and MUST NOT advance hook's quiet counter!
    coord.add_phone(PhoneSlot::new(
        "phone",
        move || { ps.fetch_add(1, Ordering::Relaxed); },
        || {},
        || {},
        |_| {},
    ));
    assert!(coord.tick_pending(&mut || {
        probes.fetch_add(1, Ordering::Relaxed);
        None
    }));
    // Calling tick_pending again with no unchecked slots does 0 probes.
    assert!(!coord.tick_pending(&mut || {
        probes.fetch_add(1, Ordering::Relaxed);
        None
    }));
    assert_eq!(phone_start.load(Ordering::Relaxed), 1);
    assert_eq!(*hook_passes.lock().unwrap(), vec![false], "hook was not stepped by phone's initial check");

    // Scheduled ticks with None: hook still needs all QUIET_CHECKS ticks to take!
    for _ in 1..QUIET_CHECKS {
        coord.tick_all(&mut || {
            probes.fetch_add(1, Ordering::Relaxed);
            None
        });
        assert_eq!(*hook_passes.lock().unwrap(), vec![false]);
    }
    // QUIET_CHECKS-th tick: hook tries pass(true), which fails (`allow_write == false`), so daily resets to false.
    coord.tick_all(&mut || {
        probes.fetch_add(1, Ordering::Relaxed);
        None
    });
    assert_eq!(*hook_passes.lock().unwrap(), vec![false, true]);
    assert!(!hook_daily.load(Ordering::Relaxed), "failed write must not mark hook held");

    // Next tick with `allow_write == true`: hook retries immediately (without waiting QUIET_CHECKS again) and succeeds;
    // phone stays owned and is never started twice.
    allow_write.store(true, Ordering::Relaxed);
    coord.tick_all(&mut || {
        probes.fetch_add(1, Ordering::Relaxed);
        None
    });
    assert_eq!(*hook_passes.lock().unwrap(), vec![false, true, true]);
    assert!(hook_daily.load(Ordering::Relaxed));
    assert_eq!(phone_start.load(Ordering::Relaxed), 1);

    // 1 initial + 1 pending + QUIET_CHECKS + 1 retry = 6 probes total.
    assert_eq!(probes.load(Ordering::Relaxed), 2 + QUIET_CHECKS as usize + 1);
}

/// SharedWatcher runs both hook and phone on one background thread and wakes immediately on registration.
#[test]
fn shared_watcher_wakes_immediately_for_hook_and_phone_on_one_thread() {
    let probes = Arc::new(AtomicUsize::new(0));
    let p = probes.clone();
    let watcher = SharedWatcher::spawn("daily-test", Duration::from_secs(60), move || {
        p.fetch_add(1, Ordering::Relaxed);
        None
    });

    let hook_done = Arc::new(AtomicUsize::new(0));
    let phone_done = Arc::new(AtomicUsize::new(0));
    let (hd, pd) = (hook_done.clone(), phone_done.clone());

    watcher.register_hook(HookSlot::new(
        move |daily| {
            assert!(daily);
            hd.fetch_add(1, Ordering::SeqCst);
            true
        },
        || {},
        |_| {},
        |_| {},
    ));
    let wait = |n: &AtomicUsize| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while n.load(Ordering::SeqCst) < 1 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    wait(&hook_done);
    assert_eq!(hook_done.load(Ordering::SeqCst), 1);

    // Register phone while the watcher is sleeping on the 60 s interval: Condvar wakes it immediately.
    watcher.register_phone(PhoneSlot::new(
        "phone",
        move || { pd.fetch_add(1, Ordering::SeqCst); },
        || {},
        || {},
        |_| {},
    ));
    wait(&phone_done);
    assert_eq!(phone_done.load(Ordering::SeqCst), 1);
    assert!(probes.load(Ordering::Relaxed) <= 2, "at most one probe per initial check, no spurious wakeups");

    watcher.shutdown();
}
