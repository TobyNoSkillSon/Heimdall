//! Heimdall's power and disk writes by part (bug note 2026-12-05T15-54-06: "Heimdall's embedding and Heimdall should
//! be the same thing, just broken down inside of it"; bug note 2026-12-07T22-26-50 item 5: bytes written per day by
//! component, Toby: "I don't want to destroy my SSD quickly").
//!
//! Every `WINDOW` (10 min) the resource watch reads two snapshots' worth of kernel counters, rootless and without
//! TCC: for Heimdall's own process and every process under it (`ui::memory::tree`, the Memory row's grouping),
//! `proc_pid_rusage(RUSAGE_INFO_V6)`: CPU time, the kernel's per-process CPU energy estimate (`ri_energy_nj`),
//! physical bytes written to disk (`ri_diskio_byteswritten`) and logical writes (`ri_logical_writes`), and wakeups.
//! Inside Heimdall's process each named thread's CPU time (`proc_pidinfo(PROC_PIDTHREADINFO)`) splits the process's
//! CPU and energy into parts by thread name (`part_of_thread`): embedding prep, archive, listening, screen capture,
//! chat and journal, agent, islands, the app and menu. Threads that ended inside the window (GCD workers, screen
//! callbacks on short-lived queues) are the remainder, "Short-lived threads". GPU time per part comes from the GPU
//! readout's IORegistry times (`resource_watch::GpuTimes`).
//!
//! Output: one `power:` line per window in `heimdall.log` and one JSON line in `<data>/logs/power.jsonl` (rotated at
//! `JSONL_LIMIT`, one previous file kept), with W, % of a core and GB/day per part, so a check can read them later.
//! Cost: one process-tree walk (about 1 ms) and one syscall per thread (about 180) every 10 minutes: far under 0.1%
//! of a core. The energy is the kernel's CPU estimate; GPU and Neural Engine watts per process need root
//! (powermetrics), so GPU is given as share of GPU time.

use serde_json::{json, Value};
use std::collections::BTreeMap;

/// How often a breakdown is written.
pub const WINDOW: std::time::Duration = std::time::Duration::from_secs(600);
/// `power.jsonl` is rotated past this size (one previous file kept): about two weeks of lines.
const JSONL_LIMIT: u64 = 2 << 20;
/// The part Heimdall's own process's disk writes are listed under (rusage counts writes per process, not per thread).
pub const APP_WRITES: &str = "Heimdall app";
/// The remainder of the app's CPU: threads that ended inside the window.
pub const SHORT_LIVED: &str = "Short-lived threads";

/// One process's cumulative counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcCounters {
    /// User + system CPU time, nanoseconds.
    pub cpu_ns: u64,
    /// The kernel's CPU energy estimate, nanojoules (None when the kernel gives no V6 record).
    pub energy_nj: Option<u64>,
    /// Bytes the process caused to be written to disk.
    pub disk_written: u64,
    /// Logical bytes written (before the file system's own copies).
    pub logical_written: u64,
    pub idle_wakeups: u64,
    pub interrupt_wakeups: u64,
    /// Start time (Mach absolute), so a reused pid counts from zero.
    pub start: u64,
}

/// One process of Heimdall's tree as read: its part and counters.
#[derive(Clone, Debug, PartialEq)]
pub struct Proc {
    pub part: &'static str,
    pub counters: ProcCounters,
}

/// Everything read at one moment.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    /// Monotonic seconds.
    pub at: f64,
    /// Heimdall's own pid.
    pub root: u32,
    pub procs: BTreeMap<u32, Proc>,
    /// Heimdall's own threads: id -> (name, CPU ns).
    pub threads: BTreeMap<u64, (String, u64)>,
    /// GPU time per pid, nanoseconds (the GPU readout's IORegistry times), when read.
    pub gpu: Option<BTreeMap<u32, u64>>,
}

