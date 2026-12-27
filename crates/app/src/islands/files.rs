//! The Floating Islands file protocol, Heimdall's side (night 1022). The helper (`crates/islands`) reads and writes the
//! same files: one JSON object per island in `<root>/islands/<id>.json`, Toby's clicks in `<root>/responses/`,
//! what is on screen in `<root>/state.json`. Every read-modify-write holds the same `flock` on
//! `islands/.write.lock` as the helper, and writes go through a hidden temp file plus rename.
//! Contract: `docs/archive/briefs/night-1022-islands.md`.

use anyhow::{Context, Result};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// The islands data folder: `FLOATING_ISLANDS_DIR` when set (lab runs, tests), else
/// `~/Library/Application Support/FloatingIslands` (shared with the helper and the `islands` CLI).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Root(pub PathBuf);

impl Root {
    pub fn from_env() -> Root {
        if let Some(d) = std::env::var_os("FLOATING_ISLANDS_DIR").filter(|d| !d.is_empty()) {
            return Root(PathBuf::from(d));
        }
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp"));
        Root(home.join("Library/Application Support/FloatingIslands"))
    }
    pub fn islands(&self) -> PathBuf { self.0.join("islands") }
    pub fn responses(&self) -> PathBuf { self.0.join("responses") }
    pub fn docs(&self) -> PathBuf { self.0.join("docs") }
    pub fn state(&self) -> PathBuf { self.0.join("state.json") }
    pub fn pid(&self) -> PathBuf { self.0.join(".app.pid") }
    /// `{"hidden": true}` while every island is off screen (`visibility.rs`).
    pub fn visibility(&self) -> PathBuf { self.0.join("visibility.json") }
    pub fn file(&self, id: &str) -> PathBuf { self.islands().join(format!("{}.json", safe_id(id))) }

    pub fn ensure(&self) -> Result<()> {
        for d in [self.islands(), self.responses()] {
            fs::create_dir_all(&d).with_context(|| format!("create {}", d.display()))?;
        }
        Ok(())
    }

