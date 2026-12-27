//! Jarvis gives way to Phonon S when memory runs short (bug note 2026-11-03T22-38-44).
//!
//! Toby, 3 Nov 22:38: "whenever the model needs more RAM or is just not enough, then you should switch to a Phonon
//! model for speaking... you should absolutely by yourself decide to switch to a much lighter speaking model... so
//! that we can lift like 20 GB from RAM." His standing rule kept the whole Mac under 95 GB
//! in use; 6 Nov 13:13 he raised Jarvis's line to 105 GB ("why is the limit 95? ... like 105").
//!
//! The policy (`Policy::decide`) is pure: a sample of memory in use, the memory jobs have declared they are about to
//! take, and the native pressure level go in; whether Jarvis stays, gives way, stays away or comes back comes out.
//! - Jarvis gives way when memory in use plus the declared need would pass `LINE`, or on native WARN/CRITICAL.
//! - He comes back only when memory in use plus the need plus his own size plus `RETURN_MARGIN` fits under the line,
//!   the sidecar's own admission would let him load (`ADMISSION` free + inactive), pressure is normal, and that has
//!   held for the hold (hysteresis: no reload that would at once unload again), and only between replies: nothing
//!   spoken for `QUIET`.
//! - His size is what memory actually freed when he last gave way (never under `JARVIS_BYTES`), and the hold doubles
//!   from `RETURN_HOLD` for each hold that follows a return within `CALM`, up to `HOLD_MAX` (review 4 Nov: assuming
//!   24 GiB for a ~29 GB Jarvis, he flip-flopped with Phonon S about once a minute).
//!
//! Jobs declare a need with a JSON file in `<Heimdall data>/memory-needs/` (`Needs`, docs/personal/drama3-integration.md). A
//! need with `"yield": true` asks Heimdall to make room whatever the line says (Arsenal's RAM yield,
//! docs/personal/arsenal-yield.md).
use anyhow::{bail, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const GIB: u64 = 1 << 30;
/// Toby's line: Jarvis gives way before the whole Mac passes 105 GB in use (Activity Monitor's "Memory Used", which
/// counts GiB). Toby, 6 Nov 13:13, raising it from 95: "Let's make a limit like 100 something, like 105."
pub const LINE: u64 = 105 * GIB;
/// What Jarvis takes when he loads: about 22 GB measured resident (bug note 2026-11-03T22-38-44, the 4 Nov 02:18 lag
/// sample) plus the 2 GB word-check decoder, rounded up. The sidecar's own admission still books its 29 GB against
/// free memory (`crates/drama-engine/src/memory.rs` `RESIDENT`).
pub const JARVIS_BYTES: u64 = 24 * GIB;
/// The most a give-way's measured release counts as his size: memory other apps freed in the same seconds must not
/// hold him out for good.
pub const JARVIS_MAX: u64 = 36 * GIB;
/// A give-way's release is measured over this long after he stops being resident (the worker is reaped in seconds).
pub const FREED_WINDOW: Duration = Duration::from_secs(15);
/// The sidecar's own admission (`crates/drama-engine/src/memory.rs` `refusal`): free + inactive must be at least
/// `RESIDENT` (27 GB + 2 GB word check) plus `MARGIN` (2 GiB), or it exits 73.
pub const SIDECAR_ADMISSION: u64 = 27_000_000_000 + 2_000_000_000 + 2 * GIB;
/// The engine's own floor, checked after the sidecar's admission (`heimdall-drama3-engine` and `engine.py`: "Need 55 GB
/// available before loading Drama 3", exit 73).
pub const ENGINE_FLOOR: u64 = 55_000_000_000;
/// What a load needs free + inactive: the stricter of the two. A return either would refuse is no return: a refused
/// return counts as a new hold right after a return and doubles the next one (9 Nov voice-drop sweep: the line let
/// him back at 31 GB available while the engine refused below 55 GB).
pub const ADMISSION: u64 = if ENGINE_FLOOR > SIDECAR_ADMISSION { ENGINE_FLOOR } else { SIDECAR_ADMISSION };
/// Room left under the line after Jarvis is back, so the next small allocation does not unload him again.
pub const RETURN_MARGIN: u64 = 4 * GIB;
/// Memory must stay back this long before Jarvis reloads, the first time.
pub const RETURN_HOLD: Duration = Duration::from_secs(60);
/// A hold that starts within this long of his last return doubles the one before; after it, the hold is a minute again.
pub const CALM: Duration = Duration::from_secs(15 * 60);
/// The longest hold.
pub const HOLD_MAX: Duration = Duration::from_secs(16 * 60);
/// Jarvis reloads between replies only: nothing spoken for this long (a reply's lines follow each other closely).
pub const QUIET: Duration = Duration::from_secs(3);
/// The policy samples at most this often (the app's tick runs on every capture event).
pub const SAMPLE_EVERY: Duration = Duration::from_secs(1);
/// `kern.memorystatus_vm_pressure_level` bits.
pub const WARN: i64 = 2;
pub const CRITICAL: i64 = 4;
/// A need file without `until` lasts this long from its last write; no need file lasts longer than `NEED_MAX`.
pub const NEED_DEFAULT: Duration = Duration::from_secs(2 * 3600);
pub const NEED_MAX: Duration = Duration::from_secs(12 * 3600);
// --- arsenal-yield review fix 4 (night 1110) ---
/// An ask (`"yield": true`) is a lease: it counts at most this long after its last write, whatever its `until`, so an
/// Arsenal that stops renewing it (it hung, or the model it loaded sits idle) holds Jarvis out no longer than this.
/// Arsenal writes 60 s and renews every 20 s while its Load waits or loads and while a run of the model runs.
pub const YIELD_LEASE_MAX: Duration = Duration::from_secs(90);
/// A writer's recorded start time matches the live process's within this (the two clocks round differently).
pub const START_SLACK: f64 = 1.0;

/// One reading of the Mac.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sample {
    /// Memory in use, Activity Monitor's way: app memory + wired + compressed.
    pub used: u64,
    /// The sum of the live needs jobs declared (bytes they are about to take).
    pub need: u64,
    /// Who declared them, for the log ("Arsenal locomotive restore").
    pub why: Vec<String>,
    pub pressure: i64,
    /// Free + inactive, as the sidecar's admission counts it; None when not read (fakes).
    pub available: Option<u64>,
    // --- arsenal-yield (night 1110): jobs that asked Heimdall to yield its memory ---
    /// Who asked Heimdall to make room (need files with `"yield": true`, docs/personal/arsenal-yield.md): Jarvis gives way
    /// whatever the line says, and returns only once no such need is live.
    pub yield_for: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Nothing to do: Jarvis stays (or, not held for memory, loads as usual).
    Stay,
    /// Unload Jarvis now, for this reason; Phonon S speaks meanwhile.
    GiveWay(String),
    /// Jarvis stays unloaded for memory.
    Hold,
    /// Memory is back and has stayed back: reload Jarvis.
    Return,
}

