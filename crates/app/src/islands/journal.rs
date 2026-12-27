//! The islands journal (Toby, 17 Nov 12:38: "Are we storing all of the dynamic islands' states? Do we log them?";
//! `lab/islands-journal/PROPOSAL.md`, approved 12:58). Before it, an island's state lived only in its file, overwritten
//! on every change and removed with the island; logs kept one-liners for a few weeks.
//!
//! One SQLite file in Heimdall's data folder, `islands-journal.sqlite` (WAL), written where island state already flows:
//! the islands watcher (`watch::step`), which sees every island file whoever wrote it (Heimdall, the island writer, the
//! islands app, the `islands` CLI), and every click it consumes from `responses/`; and the notch card's answers to a
//! thread's question (`binding`, `Job::Answer`).
//!
//! - `states`: one row per island state: the island, its kind (`job`, `list`, or the islands app's preset), who made it
//!   (`maker`: its T3 thread, the island writer's run, who named it; the watcher sees files, not writers, so this is what
//!   the payload says), the full payload as zstd-compressed JSON, when it was first seen (`shown_at`), when the next
//!   state replaced it (`changed_at`) and when the island went (`closed_at`, `closed_how`: `click` when a close click on
//!   that island came within `CLICK_CLOSE_S`, else `app`). A state is a change of anything but the clock: the band's
//!   segment lengths, `updated` and `ended` are left out of the comparison (they move every pass), so a running island
//!   is not a row a second.
//! - `interactions`: one row per click, open, answer or other response, with the state it was made on.
//!
//! Append-only: rows are never deleted or rewritten; a state row only gets its end stamped once. Kept like the archive
//! (no deletion for age). No screenshots in this first version: the renderer lives in the islands app's process, so a
//! picture per state is not cheap from here. `Heimdall --islands-journal export` writes it all as JSON lines.

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The journal's file in Heimdall's data folder.
pub const FILE: &str = "islands-journal.sqlite";
/// A close click this close to an island's going is why it went.
pub const CLICK_CLOSE_S: f64 = 30.0;
/// zstd level for payloads (small JSON; speed over the last few bytes).
const LEVEL: i32 = 3;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS states(
    id INTEGER PRIMARY KEY,
    island TEXT NOT NULL,
    kind TEXT NOT NULL,
    maker TEXT NOT NULL,
    fingerprint INTEGER NOT NULL,
    payload BLOB NOT NULL,
    shown_at REAL NOT NULL,
    changed_at REAL,
    closed_at REAL,
    closed_how TEXT
);
CREATE INDEX IF NOT EXISTS states_island ON states(island, shown_at);
CREATE INDEX IF NOT EXISTS states_shown ON states(shown_at);
CREATE INDEX IF NOT EXISTS states_open ON states(island, fingerprint) WHERE changed_at IS NULL AND closed_at IS NULL;
CREATE TABLE IF NOT EXISTS interactions(
    id INTEGER PRIMARY KEY,
    island TEXT NOT NULL,
    kind TEXT NOT NULL,
    action TEXT,
    at REAL NOT NULL,
    state_id INTEGER,
    payload BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS interactions_at ON interactions(at);
CREATE INDEX IF NOT EXISTS interactions_island ON interactions(island, at);
";

/// Each island's open state (not yet changed or closed): read on every watcher pass, so it reads the partial index
/// `states_open` (its few open rows), never the whole table (review 18 Nov). `CREATE INDEX IF NOT EXISTS` in `SCHEMA`
/// adds it to a journal made before it.
const OPEN: &str = "SELECT id, island, fingerprint FROM states WHERE changed_at IS NULL AND closed_at IS NULL";

pub struct Journal {
    db: Mutex<Connection>,
    path: PathBuf,
}

/// Seconds since the epoch, to the millisecond.
pub fn now_s() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as f64 / 1000.0
}

/// FNV-1a, 64 bits: stable across builds (std's hasher is not), so a restart compares with the rows already there.
fn fnv(bytes: &[u8]) -> i64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes { h ^= u64::from(*b); h = h.wrapping_mul(0x0000_0100_0000_01b3); }
    h as i64
}

