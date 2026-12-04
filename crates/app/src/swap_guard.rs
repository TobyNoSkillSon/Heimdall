//! The swap guard (bug note 2026-12-02T03-17-44): during a swap surge (`resource_watch::SwapWatch`, +5 GB in 5 min),
//! one large process is paused with SIGSTOP when a crewmate or a delegated task started it, and the agent is told once,
//! so it can resume it (`kill -CONT`) or end it (`kill -KILL`).
//!
//! Which one (review 1203 #3): the Mac's `CANDIDATES` largest processes by resident size and by footprint are read,
//! those this guard already paused are skipped, and of the ones it may pause the one whose footprint grew most in the
//! surge window (`History`, at least `GREW`) is chosen, else the largest. The first version looked only at the Mac's
//! largest process, so a crewmate's runaway job under one of the user's big apps was never paused. One pause at a time: a
//! second process is paused only after the agent was told of the first (`Guard::told`).
//!
//! On 2 Dec at about 03:15 one PaddleOCR-VL training step of a crewmate's run (python3.12) asked for about 340 GB, and
//! macOS swap went from 2.6 GB to 78.6 GB before the process died; the user's rule is no swap growth. A warning alone
//! cannot stop growth that fast: only pausing the process can.
//!
//! Whose process it is comes from the T3 thread it runs for: T3 sets `T3CODE_THREAD_ID` in the environment of every
//! provider it starts (`heimdall_emergency::approvals::THREAD_ENV`), and every command an agent runs inherits it. The
//! guard reads it from the process (or its nearest ancestor that has it) and pauses only when that thread is on a
//! positive list (`Roster`): an active crewmate's thread (`agent/crew.sqlite`), a delegated task's
//! (`agent/t3-workers.sqlite`, kind `task`), or a `delegate_task` child of one of them. Review 1203 #1: the first
//! version used the approval hook's record of Heimdall's threads, which every `t3_thread_launch` writes, so the relay,
//! Loki and the personas counted as crew whenever the separate relay list missed them. Never paused: the relay (every
//! record of its thread), Loki, a persona, any thread on neither list, Heimdall's own processes, anything with no T3
//! thread (the user's apps, Terminal, the system), and anything a thread of the user's own started. Unknown means no pause.
//! `Settings::swap_guard_off` turns the pausing off; the warning stays.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// The Mac's largest process as read during a surge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Top {
    pub pid: u32,
    pub name: String,
    pub path: String,
    /// Physical footprint (Activity Monitor's Memory column): it counts pages gone to swap or the compressor, so the
    /// process that is filling swap stays the largest while its pages leave RAM.
    pub footprint: u64,
    /// Resident size: what it holds in RAM now.
    pub resident: u64,
    /// When it started (`proc_bsdinfo`'s `pbi_start`, seconds and microseconds), or None when it cannot be read.
    pub start: Option<(u64, u64)>,
}

/// Who a pid is (review 1203 #2): its start time and executable. A pid macOS hands to a new process after the old one
/// exits has another start time, so a pause aimed at the old one never lands on the new one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub start: (u64, u64),
    pub path: String,
}

impl Top {
    /// Its identity as read when it was chosen; None when either part is unknown (never paused then).
    pub fn identity(&self) -> Option<Identity> {
        self.start.filter(|_| !self.path.is_empty()).map(|start| Identity { start, path: self.path.clone() })
    }
}

/// What the guard asks of macOS; tests stand in for it.
pub trait Os {
    /// The pid's identity now, or None when it cannot be read (gone, or not this user's).
    fn identity(&self, pid: u32) -> Option<Identity>;
    fn stop(&self, pid: u32) -> std::io::Result<()>;
    fn resume(&self, pid: u32);
    fn stopped(&self, pid: u32) -> bool;
}

/// The real Mac.
pub struct Live;

impl Os for Live {
    fn identity(&self, pid: u32) -> Option<Identity> {
        let info = bsd(pid)?;
        let path = ui::memory::path(pid);
        (!path.is_empty()).then_some(Identity { start: (info.pbi_start_tvsec, info.pbi_start_tvusec), path })
    }
    fn stop(&self, pid: u32) -> std::io::Result<()> {
        if unsafe { libc::kill(pid as i32, libc::SIGSTOP) } != 0 { return Err(std::io::Error::last_os_error()); }
        Ok(())
    }
    fn resume(&self, pid: u32) {
        unsafe { libc::kill(pid as i32, libc::SIGCONT) };
    }
    fn stopped(&self, pid: u32) -> bool { stopped(pid) }
}

/// Heimdall's own processes: its tree and anything running from its app bundle (the `heimdall-emergency mcp` server
/// under every agent).
#[derive(Clone, Debug, Default)]
pub struct Own {
    pub pids: BTreeSet<u32>,
    /// The app bundle's folder (`…/Heimdall T3.app/`), or empty when not run from a bundle.
    pub bundle: String,
}

impl Own {
    pub fn holds(&self, top: &Top) -> bool {
        self.pids.contains(&top.pid) || (!self.bundle.is_empty() && top.path.starts_with(&self.bundle))
    }
}

/// What the guard did with the largest process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Paused now; the thread that started it.
    Paused { thread: String },
    /// Paused at an earlier warning of this surge: told already.
    StillPaused,
    /// Left running, and why (said in the notice).
    Left(&'static str),
    /// SIGSTOP failed.
    Failed(String),
}

pub const LEFT_OFF: &str = "the guard is off (Settings swap_guard_off)";
pub const LEFT_HEIMDALL: &str = "it is Heimdall's own";
pub const LEFT_NO_THREAD: &str = "no agent started it (one of the user's apps or the system's)";
pub const LEFT_NOT_CREW: &str = "a thread that is not one of Heimdall's crewmates or delegated tasks started it";
pub const LEFT_RELAY: &str = "the relay's own thread started it";
pub const LEFT_UNKNOWN: &str = "its start time or executable could not be read, so it cannot be told apart from a new process with its pid";
pub const LEFT_CHANGED: &str = "it ended and its pid now belongs to another process";
pub const LEFT_UNTOLD: &str = "the guard pauses one process at a time, and the agent has not been told of the last one yet";

