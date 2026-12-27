//! `heimdall-emergency`: the relay agent's hands, a T3 thread acting as Heimdall's agent (docs/claude-relay.md): in
//! relay mode, or while Heimdall's own agent is down (docs/emergency.md). Heimdall's MCP server is the one source of
//! its tools: `mcp` serves them to the relay thread as `mcp__heimdall__*`, Pi's names (`mcp.rs`), and `tools` / `call`
//! reach the same server from bash, by the same names, for a harness without the server. Nothing here knows a tool:
//! the list and every answer are the server's. The grant is `<data>/emergency/connection.json` (0600, written only
//! while a relay is on, removed when it ends), and only the thread it names may act.
pub mod approvals;
/// One-time thread bindings for a relay moved to Codex or Grok (Heimdall T3; wired into `mcp` under `relay-only`).
pub mod binding;
/// ---- t3native ---- who owns the deny-list hook: Heimdall T3 only while no other Heimdall runs (parity gap 2).
pub mod daily;
pub mod deny;
pub mod driver;
pub mod grants;
pub mod harness;
pub mod mcp;
pub mod relay_images;
/// ---- night1201 system ---- the guarded prune of archived transcripts (bug note 2026-11-30T13-19-30). Personal only
/// (review 1203 #2): it verifies against the owner's own archive tool, and grants are off in public anyway.
#[cfg(not(feature = "public"))]
pub mod prune;
/// ---- night1206 relay ---- relay threads Heimdall replaced, told so when they call (bug note 2026-12-06T13-26-58).
pub mod retired;
/// ---- t3native ---- Heimdall T3 standing in for the installed Heimdall after a switchover (`switchover.json`).
pub mod takeover;

use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    time::Duration,
};