/// GB as Activity Monitor shows them (GiB), the unit of the memory line, in every reason and log line.
pub fn gb(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / GIB as f64)
}

/// `LINE` in whole GB (GiB), as every reason and log line names it.
pub fn line_gb() -> u64 {
    LINE / GIB
}

/// Why `sample` says Jarvis must go, if it does.
pub fn over_line(sample: &Sample) -> Option<String> {
    // arsenal-yield: a job that asked for room (Arsenal's own admission refused its load) is answered at once.
    if !sample.yield_for.is_empty() {
        return Some(format!("{} asked for room. Jarvis unloaded to free memory; Phonon S speaks.", sample.yield_for.join(", ")));
    }
    if sample.pressure & (WARN | CRITICAL) != 0 {
        let level = if sample.pressure & CRITICAL != 0 { "critical" } else { "warning" };
        return Some(format!("System memory pressure ({level}). Jarvis unloaded to free memory; Phonon S speaks."));
    }
    if sample.used.saturating_add(sample.need) > LINE {
        let need = if sample.need > 0 {
            let why = if sample.why.is_empty() { String::new() } else { format!(" for {}", sample.why.join(", ")) };
            format!(" plus {} GB needed{why}", gb(sample.need))
        } else {
            String::new()
        };
        return Some(format!("Memory would pass {} GB ({} GB in use{need}). Jarvis unloaded to free memory; Phonon S speaks.",
            line_gb(), gb(sample.used)));
    }
    None
}

