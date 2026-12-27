//! `heimdall-emergency mcp`: Heimdall's MCP server for the relay thread (docs/claude-relay.md, "How the thread reaches
//! the tools"). T3 offers no way to give one thread an MCP server, so Claude Code's user settings name this stdio proxy
//! as the `heimdall` server, for every session. Each session runs its own copy with T3's `T3CODE_THREAD_ID`, and the
//! proxy serves Heimdall's tools only to the thread the relay grant names (`connection.json`): the relay sees
//! `mcp__heimdall__*`, the same names, schemas and answers (images inline) as Pi's agent, because both are the main
//! server's `tools/list` and dispatch. Any other session sees no tools and is refused if it calls one anyway.
use crate::{connection, rpc, Connection};
use serde_json::{json, Value};
use std::{
    io::{BufRead, Write},
    path::{Path, PathBuf},
    time::Duration,
};

/// The server's name in Claude's settings: tools appear as `mcp__heimdall__<tool>`, Pi's names.
/// ---- t3native ---- Heimdall T3's server is `heimdall_t3` (tools `mcp__heimdall_t3__<tool>`), so its entry never
/// overwrites the installed Heimdall's `heimdall` entry in a harness config (docs/editions.md).
pub const NAME: &str = if cfg!(feature = "t3-identity") { "heimdall_t3" } else { "heimdall" };
/// The prefix every tool of this server has in a Claude-style harness: `mcp__<NAME>__`.
pub const PREFIX: &str = if cfg!(feature = "t3-identity") { "mcp__heimdall_t3__" } else { "mcp__heimdall__" };
/// ---- t3native ---- The server's name in the harnesses now: Heimdall T3's own `heimdall_t3`, or the installed
/// Heimdall's `heimdall` once a switchover made Heimdall T3 the daily Heimdall (`takeover::active`). Other editions:
/// always [`NAME`].
pub fn name() -> &'static str {
    if cfg!(feature = "t3-coexist") && crate::takeover::active() { crate::takeover::INSTALLED_NAME } else { NAME }
}
/// The prefix of [`name`]'s tools in a Claude-style harness: `mcp__<name>__`.
pub fn prefix() -> &'static str {
    if cfg!(feature = "t3-coexist") && crate::takeover::active() { "mcp__heimdall__" } else { PREFIX }
}
/// Strips this build's prefix from a tool name (review 20 Nov, F25: only its own, so the personal and public editions
/// read tool names exactly as before, and neither takes the other's calls for its own). Heimdall T3 after a switchover
/// takes the installed Heimdall's prefix as its own ([`prefix`]), and still reads its own.
pub fn strip_prefix(name: &str) -> Option<&str> {
    name.strip_prefix(prefix()).or_else(|| name.strip_prefix(PREFIX))
}
/// Prompt text written with the installed Heimdall's tool names (`mcp__heimdall__`), in this process's names.
pub fn worded(text: &str) -> String {
    if prefix() == "mcp__heimdall__" { text.to_owned() } else { text.replace("mcp__heimdall__", prefix()) }
}
/// T3's id for the thread a Claude session runs in, in the environment of every process it starts.
pub const THREAD_ENV: &str = "T3CODE_THREAD_ID";
/// The grant's thread before T3 has answered the launch with the thread's id (`Emergency::issue("pending")`).
pub const PENDING: &str = "pending";
/// The rule for every session that has the server, sent as the server's instructions (Claude puts them in the system
/// prompt) and written into Heimdall's task rules (`prompt/worker.md`) and the relay prompt (`prompt/relay.md`).
pub const RULE: &str = "This server's tools belong to the one T3 thread Heimdall runs as its agent (the relay). \
In any other thread or sub-agent, leave them alone even when they are listed: use one only when the user directly asks \
you to act through Heimdall, or when your thread's first message is Heimdall's relay prompt, in which case you must use \
them for everything Heimdall does. Calls from any thread but the relay's are refused.";
// ---- MCP rebuild (night 19–20 Nov): instructions, the guide, every tool loaded, the client recorded ----
/// The server's instructions after the access rule (review 20 Nov: the rule goes first, whole within the 512 characters
/// Codex keeps): a short gist; Claude Code puts both in the system prompt of every session that has the server. No tool
/// index: tool descriptions carry that (research.md rule 21).
pub const INSTRUCTIONS: &str = concat!(
    "Heimdall is the body on this Mac that its agent drives: speech, the screen, islands and pages, question cards, ",
    "scheduled wakes, T3 tasks and other apps. Start with the resource heimdall://guide. Notices (the user's words, ",
    "card answers, task results, wakes) start your turns: never poll. Results over 8,000 characters end with a more ",
    "cursor. ",
);
/// The binding step's heading, the same in Heimdall T3 and the public edition since the rename of 4 Dec.
#[cfg(feature = "relay-only")]
macro_rules! guide_binding_heading { () => { "\n## A relay moved to Codex or Grok\n\n" } }
/// The getting-started guide for an outside agent, served as `heimdall://guide` (docs/agent-guide.md).
#[cfg(not(feature = "relay-only"))]
pub const GUIDE: &str = include_str!("../../../docs/agent-guide.md");
/// Heimdall T3 (harness lane): the guide plus the binding step, which only this build serves (review 20 Nov: the
/// personal and public guides must not name a tool they lack).
#[cfg(feature = "relay-only")]
pub const GUIDE: &str = concat!(include_str!("../../../docs/agent-guide.md"), guide_binding_heading!(),
    "When the relay session has no T3 thread id and Heimdall lists the binding tool, call `bind_session {token}` ",
    "once with the latest token, then `islands_list`. When binding is absent, use `islands_list` directly. Stop on refusal. If the relay session restarted, ",
    "Heimdall sends a new token into the thread shortly.\n");
pub const GUIDE_URI: &str = "heimdall://guide";
/// Which client a session's proxy serves (MCP `initialize` clientInfo), kept for the record of the thread that holds
/// the grant (`<data>/emergency/client.json`, read by `emergency_status`).
static CLIENT: std::sync::Mutex<Option<Value>> = std::sync::Mutex::new(None);
pub const CLIENT_FILE: &str = "emergency/client.json";
/// How stale the record's last answered call may get before a call rewrites it (Heimdall T3 only).
pub const CLIENT_FRESH_MS: u64 = 5_000;
/// The connected-client record (`{thread, name, version, protocol, at_ms}`; Heimdall T3 adds `last_ms`, `session` and
/// `session_ms`), when one was written.
pub fn client_record(data: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(data.join(CLIENT_FILE)).ok()?).ok()
}
/// Records the connected client for `thread` once it holds the grant (first answered call), so Heimdall knows which
/// harness its agent runs on (Toby, 19 Nov 15:31). Best effort: a failure to write never fails the call.
#[cfg(not(feature = "relay-only"))]
fn record_client(data: &Path, thread: &str) {
    let Some(info) = CLIENT.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return };
    let file = data.join(CLIENT_FILE);
    let same = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .is_some_and(|v| v["thread"] == thread && v["name"] == info["name"] && v["version"] == info["version"]);
    if same { return }
    let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    let record = json!({"thread":thread,"name":info["name"],"version":info["version"],"protocol":info["protocol"],"at_ms":at});
    let _ = crate::approvals::rewrite_json(&file, |_| record.clone());
}
/// Heimdall T3: the record also says when the last call was answered and which proxy session (and since when) made it,
/// for the check after a harness switch (`t3::harness`): it needs a call answered after the switch by a session that
/// started after it. The time is refreshed at most every `CLIENT_FRESH_MS` for the same session; another session (a
/// new proxy, even with the same client name and version) always rewrites it (review 20 Nov: a same-version account
/// switch within five seconds of the old account's call was never recorded).
#[cfg(feature = "relay-only")]
fn record_client(data: &Path, thread: &str) {
    let Some(info) = CLIENT.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return };
    let file = data.join(CLIENT_FILE);
    let at = now_ms();
    let (me, since) = session_started();
    let old = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
    let same = old.as_ref().is_some_and(|v| v["thread"] == thread && v["name"] == info["name"] && v["version"] == info["version"] && v["session"] == me);
    let fresh = old.as_ref().and_then(|v| v["last_ms"].as_u64().or(v["at_ms"].as_u64())).is_some_and(|l| at.saturating_sub(l) < CLIENT_FRESH_MS);
    if same && fresh { return }
    let first = old.as_ref().filter(|_| same).and_then(|v| v["at_ms"].as_u64()).unwrap_or(at);
    let record = json!({"thread":thread,"name":info["name"],"version":info["version"],"protocol":info["protocol"],"at_ms":first,"last_ms":at,
        "session":me,"session_ms":since});
    let _ = crate::approvals::rewrite_json(&file, |_| record.clone());
}
// ---- night1130 relay-switch (bug note 2026-11-30T07-24-00 item 2) ----
/// The relay's last call answered through the CLI (`heimdall-emergency call`) from its own thread: `{thread, at_ms}`.
/// A file of its own, so the MCP client record (`emergency_status`'s line) keeps naming the harness.
pub const CLI_FILE: &str = "emergency/cli-call.json";
/// The client name a CLI check-in is read back as (`t3::harness::answers_for`).
pub const CLI_CLIENT: &str = "heimdall-cli";
/// Records a call answered through the CLI for the relay's `thread`. Best effort, as `record_client`.
#[cfg(feature = "relay-only")]
pub fn record_cli(data: &Path, thread: &str) {
    let record = json!({"thread":thread,"at_ms":now_ms()});
    let _ = crate::approvals::rewrite_json(&data.join(CLI_FILE), |_| record.clone());
}
/// The CLI's last answered call for the relay, when one was recorded.
pub fn cli_record(data: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(data.join(CLI_FILE)).ok()?).ok()
}
// ---- end night1130 relay-switch ----
/// The connected client in one line for `emergency_status`, when one was recorded.
pub fn client_line(data: &Path) -> Option<String> {
    describe_client(&client_record(data)?)
}

