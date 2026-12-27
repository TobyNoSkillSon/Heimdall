//! The Goals file and the shadow's ops (plan, 31 Oct; reworked 15 Nov). `islands/goals.json` (preset "todo", list
//! "goals"): `goals`, each a direction Toby pointed at in his own words: its name, `about` (one line of what it is) and
//! `now` (at most one line of where it stands); `items`, the asks (what needs Toby now: the To do item shape plus
//! `goal`). Toby, 15 Nov 20:52: "I don't think goals should be growing all the time. I feel like I just point at the
//! goal and we just try to do it. You shouldn't be adding stuff by yourself or proposing me something." So the shadow
//! never adds, proposes or finishes a goal and never writes a step: it moves a goal's `now` line, records finished work
//! and Toby's decisions in Settled, and pauses a goal on his words. Old goals keep their `tasks` (the step history)
//! in the file, never drawn and never deleted. The model answers with ops, not the whole list (output was the plan refresher's main cost), and
//! every op quotes the words in the new lines that justify it: code drops an op whose quote is not there, so nothing
//! is invented. Hard caps live here, not in the prompt: at most `MAX_ACTIVE` active goals, titles `TITLE_CHARS`, the
//! now line `NOW_CHARS`. Toby's ticks and unknown keys survive; an ask he answered by
//! a click (chosen or done) leaves.

use crate::islands::files::{read_object, write_atomic, Root};
use anyhow::{Context, Result};
use serde_json::{json, Map, Value};

pub const ID: &str = "goals";
pub const TITLE: &str = "Goals";
pub const ICON: &str = "flag";
pub const MAX_ACTIVE: usize = 6;
pub const TITLE_CHARS: usize = 40;
pub const NOW_CHARS: usize = 60;
/// Ops one answer may carry (more are dropped, logged).
pub const MAX_OPS: usize = 12;
/// A quote shorter than this (normalised) proves nothing.
pub const QUOTE_MIN: usize = 4;
/// An op that takes something away (an ask answered or dropped, a goal finished or paused, a task dropped) needs a
/// quote of at least this many words and characters (review 31 Oct: "ok" and "done" were enough to clear an ask).
pub const REMOVE_WORDS: usize = 3;
pub const REMOVE_CHARS: usize = 15;
/// Toby's own answer may be short ("Yeah, of course."): an `answered` quoted from his words needs this many words and
/// characters (climb v3, 31 Oct: the 15-character rule refused his plain yes to two approvals, so they stayed open).
pub const ANSWER_WORDS: usize = 2;
pub const ANSWER_CHARS: usize = 6;
/// A goal's `about`, at most: one line saying what work serves it (the model reads it; the pill does not draw it).
pub const ABOUT_CHARS: usize = 140;
/// Marks an ask the shadow raised (`by`): only those may be dropped on the evidence of anything but Toby's words.
pub const BY: &str = "goals";
/// What an ask asks of Toby (`kind`), drawn as its row's symbol: the To do kinds.
pub const KINDS: [&str; 9] = ["approve", "test", "pick", "send", "decide", "review", "write", "fix", "answer"];
/// Every op code knows. `ask` is refused: Toby, 1 Nov 12:48, "clear these orange goals and remember I didn't want them":
/// Goals hold the big goals only; what needs him comes as a card when it is needed, never raised by the shadow.
/// `add_goal`, `finish_goal` and `drop_task` are refused since 15 Nov: goals come from his words only, and no step is
/// written.
#[cfg(test)]
pub const OPS: [&str; 9] = ["add_goal", "progress", "decided", "finish_goal", "pause_goal", "ask", "answered", "drop_task", "drop_ask"];
/// The ops the model may write (the schema's enum).
/// Asks are answered or dropped through the answer's `checked` list, never by an op of the model's own.
pub const MODEL_OPS: [&str; 3] = ["progress", "decided", "pause_goal"];
/// Why the ops that grew Goals are refused (Toby, 15 Nov 20:52).
pub const NO_GROWTH: &str = "Goals grow only from the user's own words (plan_edit add): the job adds, proposes and finishes no goal and writes no step";
pub const TASK_STATES: [&str; 3] = ["done", "now", "next"];

