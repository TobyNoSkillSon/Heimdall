//! What the T3 tools say to the agent: short plain lines (agent::plain has the rule and Toby's words). Worker replies
//! and questions pass in full; ids the agent must pass back are written out whole.
use serde_json::Value;

/// A worker's title without Heimdall's launch marker (`Title [heimdall:…]`).
pub fn title(raw: &str) -> String {
    let t = raw.find(" [heimdall:").map_or(raw, |i| &raw[..i]).trim();
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// One model option's choices as T3 lists them, each with whether it is the default. Two shapes: the older one
/// (`type`, `options: [{id, isDefault}]`, `currentValue`) and the one since T3's update of 23 Oct (`values: [...]`,
/// `default`). Bug note 2026-10-23T01-29-13: the newer shape read as no choices at all, so `delegate_task` refused
/// `{"effort": "medium"}` with "effort takes one of" and an empty list.
pub fn option_choices(o: &Value) -> Vec<(Value, bool)> {
    if let Some(values) = o["values"].as_array() {
        return values.iter().map(|v| (v.clone(), o["default"] == *v)).collect();
    }
    if o["type"] == "boolean" {
        return vec![(Value::Bool(true), false), (Value::Bool(false), false)];
    }
    let list: Vec<&Value> = o["options"].as_array().into_iter().flatten().collect();
    let marked = list.iter().any(|c| c["isDefault"] == true);
    let current = o["currentValue"].as_str();
    list.iter()
        .filter_map(|c| {
            let id = c["id"].as_str()?;
            Some((Value::String(id.into()), c["isDefault"] == true || (!marked && current == Some(id))))
        })
        .collect()
}
/// A choice as the agent writes it: `medium`, `true`.
pub fn choice_text(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_owned)
}

/// The option ids a model uses for reasoning effort / thinking depth, in preference order.
pub const EFFORT_OPTIONS: [&str; 4] = ["effort", "thought_level", "reasoningEffort", "variant"];

/// Finds the model option entry in `options` that controls reasoning effort / thinking level.
pub fn effort_option(options: &[Value]) -> Option<&Value> {
    EFFORT_OPTIONS.iter().find_map(|id| options.iter().find(|o| o["id"] == *id))
}

/// Validates that `value` is allowed for option `id` given its catalog definition `opt`.
pub fn check_option_value(opt: &Value, id: &str, value: &Value) -> anyhow::Result<()> {
    let choices = option_choices(opt);
    if !choices.is_empty() && choices.iter().all(|(v, _)| v.is_boolean()) {
        anyhow::ensure!(value.is_boolean(), "OPTION_INVALID: {id} takes true or false");
    } else {
        anyhow::ensure!(
            choices.iter().any(|(v, _)| v == value),
            "OPTION_INVALID: {id} takes one of {}",
            choices.iter().map(|(v, _)| choice_text(v)).collect::<Vec<_>>().join("|")
        );
    }
    Ok(())
}

/// Maps a crewmate's `effort` string to the model's supported option (`effort`, `thought_level`,
/// `reasoningEffort`, or `variant`). Returns `Ok(None)` when the catalog lists options without any effort-like
/// option, and falls back to `("effort", effort)` when `options` is `None` (not listed).
pub fn map_effort_option(options: Option<&[Value]>, effort: &str) -> anyhow::Result<Option<(String, Value)>> {
    let Some(list) = options else {
        return Ok(Some(("effort".to_owned(), Value::String(effort.to_owned()))));
    };
    let Some(opt) = effort_option(list) else {
        return Ok(None);
    };
    let id = opt["id"].as_str().unwrap_or("effort");
    let value = Value::String(effort.to_owned());
    check_option_value(opt, id, &value)?;
    Ok(Some((id.to_owned(), value)))
}

/// Extracts the reasoning effort / thinking level string from a `modelSelection.options` object, if any.
pub fn effort_value(options: Option<&Value>) -> Option<&str> {
    let map = options?.as_object()?;
    EFFORT_OPTIONS.iter().find_map(|id| map.get(*id).and_then(Value::as_str).filter(|v| !v.is_empty()))
}

/// The model catalog in one line per usable model: provider, model id and each option's choices, `*` marking the
/// default. These are exactly the values `delegate_task`'s target takes.
pub fn catalog_line(row: &Value) -> String {
    let model = &row["model"];
    let mut line = format!("{} {}", row["provider"].as_str().unwrap_or("?"), model["id"].as_str().unwrap_or("?"));
    let options: Vec<String> = model["options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|o| {
            let id = o["id"].as_str()?;
            let choices: Vec<String> = option_choices(o)
                .iter()
                .map(|(v, default)| if *default { format!("{}*", choice_text(v)) } else { choice_text(v) })
                .collect();
            (!choices.is_empty()).then(|| format!("{id} {}", choices.join("|")))
        })
        .collect();
    if !options.is_empty() {
        line.push_str(" — ");
        line.push_str(&options.join(", "));
    }
    line
}
/// `orchestrator_capabilities` as catalog lines: every model of every enabled provider that can run full access.
pub fn catalog(capabilities: &Value) -> String {
    let mut lines = vec![];
    let mut unusable = vec![];
    for p in capabilities["providers"].as_array().into_iter().flatten() {
        let models: Vec<&Value> = p["models"].as_array().into_iter().flatten().collect();
        let disabled = p["constraints"].as_array().into_iter().flatten().any(|c| c.as_str().is_some_and(|c| c.contains("disabled")));
        let full_access = p["runtimeModes"].is_null() || p["runtimeModes"].as_array().is_some_and(|m| m.iter().any(|x| x == "full-access"));
        if models.is_empty() || disabled {
            continue;
        }
        if !full_access {
            unusable.push(p["providerInstanceId"].as_str().unwrap_or("?").to_owned());
            continue;
        }
        for m in models {
            lines.push(catalog_line(&serde_json::json!({"provider":p["providerInstanceId"],"model":m})));
        }
    }
    let mut out = if lines.is_empty() { "No usable T3 models.".to_owned() } else { format!("provider model — options (* default):\n{}", lines.join("\n")) };
    if !unusable.is_empty() {
        out.push_str(&format!("\nNot usable (no full-access mode): {}.", unusable.join(", ")));
    }
    out
}

/// A task's state in words, from its T3 status and the sub-agents and background commands it still waits on.
pub fn task_state(status: &str, agents: usize, commands: usize) -> String {
    let waiting = match (agents, commands) {
        (0, 0) => None,
        (a, 0) => Some(format!("waiting on {a} sub-agent{}", if a == 1 { "" } else { "s" })),
        (0, c) => Some(format!("waiting on {c} background command{}", if c == 1 { "" } else { "s" })),
        (a, c) => Some(format!("waiting on {a} sub-agent{} and {c} background command{}", if a == 1 { "" } else { "s" }, if c == 1 { "" } else { "s" })),
    };
    match status {
        "preparing" | "queued" | "starting" | "running" => "working".into(),
        "waiting" => "waiting for an answer or approval".into(),
        "completed" => waiting.unwrap_or_else(|| "done".into()),
        "idle" => waiting.unwrap_or_else(|| "idle".into()),
        other => other.into(),
    }
}
/// One task of `task_status`: the id to pass back, then what tells tasks apart.
pub fn task_line(id: &str, title: Option<&str>, state: &str, model: &str) -> String {
    let mut parts = vec![id.to_owned()];
    if let Some(t) = title.map(self::title).filter(|t| !t.is_empty()) {
        parts.push(format!("'{t}'"));
    }
    parts.push(state.to_owned());
    if !model.is_empty() {
        parts.push(model.to_owned());
    }
    parts.join(" · ")
}