/// How many of the largest processes (by resident size, and by footprint) a surge looks at.
pub const CANDIDATES: usize = 8;
/// Growth in the surge window that makes a process the one filling swap (else the largest is chosen).
pub const GREW: u64 = 1 << 30;

/// The threads whose processes may be paused, read from Heimdall's data folder at each surge (review 1203 #1).
#[derive(Clone, Debug, Default)]
pub struct Roster {
    /// Active crewmates' threads (`agent/crew.sqlite`; a retired crewmate's old thread is not crew).
    pub crew: BTreeSet<String>,
    /// Delegated tasks' threads (`agent/t3-workers.sqlite`, kind `task`): `delegate_task` and `t3_worker_start`.
    pub tasks: BTreeSet<String>,
    /// Never paused whatever the lists say: every record of the relay's thread, and Loki's.
    pub never: BTreeSet<String>,
}

impl Roster {
    pub fn read(data: &Path) -> Self {
        let rows = |file: &str, sql: &str| -> BTreeSet<String> {
            let path = data.join(file);
            if !path.is_file() { return BTreeSet::new(); }
            let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
            let read = || -> rusqlite::Result<BTreeSet<String>> {
                let db = rusqlite::Connection::open_with_flags(&path, flags)?;
                db.busy_timeout(std::time::Duration::from_secs(2))?;
                let mut q = db.prepare(sql)?;
                let found = q.query_map([], |r| r.get::<_, Option<String>>(0))?.filter_map(|r| r.ok().flatten()).map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()).collect();
                Ok(found)
            };
            read().unwrap_or_default()
        };
        let crew = rows("agent/crew.sqlite", "SELECT thread FROM crew WHERE retired_ms IS NULL AND thread IS NOT NULL");
        let tasks = rows("agent/t3-workers.sqlite", "SELECT thread FROM workers WHERE kind='task'");
        let mut never: BTreeSet<String> = BTreeSet::new();
        let mut add = |t: Option<&str>| {
            if let Some(t) = t.map(str::trim).filter(|t| !t.is_empty()) { never.insert(t.to_owned()); }
        };
        let json = |file: &str| std::fs::read(data.join(file)).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()).unwrap_or_default();
        for line in std::fs::read_to_string(data.join(heimdall_emergency::approvals::RELAYS)).unwrap_or_default().lines() { add(Some(line)); }
        add(heimdall_emergency::relay_thread(data).as_deref());
        // The relay's grant and Loki's, read whole: a grant the CLI would refuse still names its thread.
        add(json("emergency/connection.json")["thread"].as_str());
        add(json(heimdall_emergency::PRIVATE_CONNECTION)["thread"].as_str());
        // The emergency state's relay: the one covering, the one being tried, the last one, the one mirrored.
        let state = json("emergency/state.json");
        add(state["thread"].as_str());
        for k in ["trying", "last_thread", "mirrored"] { add(state[k][0].as_str()); }
        add(heimdall_emergency::takeover::read(data).and_then(|m| m.relay_thread).as_deref());
        Self { crew, tasks, never }
    }

    /// Ok(thread) when a process of `thread` may be paused: it, or a `delegate_task` level above it, is a crewmate's or
    /// a delegated task's thread, and neither it nor any level between is the relay's or Loki's.
    pub fn judge(&self, thread: Option<&str>) -> Result<String, &'static str> {
        let Some(thread) = thread.map(str::trim).filter(|t| !t.is_empty()) else { return Err(LEFT_NO_THREAD) };
        if self.never.contains(thread) { return Err(LEFT_RELAY); }
        let mut id = Some(thread.to_owned());
        for _ in 0..8 {
            let Some(t) = id.take() else { break };
            if self.never.contains(&t) { break; }
            if self.crew.contains(&t) || self.tasks.contains(&t) { return Ok(thread.to_owned()); }
            id = heimdall_emergency::approvals::delegate_parent(&t);
        }
        Err(LEFT_NOT_CREW)
    }
}

/// Remembers the processes it paused (by identity, not pid alone), so each is told once.
#[derive(Debug, Default)]
pub struct Guard {
    paused: BTreeMap<u32, Identity>,
    /// The pid paused last, until the agent's notice of it went out (`told`): no second pause before.
    untold: Option<u32>,
}

impl Guard {
    pub fn new() -> Self { Self::default() }

    /// Judges the largest process and pauses it when the rules allow. `thread` is the T3 thread it runs for
    /// (`thread_of`), `roster` who may be paused, `on` the setting.
    /// Review 1203 #2: `top` carries the identity read when it was chosen; it is read again right before SIGSTOP and
    /// right after, and a pid that changed hands in between is resumed at once (SIGCONT) and left alone.
    pub fn act(&mut self, top: &Top, own: &Own, roster: &Roster, thread: Option<&str>, on: bool, os: &dyn Os) -> Outcome {
        if self.still_paused(top.pid, os) { return Outcome::StillPaused; }
        self.paused.remove(&top.pid);
        let thread = match self.judge(top, own, roster, thread, on) {
            Ok(t) => t,
            Err(why) => return Outcome::Left(why),
        };
        if self.untold.is_some() { return Outcome::Left(LEFT_UNTOLD); }
        let Some(chosen) = top.identity() else { return Outcome::Left(LEFT_UNKNOWN) };
        match os.identity(top.pid) {
            None => return Outcome::Left(LEFT_UNKNOWN),
            Some(now) if now != chosen => return Outcome::Left(LEFT_CHANGED),
            Some(_) => {}
        }
        if let Err(e) = os.stop(top.pid) { return Outcome::Failed(e.to_string()); }
        if os.identity(top.pid).as_ref() != Some(&chosen) {
            os.resume(top.pid);
            return Outcome::Left(LEFT_CHANGED);
        }
        self.paused.insert(top.pid, chosen);
        self.untold = Some(top.pid);
        Outcome::Paused { thread }
    }

    /// The agent's notice of the last pause went out: the next surge warning may pause another process.
    pub fn told(&mut self) { self.untold = None; }

