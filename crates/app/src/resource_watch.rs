//! Heimdall's resource watch: swap and GPU time, read once a minute on its own thread, and power and disk writes by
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
//!   `SURGE_WINDOW` (+5 GB in 5 min, the user's example) is a surge: the agent is warned at once, with no hourly limit, and
//!   again for each further GB while it keeps growing (at most once a minute). The swap guard (`swap_guard`) looks at
//!   the Mac's largest processes and pauses the one a crewmate or a delegated task started that grew most (every
//!   process's footprint is read every 30 s for that); the warning names it, or the largest, with its footprint and
//!   resident size and what the guard did.
//! - GPU (bug note 26 Oct 17:00: the GPU at about 57% with nothing heavy running): the GPU time each process of
//!   Heimdall's tree used, grouped by the Memory row's parts (`ui::memory::members`: Drama 3, the Search Index's
//!   embedding worker, Speakers, the local engine, the islands, and Heimdall's own process, "Listening & Decider", which holds Parakeet, the
//!   decider, Smart Turn and the Supertonic voice together), beside the device's utilisation and the busiest other
//!   processes. One `gpu:` line per 10 minutes when the GPU was busy. The source is the IORegistry's per-client
//!   `accumulatedGPUTime` (what Activity Monitor's GPU Time reads), through `/usr/sbin/ioreg`, about 25 ms a read.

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
/// Every process's footprint is read every 30 s for the swap guard's `History` (review 1203 #3).
const HISTORY_EVERY: u32 = 6;
/// A surge: at least this much growth within `SURGE_WINDOW` (the user's example in the note: +5 GB in 5 minutes).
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

/// Starts the watch on its own thread for the app's life. The agent is told about swap through `tools.notice`; with
/// Agent off the warning is only logged. `data` is Heimdall's data folder: its crew store and task ledger (the swap guard's `Roster`) and
/// `settings.json` (`swap_guard_off`, read at each surge).
#[cfg(target_os = "macos")]
pub fn start(tools: std::sync::Arc<crate::bridge::Tools>, data: std::path::PathBuf) {
    let spawned = std::thread::Builder::new().name("heimdall-resource-watch".into()).spawn(move || {
        let mut swap = SwapWatch::default();
        let mut guard = crate::swap_guard::Guard::new();
        // Every process's footprint every `HISTORY_EVERY` readings, so a surge can tell which one grew.
        let mut history = crate::swap_guard::History::new(SURGE_WINDOW);
        let settings_file = data.join("settings.json");
        let mut tick = 0u32;
        let epoch = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
        // The reading at Heimdall's start is the first baseline, not a minute later.
        if let Some(used) = swap_used() { swap.step(used, epoch()); }
        let read_gpu = || ioreg(&["-r", "-c", "AGXDeviceUserClient", "-w0", "-l"]).map(|t| parse_gpu_clients(&t));
        let mut window = read_gpu().map(|t| GpuWindow::new(Instant::now(), t));
        // Power and disk writes by part (power_parts): a snapshot every `power_parts::WINDOW`, the breakdown between two.
        let born = Instant::now();
        let logs = data.join("logs");
        let mut power = Some(crate::power_parts::snapshot(0.0, read_gpu().as_ref()));
        loop {
            std::thread::sleep(SWAP_TICK);
            tick = tick.wrapping_add(1);
            let now = Instant::now();
            if tick % HISTORY_EVERY == 0 { history.record(epoch(), &crate::swap_guard::scan()); }
            if let Some(used) = swap_used() {
                if let Some(rise) = swap.step(used, epoch()) {
                    let text = if rise.surge > 0 {
                        // The guard first: every second of a surge is more swap.
                        let samples = crate::swap_guard::scan();
                        history.record(epoch(), &samples);
                        let candidates = crate::swap_guard::candidates(&samples);
                        let on = !crate::settings::Settings::load(&settings_file).is_ok_and(|s| s.swap_guard_off);
                        let roster = crate::swap_guard::Roster::read(&data);
                        let chosen = guard.surge(&candidates, &crate::swap_guard::own(), &roster, &crate::swap_guard::thread_of, &|t| history.growth(t), on, &crate::swap_guard::Live);
                        if let Some((t, outcome)) = &chosen {
                            crate::diagnostics::line("memory", &format!("swap guard: {} (pid {}, {} footprint, {} resident, grew {}; {} candidates): {outcome:?}", t.name, t.pid, gb(t.footprint), gb(t.resident), gb(history.growth(t)), candidates.len()));
                        }
                        let said = chosen.as_ref().map(|(t, outcome)| crate::swap_guard::sentence(t, outcome));
                        surge_notice(&rise, ui::memory::current().total, chosen.as_ref().map(|(t, _)| t), said.as_deref())
                    } else {
                        swap_notice(&rise, ui::memory::current().total, &ui::memory::largest(3))
                    };
                    let what = if rise.surge > 0 { format!("swap surge (warning {})", rise.surge) } else { "swap grew".into() };
                    crate::diagnostics::line("memory", &format!("{what} from {} to {} in {}; the agent is told", gb(rise.from), gb(used), span(rise.at - rise.from_at)));
                    let told = tools.agent_enabled.permit().and_then(|permit| tools.notice(format!("memory-swap:{}", agent::now_ms()), text, &permit));
                    match told {
                        // A pause is told: the guard may pause another at a later warning (one at a time).
                        Ok(_) => guard.told(),
                        Err(e) => crate::diagnostics::line("memory", &format!("swap warning not delivered: {e:#}")),
                    }
                }
            }
            if power.as_ref().is_some_and(|p| born.elapsed().as_secs_f64() - p.at >= crate::power_parts::WINDOW.as_secs_f64()) {
                let next = crate::power_parts::snapshot(born.elapsed().as_secs_f64(), read_gpu().as_ref());
                if let Some(prev) = power.replace(next) {
                    let b = crate::power_parts::breakdown(&prev, power.as_ref().unwrap());
                    crate::diagnostics::line("power", &b.line());
                    let epoch_ms = (epoch() * 1000.0) as u64;
                    if let Err(e) = crate::power_parts::append_jsonl(&logs, &b.json(epoch_ms)) {
                        crate::diagnostics::line("power", &format!("power.jsonl not written: {e}"));
                    }
                    crate::power_parts::set_latest(b);
                }
            }
            if tick % GPU_EVERY != 0 { continue; }
            let Some(w) = window.as_mut() else { window = read_gpu().map(|t| GpuWindow::new(now, t)); continue };
            w.sample(ioreg(&["-r", "-d", "1", "-c", "IOAccelerator", "-w0", "-l"]).and_then(|t| parse_utilization(&t)));
            if !w.due(now) { continue; }
            let Some(end) = read_gpu() else { continue };
            let (root, own_exe, processes) = ui::memory::tree();
            let members: BTreeMap<u32, &'static str> = ui::memory::members(root, &own_exe, &processes).into_iter().map(|(p, label, _)| (p.pid, label)).collect();
            if let Some(line) = w.line(now, &end, |pid| members.get(&pid).copied()) {
                crate::diagnostics::line("gpu", &line);
            }
            window = Some(GpuWindow::new(now, end));
        }
    });
    if let Err(e) = spawned { eprintln!("Resource watch did not start: {e}"); }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