/// The CLI's help; the public edition has no transcript prune (review 1203 #2).
macro_rules! usage { ($prune:expr) => { concat!("heimdall-emergency [--data-dir DIR] <command>
  tools                                   every tool Heimdall's agent has, with its arguments (the MCP server's list)
  call <tool> '<json>'                    run one by its MCP name, as Pi's agent does; images come back as file paths
  mcp                                     Heimdall's MCP server over stdio, for the relay thread's Claude (mcp__heimdall__*)
  mcp install|uninstall                   name it in Claude Code's user config (every ~/.claude*.json), or take it out
  hook permission                         Claude Code's PermissionRequest hook: approves all but the deny list (stdin JSON)
  hook pretool                            Claude Code's PreToolUse hook: refuses the deny list in every mode (stdin JSON)
  hook install|uninstall [--settings F]   put both hooks in Claude's user settings (~/.claude/settings.json), or take them out
  harness inspect INSTANCE                profile and skills evidence only, no live tool call
  harness check|apply                     every agent harness in its no-prompt mode (docs/harness-autonomy.md)
  grants status                           whether the user's clicks on ask cards grant exact deletes in this build (read-only)", $prune) } }
#[cfg(not(feature = "public"))]
pub const USAGE: &str = usage!("
  prune-transcripts [--check]             remove Claude Code and Antigravity transcripts whose Vault-archive copy is byte-exact
                                          now (needs the user's click on a card with grant.pruneTranscripts; --check only reports)
  prune-transcripts schedule [off]        whether the daily prune is on (only the user's click turns it on); off turns it off");
#[cfg(feature = "public")]
pub const USAGE: &str = usage!("");

/// Heimdall's default data folder (`HEIMDALL_DATA` from the app, else `<home>/.heimdall`).
pub fn default_data() -> PathBuf {
    heimdall_home::data_dir()
}

/// Runs one command as the T3 thread this process runs in (`T3CODE_THREAD_ID`, none outside T3); the exit code (0
/// done, 1 the call failed, 2 refused or misused) and the line to print.
pub fn run(args: &[String], data: Option<PathBuf>) -> (i32, String) {
    let caller = std::env::var(mcp::THREAD_ENV).ok().filter(|t| !t.is_empty());
    run_as(args, data, caller.as_deref())
}
/// `run` as the T3 thread `caller`.
pub fn run_as(args: &[String], data: Option<PathBuf>, caller: Option<&str>) -> (i32, String) {
    let mut args: Vec<String> = args.to_vec();
    let mut data = data.unwrap_or_else(default_data);
    let mut explicit_data = false;
    if let Some(i) = args.iter().position(|a| a == "--data-dir") {
        if i + 1 >= args.len() { return (2, "--data-dir needs a folder".into()); }
        data = PathBuf::from(args.remove(i + 1));
        args.remove(i);
        explicit_data = true;
    }
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") { return (2, USAGE.into()); }
    if args[0] == "hook" { return hook(&args, &data); }
    if args[0] == "harness" { return harness_command(&args, &data); }
    if args[0] == "grants" {
        return match args.get(1).map(String::as_str) {
            Some("status") if args.len() == 2 => (0, grants::status().into()),
            _ => (2, format!("grants: only `grants status`\n\n{USAGE}")),
        };
    }
    if args[0] == "mcp" { return mcp_command(&args, &data, explicit_data); }
    // ---- night1201 system ----
    #[cfg(not(feature = "public"))]
    if args[0] == "prune-transcripts" {
        let Some(user) = std::env::var_os("HOME").map(PathBuf::from) else { return (2, "no home folder".into()) };
        let vault = heimdall_home::home_dir();
        let verifier = prune::ArchiveCommand { program: vault.join(prune::VERIFIER) };
        return prune_command(&args, &data, &user, &verifier);
    }
    // ---- end night1201 system ----
    if args[0] == "tools" {
        let connection = match mcp::cli_holds(&data, caller) { Ok(c) => c, Err(e) => return (2, e) };
        return match rpc(&connection, "tools/list", json!({})) {
            Ok(v) => (0, tool_list(&v)),
            Err((code, text)) => (code, text),
        };
    }
    let (tool, input) = match request(&args) {
        Ok(r) => r,
        Err(e) => return (2, format!("{e}\n\n{USAGE}")),
    };
    // ---- t3native ---- bug note 2026-11-21T19-03-30: the relay on Antigravity had no MCP tools and called
    // `bind_session` through this CLI, which Heimdall's server does not serve ("unknown tool"). A command run in the
    // relay's own thread already names it: the binding is not needed there, and the answer says so.
    if cfg!(feature = "relay-only") && tool == binding::BIND_TOOL { return bind_by_thread(&data, caller); }
    let connection = match mcp::cli_holds(&data, caller) {
        Ok(c) => c,
        Err(e) => return (2, e),
    };
    match call(&connection, &tool, &input, &data) {
        Ok(text) => {
            // ---- night1130 relay-switch (bug note 2026-11-30T07-24-00 item 2) ---- a call answered for the relay's own
            // thread is its check-in after a switch, as an MCP call is (`mcp::record_cli`).
            #[cfg(feature = "relay-only")]
            if caller == Some(connection.thread.as_str()) { mcp::record_cli(&data, &connection.thread); }
            (0, text)
        }
        Err((code, text)) => (code, text),
    }
}

// ---- night1201 system ----
/// `prune-transcripts` (bug note 2026-11-30T13-19-30, `prune.rs`). A run removes files, so it needs Toby's click: a live
/// grant with `PruneTranscripts`, used once; one that also holds `PruneSchedule` turns the daily run on. `--check`
/// verifies and reports without removing, and `schedule off` turns the daily run off; neither needs a click.
#[cfg(not(feature = "public"))]
pub fn prune_command(args: &[String], data: &Path, user: &Path, verifier: &dyn prune::Verifier) -> (i32, String) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    let rest: Vec<&str> = args[1..].iter().map(String::as_str).collect();
    let never = || false;
    let options = |check: bool, why: &'static str| prune::Options { user, data, verifier, check, min_age: prune::MIN_AGE, deadline: None, stop: &never, why };
    match rest[..] {
        ["schedule"] => {
            let last = prune::last_run_ms(data).map_or("never".to_owned(), |ms| format!("{} s ago", now.saturating_sub(ms) / 1000));
            (0, format!("daily prune: {}; last run: {last}; log: {}", if prune::schedule_on(data) { "on" } else { "off" }, data.join(prune::LOG).display()))
        }
        ["schedule", "off"] => match prune::set_schedule(data, false, "turned off from the CLI") {
            Ok(()) => (0, "daily prune: off".into()),
            Err(e) => (1, e),
        },
        ["--check"] => (0, prune::run(&options(true, "check")).summary(true)),
        [] => {
            let ledger = grants::Ledger::load(data, "prune-transcripts", now);
            let cards = match ledger.consume(&[grants::Scope::PruneTranscripts]) {
                Ok(c) => c,
                Err(_) => return (2, "prune-transcripts: refused: it needs the user's click on an ask card whose option carries grant.pruneTranscripts (once or daily), within 30 minutes and once. `prune-transcripts --check` reports what it would remove without one.".into()),
            };
            let mut daily = String::new();
            if ledger.covers(&grants::Scope::PruneSchedule) && ledger.consume(&[grants::Scope::PruneSchedule]).is_ok() {
                match prune::set_schedule(data, true, &format!("the user's click on {}", cards.join(", "))) {
                    Ok(()) => daily = "; the daily prune is on".into(),
                    Err(e) => daily = format!("; the daily prune could not be turned on: {e}"),
                }
            }
            let r = prune::run(&options(false, "card"));
            (if r.errors.is_empty() { 0 } else { 1 }, format!("{}{daily}. Log: {}", r.summary(false), data.join(prune::LOG).display()))
        }
        _ => (2, format!("prune-transcripts: [--check] or schedule [off]\n\n{USAGE}")),
    }
}
// ---- end night1201 system ----

/// `mcp` (the stdio server), `mcp install` and `mcp uninstall` (Claude Code's user-scope entry).
fn mcp_command(args: &[String], data: &Path, explicit_data: bool) -> (i32, String) {
    match args.get(1).map(String::as_str) {
        None => mcp::serve(data),
        Some(verb @ ("install" | "uninstall")) => {
            let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else { return (2, "no home folder for Claude's config".into()) };
            let files = mcp::config_files(&home, std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).as_deref());
            let entry = if verb == "install" {
                let exe = match std::env::current_exe() { Ok(e) => e, Err(e) => return (1, format!("this CLI's path is unknown: {e}")) };
                Some(mcp::entry(&exe, data, !explicit_data))
            } else { None };
            mcp::install(&files, entry.as_ref())
        }
        _ => (2, format!("mcp: no argument, install or uninstall\n\n{USAGE}")),
    }
}

/// `hook permission` (needs no relay: it runs inside Claude for every permission prompt), `hook install` and
/// `hook uninstall` (`approvals`).
fn hook(args: &[String], data: &Path) -> (i32, String) {
    let settings = args.iter().position(|a| a == "--settings").and_then(|i| args.get(i + 1)).map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".claude/settings.json")));
    match args.get(1).map(String::as_str) {
        Some("permission") => {
            let mut stdin = String::new();
            if std::io::stdin().take(4 << 20).read_to_string(&mut stdin).is_err() { return (0, String::new()); }
            (0, approvals::hook(data, &heimdall_home::home_dir(), &stdin))
        }
        Some("pretool") => {
            let mut stdin = String::new();
            if std::io::stdin().take(4 << 20).read_to_string(&mut stdin).is_err() { return (0, String::new()); }
            (0, approvals::pretool(data, &heimdall_home::home_dir(), &stdin))
        }
        Some(verb @ ("install" | "uninstall")) => {
            let Some(settings) = settings else { return (2, "no home folder for Claude's settings".into()) };
            let exe = match std::env::current_exe() { Ok(e) => e, Err(e) => return (1, format!("this CLI's path is unknown: {e}")) };
            let command = (verb == "install").then(|| approvals::hook_command(&exe, data));
            // ---- t3native ---- round 3 review (sol B7): the same owner rule as `harness apply` and the app's start pass.
            if cfg!(feature = "t3-coexist") {
                let other = daily::other_now();
                let current = daily::current_hook(&settings);
                if let Some(refusal) = hook_verb_refusal(verb, other, current.as_deref(), &approvals::hook_command(&exe, data)) { return (1, refusal); }
            }
            match approvals::install(&settings, command.as_deref()) {
                Ok(true) => (0, format!("{} {}: {}", if verb == "install" { "Hook in" } else { "Hook out of" }, settings.display(), command.unwrap_or_default())),
                Ok(false) => (0, format!("{} already {}.", settings.display(), if verb == "install" { "has this hook" } else { "has no Heimdall hook" })),
                Err(e) => (1, e),
            }
        }
        _ => (2, format!("hook: permission, pretool, install or uninstall\n\n{USAGE}")),
    }
}

