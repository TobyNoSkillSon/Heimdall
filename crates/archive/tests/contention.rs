//! Write-lock contention on the shared archive index (19 Oct: "Pipeline error: database is locked"
//! dropped live finals and set "Listening interrupted"; "timeline backfill delayed: database is
//! locked" ×36). Every projection write must wait for a concurrent writer, never fail at once.
use anyhow::{Context, Result};
use heimdall_archive::{compact, live, store, timeline, Journal, Record, DAY_NS};
use rusqlite::params;
use serde_json::json;
use std::{
    sync::{atomic::{AtomicBool, Ordering}, mpsc, Arc},
    time::{Duration, Instant},
};
const S: u64 = 1_000_000_000;
const WALL: u64 = 1_800_000_000_000_000_000;

fn event(j: &Journal, kind: &str, host: u64, payload: serde_json::Value) -> Result<()> {
    j.append(&Record { kind: kind.into(), source: "mic".into(), host_ns: host, wall_ns: WALL + host, utterance_ids: vec![], payload })
}
fn final_row(db: &rusqlite::Connection, sid: i64, id: &str, start: u64, text: &str) -> Result<()> {
    let words = json!([{"text": text, "start_ns": start, "end_ns": start + S / 2}]);
    db.execute(
        "INSERT OR REPLACE INTO utterances(session,id,wall_ms,source_id,speaker,start_ns,end_ns,text,words) VALUES(?1,?2,?3,'mic','User',?4,?5,?6,?7)",
        params![sid, id, ((WALL + start) / 1_000_000) as i64, start as i64, (start + S) as i64, text, words.to_string()],
    )?;
    Ok(())
}

/// The live shape (Index::revise_transcript, embedding writes): read, then write, while the
/// evidence writer holds the lock. Before the fix this failed in microseconds with SQLITE_BUSY.
#[test]
fn read_then_write_projection_waits_for_a_writer_holding_the_lock() -> Result<()> {
    let t = tempfile::tempdir()?;
    let live = store::open(t.path())?;
    let j = Journal::open(&t.path().join("session-live"))?;
    let sid = j.session_id();
    final_row(&live, sid, "a", S, "hello")?;
    let root = t.path().to_owned();
    let (locked, wait_locked) = mpsc::channel();
    let holder = std::thread::spawn(move || -> Result<()> {
        let other = store::open(&root)?;
        other.execute_batch("BEGIN IMMEDIATE")?;
        other.execute("INSERT INTO sessions(name,started_wall_ns) VALUES('session-other',0)", [])?;
        locked.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        other.execute_batch("COMMIT")?;
        Ok(())
    });
    wait_locked.recv()?;
    let started = Instant::now();
    timeline::transaction(&live, || {
        let n: i64 = live.query_row("SELECT count(*) FROM utterances WHERE session=?1", [sid], |r| r.get(0))?;
        assert_eq!(n, 1);
        live.execute("DELETE FROM utterances WHERE session=?1 AND id='a'", [sid])?;
        final_row(&live, sid, "a", S, "hello again")?;
        timeline::utterance(&live, sid, "a")
    })?;
    assert!(started.elapsed() >= Duration::from_millis(200), "the write waited for the holder");
    holder.join().unwrap()?;
    let text: String = live.query_row("SELECT text FROM utterances WHERE id='a'", [], |r| r.get(0))?;
    assert_eq!(text, "hello again");
    assert!(live.is_autocommit(), "no transaction leaks out of the projection");
    Ok(())
}

/// A writer that commits between the projection's read and its write. With a deferred
/// transaction the write failed with SQLITE_BUSY_SNAPSHOT (517); now the other writer waits.
#[test]
fn commit_between_read_and_write_cannot_invalidate_the_projection() -> Result<()> {
    let t = tempfile::tempdir()?;
    let live = store::open(t.path())?;
    let j = Journal::open(&t.path().join("session-live"))?;
    let sid = j.session_id();
    final_row(&live, sid, "a", S, "hello")?;
    let root = t.path().to_owned();
    let (go, wait_go) = mpsc::channel::<()>();
    let other = std::thread::spawn(move || -> Result<()> {
        let other = Journal::open(&root.join("session-other"))?;
        wait_go.recv().unwrap();
        event(&other, "listen_event", 0, json!({"n": 1}))
    });
    timeline::transaction(&live, || {
        let _: i64 = live.query_row("SELECT count(*) FROM utterances", [], |r| r.get(0))?;
        go.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(150));
        timeline::utterance(&live, sid, "a")
    })?;
    other.join().unwrap()?;
    Ok(())
}

