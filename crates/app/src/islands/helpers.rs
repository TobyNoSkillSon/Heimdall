//! A job's helpers as code reads them from the real thread (islands audit, 17 Nov: "can we rely on the job islands?";
//! `lab/islands-audit/`). Before, two code guesses and the model decided a helper's state: an interrupted helper
//! reached the island writer as "failed" (a red cross for hours) and the band as "done" (a tick), and a helper quiet for
//! four minutes counted as finished while T3 still ran it. Now each helper's state is one of seven words, read from
//! what T3 says and nothing else:
//!
//! - `working`: T3 runs it (its `subagent` item is running, or its thread's run is active);
//! - `waiting`: it asks something (T3 "waiting", or a live request on its thread);
//! - `finished`: it completed;
//! - `failed`: T3 says it failed;
//! - `stopped`: it was interrupted or cancelled;
//! - `replaced`: it was stopped and a new helper started within `REPLACED_WITHIN_S` of its stop (a steer that swapped
//!   one helper for another, as on 17 Nov 11:22:43Z, when "space-series ideas" was stopped and "map of space missions"
//!   started 8 s later);
//! - `unknown`: the data cannot tell (a delegated helper idle between its turns, a status T3 has not named).
//!
//! Sources, both already in the binding's pass (no extra T3 call here): the parent thread's `subagent` items (native
//! sub-agents; the binding re-reads the open ones by id, as `t3::Workers::scan` does) and its sub-agent list
//! (`t3_thread_list` with `includeSubagents`: delegated tasks and native sub-agent threads). When both name one helper,
//! the newer word wins; a list entry that only says `idle` never overrides an item.
//!
//! Pure: tests feed JSON as T3 answers it.

use serde_json::{json, Map, Value};

/// A stopped helper followed by a new one within this many seconds was replaced.
pub const REPLACED_WITHIN_S: f64 = 30.0;
/// Rows the band draws (the island is 376 points wide); the island writer and the counts see every helper.
pub const BAND_ROWS: usize = 4;

/// T3 statuses of a run that is under way.
const ACTIVE: [&str; 4] = ["preparing", "queued", "starting", "running"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum State { Working, Waiting, Finished, Failed, Stopped, Replaced, Unknown }

impl State {
    pub const ALL: [State; 7] = [State::Working, State::Waiting, State::Finished, State::Failed, State::Stopped, State::Replaced, State::Unknown];

    /// The word the island writer reads and the counts use.
    pub fn word(self) -> &'static str {
        match self {
            State::Working => "working",
            State::Waiting => "waiting",
            State::Finished => "finished",
            State::Failed => "failed",
            State::Stopped => "stopped",
            State::Replaced => "replaced",
            State::Unknown => "unknown",
        }
    }

    /// The band row's mark (the islands app draws it): `now` lit, `waiting` orange, `done` a tick, `failed` a red
    /// cross, `stopped` and `replaced` grey, `unknown` a hollow ring. `now` and `done` keep their old names, so an
    /// older islands app still draws working and finished rows.
    pub fn mark(self) -> &'static str {
        match self {
            State::Working => "now",
            State::Waiting => "waiting",
            State::Finished => "done",
            State::Failed => "failed",
            State::Stopped => "stopped",
            State::Replaced => "replaced",
            State::Unknown => "unknown",
        }
    }

    /// At work now (the job is not over while one is).
    pub fn open(self) -> bool { matches!(self, State::Working | State::Waiting) }

    /// Over, one way or another.
    pub fn ended(self) -> bool { matches!(self, State::Finished | State::Failed | State::Stopped | State::Replaced) }
}

/// One helper of a job.
#[derive(Clone, Debug, PartialEq)]
pub struct Helper {
    /// `a`, `b`, … `z`, `ba`, … in the order they started (stable while the job runs: a new helper starts later). Letters,
    /// so an id never grounds a number on the island.
    pub id: String,
    /// Its title as T3 shows it, without Heimdall's tag.
    pub title: String,
    pub model: Option<String>,
    pub state: State,
    /// When it started and when its state last changed (epoch seconds), where T3 says.
    pub started: Option<f64>,
    pub changed: Option<f64>,
}

/// An RFC 3339 time as epoch seconds.
pub fn epoch(v: &Value) -> Option<f64> {
    chrono::DateTime::parse_from_rfc3339(v.as_str()?).ok().map(|t| t.timestamp_millis() as f64 / 1000.0)
}

/// A native sub-agent's state from its `subagent` item's status.
pub fn item_state(status: &str) -> State {
    match status {
        "running" | "inProgress" | "in_progress" | "started" | "pending" | "queued" => State::Working,
        "completed" | "done" | "succeeded" => State::Finished,
        "failed" | "error" | "rolled_back" => State::Failed,
        "interrupted" | "cancelled" | "canceled" | "declined" | "stopped" | "killed" => State::Stopped,
        _ => State::Unknown,
    }
}

