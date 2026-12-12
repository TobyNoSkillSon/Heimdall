//! Reading the journal: day files by time range, newest-first scans for tails, per-thread views. Unreadable lines (a
//! line torn by a power loss) are counted and skipped, never fatal.

use crate::{JournalRead, Query, Record};
use anyhow::Result;
use chrono::{Datelike, Local, NaiveDate, TimeZone};
use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

/// A read-only view of `<data>/journal`.
#[derive(Clone)]
pub struct Journal {
    root: PathBuf,
}

/// One day file read whole.
pub struct Day {
    pub date: NaiveDate,
    /// Records in file order.
    pub records: Vec<Record>,
    /// Lines that did not parse (a torn last line after a power loss).
    pub unreadable: usize,
    /// Those lines' bytes, kept so a rewrite (salvage) never drops them.
    pub unreadable_lines: Vec<Vec<u8>>,
    pub bytes: u64,
}

impl Journal {
    /// The journal of the data folder `data_dir` (`<data_dir>/journal`).
    pub fn open(data_dir: &Path) -> Journal {
        Journal { root: data_dir.join("journal") }
    }
    /// The journal whose root folder is `root` itself.
    pub fn at(root: PathBuf) -> Journal {
        Journal { root }
    }
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Every day with a file, oldest first.
    pub fn days(&self) -> Result<Vec<NaiveDate>> {
        let mut out = Vec::new();
        for y in dirs(&self.root)? {
            for m in dirs(&self.root.join(&y))? {
                let Ok(entries) = std::fs::read_dir(self.root.join(&y).join(&m)) else { continue };
                for e in entries.flatten() {
                    let name = e.file_name().to_string_lossy().into_owned();
                    let Some(d) = name.strip_suffix(".jsonl") else { continue };
                    if let Some(date) = y.parse().ok().zip(m.parse().ok()).zip(d.parse().ok()).and_then(|((y, m), d)| NaiveDate::from_ymd_opt(y, m, d)) {
                        out.push(date);
                    }
                }
            }
        }
        out.sort();
        Ok(out)
    }

    pub fn day(&self, date: NaiveDate) -> Result<Day> {
        read_day(&path_of(&self.root, date), date)
    }
}

impl Journal {
    /// The day files a query reads, oldest first: a day file holds the local dates of the zone the Mac was in when it
    /// was written, so one day either side of the range is read too, and `Query::matches` keeps the exact bounds.
    fn query_days(&self, q: &Query) -> Result<Vec<NaiveDate>> {
        let from_day = q.from.map(|t| local_date(t).pred_opt().unwrap_or(NaiveDate::MIN));
        let to_day = q.to.map(|t| local_date(t.saturating_sub(1)).succ_opt().unwrap_or(NaiveDate::MAX));
        Ok(self.days()?.into_iter().filter(|d| from_day.is_none_or(|f| *d >= f) && to_day.is_none_or(|t| *d <= t)).collect())
    }

    /// The query as it was before the day indexes (bug note 2026-12-07T22-26-50): every day file in range parsed
    /// whole. Kept as the reference the indexed query is tested against, and for the benchmark.
    pub fn query_whole(&self, q: &Query) -> Result<Vec<Record>> {
        let mut days = self.query_days(q)?;
        let mut seen = HashSet::new();
        if let Some(n) = q.last {
            // Newest days first, until `n` distinct matches are in hand, plus the day before (a zone change can put
            // newer records in an older file).
            days.reverse();
            let mut out: Vec<Record> = Vec::new();
            let mut extra = 1;
            for d in days {
                let mut rs: Vec<Record> = self.day(d)?.records.into_iter().filter(|r| q.matches(r) && seen.insert(r.key.clone())).collect();
                out.append(&mut rs);
                if out.len() >= n {
                    if extra == 0 {
                        break;
                    }
                    extra -= 1;
                }
            }
            out.sort_by_key(|r| r.t);
            out.drain(..out.len().saturating_sub(n));
            return Ok(out);
        }
        let mut out = Vec::new();
        for d in days {
            out.extend(self.day(d)?.records.into_iter().filter(|r| q.matches(r) && seen.insert(r.key.clone())));
        }
        out.sort_by_key(|r| r.t);
        Ok(out)
    }
}

impl JournalRead for Journal {
    /// Through the day indexes (`crate::index`): only bytes appended since the last query are read, and only the
    /// returned lines parsed. Same records, same order as [`Journal::query_whole`].
    fn query(&self, q: &Query) -> Result<Vec<Record>> {
        let paths: Vec<PathBuf> = self.query_days(q)?.into_iter().map(|d| path_of(&self.root, d)).collect();
        crate::index::query(&paths, q)
    }
}

/// The local date a wall time (ms) falls on: the day file it belongs to.
pub fn local_date(t_ms: u64) -> NaiveDate {
    Local.timestamp_millis_opt(t_ms as i64).single().map(|d| d.date_naive()).unwrap_or_default()
}

pub fn path_of(root: &Path, date: NaiveDate) -> PathBuf {
    root.join(format!("{:04}", date.year())).join(format!("{:02}", date.month())).join(format!("{:02}.jsonl", date.day()))
}

/// The day file a record with wall time `t_ms` goes to.
pub fn day_path(root: &Path, t_ms: u64) -> PathBuf {
    path_of(root, local_date(t_ms))
}

pub fn read_day(path: &Path, date: NaiveDate) -> Result<Day> {
    let mut day = Day { date, records: Vec::new(), unreadable: 0, unreadable_lines: Vec::new(), bytes: 0 };
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(day),
        Err(e) => return Err(e.into()),
    };
    day.bytes = file.metadata()?.len();
    for line in BufReader::new(file).split(b'\n') {
        let line = line?;
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        match serde_json::from_slice::<Record>(&line) {
            Ok(r) => day.records.push(r),
            Err(_) => {
                day.unreadable += 1;
                day.unreadable_lines.push(line);
            }
        }
    }
    Ok(day)
}

/// The keys in a day file (empty when it does not exist).
pub(crate) fn keys_in(path: &Path) -> Result<HashSet<String>> {
    #[derive(serde::Deserialize)]
    struct Key {
        key: String,
    }
    let mut out = HashSet::new();
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e.into()),
    };
    for line in BufReader::new(file).split(b'\n') {
        if let Ok(k) = serde_json::from_slice::<Key>(&line?) {
            out.insert(k.key);
        }
    }
    Ok(out)
}

fn dirs(path: &Path) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(path) else { return Ok(out) };
    for e in entries.flatten() {
        if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.chars().all(|c| c.is_ascii_digit()) {
                out.push(n);
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Records and bytes per kind over a journal (the salvage report).
pub fn counts(records: &[Record]) -> BTreeMap<String, (usize, u64)> {
    let mut out: BTreeMap<String, (usize, u64)> = BTreeMap::new();
    for r in records {
        let bytes = serde_json::to_vec(r).map(|v| v.len() as u64 + 1).unwrap_or(0);
        let e = out.entry(r.kind.to_string()).or_default();
        e.0 += 1;
        e.1 += bytes;
    }
    out
}