/// How long ago an RFC 3339 time was, in words ("just now", "5 min ago", "3 h ago", "2 days ago").
pub fn ago(iso: &str, now_ms: u64) -> Option<String> {
    let at = chrono::DateTime::parse_from_rfc3339(iso).ok()?.timestamp_millis().max(0) as u64;
    let s = now_ms.saturating_sub(at) / 1000;
    Some(match s {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", s / 60),
        3600..=172_799 => format!("{} h ago", s / 3600),
        _ => format!("{} days ago", s / 86_400),
    })
}
/// An RFC 3339 time as local `HH:MM`.
pub fn clock(iso: &str) -> Option<String> {
    Some(chrono::DateTime::parse_from_rfc3339(iso).ok()?.with_timezone(&chrono::Local).format("%H:%M").to_string())
}

/// The notice a finished task sends: who, how it ended, and its reply in full when the notice stays within `budget`
/// bytes (`notice_reply_budget`), else a pointer to `task_status`. `budget` 0 is the short form. `still` says what it
/// still waits on (`still`: a held turn delivered at its hold limit).
pub fn finished(task: &str, title: Option<&str>, state: &str, reply: Option<&str>, budget: usize) -> String {
    finished_with(task, title, state, reply, budget, None)
}
pub fn finished_with(task: &str, title: Option<&str>, state: &str, reply: Option<&str>, budget: usize, still: Option<&str>) -> String {
    let who = match title.map(self::title).filter(|t| !t.is_empty()) {
        Some(t) => format!("Task '{t}' ({task})"),
        None => format!("Task {task}"),
    };
    ended(&who, &format!("task_status {{taskId: \"{task}\"}}"), state, reply, budget, still)
}
/// Review of fa3ed5fb3: the end of the relay's notice of an approval. Only the user can give it, in T3, and the island
/// no longer has a button that opens the thread, so the relay is told to open it for them (`app_link`, else the id).
pub fn approval_in_t3(thread: &str, link: Option<&str>) -> String {
    let user = agent::identity::user();
    match link {
        Some(l) => format!("Only {user} can approve it, in T3 itself, and no island button opens it: tell them and open the thread for them with `open \"{l}\"`."),
        None => format!("Only {user} can approve it, in T3 itself, and no island button opens it: tell them and open thread {thread} in T3 Code for them."),
    }
}
/// Review of fa3ed5fb3: a task's state while Heimdall's message waits for its background work (`held_sends`).
pub const HELD_STATE: &str = "waiting for its background work to end, Heimdall's message held";
/// Bug note 2026-12-12T19-53-52: the answer to a send that waits behind messages T3 refused while the task's session
/// still runs background agents or commands.
pub fn held_send(task: &str) -> String {
    format!("Held for {task}: T3 refuses new turns there while its session still runs background agents or commands, so this message waits with the earlier one and Heimdall sends it when that work ends. The task has not failed; end your turn.")
}
/// The notice when held messages waited `hours` and the task's background work still runs (`holds`: what it waits on).
pub fn held_send_expired(task: &str, title: Option<&str>, hours: u64, holds: Option<&str>) -> String {
    let who = match title.map(self::title).filter(|t| !t.is_empty()) {
        Some(t) => format!("Task '{t}' ({task})"),
        None => format!("Task {task}"),
    };
    let what = holds.map(|h| format!(" ({h})")).unwrap_or_default();
    format!("{who} did not get Heimdall's message: T3 refuses new turns while its session still runs background agents or commands{what}, and after {hours} h they still run. The task has not failed. Send the message again later, or stop that work (task_cancel) first.")
}
/// The notice for a run of someone else's thread that Heimdall sent a message into (day review T1, 
/// "if I have to wake you up and then tell you to read it and then tell you to answer it like that's just stupid").
pub fn watched(thread: &str, title: Option<&str>, state: &str, reply: Option<&str>, budget: usize, still: Option<&str>) -> String {
    let who = match title.map(self::title).filter(|t| !t.is_empty()) {
        Some(t) => format!("Thread '{t}' ({thread}), which you sent a message,"),
        None => format!("Thread {thread}, which you sent a message,"),
    };
    ended(&who, &format!("t3_thread_read {{threadId: \"{thread}\", last: 1}}"), state, reply, budget, still)
}
/// Opus review 15 Dec, finding 2: how a completed run that reported nothing (no reply text, or only `NO_REPLY`) ends
/// in its notice: never "completed" as if it had succeeded, never the silence token itself.
pub const NO_OUTCOME: &str = "ended without reporting an outcome";
fn ended(who: &str, read: &str, state: &str, reply: Option<&str>, budget: usize, still: Option<&str>) -> String {
    let still = still.map(|s| format!(" {s}")).unwrap_or_default();
    match reply.map(str::trim).filter(|r| !r.is_empty() && !silent_crew_reply(r)) {
        None if state == "completed" => format!("{who} {NO_OUTCOME}.{still}"),
        None => format!("{who} {state} with no reply text.{still}"),
        Some(r) if r.len() > notice_reply_budget(budget) => format!(
            "{who} {state}.{still} Its reply is {} KB, too long for a notice; read it with {read}.",
            r.len().div_ceil(1024)
        ),
        Some(r) => format!("{who} {state}.{still} {}:\n\n{r}", if state == "completed" { "Final reply" } else { "Last reply" }),
    }
}
/// Lane S (night 10–11 Nov): a notice with one more line after its reply.
pub fn with_line(notice: &str, line: &str) -> String {
    format!("{notice}\n\n{line}")
}
/// Bug note 2026-11-12T00-19-55: the line of a finished task kept open because tasks it started with T3's own
/// `delegate_task` still run: T3 wakes it with their results, so it is neither archived nor cancelled meanwhile.
pub fn waits_on_delegated(titles: &[String]) -> String {
    let names: Vec<String> = titles.iter().map(|t| format!("'{}'", t.replace(['\'', '\n'], " ").trim())).collect();
    let (what, rest) = if names.len() == 1 { ("task", "runs, and it closes itself once that is done: T3 wakes it with the result") } else { ("tasks", "run, and it closes itself once they are done: T3 wakes it with their results") };
    format!("It stays open while its delegated {what} {} still {rest}, so no task_cancel.", names.join(", "))
}
/// Bug note 2026-12-09T22-56-58: a finished task kept open for the watcher processes it left running.
pub fn waits_on_watchers(names: &str) -> String {
    format!("It stays open while the watcher it left running still runs ({names}): closing it would stop that. It closes itself once the watcher exits, or after 24 hours, so no task_cancel.")
}
/// Bug note 2026-12-15T00-24-48: a finished task kept open only because an app it opened still runs (closing the task
/// would quit the app). Nothing of the task still works.
pub fn open_for_apps(names: &str) -> String {
    format!("It is done; it only stays open in T3 while {names}, which it opened, is still running, since closing it would quit that app. It closes itself once the app quits, so no task_cancel.")
}
/// Bug note 2026-12-09T22-56-58: a task closed although a watcher it left running still runs, past its 24 hours.
pub fn watcher_outlived(title: &str, names: &str) -> String {
    format!("Task '{title}' closed: the watcher it left running ({names}) outlived its 24 hours, so the task no longer waits for it. Closing the task may have stopped it.")
}
/// Review 22 Nov S5: a finished turn whose thread T3 still holds for its own work (`threads::holds_work`).
pub fn waits_on_held(work: &str) -> String {
    format!("It stays open ({work}) and closes itself once that is done, so no task_cancel.")
}
/// What a result delivered at its hold limit still waits on: sub-agents still working (or waiting on a question) and
/// background work left running. None when nothing is left.
pub fn still(agents: &[String], background: &[String]) -> Option<String> {
    still_with(agents, background, &[])
}
/// `still`, and background commands nothing can check (`unchecked`: no output file known), named without claiming
/// they run (night pass 3, 21 Oct 04:00: four commands that had finished were reported as still running).
pub fn still_with(agents: &[String], background: &[String], unchecked: &[String]) -> Option<String> {
    let mut parts = vec![];
    if !agents.is_empty() {
        let names: Vec<String> = agents.iter().map(|a| format!("'{}'", a.replace(['\'', '\n'], " ").trim())).collect();
        let (one, more) = (names.len() == 1, names.join(", "));
        parts.push(format!("It is still waiting on sub-agent{} {more}; a later result may follow.", if one { "" } else { "s" }));
    }
    if !background.is_empty() {
        parts.push(format!("It still has background work running: {}.", background.join("; ")));
    }
    if !unchecked.is_empty() {
        parts.push(format!("Heimdall cannot check whether its background work still runs: {}.", unchecked.join("; ")));
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}
/// Bug note 2026-11-18T15-03-35: background commands Claude stopped before they finished (their output ends
/// "[killed]"). A session restart kills them (a move to another account or model, T3 restarting the provider), and
/// T3 then starts no turn for them, so the task that waited on them is never woken.
pub fn killed(labels: &[String]) -> String {
    let one = labels.len() == 1;
    format!(
        "Its background {} killed before {} finished, so nothing will wake the task for {}: {}. Moving a task to another account or model, or T3 restarting it, ends its session and kills its background work; send it a message to run it again.",
        if one { "command was" } else { "commands were" },
        if one { "it" } else { "they" },
        if one { "it" } else { "them" },
        labels.join("; ")
    )
}
/// Bug note 2026-10-24T23-34-21: a turn's last words when it failed on its provider's sign-in (Claude's "Failed to
/// authenticate: OAuth session expired and could not be refreshed", an expired or revoked token, a 401): that text
/// in one line, at most 160 characters. Anything else, including a spent quota, is None.
pub fn auth_failure(reply: &str) -> Option<String> {
    // ---- night1201 network ---- a sign-in that failed because the network dropped is the network's (bug note
    // 2026-11-30T16-06-00).
    if agent::net::is_network_drop(reply) { return None; }
    const SIGNS: [&str; 11] = [
        "failed to authenticate",
        // Bug note 2026-11-29T07-16-27: T3's own wording for Claude ("Claude could not authenticate. For subscription
        // login, run `claude auth login` ..."), and a revoked login.
        "claude could not authenticate",
        "login reached its time limit",
        "oauth token revoked",
        "oauth session expired",
        "could not be refreshed",
        "oauth token has expired",
        "authentication_error",
        "invalid api key",
        "please run /login",
        "401 unauthorized",
    ];
    let low = reply.to_lowercase();
    if !SIGNS.iter().any(|s| low.contains(s)) {
        return None;
    }
    let line = reply.lines().map(str::trim).find(|l| SIGNS.iter().any(|s| l.to_lowercase().contains(s))).unwrap_or(reply.trim());
    Some(crate::client::bounded_text(line, 160))
}
/// Why a failed run's account cannot serve at all, so continuing it there is a wasted turn (bug note
/// 2026-11-29T07-16-27).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Down { Quota, SignIn, Ended, CannotStart, Failing,
    // ---- night1130 relay-switch ---- bug note 2026-11-30T07-24-00 item 1: a payment past due ("Claude Code can't use
    // your Claude subscription, usually because a payment is past due"), read as `Failing` on 30 Nov 06:44, so the dead
    // account was tried again for 24 s and Toby heard only "did not answer". Last, so older saved states still read.
    Billing,
    // ---- night1201 network ---- bug note 2026-11-30T16-06-00: the network dropped ("Can't reach the API server
    // (ENOTFOUND)"), not the account. Never gone, never a reason to check accounts, switch, or retry into a dead network:
    // the relay waits for the host to answer (`agent::net`). Last, so older saved states still read.
    Network,
}
// ---- night1130 relay-switch ----
impl Down {
    /// The account cannot serve at all (`agent::accounts::GoneReason`): no retry there, no check of it to resume on; the
    /// switch card comes at once with the real reason. Toby, 29 Nov 07:16: "quotas get to zero or the authentication
    /// disappears, then you detect it and Heimdall as a program proposes me: okay, what do you want me to switch to?"
    pub fn gone(self) -> bool { matches!(self, Down::Quota | Down::SignIn | Down::Ended | Down::Billing) }
}
// ---- end night1130 relay-switch ----
/// `Down` by a failed run's (or check's) own text; never for a working reply. `Failing`: none of the certain ones.
pub fn down(text: &str) -> Down {
    // ---- night1201 network ---- a drop first: its text is never an account's (`agent::accounts::gone_reason`).
    if agent::net::is_network_drop(text) { return Down::Network; }
    let low = text.to_lowercase().replace('\u{2019}', "'");
    let any = |words: &[&str]| words.iter().any(|w| low.contains(w));
    if any(&["subscription has ended", "subscription ended", "subscription has expired", "subscription expired", "subscription is not active",
             "subscription is inactive", "subscription was cancelled", "subscription was canceled", "no active subscription", "does not have access to claude"]) { return Down::Ended; }
    // ---- night1130 relay-switch ---- one classifier for every dead account (`agent::accounts::gone_reason`).
    if agent::accounts::gone_reason(text) == Some(agent::accounts::GoneReason::Billing) { return Down::Billing; }
    if text.lines().any(|l| crate::harness::usage_limit(l).is_some()) || agent::limits::parse(text, 0).is_some() { return Down::Quota; }
    if auth_failure(text).is_some()
        || any(&["oauth token has been revoked", "not logged in", "not signed in", "sign in again", "log in again", "please log in", "please sign in",
                 "refresh token was revoked", "refresh token was already used", "refresh token has expired", "token_expired", "login expired", "login has expired"]) { return Down::SignIn; }
    if any(&["before it started", "exited with code 127", "executable not found", "provider session failed to open"])
        || (low.contains("failed to open") && low.contains("provider session")) { return Down::CannotStart; }
    // ---- night1130 relay-switch ---- what the shared classifier knows beyond the lists above.
    match agent::accounts::gone_reason(text) {
        Some(agent::accounts::GoneReason::Quota) => return Down::Quota,
        Some(agent::accounts::GoneReason::SignIn) => return Down::SignIn,
        _ => {}
    }
    Down::Failing
}
// Bug note 2026-11-21T20-25-31: notices no longer end with "Tell Toby only what they need to know; if nothing here
// needs them, your whole reply is NO_REPLY." (65 of 230 relay messages on 21 Nov carried it). Heimdall's prompt says it
// once (prompt/heimdall.md, "## Each message").
/// The line of a finished task that does not close itself because its reply waits on the user (closing is the rule and
/// goes unsaid; staying open is said).
pub fn waits_open() -> String { format!("It stays open: its reply waits on {}.", agent::identity::user()) }
/// The reply bytes a notice of `notice_budget` bytes (`Actions::notice_budget`, from the live agent message limit)
/// may paste: the budget less room for the notice's own lines. A larger reply is pointed to instead: Heimdall's
/// harness rejects a message above half its context window in bytes (64 KB at the smallest context setting,
/// bridge/startup.rs). Reading it pages instead.
pub fn notice_reply_budget(notice_budget: usize) -> usize {
    notice_budget.saturating_sub(1024)
}

