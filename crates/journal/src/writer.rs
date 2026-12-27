//! The one writer of the journal (it holds `<journal>/.lock`, so a salvage run refuses a live journal). Appends whole
//! lines with a single `write`, so an app crash leaves at worst one torn last line; flushes to the device
//! (`F_FULLFSYNC`, as the archive does) at most once per [`SyncPolicy::Interval`], from a flusher thread and outside the
//! writer's lock, so an append never waits on the disk flush. That is the archive's bound for capture (commits about
//! once a second; `crates/archive/src/records.rs`): an app crash loses nothing, a power loss at most the last second.
//!
//! A torn last line (power loss mid-write) is closed with a `\n` before the next append, so it stays in the file as one
//! unreadable line the reader counts and skips, and never swallows the next record. Nothing is ever truncated.

use crate::{reader, JournalRead, JournalWrite, Query, Record};
use anyhow::{Context, Result};
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncPolicy {
    /// Flush dirty files to the device at most this often (the flusher thread, and an append past the interval).
    Interval(Duration),
    /// Flush after every append (tools and tests that must see each line on disk).
    EveryAppend,
}

impl Default for SyncPolicy {
    fn default() -> Self {
        SyncPolicy::Interval(Duration::from_secs(1))
    }
}

/// Files kept open at once. Appends go to the day of the record's own time, which is almost always today; a T3 pass
/// after a long gap may write a few older days.
const OPEN_FILES: usize = 4;

struct DayFile {
    file: File,
    dirty: bool,
    used: Instant,
}

#[derive(Default)]
struct State {
    files: HashMap<PathBuf, DayFile>,
    /// The keys of every day file this writer appended to (loaded on its first append there): skips duplicates.
    keys: HashMap<PathBuf, HashSet<String>>,
    last_sync: Option<Instant>,
    // ---- t3native ---- the forgotten ranges (`forgotten.jsonl`) and the T3 items dropped for them (round 3 review).
    forgets: Forgets,
    dropped: HashSet<String>,
}

pub struct JournalWriter {
    root: PathBuf,
    policy: SyncPolicy,
    state: Mutex<State>,
    /// Held through a whole `sync` (integration review 21 Nov, F16): a caller's flush waits for one already running, so
    /// "synced" always means on the device, never "another flush took the dirty flag and is still writing".
    flushing: Mutex<()>,
    /// Held for the writer's life: `flock` on `<journal>/.lock`.
    _lock: File,
    /// Records appended, and forgets run, by this writer (`JournalRead::changes`).
    changes: std::sync::atomic::AtomicU64,
}

/// The journal's single-writer lock, taken without waiting; an error when another writer (the app, a salvage) holds it.
pub fn lock_journal(root: &Path) -> Result<File> {
    private_dir(root)?;
    let f = OpenOptions::new().create(true).truncate(false).write(true).open(root.join(".lock"))?;
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == -1 {
            anyhow::bail!("the journal at {} is in use by another writer (Heimdall running, or a salvage)", root.display());
        }
    }
    Ok(f)
}

impl JournalWriter {
    /// The journal under `<data>/journal`. With an interval policy a flusher thread runs until the writer is dropped.
    pub fn open(data_dir: &Path, policy: SyncPolicy) -> Result<Arc<JournalWriter>> {
        let root = data_dir.join("journal");
        // A writer just dropped may still be closing on its flusher thread: wait a moment for its lock.
        let started = Instant::now();
        let lock = loop {
            match lock_journal(&root) {
                Ok(l) => break l,
                Err(e) if started.elapsed() >= Duration::from_secs(2) => return Err(e),
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        };
        let forgets = Forgets::load(&root.join("forgotten.jsonl"))?;
        let w = Arc::new(JournalWriter { root, policy, state: Mutex::new(State { forgets, ..State::default() }), flushing: Mutex::new(()), _lock: lock, changes: Default::default() });
        if let SyncPolicy::Interval(every) = policy {
            let weak: Weak<JournalWriter> = Arc::downgrade(&w);
            std::thread::Builder::new().name("journal-flush".into()).spawn(move || loop {
                std::thread::sleep(every);
                let Some(w) = weak.upgrade() else { break };
                let _ = w.sync();
            })?;
        }
        Ok(w)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Flush every dirty file to the device now. The flush itself runs outside the writer's lock (on duplicated
    /// handles), so appends go on meanwhile; a file whose flush fails stays dirty for the next one.
    pub fn sync(&self) -> Result<()> {
        let _flush = self.flushing.lock().unwrap_or_else(|e| e.into_inner());
        let dirty: Vec<(PathBuf, File)> = {
            let mut s = self.state.lock().unwrap();
            let mut out = Vec::new();
            for (p, f) in s.files.iter_mut().filter(|(_, f)| f.dirty) {
                out.push((p.clone(), f.file.try_clone()?));
                f.dirty = false;
            }
            s.last_sync = Some(Instant::now());
            out
        };
        let mut first_err = None;
        for (p, f) in dirty {
            if let Err(e) = full_sync(&f) {
                if let Some(d) = self.state.lock().unwrap().files.get_mut(&p) {
                    d.dirty = true;
                }
                first_err.get_or_insert(e);
            }
        }
        first_err.map_or(Ok(()), Err)
    }

    fn append_line(&self, record: &Record) -> Result<bool> {
        let path = reader::day_path(&self.root, record.t);
        let mut line = serde_json::to_vec(record)?;
        line.push(b'\n');
        let mut s = self.state.lock().unwrap();
        if !s.keys.contains_key(&path) {
            let keys = reader::keys_in(&path)?;
            s.keys.insert(path.clone(), keys);
        }
        if s.keys[&path].contains(&record.key) || forgotten_in(&mut s, record) {
            return Ok(false);
        }
        if !s.files.contains_key(&path) {
            if s.files.len() >= OPEN_FILES {
                // Close the least recently used file, flushed first.
                let oldest = s.files.iter().min_by_key(|(_, f)| f.used).map(|(p, _)| p.clone()).unwrap();
                let f = s.files.remove(&oldest).unwrap();
                if f.dirty {
                    full_sync(&f.file)?;
                }
            }
            let file = open_day(&path)?;
            s.files.insert(path.clone(), DayFile { file, dirty: false, used: Instant::now() });
        }
        let f = s.files.get_mut(&path).unwrap();
        if let Err(e) = write_line(&mut f.file, &line) {
            // A short write (a full disk) may have left part of the line: the handle is dropped, so the next append
            // reopens the file and closes that torn line first instead of running into it.
            if let Some(f) = s.files.remove(&path) {
                let _ = full_sync(&f.file);
            }
            return Err(anyhow::Error::from(e).context(format!("journal append to {}", path.display())));
        }
        f.dirty = true;
        f.used = Instant::now();
        s.keys.get_mut(&path).unwrap().insert(record.key.clone());
        self.changes.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        if self.policy == SyncPolicy::EveryAppend {
            sync_dirty(&mut s)?;
        }
        Ok(true)
    }
}

impl Drop for JournalWriter {
    fn drop(&mut self) {
        if let Ok(mut s) = self.state.lock() {
            let _ = sync_dirty(&mut s);
        }
    }
}

// ---- t3native ---- forget a range (parity gap 8, 21 Nov): the archive's forget_range erases the journal's records too,
// of the kinds it forgets (Toby's history, 21 Nov: the archive forgets `screen` only, so the journal forgets only its
// screen-derived records, `crate::screen`; his heard words, messages and replies stay).
//
// Round 3 review (21 Nov): a forgotten range stays forgotten. Every forget is kept in `<journal>/forgotten.jsonl`
// (written and flushed before the first day file changes): the writer drops a screen-derived record whose footage lies
// in a forgotten range when it arrives later (a T3 capture catching up, after a restart, a salvage), and a forget that
// stopped half way (a crash, a failed step) is found there and run again (`pending`), with the image ids it had
// gathered, so their bytes are still collected.
/// What a forget removed (or, in a dry run, would remove).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Forgot {
    pub records: usize,
    /// Image files of the journal's own `images/` folder no remaining record names.
    pub images: usize,
    /// Ids of images in the archive's store that only forgotten records named (no remaining journal record names
    /// them): the caller removes them from the archive (`heimdall_archive::forget::forget_images`), then calls
    /// [`JournalWriter::forget_done`].
    pub archive_images: Vec<String>,
}

/// One line of `forgotten.jsonl`.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct ForgetLine {
    #[serde(default)]
    continuous: bool,
    from: u64,
    to: u64,
    /// `pending` (the range is forgotten; its records may still be on disk), `collect` (records gone; these images
    /// still to collect), `done`.
    state: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    images: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    archive: Vec<String>,
}

