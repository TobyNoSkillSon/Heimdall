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
        if !exe_path.starts_with('/') || !exe_path.ends_with(MAIN) || args.get(&pid) != Some(&exe_path) { return None; }
        let bundle = Path::new(&exe_path[..exe_path.len() - MAIN.len()]);
        if own == Some(bundle) { return None; }
        match id_of(bundle) {
            Some(id) => OTHER_IDS.iter().find(|(other, _)| *other == id).map(|(_, name)| *name),
            None => OTHERS.iter().find(|(exe, _)| exe_path.ends_with(exe)).map(|(_, name)| *name),
        }
    })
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

/// Asks the process list now; a failed `ps` counts as another Heimdall running.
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
