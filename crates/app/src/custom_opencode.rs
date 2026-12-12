//! ---- pub1204 custom ---- The Custom provider in the T3 editions (docs/custom-provider.md): one OpenAI-compatible
//! endpoint, its base URL and an optional key, for the main agent and the background tasks alike. 
//! "there should be one custom provider and it's just literally an API endpoint"; 09:42: "the custom provider should be
//! redirected to OpenCode in T3 Code … We just paste in the link in Heimdall and the rest is just done."
//!
//! Heimdall T3's agent is a T3 Code thread and its background jobs are short T3 threads (`background_t3`), so the
//! endpoint reaches both through OpenCode, which T3 Code runs as a provider of its own. `connect` does the rest after
//! the paste, with no visit to OpenCode's or T3 Code's settings:
//! 1. checks the URL (https; plain http only for this Mac) and lists the endpoint's models (`GET <base>/models`);
//! 2. sends one tiny chat completion to a listed model (`test_model`), so a dead key or an unreachable server stops
//!    here with nothing written;
//! 3. keeps the URL and key in the login Keychain, as every provider key (`agent::provider::save_endpoint`, provider
//!    `openai-compatible`);
//! 4. finds OpenCode, or installs it with OpenCode's own installer (`install_opencode`), and reads its generation;
//! 5. writes the key to one 0600 file beside OpenCode's settings (`KEY_FILE`) and adds one provider,
//!    `heimdall-custom`, with every listed model to `~/.config/opencode/opencode.json[c]`, its key as `{file:…}`, in
//!    the generation's own shape (`with_provider`; OpenCode 2 also reads the 1.x shape); everything else in the file
//!    stays;
//! 6. turns on T3 Code's OpenCode instance in `~/.t3/userdata/settings.json` (T3 reloads the file by itself), with
//!    the binary's path (`with_opencode_enabled`);
//! 7. on OpenCode 2, `opencode reload` so a running server reads the new provider.
//!
//! T3 then lists the models as `heimdall-custom/<model>` under its OpenCode instance: Agent and Model (the relay) and
//! Background Tasks ▸ Model offer them like any other T3 model. Nothing here picks one.
//!
//! Failures are Heimdall's background failure kinds (`background_gate::Fault`), with the 3 Dec network rule: a dropped
//! or unreachable network (`agent::net::is_network_drop`) is never an account's fault, whatever else the text says.
//! The key never reaches a log line, an error, OpenCode's settings or T3's: errors are scrubbed of it (`scrub`), and
//! OpenCode reads it only from `KEY_FILE`.
//!
//! The HTTP calls are blocking (reqwest's blocking client): call `connect`, `list_models` and `test_model` from a plain
//! thread, never from an async task.
use crate::background_gate::Fault;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// OpenCode's provider id for the endpoint: T3 lists its models as `heimdall-custom/<model>`.
pub const PROVIDER_ID: &str = "heimdall-custom";
/// T3 Code's default OpenCode instance id (T3: a driver's default instance is named after the driver).
pub const T3_INSTANCE: &str = "opencode";
/// T3 Code's OpenCode driver.
pub const T3_DRIVER: &str = "opencode";
/// The key OpenCode reads (`{file:…}`), under `~/.config/opencode`, mode 0600. Its path has no spaces, unlike a data
/// folder under Application Support.
pub const KEY_FILE: &str = "heimdall-custom-key";
/// At most this many models go into OpenCode's settings (OpenRouter lists hundreds).
pub const MAX_MODELS: usize = 250;
/// OpenCode's own installer (it installs to `~/.opencode/bin/opencode`).
pub const INSTALL_URL: &str = "https://opencode.ai/install";
/// What the test request asks.
pub const TEST_PROMPT: &str = "Reply with the word OK.";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const LIST_TIMEOUT: Duration = Duration::from_secs(20);
const TEST_TIMEOUT: Duration = Duration::from_secs(60);
const INSTALL_TIMEOUT: Duration = Duration::from_secs(300);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(20);

/// Whether the Custom provider goes through OpenCode in T3 Code in this edition: Heimdall T3, whose agent is always a
/// T3 thread. The Pi editions keep their direct OpenAI-compatible provider (`agent::provider::CUSTOM` through Pi and
/// `background_call`). The public T3 edition's port adds its own feature here.
pub const ROUTED: bool = crate::edition::RELAY_ONLY;

/// Whether a connect or disconnect of `provider` comes here.
pub fn routes(provider: &str) -> bool {
    ROUTED && provider == agent::provider::CUSTOM
}

// ---------------------------------------------------------------------------------------------------------
// The URL and the key.

/// The base URL as typed, checked: http(s) with a host, trimmed of a trailing `/` and `/models`; https, or plain http
/// only for a server on this Mac (localhost, 127.0.0.0/8, ::1); no user, password, query or fragment, so the URL can
/// never carry a secret into a log or a settings file.
pub fn validate_base_url(input: &str) -> Result<String, String> {
    let url = agent::provider::normalize_base_url(input).map_err(|e| e.to_string())?;
    let parsed = reqwest::Url::parse(&url).map_err(|_| "That is not a URL".to_string())?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Put the key in the key field, not in the URL".into());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("The base URL takes no ?query or #fragment".into());
    }
    match parsed.scheme() {
        "https" => Ok(url),
        "http" if parsed.host_str().is_some_and(is_this_mac) => Ok(url),
        "http" => Err("Use https:// (plain http only for a server on this Mac)".into()),
        _ => Err("That is not an http(s) URL".into()),
    }
}

