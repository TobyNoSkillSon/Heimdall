//! `heimdall-journal salvage --pi-session <path> --t3-threads <id…|@file> --t3-db <path> --out <dir>`: converts Pi's
//! session and relay threads into the journal format under `<dir>/journal`, images under `<dir>/images`, and prints
//! counts per record type, what did not map and bytes per day (also saved as `<dir>/salvage-report.json`). Prints no
//! content. Idempotent: a second run over the same inputs leaves every file unchanged.
//!
//! `heimdall-journal stats <data-dir>`: records and bytes per kind and per day of a journal.

use anyhow::{bail, Context, Result};
use heimdall_journal::{images::DirImages, reader, salvage, Journal, JournalRead, Query};
use std::path::PathBuf;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("salvage") => run_salvage(&args[1..]),
        Some("stats") => stats(PathBuf::from(args.get(1).context("stats <data-dir>")?)),
        _ => bail!("usage: heimdall-journal salvage --pi-session <path> --t3-threads <id…|@file> --t3-db <path> --out <dir>\n       heimdall-journal stats <data-dir>"),
    }
}

fn run_salvage(args: &[String]) -> Result<()> {
    let (mut pi, mut threads, mut db, mut out) = (None, Vec::<String>::new(), None, None);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--pi-session" => {
                i += 1;
                pi = args.get(i).map(PathBuf::from);
            }
            "--t3-db" => {
                i += 1;
                db = args.get(i).map(PathBuf::from);
            }
            "--out" => {
                i += 1;
                out = args.get(i).map(PathBuf::from);
            }
            "--t3-threads" => {
                while let Some(a) = args.get(i + 1).filter(|a| !a.starts_with("--")) {
                    if let Some(file) = a.strip_prefix('@') {
                        threads.extend(std::fs::read_to_string(file)?.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned));
                    } else {
                        threads.push(a.clone());
                    }
                    i += 1;
                }
            }
            other => bail!("unknown argument {other}"),
        }
        i += 1;
    }
    let out = out.context("--out <dir> is required")?;
    let sink = DirImages(out.join("images"));
    let mut report = salvage::Report::default();
    let mut records = Vec::new();
    if let Some(pi) = &pi {
        records.extend(salvage::pi_session(pi, &sink, &mut report)?);
    }
    if !threads.is_empty() {
        let db = db.unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".t3/userdata/statev2.sqlite"));
        records.extend(salvage::t3_db(&db, &threads, &sink, &mut report)?);
    }
    let counts = reader::counts(&records);
    let n = records.len();
    let days = salvage::write(&out, records)?;
    let image_bytes: u64 = std::fs::read_dir(out.join("images")).map(|d| d.flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum()).unwrap_or(0);
    let image_files = std::fs::read_dir(out.join("images")).map(|d| d.count()).unwrap_or(0);
    println!("records {n}, unreadable source lines {}", report.unreadable);
    println!("by kind (records, bytes):");
    for (k, (c, b)) in &counts {
        println!("  {k:<24} {c:>7} {b:>12}");
    }
    println!("source entries read:");
    for (k, c) in &report.read {
        println!("  {k:<36} {c:>7}");
    }
    println!("did not map (kept as Other):");
    for (k, c) in &report.unmapped {
        println!("  {k:<36} {c:>7}");
    }
    let mut sizes: Vec<u64> = days.values().copied().collect();
    sizes.sort();
    let total: u64 = sizes.iter().sum();
    if !sizes.is_empty() {
        println!(
            "days {} (written this run), journal bytes {total}, per day: median {}, mean {}, max {}; images {image_files} files, {image_bytes} bytes",
            sizes.len(),
            sizes[sizes.len() / 2],
            total / sizes.len() as u64,
            sizes[sizes.len() - 1]
        );
    }
    let json = serde_json::json!({
        "records": n, "by_kind": counts, "read": report.read, "unmapped": report.unmapped, "unreadable": report.unreadable,
        "day_bytes": days.iter().map(|(d, b)| (d.to_string(), *b)).collect::<std::collections::BTreeMap<_, _>>(),
        "images": {"files": image_files, "bytes": image_bytes},
    });
    {
        use std::io::Write;
        let mut f = heimdall_journal::writer::private_file(&out.join("salvage-report.json"))?;
        f.write_all(&serde_json::to_vec_pretty(&json)?)?;
    }
    Ok(())
}

fn stats(data: PathBuf) -> Result<()> {
    let j = Journal::open(&data);
    for d in j.days()? {
        let day = j.day(d)?;
        println!("{d} {} records, {} bytes, {} unreadable", day.records.len(), day.bytes, day.unreadable);
    }
    let all = j.query(&Query::default())?;
    for (k, (c, b)) in reader::counts(&all) {
        println!("  {k:<24} {c:>7} {b:>12}");
    }
    Ok(())
}
