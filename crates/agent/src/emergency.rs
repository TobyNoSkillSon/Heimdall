//! Emergency mode (docs/emergency.md; bug note 2026-10-26T23-59-23, ~00:05): when Heimdall's own agent
//! cannot answer (a spent plan quota, a failed sign-in, a provider failing again and again, or no answer at all), a T3
//! thread covers for him. Everything that would have woken the agent still goes into Pi's session, as context without
//! a turn, and is relayed to that cover thread, which answers Toby through the `heimdall-emergency` CLI.
//!
//! This module is the part without I/O: what counts as the agent failing, when to probe it again, which T3 harness
//! covers, the cover agent's first message, and its scoped token's file. The app owns the controller
//! (`crates/app/src/emergency.rs`); the Bridge owns the hold (`Bridge::hold_turns`).
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::{collections::VecDeque, path::Path};

/// Why the agent is down. `line` is what Toby and the cover agent are told.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cause {
    /// The plan's usage limit or the account's credit is spent. `reset_ms`: when it comes back, when the provider
    /// said; `line`: the quota module's own sentence (runtime/quota.mjs), when it sent one.
    Quota { reset_ms: Option<u64>, line: Option<String> },
    /// The provider rejected the sign-in or key, twice in a row.
    Auth(String),
    /// Requests failed `PROVIDER_FAILURES` times in a row within `PROVIDER_WINDOW_MS`.
    Provider(String),
    /// Toby's words or a running turn got no answer and no progress for `NO_ANSWER_MS`.
    NoAnswer,
}
impl Cause {
    pub fn kind(&self) -> &'static str {
        match self { Self::Quota { .. } => "quota", Self::Auth(_) => "auth", Self::Provider(_) => "provider", Self::NoAnswer => "no_answer" }
    }
    /// The island's one line: the agent is down, why, a backup agent is on it, nothing for Toby to do.
    pub fn island(&self) -> String {
        let why = match self {
            Self::Quota { reset_ms: Some(at), .. } => format!("Agent out of quota till {}", clock(*at)),
            Self::Quota { .. } => "Agent out of quota".into(),
            Self::Auth(_) => "Agent sign-in failed".into(),
            Self::Provider(_) => "Agent's provider failing".into(),
            Self::NoAnswer => "Agent not answering".into(),
        };
        format!("{why} · backup agent on it, nothing to do")
    }
    /// One plain sentence for the cover agent and the log.
    pub fn sentence(&self) -> String {
        match self {
            Self::Quota { line: Some(line), .. } => line.clone(),
            Self::Quota { reset_ms: Some(at), .. } => format!("The agent's plan usage limit is used up; it resets at {}.", clock(*at)),
            Self::Quota { .. } => "The agent's plan usage limit or credit is used up; the provider gave no reset time.".into(),
            Self::Auth(e) => format!("The agent's provider rejected its sign-in: {}", bounded(e, 300)),
            // night1114 relay (bug note 2026-11-13T10-58-09): a relay run's one failure is a Provider cause too, so the
            // sentence claims no count ("failed 3 requests in a row" was said of one failed run).
            Self::Provider(e) => format!("The agent's provider failed: {}", bounded(e, 300)),
            Self::NoAnswer => format!("The agent gave no answer and no progress for {} minutes.", NO_ANSWER_MS / 60_000),
        }
    }
    pub fn to_json(&self) -> Value {
        match self {
            Self::Quota { reset_ms, line } => json!({"kind":"quota","reset_ms":reset_ms,"line":line}),
            Self::Auth(e) | Self::Provider(e) => json!({"kind":self.kind(),"error":e}),
            Self::NoAnswer => json!({"kind":"no_answer"}),
        }
    }
    pub fn from_json(v: &Value) -> Option<Self> {
        let error = || v["error"].as_str().unwrap_or_default().to_owned();
        Some(match v["kind"].as_str()? {
            "quota" => Self::Quota { reset_ms: v["reset_ms"].as_u64(), line: v["line"].as_str().map(str::to_owned) },
            "auth" => Self::Auth(error()),
            "provider" => Self::Provider(error()),
            "no_answer" => Self::NoAnswer,
            _ => return None,
        })
    }
}
/// Local time of a Unix time in milliseconds: `HH:MM` today, else with its day (`Mon 13:01`; a week or more away
/// also its date, `Mon 9 Nov 13:01`). Bug note 2026-11-08T02-03-52: "next check at 13:01" meant Monday 9 Nov.
pub fn clock(ms: u64) -> String {
    clock_from(ms, crate::now_ms())
}
/// `clock` as seen at `now_ms` (tests pin the day).
pub fn clock_from(ms: u64, now_ms: u64) -> String {
    use chrono::TimeZone;
    let local = |ms: u64| chrono::Local.timestamp_millis_opt(ms as i64).single();
    let Some(t) = local(ms) else { return "?".into() };
    let Some(now) = local(now_ms) else { return t.format("%a %-d %b %H:%M").to_string() };
    let days = (t.date_naive() - now.date_naive()).num_days();
    match days {
        0 => t.format("%H:%M").to_string(),
        -6..=6 => t.format("%a %H:%M").to_string(),
        _ => t.format("%a %-d %b %H:%M").to_string(),
    }
}
/// At most `chars` characters of `s` (trimmed), cut on a character boundary and marked "…" when cut.
pub fn bounded(s: &str, chars: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= chars { s.into() } else { format!("{}…", s.chars().take(chars).collect::<String>()) }
}

/// What one failed request says about the agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// A spent plan limit or credit: it lasts until the window resets, so one is enough.
    Quota,
    /// A rejected sign-in or key.
    Auth,
    /// Anything else the provider or transport returned (a 5xx, an overload, a request that never started).
    Other,
}
/// The abort reason of the user's Stop, naming them as Personalise does ("Stopped by Toby" for Toby's profile).
pub fn stopped_by() -> String {
    format!("Stopped by {}", crate::identity::user())
}
/// The kind of a failed turn's error, `None` when it is not the agent failing (Toby's Stop, an abort, a reload).
pub fn classify(error: &str) -> Option<Failure> {
    let lower = error.to_ascii_lowercase();
    // Not the provider failing: Toby's Stop, aborts, the loop guard, a reply cut by its own length (review 27 Oct).
    if lower.trim().is_empty() || lower.contains(&stopped_by().to_lowercase()) || ["stopped by toby", "stopped by the user", "aborted", "cancelled", "canceled", "interrupted", "repeating loop", "settled without a successful reply"].iter().any(|p| lower.contains(p)) {
        return None;
    }
    // The quota task's own test (notice::quota_exhausted), plus a spent prepaid balance (26 Oct 22:02: "credit balance is
    // too low" from Anthropic): neither comes back by resending.
    // A spent prepaid balance (2 Nov 13:05: "402 Payment Required: Grok Build usage balance exhausted").
    if crate::notice::quota_exhausted(error) || lower.contains("credit balance") || crate::limits::parse(error, 0).is_some_and(|l| l.billing) {
        return Some(Failure::Quota);
    }
    // A status code as a number of its own: "401" inside a request id or a port is not one.
    let code = |c: &str| lower.match_indices(c).any(|(i, _)| {
        let digit = |b: Option<&u8>| b.is_some_and(u8::is_ascii_digit);
        !digit(i.checked_sub(1).and_then(|j| lower.as_bytes().get(j))) && !digit(lower.as_bytes().get(i + c.len()))
    });
    if code("401") || (code("403") && lower.contains("forbidden")) || ["unauthorized", "invalid api key", "invalid x-api-key", "authentication_error", "authentication failed", "failed to authenticate", "could not authenticate", "sign in again", "signed out", "invalid_api_key", "--provider-token"]
        .iter().any(|p| lower.contains(p)) {
        return Some(Failure::Auth);
    }
    Some(Failure::Other)
}

/// A rejected sign-in this many times in a row is a failure (one can be a token refreshed a moment late).
pub const AUTH_FAILURES: u32 = 2;
/// Other failed requests: this many in a row, within `PROVIDER_WINDOW_MS`. Pi's own retry already resends passing
/// errors (provider-retry.mjs), so each one here is a request that stayed failed.
pub const PROVIDER_FAILURES: usize = 3;
pub const PROVIDER_WINDOW_MS: u64 = 10 * 60_000;
/// Work waiting for an answer (a running turn, Toby's queued words) with no event from Pi for this long. A tool call
/// that is running or a compaction never counts: those are progress the agent cannot report.
pub const NO_ANSWER_MS: u64 = 5 * 60_000;

