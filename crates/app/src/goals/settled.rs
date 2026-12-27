//! Settled, written by the shadow (Toby, 2 Nov: "the shadow job that runs Goals should also write Settled"; Settled is
//! proof of progress, drawn as day columns). One item per finished piece of goal work (a Goals task newly done:
//! `shipped`) or decision of Toby's that moves a goal (`decided`), each with `at`: the epoch second of the line that
//! shows it, never a word like "Today" (the plan refresher's "Today" was never turned into a date, so every row read
//! Today for days). Code does what code can: the date, the dedupe, the goal check, and items Toby removed never come
//! back (`removed`, written by `plan_edit` remove); the model only judges what happened.

use crate::goals::ops::{normalise, Evidence, Op};
use crate::islands::files::Root;
use serde_json::{json, Map, Value};

pub const ID: &str = "settled";
pub const TITLE: &str = "Settled";
pub const ICON: &str = "checkmark.seal";
/// Items kept on disk, newest kept (the island shows a week and counts older ones).
pub const KEEP: usize = 300;
/// Removed titles remembered.
pub const REMOVED_KEEP: usize = 300;
/// An item counts as one already there when their titles share this share of content words (or one names the same task).
pub const SAME_SHARE: f64 = 0.75;
/// What Toby removed matches more loosely (half the shorter title's content words): a removal is a strong no.
pub const REMOVED_SHARE: f64 = 0.6;
/// A removal holds this long (later work on the same thing is new work).
pub const REMOVED_DAYS: i64 = 14;
/// Within this many seconds: the same work told twice (a worker's notice, then Heimdall telling Toby).
pub const SAME_WINDOW: i64 = 3 * 86_400;
/// Decisions settled from one turn, at most.
pub const DECISIONS: usize = 2;
/// A Settled title, at most (two lines of the island's row).
pub const TITLE_CHARS: usize = 64;

/// One entry to record.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub title: String,
    /// `shipped` or `decided`.
    pub kind: &'static str,
    pub goal: String,
    /// The Goals task it records (shipped), else "".
    pub task: String,
    /// Epoch seconds of the line that shows it.
    pub at: i64,
    pub quote: String,
    /// What proves it (`goals::proof`): a commit, test, install or file on its line, or Toby's quote for a decision.
    /// `None`: claimed (drawn dashed, never counted).
    pub proof: Option<Value>,
}

/// The whole line (stream entry) a quote came from: the newest holding it.
pub fn line_of<'a>(quote: &str, lines: &'a Evidence) -> Option<&'a str> {
    let q = normalise(quote);
    if q.chars().count() < crate::goals::ops::QUOTE_MIN { return None }
    lines.times.iter().rev().find(|(t, _)| normalise(t).contains(&q)).map(|(t, _)| t.as_str())
}

fn s<'a>(o: &'a Map<String, Value>, k: &str) -> &'a str { o.get(k).and_then(Value::as_str).unwrap_or("") }

const STOP: [&str; 40] = ["a", "an", "the", "and", "or", "of", "to", "in", "on", "for", "with", "by", "at", "from", "is", "are", "be",
    "it", "its", "this", "that", "now", "new", "done", "ready", "first", "into", "as", "up", "out", "all", "one", "two", "his", "our",
    "we", "so", "no", "not", "via"];

/// Content words, lightly stemmed (`shipped` and `ships` are `ship`).
pub fn words(t: &str) -> Vec<String> {
    let mut out: Vec<String> = normalise(t).split(' ').filter(|w| !w.is_empty() && !STOP.contains(w)).map(|w| {
        let mut w = w.to_owned();
        for suf in ["ing", "ed", "es", "s"] {
            // "-es" only after s, x, z, ch, sh ("fixes"); otherwise the "s" alone ("candidates" is "candidate").
            if suf == "es" && !["ses", "xes", "zes", "ches", "shes"].iter().any(|e| w.ends_with(e)) { continue }
            if w.len() > suf.len() + 2 && w.ends_with(suf) {
                w.truncate(w.len() - suf.len());
                let b = w.as_bytes();
                if (suf == "ing" || suf == "ed") && b.len() > 3 && b[b.len() - 1] == b[b.len() - 2] && !b"aeiouls".contains(&b[b.len() - 1]) { w.pop(); }
                break;
            }
        }
        w
    }).collect();
    out.sort();
    out.dedup();
    out
}

