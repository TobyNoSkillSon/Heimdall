//! The night pass's shared GPU lock: before a heavy GPU, ML or
//! benchmark job, a worker writes its lane into the configured GPU lock file and removes the file when the job
//! ends. Heimdall never takes it; while someone else holds it, Heimdall's own background heavy work waits and resumes
//! after the release: the embedding indexer unloads its model and pauses, archive compaction and its index catch-up
//! stop at their next step, and the voice bank synthesizes nothing. Compaction near the disk floor still runs (capture
//! stops otherwise), and listening, speech, the live archive and searches the agent asks for are untouched.
//!
//! Bug note 2026-12-13T04-05-43: at 03:45-04:15 on 13 Dec the archive's night catch-up held 85-90% of a core and
//! spoiled Neon's GPU embedding bench, which held this lock.
//!
//! The arsenal-yield watcher (`arsenal_yield::start`) looks once a second (`refresh`); everyone else reads `held`.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

/// A lock file untouched this long is a crashed job's leftover, not a job: nothing waits on it. A night's heaviest job
/// (training) runs well under this.
pub const STALE: Duration = Duration::from_secs(12 * 3600);

static HELD: AtomicBool = AtomicBool::new(false);

/// Whether another job held the lock at the watcher's last look (false until the watcher runs, and in tests).
pub fn held() -> bool {
    HELD.load(Ordering::Acquire)
}

/// The lock's place, when configured via `HEIMDALL_GPU_LOCK`. The public edition has none by default.
pub fn path() -> Option<PathBuf> {
    #[cfg(not(feature = "public"))]
    {
        std::env::var_os("HEIMDALL_GPU_LOCK").map(PathBuf::from)
    }
    #[cfg(feature = "public")]
    {
        None
    }
}

/// Who holds the lock at `path` at `now`: the lane its file names (or "a job" when empty), or `None` when the file is
/// absent, unreadable as metadata, or stale.
pub fn holder(path: &Path, now: SystemTime) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let age = meta.modified().ok().and_then(|m| now.duration_since(m).ok()).unwrap_or_default();
    if age >= STALE {
        return None;
    }
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let lane: String = text.lines().next().unwrap_or("").trim().chars().take(80).collect();
    Some(if lane.is_empty() { "a job".into() } else { lane })
}

/// One look (the watcher's, once a second): updates `held` and returns the line to log when the state changed.
pub fn refresh(path: Option<&Path>, now: SystemTime, last: &mut Option<String>) -> Option<String> {
    let line = step(path, now, last);
    HELD.store(last.is_some(), Ordering::Release);
    line
}
/// `refresh` without touching `held`: `last` becomes the holder now, and the line says what changed.
fn step(path: Option<&Path>, now: SystemTime, last: &mut Option<String>) -> Option<String> {
    let now_held = path.and_then(|p| holder(p, now));
    if *last == now_held {
        return None;
    }
    let line = match &now_held {
        Some(lane) => format!("gpu-lock: held by {lane}; search indexing, archive maintenance and voice bank fill wait"),
        None => "gpu-lock: released; background work resumes".into(),
    };
    *last = now_held;
    Some(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bug note 2026-12-13T04-05-43, with a fake lock file: absent, held (named or not), stale.
    #[test]
    fn a_fake_lock_file_is_held_until_removed_or_stale() {
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("gpu-lock");
        let now = SystemTime::now();
        assert_eq!(holder(&lock, now), None);
        std::fs::write(&lock, "neon-embeddings\n").unwrap();
        assert_eq!(holder(&lock, now).as_deref(), Some("neon-embeddings"));
        std::fs::write(&lock, "").unwrap();
        assert_eq!(holder(&lock, now).as_deref(), Some("a job"));
        // A leftover from a crashed job: untouched for `STALE`.
        assert_eq!(holder(&lock, SystemTime::now() + STALE), None);
        std::fs::remove_file(&lock).unwrap();
        assert_eq!(holder(&lock, now), None);
    }

    /// The watcher logs only changes: taken, then released.
    #[test]
    fn the_watcher_logs_the_lock_taken_and_released_once_each() {
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("gpu-lock");
        let mut last = None;
        let now = SystemTime::now();
        assert_eq!(step(Some(&lock), now, &mut last), None, "free at rest: nothing logged");
        std::fs::write(&lock, "neon-embeddings").unwrap();
        assert!(step(Some(&lock), now, &mut last).unwrap().contains("held by neon-embeddings"));
        assert_eq!(step(Some(&lock), now, &mut last), None);
        std::fs::remove_file(&lock).unwrap();
        assert!(step(Some(&lock), now, &mut last).unwrap().contains("released"));
        assert_eq!(step(None, now, &mut last), None);
    }
}
