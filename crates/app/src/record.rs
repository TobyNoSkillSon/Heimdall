//! ---- t3native ---- Heimdall's own record of the conversation (docs/editions.md, Heimdall T3).
//!
//! In the personal and public editions Pi's session file is the record: the plan refresher, Goals, the chat history
//! and a relay's takeover context read it (`pi_session.rs`, `chat_history.rs`, `emergency::conversation_tail`).
//! Heimdall T3 has no Pi, so those readers read Heimdall's journal instead, through the store lane's published API
//! (`heimdall-journal`: `JournalRead`, `JournalWrite`, `Record`; one JSONL file per day under `<data>/journal`), and
//! the relay's context lines are appended to it. This module is the readers' view over that API: session-shaped
//! message entries after a cursor (what the plan refresher, Goals and the chat history parse), the takeover context's
//! tail, and appends.
//!
//! Heimdall T3 installs the real day-file journal at start (`open`). Until something is installed (tests, and the
//! other editions, which never call this) the journal is empty and keeps nothing. What fills it beyond Heimdall's own
//! context lines (T3 items, heard speech, spoken replies) is the store lane's capture, not this module.
use heimdall_journal::{JournalRead, JournalWrite, Kind, Query, Record};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

/// A journal both readable and writable (the store lane's `JournalWriter`, `MemJournal` in tests).
pub trait Store: JournalRead + JournalWrite {}
impl<T: JournalRead + JournalWrite> Store for T {}

/// Reads empty, keeps nothing: what a process without an installed journal has.
pub struct Empty;
impl JournalRead for Empty {
    fn query(&self, _: &Query) -> anyhow::Result<Vec<Record>> { Ok(Vec::new()) }
}
impl JournalWrite for Empty {
    fn append(&self, _: Record) -> anyhow::Result<bool> { Ok(false) }
}

static CURRENT: RwLock<Option<Arc<dyn Store>>> = RwLock::new(None);

/// The journal this process uses: the installed one, else `Empty`.
pub fn current() -> Arc<dyn Store> {
    CURRENT.read().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_else(|| Arc::new(Empty))
}
/// Installs the journal (Heimdall T3's start; a `MemJournal` in tests). Returns the one it replaced. Appends through it
/// count (`generation`), so the readers notice every new record, whatever its time.
pub fn install(store: Arc<dyn Store>) -> Option<Arc<dyn Store>> {
    {
        // Under `LANDED`, as every landing: a read's `through` never sees this generation before `LAST_READABLE` does.
        let _l = LANDED.lock().unwrap_or_else(|e| e.into_inner());
        LAST_READABLE.store(GENERATION.fetch_add(1, Ordering::AcqRel) + 1, Ordering::Release);
    }
    CURRENT.write().unwrap_or_else(|e| e.into_inner()).replace(Arc::new(Counting(store, AtomicU64::new(0))))
}

/// Review 20 Nov, F04: the readers' change token. Bumped by every record that lands through `current()` or `sink()`
/// (and by `install`), so an append with the same or an older time than the newest record is still seen; 0 while no
/// journal is installed. Per process, like the readers' state.
static GENERATION: AtomicU64 = AtomicU64::new(0);
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// Round 3 (F32): every record that landed in this process, in landing order, as (generation after it, time, key), the
/// newest `LANDED_KEEP`. A reader takes from it what landed since its last read with a time before its window, so a
/// record kept with a time far behind the cursor (a long T3 outage backfilled with T3's own times, a catch-up after a
/// restart) is still read, once.
static LANDED: std::sync::Mutex<std::collections::VecDeque<(u64, u64, String)>> = std::sync::Mutex::new(std::collections::VecDeque::new());
/// How many landings `LANDED` keeps: the readers read on every change, so they fall this far behind only when stuck.
const LANDED_KEEP: usize = 50_000;
fn landed_now(key: String, t: u64) {
    {
        let mut l = LANDED.lock().unwrap_or_else(|e| e.into_inner());
        let generation = GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
        LAST_READABLE.store(generation, Ordering::Release);
        l.push_back((generation, t, key));
        while l.len() > LANDED_KEEP { l.pop_front(); }
    }
    notify_readable();
}
/// A record that landed but no reader takes (a tool call, a crewmate's line): the change token moves, `LANDED` keeps
/// nothing of it (round 3 review, opus S4 / neon S4: the late catch-up looked up every tool record of a backfill).
/// Its generation and time go to `BUMPS`, so a reader with nothing new to take moves its cursor as a read would.
fn bumped(t: u64) {
    let _l = LANDED.lock().unwrap_or_else(|e| e.into_inner());
    let generation = GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    let mut b = BUMPS.lock().unwrap_or_else(|e| e.into_inner());
    b.0.push_back((generation, t));
    while b.0.len() > LANDED_KEEP {
        if let Some((g, _)) = b.0.pop_front() { b.1 = b.1.max(g); }
    }
}

