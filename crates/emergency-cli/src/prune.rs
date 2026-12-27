//! ---- night1201 system ---- The guarded prune of archived transcripts (bug note 2026-11-30T13-19-30).
//!
//! 30 Nov 13:40: about 47 GB of Claude Code transcripts (and 3.9 GB of Antigravity's) were byte-exact copies in the
//! Vault archive (`System/bin/vault-archive`, System/history/unified/README.md). Toby approved removing the duplicates,
//! but a card grants at most 64 paths and these were about 9,100 files, so nothing could clear them. This is the
//! built-in path: one click (`grants::Scope::PruneTranscripts`) runs it once, and his click on a "daily" option
//! (`grants::Scope::PruneSchedule`) turns on a daily run, so copies never pile up again. Off until he does.
//!
//! What it removes, and nothing else:
//! - files under `~/.claude*/projects/<project>/` (a session's transcript, its sub-agent transcripts and tool-result
//!   files), never a project's `memory/` folder (Claude's own notes, not a transcript);
//! - files under Antigravity's `~/.t3/userdata/providers/antigravity/*/antigravity-acp/brain/` (its transcripts);
//! - only plain files (never a link), untouched for `MIN_AGE` (a live or recently resumed session keeps its file), and
//!   only when the archive's copy is byte-exact *now*: `vault-archive cat --include-forgotten <path>` is read for that
//!   file at run time and its SHA-256 and length must equal the file's (no list from an earlier check is trusted). A
//!   file not archived, archived differently (it grew since), unreadable, or changed between the check and the delete
//!   stays. Then empty folders it leaves are removed (`rmdir`, never a root).
//!
//! Every removal is logged with its size (`LOG`), and each run's totals go to `RUNS`.
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// The archive's command, under the Vault.
pub const VERIFIER: &str = "System/bin/vault-archive";
/// A file younger than this stays (its session may still be running or be resumed).
pub const MIN_AGE: Duration = Duration::from_secs(7 * 24 * 3600);
/// One line per removed file and per run, under the data folder.
pub const LOG: &str = "logs/transcript-prune.log";
/// One JSON line per run.
pub const RUNS: &str = "transcript-prune/runs.jsonl";
/// Held while a run goes.
const LOCK: &str = "transcript-prune/run.lock";
/// The daily run's switch. Inside `approvals/`, where no agent tool call may write (`grants::touches`): only this CLI,
/// after Toby's click, turns it on.
pub const SCHEDULE: &str = "approvals/transcript-prune-schedule.json";
/// The local hours a daily run may start in: after the archive's own daily update (Heimdall's wake at 05:00,
/// System/history/unified/README.md "Schedule"), before the day starts.
pub const WINDOW: std::ops::Range<u32> = 5..9;
/// The least time between two daily runs.
pub const EVERY: Duration = Duration::from_secs(20 * 3600);

/// What the archive says about one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Its archived copy has the same bytes.
    Exact,
    /// Archived, with other bytes (it grew or changed since).
    Differs,
    /// Not archived, or the archive could not be read; why.
    Unverified(String),
}

/// Checks one file against the archive, given the file's SHA-256 and length.
pub trait Verifier {
    fn verify(&self, path: &Path, sha: &[u8; 32], len: u64) -> Verdict;

    fn verify_until(&self, path: &Path, sha: &[u8; 32], len: u64, _deadline: Option<Instant>) -> Verdict {
        self.verify(path, sha, len)
    }
}

/// `vault-archive cat --include-forgotten <path>` at nice 19: the archived bytes of the file's current generation,
/// streamed and hashed, never kept.
pub struct ArchiveCommand { pub program: PathBuf }
impl Verifier for ArchiveCommand {
    fn verify(&self, path: &Path, sha: &[u8; 32], len: u64) -> Verdict {
        self.verify_until(path, sha, len, None)
    }

