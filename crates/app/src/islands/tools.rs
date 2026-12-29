//! The agent's island tools on Heimdall's MCP server (night 1022): `islands_put`, `islands_view`, `islands_remove`,
//! `plan_edit` (Goals' asks, Scheduled, Settled). Shapes are checked by `agent::mcp_contract`; the words here, by `islands/docs/island-style.md` (the
//! same checks as `islands put`). Every result is one short line.

use super::files::{safe_id, write_atomic};
use super::plan;
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Map, Value};

pub fn now_s() -> f64 {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs_f64();
    (t * 10.0).round() / 10.0
}

/// Words, not separators: names1215, "Training · Jarvis & mmBERT" is three words (a token with no letter or digit, such
/// as `·`, `&` or `—`, is none).
fn words(s: &str) -> usize { s.split_whitespace().filter(|w| w.chars().any(char::is_alphanumeric)).count() }

/// The checkable half of island-style.md for what this call sets.
pub fn style_problem(id: &str, over: &Map<String, Value>, new: bool) -> Option<String> {
    let title = over.get("title").and_then(Value::as_str);
    if new && title.is_none_or(|t| t.trim().is_empty()) {
        return Some("a new island needs a title: 1-3 words naming the thing (\"Qwen-Image\", \"iPad sale\")".into());
    }
    if let Some(t) = title {
        let n = words(t);
        if !(1..=3).contains(&n) { return Some(format!("title is 1-3 words naming the thing; \"{t}\" has {n}")) }
        let norm = |s: &str| s.to_lowercase().replace(['_', ' '], "-");
        if t == t.to_lowercase() && norm(t) == norm(id) {
            return Some(format!("title names the thing for {}, not an id: \"{t}\"", super::user()));
        }
    }
    if let Some(s) = over.get("stage").and_then(Value::as_str) {
        if words(s) > 2 { return Some(format!("stage is one or two present-tense words (\"Downloading\", \"Final tests\"); \"{s}\" has {}", words(s))) }
    }
    if let Some(s) = over.get("summary").and_then(Value::as_str) {
        if s.contains('\n') { return Some("summary is one line".into()) }
        let n = s.chars().count();
        if n > 110 { return Some(format!("summary is one plain line (110 characters at most); this one has {n}")) }
    }
    None
}

const SHOWN: [&str; 15] = ["title", "state", "stage", "progress", "value", "summary", "steps", "items", "kv", "image", "open", "parts", "path", "preset", "icon"];

/// The CLI's `stamp`: `started` on creation, `updated` when what it shows changes, `ended` when it ends.
pub fn stamp(o: &mut Map<String, Value>, old: Option<&Map<String, Value>>) {
    let now = now_s();
    if !o.contains_key("started") && old.is_none() { o.insert("started".into(), json!(now)); }
    let changed = old.is_none_or(|old| SHOWN.iter().any(|k| old.get(*k) != o.get(*k)));
    if changed { o.insert("updated".into(), json!(now)); }
    let state = |m: &Map<String, Value>| m.get("state").and_then(Value::as_str).unwrap_or("running").to_string();
    let (now_state, was) = (state(o), old.map(state));
    if now_state == "done" || now_state == "failed" {
        if was.as_deref() != Some(now_state.as_str()) || !o.contains_key("ended") { o.insert("ended".into(), json!(now)); }
    } else {
        o.remove("ended");
    }
}

/// `stamp` after Heimdall changed an island in place by `patch` (thread sync).
pub fn stamp_now(o: &mut Map<String, Value>, patch: &Map<String, Value>) {
    let now = now_s();
    if patch.keys().any(|k| SHOWN.contains(&k.as_str())) { o.insert("updated".into(), json!(now)); }
    match patch.get("state").and_then(Value::as_str) {
        Some("done" | "failed") => { o.insert("ended".into(), json!(now)); }
        Some(_) => { o.remove("ended"); }
        None => {}
    }
}

fn title_of(o: &Map<String, Value>, id: &str) -> String {
    o.get("title").and_then(Value::as_str).unwrap_or(id).to_string()
}

/// `islands_put`: one island, created or merged; `thread` binds it to a T3 thread.
pub fn put(h: &super::Host, a: &Value) -> Result<String> {
    let id = safe_id(a["id"].as_str().context("id: required")?);
    ensure!(plan::list_of(&id, None).is_none(), "{id} is a plan list; change it with plan_edit");
    let mut over = Map::new();
    for k in ["title", "state", "stage", "summary", "image", "open", "side", "expanded"] {
        if let Some(v) = a.get(k) { over.insert(k.into(), v.clone()); }
    }
    for k in ["steps", "items", "kv", "parts"] {
        if let Some(v) = a.get(k) {
            over.insert(k.into(), if v.as_array().is_some_and(|l| l.is_empty()) { Value::Null } else { v.clone() });
        }
    }
    if over.contains_key("side") { over.insert("position".into(), Value::Null); over.insert("edgeY".into(), Value::Null); }
    // A picture that is not there would draw as a broken image: it is left out and the result says so.
    let mut dropped = None;
    if let Some(Value::String(img)) = over.get("image") {
        if img.trim().is_empty() {
            over.insert("image".into(), Value::Null);
        } else if !super::picture(img) {
            dropped = Some(img.clone());
            over.remove("image");
        }
    }
    // An icon the app can draw (an SF Symbol name or a tiny plain SVG); anything else is refused plainly.
    if let Some(v) = a.get("icon") {
        match v.as_str().map(str::trim) {
            Some("") => { over.insert("icon".into(), Value::Null); }
            Some(i) => match super::icon(i) {
                Some(i) => { over.insert("icon".into(), json!(i)); }
                None => bail!("icon: an SF Symbol name (\"ipad\", \"film.stack\") or a tiny SVG of plain shapes (path, circle, rect, line, polygon; under {} bytes; no text, styles, links or scripts)", super::ICON_SVG_MAX),
            },
            None => bail!("icon: a string"),
        }
    }
    // The goal it serves (a Goals id; "" clears): a chip on the island, and the goal's segment lit blue while it runs.
    if let Some(g) = a.get("goal").and_then(Value::as_str) {
        let g = goal_id(&h.root, g.trim());
        let g = g.as_str();
        if g.is_empty() { over.insert("goal".into(), Value::Null); } else {
            ensure!(goal_known(&h.root, g), "goal: no goal {g} (plan_edit show list goals gives the ids)");
            over.insert("goal".into(), json!(g));
        }
    }
    let sent = a.get("sent").and_then(Value::as_str).map(|s| s.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|s| !s.is_empty());
    if let Some(s) = &sent { ensure!(s.chars().count() <= 110, "sent is one line: what it was sent to do (110 characters at most)"); }
    // ---- names1215 ---- `pin_title`: true pins the title given (or the island's current one), false frees it.
    let pin = a.get("pin_title").and_then(Value::as_bool);
    // Who named it (`names`): a title Heimdall gives is the agent's and sticks; code passes its own `titleBy`.
    if over.contains_key("title") {
        let by = match a.get("titleBy").and_then(Value::as_str) {
            _ if pin == Some(true) => super::names::BY_PINNED,
            Some(b @ (super::names::BY_TASK | super::names::BY_WORKER | super::names::BY_PINNED)) => b,
            _ => super::names::BY_AGENT,
        };
        over.insert("titleBy".into(), json!(by));
        // When Heimdall named it: the name holds until its thread is sent newer work (bug note 2026-12-12T15-17-44).
        // A name code carries over (a re-made island's kept name) has no time: any follow-up frees it.
        let at = (by == super::names::BY_AGENT && a.get("titleBy").is_none()).then(|| json!(now_s())).unwrap_or(Value::Null);
        over.insert(super::names::TITLE_AT.into(), at);
    }
    let thread = a["thread"].as_str().map(str::to_owned);
    let (out, new, newly_bound) = h.root.locked(|| {
        let old = h.root.read(&id);
        // Review 1111 S2: the agent re-sending the island's current title (the placeholder, with an update) is not a
        // naming: the stored title keeps who named it, so the island agent may still rename a placeholder.
        let same = |o: &Map<String, Value>| o.get("title").and_then(Value::as_str).map(str::trim) == over.get("title").and_then(Value::as_str).map(str::trim);
        if over.get("titleBy").and_then(Value::as_str) == Some(super::names::BY_AGENT) && old.as_ref().is_some_and(same) {
            over.remove("title");
            over.remove("titleBy");
            over.remove(super::names::TITLE_AT);
        }
        // ---- names1215 ---- a pinned title stays through any call that does not say `pin_title`; `pin_title` with
        // no title pins (or, false, frees) the island's current one.
        let was_pinned = old.as_ref().is_some_and(|o| o.get("titleBy").and_then(Value::as_str) == Some(super::names::BY_PINNED));
        if was_pinned && pin.is_none() {
            over.remove("title");
            over.remove("titleBy");
            over.remove(super::names::TITLE_AT);
        }
        if !over.contains_key("title") {
            if let (Some(p), Some(t)) = (pin, old.as_ref().and_then(|o| o.get("title")).and_then(Value::as_str)) {
                if p || was_pinned {
                    over.insert("titleBy".into(), json!(if p { super::names::BY_PINNED } else { super::names::BY_AGENT }));
                    over.insert(super::names::TITLE_AT.into(), json!(now_s()));
                    over.insert("title".into(), json!(t));
                }
            }
        }
        if let Some(p) = style_problem(&id, &over, old.is_none()) { bail!("{p}. See islands/docs/island-style.md.") }
        let mut o = old.clone().unwrap_or_default();
        // What it was sent to do is written once and never replaced (a status line ages; the errand does not).
        if let Some(s) = &sent { if o.get("sent").and_then(Value::as_str).is_none_or(str::is_empty) { o.insert("sent".into(), json!(s)); } }
        let was_bound = o.get("thread").and_then(|t| t.get("id")).and_then(Value::as_str).map(str::to_owned);
        super::files::merge(&mut o, &over);
        o.insert("id".into(), json!(id));
        let newly_bound = thread.as_ref().is_some_and(|t| was_bound.as_deref() != Some(t));
        if let Some(t) = &thread {
            o.insert("thread".into(), json!({"id": t, "title": title_of(&o, &id)}));
            // A new thread-bound island drops out of the notch (the app removes the key after the flight).
            if newly_bound { o.insert("origin".into(), json!({"from": "notch"})); }
        }
        stamp(&mut o, old.as_ref());
        write_atomic(&h.root.file(&id), &Value::Object(o.clone()))?;
        Ok((o, old.is_none(), newly_bound))
    })?;
    if let Some(t) = &thread {
        h.bindings.bind(&id, t);
        h.t3_job(super::binding::Job::Sync(id.clone()));
    }
    // The agent's name for a thread's island outlives the island (bug note 2026-11-10T18-32-39).
    // pins1215: a pin is kept for the thread, as a crew pin when the crew store verifies the thread a crewmate's body,
    // and then for that crewmate too (`names::pin`), so the island of a replacement body takes it and no later owner of
    // the thread does; `pin_title: false` frees both (`names::unpin_all`).
    if let (Some(th), Some(t)) = (super::names::thread_of(&out), out.get("title").and_then(Value::as_str)) {
        match over.get("titleBy").and_then(Value::as_str) {
            Some(super::names::BY_PINNED) => super::names::pin(&h.root, th, t),
            by if pin == Some(false) => super::names::unpin_all(&h.root, th, t, by == Some(super::names::BY_AGENT)),
            Some(super::names::BY_AGENT) => super::names::remember(&h.root, th, t, super::names::BY_AGENT),
            _ => {}
        }
    }

    let title = title_of(&out, &id);
    let line = match (new, newly_bound) {
        // Night1201 viewer: written, not seen; islands_list says what is on screen.
        (_, true) => format!("Island '{title}' added, following T3 thread {}.", thread.unwrap_or_default()),
        (true, _) => format!("Island '{title}' added."),
        _ => format!("Island '{title}' updated."),
    };
    Ok(match dropped {
        Some(img) => format!("{line} Image left out: no picture at {img}."),
        None => line,
    })
}

/// A goal id in Goals (any state).
pub fn goal_known(root: &super::files::Root, g: &str) -> bool {
    root.read("goals").is_some_and(|o| o["goals"].as_array().into_iter().flatten().any(|x| x["id"] == g))
}

// A goal named by its title where an id is expected ("Ship Arsenal" for g-ship-arsenal)
/// The goal id `g` names: itself when it is an id, else the one goal whose title it is (case-insensitive).
pub fn goal_id(root: &super::files::Root, g: &str) -> String {
    if goal_known(root, g) { return g.to_owned() }
    let want = g.trim().to_lowercase();
    let hits: Vec<String> = root.read("goals").and_then(|o| o["goals"].as_array().cloned()).unwrap_or_default().iter()
        .filter(|x| x["title"].as_str().is_some_and(|t| t.trim().to_lowercase() == want))
        .filter_map(|x| x["id"].as_str().map(str::to_owned)).collect();
    if hits.len() == 1 { hits.into_iter().next().unwrap() } else { g.to_owned() }
}
// ---- end lane T ----

/// The goal a job serves, from facts in the file only: the job's title names one of a goal's open steps (`now` or
/// `next`, the Settled rule's same words). None otherwise: Heimdall names it with `islands_put` goal (review 2 Nov: a
/// project word alone lit "Ship Heimdall publicly" for every Heimdall bug fix).
pub fn goal_for(root: &super::files::Root, title: &str) -> Option<String> {
    let o = root.read("goals")?;
    let job = title.split_once(':').map_or(title, |(_, rest)| rest).trim();
    let hits: Vec<String> = o["goals"].as_array().into_iter().flatten().filter_map(Value::as_object)
        .filter(|g| crate::goals::ops::goal_state(g) == "active")
        .filter(|g| g.get("tasks").and_then(Value::as_array).into_iter().flatten()
            .any(|t| matches!(t["state"].as_str(), Some("now" | "next")) && t["title"].as_str().is_some_and(|x| crate::goals::settled::same(x, job) || crate::goals::settled::same(x, title))))
        .filter_map(|g| g.get("id").and_then(Value::as_str).map(str::to_owned)).collect();
    if hits.len() == 1 { hits.into_iter().next() } else { None }
}

/// Mirror available_viewer_id in crates/islands/src/model/file.rs under the shared write lock.
/// Find an existing path before filling a gap left by a closed viewer.
fn available_viewer_id(root: &super::files::Root, path: &std::path::Path, name: &str) -> Result<String> {
    let base = format!("view-{}", safe_id(name));
    let folder = path.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str())
        .map(|dir| format!("view-{}-{}", safe_id(dir), safe_id(name))).unwrap_or_else(|| base.clone());
    let prefix = format!("{folder}-");
    for id in root.ids() {
        if id == base || id == folder || id.strip_prefix(&prefix).is_some_and(|s| s.parse::<u64>().is_ok()) {
            if root.read(&id).is_some_and(|o| o.get("path").and_then(Value::as_str) == path.to_str()) {
                return Ok(id)
            }
        }
    }
    // Check the actual filename too, including aliases on case-insensitive volumes.
    for id in [base, folder].into_iter().chain((2u64..).map(|n| format!("{prefix}{n}"))) {
        if !root.file(&id).try_exists()? { return Ok(id) }
    }
    unreachable!()
}

/// `islands_view`: any file in a viewer island, with optional proposed-action buttons. The answer says what the
/// helper's viewer reported it loaded (`view_with`), never "loaded" without that report.
pub fn view(h: &super::Host, a: &Value) -> Result<String> { view_with(h, a, &LoadWait::live()) }