// ---- night1208 journal ---- bug notes 2026-12-07T22-26-50 item 1 and 2026-12-07T22-28-34: a reader with nothing new
// to take does not query the journal at all.
/// The generation of the newest landing a reader takes (or of the newest `install`).
static LAST_READABLE: AtomicU64 = AtomicU64::new(0);
/// The landings no reader takes, as (generation, time), the newest `LANDED_KEEP`, and the newest generation dropped.
static BUMPS: std::sync::Mutex<(std::collections::VecDeque<(u64, u64)>, u64)> = std::sync::Mutex::new((std::collections::VecDeque::new(), 0));
/// Tests: how many reads `nothing_new` answered.
#[cfg(test)]
static SKIPS: AtomicU64 = AtomicU64::new(0);
/// Per reader: the cursor its last read returned, and the store's change count (`JournalRead::changes`) before it.
static LAST_NEXT: std::sync::Mutex<Option<std::collections::HashMap<String, (u64, Option<u64>)>>> = std::sync::Mutex::new(None);
/// Called after each landing a reader takes (the chat's wake: it reads now instead of at its next poll).
static ON_READABLE: std::sync::Mutex<Vec<fn()>> = std::sync::Mutex::new(Vec::new());
/// Adds `f` to what each landing a reader takes calls, once (it must not block or append).
pub fn on_readable(f: fn()) {
    let mut v = ON_READABLE.lock().unwrap_or_else(|e| e.into_inner());
    if !v.iter().any(|g| std::ptr::fn_addr_eq(*g, f)) { v.push(f); }
}
fn notify_readable() {
    let fs: Vec<fn()> = ON_READABLE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for f in fs { f(); }
}
/// What a read of `reader` at `cursor` would return when no landing it takes came since its last read through
/// generation `since` (only landings no reader takes, which give no entries): no entries, and the cursor moved to the
/// newest such landing's time inside the read's window (`SLACK_MS` behind `cursor`), as the read would have moved it.
/// `None` when the read must run: the reader's first look, another cursor than its last read returned, a landing it
/// takes (or an `install`) since, the landings since no longer all kept, or a store change not counted here (a store
/// that does not count its changes is always read).
fn nothing_new(reader: &str, cursor: u64, since: Option<u64>, through: u64, changes: Option<u64>) -> Option<u64> {
    #[cfg(test)]
    if reader.starts_with("whole:") { return None; }
    let since = since?;
    // The store itself saw nothing it did not count here either (an append past `Counting`, a forget).
    changes?;
    if cursor == 0 || LAST_NEXT.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(reader) != Some(&(cursor, changes)) { return None; }
    if LAST_READABLE.load(Ordering::Acquire) > since { return None; }
    let b = BUMPS.lock().unwrap_or_else(|e| e.into_inner());
    if b.1 > since { return None; }
    #[cfg(test)]
    SKIPS.fetch_add(1, Ordering::AcqRel);
    let from = cursor.saturating_sub(SLACK_MS);
    Some(b.0.iter().rev().take_while(|(g, _)| *g > since).filter(|(g, t)| *g <= through && *t >= from).map(|(_, t)| *t).fold(cursor, u64::max))
}
// ---- end night1208 journal ----
/// Whether the readers can take `r` (its kind is conversation's and it is not a crewmate's).
fn readable(r: &Record) -> bool {
    (TO_HEIMDALL.contains(&r.kind) || FROM_HEIMDALL.contains(&r.kind)) && !r.actor.starts_with("crew:")
}
/// The keys and times of the records that landed after generation `since` and up to `through` with a time before
/// `before` (round 3 review, neon S4: with no upper bound, one landing between a read's generation and its query came
/// twice).
fn landed_late(since: u64, through: u64, before: u64) -> Vec<(u64, String)> {
    let l = LANDED.lock().unwrap_or_else(|e| e.into_inner());
    l.iter().rev().take_while(|(g, _, _)| *g > since).filter(|(g, t, _)| *g <= through && *t < before).map(|(_, t, k)| (*t, k.clone())).collect()
}

/// The installed journal with every landed append counted.
struct Counting(Arc<dyn Store>, AtomicU64);
impl JournalRead for Counting {
    fn query(&self, q: &Query) -> anyhow::Result<Vec<Record>> { self.0.query(q) }
    /// The store's changes `Counting` did not land itself (night1208 journal: a read skips only when these did not move).
    fn changes(&self) -> Option<u64> { self.0.changes().map(|c| c.wrapping_sub(self.1.load(Ordering::Acquire))) }
}
impl JournalWrite for Counting {
    fn append(&self, mut r: Record) -> anyhow::Result<bool> {
        // Integration review 21 Nov (F06): a relay binding token never lands, whatever wrote the record (a mirrored
        // relay message, a hook, the capture).
        r.text = heimdall_journal::redact::binding_tokens(&r.text);
        if !r.data.is_null() && r.data.to_string().contains("hb-") { heimdall_journal::redact::redact_record(&mut r); }
        let (key, t, readable) = (r.key.clone(), r.t, readable(&r));
        let landed = self.0.append(r)?;
        if landed { self.1.fetch_add(1, Ordering::AcqRel); }
        if landed { if readable { landed_now(key, t); } else { bumped(t); } }
        Ok(landed)
    }
    fn sync(&self) -> anyhow::Result<()> { self.0.sync() }
    fn forgotten(&self, r: &Record) -> bool { self.0.forgotten(r) }
}

/// What the journal's hooks and T3 capture write through (`journal_t3n::attach`): the installed journal, counted.
pub fn sink() -> Arc<dyn JournalWrite> {
    struct Forward;
    impl JournalWrite for Forward {
        fn append(&self, r: Record) -> anyhow::Result<bool> { current().append(r) }
        fn sync(&self) -> anyhow::Result<()> { current().sync() }
        fn forgotten(&self, r: &Record) -> bool { current().forgotten(r) }
    }
    Arc::new(Forward)
}
/// Heimdall T3's start: the day-file journal under `<data>/journal`, flushed at most once a second. Once per process:
/// a journal already installed stays.
pub fn open(data: &std::path::Path) -> anyhow::Result<()> {
    if CURRENT.read().unwrap_or_else(|e| e.into_inner()).is_some() { return Ok(()); }
    install(writer(data)?);
    Ok(())
}