/// A host on this Mac: `localhost` (and `*.localhost`), a loopback IPv4 or IPv6 address (`[::1]` as a URL spells it).
pub fn is_this_mac(host: &str) -> bool {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    if h == "localhost" || h.ends_with(".localhost") { return true; }
    h.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// A pasted key, checked (`None`: a keyless server). Keychain's keyless marker (`agent::provider::NO_KEY`) is no key.
pub fn key_of(input: &str) -> Result<Option<String>, String> {
    let k = input.trim();
    if k.is_empty() || k == agent::provider::NO_KEY { return Ok(None); }
    agent::provider::normalize_key(k).map(Some).map_err(|e| e.to_string())
}

/// `text` with every copy of `key` replaced: a server that echoes the key in its error never puts it in a log.
pub fn scrub(text: &str, key: Option<&str>) -> String {
    match key.filter(|k| k.len() >= 4) {
        Some(k) => text.replace(k, "[key]"),
        None => text.to_owned(),
    }
}

/// The host of a checked base URL, for the words Heimdall says.
fn host_of(base: &str) -> String {
    reqwest::Url::parse(base).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_else(|| "the server".into())
}

// ---------------------------------------------------------------------------------------------------------
// Failures.

/// A failed call to the endpoint: Heimdall's failure kind (`background_gate::fault`; `None`: the request's own
/// failure, which marks nothing), the HTTP status when there was one, and the words to show, never holding the key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub kind: Option<Fault>,
    pub status: Option<u16>,
    pub words: String,
}

impl Failure {
    /// The kind of a failure from its status and text (the key scrubbed first). A network drop with no status is
    /// never an account's fault: it stays `Offline` (the host named unreachable) or becomes `Down`.
    pub fn classify(status: Option<u16>, text: &str, key: Option<&str>, host: &str) -> Failure {
        let text = scrub(text, key);
        let mut kind = crate::background_gate::fault(status, &text);
        if status.is_none() && agent::net::is_network_drop(&text) && kind != Some(Fault::Offline) {
            kind = Some(Fault::Down);
        }
        // 402 Payment Required: the account's payment, whatever words the server sends with it.
        if status == Some(402) && kind.is_none() {
            kind = Some(Fault::Gone(agent::accounts::GoneReason::Billing));
        }
        let words = say(kind, status, &text, host);
        Failure { kind, status, words: scrub(&words, key) }
    }
    /// Whether this failure is the account's (its key refused, its payment or sign-in gone): never for a network drop.
    #[allow(dead_code)] // the tests and the picker's Test row
    pub fn is_account(&self) -> bool {
        matches!(self.kind, Some(Fault::Gone(_)))
    }
    /// Whether connecting should stop on it: the network, the key or the account, or a server that is down. A refusal
    /// of one model (a 400 or 404 on the test) does not stop a connect; it is said once.
    pub fn stops_connect(&self) -> bool {
        matches!(self.kind, Some(Fault::Offline | Fault::Down | Fault::Gone(_) | Fault::Spent))
    }
    fn transport(e: &reqwest::Error, key: Option<&str>, host: &str) -> Failure {
        // reqwest's own line names only the request; the cause (DNS, refused, timed out) is in its sources.
        let mut text = e.to_string();
        let mut source = std::error::Error::source(e);
        while let Some(s) = source {
            text.push_str(": ");
            text.push_str(&s.to_string());
            source = s.source();
        }
        if e.is_timeout() { text.push_str(" (operation timed out)"); }
        if e.is_connect() && !agent::net::is_network_drop(&text) { text.push_str(" (connection error)"); }
        Failure::classify(None, &text, key, host)
    }
    fn unreadable(what: &str, host: &str) -> Failure {
        Failure { kind: None, status: None, words: format!("{host} answered, but {what}") }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&self.words) }
}

/// What a failure is, in words for the panel and the log.
fn say(kind: Option<Fault>, status: Option<u16>, text: &str, host: &str) -> String {
    use agent::accounts::GoneReason;
    match kind {
        Some(Fault::Offline) => format!("Can\u{2019}t reach {host}: check the network"),
        Some(Fault::Down) => match status {
            Some(s) => format!("{host} is down or busy ({s})"),
            None => format!("{host} did not answer"),
        },
        Some(Fault::Gone(GoneReason::SignIn)) => format!("{host} refused the key"),
        Some(Fault::Gone(GoneReason::Billing)) => format!("{host}: the account\u{2019}s payment or plan needs attention"),
        Some(Fault::Gone(GoneReason::Quota)) | Some(Fault::Spent) => format!("{host}: out of quota or rate-limited; try again later"),
        None => {
            let message = error_message(text);
            match (status, message) {
                (Some(403), m) => format!("{host} refused access{}", m.map(|m| format!(": {m}")).unwrap_or_default()),
                (_, Some(m)) => format!("{host}: {m}"),
                (Some(s), None) => format!("{host} refused the request ({s})"),
                (None, None) => format!("{host}: the request failed"),
            }
        }
    }
}

/// The server's error message from an OpenAI-style error body (`{"error":{"message":…}}` or `{"message":…}`), one line.
fn error_message(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    let m = v["error"]["message"].as_str().or_else(|| v["error"].as_str()).or_else(|| v["message"].as_str())?.trim();
    let m = m.lines().next().unwrap_or_default();
    (!m.is_empty()).then(|| if m.chars().count() > 200 { format!("{}\u{2026}", m.chars().take(200).collect::<String>()) } else { m.to_owned() })
}

// ---------------------------------------------------------------------------------------------------------
// The endpoint: its models and the test request.

fn http(timeout: Duration) -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .user_agent(concat!("heimdall/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(timeout)
        .build()
        .map_err(|e| format!("HTTP client: {e}"))
}

/// The endpoint's models (`GET <base>/models`, the key as a bearer token when there is one), in its order.
pub fn list_models(base: &str, key: Option<&str>) -> Result<Vec<String>, Failure> {
    let host = host_of(base);
    let client = http(LIST_TIMEOUT).map_err(|e| Failure { kind: None, status: None, words: e })?;
    let mut request = client.get(format!("{base}/models"));
    if let Some(k) = key { request = request.bearer_auth(k); }
    let response = request.send().map_err(|e| Failure::transport(&e, key, &host))?;
    let status = response.status().as_u16();
    let body = response.text().unwrap_or_default();
    if !(200..300).contains(&status) { return Err(Failure::classify(Some(status), &body, key, &host)); }
    parse_models(&body).map_err(|what| Failure::unreadable(&what, &host))
}

/// The model ids of a `/models` answer: OpenAI's `{"data":[{"id":…}]}`, or a bare `models` or top-level list (of
/// objects with `id` or `name`, or of strings); duplicates once, at most `MAX_MODELS`.
pub fn parse_models(body: &str) -> Result<Vec<String>, String> {
    let v: Value = serde_json::from_str(body).map_err(|_| "its model list is not JSON".to_string())?;
    let list = v["data"].as_array().or_else(|| v["models"].as_array()).or_else(|| v.as_array());
    let mut ids: Vec<String> = Vec::new();
    for m in list.into_iter().flatten() {
        let id = m["id"].as_str().or_else(|| m["name"].as_str()).or_else(|| m.as_str()).map(str::trim);
        if let Some(id) = id.filter(|i| plausible_id(i)) {
            if !ids.iter().any(|x| x == id) { ids.push(id.to_owned()); }
        }
        if ids.len() >= MAX_MODELS { break; }
    }
    if ids.is_empty() { Err("it lists no models".into()) } else { Ok(ids) }
}

fn plausible_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 200 && !id.chars().any(|c| c.is_control() || c == '"' || c == '\\')
}

