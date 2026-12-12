use super::*;

const S: u64 = 1_000_000_000;

fn proc(part: &'static str, cpu_s: u64, energy_j: u64, written: u64, logical: u64, start: u64) -> Proc {
    Proc { part, counters: ProcCounters { cpu_ns: cpu_s * S, energy_nj: Some(energy_j * S), disk_written: written, logical_written: logical, idle_wakeups: 0, interrupt_wakeups: 0, start } }
}

fn threads(v: &[(u64, &str, u64)]) -> BTreeMap<u64, (String, u64)> {
    v.iter().map(|(id, n, s)| (*id, (n.to_string(), *s * S))).collect()
}

/// The 7 Dec evening's shape: the app's CPU and energy split over its threads, helpers counted as Heimdall,
/// disk writes per process, a thread that ended counted as short-lived.
#[test]
fn the_app_is_split_by_thread_and_helpers_count_as_heimdall() {
    let before = Snapshot {
        at: 0.0,
        root: 100,
        procs: [(100, proc("Listening & Decider", 1000, 2000, 10_000_000_000, 6_000_000_000, 7)), (101, proc("Search Index", 50, 100, 0, 0, 9))].into(),
        threads: threads(&[(1, "heimdall-embeddings", 300), (2, "heimdall-cold-archive", 200), (3, "heimdall-listen", 100), (4, "dying", 10)]),
        gpu: None,
    };
    let now = Snapshot {
        at: 600.0,
        root: 100,
        // App: +120 CPU s, +60 J (0.1 W), +3.6 GB physical, +2 GB logical. Worker: +60 s, +120 J.
        procs: [(100, proc("Listening & Decider", 1120, 2060, 13_600_000_000, 8_000_000_000, 7)), (101, proc("Search Index", 110, 220, 0, 0, 9))].into(),
        // embeddings +60, archive +30, listen +6; thread 4 ended; a new GCD thread named "" did 6.
        threads: threads(&[(1, "heimdall-embeddings", 360), (2, "heimdall-cold-archive", 230), (3, "heimdall-listen", 106), (5, "", 6)]),
        gpu: None,
    };
    let b = breakdown(&before, &now);
    let get = |n: &str| b.parts.iter().find(|p| p.part == n).cloned().unwrap_or_else(|| panic!("{n} in {:?}", b.parts));
    assert!((b.cpu_s() - 180.0).abs() < 1e-6, "{b:?}");
    assert!((get("Embedding prep").cpu_s - 60.0).abs() < 1e-6);
    assert!((get("Archive").cpu_s - 30.0).abs() < 1e-6);
    assert!((get("Listening").cpu_s - 6.0).abs() < 1e-6);
    assert!((get("Other threads").cpu_s - 6.0).abs() < 1e-6);
    // 120 - 102 named = 18 s in threads that ended or were not seen.
    assert!((get(SHORT_LIVED).cpu_s - 18.0).abs() < 1e-6);
    // Energy follows CPU share inside the app: embeddings 60/120 of 60 J over 600 s = 0.05 W.
    assert!((get("Embedding prep").watts.unwrap() - 0.05).abs() < 1e-9);
    assert!((get("Search Index").watts.unwrap() - 0.2).abs() < 1e-9);
    assert!((b.watts().unwrap() - 0.3).abs() < 1e-9);
    assert_eq!(b.parts[0].part, "Search Index", "largest watts first");
    // 3.6 GB in 10 min = 518.4 GB a day.
    assert_eq!(b.writes[0], Writes { part: APP_WRITES.into(), bytes: 3_600_000_000, logical: 2_000_000_000 });
    assert!((b.per_day(b.written()) - 518.4e9).abs() < 1.0);
    let line = b.line();
    assert!(line.starts_with("last 10 min: Heimdall 0.30 W 30.0% of a core, writes 518 GB/day (288 GB logical)"), "{line}");
    assert!(line.contains("parts: Search Index 0.20 W 10.0%; Embedding prep 0.05 W 10.0%;"), "{line}");
    assert!(line.ends_with("writes: Heimdall app 518 GB/day"), "{line}");
    assert!(line.len() < 700, "the log's line limit");
    let j = b.json(1);
    assert!((j["disk_gb_per_day"].as_f64().unwrap() - 518.4).abs() < 1e-6);
    assert_eq!(j["parts"].as_array().unwrap().len(), b.parts.len());
}

#[test]
fn a_reused_pid_or_thread_counts_from_zero_and_never_goes_negative() {
    let before = Snapshot {
        at: 0.0,
        root: 100,
        procs: [(100, proc("Listening & Decider", 100, 100, 0, 0, 7)), (101, proc("Search Index", 900, 900, 5, 5, 9))].into(),
        threads: threads(&[(1, "heimdall-listen", 50)]),
        gpu: None,
    };
    let now = Snapshot {
        at: 60.0,
        root: 100,
        // pid 101 is a new worker (another start): its whole 3 s are this window's.
        procs: [(100, proc("Listening & Decider", 102, 101, 0, 0, 7)), (101, proc("Search Index", 3, 2, 1, 1, 11))].into(),
        // Thread id 1 now names another thread: counted from zero. Threads read a moment after the process can run
        // ahead of it (here 3 s of named threads against 2 s of process): scaled, no negative remainder.
        threads: threads(&[(1, "heimdall-agent", 3)]),
        gpu: None,
    };
    let b = breakdown(&before, &now);
    let get = |n: &str| b.parts.iter().find(|p| p.part == n).map(|p| p.cpu_s);
    assert_eq!(get("Search Index"), Some(3.0));
    assert!((get("Agent").unwrap() - 2.0).abs() < 1e-9);
    assert_eq!(get(SHORT_LIVED), None);
    assert!(b.parts.iter().all(|p| p.cpu_s >= 0.0 && p.watts.unwrap() >= 0.0));
}

