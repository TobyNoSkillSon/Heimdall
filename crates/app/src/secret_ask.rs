//! night1206 secret: `ask_secret`, Heimdall's own secret card (bug note 2026-12-06T23-47-01).
//!
//! At 22:05 on 6 Dec the relay needed Toby's Mac password for powermetrics. Its only tool was T3 Code's
//! request_secret, a card inside the T3 window with no notch prompt and no notification; Toby found it by chance
//! (22:06: "dont ask me questions in t3 code, i didnt even get any notification about it it should be in the notch").
//!
//! Now the agent calls `ask_secret` (label, reason, optional placeholder, optional sudo command). The card shows in the
//! notch as a question card does (`ui::agent_notice::secret_card`), with a secure field, OK and Cancel. The tool returns
//! at once with the request id; Toby's answer reaches the agent as a notice through the action outbox, as a fast read's
//! does:
//! - OK or Return: the value goes from the native secure field straight to `answered` as a `ui::SecretText` (whose
//!   `Debug` is `<secret>`), and is written to a one-use file: a named pipe, mode 0600, in a private folder (0700) under
//!   the temporary folder. The value never touches the disk: a writer thread hands it to the first reader, then the pipe
//!   is removed; unread, it is removed after `LIFETIME`. The notice names only the path. When the request named a sudo
//!   command, a grant for exactly `sudo -S -p '' <command> < <path>` is written for the relay thread
//!   (`heimdall_emergency::grants::write_sudo_secret`), which holds only while the pipe is there.
//! - Cancel, Esc: "cancelled". No answer within `CARD_LIFETIME`: "timed out", and the card goes.
//!
//! The value is never in a log line, the tool result, the outbox, the archive or the conversation: nothing here formats
//! it, and the tests check a sentinel against every line this module says.

use std::collections::HashMap;
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use agent::delivery::DeliveryPermit;
use anyhow::{bail, Context, Result};
use serde_json::Value;

pub use ui::agent_notice::SECRET_CARD_PREFIX as CARD_PREFIX;

/// How long an issued secret file waits for its one read.
pub const LIFETIME: Duration = Duration::from_secs(10 * 60);
/// How long the card waits for Toby.
pub const CARD_LIFETIME: Duration = Duration::from_secs(10 * 60);
/// How often the writer looks for a reader (a reader waits at most this long in its open).
const POLL: Duration = Duration::from_millis(30);

/// One open request: what the card asked and for whom the answer goes.
struct Pending {
    label: String,
    command: Option<String>,
    sink: Option<Sink>,
}
/// Where a request's notice goes: the asking agent's action outbox, under the permit of the call that asked (an agent
/// switched off meanwhile is told nothing).
pub type Sink = (Arc<agent::actions::Actions>, DeliveryPermit);

/// The open secret requests, the private folder their files go in, and Heimdall's data folder (for the sudo grant).
pub struct Broker {
    pending: Mutex<HashMap<String, Pending>>,
    dir: PathBuf,
    data: PathBuf,
    lifetime: Duration,
}

/// What one answer produced: the notice for the agent and the file.
pub struct Issued {
    pub notice: String,
    #[cfg_attr(not(test), allow(dead_code))] // the tests read the file it names
    pub path: PathBuf,
}

impl Broker {
    pub fn new(dir: PathBuf, data: PathBuf) -> Broker {
        Broker { pending: Mutex::new(HashMap::new()), dir, data, lifetime: LIFETIME }
    }

    /// Checks an `ask_secret` call and opens its request under `id` (a replayed call finds it open and is not shown
    /// again: `None` card). Returns the card to show and the tool's result line.
    pub fn request(&self, id: &str, args: &Value, sink: Option<Sink>, expires_ms: u64) -> Result<(Option<ui::agent_notice::AgentNotice>, String)> {
        let text = |k: &str| args[k].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        let label = text("label").context("INVALID_ARGUMENT: label: what the secret is, e.g. \"Mac password\"")?;
        let reason = text("reason").context("INVALID_ARGUMENT: reason: one line on what it is for")?;
        let command = text("command");
        if let Some(c) = &command {
            if !heimdall_emergency::deny::sudo_command_ok(c) {
                bail!("INVALID_ARGUMENT: command: one plain command, as you will run it after sudo -S -p '': letters, digits, spaces and . / : = , + @ % _ - only, not starting with -");
            }
        }
        let line = format!(
            "Secret request pending: request_id {id}. The card is in Heimdall's notch; when {{user}} enters it, a notice brings the path of a one-use file (or says they cancelled or it timed out). End your turn: never poll."
        );
        let mut pending = self.pending.lock().unwrap();
        if pending.contains_key(id) {
            return Ok((None, line));
        }
        let card = ui::agent_notice::secret_card(id, &label, &reason, text("placeholder").as_deref(), command.as_deref(), expires_ms);
        pending.insert(id.to_owned(), Pending { label, command, sink });
        Ok((Some(card), line))
    }

