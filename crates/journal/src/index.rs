//! Incremental reading of the day files (bug notes 2026-12-07T22-26-50 item 1 and 2026-12-07T22-28-34): every query
//! used to parse each day file in its range whole (today's and yesterday's, 26 MB, on every new line). Now each day
//! file has a small in-process index, one entry per readable line (byte offset, length, time, kind, key, thread), kept
//! from a remembered byte offset: a query reads only the bytes appended since the last one, filters the index, and
//! parses only the lines it returns. The output is the same as the whole read's ([`query_whole`], kept for the
//! equivalence tests and the benchmark), line for line:
//!
//! - A line is indexed only once it is complete (ends in `\n`) and parses as a [`Record`] (the whole read skips any
//!   other); the unterminated end of a file being written is parsed at each query, as the whole read did.
//! - A file replaced (another inode: a forget's or a salvage's rename), shortened, or changed before the remembered
//!   offset (the fingerprint of its last indexed bytes no longer matches) is indexed again from the start.
//! - The index of a day nobody read lately is dropped (at most [`KEEP_DAYS`] are kept) and rebuilt when read again.

use crate::{Kind, Query, Record};
use anyhow::Result;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Day indexes kept at once (a tail of many days touches more; they are rebuilt when read again).
const KEEP_DAYS: usize = 16;
/// Bytes before the remembered offset checked on each look (a file rewritten in place under the same name).
const FINGERPRINT: u64 = 256;

/// One readable line of a day file.
struct Line {
    off: u64,
    len: u32,
    t: u64,
    kind: Kind,
    key: Box<str>,
    thread: Option<Box<str>>,
}

struct DayIndex {
    dev: u64,
    ino: u64,
    mtime: (i64, i64),
    /// Bytes indexed: through the last `\n` seen.
    scanned: u64,
    /// A hash of the `FINGERPRINT` bytes before `scanned`.
    print: u64,
    lines: Vec<Line>,
    /// `prefix_max[i]`: the newest time among `lines[..=i]` (times are almost, not strictly, in file order): a `from`
    /// bound starts at the first line whose prefix reaches it.
    prefix_max: Vec<u64>,
    used: u64,
}

#[derive(Default)]
struct Index {
    days: HashMap<PathBuf, DayIndex>,
    tick: u64,
}

static INDEX: Mutex<Option<Index>> = Mutex::new(None);

/// Where a selected record is: an indexed line of one of the query's open files, or the unterminated end parsed now.
enum Loc {
    Line { file: usize, off: u64, len: u32 },
    Tail(Box<Record>),
}

/// A record's place in the query, with what `Query::matches`, the key dedup and the time sort need.
struct Hit {
    t: u64,
    key: Box<str>,
    loc: Loc,
}

fn hit(q: &Query, t: u64, kind: &Kind, thread: Option<&str>) -> bool {
    q.from.is_none_or(|f| t >= f)
        && q.to.is_none_or(|e| t < e)
        && (q.threads.is_empty() || thread.is_some_and(|th| q.threads.iter().any(|x| x == th)))
        && (q.kinds.is_empty() || q.kinds.contains(kind))
}

fn hash(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

fn read_at(file: &File, off: u64, len: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; len];
    let mut done = 0;
    while done < len {
        let n = file.read_at(&mut buf[done..], off + done as u64)?;
        if n == 0 {
            break;
        }
        done += n;
    }
    buf.truncate(done);
    Ok(buf)
}

fn fingerprint(file: &File, scanned: u64) -> std::io::Result<u64> {
    let start = scanned.saturating_sub(FINGERPRINT);
    Ok(hash(&read_at(file, start, (scanned - start) as usize)?))
}

impl DayIndex {
    fn new(meta: &std::fs::Metadata) -> DayIndex {
        DayIndex { dev: meta.dev(), ino: meta.ino(), mtime: (0, 0), scanned: 0, print: hash(&[]), lines: Vec::new(), prefix_max: Vec::new(), used: 0 }
    }

    /// Indexes the complete lines of `bytes` (read at `base`, starting on a line boundary) and returns the length of
    /// the complete part.
    fn add(&mut self, base: u64, bytes: &[u8]) -> usize {
        let complete = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        let mut off = 0usize;
        for line in bytes[..complete].split_inclusive(|b| *b == b'\n') {
            let body = &line[..line.len() - 1];
            let at = base + off as u64;
            off += line.len();
            if body.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            // The whole record, as the whole read parses it: a line it would skip is never indexed.
            let Ok(r) = serde_json::from_slice::<Record>(body) else { continue };
            let max = self.prefix_max.last().copied().unwrap_or(0).max(r.t);
            self.lines.push(Line { off: at, len: body.len() as u32, t: r.t, kind: r.kind, key: r.key.into_boxed_str(), thread: r.thread.map(String::into_boxed_str) });
            self.prefix_max.push(max);
        }
        complete
    }