#[test]
fn gpu_time_is_shared_per_part_and_the_apps_goes_to_its_models() {
    let before = Snapshot {
        at: 0.0,
        root: 100,
        procs: [(100, proc("Listening & Decider", 0, 0, 0, 0, 1)), (101, proc("Search Index", 0, 0, 0, 0, 1))].into(),
        threads: BTreeMap::new(),
        gpu: Some([(100, 10 * S), (101, 100 * S), (999, 5 * S)].into()),
    };
    let now = Snapshot { at: 100.0, gpu: Some([(100, 12 * S), (101, 130 * S), (999, 90 * S)].into()), ..before.clone() };
    let b = breakdown(&before, &now);
    let gpu = |n: &str| b.parts.iter().find(|p| p.part == n).and_then(|p| p.gpu_pct);
    assert_eq!(gpu("Search Index"), Some(30.0));
    assert_eq!(gpu("Speech & decider models"), Some(2.0));
    assert!(b.line().contains("Search Index 0.00 W 0.0%, GPU 30%"), "{}", b.line());
    // The app's GPU total fell (a client closed and reopened): nothing, not the whole total.
    let later = Snapshot { at: 200.0, gpu: Some([(100, 1 * S), (101, 130 * S)].into()), ..before.clone() };
    let c = breakdown(&now, &later);
    assert_eq!(c.parts.iter().find(|p| p.part == "Speech & decider models").and_then(|p| p.gpu_pct), Some(0.0));
}

#[test]
fn an_idle_window_says_idle_and_none() {
    let s = Snapshot { at: 0.0, root: 1, procs: [(1, proc("Listening & Decider", 5, 5, 9, 9, 1))].into(), threads: BTreeMap::new(), gpu: None };
    let b = breakdown(&s, &Snapshot { at: 600.0, ..s.clone() });
    assert!(b.line().ends_with("parts: idle; writes: none"), "{}", b.line());
}

#[test]
fn threads_are_named_into_parts() {
    for (name, part) in [
        ("heimdall-embeddings", "Embedding prep"),
        ("heimdall-cold-archive", "Archive"),
        ("heimdall-archive-checkpoint", "Archive"),
        ("heimdall-listen", "Listening"),
        ("xn-worker-12", "Speech & decider models"),
        ("com.apple.coremedia.sharedRootQueue.47", "Screen capture"),
        ("heimdall-chat", "Chat & journal"),
        ("journal-capture", "Chat & journal"),
        ("heimdall-agent", "Agent"),
        ("harness-pass", "Agent"),
        ("islands-watch", "Islands"),
        ("main", "App & menu"),
        ("tokio-rt-worker", "Network & remote"),
        ("", "Other threads"),
    ] {
        assert_eq!(part_of_thread(name), part, "{name}");
    }
}

#[test]
fn units_are_decimal_like_the_disk_counts() {
    assert_eq!(per_day_label(1.04e12), "1.0 TB");
    assert_eq!(per_day_label(38.2e9), "38 GB");
    assert_eq!(per_day_label(2.44e9), "2.4 GB");
    assert_eq!(per_day_label(4.1e8), "410 MB");
}

#[test]
fn the_jsonl_rotates_and_keeps_one_previous_file() {
    let dir = std::env::temp_dir().join(format!("heimdall-power-parts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let big = json!({"pad": "x".repeat(1 << 20)});
    for _ in 0..3 { append_jsonl(&dir, &big).unwrap(); }
    assert!(dir.join("power.jsonl.1").exists());
    assert!(std::fs::metadata(dir.join("power.jsonl")).unwrap().len() <= JSONL_LIMIT + (1 << 20) + 64);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The live reader on this test process: it reads itself, names its threads, and costs little.
#[cfg(target_os = "macos")]
#[test]
fn the_reader_reads_this_process_cheaply() {
    let me = std::process::id();
    let c = counters(me).expect("own rusage");
    assert!(c.cpu_ns > 0);
    let named = std::thread::Builder::new().name("heimdall-listen-test".into()).spawn(move || {
        let t = super::threads(me);
        t.values().any(|(n, _)| n == "heimdall-listen-test")
    }).unwrap().join().unwrap();
    assert!(named, "a named thread is read with its name");
    // Heimdall runs about 180 threads: the same here, parked, while the snapshot is timed.
    let (park, parked) = std::sync::mpsc::channel::<()>();
    let parked = std::sync::Arc::new(std::sync::Mutex::new(parked));
    let held: Vec<_> = (0..180).map(|i| {
        let parked = parked.clone();
        std::thread::Builder::new().name(format!("park-{i}")).spawn(move || { let _ = parked.lock().unwrap().recv(); }).unwrap()
    }).collect();
    let start = std::time::Instant::now();
    for _ in 0..20 { let _ = snapshot(0.0, None); }
    let each = start.elapsed() / 20;
    let threads_read = super::threads(me).len();
    eprintln!("power_parts: one snapshot {each:?} ({threads_read} threads)");
    drop(park);
    for h in held { let _ = h.join(); }
    // Every 10 minutes: 50 ms would still be under 0.01% of a core.
    assert!(each < std::time::Duration::from_millis(50), "one snapshot took {each:?}");
}