/// The forgotten ranges and what is left to do for each, as `forgotten.jsonl` says (its last line per range wins; the
/// image lists of every line of a range are kept together).
#[derive(Clone, Debug, Default)]
struct Forgets {
    ranges: Vec<ForgetLine>,
}

impl Forgets {
    fn load(path: &Path) -> Result<Forgets> {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Forgets::default()),
            Err(e) => return Err(anyhow::Error::from(e).context(format!("journal forgets: {}", path.display()))),
        };
        let mut f = Forgets::default();
        for line in bytes.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
            if let Ok(l) = serde_json::from_slice::<ForgetLine>(line) { f.note(l); }
        }
        Ok(f)
    }
    fn note(&mut self, l: ForgetLine) {
        match self.ranges.iter_mut().find(|r| r.from == l.from && r.to == l.to) {
            Some(r) => {
                r.continuous |= l.continuous;
                r.state = l.state;
                for id in l.images { if !r.images.contains(&id) { r.images.push(id); } }
                for id in l.archive { if !r.archive.contains(&id) { r.archive.push(id); } }
            }
            None => self.ranges.push(l),
        }
    }
    fn covers(&self, t: u64) -> bool {
        self.ranges.iter().any(|r| t >= r.from && t < r.to)
    }
    fn overlaps(&self, spans: &[(u64, u64)]) -> bool {
        self.ranges.iter().any(|r| spans.iter().any(|(a, b)| *a < r.to && *b >= r.from))
    }
}

impl JournalWriter {
    fn forgets_path(&self) -> PathBuf {
        self.root.join("forgotten.jsonl")
    }

    /// Appends one line to `forgotten.jsonl`, flushed to the device, and notes it in memory.
    fn note_forget(&self, s: &mut State, line: ForgetLine) -> Result<()> {
        let path = self.forgets_path();
        let mut o = OpenOptions::new();
        o.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut file = o.open(&path).with_context(|| format!("journal forgets: {}", path.display()))?;
        let mut bytes = serde_json::to_vec(&line)?;
        bytes.push(b'\n');
        file.write_all(&bytes).with_context(|| format!("journal forgets: {}", path.display()))?;
        full_sync(&file)?;
        s.forgets.note(line);
        Ok(())
    }

    /// The ranges every forget so far named, `(from_ms, to_ms)`, done or not.
    pub fn forgotten_ranges(&self) -> Vec<(u64, u64)> {
        self.state.lock().unwrap().forgets.ranges.iter().map(|r| (r.from, r.to)).collect()
    }

    /// The forgets not finished (a crash, a failed step): run each again with [`JournalWriter::forget`].
    pub fn forgets_pending(&self) -> Vec<(u64, u64)> {
        self.state.lock().unwrap().forgets.ranges.iter().filter(|r| r.state != "done").map(|r| (r.from, r.to)).collect()
    }

