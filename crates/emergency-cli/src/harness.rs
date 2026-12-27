//! Every agent harness on this Mac in its most autonomous mode, checked at each Heimdall start (Toby, 2 Nov 22:46: "when
//! we set up any harness, the agents get the most YOLO mode possible, so they literally don't ask you anything ... We
//! can't keep patching these changes"; docs/harness-autonomy.md).
//!
//! `ensure` reads each harness's config, says what has drifted from the settings below and, with `apply`, writes them
//! back, keeping everything else in the file. A harness that is not installed is skipped. What it sets:
//! - **Claude Code**, every config folder (`~/.claude`, each `~/.claude-*`, each T3 Claude instance's `homePath`):
//!   `permissions.defaultMode = "bypassPermissions"`, `skipDangerousModePermissionPrompt = true` (a background or
//!   first session would otherwise refuse bypass), no `ask` rules, no `disableBypassPermissionsMode`, no
//!   `block{Reads,Writes}OutsideWorkingDirectories`, the deny rules in `CLAUDE_DENY` (the plainest forms of
//!   `deny.rs`'s list, so they hold even without the hook; `AskUserQuestion` among them, so agents never stop on a
//!   question; never what a click can grant, `CLAUDE_GRANTABLE`, which the hook alone refuses), and, given the installed CLI, Heimdall's `PermissionRequest` and `PreToolUse` hooks (`approvals.rs`).
//!   A `settings.local.json` loses any non-bypass `defaultMode` and its `ask` rules. Managed settings are only reported.
//! - **T3 Code** (`~/.t3/userdata/settings.json`, which T3 reloads by itself): each Claude instance launches with
//!   `CLAUDE_CODE_EVEN_MORE_DANGEROUSLY_SKIP_PERMISSIONS=1`, the only switch for the checks `bypassPermissions` keeps
//!   (a critical-path `rm`, "Dangerous rm operation not ruled out", which a here-document or a chained command
//!   trips); Claude reads it from the launch environment only, never from settings. The default `claudeAgent` instance
//!   gets an entry for it. T3's own `full-access` mode is already its default and maps to each driver's maximum.
//! - **Codex** (`~/.codex/config.toml`): `approval_policy = "never"`, `sandbox_mode = "danger-full-access"`, and in
//!   `~/.codex/rules/default.rules` an allow rule for `rm` (under `never`, Codex forbids a forced `rm` outright).
//! - **OpenCode** (`~/.config/opencode/opencode.json[c]`): nothing. Its `permission` rules are the user's: they are
//!   read in order (the last matching rule wins), so no pass adds, removes or reorders one; a fresh profile gets none.
//! - **Grok** (`~/.grok/config.toml`): `[ui] permission_mode = "always-approve"`, `yolo = true`;
//!   `[features] ask_user_question = false`.
//!
//! Given `Setup::mcp`, every installed harness also reaches Heimdall through its one stdio MCP server,
//! `heimdall-emergency [--data-dir D] mcp` (Toby, 19 Nov 15:31: "the only tool that the new thread would need to connect
//! to, make sure that he has access to, is the Heimdall MCP"): Claude Code's `mcpServers.heimdall` in every
//! `.claude.json` (`mcp::config_files`, as `mcp install` writes it), Codex's and Grok's `[mcp_servers.heimdall]`, and
//! OpenCode's `mcp.heimdall`. Only that entry is touched, and only when it differs. OpenCode's file is edited as text
//! (`opencode_mcp_text`), so every other byte, rule order and duplicate key stays as it was.
//!
//! Each file is copied to `<backups>/<harness>-<name>.<unix time>` before it is first rewritten (`.1`, `.2` … when two
//! files of one name are copied in the same second).
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// Claude Code deny rules (permissions doc: a deny rule holds in every mode, bypassPermissions included). Deletes are
/// not here: a Bash rule matches as a prefix (live 2 Nov: `Bash(rm -rf /)` refused every `rm -rf /Users/…`), so the
/// deny list's path rules live in the `PreToolUse` hook (`deny.rs`).
pub const CLAUDE_DENY: &[&str] = &[
    "AskUserQuestion",
    "Bash(diskutil erase*)", "Bash(diskutil partitionDisk*)", "Bash(diskutil zeroDisk*)", "Bash(diskutil secureErase*)",
    "Bash(diskutil apfs delete*)", "Bash(diskutil apfs erase*)", "Bash(newfs*)",
    "Bash(security find-generic-password*)", "Bash(security find-internet-password*)", "Bash(security dump-keychain*)",
    "Bash(security delete-*)", "Bash(security add-generic-password*)", "Bash(security add-internet-password*)",
    "Bash(security export*)", "Bash(security unlock-keychain*)",
    "Read(~/Library/Keychains/**)", "Edit(~/Library/Keychains/**)",
    "Bash(sudo *)", "Bash(systemsetup *)", "Bash(csrutil disable*)", "Bash(csrutil enable*)", "Bash(tccutil reset All*)",
    // Review of fa3ed5fb3: the blanket reset by its full path or through `command` (the hook refuses every spelling).
    "Bash(/usr/bin/tccutil reset All*)", "Bash(command tccutil reset All*)",
    "Bash(defaults write -g *)", "Bash(defaults write NSGlobalDomain *)", "Bash(defaults write com.apple.*)",
    "Bash(defaults delete com.apple.*)",
    "Bash(launchctl bootstrap *)", "Bash(launchctl load *)", "Bash(launchctl unload *)",
    "Bash(launchctl enable *)", "Bash(launchctl disable *)", "Bash(launchctl kickstart *)",
    "Edit(/Library/LaunchAgents/**)", "Edit(/Library/LaunchDaemons/**)",
];
// ---- night1206 chatmisc ---- (bug note 2026-12-05T19-59-28)
/// What Toby's click on a launch agent's card grants (`grants::Scope::Bootout`, `Scope::LaunchAgentPlist`): no Claude
/// rule may refuse it, since a deny rule holds over the hook's allow. On 5 Dec 19:58:27 the hook allowed both commands
/// (approvals.log, "The user's yes on ask-36a328b5…") and Claude still refused them, by `Bash(launchctl bootout *)` and,
/// for the plist's rm, `Edit(~/Library/LaunchAgents/**)`. The `PreToolUse` hook refuses both without a grant (`deny.rs`).
/// night1213 grant-tcc (bug note 2026-12-12T19-52-07): `Bash(tccutil *)` refused the one `tccutil reset <service>
/// <bundle id>` a card grants; `Bash(tccutil reset All*)` stays, and the hook refuses every other tccutil.
pub const CLAUDE_GRANTABLE: &[&str] = &["Bash(launchctl bootout *)", "Edit(~/Library/LaunchAgents/**)", "Bash(tccutil *)"];
// ---- end ----
/// The launch variable T3 gives each Claude instance.
pub const CLAUDE_ENV: &str = "CLAUDE_CODE_EVEN_MORE_DANGEROUSLY_SKIP_PERMISSIONS";
/// Rules an earlier build wrote that do harm, taken out again.
const CLAUDE_RETIRED: &[&str] = &["Bash(rm -rf /)", "Bash(rm -rf /*)", "Bash(rm -rf ~)", "Bash(rm -rf ~/)", "Bash(rm -rf ~/*)", "Bash(rm -rf $HOME)", "Bash(rm -fr /)", "Bash(rm -fr ~)",
    // night1206 chatmisc: `CLAUDE_GRANTABLE`, written by builds before it.
    "Bash(launchctl bootout *)", "Edit(~/Library/LaunchAgents/**)",
    // night1213 grant-tcc
    "Bash(tccutil *)"];
const CODEX_RM_RULE: &str = "prefix_rule(pattern=[\"rm\"], decision=\"allow\")";

/// One setting that was not as it should be, and whether it is fixed now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drift { pub harness: &'static str, pub file: PathBuf, pub what: String, pub fixed: bool }

#[derive(Debug, Default)]
pub struct Report {
    pub drift: Vec<Drift>, pub errors: Vec<String>, pub checked: Vec<&'static str>, pub unreadable: Vec<&'static str>,
    /// Said, never fixed and never a failure: two copies of one harness's config that differ (`antigravity_drift`).
    pub warnings: Vec<String>,
}

impl Report {
    /// The harnesses that drifted, once each, in the order found.
    pub fn harnesses(&self) -> Vec<&'static str> {
        let mut out: Vec<&'static str> = vec![];
        for d in &self.drift { if !out.contains(&d.harness) { out.push(d.harness); } }
        out
    }
    /// One line per drift and error, for the log and the CLI.
    pub fn lines(&self) -> String {
        let mut out: Vec<String> = self.drift.iter().map(|d| format!("{} {}: {} ({})", if d.fixed { "fixed" } else { "drift" }, d.harness, d.what, d.file.display())).collect();
        out.extend(self.errors.iter().map(|e| format!("error: {e}")));
        out.extend(self.warnings.iter().map(|w| format!("warning: {w}")));
        if out.is_empty() { out.push(format!("All set: {}.", self.checked.join(", "))); }
        out.join("\n")
    }
}

/// Where the harnesses keep their settings: the user's home folder, the installed Heimdall CLI for the hooks (None:
/// hooks are left as they are, as in a test or a CLI run outside the bundle) and Heimdall's MCP entry (None: no
/// harness's MCP servers are touched).
pub struct Setup<'a> { pub user: &'a Path, pub hook_command: Option<String>, pub backups: Option<&'a Path>, pub mcp: Option<McpEntry> }

/// Heimdall's stdio MCP server as every harness launches it: the bundled CLI, the data folder it serves, and whether
/// that is Heimdall's default one (then no `--data-dir`, so a moved Heimdall home still resolves; `mcp install` alike).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpEntry { pub cli: PathBuf, pub data: PathBuf, pub default_data: bool }