/// Why loading Jarvis (`jarvis` bytes) now would itself pass the line, if it would.
pub fn no_room(sample: &Sample, jarvis: u64) -> Option<String> {
    let after = sample.used.saturating_add(sample.need).saturating_add(jarvis);
    (after > LINE).then(|| format!("Not enough room under {} GB for Jarvis ({} GB in use{}). Phonon S speaks.", line_gb(), gb(sample.used),
        if sample.need > 0 { format!(" plus {} GB needed", gb(sample.need)) } else { String::new() }))
}

/// Memory is back with room for Jarvis (`jarvis` bytes) and the margin, the sidecar would admit him, at normal
/// pressure.
pub fn back(sample: &Sample, jarvis: u64) -> bool {
    sample.pressure & (WARN | CRITICAL) == 0
        && sample.yield_for.is_empty()
        && sample.used.saturating_add(sample.need).saturating_add(jarvis).saturating_add(RETURN_MARGIN) <= LINE
        && sample.available.is_none_or(|free| free >= ADMISSION)
}

// ---- night1208 voice: Toby's pick of Jarvis (bug note 2026-12-07T23-06-34) ----
/// Why the engine would refuse to load Jarvis now (free + inactive under `ADMISSION`), if it would. 7 Dec 23:04:32: with
/// 48.1 GB in use the line let a load start, and the engine refused it at once ("Need 55 GB available before loading
/// Drama 3"); the load is no longer started, and the hold says why.
pub fn no_admission(sample: &Sample) -> Option<String> {
    sample.available.filter(|free| *free < ADMISSION).map(|free| format!(
        "Not enough free memory for Jarvis ({} GB free, he needs {} GB). Phonon S speaks.", gb(free), gb(ADMISSION)))
}
/// What Toby choosing Jarvis (the menu, the agent's settings tool, the phone) does to a memory hold (`Policy::pick`).
#[derive(Clone, Debug, PartialEq)]
pub enum Pick {
    /// No hold: he loads as usual.
    Free,
    /// He was held, and memory has room for him now: the hold ends at once (no waiting out its hysteresis: Toby asked).
    Released,
    /// Still no room: why, as the log and the island say it.
    Held(String),
}
// ---- end ----

#[derive(Debug, Default)]
pub struct Policy {
    /// Why Jarvis is held out for memory.
    held: Option<String>,
    /// Since when memory has been back without a break.
    back_since: Option<Instant>,
    /// Holds that each began within `CALM` of his last return: the hold is `RETURN_HOLD` doubled this many times.
    strikes: u32,
    /// When he was last allowed back.
    returned_at: Option<Instant>,
    /// Memory in use at the last reading while he was resident.
    resident_used: Option<u64>,
    /// He stopped being resident while held: memory in use just before, and when.
    unloaded: Option<(u64, Instant)>,
    /// The most memory a give-way freed in this run of holds (reset with the strikes).
    freed: u64,
    /// When the current hold began, and the most memory jobs declared during it (bug note 2026-11-08T02-03-44).
    held_at: Option<Instant>,
    held_need: u64,
    /// The last return: how long he was held out, and whether a job had released its need by then.
    last_return: Option<(Duration, bool)>,
}