/// Decides when the agent has failed. Fed by the supervisor: every failed and successful turn, Pi's events, the
/// quota module's frames and a tick. A success clears everything: a blip never adds up across good turns.
#[derive(Debug, Default)]
pub struct Detector {
    auth: u32,
    other: VecDeque<u64>,
    last_error: String,
    quota: Option<(Option<u64>, Option<String>)>,
    /// Since when work has waited for an answer with no progress.
    waiting_since: Option<u64>,
    tools_running: u32,
    /// Since when a compaction Pi reported runs. It counts as progress only up to the harness's own compaction limit:
    /// a Pi killed mid-compaction never reports its end (27 Oct 03:25-03:53: no emergency in 28 dead minutes).
    compacting_since: Option<u64>,
    last_tick: Option<u64>,
    /// The reset time of the last quota warning (`event: "warning"`): a limit frame without one keeps it.
    warned_reset: Option<u64>,
}
/// Ticks further apart than this mean the Mac slept: the wait starts again (review 27 Oct).
const TICK_GAP_MS: u64 = 60_000;
/// A failed turn while the agent is on trial (the hand-back): no counting, the cover goes back on duty.
pub fn cause_of(error: &str) -> Option<Cause> {
    Some(match classify(error)? {
        Failure::Quota => Cause::Quota { reset_ms: None, line: None },
        Failure::Auth => Cause::Auth(error.into()),
        Failure::Other => Cause::Provider(error.into()),
    })
}
// The cause in plain words (bug notes 2026-11-13T10-57-01, 2026-11-13T10-58-09)
/// What failed, in a few plain words for the recovery card, the island and Heimdall's voice: "sign-in failed: 403 from
/// Cloudflare", never the raw provider text. `None` for a spent quota (the card says it its own way).
pub fn short_cause(cause: &Cause) -> Option<String> {
    match cause {
        Cause::Quota { .. } => None,
        Cause::Auth(e) => Some(format!("sign-in failed: {}", error_gist(e))),
        Cause::Provider(e) => Some(format!("provider error: {}", error_gist(e))),
        Cause::NoAnswer => Some(format!("no answer for {} minutes", NO_ANSWER_MS / 60_000)),
    }
}
/// A provider error's gist: its HTTP status and who sent it ("403 from Cloudflare", "529 overloaded"), else its first
/// words.
pub fn error_gist(error: &str) -> String {
    let lower = error.to_ascii_lowercase();
    let b = lower.as_bytes();
    let code = (0..b.len().saturating_sub(2)).find_map(|i| {
        // Bytes first: three ASCII digits are always on character boundaries (an em dash before a code is not).
        let edge = |j: Option<usize>| j.and_then(|j| b.get(j)).is_none_or(|x| !x.is_ascii_digit());
        (b[i..i + 3].iter().all(u8::is_ascii_digit) && matches!(b[i], b'4' | b'5') && edge(i.checked_sub(1)) && edge(Some(i + 3))).then(|| lower[i..i + 3].to_owned())
    });
    let phrase = |c: &str| match c {
        "400" => "bad request", "401" => "unauthorized", "402" => "payment required", "403" => "forbidden", "404" => "not found",
        "408" => "timed out", "429" => "rate limited", "500" => "server error", "502" => "bad gateway", "503" => "unavailable",
        "504" => "gateway timeout", "529" => "overloaded", _ => "",
    };
    match (code, lower.contains("cloudflare")) {
        (Some(c), true) => format!("{c} from Cloudflare"),
        (None, true) => "blocked by Cloudflare".into(),
        (Some(c), false) if !phrase(&c).is_empty() => format!("{c} {}", phrase(&c)),
        (Some(c), false) => format!("error {c}"),
        (None, false) => bounded(error.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("unknown error"), 80),
    }
}
/// A relay run's failure as a cause: a spent limit or balance T3 reported (`limits::parse`, with its window and reset,
/// named for `who`, the account), else as `cause_of` reads it (bug note 2026-11-02T14-47-37: "run failed" was all).
pub fn relay_cause(error: &str, who: &str, now_ms: u64) -> Option<Cause> {
    match crate::limits::parse(error, now_ms) {
        Some(limit) => Some(limit.cause(who, now_ms)),
        None => cause_of(error),
    }
}
impl Detector {
    /// The quota module's `heimdall_quota` frame with `event: "limit"`: the reset time and the sentence for the
    /// failure that follows (or came just before it).
    /// A warned reset that has passed (`now_ms`) names an old window: it is dropped, never given as this limit's.
    pub fn quota_frame(&mut self, frame: &Value, now_ms: u64) -> Option<Cause> {
        if self.warned_reset.is_some_and(|at| at <= now_ms) { self.warned_reset = None; }
        if frame["event"] == "warning" {
            if let Some(at) = frame["resets_at_ms"].as_u64().filter(|&at| at > now_ms) { self.warned_reset = Some(at); }
            return None;
        }
        if frame["event"] != "limit" { return None; }
        let reset = frame["resets_at_ms"].as_u64().or(self.warned_reset);
        let line = frame["line"].as_str().map(str::to_owned);
        self.quota = Some((reset, line.clone()));
        Some(Cause::Quota { reset_ms: reset, line })
    }
    /// A turn ended with `error`. `Some` when that makes the agent failed.
    pub fn failed(&mut self, error: &str, now_ms: u64) -> Option<Cause> {
        self.waiting_since = None;
        match classify(error)? {
            Failure::Quota => {
                let (reset_ms, line) = self.quota.clone().unwrap_or_default();
                Some(Cause::Quota { reset_ms, line })
            }
            Failure::Auth => {
                self.auth += 1;
                (self.auth >= AUTH_FAILURES).then(|| Cause::Auth(error.into()))
            }
            Failure::Other => {
                self.other.push_back(now_ms);
                while self.other.front().is_some_and(|t| now_ms.saturating_sub(*t) > PROVIDER_WINDOW_MS) { self.other.pop_front(); }
                self.last_error = error.into();
                (self.other.len() >= PROVIDER_FAILURES).then(|| Cause::Provider(self.last_error.clone()))
            }
        }
    }
    /// A turn answered: the agent works.
    pub fn answered(&mut self) {
        *self = Self { tools_running: self.tools_running, compacting_since: self.compacting_since, last_tick: self.last_tick, warned_reset: self.warned_reset, ..Self::default() };
    }
    /// A new Pi process: the old one's running tools and compaction died with it.
    pub fn new_process(&mut self) {
        self.tools_running = 0;
        self.compacting_since = None;
    }
    /// Any event from Pi is progress; tool and compaction events also say whether silence is expected.
    pub fn event(&mut self, value: &Value, now_ms: u64) {
        match value["type"].as_str() {
            Some("tool_execution_start") => self.tools_running += 1,
            Some("tool_execution_end") => self.tools_running = self.tools_running.saturating_sub(1),
            Some("compaction_start") => { self.compacting_since.get_or_insert(now_ms); }
            Some("compaction_end") => self.compacting_since = None,
            Some("agent_settled") => { self.tools_running = 0; self.compacting_since = None; }
            _ => {}
        }
        if self.waiting_since.is_some() { self.waiting_since = Some(now_ms); }
    }
    /// The supervisor's tick: `waiting` is true while a turn runs or Toby's words wait for one.
    pub fn tick(&mut self, waiting: bool, now_ms: u64) -> Option<Cause> {
        if self.last_tick.replace(now_ms).is_some_and(|t| now_ms.saturating_sub(t) > TICK_GAP_MS) { self.waiting_since = None; }
        let compacting = self.compacting_since.is_some_and(|t| now_ms.saturating_sub(t) < crate::delivery::COMPACTION_WAIT.as_millis() as u64);
        if !waiting || self.tools_running > 0 || compacting { self.waiting_since = None; return None; }
        let since = *self.waiting_since.get_or_insert(now_ms);
        (now_ms.saturating_sub(since) >= NO_ANSWER_MS).then(|| { self.waiting_since = None; Cause::NoAnswer })
    }
}

/// When to look at the agent again. A known reset waits for it (plus a minute: windows open a little late); otherwise
/// 2 minutes, doubling to 30. A probe is one tiny request (or a sign-in check), never a turn.
pub fn next_probe_ms(cause: &Cause, failed_probes: u32, now_ms: u64) -> u64 {
    if let Cause::Quota { reset_ms: Some(at), .. } = cause {
        if *at + 60_000 > now_ms { return at + 60_000; }
    }
    now_ms + (2 * 60_000u64 << failed_probes.min(4)).min(30 * 60_000)
}