/// The model the test asks: the first that is not an embedding, speech, image, moderation or rerank model.
pub fn test_pick(models: &[String]) -> Option<&str> {
    const NOT_CHAT: [&str; 9] = ["embed", "whisper", "tts", "rerank", "moderation", "dall-e", "image", "transcribe", "audio"];
    models.iter().find(|m| { let l = m.to_ascii_lowercase(); !NOT_CHAT.iter().any(|w| l.contains(w)) }).or(models.first()).map(String::as_str)
}

/// The test request's body: one user message, a few tokens, no stream.
pub fn test_body(model: &str) -> Value {
    json!({"model": model, "messages": [{"role": "user", "content": TEST_PROMPT}], "max_tokens": 16, "stream": false})
}

/// Test: one tiny chat completion (`POST <base>/chat/completions`) on `model`. Ok with how long it took when the
/// answer has a choice.
pub fn test_model(base: &str, key: Option<&str>, model: &str) -> Result<Duration, Failure> {
    let host = host_of(base);
    let client = http(TEST_TIMEOUT).map_err(|e| Failure { kind: None, status: None, words: e })?;
    let started = Instant::now();
    let mut request = client.post(format!("{base}/chat/completions")).json(&test_body(model));
    if let Some(k) = key { request = request.bearer_auth(k); }
    let response = request.send().map_err(|e| Failure::transport(&e, key, &host))?;
    let status = response.status().as_u16();
    let body = response.text().unwrap_or_default();
    if !(200..300).contains(&status) { return Err(Failure::classify(Some(status), &body, key, &host)); }
    let v: Value = serde_json::from_str(&body).map_err(|_| Failure::unreadable("its reply is not JSON", &host))?;
    if !v["choices"].as_array().is_some_and(|c| !c.is_empty()) { return Err(Failure::unreadable("its reply has no choices", &host)); }
    Ok(started.elapsed())
}

/// Test with what is saved: the Keychain's URL and key, on `model` (the picker's Test row).
#[allow(dead_code)] // the unified picker's Test row (pub1204/picker) calls it
pub fn test_saved(model: &str) -> Result<Duration, String> {
    let p = agent::provider::provider(agent::provider::CUSTOM).ok_or("no custom provider")?;
    let base = agent::provider::base_url(p).ok_or("Custom provider: not connected")?;
    let key = agent::provider::api_key(p).ok().and_then(|k| key_of(&k).ok().flatten());
    test_model(&base, key.as_deref(), model).map_err(|f| f.words)
}

// ---------------------------------------------------------------------------------------------------------
// OpenCode.

/// OpenCode's major version: its settings' native shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Generation {
    /// 1.x: `provider.<id>` with `npm`, `options`.
    V1,
    /// 2.x: `providers.<id>` with `package`, `settings` (it still reads the 1.x shape).
    V2,
}

/// The generation in `opencode --version`'s output ("2.4.4", "opencode 1.18.31"); `None` when no version is in it.
pub fn generation_of(version: &str) -> Option<Generation> {
    let word = version.split_whitespace().find(|w| w.trim_start_matches('v').chars().next().is_some_and(|c| c.is_ascii_digit()))?;
    let major: u32 = word.trim_start_matches('v').split('.').next()?.parse().ok()?;
    Some(if major >= 2 { Generation::V2 } else { Generation::V1 })
}

/// Where OpenCode may be: T3's configured binary first, then its installer's, Homebrew's and the usual npm and bun
/// homes, then each folder of `path` (the app's PATH is short, so the fixed places come first).
pub fn opencode_candidates(home: &Path, t3_binary: Option<&Path>, path: Option<&str>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = t3_binary.filter(|p| p.is_absolute()).map(Path::to_path_buf).into_iter().collect();
    out.push(home.join(".opencode/bin/opencode"));
    out.push(PathBuf::from("/opt/homebrew/bin/opencode"));
    out.push(PathBuf::from("/usr/local/bin/opencode"));
    out.push(home.join(".local/bin/opencode"));
    out.push(home.join(".bun/bin/opencode"));
    out.push(home.join(".npm-global/bin/opencode"));
    for dir in path.unwrap_or_default().split(':').filter(|d| !d.is_empty()) {
        let p = Path::new(dir).join("opencode");
        if !out.contains(&p) { out.push(p); }
    }
    out
}

/// The first candidate that is an executable file.
pub fn find_opencode(candidates: &[PathBuf]) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    candidates.iter().find(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)).cloned()
}