impl Policy {
    /// `resident`: Jarvis is loaded (or still finishing a line before he gives way). `quiet_for`: how long nothing
    /// has been spoken; None while a line is being spoken.
    pub fn decide(&mut self, sample: &Sample, resident: bool, quiet_for: Option<Duration>, now: Instant) -> Action {
        self.decide_exiting(sample, resident, false, quiet_for, now)
    }
    /// `decide`, with `exiting`: his own stopped worker has not exited yet, so the memory in use still holds his
    /// size. Not resident and not held, his size is taken off the reading before a hold is considered: counted, it
    /// held his own reload (16 Nov 11:53, a 4 min hold logged in the same millisecond as the kill; 21:26, 2 min). A
    /// declared need or pressure still holds him; a hold already under way, and a give-way, go on as before.
    pub fn decide_exiting(&mut self, sample: &Sample, resident: bool, exiting: bool, quiet_for: Option<Duration>, now: Instant) -> Action {
        if !(exiting && !resident && self.held.is_none()) {
            return self.decide_on(sample, resident, quiet_for, now);
        }
        // His leaving worker's memory is not free yet either (night1208: the admission check reads `available`).
        let own = Sample { used: sample.used.saturating_sub(self.jarvis_bytes()),
            available: sample.available.map(|a| a.saturating_add(self.jarvis_bytes())), ..sample.clone() };
        let action = self.decide_on(&own, resident, quiet_for, now);
        // A hold still found says what the Mac really reads, so the log and the island never show the lowered figure.
        if let (Some(_), Some(real)) = (&self.held, over_line(sample)) {
            self.held = Some(real);
        }
        action
    }
    fn decide_on(&mut self, sample: &Sample, resident: bool, quiet_for: Option<Duration>, now: Instant) -> Action {
        self.measure(sample, resident, now);
        if self.held.is_some() {
            self.held_need = self.held_need.max(sample.need);
        }
        if resident {
            if let Some(reason) = over_line(sample) {
                self.hold(reason.clone(), now);
                self.held_need = self.held_need.max(sample.need);
                return Action::GiveWay(reason);
            }
            // Resident while held: the give-way is still waiting for his line to end.
            if let Some(reason) = &self.held {
                return Action::GiveWay(reason.clone());
            }
            return Action::Stay;
        }
        if self.held.is_none() {
            // Not loaded and not held: he loads as usual, unless loading him would itself pass the line (or pressure
            // is up), which would only unload him again.
            // night1208 voice (bug note 2026-12-07T23-06-34): nor would the engine's own admission refuse it.
            match over_line(sample).or_else(|| no_room(sample, self.jarvis_bytes())).or_else(|| no_admission(sample)) {
                Some(reason) => {
                    self.hold(reason, now);
                    self.held_need = sample.need;
                }
                None => return Action::Stay,
            }
        }
        if !back(sample, self.jarvis_bytes()) {
            self.back_since = None;
            return Action::Hold;
        }
        let since = *self.back_since.get_or_insert(now);
        // A released need (file deleted, or `until` in the past) is seen at the next reading, but the hold is still
        // waited out: a job that releases one need often loads the next at once (8 Nov 01:39, BF16 released for an
        // int8 load), and a reload in between would only unload him again.
        let released = self.released(sample);
        if now.duration_since(since) >= self.hold_for() && quiet_for.is_some_and(|q| q >= QUIET) {
            self.last_return = Some((self.held_at.map_or(Duration::ZERO, |at| now.duration_since(at)), released));
            self.held = None;
            self.held_at = None;
            self.held_need = 0;
            self.back_since = None;
            self.returned_at = Some(now);
            return Action::Return;
        }
        Action::Hold
    }
    /// Jarvis left for memory (a give-way, the sidecar's own guard, or a refusal at load): he stays away until memory
    /// is back. A new hold within `CALM` of his last return doubles the hold; after a calm period it is a minute again.
    pub fn hold(&mut self, reason: String, now: Instant) {
        if self.held.is_none() {
            self.back_since = None;
            self.held_at = Some(now);
            self.held_need = 0;
            if self.returned_at.is_some_and(|at| now.duration_since(at) < CALM) {
                self.strikes = self.strikes.saturating_add(1);
            } else {
                self.strikes = 0;
                self.freed = 0;
            }
        }
        self.held = Some(reason);
    }
    pub fn held(&self) -> Option<&str> {
        self.held.as_deref()
    }
    // ---- night1208 voice (bug note 2026-12-07T23-06-34) ----
    /// Toby chose Jarvis (7 Dec 23:05:06: he clicked Drama again while Jarvis was held, and nothing happened until the
    /// hold had been waited out 45 s later; the lines between came in Phonon S). Held, with room for him now by the
    /// same rule as a return (`back`), the hold ends at once; without room it stays, and says why.
    pub fn pick(&mut self, sample: &Sample, now: Instant) -> Pick {
        let Some(held) = self.held.clone() else { return Pick::Free };
        if !back(sample, self.jarvis_bytes()) {
            let why = over_line(sample).or_else(|| no_room(sample, self.jarvis_bytes() + RETURN_MARGIN)).or_else(|| no_admission(sample)).unwrap_or(held);
            return Pick::Held(why);
        }
        self.last_return = Some((self.held_at.map_or(Duration::ZERO, |at| now.duration_since(at)), self.released(sample)));
        self.held = None;
        self.held_at = None;
        self.held_need = 0;
        self.back_since = None;
        self.returned_at = Some(now);
        Pick::Released
    }
    // ---- end ----
    /// How long the current hold has lasted.
    pub fn held_for(&self, now: Instant) -> Option<Duration> {
        self.held_at.map(|at| now.duration_since(at))
    }
    /// A job declared memory during this hold and has since released some of it.
    pub fn released(&self, sample: &Sample) -> bool {
        self.held.is_some() && self.held_need > 0 && sample.need < self.held_need
    }
    /// The last return: how long he was held out, and whether a job had released its need by then.
    pub fn last_return(&self) -> Option<(Duration, bool)> {
        self.last_return
    }
    /// How long memory must stay back before he returns from this hold.
    pub fn hold_for(&self) -> Duration {
        RETURN_HOLD.saturating_mul(1u32 << self.strikes.min(10)).min(HOLD_MAX)
    }
    /// What Jarvis is taken to need: the most a give-way freed lately, never under `JARVIS_BYTES`.
    pub fn jarvis_bytes(&self) -> u64 {
        self.freed.max(JARVIS_BYTES)
    }
    /// Memory actually freed when he stops being resident while held: in use just before, less the lowest reading in
    /// the `FREED_WINDOW` after.
    fn measure(&mut self, sample: &Sample, resident: bool, now: Instant) {
        if resident {
            self.resident_used = Some(sample.used);
            self.unloaded = None;
            return;
        }
        if let Some(before) = self.resident_used.take() {
            if self.held.is_some() {
                self.unloaded = Some((before, now));
            }
        }
        if let Some((before, at)) = self.unloaded {
            if now.duration_since(at) > FREED_WINDOW {
                self.unloaded = None;
            } else {
                self.freed = self.freed.max(before.saturating_sub(sample.used).min(JARVIS_MAX));
            }
        }
    }
}

