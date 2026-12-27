//! What a job did lately, how much, and where it is in its plan (bug note 2026-12-07T21-30-06; Toby, 7 Dec 21:29:
//! "they should just have more details … what they actually sent, what tools have they used and stuff like that").
//!
//! Every provider's items (Claude's, Codex's, Antigravity's) become one short rolling log of actions in plain words
//! ("Edited pocket_engine.mm", "Compiled pocket_kernels.metal", "Searched the web for “metal barriers”", "Read 3
//! files"), a count of tool calls beside the files touched, and the plan's current step (a todo list item, Claude's
//! `TodoWrite`, Codex's `update_plan`). Names are file names, never paths or ids; an action like the one before it
//! within `MERGE_S` folds into it ("Read 3 files"), so the log says the work, not each call.

use super::*;
use std::collections::VecDeque;

/// Actions remembered per run (the island writer's `actions`), and the newest the card shows.
pub const ACTIONS: usize = 8;
pub const LOG_ROWS: usize = 3;
/// A file or program name in a log line, at most.
const OBJ_CHARS: usize = 28;
/// A web search's words in a log line, at most.
const QUERY_CHARS: usize = 26;
/// An action like the newest one within this long folds into it.
const MERGE_S: f64 = 600.0;
/// Plan steps the island writer gets.
pub const PLAN_STEPS: usize = 12;

#[derive(Clone, Debug, PartialEq)]
pub struct Action {
    pub at: f64,
    pub kind: &'static str,
    /// The distinct things it acted on (file names, a program, a query), oldest first.
    pub objs: Vec<String>,
    /// How many items folded into it.
    pub n: u32,
    /// Tests passed, for a test run.
    pub passed: Option<u64>,
}

impl Action {
    /// The action as one short line.
    pub fn line(&self) -> String {
        let one = self.objs.first().cloned().unwrap_or_default();
        let many = |verb: &str, noun: &str| -> String {
            match self.objs.len() {
                0 => verb.to_owned(),
                1 => format!("{verb} {one}"),
                2 if self.objs.iter().map(|o| o.chars().count()).sum::<usize>() <= 30 => format!("{verb} {} and {}", self.objs[0], self.objs[1]),
                n => format!("{verb} {n} {noun}"),
            }
        };
        let times = |s: String| if self.n > 1 && self.objs.len() <= 1 { format!("{s} \u{d7}{}", self.n) } else { s };
        match self.kind {
            "edit" => many("Edited", "files"),
            "read" => many("Read", "files"),
            "wrote" => many("Wrote", "files"),
            "looked" => many("Looked at", "pictures"),
            "rendered" => times(format!("Rendered {one}")),
            "fetched" => many("Read", "web pages"),
            "searched" => match self.objs.len() {
                0 => "Searched the web".into(),
                1 => format!("Searched the web for \u{201c}{one}\u{201d}"),
                n => format!("Ran {n} web searches"),
            },
            "grep" => times("Searched the files".into()),
            "listed" => times(if one.is_empty() { "Listed files".into() } else { format!("Listed {one}") }),
            "test" => {
                let base = if self.n > 1 { format!("Ran tests \u{d7}{}", self.n) } else { "Ran tests".to_owned() };
                match self.passed { Some(p) => format!("{base}, {p} passed"), None => base }
            }
            "build" => times(if one.is_empty() { "Built".into() } else { format!("Built {one}") }),
            "compile" => times(format!("Compiled {one}")),
            "commit" => if self.n > 1 { format!("Made {} commits", self.n) } else { "Committed".into() },
            "ran" => times(format!("Ran {one}")),
            "used" => times(format!("Used {one}")),
            "checked" => times(format!("Checked {one}")),
            "called" => times("Called the local API".into()),
            "download" => many("Downloaded", "files"),
            "labelling" => format!("Labelling with {one}"),
            "helper" => if self.n > 1 { format!("Started {} {}s", self.n, if one == "review" { "review" } else { "helper" }) } else { format!("Started a {one}") },
            "git" => times(format!("Ran git {one}")),
            _ => one,
        }
    }
}