/// The process's one writer of `<data>/journal`. The writer holds the journal's `flock` for its life, and a second
/// writer in the same process is refused it, so the readers here and the capture (`journal_t3n::attach`) share this
/// one (integration 20 Nov: each opened its own and the second never started).
pub fn writer(data: &std::path::Path) -> anyhow::Result<Arc<heimdall_journal::JournalWriter>> {
    static WRITERS: std::sync::Mutex<Vec<(std::path::PathBuf, Arc<heimdall_journal::JournalWriter>)>> = std::sync::Mutex::new(Vec::new());
    let mut writers = WRITERS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, w)) = writers.iter().find(|(d, _)| d == data) { return Ok(w.clone()); }
    let w = heimdall_journal::JournalWriter::open(data, heimdall_journal::SyncPolicy::default())?;
    writers.push((data.to_path_buf(), w.clone()));
    Ok(w)
}

/// The kinds that make the conversation as the readers see it: the user's side, then Heimdall's and its agent's.
const TO_HEIMDALL: [Kind; 5] = [Kind::Heard, Kind::Wake, Kind::Sent, Kind::Notice, Kind::UserMessage];
const FROM_HEIMDALL: [Kind; 3] = [Kind::AgentMessage, Kind::Spoken, Kind::TaskResult];

/// One context line Heimdall keeps (relayed input, the relay's mirrored actions, notices): a `notice` record of
/// Heimdall's own, `data.context` marking it as context, not a wake.
pub fn append(text: &str) -> anyhow::Result<()> {
    current().append(Record::now(Kind::Notice, "heimdall", text).data(json!({"context": true}))).map(|_| ())
}

/// A record's words as the conversation line: a heard line names its speaker.
fn words(r: &Record) -> String {
    match (&r.kind, r.data["speaker"].as_str()) {
        (Kind::Heard, Some(who)) => format!("{who}: {}", r.text),
        // Review 20 Nov, F05: the user's typed message reads as Pi's session marked it, so the chat history shows it as his.
        // Bug notes 2026-11-22T17-43-19 and 17-43-42: the typed hook keeps the words as the agent got them, marker
        // included, and the marker was put on twice; the chat stripped one and showed "[Heimdall typed message]".
        (Kind::UserMessage, _) => format!("{TYPED}{}", r.text.strip_prefix(TYPED).unwrap_or(&r.text)),
        _ => r.text.clone(),
    }
}
/// The line a typed message of the user's starts with in the agent's input (Pi's session marked it so).
const TYPED: &str = "[Heimdall typed message]\n";
fn conversational(r: &Record) -> Option<&'static str> {
    if r.text.trim().is_empty() { return None; }
    // Review 20 Nov, F07: a crewmate's thread (actor `crew:<name>`) is its own conversation, never Heimdall's.
    if r.actor.starts_with("crew:") { return None; }
    // Integration review 21 Nov (F18): a message in the relay's thread that Heimdall or another thread wrote (the relay
    // brief, relayed input, a harness resume) is already in the conversation as Heimdall's own record (heard, wake,
    // sent, notice); only the user's own typing in T3 is his typed message.
    if r.kind == Kind::UserMessage && r.actor != "owner" { return None; }
    // Bug notes 2026-11-22T17-43-19 and 17-43-42: a typed message is the user's `user_message` record (the typed hook); the
    // `sent` record of the same message handed to the relay or the agent is the same words again, and the notch showed
    // his message twice.
    if r.kind == Kind::Sent && (r.data["held"] == "typed" || r.text.contains(TYPED)) { return None; }
    if TO_HEIMDALL.contains(&r.kind) { Some("user") } else if FROM_HEIMDALL.contains(&r.kind) { Some("assistant") } else { None }
}
fn iso(t_ms: u64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(t_ms as i64).map(|d| d.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()).unwrap_or_default()
}

/// How far behind its cursor a reader looks again: a record can land after newer ones (a T3 item kept with T3's own
/// time, a clock step back); each reader skips what it already took in that window (`SEEN`).
const SLACK_MS: u64 = 10 * 60_000;
/// The newest records a whole read (cursor 0) takes: the readers' windows are far smaller.
const WHOLE_READ: usize = 20_000;
/// Per reader: the keys it took within `SLACK_MS` of its cursor, with their times.
static SEEN: std::sync::Mutex<Option<std::collections::HashMap<String, std::collections::HashMap<String, u64>>>> = std::sync::Mutex::new(None);
/// Per reader: the generation its last read saw through (`LANDED`).
static READ_THROUGH: std::sync::Mutex<Option<std::collections::HashMap<String, u64>>> = std::sync::Mutex::new(None);