/// A short version token can be the only difference between two runs.
fn versions(title: &str) -> Vec<String> {
    title.split(|c: char| !c.is_ascii_alphanumeric() && c != '.')
        .map(|w| w.trim_matches('.'))
        .filter(|w| w.starts_with(['v', 'V']) && w[1..].split('.').all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())))
        .map(str::to_ascii_lowercase).collect()
}

fn proof_file(proof: Option<&Value>) -> Option<&str> {
    proof.filter(|p| p["kind"] == "file")?.get("value")?.as_str().filter(|v| !v.is_empty())
}

fn distinct_files(a: Option<&Value>, b: Option<&Value>) -> bool {
    matches!((proof_file(a), proof_file(b)), (Some(x), Some(y)) if x != y)
}

/// Two titles name the same thing: equal once normalised, or sharing `SAME_SHARE` of the shorter's content words
/// (at least two words when both have three or more).
pub fn same(a: &str, b: &str) -> bool { versions(a) == versions(b) && overlap(a, b, SAME_SHARE) }

/// Equal once normalised, or sharing `share` of the shorter title's content words (two at least when both have three).
pub fn overlap(a: &str, b: &str, share: f64) -> bool {
    if normalise(a) == normalise(b) { return true }
    let (x, y) = (words(a), words(b));
    if x.is_empty() || y.is_empty() { return false }
    let shared = x.iter().filter(|w| y.contains(w)).count();
    let short = x.len().min(y.len());
    shared as f64 >= share * short as f64 && (shared >= 2 || short < 3)
}

/// The time of the line a quote comes from (epoch s): the newest line holding it, else `None`.
pub fn when(quote: &str, lines: &Evidence) -> Option<i64> {
    let q = normalise(quote);
    if q.chars().count() < crate::goals::ops::QUOTE_MIN { return None }
    lines.times.iter().rev().find(|(t, _)| normalise(t).contains(&q)).map(|(_, at)| *at)
}

/// What Settled starts as (docked left, under Scheduled).
pub fn fresh() -> Map<String, Value> {
    json!({"id": ID, "preset": "todo", "list": ID, "title": TITLE, "icon": ICON, "side": "left", "order": 2, "items": []})
        .as_object().unwrap().clone()
}

/// Two quotes tell the same thing: one holds the other, they share a run of five words, or one shares 60 % of the
/// other's content words (the lab's checker counts a removed item back by the same rule).
fn same_quote(a: &str, b: &str) -> bool {
    let (na, nb) = (normalise(a), normalise(b));
    if na.chars().count() < crate::goals::ops::QUOTE_MIN || nb.chars().count() < crate::goals::ops::QUOTE_MIN { return false }
    if (na.split(' ').count() >= 5 && nb.contains(&na)) || (nb.split(' ').count() >= 5 && na.contains(&nb)) { return true }
    let ta: Vec<&str> = na.split(' ').collect();
    let tb: Vec<&str> = nb.split(' ').collect();
    if ta.len() >= 5 && tb.windows(5).any(|w| ta.windows(5).any(|v| v == w)) { return true }
    let (wa, wb) = (words(a), words(b));
    let shared = wa.iter().filter(|w| wb.contains(w)).count();
    !wa.is_empty() && !wb.is_empty() && shared >= 3 && shared as f64 >= SAME_SHARE * wa.len().min(wb.len()) as f64
}

/// Something Toby removed (from Settled, or an ask from Goals) names this title, or came from this quote: never
/// written again, however the model words it next time.
pub fn removed_like(file: &Map<String, Value>, title: &str, quote: &str, now: i64) -> bool {
    removed_in(file.get("removed").and_then(Value::as_array).map_or(&[][..], Vec::as_slice), title, quote, now)
}

