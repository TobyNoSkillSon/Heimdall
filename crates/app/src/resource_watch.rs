//! Heimdall's resource watch: swap and GPU time, read on its own thread, and power and disk writes by
//! part every 10 minutes (`power_parts`, a `power:` line and `logs/power.jsonl`).
//!
//! - Swap (bug note 24 Oct 20:34: 16 GB of swap while several workers ran; bug note 2026-11-29T09-09-39: a fixed
//!   2 GiB line sat under the Mac's standing 3.4 to 4.2 GB, so every restart warned of growth nobody measured): the
//!   watch remembers swap when Heimdall started and every reading of the last `SWAP_WINDOW`. Only a real rise, at
//!   least `SWAP_GROWTH` above the lowest reading in that window, gives the main agent one notice (a wake,
//!   `NoticeKind::Event`) saying by how much, since when, and the largest processes, so it can hold or stop the heavy
//!   jobs it started. At most one an hour; the next needs another `SWAP_GROWTH` on top.
//! - Swap surges (bug note 2026-12-02T03-17-44: at about 03:15 on 2 Dec one training step of a crewmate's run asked for
//!   about 340 GB and swap went from 2.6 GB to 78.6 GB between two readings a minute apart, so the only warning came
//!   after 76 GB): swap is read every `SWAP_TICK` (5 s; a sysctl, microseconds). At least `SURGE_GROWTH` within
//!   `SURGE_WINDOW` (+5 GB in 5 min, Toby's example) is a surge: the agent is warned at once, with no hourly limit, and
//!   again for each further GB while it keeps growing (at most once a minute). The swap guard (`swap_guard`) looks at
//!   the Mac's largest processes and pauses the one a crewmate or a delegated task started that grew most (every
//!   process's footprint is read every 30 s while swap moves or surges, and every 2.5 min while swap is flat, keeping
//!   at least two pre-surge baselines inside the 5-min window); the warning names it, or the largest, with its
//!   footprint and resident size and what the guard did.
//! - GPU (bug note 26 Oct 17:00: the GPU at about 57% with nothing heavy running): the GPU time each process of
//!   Heimdall's tree used, grouped by the Memory row's parts (`ui::memory::members`: Drama 3, the Search Index's
//!   embedding worker, Speakers, the local engine, the islands, and Heimdall's own process, "Listening & Decider", which holds Parakeet, the
//!   decider, and Smart Turn together), beside the device's utilisation and the busiest other
//!   processes. One `gpu:` line per 10 minutes when the GPU was busy. Device utilisation is read in-process from IOKit
//!   (`IOAccelerator` `PerformanceStatistics`, falling back to `/usr/sbin/ioreg`); per-client `accumulatedGPUTime` is
//!   read once per 10-minute window and shared between `power_parts` and `GpuWindow`.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

const GIB: u64 = 1 << 30;
/// A rise of swap this large within `SWAP_WINDOW` warns the agent.
pub const SWAP_GROWTH: u64 = GIB;
/// The window the rise is measured over (seconds).
pub const SWAP_WINDOW: f64 = 30.0 * 60.0;
/// At most one swap warning an hour (seconds).
pub const SWAP_EVERY: f64 = 3600.0;
/// How often swap is read (bug note 2026-12-02T03-17-44: a minute let 76 GB through between two readings).
const SWAP_TICK: Duration = Duration::from_secs(5);
/// The GPU is read once a minute, every this many swap readings.
const GPU_EVERY: u32 = 12;
/// Every process's footprint is read every 30 s while swap is moving or surging (review 1203 #3).
const HISTORY_EVERY: u32 = 6;
/// Baseline process footprint scan cadence when swap is flat (2.5 min): keeps at least two pre-surge snapshots inside
/// `SURGE_WINDOW` (5 min) while cutting idle full-PID scans by 80% (2,880/day -> 576/day).
pub const IDLE_HISTORY_EVERY: u32 = 30;
/// Swap movement from the last scanned level that wakes the 30 s active scan cadence (256 MiB).
pub const HISTORY_SWAP_DELTA: u64 = 256 << 20;
/// A surge: at least this much growth within `SURGE_WINDOW` (Toby's example in the note: +5 GB in 5 minutes).
pub const SURGE_GROWTH: u64 = 5 * GIB;
pub const SURGE_WINDOW: f64 = 5.0 * 60.0;
/// While a surge lasts, a warning for each further GB of growth, at most once per this many seconds; no hourly limit.
pub const SURGE_REPEAT: f64 = 60.0;
/// The GPU line's window.
const GPU_WINDOW: Duration = Duration::from_secs(600);
/// A window is logged when the device averaged at least this, or Heimdall's processes used at least `HEIMDALL_BUSY`.
const DEVICE_BUSY: f64 = 25.0;
const HEIMDALL_BUSY: f64 = 5.0;

