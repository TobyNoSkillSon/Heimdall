//! Bug note 2026-12-09T22-56-58: watchers a task leaves running after its turn (a `nohup … &` loop, a `setsid`
//! daemon releasing a Colab session) died when Heimdall closed the finished task: archiving makes T3 Code end the
//! thread's Claude session, which kills the CLI's process group and the daemons carrying the thread's
//! `T3CODE_THREAD_ID`. Decision (Heimdall for Toby, 13 Dec): the task stays open while such a watcher lives, at most
//! `WATCHER_CAP_MS` from the watcher's start (CLAUDE.md's 24-hour lifetime rule), and closes once it has exited.
//!
//! A watcher is found by its process, never its output (a quiet one sleeps for minutes): a process of this user that
//! was orphaned to launchd (its starting shell has exited, so it is no part of the live session's own tree: the CLI,
//! its MCP servers and its tracked background commands are all its descendants) and belongs to the thread by
//! - `T3CODE_THREAD_ID` in its own environment, or
//! - its process group's leader carrying it (`nohup … &` stays in the CLI's group), or
//! - a descendant carrying it. macOS hides the environment of its platform binaries (`/bin/bash`, `/bin/sleep`;
//!   measured 13 Dec), so `setsid bash -c 'python watch.py'` is known by its python.
//!
//! Bug note 2026-12-14 19:32: the shared Library search server (`library serve`, started by the Library's
//! `serve.ensure` as `<python> -m library serve` in a new session, kept warm for every later search) inherits the
//! `T3CODE_THREAD_ID` of whichever task searched first, and held that finished task open. It is shared
//! infrastructure, never a task's watcher: exactly that argv, detached as its own group's leader, is excluded from
//! every route above (its own id, as a group leader, as a descendant). Any other argv (extra arguments, another
//! module or subcommand) still counts as the thread's own job.
//!
//! Bug note 2026-12-15T00-24-48: an app a task opened for Toby is no job of the task. The "Open Steam Wine" task
//! finished at 22:43 on 14 Dec; the Wine server and Steam it launched from `~/Applications/Sikarugir/Steam.app` carried
//! its `T3CODE_THREAD_ID`, so they counted as its watchers, its notice said it "waits on the watcher", and its job
//! island read running for 1 h 43 min. A process whose own executable lies inside an application bundle (`app_of`) is
//! the task's app (`Watcher::app`): it keeps the task open in T3 (closing it would end the app with the session), with
//! no cap, but it is no background work, so the task's result, notice and island are done.

use std::collections::HashMap;

/// How long a watcher holds its task open, from the watcher's start (CLAUDE.md: a process that must outlive its task
/// gets a hard lifetime of at most 24 hours).
pub const WATCHER_CAP_MS: u64 = 24 * 60 * 60 * 1000;
/// One scan of the Mac's processes serves every thread asked about within this long (the island binding asks often).
const SCAN_FRESH_MS: u64 = 5_000;
const THREAD_ENV: &str = "T3CODE_THREAD_ID";

/// A process a thread left running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Watcher {
    pub pid: u32,
    /// When it started, ms since the epoch.
    pub start_ms: u64,
    /// Its command name, for the relay's line.
    pub name: String,
    /// The application it belongs to (`app_of` its executable), when it is an app the task opened rather than a job
    /// of the task (bug note 2026-12-15T00-24-48).
    pub app: Option<String>,
}

/// The application bundle an executable belongs to ("Steam" for `…/Steam.app/Contents/SharedSupport/wine/bin/wineserver`),
/// by its outermost `.app/Contents/`. None for a plain binary, an interpreter inside a framework (`…/Python.framework/
/// …/Python.app/Contents/MacOS/Python`, which runs scripts that are jobs), a developer toolchain inside an app
/// (`Xcode.app/Contents/Developer/…`), and the apps that host or are Heimdall's own work (T3 Code, Heimdall), which stay
/// jobs as before.
pub fn app_of(exe: &str) -> Option<String> {
    const MARK: &str = ".app/Contents/";
    let at = exe.find(MARK)?;
    let head = &exe[..at];
    if head.contains(".framework/") || exe[at + MARK.len()..].starts_with("Developer/") {
        return None;
    }
    let name = head.rsplit('/').next().filter(|n| !n.is_empty())?;
    if name.starts_with("T3 Code") || name.starts_with("Heimdall") {
        return None;
    }
    Some(name.to_owned())
}

/// One process as the scan reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub pgid: u32,
    pub start_ms: u64,
    pub name: String,
}

/// Whether `args` is exactly the shared Library search server's command line: a Python interpreter (`python`,
/// `python3`, `python3.12`, the framework's `Python`, by any path) then `-m library serve` and nothing else.
pub fn is_library_server_argv(args: &[String]) -> bool {
    let [exe, m, module, sub] = args else { return false };
    let base = exe.rsplit('/').next().unwrap_or(exe);
    let interpreter = base.strip_prefix("python").or_else(|| base.strip_prefix("Python"))
        .is_some_and(|v| v.chars().all(|c| c.is_ascii_digit() || c == '.') && !v.starts_with('.') && !v.ends_with('.'));
    interpreter && m == "-m" && module == "library" && sub == "serve"
}

