//! The input journal of Seeing: where the pointer was, the clicks, the scrolls and the active window with its title,
//! each on the screen recorder's clock (`host_ns`, capture's mach host time) and the wall clock, for a training export
//! to read by range. Only the personal edition writes it (`screen`'s `public` feature compiles the journal out).
//!
//! What it never holds: keystrokes or typed text. There is no event for them in `Event`, the table refuses any other
//! kind (a CHECK constraint), and the recorder's event monitors ask macOS for mouse events only (`screen::input`).
//!
//! Rows live in `input_events`, apart from the search projection (`timeline_chunks`): ten pointer samples a second
//! would swamp search and embedding. A `screen` forget removes them for its range (`forget.rs`).
use crate::store;
use anyhow::{ensure, Result};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Every kind the table accepts. Nothing typed is one of them.
pub const KINDS: &[&str] = &["pointer", "click", "scroll", "window"];

pub(crate) fn schema() -> &'static str {
    "
CREATE TABLE IF NOT EXISTS input_events(id INTEGER PRIMARY KEY, session INTEGER, host_ns INTEGER NOT NULL, wall_ns INTEGER NOT NULL, kind TEXT NOT NULL CHECK(kind IN ('pointer','click','scroll','window')), data TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS input_events_wall ON input_events(wall_ns);
CREATE INDEX IF NOT EXISTS input_events_kind_wall ON input_events(kind,wall_ns,id);
"
}

/// A window: the app's bundle id, the CoreGraphics window number, its title (empty when macOS gives none) and its
/// frame in global points, top-left origin (x, y, width, height).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Window {
    pub app: Option<String>,
    pub window_id: Option<u32>,
    pub title: String,
    pub frame: Option<[f64; 4]>,
}
impl Window {
    /// The same window with the same title and frame: no new `window` row.
    pub fn same(&self, other: &Window) -> bool {
        self == other
    }
}

/// One journaled event. Positions are global points, top-left origin of the main display (CoreGraphics'), with the
/// display under them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    /// The pointer moved here (at most ten a second, never while still); `drag` while a button is held.
    Pointer {
        x: f64,
        y: f64,
        display: Option<u32>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        drag: bool,
    },
    /// A button went down: 0 left, 1 right, 2 and up the others; `clicks` 2 for a double click; the window under it.
    Click { x: f64, y: f64, display: Option<u32>, button: u8, clicks: u8, target: Option<Window> },
    /// Scrolling summed over at most a tenth of a second: `dx`, `dy` in points when `precise` (trackpad, Magic
    /// Mouse), else in lines; `momentum` when any of it was the trackpad's coast. Positive `dy` scrolls up.
    Scroll { x: f64, y: f64, display: Option<u32>, dx: f64, dy: f64, precise: bool, momentum: bool, target: Option<Window> },
    /// The active window changed: another app, window, title or frame.
    Window { window: Window },
}
impl Event {
    pub fn kind(&self) -> &'static str {
        match self {
            Event::Pointer { .. } => "pointer",
            Event::Click { .. } => "click",
            Event::Scroll { .. } => "scroll",
            Event::Window { .. } => "window",
        }
    }
}

/// An event with its clocks: `host_ns` the screen recorder's (join footage by it), `wall_ns` Unix time (ranges and
/// forgets use it).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub host_ns: u64,
    pub wall_ns: u64,
    pub event: Event,
}

/// Writes `records` in the caller's transaction (a writer job or a fixture). A record inside a range a `screen` forget
/// already took (`forgotten_ranges`) is dropped: the journal batches for up to a second and its writer queues
/// asynchronously, so records of a forgotten range can reach the store after the forget's catalogue step (review
/// 19 Nov, S5); none of them is kept.
pub fn insert(db: &Connection, session: Option<i64>, records: &[Record]) -> Result<()> {
    let forgotten = forgotten_screen_ranges(db, records)?;
    let mut stmt = db.prepare_cached("INSERT INTO input_events(session,host_ns,wall_ns,kind,data) VALUES(?1,?2,?3,?4,?5)")?;
    for r in records.iter().filter(|r| !forgotten.iter().any(|(from, to)| (*from..*to).contains(&r.wall_ns))) {
        let kind = r.event.kind();
        ensure!(KINDS.contains(&kind), "input journal kind {kind:?} is not one it keeps");
        stmt.execute(params![session, r.host_ns as i64, r.wall_ns as i64, kind, serde_json::to_string(&r.event)?])?;
    }
    Ok(())
}