/// A seed goal: id, title, SF Symbol, what work serves it.
pub type Seed = (&'static str, &'static str, &'static str, &'static str);
/// The public edition never carries the personal seed data. Live lists start empty in every edition.
#[cfg(feature = "public")]
pub const SEED: [Seed; 0] = [];
/// The four seed goals of the goals lab's `--seed default` (a live first run starts empty since 15 Nov): id, title, SF
/// Symbol, what work serves it.
#[cfg(not(feature = "public"))]
pub const SEED: [Seed; 4] = [
    ("g-job", "Get a job", "briefcase", "CV, job search, applications, interviews."),
    ("g-arsenal", "Ship Arsenal", "shippingbox", "Arsenal, the Mac app that runs on-device AI models: its models, tests, MCP tools, site and release."),
    ("g-heimdall-public", "Ship Heimdall publicly", "eye", "Heimdall's public release (editions, licences, privacy, signing, updater, installer, setup wizard, first run, website and opening film) and product work on Heimdall, Vella and their parts that ships with it (menus, islands, relay, voice features, fixes)."),
    ("g-jarvis", "Make Jarvis efficient", "waveform", "The Jarvis voice (Drama 3) cheaper and faster: power, memory, latency, a Rust/MLX/Metal Drama engine, a tiny Jarvis voice trained to replace it (Kokoro or similar)."),
];

/// One op as the model wrote it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Op {
    pub op: String,
    pub goal: String,
    pub task: String,
    pub title: String,
    pub state: String,
    pub now: String,
    pub kind: String,
    pub detail: String,
    pub ask: String,
    pub icon: String,
    pub about: String,
    pub quote: String,
}

impl Op {
    pub fn from_value(v: &Value) -> Op {
        let s = |k: &str| v[k].as_str().unwrap_or("").trim().to_owned();
        Op { op: s("op"), goal: s("goal"), task: s("task"), title: s("title"), state: s("state"), now: s("now"), kind: s("kind"),
             detail: s("detail"), ask: s("ask"), icon: s("icon"), about: s("about"), quote: s("quote") }
    }
    #[cfg_attr(not(test), allow(dead_code))] // goals-lab (goals/lab.rs) reads it
    pub fn to_value(&self) -> Value {
        json!({"op": self.op, "goal": self.goal, "task": self.task, "title": self.title, "state": self.state, "now": self.now,
               "kind": self.kind, "detail": self.detail, "ask": self.ask, "icon": self.icon, "about": self.about, "quote": self.quote})
    }
}

/// The answer's ops; an answer that is not `{"ops": [...]}` is an error (nothing is applied). A fence or prose
/// around the JSON is cut away.
pub fn parse(answer: &str) -> Result<Vec<Op>> {
    let v = parse_value(answer)?;
    let ops = v.get("ops").and_then(Value::as_array).context("no ops array")?;
    Ok(ops.iter().filter(|o| o.is_object()).map(Op::from_value).collect())
}

/// The answer's JSON object (a fence or prose around it dropped).
pub fn parse_value(answer: &str) -> Result<Value> {
    let t = answer.trim();
    let t = match (t.find('{'), t.rfind('}')) { (Some(a), Some(b)) if a < b => &t[a..=b], _ => t };
    serde_json::from_str(t).context("not JSON")
}

