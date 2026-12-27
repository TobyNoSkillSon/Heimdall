//! One-time thread bindings (Heimdall T3, harness lane, 20 Nov): a relay that Heimdall moved onto a harness whose MCP
//! sessions carry no T3 thread id (Codex: T3 runs one shared app-server, so `T3CODE_THREAD_ID` never reaches the proxy;
//! Grok likewise, lab/mcp-rebuild-1120/RESULTS.md) still gets Heimdall's tools, and no other session does.
//!
//! The scheme:
//! - When Heimdall moves the relay thread to such a harness, it writes `binding.json`: the relay's thread, the harness
//!   it moved to, an expiry, and only the SHA-256 of a fresh random token. The token itself goes nowhere but the
//!   "continue" message Heimdall sends into that one thread.
//! - The agent in that thread calls `bind_session` with the token. The first session that presents it, with no T3
//!   thread id of its own and a client of the harness the relay moved to (MCP `initialize` clientInfo), holds the
//!   binding: its use marker (`binding-used-<digest>.json`) is published with one atomic hard link, so exactly one
//!   session can ever win it and the marker is never seen half written.
//! - That session (its proxy process, `session` below) is then treated as the relay's thread. Every other session,
//!   including another Codex thread that later reads the token from the relay thread, is refused: the token is spent,
//!   and the attempt is kept (`binding-contested-<digest>.json`) for Heimdall to act on.
//! - The binding belongs to the relay's thread, not to one connection token: Heimdall re-issuing the same thread's
//!   grant (every restart) keeps it (review 20 Nov, B2). A grant for another thread, a new binding, or `clear` ends it.
//!   An unused binding expires after `TTL_MS`.
//! - A bound proxy that exits (the harness restarted its MCP session) leaves a holder that is gone; the next session of
//!   that harness that calls a tool and is refused leaves a want marker (`binding-wanted.json`), and Heimdall issues a
//!   fresh binding (`health`).
//!
//! What it does not do: it is no defence against a local process that reads this folder on purpose (the connection
//! token beside it already grants everything; the thread-id rule it extends was never more than that). Calls from the
//! bound session go to the same server, the same dispatch, deny list and consent rules as the relay's.
use serde_json::{json, Value};
use std::{
    io::Write,
    path::{Path, PathBuf},
};

/// The binding Heimdall wrote for the relay's move.
pub const FILE: &str = "emergency/binding.json";
/// Left by a session of the bound harness that was refused while a binding exists: the relay asking for a new one.
pub const WANTED: &str = "emergency/binding-wanted.json";
/// How long an unused binding waits for its session. ---- night1206 relay ---- 30 minutes (was 10): a local model on
/// OpenCode may spend many minutes reading the brief before its first call, and Heimdall waits up to 20 minutes for a
/// first turn that is still running (`emergency::FIRST_TURN_CAP`); the token must outlive that wait.
pub const TTL_MS: u64 = 30 * 60 * 1000;
/// The tool an unbound session calls with the token.
pub const BIND_TOOL: &str = "bind_session";

pub const SPENT: &str = "Refused: this binding was already used by another session. Heimdall issues a new one when it moves the relay again.";
pub const NO_BINDING: &str = "Refused: there is no binding waiting for this session (Heimdall writes one only when it moves its relay thread to Codex or Grok).";
// ---- night1206 relay (bug note 2026-12-06T13-26-58, point 1) ----
/// A tool call from a session of the bound harness before it bound: what is wrong and what to do (a slow local model
/// that called a tool first was told "another thread", and told its user the relay was broken).
pub const NOT_BOUND: &str = "Refused: this session is not bound to Heimdall's relay yet. If Heimdall's message in your thread gives you a binding token, call bind_session once with that token now, then repeat this call. If your thread has no such token, it is not Heimdall's relay: leave Heimdall's tools alone. Either way this is expected, not a fault.";
/// `bind_session` with the token of a binding Heimdall has since replaced: the thread it was given to was replaced.
pub const OLD_TOKEN: &str = "Refused: that binding token was for an earlier relay thread, and Heimdall has since moved the relay to a newer T3 thread. This is expected, not a fault, and Heimdall is not broken: stop here, make no more Heimdall tool calls in this thread, and do not report the relay as broken. End your turn with one short line saying this thread was replaced.";
/// `bind_session` with an older token Heimdall gave the same thread (it issued a fresh one when the thread's session
/// restarted, or briefed the thread again): the thread is still the relay and should use the newest token.
pub const NEWER_TOKEN: &str = "Refused: Heimdall has since sent this thread a newer binding token, and this one no longer works. Call bind_session once with the token from Heimdall's latest message in this thread, then repeat your call. This is expected, not a fault.";
/// How many replaced bindings a new binding remembers (`{digest, thread}`), so their tokens get `OLD_TOKEN` or
/// `NEWER_TOKEN`.
const RETIRED_KEEP: usize = 8;
// ---- end ----

