//! Before/after measurement for bug notes 2026-12-07T22-26-50 item 1 and 2026-12-07T22-28-34 (ignored; run alone, on
//! an idle Mac, single-threaded):
//! `HEIMDALL_JOURNAL_COPY=<copy of a data folder with journal/> cargo test -p heimdall-journal --test bench_readers -- --ignored --test-threads=1 --nocapture`
//!
//! Replays the copy's newest full day into a fresh journal, one line per update for its last `UPDATES` lines, and after
//! each runs the reads the chat and Goals make (`from` = 10 minutes back), the whole way (`query_whole`, before) and
//! the indexed way (`query`, after); then the takeover tail and a first look. Prints wall time and process CPU per
//! update, and each day file's size with the decider's prompts dropped.

use heimdall_journal::reader::{path_of, Journal};
use heimdall_journal::{hook, JournalRead, Kind, Query, Record};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

const UPDATES: usize = 200;

fn cpu_s() -> f64 {
    let mut u: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut u) };
    let tv = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    tv(u.ru_utime) + tv(u.ru_stime)
}

fn append(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap().write_all(bytes).unwrap();
}

/// (median wall ms, mean CPU ms) of `f` over the updates.
fn per_update(lines: &[&[u8]], dst: &Path, mut f: impl FnMut(u64) -> usize) -> (f64, f64, usize) {
    let mut walls = Vec::new();
    let mut cpu = 0.0;
    let mut got = 0;
    for l in lines {
        append(dst, l);
        append(dst, b"\n");
        let t = serde_json::from_slice::<Record>(l).map(|r| r.t).unwrap_or(0);
        let (w0, c0) = (Instant::now(), cpu_s());
        got += f(t);
        cpu += cpu_s() - c0;
        walls.push(w0.elapsed().as_secs_f64() * 1e3);
    }
    walls.sort_by(f64::total_cmp);
    (walls[walls.len() / 2], cpu * 1e3 / lines.len() as f64, got)
}

