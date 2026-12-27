use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::Mutex,
};
use url::Url;
const MAX_BYTES: usize = 4 * 1024 * 1024;
/// The prefix of an error whose cause is only the caller's deadline (`call_deadline`): the connection is kept.
pub const TIMEOUT: &str = "T3_TIMEOUT";
pub const PROTOCOL: &str = "2025-06-18";
#[derive(Clone, Serialize, Deserialize)]
pub struct Credential {
    pub token: String,
    pub expires_ms: u64,
    pub environment: String,
    /// T3 rejected this credential (401: Toby revoked it in Settings → Connections). Kept across restarts so neither
    /// renewal nor a relaunch pairs again; only the Connect T3 click replaces it.
    #[serde(default)]
    pub revoked: bool,
}
// Intentionally no Debug on credential/client/transport.
pub trait CredentialStore: Send + Sync {
    fn load(&self) -> Result<Option<Credential>>;
    fn save(&self, credential: &Credential) -> Result<()>;
}
pub struct Keychain;
/// The Keychain service of the T3 pairing credential. The public edition has its own, so it can never read the
/// personal app's pairing on the same Mac; the personal name never changes.
/// The pairing's label in T3's Connections.
const PAIRING_LABEL: &str = "Heimdall connection";
/// How this app names itself to T3 (pairing label and OAuth client). ---- rename (pub1204/rename) ---- The t3 edition is
/// plain Heimdall since 4 Dec (it said "Heimdall T3" only without a switchover marker; with one it already said this).
pub const CLIENT_NAME: &str = "Heimdall";
/// ---- t3native ---- The pairing's label and client name now: after a switchover Heimdall T3 names itself as the
/// installed Heimdall did (`heimdall_emergency::takeover`), so a renewed pairing reads the same in T3's Connections.
fn pairing_label() -> &'static str {
    if cfg!(feature = "t3-coexist") && heimdall_emergency::takeover::active() { "Heimdall connection" } else { PAIRING_LABEL }
}
fn client_name() -> &'static str {
    if cfg!(feature = "t3-coexist") && heimdall_emergency::takeover::active() { "Heimdall" } else { CLIENT_NAME }
}
pub const KEYCHAIN_SERVICE: &str = if cfg!(feature = "t3-identity") { "dev.heimdall.t3app.t3" } else if cfg!(feature = "public") { "com.tobynoskillson.heimdall.t3" } else { "dev.heimdall.t3" };
// ---- public-t3 (t3pub/edition, 28 Nov) ----
/// The user's Connect click over a pairing this build cannot read (`keychain::Cause::Unreadable`: the public app is
/// ad-hoc signed, so every update is another app to the Keychain). Automatic pairing never follows a store that cannot
/// answer; the click is the consent for one attempt, taken by the first client that connects (`Client::try_pair`).
static PAIR_OVER_UNREADABLE: AtomicBool = AtomicBool::new(false);
/// Why the last such attempt did not pair (cleared by the next click and by success).
static PAIR_FAILED: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
pub fn pair_over_unreadable() {
    *PAIR_FAILED.lock().unwrap_or_else(|e| e.into_inner()) = None;
    PAIR_OVER_UNREADABLE.store(true, Ordering::Release);
}
pub fn pair_failed() -> Option<String> {
    PAIR_FAILED.lock().unwrap_or_else(|e| e.into_inner()).clone()
}
// ---- end public-t3 ----
/// The pairing goes through `keychain` (the installed app's Keychain without a prompt or a wait; a test's or lab run's
/// isolated store; nothing for a bare build). Any failure there is `T3_UNAVAILABLE`, which every caller already handles
/// quietly, and never a reason to pair again (`needs_pairing`): 13 Nov, a bare binary's read of this item raised the
/// login-password dialog that stalled the installed app for nine hours.
impl CredentialStore for Keychain {
    fn load(&self) -> Result<Option<Credential>> {
        match keychain::read(KEYCHAIN_SERVICE, "oauth") {
            Ok(Some(bytes)) => Ok(Some(serde_json::from_slice(&bytes).context("T3 credential is invalid; reconnect T3")?)),
            Ok(None) => Ok(None),
            Err(e) => anyhow::bail!("T3_UNAVAILABLE: {e}"),
        }
    }
    fn save(&self, c: &Credential) -> Result<()> {
        keychain::write(KEYCHAIN_SERVICE, "oauth", KEYCHAIN_SERVICE, &serde_json::to_vec(c)?)
            .map_err(|e| anyhow::anyhow!("T3 pairing not saved: {e}; reconnect T3"))
    }
}
#[derive(Clone)]
struct Transport {
    origin: String,
    session: Option<String>,
    token: String,
    expires_ms: u64,
    catalog: Value,
}
pub struct Client {
    pub(crate) holds: std::sync::RwLock<Option<Arc<std::sync::Mutex<rusqlite::Connection>>>>,
    runtime: PathBuf,
    http: reqwest::Client,
    credentials: Arc<dyn CredentialStore>,
    transport: Mutex<Option<Arc<Transport>>>,
    connect: Mutex<()>,
    counter: AtomicU64,
    auth_required: AtomicBool,
    /// T3's own CLI (`~/.t3/bin/t3`, written by T3 Code). With it Heimdall connects itself: see `pair`.
    cli: Option<PathBuf>,
    /// No automatic pairing before this time (ms) after a failed attempt.
    pair_after: AtomicU64,
    /// Whether the user has allowed Heimdall to connect to T3 Code (the setup wizard's Connect). While false the
    /// client never reads T3's runtime file, pairs or calls T3, and reports T3 as unavailable.
    consent: Arc<AtomicBool>,
    /// Heimdall's data folder: each `t3_thread_launch` records its first message's digest there first, so Heimdall's
    /// Claude permission hook answers that thread's prompts (`heimdall_emergency::approvals`). None: nothing recorded.
    launches: Option<PathBuf>,
    /// The last port T3's runtime file named (0: none yet), and Heimdall's own copy of it on disk (`runtime_cache`):
    /// when T3's file is missing while T3 Code still runs, the port is probed instead (P0 23 Nov 23:19).
    last_port: AtomicU64,
    runtime_cache: Option<PathBuf>,
    /// The TCP ports a running T3 Code process listens on (the second fallback); `lsof` by default.
    port_finder: Arc<dyn Fn() -> Vec<u16> + Send + Sync>,
    /// No fallback search before this time (ms): the last one found no T3 (`NOT_FOUND_MS`).
    not_found_until: AtomicU64,
}
/// How long a fallback search that found no T3 is remembered: every call meanwhile reports T3 unavailable at once
/// instead of running `lsof` and probing again under the connect lock (review 24 Nov).
const NOT_FOUND_MS: u64 = 30_000;
/// `lsof` gets this long; it is killed after it.
const LSOF_TIMEOUT: Duration = Duration::from_secs(2);
/// A fallback probe of one port gets this long (a loopback T3 answers in milliseconds).
const PROBE_TIMEOUT: Duration = Duration::from_secs(1);
/// Heimdall's copy of the last good T3 runtime record (port and environment), in its data folder.
pub const RUNTIME_CACHE: &str = "t3-runtime-cache.json";
/// After a failed automatic connection, wait this long before trying again (a click retries at once).
const PAIR_BACKOFF_MS: u64 = 10 * 60 * 1000;
/// Renew the 30-day OAuth session this close to its expiry.
const RENEW_MS: u64 = 3 * 24 * 60 * 60 * 1000;
impl Client {
    pub fn new(runtime: PathBuf, credentials: Arc<dyn CredentialStore>) -> Result<Self> {
        Ok(Self {
            runtime,
            http: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(3))
                .build()?,
            credentials,
            holds: Default::default(),
            transport: Mutex::new(None),
            connect: Mutex::new(()),
            counter: AtomicU64::new(1),
            auth_required: AtomicBool::new(false),
            cli: None,
            pair_after: AtomicU64::new(0),
            consent: Arc::new(AtomicBool::new(true)),
            launches: None,
            last_port: AtomicU64::new(0),
            runtime_cache: None,
            port_finder: Arc::new(Vec::new),
            not_found_until: AtomicU64::new(0),
        })
    }
    /// Record every launch's first message under this data folder (see `launches`); the folder also keeps the copy of
    /// T3's last runtime record (`RUNTIME_CACHE`).
    pub fn with_launch_record(mut self, data: PathBuf) -> Self {
        self.runtime_cache = Some(data.join(RUNTIME_CACHE));
        self.launches = Some(data);
        self
    }
    /// Keep the copy of T3's last runtime record at this path (see `last_port`).
    pub fn with_runtime_cache(mut self, path: PathBuf) -> Self {
        self.runtime_cache = Some(path);
        self
    }
    /// Find a running T3 Code's listening ports with this instead of `lsof` (tests).
    pub fn with_port_finder(mut self, finder: Arc<dyn Fn() -> Vec<u16> + Send + Sync>) -> Self {
        self.port_finder = finder;
        self
    }
    /// Connect through this T3 CLI without a browser approval (see `pair`).
    pub fn with_cli(mut self, cli: PathBuf) -> Self {
        self.cli = Some(cli);
        self
    }
    /// Connect only while `consent` holds (the public edition's saved Connect choice). Without it: always.
    pub fn with_consent(mut self, consent: Arc<AtomicBool>) -> Self {
        self.consent = consent;
        self
    }
    /// T3's data folder (`<home>/.t3/userdata`): the one that holds this client's runtime file (islands1204: its
    /// provider event logs, read by `session`).
    pub fn data_dir(&self) -> Option<&std::path::Path> {
        self.runtime.parent()
    }
    pub fn local(credentials: Arc<dyn CredentialStore>) -> Result<Self> {
        let home = std::env::var_os("HOME").context("home directory unavailable")?;
        Ok(Self::new(
            PathBuf::from(&home).join(".t3/userdata/server-runtime.json"),
            credentials,
        )?
        .with_cli(PathBuf::from(home).join(".t3/bin/t3"))
        .with_port_finder(Arc::new(t3_listening_ports)))
    }
    async fn discover(&self) -> Result<(String, String)> {
        let read = tokio::fs::read(&self.runtime).await;
        let port = match read {
            Ok(bytes) => {
                ensure!(bytes.len() < 65536, "T3 discovery file exceeds bound");
                let runtime: Value =
                    serde_json::from_slice(&bytes).context("T3 discovery file is invalid")?;
                runtime["port"]
                    .as_u64()
                    .filter(|p| (1..=65535).contains(p))
                    .context("T3 discovery port is invalid")?
            }
            // P0 23 Nov 23:19: T3's runtime file vanished while T3 Code kept serving on its port, and every call said
            // "open T3 Code". A missing file is only a missing hint: the running T3 is looked for before giving up.
            Err(e) => {
                return match self.discover_without_file().await {
                    Some(found) => Ok(found),
                    None => Err(anyhow::Error::new(e)
                        .context("T3_UNAVAILABLE: open T3 Code; discovery file is unavailable")),
                }
            }
        };
        let origin = format!("http://127.0.0.1:{port}");
        let env = self.public(&origin, "/.well-known/t3/environment").await?;
        let id = env["environmentId"]
            .as_str()
            .context("T3 discovery lacks environment identity")?;
        self.remember_port(port, id);
        Ok((origin, id.into()))
    }
    /// Keeps the port T3's file named, in memory and in Heimdall's copy (written only when it changes).
    fn remember_port(&self, port: u64, environment: &str) {
        if self.last_port.swap(port, Ordering::AcqRel) == port {
            return;
        }
        if let Some(path) = &self.runtime_cache {
            let body = json!({"port": port, "environmentId": environment, "saved_ms": crate::now_ms()});
            if let Err(e) = std::fs::write(path, body.to_string()) {
                eprintln!("T3 runtime copy not saved: {e:#}");
            }
        }
    }
    /// T3's runtime file is missing: the last port it named (this run's, else Heimdall's copy from an earlier run),
    /// then the ports a running T3 Code process listens on, each probed for T3's environment. Which one answered is
    /// logged. With a stored pairing, only a server of its environment counts (review 24 Nov: another T3 Code, such as
    /// a second channel or a dev server, answering first would otherwise be taken for this one).
    async fn discover_without_file(&self) -> Option<(String, String)> {
        if crate::now_ms() < self.not_found_until.load(Ordering::Acquire) {
            return None;
        }
        let found = self.search_without_file().await;
        let until = if found.is_some() { 0 } else { crate::now_ms() + NOT_FOUND_MS };
        self.not_found_until.store(until, Ordering::Release);
        found
    }
    async fn search_without_file(&self) -> Option<(String, String)> {
        let paired = self.credentials.load().ok().flatten().map(|c| c.environment);
        let cached = Some(self.last_port.load(Ordering::Acquire))
            .filter(|p| *p != 0)
            .or_else(|| {
                let bytes = std::fs::read(self.runtime_cache.as_ref()?).ok()?;
                serde_json::from_slice::<Value>(&bytes).ok()?["port"].as_u64()
            })
            .filter(|p| (1..=65535).contains(p));
        if let Some(port) = cached {
            if let Some(found) = self.probe_port(port, paired.as_deref()).await {
                eprintln!("T3 discovery: {} is missing; T3 answered on its last known port {port} (fallback: cached port)", self.runtime.display());
                return Some(found);
            }
        }
        let finder = self.port_finder.clone();
        let ports = tokio::task::spawn_blocking(move || finder()).await.unwrap_or_default();
        for port in ports.into_iter().filter(|p| Some(u64::from(*p)) != cached) {
            if let Some(found) = self.probe_port(u64::from(port), paired.as_deref()).await {
                eprintln!("T3 discovery: {} is missing; the running T3 Code answered on port {port} (fallback: T3 Code process)", self.runtime.display());
                return Some(found);
            }
        }
        eprintln!("T3 discovery: {} is missing and no running T3 Code answered (cached port {cached:?})", self.runtime.display());
        None
    }
    /// T3 on `port`, when it answers with an environment id (`environment`'s, when one is given).
    async fn probe_port(&self, port: u64, environment: Option<&str>) -> Option<(String, String)> {
        let origin = format!("http://127.0.0.1:{port}");
        let env = self.public_within(&origin, "/.well-known/t3/environment", PROBE_TIMEOUT).await.ok()?;
        let id = env["environmentId"].as_str()?.to_owned();
        if environment.is_some_and(|e| e != id) {
            eprintln!("T3 discovery: port {port} is another T3 environment; skipped");
            return None;
        }
        self.last_port.store(port, Ordering::Release);
        Some((origin, id))
    }
    async fn public(&self, origin: &str, path: &str) -> Result<Value> {
        self.public_within(origin, path, Duration::from_secs(5)).await
    }
    async fn public_within(&self, origin: &str, path: &str, timeout: Duration) -> Result<Value> {
        let r = self
            .http
            .get(format!("{origin}{path}"))
            .timeout(timeout)
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("T3_UNAVAILABLE: open T3 Code and retry"))?;
        ensure!(
            r.status().is_success(),
            "T3 discovery failed; reopen T3 Code"
        );
        let bytes = bounded(r).await?;
        Ok(serde_json::from_slice(&bytes).context("T3 discovery returned invalid JSON")?)
    }
    /// Non-secret credential generation used to deduplicate reconnect notices.
    pub fn connection_notice_key(&self) -> String {
        self.credentials
            .load()
            .ok()
            .flatten()
            .map(|c| format!("{}:{}", c.environment, c.expires_ms))
            .unwrap_or_else(|| "unconnected".into())
    }
    pub fn expiry_notice(&self) -> Result<bool> {
        Ok(self
            .credentials
            .load()?
            .is_none_or(|c| c.expires_ms <= crate::now_ms() + 3 * 24 * 60 * 60 * 1000))
    }
    pub async fn invalidate(&self) {
        *self.transport.lock().await = None;
    }
    pub async fn catalog(&self) -> Result<Value> {
        Ok(self.ensure_connected().await?.catalog.clone())
    }
    /// Connect when T3 is running, pairing automatically when there is no usable credential or it is about to
    /// expire. `T3_UNAVAILABLE` means T3 Code is not running; `T3_AUTH_REQUIRED` that pairing failed too.
    pub async fn auto_connect(&self) -> Result<()> {
        self.ensure_connected().await.map(|_| ())
    }
    /// The stored credential was revoked by Toby (a 401, persisted).
    fn revoked(&self) -> bool {
        self.credentials.load().ok().flatten().is_some_and(|c| c.revoked)
    }
    /// True when the stored credential cannot be used as is: missing, expiring, or for another T3 environment.
    /// A store that cannot answer (a blocked Keychain) is not a missing credential: pairing again would only add
    /// another connection in T3 and fail to save it.
    fn needs_pairing(&self, environment: Option<&str>) -> bool {
        let Ok(stored) = self.credentials.load() else { return PAIR_OVER_UNREADABLE.load(Ordering::Acquire) };
        stored.is_none_or(|c| {
                c.expires_ms <= crate::now_ms() + RENEW_MS
                    || environment.is_some_and(|e| e != c.environment)
            })
    }
    /// Automatic pairing, rate limited after a failure. Returns whether a new credential was saved.
    /// A credential T3 rejected (401: revoked in Settings → Connections) is Toby's decision, so it is never
    /// replaced automatically; his Connect T3 click pairs again.
    async fn try_pair(&self, origin: &str, environment: &str) -> bool {
        // ---- public-t3 ---- the user's click: one attempt, past the backoff and an earlier refusal. Never set elsewhere.
        let clicked = PAIR_OVER_UNREADABLE.swap(false, Ordering::AcqRel);
        if self.cli.is_none()
            || (!clicked && (self.auth_required.load(Ordering::Acquire)
                || self.revoked()
                || crate::now_ms() < self.pair_after.load(Ordering::Acquire)))
        {
            if clicked { *PAIR_FAILED.lock().unwrap_or_else(|e| e.into_inner()) = Some("open T3 Code once, then Connect again".into()); }
            return false;
        }
        match self.pair(origin, environment).await {
            Ok(()) => true,
            Err(e) => {
                if clicked { *PAIR_FAILED.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("{e:#}")); }
                eprintln!("T3 automatic connection failed: {e:#}");
                self.pair_after.store(crate::now_ms() + PAIR_BACKOFF_MS, Ordering::Release);
                false
            }
        }
    }
    /// Connect without a browser: T3's own CLI issues a five-minute one-time pairing code (the code T3's
    /// sign-in page accepts), Heimdall submits it with its OAuth request for full access, then exchanges the
    /// code for the 30-day bearer as usual. The session appears as "Heimdall" in T3 Settings → Connections and
    /// can be revoked there.
    async fn pair(&self, origin: &str, environment: &str) -> Result<()> {
        let cli = self.cli.as_ref().context("T3 CLI unavailable")?;
        // The data directory that owns this server's runtime file: <home>/userdata/server-runtime.json.
        let home = self.runtime.parent().and_then(|p| p.parent()).context("T3 data directory unknown")?;
        let mut command = tokio::process::Command::new(cli);
        command
            .args(["auth", "pairing", "create", "--json", "--ttl", "5m", "--label", pairing_label()])
            .args(["--scope", "orchestration:read", "--scope", "orchestration:operate"])
            .args(["--scope", "settings:write", "--scope", "source-control:write"])
            .env("T3CODE_HOME", home)
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        let output = tokio::time::timeout(Duration::from_secs(45), command.output())
            .await
            .context("T3 CLI timed out")?
            .context("T3 CLI did not start; open T3 Code once to reinstall it")?;
        ensure!(output.status.success(), "T3 CLI refused to issue a pairing code");
        let issued: Value = serde_json::from_slice(&output.stdout).context("T3 CLI returned no JSON")?;
        let code = ["credential", "token", "code"]
            .iter()
            .find_map(|k| issued[*k].as_str())
            .context("T3 CLI returned no pairing code")?
            .to_owned();
        let discovery = self.public(origin, "/.well-known/oauth-authorization-server").await?;
        ensure!(discovery["issuer"] == origin, "T3 OAuth issuer mismatch");
        let register = endpoint(&discovery, "registration_endpoint", origin)?;
        let token = endpoint(&discovery, "token_endpoint", origin)?;
        // The approval page posts here; the code is the page's "pairing code" answer.
        let decision = format!("{origin}/oauth/mcp/decision");
        let redirect = "http://127.0.0.1/callback".to_string();
        let registration = self.http.post(register)
            .json(&json!({"client_name":client_name(),"redirect_uris":[redirect],"token_endpoint_auth_method":"none"}))
            .timeout(Duration::from_secs(10)).send().await
            .map_err(|_| anyhow::anyhow!("T3 OAuth registration failed"))?;
        ensure!(registration.status().is_success(), "T3 OAuth registration rejected");
        let reg: Value = serde_json::from_slice(&bounded(registration).await?)?;
        let client = reg["client_id"].as_str().context("T3 OAuth client ID missing")?.to_owned();
        let verifier = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
        let state = uuid::Uuid::new_v4().to_string();
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let resource = format!("{origin}/mcp");
        let response = self.http.post(decision)
            .json(&json!({"authorization":{"response_type":"code","client_id":client,"redirect_uri":redirect,
                "code_challenge":challenge,"code_challenge_method":"S256","state":state,"resource":resource},
                "decision":{"_tag":"pairing-code","access":"full-access","code":code}}))
            .timeout(Duration::from_secs(10)).send().await
            .map_err(|_| anyhow::anyhow!("T3 approval request failed"))?;
        let status = response.status();
        let body: Value = serde_json::from_slice(&bounded(response).await?).unwrap_or(Value::Null);
        ensure!(status.is_success(), "T3 declined the pairing code: {}", bounded_text(body["message"].as_str().unwrap_or("no reason"), 300));
        let to = Url::parse(body["redirectTo"].as_str().context("T3 approval lacks a redirect")?)?;
        let q = to.query_pairs().collect::<std::collections::HashMap<_, _>>();
        ensure!(!q.contains_key("error"), "T3 declined the sign-in");
        ensure!(q.get("state").is_some_and(|v| v == &state) && q.get("iss").is_some_and(|v| v == origin), "T3 approval state/issuer mismatch");
        let code = q.get("code").context("T3 approval lacks a code")?.to_string();
        self.exchange(&token, &code, &client, &redirect, &verifier, &resource, environment).await?;
        self.invalidate().await;
        self.auth_required.store(false, Ordering::Release);
        Ok(())
    }
    #[allow(clippy::too_many_arguments)]
    async fn exchange(&self, token: &str, code: &str, client: &str, redirect: &str, verifier: &str, resource: &str, environment: &str) -> Result<()> {
        let response = self
            .http
            .post(token)
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("client_id", client),
                ("redirect_uri", redirect),
                ("code_verifier", verifier),
                ("resource", resource),
            ])
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("T3 OAuth exchange failed; retry sign-in"))?;
        ensure!(
            response.status().is_success(),
            "T3 OAuth exchange rejected; click Connect T3 again"
        );
        let value: Value = serde_json::from_slice(&bounded(response).await?)?;
        ensure!(
            value["token_type"]
                .as_str()
                .is_some_and(|v| v.eq_ignore_ascii_case("bearer")),
            "T3 OAuth bearer type missing"
        );
        let seconds = value["expires_in"]
            .as_u64()
            .filter(|n| *n <= 31 * 24 * 60 * 60 && *n > 0)
            .context("T3 token expiry invalid")?;
        self.credentials.save(&Credential {
            token: value["access_token"]
                .as_str()
                .context("T3 access token missing")?
                .into(),
            expires_ms: crate::now_ms() + seconds * 1000,
            environment: environment.into(),
            revoked: false,
        })
    }
    async fn ensure_connected(&self) -> Result<Arc<Transport>> {
        // The same answer as a Mac without T3 Code, so every caller already handles it quietly.
        ensure!(self.consent.load(Ordering::Acquire), "T3_UNAVAILABLE: connect T3 Code in Setup first");
        let _lock = self.connect.lock().await;
        let renew = match self.transport.lock().await.as_ref() {
            Some(t) => t.expires_ms <= crate::now_ms() + RENEW_MS,
            None => self.cli.is_some() && self.needs_pairing(None),
        };
        if self.cli.is_some() && renew && crate::now_ms() >= self.pair_after.load(Ordering::Acquire) {
            // T3 must be running to pair; a closed T3 reports T3_UNAVAILABLE, not a sign-in problem.
            let (origin, environment) = self.discover().await?;
            if self.needs_pairing(Some(&environment)) {
                self.try_pair(&origin, &environment).await;
            }
        }
        ensure!(
            !self.auth_required.load(Ordering::Acquire),
            "T3_AUTH_REQUIRED: Connect T3 · click"
        );
        if let Some(t) = self.transport.lock().await.as_ref() {
            ensure!(
                t.expires_ms > crate::now_ms(),
                "T3_AUTH_REQUIRED: Connect T3 · click"
            );
            return Ok(Arc::clone(t));
        }
        let credential = self
            .credentials
            .load()?
            .context("T3_AUTH_REQUIRED: Connect T3 · click")?;
        ensure!(
            credential.expires_ms > crate::now_ms() && !credential.revoked,
            "T3_AUTH_REQUIRED: Connect T3 · click"
        );
        let (origin, environment) = self.discover().await?;
        ensure!(
            credential.environment == environment,
            "T3_AUTH_REQUIRED: environment changed; Connect T3 · click"
        );
        let mut t = Transport {
            origin,
            session: None,
            token: credential.token,
            expires_ms: credential.expires_ms,
            catalog: Value::Null,
        };
        let (init,session)=self.rpc(&t,"initialize",json!({"protocolVersion":PROTOCOL,"capabilities":{},"clientInfo":{"name":"Heimdall","version":env!("CARGO_PKG_VERSION")}}),Duration::from_secs(10)).await?;
        ensure!(
            init["protocolVersion"] == PROTOCOL,
            "T3_PROTOCOL_CHANGED: reconnect after checking the new MCP revision"
        );
        t.session = session;
        let r = self
            .http
            .post(format!("{}/mcp", t.origin))
            .bearer_auth(&t.token)
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", PROTOCOL)
            .json(&json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{}}))
            .timeout(Duration::from_secs(10));
        let r = if let Some(id) = &t.session {
            r.header("Mcp-Session-Id", id)
        } else {
            r
        };
        ensure!(
            r.send()
                .await
                .map_err(|_| anyhow::anyhow!("T3 transport failed; retry connection"))?
                .status()
                .is_success(),
            "T3 initialization notification failed; reconnect"
        );
        t.catalog = self
            .rpc(&t, "tools/list", json!({}), Duration::from_secs(10))
            .await?
            .0;
        ensure!(
            t.catalog["tools"].is_array(),
            "T3 catalog is invalid; check the installed version"
        );
        let t = Arc::new(t);
        *self.transport.lock().await = Some(Arc::clone(&t));
        Ok(t)
    }
    async fn invalidate_failed(&self, failed: &Arc<Transport>, error: &anyhow::Error) {
        // Deadlines and application errors leave the shared connection usable.
        let reason = error.to_string();
        if reason.starts_with(TIMEOUT) || reason.starts_with("T3_RPC_ERROR") {
            return;
        }
        let mut current = self.transport.lock().await;
        if current.as_ref().is_some_and(|t| Arc::ptr_eq(t, failed)) {
            *current = None;
        }
    }
    fn check_hold(&self, name: &str, args: &Value, play: bool) -> Result<()> {
        let op = crate::orchestrator::operation(name, args);
        let keys: &[&str] = match op.as_str() {
            "t3_thread_send" if play => return Ok(()),
            "t3_thread_send" | "t3_thread_send_attachments" | "t3_pending_request_respond"
            | "t3_queue_promote_to_steer" => &["threadId"],
            "t3_thread_merge_back" => &["threadId", "targetThreadId"],
            _ => return Ok(()),
        };
        if let Some(db) = self.holds.read().unwrap().as_ref() {
            let db = db.lock().unwrap();
            for key in keys {
                // T3 can infer these endpoints. Only delegate that choice when
                // there is no protected thread it could implicitly select.
                if args.get(*key).is_none() && matches!(op.as_str(), "t3_thread_send_attachments" | "t3_thread_merge_back") {
                    let any: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM job_holds)", [], |r| r.get(0))?;
                    ensure!(!any, "Specify {key} so the job hold can be checked");
                    continue;
                }
                let thread = args[*key].as_str().filter(|s| !s.trim().is_empty())
                    .with_context(|| format!("Cannot verify the job hold without {key}"))?;
                let mode: Option<String> = db.query_row(
                    "SELECT (SELECT mode FROM job_holds WHERE thread=?)", [thread], |r| r.get(0))?;
                ensure!(mode.as_deref() != Some("stopped"), "This job was stopped. Its resume window has closed.");
                ensure!(mode.is_none(), "Job held by its owner. Only Play can resume it. If the island was closed, use islands_put with thread {thread} to show Play again on request.");
            }
        }
        Ok(())
    }
    /// The orchestrator pass-through: the full MCP result envelope of any live tool. A rejected call
    /// returns T3's own message (bounded) so the agent can correct its arguments.
    pub async fn call_raw(&self, name: &str, args: Value, deadline: Duration) -> Result<Value> {
        let t = self.ensure_connected().await?;
        self.check_hold(name, &args, false)?;
        self.record_launch(name, &args);
        ensure!(
            t.catalog["tools"].as_array().unwrap().iter().any(|v| v["name"] == name),
            "T3_TOOL_UNKNOWN: {name} is not in the live catalog; list tools with t3_tools"
        );
        let envelope = match self
            .rpc(&t, "tools/call", json!({"name":name,"arguments":args}), deadline)
            .await
        {
            Ok((v, _)) => v,
            Err(e) => {
                self.invalidate_failed(&t, &e).await;
                return Err(e);
            }
        };
        if envelope["isError"] == true {
            let text = envelope["content"].as_array().into_iter().flatten()
                .filter_map(|c| c["text"].as_str()).collect::<Vec<_>>().join(" ");
            anyhow::bail!("T3_TOOL_FAILED: {}", bounded_text(&text, 1500));
        }
        self.record_launched(name, &envelope["structuredContent"]);
        let mut envelope = envelope;
        // Bug notes 2026-11-21T20-08-01, 2026-11-20T18-17-04: a thread waiting on its own work is no wait on Toby.
        if let Some(v) = envelope.get_mut("structuredContent") { crate::threads::settle_result(name, v) }
        Ok(envelope)
    }
    /// A `t3_thread_launch` (Heimdall's tasks, the relay thread, a launch through `t3_call`) records its first message
    /// before the call: the thread's first permission prompt can come within seconds of it (see `launches`).
    fn record_launch(&self, name: &str, args: &Value) {
        self.record_go_install(name, args);
        if let (Some(data), "t3_thread_launch", Some(message)) = (&self.launches, name, args["message"].as_str()) {
            if let Err(e) = heimdall_emergency::approvals::record(data, message) {
                eprintln!("T3 launch not recorded for the approval hook: {e}");
            }
        }
    }
    /// Review 1110 item 3: Heimdall's `GO INSTALL` to a task writes, before the send, the one quit grant its install
    /// needs (`heimdall_emergency::grants::write_quit`, 15 minutes, once): the approval hook lets the click on Heimdall's
    /// own Quit item through only with it and a staged build. Nothing else writes one, and agents cannot reach the folder.
    fn record_go_install(&self, name: &str, args: &Value) {
        if let (Some(data), "t3_thread_send", Some(message), Some(thread)) = (&self.launches, name, args["message"].as_str(), args["threadId"].as_str()) {
            if heimdall_emergency::grants::go_install(crate::workers::unmarked(message)) {
                if let Err(e) = heimdall_emergency::grants::write_quit(data, thread, agent::now_ms()) {
                    eprintln!("GO INSTALL quit grant not written for the approval hook: {e}");
                }
            }
        }
    }
    /// Records T3 thread ids as Heimdall's for the approval hook (`approvals::THREADS`): a `delegate_task` child of one
    /// of them is answered too (bug note 2026-11-02T14-56-51-2). Without a data folder (tests, probes) nothing happens.
    pub fn record_threads(&self, threads: &[&str]) {
        if let Some(data) = &self.launches {
            if let Err(e) = heimdall_emergency::approvals::record_threads(data, threads) {
                eprintln!("T3 threads not recorded for the approval hook: {e}");
            }
        }
    }
    /// Records T3 thread ids as Heimdall's relay threads (`approvals::RELAYS`): the app's swap guard never pauses what
    /// the relay itself runs (bug note 2026-12-02T03-17-44). Without a data folder nothing happens.
    pub fn record_relays(&self, threads: &[&str]) {
        if let Some(data) = &self.launches {
            if let Err(e) = heimdall_emergency::approvals::record_relays(data, threads) {
                eprintln!("T3 relay threads not recorded for the swap guard: {e}");
            }
        }
    }
    /// Toby, 14 Dec 18:10 (only workers Heimdall manages directly on his surfaces): a task of Heimdall's whose title
    /// begins like a relay's ("Heimdall relay audit · …") was recorded as a relay by title, so its own sub-agents were
    /// taken for the relay's jobs. Those ids leave the relay record (`approvals::RELAYS`); the live relay never does.
    /// Only lines naming a thread in `tasks` are dropped, and the file is rewritten only when one is there.
    pub fn unrecord_relays(&self, tasks: &std::collections::HashSet<String>) {
        let Some(data) = &self.launches else { return };
        let path = data.join(heimdall_emergency::approvals::RELAYS);
        let Ok(text) = std::fs::read_to_string(&path) else { return };
        let live = self.live_relay();
        let wrong = |l: &str| tasks.contains(l.trim()) && live.as_deref() != Some(l.trim());
        if !text.lines().any(wrong) {
            return;
        }
        let kept: String = text.lines().filter(|l| !wrong(l)).map(|l| format!("{l}\n")).collect();
        let tmp = path.with_extension("tmp");
        let written = (|| -> std::io::Result<()> {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
            f.write_all(kept.as_bytes())?;
            f.sync_all()?;
            std::fs::rename(&tmp, &path)
        })();
        if let Err(e) = written {
            eprintln!("T3 relay record not corrected (Heimdall tasks stay listed as relays): {e}");
        }
    }
    /// The relay thread the live grant names (`heimdall_emergency::relay_thread`): proof by id, not by title. None
    /// without a data folder (tests, probes) or while no relay is on.
    pub fn live_relay(&self) -> Option<String> {
        self.launches.as_ref().and_then(|d| heimdall_emergency::relay_thread(d))
    }
    /// Whether `thread` is in the record of Heimdall's own threads (`approvals::THREADS`, see `record_threads`): it
    /// outlives every relay session. Without a data folder (tests, probes): false.
    pub fn recorded_thread(&self, thread: &str) -> bool {
        let Some(data) = &self.launches else { return false };
        std::fs::read_to_string(data.join(heimdall_emergency::approvals::THREADS)).is_ok_and(|t| t.lines().any(|l| l.trim() == thread))
    }
    /// A launch's new thread id, once T3 answered with it.
    fn record_launched(&self, name: &str, result: &Value) {
        if let ("t3_thread_launch", Some(thread)) = (name, result["threadId"].as_str()) {
            self.record_threads(&[thread]);
        }
    }
    pub async fn call(&self, name: &str, args: Value) -> Result<Value> {
        self.call_deadline(name, args, Duration::from_secs(15))
            .await
    }
    pub async fn call_deadline(
        &self,
        name: &str,
        args: Value,
        deadline: Duration,
    ) -> Result<Value> {
        self.dispatch(name, args, deadline, false).await
    }
    pub(crate) async fn play(&self, args: Value) -> Result<Value> {
        self.dispatch("t3_thread_send", args, Duration::from_secs(15), true).await
    }
    async fn dispatch(&self, name: &str, args: Value, deadline: Duration, play: bool) -> Result<Value> {
        let t = self.ensure_connected().await?;
        self.check_hold(name, &args, play)?;
        self.record_launch(name, &args);
        ensure!(t.catalog["tools"].as_array().unwrap().iter().any(|v|v["name"]==name),"T3_CAPABILITY_MISSING: required tool {name} is absent from the installed T3 Code");
        let result = self
            .rpc(
                &t,
                "tools/call",
                json!({"name":name,"arguments":args}),
                deadline,
            )
            .await;
        let envelope = match result {
            Ok((v, _)) => v,
            Err(e) => {
                self.invalidate_failed(&t, &e).await;
                return Err(e);
            }
        };
        ensure!(
            envelope["isError"] != true,
            "T3_TOOL_FAILED: {}",
            safe_tool_error(&envelope)
        );
        if let Some(v) = envelope.get("structuredContent") {
            self.record_launched(name, v);
            let mut v = v.clone();
            // Bug notes 2026-11-21T20-08-01, 2026-11-20T18-17-04: a thread waiting on its own work is no wait on Toby.
            crate::threads::settle_result(name, &mut v);
            return Ok(v);
        }
        for c in envelope["content"]
            .as_array()
            .context("T3 result has no content")?
        {
            if c["type"] == "text" {
                if let Ok(mut v) = serde_json::from_str::<Value>(c["text"].as_str().unwrap_or("")) {
                    crate::threads::settle_result(name, &mut v);
                    self.record_launched(name, &v);
                    return Ok(v);
                }
            }
        }
        anyhow::bail!("T3 result has no structured JSON; check the installed T3 Code version")
    }
    async fn rpc(
        &self,
        t: &Transport,
        method: &str,
        params: Value,
        deadline: Duration,
    ) -> Result<(Value, Option<String>)> {
        let id = self.counter.fetch_add(1, Ordering::Relaxed);
        let mut r = self
            .http
            .post(format!("{}/mcp", t.origin))
            .bearer_auth(&t.token)
            .header("Accept", "application/json, text/event-stream")
            .json(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .timeout(deadline);
        if method != "initialize" {
            r = r.header("MCP-Protocol-Version", PROTOCOL);
        }
        if let Some(s) = &t.session {
            r = r.header("Mcp-Session-Id", s);
        }
        let response=r.send().await.map_err(|e|if e.is_timeout()&&!e.is_connect(){anyhow::anyhow!("{TIMEOUT}: no answer within {} ms. A mutation may have been accepted",deadline.as_millis())}else{anyhow::anyhow!("T3_UNAVAILABLE: transport failed; rediscover before retrying. A mutation may have been accepted")})?;
        let status = response.status().as_u16();
        if status == 401 {
            // Initialization already holds connect. A delayed tool response must
            // not revoke credentials installed by a newer connection.
            let _guard = if method == "tools/call" {
                let guard = self.connect.lock().await;
                ensure!(self.transport.lock().await.as_deref().is_some_and(|current| std::ptr::eq(current, t)),
                    "T3_AUTH_REQUIRED: old connection rejected");
                Some(guard)
            } else { None };
            self.auth_required.store(true, Ordering::Release);
            // Persist the revocation for this exact credential (a newer one from a Connect click is untouched).
            if let Ok(Some(mut c)) = self.credentials.load() {
                if c.token == t.token && !c.revoked {
                    c.revoked = true;
                    if let Err(e) = self.credentials.save(&c) { eprintln!("T3 revocation not saved: {e:#}"); }
                }
            }
        }
        ensure!(status != 401, "T3_AUTH_REQUIRED: Connect T3 · click");
        ensure!(status==200,"T3_TRANSPORT_ERROR: HTTP {status}; reconnect before retrying. Do not repeat launch blindly");
        let session = response
            .headers()
            .get("mcp-session-id")
            .and_then(|h| h.to_str().ok())
            .map(str::to_owned);
        let sse = response
            .headers()
            .get("content-type")
            .and_then(|h| h.to_str().ok())
            .is_some_and(|h| h.contains("text/event-stream"));
        let mut stream = response.bytes_stream();
        let mut bytes = Vec::new();
        let envelope = loop {
            let next = stream.next().await.transpose().map_err(|e| {
                if e.is_timeout() { anyhow::anyhow!("{TIMEOUT}: the answer did not finish within {} ms", deadline.as_millis()) }
                else { anyhow::anyhow!("T3 result stream failed; reconnect before retrying") }
            })?;
            if let Some(chunk) = &next {
                ensure!(
                    bytes.len() + chunk.len() <= MAX_BYTES,
                    "T3 result exceeds transport bound; use smaller pages"
                );
                bytes.extend_from_slice(&chunk);
            }
            if sse {
                if let Some(v) = parse_sse(&bytes, id)? {
                    break v;
                }
            } else if next.is_none() {
                break serde_json::from_slice::<Value>(&bytes)
                    .context("T3 returned invalid RPC JSON")?;
            }
            if next.is_none() {
                anyhow::bail!("T3 stream closed without matching response");
            }
        };
        ensure!(
            envelope["jsonrpc"] == "2.0" && envelope["id"] == id,
            "T3 RPC response identity mismatch"
        );
        if let Some(error) = envelope.get("error") {
            anyhow::bail!(
                "T3_RPC_ERROR: request rejected ({}); refresh catalog and correct arguments",
                bounded_text(error["message"].as_str().unwrap_or("no message"), 800)
            );
        }
        Ok((
            envelope
                .get("result")
                .context("T3 RPC result missing")?
                .clone(),
            session,
        ))
    }
    /// Only the explicit Connect T3 UI action calls this. Never auto-open on a 401.
    pub async fn authorize(&self, open: impl FnOnce(&str) -> Result<()>) -> Result<()> {
        let _connection = self.connect.lock().await;
        let (origin, environment) = self.discover().await?;
        // One click: pair through T3's CLI when it is installed; the browser approval is the fallback.
        if self.cli.is_some() && self.pair(&origin, &environment).await.is_ok() {
            self.pair_after.store(0, Ordering::Release);
            drop(_connection);
            return self.ensure_connected().await.map(|_| ());
        }
        let discovery = self
            .public(&origin, "/.well-known/oauth-authorization-server")
            .await?;
        let auth = endpoint(&discovery, "authorization_endpoint", &origin)?;
        let token = endpoint(&discovery, "token_endpoint", &origin)?;
        let register = endpoint(&discovery, "registration_endpoint", &origin)?;
        ensure!(
            discovery["issuer"] == origin,
            "T3 OAuth issuer mismatch; reconnect"
        );
        let protected = self
            .public(&origin, "/.well-known/oauth-protected-resource/mcp")
            .await?;
        ensure!(
            protected["resource"] == format!("{origin}/mcp"),
            "T3 OAuth resource mismatch"
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let redirect = format!(
            "http://127.0.0.1:{}/callback",
            listener.local_addr()?.port()
        );
        let registration=self.http.post(register).json(&json!({"client_name":client_name(),"redirect_uris":[redirect],"token_endpoint_auth_method":"none"})).timeout(Duration::from_secs(10)).send().await.map_err(|_|anyhow::anyhow!("T3 OAuth registration failed; retry Connect T3"))?;
        ensure!(
            registration.status().is_success(),
            "T3 OAuth registration rejected; check T3 Connections"
        );
        let reg: Value = serde_json::from_slice(&bounded(registration).await?)?;
        let client = reg["client_id"]
            .as_str()
            .context("T3 OAuth client ID missing")?;
        let verifier = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let state = uuid::Uuid::new_v4().to_string();
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let mut url = Url::parse(&auth)?;
        url.query_pairs_mut().extend_pairs([
            ("response_type", "code"),
            ("client_id", client),
            ("redirect_uri", &redirect),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("state", &state),
            ("resource", &format!("{origin}/mcp")),
            ("scope", "orchestration:read orchestration:operate"),
        ]);
        open(url.as_str())?;
        let code=tokio::time::timeout(Duration::from_secs(300),async{
            loop {
                let (mut socket,_)=listener.accept().await?;
                let request=tokio::time::timeout(Duration::from_secs(3),async{let mut buf=vec![];let mut one=[0;1024];while buf.len()<8192{let n=socket.read(&mut one).await?;if n==0{break;}buf.extend_from_slice(&one[..n]);if buf.windows(4).any(|x|x==b"\r\n\r\n"){break;}}Ok::<_,anyhow::Error>(buf)}).await;
                let result=request.ok().and_then(Result::ok).and_then(|bytes|callback(&bytes,&state,&origin).ok());
                let ok=result.is_some();let body=if ok{"Connected. Return to Heimdall."}else{"Invalid callback. Continue sign-in in T3."};
                let response=format!("HTTP/1.1 {}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",if ok{"200 OK"}else{"400 Bad Request"},body.len());
                let _=tokio::time::timeout(Duration::from_secs(3),socket.write_all(response.as_bytes())).await;
                if let Some(code)=result{return Ok::<_,anyhow::Error>(code);}
            }
        }).await.context("T3 sign-in expired; click Connect T3 again")??;
        self.exchange(&token, &code, client, &redirect, &verifier, &format!("{origin}/mcp"), &environment)
            .await?;
        self.invalidate().await;
        self.auth_required.store(false, Ordering::Release);
        drop(_connection);
        self.ensure_connected().await.map(|_| ())
    }
}
/// The loopback TCP ports T3 Code's own processes listen on (`lsof`; T3's CLI is not asked: its state commands read the
/// same runtime file, and with no live record they change T3's state locally and clear that file on exit).
/// `-b` keeps `lsof` off kernel calls that can block (a stuck network mount), and it is killed after `LSOF_TIMEOUT`.
pub fn t3_listening_ports() -> Vec<u16> {
    let mut lsof = std::process::Command::new("/usr/sbin/lsof");
    lsof.args(["-b", "-nP", "-iTCP", "-sTCP:LISTEN", "-Fpcn"]);
    output_within(lsof, LSOF_TIMEOUT).map(|o| t3_ports_in(&String::from_utf8_lossy(&o))).unwrap_or_default()
}
/// `command`'s standard output, or None when it cannot start or runs past `timeout` (it is then killed).
fn output_within(mut command: std::process::Command, timeout: Duration) -> Option<Vec<u8>> {
    let mut child = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    // Read meanwhile, so a full pipe never stalls it.
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = std::io::Read::read_to_end(&mut stdout, &mut out);
        out
    });
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return reader.join().ok(),
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                eprintln!("T3 discovery: {:?} gave no answer within {} ms and was stopped", command.get_program(), timeout.as_millis());
                return None;
            }
        }
    }
}
/// The loopback ports in `lsof -F pcn` output whose process is T3 Code ("T3 Code", "T3 Code (Beta)", …).
pub fn t3_ports_in(lsof: &str) -> Vec<u16> {
    let mut ports = Vec::new();
    let mut t3 = false;
    for line in lsof.lines() {
        match line.split_at_checked(1) {
            Some(("p", _)) => t3 = false,
            Some(("c", c)) => t3 = c.starts_with("T3 Code") || c.starts_with("T3\\x20Code"),
            Some(("n", n)) if t3 => {
                let Some((host, port)) = n.rsplit_once(':') else { continue };
                if matches!(host, "127.0.0.1" | "localhost" | "*" | "[::1]") {
                    if let Ok(p) = port.parse::<u16>() { if !ports.contains(&p) { ports.push(p); } }
                }
            }
            _ => {}
        }
    }
    ports
}
fn endpoint(v: &Value, key: &str, origin: &str) -> Result<String> {
    let u = Url::parse(v[key].as_str().context("T3 OAuth endpoint missing")?)?;
    ensure!(
        u.origin().ascii_serialization() == origin
            && u.username().is_empty()
            && u.password().is_none(),
        "T3 OAuth endpoint origin mismatch"
    );
    Ok(u.into())
}
fn callback(bytes: &[u8], state: &str, origin: &str) -> Result<String> {
    let request = std::str::from_utf8(bytes)?;
    let line = request.lines().next().context("callback request missing")?;
    let words = line.split_whitespace().collect::<Vec<_>>();
    ensure!(
        words.len() == 3 && words[0] == "GET",
        "invalid callback method"
    );
    let url = Url::parse(&format!("http://127.0.0.1{}", words[1]))?;
    ensure!(url.path() == "/callback", "invalid callback path");
    let p = url
        .query_pairs()
        .collect::<std::collections::HashMap<_, _>>();
    ensure!(
        p.get("state").is_some_and(|v| v == state) && p.get("iss").is_some_and(|v| v == origin),
        "callback state/issuer mismatch"
    );
    ensure!(!p.contains_key("error"), "T3 sign-in declined");
    Ok(p.get("code").context("callback code missing")?.to_string())
}
pub fn parse_sse(bytes: &[u8], id: u64) -> Result<Option<Value>> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Ok(None);
    };
    let normalized = text.replace("\r\n", "\n");
    for event in normalized
        .split_inclusive("\n\n")
        .filter(|e| e.ends_with("\n\n"))
    {
        let payload = event
            .lines()
            .filter_map(|l| l.strip_prefix("data:").map(|x| x.trim_start()))
            .collect::<Vec<_>>()
            .join("\n");
        if !payload.is_empty() {
            let v: Value = serde_json::from_str(&payload).context("invalid T3 SSE data")?;
            if v["id"] == id {
                return Ok(Some(v));
            }
        }
    }
    Ok(None)
}
async fn bounded(response: reqwest::Response) -> Result<Vec<u8>> {
    let mut out = vec![];
    let mut stream = response.bytes_stream();
    while let Some(bytes) = stream.next().await {
        let bytes = bytes.map_err(|_| anyhow::anyhow!("T3 response stream failed"))?;
        ensure!(
            out.len() + bytes.len() <= MAX_BYTES,
            "T3 response exceeds bound"
        );
        out.extend_from_slice(&bytes);
    }
    Ok(out)
}
pub(crate) use agent::emergency::bounded as bounded_text;
/// T3's own reason for a rejected call, one line, with anything secret-looking removed (day review T2: a generic
/// "request rejected" line sent the agent guessing; Toby wants the real reason, 18-52-36).
fn safe_tool_error(v: &Value) -> String {
    let text = v["content"].as_array().into_iter().flatten().filter_map(|c| c["text"].as_str()).collect::<Vec<_>>().join(" ");
    let text = strip_secrets(&text.split_whitespace().collect::<Vec<_>>().join(" "));
    if text.is_empty() {
        return "T3 rejected the call without a reason".into();
    }
    bounded_text(&text, 600)
}
/// Bearer tokens, credential-looking query values and long opaque tokens become `[redacted]`. Ids with colons or
/// percent signs (thread, run and item ids) and UUIDs are kept: the agent needs them.
pub(crate) fn strip_secrets(text: &str) -> String {
    const KEYS: [&str; 8] = ["token", "access_token", "code", "signature", "sig", "secret", "key", "credential"];
    let mut out = vec![];
    let mut bearer = false;
    for word in text.split(' ') {
        if bearer {
            out.push("[redacted]".to_owned());
            bearer = false;
            continue;
        }
        if word.eq_ignore_ascii_case("bearer") {
            bearer = true;
            out.push(word.to_owned());
            continue;
        }
        // URL query values of credential keys.
        let mut w = word.to_owned();
        if let Some(q) = w.find('?') {
            let (base, query) = w.split_at(q + 1);
            let query = query
                .split('&')
                .map(|pair| match pair.split_once('=') {
                    Some((k, _)) if KEYS.iter().any(|s| k.eq_ignore_ascii_case(s)) => format!("{k}=[redacted]"),
                    _ => pair.to_owned(),
                })
                .collect::<Vec<_>>()
                .join("&");
            w = format!("{base}{query}");
        }
        // key=value outside a URL.
        if let Some((k, v)) = w.split_once('=') {
            if !v.is_empty() && KEYS.iter().any(|s| k.trim_start_matches(['"', '\'', '(']).eq_ignore_ascii_case(s)) && !w.contains('?') {
                w = format!("{k}=[redacted]");
            }
        }
        let core = w.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        let opaque = core.len() >= 40
            && core.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+' | '='))
            && core.chars().any(|c| c.is_ascii_digit())
            && core.chars().any(|c| c.is_ascii_alphabetic());
        if opaque {
            w = w.replace(core, "[redacted]");
        }
        out.push(w);
    }
    out.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn t3_errors_keep_their_reason_and_lose_secrets() {
        let e = |t: &str| safe_tool_error(&json!({"isError":true,"content":[{"type":"text","text":t}]}));
        // The 19 Oct rejection now reads as T3 wrote it.
        assert_eq!(e("Worktree path /Users/t/Notes/Projects/Heimdall is not a git worktree of project 430e3e58-eb61-4f2a-aaa0-7ad485f9bec3."),
            "Worktree path /Users/t/Notes/Projects/Heimdall is not a git worktree of project 430e3e58-eb61-4f2a-aaa0-7ad485f9bec3.");
        assert_eq!(e("runtimeMode full-access rejected by server"), "runtimeMode full-access rejected by server");
        assert_eq!(e(""), "T3 rejected the call without a reason");
        let secret = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJtY3AtY2xpZW50In0.c2lnbmF0dXJlMTIzNDU2Nzg5MA";
        let out = e(&format!("Unauthorized: Bearer {secret} expired; upload to /uploads/x?token=abc123&name=a.png failed; key=sk-live-1234 thread mcp:1f3f2e88-a7f5-462a-97a4-e823761ed147 run run:thread:mcp%3A1f3f2e88:ordinal:2"));
        assert!(!out.contains(secret) && !out.contains("abc123") && !out.contains("sk-live-1234"), "{out}");
        assert!(out.contains("Bearer [redacted]") && out.contains("token=[redacted]&name=a.png") && out.contains("key=[redacted]"), "{out}");
        assert!(out.contains("mcp:1f3f2e88-a7f5-462a-97a4-e823761ed147") && out.contains("run:thread:mcp%3A1f3f2e88:ordinal:2"), "ids kept: {out}");
        assert!(e(&"long reason ".repeat(200)).chars().count() <= 601);
    }

    struct NoCredential;
    impl CredentialStore for NoCredential {
        fn load(&self) -> Result<Option<Credential>> { panic!("the consent gate read the credential store") }
        fn save(&self, _: &Credential) -> Result<()> { panic!("the consent gate saved a credential") }
    }

    #[test]
    fn implicit_targets_are_allowed_only_without_holds() -> Result<()> {
        let client = Client::new("unused".into(), Arc::new(NoCredential))?;
        let db = Arc::new(std::sync::Mutex::new(rusqlite::Connection::open_in_memory()?));
        db.lock().unwrap().execute_batch("CREATE TABLE job_holds(thread TEXT PRIMARY KEY,mode TEXT)")?;
        *client.holds.write().unwrap() = Some(db.clone());
        let implicit = [
            ("t3_thread_send_attachments", json!({})),
            ("t3_thread_transfer", json!({"action":"merge_back","threadId":"child"})),
            ("t3_thread_transfer", json!({"action":"merge_back","targetThreadId":"parent"})),
            ("t3_thread_transfer", json!({"action":"merge_back"})),
        ];
        for (name, args) in &implicit { client.check_hold(name, args, false)?; }
        db.lock().unwrap().execute_batch("INSERT INTO job_holds VALUES('protected','stopped')")?;
        for (name, args) in &implicit { assert!(client.check_hold(name, args, false).is_err()); }
        client.check_hold("t3_thread_transfer", &json!({"action":"merge_back","threadId":"child","targetThreadId":"parent"}), false)?;
        assert!(client.check_hold("t3_thread_send_attachments", &json!({"threadId":"protected"}), false).is_err());
        Ok(())
    }

    /// ---- public-t3 ---- A pairing this build cannot read is never paired over by itself; the user's Connect click
    /// allows it once.
    #[test]
    fn public_t3_an_unreadable_pairing_is_paired_over_only_after_a_connect_click() {
        struct Unreadable;
        impl CredentialStore for Unreadable {
            fn load(&self) -> Result<Option<Credential>> { anyhow::bail!("T3_UNAVAILABLE: unreadable") }
            fn save(&self, _: &Credential) -> Result<()> { Ok(()) }
        }
        let client = Client::new(std::env::temp_dir().join("none/server-runtime.json"), Arc::new(Unreadable)).unwrap();
        assert!(!client.needs_pairing(Some("env")), "never by itself");
        super::pair_over_unreadable();
        assert!(client.needs_pairing(Some("env")), "after the click");
        assert!(super::PAIR_OVER_UNREADABLE.swap(false, Ordering::AcqRel));
        assert!(!client.needs_pairing(Some("env")), "one attempt");
    }

    #[tokio::test]
    async fn t3_consent_gate_blocks_every_connection_until_allowed() {
        let dir = std::env::temp_dir().join(format!("t3-consent-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("userdata")).unwrap();
        // A runtime file that would point at a server: the gate must answer before reading it.
        std::fs::write(dir.join("userdata/server-runtime.json"), "{\"port\":9}").unwrap();
        let consent = Arc::new(AtomicBool::new(false));
        let client = Client::new(dir.join("userdata/server-runtime.json"), Arc::new(NoCredential)).unwrap()
            .with_cli(dir.join("bin/t3"))
            .with_consent(consent.clone());
        let err = client.auto_connect().await.unwrap_err().to_string();
        assert!(err.starts_with("T3_UNAVAILABLE"), "{err}");
        assert!(client.call("orchestrator_capabilities", json!({})).await.unwrap_err().to_string().starts_with("T3_UNAVAILABLE"));
        // Allowed: the client goes on to T3 (and here finds no credential).
        consent.store(true, Ordering::Release);
        let result = std::panic::AssertUnwindSafe(client.auto_connect());
        let reached = futures_util::FutureExt::catch_unwind(result).await.is_err();
        assert!(reached, "with consent the client reads its credential store");
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// A caller's deadline running out is not a broken connection: the app's one client is shared, and a background call's
/// short wait must never drop Heimdall's main T3 connection (review 30 Oct).
#[cfg(test)]
mod deadline_tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    struct Memory(std::sync::Mutex<Option<Credential>>);
    impl CredentialStore for Memory {
        fn load(&self) -> Result<Option<Credential>> { Ok(self.0.lock().unwrap().clone()) }
        fn save(&self, c: &Credential) -> Result<()> { *self.0.lock().unwrap() = Some(c.clone()); Ok(()) }
    }
    async fn mcp(axum::extract::State(inits): axum::extract::State<Arc<AtomicUsize>>, axum::Json(req): axum::Json<Value>) -> axum::response::Response {
        use axum::response::IntoResponse;
        let id = req["id"].clone();
        let result = match req["method"].as_str().unwrap_or("") {
            "initialize" => { inits.fetch_add(1, Ordering::SeqCst); json!({"protocolVersion": PROTOCOL, "capabilities": {}}) }
            "notifications/initialized" => return axum::http::StatusCode::ACCEPTED.into_response(),
            "tools/list" => json!({"tools": [{"name": "slow"}, {"name": "fast"}, {"name": "t3_thread_send"}]}),
            "tools/call" => {
                if req["params"]["name"] == "t3_thread_send" {
                    return axum::Json(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32602, "message": "Invalid parameters for tool 't3_thread_send': Expected a value with a length of at most 120000"}})).into_response();
                }
                if req["params"]["name"] == "slow" { tokio::time::sleep(Duration::from_millis(600)).await; }
                json!({"structuredContent": {"ok": true}, "content": []})
            }
            other => panic!("unexpected {other}"),
        };
        axum::Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response()
    }
    /// A fake T3 on a free loopback port: its port and its `initialize` count.
    async fn fake_t3() -> (u16, Arc<AtomicUsize>) { fake_t3_in("e1").await }
    /// A fake T3 serving environment `environment`.
    async fn fake_t3_in(environment: &'static str) -> (u16, Arc<AtomicUsize>) {
        let inits = Arc::new(AtomicUsize::new(0));
        let app = axum::Router::new()
            .route("/.well-known/t3/environment", axum::routing::get(move || async move { axum::Json(json!({"environmentId": environment})) }))
            .route("/mcp", axum::routing::post(mcp))
            .with_state(inits.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (port, inits)
    }
    fn credential() -> Arc<Memory> {
        Arc::new(Memory(std::sync::Mutex::new(Some(Credential { token: "t".into(), expires_ms: crate::now_ms() + 30 * 24 * 3_600_000, environment: "e1".into(), revoked: false }))))
    }
    /// P0 23 Nov 23:19: T3 refused a relay message as too long. That answer came on a working connection, so it is
    /// kept: dropping it sent every caller to rediscover T3 through its runtime file (which was gone).
    #[tokio::test]
    async fn a_refused_request_keeps_the_connection() {
        let (port, inits) = fake_t3().await;
        let dir = tempfile::tempdir().unwrap();
        let runtime = dir.path().join("server-runtime.json");
        std::fs::write(&runtime, json!({"port": port}).to_string()).unwrap();
        let client = Client::new(runtime.clone(), credential()).unwrap();
        assert_eq!(client.call("fast", json!({})).await.unwrap(), json!({"ok": true}));
        let err = client.call("t3_thread_send", json!({"message": "x"})).await.unwrap_err().to_string();
        assert!(err.starts_with("T3_RPC_ERROR") && err.contains("length of at most"), "{err}");
        assert!(client.transport.lock().await.is_some(), "the connection is kept");
        std::fs::remove_file(&runtime).unwrap();
        assert_eq!(client.call("fast", json!({})).await.unwrap(), json!({"ok": true}), "no rediscovery needed");
        assert_eq!(inits.load(Ordering::SeqCst), 1);
    }
    /// P0 23 Nov 23:19: T3's runtime file vanished while T3 Code kept serving. Heimdall finds it again on the port it
    /// last knew (this run's, then its own copy on disk from an earlier run), then on the ports a running T3 Code
    /// listens on; only with none of them answering is T3 unavailable.
    #[tokio::test]
    async fn a_missing_runtime_file_falls_back_to_the_running_t3() {
        let (port, inits) = fake_t3().await;
        let dir = tempfile::tempdir().unwrap();
        let runtime = dir.path().join("server-runtime.json");
        let cache = dir.path().join(RUNTIME_CACHE);
        // 1. The file is read once: Heimdall keeps its own copy of the port.
        std::fs::write(&runtime, json!({"port": port}).to_string()).unwrap();
        let client = Client::new(runtime.clone(), credential()).unwrap().with_runtime_cache(cache.clone());
        assert_eq!(client.call("fast", json!({})).await.unwrap(), json!({"ok": true}));
        let saved: Value = serde_json::from_slice(&std::fs::read(&cache).unwrap()).unwrap();
        assert_eq!((saved["port"].as_u64(), saved["environmentId"].as_str()), (Some(u64::from(port)), Some("e1")));
        // 2. The file disappears and the connection drops: the port this run knew answers.
        std::fs::remove_file(&runtime).unwrap();
        client.invalidate().await;
        assert_eq!(client.call("fast", json!({})).await.unwrap(), json!({"ok": true}), "found on the last known port");
        // 3. A new start with no file: Heimdall's copy on disk.
        let fresh = Client::new(runtime.clone(), credential()).unwrap().with_runtime_cache(cache.clone());
        assert_eq!(fresh.call("fast", json!({})).await.unwrap(), json!({"ok": true}), "found through the copy");
        // 4. A stale copy: the running T3 Code's listening port.
        std::fs::write(&cache, json!({"port": 9}).to_string()).unwrap();
        let by_process = Client::new(runtime.clone(), credential()).unwrap().with_runtime_cache(cache.clone())
            .with_port_finder(Arc::new(move || vec![9, port]));
        assert_eq!(by_process.call("fast", json!({})).await.unwrap(), json!({"ok": true}), "found by the process's port");
        assert_eq!(inits.load(Ordering::SeqCst), 4);
        // 5. Nothing answers: unavailable, as before.
        let none = Client::new(runtime, credential()).unwrap().with_runtime_cache(cache).with_port_finder(Arc::new(|| vec![9]));
        let err = none.call("fast", json!({})).await.unwrap_err().to_string();
        assert!(err.starts_with("T3_UNAVAILABLE") && err.contains("discovery file is unavailable"), "{err}");
    }
    /// Review 24 Nov: with the runtime file gone, a T3 server of another environment (a second T3 Code) is skipped,
    /// on the cached port and among the process's ports alike; the paired environment's server is the one used.
    #[tokio::test]
    async fn the_fallback_skips_a_t3_of_another_environment() {
        let (theirs, their_inits) = fake_t3_in("e2").await;
        let (ours, our_inits) = fake_t3().await;
        let dir = tempfile::tempdir().unwrap();
        let runtime = dir.path().join("server-runtime.json");
        let cache = dir.path().join(RUNTIME_CACHE);
        // The cached port is the other environment's, and the process list names it first.
        std::fs::write(&cache, json!({"port": theirs, "environmentId": "e2"}).to_string()).unwrap();
        let client = Client::new(runtime.clone(), credential()).unwrap().with_runtime_cache(cache.clone())
            .with_port_finder(Arc::new(move || vec![theirs, ours]));
        assert_eq!(client.call("fast", json!({})).await.unwrap(), json!({"ok": true}));
        assert_eq!((their_inits.load(Ordering::SeqCst), our_inits.load(Ordering::SeqCst)), (0, 1), "the paired environment's T3 was used");
        // Only the other environment answers: unavailable, never connected to it.
        let only_theirs = Client::new(runtime, credential()).unwrap().with_runtime_cache(cache).with_port_finder(Arc::new(move || vec![theirs]));
        let err = only_theirs.call("fast", json!({})).await.unwrap_err().to_string();
        assert!(err.starts_with("T3_UNAVAILABLE"), "{err}");
        assert_eq!(their_inits.load(Ordering::SeqCst), 0);
    }
    /// Review 24 Nov: a fallback search that found no T3 is remembered for `NOT_FOUND_MS`: calls meanwhile do not run
    /// the port search again; after it, they do.
    #[tokio::test]
    async fn a_fallback_that_found_nothing_is_remembered_for_a_while() {
        let dir = tempfile::tempdir().unwrap();
        let searches = Arc::new(AtomicUsize::new(0));
        let counted = searches.clone();
        let client = Client::new(dir.path().join("server-runtime.json"), credential()).unwrap()
            .with_port_finder(Arc::new(move || { counted.fetch_add(1, Ordering::SeqCst); vec![9] }));
        for _ in 0..3 {
            let err = client.call("fast", json!({})).await.unwrap_err().to_string();
            assert!(err.starts_with("T3_UNAVAILABLE"), "{err}");
        }
        assert_eq!(searches.load(Ordering::SeqCst), 1, "searched once");
        let until = client.not_found_until.load(Ordering::SeqCst);
        assert!(until > crate::now_ms() + NOT_FOUND_MS - 5_000 && until <= crate::now_ms() + NOT_FOUND_MS);
        // The time passes: the next call searches again.
        client.not_found_until.store(crate::now_ms() - 1, Ordering::SeqCst);
        assert!(client.call("fast", json!({})).await.is_err());
        assert_eq!(searches.load(Ordering::SeqCst), 2);
    }
    /// A port search that hangs is stopped at its timeout; a quick one returns its output.
    #[test]
    fn a_hanging_port_search_is_killed_at_its_timeout() {
        let begun = std::time::Instant::now();
        let mut sleep = std::process::Command::new("/bin/sleep");
        sleep.arg("5");
        assert_eq!(output_within(sleep, Duration::from_millis(300)), None);
        assert!(begun.elapsed() < Duration::from_secs(2), "{:?}", begun.elapsed());
        let mut echo = std::process::Command::new("/bin/echo");
        echo.arg("p1");
        assert_eq!(output_within(echo, Duration::from_secs(2)).as_deref(), Some(&b"p1\n"[..]));
    }
    #[test]
    fn t3_codes_listening_ports_are_read_from_lsof() {
        let out = "p85655\ncT3 Code (Beta)\nf27\nn127.0.0.1:3773\nf28\nn*:3774\nf29\nn10.0.0.2:9000\np1\ncnode\nf3\nn127.0.0.1:8080\np2\ncT3\\x20Code\nf4\nn127.0.0.1:3775\n";
        assert_eq!(t3_ports_in(out), vec![3773, 3774, 3775]);
        assert!(t3_ports_in("").is_empty());
    }
    #[tokio::test]
    async fn a_deadline_that_runs_out_keeps_the_shared_connection() {
        let inits = Arc::new(AtomicUsize::new(0));
        let arrived = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let sends = Arc::new(AtomicUsize::new(0));
        let handler = {
            let (arrived, release, sends) = (arrived.clone(), release.clone(), sends.clone());
            move |state: axum::extract::State<Arc<AtomicUsize>>, req: axum::Json<Value>| {
                let (arrived, release, sends) = (arrived.clone(), release.clone(), sends.clone());
                async move {
                    if req.0["params"]["arguments"]["late"] == true {
                        use axum::response::IntoResponse;
                        sends.fetch_add(1, Ordering::SeqCst);
                        arrived.notify_one();
                        release.notified().await;
                        return axum::http::StatusCode::BAD_GATEWAY.into_response();
                    }
                    mcp(state, req).await
                }
            }
        };
        let app = axum::Router::new()
            .route("/.well-known/t3/environment", axum::routing::get(|| async { axum::Json(json!({"environmentId": "e1"})) }))
            .route("/mcp", axum::routing::post(handler))
            .with_state(inits.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let runtime = dir.path().join("server-runtime.json");
        std::fs::write(&runtime, json!({"port": port}).to_string()).unwrap();
        let credential = Credential { token: "t".into(), expires_ms: crate::now_ms() + 30 * 24 * 3_600_000, environment: "e1".into(), revoked: false };
        let client = Client::new(runtime, Arc::new(Memory(std::sync::Mutex::new(Some(credential))))).unwrap();
        assert_eq!(client.call("fast", json!({})).await.unwrap(), json!({"ok": true}));
        let err = client.call_deadline("slow", json!({}), Duration::from_millis(100)).await.unwrap_err().to_string();
        assert!(err.starts_with(TIMEOUT), "{err}");
        assert!(client.transport.lock().await.is_some(), "the connection is kept");
        assert_eq!(client.call("fast", json!({})).await.unwrap(), json!({"ok": true}));
        let err = client.call_raw("slow", json!({}), Duration::from_millis(100)).await.unwrap_err();
        assert!(err.to_string().starts_with(TIMEOUT));
        let old = client.ensure_connected().await.unwrap();
        assert_eq!(inits.load(Ordering::SeqCst), 1, "no reconnect after a deadline");
        let late = client.call_raw("t3_thread_send", json!({"late":true}), Duration::from_secs(5));
        tokio::pin!(late);
        tokio::select! {
            _ = arrived.notified() => {}
            _ = &mut late => panic!("request ended before the fake received it"),
        }
        let loss = anyhow::anyhow!("T3_UNAVAILABLE");
        client.invalidate_failed(&old, &loss).await;
        assert!(client.transport.lock().await.is_none());
        let replacement = client.ensure_connected().await.unwrap();
        assert!(!Arc::ptr_eq(&old, &replacement));
        release.notify_one();
        assert!(late.await.unwrap_err().to_string().contains("502"));
        assert_eq!(sends.load(Ordering::SeqCst), 1);
        assert!(Arc::ptr_eq(&replacement, &client.ensure_connected().await.unwrap()));
        assert_eq!(client.catalog().await.unwrap(), old.catalog);
        assert_eq!(inits.load(Ordering::SeqCst), 2);
    }
}

#[cfg(test)]
mod keychain_name_tests {
    #[test]
    #[cfg(feature = "t3-identity")]
    fn heimdall_t3_has_its_own_t3_pairing() {
        assert_eq!(super::KEYCHAIN_SERVICE, "dev.heimdall.t3app.t3");
        assert_eq!((super::pairing_label(), super::client_name()), ("Heimdall connection", "Heimdall"));
        heimdall_emergency::takeover::scoped(true, || assert_eq!((super::pairing_label(), super::client_name()), ("Heimdall connection", "Heimdall")));
    }
    #[test]
    #[cfg(not(any(feature = "public", feature = "t3-identity")))]
    fn keychain_name_of_the_personal_edition_is_unchanged() {
        assert_eq!(super::KEYCHAIN_SERVICE, "dev.heimdall.t3");
    }
    #[test]
    #[cfg(feature = "public")]
    fn the_public_edition_t3_keychain_name_is_its_own() {
        assert_eq!(super::KEYCHAIN_SERVICE, "com.tobynoskillson.heimdall.t3");
    }
}

/// The Custom provider's id in OpenCode (`heimdall-custom`): its models are `heimdall-custom/<model>`.
pub const CUSTOM_PROVIDER_ID: &str = "heimdall-custom";

/// ---- VM run C, 5 Dec ---- T3's `orchestrator_capabilities` with every Custom model in it. T3 answers a short list per
/// provider unless asked to `search`; on a Mac whose OpenCode lists its own free models first, the Custom models were
/// left out, so the relay ran OpenCode's first model instead of the chosen one and background jobs sent an option the
/// model lacks. A second call searches for the Custom models and adds those missing.
/// Search OpenCode IDs even when the summary claims no omissions. A cached short
/// list and a fresh search can disagree. Search is best effort and may itself be capped.
pub async fn capabilities_with_custom(client: &Client) -> Result<Value> {
    let mut catalog = client.call("orchestrator_capabilities", json!({})).await?;
    match client.call("orchestrator_capabilities", json!({"search": CUSTOM_PROVIDER_ID})).await {
        Ok(found) => add_custom_models(&mut catalog, &found),
        Err(e) => eprintln!("custom provider: T3's search for its models failed: {e:#}"),
    }
    if needs_opencode_search(&catalog) {
        match client.call("orchestrator_capabilities", json!({"search": "/"})).await {
            Ok(found) => add_opencode_models(&mut catalog, &found),
            Err(e) => eprintln!("opencode: T3's full search for its models failed: {e:#}"),
        }
    }
    if catalog["providers"].as_array().into_iter().flatten().any(|p| p["providerInstanceId"] == "opencode_ultra") {
        // Relay and background catalogs have different runtime requirements.
        // Discover the saved relay even when the eight-result OpenCode list omits it.
        if let Ok(neon) = client.call("orchestrator_capabilities", json!({"search":"google-ai-plan/gemini-4-neon"})).await {
            merge_provider_models(&mut catalog, &neon,
                |p| p["providerInstanceId"] == "opencode_ultra" && p["driverKind"] == "opencode"
                    && p["enabled"] != false && p["available"] != false,
                |m| m["id"] == "google-ai-plan/gemini-4-neon" && m["enabled"] != false && m["available"] != false);
        }
        let exact = client.call("orchestrator_capabilities", json!({"search":"google-ai-plan/gemini-helium"})).await;
        refresh_ultra(&mut catalog, exact.as_ref().ok());
    }
    Ok(catalog)
}

// The short catalog may omit the slug. Neither a second provider row nor an
// exact search may undo an explicit refusal in the first response.
const HELIUM: &str = "google-ai-plan/gemini-helium";
pub fn ultra_permitted(catalog: &Value, require_model: bool) -> bool {
    let mut rows = catalog["providers"].as_array().into_iter().flatten()
        .filter(|p| p["providerInstanceId"] == "opencode_ultra");
    let Some(p) = rows.next() else { return false };
    if rows.next().is_some() || p["driverKind"] != "opencode" || p["canRunChildTask"] != true
        || p["enabled"] == false || p["available"] == false
        || p["constraints"].as_array().into_iter().flatten().any(|c| c.as_str().is_some_and(|s| s.to_ascii_lowercase().contains("disabled")))
        || (!p["runtimeModes"].is_null() && !p["runtimeModes"].as_array().is_some_and(|m| m.iter().any(|x| x == "approval-required"))) {
        return false;
    }
    let mut models = p["models"].as_array().into_iter().flatten().filter(|m| m["id"] == HELIUM);
    let Some(m) = models.next() else { return !require_model };
    models.next().is_none() && m["enabled"] != false && m["available"] != false
}

fn refresh_ultra(catalog: &mut Value, exact: Option<&Value>) {
    let allowed = exact.filter(|v| ultra_permitted(catalog, false) && ultra_permitted(v, true))
        .and_then(|v| v["providers"].as_array())
        .and_then(|rows| rows.iter().find(|p| p["providerInstanceId"] == "opencode_ultra"));
    let Some(rows) = catalog["providers"].as_array_mut() else { return };
    for old in rows.iter_mut().filter(|p| p["providerInstanceId"] == "opencode_ultra") {
        // A failed Helium check revokes that model only. It must not replace
        // the relay provider, its full-access modes or its current availability.
        let mut models = old["models"].as_array().cloned().unwrap_or_default();
        models.retain(|m| m["id"] != HELIUM);
        if let Some(new) = allowed {
            models.extend(new["models"].as_array().into_iter().flatten().filter(|m| m["id"] == HELIUM).cloned());
        }
        old["models"] = Value::Array(models);
    }
}

#[cfg(test)]
#[test]
fn ultra_only_exact_search_does_not_restore_stale_access() {
    let mut c = json!({"providers":[{"providerInstanceId":"opencode_ultra","driverKind":"opencode","canRunChildTask":true,"models":[{"id":"other"}]}]});
    let mut exact = json!({"providers":[{"providerInstanceId":"opencode_ultra","driverKind":"opencode","canRunChildTask":true,"models":[{"id":"google-ai-plan/gemini-helium"}]}]});
    refresh_ultra(&mut c,Some(&exact));
    assert_eq!(c["providers"][0]["models"][1]["id"],"google-ai-plan/gemini-helium");
    exact["providers"][0]["canRunChildTask"] = json!(false);
    refresh_ultra(&mut c,Some(&exact));
    assert!(!ultra_permitted(&c,true));
    assert_eq!(c["providers"][0]["canRunChildTask"],true);
    assert_eq!(c["providers"][0]["models"],json!([{"id":"other"}]));
    refresh_ultra(&mut c,None);
    assert!(!ultra_permitted(&c,true));
    assert_eq!(c["providers"][0]["canRunChildTask"],true);
    assert_eq!(c["providers"][0]["models"],json!([{"id":"other"}]));
}

fn needs_opencode_search(catalog: &Value) -> bool {
    catalog["providers"].as_array().into_iter().flatten().any(|p| {
        p["driverKind"] == "opencode"
    })
}

/// Adds any models from `found` missing from matching OpenCode provider instances in `catalog`.
pub fn add_opencode_models(catalog: &mut Value, found: &Value) {
    merge_provider_models(catalog, found, |p| p["driverKind"] == "opencode", |_| true);
}

/// The Custom models (`heimdall-custom/…`) in `found` that `catalog`'s same provider instance does not list, added.
pub fn add_custom_models(catalog: &mut Value, found: &Value) {
    let prefix = format!("{CUSTOM_PROVIDER_ID}/");
    merge_provider_models(catalog, found, |_| true, |m| m["id"].as_str().is_some_and(|i| i.starts_with(&prefix)));
}

fn merge_provider_models(
    catalog: &mut Value,
    found: &Value,
    want_provider: impl Fn(&Value) -> bool,
    want_model: impl Fn(&Value) -> bool,
) {
    for f in found["providers"].as_array().into_iter().flatten() {
        if !want_provider(f) { continue; }
        let Some(id) = f["providerInstanceId"].as_str() else { continue };
        let extra: Vec<&Value> = f["models"].as_array().into_iter().flatten()
            .filter(|m| !(id == "opencode_ultra" && m["id"] == HELIUM) && want_model(m)).collect();
        if extra.is_empty() { continue; }
        let Some(providers) = catalog["providers"].as_array_mut() else { continue };
        let Some(p) = providers.iter_mut().find(|p| p["providerInstanceId"] == id) else {
            // Search augments an already authorized Ultra instance. It cannot
            // grant that account, even if a different model also matched.
            if id != "opencode_ultra" {
                let mut row = f.clone();
                row["models"] = json!(extra);
                providers.push(row);
            }
            continue
        };
        if !p["models"].is_array() { p["models"] = json!([]); }
        let models = p["models"].as_array_mut().expect("an array");
        for m in extra {
            if !models.iter().any(|x| x["id"] == m["id"]) { models.push(m.clone()); }
        }
    }
}

#[cfg(test)]
mod opencode_catalog_tests {
    use super::*;

    #[test]
    fn omitted_opencode_models_are_merged_without_duplicates_or_touching_other_providers() {
        let mut catalog = json!({"providers": [
            {"providerInstanceId": "codex", "driverKind": "codex", "omittedModels": 5, "models": [{"id": "gpt-6-luna"}]},
            {"providerInstanceId": "opencode", "driverKind": "opencode", "omittedModels": 1, "models": [{"id": "splash-q8/qwen4-q8"}]}
        ]});
        assert!(needs_opencode_search(&catalog));
        let found = json!({"providers": [
            {"providerInstanceId": "codex", "driverKind": "codex", "models": [{"id": "gpt-hidden"}]},
            {"providerInstanceId": "opencode", "driverKind": "opencode", "models": [
                {"id": "splash-q8/qwen4-q8"},
                {"id": "splash-mistral5/mistral5-nano", "label": "Mistral 5 Nano"}
            ]}
        ]});
        add_opencode_models(&mut catalog, &found);
        add_opencode_models(&mut catalog, &found);
        let oc_ids: Vec<&str> = catalog["providers"][1]["models"].as_array().unwrap().iter().filter_map(|m| m["id"].as_str()).collect();
        assert_eq!(oc_ids, ["splash-q8/qwen4-q8", "splash-mistral5/mistral5-nano"]);
        let codex_ids: Vec<&str> = catalog["providers"][0]["models"].as_array().unwrap().iter().filter_map(|m| m["id"].as_str()).collect();
        assert_eq!(codex_ids, ["gpt-6-luna"]);
    }

    #[test]
    fn opencode_search_recovers_new_models_even_when_the_summary_claims_none_omitted() {
        let mut no_omitted = json!({"providers": [
            {"providerInstanceId": "codex", "driverKind": "codex", "omittedModels": 5, "models": []},
            {"providerInstanceId": "opencode", "driverKind": "opencode", "models": []}
        ]});
        assert!(needs_opencode_search(&no_omitted));
        no_omitted["providers"][1]["omittedModels"] = json!(0);
        assert!(needs_opencode_search(&no_omitted));
        let found = json!({"providers":[{"driverKind":"opencode","providerInstanceId":"opencode",
            "models":[{"id":"splash-mistral5/mistral5-nano"}]}]});
        add_opencode_models(&mut no_omitted, &found);
        assert_eq!(no_omitted["providers"][1]["models"][0]["id"], "splash-mistral5/mistral5-nano");
        assert!(!needs_opencode_search(&json!({"providers":[{"driverKind":"codex"}]})));
    }
}

#[test]
fn ultra_catalog_rejects_conflicts_and_supplemental_grants() {
    let good = json!({"providers":[{"providerInstanceId":"opencode_ultra","driverKind":"opencode",
        "canRunChildTask":true,"models":[{"id":HELIUM}]}]});
    let mut missing = json!({"providers":[]});
    add_opencode_models(&mut missing, &good);
    assert_eq!(missing["providers"], json!([]));
    let mut both = good.clone();
    both["providers"][0]["models"].as_array_mut().unwrap().push(json!({"id":"google-ai-plan/gemini-4-neon"}));
    add_opencode_models(&mut missing, &both);
    refresh_ultra(&mut missing, Some(&both));
    assert_eq!(missing["providers"], json!([]));
    let mut conflicts = Vec::new();
    for (field, value) in [("driverKind", json!("other")), ("canRunChildTask", Value::Null),
        ("runtimeModes", json!(["full-access"])), ("constraints", json!(["Provider instance is disabled."])),
        ("available", json!(false)), ("enabled", json!(false))] {
        let mut bad = good.clone();
        bad["providers"][0][field] = value;
        conflicts.push(bad);
    }
    let mut disabled = good.clone();
    disabled["providers"][0]["models"][0]["available"] = json!(false);
    conflicts.push(disabled);
    let mut duplicate = good.clone();
    duplicate["providers"].as_array_mut().unwrap().push(good["providers"][0].clone());
    conflicts.push(duplicate);
    for bad in conflicts {
        assert!(!ultra_permitted(&bad, true));
        for (mut early, late) in [(bad.clone(), &good), (good.clone(), &bad)] {
            refresh_ultra(&mut early, Some(late));
            assert!(!ultra_permitted(&early, true));
        }
    }
}