/// `harness check` (what drifted, nothing written) and `harness apply` (written back, each file backed up under
/// `<data>/harness-backups`). The hooks point at this CLI when it runs from an app bundle.
fn harness_command(args: &[String], data: &Path) -> (i32, String) {
    if let [_, action, instance] = args {
        if action == "inspect" {
            let (Some(home), Ok(exe)) = (std::env::var_os("HOME"), std::env::current_exe()) else {
                return (2, "Cannot identify this harness home and CLI".into());
            };
            return (0, driver::inspect(instance, Path::new(&home), data, &exe).to_string());
        }
    }
    let apply = match args.get(1).map(String::as_str) {
        Some("check") => false,
        Some("apply") => true,
        _ => return (2, format!("harness: check or apply\n\n{USAGE}")),
    };
    let Some(user) = std::env::var_os("HOME").map(PathBuf::from) else { return (2, "no home folder".into()) };
    let exe = std::env::current_exe().ok();
    let bundled = exe.as_deref().filter(|e| e.to_string_lossy().contains(".app/Contents/MacOS/"));
    // ---- t3native ---- Heimdall T3's hook only while it is the daily Heimdall (no other Heimdall runs), as its app's own
    // pass decides (parity gap 2); beside a running Heimdall the hook stays that app's.
    let other = if cfg!(feature = "t3-coexist") { daily::other_now() } else { None };
    let hook_command = harness_hook(bundled, data, other);
    let backups = data.join("harness-backups");
    if cfg!(feature = "t3-coexist") && apply && hook_command.is_some() { let _ = daily::keep_hook_before(&user.join(".claude/settings.json"), &backups); }
    let mcp = bundled.map(|e| harness::McpEntry { cli: e.to_path_buf(), data: data.to_path_buf(), default_data: data == default_data() });
    let report = harness::ensure(&harness::Setup { user: &user, hook_command: hook_command.clone(), backups: Some(&backups), mcp }, apply);
    let code = if !report.errors.is_empty() || (!apply && !report.drift.is_empty()) { 1 } else { 0 };
    let mut out = report.lines();
    // ---- t3native ---- round 3 review (sol B7, opus N1): asked again once written: a Heimdall that started meanwhile
    // (its own start pass may have run before this write) gets the hook from before back.
    let mut other = other;
    if let (true, true, Some(ours)) = (cfg!(feature = "t3-coexist"), apply, hook_command.as_deref()) {
        if let Some(name) = daily::other_now() {
            other = Some(name);
            if let Err(e) = daily::hand_back(&user.join(".claude/settings.json"), &backups, ours) { out.push_str(&format!("\nThe hook could not be handed back to {name}: {e}")); }
        }
    }
    if let Some(line) = hook_line(cfg!(feature = "t3-coexist"), bundled.is_some(), other, apply) { out.push_str(&format!("\n{line}")); }
    (code, out)
}