/// transient Xcode build and Interface Builder caching daemons
/// (`ibtoold`, `IBAgent-*`, `SWBBuildService`, `XCBBuildService`) spawned by `xcodebuild` detach
/// under launchd and linger idle while inheriting the task's `T3CODE_THREAD_ID`. Like
/// `library serve`, they are toolchain infrastructure, never a watcher a task left running.
/// `xcodebuild` itself and any binary outside `Xcode*.app/Contents/` still count as jobs.
pub fn is_xcode_helper_daemon(exe: &str) -> bool {
    const MARK: &str = ".app/Contents/";
    let Some(at) = exe.find(MARK) else { return false };
    let bundle = exe[..at].rsplit('/').next().unwrap_or("");
    let is_xcode = bundle == "Xcode"
        || bundle.starts_with("Xcode-")
        || bundle.starts_with("Xcode_")
        || bundle.starts_with("Xcode ");
    if !is_xcode {
        return false;
    }
    let base = exe.rsplit('/').next().unwrap_or("");
    matches!(base, "ibtoold" | "SWBBuildService" | "XCBBuildService") || base.starts_with("IBAgent-")
}

/// Result of positively probing whether `thread` still has any live local command process on this
/// Mac (an orphaned watcher or an in-session command spawned by its provider session).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandProbe {
    /// At least one live non-infrastructure command process for `thread` was found.
    Live,
    /// Positively confirmed that no live local command process exists for `thread`.
    None,
    /// Absence of a live command cannot be proved (shared multi-thread server, non-local or
    /// unsupported provider, or probe unavailable). Callers must treat `Unknown` as possibly live.
    Unknown,
}

fn is_antigravity_host(name: &str, exe: Option<&str>) -> bool {
    name == "antigravity"
        || exe.is_some_and(|e| {
            let base = e.rsplit('/').next().unwrap_or("");
            base == "antigravity" && e.contains("antigravity-acp")
        })
}

/// The watchers of every thread among `procs`; `thread_of` reads a process's `T3CODE_THREAD_ID` (None when it has
/// none or it cannot be read), `args_of` its command line (None when it cannot be read: then it is no shared server).
pub fn attribute(procs: &[Proc], thread_of: &dyn Fn(u32) -> Option<String>, args_of: &dyn Fn(u32) -> Option<Vec<String>>) -> HashMap<String, Vec<Watcher>> {
    attribute_with_exe(
        procs,
        thread_of,
        args_of,
        &|pid| args_of(pid).and_then(|a| a.into_iter().next()),
    )
}

/// Like `attribute`, also consulting `exe_of` (`proc_pidpath` in `scan`) during attribution so
/// transient Xcode helper daemons launched with a bare `argv[0]` are excluded before any direct,
/// group-leader, or descendant attribution route.
pub fn attribute_with_exe(
    procs: &[Proc],
    thread_of: &dyn Fn(u32) -> Option<String>,
    args_of: &dyn Fn(u32) -> Option<Vec<String>>,
    exe_of: &dyn Fn(u32) -> Option<String>,
) -> HashMap<String, Vec<Watcher>> {
    let by_pid: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    // The detached shared Library server (bug note 2026-12-14 19:32) and transient Xcode helper daemons
    //: shared/toolchain infrastructure, never a task's watcher.
    let shared = |p: &Proc| {
        (p.pgid == p.pid && args_of(p.pid).is_some_and(|a| is_library_server_argv(&a)))
            || exe_of(p.pid).as_deref().is_some_and(is_xcode_helper_daemon)
            || args_of(p.pid)
                .and_then(|a| a.into_iter().next())
                .as_deref()
                .is_some_and(is_xcode_helper_daemon)
    };
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for p in procs {
        children.entry(p.ppid).or_default().push(p.pid);
    }
    let mut out: HashMap<String, Vec<Watcher>> = HashMap::new();
    // Managed relaunch can preserve the installing thread's environment.
    // The monitor itself and T3's app hosting every session are infrastructure,
    // never a task left running. Do not infer their owner from a descendant.
    for p in procs.iter().filter(|p| p.ppid == 1 && p.pid > 1
        && p.pid != std::process::id() && !matches!(p.name.as_str(), "T3 Code" | "T3 Code (Beta)")) {
        if shared(p) {
            continue;
        }
        let own = thread_of(p.pid);
        let leader = || (p.pgid != p.pid && by_pid.get(&p.pgid).is_some_and(|l| !shared(*l))).then(|| thread_of(p.pgid)).flatten();
        let below = || {
            let mut stack = children.get(&p.pid).cloned().unwrap_or_default();
            let mut seen = 0;
            while let Some(c) = stack.pop() {
                seen += 1;
                if seen > 256 {
                    break;
                }
                // Neither the shared server nor anything under it names a thread for an ancestor.
                if by_pid.get(&c).is_some_and(|q| shared(*q)) {
                    continue;
                }
                if let Some(t) = thread_of(c) {
                    return Some(t);
                }
                stack.extend(children.get(&c).cloned().unwrap_or_default());
            }
            None
        };
        if let Some(thread) = own.or_else(leader).or_else(below) {
            out.entry(thread).or_default().push(Watcher { pid: p.pid, start_ms: p.start_ms, name: p.name.clone(), app: None });
        }
    }
    out
}

