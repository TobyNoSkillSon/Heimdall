//! ---- t3native ---- Whether another Heimdall (the installed one, or Heimdall Alpha) runs now, and the hook found before
//! Heimdall T3 first took it. Shared by the app's daily-Heimdall watcher (`crates/app/src/t3native_daily.rs`, parity gap
//! 2) and this CLI's `harness apply`, so both decide who owns the deny-list hook by one rule: Heimdall T3 holds it only
//! while no other Heimdall runs (a failed process list counts as one running).
use std::path::{Path, PathBuf};

/// The other editions by app ID, and the names the log and the island use. ---- rename (pub1204/rename) ---- Since 4 Dec
/// this edition is plain "Heimdall" and runs from `Heimdall.app`, the personal edition's old bundle name, so another
/// Heimdall is known by its bundle's app ID, never by its path: matched by path, the renamed app took itself for the
/// personal one and never took the phone or the hook. The personal edition is "Old Heimdall" in what is said.
const OTHER_IDS: [(&str, &str); 2] = [(heimdall_home::PERSONAL_ID, "Old Heimdall"), (heimdall_home::PUBLIC_ID, "Heimdall Alpha")];
/// Only when a bundle's Info.plist cannot be read: the other editions' main executables (the end of the path).
const OTHERS: [(&str, &str); 2] = [("/Heimdall.app/Contents/MacOS/Heimdall", "Old Heimdall"), ("/Heimdall Alpha.app/Contents/MacOS/Heimdall", "Heimdall Alpha")];
/// Every edition's main executable inside its bundle.
const MAIN: &str = "/Contents/MacOS/Heimdall";

/// The other edition running, if any: a process whose executable (`ps -o pid=,comm=`, the full path on macOS) is a
/// bundle's main `Contents/MacOS/Heimdall`, that runs with no arguments (`ps -o pid=,args=` is exactly that path), so
/// guardian children, lab runs and commands that only name it are not counted, and whose bundle is another edition by
/// its app ID (`OTHER_IDS`; by [`OTHERS`]' paths only when its Info.plist cannot be read). This process's own bundle is
/// never another Heimdall, nor is any bundle with this edition's ID. The app's folder may hold spaces (round 3 review,
/// sol B7 / neon N14: matched by the executable's own path, not by splitting the command line).
pub fn other_running<'a>(comms: impl IntoIterator<Item = &'a str>, args: impl IntoIterator<Item = &'a str>) -> Option<&'static str> {
    let own = std::env::current_exe().ok().and_then(|e| own_bundle(&e));
    other_running_by(comms, args, own.as_deref(), &heimdall_home::bundle_id_of)
}

/// [`other_running`] with this process's bundle and the app-ID reader given (tests).
pub fn other_running_by<'a>(comms: impl IntoIterator<Item = &'a str>, args: impl IntoIterator<Item = &'a str>, own: Option<&Path>,
    id_of: &dyn Fn(&Path) -> Option<String>) -> Option<&'static str> {
    let split = |l: &'a str| l.trim().split_once(' ').map(|(pid, rest)| (pid.to_owned(), rest.trim()));
    let args: std::collections::HashMap<String, &str> = args.into_iter().filter_map(split).collect();
    comms.into_iter().filter_map(split).find_map(|(pid, exe_path)| {
        if args.get(&pid) != Some(&exe_path) { return None; }
        match_other_edition(exe_path, own, id_of)
    })
}

/// Matches a bundle main executable path against the other Heimdall editions, skipping `own`.
fn match_other_edition(exe_path: &str, own: Option<&Path>, id_of: &dyn Fn(&Path) -> Option<String>) -> Option<&'static str> {
    if !exe_path.starts_with('/') || !exe_path.ends_with(MAIN) { return None; }
    let bundle = Path::new(&exe_path[..exe_path.len() - MAIN.len()]);
    if own == Some(bundle) { return None; }
    match id_of(bundle) {
        Some(id) => OTHER_IDS.iter().find(|(other, _)| *other == id).map(|(_, name)| *name),
        None => OTHERS.iter().find(|(exe, _)| exe_path.ends_with(exe)).map(|(_, name)| *name),
    }
}

