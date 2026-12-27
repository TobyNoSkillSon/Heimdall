//! ---- names1215 ---- A worker's name in the chat, live and in History v1 (bug note 2026-12-15T00-00-49: "iPhone worker
//! completion messages say 'A worker finished'. Show the actual worker name matching the Mac notch wherever the user can
//! see the job, respecting privacy settings").
//!
//! - The one source is the Mac notch's public proof for the worker's thread (`islands::names::public_proofs`): the exact
//!   title of the one job island bound exactly to that thread, its binding T3-verified direct, not hidden or held back.
//!   The islands' kept name for a thread (`titles.json`) is never a source: it may be a hidden island's. Nothing is
//!   read from a prompt, a notice's payload or the worker's words; a task notice's header title
//!   (`chat_history::task_event`) is parsed for older records only and never shown.
//! - The store keeps only names the notch proved public. Proof of privacy or doubt (hidden, nested, unverified,
//!   ambiguous, mismatched or padded: `NotchProof::Private`) erases the kept name; proof that cannot be read now
//!   (`Unavailable`) withholds it without erasing; a closed job (`Absent`: no binding or island follows the thread)
//!   keeps the name it was proved public under, shown only while T3 still verifies the row direct (the caller).
//! - Only a worker row T3 verifies as the relay's own (`ownership: "direct"`) is named. A private (nested), unverified or
//!   unnamed one is `UNNAMED`, the phone's own fallback (HeimdallRemote `ChatLedger.workerUnnamed`).
//! - A name is one line of at most `NAME_CHARS` characters (the phone drops a longer one to its fallback); a detail at
//!   most `DETAIL_CHARS`.
//! - The names given are kept, with the days each thread's rows sit on, in `<data>/chat-worker-names.json` (0600), so a
//!   past day keeps its name after the island and its kept title are gone, and History v1's day stamp moves when the
//!   name a thread's rows show is corrected or redacted (`day_parts`): the ledger then upserts the same row ids with a
//!   new cursor. Each thread counts its corrections (`rev`) and each day remembers the count it was first read at, so
//!   only a correction after a day was read moves its stamp: a cold read never does. A Forget drops the days it touched
//!   (`forget_window`). Words of the conversation are never stored here; thread ids and the names the notch showed are.
//! - Only Heimdall T3 keeps the file (`persists`): it alone has History v1 (`chat_sync`), whose past days need the names
//!   and whose Forget scrubs them. Every other edition keeps the store in this process alone, never read from or written
//!   to disk, and its Forget (`forget::chat_part`) drops the window's days there, so nothing outlives a Forget or a quit.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{json, Value};

/// The name of a worker that cannot be named (the phone's `ChatLedger.workerUnnamed`).
pub(crate) const UNNAMED: &str = "A worker";
/// The longest name the phone keeps (`ChatLedger.workerNameLimit`).
pub(crate) const NAME_CHARS: usize = 48;
/// The longest detail the phone keeps (`ChatLedger.workerDetailLimit`).
pub(crate) const DETAIL_CHARS: usize = 160;
/// The store's file in the data folder.
pub(crate) const FILE: &str = "chat-worker-names.json";
/// Days a thread's entry is kept after its newest day (History v1 serves a year).
const KEEP_DAYS_MS: u64 = 367 * 86_400_000;
/// The most threads kept (the oldest by newest day go first).
const MAX_THREADS: usize = 4000;

/// One line: control characters dropped, white space collapsed; at most `limit` characters, cut with `…`; `None`
/// when nothing is left.
pub(crate) fn clean(raw: &str, limit: usize) -> Option<String> {
    let one: String = raw.split_whitespace().collect::<Vec<_>>().join(" ").chars()
        .filter(|c| !c.is_control() && !is_format(*c)).collect();
    let one = one.trim();
    if one.is_empty() { return None; }
    if one.chars().count() <= limit { return Some(one.to_owned()); }
    Some(format!("{}…", one.chars().take(limit - 1).collect::<String>().trim_end()))
}
/// Invisible format characters (zero-width, direction marks): never part of a shown name.
fn is_format(c: char) -> bool {
    matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}' | '\u{00AD}')
}

use crate::islands::names::NotchProof;

/// File metadata that changes whenever a file is created, replaced, edited, chmodded or removed.
type FileMeta = (u64, u64, u64, i64, i64, i64, i64, u32);
/// Directory snapshot for `root.islands()`: `Missing` only on confirmed `NotFound`, `Present` only when every
/// directory entry and every `*.json` file's metadata was read cleanly. Any I/O or permission error returns `None`
/// from `dir_sig`, so incomplete snapshots are never reused or stored.
#[derive(Clone, Debug, PartialEq, Eq)]
enum DirState {
    Missing,
    Present(Vec<(OsString, FileMeta)>),
}
/// Snapshot of everything `islands::names::public_proofs` reads from `islands/` and `Bindings`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ProofSig {
    root: PathBuf,
    files: DirState,
    bindings: Vec<(String, String, Option<bool>)>,
}
struct ProofCache {
    sig: ProofSig,
    proofs: HashMap<String, NotchProof>,
}
/// Upper bound on cached thread proofs under one snapshot.
const MAX_CACHED_PROOFS: usize = MAX_THREADS * 2;

fn file_meta(path: &Path) -> std::io::Result<FileMeta> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path)?;
    Ok((m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec(), m.mode()))
}