    /// Whether `id` is still waiting for Toby.
    #[cfg(test)]
    pub fn is_open(&self, id: &str) -> bool {
        self.pending.lock().unwrap().contains_key(id)
    }

    /// Toby's value for request `id`: written to a one-use file, and the agent's notice naming only its path. `None`
    /// when the request is not open (answered, cancelled, timed out): the value is dropped.
    pub fn answer(&self, id: &str, secret: &ui::SecretText, relay: Option<&str>) -> Option<(Result<Issued>, Option<Sink>)> {
        let mut p = self.pending.lock().unwrap().remove(id)?;
        let sink = p.sink.take();
        Some(((|| {
            let path = issue(&self.dir, secret, self.lifetime)?;
            let mut sudo = String::new();
            if let Some(c) = &p.command {
                let now = agent::now_ms();
                let granted = relay.ok_or_else(|| "no relay thread".to_owned()).and_then(|t| {
                    heimdall_emergency::grants::write_sudo_secret(&self.data, id, &path, c, t, now, now + self.lifetime.as_millis() as u64)
                });
                sudo = match granted {
                    Ok(_) => format!(" For sudo run exactly: sudo -S -p '' {c} < {}", path.display()),
                    Err(e) => {
                        say(&format!("secret {id}: no sudo grant ({e})"));
                        " Heimdall could not let sudo through for it, so use it without sudo or tell them.".to_owned()
                    }
                };
            }
            let notice = format!(
                "Secret \"{}\" ({id}): it is in {}, a one-use file only {{user}} can read, deleted after its first read or in {} minutes. Read it once, inside the command that needs it: KEY=\"$(cat {})\", or as stdin, never as an argument.{sudo} Never print, log or repeat the value.",
                p.label,
                path.display(),
                self.lifetime.as_secs() / 60,
                path.display(),
            );
            Ok(Issued { notice, path })
        })(), sink))
    }

    /// Toby cancelled request `id` (Cancel, Esc), or it timed out (`timed_out`): the agent's notice, or `None` when it
    /// was not open.
    pub fn close(&self, id: &str, timed_out: bool) -> Option<(String, Option<Sink>)> {
        let p = self.pending.lock().unwrap().remove(id)?;
        let what = if timed_out { format!("no answer in {} minutes, so the card is gone", CARD_LIFETIME.as_secs() / 60) } else { "{user} cancelled it".to_owned() };
        Some((format!("Secret \"{}\" ({id}): {what}; no secret. Do without it, or say in your reply what it was for; never ask again unprompted.", p.label), p.sink))
    }
}

/// Writes `secret` to a new one-use file in `dir` and returns its path: a named pipe, 0600, in `dir` made or narrowed
/// to 0700 (and owned by this user). A writer thread hands the value, with one newline after it (as `echo` gives it,
/// and as `sudo -S` reads a line), to the first reader and removes the pipe; unread, the pipe goes after `lifetime`.
/// Stale files of earlier runs in `dir` are removed first.
pub fn issue(dir: &Path, secret: &ui::SecretText, lifetime: Duration) -> Result<PathBuf> {
    if secret.is_empty() { bail!("an empty secret"); }
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).with_context(|| format!("creating {}", dir.display()))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    let meta = std::fs::symlink_metadata(dir)?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } { bail!("{} is not this user's own folder", dir.display()); }
    sweep(dir, lifetime);
    let path = dir.join(format!("s-{}", random_hex(12)));
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).context("secret path")?;
    if unsafe { libc::mkfifo(c.as_ptr(), 0o600) } != 0 { return Err(std::io::Error::last_os_error()).context("making the secret pipe"); }
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    let made = std::fs::symlink_metadata(&path)?;
    let (dev, ino) = (made.dev(), made.ino());
    let mut bytes = secret.expose().as_bytes().to_vec();
    bytes.push(b'\n');
    let serve_path = path.clone();
    std::thread::Builder::new().name("secret-file".into()).spawn(move || serve(&serve_path, bytes, dev, ino, Instant::now() + lifetime))?;
    Ok(path)
}