/// One T3 harness that could cover.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Harness {
    pub instance: String,
    pub driver: String,
    pub name: String,
    pub model: String,
}
/// Whether a T3 driver runs on the same subscription as Heimdall's provider, so it fails with it: ChatGPT sign-in
/// (`openai`) is what Codex runs on (26 Oct 23:33: Codex threads hit the same quota), OpenCode Go is OpenCode's.
pub fn shares_subscription(provider: &str, driver: &str) -> bool {
    let driver = driver.to_ascii_lowercase();
    match provider {
        crate::provider::CHATGPT => driver.contains("codex"),
        crate::provider::OPENCODE_GO => driver.contains("opencode"),
        _ => false,
    }
}
/// The Claude models relay mode can run: the models of T3's first Claude instance, as (id, name).
pub fn relay_models(catalog: &Value) -> Vec<(String, String)> {
    catalog["providers"].as_array().into_iter().flatten()
        .find(|p| p["driverKind"].as_str().or(p["providerInstanceId"].as_str()).is_some_and(|d| d.to_ascii_lowercase().contains("claude")))
        .and_then(|p| p["models"].as_array())
        .into_iter().flatten()
        .filter_map(|m| { let id = m["id"].as_str()?; Some((id.to_owned(), m["label"].as_str().or(m["name"].as_str()).unwrap_or(id).to_owned())) })
        .collect()
}
/// The Claude accounts relay mode can run on: T3's Claude provider instances that can run (not disabled, full access
/// offered), as (instance id, display name), in T3's order (Agent ▸ Model ▸ Claude Code subscription's account rows).
pub fn relay_accounts(catalog: &Value) -> Vec<(String, String)> {
    catalog["providers"].as_array().into_iter().flatten()
        .filter(|p| p["driverKind"].as_str().or(p["providerInstanceId"].as_str()).is_some_and(|d| d.to_ascii_lowercase().contains("claude")))
        .filter(|p| !p["constraints"].as_array().into_iter().flatten().any(|c| c.as_str().is_some_and(|c| c.to_ascii_lowercase().contains("disabled"))))
        .filter(|p| p["runtimeModes"].as_array().is_none_or(|m| m.iter().any(|x| x == "full-access")))
        .filter_map(|p| { let id = p["providerInstanceId"].as_str()?; Some((id.to_owned(), p["displayName"].as_str().unwrap_or(id).to_owned())) })
        .collect()
}
// ---- t3native ----
/// The relay-only Agent and Model list: every T3 agent account that can run as the relay (any harness: Claude Code,
/// Codex, Grok…; not disabled, full access offered), in T3's order, as (instance id, display name, its models as
/// (id, name)).
pub fn relay_routes(catalog: &Value) -> Vec<(String, String, Vec<(String, String)>)> {
    catalog["providers"].as_array().into_iter().flatten()
        .filter(|p| heimdall_emergency::driver::can_relay(p))
        .filter_map(|p| {
            let id = p["providerInstanceId"].as_str()?;
            let models: Vec<(String, String)> = heimdall_emergency::driver::models(p)
                .filter_map(|m| { let mid = m["id"].as_str()?; Some((mid.to_owned(), m["label"].as_str().or(m["name"].as_str()).unwrap_or(mid).to_owned())) })
                .collect();
            (!models.is_empty()).then(|| (id.to_owned(), p["displayName"].as_str().unwrap_or(id).to_owned(), models))
        })
        .collect()
}
// ---- end t3native ----
/// The default order, both editions: Claude, then Codex, then the rest. The relay is Heimdall's main assistant, not a
/// delegate: Toby, 30 Oct 06:30, allows Claude → Codex (and back) for it when no account of the failed provider works
/// (Assistant/Plans/relay-account-routing-2026-10-30.md). Delegates stay Claude only (27 Oct 03:25: "do not spawn
/// Codex subagents like ever"; `delegate_task` is untouched by this order).
pub fn default_order() -> Vec<String> {
    let order: &[&str] = &["claude", "codex", "*"];
    order.iter().map(|s| s.to_string()).collect()
}

/// A harness that could not run ends its turn with the provider's error as the whole reply ("API Error: 429 …",
/// "Claude AI usage limit reached|…", "Credit balance is too low"). Only such a reply counts: a cover agent that
/// answered will talk about the quota too (lab 27 Oct 00:50: "Emergency mode since 00:50: The agent's plan usage
/// limit…" was taken for the harness failing, and three working harnesses were archived). Codex prints its own the
/// same way, sometimes after "Error: " ("Error: stream disconnected before completion: …", "unexpected status 401 …");
/// a bare "Error: …" is no such shape: the relay's real answer "Error: the linker failed, I'm fixing it." is a reply.
/// After "Error: " the transport and retry failures count too ("Error: connect ECONNREFUSED 127.0.0.1:443",
/// "Error: Request timed out.", "Error: exceeded retry limit, last status: 429 …"): review 14 Nov should-fix 1.
pub fn harness_error_reply(reply: &str) -> bool {
    let lower = reply.trim().to_ascii_lowercase().replace('\u{2019}', "'");
    let after_error = lower.strip_prefix("error:").map(str::trim_start);
    let shape = after_error.unwrap_or(lower.as_str());
    // T3's sign-in text names two folders, so it can pass the length limit; it is matched whole.
    own_sign_in_error(reply) || lower.len() < 400 && (["api error", "claude ai usage limit", "credit balance is too low", "invalid api key", "please run /login",
        "you've hit your", "you have hit your", "usage limit reached", "stream disconnected", "unexpected status", "stream error"]
        .iter().any(|p| shape.starts_with(p))
        || after_error.is_some_and(|s| ["connect ", "getaddrinfo", "request timed out", "connection error", "exceeded retry limit",
            "quota exceeded", "fetch failed", "socket hang up", "read econnreset", "econnrefused", "econnreset", "etimedout"]
            .iter().any(|p| s.starts_with(p))))
}
/// Whether `reply` is, whole, Claude Code's own sign-in error (bug note 2026-11-29T07-16-27): one line, a known error and
/// at most its known advice. A reply that quotes or discusses one ("Failed to authenticate: … was this morning's
/// error") is a reply.
pub fn own_sign_in_error(reply: &str) -> bool {
    let t = reply.trim().to_ascii_lowercase().replace('`', "").replace('\u{2019}', "'");
    if t.contains('\n') { return false; }
    let t = t.strip_prefix("run failed: ").unwrap_or(&t);
    let t = t.strip_prefix("provider error: ").unwrap_or(t);
    // T3 Code's own text for a refused Claude sign-in, whole; the folders it names are the only part that varies.
    if let Some(rest) = t.strip_prefix("claude could not authenticate. for subscription login, run claude auth login on this environment's machine") {
        let Some(middle) = rest.trim_end_matches('.').strip_suffix(", then start a new thread. for api-key authentication, check this instance's configured credentials") else { return false };
        let folders = || {
            let m = middle.strip_prefix(" from \"")?.strip_suffix('"')?;
            let (cwd, dir) = m.split_once("\", with claude_config_dir set to \"")?;
            Some(!cwd.contains('"') && !dir.contains('"'))
        };
        return middle.is_empty() || folders() == Some(true);
    }
    let advice = |rest: &str| ["", "please run /login", "run claude auth login to sign in again",
        "run claude auth login to sign in again, or use claude setup-token and set claude_code_oauth_token for unattended jobs"]
        .contains(&rest.trim_matches(|c: char| c == '.' || c == '\u{b7}' || c.is_whitespace()));
    if let Some(rest) = t.strip_prefix("failed to authenticate. api error: 401") {
        let rest = rest.trim();
        let rest = rest.strip_prefix("invalid authentication credentials").unwrap_or(rest).trim();
        return advice(rest) || (rest.starts_with('{') && serde_json::from_str::<Value>(rest).is_ok());
    }
    ["failed to authenticate: this login reached its time limit and cannot be renewed", "failed to authenticate: oauth session expired and could not be refreshed",
     "failed to authenticate: oauth token revoked", "oauth token revoked"]
        .iter().any(|p| t.strip_prefix(p).is_some_and(advice))
}
/// The CLI's grant: 256 random bits as hex (two v4 UUIDs).
pub fn new_token() -> String {
    format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple())
}
/// Where the cover agent's connection lives inside Heimdall's data folder.
pub const DIR: &str = "emergency";
pub const CONNECTION: &str = "connection.json";
/// The CLI's connection: the scoped MCP server, its token and the cover thread it was issued for. The folder is 0700
/// and the file 0600, written atomically; it exists only while emergency mode is on.
pub fn write_connection(data: &Path, url: &str, token: &str, thread: &str) -> Result<()> {
    write_hop_connection(data, url, token, thread, None)
}