/// Every thread's watchers on this Mac now, each app among them named (`Watcher::app`).
pub fn scan() -> HashMap<String, Vec<Watcher>> {
    let procs = processes();
    let thread_of = |pid: u32| {
        environment(pid)
            .and_then(|env| {
                env.into_iter()
                    .find_map(|e| e.strip_prefix(THREAD_ENV)?.strip_prefix('=').map(str::to_owned))
            })
            .filter(|t| !t.is_empty())
    };
    let args_of = |pid: u32| procargs(pid).map(|(args, _)| args);
    let mut all = attribute_with_exe(&procs, &thread_of, &args_of, &executable);
    for w in all.values_mut().flatten() {
        w.app = executable(w.pid).as_deref().and_then(app_of);
    }
    all
}

/// Positively probe whether `thread` (running on `provider`) has any live local command process
/// among `procs`.
///
/// Only per-thread local providers whose command tree is unambiguously attributable (currently
/// `antigravity`, where each thread runs its own `antigravity` ACP process whose MCP servers stay
/// in `pgid == session.pid` while every `run_command` shell runs in `pgid != session.pid`) can
/// return `CommandProbe::None`. Shared multi-thread servers (e.g. `codex app-server`) and
/// unsupported/unknown providers return `CommandProbe::Unknown` when no live command is positively
/// observed, so Heimdall never cuts off a live command it cannot inspect.
pub fn probe_live_commands(
    procs: &[Proc],
    thread: &str,
    provider: Option<&str>,
    thread_of: &dyn Fn(u32) -> Option<String>,
    args_of: &dyn Fn(u32) -> Option<Vec<String>>,
    exe_of: &dyn Fn(u32) -> Option<String>,
) -> CommandProbe {
    let by_pid: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    let shared = |p: &Proc| {
        (p.pgid == p.pid && args_of(p.pid).is_some_and(|a| is_library_server_argv(&a)))
            || exe_of(p.pid).as_deref().is_some_and(is_xcode_helper_daemon)
            || args_of(p.pid)
                .and_then(|a| a.into_iter().next())
                .as_deref()
                .is_some_and(is_xcode_helper_daemon)
    };
    let is_infra_host = |p: &Proc| {
        p.pid <= 1
            || p.pid == std::process::id()
            || matches!(p.name.as_str(), "T3 Code" | "T3 Code (Beta)")
            || shared(p)
            || exe_of(p.pid).as_deref().and_then(app_of).is_some()
    };
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for p in procs {
        children.entry(p.ppid).or_default().push(p.pid);
    }

    let watchers = attribute_with_exe(procs, thread_of, args_of, exe_of);
    if watchers.get(thread).is_some_and(|ws| {
        ws.iter().any(|w| exe_of(w.pid).as_deref().and_then(app_of).is_none())
    }) {
        return CommandProbe::Live;
    }

    if provider != Some("antigravity") {
        return CommandProbe::Unknown;
    }

    let mut session_pids: Vec<u32> = Vec::new();
    let mut unreadable_host = false;
    for p in procs {
        if is_infra_host(p) {
            continue;
        }
        if is_antigravity_host(&p.name, exe_of(p.pid).as_deref()) {
            match thread_of(p.pid).as_deref() {
                Some(t) if t == thread => session_pids.push(p.pid),
                None => unreadable_host = true,
                Some(_) => {}
            }
        }
    }

    for &host_pid in &session_pids {
        let mut stack = children.get(&host_pid).cloned().unwrap_or_default();
        let mut seen = 0usize;
        while let Some(cid) = stack.pop() {
            seen += 1;
            if seen > 512 {
                return CommandProbe::Unknown;
            }
            let Some(cp) = by_pid.get(&cid) else { continue };
            if shared(cp) || exe_of(cp.pid).as_deref().and_then(app_of).is_some() {
                continue;
            }
            if cp.pgid != host_pid {
                return CommandProbe::Live;
            }
            stack.extend(children.get(&cid).cloned().unwrap_or_default());
        }
    }

    for p in procs {
        if is_infra_host(p) {
            continue;
        }
        if thread_of(p.pid).as_deref() != Some(thread) {
            continue;
        }
        if session_pids.contains(&p.pid) || session_pids.contains(&p.pgid) {
            continue;
        }
        return CommandProbe::Live;
    }

    if unreadable_host {
        return CommandProbe::Unknown;
    }

    CommandProbe::None
}

/// Live OS probe for `probe_live_commands` on this Mac. Returns `Unknown` on non-macOS or if the
/// process list cannot be read.
pub fn probe_live_commands_live(thread: &str, provider: Option<&str>) -> CommandProbe {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (thread, provider);
        CommandProbe::Unknown
    }
    #[cfg(target_os = "macos")]
    {
        if provider != Some("antigravity") {
            return CommandProbe::Unknown;
        }
        let procs = processes();
        if procs.is_empty() {
            return CommandProbe::Unknown;
        }
        let thread_of = |pid: u32| {
            environment(pid)
                .and_then(|env| {
                    env.into_iter()
                        .find_map(|e| e.strip_prefix(THREAD_ENV)?.strip_prefix('=').map(str::to_owned))
                })
                .filter(|t| !t.is_empty())
        };
        let args_of = |pid: u32| procargs(pid).map(|(args, _)| args);
        probe_live_commands(&procs, thread, provider, &thread_of, &args_of, &executable)
    }
}