/// Metadata snapshot of every `*.json` file in `root.islands()` (including dot-prefixed ones `root.read` could open,
/// excluding atomic temp files which end in `.tmp`). Fails closed (`None`) on any `read_dir` or `metadata` error so
/// an unlistable parent or mid-iteration failure is never equated with an empty/missing folder or cached.
fn dir_sig(root: &crate::islands::files::Root) -> Option<DirState> {
    let dir = match std::fs::read_dir(root.islands()) {
        Ok(d) => d,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(DirState::Missing),
        Err(_) => return None,
    };
    let mut files: Vec<(OsString, FileMeta)> = Vec::new();
    for entry in dir {
        let Ok(entry) = entry else { return None };
        let p = entry.path();
        if p.extension().and_then(|x| x.to_str()) != Some("json") { continue; }
        let Ok(meta) = file_meta(&p) else { return None };
        files.push((entry.file_name(), meta));
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Some(DirState::Present(files))
}

fn proof_sig(root: &crate::islands::files::Root, bindings: &crate::islands::binding::Bindings) -> Option<ProofSig> {
    let files = dir_sig(root)?;
    let bindings = bindings.all().into_iter().map(|(id, b)| (id, b.thread, b.direct)).collect();
    Some(ProofSig { root: root.0.clone(), files, bindings })
}

/// Resolves `threads` through `cache`, calling `fetch` (`islands::names::public_proofs`) only for threads missing from
/// the current `(root, files, bindings)` snapshot. Never holds `cache` during disk I/O, never reuses/stores incomplete
/// metadata snapshots or `NotchProof::Unavailable`, and never serves stale partial cached hits if the snapshot moves
/// while `fetch` runs.
fn proofs_cached_with(
    cache: &Mutex<Option<ProofCache>>,
    root: &crate::islands::files::Root,
    bindings: &crate::islands::binding::Bindings,
    threads: &[String],
    mut fetch: impl FnMut(&[String]) -> HashMap<String, NotchProof>,
) -> HashMap<String, NotchProof> {
    let mut wanted: Vec<String> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for t in threads {
        if !t.trim().is_empty() && seen.insert(t.as_str()) {
            wanted.push(t.clone());
        }
    }
    if wanted.is_empty() { return HashMap::new(); }
    let Some(before) = proof_sig(root, bindings) else {
        return fetch(&wanted);
    };
    let mut out: HashMap<String, NotchProof> = HashMap::with_capacity(wanted.len());
    let mut missing: Vec<String> = Vec::new();
    {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = guard.as_ref().filter(|c| c.sig == before) {
            for t in &wanted {
                match c.proofs.get(t) {
                    Some(p) => { out.insert(t.clone(), p.clone()); }
                    None => missing.push(t.clone()),
                }
            }
        } else {
            missing = wanted.clone();
        }
    }
    if missing.is_empty() { return out; }
    let fresh = fetch(&missing);
    let after = proof_sig(root, bindings);
    if after.as_ref() == Some(&before) {
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        let same = guard.as_ref().is_some_and(|c| c.sig == before);
        let c = if same {
            guard.as_mut().unwrap()
        } else {
            guard.insert(ProofCache { sig: before, proofs: HashMap::new() })
        };
        let cacheable = fresh.values().filter(|v| **v != NotchProof::Unavailable).count();
        if c.proofs.len() + cacheable > MAX_CACHED_PROOFS { c.proofs.clear(); }
        if cacheable <= MAX_CACHED_PROOFS {
            for (k, v) in &fresh {
                if *v != NotchProof::Unavailable {
                    c.proofs.insert(k.clone(), v.clone());
                }
            }
        }
        out.extend(fresh);
        out
    } else if !out.is_empty() {
        // Snapshot moved or became unreadable during the missing-key fetch: discard stale partial hits and re-read whole.
        fetch(&wanted)
    } else {
        fresh
    }
}

/// The notch's proof for each of `threads` now (`islands::names::public_proofs`), a public name cleaned (one that
/// cleans to nothing is private). With no islands host, nothing can be proved: unavailable.
fn notch_many(threads: &[String]) -> HashMap<String, NotchProof> {
    if threads.is_empty() { return HashMap::new(); }
    raw_proofs(threads).into_iter().map(|(t, p)| (t, match p {
        NotchProof::Public(n) => clean(&n, NAME_CHARS).map_or(NotchProof::Private, NotchProof::Public),
        p => p,
    })).collect()
}
#[cfg(not(test))]
static PROOF_CACHE: Mutex<Option<ProofCache>> = Mutex::new(None);
#[cfg(not(test))]
fn raw_proofs(threads: &[String]) -> HashMap<String, NotchProof> {
    let Some(h) = crate::islands::host() else { return threads.iter().map(|t| (t.clone(), NotchProof::Unavailable)).collect() };
    proofs_cached_with(&PROOF_CACHE, &h.root, &h.bindings, threads, |missing| {
        crate::islands::names::public_proofs(&h.root, &h.bindings, missing)
    })
}
#[cfg(test)]
thread_local! {
    static NOTCH: std::cell::RefCell<HashMap<String, NotchProof>> = Default::default();
    static NOTCH_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static NOTCH_THREADS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
#[cfg(test)]
fn raw_proofs(threads: &[String]) -> HashMap<String, NotchProof> {
    NOTCH_CALLS.with(|c| c.set(c.get() + 1));
    NOTCH_THREADS.with(|c| c.set(c.get() + threads.len()));
    NOTCH.with(|n| {
        let n = n.borrow();
        threads.iter().filter(|t| !t.trim().is_empty()).map(|t| (t.clone(), n.get(t).cloned().unwrap_or(NotchProof::Absent))).collect()
    })
}
#[cfg(test)]
pub(crate) fn take_notch_calls() -> (usize, usize) {
    (NOTCH_CALLS.with(|c| c.replace(0)), NOTCH_THREADS.with(|c| c.replace(0)))
}
/// Tests: the notch's name for `thread` (`None`: no island follows it, the job closed).
#[cfg(test)]
pub(crate) fn set_notch(thread: &str, title: Option<&str>) {
    set_proof(thread, title.map_or(NotchProof::Absent, |t| NotchProof::Public(t.to_owned())));
}
/// Tests: the notch's whole proof for `thread`.
#[cfg(test)]
pub(crate) fn set_proof(thread: &str, proof: NotchProof) {
    NOTCH.with(|n| { n.borrow_mut().insert(thread.to_owned(), proof); });
}

/// What `proof` does to a kept entry: a public name replaces it, private proof erases it, unreadable proof withholds
/// it, a closed job leaves it. A change in the name shown counts as a correction (`rev`). Returns whether the entry
/// changed.
fn apply(e: &mut Entry, proof: NotchProof) -> bool {
    let before = e.clone();
    match proof {
        NotchProof::Public(n) => { e.name = Some(n); e.held = false; }
        NotchProof::Private => { e.name = None; e.held = false; }
        NotchProof::Unavailable => e.held = e.name.is_some(),
        NotchProof::Absent => e.held = false,
    }
    if e.shown() != before.shown() { e.rev += 1; }
    *e != before
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Entry {
    /// The name the notch last proved public; erased when it proved the thread private.
    name: Option<String>,
    /// The name is withheld: its proof cannot be read now (`NotchProof::Unavailable`).
    held: bool,
    /// How many times the name shown changed.
    rev: u64,
    /// The days the thread's rows sit on, each with the `rev` it was first read at.
    days: BTreeMap<u64, u64>,
}
impl Entry {
    /// The name a row shows now.
    fn shown(&self) -> Option<&str> { self.name.as_deref().filter(|_| !self.held) }
}

/// The stores open in this process, by file (each data folder its own).
static STORES: Mutex<Option<HashMap<PathBuf, BTreeMap<String, Entry>>>> = Mutex::new(None);

fn path_of(data: &Path) -> PathBuf { data.join(FILE) }

/// Whether the store is kept in `<data>/chat-worker-names.json`: only where History v1 and its Forget scrub exist
/// (`t3native`). Elsewhere it is this process's alone: nothing is read from or written to disk.
#[cfg(not(test))]
fn persists() -> bool { cfg!(feature = "t3native") }
#[cfg(test)]
thread_local! { static PERSIST: std::cell::Cell<bool> = const { std::cell::Cell::new(true) }; }
#[cfg(test)]
fn persists() -> bool { PERSIST.with(std::cell::Cell::get) }
/// Tests: an edition without History v1 (`false`): the store is kept in memory only.
#[cfg(test)]
pub(crate) fn set_persists(on: bool) { PERSIST.with(|p| p.set(on)); }

fn load_strict(path: &Path) -> Option<BTreeMap<String, Entry>> {
    if !persists() { return Some(BTreeMap::new()) }
    let bytes = std::fs::read(path).ok()?;
    let v = serde_json::from_slice::<Value>(&bytes).ok()?;
    let mut out = BTreeMap::new();
    for (thread, e) in v["threads"].as_object().into_iter().flatten() {
        if crate::chat_history::exact_thread(thread).is_none() { continue; }
        let name = e["name"].as_str().and_then(|n| clean(n, NAME_CHARS));
        let rev = e["rev"].as_u64().unwrap_or(0);
        // `[day, rev]`; a bare day (an older file) was read at the current count.
        let days = e["days"].as_array().into_iter().flatten().filter_map(|d| match d {
            Value::Array(p) => Some((p.first()?.as_u64()?, p.get(1)?.as_u64()?.min(rev))),
            d => Some((d.as_u64()?, rev)),
        }).collect();
        // A withheld mark that does not read as false withholds (unsure: the fallback).
        let held = name.is_some() && e.get("held").is_some_and(|h| h.as_bool() != Some(false));
        out.insert(thread.clone(), Entry { name, held, rev, days });
    }
    Some(out)
}

fn load(path: &Path) -> BTreeMap<String, Entry> {
    load_strict(path).unwrap_or_default()
}

fn save(path: &Path, map: &BTreeMap<String, Entry>) {
    if !persists() { return }
    let threads: serde_json::Map<String, Value> = map.iter().map(|(t, e)| {
        let mut v = json!({"days": e.days.iter().map(|(d, r)| [*d, *r]).collect::<Vec<_>>(), "rev": e.rev});
        if let Some(n) = &e.name { v["name"] = n.clone().into(); }
        if e.held { v["held"] = true.into(); }
        (t.clone(), v)
    }).collect();
    let body = match serde_json::to_vec(&json!({"v": 1, "threads": threads})) { Ok(b) => b, Err(_) => return };
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let written = (|| -> std::io::Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new().create(true).write(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(&body)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        eprintln!("chat: worker names not kept: {e}");
    } else {
        day_parts_evict(path);
    }
}

/// Drops entries past the year and the oldest past `MAX_THREADS`.
fn prune(map: &mut BTreeMap<String, Entry>, now_day: u64) {
    let floor = now_day.saturating_sub(KEEP_DAYS_MS);
    for e in map.values_mut() { e.days.retain(|d, _| *d >= floor); }
    map.retain(|_, e| !e.days.is_empty());
    if map.len() > MAX_THREADS {
        let mut by_age: Vec<(u64, String)> = map.iter().map(|(t, e)| (e.days.keys().next_back().copied().unwrap_or(0), t.clone())).collect();
        by_age.sort();
        for (_, t) in by_age.into_iter().take(map.len() - MAX_THREADS) { map.remove(&t); }
    }
}

/// The name a direct worker's row on the day starting `day` shows: the notch's public name for its thread now; for a
/// closed job the one kept when the notch proved it; else `UNNAMED`. Private or unreadable proof shows `UNNAMED`
/// whatever was kept. With a data folder the answer and the day are kept (written only when they changed).
#[cfg(test)]
pub(crate) fn resolve(data: Option<&Path>, thread: &str, day: u64) -> String {
    resolve_many(data, &[(thread, day)]).remove(&(thread, day)).unwrap_or_else(|| UNNAMED.to_owned())
}

/// Batched `resolve`: resolves every `(thread, day)` pair with one `notch_many` lookup, one store lock and at most one
/// prune + atomic save.
pub(crate) fn resolve_many<'a>(data: Option<&Path>, requests: &[(&'a str, u64)]) -> HashMap<(&'a str, u64), String> {
    if requests.is_empty() { return HashMap::new(); }
    let mut unique: Vec<String> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for &(thread, _) in requests {
        if seen.insert(thread) { unique.push(thread.to_owned()); }
    }
    let proofs = notch_many(&unique);
    let Some(data) = data else {
        return requests.iter().map(|&(thread, day)| {
            let name = match proofs.get(thread) {
                Some(NotchProof::Public(n)) => n.clone(),
                _ => UNNAMED.to_owned(),
            };
            ((thread, day), name)
        }).collect();
    };
    let path = path_of(data);
    let mut stores = STORES.lock().unwrap_or_else(|e| e.into_inner());
    let map = stores.get_or_insert_with(HashMap::new).entry(path.clone()).or_insert_with(|| load(&path));
    let mut out: HashMap<(&'a str, u64), String> = HashMap::with_capacity(requests.len());
    let mut applied: HashSet<&'a str> = HashSet::with_capacity(unique.len());
    let mut dirty = false;
    let mut prune_day: Option<u64> = None;
    for &(thread, day) in requests {
        let before = map.get(thread).cloned();
        let e = map.entry(thread.to_owned()).or_default();
        if applied.insert(thread) {
            let live = proofs.get(thread).cloned().unwrap_or(NotchProof::Unavailable);
            apply(e, live);
        }
        // Read now under the name it shows now: only a later correction moves the day's stamp.
        let rev = e.rev;
        e.days.entry(day).or_insert(rev);
        let name = e.shown().map_or_else(|| UNNAMED.to_owned(), str::to_owned);
        out.insert((thread, day), name);
        if before.as_ref() != map.get(thread) {
            dirty = true;
            prune_day = Some(prune_day.map_or(day, |d| d.max(day)));
        }
    }
    if dirty {
        if let Some(day) = prune_day { prune(map, day); }
        save(&path, map);
    }
    out
}

/// Names again every thread the store keeps whose notch proof moved (the live reader, when the islands' names or
/// privacy moved): a past day's correction or redaction moves its stamp without waiting for that day to be read.
pub(crate) fn refresh(data: &Path) {
    let path = path_of(data);
    let mut stores = STORES.lock().unwrap_or_else(|e| e.into_inner());
    let map = stores.get_or_insert_with(HashMap::new).entry(path.clone()).or_insert_with(|| load(&path));
    let threads: Vec<String> = map.keys().cloned().collect();
    if threads.is_empty() { return; }
    let mut changed = false;
    for (t, p) in notch_many(&threads) {
        if let Some(e) = map.get_mut(&t) { changed |= apply(e, p); }
    }
    if changed { save(&path, map); }
}

const MAX_DAY_PARTS_CACHE: usize = 32;
static DAY_PARTS_CACHE: Mutex<Option<HashMap<PathBuf, (FileMeta, HashMap<u64, String>)>>> = Mutex::new(None);
#[cfg(test)]
thread_local! {
    static DAY_PARTS_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
#[cfg(test)]
pub(crate) fn take_day_parts_reads() -> usize {
    DAY_PARTS_READS.with(|c| c.replace(0))
}
fn day_parts_evict(path: &Path) {
    let mut guard = DAY_PARTS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(m) = guard.as_mut() { m.remove(path); }
}
fn compute_day_parts(map: &BTreeMap<String, Entry>) -> HashMap<u64, String> {
    let mut by_day: BTreeMap<u64, Vec<(&str, u64, &str)>> = BTreeMap::new();
    for (t, e) in map {
        for (d, read_at) in &e.days {
            if e.rev > *read_at { by_day.entry(*d).or_default().push((t.as_str(), e.rev, e.shown().unwrap_or(""))); }
        }
    }
    by_day.into_iter().map(|(d, mut v)| {
        v.sort();
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for (t, r, n) in v {
            for b in t.bytes().chain([0]).chain(r.to_le_bytes()).chain(n.bytes()).chain([1]) { h ^= b as u64; h = h.wrapping_mul(0x0100_0000_01b3); }
        }
        (d, format!("n{h:016x}"))
    }).collect()
}

/// History v1's part of the stamp of each day (`chat_sync::source::stamps`): a hash of the threads whose rows on it were
/// read before their name shown was corrected or redacted, with their count and the name they show now (none when
/// erased or withheld). A day with none has no part, so a cold read, which adds a day at the count it shows, moves no
/// stamp. Validated against the file's metadata on disk (another process may have written it); it holds no words of
/// the conversation.
pub(crate) fn day_parts(data: &Path) -> HashMap<u64, String> {
    if !persists() { return HashMap::new(); }
    let path = path_of(data);
    let Ok(before) = file_meta(&path) else {
        day_parts_evict(&path);
        return HashMap::new();
    };
    {
        let guard = DAY_PARTS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((stamp, parts)) = guard.as_ref().and_then(|m| m.get(&path)) {
            if *stamp == before {
                return parts.clone();
            }
        }
    }
    #[cfg(test)]
    DAY_PARTS_READS.with(|c| c.set(c.get() + 1));
    let Some(map) = load_strict(&path) else {
        day_parts_evict(&path);
        return HashMap::new();
    };
    let parts = compute_day_parts(&map);
    if file_meta(&path).ok() == Some(before) {
        let mut guard = DAY_PARTS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let cache = guard.get_or_insert_with(HashMap::new);
        if cache.len() >= MAX_DAY_PARTS_CACHE && !cache.contains_key(&path) { cache.clear(); }
        cache.insert(path, (before, parts.clone()));
    } else {
        day_parts_evict(&path);
    }
    parts
}

/// Day length bound: a local day is at most 25 hours (a zone change).
const DAY_REACH_MS: u64 = 25 * 3_600_000;

/// A Forget of wall `[from_ms, to_ms)` (`chat_sync::forget`): every day it may touch is dropped from every thread, and a
/// thread left with no day goes with its name. A day still holding a worker's row is added again when it is read next
/// (a cold read: no stamp moves). Dropping more than the Forget removed is safe; keeping less never names a row.
/// Called by History v1's Forget (`chat_sync::forget`) in Heimdall T3, and by `forget::chat_part` in every other
/// edition, where the store is this process's alone.
pub(crate) fn forget_window(data: &Path, from_ms: u64, to_ms: u64) {
    let path = path_of(data);
    let mut stores = STORES.lock().unwrap_or_else(|e| e.into_inner());
    // Kept on disk: from the file (another process may have written it), not this process's copy. In memory only:
    // this process's copy is the whole store.
    let mut map = if persists() { load(&path) }
        else { stores.as_mut().and_then(|m| m.remove(&path)).unwrap_or_default() };
    let before = map.clone();
    for e in map.values_mut() { e.days.retain(|d, _| !(*d < to_ms && d.saturating_add(DAY_REACH_MS) > from_ms)); }
    map.retain(|_, e| !e.days.is_empty());
    if map != before { save(&path, &map); }
    stores.get_or_insert_with(HashMap::new).insert(path, map);
}

/// Tests: forgets what this process holds for `data` (as a new process would start).
#[cfg(test)]
pub(crate) fn forget_cache(data: &Path) {
    let path = path_of(data);
    if let Some(m) = STORES.lock().unwrap_or_else(|e| e.into_inner()).as_mut() { m.remove(&path); }
    day_parts_evict(&path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_one_line_within_the_phones_limit() {
        assert_eq!(clean("  Mail\t sync\n", NAME_CHARS).as_deref(), Some("Mail sync"));
        assert_eq!(clean("Training · Jarvis & mmBERT", NAME_CHARS).as_deref(), Some("Training · Jarvis & mmBERT"));
        assert_eq!(clean("\u{200B}\u{7}", NAME_CHARS), None);
        let long = clean(&"word ".repeat(30), NAME_CHARS).unwrap();
        assert!(long.chars().count() <= NAME_CHARS && long.ends_with('…'), "{long}");
        assert_eq!(clean(&"x".repeat(48), NAME_CHARS).unwrap().chars().count(), 48);
    }

    #[test]
    fn the_notch_name_wins_is_kept_and_a_correction_moves_its_days_alone() {
        let d = tempfile::tempdir().unwrap();
        let (day1, day2, day3) = (1_000 * 86_400_000u64, 1_001 * 86_400_000u64, 1_002 * 86_400_000u64);
        assert_eq!(resolve(Some(d.path()), "mcp:a", day1), UNNAMED, "no island yet: the fallback");
        set_notch("mcp:a", Some("Mail sync"));
        // The name appears for the first time: a correction of the day already read unnamed.
        assert_eq!(resolve(Some(d.path()), "mcp:a", day2), "Mail sync");
        assert_eq!(resolve(None, "mcp:a", day2), "Mail sync", "no store: the notch alone");
        set_notch("mcp:b", Some("Office page"));
        assert_eq!(resolve(Some(d.path()), "mcp:b", day3), "Office page");
        let before = day_parts(d.path());
        assert!(before.contains_key(&day1) && !before.contains_key(&day2) && !before.contains_key(&day3), "cold reads add no part: {before:?}");
        // The island left: the kept name stays, also after a restart.
        set_notch("mcp:a", None);
        forget_cache(d.path());
        assert_eq!(resolve(Some(d.path()), "mcp:a", day1), "Mail sync", "the first day's row is named now");
        assert_eq!(day_parts(d.path()), before, "nothing changed: no stamp moves");
        // A corrected name: the thread's two days move, the other thread's day does not.
        set_notch("mcp:a", Some("Mail cleanup"));
        assert_eq!(resolve(Some(d.path()), "mcp:a", day2), "Mail cleanup");
        let after = day_parts(d.path());
        assert_ne!(after[&day1], before[&day1]);
        assert!(after.contains_key(&day2));
        assert!(!after.contains_key(&day3));
        assert_eq!(resolve(Some(d.path()), "mcp:a", day2), "Mail cleanup");
        assert_eq!(day_parts(d.path()), after, "read again: no stamp moves");
        let file = std::fs::read_to_string(d.path().join(FILE)).unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(d.path().join(FILE)).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(file.contains("Mail cleanup") && !file.contains("Mail sync"), "{file}");
        // Renamed on the notch while no row of it is read: the refresh corrects the kept name and its days move.
        set_notch("mcp:b", Some("Office site"));
        refresh(d.path());
        let refreshed = day_parts(d.path());
        assert!(refreshed.contains_key(&day3));
        assert_eq!((refreshed[&day1].clone(), refreshed[&day2].clone()), (after[&day1].clone(), after[&day2].clone()));
        forget_cache(d.path());
        set_notch("mcp:b", None);
        assert_eq!(resolve(Some(d.path()), "mcp:b", day3), "Office site", "kept across a restart");
        set_notch("mcp:a", None);
    }

    /// names1215: a name proved public and kept is never shown once the notch proves the thread private (hidden,
    /// nested, ambiguous…): it is erased, the day's stamp moves (same row ids, now `UNNAMED`), and a later closed job
    /// does not bring it back. Only a new public proof names it again.
    #[test]
    fn private_proof_erases_a_kept_name_and_moves_its_days() {
        let d = tempfile::tempdir().unwrap();
        let (day1, day2) = (2_000 * 86_400_000u64, 2_001 * 86_400_000u64);
        set_notch("mcp:p", Some("Secret sweep"));
        assert_eq!(resolve(Some(d.path()), "mcp:p", day1), "Secret sweep");
        assert_eq!(resolve(Some(d.path()), "mcp:p", day2), "Secret sweep");
        let cold = day_parts(d.path());
        assert!(cold.is_empty(), "{cold:?}");
        // Hidden on the notch: the refresh redacts every day it sits on.
        set_proof("mcp:p", NotchProof::Private);
        refresh(d.path());
        let redacted = day_parts(d.path());
        assert!(redacted.contains_key(&day1) && redacted.contains_key(&day2));
        assert!(!std::fs::read_to_string(d.path().join(FILE)).unwrap().contains("Secret"), "erased from the store");
        assert_eq!(resolve(Some(d.path()), "mcp:p", day1), UNNAMED);
        assert_eq!(day_parts(d.path()), redacted, "read again: settled");
        // The island leaves (the job closed): still unnamed, after a restart too.
        set_notch("mcp:p", None);
        forget_cache(d.path());
        refresh(d.path());
        assert_eq!(resolve(Some(d.path()), "mcp:p", day2), UNNAMED);
        assert_eq!(day_parts(d.path()), redacted);
        // Through `resolve` alone (no refresh): private proof at read time erases too.
        set_notch("mcp:q", Some("Mail sync"));
        assert_eq!(resolve(Some(d.path()), "mcp:q", day1), "Mail sync");
        set_proof("mcp:q", NotchProof::Private);
        assert_eq!(resolve(Some(d.path()), "mcp:q", day1), UNNAMED);
        assert_ne!(day_parts(d.path())[&day1], redacted[&day1], "the day moves");
        assert_eq!(resolve(None, "mcp:q", day1), UNNAMED, "no store: private is unnamed");
        // A cleaned public name that is empty is private.
        set_notch("mcp:q", Some("\u{200B}"));
        assert_eq!(resolve(Some(d.path()), "mcp:q", day1), UNNAMED);
        // Public again: named again, the day moves again.
        let before = day_parts(d.path());
        set_notch("mcp:q", Some("Mail sync"));
        assert_eq!(resolve(Some(d.path()), "mcp:q", day1), "Mail sync");
        assert_ne!(day_parts(d.path())[&day1], before[&day1]);
        set_notch("mcp:p", None);
        set_notch("mcp:q", None);
    }

    /// names1215: proof that cannot be read now (the island's file gone while still bound, a binding not verified yet,
    /// no islands host) withholds a kept name without erasing it; the closed job shows it again.
    #[test]
    fn unavailable_proof_withholds_a_kept_name_until_the_job_is_closed() {
        let d = tempfile::tempdir().unwrap();
        let day = 3_000 * 86_400_000u64;
        set_notch("mcp:u", Some("Cache sweep"));
        assert_eq!(resolve(Some(d.path()), "mcp:u", day), "Cache sweep");
        set_proof("mcp:u", NotchProof::Unavailable);
        refresh(d.path());
        let held = day_parts(d.path());
        assert!(held.contains_key(&day), "withheld: the day moves");
        assert_eq!(resolve(Some(d.path()), "mcp:u", day), UNNAMED);
        assert_eq!(resolve(None, "mcp:u", day), UNNAMED);
        forget_cache(d.path());
        assert_eq!(resolve(Some(d.path()), "mcp:u", day), UNNAMED, "withheld across a restart");
        assert!(std::fs::read_to_string(d.path().join(FILE)).unwrap().contains("\"held\":true"));
        set_notch("mcp:u", None);
        assert_eq!(resolve(Some(d.path()), "mcp:u", day), "Cache sweep", "the job closed: the kept public name");
        assert_ne!(day_parts(d.path())[&day], held[&day]);
        // A withheld mark the file does not read as false withholds.
        std::fs::write(d.path().join(FILE), r#"{"v":1,"threads":{"mcp:u":{"name":"Cache sweep","held":"yes","days":[[259200000000,0]],"rev":1}}}"#).unwrap();
        forget_cache(d.path());
        set_proof("mcp:u", NotchProof::Unavailable);
        assert_eq!(resolve(Some(d.path()), "mcp:u", day), UNNAMED);
        set_notch("mcp:u", None);
    }

    /// names1215: a Forget drops the days it touched (a thread left with none goes with its name); a day read again
    /// afterwards comes back cold, moving no stamp.
    #[test]
    fn a_forget_drops_the_days_it_touched() {
        let d = tempfile::tempdir().unwrap();
        let (day1, day2) = (4_000 * 86_400_000u64, 4_001 * 86_400_000u64);
        set_notch("mcp:f", Some("First name"));
        resolve(Some(d.path()), "mcp:f", day1);
        resolve(Some(d.path()), "mcp:f", day2);
        set_notch("mcp:g", Some("Other job"));
        resolve(Some(d.path()), "mcp:g", day1);
        set_notch("mcp:f", Some("Second name"));
        refresh(d.path());
        assert!(day_parts(d.path()).contains_key(&day1) && day_parts(d.path()).contains_key(&day2));
        forget_window(d.path(), day1 + 3_600_000, day1 + 7_200_000);
        let parts = day_parts(d.path());
        assert!(!parts.contains_key(&day1) && parts.contains_key(&day2), "{parts:?}");
        let file = std::fs::read_to_string(d.path().join(FILE)).unwrap();
        assert!(!file.contains("mcp:g") && !file.contains("Other job"), "a thread with no day left goes: {file}");
        assert_eq!(resolve(Some(d.path()), "mcp:f", day1), "Second name");
        assert_eq!(day_parts(d.path()), parts, "read again after the Forget: cold, no stamp moves");
        forget_window(d.path(), 0, u64::MAX);
        assert!(day_parts(d.path()).is_empty());
        assert!(!std::fs::read_to_string(d.path().join(FILE)).unwrap().contains("mcp:"));
        set_notch("mcp:f", None);
        set_notch("mcp:g", None);
    }

    /// names1215: History v1's Forget (`chat_sync::forget`, and a noted one finished at the start) scrubs the name
    /// store's days, with no ledger too. `chat_sync` exists only in Heimdall T3.
    #[cfg(feature = "t3native")]
    #[test]
    fn a_chat_forget_scrubs_the_name_store() {
        let d = tempfile::tempdir().unwrap();
        let (day1, day2) = (5_000 * 86_400_000u64, 5_001 * 86_400_000u64);
        set_notch("mcp:h", Some("Job"));
        resolve(Some(d.path()), "mcp:h", day1);
        set_notch("mcp:i", Some("Other"));
        resolve(Some(d.path()), "mcp:i", day2);
        let ns = |ms: u64| ms * 1_000_000;
        crate::chat_sync::forget(d.path(), ns(day1 + 60_000), ns(day1 + 120_000), None).unwrap();
        let file = std::fs::read_to_string(d.path().join(FILE)).unwrap();
        assert!(!file.contains("mcp:h") && file.contains("mcp:i"), "{file}");
        let notes = d.path().join("chat-sync").join("forgets");
        std::fs::create_dir_all(&notes).unwrap();
        std::fs::write(notes.join("1.json"), json!({"start_wall_ns": ns(day2 + 60_000), "end_wall_ns": ns(day2 + 120_000)}).to_string()).unwrap();
        let _ = crate::chat_sync::resume_forgets(d.path());
        assert!(!std::fs::read_to_string(d.path().join(FILE)).unwrap().contains("mcp:i"));
        set_notch("mcp:h", None);
        set_notch("mcp:i", None);
    }

    /// names1215 (review 15 Dec): an edition without History v1 keeps the store in memory only: nothing is read from or
    /// written to the data folder, a closed job keeps its name in this process, and a Forget's window drops its days
    /// (a thread left with none goes with its name) without touching any other thread.
    #[test]
    fn without_history_v1_the_store_stays_in_memory_and_a_forget_scrubs_it() {
        set_persists(false);
        let d = tempfile::tempdir().unwrap();
        let (day1, day2) = (6_000 * 86_400_000u64, 6_001 * 86_400_000u64);
        // A file another edition left is never read.
        std::fs::write(d.path().join(FILE), r#"{"v":1,"threads":{"mcp:m":{"name":"Old file name","days":[[518400000000,0]],"rev":0}}}"#).unwrap();
        set_notch("mcp:m", Some("Memory job"));
        assert_eq!(resolve(Some(d.path()), "mcp:m", day1), "Memory job");
        set_notch("mcp:n", Some("Other job"));
        assert_eq!(resolve(Some(d.path()), "mcp:n", day2), "Other job");
        set_notch("mcp:m", None);
        set_notch("mcp:n", None);
        assert_eq!(resolve(Some(d.path()), "mcp:m", day1), "Memory job", "the closed job keeps its name in this process");
        assert!(day_parts(d.path()).is_empty(), "no stamps: History v1 is not here");
        let file = std::fs::read_to_string(d.path().join(FILE)).unwrap();
        assert!(file.contains("Old file name") && !file.contains("Memory job") && !file.contains("mcp:n"), "never written: {file}");
        forget_window(d.path(), day1 + 60_000, day1 + 120_000);
        assert_eq!(resolve(Some(d.path()), "mcp:m", day1), UNNAMED, "forgotten: the name went with its only day");
        assert_eq!(resolve(Some(d.path()), "mcp:n", day2), "Other job", "another day's thread stays");
        forget_window(d.path(), 0, u64::MAX);
        assert_eq!(resolve(Some(d.path()), "mcp:n", day2), UNNAMED);
        assert_eq!(std::fs::read_to_string(d.path().join(FILE)).unwrap(), file, "the file was never touched");
        set_persists(true);
    }

    /// names1215: a store an older build wrote (bare days, no count) loads with its days read at the current count.
    #[test]
    fn an_older_store_loads_cold() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join(FILE), r#"{"v":1,"threads":{"mcp:o":{"name":"Old name","days":[86400000]}," mcp:x":{"name":"Padded","days":[86400000]}}}"#).unwrap();
        assert!(day_parts(d.path()).is_empty());
        assert_eq!(resolve(Some(d.path()), "mcp:o", 86_400_000), "Old name");
        assert!(day_parts(d.path()).is_empty());
        assert_eq!(resolve(Some(d.path()), "mcp:o", 2 * 86_400_000), "Old name");
        assert!(!std::fs::read_to_string(d.path().join(FILE)).unwrap().contains("Padded"), "a padded thread id is never kept");
    }

    #[test]
    fn resolve_many_batches_threads_and_preserves_multiday_and_empty_store_cases() {
        let d = tempfile::tempdir().unwrap();
        let (day1, day2) = (8_000 * 86_400_000u64, 8_001 * 86_400_000u64);
        let _ = take_notch_calls();
        // Empty store refresh does not probe islands at all.
        refresh(d.path());
        assert_eq!(take_notch_calls(), (0, 0));
        assert!(resolve_many(Some(d.path()), &[]).is_empty());
        assert_eq!(take_notch_calls(), (0, 0));

        set_notch("mcp:ba", Some("Alpha"));
        set_notch("mcp:bb", Some("Beta"));
        set_proof("mcp:bp", NotchProof::Private);
        let got = resolve_many(
            Some(d.path()),
            &[("mcp:ba", day1), ("mcp:bb", day1), ("mcp:ba", day2), ("mcp:bp", day1), ("mcp:bb", day1)],
        );
        assert_eq!(take_notch_calls(), (1, 3), "one batched notch_many call for 3 unique threads across 5 pairs");
        assert_eq!(got.get(&("mcp:ba", day1)).map(String::as_str), Some("Alpha"));
        assert_eq!(got.get(&("mcp:ba", day2)).map(String::as_str), Some("Alpha"));
        assert_eq!(got.get(&("mcp:bb", day1)).map(String::as_str), Some("Beta"));
        assert_eq!(got.get(&("mcp:bp", day1)).map(String::as_str), Some(UNNAMED));
        // Cold reads on both days add no stamp part.
        assert!(day_parts(d.path()).is_empty());

        // Rename Alpha -> Alpha Two: moves both day1 and day2 in one batched resolve_many.
        set_notch("mcp:ba", Some("Alpha Two"));
        let renamed = resolve_many(Some(d.path()), &[("mcp:ba", day1), ("mcp:ba", day2), ("mcp:bb", day1)]);
        assert_eq!(take_notch_calls(), (1, 2));
        assert_eq!(renamed.get(&("mcp:ba", day1)).map(String::as_str), Some("Alpha Two"));
        assert_eq!(renamed.get(&("mcp:ba", day2)).map(String::as_str), Some("Alpha Two"));
        let parts = day_parts(d.path());
        assert!(parts.contains_key(&day1) && parts.contains_key(&day2), "{parts:?}");

        // Without a store (`data == None`), resolve_many still batches and returns exact proofs.
        let mem = resolve_many(None, &[("mcp:ba", day1), ("mcp:bp", day1), ("mcp:missing", day1)]);
        assert_eq!(take_notch_calls(), (1, 3));
        assert_eq!(mem.get(&("mcp:ba", day1)).map(String::as_str), Some("Alpha Two"));
        assert_eq!(mem.get(&("mcp:bp", day1)).map(String::as_str), Some(UNNAMED));
        assert_eq!(mem.get(&("mcp:missing", day1)).map(String::as_str), Some(UNNAMED));

        set_notch("mcp:ba", None);
        set_notch("mcp:bb", None);
        set_notch("mcp:bp", None);
    }

    #[test]
    fn proof_cache_reuses_unchanged_snapshot_and_invalidates_on_any_disk_or_binding_change() {
        use std::cell::Cell;
        let d = tempfile::tempdir().unwrap();
        let root = crate::islands::files::Root(d.path().join("FloatingIslands"));
        let b = crate::islands::binding::Bindings::load(None);
        let cache: Mutex<Option<ProofCache>> = Mutex::new(None);
        let calls = Cell::new(0usize);
        let query = |threads: &[&str]| {
            let owned: Vec<String> = threads.iter().map(|t| (*t).to_owned()).collect();
            proofs_cached_with(&cache, &root, &b, &owned, |missing| {
                calls.set(calls.get() + 1);
                crate::islands::names::public_proofs(&root, &b, missing)
            })
        };

        // Empty / whitespace threads never trigger public_proofs.
        assert!(query(&["", "   "]).is_empty());
        assert_eq!(calls.get(), 0);

        // Missing islands/ dir caches Absent, then invalidates immediately once dir + file appear.
        assert_eq!(query(&["mcp:c1"]).get("mcp:c1"), Some(&NotchProof::Absent));
        assert_eq!(calls.get(), 1);
        assert_eq!(query(&["mcp:c1"]).get("mcp:c1"), Some(&NotchProof::Absent));
        assert_eq!(calls.get(), 1, "unchanged missing dir hits cache");

        let put = |id: &str, v: Value| root.put(id, v.as_object().unwrap()).unwrap();
        put("task-c1", json!({"title": "Cache job", "state": "running", "thread": {"id": "mcp:c1"}}));
        b.bind("task-c1", "mcp:c1");
        b.set_direct("task-c1", true);

        let first = query(&["mcp:c1", "mcp:c2"]);
        assert_eq!(first.get("mcp:c1"), Some(&NotchProof::Public("Cache job".into())));
        assert_eq!(first.get("mcp:c2"), Some(&NotchProof::Absent));
        assert_eq!(calls.get(), 2, "new file + binding invalidated cache");

        // Repeat query (and non-proof binding change `set_run`) hits cache with 0 disk reads.
        b.set_run("task-c1", "run-99");
        let second = query(&["mcp:c1", "mcp:c2"]);
        assert_eq!(second, first);
        assert_eq!(calls.get(), 2, "unchanged snapshot + set_run hits cache");

        // Adding a new thread fetches only the missing thread once, then caches it too.
        let third = query(&["mcp:c1", "mcp:c3", " mcp:c1"]);
        assert_eq!(calls.get(), 3);
        assert_eq!(third.get("mcp:c1"), Some(&NotchProof::Public("Cache job".into())));
        assert_eq!(third.get("mcp:c3"), Some(&NotchProof::Absent));
        assert_eq!(third.get(" mcp:c1"), Some(&NotchProof::Private), "padded thread stays Private");
        assert_eq!(query(&["mcp:c1", "mcp:c3", " mcp:c1"]), third);
        assert_eq!(calls.get(), 3, "merged missing threads stay cached");

        // Privacy / binding changes invalidate immediately with zero staleness.
        put("task-c1", json!({"hidden": true}));
        assert_eq!(query(&["mcp:c1"]).get("mcp:c1"), Some(&NotchProof::Private));
        assert_eq!(calls.get(), 4);

        put("task-c1", json!({"hidden": null, "title": "Renamed job"}));
        assert_eq!(query(&["mcp:c1"]).get("mcp:c1"), Some(&NotchProof::Public("Renamed job".into())));
        assert_eq!(calls.get(), 5);

        b.set_direct("task-c1", false);
        assert_eq!(query(&["mcp:c1"]).get("mcp:c1"), Some(&NotchProof::Private));
        assert_eq!(calls.get(), 6);

        b.set_direct("task-c1", true);
        assert_eq!(query(&["mcp:c1"]).get("mcp:c1"), Some(&NotchProof::Public("Renamed job".into())));
        assert_eq!(calls.get(), 7);

        // File removal invalidates immediately.
        root.remove("task-c1").unwrap();
        assert_eq!(query(&["mcp:c1"]).get("mcp:c1"), Some(&NotchProof::Unavailable));
        assert_eq!(calls.get(), 8);

        // Binding removal invalidates immediately.
        b.unbind("task-c1");
        assert_eq!(query(&["mcp:c1"]).get("mcp:c1"), Some(&NotchProof::Absent));
        assert_eq!(calls.get(), 9);

        // A snapshot change during `fetch` (torn read) is returned to the caller but never cached.
        put("task-c1", json!({"title": "Torn job", "state": "running", "thread": {"id": "mcp:c1"}}));
        b.bind("task-c1", "mcp:c1");
        b.set_direct("task-c1", true);
        let torn = proofs_cached_with(&cache, &root, &b, &["mcp:c1".to_owned()], |missing| {
            calls.set(calls.get() + 1);
            let res = crate::islands::names::public_proofs(&root, &b, missing);
            b.set_direct("task-c1", false);
            res
        });
        assert_eq!(torn.get("mcp:c1"), Some(&NotchProof::Public("Torn job".into())));
        assert_eq!(calls.get(), 10);
        // Next query must not see the torn Public proof: it sees the updated Private proof.
        assert_eq!(query(&["mcp:c1"]).get("mcp:c1"), Some(&NotchProof::Private));
        assert_eq!(calls.get(), 11);
    }

    #[test]
    fn proof_cache_never_reuses_incomplete_snapshots_transient_unavailable_or_stale_partial_hits() {
        use std::cell::Cell;
        use std::os::unix::fs::PermissionsExt;

        struct RestoreMode(PathBuf);
        impl Drop for RestoreMode {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
            }
        }

        let d = tempfile::tempdir().unwrap();
        let root = crate::islands::files::Root(d.path().join("FloatingIslands"));
        let b = crate::islands::binding::Bindings::load(None);
        let cache: Mutex<Option<ProofCache>> = Mutex::new(None);
        let put = |id: &str, v: Value| root.put(id, v.as_object().unwrap()).unwrap();

        // 1. Unlistable parent (0o111, execute-only) with a readable bound file inside:
        //    `dir_sig` must fail closed (`None`), preserve cold `public_proofs`, and never cache across passes.
        put("task-u1", json!({"title": "Exec only job", "state": "running", "thread": {"id": "mcp:u1"}}));
        b.bind("task-u1", "mcp:u1");
        b.set_direct("task-u1", true);
        let islands_dir = root.islands();
        std::fs::set_permissions(&islands_dir, std::fs::Permissions::from_mode(0o111)).unwrap();
        let restore = RestoreMode(islands_dir.clone());
        // Skip only if running as root where 0o111 still permits read_dir.
        if std::fs::read_dir(&islands_dir).is_err() {
            assert_eq!(dir_sig(&root), None, "unlistable dir must fail closed, never look empty/missing");
            let calls = Cell::new(0usize);
            let first = proofs_cached_with(&cache, &root, &b, &["mcp:u1".to_owned()], |missing| {
                calls.set(calls.get() + 1);
                crate::islands::names::public_proofs(&root, &b, missing)
            });
            let cold = crate::islands::names::public_proofs(&root, &b, &["mcp:u1".to_owned()]);
            assert_eq!(first, cold);
            assert_eq!(first.get("mcp:u1"), Some(&NotchProof::Public("Exec only job".into())));
            assert_eq!(calls.get(), 1);
            // Update the readable bound file in-place inside the unlistable parent: next pass must not reuse cache.
            std::fs::write(
                root.file("task-u1"),
                json!({"id": "task-u1", "title": "Exec updated", "state": "running", "thread": {"id": "mcp:u1"}}).to_string(),
            ).unwrap();
            let second = proofs_cached_with(&cache, &root, &b, &["mcp:u1".to_owned()], |missing| {
                calls.set(calls.get() + 1);
                crate::islands::names::public_proofs(&root, &b, missing)
            });
            assert_eq!(calls.get(), 2, "incomplete snapshot is never reused or stored");
            assert_eq!(second.get("mcp:u1"), Some(&NotchProof::Public("Exec updated".into())));
        }
        drop(restore);

        // 2. Partial cache hit where snapshot changes during missing-key fetch:
        //    must discard stale cached Public proof and return fresh Private proof.
        put("task-p1", json!({"title": "Alpha", "state": "running", "thread": {"id": "mcp:p1"}}));
        put("task-p2", json!({"title": "Beta", "state": "running", "thread": {"id": "mcp:p2"}}));
        b.bind("task-p1", "mcp:p1"); b.set_direct("task-p1", true);
        b.bind("task-p2", "mcp:p2"); b.set_direct("task-p2", true);
        let warm = proofs_cached_with(&cache, &root, &b, &["mcp:p1".to_owned()], |missing| {
            crate::islands::names::public_proofs(&root, &b, missing)
        });
        assert_eq!(warm.get("mcp:p1"), Some(&NotchProof::Public("Alpha".into())));

        let fetch_calls = Cell::new(0usize);
        let partial = proofs_cached_with(&cache, &root, &b, &["mcp:p1".to_owned(), "mcp:p2".to_owned()], |missing| {
            let n = fetch_calls.get() + 1;
            fetch_calls.set(n);
            if n == 1 {
                assert_eq!(missing, &["mcp:p2".to_owned()], "first fetch asks only for the missing key");
                // Mutate already-cached `task-p1` to hidden while `mcp:p2` is being fetched.
                put("task-p1", json!({"hidden": true}));
            } else {
                assert_eq!(missing, &["mcp:p1".to_owned(), "mcp:p2".to_owned()], "retry re-fetches full wanted set");
            }
            crate::islands::names::public_proofs(&root, &b, missing)
        });
        assert_eq!(fetch_calls.get(), 2);
        assert_eq!(partial.get("mcp:p1"), Some(&NotchProof::Private), "never serves stale Public after snapshot changed");
        assert_eq!(partial.get("mcp:p2"), Some(&NotchProof::Public("Beta".into())));

        // 3. Transient `NotchProof::Unavailable` is never cached under an unchanged snapshot.
        let attempts = Cell::new(0usize);
        let r1 = proofs_cached_with(&cache, &root, &b, &["mcp:p2".to_owned()], |_| {
            attempts.set(attempts.get() + 1);
            [("mcp:p2".to_owned(), NotchProof::Unavailable)].into_iter().collect()
        });
        assert_eq!(r1.get("mcp:p2"), Some(&NotchProof::Unavailable));
        let r2 = proofs_cached_with(&cache, &root, &b, &["mcp:p2".to_owned()], |missing| {
            attempts.set(attempts.get() + 1);
            crate::islands::names::public_proofs(&root, &b, missing)
        });
        assert_eq!(attempts.get(), 2, "transient Unavailable was not cached");
        assert_eq!(r2.get("mcp:p2"), Some(&NotchProof::Public("Beta".into())));
    }

    #[test]
    fn day_parts_caches_unchanged_file_and_invalidates_on_rewrite_delete_and_corrupt() {
        let d = tempfile::tempdir().unwrap();
        let day1 = 9_000 * 86_400_000u64;
        set_notch("mcp:dp1", Some("Initial"));
        assert_eq!(resolve(Some(d.path()), "mcp:dp1", day1), "Initial");
        set_notch("mcp:dp1", Some("Renamed"));
        assert_eq!(resolve(Some(d.path()), "mcp:dp1", day1), "Renamed");
        let _ = take_day_parts_reads();

        // 100 calls on unchanged file perform exactly 1 disk read (100x fewer than uncached 100 reads).
        let expected = day_parts(d.path());
        assert!(expected.contains_key(&day1));
        for _ in 0..99 {
            assert_eq!(day_parts(d.path()), expected);
        }
        assert_eq!(take_day_parts_reads(), 1);

        // Cross-process rewrite invalidates immediately.
        let path = path_of(d.path());
        std::fs::write(
            &path,
            json!({"v": 1, "threads": {"mcp:dp1": {"name": "External", "days": [[day1, 0]], "rev": 2}}}).to_string(),
        ).unwrap();
        let updated = day_parts(d.path());
        assert_eq!(take_day_parts_reads(), 1);
        assert_ne!(updated, expected);
        assert!(updated.contains_key(&day1));

        // Corrupt JSON returns empty and is never cached, recovering cleanly when restored.
        std::fs::write(&path, "{broken").unwrap();
        assert!(day_parts(d.path()).is_empty());
        assert_eq!(take_day_parts_reads(), 1);
        assert!(day_parts(d.path()).is_empty());
        assert_eq!(take_day_parts_reads(), 1);
        std::fs::write(
            &path,
            json!({"v": 1, "threads": {"mcp:dp1": {"name": "Restored", "days": [[day1, 0]], "rev": 3}}}).to_string(),
        ).unwrap();
        let restored = day_parts(d.path());
        assert_eq!(take_day_parts_reads(), 1);
        assert!(restored.contains_key(&day1));
        assert_eq!(day_parts(d.path()), restored);
        assert_eq!(take_day_parts_reads(), 0);

        // Deletion returns empty with 0 disk reads.
        std::fs::remove_file(&path).unwrap();
        assert!(day_parts(d.path()).is_empty());
        assert_eq!(take_day_parts_reads(), 0);
        set_notch("mcp:dp1", None);
    }
}