/// Result of reading a candidate process's `argv` via `KERN_PROCARGS2`.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ArgsRead {
    /// The process's `argv[0..argc]`.
    Args(Vec<String>),
    /// The process exited before its `argv` could be read.
    Exited,
    /// The process could not be inspected (OS/permission error): fail safe to [`UNKNOWN`].
    Error,
}

/// Decides whether another Heimdall's main process runs from an in-process PID list, executable paths, and
/// lazy `argv` reads (`KERN_PROCARGS2` is called only for candidate other-edition main binaries). Any failure to
/// list processes, verify our own path readability, or inspect a live candidate fails safe to [`UNKNOWN`].
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn other_running_native(
    pids: Result<Vec<u32>, ()>,
    own_pid: Option<u32>,
    own: Option<&Path>,
    path_of: &dyn Fn(u32) -> Option<String>,
    args_of: &dyn Fn(u32) -> ArgsRead,
    id_of: &dyn Fn(&Path) -> Option<String>,
) -> Option<&'static str> {
    let Ok(pids) = pids else { return Some(UNKNOWN); };
    if pids.is_empty() { return Some(UNKNOWN); }
    if let Some(me) = own_pid {
        if pids.contains(&me) && path_of(me).is_none() {
            return Some(UNKNOWN);
        }
    }
    let mut saw_unknown = false;
    for pid in pids {
        if own_pid == Some(pid) { continue; }
        let Some(exe_path) = path_of(pid) else { continue };
        let Some(name) = match_other_edition(&exe_path, own, id_of) else { continue };
        match args_of(pid) {
            ArgsRead::Args(argv) if argv.len() == 1 && argv[0] == exe_path => return Some(name),
            ArgsRead::Args(_) | ArgsRead::Exited => {}
            ArgsRead::Error => saw_unknown = true,
        }
    }
    saw_unknown.then_some(UNKNOWN)
}

/// Extracts `argv[0..argc]` from a macOS `KERN_PROCARGS2` buffer:
/// native `i32` argc, NUL-terminated `exec_path`, one or more NUL padding bytes, then `argc` NUL-terminated argv strings.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn parse_procargs_argv(buffer: &[u8]) -> Option<Vec<String>> {
    let argc_raw = i32::from_ne_bytes(buffer.get(..4)?.try_into().ok()?);
    if argc_raw < 0 { return None; }
    let argc = argc_raw as usize;
    let rest = &buffer[4..];
    let path_end = rest.iter().position(|&b| b == 0)?;
    if argc == 0 { return Some(Vec::new()); }
    let after_path = &rest[path_end..];
    let argv_start = after_path.iter().position(|&b| b != 0)?;
    let mut tail = &after_path[argv_start..];
    let mut out = Vec::with_capacity(argc.min(64));
    for _ in 0..argc {
        let end = tail.iter().position(|&b| b == 0)?;
        out.push(String::from_utf8_lossy(&tail[..end]).into_owned());
        tail = &tail[end + 1..];
    }
    Some(out)
}

/// The bundle an executable inside `<bundle>/Contents/MacOS/` belongs to.
fn own_bundle(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent().filter(|p| p.file_name().is_some_and(|n| n == "MacOS"))?;
    let contents = macos.parent().filter(|p| p.file_name().is_some_and(|n| n == "Contents"))?;
    contents.parent().map(Path::to_path_buf)
}

/// Said when the process list cannot be read: Heimdall T3 then takes nothing (review 21 Nov, 5: a failed check never
/// counts as "nothing else runs").
pub const UNKNOWN: &str = "another Heimdall (the process list could not be read)";