/// The writer: waits for the first reader of the pipe (an open for writing fails until one opens it), checks the open
/// file is still the pipe it made (never a file put in its place), removes the pipe so no one else finds it, writes,
/// and wipes the bytes. Past `deadline` it removes the pipe unread.
fn serve(path: &Path, mut bytes: Vec<u8>, dev: u64, ino: u64, deadline: Instant) {
    while Instant::now() < deadline {
        match std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(path) {
            Ok(mut f) => {
                let ours = f.metadata().is_ok_and(|m| m.file_type().is_fifo() && m.dev() == dev && m.ino() == ino);
                let _ = std::fs::remove_file(path);
                if ours {
                    use std::os::fd::AsRawFd;
                    unsafe {
                        let fd = f.as_raw_fd();
                        let flags = libc::fcntl(fd, libc::F_GETFL);
                        libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK);
                    }
                    let _ = f.write_all(&bytes);
                }
                bytes.fill(0);
                return;
            }
            Err(e) if e.raw_os_error() == Some(libc::ENXIO) => std::thread::sleep(POLL),
            // Gone (removed by hand or a sweep) or unreadable: nothing to hand over.
            Err(_) => break,
        }
    }
    // Removed unread only if it is still the pipe this thread made.
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.dev() == dev && m.ino() == ino) { let _ = std::fs::remove_file(path); }
    bytes.fill(0);
}

/// Removes leftover secret files (`s-*`) older than `lifetime` (a run that stopped mid-wait).
fn sweep(dir: &Path, lifetime: Duration) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let old = e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|age| age > lifetime);
        if old && e.file_name().to_string_lossy().starts_with("s-") { let _ = std::fs::remove_file(e.path()); }
    }
}

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    let read = std::fs::File::open("/dev/urandom").and_then(|mut f| std::io::Read::read_exact(&mut f, &mut buf));
    if read.is_err() {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        buf.iter_mut().enumerate().for_each(|(k, b)| *b = (n >> (8 * (k % 16))) as u8 ^ std::process::id() as u8);
    }
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

/// Every line this module logs goes through here (kept in tests, so a sentinel can be checked against them all).
fn say(line: &str) {
    eprintln!("ask_secret: {line}");
    #[cfg(test)]
    SAID.lock().unwrap().push(line.to_owned());
}
#[cfg(test)]
static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());

// ---- the live app's glue ----

/// The private folder for this data folder's secret files, under the temporary folder (a lab run's apart from the
/// real one's).
fn folder(data: &Path) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    data.hash(&mut h);
    std::env::temp_dir().join(format!("heimdall-secrets-{:08x}", h.finish() as u32))
}

fn broker() -> &'static Broker {
    static BROKER: OnceLock<Broker> = OnceLock::new();
    BROKER.get_or_init(|| {
        let data = heimdall_home::data_dir();
        Broker::new(folder(&data), data)
    })
}

/// `ask_secret`: shows the card and returns at once; the answer comes as a notice (`answered`, `cancelled`).
pub fn start(tools: &crate::bridge::Tools, actions: &Arc<agent::actions::Actions>, args: &Value, op: &str, p: &DeliveryPermit) -> Result<String> {
    p.check()?;
    // The receipt's body is what the card shows, never a value; a replay of the same call finds the same id.
    let body = serde_json::json!({"label": args["label"], "reason": args["reason"], "command": args["command"]}).to_string();
    let receipt = actions.receipt(op, "ask_secret", &body, None, p)?;
    let id = format!("{CARD_PREFIX}{receipt}");
    let expires_ms = agent::now_ms() + CARD_LIFETIME.as_millis() as u64;
    let (card, line) = broker().request(&id, args, Some((actions.clone(), p.clone())), expires_ms)?;
    let line = agent::identity::tokens(&line, &agent::identity::current());
    if let Some(card) = card {
        tools.send_notch(ui::UiUpdate::AgentNotice(card));
        let timer = id.clone();
        std::thread::Builder::new().name("secret-card-timeout".into()).spawn(move || {
            std::thread::sleep(CARD_LIFETIME);
            if let Some((text, sink)) = broker().close(&timer, true) {
                ui::Ui::handle().send(ui::UiUpdate::DismissAgentNotice(timer.clone()));
                deliver(&timer, &text, sink);
            }
        })?;
    }
    Ok(line)
}