/// A first status call can arrive before its proxy has recorded the reply.
/// Never credit the previous cover's answered call during that interval.
pub fn client_line_for(data: &Path, thread: &str, since_ms: u64) -> Option<String> {
    let v = client_record(data)?;
    let answered = v["last_ms"].as_u64().or_else(|| v["at_ms"].as_u64())?;
    if v["thread"].as_str()? != thread || answered < since_ms { return None }
    describe_client(&v)
}

fn describe_client(v: &Value) -> Option<String> {
    Some(format!("Connected client: {} {} (MCP {}) in thread {}.", v["name"].as_str()?, v["version"].as_str().unwrap_or("?"), v["protocol"].as_str().unwrap_or("?"), v["thread"].as_str().unwrap_or("?")))
}
// ---- end MCP rebuild ----
/// Why a call was refused: not the relay's thread.
/// ---- night1206 relay ---- it also says what to do, so a model does not retell it as "relay is broken" (bug note
/// 2026-12-06T13-26-58, point 1).
pub const NOT_RELAY: &str = "Refused: Heimdall's tools are only for the T3 thread acting as Heimdall's agent (the relay), and this is another thread. This is expected, not a fault: leave Heimdall's tools alone in this thread.";
/// ---- night1206 relay ---- Why a caller with a thread id that is not the relay's is refused: a relay thread Heimdall
/// replaced is told so and to stop (`retired`); any other thread gets `NOT_RELAY`.
fn other_thread(data: &Path, caller: &str) -> String {
    if crate::retired::is_retired(data, caller) { crate::retired::SUPERSEDED.into() } else { NOT_RELAY.into() }
}
const PROTOCOLS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// How long a call waits for the grant to settle: T3 naming a launched thread (`pending`), or a new token replacing the
/// old one (the file is briefly gone, the old server refuses or is gone).
pub const SETTLE: Duration = Duration::from_secs(20);
/// Of that, how long a missing grant file is waited for (a re-issue writes the new one at once; a relay that ended
/// does not come back).
const GAP: Duration = Duration::from_secs(5);
/// Whether `caller` (this session's T3 thread) holds the grant: the connection's thread, once T3 has named it. Only a
/// T3 thread can: a caller without one is refused (every relay runs in a T3 thread, and T3 gives each its id).
fn holds(data: &Path, caller: Option<&str>, wait: Duration) -> Result<Connection, String> {
    let began = std::time::Instant::now();
    loop {
        let settling = began.elapsed() < wait;
        match (crate::connection_for(data, caller), caller) {
            (Err(off), None) => return Err(off),
            // ---- t3native (harness lane): a session Heimdall bound to the relay's thread after moving it ----
            #[cfg(feature = "relay-only")]
            (Ok(c), None) if crate::binding::holds(data, &c.thread, session()) => return Ok(c),
            // A session of the harness the relay was moved to, refused: its session may have restarted; Heimdall
            // issues a fresh binding when nobody live holds the current one (`binding::health`).
            #[cfg(feature = "relay-only")]
            (Ok(c), None) => {
                crate::binding::want(data, &c.thread, client_name().as_deref(), now_ms());
                // ---- night1206 relay ---- a session of the harness a binding waits for, calling before it bound (a
                // slow model's first call): told to bind with its thread's token, not that it is another thread.
                let fits = |b: &Value| crate::binding::client_fits(b["harness"].as_str().unwrap_or_default(), client_name().as_deref());
                if crate::binding::pending(data, &c.thread, now_ms()).is_some_and(|b| fits(&b)) { return Err(crate::binding::NOT_BOUND.into()) }
                return Err(NOT_RELAY.into())
            }
            // ---- end t3native ----
            #[cfg(not(feature = "relay-only"))]
            (Ok(_), None) => return Err(NOT_RELAY.into()),
            (Err(_), Some(_)) if began.elapsed() < wait.min(GAP) => {}
            (Err(off), Some(_)) => return Err(off),
            (Ok(c), Some(me)) if c.thread == me => return Ok(c),
            (Ok(c), Some(_)) if c.thread == PENDING && settling => {}
            (Ok(_), Some(me)) => return Err(other_thread(data, me)),
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// The CLI's check (`call`): the same as the MCP server's.
pub fn cli_holds(data: &Path, caller: Option<&str>) -> Result<Connection, String> {
    holds(data, caller, SETTLE)
}

// Concurrent proxy threads can read the same clock tick (21 Dec, two crew_tells).
// Keep the clock for PID reuse, and allocate a distinct sequence even if time goes backwards.
fn action_id(tick: u128) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!("mcp-{}-{tick}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

/// One `tools/call` for the grant's thread. A refusal by a retired token, a server that is gone or Agent off never
/// reached Heimdall's dispatch, so it is tried again, on the new grant when one comes, for a few seconds.
pub fn call_tool(data: &Path, caller: Option<&str>, params: &Value, wait: Duration) -> Value {
    let refused = |text: String| json!({"content":[{"type":"text","text":text}],"isError":true});
    let began = std::time::Instant::now();
    // Allocate once outside the retry loop so a reconnect replays the same operation.
    let action = action_id(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    let params = json!({"name":params["name"],"arguments":params.get("arguments").cloned().unwrap_or(json!({})),"_meta":{"heimdallActionId":action}});
    loop {
        let c = match holds(data, caller, wait.saturating_sub(began.elapsed())) { Ok(c) => c, Err(why) => return refused(why) };
        match rpc(&c, "tools/call", params.clone()) {
            // The connection's thread: the caller's own, or the relay's for a session bound to it (relay-only).
            // Loki's calls leave the relay's client record alone (his grant is a second one).
            Ok(result) => { if result["isError"] != true && connection(data).is_ok_and(|r| r.thread == c.thread) { record_client(data, &c.thread); } return result }
            Err((2, _)) if began.elapsed() < wait.min(GAP) => std::thread::sleep(Duration::from_millis(200)),
            Err((_, why)) => return refused(why),
        }
    }
}

/// Whether `caller`'s session should list the tools now: it is the grant's thread, or one is being launched.
fn listable(data: &Path, caller: Option<&str>) -> Option<Connection> {
    crate::connection_for(data, caller).ok().filter(|c| (caller.is_some() && (c.thread == PENDING || caller == Some(c.thread.as_str()))) || bindable(data, caller, c).is_some())
}
// ---- t3native (harness lane, 20 Nov): sessions with no T3 thread id (Codex, Grok) and the one-time binding ----
/// This proxy's session id (one process per MCP session) and when it began (its `initialize`, or its first use).
#[cfg(feature = "relay-only")]
fn session_started() -> (&'static str, u64) {
    static SESSION: std::sync::OnceLock<(String, u64)> = std::sync::OnceLock::new();
    let (id, at) = SESSION.get_or_init(|| (crate::binding::new_session(), now_ms()));
    (id.as_str(), *at)
}
#[cfg(feature = "relay-only")]
fn session() -> &'static str { session_started().0 }
/// The client this session's `initialize` named.
#[cfg(feature = "relay-only")]
fn client_name() -> Option<String> { CLIENT.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|i| i["name"].as_str().map(str::to_owned)) }
#[cfg(feature = "relay-only")]
fn now_ms() -> u64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0) }
/// For a session without a thread id: `Some(true)` when it holds the binding, `Some(false)` while a binding waits for
/// its session (it lists the tools and `bind_session`; calls are refused until it binds), `None` otherwise. Always
/// `None` outside Heimdall T3.
fn bindable(data: &Path, caller: Option<&str>, c: &Connection) -> Option<bool> {
    #[cfg(feature = "relay-only")]
    if caller.is_none() {
        if crate::binding::holds(data, &c.thread, session()) { return Some(true); }
        // Only a session of the harness the relay moved to sees the waiting binding (review 20 Nov: every session
        // without a thread id, Claude Code outside T3 included, was listed every tool for ten minutes).
        let fits = |b: &Value| crate::binding::client_fits(b["harness"].as_str().unwrap_or_default(), client_name().as_deref());
        if crate::binding::pending(data, &c.thread, now_ms()).is_some_and(|b| fits(&b)) { return Some(false); }
    }
    let _ = (data, caller, c);
    None
}
/// `bind_session` from this session: only one without a T3 thread id, only with the token Heimdall sent the relay.
#[cfg(feature = "relay-only")]
fn bind(data: &Path, caller: Option<&str>, params: &Value) -> Value {
    let answer = |text: String, error: bool| json!({"content":[{"type":"text","text":text}],"isError":error});
    let c = match connection(data) { Ok(c) => c, Err(off) => return answer(off, true) };
    // Bug note 2026-11-21T19-03-30: the relay's own thread needs no binding; it is told so instead of refused.
    if caller == Some(c.thread.as_str()) { return answer(crate::BOUND_BY_THREAD.into(), false); }
    if caller.is_some() { return answer("Refused: this session belongs to a T3 thread of its own; bindings are only for a relay moved to Codex or Grok.".into(), true); }
    let client = client_name();
    let token = params["arguments"]["token"].as_str().unwrap_or_default();
    match crate::binding::consume(data, &c.thread, token, session(), client.as_deref(), std::process::id() as u64, now_ms()) {
        Ok(_) => answer("Bound: this session now acts for Heimdall's relay thread, and Heimdall's tools answer it. Call islands_list once now to confirm.".into(), false),
        Err(why) => answer(why, true),
    }
}
// ---- end t3native ----
/// What the session's list depends on: whether it is listed, and the token (a new grant may serve other tools, as the
/// end-only one after a stand-down does).
fn list_state(data: &Path, caller: Option<&str>) -> Option<String> {
    listable(data, caller).map(|c| match bindable(data, caller, &c) { Some(b) => format!("{}:{b}", c.token_digest()), None => c.token_digest() })
}

/// A digest of the tool definitions Heimdall serves this session now (`None` when it lists none or cannot be asked).
fn tools_digest(data: &Path, caller: Option<&str>) -> Option<String> {
    use sha2::Digest;
    let tools = listable(data, caller).and_then(|c| rpc(&c, "tools/list", json!({})).ok())?;
    Some(sha2::Sha256::digest(tools["tools"].to_string().as_bytes()).iter().take(8).map(|b| format!("{b:02x}")).collect())
}
/// How often (in the watcher's one-second ticks) the definitions are compared when the grant has not changed.
const TOOLS_EVERY: u64 = 10;
/// When the session should be told to list again (bug note 2026-11-04T23-37-22: the relay thread kept the `ask`
/// schema it loaded on 3 Nov, before grants, through the 4 Nov update). It is told once its grant (the token) or the
/// tool definitions Heimdall serves have changed and held for a tick, so a re-issue's brief gap (no file, then the new
/// one) is one notice for the settled list, never a notice for the empty list in between. A definition change with the
/// same token (an update that kept the relay's grant) is seen within `TOOLS_EVERY` ticks.
struct Watch { told: (Option<String>, Option<String>), last: (Option<String>, Option<String>), tick: u64 }
impl Watch {
    fn new(data: &Path, caller: Option<&str>) -> Watch {
        let now = (list_state(data, caller), tools_digest(data, caller));
        Watch { told: now.clone(), last: now, tick: 0 }
    }
    /// One tick: whether to send `notifications/tools/list_changed` now.
    fn step(&mut self, data: &Path, caller: Option<&str>) -> bool {
        self.tick += 1;
        let token = list_state(data, caller);
        let fresh = token != self.last.0 || self.tick % TOOLS_EVERY == 0;
        let tools = match &token {
            None => None,
            Some(_) if fresh => tools_digest(data, caller).or_else(|| if token == self.last.0 { self.last.1.clone() } else { None }),
            Some(_) => self.last.1.clone(),
        };
        let now = (token, tools);
        if now != self.last { self.last = now; return false; }
        if now != self.told { self.told = now; return true; }
        false
    }
}

// ---- Lane S (night 10–11 Nov, proposal 4): the relay's most-used tools are always loaded. ----
/// Claude Code defers MCP tools behind ToolSearch; the relay fetched Heimdall's own one by one, 152 times in two weeks
/// (107 steps on their own), again after every compaction. These carry Claude Code's per-tool marker
/// `_meta["anthropic/alwaysLoad"]` (Claude Code 2.1, read from its MCP client), so they are in the relay's context
/// from its first turn; the rest stay deferred. Ranked by relay calls, 27 Oct – 10 Nov
/// (Assistant/Research/tool-calls-2026-11-10/notes.md, proposal 4).
pub const ALWAYS_LOADED: &[&str] = &[
    "t3_thread_send", "delegate_task", "task_cancel", "taste_note", "t3_thread_read", "ask", "bug_note",
    "islands_view", "plan_edit", "task_status", "settings", "schedule_wake",
];
/// MCP rebuild (20 Nov): every Heimdall tool is loaded up front for the relay; it still searched for Heimdall tools
/// about 63 times in the week after this list shipped (audit (a)). Only the relay's session lists any tools, so this
/// costs other sessions nothing. `ALWAYS_LOADED` stays as the ranking of the most-used ones (docs).
fn eager(mut tools: Value) -> Value {
    for t in tools.as_array_mut().into_iter().flatten() {
        if t["name"].is_string() {
            if !t["_meta"].is_object() {
                t["_meta"] = json!({});
            }
            t["_meta"]["anthropic/alwaysLoad"] = json!(true);
        }
    }
    tools
}
// ---- end lane S ----

/// What `initialize` and `server/discover` answer: the server, its capabilities and its instructions.
fn server_info(version: &str) -> Value {
    json!({"protocolVersion":version,"capabilities":{"tools":{"listChanged":true},"resources":{}},
        "serverInfo":{"name":name(),"title":"Heimdall","version":env!("CARGO_PKG_VERSION")},"instructions":format!("{RULE} {INSTRUCTIONS}")})
}
/// One JSON-RPC message from Claude: the answer, or `None` for a notification.
pub fn handle(msg: &Value, data: &Path, caller: Option<&str>) -> Option<Value> {
    let id = msg.get("id")?.clone();
    let ok = |result: Value| Some(json!({"jsonrpc":"2.0","id":id,"result":result}));
    match msg["method"].as_str().unwrap_or_default() {
        "initialize" => {
            let asked = msg["params"]["protocolVersion"].as_str().unwrap_or_default();
            let version = PROTOCOLS.iter().find(|p| **p == asked).copied().unwrap_or(PROTOCOLS[0]);
            let info = &msg["params"]["clientInfo"];
            if info["name"].is_string() {
                *CLIENT.lock().unwrap_or_else(|e| e.into_inner()) = Some(json!({"name":info["name"],"version":info["version"],"protocol":version}));
            }
            // relay-only: the session begins here (`session_started`), for the check after a harness switch.
            #[cfg(feature = "relay-only")]
            let _ = session_started();
            ok(server_info(version))
        }
        // The 2026-07-28 revision's discovery call, for a client that skips initialize (research.md rule 1).
        "server/discover" => {
            let mut info = server_info(PROTOCOLS[0]);
            info["supportedVersions"] = json!(PROTOCOLS);
            ok(info)
        }
        "ping" => ok(json!({})),
        // Only the grant's thread (or the one being launched) lists them: every other session pays nothing for them.
        "tools/list" => {
            let listed = listable(data, caller);
            #[cfg(feature = "relay-only")]
            if listed.is_none() && caller.is_none() {
                if let Ok(c) = crate::connection_for(data, None) {
                    crate::binding::discover_replacement(data, &c.thread, client_name().as_deref(), now_ms());
                }
            }
            #[allow(unused_mut)]
            let mut tools = listed.as_ref().and_then(|c| rpc(c, "tools/list", json!({})).ok()).map_or(json!([]), |r| r["tools"].clone());
            // relay-only: a session that may still bind also sees `bind_session`.
            #[cfg(feature = "relay-only")]
            if let (Some(c), Some(list)) = (&listed, tools.as_array_mut()) {
                if bindable(data, caller, c) == Some(false) { list.push(crate::binding::tool()); }
            }
            ok(json!({"tools":eager(tools)}))
        }
        #[cfg(feature = "relay-only")]
        "tools/call" if msg["params"]["name"] == crate::binding::BIND_TOOL => ok(bind(data, caller, &msg["params"])),
        "tools/call" => ok(call_tool(data, caller, &msg["params"], SETTLE)),
        "resources/list" => ok(json!({"resources":[{"uri":GUIDE_URI,"name":"guide","title":"Heimdall for agents: get started","description":"What Heimdall is, the six things an agent does most, how the tools behave, installing and connecting a harness.","mimeType":"text/markdown","size":GUIDE.len()}]})),
        "resources/read" if msg["params"]["uri"] == GUIDE_URI => ok(json!({"contents":[{"uri":GUIDE_URI,"mimeType":"text/markdown","text":GUIDE}]})),
        "resources/read" => Some(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32602,"message":format!("no resource {}; resources/list names {GUIDE_URI}", msg["params"]["uri"])}})),
        "resources/templates/list" => ok(json!({"resourceTemplates":[]})),
        "prompts/list" => ok(json!({"prompts":[]})),
        other => Some(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":format!("{other} is not served")}})),
    }
}

