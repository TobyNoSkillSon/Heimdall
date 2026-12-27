//! Which T3 threads are jobs Heimdall manages directly, the only ones Toby's surfaces show (Mac islands, the phone).
//! Toby, 14 Dec 18:10: Heimdall's relay starts workers (Heimdall MCP tasks, or T3 `delegate_task` children of the
//! relay itself); each worker manages its own T3 sub-agents, whose runs, reports, notices, counts and completions stay
//! with that worker and never reach an island or the phone.
//!
//! Ownership is decided by records and T3's own parent links, never by a job's title:
//! - a thread Heimdall started (`workers` kind 'task': `delegate_task`, `t3_call` launches, re-added threads) or
//!   launched or forked through `t3_call` (`owned_threads`) is direct;
//! - a T3 `delegate_task` child (`observer::delegated_child`) whose parent is a relay thread is direct;
//! - any other sub-agent thread with a parent (a worker's own sub-agents, a direct job's, the relay's native agents,
//!   children of Toby's threads) is nested;
//! - a top-level thread Heimdall sent a message into (`t3_thread_send`, a watch) is direct for its result and chat once
//!   the read before that send proved it top level and no relay or background call (`Workers::note_watch`); a watch
//!   that is a sub-agent is judged by its parent like any other, and one never read stays unknown;
//! - anything else (top-level threads Heimdall did not start, the relay itself, threads T3 no longer has) is unknown.
//!
//! A relay is the thread the live grant names, or a top-level thread with a relay title that is not one of Heimdall's
//! own tasks: ownership comes first (root cause, 14 Dec: the task "Heimdall relay audit · Astra and Opus [heimdall:…]"
//! begins like a relay title, was cached as a relay in `relay_parents`, and its sub-agents got job islands). A
//! recognized watch is no relay either, whatever its title says now (renamed, or the same as the relay's).
//!
//! Verdicts are kept in `worker_surface` with the parent they rest on, so a binding restored after a restart is
//! answered without T3 (`Workers::worker_surface`) and re-judged when that parent turns out to be a task.
use super::observer::{delegated_child, never_followed, relay_title};
use super::workers::Workers;
use anyhow::Result;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

/// The verdict table, and the repair of verdicts and relay caches that ownership contradicts (`Workers::open`).
pub(crate) fn migrate(db: &rusqlite::Connection) -> Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS worker_surface(thread TEXT PRIMARY KEY,direct INTEGER NOT NULL,parent TEXT,ms INTEGER NOT NULL);")?;
    repair(db)?;
    Ok(())
}

/// Recognized watches: threads Heimdall sent a message into (`workers` kind 'watch') that a read proved top level
/// (`Workers::note_watch`, verdict direct with no parent). None is ever a relay.
const WATCHED: &str =
    "SELECT s.thread FROM worker_surface s JOIN workers w ON w.thread=s.thread AND w.kind='watch' WHERE s.direct=1 AND s.parent IS NULL";

/// Ownership over title: a thread Heimdall started is never a relay, and a child judged direct because its parent was
/// taken for a relay is nested once that parent is known not to be one. Returns the rows changed.
pub(crate) fn repair(db: &rusqlite::Connection) -> Result<usize> {
    const OWNED: &str = "SELECT thread FROM workers WHERE kind='task' UNION SELECT thread FROM owned_threads";
    let mut n = db.execute(&format!("UPDATE relay_parents SET relay=0 WHERE relay=1 AND (thread IN ({OWNED}) OR thread IN ({WATCHED}))"), [])?;
    n += db.execute(
        &format!(
            "UPDATE worker_surface SET direct=0 WHERE direct=1 AND parent IS NOT NULL AND thread NOT IN ({OWNED})
             AND (parent IN ({OWNED}) OR parent IN ({WATCHED}) OR parent IN (SELECT thread FROM relay_parents WHERE relay=0))"
        ),
        [],
    )?;
    Ok(n)
}

