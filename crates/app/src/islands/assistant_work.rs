//! Heimdall's own scheduled work on the Scheduled island (Toby, 14 Dec 22:42): what Heimdall will do by itself, and
//! when, beside Toby's own reminders. Three sources, all read-only: the wake store's pending wakes (also the ones
//! Heimdall set for itself, without `user_asked`), the crew's schedules, and T3's enabled scheduled jobs
//! (`list_scheduled_tasks`, the read-only listing). Nothing here runs, changes or re-arms anything.
//!
//! The rows go into `scheduled.json` as their own array, `assistant_work`, never into `items`: an item has a due
//! event, a tick and a guarantee sweep, and this work is not Toby's to tick. Each row:
//! `{id, title, due, owner: "heimdall", kind: "work", repeat_label?}`.
//! - `id`: opaque and stable (`aw-` and a hash of the source's own identity; a repeating wake keeps the id of its
//!   series, so a re-armed firing is the same row).
//! - `title`: a safe display title only: the T3 job's title, the crewmate's name, or for a wake one of the fixed
//!   `WAKE_TITLES` (Toby, 14 Dec: the 23:52 health check showed as "Scheduled work"). A wake has no structured title
//!   (`schedule_wake`'s `item` belongs to `user_asked`), so its note is read once, in memory, and matched against the
//!   allowlisted keywords (`wake_title`); only the template's own words are kept, never the note's. Nothing matches:
//!   `GENERIC_TITLE`.
//! - `due`: the next run only, Unix seconds. `repeat_label`: how it repeats ("Daily", "Every 3 h"), absent for once.
//!
//! Never twice: a wake linked to one of Toby's Scheduled items (`wake_items`, also through its repeat series) stays
//! his item and is left out here; a crew schedule and a T3 job bound to that crewmate's thread at the same second are
//! one row (the T3 job's); a T3 job is one row per `scheduledTaskId`.
//!
//! Never stale: `assistant_work_until` (Unix seconds) says how long the rows hold; a reader shows nothing past it.
//! Each refresh renews it, a source that cannot be read adds no rows (its old ones go), and the host's start clears
//! the array (`clear`), so a crash or restart never leaves old work on screen, even from a kept or closed copy.

use super::{files::Root, plan};
use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The array on the Scheduled island.
pub const KEY: &str = "assistant_work";
/// Unix seconds after which `KEY` is stale and shows nothing.
pub const UNTIL_KEY: &str = "assistant_work_until";
/// How long a published array holds without a refresh (control-plane passes come at least every 30 s).
pub const TTL_S: i64 = 300;
/// The title of work that has no safe display title (a wake: its note is a private prompt).
pub const GENERIC_TITLE: &str = "Scheduled work";
const TITLE_CHARS: usize = 80;
const LIST: &str = "scheduled";
/// The least time between two live refreshes (each pass may come sooner than 30 s).
const MIN_GAP: Duration = Duration::from_secs(15);
const T3_DEADLINE: Duration = Duration::from_secs(10);

/// One row of Heimdall's work. `source` (`wake`, `crew`, `t3`) is for logs and tests; it is not published.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub id: String,
    pub title: String,
    pub due: i64,
    pub repeat_label: Option<String>,
    pub source: &'static str,
}

impl Row {
    pub fn to_json(&self) -> Value {
        let mut o = json!({"id": self.id, "title": self.title, "due": self.due, "owner": "heimdall", "kind": "work"});
        if let Some(r) = &self.repeat_label { o["repeat_label"] = json!(r) }
        o
    }
}

/// A wake as this projection reads it: never its message, only the fixed title its note matched (`wake_title`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WakeRow {
    pub id: String,
    pub operation: String,
    pub state: String,
    pub due_ms: i64,
    pub repeat_ms: i64,
    pub title: &'static str,
}

/// A crew schedule of an active, unpaused crewmate (a paused one's schedules do not fire): never its message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrewRow {
    pub id: i64,
    pub name: String,
    pub every: String,
    pub next_ms: i64,
    pub thread: Option<String>,
}

// ---- read-only sources ----

fn open_ro(path: &Path) -> Result<Option<Connection>> {
    if !path.exists() { return Ok(None) }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("{} not opened read-only", path.display()))?;
    db.busy_timeout(Duration::from_millis(250))?;
    Ok(Some(db))
}