    /// Run `body` holding the folder's write lock (the helper's `IslandFile::locked`).
    pub fn locked<T>(&self, body: impl FnOnce() -> Result<T>) -> Result<T> {
        self.ensure()?;
        let lock = fs::OpenOptions::new().create(true).read(true).write(true).open(self.islands().join(".write.lock"))?;
        // SAFETY: flock on a file descriptor we own for the duration of the call.
        unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) };
        let out = body();
        unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_UN) };
        out
    }

    pub fn read(&self, id: &str) -> Option<Map<String, Value>> { self.read_shared(id).map(|o| (*o).clone()) }

    pub fn read_shared(&self, id: &str) -> Option<Arc<Map<String, Value>>> { read_island_shared(&self.file(id)) }

    /// Every island id on disk, sorted, without reading the files.
    pub fn ids(&self) -> Vec<String> {
        let Ok(dir) = fs::read_dir(self.islands()) else { return vec![] };
        let mut out: Vec<String> = dir.flatten().filter_map(|e| {
            let p = e.path();
            let name = p.file_name()?.to_str()?;
            (!name.starts_with('.') && p.extension()?.to_str()? == "json").then(|| p.file_stem()?.to_str().map(str::to_owned))?
        }).collect();
        out.sort();
        out
    }

    /// Every island on disk, by id, sorted by id, sharing cached parsed objects without cloning each map.
    pub fn all_shared(&self) -> Vec<(String, Arc<Map<String, Value>>)> {
        let dir_path = self.islands();
        let mut out = Vec::new();
        let dir = match fs::read_dir(&dir_path) {
            Ok(d) => d,
            Err(e) => {
                if e.kind() == std::io::ErrorKind::NotFound {
                    cache_evict_dir(&dir_path);
                }
                return out;
            }
        };
        let mut live = HashSet::new();
        let mut dir_ok = true;
        for entry in dir {
            let Ok(e) = entry else { dir_ok = false; continue; };
            let p = e.path();
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with('.') || p.extension().and_then(|x| x.to_str()) != Some("json") { continue }
            live.insert(p.clone());
            if let (Some(id), Some(o)) = (p.file_stem().and_then(|s| s.to_str()), read_island_shared(&p)) {
                out.push((id.to_string(), o));
            }
        }
        if dir_ok { cache_prune_dir(&dir_path, &live); }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Every island on disk, by id, sorted by id.
    pub fn all(&self) -> Vec<(String, Map<String, Value>)> {
        self.all_shared().into_iter().map(|(id, o)| (id, (*o).clone())).collect()
    }

    /// Merge `over` into the island (creating it); `null` values remove keys. Returns the written object.
    pub fn put(&self, id: &str, over: &Map<String, Value>) -> Result<Map<String, Value>> {
        self.locked(|| {
            let mut o = self.read(id).unwrap_or_default();
            merge(&mut o, over);
            o.insert("id".into(), Value::String(safe_id(id)));
            write_atomic(&self.file(id), &Value::Object(o.clone()))?;
            // ---- t3native: journal ---- a floating island page as shown, whole (integrator wiring 5).
            #[cfg(feature = "relay-only")]
            heimdall_journal::hook::shown(&safe_id(id), "island", island_words(&o).as_str(), Value::Object(o.clone()));
            Ok(o)
        })
    }

    /// Read-modify-write an existing island; `None` when it does not exist. A change that changes nothing writes
    /// nothing: the thread binding patches every bound island after every T3 pass, and each write wakes the helper.
    pub fn patch(&self, id: &str, change: impl FnOnce(&mut Map<String, Value>)) -> Result<Option<Map<String, Value>>> {
        self.locked(|| {
            let Some(mut o) = self.read(id) else { return Ok(None) };
            let before = o.clone();
            change(&mut o);
            if o != before { write_atomic(&self.file(id), &Value::Object(o.clone()))?; }
            Ok(Some(o))
        })
    }

    pub fn remove(&self, id: &str) -> Result<bool> {
        let p = self.file(id);
        cache_evict(&p);
        match fs::remove_file(p) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// Toby's clicks, oldest first, consumed (deleted) as they are read. Malformed files are deleted too.
    #[cfg(test)]
    pub fn take_responses(&self) -> Vec<Map<String, Value>> {
        let mut out = Vec::new();
        self.consume_responses(|r| out.push(r));
        out
    }

    pub fn consume_responses(&self, mut consume: impl FnMut(Map<String, Value>)) {
        let Ok(dir) = fs::read_dir(self.responses()) else { return };
        let mut files: Vec<PathBuf> = dir.flatten().map(|e| e.path())
            .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("json")
                && !p.file_name().and_then(|n| n.to_str()).unwrap_or(".").starts_with('.'))
            .collect();
        // Names are `<island>-<ms>-<pid>-<n>.json`: order by the millisecond stamp, then the name.
        files.sort_by_key(|p| (response_ms(p), p.clone()));
        for p in files {
            let o = read_object(&p);
            // Bound actions persist a request receipt before dispatch. Leave later
            // clicks on disk across a crash, and preserve consume-first for other actions.
            match o {
                Some(r) if r.get("kind").and_then(Value::as_str) == Some("boundAction") => {
                    consume(r);
                    let _ = fs::remove_file(&p);
                }
                other => {
                    let _ = fs::remove_file(&p);
                    if let Some(r) = other { consume(r) }
                }
            }
        }
    }

    /// What the helper last reported on screen (`state.json`), by island id.
    pub fn screen_state(&self) -> Map<String, Value> { read_object(&self.state()).unwrap_or_default() }
}

/// ---- t3native ---- An island's words for the journal's `shown` line: its title and text fields, else its id.
#[cfg_attr(not(feature = "relay-only"), allow(dead_code))]
fn island_words(o: &Map<String, Value>) -> String {
    let words: Vec<&str> = ["title", "text", "body", "subtitle"].iter().filter_map(|k| o.get(*k).and_then(Value::as_str)).filter(|t| !t.trim().is_empty()).collect();
    if words.is_empty() { o.get("id").and_then(Value::as_str).unwrap_or("").to_owned() } else { words.join(" — ") }
}