/// A sub-agent thread's state from its `t3_thread_list` entry. No clock: a thread idle and not settled is `unknown`
/// however recently it changed (the old four-minute rule called 75 running helpers finished in one week).
pub fn thread_state(k: &Value) -> State {
    let status = k["status"].as_str().unwrap_or("");
    // A live request on a run under way is a question (T3 still says "running" while an approval waits).
    if ACTIVE.contains(&status) { return if t3::threads::live_requests(k) > 0 { State::Waiting } else { State::Working } }
    match status {
        // Its turn ended while its own sub-agents or background work run: working, not asking (bug note 2026-11-21T20-08-01).
        "waiting" if t3::threads::waits_on_own_work(k) => State::Working,
        "waiting" => State::Waiting,
        "completed" => State::Finished,
        "failed" | "rolled_back" => State::Failed,
        "interrupted" | "cancelled" | "canceled" => State::Stopped,
        "idle" | "" if k["settled"].as_bool() == Some(true) => State::Finished,
        _ => State::Unknown,
    }
}

fn title_of(v: &Value) -> String {
    super::digest::without_tag(v["title"].as_str().unwrap_or("sub-agent")).trim().to_owned()
}

fn model_of(v: &Value) -> Option<String> {
    v["model"].as_str().map(str::trim).filter(|m| !m.is_empty()).map(str::to_owned)
}

/// One helper from each source, before they are merged: (title, model, state, started, changed).
type Raw = (String, Option<String>, State, Option<f64>, Option<f64>);

fn from_item(it: &Value) -> Raw {
    let started = epoch(&it["startedAt"]).or_else(|| epoch(&it["createdAt"])).or_else(|| epoch(&it["seenAt"]));
    (title_of(it), model_of(it), item_state(it["status"].as_str().unwrap_or("")), started, epoch(&it["updatedAt"]))
}

fn from_thread(k: &Value) -> Raw {
    (title_of(k), model_of(k), thread_state(k), epoch(&k["createdAt"]), epoch(&k["updatedAt"]))
}

/// The two words for one helper, merged: a question wins; a word that says nothing (`unknown`) gives way; between a
/// working and an ended word, the newer change wins; otherwise the item's (it is re-read by id every pass).
fn merge(item: &Raw, thread: &Raw) -> Raw {
    let state = match (item.2, thread.2) {
        (_, State::Waiting) => State::Waiting,
        (State::Unknown, t) => t,
        (i, State::Unknown) => i,
        (i, t) if i.open() != t.open() => {
            if thread.4.unwrap_or(f64::MIN) > item.4.unwrap_or(f64::MIN) { t } else { i }
        }
        (i, _) => i,
    };
    let changed = match (item.4, thread.4) { (Some(a), Some(b)) => Some(a.max(b)), (a, b) => a.or(b) };
    (item.0.clone(), item.1.clone().or_else(|| thread.1.clone()), state, item.3.or(thread.3), changed)
}

/// Every helper of a job: its native sub-agents' `subagent` items (latest copies) and its sub-agent threads, one each,
/// in the order they started, with `replaced` read from the starts that followed a stop.
pub fn read(items: &[Value], threads: &[Value]) -> Vec<Helper> {
    let mut raws: Vec<Raw> = items.iter().filter(|it| it["type"].as_str().is_none_or(|t| t == "subagent")).map(from_item).collect();
    // A native sub-agent's own thread names the same helper: one-to-one by title, in start order.
    let mut taken = vec![false; raws.len()];
    for k in threads {
        let t = from_thread(k);
        let twin = (0..raws.len()).filter(|&i| !taken[i] && raws[i].0.eq_ignore_ascii_case(&t.0))
            .min_by(|&a, &b| {
                let d = |i: usize| match (raws[i].3, t.3) { (Some(x), Some(y)) => (x - y).abs(), _ => f64::MAX };
                d(a).total_cmp(&d(b))
            });
        match twin {
            Some(i) => { taken[i] = true; raws[i] = merge(&raws[i], &t) }
            // A helper only the list names: no item can be its twin.
            None => { raws.push(t); taken.push(true) }
        }
    }
    raws.sort_by(|a, b| match (a.3, b.3) {
        (Some(x), Some(y)) => x.total_cmp(&y),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }.then_with(|| a.0.cmp(&b.0)));
    let mut out: Vec<Helper> = raws.into_iter().enumerate().map(|(n, (title, model, state, started, changed))| Helper {
        id: letter_id(n), title, model, state, started, changed,
    }).collect();
    mark_replaced(&mut out);
    out
}