/// Every wake's identity, state, time, repeat and template title, read-only. A pending wake's note is classified in
/// memory and dropped (`wake_title`); any other's is not read. No store yet: none.
pub fn read_wakes(path: &Path) -> Result<Vec<WakeRow>> {
    let Some(db) = open_ro(path)? else { return Ok(vec![]) };
    // A store older than repeating wakes has no repeat column (the app adds it when it opens the store).
    let note = "CASE WHEN state='pending' THEN message ELSE '' END";
    let mut q = match db.prepare(&format!("SELECT id,operation,state,due_ms,repeat_ms,{note} FROM wakes")) {
        Ok(q) => q,
        Err(_) => db.prepare(&format!("SELECT id,operation,state,due_ms,0,{note} FROM wakes"))?,
    };
    let rows = q
        .query_map([], |r| {
            let title = wake_title(&r.get::<_, String>(5)?);
            Ok(WakeRow { id: r.get(0)?, operation: r.get(1)?, state: r.get(2)?, due_ms: r.get(3)?, repeat_ms: r.get(4)?, title })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The schedules of active, unpaused crewmates (no message), read-only. No store yet: none.
pub fn read_crew(path: &Path) -> Result<Vec<CrewRow>> {
    let Some(db) = open_ro(path)? else { return Ok(vec![]) };
    let mut q = db.prepare(
        "SELECT s.id,s.name,s.every,s.next_ms,c.thread FROM schedules s JOIN crew c ON c.name=s.name
         WHERE c.retired_ms IS NULL AND c.paused=0",
    )?;
    let rows = q
        .query_map([], |r| Ok(CrewRow { id: r.get(0)?, name: r.get(1)?, every: r.get(2)?, next_ms: r.get(3)?, thread: r.get(4)? }))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The jobs of a `list_scheduled_tasks` answer.
pub fn t3_tasks(listing: &Value) -> Result<Vec<Value>> {
    listing["tasks"].as_array().cloned().context("list_scheduled_tasks answered without a tasks array")
}

/// The wake ids Toby's own Scheduled items are linked to (`wake_items`): a linked item carrying his words
/// (`schedule::confirmed`). A linked item without them is not shown as his (the Mac's `schedule::items`), so its wake
/// stays Heimdall's row here and is not lost.
pub fn linked_wakes(list: Option<&Map<String, Value>>) -> HashSet<String> {
    use super::wake_items::schedule;
    list.map(plan::items).unwrap_or_default().into_iter()
        .filter(|i| schedule::linked(i) && schedule::confirmed(i))
        .filter_map(|i| i.get("wake").and_then(Value::as_str).map(str::trim).filter(|w| !w.is_empty()).map(str::to_owned))
        .collect()
}

// ---- a wake's template title ----

/// A wake's fixed titles and the keywords that pick each (lower case, whole words; a phrase matches as written). The
/// published title is always one of these strings, never words from the note. Order breaks a tie at one position.
pub const WAKE_TITLES: &[(&str, &[&str])] = &[
    ("Health check", &["health check", "health", "check the workers", "check on the workers"]),
    ("Quota check", &["quota", "subscription", "usage limit", "rate limit"]),
    ("Skill audit", &["skill audit", "skills audit", "skill-audit"]),
    ("Archive update", &["archive"]),
    ("Library run", &["library"]),
    ("Weekly project run", &["weekly project", "project weekly", "project-weekly"]),
    ("Release prep", &["release"]),
    ("Inbox check", &["inbox", "mail", "email"]),
    ("Feedback check", &["feedback", "bug report", "bug reports"]),
    ("Night pass", &["night pass", "overnight", "tonight", "night", "training"]),
    ("Morning brief", &["morning"]),
    ("Build check", &["build", "tests", "install"]),
    ("Phone signing renewal", &["signing", "renewal"]),
    ("Disk check", &["disk", "cleanup", "swap"]),
    ("Research follow-up", &["research"]),
    ("Task follow-up", &["delegate", "task", "tasks", "thread", "worker", "workers", "follow-up", "follow up", "crew", "crewmate"]),
    ("Reminder", &["remind", "reminder"]),
];
/// The weakest title, taken only when no `WAKE_TITLES` keyword is found.
pub const STATUS_TITLE: (&str, &[&str]) = ("Status check", &["status", "check", "progress"]);
/// How much of a note's first sentence names its task.
const LEAD_CHARS: usize = 200;

/// The earliest whole-word keyword of `table` in `text` (lower case, single-spaced): its title.
fn earliest(text: &str, table: &[(&'static str, &[&str])]) -> Option<&'static str> {
    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    let mut best: Option<(usize, usize, &'static str)> = None;
    for (rank, (title, keys)) in table.iter().enumerate() {
        for &key in *keys {
            let hit = text.match_indices(key).map(|(i, _)| i).find(|&i| {
                !word(text[..i].chars().next_back()) && !word(text[i + key.len()..].chars().next())
            });
            if let Some(i) = hit {
                if best.is_none_or(|(bi, br, _)| (i, rank) < (bi, br)) { best = Some((i, rank, *title)) }
            }
        }
    }
    best.map(|(_, _, t)| t)
}

/// A wake's display title from its private note: the task its first sentence names (the earliest keyword there), else
/// the first anywhere in the note, else `GENERIC_TITLE`. Always one of `WAKE_TITLES`, `STATUS_TITLE` or
/// `GENERIC_TITLE`: no word of the note is ever returned.
pub fn wake_title(note: &str) -> &'static str {
    let full = note.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    let end = full.char_indices()
        .find(|&(i, c)| matches!(c, '.' | '!' | '?' | ':' | ';') && full[i + c.len_utf8()..].starts_with(' '))
        .map_or(full.len(), |(i, c)| i + c.len_utf8());
    let lead: String = full[..end].chars().take(LEAD_CHARS).collect();
    let status = [STATUS_TITLE];
    let title = [lead.as_str(), full.as_str()].into_iter()
        .find_map(|t| earliest(t, WAKE_TITLES).or_else(|| earliest(t, &status)))
        .unwrap_or(GENERIC_TITLE);
    title
}

// ---- the projection ----

/// One line, no control characters, at most `TITLE_CHARS`; nothing left: `GENERIC_TITLE`.
pub fn safe_title(title: Option<&str>) -> String {
    let flat: String = title.unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ").chars().filter(|c| !c.is_control()).collect();
    if flat.is_empty() { return GENERIC_TITLE.into() }
    if flat.chars().count() <= TITLE_CHARS { return flat }
    let cut: String = flat.chars().take(TITLE_CHARS - 1).collect();
    format!("{}…", cut.trim_end())
}

/// `aw-` and the FNV-1a hash of `key` (stable across builds, unlike the standard hasher).
fn opaque(key: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("aw-{h:016x}")
}

/// A repeat interval in words; `None` for once.
pub fn every_ms_label(ms: i64) -> Option<String> {
    if ms <= 0 { return None }
    if ms % 60_000 != 0 { return Some(format!("Every {} s", ms / 1000)) }
    let m = ms / 60_000;
    Some(match m {
        10_080 => "Weekly".into(),
        1_440 => "Daily".into(),
        60 => "Hourly".into(),
        _ if m % 1_440 == 0 => format!("Every {} days", m / 1_440),
        _ if m % 60 == 0 => format!("Every {} h", m / 60),
        _ => format!("Every {m} min"),
    })
}

/// A crew schedule's `every` (`t3::crew::next_fire`'s forms) in words; `None` for `once` or a form it cannot read.
pub fn crew_repeat(every: &str) -> Option<String> {
    let words: Vec<String> = every.split_whitespace().map(str::to_lowercase).collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["daily", _] => Some("Daily".into()),
        ["weekdays", _] => Some("Weekdays".into()),
        ["weekly", _, _] => Some("Weekly".into()),
        ["every", n, unit] => {
            let n: i64 = n.parse().ok()?;
            let min = match *unit {
                "min" | "mins" | "minute" | "minutes" | "m" => n,
                "h" | "hour" | "hours" => n * 60,
                _ => return None,
            };
            every_ms_label(min * 60_000)
        }
        _ => None,
    }
}

/// A T3 schedule in words (weekdays: 0 Sunday … 6 Saturday); `None` for `once` or an unknown type.
pub fn t3_repeat(s: &Value) -> Option<String> {
    match s["type"].as_str()? {
        "interval" => every_ms_label(s["everyMs"].as_i64()?),
        "fixed_time" => {
            let mut days: Vec<i64> = s["weekdays"].as_array()
                .map(|a| a.iter().filter_map(Value::as_i64).filter(|d| (0..=6).contains(d)).collect())
                .unwrap_or_default();
            days.sort_unstable();
            days.dedup();
            Some(match days.as_slice() {
                [] | [0, 1, 2, 3, 4, 5, 6] => "Daily".into(),
                [1, 2, 3, 4, 5] => "Weekdays".into(),
                [0, 6] => "Weekends".into(),
                [_] => "Weekly".into(),
                d => format!("{} days a week", d.len()),
            })
        }
        _ => None,
    }
}

/// A wake and the wakes it repeats, back to the first of its series (`repeat-after:<id>` operations).
fn series<'a>(w: &'a WakeRow, by_id: &HashMap<&'a str, &'a WakeRow>) -> Vec<&'a str> {
    let mut chain = vec![w.id.as_str()];
    let mut seen: HashSet<&str> = HashSet::from([w.id.as_str()]);
    let mut cur = w;
    while chain.len() < 10_000 {
        let Some(prev) = cur.operation.strip_prefix("repeat-after:") else { break };
        if !seen.insert(prev) { break }
        chain.push(prev);
        let Some(&p) = by_id.get(prev) else { break };
        cur = p;
    }
    chain
}

/// A T3 job worth a row: enabled, with a next run time (a webhook job has none).
struct T3Job {
    id: String,
    title: String,
    due: i64,
    repeat: Option<String>,
    thread: Option<String>,
}

fn t3_job(t: &Value) -> Option<T3Job> {
    if t["enabled"] != true || t["schedule"]["type"] == "webhook" { return None }
    let id = t["scheduledTaskId"].as_str().map(str::trim).filter(|s| !s.is_empty())?;
    let due = t["nextRunAt"].as_str().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())?.timestamp();
    Some(T3Job {
        id: id.to_owned(),
        title: safe_title(t["title"].as_str()),
        due,
        repeat: t3_repeat(&t["schedule"]),
        thread: t["boundThreadId"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
    })
}

/// Heimdall's work from the three sources, soonest first, each thing once. `linked`: wake ids Toby's items hold.
pub fn project(wakes: &[WakeRow], crew: &[CrewRow], t3: &[Value], linked: &HashSet<String>) -> Vec<Row> {
    let mut out: Vec<Row> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut push = |key: String, title: String, due: i64, repeat_label: Option<String>, source: &'static str| {
        if seen.insert(key.clone()) { out.push(Row { id: opaque(&key), title, due, repeat_label, source }) }
    };
    // Wakes: pending only; one of Toby's (linked, also through its series) stays his item.
    let by_id: HashMap<&str, &WakeRow> = wakes.iter().map(|w| (w.id.as_str(), w)).collect();
    for w in wakes.iter().filter(|w| w.state == "pending") {
        let chain = series(w, &by_id);
        if chain.iter().any(|id| linked.contains(*id)) { continue }
        let first = chain.last().copied().unwrap_or(w.id.as_str());
        push(format!("wake:{first}"), w.title.into(), w.due_ms.div_euclid(1000), every_ms_label(w.repeat_ms), "wake");
    }
    // T3 jobs before the crew: a crew schedule with the same identity (its crewmate's thread, the same second) is the
    // T3 job's row.
    let jobs: Vec<T3Job> = t3.iter().filter_map(t3_job).collect();
    for c in crew {
        let due = c.next_ms.div_euclid(1000);
        let backed = c.thread.as_deref().is_some_and(|th| jobs.iter().any(|j| j.thread.as_deref() == Some(th) && j.due == due));
        if backed { continue }
        push(format!("crew:{}", c.id), safe_title(Some(c.name.as_str())), due, crew_repeat(&c.every), "crew");
    }
    for j in jobs {
        push(format!("t3:{}", j.id), j.title, j.due, j.repeat, "t3");
    }
    out.sort_by(|a, b| a.due.cmp(&b.due).then_with(|| a.id.cmp(&b.id)));
    out
}

// ---- the island ----

/// Write the rows into Scheduled's `KEY` with a fresh `UNTIL_KEY`, under the folder lock. The list on disk, else its
/// kept or closed copy (`goals::ops::current`), else a fresh list when there is work to show; no list and no work:
/// nothing written. Unchanged rows are rewritten only to renew `UNTIL_KEY` in the second half of its life. `items` are
/// never touched. Returns the number of rows.
pub fn publish(root: &Root, wakes: &[WakeRow], crew: &[CrewRow], t3: &[Value], now: i64) -> Result<usize> {
    root.locked(|| {
        let current = crate::goals::ops::current(root, LIST);
        let linked = linked_wakes(current.as_ref());
        let rows: Vec<Value> = project(wakes, crew, t3, &linked).iter().map(Row::to_json).collect();
        let n = rows.len();
        let Some(mut o) = current.or_else(|| (n > 0).then(|| plan::fresh(LIST))) else { return Ok(0) };
        let old = o.get(KEY).cloned().unwrap_or_else(|| Value::Array(vec![]));
        let rows = Value::Array(rows);
        let until = o.get(UNTIL_KEY).and_then(Value::as_i64).unwrap_or(0);
        let on_disk = root.read(LIST).is_some();
        if on_disk && old == rows && (n == 0 || until - now > TTL_S / 2) { return Ok(n) }
        o.insert(KEY.into(), rows);
        o.insert(UNTIL_KEY.into(), json!(now + TTL_S));
        crate::goals::ops::write_list(root, LIST, &o)?;
        Ok(n)
    })
}

/// At the host's start: no work from an earlier run stays on screen. Returns whether the list changed.
pub fn clear(root: &Root) -> Result<bool> {
    root.locked(|| {
        let Some(mut o) = root.read(LIST) else { return Ok(false) };
        let (rows, until) = (o.remove(KEY), o.remove(UNTIL_KEY));
        if rows.is_none() && until.is_none() { return Ok(false) }
        crate::goals::ops::write_list(root, LIST, &o)?;
        Ok(true)
    })
}

/// The last failure logged per source, so a lasting one is logged once.
static LOGGED: Mutex<Vec<(&'static str, String)>> = Mutex::new(Vec::new());
static LAST: Mutex<Option<Instant>> = Mutex::new(None);

fn note(source: &'static str, error: Option<&anyhow::Error>) {
    let mut logged = LOGGED.lock().unwrap_or_else(|e| e.into_inner());
    let line = error.map(super::short_error);
    let before = logged.iter().position(|(s, _)| *s == source);
    match (line, before) {
        (Some(l), Some(i)) if logged[i].1 == l => {}
        (Some(l), i) => {
            eprintln!("Scheduled: Heimdall's work, {source} failed (nothing stale is kept): {l}");
            if let Some(i) = i { logged.remove(i); }
            logged.push((source, l));
        }
        (None, Some(i)) => { logged.remove(i); }
        (None, None) => {}
    }
}

fn or_none<T>(source: &'static str, r: Result<Vec<T>>) -> Vec<T> {
    match r {
        Ok(v) => { note(source, None); v }
        Err(e) => { note(source, Some(&e)); vec![] }
    }
}

/// The live refresh, after a control-plane pass (`crew::follow`): the installed host's wake and crew stores read-only
/// and T3's read-only `list_scheduled_tasks`, then `publish`. At most once per `MIN_GAP`; never fails its caller.
pub async fn refresh_live(root: &Root, client: &t3::Client) {
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|t| t.elapsed() < MIN_GAP) { return }
        *last = Some(Instant::now());
    }
    let data = heimdall_home::data_dir();
    let wakes = or_none("the wake store", read_wakes(&data.join("agent/wakes.sqlite")));
    let crew = or_none("the crew store", read_crew(&data.join("agent/crew.sqlite")));
    let listing = client.call_deadline("list_scheduled_tasks", json!({}), T3_DEADLINE).await;
    let t3 = or_none("T3's scheduled tasks", listing.and_then(|v| t3_tasks(&v)));
    match publish(root, &wakes, &crew, &t3, super::tools::now_s() as i64) {
        Ok(_) => note("the Scheduled list", None),
        Err(e) => note("the Scheduled list", Some(&e)),
    }
}

#[cfg(test)]
#[path = "assistant_work_tests.rs"]
mod tests;