/// A measured rise of swap: from the lowest reading in the window (and when it was read) to now, and the reading when
/// Heimdall started. Times are epoch seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SwapRise {
    pub from: u64,
    pub from_at: f64,
    pub to: u64,
    pub at: f64,
    pub start: u64,
    pub start_at: f64,
    /// 0 for an ordinary rise; for a surge, which of its warnings this is (1 for the first).
    pub surge: u32,
}

/// A surge in progress: where it started, and the last warning (its level, time and number).
#[derive(Clone, Copy, Debug)]
struct Surge {
    from: u64,
    from_at: f64,
    warned: u64,
    warned_at: f64,
    count: u32,
}

/// Swap's growth, not its level: the reading at Heimdall's start and the readings of the last `SWAP_WINDOW`.
#[derive(Debug, Default)]
pub struct SwapWatch {
    start: Option<(f64, u64)>,
    window: std::collections::VecDeque<(f64, u64)>,
    last: Option<f64>,
    /// The readings of the last `SURGE_WINDOW`, never reset by a warning.
    recent: std::collections::VecDeque<(f64, u64)>,
    surge: Option<Surge>,
}

impl SwapWatch {
    /// Whether a swap surge is currently active.
    pub fn in_surge(&self) -> bool {
        self.surge.is_some()
    }

    /// One reading of swap in use at `now` (epoch seconds). A rise of at least `SWAP_GROWTH` over the lowest reading
    /// within `SWAP_WINDOW` warns, at most once per `SWAP_EVERY`; the warned level becomes the new floor, so a level
    /// that stays high, however high, never warns again.
    /// A surge (`SURGE_GROWTH` within `SURGE_WINDOW`) warns at once whatever the hourly limit, then again for each
    /// further GB while it keeps growing, at most once per `SURGE_REPEAT`, and stands for the hourly warning.
    pub fn step(&mut self, used: u64, now: f64) -> Option<SwapRise> {
        let start = *self.start.get_or_insert((now, used));
        self.window.retain(|(t, _)| now - t <= SWAP_WINDOW && *t <= now);
        self.window.push_back((now, used));
        self.recent.retain(|(t, _)| now - t <= SURGE_WINDOW && *t <= now);
        self.recent.push_back((now, used));
        if let Some(rise) = self.surge_step(used, now, start) {
            self.last = Some(now);
            self.window.clear();
            self.window.push_back((now, used));
            return Some(rise);
        }
        let (from_at, from) = lowest(&self.window)?;
        if used < from.saturating_add(SWAP_GROWTH) {
            return None;
        }
        if self.last.is_some_and(|t| now - t < SWAP_EVERY) {
            return None;
        }
        self.last = Some(now);
        self.window.clear();
        self.window.push_back((now, used));
        Some(SwapRise { from, from_at, to: used, at: now, start: start.1, start_at: start.0, surge: 0 })
    }

    fn surge_step(&mut self, used: u64, now: f64, start: (f64, u64)) -> Option<SwapRise> {
        let (low_at, low) = lowest(&self.recent)?;
        let growing = used >= low.saturating_add(SURGE_GROWTH);
        let rise = |from, from_at, surge| SwapRise { from, from_at, to: used, at: now, start: start.1, start_at: start.0, surge };
        match &mut self.surge {
            None if growing => {
                self.surge = Some(Surge { from: low, from_at: low_at, warned: used, warned_at: now, count: 1 });
                Some(rise(low, low_at, 1))
            }
            None => None,
            Some(s) if used >= s.warned.saturating_add(GIB) && now - s.warned_at >= SURGE_REPEAT => {
                (s.warned, s.warned_at, s.count) = (used, now, s.count + 1);
                Some(rise(s.from, s.from_at, s.count))
            }
            Some(s) => {
                // Over once a whole window passed with no surge-sized growth and no warning.
                if !growing && now - s.warned_at >= SURGE_WINDOW { self.surge = None; }
                None
            }
        }
    }
}

