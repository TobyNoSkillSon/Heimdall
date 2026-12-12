//! Bug notes 2026-12-07T22-26-50 item 1 and 2026-12-07T22-28-34: the indexed query (`Journal::query`, incremental from
//! a remembered byte offset) returns exactly what the whole read (`Journal::query_whole`) returns, through appends that
//! stop mid-line, a new day file, a forget's rename, a truncation, an in-place rewrite and lines that do not parse.
//!
//! `replay_a_real_day_copy` (ignored; `HEIMDALL_JOURNAL_COPY=<a data folder copy holding journal/>`) replays a copy of
//! real day files in uneven chunks and compares both after each one.

use chrono::{Local, NaiveDate, TimeZone};
use heimdall_journal::reader::{path_of, Journal};
use heimdall_journal::{JournalRead, Kind, Query, Record};
use std::io::Write;
use std::path::{Path, PathBuf};

fn noon(d: NaiveDate) -> u64 {
    Local.from_local_datetime(&d.and_hms_opt(12, 0, 0).unwrap()).single().unwrap().timestamp_millis() as u64
}

fn line(key: &str, t: u64, kind: Kind, thread: Option<&str>, text: &str) -> Vec<u8> {
    let mut r = Record::at(key, t, kind, "owner").text(text);
    r.thread = thread.map(str::to_owned);
    let mut v = serde_json::to_vec(&r).unwrap();
    v.push(b'\n');
    v
}

fn append(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
    f.write_all(bytes).unwrap();
}

/// The queries the readers make: chat and Goals (`from`), a first look (`last` 20,000), the takeover context and the
/// plan refresher (`tail` of the conversation kinds), a range, a thread view, and everything.
fn queries(now: u64) -> Vec<Query> {
    let conv = [Kind::Heard, Kind::Wake, Kind::Sent, Kind::Notice, Kind::UserMessage, Kind::AgentMessage, Kind::Spoken, Kind::TaskResult];
    vec![
        Query::default(),
        Query { from: Some(now.saturating_sub(600_000)), ..Query::default() },
        Query { from: Some(now.saturating_sub(3 * 3_600_000)), ..Query::default() },
        Query { last: Some(20_000), ..Query::default() },
        Query { last: Some(7), ..Query::default() },
        Query::default().kinds(conv.clone()).last(2_000),
        Query::default().kinds(conv).last(12),
        Query::range(now.saturating_sub(7_200_000), now.saturating_sub(600_000)),
        Query::default().thread("relay"),
        Query { from: Some(now + 1), ..Query::default() },
    ]
}

fn same(j: &Journal, now: u64, at: &str) {
    for q in queries(now) {
        let whole = j.query_whole(&q).unwrap();
        let indexed = j.query(&q).unwrap();
        assert_eq!(indexed.len(), whole.len(), "{at}: {q:?}");
        assert!(indexed == whole, "{at}: {q:?}");
    }
}

#[test]
fn appends_mid_line_torn_lines_and_a_new_day_read_as_the_whole_read() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("journal");
    let j = Journal::at(root.clone());
    let d1 = NaiveDate::from_ymd_opt(2026, 12, 7).unwrap();
    let d2 = d1.succ_opt().unwrap();
    let (p1, p2) = (path_of(&root, d1), path_of(&root, d2));
    let t1 = noon(d1);
    append(&p1, &line("hd:a", t1, Kind::Heard, Some("relay"), "first"));
    append(&p1, b"   \n\n");
    append(&p1, &line("t3:relay:x:call", t1 + 5, Kind::ToolCall, Some("relay"), "a tool"));
    same(&j, t1, "start");
    // Half a line: unreadable for both, until it is whole.
    let b = line("hd:b", t1 + 10, Kind::AgentMessage, Some("relay"), "second, written in two parts");
    append(&p1, &b[..20]);
    same(&j, t1 + 10, "half a line");
    append(&p1, &b[20..b.len() - 1]);
    same(&j, t1 + 10, "whole line without its newline");
    append(&p1, b"\n");
    same(&j, t1 + 10, "newline");
    // A line that never parses, an array-shaped record, a late record (older time) and a same-key duplicate.
    append(&p1, b"{\"key\":\"hd:torn\",\"t\":1\n");
    append(&p1, b"[1,\"hd:arr\",");
    append(&p1, (t1 + 11).to_string().as_bytes());
    append(&p1, b",null,\"heard\"]\n");
    append(&p1, &line("hd:late", t1 - 3_600_000, Kind::Spoken, None, "late"));
    append(&p1, &line("hd:a", t1 + 12, Kind::Heard, None, "same key again"));
    same(&j, t1 + 12, "odd lines");
    // Midnight: the next day's file starts; the day before is still read (one day either side).
    let t2 = noon(d2) - 12 * 3_600_000 + 1_000;
    append(&p2, &line("hd:c", t2, Kind::Heard, Some("relay"), "after midnight"));
    append(&p2, &line("hd:a", t2 + 1, Kind::Heard, None, "a key from yesterday"));
    same(&j, t2, "new day");
    for i in 0..50u64 {
        let l = line(&format!("hd:n{i}"), t2 + 100 + i, if i % 3 == 0 { Kind::Verdict } else { Kind::Heard }, Some("relay"), "more");
        let cut = (i as usize * 7) % l.len();
        append(&p2, &l[..cut]);
        same(&j, t2 + 100 + i, "mid-line in the new day");
        append(&p2, &l[cut..]);
    }
    same(&j, t2 + 200, "end");
}