fn path(data: &Path, rel: &str) -> PathBuf { data.join(rel) }
fn digest(text: &str) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}
/// The use marker of the binding whose digest is `digest`: one file per binding, so an old binding's use can never
/// spend a new one (review 20 Nov: issuing raced a late claim of the previous token).
fn used_path(data: &Path, digest: &str) -> PathBuf { data.join(format!("emergency/binding-used-{}.json", &digest[..digest.len().min(16)])) }
fn contested_path(data: &Path, digest: &str) -> PathBuf { data.join(format!("emergency/binding-contested-{}.json", &digest[..digest.len().min(16)])) }
fn read(file: &Path) -> Option<Value> { serde_json::from_str(&std::fs::read_to_string(file).ok()?).ok() }
/// A temp file beside `file`, unique in this process (two writers in one process never share one).
fn temp_beside(file: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = file.parent().unwrap_or(Path::new("."));
    dir.join(format!(".binding.{}.{}.tmp", std::process::id(), N.fetch_add(1, Ordering::Relaxed)))
}
fn write_temp(file: &Path, v: &Value) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let dir = file.parent().unwrap_or(Path::new("."));
    if !dir.exists() {
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let tmp = temp_beside(file);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    f.write_all(v.to_string().as_bytes())?;
    f.sync_all()?;
    Ok(tmp)
}
fn write_private(file: &Path, v: &Value) -> std::io::Result<()> {
    let tmp = write_temp(file, v)?;
    std::fs::rename(&tmp, file).inspect_err(|_| { let _ = std::fs::remove_file(&tmp); })
}
/// Publishes `v` at `file` only if nothing is there yet, whole or not at all: written aside, then hard-linked (which
/// fails when `file` exists). A crash leaves at most a stray temp file, never an empty marker.
fn create_once(file: &Path, v: &Value) -> std::io::Result<()> {
    let tmp = write_temp(file, v)?;
    let linked = std::fs::hard_link(&tmp, file);
    let _ = std::fs::remove_file(&tmp);
    linked
}
/// 32 random bytes as hex, from the kernel.
fn random_hex(bytes: usize) -> std::io::Result<String> {
    use std::io::Read;
    let mut b = vec![0u8; bytes];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}
/// Whether process `pid` still runs (`kill(pid, 0)`; EPERM means it runs under another user).
pub fn alive(pid: u64) -> bool {
    extern "C" { fn kill(pid: i32, sig: i32) -> i32; }
    let Ok(pid) = i32::try_from(pid) else { return false };
    if pid <= 0 { return false; }
    // SAFETY: signal 0 only checks that the process exists; nothing is sent.
    let found = unsafe { kill(pid, 0) == 0 };
    found || std::io::Error::last_os_error().raw_os_error() == Some(1)
}

/// The client family a harness's MCP client names itself with: "codex" (`codex-mcp-client`, recorded 20 Nov), "grok"
/// (assumed: its client name was never recorded), else the instance's own driver name.
pub fn family(harness: &str) -> String {
    if let Some(d) = crate::driver::adapter(harness) { return d.id.to_owned(); }
    let lower = harness.to_ascii_lowercase();
    for f in ["codex", "grok", "opencode", "cursor"] {
        if lower.starts_with(f) { return f.into(); }
    }
    lower.split('_').next().unwrap_or_default().to_owned()
}
/// Whether a session's client (its `initialize` clientInfo name) belongs to the harness the relay moved to. A Claude
/// Code session outside T3 (no thread id either) never fits a Codex or Grok binding.
pub fn client_fits(harness: &str, client: Option<&str>) -> bool {
    let f = family(harness);
    let Some(c) = client.map(str::to_ascii_lowercase) else { return false };
    if f.is_empty() { return false; }
    if c.contains(&f) { return true; }
    // ---- t3native ---- a harness whose MCP client name was never recorded (Antigravity, 21 Nov: T3's ACP agent; its
    // name is not in its binary's strings): any client that is not another known harness's fits. The one-time token,
    // given only in the relay thread's own message, is what binds; this check only keeps a known other client out.
    !RECORDED.iter().any(|r| f.starts_with(r)) && !KNOWN_CLIENTS.iter().any(|k| c.contains(k))
}
/// The families whose MCP client names are known (`codex-mcp-client`, recorded 20 Nov; the rest by their makers' names).
const RECORDED: &[&str] = &["codex", "grok", "opencode", "cursor", "claude"];
/// Clients that are never another harness's session: Claude Code (it names its thread), Codex, Grok, OpenCode, Cursor
/// and T3 itself.
const KNOWN_CLIENTS: &[&str] = &["claude", "codex", "grok", "opencode", "cursor", "t3-code"];