/// The stdio loop: one JSON message per line in, one per line out, until Claude closes stdin. Each call runs on its
/// own thread (a slow tool holds up nothing else); a watcher tells Claude to list again when the grant or Heimdall's
/// tool definitions change for this session (`notifications/tools/list_changed`, `Watch`), so a session started before
/// its grant, or before an update, gets the tools as they are. A
/// cancelled call is not stopped: Heimdall's dispatch has no cancel, as for Pi.
pub fn serve(data: &Path) -> (i32, String) {
    use std::sync::{Arc, Mutex};
    let caller = std::env::var(THREAD_ENV).ok().filter(|t| !t.is_empty());
    let out = Arc::new(Mutex::new(std::io::stdout()));
    let send = |out: &Mutex<std::io::Stdout>, v: &Value| { let mut o = out.lock().unwrap_or_else(|e| e.into_inner()); writeln!(o, "{v}").and_then(|()| o.flush()).is_ok() };
    {
        let (data, caller, out) = (data.to_path_buf(), caller.clone(), out.clone());
        std::thread::spawn(move || {
            let mut watch = Watch::new(&data, caller.as_deref());
            loop {
                std::thread::sleep(Duration::from_secs(1));
                if watch.step(&data, caller.as_deref()) && !send(&out, &json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed"})) { break; }
            }
        });
    }
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() { continue; }
        let msg = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => msg,
            Err(_) => { if !send(&out, &json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"not JSON"}})) { break; } continue; }
        };
        if msg["method"] == "tools/call" {
            let (data, caller, out) = (data.to_path_buf(), caller.clone(), out.clone());
            std::thread::spawn(move || { if let Some(a) = handle(&msg, &data, caller.as_deref()) { send(&out, &a); } });
        } else if let Some(a) = handle(&msg, data, caller.as_deref()) {
            if !send(&out, &a) { break; }
        }
    }
    (0, String::new())
}