/// A pending T3 question in full: each question with its options, and the ids an answer needs.
pub fn question(q: &Value) -> String {
    let parts: Vec<String> = q["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|x| {
            let mut s = String::new();
            if let Some(h) = x["header"].as_str().filter(|h| !h.trim().is_empty()) {
                s.push_str(&format!("{h}: "));
            }
            s.push_str(x["question"].as_str().unwrap_or("").trim());
            let options: Vec<String> = x["options"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|o| {
                    let label = o["label"].as_str().or_else(|| o.as_str())?;
                    Some(match o["description"].as_str().filter(|d| !d.trim().is_empty()) {
                        Some(d) => format!("{label} ({d})"),
                        None => label.to_owned(),
                    })
                })
                .collect();
            if !options.is_empty() {
                s.push_str(&format!(" Options: {}.", options.join(" / ")));
            }
            if x["multiSelect"] == true {
                s.push_str(" Several options may be picked.");
            }
            if x["allowCustomAnswer"] == true {
                s.push_str(" A custom answer is allowed.");
            }
            if let Some(id) = x["id"].as_str() {
                s.push_str(&format!(" [question {id}]"));
            }
            s
        })
        .collect();
    if parts.is_empty() {
        return agent::plain::render(q);
    }
    parts.join("\n")
}