/// The apps among a thread's watchers, and the rest (its jobs), in that order.
pub fn apps_apart(all: Vec<Watcher>) -> (Vec<Watcher>, Vec<Watcher>) {
    all.into_iter().partition(|w| w.app.is_some())
}

/// How apps are named to the relay, each once: "Steam", "Steam and Preview".
pub fn app_names(apps: &[Watcher]) -> String {
    let mut names: Vec<&str> = vec![];
    for n in apps.iter().filter_map(|w| w.app.as_deref()) {
        if !names.contains(&n) {
            names.push(n);
        }
    }
    match names.as_slice() {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// A process's executable (`proc_pidpath`), read-only. None when it is gone or cannot be read.
#[cfg(target_os = "macos")]
fn executable(pid: u32) -> Option<String> {
    let mut buffer = vec![0u8; 4096];
    let n = unsafe { libc::proc_pidpath(pid as libc::c_int, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    (n > 0).then(|| String::from_utf8_lossy(&buffer[..n as usize]).into_owned())
}
#[cfg(not(target_os = "macos"))]
fn executable(_pid: u32) -> Option<String> {
    None
}

/// `scan`, reused while fresh (`SCAN_FRESH_MS`).
pub fn cached(thread: &str) -> Vec<Watcher> {
    static LAST: std::sync::Mutex<Option<(u64, HashMap<String, Vec<Watcher>>)>> = std::sync::Mutex::new(None);
    let now = crate::now_ms();
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.as_ref().is_none_or(|(at, _)| now.saturating_sub(*at) >= SCAN_FRESH_MS) {
        *last = Some((now, scan()));
    }
    last.as_ref().and_then(|(_, m)| m.get(thread).cloned()).unwrap_or_default()
}

/// The watchers among `all` that still hold their task open at `now_ms`, and those past `WATCHER_CAP_MS`.
pub fn split(all: Vec<Watcher>, now_ms: u64) -> (Vec<Watcher>, Vec<Watcher>) {
    all.into_iter().partition(|w| now_ms.saturating_sub(w.start_ms) < WATCHER_CAP_MS)
}

/// How watchers are named to the relay: "watcher pid 4242 (python3)".
pub fn names(watchers: &[Watcher]) -> String {
    watchers.iter().map(|w| if w.name.is_empty() { format!("pid {}", w.pid) } else { format!("pid {} ({})", w.pid, w.name) }).collect::<Vec<_>>().join(", ")
}

#[cfg(target_os = "macos")]
fn processes() -> Vec<Proc> {
    let uid = unsafe { libc::getuid() };
    let mut pids = vec![0i32; 16384];
    let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), (pids.len() * 4) as i32) };
    if count <= 0 {
        return vec![];
    }
    pids.truncate((count as usize).min(pids.len()));
    pids.into_iter()
        .filter(|p| *p > 0)
        .filter_map(|pid| {
            let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
            let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
            let got = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, &mut info as *mut _ as *mut libc::c_void, size) };
            // A zombie has exited: it holds nothing open.
            if got != size || info.pbi_uid != uid || info.pbi_status == libc::SZOMB {
                return None;
            }
            let name: Vec<u8> = info.pbi_comm.iter().take_while(|c| **c != 0).map(|c| *c as u8).collect();
            Some(Proc {
                pid: pid as u32,
                ppid: info.pbi_ppid,
                pgid: info.pbi_pgid,
                start_ms: info.pbi_start_tvsec * 1000 + info.pbi_start_tvusec / 1000,
                name: String::from_utf8_lossy(&name).into_owned(),
            })
        })
        .collect()
}
#[cfg(not(target_os = "macos"))]
fn processes() -> Vec<Proc> {
    vec![]
}

/// A process's environment as it started (`sysctl kern.procargs2`): this user's processes only, and not macOS's own
/// platform binaries (`swap_guard::environment` in the app does the same).
fn environment(pid: u32) -> Option<Vec<String>> {
    procargs(pid).map(|(_, env)| env)
}

/// A process's arguments and environment as it started (`sysctl kern.procargs2`), read-only.
#[cfg(target_os = "macos")]
fn procargs(pid: u32) -> Option<(Vec<String>, Vec<String>)> {
    let mut argmax: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>();
    let mut mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
    if unsafe { libc::sysctl(mib.as_mut_ptr(), 2, (&mut argmax as *mut libc::c_int).cast(), &mut size, std::ptr::null_mut(), 0) } != 0 {
        return None;
    }
    let mut buffer = vec![0u8; argmax.max(4096) as usize];
    let mut size = buffer.len();
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as libc::c_int];
    if unsafe { libc::sysctl(mib.as_mut_ptr(), 3, buffer.as_mut_ptr().cast(), &mut size, std::ptr::null_mut(), 0) } != 0 {
        return None;
    }
    buffer.truncate(size);
    parse_procargs(&buffer)
}
#[cfg(not(target_os = "macos"))]
fn procargs(_pid: u32) -> Option<(Vec<String>, Vec<String>)> {
    None
}