/// Lower case, letters and digits only, one space between words: quotes match whatever the case, spacing and
/// punctuation (a model drops a comma, curls a quote, joins two lines).
pub fn normalise(t: &str) -> String {
    let mapped: String = t.chars().flat_map(char::to_lowercase).map(|c| if c.is_alphanumeric() { c } else { ' ' }).collect();
    mapped.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The quote is in the new lines (normalised; at least `QUOTE_MIN` characters).
pub fn quoted(quote: &str, lines: &str) -> bool {
    let q = normalise(quote);
    q.chars().count() >= QUOTE_MIN && normalise(lines).contains(&q)
}

/// What a turn's ops are checked against: all its new lines, and the part that is Toby's own (his words, and notices
/// of his clicks: "Toby chose …", "Toby ticked …").
/// `times`: each line's text and when it was written (epoch s), so a quote dates what it shows. `removed`: what Toby
/// removed from Settled (`{title, quote}`): no task is made of it either.
#[derive(Clone, Debug, Default)]
/// `recorded`: proposal titles archived or declined before (`islands::proposals::recorded`): never proposed again.
pub struct Evidence { pub all: String, pub toby: String, pub times: Vec<(String, i64)>, pub removed: Vec<Value>, pub recorded: Vec<String> }

impl Evidence {
    /// Plain text: everything is the lines, and Toby's (tests, callers without kinds); no times.
    #[cfg(test)]
    pub fn text(t: &str) -> Evidence { Evidence { all: t.into(), toby: t.into(), ..Evidence::default() } }
}

/// An op that takes something away.
fn removes(op: &str) -> bool { matches!(op, "answered" | "drop_ask" | "finish_goal" | "pause_goal" | "drop_task") }

/// A quote strong enough to take something away: `REMOVE_WORDS` words and `REMOVE_CHARS` characters, or, for an ask
/// answered in Toby's own words, `ANSWER_WORDS` and `ANSWER_CHARS`.
fn strong(op: &Op, lines: &Evidence) -> bool {
    let q = normalise(&op.quote);
    let (words, chars) = if op.op == "answered" && quoted(&op.quote, &lines.toby) { (ANSWER_WORDS, ANSWER_CHARS) } else { (REMOVE_WORDS, REMOVE_CHARS) };
    q.split(' ').count() >= words && q.chars().count() >= chars
}

/// One line of at most `n` characters, cut at a word with an ellipsis when long.
pub fn cap(s: &str, n: usize) -> String {
    let t = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() <= n { return t }
    let cut: String = t.chars().take(n - 1).collect();
    let cut = match cut.rfind(' ') { Some(i) if i > n / 2 => cut[..i].trim_end_matches([',', ';', ':', '-']).to_owned(), _ => cut };
    format!("{cut}\u{2026}")
}

/// An SF Symbol name the app can draw (`islands::icon`'s symbol rule), else none.
pub fn symbol(s: &str) -> Option<String> {
    let t = s.trim();
    let ok = !t.is_empty() && t.len() <= 64 && t.split('.').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()));
    ok.then(|| t.to_owned())
}


/// A stable id from a title: `<prefix>-` and 8 hex of its FNV-1a hash.
fn title_id(prefix: &str, title: &str) -> String {
    let mut h: u32 = 0x811c_9dc5;
    for b in normalise(title).bytes() { h = (h ^ b as u32).wrapping_mul(0x0100_0193) }
    format!("{prefix}-{h:08x}")
}

fn s<'a>(o: &'a Map<String, Value>, k: &str) -> &'a str { o.get(k).and_then(Value::as_str).unwrap_or("") }

fn arr<'a>(o: &'a mut Map<String, Value>, k: &str) -> &'a mut Vec<Value> {
    if !o.get(k).is_some_and(Value::is_array) { o.insert(k.into(), json!([])); }
    o.get_mut(k).and_then(Value::as_array_mut).unwrap()
}

/// A goal's state as the app reads it (`active` when missing).
pub fn goal_state(g: &Map<String, Value>) -> &str {
    match s(g, "state") { "done" => "done", "paused" => "paused", _ => "active" }
}

// ---- goals: finish on Toby's yes, ongoing goals (bug note 2026-11-06T11-42-43) ----

/// An open-ended goal (`ongoing: true`, or `kind: "ongoing"`): it has no end state, so it is never finished or asked
/// about, and the islands app draws it with a loop in place of the completion ring.
pub fn ongoing(g: &Map<String, Value>) -> bool {
    g.get("ongoing").and_then(Value::as_bool) == Some(true) || s(g, "kind") == "ongoing"
}

