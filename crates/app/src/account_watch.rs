//! ---- t3native ---- The Claude accounts' logins and subscription ends (bug note 2026-11-29T07-16-27;
//! docs/claude-relay.md, "Relay outage"): signing in again, and the warnings ahead. Of an account only whether it is
//! signed in and when its login expires is read and kept; nothing else the CLI prints is logged or stored.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// `<data>/agent/account-ends.json`: when an account's subscription ends, by T3 instance, as RFC 3339
/// (`{"claudeAgent_claude_code_2": "2026-11-30T02:00:00+01:00"}`). The CLI does not report it. Read afresh each time.
pub const ENDS: &str = "agent/account-ends.json";
pub const AHEAD_MS: u64 = 24 * 60 * 60_000;
/// How often the ends file is read, and each account's login status.
const ENDS_EVERY: Duration = Duration::from_secs(5 * 60);
const LOGINS_EVERY: Duration = Duration::from_secs(3 * 60 * 60);
const LOGIN_LIMIT: Duration = Duration::from_secs(5 * 60);
const STATUS_LIMIT: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Login { pub logged_in: bool, pub expires_ms: Option<u64> }

/// The Claude accounts' own sign-in; a fake in tests. Both block, for a bounded time.
pub trait Accounts: Send + Sync {
    /// Opens the account's sign-in page and waits until it is signed in, `cancel` is set or the time is up.
    fn login(&self, instance: &str, cancel: &AtomicBool) -> Result<(), String>;
}
pub struct NoAccounts;
impl Accounts for NoAccounts {
    fn login(&self, _: &str, _: &AtomicBool) -> Result<(), String> { Err("no sign-in here".into()) }
}

/// The accounts T3 lists on this Mac, through Claude Code's CLI.
pub struct Cli;
fn home() -> PathBuf { std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default() }
fn accounts() -> Vec<(String, PathBuf)> { agent::accounts::config_dirs_from_t3(&home().join(".t3/userdata/settings.json"), &home()) }
/// `claude auth <args>` on the account in `dir` alone (the default account with the variable removed). Nothing it
/// prints reaches a log: an account's address and the sign-in link are among it.
fn command(claude: &Path, home: &Path, dir: &Path, args: &[&str]) -> Command {
    use std::os::unix::process::CommandExt;
    let mut cmd = Command::new(claude);
    crate::claude_cli::account_env(&mut cmd, (dir != home.join(".claude")).then_some(dir));
    cmd.arg("auth").args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0);
    cmd
}
fn wait(mut cmd: Command, cancel: &AtomicBool, limit: Duration) -> Result<std::process::Child, String> {
    let mut child = cmd.spawn().map_err(|_| "Claude Code could not start".to_owned())?;
    let began = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(s)) if s.success() => return Ok(child),
            Ok(Some(_)) | Err(_) => return Err("it ended without signing in".into()),
            Ok(None) => {}
        }
        let cancelled = cancel.load(Ordering::Acquire);
        if cancelled || began.elapsed() >= limit {
            // Its whole group: the CLI's own children go with it.
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL); }
            let _ = child.wait();
            return Err(if cancelled { crate::emergency::outage::CANCELLED.into() } else { "it took too long".into() });
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
impl Accounts for Cli {
    fn login(&self, instance: &str, cancel: &AtomicBool) -> Result<(), String> {
        let (_, dir) = accounts().into_iter().find(|(i, _)| i == instance).ok_or("T3 no longer lists this account")?;
        wait(command(&crate::claude_cli::claude_path(), &home(), &dir, &["login"]), cancel, LOGIN_LIMIT).map(drop)
    }
}
fn status(dir: &Path, cancel: &AtomicBool) -> Option<Login> {
    use std::io::Read;
    let mut cmd = command(&crate::claude_cli::claude_path(), &home(), dir, &["status", "--json"]);
    cmd.stdout(Stdio::piped());
    // Its one short JSON object fits the pipe, so it ends without being read along.
    let mut out = wait(cmd, cancel, STATUS_LIMIT).ok()?.stdout.take()?;
    let mut text = String::new();
    out.read_to_string(&mut text).ok()?;
    parse_status(&text)
}
/// `loggedIn` and `loginExpiresAt` (RFC 3339, or an epoch in seconds or milliseconds), and nothing else.
pub fn parse_status(json: &str) -> Option<Login> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let at = &v["loginExpiresAt"];
    let expires_ms = at.as_str().and_then(time).or_else(|| at.as_u64().map(|n| if n < 100_000_000_000 { n * 1000 } else { n }));
    Some(Login { logged_in: v["loggedIn"].as_bool()?, expires_ms })
}
fn time(s: &str) -> Option<u64> { chrono::DateTime::parse_from_rfc3339(s).ok().map(|d| d.timestamp_millis().max(0) as u64) }