/// The part one of Heimdall's own threads belongs to, by its name.
pub fn part_of_thread(name: &str) -> &'static str {
    let n = name;
    let has = |p: &str| n.starts_with(p);
    if has("heimdall-embeddings") || has("embedding-") {
        "Embedding prep"
    } else if has("heimdall-cold-archive") || has("heimdall-archive") || has("transcript-prune") || has("heimdall-voice-bank") {
        "Archive"
    } else if has("heimdall-listen") || has("heimdall-hal") || has("heimdall-speech") || has("heimdall-voice-encoder") || has("heimdall-vella")
        || has("remote-speech") || has("phone-") || has("com.apple.audio") || has("AUDeferred") || has("caulk") || has("heimdall-stop-intent")
        || has("heimdall-live-events")
    {
        "Listening"
    } else if has("xn-worker") || has("ANEServices") || has("heimdall-decide") {
        "Speech & decider models"
    } else if has("com.apple.coremedia") || has("heimdall-screen") || has("com.apple.screencapture") || has("SCStream") || has("gaze") || has("VTEncoder") {
        "Screen capture"
    } else if has("heimdall-chat") || has("journal") || has("heimdall-input-journal") || has("goals") {
        "Chat & journal"
    } else if has("heimdall-agent") || has("harness") || has("heimdall-bg-t3") || has("bug-scout") || has("daily-") || has("loki") || has("t3") {
        "Agent"
    } else if has("islands") {
        "Islands"
    } else if n == "main" || has("com.apple.NSEventThread") || has("heimdall-app") {
        "App & menu"
    } else if has("tokio-rt-worker") || has("remote-") || has("iroh") || has("friends") {
        "Network & remote"
    } else {
        "Other threads"
    }
}

/// One part's use over a window.
#[derive(Clone, Debug, PartialEq)]
pub struct PartUse {
    pub part: String,
    pub cpu_s: f64,
    /// Average CPU watts (the kernel's energy estimate), None when unread.
    pub watts: Option<f64>,
    /// Share of GPU time, percent of the window, None when unread.
    pub gpu_pct: Option<f64>,
}

/// One process part's disk writes over a window.
#[derive(Clone, Debug, PartialEq)]
pub struct Writes {
    pub part: String,
    pub bytes: u64,
    pub logical: u64,
}

/// A window's breakdown.
#[derive(Clone, Debug, PartialEq)]
pub struct Breakdown {
    pub seconds: f64,
    pub parts: Vec<PartUse>,
    pub writes: Vec<Writes>,
    pub idle_wakeups: u64,
    pub interrupt_wakeups: u64,
}

const DAY: f64 = 86_400.0;

impl Breakdown {
    pub fn cpu_s(&self) -> f64 { self.parts.iter().map(|p| p.cpu_s).sum() }
    pub fn watts(&self) -> Option<f64> {
        let w: Vec<f64> = self.parts.iter().filter_map(|p| p.watts).collect();
        (!w.is_empty()).then(|| w.iter().sum())
    }
    pub fn written(&self) -> u64 { self.writes.iter().map(|w| w.bytes).sum() }
    pub fn logical(&self) -> u64 { self.writes.iter().map(|w| w.logical).sum() }
    /// Bytes per day at this window's pace.
    pub fn per_day(&self, bytes: u64) -> f64 { bytes as f64 / self.seconds.max(1e-9) * DAY }

    /// The `power:` log line: totals, then the parts by watts (or CPU), then disk writes per day.
    pub fn line(&self) -> String {
        let pct = |s: f64| s / self.seconds.max(1e-9) * 100.0;
        let watts = |w: Option<f64>| w.map_or(String::new(), |w| format!("{w:.2} W "));
        let parts = self.parts.iter().filter(|p| p.cpu_s >= 0.005 * self.seconds || p.gpu_pct.is_some_and(|g| g >= 0.5)).take(8)
            .map(|p| {
                let gpu = p.gpu_pct.filter(|g| *g >= 0.5).map_or(String::new(), |g| format!(", GPU {g:.0}%"));
                format!("{} {}{:.1}%{gpu}", p.part, watts(p.watts), pct(p.cpu_s))
            })
            .collect::<Vec<_>>().join("; ");
        let writes = self.writes.iter().filter(|w| w.bytes > 0).take(4)
            .map(|w| format!("{} {}/day", w.part, per_day_label(self.per_day(w.bytes)))).collect::<Vec<_>>().join(", ");
        format!(
            "last {} min: Heimdall {}{:.1}% of a core, writes {}/day ({} logical), {:.1} wakeups/s; parts: {}; writes: {}",
            (self.seconds / 60.0).round(), watts(self.watts()), pct(self.cpu_s()),
            per_day_label(self.per_day(self.written())), per_day_label(self.per_day(self.logical())),
            (self.idle_wakeups + self.interrupt_wakeups) as f64 / self.seconds.max(1e-9),
            if parts.is_empty() { "idle".into() } else { parts },
            if writes.is_empty() { "none".into() } else { writes },
        )
    }