/// A new goal from Toby's own words (`plan_edit` add with his quote; 15 Nov: "I just point at the goal"): active at
/// once, its name, `about` and icon, `yes` his quote. Refused: no name, a goal of that name already active or paused,
/// a 7th active goal. Returns its id.
#[allow(clippy::too_many_arguments)]
pub fn add_goal(file: &mut Map<String, Value>, title: &str, about: &str, icon: &str, ongoing: bool, quote: &str, now: i64) -> std::result::Result<String, String> {
    let title = cap(title, TITLE_CHARS * 2);
    if title.is_empty() { return Err("a goal needs a name".into()) }
    if quote.trim().is_empty() { return Err("a goal is added from the user's own words: quote them".into()) }
    let key = normalise(&title);
    if arr(file, "goals").iter().filter_map(Value::as_object).any(|g| goal_state(g) != "done" && normalise(s(g, "title")) == key) {
        return Err(format!("'{title}' is in Goals already"));
    }
    if active(file) >= MAX_ACTIVE { return Err(format!("{MAX_ACTIVE} active goals already: finish or pause one first")) }
    let id = unique_goal_id(file, &title);
    let mut g = json!({"id": id, "title": title, "icon": symbol(icon).unwrap_or_else(|| ICON.into()), "about": cap(about, ABOUT_CHARS),
                       "state": "active", "now": "", "moved": now, "tasks": [], "expanded": false,
                       "yes": {"by": "voice", "at": now, "quote": cap(quote, 200)}});
    if ongoing { g["ongoing"] = json!(true) }
    arr(file, "goals").push(g);
    Ok(id)
}

/// `g-` and a slug of the title, made unique among the goals.
fn unique_goal_id(o: &Map<String, Value>, title: &str) -> String {
    let slug: String = title.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let mut slug = slug.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    slug.truncate(32);
    let base = format!("g-{}", slug.trim_end_matches('-'));
    let taken = |id: &str| o.get("goals").and_then(Value::as_array).into_iter().flatten().any(|g| g["id"] == id);
    std::iter::once(base.clone()).chain((2..).map(|n| format!("{base}-{n}"))).find(|c| !taken(c)).unwrap()
}

/// A goal finished on Toby's yes (`yes`: how he gave it): state done, `finished` and `moved` stamped. Returns its title.
pub fn finish(g: &mut Map<String, Value>, yes: Value, now: i64) -> std::result::Result<String, String> {
    if goal_state(g) == "done" { return Err("that goal is finished already".into()) }
    if ongoing(g) { return Err("an ongoing goal has no end: it is paused or given an end first (ongoing false)".into()) }
    g.insert("state".into(), json!("done"));
    g.insert("finished".into(), json!(now));
    g.insert("finish_yes".into(), yes);
    g.insert("moved".into(), json!(now));
    Ok(s(g, "title").to_owned())
}

// ---- end goals: finish on Toby's yes, ongoing goals ----

/// What a new Goals island starts as (docked left first, where To do was).
pub fn fresh() -> Map<String, Value> {
    json!({"id": ID, "preset": "todo", "list": ID, "title": TITLE, "icon": ICON, "side": "left", "order": 0, "items": [], "goals": []})
        .as_object().unwrap().clone()
}

/// The asks Toby has answered by a click: ticked done, or a choice made (`chosen`, not "later": that one still waits).
fn answered_by_click(o: &Map<String, Value>) -> bool {
    o.get("done").and_then(Value::as_bool) == Some(true) || o.get("chosen").and_then(Value::as_str).is_some_and(|c| !c.is_empty() && c != "later")
}

/// Asks Toby answered by a click leave; returns their titles.
pub fn settle_answered(file: &mut Map<String, Value>) -> Vec<String> {
    let items = arr(file, "items");
    let mut gone = Vec::new();
    items.retain(|v| match v.as_object() {
        Some(o) if answered_by_click(o) => { gone.push(s(o, "title").to_owned()); false }
        _ => true,
    });
    gone
}

/// The result of one op: kept or dropped, and why (the lab's `ops` and the live log).
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome { pub op: Op, pub kept: bool, pub reason: String }

impl Outcome {
    #[cfg_attr(not(test), allow(dead_code))] // goals-lab (goals/lab.rs) reads it
    pub fn to_value(&self) -> Value {
        let mut v = self.op.to_value();
        v["kept"] = json!(self.kept);
        v["reason"] = json!(self.reason);
        v
    }
}