/// ---- t3native ---- Why Heimdall T3's `hook install|uninstall` changes nothing (round 3 review, sol B7): another
/// Heimdall runs and owns the hook, or (uninstall) the hook there is another Heimdall's, not this CLI's.
fn hook_verb_refusal(verb: &str, other: Option<&str>, current: Option<&str>, ours: &str) -> Option<String> {
    if let Some(name) = other {
        return Some(format!("{name} is running and owns the deny-list hook; this Heimdall changes it only once {name} has quit."));
    }
    if verb == "uninstall" && current.is_some_and(|c| c != ours) {
        return Some("The deny-list hook there is another Heimdall's, not this one's; left as it is.".into());
    }
    None
}

/// The deny-list hook `harness apply` writes: this CLI's, when it runs from an app bundle. ---- t3native ---- Heimdall
/// T3's only while `other` (another Heimdall running, `daily::other_now`) is None: beside the installed Heimdall it
/// never repoints that app's hooks (integration review 21 Nov, F01: the install guide's `harness apply` rewrote them to
/// Heimdall T3's CLI and data), and once Heimdall T3 is the daily Heimdall its hook is the one Claude Code reads, as its
/// app's own pass writes it (parity gap 2).
fn harness_hook(bundled: Option<&Path>, data: &Path, other: Option<&str>) -> Option<String> {
    if cfg!(feature = "t3-coexist") && other.is_some() { return None; }
    bundled.map(|e| approvals::hook_command(e, data))
}

/// ---- t3native ---- The line saying who holds the deny-list hook after Heimdall T3's `harness check|apply` (round 3
/// review, neon N11 / opus N1: a check writes nothing, so it says what apply would do).
fn hook_line(t3: bool, bundled: bool, other: Option<&str>, apply: bool) -> Option<String> {
    if !t3 || !bundled { return None; }
    Some(match (other, apply) {
        (Some(name), _) => format!("Deny-list hook: left with {name}, which is running; this Heimdall takes it once {name} has quit."),
        (None, true) => format!("Deny-list hook: this Heimdall's (no other Heimdall runs); the hook from before, if any, is kept in harness-backups/{}.", daily::HOOK_BEFORE),
        (None, false) => "Deny-list hook: apply would make it this Heimdall's (no other Heimdall runs).".into(),
    })
}

/// ---- t3native ---- `bind_session` through the CLI (bug note 2026-11-21T19-03-30): a command in the relay's thread
/// names that thread, so Heimdall's tools already answer it here; any other caller is refused as every call is.
fn bind_by_thread(data: &Path, caller: Option<&str>) -> (i32, String) {
    match mcp::cli_holds(data, caller) {
        Ok(_) => (0, BOUND_BY_THREAD.into()),
        Err(e) if caller.is_none() => (2, format!("{e} bind_session ties an MCP session that names no T3 thread; this command names none either, so call it as Heimdall's MCP tool (mcp__heimdall__bind_session).")),
        Err(e) => (2, e),
    }
}
/// The answer to `bind_session` from the relay's own thread (the CLI, or an MCP session that names the thread).
pub const BOUND_BY_THREAD: &str = "Bound already: this session names Heimdall's relay thread, so his tools answer you here and no binding is needed. Call islands_list once now to confirm.";

/// A local lookup failure alone says nothing about the server's state.
pub const OFF: &str = "Relay connection unavailable.";

/// The grant: the scoped server, its token, and the thread it was issued for.
pub struct Connection { url: String, token: String, pub thread: String }
impl Connection {
    /// A short digest of the token, to tell grants apart without keeping the token around.
    pub fn token_digest(&self) -> String {
        use sha2::Digest;
        sha2::Sha256::digest(self.token.as_bytes()).iter().take(8).map(|b| format!("{b:02x}")).collect()
    }
}
/// Loki's grant (Heimdall's private mode, the app's docs/personal/loki.md): `private/relay/connection.json`, the scoped
/// server for his thread only.
pub const PRIVATE_CONNECTION: &str = "private/relay/connection.json";
/// The grant for `caller`: Loki's when the caller's T3 thread is his, else the relay's. A session with no thread id never
/// gets Loki's: it is refused or bound on the relay's grant as before, never guessed to be Loki.
pub fn connection_for(data: &Path, caller: Option<&str>) -> Result<Connection, String> {
    if let Some(me) = caller {
        if let Ok(c) = read_connection(&data.join(PRIVATE_CONNECTION)) {
            if c.thread == me { return Ok(c) }
        }
    }
    read_for(&data.join("emergency/connection.json"), caller)
}
// ---- night1201 system ----
/// The relay's T3 thread, when a relay is on: the session a launch agent's grant is for when its card names none.
pub fn relay_thread(data: &Path) -> Option<String> {
    connection(data).ok().map(|c| c.thread).filter(|t| !t.is_empty() && t != mcp::PENDING)
}
// ---- end night1201 system ----
fn connection(data: &Path) -> Result<Connection, String> {
    read_connection(&data.join("emergency/connection.json"))
}
fn read_connection(path: &Path) -> Result<Connection, String> {
    read_for(path, None)
}
fn read_for(path: &Path, caller: Option<&str>) -> Result<Connection, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{OFF} Cannot read local connection file {} ({})", path.display(), e.kind()))?;
    let v: Value = serde_json::from_slice(&bytes).map_err(|_| format!("{OFF} ({} is unreadable)", path.display()))?;
    let v = match caller {
        Some(id) if !id.is_empty() && id != mcp::PENDING && v["incumbent"]["thread"] == id => &v["incumbent"],
        _ => &v,
    };
    match (v["url"].as_str(), v["token"].as_str()) {
        (Some(url), Some(token)) if url.starts_with("http://127.0.0.1:") => Ok(Connection { url: url.into(), token: token.into(), thread: v["thread"].as_str().unwrap_or_default().into() }),
        _ => Err(format!("{OFF} ({} is incomplete)", path.display())),
    }
}