/// Where readings come from; tests inject fakes.
pub trait Source: Send {
    fn sample(&mut self) -> Result<Sample>;
}

/// The policy with its source, sampled at most every `SAMPLE_EVERY`.
pub struct Gate {
    source: Box<dyn Source>,
    pub policy: Policy,
    sampled: Option<(Instant, Sample)>,
    /// A failed reading is logged once; the sidecar's own guard still protects memory (it fails closed).
    pub failing: Option<String>,
    clock: Box<dyn Fn() -> Instant + Send>,
    /// The last reading was taken while his own stopped worker was leaving: the next tick reads afresh.
    stale: bool,
}

impl Gate {
    pub fn new(source: Box<dyn Source>) -> Self {
        Self { source, policy: Policy::default(), sampled: None, failing: None, clock: Box::new(Instant::now), stale: false }
    }
    /// Tests: the time the gate's holds are counted in.
    pub fn with_clock(mut self, clock: Box<dyn Fn() -> Instant + Send>) -> Self {
        self.clock = clock;
        self
    }
    pub fn now(&self) -> Instant {
        (self.clock)()
    }
    /// The app's: native readings and the needs folder in Heimdall's data directory.
    pub fn native(data: &Path) -> Self {
        Self::new(Box::new(Native { needs: Needs::new(data.join(NEEDS_DIR)) }))
    }
    pub fn tick(&mut self, resident: bool, quiet_for: Option<Duration>, now: Instant) -> Action {
        self.tick_exiting(resident, false, quiet_for, now)
    }
    /// `tick`, with `exiting` (`Policy::decide_exiting`). A reading taken while his stopped worker is still leaving is
    /// not kept: the first tick after it has exited reads memory afresh.
    pub fn tick_exiting(&mut self, resident: bool, exiting: bool, quiet_for: Option<Duration>, now: Instant) -> Action {
        let action = self.tick_sampled(resident, exiting, quiet_for, now);
        // Kept for the log (`last`), but read afresh at the next tick.
        self.stale |= exiting;
        action
    }
    fn tick_sampled(&mut self, resident: bool, exiting: bool, quiet_for: Option<Duration>, now: Instant) -> Action {
        let fresh = !std::mem::take(&mut self.stale) && self.sampled.as_ref().is_some_and(|(at, _)| now.duration_since(*at) < SAMPLE_EVERY);
        if !fresh {
            match self.source.sample() {
                Ok(sample) => {
                    self.failing = None;
                    self.sampled = Some((now, sample));
                }
                Err(error) => {
                    // Fail open: a reading that cannot be taken keeps Jarvis as he is; never a reload on no data.
                    self.failing = Some(format!("{error:#}"));
                    self.sampled = None;
                    return if self.policy.held().is_some() { Action::Hold } else { Action::Stay };
                }
            }
        }
        let sample = self.sampled.as_ref().map(|(_, s)| s.clone()).unwrap_or_default();
        self.policy.decide_exiting(&sample, resident, exiting, quiet_for, now)
    }
    // ---- night1208 voice (bug note 2026-12-07T23-06-34) ----
    /// Toby chose Jarvis: a fresh reading, and the policy's `pick` on it. None when memory cannot be read (the hold
    /// stays as it is).
    pub fn pick(&mut self) -> Option<(Pick, Sample)> {
        let now = self.now();
        match self.source.sample() {
            Ok(sample) => {
                self.failing = None;
                self.stale = false;
                self.sampled = Some((now, sample.clone()));
                Some((self.policy.pick(&sample, now), sample))
            }
            Err(error) => {
                self.failing = Some(format!("{error:#}"));
                None
            }
        }
    }
    // ---- end ----
    /// The last reading, for the log.
    pub fn last(&self) -> Option<&Sample> {
        self.sampled.as_ref().map(|(_, s)| s)
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Declared needs.

/// The folder in Heimdall's data directory where jobs declare memory they are about to take.
pub const NEEDS_DIR: &str = "memory-needs";

/// One declaration: `<name>.json` with `{"gb": 40, "why": "Arsenal locomotive restore", "until": <unix seconds>}`
/// (`bytes` instead of `gb` also works). It counts until `until`, or `NEED_DEFAULT` after its last write, and never
/// longer than `NEED_MAX` after it; delete the file when the job ends (the approval hook lets a job delete exactly
/// these files, `deny::memory_need` in emergency-cli), or write `until` in the past, which counts as released at the
/// next reading; Jarvis returns once memory has stayed back for the hold (`Policy::hold_for`). Malformed files are ignored.
pub struct Needs {
    pub dir: PathBuf,
}

impl Needs {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }
    /// The live needs: (bytes, why).
    pub fn live(&self, now: SystemTime) -> Vec<(u64, String)> {
        Self::split(self.scan(now)).0
    }
    // --- arsenal-yield (night 1110) ---
    /// The live needs that ask Heimdall to yield (`"yield": true`): their `why (file)`, sorted.
    pub fn asking(&self, now: SystemTime) -> Vec<String> {
        Self::split(self.scan(now)).1
    }
    /// One walk of the folder, each file read and parsed once: every live need as (bytes, `why (file)`, asks to yield).
    fn scan(&self, now: SystemTime) -> Vec<(u64, String, bool)> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else { return Vec::new() };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Ok(written) = entry.metadata().and_then(|m| m.modified()) else { continue };
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            let Ok(value) = serde_json::from_str::<Value>(&text) else { continue };
            if let Some((bytes, why)) = need_of(&value, written, now, &writer_alive) {
                // The file's name always, so a log line says which file to release (bug note 2026-11-08T02-03-45).
                let file = path.file_name().and_then(|s| s.to_str()).unwrap_or("a job").to_owned();
                out.push((bytes, why.map_or(file.clone(), |why| format!("{why} ({file})")), value["yield"].as_bool() == Some(true)));
            }
        }
        out
    }
    /// A scan as the live needs sorted by why, and the asks to yield sorted.
    fn split(all: Vec<(u64, String, bool)>) -> (Vec<(u64, String)>, Vec<String>) {
        let mut asking: Vec<String> = all.iter().filter(|n| n.2).map(|n| n.1.clone()).collect();
        asking.sort();
        let mut live: Vec<(u64, String)> = all.into_iter().map(|(bytes, why, _)| (bytes, why)).collect();
        live.sort_by(|a, b| a.1.cmp(&b.1));
        (live, asking)
    }
}