/// Applies `ops` to the Goals file in memory, each checked against the file as it is then and against `lines` (the
/// new stream lines: every quote must be in them). `now` is epoch seconds (`moved`, a task's `at`, an ask's `asked`).
pub fn apply(file: &mut Map<String, Value>, ops: &[Op], lines: &Evidence, now: i64) -> Vec<Outcome> {
    let mut out = Vec::new();
    for (n, op) in ops.iter().enumerate() {
        let r = if n >= MAX_OPS { Err(format!("over {MAX_OPS} ops in one answer")) }
            else if !quoted(&op.quote, &lines.all) { Err(if op.quote.trim().is_empty() { "no quote".into() } else { "quote not in the new lines".into() }) }
            else if removes(&op.op) && !strong(op, lines) { Err(format!("a quote of {REMOVE_WORDS} words takes something away")) }
            else if let Some(e) = needs_toby(file, op, &lines.toby) { Err(e) }
            // Removed stays removed: a new task Toby removed from Settled, however it is worded (Goals' own `removed`
            // holds asks: it keeps asks out, never work; review 2 Nov).
            else if op.op == "progress" && op.task.is_empty()
                && crate::goals::settled::removed_in(&lines.removed, &op.title, &op.quote, now) {
                Err("Toby removed it".into())
            }
            // When it happened: the time of the line its quote comes from (a turn may carry an hour of lines).
            else { apply_one(file, op, lines, crate::goals::settled::when(&op.quote, lines).unwrap_or(now).min(now)) };
        out.push(match r {
            Ok(reason) => Outcome { op: op.clone(), kept: true, reason },
            Err(reason) => Outcome { op: op.clone(), kept: false, reason },
        });
    }
    out
}

/// An ask is answered on Toby's word (or a notice of his click); one the shadow did not raise (Scheduled, `plan_edit`,
/// To do's) is dropped only on his word too.
fn needs_toby(file: &Map<String, Value>, op: &Op, toby: &str) -> Option<String> {
    let own = || file.get("items").and_then(Value::as_array).into_iter().flatten().any(|i| i["id"] == op.ask.as_str() && i["by"] == BY);
    match op.op.as_str() {
        "answered" if !quoted(&op.quote, toby) => Some("an answer is Toby's: quote their words or their click".into()),
        "decided" if !quoted(&op.quote, toby) => Some("a decision is Toby's: quote their words or their click".into()),
        "drop_ask" if !quoted(&op.quote, toby) && !own() => Some("an ask the shadow did not raise leaves on Toby's word".into()),
        _ => None,
    }
}

fn find_goal<'a>(file: &'a mut Map<String, Value>, id: &str) -> Option<&'a mut Map<String, Value>> {
    arr(file, "goals").iter_mut().filter_map(Value::as_object_mut).find(|g| s(g, "id") == id)
}

/// An old step's title under a goal (its history), by id.
pub fn task_title(g: &Map<String, Value>, task: &str) -> Option<String> {
    if task.is_empty() { return None }
    g.get("tasks").and_then(Value::as_array).into_iter().flatten().find(|t| t["id"] == task).and_then(|t| t["title"].as_str()).map(str::to_owned)
}

fn active(file: &mut Map<String, Value>) -> usize {
    arr(file, "goals").iter().filter_map(Value::as_object).filter(|g| goal_state(g) == "active").count()
}

