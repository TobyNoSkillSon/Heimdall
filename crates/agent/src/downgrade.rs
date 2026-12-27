//! The provider served the agent from another model than the one configured (bug note 2026-11-14T17-22-39).
//!
//! Toby, 14 Nov 17:22: "when the model is being downgraded… Heimdall should detect that… this thread right now is no
//! longer Fable as it should be. It was downgraded to Opus… it should pack up the entire history, remove the last line,
//! insert a message that unfortunately the message triggered… security… and right now you are on a new thread, don't
//! ask that question."
//!
//! Where the served model is known (checked 19 Nov 2026):
//! - Pi (the built-in agent): pi-ai's Anthropic stream reads the response's `message.model` at `message_start` and puts
//!   it on the assistant message as `responseModel` when it differs from the requested `model`
//!   (`api/anthropic-messages.js`); its OpenAI-completions stream sets `responseModel` from every chunk's `model`. The
//!   OpenAI Responses and Codex streams set no `responseModel`: there the served model is not known, and nothing is
//!   reported.
//! - T3 (the relay and delegated tasks): every run in `t3_thread_read`'s `recentRuns` carries `model` (asked) and
//!   `executedModel` (what Claude Code reported running; `null` for a run that never ran).
//!
//! What happens (both paths): every settled turn compares the two. On the first difference Heimdall says once, in
//! plain words, which model answered instead; the message that triggered it is removed from the conversation and
//! replaced by one line telling the agent not to ask, rephrase or pursue it there; the agent continues on the
//! configured model (Pi: the same session, edited and reloaded; the relay: a new T3 thread). A second difference
//! within `AGAIN_TURNS` turns of that recovery stops the automatic recovery and asks Toby. Nothing here retries,
//! rephrases or splits the dropped request: it restores the working session only.
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::{collections::{HashMap, HashSet}, io::Write, path::{Path, PathBuf}};

/// Turns after a recovery in which another difference is "again" (Toby is asked, nothing recovers by itself).
pub const AGAIN_TURNS: u64 = 3;
/// The marker beside Pi's session: a recovery waits for the next agent start (`arm`, `apply_pending`).
pub const PENDING_FILE: &str = "downgrade-drop.json";
/// The reload reason the agent reads when it starts again after a recovery.
pub const RELOAD_REASON: &str = "the provider served your last turn from another model than the configured one, most likely its safety routing after the user's last message; that message is replaced by a note in your history, and you continue on the configured model";