    /// One surge warning: of `candidates` (`candidates`), skips the ones this guard paused, judges the rest, and pauses
    /// the one that grew most in the surge window (`growth`, at least `GREW`), else the largest it may pause. Returns
    /// the process the notice names and what was done: the one paused; else one still paused from earlier; else the
    /// largest, and why it was left. None when there are no candidates.
    pub fn surge(&mut self, candidates: &[Top], own: &Own, roster: &Roster, thread_of: &dyn Fn(u32) -> Option<String>, growth: &dyn Fn(&Top) -> u64, on: bool, os: &dyn Os) -> Option<(Top, Outcome)> {
        // Forget pauses that ended (resumed, killed, or the pid reused); the unreported one with them.
        let ended: Vec<u32> = self.paused.keys().copied().filter(|pid| !self.still_paused(*pid, os)).collect();
        for pid in ended { self.paused.remove(&pid); }
        if self.untold.is_some_and(|pid| !self.paused.contains_key(&pid)) { self.untold = None; }

        let largest = candidates.iter().max_by_key(|t| t.footprint)?.clone();
        let (held, fresh): (Vec<&Top>, Vec<&Top>) = candidates.iter().partition(|t| self.paused.contains_key(&t.pid));
        let thread = |t: &Top| if own.holds(t) || !on { None } else { thread_of(t.pid) };
        let judged: Vec<(&Top, Option<String>, Result<String, &'static str>)> = fresh.iter().map(|t| {
            let th = thread(t);
            let verdict = self.judge(t, own, roster, th.as_deref(), on);
            (*t, th, verdict)
        }).collect();
        let eligible: Vec<(&Top, &Option<String>)> = judged.iter().filter(|(_, _, v)| v.is_ok()).map(|(t, th, _)| (*t, th)).collect();
        let grown = eligible.iter().map(|(t, th)| (growth(t), *t, *th)).filter(|(g, _, _)| *g >= GREW).max_by_key(|(g, t, _)| (*g, t.footprint));
        let pick = grown.map(|(_, t, th)| (t, th)).or_else(|| eligible.iter().copied().max_by_key(|(t, _)| t.footprint));
        if let Some((t, th)) = pick {
            let outcome = self.act(t, own, roster, th.as_deref(), on, os);
            return Some((t.clone(), outcome));
        }
        if let Some(t) = held.iter().max_by_key(|t| t.footprint) { return Some(((*t).clone(), Outcome::StillPaused)); }
        let why = judged.iter().find(|(t, _, _)| t.pid == largest.pid).and_then(|(_, _, v)| v.clone().err()).unwrap_or(LEFT_NOT_CREW);
        Some((largest, Outcome::Left(why)))
    }

    /// Whether this guard paused the process now at `pid` (the same identity) and it is still stopped.
    fn still_paused(&self, pid: u32, os: &dyn Os) -> bool {
        self.paused.get(&pid).is_some_and(|id| os.identity(pid).as_ref() == Some(id) && os.stopped(pid))
    }

    /// The rules alone: Ok(thread) when the process may be paused.
    pub fn judge(&self, top: &Top, own: &Own, roster: &Roster, thread: Option<&str>, on: bool) -> Result<String, &'static str> {
        if own.holds(top) || top.pid <= 1 || top.pid == std::process::id() { return Err(LEFT_HEIMDALL); }
        if !on { return Err(LEFT_OFF); }
        roster.judge(thread)
    }
}

/// Whether the process is stopped now (SIGSTOP), from `proc_pidinfo`'s status.
pub fn stopped(pid: u32) -> bool {
    bsd(pid).is_some_and(|i| i.pbi_status == libc::SSTOP)
}

fn bsd(pid: u32) -> Option<libc::proc_bsdinfo> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    let got = unsafe { libc::proc_pidinfo(pid as i32, libc::PROC_PIDTBSDINFO, 0, &mut info as *mut _ as *mut libc::c_void, size) };
    (got == size).then_some(info)
}

/// The T3 thread a process runs for: `T3CODE_THREAD_ID` in its environment, or in its nearest ancestor's. macOS hides
/// the environment of its own platform binaries (`/bin/sleep`, `/bin/zsh`; measured 2 Dec: `kern.procargs2` gives the
/// arguments only), so for those the agent's own process up the tree (`claude`, `codex`) answers.
pub fn thread_of(pid: u32) -> Option<String> {
    let mut pid = pid;
    for _ in 0..32 {
        if pid <= 1 { return None; }
        if let Some(t) = environment(pid).and_then(|env| env_value(&env, heimdall_emergency::approvals::THREAD_ENV)) {
            return Some(t);
        }
        pid = bsd(pid)?.pbi_ppid;
    }
    None
}

/// A process's environment as it started (`sysctl kern.procargs2`); this user's processes only.
pub fn environment(pid: u32) -> Option<Vec<String>> {
    let mut argmax: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>();
    let mut mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
    if unsafe { libc::sysctl(mib.as_mut_ptr(), 2, (&mut argmax as *mut libc::c_int).cast(), &mut size, std::ptr::null_mut(), 0) } != 0 { return None; }
    let mut buffer = vec![0u8; argmax.max(4096) as usize];
    let mut size = buffer.len();
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as libc::c_int];
    if unsafe { libc::sysctl(mib.as_mut_ptr(), 3, buffer.as_mut_ptr().cast(), &mut size, std::ptr::null_mut(), 0) } != 0 { return None; }
    buffer.truncate(size);
    parse_procargs(&buffer)
}

/// `kern.procargs2`'s layout: argc (4 bytes), the executable path, NUL padding, argc arguments, then the environment,
/// each NUL-terminated, ending at an empty string.
pub fn parse_procargs(buffer: &[u8]) -> Option<Vec<String>> {
    let argc = i32::from_ne_bytes(buffer.get(..4)?.try_into().ok()?).max(0) as usize;
    let mut rest = &buffer[4..];
    let path_end = rest.iter().position(|b| *b == 0)?;
    rest = &rest[path_end..];
    let start = rest.iter().position(|b| *b != 0).unwrap_or(rest.len());
    rest = &rest[start..];
    let mut strings = rest.split(|b| *b == 0);
    for _ in 0..argc { strings.next()?; }
    Some(strings.take_while(|s| !s.is_empty()).map(|s| String::from_utf8_lossy(s).into_owned()).collect())
}

fn env_value(env: &[String], name: &str) -> Option<String> {
    env.iter().find_map(|e| e.strip_prefix(name)?.strip_prefix('=').map(str::to_owned)).filter(|v| !v.is_empty())
}