/// Runs `command` for at most `limit`; its output, or why it failed. Its stdout and stderr are read only after it ends
/// (these commands print a line or two).
fn run(mut command: std::process::Command, limit: Duration) -> Result<std::process::Output, String> {
    use std::process::Stdio;
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().map_err(|e| e.to_string()),
            Ok(None) if started.elapsed() >= limit => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("no answer within {} s", limit.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// `opencode --version`'s generation.
pub fn opencode_generation(binary: &Path) -> Result<Generation, String> {
    let mut c = std::process::Command::new(binary);
    c.arg("--version");
    let out = run(c, COMMAND_TIMEOUT).map_err(|e| format!("OpenCode did not start: {e}"))?;
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    generation_of(&text).ok_or_else(|| "OpenCode did not say its version".to_string())
}

/// Installs OpenCode with its own installer (`INSTALL_URL`, over https): the script is downloaded into `scratch`, run
/// with `--no-modify-path` (no shell profile is edited; T3 gets the binary's full path instead) and removed. Returns
/// `~/.opencode/bin/opencode`. Written 4 Dec, not run by day; the night's lab run uses a scratch HOME.
pub fn install_opencode(home: &Path, scratch: &Path) -> Result<PathBuf, String> {
    let client = http(Duration::from_secs(60))?;
    let response = client.get(INSTALL_URL).send().map_err(|e| format!("OpenCode\u{2019}s installer did not download: {e}"))?;
    if !response.status().is_success() { return Err(format!("OpenCode\u{2019}s installer did not download ({})", response.status().as_u16())); }
    let script = response.text().map_err(|e| format!("OpenCode\u{2019}s installer did not download: {e}"))?;
    if !script.starts_with("#!") { return Err("OpenCode\u{2019}s installer is not a script".into()); }
    std::fs::create_dir_all(scratch).map_err(|e| format!("{}: {e}", scratch.display()))?;
    let file = scratch.join(format!("opencode-install-{}.sh", std::process::id()));
    std::fs::write(&file, script.as_bytes()).map_err(|e| format!("{}: {e}", file.display()))?;
    let mut c = std::process::Command::new("/bin/bash");
    c.arg(&file).arg("--no-modify-path").env("HOME", home);
    let out = run(c, INSTALL_TIMEOUT);
    let _ = std::fs::remove_file(&file);
    let out = out.map_err(|e| format!("OpenCode\u{2019}s installer failed: {e}"))?;
    let bin = home.join(".opencode/bin/opencode");
    if !out.status.success() || !bin.is_file() {
        let tail = String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or_default().to_owned();
        return Err(format!("OpenCode\u{2019}s installer failed{}", if tail.is_empty() { String::new() } else { format!(": {tail}") }));
    }
    Ok(bin)
}

/// On OpenCode 2, `opencode reload`: a running server reads its settings again (1.x has none; T3 starts its server
/// with the instance). Best effort: a failure is a log line.
pub fn reload_opencode(binary: &Path, generation: Generation) -> Option<String> {
    if generation != Generation::V2 { return None; }
    let mut c = std::process::Command::new(binary);
    c.arg("reload");
    match run(c, COMMAND_TIMEOUT) {
        Ok(out) if out.status.success() => None,
        Ok(out) => Some(format!("opencode reload exited {}", out.status.code().unwrap_or(-1))),
        Err(e) => Some(format!("opencode reload: {e}")),
    }
}

/// OpenCode's global settings folder.
pub fn opencode_dir(home: &Path) -> PathBuf { home.join(".config/opencode") }

/// OpenCode's global settings file: the `.jsonc` or `.json` there is, else a new `opencode.json` (harness.rs's order).
pub fn opencode_config(home: &Path) -> PathBuf {
    let dir = opencode_dir(home);
    ["opencode.jsonc", "opencode.json"].iter().map(|n| dir.join(n)).find(|p| p.exists()).unwrap_or_else(|| dir.join("opencode.json"))
}

/// The provider's display name in T3's lists: "Custom (<host>)".
pub fn display_name(base: &str) -> String { format!("Custom ({})", host_of(base)) }

/// `config` with the provider `PROVIDER_ID` set to `base` and `models`, its key read from `key_ref` (a `{file:…}`
/// reference; `None`: a keyless server), in `generation`'s native shape; the other shape's entry of the same id is
/// removed (an upgrade from 1.x leaves no second, older entry). Everything else stays.
pub fn with_provider(config: Value, generation: Generation, base: &str, models: &[String], key_ref: Option<&str>) -> Value {
    let mut config = if config.is_object() { config } else { json!({}) };
    let mut options = json!({"baseURL": base});
    if let Some(k) = key_ref { options["apiKey"] = json!(k); }
    let listed: serde_json::Map<String, Value> = models.iter().map(|m| (m.clone(), json!({"name": m}))).collect();
    let name = display_name(base);
    let (key, other, entry) = match generation {
        Generation::V1 => ("provider", "providers", json!({"npm": "@ai-sdk/openai-compatible", "name": name, "options": options, "models": listed})),
        Generation::V2 => ("providers", "provider", json!({"name": name, "package": "@opencode/ai/providers/openai-compatible", "settings": options, "models": listed})),
    };
    if !config[key].is_object() { config[key] = json!({}); }
    config[key][PROVIDER_ID] = entry;
    drop_entry(&mut config, other);
    allow_provider(&mut config, true);
    // ---- custom1204 ---- No prompts: the harness's own no-prompt rule (`harness apply` writes the same), so OpenCode
    // never stops for an approval outside T3 either (T3 sets a thread's rules from its runtime mode, full access by
    // default, and Heimdall's background jobs on OpenCode ask for full access: `background_t3::runtime_mode`).
    heimdall_emergency::harness::with_opencode_permission(config).0
}

/// ---- custom1204 ---- OpenCode's provider allowlist and blocklist: an `enabled_providers` list loads only the
/// providers it names, and `disabled_providers` none it names, so a provider left out of one is never listed and T3
/// never sees its models (a file that allows only `opencode-go` hid it). On connect the provider joins
/// an allowlist that exists and leaves the blocklist; on disconnect it leaves the allowlist, which stays even when
/// empty (removing it would widen OpenCode from those providers to every one). No allowlist is made where there was
/// none.
fn allow_provider(config: &mut Value, on: bool) {
    let Some(map) = config.as_object_mut() else { return };
    if let Some(list) = map.get_mut("enabled_providers").and_then(Value::as_array_mut) {
        let listed = list.iter().any(|p| p == PROVIDER_ID);
        if on && !listed { list.push(json!(PROVIDER_ID)); }
        if !on { list.retain(|p| p != PROVIDER_ID); }
    }
    if on {
        if let Some(list) = map.get_mut("disabled_providers").and_then(Value::as_array_mut) { list.retain(|p| p != PROVIDER_ID); }
    }
}

// ---- night1206 fallback ---- (bug note 2026-12-06T13-26-58 point 3)
/// `config` with OpenCode's title model (`small_model`, which also writes its session summaries) set to `model`, a T3
/// model id such as `heimdall-custom/qwen`, so a thread's title never goes to a model OpenCode picks for itself (older
/// OpenCode took a small model of the same provider, else its own free cloud one; morgen, 6 Dec: "its using some random
/// models in open code"). `None` (Disconnect) removes the Custom provider's own. Only a title model that is unset or a
/// local one (`local_fallback::is_local_model`) is changed: one the user chose on a cloud provider stays. A 1.x key;
/// OpenCode 2 reads the 1.x shape.
pub fn with_small_model(config: Value, model: Option<&str>) -> Value {
    let mut config = if config.is_object() { config } else { json!({}) };
    let ours = config.get("small_model").is_none_or(|v| v.as_str().is_some_and(crate::local_fallback::is_local_model));
    if !ours { return config; }
    match model {
        Some(m) => config["small_model"] = json!(m),
        None if config["small_model"].as_str().is_some_and(is_custom_model) => { config.as_object_mut().map(|o| o.remove("small_model")); }
        None => {}
    }
    config
}
/// The relay starts on the local model `model` (a T3 id, `heimdall-custom/…` or another local OpenCode provider):
/// OpenCode's title model becomes it (`with_small_model`). Only an OpenCode settings file that exists is changed, and
/// only when the value changes. True when written.
pub fn set_title_model(env: &Env, model: &str) -> Result<bool, String> {
    let config = opencode_config(&env.home);
    if !config.exists() { return Ok(false); }
    let (old, commented) = read_settings(&config)?;
    let new = with_small_model(old.clone(), Some(model));
    if new == old { return Ok(false); }
    if commented { backup(&config, &env.backups())?; }
    write_settings(&config, &new)?;
    Ok(true)
}
/// `set_title_model` off the caller's thread, logged.
pub fn title_model_in_background(model: String) {
    let spawned = std::thread::Builder::new().name("opencode-title-model".into()).spawn(move || match set_title_model(&Env::current(), &model) {
        Ok(true) => eprintln!("custom provider: OpenCode's title model is now {model}"),
        Ok(false) => {}
        Err(e) => eprintln!("custom provider: OpenCode's title model not set: {e}"),
    });
    if let Err(e) = spawned { eprintln!("custom provider: no thread: {e}"); }
}
// ---- end night1206 fallback ----

/// `config` without the provider, in either shape (Disconnect).
pub fn without_provider(config: Value) -> Value {
    let mut config = if config.is_object() { config } else { return config };
    drop_entry(&mut config, "provider");
    drop_entry(&mut config, "providers");
    allow_provider(&mut config, false);
    config
}

/// Removes `PROVIDER_ID` from `config[section]`, and the section when it is left empty.
fn drop_entry(config: &mut Value, section: &str) {
    let Some(map) = config.as_object_mut() else { return };
    let empty = match map.get_mut(section).and_then(Value::as_object_mut) {
        Some(o) => { o.remove(PROVIDER_ID); o.is_empty() }
        None => false,
    };
    if empty { map.remove(section); }
}

/// JSONC as JSON: `//` and `/* */` comments and trailing commas removed, strings untouched. OpenCode's own file may
/// be JSONC; a commented file is backed up before it is written back as plain JSON.
pub fn strip_jsonc(text: &str) -> String {
    // Comments first.
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let (mut i, mut in_string) = (0, false);
    while i < chars.len() {
        let c = chars[i];
        if in_string {
            out.push(c);
            if c == '\\' && i + 1 < chars.len() { out.push(chars[i + 1]); i += 2; continue; }
            if c == '"' { in_string = false; }
            i += 1;
            continue;
        }
        if c == '"' { in_string = true; out.push(c); i += 1; continue; }
        if c == '/' && chars.get(i + 1) == Some(&'/') {
            while i < chars.len() && chars[i] != '\n' { i += 1; }
            continue;
        }
        if c == '/' && chars.get(i + 1) == Some(&'*') {
            i += 2;
            while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) { i += 1; }
            i += 2;
            continue;
        }
        out.push(c);
        i += 1;
    }
    // Then trailing commas: a comma whose next non-space character closes an object or array.
    let chars: Vec<char> = out.chars().collect();
    let mut clean = String::with_capacity(out.len());
    let (mut i, mut in_string) = (0, false);
    while i < chars.len() {
        let c = chars[i];
        if in_string {
            clean.push(c);
            if c == '\\' && i + 1 < chars.len() { clean.push(chars[i + 1]); i += 2; continue; }
            if c == '"' { in_string = false; }
            i += 1;
            continue;
        }
        if c == '"' { in_string = true; }
        if c == ',' {
            let next = chars[i + 1..].iter().find(|x| !x.is_whitespace());
            if matches!(next, Some('}') | Some(']')) { i += 1; continue; }
        }
        clean.push(c);
        i += 1;
    }
    clean
}

/// Reads a settings file as JSON (missing or blank: `{}`); a JSONC file is read through `strip_jsonc`. Also whether it
/// had to be stripped (then it is backed up before a write).
pub fn read_settings(file: &Path) -> Result<(Value, bool), String> {
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((json!({}), false)),
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    if text.trim().is_empty() { return Ok((json!({}), false)); }
    if let Ok(v) = serde_json::from_str::<Value>(&text) { return Ok((v, false)); }
    serde_json::from_str::<Value>(&strip_jsonc(&text)).map(|v| (v, true)).map_err(|e| format!("{} is not JSON ({e}); left alone", file.display()))
}

/// Writes `value` to `file` as pretty JSON, atomically, keeping its mode (0600 when new) and, for a symlink, writing
/// where it points.
pub fn write_settings(file: &Path, value: &Value) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let file = std::fs::canonicalize(file).ok().filter(|_| file.is_symlink()).unwrap_or_else(|| file.to_path_buf());
    let dir = file.parent().ok_or("the settings file has no folder")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mode = std::fs::metadata(&file).map(|m| m.permissions().mode() & 0o777).unwrap_or(0o600);
    let tmp = dir.join(format!(".heimdall-custom.{}.tmp", std::process::id()));
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())? + "\n";
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(mode).open(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    f.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode)).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &file).map_err(|e| format!("{}: {e}", file.display()))
}