/// `kern.procargs2`'s layout: argc (4 bytes), the executable path, NUL padding, argc arguments, then the environment.
fn parse_procargs(buffer: &[u8]) -> Option<(Vec<String>, Vec<String>)> {
    let argc = i32::from_ne_bytes(buffer.get(..4)?.try_into().ok()?).max(0) as usize;
    let mut rest = &buffer[4..];
    let path_end = rest.iter().position(|b| *b == 0)?;
    rest = &rest[path_end..];
    let start = rest.iter().position(|b| *b != 0).unwrap_or(rest.len());
    rest = &rest[start..];
    let mut strings = rest.split(|b| *b == 0);
    let mut args = Vec::with_capacity(argc);
    for _ in 0..argc {
        args.push(String::from_utf8_lossy(strings.next()?).into_owned());
    }
    Some((args, strings.take_while(|s| !s.is_empty()).map(|s| String::from_utf8_lossy(s).into_owned()).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, ppid: u32, pgid: u32, name: &str) -> Proc {
        Proc { pid, ppid, pgid, start_ms: 1_000, name: name.into() }
    }

    /// The live session's own tree never counts; orphans count by their own environment, their group's leader (a
    /// `nohup … &` loop of /bin/bash, whose environment macOS hides) or a descendant (`setsid bash -c 'python …'`).
    #[test]
    fn orphans_of_a_thread_are_its_watchers_and_its_session_is_not() {
        let procs = vec![
            p(100, 50, 100, "claude"),   // the session (its parent is T3's server)
            p(101, 100, 100, "node"),    // an MCP server of it
            p(200, 1, 200, "python3"),   // setsid python with the id
            p(300, 1, 100, "bash"),      // nohup loop in the CLI's group, env hidden
            p(301, 300, 100, "sleep"),
            p(400, 1, 400, "bash"),      // setsid bash, env hidden
            p(401, 400, 400, "python3"), // its python carries the id
            p(500, 1, 500, "Finder"),    // an app of Toby's
            p(600, 1, 600, "python3"),   // another thread's watcher
        ];
        let env = |pid: u32| match pid {
            100 | 101 | 200 | 401 => Some("t-a".to_owned()),
            600 => Some("t-b".to_owned()),
            _ => None,
        };
        let got = attribute(&procs, &env, &|_| None);
        let pids = |t: &str| {
            let mut v: Vec<u32> = got.get(t).map(|w| w.iter().map(|w| w.pid).collect()).unwrap_or_default();
            v.sort();
            v
        };
        assert_eq!(pids("t-a"), vec![200, 300, 400]);
        assert_eq!(pids("t-b"), vec![600]);
        assert_eq!(got.len(), 2, "{got:?}");
    }

    #[test]
    fn relaunch_does_not_count_the_monitor_or_session_host_as_a_job() {
        let me = std::process::id();
        let host = me + 1;
        let batch = me + 2;
        let procs = [p(me, 1, me, "Heimdall"), p(host, 1, host, "T3 Code (Beta)"),
                     p(me + 3, host, host, "codex"), p(batch, 1, batch, "supervise.sh")];
        let got = attribute(&procs, &|pid| (pid != host).then(|| "installer".to_owned()), &|_| None);
        assert_eq!(got["installer"].iter().map(|w| w.pid).collect::<Vec<_>>(), [batch]);
    }

    /// The installed app started inside an installer thread drops the id before its helpers start (app main.rs,
    /// `drop_inherited_thread`): its adopted guardian, Splash engine and detached installer then belong to no thread,
    /// while a real worker's orphaned job keeps its own id and still holds its task open.
    #[test]
    fn helpers_of_an_app_that_dropped_the_installer_id_hold_no_task() {
        let me = std::process::id();
        let procs = [p(me, 1, me, "Heimdall"), p(me + 1, 1, me + 1, "Heimdall"), p(me + 2, me + 1, me + 1, "pi"),
                     p(me + 3, 1, me + 3, "python3"), p(me + 4, 1, me + 4, "heimdall-update"),
                     p(me + 5, 1, me + 5, "python3")];
        // Only the app's own (unchanged) start environment and the worker's job carry an id.
        let got = attribute(&procs, &|pid| match pid - me { 0 => Some("installer".into()), 5 => Some("t-worker".into()), _ => None }, &|_| None);
        assert!(!got.contains_key("installer"), "{got:?}");
        assert_eq!(got["t-worker"].iter().map(|w| w.pid).collect::<Vec<_>>(), [me + 5]);
        assert_eq!(got.len(), 1, "{got:?}");
    }

    fn argv(s: &str) -> Vec<String> {
        s.split(' ').map(str::to_owned).collect()
    }

    #[test]
    fn only_the_exact_library_server_argv_matches() {
        for yes in ["/opt/venv/bin/python -m library serve", "python3 -m library serve", "/usr/bin/python3.12 -m library serve",
                    "/Library/Frameworks/Python.framework/Versions/3.12/Resources/Python.app/Contents/MacOS/Python -m library serve"] {
            assert!(is_library_server_argv(&argv(yes)), "{yes}");
        }
        for no in ["python -m library serve --port 9", "python -m library search q", "python -m library", "python -m librarything serve",
                   "python -I -m library serve", "python library serve", "node -m library serve", "pythonw -m library serve",
                   "python3. -m library serve", "/opt/mypython -m library serve", "python -m library.serve serve", "python train.py",
                   "python -m Library serve", "python -m library serve "] {
            assert!(!is_library_server_argv(&argv(no)), "{no}");
        }
        assert!(!is_library_server_argv(&[]));
    }

    /// Bug note 2026-12-14 19:32: the detached shared Library server inherits a finished task's id and must not hold
    /// it open, by any route; the thread's real watchers and every lookalike still count.
    #[test]
    fn the_shared_library_server_is_no_watcher_but_lookalikes_are() {
        let procs = vec![
            p(100, 50, 100, "claude"),
            p(200, 1, 200, "python3.12"),  // the shared server, own id: excluded
            p(210, 1, 200, "python3.12"),  // orphan in the server's group, env hidden: no leader route through it
            p(300, 1, 300, "bash"),        // env hidden; only the server below carries the id: excluded
            p(301, 300, 301, "python3.12"),//   detached shared server under it
            p(310, 1, 310, "bash"),        // env hidden; the server and a real job below: counted by the job
            p(311, 310, 311, "python3.12"),//   detached shared server
            p(312, 310, 310, "python3"),   //   the real job with the id
            p(400, 1, 400, "python3"),     // extra arguments
            p(401, 1, 401, "python3"),     // another subcommand
            p(402, 1, 402, "python3"),     // another module
            p(403, 1, 403, "python3"),     // exact argv but in another group (not detached)
            p(404, 1, 404, "node"),        // another interpreter
            p(405, 1, 405, "python3"),     // a training run
            p(406, 1, 406, "python3"),     // argv unreadable
            p(407, 1, 407, "python3"),     // extra interpreter flag
            p(500, 1, 500, "bash"),        // env hidden; non-detached exact server under it: counted
            p(501, 500, 500, "python3"),
        ];
        let env = |pid: u32| (pid != 210 && pid != 300 && pid != 310 && pid != 500).then(|| "t-a".to_owned());
        let procs: Vec<Proc> = procs.into_iter().map(|mut q| { if q.pid == 403 { q.pgid = 100; } q }).collect();
        let args = |pid: u32| Some(argv(match pid {
            200 | 210 | 301 | 311 | 403 | 501 => "/x/.venv/bin/python -m library serve",
            312 => "python3 watch.py",
            400 => "/x/.venv/bin/python -m library serve --port 9",
            401 => "/x/.venv/bin/python -m library search q",
            402 => "/x/.venv/bin/python -m librarything serve",
            404 => "node -m library serve",
            405 => "python3 train.py --epochs 3",
            406 => return None,
            407 => "/x/.venv/bin/python -I -m library serve",
            _ => "bash",
        }));
        let got = attribute(&procs, &env, &args);
        let mut pids: Vec<u32> = got.get("t-a").map(|w| w.iter().map(|w| w.pid).collect()).unwrap_or_default();
        pids.sort();
        assert_eq!(pids, vec![310, 400, 401, 402, 403, 404, 405, 406, 407, 500]);
        assert_eq!(got.len(), 1, "{got:?}");
    }

    #[test]
    fn procargs_reads_arguments_and_environment() {
        let b = b"\x04\0\0\0/x/python\0\0\0/x/python\0-m\0library\0serve\0T3CODE_THREAD_ID=t-a\0HOME=/h\0\0junk";
        let (args, env) = parse_procargs(b).unwrap();
        assert!(is_library_server_argv(&args), "{args:?}");
        assert_eq!(env, ["T3CODE_THREAD_ID=t-a", "HOME=/h"]);
        assert_eq!(parse_procargs(b"\x05\0\0\0/x\0a\0"), None);
    }

    /// Bug note 2026-12-15T00-24-48: Steam under Wine, opened by a task, is an app; interpreters inside frameworks,
    /// toolchains inside Xcode, T3 Code and Heimdall are not.
    #[test]
    fn an_executable_inside_an_app_bundle_is_that_app() {
        for (exe, app) in [
            ("/Users/t/Applications/Sikarugir/Steam.app/Contents/SharedSupport/wine/bin/wineserver", Some("Steam")),
            ("/Users/t/Applications/Sikarugir/Steam.app/Contents/SharedSupport/wine/lib/wine/x86_64-unix/wine", Some("Steam")),
            ("/Applications/Preview.app/Contents/MacOS/Preview", Some("Preview")),
            ("/Applications/Ego.app/Contents/Frameworks/Ego Helper.app/Contents/MacOS/Ego Helper", Some("Ego")),
            ("/Library/Frameworks/Python.framework/Versions/3.12/Resources/Python.app/Contents/MacOS/Python", None),
            ("/opt/homebrew/Cellar/python@3.13/3.13.1/Frameworks/Python.framework/Versions/3.13/Resources/Python.app/Contents/MacOS/Python", None),
            ("/Applications/Xcode.app/Contents/Developer/usr/bin/xcodebuild", None),
            ("/Applications/T3 Code (Beta).app/Contents/Resources/app/bin/node", None),
            ("/Applications/Heimdall.app/Contents/MacOS/heimdall-update", None),
            ("/usr/bin/python3", None),
            ("/opt/homebrew/bin/node", None),
            ("/Users/t/my.app.backup/run.sh", None),
        ] {
            assert_eq!(app_of(exe).as_deref(), app, "{exe}");
        }
        let w = |pid, app: Option<&str>| Watcher { pid, start_ms: 1, name: "wine".into(), app: app.map(str::to_owned) };
        let (apps, jobs) = apps_apart(vec![w(1, Some("Steam")), w(2, None), w(3, Some("Steam")), w(4, Some("Preview"))]);
        assert_eq!((apps.iter().map(|w| w.pid).collect::<Vec<_>>(), jobs.iter().map(|w| w.pid).collect::<Vec<_>>()), (vec![1, 3, 4], vec![2]));
        assert_eq!(app_names(&apps), "Steam and Preview");
        assert_eq!(app_names(&apps[..1]), "Steam");
    }

    /// transient Xcode build/IB helper daemons (`ibtoold`, `IBAgent-*`,
    /// `SWBBuildService`, `XCBBuildService`) inherit `T3CODE_THREAD_ID` and linger idle after `xcodebuild`
    /// exits, and must not hold finished tasks open. `xcodebuild` itself and non-Xcode scripts still count.
    #[test]
    fn transient_xcode_helper_daemons_are_not_watchers_but_xcodebuild_is() {
        for yes in [
            "/Applications/Xcode.app/Contents/Developer/usr/bin/ibtoold",
            "/Applications/Xcode-beta.app/Contents/Developer/usr/bin/ibtoold",
            "/Applications/Xcode.app/Contents/Developer/Platforms/iPhoneSimulator.platform/Developer/Library/Xcode/Overlays/IBAgent-iOS",
            "/Applications/Xcode.app/Contents/SharedFrameworks/SwiftBuild.framework/Versions/A/PlugIns/SWBBuildService.bundle/Contents/MacOS/SWBBuildService",
            "/Applications/Xcode.app/Contents/SharedFrameworks/XCBuild.framework/Versions/A/PlugIns/XCBBuildService.bundle/Contents/MacOS/XCBBuildService",
        ] {
            assert!(is_xcode_helper_daemon(yes), "{yes}");
        }
        for no in [
            "/Applications/Xcode.app/Contents/Developer/usr/bin/xcodebuild",
            "/Applications/Xcode.app/Contents/Developer/usr/bin/actool",
            "/Applications/Xcode.app/Contents/Developer/usr/bin/xcrun",
            "/tmp/fixture/bin/ibtoold",
            "/Applications/XcodeHelper.app/Contents/MacOS/ibtoold",
        ] {
            assert!(!is_xcode_helper_daemon(no), "{no}");
        }
        let procs = vec![
            p(200, 1, 200, "ibtoold"),
            p(201, 1, 201, "IBAgent-iOS"),
            p(202, 1, 202, "SWBBuildService"),
            p(300, 1, 300, "xcodebuild"),
            p(301, 1, 301, "ibtoold"), // user binary outside Xcode.app
        ];
        let env = |_: u32| Some("mcp:fixture".to_owned());
        let args = |pid: u32| Some(vec![match pid {
            200 => "/Applications/Xcode.app/Contents/Developer/usr/bin/ibtoold",
            201 => "/Applications/Xcode.app/Contents/Developer/Platforms/iPhoneSimulator.platform/Developer/Library/Xcode/Overlays/IBAgent-iOS",
            202 => "/Applications/Xcode.app/Contents/SharedFrameworks/SwiftBuild.framework/Versions/A/PlugIns/SWBBuildService.bundle/Contents/MacOS/SWBBuildService",
            300 => "/Applications/Xcode.app/Contents/Developer/usr/bin/xcodebuild",
            _ => "/tmp/fixture/bin/ibtoold",
        }.to_owned()]);
        let got = attribute(&procs, &env, &args);
        let mut pids: Vec<u32> = got.get("mcp:fixture").map(|w| w.iter().map(|w| w.pid).collect()).unwrap_or_default();
        pids.sort();
        assert_eq!(pids, vec![300, 301], "{got:?}");

        // Indirect attribution routes (`leader` and `below`) when `ibtoold` is launched with bare argv[0] = "ibtoold":
        // `exe_of` (`proc_pidpath`) excludes it during attribution so neither a group member nor a parent shell inherits its thread.
        let indirect = vec![
            p(400, 1, 400, "ibtoold"),     // bare argv[0], real exe inside Xcode.app
            p(401, 1, 400, "sh"),          // group member whose leader is ibtoold (env hidden)
            p(410, 1, 410, "bash"),        // ancestor shell (env hidden) whose only child is ibtoold
            p(411, 410, 411, "ibtoold"),   // bare argv[0], real exe inside Xcode.app
        ];
        let ind_env = |pid: u32| matches!(pid, 400 | 411).then(|| "mcp:fixture".to_owned());
        let ind_args = |pid: u32| Some(vec![if matches!(pid, 400 | 411) { "ibtoold" } else { "sh" }.to_owned()]);
        let ind_exe = |pid: u32| {
            matches!(pid, 400 | 411).then(|| "/Applications/Xcode.app/Contents/Developer/usr/bin/ibtoold".to_owned())
        };
        let ind_got = attribute_with_exe(&indirect, &ind_env, &ind_args, &ind_exe);
        assert!(ind_got.is_empty(), "bare-basename ibtoold must not attribute via leader or below: {ind_got:?}");
    }

    /// positive OS process probe separates an idle Antigravity session
    /// (MCP servers only, or session stopped, even with lingering `ibtoold`) from a genuinely running
    /// shell command (child in its own process group, even when macOS hides `/bin/zsh`'s env) and
    /// returns `Unknown` for shared/non-Antigravity providers.
    #[test]
    fn probe_live_commands_distinguishes_idle_from_live_and_unknown() {
        let tid = "mcp:fixture";
        let host_exe = "/tmp/fixture/.t3/tools/antigravity-acp/darwin-arm64/versions/abc/antigravity";
        let ib_exe = "/Applications/Xcode.app/Contents/Developer/usr/bin/ibtoold";
        // Idle Antigravity host + MCP servers in its own pgid + lingering ibtoold -> None.
        let idle = vec![
            p(100, 50, 100, "antigravity"),
            p(101, 100, 100, "filmcraft-cli"),
            p(102, 100, 100, "heimdall-emergency"),
            p(200, 1, 200, "ibtoold"),
        ];
        let env_idle = |pid: u32| matches!(pid, 100 | 101 | 102 | 200).then(|| tid.to_owned());
        let exe_idle = |pid: u32| match pid {
            100 => Some(host_exe.to_owned()),
            200 => Some(ib_exe.to_owned()),
            _ => None,
        };
        assert_eq!(probe_live_commands(&idle, tid, Some("antigravity"), &env_idle, &|_| None, &exe_idle), CommandProbe::None);
        // Antigravity host stopped completely -> None.
        assert_eq!(probe_live_commands(&[p(200, 1, 200, "ibtoold")], tid, Some("antigravity"), &env_idle, &|_| None, &exe_idle), CommandProbe::None);
        // Running command shell under Antigravity (own pgid != host.pid, even with hidden env) -> Live.
        let mut busy = idle.clone();
        busy.push(p(300, 100, 300, "zsh"));
        busy.push(p(301, 300, 300, "cargo"));
        assert_eq!(probe_live_commands(&busy, tid, Some("antigravity"), &env_idle, &|_| None, &exe_idle), CommandProbe::Live);
        // Orphaned real watcher -> Live.
        let mut with_watcher = idle.clone();
        with_watcher.push(p(400, 1, 400, "python3"));
        let env_w = |pid: u32| matches!(pid, 100 | 101 | 102 | 200 | 400).then(|| tid.to_owned());
        assert_eq!(probe_live_commands(&with_watcher, tid, Some("antigravity"), &env_w, &|_| None, &exe_idle), CommandProbe::Live);
        // Unreadable Antigravity host env with hidden-env shell child -> Unknown (never None).
        let unreadable = vec![
            p(100, 50, 100, "antigravity"),
            p(300, 100, 300, "zsh"),
        ];
        assert_eq!(
            probe_live_commands(&unreadable, tid, Some("antigravity"), &|_| None, &|_| None, &exe_idle),
            CommandProbe::Unknown,
        );
        // Shared/non-Antigravity providers without an observed watcher -> Unknown (never None).
        for prov in [Some("codex"), Some("claudeAgent"), Some("opencode"), None] {
            assert_eq!(probe_live_commands(&[], tid, prov, &|_| None, &|_| None, &|_| None), CommandProbe::Unknown, "{prov:?}");
        }
    }

    #[test]
    fn the_cap_splits_live_from_outlived() {
        let w = |pid, start_ms| Watcher { pid, start_ms, name: "python3".into(), app: None };
        let now = WATCHER_CAP_MS + 10_000;
        let (live, old) = split(vec![w(1, 9_000), w(2, 20_000)], now);
        assert_eq!((live.iter().map(|w| w.pid).collect::<Vec<_>>(), old.iter().map(|w| w.pid).collect::<Vec<_>>()), (vec![2], vec![1]));
        assert_eq!(names(&old), "pid 1 (python3)");
    }

    /// The real scan finds a detached watcher this process starts with a thread id, and loses it once it exits.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_real_detached_watcher_is_found_by_its_thread_and_gone_once_it_exits() {
        let thread = format!("t-watch-{}", std::process::id());
        // Double fork: the watcher is orphaned to launchd, as `nohup … &` from a finished shell is. python3 from
        // /usr/bin is a shim; its child interpreter is no platform binary, so its environment is readable.
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", "/usr/bin/python3 -c 'import time; time.sleep(20)' </dev/null >/dev/null 2>&1 & echo $!"])
            .env(THREAD_ENV, &thread)
            .output()
            .unwrap();
        let pid: u32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
        let mut found = vec![];
        for _ in 0..50 {
            found = scan().remove(&thread).unwrap_or_default();
            if !found.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(!found.is_empty(), "the watcher {pid} was not found");
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        let mut gone = false;
        for _ in 0..50 {
            if scan().remove(&thread).unwrap_or_default().is_empty() {
                gone = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(gone, "the watcher still counts after it exited");
    }
}