/// During a switch the current named caller can still discover its own endpoint.
/// Both grants have the same private, atomic lifetime on disk.
pub fn write_hop_connection(data: &Path, url: &str, token: &str, thread: &str,
    incumbent: Option<(&str, &str, &str)>) -> Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let dir = data.join(DIR);
    std::fs::create_dir_all(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    let mut body = json!({"url":url,"token":token,"thread":thread,"issued_ms":crate::now_ms()});
    if let Some((id, address, bearer)) = incumbent {
        body["incumbent"] = json!({"thread":id,"url":address,"token":bearer});
    }
    let body = body.to_string();
    let tmp = dir.join(format!(".{CONNECTION}.{}", uuid::Uuid::new_v4().simple()));
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        f.write_all(body.as_bytes())?;
        f.sync_all()?;
    }
    // ---- night1206 relay ---- the thread the grant leaves is remembered as replaced, so its late calls are told so.
    // Recorded before the grant moves: the new grant is the last thing to appear, as before.
    heimdall_emergency::retired::record_move(data, granted_thread(data).as_deref(), thread, crate::now_ms());
    std::fs::rename(&tmp, dir.join(CONNECTION)).context("emergency connection not written")?;
    Ok(())
}
/// ---- night1206 relay ---- The thread the grant names now, if any.
fn granted_thread(data: &Path) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(data.join(DIR).join(CONNECTION)).ok()?).ok()?;
    v["thread"].as_str().map(str::to_owned)
}
/// The token dies with emergency mode: the file goes (the server stops accepting it on its own).
pub fn remove_connection(data: &Path) -> Result<()> {
    // ---- night1206 relay ---- a relay thread whose grant ends is remembered as replaced once another one starts.
    if let Some(old) = granted_thread(data) { heimdall_emergency::retired::record_move(data, Some(&old), "", crate::now_ms()); }
    match std::fs::remove_file(data.join(DIR).join(CONNECTION)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// Why the relay acts for Heimdall: Toby chose it (relay mode), or the agent failed (emergency mode).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason { #[default] Emergency, Chosen }

/// The relay thread's first message (~00:05 and 19:50: "this is the emergency protocol, continue
/// Heimdall's work"). The relay's system prompt comes first, whole (`relay_prompt`); the conversation itself goes in a
/// private context file: T3 caps a first message at 120,000 characters, and the takeover carries far more
/// (`CONTEXT_BYTES`).
pub struct Brief<'a> {
    pub reason: Reason,
    /// Emergency mode's cause.
    pub cause: Option<&'a Cause>,
    pub since_ms: u64,
    /// The CLI as the relay runs it, with `--data-dir` even for the default profile.
    pub cli: &'a str,
    /// docs/emergency.md as this build ships it (docs/claude-relay.md beside it).
    pub docs: &'a str,
    /// The relay's whole system prompt, filled (`relay_prompt::text`): it goes first, between `PROMPT_START` and
    /// `PROMPT_END`, since T3 threads take no system prompt.
    pub prompt: &'a str,
    /// The context file (`write_context`).
    pub context: &'a str,
    /// The recent conversation, oldest first, already bounded (`TAIL_BYTES`).
    pub tail: &'a str,
    /// The plan lists, already bounded.
    pub plan: &'a str,
    /// Relay mode only: a switch Toby asked for (relay on, or another relay model or account) that this thread
    /// completes, named as the model or account it now runs on. The thread confirms it once instead of NO_REPLY
    /// (bug note 2026-11-10T06-19-44). With whether Toby asked for it: a change the agent (or a settings.json edit)
    /// made itself is confirmed without saying he asked (review 1111).
    pub switched: Option<(&'a str, bool)>,
}
/// The first message's opening, word for word: emergency mode, then relay mode.
pub const OPENING: &str = "This is Heimdall's emergency protocol. Heimdall's agent failed, and you now act as Heimdall: continue his work.";
pub const OPENING_RELAY: &str = "You are Heimdall's agent now.";
/// The relay opening's second sentence (`{user}`: the configured name, `identity::tokens`).
const RELAY_CHOICE: &str = "{user} chose to run Heimdall through you, a T3 Code thread, instead of his built-in agent.";
// ---- t3native ---- Heimdall T3 has no built-in agent (parity gaps 14-15, 21 Nov): its relay is told so, never to wait
// for a switch back; a cover thread hands back to the relay's account, not to a built-in agent.
const RELAY_CHOICE_T3: &str = "Heimdall has no built-in agent: you, a T3 Code thread, are its agent for as long as it runs.";
/// The relay-only agent (no built-in agent to hand back to): Heimdall T3 and the public edition from 0.2. Its name is
/// plain "Heimdall" in both since the rename of 4 Dec.
const T3: bool = cfg!(feature = "relay-only");
const APP: &str = "Heimdall";
/// The delimiters around the system prompt at the top of the first message.
pub const PROMPT_START: &str = "<system_prompt>";
pub const PROMPT_END: &str = "</system_prompt>";
/// T3's cap on a thread's first message, in characters.
pub const FIRST_MESSAGE_CHARS: usize = 120_000;
/// The conversation's last part in the first message itself, and the plan.
pub const TAIL_BYTES: usize = 12 * 1024;
pub const PLAN_BYTES: usize = 16 * 1024;
/// The context file's conversation: the last 100,000 tokens of it at about 4 bytes a token (Toby, 19:50: "the last
/// ~100k tokens of what Heimdall had").
pub const CONTEXT_BYTES: usize = 400 * 1024;
pub const CONTEXT: &str = "context.md";
impl Brief<'_> {
    pub fn text(&self) -> String {
        let cli = self.cli;
        let emergency = self.reason == Reason::Emergency;
        let cause = match (emergency, self.cause) {
            (true, Some(c)) => format!("\n\nWhat failed ({}): {}{}", c.kind(), c.sentence(),
                if matches!(c, Cause::Quota { line: Some(_), .. }) { "\nHeimdall already said that sentence aloud: don't repeat it." } else { "" }),
            _ => String::new(),
        };
        // The fixed words name the user as Personalise does; the context, tail and plan are data and are not filled.
        let names = crate::identity::current();
        let user = crate::identity::user_of(&names);
        let end = match (emergency, T3) {
            (true, false) => " Hand back early with emergency_end; Heimdall checks his agent first and tells you if it still fails.".to_owned(),
            // ---- t3native ---- a cover thread hands back to the relay-only agent's relay, not to a built-in agent.
            (true, true) => format!(" Hand back early with emergency_end; {APP} checks the relay's account first and tells you if it still fails."),
            _ => String::new(),
        };
        let now: String = if emergency {
            let wrap = if T3 { format!(" {APP} checks the relay's account by itself and tells you here when to wrap up.") } else { " Heimdall checks his agent by himself and tells you here when to wrap up.".to_owned() };
            format!("Now: find in the context what {{user}} and Heimdall were doing and left unfinished, pick it up, and tell {{user}} in one \
short message (your reply to this message): what broke, that you have it, and what you are continuing. After that, speak \
only when he talks to you or must act.{wrap}")
        } else if let Some((what, by_owner)) = self.switched {
            let who = if by_owner { "{user} asked for this switch" } else { "Heimdall's settings were switched to this relay (not by {user}'s click)" };
            let until = if T3 { "Then act for Heimdall." } else { "Then act for Heimdall until {user} switches back; you will be told here." };
            format!("Now: read the context. {who} and it just completed: reply to this message with \
one short line confirming it, naming the model or account you now run on ({what}). {until}")
        } else {
            let until = if T3 { "You act for Heimdall for as long as it runs." } else { "You act for Heimdall until {user} switches back; you will be told here." };
            format!("Now: read the context. Reply NO_REPLY to this message unless something in the context needs {{user}} now. {until}")
        };
        let now = crate::identity::tokens(&now, &names);
        let text = format!("{opening}{cause}
You are the only agent acting for Heimdall now.

Your system prompt is above, Heimdall's own with the relay's notes: you are that agent; you run here instead of inside \
Heimdall, so where it names a tool, use his MCP tools. Then read your context, in pages: {context} (Heimdall's recent \
conversation, oldest first, the last 100,000 tokens of it; the open plan; the T3 tasks he follows).

How to act: Heimdall's own tools, {every}, as mcp__heimdall__<tool> (speak, island_notice, \
plan_edit, delegate_task ...); emergency_status says who you are, since when, and the next check.{end} Without MCP tools, only a shell already carrying this relay's T3CODE_THREAD_ID may run \
`{cli} tools` or `{cli} call <tool> '<json>'`. Otherwise wait for the recovery notice and bind through MCP. \
Never set the ID or share the token.

Everything that would wake Heimdall arrives here: what {user_s} said as bare transcript lines, the rest as a message headed [For Heimdall, …]: typed or clicked, a
task finished, a T3 thread asks, a scheduled wake, {user} pressed Stop. Answer it as Heimdall would. Your final reply to
each message is spoken to {user} in Heimdall's voice and shown on the island, exactly like his own replies: short spoken
words, no markdown, never what you already said with `speak`. Reply NO_REPLY when nothing should be said. Do not repeat
as news what he already heard, but the context's task lines and its \"Already told\" list are history only: they never
show that a task result arriving after them reached him. Tell him each new result once, what finished and its result,
even if issues remain open (bug notes 2026-11-14T09-16-42, 2026-12-15T02-53-07). Everything you
do with his tools is written into Heimdall's conversation, so he knows it when he is back. Protocol: {docs}

{now}

Heimdall's recent conversation, the last part (the whole context is in the file):
{tail}

Plan:
{plan}",
            opening = if emergency { OPENING.to_string() } else { format!("{OPENING_RELAY} {}", crate::identity::tokens(if T3 { RELAY_CHOICE_T3 } else { RELAY_CHOICE }, &names)) },
            every = if T3 { "every one Heimdall has" } else { "every one his built-in agent has" },
            user_s = crate::identity::user_start(),
            context = self.context, docs = self.docs,
            tail = if self.tail.trim().is_empty() { "(nothing recent)".into() } else { dedup_consecutive_lines(self.tail) },
            plan = if self.plan.trim().is_empty() { "(empty)" } else { self.plan });
        // Personalise (26 Oct): the configured names, as in the agent's own prompt.
        // The prompt has its names already (`harness::fill_prompt`).
        let text = crate::identity::names_only(&text, &crate::identity::current());
        let text = if emergency { text + &format!("\n\nDown since {}.", clock(self.since_ms)) } else { text };
        // Scope the generated prompt's bash fallback before the relay sees it.
        let prompt = self.prompt.trim_end().replacen("run the same tools from bash through", "only if bash inherited this relay's T3CODE_THREAD_ID, use", 1);
        let message = format!("{PROMPT_START}\n{prompt}\n{PROMPT_END}\n\n{text}");
        // ---- t3native ---- Heimdall T3's server is `heimdall_t3`: its tools are `mcp__heimdall_t3__*`, in the prompt and
        // the brief alike; after a switchover it keeps the installed Heimdall's `mcp__heimdall__*` (`mcp::worded`).
        if cfg!(feature = "t3-identity") { heimdall_emergency::mcp::worded(&message) } else { message }
    }
}
/// The takeover's context file (0600 in the 0700 folder): the cause, the conversation, the plan and the tasks.
pub fn write_context(data: &Path, body: &str) -> Result<std::path::PathBuf> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let dir = data.join(DIR);
    std::fs::create_dir_all(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    let path = dir.join(CONTEXT);
    let tmp = dir.join(format!(".{CONTEXT}.{}", uuid::Uuid::new_v4().simple()));
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        f.write_all(body.as_bytes())?;
    }
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}
/// Collapse exact consecutive duplicate non-empty lines from mirrored context tails.
pub fn dedup_consecutive_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev: Option<&str> = None;
    for (i, line) in text.lines().enumerate() {
        if !line.trim().is_empty() && prev == Some(line) {
            continue;
        }
        if i > 0 && !out.is_empty() {
            out.push('\n');
        }
        out.push_str(line);
        prev = Some(line);
    }
    if text.ends_with('\n') && !out.ends_with('\n') {
        out.push('\n');
    }
    out
}
/// The last `max` bytes of `text` on a line boundary.
pub fn tail_bytes(text: &str, max: usize) -> String {
    if text.len() <= max { return text.into(); }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) { start += 1; }
    let cut = &text[start..];
    cut.split_once('\n').map_or(cut, |(_, rest)| rest).into()
}