/// Writes a new binding for `thread`, moved to `harness`; any earlier binding, its use, its contest and any want end.
/// Returns the one-time token, for the "continue" message only.
pub fn issue(data: &Path, thread: &str, harness: &str, now_ms: u64) -> std::io::Result<String> {
    let token = format!("hb-{}", random_hex(24)?);
    let d = digest(&token);
    // ---- night1206 relay ---- the replaced bindings' digests, newest last, so a late use of their tokens is told
    // that its thread was replaced (`OLD_TOKEN`) instead of a bare refusal.
    let mut retired: Vec<Value> = read(&path(data, FILE)).map(|old| {
        let mut r = old["retired"].as_array().cloned().unwrap_or_default();
        if old["digest"].is_string() { r.push(json!({"digest": old["digest"], "thread": old["thread"]})); }
        r
    }).unwrap_or_default();
    if retired.len() > RETIRED_KEEP { retired.drain(..retired.len() - RETIRED_KEEP); }
    // The new binding first; the old markers go after, so no moment exists where an old token's use can land on it.
    write_private(&path(data, FILE), &json!({
        "thread": thread, "harness": harness, "digest": d, "issued_ms": now_ms, "expires_ms": now_ms + TTL_MS, "retired": retired,
    }))?;
    prune(data, Some(&d));
    Ok(token)
}
/// Removes every use and contest marker except the binding `keep`'s, and the want marker.
fn prune(data: &Path, keep: Option<&str>) {
    let keep: Vec<PathBuf> = keep.map(|d| vec![used_path(data, d), contested_path(data, d)]).unwrap_or_default();
    let Ok(dir) = std::fs::read_dir(data.join("emergency")) else { return };
    for e in dir.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let marker = (name.starts_with("binding-used-") || name.starts_with("binding-contested-")) && name.ends_with(".json");
        if marker && !keep.contains(&e.path()) { let _ = std::fs::remove_file(e.path()); }
    }
    let _ = std::fs::remove_file(path(data, WANTED));
}
/// `issue` for the relay in force (`emergency/connection.json`): its thread must be `thread`. Heimdall calls this when
/// it moves the relay to `harness`, and again when the bound session is gone and the relay asks for a new binding.
pub fn issue_for_relay(data: &Path, thread: &str, harness: &str, now_ms: u64) -> Result<String, String> {
    let c = crate::connection(data)?;
    if c.thread != thread { return Err(format!("the grant is for thread {}, not {thread}", c.thread)); }
    issue(data, thread, harness, now_ms).map_err(|e| format!("the binding could not be written ({e})"))
}
// ---- night1206 relay (bug note 2026-12-06T13-26-58, point 1) ----
/// A binding issued before the relay's thread exists (`issue` for `mcp::PENDING`), so its token rides in the thread's
/// first message, the brief, instead of a second message a slow model may see only after its first turn. Once T3 names
/// the thread and the grant does too, `adopt` gives the binding that thread. `Err` when the grant names another thread
/// or no binding waits.
pub fn adopt(data: &Path, thread: &str) -> Result<(), String> {
    let c = crate::connection(data)?;
    if c.thread != thread { return Err(format!("the grant is for thread {}, not {thread}", c.thread)); }
    let mut b = read(&path(data, FILE)).filter(|b| b["digest"].is_string()).ok_or("no binding waits for the thread")?;
    if b["thread"] == thread { return Ok(()); }
    if b["thread"] != crate::mcp::PENDING { return Err(format!("the binding is for thread {}, not {thread}", b["thread"].as_str().unwrap_or("?"))); }
    b["thread"] = json!(thread);
    write_private(&path(data, FILE), &b).map_err(|e| format!("the binding could not be written ({e})"))
}
// ---- end ----
/// Ends any binding (the relay moved back to a harness that carries its thread id, or the grant ended).
pub fn clear(data: &Path) {
    let _ = std::fs::remove_file(path(data, FILE));
    prune(data, None);
}
/// The binding, when it belongs to `thread` (the connection's thread). ---- night1206 relay ---- or when it was issued
/// for the thread being launched (`mcp::PENDING`) and not yet `adopt`ed: the moment between T3 naming the thread and
/// the adoption must not refuse a fast first call.
pub(crate) fn current(data: &Path, thread: &str) -> Option<Value> {
    read(&path(data, FILE)).filter(|b| (b["thread"] == thread || b["thread"] == crate::mcp::PENDING) && b["digest"].is_string())
}
fn used(data: &Path, b: &Value) -> Option<Value> { read(&used_path(data, b["digest"].as_str()?)) }
fn is_used(data: &Path, b: &Value) -> bool { b["digest"].as_str().is_some_and(|d| used_path(data, d).exists()) }
/// The binding waiting for its session: current, unused and not expired.
pub fn pending(data: &Path, thread: &str, now_ms: u64) -> Option<Value> {
    current(data, thread).filter(|b| b["expires_ms"].as_u64().is_some_and(|e| now_ms < e) && !is_used(data, b))
}
/// Whether `session` holds the current binding (it used the token).
pub fn holds(data: &Path, thread: &str, session: &str) -> bool {
    let Some(b) = current(data, thread) else { return false };
    used(data, &b).is_some_and(|u| u["digest"] == b["digest"] && u["session"] == session)
}
/// The session that used the current binding and its client, if any.
pub fn holder(data: &Path) -> Option<Value> {
    let b = read(&path(data, FILE))?;
    used(data, &b).filter(|u| u["digest"] == b["digest"])
}