/// Toby's value for card `id` (OK or Return): off the main thread, written to its one-use file, and the agent told
/// the path. Never logged.
pub fn answered(id: String, secret: ui::SecretText) {
    let spawned = std::thread::Builder::new().name("secret-answer".into()).spawn(move || {
        let relay = heimdall_emergency::relay_thread(&broker().data);
        match broker().answer(&id, &secret, relay.as_deref()) {
            None => say(&format!("{id} is no longer open; the value was dropped")),
            Some((Err(e), sink)) => {
                say(&format!("{id}: the secret file was not made: {e:#}"));
                deliver(&id, &format!("Secret request {id}: Heimdall could not make its file, so there is no secret. Tell {{user}}."), sink);
            }
            Some((Ok(issued), sink)) => deliver(&id, &issued.notice, sink),
        }
        drop(secret);
    });
    if let Err(e) = spawned { say(&format!("could not start the answer thread: {e}")); }
}

/// Toby cancelled card `id` (Cancel or Esc).
pub fn cancelled(id: String) {
    if let Some((text, sink)) = broker().close(&id, false) {
        std::thread::spawn(move || deliver(&id, &text, sink));
    }
}

/// One notice to the agent that asked, through its action outbox (durable, once per id).
fn deliver(id: &str, text: &str, sink: Option<Sink>) {
    let Some((actions, permit)) = sink else { return say(&format!("{id}: no agent to tell")) };
    let text = agent::identity::tokens(text, &agent::identity::current());
    let sent = permit.check().and_then(|_| actions.enqueue(&format!("{id}:result"), &text, &permit)).and_then(|_| actions.drain(&permit));
    if let Err(e) = sent { say(&format!("{id}: the notice was not delivered: {e:#}")); }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SENTINEL: &str = "SENTINEL-hunter2-9c41";

    fn lab() -> (tempfile::TempDir, Broker) {
        let dir = tempfile::tempdir().unwrap();
        let b = Broker::new(dir.path().join("secrets"), dir.path().join("data"));
        (dir, b)
    }

    fn args() -> Value {
        serde_json::json!({"label": "Mac password", "reason": "powermetrics needs sudo for the night energy run", "command": "/usr/bin/powermetrics -n 1"})
    }

    fn wait_gone(p: &Path) -> bool {
        let until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < until {
            if std::fs::symlink_metadata(p).is_err() { return true; }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn the_file_is_a_private_pipe_read_once_then_gone() {
        let (dir, _) = lab();
        let folder = dir.path().join("secrets");
        let path = issue(&folder, &ui::SecretText::new(SENTINEL), LIFETIME).unwrap();
        let m = std::fs::symlink_metadata(&path).unwrap();
        assert!(m.file_type().is_fifo(), "a pipe: the value is never on disk");
        assert_eq!(m.permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(&folder).unwrap().permissions().mode() & 0o777, 0o700);
        // Read as a command would: the value and one newline, once.
        let out = std::process::Command::new("/bin/sh").arg("-c").arg(format!("KEY=\"$(cat '{}')\"; [ \"$KEY\" = '{SENTINEL}' ] && echo same", path.display())).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "same", "{}", String::from_utf8_lossy(&out.stderr));
        assert!(wait_gone(&path), "deleted after the first read");
        assert!(std::fs::read(&path).is_err(), "a second read finds nothing");
    }

    #[test]
    fn an_unread_file_is_deleted_after_its_lifetime() {
        let (dir, _) = lab();
        let path = issue(&dir.path().join("secrets"), &ui::SecretText::new(SENTINEL), Duration::from_millis(300)).unwrap();
        assert!(std::fs::symlink_metadata(&path).is_ok());
        std::thread::sleep(Duration::from_millis(500));
        assert!(wait_gone(&path), "gone after its lifetime");
        // A reader after that finds nothing (and never blocks on a pipe nobody serves).
        assert!(std::fs::File::open(&path).is_err());
    }

    #[test]
    fn stdin_redirect_reads_it_as_sudo_would() {
        let (dir, _) = lab();
        let path = issue(&dir.path().join("secrets"), &ui::SecretText::new(SENTINEL), LIFETIME).unwrap();
        let out = std::process::Command::new("/bin/sh").arg("-c").arg(format!("IFS= read -r line < {}; [ \"$line\" = '{SENTINEL}' ] && echo same", path.display())).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "same");
        assert!(wait_gone(&path));
    }

    #[test]
    fn a_request_answer_round_never_carries_the_value_in_any_line() {
        let (_dir, b) = lab();
        SAID.lock().unwrap().clear();
        let (card, result) = b.request("secret:r1", &args(), None, u64::MAX).unwrap();
        let card = card.expect("the card");
        assert!(format!("{card:?}").contains("sudo /usr/bin/powermetrics -n 1"), "the card shows the command it is for");
        // A replay of the same call does not show a second card.
        assert!(b.request("secret:r1", &args(), None, u64::MAX).unwrap().0.is_none());
        let issued = b.answer("secret:r1", &ui::SecretText::new(SENTINEL), Some("thread-relay")).unwrap().0.unwrap();
        assert!(issued.notice.contains(&issued.path.display().to_string()));
        assert!(issued.notice.contains(&format!("sudo -S -p '' /usr/bin/powermetrics -n 1 < {}", issued.path.display())), "{}", issued.notice);
        // Answered once: a second answer is dropped, and logged without the value.
        assert!(b.answer("secret:r1", &ui::SecretText::new(SENTINEL), None).is_none());
        let close = b.close("secret:r1", false);
        assert!(close.is_none());
        let said = SAID.lock().unwrap().clone();
        for line in [result.clone(), issued.notice.clone(), format!("{card:?}")].iter().chain(said.iter()) {
            assert!(!line.contains(SENTINEL), "the value leaked into {line:?}");
        }
        // The grant file holds the path and command, never the value.
        let grants = std::fs::read_dir(b.data.join(heimdall_emergency::grants::DIR)).unwrap().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "json")).count();
        assert_eq!(grants, 1, "one sudo grant for the relay");
        for e in walk(&b.data) { assert!(!std::fs::read(&e).unwrap_or_default().windows(SENTINEL.len()).any(|w| w == SENTINEL.as_bytes()), "{}", e.display()); }
        let _ = std::fs::read(&issued.path);
    }

    #[test]
    fn without_a_relay_or_a_command_no_sudo_grant_is_written() {
        let (_dir, b) = lab();
        b.request("secret:r2", &serde_json::json!({"label":"API key","reason":"for the lab"}), None, u64::MAX).unwrap();
        let issued = b.answer("secret:r2", &ui::SecretText::new(SENTINEL), Some("thread-relay")).unwrap().0.unwrap();
        assert!(!issued.notice.contains("sudo"), "{}", issued.notice);
        b.request("secret:r3", &args(), None, u64::MAX).unwrap();
        let issued3 = b.answer("secret:r3", &ui::SecretText::new(SENTINEL), None).unwrap().0.unwrap();
        assert!(issued3.notice.contains("could not let sudo through"), "{}", issued3.notice);
        assert!(!b.data.join(heimdall_emergency::grants::DIR).exists() || walk(&b.data.join(heimdall_emergency::grants::DIR)).iter().all(|p| p.extension().is_none_or(|x| x != "json")));
        let _ = std::fs::read(&issued.path);
        let _ = std::fs::read(&issued3.path);
    }

    #[test]
    fn cancel_and_timeout_are_clear_refusals_and_bad_arguments_are_refused() {
        let (_dir, b) = lab();
        b.request("secret:c", &args(), None, u64::MAX).unwrap();
        let (text, _) = b.close("secret:c", false).unwrap();
        assert!(text.contains("cancelled") && text.contains("no secret"), "{text}");
        assert!(b.answer("secret:c", &ui::SecretText::new(SENTINEL), None).is_none(), "a value after Cancel is dropped");
        b.request("secret:t", &args(), None, u64::MAX).unwrap();
        let (text, _) = b.close("secret:t", true).unwrap();
        assert!(text.contains("no answer") && text.contains("no secret"), "{text}");
        assert!(b.request("secret:x", &serde_json::json!({"label":"x"}), None, 1).is_err());
        assert!(b.request("secret:x", &serde_json::json!({"label":"x","reason":"r","command":"ls; rm -rf /"}), None, 1).is_err());
        assert!(b.request("secret:x", &serde_json::json!({"label":"x","reason":"r","command":"-u root sh"}), None, 1).is_err());
        assert!(!b.is_open("secret:x"));
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        let mut out = vec![];
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() { out.extend(walk(&p)); } else { out.push(p); }
        }
        out
    }
}