    fn verify_until(&self, path: &Path, sha: &[u8; 32], len: u64, deadline: Option<Instant>) -> Verdict {
        use sha2::Digest;
        use std::os::unix::{net::UnixStream, process::CommandExt};
        use std::os::fd::OwnedFd;
        // Bound manual checks too. Nonblocking readers let us abandon inherited descriptors
        // even if a descendant escapes the verifier's process group.
        let limit = Instant::now() + Duration::from_secs(300);
        let until = deadline.map_or(limit, |d| d.min(limit));
        let stream = || -> std::io::Result<_> {
            let (reader, writer) = UnixStream::pair()?;
            reader.set_nonblocking(true)?;
            Ok((reader, OwnedFd::from(writer)))
        };
        let ((mut out, stdout), (mut err, stderr)) = match stream().and_then(|a| stream().map(|b| (a, b))) {
            Ok(pair) => pair,
            Err(e) => return Verdict::Unverified(e.to_string()),
        };
        let child = std::process::Command::new("/usr/bin/nice")
            .args(["-n", "19"]).arg(&self.program).args(["cat", "--include-forgotten"]).arg(path)
            .stdin(std::process::Stdio::null()).stdout(stdout).stderr(stderr)
            .process_group(0).spawn();
        let mut child = match child { Ok(c) => c, Err(e) => return Verdict::Unverified(format!("{}: {e}", self.program.display())) };
        let mut hasher = sha2::Sha256::new();
        let (mut seen, mut buf) = (0u64, vec![0u8; 1 << 16]);
        let mut diagnostic = Vec::new();
        let mut eof = [false; 2];
        // Don't reap the group leader until both streams close. Its PID stays reserved
        // while a descendant holds either stream open.
        let failure = 'read: loop {
            if Instant::now() >= until { break Verdict::Unverified("archive verification timed out".into()); }
            let mut progress = false;
            for (i, reader) in [&mut out, &mut err].into_iter().enumerate() {
                if eof[i] { continue; }
                match reader.read(&mut buf) {
                    Ok(0) => eof[i] = true,
                    Ok(n) => {
                        progress = true;
                        if i == 0 {
                            seen += n as u64;
                            if seen > len { break 'read Verdict::Differs; }
                            hasher.update(&buf[..n]);
                        } else {
                            diagnostic.extend_from_slice(&buf[..n.min(4096 - diagnostic.len())]);
                        }
                    }
                    Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted) => {}
                    Err(e) => break 'read Verdict::Unverified(format!("reading the archive: {e}")),
                }
            }
            if eof == [true, true] {
                match child.try_wait() {
                    Ok(Some(status)) if status.success() => {
                        let got: [u8; 32] = hasher.finalize().into();
                        return if seen == len && got == *sha { Verdict::Exact } else { Verdict::Differs };
                    }
                    Ok(Some(status)) => return Verdict::Unverified(String::from_utf8_lossy(&diagnostic)
                        .lines().next().map(str::to_owned).unwrap_or_else(|| format!("exit {status}"))),
                    Ok(None) => {}
                    Err(e) => break Verdict::Unverified(e.to_string()),
                }
            }
            if !progress { std::thread::sleep(Duration::from_millis(5).min(until.saturating_duration_since(Instant::now()))); }
        };
        unsafe extern "C" { fn killpg(group: i32, signal: i32) -> i32; }
        // SAFETY: process_group(0) isolated this unreaped child and its helpers. SIGKILL is 9 on Darwin/Linux.
        unsafe { killpg(child.id() as i32, 9); }
        let _ = child.kill();
        let _ = child.wait();
        failure
    }
}

