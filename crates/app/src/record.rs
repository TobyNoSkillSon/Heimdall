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
/// Whether the readers can take `r`: conversational and not a context line (`entries_of` drops everything else, so
/// context lines, relay-authored `UserMessage`s, held typed duplicates and empty records never wake readers or force
/// a journal query).
fn readable(r: &Record) -> bool {
    r.data["context"] != Value::Bool(true) && conversational(r).is_some()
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

/// The kinds that make the conversation as the readers see it: Toby's side, then Heimdall's and its agent's.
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
        // Review 20 Nov, F05: Toby's typed message reads as Pi's session marked it, so the chat history shows it as his.
        // Bug notes 2026-11-22T17-43-19 and 17-43-42: the typed hook keeps the words as the agent got them, marker
        // included, and the marker was put on twice; the chat stripped one and showed "[Heimdall typed message]".
        (Kind::UserMessage, _) => format!("{TYPED}{}", r.text.strip_prefix(TYPED).unwrap_or(&r.text)),
        _ => r.text.clone(),
    }
}
/// The line a typed message of Toby's starts with in the agent's input (Pi's session marked it so).
const TYPED: &str = "[Heimdall typed message]\n";
fn conversational(r: &Record) -> Option<&'static str> {
    if r.text.trim().is_empty() { return None; }
    // Review 20 Nov, F07: a crewmate's thread (actor `crew:<name>`) is its own conversation, never Heimdall's.
    if r.actor.starts_with("crew:") { return None; }
    // Integration review 21 Nov (F18): a message in the relay's thread that Heimdall or another thread wrote (the relay
    // brief, relayed input, a harness resume) is already in the conversation as Heimdall's own record (heard, wake,
    // sent, notice); only Toby's own typing in T3 is his typed message.
    if r.kind == Kind::UserMessage && r.actor != "toby" { return None; }
    // Bug notes 2026-11-22T17-43-19 and 17-43-42: a typed message is Toby's `user_message` record (the typed hook); the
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
    // ---- chat1214 ---- the chat's whole read only: no extra work on its ordinary polls.
    let entries = if reader == "chat" && cursor == 0 {
        chat_entries(&records, &*store)
    } else {
        entries_of(&records, reader == "chat", &Projection::default())
    };
    (entries, next)
}

/// ---- sync1214 ---- The entries the chat's whole read (`read("chat", 0)`) makes of `records` (oldest first): the
/// legacy working mirrors proved and left out (`legacy_working_mirrors`, which may query `store` for the relay's items
/// behind them), then each conversational record as its entry. History v1's day reader (`chat_sync/source.rs`) uses it
/// on one day's records.
#[cfg_attr(not(feature = "t3native"), allow(dead_code))]
pub(crate) fn chat_entries(records: &[Record], store: &dyn Store) -> Vec<Value> {
    entries_of(records, true, &legacy_working_mirrors(records, store))
}

/// `read`'s entries of `records`, `working`'s mirrors left out; `chat` for the chat's reader (task results as events).
fn entries_of(records: &[Record], chat: bool, working: &Projection) -> Vec<Value> {
    let mut parent: Option<String> = None;
    records.iter().filter(|r| r.data["context"] != Value::Bool(true) && !working.left_out.contains(&r.key)).filter_map(|r| {
        let role = conversational(r)?;
        // ---- leak1742 ---- a task's result (`hd:notice:terminal:…`) reaches the chat as the task event alone: its
        // worker, how it ended and a stable row id (`chat_history::task_event`), never the notice's text (the worker's
        // reply, the envelope, instructions). Unparsed results show nothing. Other readers (goals) keep the text.
        if chat && r.kind == Kind::TaskResult {
            let id = r.data["id"].as_str().map(str::to_owned).unwrap_or_else(|| r.key.strip_prefix("hd:notice:").unwrap_or("").to_owned());
            // ---- own1810 ---- the worker's thread from the record's structured metadata too, when it has any: it must
            // agree with the notice id's (`TaskEvent::with_thread`).
            let structured = r.data["thread"].as_str().or(r.thread.as_deref());
            let event = crate::chat_history::task_event(&id, &r.text)?.with_thread(structured);
            let entry = json!({"type": "message", "id": r.key, "parentId": parent, "timestamp": iso(r.t),
                "message": {"role": role, "content": [{"type": "text", "text": event.summary()}]}, "task": event.json()});
            parent = Some(r.key.clone());
            return Some(entry);
        }
        // ---- final1214 ---- a proved legacy auto-bundle whose final had no mirror shows that final alone (the record keeps
        // the line as it was spoken).
        let text = working.final_of.get(&r.key).cloned().unwrap_or_else(|| words(r));
        let mut entry = json!({"type": "message", "id": r.key, "parentId": parent, "timestamp": iso(r.t),
            "message": {"role": role, "content": [{"type": "text", "text": text}]}});
        // ---- dup1214 ---- a spoken copy names the message it voices (`hook::with_spoken_origin`): the chat keeps one row.
        if r.kind == Kind::Spoken && r.data["origin"].is_array() { entry["origin"] = r.data["origin"].clone(); }
        // ---- dup1214 ---- an explicit `speak` call's line names its call (`hook::with_spoken_call`): one row per call.
        if r.kind == Kind::Spoken && r.data["call"].is_string() { entry["call"] = r.data["call"].clone(); }
        parent = Some(r.key.clone());
        Some(entry)
    }).collect()
}

// ---- chat1214 ---- Legacy mirrors of working text. Builds before chat1214 mirrored every relay message into the
// record as `[Relay agent] …` (`hd:notice:emergency-cover:mirror:<safe thread>:<position>:<part>`), working notes
// before tool calls included; the chat now reads those notices as the relay's replies, so a reload brought back
// commentary Toby never asked for (bug notes 14 Dec 17:15 and 17:44). The relay's own items are in the journal as T3
// captured them (`t3:` records with thread, run and timeline position), and they prove which message was working text
// by the rule a settled mirror pass reads (`emergency::said_of`): a message a tool call of its run follows before the
// run's next input is working text, in a run of one input or several (17:44: input 2124, commentary 2125, tools 2126-30,
// inputs 2131 and 2132, commentary 2133, tools 2134-37, input 2138, tools 2139-41, final 2142, one run). A mirror is
// left out only when proved:
// - the mirrored position is an agent message of a thread whose safe id the mirror names, with a run;
// - its run's records cover every timeline position from its first input to its last message, each of that run
//   (nothing uncaptured or another run's between), and the message comes after that input;
// - of the run's inputs and tool calls, the first after the message is a tool call, and an agent message ends the run
//   after its last tool call (the run's end was captured);
// - every line Heimdall spoke from the message until the run's end (`PASSED_ON_MS` after it, or the thread's next run
//   if sooner) carries its provenance and none passes the message on: a spoken copy names its origins
//   (`emergency::reply_origin`, dup1214) and none is this message's, or a `speak` line names its call; a line with
//   neither (a build before dup1214) is the run's legacy auto-bundle (`LegacyBundle`) holding the message, or it is
//   evidence nothing can read, and the mirror stays.
// ---- final1214 ---- A build could mirror a run's working notes and not its final (installed journal, 17:44: mirrors of
// 2125 and 2133, none of 2142, and the auto-bundle of all three 1.433 s after 2142). The bundle was then the final's only
// row, and the reload showed the notes inside it. When everything below holds, the notes' mirrors are left out and the
// chat shows the bundle's line as the final's own words (`agent::reply::answer` of the raw message), its record intact:
// - the run is proved whole, and every message the bundle holds but the final is a proved working note left out;
// - the bundle is rebuilt exactly and uniquely from the run's messages, with no mirror of the final among the records;
// - each earlier message's mirror is one part that says `[Relay agent] ` and that message's answer, whitespace folded;
// - no other line was spoken from the run's first input until the bundle (an explicit `speak` included).
// Anything else (a note's mirror missing or saying other words, a second line, speech inside the run) keeps every row.
// Words never decide: no row is kept or left out because its text resembles another's (17:44: 1.433 s after 2142 a
// spoken line with no origin said 2125, 2133 and 2142 joined, which the old half-words test read as 2125 passed on).
const MIRROR_KEY: &str = "hd:notice:emergency-cover:mirror:";
/// How far before the oldest record a whole read holds the relay's own items of a mirror in it are looked for, once.
const MIRROR_LOOKBACK_MS: u64 = 24 * 3_600_000;
/// How long after a run's last message a line passing on one of its messages is looked for (the follower's retry
/// of an unreadable turn, `emergency::TURN_RETRY_MS`).
const PASSED_ON_MS: u64 = 120_000;
/// `emergency::safe`: a thread id as a mirror's notice id holds it.
fn safe_thread(id: &str) -> String { id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).take(80).collect() }
/// The safe thread and timeline position a mirror notice's key names (`None`: no mirror of one item).
fn mirror_of(key: &str) -> Option<(&str, u64)> {
    let mut it = key.strip_prefix(MIRROR_KEY)?.rsplitn(3, ':');
    let (_part, pos, thread) = (it.next()?.parse::<u64>().ok()?, it.next()?.parse::<u64>().ok()?, it.next()?);
    Some((thread, pos))
}
/// T3 item types the follower counts as tool calls (`emergency::is_tool`), as the capture records them.
fn tool_record(r: &Record) -> bool {
    match &r.kind {
        Kind::ToolCall | Kind::ToolResult => true,
        Kind::Other(k) => matches!(k.as_str(), "approval_request" | "user_input_request" | "secret_request" | "link_request"),
        _ => false,
    }
}
/// A spoken line with no provenance: neither the origins it passes on (dup1214) nor the `speak` call it is.
fn unnamed_line(s: &Record) -> bool { !s.data["origin"].is_array() && !s.data["call"].is_string() }
/// Whitespace folded, as a spoken line keeps what it said.
fn folded(text: &str) -> String { text.split_whitespace().collect::<Vec<_>>().join(" ") }