/// One input the hold relayed to the cover thread instead of waking the agent (`Bridge::hold_turns`).
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Relayed {
    pub id: String,
    /// `wake` (Toby's voice), `typed`, or a notice kind (`answer`, `question`, `event`, `result`, `scheduled`).
    pub kind: String,
    pub text: String,
    pub images: Vec<crate::protocol::Attachment>,
}
pub type Relay = std::sync::Arc<dyn Fn(Relayed) + Send + Sync>;
/// The line in front of each held input in Pi's session: it reached the cover agent, not a turn of his.
pub const HELD: &str = "[Relayed: this reached the relay agent (a T3 thread acting as you), so it started no turn of yours.]";

#[cfg(test)]
mod tests {
    #[test]
    fn clock_names_the_day_when_it_is_not_today() {
        use chrono::TimeZone;
        let at = |d, h, m| chrono::Local.with_ymd_and_hms(2026, 11, d, h, m, 0).single().unwrap().timestamp_millis() as u64;
        let now = at(8, 0, 48);
        // Bug note 2026-11-08T02-03-52: Saturday 00:48, the next check is Monday 13:01.
        assert_eq!(super::clock_from(at(9, 13, 1), now), "Mon 13:01");
        assert_eq!(super::clock_from(at(8, 13, 1), now), "13:01");
        assert_eq!(super::clock_from(at(6, 12, 8), now), "Fri 12:08");
        assert_eq!(super::clock_from(at(20, 9, 0), now), "Fri 20 Nov 09:00");
    }

    use super::*;

    const QUOTA: &str = "The ChatGPT user has reached their Subscription Sharing usage limit. Ask the user to try again after their usage limit resets or use an API key instead.";

    #[test]
    fn a_spent_quota_fails_the_agent_at_once_with_the_reset_the_quota_module_sent() {
        let mut d = Detector::default();
        let frame = json!({"type":"heimdall_quota","event":"limit","provider":"openai","line":"ChatGPT's five-hour limit is used up; it resets at 03:04.","resets_at_ms":1_793_066_649_000u64});
        d.quota_frame(&frame, 1_000);
        let cause = d.failed(QUOTA, 1_000).unwrap();
        assert_eq!(cause, Cause::Quota { reset_ms: Some(1_793_066_649_000), line: Some("ChatGPT's five-hour limit is used up; it resets at 03:04.".into()) });
        assert_eq!(cause.sentence(), "ChatGPT's five-hour limit is used up; it resets at 03:04.");
        assert!(cause.island().starts_with("Agent out of quota till ") && cause.island().ends_with("· backup agent on it, nothing to do"));
        // Without the frame: still a quota, with no time invented.
        assert_eq!(Detector::default().failed("429 usage_limit_reached", 1), Some(Cause::Quota { reset_ms: None, line: None }));
        assert_eq!(Detector::default().failed("400 Your credit balance is too low to access the Anthropic API", 1).unwrap().kind(), "quota");
    }

    #[test]
    fn one_passing_error_never_flips_and_a_success_clears_the_count() {
        let mut d = Detector::default();
        assert_eq!(d.failed("503 Service Unavailable", 0), None);
        assert_eq!(d.failed("529 overloaded_error", 1_000), None);
        d.answered();
        assert_eq!(d.failed("503 Service Unavailable", 2_000), None);
        assert_eq!(d.failed("503 Service Unavailable", 3_000), None);
        assert!(matches!(d.failed("Anthropic did not answer within 120 seconds", 4_000), Some(Cause::Provider(e)) if e.contains("did not answer")));
        // Spread over more than the window: not "again and again".
        let mut d = Detector::default();
        assert_eq!(d.failed("503", 0), None);
        assert_eq!(d.failed("503", PROVIDER_WINDOW_MS + 1), None);
        assert_eq!(d.failed("503", 2 * PROVIDER_WINDOW_MS + 2), None);
        // A rejected sign-in needs two in a row; Toby's Stop and aborts are not failures.
        let mut d = Detector::default();
        assert_eq!(d.failed("401 Unauthorized", 0), None);
        assert!(matches!(d.failed("ChatGPT: sign in again", 1), Some(Cause::Auth(_))));
        let mut d = Detector::default();
        for _ in 0..5 { assert_eq!(d.failed("Stopped by Toby", 0), None); assert_eq!(d.failed("Request was aborted", 0), None); }
    }

