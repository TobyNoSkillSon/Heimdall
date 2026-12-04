//! ---- t3native ---- Which journal records come from the screen, for a `screen` forget (the archive's default and only
//! kind, docs/archive.md "Forget a range"; the user's history, 21 Nov: the journal forget follows the archive forget's kinds).
//!
//! Screen-derived: the calls and results of Heimdall's tools that read the screen or the camera: `look` (screenshots),
//! `screen_frames` (recorded frames), `point` (draws over a screenshot), `gaze` (the camera's gaze track and
//! calibration), `computer` when it reads or shows a window (`find`, `menu`, `open`, `see`, or any result carrying a
//! picture; its plain actions, such as typing a message he dictated, stay: round 3 review, sol B5), `timeline_search`
//! with `output: frames`, and a `Read` (or any tool) of a screenshot the relay was handed in `<data>/emergency/images/`.
//! Called as an MCP tool under any harness's name for it (`mcp__heimdall_t3__look`, `heimdall_t3.look`, `look`) or
//! through the CLI in a shell (`heimdall-emergency [--data-dir DIR] call look`). A call's result goes with it (the
//! writer forgets a T3 item whole), and so do the `more` reads of a screen result's cut remainder (the writer follows
//! their cursors).
//!
//! When the footage is: a record that names its own footage time (`at`, `start`/`end` in the call, `capture` of the
//! frames in the result) is matched by that time, not by when the tool ran (round 3 review, sol B4 / opus S1: frames of
//! 14:00 read at 21:00 go with a forget of 14:00); one that names none shows the screen as it was when it ran.
//!
//! Never screen-derived: what the user said (`heard`), typed or sent (`user_message`, `sent`), the agents' messages and
//! reasoning, what Heimdall spoke or showed, and tools that mix the transcript in (`timeline_search` other than frames,
//! `archive_clip`).
use serde_json::Value;

/// Heimdall's tools whose calls and results come from the screen or the camera (`computer` only for its reads).
pub const TOOLS: [&str; 5] = ["look", "screen_frames", "computer", "point", "gaze"];
/// `computer` actions that read or show another app's window.
pub const COMPUTER_READS: [&str; 4] = ["find", "menu", "open", "see"];
/// Where the relay's handed screenshots are written (`<data>/emergency/images/`, emergency.rs and the CLI).
pub const RELAY_IMAGES: &str = "emergency/images/";

/// Whether `record` (a journal line as JSON) is screen-derived.
pub fn derived(record: &Value) -> bool {
    if !matches!(record["kind"].as_str(), Some("tool_call" | "tool_result")) { return false; }
    let data = &record["data"];
    let Some(tool) = data["tool"].as_str() else { return false };
    if tool == "shell" {
        if data["input"].as_str().is_some_and(cli_call) { return true; }
    }
    if relay_image(&data["input"]) { return true; }
    match bare(tool) {
        "look" | "screen_frames" | "point" | "gaze" => true,
        "computer" => has_image(record) || data["input"]["action"].as_str().is_some_and(|a| COMPUTER_READS.contains(&a)),
        "timeline_search" => data["input"]["output"].as_str() == Some("frames"),
        _ => false,
    }
}

/// The footage a screen-derived record names, as wall-time spans in ms (`[a, b]`, both ends in): the call's `at` (not
/// `now`), its `start`–`end`, the `capture` time of every frame in the result. Empty: it names none.
pub fn footage(record: &Value) -> Vec<(u64, u64)> {
    let data = &record["data"];
    let mut out = vec![];
    let input = &data["input"];
    if input.is_object() {
        if let Some(at) = input["at"].as_str().and_then(time_ms) { out.push((at, at)); }
        match (input["start"].as_str().and_then(time_ms), input["end"].as_str().and_then(time_ms)) {
            (Some(a), Some(b)) => out.push((a.min(b), a.max(b))),
            (Some(a), None) | (None, Some(a)) => out.push((a, a)),
            _ => {}
        }
    }
    captures(&data["output"], &mut out, 0);
    out
}