pub fn view_with(h: &super::Host, a: &Value, wait: &LoadWait) -> Result<String> {
    let path = std::path::Path::new(a["path"].as_str().context("path: required")?);
    ensure!(path.is_absolute(), "path: use an absolute path");
    if a.get("status").is_none() {ensure!(path.exists(), "no file at {}", path.display());}
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    // Report Refresh (15 Dec): `owner` binds this exact file's Refresh to its owner and opens nothing (`refresh::bind`).
    if a.get("owner").is_some() { return super::refresh::bind(h, a) }
    let has_action_bindings = a.get("refresh_command").is_some()
        || a.get("local_actions").is_some()
        || a.get("refresh_prompt").is_some()
        || a.get("background_actions").is_some();
    if a.get("status").is_some() || a.get("request").is_some() {
        ensure!(!has_action_bindings, "cannot combine action bindings with request/status acknowledgement");
        let request=a["request"].as_str().context("missing request id")?;
        let status=a["status"].as_str().context("missing status")?;
        ensure!(matches!(status,"accepted"|"failed"|"done"),"unknown report status");
        // A request that went straight to its owner is the owner's to complete (`refresh::receipt`).
        if let Some(refused) = super::refresh::relay_ack_refused(h, &path.to_string_lossy(), request) { bail!("{refused}") }
        h.root.locked(|| {
            let id = available_viewer_id(&h.root, path, name)?;
            let stale = "stale or unknown report action";
            let mut o = h.root.read(&id).context(stale)?;
            ensure!(o.get("path").and_then(Value::as_str) == path.to_str(), "{stale}");
            let receipt = o.get_mut("actionReceipt").context(stale)?;
            ensure!(receipt["request"] == request, "{stale}");
            if receipt["status"] == status { return Ok(()) }
            ensure!(matches!(receipt["status"].as_str(), Some("queued" | "accepted")), "{stale}");
            // A worker reply can arrive before the dispatch bookkeeping, or
            // after a restart that left only the reservation on disk.
            if receipt["action"] == format!("html-pending:{request}") {
                receipt["action"] = json!(format!("html-refresh:{request}"));
            }
            receipt["status"] = json!(status);
            write_atomic(&h.root.file(&id), &Value::Object(o))?;
            Ok(())
        })?;
        return Ok(format!("Report action {request} marked {status}"))
    }
    if has_action_bindings {
        let msg = super::refresh::bind_actions(h, a)?;
        if a.get("title").is_none() && a.get("actions").is_none() {
            return Ok(msg);
        }
    }
    let title = a["title"].as_str().map(str::to_owned)
        .unwrap_or_else(|| path.file_stem().and_then(|s| s.to_str()).unwrap_or(name).to_string());
    let mut over = json!({"preset": "viewer", "path": path.to_string_lossy(), "title": title, "expanded": true, "hidden": false});
    let mut ids = std::collections::BTreeSet::new();
    for button in a["actions"].as_array().into_iter().flatten() {
        ensure!(ids.insert(button["action"].as_str().context("missing action")?), "Duplicate action");
        if button.get("target").is_some() || button.get("prompt").is_some() || button.get("command").is_some() {
            match button["target"].as_str() {
                Some("local") => {
                    super::refresh::valid_command(&button["command"]).context("A local action button needs a valid command array")?;
                }
                Some("original" | "heimdall" | "fresh" | "background") => {
                    ensure!(
                        button["prompt"].as_str().is_some_and(|p| !p.trim().is_empty() && p.chars().count() <= 1600),
                        "An AI button needs a target and a scoped prompt"
                    );
                }
                _ => bail!("An AI button needs a target and a scoped prompt"),
            }
        }
    }
    over["actions"] = a.get("actions").filter(|v| v.as_array().is_some_and(|l| !l.is_empty())).cloned().unwrap_or(Value::Null);
    // ---- night1202 islands (bug note 2026-11-30T23-00-00) ----
    // A viewer Toby asked to see must appear: with every island hidden (Show Islands off), islands_view turns them back
    // on before it writes the viewer, and says so. The menu's setting follows in `mcp_actions` (islands_view).
    let reshown = (wait.all_hidden)();
    let said = |line: String| if reshown { format!("Show Islands turned back on (every island was hidden). {line}") } else { line };
    // ---- end night1202 islands ----

    h.root.locked(|| {
        let id = available_viewer_id(&h.root, path, name)?;
        if a.get("title").is_some() {
            if let Some(p) = style_problem(&id, json!({"title": title}).as_object().unwrap(), false) { bail!("{p}. See islands/docs/island-style.md.") }
        }
        let old = h.root.read(&id);
        ensure!(old.as_ref().is_none_or(|o| o.get("path").and_then(Value::as_str) == path.to_str()), "viewer path changed");
        let mut o = old.clone().unwrap_or_default();
        super::files::merge(&mut o, over.as_object().unwrap());
        o.insert("id".into(), json!(id));
        stamp(&mut o, old.as_ref());
        // Shown again: a new `updated` makes the helper look at the file again, so an edited file is read anew
        // (bug 22 Oct 20:46: the viewer kept the first version when the same path was viewed again).
        // Always a new stamp, even twice within a tenth of a second: the viewer's report names the version it loaded.
        let before = old.as_ref().and_then(|o| o.get("updated")).and_then(Value::as_f64).unwrap_or(0.0);
        let updated = if now_s() > before { now_s() } else { ((before + 0.1) * 10.0).round() / 10.0 };
        o.insert("updated".into(), json!(updated));
        if reshown { (wait.show_all)() }
        write_atomic(&h.root.file(&id), &Value::Object(o))?;
        Ok((id, updated))
    }).map(|(id, updated)| said(load_answer(&h.root, &id, &title, updated, wait)))
}

// ---- load report (night 1120): islands_view says what the viewer actually loaded ----

/// How `view` waits for the helper's load report (`islands::model::viewer_loaded`, written by the helper alone into
/// `<root>/viewer-loaded/<id>.json`). Tests shorten the wait and say whether a helper runs.
pub struct LoadWait {
    pub timeout: std::time::Duration,
    pub poll: std::time::Duration,
    pub helper_running: fn(&super::files::Root) -> bool,
    /// Night1202 islands: whether every island is hidden (Show Islands off), and showing them all again.
    pub all_hidden: fn() -> bool,
    pub show_all: fn(),
    /// Night1203 islands (bug note 2026-12-02T01-59-42): why nothing can be seen (displays asleep or dark, Mac
    /// locked), read when the answer is made; `None` when a display is awake.
    pub dark: fn() -> Option<String>,
}

impl LoadWait {
    pub fn live() -> LoadWait {
        // Night1201 viewer: the helper waits up to a second for the window to be on screen before it reports.
        // The helper also looks at the page's paint before it reports (bug note 2026-12-15T00-36-27): up to ~1.5 s more.
        LoadWait { timeout: std::time::Duration::from_millis(4000), poll: std::time::Duration::from_millis(50), helper_running: helper_running, all_hidden: super::visibility::hidden, show_all: || super::visibility::set(false), dark: super::visibility::displays_dark }
    }
}

/// A FloatingIslands helper owns this folder: its `.app.pid` names a live FloatingIslands process.
fn helper_running(root: &super::files::Root) -> bool {
    use super::supervisor::Launcher;
    let Some(pid) = std::fs::read_to_string(root.pid()).ok().and_then(|s| s.trim().parse::<i32>().ok()) else { return false };
    pid > 1 && super::supervisor::Native::new(Default::default(), None).is_helper(pid)
}

pub fn loaded_report_path(root: &super::files::Root, id: &str) -> std::path::PathBuf {
    root.0.join("viewer-loaded").join(format!("{}.json", safe_id(id)))
}

/// The helper's report, when it is about the version stamped `updated`.
fn report_for(root: &super::files::Root, id: &str, updated: f64) -> Option<Map<String, Value>> {
    let r = super::files::read_object(&loaded_report_path(root, id))?;
    r.get("updated").and_then(Value::as_f64).is_some_and(|u| (u - updated).abs() < 1e-6).then_some(r)
}

/// A resource's file name for the answer (`file:///a/b/c.mp3?x` → `c.mp3`).
fn short_name(url: &str) -> String {
    let u = url.split(['?', '#']).next().unwrap_or(url).trim_end_matches('/');
    let name = u.rsplit('/').next().unwrap_or(u);
    let name = if name.is_empty() { u } else { name };
    name.replace("%20", " ")
}

/// The one line `view` answers with, from the report. Night1201 viewer (bug note 2026-11-30T18-23-55; Toby, 30 Nov
/// 18:23: "No, it's not fucking open on my screen."): "Showing" only when the helper says the viewer's window is on
/// screen (`visible`); a load alone is "loaded but not visible", with the helper's reason.
pub fn report_line(title: &str, r: &Map<String, Value>) -> String {
    let failed: Vec<String> = r.get("failed").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(short_name).collect();
    let js = r.get("js_errors").and_then(Value::as_u64).unwrap_or(0);
    // Bug note 2026-12-15T00-36-27 (Toby, 15 Dec 00:35: "it's just black, I see nothing."): the helper looked at
    // the page and found nothing drawn. Never "Showing"; say why, so the page can be moved or rebuilt.
    if let Some(why) = r.get("blank").and_then(Value::as_str) {
        let seen = if r.get("visible").and_then(Value::as_bool) == Some(true) { " The viewer shows that on screen instead of a black page." } else { "" };
        return format!("Not shown: '{title}' opened blank: {why}.{seen}");
    }
    if r.get("ok").and_then(Value::as_bool) != Some(true) {
        let kind = r.get("kind").and_then(Value::as_str).unwrap_or("file");
        let what = if failed.is_empty() { String::new() } else { format!(": {}", failed.join(", ")) };
        return format!("Not shown: the viewer could not open '{title}' ({kind}){what}.");
    }
    let visible = r.get("visible").and_then(Value::as_bool) == Some(true);
    let mut line = match (visible, r.get("kept").and_then(Value::as_bool) == Some(true)) {
        (true, true) => format!("Showing '{title}' on screen: an earlier version is still shown while the new one loads"),
        (true, false) => format!("Showing '{title}' on screen: loaded"),
        (false, _) => {
            let why = r.get("why").and_then(Value::as_str).unwrap_or("this Islands helper does not report whether it is on screen");
            format!("'{title}' loaded but not visible: {why}")
        }
    };
    if !failed.is_empty() {
        let n = failed.len();
        line.push_str(&format!("; {n} resource{} failed: {} (outside the page's folder or missing)", if n == 1 { "" } else { "s" }, failed.join(", ")));
    }
    if js > 0 { line.push_str(&format!("; {js} script error{}", if js == 1 { "" } else { "s" })) }
    line.push('.');
    if !visible { line.push_str(&format!(" Call islands_view again, or tell {} it is not on screen.", super::user())) }
    line
}

/// Waits (up to `wait.timeout`, polling) for the helper's report on the version just written, then answers.
pub fn load_answer(root: &super::files::Root, id: &str, title: &str, updated: f64, wait: &LoadWait) -> String {
    if !(wait.helper_running)(root) { return format!("Not shown: no Islands viewer is running, so '{title}' is not on screen.") }
    let end = std::time::Instant::now() + wait.timeout;
    loop {
        if let Some(mut r) = report_for(root, id, updated) {
            // Night1203 islands: the helper's word "visible" counts only while a display is awake and lit.
            if let Some(why) = (wait.dark)() {
                if r.get("visible").and_then(Value::as_bool) == Some(true) {
                    r.insert("visible".into(), Value::Bool(false));
                    r.insert("why".into(), Value::String(why));
                }
            }
            return report_line(title, &r)
        }
        let now = std::time::Instant::now();
        if now >= end { break }
        let nap = wait.poll.min(end - now);
        // On a multi-thread runtime the worker steps aside while it waits; elsewhere it simply sleeps.
        match tokio::runtime::Handle::try_current() {
            Ok(rt) if rt.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => tokio::task::block_in_place(|| std::thread::sleep(nap)),
            _ => std::thread::sleep(nap),
        }
    }
    format!("Not confirmed: the viewer did not report on '{title}' within {} s (Islands may be off), so it may not be on screen.", wait.timeout.as_secs_f64())
}
// ---- end load report ----

/// What an island is, in the words islands_list uses: a viewer, a job's report island, a job island, else an island.
fn kind_of(o: &Map<String, Value>) -> &'static str {
    if o.get("preset").and_then(Value::as_str) == Some("viewer") { "viewer" }
    else if super::kept_report::is_report(o) { "report island" }
    else if super::names::thread_of(o).is_some() { "job island" }
    else { "island" }
}

/// `islands_remove`: islands by id (thread bindings go with them); a plan list is hidden instead.
pub fn remove(h: &super::Host, a: &Value) -> Result<String> {
    let mut gone = Vec::new();
    let mut missing = Vec::new();
    let mut hid = Vec::new();
    for id in a["ids"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        // There is no To do list: "todo" names nothing here (it would hide Goals; review 31 Oct).
        if id == "todo" {
            missing.push("todo (there is no such list; Goals, Scheduled and Settled are the plan lists)".into());
            continue;
        }
        // A plan list is hidden, never deleted: it comes back with show (review 31 Oct).
        if let Some(list) = plan::list_of(id, None) {
            match plan::hide(&h.root, list)? { Some(t) => hid.push(t), None => missing.push(id.to_string()) }
            continue;
        }
        let read = h.root.read(id);
        h.bindings.unbind(&safe_id(id));
        match (h.root.remove(id)?, read) {
            (true, o) => gone.push((o.as_ref().map_or_else(|| id.to_string(), |o| title_of(o, id)), safe_id(id), o.as_ref().map_or("island", kind_of))),
            (false, _) => missing.push(id.to_string()),
        }
    }
    // Bug note 2026-12-12T17-51-44: "Removed 'Konin offer'" was the finished job's report island, titled like the
    // viewer of the same page, and Heimdall took it for the viewer and opened the page again. The answer names each
    // removed island's kind and id, and any island of the same title that stays on screen.
    let mut line = match gone.len() {
        0 => String::new(),
        1 => format!("Removed the {} '{}' ({}).", gone[0].2, gone[0].0, gone[0].1),
        n => format!("Removed {n} islands: {}.", gone.iter().map(|(t, id, k)| format!("the {k} '{t}' ({id})")).collect::<Vec<_>>().join(", ")),
    };
    let all = h.root.all();
    for (t, _, _) in &gone {
        for (id, o) in all.iter().filter(|(_, o)| o.get("title").and_then(Value::as_str).is_some_and(|x| x.trim().eq_ignore_ascii_case(t.trim()))) {
            line.push_str(&format!(" The {} '{t}' ({id}) stays on screen.", kind_of(o)));
        }
    }
    for t in hid {
        if !line.is_empty() { line.push(' ') }
        line.push_str(&format!("Hid '{t}' (a plan list is hidden, never removed; plan_edit show brings it back)."));
    }
    if !missing.is_empty() {
        if !line.is_empty() { line.push(' ') }
        line.push_str(&format!("No island {}.", missing.join(", ")));
    }
    Ok(line)
}

/// The one answer to a promise refused at Scheduled's door: both ways in, by field name, so an agent with an older tool
/// list still finds them (bug note 2026-11-02T23-28-44).
fn scheduled_door() -> String { format!("a promise enters Scheduled only on {}'s own words. If they asked for it or agreed to it, add it with their words in the quote field (action add, list scheduled, item, due, quote: \"<their exact words>\"), never words they did not say. If they did not, say the time you suggest in one short line and wait for their words: Scheduled takes no proposals, cards or clicks", super::user()) }

/// The same for a move into Scheduled: the move itself takes his words (an add would leave the original behind).
fn scheduled_move() -> String { format!("a promise enters Scheduled only on {}'s own words. If they asked for it or agreed to it, move it with their words in the quote field (action move, list scheduled, item, due, quote: \"<their exact words>\"), never words they did not say. If they did not, say the time you suggest in one short line and wait for their words: Scheduled takes no proposals, cards or clicks", super::user()) }

/// A quoted span that opens `s` (straight or curly double quotes), trimmed: Toby's words written at the head of a detail.
fn leading_quote(s: &str) -> Option<&str> {
    let s = s.trim_start();
    let (open, close) = [('"', '"'), ('\u{201c}', '\u{201d}')].into_iter().find(|(o, _)| s.starts_with(*o))?;
    let rest = &s[open.len_utf8()..];
    let end = rest.find(close)?;
    Some(rest[..end].trim()).filter(|q| !q.is_empty())
}