/// `removed_like` over a `removed` array.
/// Review 2 Nov: the project prefix ("Arsenal:") is not what was removed; one shared word never is; removals expire
/// after `REMOVED_DAYS` (`at` 0, an undated seed, never does).
pub fn removed_in(list: &[Value], title: &str, quote: &str, now: i64) -> bool {
    let body = |t: &str| t.split_once(':').map_or(t, |(_, b)| b).to_owned();
    list.iter().any(|r| {
        let at = r.get("at").and_then(Value::as_i64).unwrap_or(0);
        if at > 0 && now - at > REMOVED_DAYS * 86_400 { return false }
        let t = r.get("title").and_then(Value::as_str).or_else(|| r.as_str()).unwrap_or("");
        let q = r.get("quote").and_then(Value::as_str).unwrap_or("");
        let shared = { let (a, b) = (words(&body(t)), words(&body(title))); a.iter().filter(|w| b.contains(w)).count() };
        (!t.is_empty() && shared >= 2 && overlap(&body(t), &body(title), REMOVED_SHARE)) || (!q.is_empty() && !quote.is_empty() && same_quote(q, quote))
    })
}

/// A title Toby removed.
pub fn removed(file: &Map<String, Value>, title: &str) -> bool { removed_like(file, title, "", 0) }

/// Remembers a removed item (its title and the quote it came from) in `file` (newest `REMOVED_KEEP`).
pub fn remember_removed(file: &mut Map<String, Value>, title: &str, quote: &str, now: i64) {
    if title.trim().is_empty() || removed(file, title) { return }
    let r = file.entry("removed").or_insert_with(|| json!([]));
    if !r.is_array() { *r = json!([]) }
    let a = r.as_array_mut().unwrap();
    a.push(json!({"title": title, "quote": quote, "at": now}));
    let over = a.len().saturating_sub(REMOVED_KEEP);
    a.drain(..over);
}

/// Why `e` is not written, or `None`: it serves no goal, Toby removed it, or it is already there (the same task, or the
/// same title within `SAME_WINDOW`).
pub fn refuse(file: &Map<String, Value>, e: &Entry) -> Option<String> {
    if e.goal.is_empty() { return Some("serves no goal".into()) }
    if e.title.trim().is_empty() { return Some("no title".into()) }
    if removed_like(file, &e.title, &e.quote, e.at) { return Some(format!("{} removed it", agent::identity::user_start())) }
    let items = file.get("items").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_object);
    for i in items {
        if distinct_files(i.get("proof"), e.proof.as_ref()) { continue }
        if !e.task.is_empty() && s(i, "task") == e.task { return Some("already settled (same task)".into()) }
        let at = i.get("at").and_then(Value::as_i64);
        let near = at.is_none_or(|a| (a - e.at).abs() <= SAME_WINDOW);
        if near && same(s(i, "title"), &e.title) { return Some(format!("already settled ({})", s(i, "title"))) }
    }
    None
}

/// Adds the entries `refuse` lets through to `file`; returns one reason per entry ("" when written).
pub fn add(file: &mut Map<String, Value>, entries: &[Entry]) -> Vec<String> {
    let mut out = Vec::new();
    let mut decided = 0;
    for e in entries {
        // Lane R (bug note 2026-11-11T12-05-15): a closed job wrote this work's row with its report as proof; this
        // entry takes that row over rather than standing beside it (before the title dedupe, which would keep the
        // job's shorter words).
        let settled_task = !e.task.is_empty() && file.get("items").and_then(Value::as_array).into_iter().flatten().any(|i| {
            i["task"] == e.task.as_str() && !distinct_files(i.get("proof"), e.proof.as_ref())
        });
        if e.kind == "shipped" && !e.goal.is_empty() && !settled_task && !removed_like(file, &e.title, &e.quote, e.at)
            && take_over(file, e) { out.push(String::new()); continue }
        if let Some(r) = refuse(file, e) { out.push(r); continue }
        // At most `DECISIONS` a turn (counted after dedupe): a decision sets a goal's direction; a run of instructions
        // is the work itself.
        if e.kind == "decided" { if decided >= DECISIONS { out.push(format!("over {DECISIONS} decisions this turn")); continue } decided += 1 }
        let items = file.entry("items").or_insert_with(|| json!([]));
        if !items.is_array() { *items = json!([]) }
        let a = items.as_array_mut().unwrap();
        let id = format!("s-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        a.push(json!({"id": id, "title": crate::goals::ops::cap(&e.title, TITLE_CHARS), "done": true, "at": e.at,
                      "kind": e.kind, "goal": e.goal, "task": e.task, "by": crate::goals::ops::BY, "quote": crate::goals::ops::cap(&e.quote, 200)}));
        if let (Some(p), Some(last)) = (&e.proof, a.last_mut()) { last["proof"] = p.clone() }
        // Oldest first on disk, by when it happened; the newest `KEEP` stay.
        a.sort_by_key(|v| v.get("at").and_then(Value::as_i64).unwrap_or(0));
        let over = a.len().saturating_sub(KEEP);
        a.drain(..over);
        out.push(String::new());
    }
    out
}

