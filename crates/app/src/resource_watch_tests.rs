use super::*;
use std::collections::BTreeSet;

const MB: u64 = 1 << 20;

/// Bug note 2026-11-29T09-09-39: swap sat at 3.4 to 4.2 GB for five days and every restart warned.
#[test]
fn a_high_standing_swap_never_warns_at_start_or_while_flat() {
    let mut w = SwapWatch::default();
    let t0 = 1_800_000_000.0;
    assert_eq!(w.step(3686 * MB, t0), None, "3.6 GB at start is a level, not growth");
    for k in 1..=600 {
        // Ten hours wandering between 3.4 and 4.2 GB.
        let used = 3482 * MB + (k % 9) * 90 * MB;
        assert_eq!(w.step(used, t0 + 60.0 * k as f64), None, "minute {k}");
    }
}

#[test]
fn a_real_rise_within_the_window_warns_once_with_how_much_and_since_when() {
    let mut w = SwapWatch::default();
    let t0 = 1_800_000_000.0;
    assert_eq!(w.step(3600 * MB, t0), None);
    assert_eq!(w.step(3500 * MB, t0 + 600.0), None);
    assert_eq!(w.step(4000 * MB, t0 + 1200.0), None, "half a GB is not a warning");
    let rise = w.step(4600 * MB, t0 + 1800.0).expect("1.1 GB over the lowest reading in 30 min");
    assert_eq!((rise.from, rise.from_at, rise.to, rise.start, rise.start_at), (3500 * MB, t0 + 600.0, 4600 * MB, 3600 * MB, t0));
    // Staying there, or a little more, says nothing; the warned level is the new floor.
    assert_eq!(w.step(4700 * MB, t0 + 1860.0), None);
    // Another GB, but within the hour: silent.
    assert_eq!(w.step(5800 * MB, t0 + 2400.0), None);
    // After the hour, another GB over the floor of the window warns again.
    assert!(w.step(5900 * MB, t0 + 5500.0).is_none());
    assert!(w.step(7000 * MB, t0 + 5600.0).is_some());
}

/// Bug note 2026-12-02T03-17-44, replayed on the test clock: swap flat at 2.6 GB, then a training step fills it at
/// about 1 GB a second. Read every 5 s, the surge warns within seconds of the first 5 GB (not after 76 GB), and
/// again while it keeps growing, once a minute at most, with no hourly limit.
#[test]
fn a_surge_warns_within_seconds_and_repeats_while_it_keeps_growing() {
    let mut w = SwapWatch::default();
    let t0 = 1_800_000_000.0;
    let tick = SWAP_TICK.as_secs_f64();
    for k in 0..=360 {
        assert_eq!(w.step(2662 * MB, t0 + tick * k as f64), None, "flat at 2.6 GB");
    }
    let t1 = t0 + tick * 360.0;
    let mut warnings = vec![];
    for k in 1..=60 {
        let at = t1 + tick * k as f64;
        let used = 2662 * MB + (k as u64) * 5 * GIB / 4; // 1.25 GB per 5 s tick
        if let Some(r) = w.step(used, at) { warnings.push((k, r)); }
    }
    // First tick past 1 GB: the ordinary hourly warning. Then the surge, at +5 GB, 20 s in.
    assert_eq!(warnings[0].1.surge, 0);
    assert_eq!(warnings[0].0, 1);
    let (k, first) = warnings[1];
    assert_eq!((k, first.surge), (4, 1), "{first:?}");
    assert_eq!((first.from, first.from_at), (2662 * MB, t1), "{first:?}");
    // Repeats: one a minute while it grows (12 ticks), each from the surge's start.
    let repeats: Vec<_> = warnings[2..].iter().map(|(k, r)| (*k, r.surge, r.from)).collect();
    assert_eq!(repeats, vec![(16, 2, 2662 * MB), (28, 3, 2662 * MB), (40, 4, 2662 * MB), (52, 5, 2662 * MB)]);
    // It stops growing: silence, and the surge ends after a quiet window; a new surge warns as a first one.
    let top = 2662 * MB + 60 * 5 * GIB / 4;
    let t2 = t1 + tick * 60.0;
    // The 10 GB it grew after the fifth warning is told once the minute is up; then silence.
    let late: Vec<_> = (1..=120).filter_map(|k| w.step(top, t2 + tick * k as f64).map(|r| (k, r.surge, r.to))).collect();
    assert_eq!(late, vec![(4, 6, top)]);
    let t3 = t2 + tick * 120.0;
    assert_eq!(w.step(top + 2 * GIB, t3 + tick), None, "2 GB more within the hour of the last warning");
    let again = w.step(top + 6 * GIB, t3 + 2.0 * tick).expect("a new surge");
    assert_eq!((again.surge, again.from), (1, top));
}