/// Gates full-PID `swap_guard::scan()` history snapshots: runs every `HISTORY_EVERY` (30 s) when swap moved by at
/// least `HISTORY_SWAP_DELTA`, during an active surge, or when swap cannot be read; slows to `IDLE_HISTORY_EVERY`
/// (2.5 min) while swap is flat.
#[derive(Debug, Default)]
pub struct HistoryGate {
    last_scan_tick: Option<u32>,
    last_scan_swap: Option<u64>,
}

impl HistoryGate {
    pub fn should_scan(&self, tick: u32, used: Option<u64>, in_surge: bool) -> bool {
        let Some(last_tick) = self.last_scan_tick else { return true; };
        let elapsed = tick.wrapping_sub(last_tick);
        if elapsed < HISTORY_EVERY { return false; }
        if in_surge || elapsed >= IDLE_HISTORY_EVERY { return true; }
        match (used, self.last_scan_swap) {
            (Some(now), Some(prev)) => now.abs_diff(prev) >= HISTORY_SWAP_DELTA,
            // Fail safe to active 30 s cadence when swap usage cannot be read.
            _ => true,
        }
    }

    pub fn note_scanned(&mut self, tick: u32, used: Option<u64>) {
        self.last_scan_tick = Some(tick);
        self.last_scan_swap = used;
    }
}

/// The lowest reading, and of equal ones the latest: swap flat at 2.6 GB for half an hour and then 76 GB in a minute
/// grew "in 1 min", not "in 29 min" (the 2 Dec notice said the latter, and the bug note read it as a slow climb).
fn lowest(readings: &std::collections::VecDeque<(f64, u64)>) -> Option<(f64, u64)> {
    readings.iter().copied().min_by(|a, b| a.1.cmp(&b.1).then(b.0.total_cmp(&a.0)))
}

/// "2.3 GB", Activity Monitor's units (binary, labelled GB).
fn gb(bytes: u64) -> String {
    ui::memory::memory_label(bytes)
}

/// "09:12", local time, for epoch seconds.
fn clock(t: f64) -> String {
    chrono::DateTime::from_timestamp(t as i64, 0).map(|d| d.with_timezone(&chrono::Local).format("%H:%M").to_string()).unwrap_or_default()
}

/// "40 s", "25 min", "2 h 5 min".
fn span(secs: f64) -> String {
    if secs < 59.5 { return format!("{} s", secs.round().max(1.0)); }
    let m = (secs / 60.0).round().max(1.0) as u64;
    if m < 60 { format!("{m} min") } else if m % 60 == 0 { format!("{} h", m / 60) } else { format!("{} h {} min", m / 60, m % 60) }
}

/// The agent's swap warning: how much swap grew, since when, the reading at Heimdall's start, Heimdall's own total and
/// the largest processes.
pub fn swap_notice(rise: &SwapRise, heimdall: u64, largest: &[(String, u64)]) -> String {
    let top = largest.iter().map(|(name, bytes)| format!("{name} {}", gb(*bytes))).collect::<Vec<_>>().join(", ");
    format!(
        "Memory warning: macOS swap grew by {} in {}, from {} at {} to {} now ({} when Heimdall started at {}). \
         Heimdall and its helpers hold {}. Largest processes now: {top}. \
         Growing swap means the Mac is out of memory: hold or stop heavy jobs you started (model loads, parallel builds) \
         before starting more, and tell {} if it keeps growing.",
        gb(rise.to - rise.from), span(rise.at - rise.from_at), gb(rise.from), clock(rise.from_at), gb(rise.to),
        gb(rise.start), clock(rise.start_at), gb(heimdall), agent::identity::user()
    )
}