/// The MCP tool and arguments for `call <tool> '<json>'`: the tool's own name and arguments, nothing translated.
fn request(args: &[String]) -> Result<(String, Value), String> {
    if args[0] != "call" { return Err(format!("unknown command {}: run `tools`, then `call <tool> '<json>'`", args[0])); }
    let tool = args.get(1).cloned().ok_or("call: which tool (`tools` lists them)")?;
    let input = match args.get(2) { Some(j) => serde_json::from_str(j).map_err(|e| format!("call: the arguments are not JSON ({e})"))?, None => json!({}) };
    Ok((tool, input))
}

/// One `tools/call`: the answer's text with each image written to a private file (its path printed), or the exit code
/// and why it failed.
fn call(c: &Connection, tool: &str, input: &Value, data: &Path) -> Result<String, (i32, String)> {
    let action = format!("cli-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    let result = rpc(c, "tools/call", json!({"name":tool,"arguments":input,"_meta":{"heimdallActionId":action}}))?;
    save_answer(data, tool, &action, &result)
}
fn save_answer(data: &Path, tool: &str, action: &str, result: &Value) -> Result<String, (i32, String)> {
    let mut out = Vec::new();
    for (n, item) in result["content"].as_array().into_iter().flatten().enumerate() {
        match item["type"].as_str() {
            Some("text") => out.push(item["text"].as_str().unwrap_or_default().to_owned()),
            Some("image") => {
                use base64::Engine;
                let ext = item["mimeType"].as_str().and_then(|m| m.rsplit('/').next()).unwrap_or("png");
                let bytes = base64::engine::general_purpose::STANDARD.decode(item["data"].as_str().unwrap_or_default()).map_err(|_| (1, "an image in Heimdall's answer was unreadable".to_string()))?;
                let base = format!("{action}-{n}.{ext}");
                let saved = relay_images::publish(data, &base, &bytes, relay_images::capture(tool, item));
                match saved.map_err(|e| (1, format!("an image was not saved: {e}")))? {
                    Some(path) => out.push(format!("Image: {}", path.display())),
                    None => out.push("Frame omitted because its capture was forgotten.".into()),
                }
            }
            _ => {}
        }
    }
    let text = out.join("\n");
    if result["isError"] == true { Err((1, text)) } else { Ok(text) }
}
/// `tools/list` as one line per tool and its arguments' schema.
fn tool_list(result: &Value) -> String {
    result["tools"].as_array().into_iter().flatten().map(|t| {
        let description = t["description"].as_str().unwrap_or_default().split(". ").next().unwrap_or_default().trim_end_matches('.');
        format!("{}: {description}.\n  {}", t["name"].as_str().unwrap_or("?"), t["inputSchema"]["properties"])
    }).collect::<Vec<_>>().join("\n")
}
/// One JSON-RPC request over loopback HTTP/1.1: its `result`, or the exit code and why it failed.
fn rpc(c: &Connection, method: &str, params: Value) -> Result<Value, (i32, String)> {
    let address = c.url.trim_start_matches("http://").trim_end_matches("/mcp").to_owned();
    let gone = || (2, format!("{OFF} (Heimdall's relay server is gone: the relay ended)"));
    let mut socket = TcpStream::connect(&address).map_err(|_| gone())?;
    let _ = socket.set_read_timeout(Some(Duration::from_secs(120)));
    let body = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string();
    let head = format!("POST /mcp HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nMCP-Protocol-Version: 2025-06-18\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", c.token, body.len());
    socket.write_all(format!("{head}{body}").as_bytes()).map_err(|_| gone())?;
    let mut raw = Vec::new();
    socket.read_to_end(&mut raw).map_err(|e| (1, format!("No answer from Heimdall: {e}")))?;
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text.split_once("\r\n\r\n").ok_or((1, "Heimdall's answer was cut off".to_string()))?;
    let status: u16 = head.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    match status {
        200 => {}
        401 => return Err((2, format!("{OFF} (the relay's token was revoked)"))),
        503 => return Err((2, "Heimdall's Agent switch is off, so the relay agent cannot act.".into())),
        s => return Err((1, format!("Heimdall answered HTTP {s}"))),
    }
    let body = if head.to_ascii_lowercase().contains("transfer-encoding: chunked") { unchunk(body) } else { body.to_owned() };
    let v: Value = serde_json::from_str(body.trim()).map_err(|_| (1, "Heimdall's answer was not JSON".to_string()))?;
    if let Some(e) = v["error"]["message"].as_str() { return Err((1, e.into())); }
    Ok(v["result"].clone())
}
fn unchunk(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    while let Some((size, tail)) = rest.split_once("\r\n") {
        let Ok(n) = usize::from_str_radix(size.trim(), 16) else { break };
        if n == 0 || tail.len() < n { break; }
        out.push_str(&tail[..n]);
        rest = tail[n..].trim_start_matches("\r\n");
    }
    out
}

#[cfg(test)]
mod tests {
    /// Integration review 21 Nov, F01, reconciled with parity gap 2 (round 3): Heimdall T3's `harness apply` never
    /// repoints the hook while another Heimdall runs (or the process list fails), and writes its own once it is the
    /// daily Heimdall; the other editions always write theirs.
    #[test]
    fn harness_apply_writes_heimdall_t3s_hook_only_as_the_daily_heimdall() {
        let exe = std::path::Path::new("/A/Heimdall T3.app/Contents/MacOS/heimdall-emergency");
        let d = std::path::Path::new("/d");
        let daily = super::harness_hook(Some(exe), d, None);
        assert!(daily.as_deref().is_some_and(|h| h.contains("heimdall-emergency") && h.contains("/d")), "{daily:?}");
        for other in [Some("Heimdall"), Some("Heimdall Alpha"), Some(super::daily::UNKNOWN)] {
            let hook = super::harness_hook(Some(exe), d, other);
            if cfg!(feature = "t3-coexist") { assert_eq!(hook, None, "{other:?}"); } else { assert_eq!(hook, daily, "the other editions ignore it"); }
        }
        assert_eq!(super::harness_hook(None, d, None), None, "no bundle, no hook");
        assert!(super::hook_line(true, true, Some("Heimdall"), true).unwrap().contains("left with Heimdall"));
        assert!(super::hook_line(true, true, None, true).unwrap().contains("this Heimdall's"));
        assert!(super::hook_line(true, true, None, false).unwrap().contains("apply would"), "a check claims no write or backup");
        assert_eq!(super::hook_line(false, true, None, true), None);
        assert_eq!(super::hook_line(true, false, None, true), None);
    }

    /// ---- t3native ---- Round 3 review (sol B7): Heimdall T3's `hook install|uninstall` follow the owner rule: nothing
    /// while another Heimdall runs (or the process list fails), and uninstall never removes another Heimdall's hook.
    #[test]
    fn heimdall_t3s_hook_verbs_leave_another_heimdalls_hook_alone() {
        let ours = "'/A/Heimdall T3.app/Contents/MacOS/heimdall-emergency' hook permission --data-dir '/t3'";
        let theirs = "'/A/Heimdall.app/Contents/MacOS/heimdall-emergency' hook permission --data-dir '/p'";
        for verb in ["install", "uninstall"] {
            assert!(super::hook_verb_refusal(verb, Some("Heimdall"), Some(theirs), ours).unwrap().contains("Heimdall is running"));
            assert!(super::hook_verb_refusal(verb, Some(super::daily::UNKNOWN), None, ours).is_some());
        }
        assert!(super::hook_verb_refusal("uninstall", None, Some(theirs), ours).unwrap().contains("another Heimdall's"));
        assert_eq!(super::hook_verb_refusal("uninstall", None, Some(ours), ours), None);
        assert_eq!(super::hook_verb_refusal("install", None, Some(theirs), ours), None, "the daily Heimdall installs its own");
    }

    /// ---- t3native ---- Round 3 review (sol B7): another Heimdall that started just before Heimdall T3's write (its own
    /// start pass already done) gets the hook from before back; a hook it rewrote itself is left alone.
    #[test]
    fn the_hook_is_handed_back_only_when_it_is_still_heimdall_t3s() {
        let t = tempfile::tempdir().unwrap();
        let settings = t.path().join("settings.json");
        let backups = t.path().join("harness-backups");
        let before = "'/A/Heimdall.app/Contents/MacOS/heimdall-emergency' hook permission --data-dir '/p'";
        let ours = "'/A/Heimdall T3.app/Contents/MacOS/heimdall-emergency' hook permission --data-dir '/t3'";
        approvals::install(&settings, Some(before)).unwrap();
        daily::keep_hook_before(&settings, &backups).unwrap();
        approvals::install(&settings, Some(ours)).unwrap();
        assert!(daily::hand_back(&settings, &backups, ours).unwrap());
        assert_eq!(daily::current_hook(&settings).as_deref(), Some(before));
        let other = "'/B/Heimdall.app/Contents/MacOS/heimdall-emergency' hook permission --data-dir '/q'";
        approvals::install(&settings, Some(other)).unwrap();
        assert!(!daily::hand_back(&settings, &backups, ours).unwrap(), "the other Heimdall's own hook stays");
        assert_eq!(daily::current_hook(&settings).as_deref(), Some(other));
    }

    /// ---- t3native ---- Round 3 review (sol B7, neon N14): another Heimdall is known by its executable's own path, also in
    /// a folder with spaces; a guardian child or lab run (arguments), Heimdall T3 and a command naming it are not it.
    #[test]
    fn another_heimdall_is_known_by_its_executable_also_in_a_folder_with_spaces() {
        let exe = "/Volumes/Mac HD/Users/x/Applications/Heimdall.app/Contents/MacOS/Heimdall";
        let comms = [format!("10 {exe}"), "11 /usr/bin/grep".into(), format!("12 {exe}"), "13 /A/Heimdall T3.app/Contents/MacOS/Heimdall".into(), "14 /Applications/Heimdall Alpha.app/Contents/MacOS/Heimdall".into()];
        let args = [format!("10 {exe} --heimdall-guardian-root /x"), format!("11 /usr/bin/grep {exe}"), format!("12 {exe}"), "13 /A/Heimdall T3.app/Contents/MacOS/Heimdall".into(), "14 /Applications/Heimdall Alpha.app/Contents/MacOS/Heimdall --data-dir /lab".into()];
        let c: Vec<&str> = comms.iter().map(String::as_str).collect();
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        assert_eq!(daily::other_running(c.clone(), a.clone()), Some("Old Heimdall"), "pid 12, no arguments");
        assert_eq!(daily::other_running(c[..2].to_vec(), a[..2].to_vec()), None, "a guardian child and a command naming it");
        assert_eq!(daily::other_running(c[3..].to_vec(), a[3..].to_vec()), None, "Heimdall T3 itself, and a lab run of Alpha");
    }

    /// ---- rename (pub1204/rename) ---- The renamed app runs from `Heimdall.app`, the personal edition's old bundle name:
    /// it is never another Heimdall to itself (its own bundle, or any bundle with its app ID), while the personal app is
    /// one wherever it lies (the retired copy in `dist/rollback/personal-heimdall-retired`, no `.app` at all).
    #[test]
    fn the_renamed_app_is_not_another_heimdall_but_the_old_personal_one_is_wherever_it_lies() {
        let me = "/Users/x/Applications/Heimdall.app/Contents/MacOS/Heimdall";
        let retired = "/Users/x/Workspace/Projects/Heimdall/dist/rollback/personal-heimdall-retired/Contents/MacOS/Heimdall";
        let id_of = |b: &std::path::Path| -> Option<String> {
            let b = b.to_string_lossy();
            if b.ends_with("/Applications/Heimdall.app") { Some(heimdall_home::T3_ID.into()) }
            else if b.ends_with("personal-heimdall-retired") { Some(heimdall_home::PERSONAL_ID.into()) }
            else { None }
        };
        let line = |pid: u32, exe: &str| format!("{pid} {exe}");
        let (c, a) = ([line(20, me)], [line(20, me)]);
        let own = std::path::Path::new("/Users/x/Applications/Heimdall.app");
        assert_eq!(daily::other_running_by(c.iter().map(String::as_str), a.iter().map(String::as_str), Some(own), &id_of), None, "itself");
        assert_eq!(daily::other_running_by(c.iter().map(String::as_str), a.iter().map(String::as_str), None, &id_of), None,
            "a CLI of the build before (its own bundle elsewhere) still sees the t3 app ID");
        let (c, a) = ([line(20, me), line(21, retired)], [line(20, me), line(21, retired)]);
        assert_eq!(daily::other_running_by(c.iter().map(String::as_str), a.iter().map(String::as_str), Some(own), &id_of), Some("Old Heimdall"));
        // Unreadable plists fall back to the paths: the personal bundle name is still another Heimdall, unless it is ours.
        let none = |_: &std::path::Path| -> Option<String> { None };
        let (c, a) = ([line(20, me)], [line(20, me)]);
        assert_eq!(daily::other_running_by(c.iter().map(String::as_str), a.iter().map(String::as_str), Some(own), &none), None);
        assert_eq!(daily::other_running_by(c.iter().map(String::as_str), a.iter().map(String::as_str), None, &none), Some("Old Heimdall"));
    }
    use super::*;
    use std::net::TcpListener;

    fn args(a: &[&str]) -> Vec<String> { a.iter().map(|s| s.to_string()).collect() }

    /// The integrator's check against the installed app: read-only, no relay needed, one line.
    #[test]
    fn grants_status_prints_one_line_and_needs_no_relay() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(run_as(&args(&["grants", "status"]), Some(dir.path().into()), None), (0, grants::status().to_string()));
        assert_eq!(grants::status(), "grants: on", "every edition since 4 Dec");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "writes nothing");
        assert_eq!(run_as(&args(&["grants"]), Some(dir.path().into()), None).0, 2);
        assert_eq!(run_as(&args(&["grants", "status", "x"]), Some(dir.path().into()), None).0, 2);
    }

    #[test]
    fn without_emergency_mode_every_command_refuses_and_says_why() {
        let dir = std::env::temp_dir().join(format!("heimdall-emergency-cli-{}", std::process::id()));
        for cmd in [&["tools"][..], &["call", "emergency_status"], &["call", "speak", "{\"text\":\"x\"}"]] {
            let (code, out) = run_as(&args(cmd), Some(dir.clone()), None);
            assert_eq!(code, 2);
            assert!(out.starts_with(OFF), "{out}");
        }
        // A connection left behind by a crash points at a server that is gone.
        std::fs::create_dir_all(dir.join("emergency")).unwrap();
        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/mcp", free.local_addr().unwrap());
        drop(free);
        std::fs::write(dir.join("emergency/connection.json"), json!({"url":url,"token":"t","thread":"t-relay"}).to_string()).unwrap();
        let (code, out) = run_as(&args(&["--data-dir", dir.to_str().unwrap(), "call", "emergency_status"]), None, Some("t-relay"));
        assert_eq!(code, 2);
        assert!(out.contains("the relay ended"), "{out}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The CLI knows no tool: `call` passes the MCP name and arguments as they are, so a tool added to Heimdall's
    /// server is in the CLI at once. The shortcuts it had (speak, notice, plan, ...) are gone.
    #[test]
    fn call_passes_the_tool_and_its_json_through_and_nothing_else_is_a_command() {
        assert_eq!(request(&args(&["call", "t3_call", "{\"tool\":\"t3_project_list\"}"])).unwrap(), ("t3_call".into(), json!({"tool":"t3_project_list"})));
        assert_eq!(request(&args(&["call", "emergency_status"])).unwrap(), ("emergency_status".into(), json!({})));
        for retired in ["speak", "notice", "island", "island-remove", "plan", "bug", "tasks", "task", "threads", "read", "send", "status", "end"] {
            assert!(request(&args(&[retired, "x"])).unwrap_err().starts_with(&format!("unknown command {retired}")), "{retired}");
        }
        assert!(request(&args(&["call"])).is_err() && request(&args(&["call", "speak", "not json"])).is_err());
    }

    /// Bug note 2026-11-21T19-03-30: the relay on Antigravity, with no MCP tools, called `bind_session` through the CLI
    /// and got "unknown tool bind_session; tools/list names the 46 tools". In the relay's own thread it answers at once
    /// (no server call: the thread id already binds it); elsewhere it is refused as every call is.
    #[cfg(feature = "relay-only")]
    #[test]
    fn bind_session_through_the_cli_answers_in_the_relays_thread_and_is_refused_elsewhere() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("emergency")).unwrap();
        // A server address nobody listens on: the answer must not need Heimdall's server.
        std::fs::write(dir.path().join("emergency/connection.json"), json!({"url":"http://127.0.0.1:9/mcp","token":"tok-1","thread":"t-relay"}).to_string()).unwrap();
        let bind = args(&["call", "bind_session", "{\"token\":\"hb-123\"}"]);
        assert_eq!(run_as(&bind, Some(dir.path().into()), Some("t-relay")), (0, BOUND_BY_THREAD.into()));
        let (code, out) = run_as(&bind, Some(dir.path().into()), Some("t-other"));
        assert_eq!((code, out.as_str()), (2, mcp::NOT_RELAY));
        let (code, out) = run_as(&bind, Some(dir.path().into()), None);
        assert!(code == 2 && out.starts_with(mcp::NOT_RELAY) && out.contains("mcp__heimdall__bind_session"), "{out}");
        // The MCP server's own bind_session, from a session that names the relay's thread: the same answer.
        let r = mcp::handle(&json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"bind_session","arguments":{"token":"hb-123"}}}), dir.path(), Some("t-relay")).unwrap();
        assert_eq!(r["result"]["isError"], false);
        assert_eq!(r["result"]["content"][0]["text"], BOUND_BY_THREAD);
    }

    /// The exact HTTP the scoped server takes (crates/agent/tests/mcp_scoped.rs serves it for real).
    #[test]
    fn a_call_sends_the_bearer_and_protocol_headers_and_prints_the_text() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = server.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut s, _) = server.accept().unwrap();
            let mut req = String::new();
            let mut buf = vec![0u8; 65536];
            while !req.ends_with('}') { let n = s.read(&mut buf).unwrap(); if n == 0 { break; } req.push_str(&String::from_utf8_lossy(&buf[..n])); }
            let body = json!({"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"Speech queued: 3."}]}}).to_string();
            write!(s, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}", body.len()).unwrap();
            req
        });
        let dir = std::env::temp_dir().join(format!("heimdall-emergency-cli-call-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("emergency")).unwrap();
        std::fs::write(dir.join("emergency/connection.json"), json!({"url":format!("http://{address}/mcp"),"token":"tok-1","thread":"t"}).to_string()).unwrap();
        assert_eq!(run_as(&args(&["call", "speak", "{\"text\":\"Covering for Heimdall.\"}"]), Some(dir.clone()), Some("t")), (0, "Speech queued: 3.".into()));
        let req = handle.join().unwrap();
        for h in ["POST /mcp HTTP/1.1", &format!("Host: {address}"), "Authorization: Bearer tok-1", "MCP-Protocol-Version: 2025-06-18", "Accept: application/json, text/event-stream", "\"name\":\"speak\"", "heimdallActionId"] {
            assert!(req.contains(h), "{h} in {req}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// Review 1203 #2: the public CLI's help and binary name no transcript prune and no owner's archive tool.
#[cfg(test)]
mod usage_tests {
    #[test]
    fn the_public_help_has_no_transcript_prune() {
        assert_eq!(super::USAGE.contains("prune-transcripts"), !cfg!(feature = "public"));
        if cfg!(feature = "public") { assert!(!super::USAGE.to_lowercase().contains("vault"), "{}", super::USAGE); }
        // Public only: the personal build would run a real check over this Mac's transcripts.
        if cfg!(feature = "public") {
            let (code, text) = super::run_as(&["prune-transcripts".into(), "--check".into()], Some(std::env::temp_dir()), None);
            assert_eq!(code, 2, "{text}");
        }
    }
}