/// `ENDS`, now; an entry that is no time is left out (and logged).
pub fn ends(data: &Path) -> BTreeMap<String, u64> {
    let map: BTreeMap<String, String> = match std::fs::read(data.join(ENDS)) {
        Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|_| { eprintln!("accounts: {ENDS} is not {{\"<instance>\": \"<RFC 3339 time>\"}}"); Default::default() }),
        Err(_) => return Default::default(),
    };
    map.into_iter().filter_map(|(i, t)| {
        let at = time(&t);
        if at.is_none() { eprintln!("accounts: the end of {i} in {ENDS} is not an RFC 3339 time"); }
        Some((i, at?))
    }).collect()
}

/// What to warn of now: each login expiring and each subscription ending within `AHEAD_MS`, as (id, text). The id
/// carries the date, so a renewed one warns again.
pub fn due(logins: &[(String, Login)], ends: &BTreeMap<String, u64>, now: u64) -> Vec<(String, String)> {
    let soon = |at: u64| at > now && at - now <= AHEAD_MS;
    let name = |i: &str| { let n = t3::harness::name(i); let mut c = n.chars(); c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default() };
    let when = |at: u64| agent::limits::when(at, now);
    let expiring = logins.iter().filter(|(_, l)| l.logged_in).filter_map(|(i, l)| l.expires_ms.filter(|at| soon(*at)).map(|at|
        (format!("login:{i}:{at}"), format!("{}'s sign-in expires at {}. Sign in again before then.", name(i), when(at)))));
    let ending = ends.iter().filter(|(_, at)| soon(**at)).map(|(i, at)| (format!("end:{i}:{at}"), format!("{}'s subscription ends at {}.", name(i), when(*at))));
    expiring.chain(ending).collect()
}

/// Whether the accounts' logins are read now: only with T3 consent, at once after it opens, then every few hours.
fn logins_due(consent: bool, since_last: Option<Duration>) -> bool {
    consent && since_last.is_none_or(|d| d >= LOGINS_EVERY)
}