/// arsenal-yield: a live need file that asks Heimdall to yield (`"yield": true`): `Some(why)`; anything else None.
pub fn parse_yield(text: &str, written: SystemTime, now: SystemTime) -> Option<Option<String>> {
    parse_yield_with(text, written, now, &writer_alive)
}
/// `parse_yield` with the writer's liveness check given (tests).
pub fn parse_yield_with(text: &str, written: SystemTime, now: SystemTime, alive: &dyn Fn(u32, Option<f64>) -> bool) -> Option<Option<String>> {
    let value: Value = serde_json::from_str(text).ok()?;
    if value["yield"].as_bool() != Some(true) {
        return None;
    }
    need_of(&value, written, now, alive).map(|(_, why)| why)
}

/// arsenal-yield review fix 4: a need file that names its writer (`pid`, and `pid_start`, the writer's start in unix
/// seconds) counts only while that very process lives: a crashed or force-quit Arsenal's ask is gone at the next
/// reading, and a pid reused by another process (its start differs) does not keep it. Files without `pid` are not
/// checked (Vella, Arsenal's commands, older writers).
pub fn writer_alive(pid: u32, start: Option<f64>) -> bool {
    if !crate::compute_flag::pid_alive(pid) {
        return false;
    }
    match (start, process_start(pid)) {
        (Some(want), Some(have)) => (want - have).abs() <= START_SLACK,
        // No start recorded, or not readable for this pid (another user's process): the pid alone decides.
        _ => true,
    }
}