    /// The JSON line for `power.jsonl`.
    pub fn json(&self, epoch_ms: u64) -> Value {
        let pct = |s: f64| s / self.seconds.max(1e-9) * 100.0;
        json!({
            "at_ms": epoch_ms,
            "window_s": self.seconds,
            "cpu_percent_one_core": pct(self.cpu_s()),
            "cpu_watts": self.watts(),
            "disk_gb_per_day": self.per_day(self.written()) / 1e9,
            "logical_gb_per_day": self.per_day(self.logical()) / 1e9,
            "wakeups_per_s": (self.idle_wakeups + self.interrupt_wakeups) as f64 / self.seconds.max(1e-9),
            "parts": self.parts.iter().map(|p| json!({"part": p.part, "cpu_s": p.cpu_s, "cpu_percent_one_core": pct(p.cpu_s), "cpu_watts": p.watts, "gpu_percent": p.gpu_pct})).collect::<Vec<_>>(),
            "writes": self.writes.iter().map(|w| json!({"part": w.part, "bytes": w.bytes, "logical_bytes": w.logical, "gb_per_day": self.per_day(w.bytes) / 1e9, "logical_gb_per_day": self.per_day(w.logical) / 1e9})).collect::<Vec<_>>(),
            "method": "proc_pid_rusage V6 per process (CPU, ri_energy_nj CPU energy estimate, ri_diskio_byteswritten, ri_logical_writes); proc_pidinfo thread CPU splits Heimdall's process by thread name; GPU share from IORegistry accumulatedGPUTime",
        })
    }
}

/// "1.2 TB", "38 GB", "410 MB" (decimal units, as disk makers and SMART count).
pub fn per_day_label(bytes: f64) -> String {
    if bytes >= 1e12 { format!("{:.1} TB", bytes / 1e12) } else if bytes >= 1e10 { format!("{:.0} GB", bytes / 1e9) } else if bytes >= 1e9 { format!("{:.1} GB", bytes / 1e9) } else { format!("{:.0} MB", bytes / 1e6) }
}

/// The counter's growth, or the whole value when it fell (a restart of the counted thing).
fn grew(now: u64, before: Option<u64>) -> u64 {
    match before { Some(b) if now >= b => now - b, _ => now }
}