/// Nested use keeps the caller's transaction (a savepoint) and rolls back only its own part.
#[test]
fn nested_projection_is_a_savepoint_of_the_callers_transaction() -> Result<()> {
    let t = tempfile::tempdir()?;
    let db = store::open(t.path())?;
    let j = Journal::open(&t.path().join("session-live"))?;
    let sid = j.session_id();
    db.execute_batch("BEGIN IMMEDIATE")?;
    final_row(&db, sid, "kept", S, "kept")?;
    let failed: Result<()> = timeline::transaction(&db, || {
        final_row(&db, sid, "dropped", 2 * S, "dropped")?;
        anyhow::bail!("injected")
    });
    assert!(failed.is_err());
    assert!(!db.is_autocommit(), "the caller's transaction is still open");
    db.execute_batch("COMMIT")?;
    let ids: Vec<String> = db.prepare("SELECT id FROM utterances ORDER BY id")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    assert_eq!(ids, ["kept"]);
    Ok(())
}

/// The background backfill runs while the live evidence writer commits every few ms (the
/// 19 Oct call). It must finish without "database is locked", and the live writer never fails.
#[test]
fn backfill_completes_while_a_live_writer_commits_continuously() -> Result<()> {
    let t = tempfile::tempdir()?;
    let db = store::open(t.path())?;
    let j = Journal::open(&t.path().join("session-old"))?;
    let sid = j.session_id();
    for i in 0..300 {
        event(&j, "command_decision", i * S, json!({"phase":"chain","transcript":format!("command {i}")}))?;
    }
    for i in 0..200 {
        final_row(&db, sid, &format!("u{i}"), i * S, &format!("word{i}"))?;
    }
    db.execute("UPDATE evidence SET wall_ns=1", [])?;
    compact::compact_metadata(t.path(), DAY_NS + 100, false)?;
    for table in ["timeline_chunks", "chunk_links", "chunk_tags", "timeline_state", "timeline_finals", "timeline_backfill"] {
        db.execute(&format!("DELETE FROM {table}"), [])?;
    }
    let stop = Arc::new(AtomicBool::new(false));
    let written = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let root = t.path().to_owned();
    let flag = stop.clone();
    let progress = written.clone();
    let writer = std::thread::spawn(move || -> Result<usize> {
        let live = Journal::open(&root.join("session-live"))?;
        // Every live write goes through the store's writer, as in the app. This loop once ran the projection on its
        // own connection, which hid the app's case: the writer takes the lock again microseconds after each commit,
        // SQLite queues nobody for it, and the backfill's `BEGIN IMMEDIATE` on its own connection lost every poll for
        // `store::BUSY`, then failed with "database is locked". Seen once in the full check (10 Nov 22:37); with the
        // writes routed like the app's it failed every run until the backfill took the writer's turn (`Queue::turn`).
        let queue = live::Queue::shared(&root)?;
        let live_sid = live.session_id();
        let mut n = 0;
        while !flag.load(Ordering::Relaxed) {
            event(&live, "listen_event", n as u64, json!({"n": n})).context("live evidence write")?;
            // The live final projection: read-then-write inside a writer job, as Index::revise_transcript does.
            queue
                .call(move |db| {
                    timeline::transaction(db, || {
                        let _: i64 = db.query_row("SELECT count(*) FROM utterances WHERE session=?1", [live_sid], |r| r.get(0))?;
                        final_row(db, live_sid, &format!("live{n}"), n as u64 * S, "live")?;
                        timeline::utterance(db, live_sid, &format!("live{n}"))
                    })
                })
                .context("live final projection")?;
            n += 1;
            progress.store(n, Ordering::Relaxed);
        }
        Ok(n)
    });
    // Start only once the live writer is committing, so the two really overlap.
    while written.load(Ordering::Relaxed) < 3 && !writer.is_finished() {
        std::thread::sleep(Duration::from_millis(1));
    }
    // Backfill until the old session is indexed. The live session keeps getting rows while the writer runs, so a loop
    // that waits for "nothing left anywhere" only ends when backfill outpaces the writer, which a loaded machine
    // decides (seen in the install check, 28 Oct). The app runs backfill in budgeted ticks; what matters is that the
    // old work completes under the live writer's lock traffic.
    let mut passes = 0;
    let old_done = |db: &rusqlite::Connection| -> Result<bool> {
        let commands: i64 = db.query_row("SELECT count(*) FROM timeline_chunks WHERE role='command'", [], |r| r.get(0))?;
        let finals: i64 = db.query_row("SELECT count(*) FROM timeline_chunks WHERE role='utterance' AND kind='text' AND session=?1", [sid], |r| r.get(0))?;
        Ok(commands >= 300 && finals >= 200)
    };
    let result = (|| -> Result<()> {
        while !old_done(&db).context("progress read")? && timeline::backfill(t.path(), &mut || true).context("backfill")? > 0 {
            passes += 1;
            anyhow::ensure!(passes < 10_000, "backfill does not converge");
        }
        anyhow::ensure!(old_done(&db)?, "backfill stopped before the old session was indexed");
        Ok(())
    })();
    stop.store(true, Ordering::Relaxed);
    let live_writes = writer.join().unwrap()?;
    result?;
    assert!(live_writes > 3);
    let commands: i64 = db.query_row("SELECT count(*) FROM timeline_chunks WHERE role='command'", [], |r| r.get(0))?;
    assert_eq!(commands, 300);
    let old_finals: i64 = db.query_row("SELECT count(*) FROM timeline_chunks WHERE role='utterance' AND kind='text' AND session=?1", [sid], |r| r.get(0))?;
    assert_eq!(old_finals, 200);
    Ok(())
}