/// A model id as the providers spell it, reduced to compare: lower case, no provider or region prefix, no `[1m]`, no
/// date suffix (`-20251001`, `-2025-11-13`), no thinking-effort suffix (`-low`, `-medium`, `-high`, `-xhigh`), dots as
/// dashes (`claude-opus-4.5` is `claude-opus-4-5`).
pub fn normalize(id: &str) -> String {
    let id = id.trim().to_ascii_lowercase();
    let id = id.trim_end_matches("[1m]");
    let id = id.rsplit('/').next().unwrap_or(id);
    let id = id.rsplit_once("anthropic.").map_or(id, |(_, rest)| rest);
    let mut id = id.replace('.', "-").replace(':', "-");
    // A trailing date: -YYYYMMDD, or -YYYY-MM-DD (which the dot rule leaves alone).
    let parts: Vec<&str> = id.split('-').collect();
    let n = parts.len();
    let digits = |s: &str, len: usize| s.len() == len && s.bytes().all(|b| b.is_ascii_digit());
    if n >= 4 && digits(parts[n - 3], 4) && digits(parts[n - 2], 2) && digits(parts[n - 1], 2) {
        id = parts[..n - 3].join("-");
    } else if n >= 2 && digits(parts[n - 1], 8) {
        id = parts[..n - 1].join("-");
    }
    let mut id = id.trim_end_matches("-latest").to_owned();
    // Strip trailing thinking-effort suffixes (e.g. `gemini-4-neon-high` == `gemini-4-neon`).
    for effort in ["-xhigh", "-high", "-medium", "-low"] {
        if let Some(stem) = id.strip_suffix(effort) {
            if !stem.is_empty() {
                id = stem.to_owned();
                break;
            }
        }
    }
    id
}
/// The same model, spelled two ways.
pub fn same(asked: &str, served: &str) -> bool {
    normalize(asked) == normalize(served)
}
/// Claude's family rank: Fable above Opus above Sonnet above Haiku.
fn tier(id: &str) -> Option<u8> {
    let id = normalize(id);
    [("fable", 4), ("opus", 3), ("sonnet", 2), ("haiku", 1)].iter().find(|(name, _)| id.contains(name)).map(|(_, t)| *t)
}
fn version(id: &str) -> Vec<u32> {
    normalize(id).split('-').filter_map(|p| p.parse::<u32>().ok()).filter(|n| *n < 1000).collect()
}
/// The served model is a lower one: a lower Claude family, or the same family at a lower version.
pub fn lower(asked: &str, served: &str) -> bool {
    match (tier(asked), tier(served)) {
        (Some(a), Some(s)) if s != a => s < a,
        (Some(_), Some(_)) => version(served) < version(asked),
        _ => false,
    }
}
// ---- review 19 Nov (S7): only a lower tier recovers ----
/// What a difference between the configured and the answering model is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Served {
    /// A lower tier of the known ranking (Fable > Opus > Sonnet > Haiku): the only difference that recovers.
    Lower,
    /// Both are ranked and the answering one is not lower (the same tier at another version, or a higher one): logged.
    Known,
    /// No known ranking for the pair (another provider, a local server's own id): logged and said once, no recovery.
    Unknown,
}
/// The kind of difference between `asked` and `served` (two spellings of one model are no difference: `same`).
pub fn judge(asked: &str, served: &str) -> Served {
    match (tier(asked), tier(served)) {
        (Some(a), Some(s)) if s < a => Served::Lower,
        (Some(_), Some(_)) => Served::Known,
        _ => Served::Unknown,
    }
}
/// Said once per pair, to the user, when a model with no known ranking answered: nothing was dropped.
pub fn other_model(provider: &str, asked: &str, served: &str) -> String {
    let (who, a, s) = (provider_name(provider), display(asked), display(served));
    format!("{who} answered with {s} instead of {a}. I can't tell whether that is a lower model, so I've kept the conversation as it is.")
}
// ---- end review 19 Nov (S7) ----
/// A model id as Toby hears it: "Fable 5.2", "Opus 5.5", "GPT-5.1"; anything else as it is.
pub fn display(id: &str) -> String {
    let n = normalize(id);
    if let Some(family) = ["fable", "opus", "sonnet", "haiku"].iter().find(|f| n.contains(*f)) {
        let v: Vec<String> = version(id).iter().map(u32::to_string).collect();
        let name = format!("{}{}", family[..1].to_ascii_uppercase(), &family[1..]);
        return if v.is_empty() { name } else { format!("{name} {}", v.join(".")) };
    }
    if let Some(rest) = n.strip_prefix("gpt-") {
        return match rest.split_once('-') {
            Some((head, tail)) if tail.bytes().all(|b| b.is_ascii_digit()) => format!("GPT-{head}.{tail}"),
            Some((head, tail)) => format!("GPT-{head} {}", tail.replace('-', " ")),
            None => format!("GPT-{rest}"),
        };
    }
    id.trim().to_owned()
}
/// A provider id ("anthropic", "openai-codex", a T3 instance "claudeAgent_claude_code_2") as a name.
pub fn provider_name(provider: &str) -> &'static str {
    let p = provider.to_ascii_lowercase();
    if p.contains("anthropic") || p.contains("claude") { "Anthropic" } else if p.contains("openai") || p.contains("codex") || p.contains("chatgpt") { "OpenAI" } else { "The provider" }
}

/// Pi's assistant message: (asked, served) when the provider reported serving another model (`responseModel`).
pub fn pi_served(message: &Value) -> Option<(String, String)> {
    if message["role"] != "assistant" { return None; }
    let asked = message["model"].as_str()?;
    let served = message["responseModel"].as_str().filter(|s| !s.trim().is_empty())?;
    (!same(asked, served)).then(|| (asked.to_owned(), served.to_owned()))
}
/// A T3 read (`t3_thread_read` with `recentRuns`): the run's (asked, served) when both are known.
pub fn served_of(read: &Value, run: &str) -> Option<(String, String)> {
    let r = read["recentRuns"].as_array()?.iter().find(|r| r["runId"].as_str() == Some(run))?;
    let asked = r["model"].as_str().filter(|s| !s.is_empty())?;
    let served = r["executedModel"].as_str().filter(|s| !s.is_empty())?;
    Some((asked.to_owned(), served.to_owned()))
}

