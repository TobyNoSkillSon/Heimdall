//! Crewmates: permanent workers under Heimdall (Toby, 14 Nov 17:09–17:13: "a persistent worker inside of Heimdall …
//! whenever the T3 Code thread is getting killed … he just wakes up and does stuff. Nothing is ever lost because it's
//! actually with you"; "it's essentially a permanent sub-agent that is always under you").
//!
//! A crewmate is a record Heimdall owns in `<data>/agent/crew.sqlite`: name, role, project folder, model and effort,
//! standing-brief file, schedules, an inbox and a history of every message in and every result out. Its body is a T3
//! thread, one of Heimdall's tasks (`workers`), that never closes itself. The body can be lost (archived, deleted, a
//! crash, a usage limit) and is reopened, resumed or replaced from the record; the record is never lost.
//!
//! Rules this module holds:
//! - Everything reaches a crewmate through here (Toby, 17:13: "I want all of the tasks … to go through you and then to
//!   them"): the agent's `crew_tell`, a project tool's `heimdall --crew tell`, the crewmate's own schedules, and
//!   Heimdall's resume and wake messages. `Workers::crew_guard` refuses every other send, stop or archive of a crew
//!   thread. Each delivery is in the inbox before it is tried, so a failed one is tried again on the next pass.
//! - Every result is recorded (`on_result`). A result of a message the agent sent reaches the agent as any task's
//!   does; a routine one (a schedule, a project tool) reaches it only in the digest (`crew_status`), unless it failed
//!   or asks something of the user.
//! - A turn that failed or was interrupted is resumed once by itself, with one notice; a second failure is reported.
//! - A crewmate that waited on its own sub-agents or background commands is woken when they have all ended and no
//!   turn of it started meanwhile (`WAKE_GRACE_MS`).
/// The account change's refusal without the harness engine (public-t3: the public edition names no other app).
const ACCOUNT_NEEDS_ENGINE: &str = if cfg!(feature = "public") { "ACCOUNT_NEEDS_ENGINE: a crewmate changes account through the harness engine, which is not running" }
    else { "ACCOUNT_NEEDS_ENGINE: a crewmate changes account through the harness engine, which runs in Heimdall T3 only" };
use crate::workers::Workers;
use agent::delivery::DeliveryPermit;
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

/// Inbox sources whose results reach the agent only in the digest.
pub const QUIET_SOURCES: [&str; 4] = ["local", "schedule", REFRESH_SOURCE, UNASSIGNED_SOURCE];
/// Integrated review, 15 Dec: the source of a Report Refresh message (`queue_exact`, the app's `islands::refresh`). A
/// turn it starts is the refresh's own work (the crew's history, never a direct assignment owed its result); a steer of
/// it into a running turn leaves that turn's source as it was, so neither a direct assignment's result nor a routine
/// turn's digest changes because a page was refreshed.
pub const REFRESH_SOURCE: &str = "refresh";
/// A turn on a crewmate's thread that Heimdall neither assigned (`runs` / `sent_runs`) nor owes as a continuation of an
/// outstanding direct assignment (e.g. an unassigned T3 handover/notification after prior work settled, or an external
/// MCP `user_message`): kept in the crew's history, never attributed to an earlier finished `agent` assignment.
pub const UNASSIGNED_SOURCE: &str = "unassigned";
/// One history entry keeps at most this much text.
pub const HISTORY_TEXT: usize = 32 * 1024;
/// A message into a crewmate is at most this long.
pub const MESSAGE_BYTES: usize = 64 * 1024;
/// How long an undelivered exact message's sent text is kept (`CrewStore::queue_exact`).
const EXACT_KEEP_MS: i64 = 24 * 60 * 60 * 1000;
/// What a new thread is given of the history: the last result and the latest entries, within this many bytes.
pub const SUMMARY_BYTES: usize = 8 * 1024;
/// How often each crewmate's thread is read to see it still exists and which account it runs on.
pub const BODY_CHECK_MS: u64 = 10 * 60 * 1000;
/// After the work a crewmate waited on ended, how long T3's own wake turn is given before Heimdall wakes it.
pub const WAKE_GRACE_MS: u64 = 2 * 60 * 1000;
/// A message that failed to reach its crewmate this many times is reported once; it stays in the inbox and is tried
/// again, backing off up to `RETRY_MAX_MS` between tries. Nothing is ever given up.
pub const MAX_ATTEMPTS: i64 = 20;
pub const RETRY_MAX_MS: u64 = 10 * 60 * 1000;
/// The shortest repeat of an `every` schedule.
pub const MIN_EVERY_MIN: u64 = 15;
pub const TITLE_PREFIX: &str = "Crew · ";
/// night1126 crew-switchover: the start of the error a delivery held behind a usage limit returns (`deliver`).
const HELD_ON_LIMIT: &str = "CREW_HELD_ON_LIMIT: ";

/// One crewmate's record.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mate {
    pub name: String,
    pub role: String,
    pub folder: Option<String>,
    pub model: String,
    pub effort: String,
    pub provider: Option<String>,
    pub brief: Option<String>,
    pub thread: Option<String>,
    /// The thread is one of Heimdall's tasks (`Workers::adopt` or a launch); false: the next pass adopts it.
    pub adopted: bool,
    pub paused: bool,
    pub retired_ms: Option<i64>,
    pub last_state: Option<String>,
    pub last_result: Option<String>,
    pub last_ms: Option<i64>,
    /// A thread that was lost, named when its replacement starts.
    pub lost: Option<String>,
}

// ---- night1201 network (bug note 2026-11-30T16-06-00) ----
/// Whether a crewmate's stopped turn (`v`, recorded at `failed_ms`) failed on a network drop that `net` has not seen
/// end since: its resume waits rather than fail into a dead network. `net`: the network of the turn's own provider
/// (`agent::net::for_name(&v.instance)`, review 1201 #1); `None` (a provider with no host of its own) never waits.
pub fn waits_for_network(v: &crate::harness::ThreadView, failed_ms: u64, net: Option<&agent::net::Net>, now_ms: u64) -> bool {
    let Some(net) = net else { return false };
    matches!(crate::harness::classify(v, now_ms), Some(crate::harness::Trouble::Failed { text, .. }) if agent::net::is_network_drop(&text))
        && net.seen(failed_ms, now_ms) != agent::net::Seen::Up
}
/// Whether nothing goes into a crewmate on `provider` (its T3 instance) now: its own provider's host is confirmed down
/// (review 1201 #1: a crewmate on Codex goes on while Anthropic's host is down).
fn offline(provider: Option<&str>) -> bool { provider.is_some_and(agent::net::down_for) }
// ---- end night1201 network ----

