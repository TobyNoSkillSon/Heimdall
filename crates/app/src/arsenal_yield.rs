//! Heimdall yields its memory to Arsenal (bug note 2026-11-09T12-43-19; contract: docs/personal/arsenal-yield.md).
//!
//! Toby, 9 Nov 12:42: when Arsenal must load a massive model, Heimdall unloads Drama and gives that RAM to Arsenal;
//! the listener (voice activity), smart-turn, Parakeet and the decider are never unloaded; the embedding model and
//! search index may be unloaded and catch up later.
//!
//! Arsenal asks with a need file whose `"yield": true` (`speak::memory_line::Needs::asking`). Jarvis gives way through
//! the memory line itself (`Sample::yield_for`); this watcher, once a second, tells the embeddings indexer to unload
//! and wait (`speak::compute_flag::yield_asked`) and writes `<data>/compute/yield.json`, which Arsenal reads to know
//! when the memory it asked for is out. Nothing else is touched: the listening models stay loaded.
use heimdall_archive::embedding;
use speak::compute_flag::{self, YieldFile};
use speak::memory_line::{Needs, NEEDS_DIR};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

pub const EVERY: Duration = Duration::from_secs(1);

/// What one look found: who asks, and whether Jarvis and the embeddings worker are out of memory.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Look {
    pub asked_by: Vec<String>,
    pub jarvis_out: bool,
    pub embeddings_out: bool,
}

/// The file to write after `look`, when it differs from the last one written (`last`): nothing at rest, when nobody
/// asks and nobody asked.
pub fn next(look: &Look, last: Option<&YieldFile>, now: SystemTime) -> Option<YieldFile> {
    let file = compute_flag::yield_file(look.asked_by.clone(), look.jarvis_out, look.embeddings_out, now);
    let same = last.is_some_and(|l| l.state == file.state && l.asked_by == file.asked_by && l.released == file.released);
    let idle = last.is_none() && file.state == "none";
    (!same && !idle).then_some(file)
}

/// Arsenal 1.0.4 and earlier look for Heimdall only in `~/Library/Application Support/Heimdall`, while Heimdall T3 keeps
/// its data in `Heimdall T3` (bug notes 2026-11-26T03-25-30, 2026-11-26T03-25-53: Arsenal never saw a red). Until every
/// installed Arsenal reads `Heimdall T3` itself, Heimdall T3 links that old folder's `compute` and `memory-needs` to its
/// own, so the installed Arsenal pauses for its speech and asks it for room. Only when the old folder is absent or
/// holds nothing but these links: a real Heimdall's data is never touched. Undo: delete `<legacy>`.
pub fn link_legacy(data: &Path, legacy: &Path) -> std::io::Result<bool> {
    let shared = [compute_flag::DIR, NEEDS_DIR];
    if data == legacy {
        return Ok(false);
    }
    if legacy.exists() {
        // Ours already, or someone else's folder: leave it.
        let ours = std::fs::read_dir(legacy)?.all(|e| e.is_ok_and(|e| {
            shared.contains(&e.file_name().to_string_lossy().as_ref()) && e.file_type().is_ok_and(|t| t.is_symlink())
        }));
        if !ours {
            return Ok(false);
        }
    }
    std::fs::create_dir_all(legacy)?;
    let mut made = false;
    for name in shared {
        let target = data.join(name);
        std::fs::create_dir_all(&target)?;
        let link = legacy.join(name);
        if std::fs::read_link(&link).is_ok_and(|t| t == target) {
            continue;
        }
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&target, &link)?;
        made = true;
    }
    Ok(made)
}