/// When process `pid` started, in unix seconds (`proc_pidinfo` PROC_PIDTBSDINFO); None when it cannot be read.
#[cfg(target_os = "macos")]
pub fn process_start(pid: u32) -> Option<f64> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    let got = unsafe { libc::proc_pidinfo(pid as i32, libc::PROC_PIDTBSDINFO, 0, &mut info as *mut _ as *mut libc::c_void, size) };
    (got == size).then(|| info.pbi_start_tvsec as f64 + info.pbi_start_tvusec as f64 / 1e6)
}
#[cfg(not(target_os = "macos"))]
pub fn process_start(_pid: u32) -> Option<f64> {
    None
}

/// One need file's (bytes, why) while it is live at `now`.
pub fn parse_need(text: &str, written: SystemTime, now: SystemTime) -> Option<(u64, Option<String>)> {
    parse_need_with(text, written, now, &writer_alive)
}
/// `parse_need` with the writer's liveness check given (tests).
pub fn parse_need_with(text: &str, written: SystemTime, now: SystemTime, alive: &dyn Fn(u32, Option<f64>) -> bool) -> Option<(u64, Option<String>)> {
    need_of(&serde_json::from_str(text).ok()?, written, now, alive)
}
/// A parsed need file's live need: (bytes, why).
fn need_of(value: &Value, written: SystemTime, now: SystemTime, alive: &dyn Fn(u32, Option<f64>) -> bool) -> Option<(u64, Option<String>)> {
    let bytes = match (value["bytes"].as_u64(), value["gb"].as_f64()) {
        (Some(bytes), _) => bytes,
        // GB as Activity Monitor and the memory line count them (GiB).
        (None, Some(gb)) if gb.is_finite() && gb > 0. => (gb * GIB as f64) as u64,
        _ => return None,
    };
    let secs = |t: SystemTime| t.duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.);
    let mut cap = secs(written) + NEED_MAX.as_secs_f64();
    // arsenal-yield review fix 4: an ask is a lease the writer renews.
    if value["yield"].as_bool() == Some(true) {
        cap = cap.min(secs(written) + YIELD_LEASE_MAX.as_secs_f64());
    }
    let until = value["until"].as_f64().unwrap_or(secs(written) + NEED_DEFAULT.as_secs_f64()).min(cap);
    if bytes == 0 || secs(now) >= until {
        return None;
    }
    if let Some(pid) = value["pid"].as_u64() {
        if pid > u32::MAX as u64 || !alive(pid as u32, value["pid_start"].as_f64()) {
            return None;
        }
    }
    let why = value["why"].as_str().map(|s| s.chars().take(80).collect());
    Some((bytes, why))
}