    /// The caller removed the forget's archive images: the range is done.
    pub fn forget_done(&self, from_ms: u64, to_ms: u64) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        self.note_forget(&mut s, ForgetLine { from: from_ms, to: to_ms, state: "done".into(), ..Default::default() })
    }

    /// Whether `record` falls in a forgotten range and must not be written (a screen-derived record whose footage lies
    /// in one, or another record of an item already dropped). The capture asks before it stores a record's images.
    pub fn forgotten(&self, record: &Record) -> bool {
        let mut s = self.state.lock().unwrap();
        forgotten_in(&mut s, record)
    }

    /// Removes the screen-derived records ([`crate::screen`]) whose footage lies in `[from_ms, to_ms)` from their day
    /// files, under the writer's lock, with every other record of the same T3 item wherever it lies (a call goes with
    /// its result, also across the range's edges and midnight) and the `more` reads of their cut remainders. A record
    /// that names its footage time is matched by it, any other by its own time (`crate::screen::footage`). Day files
    /// from the day before the range to the newest are read (a zone change can file a record a day off; footage of the
    /// range can be read any time after it). A day's open handle is flushed and closed first, the file is rewritten
    /// whole to a private temporary file, flushed and renamed over the old one, so a crash leaves either the old file
    /// or the new one. Lines that do not parse are kept as they are. Images the removed records named are deleted
    /// from the journal's own `images/` folder once no remaining record names them; those in the archive's store come
    /// back in `archive_images` for the caller. A day file that cannot be read stops the forget (nothing is reported
    /// forgotten that was not, and no image another record may name is deleted). `dry_run` counts without writing.
    pub fn forget(&self, from_ms: u64, to_ms: u64, dry_run: bool) -> Result<Forgot> {
        self.forget_inputs(from_ms,to_ms,dry_run,false)
    }
    pub fn inputs_forgotten(&self,a:u64,b:u64) -> bool {
        self.state.lock().unwrap().forgets.ranges.iter().any(|r| r.continuous && r.from==a && r.to==b && r.state=="done")
    }
    pub fn forget_inputs(&self,from_ms:u64,to_ms:u64,dry_run:bool,continuous:bool) -> Result<Forgot> {
        let mut out = Forgot::default();
        if to_ms <= from_ms { return Ok(out); }
        if !dry_run { self.changes.fetch_add(1, std::sync::atomic::Ordering::AcqRel); }
        let folder = self.root.join("images");
        let (mut local, mut archive): (HashSet<String>, HashSet<String>) = Default::default();
        let mut rewritten: HashMap<PathBuf, Vec<u8>> = HashMap::new();
        {
            let mut s = self.state.lock().unwrap();
            if !dry_run {
                self.note_forget(&mut s, ForgetLine { from: from_ms, to: to_ms, continuous, state: "pending".into(), ..Default::default() })?;
            }
            let first = reader::local_date(from_ms).pred_opt().unwrap_or(chrono::NaiveDate::MIN);
            let mut days: Vec<(PathBuf, Vec<u8>)> = vec![];
            for path in day_files(&self.root).into_iter().filter(|p| date_of(p).is_some_and(|d| d >= first)) {
                match std::fs::read(&path) {
                    Ok(b) => days.push((path, b)),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(anyhow::Error::from(e).context(format!("journal forget: {} could not be read; nothing was forgotten from the journal", path.display()))),
                }
            }
            let parsed: Vec<Vec<(&[u8], Option<serde_json::Value>)>> = days
                .iter()
                .map(|(_, bytes)| bytes.split_inclusive(|b| *b == b'\n').map(|l| (l, serde_json::from_slice(l.strip_suffix(b"\n").unwrap_or(l)).ok())).collect())
                .collect();
            let gone = forgotten_items(parsed.iter().flatten().filter_map(|(_, v)| v.as_ref()), from_ms, to_ms);
            for ((path, bytes), lines) in days.iter().zip(&parsed) {
                let mut kept: Vec<u8> = Vec::with_capacity(bytes.len());
                let mut removed = 0;
                for (line, v) in lines {
                    if let Some(v) = v.as_ref().filter(|v| v["key"].as_str().is_some_and(|k| gone.contains(item_of(k))) ||
                        (continuous && matches!(v["kind"].as_str(),Some("heard"|"verdict"|"spoken")) &&
                        v["t"].as_u64().is_some_and(|t| captured_in(v["kind"] == "verdict", &v["data"], t, from_ms, to_ms)))) {
                        removed += 1;
                        image_refs(v, &mut |id, in_journal| {
                            if in_journal || local_image(&folder, id) { local.insert(id.to_owned()); } else { archive.insert(id.to_owned()); }
                        });
                        continue;
                    }
                    kept.extend_from_slice(line);
                }
                out.records += removed;
                if removed == 0 { continue; }
                if !dry_run {
                    if let Some(f) = s.files.remove(path) {
                        if f.dirty { full_sync(&f.file)?; }
                    }
                    let tmp = path.with_extension("jsonl.forget.tmp");
                    let mut file = private_file(&tmp)?;
                    file.write_all(&kept).and_then(|_| file.flush()).with_context(|| format!("journal forget: {}", tmp.display()))?;
                    full_sync(&file)?;
                    std::fs::rename(&tmp, path).with_context(|| format!("journal forget: {}", path.display()))?;
                    // The folder too, so a power loss never brings the old file (and the forgotten records) back.
                    if let Some(dir) = path.parent() { File::open(dir)?.sync_all()?; }
                }
                rewritten.insert(path.clone(), kept);
            }
            if !dry_run {
                s.dropped.extend(gone.iter().map(|i| i.to_string()));
                // What an earlier, unfinished run of this forget had gathered (its records are gone from the files now).
                if let Some(r) = s.forgets.ranges.iter().find(|r| r.from == from_ms && r.to == to_ms) {
                    local.extend(r.images.iter().cloned());
                    archive.extend(r.archive.iter().cloned());
                }
                let (images, archive) = (sorted(&local), sorted(&archive));
                self.note_forget(&mut s, ForgetLine { from: from_ms, to: to_ms, continuous, state: "collect".into(), images, archive })?;
            }
        }
        if local.is_empty() && archive.is_empty() { return Ok(out); }
        // An image another record still names stays: every day file as it now is (as a dry run would leave the days it
        // would rewrite). Read outside the writer's lock (round 3 review, opus N2: appends go on meanwhile).
        for path in day_files(&self.root) {
            let bytes = match rewritten.get(&path).filter(|_| dry_run) {
                Some(k) => k.clone(),
                None => match std::fs::read(&path) {
                    Ok(b) => b,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(anyhow::Error::from(e).context(format!("journal forget: {} could not be read, so no image was deleted", path.display()))),
                },
            };
            let text = String::from_utf8_lossy(&bytes);
            local.retain(|id| !text.contains(id.as_str()));
            archive.retain(|id| !text.contains(id.as_str()));
            if local.is_empty() && archive.is_empty() { break; }
        }
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.split_once('.').is_some_and(|(id, _)| local.contains(id)) { continue; }
            out.images += 1;
            if !dry_run { std::fs::remove_file(entry.path()).with_context(|| format!("journal forget: {}", entry.path().display()))?; }
        }
        if !dry_run && out.images > 0 { File::open(&folder)?.sync_all()?; }
        out.archive_images = sorted(&archive);
        Ok(out)
    }
}