/// The user's name in notices, tool results and Settled labels: Personalise's name, "the user" while none is chosen
/// (`remote_presence::user_name`'s rule; read here so the Goals lab, which includes this file, builds too; cleanup 14
/// Nov, ISL-5).
pub fn user() -> String {
#[cfg(test)]
    if let Some(n) = TEST_USER.with(|u| u.borrow().clone()) { return named(&n) }
    named(&agent::identity::current().user)
}
fn named(user: &str) -> String {
    let user = user.trim();
    if user.is_empty() || user == agent::identity::PUBLIC_USER { "the user".into() } else { user.to_owned() }
}
/// `user` to start a sentence ("The user").
pub fn user_cap() -> String {
    let u = user();
    let mut c = u.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}
#[cfg(test)]
thread_local! { static TEST_USER: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) } }
/// Runs `f` with the user's name set to `name` on this thread (as Personalise would set it; "" for none).
#[cfg(test)]
pub fn with_user<T>(name: &str, f: impl FnOnce() -> T) -> T {
    TEST_USER.with(|u| *u.borrow_mut() = Some(name.to_owned()));
    let out = f();
    TEST_USER.with(|u| *u.borrow_mut() = None);
    out
}

/// The helper's `Paths::safe_id`: letters, digits, `-`, `_`, `.`; anything else becomes `-`.
pub fn safe_id(id: &str) -> String {
    id.chars().map(|c| if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '-' }).collect()
}

/// Top-level merge; `null` in `over` removes the key (the helper's `IslandFile::merge`).
pub fn merge(base: &mut Map<String, Value>, over: &Map<String, Value>) {
    for (k, v) in over {
        if v.is_null() { base.remove(k); } else { base.insert(k.clone(), v.clone()); }
    }
}

/// File metadata that changes whenever an island JSON file is created, replaced, edited, chmodded or removed.
type FileStamp = (u64, u64, u64, i64, i64, i64, i64, u32);

/// Upper bound on cached island objects in memory.
const MAX_OBJECT_CACHE: usize = 512;
/// Per-file byte admission bound: oversized island files bypass the cache and read directly from disk.
const MAX_OBJECT_FILE_BYTES: u64 = 128 * 1024;
/// Total source-byte admission bound across all cached island objects in memory (4 MiB).
const MAX_OBJECT_CACHE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Default)]
struct ObjectCache {
    entries: HashMap<PathBuf, (FileStamp, usize, Arc<Map<String, Value>>)>,
    total_bytes: usize,
}
impl ObjectCache {
    fn remove(&mut self, path: &Path) {
        if let Some((_, bytes, _)) = self.entries.remove(path) {
            self.total_bytes = self.total_bytes.saturating_sub(bytes);
        }
    }
    fn retain(&mut self, mut keep: impl FnMut(&PathBuf) -> bool) {
        let mut total = 0usize;
        self.entries.retain(|p, (_, bytes, _)| {
            if keep(p) {
                total += *bytes;
                true
            } else {
                false
            }
        });
        self.total_bytes = total;
    }
    fn insert(&mut self, path: PathBuf, stamp: FileStamp, bytes: usize, obj: Arc<Map<String, Value>>) {
        if bytes as u64 > MAX_OBJECT_FILE_BYTES || bytes > MAX_OBJECT_CACHE_BYTES { return; }
        self.remove(&path);
        if self.entries.len() >= MAX_OBJECT_CACHE || self.total_bytes.saturating_add(bytes) > MAX_OBJECT_CACHE_BYTES {
            self.entries.clear();
            self.total_bytes = 0;
        }
        self.total_bytes += bytes;
        self.entries.insert(path, (stamp, bytes, obj));
    }
}

static OBJECT_CACHE: Mutex<Option<ObjectCache>> = Mutex::new(None);

#[cfg(test)]
thread_local! {
    static FULL_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Tests: returns and resets the number of uncached disk reads + JSON parses on this thread.
#[cfg(test)]
pub fn take_full_reads() -> usize {
    FULL_READS.with(|c| c.replace(0))
}

#[cfg(test)]
fn cache_total_bytes() -> usize {
    OBJECT_CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |c| c.total_bytes)
}

enum StampLookup {
    Cacheable(FileStamp),
    Missing,
    Uncacheable,
}