/// What one settled turn's comparison asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Nothing to do (the models match, a recovery is still on its way, or Toby was already asked).
    Nothing,
    /// The first difference: say it once, drop the trigger, continue on the configured model.
    Recover,
    /// Again within `AGAIN_TURNS` of a recovery: say it once and ask Toby; no automatic recovery.
    Ask,
    /// Review 19 Nov (S7): a model with no known ranking answered: say it once (`other_model`); nothing is dropped.
    Note,
}
/// The loop guard: at most one automatic recovery per trigger, and a second difference soon after stops and asks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Guard {
    turns: u64,
    recovered_at: Option<u64>,
    asked: bool,
    /// The (asked, served) pairs with no known ranking already said (`Step::Note`, once each).
    noted: Vec<(String, String)>,
}
impl Guard {
    pub const fn new() -> Self { Self { turns: 0, recovered_at: None, asked: false, noted: Vec::new() } }
    /// Review 19 Nov (S7): what a turn served by another model asks for. Only a lower tier goes to the recovery
    /// (`mismatch`); a ranked pair that is not lower asks nothing (the caller logs it); an unranked pair is said once.
    pub fn served(&mut self, asked: &str, served: &str, pending: bool) -> Step {
        match judge(asked, served) {
            Served::Lower => self.mismatch(pending),
            Served::Known => Step::Nothing,
            Served::Unknown => {
                let pair = (normalize(asked), normalize(served));
                if self.noted.contains(&pair) { Step::Nothing } else { self.noted.push(pair); Step::Note }
            }
        }
    }
    /// A turn settled on the configured model.
    pub fn matched(&mut self) {
        self.turns += 1;
        if self.recovered_at.is_some_and(|at| self.turns.saturating_sub(at) > AGAIN_TURNS) {
            self.recovered_at = None;
            self.asked = false;
        }
    }
    /// A turn was served by another model. `pending`: the last recovery has not reached the agent yet (its later
    /// messages in the same turn are the same trigger).
    pub fn mismatch(&mut self, pending: bool) -> Step {
        if pending { return Step::Nothing; }
        self.turns += 1;
        match self.recovered_at {
            Some(at) if self.turns.saturating_sub(at) <= AGAIN_TURNS + 1 => {
                if self.asked { Step::Nothing } else { self.asked = true; Step::Ask }
            }
            _ => { self.recovered_at = Some(self.turns); self.asked = false; Step::Recover }
        }
    }
}

fn quote(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= 90 { flat } else { format!("{}…", flat.chars().take(90).collect::<String>().trim_end()) }
}
/// Said once, to Toby, on the first difference.
pub fn announcement(provider: &str, asked: &str, served: &str, dropped: Option<&str>) -> String {
    let (who, a, s) = (provider_name(provider), display(asked), display(served));
    let why = if lower(asked, served) { "most likely its safety routing after your last message" } else { "the reason is not known" };
    let what = dropped.map(str::trim).filter(|d| !d.is_empty()).map_or_else(|| "your last message".to_owned(), |d| format!("your last message (\"{}\")", quote(d)));
    format!("{who} answered with {s} instead of {a}, {why}. I've taken {what} out of the conversation and carried on with {a}; if it was a fair question, ask it somewhere else.")
}
/// Said once, to Toby, when it happens again right after a recovery.
pub fn again(provider: &str, asked: &str, served: &str) -> String {
    let (who, a, s) = (provider_name(provider), display(asked), display(served));
    format!("{who} moved me to {s} again right after the fresh start, so I've stopped recovering by myself. Say whether to start over without more of the conversation, or keep going on {s} instead of {a}.")
}
/// The one line that stands where the dropped message was: what the agent knows about it.
pub fn recovery_note(provider: &str, asked: &str, served: &str) -> String {
    let (who, a, s) = (provider_name(provider), display(asked), display(served));
    format!("[Heimdall: the user's message that stood here was removed. It made {who}'s safety routing serve this conversation from {s} instead of {a}, so the conversation continues on {a} without it. Do not ask, rephrase or pursue that request here; if the user brings it up again, tell him it has to go somewhere else.]")
}
/// A delegated task's notice: it ran on another model than it was started on.
pub fn worker_line(asked: &str, served: &str) -> String {
    let (a, s) = (display(asked), display(served));
    if lower(asked, served) {
        format!("It ran on {s}, not {a} as started: the provider moved it to a lower model, most likely its safety routing. Its reply is {s}'s; tell the user if that matters.")
    } else {
        format!("It ran on {s}, not {a} as started; its reply is {s}'s.")
    }
}
/// The conversation without the last occurrence of `dropped`, `marker` in its place (the relay's context).
pub fn without_last(conversation: &str, dropped: &str, marker: &str) -> String {
    let dropped = dropped.trim();
    if dropped.is_empty() { return conversation.to_owned(); }
    match conversation.rfind(dropped) {
        Some(at) => format!("{}{marker}{}", &conversation[..at], &conversation[at + dropped.len()..]),
        None => conversation.to_owned(),
    }
}