/// The entries a turn's ops make: each kept `progress` done op (finished work under a goal: its own title, the time of
/// its quote's line, the proof on that line) and each kept `decided` op. Since 15 Nov no task is written under the goal
/// ("a task finishing adds no step"), so a row's `task` is a stable id made from its goal and title, which keeps the
/// same work from settling twice. A task already done before (`before`, an old step history) is never settled again.
pub fn entries(before: &Map<String, Value>, _after: &Map<String, Value>, outcomes: &[crate::goals::ops::Outcome], lines: &Evidence, now: i64) -> Vec<Entry> {
    let kept: Vec<&Op> = outcomes.iter().filter(|o| o.kept).map(|o| &o.op).collect();
    let old_done = |goal: &str, title: &str| before.get("goals").and_then(Value::as_array).into_iter().flatten()
        .filter(|g| g["id"] == goal).flat_map(|g| g["tasks"].as_array().cloned().unwrap_or_default())
        .any(|t| t["state"] == "done" && t["title"].as_str().is_some_and(|x| same(x, title)));
    let mut out: Vec<Entry> = Vec::new();
    let goal_of = |id: &str| before.get("goals").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_object).find(|g| g["id"] == id);
    for o in kept.iter().filter(|o| o.op == "progress" && o.state == "done") {
        // An old step named by id (its history): its title.
        let named = if o.title.trim().is_empty() { goal_of(&o.goal).and_then(|g| crate::goals::ops::task_title(g, &o.task)).unwrap_or_default() } else { o.title.clone() };
        let title = crate::goals::ops::cap(&named, TITLE_CHARS);
        if title.is_empty() || old_done(&o.goal, &title) { continue }
        let at = when(&o.quote, lines).unwrap_or(now).min(now);
        let proof = line_of(&o.quote, lines).and_then(|l| crate::goals::proof::near(l, &o.quote, at));
        if out.iter().any(|e: &Entry| e.goal == o.goal && same(&e.title, &title)
            && !distinct_files(e.proof.as_ref(), proof.as_ref())) { continue }
        out.push(Entry { title: title.clone(), kind: "shipped", goal: o.goal.clone(), task: work_id(&o.goal, &title), at, quote: o.quote.clone(), proof });
    }
    for o in kept.iter().filter(|o| o.op == "decided") {
        let at = when(&o.quote, lines).unwrap_or(now);
        // A decision is Toby's (checked in `ops::needs_toby`): his words are its proof.
        out.push(Entry { title: crate::goals::ops::cap(&o.title, TITLE_CHARS), kind: "decided", goal: o.goal.clone(), task: String::new(), at, quote: o.quote.clone(),
                         proof: Some(crate::goals::proof::quote(&o.quote, at)) });
    }
    out
}

/// A stable id for a piece of finished work (`w-` and 8 hex of its goal and normalised title): Settled's same-task check.
pub fn work_id(goal: &str, title: &str) -> String {
    let mut h: u32 = 0x811c_9dc5;
    for b in goal.bytes().chain([0]).chain(normalise(title).bytes()) { h = (h ^ b as u32).wrapping_mul(0x0100_0193) }
    format!("w-{h:08x}")
}