/// A JSON Schema as one line per argument (`*` = required), nested objects indented. For `t3_tools {tool}`.
pub fn schema(s: &Value) -> String {
    let mut out = vec![];
    properties(s, 1, &mut out);
    out.join("\n")
}
fn properties(s: &Value, depth: usize, out: &mut Vec<String>) {
    let Some(props) = s["properties"].as_object() else { return };
    let required: Vec<&str> = s["required"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    for (name, p) in props {
        let star = if required.contains(&name.as_str()) { "*" } else { "" };
        let mut line = format!("{}{name}{star}: {}", "  ".repeat(depth), kind(p));
        if let Some(d) = p["description"].as_str().filter(|d| !d.trim().is_empty()) {
            line.push_str(&format!(" — {}", d.split_whitespace().collect::<Vec<_>>().join(" ")));
        }
        out.push(line);
        let object = object_of(p);
        if let Some(o) = object {
            properties(o, depth + 1, out);
        }
    }
}
/// The object schema whose fields belong under a property: itself, its array items, or its non-null alternative.
fn object_of(p: &Value) -> Option<&Value> {
    if p["properties"].is_object() {
        return Some(p);
    }
    if p["items"]["properties"].is_object() {
        return Some(&p["items"]);
    }
    for key in ["anyOf", "oneOf"] {
        let objects: Vec<&Value> = p[key].as_array().into_iter().flatten().filter(|a| a["properties"].is_object() || a["items"]["properties"].is_object()).collect();
        if objects.len() == 1 {
            return object_of(objects[0]);
        }
    }
    None
}
fn kind(p: &Value) -> String {
    if let Some(values) = p["enum"].as_array() {
        return values.iter().map(|v| v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string())).collect::<Vec<_>>().join("|");
    }
    if let Some(c) = p.get("const") {
        return format!("exactly {}", c.as_str().map(str::to_owned).unwrap_or_else(|| c.to_string()));
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(alternatives) = p[key].as_array() {
            let mut kinds: Vec<String> = alternatives.iter().filter(|a| a["type"] != "null").map(kind).collect();
            kinds.dedup();
            let nullable = alternatives.iter().any(|a| a["type"] == "null");
            return format!("{}{}", kinds.join(" or "), if nullable { " or null" } else { "" });
        }
    }
    let types: Vec<&str> = match &p["type"] {
        Value::String(t) => vec![t.as_str()],
        Value::Array(list) => list.iter().filter_map(Value::as_str).collect(),
        _ => vec![],
    };
    let nullable = types.contains(&"null");
    let mut base = match types.iter().find(|t| **t != "null").copied() {
        Some("array") => format!("list of {}", if p["items"].is_object() { kind(&p["items"]) } else { "values".into() }),
        Some("object") if !p["properties"].is_object() => match &p["additionalProperties"] {
            Value::Object(_) => format!("map of {}", kind(&p["additionalProperties"])),
            _ => "object".into(),
        },
        Some(t) => t.to_owned(),
        None => "any".into(),
    };
    let bound = |lo: &str, hi: &str| match (p[lo].as_f64(), p[hi].as_f64()) {
        (Some(a), Some(b)) => Some(format!("{a}–{b}")),
        (Some(a), None) => Some(format!("≥{a}")),
        (None, Some(b)) => Some(format!("≤{b}")),
        _ => None,
    };
    if let Some(b) = bound("minimum", "maximum").or_else(|| bound("minLength", "maxLength").map(|b| format!("{b} chars"))) {
        base.push_str(&format!(" {b}"));
    }
    if nullable {
        base.push_str(" or null");
    }
    base
}

/// Of the approval cards still waiting in a thread's activity, how many wait on a tool call that has not run; None when
/// no waiting card is in `items`. A card's id ends `native-request%3A<tool call id>%3A<uuid>`, the tool call's own
/// item `native-item:<tool call id>`: a completed or failed item means the prompt was answered (by Heimdall's
/// permission hook) and T3 just never closed the card.
pub fn open_approvals(items: &[serde_json::Value]) -> Option<usize> {
    let tool_call = |id: &str| id.rsplit_once("native-request%3A").and_then(|(_, rest)| rest.split("%3A").next()).map(str::to_owned);
    let ran = |call: &str| items.iter().any(|i| {
        i["type"] != "approval_request"
            && i["itemId"].as_str().is_some_and(|id| id.ends_with(&format!("native-item:{call}")))
            && matches!(i["status"].as_str(), Some("completed" | "failed"))
    });
    let waiting: Vec<&serde_json::Value> = items.iter().filter(|i| i["type"] == "approval_request" && i["status"] == "waiting").collect();
    if waiting.is_empty() { return None; }
    Some(waiting.iter().filter(|i| i["itemId"].as_str().and_then(tool_call).is_none_or(|c| !ran(&c))).count())
}

/// The tool call id an approval card waits on (`native-request%3A<tool call id>%3A<uuid>`), if its id carries one.
pub fn approval_call(card_id: &str) -> Option<String> {
    card_id.rsplit_once("native-request%3A").and_then(|(_, rest)| rest.split("%3A").next()).filter(|c| !c.is_empty()).map(str::to_owned)
}

/// Whether a thread whose T3 count holds `counted` approvals (its `pendingRequestCount` less its listed questions)
/// really waits on one, and the first waiting card whose tool call has not run (its item id), if one is in `items`.
/// A wait: a waiting card whose call has not run, or more approvals counted than cards the hook already answered (bug
/// note 2026-11-04T18-30-26: one answered card in view must not hide a second prompt, say a sub-agent's, whose card is
/// not in this thread's activity). No waiting card at all is no wait (bug notes 2026-11-17T10-49-51, 18-55-03, and
/// 16 Nov 21:52: three phantom approval notices on full-access threads, each at the end of a turn whose last item was
/// its checkpoint). T3's count is every pending runtime request, not only approvals (dynamic tool calls, input and
/// sign-in requests too), and T3 marks a finished turn's run "waiting" while it finalises it, before "completed"
/// (`writeFinalRunEvents`); a real approval always has its `approval_request` card.
pub fn approval_wait(items: &[serde_json::Value], counted: u64) -> (bool, Option<String>) {
    let (open, answered) = waiting_cards(items);
    let card = open.first().and_then(|i| i["itemId"].as_str()).map(str::to_owned);
    let any = !open.is_empty() || !answered.is_empty();
    (!open.is_empty() || (any && counted > answered.len() as u64), card)
}

/// The approval cards still waiting in `items`: those whose call has not run, and those already answered.
fn waiting_cards(items: &[serde_json::Value]) -> (Vec<&serde_json::Value>, Vec<&serde_json::Value>) {
    let ran = |call: &str| items.iter().any(|i| {
        i["type"] != "approval_request"
            && i["itemId"].as_str().is_some_and(|id| id.ends_with(&format!("native-item:{call}")))
            && matches!(i["status"].as_str(), Some("completed" | "failed"))
    });
    items.iter().filter(|i| i["type"] == "approval_request" && i["status"] == "waiting")
        .partition(|i| i["itemId"].as_str().and_then(approval_call).is_none_or(|c| !ran(&c)))
}

