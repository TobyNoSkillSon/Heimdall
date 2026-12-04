//! t3native: Heimdall T3's journal (crates/journal). At the first T3 attach the journal under `<data>/journal` is
//! installed for the hooks (spool, notice outbox, decider verdicts, speech, islands), and one thread of its own copies
//! the relay thread and every crewmate thread out of T3 as their items finish (`heimdall_journal::capture`). It does
//! not depend on the agent runtime: an `AgentRuntime` restart only hands it the new T3 client. Images go to the
//! archive's image store by sha256; ones it refuses stay in `<data>/journal/images`. Personal and public editions
//! compile none of this.
// The start (`attach`) is compiled out of the app's test build (`Host::attach` never starts it there).
#![cfg_attr(test, allow(dead_code))]

use anyhow::{Context as _, Result};
use heimdall_journal::capture::{Capture, Cursors, ThreadReader};
use heimdall_journal::images::{DirImages, ImageSink, Layered, Stored};
use heimdall_journal::hook;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// The T3 client of the newest agent runtime (replaced at each attach).
static CLIENT: Mutex<Option<Arc<t3::Client>>> = Mutex::new(None);
static STARTED: OnceLock<()> = OnceLock::new();

/// T3's thread-read through the current T3 client.
struct T3Reader;

impl T3Reader {
    async fn call(&self, name: &str, args: Value) -> Result<Value> {
        let client = CLIENT.lock().unwrap().clone().context("T3_UNAVAILABLE: no T3 client yet")?;
        client.call(name, args).await
    }
}

#[async_trait::async_trait]
impl ThreadReader for T3Reader {
    async fn read(&self, args: Value) -> Result<Value> {
        self.call("t3_thread_read", args).await
    }
}

/// The archive's image store (`images`, by sha256), through a session of its own in the store.
struct ArchiveImages {
    session: PathBuf,
    journal: Mutex<Option<heimdall_archive::Journal>>,
}

impl ImageSink for ArchiveImages {
    fn put(&self, bytes: &[u8], mime: &str) -> Result<Stored> {
        let mut j = self.journal.lock().unwrap();
        if j.is_none() {
            *j = Some(heimdall_archive::Journal::open(&self.session)?);
        }
        Ok(Stored::new(j.as_ref().unwrap().image(bytes, mime)?, mime))
    }
}

/// How often the followed threads are looked for again (the relay by its title, crewmates from the crew store).
const DISCOVER_EVERY: Duration = Duration::from_secs(60);

/// Hands the journal this runtime's T3 client; the first call installs the journal and starts the capture thread.
/// Called from `Host::attach` (a plain thread, before the agent runtime exists), never in a lab run.
pub(crate) fn attach(data: &Path, client: Arc<t3::Client>) {
    *CLIENT.lock().unwrap() = Some(client);
    if STARTED.set(()).is_err() {
        return;
    }
    // The one writer the record's readers use too (`record::writer`: a second writer is refused the journal's lock);
    // the hooks and the capture write through the record (`record::sink`), so the readers' change token sees them.
    if let Err(e) = crate::record::open(data) {
        eprintln!("journal: not started: {e:#}");
        return;
    }
    let writer = match crate::record::writer(data) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("journal: not started: {e:#}");
            return;
        }
    };
    // Round 3 review (sol B1, sol S2, opus S3): forgets the journal has not applied yet (a crash between the archive's
    // forget and the journal's, a journal step that failed, a forget made before the switchover) run now.
    let resume_data = data.to_path_buf();
    let _ = std::thread::Builder::new().name("journal-forget-resume".into()).spawn(move || match crate::forget::resume(&resume_data) {
        Ok(0) => {}
        Ok(n) => eprintln!("journal: {n} unfinished forget(s) applied"),
        Err(e) => eprintln!("journal: unfinished forgets not applied yet: {e:#}"),
    });
    let store = Arc::new(ArchiveImages { session: data.join("archive").join("session-journal"), journal: Mutex::new(None) });
    let images: Arc<dyn ImageSink> = Arc::new(Layered { store, side: DirImages(writer.root().join("images")) });
    if !hook::install_for(Some(data), crate::record::sink(), images.clone()) {
        return;
    }
    let cursors = match Cursors::open(writer.root().join("cursors.json")) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("journal: T3 capture not started (cursors unreadable): {e:#}");
            return;
        }
    };
    let capture = Capture::new(crate::record::sink(), images, cursors);
    let crew_db = data.join("agent/crew.sqlite");
    let spawned = std::thread::Builder::new().name("journal-capture".into()).spawn(move || {
        let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(rt) => rt,
            Err(e) => {
                eprintln!("journal: T3 capture not started: {e:#}");
                return;
            }
        };
        rt.block_on(capture_loop(capture, crew_db));
    });
    if let Err(e) = spawned {
        eprintln!("journal: T3 capture not started: {e:#}");
    }
}