/// An island without what moves with the clock: `updated`, `ended`, `assistant_work_until`, `guarantee.checked`,
/// and the band's segment lengths.
pub fn settled_view(o: &Map<String, Value>) -> Map<String, Value> {
    let mut v = o.clone();
    for k in ["updated", "ended", super::assistant_work::UNTIL_KEY] { v.remove(k); }
    if let Some(g) = v.get_mut("guarantee").and_then(Value::as_object_mut) { g.remove("checked"); }
    if let Some(parts) = v.get_mut("parts").and_then(Value::as_array_mut) {
        for p in parts.iter_mut().filter(|p| p["type"] == "band") {
            if let Some(segs) = p.get_mut("segments").and_then(Value::as_array_mut) {
                for s in segs.iter_mut() { if let Some(m) = s.as_object_mut() { m.remove("secs"); } }
            }
        }
    }
    v
}

/// The state's fingerprint: its settled view's JSON, hashed.
pub fn fingerprint(o: &Map<String, Value>) -> i64 {
    fnv(&serde_json::to_vec(&Value::Object(settled_view(o))).unwrap_or_default())
}

/// The island's kind: a thread's job island, a plan list, or the islands app's preset (`task` when none).
pub fn kind_of(id: &str, o: &Map<String, Value>) -> String {
    if super::names::thread_of(o).is_some() { return "job".into() }
    if super::plan::list_of(id, Some(o)).is_some() { return "list".into() }
    o.get("preset").and_then(Value::as_str).filter(|p| !p.is_empty()).unwrap_or("task").to_owned()
}

/// Who made the state, as far as its payload says.
pub fn maker_of(o: &Map<String, Value>) -> Value {
    let mut m = Map::new();
    if let Some(t) = super::names::thread_of(o) { m.insert("thread".into(), json!(t)); }
    if let Some(r) = o.get("summaryRun").and_then(Value::as_str).filter(|r| !r.is_empty()) { m.insert("island_agent_run".into(), json!(r)); }
    if let Some(b) = o.get("titleBy").and_then(Value::as_str) { m.insert("named_by".into(), json!(b)); }
    let agent = o.get("parts").and_then(Value::as_array).is_some_and(|p| p.iter().any(|x| x.get(crate::island_agent::OWN_PART).is_some()));
    if agent { m.insert("island_agent".into(), json!(true)); }
    Value::Object(m)
}

fn pack(v: &Value) -> Result<Vec<u8>> {
    Ok(heimdall_archive::zstd::encode_all(&serde_json::to_vec(v)?[..], LEVEL)?)
}

fn unpack(b: &[u8]) -> Result<Value> {
    Ok(serde_json::from_slice(&heimdall_archive::zstd::decode_all(b)?)?)
}

impl Journal {
    /// Opens (or makes) the journal at `path`.
    pub fn open(path: &Path) -> Result<Journal> {
        if let Some(dir) = path.parent() { std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?; }
        let db = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA journal_size_limit=16777216;")?;
        db.execute_batch(SCHEMA)?;
        Ok(Journal { db: Mutex::new(db), path: path.to_owned() })
    }

    /// The journal in Heimdall's data folder `data`.
    pub fn in_data(data: &Path) -> Result<Journal> { Journal::open(&data.join(FILE)) }

    pub fn path(&self) -> &Path { &self.path }