/// The `n`th helper's id: `a` … `z`, then `ba`, `bb`, … (base 26 in letters).
pub fn letter_id(n: usize) -> String {
    let mut n = n;
    let mut out = vec![(b'a' + (n % 26) as u8) as char];
    n /= 26;
    while n > 0 { out.push((b'a' + (n % 26) as u8) as char); n /= 26; }
    out.into_iter().rev().collect()
}

/// A stopped helper whose stop was followed within `REPLACED_WITHIN_S` by another helper's start is `replaced`.
pub fn mark_replaced(hs: &mut [Helper]) {
    let starts: Vec<(usize, f64)> = hs.iter().enumerate().filter_map(|(i, h)| h.started.map(|s| (i, s))).collect();
    for i in 0..hs.len() {
        if hs[i].state != State::Stopped { continue }
        let (Some(begun), Some(stop)) = (hs[i].started, hs[i].changed.or(hs[i].started)) else { continue };
        if starts.iter().any(|&(j, s)| j != i && s > begun && (s - stop).abs() <= REPLACED_WITHIN_S) { hs[i].state = State::Replaced }
    }
}

/// Helpers named only by title (no record of either kind): the open ones `working`, the rest `unknown` (they closed,
/// but nothing says how).
pub fn from_names(open: &[String], names: &[String]) -> Vec<Helper> {
    names.iter().enumerate().map(|(n, t)| Helper {
        id: letter_id(n), title: t.clone(), model: None,
        state: if open.contains(t) { State::Working } else { State::Unknown }, started: None, changed: None,
    }).collect()
}

/// How many helpers are in each state, computed here so no model counts them (only the states there are), and the
/// total.
pub fn counts(hs: &[Helper]) -> Value {
    let mut m = Map::new();
    for s in State::ALL {
        let n = hs.iter().filter(|h| h.state == s).count();
        if n > 0 { m.insert(s.word().into(), json!(n)); }
    }
    if !hs.is_empty() { m.insert("total".into(), json!(hs.len())); }
    Value::Object(m)
}

/// The helpers at work now (their titles), for the stage reducer's Sub-agents stage.
pub fn open_titles(hs: &[Helper]) -> Vec<String> {
    hs.iter().filter(|h| h.state.open()).map(|h| h.title.clone()).collect()
}

/// The order the band and the island writer list them: at work first (by start), then unknown, then the ended ones,
/// newest change first.
pub fn ordered(hs: &[Helper]) -> Vec<&Helper> {
    let rank = |h: &Helper| if h.state.open() { 0 } else if h.state == State::Unknown { 1 } else { 2 };
    let mut v: Vec<&Helper> = hs.iter().collect();
    v.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| {
        if rank(a) == 2 { b.changed.unwrap_or(0.0).total_cmp(&a.changed.unwrap_or(0.0)) }
        else { a.started.unwrap_or(0.0).total_cmp(&b.started.unwrap_or(0.0)) }
    }));
    v
}

/// The band's helper rows at `now`: shown while a helper works, waits or is unknown, or one ended within `linger`
/// seconds; at most `BAND_ROWS`. `names`: the island writer's short names by helper id (`[{"id", "title"}]`); a row
/// without one takes code's short name. The mark is always code's.
pub fn band_rows(hs: &[Helper], now: f64, linger: f64, names: Option<&Value>) -> Vec<Value> {
    let live = hs.iter().any(|h| !h.state.ended());
    let fresh = hs.iter().any(|h| h.state.ended() && h.changed.is_some_and(|c| now - c < linger));
    if !live && !fresh { return Vec::new() }
    let named = |id: &str| names.and_then(Value::as_array).into_iter().flatten()
        .find(|n| n["id"].as_str() == Some(id))
        .and_then(|n| n["title"].as_str()).map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned);
    ordered(hs).into_iter().take(BAND_ROWS)
        .map(|h| json!({"id": h.id, "title": named(&h.id).unwrap_or_else(|| super::stages::helper_name(&h.title)), "state": h.state.mark()}))
        .collect()
}

/// Each helper as the island writer reads it: id, name, state word, model when given, and minutes since its state last
/// changed. Every helper, no cap.
pub fn for_writer(hs: &[Helper], now: f64) -> Vec<Value> {
    ordered(hs).into_iter().map(|h| {
        let mut v = json!({"id": h.id, "name": h.title, "state": h.state.word()});
        if let Some(m) = &h.model { v["model"] = json!(m) }
        if let Some(c) = h.changed { v["min_ago"] = json!(((now - c) / 60.0).round().max(0.0)) }
        v
    }).collect()
}

/// A short key of every helper's state, for the island writer's wake (any change of a state is news).
pub fn key(hs: &[Helper]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for x in hs { (&x.title, x.state).hash(&mut h) }
    h.finish()
}

#[cfg(test)]
#[path = "helpers_tests.rs"]
mod tests;