// ---------------------------------------------------------------------------------------------------------------
// Native readings.

#[allow(non_upper_case_globals)]
extern "C" {
    fn mach_host_self() -> u32;
    static mach_task_self_: u32;
    fn mach_port_deallocate(task: u32, name: u32) -> i32;
    fn host_statistics64(host: u32, flavor: i32, info: *mut i32, count: *mut u32) -> i32;
}

const HOST_VM_INFO64: i32 = 4;
/// `vm_statistics64` through `internal_page_count` (mach/vm_statistics.h).
const VM_BYTES: usize = 144;
const VM_FREE: usize = 0;
const VM_INACTIVE: usize = 8;
const VM_WIRE: usize = 12;
const VM_PURGEABLE: usize = 88;
const VM_COMPRESSOR: usize = 128;
const VM_INTERNAL: usize = 140;

/// Activity Monitor's "Memory Used" from a `host_statistics64(HOST_VM_INFO64)` result: app memory (internal pages
/// less purgeable ones) + wired + compressed, in bytes.
pub fn used_from(status: i32, raw: &[i32], count: u32, page: u64) -> Result<u64> {
    if status != 0 || (count as usize) * 4 < VM_BYTES {
        bail!("host_statistics64(HOST_VM_INFO64) failed");
    }
    let at = |offset: usize| raw[offset / 4] as u32 as u64;
    let app = at(VM_INTERNAL).saturating_sub(at(VM_PURGEABLE));
    Ok((app + at(VM_WIRE) + at(VM_COMPRESSOR)) * page)
}

/// Free + inactive pages in bytes, as the sidecar's admission counts available memory (psutil's macOS `available`,
/// `crates/drama-engine/src/memory.rs` `available_from`).
pub fn available_from(status: i32, raw: &[i32], count: u32, page: u64) -> Result<u64> {
    if status != 0 || (count as usize) * 4 < VM_INACTIVE + 4 {
        bail!("host_statistics64(HOST_VM_INFO64) failed");
    }
    let at = |offset: usize| raw[offset / 4] as u32 as u64;
    Ok((at(VM_FREE) + at(VM_INACTIVE)) * page)
}

/// Memory in use and available (free + inactive), from one reading.
pub fn vm_bytes() -> Result<(u64, u64)> {
    let mut raw = [0i32; 64];
    let mut count = raw.len() as u32;
    let host = unsafe { mach_host_self() };
    let status = unsafe { host_statistics64(host, HOST_VM_INFO64, raw.as_mut_ptr(), &mut count) };
    unsafe { mach_port_deallocate(mach_task_self_, host) };
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64;
    Ok((used_from(status, &raw, count, page)?, available_from(status, &raw, count, page)?))
}

pub fn used_bytes() -> Result<u64> {
    Ok(vm_bytes()?.0)
}

pub fn pressure() -> Result<i64> {
    let mut value: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>();
    let failed = unsafe {
        libc::sysctlbyname(c"kern.memorystatus_vm_pressure_level".as_ptr(), &mut value as *mut _ as *mut libc::c_void,
            &mut size, std::ptr::null_mut(), 0)
    };
    if failed != 0 {
        bail!("Cannot read system memory pressure");
    }
    Ok(value as i64)
}

pub struct Native {
    pub needs: Needs,
}

impl Source for Native {
    fn sample(&mut self) -> Result<Sample> {
        let now = SystemTime::now();
        let (needs, yield_for) = Needs::split(self.needs.scan(now));
        let (used, available) = vm_bytes()?;
        Ok(Sample {
            used,
            need: needs.iter().map(|(b, _)| *b).sum(),
            why: needs.into_iter().map(|(_, w)| w).collect(),
            pressure: pressure()?,
            available: Some(available),
            yield_for,
        })
    }
}

#[cfg(test)]
#[path = "memory_line_tests.rs"]
mod tests;