/// A relay run proved whole by `raw` (its thread's captured records): the run's records from its first input to its
/// last agent message in timeline order, every position between captured and each the run's (T3's harness rows
/// aside), with a tool call before that last message. `None` when anything is missing.
fn whole_run<'a>(raw: &[&'a Record], run: &str) -> Option<Vec<&'a Record>> {
    let mut mine: Vec<&'a Record> = raw.iter().copied().filter(|r| r.run.as_deref() == Some(run) && r.pos.is_some()).collect();
    mine.sort_by_key(|r| r.pos);
    let input = mine.iter().filter(|r| r.kind == Kind::UserMessage).filter_map(|r| r.pos).min()?;
    let last_tool = mine.iter().filter(|r| tool_record(r)).filter_map(|r| r.pos).max()?;
    let last = mine.iter().filter(|r| r.kind == Kind::AgentMessage).filter_map(|r| r.pos).max()?;
    if !(input < last_tool && last_tool < last) { return None; }
    let mut covered = std::collections::HashSet::new();
    for r in raw.iter().filter(|r| r.pos.is_some_and(|p| (input..=last).contains(&p))) {
        if r.kind == Kind::Harness { continue; }
        if r.run.as_deref() != Some(run) { return None; }
        covered.insert(r.pos.unwrap_or(0));
    }
    if !(input..=last).all(|p| covered.contains(&p)) { return None; }
    Some(mine.into_iter().filter(|r| r.pos.is_some_and(|p| (input..=last).contains(&p))).collect())
}
/// The run's last agent message (`whole_run` proved it is there).
fn run_end<'a>(run: &[&'a Record]) -> Option<&'a Record> { run.iter().copied().filter(|r| r.kind == Kind::AgentMessage).max_by_key(|r| r.pos) }
/// Whether the agent message at `pos` of a whole run is a working note: after the run's first input, not silent, and
/// the first of the run's inputs and tool calls after it is a tool call.
fn working_note(run: &[&Record], pos: u64) -> bool {
    let Some(msg) = run.iter().find(|r| r.pos == Some(pos) && r.kind == Kind::AgentMessage) else { return false };
    if agent::reply::is_silent(&msg.text) { return false; }
    if !run.iter().any(|r| r.kind == Kind::UserMessage && r.pos < Some(pos)) { return false; }
    run.iter().find(|r| r.pos > Some(pos) && (r.kind == Kind::UserMessage || tool_record(r))).is_some_and(|r| tool_record(r))
}
/// The line a build before dup1214 spoke as a whole run settled (`emergency::turn_in` and the follower's settle): the
/// run's messages, oldest first, each as `agent::reply::answer` reads it, silent and empty ones left out, joined and
/// spoken with no origin, `PASSED_ON_MS` at most after the run's last message. It is recognized only by rebuilding it
/// exactly: one unnamed line in that window says those messages and nothing else, whitespace folded; there are two
/// messages at least; each of them has its mirror among the records read. A turn whose line a sentence check or an
/// early pass changed is never rebuilt, and its lines stay evidence nothing can read.
/// final1214: when every message but the final is mirrored, each mirror saying its message exactly (`matches`), and
/// the final has no mirror, the bundle carries the final's position and words (`final_only`) and its time.
struct LegacyBundle { key: String, parts: Vec<u64>, t: u64, final_only: Option<(u64, String)> }
fn legacy_bundle(run: &[&Record], spoken: &[&Record], mirrored: impl Fn(u64) -> bool, matches: impl Fn(u64, &str) -> bool) -> Option<LegacyBundle> {
    let end = run_end(run)?;
    let parts: Vec<(u64, &str)> = run.iter().filter(|r| r.kind == Kind::AgentMessage)
        .filter_map(|r| Some((r.pos?, agent::reply::answer(&r.text))))
        .filter(|(_, x)| !x.is_empty() && !agent::reply::is_silent(x)).collect();
    if parts.len() < 2 { return None; }
    let final_only = if parts.iter().all(|(p, _)| mirrored(*p)) { None } else {
        let (&(last, words), earlier) = parts.split_last()?;
        if Some(last) != end.pos || mirrored(last) { return None; }
        if !earlier.iter().all(|(p, x)| mirrored(*p) && matches(*p, *x)) { return None; }
        Some((last, words.to_owned()))
    };
    let said = folded(&parts.iter().map(|(_, x)| *x).collect::<Vec<_>>().join("\n\n"));
    let window = end.t.saturating_add(1)..=end.t.saturating_add(PASSED_ON_MS);
    let mut lines = spoken.iter().filter(|s| window.contains(&s.t) && unnamed_line(s) && folded(&s.text) == said);
    let line = lines.next()?;
    if lines.next().is_some() { return None; }
    Some(LegacyBundle { key: line.key.clone(), parts: parts.iter().map(|(p, _)| *p).collect(), t: line.t, final_only })
}
/// What the chat's whole read leaves out, and the rows whose words it shows otherwise (final1214).
#[derive(Default)]
struct Projection { left_out: std::collections::HashSet<String>, final_of: std::collections::HashMap<String, String> }