/// The breakdown between two snapshots. A process that started inside the window counts from zero; one that ended
/// is gone (its last window's work is lost, at most one helper's ten minutes). The app's CPU and energy are split
/// over its threads' CPU growth; what no live thread accounts for is `SHORT_LIVED`.
pub fn breakdown(before: &Snapshot, now: &Snapshot) -> Breakdown {
    let seconds = (now.at - before.at).max(1e-9);
    let mut cpu: BTreeMap<String, f64> = BTreeMap::new();
    let mut energy: BTreeMap<String, f64> = BTreeMap::new();
    let mut have_energy = false;
    let mut gpu: BTreeMap<String, u64> = BTreeMap::new();
    let mut writes: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let (mut idle, mut interrupts) = (0u64, 0u64);
    for (pid, p) in &now.procs {
        let prior = before.procs.get(pid).filter(|b| b.counters.start == p.counters.start).map(|b| b.counters);
        let c = p.counters;
        let cpu_s = grew(c.cpu_ns, prior.map(|b| b.cpu_ns)) as f64 / 1e9;
        let joules = c.energy_nj.map(|e| grew(e, prior.and_then(|b| b.energy_nj)) as f64 / 1e9);
        have_energy |= joules.is_some();
        idle += grew(c.idle_wakeups, prior.map(|b| b.idle_wakeups));
        interrupts += grew(c.interrupt_wakeups, prior.map(|b| b.interrupt_wakeups));
        let w = writes.entry(if *pid == now.root { APP_WRITES.to_string() } else { p.part.to_string() }).or_default();
        w.0 += grew(c.disk_written, prior.map(|b| b.disk_written));
        w.1 += grew(c.logical_written, prior.map(|b| b.logical_written));
        if let (Some(g_now), Some(g_before)) = (&now.gpu, &before.gpu) {
            if let Some(ns) = g_now.get(pid) {
                // The app's own GPU work is its models (Parakeet, the decider, Smart Turn).
                let part = if *pid == now.root { "Speech & decider models" } else { p.part };
                // A GPU client closed and reopened inside the window (a model reload) can make the total fall:
                // counted as nothing rather than as the whole total (review 1208 #3). A new process counts from zero.
                let used = match prior.and(g_before.get(pid).copied()) { Some(b) => ns.saturating_sub(b), None => *ns };
                *gpu.entry(part.to_string()).or_default() += used;
            }
        }
        if *pid != now.root {
            *cpu.entry(p.part.to_string()).or_default() += cpu_s;
            if let Some(j) = joules { *energy.entry(p.part.to_string()).or_default() += j; }
            continue;
        }
        // The app's own process: split by thread.
        let mut threads: BTreeMap<&'static str, f64> = BTreeMap::new();
        for (id, (name, ns)) in &now.threads {
            let prior = before.threads.get(id).filter(|(n, _)| n == name).map(|(_, b)| *b);
            let grew = grew(*ns, prior) as f64 / 1e9;
            *threads.entry(part_of_thread(name)).or_default() += grew;
        }
        let named: f64 = threads.values().sum();
        // Thread time can run a little ahead of the process's (read a moment later): never a negative remainder.
        let scale = if named > cpu_s && named > 0.0 { cpu_s / named } else { 1.0 };
        let rest = (cpu_s - named * scale).max(0.0);
        if rest > 0.0 { threads.insert(SHORT_LIVED, rest); }
        for (part, s) in threads {
            let s = if part == SHORT_LIVED { s } else { s * scale };
            *cpu.entry(part.to_string()).or_default() += s;
            if let Some(j) = joules {
                let share = if cpu_s > 0.0 { s / cpu_s } else { 0.0 };
                *energy.entry(part.to_string()).or_default() += j * share;
            }
        }
    }
    for part in gpu.keys() { cpu.entry(part.clone()).or_default(); }
    let mut parts: Vec<PartUse> = cpu.into_iter().map(|(part, cpu_s)| PartUse {
        watts: have_energy.then(|| energy.get(&part).copied().unwrap_or(0.0) / seconds),
        gpu_pct: gpu.get(&part).map(|ns| *ns as f64 / (seconds * 1e9) * 100.0),
        part,
        cpu_s,
    }).collect();
    parts.sort_by(|a, b| b.watts.unwrap_or(0.0).total_cmp(&a.watts.unwrap_or(0.0)).then(b.cpu_s.total_cmp(&a.cpu_s)).then(a.part.cmp(&b.part)));
    let mut writes: Vec<Writes> = writes.into_iter().map(|(part, (bytes, logical))| Writes { part, bytes, logical }).collect();
    writes.sort_by(|a, b| b.bytes.cmp(&a.bytes).then(a.part.cmp(&b.part)));
    Breakdown { seconds, parts, writes, idle_wakeups: idle, interrupt_wakeups: interrupts }
}

/// Appends one line to `<logs>/power.jsonl`, rotating it past `JSONL_LIMIT`.
pub fn append_jsonl(logs: &std::path::Path, line: &Value) -> std::io::Result<()> {
    use std::io::Write;
    std::fs::create_dir_all(logs)?;
    let path = logs.join("power.jsonl");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > JSONL_LIMIT) {
        std::fs::rename(&path, logs.join("power.jsonl.1"))?;
    }
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    let mut bytes = serde_json::to_vec(line)?;
    bytes.push(b'\n');
    file.write_all(&bytes)
}

/// The latest window's breakdown, for anything that wants to show it.
static LATEST: std::sync::Mutex<Option<Breakdown>> = std::sync::Mutex::new(None);
pub fn set_latest(b: Breakdown) { *LATEST.lock().unwrap() = Some(b); }

// ---- macOS readers ----

#[cfg(target_os = "macos")]
#[repr(C)]
struct RusageV6 {
    uuid: [u8; 16],
    user_time: u64, system_time: u64, pkg_idle_wkups: u64, interrupt_wkups: u64, pageins: u64, wired_size: u64,
    resident_size: u64, phys_footprint: u64, proc_start_abstime: u64, proc_exit_abstime: u64, child_user_time: u64,
    child_system_time: u64, child_pkg_idle_wkups: u64, child_interrupt_wkups: u64, child_pageins: u64,
    child_elapsed_abstime: u64, diskio_bytesread: u64, diskio_byteswritten: u64, cpu_time_qos: [u64; 7],
    billed_system_time: u64, serviced_system_time: u64, logical_writes: u64, lifetime_max_phys_footprint: u64,
    instructions: u64, cycles: u64, billed_energy: u64, serviced_energy: u64, interval_max_phys_footprint: u64,
    runnable_time: u64, flags: u64, user_ptime: u64, system_ptime: u64, pinstructions: u64, pcycles: u64,
    energy_nj: u64, penergy_nj: u64, secure_time_in_system: u64, secure_ptime_in_system: u64, neural_footprint: u64,
    lifetime_max_neural_footprint: u64, interval_max_neural_footprint: u64, conclave_footprint: u64,
    page_wait_time_mach: u64, page_cache_hits: u64, reserved: [u64; 6],
}