fn apply_one(file: &mut Map<String, Value>, op: &Op, lines: &Evidence, now: i64) -> std::result::Result<String, String> {
    let goal_known = |file: &mut Map<String, Value>| -> std::result::Result<(), String> {
        if op.goal.is_empty() { return Err("no goal".into()) }
        if find_goal(file, &op.goal).is_none() { return Err(format!("unknown goal {}", op.goal)) }
        Ok(())
    };
    match op.op.as_str() {
        "add_goal" | "finish_goal" | "drop_task" => Err(NO_GROWTH.into()),
        "progress" => {
            // Where a goal stands, one line; finished work goes to Settled (`settled::entries`). No task is written
            // (15 Nov: "a task finishing adds no step"), so nothing under the goal grows.
            goal_known(file)?;
            let state = op.state.as_str();
            if !TASK_STATES.contains(&state) { return Err(format!("task state {state:?} is not done, now or next")) }
            let g = find_goal(file, &op.goal).unwrap();
            if goal_state(g) == "done" { return Err("goal finished".into()) }
            let line = cap(&op.now, NOW_CHARS);
            if state == "done" && op.title.trim().is_empty() && task_title(g, &op.task).is_none() { return Err("finished work needs a title".into()) }
            if state != "done" && line.is_empty() { return Err("nothing to show: no now line".into()) }
            if state != "done" && goal_state(g) == "paused" { return Err("goal paused".into()) }
            if !line.is_empty() && goal_state(g) == "active" {
                g.insert("now".into(), json!(line));
                g.insert("moved".into(), json!(now));
            }
            Ok(if state == "done" { "done".into() } else { "now line".into() })
        }
        "pause_goal" => {
            // His goal: paused on his words only.
            if !quoted(&op.quote, &lines.toby) { return Err("a goal is paused on the user's words: quote them".into()) }
            goal_known(file)?;
            let g = find_goal(file, &op.goal).unwrap();
            if goal_state(g) != "active" { return Err(format!("goal is {}", goal_state(g))) }
            g.insert("state".into(), json!("paused"));
            Ok("paused".into())
        }
        "decided" => {
            goal_known(file)?;
            if cap(&op.title, TITLE_CHARS).is_empty() { return Err("no title".into()) }
            Ok("decided".into())
        }
        "ask" => Err("asks are not the shadow's: what needs Toby comes as a card (Toby, 1 Nov)".into()),
        "answered" | "drop_ask" => {
            if op.ask.is_empty() { return Err("no ask".into()) }
            let items = arr(file, "items");
            let before = items.len();
            items.retain(|i| i["id"] != op.ask.as_str());
            if items.len() == before { return Err(format!("unknown ask {:?}", op.ask)) }
            Ok("removed".into())
        }
        other => Err(format!("unknown op {other:?}")),
    }
}

/// Settles answered asks and applies `ops` to `islands/goals.json` in one hold of the folder lock, against the file as
/// it is then (Toby's clicks since the call stand). Unknown keys survive; a missing file starts fresh. Writes only
/// when something changed. Returns the outcomes and the file after.
pub fn apply_file(root: &Root, ops: &[Op], lines: &Evidence, now: i64) -> Result<(Vec<Outcome>, Map<String, Value>)> {
    root.locked(|| {
        let mut lines = lines.clone();
        if let Some(r) = current(root, crate::goals::settled::ID).and_then(|o| o.get("removed").and_then(Value::as_array).cloned()) { lines.removed.extend(r) }
        lines.recorded = crate::islands::proposals::recorded(root, ID);
        let lines = &lines;
        let mut file = current(root, ID).unwrap_or_else(fresh);
        let before = root.read(ID).unwrap_or_default();
        settle_answered(&mut file);
        let was = file.clone();
        let out = apply(&mut file, ops, lines, now);
        if file != before {
            file.insert("updated".into(), json!(now));
            write_list(root, ID, &file)?;
        }

        // Settled: each task newly done and each decision, dated by its line (one hold of the lock).
        let entries = crate::goals::settled::entries(&was, &file, &out, lines, now);
        for (e, why) in entries.iter().zip(crate::goals::settled::record_locked(root, &entries, now)?) {
            if why.is_empty() { eprintln!("Goals: settled {:?} ({}, {})", e.title, e.kind, e.goal) } else { eprintln!("Goals: not settled {:?}: {why}", e.title) }
        }
        Ok((out, file))
    })
}