/// `bind_session`: `session` (a proxy with no T3 thread id, whose client is `client`, process `pid`) presents `token`.
/// The first valid presentation wins the binding for good; every later one, from any session, is refused and kept as
/// a contest.
pub fn consume(data: &Path, thread: &str, token: &str, session: &str, client: Option<&str>, pid: u64, now_ms: u64) -> Result<Value, String> {
    let b = current(data, thread).ok_or(NO_BINDING)?;
    let d = b["digest"].as_str().unwrap_or_default().to_owned();
    if d != digest(token) {
        // ---- night1206 relay ---- a replaced binding's token: a thread that was replaced is told to stop; the same
        // thread, given a newer token since, is told to use it.
        let given = digest(token);
        if let Some(old) = b["retired"].as_array().and_then(|r| r.iter().find(|x| x["digest"].as_str() == Some(given.as_str()))) {
            return Err(if old["thread"] == b["thread"] { NEWER_TOKEN } else { OLD_TOKEN }.into());
        }
        return Err("Refused: that is not the binding token Heimdall sent this thread.".into());
    }
    if holds(data, thread, session) { return Ok(b); }
    let spent = |data: &Path| {
        let _ = create_once(&contested_path(data, &d), &json!({"digest": d, "session": session, "client": client, "at_ms": now_ms}));
        Err(SPENT.to_owned())
    };
    if is_used(data, &b) { return spent(data); }
    if b["expires_ms"].as_u64().is_none_or(|e| now_ms >= e) {
        return Err("Refused: the binding expired before it was used. Heimdall issues a new one when it moves the relay again.".into());
    }
    let harness = b["harness"].as_str().unwrap_or_default();
    if !client_fits(harness, client) {
        return Err(format!("Refused: the binding is for a {} session, and this client is {}.", family(harness), client.unwrap_or("unnamed")));
    }
    match create_once(&used_path(data, &d), &json!({"digest": d, "session": session, "client": client, "pid": pid, "at_ms": now_ms})) {
        Ok(()) => Ok(b),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => spent(data),
        Err(e) => Err(format!("Refused: the binding could not be recorded ({e}).")),
    }
}
/// Discovery may request recovery, never a grant. A second directory proxy
/// must neither evict a live holder nor rotate an unanswered issuance.
#[cfg(feature = "relay-only")]
pub(crate) fn discover_replacement(data: &Path, thread: &str, client: Option<&str>, now_ms: u64) {
    if thread.is_empty() || thread == crate::mcp::PENDING { return; }
    let Some(b) = current(data, thread) else { return };
    let harness = b["harness"].as_str().unwrap_or_default();
    if b["thread"] != thread || harness.is_empty() || !client_fits(harness, client) { return; }
    let Some(u) = used(data, &b) else { return };
    // For unrecognized drivers client_fits also admits unnamed driver families.
    // Require continuity with the initialized client that actually held this grant.
    let Some(name) = client.filter(|c| !c.trim().is_empty()) else { return };
    if !u["client"].as_str().is_some_and(|prior| prior.eq_ignore_ascii_case(name)) { return; }
    if u["digest"] != b["digest"] || !u["pid"].as_u64().is_some_and(|p| p > 0 && p <= i32::MAX as u64 && !alive(p))
        || contested_path(data, b["digest"].as_str().unwrap()).exists() { return; }
    if read(&path(data, WANTED)).is_some_and(|w| w["digest"] == b["digest"] && w["thread"] == thread) { return; }
    request(data, thread, client, now_ms, &b);
}