    /// Ticks every 10 s, as the supervisor's.
    fn ticks(d: &mut Detector, waiting: bool, from: u64, to: u64) -> Option<Cause> {
        (from..=to).step_by(10_000).find_map(|t| d.tick(waiting, t))
    }
    #[test]
    fn no_answer_needs_five_quiet_minutes_and_a_running_tool_or_compaction_is_not_silence() {
        let mut d = Detector::default();
        assert_eq!(ticks(&mut d, true, 0, NO_ANSWER_MS - 10_000), None);
        assert_eq!(d.tick(true, NO_ANSWER_MS), Some(Cause::NoAnswer));
        // Progress restarts the clock; nothing waiting stops it.
        let mut d = Detector::default();
        assert_eq!(ticks(&mut d, true, 0, NO_ANSWER_MS - 20_000), None);
        d.event(&json!({"type":"message_update"}), NO_ANSWER_MS - 10_000);
        assert_eq!(ticks(&mut d, true, NO_ANSWER_MS - 10_000, 2 * NO_ANSWER_MS - 20_000), None);
        assert_eq!(ticks(&mut d, false, 2 * NO_ANSWER_MS, 3 * NO_ANSWER_MS), None);
        // A ten-minute bash call is work, not silence.
        let mut d = Detector::default();
        d.event(&json!({"type":"tool_execution_start"}), 0);
        assert_eq!(ticks(&mut d, true, 0, 2 * NO_ANSWER_MS), None);
        d.event(&json!({"type":"tool_execution_end"}), 2 * NO_ANSWER_MS);
        assert_eq!(ticks(&mut d, true, 2 * NO_ANSWER_MS, 3 * NO_ANSWER_MS - 10_000), None);
        assert_eq!(d.tick(true, 3 * NO_ANSWER_MS), Some(Cause::NoAnswer));
        let mut d = Detector::default();
        d.event(&json!({"type":"compaction_start"}), 0);
        assert_eq!(ticks(&mut d, true, 0, 3 * NO_ANSWER_MS), None);
        // A Mac asleep with a turn running: the first tick after waking starts the wait, it never ends it.
        let mut d = Detector::default();
        assert_eq!(d.tick(true, 0), None);
        assert_eq!(d.tick(true, 2 * 60 * 60_000), None);
        assert_eq!(ticks(&mut d, true, 2 * 60 * 60_000, 2 * 60 * 60_000 + NO_ANSWER_MS - 10_000), None);
    }

    /// Night audit H7 (27 Oct 03:25-03:53): Pi died mid-compaction, its `compaction_end` never came, and the
    /// detector took 28 dead minutes for a compaction. A new process clears it; without one, a compaction counts as
    /// progress only up to the harness's own compaction limit.
    #[test]
    fn a_compaction_that_died_with_its_pi_does_not_hide_a_dead_agent() {
        let limit = crate::delivery::COMPACTION_WAIT.as_millis() as u64;
        let mut d = Detector::default();
        d.event(&json!({"type":"compaction_start"}), 0);
        d.new_process();
        assert_eq!(ticks(&mut d, true, 10_000, NO_ANSWER_MS + 10_000), Some(Cause::NoAnswer), "the new Pi is not compacting");
        let mut d = Detector::default();
        d.event(&json!({"type":"tool_execution_start"}), 0);
        d.new_process();
        assert_eq!(ticks(&mut d, true, 10_000, NO_ANSWER_MS + 10_000), Some(Cause::NoAnswer), "nor running the old one's tools");
        // No end ever arrives: the compaction stops counting at the harness's limit.
        let mut d = Detector::default();
        d.event(&json!({"type":"compaction_start"}), 0);
        assert_eq!(ticks(&mut d, true, 0, limit - 10_000), None);
        assert_eq!(ticks(&mut d, true, limit, limit + NO_ANSWER_MS + 10_000), Some(Cause::NoAnswer));
        // A repeated start frame does not move the start.
        let mut d = Detector::default();
        d.event(&json!({"type":"compaction_start"}), 0);
        d.event(&json!({"type":"compaction_start"}), limit - 10_000);
        assert_eq!(ticks(&mut d, true, limit, limit + NO_ANSWER_MS + 10_000), Some(Cause::NoAnswer));
    }
    /// Bug note 2026-10-27T02-40: the warning frame named the reset, the limit frame did not, and `status` gave the
    /// next probe as if it were the reset.
    #[test]
    fn a_limit_frame_without_a_reset_keeps_the_one_its_warning_named() {
        let reset = 1_793_066_649_000u64;
        let warning = json!({"type":"heimdall_quota","event":"warning","resets_at_ms":reset,"line":"80% used"});
        let limit = json!({"type":"heimdall_quota","event":"limit","line":"ChatGPT's limit is used up."});
        let mut d = Detector::default();
        assert_eq!(d.quota_frame(&warning, reset - 3_600_000), None);
        d.answered();
        let cause = d.quota_frame(&limit, reset - 60_000).unwrap();
        assert_eq!(cause, Cause::Quota { reset_ms: Some(reset), line: Some("ChatGPT's limit is used up.".into()) });
        assert_eq!(d.failed(QUOTA, 1_000), Some(cause));
        // Review 27 Oct: a warning whose reset has passed is an old window's; the next limit's reset is unknown.
        let mut d = Detector::default();
        d.quota_frame(&warning, reset - 3_600_000);
        let cause = d.quota_frame(&limit, reset + 60_000).unwrap();
        assert_eq!(cause, Cause::Quota { reset_ms: None, line: Some("ChatGPT's limit is used up.".into()) });
        // A warning that arrives already past its reset is not kept either.
        let mut d = Detector::default();
        d.quota_frame(&warning, reset + 1);
        assert_eq!(d.quota_frame(&limit, reset + 2), Some(Cause::Quota { reset_ms: None, line: Some("ChatGPT's limit is used up.".into()) }));
    }

    #[test]
    fn status_codes_count_only_as_numbers_of_their_own_and_a_trial_failure_needs_no_count() {
        assert_eq!(classify("401 Unauthorized"), Some(Failure::Auth));
        assert_eq!(classify("HTTP 403 Forbidden"), Some(Failure::Auth));
        assert_eq!(classify("503 upstream error (request req_4012345)"), Some(Failure::Other));
        assert_eq!(classify("connect to 127.0.0.1:14010 refused"), Some(Failure::Other));
        assert_eq!(classify("Pi settled without a successful reply"), None);
        assert_eq!(cause_of("503 Service Unavailable"), Some(Cause::Provider("503 Service Unavailable".into())));
        assert_eq!(cause_of("Stopped by Toby"), None);
        assert_eq!(cause_of(&stopped_by()), None, "the configured user's Stop is not the provider failing");
    }

    #[test]
    fn probes_wait_for_a_known_reset_and_otherwise_back_off_to_half_an_hour() {
        let quota = Cause::Quota { reset_ms: Some(10_000_000), line: None };
        assert_eq!(next_probe_ms(&quota, 0, 1_000), 10_060_000);
        // A reset already past: back off like any other cause.
        assert_eq!(next_probe_ms(&quota, 0, 20_000_000), 20_000_000 + 120_000);
        let steps: Vec<u64> = (0..7).map(|n| next_probe_ms(&Cause::NoAnswer, n, 0) / 60_000).collect();
        assert_eq!(steps, [2, 4, 8, 16, 30, 30, 30]);
    }

    fn catalog() -> Value {
        // The shape of T3's live orchestrator_capabilities (27 Oct), ids made up.
        json!({"providers":[
            {"providerInstanceId":"codex","driverKind":"codex","displayName":"Codex","models":[{"id":"codex-model-a"},{"id":"codex-model-b"}],"constraints":[]},
            {"providerInstanceId":"cursor","driverKind":"cursor","displayName":"Cursor","models":[],"constraints":["Provider instance is disabled."]},
            {"providerInstanceId":"grok","driverKind":"grok","displayName":"Grok","models":[{"id":"grok-model"}],"runtimeModes":["approval-required","auto","full-access"],"constraints":[]},
            {"providerInstanceId":"muse","driverKind":"muse","displayName":"Muse","models":[{"id":"muse-model"}],"runtimeModes":["approval-required"],"constraints":[]},
            {"providerInstanceId":"claudeAgent","driverKind":"claudeAgent","displayName":"Claude","models":[{"id":"claude-model-a"},{"id":"claude-model-b"}],"constraints":[]},
            {"providerInstanceId":"pi","driverKind":"pi","displayName":"Pi","models":[{"id":"default"}],"constraints":["Provider instance is disabled."]}
        ]})
    }