    /// Brings the index up to the file's current length (`len`, from the open handle's metadata) and returns the
    /// unterminated end, if any.
    fn update(&mut self, file: &File, meta: &std::fs::Metadata) -> Result<Vec<u8>> {
        let len = meta.len();
        let mtime = (meta.mtime(), meta.mtime_nsec());
        let same = meta.dev() == self.dev && meta.ino() == self.ino && len >= self.scanned;
        // Changed before the remembered offset (rewritten in place): index again from the start.
        let rewritten = same && self.scanned > 0 && (len > self.scanned || mtime != self.mtime) && fingerprint(file, self.scanned)? != self.print;
        if !same || rewritten {
            *self = DayIndex::new(meta);
        }
        self.mtime = mtime;
        if len == self.scanned {
            return Ok(Vec::new());
        }
        let bytes = read_at(file, self.scanned, (len - self.scanned) as usize)?;
        let complete = self.add(self.scanned, &bytes);
        if complete > 0 {
            self.scanned += complete as u64;
            self.print = fingerprint(file, self.scanned)?;
        }
        Ok(bytes[complete..].to_vec())
    }

    /// The index of the first line that can be at or after `from`.
    fn first_from(&self, from: Option<u64>) -> usize {
        match from {
            Some(f) => self.prefix_max.partition_point(|m| *m < f),
            None => 0,
        }
    }
}

/// One day's hits for `q`, in file order (the unterminated end last), with the file opened for them (`None` when the
/// day has no file). The index lock is held only here.
fn day_hits(path: &Path, q: &Query, files: &mut Vec<File>) -> Result<Vec<Hit>> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Some(ix) = INDEX.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                ix.days.remove(path);
            }
            return Ok(Vec::new());
        }
        Err(e) => return Err(e.into()),
    };
    let meta = file.metadata()?;
    let file_ix = files.len();
    let mut out = Vec::new();
    let tail = {
        let mut guard = INDEX.lock().unwrap_or_else(|e| e.into_inner());
        let ix = guard.get_or_insert_with(Index::default);
        ix.tick += 1;
        let tick = ix.tick;
        if !ix.days.contains_key(path) && ix.days.len() >= KEEP_DAYS {
            if let Some(old) = ix.days.iter().min_by_key(|(_, d)| d.used).map(|(p, _)| p.clone()) {
                ix.days.remove(&old);
            }
        }
        let day = ix.days.entry(path.to_path_buf()).or_insert_with(|| DayIndex::new(&meta));
        day.used = tick;
        let tail = match day.update(&file, &meta) {
            Ok(t) => t,
            Err(e) => {
                ix.days.remove(path);
                return Err(e);
            }
        };
        for l in &day.lines[day.first_from(q.from)..] {
            if hit(q, l.t, &l.kind, l.thread.as_deref()) {
                out.push(Hit { t: l.t, key: l.key.clone(), loc: Loc::Line { file: file_ix, off: l.off, len: l.len } });
            }
        }
        tail
    };
    // The end of a file being written, without its `\n` yet: the whole read parsed it as a line too.
    if !tail.iter().all(u8::is_ascii_whitespace) {
        if let Ok(r) = serde_json::from_slice::<Record>(&tail) {
            if hit(q, r.t, &r.kind, r.thread.as_deref()) {
                out.push(Hit { t: r.t, key: r.key.clone().into_boxed_str(), loc: Loc::Tail(Box::new(r)) });
            }
        }
    }
    files.push(file);
    Ok(out)
}

/// The records of `hits`, parsed from their lines (outside the index lock). A line that no longer parses (never, for
/// an append-only file read through the handle the index was brought up to date with) is left out.
fn materialize(hits: Vec<Hit>, files: &[File]) -> Result<Vec<Record>> {
    let mut out = Vec::with_capacity(hits.len());
    for h in hits {
        match h.loc {
            Loc::Tail(r) => out.push(*r),
            Loc::Line { file, off, len } => {
                let bytes = read_at(&files[file], off, len as usize)?;
                if let Ok(r) = serde_json::from_slice::<Record>(&bytes) {
                    out.push(r);
                }
            }
        }
    }
    Ok(out)
}

/// `Journal::query` through the day indexes. Same days, same order, same key dedup, same sort and the same `last`
/// cut as [`query_whole`]; only the selected lines are parsed.
pub(crate) fn query(paths: &[PathBuf], q: &Query) -> Result<Vec<Record>> {
    let mut files = Vec::new();
    let mut seen: HashSet<Box<str>> = HashSet::new();
    if let Some(n) = q.last {
        // Newest days first, until `n` distinct matches are in hand, plus the day before (`query_whole`).
        let mut out: Vec<Hit> = Vec::new();
        let mut extra = 1;
        for p in paths.iter().rev() {
            let hits = day_hits(p, q, &mut files)?;
            out.extend(hits.into_iter().filter(|h| seen.insert(h.key.clone())));
            if out.len() >= n {
                if extra == 0 {
                    break;
                }
                extra -= 1;
            }
        }
        out.sort_by_key(|h| h.t);
        out.drain(..out.len().saturating_sub(n));
        return materialize(out, &files);
    }
    let mut out: Vec<Hit> = Vec::new();
    for p in paths {
        let hits = day_hits(p, q, &mut files)?;
        out.extend(hits.into_iter().filter(|h| seen.insert(h.key.clone())));
    }
    out.sort_by_key(|h| h.t);
    materialize(out, &files)
}

/// How many day indexes this process holds and their lines (the benchmark's memory figure).
pub fn held() -> (usize, usize) {
    INDEX.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or((0, 0), |ix| (ix.days.len(), ix.days.values().map(|d| d.lines.len()).sum()))
}

/// Drops every day index (the benchmark's cold read; tests).
pub fn clear() {
    *INDEX.lock().unwrap_or_else(|e| e.into_inner()) = None;
}