/// What `reader` ("chat", "goals", "plan") has not taken yet after `cursor` (wall ms; 0: everything, newest
/// `WHOLE_READ`), as session-shaped message entries, oldest first, chained by `parentId`
/// (`{"type":"message","id","parentId","timestamp","message":{"role","content":[{"type":"text","text"}]}}`), and the cursor
/// after them (the newest record's time; unchanged when nothing is new). A record that lands up to `SLACK_MS` behind the
/// cursor is still taken, once, and so is one that lands in this process later than that (`LANDED`, round 3 F32).
/// Heimdall's own context lines (`append`) are not conversation: the readers never see them as anyone's words (Pi's
/// session kept them as custom entries those readers skip).
///
/// Round 3 review: the late records are looked up in one query, not one per record (opus S4, sol S4, neon S4), with the
/// shared readers' state locked only around its own changes (one read per reader at a time); a read whose journal query
/// fails takes nothing and moves nothing, so the same records come at the next read (neon S4); a reader's first look in
/// a process (Goals after a restart) reads `SLACK_MS` behind its saved cursor too, so a line that landed just before the
/// restart is not lost (sol S3; Goals' stream skips the ids it already holds).
pub fn read(reader: &str, cursor: u64) -> (Vec<Value>, u64) {
    let gate = {
        static GATES: std::sync::Mutex<Option<std::collections::HashMap<String, Arc<std::sync::Mutex<()>>>>> = std::sync::Mutex::new(None);
        GATES.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).entry(reader.to_owned()).or_default().clone()
    };
    let _one = gate.lock().unwrap_or_else(|e| e.into_inner());
    // Taken under `LANDED` (night1208 review): every landing up to `through` has noted itself (`LAST_READABLE`, `BUMPS`)
    // by then, so `nothing_new` never skips a conversation line whose generation it already counts as read.
    let through = { let _l = LANDED.lock().unwrap_or_else(|e| e.into_inner()); generation() };
    let since_read = READ_THROUGH.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).get(reader).copied();
    // ---- night1208 journal ---- nothing this reader takes landed since its last read: what the read would give, unread.
    // The store's changes that did not come through `Counting` (an append straight to the store, a forget).
    let changes = current().changes();
    if let Some(next) = nothing_new(reader, cursor, since_read, through, changes) {
        if let Some(seen) = SEEN.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|s| s.get_mut(reader)) { seen.retain(|_, t| *t + SLACK_MS >= next); }
        READ_THROUGH.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(reader.to_owned(), through);
        LAST_NEXT.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(reader.to_owned(), (next, changes));
        return (Vec::new(), next);
    }
    let since = since_read.unwrap_or(0);
    let q = match cursor {
        0 => Query { last: Some(WHOLE_READ), ..Query::default() },
        c => Query { from: Some(c.saturating_sub(SLACK_MS)), ..Query::default() },
    };
    let store = current();
    let mut records: Vec<Record> = match store.query(&q) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Journal: not read: {e:#}");
            return (Vec::new(), cursor);
        }
    };
    // Records that landed since the last read with a time before this window (a whole read takes everything already).
    if let Some(from) = q.from {
        let have: std::collections::HashSet<String> = records.iter().map(|r| r.key.clone()).collect();
        let late: Vec<(u64, String)> = landed_late(since, through, from).into_iter().filter(|(_, k)| !have.contains(k)).collect();
        if let Some(oldest) = late.iter().map(|(t, _)| *t).min() {
            let keys: std::collections::HashSet<&str> = late.iter().map(|(_, k)| k.as_str()).collect();
            match store.query(&Query { from: Some(oldest), to: Some(from), ..Query::default() }) {
                Ok(found) => records.extend(found.into_iter().filter(|r| keys.contains(r.key.as_str()))),
                Err(e) => {
                    eprintln!("Journal: not read: {e:#}");
                    return (Vec::new(), cursor);
                }
            }
            records.sort_by_key(|r| r.t);
        }
    }
    let records: Vec<Record> = {
        let mut seen_all = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        let seen = seen_all.get_or_insert_with(Default::default).entry(reader.to_owned()).or_default();
        let records: Vec<Record> = records.into_iter().filter(|r| cursor == 0 || !seen.contains_key(&r.key)).collect();
        let next = records.iter().map(|r| r.t).max().unwrap_or(cursor).max(cursor);
        if cursor == 0 { seen.clear(); }
        for r in &records { seen.insert(r.key.clone(), r.t); }
        seen.retain(|_, t| *t + SLACK_MS >= next);
        records
    };
    READ_THROUGH.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(reader.to_owned(), through);
    let next = records.iter().map(|r| r.t).max().unwrap_or(cursor).max(cursor);
    LAST_NEXT.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(reader.to_owned(), (next, changes));
    let mut parent: Option<String> = None;
    let entries = records.iter().filter(|r| r.data["context"] != Value::Bool(true)).filter_map(|r| {
        let role = conversational(r)?;
        let entry = json!({"type": "message", "id": r.key, "parentId": parent, "timestamp": iso(r.t),
            "message": {"role": role, "content": [{"type": "text", "text": words(r)}]}});
        parent = Some(r.key.clone());
        Some(entry)
    }).collect();
    (entries, next)
}
/// Round 3 review (sol S3): `reader` could not take what its last read gave (Goals' ingest failed): its next read starts
/// again as a first look, so those lines come again.
pub fn reset(reader: &str) {
    if let Some(s) = SEEN.lock().unwrap_or_else(|e| e.into_inner()).as_mut() { s.remove(reader); }
    if let Some(r) = READ_THROUGH.lock().unwrap_or_else(|e| e.into_inner()).as_mut() { r.remove(reader); }
    if let Some(r) = LAST_NEXT.lock().unwrap_or_else(|e| e.into_inner()).as_mut() { r.remove(reader); }
}
/// Per reader: the time cursor `read_changed` continues from.
static CURSORS: std::sync::Mutex<Option<std::collections::HashMap<String, u64>>> = std::sync::Mutex::new(None);

/// What `reader` has not taken yet, continuing from its own time cursor (`whole`: from the start, the newest
/// `WHOLE_READ`). The readers call it when `generation` moved (F04), so a late or same-time record is never missed.
pub fn read_changed(reader: &str, whole: bool) -> Vec<Value> {
    let cursor = if whole { 0 } else { CURSORS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).get(reader).copied().unwrap_or(0) };
    let (entries, next) = read(reader, cursor);
    CURSORS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(reader.to_owned(), next);
    entries
}