/// The cut-result cursors a record's output names (`more {"cursor":"m…-1"}`, crates/agent/src/mcp.rs `cut`).
pub fn cursors(record: &Value) -> Vec<String> {
    let text = match &record["data"]["output"] {
        Value::String(s) => s.clone(),
        Value::Null => return vec![],
        other => other.to_string(),
    };
    let mut out = vec![];
    for (at, _) in text.match_indices("cursor") {
        let rest = text[at + 6..].trim_start_matches(['\\', '"', ':', ' ']);
        let id: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
        if id.starts_with('m') && id.contains('-') { out.push(id); }
    }
    out
}

/// The cursor a `more` call reads, when the record is one.
pub fn more_cursor(record: &Value) -> Option<String> {
    let data = &record["data"];
    (bare(data["tool"].as_str()?) == "more").then(|| data["input"]["cursor"].as_str().map(str::to_owned)).flatten()
}

fn time_ms(t: &str) -> Option<u64> {
    if t == "now" { return None; }
    chrono::DateTime::parse_from_rfc3339(t).ok().map(|d| d.timestamp_millis().max(0) as u64)
}

/// Every frame's `capture` time in a result (JSON, or JSON in a string as MCP content carries it).
fn captures(v: &Value, out: &mut Vec<(u64, u64)>, depth: u8) {
    if depth > 8 { return; }
    match v {
        Value::Object(o) => {
            if let Some(t) = o.get("capture").and_then(Value::as_str).and_then(time_ms) { out.push((t, t)); }
            o.values().for_each(|x| captures(x, out, depth + 1));
        }
        Value::Array(a) => a.iter().for_each(|x| captures(x, out, depth + 1)),
        Value::String(s) if s.contains("\"capture\"") => {
            if let Ok(inner) = serde_json::from_str::<Value>(s) { captures(&inner, out, depth + 1); }
        }
        _ => {}
    }
}

/// Whether a record carries an image ref (`{"img": …}` in its refs or data).
fn has_image(record: &Value) -> bool {
    fn any(v: &Value) -> bool {
        match v {
            Value::Object(o) => o.contains_key("img") || o.values().any(any),
            Value::Array(a) => a.iter().any(any),
            _ => false,
        }
    }
    any(&record["refs"]) || any(&record["data"]["output"])
}

/// A tool input naming a file in the relay's handed screenshots.
fn relay_image(input: &Value) -> bool {
    match input {
        Value::Null => false,
        Value::String(s) => s.contains(RELAY_IMAGES),
        other => other.to_string().contains(RELAY_IMAGES),
    }
}

/// A tool's own name without its server's prefix: `mcp__heimdall_t3__look`, `heimdall_t3.look`, `heimdall_t3/look` and
/// `heimdall:look` are `look`. Only Heimdall's servers count (another server's `look` is not Heimdall's screen).
fn bare(tool: &str) -> &str {
    for sep in ["__", ".", "/", ":"] {
        if let Some((server, name)) = tool.rsplit_once(sep) {
            let server = server.trim_start_matches("mcp__").trim_start_matches("mcp:").trim_start_matches("mcp.");
            return if server.starts_with("heimdall") { name } else { "" };
        }
    }
    tool
}

/// A shell command calling one of [`TOOLS`] through Heimdall's CLI: `…heimdall-emergency' [--data-dir DIR] call look
/// '{…}'` (round 3 review, neon B1.3: the CLI is given `--data-dir` off the default profile).
fn cli_call(command: &str) -> bool {
    command.match_indices("heimdall-emergency").any(|(at, word)| {
        let mut rest = command[at + word.len()..].trim_start_matches(['\'', '"', '\\']).trim_start();
        if let Some(after) = rest.strip_prefix("--data-dir") {
            rest = skip_word(after.trim_start());
        }
        let Some(rest) = rest.strip_prefix("call") else { return false };
        let tool = rest.trim_start().trim_start_matches(['\'', '"', '\\']);
        let tool = tool.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).next().unwrap_or("");
        rest.starts_with(char::is_whitespace) && TOOLS.contains(&tool)
    })
}