/// A copy of `file` in `backups` (`opencode-<name>.<unix time>`), when it exists.
fn backup(file: &Path, backups: &Path) -> Result<(), String> {
    if !file.exists() { return Ok(()); }
    std::fs::create_dir_all(backups).map_err(|e| format!("{}: {e}", backups.display()))?;
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let name = format!("opencode-{}.{secs}", file.file_name().and_then(|n| n.to_str()).unwrap_or("settings"));
    std::fs::copy(file, backups.join(name)).map(|_| ()).map_err(|e| format!("backup of {}: {e}", file.display()))
}

/// Writes the key OpenCode reads, 0600, and returns its `{file:…}` reference; `None` removes the file (a keyless
/// server).
pub fn write_key_file(home: &Path, key: Option<&str>) -> Result<Option<String>, String> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let dir = opencode_dir(home);
    let file = dir.join(KEY_FILE);
    let Some(key) = key else {
        let _ = std::fs::remove_file(&file);
        return Ok(None);
    };
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let tmp = dir.join(format!(".{KEY_FILE}.{}.tmp", std::process::id()));
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    f.write_all(key.as_bytes()).map_err(|e| e.to_string())?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &file).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(Some(format!("{{file:{}}}", file.display())))
}

/// ---- agent install ---- The endpoint as OpenCode has it (either shape): its base URL, its key (from `KEY_FILE`), and
/// its models. `None` when no Custom provider is connected.
pub fn saved_in_opencode(home: &Path) -> Option<(String, Option<String>, Vec<String>)> {
    let (config, _) = read_settings(&opencode_config(home)).ok()?;
    let entry = config["provider"].get(PROVIDER_ID).or_else(|| config["providers"].get(PROVIDER_ID))?;
    let options = entry.get("options").or_else(|| entry.get("settings"))?;
    let base = options["baseURL"].as_str()?.to_owned();
    let key = options["apiKey"].as_str().map(|_| std::fs::read_to_string(opencode_dir(home).join(KEY_FILE)).ok()).flatten().map(|k| k.trim().to_owned());
    let models = entry["models"].as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default();
    Some((base, key, models))
}
/// `Heimdall setup --verify`'s custom item: one tiny request to the connected endpoint, as `connect` tests it. `None`:
/// no Custom provider connected.
pub fn probe_saved(home: &Path) -> Option<Result<String, String>> {
    let (base, key, models) = saved_in_opencode(home)?;
    let Some(model) = test_pick(&models) else { return Some(Err(format!("{} lists no models in OpenCode's settings", host_of(&base)))) };
    Some(test_model(&base, key.as_deref(), model).map(|took| format!("{model} at {} answered in {} ms", host_of(&base), took.as_millis())).map_err(|f| f.words))
}