    /// The islands on disk now (`all`, as the watcher read them) at `now`: a new state for each island that is new or
    /// changed (the one before it stamped `changed_at`), and `closed_at` on the open state of each island that went.
    /// Returns how many rows it wrote.
    pub fn observe(&self, all: &[(String, Map<String, Value>)], now: f64) -> Result<usize> {
        let mut db = self.db.lock().unwrap_or_else(|e| e.into_inner());
        let tx = db.transaction()?;
        let open: Vec<(i64, String, i64)> = tx.prepare(OPEN)?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
        let mut wrote = 0;
        for (id, o) in all {
            let fp = fingerprint(o);
            let mine: Vec<&(i64, String, i64)> = open.iter().filter(|r| r.1 == *id).collect();
            if mine.len() == 1 && mine[0].2 == fp { continue }
            for r in &mine { tx.execute("UPDATE states SET changed_at = ?1 WHERE id = ?2 AND changed_at IS NULL", params![now, r.0])?; }
            tx.execute("INSERT INTO states(island, kind, maker, fingerprint, payload, shown_at) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                params![id, kind_of(id, o), maker_of(o).to_string(), fp, pack(&Value::Object(o.clone()))?, now])?;
            wrote += 1;
        }
        for (row, island, _) in open.iter().filter(|r| !all.iter().any(|(id, _)| *id == r.1)) {
            let clicked: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM interactions WHERE island = ?1 AND kind = 'closed' AND at >= ?2)",
                params![island, now - CLICK_CLOSE_S], |r| r.get(0))?;
            tx.execute("UPDATE states SET closed_at = ?1, closed_how = ?2 WHERE id = ?3 AND closed_at IS NULL",
                params![now, if clicked { "click" } else { "app" }, row])?;
            wrote += 1;
        }
        tx.commit()?;
        Ok(wrote)
    }

    /// One response the watcher consumed (a click, an open, a tick, a close, …) at `now`, on the island's state shown
    /// then. A close that comes after the island already went marks that going as his click.
    pub fn interaction(&self, r: &Map<String, Value>, now: f64) -> Result<()> {
        let island = r.get("island").and_then(Value::as_str).unwrap_or("");
        let kind = r.get("kind").and_then(Value::as_str).unwrap_or("");
        let action = r.get("action").map(|a| match a { Value::String(s) => s.clone(), other => other.to_string() });
        self.record(island, kind, action.as_deref(), &Value::Object(r.clone()), now)
    }

    /// Toby's answer on the notch card to a thread's question (one pick per question), at `now`.
    pub fn answer(&self, island: &str, request: &str, picks: &Value, now: f64) -> Result<()> {
        self.record(island, "answer", Some(request), &json!({"island": island, "request": request, "picks": picks}), now)
    }

    fn record(&self, island: &str, kind: &str, action: Option<&str>, payload: &Value, now: f64) -> Result<()> {
        let db = self.db.lock().unwrap_or_else(|e| e.into_inner());
        let state: Option<i64> = db.query_row("SELECT id FROM states WHERE island = ?1 AND shown_at <= ?2 ORDER BY shown_at DESC, id DESC LIMIT 1",
            params![island, now], |r| r.get(0)).optional()?;
        db.execute("INSERT INTO interactions(island, kind, action, at, state_id, payload) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            params![island, kind, action, now, state, pack(payload)?])?;
        // An island the islands app let go untouched (`aged`) was not closed by a click.
        if kind == "closed" && action != Some("aged") {
            db.execute("UPDATE states SET closed_how = 'click' WHERE id = (SELECT id FROM states WHERE island = ?1 AND closed_at IS NOT NULL AND closed_at >= ?2 ORDER BY closed_at DESC LIMIT 1)",
                params![island, now - CLICK_CLOSE_S])?;
        }
        Ok(())
    }

    /// Every state and interaction since `since` (epoch seconds; all when `None`), oldest first, as JSON lines into
    /// `out`: `{"type": "state", …, "payload": {…}}` and `{"type": "interaction", …}`. Returns the lines written.
    pub fn export(&self, since: Option<f64>, out: &mut dyn std::io::Write) -> Result<usize> {
        let db = self.db.lock().unwrap_or_else(|e| e.into_inner());
        let from = since.unwrap_or(f64::MIN);
        let mut rows: Vec<(f64, Value)> = Vec::new();
        let mut st = db.prepare("SELECT id, island, kind, maker, payload, shown_at, changed_at, closed_at, closed_how FROM states WHERE shown_at >= ?1 ORDER BY shown_at, id")?;
        let states = st.query_map([from], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?,
            r.get::<_, Vec<u8>>(4)?, r.get::<_, f64>(5)?, r.get::<_, Option<f64>>(6)?, r.get::<_, Option<f64>>(7)?, r.get::<_, Option<String>>(8)?)))?;
        for s in states {
            let (id, island, kind, maker, payload, shown, changed, closed, how) = s?;
            rows.push((shown, json!({"type": "state", "id": id, "island": island, "kind": kind,
                "maker": serde_json::from_str::<Value>(&maker).unwrap_or(Value::Null), "shown_at": shown, "changed_at": changed,
                "closed_at": closed, "closed_how": how, "payload": unpack(&payload)?})));
        }
        let mut it = db.prepare("SELECT id, island, kind, action, at, state_id, payload FROM interactions WHERE at >= ?1 ORDER BY at, id")?;
        let acts = it.query_map([from], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?,
            r.get::<_, f64>(4)?, r.get::<_, Option<i64>>(5)?, r.get::<_, Vec<u8>>(6)?)))?;
        for a in acts {
            let (id, island, kind, action, at, state, payload) = a?;
            rows.push((at, json!({"type": "interaction", "id": id, "island": island, "kind": kind, "action": action, "at": at,
                "state_id": state, "payload": unpack(&payload)?})));
        }
        rows.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (_, v) in &rows { writeln!(out, "{v}")?; }
        Ok(rows.len())
    }

    /// Rows in each table (states, interactions), for the export's line and tests.
    pub fn counts(&self) -> Result<(i64, i64)> {
        let db = self.db.lock().unwrap_or_else(|e| e.into_inner());
        Ok((db.query_row("SELECT COUNT(*) FROM states", [], |r| r.get(0))?, db.query_row("SELECT COUNT(*) FROM interactions", [], |r| r.get(0))?))
    }
}