/// Show goal summaries and open asks. Step history stays in the file.
pub fn compact(file: &Map<String, Value>) -> String {
    let mut out = String::new();
    for g in file.get("goals").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_object) {
        let mut head = format!("- {} · {} · {}{}", s(g, "id"), s(g, "title"), goal_state(g), if ongoing(g) { " · ongoing (no end)" } else { "" });
        if !s(g, "about").is_empty() { head.push_str(&format!(" · about: {}", s(g, "about"))) }
        if !s(g, "now").is_empty() { head.push_str(&format!(" · now: {}", s(g, "now"))) }
        out.push_str(&head);
        out.push('\n');
    }
    if out.is_empty() { out.push_str("Goals: none\n") }
    let asks: Vec<String> = file.get("items").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_object)
        .map(|i| {
            let mut l = format!("- {} · {}", s(i, "id"), s(i, "title"));
            for k in ["kind", "goal", "detail"] { if !s(i, k).is_empty() { l.push_str(&format!(" · {k}: {}", s(i, k))) } }
            l
        }).collect();
    out.push_str(if asks.is_empty() { "Asks: none\n" } else { "Asks:\n" });
    for a in asks { out.push_str(&a); out.push('\n'); }
    out
}

/// The copy of a plan list kept at its last write (`islands/.kept-<list>.json`, hidden from the helper): what a close
/// that arrives without the island falls back to (bug note 2026-10-31T15-57-16, `islands::plan::keep_closed`).
pub fn kept_file(root: &Root, list: &str) -> std::path::PathBuf { root.islands().join(format!(".kept-{list}.json")) }
pub fn kept(root: &Root, list: &str) -> Option<Map<String, Value>> { read_object(&kept_file(root, list)) }
/// Where a closed plan list's content waits for `islands::plan::reopen_closed` (`.closed-<list>.json`).
pub fn closed_file(root: &Root, list: &str) -> std::path::PathBuf { root.islands().join(format!(".closed-{list}.json")) }

/// A plan list as a writer must start from (call holding the lock): the file; else, when Toby closed it and an app
/// deleted the file, the closed copy, still hidden (it stays closed, and `reopen_closed` brings it back with what was
/// written since); else the copy kept at its last write (a file that went away or no longer parses). `None`: the
/// list never existed. Review 31 Oct: a writer starting from a fresh list here overwrote both copies and lost Goals.
///
/// Goals: a file on disk that has no goals while a closed or kept copy has them (an app wrote a fresh list holding
/// only a due ask after the file went away) is merged: the copy's goals, the copy's asks and the disk's (the disk's win
/// on the same id), the disk's other keys; hidden when the copy was the closed one (review 31 Oct).
pub fn current(root: &Root, list: &str) -> Option<Map<String, Value>> {
    let disk = root.read(list);
    let closed = read_object(&closed_file(root, list)).map(|mut o| { o.insert("hidden".into(), json!(true)); o });
    if list != ID { return disk.or(closed).or_else(|| kept(root, list)) }
    if disk.as_ref().is_some_and(has_goals) { return disk }
    let copy = closed.clone().filter(has_goals).or_else(|| kept(root, list).filter(has_goals));
    match (disk, copy) {
        (Some(d), Some(c)) => {
            let mut out = d.clone();
            out.insert("goals".into(), c["goals"].clone());
            let mut items: Vec<Value> = c.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
            for i in d.get("items").and_then(Value::as_array).into_iter().flatten() {
                match items.iter_mut().find(|x| x.get("id").is_some() && x["id"] == i["id"]) { Some(x) => *x = i.clone(), None => items.push(i.clone()) }
            }
            out.insert("items".into(), Value::Array(items));
            for k in ["seeded", "hidden"] { if let Some(v) = c.get(k) { out.entry(k).or_insert(v.clone()); } }
            Some(out)
        }
        (Some(d), None) => Some(d),
        (None, c) => c.or(closed).or_else(|| kept(root, list)),
    }
}

/// The file holds at least one goal.
pub fn has_goals(o: &Map<String, Value>) -> bool { o.get("goals").and_then(Value::as_array).is_some_and(|g| !g.is_empty()) }

/// A plan list written, and its kept copy (call holding the folder lock).
pub fn write_list(root: &Root, list: &str, o: &Map<String, Value>) -> Result<()> {
    write_atomic(&root.file(list), &Value::Object(o.clone()))?;
    write_atomic(&kept_file(root, list), &Value::Object(o.clone()))
}