/// The folders the prune reads, in the user's home folder `user`: each `.claude` or `.claude-*` folder's `projects`,
/// and each Antigravity instance's `brain`. Real folders only (a link is not followed).
pub fn roots(user: &Path) -> Vec<Root> {
    let dir = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
    let mut out = vec![];
    let mut names: Vec<String> = std::fs::read_dir(user).into_iter().flatten().flatten()
        .filter_map(|e| e.file_name().to_str().map(str::to_owned))
        .filter(|n| n == ".claude" || n.starts_with(".claude-")).collect();
    names.sort();
    for n in names {
        let home = user.join(&n);
        if dir(&home) && dir(&home.join("projects")) { out.push(Root { path: home.join("projects"), kind: Kind::Claude }); }
    }
    let providers = user.join(".t3/userdata/providers/antigravity");
    if dir(&providers) {
        let mut found: Vec<PathBuf> = std::fs::read_dir(&providers).into_iter().flatten().flatten()
            .map(|e| e.path().join("antigravity-acp/brain")).collect();
        found.sort();
        for brain in found {
            if dir(&brain) && brain.parent().is_some_and(dir) && brain.parent().and_then(Path::parent).is_some_and(dir) {
                out.push(Root { path: brain, kind: Kind::Antigravity });
            }
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind { Claude, Antigravity }
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Root { pub path: PathBuf, pub kind: Kind }

/// The files under `root` the prune may consider: plain files, never inside a Claude project's `memory/`, last changed
/// before `cutoff`. Links are never followed.
pub fn candidates(root: &Root, cutoff: std::time::SystemTime) -> Vec<PathBuf> {
    let mut out = vec![];
    let mut stack = vec![(root.path.clone(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let path = e.path();
            let Ok(m) = std::fs::symlink_metadata(&path) else { continue };
            if m.is_dir() {
                // `<projects>/<project>/memory`: Claude Code's own notes for the project.
                if root.kind == Kind::Claude && depth == 1 && e.file_name() == "memory" { continue; }
                stack.push((path, depth + 1));
            } else if m.is_file() && (depth >= 1 || root.kind == Kind::Antigravity) {
                if m.modified().is_ok_and(|t| t <= cutoff) { out.push(path); }
            }
        }
    }
    out.sort();
    out
}

/// One run's totals.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub removed: Vec<(PathBuf, u64)>,
    /// Bytes on disk freed (allocated blocks of the removed files).
    pub freed: u64,
    pub checked: usize,
    pub differs: usize,
    pub unverified: usize,
    /// Changed between the check and the delete, or could not be read or removed.
    pub changed: usize,
    pub errors: Vec<String>,
    pub folders_removed: usize,
    /// The run stopped early (its deadline, or `stop`).
    pub stopped: bool,
}
impl Report {
    pub fn summary(&self, check: bool) -> String {
        let gb = self.freed as f64 / 1e9;
        let verb = if check { "would remove" } else { "removed" };
        format!("{verb} {} archived transcript files ({gb:.2} GB); checked {}; kept {} that differ from the archive, {} not verified, {} changed or unreadable{}{}",
            self.removed.len(), self.checked, self.differs, self.unverified, self.changed,
            if self.errors.is_empty() { String::new() } else { format!("; {} errors", self.errors.len()) },
            if self.stopped { "; stopped before the end" } else { "" })
    }
}

/// How one run goes.
pub struct Options<'a> {
    pub user: &'a Path,
    pub data: &'a Path,
    pub verifier: &'a dyn Verifier,
    /// Verify and report only; delete nothing.
    pub check: bool,
    pub min_age: Duration,
    pub deadline: Option<Instant>,
    /// Asked during traversal and before removal: true stops the run (the Mac went on battery).
    pub stop: &'a dyn Fn() -> bool,
    /// Why it runs, for the log: `card ask-…`, `daily`, `check`.
    pub why: &'a str,
}

/// Runs the prune once. Each file is hashed, checked against the archive, checked unchanged and only then removed.
pub fn run(o: &Options) -> Report {
    // One run at a time (a card's run and the daily one): the second reports it and touches nothing.
    let lock_path = o.data.join(LOCK);
    if let Some(dir) = lock_path.parent() { let _ = std::fs::create_dir_all(dir); }
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lock_path);
    let _held = match lock {
        Ok(f) if f.try_lock().is_ok() => f,
        _ => return Report { stopped: true, errors: vec!["another prune is running".into()], ..Default::default() },
    };
    let started = std::time::SystemTime::now();
    let cutoff = started.checked_sub(o.min_age).unwrap_or(std::time::UNIX_EPOCH);
    let mut r = Report::default();
    let cancelled = || o.deadline.is_some_and(|d| Instant::now() >= d) || (o.stop)();
    let roots = roots(o.user);
    'roots: for root in &roots {
        for path in candidates(root, cutoff) {
            if cancelled() { r.stopped = true; break 'roots; }
            r.checked += 1;
            let Some((sha, before)) = digest(&path) else { r.changed += 1; continue };
            let verdict = o.verifier.verify_until(&path, &sha, before.len, o.deadline);
            if cancelled() { r.stopped = true; break 'roots; }
            match verdict {
                Verdict::Exact => {}
                Verdict::Differs => { r.differs += 1; continue }
                Verdict::Unverified(_) => { r.unverified += 1; continue }
            }
            // The same file as was hashed: nothing wrote it meanwhile.
            if stamp(&path).as_ref() != Some(&before) { r.changed += 1; continue }
            if !o.check {
                if let Err(e) = std::fs::remove_file(&path) { r.changed += 1; r.errors.push(format!("{}: {e}", path.display())); continue }
                log(o.data, &format!("removed {} {}", before.blocks, path.display()));
            }
            r.freed += before.blocks;
            r.removed.push((path, before.blocks));
        }
    }
    if !o.check && !r.stopped {
        for root in &roots {
            if !remove_empty(&root.path, root, &cancelled, &mut r.folders_removed) {
                r.stopped = true;
                break;
            }
        }
    }
    let line = r.summary(o.check);
    log(o.data, &format!("{} ({}): {line}", if o.check { "check" } else { "run" }, o.why));
    let ms = |t: std::time::SystemTime| t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    append(&o.data.join(RUNS), &json!({
        "startedMs": ms(started), "endedMs": ms(std::time::SystemTime::now()), "why": o.why, "check": o.check,
        "removed": r.removed.len(), "freedBytes": r.freed, "checked": r.checked, "differs": r.differs,
        "unverified": r.unverified, "changed": r.changed, "errors": r.errors.len(), "foldersRemoved": r.folders_removed, "stopped": r.stopped,
    }).to_string());
    r
}

/// A file's identity and size at one moment: what must not change between its check and its delete.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Stamp { dev: u64, ino: u64, len: u64, mtime_ns: i128, blocks: u64 }
fn stamp(path: &Path) -> Option<Stamp> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::symlink_metadata(path).ok().filter(|m| m.is_file())?;
    Some(Stamp { dev: m.dev(), ino: m.ino(), len: m.len(), mtime_ns: m.mtime() as i128 * 1_000_000_000 + m.mtime_nsec() as i128, blocks: m.blocks().saturating_mul(512) })
}
/// The file's SHA-256, and its stamp from before reading it (a file that changed while read is not this file).
fn digest(path: &Path) -> Option<([u8; 32], Stamp)> {
    use sha2::Digest;
    let before = stamp(path)?;
    let mut f = std::fs::File::open(path).ok()?;
    let mut hasher = sha2::Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 { break; }
        hasher.update(&buf[..n]);
    }
    (stamp(path).as_ref() == Some(&before)).then(|| (hasher.finalize().into(), before))
}