    #[test]
    fn a_harness_on_the_failed_subscription_shares_it() {
        assert!(shares_subscription("opencode-go", "opencode") && !shares_subscription("anthropic", "claudeAgent"));
        assert!(shares_subscription(crate::provider::CHATGPT, "codex"));
    }

    // ---- t3native ----
    #[test]
    fn heimdall_t3_lists_every_t3_agent_that_can_run_with_its_models() {
        let catalog = serde_json::json!({"providers":[
            {"providerInstanceId":"codex","driverKind":"codex","displayName":"Codex","models":[{"id":"gpt-6.2-sol"}],"constraints":[],"canRunChildTask":true},
            {"providerInstanceId":"cursor","driverKind":"cursor","displayName":"Cursor","models":[],"constraints":["Provider instance is disabled."],"canRunChildTask":false},
            {"providerInstanceId":"grok","driverKind":"grok","displayName":"Grok","models":[{"id":"grok-4.7","label":"Grok 4.7"}],"runtimeModes":["approval-required","auto","full-access"],"constraints":[]},
            {"providerInstanceId":"fx","driverKind":"fx","displayName":"fx","models":[{"id":"default"}],"runtimeModes":["approval-required","auto"],"constraints":[]},
            {"providerInstanceId":"claudeAgent","driverKind":"claudeAgent","displayName":"Claude","models":[{"id":"claude-opus-5-5","label":"Claude Opus 5.5"}],"constraints":[]}
        ]});
        let routes = relay_routes(&catalog);
        let names: Vec<&str> = routes.iter().map(|r| r.1.as_str()).collect();
        assert_eq!(names, ["Codex", "Grok", "Claude"], "disabled, no full access, or no models: left out");
        assert_eq!(routes[1].2, vec![("grok-4.7".to_string(), "Grok 4.7".to_string())]);
        assert_eq!(routes[0].2[0].1, "gpt-6.2-sol", "a model without a label is named by its id");
    }
    #[test]
    fn relay_accounts_are_the_claude_instances_that_can_run() {
        let mut c = catalog();
        let providers = c["providers"].as_array_mut().unwrap();
        providers.push(json!({"providerInstanceId":"claudeAgent_claude_code_2","driverKind":"claudeAgent","displayName":"Claude (work)","models":[{"id":"claude-model-a"}],"constraints":[]}));
        providers.push(json!({"providerInstanceId":"claudeAgent_old","driverKind":"claudeAgent","displayName":"Claude (old)","models":[],"constraints":["Provider instance is disabled."]}));
        assert_eq!(relay_accounts(&c), [("claudeAgent".to_string(), "Claude".to_string()), ("claudeAgent_claude_code_2".to_string(), "Claude (work)".to_string())]);
        assert!(relay_accounts(&json!({})).is_empty());
    }