async fn capture_loop(capture: Capture, crew_db: PathBuf) {
    let reader = T3Reader;
    let mut found = Found::default();
    let mut discovered_at: Option<std::time::Instant> = None;
    let mut failing: HashSet<String> = HashSet::new();
    loop {
        if discovered_at.is_none_or(|t| t.elapsed() >= DISCOVER_EVERY) {
            discovered_at = Some(std::time::Instant::now());
            found.discover(&reader, &crew_db).await;
        }
        let due = hook::schedule().lock().unwrap().due(agent::now_ms());
        for (thread, actor) in due {
            let ticket = hook::schedule().lock().unwrap().ticket(&thread);
            let pass = capture.pass(&reader, &thread, &actor).await;
            match &pass {
                Ok(_) => {
                    failing.remove(&thread);
                }
                // A deleted thread is dropped; T3 refuses to read it again.
                Err(e) if gone(e) => {
                    eprintln!("journal: T3 thread {thread} is gone; no longer followed");
                    hook::schedule().lock().unwrap().unfollow(&thread);
                    failing.remove(&thread);
                    continue;
                }
                // Said once per thread until it reads again (T3 down); retried after a growing wait.
                Err(e) if failing.insert(thread.clone()) => eprintln!("journal: T3 thread {thread} not captured: {e:#}"),
                Err(_) => {}
            }
            hook::schedule().lock().unwrap().done(&thread, ticket, pass.as_ref().ok(), agent::now_ms());
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

fn gone(e: &anyhow::Error) -> bool {
    let m = format!("{e:#}");
    m.contains("thread_not_found") || m.contains("is no longer available")
}

/// The threads discovery follows: relay threads by T3's own listing, crewmates by the crew store.
#[derive(Default)]
struct Found {
    relays: HashSet<String>,
    crew: HashMap<String, String>,
    store: Option<t3::crew::CrewStore>,
}

impl Found {
    async fn discover(&mut self, reader: &T3Reader, crew_db: &Path) {
        if let Some(listed) = relay_threads(reader).await {
            let mut schedule = hook::schedule().lock().unwrap();
            let mut now = HashSet::new();
            for (id, archived) in listed {
                // An archived relay is read until caught up, then dropped.
                if archived {
                    schedule.retire(&id, "agent");
                } else {
                    schedule.follow(&id, "agent");
                    now.insert(id);
                }
            }
            // A relay that left the listing (renamed, deleted) is caught up once more, then dropped.
            for old in self.relays.difference(&now) {
                schedule.retire(old, "agent");
            }
            self.relays = now;
        }
        if self.store.is_none() && crew_db.exists() {
            self.store = t3::crew::CrewStore::open(crew_db).ok();
        }
        let Some(store) = &self.store else { return };
        let Ok(mates) = store.all(true) else { return };
        let mut schedule = hook::schedule().lock().unwrap();
        for m in mates {
            let Some(thread) = &m.thread else { continue };
            let actor = format!("crew:{}", m.name);
            // A crewmate given a new thread (`Crew::lose`): the old one is caught up, then dropped.
            if let Some(old) = self.crew.get(&m.name).filter(|old| *old != thread) {
                schedule.retire(old, &actor);
            }
            if m.retired_ms.is_some() {
                schedule.retire(thread, &actor);
                self.crew.remove(&m.name);
            } else {
                schedule.follow(thread, &actor);
                self.crew.insert(m.name.clone(), thread.clone());
            }
        }
    }
}

/// Heimdall's relay threads in T3 (id, archived): top level, launched over MCP, with a relay title (the rule of
/// `t3::orchestrator`'s relay shell: a thread the user named so in T3's window stays his). Every page of each title's
/// listing. None when T3 could not be asked.
async fn relay_threads(reader: &T3Reader) -> Option<Vec<(String, bool)>> {
    let mut out = Vec::new();
    for title in t3::observer::own_relay_titles() {
        let mut cursor: Option<Value> = None;
        for _ in 0..20 {
            let mut args = json!({"allProjects":true,"titleContains":title,"limit":50,"includeSubagents":false});
            if let Some(c) = &cursor {
                args["cursor"] = c.clone();
            }
            let page = reader.call("t3_thread_list", args).await.ok()?;
            for row in page["threads"].as_array().into_iter().flatten() {
                let Some(id) = row["threadId"].as_str().or_else(|| row["id"].as_str()) else { continue };
                if relay_row(row, title) {
                    out.push((id.to_owned(), row["archived"] == true));
                }
            }
            cursor = page.get("nextCursor").filter(|c| !c.is_null()).cloned();
            if cursor.is_none() {
                break;
            }
        }
    }
    Some(out)
}

/// A listed thread is one of Heimdall's relays: its title starts with a relay title, it is not a sub-thread, and it
/// was created over MCP (a listing that leaves the field out is taken at its title).
fn relay_row(row: &Value, title: &str) -> bool {
    row["title"].as_str().is_some_and(|t| t.starts_with(title))
        && row["parentThreadId"].is_null()
        && row.get("creationSource").and_then(Value::as_str).is_none_or(|s| s == "mcp")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_rows_are_heimdalls_own() {
        let t = t3::observer::RELAY_TITLES[1];
        assert!(relay_row(&json!({"title": format!("{t} 20 Nov"), "creationSource": "mcp", "parentThreadId": null}), t));
        assert!(relay_row(&json!({"title": t}), t));
        // A thread the user named so in T3's window, a sub-thread, another title.
        assert!(!relay_row(&json!({"title": t, "creationSource": "web"}), t));
        assert!(!relay_row(&json!({"title": t, "creationSource": "mcp", "parentThreadId": "p"}), t));
        assert!(!relay_row(&json!({"title": format!("notes on {t}"), "creationSource": "mcp"}), t));
    }

    #[test]
    fn a_deleted_thread_is_gone() {
        assert!(gone(&anyhow::anyhow!("T3_TOOL_FAILED: {{\"code\":\"thread_not_found\"}}")));
        assert!(gone(&anyhow::anyhow!("Thread x is no longer available.")));
        assert!(!gone(&anyhow::anyhow!("T3_TIMEOUT")));
    }
}