/// Removes the empty folders under `root` (deepest first; never `root`, never a link, never a Claude `memory/`).
fn remove_empty(dir: &Path, root: &Root, cancelled: &dyn Fn() -> bool, removed: &mut usize) -> bool {
    if cancelled() { return false; }
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if cancelled() { return false; }
        let p = e.path();
        if !std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir()) { continue; }
        if root.kind == Kind::Claude && p.parent().and_then(Path::parent) == Some(root.path.as_path()) && e.file_name() == "memory" { continue; }
        if !remove_empty(&p, root, cancelled, removed) || cancelled() { return false; }
        if std::fs::remove_dir(&p).is_ok() { *removed += 1; }
    }
    true
}

fn log(data: &Path, line: &str) {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    append(&data.join(LOG), &format!("{secs} {line}"));
}
fn append(path: &Path, line: &str) {
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(dir) = path.parent() { let _ = std::fs::create_dir_all(dir); }
    if let Ok(mut f) = std::fs::OpenOptions::new().append(true).create(true).mode(0o600).open(path) { let _ = writeln!(f, "{line}"); }
}

// --- The daily run's switch ---
/// Whether Toby turned on the daily prune (off when the file is missing or unreadable).
pub fn schedule_on(data: &Path) -> bool {
    std::fs::read_to_string(data.join(SCHEDULE)).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).is_some_and(|v| v["on"] == true)
}
/// Writes the switch: on only from a grant's `PruneSchedule` (this CLI, after his click), off from anyone.
pub fn set_schedule(data: &Path, on: bool, why: &str) -> Result<(), String> {
    let path = data.join(SCHEDULE);
    if let Some(dir) = path.parent() { std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?; }
    let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    std::fs::write(&path, json!({"on": on, "atMs": at, "why": why}).to_string() + "\n").map_err(|e| format!("{}: {e}", path.display()))?;
    log(data, &format!("daily prune turned {} ({why})", if on { "on" } else { "off" }));
    Ok(())
}
/// When the last run started (ms since the epoch), from `RUNS`; check runs do not count.
pub fn last_run_ms(data: &Path) -> Option<u64> {
    let text = std::fs::read_to_string(data.join(RUNS)).ok()?;
    text.lines().rev().filter_map(|l| serde_json::from_str::<Value>(l).ok()).find(|v| v["check"] != true).and_then(|v| v["startedMs"].as_u64())
}
/// Whether a daily run is due: switched on, on mains power, in `WINDOW` (local hour) and `EVERY` since the last run.
pub fn due(on: bool, on_ac: bool, local_hour: u32, now_ms: u64, last_ms: Option<u64>) -> bool {
    on && on_ac && WINDOW.contains(&local_hour) && last_ms.is_none_or(|l| now_ms.saturating_sub(l) >= EVERY.as_millis() as u64)
}
/// Whether the Mac draws from mains power now (`pmset -g batt`); unknown counts as battery.
pub fn on_ac() -> bool {
    std::process::Command::new("/usr/bin/pmset").args(["-g", "batt"]).output().ok()
        .is_some_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains("'AC Power'"))
}
// --- end the daily run's switch ---

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A fake `vault-archive`: `cat --include-forgotten <path>` prints `<archive>/<path>`'s bytes, or exits 2 ("not
    /// archived") when there is none, as the real one does. Every path it was asked about is appended to `asked`.
    fn fake_verifier(dir: &Path) -> (ArchiveCommand, PathBuf) {
        let archive = dir.join("archive");
        std::fs::create_dir_all(&archive).unwrap();
        let script = dir.join("bin/vault-archive");
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        std::fs::write(&script, format!("#!/bin/sh\n[ \"$1\" = cat ] && [ \"$2\" = --include-forgotten ] || exit 9\necho \"$3\" >> '{0}/asked'\nf='{0}'\"$3\"\n[ -f \"$f\" ] || {{ echo \"vault-archive: error: not archived: $3\" >&2; exit 2; }}\nexec cat \"$f\"\n", archive.display())).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        (ArchiveCommand { program: script }, archive)
    }
    fn put(path: &Path, bytes: &[u8], days_old: u64) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
        let t = std::time::SystemTime::now() - Duration::from_secs(days_old * 24 * 3600);
        std::fs::File::options().write(true).open(path).unwrap().set_modified(t).unwrap();
    }
    fn archived(archive: &Path, path: &Path, bytes: &[u8]) {
        let copy = archive.join(path.strip_prefix("/").unwrap());
        std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
        std::fs::write(copy, bytes).unwrap();
    }

    /// Bug note 2026-11-30T13-19-30: only files whose archive copy is byte-exact at run time go; an unverified, changed
    /// or missing copy is kept, as is anything outside the transcripts, a project's memory, a link and a young file.
    #[test]
    fn the_prune_removes_only_verified_copies() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let (user, data) = (root.join("home"), root.join("data"));
        let (verifier, archive) = fake_verifier(&root);
        let p1 = user.join(".claude/projects/-Users-t-Vault");
        let p2 = user.join(".claude-account2/projects/-Users-t");
        let brain = user.join(".t3/userdata/providers/antigravity/abc/antigravity-acp/brain/conv-1");
        let session = b"{\"type\":\"user\"}\n{\"type\":\"assistant\"}\n";
        // Archived byte-exact: these go.
        let exact = [p1.join("s1.jsonl"), p1.join("s1/subagents/agent-a.jsonl"), p1.join("s1/tool-results/r.txt"), p2.join("s2.jsonl"),
            brain.join(".system_generated/logs/chunks/transcript_full/0.jsonl")];
        for p in &exact { put(p, session, 30); archived(&archive, p, session); }
        // Kept: grew since it was archived, archived with other bytes, archived longer, not archived, too young, not a
        // transcript (memory, a file beside the projects folder, Antigravity outside brain), a link.
        let grew = p1.join("grew.jsonl");
        put(&grew, b"{\"a\":1}\n{\"b\":2}\n", 30); archived(&archive, &grew, b"{\"a\":1}\n");
        let other = p1.join("other.jsonl");
        put(&other, b"{\"a\":1}\n", 30); archived(&archive, &other, b"{\"a\":2}\n");
        let longer = p2.join("longer.jsonl");
        put(&longer, b"{\"a\":1}\n", 30); archived(&archive, &longer, b"{\"a\":1}\n{\"more\":true}\n");
        let missing = p2.join("missing.jsonl");
        put(&missing, session, 30);
        let young = p2.join("young.jsonl");
        put(&young, session, 1); archived(&archive, &young, session);
        let memory = p1.join("memory/MEMORY.md");
        put(&memory, b"notes", 30); archived(&archive, &memory, b"notes");
        let beside = user.join(".claude/history.jsonl");
        put(&beside, session, 30); archived(&archive, &beside, session);
        let conversations = user.join(".t3/userdata/providers/antigravity/abc/antigravity-acp/conversations/c.db");
        put(&conversations, b"db", 30); archived(&archive, &conversations, b"db");
        let link = p1.join("link.jsonl");
        std::os::unix::fs::symlink(&beside, &link).unwrap();
        let kept = [&grew, &other, &longer, &missing, &young, &memory, &beside, &conversations];

        let never = || false;
        let opts = |check: bool| Options { user: &user, data: &data, verifier: &verifier, check, min_age: MIN_AGE, deadline: None, stop: &never, why: "test" };
        // A check deletes nothing and reports the same.
        let c = run(&opts(true));
        assert_eq!(c.removed.len(), exact.len(), "{c:?}");
        assert!(exact.iter().chain(kept.iter().copied()).all(|p| p.exists()), "a check removes nothing");
        let r = run(&opts(false));
        let mut removed: Vec<PathBuf> = r.removed.iter().map(|(p, _)| p.clone()).collect();
        removed.sort();
        let mut want = exact.to_vec();
        want.sort();
        assert_eq!(removed, want);
        assert!(exact.iter().all(|p| !p.exists()));
        for p in kept { assert!(p.exists(), "kept: {}", p.display()); }
        assert!(std::fs::symlink_metadata(&link).is_ok(), "a link is never removed");
        assert_eq!((r.differs, r.unverified), (3, 1), "{r:?}");
        assert!(r.freed > 0 && r.freed == r.removed.iter().map(|(_, b)| b).sum::<u64>());
        // Empty session folders go; the roots and a project's memory stay.
        assert!(!p1.join("s1").exists() && p1.join("memory").exists() && user.join(".claude/projects").exists() && user.join(".claude-account2/projects").exists());
        assert!(!brain.exists() && user.join(".t3/userdata/providers/antigravity/abc/antigravity-acp/brain").exists());
        // Logged: each file with its size, and the run.
        let log = std::fs::read_to_string(data.join(LOG)).unwrap();
        for p in &exact { assert!(log.contains(&format!(" {}", p.display())), "{log}"); }
        assert!(log.contains("run (test): removed 5 archived transcript files"), "{log}");
        assert_eq!(std::fs::read_to_string(data.join(RUNS)).unwrap().lines().count(), 2);
        // The archive was asked at run time for each file: nothing young, outside the roots or in memory.
        let asked = std::fs::read_to_string(archive.join("asked")).unwrap();
        for p in [&young, &memory, &beside, &conversations] { assert!(!asked.contains(&p.display().to_string()), "{}", p.display()); }
    }

    /// The copy is checked at each run, not from an earlier list: a file that changed after one run's check, or whose
    /// archive copy went away, is kept by the next.
    #[test]
    fn each_run_checks_again() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let (user, data) = (root.join("home"), root.join("data"));
        let (verifier, archive) = fake_verifier(&root);
        let f = user.join(".claude/projects/p/s.jsonl");
        put(&f, b"x\n", 30);
        archived(&archive, &f, b"x\n");
        let never = || false;
        let opts = |check: bool| Options { user: &user, data: &data, verifier: &verifier, check, min_age: MIN_AGE, deadline: None, stop: &never, why: "test" };
        assert_eq!(run(&opts(true)).removed.len(), 1);
        std::fs::remove_dir_all(archive.join(root.strip_prefix("/").unwrap())).unwrap();
        let r = run(&opts(false));
        assert!(r.removed.is_empty() && r.unverified == 1 && f.exists(), "{r:?}");
        // A second run while one goes touches nothing.
        {
            let held = std::fs::File::open(data.join(LOCK)).unwrap();
            held.lock().unwrap();
            let r = run(&opts(false));
            assert!(r.stopped && r.checked == 0 && r.errors == ["another prune is running"], "{r:?}");
        }
        // A stop asked before each file stops the run.
        archived(&archive, &f, b"x\n");
        let stop = || true;
        let r = run(&Options { user: &user, data: &data, verifier: &verifier, check: false, min_age: MIN_AGE, deadline: None, stop: &stop, why: "test" });
        assert!(r.stopped && r.removed.is_empty() && f.exists());
    }

    #[test]
    fn drains_noisy_archive_and_caps_failure_text() {
        let dir = tempfile::tempdir().unwrap();
        let (verifier, _) = fake_verifier(dir.path());
        let file = dir.path().join("input");
        put(&file, b"x", 30);
        let (sha, stamp) = digest(&file).unwrap();
        for end in ["printf x", "exit 2"] {
            std::fs::write(&verifier.program, format!(
                "#!/bin/sh\n/usr/bin/head -c 1048576 /dev/zero >&2 || exit 3\n{end}\n"
            )).unwrap();
            let result = verifier.verify_until(&file, &sha, stamp.len, Some(Instant::now() + Duration::from_secs(3)));
            if end == "printf x" {
                assert_eq!(result, Verdict::Exact);
            } else {
                assert_eq!(result, Verdict::Unverified("\0".repeat(4096)));
            }
        }
    }

    #[test]
    fn deadline_releases_lock_even_with_inherited_streams_or_closed_streams() {
        for body in ["exec /bin/sleep 8", "/bin/sleep 8 &\nexit 0", "exec 1>&- 2>&-\nexec /bin/sleep 8"] {
            let dir = tempfile::tempdir().unwrap();
            let (verifier, _) = fake_verifier(dir.path());
            let file = dir.path().join(".claude/projects/p/s.jsonl");
            put(&file, b"x", 30);
            std::fs::write(&verifier.program, format!("#!/bin/sh\nprintf x\necho started > \"$3.started\"\n{body}\n")).unwrap();
            let start = Instant::now();
            let r = run(&Options {
                user: dir.path(), data: dir.path(), verifier: &verifier, check: false, min_age: MIN_AGE,
                deadline: Some(start + Duration::from_millis(500)), stop: &|| false, why: "test",
            });
            assert!(start.elapsed() < Duration::from_secs(4), "{body}");
            assert!(file.with_extension("jsonl.started").exists());
            assert!(r.stopped && r.checked == 1 && file.exists(), "{r:?}");
            std::fs::File::open(dir.path().join(LOCK)).unwrap().try_lock().unwrap();
        }
    }

    #[test]
    fn stop_preserves_empty_siblings_and_interrupts_cleanup_before_rmdir() {
        let dir = tempfile::tempdir().unwrap();
        let (verifier, _) = fake_verifier(dir.path());
        let empty = dir.path().join(".claude/projects/empty");
        std::fs::create_dir_all(&empty).unwrap();
        let file = dir.path().join(".claude/projects/p/s.jsonl");
        put(&file, b"x", 30);
        let opts = Options {
            user: dir.path(), data: dir.path(), verifier: &verifier, check: false, min_age: MIN_AGE,
            deadline: None, stop: &|| true, why: "test",
        };
        let r = run(&opts);
        assert!(r.stopped && r.checked == 0 && r.folders_removed == 0 && empty.exists() && file.exists());
        let r = run(&Options { deadline: Some(Instant::now()), stop: &|| false, ..opts });
        assert!(r.stopped && r.folders_removed == 0 && empty.exists());

        let root = Root { path: empty.clone(), kind: Kind::Antigravity };
        let nested = empty.join("nested");
        std::fs::create_dir(&nested).unwrap();
        let calls = std::cell::Cell::new(0);
        let stop = || { calls.set(calls.get() + 1); calls.get() == 4 };
        let mut removed = 0;
        assert!(!remove_empty(&empty, &root, &stop, &mut removed));
        assert!(nested.exists() && removed == 0);
    }

    /// One click approves it: without a live grant the CLI removes nothing; with one it runs once (and a "daily"
    /// option's grant turns the daily run on); a check needs no click and removes nothing.
    #[test]
    fn a_run_needs_the_users_click_and_uses_it_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let (user, data, vault) = (root.join("home"), root.join("data"), root.join("home/Vault"));
        let (verifier, archive) = fake_verifier(&root);
        let f = user.join(".claude/projects/p/s.jsonl");
        put(&f, b"x\n", 30);
        archived(&archive, &f, b"x\n");
        let cli = |a: &[&str]| crate::prune_command(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>(), &data, &user, &verifier);
        let (code, text) = cli(&["prune-transcripts"]);
        assert_eq!(code, 2, "{text}");
        assert!(f.exists() && !schedule_on(&data));
        let (code, text) = cli(&["prune-transcripts", "--check"]);
        assert!(code == 0 && text.starts_with("would remove 1 ") && f.exists(), "{text}");
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
        let extra = crate::grants::Extra { prune: true, prune_daily: true, ..Default::default() };
        crate::grants::write_grant(&data, &user, &vault, "ask-p", "q1", "Prune daily", &extra, now).unwrap();
        let (code, text) = cli(&["prune-transcripts"]);
        assert!(code == 0 && text.starts_with("removed 1 ") && text.contains("daily prune is on"), "{text}");
        assert!(!f.exists() && schedule_on(&data));
        put(&f, b"x\n", 30);
        let (code, _) = cli(&["prune-transcripts", "again"]);
        assert_eq!(code, 2);
        // Used: a second run needs a second click (outside the same command's repeat window it is refused).
        let ledger = crate::grants::Ledger::load(&data, "another", now + 1);
        assert!(!ledger.covers(&crate::grants::Scope::PruneTranscripts));
        assert_eq!(cli(&["prune-transcripts", "schedule", "off"]).0, 0);
        assert!(!schedule_on(&data));
    }

    /// The daily run is off until Toby turns it on; then it runs once a day, early in the morning, on mains power.
    #[test]
    fn the_schedule_is_off_by_default() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        assert!(!schedule_on(data), "off by default");
        let day = EVERY.as_millis() as u64;
        assert!(!due(schedule_on(data), true, 6, 10 * day, None), "off: never due");
        set_schedule(data, true, "card ask-1").unwrap();
        assert!(schedule_on(data));
        assert!(due(true, true, 6, 10 * day, None));
        assert!(!due(true, false, 6, 10 * day, None), "on battery");
        assert!(!due(true, true, 14, 10 * day, None), "outside the morning window");
        assert!(!due(true, true, 6, 10 * day, Some(10 * day - 1000)), "ran already");
        assert!(due(true, true, 6, 10 * day, Some(9 * day)));
        set_schedule(data, false, "test").unwrap();
        assert!(!schedule_on(data));
        std::fs::write(data.join(SCHEDULE), "not json").unwrap();
        assert!(!schedule_on(data), "unreadable is off");
    }
}