/// The T3 items (by [`item_of`]) a screen forget of `[from, to)` takes among `records`: those with a screen-derived
/// record whose footage lies in the range, then the `more` reads of their cut results (and of those, in turn).
fn forgotten_items<'a>(records: impl Iterator<Item = &'a serde_json::Value>, from: u64, to: u64) -> HashSet<String> {
    #[derive(Default)]
    struct Item {
        derived: bool,
        spans: Vec<(u64, u64)>,
        times: Vec<u64>,
        more: Option<String>,
        cursors: Vec<String>,
    }
    let mut items: HashMap<String, Item> = HashMap::new();
    for v in records {
        let Some(key) = v["key"].as_str() else { continue };
        let item = items.entry(item_of(key).to_owned()).or_default();
        if crate::screen::derived(v) {
            item.derived = true;
            item.spans.extend(crate::screen::footage(v));
        }
        if let Some(t) = v["t"].as_u64() { item.times.push(t); }
        if let Some(c) = crate::screen::more_cursor(v) { item.more = Some(c); }
        item.cursors.extend(crate::screen::cursors(v));
    }
    let mut gone: HashSet<String> = items
        .iter()
        .filter(|(_, i)| i.derived && if i.spans.is_empty() { i.times.iter().any(|t| *t >= from && *t < to) } else { i.spans.iter().any(|(a, b)| *a < to && *b >= from) })
        .map(|(k, _)| k.clone())
        .collect();
    loop {
        let cursors: HashSet<&String> = gone.iter().flat_map(|k| &items[k].cursors).collect();
        let more: Vec<String> = items.iter().filter(|(k, i)| !gone.contains(*k) && i.more.as_ref().is_some_and(|c| cursors.contains(c))).map(|(k, _)| k.clone()).collect();
        if more.is_empty() { break; }
        gone.extend(more);
    }
    gone
}

fn captured_in(verdict: bool, data: &serde_json::Value, t: u64, from: u64, to: u64) -> bool {
    if verdict {
        let span = &data["capture_ms"];
        if let Some((a,b)) = span[0].as_u64().zip(span[1].as_u64()).filter(|(a,b)| b > a) {
            return a < to && b > from;
        }
    }
    (from..to).contains(&t)
}

/// The write side's check against the forgotten ranges (see [`JournalWriter::forgotten`]).
fn forgotten_in(s: &mut State, record: &Record) -> bool {
    if matches!(record.kind,crate::Kind::Heard|crate::Kind::Verdict|crate::Kind::Spoken)
        && s.forgets.ranges.iter().any(|r| r.continuous && captured_in(record.kind == crate::Kind::Verdict, &record.data, record.t, r.from, r.to)) { return true }
    if s.forgets.ranges.is_empty() || !matches!(record.kind, crate::Kind::ToolCall | crate::Kind::ToolResult) { return false; }
    let item = item_of(&record.key);
    if s.dropped.contains(item) { return true; }
    let Ok(v) = serde_json::to_value(record) else { return false };
    if !crate::screen::derived(&v) { return false; }
    let spans = crate::screen::footage(&v);
    let hit = if spans.is_empty() { s.forgets.covers(record.t) } else { s.forgets.overlaps(&spans) };
    if hit { s.dropped.insert(item.to_owned()); }
    hit
}

fn sorted(ids: &HashSet<String>) -> Vec<String> {
    let mut v: Vec<String> = ids.iter().cloned().collect();
    v.sort();
    v
}

/// A record key's T3 item: `t3:<thread>:<item>` for `t3:<thread>:<item>:call` and `…:result`; any other key itself.
fn item_of(key: &str) -> &str {
    key.strip_suffix(":call").or_else(|| key.strip_suffix(":result")).unwrap_or(key)
}

/// Calls `each(id, in_journal)` for every image ref in `v` (`{"img": <sha256>, …}`, with `"in":"journal"` when the bytes
/// sit in the journal's own folder).
fn image_refs(v: &serde_json::Value, each: &mut dyn FnMut(&str, bool)) {
    match v {
        serde_json::Value::Object(o) => {
            if let Some(id) = o.get("img").and_then(|i| i.as_str()) {
                if id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()) { each(id, o.get("in").and_then(|i| i.as_str()) == Some("journal")); }
            }
            o.values().for_each(|x| image_refs(x, each));
        }
        serde_json::Value::Array(a) => a.iter().for_each(|x| image_refs(x, each)),
        _ => {}
    }
}

/// Whether the journal's own folder holds image `id` (a salvaged image's ref carries no `"in":"journal"`; round 3
/// review, sol B3 / neon B1.2).
fn local_image(folder: &Path, id: &str) -> bool {
    std::fs::read_dir(folder).into_iter().flatten().flatten().any(|e| e.file_name().to_string_lossy().split_once('.').is_some_and(|(n, _)| n == id))
}

/// Every day file of the journal (`YYYY/MM/DD.jsonl`), oldest first.
fn day_files(root: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    let dirs = |p: &Path| -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).collect();
        v.sort();
        v
    };
    for year in dirs(root).into_iter().filter(|p| p.is_dir() && p.file_name().is_some_and(|n| n.to_string_lossy().bytes().all(|b| b.is_ascii_digit()))) {
        for month in dirs(&year).into_iter().filter(|p| p.is_dir()) {
            out.extend(dirs(&month).into_iter().filter(|p| p.extension().is_some_and(|e| e == "jsonl")));
        }
    }
    out
}

/// The date a day file holds (`…/YYYY/MM/DD.jsonl`).
fn date_of(path: &Path) -> Option<chrono::NaiveDate> {
    let day: u32 = path.file_stem()?.to_str()?.parse().ok()?;
    let month: u32 = path.parent()?.file_name()?.to_str()?.parse().ok()?;
    let year: i32 = path.parent()?.parent()?.file_name()?.to_str()?.parse().ok()?;
    chrono::NaiveDate::from_ymd_opt(year, month, day)
}
// ---- end t3native ----

impl JournalWrite for JournalWriter {
    fn append(&self, record: Record) -> Result<bool> {
        self.append_line(&record)
    }
    fn forgotten(&self, record: &Record) -> bool {
        JournalWriter::forgotten(self, record)
    }
    fn sync(&self) -> Result<()> {
        JournalWriter::sync(self)
    }
}