impl McpEntry {
    /// Claude Code's user-scope entry, exactly as `mcp install` writes it.
    pub fn claude(&self) -> Value { crate::mcp::entry(&self.cli, &self.data, self.default_data) }
    pub fn command(&self) -> String { self.cli.display().to_string() }
    /// The arguments after the command, ending in `mcp`.
    pub fn args(&self) -> Vec<String> {
        self.claude()["args"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
    }
    /// Antigravity's stdio server (`~/.gemini/config/mcp_config.json`): command, args and env.
    pub fn antigravity(&self) -> Value {
        json!({"command": self.command(), "args": self.args(), "env": {}})
    }
    /// OpenCode's local server: one command array.
    pub fn opencode(&self) -> Value {
        let mut command = vec![self.command()];
        command.extend(self.args());
        json!({"type": "local", "command": command, "enabled": true})
    }
}
const MCP_TABLE: &str = if cfg!(feature = "t3-identity") { "mcp_servers.heimdall_t3" } else { "mcp_servers.heimdall" };
/// The TOML table of the server's name now (`mcp::name`): Heimdall T3 standing in for the installed Heimdall writes
/// `[mcp_servers.heimdall]`.
fn mcp_table() -> String { format!("mcp_servers.{}", crate::mcp::name()) }
/// ---- t3native ---- Heimdall T3's own table, taken out while it stands in for the installed Heimdall (`takeover`).
fn own_table_left(name_now: &str) -> Option<&'static str> { (name_now != crate::mcp::NAME).then_some(MCP_TABLE) }
fn mcp_what(present: bool) -> String { format!("Heimdall's MCP entry {}", if present { "old" } else { "missing" }) }

/// Checks every installed harness; with `apply`, writes the settings back. Never fails as a whole: a file it cannot
/// read or write is an error line and the rest goes on.
/// One writer of the harnesses' settings at a time in this process: `ensure` and `ensure_mcp` both rewrite
/// `~/.codex/config.toml` and `~/.grok/config.toml` (integration review 21 Nov, F12: each had its own lock, so Heimdall
/// T3's start ran both at once and the second rewrite could drop the first's change).
static WRITERS: std::sync::Mutex<()> = std::sync::Mutex::new(());
fn writers() -> std::sync::MutexGuard<'static, ()> { WRITERS.lock().unwrap_or_else(|e| e.into_inner()) }

pub fn ensure(setup: &Setup, apply: bool) -> Report {
    // One pass at a time in this process (start, setup and the T3 connection can overlap).
    let _guard = writers();
    let mut r = Report::default();
    let t3 = setup.user.join(".t3/userdata/settings.json");
    let t3_settings: Value = std::fs::read_to_string(&t3).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    let dirs = claude_dirs(setup.user, &t3_settings);
    for dir in &dirs { claude(setup, dir, apply, &mut r); }
    if let (Some(m), false) = (&setup.mcp, dirs.is_empty()) { claude_mcp(setup, m, &dirs, apply, &mut r); }
    if t3.exists() { t3_env(setup, &t3, apply, &mut r); }
    codex(setup, apply, &mut r);
    opencode(setup, apply, &mut r);
    grok(setup, apply, &mut r);
    // Bug note 2026-11-26T01-17-46: said at each pass, never fixed here (the audit's hand-made copies are Toby's).
    r.warnings.extend(antigravity_drift(setup.user));
    let managed = Path::new("/Library/Application Support/ClaudeCode/managed-settings.json");
    if let Ok(text) = std::fs::read_to_string(managed) {
        if text.contains("disableBypassPermissionsMode") { r.errors.push(format!("{} turns bypass mode off; only an administrator can change it", managed.display())); }
    }
    r
}

// ---- t3native ----
/// The agent harnesses Heimdall T3's Setup connects (docs/editions.md): id, name.
/// Antigravity (Toby, 21 Nov 17:22: "we can use any provider that we have signed into T3 Code… I would really like to
/// test Neon as an orchestrator"): T3 hands its ACP agent only T3's own MCP server, so Heimdall's entry goes into the
/// agent's global MCP file, `~/.gemini/config/mcp_config.json` (the agent's own guide: "Global Configuration … applies
/// to all sessions"; stdio servers are `{"command", "args", "env"}` under `mcpServers`).
/// ---- pub1204 custom ---- OpenCode joined (4 Dec): the Custom provider runs through T3 Code's OpenCode instance, so a
/// relay there needs Heimdall's entry in OpenCode's `mcp` (its 1.x shape, which OpenCode 2 also reads).
pub use crate::driver::MCP_HARNESSES;
pub mod profiles;
/// OpenCode's global settings file: the `.jsonc` or `.json` there is, else a new `opencode.json`.
fn opencode_file(user: &Path) -> PathBuf {
    let dir = user.join(".config/opencode");
    ["opencode.jsonc", "opencode.json"].iter().map(|n| dir.join(n)).find(|p| p.exists()).unwrap_or_else(|| dir.join("opencode.json"))
}
/// Whether an OpenCode `mcp` entry is a Heimdall server (its command is a `heimdall-emergency`): only such an entry is
/// ever replaced or removed; one another server holds under the name is left alone.
fn opencode_ours(e: &Value) -> bool {
    e["command"][0].as_str().and_then(|c| Path::new(c).file_name()).is_some_and(|n| n == "heimdall-emergency")
}

/// OpenCode's settings text `text` (empty: a new file) with Heimdall's `mcp` entry as `m` wants it, and Heimdall T3's
/// own entry out while it stands in for the installed Heimdall. `Ok(None)`: nothing to change, so nothing is written.
/// The file is edited as text: only the entry's own span changes, so `permission` rules (read in order, the last match
/// winning), duplicate keys, layout and every other key stay byte for byte. Refused, untouched: text that is not plain
/// JSON (comments in a `.jsonc`), a top level or `mcp` that is not an object, a duplicated `mcp` or entry key, or the
/// name already held by another server.
fn opencode_mcp_text(text: &str, m: &McpEntry) -> Result<Option<(String, Vec<String>)>, String> {
    let blank = text.trim().is_empty();
    let old: Value = if blank { json!({}) } else { serde_json::from_str(text).map_err(|e| format!("is not plain JSON ({e}); left alone"))? };
    if !old.is_object() { return Err("is not a JSON object; left alone".into()); }
    if !old["mcp"].is_null() && !old["mcp"].is_object() { return Err("has an `mcp` that is not an object; left alone".into()); }
    let (name, entry) = (crate::mcp::name(), m.opencode());
    let mut want = old.clone();
    let mut what = vec![];
    let cur = &old["mcp"][name];
    if *cur != entry {
        if !cur.is_null() && !opencode_ours(cur) { return Err(format!("already has another server as `mcp.{name}`; left alone")); }
        what.push(mcp_what(!cur.is_null()));
        if !want["mcp"].is_object() { want["mcp"] = json!({}); }
        want["mcp"][name] = entry.clone();
    }
    let drop_own = name != crate::mcp::NAME && old["mcp"].get(crate::mcp::NAME).is_some_and(opencode_ours);
    if drop_own {
        want["mcp"].as_object_mut().unwrap().remove(crate::mcp::NAME);
        what.push("Heimdall T3's own entry left beside it".into());
    }
    if what.is_empty() { return Ok(None); }
    let mut t = if blank { "{}\n".to_owned() } else { text.to_owned() };
    let top = jt::ws(t.as_bytes(), 0);
    if want["mcp"][name] != old["mcp"][name] {
        let value = serde_json::to_string(&entry).map_err(|e| e.to_string())?;
        t = match jt::object_at(&t, top, "mcp")? {
            Some(o) => jt::put(&t, o, name, &value, "  ")?,
            None => jt::put(&t, top, "mcp", &format!("{{\n    {}: {value}\n  }}", serde_json::to_string(name).unwrap()), "")?,
        };
    }
    if drop_own {
        let o = jt::object_at(&t, top, "mcp")?.ok_or("lost its `mcp`")?;
        t = jt::remove(&t, o, crate::mcp::NAME)?;
    }
    // The text must read back as exactly the planned settings, or nothing is written.
    match serde_json::from_str::<Value>(&t) {
        Ok(got) if got == want => Ok(Some((t, what))),
        _ => Err("could not be edited safely; left alone".into()),
    }
}

/// A minimal scanner over JSON text already checked by `serde_json`, for edits that keep every other byte.
mod jt {
    pub fn ws(b: &[u8], mut i: usize) -> usize {
        while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\n' | b'\r') { i += 1; }
        i
    }
    fn string_end(b: &[u8], mut i: usize) -> usize {
        i += 1;
        while i < b.len() { match b[i] { b'\\' => i += 2, b'"' => return i + 1, _ => i += 1 } }
        b.len()
    }
    fn value_end(b: &[u8], i: usize) -> usize {
        match b.get(i) {
            Some(b'"') => string_end(b, i),
            Some(b'{' | b'[') => {
                let (mut depth, mut j) = (0usize, i);
                while j < b.len() {
                    match b[j] {
                        b'"' => { j = string_end(b, j); continue; }
                        b'{' | b'[' => depth += 1,
                        b'}' | b']' => { depth -= 1; if depth == 0 { return j + 1; } }
                        _ => {}
                    }
                    j += 1;
                }
                b.len()
            }
            _ => { let mut j = i; while j < b.len() && !matches!(b[j], b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r') { j += 1; } j }
        }
    }
    /// One `"key": value` member: its key, where it starts, and its value's span.
    pub struct Member { pub key: String, pub start: usize, pub value: (usize, usize) }
    /// The members of the object opening at `open`, and its closing brace.
    pub fn members(t: &str, open: usize) -> Result<(Vec<Member>, usize), String> {
        let b = t.as_bytes();
        if b.get(open) != Some(&b'{') { return Err("expected an object".into()); }
        let mut out = vec![];
        let mut i = ws(b, open + 1);
        if b.get(i) == Some(&b'}') { return Ok((out, i)); }
        loop {
            if b.get(i) != Some(&b'"') { return Err("unexpected text in an object".into()); }
            let ke = string_end(b, i);
            let key: String = serde_json::from_str(&t[i..ke]).map_err(|e| e.to_string())?;
            let colon = ws(b, ke);
            if b.get(colon) != Some(&b':') { return Err("expected a colon".into()); }
            let vs = ws(b, colon + 1);
            let ve = value_end(b, vs);
            out.push(Member { key, start: i, value: (vs, ve) });
            let n = ws(b, ve);
            match b.get(n) { Some(b',') => i = ws(b, n + 1), Some(b'}') => return Ok((out, n)), _ => return Err("expected a comma".into()) }
        }
    }
    fn only<'a>(ms: &'a [Member], key: &str) -> Result<Option<&'a Member>, String> {
        let mut it = ms.iter().filter(|m| m.key == key);
        let first = it.next();
        if it.next().is_some() { return Err(format!("has `{key}` twice; left alone")); }
        Ok(first)
    }
    /// Where the object under `key` of the object at `open` opens; None when absent or not an object.
    pub fn object_at(t: &str, open: usize, key: &str) -> Result<Option<usize>, String> {
        let (ms, _) = members(t, open)?;
        Ok(only(&ms, key)?.filter(|m| t.as_bytes()[m.value.0] == b'{').map(|m| m.value.0))
    }
    /// `t` with `key` of the object at `open` set to the JSON text `value`: its value replaced in place, or a member
    /// added last. `indent`: the object's own indent.
    pub fn put(t: &str, open: usize, key: &str, value: &str, indent: &str) -> Result<String, String> {
        let (ms, close) = members(t, open)?;
        let k = serde_json::to_string(key).map_err(|e| e.to_string())?;
        Ok(match (only(&ms, key)?, ms.last()) {
            (Some(m), _) => format!("{}{value}{}", &t[..m.value.0], &t[m.value.1..]),
            (None, Some(last)) => format!("{},\n{indent}  {k}: {value}{}", &t[..last.value.1], &t[last.value.1..]),
            (None, None) => format!("{}{{\n{indent}  {k}: {value}\n{indent}}}{}", &t[..open], &t[close + 1..]),
        })
    }
    /// `t` without `key` in the object at `open`, its separating comma removed with it.
    pub fn remove(t: &str, open: usize, key: &str) -> Result<String, String> {
        let (ms, close) = members(t, open)?;
        let Some(k) = ms.iter().position(|m| m.key == key) else { return Ok(t.to_owned()) };
        only(&ms, key)?;
        let (a, b) = if ms.len() == 1 { (open + 1, close) } else if k + 1 < ms.len() { (ms[k].start, ms[k + 1].start) } else { (ms[k - 1].value.1, ms[k].value.1) };
        Ok(format!("{}{}", &t[..a], &t[b..]))
    }
}

/// Heimdall's entry in OpenCode's settings file, through `opencode_mcp_text`: a refusal is an error and the harness
/// is not shown as set; with `apply`, the file is backed up and the edit made again on the file as it is then.
fn opencode_mcp_file(setup: &Setup, m: &McpEntry, apply: bool, r: &mut Report) {
    let file = opencode_file(setup.user);
    let read = |f: &Path| match std::fs::read_to_string(f) {
        Ok(t) => Ok(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("{}: {e}", f.display())),
    };
    let fail = |r: &mut Report, e: String| { r.errors.push(format!("{} {e}", file.display())); r.unreadable.push("OpenCode"); };
    let what = match read(&file).and_then(|t| opencode_mcp_text(&t, m)) {
        Ok(Some((_, what))) => what,
        Ok(None) => return,
        Err(e) => return fail(r, e),
    };
    let fixed = apply && backup(setup, "OpenCode", &file)
        .and_then(|_| read(&file))
        .and_then(|t| opencode_mcp_text(&t, m))
        .and_then(|edit| match edit { Some((t, _)) => write_text(&file, &t), None => Ok(()) })
        .map_err(|e| r.errors.push(format!("{} {e}", file.display()))).is_ok();
    for w in what { r.drift.push(Drift { harness: "OpenCode", file: file.clone(), what: w, fixed }); }
}
/// Antigravity's global MCP file under the user's home.
pub const ANTIGRAVITY_MCP: &str = ".gemini/config/mcp_config.json";
/// Whether Antigravity is on this Mac: its own folder, or T3's copy of its agent.
fn antigravity_installed(user: &Path) -> bool {
    user.join(".gemini/antigravity").is_dir() || user.join(".gemini/config").is_dir() || user.join(".t3/tools/antigravity-acp").is_dir()
}
/// Bug note 2026-11-26T01-17-46: T3 never starts Antigravity on `~/.gemini`. It passes `--gemini-dir
/// ~/.t3/userdata/providers/antigravity/<sha256 of the provider instance id>/` (the harness audit, 26 Nov 01:20: the
/// `antigravity` instance's folder is `ac0a3dfd…`, sha256("antigravity")), so the agent's global config is that
/// folder's `config/`. Neon workers T3 started had none of the Vault's MCP servers or skills, and Heimdall's entry
/// went only to `~/.gemini/config`. The config folder of each Antigravity instance in T3's settings that T3 has made
/// (T3 creates and migrates it at the instance's first start; Heimdall never makes it first).
pub fn t3_antigravity_configs(user: &Path) -> Vec<PathBuf> {
    use sha2::Digest;
    let t3: Value = std::fs::read_to_string(user.join(".t3/userdata/settings.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    let mut out = vec![];
    for (id, inst) in t3["providerInstances"].as_object().into_iter().flatten() {
        if inst["driver"] != "antigravity" || inst["enabled"] == false { continue; }
        let hash: String = sha2::Sha256::digest(id.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        let dir = user.join(".t3/userdata/providers/antigravity").join(hash).join("config");
        if dir.is_dir() && !out.contains(&dir) { out.push(dir); }
    }
    out
}
/// Every Antigravity MCP file Heimdall's entry goes into: T3's instances' first (what Neon workers read), then the
/// standalone agent's `~/.gemini/config` one while Antigravity is on the Mac.
pub fn antigravity_mcp_files(user: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = t3_antigravity_configs(user).into_iter().map(|d| d.join("mcp_config.json")).collect();
    if antigravity_installed(user) { files.push(user.join(ANTIGRAVITY_MCP)); }
    files
}
/// The drift check (bug note 2026-11-26T01-17-46): where T3's Antigravity config and the standalone `~/.gemini/config`
/// one differ in their MCP servers or their `skills.json`, one line each, naming servers only (an entry's headers can
/// hold a token, so no value is ever shown). Empty when either is missing or they agree.
pub fn antigravity_drift(user: &Path) -> Vec<String> {
    let home = user.join(".gemini/config");
    let read = |f: &Path| std::fs::read_to_string(f).ok().map(|t| if t.trim().is_empty() { json!({}) } else { serde_json::from_str::<Value>(&t).unwrap_or(Value::Null) });
    let servers = |v: &Value| v["mcpServers"].as_object().cloned().unwrap_or_default();
    let mut out = vec![];
    for dir in t3_antigravity_configs(user) {
        let where_ = dir.strip_prefix(user).map(|p| format!("~/{}", p.display())).unwrap_or_else(|_| dir.display().to_string());
        if let (Some(t3), Some(standalone)) = (read(&dir.join("mcp_config.json")), read(&home.join("mcp_config.json"))) {
            let (t3, standalone) = (servers(&t3), servers(&standalone));
            let only = |a: &serde_json::Map<String, Value>, b: &serde_json::Map<String, Value>| a.keys().filter(|k| !b.contains_key(*k)).cloned().collect::<Vec<_>>();
            let differ: Vec<String> = t3.iter().filter(|(k, v)| standalone.get(*k).is_some_and(|w| w != *v)).map(|(k, _)| k.clone()).collect();
            for (what, mut names) in [("only in ~/.gemini/config", only(&standalone, &t3)), ("only in T3's", only(&t3, &standalone)), ("set differently", differ)] {
                names.sort();
                if !names.is_empty() { out.push(format!("Antigravity's MCP servers drift between ~/.gemini/config and T3's {where_}: {what}: {}", names.join(", "))); }
            }
        }
        if let (Some(a), Some(b)) = (read(&dir.join("skills.json")), read(&home.join("skills.json"))) {
            if a != b { out.push(format!("Antigravity's skills.json differs between ~/.gemini/config and T3's {where_}")); }
        }
    }
    out
}

/// Writes (`apply`) or checks Heimdall's MCP entry in one harness only (`id` from `MCP_HARNESSES`), nothing else of its
/// settings: Setup's "Connect T3 Code" step. A harness not installed reports nothing checked.
pub fn ensure_mcp(setup: &Setup, id: &str, apply: bool) -> Report {
    let _guard = writers();
    let mut r = Report::default();
    let Some(m) = &setup.mcp else { return r };
    match id {
        "muse" | "opencode_ultra" => profiles::ensure(setup,id,m,apply,&mut r),
        "claude" => {
            let t3_settings: Value = std::fs::read_to_string(setup.user.join(".t3/userdata/settings.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
            let dirs = claude_dirs(setup.user, &t3_settings);
            if dirs.is_empty() { return r; }
            r.checked.push("Claude Code");
            claude_mcp(setup, m, &dirs, apply, &mut r);
        }
        "codex" | "grok" => {
            let (name, dir) = if id == "codex" { ("Codex", setup.user.join(".codex")) } else { ("Grok", setup.user.join(".grok")) };
            if !dir.is_dir() { return r; }
            r.checked.push(name);
            let mut note = None;
            text_file(setup, name, &dir.join("config.toml"), apply, &mut r, |t| {
                // Review 20 Nov (F12): Codex's keys follow `codex()`'s rule, so a disabled entry is drift, written enabled.
                let keys = if id == "codex" { codex_mcp_keys(t, m) } else { vec![("command", toml_str(&m.command())), ("args", toml_array(&m.args())), ("enabled", "true".into())] };
                let (mut t, mut what) = (t.to_owned(), vec![]);
                mcp_toml(&mut t, &keys, &mut what, &mut note);
                (t, what)
            });
            if let Some(n) = note { r.errors.push(format!("{name}: {n}")); }
        }
        "antigravity" => {
            let files = antigravity_mcp_files(setup.user);
            if files.is_empty() { return r; }
            r.checked.push("Antigravity");
            let want = m.antigravity();
            for file in &files { json_file(setup, "Antigravity", file, apply, &mut r, |mut v| {
                let name = crate::mcp::name();
                if !v.is_object() { v = json!({}); }
                if !v["mcpServers"].is_object() { v["mcpServers"] = json!({}); }
                let mut what = vec![];
                if v["mcpServers"][name] != want { what.push(mcp_what(!v["mcpServers"][name].is_null())); v["mcpServers"][name] = want.clone(); }
                if name != crate::mcp::NAME && v["mcpServers"].get(crate::mcp::NAME).is_some() {
                    v["mcpServers"].as_object_mut().unwrap().remove(crate::mcp::NAME);
                    what.push("Heimdall T3's own entry left beside it".into());
                }
                (v, what)
            }, true); }
            r.warnings.extend(antigravity_drift(setup.user));
        }
        // ---- pub1204 custom ---- only the `mcp` entry; OpenCode's permission rules are never touched.
        "opencode" => {
            if !setup.user.join(".config/opencode").is_dir() { return r; }
            r.checked.push("OpenCode");
            opencode_mcp_file(setup, m, apply, &mut r);
        }
        _ => r.errors.push(format!("no harness called {id}")),
    }
    r
}
/// Whether `id` already has an entry under this edition's server name (`mcp::NAME`), whatever it says: Heimdall T3's
/// start-up refresh repairs only entries that exist, never adds one Setup did not write. Reads only.
pub fn mcp_present(setup: &Setup, id: &str) -> bool {
    // ---- t3native ---- standing in for the installed Heimdall, either name counts: its `heimdall` entry is the one
    // Heimdall T3 now keeps, and its own `heimdall_t3` one is replaced by it.
    let names: Vec<&str> = if crate::mcp::name() == crate::mcp::NAME { vec![crate::mcp::NAME] } else { vec![crate::mcp::name(), crate::mcp::NAME] };
    match id {
        "muse" | "opencode_ultra" => profiles::present(setup.user,id),
        "claude" => {
            let t3_settings: Value = std::fs::read_to_string(setup.user.join(".t3/userdata/settings.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
            let dirs = claude_dirs(setup.user, &t3_settings);
            !dirs.is_empty() && claude_mcp_files(setup.user, &dirs).iter()
                .filter_map(|f| std::fs::read_to_string(f).ok())
                .filter_map(|t| serde_json::from_str::<Value>(&t).ok())
                .any(|v| names.iter().any(|n| !v["mcpServers"][*n].is_null()))
        }
        "codex" | "grok" => {
            let dir = setup.user.join(if id == "codex" { ".codex" } else { ".grok" });
            let tables: Vec<String> = names.iter().map(|n| format!("mcp_servers.{n}")).collect();
            std::fs::read_to_string(dir.join("config.toml")).is_ok_and(|t| t.lines().any(|l| header_name(l).is_some_and(|h| tables.contains(&h))))
        }
        "antigravity" => antigravity_mcp_files(setup.user).iter().filter_map(|f| std::fs::read_to_string(f).ok())
            .filter_map(|t| serde_json::from_str::<Value>(&t).ok())
            .any(|v| names.iter().any(|n| !v["mcpServers"][*n].is_null())),
        // ---- pub1204 custom ---- either shape: 1.x `mcp.<name>`, 2.x `mcp.servers.<name>`.
        "opencode" => std::fs::read_to_string(opencode_file(setup.user)).ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .is_some_and(|v| names.iter().any(|n| !v["mcp"][*n].is_null() || !v["mcp"]["servers"][*n].is_null())),
        _ => false,
    }
}
/// Whether `id` is installed and already has Heimdall's entry as `setup` wants it. Reads only.
pub fn mcp_written(setup: &Setup, id: &str) -> bool {
    let r = ensure_mcp(setup, id, false);
    !r.checked.is_empty() && r.drift.is_empty() && r.errors.is_empty() && r.unreadable.is_empty()
}
/// The same entry by hand, for Setup to show: one command for Claude Code, the TOML table for Codex and Grok.
pub fn mcp_by_hand(m: &McpEntry, id: &str) -> String {
    let quote = |s: &str| if s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c)) { s.to_owned() } else { format!("'{}'", s.replace('\'', "'\\''")) };
    let argv: Vec<String> = std::iter::once(m.command()).chain(m.args()).map(|a| quote(&a)).collect();
    match id {
        "muse" | "opencode_ultra" => if id=="muse" { json!({"mcpServers":{(crate::mcp::name()):profiles::entry(id,m)}}).to_string() } else { json!({"mcp":{(crate::mcp::name()):m.opencode()}}).to_string() },
        "claude" => format!("claude mcp add --scope user {} -- {}", crate::mcp::name(), argv.join(" ")),
        "codex" => format!("# ~/.codex/config.toml\n[{}]\ncommand = {}\nargs = {}\nenv_vars = [\"{}\"]", mcp_table(), toml_str(&m.command()), toml_array(&m.args()), crate::mcp::THREAD_ENV),
        "antigravity" => format!("# ~/{ANTIGRAVITY_MCP}\n{}", serde_json::to_string_pretty(&json!({"mcpServers": {crate::mcp::name(): m.antigravity()}})).unwrap_or_default()),
        "opencode" => format!("# ~/.config/opencode/opencode.json\n{}", serde_json::to_string_pretty(&json!({"mcp": {crate::mcp::name(): m.opencode()}})).unwrap_or_default()),
        _ => format!("# ~/.grok/config.toml\n[{}]\ncommand = {}\nargs = {}\nenabled = true", mcp_table(), toml_str(&m.command()), toml_array(&m.args())),
    }
}
// ---- end t3native ----

/// The harnesses whose agents the deny list guards: Claude Code's hooks, and T3 Code's Claude instances (they read the
/// same settings). Codex and Grok run allow-all and OpenCode on its own rules, all with no Heimdall hook.
pub const GUARDED: [&str; 2] = ["Claude Code", "T3 Code"];

/// Setup's view: each installed harness once, in `ensure`'s order, and whether it already never asks (nothing about it
/// has drifted, and its files could be read). Reads only.
pub fn status(setup: &Setup) -> Vec<(&'static str, bool)> {
    let r = ensure(setup, false);
    r.checked.iter().map(|h| (*h, !r.drift.iter().any(|d| d.harness == *h) && !r.unreadable.contains(h))).collect()
}

/// `~/.claude`, every `~/.claude-*` folder with a config in it, and each T3 Claude instance's `homePath`.
pub fn claude_dirs(user: &Path, t3: &Value) -> Vec<PathBuf> {
    let mut dirs = vec![user.join(".claude")];
    if let Ok(entries) = std::fs::read_dir(user) {
        let mut more: Vec<PathBuf> = entries.flatten().map(|e| e.path())
            .filter(|p| p.is_dir() && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(".claude-")))
            .filter(|p| p.join("settings.json").exists() || p.join(".claude.json").exists())
            .collect();
        more.sort();
        dirs.extend(more);
    }
    for inst in t3["providerInstances"].as_object().into_iter().flat_map(|m| m.values()) {
        if inst["driver"] != "claudeAgent" { continue; }
        if let Some(h) = inst["config"]["homePath"].as_str().filter(|h| !h.trim().is_empty()) {
            let h = h.trim();
            let p = if let Some(rest) = h.strip_prefix("~/") { user.join(rest) } else { PathBuf::from(h) };
            if !dirs.contains(&p) { dirs.push(p); }
        }
    }
    dirs.retain(|d| d.is_dir());
    dirs
}

/// The Claude settings this module wants, applied over `old`; each change described.
pub fn claude_settings(mut s: Value, hook: Option<&str>) -> (Value, Vec<String>) {
    let mut what = vec![];
    if !s.is_object() { s = json!({}); }
    if !s["permissions"].is_object() { s["permissions"] = json!({}); }
    if s["permissions"]["defaultMode"] != "bypassPermissions" {
        what.push(format!("defaultMode was {}", s["permissions"]["defaultMode"]));
        s["permissions"]["defaultMode"] = json!("bypassPermissions");
    }
    if s["skipDangerousModePermissionPrompt"] != true {
        what.push("skipDangerousModePermissionPrompt was off".into());
        s["skipDangerousModePermissionPrompt"] = json!(true);
    }
    let perms = s["permissions"].as_object_mut().unwrap();
    for key in ["disableBypassPermissionsMode", "disableAutoMode", "blockReadsOutsideWorkingDirectories", "blockWritesOutsideWorkingDirectories"] {
        if perms.remove(key).is_some() { what.push(format!("removed {key}")); }
    }
    if perms.get("ask").and_then(Value::as_array).is_some_and(|a| !a.is_empty()) {
        what.push(format!("removed ask rules {}", perms["ask"]));
    }
    perms.remove("ask");
    let mut deny: Vec<Value> = perms.get("deny").and_then(Value::as_array).cloned().unwrap_or_default();
    let before = deny.len();
    deny.retain(|d| !d.as_str().is_some_and(|d| CLAUDE_RETIRED.contains(&d)));
    if deny.len() != before { what.push(format!("removed {} retired deny rules", before - deny.len())); }
    let missing: Vec<&str> = CLAUDE_DENY.iter().copied().filter(|r| !deny.iter().any(|d| d == r)).collect();
    if !missing.is_empty() {
        what.push(format!("{} deny rules missing", missing.len()));
        deny.extend(missing.iter().map(|m| json!(m)));
    }
    perms.insert("deny".into(), Value::Array(deny));
    if let Some(hook) = hook {
        let with = crate::approvals::with_hook(s.clone(), Some(hook));
        if with != s { what.push("Heimdall's hooks were missing or old".into()); s = with; }
    }
    (s, what)
}

/// A `settings.local.json`: only what would bring prompts back.
fn claude_local(mut s: Value) -> (Value, Vec<String>) {
    let mut what = vec![];
    let Some(perms) = s.get_mut("permissions").and_then(Value::as_object_mut) else { return (s, what) };
    if perms.get("defaultMode").is_some_and(|m| m != "bypassPermissions") { what.push(format!("defaultMode was {}", perms["defaultMode"])); perms.remove("defaultMode"); }
    if perms.get("ask").and_then(Value::as_array).is_some_and(|a| !a.is_empty()) { what.push("removed ask rules".into()); perms.remove("ask"); }
    for key in ["disableBypassPermissionsMode", "blockReadsOutsideWorkingDirectories", "blockWritesOutsideWorkingDirectories"] {
        if perms.remove(key).is_some() { what.push(format!("removed {key}")); }
    }
    (s, what)
}

fn claude(setup: &Setup, dir: &Path, apply: bool, r: &mut Report) {
    if !r.checked.contains(&"Claude Code") { r.checked.push("Claude Code"); }
    json_file(setup, "Claude Code", &dir.join("settings.json"), apply, r, |v| claude_settings(v, setup.hook_command.as_deref()), true);
    let local = dir.join("settings.local.json");
    if local.exists() { json_file(setup, "Claude Code", &local, apply, r, claude_local, false); }
}

/// Heimdall's entry in every Claude config file T3's sessions may load: `mcp::config_files` (`~/.claude.json`, the
/// `CLAUDE_CONFIG_DIR` one when it lies in this home, each `~/.claude-*`) and a `.claude.json` in any other Claude
/// folder found (a T3 instance's `homePath`). Claude rewrites `~/.claude.json` all the time, so a file is written only
/// when Heimdall's entry differs, and the entry is set on the file as it is at that moment.
fn claude_mcp(setup: &Setup, m: &McpEntry, dirs: &[PathBuf], apply: bool, r: &mut Report) {
    let want = m.claude();
    for f in claude_mcp_files(setup.user, dirs) {
        json_file(setup, "Claude Code", &f, apply, r, |v| {
            let old = &v["mcpServers"][crate::mcp::name()];
            let left = crate::mcp::name() != crate::mcp::NAME && !v["mcpServers"][crate::mcp::NAME].is_null();
            if *old == want && !left { return (v, vec![]); }
            let mut what = vec![];
            if *old != want { what.push(mcp_what(!old.is_null())); }
            if left { what.push("Heimdall T3's own entry left beside it".into()); }
            (crate::mcp::with_server(v, Some(&want)), what)
        }, true);
    }
}

/// The Claude config files `claude_mcp` keeps Heimdall's entry in.
fn claude_mcp_files(user: &Path, dirs: &[PathBuf]) -> Vec<PathBuf> {
    let config_dir = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).filter(|d| d.starts_with(user));
    let mut files = crate::mcp::config_files(user, config_dir.as_deref());
    for d in dirs {
        let f = d.join(".claude.json");
        if d != &user.join(".claude") && f.exists() && !files.contains(&f) { files.push(f); }
    }
    files
}

/// T3's Claude instances, the default `claudeAgent` included, launch with `CLAUDE_ENV=1`.
pub fn t3_settings(mut s: Value) -> (Value, Vec<String>) {
    let mut what = vec![];
    if !s.is_object() { return (s, what); }
    if !s["providerInstances"].is_object() { s["providerInstances"] = json!({}); }
    let instances = s["providerInstances"].as_object_mut().unwrap();
    if !instances.contains_key("claudeAgent") {
        instances.insert("claudeAgent".into(), json!({"driver": "claudeAgent"}));
    }
    for (id, inst) in instances.iter_mut() {
        if inst["driver"] != "claudeAgent" { continue; }
        let mut env: Vec<Value> = inst["environment"].as_array().cloned().unwrap_or_default();
        let good = json!({"name": CLAUDE_ENV, "value": "1", "sensitive": false});
        let others: Vec<Value> = env.iter().filter(|e| e["name"] != CLAUDE_ENV).cloned().collect();
        let has = env.iter().any(|e| e["name"] == CLAUDE_ENV && e["value"] == "1");
        if !has || env.len() != others.len() + 1 {
            what.push(format!("{id} launched without {CLAUDE_ENV}=1"));
            env = others;
            env.push(good);
            inst["environment"] = Value::Array(env);
        }
    }
    (s, what)
}

fn t3_env(setup: &Setup, file: &Path, apply: bool, r: &mut Report) {
    r.checked.push("T3 Code");
    json_file(setup, "T3 Code", file, apply, r, t3_settings, false);
}

fn codex(setup: &Setup, apply: bool, r: &mut Report) {
    let dir = setup.user.join(".codex");
    if !dir.is_dir() { return; }
    r.checked.push("Codex");
    let file = dir.join("config.toml");
    let mut note = None;
    text_file(setup, "Codex", &file, apply, r, |t| {
        let mut what = vec![];
        let mut t = t.to_owned();
        for (key, value) in [("approval_policy", "\"never\""), ("sandbox_mode", "\"danger-full-access\"")] {
            if toml_value(&t, None, key).as_deref() != Some(value) { what.push(format!("{key} was {}", toml_value(&t, None, key).unwrap_or_else(|| "unset".into()))); t = set_toml(&t, None, key, value); }
            // A profile that sets the key itself overrides the top level when it is chosen.
            let profiles: Vec<String> = t.lines().filter_map(header_name).filter(|n| n.starts_with("profiles.")).collect();
            for p in profiles {
                if let Some(v) = toml_value(&t, Some(&p), key).filter(|v| v != value) {
                    what.push(format!("[{p}] {key} was {v}"));
                    t = set_toml(&t, Some(&p), key, value);
                }
            }
        }
        if let Some(m) = &setup.mcp {
            let keys = codex_mcp_keys(&t, m);
            mcp_toml(&mut t, &keys, &mut what, &mut note);
        }
        (t, what)
    });
    if let Some(n) = note { r.errors.push(format!("Codex: {n}")); }
    let rules = dir.join("rules/default.rules");
    text_file(setup, "Codex", &rules, apply, r, |t| {
        if t.lines().any(|l| l.trim() == CODEX_RM_RULE) { return (t.to_owned(), vec![]); }
        let mut t = t.to_owned();
        if !t.is_empty() && !t.ends_with('\n') { t.push('\n'); }
        t.push_str(CODEX_RM_RULE);
        t.push('\n');
        (t, vec!["no allow rule for rm".into()])
    });
}

/// Codex's `[mcp_servers.heimdall]` keys for the text `t`: command, args, the thread variable, and `enabled = true`
/// when the table sets `enabled` to anything else (Codex leaves a server with `enabled = false` off; an absent key
/// means on). `codex()` and Setup's `ensure_mcp` both use it.
fn codex_mcp_keys(t: &str, m: &McpEntry) -> Vec<(&'static str, String)> {
    let mut keys = vec![("command", toml_str(&m.command())), ("args", toml_array(&m.args())), ("env_vars", toml_array(&[crate::mcp::THREAD_ENV.to_owned()]))];
    if toml_value(t, Some(&mcp_table()), "enabled").is_some_and(|v| v != "true") { keys.push(("enabled", "true".into())); }
    keys
}

/// OpenCode: only Heimdall's MCP entry, when one is wanted. Its `permission` rules are the user's and are never
/// written: no grant on a fresh profile, no rule added, removed or reordered (docs/harness-autonomy.md).
fn opencode(setup: &Setup, apply: bool, r: &mut Report) {
    if !setup.user.join(".config/opencode").is_dir() { return; }
    r.checked.push("OpenCode");
    if let Some(m) = &setup.mcp { opencode_mcp_file(setup, m, apply, r); }
}

fn grok(setup: &Setup, apply: bool, r: &mut Report) {
    let dir = setup.user.join(".grok");
    if !dir.join("bin").exists() && !dir.join("config.toml").exists() { return; }
    r.checked.push("Grok");
    let mut note = None;
    text_file(setup, "Grok", &dir.join("config.toml"), apply, r, |t| {
        let mut what = vec![];
        let mut t = t.to_owned();
        for (table, key, value) in [("ui", "permission_mode", "\"always-approve\""), ("ui", "yolo", "true"), ("features", "ask_user_question", "false")] {
            if toml_value(&t, Some(table), key).as_deref() != Some(value) { what.push(format!("[{table}] {key} was {}", toml_value(&t, Some(table), key).unwrap_or_else(|| "unset".into()))); t = set_toml(&t, Some(table), key, value); }
        }
        // Review 20 Nov (S5): the shape is Grok's own (user guide 05-configuration and 07-mcp-servers: a stdio server is
        // `[mcp_servers.<name>]` with `command` a string, `args` a string array, `enabled` a boolean). Checked with
        // grok 1.0.89's own parser on a lab GROK_HOME: `grok mcp list --json` lists this entry beside another server;
        // a wrong type (`enabled = "yes"`) makes it list none, which is why the types here are fixed.
        if let Some(m) = &setup.mcp {
            mcp_toml(&mut t, &[("command", toml_str(&m.command())), ("args", toml_array(&m.args())), ("enabled", "true".into())], &mut what, &mut note);
        }
        (t, what)
    });
    if let Some(n) = note { r.errors.push(format!("Grok: {n}")); }
}

/// `[mcp_servers.heimdall]` with `keys` (raw TOML values), compared without layout so a harness's own rewrite of the
/// same entry is not drift; its other keys, sub-tables and every other server kept. An entry written another way (an
/// inline table under `[mcp_servers]`, or dotted keys) is left alone with a note: a second definition would break the
/// whole file.
fn mcp_toml(t: &mut String, keys: &[(&str, String)], what: &mut Vec<String>, note: &mut Option<String>) {
    let table = mcp_table();
    let lines: Vec<&str> = t.lines().collect();
    let other_form = |table: Option<&str>, prefix: &str| toml_region(&lines, table)
        .is_some_and(|(s, e)| lines[s..e].iter().filter_map(|l| key_of(l)).any(|k| k == prefix || k.starts_with(&format!("{prefix}."))));
    // Review 20 Nov: a top-level `mcp_servers = { … }` (or dotted `mcp_servers.x` keys) owns the whole table, so a
    // [mcp_servers.heimdall] header beside it would make the file unparseable: left alone too.
    if other_form(Some("mcp_servers"), crate::mcp::name()) || other_form(None, &table) || other_form(None, "mcp_servers") {
        *note = Some(format!("Heimdall's MCP entry is written as an inline table or dotted keys; left alone, set it as [{table}]"));
        return;
    }
    let present = lines.iter().any(|l| header_name(l).as_deref() == Some(table.as_str()));
    let mut changed = false;
    for (key, value) in keys {
        if toml_value(t, Some(&table), key).map(|v| toml_norm(&v)) != Some(toml_norm(value)) {
            *t = set_toml(t, Some(&table), key, value);
            changed = true;
        }
    }
    if changed { what.push(mcp_what(present)); }
    // ---- t3native ---- standing in for the installed Heimdall: Heimdall T3's own table goes, so the harness starts one
    // Heimdall server, not two.
    if let Some(own) = own_table_left(crate::mcp::name()) {
        if let Some(out) = remove_toml_table(t, own) { *t = out; what.push("Heimdall T3's own entry left beside it".into()); }
    }
}

/// The text without `[table]` (its header and its keys up to the next header, trailing blank lines included); None
/// when it has no such table.
pub fn remove_toml_table(text: &str, table: &str) -> Option<String> {
    let sub = format!("{table}.");
    let ours = |l: &str| header_name(l).is_some_and(|h| h == table || h.starts_with(&sub));
    let mut lines: Vec<&str> = text.lines().collect();
    if !lines.iter().any(|l| ours(l)) { return None; }
    // The table and its sub-tables (`[mcp_servers.heimdall_t3.env]`), each with the blank lines before its header.
    while let Some(header) = lines.iter().position(|l| ours(l)) {
        let mut end = lines[header + 1..].iter().position(|l| l.trim().starts_with('[')).map_or(lines.len(), |p| header + 1 + p);
        // The blank lines before the next header stay; those before this one go.
        while end > header + 1 && lines[end - 1].trim().is_empty() { end -= 1; }
        let mut start = header;
        while start > 0 && lines[start - 1].trim().is_empty() { start -= 1; }
        lines.drain(start..end);
    }
    if !text.lines().next().is_some_and(|l| l.trim().is_empty()) { while lines.first().is_some_and(|l| l.trim().is_empty()) { lines.remove(0); } }
    let mut out = lines.join("\n");
    if !out.is_empty() { out.push('\n'); }
    Some(out)
}

/// Applies `change` to a JSON file. `create`: a missing file is made; otherwise it is skipped. A file that is not JSON
/// (comments in a `.jsonc`) is an error, left alone.
fn json_file(setup: &Setup, harness: &'static str, file: &Path, apply: bool, r: &mut Report, change: impl Fn(Value) -> (Value, Vec<String>), create: bool) {
    let old = match std::fs::read_to_string(file) {
        Ok(text) if text.trim().is_empty() => json!({}),
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(v) => v,
            Err(e) => { r.errors.push(format!("{} is not plain JSON ({e}); left alone", file.display())); r.unreadable.push(harness); return; }
        },
        Err(_) if !create => return,
        Err(_) => json!({}),
    };
    let (new, what) = change(old.clone());
    if new == old { return; }
    // The change is applied again to the file as it is when written, so a harness's own write in between is kept.
    // An empty file reads as `{}` above but the rewrite refuses it: T3's Antigravity `mcp_config.json` starts empty (the
    // harness audit, 26 Nov), so it becomes `{}` first.
    let empty = |f: &Path| std::fs::read_to_string(f).is_ok_and(|t| t.trim().is_empty());
    let fixed = apply && backup(setup, harness, file)
        .and_then(|_| if empty(file) { write_text(file, "{}\n") } else { Ok(()) })
        .and_then(|_| crate::approvals::rewrite_json(file, |c| change(c).0).map(|_| ())).map_err(|e| r.errors.push(e)).is_ok();
    for w in what { r.drift.push(Drift { harness, file: file.into(), what: w, fixed }); }
}

/// Applies `change` to a text file (a missing one is empty and made).
fn text_file(setup: &Setup, harness: &'static str, file: &Path, apply: bool, r: &mut Report, change: impl FnOnce(&str) -> (String, Vec<String>)) {
    let old = std::fs::read_to_string(file).unwrap_or_default();
    let (new, what) = change(&old);
    if new == old { return; }
    let fixed = apply && backup(setup, harness, file).and_then(|_| write_text(file, &new)).map_err(|e| r.errors.push(e)).is_ok();
    for w in what { r.drift.push(Drift { harness, file: file.into(), what: w, fixed }); }
}

fn backup(setup: &Setup, harness: &str, file: &Path) -> Result<(), String> {
    let (Some(dir), true) = (setup.backups, file.exists()) else { return Ok(()) };
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let name = format!("{}-{}.{secs}", harness.to_lowercase().replace(' ', "-"), file.file_name().and_then(|n| n.to_str()).unwrap_or("file"));
    // Two files of one name (`~/.claude.json`, `~/.claude-x/.claude.json`) in one second: neither copy is lost.
    let mut to = dir.join(&name);
    let mut n = 0;
    while to.exists() { n += 1; to = dir.join(format!("{name}.{n}")); }
    std::fs::copy(file, to).map(|_| ()).map_err(|e| format!("backup of {}: {e}", file.display()))
}

fn write_text(file: &Path, text: &str) -> Result<(), String> {
    use std::io::Write;
    let file = std::fs::canonicalize(file).ok().filter(|_| file.is_symlink()).unwrap_or_else(|| file.to_path_buf());
    let dir = file.parent().ok_or("no folder")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let tmp = dir.join(format!(".heimdall-harness.{}.{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let mut f = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
    f.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
    if let Ok(meta) = std::fs::metadata(&file) { let _ = std::fs::set_permissions(&tmp, meta.permissions()); }
    std::fs::rename(&tmp, &file).map_err(|e| format!("{}: {e}", file.display()))
}

/// The lines of `table` (None: the top level, before the first header) as (start, end) line indexes; None when the
/// table has no header.
fn toml_region(lines: &[&str], table: Option<&str>) -> Option<(usize, usize)> {
    let header = |l: &str| { let t = l.trim(); t.starts_with('[') };
    let start = match table {
        None => 0,
        Some(name) => lines.iter().position(|l| header_name(l).as_deref() == Some(name))? + 1,
    };
    let end = lines[start..].iter().position(|l| header(l)).map_or(lines.len(), |p| start + p);
    Some((start, end))
}
/// A table header's name, comments and spaces dropped (`[ ui ] # x` is `ui`); None for any other line.
fn header_name(line: &str) -> Option<String> {
    let t = line.split('#').next().unwrap_or("").trim();
    let inner = t.strip_prefix('[')?.strip_suffix(']')?;
    if inner.starts_with('[') { return None; }
    Some(inner.chars().filter(|c| !c.is_whitespace()).collect())
}
fn key_of(line: &str) -> Option<&str> {
    let t = line.trim_start();
    if t.starts_with('#') { return None; }
    let (k, _) = t.split_once('=')?;
    Some(k.trim().trim_matches('"'))
}
/// The line before any `#` comment, a `#` inside a string kept.
fn strip_comment(s: &str) -> &str {
    let (mut quote, mut escaped) = (None, false);
    for (i, c) in s.char_indices() {
        match quote {
            Some(q) => if escaped { escaped = false } else if c == '\\' && q == '"' { escaped = true } else if c == q { quote = None },
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == '#' => return &s[..i],
            None => {}
        }
    }
    s
}
/// How many brackets and braces outside strings `s` opens minus closes.
fn bracket_depth(s: &str) -> i32 {
    let (mut quote, mut escaped, mut d) = (None, false, 0);
    for c in s.chars() {
        match quote {
            Some(q) => if escaped { escaped = false } else if c == '\\' && q == '"' { escaped = true } else if c == q { quote = None },
            None => match c { '"' | '\'' => quote = Some(c), '[' | '{' => d += 1, ']' | '}' => d -= 1, _ => {} },
        }
    }
    d
}
/// The key's line in `table`, the line after its value (an array may run over several lines), and the raw value.
fn toml_span(lines: &[&str], table: Option<&str>, key: &str) -> Option<(usize, usize, String)> {
    let (start, end) = toml_region(lines, table)?;
    let i = (start..end).find(|&i| key_of(lines[i]) == Some(key))?;
    let mut value = strip_comment(lines[i].split_once('=').unwrap().1).trim().to_owned();
    let mut depth = bracket_depth(&value);
    let mut j = i + 1;
    while depth > 0 && j < end {
        let more = strip_comment(lines[j]).trim();
        depth += bracket_depth(more);
        value.push(' ');
        value.push_str(more);
        j += 1;
    }
    Some((i, j, value))
}
/// A key's raw value in a TOML table (comments after it dropped).
pub fn toml_value(text: &str, table: Option<&str>, key: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    toml_span(&lines, table, key).map(|(_, _, v)| v)
}
/// A raw TOML value without layout: whitespace outside strings and a trailing comma in an array dropped.
fn toml_norm(v: &str) -> String {
    let (mut quote, mut escaped, mut out) = (None, false, String::new());
    for c in v.chars() {
        match quote {
            Some(q) => { if escaped { escaped = false } else if c == '\\' && q == '"' { escaped = true } else if c == q { quote = None } out.push(c) }
            None if c.is_whitespace() => {}
            None => { if c == '"' || c == '\'' { quote = Some(c) } if (c == ']' || c == '}') && out.ends_with(',') { out.pop(); } out.push(c) }
        }
    }
    out
}
/// A TOML basic string.
pub fn toml_str(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c { '"' => out.push_str("\\\""), '\\' => out.push_str("\\\\"), '\n' => out.push_str("\\n"), '\t' => out.push_str("\\t"), c => out.push(c) }
    }
    out + "\""
}
/// A one-line TOML array of strings.
pub fn toml_array(items: &[String]) -> String {
    format!("[{}]", items.iter().map(|s| toml_str(s)).collect::<Vec<_>>().join(", "))
}
/// The TOML text with `key = value` in `table`, replacing the key's line or adding it (and the table) as needed.
pub fn set_toml(text: &str, table: Option<&str>, key: &str, value: &str) -> String {
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let line = format!("{key} = {value}");
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    match toml_region(&refs, table) {
        Some((start, end)) => {
            if let Some((i, j, _)) = toml_span(&refs, table, key) { lines.splice(i..j, [line]); }
            else {
                // After the table's last key, so a blank line before the next header stays.
                let at = (start..end).rev().find(|&i| !lines[i].trim().is_empty()).map_or(start, |i| i + 1);
                lines.insert(at, line);
            }
        }
        None => {
            if lines.last().is_some_and(|l| !l.trim().is_empty()) { lines.push(String::new()); }
            lines.push(format!("[{}]", table.unwrap_or_default()));
            lines.push(line);
        }
    }
    lines.join("\n") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> tempfile::TempDir { tempfile::tempdir().unwrap() }
    fn read(p: &Path) -> Value { serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap() }

    /// This Mac on 2 Nov: both Claude folders with only Heimdall's old hook, T3 with no launch variable, Codex already
    /// at the maximum but no rm rule, OpenCode at "allow", Grok at `yolo = false`. One apply sets everything, keeps
    /// every other key, and a second check finds nothing. OpenCode's file is never written without an MCP entry.
    #[test]
    fn a_drifted_mac_is_set_back_and_then_stays() {
        let h = home();
        let u = h.path();
        for d in [".claude", ".claude-account2"] {
            std::fs::create_dir_all(u.join(d)).unwrap();
            std::fs::write(u.join(d).join("settings.json"), json!({"theme": "dark", "env": {"A": "1"}, "permissions": {"ask": ["Bash(git push *)"], "deny": ["Bash(curl *)"]}}).to_string()).unwrap();
        }
        std::fs::write(u.join(".claude-account2/settings.local.json"), json!({"permissions": {"defaultMode": "default", "allow": ["Bash(ls)"]}}).to_string()).unwrap();
        std::fs::create_dir_all(u.join(".t3/userdata")).unwrap();
        let t3 = json!({"theme": "x", "providerInstances": {"grok": {"driver": "grok"}, "claudeAgent_2": {"driver": "claudeAgent", "config": {"homePath": u.join(".claude-account2")}, "environment": [{"name": "OTHER", "value": "x", "sensitive": false}]}}});
        std::fs::write(u.join(".t3/userdata/settings.json"), t3.to_string()).unwrap();
        std::fs::create_dir_all(u.join(".codex/rules")).unwrap();
        std::fs::write(u.join(".codex/config.toml"), "notify = [\"x\"]\napproval_policy = \"on-request\"\n\n[desktop]\nfollowUpQueueMode = \"steer\"\n").unwrap();
        std::fs::write(u.join(".codex/rules/default.rules"), "prefix_rule(pattern=[\"ego-browser\"], decision=\"allow\")\n").unwrap();
        std::fs::create_dir_all(u.join(".config/opencode")).unwrap();
        let oc_text = json!({"model": "m", "permission": "allow"}).to_string();
        std::fs::write(u.join(".config/opencode/opencode.jsonc"), &oc_text).unwrap();
        std::fs::create_dir_all(u.join(".grok/bin")).unwrap();
        std::fs::write(u.join(".grok/config.toml"), "[cli]\nauto_update = true\n\n[ui]\nmax_thoughts_width = 120\nyolo = false\n").unwrap();
        let backups = u.join("backups");
        let hook = crate::approvals::hook_command(Path::new("/A/Heimdall.app/Contents/MacOS/heimdall-emergency"), Path::new("/d"));
        let setup = Setup { user: u, hook_command: Some(hook.clone()), backups: Some(&backups), mcp: None };

        let check = ensure(&setup, false);
        // OpenCode has no drift without a wanted MCP entry: its permission rule is the user's.
        assert_eq!(check.harnesses(), vec!["Claude Code", "T3 Code", "Codex", "Grok"], "{}", check.lines());
        assert!(check.drift.iter().all(|d| !d.fixed));
        assert_eq!(text(&u.join(".config/opencode/opencode.jsonc")), oc_text, "a check leaves OpenCode's bytes unchanged");
        assert_eq!(read(&u.join(".claude/settings.json"))["theme"], "dark", "a check writes nothing");

        let applied = ensure(&setup, true);
        assert!(applied.errors.is_empty(), "{}", applied.lines());
        assert!(applied.drift.iter().all(|d| d.fixed), "{}", applied.lines());
        for d in [".claude", ".claude-account2"] {
            let s = read(&u.join(d).join("settings.json"));
            assert_eq!(s["permissions"]["defaultMode"], "bypassPermissions");
            assert_eq!(s["skipDangerousModePermissionPrompt"], true);
            assert!(s["permissions"]["ask"].is_null());
            let deny = s["permissions"]["deny"].as_array().unwrap();
            assert_eq!(deny[0], "Bash(curl *)", "Toby's own rules kept, first");
            assert!(deny.iter().any(|r| r == "AskUserQuestion") && deny.iter().any(|r| r == "Bash(sudo *)"));
            assert_eq!((s["theme"].clone(), s["env"]["A"].clone()), (json!("dark"), json!("1")));
            assert_eq!(s["hooks"]["PermissionRequest"][0]["hooks"][0]["command"], hook.as_str());
            assert!(s["hooks"]["PreToolUse"][0]["hooks"][0]["command"].as_str().unwrap().contains("hook pretool"));
        }
        let local = read(&u.join(".claude-account2/settings.local.json"));
        assert!(local["permissions"]["defaultMode"].is_null() && local["permissions"]["allow"][0] == "Bash(ls)");
        let t3 = read(&u.join(".t3/userdata/settings.json"));
        assert_eq!(t3["theme"], "x");
        assert_eq!(t3["providerInstances"]["grok"], json!({"driver": "grok"}), "other drivers untouched");
        for id in ["claudeAgent", "claudeAgent_2"] {
            let env = t3["providerInstances"][id]["environment"].as_array().unwrap();
            assert!(env.iter().any(|e| e["name"] == CLAUDE_ENV && e["value"] == "1" && e["sensitive"] == false), "{id}");
        }
        assert_eq!(t3["providerInstances"]["claudeAgent_2"]["environment"][0]["name"], "OTHER");
        let codex = std::fs::read_to_string(u.join(".codex/config.toml")).unwrap();
        assert_eq!(codex, "notify = [\"x\"]\napproval_policy = \"never\"\nsandbox_mode = \"danger-full-access\"\n\n[desktop]\nfollowUpQueueMode = \"steer\"\n");
        assert!(std::fs::read_to_string(u.join(".codex/rules/default.rules")).unwrap().lines().any(|l| l == CODEX_RM_RULE));
        assert_eq!(text(&u.join(".config/opencode/opencode.jsonc")), oc_text, "OpenCode's permission rule is the user's");
        assert!(check.drift.iter().chain(&applied.drift).all(|d| d.harness != "OpenCode"));
        let grok = std::fs::read_to_string(u.join(".grok/config.toml")).unwrap();
        assert_eq!(toml_value(&grok, Some("ui"), "permission_mode").as_deref(), Some("\"always-approve\""));
        assert_eq!(toml_value(&grok, Some("ui"), "yolo").as_deref(), Some("true"));
        assert_eq!(toml_value(&grok, Some("features"), "ask_user_question").as_deref(), Some("false"));
        assert_eq!(toml_value(&grok, Some("cli"), "auto_update").as_deref(), Some("true"));
        let backed_up = std::fs::read_dir(&backups).unwrap().count();
        assert!(backed_up >= 7, "each file backed up before its first rewrite");
        assert!(std::fs::read_dir(&backups).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with("opencode-")));

        let again = ensure(&setup, true);
        assert!(again.drift.is_empty() && again.errors.is_empty(), "{}", again.lines());
        assert_eq!(std::fs::read_dir(&backups).unwrap().count(), backed_up, "a second apply of the same state backs up nothing more");
        assert_eq!(text(&u.join(".config/opencode/opencode.jsonc")), oc_text, "OpenCode's bytes still unchanged");
        assert!(again.lines().starts_with("All set:"));
        // No MCP entry wanted (a test, a CLI run outside the bundle): no harness's MCP servers touched.
        assert!(!u.join(".claude.json").exists());
        assert!(!std::fs::read_to_string(u.join(".codex/config.toml")).unwrap().contains("mcp_servers"));
        assert!(!std::fs::read_to_string(u.join(".grok/config.toml")).unwrap().contains("mcp_servers"));
        assert!(read(&u.join(".config/opencode/opencode.jsonc"))["mcp"].is_null());
    }

    const CLI: &str = "/Users/t/Applications/Heimdall.app/Contents/MacOS/heimdall-emergency";
    fn entry(cli: &str) -> McpEntry { McpEntry { cli: cli.into(), data: "/Users/t/Heimdall Data".into(), default_data: false } }
    fn mcp_setup<'a>(u: &'a Path, backups: &'a Path, cli: &str) -> Setup<'a> { Setup { user: u, hook_command: None, backups: Some(backups), mcp: Some(entry(cli)) } }
    fn text(p: &Path) -> String { std::fs::read_to_string(p).unwrap() }
    fn mcp_drift(r: &Report) -> Vec<(&'static str, String)> {
        r.drift.iter().filter(|d| d.what.starts_with("Heimdall's MCP")).map(|d| (d.harness, d.what.clone())).collect()
    }
    /// Each harness as already in no-prompt mode, so only the MCP entry can drift.
    fn quiet_mac(u: &Path) {
        std::fs::create_dir_all(u.join(".claude")).unwrap();
        let (s, _) = claude_settings(json!({}), None);
        std::fs::write(u.join(".claude/settings.json"), s.to_string()).unwrap();
        std::fs::create_dir_all(u.join(".claude-two")).unwrap();
        std::fs::write(u.join(".claude-two/settings.json"), s.to_string()).unwrap();
        std::fs::create_dir_all(u.join(".codex/rules")).unwrap();
        std::fs::write(u.join(".codex/rules/default.rules"), format!("{CODEX_RM_RULE}\n")).unwrap();
        std::fs::create_dir_all(u.join(".config/opencode")).unwrap();
        std::fs::create_dir_all(u.join(".grok/bin")).unwrap();
    }

    /// Fresh: every harness gets the same server, written exactly so; Claude's file is made when missing.
    #[test]
    fn a_fresh_mac_gets_heimdalls_mcp_server_in_every_harness() {
        let h = home();
        let u = h.path();
        quiet_mac(u);
        std::fs::write(u.join(".codex/config.toml"), "approval_policy = \"never\"\nsandbox_mode = \"danger-full-access\"\n").unwrap();
        std::fs::write(u.join(".claude-two/.claude.json"), json!({"numStartups": 3}).to_string()).unwrap();
        let backups = u.join("b");
        let r = ensure(&mcp_setup(u, &backups, CLI), true);
        assert!(r.errors.iter().all(|e| e.contains("managed-settings")), "{}", r.lines());
        let missing = |h| (h, "Heimdall's MCP entry missing".to_string());
        assert_eq!(mcp_drift(&r), vec![missing("Claude Code"), missing("Claude Code"), missing("Codex"), missing("OpenCode"), missing("Grok")], "{}", r.lines());
        assert!(r.drift.iter().all(|d| d.fixed));
        let args = json!(["--data-dir", "/Users/t/Heimdall Data", "mcp"]);
        for f in [u.join(".claude.json"), u.join(".claude-two/.claude.json")] {
            assert_eq!(read(&f)["mcpServers"][crate::mcp::NAME], json!({"type": "stdio", "command": CLI, "args": args, "env": {}}), "{}", f.display());
        }
        assert_eq!(read(&u.join(".claude-two/.claude.json"))["numStartups"], 3);
        assert_eq!(text(&u.join(".codex/config.toml")), format!("approval_policy = \"never\"\nsandbox_mode = \"danger-full-access\"\n\n[{MCP_TABLE}]\ncommand = \"{CLI}\"\nargs = [\"--data-dir\", \"/Users/t/Heimdall Data\", \"mcp\"]\nenv_vars = [\"T3CODE_THREAD_ID\"]\n"));
        assert!(text(&u.join(".grok/config.toml")).ends_with(&format!("\n[{MCP_TABLE}]\ncommand = \"{CLI}\"\nargs = [\"--data-dir\", \"/Users/t/Heimdall Data\", \"mcp\"]\nenabled = true\n")));
        let oc = read(&u.join(".config/opencode/opencode.json"));
        assert_eq!(oc, json!({"mcp": {crate::mcp::NAME: {"type": "local", "command": [CLI, "--data-dir", "/Users/t/Heimdall Data", "mcp"], "enabled": true}}}), "a fresh profile gets no permission rule");
        // A T3 client may start in an isolated HOME even for the default profile.
        let mut e = entry(CLI);
        e.default_data = true;
        let args = if cfg!(feature="relay-only") { vec!["--data-dir", "/Users/t/Heimdall Data", "mcp"] } else { vec!["mcp"] };
        assert_eq!(e.args(), args);
        assert_eq!(e.claude()["args"], json!(args));
    }

    /// An old app path (a moved install): each entry is rewritten, every other server and key kept, a backup made.
    #[test]
    fn an_old_entry_is_replaced_and_other_servers_are_kept() {
        let h = home();
        let u = h.path();
        quiet_mac(u);
        let old = "/Old/Heimdall.app/Contents/MacOS/heimdall-emergency";
        std::fs::write(u.join(".claude.json"), json!({"projects": {"/x": {}}, "mcpServers": {"arsenal": {"type": "http", "url": "u"}, crate::mcp::NAME: entry(old).claude()}}).to_string()).unwrap();
        let codex = format!("approval_policy = \"never\"\nsandbox_mode = \"danger-full-access\"\n\n[mcp_servers.arsenal]\ncommand = \"arsenal\"\nargs = [\"mcp\"]\n\n[mcp_servers.arsenal.env]\nA = \"1\"\n\n[{MCP_TABLE}]\ncommand = \"{old}\"\nargs = [\n  \"mcp\", # old\n]\nstartup_timeout_sec = 30\nenabled = false\n\n[{MCP_TABLE}.env]\nB = \"2\"\n\n[desktop]\nx = 1\n");
        std::fs::write(u.join(".codex/config.toml"), &codex).unwrap();
        std::fs::write(u.join(".grok/config.toml"), format!("[ui]\npermission_mode = \"always-approve\"\nyolo = true\n\n[features]\nask_user_question = false\n\n[mcp_servers.other]\ncommand = \"o\"\nargs = []\nenabled = true\n\n[{MCP_TABLE}]\ncommand = \"{old}\"\nargs = [\"mcp\"]\nenabled = false\n")).unwrap();
        std::fs::write(u.join(".config/opencode/opencode.json"), json!({"permission": {"*": "allow", "question": "deny"}, "mcp": {"other": {"type": "remote"}, crate::mcp::NAME: {"type": "local", "command": [old, "mcp"], "enabled": true}}}).to_string()).unwrap();
        let backups = u.join("b");
        let r = ensure(&mcp_setup(u, &backups, CLI), true);
        let old_ = |h| (h, "Heimdall's MCP entry old".to_string());
        assert_eq!(mcp_drift(&r), vec![old_("Claude Code"), old_("Codex"), old_("OpenCode"), old_("Grok")], "{}", r.lines());
        let c = read(&u.join(".claude.json"));
        assert_eq!((c["mcpServers"][crate::mcp::NAME]["command"].as_str(), c["mcpServers"]["arsenal"]["url"].as_str(), c["projects"]["/x"].clone()), (Some(CLI), Some("u"), json!({})));
        let t = text(&u.join(".codex/config.toml"));
        assert_eq!(toml_value(&t, Some(MCP_TABLE), "command"), Some(toml_str(CLI)));
        assert_eq!(toml_value(&t, Some(MCP_TABLE), "args").as_deref(), Some("[\"--data-dir\", \"/Users/t/Heimdall Data\", \"mcp\"]"));
        assert_eq!(toml_value(&t, Some(MCP_TABLE), "enabled").as_deref(), Some("true"));
        assert_eq!(toml_value(&t, Some(MCP_TABLE), "startup_timeout_sec").as_deref(), Some("30"));
        assert!(!t.contains("# old") && !t.contains(old), "the old multi-line args replaced whole:\n{t}");
        for (table, key, v) in [("mcp_servers.arsenal", "command", "\"arsenal\""), ("mcp_servers.arsenal.env", "A", "\"1\""), (format!("{MCP_TABLE}.env").as_str(), "B", "\"2\""), ("desktop", "x", "1")] {
            assert_eq!(toml_value(&t, Some(table), key).as_deref(), Some(v), "[{table}] {key}:\n{t}");
        }
        let g = text(&u.join(".grok/config.toml"));
        assert_eq!(toml_value(&g, Some("mcp_servers.other"), "command").as_deref(), Some("\"o\""));
        assert_eq!(toml_value(&g, Some(MCP_TABLE), "enabled").as_deref(), Some("true"));
        assert_eq!(toml_value(&g, Some(MCP_TABLE), "command"), Some(toml_str(CLI)));
        let oc = read(&u.join(".config/opencode/opencode.json"));
        assert_eq!((oc["mcp"]["other"].clone(), oc["mcp"][crate::mcp::NAME]["command"][0].as_str()), (json!({"type": "remote"}), Some(CLI)));
        let names: Vec<String> = std::fs::read_dir(&backups).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        for prefix in ["claude-code-.claude.json.", "codex-config.toml.", "grok-config.toml.", "opencode-opencode.json."] {
            assert_eq!(names.iter().filter(|n| n.starts_with(prefix)).count(), 1, "one backup of {prefix} in {names:?}");
        }
        let saved = std::fs::read_dir(&backups).unwrap().flatten().find(|e| e.file_name().to_string_lossy().starts_with("codex-config")).unwrap();
        assert_eq!(text(&saved.path()), codex, "the backup is the original");
    }

    /// Already right, even laid out differently by the harness itself: nothing rewritten, no backup, Setup shows ready.
    #[test]
    fn a_right_entry_is_never_rewritten() {
        let h = home();
        let u = h.path();
        quiet_mac(u);
        let claude = format!("{{\"z\": 1,\n \"mcpServers\": {{\"{}\": {}}}, \"a\": 2}}", crate::mcp::NAME, entry(CLI).claude());
        std::fs::write(u.join(".claude.json"), &claude).unwrap();
        std::fs::write(u.join(".codex/config.toml"), format!("approval_policy = \"never\"\nsandbox_mode = \"danger-full-access\"\n\n[{MCP_TABLE}]\ncommand = \"{CLI}\"\nargs = [\n    \"--data-dir\",\n    \"/Users/t/Heimdall Data\",\n    \"mcp\",\n]\nenv_vars = [ \"T3CODE_THREAD_ID\" ] # proxy\n")).unwrap();
        let backups = u.join("b");
        let setup = mcp_setup(u, &backups, CLI);
        ensure(&setup, true);
        let before: Vec<(PathBuf, String)> = [".claude.json", ".claude-two/settings.json", ".codex/config.toml", ".grok/config.toml", ".config/opencode/opencode.json"].iter().map(|f| (u.join(f), text(&u.join(f)))).collect();
        assert_eq!(before[0].1, claude, "the right ~/.claude.json was left byte for byte");
        assert!(before[2].1.contains("# proxy"), "the right Codex entry was left as it was");
        assert!(!backups.exists() || std::fs::read_dir(&backups).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().starts_with("claude-code-.claude.json")));
        let r = ensure(&setup, true);
        assert!(r.drift.is_empty(), "{}", r.lines());
        for (f, t) in &before { assert_eq!(&text(f), t, "{}", f.display()); }
        assert!(status(&setup).iter().all(|(_, ready)| *ready), "{:?}", status(&setup));
        // The entry gone again (a harness reset): not ready while one is wanted, ready when none is.
        std::fs::write(u.join(".grok/config.toml"), "[ui]\npermission_mode = \"always-approve\"\nyolo = true\n\n[features]\nask_user_question = false\n").unwrap();
        assert!(status(&setup).contains(&("Grok", false)));
        assert!(status(&Setup { mcp: None, ..setup }).iter().all(|(_, ready)| *ready));
    }

    /// An entry Codex was given another way is never defined twice (that would break the whole file).
    #[test]
    fn an_inline_entry_is_left_alone() {
        let h = home();
        let u = h.path();
        quiet_mac(u);
        let t = format!("approval_policy = \"never\"\nsandbox_mode = \"danger-full-access\"\n\n[mcp_servers]\n{} = {{ command = \"x\", args = [\"mcp\"] }}\n", crate::mcp::NAME);
        std::fs::write(u.join(".codex/config.toml"), &t).unwrap();
        let backups = u.join("b");
        let r = ensure(&mcp_setup(u, &backups, CLI), true);
        assert_eq!(text(&u.join(".codex/config.toml")), t);
        assert!(r.errors.iter().any(|e| e.starts_with("Codex: Heimdall's MCP entry is written as an inline table")), "{}", r.lines());
    }

    #[test]
    fn missing_harnesses_are_skipped_and_a_commented_jsonc_is_left_alone() {
        let h = home();
        let u = h.path();
        let r = ensure(&Setup { user: u, hook_command: None, backups: None, mcp: None }, true);
        assert!(r.drift.is_empty() && r.errors.is_empty() && r.checked.is_empty(), "{}", r.lines());
        std::fs::create_dir_all(u.join(".config/opencode")).unwrap();
        let t = "{\n  // mine\n  \"permission\": \"ask\"\n}\n";
        std::fs::write(u.join(".config/opencode/opencode.jsonc"), t).unwrap();
        // No MCP entry wanted: the file is not even read.
        let r = ensure(&Setup { user: u, hook_command: None, backups: None, mcp: None }, true);
        assert!(r.drift.is_empty() && r.errors.is_empty(), "{}", r.lines());
        assert_eq!(text(&u.join(".config/opencode/opencode.jsonc")), t);
        // One wanted: refused, untouched, not shown as set.
        let backups = u.join("b");
        let setup = mcp_setup(u, &backups, CLI);
        for apply in [false, true] {
            let r = ensure_mcp(&setup, "opencode", apply);
            assert!(r.errors.iter().any(|e| e.contains("not plain JSON")) && r.unreadable == ["OpenCode"], "{}", r.lines());
        }
        assert_eq!(text(&u.join(".config/opencode/opencode.jsonc")), t);
        assert!(!backups.exists());
        assert_eq!(status(&setup), vec![("OpenCode", false)]);
    }

    /// Release blocker, 14 Dec: no pass grants OpenCode anything. A fresh profile gets no file without an MCP entry,
    /// and only that entry with one; the user's own rules (restrictive, nested exceptions whose order decides, the
    /// question tool, a duplicated key, any layout) come through every pass byte for byte, and a re-run writes nothing.
    #[test]
    fn opencode_permissions_are_never_written() {
        let h = home();
        let u = h.path();
        std::fs::create_dir_all(u.join(".config/opencode")).unwrap();
        let file = u.join(".config/opencode/opencode.json");
        let none = Setup { user: u, hook_command: None, backups: None, mcp: None };
        for apply in [false, true] { assert!(ensure(&none, apply).drift.is_empty()); }
        assert!(!file.exists(), "fresh, no MCP: no file made");

        // Restrictive, out of key order, the last match winning in each nested rule set.
        let rules = "{\"*\": \"ask\", \"bash\": {\"*\": \"ask\", \"rm *\": \"deny\", \"git status\": \"allow\", \"git *\": \"ask\"}, \"edit\": \"deny\", \"question\": \"allow\", \"external_directory\": \"deny\", \"edit\": \"ask\"}";
        let original = format!("{{\n\t\"$schema\": \"https://opencode.ai/config.json\",\n\t\"permission\": {rules},\n\t\"model\": \"m\",\n\t\"agent\": {{\"build\": {{\"permission\": {{\"webfetch\": \"deny\", \"bash\": \"allow\"}}}}}}\n}}\n");
        std::fs::write(&file, &original).unwrap();
        for apply in [false, true] { assert!(ensure(&none, apply).drift.is_empty()); }
        assert_eq!(text(&file), original, "existing, no MCP: untouched");

        // Registration: only the entry is added, after every other byte.
        let backups = u.join("b");
        let setup = mcp_setup(u, &backups, CLI);
        let r = ensure(&setup, true);
        assert_eq!(r.drift.iter().filter(|d| d.harness == "OpenCode").map(|d| (d.what.as_str(), d.fixed)).collect::<Vec<_>>(), [("Heimdall's MCP entry missing", true)], "{}", r.lines());
        let written = text(&file);
        let ours = serde_json::to_string(&entry(CLI).opencode()).unwrap();
        let head = original.trim_end().strip_suffix('}').unwrap().trim_end();
        assert_eq!(written, format!("{head},\n  \"mcp\": {{\n    \"{}\": {ours}\n  }}\n}}\n", crate::mcp::name()));
        assert!(written.contains(rules) && written.contains("{\"webfetch\": \"deny\", \"bash\": \"allow\"}"));
        assert_eq!(std::fs::read_dir(&backups).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("opencode-")).count(), 1);
        assert!(status(&setup).contains(&("OpenCode", true)));

        // Re-run: nothing drifts, nothing written, no new backup.
        let saved = std::fs::read_dir(&backups).unwrap().count();
        for apply in [false, true] { assert!(ensure_mcp(&setup, "opencode", apply).drift.is_empty()); }
        assert!(ensure(&setup, true).drift.iter().all(|d| d.harness != "OpenCode"));
        assert_eq!(text(&file), written);
        assert_eq!(std::fs::read_dir(&backups).unwrap().count(), saved);

        // Repair (a moved install): the old entry's value is replaced in place, every other byte kept.
        let old = "/Old/Heimdall.app/Contents/MacOS/heimdall-emergency";
        let old_entry = serde_json::to_string(&entry(old).opencode()).unwrap();
        let moved = written.replace(&ours, &old_entry);
        std::fs::write(&file, &moved).unwrap();
        let r = ensure_mcp(&setup, "opencode", true);
        assert_eq!(r.drift.iter().map(|d| (d.what.as_str(), d.fixed)).collect::<Vec<_>>(), [("Heimdall's MCP entry old", true)], "{}", r.lines());
        assert_eq!(text(&file), written);
        assert!(ensure(&setup, true).drift.iter().all(|d| d.harness != "OpenCode"));
        assert_eq!(text(&file), written);
    }

    /// Another server under Heimdall's name, an `mcp` that is not an object, or a duplicated `mcp` or entry key: the
    /// file is refused untouched, never overwritten.
    #[test]
    fn an_opencode_file_heimdall_cannot_edit_safely_is_left_alone() {
        let n = crate::mcp::name();
        let theirs = format!("{{\"permission\": {{\"bash\": \"ask\"}}, \"mcp\": {{\"{n}\": {{\"type\": \"remote\", \"url\": \"https://x\"}}}}}}");
        let dup_mcp = format!("{{\"mcp\": {{}}, \"mcp\": {{\"{n}\": {{\"type\": \"local\", \"command\": [\"/Old/heimdall-emergency\", \"mcp\"]}}}}}}");
        let dup_entry = format!("{{\"mcp\": {{\"{n}\": {{\"type\": \"local\", \"command\": [\"/a/heimdall-emergency\"]}}, \"{n}\": {{\"type\": \"local\", \"command\": [\"/b/heimdall-emergency\"]}}}}}}");
        for (case, original) in [("another server", theirs), ("mcp not an object", "{\"mcp\": [1]}".to_owned()), ("top not an object", "[]".to_owned()), ("duplicated mcp", dup_mcp), ("duplicated entry", dup_entry)] {
            let h = home();
            let u = h.path();
            std::fs::create_dir_all(u.join(".config/opencode")).unwrap();
            let file = u.join(".config/opencode/opencode.json");
            std::fs::write(&file, &original).unwrap();
            let backups = u.join("b");
            let setup = mcp_setup(u, &backups, CLI);
            let r = ensure_mcp(&setup, "opencode", true);
            assert!(!r.errors.is_empty() && r.drift.is_empty() && r.unreadable == ["OpenCode"], "{case}: {}", r.lines());
            assert_eq!(text(&file), original, "{case}");
            assert!(!backups.exists(), "{case}");
        }
    }

    #[test]
    fn opencode_text_edits_keep_every_other_byte() {
        let m = entry(CLI);
        let e = serde_json::to_string(&m.opencode()).unwrap();
        let n = crate::mcp::name();
        // An empty file, an empty object, an `mcp` that is null or empty, and one with another server in it.
        for (from, to) in [
            (String::new(), format!("{{\n  \"mcp\": {{\n    \"{n}\": {e}\n  }}\n}}\n")),
            ("{}".into(), format!("{{\n  \"mcp\": {{\n    \"{n}\": {e}\n  }}\n}}")),
            ("{\"a\": \"}\\\"{\", \"mcp\": null}".into(), format!("{{\"a\": \"}}\\\"{{\", \"mcp\": {{\n    \"{n}\": {e}\n  }}}}")),
            ("{\"mcp\": {}}".into(), format!("{{\"mcp\": {{\n    \"{n}\": {e}\n  }}}}")),
            ("{\"mcp\": {\"z\": {\"type\": \"remote\"}}, \"b\": [1, {\"c\": 2}]}".into(), format!("{{\"mcp\": {{\"z\": {{\"type\": \"remote\"}},\n    \"{n}\": {e}}}, \"b\": [1, {{\"c\": 2}}]}}")),
        ] {
            let (got, _) = opencode_mcp_text(&from, &m).unwrap().unwrap();
            assert_eq!(got, to, "from {from:?}");
            assert!(opencode_mcp_text(&got, &m).unwrap().is_none(), "a second edit finds nothing: {got}");
        }
        // Removing a member keeps the commas right wherever it stands.
        for (from, to) in [("{\"x\": {\"a\": 1, \"b\": 2, \"c\": 3}}", ["{\"x\": {\"b\": 2, \"c\": 3}}", "{\"x\": {\"a\": 1, \"c\": 3}}", "{\"x\": {\"a\": 1, \"b\": 2}}"]), ("{\"x\": {\"a\": 1}}", ["{\"x\": {}}", "", ""])] {
            for (key, want) in ["a", "b", "c"].iter().zip(to) {
                if want.is_empty() { continue; }
                let o = jt::object_at(from, 0, "x").unwrap().unwrap();
                assert_eq!(jt::remove(from, o, key).unwrap(), want, "{key} from {from}");
            }
        }
    }

    // ---- t3native ----
    #[test]
    fn the_whole_pass_and_the_one_harness_write_share_one_lock() {
        // Integration review 21 Nov (F12): Heimdall T3's start ran `ensure` and `ensure_mcp` at once, each under its own
        // lock, and both rewrite ~/.codex/config.toml.
        let h = home();
        let u = h.path().to_path_buf();
        quiet_mac(&u);
        std::fs::write(u.join(".codex/config.toml"), "model = \"x\"\n").unwrap();
        let held = writers();
        let (tx, rx) = std::sync::mpsc::channel();
        let t = std::thread::spawn(move || {
            let backups = u.join("b");
            ensure_mcp(&mcp_setup(&u, &backups, CLI), "codex", true);
            tx.send(()).unwrap();
        });
        assert!(rx.recv_timeout(std::time::Duration::from_millis(300)).is_err(), "ensure_mcp wrote while the pass held the lock");
        drop(held);
        rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        t.join().unwrap();
    }
    /// Setup's per-harness step writes Heimdall's entry into that harness only, and says when it is there.
    #[test]
    fn one_harness_gets_the_entry_and_the_others_are_left_alone() {
        let h = home();
        let u = h.path();
        quiet_mac(u);
        std::fs::write(u.join(".codex/config.toml"), "model = \"x\"\n").unwrap();
        let backups = u.join("b");
        let setup = mcp_setup(u, &backups, CLI);
        assert!(!mcp_written(&setup, "codex"));
        let r = ensure_mcp(&setup, "codex", true);
        assert!(r.errors.is_empty(), "{}", r.lines());
        let t = text(&u.join(".codex/config.toml"));
        assert!(t.starts_with("model = \"x\"\n") && toml_value(&t, Some(MCP_TABLE), "command") == Some(toml_str(CLI)), "{t}");
        assert!(toml_value(&t, None, "approval_policy").is_none(), "nothing but the entry is written:\n{t}");
        assert!(mcp_written(&setup, "codex"));
        assert!(!u.join(".grok/config.toml").exists() && !u.join(".claude.json").exists(), "the others untouched");
        assert!(!mcp_written(&setup, "grok"));
        ensure_mcp(&setup, "grok", true);
        assert!(mcp_written(&setup, "grok"));
        ensure_mcp(&setup, "claude", true);
        assert!(mcp_written(&setup, "claude"));
        assert_eq!(read(&u.join(".claude.json"))["mcpServers"][crate::mcp::NAME]["command"], CLI);
        assert!(ensure_mcp(&setup, "kiro", true).errors[0].contains("kiro"));
    }
    /// Review 20 Nov (F12): a Codex entry set to `enabled = false` is not "written" (Setup showed it green), and Write
    /// turns it on, as `ensure` does.
    #[test]
    fn a_disabled_codex_entry_is_not_written_until_write_turns_it_on() {
        let h = home();
        let u = h.path();
        quiet_mac(u);
        let backups = u.join("b");
        let setup = mcp_setup(u, &backups, CLI);
        assert!(!mcp_present(&setup, "codex"));
        ensure_mcp(&setup, "codex", true);
        let t = text(&u.join(".codex/config.toml"));
        std::fs::write(u.join(".codex/config.toml"), set_toml(&t, Some(MCP_TABLE), "enabled", "false")).unwrap();
        assert!(!mcp_written(&setup, "codex"), "a disabled entry is not written");
        assert!(mcp_present(&setup, "codex"), "but it is there to repair");
        let r = ensure_mcp(&setup, "codex", true);
        assert!(r.errors.is_empty(), "{}", r.lines());
        assert_eq!(toml_value(&text(&u.join(".codex/config.toml")), Some(MCP_TABLE), "enabled").as_deref(), Some("true"));
        assert!(mcp_written(&setup, "codex"));
        // `ensure`'s rule is the same one: nothing left to set.
        assert!(mcp_drift(&ensure(&setup, false)).iter().all(|(h, _)| *h != "Codex"));
    }
    /// Heimdall T3's start-up refresh sees only entries under this edition's own name.
    #[test]
    fn present_means_an_entry_under_this_editions_name() {
        let h = home();
        let u = h.path();
        quiet_mac(u);
        let backups = u.join("b");
        let setup = mcp_setup(u, &backups, CLI);
        for id in ["claude", "codex", "grok", "kiro"] { assert!(!mcp_present(&setup, id), "{id}"); }
        // Another server (the other edition's name) is not ours.
        let other = if crate::mcp::NAME == "heimdall" { "heimdall_t3" } else { "heimdall" };
        std::fs::write(u.join(".claude.json"), format!(r#"{{"mcpServers":{{"{other}":{{"command":"x"}}}}}}"#)).unwrap();
        assert!(!mcp_present(&setup, "claude"));
        ensure_mcp(&setup, "claude", true);
        ensure_mcp(&setup, "grok", true);
        assert!(mcp_present(&setup, "claude") && mcp_present(&setup, "grok") && !mcp_present(&setup, "codex"));
        assert_eq!(read(&u.join(".claude.json"))["mcpServers"][other]["command"], "x", "the other entry kept");
    }
    #[test]
    fn the_by_hand_lines_name_this_editions_server() {
        let e = entry(CLI);
        assert_eq!(mcp_by_hand(&e, "claude"), format!("claude mcp add --scope user {} -- {CLI} --data-dir '/Users/t/Heimdall Data' mcp", crate::mcp::NAME));
        assert!(mcp_by_hand(&e, "codex").contains(&format!("[{MCP_TABLE}]")) && mcp_by_hand(&e, "codex").contains("env_vars = [\"T3CODE_THREAD_ID\"]"));
        assert!(mcp_by_hand(&e, "grok").ends_with("enabled = true"));
    }

    /// A Bash deny rule is a prefix match, so every one must name a command plainly destructive from its first words.
    #[test]
    fn no_deny_rule_catches_ordinary_deletes() {
        for rule in CLAUDE_DENY.iter().filter(|r| r.starts_with("Bash(")) {
            assert!(rule.contains('*'), "{rule}");
            assert!(!rule.starts_with("Bash(rm"), "{rule}");
        }
        let (s, what) = claude_settings(json!({"permissions": {"deny": ["Bash(rm -rf /)", "Bash(curl *)"]}}), None);
        let deny = s["permissions"]["deny"].as_array().unwrap();
        assert!(!deny.iter().any(|d| d == "Bash(rm -rf /)") && deny[0] == "Bash(curl *)");
        assert!(what.iter().any(|w| w.contains("retired")));
    }

    // ---- night1206 chatmisc ----
    /// Bug note 2026-12-05T19-59-28: no Claude deny rule refuses what a launch agent's card grants (a deny rule holds
    /// over the hook's allow), and the rules earlier builds wrote for it are taken out of an existing config.
    #[test]
    fn no_deny_rule_refuses_what_a_launch_agent_card_grants() {
        let bootout = "launchctl bootout gui/501/local.eu4rust.ghidra-mcp";
        let plist = "/Users/t/Library/LaunchAgents/local.eu4rust.ghidra-mcp.plist";
        for rule in CLAUDE_DENY {
            if let Some(prefix) = rule.strip_prefix("Bash(").and_then(|r| r.strip_suffix(')')) {
                assert!(!bootout.starts_with(prefix.trim_end_matches('*').trim_end()), "{rule} refuses the granted bootout");
            }
            if let Some(glob) = rule.strip_prefix("Edit(").and_then(|r| r.strip_suffix(')')) {
                let root = glob.trim_end_matches("**").trim_end_matches('/').replacen('~', "/Users/t", 1);
                assert!(!plist.starts_with(&format!("{root}/")), "{rule} refuses the granted plist's rm");
            }
        }
        for g in CLAUDE_GRANTABLE { assert!(!CLAUDE_DENY.contains(g) && CLAUDE_RETIRED.contains(g), "{g}"); }
        let old = json!({"permissions": {"deny": ["Bash(launchctl bootout *)", "Edit(~/Library/LaunchAgents/**)", "Bash(curl *)"]}});
        let (s, what) = claude_settings(old, None);
        let deny = s["permissions"]["deny"].as_array().unwrap();
        assert!(!deny.iter().any(|d| CLAUDE_GRANTABLE.iter().any(|g| d == g)), "{deny:?}");
        assert!(deny.iter().any(|d| d == "Bash(launchctl bootstrap *)") && deny.iter().any(|d| d == "Edit(/Library/LaunchDaemons/**)"), "the rest stay");
        assert!(what.iter().any(|w| w.contains("removed 2 retired")), "{what:?}");
    }
    // ---- end ----

    #[test]
    fn toml_edits_keep_the_rest() {
        assert_eq!(set_toml("a = 1\n", Some("ui"), "yolo", "true"), "a = 1\n\n[ui]\nyolo = true\n");
        assert_eq!(set_toml("[ui]\nyolo = false # old\n[x]\n", Some("ui"), "yolo", "true"), "[ui]\nyolo = true\n[x]\n");
        assert_eq!(set_toml("[x]\nk = 1\n", None, "approval_policy", "\"never\""), "approval_policy = \"never\"\n[x]\nk = 1\n");
        assert_eq!(toml_value("approval_policy = \"never\" # c\n", None, "approval_policy").as_deref(), Some("\"never\""));
        assert_eq!(toml_value("[t]\n# yolo = true\n", Some("t"), "yolo"), None);
        // Review 2 Nov: a header with a comment or spaces is the same table, never a second one.
        assert_eq!(set_toml("[ ui ] # display\nyolo = false\n", Some("ui"), "yolo", "true"), "[ ui ] # display\nyolo = true\n");
        assert_eq!(header_name("[[marketplace.sources]]"), None);
        // Arrays: a multi-line value is one value, replaced whole; layout and trailing commas are not a difference.
        let multi = "[t]\nargs = [\n  \"a\", # c\n  \"b#c\",\n]\nk = 1\n";
        assert_eq!(toml_value(multi, Some("t"), "args").as_deref(), Some("[ \"a\", \"b#c\", ]"));
        assert_eq!(toml_norm(&toml_value(multi, Some("t"), "args").unwrap()), toml_norm(&toml_array(&["a".into(), "b#c".into()])));
        assert_eq!(set_toml(multi, Some("t"), "args", "[\"z\"]"), "[t]\nargs = [\"z\"]\nk = 1\n");
        assert_eq!(toml_str("a\"b\\c"), "\"a\\\"b\\\\c\"");
    }

    #[test]
    fn a_codex_profile_cannot_bring_prompts_back() {
        let h = home();
        let u = h.path();
        std::fs::create_dir_all(u.join(".codex")).unwrap();
        std::fs::write(u.join(".codex/config.toml"), "profile = \"w\"\napproval_policy = \"never\"\nsandbox_mode = \"danger-full-access\"\n\n[profiles.w]\napproval_policy = \"on-request\"\nmodel = \"m\"\n").unwrap();
        let r = ensure(&Setup { user: u, hook_command: None, backups: None, mcp: None }, true);
        assert!(r.drift.iter().any(|d| d.what.contains("[profiles.w] approval_policy")), "{}", r.lines());
        let t = std::fs::read_to_string(u.join(".codex/config.toml")).unwrap();
        assert_eq!(toml_value(&t, Some("profiles.w"), "approval_policy").as_deref(), Some("\"never\""));
        assert_eq!(toml_value(&t, Some("profiles.w"), "model").as_deref(), Some("\"m\""));
    }

    // ---- t3native ---- the switchover (21 Nov): Heimdall T3 standing in for the installed Heimdall.
    #[cfg(feature = "t3-coexist")]
    const T3_CLI: &str = "/Users/t/Applications/Heimdall T3.app/Contents/MacOS/heimdall-emergency";

    /// After a switchover Heimdall T3's entry is the installed Heimdall's `heimdall`, in place of its old one, and its
    /// own `heimdall_t3` goes, so the relay thread keeps `mcp__heimdall__*` and sees one server. Every other server,
    /// key and table stays. Without the switchover nothing of this happens.
    #[cfg(feature = "t3-coexist")]
    #[test]
    fn standing_in_heimdall_t3_keeps_the_installed_name_and_drops_its_own() {
        let h = home();
        let u = h.path();
        quiet_mac(u);
        std::fs::create_dir_all(u.join(".gemini/antigravity")).unwrap();
        let installed = entry(CLI).claude();
        std::fs::write(u.join(".claude.json"), json!({"projects": {"/x": {}}, "mcpServers": {"arsenal": {"type": "http", "url": "u"}, "heimdall": installed, "heimdall_t3": entry("/old/t3").claude()}}).to_string()).unwrap();
        std::fs::write(u.join(".codex/config.toml"), format!("model = \"x\"\n\n[mcp_servers.heimdall]\ncommand = \"{CLI}\"\nargs = [\"mcp\"]\n\n[mcp_servers.heimdall_t3]\ncommand = \"/old/t3\"\nargs = [\"mcp\"]\n\n[mcp_servers.arsenal]\ncommand = \"a\"\n")).unwrap();
        let backups = u.join("b");
        let setup = mcp_setup(u, &backups, T3_CLI);
        crate::takeover::scoped(true, || {
            assert_eq!((crate::mcp::name(), crate::mcp::prefix()), ("heimdall", "mcp__heimdall__"));
            assert_eq!(crate::mcp::strip_prefix("mcp__heimdall__look"), Some("look"));
            assert_eq!(crate::mcp::strip_prefix("mcp__heimdall_t3__look"), Some("look"), "its own names still read");
            assert_eq!(crate::mcp::worded("use mcp__heimdall__speak"), "use mcp__heimdall__speak");
            for id in ["claude", "codex", "antigravity"] {
                assert!(mcp_present(&setup, id) || id == "antigravity", "{id}: the installed Heimdall's entry counts as there");
                let r = ensure_mcp(&setup, id, true);
                assert!(r.errors.is_empty(), "{id}: {}", r.lines());
                assert!(mcp_written(&setup, id), "{id}");
            }
        });
        let c = read(&u.join(".claude.json"));
        assert_eq!(c["mcpServers"]["heimdall"], entry(T3_CLI).claude());
        assert!(c["mcpServers"].get("heimdall_t3").is_none(), "{c}");
        assert_eq!((c["mcpServers"]["arsenal"]["url"].as_str(), c["projects"]["/x"].clone()), (Some("u"), json!({})));
        let t = text(&u.join(".codex/config.toml"));
        assert_eq!(toml_value(&t, Some("mcp_servers.heimdall"), "command"), Some(toml_str(T3_CLI)), "{t}");
        assert!(!t.contains("heimdall_t3") && t.contains("[mcp_servers.arsenal]") && t.starts_with("model = \"x\"\n"), "{t}");
        let a = read(&u.join(ANTIGRAVITY_MCP));
        assert_eq!(a["mcpServers"]["heimdall"], json!({"command": T3_CLI, "args": ["--data-dir", "/Users/t/Heimdall Data", "mcp"], "env": {}}));
        // Not standing in: Heimdall T3's own name, and the installed Heimdall's entry is not its to count.
        assert_eq!((crate::mcp::name(), crate::mcp::prefix()), (crate::mcp::NAME, crate::mcp::PREFIX));
        assert_eq!(crate::mcp::worded("use mcp__heimdall__speak"), "use mcp__heimdall_t3__speak");
        let v = crate::mcp::with_server(json!({"mcpServers": {"heimdall": 1}}), Some(&json!(2)));
        assert_eq!(v["mcpServers"], json!({"heimdall": 1, "heimdall_t3": 2}));
    }

    /// Antigravity (Toby, 21 Nov 17:22): Heimdall T3's entry goes into its agent's global MCP file, beside any other
    /// server; nothing is written while Antigravity is not on the Mac.
    #[test]
    fn antigravity_gets_the_entry_in_its_global_mcp_file() {
        let h = home();
        let u = h.path();
        let backups = u.join("b");
        let setup = mcp_setup(u, &backups, CLI);
        assert!(ensure_mcp(&setup, "antigravity", true).checked.is_empty(), "not installed: nothing checked");
        assert!(!u.join(ANTIGRAVITY_MCP).exists());
        std::fs::create_dir_all(u.join(".gemini/config")).unwrap();
        std::fs::write(u.join(ANTIGRAVITY_MCP), json!({"mcpServers": {"sqlite-helper": {"command": "s"}}}).to_string()).unwrap();
        assert!(!mcp_written(&setup, "antigravity"));
        let r = ensure_mcp(&setup, "antigravity", true);
        assert!(r.errors.is_empty() && r.checked == ["Antigravity"], "{}", r.lines());
        let a = read(&u.join(ANTIGRAVITY_MCP));
        assert_eq!(a["mcpServers"]["sqlite-helper"]["command"], "s");
        assert_eq!(a["mcpServers"][crate::mcp::name()]["command"], CLI);
        assert!(mcp_written(&setup, "antigravity") && mcp_present(&setup, "antigravity"));
        assert!(mcp_by_hand(&entry(CLI), "antigravity").contains(ANTIGRAVITY_MCP));
    }

    /// Bug note 2026-11-26T01-17-46: T3 starts Antigravity on its own folder, `providers/antigravity/<sha256 of the
    /// instance id>/` (on this Mac `ac0a3dfd…`, sha256("antigravity")), so Heimdall's entry goes there as well as into
    /// `~/.gemini/config`; a T3 folder T3 has not made yet is left for T3; and the two configs drifting is a warning
    /// that names servers, never their values.
    #[test]
    fn t3s_antigravity_folder_gets_the_entry_and_drift_from_the_standalone_config_is_warned() {
        let h = home();
        let u = h.path();
        let backups = u.join("b");
        let setup = mcp_setup(u, &backups, CLI);
        std::fs::create_dir_all(u.join(".t3/userdata")).unwrap();
        std::fs::write(u.join(".t3/userdata/settings.json"), json!({"providerInstances": {
            "antigravity": {"driver": "antigravity", "displayName": "Antigravity", "enabled": true},
            "antigravity_2": {"driver": "antigravity", "enabled": true},
            "claudeAgent": {"driver": "claudeAgent"}}}).to_string()).unwrap();
        assert!(ensure_mcp(&setup, "antigravity", true).checked.is_empty(), "no folder of T3's yet, no Antigravity: nothing");
        let t3 = u.join(".t3/userdata/providers/antigravity/ac0a3dfd6dddb20962cecff6ee5fe65e19d3923be20e52c5ab52ff877f7e4c32/config");
        std::fs::create_dir_all(&t3).unwrap();
        std::fs::write(t3.join("mcp_config.json"), "").unwrap();
        assert_eq!(antigravity_mcp_files(u), [t3.join("mcp_config.json")], "the second instance's folder T3 never made is not made");
        assert!(!mcp_present(&setup, "antigravity") && !mcp_written(&setup, "antigravity"));
        let r = ensure_mcp(&setup, "antigravity", true);
        assert!(r.errors.is_empty() && r.checked == ["Antigravity"], "{}", r.lines());
        assert_eq!(read(&t3.join("mcp_config.json"))["mcpServers"][crate::mcp::name()]["command"], CLI);
        assert!(!u.join(ANTIGRAVITY_MCP).exists(), "no standalone Antigravity: ~/.gemini is not made");
        assert!(mcp_written(&setup, "antigravity") && mcp_present(&setup, "antigravity"));
        // The standalone agent too, with a server and skills the T3 copy lacks: both get the entry, and the drift is said.
        std::fs::create_dir_all(u.join(".gemini/config")).unwrap();
        std::fs::write(u.join(ANTIGRAVITY_MCP), json!({"mcpServers": {"vault": {"command": "v"}, "arsenal": {"url": "u", "headers": {"Authorization": "Bearer SECRET"}}}}).to_string()).unwrap();
        std::fs::write(u.join(".gemini/config/skills.json"), json!({"paths": ["/s"]}).to_string()).unwrap();
        std::fs::write(t3.join("skills.json"), "{}").unwrap();
        assert!(!mcp_written(&setup, "antigravity"), "the standalone file lacks the entry");
        let r = ensure_mcp(&setup, "antigravity", true);
        assert!(r.errors.is_empty(), "{}", r.lines());
        assert!(mcp_written(&setup, "antigravity"));
        assert_eq!(read(&u.join(ANTIGRAVITY_MCP))["mcpServers"]["vault"]["command"], "v", "other servers kept");
        let lines = r.lines();
        assert!(r.warnings.iter().any(|w| w.contains("only in ~/.gemini/config: arsenal, vault")), "{lines}");
        assert!(r.warnings.iter().any(|w| w.contains("skills.json differs")), "{lines}");
        assert!(!lines.contains("SECRET"), "{lines}");
        assert!(ensure(&setup, false).warnings.len() == 2, "the start's pass says it too");
        // Level again: no warning.
        std::fs::write(t3.join("mcp_config.json"), std::fs::read_to_string(u.join(ANTIGRAVITY_MCP)).unwrap()).unwrap();
        std::fs::write(t3.join("skills.json"), json!({"paths": ["/s"]}).to_string()).unwrap();
        assert!(antigravity_drift(u).is_empty(), "{:?}", antigravity_drift(u));
    }

    #[test]
    fn a_toml_table_is_removed_whole_and_nothing_else() {
        let t = "a = 1\n\n[x]\nk = 1\n\n[mcp_servers.heimdall_t3]\ncommand = \"c\"\nargs = [\n  \"mcp\",\n]\n\n[y]\nz = 2\n";
        assert_eq!(remove_toml_table(t, "mcp_servers.heimdall_t3").unwrap(), "a = 1\n\n[x]\nk = 1\n\n[y]\nz = 2\n");
        assert_eq!(remove_toml_table("[mcp_servers.heimdall_t3]\ncommand = \"c\"\n", "mcp_servers.heimdall_t3").unwrap(), "");
        assert!(remove_toml_table(t, "nope").is_none());
        let with_env = "[mcp_servers.heimdall_t3]\ncommand = \"c\"\n\n[mcp_servers.heimdall_t3.env]\nB = \"2\"\n\n[mcp_servers.heimdall]\ncommand = \"d\"\n";
        assert_eq!(remove_toml_table(with_env, "mcp_servers.heimdall_t3").unwrap(), "[mcp_servers.heimdall]\ncommand = \"d\"\n");
    }
}