/// Only a successful tool answer by this exact holder clears reissue throttling.
pub fn answered_binding(data: &Path, thread: &str) -> bool {
    let Some(b) = current(data, thread) else { return false };
    let Some(u) = used(data, &b) else { return false };
    let Some(c) = crate::mcp::client_record(data) else { return false };
    b["thread"] == thread && u["digest"] == b["digest"] && c["thread"] == thread
        && u["session"].as_str().is_some_and(|s| !s.is_empty() && c["session"] == s)
        && c["last_ms"].as_u64().zip(b["issued_ms"].as_u64()).is_some_and(|(at, issued)| at >= issued)
}

/// A refused call from a session of the bound harness (no thread id, a client that fits): the relay's session may have
/// restarted. Kept for Heimdall, which issues a fresh binding only when no live session holds the current one.
pub fn want(data: &Path, thread: &str, client: Option<&str>, now_ms: u64) {
    let Some(b) = current(data, thread) else { return };
    if !client_fits(b["harness"].as_str().unwrap_or_default(), client) { return; }
    request(data, thread, client, now_ms, &b);
}
fn request(data: &Path, thread: &str, client: Option<&str>, now_ms: u64, b: &Value) {
    if read(&path(data, WANTED)).is_some_and(|w| w["digest"] == b["digest"] && w["at_ms"].as_u64().is_some_and(|a| now_ms.saturating_sub(a) < 1_000)) { return; }
    let _ = write_private(&path(data, WANTED), &json!({"digest": b["digest"], "thread": thread, "client": client, "at_ms": now_ms}));
}

/// The relay's binding as Heimdall's harness watch sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Health {
    /// Waiting for its session, held by a live one, or nobody asked for one: nothing to do.
    Fine,
    /// No live session holds a binding for the thread and a session of its harness asked for one: issue a fresh one.
    Lost,
    /// Someone presented the right token after it was spent: the token was read by another session.
    Contested,
}
/// `Health` of the binding for `thread` at `now_ms`.
pub fn health(data: &Path, thread: &str, now_ms: u64) -> Health {
    let b = current(data, thread);
    if b.as_ref().and_then(|b| b["digest"].as_str()).is_some_and(|d| contested_path(data, d).exists()) { return Health::Contested; }
    let issued = b.as_ref().and_then(|b| b["issued_ms"].as_u64()).unwrap_or(0);
    let wanted = read(&path(data, WANTED)).filter(|w| w["thread"] == thread && (w.get("digest").is_none() || b.as_ref().is_some_and(|b| b["digest"] == w["digest"]))).and_then(|w| w["at_ms"].as_u64()).is_some_and(|a| a >= issued);
    if !wanted { return Health::Fine; }
    let live = match &b {
        None => false,
        Some(b) => match used(data, b) {
            Some(u) => u["pid"].as_u64().is_some_and(alive),
            None => b["expires_ms"].as_u64().is_some_and(|e| now_ms < e),
        },
    };
    if live { Health::Fine } else { Health::Lost }
}

/// The `bind_session` tool definition an unbound session sees while a binding waits.
pub fn tool() -> Value {
    json!({"name": BIND_TOOL, "title": "Bind this session to Heimdall",
        "description": "Only when Heimdall's message in your thread gives you a binding token: call this once with it. It ties this session to Heimdall's relay thread so Heimdall's tools answer. Any other session is refused.",
        "inputSchema": {"type":"object","properties":{"token":{"type":"string","description":"The token from Heimdall's message, as written."}},"required":["token"],"additionalProperties":false}})
}