/// One process's sizes and start, as a scan reads them (its path is read only for candidates).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sample {
    pub pid: u32,
    pub start: Option<(u64, u64)>,
    pub footprint: u64,
    pub resident: u64,
}

/// Every process this user can read: sizes and start time (`proc_pid_rusage`, `proc_pidinfo`; microseconds each).
pub fn scan() -> Vec<Sample> {
    let mut pids = vec![0i32; 8192];
    let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), (pids.len() * 4) as i32) };
    if count <= 0 { return vec![]; }
    pids.truncate((count as usize).min(pids.len()));
    pids.into_iter().filter(|p| *p > 0).filter_map(|pid| {
        let pid = pid as u32;
        let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
        let code = unsafe { libc::proc_pid_rusage(pid as i32, libc::RUSAGE_INFO_V4, &mut info as *mut _ as *mut libc::rusage_info_t) };
        (code == 0).then(|| Sample { pid, start: bsd(pid).map(|b| (b.pbi_start_tvsec, b.pbi_start_tvusec)), footprint: info.ri_phys_footprint, resident: info.ri_resident_size })
    }).collect()
}

/// The `CANDIDATES` largest by resident size and the `CANDIDATES` largest by footprint (a process filling swap keeps
/// its footprint while its pages leave RAM), each once, largest footprint first.
pub fn largest_samples(samples: &[Sample]) -> Vec<Sample> {
    let mut by_resident = samples.to_vec();
    by_resident.sort_by(|a, b| b.resident.cmp(&a.resident));
    let mut by_footprint = samples.to_vec();
    by_footprint.sort_by(|a, b| b.footprint.cmp(&a.footprint));
    let mut out: Vec<Sample> = vec![];
    for s in by_resident.into_iter().take(CANDIDATES).chain(by_footprint.into_iter().take(CANDIDATES)) {
        if !out.iter().any(|o| o.pid == s.pid) { out.push(s); }
    }
    out.sort_by(|a, b| b.footprint.cmp(&a.footprint));
    out
}

/// A surge's candidates (`largest_samples`) with their executables; one whose path cannot be read is left out.
pub fn candidates(samples: &[Sample]) -> Vec<Top> {
    largest_samples(samples).into_iter().filter_map(|s| {
        let path = ui::memory::path(s.pid);
        let name = Path::new(&path).file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
        (!name.is_empty()).then_some(Top { pid: s.pid, name, path, footprint: s.footprint, resident: s.resident, start: s.start })
    }).collect()
}

/// Footprints over the last `window` seconds, so a surge can tell which process grew (review 1203 #3).
#[derive(Debug)]
pub struct History {
    window: f64,
    snaps: std::collections::VecDeque<(f64, std::collections::HashMap<u32, (Option<(u64, u64)>, u64)>)>,
}

impl History {
    pub fn new(window: f64) -> Self { Self { window, snaps: Default::default() } }

    pub fn record(&mut self, now: f64, samples: &[Sample]) {
        self.snaps.retain(|(t, _)| now - t <= self.window && *t <= now);
        self.snaps.push_back((now, samples.iter().map(|s| (s.pid, (s.start, s.footprint))).collect()));
    }

    /// How much `top`'s footprint grew since the oldest reading in the window: from its size then, or all of it when
    /// it started since; 0 when it is not known.
    pub fn growth(&self, top: &Top) -> u64 {
        let Some((at, oldest)) = self.snaps.front() else { return 0 };
        match oldest.get(&top.pid) {
            Some((start, footprint)) if *start == top.start => top.footprint.saturating_sub(*footprint),
            _ if top.start.is_some_and(|s| s.0 as f64 >= *at) => top.footprint,
            _ => 0,
        }
    }
}

/// One process's sizes and path.
#[cfg_attr(not(test), allow(dead_code))]
pub fn read(pid: u32) -> Option<Top> {
    let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    let code = unsafe { libc::proc_pid_rusage(pid as i32, libc::RUSAGE_INFO_V4, &mut info as *mut _ as *mut libc::rusage_info_t) };
    if code != 0 { return None; }
    let path = ui::memory::path(pid);
    let name = Path::new(&path).file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
    let start = bsd(pid).map(|b| (b.pbi_start_tvsec, b.pbi_start_tvusec));
    (!name.is_empty()).then_some(Top { pid, name, path, footprint: info.ri_phys_footprint, resident: info.ri_resident_size, start })
}

/// Heimdall's own processes now.
pub fn own() -> Own {
    let (_, own_exe, processes) = ui::memory::tree();
    let bundle = own_exe.find(".app/").map(|i| own_exe[..i + 5].to_owned()).unwrap_or_default();
    Own { pids: processes.iter().map(|p| p.pid).collect(), bundle }
}