/// The agent's surge warning: how much and how fast swap grew, the Mac's largest process (footprint and resident size)
/// and what the swap guard did with it, then Heimdall's own total.
pub fn surge_notice(rise: &SwapRise, heimdall: u64, top: Option<&crate::swap_guard::Top>, guard: Option<&str>) -> String {
    let head = if rise.surge > 1 { format!("Memory surge, warning {}: macOS swap is still growing fast", rise.surge) } else { "Memory surge: macOS swap is growing fast".into() };
    let top = top.map_or(String::new(), |t| format!(" Largest process: {} (pid {}), {} in memory, {} of it resident.", t.name, t.pid, gb(t.footprint), gb(t.resident)));
    let guard = guard.map_or(String::new(), |g| format!(" {g}"));
    format!(
        "{head}: it grew by {} in {}, from {} at {} to {} now ({} when Heimdall started at {}).{top}{guard} \
         Heimdall and its helpers hold {}. Stop or hold the heavy jobs you started now, start nothing heavy, and tell {}.",
        gb(rise.to - rise.from), span(rise.at - rise.from_at), gb(rise.from), clock(rise.from_at), gb(rise.to),
        gb(rise.start), clock(rise.start_at), gb(heimdall), agent::identity::user()
    )
}

/// Swap in use now (`sysctl vm.swapusage`).
#[cfg(target_os = "macos")]
pub fn swap_used() -> Option<u64> {
    let mut usage: libc::xsw_usage = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of::<libc::xsw_usage>();
    let code = unsafe { libc::sysctlbyname(c"vm.swapusage".as_ptr(), (&mut usage as *mut libc::xsw_usage).cast(), &mut size, std::ptr::null_mut(), 0) };
    (code == 0).then_some(usage.xsu_used)
}

/// One GPU client's process as the IORegistry names it: (pid, name), and its GPU time so far in nanoseconds.
pub type GpuTimes = BTreeMap<u32, (String, u64)>;

/// Every process's GPU time from `ioreg -r -c AGXDeviceUserClient -w0 -l`: each user client's `IOUserClientCreator`
/// ("pid 406, WindowServer") and the `accumulatedGPUTime` of its `AppUsage` entries, summed per process.
pub fn parse_gpu_clients(text: &str) -> GpuTimes {
    let mut out = GpuTimes::new();
    for block in text.split("+-o ").skip(1) {
        let Some(creator) = block.split("\"IOUserClientCreator\" = \"pid ").nth(1) else { continue };
        let Some((pid, rest)) = creator.split_once(", ") else { continue };
        let Ok(pid) = pid.trim().parse::<u32>() else { continue };
        let name = rest.split('"').next().unwrap_or("").to_string();
        let ns: u64 = block.split("\"accumulatedGPUTime\"=").skip(1)
            .filter_map(|s| s.split(|c: char| !c.is_ascii_digit()).next()?.parse::<u64>().ok())
            .sum();
        let entry = out.entry(pid).or_insert((name, 0));
        entry.1 += ns;
    }
    out
}

/// The GPU's own "Device Utilization %" from `ioreg -r -d 1 -c IOAccelerator -w0 -l`.
pub fn parse_utilization(text: &str) -> Option<f64> {
    let rest = text.split("\"Device Utilization %\"=").nth(1)?;
    rest.split(|c: char| !c.is_ascii_digit()).next()?.parse::<f64>().ok()
}