/// Whether all `counted` requests are leftovers: answered cards in `items` account for each, and none is open
/// (re-review R1). No notice follows from a false here: a request with no card (`auth_refresh`, a dynamic tool call,
/// a card older than the items read) is no approval (`approval_wait`), yet it is no leftover either.
pub fn count_stale(items: &[serde_json::Value], counted: u64) -> bool {
    let (open, answered) = waiting_cards(items);
    open.is_empty() && answered.len() as u64 >= counted
}

/// An approval card's text (the command and the reason Claude asks) as one bounded line.
pub fn approval_text(text: &str) -> String {
    crate::client::bounded_text(&text.split_whitespace().collect::<Vec<_>>().join(" "), 500)
}

// ---- Review 1111 S1: a finished task that still waits on Toby stays open. ----
/// Whether a task's final reply leaves something for Toby: its last paragraph asks a question ("install it?") or puts a
/// decision to him ("Should I …", "needs your yes"), or the reply reports a staged build waiting for its install. Vault
/// workers ask in their final reply, not as a T3 question (CLAUDE.md), so T3 shows nothing open; closing such a task
/// would archive it (and its worktree's build output) before he answers. Lines that say nothing needs him do not count.
pub fn waits_on_user(reply: &str) -> bool {
    const ASKS: [&str; 22] = [
        "should i ", "shall i ", "should we ", "shall we ", "do you want", "want me to", "would you like", "your yes",
        "toby's yes", "his yes", "needs your", "your call", "your decision", "for toby to", "toby to decide", "decide whether",
        "go install", "waiting on toby", "waiting for toby", "waits on toby", "waits for toby", "awaiting",
    ];
    const NONE: [&str; 6] = ["nothing needs", "nothing waits", "no decision", "doesn't need", "does not need", "nothing for toby"];
    let low = reply.to_lowercase().replace('\u{2019}', "'");
    let sentences = |t: &str| t.split(['.', '!', '\n']).map(|s| format!(" {} ", s.trim())).filter(|s| !s.trim().is_empty()).collect::<Vec<_>>();
    let last = low.rsplit("\n\n").map(str::trim).find(|p| !p.is_empty()).unwrap_or("");
    // Night 1111 second review S1: the question need not be in the last paragraph (workers end on the disk line).
    // A paragraph that ends on a question waits; a question its own paragraph answers ("Why? A stale lock.") does not.
    if last.contains('?') || low.split("\n\n").any(|p| p.trim_end().ends_with('?')) {
        return true;
    }
    if sentences(&low).iter().any(|s| !NONE.iter().any(|n| s.contains(n)) && ASKS.iter().any(|a| s.contains(a))) {
        return true;
    }
    // A staged build: the stage folder, or "staged" beside a build, an app or an install.
    low.contains(".app.stage")
        || low.contains("ready to install")
        || sentences(&low).iter().any(|s| s.contains("staged") && ["build", "install", " app", "candidate", "release"].iter().any(|w| s.contains(w)))
}
// ---- end review 1111 S1 ----
// ---- bug note 2026-11-15T22-53-59: a crewmate's interim turn wakes nobody ----
/// The longest reply that can still be an interim waiting line (`interim`); the logged ones were 21 to 104 characters.
pub const INTERIM_MAX: usize = 240;
/// Whether a reply is only an interim waiting line ("Still waiting on the crew island branch; nothing else to act on.",
/// "Nothing has changed."): short, at most two lines, no question, and it says it waits or that nothing moved. A
/// report, a question or a staged build is never interim, nor a reply that mentions a failure or a block, or reports
/// something finished (`NEWS`, review of night 1117: "The compaction branch failed its check. Still waiting on the
/// crew island." is news).
pub fn interim(reply: &str) -> bool {
    const WAITS: [&str; 16] = [
        "still waiting", "waiting on", "waiting for", "still running", "still building", "still in progress", "still working",
        "nothing new", "nothing has changed", "nothing changed", "no change", "nothing else to act on", "nothing to report",
        "nothing to act on", "will report when", "report when",
    ];
    let t = reply.trim();
    let low = t.to_lowercase().replace('\u{2019}', "'");
    !t.is_empty() && t.chars().count() <= INTERIM_MAX && t.lines().filter(|l| !l.trim().is_empty()).count() <= 2 && !t.contains('?')
        && WAITS.iter().any(|w| low.contains(w)) && !news(&low) && !waits_on_user(t)
        && report_paths(t).is_empty()
}
/// Word stems that make a reply news, never an interim line: a failure or a block, or something finished. Matched at
/// the start of a word, case-insensitively ("failed", "Errors", "BLOCKED"; "done" but not "abandoned").
const NEWS: [&str; 15] = [
    "fail", "error", "broke", "block", "crash", "stuck", "refus", "rolled back", "merged", "install", "done", "finish", "passed",
    "publish", "ready",
];
/// Whether lowercased `low` mentions a `NEWS` stem at a word start.
fn news(low: &str) -> bool {
    NEWS.iter().any(|stem| low.match_indices(stem).any(|(i, _)| !low[..i].chars().next_back().is_some_and(char::is_alphanumeric)))
}
// ---- end bug note 2026-11-15T22-53-59 ----
// ---- bug note 2026-12-15T00-44-34 ----
/// Whether a finished turn's reply reports a finished part of the job: it leads with the worker contract's
/// `Done:`, `Problem:` or `Question:` (Vault CLAUDE.md: "end your turn with a short message that starts `Question:`,
/// `Problem:` or `Done:` … when a part is done that could change what comes next"), after any Markdown emphasis or
/// heading marks. Such a turn is news for the relay even while unrelated sub-jobs of the same worker still run (the
/// Jarvis report at 00:39 on 15 Dec waited behind V10's data preparation until Toby asked at 00:44).
pub fn finished_part(reply: &str) -> bool {
    let Some(first) = reply.lines().map(str::trim).find(|l| !l.is_empty()) else { return false };
    let lead = first.trim_start_matches(['#', '*', '_', '>', '-', ' ']);
    ["Done:", "Problem:", "Question:"].iter().any(|m| lead.get(..m.len()).is_some_and(|h| h.eq_ignore_ascii_case(m)))
}
/// Whether a completed crewmate reply leads with an explicit blocker or question marker (`Problem:`, `Blocked:`,
/// `Question:`), after any Markdown emphasis or heading marks (same framing as `finished_part`).
pub fn escalates(reply: &str) -> bool {
    let Some(first) = reply.lines().map(str::trim).find(|l| !l.is_empty()) else { return false };
    let lead = first.trim_start_matches(['#', '*', '_', '>', '-', ' ']);
    ["Problem:", "Blocked:", "Question:"].iter().any(|m| lead.get(..m.len()).is_some_and(|h| h.eq_ignore_ascii_case(m)))
}
/// Whether a completed crewmate reply is empty or the explicit `NO_REPLY` silence token (with optional Markdown or
/// punctuation framing, or a trailing note after a leading `NO_REPLY`). Ordinary prose that merely mentions `NO_REPLY`
/// is not silent.
pub fn silent_crew_reply(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return true;
    }
    let cleaned = t.trim_matches(|c: char| matches!(c, '`' | '*' | '_' | '"' | '\'' | '(' | ')' | '[' | ']' | '.' | '!' | ',' | ';'));
    if cleaned.is_empty() || cleaned.replace(agent::reply::SILENT, "").trim().is_empty() {
        return true;
    }
    let head = t.trim_start_matches(|c: char| matches!(c, '`' | '*' | '_'));
    head.strip_prefix(agent::reply::SILENT).is_some_and(|rest| {
        let rest = rest.trim_start_matches(|c: char| matches!(c, '`' | '*'));
        rest.is_empty() || rest.starts_with([' ', '\t', '\n', '\r', '.', ',', ':', ';', '-', '\u{2014}', '\u{2013}', '!'])
    })
}
/// The absolute paths of HTML pages a reply names (a Markdown link's target, a code span or a bare path), in order,
/// each once. Whether each exists is the caller's to check.
pub fn report_paths(reply: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for token in reply.split(|c: char| c.is_whitespace() || "()[]<>`\"'".contains(c)) {
        let path = token.trim_end_matches(['.', ',', ';', ':', '!', '?', '*', '_']);
        let lower = path.to_ascii_lowercase();
        if path.starts_with('/') && (lower.ends_with(".html") || lower.ends_with(".htm")) && !out.iter().any(|p| p == path) {
            out.push(path.to_owned());
        }
    }
    out
}
// ---- end bug note 2026-12-15T00-44-34 ----
#[cfg(test)]
mod tests {
    use super::*;
    /// Bug note 2026-12-15T00-44-34: the contract's markers lead a finished part; progress and mentions do not.
    #[test]
    fn a_finished_part_leads_with_the_contract_marker() {
        for yes in ["Done: the replacement Jarvis report is ready for island delivery.", "**Done:** report built.", "\n\n  Problem: G4 preflight found unsafe checkpoint recovery.",
                    "Question: which GPU?", "done: lower case still counts", "## Done: heading"] {
            assert!(finished_part(yes), "{yes}");
        }
        for no in ["Progress: the G4 report is underway. Done: soon.", "I'll send the checked G4 HTML directly when ready.", "Doneness check passed",
                   "", "   ", "The work is done:"] {
            assert!(!finished_part(no), "{no}");
        }
    }
    #[test]
    fn explicit_escalation_and_silent_crew_replies_are_classified_without_content_guessing() {
        for yes in ["Problem: G4 preflight failed on checkpoint mismatch.", "**Blocked:** disk below 60 GB floor.", "## Question: switch to L4?", "problem: lowercase still counts"] {
            assert!(escalates(yes), "{yes}");
        }
        for no in ["Done: finished the report.", "Step 4200 loss 0.41; no problem seen.", "Webhook wake handled; no action needed.", "", "   "] {
            assert!(!escalates(no), "{no}");
        }
        for silent in ["", "   \n\t", "NO_REPLY", "`NO_REPLY`", "**NO_REPLY**", "__NO_REPLY__", "NO_REPLY.", "NO_REPLYNO_REPLY", "NO_REPLY — nothing new.", "**NO_REPLY**: quiet"] {
            assert!(silent_crew_reply(silent), "{silent:?}");
        }
        for loud in ["Done: all checks passed.", "Fixed the relay to emit NO_REPLY.", "NO_REPLY_X", "**NO_REPLY_X**", "NO_REPLY*foo", "Step 4200 healthy."] {
            assert!(!silent_crew_reply(loud), "{loud:?}");
        }
    }
    #[test]
    fn waiting_reply_with_a_local_report_is_not_interim() {
        assert!(!interim("Still waiting on the crew. [Report](/tmp/results.html)"));
        assert!(interim("Still waiting on the crew. [Report](https://example.com/results.html)"));
    }
    #[test]
    fn report_paths_are_the_html_pages_a_reply_names() {
        let reply = "Done: ready.\n\n[Static HTML](/Users/t/Workspace/Assistant/Research/x/jarvis-progress-20261215.html)  \n[Shot](/Users/t/x/shot.png)\n\
                     Also `/tmp/r/index.HTM`, again /Users/t/Workspace/Assistant/Research/x/jarvis-progress-20261215.html. Not relative/page.html or https://e.com/p.html";
        assert_eq!(report_paths(reply), vec!["/Users/t/Workspace/Assistant/Research/x/jarvis-progress-20261215.html".to_owned(), "/tmp/r/index.HTM".to_owned()]);
        assert!(report_paths("No page here, only /Users/t/plan.md").is_empty());
    }
    use serde_json::json;
    /// Bug note 2026-11-15T22-53-59: the crewmate's logged interim replies are interim; reports, questions and a
    /// staged build are not.
    #[test]
    fn an_interim_waiting_line_is_told_from_a_report() {
        for r in [
            "Still waiting on the compaction check and the crew island.",
            "The crew island worker is waiting on its render and test run. The compaction worker is still building.",
            "Nothing has changed.",
            "Still waiting on the crew island branch; nothing else to act on.",
            "Still waiting on the crew island. Abandoned nothing.",
        ] {
            assert!(interim(r), "{r}");
        }
        for r in [
            "Waiting on the workers; I'll report when the build is ready for GO INSTALL.",
            "All four branches are merged and the full check passed.",
            "Still waiting on the build. Should I cancel it?",
            "The signed build is staged at ~/Applications/.Heimdall.app.stage; still waiting on nothing.",
            "",
            // Review of night 1117: a failure or a finished step is news, whatever else the line says.
            "The compaction branch failed its check. Still waiting on the crew island.",
            "All merged and installed; nothing else to act on.",
            "Nothing new: the compaction branch\u{2019}s check had already passed, and it\u{2019}s merged. Still waiting on the crew island.",
            "Still waiting on the build: the render is STUCK.",
            "No change; the test run hit an Error.",
            "Waiting on the review; the push was refused.",
            "Still waiting on the workers; the last one crashed.",
            "Nothing new since the rollback: it was rolled back at 22:40, still waiting on the fix.",
            "The check is done; still waiting on the render.",
            "Still waiting on the crew island; the build is ready.",
            "Blocked on the signing key, still waiting on it.",
        ] {
            assert!(!interim(r), "{r}");
        }
        assert!(!interim(&format!("Still waiting on the render. {}", "Merged the arrival delay and the Goals rework. ".repeat(6))));
        assert!(!interim("Merged three branches.\nResolved two conflicts.\nStill waiting on the crew island."));
    }
    /// Review 1111 S1: the three shapes that wait on Toby, and plain done replies that do not.
    #[test]
    fn a_reply_that_waits_on_toby_is_seen() {
        assert!(waits_on_user("Built and tested the menu.\n\nThe build is ready. Install it?"));
        assert!(waits_on_user("Fixed the parser.\n\nShould I also rewrite the old importer. Default: no."));
        assert!(waits_on_user("Staged the build at ~/Applications/.Heimdall.app.stage; the full check passed.\n\nNothing else."));
        assert!(waits_on_user("The release candidate is staged for install.\n\nThat is all."));
        assert!(waits_on_user("Done.\n\nThis needs your yes before I push."));
        // Night 1111 second review S1: the question before the disk line.
        assert!(waits_on_user("Pushed nothing.\n\nShould I push it? Default: no.\n\nDeleted my target, 12 GB freed."));
        assert!(waits_on_user("Built it.\n\nInstall it now?\n\nDeleted my target, 12 GB freed."));
        assert!(!waits_on_user("Report written to Assistant/Research/x.md. Checked every link.\n\nNothing needs Toby."));
        assert!(!waits_on_user("Fixed the bug and added a test; all tests pass."));
        assert!(!waits_on_user("Why did it fail? A stale lock.\n\nRemoved the lock, reran: green."));
        assert!(!waits_on_user("I staged the commit and committed it on the branch."));
    }
    #[test]
    fn catalog_lines_golden() {
        let codex = json!({"provider":"codex","family":"codex","runtime_modes":null,"model":{"id":"gpt-6-luna","label":"GPT-6-Luna","options":[{"currentValue":"medium","id":"reasoningEffort","label":"Reasoning","options":[{"id":"low","label":"Low"},{"id":"medium","isDefault":true,"label":"Medium"},{"id":"high","label":"High"}],"type":"select"}]}});
        assert_eq!(catalog_line(&codex), "codex gpt-6-luna — reasoningEffort low|medium*|high");
        let claude = json!({"provider":"claudeAgent","model":{"id":"claude-opus-5-5","options":[{"id":"effort","options":[{"id":"low"},{"id":"medium","isDefault":true},{"id":"max"}],"type":"select"},{"id":"fastMode","label":"Fast","type":"boolean"}]}});
        assert_eq!(catalog_line(&claude), "claudeAgent claude-opus-5-5 — effort low|medium*|max, fastMode true|false");
        assert_eq!(catalog_line(&json!({"provider":"grok","model":{"id":"grok-build","options":[]}})), "grok grok-build");
        // Without isDefault, the current value marks the default.
        let current = json!({"provider":"p","model":{"id":"m","options":[{"id":"e","currentValue":"b","type":"select","options":[{"id":"a"},{"id":"b"}]}]}});
        assert_eq!(catalog_line(&current), "p m — e a|b*");
        // T3's shape since 23 Oct (bug note 2026-10-23T01-29-13), as orchestrator_capabilities returns it live.
        let live = json!({"provider":"claudeAgent","model":{"id":"claude-opus-5-5","label":"Claude Opus 5.5","options":[
            {"id":"effort","values":["low","medium","high","xhigh","max","ultracode","ultrathink"],"default":"medium"},
            {"id":"fastMode","values":[false,true]}]}});
        assert_eq!(catalog_line(&live), "claudeAgent claude-opus-5-5 — effort low|medium*|high|xhigh|max|ultracode|ultrathink, fastMode false|true");
    }
    #[test]
    fn effort_option_maps_to_model_option() {
        let neon = [json!({"id":"thought_level","type":"select","options":[{"id":"low"},{"id":"medium"},{"id":"high","isDefault":true},{"id":"xhigh"}]})];
        assert_eq!(map_effort_option(Some(&neon), "high").unwrap(), Some(("thought_level".to_owned(), json!("high"))));
        let err = map_effort_option(Some(&neon), "ultrathink").unwrap_err().to_string();
        assert_eq!(err, "OPTION_INVALID: thought_level takes one of low|medium|high|xhigh");
        let codex = [json!({"id":"reasoningEffort","values":["low","medium","high"],"default":"medium"})];
        assert_eq!(map_effort_option(Some(&codex), "low").unwrap(), Some(("reasoningEffort".to_owned(), json!("low"))));
        let claude = [json!({"id":"effort","values":["low","medium","high"],"default":"medium"})];
        assert_eq!(map_effort_option(Some(&claude), "medium").unwrap(), Some(("effort".to_owned(), json!("medium"))));
        assert_eq!(map_effort_option(Some(&[]), "high").unwrap(), None);
        assert_eq!(map_effort_option(None, "high").unwrap(), Some(("effort".to_owned(), json!("high"))));
        assert_eq!(effort_value(Some(&json!({"thought_level":"high"}))), Some("high"));
        assert_eq!(effort_value(Some(&json!({"reasoningEffort":"low"}))), Some("low"));
        assert_eq!(effort_value(Some(&json!({"effort":"medium"}))), Some("medium"));
        assert_eq!(effort_value(Some(&json!({"fastMode":true}))), None);
        assert_eq!(effort_value(None), None);
    }
    #[test]
    fn task_lines_and_states_golden() {
        assert_eq!(
            task_line("mcp:9c59", Some("Haiku reply test [heimdall:abc123]"), "done", "claude-haiku-5-5"),
            "mcp:9c59 · 'Haiku reply test' · done · claude-haiku-5-5"
        );
        assert_eq!(task_state("running", 2, 1), "working");
        assert_eq!(task_state("completed", 0, 0), "done");
        assert_eq!(task_state("completed", 3, 0), "waiting on 3 sub-agents");
        assert_eq!(task_state("completed", 1, 1), "waiting on 1 sub-agent and 1 background command");
        assert_eq!(task_state("completed", 0, 2), "waiting on 2 background commands");
        assert_eq!(task_state("waiting", 0, 0), "waiting for an answer or approval");
        assert_eq!(task_state("failed", 1, 0), "failed");
        let now = chrono::DateTime::parse_from_rfc3339("2026-10-19T16:30:00Z").unwrap().timestamp_millis() as u64;
        assert_eq!(ago("2026-10-19T16:29:31Z", now).unwrap(), "just now");
        assert_eq!(ago("2026-10-19T16:25:00Z", now).unwrap(), "5 min ago");
        assert_eq!(ago("2026-10-19T13:30:00Z", now).unwrap(), "3 h ago");
        assert_eq!(ago("2026-10-16T16:30:00Z", now).unwrap(), "3 days ago");
        assert!(ago("not a time", now).is_none());
    }
    #[test]
    fn finished_notice_carries_the_whole_reply() {
        let reply = format!("{}\n\nSecond paragraph: zażółć 😀.\n\n{}", "Line of a long report. ".repeat(1500), "Last paragraph.");
        let n = finished("mcp:w", Some("Haiku reply test [heimdall:ff]"), "completed", Some(&reply), 64 * 1024);
        assert!(n.starts_with("Task 'Haiku reply test' (mcp:w) completed. Final reply:\n\n"), "{}", &n[..80]);
        assert!(n.ends_with(reply.trim()), "nothing after the reply (bug note 2026-11-21T20-25-31)");
        assert_eq!(finished("w", None, "failed", None, 64 * 1024), "Task w failed with no reply text.");
        // Opus review 15 Dec, finding 2: a completed run that reported nothing never reads as a success or passes on
        // the silence token; prose that only mentions it is a reply.
        for reply in [None, Some(""), Some("NO_REPLY"), Some("**NO_REPLY**")] {
            assert_eq!(finished("w", Some("Trainer"), "completed", reply, 64 * 1024), "Task 'Trainer' (w) ended without reporting an outcome.");
        }
        assert_eq!(finished("w", None, "failed", Some("NO_REPLY"), 64 * 1024), "Task w failed with no reply text.");
        assert!(finished("w", None, "completed", Some("Fixed the relay to emit NO_REPLY."), 64 * 1024).ends_with("Final reply:\n\nFixed the relay to emit NO_REPLY."));
        assert_eq!(finished("w", None, "interrupted", Some("half"), 64 * 1024), "Task w interrupted. Last reply:\n\nhalf");
        assert_eq!(
            finished_with("w", None, "completed", Some("Serving at :4321."), 64 * 1024, still(&[], &["npm run dev".into()]).as_deref()),
            "Task w completed. It still has background work running: npm run dev. Final reply:\n\nServing at :4321."
        );
        assert_eq!(
            watched("t-qwen", Some("Compare Qwen 27B"), "completed", Some("DFlash2 wins on all three."), 64 * 1024, None),
            "Thread 'Compare Qwen 27B' (t-qwen), which you sent a message, completed. Final reply:\n\nDFlash2 wins on all three."
        );
        assert!(watched("t", None, "completed", Some("x"), 0, None).contains("read it with t3_thread_read {threadId: \"t\", last: 1}"));
        // A result delivered at the hold limit names what it still waits on.
        assert_eq!(still(&[], &[]), None);
        assert_eq!(still(&["Research oMLX".into()], &[]).unwrap(), "It is still waiting on sub-agent 'Research oMLX'; a later result may follow.");
        assert_eq!(
            still(&["A".into(), "B's check".into()], &["npm run dev".into()]).unwrap(),
            "It is still waiting on sub-agents 'A', 'B s check'; a later result may follow. It still has background work running: npm run dev."
        );
        // The live budget decides (`Actions::notice_budget`): every notice fits its budget, a longer reply is pointed to.
        for limit in [64 * 1024, 100 * 1024, 200 * 1024] {
            let budget = limit - limit / 8;
            let fits = "y".repeat(notice_reply_budget(budget));
            let n = finished("w", Some("t"), "completed", Some(&fits), budget);
            assert!(n.contains(&fits) && n.len() <= budget, "{limit}: {}", n.len());
            let huge = "x".repeat(notice_reply_budget(budget) + 1);
            let n = finished("w", None, "completed", Some(&huge), budget);
            assert!(n.contains("too long for a notice; read it with task_status") && n.len() < 300, "{n}");
        }
        assert!(finished("w", None, "completed", Some("short"), 0).contains("read it with task_status {taskId: \"w\"}"), "budget 0: the short form");
    }
    #[test]
    fn every_question_of_a_request_is_rendered_with_its_own_picks() {
        let q = json!({"requestId":"q-2","questions":[
            {"id":"q1","header":"Voice","question":"Which voice?","options":["Warm","Bright"]},
            {"id":"q2","header":"Tones","question":"Which tones?","multiSelect":true,"options":[{"label":"Soft","description":"low"},"Loud"]}
        ]});
        assert_eq!(question(&q), "Voice: Which voice? Options: Warm / Bright. [question q1]\nTones: Which tones? Options: Soft (low) / Loud. Several options may be picked. [question q2]");
    }
    #[test]
    fn question_and_schema_golden() {
        let q = json!({"requestId":"q-1","questions":[{"id":"q","header":"Plan","question":"Which way?","options":[{"label":"Fast","description":"skip tests"},{"label":"Safe","description":""}],"allowCustomAnswer":true}]});
        assert_eq!(question(&q), "Plan: Which way? Options: Fast (skip tests) / Safe. A custom answer is allowed. [question q]");
        let s = json!({"type":"object","required":["threadId"],"properties":{
            "threadId":{"type":"string","description":"The thread."},
            "view":{"anyOf":[{"type":"string","enum":["messages","activity"]},{"type":"null"}]},
            "limit":{"type":["integer","null"],"minimum":1,"maximum":100},
            "answers":{"type":"object","additionalProperties":{}},
            "workspaceStrategy":{"type":"object","properties":{"type":{"const":"worktree"},"branch":{"type":"string","maxLength":200}},"required":["type"]}
        }});
        assert_eq!(schema(&s), "  answers: map of any\n  limit: integer 1–100 or null\n  threadId*: string — The thread.\n  view: messages|activity or null\n  workspaceStrategy: object\n    branch: string ≤200 chars\n    type*: exactly worktree");
    }