/// One process's counters (V6, else V4 without energy), or None when it cannot be read.
#[cfg(target_os = "macos")]
pub fn counters(pid: u32) -> Option<ProcCounters> {
    let scale = |ticks: u64| crate::metrics::mach_nanos(ticks);
    let mut v6: RusageV6 = unsafe { std::mem::zeroed() };
    if unsafe { libc::proc_pid_rusage(pid as i32, 6, &mut v6 as *mut _ as *mut libc::rusage_info_t) } == 0 {
        return Some(ProcCounters {
            cpu_ns: scale(v6.user_time + v6.system_time),
            energy_nj: Some(v6.energy_nj),
            disk_written: v6.diskio_byteswritten,
            logical_written: v6.logical_writes,
            idle_wakeups: v6.pkg_idle_wkups,
            interrupt_wakeups: v6.interrupt_wkups,
            start: v6.proc_start_abstime,
        });
    }
    let mut v4: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    (unsafe { libc::proc_pid_rusage(pid as i32, libc::RUSAGE_INFO_V4, &mut v4 as *mut _ as *mut libc::rusage_info_t) } == 0).then(|| ProcCounters {
        cpu_ns: scale(v4.ri_user_time + v4.ri_system_time),
        energy_nj: None,
        disk_written: v4.ri_diskio_byteswritten,
        logical_written: v4.ri_logical_writes,
        idle_wakeups: v4.ri_pkg_idle_wkups,
        interrupt_wakeups: v4.ri_interrupt_wkups,
        start: v4.ri_proc_start_abstime,
    })
}

/// A process's threads: id -> (name, CPU ns). Unnamed threads read as "".
#[cfg(target_os = "macos")]
pub fn threads(pid: u32) -> BTreeMap<u64, (String, u64)> {
    // Unique thread ids (not pthread addresses, which are reused after a thread ends: review 1208 #2).
    const PROC_PIDLISTTHREADIDS: i32 = 28;
    const PROC_PIDTHREADID64INFO: i32 = 15;
    let mut ids = vec![0u64; 2048];
    let n = unsafe { libc::proc_pidinfo(pid as i32, PROC_PIDLISTTHREADIDS, 0, ids.as_mut_ptr().cast(), (ids.len() * 8) as i32) };
    if n <= 0 { return BTreeMap::new(); }
    ids.truncate((n as usize / 8).min(ids.len()));
    let size = std::mem::size_of::<libc::proc_threadinfo>() as i32;
    ids.into_iter().filter_map(|id| {
        let mut info: libc::proc_threadinfo = unsafe { std::mem::zeroed() };
        let got = unsafe { libc::proc_pidinfo(pid as i32, PROC_PIDTHREADID64INFO, id, (&mut info as *mut libc::proc_threadinfo).cast(), size) };
        (got == size).then(|| {
            let bytes: Vec<u8> = info.pth_name.iter().map(|c| *c as u8).collect();
            let name = std::ffi::CStr::from_bytes_until_nul(&bytes).map_or_else(|_| String::from_utf8_lossy(&bytes).into_owned(), |c| c.to_string_lossy().into_owned());
            (id, (name, info.pth_user_time + info.pth_system_time))
        })
    }).collect()
}

/// Reads Heimdall's tree now (`gpu`: the GPU readout's times when it has them).
#[cfg(target_os = "macos")]
pub fn snapshot(at: f64, gpu: Option<&crate::resource_watch::GpuTimes>) -> Snapshot {
    let (root, own_exe, processes) = ui::memory::tree();
    let procs = ui::memory::members(root, &own_exe, &processes).into_iter()
        .filter_map(|(p, part, _)| Some((p.pid, Proc { part, counters: counters(p.pid)? })))
        .collect();
    Snapshot { at, root, procs, threads: threads(root), gpu: gpu.map(|g| g.iter().map(|(pid, (_, ns))| (*pid, *ns)).collect()) }
}

#[cfg(test)]
#[path = "power_parts_tests.rs"]
mod tests;