/// The keys of the legacy mirrors of working text among `records` (a whole read), and of the legacy auto-bundles that
/// said them, proved from the journal's raw relay items and spoken lines: those in hand, and when the read was cut at
/// `WHOLE_READ` and a mirror's items are not in hand, one more query before the oldest record held. A bundle is left out
/// only with a working message of its own left out: every message it holds has its row (its mirror), the final once.
fn legacy_working_mirrors(records: &[Record], store: &dyn Store) -> Projection {
    let mirrors: Vec<(&Record, &str, u64)> = records.iter().filter(|r| r.kind == Kind::Notice)
        .filter_map(|r| mirror_of(&r.key).map(|(t, p)| (r, t, p))).collect();
    if mirrors.is_empty() { return Default::default(); }
    let held = |raw: &[Record], thread: &str, pos: u64| raw.iter().any(|r| r.pos == Some(pos) && r.kind == Kind::AgentMessage && r.thread.as_deref().is_some_and(|t| safe_thread(t) == thread));
    let mut extra: Vec<Record> = vec![];
    if records.len() >= WHOLE_READ {
        let oldest = records.iter().map(|r| r.t).min().unwrap_or(0);
        let missing = mirrors.iter().filter(|(_, t, p)| !held(records, t, *p)).map(|(r, _, _)| r.t).min();
        if let Some(t) = missing {
            match store.query(&Query { from: Some(t.min(oldest).saturating_sub(MIRROR_LOOKBACK_MS)), to: Some(oldest), ..Query::default() }) {
                Ok(found) => extra = found.into_iter().filter(|r| r.key.starts_with("t3:") || r.kind == Kind::Spoken).collect(),
                Err(e) => eprintln!("Journal: the relay's items behind its mirrors not read: {e:#}"),
            }
        }
    }
    // The relay's raw records per safe thread id, and Heimdall's spoken lines, in hand and looked up.
    let mut by_thread: std::collections::HashMap<String, Vec<&Record>> = Default::default();
    for r in records.iter().chain(&extra).filter(|r| r.key.starts_with("t3:")) {
        if let Some(t) = r.thread.as_deref() { by_thread.entry(safe_thread(t)).or_default().push(r); }
    }
    let spoken: Vec<&Record> = records.iter().chain(&extra).filter(|r| r.kind == Kind::Spoken).collect();
    let mirrored: std::collections::HashSet<(&str, u64)> = mirrors.iter().map(|(_, t, p)| (*t, *p)).collect();
    // final1214: a mirror says its message exactly when it is the one mirror of that position, its first part, and says
    // `[Relay agent] ` with the message's answer, whitespace folded.
    let says = |thread: &str, pos: u64, answer: &str| {
        let mut of = mirrors.iter().filter(|(_, t, p)| *t == thread && *p == pos);
        let (Some((r, _, _)), None) = (of.next(), of.next()) else { return false };
        r.key.ends_with(":0") && r.text.strip_prefix("[Relay agent] ").is_some_and(|x| folded(x) == folded(answer))
    };
    // Each run a mirror's message belongs to, proved whole, with its legacy bundle (one key per run).
    struct Proved<'a> { run: Vec<&'a Record>, bundle: Option<LegacyBundle>, until: u64 }
    let mut runs: std::collections::HashMap<(&str, &str), Option<Proved<'_>>> = Default::default();
    for (_, thread, pos) in &mirrors {
        let Some(raw) = by_thread.get(*thread) else { continue };
        let Some(id) = raw.iter().find(|r| r.pos == Some(*pos) && r.kind == Kind::AgentMessage).and_then(|r| r.run.as_deref()).filter(|r| !r.is_empty()) else { continue };
        runs.entry((*thread, id)).or_insert_with(|| {
            let run = whole_run(raw, id)?;
            let end = run_end(&run)?;
            let last = end.pos?;
            // Its lines are looked for until the thread's next run begins, or `PASSED_ON_MS` after its end.
            let next = raw.iter().filter(|r| r.pos.is_some_and(|p| p > last) && r.run.as_deref() != Some(id) && r.kind != Kind::Harness).map(|r| r.t).min();
            let until = end.t.saturating_add(PASSED_ON_MS).min(next.unwrap_or(u64::MAX));
            let bundle = legacy_bundle(&run, &spoken, |p| mirrored.contains(&(*thread, p)), |p, x| says(*thread, p, x));
            Some(Proved { run, bundle, until })
        });
    }
    // A bundle two runs rebuild is no one run's: neither counts.
    let mut claims: std::collections::HashMap<&str, usize> = Default::default();
    for b in runs.values().flatten().filter_map(|p| p.bundle.as_ref()) { *claims.entry(b.key.as_str()).or_default() += 1; }
    let mut left_out: std::collections::HashSet<String> = Default::default();
    let mut proved: std::collections::HashMap<(&str, u64), bool> = Default::default();
    for (mirror, thread, pos) in &mirrors {
        let working = *proved.entry((*thread, *pos)).or_insert_with(|| {
            let Some(raw) = by_thread.get(*thread) else { return false };
            let Some(msg) = raw.iter().find(|r| r.pos == Some(*pos) && r.kind == Kind::AgentMessage) else { return false };
            let Some(Some(p)) = msg.run.as_deref().and_then(|id| runs.get(&(*thread, id))) else { return false };
            if !working_note(&p.run, *pos) { return false; }
            let bundle = p.bundle.as_ref().filter(|b| claims.get(b.key.as_str()) == Some(&1) && b.parts.contains(pos));
            let origin = format!("emergency-cover:mirror:{thread}:{pos}");
            // A bundle another run rebuilds too is evidence nothing can read.
            if p.bundle.as_ref().is_some_and(|b| claims.get(b.key.as_str()).is_some_and(|n| *n > 1)) { return false; }
            // ---- own1810 ---- an ordinary run's genuine final, said by a build before dup1214 (no origin, no call):
            // spoken at or after the run's last message (so after its last tool call) and exactly that message's answer,
            // whitespace folded. It passes on the final, not this note, so it keeps the note's proof. The note's own
            // answer the same words as the final's: the line could be either, and the note stays.
            let end = run_end(&p.run).filter(|e| e.pos != Some(*pos));
            let final_said = end.map(|e| folded(agent::reply::answer(&e.text)))
                .filter(|f| !f.is_empty() && !agent::reply::is_silent(f) && *f != folded(agent::reply::answer(&msg.text)));
            let genuine_final = |s: &Record| end.is_some_and(|e| s.t >= e.t) && final_said.as_deref().is_some_and(|f| folded(&s.text) == f);
            let quiet = spoken.iter().filter(|s| (msg.t..=p.until).contains(&s.t)).all(|s| match s.data["origin"].as_array() {
                Some(o) => !o.iter().any(|x| x.as_str() == Some(origin.as_str())),
                None => s.data["call"].is_string() || bundle.is_some_and(|b| b.key == s.key) || genuine_final(*s),
            });
            // The bundle may land after the next run began (a follower's late settle): it is the bundle wherever it lands.
            // A bundle standing in for an unmirrored final is decided below, for the whole run.
            if quiet { if let Some(b) = bundle.filter(|b| b.final_only.is_none()) { left_out.insert(b.key.clone()); } }
            quiet
        });
        if working { left_out.insert(mirror.key.clone()); }
    }
    // final1214: a run whose final has no mirror. Every earlier message of the bundle proved a working note and nothing
    // else spoken from the run's first input to the bundle: the bundle's row is the final alone. Otherwise the run's
    // mirrors all stay and the bundle keeps its words.
    let mut final_of: std::collections::HashMap<String, String> = Default::default();
    for ((thread, _), p) in runs.iter().filter_map(|(k, p)| Some((k, p.as_ref()?))) {
        let Some(b) = p.bundle.as_ref().filter(|b| b.final_only.is_some() && claims.get(b.key.as_str()) == Some(&1)) else { continue };
        let Some((last, words)) = b.final_only.as_ref() else { continue };
        let earlier: Vec<u64> = b.parts.iter().copied().filter(|x| x != last).collect();
        let start = p.run.first().map_or(0, |r| r.t);
        let alone = spoken.iter().all(|s| s.key == b.key || !(start..=b.t).contains(&s.t));
        if alone && earlier.iter().all(|x| proved.get(&(*thread, *x)) == Some(&true)) {
            final_of.insert(b.key.clone(), words.clone());
        } else {
            for (mirror, t, x) in &mirrors {
                if t == thread && earlier.contains(x) { left_out.remove(&mirror.key); }
            }
        }
    }
    Projection { left_out, final_of }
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
        current().append(Record::at("hd:a", 5_000, Kind::Heard, "toby").text("first")).unwrap();
        let first = read_changed("t-f04", true);
        assert_eq!(first.len(), 1);
        let g = generation();
        current().append(Record::at("hd:b", 5_000, Kind::Heard, "toby").text("same millisecond")).unwrap();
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
        current().append(Record::at("hd:now", 10 * hour, Kind::Heard, "toby").text("now")).unwrap();
        assert_eq!(read_changed("t-f32", true).len(), 1);
        sink().append(Record::at("t3:relay:old", 7 * hour, Kind::AgentMessage, "agent").text("three hours late")).unwrap();
        current().append(Record::at("hd:next", 10 * hour + 1, Kind::Heard, "toby").text("next")).unwrap();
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
        m.append(Record::at("hd:before", 20 * hour, Kind::Heard, "toby").text("landed just before the restart")).unwrap();
        m.append(Record::at("hd:older", 19 * hour, Kind::Heard, "toby").text("long read")).unwrap();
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
        current().append(Record::at("hd:now-flaky", 10 * hour, Kind::Heard, "toby").text("now")).unwrap();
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
                    0 => Record::at(key, t, Kind::Heard, "toby").text("words").data(json!({"speaker": "Toby"})),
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
                sink().append(Record::at(format!("race-{w}-{i}"), t, Kind::Heard, "toby").text(format!("{w}-{i}"))).unwrap();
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
        sink().append(Record::at("hd:heard-wake", 1_001, Kind::Heard, "toby").text("hi")).unwrap();
        assert_eq!(WOKEN.load(Ordering::Acquire), 1, "once, however often registered");
    }

    /// Counted offline regression: context lines (`record::append`), non-Toby `UserMessage`s (relay briefs/relayed
    /// inputs), held typed `Sent` duplicates, empty messages, tool calls and crewmate lines never wake `on_readable`
    /// and never force a journal `query` when readers poll (`nothing_new` answers with 0 queries and the exact cursor).
    #[test]
    fn non_conversational_and_context_appends_do_not_wake_or_query_the_journal() {
        struct QueryCount(Arc<MemJournal>, AtomicU64);
        impl JournalRead for QueryCount {
            fn query(&self, q: &Query) -> anyhow::Result<Vec<Record>> {
                self.1.fetch_add(1, Ordering::AcqRel);
                self.0.query(q)
            }
            fn changes(&self) -> Option<u64> { self.0.changes() }
        }
        impl JournalWrite for QueryCount {
            fn append(&self, r: Record) -> anyhow::Result<bool> { self.0.append(r) }
        }
        static WOKEN: AtomicU64 = AtomicU64::new(0);
        fn woke() { WOKEN.fetch_add(1, Ordering::AcqRel); }

        let counted = Arc::new(QueryCount(Arc::new(MemJournal::default()), AtomicU64::new(0)));
        install(counted.clone());
        on_readable(woke);
        sink().append(Record::at("hd:init", 10_000, Kind::Heard, "toby").text("hello")).unwrap();
        let (first, cursor) = read("chat-qcount", 0);
        assert_eq!(first.len(), 1);
        assert_eq!(counted.1.swap(0, Ordering::AcqRel), 1, "initial whole read runs one query");
        let (_, whole_cursor) = read("whole:chat-qcount", 0);
        assert_eq!(cursor, whole_cursor);
        counted.1.store(0, Ordering::Release);
        WOKEN.store(0, Ordering::Release);

        // Twenty records that no reader takes: context notices, relay UserMessages, held typed Sent, tools, crew, empty.
        for i in 0..5u64 {
            let t = 11_000 + i * 100;
            sink().append(Record::at(format!("hd:ctx-{i}"), t, Kind::Notice, "heimdall").text("relayed context").data(json!({"context": true}))).unwrap();
            sink().append(Record::at(format!("t3:relay:u-{i}"), t + 10, Kind::UserMessage, "heimdall").text("relay brief")).unwrap();
            sink().append(Record::at(format!("hd:sent:t-{i}"), t + 20, Kind::Sent, "heimdall").text("[Heimdall typed message]\nhi").data(json!({"held": "typed"}))).unwrap();
            sink().append(Record::at(format!("hd:tool-{i}"), t + 30, Kind::ToolResult, "tool").text("ok")).unwrap();
        }
        sink().append(Record::at("t3:crew:1", 12_000, Kind::AgentMessage, "crew:scout").text("crew note")).unwrap();
        sink().append(Record::at("hd:empty", 12_100, Kind::AgentMessage, "agent").text("   ")).unwrap();

        assert_eq!(WOKEN.load(Ordering::Acquire), 0, "none of these non-readable records wake readers");
        let (skipped_entries, next) = read("chat-qcount", cursor);
        assert!(skipped_entries.is_empty());
        assert_eq!(counted.1.load(Ordering::Acquire), 0, "nothing_new skips the journal query completely");
        let (whole_entries, whole_next) = read("whole:chat-qcount", whole_cursor);
        assert!(whole_entries.is_empty());
        assert_eq!(next, whole_next, "skipped cursor matches full read");

        // A real conversation line still wakes once and runs one query.
        counted.1.store(0, Ordering::Release);
        sink().append(Record::at("hd:spoken:real", 13_000, Kind::Spoken, "heimdall").text("Done.")).unwrap();
        assert_eq!(WOKEN.load(Ordering::Acquire), 1);
        let (real, _) = read("chat-qcount", next);
        assert_eq!(real.len(), 1);
        assert_eq!(counted.1.load(Ordering::Acquire), 1);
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
        heimdall_journal::hook::heard("u1", 0, "mic", "Toby", "what's on today?", true);
        heimdall_journal::hook::typed("t1", "and book the train");
        heimdall_journal::hook::spoken("s1", "Two meetings, and the train is booked.", "en", "mac");
        assert!(heimdall_journal::hook::flush(std::time::Duration::from_secs(5)));
        assert!(generation() >= g + 3, "each landed record moves the token");
        let texts: Vec<String> = read_changed("t-f03", true).iter().map(|e| format!("{}: {}", e["message"]["role"].as_str().unwrap(), e["message"]["content"][0]["text"].as_str().unwrap())).collect();
        assert_eq!(texts, vec!["user: Toby: what's on today?".to_string(), "user: [Heimdall typed message]\nand book the train".to_string(), "assistant: Two meetings, and the train is booked.".to_string()]);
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

    /// ---- dup1214 ---- bug note 2026-12-14T17-34-11, end to end through the hooks: the relay's answer reached the
    /// chat as its spoken copy (17:32:28.357, plain text) and as its mirror (.420, Markdown), two upserts and two rows.
    /// The copy names the message it voices; the chat keeps one row under the message's own id, on every read. A line
    /// said on its own (no origin) is still its own row, and two typed sends with the same words keep their own ids.
    #[test]
    fn a_spoken_copy_names_its_message_and_the_chat_shows_it_once() {
        let _m = memory();
        let dir = tempfile::tempdir().unwrap();
        heimdall_journal::hook::install(sink(), Arc::new(heimdall_journal::images::DirImages(dir.path().to_path_buf())));
        let origin = crate::emergency::reply_origin("mcp:74ac1fc6-2aa6-4885-a225-b133717c631c", 2107);
        heimdall_journal::hook::typed("turn-a", "[Heimdall typed message]\nsame words");
        heimdall_journal::hook::typed("turn-b", "[Heimdall typed message]\nsame words");
        heimdall_journal::hook::with_spoken_origin(std::slice::from_ref(&origin), || {
            heimdall_journal::hook::spoken("dup-1", "Both crews have the update. Scheduled will replace Done Today.", "en", "mac");
        });
        heimdall_journal::hook::notice(&format!("{origin}:0"), "outbox", "[Relay agent] Both crews have the update.\n\n**Scheduled** will replace Done Today.");
        heimdall_journal::hook::spoken("own-line", "Both crews have the update. Scheduled will replace Done Today.", "en", "mac");
        assert!(heimdall_journal::hook::flush(std::time::Duration::from_secs(5)));
        let entries = read_changed("t-dup1214", true);
        let copy = entries.iter().find(|e| e["id"] == "hd:spoken:dup-1").unwrap();
        assert_eq!(copy["origin"], json!([origin]));
        assert!(entries.iter().find(|e| e["id"] == "hd:spoken:own-line").unwrap().get("origin").is_none(), "a line of its own names nothing");
        let read = || {
            let mut h = crate::chat_history::History::default();
            for e in &entries { h.entry(e, 0); }
            h.rows_with_ids(0).0
        };
        let rows = read();
        let mine: Vec<(String, String)> = rows.iter().map(|r| (r.id.clone(), match &r.entry.kind { ui::chat::ChatKind::User(t) | ui::chat::ChatKind::Heimdall { text: t, .. } => t.clone(), k => format!("{k:?}") })).collect();
        assert_eq!(mine[..2].to_vec(), vec![("tturn-a".to_string(), "same words".to_string()), ("tturn-b".to_string(), "same words".to_string())], "{mine:?}");
        assert_eq!(mine[2].0, "rmirror:mcp_74ac1fc6-2aa6-4885-a225-b133717c631c:2107", "{mine:?}");
        assert!(mine[2].1.contains("**Scheduled**"), "the message's own words, as the mirror has them: {mine:?}");
        assert_eq!(rows.iter().filter(|r| r.id.starts_with('r')).count(), 1, "the answer once: {mine:?}");
        assert_eq!(read(), rows, "the same rows and ids when the day is read again");
    }

    #[test]
    fn typed_lines_carry_the_typed_marker_and_crew_threads_stay_out() {
        // Review 20 Nov, F05 and F07.
        let m = memory();
        m.append(Record::at("hd:t", 1_000, Kind::UserMessage, "toby").text("book it")).unwrap();
        m.append(Record::at("t3:crew:1", 2_000, Kind::AgentMessage, "crew:scout").text("crew reply")).unwrap();
        m.append(Record::at("t3:relay:1", 3_000, Kind::AgentMessage, "agent").text("Booked.")).unwrap();
        let texts: Vec<String> = recent(100).iter().map(|e| e["message"]["content"][0]["text"].as_str().unwrap().to_owned()).collect();
        assert_eq!(texts, vec!["[Heimdall typed message]\nbook it".to_string(), "Booked.".to_string()]);
    }

    #[test]
    fn heimdalls_own_messages_in_the_relay_thread_are_no_typed_lines_and_carry_no_binding_token() {
        // Integration review 21 Nov, F06 and F18: the relay brief and a harness resume message (with its token) were read
        // back as Toby's typed messages, and the token was kept whole.
        let m = memory();
        let token = "hb-0123456789abcdef0123456789abcdef0123456789abcdef";
        current().append(Record::at("t3:relay:0", 1_000, Kind::UserMessage, "heimdall").text("You are Heimdall's relay. The brief…")).unwrap();
        current().append(Record::at("t3:relay:1", 2_000, Kind::UserMessage, "heimdall").text(format!("Your run stopped. Call bind_session with token {token}."))).unwrap();
        current().append(Record::at("t3:relay:2", 3_000, Kind::UserMessage, "toby").text("typed in T3")).unwrap();
        let texts: Vec<String> = recent(100).iter().map(|e| e["message"]["content"][0]["text"].as_str().unwrap().to_owned()).collect();
        assert_eq!(texts, vec!["[Heimdall typed message]\ntyped in T3".to_string()]);
        let kept = serde_json::to_string(&m.query(&Query::default()).unwrap()).unwrap();
        assert!(!kept.contains("0123456789abcdef0123") && kept.contains("hb-[redacted]"), "{kept}");
    }

    #[test]
    fn busy_crewmates_never_push_the_conversation_out_of_the_recent_view() {
        // Integration review 21 Nov (F19).
        let m = memory();
        m.append(Record::at("hd:t", 1_000, Kind::UserMessage, "toby").text("book it")).unwrap();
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

    /// The relay thread's items as T3 capture keeps them (`heimdall_journal::capture`).
    fn raw(m: &MemJournal, thread: &str, run: &str, pos: u64, kind: Kind, actor: &str, text: &str) {
        let suffix = match kind { Kind::ToolCall => ":call", Kind::ToolResult => ":result", _ => "" };
        let r = Record { run: Some(run.into()), pos: Some(pos), ..Record::at(format!("t3:{thread}:i{pos}{suffix}"), 1_000_000 + pos * 100, kind, actor).thread(thread).text(text) };
        m.append(r).unwrap();
    }
    /// A pre-chat1214 mirror notice of the relay message at `pos` (`hook::notice`: `hd:notice:<id>`).
    fn old_mirror(m: &MemJournal, thread: &str, pos: u64, text: &str) {
        let id = format!("emergency-cover:mirror:{}:{pos}:0", safe_thread(thread));
        m.append(Record::at(format!("hd:notice:{id}"), 1_000_000 + pos * 100 + 5_000, Kind::Notice, "heimdall").text(text).data(json!({"id": id, "via": "outbox"}))).unwrap();
    }
    /// A line Heimdall spoke `after` ms past the relay item at `pos` (`hook::spoken_voiced`), naming `origin` when given.
    fn spoke(m: &MemJournal, id: &str, pos: u64, after: u64, text: &str, origin: Option<&str>) {
        let mut data = json!({"language": "en", "to": "mac"});
        if let Some(o) = origin { data["origin"] = json!([o]); }
        m.append(Record::at(format!("hd:spoken:{id}"), 1_000_000 + pos * 100 + after, Kind::Spoken, "heimdall").text(text).data(data)).unwrap();
    }
    /// A `speak` line of a build since dup1214, named by its call (`hook::with_spoken_call`).
    fn spoke_call(m: &MemJournal, id: &str, pos: u64, after: u64, text: &str) {
        let data = json!({"language": "en", "to": "mac", "call": format!("speak-call:{id}")});
        m.append(Record::at(format!("hd:spoken:{id}"), 1_000_000 + pos * 100 + after, Kind::Spoken, "heimdall").text(text).data(data)).unwrap();
    }
    /// The 17:44 run's final message.
    const FINAL: &str = "Found it: the capture forwarded raw assistant rows before the turn settled.";
    /// A pre-dup1214 settle's spoken line: the messages joined, as the spoken record keeps them (whitespace folded).
    fn bundle_of(parts: &[&str]) -> String { parts.join("\n\n").split_whitespace().collect::<Vec<_>>().join(" ") }
    /// The ids a whole chat read gives.
    fn chat_ids() -> Vec<String> { read_changed("chat", true).iter().filter_map(|e| e["id"].as_str().map(str::to_owned)).collect() }
    /// The Heimdall rows a whole chat read shows, through the chat's own history.
    fn chat_rows() -> Vec<String> {
        let entries = read_changed("chat", true);
        let mut h = crate::chat_history::History::default();
        for e in &entries { h.entry(e, 0); }
        h.rows(0).iter().filter_map(|e| match &e.kind { ui::chat::ChatKind::Heimdall { text, .. } => Some(text.clone()), _ => None }).collect()
    }

    #[test]
    fn a_reload_leaves_out_old_mirrors_of_working_text_the_raw_items_prove_and_keeps_replies() {
        // ---- chat1214 ---- The incident of 14 Dec: relay thread mcp:74ac…, input 2027, "commentary" 2028, tool calls
        // 2029-2035, NO_REPLY 2036, all one run; an older build mirrored 2028 as `[Relay agent] …`, and the chat read
        // it back as a reply on every reload.
        let m = memory();
        let th = "mcp:74ac1fc6-2aa6-4885-a225-b133717c631c";
        raw(&m, th, "run-a", 2027, Kind::UserMessage, "heimdall", "[Heimdall wake]\ncheck the jobs");
        raw(&m, th, "run-a", 2028, Kind::AgentMessage, "agent", "Let me look at the job islands first.");
        for p in 2029..=2035 { raw(&m, th, "run-a", p, if p % 2 == 1 { Kind::ToolCall } else { Kind::Reasoning }, "agent", "{}"); }
        raw(&m, th, "run-a", 2036, Kind::AgentMessage, "agent", "NO_REPLY");
        old_mirror(&m, th, 2028, "[Relay agent] Let me look at the job islands first.");
        // A steered run: Toby typed into it after the first message; the message after his words answers him.
        raw(&m, th, "run-b", 2040, Kind::UserMessage, "heimdall", "[Heimdall wake]\nbook it");
        raw(&m, th, "run-b", 2041, Kind::UserMessage, "toby", "and the hotel too");
        raw(&m, th, "run-b", 2042, Kind::AgentMessage, "agent", "Both booked, hotel too.");
        raw(&m, th, "run-b", 2043, Kind::ToolCall, "agent", "{}");
        raw(&m, th, "run-b", 2044, Kind::AgentMessage, "agent", "NO_REPLY");
        old_mirror(&m, th, 2042, "[Relay agent] Both booked, hotel too.");
        // ---- steer1214 ---- a tool call followed it, but the run's end passed it on (`turn_in`: a steered answer).
        // An unnamed line of a build before dup1214 in its settle slot, and no bundle of the run: evidence nothing can read.
        spoke(&m, "b-end", 2044, 400, "Both booked, hotel too.", None);
        // A run's final answer after its tools: a reply.
        raw(&m, th, "run-c", 2050, Kind::UserMessage, "heimdall", "[Heimdall wake]\nweather?");
        raw(&m, th, "run-c", 2051, Kind::ToolCall, "agent", "{}");
        raw(&m, th, "run-c", 2052, Kind::AgentMessage, "agent", "Sunny all day.");
        old_mirror(&m, th, 2052, "[Relay agent] Sunny all day.");
        // A run with an uncaptured position between its input and end (2061): nothing proved, the row stays.
        raw(&m, th, "run-d", 2060, Kind::UserMessage, "heimdall", "[Heimdall wake]\nstatus");
        raw(&m, th, "run-d", 2062, Kind::AgentMessage, "agent", "Checking the build now.");
        raw(&m, th, "run-d", 2063, Kind::ToolCall, "agent", "{}");
        raw(&m, th, "run-d", 2064, Kind::AgentMessage, "agent", "NO_REPLY");
        old_mirror(&m, th, 2062, "[Relay agent] Checking the build now.");
        let before = m.query(&Query::default()).unwrap();

        let entries = read_changed("chat", true);
        let mut h = crate::chat_history::History::default();
        for e in &entries { h.entry(e, 0); }
        let rows: Vec<String> = h.rows(0).iter().filter_map(|e| match &e.kind { ui::chat::ChatKind::Heimdall { text, .. } => Some(text.clone()), _ => None }).collect();
        assert!(!rows.iter().any(|r| r.contains("job islands")), "the proved working note is no row: {rows:?}");
        for kept in ["Both booked, hotel too.", "Sunny all day.", "Checking the build now."] {
            assert!(rows.iter().any(|r| r.contains(kept)), "{kept:?} stays a row: {rows:?}");
        }
        let ids = chat_ids();
        assert!(ids.contains(&mirror_id(th, 2042)) && ids.contains(&"hd:spoken:b-end".to_string()), "{ids:?}");
        assert!(!ids.contains(&mirror_id(th, 2028)), "{ids:?}");
        assert_eq!(m.query(&Query::default()).unwrap(), before, "the raw record is never changed");
        // Only the chat's whole read leaves it out; other readers read the record as it is.
        assert!(read("whole:goals", 0).0.iter().any(|e| e["id"].as_str().is_some_and(|k| k.ends_with(":2028:0"))));
    }

    /// ---- steer1214 ---- The counterexample of 14 Dec 17:44 (phone-five), one relay run on thread mcp:74ac…: input
    /// 2124, commentary 2125 (235 characters), tools 2126-2130, inputs 2131 and 2132, commentary 2133, tools 2134-2137,
    /// input 2138, tools 2139-2141, final 2142. An older build mirrored 2125, 2133 and 2142; the one-input proof could not
    /// match a run of four inputs, so a reload showed both notes. Each is followed by a tool call before the run's next
    /// input: no row. The final answer, a line Heimdall said on his own, an early answer that was passed on (by its words
    /// or by its origin) and a steered answer an input follows before any tool call stay rows.
    #[test]
    fn a_reload_leaves_out_working_notes_of_a_run_that_took_several_inputs() {
        let m = memory();
        let th = "mcp:74ac1fc6-2aa6-4885-a225-b133717c631c";
        let note = "Got it, I will check the bridge capture first and then the phone transport, because the assistant row reached \
            the phone before the mirror notice did, which means the raw capture path forwarded it without waiting for the turn to settle.";
        assert_eq!(note.chars().count(), 235, "the 17:41:19 commentary's length");
        let r = "run-1741";
        raw(&m, th, r, 2124, Kind::UserMessage, "heimdall", "[Heimdall typed message]\nwhy did that show up on the phone?");
        raw(&m, th, r, 2125, Kind::AgentMessage, "agent", note);
        for p in 2126..=2130 { raw(&m, th, r, p, if p % 2 == 0 { Kind::ToolCall } else { Kind::ToolResult }, "agent", "{}"); }
        raw(&m, th, r, 2131, Kind::UserMessage, "heimdall", "[Heimdall typed message]\nand the worker result too");
        raw(&m, th, r, 2132, Kind::UserMessage, "heimdall", "[Heimdall wake]\ntask result");
        raw(&m, th, r, 2133, Kind::AgentMessage, "agent", "Looking at the worker result path as well.");
        for p in 2134..=2137 { raw(&m, th, r, p, Kind::ToolCall, "agent", "{}"); }
        raw(&m, th, r, 2138, Kind::UserMessage, "heimdall", "[Heimdall typed message]\nkeep going");
        for p in 2139..=2141 { raw(&m, th, r, p, Kind::ToolCall, "agent", "{}"); }
        raw(&m, th, r, 2142, Kind::AgentMessage, "agent", FINAL);
        for p in [2125, 2133] { old_mirror(&m, th, p, &format!("[Relay agent] {}", if p == 2125 { note } else { "Looking at the worker result path as well." })); }
        old_mirror(&m, th, 2142, &format!("[Relay agent] {FINAL}"));
        // 17:42:26, in the run: Heimdall's own line about the incident (the relay's `speak`, named by its call).
        spoke_call(&m, "explicit", 2136, 50, "That commentary was never meant for you; I am tracing why the phone showed it.");
        // 1.433 s after 2142: the old settle said the run's three messages as one line, no origin, whitespace folded.
        spoke(&m, "bundle", 2142, 1_433, &bundle_of(&[note, "Looking at the worker result path as well.", FINAL]), None);

        // A steered run whose early answer was passed on before a later `speak`, by its words (a build before dup1214).
        let early = "The train leaves at nine from the central station, platform four, and the tickets are already in your mail.";
        raw(&m, th, "run-e", 2200, Kind::UserMessage, "heimdall", "[Heimdall wake]\ntrain?");
        raw(&m, th, "run-e", 2201, Kind::UserMessage, "heimdall", "[Heimdall typed message]\nand tickets");
        raw(&m, th, "run-e", 2202, Kind::AgentMessage, "agent", early);
        raw(&m, th, "run-e", 2203, Kind::ToolCall, "agent", "{}");
        raw(&m, th, "run-e", 2204, Kind::AgentMessage, "agent", "NO_REPLY");
        old_mirror(&m, th, 2202, &format!("[Relay agent] {early}"));
        spoke(&m, "e-early", 2203, 10, early, None);
        // The same, passed on under its origin: the spoken words differ (voiced), the identity proves it.
        raw(&m, th, "run-o", 2300, Kind::UserMessage, "heimdall", "[Heimdall wake]\nweather?");
        raw(&m, th, "run-o", 2301, Kind::UserMessage, "heimdall", "[Heimdall typed message]\nand tomorrow");
        raw(&m, th, "run-o", 2302, Kind::AgentMessage, "agent", "Rain until noon, then dry; tomorrow is sunny.");
        raw(&m, th, "run-o", 2303, Kind::ToolCall, "agent", "{}");
        raw(&m, th, "run-o", 2304, Kind::AgentMessage, "agent", "NO_REPLY");
        old_mirror(&m, th, 2302, "[Relay agent] Rain until noon, then dry; tomorrow is sunny.");
        let origin = format!("emergency-cover:mirror:{}:2302", safe_thread(th));
        spoke(&m, "o-early", 2303, 10, "Some rain this morning.", Some(origin.as_str()));
        // A steered answer an input follows before any tool call: a reply, never proved working.
        raw(&m, th, "run-s", 2400, Kind::UserMessage, "heimdall", "[Heimdall wake]\nlunch?");
        raw(&m, th, "run-s", 2401, Kind::UserMessage, "heimdall", "[Heimdall typed message]\nsomewhere near");
        raw(&m, th, "run-s", 2402, Kind::AgentMessage, "agent", "Bistro on the corner opens at noon.");
        raw(&m, th, "run-s", 2403, Kind::UserMessage, "heimdall", "[Heimdall typed message]\nbook it");
        raw(&m, th, "run-s", 2404, Kind::ToolCall, "agent", "{}");
        raw(&m, th, "run-s", 2405, Kind::AgentMessage, "agent", "NO_REPLY");
        old_mirror(&m, th, 2402, "[Relay agent] Bistro on the corner opens at noon.");
        let before = m.query(&Query::default()).unwrap();

        let rows = chat_rows();
        assert!(!rows.iter().any(|r| r.contains("bridge capture first")), "2125, a note before tools: no row: {rows:?}");
        assert!(!rows.iter().any(|r| r.contains("worker result path")), "2133, a note after the steers before tools: no row: {rows:?}");
        for kept in ["Found it: the capture forwarded", "That commentary was never meant for you", "The train leaves at nine",
            "Rain until noon", "Bistro on the corner"] {
            assert!(rows.iter().any(|r| r.contains(kept)), "{kept:?} stays a row: {rows:?}");
        }
        // dup1214: a spoken copy naming 2302 is that message's one row, which takes the mirror's words.
        assert_eq!(rows.iter().filter(|r| r.contains("Rain until noon")).count(), 1, "{rows:?}");
        assert!(!rows.iter().any(|r| r.contains("Some rain this morning.")), "the copy is the message's row: {rows:?}");
        // By the mirrors' own ids: the rows above could also be the spoken copies.
        let ids: Vec<String> = read_changed("chat", true).iter().filter_map(|e| e["id"].as_str().map(str::to_owned)).collect();
        let mirror = |p: u64| format!("hd:notice:emergency-cover:mirror:{}:{p}:0", safe_thread(th));
        for p in [2125, 2133] { assert!(!ids.contains(&mirror(p)), "{p} left out: {ids:?}"); }
        for p in [2142, 2202, 2302, 2402] { assert!(ids.contains(&mirror(p)), "{p} stays: {ids:?}"); }
        assert!(ids.contains(&"hd:spoken:explicit".to_string()), "his own line stays: {ids:?}");
        assert!(!ids.contains(&"hd:spoken:bundle".to_string()), "the auto-bundle holding the notes is no row: {ids:?}");
        assert_eq!(rows.iter().filter(|r| r.contains(FINAL)).count(), 1, "the final, whole and once: {rows:?}");
        assert_eq!(m.query(&Query::default()).unwrap(), before, "the raw record is never changed");
        assert_eq!(chat_rows(), rows, "the same rows on the next reload");
        // A gap in the run (2129 uncaptured) proves nothing: the note comes back.
        let m = memory();
        for p in [2124, 2131, 2132, 2138] { raw(&m, th, r, p, Kind::UserMessage, "heimdall", "[Heimdall typed message]\nx"); }
        raw(&m, th, r, 2125, Kind::AgentMessage, "agent", note);
        for p in (2126..=2141).filter(|p| ![2129, 2131, 2132, 2133, 2138].contains(p)) { raw(&m, th, r, p, Kind::ToolCall, "agent", "{}"); }
        raw(&m, th, r, 2133, Kind::AgentMessage, "agent", "Looking at the worker result path as well.");
        raw(&m, th, r, 2142, Kind::AgentMessage, "agent", "Done.");
        old_mirror(&m, th, 2125, &format!("[Relay agent] {note}"));
        old_mirror(&m, th, 2133, "[Relay agent] Looking at the worker result path as well.");
        let rows = chat_rows();
        assert!(rows.iter().any(|r| r.contains("bridge capture first")), "unproved: the row stays: {rows:?}");
        assert!(rows.iter().any(|r| r.contains("worker result path")), "unproved: the row stays: {rows:?}");
    }

    /// ---- steer1214 ---- The 17:44 run's items and its three legacy mirrors, in a fresh journal.
    fn run_1744() -> (Arc<MemJournal>, &'static str, String) {
        let m = memory();
        let th = "mcp:74ac1fc6-2aa6-4885-a225-b133717c631c";
        let note = "Got it, I will check the bridge capture first and then the phone transport.";
        let r = "run-1741";
        raw(&m, th, r, 2124, Kind::UserMessage, "heimdall", "[Heimdall typed message]\nwhy did that show up on the phone?");
        raw(&m, th, r, 2125, Kind::AgentMessage, "agent", note);
        for p in 2126..=2130 { raw(&m, th, r, p, Kind::ToolCall, "agent", "{}"); }
        raw(&m, th, r, 2131, Kind::UserMessage, "heimdall", "[Heimdall typed message]\nand the worker result too");
        raw(&m, th, r, 2132, Kind::UserMessage, "heimdall", "[Heimdall wake]\ntask result");
        raw(&m, th, r, 2133, Kind::AgentMessage, "agent", "Looking at the worker result path as well.");
        for p in 2134..=2137 { raw(&m, th, r, p, Kind::ToolCall, "agent", "{}"); }
        raw(&m, th, r, 2138, Kind::UserMessage, "heimdall", "[Heimdall typed message]\nkeep going");
        for p in 2139..=2141 { raw(&m, th, r, p, Kind::ToolCall, "agent", "{}"); }
        raw(&m, th, r, 2142, Kind::AgentMessage, "agent", FINAL);
        old_mirror(&m, th, 2125, &format!("[Relay agent] {note}"));
        old_mirror(&m, th, 2133, "[Relay agent] Looking at the worker result path as well.");
        old_mirror(&m, th, 2142, &format!("[Relay agent] {FINAL}"));
        let bundle = bundle_of(&[note, "Looking at the worker result path as well.", FINAL]);
        (m, th, bundle)
    }
    fn mirror_id(th: &str, p: u64) -> String { format!("hd:notice:emergency-cover:mirror:{}:{p}:0", safe_thread(th)) }
    /// The 17:44 run in a fresh journal without the mirrors of `missing`.
    fn run_1744_without(missing: &[u64]) -> (Arc<MemJournal>, &'static str, String) {
        let (old, th, bundle) = run_1744();
        let m = Arc::new(MemJournal::default());
        for r in old.query(&Query::default()).unwrap().into_iter().filter(|r| !missing.iter().any(|p| r.key == mirror_id(th, *p))) { m.append(r).unwrap(); }
        install(m.clone());
        (m, th, bundle)
    }

    /// ---- final1214 ---- The installed journal of 14 Dec 17:44: mirrors of 2125 and 2133 and none of the final 2142,
    /// and 1.433 s after 2142 the old settle's line of all three, no origin, whitespace folded. A reload showed both notes
    /// inside that line. Proved (whole run, the line rebuilt once, each earlier mirror saying its message, nothing else
    /// said in the run): the notes are no rows and the line's row is the final alone, once, the same on reload, the record
    /// untouched. A `speak` after the run stays its own row.
    #[test]
    fn a_run_whose_final_has_no_mirror_shows_the_final_once_from_its_bundle() {
        let (m, th, bundle) = run_1744_without(&[2142]);
        spoke(&m, "bundle", 2142, 1_433, &bundle, None);
        spoke_call(&m, "after", 2142, 4_000, "Anything else on the phone?");
        let before = m.query(&Query::default()).unwrap();
        let entries = read_changed("chat", true);
        let ids: Vec<String> = entries.iter().filter_map(|e| e["id"].as_str().map(str::to_owned)).collect();
        for p in [2125, 2133] { assert!(!ids.contains(&mirror_id(th, p)), "{p}: {ids:?}"); }
        assert!(ids.contains(&"hd:spoken:bundle".to_string()) && ids.contains(&"hd:spoken:after".to_string()), "{ids:?}");
        let line = entries.iter().find(|e| e["id"] == "hd:spoken:bundle").unwrap();
        assert_eq!(line["message"]["content"][0]["text"], FINAL, "the final's own words, nothing else: {line}");
        let rows = chat_rows();
        assert_eq!(rows.iter().filter(|r| r.contains(FINAL)).count(), 1, "{rows:?}");
        assert!(!rows.iter().any(|r| r.contains("bridge capture first") || r.contains("worker result path")), "{rows:?}");
        assert!(rows.iter().any(|r| r.contains("Anything else on the phone?")), "the explicit line stays: {rows:?}");
        assert_eq!(chat_rows(), rows, "the same on reload");
        assert_eq!(m.query(&Query::default()).unwrap(), before, "the raw record is never changed");
        assert_eq!(m.query(&Query::default()).unwrap().iter().find(|r| r.key == "hd:spoken:bundle").unwrap().text, bundle);
        // Other readers read the line as it was spoken.
        assert!(read("whole:goals", 0).0.iter().any(|e| e["id"] == "hd:spoken:bundle" && e["message"]["content"][0]["text"] == bundle.as_str()));
    }

    /// ---- final1214 ---- A working note's mirror missing as well: nothing ties the line to the run, and every row stays
    /// (the line whole, the other note's mirror), with the final's mirror or without it.
    #[test]
    fn a_missing_note_mirror_keeps_the_bundle_and_every_row() {
        for missing in [vec![2125, 2142], vec![2125], vec![2133, 2142]] {
            let (m, th, bundle) = run_1744_without(&missing);
            spoke(&m, "bundle", 2142, 1_433, &bundle, None);
            let entries = read_changed("chat", true);
            let ids: Vec<String> = entries.iter().filter_map(|e| e["id"].as_str().map(str::to_owned)).collect();
            for p in [2125, 2133, 2142].into_iter().filter(|p| !missing.contains(p)) { assert!(ids.contains(&mirror_id(th, p)), "{missing:?} {p}: {ids:?}"); }
            let line = entries.iter().find(|e| e["id"] == "hd:spoken:bundle").unwrap_or_else(|| panic!("{missing:?}: {ids:?}"));
            assert_eq!(line["message"]["content"][0]["text"], bundle.as_str(), "{missing:?}: the line as spoken");
        }
    }

    /// ---- final1214 ---- No final mirror, and anything ambiguous: an earlier mirror saying other words or in two parts,
    /// a line that is not the run's messages exactly, two lines that are, or anything else spoken inside the run (an
    /// explicit `speak` or a copy naming a note). Every row stays and the line keeps its words.
    #[test]
    fn without_a_final_mirror_ambiguous_evidence_keeps_every_row() {
        let unchanged = |m: &MemJournal, th: &str, bundle: &str, what: &str| {
            let entries = read_changed("chat", true);
            let ids: Vec<String> = entries.iter().filter_map(|e| e["id"].as_str().map(str::to_owned)).collect();
            assert!([2125, 2133].iter().all(|p| ids.contains(&mirror_id(th, *p))), "{what}: the notes' mirrors stay: {ids:?}");
            let lines: Vec<&Value> = entries.iter().filter(|e| e["id"].as_str().is_some_and(|k| k.starts_with("hd:spoken:bundle"))).collect();
            assert!(!lines.is_empty() && lines.iter().all(|e| e["message"]["content"][0]["text"] == bundle), "{what}: {lines:?}");
            assert!(m.query(&Query::default()).unwrap().iter().any(|r| r.key == "hd:spoken:bundle"), "{what}");
        };
        // An earlier mirror that says other words than its message.
        let (m, th, bundle) = run_1744_without(&[2142, 2133]);
        old_mirror(&m, th, 2133, "[Relay agent] Looking at the worker path.");
        spoke(&m, "bundle", 2142, 1_433, &bundle, None);
        unchanged(&m, th, &bundle, "mirror words differ");
        // An earlier mirror in two parts.
        let (m, th, bundle) = run_1744_without(&[2142]);
        let id = format!("emergency-cover:mirror:{}:2133:1", safe_thread(th));
        m.append(Record::at(format!("hd:notice:{id}"), 1_000_000 + 2133 * 100 + 5_001, Kind::Notice, "heimdall").text("more").data(json!({"id": id}))).unwrap();
        spoke(&m, "bundle", 2142, 1_433, &bundle, None);
        unchanged(&m, th, &bundle, "two parts");
        // Not exactly the run's messages.
        let (m, th, bundle) = run_1744_without(&[2142]);
        let more = format!("{bundle} Done.");
        spoke(&m, "bundle", 2142, 1_433, &more, None);
        unchanged(&m, th, &more, "one word more");
        // Two lines that both are.
        let (m, th, bundle) = run_1744_without(&[2142]);
        spoke(&m, "bundle", 2142, 1_433, &bundle, None);
        spoke(&m, "bundle-2", 2142, 3_000, &bundle, None);
        unchanged(&m, th, &bundle, "two lines");
        // An explicit `speak` inside the run: it stays its row, and so does everything else.
        let (m, th, bundle) = run_1744_without(&[2142]);
        spoke_call(&m, "explicit", 2136, 50, "That commentary was never meant for you.");
        spoke(&m, "bundle", 2142, 1_433, &bundle, None);
        unchanged(&m, th, &bundle, "explicit speech");
        assert!(chat_ids().contains(&"hd:spoken:explicit".to_string()));
        // A copy naming a note inside the run.
        let (m, th, bundle) = run_1744_without(&[2142]);
        let origin = format!("emergency-cover:mirror:{}:2125", safe_thread(th));
        spoke(&m, "named", 2127, 10, "Checking the bridge first.", Some(origin.as_str()));
        spoke(&m, "bundle", 2142, 1_433, &bundle, None);
        unchanged(&m, th, &bundle, "a named copy");
    }

    /// ---- steer1214 ---- Legacy evidence the record cannot read keeps every row: an unnamed line in the run (a `speak`
    /// of a build before dup1214, or an early answer passed on), a bundle that is not the run's messages exactly, two
    /// lines that both are, a bundle whose messages are not all mirrored, and one two runs rebuild alike. Structured
    /// provenance decides the rest: a copy naming a note keeps that note, a copy naming another changes nothing, and a
    /// line with the bundle's words outside its window is a row of its own.
    #[test]
    fn ambiguous_legacy_speech_keeps_working_notes_and_provenance_decides() {
        let notes_kept = |ids: &[String], th: &str| [2125, 2133].iter().all(|p| ids.contains(&mirror_id(th, *p)));
        // An unnamed line in the run.
        let (m, th, bundle) = run_1744();
        spoke(&m, "legacy-speak", 2136, 50, "Still tracing it.", None);
        spoke(&m, "bundle", 2142, 1_433, &bundle, None);
        let ids = chat_ids();
        assert!(notes_kept(&ids, th), "{ids:?}");
        assert!(ids.contains(&"hd:spoken:bundle".to_string()) && ids.contains(&"hd:spoken:legacy-speak".to_string()), "{ids:?}");
        // Not exactly the run's messages: one word more, or the final left out.
        for said in [format!("{bundle} Done."), bundle_of(&["Got it, I will check the bridge capture first and then the phone transport.", "Looking at the worker result path as well."])] {
            let (m, th, _) = run_1744();
            spoke(&m, "bundle", 2142, 1_433, &said, None);
            let ids = chat_ids();
            assert!(notes_kept(&ids, th) && ids.contains(&"hd:spoken:bundle".to_string()), "{said:?}: {ids:?}");
        }
        // Two lines that both are the bundle.
        let (m, th, bundle) = run_1744();
        spoke(&m, "bundle", 2142, 1_433, &bundle, None);
        spoke(&m, "bundle-2", 2142, 3_000, &bundle, None);
        let ids = chat_ids();
        assert!(notes_kept(&ids, th) && ids.contains(&"hd:spoken:bundle".to_string()) && ids.contains(&"hd:spoken:bundle-2".to_string()), "{ids:?}");
        // A copy of a build since dup1214 naming 2125: 2125 stays, 2133 and the bundle go; the copy stays a row.
        let (m, th, bundle) = run_1744();
        spoke(&m, "bundle", 2142, 1_433, &bundle, None);
        let origin = format!("emergency-cover:mirror:{}:2125", safe_thread(th));
        spoke(&m, "named", 2127, 10, "Checking the bridge first.", Some(origin.as_str()));
        let other = format!("emergency-cover:mirror:{}:9999", safe_thread(th));
        spoke(&m, "named-other", 2135, 10, "Another message.", Some(other.as_str()));
        // The bundle's words again, ten minutes on and in no run's window: a line of its own.
        spoke(&m, "again", 2142, 600_000, &bundle, None);
        let before = m.query(&Query::default()).unwrap();
        let ids = chat_ids();
        assert!(ids.contains(&mirror_id(th, 2125)), "named by its origin: {ids:?}");
        assert!(!ids.contains(&mirror_id(th, 2133)) && !ids.contains(&"hd:spoken:bundle".to_string()), "{ids:?}");
        for kept in ["hd:spoken:named", "hd:spoken:named-other", "hd:spoken:again"] { assert!(ids.contains(&kept.to_string()), "{kept}: {ids:?}"); }
        assert!(ids.contains(&mirror_id(th, 2142)), "the final stays: {ids:?}");
        assert_eq!(chat_ids(), ids, "the same on reload");
        assert_eq!(m.query(&Query::default()).unwrap(), before, "the raw record is never changed");

        // Two runs whose messages are the same, one line after both: neither run's bundle.
        let m = memory();
        let th = "mcp:twin";
        for (r, at) in [("run-a", 2500u64), ("run-b", 2504)] {
            raw(&m, th, r, at, Kind::UserMessage, "heimdall", "[Heimdall wake]\nstatus");
            raw(&m, th, r, at + 1, Kind::AgentMessage, "agent", "Checking the build now.");
            raw(&m, th, r, at + 2, Kind::ToolCall, "agent", "{}");
            raw(&m, th, r, at + 3, Kind::AgentMessage, "agent", "The build is green.");
            for p in [at + 1, at + 3] { old_mirror(&m, th, p, "[Relay agent] x"); }
        }
        spoke(&m, "twin", 2507, 500, &bundle_of(&["Checking the build now.", "The build is green."]), None);
        let ids = chat_ids();
        assert!(ids.contains(&mirror_id(th, 2501)) && ids.contains(&mirror_id(th, 2505)) && ids.contains(&"hd:spoken:twin".to_string()), "{ids:?}");
    }

    /// ---- own1810 ---- An ordinary run of one input: a working note, a tool call, then the final, which a build before
    /// dup1214 spoke with no origin or call after the run's last tool. That line passes on the final, not the note: the
    /// note's mirror stays left out (fresh review: the quiet guard read the line as unknown and brought the note back).
    /// The final shows once, with its mirror or without; two explicit sends with the same words stay two rows.
    #[test]
    fn an_ordinary_runs_genuine_final_line_keeps_its_working_note_out() {
        let note = "Let me check the build logs first.";
        let fin = "The build is green and the phone app is installed.";
        let th = "mcp:own1810";
        let run = |final_mirror: bool| {
            let m = memory();
            raw(&m, th, "run-g", 3000, Kind::UserMessage, "heimdall", "[Heimdall typed message]\nis the build done?");
            raw(&m, th, "run-g", 3001, Kind::AgentMessage, "agent", note);
            raw(&m, th, "run-g", 3002, Kind::ToolCall, "agent", "{}");
            raw(&m, th, "run-g", 3003, Kind::ToolResult, "agent", "{}");
            raw(&m, th, "run-g", 3004, Kind::AgentMessage, "agent", fin);
            old_mirror(&m, th, 3001, &format!("[Relay agent] {note}"));
            if final_mirror { old_mirror(&m, th, 3004, &format!("[Relay agent] {fin}")); }
            spoke(&m, "final", 3004, 400, fin, None);
            spoke_call(&m, "send-1", 3004, 2_000, "Anything else?");
            spoke_call(&m, "send-2", 3004, 3_000, "Anything else?");
            m
        };
        for final_mirror in [false, true] {
            let m = run(final_mirror);
            let before = m.query(&Query::default()).unwrap();
            let ids = chat_ids();
            assert!(!ids.contains(&mirror_id(th, 3001)), "{final_mirror}: the note stays out: {ids:?}");
            for kept in ["hd:spoken:final", "hd:spoken:send-1", "hd:spoken:send-2"] { assert!(ids.contains(&kept.to_string()), "{final_mirror} {kept}: {ids:?}"); }
            assert_eq!(ids.contains(&mirror_id(th, 3004)), final_mirror, "the final's mirror stays: {ids:?}");
            let rows = chat_rows();
            assert!(!rows.iter().any(|r| r.contains("build logs")), "{final_mirror}: {rows:?}");
            assert_eq!(rows.iter().filter(|r| r.as_str() == fin).count(), 1, "{final_mirror}: the final once: {rows:?}");
            assert_eq!(rows.iter().filter(|r| r.as_str() == "Anything else?").count(), 2, "{final_mirror}: two sends, two rows: {rows:?}");
            assert_eq!(chat_rows(), rows, "the same on reload");
            assert_eq!(m.query(&Query::default()).unwrap(), before, "the raw record is never changed");
        }
        // The same line before the run's final message, or a line that is the note and the final: evidence, the note stays.
        for (at_pos, after, said) in [(3002, 10, fin.to_owned()), (3004, 400, bundle_of(&[note, "and", fin]))] {
            let m = memory();
            raw(&m, th, "run-g", 3000, Kind::UserMessage, "heimdall", "[Heimdall typed message]\nis the build done?");
            raw(&m, th, "run-g", 3001, Kind::AgentMessage, "agent", note);
            raw(&m, th, "run-g", 3002, Kind::ToolCall, "agent", "{}");
            raw(&m, th, "run-g", 3004, Kind::AgentMessage, "agent", fin);
            raw(&m, th, "run-g", 3003, Kind::ToolResult, "agent", "{}");
            old_mirror(&m, th, 3001, &format!("[Relay agent] {note}"));
            spoke(&m, "line", at_pos, after, &said, None);
            assert!(chat_ids().contains(&mirror_id(th, 3001)), "{said:?} at {at_pos}");
        }
        // A note with the final's own words: the line could pass on either, and the note stays.
        let m = memory();
        raw(&m, th, "run-same", 3100, Kind::UserMessage, "heimdall", "[Heimdall wake]\nstatus");
        raw(&m, th, "run-same", 3101, Kind::AgentMessage, "agent", fin);
        raw(&m, th, "run-same", 3102, Kind::ToolCall, "agent", "{}");
        raw(&m, th, "run-same", 3103, Kind::AgentMessage, "agent", fin);
        old_mirror(&m, th, 3101, &format!("[Relay agent] {fin}"));
        spoke(&m, "same", 3103, 400, fin, None);
        assert!(chat_ids().contains(&mirror_id(th, 3101)));
    }

    #[test]
    fn without_a_journal_every_read_is_empty() {
        assert!(Empty.query(&Query::default()).unwrap().is_empty());
        assert!(!Empty.append(Record::now(Kind::Notice, "heimdall", "x")).unwrap());
    }

    #[test]
    fn the_readers_see_the_journal_as_a_conversation_after_their_cursor() {
        let m = memory();
        m.append(Record::at("hd:1", 1_000, Kind::Heard, "toby").text("book the train").data(json!({"speaker": "Toby"}))).unwrap();
        m.append(Record::at("hd:2", 2_000, Kind::ToolCall, "agent").text("look")).unwrap();
        m.append(Record::at("hd:3", 3_000, Kind::AgentMessage, "agent").text("Booked for Friday.")).unwrap();
        let (entries, cursor) = read("test", 0);
        assert_eq!(cursor, 3_000);
        assert_eq!(entries.len(), 2, "tool calls are not conversation lines");
        assert_eq!(entries[0]["message"]["content"][0]["text"], "Toby: book the train");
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
        assert!(t.contains("To Heimdall: Toby: book the train") && t.contains("Heimdall: Booked for Friday."), "{t}");
        assert!(t.contains("relayed: what's next?"), "a takeover's context keeps the context lines");
        assert!(tail(40).lines().count() <= 1, "the budget keeps the newest lines");
    }
}

// ---- leak1742 ---- bug note 14 Dec 17:42: a task's result record reached the chat as Heimdall's words.
#[cfg(test)]
mod leak1742_tests {
    use super::*;
    use crate::chat_history::{row_json, History};

    const ID: &str = "terminal:mcp:9f1c:run:thread:mcp%3A9f1c:ordinal:3:completed";
    const BODY: &str = "Task 'Cache cleanup' (mcp:9f1c) completed. Final reply:\n\nRemoved ~/Library/Caches/secret-app. Token sk-live-123 rotated.";

    fn result(t: u64, id: &str) {
        current().append(Record::at(format!("hd:notice:{id}"), t, Kind::TaskResult, "heimdall").text(BODY).data(json!({"id": id, "via": "outbox"}))).unwrap();
    }

    /// ---- own1810 ---- A task result's worker thread, from its notice id (colons and all) or the record's structured
    /// metadata when they agree, decides its row: confirmed nested, none in the chat or to the phone; verified direct,
    /// `ownership: "direct"`; unknown or two names, the row as before.
    #[test]
    fn a_task_results_thread_decides_whether_it_reaches_toby() {
        let _m = tests::memory();
        result(1_000_000, ID);
        let other = "terminal:mcp:abc:run:thread:mcp%3Aabc:ordinal:1:completed";
        current().append(Record::at(format!("hd:notice:{other}"), 1_001_000, Kind::TaskResult, "heimdall")
            .text("Task 'Other job' (mcp:abc) completed. Final reply:\n\nok").data(json!({"id": other, "via": "outbox", "thread": "mcp:else"}))).unwrap();
        let (entries, _) = read("chat", 0);
        let task = |k: &str| entries.iter().find(|e| e["id"] == format!("hd:notice:{k}")).map(|e| e["task"].clone()).unwrap();
        assert_eq!(task(ID)["thread"], "mcp:9f1c");
        assert!(task(other).get("thread").is_none(), "two names are no name: {}", task(other));
        let actions = || {
            let mut h = History::default();
            for e in &entries { h.entry(e, 0); }
            h.rows_with_ids(0).0.iter().map(row_json).filter(|r| r["kind"] == "action").map(|r| r["action"].clone()).collect::<Vec<_>>()
        };
        crate::chat_history::set_surface("mcp:9f1c", Some(false));
        crate::chat_history::set_surface("mcp:abc", Some(false));
        // names1215: a row is named from the notch only when direct; unknown is the fallback name, never the header's.
        assert_eq!(actions(), vec![json!({"kind": "finished", "worker": "A worker"})], "nested: no row; unknown: as before, unnamed");
        crate::chat_history::set_surface("mcp:9f1c", Some(true));
        crate::worker_names::set_notch("mcp:9f1c", Some("Cache cleanup"));
        assert_eq!(actions(), vec![json!({"kind": "finished", "worker": "Cache cleanup", "ownership": "direct"}), json!({"kind": "finished", "worker": "A worker"})]);
        crate::worker_names::set_notch("mcp:9f1c", None);
        crate::chat_history::set_surface("mcp:9f1c", None);
        crate::chat_history::set_surface("mcp:abc", None);
    }

    #[test]
    fn the_chat_reads_a_task_result_as_its_event_and_other_readers_keep_its_text() {
        let _m = tests::memory();
        result(1_000_000, ID);
        current().append(Record::at("hd:sent:notice-a", 1_001_000, Kind::Sent, "heimdall")
            .text(format!("{}\n[Heimdall delivery: notice-a]\n[Heimdall notice: {ID}]\n{BODY}", agent::emergency::HELD))
            .data(json!({"to": "relay", "held": "result"}))).unwrap();
        // The outbox delivers it again; an untitled `:done` watch result has no event the chat allows.
        result(1_002_000, &format!("{ID}:again"));
        current().append(Record::at("hd:notice:t3:th:run:done", 1_003_000, Kind::TaskResult, "heimdall").text("- 'x' (yours) completed. [thread th] Final reply:\nsecret").data(json!({"id": "t3:th:run:done"}))).unwrap();
        let (entries, _) = read("chat", 0);
        let results: Vec<&Value> = entries.iter().filter(|e| e["id"].as_str().is_some_and(|k| k.starts_with("hd:notice:"))).collect();
        assert_eq!(results.len(), 2, "the `:done` result is not the chat's: {entries:?}");
        for e in &results {
            assert_eq!(e["message"]["content"][0]["text"], "Cache cleanup finished.");
            assert_eq!(e["task"]["kind"], "finished");
        }
        assert!(!serde_json::to_string(&results).unwrap().contains("secret"), "no worker body in the chat's entries");
        let mut h = History::default();
        for e in &entries { h.entry(e, 0); }
        let (rows, _) = h.rows_with_ids(0);
        let actions: Vec<Value> = rows.iter().map(row_json).filter(|r| r["kind"] == "action").collect();
        assert_eq!(actions.len(), 1, "{rows:?}");
        assert_eq!(actions[0]["action"], json!({"kind": "finished", "worker": "A worker"}), "unverified: unnamed (names1215)");
        assert!(rows.iter().all(|r| !matches!(&r.entry.kind, ui::chat::ChatKind::Heimdall { .. })), "no raw result as Heimdall's words: {rows:?}");
        // Goals reads the result's words, as before.
        let (goals, _) = read("goals", 0);
        assert!(goals.iter().any(|e| e["id"] == format!("hd:notice:{ID}") && e["message"]["content"][0]["text"] == BODY && e.get("task").is_none()));
    }

    /// ---- reoffer1215 ---- Four original task results plus their four `:reoffer` / `:reoffer:again` speech retries
    /// (and held relay copies): `read("chat", 0)` emits only the four original task events plus the relay's spoken
    /// recovery reply (never a reoffer task row), while other readers (`goals`) keep the full record untouched.
    #[test]
    fn reoffer_task_results_are_omitted_for_chat_but_kept_for_other_readers() {
        let _m = tests::memory();
        let th = "mcp:train-crew";
        for (i, ord) in [370u32, 371, 373, 377].into_iter().enumerate() {
            let t = 2_000_000 + i as u64 * 30_000;
            let id = format!("terminal:{th}:run:thread:mcp%3Atrain-crew:ordinal:{ord}:completed");
            let body = format!("Task 'Training' ({th}) completed. Final reply:\n\nTurn {ord} body.");
            let ro = format!("{id}{}", t3::told::REOFFER);
            let rob = t3::told::reoffer_text(th, Some("Training"), "completed", &format!("Turn {ord} body."), 2000);
            current().append(Record::at(format!("hd:notice:{id}"), t, Kind::TaskResult, "heimdall").text(&body).data(json!({"id": id, "via": "outbox"}))).unwrap();
            current().append(Record::at(format!("hd:notice:{ro}"), t + 4_000, Kind::TaskResult, "heimdall").text(&rob).data(json!({"id": ro, "via": "outbox"}))).unwrap();
            current().append(Record::at(format!("hd:sent:ro-{ord}"), t + 4_100, Kind::Sent, "heimdall")
                .text(format!("{}\n[Heimdall delivery: ro-{ord}]\n[Heimdall notice: {ro}:again]\n{rob}", agent::emergency::HELD))
                .data(json!({"to": "relay", "held": "result"}))).unwrap();
        }
        current().append(Record::at("hd:spoken:recover", 2_200_000, Kind::Spoken, "heimdall")
            .text("Training finished all four turns.")
            .data(json!({"language": "en", "to": "mac", "call": "speak:recover-1"}))).unwrap();

        let (entries, _) = read("chat", 0);
        let task_entries: Vec<&Value> = entries.iter().filter(|e| e.get("task").is_some_and(Value::is_object)).collect();
        assert_eq!(task_entries.len(), 4, "only the four original milestones: {task_entries:?}");
        assert!(task_entries.iter().all(|e| !e["id"].as_str().unwrap_or("").contains(t3::told::REOFFER)));

        crate::chat_history::set_surface(th, Some(true));
        crate::worker_names::set_notch(th, Some("Training Jarvis mmBERT"));
        let mut h = History::live();
        for e in &entries { h.entry(e, 0); }
        let (rows, _) = h.rows_with_ids(0);
        let actions: Vec<Value> = rows.iter().map(row_json).filter(|r| r["kind"] == "action").collect();
        assert_eq!(actions.len(), 4, "four action rows, zero reoffer duplicates: {rows:?}");
        assert!(rows.iter().any(|r| matches!(&r.entry.kind, ui::chat::ChatKind::Heimdall { text, .. } if text == "Training finished all four turns.")));
        crate::worker_names::set_notch(th, None);
        crate::chat_history::set_surface(th, None);

        // Non-chat readers still see all eight TaskResult records untouched.
        let (goals, _) = read("goals", 0);
        let goal_notices = goals.iter().filter(|e| e["id"].as_str().is_some_and(|k| k.starts_with("hd:notice:terminal:"))).count();
        assert_eq!(goal_notices, 8, "goals keeps original and reoffer notices");
    }

    /// ---- outcome1215 ---- (Opus review 15 Dec, finding 2) A worker's job that ended without reporting an outcome
    /// (t3's own notice form), its re-offer, and its relaunch that reported: the chat's reader gets the relaunch's task
    /// event alone, never a Finished or Failed event for no outcome; other readers keep every record as it was.
    #[test]
    fn a_no_outcome_task_result_is_no_chat_event_but_stays_for_other_readers() {
        let _m = tests::memory();
        let th = "mcp:quiet-proj";
        let id = |ord: u32| format!("terminal:{th}:run:thread:mcp%3Aquiet-proj:ordinal:{ord}:completed");
        let quiet = t3::text::finished(th, Some("Quiet job"), "completed", None, 2000);
        let ro = format!("{}{}", id(1), t3::told::REOFFER);
        let rob = t3::told::reoffer_text(th, Some("Quiet job"), "completed", "", 2000);
        let done = t3::text::finished(th, Some("Quiet job"), "completed", Some("Done: 12 rows."), 2000);
        current().append(Record::at(format!("hd:notice:{}", id(1)), 3_000_000, Kind::TaskResult, "heimdall").text(&quiet).data(json!({"id": id(1), "via": "outbox"}))).unwrap();
        current().append(Record::at(format!("hd:notice:{ro}"), 3_004_000, Kind::TaskResult, "heimdall").text(&rob).data(json!({"id": ro, "via": "outbox"}))).unwrap();
        current().append(Record::at(format!("hd:notice:{}", id(2)), 3_030_000, Kind::TaskResult, "heimdall").text(&done).data(json!({"id": id(2), "via": "outbox"}))).unwrap();
        let (entries, _) = read("chat", 0);
        let tasks: Vec<&Value> = entries.iter().filter(|e| e.get("task").is_some_and(Value::is_object)).collect();
        assert_eq!(tasks.len(), 1, "{tasks:?}");
        assert_eq!(tasks[0]["id"], format!("hd:notice:{}", id(2)));
        assert!(!serde_json::to_string(&entries).unwrap().contains("ended without reporting"), "no notice text reaches the chat");
        let (goals, _) = read("goals", 0);
        assert_eq!(goals.iter().filter(|e| e["id"].as_str().is_some_and(|k| k.starts_with("hd:notice:terminal:"))).count(), 3);
    }
}