/// `text` after its first shell word (quoted or not).
fn skip_word(text: &str) -> &str {
    let rest = match text.chars().next() {
        Some(q @ ('\'' | '"')) => text[1..].find(q).map_or("", |end| &text[end + 2..]),
        _ => text.find(char::is_whitespace).map_or("", |end| &text[end..]),
    };
    rest.trim_start()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tool(kind: &str, tool: &str) -> Value {
        json!({"kind": kind, "data": {"tool": tool}})
    }

    #[test]
    fn screen_tools_are_screen_derived_under_every_harness_name() {
        for name in ["look", "mcp__heimdall_t3__look", "heimdall_t3.screen_frames", "heimdall/gaze", "heimdall_t3:point", "mcp:heimdall_t3:look", "mcp.heimdall_t3.look"] {
            assert!(derived(&tool("tool_call", name)), "{name}");
            assert!(derived(&tool("tool_result", name)), "{name}");
        }
        for name in ["timeline_search", "archive_clip", "speak", "mcp__heimdall_t3__ask", "mcp__other__look", "t3_thread_send", "file_change", "subagent", "more"] {
            assert!(!derived(&tool("tool_call", name)), "{name}");
        }
    }

    /// Round 3 review (sol B5): `computer` goes only when it read or showed a window; an Accessibility action that
    /// typed and sent a message stays with its result.
    #[test]
    fn a_computer_action_stays_and_a_computer_read_goes() {
        let call = |action: &str| json!({"kind": "tool_call", "data": {"tool": "mcp__heimdall_t3__computer", "input": {"action": action, "app": "Messages"}}});
        for a in COMPUTER_READS { assert!(derived(&call(a)), "{a}"); }
        for a in ["type", "press", "click", "key", "set", "pick", "scroll", "done"] { assert!(!derived(&call(a)), "{a}"); }
        assert!(!derived(&json!({"kind": "tool_result", "data": {"tool": "mcp__heimdall_t3__computer", "output": "typed and sent"}})));
        let pictured = json!({"kind": "tool_result", "refs": [{"img": "a"}], "data": {"tool": "mcp__heimdall_t3__computer", "output": [{"type": "image", "img": "a"}]}});
        assert!(derived(&pictured), "a result carrying the window's picture");
    }

    #[test]
    fn timeline_search_goes_only_for_frames() {
        let ts = |output: &str| json!({"kind": "tool_call", "data": {"tool": "heimdall_t3.timeline_search", "input": {"output": output, "query": "x"}}});
        assert!(derived(&ts("frames")));
        for o in ["lines", "full", "clip"] { assert!(!derived(&ts(o)), "{o}"); }
    }

    /// Round 3 review (neon B1.4): a screenshot handed to the relay as a file, and the relay's read of it.
    #[test]
    fn a_read_of_a_relayed_screenshot_is_screen_derived() {
        let read = json!({"kind": "tool_call", "data": {"tool": "Read", "input": {"file_path": "/Users/x/Library/Application Support/Heimdall T3/emergency/images/wake-1-0.png"}}});
        assert!(derived(&read));
        assert!(!derived(&json!({"kind": "tool_call", "data": {"tool": "Read", "input": {"file_path": "/Users/x/notes.md"}}})));
    }

    #[test]
    fn his_words_messages_and_replies_are_never_screen_derived() {
        for kind in ["heard", "user_message", "agent_message", "sent", "spoken", "shown", "notice", "reasoning", "task_result", "crew_reply"] {
            let mut r = tool(kind, "look");
            r["text"] = json!("look at my screen");
            assert!(!derived(&r), "{kind}");
        }
    }

    #[test]
    fn a_shell_call_through_the_cli_counts_only_for_screen_tools() {
        let shell = |cmd: &str| json!({"kind": "tool_call", "data": {"tool": "shell", "input": cmd}});
        assert!(derived(&shell("'/Users/x/Applications/Heimdall T3.app/Contents/MacOS/heimdall-emergency' call look '{}'")));
        assert!(derived(&shell("heimdall-emergency call gaze '{\"action\":\"status\"}'")));
        assert!(!derived(&shell("heimdall-emergency call speak '{\"text\":\"look\"}'")));
        assert!(!derived(&shell("heimdall-emergency tools")));
        assert!(!derived(&shell("heimdall-emergency call lookup")));
        assert!(!derived(&shell("ls ~/look")));
        assert!(!derived(&json!({"kind": "tool_result", "data": {"tool": "shell", "output": "…"}})), "a shell result alone: its call decides");
    }

    /// Round 3 review (neon B1.3, opus N7): the CLI off the default profile, and an escaped quote before it.
    #[test]
    fn a_cli_call_with_a_data_folder_or_escaped_quotes_counts() {
        let shell = |cmd: &str| json!({"kind": "tool_call", "data": {"tool": "shell", "input": cmd}});
        assert!(derived(&shell("'/A/Heimdall T3.app/Contents/MacOS/heimdall-emergency' --data-dir '/Users/x/Library/Application Support/Heimdall T3' call look '{}'")));
        assert!(derived(&shell("heimdall-emergency --data-dir /tmp/lab call screen_frames '{}'")));
        assert!(derived(&shell("bash -lc \"\\\"/A/heimdall-emergency\\\" call look '{}'\"")));
        assert!(!derived(&shell("heimdall-emergency --data-dir /tmp/lab call speak '{}'")));
    }

    /// Round 3 review (sol B4, opus S1): the footage a record names, from its call and from its frames.
    #[test]
    fn footage_comes_from_the_call_and_the_frames() {
        let call = json!({"kind": "tool_call", "data": {"tool": "screen_frames", "input": {"at": "2026-11-21T14:00:00+01:00"}}});
        assert_eq!(footage(&call), [(1_795_266_000_000, 1_795_266_000_000)]);
        let now = json!({"kind": "tool_call", "data": {"tool": "look", "input": {"at": "now"}}});
        assert!(footage(&now).is_empty());
        let span = json!({"kind": "tool_call", "data": {"tool": "gaze", "input": {"start": "2026-11-21T14:05:00+01:00", "end": "2026-11-21T14:00:00+01:00"}}});
        assert_eq!(footage(&span), [(1_795_266_000_000, 1_795_266_300_000)]);
        let content = json!([{"type": "text", "text": "{\"frames\":[{\"capture\":\"2026-11-21T13:00:00Z\"}]}"}]);
        let result = json!({"kind": "tool_result", "data": {"tool": "screen_frames", "output": content}});
        assert_eq!(footage(&result), [(1_795_266_000_000, 1_795_266_000_000)]);
    }

    #[test]
    fn cursors_of_a_cut_result_and_a_more_call() {
        let r = json!({"kind": "tool_result", "data": {"tool": "computer", "output": "…\n[Cut: showing 10 of 99 characters. Read on with more {\"cursor\":\"mab12-3\"}.]"}});
        assert_eq!(cursors(&r), ["mab12-3"]);
        let m = json!({"kind": "tool_call", "data": {"tool": "mcp__heimdall_t3__more", "input": {"cursor": "mab12-3"}}});
        assert_eq!(more_cursor(&m).as_deref(), Some("mab12-3"));
        assert_eq!(more_cursor(&json!({"kind": "tool_call", "data": {"tool": "mcp__other__more", "input": {"cursor": "x"}}})), None);
    }
}