#[test]
fn steady_growth_under_the_surge_rate_never_surges() {
    let mut w = SwapWatch::default();
    let t0 = 1_800_000_000.0;
    // 4 GB in every 5 minutes for an hour: the hourly warning only.
    let mut surges = 0;
    for k in 0..=720u64 {
        if w.step(3 * GIB + k * 4 * GIB / 60, t0 + 5.0 * k as f64).is_some_and(|r| r.surge > 0) { surges += 1; }
    }
    assert_eq!(surges, 0);
}

#[test]
fn the_surge_notice_names_the_largest_process_and_what_the_guard_did() {
    let t0 = 1_800_000_000.0;
    let rise = SwapRise { from: 2662 * MB, from_at: t0, to: 7 * GIB, at: t0 + 20.0, start: 2662 * MB, start_at: t0 - 3600.0, surge: 1 };
    let top = crate::swap_guard::Top { pid: 4242, name: "python3.12".into(), path: "/opt/homebrew/bin/python3.12".into(), footprint: 341 * GIB, resident: 95 * GIB, start: Some((1_800_000_000, 0)) };
    let said = crate::swap_guard::sentence(&top, &crate::swap_guard::Outcome::Paused { thread: "crew-passport".into() });
    let text = surge_notice(&rise, 30 * GIB, Some(&top), Some(&said));
    assert!(text.starts_with("Memory surge: macOS swap is growing fast: it grew by 4.4 GB in 20 s, from 2.6 GB at "), "{text}");
    assert!(text.contains("Largest process: python3.12 (pid 4242), 341.0 GB in memory, 95.0 GB of it resident."), "{text}");
    assert!(text.contains("Heimdall paused python3.12 (pid 4242) with SIGSTOP") && text.contains("kill -CONT 4242") && text.contains("kill -KILL 4242"), "{text}");
    assert_eq!(agent::notice::NoticeKind::classify("memory-swap:1796177883949", &text), agent::notice::NoticeKind::Event);
    let again = surge_notice(&SwapRise { surge: 3, ..rise }, 30 * GIB, None, None);
    assert!(again.starts_with("Memory surge, warning 3: macOS swap is still growing fast"), "{again}");
}

#[test]
fn a_slow_drift_over_hours_is_not_a_rise() {
    let mut w = SwapWatch::default();
    let t0 = 1_800_000_000.0;
    // 2 GB more over ten hours: never 1 GB within 30 min.
    for k in 0..=600u64 {
        assert_eq!(w.step(3 * GIB + k * 2 * GIB / 600, t0 + 60.0 * k as f64), None, "minute {k}");
    }
}

#[test]
fn the_swap_notice_says_how_much_since_when_and_names_heimdall_and_the_largest_processes() {
    let t0 = 1_800_000_000.0;
    let rise = SwapRise { from: 3500 * MB, from_at: t0 + 600.0, to: 4800 * MB, at: t0 + 2100.0, start: 3600 * MB, start_at: t0, surge: 0 };
    let text = swap_notice(&rise, 30 * GIB, &[("python3".into(), 24 * GIB), ("Heimdall Drama 3".into(), 23 * GIB), ("rustc".into(), 3 * GIB)]);
    let from = clock(t0 + 600.0);
    let start = clock(t0);
    assert!(text.starts_with(&format!("Memory warning: macOS swap grew by 1.3 GB in 25 min, from 3.4 GB at {from} to 4.7 GB now (3.5 GB when Heimdall started at {start}).")), "{text}");
    assert!(!text.contains("warning line"), "{text}");
    assert!(text.contains("Heimdall and its helpers hold 30.0 GB"), "{text}");
    assert!(text.contains("Largest processes now: python3 24.0 GB, Heimdall Drama 3 23.0 GB, rustc 3.0 GB."), "{text}");
    // Not a context-only id: the agent gets a turn to act on it.
    assert_eq!(agent::notice::NoticeKind::classify("memory-swap:1793026168166", &text), agent::notice::NoticeKind::Event);
}

/// ioreg's shape on this Mac (27 Oct): AppUsage before or after the creator, several clients per process,
/// clients with no usage.
const AGX: &str = r#"+-o AGXDeviceUserClient  <class AGXDeviceUserClient, id 0x1000014c7, !registered, !matched, active, busy 0, retain 5>
    {
      "AppUsage" = ()
      "IOUserClientCreator" = "pid 406, WindowServer"
    }