/// `plan_edit` (one system, Toby 2 Nov, `docs/one-system.md`; Goals reworked 15 Nov). A goal is added at once from his
/// own words (`add`, list goals, `quote`): never proposed (Toby, 15 Nov 20:52: "you don't propose it, you just actually
/// just add it when I say something"). Scheduled takes no proposals either (Toby, 14 Dec 22:42: no schedule proposal
/// cards, queued suggestions or clickable acceptance anywhere): `propose`, `accept` and `decline` are refused with the
/// way in, which is a time said aloud and `add` once he agrees. `add` with `kind` puts an ask in Goals (something only
/// he can do now; it shows on Scheduled's guarantee line), a promise in Scheduled only with a time and his own words
/// asking for or agreeing to it (`quote`), and something in Settled only with its proof. Move, tick, undo, remove change what is there; `show` puts
/// a list on screen again and returns what it holds, proposals included. "todo" is Goals (old callers).
pub fn plan_edit(h: &super::Host, a: &Value) -> Result<String> {
    let root = &h.root;
    // Lane T: `goal` may name the goal by its title; it becomes the id before anything reads it.
    let fixed;
    let a = match a.get("goal").and_then(Value::as_str) {
        Some(g) if !g.trim().is_empty() && goal_id(root, g.trim()) != g => { let mut c = a.clone(); c["goal"] = json!(goal_id(root, g.trim())); fixed = c; &fixed }
        _ => a,
    };
    let action = a["action"].as_str().context("action: required")?;
    let list = a["list"].as_str().map(plan::canonical);
    if action == "show" {
        let list = list.unwrap_or("goals");
        let mut o = plan::show(root, list)?;
        if list == "scheduled" {
            super::wake_items::refresh(root)?;
            o = root.read(list).unwrap_or(o);
        }
        return Ok(list_text(list, &o));
    }
    let item = a["item"].as_str().context("item: required")?.trim();
    let now = now_s() as i64;
    // His words: `quote`, or a quoted span that opens `detail` (bug note 2026-11-02T23-28-44: a relay thread whose tool
    // list predated `quote` put "his words" in detail and was refused, with no field it knew of to put them in).
    // Only Scheduled's door takes the detail form: accept and Settled's proof take the quote field alone (fresh review,
    // 3 Nov: a detail opening with a quoted title would have settled an item or counted as his yes).
    let quote = a.get("quote").and_then(Value::as_str).unwrap_or("").trim();
    let promise_quote = Some(quote).filter(|q| !q.is_empty())
        .or_else(|| a.get("detail").and_then(Value::as_str).and_then(leading_quote)).unwrap_or("");
    let due_at = a.get("due").and_then(Value::as_str).map(plan::due_seconds).transpose()?;
    match action {
        // Toby, 14 Dec 22:42: nothing proposes, queues or accepts a suggestion; old relay threads that still list these
        // actions hear the way in instead.
        "propose" => bail!("{}", if list == Some("goals") { super::proposals::NO_GOALS } else { super::proposals::NO_SCHEDULED }),
        "accept" | "decline" => bail!("{}", super::proposals::NO_SCHEDULED),
        // A goal, from his words (15 Nov): `add` naming Goals itself (`list: "goals"`, as the tool text says), without
        // `kind` (an ask carries one) and without `due`. With no list (or the old "todo"), `add` is an ask as before (review n16: a quote
        // alone made a goal of what was an ask).
        "add" if a["list"].as_str() == Some("goals") && a.get("kind").is_none() && a.get("group").is_none() && a.get("goal").is_none() && due_at.is_none() => {
            ensure!(!quote.is_empty(), "a goal is added only when {} points at one: quote their own words (action add, list goals, item, quote, about). Goals take no proposals", super::user());
            ensure!(!item.contains('\n') && item.chars().count() <= 80, "item: the goal's name, in their words (\"Ship Arsenal\")");
            let about = a.get("about").and_then(Value::as_str).unwrap_or("");
            let icon = a.get("icon").and_then(Value::as_str).unwrap_or("");
            let ongoing = a.get("ongoing").and_then(Value::as_bool) == Some(true);
            let id = root.locked(|| {
                let mut o = crate::goals::ops::current(root, crate::goals::ops::ID).unwrap_or_else(crate::goals::ops::fresh);
                let id = crate::goals::ops::add_goal(&mut o, item, about, icon, ongoing, quote, now).map_err(anyhow::Error::msg)?;
                o.remove("hidden");
                o.insert("updated".into(), json!(now));
                crate::goals::ops::write_list(root, crate::goals::ops::ID, &o)?;
                Ok(id)
            })?;
            return Ok(format!("Added the goal '{item}' to Goals [{id}] from {}'s words.", super::user()));
        }
        _ => {}
    }
    if matches!(action, "tick" | "undo" | "remove" | "move" | "complete") {
        if let Some(line) = goal_edit(h, a, action, item, quote, now)? { return Ok(line) }
    }
    let mut changes = Map::new();
    for k in ["group", "when", "detail", "proposal", "kind"] {
        if let Some(v) = a.get(k) { changes.insert(k.into(), v.clone()); }
    }
    // Running work is not a plan item: it shows on the right as a job island, its items as steps.
    if changes.get("group").and_then(Value::as_str) == Some("running") {
        bail!("running work goes on the right, not in Goals: show it with islands_put (thread bound, its items as steps)");
    }
    // Groups were To do's: everything in Goals' items is an ask.
    changes.remove("group");
    if let Some(g) = a.get("goal").and_then(Value::as_str) {
        let known = g.is_empty() || root.read("goals").is_some_and(|o| o["goals"].as_array().into_iter().flatten().any(|x| x["id"] == g));
        ensure!(known, "goal: no goal {g} (show list goals for the ids)");
        changes.insert("goal".into(), json!(g));
    }
    if let Some(d) = a.get("due").and_then(Value::as_str) {
        // An absolute due time: the helper counts down and moves the item into Goals as an ask when due.
        let due = plan::due_seconds(d)?;
        ensure!(due > now_s() as i64, "due: {d} is already past; give the time it should happen");
        ensure!(list.is_none_or(|l| l == "scheduled"), "due belongs to Scheduled items (list scheduled)");
        changes.insert("due".into(), json!(due));
        // The date replaces a written "when".
        if !changes.contains_key("when") { changes.insert("when".into(), Value::Null); }
    } else if changes.contains_key("when") {
        // A new word without a date: an old due time would win on screen (or move it straight back into Goals).
        changes.insert("due".into(), Value::Null);
    }
    if changes.contains_key("proposal") || changes.contains_key("kind") || changes.contains_key("goal") {
        // A promise is proposed with the action, not a proposal object (bug note 2026-11-02T23-28-44): say how.
        ensure!(list != Some("scheduled") || !changes.contains_key("proposal"), "{}", scheduled_door());
        ensure!(list.unwrap_or("goals") == "goals", "proposals, kinds and goals belong to Goals' asks (list goals)");
    }
    match action {
        "add" => {
            ensure!(!item.contains('\n') && item.chars().count() <= 100, "item: one short line naming the project first (\"Arsenal: push branch\")");
            // A due time is a Scheduled item's.
            let list = list.unwrap_or(if changes.get("due").is_some_and(|d| !d.is_null()) { "scheduled" } else { "goals" });
            if list == "scheduled" {
                // No time, no promise; and only his own words put one there (else: say the time and wait for them).
                ensure!(changes.get("due").is_some_and(|d| !d.is_null()), "Scheduled holds promises with a time: give due");
                ensure!(!promise_quote.is_empty(), "{}", scheduled_door());
                changes.insert("yes".into(), json!({"by": "voice", "at": now, "quote": crate::goals::ops::cap(promise_quote, 200)}));
                changes.remove("when");
            }
            if list == "settled" {
                // Nothing settles without proof.
                // What code can check, never the agent's word: a commit that exists in a repo, an output file that
                // exists; or Toby's own words (quote) for a decision. "Tests pass" said by the agent is a claim.
                let p = a.get("proof").and_then(Value::as_str).unwrap_or("").trim();
                let checked = crate::goals::proof::find(p).filter(|v| match v["kind"].as_str() {
                    Some("commit") => crate::goals::proof::commit_exists(v["value"].as_str().unwrap_or("")),
                    Some("file") => true,
                    _ => false,
                });
                let proof = checked.or_else(|| (!quote.is_empty()).then(|| crate::goals::proof::quote(quote, now)))
                    .with_context(|| format!("Settled takes proof code can check: a commit hash in a repo or an output file's path (proof), or {}'s own words (quote)", super::user()))?;
                if let Some(id) = a.get("scheduled_id").and_then(Value::as_str) {
                    ensure!(matches!(proof["kind"].as_str(),Some("commit"|"file")), "Link a promise only to checked work");
                    let scheduled = root.read("scheduled").context("No Scheduled list")?;
                    ensure!(!id.is_empty() && plan::items(&scheduled).iter().any(|i| i.get("id").and_then(Value::as_str)==Some(id)
                        && i.get("done").and_then(Value::as_bool)!=Some(true) && i.get("wake").is_none()), "No open promise with this id");
                    changes.insert("scheduled_id".into(),json!(id));
                    changes.insert("kind".into(),json!("shipped"));
                }
                changes.insert("proof".into(), proof);
                changes.insert("done".into(), json!(true));
                changes.insert("at".into(), json!(now));
            }
            if list == "goals" {
                changes.entry("goal").or_insert(json!(""));
                changes.insert("asked".into(), json!(now_s() as i64));
            }
            plan::edit_list(root, list, |its| {
                ensure!(!its.iter().any(|i| i.get("title").and_then(Value::as_str) == Some(item)), "'{item}' is already in {}", plan::list_title(list));
                let mut new = json!({"id": plan::unique_id(item, its), "title": item, "done": false}).as_object().unwrap().clone();
                super::files::merge(&mut new, &changes);
                its.push(new);
                Ok(())
            })?;
            Ok(format!("Added '{item}' to {}{}.", plan::list_title(list), if list == "goals" { " (an ask)" } else { "" }))
        }
        "move" => {
            let f = plan::find(root, item)?;
            let id = f.item["id"].as_str().unwrap_or_default().to_string();
            let to = list.unwrap_or(f.list);
            ensure!(to == "scheduled" || !changes.contains_key("due"), "due belongs to Scheduled items: move it with list scheduled");
            // Moving between lists is entering one: Settled only from proof (add with proof), Scheduled only on his
            // words (review 2 Nov: an ask moved into Scheduled became a promise with no yes).
            ensure!(to != "settled" || f.list == "settled", "Settled takes proof: add it there with proof (a commit or an output file) or {}'s own words", super::user());
            if to == "scheduled" {
                let has_due = changes.get("due").is_some_and(|d| !d.is_null()) || (f.list == "scheduled" && f.item.get("due").is_some_and(|d| !d.is_null()) && !changes.contains_key("when"));
                ensure!(has_due, "Scheduled holds promises with a time: give due");
                changes.remove("when");
                if f.list != "scheduled" {
                    ensure!(!promise_quote.is_empty(), "{}", scheduled_move());
                    changes.insert("yes".into(), json!({"by": "voice", "at": now, "quote": crate::goals::ops::cap(promise_quote, 200)}));
                }
            }
            if to == f.list {
                plan::change_item(root, to, &id, &changes)?;
            } else {
                plan::move_item(root, f.list, &id, to, &changes)?;
            }
            let title = f.item["title"].as_str().unwrap_or(item);
            Ok(format!("Moved '{title}' to {}.", plan::list_title(to)))
        }
        "tick" | "undo" => {
            let f = plan::find(root, item)?;
            let title = plan::tick(root, f.list, f.item["id"].as_str().unwrap_or_default(), action == "tick")?.unwrap_or_else(|| item.into());
            Ok(match (action, f.list) {
                ("tick", "goals") => format!("Answered '{title}'; it left Goals."),
                ("tick", _) => format!("Ticked '{title}'."),
                _ => format!("Unticked '{title}'."),
            })
        }
        "remove" => {
            let f = plan::find(root, item)?;
            let id = f.item["id"].as_str().unwrap_or_default().to_string();
            plan::edit_list(root, f.list, |its| { its.retain(|i| i.get("id").and_then(Value::as_str) != Some(id.as_str())); Ok(()) })?;
            // Removed stays removed (Toby, 1 Nov: "remember I didn't want them"): the Goals shadow never writes it again,
            // and the Goals job never writes it again (bug note 2026-11-01T12-48-26).
            // Written with the kept copy (`write_list`), so a closed or lost file keeps the memory (review 2 Nov).
            if let (Some(t), true) = (f.item.get("title").and_then(Value::as_str), matches!(f.list, "goals" | "scheduled" | "settled")) {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
                let quote = f.item.get("quote").and_then(Value::as_str).unwrap_or("");
                root.locked(|| {
                    let Some(mut o) = crate::goals::ops::current(root, f.list) else { return Ok(()) };
                    crate::goals::settled::remember_removed(&mut o, t, quote, now);
                    crate::goals::ops::write_list(root, f.list, &o)
                })?;
            }
            Ok(format!("Removed '{}' from {}.", f.item["title"].as_str().unwrap_or(item), plan::list_title(f.list)))
        }
        other => bail!("action: {other} is not add, move, tick, undo, remove, complete or show"),
    }
}

// ---- plan_edit on goals and their steps (bug note 2026-11-06T11-42-43) ----

/// `plan_edit` tick, undo, remove, move or complete when `item` names a goal or a step under one (`None`: an item of
/// a list, handled as before). A goal finishes only on Toby's words (`quote`; no "done?" card since 15 Nov: Goals take
/// no proposals); undo makes it active again; move sets its `status` line (where it stands), its `about`, or with
/// `ongoing` marks it open-ended or gives it an end; a goal is never removed by the agent. A step is ticked, unticked or removed (a finished one stays; a removed one is not written
/// again).
fn goal_edit(h: &super::Host, a: &Value, action: &str, item: &str, quote: &str, now: i64) -> Result<Option<String>> {
    use plan::Kind;
    let root = &h.root;
    let f = plan::find(root, item)?;
    let id = f.item.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
    let title = f.item.get("title").and_then(Value::as_str).unwrap_or(item).to_owned();
    Ok(Some(match (&f.kind, action) {
        (Kind::Goal, "tick" | "complete") if quote.is_empty() => {
            bail!("a goal finishes only on {}'s own words: complete it with them in quote. Nothing is proposed in Goals", super::user())
        }
        (Kind::Goal, "tick" | "complete") => {
            let yes = json!({"by": "voice", "at": now, "quote": crate::goals::ops::cap(quote, 200)});
            plan::finish_goal(root, &id, yes, now)?;
            format!("Finished the goal '{title}' on {}'s words; it left Goals.", super::user())
        }
        (Kind::Goal, "undo") => { plan::reopen_goal(root, &id, now)?; format!("The goal '{title}' is active again.") }
        (Kind::Goal, "move") => {
            let on = a.get("ongoing").and_then(Value::as_bool);
            let status = a.get("status").and_then(Value::as_str).map(str::trim);
            let about = a.get("about").and_then(Value::as_str).map(str::trim);
            ensure!(on.is_some() || status.is_some() || about.is_some(),
                "a goal does not move: move sets its status (one line of where it stands), its about, or ongoing (true: no end; false: an end)");
            let mut said = Vec::new();
            if let Some(on) = on {
                plan::set_ongoing(root, &id, on, now)?;
                said.push(if on { "ongoing (no end)".to_owned() } else { "with an end".to_owned() });
            }
            if status.is_some() || about.is_some() {
                plan::set_goal_lines(root, &id, status, about, now)?;
                if let Some(t) = status { said.push(format!("status '{}'", crate::goals::ops::cap(t, crate::goals::ops::NOW_CHARS))) }
                if about.is_some() { said.push("about changed".into()) }
            }
            format!("'{title}': {}.", said.join(", "))
        }
        (Kind::Goal, _) => bail!("a goal is not removed: complete it with their words in quote"),
        (Kind::Task { .. }, "tick" | "complete") => {
            plan::tick(root, "goals", &id, true)?;
            format!("Ticked '{title}' done under its goal.")
        }
        (Kind::Task { .. }, "undo") => { plan::tick(root, "goals", &id, false)?; format!("Unticked '{title}'.") }
        (Kind::Task { goal }, "remove") => {
            plan::remove_task(root, goal, &id, now)?;
            format!("Removed the step '{title}' from its goal; it is not written there again.")
        }
        (Kind::Task { .. }, _) => bail!("a step stays under its goal: tick or remove it. Goals take no new steps"),
        (Kind::Item, "complete") => {
            let t = plan::tick(root, f.list, &id, true)?.unwrap_or(title);
            if f.list == "goals" { format!("Answered '{t}'; it left Goals.") } else { format!("Ticked '{t}'.") }
        }
        (Kind::Item, _) => return Ok(None),
    }))
}

// ---- end plan_edit on goals and their steps ----