/// Every Claude Code config file on this Mac whose user-scope servers T3's sessions may load: the one
/// `CLAUDE_CONFIG_DIR` names, `~/.claude.json`, and each `~/.claude-*/.claude.json` (a second account, as T3 runs
/// Claude with one). Only files that exist, except `~/.claude.json`.
pub fn config_files(home: &Path, config_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut files = vec![home.join(".claude.json")];
    if let Some(dir) = config_dir { files.push(dir.join(".claude.json")); }
    if let Ok(entries) = std::fs::read_dir(home) {
        let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path())
            .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(".claude-")) && p.is_dir()).collect();
        dirs.sort();
        files.extend(dirs.into_iter().map(|d| d.join(".claude.json")));
    }
    let mut seen = Vec::new();
    files.retain(|f| (f == &home.join(".claude.json") || f.exists()) && !seen.contains(f) && { seen.push(f.clone()); true });
    files
}
/// The user-scope entry for the bundled CLI at `exe`.
pub fn entry(exe: &Path, data: &Path, default_data: bool) -> Value {
    let mut args = vec![];
    if cfg!(feature="relay-only") || !default_data { args.extend([json!("--data-dir"), json!(data.display().to_string())]); }
    args.push(json!("mcp"));
    json!({"type":"stdio","command":exe.display().to_string(),"args":args,"env":{}})
}
/// Claude's config with Heimdall's server in place of any earlier copy (`None` removes it); everything else kept.
pub fn with_server(mut config: Value, entry: Option<&Value>) -> Value {
    if !config.is_object() { config = json!({}); }
    if !config["mcpServers"].is_object() { config["mcpServers"] = json!({}); }
    let servers = config["mcpServers"].as_object_mut().unwrap();
    match entry { Some(e) => { servers.insert(name().into(), e.clone()); } None => { servers.remove(name()); } }
    // ---- t3native ---- standing in for the installed Heimdall, its own `heimdall_t3` entry goes: one server, not two.
    if name() != NAME { servers.remove(NAME); }
    config
}
/// `mcp install` / `mcp uninstall` over every config file; one line per file.
pub fn install(files: &[PathBuf], entry: Option<&Value>) -> (i32, String) {
    let mut code = 0;
    let lines: Vec<String> = files.iter().map(|f| match crate::approvals::rewrite_json(f, |c| with_server(c, entry)) {
        Ok(true) => format!("{} {}", if entry.is_some() { "Heimdall's MCP server in" } else { "Heimdall's MCP server out of" }, f.display()),
        Ok(false) => format!("{} unchanged", f.display()),
        Err(e) => { code = 1; e }
    }).collect();
    (code, lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn concurrent_calls_on_one_tick_have_distinct_action_ids() {
        let other = std::thread::spawn(|| action_id(1797809025880451000));
        let first = action_id(1797809025880451000);
        let second = other.join().unwrap();
        assert_ne!(first, second);
        assert!(first.len() <= 128 && second.len() <= 128);
    }

    use crate::OFF;
    use std::{io::Read, net::TcpListener};
    /// Tests that set the process-wide `CLIENT` (an `initialize`) run one at a time (review 20 Nov: two of them raced
    /// under the threaded test runner).
    static CLIENT_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());
    fn client_test() -> std::sync::MutexGuard<'static, ()> { CLIENT_TESTS.lock().unwrap_or_else(|e| e.into_inner()) }

    fn grant(dir: &Path, url: &str, thread: &str) {
        std::fs::create_dir_all(dir.join("emergency")).unwrap();
        std::fs::write(dir.join("emergency/connection.json"), json!({"url":url,"token":"tok-1","thread":thread}).to_string()).unwrap();
    }
    /// A one-shot server answering `result`; the request it saw.
    fn server(result: Value) -> (String, std::thread::JoinHandle<String>) {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/mcp", server.local_addr().unwrap());
        (url, std::thread::spawn(move || {
            let (mut s, _) = server.accept().unwrap();
            let mut req = String::new();
            let mut buf = vec![0u8; 65536];
            while !req.ends_with('}') { let n = s.read(&mut buf).unwrap(); if n == 0 { break; } req.push_str(&String::from_utf8_lossy(&buf[..n])); }
            let body = json!({"jsonrpc":"2.0","id":1,"result":result}).to_string();
            write!(s, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}", body.len()).unwrap();
            req
        }))
    }
    fn call(name: &str) -> Value { json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":name,"arguments":{"text":"hi"}}}) }

    #[cfg(feature="relay-only")]
    #[test]
    fn named_harness_restarts_keep_thread_identity_without_binding() {
        let _one = client_test();
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        for harness in ["claude-code","antigravity"] {
            let (url, listed) = server(json!({"tools":[{"name":"islands_list"}]}));
            grant(data,&url,"relay");
            handle(&json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":harness}}}),data,Some("relay")).unwrap();
            let list = json!({"id":2,"method":"tools/list"});
            assert_eq!(handle(&list,data,Some("worker")).unwrap()["result"]["tools"],json!([]));
            assert_eq!(handle(&list,data,Some("relay")).unwrap()["result"]["tools"][0]["name"],"islands_list");
            listed.join().unwrap();
            assert!(!data.join(crate::binding::WANTED).exists());
        }
    }

    #[cfg(feature = "relay-only")]
    #[test]
    fn idle_opencode_discovery_only_requests_a_dead_matching_holder() {
        use crate::binding::*;
        let _one = client_test();
        let d = tempfile::tempdir().unwrap();
        let data = d.path();
        let now = now_ms();
        let (url, listed) = server(json!({"tools":[]}));
        grant(data, &url, "t");
        let init = |name| handle(&json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":name}}}),data,None).unwrap();
        let list = |caller| handle(&json!({"id":2,"method":"tools/list"}), data, caller).unwrap()["result"]["tools"].clone();
        init("opencode");
        let mut watch = Watch::new(data, None);
        let old = issue(data, "t", "opencode_ultra", now).unwrap();
        discover_replacement(data,"t",Some("opencode"),now);
        assert!(!data.join(WANTED).exists());
        consume(data,"t",&old,"alive",Some("opencode"),std::process::id() as u64,now).unwrap();
        assert_eq!(list(None),json!([]));
        let old = issue(data,"t","opencode_ultra",now).unwrap();
        consume(data,"t",&old,"old",Some("opencode"),99_999_999,now).unwrap();
        assert_eq!(list(Some("worker")),json!([]));
        init("codex");
        assert_eq!(list(None),json!([]));
        init("opencode");
        discover_replacement(data,"stale",Some("opencode"),now);
        watch.step(data,None);
        assert!(!data.join(WANTED).exists());
        assert_eq!(list(None),json!([]));
        let first = std::fs::read(data.join(WANTED)).unwrap();
        discover_replacement(data,"t",Some("opencode"),now+4000);
        assert_eq!(std::fs::read(data.join(WANTED)).unwrap(),first);
        assert_eq!(health(data,"t",now+4000),Health::Lost);
        let fresh = issue(data,"t","opencode_ultra",now_ms()).unwrap();
        assert!(!watch.step(data,None));
        assert!(watch.step(data,None));
        listed.join().unwrap();
        assert_eq!(consume(data,"t",&old,"other",Some("opencode"),1,now_ms()).unwrap_err(),NEWER_TOKEN);
        assert_eq!(bind(data,None,&json!({"arguments":{"token":fresh}}))["isError"],false);
        let (url, failed) = server(json!({"content":[],"isError":true}));
        grant(data,&url,"t");
        assert_eq!(handle(&call("islands_list"),data,None).unwrap()["result"]["isError"],true);
        failed.join().unwrap();
        assert!(!answered_binding(data,"t"));
        let (url, answered) = server(json!({"content":[],"isError":false}));
        grant(data,&url,"t");
        assert_eq!(handle(&call("islands_list"),data,None).unwrap()["result"]["isError"],false);
        answered.join().unwrap();
        assert!(answered_binding(data,"t"));
    }

    #[cfg(feature = "relay-only")]
    #[test]
    fn relay_transition_lists_only_current_binding_and_never_credits_old_client() {
        let _one = client_test();
        let d = tempfile::tempdir().unwrap();
        let data = d.path();
        let init = json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-11-25","clientInfo":{"name":"codex-mcp-client","version":"fixture"}}});
        handle(&init, data, None).unwrap();
        let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
        let catalog = json!({"tools":[{"name":"islands_list","inputSchema":{"type":"object"}}]});
        let (url, listed) = server(catalog.clone());
        grant(data, &url, "new");
        let token = crate::binding::issue(data, "new", "codex", now_ms()).unwrap();
        let names = |r: Value| r["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        assert_eq!(names(handle(&list, data, None).unwrap()), ["islands_list", "bind_session"]);
        listed.join().unwrap();
        let bound = handle(&json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"bind_session","arguments":{"token":token}}}), data, None).unwrap();
        assert_eq!(bound["result"]["isError"], false);
        let (url, listed) = server(catalog);
        grant(data, &url, "new");
        assert_eq!(names(handle(&list, data, None).unwrap()), ["islands_list"]);
        listed.join().unwrap();
        let (url, answered) = server(json!({"content":[{"type":"text","text":"fixture"}]}));
        grant(data, &url, "new");
        let since = now_ms();
        assert_eq!(handle(&call("islands_list"), data, None).unwrap()["result"]["content"][0]["text"], "fixture");
        answered.join().unwrap();
        assert!(client_line_for(data, "new", since).is_some());
        assert!(client_line_for(data, "replacement", since).is_none());
        assert!(client_line_for(data, "new", now_ms()+1).is_none());
    }

    #[test]
    fn initialize_carries_the_rule_and_notifications_get_no_answer() {
        let d = tempfile::tempdir().unwrap();
        let a = handle(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}), d.path(), None).unwrap();
        assert_eq!(a["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(a["result"]["serverInfo"]["name"], NAME);
        // Review 20 Nov: the access rule first, so a client that keeps only the first 512 characters keeps all of it.
        assert_eq!(a["result"]["instructions"], format!("{RULE} {INSTRUCTIONS}"));
        assert!(RULE.len() <= 512);
        assert!(INSTRUCTIONS.len() <= 512, "the gist fits Codex's first 512 characters");
        assert!(handle(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}), d.path(), None).is_none());
        assert_eq!(handle(&json!({"jsonrpc":"2.0","id":2,"method":"nope"}), d.path(), None).unwrap()["error"]["code"], -32601);
    }

    /// Scenario: another T3 thread (a worker, a sub-agent's session) has the server in its settings. It lists nothing,
    /// and a call it makes anyway never reaches Heimdall.
    #[test]
    fn another_thread_sees_no_tools_and_cannot_drive_heimdall() {
        let d = tempfile::tempdir().unwrap();
        // No relay: nothing listed, calls refused with the CLI's own line.
        let list = handle(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}), d.path(), Some("t-worker")).unwrap();
        assert_eq!(list["result"]["tools"], json!([]));
        let r = call_tool(d.path(), Some("t-worker"), &call("speak")["params"], Duration::ZERO);
        assert!(r["isError"] == true && r["content"][0]["text"].as_str().unwrap().starts_with(OFF), "{r}");
        // A relay on in another thread: still nothing listed, and the call is refused without a request.
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        silent.set_nonblocking(true).unwrap();
        grant(d.path(), &format!("http://{}/mcp", silent.local_addr().unwrap()), "t-relay");
        assert_eq!(handle(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}), d.path(), Some("t-worker")).unwrap()["result"]["tools"], json!([]));
        for caller in [Some("t-worker"), None] {
            let r = handle(&call("speak"), d.path(), caller).unwrap();
            assert_eq!(r["result"]["content"][0]["text"], NOT_RELAY, "{caller:?}");
        }
        assert!(silent.accept().is_err(), "no request reached Heimdall");
        // The CLI from that thread is refused too, and so is a process outside T3 (no thread id): only the relay acts.
        assert_eq!(cli_holds(d.path(), Some("t-worker")).err().as_deref(), Some(NOT_RELAY));
        assert_eq!(cli_holds(d.path(), None).err().as_deref(), Some(NOT_RELAY));
        assert_eq!(crate::run_as(&["call".into(), "speak".into(), "{\"text\":\"x\"}".into()], Some(d.path().into()), None), (2, NOT_RELAY.into()));
    }

    #[test]
    fn the_relay_thread_gets_heimdall_s_answers_whole_with_images_inline() {
        let d = tempfile::tempdir().unwrap();
        let answer = json!({"content":[{"type":"text","text":"Screen."},{"type":"image","data":"AAAA","mimeType":"image/png"}]});
        let (url, seen) = server(answer.clone());
        grant(d.path(), &url, "t-relay");
        let r = handle(&call("look"), d.path(), Some("t-relay")).unwrap();
        assert_eq!((r["id"].clone(), r["result"].clone()), (json!(7), answer));
        let req = seen.join().unwrap();
        for h in ["Authorization: Bearer tok-1", "\"name\":\"look\"", "heimdallActionId", "\"text\":\"hi\""] { assert!(req.contains(h), "{h} in {req}"); }
        // Listing forwards the main server's list, each tool marked to load up front (MCP rebuild, 20 Nov).
        let tools = json!({"tools":[{"name":"speak","inputSchema":{"type":"object"}}]});
        let (url, _seen) = server(tools.clone());
        grant(d.path(), &url, "t-relay");
        assert_eq!(handle(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}), d.path(), Some("t-relay")).unwrap()["result"], json!({"tools":[{"name":"speak","inputSchema":{"type":"object"},"_meta":{"anthropic/alwaysLoad":true}}]}));
        // Lane S: the most-used tools carry Claude Code's always-load marker; the others stay deferred.
        let (url, _seen) = server(json!({"tools":[{"name":"speak","inputSchema":{"type":"object"}},{"name":"t3_thread_send","inputSchema":{"type":"object"},"_meta":{"x":1}}]}));
        grant(d.path(), &url, "t-relay");
        let listed = handle(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}), d.path(), Some("t-relay")).unwrap()["result"]["tools"].clone();
        assert_eq!(listed[0]["_meta"], json!({"anthropic/alwaysLoad":true}), "{listed}");
        assert_eq!(listed[1]["_meta"], json!({"x":1,"anthropic/alwaysLoad":true}));
    }

    /// The launch's first seconds: the grant says `pending` until T3 answers with the thread's id; a call meanwhile
    /// waits for it instead of failing.
    #[test]
    fn a_call_during_the_launch_waits_for_the_thread_to_be_named() {
        let d = tempfile::tempdir().unwrap();
        let (url, _seen) = server(json!({"content":[{"type":"text","text":"Speech queued: 1."}]}));
        grant(d.path(), &url, PENDING);
        let dir = d.path().to_path_buf();
        let namer = std::thread::spawn(move || { std::thread::sleep(Duration::from_millis(400)); grant(&dir, &url, "t-relay"); });
        let r = handle(&call("speak"), d.path(), Some("t-relay")).unwrap();
        assert_eq!(r["result"]["content"][0]["text"], "Speech queued: 1.", "{r}");
        namer.join().unwrap();
    }

    /// A new token mid-session (a hand-back trial that failed, a restart): the old server is gone, the call goes to the
    /// new one; and the session is told to list again whenever its grant changes.
    #[test]
    fn a_call_follows_a_new_grant_and_the_list_changes_with_it() {
        let d = tempfile::tempdir().unwrap();
        let gone = TcpListener::bind("127.0.0.1:0").unwrap();
        let old = format!("http://{}/mcp", gone.local_addr().unwrap());
        drop(gone);
        grant(d.path(), &old, "t-relay");
        let before = list_state(d.path(), Some("t-relay"));
        assert!(before.is_some() && list_state(d.path(), Some("t-worker")).is_none());
        let (url, _seen) = server(json!({"content":[{"type":"text","text":"Speech queued: 2."}]}));
        let dir = d.path().to_path_buf();
        let reissue = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            std::fs::write(dir.join("emergency/connection.json"), json!({"url":url,"token":"tok-2","thread":"t-relay"}).to_string()).unwrap();
        });
        // The call starts while the file still names the dead server, and lands on the new one.
        let r = call_tool(d.path(), Some("t-relay"), &call("speak")["params"], SETTLE);
        assert_eq!(r["content"][0]["text"], "Speech queued: 2.", "{r}");
        reissue.join().unwrap();
        assert!(list_state(d.path(), Some("t-relay")).is_some_and(|now| Some(now) != before), "a new token changes the list");
        std::fs::remove_file(d.path().join("emergency/connection.json")).unwrap();
        assert!(list_state(d.path(), Some("t-relay")).is_none());
    }

    /// A server answering every request with `result` until dropped.
    fn steady(result: Value) -> String {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/mcp", server.local_addr().unwrap());
        std::thread::spawn(move || for s in server.incoming() {
            let Ok(mut s) = s else { break };
            let mut req = String::new();
            let mut buf = vec![0u8; 65536];
            while !req.ends_with('}') { let Ok(n) = s.read(&mut buf) else { break }; if n == 0 { break; } req.push_str(&String::from_utf8_lossy(&buf[..n])); }
            let body = json!({"jsonrpc":"2.0","id":1,"result":result}).to_string();
            let _ = write!(s, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}", body.len());
        });
        url
    }

    /// Bug note 2026-11-04T23-37-22: the session is told to list again when Heimdall's definitions change under the
    /// same grant, and once per re-issue (after the gap settles), never for the gap itself.
    #[test]
    fn the_session_is_told_when_the_definitions_or_the_grant_change() {
        let d = tempfile::tempdir().unwrap();
        let old = steady(json!({"tools":[{"name":"ask","inputSchema":{"type":"object"}}]}));
        grant(d.path(), &old, "t-relay");
        let me = Some("t-relay");
        let mut w = Watch::new(d.path(), me);
        assert!(w.told.1.is_some());
        assert!((0..2 * TOOLS_EVERY).all(|_| !w.step(d.path(), me)), "nothing changed");
        // An update with the same token: new definitions, seen within TOOLS_EVERY ticks, told once.
        let new = steady(json!({"tools":[{"name":"ask","inputSchema":{"type":"object","properties":{"grant":{}}}}]}));
        grant(d.path(), &new, "t-relay");
        let told: Vec<bool> = (0..2 * TOOLS_EVERY).map(|_| w.step(d.path(), me)).collect();
        assert_eq!(told.iter().filter(|t| **t).count(), 1, "{told:?}");
        // A re-issue: the file goes, then a new token comes. One notice, after the new grant holds.
        std::fs::remove_file(d.path().join("emergency/connection.json")).unwrap();
        assert!(!w.step(d.path(), me), "the gap is not told");
        std::fs::write(d.path().join("emergency/connection.json"), json!({"url":new,"token":"tok-2","thread":"t-relay"}).to_string()).unwrap();
        let told: Vec<bool> = (0..3).map(|_| w.step(d.path(), me)).collect();
        assert_eq!(told, [false, true, false]);
        // Another thread never lists, so is never told.
        let mut other = Watch::new(d.path(), Some("t-worker"));
        assert!((0..TOOLS_EVERY + 1).all(|_| !other.step(d.path(), Some("t-worker"))));
    }

    /// MCP rebuild (20 Nov): the guide is a resource every session can read; discovery answers like initialize; the
    /// client that holds the grant is recorded once its first call is answered, never for another thread.
    #[test]
    fn the_guide_is_served_and_the_relay_s_client_is_recorded() {
        let _one = client_test();
        let d = tempfile::tempdir().unwrap();
        let list = handle(&json!({"jsonrpc":"2.0","id":1,"method":"resources/list"}), d.path(), Some("t-worker")).unwrap();
        assert_eq!(list["result"]["resources"][0]["uri"], GUIDE_URI);
        let read = handle(&json!({"jsonrpc":"2.0","id":2,"method":"resources/read","params":{"uri":GUIDE_URI}}), d.path(), None).unwrap();
        assert!(read["result"]["contents"][0]["text"].as_str().unwrap().starts_with("# Heimdall for agents"));
        assert_eq!(handle(&json!({"jsonrpc":"2.0","id":3,"method":"resources/read","params":{"uri":"heimdall://x"}}), d.path(), None).unwrap()["error"]["code"], -32602);
        let disc = handle(&json!({"jsonrpc":"2.0","id":4,"method":"server/discover"}), d.path(), None).unwrap();
        assert_eq!((disc["result"]["serverInfo"]["name"].clone(), disc["result"]["supportedVersions"][0].clone()), (json!(NAME), json!("2025-11-25")));
        handle(&json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18","clientInfo":{"name":"codex-mcp-client","version":"0.167.0"}}}), d.path(), Some("t-relay")).unwrap();
        // Another thread's refused call records nothing.
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        grant(d.path(), &format!("http://{}/mcp", silent.local_addr().unwrap()), "t-relay");
        handle(&call("speak"), d.path(), Some("t-worker")).unwrap();
        assert!(client_line(d.path()).is_none());
        drop(silent);
        let (url, _seen) = server(json!({"content":[{"type":"text","text":"Speech queued: 1."}]}));
        grant(d.path(), &url, "t-relay");
        handle(&call("speak"), d.path(), Some("t-relay")).unwrap();
        assert_eq!(client_line(d.path()).as_deref(), Some("Connected client: codex-mcp-client 0.167.0 (MCP 2025-06-18) in thread t-relay."));
    }

    /// Heimdall T3 (harness lane): a relay moved to Codex binds its session once with the token from its thread; no
    /// other session (another thread, another Codex session, a session that lost the race) gets Heimdall's tools.
    #[cfg(feature = "relay-only")]
    #[test]
    fn a_codex_session_binds_once_and_the_binding_cannot_be_reused() {
        let _one = client_test();
        let d = tempfile::tempdir().unwrap();
        let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
        grant(d.path(), "http://127.0.0.1:9/mcp", "t-relay");
        handle(&json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-11-25","clientInfo":{"name":"codex-mcp-client","version":"0.170.0"}}}), d.path(), None).unwrap();
        // No binding: a session without a thread id lists nothing and is refused, as before.
        assert_eq!(handle(&list, d.path(), None).unwrap()["result"]["tools"], json!([]));
        assert_eq!(handle(&call("speak"), d.path(), None).unwrap()["result"]["content"][0]["text"], NOT_RELAY);
        let token = crate::binding::issue(d.path(), "t-relay", "codex", now_ms()).unwrap();
        // While the binding waits: the tools and bind_session are listed, calls still refused until it binds.
        let (url, _) = server(json!({"tools":[{"name":"islands_list","inputSchema":{"type":"object"}}]}));
        grant(d.path(), &url, "t-relay");
        let names: Vec<String> = handle(&list, d.path(), None).unwrap()["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_owned()).collect();
        assert_eq!(names, ["islands_list", crate::binding::BIND_TOOL]);
        // ---- night1206 relay ---- told to bind first, not that it is another thread.
        assert_eq!(handle(&call("islands_list"), d.path(), None).unwrap()["result"]["content"][0]["text"], crate::binding::NOT_BOUND);
        // A thread of its own cannot bind, and a wrong token binds nothing.
        let bind = |t: &str, caller: Option<&str>| handle(&json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":crate::binding::BIND_TOOL,"arguments":{"token":t}}}), d.path(), caller).unwrap()["result"].clone();
        assert_eq!(bind(&token, Some("t-worker"))["isError"], true);
        assert_eq!(bind("hb-wrong", None)["isError"], true);
        let ok = bind(&token, None);
        assert_eq!(ok["isError"], false, "{ok}");
        // Bound: its calls reach Heimdall and the client is recorded for the relay's thread.
        let (url, seen) = server(json!({"content":[{"type":"text","text":"No islands."}]}));
        grant(d.path(), &url, "t-relay");
        assert_eq!(handle(&call("islands_list"), d.path(), None).unwrap()["result"]["content"][0]["text"], "No islands.");
        assert!(seen.join().unwrap().contains("\"name\":\"islands_list\""));
        let rec = client_record(d.path()).unwrap();
        assert_eq!((rec["thread"].as_str(), rec["name"].as_str()), (Some("t-relay"), Some("codex-mcp-client")));
        // Another thread still refused.
        assert_eq!(handle(&call("islands_list"), d.path(), Some("t-worker")).unwrap()["result"]["content"][0]["text"], NOT_RELAY);
        // A new binding that another session won first: this one is out, and the spent token binds nothing.
        let fresh = crate::binding::issue(d.path(), "t-relay", "codex", now_ms()).unwrap();
        crate::binding::consume(d.path(), "t-relay", &fresh, "another-session", Some("codex-mcp-client"), 1, now_ms()).unwrap();
        assert_eq!(handle(&list, d.path(), None).unwrap()["result"]["tools"], json!([]));
        assert_eq!(handle(&call("islands_list"), d.path(), None).unwrap()["result"]["content"][0]["text"], NOT_RELAY);
        assert_eq!(bind(&fresh, None)["content"][0]["text"], crate::binding::SPENT);
        assert_eq!(bind(&token, None)["isError"], true);
    }

    /// Review 20 Nov: while a Codex binding waits, a session of another client (Claude Code outside T3) is listed
    /// nothing; a refused Codex session leaves the want marker; a grant re-issued for the same thread keeps the
    /// binding; and the client record names the proxy session, so a new session always rewrites it.
    #[cfg(feature = "relay-only")]
    #[test]
    fn only_the_bound_harness_sees_a_waiting_binding_and_a_new_grant_keeps_it() {
        let _one = client_test();
        let d = tempfile::tempdir().unwrap();
        let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
        let (url, _) = server(json!({"tools":[{"name":"islands_list","inputSchema":{"type":"object"}}]}));
        grant(d.path(), &url, "t-relay");
        let token = crate::binding::issue(d.path(), "t-relay", "codex", now_ms()).unwrap();
        handle(&json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-11-25","clientInfo":{"name":"claude-code","version":"2.1.323"}}}), d.path(), None).unwrap();
        assert_eq!(handle(&list, d.path(), None).unwrap()["result"]["tools"], json!([]));
        handle(&json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-11-25","clientInfo":{"name":"codex-mcp-client","version":"0.170.0"}}}), d.path(), None).unwrap();
        assert_eq!(handle(&list, d.path(), None).unwrap()["result"]["tools"].as_array().unwrap().len(), 2);
        // A refused call from the Codex session: the want marker. ---- night1206 relay ---- and the words to bind first.
        assert_eq!(handle(&call("islands_list"), d.path(), None).unwrap()["result"]["content"][0]["text"], crate::binding::NOT_BOUND);
        assert!(d.path().join(crate::binding::WANTED).exists());
        let bind = json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":crate::binding::BIND_TOOL,"arguments":{"token":token}}});
        assert_eq!(handle(&bind, d.path(), None).unwrap()["result"]["isError"], false);
        // Heimdall restarts and re-issues the same thread's grant (a new token): the bound session keeps its tools.
        let (url, _seen) = server(json!({"content":[{"type":"text","text":"No islands."}]}));
        std::fs::write(d.path().join("emergency/connection.json"), json!({"url":url,"token":"tok-2","thread":"t-relay"}).to_string()).unwrap();
        assert_eq!(handle(&call("islands_list"), d.path(), None).unwrap()["result"]["content"][0]["text"], "No islands.");
        let rec = client_record(d.path()).unwrap();
        assert_eq!(rec["session"].as_str(), Some(session()));
        assert!(rec["session_ms"].as_u64().is_some_and(|s| s <= rec["last_ms"].as_u64().unwrap()));
        // A record by another session with the same client, just now: this session's call still rewrites it.
        let mut other = rec.clone();
        other["session"] = json!("an-earlier-proxy");
        other["last_ms"] = json!(now_ms());
        std::fs::write(d.path().join(CLIENT_FILE), other.to_string()).unwrap();
        let (url, _seen) = server(json!({"content":[{"type":"text","text":"No islands."}]}));
        grant(d.path(), &url, "t-relay");
        handle(&call("islands_list"), d.path(), None).unwrap();
        assert_eq!(client_record(d.path()).unwrap()["session"].as_str(), Some(session()));
    }

    /// ---- night1206 relay (bug note 2026-12-06T13-26-58, point 1) ---- A relay thread Heimdall replaced calls late (a
    /// slow local model): it is told it was replaced and to stop; a thread that never was the relay gets `NOT_RELAY`;
    /// and an OpenCode session that calls before it bound is told to bind with its thread's token first.
    #[test]
    fn a_replaced_relay_thread_is_told_to_stop_and_an_unbound_session_to_bind_first() {
        let _one = client_test();
        let d = tempfile::tempdir().unwrap();
        grant(d.path(), "http://127.0.0.1:9/mcp", "t-old");
        crate::retired::record_move(d.path(), Some("t-old"), "t-new", 1);
        grant(d.path(), "http://127.0.0.1:9/mcp", "t-new");
        assert_eq!(handle(&call("islands_list"), d.path(), Some("t-old")).unwrap()["result"]["content"][0]["text"], crate::retired::SUPERSEDED);
        assert_eq!(handle(&call("islands_list"), d.path(), Some("t-worker")).unwrap()["result"]["content"][0]["text"], NOT_RELAY);
        assert_eq!(cli_holds(d.path(), Some("t-old")).err().as_deref(), Some(crate::retired::SUPERSEDED));
        for part in ["expected, not a fault", "leave Heimdall's tools alone"] { assert!(NOT_RELAY.contains(part), "{part}"); }
        #[cfg(feature = "relay-only")]
        {
            handle(&json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-11-25","clientInfo":{"name":"opencode","version":"1.15.13"}}}), d.path(), None).unwrap();
            // No binding waits: an OpenCode session is another thread.
            assert_eq!(handle(&call("islands_list"), d.path(), None).unwrap()["result"]["content"][0]["text"], NOT_RELAY);
            let old = crate::binding::issue(d.path(), "t-new", "opencode", now_ms()).unwrap();
            assert_eq!(handle(&call("islands_list"), d.path(), None).unwrap()["result"]["content"][0]["text"], crate::binding::NOT_BOUND);
            // Heimdall replaced that thread (a new relay thread, its own binding): the late bind with the old token is
            // told to stop.
            crate::retired::record_move(d.path(), Some("t-new"), "t-newer", 2);
            grant(d.path(), "http://127.0.0.1:9/mcp", "t-newer");
            let fresh = crate::binding::issue(d.path(), "t-newer", "opencode", now_ms()).unwrap();
            let bind = |t: &str| handle(&json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":crate::binding::BIND_TOOL,"arguments":{"token":t}}}), d.path(), None).unwrap()["result"].clone();
            assert_eq!(bind(&old)["content"][0]["text"], crate::binding::OLD_TOKEN);
            assert_eq!(bind(&fresh)["isError"], false);
        }
    }

    /// Review 20 Nov: the personal and public guides do not name `bind_session`; Heimdall T3's does.
    #[test]
    fn only_heimdall_t3_s_guide_names_the_binding() {
        assert_eq!(GUIDE.contains("bind_session"), cfg!(feature = "relay-only"));
        assert_eq!(GUIDE.contains("When binding is absent"), cfg!(feature = "relay-only"));
    }

    #[test]
    fn install_puts_one_entry_in_every_claude_config_and_keeps_the_rest() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        std::fs::write(home.join(".claude.json"), json!({"mcpServers":{"vault":{"command":"v"}},"numStartups":3}).to_string()).unwrap();
        std::fs::create_dir_all(home.join(".claude-account2")).unwrap();
        std::fs::write(home.join(".claude-account2/.claude.json"), "{}").unwrap();
        std::fs::create_dir_all(home.join(".claude-empty")).unwrap();
        let files = config_files(home, None);
        assert_eq!(files, [home.join(".claude.json"), home.join(".claude-account2/.claude.json")]);
        let e = entry(Path::new("/A/heimdall-emergency"), Path::new("/D"), false);
        assert_eq!(e["args"], json!(["--data-dir", "/D", "mcp"]));
        assert_eq!(install(&files, Some(&e)).0, 0);
        let main: Value = serde_json::from_slice(&std::fs::read(home.join(".claude.json")).unwrap()).unwrap();
        assert_eq!((main["mcpServers"][NAME].clone(), main["mcpServers"]["vault"]["command"].clone(), main["numStartups"].clone()), (e.clone(), json!("v"), json!(3)));
        assert!(install(&files, Some(&e)).1.lines().all(|l| l.ends_with("unchanged")));
        assert_eq!(install(&files, None).0, 0);
        let second: Value = serde_json::from_slice(&std::fs::read(home.join(".claude-account2/.claude.json")).unwrap()).unwrap();
        assert!(second["mcpServers"].get(NAME).is_none());
    }
}

#[cfg(test)]
mod prefix_tests {
    /// Loki (the app's docs/personal/loki.md): his thread holds his own grant; the relay keeps its; a session with no
    /// thread id never gets his.
    #[test]
    fn lokis_thread_gets_his_grant_and_no_other_session_does() {
        use super::holds;
        use serde_json::json;
        use std::time::Duration;
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("emergency")).unwrap();
        std::fs::write(dir.path().join("emergency/connection.json"), json!({"url":"http://127.0.0.1:9/mcp","token":"tok-1","thread":"t-relay"}).to_string()).unwrap();
        std::fs::create_dir_all(dir.path().join("private/relay")).unwrap();
        std::fs::write(dir.path().join(crate::PRIVATE_CONNECTION), json!({"url":"http://127.0.0.1:8/mcp","token":"loki-token","thread":"t-loki","scope":"private"}).to_string()).unwrap();
        let c = crate::connection_for(dir.path(), Some("t-loki")).unwrap();
        assert_eq!((c.thread.as_str(), c.token_digest() == crate::connection_for(dir.path(), Some("t-relay")).unwrap().token_digest()), ("t-loki", false));
        assert_eq!(crate::connection_for(dir.path(), Some("t-relay")).unwrap().thread, "t-relay", "the relay keeps its own grant");
        assert_eq!(crate::connection_for(dir.path(), None).unwrap().thread, "t-relay", "no thread id: never Loki's grant");
        assert_eq!(crate::connection_for(dir.path(), Some("t-other")).unwrap().thread, "t-relay");
        // Another thread is refused as before; Loki's thread holds his own grant.
        assert!(holds(dir.path(), Some("t-other"), Duration::ZERO).is_err());
        assert_eq!(holds(dir.path(), Some("t-loki"), Duration::ZERO).unwrap().thread, "t-loki");
    }

    /// Review 20 Nov, F25: each edition strips only its own server's prefix.
    #[test]
    fn each_edition_strips_only_its_own_prefix() {
        assert_eq!(super::strip_prefix(&format!("{}speak", super::PREFIX)), Some("speak"));
        let other = if cfg!(feature = "t3-identity") { "mcp__heimdall__speak" } else { "mcp__heimdall_t3__speak" };
        assert_eq!(super::strip_prefix(other), None);
    }
}