#[cfg(target_os = "macos")]
mod macos_proc {
    use super::{parse_procargs_argv, ArgsRead};
    use std::ffi::{c_int, c_uint, c_void};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const PROC_PIDPATHINFO_MAXSIZE: usize = 4096;
    const CTL_KERN: c_int = 1;
    const KERN_ARGMAX: c_int = 8;
    const KERN_PROCARGS2: c_int = 49;

    extern "C" {
        fn proc_listallpids(buffer: *mut c_void, buffersize: c_int) -> c_int;
        fn proc_pidpath(pid: c_int, buffer: *mut c_void, buffersize: u32) -> c_int;
        fn sysctl(
            name: *mut c_int,
            namelen: c_uint,
            oldp: *mut c_void,
            oldlenp: *mut usize,
            newp: *mut c_void,
            newlen: usize,
        ) -> c_int;
    }

    pub fn list_all_pids() -> Result<Vec<u32>, ()> {
        let est = unsafe { proc_listallpids(std::ptr::null_mut(), 0) };
        if est <= 0 { return Err(()); }
        let mut cap = (est as usize).saturating_add(128).max(1024);
        for _ in 0..3 {
            let mut pids = vec![0i32; cap];
            let bytes = (pids.len() * std::mem::size_of::<i32>()).min(c_int::MAX as usize) as c_int;
            let count = unsafe { proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
            if count <= 0 { return Err(()); }
            let count = (count as usize).min(pids.len());
            if count < pids.len() {
                pids.truncate(count);
                return Ok(pids.into_iter().filter(|&p| p > 0).map(|p| p as u32).collect());
            }
            cap = cap.saturating_mul(2).min(65_536);
        }
        Err(())
    }

    pub fn pid_path(pid: u32) -> Option<String> {
        let mut buf = [0u8; PROC_PIDPATHINFO_MAXSIZE];
        let n = unsafe { proc_pidpath(pid as c_int, buf.as_mut_ptr().cast(), buf.len() as u32) };
        (n > 0).then(|| String::from_utf8_lossy(&buf[..(n as usize).min(buf.len())]).into_owned())
    }

    fn arg_max() -> Option<usize> {
        static ARG_MAX: AtomicUsize = AtomicUsize::new(0);
        let cached = ARG_MAX.load(Ordering::Relaxed);
        if cached > 0 { return Some(cached); }
        let mut limit: c_int = 0;
        let mut size = std::mem::size_of_val(&limit);
        let mut mib = [CTL_KERN, KERN_ARGMAX];
        let rc = unsafe {
            sysctl(mib.as_mut_ptr(), 2, (&mut limit as *mut c_int).cast(), &mut size, std::ptr::null_mut(), 0)
        };
        if rc == 0 && limit > 0 {
            let cap = (limit as usize).max(4096);
            ARG_MAX.store(cap, Ordering::Relaxed);
            Some(cap)
        } else {
            None
        }
    }

    pub fn pid_args(pid: u32) -> ArgsRead {
        let Some(cap) = arg_max() else { return ArgsRead::Error };
        let mut buf = vec![0u8; cap];
        let mut size = buf.len();
        let mut mib = [CTL_KERN, KERN_PROCARGS2, pid as c_int];
        let rc = unsafe {
            sysctl(mib.as_mut_ptr(), 3, buf.as_mut_ptr().cast(), &mut size, std::ptr::null_mut(), 0)
        };
        if rc != 0 {
            return if pid_path(pid).is_none() { ArgsRead::Exited } else { ArgsRead::Error };
        }
        buf.truncate(size);
        match parse_procargs_argv(&buf) {
            Some(argv) => ArgsRead::Args(argv),
            None => ArgsRead::Error,
        }
    }
}

/// Asks the process list now; a failed process-list read counts as another Heimdall running.
/// On macOS this reads in-process via `proc_listallpids` + `proc_pidpath` + `KERN_PROCARGS2` (zero subprocesses).
#[cfg(target_os = "macos")]
pub fn other_now() -> Option<&'static str> {
    let own = std::env::current_exe().ok().and_then(|e| own_bundle(&e));
    other_running_native(
        macos_proc::list_all_pids(),
        Some(std::process::id()),
        own.as_deref(),
        &macos_proc::pid_path,
        &macos_proc::pid_args,
        &heimdall_home::bundle_id_of,
    )
}