/// Review 20 Nov, F07: the newest `n` conversation records as session-shaped entries, oldest first (the plan
/// refresher's bounded view: never a whole 20,000-record read on each pass).
pub fn recent(n: usize) -> Vec<Value> {
    let kinds: Vec<Kind> = TO_HEIMDALL.iter().chain(FROM_HEIMDALL.iter()).cloned().collect();
    let wanted = |r: &&Record| r.data["context"] != Value::Bool(true) && conversational(r).is_some();
    // Integration review 21 Nov (F19): crewmates' threads and context lines share these kinds, so the newest `n` alone
    // could hold no conversation at all; the window grows until it has `n` lines or holds everything there is.
    let mut take = n.max(1);
    let records = loop {
        let got = current().tail(&kinds, take).unwrap_or_default();
        if got.iter().filter(wanted).count() >= n || got.len() < take || take >= WHOLE_READ { break got; }
        take = (take * 4).min(WHOLE_READ);
    };
    let keep: Vec<&Record> = records.iter().filter(wanted).collect();
    let keep = &keep[keep.len().saturating_sub(n)..];
    let mut parent: Option<String> = None;
    keep.iter().filter_map(|r| {
        let role = conversational(r)?;
        let entry = json!({"type": "message", "id": r.key, "parentId": parent, "timestamp": iso(r.t),
            "message": {"role": role, "content": [{"type": "text", "text": words(r)}]}});
        parent = Some(r.key.clone());
        Some(entry)
    }).collect()
}