#[test]
fn a_replaced_truncated_or_rewritten_file_is_read_again() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("journal");
    let j = Journal::at(root.clone());
    let d = NaiveDate::from_ymd_opt(2026, 12, 8).unwrap();
    let p = path_of(&root, d);
    let t = noon(d);
    for i in 0..20u64 {
        append(&p, &line(&format!("hd:{i}"), t + i, Kind::Heard, Some("relay"), &format!("line {i}")));
    }
    same(&j, t + 20, "start");
    // A forget: the file rewritten without some records, renamed over the old one.
    let kept: Vec<u8> = (0..20u64).filter(|i| i % 4 != 0).flat_map(|i| line(&format!("hd:{i}"), t + i, Kind::Heard, Some("relay"), &format!("line {i}"))).collect();
    let tmp = p.with_extension("jsonl.forget.tmp");
    std::fs::write(&tmp, &kept).unwrap();
    std::fs::rename(&tmp, &p).unwrap();
    same(&j, t + 20, "renamed");
    assert_eq!(j.query(&Query::default()).unwrap().len(), 15);
    // Truncated in place, then grown past the old length.
    std::fs::OpenOptions::new().write(true).open(&p).unwrap().set_len(0).unwrap();
    same(&j, t + 20, "truncated");
    for i in 100..140u64 {
        append(&p, &line(&format!("hd:{i}"), t + i, Kind::AgentMessage, None, &format!("again {i}")));
    }
    same(&j, t + 140, "grown again");
    // Rewritten in place, same length, a different record before the remembered offset.
    let mut bytes = std::fs::read(&p).unwrap();
    let at = bytes.windows(8).position(|w| w == b"again 10").unwrap();
    bytes[at..at + 8].copy_from_slice(b"AGAIN 10");
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(&p, &bytes).unwrap();
    same(&j, t + 140, "rewritten in place");
    assert!(j.query(&Query::default()).unwrap().iter().any(|r| r.text.starts_with("AGAIN")));
    // Deleted: nothing, as the whole read.
    std::fs::remove_file(&p).unwrap();
    same(&j, t + 140, "deleted");
}

/// A writer's own appends (the live journal) and the reads through it agree with the whole read.
#[test]
fn the_writers_appends_are_read_incrementally() {
    use heimdall_journal::{JournalWrite, JournalWriter, SyncPolicy};
    let dir = tempfile::tempdir().unwrap();
    let w = JournalWriter::open(dir.path(), SyncPolicy::EveryAppend).unwrap();
    let j = Journal::open(dir.path());
    let now = heimdall_journal::wall_ms();
    for i in 0..30u64 {
        w.append(Record::at(format!("hd:w{i}"), now - 30 + i, if i % 2 == 0 { Kind::Heard } else { Kind::ToolResult }, "owner").text("x")).unwrap();
        let q = Query { from: Some(now - 600_000), ..Query::default() };
        assert_eq!(w.query(&q).unwrap(), j.query_whole(&q).unwrap());
        assert_eq!(w.query(&q).unwrap().len(), i as usize + 1);
    }
}

/// The days of a copied data folder's journal, oldest first.
fn copy_days(src: &Path) -> Vec<(NaiveDate, PathBuf)> {
    let j = Journal::open(src);
    j.days().unwrap().into_iter().map(|d| (d, path_of(j.root(), d))).collect()
}

/// Replays a copy of real day files into a fresh journal in uneven chunks (cut mid-line), the last two days through
/// midnight, and compares the indexed query with the whole read after each chunk.
#[test]
#[ignore = "needs HEIMDALL_JOURNAL_COPY: a copy of a data folder with journal/ (never the live one)"]
fn replay_a_real_day_copy() {
    let src = PathBuf::from(std::env::var("HEIMDALL_JOURNAL_COPY").expect("HEIMDALL_JOURNAL_COPY"));
    let days = copy_days(&src);
    assert!(days.len() >= 2, "two days or more");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("journal");
    let j = Journal::at(root.clone());
    let (older, last_two) = days.split_at(days.len() - 2);
    for (d, p) in older {
        append(&path_of(&root, *d), &std::fs::read(p).unwrap());
    }
    let mut seed: u64 = 0x9e3779b97f4a7c15;
    let mut rand = move |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let mut steps = 0;
    for (d, p) in last_two {
        let bytes = std::fs::read(p).unwrap();
        let dst = path_of(&root, *d);
        let mut at = 0usize;
        while at < bytes.len() {
            // Mostly 0.5-1 MB, some tiny: every cut can land mid-line.
            let n = if rand(4) == 0 { 1 + rand(300) as usize } else { 500_000 + rand(500_000) as usize };
            let end = (at + n).min(bytes.len());
            append(&dst, &bytes[at..end]);
            at = end;
            let now = j.query(&Query { last: Some(1), ..Query::default() }).unwrap().first().map_or(0, |r| r.t);
            same(&j, now, &format!("{d} at {at}"));
            steps += 1;
        }
    }
    eprintln!("replayed {steps} chunks, equal after each");
}