+-o AGXDeviceUserClient  <class AGXDeviceUserClient, id 0x1000014c8>
    {
      "AppUsage" = ({"API"="Metal","lastSubmittedTime"=314718144509458,"accumulatedGPUTime"=46002155632208},{"API"="Metal","lastSubmittedTime"=222102488176791,"accumulatedGPUTime"=35492083},{"API"="Metal","lastSubmittedTime"=0,"accumulatedGPUTime"=0})
      "IOUserClientCreator" = "pid 406, WindowServer"
    }
+-o AGXDeviceUserClient  <class AGXDeviceUserClient, id 0x1000014c9>
    {
      "IOUserClientCreator" = "pid 33954, heimdall-embeddi"
      "AppUsage" = ({"API"="Metal","lastSubmittedTime"=1,"accumulatedGPUTime"=30856549791})
    }
"#;

#[test]
fn gpu_clients_are_summed_per_process() {
    let t = parse_gpu_clients(AGX);
    assert_eq!(t[&406], ("WindowServer".to_string(), 46002155632208 + 35492083));
    assert_eq!(t[&33954], ("heimdall-embeddi".to_string(), 30856549791));
    assert_eq!(parse_utilization(r#"| "PerformanceStatistics" = {"Device Utilization %"=57,"Renderer Utilization %"=50}"#), Some(57.0));
    assert_eq!(parse_utilization("nothing"), None);
}

fn times(v: &[(u32, &str, u64)]) -> GpuTimes {
    v.iter().map(|(pid, n, ns)| (*pid, (n.to_string(), *ns))).collect()
}

#[test]
fn a_busy_window_names_heimdalls_parts_and_the_busiest_elsewhere() {
    let t0 = Instant::now();
    let s = 1_000_000_000u64;
    let mut w = GpuWindow::new(t0, times(&[(406, "WindowServer", 1000 * s), (100, "Heimdall", 10 * s), (101, "heimdall-embeddi", 50 * s), (900, "T3 Code", 0)]));
    for _ in 0..10 { w.sample(Some(57.0)); }
    let end = times(&[
        (406, "WindowServer", 1000 * s + 180 * s), // 30%
        (100, "Heimdall", 10 * s + 6 * s),        // 1%
        (101, "heimdall-embeddi", 50 * s + 24 * s), // 4%
        (102, "Heimdall Drama 3", 3 * s),         // started inside the window: 0.5%
        (900, "T3 Code", 120 * s),                // 20%
        (901, "Finder", 0),
    ]);
    let part = |pid: u32| match pid { 100 => Some("Heimdall"), 101 => Some("Search Index"), 102 => Some("Drama 3"), _ => None };
    let line = w.line(t0 + GPU_WINDOW, &end, part).unwrap();
    assert_eq!(line, "last 10 min: device 57% busy; Heimdall 5.5% of GPU time (Search Index 4.0%, Heimdall 1.0%, Drama 3 0.5%); elsewhere: WindowServer 30.0%, T3 Code 20.0%");
}

#[test]
fn a_quiet_window_says_nothing_and_a_reused_pid_counts_from_zero() {
    let t0 = Instant::now();
    let s = 1_000_000_000u64;
    let mut w = GpuWindow::new(t0, times(&[(100, "Heimdall", 10 * s)]));
    w.sample(Some(8.0));
    assert_eq!(w.line(t0 + GPU_WINDOW, &times(&[(100, "Heimdall", 11 * s)]), |_| Some("Heimdall")), None);
    // pid 100 is now another program: its whole time is this window's, under its own name.
    let mut w = GpuWindow::new(t0, times(&[(100, "Heimdall", 10 * s)]));
    w.sample(Some(40.0));
    let line = w.line(t0 + GPU_WINDOW, &times(&[(100, "ollama", 60 * s)]), |_| None).unwrap();
    assert!(line.ends_with("Heimdall 0.0% of GPU time (none); elsewhere: ollama 10.0%"), "{line}");
}

// ---- Deterministic matched counter regressions (idle reductions, thresholds, errors) ----

#[derive(Default)]
struct FakeOps {
    swap: Option<u64>,
    samples: Vec<crate::swap_guard::Sample>,
    gpu_clients: Option<GpuTimes>,
    gpu_util: Option<f64>,
    members: BTreeMap<u32, &'static str>,
    notice_ok: bool,
    // Matched counters
    swap_reads: usize,
    scan_calls: usize,
    gpu_client_reads: usize,
    gpu_util_reads: usize,
    power_snapshots: usize,
    power_breakdowns: usize,
    power_had_gpu: Vec<bool>,
    notices: Vec<(u32, String)>,
    surge_growths: Vec<u64>,
    gpu_lines: Vec<String>,
    // Optional guard test state
    crew_top: Option<crate::swap_guard::Top>,
    guard_outcomes: Vec<crate::swap_guard::Outcome>,
}

impl FakeOps {
    fn idle() -> Self {
        Self {
            swap: Some(3 * GIB),
            samples: vec![crate::swap_guard::Sample { pid: 4242, start: Some((1_700_000_000, 0)), footprint: 1 * GIB, resident: 512 * MB }],
            gpu_clients: Some(times(&[(100, "Heimdall", 10_000_000_000)])),
            gpu_util: Some(4.0),
            members: [(100, "Heimdall")].into(),
            notice_ok: true,
            ..Self::default()
        }
    }
}

struct DummyOs(crate::swap_guard::Identity);
impl crate::swap_guard::Os for DummyOs {
    fn identity(&self, _pid: u32) -> Option<crate::swap_guard::Identity> { Some(self.0.clone()) }
    fn stop(&self, _pid: u32) -> std::io::Result<()> { Ok(()) }
    fn resume(&self, _pid: u32) {}
    fn stopped(&self, _pid: u32) -> bool { false }
}

impl WatchOps for FakeOps {
    fn swap_used(&mut self) -> Option<u64> {
        self.swap_reads += 1;
        self.swap
    }
    fn scan_processes(&mut self) -> Vec<crate::swap_guard::Sample> {
        self.scan_calls += 1;
        self.samples.clone()
    }
    fn read_gpu_clients(&mut self) -> Option<GpuTimes> {
        self.gpu_client_reads += 1;
        self.gpu_clients.clone()
    }
    fn read_gpu_utilization(&mut self) -> Option<f64> {
        self.gpu_util_reads += 1;
        self.gpu_util
    }
    fn handle_surge(
        &mut self,
        rise: &SwapRise,
        _samples: &[crate::swap_guard::Sample],
        history: &crate::swap_guard::History,
        guard: &mut crate::swap_guard::Guard,
    ) -> String {
        if let Some(top) = self.crew_top.clone() {
            let growth = history.growth(&top);
            self.surge_growths.push(growth);
            let roster = crate::swap_guard::Roster {
                crew: BTreeSet::from(["crew-train".to_string()]),
                tasks: BTreeSet::new(),
                never: BTreeSet::new(),
            };
            let os = DummyOs(top.identity().unwrap());
            let outcome = guard.act(&top, &crate::swap_guard::Own::default(), &roster, Some("crew-train"), true, &os);
            self.guard_outcomes.push(outcome);
        }
        format!("surge:{}", rise.surge)
    }
    fn handle_swap_rise(&mut self, rise: &SwapRise) -> String {
        format!("rise:{}", rise.to - rise.from)
    }
    fn send_swap_notice(&mut self, rise: &SwapRise, text: String) -> bool {
        self.notices.push((rise.surge, text));
        self.notice_ok
    }
    fn power_snapshot(&mut self, elapsed: f64, gpu: Option<&GpuTimes>) -> crate::power_parts::Snapshot {
        self.power_snapshots += 1;
        self.power_had_gpu.push(gpu.is_some());
        crate::power_parts::Snapshot {
            at: elapsed,
            root: 100,
            procs: BTreeMap::new(),
            threads: BTreeMap::new(),
            gpu: gpu.map(|g| g.iter().map(|(pid, (_, ns))| (*pid, *ns)).collect()),
        }
    }
    fn record_power_breakdown(&mut self, _prev: &crate::power_parts::Snapshot, _next: &crate::power_parts::Snapshot, _epoch_s: f64) {
        self.power_breakdowns += 1;
    }
    fn gpu_members(&mut self) -> BTreeMap<u32, &'static str> {
        self.members.clone()
    }
    fn log_gpu(&mut self, line: &str) {
        self.gpu_lines.push(line.to_owned());
    }
}

/// Threshold unit test for HistoryGate: exact HISTORY_SWAP_DELTA boundary, active/idle intervals, surge override,
/// and fail-safe on unreadable swap (None).
#[test]
fn history_gate_thresholds_idle_active_surge_and_unreadable_swap() {
    let mut gate = HistoryGate::default();
    assert!(gate.should_scan(0, Some(3 * GIB), false), "initial baseline scans immediately");
    gate.note_scanned(0, Some(3 * GIB));

    // Never scans before HISTORY_EVERY (6 ticks = 30 s).
    for tick in 1..HISTORY_EVERY {
        assert!(!gate.should_scan(tick, Some(10 * GIB), true), "tick {tick}");
    }

    // Just below HISTORY_SWAP_DELTA stays idle until IDLE_HISTORY_EVERY (30 ticks = 2.5 min).
    assert!(!gate.should_scan(HISTORY_EVERY, Some(3 * GIB + HISTORY_SWAP_DELTA - 1), false));
    assert!(!gate.should_scan(IDLE_HISTORY_EVERY - 1, Some(3 * GIB + HISTORY_SWAP_DELTA - 1), false));
    assert!(gate.should_scan(IDLE_HISTORY_EVERY, Some(3 * GIB), false), "idle baseline due at 2.5 min");

    // Crossing HISTORY_SWAP_DELTA (up or down) immediately wakes active 30 s cadence.
    assert!(gate.should_scan(HISTORY_EVERY, Some(3 * GIB + HISTORY_SWAP_DELTA), false), "rise at threshold");
    assert!(gate.should_scan(HISTORY_EVERY, Some(3 * GIB - HISTORY_SWAP_DELTA), false), "drop at threshold");

    // Active surge always runs at 30 s cadence even when swap is momentarily flat.
    assert!(gate.should_scan(HISTORY_EVERY, Some(3 * GIB), true));

    // Unreadable swap (None) fails safe to active 30 s cadence.
    assert!(gate.should_scan(HISTORY_EVERY, None, false));
    gate.note_scanned(HISTORY_EVERY, None);
    assert!(!gate.should_scan(HISTORY_EVERY + HISTORY_EVERY - 1, Some(3 * GIB), false));
    assert!(gate.should_scan(HISTORY_EVERY * 2, Some(3 * GIB), false), "re-establishes baseline after None");
}

/// Matched counter regression for 1 hour idle (720 ticks at 5 s):
/// - Full-PID scans drop from 120/hr to 25 (1 startup + 24 idle = -80% idle scans)
/// - AGXDeviceUserClient reads drop from 14/hr (2 startup + 6x2) to 7 (1 startup + 6 shared = -50%)
/// - Power breakdowns (6/hr) and utilization samples (60/hr) stay exact; 0 false notices or GPU lines.
#[test]
fn one_hour_idle_run_cuts_scans_and_deduplicates_gpu_client_reads() {
    let born = Instant::now();
    let t0 = 1_800_000_000.0;
    let mut ops = FakeOps::idle();
    let mut engine = WatchEngine::new(born, t0, &mut ops);

    // Startup: 1 swap read, 1 baseline process scan, 1 shared GPU client read, 1 power snapshot.
    assert_eq!((ops.swap_reads, ops.scan_calls, ops.gpu_client_reads, ops.power_snapshots), (1, 1, 1, 1));
    assert_eq!(ops.power_had_gpu, vec![true]);

    for k in 1..=720u32 {
        let dt = Duration::from_secs(5 * k as u64);
        engine.step(born + dt, t0 + dt.as_secs_f64(), &mut ops);
    }

    assert_eq!(ops.swap_reads, 721, "swap sysctl still runs every 5 s");
    assert_eq!(ops.scan_calls, 1 + (720 / IDLE_HISTORY_EVERY) as usize, "1 startup + 24 idle scans in 1 hour");
    assert_eq!(ops.gpu_client_reads, 1 + 6, "1 startup + 6 shared 10-min reads (never 2 per boundary)");
    assert_eq!(ops.gpu_util_reads, 60, "once per minute");
    assert_eq!(ops.power_snapshots, 1 + 6);
    assert_eq!(ops.power_breakdowns, 6);
    assert!(ops.power_had_gpu.iter().all(|&ok| ok));
    assert!(ops.gpu_lines.is_empty(), "quiet GPU logs nothing");
    assert!(ops.notices.is_empty(), "flat swap sends no notices");
}

/// Matched counter regression for threshold crossings:
/// - Ordinary rise >= SWAP_GROWTH triggers swap_notice without delay
/// - Swap delta >= HISTORY_SWAP_DELTA switches to 30 s scanning and settles back to idle when flat
/// - Surge on a HISTORY_EVERY tick scans ONCE (not twice!), retains pre-surge growth attribution from the 2.5 min
///   idle baseline, stays at 30 s while in_surge(), and returns to idle once surge ends
/// - Busy GPU window emits its `gpu:` line while still sharing the single 10-min AGXDeviceUserClient read with power_parts.
#[test]
fn threshold_crossings_preserve_pressure_detection_growth_attribution_and_busy_gpu_logging() {
    let born = Instant::now();
    let t0 = 1_800_000_000.0;
    let mut ops = FakeOps::idle();
    ops.crew_top = Some(crate::swap_guard::Top {
        pid: 4242,
        name: "python3".into(),
        path: "/opt/homebrew/bin/python3".into(),
        footprint: 21 * GIB,
        resident: 12 * GIB,
        start: Some((1_700_000_000, 0)),
    });
    let mut engine = WatchEngine::new(born, t0, &mut ops);
    assert_eq!(ops.scan_calls, 1);

    // 1) 29 flat ticks (145 s, just before the 2.5 min idle baseline): 0 additional scans.
    for k in 1..=29u32 {
        let dt = Duration::from_secs(5 * k as u64);
        engine.step(born + dt, t0 + dt.as_secs_f64(), &mut ops);
    }
    assert_eq!(ops.scan_calls, 1, "still idle before tick 30");

    // 2) Sudden surge at tick 30 (150 s — exact HISTORY_EVERY & IDLE_HISTORY_EVERY boundary!):
    //    swap jumps from 3 GiB to 9 GiB (+6 GiB >= SURGE_GROWTH), crew process footprint jumps 1 GiB -> 21 GiB.
    ops.swap = Some(9 * GIB);
    ops.samples = vec![crate::swap_guard::Sample { pid: 4242, start: Some((1_700_000_000, 0)), footprint: 21 * GIB, resident: 12 * GIB }];
    let dt30 = Duration::from_secs(150);
    engine.step(born + dt30, t0 + 150.0, &mut ops);
    // Surge scanned ONCE on tick 30 (no duplicate background scan on the same boundary tick!).
    assert_eq!(ops.scan_calls, 2, "single scan on surge boundary tick");
    assert_eq!(ops.notices.len(), 1);
    assert_eq!(ops.notices[0].0, 1, "surge warning 1");
    // Pre-surge idle baseline from t=0 (150 s < 300 s SURGE_WINDOW) gave exact 20 GiB growth!
    assert_eq!(ops.surge_growths, vec![20 * GIB], "pre-surge idle baseline preserved exact growth");
    assert_eq!(ops.guard_outcomes, vec![crate::swap_guard::Outcome::Paused { thread: "crew-train".into() }]);

    // 3) While surge is active (in_surge() == true) and swap stays flat at 9 GiB: active 30 s scan cadence runs.
    for k in 31..=36u32 {
        let dt = Duration::from_secs(5 * k as u64);
        engine.step(born + dt, t0 + dt.as_secs_f64(), &mut ops);
    }
    assert_eq!(ops.scan_calls, 3, "active 30 s scan ran at tick 36 during surge");

    // 4) Run through tick 120 (10 min = 600 s) with busy GPU utilization (40%) and busy Heimdall GPU time.
    //    Cadence counts from the LAST scan: active scans every 6 ticks while in_surge() (36, 42, ... 84); the surge
    //    clears at t = 150 + 300 = 450 s (tick 90), where only 6 ticks have passed since 84 and swap is flat, so 90
    //    does not scan; the idle cadence then scans 30 ticks after the last scan, at 114 (not 120).
    ops.gpu_util = Some(40.0);
    ops.gpu_clients = Some(times(&[(100, "Heimdall", 10_000_000_000 + 60_000_000_000)]));
    let mut scan_ticks = Vec::new();
    for k in 37..=119u32 {
        let before = ops.scan_calls;
        let dt = Duration::from_secs(5 * k as u64);
        engine.step(born + dt, t0 + dt.as_secs_f64(), &mut ops);
        assert!(ops.scan_calls - before <= 1, "at most one scan per tick (tick {k})");
        if ops.scan_calls > before { scan_ticks.push(k); }
    }
    assert_eq!(scan_ticks, vec![42, 48, 54, 60, 66, 72, 78, 84, 114], "active 30 s cadence during surge, no scan at 90, idle scan 30 ticks after the last");
    assert_eq!(ops.scan_calls, 3 + 9);

    // Tick 120 (10 min): power_parts and GpuWindow share ONE AGXDeviceUserClient read and log the busy GPU line,
    // without a second scan only 6 ticks after the idle scan at 114.
    let scans_before_120 = ops.scan_calls;
    engine.step(born + Duration::from_secs(600), t0 + 600.0, &mut ops);
    assert_eq!(ops.scan_calls, scans_before_120, "no scan at tick 120: the idle scan already ran at 114");
    assert_eq!(ops.gpu_client_reads, 2, "1 startup + 1 shared 10-min read");
    assert_eq!(ops.power_breakdowns, 1);
    assert_eq!(ops.gpu_lines.len(), 1);
    assert!(ops.gpu_lines[0].contains("Heimdall 10.0% of GPU time"), "{}", ops.gpu_lines[0]);
}

/// Error-path regression:
/// - `swap_used() == None` fails safe to active 30 s scanning without breaking power/GPU cadence
/// - `read_gpu_clients() == None` at startup and at a 10-min boundary is called ONCE per due tick (never twice,
///   never every 5 s), still records power breakdowns with `gpu: None`, and recovers cleanly when readable again
/// - `read_gpu_utilization() == None` still logs busy Heimdall GPU time as `device unread`
/// - Failed notice delivery (`send_swap_notice == false`) leaves `guard` untold (blocking a second pause).
#[test]
fn errors_fail_safe_without_retry_storms_and_recover_cleanly() {
    let born = Instant::now();
    let t0 = 1_800_000_000.0;
    let mut ops = FakeOps::idle();
    ops.swap = None;
    ops.gpu_clients = None;
    ops.gpu_util = None;

    let mut engine = WatchEngine::new(born, t0, &mut ops);
    assert_eq!((ops.scan_calls, ops.gpu_client_reads, ops.power_snapshots), (1, 1, 1));
    assert_eq!(ops.power_had_gpu, vec![false], "power snapshot still recorded with gpu: None");

    // 1) Ticks 1..=12 (60 s) with swap=None and gpu_clients=None:
    //    - scan runs at ticks 6 and 12 (fail-safe 30 s active cadence -> +2 scans)
    //    - window is None so it retries read_gpu_clients ONCE at tick 12 (GPU_EVERY)
    for k in 1..=12u32 {
        let dt = Duration::from_secs(5 * k as u64);
        engine.step(born + dt, t0 + dt.as_secs_f64(), &mut ops);
    }
    assert_eq!(ops.scan_calls, 3, "fail-safe active 30 s scans when swap is unreadable");
    assert_eq!(ops.gpu_client_reads, 2, "1 startup + 1 retry at GPU_EVERY tick 12");
    assert_eq!(ops.gpu_util_reads, 0, "no util read while GpuWindow is still uninitialized");

    // 2) GPU clients recover at tick 24 (120 s) -> GpuWindow initializes; swap recovers to 3 GiB.
    ops.gpu_clients = Some(times(&[(100, "Heimdall", 0)]));
    ops.swap = Some(3 * GIB);
    for k in 13..=24u32 {
        let dt = Duration::from_secs(5 * k as u64);
        engine.step(born + dt, t0 + dt.as_secs_f64(), &mut ops);
    }
    assert_eq!(ops.gpu_client_reads, 3, "recovered window at tick 24");

    // 3) At tick 120 (600 s): power is due while gpu_clients fails again (None).
    //    power takes snapshot with gpu: None (1 read), GpuWindow (started at 120 s) is not due yet.
    ops.gpu_clients = None;
    for k in 25..=120u32 {
        let dt = Duration::from_secs(5 * k as u64);
        engine.step(born + dt, t0 + dt.as_secs_f64(), &mut ops);
    }
    assert_eq!(ops.power_breakdowns, 1);
    assert_eq!(ops.power_had_gpu, vec![false, false]);
    assert_eq!(ops.gpu_client_reads, 4, "1 shared read at tick 120");

    // 4) At tick 144 (720 s): GpuWindow (started at 120 s) is due while gpu_clients is STILL None.
    //    Calls read_gpu_clients once at tick 144, then ZERO retries on non-GPU ticks 145..=155!
    for k in 121..=144u32 {
        let dt = Duration::from_secs(5 * k as u64);
        engine.step(born + dt, t0 + dt.as_secs_f64(), &mut ops);
    }
    assert_eq!(ops.gpu_client_reads, 5, "1 attempt at tick 144 when GpuWindow became due");
    for k in 145..=155u32 {
        let dt = Duration::from_secs(5 * k as u64);
        engine.step(born + dt, t0 + dt.as_secs_f64(), &mut ops);
    }
    assert_eq!(ops.gpu_client_reads, 5, "no 5 s retry storm on persistent read_gpu_clients failure");

    // 5) Tick 156 (780 s): gpu_clients recovers with busy Heimdall time (60 s over 660 s > 5%) while gpu_util is None.
    //    Emits `device unread` GPU line!
    ops.gpu_clients = Some(times(&[(100, "Heimdall", 60_000_000_000)]));
    engine.step(born + Duration::from_secs(780), t0 + 780.0, &mut ops);
    assert_eq!(ops.gpu_client_reads, 6);
    assert_eq!(ops.gpu_lines.len(), 1);
    assert!(ops.gpu_lines[0].contains("device unread"), "{}", ops.gpu_lines[0]);

    // 6) Undelivered surge notice leaves guard untold (second surge warning cannot pause another process).
    ops.notice_ok = false;
    ops.crew_top = Some(crate::swap_guard::Top {
        pid: 4242,
        name: "python3".into(),
        path: "/opt/homebrew/bin/python3".into(),
        footprint: 20 * GIB,
        resident: 10 * GIB,
        start: Some((1_700_000_000, 0)),
    });
    ops.swap = Some(9 * GIB);
    engine.step(born + Duration::from_secs(785), t0 + 785.0, &mut ops);
    assert_eq!(ops.guard_outcomes.last(), Some(&crate::swap_guard::Outcome::Paused { thread: "crew-train".into() }));

    // Next surge repeat (+2 GiB after SURGE_REPEAT = 60 s) with a second process pid 4243: blocked by LEFT_UNTOLD!
    ops.crew_top = Some(crate::swap_guard::Top {
        pid: 4243,
        name: "python3".into(),
        path: "/opt/homebrew/bin/python3".into(),
        footprint: 25 * GIB,
        resident: 12 * GIB,
        start: Some((1_700_000_000, 1)),
    });
    ops.swap = Some(11 * GIB);
    engine.step(born + Duration::from_secs(850), t0 + 850.0, &mut ops);
    assert_eq!(ops.guard_outcomes.last(), Some(&crate::swap_guard::Outcome::Left(crate::swap_guard::LEFT_UNTOLD)));
}

/// Regression: when BOTH `power_parts` and `GpuWindow` are due on the exact same tick:
/// - after a wake-from-sleep jump onto a non-`GPU_EVERY` tick, both share the single successful read and stay in phase;
/// - if `read_gpu_clients()` fails (`None`), it is called ONCE (not twice!), and non-GPU ticks do not retry.
#[test]
fn shared_ten_minute_boundary_deduplicates_gpu_errors_and_sleep_wake() {
    let born = Instant::now();
    let t0 = 1_800_000_000.0;
    let mut ops = FakeOps::idle();
    let mut engine = WatchEngine::new(born, t0, &mut ops);
    assert_eq!(ops.gpu_client_reads, 1);

    // 1) Wake-from-sleep jump: tick 1 (not a multiple of GPU_EVERY=12) lands at +605 s with busy GPU.
    ops.gpu_clients = Some(times(&[(100, "Heimdall", 10_000_000_000 + 60_000_000_000)]));
    engine.step(born + Duration::from_secs(605), t0 + 605.0, &mut ops);
    assert_eq!(ops.gpu_client_reads, 2, "power and GpuWindow share 1 read even on non-GPU_EVERY wake tick");
    assert_eq!(ops.power_breakdowns, 1);
    assert_eq!(ops.gpu_lines.len(), 1);

    // 2) Next 10-min boundary at tick 12 (aligned GPU_EVERY tick, +1205 s) with read_gpu_clients failing (None):
    //    BOTH power and GpuWindow are due -> still calls read_gpu_clients ONCE (not twice!).
    for k in 2..=11u32 {
        let dt = Duration::from_secs(605 + 5 * (k - 1) as u64);
        engine.step(born + dt, t0 + dt.as_secs_f64(), &mut ops);
    }
    ops.gpu_clients = None;
    engine.step(born + Duration::from_secs(1205), t0 + 1205.0, &mut ops);
    assert_eq!(ops.gpu_client_reads, 3, "simultaneous power + GpuWindow due on error calls read_gpu_clients once");
    assert_eq!(ops.power_breakdowns, 2);
    assert_eq!(ops.power_had_gpu, vec![true, true, false]);

    // Non-GPU tick right after error does not retry read_gpu_clients.
    engine.step(born + Duration::from_secs(1210), t0 + 1210.0, &mut ops);
    assert_eq!(ops.gpu_client_reads, 3);
}