/// Adds one action, folded into the newest when it is the same kind of work within `MERGE_S`.
pub fn push(actions: &mut VecDeque<Action>, at: f64, kind: &'static str, obj: Option<String>, passed: Option<u64>) {
    if let Some(last) = actions.back_mut() {
        let lists = matches!(kind, "edit" | "read" | "wrote" | "looked" | "fetched" | "searched" | "download");
        let same = last.kind == kind && at - last.at <= MERGE_S && (lists || last.objs.first() == obj.as_ref() || matches!(kind, "test" | "commit" | "grep" | "helper" | "called"));
        if same {
            last.at = at;
            last.n += 1;
            if let Some(o) = obj { if !last.objs.contains(&o) { last.objs.push(o) } }
            if passed.is_some() { last.passed = passed }
            return;
        }
    }
    actions.push_back(Action { at, kind, objs: obj.into_iter().collect(), n: 1, passed });
    while actions.len() > ACTIONS { actions.pop_front(); }
}

/// A path's file name, at most `OBJ_CHARS`.
pub fn name_of(path: &str) -> String {
    let p = path.trim().trim_matches(|c| c == '"' || c == '\'' || c == ',' || c == '`').trim_end_matches('/');
    clip(p.rsplit('/').next().unwrap_or(p), OBJ_CHARS)
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n { return s.to_owned() }
    format!("{}\u{2026}", s.chars().take(n - 1).collect::<String>().trim_end())
}

/// The string value of the first of `keys` in JSON text that may be cut short (`"key": "value"`, escapes read).
pub fn str_field(s: &str, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| str_values(s, k).into_iter().next().map(|(_, v)| v))
}

/// Every `"key": "value"` in JSON text, with where each value starts.
fn str_values(s: &str, key: &str) -> Vec<(usize, String)> {
    let pat = format!("\"{key}\"");
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = s[from..].find(&pat) {
        let mut j = from + i + pat.len();
        from = j;
        let rest = &s[j..];
        let skip = rest.len() - rest.trim_start().len();
        j += skip;
        if !s[j..].starts_with(':') { continue }
        j += 1;
        let rest = &s[j..];
        j += rest.len() - rest.trim_start().len();
        if !s[j..].starts_with('"') { continue }
        let start = j;
        let mut v = String::new();
        let mut esc = false;
        let mut closed = false;
        for c in s[j + 1..].chars() {
            if esc {
                v.push(match c { 'n' => ' ', 't' => ' ', c => c });
                esc = false;
            } else if c == '\\' { esc = true } else if c == '"' { closed = true; break } else { v.push(c) }
        }
        if closed { out.push((start, v)) }
    }
    out
}

fn status_word(s: &str) -> &'static str {
    match s.trim().to_ascii_lowercase().as_str() {
        "completed" | "complete" | "done" | "finished" => "done",
        "in_progress" | "inprogress" | "running" | "active" | "doing" => "now",
        _ => "todo",
    }
}

/// A todo list item as T3's activity view writes it: an optional explanation, then `[status] step` lines.
pub fn plan_of_list(text: &str) -> Vec<(String, String)> {
    text.lines().filter_map(|l| {
        let l = l.trim();
        let rest = l.strip_prefix('[')?;
        let (st, step) = rest.split_once(']')?;
        let step = step.trim();
        (!step.is_empty()).then(|| (step.to_owned(), status_word(st).to_owned()))
    }).collect()
}

/// Claude's `TodoWrite` input (`todos: [{content, status, activeForm}]`) or Codex's `update_plan` (`plan: [{step,
/// status}]`), from JSON text that may be cut short: each step with the status that follows it.
pub fn plan_of_input(input: &str) -> Vec<(String, String)> {
    let mut steps: Vec<(usize, String)> = str_values(input, "content");
    steps.extend(str_values(input, "step"));
    steps.sort_by_key(|(i, _)| *i);
    let statuses = str_values(input, "status");
    let mut out = Vec::new();
    for (k, (at, step)) in steps.iter().enumerate() {
        let next = steps.get(k + 1).map_or(usize::MAX, |n| n.0);
        // The status inside this step's object: after the step's text, before the next step (or just before it,
        // as JSON keys come in any order).
        let st = statuses.iter().find(|(i, _)| i > at && *i < next)
            .or_else(|| statuses.iter().rev().find(|(i, _)| i < at && k.checked_sub(1).is_none_or(|p| *i > steps[p].0)))
            .map_or("todo", |(_, s)| status_word(s));
        if !step.trim().is_empty() { out.push((step.trim().to_owned(), st.to_owned())) }
    }
    out
}