    /// The live T3 activity of 28 Oct 19:21: the hook approved the rm, the command ran, the card stayed "waiting".
    #[test]
    fn an_approval_card_whose_command_ran_is_not_a_wait() {
        let card = |call: &str, status: &str| serde_json::json!({"type":"approval_request","status":status,"itemId":format!("turn-item:runtime-request:runtime-request%3Aprovider%3AclaudeAgent%3Aprovider-turn%3Aprovider-turn%253A...%3Anative-request%3A{call}%3Ad55543bb-4f05-4292-bac7-4be82e69433b")});
        let command = |call: &str, status: &str| serde_json::json!({"type":"command_execution","status":status,"itemId":format!("turn-item:provider:claudeAgent:native-item:{call}")});
        assert_eq!(open_approvals(&[command("toolu_A", "completed"), card("toolu_A", "waiting")]), Some(0));
        assert_eq!(open_approvals(&[command("toolu_A", "running"), card("toolu_A", "waiting")]), Some(1), "not run yet: a real wait");
        assert_eq!(open_approvals(&[card("toolu_B", "waiting")]), Some(1));
        assert_eq!(open_approvals(&[command("toolu_A", "completed"), card("toolu_A", "waiting"), card("toolu_B", "waiting")]), Some(1));
        assert_eq!(open_approvals(&[card("toolu_A", "completed")]), None, "no waiting card in view: cannot tell");
        assert_eq!(open_approvals(&[]), None);
        // Bug note 2026-11-04T18-30-26: an answered card in view never hides a second prompt T3 counts.
        let a = [command("toolu_A", "completed"), card("toolu_A", "waiting")];
        assert_eq!(approval_wait(&a, 1), (false, None), "the hook's answered card alone");
        assert_eq!(approval_wait(&a, 2), (true, None), "one more counted than answered: a card not in view");
        let b = [command("toolu_A", "completed"), card("toolu_A", "waiting"), card("toolu_B", "waiting")];
        let (waits, card_id) = approval_wait(&b, 2);
        assert!(waits && card_id.as_deref().and_then(approval_call).as_deref() == Some("toolu_B"), "{card_id:?}");
        assert_eq!(approval_wait(&[], 0), (false, None), "no card: no approval");
        assert_eq!(approval_wait(&[card("toolu_A", "completed")], 1), (false, None), "only an answered, closed card");
        assert_eq!(approval_text("rm -f $S/x\n\nDangerous rm   operation"), "rm -f $S/x Dangerous rm operation");
    }