/// The guard's sentence for the agent's surge warning.
pub fn sentence(top: &Top, outcome: &Outcome) -> String {
    let who = format!("{} (pid {})", top.name, top.pid);
    match outcome {
        Outcome::Paused { thread } => format!(
            "Heimdall paused {who} with SIGSTOP: it was started by T3 thread {thread}, one of your crew or tasks. Its memory stays \
             held but swap stops growing. Resume it with `kill -CONT {pid}` only once it can run within memory, or end it \
             with `kill -KILL {pid}`, and tell the crewmate or task that started it.",
            pid = top.pid
        ),
        Outcome::StillPaused => format!("{who} is still paused (SIGSTOP) from the first warning of this surge."),
        Outcome::Left(why) => format!("Heimdall did not pause {who}: {why}."),
        Outcome::Failed(e) => format!("Heimdall could not pause {who}: {e}."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    /// A data folder as Heimdall keeps it: `crew` active crewmates (name, thread), `retired` crewmates' old threads,
    /// `tasks` delegated tasks in the workers ledger, and every launched thread in the approval hook's record (the relay,
    /// Loki, a persona: `t3_thread_launch` writes them all there).
    fn data_with(crew: &[(&str, &str)], retired: &[(&str, &str)], tasks: &[&str], launched: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let store = t3::crew::CrewStore::open(&dir.path().join("agent/crew.sqlite")).unwrap();
        let mate = |name: &str, thread: &str| t3::crew::Mate {
            name: name.into(), role: "trains models".into(), folder: None, model: "claude-opus-5-5".into(), effort: "medium".into(),
            provider: None, brief: None, thread: Some(thread.into()), adopted: true, paused: false, retired_ms: None, last_state: None,
            last_result: None, last_ms: None, lost: None,
        };
        for (name, thread) in crew { store.add(&mate(name, thread)).unwrap(); }
        for (name, thread) in retired {
            store.add(&mate(name, thread)).unwrap();
            rusqlite::Connection::open(dir.path().join("agent/crew.sqlite")).unwrap().execute("UPDATE crew SET retired_ms=1 WHERE name=?", [name]).unwrap();
        }
        let workers = rusqlite::Connection::open(dir.path().join("agent/t3-workers.sqlite")).unwrap();
        workers.execute_batch("CREATE TABLE workers(thread TEXT PRIMARY KEY,run TEXT,status TEXT NOT NULL,kind TEXT NOT NULL DEFAULT 'task')").unwrap();
        for t in tasks { workers.execute("INSERT INTO workers(thread,status) VALUES(?,'running')", [t]).unwrap(); }
        workers.execute("INSERT INTO workers(thread,status,kind) VALUES('watched-thread','running','watch')", []).unwrap();
        heimdall_emergency::approvals::record_threads(dir.path(), launched).unwrap();
        dir
    }

    fn top(pid: u32, path: &str) -> Top {
        let name = Path::new(path).file_name().unwrap().to_string_lossy().into_owned();
        Top { pid, name, path: path.into(), footprint: 341 * GB, resident: 95 * GB, start: Some((1_800_000_000, 7)) }
    }

    const CREW: &str = "crew-passport";
    const TASK: &str = "task-night-build";
    const RELAY: &str = "relay-thread";
    const LOKI: &str = "loki-thread";
    const PERSONA: &str = "persona-hormozi";
    const CHILD: &str = "thread:delegated-task:command%3Acrew-passport%3Adelegate-task%3At1";

    fn roster() -> (tempfile::TempDir, Roster) {
        let data = data_with(&[("Passport", CREW)], &[("Old", "retired-thread")], &[TASK], &[CREW, TASK, RELAY, LOKI, PERSONA]);
        let r = Roster::read(data.path());
        (data, r)
    }

    #[test]
    fn only_a_crew_or_task_process_may_be_paused() {
        let (data, roster) = roster();
        let g = Guard::new();
        let py = top(4242, "/opt/homebrew/bin/python3.12");
        let own = Own { pids: [100, 101].into(), bundle: "/Users/t/Applications/Heimdall T3.app/".into() };
        assert_eq!(g.judge(&py, &own, &roster, Some(CREW), true), Ok(CREW.to_owned()));
        assert_eq!(g.judge(&py, &own, &roster, Some(TASK), true), Ok(TASK.to_owned()));
        // A delegated task of a crewmate is the crew's too, at any depth.
        assert_eq!(g.judge(&py, &own, &roster, Some(CHILD), true), Ok(CHILD.to_owned()));
        let grandchild = "thread:delegated-task:command%3Athread%3Adelegated-task%3Acommand%253Acrew-passport%253Adelegate-task%253At1%3Adelegate-task%3At2";
        assert_eq!(heimdall_emergency::approvals::delegate_parent(grandchild).as_deref(), Some(CHILD));
        assert_eq!(g.judge(&py, &own, &roster, Some(grandchild), true), Ok(grandchild.to_owned()));
        // The user's own: his apps (no thread) and his own T3 threads and their children.
        assert_eq!(g.judge(&py, &own, &roster, None, true), Err(LEFT_NO_THREAD));
        assert_eq!(g.judge(&py, &own, &roster, Some("owner-thread"), true), Err(LEFT_NOT_CREW));
        assert_eq!(g.judge(&py, &own, &roster, Some("thread:delegated-task:command%3Aowner-thread%3Adelegate-task%3Ab"), true), Err(LEFT_NOT_CREW));
        // A retired crewmate's old thread and a watched (not delegated) thread are on neither list.
        assert_eq!(g.judge(&py, &own, &roster, Some("retired-thread"), true), Err(LEFT_NOT_CREW));
        assert_eq!(g.judge(&py, &own, &roster, Some("watched-thread"), true), Err(LEFT_NOT_CREW));
        // Heimdall's own processes, even under a crew thread, and the setting.
        assert_eq!(g.judge(&top(101, "/x/drama3/python3"), &own, &roster, Some(CREW), true), Err(LEFT_HEIMDALL));
        assert_eq!(g.judge(&top(5000, "/Users/t/Applications/Heimdall T3.app/Contents/MacOS/heimdall-emergency"), &own, &roster, Some(CREW), true), Err(LEFT_HEIMDALL));
        assert_eq!(g.judge(&py, &own, &roster, Some(CREW), false), Err(LEFT_OFF));
        drop(data);
    }

    /// Review 1203 #1: every `t3_thread_launch` writes the approval hook's thread record, and the relay list is written
    /// only by the observer for an active relay, so with that list empty the first guard took the relay, Loki and a
    /// persona for crew. Now none of them is on the positive list, whatever the record says, and a relay delegated child
    /// that is not a ledger task is not either.
    #[test]
    fn the_relay_loki_and_personas_are_never_crew_even_with_no_relay_list() {
        let (data, roster) = roster();
        assert!(!data.path().join(heimdall_emergency::approvals::RELAYS).exists(), "no relay list at all");
        for t in [RELAY, LOKI, PERSONA] {
            assert!(heimdall_emergency::approvals::heimdall_thread(data.path(), t), "{t} is in the launch record");
            assert_eq!(roster.judge(Some(t)), Err(LEFT_NOT_CREW), "{t}");
        }
        let relay_child = "thread:delegated-task:command%3Arelay-thread%3Adelegate-task%3Ax";
        assert_eq!(roster.judge(Some(relay_child)), Err(LEFT_NOT_CREW));
        // A relay's delegated task in the ledger is a task.
        let data2 = data_with(&[], &[], &[relay_child], &[RELAY]);
        assert_eq!(Roster::read(data2.path()).judge(Some(relay_child)), Ok(relay_child.to_owned()));
        // An empty data folder: nothing may be paused.
        let empty = tempfile::tempdir().unwrap();
        for t in [CREW, TASK, CHILD, RELAY] { assert_eq!(Roster::read(empty.path()).judge(Some(t)), Err(LEFT_NOT_CREW)); }
    }

    /// Every record of the relay's thread and Loki's is never paused, even when a crew or task list also names it.
    #[test]
    fn every_record_of_the_relay_and_loki_wins_over_the_lists() {
        let names = ["relay-a", "relay-b", "relay-c", "relay-d", "relay-e", "relay-f", "relay-g", "loki"];
        let data = data_with(&[], &[], &names, &[]);
        let d = data.path();
        heimdall_emergency::approvals::record_relays(d, &["relay-a"]).unwrap();
        std::fs::create_dir_all(d.join("emergency")).unwrap();
        std::fs::write(d.join("emergency/connection.json"), r#"{"url":"http://127.0.0.1:1/","token":"t","thread":"relay-b"}"#).unwrap();
        std::fs::write(d.join("emergency/state.json"), r#"{"phase":"covering","thread":"relay-c","trying":["relay-d","claude"],"last_thread":["relay-e","claude",1],"mirrored":["relay-f",3]}"#).unwrap();
        std::fs::write(d.join(heimdall_emergency::takeover::MARKER), r#"{"mcp_server":"heimdall","relay_thread":"relay-g"}"#).unwrap();
        std::fs::create_dir_all(d.join(heimdall_emergency::PRIVATE_CONNECTION).parent().unwrap()).unwrap();
        std::fs::write(d.join(heimdall_emergency::PRIVATE_CONNECTION), r#"{"url":"http://127.0.0.1:2/","token":"t","thread":"loki"}"#).unwrap();
        let roster = Roster::read(d);
        for t in names { assert_eq!(roster.judge(Some(t)), Err(LEFT_RELAY), "{t}"); }
        assert_eq!(roster.judge(Some("thread:delegated-task:command%3Arelay-a%3Adelegate-task%3Ax")), Err(LEFT_NOT_CREW));
    }

    /// The Mac as a script: each identity read takes the next answer (the last one repeats), stops and resumes are
    /// counted.
    struct Script {
        answers: std::cell::RefCell<std::collections::VecDeque<Option<Identity>>>,
        stops: std::cell::RefCell<Vec<u32>>,
        resumes: std::cell::RefCell<Vec<u32>>,
    }
    impl Script {
        fn new(answers: Vec<Option<Identity>>) -> Self {
            Self { answers: std::cell::RefCell::new(answers.into()), stops: Default::default(), resumes: Default::default() }
        }
    }
    impl Os for Script {
        fn identity(&self, _pid: u32) -> Option<Identity> {
            let mut a = self.answers.borrow_mut();
            if a.len() > 1 { a.pop_front().unwrap() } else { a.front().cloned().flatten() }
        }
        fn stop(&self, pid: u32) -> std::io::Result<()> { self.stops.borrow_mut().push(pid); Ok(()) }
        fn resume(&self, pid: u32) { self.resumes.borrow_mut().push(pid); }
        fn stopped(&self, pid: u32) -> bool { self.stops.borrow().contains(&pid) && !self.resumes.borrow().contains(&pid) }
    }

    /// Review 1203 #2: a pid read at the choice may belong to another process by the time SIGSTOP is sent, or right
    /// after. The guard checks the start time and executable before and after, and resumes at once on a change.
    #[test]
    fn a_reused_pid_is_never_left_paused() {
        let (_data, roster) = roster();
        let own = Own::default();
        let py = top(4242, "/opt/homebrew/bin/python3.12");
        let same = py.identity();
        let other = Some(Identity { start: (1_800_000_100, 0), path: "/Applications/Safari.app/Contents/MacOS/Safari".into() });
        let reborn = Some(Identity { start: (1_800_000_100, 0), path: py.path.clone() });

        // Changed hands before SIGSTOP: never sent.
        for before in [other.clone(), reborn.clone(), None] {
            let os = Script::new(vec![before.clone()]);
            let mut g = Guard::new();
            let why = if before.is_none() { LEFT_UNKNOWN } else { LEFT_CHANGED };
            assert_eq!(g.act(&py, &own, &roster, Some(CREW), true, &os), Outcome::Left(why), "{before:?}");
            assert!(os.stops.borrow().is_empty());
        }
        // Changed hands between the check and SIGSTOP: resumed at once, not remembered as paused.
        let os = Script::new(vec![same.clone(), reborn.clone()]);
        let mut g = Guard::new();
        assert_eq!(g.act(&py, &own, &roster, Some(CREW), true, &os), Outcome::Left(LEFT_CHANGED));
        assert_eq!((os.stops.borrow().clone(), os.resumes.borrow().clone()), (vec![4242], vec![4242]));
        assert!(g.paused.is_empty());
        // Unreadable right after: resumed too.
        let os = Script::new(vec![same.clone(), None]);
        assert_eq!(Guard::new().act(&py, &own, &roster, Some(CREW), true, &os), Outcome::Left(LEFT_CHANGED));
        assert_eq!(os.resumes.borrow().clone(), vec![4242]);
        // An identity unknown at the choice: never paused.
        let unknown = Top { start: None, ..py.clone() };
        let os = Script::new(vec![same.clone()]);
        assert_eq!(Guard::new().act(&unknown, &own, &roster, Some(CREW), true, &os), Outcome::Left(LEFT_UNKNOWN));
        assert!(os.stops.borrow().is_empty());
        // The same process all along: paused once, then still paused; a new process on that pid is judged afresh.
        let os = Script::new(vec![same.clone()]);
        let mut g = Guard::new();
        assert_eq!(g.act(&py, &own, &roster, Some(CREW), true, &os), Outcome::Paused { thread: CREW.into() });
        assert_eq!(g.act(&py, &own, &roster, Some(CREW), true, &os), Outcome::StillPaused);
        let os2 = Script::new(vec![reborn.clone()]);
        os2.stops.borrow_mut().push(4242);
        let newcomer = Top { start: Some((1_800_000_100, 0)), ..py.clone() };
        assert_eq!(g.act(&newcomer, &own, &roster, Some("owner-thread"), true, &os2), Outcome::Left(LEFT_NOT_CREW), "not taken for the paused one");
    }

    /// The Mac with several processes: identities by pid; stops and resumes counted.
    struct Mac {
        ids: BTreeMap<u32, Identity>,
        stops: std::cell::RefCell<Vec<u32>>,
        resumes: std::cell::RefCell<Vec<u32>>,
    }
    impl Mac {
        fn of(tops: &[Top]) -> Self {
            Self { ids: tops.iter().map(|t| (t.pid, t.identity().unwrap())).collect(), stops: Default::default(), resumes: Default::default() }
        }
    }
    impl Os for Mac {
        fn identity(&self, pid: u32) -> Option<Identity> { self.ids.get(&pid).cloned() }
        fn stop(&self, pid: u32) -> std::io::Result<()> { self.stops.borrow_mut().push(pid); Ok(()) }
        fn resume(&self, pid: u32) { self.resumes.borrow_mut().push(pid); }
        fn stopped(&self, pid: u32) -> bool {
            let (s, r) = (self.stops.borrow(), self.resumes.borrow());
            s.iter().filter(|p| **p == pid).count() > r.iter().filter(|p| **p == pid).count()
        }
    }
    fn sized(pid: u32, path: &str, footprint_gb: u64) -> Top {
        Top { footprint: footprint_gb * GB, resident: footprint_gb * GB / 2, ..top(pid, path) }
    }

    /// Review 1203 #3: the first guard judged only the Mac's largest process. A crewmate's job under one of the user's big
    /// apps and the relay's own process is paused now; the one that grew most in the surge window is preferred; one
    /// already paused is skipped; and a second pause waits until the agent was told of the first.
    #[test]
    fn a_surge_pauses_the_crew_process_among_the_largest_that_grew_most_one_at_a_time() {
        let (_data, roster) = roster();
        let own = Own::default();
        let xcode = sized(10, "/Applications/Xcode.app/Contents/MacOS/Xcode", 90);
        let relay_node = sized(11, "/opt/homebrew/bin/node", 70);
        let big_crew = sized(12, "/opt/homebrew/bin/python3.12", 60);
        let growing_task = sized(13, "/opt/homebrew/bin/python3.11", 40);
        let all = vec![xcode.clone(), relay_node.clone(), big_crew.clone(), growing_task.clone()];
        let threads: BTreeMap<u32, &str> = [(11, RELAY), (12, CREW), (13, TASK)].into();
        let thread_of = |pid: u32| threads.get(&pid).map(|t| t.to_string());
        let grew: BTreeMap<u32, u64> = [(10, 5 * GB), (11, 8 * GB), (13, 30 * GB)].into();
        let growth = |t: &Top| grew.get(&t.pid).copied().unwrap_or(0);
        let mac = Mac::of(&all);
        let mut g = Guard::new();

        // Not Xcode (the user's) nor the relay's node, though both are larger and grew: the task that grew 30 GB.
        let (t, o) = g.surge(&all, &own, &roster, &thread_of, &growth, true, &mac).unwrap();
        assert_eq!((t.pid, o), (13, Outcome::Paused { thread: TASK.into() }));
        // The next warning before that notice went out: nothing more is paused.
        let (t, o) = g.surge(&all, &own, &roster, &thread_of, &growth, true, &mac).unwrap();
        assert_eq!((t.pid, o), (12, Outcome::Left(LEFT_UNTOLD)));
        assert_eq!(mac.stops.borrow().clone(), vec![13]);
        // Told: the next warning skips the paused task and pauses the crewmate's job, the largest left.
        g.told();
        let (t, o) = g.surge(&all, &own, &roster, &thread_of, &growth, true, &mac).unwrap();
        assert_eq!((t.pid, o), (12, Outcome::Paused { thread: CREW.into() }));
        g.told();
        // Nothing else it may pause: one still paused is named, once more as "still paused", never paused again.
        let (t, o) = g.surge(&all, &own, &roster, &thread_of, &growth, true, &mac).unwrap();
        assert_eq!((t.pid, o.clone()), (12, Outcome::StillPaused));
        assert!(sentence(&t, &o).contains("still paused"));
        assert_eq!(mac.stops.borrow().clone(), vec![13, 12]);
        // Resumed by the agent: forgotten, and paused again only if it is still the one to pause.
        mac.resumes.borrow_mut().extend([12, 13]);
        let (t, o) = g.surge(&all, &own, &roster, &thread_of, &growth, true, &mac).unwrap();
        assert_eq!((t.pid, o), (13, Outcome::Paused { thread: TASK.into() }));

        // No growth known: the largest it may pause.
        let mut g = Guard::new();
        let (t, o) = g.surge(&all, &own, &roster, &thread_of, &|_| 0, true, &Mac::of(&all)).unwrap();
        assert_eq!((t.pid, o), (12, Outcome::Paused { thread: CREW.into() }));
        // Nothing it may pause: the largest process and why it was left.
        let mut g = Guard::new();
        let (t, o) = g.surge(&all[..2], &own, &roster, &thread_of, &growth, true, &Mac::of(&all)).unwrap();
        assert_eq!((t.pid, o), (10, Outcome::Left(LEFT_NO_THREAD)));
        let (t, o) = g.surge(&all, &own, &roster, &thread_of, &growth, false, &Mac::of(&all)).unwrap();
        assert_eq!((t.pid, o), (10, Outcome::Left(LEFT_OFF)));
        assert_eq!(g.surge(&[], &own, &roster, &thread_of, &growth, true, &Mac::of(&all)), None);
    }

    #[test]
    fn candidates_are_the_largest_by_resident_size_and_by_footprint() {
        // 20 processes: footprints grow with the pid, resident sizes shrink, so the two lists differ.
        let samples: Vec<Sample> = (1..=20u32).map(|p| Sample { pid: p, start: Some((1, 0)), footprint: p as u64 * GB, resident: (21 - p) as u64 * GB }).collect();
        let pids: Vec<u32> = largest_samples(&samples).iter().map(|s| s.pid).collect();
        assert_eq!(pids, vec![20, 19, 18, 17, 16, 15, 14, 13, 8, 7, 6, 5, 4, 3, 2, 1]);
        let same: Vec<Sample> = (1..=20u32).map(|p| Sample { pid: p, start: None, footprint: p as u64 * GB, resident: p as u64 * GB }).collect();
        assert_eq!(largest_samples(&same).len(), CANDIDATES);
    }

    #[test]
    fn growth_is_measured_from_the_oldest_reading_in_the_window() {
        let t0 = 1_800_000_000.0;
        let mut h = History::new(300.0);
        let sample = |pid: u32, start: u64, gb: u64| Sample { pid, start: Some((start, 0)), footprint: gb * GB, resident: gb * GB };
        assert_eq!(h.growth(&sized(1, "/x/python", 40)), 0, "nothing read yet");
        h.record(t0, &[sample(1, 1_700_000_000, 10), sample(2, 1_700_000_000, 50)]);
        h.record(t0 + 30.0, &[sample(1, 1_700_000_000, 20)]);
        let at = |pid: u32, start: u64, gb: u64| Top { start: Some((start, 0)), ..sized(pid, "/x/python", gb) };
        assert_eq!(h.growth(&at(1, 1_700_000_000, 40)), 30 * GB);
        assert_eq!(h.growth(&at(2, 1_700_000_000, 45)), 0, "shrank");
        // A new process on an old pid, or a new pid, started within the window: all of it is new.
        assert_eq!(h.growth(&at(2, t0 as u64 + 10, 45)), 45 * GB);
        assert_eq!(h.growth(&at(3, t0 as u64 + 10, 7)), 7 * GB);
        // Older than the window and never read: unknown.
        assert_eq!(h.growth(&at(4, 1_600_000_000, 7)), 0);
        // Readings older than the window are dropped.
        h.record(t0 + 400.0, &[sample(1, 1_700_000_000, 35)]);
        assert_eq!(h.growth(&at(1, 1_700_000_000, 40)), 5 * GB);
    }

    #[test]
    fn procargs_layout_gives_the_environment() {
        let mut b = 2i32.to_ne_bytes().to_vec();
        b.extend_from_slice(b"/usr/bin/python3\0\0\0\0python3\0train.py\0T3CODE_THREAD_ID=crew-passport\0HOME=/Users/t\0\0junk\0");
        let env = parse_procargs(&b).unwrap();
        assert_eq!(env, vec!["T3CODE_THREAD_ID=crew-passport".to_string(), "HOME=/Users/t".into()]);
        assert_eq!(env_value(&env, "T3CODE_THREAD_ID").as_deref(), Some("crew-passport"));
        assert_eq!(env_value(&env, "T3CODE_THREAD"), None);
        assert_eq!(parse_procargs(b"\x01\0"), None);
    }

    /// A real process: started with a crew thread in its environment (as a crewmate's shell starts one), it is found,
    /// paused once, told once, and resumes with SIGCONT. The same process under the user's own thread, or with no thread,
    /// keeps running.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_crew_started_process_is_paused_and_one_of_owners_is_not() {
        let (data, roster) = roster();
        // This test binary running `sleeper`: not a platform binary, so its environment is readable, as a crewmate's
        // python's is.
        let exe = std::env::current_exe().unwrap();
        let exe_name = exe.file_name().unwrap().to_string_lossy().into_owned();
        let started = |pid: u32| read(pid).is_some_and(|t| t.name == exe_name);
        let spawn = |thread: Option<&str>| {
            let mut c = std::process::Command::new(&exe);
            c.args(["--ignored", "--exact", "swap_guard::tests::sleeper", "--test-threads=1"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .env_remove(heimdall_emergency::approvals::THREAD_ENV);
            if let Some(t) = thread { c.env(heimdall_emergency::approvals::THREAD_ENV, t); }
            c.spawn().unwrap()
        };
        let own = Own::default();
        let mut guard = Guard::new();

        let mut crew = spawn(Some(CREW));
        let pid = crew.id();
        assert!(wait_until(|| started(pid)), "not started");
        let t = read(pid).unwrap();
        let thread = thread_of(pid);
        assert_eq!(thread.as_deref(), Some(CREW));
        assert_eq!(guard.act(&t, &own, &roster, thread.as_deref(), true, &Live), Outcome::Paused { thread: CREW.into() });
        assert!(wait_until(|| stopped(pid)), "not stopped");
        // A repeated warning of the same surge does not pause or tell again.
        assert_eq!(guard.act(&t, &own, &roster, thread.as_deref(), true, &Live), Outcome::StillPaused);
        assert!(sentence(&t, &Outcome::Paused { thread: CREW.into() }).contains(&format!("kill -CONT {pid}")));
        unsafe { libc::kill(pid as i32, libc::SIGCONT) };
        assert!(wait_until(|| !stopped(pid)), "not resumed");
        crew.kill().ok();
        crew.wait().ok();

        for thread_env in [Some("owner-thread"), None] {
            let mut mine = spawn(thread_env);
            let pid = mine.id();
            assert!(wait_until(|| started(pid)), "not started");
            let t = read(pid).unwrap();
            // With none of its own, the nearest ancestor's counts: this test's runner, under no crew thread.
            let thread = thread_of(pid);
            if thread_env.is_some() { assert_eq!(thread.as_deref(), thread_env); }
            assert_ne!(thread.as_deref(), Some(CREW));
            assert!(matches!(guard.act(&t, &own, &roster, thread.as_deref(), true, &Live), Outcome::Left(_)));
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert!(!stopped(pid), "{thread_env:?} was paused");
            mine.kill().ok();
            mine.wait().ok();
        }
        drop(data);
    }

    /// The scan reads this very process with its start time, the same one an identity check reads.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_scan_reads_this_process_with_its_start_time() {
        let me = std::process::id();
        let samples = scan();
        let mine = samples.iter().find(|s| s.pid == me).expect("this process is in the scan");
        assert!(mine.footprint > 0 && mine.start.is_some(), "{mine:?}");
        assert_eq!(Live.identity(me).map(|i| i.start), mine.start);
        assert!(samples.len() > 10, "{} processes", samples.len());
    }

    /// The child of `a_crew_started_process_is_paused_and_one_of_owners_is_not`.
    #[test]
    #[ignore = "a child process for the guard's test; it only sleeps"]
    fn sleeper() {
        std::thread::sleep(std::time::Duration::from_secs(30));
    }

    #[cfg(target_os = "macos")]
    fn wait_until(f: impl Fn() -> bool) -> bool {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < end {
            if f() { return true; }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        f()
    }
}