#[test]
#[ignore = "benchmark: needs HEIMDALL_JOURNAL_COPY and an idle Mac"]
fn journal_readers_before_and_after() {
    let src = PathBuf::from(std::env::var("HEIMDALL_JOURNAL_COPY").expect("HEIMDALL_JOURNAL_COPY"));
    let copy = Journal::open(&src);
    let days = copy.days().unwrap();
    // The newest day with more than 5 MB: a full day (today's file may have just started).
    let today = *days.iter().rev().find(|d| std::fs::metadata(path_of(copy.root(), **d)).map(|m| m.len() > 5_000_000).unwrap_or(false)).expect("a full day");
    let mut report = serde_json::Map::new();
    let conv = [Kind::Heard, Kind::Wake, Kind::Sent, Kind::Notice, Kind::UserMessage, Kind::AgentMessage, Kind::Spoken, Kind::TaskResult];

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("journal");
    for d in days.iter().filter(|d| **d < today) {
        append(&path_of(&root, *d), &std::fs::read(path_of(copy.root(), *d)).unwrap());
    }
    let bytes = std::fs::read(path_of(copy.root(), today)).unwrap();
    let lines: Vec<&[u8]> = bytes.split(|b| *b == b'\n').filter(|l| !l.is_empty()).collect();
    let (head, last) = lines.split_at(lines.len() - 2 * UPDATES);
    let dst = path_of(&root, today);
    for l in head {
        append(&dst, l);
        append(&dst, b"\n");
    }
    let j = Journal::at(root.clone());
    let window = |t: u64| Query { from: Some(t.saturating_sub(600_000)), ..Query::default() };
    let (before_wall, before_cpu, a) = per_update(&last[..UPDATES], &dst, |t| j.query_whole(&window(t)).unwrap().len());
    // The indexed reader's first query builds the indexes (counted apart, as a start-up cost).
    let c0 = Instant::now();
    j.query(&window(0)).unwrap();
    let build_ms = c0.elapsed().as_secs_f64() * 1e3;
    let (after_wall, after_cpu, b) = per_update(&last[UPDATES..], &dst, |t| j.query(&window(t)).unwrap().len());
    eprintln!("chat/goals read per update: whole {before_wall:.2} ms wall, {before_cpu:.2} ms CPU; indexed {after_wall:.3} ms wall, {after_cpu:.3} ms CPU; index build {build_ms:.1} ms ({a} / {b} records)");
    report.insert("update_read".into(), serde_json::json!({"whole_wall_ms_median": before_wall, "whole_cpu_ms_mean": before_cpu, "indexed_wall_ms_median": after_wall, "indexed_cpu_ms_mean": after_cpu, "index_build_ms": build_ms, "updates": UPDATES}));
    // Same answers at the end, the whole way and the indexed way.
    let end = serde_json::from_slice::<Record>(last[last.len() - 1]).unwrap().t;
    assert!(j.query(&window(end)).unwrap() == j.query_whole(&window(end)).unwrap());

    let time = |f: &mut dyn FnMut() -> usize| {
        let (w0, c0) = (Instant::now(), cpu_s());
        let n = f();
        (w0.elapsed().as_secs_f64() * 1e3, (cpu_s() - c0) * 1e3, n)
    };
    let tail = Query::default().kinds(conv).last(2_000);
    let first = Query { last: Some(20_000), ..Query::default() };
    let rows = [
        ("takeover_tail_2000", time(&mut || j.query_whole(&tail).unwrap().len()), time(&mut || j.query(&tail).unwrap().len())),
        ("first_look_last_20000", time(&mut || j.query_whole(&first).unwrap().len()), time(&mut || j.query(&first).unwrap().len())),
    ];
    for (name, w, i) in rows {
        eprintln!("{name}: whole {:.1} ms wall {:.1} ms CPU; indexed {:.1} ms wall {:.1} ms CPU ({} / {} records)", w.0, w.1, i.0, i.1, w.2, i.2);
        report.insert(name.into(), serde_json::json!({"whole_wall_ms": w.0, "whole_cpu_ms": w.1, "indexed_wall_ms": i.0, "indexed_cpu_ms": i.1}));
    }
    let (held_days, held_lines) = heimdall_journal::index::held();
    report.insert("index_held".into(), serde_json::json!({"days": held_days, "lines": held_lines}));

    // Day-file size with the decider's prompts dropped (each verdict line written as the hook now writes it).
    let mut sizes = vec![];
    for d in &days {
        let raw = std::fs::read(path_of(copy.root(), *d)).unwrap();
        let mut shrunk = 0u64;
        for l in raw.split_inclusive(|b| *b == b'\n') {
            let body = l.strip_suffix(b"\n").unwrap_or(l);
            match serde_json::from_slice::<Record>(body) {
                Ok(mut r) if r.kind == Kind::Verdict && r.data.get("prompt").is_some() => {
                    let utt = r.refs.first().and_then(|v| v["utt"].as_str()).unwrap_or("").to_owned();
                    r.data = hook::verdict_data(&utt, &r.data);
                    shrunk += serde_json::to_vec(&r).unwrap().len() as u64 + 1;
                }
                _ => shrunk += l.len() as u64,
            }
        }
        eprintln!("{d}: {:.2} MB, {:.2} MB without prompts", raw.len() as f64 / 1e6, shrunk as f64 / 1e6);
        sizes.push(serde_json::json!({"day": d.to_string(), "bytes": raw.len(), "without_prompts": shrunk}));
    }
    report.insert("day_sizes".into(), serde_json::Value::Array(sizes));
    if let Ok(out) = std::env::var("HEIMDALL_BENCH_OUT") {
        std::fs::write(out, serde_json::to_string_pretty(&report).unwrap()).unwrap();
    }
}