/// Asks the process list now; a failed `ps` counts as another Heimdall running.
#[cfg(not(target_os = "macos"))]
pub fn other_now() -> Option<&'static str> {
    let ps = |column: &str| match std::process::Command::new("/bin/ps").args(["-axww", "-o", column]).output() {
        Ok(out) if out.status.success() => Some(String::from_utf8_lossy(&out.stdout).into_owned()),
        _ => None,
    };
    match (ps("pid=,comm="), ps("pid=,args=")) {
        (Some(comms), Some(args)) => other_running(comms.lines(), args.lines()),
        _ => Some(UNKNOWN),
    }
}

/// The Heimdall deny-list hook a Claude Code `settings.json` holds now (its `PermissionRequest` command), if any.
pub fn current_hook(settings: &Path) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(settings).ok()?).ok()?;
    v["hooks"]["PermissionRequest"].as_array()?.iter()
        .flat_map(|entry| entry["hooks"].as_array().cloned().unwrap_or_default())
        .filter_map(|h| h["command"].as_str().map(str::to_owned))
        .find(|c| c.contains("heimdall-emergency") && c.contains(" hook permission "))
}

/// Round 3 review (sol B7): another Heimdall came back after Heimdall T3 wrote its hook (a write that landed just after
/// that Heimdall's own start pass, which writes its hook once). When the hook in `settings` is still Heimdall T3's
/// (`ours`), the hook from before the first takeover is written back. Returns whether it wrote.
pub fn hand_back(settings: &Path, backups: &Path, ours: &str) -> Result<bool, String> {
    if current_hook(settings).as_deref() != Some(ours) { return Ok(false); }
    let kept: serde_json::Value = match std::fs::read(backups.join(HOOK_BEFORE)) {
        Ok(b) => serde_json::from_slice(&b).map_err(|e| format!("{HOOK_BEFORE}: {e}"))?,
        Err(_) => return Ok(false),
    };
    let Some(before) = kept["commands"].as_array().into_iter().flatten().filter_map(|c| c.as_str()).find(|c| c.contains(" hook permission ")) else { return Ok(false) };
    crate::approvals::install(settings, Some(before))
}

/// The file the hook found before Heimdall T3 first took it is kept in (for a hand rollback).
pub const HOOK_BEFORE: &str = "hook-before-t3.json";

/// Keeps the Heimdall hook commands `settings` (a Claude Code `settings.json`) holds now, once: an existing record is
/// never overwritten, so it always names the hook from before the first takeover. Returns whether it wrote.
pub fn keep_hook_before(settings: &Path, backups: &Path) -> std::io::Result<bool> {
    let out = backups.join(HOOK_BEFORE);
    if out.exists() { return Ok(false); }
    let Ok(text) = std::fs::read_to_string(settings) else { return Ok(false) };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { return Ok(false) };
    let commands: Vec<String> = ["PermissionRequest", "PreToolUse"].iter()
        .flat_map(|event| v["hooks"][event].as_array().cloned().unwrap_or_default())
        .flat_map(|entry| entry["hooks"].as_array().cloned().unwrap_or_default())
        .filter_map(|h| h["command"].as_str().map(str::to_owned))
        .filter(|c| c.contains("heimdall-emergency"))
        .collect();
    if commands.is_empty() { return Ok(false); }
    std::fs::create_dir_all(backups)?;
    let body = serde_json::json!({"settings": settings, "commands": commands, "note": "the Heimdall hook before Heimdall T3 took it; the installed Heimdall writes its own back at its next start"});
    std::fs::write(&out, serde_json::to_vec_pretty(&body)?)?;
    Ok(true)
}

#[cfg(test)]
#[path = "daily_tests.rs"]
mod tests;