#[cfg(target_os = "macos")]
fn ioreg(args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("/usr/sbin/ioreg").args(args).stderr(std::process::Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Reads GPU "Device Utilization %" directly via IOKit (`IOAccelerator` -> `PerformanceStatistics`), avoiding the
/// once-a-minute `/usr/sbin/ioreg` subprocess; falls back to `ioreg` if IOKit yields nothing.
#[cfg(target_os = "macos")]
fn read_utilization() -> Option<f64> {
    iokit_utilization().or_else(|| {
        ioreg(&["-r", "-d", "1", "-c", "IOAccelerator", "-w0", "-l"]).and_then(|t| parse_utilization(&t))
    })
}

#[cfg(target_os = "macos")]
fn iokit_utilization() -> Option<f64> {
    use std::ffi::{c_char, c_void};
    type CF = *const c_void;
    type IoObject = u32;
    type IoIterator = u32;
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_CF_NUMBER_FLOAT64_TYPE: isize = 6;

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOServiceMatching(name: *const c_char) -> *mut c_void;
        fn IOServiceGetMatchingServices(main_port: u32, matching: CF, existing: *mut IoIterator) -> i32;
        fn IOIteratorNext(iterator: IoIterator) -> IoObject;
        fn IOObjectRelease(object: IoObject) -> i32;
        fn IORegistryEntryCreateCFProperty(entry: IoObject, key: CF, allocator: CF, options: u32) -> CF;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(cf: CF);
        fn CFGetTypeID(cf: CF) -> usize;
        fn CFDictionaryGetTypeID() -> usize;
        fn CFNumberGetTypeID() -> usize;
        fn CFStringCreateWithCString(alloc: CF, c_str: *const c_char, encoding: u32) -> CF;
        fn CFDictionaryGetValue(dict: CF, key: CF) -> CF;
        fn CFNumberGetValue(number: CF, the_type: isize, value_ptr: *mut c_void) -> u8;
    }

    unsafe {
        let matching = IOServiceMatching(c"IOAccelerator".as_ptr());
        if matching.is_null() {
            return None;
        }
        let mut iter: IoIterator = 0;
        // IOServiceGetMatchingServices consumes one reference to `matching`.
        if IOServiceGetMatchingServices(0, matching.cast(), &mut iter) != 0 || iter == 0 {
            return None;
        }
        let k_perf = CFStringCreateWithCString(std::ptr::null(), c"PerformanceStatistics".as_ptr(), K_CF_STRING_ENCODING_UTF8);
        let k_util = CFStringCreateWithCString(std::ptr::null(), c"Device Utilization %".as_ptr(), K_CF_STRING_ENCODING_UTF8);
        let mut result = None;
        if !k_perf.is_null() && !k_util.is_null() {
            loop {
                let entry = IOIteratorNext(iter);
                if entry == 0 {
                    break;
                }
                if result.is_none() {
                    let props = IORegistryEntryCreateCFProperty(entry, k_perf, std::ptr::null(), 0);
                    if !props.is_null() {
                        if CFGetTypeID(props) == CFDictionaryGetTypeID() {
                            let val = CFDictionaryGetValue(props, k_util);
                            if !val.is_null() && CFGetTypeID(val) == CFNumberGetTypeID() {
                                let mut pct = 0.0f64;
                                if CFNumberGetValue(val, K_CF_NUMBER_FLOAT64_TYPE, (&mut pct as *mut f64).cast()) != 0
                                    && pct.is_finite()
                                {
                                    result = Some(pct);
                                }
                            }
                        }
                        CFRelease(props);
                    }
                }
                IOObjectRelease(entry);
                if result.is_some() {
                    break;
                }
            }
        }
        if !k_util.is_null() {
            CFRelease(k_util);
        }
        if !k_perf.is_null() {
            CFRelease(k_perf);
        }
        IOObjectRelease(iter);
        result
    }
}

/// One window of GPU readings: the times at its start, and the device's utilisation once per tick.
#[derive(Debug)]
pub struct GpuWindow {
    started: Instant,
    start: GpuTimes,
    utilization: Vec<f64>,
}

impl GpuWindow {
    pub fn new(at: Instant, times: GpuTimes) -> Self { Self { started: at, start: times, utilization: vec![] } }

    pub fn sample(&mut self, utilization: Option<f64>) {
        if let Some(u) = utilization { self.utilization.push(u); }
    }

    pub fn due(&self, now: Instant) -> bool { now.duration_since(self.started) >= GPU_WINDOW }

    /// The window's `gpu:` line, or None when the GPU was quiet. `part` names the Heimdall part a pid belongs to
    /// (None: not Heimdall's). A process that started inside the window counts from zero; one that ended is gone.
    pub fn line(&self, now: Instant, end: &GpuTimes, part: impl Fn(u32) -> Option<&'static str>) -> Option<String> {
        let window = now.duration_since(self.started).as_nanos().max(1) as f64;
        let pct = |ns: u64| ns as f64 / window * 100.0;
        let mut parts: BTreeMap<&'static str, u64> = BTreeMap::new();
        let mut others: Vec<(String, u64)> = vec![];
        for (pid, (name, ns)) in end {
            let before = self.start.get(pid).filter(|(n, _)| n == name).map_or(0, |(_, b)| *b);
            let used = ns.saturating_sub(before);
            match part(*pid) {
                Some(label) => *parts.entry(label).or_default() += used,
                None if used > 0 => others.push((name.clone(), used)),
                None => {}
            }
        }
        let heimdall: u64 = parts.values().sum();
        let device = (!self.utilization.is_empty()).then(|| self.utilization.iter().sum::<f64>() / self.utilization.len() as f64);
        if device.unwrap_or(0.0) < DEVICE_BUSY && pct(heimdall) < HEIMDALL_BUSY {
            return None;
        }
        let mut parts: Vec<_> = parts.into_iter().filter(|(_, ns)| *ns > 0).collect();
        parts.sort_by(|a, b| b.1.cmp(&a.1));
        others.sort_by(|a, b| b.1.cmp(&a.1));
        let list = |v: &[(String, u64)]| v.iter().take(3).map(|(n, ns)| format!("{n} {:.1}%", pct(*ns))).collect::<Vec<_>>().join(", ");
        let mine = parts.iter().map(|(n, ns)| (n.to_string(), *ns)).collect::<Vec<_>>();
        Some(format!(
            "last {} min: device {}; Heimdall {:.1}% of GPU time ({}); elsewhere: {}",
            (window / 60e9).round(),
            device.map_or("unread".to_string(), |d| format!("{d:.0}% busy")),
            pct(heimdall),
            if mine.is_empty() { "none".into() } else { list(&mine) },
            if others.is_empty() { "none".into() } else { list(&others) },
        ))
    }
}

/// Shares at most one `AGXDeviceUserClient` reading across `power_parts` and `GpuWindow` on a single tick.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
struct TickGpu {
    cached: Option<Option<GpuTimes>>,
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
impl TickGpu {
    fn new() -> Self { Self { cached: None } }

    fn has_value(&self) -> bool {
        self.cached.as_ref().is_some_and(Option::is_some)
    }

    fn get(&mut self, read: impl FnOnce() -> Option<GpuTimes>) -> Option<&GpuTimes> {
        self.cached.get_or_insert_with(read).as_ref()
    }

    fn take_or_read(self, read: impl FnOnce() -> Option<GpuTimes>) -> Option<GpuTimes> {
        match self.cached {
            Some(v) => v,
            None => read(),
        }
    }
}

/// System probes and sinks driven by [`WatchEngine`]; tests provide a deterministic mock with counters.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) trait WatchOps {
    fn swap_used(&mut self) -> Option<u64>;
    fn scan_processes(&mut self) -> Vec<crate::swap_guard::Sample>;
    fn read_gpu_clients(&mut self) -> Option<GpuTimes>;
    fn read_gpu_utilization(&mut self) -> Option<f64>;
    fn handle_surge(
        &mut self,
        rise: &SwapRise,
        samples: &[crate::swap_guard::Sample],
        history: &crate::swap_guard::History,
        guard: &mut crate::swap_guard::Guard,
    ) -> String;
    fn handle_swap_rise(&mut self, rise: &SwapRise) -> String;
    fn send_swap_notice(&mut self, rise: &SwapRise, text: String) -> bool;
    fn power_snapshot(&mut self, elapsed: f64, gpu: Option<&GpuTimes>) -> crate::power_parts::Snapshot;
    fn record_power_breakdown(&mut self, prev: &crate::power_parts::Snapshot, next: &crate::power_parts::Snapshot, epoch_s: f64);
    fn gpu_members(&mut self) -> BTreeMap<u32, &'static str>;
    fn log_gpu(&mut self, line: &str);
}

/// Pure tick-by-tick state machine for the resource watch thread.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) struct WatchEngine {
    born: Instant,
    tick: u32,
    swap: SwapWatch,
    guard: crate::swap_guard::Guard,
    history: crate::swap_guard::History,
    history_gate: HistoryGate,
    window: Option<GpuWindow>,
    power: Option<crate::power_parts::Snapshot>,
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
impl WatchEngine {
    pub(crate) fn new(born: Instant, epoch_s: f64, ops: &mut impl WatchOps) -> Self {
        let mut swap = SwapWatch::default();
        let mut history = crate::swap_guard::History::new(SURGE_WINDOW);
        let mut history_gate = HistoryGate::default();

        // The reading at Heimdall's start is the first baseline, not a minute later.
        let used = ops.swap_used();
        if let Some(u) = used {
            swap.step(u, epoch_s);
        }
        // Record an initial process footprint baseline so even an early surge has growth history.
        let samples = ops.scan_processes();
        history.record(epoch_s, &samples);
        history_gate.note_scanned(0, used);

        // Share one AGXDeviceUserClient read across startup power_parts snapshot and GpuWindow.
        let initial_gpu = ops.read_gpu_clients();
        let power = Some(ops.power_snapshot(0.0, initial_gpu.as_ref()));
        let window = initial_gpu.map(|t| GpuWindow::new(born, t));

        Self {
            born,
            tick: 0,
            swap,
            guard: crate::swap_guard::Guard::new(),
            history,
            history_gate,
            window,
            power,
        }
    }

    pub(crate) fn step(&mut self, now: Instant, epoch_s: f64, ops: &mut impl WatchOps) {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let used = ops.swap_used();
        let rise = used.and_then(|u| self.swap.step(u, epoch_s));
        let mut scanned_this_tick = false;

        if let Some(rise) = rise {
            let text = if rise.surge > 0 {
                // The guard first: every second of a surge is more swap.
                let samples = ops.scan_processes();
                self.history.record(epoch_s, &samples);
                self.history_gate.note_scanned(tick, used);
                scanned_this_tick = true;
                ops.handle_surge(&rise, &samples, &self.history, &mut self.guard)
            } else {
                ops.handle_swap_rise(&rise)
            };
            if ops.send_swap_notice(&rise, text) {
                // A pause is told: the guard may pause another at a later warning (one at a time).
                self.guard.told();
            }
        }

        if !scanned_this_tick && self.history_gate.should_scan(tick, used, self.swap.in_surge()) {
            let samples = ops.scan_processes();
            self.history.record(epoch_s, &samples);
            self.history_gate.note_scanned(tick, used);
        }

        // Unified `now` keeps power_parts and GpuWindow locked in phase on every 10-min boundary.
        let elapsed = now.duration_since(self.born).as_secs_f64();
        let mut tick_gpu = TickGpu::new();

        if self.power.as_ref().is_some_and(|p| elapsed - p.at >= crate::power_parts::WINDOW.as_secs_f64()) {
            let gpu = tick_gpu.get(|| ops.read_gpu_clients());
            let next = ops.power_snapshot(elapsed, gpu);
            if let Some(prev) = self.power.replace(next) {
                ops.record_power_breakdown(&prev, self.power.as_ref().unwrap(), epoch_s);
            }
        }

        let gpu_tick = tick % GPU_EVERY == 0;
        if gpu_tick {
            if let Some(w) = self.window.as_mut() {
                w.sample(ops.read_gpu_utilization());
            } else {
                self.window = tick_gpu.take_or_read(|| ops.read_gpu_clients()).map(|t| GpuWindow::new(now, t));
                return;
            }
        }

        let due = self.window.as_ref().is_some_and(|w| w.due(now));
        if !(due && (gpu_tick || tick_gpu.has_value())) {
            return;
        }
        let Some(end) = tick_gpu.take_or_read(|| ops.read_gpu_clients()) else {
            return;
        };
        let members = ops.gpu_members();
        if let Some(line) = self.window.as_ref().and_then(|w| w.line(now, &end, |pid| members.get(&pid).copied())) {
            ops.log_gpu(&line);
        }
        self.window = Some(GpuWindow::new(now, end));
    }
}

#[cfg(target_os = "macos")]
struct LiveOps {
    tools: std::sync::Arc<crate::bridge::Tools>,
    data: std::path::PathBuf,
    settings_file: std::path::PathBuf,
    logs: std::path::PathBuf,
}

#[cfg(target_os = "macos")]
impl WatchOps for LiveOps {
    fn swap_used(&mut self) -> Option<u64> { swap_used() }

    fn scan_processes(&mut self) -> Vec<crate::swap_guard::Sample> { crate::swap_guard::scan() }

    fn read_gpu_clients(&mut self) -> Option<GpuTimes> {
        ioreg(&["-r", "-c", "AGXDeviceUserClient", "-w0", "-l"]).map(|t| parse_gpu_clients(&t))
    }

    fn read_gpu_utilization(&mut self) -> Option<f64> { read_utilization() }

    fn handle_surge(
        &mut self,
        rise: &SwapRise,
        samples: &[crate::swap_guard::Sample],
        history: &crate::swap_guard::History,
        guard: &mut crate::swap_guard::Guard,
    ) -> String {
        let candidates = crate::swap_guard::candidates(samples);
        let on = !crate::settings::Settings::load(&self.settings_file).is_ok_and(|s| s.swap_guard_off);
        let roster = crate::swap_guard::Roster::read(&self.data);
        let chosen = guard.surge(&candidates, &crate::swap_guard::own(), &roster, &crate::swap_guard::thread_of, &|t| history.growth(t), on, &crate::swap_guard::Live);
        if let Some((t, outcome)) = &chosen {
            crate::diagnostics::line("memory", &format!("swap guard: {} (pid {}, {} footprint, {} resident, grew {}; {} candidates): {outcome:?}", t.name, t.pid, gb(t.footprint), gb(t.resident), gb(history.growth(t)), candidates.len()));
        }
        let said = chosen.as_ref().map(|(t, outcome)| crate::swap_guard::sentence(t, outcome));
        surge_notice(rise, ui::memory::current().total, chosen.as_ref().map(|(t, _)| t), said.as_deref())
    }

    fn handle_swap_rise(&mut self, rise: &SwapRise) -> String {
        swap_notice(rise, ui::memory::current().total, &ui::memory::largest(3))
    }

    fn send_swap_notice(&mut self, rise: &SwapRise, text: String) -> bool {
        let what = if rise.surge > 0 { format!("swap surge (warning {})", rise.surge) } else { "swap grew".into() };
        crate::diagnostics::line("memory", &format!("{what} from {} to {} in {}; the agent is told", gb(rise.from), gb(rise.to), span(rise.at - rise.from_at)));
        let told = self.tools.agent_enabled.permit().and_then(|permit| self.tools.notice(format!("memory-swap:{}", agent::now_ms()), text, &permit));
        match told {
            Ok(_) => true,
            Err(e) => {
                crate::diagnostics::line("memory", &format!("swap warning not delivered: {e:#}"));
                false
            }
        }
    }

    fn power_snapshot(&mut self, elapsed: f64, gpu: Option<&GpuTimes>) -> crate::power_parts::Snapshot {
        crate::power_parts::snapshot(elapsed, gpu)
    }

    fn record_power_breakdown(&mut self, prev: &crate::power_parts::Snapshot, next: &crate::power_parts::Snapshot, epoch_s: f64) {
        let b = crate::power_parts::breakdown(prev, next);
        crate::diagnostics::line("power", &b.line());
        let epoch_ms = (epoch_s * 1000.0) as u64;
        if let Err(e) = crate::power_parts::append_jsonl(&self.logs, &b.json(epoch_ms)) {
            crate::diagnostics::line("power", &format!("power.jsonl not written: {e}"));
        }
        crate::power_parts::set_latest(b);
    }

    fn gpu_members(&mut self) -> BTreeMap<u32, &'static str> {
        let (root, own_exe, processes) = ui::memory::tree();
        ui::memory::members(root, &own_exe, &processes).into_iter().map(|(p, label, _)| (p.pid, label)).collect()
    }

    fn log_gpu(&mut self, line: &str) {
        crate::diagnostics::line("gpu", line);
    }
}

/// Starts the watch on its own thread for the app's life. The agent is told about swap through `tools.notice`; with
/// Agent off the warning is only logged. `data` is Heimdall's data folder: its crew store and task ledger (the swap guard's `Roster`) and
/// `settings.json` (`swap_guard_off`, read at each surge).
#[cfg(target_os = "macos")]
pub fn start(tools: std::sync::Arc<crate::bridge::Tools>, data: std::path::PathBuf) {
    let spawned = std::thread::Builder::new().name("heimdall-resource-watch".into()).spawn(move || {
        let epoch = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
        let mut ops = LiveOps {
            settings_file: data.join("settings.json"),
            logs: data.join("logs"),
            tools,
            data,
        };
        let mut engine = WatchEngine::new(Instant::now(), epoch(), &mut ops);
        loop {
            std::thread::sleep(SWAP_TICK);
            engine.step(Instant::now(), epoch(), &mut ops);
        }
    });
    if let Err(e) = spawned { eprintln!("Resource watch did not start: {e}"); }
}

#[cfg(test)]
#[path = "resource_watch_tests.rs"]
mod tests;