/// What a connect sends so the endpoint is used where nothing is chosen yet: its tested model (`test_pick`) as the
/// main agent's and Background Tasks' model when they have none (`UiAction::AdoptCustomModel`; the paste is the
/// choice to use it). `None` when it lists no model.
pub fn adopt_action(instance: &str, models: &[String]) -> Option<ui::UiAction> {
    test_pick(models).map(|m| ui::UiAction::AdoptCustomModel { instance: instance.to_owned(), model: Connected::slug(m) })
}

// ---------------------------------------------------------------------------------------------------------
// T3 Code.

/// T3 Code's settings file (T3 reloads it when it changes; harness.rs writes it the same way).
pub fn t3_settings(home: &Path) -> PathBuf { home.join(".t3/userdata/settings.json") }

/// T3's catalog with the Custom models in it (moved to `t3::client::capabilities_with_custom` in review 1205, so
/// `delegate_task` reads the same list).
pub use t3::client::{add_custom_models, capabilities_with_custom as capabilities};


/// The binary T3's OpenCode instance names, if any.
pub fn t3_opencode_binary(settings: &Value) -> Option<PathBuf> {
    settings["providerInstances"].as_object()?.values()
        .find(|i| i["driver"] == T3_DRIVER)
        .and_then(|i| i["config"]["binaryPath"].as_str()).map(str::trim).filter(|s| !s.is_empty()).map(PathBuf::from)
}