/// The plan's step in hand: (its number, how many, its words). The step marked in progress, else the first not done
/// once some are done; none when nothing has started or all are done.
pub fn plan_now(plan: &[(String, String)]) -> Option<(usize, usize, String)> {
    let n = plan.len();
    if let Some(i) = plan.iter().position(|(_, s)| s == "now") { return Some((i + 1, n, plan[i].0.clone())) }
    let done = plan.iter().filter(|(_, s)| s == "done").count();
    if done == 0 || done == n { return None }
    plan.iter().position(|(_, s)| s != "done").map(|i| (i + 1, n, plan[i].0.clone()))
}

/// A tool call (a command, a tool, a file change, a web search), not a message or the workspace getting ready.
pub fn is_tool_call(it: &Value) -> bool {
    match it["type"].as_str() {
        Some("command_execution") => it["title"].as_str() != Some("Workspace ready"),
        Some("dynamic_tool" | "file_change" | "web_search" | "file_search" | "todo_list") => true,
        _ => false,
    }
}

const SOURCE_EXT: [&str; 12] = [".mm", ".m", ".c", ".cc", ".cpp", ".cxx", ".swift", ".metal", ".rs", ".cu", ".air", ".s"];

/// Programs that only move around or print: never an action of their own.
const QUIET: [&str; 13] = ["cd", "echo", "export", "set", "true", "sleep", "source", ".", "printf", "pwd", "clear", "wait", "mkdir"];

/// A domain from a URL (`https://docs.rs/x` → `docs.rs`).
fn domain(u: &str) -> Option<String> {
    let rest = u.split_once("://")?.1;
    let d = rest.split(['/', '?', '#']).next()?.trim_start_matches("www.");
    (!d.is_empty()).then(|| clip(d, OBJ_CHARS))
}

/// A command without Codex's shell wrapper (`/bin/zsh -lc '…'`).
pub fn unwrap_shell(c: &str) -> String {
    let t = c.trim();
    for sh in ["/bin/zsh", "/bin/bash", "/bin/sh", "zsh", "bash", "sh"] {
        for f in [" -lc ", " -c "] {
            if let Some(rest) = t.strip_prefix(sh).and_then(|r| r.strip_prefix(f)) {
                let r = rest.trim();
                let inner = r.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')).or_else(|| r.strip_prefix('"').and_then(|x| x.strip_suffix('"'))).unwrap_or(r);
                return inner.to_owned();
            }
        }
    }
    t.to_owned()
}

/// The action a command is, by its signal and its programs.
fn command_action(c: &str, sig: &Sig) -> Option<(&'static str, Option<String>)> {
    let c = &unwrap_shell(c);
    let cmds: Vec<(String, String, Vec<String>)> = commands(c).into_iter().filter(|(p, _, _)| !QUIET.contains(&p.as_str()) && !p.starts_with('#')).collect();
    let first = cmds.first();
    let interp = |p: &str, script: &str| -> String {
        if !script.is_empty() && script != "-" && !script.starts_with('<') { return name_of(script) }
        match p { "python" | "python3" => "a Python script", "node" | "deno" | "bun" => "a Node script", _ => "a shell script" }.to_owned()
    };
    Some(match sig {
        Sig::Test => ("test", None),
        Sig::Build => {
            if let Some((_, _, args)) = cmds.iter().find(|(p, _, _)| COMPILERS.contains(&p.as_str())) {
                let src = args.iter().find(|a| SOURCE_EXT.iter().any(|x| a.ends_with(x))).map(|a| name_of(a));
                return Some(match src { Some(s) => ("compile", Some(s)), None => ("build", None) });
            }
            let pkg = cmds.iter().find_map(|(_, _, a)| a.iter().position(|w| w == "-p" || w == "--package" || w == "-scheme").and_then(|i| a.get(i + 1)).map(|v| name_of(v)));
            ("build", pkg)
        }
        Sig::Commit => ("commit", None),
        Sig::Labelling => ("labelling", first.map(|(p, s, _)| interp(p, s))),
        Sig::Download => {
            let f = c.lines().next().unwrap_or("").split_whitespace().find(|t| { let l = t.to_ascii_lowercase(); DATA_EXT.iter().any(|e| l.ends_with(e)) }).map(name_of);
            let repo = cmds.iter().find(|(p, _, _)| p == "hf" || p == "huggingface-cli").and_then(|(_, _, a)| a.iter().find(|w| w.contains('/') && !w.starts_with('-'))).map(|r| name_of(r));
            ("download", f.or(repo))
        }
        Sig::Edit(p) => (if deliverable(p) || is_draft_path(p) { "wrote" } else { "edit" }, Some(name_of(p))),
        Sig::Draft(p) => ("wrote", Some(name_of(p))),
        Sig::Check(Some(p)) => ("rendered", Some(name_of(p))),
        Sig::Check(None) if is_live_call(c) => ("called", None),
        Sig::Check(None) | Sig::Brief { .. } => ("ran", first.map(|(p, s, _)| interp_or(p, s, &interp))),
        Sig::Research => ("fetched", urls(c).first().and_then(|u| domain(u))),
        Sig::Read => {
            let (p, s, args) = first?;
            match p.as_str() {
                "cat" | "head" | "tail" | "sed" | "less" | "bat" | "wc" | "nl" | "jq" | "awk" | "file" | "stat" | "plutil" | "xxd" | "od" =>
                    ("read", args.iter().rev().find(|a| !a.starts_with('-') && (a.contains('/') || a.contains('.')) && !a.starts_with('\'') && !a.contains('{')).map(|a| name_of(a))),
                "grep" | "rg" | "ag" | "egrep" | "fgrep" => ("grep", None),
                "ls" | "find" | "fd" | "tree" | "du" => ("listed", args.iter().find(|a| !a.starts_with('-') && a.contains('/')).map(|a| name_of(a))),
                "git" => ("git", args.iter().find(|a| !a.starts_with('-')).map(|a| clip(a, 12))),
                _ => ("ran", Some(interp_or(p, s, &interp))),
            }
        }
        _ => return None,
    })
}