/// Inside a writer's turn the writer stands aside, so a write handed to it would wait for itself: refused at once.
#[test]
fn a_write_handed_over_inside_a_turn_is_refused_not_deadlocked() -> Result<()> {
    let t = tempfile::tempdir()?;
    let db = store::open(t.path())?;
    let queue = live::Queue::shared(t.path())?;
    let started = Instant::now();
    let inner = queue.turn(|| {
        anyhow::ensure!(live::in_turn());
        Ok(queue.call(|db| Ok(db.execute("INSERT INTO sessions(name,started_wall_ns) VALUES('session-x',0)", [])?)).is_err())
    })?;
    assert!(inner, "the write inside the turn was refused");
    assert!(!live::in_turn() && started.elapsed() < Duration::from_secs(5));
    // The writer goes on after the turn.
    queue.call(|db| Ok(db.execute("INSERT INTO sessions(name,started_wall_ns) VALUES('session-y',0)", [])?))?;
    assert!(store::find_session(&db, "session-y")?.is_some());
    Ok(())
}

/// 8 Dec: the eight embedding planning lanes spent 64% of their time on SQLite's process-wide page-cache and
/// memory-statistics mutexes, because the bundled SQLite was built with SQLITE_ENABLE_MEMORY_MANAGEMENT (one
/// shared page cache for every connection) and memory statistics on. `.cargo/config.toml` builds it without both.
#[test]
fn sqlite_is_built_without_the_global_cache_and_memory_locks() -> Result<()> {
    let db = rusqlite::Connection::open_in_memory()?;
    let opts: Vec<String> = db.prepare("PRAGMA compile_options")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    assert!(!opts.iter().any(|o| o == "ENABLE_MEMORY_MANAGEMENT"), "one page cache shared by every connection: {opts:?}");
    assert!(opts.iter().any(|o| o == "DEFAULT_MEMSTATUS=0"), "memory statistics take a global lock per allocation: {opts:?}");
    Ok(())
}

/// Reads on eight connections at once against reads on one (run by hand: `cargo test -p heimdall-archive --release
/// --test contention parallel_reads -- --ignored --nocapture`). Prints reads a second for each.
#[test]
#[ignore]
fn parallel_reads_scale_across_connections() -> Result<()> {
    let t = tempfile::tempdir()?;
    let path = t.path().join("bench.sqlite");
    {
        let db = rusqlite::Connection::open(&path)?;
        db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(id INTEGER PRIMARY KEY, k INTEGER, v BLOB); CREATE INDEX t_k ON t(k);")?;
        let tx = db.unchecked_transaction()?;
        {
            let mut ins = tx.prepare("INSERT INTO t(k,v) VALUES(?1, zeroblob(200))")?;
            for i in 0..400_000i64 { ins.execute([i.wrapping_mul(2_654_435_761) % 1_000_003])?; }
        }
        tx.commit()?;
    }
    let run = |threads: usize| -> Result<f64> {
        let per = 200_000usize;
        let start = Instant::now();
        std::thread::scope(|s| -> Result<()> {
            let hs: Vec<_> = (0..threads).map(|n| { let path = &path; s.spawn(move || -> Result<u64> {
                let db = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
                // One read transaction a lane, as a planning lane reads inside its kept snapshot view.
                db.execute_batch("BEGIN")?;
                let mut q = db.prepare("SELECT length(v) FROM t WHERE k=?1")?;
                let mut x = 0u64; let mut k = (n as i64 + 1) * 7919;
                for _ in 0..per { k = k.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407); let key = (k >> 33).rem_euclid(1_000_003);
                    let mut rows = q.query([key])?; while let Some(r) = rows.next()? { x += r.get::<_, i64>(0)? as u64; } }
                drop(q); db.execute_batch("COMMIT")?;
                Ok(x) }) }).collect();
            for h in hs { h.join().expect("reader").context("reader")?; }
            Ok(())
        })?;
        Ok((threads * per) as f64 / start.elapsed().as_secs_f64())
    };
    let one = run(1)?; let eight = run(8)?;
    println!("reads a second: one connection {one:.0}, eight connections {eight:.0} ({:.2}x)", eight / one);
    Ok(())
}