/// T3's settings with its OpenCode instance on: the one already there (the default `opencode` first), else a new
/// `opencode` instance; `enabled` true (T3 leaves OpenCode off by default), and `binary` as its path unless a path that
/// exists is already set. Everything else stays. Also the instance's id.
pub fn with_opencode_enabled(settings: Value, binary: &Path) -> (Value, String) {
    let mut settings = if settings.is_object() { settings } else { json!({}) };
    if !settings["providerInstances"].is_object() { settings["providerInstances"] = json!({}); }
    let instances = settings["providerInstances"].as_object_mut().expect("an object");
    let id = if instances.get(T3_INSTANCE).is_some_and(|i| i["driver"] == T3_DRIVER) {
        T3_INSTANCE.to_owned()
    } else if let Some(other) = instances.iter().find(|(_, i)| i["driver"] == T3_DRIVER).map(|(k, _)| k.clone()) {
        other
    } else if instances.contains_key(T3_INSTANCE) {
        format!("{T3_INSTANCE}_heimdall")
    } else {
        T3_INSTANCE.to_owned()
    };
    let entry = instances.entry(id.clone()).or_insert_with(|| json!({"driver": T3_DRIVER}));
    if !entry.is_object() { *entry = json!({"driver": T3_DRIVER}); }
    entry["enabled"] = json!(true);
    if !entry["config"].is_object() { entry["config"] = json!({}); }
    // T3 reads `config.enabled` too, and a false there keeps the instance off.
    if entry["config"]["enabled"] == false { entry["config"]["enabled"] = json!(true); }
    let set = entry["config"]["binaryPath"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(PathBuf::from);
    if set.as_ref().is_none_or(|p| p.is_absolute() && !p.exists()) {
        entry["config"]["binaryPath"] = json!(binary.display().to_string());
    }
    (settings, id)
}

// ---------------------------------------------------------------------------------------------------------
// Connect and disconnect.

/// Where `connect` works: the user's home (OpenCode's and T3's settings), Heimdall's data folder (backups, the
/// installer's scratch).
#[derive(Clone, Debug)]
pub struct Env {
    pub home: PathBuf,
    pub data: PathBuf,
}

impl Env {
    pub fn current() -> Env {
        Env { home: heimdall_home::Env::current().user_home, data: heimdall_home::data_dir() }
    }
    fn backups(&self) -> PathBuf { self.data.join("harness-backups") }
}

/// The steps outside Heimdall's files: the Keychain, OpenCode's binary and its reload. `Real` in the app; tests fake
/// them.
pub trait Host {
    /// Keeps the URL and key in the login Keychain (`None`: keyless).
    fn save_endpoint(&self, base: &str, key: Option<&str>) -> Result<(), String>;
    /// Forgets them.
    fn forget_endpoint(&self) -> Result<(), String>;
    /// OpenCode's binary (found, else installed) and its generation; `t3_binary`: the path T3's instance names.
    fn opencode(&self, env: &Env, t3_binary: Option<&Path>) -> Result<(PathBuf, Generation), String>;
    /// After the settings are written: a log line when the reload failed.
    fn reload(&self, binary: &Path, generation: Generation) -> Option<String>;
    /// T3 Code is installed but has never run (no `~/.t3/userdata`): opens it in the background and waits for its data
    /// folder. True once the folder is there. Tests leave T3 Code alone.
    fn start_t3(&self, _env: &Env) -> bool { false }
}

/// Opens the installed T3 Code in the background (`open -g`, no window brought forward) when its data folder is
/// missing, and waits up to `wait` for the folder. VM run D, 5 Dec: Heimdall installs and connects T3 Code but never
/// opened it, so a Mac whose T3 Code had never run stopped the own server with "T3 Code has not run on this Mac yet".
pub fn start_t3_once(home: &Path, wait: Duration) -> bool {
    let userdata = home.join(".t3/userdata");
    if userdata.is_dir() { return true; }
    let found = t3::install::detect(home, &t3::install::app_dirs(home));
    let Some(app) = found.best() else { return false };
    let opened = std::process::Command::new("/usr/bin/open").arg("-g").arg(&app.path).status().is_ok_and(|s| s.success());
    if !opened { return false; }
    let until = Instant::now() + wait;
    while Instant::now() < until {
        if userdata.is_dir() { return true; }
        std::thread::sleep(Duration::from_millis(500));
    }
    userdata.is_dir()
}

/// The app's steps.
pub struct Real;

impl Host for Real {
    fn save_endpoint(&self, base: &str, key: Option<&str>) -> Result<(), String> {
        let p = agent::provider::provider(agent::provider::CUSTOM).ok_or("no custom provider")?;
        agent::provider::save_endpoint(p, base, key).map_err(|e| format!("Keychain: {e}"))
    }
    fn forget_endpoint(&self) -> Result<(), String> {
        let p = agent::provider::provider(agent::provider::CUSTOM).ok_or("no custom provider")?;
        agent::provider::forget_key(p).map_err(|e| format!("Keychain: {e}"))
    }
    fn opencode(&self, env: &Env, t3_binary: Option<&Path>) -> Result<(PathBuf, Generation), String> {
        let path = std::env::var("PATH").ok();
        let binary = match find_opencode(&opencode_candidates(&env.home, t3_binary, path.as_deref())) {
            Some(b) => b,
            None => install_opencode(&env.home, &env.data.join("tmp"))?,
        };
        let generation = opencode_generation(&binary)?;
        Ok((binary, generation))
    }
    fn reload(&self, binary: &Path, generation: Generation) -> Option<String> { reload_opencode(binary, generation) }
    fn start_t3(&self, env: &Env) -> bool { start_t3_once(&env.home, Duration::from_secs(90)) }
}

/// What a connect did.
#[allow(dead_code)] // the app reads only `lines`; the tests and the picker the rest
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Connected {
    pub base: String,
    pub models: Vec<String>,
    /// T3's OpenCode instance the models are under.
    pub instance: String,
    pub generation: Generation,
    /// The log lines, none holding the key.
    pub lines: Vec<String>,
}

impl Connected {
    /// T3's id of a listed model: `heimdall-custom/<model>`.
    #[allow(dead_code)] // the tests and the picker
    pub fn slug(model: &str) -> String { format!("{PROVIDER_ID}/{model}") }
}

/// Connect: the steps in the module's header, in order. Err with the words to show; nothing is written when the URL,
/// the model list or the test stops it. Never call from an async task (blocking HTTP).
pub fn connect(env: &Env, url: &str, key: &str, host: &dyn Host) -> Result<Connected, String> {
    let base = validate_base_url(url)?;
    let key = key_of(key)?;
    let key = key.as_deref();
    let t3_file = t3_settings(&env.home);
    let mut lines = vec![];
    let models = list_models(&base, key).map_err(|f| f.words)?;
    lines.push(format!("custom provider: {} model{} at {base}", models.len(), if models.len() == 1 { "" } else { "s" }));
    if let Some(model) = test_pick(&models) {
        match test_model(&base, key, model) {
            Ok(took) => lines.push(format!("custom provider: test reply from {model} in {} ms", took.as_millis())),
            Err(f) if f.stops_connect() => return Err(f.words),
            Err(f) => lines.push(format!("custom provider: test on {model} failed, connected anyway: {}", f.words)),
        }
    }
    // VM run C, 5 Dec: T3 Code writes settings.json only once a setting differs from its defaults, so a new install
    // with no agent account has none yet; its data folder says it has run, and the file is then created here. Never
    // run (VM run D): opened once in the background, after the server answered (review 1205: a typo shows at once).
    if !t3_file.exists() && !t3_file.parent().is_some_and(Path::is_dir) && !host.start_t3(env) {
        return Err("T3 Code isn't set up on this Mac yet: connect T3 Code, open it once, then connect again".into());
    }
    host.save_endpoint(&base, key)?;
    let (t3_now, _) = read_settings(&t3_file)?;
    let (binary, generation) = host.opencode(env, t3_opencode_binary(&t3_now).as_deref())?;
    lines.push(format!("custom provider: OpenCode {} at {}", match generation { Generation::V1 => "1.x", Generation::V2 => "2.x" }, binary.display()));
    let key_ref = write_key_file(&env.home, key)?;
    let config = opencode_config(&env.home);
    let (old, commented) = read_settings(&config)?;
    if commented || config.exists() { backup(&config, &env.backups())?; }
    let new = with_provider(old.clone(), generation, &base, &models, key_ref.as_deref());
    // ---- night1206 fallback ---- OpenCode's titles on the endpoint, never a model OpenCode picks for itself; a title
    // model already set stays (the relay's start names the model it runs, `set_title_model`).
    let new = match test_pick(&models) { Some(m) if new.get("small_model").is_none() => with_small_model(new, Some(&Connected::slug(m))), _ => new };
    if new != old { write_settings(&config, &new)?; }
    lines.push(format!("custom provider: OpenCode settings {} ({}){}", if new != old { "written" } else { "unchanged" }, config.display(),
        if commented { ", its comments kept only in the backup" } else { "" }));
    let mut instance = String::new();
    heimdall_emergency::approvals::rewrite_json(&t3_file, |v| { let (v, id) = with_opencode_enabled(v, &binary); instance = id; v })?;
    lines.push(format!("custom provider: T3 Code\u{2019}s OpenCode instance `{instance}` on"));
    if !agent::accounts::allowed(&instance) { lines.push(format!("custom provider: `{instance}` joins the allowed accounts (the paste is the choice to use it)")); }
    if let Some(line) = host.reload(&binary, generation) { lines.push(line); }
    let lines = lines.into_iter().map(|l| scrub(&l, key)).collect();
    Ok(Connected { base, models, instance, generation, lines })
}

/// Disconnect: the provider leaves OpenCode's settings, its key file goes, and the Keychain forgets the URL and key.
/// T3's OpenCode instance stays on (other OpenCode providers may use it).
pub fn disconnect(env: &Env, host: &dyn Host) -> Result<Vec<String>, String> {
    let mut lines = vec![];
    let config = opencode_config(&env.home);
    if config.exists() {
        let (old, commented) = read_settings(&config)?;
        let new = with_small_model(without_provider(old.clone()), None); // ---- night1206 fallback ----
        if new != old {
            if commented { backup(&config, &env.backups())?; }
            write_settings(&config, &new)?;
            lines.push(format!("custom provider: removed from {}", config.display()));
        }
    }
    write_key_file(&env.home, None)?;
    host.forget_endpoint()?;
    lines.push("custom provider: disconnected".into());
    Ok(lines)
}

/// The app's Connect: `connect` on its own thread, the log lines to stderr, the panel told how it went
/// (`UiUpdate::ProviderConnected`, which closes it or shows why).
/// ---- custom1204 allow ---- A connect that worked puts T3's OpenCode instance on the allowed accounts (`menu`:
/// `UiAction::AllowAccount`): the paste is the user's choice to use the endpoint, so a model they then pick on it runs
/// there instead of moving to an allowed account.
pub fn connect_in_background(provider: String, url: String, key: String, menu: Option<crate::mcp_actions::MenuCallback>) {
    let spawned = std::thread::Builder::new().name("custom-provider".into()).spawn(move || {
        let result = match connect(&Env::current(), &url, &key, &Real) {
            Ok(done) => {
                for l in &done.lines { eprintln!("{l}"); }
                // An OpenCode the connect installed gets Heimdall's MCP entry now, as at Connect, and the no-prompt pass
                // runs again for a T3 Code settings file the connect created (VM run D, 5 Dec).
                let data = Env::current().data;
                crate::setup_wizard::write_missing_now(&data);
                let choice = crate::settings::Settings::load(&data.join("settings.json")).ok().and_then(|s| s.harness_autonomy);
                crate::harness_autonomy::start(&data, choice, false);
                match &menu {
                    Some(m) => { m(allow_action(&done.instance)); if let Some(a) = adopt_action(&done.instance, &done.models) { m(a) } }
                    None => eprintln!("custom provider: the menu is not running; {} not added to the allowed accounts", done.instance),
                }
                Ok(())
            }
            Err(why) => { eprintln!("custom provider: not connected: {why}"); Err(why) }
        };
        ui::Ui::handle().send(ui::UiUpdate::ProviderConnected { provider, result });
    });
    if let Err(e) = spawned { eprintln!("custom provider: no thread: {e}"); }
}

/// What a connect sends so its instance joins the allowed accounts.
pub fn allow_action(instance: &str) -> ui::UiAction {
    ui::UiAction::AllowAccount { instance: instance.to_owned(), why: ALLOW_WHY.into() }
}
/// Why, in the line shown.
pub const ALLOW_WHY: &str = "you connected the Custom provider, which runs through it";
/// Whether `id` (a T3 model id) is one of the Custom provider's models: `heimdall-custom/<model>`.
pub fn is_custom_model(id: &str) -> bool { id.strip_prefix(PROVIDER_ID).is_some_and(|rest| rest.starts_with('/')) }

/// The app's Disconnect, on its own thread.
pub fn disconnect_in_background() {
    let spawned = std::thread::Builder::new().name("custom-provider".into()).spawn(|| {
        match disconnect(&Env::current(), &Real) {
            Ok(lines) => for l in lines { eprintln!("{l}"); },
            Err(why) => eprintln!("custom provider: disconnect failed: {why}"),
        }
    });
    if let Err(e) = spawned { eprintln!("custom provider: no thread: {e}"); }
}

#[cfg(test)]
#[path = "custom_opencode_tests.rs"]
mod tests;