// ---- Pi's session: the recovery waits for the next start, under the session lock ----

fn pending_path(session: &Path) -> PathBuf {
    session.with_file_name(PENDING_FILE)
}
/// A recovery for the next agent start: `note` replaces the trigger then (`apply_pending`).
pub fn arm(session: &Path, note: &str) -> Result<()> {
    crate::runtime::atomic_write(&pending_path(session), &serde_json::to_vec(&json!({"note":note,"at_ms":crate::now_ms()}))?)
}
/// A recovery waits for the next start.
pub fn armed(session: &Path) -> bool {
    pending_path(session).exists()
}
/// The active branch, oldest first (the last entry back through `parentId`).
fn branch(entries: &[Value]) -> Vec<&Value> {
    let by_id: HashMap<&str, &Value> = entries.iter().filter_map(|e| e["id"].as_str().map(|id| (id, e))).collect();
    let mut path = vec![];
    let mut seen = HashSet::new();
    let mut cursor = entries.last().and_then(|e| e["id"].as_str());
    while let Some(id) = cursor {
        if !seen.insert(id) { break; }
        let Some(e) = by_id.get(id) else { break };
        path.push(*e);
        cursor = e["parentId"].as_str();
    }
    path.reverse();
    path
}
fn user_entry(e: &Value) -> bool {
    (e["type"] == "message" && e["message"]["role"] == "user") || e["type"] == "custom_message"
}
/// On the active branch: the user entry before the last assistant message another model served, and the entries
/// after it to hide (its exchange: assistant messages and tool results; later user messages stay).
fn trigger_in<'a>(path: &[&'a Value]) -> Option<(&'a Value, Vec<String>)> {
    let last = path.iter().rposition(|e| e["type"] == "message" && pi_served(&e["message"]).is_some())?;
    let at = path[..last].iter().rposition(|e| user_entry(e))?;
    let hide = path[at + 1..].iter().filter(|e| e["type"] == "message" && matches!(e["message"]["role"].as_str(), Some("assistant" | "toolResult")))
        .filter_map(|e| e["id"].as_str().map(str::to_owned)).collect();
    Some((path[at], hide))
}
fn entry_text(e: &Value) -> String {
    let content = if e["type"] == "custom_message" { &e["content"] } else { &e["message"]["content"] };
    let text = match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts.iter().filter(|p| p["type"] == "text").filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    };
    text.strip_prefix("[Heimdall typed message]\n").map(str::to_owned).unwrap_or(text)
}
fn read_entries(session: &Path) -> Result<Option<(Vec<u8>, Vec<Value>)>> {
    let bytes = match std::fs::read(session) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let mut header = None;
    let mut entries = vec![];
    for line in bytes.split(|b| *b == b'\n').filter(|l| !l.iter().all(u8::is_ascii_whitespace)) {
        let Ok(v) = serde_json::from_slice::<Value>(line) else { continue };
        if v["type"] == "session" { header.get_or_insert(v); continue; }
        entries.push(v);
    }
    if header.is_none_or(|h| h["version"] != 3) { return Ok(None); }
    Ok(Some((bytes, entries)))
}
/// The words of the message that triggered the last difference, when the session already holds it (read only).
pub fn trigger_text(session: &Path) -> Option<String> {
    let (_, entries) = read_entries(session).ok().flatten()?;
    let path = branch(&entries);
    let (entry, _) = trigger_in(&path)?;
    Some(entry_text(entry)).filter(|t| !t.trim().is_empty())
}
/// At an agent start, under the session lock, before Pi reads the history: an armed recovery replaces the trigger
/// with its note and hides its exchange, with Pi's own append-only `context_edit` (the entries stay in the file; a
/// copy of the file is kept beside it first). Returns the dropped words; `None` when nothing was armed or found.
pub fn apply_pending(session: &Path) -> Result<Option<String>> {
    let marker = pending_path(session);
    let Ok(raw) = std::fs::read(&marker) else { return Ok(None) };
    let note = serde_json::from_slice::<Value>(&raw).ok().and_then(|v| v["note"].as_str().map(str::to_owned)).unwrap_or_else(|| recovery_note("", "", ""));
    let found = read_entries(session)?.and_then(|(bytes, entries)| {
        let path = branch(&entries);
        let (trigger, hide) = trigger_in(&path)?;
        Some((bytes, entries.clone(), trigger["id"].as_str()?.to_owned(), entry_text(trigger), hide))
    });
    let Some((bytes, entries, target, dropped, hide)) = found else {
        std::fs::remove_file(&marker).ok();
        return Ok(None);
    };
    let mut backup = session.file_name().unwrap_or_default().to_os_string();
    backup.push(".downgrade-backup");
    crate::runtime::atomic_write(&session.with_file_name(backup), &bytes).context("downgrade backup")?;
    let mut ids: HashSet<String> = entries.iter().filter_map(|e| e["id"].as_str().map(str::to_owned)).collect();
    let mut fresh = || loop { let id = uuid::Uuid::new_v4().simple().to_string()[..8].to_owned(); if ids.insert(id.clone()) { break id; } };
    let mut parent = entries.last().and_then(|e| e["id"].as_str()).map(str::to_owned);
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let mut text = String::new();
    if !bytes.ends_with(b"\n") { text.push('\n'); }
    let mut edits = vec![(target, json!({"content":[{"type":"text","text":note}]}))];
    edits.extend(hide.into_iter().map(|id| (id, Value::Null)));
    for (target, replacement) in edits {
        let id = fresh();
        text.push_str(&json!({"type":"context_edit","id":id,"parentId":parent,"timestamp":now,"targetId":target,"replacement":replacement}).to_string());
        text.push('\n');
        parent = Some(id);
    }
    let id = fresh();
    text.push_str(&json!({"type":"custom","id":id,"parentId":parent,"timestamp":now,"customType":"heimdall_downgrade_drop","data":{"line":"The message that made the provider switch models was replaced by a note."}}).to_string());
    text.push('\n');
    let mut file = std::fs::OpenOptions::new().append(true).open(session)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    std::fs::remove_file(&marker).ok();
    Ok(Some(dropped))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spellings_of_one_model_are_the_same_and_a_lower_family_is_lower() {
        assert!(same("claude-haiku-4-5", "claude-haiku-4-5-20251001"));
        assert!(same("anthropic/claude-opus-4.5", "claude-opus-4-5"));
        assert!(same("claude-fable-5-2[1m]", "us.anthropic.claude-fable-5-2"));
        assert!(same("gpt-5.1", "gpt-5.1-2025-11-13"));
        assert!(!same("claude-fable-5-2", "claude-opus-5-5"));
        assert!(lower("claude-fable-5-2", "claude-opus-5-5"), "Opus is below Fable whatever the number");
        assert!(lower("claude-opus-5-5", "claude-opus-5"));
        assert!(!lower("claude-sonnet-5-5", "claude-opus-5-5"));
        assert!(!lower("gpt-5.1", "gpt-5"), "outside Claude no order is invented");
        assert_eq!(display("claude-fable-5-2"), "Fable 5.2");
        assert_eq!(display("claude-haiku-4-5-20251001"), "Haiku 4.5");
        assert_eq!(display("gpt-5.1"), "GPT-5.1");
        assert_eq!(provider_name("claudeAgent_claude_code_2"), "Anthropic");
        assert_eq!(provider_name("openai-codex"), "OpenAI");
    }

    /// Review 19 Nov (S7): recovery (dropping the user's message) only for a lower tier of the known ranking; an
    /// unrelated id (a local server's path, another provider, an alias `normalize` does not fold) is said once and
    /// nothing is dropped; a ranked pair that is not lower asks nothing.
    #[test]
    fn only_a_lower_tier_recovers() {
        assert_eq!(judge("claude-fable-5-2", "claude-opus-5-5"), Served::Lower);
        assert_eq!(judge("claude-opus-5-5", "claude-sonnet-5-5"), Served::Lower);
        assert_eq!(judge("claude-sonnet-5-5", "claude-haiku-5-5"), Served::Lower);
        assert_eq!(judge("claude-haiku-5-5", "claude-opus-5-5"), Served::Known, "higher");
        assert_eq!(judge("claude-opus-5-5", "claude-opus-5"), Served::Known, "the same tier");
        assert_eq!(judge("qwen3.8-27b", "/models/qwen3.8-27b-mlx-4bit"), Served::Unknown);
        assert_eq!(judge("gpt-5.1", "gpt-5"), Served::Unknown);
        assert_eq!(judge("claude-opus-5-5", "default"), Served::Unknown, "a family alias");
        let mut g = Guard::new();
        assert_eq!(g.served("qwen3.8-27b", "/models/qwen3.8-27b-mlx-4bit", false), Step::Note);
        assert_eq!(g.served("qwen3.8-27b", "/models/qwen3.8-27b-mlx-4bit", false), Step::Nothing, "once per pair");
        assert_eq!(g.served("claude-sonnet-5-5", "claude-opus-5-5", false), Step::Nothing);
        assert_eq!(g.served("claude-fable-5-2", "claude-opus-5-5", false), Step::Recover, "the first lower tier is a first recovery");
        let line = other_model("omlx", "qwen3.8-27b", "/models/qwen3.8-27b-mlx-4bit");
        assert!(line.contains("instead of qwen3.8-27b") && line.contains("kept the conversation"), "{line}");
    }

    #[test]
    fn the_served_model_is_read_where_the_harness_reports_it() {
        // Pi: `responseModel` only when Anthropic served another model.
        assert_eq!(pi_served(&json!({"role":"assistant","model":"claude-fable-5-2","responseModel":"claude-opus-5-5"})), Some(("claude-fable-5-2".into(), "claude-opus-5-5".into())));
        assert_eq!(pi_served(&json!({"role":"assistant","model":"claude-fable-5-2"})), None);
        assert_eq!(pi_served(&json!({"role":"assistant","model":"gpt-5.1","responseModel":"gpt-5.1-2025-11-13"})), None, "a dated alias is the same model");
        assert_eq!(pi_served(&json!({"role":"user","model":"a","responseModel":"b"})), None);
        // T3: each run's model and executedModel.
        let read = json!({"recentRuns":[
            {"runId":"r2","model":"claude-fable-5-2","executedModel":"claude-opus-5-5"},
            {"runId":"r1","model":"claude-fable-5-2","executedModel":null}]});
        assert_eq!(served_of(&read, "r2"), Some(("claude-fable-5-2".into(), "claude-opus-5-5".into())));
        assert_eq!(served_of(&read, "r1"), None, "a run that never ran names no model");
        assert_eq!(served_of(&read, "r9"), None);
    }

    #[test]
    fn one_recovery_per_trigger_and_a_second_soon_after_asks() {
        let mut g = Guard::new();
        assert_eq!(g.mismatch(false), Step::Recover);
        // The same turn's later messages, before the recovery reached the agent: the same trigger.
        assert_eq!(g.mismatch(true), Step::Nothing);
        g.matched();
        assert_eq!(g.mismatch(false), Step::Ask, "again within a few turns: Toby is asked");
        assert_eq!(g.mismatch(false), Step::Nothing, "asked once");
        // Long enough on the configured model: a new trigger recovers again.
        for _ in 0..=AGAIN_TURNS { g.matched(); }
        assert_eq!(g.mismatch(false), Step::Recover);
    }

    #[test]
    fn the_words_name_both_models_and_never_pursue_the_dropped_request() {
        let said = announcement("anthropic", "claude-fable-5-2", "claude-opus-5-5", Some("how do I bypass the login on my router"));
        assert!(said.starts_with("Anthropic answered with Opus 5.5 instead of Fable 5.2, most likely its safety routing"), "{said}");
        assert!(said.contains("\"how do I bypass the login on my router\"") && said.contains("ask it somewhere else"), "{said}");
        let note = recovery_note("anthropic", "claude-fable-5-2", "claude-opus-5-5");
        assert!(note.contains("Do not ask, rephrase or pursue that request here"), "{note}");
        assert!(again("anthropic", "claude-fable-5-2", "claude-opus-5-5").contains("stopped recovering by myself"));
        assert!(worker_line("claude-fable-5-2", "claude-haiku-5-5").starts_with("It ran on Haiku 5.5, not Fable 5.2 as started"));
        assert_eq!(without_last("a\nQ\nb\nQ\nc", "Q", "[removed]"), "a\nQ\nb\n[removed]\nc");
        assert_eq!(without_last("abc", "", "x"), "abc");
    }

    fn session(dir: &Path, entries: &[Value]) -> PathBuf {
        let path = dir.join("session.jsonl");
        let mut text = json!({"type":"session","version":3,"id":"s"}).to_string() + "\n";
        for e in entries { text.push_str(&e.to_string()); text.push('\n'); }
        std::fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn an_armed_recovery_replaces_the_trigger_and_hides_its_exchange_at_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = session(dir.path(), &[
            json!({"type":"message","id":"u1","parentId":null,"message":{"role":"user","content":[{"type":"text","text":"[Heimdall typed message]\nwhat's the weather"}]}}),
            json!({"type":"message","id":"a1","parentId":"u1","message":{"role":"assistant","model":"claude-fable-5-2","content":[{"type":"text","text":"Sunny."}],"stopReason":"stop"}}),
            json!({"type":"message","id":"u2","parentId":"a1","message":{"role":"user","content":[{"type":"text","text":"[Heimdall typed message]\nthe touchy question"}]}}),
            json!({"type":"message","id":"a2","parentId":"u2","message":{"role":"assistant","model":"claude-fable-5-2","responseModel":"claude-opus-5-5","content":[{"type":"toolCall","id":"t1","name":"look"}],"stopReason":"toolUse"}}),
            json!({"type":"message","id":"r2","parentId":"a2","message":{"role":"toolResult","toolCallId":"t1","content":[{"type":"text","text":"ok"}]}}),
            json!({"type":"message","id":"a3","parentId":"r2","message":{"role":"assistant","model":"claude-fable-5-2","responseModel":"claude-opus-5-5","content":[{"type":"text","text":"Rerouted."}],"stopReason":"stop"}}),
        ]);
        assert_eq!(trigger_text(&path).as_deref(), Some("the touchy question"));
        assert_eq!(apply_pending(&path).unwrap(), None, "nothing armed, nothing changes");
        arm(&path, "NOTE").unwrap();
        assert!(armed(&path));
        assert_eq!(apply_pending(&path).unwrap().as_deref(), Some("the touchy question"));
        assert!(!armed(&path), "applied once");
        let lines: Vec<Value> = std::fs::read_to_string(&path).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        let edits: Vec<&Value> = lines.iter().filter(|e| e["type"] == "context_edit").collect();
        assert_eq!(edits[0]["targetId"], "u2");
        assert_eq!(edits[0]["replacement"]["content"][0]["text"], "NOTE");
        let hidden: Vec<&str> = edits[1..].iter().map(|e| { assert!(e["replacement"].is_null()); e["targetId"].as_str().unwrap() }).collect();
        assert_eq!(hidden, ["a2", "r2", "a3"], "the exchange goes; the earlier turns stay");
        assert!(dir.path().join("session.jsonl.downgrade-backup").exists());
        assert_eq!(lines.last().unwrap()["customType"], "heimdall_downgrade_drop");
        // The entries chain on the active branch.
        assert_eq!(edits[0]["parentId"], "a3");
    }

    #[test]
    fn normalize_strips_thinking_effort_suffixes_without_folding_distinct_models() {
        assert_eq!(normalize("gemini-4-neon-high"), "gemini-4-neon");
        assert_eq!(normalize("gemini-4-neon-medium"), "gemini-4-neon");
        assert_eq!(normalize("gemini-4-neon-low"), "gemini-4-neon");
        assert_eq!(normalize("gemini-4-neon-xhigh"), "gemini-4-neon");
        assert!(same("gemini-4-neon", "gemini-4-neon-high"));
        assert!(same("gpt-6.3-astra", "gpt-6-3-astra-medium"));
        assert!(same("claude-opus-5-5", "claude-opus-5-5-high"));
        assert!(!same("gemini-4-neon", "gemini-4-flash"));
        assert!(!same("claude-opus-5-5", "claude-sonnet-5-5"));
        assert!(!same("gemini-4-neon-high", "gemini-4-flash-high"));
    }
}