/// `Heimdall --islands-journal export [--since YYYY-MM-DD] [--out FILE]`: the journal of Heimdall's data folder as
/// JSON lines, to `FILE` or standard output. Adds and changes no row. Returns the line to print (to standard error, so
/// standard output carries only the lines).
pub fn cli(args: &[String], data: impl FnOnce() -> Result<PathBuf>) -> Result<String> {
    let mut it = args.iter();
    let cmd = it.next().map(String::as_str).unwrap_or("");
    anyhow::ensure!(cmd == "export", "usage: --islands-journal export [--since YYYY-MM-DD] [--out FILE]");
    let (mut since, mut out) = (None, None);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--since" => {
                let d = it.next().context("--since needs a date (YYYY-MM-DD)")?;
                let day = chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").with_context(|| format!("--since {d}: not YYYY-MM-DD"))?;
                let local = day.and_hms_opt(0, 0, 0).context("midnight")?.and_local_timezone(chrono::Local).earliest().context("local midnight")?;
                since = Some(local.timestamp() as f64);
            }
            "--out" => out = Some(PathBuf::from(it.next().context("--out needs a file")?)),
            other => anyhow::bail!("unknown argument {other}"),
        }
    }
    let path = data()?.join(FILE);
    anyhow::ensure!(path.is_file(), "no islands journal at {}", path.display());
    let j = Journal::open(&path)?;
    let n = match &out {
        Some(f) => {
            let mut w = std::io::BufWriter::new(std::fs::File::create(f).with_context(|| format!("create {}", f.display()))?);
            let n = j.export(since, &mut w)?;
            std::io::Write::flush(&mut w)?;
            n
        }
        None => j.export(since, &mut std::io::stdout().lock())?,
    };
    Ok(match out { Some(f) => format!("{n} lines to {}", f.display()), None => format!("{n} lines") })
}

#[cfg(test)]
#[path = "journal_tests.rs"]
mod tests;

impl Journal {
    /// Only the visible status text for this continuous binding. Never return
    /// the stored payload, question, interactions, helpers or attachments.
    pub(crate) fn phone_updates(&self, id: &str, thread: &str, run: &str) -> Result<Vec<(u64, String)>> {
        if run.is_empty() || thread.is_empty() { return Ok(vec![]); }
        let history = {
            let db = self.db.lock().unwrap_or_else(|e| e.into_inner());
            let mut query = db.prepare("SELECT shown_at, closed_at, CASE WHEN length(payload)<=32768 THEN payload END
                FROM states WHERE island=? ORDER BY shown_at DESC,id DESC LIMIT 128")?;
            let rows = query.query_map([id], |r| Ok((r.get::<_,f64>(0)?,r.get::<_,Option<f64>>(1)?,r.get::<_,Option<Vec<u8>>>(2)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut out: Vec<(u64,String)> = vec![];
        for (shown,closed,blob) in history {
            let Some(blob) = blob.filter(|_| closed.is_none()) else { break };
            let Ok(bytes) = heimdall_archive::zstd::bulk::decompress(&blob, 256*1024) else { break };
            let Ok(o) = serde_json::from_slice::<Map<String,Value>>(&bytes) else { break };
            let field = |key| o.get(key).and_then(Value::as_str);
            if crate::remote_jobs::thread_of(&o).as_deref()!=Some(thread)
                || field("boundRun")!=Some(run) || field("jobThread").is_some_and(|t| t!=thread)
                || !crate::remote_jobs::shown(&o) || super::surface::nested(&o) { break; }
            let summary = field("summary").filter(|_| field("summaryRun")==Some(run));
            let Some(text) = summary.or_else(|| field("stage")).map(str::trim).filter(|s| !s.is_empty()) else { continue };
            let at = (shown*1000.).round() as u64;
            if let Some(last) = out.last_mut().filter(|v| v.1==text) { last.0=at; }
            else { out.push((at,text.to_owned())); }
        }
        out.reverse();
        Ok(out)
    }
}