impl Workers {
    /// Every thread Heimdall started (tasks, `t3_call` launches and forks).
    pub(crate) fn heimdall_threads(&self) -> Result<std::collections::HashSet<String>> {
        Ok(self
            .db
            .lock()
            .unwrap()
            .prepare("SELECT thread FROM workers WHERE kind='task' UNION SELECT thread FROM owned_threads")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
    /// Whether `thread` is a recognized watch (`WATCHED`): never a relay, whatever its title.
    pub(crate) fn recognized_watch(&self, thread: &str) -> Result<bool> {
        Ok(self.db.lock().unwrap().query_row(&format!("SELECT EXISTS(SELECT 1 FROM ({WATCHED}) WHERE thread=?)"), [thread], |r| r.get(0))?)
    }
    /// A thread Heimdall sent a message into and did not start (a watch), judged from the read shell T3 gave just
    /// before the send: `Some(true)` only when that shell is this thread, proven top level (`parentThreadId` present
    /// and null, no parent relationship), not the live relay and not a background, account-check, private or persona
    /// call. Recorded direct with no parent, and from then on never a relay (`recognized_watch`), so a rename or a title
    /// equal to the relay's makes none of its sub-agents the relay's jobs. Anything else (an unreadable shell, a
    /// sub-agent watch, which its parent decides, Heimdall's own thread, a thread not watched) is `None` and records
    /// nothing: unknown is never taken for direct.
    pub(crate) fn note_watch(&self, thread: &str, row: &Value) -> Result<Option<bool>> {
        if row["threadId"].as_str() != Some(thread) || self.owns(thread)? {
            return Ok(None);
        }
        let watched: bool = self.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM workers WHERE thread=? AND kind='watch')", [thread], |r| r.get(0))?;
        let top = row.get("parentThreadId").is_some_and(Value::is_null) && row["relationshipToParent"].is_null();
        if !watched || !top || self.client.live_relay().as_deref() == Some(thread) || row["title"].as_str().is_some_and(never_followed) {
            return Ok(None);
        }
        if self.recognized_watch(thread)? {
            return Ok(Some(true));
        }
        let db = self.db.lock().unwrap();
        db.execute(
            "INSERT INTO worker_surface(thread,direct,parent,ms) VALUES(?1,1,NULL,?2) ON CONFLICT(thread) DO UPDATE SET direct=1,parent=NULL,ms=?2",
            params![thread, crate::now_ms() as i64],
        )?;
        db.execute("INSERT OR REPLACE INTO relay_parents VALUES(?,0)", [thread])?;
        repair(&db)?;
        Ok(Some(true))
    }
    /// The repair of `migrate`, run again each observer pass (a task recorded since may contradict a cached relay).
    pub(crate) fn repair_surfaces(&self) -> Result<usize> {
        repair(&self.db.lock().unwrap())
    }
    /// Whether a T3 list row or read shell is one of Heimdall's relay threads: the live grant's thread, or top level
    /// with a relay title and not one of Heimdall's own threads.
    pub(crate) fn relay_row(&self, row: &Value) -> Result<bool> {
        let Some(thread) = row["threadId"].as_str() else { return Ok(false) };
        if self.owns(thread)? {
            return Ok(false);
        }
        if self.client.live_relay().as_deref() == Some(thread) {
            return Ok(true);
        }
        if self.recognized_watch(thread)? {
            return Ok(false);
        }
        Ok(row["parentThreadId"].as_str().is_none() && row["relationshipToParent"] != "subagent" && relay_title(row["title"].as_str().unwrap_or("")))
    }
    /// Records whether a listed top-level row is a relay (`relay_parents`), ownership first.
    pub(crate) fn note_relay_row(&self, row: &Value) -> Result<()> {
        let Some(thread) = row["threadId"].as_str() else { return Ok(()) };
        let relay = self.relay_row(row)?;
        self.db.lock().unwrap().execute("INSERT OR REPLACE INTO relay_parents VALUES(?,?)", params![thread, relay])?;
        Ok(())
    }
    /// Whether `thread` is a relay, from records when they decide it, else from one read of its shell (remembered).
    /// A Heimdall task is never one, whatever an older pass cached.
    pub(crate) async fn is_relay(&self, thread: &str) -> Result<bool> {
        if self.owns(thread)? {
            self.db.lock().unwrap().execute("UPDATE relay_parents SET relay=0 WHERE thread=? AND relay=1", [thread])?;
            return Ok(false);
        }
        if self.client.live_relay().as_deref() == Some(thread) {
            return Ok(true);
        }
        if self.recognized_watch(thread)? {
            self.db.lock().unwrap().execute("UPDATE relay_parents SET relay=0 WHERE thread=? AND relay=1", [thread])?;
            return Ok(false);
        }
        let known: Option<bool> = self.db.lock().unwrap().query_row("SELECT relay FROM relay_parents WHERE thread=?", [thread], |r| r.get(0)).optional()?;
        if let Some(relay) = known {
            return Ok(relay);
        }
        let t = self.client.call("t3_thread_read", json!({"threadId":thread,"limit":1,"maxCharsPerItem":1,"runLimit":1})).await?;
        let mut shell = t["thread"].clone();
        if !shell.is_object() {
            return Ok(false);
        }
        shell["threadId"] = json!(thread);
        let relay = self.relay_row(&shell)?;
        self.db.lock().unwrap().execute("INSERT OR REPLACE INTO relay_parents VALUES(?,?)", params![thread, relay])?;
        Ok(relay)
    }
    /// Records a verdict (before any callback runs for the thread). `parent` None keeps the parent already recorded.
    pub(crate) fn record_surface(&self, thread: &str, parent: Option<&str>, direct: bool) -> Result<()> {
        if thread.is_empty() {
            return Ok(());
        }
        self.db.lock().unwrap().execute(
            "INSERT INTO worker_surface(thread,direct,parent,ms) VALUES(?1,?2,?3,?4)
             ON CONFLICT(thread) DO UPDATE SET direct=?2,parent=COALESCE(?3,parent),ms=?4",
            params![thread, direct, parent, crate::now_ms() as i64],
        )?;
        Ok(())
    }
    /// Judges a T3 list row or read shell and records the verdict: `Some(true)` a job Heimdall manages directly,
    /// `Some(false)` a sub-agent nested under some other thread, `None` unknown (top-level threads Heimdall did not
    /// start, the relay, a sub-agent row without its parent).
    pub(crate) async fn surface_of(&self, row: &Value) -> Result<Option<bool>> {
        let Some(thread) = row["threadId"].as_str() else { return Ok(None) };
        if self.owns(thread)? {
            self.record_surface(thread, None, true)?;
            return Ok(Some(true));
        }
        if row["relationshipToParent"] != "subagent" {
            return Ok(None);
        }
        let Some(parent) = row["parentThreadId"].as_str().filter(|p| !p.is_empty()) else { return Ok(None) };
        let direct = delegated_child(row) && self.is_relay(parent).await?;
        self.record_surface(thread, Some(parent), direct)?;
        Ok(Some(direct))
    }
    /// The app's question for a thread on a surface (an island binding, a phone task row), from Heimdall's records
    /// alone: `Some(true)` a job Heimdall manages directly (its own task or launch, or a T3 `delegate_task` child of
    /// the relay), `Some(false)` a proven nested sub-agent (a worker's own, or any child whose parent is no relay),
    /// `None` unknown or unrelated (never judged, a top-level thread Heimdall did not start and never verified as a
    /// watch, the relay itself).
    /// A verdict of "direct" whose recorded parent is now known to be a Heimdall task or no relay reads nested.
    pub fn worker_surface(&self, thread: &str) -> Result<Option<bool>> {
        if self.owns(thread)? {
            return Ok(Some(true));
        }
        let row: Option<(bool, Option<String>)> =
            self.db.lock().unwrap().query_row("SELECT direct,parent FROM worker_surface WHERE thread=?", [thread], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        let Some((direct, parent)) = row else { return Ok(None) };
        if direct {
            if let Some(parent) = parent {
                let relay: Option<bool> = if self.owns(&parent)? {
                    Some(false)
                } else if self.client.live_relay().as_deref() == Some(parent.as_str()) {
                    Some(true)
                } else if self.recognized_watch(&parent)? {
                    Some(false)
                } else {
                    self.db.lock().unwrap().query_row("SELECT relay FROM relay_parents WHERE thread=?", [&parent], |r| r.get(0)).optional()?
                };
                if relay == Some(false) {
                    self.record_surface(thread, None, false)?;
                    return Ok(Some(false));
                }
            }
        }
        Ok(Some(direct))
    }
    /// `worker_surface`, and for a thread it cannot answer, one read of the thread's T3 shell (its parent link and how
    /// it was made) and, when needed, of its parent's: the verdict is recorded and returned. A thread T3 no longer has
    /// is `None`; any other failed read is the error. For bindings restored after a restart.
    pub async fn check_worker_surface(&self, thread: &str) -> Result<Option<bool>> {
        if let Some(known) = self.worker_surface(thread)? {
            return Ok(Some(known));
        }
        let r = match self.client.call("t3_thread_read", json!({"threadId":thread,"limit":1,"maxCharsPerItem":1,"runLimit":1})).await {
            Ok(r) => r,
            Err(e) if e.to_string().starts_with("T3_TOOL_FAILED") => return Ok(None),
            Err(e) => return Err(e),
        };
        let mut shell = r["thread"].clone();
        if !shell.is_object() {
            return Ok(None);
        }
        shell["threadId"] = json!(thread);
        self.surface_of(&shell).await
    }
}