fn interp_or(p: &str, s: &str, interp: &dyn Fn(&str, &str) -> String) -> String {
    if matches!(p, "node" | "python" | "python3" | "bash" | "sh" | "zsh" | "deno" | "bun") { interp(p, s) } else { name_of(p) }
}

/// The action an item is, if it is one: what kind of work, and what it acted on.
pub(super) fn action_of(it: &Value, sig: &Sig) -> Option<(&'static str, Option<String>)> {
    let text = it["text"].as_str().unwrap_or("");
    match it["type"].as_str()? {
        "command_execution" => {
            if it["title"].as_str() == Some("Workspace ready") { return None }
            command_action(&split_command(text).0, sig)
        }
        "file_change" => match sig { Sig::Edit(p) if !p.is_empty() => command_action("", sig), _ => None },
        "web_search" => {
            let q = str_values(text, "patterns").into_iter().next().map(|(_, v)| v)
                .or_else(|| text.split_once("\"patterns\"").and_then(|(_, r)| r.split('"').nth(1).map(str::to_owned)));
            Some(("searched", q.map(|q| clip(q.trim(), QUERY_CHARS))))
        }
        "dynamic_tool" => {
            let (n, input) = tool_parts(text);
            let path = str_field(&input, &["file_path", "path", "Path", "notebook_path"]);
            Some(match n.as_str() {
                "WebSearch" => ("searched", str_field(&input, &["query"]).map(|q| clip(q.trim(), QUERY_CHARS))),
                "WebFetch" => ("fetched", str_field(&input, &["url"]).and_then(|u| domain(&u))),
                "Read" if matches!(sig, Sig::Image(_)) => ("looked", path.map(|p| name_of(&p))),
                // Antigravity reading its own background task's log, or asking after it.
                "Read" if path.as_deref().is_some_and(|p| p.contains(".system_generated/tasks/")) => ("checked", Some("a background task".into())),
                "Run manage_task" => ("checked", Some("a background task".into())),
                "Read" | "NotebookRead" => ("read", path.map(|p| name_of(&p))),
                "Grep" | "Glob" | "LS" => ("grep", None),
                "TodoWrite" | "update_plan" | "todo_write" | "ToolSearch" | "Skill" | "TaskStop" => return None,
                _ => match sig {
                    Sig::Brief { review } => ("helper", Some(if *review { "review" } else { "helper" }.into())),
                    Sig::Download => ("download", path.map(|p| name_of(&p))),
                    Sig::Check(Some(p)) => ("rendered", Some(name_of(p))),
                    _ if n.contains("html_preview") || n.contains("html_render") || n.contains("preview_snapshot") => ("checked", Some("the page".into())),
                    _ if n.to_lowercase().contains("screenshot") => ("checked", Some("a screenshot".into())),
                    // A tool by its own short name (`mcp__arsenal__arsenal_run` → "arsenal run").
                    _ => ("used", Some(clip(&n.rsplit("__").next().unwrap_or(&n).replace('_', " "), OBJ_CHARS))),
                },
            })
        }
        _ => None,
    }
}