fn island_file_stamp(path: &Path) -> StampLookup {
    use std::os::unix::fs::MetadataExt;
    match fs::metadata(path) {
        Ok(m) => {
            if m.len() > MAX_OBJECT_FILE_BYTES {
                return StampLookup::Uncacheable;
            }
            StampLookup::Cacheable((m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec(), m.mode()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => StampLookup::Missing,
        Err(_) => StampLookup::Uncacheable,
    }
}

fn cache_evict(path: &Path) {
    let mut guard = OBJECT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(cache) = guard.as_mut() { cache.remove(path); }
}

fn cache_evict_dir(dir: &Path) {
    let mut guard = OBJECT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(cache) = guard.as_mut() { cache.retain(|p| p.parent() != Some(dir)); }
}

fn cache_prune_dir(dir: &Path, live: &HashSet<PathBuf>) {
    let mut guard = OBJECT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(cache) = guard.as_mut() {
        cache.retain(|p| {
            if p.parent() != Some(dir) { return true; }
            let is_regular_island = p.file_name().and_then(|n| n.to_str()).is_some_and(|n| !n.starts_with('.') && n.ends_with(".json"));
            !is_regular_island || live.contains(p)
        });
    }
}

fn read_object_with_len(path: &Path) -> Option<(usize, Map<String, Value>)> {
    #[cfg(test)]
    FULL_READS.with(|c| c.set(c.get() + 1));
    let bytes = fs::read(path).ok()?;
    let len = bytes.len();
    match serde_json::from_slice::<Value>(&bytes).ok()? {
        Value::Object(o) => Some((len, o)),
        _ => None,
    }
}

/// Reads and parses a JSON object from `path` directly from disk without touching the island object cache.
pub fn read_object_uncached(path: &Path) -> Option<Map<String, Value>> {
    read_object_with_len(path).map(|(_, o)| o)
}

/// Reads an island JSON object from `path`, reusing a metadata-validated parsed `Arc<Map>` when the file's
/// `(dev, ino, len, mtime, ctime, mode)` is unchanged and within `MAX_OBJECT_FILE_BYTES` / `MAX_OBJECT_CACHE_BYTES`.
/// Never holds the cache lock during disk I/O, falls back to uncached disk semantics for oversized or uncacheable
/// stamps, never caches missing/unreadable/corrupt/torn reads, and evicts stale entries on delete or error.
fn read_island_shared(path: &Path) -> Option<Arc<Map<String, Value>>> {
    let before = match island_file_stamp(path) {
        StampLookup::Cacheable(s) => s,
        StampLookup::Missing => {
            cache_evict(path);
            return None;
        }
        StampLookup::Uncacheable => {
            cache_evict(path);
            return read_object_uncached(path).map(Arc::new);
        }
    };
    {
        let guard = OBJECT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((stamp, _, obj)) = guard.as_ref().and_then(|c| c.entries.get(path)) {
            if *stamp == before {
                return Some(Arc::clone(obj));
            }
        }
    }
    let Some((bytes_len, obj)) = read_object_with_len(path) else {
        cache_evict(path);
        return None;
    };
    let arc = Arc::new(obj);
    if bytes_len as u64 <= MAX_OBJECT_FILE_BYTES && matches!(island_file_stamp(path), StampLookup::Cacheable(after) if after == before) {
        let mut guard = OBJECT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        guard.get_or_insert_with(ObjectCache::default).insert(path.to_path_buf(), before, bytes_len, Arc::clone(&arc));
    } else {
        cache_evict(path);
    }
    Some(arc)
}

/// Generic uncached JSON object read (titles, crew-titles, state, responses and other non-island files).
pub fn read_object(path: &Path) -> Option<Map<String, Value>> {
    read_object_uncached(path)
}

static WRITES: AtomicU64 = AtomicU64::new(0);

/// Write through a hidden temp file and rename, so the helper's watcher never sees a half-written island.
pub fn write_atomic(path: &Path, value: &Value) -> Result<()> { write_bytes_atomic(path, &serde_json::to_vec_pretty(value)?) }

/// `write_atomic` for any file in the folder (a kept document): its folder made, a hidden temp file named by this
/// process and a counter, then a rename.
pub fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().context("island path has no folder")?;
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let name = path.file_name().and_then(|n| n.to_str()).context("island path has no name")?;
    let tmp = dir.join(format!(".{name}.{}.{}.tmp", std::process::id(), WRITES.fetch_add(1, Ordering::Relaxed)));
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path).inspect_err(|_| { let _ = fs::remove_file(&tmp); })?;
    cache_evict(path);
    Ok(())
}

fn response_ms(p: &Path) -> u64 {
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    // `<island>-<ms>-<pid>-<n>`: the island id may itself contain `-`, so read from the end.
    stem.rsplitn(4, '-').nth(2).and_then(|ms| ms.parse().ok()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn root() -> (tempfile::TempDir, Root) {
        let d = tempfile::tempdir().unwrap();
        let r = Root(d.path().to_path_buf());
        (d, r)
    }
    fn obj(v: Value) -> Map<String, Value> { v.as_object().unwrap().clone() }

    #[test]
    fn put_merges_and_null_removes_keys() {
        let (_d, r) = root();
        r.put("tests", &obj(json!({"title": "Tests", "stage": "Building", "side": "left"}))).unwrap();
        let o = r.put("tests", &obj(json!({"stage": "Final tests", "side": null}))).unwrap();
        assert_eq!(o["title"], "Tests");
        assert_eq!(o["stage"], "Final tests");
        assert!(!o.contains_key("side"));
        assert_eq!(r.read("tests").unwrap(), o);
        assert!(fs::read_dir(r.islands()).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().ends_with(".tmp")));
    }

    #[test]
    fn ids_are_made_safe_like_the_swift_side() {
        assert_eq!(safe_id("iPad sale/2"), "iPad-sale-2");
        let (_d, r) = root();
        r.put("a b", &obj(json!({"title": "A"}))).unwrap();
        assert!(r.file("a b").ends_with("islands/a-b.json"));
        assert_eq!(r.all().len(), 1);
    }

    #[test]
    fn patch_skips_missing_islands_and_remove_reports() {
        let (_d, r) = root();
        assert!(r.patch("none", |o| { o.insert("x".into(), json!(1)); }).unwrap().is_none());
        r.put("one", &obj(json!({"title": "One"}))).unwrap();
        assert_eq!(r.patch("one", |o| { o.insert("x".into(), json!(1)); }).unwrap().unwrap()["x"], 1);
        assert!(r.remove("one").unwrap());
        assert!(!r.remove("one").unwrap());
    }

    #[test]
    fn responses_are_consumed_in_time_order_and_bad_ones_dropped() {
        let (_d, r) = root();
        r.ensure().unwrap();
        fs::write(r.responses().join("to-do-200-1-1.json"), r#"{"island":"to-do","kind":"tick","value":"b"}"#).unwrap();
        fs::write(r.responses().join("to-do-100-1-2.json"), r#"{"island":"to-do","kind":"approval","action":"yes","value":"a"}"#).unwrap();
        fs::write(r.responses().join("x-150-1-3.json"), "not json").unwrap();
        let got = r.take_responses();
        assert_eq!(got.iter().map(|o| o["value"].as_str().unwrap()).collect::<Vec<_>>(), ["a", "b"]);
        assert!(r.take_responses().is_empty());
        assert_eq!(fs::read_dir(r.responses()).unwrap().count(), 0);
    }

    #[test]
    fn a_patch_that_changes_nothing_does_not_rewrite_the_file() {
        let d = tempfile::tempdir().unwrap();
        let r = Root(d.path().to_path_buf());
        r.put("a", serde_json::json!({"title": "A"}).as_object().unwrap()).unwrap();
        let ino = |r: &Root| std::os::unix::fs::MetadataExt::ino(&fs::metadata(r.file("a")).unwrap());
        let before = ino(&r);
        assert_eq!(r.patch("a", |_| {}).unwrap().unwrap()["title"], "A");
        assert_eq!(ino(&r), before, "no write (a write replaces the file by rename)");
        r.patch("a", |o| { o.insert("title".into(), serde_json::json!("B")); }).unwrap();
        assert_ne!(ino(&r), before);
        assert_eq!(r.read("a").unwrap()["title"], "B");
    }

    #[test]
    fn per_file_object_cache_cuts_100_file_re_reads_and_invalidates_every_change() {
        let (_d, r) = root();
        for i in 0..100 {
            r.put(&format!("job-{i:03}"), &obj(json!({"title": format!("Job {i}"), "state": "running"}))).unwrap();
        }
        // Baseline: uncached scan of all 100 files reads all 100.
        take_full_reads();
        let baseline: Vec<(String, Map<String, Value>)> = (0..100)
            .map(|i| {
                let id = format!("job-{i:03}");
                (id.clone(), read_object_uncached(&r.file(&id)).unwrap())
            })
            .collect();
        assert_eq!(take_full_reads(), 100);

        // Cold cached scan: reads all 100 once and matches baseline byte for byte.
        let cold = r.all();
        assert_eq!(take_full_reads(), 100);
        assert_eq!(cold, baseline);

        // Warm steady-state scan: 0 full reads across all 100 files, identical output.
        let warm = r.all();
        assert_eq!(take_full_reads(), 0);
        assert_eq!(warm, baseline);

        // Single-file edit: exactly 1 full read instead of 100 (100x fewer).
        r.put("job-042", &obj(json!({"title": "Job 42 renamed"}))).unwrap();
        take_full_reads();
        let after_edit = r.all_shared();
        assert_eq!(take_full_reads(), 1);
        assert_eq!(after_edit.iter().find(|(id, _)| id == "job-042").unwrap().1["title"], "Job 42 renamed");

        // External deletion (bypassing Root::remove): 0 full reads and immediately evicted.
        fs::remove_file(r.file("job-007")).unwrap();
        take_full_reads();
        assert!(r.read_shared("job-007").is_none());
        assert_eq!(r.all_shared().len(), 99);
        assert_eq!(take_full_reads(), 0);

        // Transient corrupt JSON is never cached and recovers cleanly once restored.
        let p = r.file("job-010");
        fs::write(&p, "{truncated").unwrap();
        take_full_reads();
        assert!(read_island_shared(&p).is_none());
        assert_eq!(take_full_reads(), 1);
        assert!(read_island_shared(&p).is_none(), "corrupt read is never cached");
        assert_eq!(take_full_reads(), 1);
        r.put("job-010", &obj(json!({"title": "Job 10 restored"}))).unwrap();
        take_full_reads();
        assert_eq!(r.read_shared("job-010").unwrap()["title"], "Job 10 restored");
        assert_eq!(take_full_reads(), 1);
        assert_eq!(r.read_shared("job-010").unwrap()["title"], "Job 10 restored");
        assert_eq!(take_full_reads(), 0);
    }

    #[test]
    fn island_cache_enforces_per_file_and_total_byte_bounds_and_keeps_generic_read_object_uncached() {
        let (_d, r) = root();
        r.put("a-small", &obj(json!({"title": "Small A"}))).unwrap();
        r.put("m-large", &obj(json!({"title": "Large M", "body": "x".repeat(MAX_OBJECT_FILE_BYTES as usize + 4096)}))).unwrap();
        r.put("z-small", &obj(json!({"title": "Small Z"}))).unwrap();

        // Cold pass reads all 3 and preserves sorted order.
        take_full_reads();
        let cold = r.all_shared();
        assert_eq!(take_full_reads(), 3);
        let ids: Vec<&str> = cold.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, vec!["a-small", "m-large", "z-small"]);
        assert_eq!(cold[1].1["title"], "Large M");

        // Warm pass: small files stay cached (0 reads), oversized file falls back to uncached disk read (1 read).
        let warm = r.all_shared();
        assert_eq!(take_full_reads(), 1);
        assert_eq!(warm.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), vec!["a-small", "m-large", "z-small"]);
        assert_eq!(warm[1].1["title"], "Large M");

        // Total-byte cap: inserting 40 x ~120 KiB files (~4.8 MiB > 4 MiB cap) never exceeds MAX_OBJECT_CACHE_BYTES.
        let chunk = "b".repeat(120 * 1024);
        for i in 0..40 {
            let id = format!("big-{i:02}");
            r.put(&id, &obj(json!({"title": id, "body": chunk}))).unwrap();
            assert!(r.read_shared(&id).is_some());
            assert!(cache_total_bytes() <= MAX_OBJECT_CACHE_BYTES, "bytes {} exceeded cap", cache_total_bytes());
        }

        // Generic `read_object` (non-island files like titles.json) remains uncached on every call.
        let non_island = r.0.join("titles.json");
        write_atomic(&non_island, &json!({"mcp:1": {"title": "Name"}})).unwrap();
        take_full_reads();
        assert!(read_object(&non_island).is_some());
        assert!(read_object(&non_island).is_some());
        assert_eq!(take_full_reads(), 2, "generic read_object bypasses island object cache");
    }
}