/// Reads them at the start and every few hours (the ends file every five minutes) until the agent runtime stops.
pub async fn watch(data: PathBuf, warn: impl Fn(String, String)) {
    // Ending this ends a read in progress: the runtime's end waits for it.
    struct End(std::sync::Arc<AtomicBool>);
    impl Drop for End { fn drop(&mut self) { self.0.store(true, Ordering::Release) } }
    let end = End(Default::default());
    let mut logins: Vec<(String, Login)> = vec![];
    let mut read: Option<Instant> = None;
    loop {
        // Review 1203 #1: T3 Code's settings and Claude Code's CLI are read only once the user has connected T3 Code
        // (Setup's Connect, the same switch every T3 client checks); before that nothing of either is touched.
        let consent = crate::setup_wizard::t3_consent().load(Ordering::Acquire);
        if !consent { logins.clear(); read = None; }
        if logins_due(consent, read.map(|t| t.elapsed())) {
            read = Some(Instant::now());
            let cancel = end.0.clone();
            logins = tokio::task::spawn_blocking(move || accounts().into_iter().filter_map(|(i, dir)| Some((i, status(&dir, &cancel)?))).collect()).await.unwrap_or_default();
        }
        for (id, text) in due(&logins, &ends(&data), agent::now_ms()) { warn(id, text); }
        tokio::time::sleep(ENDS_EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const NOW: u64 = 1_795_000_000_000;

    /// Review 1203 #1: before Setup's Connect (a fresh or alpha.2 public profile) T3 Code's settings file and the
    /// `claude` CLI are never read; after it, at once and then every few hours.
    #[test]
    fn logins_are_read_only_after_t3_consent() {
        assert!(!logins_due(false, None));
        assert!(!logins_due(false, Some(LOGINS_EVERY * 2)));
        assert!(logins_due(true, None));
        assert!(!logins_due(true, Some(Duration::from_secs(60))));
        assert!(logins_due(true, Some(LOGINS_EVERY)));
    }

    #[test]
    fn only_the_sign_in_and_its_expiry_are_read() {
        assert_eq!(parse_status(r#"{"loggedIn":true,"email":"x@example.com","loginExpiresAt":"2026-11-30T02:00:00+01:00"}"#), Some(Login { logged_in: true, expires_ms: time("2026-11-30T01:00:00Z") }));
        assert_eq!(parse_status(r#"{"loggedIn":true,"loginExpiresAt":1795003600}"#).unwrap().expires_ms, Some(1_795_003_600_000));
        assert_eq!(parse_status(r#"{"loggedIn":false}"#), Some(Login { logged_in: false, expires_ms: None }));
        assert_eq!(parse_status("Not logged in"), None);
    }

    #[test]
    fn a_login_and_a_subscription_warn_within_a_day_and_never_after() {
        let login = |at| vec![("claudeAgent".to_owned(), Login { logged_in: true, expires_ms: Some(at) })];
        let ends = |at| BTreeMap::from([("claudeAgent_claude_code_2".to_owned(), at)]);
        let hour = 3_600_000;
        let both = due(&login(NOW + 2 * hour), &ends(NOW + 23 * hour), NOW);
        assert_eq!(both.len(), 2);
        assert!(both[0].1.starts_with("The main Claude account's sign-in expires at "), "{both:?}");
        assert!(both[1].1.starts_with("Claude code 2's subscription ends at "), "{both:?}");
        assert!(due(&login(NOW + 25 * hour), &ends(NOW + 25 * hour), NOW).is_empty());
        assert!(due(&login(NOW - 1), &ends(NOW), NOW).is_empty());
        // The date is in the id: the same one is told once, a renewed one again.
        assert_ne!(due(&[], &ends(NOW + hour), NOW)[0].0, due(&[], &ends(NOW + 2 * hour), NOW)[0].0);
    }

    #[test]
    fn the_ends_file_is_read_fresh_and_a_bad_entry_is_left_out() {
        let d = tempfile::tempdir().unwrap();
        assert!(ends(d.path()).is_empty());
        std::fs::create_dir_all(d.path().join("agent")).unwrap();
        std::fs::write(d.path().join(ENDS), r#"{"claudeAgent_claude_code_2":"2026-11-30T02:00:00+01:00","codex":"tomorrow"}"#).unwrap();
        assert_eq!(ends(d.path()), BTreeMap::from([("claudeAgent_claude_code_2".to_owned(), time("2026-11-30T01:00:00Z").unwrap())]));
        std::fs::write(d.path().join(ENDS), "{}").unwrap();
        assert!(ends(d.path()).is_empty());
    }

    /// Each account signs in in its own folder, the default one with the variable removed; a sign-in is bounded and
    /// cancellable. A stand-in script, never Claude Code.
    #[test]
    fn a_sign_in_is_the_accounts_own_bounded_and_cancellable() {
        let home = Path::new("/Users/someone");
        let dir = |d: &Path| command(Path::new("/bin/claude"), home, d, &["login"]).get_envs().find(|(k, _)| *k == "CLAUDE_CONFIG_DIR").map(|(_, v)| v.map(|v| v.to_owned()));
        assert_eq!(dir(&home.join(".claude")), Some(None));
        assert_eq!(dir(&home.join(".claude-account2")), Some(Some(home.join(".claude-account2").into_os_string())));
        let sh = |script: &str| { use std::os::unix::process::CommandExt; let mut c = Command::new("/bin/sh"); c.args(["-c", script]).process_group(0); c };
        assert!(wait(sh("exit 0"), &AtomicBool::new(false), Duration::from_secs(5)).is_ok());
        assert!(wait(sh("exit 1"), &AtomicBool::new(false), Duration::from_secs(5)).is_err());
        assert_eq!(wait(sh("sleep 30"), &AtomicBool::new(true), Duration::from_secs(5)).unwrap_err(), crate::emergency::outage::CANCELLED);
        assert_eq!(wait(sh("sleep 30"), &AtomicBool::new(false), Duration::from_millis(100)).unwrap_err(), "it took too long");
    }
}