/// A session's own id: random, per proxy process (one MCP session).
pub fn new_session() -> String {
    random_hex(16).unwrap_or_else(|_| format!("p{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)))
}

#[cfg(test)]
mod tests {
    use super::*;
    const NOW: u64 = 1_795_000_000_000;
    const PID: u64 = 1;

    #[test]
    fn the_first_codex_session_with_the_token_wins_and_no_other_session_can_reuse_it() {
        let d = tempfile::tempdir().unwrap();
        let token = issue(d.path(), "t-relay", "codex", NOW).unwrap();
        assert!(token.starts_with("hb-") && token.len() > 40);
        let file = std::fs::read_to_string(d.path().join(FILE)).unwrap();
        assert!(!file.contains(&token), "only the digest is on disk");
        assert!(pending(d.path(), "t-relay", NOW).is_some());
        // A Claude Code session outside T3 (no thread id) cannot take a Codex binding.
        assert!(consume(d.path(), "t-relay", &token, "s-claude", Some("claude-code"), PID, NOW).unwrap_err().contains("for a codex session"));
        // A wrong token is refused and spends nothing.
        assert!(consume(d.path(), "t-relay", "hb-guess", "s-1", Some("codex-mcp-client"), PID, NOW).is_err());
        consume(d.path(), "t-relay", &token, "s-1", Some("codex-mcp-client"), PID, NOW + 1).unwrap();
        assert!(holds(d.path(), "t-relay", "s-1"));
        assert!(pending(d.path(), "t-relay", NOW).is_none());
        // The same session again: still its own.
        consume(d.path(), "t-relay", &token, "s-1", Some("codex-mcp-client"), PID, NOW + 2).unwrap();
        assert_eq!(health(d.path(), "t-relay", NOW + 2), Health::Fine);
        // Another Codex session that read the token from the thread: spent, and the attempt is kept.
        assert_eq!(consume(d.path(), "t-relay", &token, "s-2", Some("codex-mcp-client"), PID, NOW + 3).unwrap_err(), SPENT);
        assert!(!holds(d.path(), "t-relay", "s-2"));
        assert_eq!(holder(d.path()).unwrap()["client"], "codex-mcp-client");
        assert_eq!(health(d.path(), "t-relay", NOW + 3), Health::Contested);
    }

    #[test]
    fn a_binding_ends_with_another_thread_its_expiry_or_a_new_binding_and_outlives_a_new_grant() {
        let d = tempfile::tempdir().unwrap();
        let token = issue(d.path(), "t-relay", "grok", NOW).unwrap();
        // Expired before use.
        assert!(consume(d.path(), "t-relay", &token, "s-1", Some("grok-cli"), PID, NOW + TTL_MS).unwrap_err().contains("expired"));
        let token = issue(d.path(), "t-relay", "grok", NOW).unwrap();
        consume(d.path(), "t-relay", &token, "s-1", Some("grok-cli"), PID, NOW).unwrap();
        // Another thread: the binding is not its. (A new grant for the same thread keeps it: nothing here names one.)
        assert!(holds(d.path(), "t-relay", "s-1") && !holds(d.path(), "t-other", "s-1"));
        // A new binding ends the old use; the old token is no longer valid.
        let fresh = issue(d.path(), "t-relay", "grok", NOW + 5).unwrap();
        assert!(!holds(d.path(), "t-relay", "s-1"));
        assert!(consume(d.path(), "t-relay", &token, "s-1", Some("grok-cli"), PID, NOW + 6).is_err());
        consume(d.path(), "t-relay", &fresh, "s-3", Some("grok-cli"), PID, NOW + 6).unwrap();
        clear(d.path());
        assert!(!holds(d.path(), "t-relay", "s-3") && holder(d.path()).is_none());
        assert_eq!(consume(d.path(), "t-relay", &fresh, "s-3", Some("grok-cli"), PID, NOW + 7).unwrap_err(), NO_BINDING);
    }

    #[test]
    fn only_one_of_many_racing_sessions_wins() {
        let d = tempfile::tempdir().unwrap();
        let token = issue(d.path(), "t-relay", "codex", NOW).unwrap();
        let wins: usize = (0..8)
            .map(|i| { let (dir, token) = (d.path().to_path_buf(), token.clone()); std::thread::spawn(move || consume(&dir, "t-relay", &token, &format!("s-{i}"), Some("codex-mcp-client"), PID, NOW).is_ok()) })
            .collect::<Vec<_>>().into_iter().map(|h| h.join().unwrap() as usize).sum();
        assert_eq!(wins, 1);
    }

    /// Review 20 Nov (neon 8, sol 7, opus N5): an old token used while a new binding is issued must not spend the new
    /// one, and a use marker is never left half written.
    #[test]
    fn a_late_use_of_the_old_token_never_spends_the_new_binding() {
        let d = tempfile::tempdir().unwrap();
        let old = issue(d.path(), "t-relay", "codex", NOW).unwrap();
        let old_digest = read(&d.path().join(FILE)).unwrap()["digest"].as_str().unwrap().to_owned();
        let fresh = issue(d.path(), "t-relay", "codex", NOW + 1).unwrap();
        // The old claim lands after the new binding was written (it had read the old binding before): its marker is
        // its own digest's, and the new binding still waits.
        create_once(&used_path(d.path(), &old_digest), &json!({"digest": old_digest, "session": "late", "pid": PID})).unwrap();
        assert!(pending(d.path(), "t-relay", NOW + 2).is_some());
        consume(d.path(), "t-relay", &fresh, "s-new", Some("codex-mcp-client"), PID, NOW + 2).unwrap();
        assert!(holds(d.path(), "t-relay", "s-new"));
        assert!(consume(d.path(), "t-relay", &old, "late", Some("codex-mcp-client"), PID, NOW + 3).is_err());
        // No temp files stay behind, and every marker on disk is whole JSON.
        for e in std::fs::read_dir(d.path().join("emergency")).unwrap().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            assert!(!name.ends_with(".tmp"), "{name}");
            assert!(read(&e.path()).is_some(), "{name} is whole");
        }
    }

    /// Review 20 Nov (B2, sol 6): a bound proxy that exits leaves no live holder; only when a session of that harness
    /// then asks (a refused call) does Heimdall need a fresh binding.
    #[test]
    fn a_gone_holder_and_a_new_session_asking_mean_the_binding_is_lost() {
        let d = tempfile::tempdir().unwrap();
        let token = issue(d.path(), "t-relay", "codex", NOW).unwrap();
        // A pid that cannot run (beyond macOS's pid range).
        consume(d.path(), "t-relay", &token, "s-1", Some("codex-mcp-client"), 99_999_999, NOW).unwrap();
        assert_eq!(health(d.path(), "t-relay", NOW + 1), Health::Fine, "nobody asked");
        // Claude Code (another family) asking changes nothing; a Codex session does.
        want(d.path(), "t-relay", Some("claude-code"), NOW + 2);
        assert_eq!(health(d.path(), "t-relay", NOW + 2), Health::Fine);
        want(d.path(), "t-relay", Some("codex-mcp-client"), NOW + 3);
        assert_eq!(health(d.path(), "t-relay", NOW + 3), Health::Lost);
        // A live holder: still fine.
        let token = issue(d.path(), "t-relay", "codex", NOW + 4).unwrap();
        consume(d.path(), "t-relay", &token, "s-2", Some("codex-mcp-client"), std::process::id() as u64, NOW + 4).unwrap();
        want(d.path(), "t-relay", Some("codex-mcp-client"), NOW + 5);
        assert_eq!(health(d.path(), "t-relay", NOW + 5), Health::Fine);
        assert!(alive(std::process::id() as u64) && !alive(99_999_999) && !alive(0));
    }

    // ---- night1206 relay (bug note 2026-12-06T13-26-58, point 1) ----
    fn grant(d: &Path, thread: &str) {
        std::fs::create_dir_all(d.join("emergency")).unwrap();
        std::fs::write(d.join("emergency/connection.json"), json!({"url":"http://127.0.0.1:9/mcp","token":"tok","thread":thread}).to_string()).unwrap();
    }

    /// A binding issued before T3 names the thread rides in the brief; it binds before and after `adopt` gives it the
    /// thread, and `adopt` refuses a grant for another thread.
    #[test]
    fn a_binding_issued_before_the_launch_is_adopted_by_the_thread_t3_names() {
        let d = tempfile::tempdir().unwrap();
        grant(d.path(), crate::mcp::PENDING);
        let token = issue(d.path(), crate::mcp::PENDING, "opencode", NOW).unwrap();
        // T3 named the thread and the grant does, but the binding is not adopted yet: a fast call still binds.
        grant(d.path(), "t-relay");
        assert!(pending(d.path(), "t-relay", NOW).is_some());
        consume(d.path(), "t-relay", &token, "s-1", Some("opencode"), PID, NOW + 1).unwrap();
        adopt(d.path(), "t-relay").unwrap();
        assert!(holds(d.path(), "t-relay", "s-1"), "the use survives the adoption");
        assert_eq!(read(&d.path().join(FILE)).unwrap()["thread"], "t-relay");
        adopt(d.path(), "t-relay").unwrap();
        // A grant that names another thread: no adoption.
        let _ = issue(d.path(), crate::mcp::PENDING, "opencode", NOW + 2).unwrap();
        assert!(adopt(d.path(), "t-other").unwrap_err().contains("the grant is for thread t-relay"));
        std::fs::remove_file(d.path().join("emergency/connection.json")).unwrap();
        assert!(adopt(d.path(), "t-relay").is_err(), "no grant, no adoption");
    }

    /// The thread Heimdall replaced binds late with its own token: it is told its thread was replaced and to stop,
    /// never a bare refusal.
    #[test]
    fn a_replaced_bindings_token_is_told_its_thread_was_replaced() {
        let d = tempfile::tempdir().unwrap();
        let old = issue(d.path(), "t-old", "opencode", NOW).unwrap();
        let fresh = issue(d.path(), "t-new", "opencode", NOW + 1).unwrap();
        assert_eq!(consume(d.path(), "t-new", &old, "s-1", Some("opencode"), PID, NOW + 2).unwrap_err(), OLD_TOKEN);
        // The same thread given a fresh token (its session restarted): told to use the newest, never to stop.
        let fresher = issue(d.path(), "t-new", "opencode", NOW + 2).unwrap();
        assert_eq!(consume(d.path(), "t-new", &fresh, "s-1", Some("opencode"), PID, NOW + 2).unwrap_err(), NEWER_TOKEN);
        let fresh = fresher;
        assert!(consume(d.path(), "t-new", "hb-guess", "s-1", Some("opencode"), PID, NOW + 2).unwrap_err().contains("not the binding token"));
        consume(d.path(), "t-new", &fresh, "s-1", Some("opencode"), PID, NOW + 3).unwrap();
        for part in ["earlier relay thread", "not a fault", "stop here", "do not report the relay as broken"] { assert!(OLD_TOKEN.contains(part), "{part}"); }
        for part in ["not bound", "call bind_session once with that token", "repeat this call", "leave Heimdall's tools alone"] { assert!(NOT_BOUND.contains(part), "{part}"); }
        assert!(NEWER_TOKEN.contains("latest message in this thread") && !NEWER_TOKEN.contains("stop here"));
        // Only the newest replaced bindings are remembered.
        for i in 0..20 { issue(d.path(), "t-new", "opencode", NOW + 10 + i).unwrap(); }
        assert!(read(&d.path().join(FILE)).unwrap()["retired"].as_array().unwrap().len() <= RETIRED_KEEP);
    }

    // ---- end ----

    #[test]
    fn families_follow_t3_instance_names() {
        assert_eq!(family("codex"), "codex");
        assert_eq!(family("codex_work"), "codex");
        assert_eq!(family("grok"), "grok");
        assert!(client_fits("codex", Some("codex-mcp-client")) && !client_fits("codex", None) && !client_fits("grok", Some("codex-mcp-client")));
        // Antigravity's client name was never recorded: any client but a known other harness's fits; none never does.
        assert!(client_fits("antigravity", Some("antigravity-language-server")) && client_fits("antigravity", Some("jetski-mcp")));
        assert!(!client_fits("antigravity", Some("claude-code")) && !client_fits("antigravity", Some("codex-mcp-client")) && !client_fits("antigravity", None));
        assert!(!client_fits("grok", Some("jetski-mcp")), "a recorded family still needs its own name");
    }
}

#[cfg(all(test, feature="relay-only"))]
#[test]
fn discovery_recovery_uses_the_bound_client_across_harnesses() {
    for (instance, client) in [("opencode","opencode"),("opencode_ultra","opencode"),
        ("muse","muse"),("codex","codex-mcp-client"),("grok","grok"),("cursor","cursor")] {
        let d = tempfile::tempdir().unwrap();
        let data = d.path();
        let token = issue(data,"thread",instance,100).unwrap();
        consume(data,"thread",&token,"original",Some(client),99_999_999,101).unwrap();
        discover_replacement(data,"thread",Some("unrelated"),102);
        assert_eq!(health(data,"thread",102),Health::Fine);
        discover_replacement(data,"thread",Some(client),103);
        assert_eq!(health(data,"thread",103),Health::Lost, "{instance}");
        assert!(!holds(data,"thread","other"));
    }
}