    #[test]
    fn only_an_error_as_the_whole_reply_means_the_harness_could_not_run() {
        for failed in ["API Error: 429 {\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\"}}", "Claude AI usage limit reached|1793066649", "Credit balance is too low", "Error: stream disconnected before completion: usage limit reached"] {
            assert!(harness_error_reply(failed), "{failed}");
        }
        // The lab's real answer: it talks about the quota because that is what failed.
        let answer = "I ran both lab commands.\n\nThe speak command printed: \"Speech queued: 1.\" The status command printed: \"Emergency mode since 00:50: The agent's plan usage limit or credit is used up; the provider gave no reset time.\"";
        assert!(!harness_error_reply(answer));
        assert!(!harness_error_reply(&format!("API Error explained: {}", "x".repeat(500))));
        // AGT-B2: a short real answer that starts with "Error:" is the relay talking, not the harness failing.
        assert!(!harness_error_reply("Error: the linker failed on heimdall-app, I'm fixing it."));
        assert!(harness_error_reply("Error: unexpected status 401 Unauthorized: token expired"));
        assert!(harness_error_reply("You\u{2019}ve hit your weekly limit · resets 1pm (Europe/Warsaw)"), "curly apostrophe");
        // Review 14 Nov should-fix 1: the transport and retry errors the old "error:" catch-all caught still count.
        for failed in ["Error: connect ECONNREFUSED 127.0.0.1:443", "Error: Request timed out.", "Error: Connection error.",
            "Error: getaddrinfo ENOTFOUND api.anthropic.com", "Error: exceeded retry limit, last status: 429 Too Many Requests",
            "Error: Quota exceeded. Check your plan and billing details.", "Error: fetch failed", "Error: socket hang up",
            "Error: read ECONNRESET"] {
            assert!(harness_error_reply(failed), "{failed}");
        }
        // ...and only after "Error:": a reply that merely starts with those words is the relay talking.
        for answer in ["Connect the phone again and I'll retry.", "Request timed out on the build server, so I'm rerunning it.",
            "Error: the request to the bank timed out, I'll try again tomorrow."] {
            assert!(!harness_error_reply(answer), "{answer}");
        }
    }
    #[test]
    fn the_connection_file_is_private_and_goes_with_emergency_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let token = new_token();
        assert_eq!(token.len(), 64);
        assert_ne!(token, new_token());
        write_connection(dir.path(), "http://127.0.0.1:9/mcp", &token, "thread-1").unwrap();
        let file = dir.path().join(DIR).join(CONNECTION);
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(dir.path().join(DIR)).unwrap().permissions().mode() & 0o777, 0o700);
        let v: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!((v["token"].as_str(), v["thread"].as_str()), (Some(token.as_str()), Some("thread-1")));
        assert_eq!(std::fs::read_dir(dir.path().join(DIR)).unwrap().count(), 1, "no temporary file left");
        remove_connection(dir.path()).unwrap();
        assert!(!file.exists());
        remove_connection(dir.path()).unwrap();
    }

    /// ---- t3native ---- parity gaps 14-15 (21 Nov): Heimdall T3's relay brief never speaks of a built-in agent or a
    /// switch back (a cover thread still hands back with emergency_end); the other editions' brief is unchanged.
    #[test]
    fn the_relay_brief_has_no_built_in_agent_in_heimdall_t3() {
        let b = |reason, switched| Brief { reason, cause: None, since_ms: 0, cli: "c", docs: "d", prompt: "P", context: "f", tail: "", plan: "", switched }.text();
        for text in [b(Reason::Chosen, None), b(Reason::Chosen, Some(("claude-opus-5-5", true))), b(Reason::Emergency, None)] {
            if T3 {
                for gone in ["built-in agent has", "switches back", "checks his agent", "instead of his built-in agent"] { assert!(!text.contains(gone), "{gone}: {text}"); }
            } else {
                assert!(text.contains("built-in agent"), "{text}");
            }
        }
        if T3 { assert!(b(Reason::Chosen, None).contains(&format!("{APP} has no built-in agent"))); }
    }

    #[test]
    fn the_first_message_carries_the_whole_prompt_then_the_protocol_the_context_and_every_tool() {
        let cause = Cause::Quota { reset_ms: None, line: Some("ChatGPT's five-hour limit is used up; it resets at 03:04.".into()) };
        let brief = |reason, prompt: &str, tail: &str, plan: &str| Brief { reason, cause: Some(&cause), since_ms: 0, cli: "/A/heimdall-emergency", docs: "/V/docs/emergency.md", prompt, context: "/D/emergency/context.md", tail, plan, switched: None }.text();
        let after = |text: &str| text.split_once(PROMPT_END).unwrap().1.trim_start().to_string();
        let text = brief(Reason::Emergency, "# Heimdall's relay\nPROMPT BODY", "Toby: are you there?", "To do: ship it");
        assert!(text.starts_with(&format!("{PROMPT_START}\n# Heimdall's relay\nPROMPT BODY\n{PROMPT_END}\n\n{OPENING}")), "{text}");
        assert!(after(&text).starts_with(OPENING));
        // Toby, 19:50: the takeover continues the work in flight and tells Toby once, in one short message.
        assert!(text.contains("left unfinished, pick it up, and tell Toby in one\nshort message") || text.contains("left unfinished, pick it up, and tell Toby in one short message"), "{text}");
        for part in ["ChatGPT's five-hour limit is used up", format!("{}<tool>", heimdall_emergency::mcp::PREFIX).as_str(), "emergency_status", "emergency_end", "/A/heimdall-emergency tools", "/A/heimdall-emergency call", "/V/docs/emergency.md", "/D/emergency/context.md", "NO_REPLY", "Toby: are you there?", "To do: ship it"] {
            assert!(text.contains(part), "{part}");
        }
        let relay = after(&brief(Reason::Chosen, "P", "", ""));
        assert!(relay.starts_with(OPENING_RELAY) && !relay.contains("What failed") && !relay.contains("emergency_end") && !relay.contains("Down since"), "{relay}");
        // Bug note 2026-11-10T06-19-44: a relay started or moved by a switch Toby asked for confirms it once, naming
        // what it runs on; a plain relay start keeps the quiet rule.
        assert!(relay.contains("Reply NO_REPLY to this message unless something in the context needs Toby now") && !relay.contains("confirming it"), "{relay}");
        let switched = after(&Brief { reason: Reason::Chosen, cause: None, since_ms: 0, cli: "c", docs: "d", prompt: "P", context: "f", tail: "", plan: "", switched: Some(("claude-opus-5-5 on the claudeAgent account", true)) }.text());
        assert!(switched.contains("Toby asked for this switch and it just completed: reply to this message with\none short line confirming it") || switched.contains("Toby asked for this switch and it just completed: reply to this message with one short line confirming it"), "{switched}");
        assert!(switched.contains("(claude-opus-5-5 on the claudeAgent account)") && !switched.contains("Reply NO_REPLY to this message"), "{switched}");
        // Review 1111: a switch the agent made itself is confirmed without saying Toby asked.
        let own = after(&Brief { reason: Reason::Chosen, cause: None, since_ms: 0, cli: "c", docs: "d", prompt: "P", context: "f", tail: "", plan: "", switched: Some(("claude-opus-5-5", false)) }.text());
        assert!(own.contains("confirming it") && own.contains("not by Toby's click") && !own.contains("Toby asked for this switch"), "{own}");
        let emergency = after(&Brief { reason: Reason::Emergency, cause: Some(&cause), since_ms: 0, cli: "c", docs: "d", prompt: "P", context: "f", tail: "", plan: "", switched: Some(("x", true)) }.text());
        assert!(!emergency.contains("confirming it"), "an emergency takeover is not a switch Toby asked for");
        // The real prompt with the longest tail and plan still fits T3's first message.
        let d = tempfile::tempdir().unwrap();
        let cli = "'/Applications/Heimdall T3.app/Contents/MacOS/heimdall-emergency' --data-dir '/Users/someone/Library/Application Support/Heimdall Data'";
        let prompt = crate::relay_prompt::text(std::path::Path::new("/nowhere/heimdall"), d.path(), cli);
        let tail = "[23:59] To Heimdall: a long line of words that Toby said\n".repeat(TAIL_BYTES / 56 + 1);
        let tail = tail_bytes(&tail, TAIL_BYTES);
        let plan = "To do: a plan item with a few words in it\n".repeat(PLAN_BYTES / 42 + 1);
        let plan = tail_bytes(&plan, PLAN_BYTES);
        let full = Brief { reason: Reason::Emergency, cause: Some(&cause), since_ms: 0, cli, docs: "/V/docs/emergency.md",
            prompt: &prompt, context: "/D/emergency/context.md", tail: &tail, plan: &plan, switched: None }.text();
        // Heimdall T3's first message names its own server (`heimdall_t3`) in the prompt too.
        let expected = prompt.trim_end().replace("mcp__heimdall__", heimdall_emergency::mcp::PREFIX);
        assert!(full.contains(&expected));
        assert!(full.contains(&format!("{cli} tools")));
        assert!(full.contains("wait for the recovery notice and bind through MCP"));
        eprintln!("relay prompt {} chars; first message with max tail and plan {} chars", prompt.chars().count(), full.chars().count());
        assert!(full.chars().count() < FIRST_MESSAGE_CHARS, "{} chars: over T3's first-message cap", full.chars().count());
        let dir = tempfile::tempdir().unwrap();
        let path = write_context(dir.path(), "hello").unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let long = "line\n".repeat(10_000);
        let cut = tail_bytes(&long, TAIL_BYTES);
        assert!(cut.len() <= TAIL_BYTES && cut.starts_with("line\n"));
        assert_eq!(tail_bytes("short", 10), "short");
        assert_eq!(dedup_consecutive_lines("a\na\nb\n\n\nb\nc"), "a\nb\n\n\nb\nc");
        assert_eq!(dedup_consecutive_lines("x\nx\n"), "x\n");
        // Prefix byte-stability: repeated Brief builds with the same prompt produce identical <system_prompt>
        // prefixes and deduplicate consecutive mirrored tail lines.
        let b1 = Brief { reason: Reason::Chosen, cause: None, since_ms: 0, cli: "c", docs: "d", prompt: "STATIC_PROMPT", context: "f", tail: "[10:00] hi\n[10:00] hi\n[10:01] ok", plan: "p", switched: None }.text();
        let b2 = Brief { reason: Reason::Chosen, cause: None, since_ms: 0, cli: "c", docs: "d", prompt: "STATIC_PROMPT", context: "f", tail: "[10:00] hi\n[10:00] hi\n[10:01] ok", plan: "p", switched: None }.text();
        assert_eq!(b1, b2);
        assert_eq!(b1.matches("[10:00] hi").count(), 1);
        assert_eq!(crate::mcp_contract::tools(), crate::mcp_contract::tools(), "MCP tool catalog stays byte-identical across turns");
        assert_eq!(Cause::from_json(&cause.to_json()), Some(cause));
        assert_eq!(Cause::from_json(&Cause::Auth("401".into()).to_json()), Some(Cause::Auth("401".into())));
    }

    /// Bug note 2026-11-13T10-58-09: the relay's 10:50 failure was a sign-in failure behind Cloudflare, read as a
    /// provider failing "3 requests in a row" after one run. It reads as a sign-in failure now, named plainly.
    #[test]
    fn a_cloudflare_403_on_sign_in_is_a_sign_in_failure_named_plainly() {
        let e = "Failed to authenticate. API Error: 403 Attention Required! | Cloudflare";
        assert_eq!(classify(e), Some(Failure::Auth));
        let cause = relay_cause(e, "Claude", 0).unwrap();
        assert_eq!(cause, Cause::Auth(e.into()));
        assert_eq!(short_cause(&cause).as_deref(), Some("sign-in failed: 403 from Cloudflare"));
        assert!(!cause.sentence().contains("in a row"), "{}", cause.sentence());
        let other = relay_cause("API Error: 529 Overloaded", "Claude", 0).unwrap();
        assert_eq!(short_cause(&other).as_deref(), Some("provider error: 529 overloaded"));
        assert!(!other.sentence().contains("in a row"), "one failed run is not three: {}", other.sentence());
        assert_eq!(error_gist("request req_4012345 failed"), "request req_4012345 failed");
        // Non-ASCII before the code never cuts a character (review: a panic on the controller's task).
        assert_eq!(error_gist("Attention Required — “blocked” … 403 | Cloudflare"), "403 from Cloudflare");
        assert_eq!(error_gist("Überlastet – bitte später"), "Überlastet – bitte später");
        assert_eq!(short_cause(&Cause::Quota { reset_ms: None, line: None }), None);
    }

    /// Re-check 29 Nov: T3's own text for a refused Claude sign-in (with and without its folders, which take it past the
    /// length limit) and Claude Code's bare 401 are the account's error, whole; talk about them is a reply.
    #[test]
    fn every_sign_in_error_seen_is_the_accounts_own_and_talk_about_it_is_a_reply() {
        const HEAD: &str = "Claude could not authenticate. For subscription login, run `claude auth login` on this environment's machine";
        const TAIL: &str = ", then start a new thread. For API-key authentication, check this instance's configured credentials.";
        let long = format!("/Users/me/{}", "a folder/".repeat(20));
        let folders = format!("{HEAD} from \"{long}\", with CLAUDE_CONFIG_DIR set to \"/Users/me/.claude-account2\"{TAIL}");
        assert!(folders.len() > 400);
        for own in [format!("{HEAD}{TAIL}"), folders.clone(), "Failed to authenticate. API Error: 401 Invalid authentication credentials".to_owned()] {
            for prefix in ["", "Provider error: ", "run failed: Provider error: "] {
                let text = format!("{prefix}{own}");
                assert!(own_sign_in_error(&text) && harness_error_reply(&text), "{text}");
                assert!(matches!(cause_of(&text), Some(Cause::Auth(_))), "{text}");
            }
        }
        for talk in [format!("{HEAD}{TAIL} That was this morning's error."), format!("{folders} It is fixed now."), format!("{HEAD}, which I did{TAIL}"),
            format!("The log says: {HEAD}{TAIL}"), "Failed to authenticate. API Error: 401 Invalid authentication credentials was the error.".to_owned()] {
            assert!(!own_sign_in_error(&talk), "{talk}");
        }
    }
}