/// The conversation's last `bytes` as `To Heimdall:` / `Heimdall:` lines, oldest first (a relay takeover's context).
pub fn tail(bytes: usize) -> String {
    let kinds: Vec<Kind> = TO_HEIMDALL.iter().chain(FROM_HEIMDALL.iter()).cloned().collect();
    let records = current().tail(&kinds, 2_000).unwrap_or_default();
    let mut lines: Vec<String> = vec![];
    let mut used = 0;
    for r in records.iter().rev() {
        let Some(role) = conversational(r) else { continue };
        let at = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(r.t as i64).map(|d| d.with_timezone(&chrono::Local).format("%H:%M").to_string()).unwrap_or_default();
        let line = format!("[{at}] {}: {}", if role == "user" { "To Heimdall" } else { "Heimdall" }, words(r));
        if used + line.len() + 1 > bytes { break; }
        used += line.len() + 1;
        lines.push(line);
    }
    lines.reverse();
    lines.join("\n")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use heimdall_journal::MemJournal;

    /// Installs a fresh in-memory journal for one test (nextest runs each test in its own process).
    pub(crate) fn memory() -> Arc<MemJournal> {
        let m = Arc::new(MemJournal::default());
        install(m.clone());
        m
    }

    #[test]
    fn a_same_time_or_late_append_still_moves_the_change_token_and_is_read() {
        // Review 20 Nov, F04: the token was the newest record's time; these two appends never moved it.
        let m = memory();
        current().append(Record::at("hd:a", 5_000, Kind::Heard, "owner").text("first")).unwrap();
        let first = read_changed("t-f04", true);
        assert_eq!(first.len(), 1);
        let g = generation();
        current().append(Record::at("hd:b", 5_000, Kind::Heard, "owner").text("same millisecond")).unwrap();
        assert!(generation() > g);
        sink().append(Record::at("hd:c", 4_000, Kind::AgentMessage, "agent").text("late, older time")).unwrap();
        let next: Vec<String> = read_changed("t-f04", false).iter().map(|e| e["message"]["content"][0]["text"].as_str().unwrap().to_owned()).collect();
        assert_eq!(next, vec!["late, older time".to_string(), "same millisecond".to_string()]);
        assert_eq!(m.query(&Query::default()).unwrap().len(), 3);
    }

    /// Round 3 (F32): a record that lands far more than `SLACK_MS` behind a reader's cursor (a long T3 outage backfilled
    /// with T3's own times) is read once, and so is one backfilled before a reader's first look after a restart (its
    /// saved cursor is newer); nothing comes twice.
    #[test]
    fn a_record_landing_hours_behind_the_cursor_is_still_read_once() {
        let _m = memory();
        let hour = 3_600_000;
        current().append(Record::at("hd:now", 10 * hour, Kind::Heard, "owner").text("now")).unwrap();
        assert_eq!(read_changed("t-f32", true).len(), 1);
        sink().append(Record::at("t3:relay:old", 7 * hour, Kind::AgentMessage, "agent").text("three hours late")).unwrap();
        current().append(Record::at("hd:next", 10 * hour + 1, Kind::Heard, "owner").text("next")).unwrap();
        let texts = |v: Vec<Value>| v.iter().map(|e| e["message"]["content"][0]["text"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        assert_eq!(texts(read_changed("t-f32", false)), ["three hours late", "next"]);
        assert!(read_changed("t-f32", false).is_empty(), "nothing twice");
    }

    /// Round 3 (F32): a reader's first look in this process with a cursor saved before the restart takes what the
    /// restart's catch-up backfilled behind that cursor. Round 3 review (sol S3): it also reads `SLACK_MS` behind the
    /// cursor, so a line that landed just before the restart (same millisecond, or late) is not lost; Goals' stream skips
    /// the ids it already holds.
    #[test]
    fn a_first_look_after_a_restart_takes_the_catch_ups_old_records() {
        let m = memory();
        let hour = 3_600_000;
        m.append(Record::at("hd:before", 20 * hour, Kind::Heard, "owner").text("landed just before the restart")).unwrap();
        m.append(Record::at("hd:older", 19 * hour, Kind::Heard, "owner").text("long read")).unwrap();
        sink().append(Record::at("t3:relay:caught-up", 15 * hour, Kind::AgentMessage, "agent").text("backfilled")).unwrap();
        let texts = |v: Vec<Value>| v.iter().map(|e| e["message"]["content"][0]["text"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        let (first, next) = read("t-f32-goals", 20 * hour);
        assert_eq!(texts(first), ["backfilled", "landed just before the restart"]);
        assert_eq!(next, 20 * hour, "the cursor never goes back");
        assert!(read("t-f32-goals", next).0.is_empty());
    }

    /// Round 3 review (neon S4): a late record that lands after a read took its generation is left for the next read
    /// (taken with no upper bound, it came twice); tool records and crewmates' lines never enter the late list (one
    /// lookup each made a backfill slow).
    #[test]
    fn the_late_list_has_an_upper_bound_and_only_what_readers_take() {
        let _m = memory();
        let through = generation();
        sink().append(Record::at("t3:relay:late-bound", 1_000, Kind::AgentMessage, "agent").text("late")).unwrap();
        sink().append(Record::at("t3:relay:tool-late:call", 1_000, Kind::ToolCall, "agent").text("look")).unwrap();
        sink().append(Record::at("t3:crew:late", 1_000, Kind::AgentMessage, "crew:scout").text("crew")).unwrap();
        assert!(landed_late(through, through, 10_000).is_empty(), "landed after the read's generation: the next read's");
        let keys: Vec<String> = landed_late(through, generation(), 10_000).into_iter().map(|(_, k)| k).collect();
        assert_eq!(keys, ["t3:relay:late-bound"]);
    }

    /// Round 3 review (neon S4): a read whose journal query fails takes nothing and moves nothing; the late record comes
    /// at the next read.
    #[test]
    fn a_failed_query_loses_no_late_record() {
        struct Flaky(Arc<MemJournal>, std::sync::atomic::AtomicBool);
        impl JournalRead for Flaky {
            fn query(&self, q: &Query) -> anyhow::Result<Vec<Record>> {
                anyhow::ensure!(!self.1.swap(false, Ordering::AcqRel), "disk error (test)");
                self.0.query(q)
            }
        }
        impl JournalWrite for Flaky {
            fn append(&self, r: Record) -> anyhow::Result<bool> { self.0.append(r) }
        }
        let flaky = Arc::new(Flaky(Arc::new(MemJournal::default()), std::sync::atomic::AtomicBool::new(false)));
        install(flaky.clone());
        let hour = 3_600_000;
        current().append(Record::at("hd:now-flaky", 10 * hour, Kind::Heard, "owner").text("now")).unwrap();
        assert_eq!(read_changed("t-flaky", true).len(), 1);
        sink().append(Record::at("t3:relay:flaky-late", 7 * hour, Kind::AgentMessage, "agent").text("late")).unwrap();
        flaky.1.store(true, Ordering::Release);
        assert!(read_changed("t-flaky", false).is_empty(), "the failed read takes nothing");
        let texts: Vec<String> = read_changed("t-flaky", false).iter().map(|e| e["message"]["content"][0]["text"].as_str().unwrap().to_owned()).collect();
        assert_eq!(texts, ["late"]);
    }

    /// Bug notes 2026-12-07T22-26-50 item 1 and 2026-12-07T22-28-34: a read with nothing new for its reader skips the
    /// journal and gives what the full read gives, entries and cursor, through a random mix of conversation lines, tool
    /// records, crewmates' lines, late records (inside and far outside the window), same-time records and a reset.
    /// Readers named `whole:` always run the full read (the reference); each pair reads the same journal.
    #[test]
    fn a_read_with_nothing_new_gives_what_the_full_read_gives() {
        let _m = memory();
        let mut seed: u64 = 0x2545F4914F6CDD1D;
        let mut rand = move |n: u64| { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; seed % n };
        let (mut cursors, mut whole_cursors) = ([0u64; 2], [0u64; 2]);
        let mut now = 50 * 3_600_000u64;
        let mut skipped = 0;
        for step in 0..3_000u32 {
            for _ in 0..rand(4) {
                now += rand(90_000);
                let t = match rand(10) { 0 => now.saturating_sub(rand(2 * SLACK_MS)), 1 => now.saturating_sub(5 * 3_600_000), 2 => now, _ => now + rand(1_000) };
                let key = format!("k{step}-{}", rand(1 << 40));
                let r = match rand(8) {
                    0 => Record::at(key, t, Kind::Heard, "owner").text("words").data(json!({"speaker": "User"})),
                    1 => Record::at(key, t, Kind::AgentMessage, "agent").text("reply"),
                    2 => Record::at(key, t, Kind::AgentMessage, "crew:scout").text("crew"),
                    3 => Record::at(key, t, Kind::Verdict, "heimdall").text("send"),
                    4 => Record::at(key, t, Kind::Notice, "heimdall").text("ctx").data(json!({"context": true})),
                    _ => Record::at(key, t, Kind::ToolResult, "tool").text("output"),
                };
                sink().append(r).unwrap();
            }
            for i in 0..2 {
                let (name, whole) = (format!("skip-eq-{i}"), format!("whole:skip-eq-{i}"));
                let before = SKIPS.load(Ordering::Acquire);
                let (a, next_a) = read(&name, cursors[i]);
                let (b, next_b) = read(&whole, whole_cursors[i]);
                assert_eq!((a, next_a), (b, next_b), "step {step}, reader {i}");
                skipped += SKIPS.load(Ordering::Acquire) - before;
                (cursors[i], whole_cursors[i]) = (next_a, next_b);
            }
            if step % 700 == 699 { reset("skip-eq-1"); reset("whole:skip-eq-1"); }
        }
        assert!(skipped > 100, "reads with nothing new were skipped: {skipped}");
    }

    /// Night1208 review: with appends racing reads on other threads, no conversation line is skipped: every one is read
    /// once by a reader that keeps reading (a read that took the new generation before the landing noted itself skipped
    /// it for good).
    #[test]
    fn racing_appends_never_hide_a_conversation_line_from_the_skip() {
        let _m = memory();
        let writers: Vec<_> = (0..4).map(|w| std::thread::spawn(move || {
            for i in 0..500u64 {
                let t = 10_000_000 + i * 10 + w;
                sink().append(Record::at(format!("race-tool-{w}-{i}"), t, Kind::ToolResult, "tool").text("out")).unwrap();
                sink().append(Record::at(format!("race-{w}-{i}"), t, Kind::Heard, "owner").text(format!("{w}-{i}"))).unwrap();
            }
        })).collect();
        let mut got = std::collections::HashSet::new();
        let mut cursor = 0;
        let mut first = true;
        while writers.iter().any(|h| !h.is_finished()) {
            let (e, next) = read("race", if first { 0 } else { cursor });
            first = false;
            cursor = next;
            for x in e { assert!(got.insert(x["id"].as_str().unwrap().to_owned()), "twice: {x}"); }
        }
        for h in writers { h.join().unwrap(); }
        let (e, _) = read("race", cursor);
        for x in e { assert!(got.insert(x["id"].as_str().unwrap().to_owned()), "twice: {x}"); }
        assert_eq!(got.len(), 2_000, "every line once");
    }

    /// A conversation line wakes what `on_readable` registered; a tool record does not.
    #[test]
    fn a_conversation_line_wakes_the_reader_and_a_tool_record_does_not() {
        static WOKEN: AtomicU64 = AtomicU64::new(0);
        fn woke() { WOKEN.fetch_add(1, Ordering::AcqRel); }
        let _m = memory();
        on_readable(woke);
        on_readable(woke);
        sink().append(Record::at("hd:tool-wake", 1_000, Kind::ToolResult, "tool").text("out")).unwrap();
        assert_eq!(WOKEN.load(Ordering::Acquire), 0);
        sink().append(Record::at("hd:heard-wake", 1_001, Kind::Heard, "owner").text("hi")).unwrap();
        assert_eq!(WOKEN.load(Ordering::Acquire), 1, "once, however often registered");
    }

    #[test]
    fn what_the_hooks_record_reaches_the_readers() {
        // Review 20 Nov, F03: the readers read what the store lane's hooks write (heard, typed, spoken), through the
        // record's sink, as `journal_t3n::attach` installs them.
        let _m = memory();
        let dir = tempfile::tempdir().unwrap();
        // The hooks are the process's, installed once: whichever test comes first installs this same sink (`sink()`).
        heimdall_journal::hook::install(sink(), Arc::new(heimdall_journal::images::DirImages(dir.path().to_path_buf())));
        let g = generation();
        heimdall_journal::hook::heard("u1", 0, "mic", "User", "what's on today?", true);
        heimdall_journal::hook::typed("t1", "and book the train");
        heimdall_journal::hook::spoken("s1", "Two meetings, and the train is booked.", "en", "mac");
        assert!(heimdall_journal::hook::flush(std::time::Duration::from_secs(5)));
        assert!(generation() >= g + 3, "each landed record moves the token");
        let texts: Vec<String> = read_changed("t-f03", true).iter().map(|e| format!("{}: {}", e["message"]["role"].as_str().unwrap(), e["message"]["content"][0]["text"].as_str().unwrap())).collect();
        assert_eq!(texts, vec!["user: User: what's on today?".to_string(), "user: [Heimdall typed message]\nand book the train".to_string(), "assistant: Two meetings, and the train is booked.".to_string()]);
    }

    #[test]
    fn a_typed_message_reaches_the_chat_once_without_a_visible_marker() {
        // Bug notes 2026-11-22T17-43-19 and 17-43-42: "refresh the jobsearch" typed in the notch panel showed twice, once
        // as "[Heimdall typed message] refresh the jobsearch". The typed hook kept the agent's input, marker included,
        // and the words got the marker again; the relay's `sent` record of the same message made the second row.
        let _m = memory();
        let dir = tempfile::tempdir().unwrap();
        // The hooks are the process's, installed once: whichever test comes first installs this same sink (`sink()`).
        heimdall_journal::hook::install(sink(), Arc::new(heimdall_journal::images::DirImages(dir.path().to_path_buf())));
        let input = "[Heimdall typed message]\nrefresh the jobsearch";
        heimdall_journal::hook::typed("echo-1", input);
        heimdall_journal::hook::relayed("echo-1", "typed", input);
        heimdall_journal::hook::sent("echo-2", None, &format!("[Heimdall delivery: echo-2]\n{input}"), json!({}));
        assert!(heimdall_journal::hook::flush(std::time::Duration::from_secs(5)));
        let entries = read_changed("t-typed-once", true);
        let texts: Vec<String> = entries.iter().map(|e| e["message"]["content"][0]["text"].as_str().unwrap().to_owned()).collect();
        assert_eq!(texts, vec![input.to_string()], "one row, one marker");
        // As the notch builds its rows from these entries: his words alone.
        let mut h = crate::chat_history::History::default();
        for e in &entries { h.entry(e, 0); }
        let rows: Vec<String> = h.rows(0).iter().filter_map(|e| match &e.kind { ui::chat::ChatKind::User(t) => Some(t.clone()), _ => None }).collect();
        assert_eq!(rows, vec!["refresh the jobsearch".to_string()]);
    }

    #[test]
    fn typed_lines_carry_the_typed_marker_and_crew_threads_stay_out() {
        // Review 20 Nov, F05 and F07.
        let m = memory();
        m.append(Record::at("hd:t", 1_000, Kind::UserMessage, "owner").text("book it")).unwrap();
        m.append(Record::at("t3:crew:1", 2_000, Kind::AgentMessage, "crew:scout").text("crew reply")).unwrap();
        m.append(Record::at("t3:relay:1", 3_000, Kind::AgentMessage, "agent").text("Booked.")).unwrap();
        let texts: Vec<String> = recent(100).iter().map(|e| e["message"]["content"][0]["text"].as_str().unwrap().to_owned()).collect();
        assert_eq!(texts, vec!["[Heimdall typed message]\nbook it".to_string(), "Booked.".to_string()]);
    }

    #[test]
    fn heimdalls_own_messages_in_the_relay_thread_are_no_typed_lines_and_carry_no_binding_token() {
        // Integration review 21 Nov, F06 and F18: the relay brief and a harness resume message (with its token) were read
        // back as the user's typed messages, and the token was kept whole.
        let m = memory();
        let token = "hb-0123456789abcdef0123456789abcdef0123456789abcdef";
        current().append(Record::at("t3:relay:0", 1_000, Kind::UserMessage, "heimdall").text("You are Heimdall's relay. The brief…")).unwrap();
        current().append(Record::at("t3:relay:1", 2_000, Kind::UserMessage, "heimdall").text(format!("Your run stopped. Call bind_session with token {token}."))).unwrap();
        current().append(Record::at("t3:relay:2", 3_000, Kind::UserMessage, "owner").text("typed in T3")).unwrap();
        let texts: Vec<String> = recent(100).iter().map(|e| e["message"]["content"][0]["text"].as_str().unwrap().to_owned()).collect();
        assert_eq!(texts, vec!["[Heimdall typed message]\ntyped in T3".to_string()]);
        let kept = serde_json::to_string(&m.query(&Query::default()).unwrap()).unwrap();
        assert!(!kept.contains("0123456789abcdef0123") && kept.contains("hb-[redacted]"), "{kept}");
    }

    #[test]
    fn busy_crewmates_never_push_the_conversation_out_of_the_recent_view() {
        // Integration review 21 Nov (F19).
        let m = memory();
        m.append(Record::at("hd:t", 1_000, Kind::UserMessage, "owner").text("book it")).unwrap();
        for i in 0..50 { m.append(Record::at(format!("t3:c:{i}"), 2_000 + i, Kind::AgentMessage, "crew:scout").text("busy")).unwrap(); }
        for i in 0..20 { m.append(Record::at(format!("hd:n{i}"), 3_000 + i, Kind::Notice, "heimdall").text("context").data(json!({"context": true}))).unwrap(); }
        let texts: Vec<String> = recent(1).iter().map(|e| e["message"]["content"][0]["text"].as_str().unwrap().to_owned()).collect();
        assert_eq!(texts, vec!["[Heimdall typed message]\nbook it".to_string()]);
    }

    #[test]
    fn the_readers_and_the_capture_share_one_writer() {
        // Integration 20 Nov: the record and the capture each opened a writer; the second was refused the lock.
        let t = tempfile::tempdir().unwrap();
        let first = writer(t.path()).unwrap();
        assert!(Arc::ptr_eq(&first, &writer(t.path()).unwrap()), "the same writer for the same folder");
        assert!(heimdall_journal::JournalWriter::open(t.path(), heimdall_journal::SyncPolicy::default()).is_err(),
            "a second writer in the process is refused, so sharing is the only way both work");
    }

    #[test]
    fn without_a_journal_every_read_is_empty() {
        assert!(Empty.query(&Query::default()).unwrap().is_empty());
        assert!(!Empty.append(Record::now(Kind::Notice, "heimdall", "x")).unwrap());
    }

    #[test]
    fn the_readers_see_the_journal_as_a_conversation_after_their_cursor() {
        let m = memory();
        m.append(Record::at("hd:1", 1_000, Kind::Heard, "owner").text("book the train").data(json!({"speaker": "User"}))).unwrap();
        m.append(Record::at("hd:2", 2_000, Kind::ToolCall, "agent").text("look")).unwrap();
        m.append(Record::at("hd:3", 3_000, Kind::AgentMessage, "agent").text("Booked for Friday.")).unwrap();
        let (entries, cursor) = read("test", 0);
        assert_eq!(cursor, 3_000);
        assert_eq!(entries.len(), 2, "tool calls are not conversation lines");
        assert_eq!(entries[0]["message"]["content"][0]["text"], "User: book the train");
        assert_eq!((entries[1]["message"]["role"].as_str(), entries[1]["parentId"].as_str()), (Some("assistant"), Some("hd:1")));
        assert_eq!(read("test", cursor), (Vec::new(), 3_000), "nothing new after the cursor");
        // Review 20 Nov: a record landing behind the cursor (T3's own time) is still taken, once.
        m.append(Record::at("t3:th:late", 2_500, Kind::AgentMessage, "agent").text("Late but here.")).unwrap();
        let (late, cursor) = read("test", cursor);
        assert_eq!((late.len(), cursor), (1, 3_000));
        assert_eq!(read("test", cursor).0.len(), 0, "and not twice");
        assert_eq!(read("other", 0).0.len(), 3, "each reader keeps its own place");
        // Heimdall's own context lines are context, never anyone's words.
        append("relayed: what's next?").unwrap();
        let (fresh, _) = read("test", cursor);
        assert!(fresh.is_empty(), "{fresh:?}");
        assert!(generation() > 0, "the change token moved with the appends");
        let t = tail(10_000);
        assert!(t.contains("To Heimdall: User: book the train") && t.contains("Heimdall: Booked for Friday."), "{t}");
        assert!(t.contains("relayed: what's next?"), "a takeover's context keeps the context lines");
        assert!(tail(40).lines().count() <= 1, "the budget keeps the newest lines");
    }
}