#[cfg(test)]
thread_local! {
    /// Tests: the next line write stops after this many bytes and fails (a disk filling up mid-write).
    static SHORT_WRITE: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

fn write_line(file: &mut File, line: &[u8]) -> std::io::Result<()> {
    #[cfg(test)]
    if let Some(n) = SHORT_WRITE.with(|c| c.take()) {
        file.write_all(&line[..n.min(line.len())])?;
        return Err(std::io::Error::other("No space left on device (test)"));
    }
    file.write_all(line)
}

impl JournalRead for JournalWriter {
    fn query(&self, q: &Query) -> Result<Vec<Record>> {
        reader::Journal::at(self.root.clone()).query(q)
    }
    fn changes(&self) -> Option<u64> {
        Some(self.changes.load(std::sync::atomic::Ordering::Acquire))
    }
}

fn sync_dirty(s: &mut State) -> Result<()> {
    for f in s.files.values_mut().filter(|f| f.dirty) {
        full_sync(&f.file)?;
        f.dirty = false;
    }
    s.last_sync = Some(Instant::now());
    Ok(())
}

/// Opens a day file for append, closing a torn last line first.
fn open_day(path: &Path) -> Result<File> {
    private_dir(path.parent().context("journal day path")?)?;
    let mut o = OpenOptions::new();
    o.create(true).append(true).read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let mut file = o.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    let len = file.metadata()?.len();
    if len > 0 {
        let mut last = [0u8; 1];
        file.seek(SeekFrom::Start(len - 1))?;
        file.read_exact(&mut last)?;
        if last[0] != b'\n' {
            file.write_all(b"\n")?;
            full_sync(&file)?;
        }
    }
    Ok(file)
}

/// A new file only its owner can read (0600 from its creation), truncated if it exists.
pub fn private_file(path: &Path) -> Result<File> {
    let mut o = OpenOptions::new();
    o.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    Ok(o.open(path)?)
}

/// The folder (and its parents) created; the folder itself made private (0700).
pub fn private_dir(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path).with_context(|| format!("journal folder {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// OS metadata and the device's write cache (`F_FULLFSYNC` on macOS), as the archive's `full_sync`.
pub(crate) fn full_sync(file: &File) -> Result<()> {
    #[cfg(test)]
    {
        let ms = tests::SLOW_SYNC_MS.load(std::sync::atomic::Ordering::Acquire);
        if ms > 0 { std::thread::sleep(std::time::Duration::from_millis(ms)); }
    }
    file.sync_all()?;
    #[cfg(test)]
    tests::SYNCS_DONE.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_FULLFSYNC) } == -1 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{reader, JournalWrite, Kind, Record};
    use std::sync::atomic::{AtomicU64, Ordering};

    /// Tests: each device flush sleeps this long first; the flushes finished so far.
    pub(super) static SLOW_SYNC_MS: AtomicU64 = AtomicU64::new(0);
    pub(super) static SYNCS_DONE: AtomicU64 = AtomicU64::new(0);

    /// Integration review 21 Nov (F16): the background flusher cleared the dirty flags and released the lock before its
    /// flush finished, so the capture's own `sync` returned at once and its cursor was saved ahead of the device.
    #[test]
    fn a_sync_returns_only_after_a_flush_already_running_finished() {
        let dir = tempfile::tempdir().unwrap();
        let w = JournalWriter::open(dir.path(), SyncPolicy::Interval(std::time::Duration::from_secs(3600))).unwrap();
        assert!(w.append(Record::at("hd:a", 1_795_003_200_000, Kind::Spoken, "heimdall")).unwrap());
        SLOW_SYNC_MS.store(300, Ordering::Release);
        let before = SYNCS_DONE.load(Ordering::Acquire);
        let flusher = { let w = w.clone(); std::thread::spawn(move || w.sync().unwrap()) };
        std::thread::sleep(std::time::Duration::from_millis(60));
        w.sync().unwrap();
        assert!(SYNCS_DONE.load(Ordering::Acquire) > before, "the second sync returned while the first flush was still writing");
        SLOW_SYNC_MS.store(0, Ordering::Release);
        flusher.join().unwrap();
    }

    /// Bug (reviews neon S12, sol S7, 20 Nov): a short write left its torn bytes in a cached handle and the next
    /// record was appended onto them, so both lines were unreadable.
    #[test]
    fn a_short_write_never_swallows_the_next_record() {
        let dir = tempfile::tempdir().unwrap();
        let t = 1_795_003_200_000;
        let w = JournalWriter::open(dir.path(), SyncPolicy::EveryAppend).unwrap();
        assert!(w.append(Record::at("hd:a", t, Kind::Spoken, "heimdall")).unwrap());
        SHORT_WRITE.with(|c| c.set(Some(10)));
        assert!(w.append(Record::at("hd:torn", t + 1, Kind::Spoken, "heimdall")).is_err());
        assert!(w.append(Record::at("hd:b", t + 2, Kind::Spoken, "heimdall")).unwrap());
        let day = reader::read_day(&reader::day_path(w.root(), t), reader::local_date(t)).unwrap();
        assert_eq!(day.records.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(), ["hd:a", "hd:b"]);
        assert_eq!(day.unreadable, 1);
    }

    /// ---- t3native ---- helpers for the forget tests: a look item (call and result) at `t`, its result naming images.
    fn look(item: &str, t: u64, images: &[serde_json::Value]) -> [Record; 2] {
        let tool = |k: &str, dt: u64, kind: Kind| Record::at(&format!("t3:relay:{item}:{k}"), t + dt, kind, "agent").data(serde_json::json!({"tool": "mcp__heimdall_t3__look"}));
        [tool("call", 0, Kind::ToolCall), Record { refs: images.to_vec(), ..tool("result", 1, Kind::ToolResult) }]
    }
    fn keys_of(w: &JournalWriter, t: u64) -> Vec<String> {
        reader::read_day(&reader::day_path(w.root(), t), reader::local_date(t)).unwrap().records.into_iter().map(|r| r.key).collect()
    }
    fn img(id: &str, journal: bool) -> serde_json::Value {
        if journal { serde_json::json!({"img": id, "mime": "image/heic", "bytes": 3, "in": "journal"}) } else { serde_json::json!({"img": id, "mime": "image/png", "bytes": 3}) }
    }

    /// ---- t3native ---- parity gap 8 (21 Nov): a forget removes exactly the screen records in its range, from the
    /// open day file too; appends after it land in the rewritten file; a forgotten key is not written back; a dry run
    /// writes nothing; unreadable lines stay.
    #[test]
    fn a_forget_removes_the_records_in_its_range_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let t = 1_795_003_200_000;
        let w = JournalWriter::open(dir.path(), SyncPolicy::EveryAppend).unwrap();
        for r in [look("before", t, &[]), look("in1", t + 1_000, &[]), look("in2", t + 59_000, &[]), look("end", t + 60_000, &[])].into_iter().flatten() {
            assert!(w.append(r).unwrap());
        }
        let path = reader::day_path(w.root(), t);
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(b"not json\n").unwrap();
        drop(f);
        let before = std::fs::read(&path).unwrap();
        assert_eq!(w.forget(t + 1_000, t + 60_000, true).unwrap().records, 4, "dry run counts");
        assert_eq!(std::fs::read(&path).unwrap(), before, "dry run writes nothing");
        assert!(w.forgotten_ranges().is_empty(), "a dry run keeps no range");
        assert_eq!(w.forget(t + 1_000, t + 60_000, false).unwrap().records, 4);
        assert!(w.append(Record::at("hd:after", t + 70_000, Kind::Heard, "toby")).unwrap(), "appends go on into the new file");
        assert!(!w.append(look("in1", t + 1_000, &[])[0].clone()).unwrap(), "a forgotten key is not written back");
        let day = reader::read_day(&path, reader::local_date(t)).unwrap();
        assert_eq!(day.records.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(), ["t3:relay:before:call", "t3:relay:before:result", "t3:relay:end:call", "t3:relay:end:result", "hd:after"]);
        assert_eq!(day.unreadable, 1, "an unreadable line is kept");
        assert_eq!(w.forget(t + 1_000, t + 60_000, false).unwrap().records, 0, "nothing left to forget");
        assert_eq!(w.forget(t, t, false).unwrap().records, 0, "an empty range");
    }

    /// ---- t3native ---- Toby's history (21 Nov): a `screen` forget takes only the screen-derived records in its range,
    /// a call with its result (a shell call through the CLI too), and the journal-folder images only they named; his
    /// heard words, his messages, the agent's replies, a pasted image he sent and records outside the range stay.
    #[test]
    fn delayed_verdict_uses_capture_interval_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let t = 1_795_003_200_000u64;
        let open = || JournalWriter::open(dir.path(), SyncPolicy::EveryAppend).unwrap();
        let row = |id, time, a, b| Record::at(id, time, Kind::Verdict, "heimdall")
            .data(serde_json::json!({"capture_ms":[a,b]})).text(id);
        let w = open();
        w.append(row("hd:cut", t+500, t-10, t+10)).unwrap();
        w.append(row("hd:keep", t, t-100, t)).unwrap();
        assert_eq!(w.forget(t,t+1,false).unwrap().records,0);
        w.forget_done(t,t+1).unwrap();
        assert_eq!(w.forget_inputs(t,t+1,true,true).unwrap().records,1);
        assert_eq!(w.forget_inputs(t,t+1,false,true).unwrap().records,1);
        w.forget_done(t,t+1).unwrap();
        drop(w);
        let w = open();
        assert!(!w.append(row("hd:late",t+900,t,t+1)).unwrap());
        assert!(w.append(row("hd:after",t,t+1,t+2)).unwrap());
        w.sync().unwrap();
        let contents = day_files(w.root()).into_iter().map(|p| std::fs::read_to_string(p).unwrap()).collect::<String>();
        assert!(contents.contains("hd:keep") && contents.contains("hd:after"));
        assert!(!contents.contains("hd:cut") && !contents.contains("hd:late"));
    }

    #[test]
    fn continuous_forget_keeps_unrelated_messages_and_blocks_late_heard() {
        let dir = tempfile::tempdir().unwrap();
        let t = 1_795_003_200_000;
        let w = JournalWriter::open(dir.path(), SyncPolicy::EveryAppend).unwrap();
        for (k,kind) in [("hd:a",Kind::Heard),("hd:b",Kind::Spoken),("hd:c",Kind::UserMessage)] {
            w.append(Record::at(k,t,kind,"fixture").text("marker")).unwrap();
        }
        assert_eq!(w.forget_inputs(t,t+1,true,true).unwrap().records,2);
        assert_eq!(w.forget_inputs(t,t+1,false,true).unwrap().records,2);
        w.forget_done(t,t+1).unwrap();
        drop(w);
        let w = JournalWriter::open(dir.path(), SyncPolicy::EveryAppend).unwrap();
        assert!(w.inputs_forgotten(t,t+1));
        assert!(!w.append(Record::at("hd:d",t,Kind::Heard,"fixture")).unwrap());
        assert!(w.append(Record::at("hd:e",t+1,Kind::Heard,"fixture")).unwrap());
    }
    #[test]
    fn a_screen_forget_takes_screenshots_and_gaze_and_keeps_his_words() {
        let dir = tempfile::tempdir().unwrap();
        let t = 1_795_003_200_000;
        let w = JournalWriter::open(dir.path(), SyncPolicy::EveryAppend).unwrap();
        let images = w.root().join("images");
        std::fs::create_dir_all(&images).unwrap();
        let (shot, shared, pasted) = ("a".repeat(64), "b".repeat(64), "c".repeat(64));
        for id in [&shot, &shared, &pasted] { std::fs::write(images.join(format!("{id}.heic")), b"img").unwrap(); }
        let r = |id: &str| img(id, true);
        let tool = |k: &str, dt: u64, kind: Kind, name: &str| Record::at(k, t + dt, kind, "agent").data(serde_json::json!({"tool": name}));
        let recs = vec![
            Record::at("hd:heard:1", t + 1_000, Kind::Heard, "toby").text("what's on my screen?"),
            tool("t3:relay:look1:call", t_off(2), Kind::ToolCall, "mcp__heimdall_t3__look"),
            Record { refs: vec![r(&shot), r(&shared)], ..tool("t3:relay:look1:result", t_off(3), Kind::ToolResult, "mcp__heimdall_t3__look") },
            Record::at("t3:relay:sh1:call", t + 4_000, Kind::ToolCall, "agent").data(serde_json::json!({"tool": "shell", "input": "heimdall-emergency call gaze '{}'"})),
            Record::at("t3:relay:sh1:result", t + 4_100, Kind::ToolResult, "tool").data(serde_json::json!({"tool": "shell", "output": "looking at Safari"})),
            Record::at("t3:relay:msg", t + 5_000, Kind::AgentMessage, "agent").text("You have Safari open."),
            Record { refs: vec![r(&pasted)], ..Record::at("t3:relay:pasted", t + 6_000, Kind::UserMessage, "toby").text("this one") },
            tool("t3:relay:ts:call", t_off(7), Kind::ToolCall, "mcp__heimdall_t3__timeline_search"),
            tool("t3:relay:late:call", t_off(120), Kind::ToolCall, "mcp__heimdall_t3__look"),
            Record { refs: vec![r(&shared)], ..tool("t3:relay:late:result", t_off(121), Kind::ToolResult, "mcp__heimdall_t3__look") },
        ];
        fn t_off(s: u64) -> u64 { s * 1_000 }
        for rec in recs { assert!(w.append(rec).unwrap()); }
        let dry = w.forget(t, t + 60_000, true).unwrap();
        assert_eq!(dry, Forgot { records: 4, images: 1, archive_images: vec![] }, "two looks' records and the CLI gaze call with its result; one image no other record names");
        assert!(images.join(format!("{shot}.heic")).exists(), "a dry run deletes nothing");
        assert_eq!(w.forget(t, t + 60_000, false).unwrap(), dry);
        assert_eq!(keys_of(&w, t), ["hd:heard:1", "t3:relay:msg", "t3:relay:pasted", "t3:relay:ts:call", "t3:relay:late:call", "t3:relay:late:result"]);
        assert!(!images.join(format!("{shot}.heic")).exists(), "the screenshot only the forgotten look named is gone");
        assert!(images.join(format!("{shared}.heic")).exists(), "an image a kept record still names stays");
        assert!(images.join(format!("{pasted}.heic")).exists(), "his pasted image stays");
    }

    /// ---- t3native ---- Round 3 review (sol B2, opus B1, neon B1.1-2): the screenshots a forgotten record kept in the
    /// archive's store come back for the archive to remove (unless a kept record names them), and a salvaged image
    /// (a ref without `"in":"journal"`, its file moved into the journal's folder by the switchover) is deleted like a
    /// journal image.
    #[test]
    fn a_forget_hands_back_archive_images_and_deletes_salvaged_ones() {
        let dir = tempfile::tempdir().unwrap();
        let t = 1_795_003_200_000;
        let w = JournalWriter::open(dir.path(), SyncPolicy::EveryAppend).unwrap();
        let images = w.root().join("images");
        std::fs::create_dir_all(&images).unwrap();
        let (stored, kept, salvaged) = ("d".repeat(64), "e".repeat(64), "f".repeat(64));
        std::fs::write(images.join(format!("{salvaged}.png")), b"img").unwrap();
        for r in [look("a", t + 1_000, &[img(&stored, false), img(&kept, false), img(&salvaged, false)]), look("b", t + 120_000, &[img(&kept, false)])].into_iter().flatten() {
            assert!(w.append(r).unwrap());
        }
        let f = w.forget(t, t + 60_000, false).unwrap();
        assert_eq!(f, Forgot { records: 2, images: 1, archive_images: vec![stored.clone()] });
        assert!(!images.join(format!("{salvaged}.png")).exists(), "the salvaged screenshot is gone");
        assert_eq!(w.forgets_pending(), [(t, t + 60_000)], "pending until the archive's images are removed");
        w.forget_done(t, t + 60_000).unwrap();
        assert!(w.forgets_pending().is_empty());
    }

    /// ---- t3native ---- Round 3 review (sol B1, opus S2): a forgotten range stays forgotten. A screen record of the
    /// range that arrives later (a capture catching up, a salvage) is dropped, in this run and after a restart; one
    /// outside it, and his words inside it, still land.
    #[test]
    fn a_forgotten_range_stays_forgotten_after_later_capture_and_restart() {
        let dir = tempfile::tempdir().unwrap();
        let t = 1_795_003_200_000;
        let w = JournalWriter::open(dir.path(), SyncPolicy::EveryAppend).unwrap();
        assert_eq!(w.forget(t, t + 60_000, false).unwrap().records, 0);
        let [call, result] = look("late", t + 2_000, &[]);
        assert!(w.forgotten(&call), "the capture is told before it stores images");
        assert!(!w.append(call).unwrap() && !w.append(result).unwrap(), "a late look of the range is dropped");
        let shell = |k: &str, kind: Kind, data: serde_json::Value| Record::at(k, t + 3_000, kind, "agent").data(data);
        assert!(!w.append(shell("t3:relay:sh:call", Kind::ToolCall, serde_json::json!({"tool": "shell", "input": "heimdall-emergency call look '{}'"}))).unwrap());
        assert!(!w.append(shell("t3:relay:sh:result", Kind::ToolResult, serde_json::json!({"tool": "shell", "output": "a window"}))).unwrap(), "its shell result goes with the call");
        assert!(w.append(Record::at("hd:heard:in", t + 4_000, Kind::Heard, "toby").text("words")).unwrap(), "his words in the range land");
        assert!(w.append(look("out", t + 61_000, &[])[0].clone()).unwrap(), "a look after the range lands");
        drop(w);
        let w = JournalWriter::open(dir.path(), SyncPolicy::EveryAppend).unwrap();
        assert_eq!(w.forgotten_ranges(), [(t, t + 60_000)]);
        let [call, result] = look("after-restart", t + 5_000, &[]);
        assert!(!w.append(call).unwrap() && !w.append(result).unwrap(), "after a restart too");
        assert_eq!(keys_of(&w, t), ["hd:heard:in", "t3:relay:out:call"]);
    }

    /// ---- t3native ---- Round 3 review (sol B4, opus S1): frames are forgotten by the time they show. Frames of 14:00
    /// read at 21:00 go with a forget of 14:00 and stay with a forget of 21:00; their `more` read goes with them.
    #[test]
    fn frames_go_by_their_footage_time_with_their_more_reads() {
        let dir = tempfile::tempdir().unwrap();
        let t = 1_795_003_200_000; // the footage
        let read_at = t + 7 * 3_600_000; // read seven hours later
        let w = JournalWriter::open(dir.path(), SyncPolicy::EveryAppend).unwrap();
        let at = |ms: u64| chrono::DateTime::from_timestamp_millis(ms as i64).unwrap().to_rfc3339();
        let rec = |k: &str, kind: Kind, data: serde_json::Value| Record::at(k, read_at, kind, "agent").data(data);
        for r in [
            rec("t3:relay:f:call", Kind::ToolCall, serde_json::json!({"tool": "mcp__heimdall_t3__screen_frames", "input": {"at": at(t + 1_000)}})),
            rec("t3:relay:f:result", Kind::ToolResult, serde_json::json!({"tool": "mcp__heimdall_t3__screen_frames", "output": "{\"frames\":[]}\n[Cut: showing 9 of 99 characters. Read on with more {\"cursor\":\"mzz-1\"}.]"})),
            rec("t3:relay:m:call", Kind::ToolCall, serde_json::json!({"tool": "mcp__heimdall_t3__more", "input": {"cursor": "mzz-1"}})),
            rec("t3:relay:m:result", Kind::ToolResult, serde_json::json!({"tool": "mcp__heimdall_t3__more", "output": "the rest"})),
            rec("t3:relay:m2:call", Kind::ToolCall, serde_json::json!({"tool": "mcp__heimdall_t3__more", "input": {"cursor": "mzz-9"}})),
        ] {
            assert!(w.append(r).unwrap());
        }
        assert_eq!(w.forget(read_at - 1_000, read_at + 1_000, true).unwrap().records, 0, "a forget of when they were read leaves frames of another time");
        assert_eq!(w.forget(t, t + 60_000, false).unwrap().records, 4, "the frames and the more read of their cut");
        assert_eq!(keys_of(&w, read_at), ["t3:relay:m2:call"], "another result's more read stays");
    }

    /// ---- t3native ---- Round 3 review (neon B1.5): a call and its result split by the range's edge go together.
    #[test]
    fn a_call_and_result_across_the_range_edge_go_together() {
        let dir = tempfile::tempdir().unwrap();
        let t = 1_795_003_200_000;
        let w = JournalWriter::open(dir.path(), SyncPolicy::EveryAppend).unwrap();
        let sh = |k: &str, dt: i64, kind: Kind, data: serde_json::Value| Record::at(k, (t as i64 + dt) as u64, kind, "agent").data(data);
        for r in [
            sh("t3:relay:a:call", -500, Kind::ToolCall, serde_json::json!({"tool": "shell", "input": "heimdall-emergency call look '{}'"})),
            sh("t3:relay:a:result", 500, Kind::ToolResult, serde_json::json!({"tool": "shell", "output": "Safari"})),
            sh("t3:relay:b:call", 59_500, Kind::ToolCall, serde_json::json!({"tool": "mcp__heimdall_t3__look"})),
            sh("t3:relay:b:result", 60_500, Kind::ToolResult, serde_json::json!({"tool": "mcp__heimdall_t3__look"})),
        ] {
            assert!(w.append(r).unwrap());
        }
        assert_eq!(w.forget(t, t + 60_000, false).unwrap().records, 4);
        assert!(keys_of(&w, t).is_empty());
    }

    /// ---- t3native ---- Round 3 review (sol S1, opus N3, neon B1.5): a record filed in the neighbouring day (the Mac was
    /// in another zone when it was written) is still found.
    #[test]
    fn a_forget_finds_a_record_filed_under_the_neighbouring_day() {
        let dir = tempfile::tempdir().unwrap();
        let t = 1_795_003_200_000;
        let w = JournalWriter::open(dir.path(), SyncPolicy::EveryAppend).unwrap();
        let other = reader::path_of(w.root(), reader::local_date(t).pred_opt().unwrap());
        private_dir(other.parent().unwrap()).unwrap();
        let mut lines = vec![];
        for r in look("tz", t + 1_000, &[]) { lines.extend(serde_json::to_vec(&r).unwrap()); lines.push(b'\n'); }
        std::fs::write(&other, &lines).unwrap();
        assert_eq!(w.forget(t, t + 60_000, false).unwrap().records, 2);
        assert!(std::fs::read(&other).unwrap().is_empty());
    }

    /// ---- t3native ---- Round 3 review (sol S2, neon B1.2): a day file that cannot be read stops the forget before
    /// anything changes (no "0 forgotten" over records still there, no image deleted that it may name), and a forget
    /// that stopped after its rewrite (a crash) is found pending and finishes its images when run again.
    #[test]
    fn an_unreadable_day_stops_the_forget_and_a_stopped_forget_finishes_later() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let t = 1_795_003_200_000;
        let w = JournalWriter::open(dir.path(), SyncPolicy::EveryAppend).unwrap();
        let images = w.root().join("images");
        std::fs::create_dir_all(&images).unwrap();
        let shot = "a".repeat(64);
        std::fs::write(images.join(format!("{shot}.heic")), b"img").unwrap();
        for r in look("x", t + 1_000, &[img(&shot, true)]) { assert!(w.append(r).unwrap()); }
        let day = reader::day_path(w.root(), t);
        std::fs::set_permissions(&day, std::fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable = std::fs::read(&day).is_err(); // root can read anything: the check holds only when it cannot
        if unreadable {
            assert!(w.forget(t, t + 60_000, false).is_err(), "an unreadable day is an error, not 0 forgotten");
            assert!(images.join(format!("{shot}.heic")).exists());
        }
        std::fs::set_permissions(&day, std::fs::Permissions::from_mode(0o600)).unwrap();
        // A forget that stopped after its rewrite: the records are gone, its `collect` line names the image.
        let lines = std::fs::read(&day).unwrap();
        std::fs::write(&day, b"").unwrap();
        drop(w);
        let line = serde_json::json!({"from": t, "to": t + 60_000, "state": "collect", "images": [shot]});
        std::fs::write(dir.path().join("journal/forgotten.jsonl"), format!("{line}\n")).unwrap();
        let w = JournalWriter::open(dir.path(), SyncPolicy::EveryAppend).unwrap();
        assert_eq!(w.forgets_pending(), [(t, t + 60_000)]);
        assert_eq!(w.forget(t, t + 60_000, false).unwrap().images, 1, "the image it had gathered is collected");
        assert!(!images.join(format!("{shot}.heic")).exists());
        drop(lines);
    }

    /// A second writer on the same journal (a salvage over a live data folder) is refused (reviews neon S10, sol S4,
    /// opus S4).
    #[test]
    fn a_second_writer_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let w = JournalWriter::open(dir.path(), SyncPolicy::default()).unwrap();
        assert!(lock_journal(w.root()).is_err());
        drop(w);
        assert!(lock_journal(&dir.path().join("journal")).is_ok());
    }
}