    /// Bug note 2026-11-17T18-55-03 (sub-agent 'Opus: launcher rig + first absurd impact Short', run 4, 18:54): the
    /// turn's last items, as T3 listed them, while it finalised the finished turn ("waiting", no request listed, a
    /// background render running). Counted once by the "waiting" rule, or once by a dynamic tool call T3 counts: no
    /// card, so no approval.
    #[test]
    fn a_turn_ending_on_its_checkpoint_is_no_approval() {
        let item = |kind: &str, id: &str| serde_json::json!({"type":kind,"status":"completed","itemId":format!("turn-item:provider:claudeAgent:native-item:{id}")});
        let items = [
            item("dynamic_tool", "toolu_01AcxjZfANGEDsLgVzT45NBv"),
            item("reasoning", "msg_011Ch8vqoKRG5D6bUTY9jnrk%3Athinking%3A0"),
            item("assistant_message", "6317a095-3d67-4814-a7ec-2c01a511e285"),
            item("command_execution", "toolu_01YTrq4k3pF1VCKpzraGoy3v"),
            item("assistant_message", "9da8d54c-8c75-426f-b484-8f55832240cc"),
            item("checkpoint", "checkpoint%3Acheckpoint%3Ascope%3Acheckpoint-scope"),
        ];
        assert_eq!(approval_wait(&items, 1), (false, None));
        assert_eq!(approval_wait(&items, 2), (false, None));
        assert!(!count_stale(&items, 1), "re-review R1: no approval, and no leftover either");
        // The same turn with a real prompt: its card makes it a wait, named by its call.
        let mut asked = items.to_vec();
        asked.push(serde_json::json!({"type":"approval_request","status":"waiting","itemId":"turn-item:runtime-request:runtime-request%3Anative-request%3Atoolu_X%3Ae1"}));
        assert_eq!(approval_wait(&asked, 1).0, true);
        assert_eq!(approval_wait(&asked, 1).1.as_deref().and_then(approval_call).as_deref(), Some("toolu_X"));
    }

    #[test]
    fn effort_options_parses_opencode_variant() {
        let options = vec![serde_json::json!({
            "id": "variant",
            "values": ["low", "medium", "high"],
            "default": "medium"
        })];
        let opt = effort_option(&options).expect("variant option should be recognized");
        assert_eq!(opt["id"], "variant");
        assert_eq!(
            option_choices(opt),
            vec![
                (serde_json::json!("low"), false),
                (serde_json::json!("medium"), true),
                (serde_json::json!("high"), false),
            ]
        );
        assert_eq!(
            map_effort_option(Some(&options), "high").unwrap(),
            Some(("variant".into(), serde_json::json!("high")))
        );
        assert!(map_effort_option(Some(&options), "ultrathink").is_err());
        assert_eq!(
            effort_value(Some(&serde_json::json!({"variant": "high"}))),
            Some("high")
        );
    }
}