pub fn start(data: &Path, drama3: Arc<speak::drama3::Service>, embeddings: Arc<embedding::Service>) {
    if crate::edition::T3_IDENTITY {
        if let Some(home) = std::env::var_os("HOME") {
            let support = Path::new(&home).join("Library/Application Support");
            // The app's own data folder only (a lab --data-dir elsewhere never links).
            if data.parent() == Some(support.as_path()) {
                match link_legacy(data, &support.join("Heimdall")) {
                    Ok(true) => eprintln!("arsenal-yield: linked Application Support/Heimdall/compute and memory-needs to this data folder for Arsenal 1.0.4"),
                    Ok(false) => {}
                    Err(e) => eprintln!("arsenal-yield: cannot link the old Heimdall folder for Arsenal: {e}"),
                }
            }
        }
    }
    let needs = Needs::new(data.join(NEEDS_DIR));
    let path: PathBuf = data.join(compute_flag::DIR).join(compute_flag::YIELD_FILE);
    let _ = std::thread::Builder::new().name("heimdall-arsenal-yield".into()).spawn(move || {
        let mut last: Option<YieldFile> = None;
        let gpu_path = crate::gpu_lock::path();
        let mut gpu_holder = None;
        loop {
            let now = SystemTime::now();
            // The night pass's GPU lock (bug note 2026-12-13T04-05-43): background work reads `gpu_lock::held`.
            if let Some(line) = crate::gpu_lock::refresh(gpu_path.as_deref(), now, &mut gpu_holder) { eprintln!("{line}"); }
            let asked_by = needs.asking(now);
            compute_flag::set_yield_asked(!asked_by.is_empty());
            // The memory-search reranker (rerank.rs) is a short-lived helper: it gives its room back at once.
            if !asked_by.is_empty() { heimdall_archive::rerank::unload_all(); }
            let look = Look {
                asked_by,
                jarvis_out: !drama3.resident(),
                // Busy (indexing or answering a query) is not out.
                embeddings_out: embeddings.0.try_lock().is_ok_and(|e| !e.running()),
            };
            if let Some(file) = next(&look, last.as_ref(), now) {
                eprintln!("arsenal-yield: {} (asked by {}; out: {}; kept: {})", file.state,
                    if file.asked_by.is_empty() { "nobody".into() } else { file.asked_by.join(", ") },
                    if file.released.is_empty() { "nothing".into() } else { file.released.join(", ") }, file.keeps.join(", "));
                if compute_flag::write_atomic(&path, &file).is_ok() {
                    last = Some(file);
                }
            }
            std::thread::sleep(EVERY);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bug notes 2026-11-26T03-25-30, 2026-11-26T03-25-53: an Arsenal that reads only the old folder finds Heimdall
    /// T3's flag and need files through the links; a real Heimdall folder is left alone.
    #[test]
    fn the_old_heimdall_folder_leads_arsenal_to_heimdall_t3_and_never_overwrites_a_real_one() {
        let support = tempfile::tempdir().unwrap();
        let (data, legacy) = (support.path().join("Heimdall T3"), support.path().join("Heimdall"));
        std::fs::create_dir_all(data.join(compute_flag::DIR)).unwrap();
        std::fs::write(data.join(compute_flag::DIR).join(compute_flag::FLAG_FILE), b"{\"state\":\"red\"}").unwrap();
        assert!(link_legacy(&data, &legacy).unwrap());
        assert_eq!(std::fs::read(legacy.join("compute/flag.json")).unwrap(), b"{\"state\":\"red\"}");
        // Arsenal writes its ask in the old folder: Heimdall T3 reads it in its own.
        std::fs::write(legacy.join("memory-needs/arsenal-x.json"), b"{}").unwrap();
        assert!(data.join("memory-needs/arsenal-x.json").exists());
        assert!(!link_legacy(&data, &legacy).unwrap(), "already linked: nothing to do");
        // A real Heimdall folder (its own files) is never touched.
        let other = tempfile::tempdir().unwrap();
        let real = other.path().join("Heimdall");
        std::fs::create_dir_all(real.join("compute")).unwrap();
        std::fs::write(real.join("settings.json"), b"{}").unwrap();
        assert!(!link_legacy(&data, &real).unwrap());
        assert!(!std::fs::symlink_metadata(real.join("compute")).unwrap().file_type().is_symlink());
    }

    #[test]
    fn the_status_is_written_on_each_change_and_never_at_rest() {
        let now = SystemTime::now();
        let rest = Look::default();
        assert_eq!(next(&rest, None, now), None, "nobody asked: nothing is written");
        let asked = Look { asked_by: vec!["Arsenal FLUX.2 Dev (arsenal-flux.json)".into()], jarvis_out: false, embeddings_out: true };
        let first = next(&asked, None, now).expect("an ask is written");
        assert_eq!(first.state, "yielding");
        assert_eq!(next(&asked, Some(&first), now), None, "unchanged: not rewritten");
        let out = Look { jarvis_out: true, ..asked.clone() };
        let done = next(&out, Some(&first), now).expect("Jarvis out is written");
        assert_eq!(done.state, "yielded");
        assert_eq!(done.released, compute_flag::YIELDS.to_vec());
        let released = next(&Look { asked_by: vec![], ..out }, Some(&done), now).expect("the release is written");
        assert_eq!(released.state, "none");
    }
}