/// The crew's store. The local command (`cli`) opens only this, never the T3 client.
pub struct CrewStore {
    db: Mutex<Connection>,
}
const MATE_COLUMNS: &str = "name,role,folder,model,effort,provider,brief,thread,adopted,paused,retired_ms,last_state,last_result,last_ms,lost";
fn mate(r: &rusqlite::Row) -> rusqlite::Result<Mate> {
    Ok(Mate {
        name: r.get(0)?,
        role: r.get(1)?,
        folder: r.get(2)?,
        model: r.get(3)?,
        effort: r.get(4)?,
        provider: r.get(5)?,
        brief: r.get(6)?,
        thread: r.get(7)?,
        adopted: r.get::<_, i64>(8)? != 0,
        paused: r.get::<_, i64>(9)? != 0,
        retired_ms: r.get(10)?,
        last_state: r.get(11)?,
        last_result: r.get(12)?,
        last_ms: r.get(13)?,
        lost: r.get(14)?,
    })
}
fn cut(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}
/// Bug note 2026-12-04T10-54-28: what T3 did with a crew message, from its send answer ("Sent to thread X (steered,
/// running)…", `threads::compact`'s line): the line `crew_tell` gives. None: an answer it cannot read.
fn delivered_how(sent: &str, archived: bool) -> Option<&'static str> {
    let detail = sent.strip_prefix("Sent to thread ")?.split_once(" (")?.1.split(')').next()?;
    Some(match detail.split(", ").next()? {
        "steered" => "went into its running turn",
        "queued" => "was queued behind its running turn (T3 runs it as the next turn, or moves it into this one)",
        "started" if archived => "reopened its archived thread and started a turn",
        "started" => "started a turn in its thread",
        _ => return None,
    })
}
fn one_line(text: &str, max: usize) -> String {
    cut(&text.split_whitespace().collect::<Vec<_>>().join(" "), max)
}
fn now() -> i64 {
    crate::now_ms() as i64
}
impl CrewStore {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p)?;
        }
        let db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
             CREATE TABLE IF NOT EXISTS crew(name TEXT PRIMARY KEY COLLATE NOCASE,role TEXT NOT NULL,folder TEXT,model TEXT NOT NULL,effort TEXT NOT NULL,
               provider TEXT,brief TEXT,thread TEXT,adopted INTEGER NOT NULL DEFAULT 0,paused INTEGER NOT NULL DEFAULT 0,retired_ms INTEGER,
               last_state TEXT,last_result TEXT,last_ms INTEGER,lost TEXT,resume_run TEXT,resume_state TEXT,waiting TEXT,waiting_run TEXT,
               waiting_clear_ms INTEGER,checked_ms INTEGER,created_ms INTEGER NOT NULL,imported INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE IF NOT EXISTS inbox(id INTEGER PRIMARY KEY AUTOINCREMENT,name TEXT NOT NULL COLLATE NOCASE,op TEXT UNIQUE NOT NULL,source TEXT NOT NULL,
               text TEXT NOT NULL,ms INTEGER NOT NULL,state TEXT NOT NULL DEFAULT 'pending',how TEXT,delivered_ms INTEGER,attempts INTEGER NOT NULL DEFAULT 0,
               error TEXT,retry INTEGER NOT NULL DEFAULT 0,composed TEXT,composed_ms INTEGER,next_try_ms INTEGER NOT NULL DEFAULT 0,warned INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE IF NOT EXISTS history(id INTEGER PRIMARY KEY AUTOINCREMENT,name TEXT NOT NULL COLLATE NOCASE,ms INTEGER NOT NULL,kind TEXT NOT NULL,
               source TEXT,run TEXT,text TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS runs(thread TEXT NOT NULL,run TEXT NOT NULL,source TEXT NOT NULL,retry INTEGER NOT NULL DEFAULT 0,PRIMARY KEY(thread,run));
             CREATE TABLE IF NOT EXISTS schedules(id INTEGER PRIMARY KEY AUTOINCREMENT,name TEXT NOT NULL COLLATE NOCASE,every TEXT NOT NULL,message TEXT NOT NULL,
               next_ms INTEGER NOT NULL,last_ms INTEGER,created_ms INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS exact_texts(id INTEGER PRIMARY KEY,text TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS assigned_runs(thread TEXT NOT NULL,run TEXT NOT NULL,ms INTEGER NOT NULL,PRIMARY KEY(thread,run));
             CREATE TABLE IF NOT EXISTS owed_outcome_runs(thread TEXT NOT NULL,run TEXT NOT NULL,ms INTEGER NOT NULL,clear_ms INTEGER,PRIMARY KEY(thread,run));
             CREATE TABLE IF NOT EXISTS continuations(thread TEXT NOT NULL,run TEXT NOT NULL,assignment TEXT NOT NULL,ms INTEGER NOT NULL,PRIMARY KEY(thread,run));
             CREATE INDEX IF NOT EXISTS history_name ON history(name,ms);
             CREATE INDEX IF NOT EXISTS inbox_pending ON inbox(state,id);",
        )?;
        Ok(Self { db: Mutex::new(db) })
    }
    pub(crate) fn cancel_recovery(&self,thread:&str)->Result<()> {
        let db=self.db.lock().unwrap();
        db.execute("UPDATE crew SET resume_run=NULL,resume_state=NULL WHERE thread=?",[thread])?;
        db.execute("UPDATE inbox SET state='refused',how='cancelled by owner' WHERE state='pending' AND retry=1 AND name IN (SELECT name FROM crew WHERE thread=?)",[thread])?;
        Ok(())
    }
    pub fn get(&self, name: &str) -> Result<Option<Mate>> {
        Ok(self.db.lock().unwrap().query_row(&format!("SELECT {MATE_COLUMNS} FROM crew WHERE name=?"), [name.trim()], mate).optional()?)
    }
    fn need(&self, name: &str) -> Result<Mate> {
        self.get(name)?.with_context(|| {
            let names = self.all(false).map(|m| m.iter().map(|m| m.name.clone()).collect::<Vec<_>>().join(", ")).unwrap_or_default();
            format!("NO_CREWMATE: no crewmate is called '{name}'. The crew: {}", if names.is_empty() { "none yet".into() } else { names })
        })
    }
    pub fn all(&self, retired: bool) -> Result<Vec<Mate>> {
        let sql = format!("SELECT {MATE_COLUMNS} FROM crew {} ORDER BY created_ms", if retired { "" } else { "WHERE retired_ms IS NULL" });
        Ok(self.db.lock().unwrap().prepare(&sql)?.query_map([], mate)?.collect::<rusqlite::Result<_>>()?)
    }
    /// The active crewmate whose body `thread` is. Bug note 2026-11-22T17-06-10: a retired crewmate's row keeps its old
    /// thread for a re-add, and that row made the thread a crew thread for good (archive refused with CREW_THREAD naming
    /// "Heimdall public build" and "SocialHub, notes", which crew_status no longer listed). Only an active crewmate's
    /// thread is a crew thread.
    pub fn crewmate_of(&self, thread: &str) -> Result<Option<String>> {
        Ok(self.db.lock().unwrap().query_row("SELECT name FROM crew WHERE thread=? AND retired_ms IS NULL LIMIT 1", [thread], |r| r.get(0)).optional()?)
    }
    /// A new crewmate, or a retired one re-added with its history.
    pub fn add(&self, m: &Mate) -> Result<bool> {
        validate_name(&m.name)?;
        ensure!(!m.role.trim().is_empty(), "role: one line saying what the crewmate does");
        let db = self.db.lock().unwrap();
        let existing: Option<Option<i64>> = db.query_row("SELECT retired_ms FROM crew WHERE name=?", [&m.name], |r| r.get(0)).optional()?;
        if let Some(thread) = &m.thread {
            let other: Option<String> = db.query_row("SELECT name FROM crew WHERE thread=? AND name!=? AND retired_ms IS NULL", params![thread, m.name], |r| r.get(0)).optional()?;
            ensure!(other.is_none(), "CREW_THREAD: {thread} is already {}'s thread", other.unwrap_or_default());
        }
        match existing {
            Some(None) => bail!("CREW_EXISTS: {} is already on the crew; change it with crew_change", m.name),
            Some(Some(_)) => {
                db.execute(
                    "UPDATE crew SET role=?2,folder=?3,model=?4,effort=?5,brief=?6,thread=COALESCE(?7,thread),adopted=CASE WHEN ?7 IS NULL THEN adopted ELSE 0 END,paused=0,retired_ms=NULL WHERE name=?1",
                    params![m.name, m.role, m.folder, m.model, m.effort, m.brief, m.thread],
                )?;
                Ok(false)
            }
            None => {
                db.execute(
                    "INSERT INTO crew(name,role,folder,model,effort,provider,brief,thread,adopted,created_ms) VALUES(?,?,?,?,?,?,?,?,?,?)",
                    params![m.name.trim(), m.role, m.folder, m.model, m.effort, m.provider, m.brief, m.thread, m.adopted as i64, now()],
                )?;
                Ok(true)
            }
        }
    }
    /// Puts a message in a crewmate's inbox under `op` (a replay of the same `op` is the same message). Returns its id.
    /// Only for an existing crewmate that is not retired.
    pub fn queue(&self, name: &str, text: &str, source: &str, op: &str, retry: bool) -> Result<i64> {
        let m = self.need(name)?;
        ensure!(m.retired_ms.is_none(), "CREW_RETIRED: {} is retired; add it again with crew_add to give it work", m.name);
        let text = text.trim();
        ensure!(!text.is_empty(), "message: empty");
        ensure!(text.len() <= MESSAGE_BYTES, "message: {} KB, at most {} KB", text.len() / 1024, MESSAGE_BYTES / 1024);
        let db = self.db.lock().unwrap();
        let inserted = db.execute("INSERT OR IGNORE INTO inbox(name,op,source,text,ms,retry) VALUES(?,?,?,?,?,?)", params![m.name, op, source, text, now(), retry as i64])?;
        // A reused relay action must never acknowledge another assignment as this one's delivery.
        if inserted == 0 && op.starts_with("tell:") {
            ensure!(db.query_row("SELECT name=? AND text=? AND source=? FROM inbox WHERE op=?",
                params![m.name, text, source, op], |r| r.get::<_, bool>(0))?,
                "CREW_ACTION_CONFLICT: this action id already belongs to a different assignment");
        }
        Ok(db.query_row("SELECT id FROM inbox WHERE op=?", [op], |r| r.get(0))?)
    }
    /// Report Refresh (app `islands/refresh.rs`, 15 Dec): a message for `Crew::deliver_exact` only. Its row is never
    /// `pending`, so the crew's pass never takes it and never starts or moves a body for it; one row per `op`.
    ///
    /// `shown` is all the crew keeps of it where anyone reads (the inbox row's text: crew history, `crew_status`, the
    /// Crew island, a new body's handover); `text`, what goes into the body (a one-use key and receipt commands), is
    /// kept apart (`exact_texts`) only until it is delivered (review of 15 Dec).
    ///
    /// Integrated review, 15 Dec: an exact row is a Report Refresh's, never a direct assignment: any `source` but a
    /// routine one is kept as `REFRESH_SOURCE`, so its turn is never owed or told as the crewmate's result.
    pub fn queue_exact(&self, name: &str, shown: &str, text: &str, source: &str, op: &str) -> Result<i64> {
        let source = if QUIET_SOURCES.contains(&source) { source } else { REFRESH_SOURCE };
        let m = self.need(name)?;
        ensure!(m.retired_ms.is_none(), "CREW_RETIRED: {} is retired", m.name);
        let (shown, text) = (shown.trim(), text.trim());
        ensure!(!text.is_empty() && !shown.is_empty(), "message: empty");
        ensure!(text.len() <= MESSAGE_BYTES, "message: {} KB, at most {} KB", text.len() / 1024, MESSAGE_BYTES / 1024);
        let db = self.db.lock().unwrap();
        // The sent text of an exact row that never went is kept a day at most (Report Refresh closes its request within
        // the hour; a repeat after that finds nothing to send and is refused before any send).
        db.execute("DELETE FROM exact_texts WHERE id IN (SELECT id FROM inbox WHERE state='exact' AND ms<?)", [now() - EXACT_KEEP_MS])?;
        db.execute("INSERT OR IGNORE INTO inbox(name,op,source,text,ms,retry,state) VALUES(?,?,?,?,?,0,'exact')", params![m.name, op, source, shown, now()])?;
        let (id, name, state): (i64, String, String) = db.query_row("SELECT id,name,state FROM inbox WHERE op=?", [op], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        ensure!(name.eq_ignore_ascii_case(&m.name), "REPLAY_CONFLICT: operation {op} belongs to another crewmate");
        // A repeat after delivery stores nothing again: the text is gone for good once it went.
        if state == "exact" {
            db.execute("INSERT OR IGNORE INTO exact_texts(id,text) VALUES(?,?)", params![id, text])?;
        }
        Ok(id)
    }
    /// What an exact row sends, while it is undelivered.
    fn exact_text(&self, id: i64) -> Result<Option<String>> {
        Ok(self.db.lock().unwrap().query_row("SELECT text FROM exact_texts WHERE id=?", [id], |r| r.get(0)).optional()?)
    }
    /// An exact row went: marked delivered with `how`, its text dropped, in one transaction.
    fn delivered_exact(&self, id: i64, how: &str) -> Result<()> {
        let db = self.db.lock().unwrap();
        let tx = db.unchecked_transaction()?;
        tx.execute("UPDATE inbox SET state='delivered',how=?,delivered_ms=? WHERE id=?", params![how, now(), id])?;
        tx.execute("DELETE FROM exact_texts WHERE id=?", [id])?;
        tx.commit()?;
        Ok(())
    }
    /// Whether inbox row `id` is a Report Refresh message (`queue_exact`): a send of it held behind background work is
    /// dropped once the request has closed (`Workers::expire_held_refreshes`).
    pub fn refresh_row(&self, id: i64) -> Result<bool> {
        Ok(self.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM inbox WHERE id=? AND state IN ('exact','delivered') AND source=?)", params![id, REFRESH_SOURCE], |r| r.get(0))?)
    }
    /// Whether exact row `id` still keeps its text (tests, diagnostics).
    pub fn exact_kept(&self, id: i64) -> Result<bool> {
        Ok(self.exact_text(id)?.is_some())
    }
    pub fn record(&self, name: &str, kind: &str, source: Option<&str>, run: Option<&str>, text: &str) -> Result<()> {
        self.db.lock().unwrap().execute(
            "INSERT INTO history(name,ms,kind,source,run,text) VALUES(?,?,?,?,?,?)",
            params![name, now(), kind, source, run, cut(text, HISTORY_TEXT)],
        )?;
        Ok(())
    }
    /// Bug note 2026-12-15T04-29-27 (bed-1215): when crewmate `name`'s exact run `run` was recorded as completed with
    /// nothing it still waited on (`Crew::on_result`'s own `out` row, `completed` or `completed: <reply>`), by the newest
    /// record of that run. None when that run has no such record: its outcome is not recorded yet, it ended another way,
    /// or it completed still waiting on sub-jobs (`completed (<what it waits on>)`). Another run's record never counts,
    /// whatever its time (`Mate::last_ms` is any run's, an unrelated wake's included).
    pub fn run_completed_ms(&self, name: &str, run: &str) -> Result<Option<i64>> {
        if run.is_empty() { return Ok(None); }
        let newest: Option<(i64, String)> = self.db.lock().unwrap().query_row(
            "SELECT ms,text FROM history WHERE name=? AND run=? AND kind='out' ORDER BY id DESC LIMIT 1",
            params![name, run], |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional()?;
        Ok(newest.filter(|(_, text)| text == "completed" || text.starts_with("completed: ")).map(|(ms, _)| ms))
    }
    fn set(&self, name: &str, column: &str, value: rusqlite::types::Value) -> Result<()> {
        self.db.lock().unwrap().execute(&format!("UPDATE crew SET {column}=? WHERE name=?"), params![value, name])?;
        Ok(())
    }
    fn text_col(&self, name: &str, column: &str) -> Result<Option<String>> {
        Ok(self.db.lock().unwrap().query_row(&format!("SELECT {column} FROM crew WHERE name=?"), [name], |r| r.get(0)).optional()?.flatten())
    }
    fn int_col(&self, name: &str, column: &str) -> Result<Option<i64>> {
        Ok(self.db.lock().unwrap().query_row(&format!("SELECT {column} FROM crew WHERE name=?"), [name], |r| r.get(0)).optional()?.flatten())
    }
    /// The source a thread's run answers to: the message that started it, else the thread's latest known one.
    /// ---- t3native ---- The source of the thread's latest turn (whom its result goes to): Heimdall T3's harness engine
    /// queues a moved crewmate's resume message with it, so the continuation reports like the turn it continues.
    pub fn latest_source(&self, thread: &str) -> Result<String> {
        Ok(self.run_source(thread, "")?.0)
    }
    /// ---- t3native ---- Whether a message the harness engine queued for `thread`'s crewmate (its request ids start
    /// `heimdall-harness-`) still waits in the inbox: its move's check waits for it (review r3, neon S6).
    pub fn harness_held(&self, thread: &str) -> Result<bool> {
        Ok(self.db.lock().unwrap().query_row(
            "SELECT EXISTS(SELECT 1 FROM inbox i JOIN crew c ON c.name=i.name WHERE c.thread=? AND i.state='pending' AND substr(i.op,1,17)='heimdall-harness-')",
            [thread],
            |r| r.get(0),
        )?)
    }
    /// Exact source row recorded in `runs` for `(thread, run)`, if Heimdall's crew layer delivered that run.
    fn exact_run_source(&self, thread: &str, run: &str) -> Result<Option<(String, bool)>> {
        if run.is_empty() {
            return Ok(None);
        }
        let db = self.db.lock().unwrap();
        let exact: Option<(String, i64)> = db
            .query_row("SELECT source,retry FROM runs WHERE thread=? AND run=?", params![thread, run], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        Ok(exact.map(|(s, retry)| (s, retry != 0)))
    }
    /// Opus review 15 Dec, finding 2: whether inbox message `id`, delivered into `thread`, is a genuine direct
    /// assignment of the agent's, whose run owes the agent one outcome even when it ends empty or `NO_REPLY`: its
    /// `crew_add` or `crew_tell` message (`tell:`), one of its own messages T3 had queued and Heimdall sent again
    /// (`crew-queue:…:again`), or the resume of an assigned run whose failure went unreported because of that resume.
    /// Never a schedule, a project tool, a Report Refresh, a sub-job wake, a re-brief or a lost-thread note: those are
    /// automatic, and their silent ends stay in the crew's history. Read from the message's own operation, never from
    /// owed work, titles or words.
    pub(crate) fn assigns(&self, id: i64, thread: &str) -> Result<bool> {
        let row: Option<(String, String)> = self.db.lock().unwrap().query_row("SELECT op,source FROM inbox WHERE id=?", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        let Some((op, source)) = row else { return Ok(false) };
        if source != "agent" {
            return Ok(false);
        }
        if op.starts_with("tell:") || (op.starts_with("crew-queue:") && op.ends_with(":again")) {
            return Ok(true);
        }
        match op.strip_prefix(&format!("resume:{thread}:")) {
            Some(run) => self.assigned_run(thread, run),
            None => Ok(false),
        }
    }
    /// Run `run` of `thread` answers a genuine direct assignment (`assigns`). Kept a month.
    pub(crate) fn assign_run(&self, thread: &str, run: &str) -> Result<()> {
        if run.is_empty() {
            return Ok(());
        }
        let db = self.db.lock().unwrap();
        db.execute("DELETE FROM assigned_runs WHERE ms<?", [now() - 30 * 86_400_000])?;
        db.execute("INSERT OR IGNORE INTO assigned_runs VALUES(?,?,?)", params![thread, run, now()])?;
        Ok(())
    }
    /// Opus review 15 Dec, finding 2: direct assignment `run` of `thread` (its own run, `assign_run`) answered with nothing
    /// (empty or `NO_REPLY`) while sub-jobs still ran: not news while they run, and its one outcome notice is still owed.
    /// Kept per assignment run, so another assignment on the same long-lived thread neither replaces nor settles it: only
    /// its own notice (`Crew::pass`, when the sub-jobs end and no turn follows) or a turn that explicitly continues it
    /// (`continuation_of`) does.
    fn owe_outcome(&self, thread: &str, run: &str) -> Result<()> {
        self.db.lock().unwrap().execute("INSERT OR IGNORE INTO owed_outcome_runs VALUES(?,?,?,NULL)", params![thread, run, now()])?;
        Ok(())
    }
    /// The assignment runs of `thread` whose outcome notice is still owed (`owe_outcome`), oldest first, each with when
    /// its thread's sub-jobs were last seen all ended and nothing running (`clear_ms`).
    pub fn outcomes_owed(&self, thread: &str) -> Result<Vec<(String, Option<i64>)>> {
        Ok(self.db.lock().unwrap().prepare("SELECT run,clear_ms FROM owed_outcome_runs WHERE thread=? ORDER BY ms,rowid")?
            .query_map([thread], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?)
    }
    /// Whether assignment run `run` of `thread` still owes its outcome notice.
    pub fn outcome_owed(&self, thread: &str, run: &str) -> Result<bool> {
        Ok(self.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM owed_outcome_runs WHERE thread=? AND run=?)", params![thread, run], |r| r.get(0))?)
    }
    fn outcome_clear_at(&self, thread: &str, run: &str, at: Option<i64>) -> Result<()> {
        self.db.lock().unwrap().execute("UPDATE owed_outcome_runs SET clear_ms=? WHERE thread=? AND run=?", params![at, thread, run])?;
        Ok(())
    }
    /// Assignment run `run` of `thread` was told (its own notice, or its continuation's): that one only.
    fn outcome_told(&self, thread: &str, run: &str) -> Result<()> {
        self.db.lock().unwrap().execute("DELETE FROM owed_outcome_runs WHERE thread=? AND run=?", params![thread, run])?;
        Ok(())
    }
    /// Run `run` of `thread` explicitly continues assignment run `assignment` (the crew's sub-job wake or resume naming
    /// it or one of its continuations, or T3's own hand-over turn while it is the thread's one owed and newest
    /// assignment). Kept a month.
    fn continue_run(&self, thread: &str, run: &str, assignment: &str) -> Result<()> {
        let db = self.db.lock().unwrap();
        db.execute("DELETE FROM continuations WHERE ms<?", [now() - 30 * 86_400_000])?;
        db.execute("INSERT OR IGNORE INTO continuations VALUES(?,?,?,?)", params![thread, run, assignment, now()])?;
        Ok(())
    }
    /// The assignment run that run `run` of `thread` explicitly continues (`continue_run`).
    pub fn continuation_of(&self, thread: &str, run: &str) -> Result<Option<String>> {
        Ok(self.db.lock().unwrap().query_row("SELECT assignment FROM continuations WHERE thread=? AND run=?", params![thread, run], |r| r.get(0)).optional()?)
    }
    /// The newest direct assignment run of `thread` (`assign_run`).
    fn newest_assigned(&self, thread: &str) -> Result<Option<String>> {
        Ok(self.db.lock().unwrap().query_row("SELECT run FROM assigned_runs WHERE thread=? ORDER BY ms DESC,rowid DESC LIMIT 1", [thread], |r| r.get(0)).optional()?)
    }
    /// The owed assignment run inbox message `id`, delivered into `thread`, explicitly continues: the crew's own sub-job
    /// wake (`wake:{thread}:{run}`) or resume (`resume:{thread}:{run}`) naming that assignment run, or a run that
    /// continues it.
    fn continued_by(&self, id: i64, thread: &str) -> Result<Option<String>> {
        let op: Option<String> = self.db.lock().unwrap().query_row("SELECT op FROM inbox WHERE id=?", [id], |r| r.get(0)).optional()?;
        let Some(op) = op else { return Ok(None) };
        let Some(named) = op.strip_prefix(&format!("wake:{thread}:")).or_else(|| op.strip_prefix(&format!("resume:{thread}:"))) else { return Ok(None) };
        if self.outcome_owed(thread, named)? {
            return Ok(Some(named.to_owned()));
        }
        Ok(self.continuation_of(thread, named)?.filter(|a| self.outcome_owed(thread, a).unwrap_or(false)))
    }
    /// Whether run `run` of `thread` answers a genuine direct assignment (`assign_run`).
    pub fn assigned_run(&self, thread: &str, run: &str) -> Result<bool> {
        Ok(self.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM assigned_runs WHERE thread=? AND run=?)", params![thread, run], |r| r.get(0))?)
    }
    /// The source a run answers to, using worker-store facts when available (`sent`: Heimdall's `sent_runs`; `start`:
    /// `run_starts.kind`).
    ///
    /// Rules:
    /// 1. An exact row in `runs` always wins.
    /// 2. Without an exact row, old finished `agent` runs never carry forward: only an active owed direct assignment
    ///    (`owed`) attributes an unrecorded run to `"agent"`, and only when Heimdall sent it (`sent`) or T3 started it
    ///    as a background continuation (`start != Some("user_message")`). An external `user_message` (not in `runs` and
    ///    not in `sent_runs`, e.g. an MCP agent wake/supervision) stays `UNASSIGNED_SOURCE` even while work is owed.
    /// 3. Without `owed`, any unrecorded run is `UNASSIGNED_SOURCE`.
    pub(crate) fn run_source_with(&self, thread: &str, run: &str, sent: bool, start: Option<&str>) -> Result<(String, bool)> {
        if let Some(exact) = self.exact_run_source(thread, run)? {
            return Ok(exact);
        }
        if self.owes(thread)? && (sent || start != Some("user_message")) {
            return Ok(("agent".into(), false));
        }
        Ok((UNASSIGNED_SOURCE.into(), false))
    }
    /// Store-only attribution when no `Workers` handle is at hand: exact `runs` row, else `"agent"` only while a direct
    /// assignment is still owed (`owed`), else `UNASSIGNED_SOURCE` (never inherits a settled old `"agent"` source).
    fn run_source(&self, thread: &str, run: &str) -> Result<(String, bool)> {
        self.run_source_with(thread, run, false, None)
    }
    /// Whether run `run` of `thread` answers the agent (its source is not a routine one, `run_source`): its outcome is
    /// someone's to hear, whichever notice carries it (`Workers::refresh_would_carry`).
    pub fn direct_run(&self, thread: &str, run: &str) -> Result<bool> {
        Ok(!QUIET_SOURCES.contains(&self.run_source(thread, run)?.0.as_str()))
    }
    /// Run `run` of `thread` is a Report Refresh's own turn (a resend of held refresh messages, `Workers::held_resends`):
    /// recorded as the refresh's, so it owes nothing and settles nothing (`on_result`).
    pub fn mark_refresh_run(&self, thread: &str, run: &str) -> Result<()> {
        self.set_run_source(thread, run, REFRESH_SOURCE, false, true)
    }
    fn owed_key(thread: &str) -> String {
        format!("owed:{thread}")
    }
    /// A direct assignment (any source but a routine one) went into `thread`: its result is owed to the agent until a
    /// result of the agent's reaches it whole (`on_result`).
    fn owe(&self, thread: &str) -> Result<()> {
        self.db.lock().unwrap().execute("INSERT OR REPLACE INTO meta VALUES(?,?)", params![Self::owed_key(thread), now().to_string()])?;
        Ok(())
    }
    /// Whether a direct assignment into `thread` still waits for its result to reach the agent (tests, diagnostics).
    pub fn owes(&self, thread: &str) -> Result<bool> {
        Ok(self.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM meta WHERE key=?)", [Self::owed_key(thread)], |r| r.get(0))?)
    }
    fn settle_owed(&self, thread: &str) -> Result<()> {
        self.db.lock().unwrap().execute("DELETE FROM meta WHERE key=?", [Self::owed_key(thread)])?;
        Ok(())
    }
    fn set_run_source(&self, thread: &str, run: &str, source: &str, retry: bool, fresh: bool) -> Result<()> {
        let db = self.db.lock().unwrap();
        if fresh {
            db.execute("INSERT OR REPLACE INTO runs VALUES(?,?,?,?)", params![thread, run, source, retry as i64])?;
        } else if retry {
            // A resume that joined a turn: that turn is the retry, so its failure is reported, not resumed again.
            db.execute("INSERT INTO runs VALUES(?1,?2,?3,1) ON CONFLICT(thread,run) DO UPDATE SET retry=1", params![thread, run, source])?;
        }
        if !fresh && source == "agent" {
            // The agent's message joined a routine turn: its result is the agent's to hear.
            db.execute("INSERT INTO runs VALUES(?1,?2,'agent',0) ON CONFLICT(thread,run) DO UPDATE SET source='agent'", params![thread, run])?;
        }
        Ok(())
    }
    pub fn pending(&self) -> Result<Vec<(i64, String, String)>> {
        Ok(self.db.lock().unwrap().prepare("SELECT id,name,source FROM inbox WHERE state='pending' AND next_try_ms<=? ORDER BY id")?.query_map([now()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?)
    }
    /// A crewmate's last `n` results (`history` rows of kind `out`, "state: reply"), newest first, with their time.
    pub fn replies(&self, name: &str, n: usize) -> Result<Vec<(i64, String)>> {
        Ok(self
            .db
            .lock()
            .unwrap()
            .prepare("SELECT ms,text FROM history WHERE name=? AND kind='out' ORDER BY id DESC LIMIT ?")?
            .query_map(params![name, n as i64], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }
    pub fn history_lines(&self, name: &str, since_ms: i64, limit: usize) -> Result<Vec<String>> {
        let rows: Vec<(i64, String, Option<String>, String)> = self
            .db
            .lock()
            .unwrap()
            .prepare("SELECT ms,kind,source,text FROM history WHERE name=? AND ms>=? ORDER BY id DESC LIMIT ?")?
            .query_map(params![name, since_ms, limit as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows
            .into_iter()
            .rev()
            .map(|(ms, kind, source, text)| {
                let what = match (kind.as_str(), source.as_deref()) {
                    ("in", Some("agent")) => "from Heimdall".to_owned(),
                    ("in", Some("local")) => "from a project tool".to_owned(),
                    ("in", Some(s)) => format!("from {s}"),
                    ("out", _) => "result".to_owned(),
                    (k, _) => k.to_owned(),
                };
                format!("{} {what}: {}", clock(ms), one_line(&text, 300))
            })
            .collect())
    }
    /// What a new thread is told of its crewmate's past: the last result whole (within limits) and the latest
    /// entries, oldest first.
    fn summary(&self, name: &str) -> Result<String> {
        let m = self.need(name)?;
        let mut out = String::new();
        if let Some(result) = &m.last_result {
            out.push_str(&format!("Your last result ({}):\n{}\n\n", m.last_ms.map(clock).unwrap_or_default(), cut(result, SUMMARY_BYTES / 2)));
        }
        let lines = self.history_lines(name, 0, 12)?;
        if !lines.is_empty() {
            out.push_str("Your latest history, oldest first:\n");
            let mut kept: Vec<String> = vec![];
            let mut size = out.len();
            for l in lines.iter().rev() {
                // Keep the latest instruction even when it is larger than the entire handover.
                let remaining = SUMMARY_BYTES.saturating_sub(size + 1);
                if remaining < 4 { break }
                let line = if l.len() > remaining { cut(l, remaining - 3) } else { l.clone() };
                size += line.len() + 1;
                kept.push(line);
            }
            kept.reverse();
            out.push_str(&kept.join("\n"));
        }
        Ok(out)
    }
    fn mark(&self, id: i64, state: &str, how: &str) -> Result<()> {
        self.db.lock().unwrap().execute("UPDATE inbox SET state=?,how=?,delivered_ms=? WHERE id=?", params![state, how, now(), id])?;
        Ok(())
    }
    fn inbox(&self, id: i64) -> Result<(String, String, String, String, Option<String>, i64, bool)> {
        Ok(self.db.lock().unwrap().query_row("SELECT name,source,text,state,how,attempts,retry FROM inbox WHERE id=?", [id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get::<_, i64>(6)? != 0))
        })?)
    }
    fn due_schedules(&self, at: i64) -> Result<Vec<(i64, i64)>> {
        let db = self.db.lock().unwrap();
        let mut query = db.prepare("SELECT id,next_ms FROM schedules WHERE next_ms<=?")?;
        let rows = query.query_map([at], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn fire_schedule(&self, sid: i64, next: i64, at: i64) -> Result<()> {
        let mut db = self.db.lock().unwrap();
        // Serialize the eligibility check with removal, pause and other passes.
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let row: Option<(String, String, String)> = tx.query_row(
            "SELECT c.name,s.every,s.message FROM schedules s JOIN crew c ON c.name=s.name
             WHERE s.id=? AND s.next_ms=? AND s.next_ms<=? AND c.paused=0 AND c.retired_ms IS NULL",
            params![sid, next, at], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).optional()?;
        let Some((name, every, message)) = row else { return Ok(()) };
        let text = message.trim();
        ensure!(!text.is_empty() && text.len() <= MESSAGE_BYTES, "invalid schedule message");
        let inserted = tx.execute(
            "INSERT INTO inbox(name,op,source,text,ms) VALUES(?,?,'schedule',?,?) ON CONFLICT(op) DO NOTHING",
            params![name, format!("schedule:{sid}:{next}"), text, at],
        )?;
        if inserted == 1 {
            tx.execute("INSERT INTO history(name,ms,kind,source,text) VALUES(?,?,'event','schedule',?)",
                params![name, at, cut(&format!("schedule {sid} ({every}) fired"), HISTORY_TEXT)])?;
        }
        match next_fire(&every, at)? {
            Some(n) => tx.execute("UPDATE schedules SET next_ms=?,last_ms=? WHERE id=?", params![n, at, sid])?,
            None => tx.execute("DELETE FROM schedules WHERE id=?", [sid])?,
        };
        tx.commit()?;
        Ok(())
    }

    fn schedules(&self, name: &str) -> Result<Vec<(i64, String, String, i64)>> {
        Ok(self.db.lock().unwrap().prepare("SELECT id,every,message,next_ms FROM schedules WHERE name=? ORDER BY next_ms")?.query_map([name], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<rusqlite::Result<_>>()?)
    }
    /// Every crew schedule: (crewmate, id, every, message, next run). For the Crew island and the Scheduled list.
    pub fn all_schedules(&self) -> Result<Vec<(String, i64, String, String, i64)>> {
        Ok(self
            .db
            .lock()
            .unwrap()
            .prepare("SELECT s.name,s.id,s.every,s.message,s.next_ms FROM schedules s JOIN crew c ON c.name=s.name WHERE c.retired_ms IS NULL ORDER BY s.next_ms")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }
    fn meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self.db.lock().unwrap().query_row("SELECT value FROM meta WHERE key=?", [key], |r| r.get(0)).optional()?)
    }
    fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.db.lock().unwrap().execute("INSERT OR REPLACE INTO meta VALUES(?,?)", params![key, value])?;
        Ok(())
    }
}

fn a_is_list(a: &Value) -> bool {
    !matches!(a["action"].as_str(), Some("add" | "remove"))
}
fn validate_name(name: &str) -> Result<()> {
    let n = name.trim();
    ensure!(!n.is_empty() && n.chars().count() <= 40, "name: 1 to 40 characters");
    ensure!(n.chars().all(|c| c.is_alphanumeric() || " -_.,()'".contains(c)), "name: letters, digits, spaces and - _ . , ( ) ' only");
    Ok(())
}
fn clock(ms: i64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_millis_opt(ms).single().map(|t| t.format("%a %d %b %H:%M").to_string()).unwrap_or_default()
}
/// night1126 crew-switchover (bug note 2026-11-24T08-10-45): the account whose usage limit holds `thread`'s queue, if
/// one does: T3 holds every new message of a thread whose latest executed run (queued ones skipped) failed on a usage
/// limit on the account the thread is still on (T3's `usageLimitHoldsQueue`). Once the thread is on another account the
/// old run no longer holds it, so a moved thread's messages go at once. `row`: the thread's shell. Unreadable: None.
async fn held_on_limit(client: &crate::Client, thread: &str, row: &Value) -> Option<String> {
    let on = row["providerInstanceId"].as_str()?;
    let head = client.call("t3_thread_read", json!({"threadId":thread,"view":"activity","limit":1,"maxCharsPerItem":1,"runLimit":10})).await.ok()?;
    let runs = head["recentRuns"].as_array()?;
    let executed = runs
        .iter()
        .filter(|r| r["status"] != "queued" && !(r["status"] == "cancelled" && r["startedAt"].is_null()))
        .max_by_key(|r| r["ordinal"].as_i64().unwrap_or(0))?;
    if executed["status"] != "failed" || executed["providerInstanceId"].as_str() != Some(on) {
        return None;
    }
    let run = executed["runId"].as_str()?;
    let after = head["thread"]["itemCount"].as_i64().map_or(-1, |n| (n - 41).max(-1));
    let read = client.call("t3_thread_read", json!({"threadId":thread,"view":"activity","limit":40,"maxCharsPerItem":600,"runLimit":1,"afterPosition":after})).await.ok()?;
    let error = crate::harness::failure_text(read["items"].as_array().map(Vec::as_slice).unwrap_or_default(), Some(run));
    let view = crate::harness::ThreadView { instance: on.to_owned(), model: String::new(), run: Some(run.to_owned()), state: "failed".into(), error, options: None };
    // The reset as the limit said it when the run stopped ("resets in 73h 1m" counts from then, not from now): past it,
    // nothing holds the message any more. A limit that names no reset holds nothing here (T3 decides, as before).
    let stopped = executed["completedAt"].as_str().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).map_or(now(), |t| t.timestamp_millis());
    match crate::harness::classify(&view, stopped.max(0) as u64) {
        Some(crate::harness::Trouble::UsageLimit { reset_ms: Some(reset), .. }) if (reset as i64) > now() => Some(on.to_owned()),
        _ => None,
    }
}
/// "not found" and the like: the thread no longer exists in T3.
pub fn gone(error: &str) -> bool {
    let e = error.to_lowercase();
    ["thread not found", "unknown thread", "no such thread", "thread_not_found"].iter().any(|p| e.contains(p))
        || (e.contains("thread") && (e.contains("does not exist") || e.contains("was deleted")))
}

// ---- schedules ----
/// When a schedule next fires after `after_ms`. Forms: `daily HH:MM`, `weekdays HH:MM`, `weekly <mon…sun> HH:MM`,
/// `every N min` / `every N h` (at least `MIN_EVERY_MIN`), `once YYYY-MM-DD HH:MM`. None: a `once` already past.
pub fn next_fire(every: &str, after_ms: i64) -> Result<Option<i64>> {
    use chrono::{Datelike, Local, NaiveTime, TimeZone, Timelike};
    let words: Vec<String> = every.split_whitespace().map(str::to_lowercase).collect();
    let after = Local.timestamp_millis_opt(after_ms).single().context("time")?;
    let hm = |s: &str| -> Result<NaiveTime> { NaiveTime::parse_from_str(s, "%H:%M").with_context(|| format!("'{s}': a time is HH:MM")) };
    let at_day = |day: chrono::NaiveDate, t: NaiveTime| Local.from_local_datetime(&day.and_time(t)).earliest().map(|d| d.timestamp_millis());
    let next_matching = |t: NaiveTime, ok: &dyn Fn(chrono::Weekday) -> bool| -> Option<i64> {
        (0..9).map(|d| after.date_naive() + chrono::Days::new(d)).filter(|d| ok(d.weekday())).filter_map(|d| at_day(d, t)).find(|ms| *ms > after_ms)
    };
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let next = match words.as_slice() {
        ["daily", t] => next_matching(hm(t)?, &|_| true),
        ["weekdays", t] => next_matching(hm(t)?, &|d| d.number_from_monday() <= 5),
        ["weekly", day, t] => {
            let wd: chrono::Weekday = day.parse().map_err(|_| anyhow::anyhow!("'{day}': a day is mon, tue, … sun"))?;
            next_matching(hm(t)?, &|d| d == wd)
        }
        ["every", n, unit] => {
            let n: u64 = n.parse().context("every: a whole number")?;
            let min = match *unit {
                "min" | "mins" | "minute" | "minutes" | "m" => n,
                "h" | "hour" | "hours" => n * 60,
                _ => bail!("every N min or every N h"),
            };
            ensure!(min >= MIN_EVERY_MIN, "every: at least {MIN_EVERY_MIN} minutes");
            let _ = after.minute();
            Some(after_ms + (min * 60_000) as i64)
        }
        ["once", date, t] => {
            let day = chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").context("once: a date is YYYY-MM-DD")?;
            at_day(day, hm(t)?).filter(|ms| *ms > after_ms)
        }
        _ => bail!("when: daily HH:MM, weekdays HH:MM, weekly <mon…sun> HH:MM, every N min|h, or once YYYY-MM-DD HH:MM"),
    };
    Ok(next)
}

/// The crew layer: the store plus Heimdall's T3 tasks.
pub struct Crew {
    pub store: CrewStore,
    workers: Weak<Workers>,
    /// One delivery at a time: the agent's tools and the pass never send the same message twice.
    deliver: tokio::sync::Mutex<()>,
    /// `WAKE_GRACE_MS`, `BODY_CHECK_MS` and the first retry's wait (30 s); tests shorten them (`set_timing`).
    timing: Mutex<(u64, u64, u64)>,
}
impl Crew {
    /// Opens the crew's store and attaches it to `workers` (`Workers::set_crew`).
    pub fn open(path: &Path, workers: &Arc<Workers>) -> Result<Arc<Self>> {
        let crew = Arc::new(Self { store: CrewStore::open(path)?, workers: Arc::downgrade(workers), deliver: tokio::sync::Mutex::new(()), timing: Mutex::new((WAKE_GRACE_MS, BODY_CHECK_MS, 30_000)) });
        workers.set_crew(crew.clone());
        // Review 22 Nov N9: a move said ("moving to …") before a restart is asked again, a taken-back one dropped again.
        if let Err(e) = crew.restore_asks() { eprintln!("t3: asked moves not restored: {e:#}"); }
        Ok(crew)
    }
    /// Whether this crew is the one attached to `w` (its owner): a crew store opened for other workers is foreign.
    pub(crate) fn attached_to(&self, w: &Workers) -> bool {
        std::ptr::eq(self.workers.as_ptr(), w)
    }
    // ---- fix-rest (review 22 Nov N9): an account ask outlives a restart ----
    fn ask_key(thread: &str) -> String { format!("asked:{thread}") }
    fn restore_asks(&self) -> Result<()> {
        let kept: Vec<(String, String)> = self.store.db.lock().unwrap().prepare("SELECT substr(key,7),value FROM meta WHERE key LIKE 'asked:%' AND value<>''")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        for (thread, value) in kept {
            match serde_json::from_str::<crate::harness::Asked>(&value) {
                Ok(ask) => crate::harness::ask_move(&thread, ask),
                Err(_) => crate::harness::drop_move(&thread),
            }
        }
        Ok(())
    }
    /// A move the engine made or refused no longer waits in the store.
    fn forget_settled_asks(&self, mates: &[Mate]) -> Result<()> {
        for thread in mates.iter().filter_map(|m| m.thread.as_deref()) {
            let key = Self::ask_key(thread);
            if self.store.meta(&key)?.is_some_and(|v| v.starts_with('{')) && crate::harness::asked_move(thread).is_none() {
                self.store.set_meta(&key, "")?;
            }
        }
        Ok(())
    }
    // ---- end fix-rest ----
    /// Tests: every schedule comes due `by_ms` earlier.
    #[doc(hidden)]
    pub fn shift_schedules_for_tests(&self, by_ms: i64) {
        self.store.db.lock().unwrap().execute("UPDATE schedules SET next_ms=next_ms-?", [by_ms]).unwrap();
    }
    pub fn set_timing(&self, wake_grace_ms: u64, body_check_ms: u64) {
        let mut t = self.timing.lock().unwrap();
        (t.0, t.1, t.2) = (wake_grace_ms, body_check_ms, 0);
    }
    fn w(&self) -> Result<Arc<Workers>> {
        self.workers.upgrade().context("T3_UNAVAILABLE: the T3 workers are gone")
    }
    /// The agent's crew tools.
    pub async fn tool(&self, name: &str, a: Value, op: &str, permit: &DeliveryPermit) -> Result<String> {
        permit.check()?;
        // A replay of the same call answers as the first time (crew_tell is keyed by its inbox row instead; reads
        // are read again).
        let key = format!("op:{op}");
        let kept = !matches!(name, "crew_tell" | "crew_status") && !(name == "crew_schedule" && a_is_list(&a));
        if kept {
            if let Some(done) = self.store.meta(&key)? {
                return Ok(done);
            }
        }
        let out = self.tool_once(name, a, op, permit).await?;
        if kept {
            self.store.set_meta(&key, &out)?;
        }
        Ok(out)
    }
    async fn tool_once(&self, name: &str, a: Value, op: &str, permit: &DeliveryPermit) -> Result<String> {
        let s = |k: &str| a[k].as_str().map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned);
        match name {
            "crew_add" => self.add(&a, op, permit).await,
            "crew_tell" => {
                let who = s("name").context("name missing")?;
                let message = s("message").context("message missing")?;
                let id = self.store.queue(&who, &message, "agent", &format!("tell:{op}"), false)?;
                self.deliver(id, permit).await
            }
            "crew_status" => self.status(s("name").as_deref(), a["days"].as_u64(), a["replies"].as_u64()),
            "crew_change" => self.change(&a, op, permit).await,
            "crew_schedule" => self.schedule(&a),
            "crew_retire" => self.retire(&s("name").context("name missing")?, s("reason").as_deref(), op, permit).await,
            other => bail!("unknown crew tool {other}"),
        }
    }
    async fn add(&self, a: &Value, op: &str, permit: &DeliveryPermit) -> Result<String> {
        let s = |k: &str| a[k].as_str().map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned);
        let name = s("name").context("name missing")?;
        let folder = match s("folder") {
            Some(f) => {
                let p = PathBuf::from(&f);
                ensure!(p.is_absolute() && p.is_dir(), "folder: {f} is not an existing absolute folder");
                Some(f)
            }
            None => None,
        };
        let m = Mate {
            name: name.clone(),
            role: one_line(&s("role").context("role missing")?, 300),
            folder,
            model: s("model").unwrap_or_else(default_model),
            effort: s("effort").unwrap_or_else(default_effort),
            brief: s("brief"),
            thread: s("thread"),
            ..Default::default()
        };
        // A replay after a crash between the record and the answer: the record stands; its first message is keyed by
        // this op too, so it is queued once.
        let fresh = match self.store.meta(&format!("adding:{op}"))? {
            Some(f) => f == "1",
            None => {
                let f = self.store.add(&m)?;
                self.store.set_meta(&format!("adding:{op}"), if f { "1" } else { "0" })?;
                self.store.record(&name, "event", None, None, &format!("{} as: {}", if f { "added" } else { "re-added" }, m.role))?;
                f
            }
        };
        // Review 23 Nov: a re-added crewmate keeps its old thread only while T3 still has it unarchived (retiring
        // archives it): an archived or deleted body would take its messages nowhere, so it starts a fresh one.
        let mut kept = None;
        if !fresh && m.thread.is_none() {
            if let Some(old) = self.store.get(&name)?.and_then(|x| x.thread) {
                let read = self.w()?.client.call("t3_thread_read", json!({"threadId":old,"limit":1,"maxCharsPerItem":1,"runLimit":1})).await;
                let dead = match &read {
                    Ok(r) => r["thread"]["archived"] == true,
                    Err(e) => gone(&format!("{e:#}")),
                };
                if dead {
                    self.store.db.lock().unwrap().execute("UPDATE crew SET thread=NULL,adopted=0 WHERE name=?", [&name])?;
                    self.w()?.forget(&old)?;
                    crate::harness::drop_move(&old);
                    self.store.record(&name, "event", None, None, &format!("its old thread {old} is archived or gone; a fresh one starts with its next message"))?;
                } else {
                    kept = Some(old);
                }
            }
        }
        let mut out = format!(
            "Crewmate {name} {}: {} · {} {}{}.",
            if fresh { "added" } else { "re-added with its history" },
            m.role,
            m.model,
            m.effort,
            m.folder.as_deref().map(|f| format!(" · {f}")).unwrap_or_default()
        );
        if let Some(thread) = &m.thread {
            match self.adopt(&name, thread).await {
                Ok(()) => out.push_str(&format!(" Its body is thread {thread}.")),
                Err(e) => out.push_str(&format!(" Thread {thread} is not adopted yet ({e:#}); the next pass tries again.")),
            }
        }
        match s("message") {
            Some(message) => {
                let id = self.store.queue(&name, &message, "agent", &format!("tell:{op}"), false)?;
                out.push(' ');
                out.push_str(&self.deliver(id, permit).await?);
            }
            None if m.thread.is_none() && kept.is_none() => out.push_str(" Its thread starts with its first message (crew_tell)."),
            None if m.thread.is_none() => out.push_str(&format!(" Its body is still thread {}.", kept.unwrap_or_default())),
            None => {}
        }
        Ok(out)
    }
    /// Makes `thread` the body of `name`: one of Heimdall's tasks from now on.
    ///
    /// Bug note 2026-11-22T17-06-10: a move to another thread overwrote the record's thread and left the old body
    /// followed as a crew task, and a retired crewmate's row could still hold the thread it moved to or from. Now the
    /// move refuses a thread another active crewmate holds, takes the thread off any retired row (one thread, one
    /// crewmate), and releases the old body: no longer followed, no move asked for it, nothing routed to it, and free to
    /// be archived like any other thread.
    async fn adopt(&self, name: &str, thread: &str) -> Result<()> {
        let w = self.w()?;
        let m = self.store.need(name)?;
        if let Some(other) = self.store.crewmate_of(thread)?.filter(|o| !o.eq_ignore_ascii_case(&m.name)) {
            bail!("CREW_THREAD: {thread} is already {other}'s thread");
        }
        let r = w.client.call("t3_thread_read", json!({"threadId":thread,"limit":1,"maxCharsPerItem":1,"runLimit":1})).await?;
        let title = r["thread"]["title"].as_str().map(str::to_owned).unwrap_or_else(|| format!("{TITLE_PREFIX}{name}"));
        w.adopt_thread(&r["thread"], m.folder.as_deref().unwrap_or(""), &title)?;
        let retired: Vec<String> = {
            let db = self.store.db.lock().unwrap();
            let names = db
                .prepare("SELECT name FROM crew WHERE thread=?1 AND name!=?2 AND retired_ms IS NOT NULL")?
                .query_map(params![thread, m.name], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            db.execute("UPDATE crew SET thread=NULL,adopted=0 WHERE thread=?1 AND name!=?2 AND retired_ms IS NOT NULL", params![thread, m.name])?;
            db.execute("UPDATE crew SET thread=?,adopted=1,provider=?,checked_ms=? WHERE name=?", params![thread, r["thread"]["providerInstanceId"].as_str(), now(), m.name])?;
            names
        };
        for old in &retired {
            self.store.record(old, "event", None, None, &format!("thread {thread} is {}'s body now", m.name))?;
        }
        self.store.record(&m.name, "event", None, None, &format!("thread {thread} is its body"))?;
        if let Some(old) = m.thread.as_deref().filter(|o| *o != thread) {
            self.release(&m.name, old)?;
        }
        Ok(())
    }
    /// `old` is no longer `name`'s body (it moved to another thread): Heimdall stops following it as a crew task, any
    /// move asked for it is taken back, and nothing is routed to it. The thread itself stays in T3, to be archived.
    fn release(&self, name: &str, old: &str) -> Result<()> {
        // Still another active crewmate's body (two rows on one thread from before this fix): theirs, kept.
        if self.store.crewmate_of(old)?.is_some() {
            return Ok(());
        }
        self.w()?.forget(old)?;
        crate::harness::drop_move(old);
        if self.store.meta(&Self::ask_key(old))?.is_some() {
            self.store.set_meta(&Self::ask_key(old), "dropped")?;
        }
        eprintln!("t3: crewmate {name} moved off thread {old}; the old thread is released");
        self.store.record(name, "event", None, None, &format!("released its old thread {old}"))
    }
    /// The standing words above a new thread's first message.
    fn intro(&self, m: &Mate) -> String {
        let names = agent::identity::current();
        let (me, user) = (names.assistant.clone(), agent::identity::user());
        let brief = match &m.brief {
            Some(b) if Path::new(b).exists() => format!("Your standing brief is {b}. Read it first."),
            Some(b) => format!("Your standing brief is {b}; it does not exist yet. Write it before other work: what you own, how you run it, where its state lives, your routines."),
            None => "You have no standing brief file yet. Write one in your project folder (WORKER.md) before other work: what you own, how you run it, where its state lives, your routines, and tell me its path.".into(),
        };
        format!(
            "You are {name}, one of {me}'s crewmates: a permanent worker under {me}, who is {user}'s assistant and your only contact.\n\
             Your role: {role}\n\
             {folder}{brief}\n\n\
             How you work:\n\
             - Every message reaches you through {me}: from {me} itself, from one of {user}'s project tools on the Mac, from your own schedule, or {me}'s resume and wake notes. Each says which.\n\
             - Act on your own inside your project under the standing rules: nothing published, sent, bought or deleted of {user}'s without {user}'s yes.\n\
             - Never address {user} directly: no speech, no pages opened for {user}, no questions in T3. Whatever needs {user} goes in your final reply as one plain question with your default; {me} decides what {user} hears and when.\n\
             - Your thread stays open between messages; you are not closed after a reply, and {me} keeps your history.\n\
             - End every turn with a short report: what you did, what is still running, what needs {user}. If you start a background job or a sub-task you will report on, say so; {me} wakes you when it ends.",
            name = m.name,
            role = m.role,
            folder = m.folder.as_deref().map(|f| format!("Your project folder: {f}\n")).unwrap_or_default(),
        )
    }
    /// How a message is put to the crewmate, by where it came from.
    fn framed(source: &str, text: &str) -> String {
        match source {
            "local" => format!("From one of the project's tools on the Mac (passed on by Heimdall):\n{text}"),
            "schedule" => format!("Your schedule (passed on by Heimdall):\n{text}"),
            _ => text.to_owned(),
        }
    }
    /// Delivers inbox message `id` into its crewmate's thread: into its running turn, as a new turn, into its
    /// reopened archived thread, or into a new thread started from its brief and history when the old one is gone. A
    /// message that cannot go now stays pending for the next pass. Returns the line that says which happened.
    pub async fn deliver(&self, id: i64, permit: &DeliveryPermit) -> Result<String> {
        let _one = self.deliver.lock().await;
        let (name, source, text, state, how, attempts, retry) = self.store.inbox(id)?;
        if state != "pending" {
            return Ok(how.unwrap_or_else(|| format!("Message {id} to {name}: {state}.")));
        }
        let m = self.store.need(&name)?;
        if m.retired_ms.is_some() {
            self.store.mark(id, "refused", "retired")?;
            return Ok(format!("Not delivered: {name} is retired."));
        }
        if m.paused {
            return Ok(format!("Held for {name}, which is paused; it goes when crew_change unpauses it."));
        }
        let message = Self::framed(&source, &text);
        let w = self.w()?;
        if let Some(thread)=m.thread.as_deref() {
            if let Some((mode,at))=w.job_hold(thread)? {
                if mode=="stopped" || (mode=="stop" && crate::now_ms().saturating_sub(at)>=90_000) {
                    return Ok(format!("{name} stopped. Message held. The stopped job cannot receive messages."));
                }
                return Ok(format!("Held for {name} until Play."))
            }
        }
        // `landed`: the message itself started or went into the run named (not held behind background work, not left
        // in T3's queue), so that run answers it (`CrewStore::assign_run`).
        let result: Result<(String, String, Option<String>, bool, bool)> = async {
            let Some(thread) = m.thread.clone() else {
                let (thread, run) = self.start(&m, id, &message, permit).await?;
                return Ok((format!("started its thread {thread}"), thread, run, true, true));
            };
            let read = w.client.call("t3_thread_read", json!({"threadId":thread,"limit":1,"maxCharsPerItem":1,"runLimit":1})).await;
            let row = match read {
                Err(e) if gone(&format!("{e:#}")) => {
                    self.lose(&m.name, &thread, "gone from T3")?;
                    let m = self.store.need(&name)?;
                    let (new, run) = self.start(&m, id, &message, permit).await?;
                    return Ok((format!("its thread {thread} was gone, so it started a new one ({new}) from its brief and history"), new, run, true, true));
                }
                Err(e) => return Err(e),
                Ok(r) => r["thread"].clone(),
            };
            if w.task_row(&thread)?.is_none() {
                w.adopt_thread(&row, m.folder.as_deref().unwrap_or(""), row["title"].as_str().unwrap_or(&format!("{TITLE_PREFIX}{name}")))?;
            }
            // ---- night1126 crew-switchover (bug notes 2026-11-24T08-10-45, 08-06-35) ----
            // A thread whose last turn stopped on a usage limit: T3 holds every message sent to it behind that turn
            // (its queue waits for the limit to reset on that account), where Toby saw "could not send queued message"
            // and nobody could send it. The message waits in the inbox instead, while the harness engine moves the
            // thread to an account with quota; it goes on the first pass after the move (or after the reset).
            // Archived too (review 26 Nov): an idle crew thread may now be archived, and reopening one whose last turn
            // stopped on a limit would send straight into T3's held queue again.
            if !row["activeRunId"].is_string() && matches!(row["status"].as_str(), Some("failed" | "queued")) {
                if let Some(account) = held_on_limit(&w.client, &thread, &row).await {
                    bail!("{HELD_ON_LIMIT}{}", crate::harness::name(&account));
                }
            }
            // ---- end night1126 crew-switchover ----
            let archived = row["archived"] == true;
            // Bug note 2026-12-04T10-54-28 (Toby, 10:54: "you're queuing messages to the work instead of actually steer
            // them"): into a running turn a message goes as a steer, never T3's automatic choice, which queued the
            // 10:34:06 message behind a turn still starting. And the line says what T3 did, not what the thread looked
            // like before the send ("went into its running turn" was a snapshot taken before T3 queued it).
            let running = !archived && row["activeRunId"].is_string();
            let mut args = json!({"threadId":thread,"message":message});
            if running {
                args["mode"] = json!("steer");
            }
            let before = w.task_row(&thread)?.and_then(|r| r.0);
            let mut sent = w.execute_inner("t3_thread_send", args, &format!("crew-send:{id}"), permit).await;
            if running {
                if let Err(e) = &sent {
                    // Only T3's own refusal (no running turn takes a steer): a lost answer or an uncertain one may
                    // have landed, and a second send would say it twice.
                    let text = format!("{e:#}");
                    if !gone(&text) && text.contains("T3_TOOL_FAILED") && text.contains("thread_not_sendable") {
                        // The turn ended meanwhile (no running turn takes a steer): the usual send starts one.
                        eprintln!("crew: steer into {thread} refused ({}); sent the usual way", one_line(&format!("{e:#}"), 200));
                        sent = w.execute_inner("t3_thread_send", json!({"threadId":thread,"message":message}), &format!("crew-send:{id}:auto"), permit).await;
                    }
                }
            }
            let how = sent.as_deref().ok().and_then(|s| delivered_how(s, archived)).unwrap_or(if archived {
                "reopened its archived thread and started a turn"
            } else if running {
                "went into its running turn"
            } else {
                "started a turn in its thread"
            });
            if let Err(e) = &sent {
                if gone(&format!("{e:#}")) {
                    self.lose(&m.name, &thread, "gone from T3")?;
                    let m = self.store.need(&name)?;
                    let (new, run) = self.start(&m, id, &message, permit).await?;
                    return Ok((format!("its thread {thread} was gone, so it started a new one ({new}) from its brief and history"), new, run, true, true));
                }
            }
            let sent = sent?;
            let landed = !sent.starts_with("Held for") && !how.starts_with("was queued");
            let after = w.task_row(&thread)?.and_then(|r| r.0);
            let fresh = after.is_some() && after != before;
            Ok((how.to_owned(), thread, after, fresh, landed))
        }
        .await;
        match result {
            Ok((how, thread, run, fresh, landed)) => {
                if let Some(run) = &run {
                    self.store.set_run_source(&thread, run, &source, retry, fresh)?;
                    // Opus review 15 Dec, finding 2: the run a genuine direct assignment went into owes it one outcome.
                    if landed && self.store.assigns(id, &thread)? {
                        self.store.assign_run(&thread, run)?;
                    }
                    if let Some(assignment) = if landed { self.store.continued_by(id, &thread)? } else { None } {
                        self.store.continue_run(&thread, run, &assignment)?;
                    }
                }
                // A direct assignment (the agent's crew_tell, its re-brief, a resume or wake of one): its result is the
                // agent's however routine turns interleave with it (`run_source`).
                if !QUIET_SOURCES.contains(&source.as_str()) {
                    self.store.owe(&thread)?;
                }
                let line = format!("Told {name}: {how}. Its result {}.", if QUIET_SOURCES.contains(&source.as_str()) { "goes into the crew's history" } else { "arrives as a notice" });
                self.store.mark(id, "delivered", &line)?;
                self.store.record(&name, "in", Some(&source), run.as_deref(), &text)?;
                Ok(line)
            }
            // night1126 crew-switchover: held behind a usage limit is no failed try; it goes once the thread moved.
            Err(e) if format!("{e:#}").starts_with(HELD_ON_LIMIT) => {
                let account = format!("{e:#}")[HELD_ON_LIMIT.len()..].to_owned();
                Ok(format!("Held for {name}: its last turn stopped on {account}'s usage limit, and T3 would only queue this behind it. It stays in {name}'s inbox and goes as soon as Heimdall has moved {name} to an account with quota (or the limit resets)."))
            }
            Err(e) => {
                let attempts = attempts + 1;
                let error = one_line(&format!("{e:#}"), 300);
                let base = self.timing.lock().unwrap().2;
                let wait = base.saturating_mul(1 << attempts.min(8)).min(RETRY_MAX_MS) as i64;
                self.store.db.lock().unwrap().execute("UPDATE inbox SET attempts=?,error=?,next_try_ms=? WHERE id=?", params![attempts, error, now() + wait, id])?;
                let warned: bool = self.store.db.lock().unwrap().query_row("SELECT warned FROM inbox WHERE id=?", [id], |r| r.get::<_, i64>(0))? != 0;
                if attempts >= MAX_ATTEMPTS && !warned {
                    self.store.db.lock().unwrap().execute("UPDATE inbox SET warned=1 WHERE id=?", [id])?;
                    self.store.record(&name, "event", Some(&source), None, &format!("a message has not gone after {attempts} tries: {error}"))?;
                    let text = format!("Crew: a message to {name} has not gone after {attempts} tries ({error}); it stays in its inbox and is tried every few minutes. It is: {}", one_line(&text, 400));
                    w.actions.enqueue(&format!("crew:undelivered:{id}"), &text, permit)?;
                    let _ = w.actions.drain(permit);
                }
                Ok(format!("Queued for {name}: it could not go now ({error}). It stays in {name}'s inbox and goes on Heimdall's next pass."))
            }
        }
    }
    /// Report Refresh (app `islands/refresh.rs`, 15 Dec): inbox message `id` (`queue_exact`) into `thread` only, which
    /// must still be its crewmate's current, unarchived, unheld body: a steer into its running turn or a turn of its own
    /// (`Workers::execute_inner`'s choice, kept per operation). It never starts, replaces, reopens or follows a body:
    /// anything else is refused before a send. `CREW_EXACT_GONE:` names a body that is no longer there to take it
    /// (retired, another thread now, archived, gone from T3); `CREW_EXACT:` anything else (paused, held until Play, a
    /// usage limit, unreadable). Every try is the same T3 operation (`crew-send:{id}`), so a repeat after an unknown
    /// outcome never sends twice; once delivered, a repeat answers as the first time.
    ///
    /// What the crew keeps of it (history, `crew_status`, the Crew island) is the row's shown text, never the sent text
    /// with its key and commands (`queue_exact`).
    pub async fn deliver_exact(&self, id: i64, thread: &str, permit: &DeliveryPermit) -> Result<String> {
        let _one = self.deliver.lock().await;
        let (name, source, shown, state, how, _, _) = self.store.inbox(id)?;
        if state == "delivered" {
            return Ok(how.unwrap_or_default());
        }
        ensure!(state == "exact", "CREW_EXACT: message {id} to {name} is {state}");
        // A row queued before exact rows were kept as the refresh's (`queue_exact`) is one all the same.
        let source = if QUIET_SOURCES.contains(&source.as_str()) { source } else { REFRESH_SOURCE.to_owned() };
        let text = self.store.exact_text(id)?.with_context(|| format!("CREW_EXACT: message {id} to {name} has nothing left to send"))?;
        let m = self.store.need(&name)?;
        ensure!(m.retired_ms.is_none(), "CREW_EXACT_GONE: {name} is retired");
        ensure!(!m.paused, "CREW_EXACT: {name} is paused");
        ensure!(m.thread.as_deref() == Some(thread), "CREW_EXACT_GONE: {thread} is no longer {name}'s thread");
        let w = self.w()?;
        ensure!(w.job_hold(thread)?.is_none(), "CREW_EXACT: {name} is held until Play");
        let row = match w.client.call("t3_thread_read", json!({"threadId":thread,"limit":1,"maxCharsPerItem":1,"runLimit":1})).await {
            Err(e) if gone(&format!("{e:#}")) => bail!("CREW_EXACT_GONE: {name}'s thread {thread} is gone from T3"),
            Err(e) => return Err(e),
            Ok(r) => r["thread"].clone(),
        };
        ensure!(row.is_object(), "CREW_EXACT: {name}'s thread {thread} could not be read");
        ensure!(row["archived"] != true, "CREW_EXACT_GONE: {name}'s thread {thread} is archived");
        if !row["activeRunId"].is_string() && matches!(row["status"].as_str(), Some("failed" | "queued")) {
            if let Some(account) = held_on_limit(&w.client, thread, &row).await {
                bail!("CREW_EXACT: {name}'s last turn stopped on {}'s usage limit", crate::harness::name(&account));
            }
        }
        let before = w.task_row(thread)?.and_then(|r| r.0);
        let op = format!("crew-send:{id}");
        // A send T3 already took under this operation (its steer, or the steer's usual-way fallback) whose bookkeeping
        // below never finished: its answer, never a second send (the workers' held-send check comes before their
        // replay check, so a repeat while other messages wait there would hold this one again).
        let done = [op.clone(), format!("{op}:auto")].iter().find_map(|o| w.op_result(o).ok().flatten()).and_then(|v| v.as_str().map(str::to_owned));
        let sent = match done {
            Some(sent) => sent,
            None => w.execute_inner("t3_thread_send", json!({"threadId":thread,"message":Self::framed(&source, &text)}), &op, permit).await?,
        };
        // Its own turn's result goes to the crew's history; a steer leaves the running turn's result where it went.
        let line = if sent.starts_with("Held for") { sent.clone() } else {
            let how = delivered_how(&sent, false).unwrap_or("went into its thread");
            if how.starts_with("went into its running turn") {
                format!("Told {name}: {how}. That turn's result goes where it went before.")
            } else {
                format!("Told {name}: {how}. Its result goes into the crew's history.")
            }
        };
        // Marked first, so nothing after the send can make a repeat send it again (a repeat answers `line`).
        self.store.delivered_exact(id, &line)?;
        let after = w.task_row(thread)?.and_then(|r| r.0);
        let fresh = after.is_some() && after != before;
        // Integrated review, 15 Dec: a turn of its own answers the refresh (`REFRESH_SOURCE`, quiet); a steer into a
        // running turn leaves that turn's source (`set_run_source`: only the agent's own message makes a turn direct).
        // Never owed: a refresh is no assignment, so the result of a direct one stays owed or settled as it was.
        if let Some(run) = &after {
            self.store.set_run_source(thread, run, &source, false, fresh)?;
        }
        self.store.record(&name, "in", Some(&source), after.as_deref(), &shown)?;
        Ok(line)
    }
    /// A new thread for `m`: its standing intro, what its history holds, then the message.
    async fn start(&self, m: &Mate, id: i64, message: &str, permit: &DeliveryPermit) -> Result<(String, Option<String>)> {
        let w = self.w()?;
        let base = format!("crew-start:{id}:{}", m.lost.as_deref().unwrap_or("first"));
        // night1202 persona-crew (bug note 2026-12-01T22-24-23): a start that failed before its account was set goes
        // again as a new operation on that account; the old one's record would refuse the changed target
        // (REPLAY_CONFLICT).
        let base = match self.store.meta(&Self::start_key(m))?.filter(|v| !v.is_empty()) {
            Some(account) => format!("{base}:on:{account}"),
            None => base,
        };
        // The brief is composed once per start and kept with the message: a retry sends the very same launch, so its
        // operation record (`prepare`) recognises it instead of refusing changed arguments.
        let kept: Option<(String, i64)> = self
            .store
            .db
            .lock()
            .unwrap()
            .query_row("SELECT composed,composed_ms FROM inbox WHERE id=? AND composed IS NOT NULL", params![id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?.unwrap_or(0))))
            .optional()?
            .filter(|(k, _)| k.split_once('\n').is_some_and(|(op, _)| same_start(op, &base)));
        let (op, task, since) = match kept.as_ref().and_then(|(k, ms)| k.split_once('\n').map(|(o, t)| (o.to_owned(), t.to_owned(), *ms))) {
            Some(k) => k,
            None => {
                let t = self.compose(m, message)?;
                self.store.db.lock().unwrap().execute("UPDATE inbox SET composed=?,composed_ms=? WHERE id=?", params![format!("{base}\n{t}"), now(), id])?;
                (base.clone(), t, now())
            }
        };
        match self.launch(m, &op, task.clone(), permit, &w).await {
            // A launch whose answer was lost: `delegate_task` looks for its thread first (`reconcile_launches`). Still
            // none after a settling time means it never launched; it goes again under a new operation.
            Err(e) if format!("{e:#}").contains("LAUNCH_UNCERTAIN") && now() - since >= (self.timing.lock().unwrap().2 * 4) as i64 => {
                let n = op.rsplit_once(":r").and_then(|(_, n)| n.parse::<u32>().ok()).unwrap_or(0) + 1;
                let again = format!("{base}:r{n}");
                self.store.db.lock().unwrap().execute("UPDATE inbox SET composed=?,composed_ms=? WHERE id=?", params![format!("{again}\n{task}"), now(), id])?;
                self.launch(m, &again, task, permit, &w).await
            }
            other => other,
        }
    }
    fn compose(&self, m: &Mate, message: &str) -> Result<String> {
        let summary = self.store.summary(&m.name)?;
        let mut task = self.intro(m);
        if let Some(lost) = &m.lost {
            task.push_str(&format!("\n\nThis is a new thread: your previous one ({lost}) was lost. Pick up from your record below and your project's own files."));
        }
        if !summary.is_empty() {
            task.push_str(&format!("\n\nWhat {} keeps of your history:\n{summary}", agent::identity::current().assistant));
        }
        task.push_str(&format!("\n\nThe message:\n{message}"));
        Ok(task)
    }
    /// Resolves `effort` to the option id/value supported by `model_id` (on `account`, when known)
    /// from T3's live catalog (`effort`, `thought_level`, or `reasoningEffort`). When no single
    /// candidate matches or multiple candidates disagree on option id, falls back to `("effort", effort)`
    /// so downstream `MODEL_UNAVAILABLE` / `MODEL_AMBIGUOUS` errors remain intact.
    async fn effort_option_for(&self, client: &crate::Client, account: Option<&str>, model_id: &str, effort: &str) -> Result<Option<(String, Value)>> {
        let catalog = crate::client::capabilities_with_custom(client).await?;
        let providers = crate::harness::providers_of(&catalog);
        let candidates: Vec<&crate::harness::Provider> = providers
            .iter()
            .filter(|p| p.enabled && account.is_none_or(|id| p.instance == id) && p.models.iter().any(|m| m == model_id))
            .collect();
        match candidates.as_slice() {
            [one] => crate::text::map_effort_option(one.model_options.get(model_id).map(Vec::as_slice), effort),
            many if !many.is_empty() => {
                // Only map unambiguously when every candidate agrees on the same effort option id.
                let ids: Vec<Option<&str>> = many.iter().map(|p| {
                    p.model_options.get(model_id).and_then(|o| crate::text::effort_option(o)).and_then(|o| o["id"].as_str())
                }).collect();
                let first = ids[0];
                if first.is_some() && ids.iter().all(|id| *id == first) {
                    let opts = many[0].model_options.get(model_id).map(Vec::as_slice);
                    crate::text::map_effort_option(opts, effort)
                } else {
                    Ok(Some(("effort".to_owned(), json!(effort))))
                }
            }
            _ => Ok(Some(("effort".to_owned(), json!(effort)))),
        }
    }
    async fn launch(&self, m: &Mate, op: &str, task: String, permit: &DeliveryPermit, w: &Arc<Workers>) -> Result<(String, Option<String>)> {
        let op = op.to_owned();
        // Public edition: no model named means the user's own T3 providers decide (`workers::catalog_default`).
        let mut target = if m.model.is_empty() { json!({}) } else { json!({"model":m.model}) };
        // n1122/misc (bug note 2026-11-20T09-01-25): a thread-less crewmate starts where crew_change put it; any other
        // still starts where the quota says (`workers::selection`).
        let start = self.store.meta(&Self::start_key(m))?.filter(|v| !v.is_empty());
        if let Some(account) = &start { target["providerInstanceId"] = json!(account); }
        if !m.effort.is_empty() {
            let opt = if !m.model.is_empty() {
                self.effort_option_for(&w.client, start.as_deref(), &m.model, &m.effort).await?
            } else {
                Some(("effort".to_owned(), json!(m.effort)))
            };
            if let Some((id, value)) = opt {
                target["options"] = json!({ id: value });
            }
        }
        let mut a = json!({"task":task,"title":format!("{TITLE_PREFIX}{}", m.name),"target":target});
        if let Some(f) = &m.folder {
            a["path"] = json!(f);
        }
        w.execute_inner("delegate_task", a, &op, permit).await?;
        if start.is_some() { self.store.set_meta(&Self::start_key(m), "")?; }
        let thread = w.op_result(&op)?.and_then(|r| r["task_id"].as_str().map(str::to_owned)).context("the new thread's id was not recorded")?;
        let row = w.task_row(&thread)?;
        let db = self.store.db.lock().unwrap();
        db.execute(
            "UPDATE crew SET thread=?,adopted=1,lost=NULL,provider=?,checked_ms=?,resume_run=NULL,waiting=NULL WHERE name=?",
            params![thread, row.as_ref().map(|r| r.2.clone()), now(), m.name],
        )?;
        drop(db);
        self.store.record(&m.name, "event", None, None, &match &m.lost {
            Some(l) => format!("new thread {thread}, replacing {l}"),
            None => format!("thread {thread} started"),
        })?;
        Ok((thread, row.and_then(|r| r.0)))
    }
    /// `thread` is no longer `name`'s body; the next delivery starts a new one.
    fn lose(&self, name: &str, thread: &str, why: &str) -> Result<()> {
        self.w()?.forget(thread)?;
        self.store.db.lock().unwrap().execute("UPDATE crew SET thread=NULL,adopted=0,lost=? WHERE name=? AND thread=?", params![thread, name, thread])?;
        self.store.record(name, "event", None, None, &format!("lost thread {thread}: {why}"))
    }
    /// Resolves `(source, retry, exact_in_runs, sent)` for `(thread, run)` from both `crew.sqlite` and `workers.db`.
    fn resolve_source(&self, w: &Workers, thread: &str, run: &str) -> Result<(String, bool, bool, bool)> {
        let sent = !run.is_empty() && w.sent(thread, run)?;
        if !run.is_empty() {
            if let Some((s, retry)) = self.store.exact_run_source(thread, run)? {
                return Ok((s, retry, true, sent));
            }
            // A turn T3 started for a Report Refresh message (`Workers::told_refresh`, from the send's own answer) is
            // the refresh's even when its source row was never written (the send's bookkeeping did not see the run).
            if w.told_refresh(thread, run)? {
                return Ok((REFRESH_SOURCE.to_owned(), false, true, sent));
            }
        }
        let start = if run.is_empty() { None } else { w.run_start(thread, run)? };
        let (s, retry) = self.store.run_source_with(thread, run, sent, start.as_deref())?;
        Ok((s, retry, false, sent))
    }
    /// The resolved source of `run` on `thread` (for harness resumes and worker checks that hold `Workers`).
    pub(crate) fn run_source(&self, w: &Workers, thread: &str, run: &str) -> Result<String> {
        Ok(self.resolve_source(w, thread, run)?.0)
    }
    /// Whether `run` on `thread` answers a direct assignment (`Workers::refresh_would_carry`), using both stores.
    pub(crate) fn direct_run(&self, w: &Workers, thread: &str, run: &str) -> Result<bool> {
        Ok(!QUIET_SOURCES.contains(&self.resolve_source(w, thread, run)?.0.as_str()))
    }
    /// Called by `Workers` with each finished run of a crew thread, before its notice: recorded, and true when the
    /// agent is not told now (a routine, unassigned, empty/`NO_REPLY` or interim turn, or a first failure the next pass
    /// resumes).
    ///
    /// `interim`: T3 itself started the run (a "notification", "activity" or "t3" start in `Workers`' `run_starts`,
    /// not a message), and its reply and every carried turn's are only interim waiting lines. Bug note 2026-11-15T22-53-59: between 22:23 and 22:54 on 15 Nov the Heimdall app crewmate
    /// ended six turns T3 itself started (a sub-agent or command finished) with "Still waiting on the crew island
    /// branch; nothing else to act on." or "Nothing has changed.", each a notice that woke the agent, even after it was
    /// told to stay silent. No open work was listed for those turns, so open-work detection could not hold them. The
    /// signal used is the run's start plus its reply: a turn no message started, whose reply is only an interim waiting
    /// line (`text::interim`), answers nobody and is news to nobody, so it goes into the crew's history (the digest)
    /// only. A turn a message started always answers it, and a self-started turn with a real report, a question or a
    /// staged build still wakes the agent.
    ///
    /// `silent`: `state == "completed"`, no killed background work, and this turn's reply plus every carried reply is
    /// empty or `NO_REPLY` (`text::silent_crew_reply`).
    #[allow(clippy::too_many_arguments)]
    pub fn on_result(&self, thread: &str, run: &str, state: &str, reply: Option<&str>, earlier: &[String], still: Option<&str>, carried: &[String], interim: bool, silent: bool) -> bool {
        let r = (|| -> Result<bool> {
            let Some(name) = self.store.crewmate_of(thread)? else { return Ok(false) };
            let w = self.w()?;
            let (source, retry, exact_in_runs, sent) = self.resolve_source(&w, thread, run)?;
            let body = format!("{state}{}{}", still.map(|s| format!(" ({s})")).unwrap_or_default(), reply.map(|r| format!(": {r}")).unwrap_or_default());
            self.store.record(&name, "out", Some(&source), Some(run), &body)?;
            let saved_reply = reply.filter(|r| !crate::text::silent_crew_reply(r)).map(|r| cut(r, HISTORY_TEXT));
            {
                let db = self.store.db.lock().unwrap();
                db.execute("UPDATE crew SET last_state=?,last_ms=?,last_result=COALESCE(?,last_result) WHERE name=?", params![state, now(), saved_reply, name])?;
            }
            let m = self.store.need(&name)?;
            // Opus review 15 Dec, finding 2 (Toby: every worker started directly comes back once with its result or
            // what blocked it): a genuine direct assignment's own run (`CrewStore::assigns`), or a notice carrying one,
            // that ends empty or `NO_REPLY` with nothing open is told once as ended without reporting an outcome
            // (`text::finished_with`), below like any direct result, and settles what it owed. Whether that is said is
            // the relay's rule (an explicit "stay quiet" topic, Jarvis), not this filter's.
            // The direct assignment this run answers, by its exact run: its own, one it carries, or an owed one it
            // explicitly continues (`continuation_of`). Never another assignment's, and never a schedule's, a project
            // tool's, a Report Refresh's or an unassigned wake's turn.
            let mut answers = self.store.assigned_run(thread, run)?.then(|| run.to_owned());
            for c in carried.iter().filter(|c| c.as_str() != run) {
                if answers.is_none() && self.store.assigned_run(thread, c)? {
                    answers = Some(c.clone());
                }
            }
            if answers.is_none() {
                answers = self.store.continuation_of(thread, run)?.filter(|a| self.store.outcome_owed(thread, a).unwrap_or(false));
            }
            if answers.is_none() && !exact_in_runs && !sent && w.run_start(thread, run)?.is_some_and(|k| k != "user_message") {
                // T3's own turn (it hands over ended sub-jobs) continues the one owed assignment only while that is the
                // thread's newest: after another assignment, whose sub-jobs it hands over is unknown.
                if let [(a, _)] = self.store.outcomes_owed(thread)?.as_slice() {
                    if self.store.newest_assigned(thread)?.as_deref() == Some(a.as_str()) {
                        self.store.continue_run(thread, run, a)?;
                        answers = Some(a.clone());
                    }
                }
            }
            let assigned = answers.is_some();
            if state == "completed" && silent && !(assigned && still.is_none()) {
                // A direct assignment that said nothing while sub-jobs still run: nothing to tell yet, and its one
                // outcome notice stays owed under its own run (never a sub-job's own result, never a notice while they
                // run).
                if let (Some(a), Some(_)) = (&answers, still) {
                    self.store.owe_outcome(thread, a)?;
                }
                // An explicit direct send that ended silently with nothing open settles its own owed flag so later
                // unassigned wakes cannot inherit it; an unrecorded background continuation leaves real owed work open.
                let direct_send = (exact_in_runs || sent) && !QUIET_SOURCES.contains(&source.as_str());
                if direct_send && still.is_none() && self.store.outcomes_owed(thread)?.is_empty() {
                    self.store.settle_owed(thread)?;
                }
                eprintln!("t3: crewmate {name}'s empty or NO_REPLY turn {run} goes to the digest only");
                return Ok(true);
            }
            if interim && state == "completed" {
                eprintln!("t3: crewmate {name}'s interim turn {run} goes to the digest only");
                return Ok(true);
            }
            // Earlier turns this notice carries: if any answers the agent, the notice goes to the agent whole.
            let mut carries_direct = false;
            for c in carried.iter().filter(|c| c.as_str() != run) {
                if !QUIET_SOURCES.contains(&self.resolve_source(&w, thread, c)?.0.as_str()) {
                    carries_direct = true;
                    break;
                }
            }
            let needs_attention = |text: &str| crate::text::waits_on_user(text) || crate::text::escalates(text);
            let attention = reply.is_some_and(needs_attention) || earlier.iter().any(|r| needs_attention(r));
            let quiet = !carries_direct && match state {
                // A Report Refresh's own turn is not resumed, retried or moved, and its usage limit or sign-in failure
                // is no news of the crewmate's (integrated review, 15 Dec): the app closes its request and the relay
                // hears so; a late resume would refresh a page nobody waits for. Earlier direct outcomes it carries
                // still go to the agent whole (`carries_direct`).
                "failed" | "interrupted" if source == REFRESH_SOURCE => true,
                "completed" if source == REFRESH_SOURCE => true,
                // A usage limit or a sign-in failure has its own handling (the account move, the sign-in retry).
                "failed" | "interrupted" if reply.and_then(|r| r.lines().next()).is_some_and(|l| crate::failover::usage_limit(l).is_some() || crate::text::auth_failure(l).is_some()) => false,
                // ---- t3native ---- every harness's limit, as the relay-only harness engine reads it (`harness::classify`:
                // Codex, Grok, a spent balance): the engine moves the thread, so no resume lands on the spent account
                // (review r3, neon S6).
                "failed" | "interrupted" if cfg!(feature = "relay-only") && reply.is_some_and(|r| r.lines().any(|l| crate::harness::usage_limit(l).is_some()) || agent::limits::parse(r, now() as u64).is_some()) => false,
                "failed" | "interrupted" if !retry && !m.paused && m.retired_ms.is_none() && w.job_hold(thread)?.is_none() => {
                    let db = self.store.db.lock().unwrap();
                    db.execute("UPDATE crew SET resume_run=?,resume_state=? WHERE name=?", params![run, state, name])?;
                    true
                }
                "completed" => QUIET_SOURCES.contains(&source.as_str()) && !attention,
                _ => false,
            };
            // Toby, 15 Dec 2026: a direct assignment's result (or failure) reaching the agent whole, with nothing it
            // still waits on, is what was owed. A turn still waiting on its sub-jobs, one resumed by itself, or a
            // routine/unassigned result leaves the assignment owed (`run_source_with`).
            let direct = carries_direct || !QUIET_SOURCES.contains(&source.as_str());
            if !quiet && direct && still.is_none() {
                // Only the assignment this run answers is told; another still owed keeps the thread owed.
                if let Some(a) = &answers {
                    self.store.outcome_told(thread, a)?;
                }
                if self.store.outcomes_owed(thread)?.is_empty() {
                    self.store.settle_owed(thread)?;
                }
            }
            Ok(quiet)
        })();
        r.unwrap_or_else(|e| {
            eprintln!("t3: crew result of {thread} not recorded: {e:#}");
            false
        })
    }
    /// One crew pass, after each control-plane pass: adoptions, resumes, schedules, the inbox, sub-job wakes, and a
    /// look at each thread every `BODY_CHECK_MS`.
    pub async fn pass(&self, permit: &DeliveryPermit) -> Result<()> {
        let w = self.w()?;
        let (grace, body_check, _) = *self.timing.lock().unwrap();
        let mates = self.store.all(false)?;
        self.forget_settled_asks(&mates)?;
        // Threads named but not adopted yet (an import, a failed adoption).
        for m in mates.iter().filter(|m| m.thread.is_some() && !m.adopted) {
            let thread = m.thread.clone().unwrap();
            // An imported line may name only a thread Heimdall itself started: the local import cannot hand a crewmate
            // one of the user's own threads (crew_add, the agent's own call, can).
            if self.store.int_col(&m.name, "imported")? == Some(1) && w.task_row(&thread)?.is_none() {
                self.lose(&m.name, &thread, "not one of Heimdall's own threads, so the import does not adopt it")?;
                continue;
            }
            if let Err(e) = self.adopt(&m.name, &thread).await {
                if gone(&format!("{e:#}")) {
                    self.lose(&m.name, &thread, "gone from T3 before it was adopted")?;
                } else {
                    eprintln!("t3: crewmate {} not adopted yet: {e:#}", m.name);
                }
            }
        }
        // ---- night1201 network (bug note 2026-11-30T16-06-00) ---- while a crewmate's provider's host is down nothing
        // goes into its thread (no resume, no inbox message, no wake): each would fail on it. It waits, and goes on at
        // the first pass once the host answers again (the watcher wakes the harness engine; this pass follows). Review
        // 1201 #1: per crewmate, by its own provider; schedules still fire into the inbox, which keeps them.
        // A turn that failed or was interrupted: resumed once, with one notice.
        for m in mates.iter().filter(|m| !m.paused && !offline(m.provider.as_deref())) {
            let resume: Option<(String, String)> = self.store.db.lock().unwrap().query_row("SELECT resume_run,resume_state FROM crew WHERE name=? AND resume_run IS NOT NULL", [&m.name], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            let (Some((run, state)), Some(thread)) = (resume, m.thread.clone()) else { continue };
            if w.job_hold(&thread)?.is_some() { continue }
            // ---- t3native ---- T3's own record of the turn decides, not only its reply: a limit in its error items is
            // the harness engine's to move, so the crew does not resume it on the spent account (review r3, neon S6).
            // An unreadable thread is looked at again on the next pass.
            if cfg!(feature = "relay-only") {
                match crate::harness::read_view(&w.client, &thread).await {
                    Ok(v) if match crate::harness::classify(&v, now() as u64) {
                        Some(crate::harness::Trouble::UsageLimit { .. }) => true,
                        // Bug note 2026-11-22T13-30-45: a sign-in failure is the engine's as well. Review 23 Nov: the
                        // engine retries a crewmate's first one where it is after `workers::AUTH_RETRY_MS` (as a task's)
                        // and moves it only once the account is dead, so the crew never resumes it at once itself.
                        Some(crate::harness::Trouble::Failed { text, .. }) => crate::text::auth_failure(&text).is_some(),
                        None => false,
                    } => {
                        self.store.set(&m.name, "resume_run", rusqlite::types::Value::Null)?;
                        self.store.record(&m.name, "event", None, Some(&run), "its turn stopped on a usage limit; Heimdall's harness engine moves it rather than resume it there")?;
                        continue;
                    }
                    Err(e) => {
                        eprintln!("t3: crewmate {}'s stopped turn not resumed yet ({e:#})", m.name);
                        continue;
                    }
                    // ---- night1201 network ---- a turn that failed on a network drop keeps its resume until the host
                    // answers after it; no account is marked and nothing moves.
                    Ok(v) if waits_for_network(&v, m.last_ms.unwrap_or_else(now) as u64, agent::net::for_name(&v.instance), now() as u64) => continue,
                    Ok(_) => {}
                }
            }
            let (source, _, _, _) = self.resolve_source(&w, &thread, &run)?;
            let note = format!("Heimdall: your last turn ended {state} before it finished (a restart, a crash or a provider error). Carry on from where you left off. First check whether background jobs or sub-tasks you had started still run, and restart any that died.");
            let id = self.store.queue(&m.name, &note, &source, &format!("resume:{thread}:{run}"), true)?;
            self.store.set(&m.name, "resume_run", rusqlite::types::Value::Null)?;
            let how = self.deliver(id, permit).await?;
            let text = format!("Crew: {}'s turn ended {state}; Heimdall resumed it by itself ({how}) Nothing to do unless it fails again.", m.name);
            w.actions.enqueue(&format!("crew:resumed:{thread}:{run}"), &text, permit)?;
                    let _ = w.actions.drain(permit);
        }
        // Schedules that came due: into the inbox under an id per firing, so a firing is never doubled or lost.
        for (sid, next) in self.store.due_schedules(now())? {
            self.store.fire_schedule(sid, next, now())?;
        }
        // The inbox: whatever has not gone yet.
        let offline_mates: std::collections::HashSet<String> = self.store.all(false)?.into_iter().filter(|m| offline(m.provider.as_deref())).map(|m| m.name).collect();
        for (id, name, _) in self.store.pending()? {
            if offline_mates.contains(&name) { continue; }
            permit.check()?;
            if let Err(e) = self.deliver(id, permit).await {
                eprintln!("t3: crew message {id} to {name} not delivered: {e:#}");
            }
        }
        // Sub-job wakes: the crewmate waited on its sub-agents or background commands; they ended and nothing woke it.
        for m in self.store.all(false)? {
            if m.paused || offline(m.provider.as_deref()) { continue; }
            let Some(thread) = m.thread.clone().filter(|_| m.adopted) else { continue };
            if w.job_hold(&thread)?.is_some() { continue }
            let row = w.task_row(&thread)?;
            let (run, status) = row.as_ref().map(|r| (r.0.clone(), r.1.clone())).unwrap_or_default();
            // night1126 crew-switchover (bug note 2026-11-24T08-06-35): a crewmate waiting on its sub-jobs is waiting
            // only on those T3 still runs; ones that failed, stopped on a usage limit or were archived have ended.
            let waits: bool = self.store.db.lock().unwrap().query_row("SELECT waiting IS NOT NULL FROM crew WHERE name=?", [&m.name], |r| r.get(0))?;
            if waits && !crate::threads::ACTIVE.contains(&status.as_str()) {
                if let Err(e) = w.settle_dead_children(&thread).await {
                    eprintln!("t3: crewmate {}'s sub-jobs not checked in T3: {e:#}", m.name);
                }
            }
            let open = w.open_work(&thread)?;
            let waiting: Option<(String, Option<String>, Option<i64>)> = self.store.db.lock().unwrap().query_row("SELECT waiting,waiting_run,waiting_clear_ms FROM crew WHERE name=? AND waiting IS NOT NULL", [&m.name], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
            // Opus review 15 Dec, finding 2: a direct assignment that said nothing while its sub-jobs ran is told once,
            // as ended without reporting an outcome, when they have all ended, nothing runs, no sub-job wake is due
            // (that wake's turn is the continuation that answers it) and `grace` passed with no turn after them.
            let busy = !open.is_empty() || crate::threads::ACTIVE.contains(&status.as_str()) || waiting.is_some();
            for (owed, clear) in self.store.outcomes_owed(&thread)? {
                if busy {
                    if clear.is_some() {
                        self.store.outcome_clear_at(&thread, &owed, None)?;
                    }
                    continue;
                }
                match clear {
                    None => self.store.outcome_clear_at(&thread, &owed, Some(now()))?,
                    Some(c) if now() - c >= grace as i64 => {
                        eprintln!("t3: crewmate {}'s direct run {owed} ended without an outcome and its sub-jobs have ended; telling it once", m.name);
                        // Settled by its exact run once its notice is recorded (also when the delivery itself waits in
                        // the outbox); a notice not recorded is tried again on the next pass.
                        if w.owed_outcome_notice(&thread, &owed, permit).await? {
                            self.store.outcome_told(&thread, &owed)?;
                        }
                    }
                    Some(_) => {}
                }
            }
            if !open.is_empty() {
                // Work a running turn waits on inside itself is the turn's own business; only a turn that ended with
                // work still open is waiting.
                if crate::threads::ACTIVE.contains(&status.as_str()) {
                    continue;
                }
                self.store.db.lock().unwrap().execute("UPDATE crew SET waiting=?,waiting_run=?,waiting_clear_ms=NULL WHERE name=?", params![open.join("; "), run, m.name])?;
                continue;
            }
            let Some((labels, waited_run, cleared)) = waiting else { continue };
            if crate::threads::ACTIVE.contains(&status.as_str()) || run != waited_run {
                // A turn started since (T3's own wake, or a message): it is awake.
                self.store.set(&m.name, "waiting", rusqlite::types::Value::Null)?;
                continue;
            }
            match cleared {
                None => self.store.set(&m.name, "waiting_clear_ms", now().into())?,
                Some(c) if now() - c >= grace as i64 => {
                    let note = format!("Heimdall: the work you were waiting on has ended ({labels}). Check its result, carry on, and end with your report.");
                    let (source, _, _, _) = self.resolve_source(&w, &thread, run.as_deref().unwrap_or(""))?;
                    let id = self.store.queue(&m.name, &note, &source, &format!("wake:{thread}:{}", run.as_deref().unwrap_or("")), false)?;
                    self.store.set(&m.name, "waiting", rusqlite::types::Value::Null)?;
                    self.deliver(id, permit).await?;
                }
                Some(_) => {}
            }
        }
        // Each thread now and then: still there, and on which account (a usage-limit move changes it).
        for m in self.store.all(false)? {
            let Some(thread) = m.thread.clone().filter(|_| m.adopted) else { continue };
            if m.paused || w.job_hold(&thread)?.is_some() { continue; }
            if self.store.int_col(&m.name, "checked_ms")?.is_some_and(|c| now() - c < body_check as i64) {
                continue;
            }
            match w.client.call("t3_thread_read", json!({"threadId":thread,"limit":1,"maxCharsPerItem":1,"runLimit":1})).await {
                Err(e) if gone(&format!("{e:#}")) => {
                    let working = w.task_row(&thread)?.is_some_and(|r| crate::threads::ACTIVE.contains(&r.1.as_str()));
                    self.lose(&m.name, &thread, "gone from T3")?;
                    if working {
                        let note = "Heimdall: your thread was lost while you were working. Carry on with what you were doing, from your record above and your project's files.";
                        let id = self.store.queue(&m.name, note, "agent", &format!("lost:{thread}"), true)?;
                        let how = self.deliver(id, permit).await?;
                        w.actions.enqueue(&format!("crew:lost:{thread}"), &format!("Crew: {}'s thread {thread} disappeared mid-work; {how}", m.name), permit)?;
                    let _ = w.actions.drain(permit);
                    }
                }
                Err(e) => eprintln!("t3: crewmate {}'s thread not checked: {e:#}", m.name),
                Ok(r) => {
                    let provider = r["thread"]["providerInstanceId"].as_str().map(str::to_owned);
                    if provider.is_some() && provider != m.provider {
                        self.store.record(&m.name, "event", None, None, &format!("runs on {} now", provider.clone().unwrap_or_default()))?;
                    }
                    self.store.db.lock().unwrap().execute("UPDATE crew SET checked_ms=?,provider=COALESCE(?,provider) WHERE name=?", params![now(), provider, m.name])?;
                }
            }
        }
        Ok(())
    }
    /// A crewmate's state in a word: retired, paused, working, waiting (on its sub-jobs), failed, idle, unborn.
    pub fn state(&self, m: &Mate) -> String {
        if m.retired_ms.is_some() {
            return "retired".into();
        }
        if m.paused {
            return "paused".into();
        }
        let Some(thread) = m.thread.as_deref() else { return if m.lost.is_some() { "lost its thread".into() } else { "not started".into() } };
        let w = self.w().ok();
        if let Some((mode,_))=w.as_ref().and_then(|w|w.job_hold(thread).ok().flatten()) {
            return if mode=="pause" {"paused".into()} else {"stopped".into()};
        }
        let row = w.as_ref().and_then(|w| w.task_row(thread).ok().flatten());
        let waiting = self.store.text_col(&m.name, "waiting").ok().flatten();
        match row {
            Some((_, status, ..)) if crate::threads::ACTIVE.contains(&status.as_str()) => "working".into(),
            _ if waiting.is_some() => "waiting on its sub-jobs".into(),
            Some((_, status, ..)) if status == "failed" => "failed".into(),
            _ => "idle".into(),
        }
    }
    /// The crew at a glance for the Crew island (Toby, 15 Nov 09:26): each active crewmate in crew order with its role,
    /// its state as one of `GLANCE_STATES`, its next schedule and its last result. Read-only: the store and the task
    /// rows, no T3 call.
    pub fn glance(&self) -> Result<Vec<Glance>> {
        let w = self.w().ok();
        let next: std::collections::HashMap<String, i64> =
            self.store.all_schedules()?.into_iter().fold(Default::default(), |mut m, (name, _, _, _, at)| {
                m.entry(name.to_lowercase()).or_insert(at);
                m
            });
        let mut out = vec![];
        for m in self.store.all(false)? {
            let status = m.thread.as_deref().and_then(|t| w.as_ref().and_then(|w| w.task_row(t).ok().flatten())).map(|r| r.1);
            // Bug note 2026-12-07T14-32-33: a turn that ended with its build or install still running in the background
            // is the crewmate at work, not idle (the Heimdall app crewmate's install, 7 Dec 14:31).
            let background = m.thread.as_deref().is_some_and(|t| w.as_ref().is_some_and(|w| w.background_work(t).unwrap_or(0) > 0));
            let sub_jobs = self.store.text_col(&m.name, "waiting")?.is_some() || background;
            let held = match (&w,&m.thread) { (Some(w),Some(t)) => w.job_hold(t)?, _=>None };
            let state = match held {
                Some((mode,_)) if mode=="pause"=>"paused",
                Some(_)=>"stopped",
                None=>glance_state(&m,status.as_deref(),sub_jobs)
            };
            // A previous result must never masquerade as the running assignment.
            let line = if matches!(state,"working"|"waiting") {
                self.store.db.lock().unwrap().query_row(
                    "SELECT text FROM inbox WHERE name=? AND state='delivered' ORDER BY delivered_ms DESC,id DESC LIMIT 1",
                    [&m.name], |r|r.get::<_,String>(0)).optional()?
            } else { m.last_result.clone() };
            out.push(Glance {
                state: state.into(),
                next_ms: next.get(&m.name.to_lowercase()).copied(),
                last: line.as_deref().map(|r| one_line(r, 600)),
                name: m.name,
                role: one_line(&m.role, 200),
            });
        }
        Ok(out)
    }
    /// `crew_status`: the crew in one line each with what happened since the agent last looked, or one crewmate: its
    /// latest `replies` (1 to 5, default 1) first, newest first, each up to `MESSAGE_CHARS`, then its record.
    fn status(&self, name: Option<&str>, days: Option<u64>, replies: Option<u64>) -> Result<String> {
        if let Some(name) = name {
            let m = self.store.need(name)?;
            let mut out = self.reply_lines(&m, replies.unwrap_or(1).clamp(1, 5) as usize)?;
            out.push_str(&format!("{} · {} · {}", m.name, self.state(&m), m.role));
            out.push_str(&format!("\nModel: {} {}\nAccount: {}", m.model, m.effort, self.account_words(&m)));
            if let Some(f) = &m.folder {
                out.push_str(&format!("\nFolder: {f}"));
            }
            if let Some(b) = &m.brief {
                out.push_str(&format!("\nStanding brief: {b}"));
            }
            out.push_str(&format!("\nThread: {}", m.thread.as_deref().unwrap_or("none yet")));
            for (id, every, message, next) in self.store.schedules(&m.name)? {
                out.push_str(&format!("\nSchedule {id}: {every}, next {} · {}", clock(next), one_line(&message, 120)));
            }
            let pending = self.store.db.lock().unwrap().query_row("SELECT COUNT(*) FROM inbox WHERE name=? AND state='pending'", [&m.name], |r| r.get::<_, i64>(0))?;
            if pending > 0 {
                out.push_str(&format!("\nInbox: {pending} not delivered yet"));
            }
            let since = days.map(|d| now() - (d.min(60) as i64) * 86_400_000).unwrap_or(0);
            let lines = self.store.history_lines(&m.name, since, if days.is_some() { 200 } else { 5 })?;
            if !lines.is_empty() {
                out.push_str(&format!("\nHistory{}:\n{}", days.map(|d| format!(" (last {d} days)")).unwrap_or_default(), lines.join("\n")));
            }
            return Ok(out);
        }
        let mates = self.store.all(false)?;
        if mates.is_empty() {
            return Ok("No crewmates yet; add one with crew_add.".into());
        }
        let seen: i64 = self.store.meta("seen_ms")?.and_then(|v| v.parse().ok()).unwrap_or(0);
        let mut out = vec!["name · state · role · model · account · since you last looked:".to_owned()];
        for m in &mates {
            let (ins, routine, outs): (i64, i64, i64) = self.store.db.lock().unwrap().query_row(
                "SELECT SUM(kind='in'),SUM(kind='in' AND source IN ('local','schedule')),SUM(kind='out') FROM history WHERE name=? AND ms>?",
                params![m.name, seen],
                |r| Ok((r.get::<_, Option<i64>>(0)?.unwrap_or(0), r.get::<_, Option<i64>>(1)?.unwrap_or(0), r.get::<_, Option<i64>>(2)?.unwrap_or(0))),
            )?;
            let since = if ins + outs == 0 {
                "nothing".to_owned()
            } else {
                let last = m.last_result.as_deref().filter(|_| m.last_ms.is_some_and(|l| l > seen)).map(|r| format!("; last: {}", one_line(r, 160))).unwrap_or_default();
                format!("{ins} in ({routine} routine), {outs} results{last}")
            };
            out.push(format!("{} · {} · {} · {} {} · {} · {since}", m.name, self.state(m), one_line(&m.role, 80), m.model, m.effort, self.account_words(m)));
        }
        let schedules = self.store.all_schedules()?;
        if let Some((name, _, every, _, next)) = schedules.first() {
            out.push(format!("{} schedules; next: {name} ({every}) at {}", schedules.len(), clock(*next)));
        }
        self.store.set_meta("seen_ms", &now().to_string())?;
        Ok(out.join("\n"))
    }
    /// `crew_status`'s replies block: "Latest reply (<when> · <state>):" and the text, then earlier ones, each cut at
    /// `MESSAGE_CHARS` with how to read on; empty when the crewmate has not answered yet.
    fn reply_lines(&self, m: &Mate, n: usize) -> Result<String> {
        let mut rows = self.store.replies(&m.name, n)?;
        if rows.is_empty() {
            // A crewmate from before results were kept in its history: its last result.
            if let (Some(r), Some(ms)) = (&m.last_result, m.last_ms) {
                rows.push((ms, format!("{}: {r}", m.last_state.as_deref().unwrap_or("completed"))));
            }
        }
        let mut out = String::new();
        for (i, (ms, text)) in rows.iter().enumerate() {
            let (state, reply) = match text.split_once(": ") {
                Some((state, reply)) if state.len() <= 80 && !state.contains('\n') => (state, reply),
                _ if text.len() <= 80 && !text.contains('\n') => (text.as_str(), ""),
                _ => ("", text.as_str()),
            };
            let when = [clock(*ms), state.to_owned()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
            let (kept, cut) = crate::threads::first_chars(reply.trim(), crate::threads::MESSAGE_CHARS);
            let body = if reply.trim().is_empty() { "(no reply text)" } else { kept.trim_end() };
            out.push_str(&format!("{} reply ({when}):\n{body}\n", if i == 0 { "Latest" } else { "Earlier" }));
            if cut {
                let on = match &m.thread {
                    Some(t) => format!("t3_thread_read {{threadId: \"{t}\"}}"),
                    None => "the crewmate's thread in T3".to_owned(),
                };
                out.push_str(&format!("… cut at {} characters; read on: {on}\n", crate::threads::thousands(crate::threads::MESSAGE_CHARS)));
            }
            out.push('\n');
        }
        Ok(out)
    }
    /// `crew_change`: re-brief, move to a model, point at another thread, pause or resume.
    async fn change(&self, a: &Value, op: &str, permit: &DeliveryPermit) -> Result<String> {
        let s = |k: &str| a[k].as_str().map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned);
        // n1122/misc (bug note 2026-11-20T09-01-25): name "all" moves every active crewmate to an account.
        if s("name").is_some_and(|n| n.eq_ignore_ascii_case("all")) && self.store.get("all")?.is_none() {
            let account = s("account").context("name all takes only account: the T3 provider instance to move every crewmate to")?;
            ensure!(["role", "brief", "folder", "model", "effort", "thread"].iter().all(|k| s(k).is_none()) && a["paused"].is_null(),
                "name all takes only account; change role, brief, folder, model, effort, thread or paused one crewmate at a time");
            let mates = self.store.all(false)?;
            ensure!(!mates.is_empty(), "No crewmates yet; add one with crew_add.");
            let target = self.account_target(&account).await?;
            // Every one is checked before any is moved.
            for m in &mates { Self::can_run(m, &target, None)?; }
            let lines: Vec<String> = mates.iter().map(|m| self.move_account(m, &target, None, None)).collect::<Result<_>>()?;
            return Ok(lines.join("\n"));
        }
        let m = self.store.need(&s("name").context("name missing")?)?;
        ensure!(m.retired_ms.is_none(), "CREW_RETIRED: {} is retired; crew_add brings it back", m.name);
        if a["paused"] == false {
            if let Some(thread) = m.thread.as_deref() {
                ensure!(self.w()?.job_hold(thread)?.is_none(), "Job held by its owner. A crew change cannot release its hold.");
            }
        }
        // Bug note 2026-11-22T13-30-45: model "claudeAgent_claude_code_2/claude-opus-5-5" was stored as a model name on
        // the old account. An account written in front of the model is the account.
        let (account_arg, model_arg) = self.split_model(s("account"), s("model")).await?;
        // n1122/misc: an account is checked before anything is changed.
        let target = match account_arg.clone() {
            Some(account) => {
                let target = self.account_target(&account).await?;
                Self::can_run(&m, &target, model_arg.as_deref())?;
                if let Some(eff) = s("effort") {
                    let target_model = model_arg.clone().or_else(|| {
                        (!m.model.is_empty()).then(|| {
                            if m.thread.is_none() { m.model.clone() } else { crate::harness::target_model(&m.model, &target) }
                        })
                    });
                    if let Some(target_model) = target_model {
                        crate::text::map_effort_option(target.model_options.get(&target_model).map(Vec::as_slice), &eff)?;
                    }
                }
                Some(target)
            }
            None => None,
        };
        let mut done = vec![];
        let mut rebrief = vec![];
        if let Some(role) = s("role") {
            self.store.set(&m.name, "role", one_line(&role, 300).into())?;
            rebrief.push(format!("your role is now: {role}"));
            done.push("role");
        }
        if let Some(brief) = s("brief") {
            self.store.set(&m.name, "brief", brief.clone().into())?;
            rebrief.push(format!("your standing brief is now {brief}; read it"));
            done.push("brief");
        }
        if let Some(folder) = s("folder") {
            ensure!(Path::new(&folder).is_dir(), "folder: {folder} is not an existing folder");
            self.store.set(&m.name, "folder", folder.clone().into())?;
            rebrief.push(format!("your project folder is now {folder}"));
            done.push("folder");
        }
        if let Some(p) = a["paused"].as_bool() {
            self.store.set(&m.name, "paused", (p as i64).into())?;
            done.push(if p { "paused" } else { "unpaused" });
        }
        let (model, effort) = (model_arg.clone(), s("effort"));
        if model.is_some() || effort.is_some() {
            let model = model.unwrap_or(m.model.clone());
            let effort = effort.unwrap_or(m.effort.clone());
            // With an account they go with the engine's move: the thread's present account may not offer that model.
            if let (Some(thread), Some(provider), None) = (m.thread.as_deref(), m.provider.as_deref(), &target) {
                let w = self.w()?;
                let mut selection = json!({"instanceId":provider,"model":model});
                if !effort.is_empty() {
                    if let Some((id, value)) = self.effort_option_for(&w.client, Some(provider), &model, &effort).await? {
                        selection["options"] = json!({ id: value });
                    }
                }
                w.execute_inner("t3_call", json!({"tool":"t3_thread_configure","args":{"threadId":thread,"modelSelection":selection}}), &format!("crew-model:{op}"), permit).await?;
            }
            if target.is_none() || (m.thread.is_none() && s("thread").is_none()) {
                self.store.set(&m.name, "model", model.into())?;
                self.store.set(&m.name, "effort", effort.into())?;
            }
            done.push("model");
        }
        if let Some(thread) = s("thread") {
            self.adopt(&m.name, &thread).await?;
            done.push("thread");
        }
        // night1126 crew-switchover (bug note 2026-11-24T08-10-45): a message stuck in its thread's queue.
        let mut queue_line = None;
        if let Some(q) = s("queued") {
            queue_line = Some(self.queued(&m, &q, op, permit).await?);
            done.push("queued");
        }
        // n1122/misc (bug note 2026-11-20T09-01-25): the account, after a thread change so the move takes the new one.
        let mut moving = None;
        let mut waiting = vec![];
        if let Some(target) = &target {
            let m = self.store.need(&m.name)?;
            moving = Some(self.move_account(&m, target, model_arg.clone(), s("effort"))?);
            done.push("account");
            // ---- night1202 persona-crew ---- bug note 2026-12-01T22-24-23: "Passport OCR" was given its account with
            // crew_change at 22:22, but its first brief (queued when the start failed) waited for its retry time until a
            // crew_tell at 22:24. A thread-less crewmate's waiting messages go at once on the account it was given.
            if m.thread.is_none() {
                let ids: Vec<i64> = self.store.db.lock().unwrap()
                    .prepare("SELECT id FROM inbox WHERE name=? AND state='pending' ORDER BY id")?
                    .query_map([&m.name], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
                for id in ids {
                    self.store.db.lock().unwrap().execute("UPDATE inbox SET next_try_ms=0 WHERE id=?", [id])?;
                    waiting.push(self.deliver(id, permit).await?);
                }
            }
            // ---- end night1202 persona-crew ----
        }
        ensure!(!done.is_empty(), "nothing to change: give role, brief, folder, model, effort, thread, account, paused or queued");
        if done != ["account"] && done != ["queued"] {
            self.store.record(&m.name, "event", None, None, &format!("changed: {}", done.join(", ")))?;
        }
        if let (Some(line), ["queued"]) = (&queue_line, done.as_slice()) {
            return Ok(line.clone());
        }
        let mut out = match &moving {
            Some(line) if done == ["account"] => line.clone(),
            Some(line) => format!("{}: changed {}. {line}", m.name, done.iter().filter(|d| **d != "account").copied().collect::<Vec<_>>().join(", ")),
            None => format!("{}: changed {}.", m.name, done.join(", ")),
        };
        if let Some(line) = queue_line {
            out.push(' ');
            out.push_str(&line);
        }
        for line in waiting {
            out.push(' ');
            out.push_str(&line);
        }
        if !rebrief.is_empty() {
            let note = format!("Heimdall changed your standing orders: {}.", rebrief.join("; "));
            let id = self.store.queue(&m.name, &note, "agent", &format!("rebrief:{op}"), false)?;
            out.push(' ');
            out.push_str(&self.deliver(id, permit).await?);
        }
        Ok(out)
    }
    // ---- night1126 crew-switchover: a crewmate's queued messages (bug note 2026-11-24T08-10-45) ----
    /// At 08:08 on 24 Nov the relay's recovery brief to EU4 sat in its thread's queue behind a turn that had failed on
    /// the spent account; t3_queue promote_to_steer and cancel were refused (CREW_THREAD) and Toby could not send it
    /// either. `crew_change queued`: `steer` sends every queued message of the crewmate's thread now (into its running
    /// turn, else through its inbox as a new message, which waits for a move when a usage limit holds the thread);
    /// `cancel` takes them back. Each is recorded in its history.
    async fn queued(&self, m: &Mate, how: &str, op: &str, permit: &DeliveryPermit) -> Result<String> {
        ensure!(matches!(how, "steer" | "cancel"), "queued: steer (send its queued messages now) or cancel (take them back)");
        let thread = m.thread.clone().with_context(|| format!("{} has no thread, so nothing of it is queued", m.name))?;
        let w = self.w()?;
        let list = w.client.call("t3_queue", json!({"action":"list","threadId":thread,"limit":100})).await?;
        let items: Vec<(String, String, bool)> = list["items"].as_array().into_iter().flatten()
            .filter_map(|i| Some((i["queuedRunId"].as_str()?.to_owned(), i["text"].as_str().unwrap_or("").to_owned(), i["truncated"] == true)))
            .collect();
        if items.is_empty() {
            return Ok(format!("{}: nothing is queued on its thread.", m.name));
        }
        let shell = w.client.call("t3_thread_read", json!({"threadId":thread,"limit":1,"maxCharsPerItem":1,"runLimit":1})).await?;
        let active = shell["thread"]["activeRunId"].as_str().map(str::to_owned);
        let mut lines = vec![];
        for (run, text, truncated) in items {
            // Keyed by the queued run: a retry after a partial failure finds the handled ones gone (review of night1126).
            let key = format!("crew-queue:{op}:{run}");
            match (how, &active) {
                ("cancel", _) => {
                    w.execute_inner("t3_call", json!({"tool":"t3_queue","args":{"action":"cancel","threadId":thread,"queuedRunId":run}}), &key, permit).await?;
                    self.store.record(&m.name, "event", None, Some(&run), &format!("queued message taken back: {}", one_line(&text, 300)))?;
                    lines.push(format!("took back queued run {run}"));
                }
                (_, Some(target)) => {
                    w.execute_inner("t3_call", json!({"tool":"t3_queue","args":{"action":"promote_to_steer","threadId":thread,"queuedRunId":run,"targetRunId":target}}), &key, permit).await?;
                    self.store.record(&m.name, "event", None, Some(target), &format!("queued message sent into its running turn: {}", one_line(&text, 300)))?;
                    lines.push(format!("sent queued run {run} into its running turn"));
                }
                _ => {
                    // No turn to steer: taken out of T3's queue and sent again as a message of its own.
                    let whole = if truncated {
                        w.client.call("t3_queue", json!({"action":"read","threadId":thread,"queuedRunId":run})).await?["text"].as_str().unwrap_or(&text).to_owned()
                    } else {
                        text.clone()
                    };
                    // In the inbox before it leaves T3's queue: a crash between the two never loses it.
                    let id = self.store.queue(&m.name, crate::workers::unmarked(&whole), "agent", &format!("{key}:again"), false)?;
                    w.execute_inner("t3_call", json!({"tool":"t3_queue","args":{"action":"cancel","threadId":thread,"queuedRunId":run}}), &key, permit).await?;
                    lines.push(self.deliver(id, permit).await?);
                }
            }
        }
        Ok(format!("{}: {}.", m.name, lines.join("; ")))
    }
    // ---- end night1126 crew-switchover ----
    // ---- n1122/misc: a crewmate's account (bug note 2026-11-20T09-01-25) ----
    /// The T3 provider `account` names, as T3 lists it now; a wrong id answers with the ones it can be.
    async fn account_target(&self, account: &str) -> Result<crate::harness::Provider> {
        ensure!(crate::harness::has_engine(), "{ACCOUNT_NEEDS_ENGINE}");
        let providers = crate::harness::providers_of(&self.w()?.client.call("orchestrator_capabilities", json!({})).await?);
        providers.iter().find(|p| p.instance == account && p.enabled && !p.models.is_empty()).cloned().with_context(|| {
            let ids: Vec<&str> = providers.iter().filter(|p| p.enabled && !p.models.is_empty()).map(|p| p.instance.as_str()).collect();
            format!("account: T3 has no enabled provider instance id {account:?}; it has {}", ids.join(", "))
        })
    }
    /// `model` as `<provider instance>/<model>` (bug note 2026-11-22T13-30-45): the account and the model apart. A model
    /// id with a slash of its own (no T3 provider instance in front) is left as it is.
    async fn split_model(&self, account: Option<String>, model: Option<String>) -> Result<(Option<String>, Option<String>)> {
        let Some((inst, rest)) = model.as_deref().and_then(|m| m.split_once('/')).map(|(i, r)| (i.trim().to_owned(), r.trim().to_owned())) else {
            return Ok((account, model));
        };
        let looks = crate::harness::is_claude(&inst) || inst.starts_with("codex") || inst.starts_with("grok") || account.as_deref() == Some(inst.as_str());
        let listed = !looks && crate::harness::has_engine() && self.account_target(&inst).await.is_ok();
        if !looks && !listed {
            return Ok((account, model));
        }
        ensure!(!rest.is_empty(), "model: {inst}/ names no model; give the model id alone and the account as account");
        if let Some(a) = account.as_deref().filter(|a| *a != inst) {
            bail!("model: {inst}/{rest} names account {inst}, but account is {a}; give the model id alone and the account as account");
        }
        Ok((Some(inst), Some(rest)))
    }
    /// A named model must be one the account offers; so must a thread-less crewmate's, which starts there with it.
    fn can_run(m: &Mate, to: &crate::harness::Provider, model: Option<&str>) -> Result<()> {
        if let Some(model) = model.or(Some(m.model.as_str()).filter(|v| m.thread.is_none() && !v.is_empty())) {
            ensure!(to.models.iter().any(|v| v == model), "account: {} does not offer {model} for {}; it offers {}", to.instance, m.name, to.models.join(", "));
        }
        Ok(())
    }
    /// The meta key of the account a thread-less crewmate was told to start on.
    fn start_key(m: &Mate) -> String { format!("account:{}", m.name.to_lowercase()) }
    /// The meta key of the most recent failed account move error, cleared on a new move, success, or retire.
    fn error_key(name: &str) -> String { format!("account_error:{}", name.to_lowercase()) }
    /// Moves `m` to `to` (another Claude account such as `claudeAgent_claude_code_2`, or another harness). A crewmate
    /// with a thread is moved in place by the harness engine (`harness::ask_move`: journaled, once its turn and its
    /// sub-agents or background commands end); one without a thread starts there. One line for the reply.
    fn move_account(&self, m: &Mate, to: &crate::harness::Provider, model: Option<String>, effort: Option<String>) -> Result<String> {
        let account = to.instance.as_str();
        let shown = crate::harness::name(account);
        self.store.set_meta(&Self::error_key(&m.name), "")?;
        let Some(thread) = m.thread.as_deref() else {
            self.store.set_meta(&Self::start_key(m), account)?;
            self.store.set(&m.name, "provider", account.to_owned().into())?;
            self.store.record(&m.name, "event", None, None, &format!("account: starts on {account}"))?;
            return Ok(format!("{}: has no thread yet; it starts on {shown} ({account}).", m.name));
        };
        if m.provider.as_deref() == Some(account) && model.is_none() && effort.is_none() && crate::harness::asked_move(thread).is_none() {
            return Ok(format!("{}: already on {shown} ({account}).", m.name));
        }
        let ask = crate::harness::Asked { instance: account.to_owned(), model, effort, at_ms: now() as u64 };
        let kept = serde_json::to_string(&ask)?;
        crate::harness::ask_move(thread, ask);
        self.store.set_meta(&Self::ask_key(thread), &kept)?;
        self.store.record(&m.name, "event", None, None, &format!("account: moving to {account}"))?;
        Ok(format!("{}: moving from {} to {shown} ({account}) through the harness engine, within about 30 seconds of its turn and any background work ending; crew_status shows it.",
            m.name, m.provider.as_deref().map(crate::harness::name).unwrap_or_else(|| "its current account".into())))
    }
    /// Bug note 2026-11-22T13-30-45: `dead`'s sign-in died. Every active crewmate on it is asked to move to `to` (one
    /// with a thread through the harness engine, one without starts there), recorded in its history. One line each.
    pub fn move_off(&self, dead: &str, to: &str, why: &str, now_ms: u64) -> Result<Vec<String>> {
        let mut out = vec![];
        for m in self.store.all(false)? {
            if m.provider.as_deref() != Some(dead) { continue; }
            match m.thread.as_deref() {
                Some(thread) => {
                    if crate::harness::asked_move(thread).is_some_and(|a| a.instance == to) { continue; }
                    let ask = crate::harness::Asked { instance: to.to_owned(), model: None, effort: None, at_ms: now_ms };
                    self.store.set_meta(&Self::ask_key(thread), &serde_json::to_string(&ask)?)?;
                    crate::harness::ask_move(thread, ask);
                    out.push(format!("crewmate {} ({thread})", m.name));
                }
                None => {
                    self.store.set_meta(&Self::start_key(&m), to)?;
                    self.store.set(&m.name, "provider", to.to_owned().into())?;
                    out.push(format!("crewmate {} (no thread yet; starts there)", m.name));
                }
            }
            self.store.record(&m.name, "event", None, None, &format!("account: moving to {to}, because {why}"))?;
        }
        Ok(out)
    }
    /// The engine put `thread` on `to`: `crew_status` shows that now, not at the next look at the thread.
    pub fn moved(&self, thread: &str, to: &crate::harness::Selection, effort: Option<&str>) -> Result<()> {
        let Some(name) = self.store.crewmate_of(thread)? else { return Ok(()) };
        self.store.set_meta(&Self::error_key(&name), "")?;
        self.store.record(&name, "event", None, None, &format!("runs on {} now", to.instance))?;
        self.store.set(&name, "provider", to.instance.clone().into())?;
        self.store.set(&name, "model", to.model.clone().into())?;
        if let Some(e) = effort.filter(|e| !e.is_empty()) {
            self.store.set(&name, "effort", e.to_owned().into())?;
        }
        Ok(())
    }
    /// The engine could not move `thread` to `to`: clear the persisted ask, record the failure in history,
    /// and surface it on `crew_status` instead of leaving the crewmate silently stuck in "moving to …".
    pub fn move_failed(&self, thread: &str, to: &str, why: &str) -> Result<()> {
        let Some(name) = self.store.crewmate_of(thread)? else { return Ok(()) };
        let reason = one_line(why, 200);
        self.store.set_meta(&Self::ask_key(thread), "")?;
        self.store.set_meta(&Self::error_key(&name), &format!("move to {} failed: {reason}", crate::harness::name(to)))?;
        self.store.record(&name, "event", None, None, &format!("account: could not move to {to}: {reason}"))
    }
    /// A crewmate's account as `crew_status` shows it: where T3 runs it, and a move asked for and not made yet.
    fn account_words(&self, m: &Mate) -> String {
        let on = m.provider.as_deref().map(|p| format!("{} ({p})", crate::harness::name(p))).unwrap_or_else(|| "account not known yet".into());
        if let Some(a) = m.thread.as_deref().and_then(crate::harness::asked_move) {
            return format!("{on}, moving to {}", crate::harness::name(&a.instance));
        }
        match self.store.meta(&Self::error_key(&m.name)).ok().flatten().filter(|v| !v.is_empty()) {
            Some(err) => format!("{on} ({err})"),
            None => on,
        }
    }
    // ---- end n1122/misc ----
    /// `crew_schedule`: add, remove or list a crewmate's schedules. A firing goes straight into its thread through
    /// the inbox, without a turn of the agent; its result is in the digest.
    fn schedule(&self, a: &Value) -> Result<String> {
        let s = |k: &str| a[k].as_str().map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned);
        match a["action"].as_str().unwrap_or("list") {
            "add" => {
                let m = self.store.need(&s("name").context("name missing")?)?;
                ensure!(m.retired_ms.is_none(), "CREW_RETIRED: {} is retired", m.name);
                let when = s("when").context("when missing")?;
                let message = s("message").context("message missing: what the crewmate does each time")?;
                let next = next_fire(&when, now())?.context("when: that time has passed")?;
                let id = {
                    let db = self.store.db.lock().unwrap();
                    db.execute("INSERT INTO schedules(name,every,message,next_ms,created_ms) VALUES(?,?,?,?,?)", params![m.name, when, message, next, now()])?;
                    db.last_insert_rowid()
                };
                self.store.record(&m.name, "event", None, None, &format!("schedule {id} added: {when}: {}", one_line(&message, 200)))?;
                Ok(format!("Schedule {id} for {}: {when}, first at {}.", m.name, clock(next)))
            }
            "remove" => {
                let id = a["id"].as_i64().context("id missing")?;
                let name: Option<String> = self.store.db.lock().unwrap().query_row("SELECT name FROM schedules WHERE id=?", [id], |r| r.get(0)).optional()?;
                let name = name.with_context(|| format!("no schedule {id}"))?;
                self.store.db.lock().unwrap().execute("DELETE FROM schedules WHERE id=?", [id])?;
                self.store.record(&name, "event", None, None, &format!("schedule {id} removed"))?;
                Ok(format!("Schedule {id} of {name} removed."))
            }
            _ => {
                let rows = self.store.all_schedules()?;
                let rows: Vec<_> = rows.into_iter().filter(|r| s("name").is_none_or(|n| r.0.eq_ignore_ascii_case(&n))).collect();
                if rows.is_empty() {
                    return Ok("No crew schedules.".into());
                }
                Ok(rows.iter().map(|(name, id, every, message, next)| format!("{id} · {name} · {every} · next {} · {}", clock(*next), one_line(message, 100))).collect::<Vec<_>>().join("\n"))
            }
        }
    }
    /// `crew_retire`: its running turn stopped, its thread archived, its schedules and inbox ended; its record and
    /// history stay, and `crew_add` with its name brings it back.
    async fn retire(&self, name: &str, reason: Option<&str>, op: &str, permit: &DeliveryPermit) -> Result<String> {
        let m = self.store.need(name)?;
        ensure!(m.retired_ms.is_none(), "{} is already retired", m.name);
        let mut out = format!("{} retired; its history stays and crew_add brings it back.", m.name);
        if let Some(thread) = m.thread.as_deref().filter(|_| m.adopted) {
            let mut a = json!({"taskId":thread});
            if let Some(r) = reason {
                a["reason"] = json!(r);
            }
            match self.w()?.execute_inner("task_cancel", a, &format!("crew-retire:{op}"), permit).await {
                Ok(line) => out.push_str(&format!(" {line}")),
                Err(e) => out.push_str(&format!(" Its thread was not archived: {e:#}")),
            }
        }
        // Review 22 Nov N9: its ask goes with it, also from the engine's kept state after a restart.
        if let Some(thread) = m.thread.as_deref() {
            crate::harness::drop_move(thread);
            self.store.set_meta(&Self::ask_key(thread), "dropped")?;
        }
        self.store.set_meta(&Self::error_key(&m.name), "")?;
        let db = self.store.db.lock().unwrap();
        db.execute("UPDATE crew SET retired_ms=?,resume_run=NULL,waiting=NULL WHERE name=?", params![now(), m.name])?;
        db.execute("UPDATE inbox SET state='refused',how='retired' WHERE name=? AND state='pending'", [&m.name])?;
        db.execute("DELETE FROM schedules WHERE name=?", [&m.name])?;
        drop(db);
        self.store.record(&m.name, "event", None, None, &format!("retired{}", reason.map(|r| format!(": {r}")).unwrap_or_default()))?;
        Ok(out)
    }
}

// ---- the local command ----
/// `heimdall --crew <command>`: the way in for local processes (a project's server passing on Toby's notes).
/// - `tell <name> <file|-> [--id KEY]`: queues the file's text (or stdin) for an existing crewmate. Heimdall delivers it
///   on its next pass, records it, and its result goes into the crew's history. `--id` makes a retry the same message.
/// - `list`: the crew, one line each (read-only).
/// - `import <registry.md>`: the one-time migration of `Assistant/workers.md` (night pass only, not for project tools).
///
/// It may not create, change or retire a crewmate (outside `import`), start or read threads, or call any other tool:
/// it writes one inbox row in `crew.sqlite` and nothing else.
pub fn cli(args: &[String], data: impl FnOnce() -> Result<PathBuf>, stdin: &mut dyn std::io::Read) -> Result<String> {
    let usage = "usage: heimdall --crew tell <name> <file|-> [--id KEY] | list | import <registry.md>";
    let store = || -> Result<CrewStore> { CrewStore::open(&data()?.join("agent/crew.sqlite")) };
    match args.first().map(String::as_str) {
        Some("tell") => {
            let (name, file) = (args.get(1).context(usage)?, args.get(2).context(usage)?);
            let id = args.iter().position(|a| a == "--id").and_then(|i| args.get(i + 1));
            let mut text = String::new();
            if file == "-" {
                stdin.read_to_string(&mut text)?;
            } else {
                let meta = std::fs::metadata(file).with_context(|| format!("{file}: not readable"))?;
                ensure!(meta.len() as usize <= MESSAGE_BYTES, "{file}: at most {} KB", MESSAGE_BYTES / 1024);
                text = std::fs::read_to_string(file).with_context(|| format!("{file}: not UTF-8 text"))?;
            }
            let store = store()?;
            let name = &store.need(name)?.name;
            let op = match id {
                Some(k) => format!("local:{}:{k}", name.to_lowercase()),
                None => format!("local:{}", uuid::Uuid::new_v4()),
            };
            let n = store.queue(name, &text, "local", &op, false)?;
            Ok(format!("Queued for {name} as message {n}; Heimdall delivers it on its next pass (within a minute while it runs) and keeps it in {name}'s history."))
        }
        Some("list") => {
            let mates = store()?.all(false)?;
            if mates.is_empty() {
                return Ok("No crewmates.".into());
            }
            Ok(mates.iter().map(|m| format!("{} · {}{}", m.name, m.role, if m.paused { " · paused" } else { "" })).collect::<Vec<_>>().join("\n"))
        }
        Some("import") => {
            let file = args.get(1).context(usage)?;
            let text = std::fs::read_to_string(file)?;
            let vault = Path::new(file).canonicalize()?.parent().and_then(Path::parent).map(Path::to_path_buf).context("registry: not inside the Vault")?;
            let store = store()?;
            let mut added = vec![];
            for m in parse_registry(&text, &vault) {
                if store.get(&m.name)?.is_some() {
                    continue;
                }
                store.add(&m)?;
                store.set(&m.name, "imported", 1.into())?;
                store.record(&m.name, "event", None, None, "imported from the workers registry")?;
                added.push(m.name);
            }
            Ok(format!("Imported {} crewmates{}; Heimdall adopts their threads on its next pass.", added.len(), if added.is_empty() { String::new() } else { format!(": {}", added.join(", ")) }))
        }
        _ => bail!(usage),
    }
}

/// The states the Crew island draws: working (its thread runs, or it waits on its own sub-jobs), waiting (on Toby:
/// its thread holds a pending question or approval), failed, idle, paused.
pub const GLANCE_STATES: [&str; 5] = ["working", "waiting", "failed", "idle", "paused"];

/// One crewmate as the Crew island shows it (`Crew::glance`).
#[derive(Clone, Debug, PartialEq)]
pub struct Glance {
    pub name: String,
    pub role: String,
    /// One of `GLANCE_STATES`.
    pub state: String,
    /// Its next schedule, epoch ms.
    pub next_ms: Option<i64>,
    /// Its last result on one line (what an opened row shows).
    pub last: Option<String>,
}

/// A crewmate's island state from its record, its task row's T3 status and whether it waits on its sub-jobs. T3's own
/// `waiting` status is a pending approval or question: that waits on Toby, not on the crewmate's work. A crewmate not
/// started yet, or whose thread was lost, is idle (the next message starts it).
pub fn glance_state(m: &Mate, status: Option<&str>, sub_jobs: bool) -> &'static str {
    if m.paused {
        return "paused";
    }
    match status {
        Some("waiting") => "waiting",
        Some(s) if crate::threads::ACTIVE.contains(&s) => "working",
        _ if sub_jobs => "working",
        Some("failed") => "failed",
        // Bug note 2026-11-20T17-56-51: only a real pending question or approval in T3 is a wait on Toby. A finished
        // reply that only reads like a question ("awaiting", "staged build") was an orange "waits on you" with nothing
        // to open; Heimdall relays such a reply by voice instead.
        _ => "idle",
    }
}

/// The active workers of `Assistant/workers.md` (one line each: project · what it owns · T3 thread · model · standing
/// brief · started) as crewmates. Paths are made absolute from the Vault root; a brief "(to write)" is kept as the path
/// it will have.
pub fn parse_registry(text: &str, vault: &Path) -> Vec<Mate> {
    let mut out = vec![];
    let mut active = false;
    for line in text.lines() {
        if line.starts_with("## ") {
            active = line.trim() == "## Active";
            continue;
        }
        let Some(line) = line.strip_prefix("- ").filter(|_| active) else { continue };
        let parts: Vec<&str> = line.split(" · ").map(str::trim).collect();
        if parts.len() < 5 {
            continue;
        }
        let thread = parts[2].trim_start_matches("mcp:").to_owned();
        let thread = if parts[2].starts_with("mcp:") { format!("mcp:{thread}") } else { parts[2].to_owned() };
        let (model, effort, provider) = parse_model(parts[3]);
        let brief_raw = parts[4].replace("(to write)", "");
        let first = brief_raw.split_whitespace().next().unwrap_or("").to_owned();
        let brief = (!first.is_empty()).then(|| vault.join(&first));
        let folder = brief.as_ref().and_then(|b| b.parent()).filter(|p| p.is_dir()).map(|p| p.to_string_lossy().into_owned());
        let name: String = parts[0].chars().filter(|c| c.is_alphanumeric() || " -_.,()'".contains(*c)).collect::<String>().trim().chars().take(40).collect();
        if name.is_empty() {
            continue;
        }
        out.push(Mate {
            name,
            role: parts[1].to_owned(),
            folder,
            model,
            effort,
            provider,
            brief: brief.map(|b| b.to_string_lossy().into_owned()),
            thread: Some(thread),
            adopted: false,
            ..Default::default()
        });
    }
    out
}
fn parse_model(text: &str) -> (String, String, Option<String>) {
    let provider = text.split('(').nth(1).map(|p| p.trim_end_matches(')').trim().to_owned());
    let low = text.split('(').next().unwrap_or("").to_lowercase();
    let family = ["opus", "sonnet", "haiku", "fable"].into_iter().find(|f| low.contains(f)).unwrap_or("opus");
    let version = low.split_whitespace().find(|w| w.chars().next().is_some_and(|c| c.is_ascii_digit())).unwrap_or("5.5").replace('.', "-");
    let effort = ["low", "medium", "high", "xhigh", "max"].into_iter().find(|e| low.split_whitespace().any(|w| w == *e)).unwrap_or("medium");
    (format!("claude-{family}-{version}"), effort.to_owned(), provider)
}

/// Whether a kept launch's operation `op` is the start `base` names: `base` itself, or a relaunch of it (`{base}:rN`).
/// Exact, delimiter included (review 1202 #4): a prefix match took `...:on:claudeAgent_claude_code_2`'s kept launch for
/// `...:on:claudeAgent`'s, reused its operation for the other account and met REPLAY_CONFLICT (and SQL LIKE reads the
/// account's `_` as any character).
fn same_start(op: &str, base: &str) -> bool {
    op == base || op.strip_prefix(base).and_then(|rest| rest.strip_prefix(":r")).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn oversized_latest_history_survives_recovery_within_the_byte_budget() {
        let d = tempfile::tempdir().unwrap();
        let store = CrewStore::open(&d.path().join("crew.sqlite")).unwrap();
        store.db.lock().unwrap().execute("INSERT INTO crew(name,role,model,effort,created_ms) VALUES('Notes','read','a','medium',1)", []).unwrap();
        store.record("Notes", "event", None, None, &format!("Latest instruction {}", "ą".repeat(SUMMARY_BYTES))).unwrap();
        let summary = store.summary("Notes").unwrap();
        assert!(summary.contains("Latest instruction") && summary.len() <= SUMMARY_BYTES);
    }

    /// Review 1202 #4: a kept launch is reused only for the very start it was composed for.
    #[test]
    fn a_kept_launch_is_reused_only_for_its_own_start() {
        let base = "crew-start:7:first:on:claudeAgent";
        assert!(same_start(base, base));
        assert!(same_start("crew-start:7:first:on:claudeAgent:r2", base), "its relaunch");
        assert!(!same_start("crew-start:7:first:on:claudeAgent_claude_code_2", base), "another account");
        assert!(!same_start("crew-start:7:first:on:claudeAgent_claude_code_2:r1", base));
        assert!(!same_start("crew-start:7:first:on:claudeAgent", "crew-start:7:first"), "the start before its account was set");
        assert!(!same_start("crew-start:7:first:on:claudeAgentX", base));
        assert!(!same_start("crew-start:7:first:on:claudeAgent:r", base));
        assert!(!same_start("crew-start:17:first", "crew-start:1"));
    }
    #[test]
    fn registry_lines_become_crewmates() {
        let text = "# x\n## Active\n\n- SocialHub, builder · the approval hub · mcp:024c · Opus 5.5 medium (claudeAgent_claude_code_2) · Projects/SocialHub/WORKER.md · 14 Nov\n- Decider v7 · plan · mcp:aeb6 · Opus 5.5 high (claudeAgent) · Projects/Heimdall/lab/decider-v7/WORKER.md (to write) · 14 Nov\n## Retired\n- Old · x · mcp:1 · Opus 5.5 · a · b\n";
        let got = parse_registry(text, Path::new("/V"));
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].name, "SocialHub, builder");
        assert_eq!(got[0].thread.as_deref(), Some("mcp:024c"));
        assert_eq!((got[0].model.as_str(), got[0].effort.as_str()), ("claude-opus-5-5", "medium"));
        assert_eq!(got[0].provider.as_deref(), Some("claudeAgent_claude_code_2"));
        assert_eq!(got[1].brief.as_deref(), Some("/V/Projects/Heimdall/lab/decider-v7/WORKER.md"));
        assert_eq!(got[1].effort, "high");
    }
    /// ---- night1201 network ---- bug note 2026-11-30T16-06-00: a crewmate's turn that failed on a drop keeps its
    /// resume while the network is not seen back; any other failure is resumed as before.
    #[test]
    fn a_turn_that_failed_on_a_network_drop_waits_for_the_network() {
        let view = |text: &str| crate::harness::ThreadView { instance: "claudeAgent".into(), model: "m".into(), run: Some("r1".into()), state: "failed".into(), error: Some(text.into()), options: None };
        let net = agent::net::Net::new(agent::net::HOST);
        assert!(waits_for_network(&view("getaddrinfo ENOTFOUND api.anthropic.com"), 1_000, Some(&net), 2_000));
        assert_eq!(net.state().phase, agent::net::Phase::Checking, "the watcher is asked to look");
        assert!(!waits_for_network(&view("API Error: 500 internal"), 1_000, Some(&net), 2_000));
        // Review 1201 #1: a provider with no host of its own never waits.
        assert!(!waits_for_network(&view("getaddrinfo ENOTFOUND api.anthropic.com"), 1_000, None, 2_000));
    }
    #[test]
    fn stale_schedule_snapshots_cannot_fire_after_removal_or_twice() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = CrewStore::open(&dir.path().join("crew.sqlite"))?;
        store.db.lock().unwrap().execute_batch(
            "INSERT INTO crew(name,role,model,effort,created_ms) VALUES('a','r','m','e',0);
             INSERT INTO schedules(id,name,every,message,next_ms,created_ms) VALUES
             (1,'a','every 30 min','removed',10,0),(2,'a','every 30 min','repeat',10,0);")?;
        let first = store.due_schedules(10)?;
        let second = store.due_schedules(10)?;
        assert_eq!(first.len(), 2);
        store.db.lock().unwrap().execute("DELETE FROM schedules WHERE id=1", [])?;
        for (id, due) in first { store.fire_schedule(id, due, 10)?; }
        for (id, due) in second { store.fire_schedule(id, due, 11)?; }
        let db = store.db.lock().unwrap();
        let count = |sql| db.query_row(sql, [], |r| r.get::<_, i64>(0));
        assert_eq!(count("SELECT count(*) FROM inbox")?, 1);
        assert_eq!(count("SELECT count(*) FROM inbox WHERE op='schedule:2:10'")?, 1);
        assert_eq!(count("SELECT count(*) FROM history WHERE source='schedule'")?, 1);
        assert_eq!(count("SELECT next_ms FROM schedules WHERE id=2")?, 10 + 30 * 60_000);
        Ok(())
    }
    #[test]
    fn schedules_parse_and_advance() {
        use chrono::{Local, TimeZone};
        let base = Local.with_ymd_and_hms(2026, 11, 14, 18, 0, 0).unwrap().timestamp_millis();
        let at = |ms: i64| Local.timestamp_millis_opt(ms).unwrap().format("%a %H:%M").to_string();
        assert_eq!(at(next_fire("daily 07:00", base).unwrap().unwrap()), "Sun 07:00");
        assert_eq!(at(next_fire("daily 19:30", base).unwrap().unwrap()), "Sat 19:30");
        assert_eq!(at(next_fire("weekdays 07:00", base).unwrap().unwrap()), "Mon 07:00");
        assert_eq!(at(next_fire("weekly wed 09:00", base).unwrap().unwrap()), "Wed 09:00");
        assert_eq!(next_fire("every 30 min", base).unwrap().unwrap() - base, 30 * 60_000);
        assert!(next_fire("every 5 min", base).is_err());
        assert_eq!(next_fire("once 2026-11-13 07:00", base).unwrap(), None);
        assert!(next_fire("sometimes", base).is_err());
    }
    #[test]
    fn the_crew_island_state_reads_the_record_and_the_thread() {
        let m = |paused: bool, last_state: Option<&str>, last: Option<&str>| Mate {
            name: "Library".into(),
            role: "the library".into(),
            paused,
            last_state: last_state.map(Into::into),
            last_result: last.map(Into::into),
            ..Default::default()
        };
        let idle = m(false, None, None);
        assert_eq!(glance_state(&idle, None, false), "idle", "not started yet");
        assert_eq!(glance_state(&idle, Some("running"), false), "working");
        assert_eq!(glance_state(&idle, Some("starting"), false), "working");
        assert_eq!(glance_state(&idle, Some("waiting"), false), "waiting", "a pending request in T3 waits on Toby");
        assert_eq!(glance_state(&idle, Some("completed"), true), "working", "its sub-jobs still run");
        assert_eq!(glance_state(&idle, Some("failed"), false), "failed");
        assert_eq!(glance_state(&m(true, None, None), Some("running"), false), "paused", "paused wins");
        let asks = m(false, Some("completed"), Some("Built it.\n\nShould I install it on the phone?"));
        // Bug note 2026-11-20T17-56-51: a reply that reads like a question is no pending request: not orange.
        assert_eq!(glance_state(&asks, Some("completed"), false), "idle", "only a pending T3 request waits on Toby");
        let staged = m(false, Some("completed"), Some("Staged build ready to install; awaiting the night window."));
        assert_eq!(glance_state(&staged, Some("completed"), false), "idle");
        assert_eq!(glance_state(&asks, Some("running"), false), "working", "a new run is under way");
        let quiet = m(false, Some("completed"), Some("Filed three entries. Nothing needs Toby."));
        assert_eq!(glance_state(&quiet, Some("completed"), false), "idle");
        assert!(GLANCE_STATES.iter().all(|s| ["working", "waiting", "failed", "idle", "paused"].contains(s)));
    }
    #[test]
    fn missing_threads_are_recognised() {
        assert!(gone("T3_TOOL_FAILED: Thread not found"));
        assert!(!gone("T3 Code closed: connection refused"));
    }

    #[test]
    fn old_agent_source_never_carries_forward_to_unassigned_turns() {
        let d = tempfile::tempdir().unwrap();
        let store = CrewStore::open(&d.path().join("crew.sqlite")).unwrap();
        // A prior direct assignment finished and settled owed.
        store.set_run_source("t1", "r369", "agent", false, true).unwrap();
        store.owe("t1").unwrap();
        store.settle_owed("t1").unwrap();
        assert!(!store.owes("t1").unwrap());
        // Exact row still resolves as agent; settled thread never carries agent forward.
        assert_eq!(store.run_source_with("t1", "r369", true, Some("user_message")).unwrap(), ("agent".into(), false));
        assert_eq!(store.run_source_with("t1", "r370", false, Some("t3")).unwrap(), (UNASSIGNED_SOURCE.into(), false));
        assert_eq!(store.run_source_with("t1", "r371", false, Some("notification")).unwrap(), (UNASSIGNED_SOURCE.into(), false));
        assert_eq!(store.run_source_with("t1", "r372", false, Some("user_message")).unwrap(), (UNASSIGNED_SOURCE.into(), false));
        assert_eq!(store.run_source_with("t1", "r373", false, None).unwrap(), (UNASSIGNED_SOURCE.into(), false));
        assert_eq!(store.latest_source("t1").unwrap(), UNASSIGNED_SOURCE);
        assert!(!store.direct_run("t1", "r370").unwrap());
        // While a direct assignment is owed, T3 continuations and Heimdall-sent retries answer it,
        // while external MCP user_messages (not in runs or sent_runs) remain unassigned.
        store.owe("t1").unwrap();
        assert_eq!(store.run_source_with("t1", "r374", false, Some("user_message")).unwrap(), (UNASSIGNED_SOURCE.into(), false));
        assert_eq!(store.run_source_with("t1", "r375", false, Some("t3")).unwrap(), ("agent".into(), false));
        assert_eq!(store.run_source_with("t1", "r376", false, Some("notification")).unwrap(), ("agent".into(), false));
        assert_eq!(store.run_source_with("t1", "r377", true, Some("user_message")).unwrap(), ("agent".into(), false));
        assert_eq!(store.latest_source("t1").unwrap(), "agent");
        // A thread with no runs and no owed work never defaults to agent.
        assert_eq!(store.run_source_with("t2", "r1", false, Some("t3")).unwrap(), (UNASSIGNED_SOURCE.into(), false));
    }
}

/// A crewmate's model when none is named: the personal edition's task default; the public edition names no vendor.
#[cfg(not(feature = "public"))]
fn default_model() -> String { crate::workers::DEFAULT_TASK_MODEL.into() }
#[cfg(feature = "public")]
fn default_model() -> String { String::new() }
#[cfg(not(feature = "public"))]
fn default_effort() -> String { crate::workers::DEFAULT_TASK_EFFORT.into() }
#[cfg(feature = "public")]
fn default_effort() -> String { String::new() }