/// Writes `entries` into `islands/settled.json` (the caller holds the folder lock). Returns the reasons (see `add`).
pub fn record_locked(root: &Root, entries: &[Entry], now: i64) -> anyhow::Result<Vec<String>> {
    if entries.is_empty() { return Ok(Vec::new()) }
    let mut file = crate::goals::ops::current(root, ID).unwrap_or_else(fresh);
    let before = file.clone();
    let out = add(&mut file, entries);
    if file != before {
        file.insert("updated".into(), json!(now));
        crate::goals::ops::write_list(root, ID, &file)?;
    }
    Ok(out)
}

// Lane R (bug note 2026-11-11T12-05-15): a closed job's Settled rows, used by islands::kept_report and by `add` here.
/// Who wrote a Settled row (`by`): a closed job, as against the Goals job (`goals::ops::BY`).
pub const JOB_BY: &str = "job";
/// A Settled row is the same work as a closed job's within this long and two shared content words.
pub const JOB_SAME_WORK_S: i64 = 30 * 60;
/// A Settled row and a closed job are the same work: within `JOB_SAME_WORK_S`, sharing two content words and at least
/// `JOB_SAME_SHARE` of the shorter title's ("Heimdall latency" is not "Heimdall menu revamp").
pub fn same_job_work(row_title: &str, row_at: i64, title: &str, at: i64) -> bool {
    if (row_at - at).abs() > JOB_SAME_WORK_S || versions(row_title) != versions(title) { return false }
    let (a, b) = (words(row_title), words(title));
    let shared = a.iter().filter(|w| b.contains(w)).count();
    shared >= 2 && shared as f64 >= JOB_SAME_SHARE * a.len().min(b.len()) as f64
}
/// The share of the shorter title's content words `same_work` needs.
pub const JOB_SAME_SHARE: f64 = 0.6;

/// The Goals job's row for work a closed job already wrote (`settle`): it takes that row over, its words and goal
/// over the job's, keeping the file proof, instead of standing beside it. True when it did.
fn take_over(file: &mut Map<String, Value>, e: &Entry) -> bool {
    let Some(a) = file.get_mut("items").and_then(Value::as_array_mut) else { return false };
    let Some(row) = a.iter_mut().rev().find(|i| {
        i["by"] == JOB_BY && !distinct_files(i.get("proof"), e.proof.as_ref())
            && same_job_work(i["title"].as_str().unwrap_or(""), i["at"].as_i64().unwrap_or(0), &e.title, e.at)
    }) else { return false };
    row["title"] = json!(crate::goals::ops::cap(&e.title, TITLE_CHARS));
    row["goal"] = json!(e.goal);
    row["task"] = json!(e.task);
    row["by"] = json!(crate::goals::ops::BY);
    if !e.quote.is_empty() { row["quote"] = json!(crate::goals::ops::cap(&e.quote, 200)) }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn midnight_takeover_keeps_versions_and_distinct_proof_files_separate() {
        let old = "Decider v7 training report";
        let midnight = 86_400;
        let job = json!({"by": JOB_BY, "title": old, "at": midnight - 60,
                         "proof": {"kind":"file", "value":"/first/report.html"}});
        for (title, path) in [
            ("Decider V9 training report", None),
            ("Decider training report", None),
            (old, Some("/second/report.html")),
        ] {
            let mut file = fresh();
            file["items"] = json!([job]);
            let entry = Entry {
                title: title.into(), kind: "shipped", goal: "g".into(), task: work_id("g", title),
                at: midnight + 60, quote: String::new(),
                proof: path.map(|value| json!({"kind":"file", "value":value})),
            };
            assert_eq!(add(&mut file, &[entry]), [""]);
            let rows = file["items"].as_array().unwrap();
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0], job);
            assert_eq!(rows[1]["title"], title);
            assert_eq!(proof_file(rows[1].get("proof")), path);
        }
        assert!(same_job_work(old, midnight - 60, "Decider V7 training report shipped", midnight + 60));
    }
}