/// What a list holds, for `plan_edit` show: Goals as the shadow reads them (goal summaries and asks), the other
/// lists one item a line.
fn list_text(list: &str, o: &Map<String, Value>) -> String {
    if list == "scheduled" { return super::wake_items::agenda_text(o, now_s() as i64); }
    let props = super::proposals::text(o, now_s() as i64);
    let props = if props.is_empty() { String::new() } else { format!("\nProposals (waiting for {}'s yes):\n{}", super::user(), props.trim_end()) };
    if list == "goals" { return format!("Goals (on screen):\n{}", crate::goals::ops::compact(o).trim_end()) }
    let lines: Vec<String> = plan::items(o).iter().map(|i| {
        let mut l = format!("- {} · {}", i.get("id").and_then(Value::as_str).unwrap_or(""), i.get("title").and_then(Value::as_str).unwrap_or(""));
        if i.get("done").and_then(Value::as_bool) == Some(true) { l.push_str(" · done") }
        if let Some(w) = i.get("when").and_then(Value::as_str) { l.push_str(&format!(" · {w}")) }
        if let Some(d) = i.get("due").and_then(Value::as_i64).and_then(|d| chrono::DateTime::from_timestamp(d, 0)) {
            l.push_str(&format!(" · due {}", d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M")));
        }
        l
    }).collect();
    let mut out = format!("{} (on screen):\n{}{props}", plan::list_title(list), if lines.is_empty() { "nothing".to_owned() } else { lines.join("\n") });
    if let Some(g) = o.get("guarantee") {
        let w: Vec<&str> = g["waiting"].as_array().into_iter().flatten().filter_map(|w| w["title"].as_str()).collect();
        out.push_str(&if w.is_empty() { format!("\nWaiting on {}: nothing", super::user()) } else { format!("\nWaiting on {}: {}", super::user(), w.join("; ")) });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::islands::{files::Root, Host};

    fn host() -> (tempfile::TempDir, Host) {
        let d = tempfile::tempdir().unwrap();
        let h = Host::new(Root(d.path().join("fi")), None);
        (d, h)
    }

    /// names1215 (Toby, 15 Dec): the training island keeps "Training · Jarvis & mmBERT" through every update. Separators
    /// are no words; a pinned title stays through calls without `pin_title`, the island agent's rule and a re-made
    /// island; only `pin_title` changes or frees it.
    #[test]
    fn a_pinned_title_holds_through_every_update() {
        let (_d, h) = host();
        let title = |h: &Host| h.root.read("task-train").unwrap()["title"].as_str().unwrap().to_owned();
        let by = |h: &Host| h.root.read("task-train").unwrap()["titleBy"].as_str().unwrap_or("").to_owned();
        put(&h, &json!({"id": "task-train", "title": "Decider plan", "thread": "mcp:t1"})).unwrap();
        put(&h, &json!({"id": "task-train", "title": "Training · Jarvis & mmBERT", "pin_title": true})).unwrap();
        assert_eq!((title(&h), by(&h)), ("Training · Jarvis & mmBERT".to_owned(), "pinned".to_owned()));
        // Per-subtask updates, with and without a title of their own: the pinned one stays.
        put(&h, &json!({"id": "task-train", "title": "mmBERT eval", "stage": "Evaluating"})).unwrap();
        put(&h, &json!({"id": "task-train", "title": "Jarvis data", "titleBy": "task"})).unwrap();
        put(&h, &json!({"id": "task-train", "summary": "Epoch 3 of 5"})).unwrap();
        assert_eq!((title(&h), by(&h)), ("Training · Jarvis & mmBERT".to_owned(), "pinned".to_owned()));
        assert!(!h.root.read("task-train").unwrap().contains_key("pin_title"), "the switch is no island key");
        let o = h.root.read("task-train").unwrap();
        assert!(!crate::islands::names::worker_may_name(&o, "Decider V10 plan", Some(f64::MAX)), "never the island agent's");
        assert_eq!(crate::islands::names::named(&h.root, "mcp:t1"), Some(("Training · Jarvis & mmBERT".into(), "pinned".into())));
        // Unpinned on purpose: an ordinary agent name again, which later calls may change.
        put(&h, &json!({"id": "task-train", "pin_title": false})).unwrap();
        assert_eq!((title(&h), by(&h)), ("Training · Jarvis & mmBERT".to_owned(), "agent".to_owned()));
        put(&h, &json!({"id": "task-train", "title": "Training runs"})).unwrap();
        assert_eq!(title(&h), "Training runs");
        // Pinning the current title needs no title.
        put(&h, &json!({"id": "task-train", "pin_title": true})).unwrap();
        assert_eq!((title(&h), by(&h)), ("Training runs".to_owned(), "pinned".to_owned()));
        assert!(style_problem("x", json!({"title": "Training · Jarvis & mmBERT"}).as_object().unwrap(), false).is_none());
        assert!(style_problem("x", json!({"title": "One two three four"}).as_object().unwrap(), false).is_some());
    }

    /// pins1215 (Toby, 15 Dec: "Use 'Heimdall iPhone' for the permanent phone crew island, 'Heimdall Mac' for the Mac
    /// crew and 'Training Jarvis mmBERT' for training. Current activity belongs in the stage."). Real cases: the phone
    /// crew island came back as "Mac mic hotfix" and training as "Decider V10". Every writer that refreshes or re-makes
    /// the island keeps the pin: Heimdall's own later titles, the island agent (also with a newer follow-up), a second
    /// island on the thread, a re-made island whose name another island shows, a restart, a crewmate's replaced body
    /// (verified as the same crewmate by the crew store, never by an id or a title), and old kept names ageing out.
    #[test]
    fn pinned_crew_and_training_titles_survive_refresh_restart_and_re_creation() {
        use crate::islands::{binding::task_island, names};
        use crate::island_agent::{apply, Checked};
        let d = tempfile::tempdir().unwrap();
        let (root, bound) = (Root(d.path().join("fi")), d.path().join("bindings.json"));
        let h = Host::new(root.clone(), Some(bound.clone()));
        let named = |t: &str| Checked { title: Some(t.into()), ..Default::default() };
        let of_thread = |h: &Host, th: &str| -> Vec<(String, Map<String, Value>)> {
            h.root.all().into_iter().filter(|(_, o)| names::thread_of(o) == Some(th)).collect()
        };
        let shown = |h: &Host, th: &str| -> (String, String) {
            let all = of_thread(h, th);
            assert_eq!(all.len(), 1, "one island on {th}: {all:?}");
            (all[0].1["title"].as_str().unwrap_or("").to_owned(), all[0].1["titleBy"].as_str().unwrap_or("").to_owned())
        };
        let pinned = |t: &str| (t.to_owned(), names::BY_PINNED.to_owned());
        // Two crewmates' bodies as the crew store verifies them, and a training task that is no crewmate's.
        names::set_crewmate("mcp:phone-1", Some("phone"));
        names::set_crewmate("mcp:mac-1", Some("mac"));
        for (th, task, title) in [("mcp:phone-1", "Crew · phone", "Heimdall iPhone"), ("mcp:mac-1", "Crew · mac", "Heimdall Mac"),
                                  ("mcp:train-1", "Training: Jarvis and mmBERT runs", "Training Jarvis mmBERT")] {
            task_island(&h, th, task, "").unwrap();
            let (id, _) = of_thread(&h, th).remove(0);
            put(&h, &json!({"id": id, "title": title, "pin_title": true})).unwrap();
            assert_eq!(shown(&h, th), pinned(title));
        }
        let id_of = |h: &Host, th: &str| of_thread(h, th).remove(0).0;
        // Current activity goes to the stage; Heimdall's own later titles and the island agent's (after a newer
        // follow-up too) leave the name.
        for (th, task, activity) in [("mcp:phone-1", "Crew · phone", "Mac mic hotfix"), ("mcp:train-1", "Training: Jarvis and mmBERT runs", "Decider V10")] {
            let id = id_of(&h, th);
            put(&h, &json!({"id": id, "title": activity, "stage": "Hotfix"})).unwrap();
            apply(&h.root, &id, "run-2", "Building", task, Some(f64::MAX), &named(activity)).unwrap();
            assert_eq!(h.root.read(&id).unwrap()["stage"], "Hotfix", "the activity is the stage's");
            // A second island Heimdall puts on the same thread under the activity's name never replaces the kept pin.
            put(&h, &json!({"id": format!("{id}-extra"), "title": activity, "thread": th})).unwrap();
            h.root.remove(&format!("{id}-extra")).unwrap();
            h.bindings.unbind(&format!("{id}-extra"));
        }
        assert_eq!(shown(&h, "mcp:phone-1"), pinned("Heimdall iPhone"));
        assert_eq!(shown(&h, "mcp:train-1"), pinned("Training Jarvis mmBERT"));
        // Restart: a new host on the same folder and bindings; the islands retire, and a new run re-makes each while a
        // stale island of another thread still shows the same name. The pin comes back, not the run's errand.
        drop(h);
        let h = Host::new(root.clone(), Some(bound.clone()));
        for (th, title, errand) in [("mcp:phone-1", "Heimdall iPhone", "Mac mic hotfix"), ("mcp:mac-1", "Heimdall Mac", "Mac mic hotfix"),
                                    ("mcp:train-1", "Training Jarvis mmBERT", "Decider V10")] {
            let id = id_of(&h, th);
            h.root.remove(&id).unwrap();
            h.bindings.unbind(&id);
            h.root.put(&format!("stale-{}", th.replace(':', "-")), json!({"title": title, "state": "done"}).as_object().unwrap()).unwrap();
            task_island(&h, th, errand, "").unwrap();
            assert_eq!(shown(&h, th), pinned(title), "{th}");
            let id = id_of(&h, th);
            apply(&h.root, &id, "run-3", "Building", errand, Some(f64::MAX), &named(errand)).unwrap();
            assert_eq!(shown(&h, th), pinned(title), "{th}: the island agent after the re-make");
        }
        // A crewmate's body is lost and replaced: the store verifies the new thread as the same crewmate, and its island
        // takes that crewmate's pin under a fresh id; the old body's island and id are left as they are.
        let old_phone = id_of(&h, "mcp:phone-1");
        names::set_crewmate("mcp:phone-1", None);
        names::set_crewmate("mcp:phone-2", Some("phone"));
        names::set_crewmate("mcp:mac-2", Some("mac"));
        task_island(&h, "mcp:phone-2", "Crew · phone", "").unwrap();
        task_island(&h, "mcp:mac-2", "Mac mic hotfix", "").unwrap();
        assert_eq!(shown(&h, "mcp:phone-2"), pinned("Heimdall iPhone"));
        assert_eq!(shown(&h, "mcp:mac-2"), pinned("Heimdall Mac"), "never the other crewmate's pin");
        assert_ne!(id_of(&h, "mcp:phone-2"), old_phone, "an unrelated island's id is not reused");
        assert_eq!(h.root.read(&old_phone).unwrap()["thread"]["id"], "mcp:phone-1");
        // Identity is the crew store's word alone: an unverified thread, a padded id or a thread whose task title is the
        // pinned name gets no pin.
        task_island(&h, "mcp:stranger", "Crew · phone", "").unwrap();
        assert_ne!(shown(&h, "mcp:stranger").1, names::BY_PINNED);
        assert_eq!(names::crewmate_of(" mcp:phone-2"), None);
        assert_eq!(names::pinned(&h.root, " mcp:phone-2"), None);
        // Pinned names never age out of the kept names, and the island agent's or Heimdall's names never replace them.
        let kept = h.root.0.join("titles.json");
        let mut all: Value = serde_json::from_slice(&std::fs::read(&kept).unwrap()).unwrap();
        all["mcp:train-1"]["at"] = json!(0);
        all["mcp:old"] = json!({"title": "Old name", "by": "agent", "at": 0});
        std::fs::write(&kept, serde_json::to_vec(&all).unwrap()).unwrap();
        names::remember(&h.root, "mcp:other", "Other", names::BY_AGENT);
        names::remember(&h.root, "mcp:train-1", "Decider V10", names::BY_WORKER);
        names::remember(&h.root, "mcp:train-1", "Decider V10", names::BY_AGENT);
        assert_eq!(names::pinned(&h.root, "mcp:train-1").as_deref(), Some("Training Jarvis mmBERT"));
        assert_eq!(names::named(&h.root, "mcp:old"), None, "an ordinary name still ages out");
        // Only `pin_title: false` frees it: for the thread and for the crewmate, so the next body starts unpinned.
        let id = id_of(&h, "mcp:phone-2");
        put(&h, &json!({"id": id, "pin_title": false})).unwrap();
        assert_eq!(shown(&h, "mcp:phone-2"), ("Heimdall iPhone".to_owned(), names::BY_AGENT.to_owned()));
        assert_eq!((names::pinned(&h.root, "mcp:phone-2"), names::crew_pinned(&h.root, "phone")), (None, None));
        assert_eq!(names::crew_pinned(&h.root, "mac").as_deref(), Some("Heimdall Mac"));
        names::set_crewmate("mcp:phone-3", Some("phone"));
        task_island(&h, "mcp:phone-3", "Crew · phone", "").unwrap();
        assert_ne!(shown(&h, "mcp:phone-3").1, names::BY_PINNED);

        // talkie1215: the exact island of the bug, `task-mac-mic-hotfix`, made under the errand's name on a thread the
        // crew store verifies as the phone crewmate's body and then pinned "Heimdall iPhone". A stale title update,
        // "Talkie bench" (Heimdall's, a worker's and the island agent's alike), never replaces the pin: not on refresh
        // (the crew store's reconcile, the task hook again) and not after a restart on the same folder and bindings.
        // The current activity is the stage's.
        drop(h);
        let d = tempfile::tempdir().unwrap();
        let (root, bound) = (Root(d.path().join("fi")), d.path().join("bindings.json"));
        let h = Host::new(root.clone(), Some(bound.clone()));
        let (th, id) = ("mcp:talkie-phone-1", "task-mac-mic-hotfix");
        names::set_crewmate(th, Some("phone"));
        task_island(&h, th, "Mac mic hotfix", "").unwrap();
        assert_eq!(id_of(&h, th), id, "the exact island");
        put(&h, &json!({"id": id, "title": "Heimdall iPhone", "pin_title": true, "stage": "Mic hotfix"})).unwrap();
        assert_eq!(shown(&h, th), pinned("Heimdall iPhone"));
        assert_eq!(names::crew_pinned(&h.root, "phone").as_deref(), Some("Heimdall iPhone"));
        let stale_update = |h: &Host, run: &str| {
            put(h, &json!({"id": id, "title": "Talkie bench", "stage": "Talkie bench"})).unwrap();
            put(h, &json!({"id": id, "title": "Talkie bench", "titleBy": names::BY_WORKER})).unwrap();
            apply(&h.root, id, run, "Building", "Talkie bench", Some(f64::MAX), &named("Talkie bench")).unwrap();
            names::remember(&h.root, th, "Talkie bench", names::BY_AGENT);
            // Refresh: the crew store's word changes nothing, and the task hook finds the same island.
            assert!(!names::reconcile(&h.root, id, th).unwrap(), "{run}: already its crewmate's pin");
            task_island(h, th, "Talkie bench", "").unwrap();
            assert_eq!(id_of(h, th), id, "{run}: the same island");
            assert_eq!(shown(h, th), pinned("Heimdall iPhone"), "{run}");
            assert_eq!(h.root.read(id).unwrap()["stage"], "Talkie bench", "{run}: the activity is the stage's");
            assert_eq!(names::pinned_for(&h.root, th).as_deref(), Some("Heimdall iPhone"), "{run}");
            assert_eq!(names::crew_pinned(&h.root, "phone").as_deref(), Some("Heimdall iPhone"), "{run}");
        };
        stale_update(&h, "run-talkie-1");
        // Restart: a new host on the same folder and bindings; the island is still there and still bound.
        drop(h);
        let h = Host::new(root.clone(), Some(bound.clone()));
        assert_eq!(shown(&h, th), pinned("Heimdall iPhone"), "after the restart");
        stale_update(&h, "run-talkie-2");
    }

    /// pins1215, the crew store's word after the island is made. `t3::crew` launches a crewmate's new body
    /// (`delegate_task`), the task hook makes its island, and only then does the store record the thread: the island is
    /// reconciled from the store afterwards (`names::reconcile`, every sync), keeping its stage. `crew_adopt` hands a
    /// released or retired body to another crewmate, and a released body goes on as an ordinary job: the old crewmate's
    /// pin never reaches either, on a new island or on one that still shows it. No store's word: a crew pin is not shown
    /// on a new island and a shown one is left alone until the store answers; a pin given then is settled by that answer.
    /// A standalone training pin is no crewmate's and holds throughout.
    #[test]
    fn crew_pins_follow_the_crew_store_after_the_island_is_made_and_never_outlive_the_owner() {
        use crate::islands::{binding::task_island, names};
        let d = tempfile::tempdir().unwrap();
        let root = Root(d.path().join("fi"));
        let h = Host::new(root.clone(), Some(d.path().join("bindings.json")));
        let id_of = |th: &str| -> String {
            let all: Vec<String> = h.root.all().into_iter().filter(|(_, o)| names::thread_of(o) == Some(th)).map(|(id, _)| id).collect();
            assert_eq!(all.len(), 1, "one island on {th}: {all:?}");
            all[0].clone()
        };
        let shown = |th: &str| -> (String, String) {
            let o = h.root.read(&id_of(th)).unwrap();
            (o["title"].as_str().unwrap_or("").to_owned(), o["titleBy"].as_str().unwrap_or("").to_owned())
        };
        let pinned = |t: &str| (t.to_owned(), names::BY_PINNED.to_owned());
        let reconcile = |th: &str| names::reconcile(&h.root, &id_of(th), th).unwrap();
        // Pinned while each thread is what the store says: two crewmates' bodies and a standalone training job.
        names::set_crewmate("mcp:phone-1", Some("phone"));
        names::set_crewmate("mcp:mac-1", Some("mac"));
        for (th, task, title) in [("mcp:phone-1", "Crew · phone", "Heimdall iPhone"), ("mcp:mac-1", "Crew · mac", "Heimdall Mac"),
                                  ("mcp:train", "Training: Jarvis and mmBERT runs", "Training Jarvis mmBERT")] {
            task_island(&h, th, task, "").unwrap();
            put(&h, &json!({"id": id_of(th), "title": title, "pin_title": true})).unwrap();
        }

        // 1. Production order: the phone's body is lost; the new body's island is made while the store still has no
        // record of it, so it starts under the task title. The store then records it: the next sync pins it, the
        // stage and state it reached stay, and a second pass changes nothing.
        names::set_crewmate("mcp:phone-1", None);
        task_island(&h, "mcp:phone-2", "Crew · phone", "").unwrap();
        assert_ne!(shown("mcp:phone-2").1, names::BY_PINNED, "not the store's word yet");
        // Meanwhile it is named after its current work (Heimdall's title here; the island agent's alike).
        put(&h, &json!({"id": id_of("mcp:phone-2"), "title": "Mac mic hotfix", "stage": "Reading brief"})).unwrap();
        assert!(!reconcile("mcp:phone-2"), "still no record: nothing to change");
        names::set_crewmate("mcp:phone-2", Some("phone"));
        assert!(reconcile("mcp:phone-2"));
        assert_eq!(shown("mcp:phone-2"), pinned("Heimdall iPhone"));
        let o = h.root.read(&id_of("mcp:phone-2")).unwrap();
        assert_eq!((o["stage"].as_str(), o["state"].as_str()), (Some("Reading brief"), Some("running")), "the activity stays the stage's");
        assert!(!reconcile("mcp:phone-2"));

        // 2. Change of owner. The phone's released old body goes on as an ordinary job: its island, still showing the
        // pin, loses it, and nothing of it is kept for the thread.
        assert!(reconcile("mcp:phone-1"));
        assert_eq!(shown("mcp:phone-1"), ("Task".to_owned(), names::BY_TASK.to_owned()), "code's placeholder, for the island agent to name");
        assert_eq!((names::pinned(&h.root, "mcp:phone-1"), names::named(&h.root, "mcp:phone-1")), (None, None));
        assert_eq!(names::crew_pinned(&h.root, "phone").as_deref(), Some("Heimdall iPhone"), "the crewmate keeps its pin");
        // The Mac crewmate retires and `crew_adopt` gives its body to another crewmate with no pin: the existing island
        // and a re-made one show that crewmate's placeholder, never "Heimdall Mac".
        names::set_crewmate("mcp:mac-1", Some("notes"));
        assert!(reconcile("mcp:mac-1"));
        let (t, by) = shown("mcp:mac-1");
        assert_eq!(by, names::BY_TASK);
        assert!(!t.contains("Mac") && !t.is_empty(), "the new owner's placeholder, not the old pin: {t}");
        let id = id_of("mcp:mac-1");
        h.root.remove(&id).unwrap();
        h.bindings.unbind(&id);
        task_island(&h, "mcp:mac-1", "Crew · notes", "").unwrap();
        assert_ne!(shown("mcp:mac-1"), pinned("Heimdall Mac"));
        // An ordinary job started on a thread that once was a body takes no crew pin either.
        assert!(names::pinned_for(&h.root, "mcp:phone-1").is_none());

        // 3. Missing proof: after a restart no crew store answers yet. A crew body's re-made island is not pinned (the
        // pin is not shown on the store's silence), an island showing a pin is left alone, the training pin holds, and
        // a pin Heimdall gives now is kept pending.
        names::set_crew_store(false);
        let id = id_of("mcp:phone-2");
        h.root.remove(&id).unwrap();
        h.bindings.unbind(&id);
        task_island(&h, "mcp:phone-2", "Crew · phone", "").unwrap();
        assert_ne!(shown("mcp:phone-2").1, names::BY_PINNED, "no word, no crew pin");
        assert!(!reconcile("mcp:phone-2"));
        assert!(!reconcile("mcp:train"));
        assert_eq!(shown("mcp:train"), pinned("Training Jarvis mmBERT"));
        assert_eq!(names::pinned_for(&h.root, "mcp:train").as_deref(), Some("Training Jarvis mmBERT"));
        for (th, title) in [("mcp:notes-1", "Notes desk"), ("mcp:job-1", "Side job")] {
            task_island(&h, th, "Crew · notes", "").unwrap();
            put(&h, &json!({"id": id_of(th), "title": title, "pin_title": true})).unwrap();
            assert_eq!(names::pinned_for(&h.root, th).as_deref(), Some(title), "pending: the thread's own pin");
        }

        // 4. Later proof: the store answers. The crew body's island takes its crewmate's pin, keeping its stage; the
        // pending pins settle by the answer (a crewmate's body: that crewmate's pin; no crewmate's: an ordinary pin).
        names::set_crew_store(true);
        put(&h, &json!({"id": id_of("mcp:phone-2"), "stage": "Building"})).unwrap();
        assert!(reconcile("mcp:phone-2"));
        assert_eq!(shown("mcp:phone-2"), pinned("Heimdall iPhone"));
        assert_eq!(h.root.read(&id_of("mcp:phone-2")).unwrap()["stage"], "Building");
        names::set_crewmate("mcp:notes-1", Some("notes"));
        assert!(!reconcile("mcp:notes-1"), "already showing its pin");
        assert_eq!(names::crew_pinned(&h.root, "notes").as_deref(), Some("Notes desk"));
        assert!(!reconcile("mcp:job-1"));
        assert_eq!(names::pinned_for(&h.root, "mcp:job-1").as_deref(), Some("Side job"));
        // Settled: the crew pin now follows the store, the ordinary one does not.
        names::set_crewmate("mcp:notes-1", None);
        assert!(reconcile("mcp:notes-1"));
        assert_ne!(shown("mcp:notes-1").1, names::BY_PINNED);
        assert_eq!(names::pinned_for(&h.root, "mcp:job-1").as_deref(), Some("Side job"));

        // 5. Unpin frees the thread's pin and its crewmate's; the name left behind is the crewmate's ordinary one, which
        // no later owner of the thread gets.
        put(&h, &json!({"id": id_of("mcp:phone-2"), "pin_title": false})).unwrap();
        assert_eq!(shown("mcp:phone-2"), ("Heimdall iPhone".to_owned(), names::BY_AGENT.to_owned()));
        assert_eq!((names::pinned(&h.root, "mcp:phone-2"), names::crew_pinned(&h.root, "phone")), (None, None));
        assert!(!reconcile("mcp:phone-2"), "no pin: nothing to change");
        assert_eq!(names::named(&h.root, "mcp:phone-2").map(|(_, by)| by).as_deref(), Some(names::BY_AGENT));
        names::set_crewmate("mcp:phone-2", Some("mac"));
        assert_eq!(names::named(&h.root, "mcp:phone-2"), None, "the old crewmate's name is not the new owner's");
        // The training pin held through everything.
        assert_eq!(names::pinned_for(&h.root, "mcp:train").as_deref(), Some("Training Jarvis mmBERT"));
        assert_eq!(shown("mcp:train"), pinned("Training Jarvis mmBERT"));
    }

    /// Goals as Toby's file held them on 6 Nov 11:40 (ids and states copied, titles shortened): a goal whose aim was
    /// met, a stale step in hand, a finished step, an open-ended goal, and a step proposal under the finished goal.
    fn goals_of_6_nov(h: &Host) {
        h.root.ensure().unwrap();
        h.root.put("goals", json!({"preset": "todo", "list": "goals", "title": "Goals", "items": [], "goals": [
            {"id": "g-get-a-job", "title": "Get a job", "state": "active", "icon": "briefcase", "tasks": [
                {"id": "t-728cec13", "title": "Apply to mechanic-parts startup job", "state": "now"},
                {"id": "t-90baf5e3", "title": "RINVO CV beauty climb to 9.5", "state": "now"},
                {"id": "t-e05a1507", "title": "RINVO CV PDF and cover letter drafted", "state": "done"}]},
            {"id": "g-ship-arsenal", "title": "Ship Arsenal", "state": "active", "icon": "shippingbox", "tasks": [
                {"id": "t-1fb75168", "title": "Arsenal 1.0.2 published", "state": "done"}]},
            {"id": "g-improve-heimdall-and-arsenal", "title": "Improve Heimdall and Arsenal", "state": "active", "tasks": []}],
            "proposals": [{"id": "t-0000aaaa", "title": "Arsenal 1.0.4 release notes", "kind": "step", "goal": "g-ship-arsenal", "proposed": 1, "front": 1, "shown": 1}]
        }).as_object().unwrap()).unwrap();
    }

    fn goal_of(h: &Host, id: &str) -> Value {
        h.root.read("goals").unwrap()["goals"].as_array().unwrap().iter().find(|g| g["id"] == id).cloned().unwrap()
    }

    /// Bug note 2026-11-06T11-42-43, item 2: plan_edit refused goal ids and step ids ("no item 'g-ship-arsenal' in
    /// Goals' asks, Scheduled or Settled"; "remove t-728cec13 → same error"), so stale steps stayed on screen.
    #[test]
    fn plan_edit_ticks_and_removes_steps_under_a_goal_by_id_or_title() {
        let (_d, h) = host();
        goals_of_6_nov(&h);
        let line = plan_edit(&h, &json!({"action": "remove", "item": "t-728cec13"})).unwrap();
        assert!(line.starts_with("Removed the step 'Apply to mechanic-parts startup job'"), "{line}");
        let job = goal_of(&h, "g-get-a-job");
        assert!(job["tasks"].as_array().unwrap().iter().all(|t| t["id"] != "t-728cec13"));
        // Remembered: neither the Goals job nor a proposal writes it there again.
        let o = h.root.read("goals").unwrap();
        assert!(o["removed"].as_array().unwrap().iter().any(|r| r["title"] == "Apply to mechanic-parts startup job"));
        // By title, and a tick: done, his.
        assert!(plan_edit(&h, &json!({"action": "tick", "item": "RINVO CV beauty climb to 9.5"})).unwrap().starts_with("Ticked"));
        let t = goal_of(&h, "g-get-a-job")["tasks"].as_array().unwrap().iter().find(|t| t["id"] == "t-90baf5e3").cloned().unwrap();
        assert_eq!((t["state"].as_str(), t["ticked"].as_bool()), (Some("done"), Some(true)));
        plan_edit(&h, &json!({"action": "undo", "item": "t-90baf5e3"})).unwrap();
        let t = goal_of(&h, "g-get-a-job")["tasks"].as_array().unwrap().iter().find(|t| t["id"] == "t-90baf5e3").cloned().unwrap();
        assert_eq!((t["state"].as_str(), t.get("ticked")), (Some("now"), None));
        // A finished step stays (the memory); a fragment never picks a finished one.
        assert!(plan_edit(&h, &json!({"action": "remove", "item": "t-e05a1507"})).unwrap_err().to_string().contains("stays"));
        assert!(plan_edit(&h, &json!({"action": "remove", "item": "cover letter drafted"})).unwrap_err().to_string().contains("no item"));
        // A goal is never removed; a step does not move.
        assert!(plan_edit(&h, &json!({"action": "remove", "item": "g-ship-arsenal"})).unwrap_err().to_string().contains("not removed"));
        assert!(plan_edit(&h, &json!({"action": "move", "item": "t-90baf5e3", "list": "scheduled"})).unwrap_err().to_string().contains("stays under its goal"));
        // Asks still work as before.
        plan_edit(&h, &json!({"action": "add", "list": "goals", "item": "Arsenal: pick the icon", "kind": "pick"})).unwrap();
        assert!(plan_edit(&h, &json!({"action": "tick", "item": "Arsenal: pick the icon"})).unwrap().starts_with("Answered"));
    }

    /// A goal finishes only on Toby's words (15 Nov: no "done?" card; Goals take no proposals); undo opens it again.
    #[test]
    fn a_goal_completes_only_on_tobys_words() {
        let (_d, h) = host();
        goals_of_6_nov(&h);
        let e = plan_edit(&h, &json!({"action": "complete", "item": "g-ship-arsenal", "why": "Arsenal 1.0.3 is out and installed"})).unwrap_err().to_string();
        assert!(e.contains("only on Toby's own words"), "{e}");
        assert_eq!(goal_of(&h, "g-ship-arsenal")["state"], "active", "not closed without his words");
        let line = plan_edit(&h, &json!({"action": "complete", "item": "Ship Arsenal", "quote": "Arsenal is shipped, close that goal"})).unwrap();
        assert!(line.starts_with("Finished the goal 'Ship Arsenal'"), "{line}");
        assert_eq!(goal_of(&h, "g-ship-arsenal")["finish_yes"]["quote"], "Arsenal is shipped, close that goal");
        assert!(plan_edit(&h, &json!({"action": "undo", "item": "g-ship-arsenal"})).unwrap().contains("active again"));
        assert_eq!(goal_of(&h, "g-ship-arsenal")["state"], "active");
    }

    /// Toby, 15 Nov 20:52: "you don't propose it, you just actually just add it when I say something". A goal he points
    /// at is added at once from his words (active, his quote as its yes, about and icon kept); without his words it is
    /// refused; propose on Goals (a goal or a step) is refused; nothing queues.
    #[test]
    fn his_words_add_a_goal_at_once_and_goals_take_no_proposals() {
        let (_d, h) = host();
        goals_of_6_nov(&h);
        let line = plan_edit(&h, &json!({"action": "add", "list": "goals", "item": "Ship the website", "about": "The new product site, live",
            "icon": "globe", "quote": "my goal now is to ship the website"})).unwrap();
        assert!(line.starts_with("Added the goal 'Ship the website' to Goals [g-ship-the-website]"), "{line}");
        let g = goal_of(&h, "g-ship-the-website");
        assert_eq!((g["state"].as_str(), g["about"].as_str(), g["icon"].as_str(), g["yes"]["quote"].as_str(), g["tasks"].as_array().map(Vec::len)),
            (Some("active"), Some("The new product site, live"), Some("globe"), Some("my goal now is to ship the website"), Some(0)));
        // The same name again is refused; without his words nothing is added.
        assert!(plan_edit(&h, &json!({"action": "add", "list": "goals", "item": "Ship the website", "quote": "ship the website"})).unwrap_err().to_string().contains("already"));
        let e = plan_edit(&h, &json!({"action": "add", "list": "goals", "item": "Learn Rust"})).unwrap_err().to_string();
        assert!(e.contains("quote their own words") && e.contains("no proposals"), "{e}");
        // Propose on Goals: refused, for a goal and for a step.
        for a in [json!({"action": "propose", "list": "goals", "item": "Learn Rust", "why": "came up"}),
                  json!({"action": "propose", "list": "goals", "item": "Mock interview", "goal": "g-get-a-job"})] {
            assert_eq!(plan_edit(&h, &a).unwrap_err().to_string(), crate::islands::proposals::NO_GOALS);
        }
        // An ask still goes in with its kind; a promise without a time is not a goal.
        assert!(plan_edit(&h, &json!({"action": "add", "list": "goals", "item": "Arsenal: pick the icon", "kind": "pick"})).unwrap().contains("(an ask)"));
        let o = h.root.read("goals").unwrap();
        assert_eq!(o["goals"].as_array().unwrap().len(), 4);
        // show lists goals by name, about and status, never steps or proposals.
        let shown = plan_edit(&h, &json!({"action": "show", "list": "goals"})).unwrap();
        assert!(shown.contains("g-ship-the-website · Ship the website · active · about: The new product site, live"), "{shown}");
        assert!(!shown.contains("RINVO") && !shown.contains("Arsenal 1.0.4 release notes") && !shown.contains("Proposal"), "{shown}");
    }

    /// Review n16: only `add` naming Goals itself (`list: "goals"`) adds a goal. `add` with his words and no list (or the
    /// old "todo") is an ask in Goals, as it was before goals were added from his words.
    #[test]
    fn add_with_a_quote_and_no_list_is_an_ask_not_a_goal() {
        let (_d, h) = host();
        goals_of_6_nov(&h);
        let goals = |h: &Host| h.root.read("goals").unwrap()["goals"].as_array().unwrap().len();
        let before = goals(&h);
        let line = plan_edit(&h, &json!({"action": "add", "item": "Arsenal: sign the build", "quote": "sign the build for me"})).unwrap();
        assert_eq!(line, "Added 'Arsenal: sign the build' to Goals (an ask).");
        let line = plan_edit(&h, &json!({"action": "add", "list": "todo", "item": "Arsenal: pick a name", "quote": "pick a name"})).unwrap();
        assert_eq!(line, "Added 'Arsenal: pick a name' to Goals (an ask).");
        assert_eq!(goals(&h), before, "no goal was added");
        assert!(plan_edit(&h, &json!({"action": "add", "list": "goals", "item": "Ship the website", "quote": "my goal is to ship the website"})).unwrap()
            .starts_with("Added the goal 'Ship the website'"));
        assert_eq!(goals(&h), before + 1);
    }

    /// An open-ended goal is marked ongoing (drawn with a loop) and is never finished; move sets a goal's status line.
    #[test]
    fn an_ongoing_goal_is_marked_by_move_and_never_completes_and_move_sets_its_status() {
        let (_d, h) = host();
        goals_of_6_nov(&h);
        assert!(plan_edit(&h, &json!({"action": "move", "item": "g-improve-heimdall-and-arsenal"})).unwrap_err().to_string().contains("ongoing"));
        let line = plan_edit(&h, &json!({"action": "move", "item": "g-improve-heimdall-and-arsenal", "ongoing": true})).unwrap();
        assert!(line.contains("ongoing (no end)"), "{line}");
        assert_eq!(goal_of(&h, "g-improve-heimdall-and-arsenal")["ongoing"], true);
        assert!(plan_edit(&h, &json!({"action": "complete", "item": "g-improve-heimdall-and-arsenal", "quote": "we are done improving it"})).unwrap_err().to_string().contains("ongoing"));
        assert!(plan_edit(&h, &json!({"action": "show", "list": "goals"})).unwrap().contains("ongoing (no end)"));
        plan_edit(&h, &json!({"action": "move", "item": "g-improve-heimdall-and-arsenal", "ongoing": false})).unwrap();
        assert!(goal_of(&h, "g-improve-heimdall-and-arsenal").get("ongoing").is_none());
        let line = plan_edit(&h, &json!({"action": "move", "item": "g-get-a-job", "status": "Two interviews this week"})).unwrap();
        assert!(line.contains("status 'Two interviews this week'"), "{line}");
        assert_eq!(goal_of(&h, "g-get-a-job")["now"], "Two interviews this week");
        plan_edit(&h, &json!({"action": "add", "list": "goals", "item": "Keep fit", "icon": "figure.run", "ongoing": true, "quote": "keeping fit is a goal, forever"})).unwrap();
        assert_eq!(goal_of(&h, "g-keep-fit")["ongoing"], true);
    }

    #[test]
    fn style_rules_match_the_cli() {
        let o = |v: Value| v.as_object().unwrap().clone();
        assert!(style_problem("x", &o(json!({})), true).unwrap().contains("needs a title"));
        assert!(style_problem("x", &o(json!({"title": "One two three four"})), true).unwrap().contains("has 4"));
        assert!(style_problem("qwen-image", &o(json!({"title": "qwen image"})), true).unwrap().contains("not an id"));
        assert!(style_problem("qwen-image", &o(json!({"title": "Qwen-Image"})), true).is_none());
        assert!(style_problem("x", &o(json!({"stage": "Downloading the weights"})), false).unwrap().contains("one or two"));
        assert!(style_problem("x", &o(json!({"summary": "a\nb"})), false).unwrap().contains("one line"));
        assert!(style_problem("x", &o(json!({"summary": "a".repeat(111)})), false).unwrap().contains("110"));
        assert!(style_problem("x", &o(json!({"summary": "a".repeat(110)})), false).is_none());
    }

    #[test]
    fn plan_edit_sends_running_work_to_a_job_island() {
        let (_d, h) = host();
        let e = plan_edit(&h, &json!({"action": "add", "item": "Voice: ack hold", "list": "todo", "group": "running"})).unwrap_err();
        assert!(e.to_string().contains("islands_put"), "{e}");
    }

    /// Bug note 2026-11-02T23-28-44 (2 Nov 23:28): Toby typed "cool, lets schedule a website work tomorrow" and the relay,
    /// whose tool list predated `quote`, put his words in detail, then tried a proposal object: both were refused, and
    /// neither refusal named a way in. His words opening detail count as the quote; every refusal names the way in,
    /// which since 14 Dec is his own words only (a time suggested aloud first; no proposal, card or click).
    #[test]
    fn a_scheduled_promise_toby_asked_for_goes_in_and_every_refusal_names_the_way_in() {
        let (_d, h) = host();
        h.root.ensure().unwrap();
        let due = "2099-11-03T15:00";
        // No words: refused, and the answer names the quote field and says to suggest the time aloud, never propose it.
        let e = plan_edit(&h, &json!({"action": "add", "list": "scheduled", "item": "Arsenal: website work", "due": due})).unwrap_err().to_string();
        assert!(e.contains("quote field") && e.contains("say the time you suggest") && !e.contains("action propose"), "{e}");
        // A proposal object on Scheduled: the same guidance, not "belong to Goals".
        let e = plan_edit(&h, &json!({"action": "add", "list": "scheduled", "item": "Arsenal: website work", "due": due,
            "proposal": {"text": "Arsenal website work, tomorrow at 15:00?"}})).unwrap_err().to_string();
        assert!(e.contains("say the time you suggest") && !e.contains("belong to Goals"), "{e}");
        // His words at the head of detail, as the relay wrote them at 23:28: in, with his yes recorded.
        let line = plan_edit(&h, &json!({"action": "add", "list": "scheduled", "item": "Arsenal: website work", "due": due,
            "detail": "\"cool, lets scheadule a website work tomorrow\" (Toby, typed 2 Nov; he picked Arsenal's site and 15:00 on the card)"})).unwrap();
        assert!(line.contains("Scheduled"), "{line}");
        let item = h.root.read("scheduled").unwrap()["items"].as_array().unwrap().iter()
            .find(|i| i["title"] == "Arsenal: website work").cloned().unwrap();
        assert_eq!(item["yes"]["quote"], "cool, lets scheadule a website work tomorrow");
        // The quote field itself, and curly quotes in detail, work too; detail without a leading quote does not.
        plan_edit(&h, &json!({"action": "add", "list": "scheduled", "item": "Arsenal: icon pick", "due": due, "quote": "pick the icon at three"})).unwrap();
        plan_edit(&h, &json!({"action": "add", "list": "scheduled", "item": "Arsenal: README", "due": due, "detail": "\u{201c}do the readme then\u{201d}"})).unwrap();
        assert!(plan_edit(&h, &json!({"action": "add", "list": "scheduled", "item": "Arsenal: docs", "due": due, "detail": "Toby wants docs"})).is_err());
        // The detail form is Scheduled's only: Settled's proof takes the quote field alone (fresh review, 3 Nov).
        let e = plan_edit(&h, &json!({"action": "add", "list": "settled", "item": "Release notes", "detail": "\"Release notes\" draft"})).unwrap_err().to_string();
        assert!(e.contains("Settled takes proof"), "{e}");
        // A refused move into Scheduled names move, not add; the example is a placeholder, never words to copy.
        plan_edit(&h, &json!({"action": "add", "list": "goals", "item": "Arsenal: pick a date", "kind": "decide"})).unwrap();
        let e = plan_edit(&h, &json!({"action": "move", "list": "scheduled", "item": "Arsenal: pick a date", "due": due})).unwrap_err().to_string();
        assert!(e.contains("action move") && e.contains("<their exact words>") && !e.contains("action propose"), "{e}");
    }

    #[test]
    fn put_leaves_out_a_picture_that_is_not_there() {
        let (d, h) = host();
        let shot = d.path().join("shot.png");
        std::fs::write(&shot, b"\x89PNG\r\n\x1a\n0000000000").unwrap();
        put(&h, &json!({"id": "phone", "title": "iPhone", "image": shot.to_str().unwrap()})).unwrap();
        let line = put(&h, &json!({"id": "phone", "image": "/Users/x/FloatingIslands/none"})).unwrap();
        assert!(line.ends_with("Image left out: no picture at /Users/x/FloatingIslands/none."), "{line}");
        assert_eq!(h.root.read("phone").unwrap()["image"], shot.to_str().unwrap(), "the good picture stays");
        put(&h, &json!({"id": "phone", "image": ""})).unwrap();
        assert!(!h.root.read("phone").unwrap().contains_key("image"), "an empty path clears it");
    }

    #[test]
    fn put_sets_a_drawable_icon_and_refuses_others() {
        let (_d, h) = host();
        let svg = r#"<svg viewBox="0 0 24 24"><rect x="4" y="2" width="16" height="20" rx="3"/></svg>"#;
        put(&h, &json!({"id": "ipad", "title": "iPad sale", "icon": svg})).unwrap();
        assert_eq!(h.root.read("ipad").unwrap()["icon"], svg);
        assert!(put(&h, &json!({"id": "ipad", "icon": "<svg><script/></svg>"})).unwrap_err().to_string().contains("SF Symbol"));
        put(&h, &json!({"id": "ipad", "icon": "ipad"})).unwrap();
        assert_eq!(h.root.read("ipad").unwrap()["icon"], "ipad");
        put(&h, &json!({"id": "ipad", "icon": ""})).unwrap();
        assert!(!h.root.read("ipad").unwrap().contains_key("icon"));
    }

    #[test]
    fn put_creates_merges_clears_lists_and_stamps() {
        let (_d, h) = host();
        assert_eq!(put(&h, &json!({"id": "tests", "title": "Tests", "stage": "Building", "steps": [{"title": "Build", "state": "now"}]})).unwrap(), "Island 'Tests' added.");
        let o = h.root.read("tests").unwrap();
        assert!(o.contains_key("started") && o.contains_key("updated"));
        assert_eq!(put(&h, &json!({"id": "tests", "state": "done", "steps": []})).unwrap(), "Island 'Tests' updated.");
        let o = h.root.read("tests").unwrap();
        assert!(!o.contains_key("steps") && o.contains_key("ended"));
        assert_eq!(o["stage"], "Building");
        let e = put(&h, &json!({"id": "new", "stage": "Downloading"})).unwrap_err().to_string();
        assert!(e.contains("needs a title") && e.contains("island-style.md"), "{e}");
        assert!(put(&h, &json!({"id": "todo", "title": "To do"})).unwrap_err().to_string().contains("plan_edit"));
    }

    #[test]
    fn put_with_a_thread_binds_once_and_drops_out_of_the_notch() {
        let (_d, h) = host();
        let line = put(&h, &json!({"id": "voices", "title": "Voices", "thread": "th-1"})).unwrap();
        assert_eq!(line, "Island 'Voices' added, following T3 thread th-1.");
        let o = h.root.read("voices").unwrap();
        assert_eq!(o["thread"], json!({"id": "th-1", "title": "Voices"}));
        assert_eq!(o["origin"], json!({"from": "notch"}));
        assert_eq!(h.bindings.get("voices").unwrap().thread, "th-1");
        // The app drops `origin` after the flight; a later put on the same thread does not bring it back.
        h.root.patch("voices", |o| { o.remove("origin"); }).unwrap();
        put(&h, &json!({"id": "voices", "thread": "th-1", "summary": "Two voices left"})).unwrap();
        assert!(!h.root.read("voices").unwrap().contains_key("origin"));
    }

    #[test]
    fn removing_a_report_island_says_which_and_leaves_the_viewer_of_the_same_title() {
        // Bug note 2026-12-12T17-51-44: the Konin job turned into its report island 'Konin offer' (task-best-client)
        // while a viewer of the same page, also 'Konin offer', was open. Removing the job's id answered "Removed 'Konin
        // offer'" and Heimdall opened the page again, thinking the viewer was gone.
        let (d, h) = host();
        let page = d.path().join("konin-premium-offer-2026-12-12");
        std::fs::create_dir_all(&page).unwrap();
        let f = page.join("index.html");
        std::fs::write(&f, "<p>offer</p>").unwrap();
        let job = json!({"title": "Konin offer", "icon": "doc.text", "open": f.to_str().unwrap(), "state": "done"});
        let report = super::super::kept_report::report_island("task-best-client", job.as_object().unwrap(), f.to_str().unwrap(), "mcp:f5f2", 1);
        h.root.put("task-best-client", &report).unwrap();
        view(&h, &json!({"path": f.to_str().unwrap(), "title": "Konin offer"})).unwrap();
        let viewer = "view-index.html";
        assert!(h.root.read(viewer).is_some());
        let line = remove(&h, &json!({"ids": ["task-best-client"]})).unwrap();
        assert_eq!(line, format!("Removed the report island 'Konin offer' (task-best-client). The viewer 'Konin offer' ({viewer}) stays on screen."));
        assert!(h.root.read("task-best-client").is_none());
        assert_eq!(h.root.read(viewer).unwrap()["path"], f.to_str().unwrap(), "the viewer is untouched");
    }

    #[test]
    fn view_and_remove() {
        let (d, h) = host();
        let f = d.path().join("notes.md");
        std::fs::write(&f, "# Hi").unwrap();
        let line = view(&h, &json!({"path": f.to_str().unwrap(), "actions": [{"label": "Do all of it", "action": "do-all"}]})).unwrap();
        // No helper owns this lab folder: nothing is claimed.
        assert_eq!(line, "Not shown: no Islands viewer is running, so 'notes' is not on screen.");
        let o = h.root.read("view-notes.md").unwrap();
        assert_eq!((o["preset"].as_str(), o["expanded"].as_bool()), (Some("viewer"), Some(true)));
        assert_eq!(o["actions"][0]["action"], "do-all");
        assert!(view(&h, &json!({"path": "relative.md"})).unwrap_err().to_string().contains("absolute"));
        assert!(view(&h, &json!({"path": "/nonexistent/x.md"})).unwrap_err().to_string().contains("no file"));
        put(&h, &json!({"id": "a", "title": "Alpha", "thread": "t"})).unwrap();
        assert_eq!(remove(&h, &json!({"ids": ["a", "zzz"]})).unwrap(), "Removed the job island 'Alpha' (a). No island zzz.");
        assert!(h.bindings.get("a").is_none());
        assert_eq!(remove(&h, &json!({"ids": ["view-notes.md", "zzz"]})).unwrap(), "Removed the viewer 'notes' (view-notes.md). No island zzz.");
        // Bug note 2026-11-21T21-07-15: two reports named alike get two viewers; the same one again reuses its own.
        let (a, b) = (d.path().join("jobs"), d.path().join("poland"));
        for p in [&a, &b] { std::fs::create_dir_all(p).unwrap(); std::fs::write(p.join("report.html"), "<p>r</p>").unwrap() }
        view(&h, &json!({"path": a.join("report.html").to_str().unwrap()})).unwrap();
        view(&h, &json!({"path": b.join("report.html").to_str().unwrap()})).unwrap();
        view(&h, &json!({"path": a.join("report.html").to_str().unwrap()})).unwrap();
        assert_eq!(h.root.read("view-report.html").unwrap()["path"], a.join("report.html").to_str().unwrap());
        assert_eq!(h.root.read("view-poland-report.html").unwrap()["path"], b.join("report.html").to_str().unwrap());
    }

    #[test]
    fn viewing_the_same_file_again_stamps_it_so_the_helper_reads_it_anew() {
        let (d, h) = host();
        let f = d.path().join("notes.md");
        std::fs::write(&f, "# One").unwrap();
        view(&h, &json!({"path": f.to_str().unwrap()})).unwrap();
        let first = h.root.read("view-notes.md").unwrap()["updated"].as_f64().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(120));
        std::fs::write(&f, "# Two").unwrap();
        view(&h, &json!({"path": f.to_str().unwrap()})).unwrap();
        assert!(h.root.read("view-notes.md").unwrap()["updated"].as_f64().unwrap() > first, "a second view rewrites the file");
    }

    #[test]
    fn plan_edit_schedules_only_with_a_time_and_tobys_words() {
        let (_d, h) = host();
        let later = chrono::Local::now() + chrono::Duration::days(2);
        let text = later.format("%Y-%m-%dT%H:%M").to_string();
        // No words of his, no promise (14 Dec: never a proposal, a card or a click).
        let e = plan_edit(&h, &json!({"action": "add", "item": "Heimdall: menu revamp", "list": "scheduled", "due": text})).unwrap_err().to_string();
        assert!(e.contains("own words") && e.contains("quote field") && !e.contains("action propose"), "{e}");
        assert!(plan_edit(&h, &json!({"action": "add", "item": "Arsenal: tap", "list": "scheduled", "when": "Fri", "quote": "do the tap friday"})).unwrap_err().to_string().contains("time"));
        assert_eq!(plan_edit(&h, &json!({"action": "add", "item": "Heimdall: menu revamp", "list": "scheduled", "due": text, "quote": "menu revamp on Saturday"})).unwrap(), "Added 'Heimdall: menu revamp' to Scheduled.");
        let it = &h.root.read("scheduled").unwrap()["items"][0];
        assert_eq!((it["due"].as_i64().unwrap(), it["yes"]["by"].as_str()), (plan::due_seconds(&text).unwrap(), Some("voice")));
        assert!(plan_edit(&h, &json!({"action": "add", "item": "Old", "list": "scheduled", "due": "2020-01-01T10:00", "quote": "x y z"})).unwrap_err().to_string().contains("past"));
        assert!(plan_edit(&h, &json!({"action": "add", "item": "X", "list": "todo", "due": text})).unwrap_err().to_string().contains("Scheduled"));
        // A promise moves to another time; a word without a time is refused (no time, no promise).
        let sooner = (later - chrono::Duration::days(1)).format("%Y-%m-%dT%H:%M").to_string();
        plan_edit(&h, &json!({"action": "move", "item": "menu revamp", "due": sooner, "quote": "move the menu revamp a day earlier"})).unwrap();
        assert_eq!(h.root.read("scheduled").unwrap()["items"][0]["due"].as_i64(), Some(plan::due_seconds(&sooner).unwrap()));
        assert!(plan_edit(&h, &json!({"action": "move", "item": "menu revamp", "when": "Sat"})).is_err());
    }

    /// Toby, 14 Dec 22:42: no schedule proposal cards, queued suggestions or clickable acceptance. propose, accept and
    /// decline are refused with the way in and write nothing; the promise goes in only on his words (add with quote).
    #[test]
    fn scheduled_takes_no_proposals_only_his_words_and_settled_takes_only_proof() {
        let (_d, h) = host();
        h.root.ensure().unwrap();
        let later = (chrono::Local::now() + chrono::Duration::days(1)).format("%Y-%m-%dT%H:%M").to_string();
        for a in [json!({"action": "propose", "item": "Release: check model licences", "due": later, "why": "Licences before release"}),
                  json!({"action": "propose", "list": "scheduled", "item": "Release: check model licences", "due": later}),
                  json!({"action": "accept", "item": "licences", "quote": "yes"}),
                  json!({"action": "decline", "item": "licences"})] {
            assert_eq!(plan_edit(&h, &a).unwrap_err().to_string(), crate::islands::proposals::NO_SCHEDULED, "{a}");
        }
        assert!(h.root.read("scheduled").is_none(), "nothing written, nothing queued");
        assert_eq!(plan_edit(&h, &json!({"action": "add", "list": "scheduled", "item": "Release: check model licences", "due": later, "quote": "yes, do the licences tomorrow"})).unwrap(),
            "Added 'Release: check model licences' to Scheduled.");
        let o = h.root.read("scheduled").unwrap();
        assert_eq!((plan::items(&o).len(), o["items"][0]["yes"]["quote"].as_str()), (1, Some("yes, do the licences tomorrow")));
        assert!(crate::islands::proposals::queue(&o).is_empty());
        // A goal comes from his words, at once; a step under it is never proposed.
        plan_edit(&h, &json!({"action": "add", "item": "Get a job", "list": "goals", "icon": "briefcase", "quote": "getting a job is my goal"})).unwrap();
        let gid = h.root.read("goals").unwrap()["goals"][0]["id"].as_str().unwrap().to_owned();
        assert!(plan_edit(&h, &json!({"action": "propose", "item": "Prepare CV drafts", "list": "goals", "goal": gid})).is_err());
        assert!(crate::islands::proposals::queue(&h.root.read("goals").unwrap()).is_empty());
        // Settled: proof or nothing.
        assert!(plan_edit(&h, &json!({"action": "add", "item": "Menu motion", "list": "settled"})).unwrap_err().to_string().contains("proof"));
        assert!(plan_edit(&h, &json!({"action": "add", "item": "Menu motion", "list": "settled", "proof": "merged as 5eadbeef1"})).is_err(), "a commit no repo has");
        assert!(plan_edit(&h, &json!({"action": "add", "item": "Menu motion", "list": "settled", "proof": "all 40 tests passed"})).is_err(), "the agent's word");
        let f = _d.path().join("menu-report.html");
        std::fs::write(&f, "x").unwrap();
        assert_eq!(plan_edit(&h, &json!({"action": "add", "item": "Menu motion", "list": "settled", "proof": format!("report at {}", f.display())})).unwrap(), "Added 'Menu motion' to Settled.");
        assert_eq!(h.root.read("settled").unwrap()["items"][0]["proof"]["kind"], "file");
        // Moving into Settled is refused; into Scheduled it needs his words.
        plan_edit(&h, &json!({"action": "add", "item": "Arsenal: pick the icon", "kind": "pick", "goal": gid})).unwrap();
        assert!(plan_edit(&h, &json!({"action": "move", "item": "pick the icon", "list": "settled"})).is_err());
        assert!(plan_edit(&h, &json!({"action": "move", "item": "pick the icon", "list": "scheduled", "due": later})).unwrap_err().to_string().contains("own words"));
    }

    #[test]
    fn plan_edit_adds_asks_to_goals_moves_ticks_and_removes() {
        let (_d, h) = host();
        h.root.put("goals", json!({"preset": "todo", "list": "goals", "title": "Goals", "items": [],
            "goals": [{"id": "g-arsenal", "title": "Ship Arsenal", "tasks": [{"id": "t-1", "title": "Homebrew tap", "state": "now"}]}]}).as_object().unwrap()).unwrap();
        assert_eq!(plan_edit(&h, &json!({"action": "add", "item": "Arsenal: pick the icon", "kind": "pick", "goal": "g-arsenal"})).unwrap(), "Added 'Arsenal: pick the icon' to Goals (an ask).");
        // Old callers: list todo, a waiting group and a proposal are an ask in Goals.
        assert_eq!(plan_edit(&h, &json!({"action": "add", "item": "Delete caches", "list": "todo", "group": "waiting", "proposal": {"text": "rm -rf ~/x"}})).unwrap(), "Added 'Delete caches' to Goals (an ask).");
        assert!(plan_edit(&h, &json!({"action": "add", "item": "Delete caches", "kind": "approve"})).unwrap_err().to_string().contains("already"));
        assert!(plan_edit(&h, &json!({"action": "add", "item": "X", "goal": "g-nope"})).unwrap_err().to_string().contains("no goal g-nope"));
        let asks = plan::items(&h.root.read("goals").unwrap());
        assert_eq!((asks[0]["kind"].as_str(), asks[0]["goal"].as_str(), asks[0]["asked"].is_i64()), (Some("pick"), Some("g-arsenal"), true));
        assert_eq!((asks[1].get("group"), asks[1]["goal"].as_str()), (None, Some("")), "asks have no group");
        let later = (chrono::Local::now() + chrono::Duration::days(1)).format("%Y-%m-%dT%H:%M").to_string();
        assert!(plan_edit(&h, &json!({"action": "move", "item": "pick the icon", "list": "scheduled", "when": "Tonight"})).is_err(), "no time, no promise");
        assert_eq!(plan_edit(&h, &json!({"action": "move", "item": "pick the icon", "list": "scheduled", "due": later, "quote": "do the icon tomorrow"})).unwrap(), "Moved 'Arsenal: pick the icon' to Scheduled.");
        assert_eq!(plan_edit(&h, &json!({"action": "tick", "item": "Arsenal: pick the icon"})).unwrap(), "Ticked 'Arsenal: pick the icon'.");
        assert_eq!(plan_edit(&h, &json!({"action": "tick", "item": "delete-caches"})).unwrap(), "Answered 'Delete caches'; it left Goals.");
        assert!(plan::items(&h.root.read("goals").unwrap()).is_empty());
        assert_eq!(plan_edit(&h, &json!({"action": "remove", "item": "Arsenal: pick the icon"})).unwrap(), "Removed 'Arsenal: pick the icon' from Scheduled.");
        assert!(plan_edit(&h, &json!({"action": "tick", "item": "nothing"})).unwrap_err().to_string().contains("no item"));
        assert!(plan_edit(&h, &json!({"action": "add", "item": "X", "list": "settled", "kind": "pick"})).unwrap_err().to_string().contains("Goals"));
        // show: the agent reads Goals (ids included), and a list Toby closed comes back on screen.
        h.root.patch("goals", |o| { o.insert("hidden".into(), json!(true)); }).unwrap();
        let shown = plan_edit(&h, &json!({"action": "show", "list": "goals"})).unwrap();
        assert!(shown.starts_with("Goals (on screen):") && shown.contains("g-arsenal · Ship Arsenal") && !shown.contains("Homebrew tap"), "{shown}");
        assert!(!h.root.read("goals").unwrap().contains_key("hidden"));
        assert_eq!(plan_edit(&h, &json!({"action": "show", "list": "settled"})).unwrap(), "Settled (on screen):\nnothing");
    }

    #[test]
    fn a_job_island_carries_what_it_was_sent_to_do_once_and_the_goal_it_serves() {
        let (_d, h) = host();
        h.root.put("goals", json!({"preset": "todo", "list": "goals", "items": [], "goals": [
            {"id": "g-arsenal", "title": "Ship Arsenal", "state": "active", "tasks": [{"id": "t-1", "title": "Promote the allowed models into 1.0", "state": "next"}]},
            {"id": "g-pub", "title": "Ship Heimdall publicly", "state": "active", "tasks": []}]}).as_object().unwrap()).unwrap();
        crate::islands::binding::task_island(&h, "th-1", "Arsenal 1.0: Promote the allowed models into the 1.0 release [heimdall:abc]", "").unwrap();
        let o = h.root.all().into_iter().find(|(_, o)| crate::islands::names::thread_of(o) == Some("th-1")).map(|x| x.1).unwrap();
        assert_eq!((o["sent"].as_str(), o["goal"].as_str()), (Some("Promote the allowed models into the 1.0 release"), Some("g-arsenal")));
        let id = o["id"].as_str().unwrap().to_owned();
        put(&h, &json!({"id": id, "sent": "Something else"})).unwrap();
        assert_eq!(h.root.read(&id).unwrap()["sent"], "Promote the allowed models into the 1.0 release", "written once");
        // A project word alone is no fact: no guess.
        assert_eq!(goal_for(&h.root, "Heimdall: fix the menu"), None);
        assert!(put(&h, &json!({"id": id, "goal": "g-nope"})).is_err());
        put(&h, &json!({"id": id, "goal": "g-pub"})).unwrap();
        assert_eq!(h.root.read(&id).unwrap()["goal"], "g-pub");
    }

    #[test]
    fn goals_show_includes_open_asks_without_step_history() {
        let list = json!({"goals":[{"id":"g","title":"Ship","about":"Release","now":"Review",
            "tasks":[{"title":"Old step","state":"done"}]}],"items":[{"id":"a","title":"Ready?","goal":"g"}]});
        assert_eq!(list_text("goals", list.as_object().unwrap()),
            "Goals (on screen):\n- g · Ship · active · about: Release · now: Review\nAsks:\n- a · Ready? · goal: g");
    }

    /// Review 31 Oct: "todo" names no list; removing it must not hide Goals.
    #[test]
    fn removing_todo_is_refused_and_goals_stay_shown() {
        let (_d, h) = host();
        h.root.put("goals", &crate::goals::ops::fresh()).unwrap();
        let line = remove(&h, &json!({"ids": ["todo"]})).unwrap();
        assert!(line.contains("no such list"), "{line}");
        assert!(!h.root.read("goals").unwrap().contains_key("hidden"));
    }

    // Errors that carry the fix (tool-call study 10 Nov, proposal 6)
    /// "no item 'X'" (11 failures 27 Oct - 10 Nov) now lists the closest items with their ids; the 31 Oct input that
    /// matched nothing says where to look.
    #[test]
    fn no_item_names_the_closest_items_with_their_ids() {
        let (_d, h) = host();
        goals_of_6_nov(&h);
        let e = plan_edit(&h, &json!({"action": "remove", "item": "Mechanic parts job application"})).unwrap_err().to_string();
        assert!(e.contains("closest: 'Apply to mechanic-parts startup job' (t-728cec13)"), "{e}");
        let e = plan_edit(&h, &json!({"action": "tick", "item": "Arsenal release"})).unwrap_err().to_string();
        assert!(e.contains("'Ship Arsenal' (g-ship-arsenal)"), "{e}");
        let e = plan_edit(&h, &json!({"action": "remove", "item": "GitHub: check new apps and key", "list": "todo"})).unwrap_err().to_string();
        assert!(e.starts_with("no item 'GitHub: check new apps and key'"), "{e}");
        assert!(e.contains("no title shares a word; nearest by spelling: ") && e.ends_with("; pass the id or the exact title"), "{e}");
        assert_eq!(e.matches(" (t-").count() + e.matches(" (g-").count(), 3, "three items with their ids: {e}");
    }

    /// Night 1120: a miss that shares no word still names the three nearest items, by spelling, open before done.
    #[test]
    fn a_miss_sharing_no_word_names_the_three_nearest_by_spelling() {
        let (_d, h) = host();
        goals_of_6_nov(&h);
        let e = plan_edit(&h, &json!({"action": "tick", "item": "Arsnal publshed"})).unwrap_err().to_string();
        let names = e.split("nearest by spelling: ").nth(1).unwrap_or_default();
        assert!(names.starts_with("'Ship Arsenal' (g-ship-arsenal), 'Improve Heimdall and Arsenal' (g-improve-heimdall-and-arsenal)"), "{e}");
        assert!(!names.contains("t-1fb75168"), "open items come before the finished step 'Arsenal 1.0.2 published': {e}");
        assert_eq!(names.matches("' (").count(), 3, "{e}");
        // One word shared: that item first, two more by spelling after it.
        let e = plan_edit(&h, &json!({"action": "remove", "item": "Beauty of the cover"})).unwrap_err().to_string();
        assert!(e.contains("closest: 'RINVO CV beauty climb to 9.5' (t-90baf5e3), "), "{e}");
        assert_eq!(e.matches("' (").count(), 3, "{e}");
        // Nothing in the lists at all.
        let (_d2, h2) = host();
        h2.root.ensure().unwrap();
        let e = plan_edit(&h2, &json!({"action": "remove", "item": "anything"})).unwrap_err().to_string();
        assert!(e.ends_with("the plan lists are empty; plan_edit show lists what is there, with ids"), "{e}");
    }

    // ---- load report (night 1120) ----
    fn quick(running: bool) -> LoadWait {
        LoadWait { timeout: std::time::Duration::from_millis(300), poll: std::time::Duration::from_millis(10), helper_running: if running { |_| true } else { |_| false }, all_hidden: || false, show_all: || {}, dark: || None }
    }

    /// Plays the helper: once the island file is written, reports on its `updated` stamp after a short delay.
    fn fake_helper(h: &Host, id: &str, report: Value) -> std::thread::JoinHandle<()> {
        let (island, out) = (h.root.file(id), loaded_report_path(&h.root, id));
        std::thread::spawn(move || {
            let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while std::time::Instant::now() < end {
                if let Some(u) = crate::islands::files::read_object(&island).and_then(|o| o.get("updated").and_then(Value::as_f64)) {
                    std::thread::sleep(std::time::Duration::from_millis(40));
                    let mut r = report.clone();
                    r["updated"] = json!(u);
                    std::fs::create_dir_all(out.parent().unwrap()).unwrap();
                    write_atomic(&out, &r).unwrap();
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        })
    }

    #[test]
    fn view_answers_loaded_only_from_the_viewers_report_on_this_version() {
        let (d, h) = host();
        let f = d.path().join("page.html");
        std::fs::write(&f, "<p>hi</p>").unwrap();
        let a = json!({"path": f.to_str().unwrap(), "title": "Page"});
        let t = fake_helper(&h, "view-page.html", json!({"ok": true, "kind": "html", "failed": [], "js_errors": 0, "visible": true, "at": 1}));
        assert_eq!(view_with(&h, &a, &quick(true)).unwrap(), "Showing 'Page' on screen: loaded.");
        t.join().unwrap();
        // The report left from that view is about the old version: a second view does not take it.
        let line = view_with(&h, &a, &quick(true)).unwrap();
        assert_eq!(line, "Not confirmed: the viewer did not report on 'Page' within 0.3 s (Islands may be off), so it may not be on screen.");
        std::fs::remove_file(h.root.file("view-page.html")).unwrap();
        let t = fake_helper(&h, "view-page.html", json!({"ok": true, "kind": "html", "failed": ["file:///x/a.mp3", "file:///x/b.png?v=2"], "js_errors": 0, "visible": true}));
        assert_eq!(view_with(&h, &a, &quick(true)).unwrap(), "Showing 'Page' on screen: loaded; 2 resources failed: a.mp3, b.png (outside the page's folder or missing).");
        t.join().unwrap();
        assert_eq!(view_with(&h, &a, &quick(false)).unwrap(), "Not shown: no Islands viewer is running, so 'Page' is not on screen.");
    }

    // ---- night1201 viewer (bug note 2026-11-30T18-23-55) ----
    /// 30 Nov 18:23: the viewer loaded the CV but sat closed; islands_view said "Showing". A load the helper cannot see
    /// on screen is "loaded but not visible", with its reason, and never "Showing".
    #[test]
    fn view_never_says_showing_when_the_helper_cannot_see_the_viewer() {
        let (d, h) = host();
        let f = d.path().join("Trichopartner CV.pdf");
        std::fs::write(&f, b"%PDF-1.4").unwrap();
        let a = json!({"path": f.to_str().unwrap(), "title": "Trichopartner CV"});
        let id = format!("view-{}", safe_id("Trichopartner CV.pdf"));
        let t = fake_helper(&h, &id, json!({"ok": true, "kind": "pdf", "failed": [], "js_errors": 0, "visible": false, "why": "it is closed to a pill"}));
        let line = view_with(&h, &a, &quick(true)).unwrap();
        t.join().unwrap();
        assert!(!line.contains("Showing"), "{line}");
        assert_eq!(line, "'Trichopartner CV' loaded but not visible: it is closed to a pill. Call islands_view again, or tell Toby it is not on screen.");
        // A helper from before the visibility report (no `visible`): not claimed either. The first round's report goes
        // too: a new island stamped in the same millisecond would otherwise match it (night 1201, a flaky full check).
        std::fs::remove_file(h.root.file(&id)).unwrap();
        std::fs::remove_file(loaded_report_path(&h.root, &id)).unwrap();
        let t = fake_helper(&h, &id, json!({"ok": true, "kind": "pdf", "failed": [], "js_errors": 0}));
        let line = view_with(&h, &a, &quick(true)).unwrap();
        t.join().unwrap();
        assert!(line.starts_with("'Trichopartner CV' loaded but not visible: this Islands helper does not report whether it is on screen."), "{line}");
    }

    #[test]
    fn applications_refresh_reserves_retries_and_finishes_only_on_matching_receipt() {
        use super::super::{watch, Delivery};
        use std::sync::{Arc, Mutex};
        let (d, h) = host();
        let file = d.path().join("a");
        std::fs::write(&file, b"prior tracker").unwrap();
        view_with(&h, &json!({"path":file}), &quick(false)).unwrap();
        let click = |request: &str| {
            let response = json!({"kind":"report","island":"view-a","action":"applications.refresh",
                "label":"Refresh applications","value":{"path":file,"request":request,"payload":"/fixture/REFRESH.md"}});
            write_atomic(&h.root.responses().join("view-a-100-1-1.json"), &response).unwrap();
            watch::step(&h, &mut None, &|_| {});
            h.root.read("view-a").unwrap()["actionReceipt"].clone()
        };
        assert_eq!(click("11")["status"], "failed");
        let lines = Arc::new(Mutex::new(Vec::new()));
        let copy = lines.clone();
        h.set_deliver(Arc::new(move |_, line| {
            copy.lock().unwrap().push(line.to_owned());
            Delivery::Queued
        }));
        let queued = click("12");
        assert_eq!(queued, json!({"request":"12","action":"html-refresh:12","status":"queued"}));
        assert_eq!(click("12"), queued);
        let reply = |request: &str, status: &str| view_with(&h, &json!({"path":file,"request":request,"status":status}), &quick(false));
        assert!(reply("11", "done").is_err());
        // Simulate interruption between delivery and publishing the dispatch result.
        h.root.patch("view-a", |card| {
            card.get_mut("actionReceipt").unwrap()["action"] = json!("html-pending:12");
        }).unwrap();
        reply("12", "accepted").unwrap();
        assert_eq!(click("13"), json!({"request":"12","action":"html-refresh:12","status":"accepted"}));
        reply("12", "done").unwrap();
        assert_eq!(click("12")["status"], "done");
        let sent = lines.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].contains("applications.refresh") && sent[0].contains("/fixture/REFRESH.md"));
        assert_eq!(std::fs::read_to_string(file).unwrap(), "prior tracker");
    }

    /// Whatever state the viewer island was in (closed, hidden by an old write, never made), islands_view writes it
    /// open and shown with a new stamp, so the helper opens it and reports on this version.
    #[test]
    fn report_delivery_survives_reopen_without_replaying_uncertain_work() {
        use super::super::{watch, Delivery};
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        let (d, h) = host();
        let file = d.path().join("a");
        std::fs::write(&file, b"fixture").unwrap();
        let button = json!({"action":"go","label":"Refresh","target":"heimdall","prompt":"Check fixture"});
        let view = json!({"path":file,"actions":[button]});
        view_with(&h, &view, &quick(false)).unwrap();
        let click = |host: &Host, request: &str| {
            let response = json!({"request":request,"kind":"boundAction","island":"view-a","path":file,"binding":button,"action":"go"});
            write_atomic(&host.root.responses().join("view-a-100-1-1.json"), &response).unwrap();
            watch::step(host, &mut None, &|_| {});
        };
        let receipt = |host: &Host| host.root.read("view-a").unwrap()["actionReceipt"].clone();
        click(&h, "11");
        assert_eq!(receipt(&h)["status"], "failed");
        let calls = Arc::new(AtomicUsize::new(0));
        let attach = |host: &Host| {
            let calls = calls.clone();
            host.set_deliver(Arc::new(move |_, line| {
                assert!(line.contains("Check fixture"));
                if calls.fetch_add(1, Ordering::SeqCst) == 0 { Delivery::Uncertain } else { Delivery::Queued }
            }));
        };
        attach(&h);
        click(&h, "12");
        drop(h);
        let reopened = Host::new(Root(d.path().join("fi")), None);
        attach(&reopened);
        view_with(&reopened, &view, &quick(false)).unwrap();
        click(&reopened, "12");
        click(&reopened, "13");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(receipt(&reopened)["status"], "queued");
        let reply = |request: &str, status: &str| view_with(&reopened, &json!({"path":file,"request":request,"status":status}), &quick(false));
        reply("12", "failed").unwrap();
        click(&reopened, "14");
        reply("14", "accepted").unwrap();
        reply("14", "done").unwrap();
        click(&reopened, "12");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(receipt(&reopened)["status"], "done");
        assert!(reply("12", "failed").is_err());
    }

    #[test]
    fn same_named_views_keep_actions_and_receipts_after_base_closes() {
        let (d, h) = host();
        let paths = ["a/report.html", "b/run/report.html", "c/run/report.html"].map(|p| d.path().join(p));
        let ids = ["view-report.html", "view-run-report.html", "view-run-report.html-2"];
        let open = |i: usize| view_with(&h, &json!({"path":paths[i], "actions":[{
            "action":"go", "label":"Refresh", "target":"heimdall", "prompt":format!("Check {i}")
        }]}), &quick(false)).unwrap();
        for (i, path) in paths.iter().enumerate() {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"fixture").unwrap();
            open(i);
            h.root.patch(ids[i], |o| {
                o.insert("actionReceipt".into(), json!({"request":i.to_string(), "status":"queued"}));
            }).unwrap().unwrap();
        }
        let reply = |i: usize, request: &str| view_with(&h,
            &json!({"path":paths[i], "request":request, "status":"done"}), &quick(false));
        assert!(reply(1, "2").is_err());
        reply(0, "0").unwrap();
        assert!(h.root.remove(ids[0]).unwrap());
        reply(2, "2").unwrap();
        open(2);
        assert!(h.root.read(ids[0]).is_none());
        for i in [1, 2] {
            let card = h.root.read(ids[i]).unwrap();
            assert_eq!(card["path"], json!(paths[i]));
            assert_eq!(card["actions"][0]["prompt"], format!("Check {i}"));
            assert_eq!(card["actionReceipt"]["request"], i.to_string());
            assert_eq!(card["actionReceipt"]["status"], if i == 2 { "done" } else { "queued" });
        }
    }

    #[test]
    fn report_receipts_are_scoped_terminal_and_retryable() {
        let (d,h)=host();
        let file=d.path().join("a");
        std::fs::write(&file,b"fixture").unwrap();
        let button=json!({"action":"go","label":"Refresh","target":"heimdall","prompt":"Check fixture"});
        let view=json!({"path":file,"actions":[button]});
        view_with(&h,&view,&quick(false)).unwrap();
        let click=|id:&str| super::super::responses::handle(&h,json!({"request":id,"kind":"boundAction","island":"view-a","path":file,"binding":button,"action":"go"}).as_object().unwrap());
        let reply=|id:&str,status:&str| view_with(&h,&json!({"path":file,"request":id,"status":status}),&quick(false));
        assert!(click("11").is_some());
        assert!(reply("11","accepted").is_ok());
        assert!(reply("12","done").is_err());
        assert!(reply("11","failed").is_ok());
        assert!(reply("11","done").is_err());
        assert!(click("12").is_some());
        assert!(reply("12","done").is_ok());
        assert!(reply("12","done").is_ok());
        assert!(reply("11","failed").is_err());
    }
    #[test]
    fn view_opens_the_island_from_any_state() {
        let (d, h) = host();
        let f = d.path().join("cv.pdf");
        std::fs::write(&f, b"%PDF-1.4").unwrap();
        let a = json!({"path": f.to_str().unwrap(), "title": "CV"});
        for before in [None, Some(json!({"expanded": false})), Some(json!({"expanded": false, "hidden": true})), Some(json!({"expanded": true}))] {
            if let Some(b) = &before {
                let mut o = b.as_object().unwrap().clone();
                o.insert("preset".into(), json!("viewer"));
                o.insert("path".into(), json!(f.to_str().unwrap()));
                o.insert("updated".into(), json!(now_s() + 100.0));
                h.root.put("view-cv.pdf", &o).unwrap();
            }
            let was = h.root.read("view-cv.pdf").and_then(|o| o.get("updated").and_then(Value::as_f64)).unwrap_or(0.0);
            view_with(&h, &a, &quick(false)).unwrap();
            let o = h.root.read("view-cv.pdf").unwrap();
            assert_eq!((o["expanded"].as_bool(), o["hidden"].as_bool(), o["preset"].as_str()), (Some(true), Some(false), Some("viewer")), "{before:?}");
            assert!(o["updated"].as_f64().unwrap() > was, "a new stamp every time: {before:?}");
        }
    }
    // ---- end night1201 viewer ----

    // ---- night1202 islands (bug note 2026-11-30T23-00-00) ----
    static HIDDEN_HERE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

    /// 30 Nov 22:59: with Show Islands off, islands_view answered "Showing 'Applications' on screen" though every island
    /// was hidden. A viewer Toby asked for must appear: islands_view shows the islands again first, and says so.
    #[test]
    fn view_with_every_island_hidden_shows_them_again_and_says_so() {
        use std::sync::atomic::Ordering;
        let (d, h) = host();
        let f = d.path().join("Applications.md");
        std::fs::write(&f, "# Apps").unwrap();
        let a = json!({"path": f.to_str().unwrap(), "title": "Applications"});
        let wait = LoadWait {
            all_hidden: || HIDDEN_HERE.load(Ordering::SeqCst),
            show_all: || HIDDEN_HERE.store(false, Ordering::SeqCst),
            ..quick(true)
        };
        let t = fake_helper(&h, &format!("view-{}", safe_id("Applications.md")), json!({"ok": true, "kind": "markdown", "failed": [], "js_errors": 0, "visible": true}));
        let line = view_with(&h, &a, &wait).unwrap();
        t.join().unwrap();
        assert!(!HIDDEN_HERE.load(Ordering::SeqCst), "Show Islands is on again");
        assert_eq!(line, "Show Islands turned back on (every island was hidden). Showing 'Applications' on screen: loaded.");
        // Shown already: no word about it.
        let line = view_with(&h, &a, &LoadWait { helper_running: |_| false, ..wait }).unwrap();
        assert_eq!(line, "Not shown: no Islands viewer is running, so 'Applications' is not on screen.");
    }
    // ---- end night1202 islands ----

    // ---- night1203 islands ----
    /// Bug note 2026-12-02T01-59-42: 2 Dec 02:02, islands_view answered "Showing 'Round 6 data' on screen: loaded."
    /// while look found the display asleep or dark. The helper's visible counts only with a display awake and lit.
    #[test]
    fn never_showing_while_the_display_is_dark() {
        let (d, h) = host();
        let f = d.path().join("round6.html");
        std::fs::write(&f, "<p>r6</p>").unwrap();
        let a = json!({"path": f.to_str().unwrap(), "title": "Round 6 data"});
        let id = format!("view-{}", safe_id("round6.html"));
        let t = fake_helper(&h, &id, json!({"ok": true, "kind": "html", "failed": [], "js_errors": 0, "visible": true}));
        let line = view_with(&h, &a, &LoadWait { dark: || Some("the display is asleep or dark".into()), ..quick(true) }).unwrap();
        t.join().unwrap();
        assert!(!line.contains("Showing"), "{line}");
        assert_eq!(line, "'Round 6 data' loaded but not visible: the display is asleep or dark. Call islands_view again, or tell Toby it is not on screen.");
        // Awake again: the same report is "Showing".
        std::fs::remove_file(h.root.file(&id)).unwrap();
        let t = fake_helper(&h, &id, json!({"ok": true, "kind": "html", "failed": [], "js_errors": 0, "visible": true}));
        assert_eq!(view_with(&h, &a, &quick(true)).unwrap(), "Showing 'Round 6 data' on screen: loaded.");
        t.join().unwrap();
    }
    // ---- end night1203 islands ----

    #[test]
    fn report_lines_for_every_outcome() {
        let r = |v: Value| v.as_object().unwrap().clone();
        assert_eq!(report_line("X", &r(json!({"ok": true, "visible": true, "failed": ["file:///p/one%20two.mp3"], "js_errors": 1}))),
            "Showing 'X' on screen: loaded; 1 resource failed: one two.mp3 (outside the page's folder or missing); 1 script error.");
        assert_eq!(report_line("X", &r(json!({"ok": true, "visible": true, "js_errors": 3}))), "Showing 'X' on screen: loaded; 3 script errors.");
        // Bug note 2026-12-15T00-36-27: loaded but nothing drawn is never "Showing".
        let scripted = "it builds its content with scripts, and the viewer runs scripts only for pages in a report folder";
        assert_eq!(report_line("X", &r(json!({"ok": false, "kind": "html", "blank": scripted, "painted": false, "visible": true}))),
            format!("Not shown: 'X' opened blank: {scripted}. The viewer shows that on screen instead of a black page."));
        assert_eq!(report_line("X", &r(json!({"ok": false, "kind": "html", "blank": "the page has nothing visible to show", "visible": false, "why": "it is closed to a pill"}))),
            "Not shown: 'X' opened blank: the page has nothing visible to show.");
        assert!(report_line("X", &r(json!({"ok": true, "visible": true, "painted": true}))).starts_with("Showing 'X' on screen: loaded"));
        assert_eq!(report_line("X", &r(json!({"ok": false, "kind": "pdf", "visible": true}))), "Not shown: the viewer could not open 'X' (pdf).");
        assert_eq!(report_line("X", &r(json!({"ok": false, "kind": "html", "failed": ["file:///p/x.html"]}))), "Not shown: the viewer could not open 'X' (html): x.html.");
        assert_eq!(report_line("X", &r(json!({"ok": true, "kept": true, "visible": true}))), "Showing 'X' on screen: an earlier version is still shown while the new one loads.");
        assert_eq!(report_line("X", &r(json!({"ok": true, "kept": true, "visible": false, "why": "every island is hidden"}))),
            "'X' loaded but not visible: every island is hidden. Call islands_view again, or tell Toby it is not on screen.");
        assert_eq!(report_line("X", &r(json!({"ok": true, "visible": false, "why": "its window is not on screen", "js_errors": 1}))),
            "'X' loaded but not visible: its window is not on screen; 1 script error. Call islands_view again, or tell Toby it is not on screen.");
    }

    /// The report the helper writes (`islands::model::viewer_loaded::report`) parses here, by its stamp only.
    #[test]
    fn the_helpers_report_file_parses_and_must_match_the_stamp() {
        let (_d, h) = host();
        let p = loaded_report_path(&h.root, "view-a b.md");
        assert!(p.ends_with("viewer-loaded/view-a-b.md.json"));
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, r#"{"updated": 1763600000.1, "ok": true, "kind": "markdown", "failed": [], "js_errors": 0, "at": 1763600000.4}"#).unwrap();
        assert!(report_for(&h.root, "view-a b.md", 1763600000.1).is_some());
        assert!(report_for(&h.root, "view-a b.md", 1763600000.2).is_none());
        std::fs::write(&p, "{torn").unwrap();
        assert!(report_for(&h.root, "view-a b.md", 1763600000.1).is_none());
    }
    // ---- end load report ----

    /// A goal named by its title where its id is expected: an ask added for "Get a job" names g-get-a-job.
    #[test]
    fn a_goal_title_stands_for_its_id() {
        let (_d, h) = host();
        goals_of_6_nov(&h);
        assert_eq!(goal_id(&h.root, "ship arsenal"), "g-ship-arsenal");
        assert_eq!(goal_id(&h.root, "g-get-a-job"), "g-get-a-job");
        assert_eq!(goal_id(&h.root, "No such goal"), "No such goal");
        plan_edit(&h, &json!({"action": "add", "list": "goals", "kind": "send", "goal": "Get a job", "item": "Jobs: send the RINVO application"})).unwrap();
        let o = h.root.read("goals").unwrap();
        let ask = plan::items(&o).into_iter().find(|i| i["title"] == "Jobs: send the RINVO application").unwrap();
        assert_eq!(ask["goal"], "g-get-a-job");
        put(&h, &json!({"id": "job-1", "title": "Release notes", "goal": "Ship Arsenal"})).unwrap();
        assert_eq!(h.root.read("job-1").unwrap()["goal"], "g-ship-arsenal");
    }
    // ---- end lane T ----
}