/// The `screen` forgets' ranges `[from, to)` that overlap the wall span of `records` (none when the store has no
/// forget table, as an in-memory fixture of this table alone).
fn forgotten_screen_ranges(db: &Connection, records: &[Record]) -> Result<Vec<(u64, u64)>> {
    let (Some(lo), Some(hi)) = (records.iter().map(|r| r.wall_ns).min(), records.iter().map(|r| r.wall_ns).max()) else { return Ok(vec![]) };
    forgotten_screen_ranges_between(db, lo, hi)
}
/// Whether the index currently holds any `screen` forget range at all (checked once per video batch).
pub(crate) fn has_forgotten_screen_ranges(db: &Connection) -> Result<bool> {
    let table: bool = db
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='forgotten_ranges')")?
        .query_row([], |r| r.get(0))?;
    if !table {
        return Ok(false);
    }
    Ok(db
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM forgotten_ranges WHERE kinds LIKE '%\"screen\"%')")?
        .query_row([], |r| r.get(0))?)
}
/// The `screen` forgets' ranges `[from, to)` that overlap the wall span `[lo, hi]` (none without a forget table). The
/// gaze track drops its rows in flight by them too (`gaze.rs`).
pub(crate) fn forgotten_screen_ranges_between(db: &Connection, lo: u64, hi: u64) -> Result<Vec<(u64, u64)>> {
    let table: bool = db
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='forgotten_ranges')")?
        .query_row([], |r| r.get(0))?;
    if !table {
        return Ok(vec![]);
    }
    let mut stmt = db.prepare_cached("SELECT start_wall_ns,end_wall_ns FROM forgotten_ranges WHERE start_wall_ns<=?2 AND end_wall_ns>?1 AND kinds LIKE '%\"screen\"%'")?;
    let rows = stmt.query_map(params![lo as i64, hi as i64], |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
thread_local! {
    static RANGE_ROWS_SCANNED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Records whose wall time is in `[from, to)`, oldest first. `kinds` empty: every kind.
pub fn range(db: &Connection, from_wall_ns: u64, to_wall_ns: u64, kinds: &[&str]) -> Result<Vec<Record>> {
    let from = from_wall_ns as i64;
    let to = to_wall_ns as i64;
    let mut out = vec![];
    if kinds.is_empty() {
        let mut stmt = db.prepare_cached("SELECT host_ns,wall_ns,data FROM input_events WHERE wall_ns>=?1 AND wall_ns<?2 ORDER BY wall_ns,id")?;
        let mut rows = stmt.query(params![from, to])?;
        while let Some(r) = rows.next()? {
            #[cfg(test)]
            RANGE_ROWS_SCANNED.with(|c| c.set(c.get() + 1));
            let host_ns = r.get::<_, i64>(0)? as u64;
            let wall_ns = r.get::<_, i64>(1)? as u64;
            let data: String = r.get(2)?;
            out.push(Record { host_ns, wall_ns, event: serde_json::from_str(&data)? });
        }
    } else if kinds.len() == 1 {
        let mut stmt = db.prepare_cached("SELECT host_ns,wall_ns,data FROM input_events WHERE kind=?3 AND wall_ns>=?1 AND wall_ns<?2 ORDER BY wall_ns,id")?;
        let mut rows = stmt.query(params![from, to, kinds[0]])?;
        while let Some(r) = rows.next()? {
            #[cfg(test)]
            RANGE_ROWS_SCANNED.with(|c| c.set(c.get() + 1));
            let host_ns = r.get::<_, i64>(0)? as u64;
            let wall_ns = r.get::<_, i64>(1)? as u64;
            let data: String = r.get(2)?;
            out.push(Record { host_ns, wall_ns, event: serde_json::from_str(&data)? });
        }
    } else {
        let placeholders = vec!["?"; kinds.len()].join(",");
        let sql = format!("SELECT host_ns,wall_ns,data FROM input_events WHERE wall_ns>=?1 AND wall_ns<?2 AND kind IN ({placeholders}) ORDER BY wall_ns,id");
        let mut stmt = db.prepare(&sql)?;
        let mut args: Vec<rusqlite::types::Value> = Vec::with_capacity(2 + kinds.len());
        args.push(from.into());
        args.push(to.into());
        for &k in kinds {
            args.push(k.to_owned().into());
        }
        let mut rows = stmt.query(rusqlite::params_from_iter(args.iter()))?;
        while let Some(r) = rows.next()? {
            #[cfg(test)]
            RANGE_ROWS_SCANNED.with(|c| c.set(c.get() + 1));
            let host_ns = r.get::<_, i64>(0)? as u64;
            let wall_ns = r.get::<_, i64>(1)? as u64;
            let data: String = r.get(2)?;
            out.push(Record { host_ns, wall_ns, event: serde_json::from_str(&data)? });
        }
    }
    Ok(out)
}

/// Removes every record whose wall time is in `[from, to)`, in the caller's transaction (a forget's catalogue step).
/// Returns the rows removed and the bytes of their bodies.
pub(crate) fn forget(db: &Connection, from_wall_ns: u64, to_wall_ns: u64) -> Result<(u64, u64)> {
    let bytes: i64 = db.query_row(
        "SELECT COALESCE(sum(length(data)),0) FROM input_events WHERE wall_ns>=?1 AND wall_ns<?2",
        params![from_wall_ns as i64, to_wall_ns as i64],
        |r| r.get(0),
    )?;
    let rows = db.execute("DELETE FROM input_events WHERE wall_ns>=?1 AND wall_ns<?2", params![from_wall_ns as i64, to_wall_ns as i64])?;
    Ok((rows as u64, bytes as u64))
}

/// The recorder's writer of input records for one session: batches go to the store's writer as notes (no wait, no
/// full sync of their own), in order with every other write.
pub struct Writer {
    session: i64,
    queue: crate::live::Queue,
}
impl Writer {
    pub fn open(session: &Path) -> Result<Self> {
        let (root, name) = store::locate(session)?;
        let queue = crate::live::Queue::shared(&root)?;
        let db = store::open(&root)?;
        let session = store::ensure_session(&db, &name)?;
        Ok(Self { session, queue })
    }
    /// Queues one batch; never waits for its commit.
    pub fn append(&self, records: Vec<Record>) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let session = self.session;
        self.queue.enqueue(move |db| insert(db, Some(session), &records))
    }
    /// Waits until everything queued so far is committed (tests, and the recorder's stop).
    pub fn settle(&self) -> Result<()> {
        self.queue.call(|_| Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_round_trip_and_only_the_four_kinds_exist() {
        let w = Window { app: Some("com.apple.Safari".into()), window_id: Some(7), title: "Docs".into(), frame: Some([0., 25., 800., 600.]) };
        let events = vec![
            Event::Pointer { x: 1., y: 2., display: Some(1), drag: false },
            Event::Click { x: 1., y: 2., display: Some(1), button: 0, clicks: 1, target: Some(w.clone()) },
            Event::Scroll { x: 1., y: 2., display: None, dx: 0., dy: -12., precise: true, momentum: false, target: None },
            Event::Window { window: w },
        ];
        for e in events {
            let json = serde_json::to_string(&e).unwrap();
            assert!(KINDS.contains(&e.kind()));
            assert_eq!(serde_json::from_str::<Event>(&json).unwrap(), e, "{json}");
        }
        for typed in [r#"{"kind":"key","x":0}"#, r#"{"kind":"keystroke","text":"a"}"#, r#"{"kind":"text","text":"a"}"#] {
            assert!(serde_json::from_str::<Event>(typed).is_err(), "no event carries a key: {typed}");
        }
    }

    #[test]
    fn the_table_refuses_any_other_kind() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(schema()).unwrap();
        assert!(db.execute("INSERT INTO input_events(host_ns,wall_ns,kind,data) VALUES(1,1,'key','{}')", []).is_err());
        assert!(db.execute("INSERT INTO input_events(host_ns,wall_ns,kind,data) VALUES(1,1,'pointer','{}')", []).is_ok());
    }

    #[test]
    fn a_range_reads_by_wall_time_and_a_forget_removes_only_it() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(schema()).unwrap();
        let records: Vec<Record> = (0..10u64)
            .map(|i| Record { host_ns: 100 + i, wall_ns: 1_000 + i * 10, event: Event::Pointer { x: i as f64, y: 0., display: Some(1), drag: false } })
            .collect();
        insert(&db, Some(1), &records).unwrap();
        assert_eq!(range(&db, 1_020, 1_050, &[]).unwrap(), records[2..5].to_vec());
        assert!(range(&db, 1_020, 1_050, &["click"]).unwrap().is_empty());
        let (rows, bytes) = forget(&db, 1_020, 1_050).unwrap();
        assert_eq!(rows, 3);
        assert!(bytes > 0);
        assert!(range(&db, 1_020, 1_050, &[]).unwrap().is_empty());
        assert_eq!(range(&db, 0, u64::MAX >> 1, &[]).unwrap().len(), 7, "the rest stays");
    }

    #[test]
    fn kind_filtered_range_uses_index_and_skips_pointer_flood_with_exact_parity() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(schema()).unwrap();
        let mut records = Vec::with_capacity(1010);
        for i in 0..1000u64 {
            records.push(Record {
                host_ns: i * 10,
                wall_ns: 1_000 + i * 10,
                event: Event::Pointer { x: i as f64, y: 1.0, display: Some(1), drag: false },
            });
            if i % 100 == 0 {
                records.push(Record {
                    host_ns: i * 10 + 1,
                    wall_ns: 1_000 + i * 10 + 1,
                    event: Event::Window {
                        window: Window {
                            app: Some("com.apple.Safari".into()),
                            window_id: Some(i as u32),
                            title: format!("Tab {i}"),
                            frame: Some([0., 0., 1200., 800.]),
                        },
                    },
                });
            }
        }
        insert(&db, Some(1), &records).unwrap();
        // Verify SQLite uses the (kind, wall_ns, id) index directly with no temp sort.
        let plan: Vec<String> = {
            let mut stmt = db
                .prepare("EXPLAIN QUERY PLAN SELECT host_ns,wall_ns,data FROM input_events WHERE kind=?3 AND wall_ns>=?1 AND wall_ns<?2 ORDER BY wall_ns,id")
                .unwrap();
            let rows = stmt
                .query_map(params![1_000i64, 20_000i64, "window"], |r| r.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            rows
        };
        assert!(plan.iter().any(|l| l.contains("input_events_kind_wall")), "{plan:?}");
        assert!(!plan.iter().any(|l| l.contains("TEMP B-TREE")), "{plan:?}");

        // Baseline: full-range scan filtering in Rust visits all 1,010 rows.
        RANGE_ROWS_SCANNED.with(|c| c.set(0));
        let baseline: Vec<Record> = range(&db, 1_000, 20_000, &[])
            .unwrap()
            .into_iter()
            .filter(|r| r.event.kind() == "window")
            .collect();
        let baseline_rows = RANGE_ROWS_SCANNED.with(|c| c.replace(0));

        // Optimized: SQL kind filter visits only the 10 window rows (101x reduction) with exact parity.
        let optimized = range(&db, 1_000, 20_000, &["window"]).unwrap();
        let optimized_rows = RANGE_ROWS_SCANNED.with(|c| c.replace(0));
        assert_eq!(baseline_rows, 1010);
        assert_eq!(optimized_rows, 10, "101x fewer rows stepped/allocated");
        assert_eq!(optimized, baseline, "exact record and ordering parity");
    }
}
