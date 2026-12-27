//! A finished task's own build output, cleaned once the task has settled for good (personal edition, 14 Dec 2026).
//!
//! Tasks claim the build folders they create in a ledger kept by a tool of the user's own, outside this repository; the
//! tool deletes a task's claims when the task ends (`--owner=<task> end`). A task that forgets to end leaves them behind
//! (59 GB of abandoned task builds on 14 Dec). Heimdall knows when one of its tasks is over for good: the moment
//! `Workers::archive_if_finished` archives it. This module runs the user's tool for that task then, and only when every
//! check below passes; anything unproven leaves the output where it is, for the tool's own `interrupted` and `scan`.
//!
//! - Off unless the user's private config (`CONFIG_FILE` in Heimdall's data folder) turns it on and names the tool, its
//!   ledger and the interpreter. Nothing about the tool is built in: the public edition never registers it.
//! - When: only after `archive_if_finished` recorded the archive (finished, reported, no run, question, approval,
//!   background command, watcher, live delegated task or live session), and once Heimdall's own records agree
//!   (`settled`): a task Heimdall started, archived on the very run it settled at, completed, its final notice
//!   delivered, and nothing of it waiting: no held or withheld turn, no unconfirmed or queued delivery, no held or phone
//!   message, no sign-in retry, unreported kill, outlived watcher, approval, pause, delegated wait, failover move,
//!   recorded child or supervised job without a proved end. A task that closes itself is archived before its delivery
//!   path clears its pending final, so the cleanup's thread waits up to `SETTLE_WAIT` for that; past it, nothing runs.
//!   Checked again just before the tool runs.
//! - Whose: the owner is the task's exact T3 thread id, which T3 gives each command of that thread as `T3CODE_THREAD_ID`
//!   (Claude sessions get it in their process environment, Codex threads through their own
//!   `shell_environment_policy.set`, while the shared Codex app-server itself has none). Providers not proven to do
//!   that are skipped. Never a process id, a supervisor's environment, a title or a path.
//! - What: only explicit claims of that owner (`plan`): every unreleased, unretained claim must be an absolute, plain
//!   path whose last part is a rebuildable build folder (`DISPOSABLE`), never claimed, retained or released by anyone
//!   else, and no `run` wrapper of the owner may still be open. One doubtful claim and nothing runs, since the tool's
//!   `end` takes all of them.
//! - How: off the caller's thread, one at a time, the tool checked (plain files owned by the user or root, nothing
//!   group- or world-writable, no links, optional pinned digest), run with `-I`, a cleared environment and a time limit.
use super::Workers;
use agent::actions::Actions;
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// The user's private switch, under Heimdall's data folder: `{"enabled": true, "tool": "/abs/…", "ledger": "/abs/…",
/// "python": "/usr/bin/python3", "sha256": "<optional hex digest of the tool>"}`. Absent: off.
pub const CONFIG_FILE: &str = "agent/private/output-cleanup.json";
/// The only folder names cleaned: each is rebuilt by one command. A claimed `dist`, `build` or venv may hold a
/// deliverable, so a task holding one is left to clean up by hand.
pub const DISPOSABLE: [&str; 4] = ["target", ".build", "DerivedData", "node_modules"];
/// Providers whose commands are proven to carry their own thread's id (see the module note).
const PROVEN_PROVIDERS: [&str; 2] = ["claudeAgent", "codex"];
/// How long the tool may run (it lists open files with lsof, up to two minutes, then deletes).
pub const RUN_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// How long a settled task's records may take to agree (its pending final cleared, its notice delivered), and how often
/// they are read meanwhile, on the cleanup's own thread.
pub const SETTLE_WAIT: Duration = Duration::from_secs(15 * 60);
const SETTLE_POLL: Duration = Duration::from_secs(30);
const LEDGER_MAX_BYTES: u64 = 64 << 20;
const SAFE_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
/// One cleanup at a time: the ledger is one append-only file.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// A task Heimdall archived as finished. `still_settled` reads Heimdall's records again: the reason when it no longer
/// is (a later turn, a delivery not confirmed, a store that cannot be read).
#[derive(Clone)]
pub struct Settlement {
    pub thread: String,
    pub run: String,
    pub still_settled: Arc<dyn Fn() -> std::result::Result<(), String> + Send + Sync>,
}
/// What `Workers` calls with each settled task; it must return at once.
pub type Hook = Arc<dyn Fn(Settlement) + Send + Sync>;

impl Workers {
    /// Turn the cleanup on (`install`) or off. Off by default.
    pub fn set_output_cleanup(&self, hook: Option<Hook>) {
        *self.output_cleanup.lock().unwrap() = hook;
    }
    /// Called by `archive_if_finished` once the archive is recorded, without the store's lock held. Cheap: one indexed
    /// read of whose task it is; the waiting, the checks and the tool are on the hook's own thread.
    pub(super) fn settled_for_cleanup(&self, thread: &str, run: Option<&str>) {
        let Some(hook) = self.output_cleanup.lock().unwrap().clone() else { return };
        let Some(run) = run else {
            eprintln!("t3: output cleanup skipped for finished task {thread}: no run recorded");
            return;
        };
        if self.crewmate_of(thread).is_some() {
            return;
        }
        // A watcher past its cap when the task closed may have outlived it: never cleaned, even once that line is said.
        let judged = {
            let db = self.db.lock().unwrap();
            identity(&db, thread).and_then(|()| {
                let outlived: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM watcher_outlived WHERE thread=?)", [thread], |r| r.get(0))?;
                ensure!(!outlived, "a watcher outlived the task");
                Ok(())
            })
        };
        if let Err(e) = judged {
            eprintln!("t3: output cleanup skipped for finished task {thread}: {e:#}");
            return;
        }
        let (db, actions, t, r) = (self.db.clone(), self.actions.clone(), thread.to_owned(), run.to_owned());
        let still: Arc<dyn Fn() -> std::result::Result<(), String> + Send + Sync> = Arc::new(move || settled(&db, &actions, &t, &r));
        hook(Settlement { thread: thread.to_owned(), run: run.to_owned(), still_settled: still });
    }
}

/// Turn the cleanup on for `workers` when the user's private config in `data` asks for it. Any doubt about the config
/// leaves it off, said once in the log.
pub fn install(workers: &Workers, data: &Path) {
    match Config::load(&data.join(CONFIG_FILE)) {
        Ok(None) => {}
        Ok(Some(config)) => match std::env::var_os("HOME").filter(|h| Path::new(h).is_absolute()) {
            Some(home) => {
                let cleanup = Arc::new(LedgerCleanup::new(config, PathBuf::from(home), Arc::new(Process)));
                workers.set_output_cleanup(Some(cleanup.hook()));
                eprintln!("t3: output cleanup of settled tasks is on");
            }
            None => eprintln!("t3: output cleanup stays off: no home folder"),
        },
        Err(e) => eprintln!("t3: output cleanup stays off: {e:#}"),
    }
}

// ---------------------------------------------------------------- Heimdall's own records

/// Rows that mean something of the task is still waiting: (table, further condition, reason).
const WAITING: [(&str, &str, &str); 17] = [
    ("held", "", "a held turn"),
    ("pending_finals", "", "a final not yet sent"),
    ("withheld", "", "a withheld turn"),
    ("carried", "", "a result whose delivery is not confirmed"),
    ("held_sends", "", "a message waiting to be sent"),
    ("queued_sends", "", "a queued message"),
    ("auth_failures", "", "a sign-in retry"),
    ("killed", " AND reported=0", "a killed command not yet reported"),
    ("killed_pending", "", "a kill line not yet delivered"),
    ("watcher_outlived", "", "a watcher that outlived the task"),
    ("approval_waits", "", "an approval"),
    ("job_holds", "", "a pause"),
    ("kept_for_children", "", "delegated tasks"),
    ("cleared", "", "a close still pending"),
    ("task_failovers", " AND sent_ms IS NULL", "an account move"),
    ("supervised", " AND state IS NULL", "a supervised job without a proved end"),
    ("children", "", "a sub-agent or background command on record"),
];

/// Whether `thread` is still settled at `run` by Heimdall's records (module note), its final notice delivered and no
/// notice of it still waiting in the outbox. Any read that fails is a reason.
pub(crate) fn settled(db: &Mutex<Connection>, actions: &Actions, thread: &str, run: &str) -> std::result::Result<(), String> {
    let notices = {
        let db = db.lock().map_err(|_| "the task store's lock is poisoned".to_owned())?;
        records(&db, thread, run).map_err(|e| format!("{e:#}"))?
    };
    let state = |id: &str| actions.outbox_state(id).map(|s| s.map(|(d, _)| d)).map_err(|e| format!("outbox not read: {e:#}"));
    // As `Workers::terminal_reported`: the notice's own delivered row, or its heartbeat resend's.
    let mut reported = false;
    for id in &notices.terminal {
        if state(id)? == Some(1) || state(&format!("{id}:again"))? == Some(1) {
            reported = true;
            break;
        }
    }
    if !reported {
        return Err("its final notice is not delivered".into());
    }
    // Waiting: neither the notice nor its resend delivered, and one of them still queued.
    for id in &notices.all {
        let (own, again) = (state(id)?, state(&format!("{id}:again"))?);
        if own != Some(1) && again != Some(1) && (own == Some(0) || again == Some(0)) {
            return Err("a notice of it is still waiting for delivery".into());
        }
    }
    Ok(())
}

struct Notices {
    /// The run's own terminal notices.
    terminal: Vec<String>,
    /// Every notice of the thread.
    all: Vec<String>,
}

/// Whose task it is: one Heimdall started, under a plain task id, on a provider proven to give it its own id.
fn identity(db: &Connection, thread: &str) -> Result<()> {
    ensure!(plain_task_id(thread), "its id is not a plain task id");
    let row: Option<(String, String)> =
        db.query_row("SELECT kind,provider FROM workers WHERE thread=?", [thread], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    let Some((kind, provider)) = row else { bail!("not one of Heimdall's tasks") };
    ensure!(kind == "task", "not a task Heimdall started");
    ensure!(PROVEN_PROVIDERS.iter().any(|p| provider.starts_with(p)), "its provider {provider} is not proven to give each task its own id");
    Ok(())
}

fn records(db: &Connection, thread: &str, run: &str) -> Result<Notices> {
    identity(db, thread)?;
    let row: Option<(Option<String>, String, bool)> = db
        .query_row("SELECT run,status,archived FROM workers WHERE thread=?", [thread], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let Some((now, status, archived)) = row else { bail!("not one of Heimdall's tasks") };
    ensure!(archived, "not archived");
    ensure!(now.as_deref() == Some(run), "a later turn started");
    ensure!(status == "completed", "its last turn ended {status}");
    for (table, more, why) in WAITING {
        let sql = format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE thread=?1{more})");
        if db.query_row(&sql, [thread], |r| r.get::<_, bool>(0)).with_context(|| format!("{why}: not read"))? {
            bail!("{why}");
        }
    }
    if db.query_row("SELECT EXISTS(SELECT 1 FROM phone_turns WHERE thread=? AND state='pending')", [thread], |r| r.get::<_, bool>(0)).context("phone replies: not read")? {
        bail!("a phone reply not yet sent");
    }
    let terminal: Vec<String> = db
        .prepare("SELECT id FROM notices WHERE thread=?1 AND run=?2 AND kind='terminal'")?
        .query_map([thread, run], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let all: Vec<String> = db.prepare("SELECT id FROM notices WHERE thread=?1")?.query_map([thread], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    Ok(Notices { terminal, all })
}

/// Heimdall's task ids: `mcp:` and a UUID. Anything else (and so anything an argument parser could take for an option)
/// is never an owner.
pub fn plain_task_id(thread: &str) -> bool {
    thread.strip_prefix("mcp:").is_some_and(|u| uuid::Uuid::try_parse(u).is_ok_and(|p| p.hyphenated().to_string() == u))
}

// ---------------------------------------------------------------- the ledger

/// What the owner's claims allow.
#[derive(Debug, PartialEq, Eq)]
pub enum Plan {
    /// No unreleased, unretained claim: nothing to run.
    Nothing,
    /// The claims `end` would delete, all proven the owner's alone.
    Clean(Vec<String>),
}

/// Judge the ledger (one JSON object a line, the tool's format) for `owner`, the tool's own state rules mirrored: a
/// claim opens a path, a release closes it, a retain keeps it. Refused, with the reason, on any unreadable line, an
/// automatic or non-plain claim of the owner, a path the owner shares with anyone, an unknown operation of the owner
/// or a `run` wrapper of the owner that began and never ended.
pub fn plan(ledger: &str, owner: &str) -> std::result::Result<Plan, String> {
    let mut owners: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    // path -> (released, retained), the owner's paths only.
    let mut mine: BTreeMap<String, (bool, bool)> = BTreeMap::new();
    let mut open_run = false;
    for (n, line) in ledger.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let r: Value = serde_json::from_str(line).map_err(|_| format!("ledger line {} unreadable", n + 1))?;
        let op = r["op"].as_str().ok_or_else(|| format!("ledger line {} has no operation", n + 1))?;
        let who = r.get("owner").map(|o| o.as_str().map(str::to_owned).unwrap_or_else(|| o.to_string()));
        let ours = who.as_deref() == Some(owner);
        if let Some(path) = r.get("path") {
            let path = path.as_str().ok_or_else(|| format!("ledger line {} has a path that is not text", n + 1))?;
            owners.entry(path.to_owned()).or_default().insert(who.clone().unwrap_or_default());
            if !ours {
                continue;
            }
            match op {
                "claim" => {
                    if r.get("auto").is_some_and(|a| a != &Value::Bool(false)) {
                        return Err(format!("{path} was claimed by a watch, not by the task"));
                    }
                    if !plain_build_path(path) {
                        return Err(format!("{path} is not a rebuildable build folder"));
                    }
                    mine.entry(path.to_owned()).or_insert((false, false)).0 = false;
                }
                "release" => mine.entry(path.to_owned()).or_insert((false, false)).0 = true,
                "retain" => mine.entry(path.to_owned()).or_insert((false, false)).1 = true,
                other => return Err(format!("ledger line {} has an unknown operation {other}", n + 1)),
            }
        } else if ours {
            match op {
                "begin" => open_run = r["watch"].as_array().is_some_and(|w| !w.is_empty()),
                "end" => open_run = false,
                other => return Err(format!("ledger line {} has an unknown operation {other}", n + 1)),
            }
        }
    }
    for path in mine.keys() {
        if owners.get(path).is_some_and(|o| o.len() > 1) {
            return Err(format!("{path} is shared with another owner"));
        }
    }
    if open_run {
        return Err("a run wrapper of the task began and never ended".into());
    }
    let open: Vec<String> = mine.into_iter().filter(|(_, (released, retained))| !released && !retained).map(|(p, _)| p).collect();
    Ok(if open.is_empty() { Plan::Nothing } else { Plan::Clean(open) })
}

/// An absolute path written plainly (no `.`, `..`, doubled or trailing slash, no control characters) whose last part
/// is one of `DISPOSABLE`.
pub fn plain_build_path(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    path.starts_with('/')
        && !path.chars().any(char::is_control)
        && parts.len() > 2
        && parts[1..].iter().all(|p| !p.is_empty() && *p != "." && *p != "..")
        && parts.last().is_some_and(|n| DISPOSABLE.contains(n))
}

// ---------------------------------------------------------------- the tool

/// The user's private switch (`CONFIG_FILE`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub tool: PathBuf,
    pub ledger: PathBuf,
    pub python: PathBuf,
    pub sha256: Option<String>,
}
impl Config {
    /// `None` when the file is absent or says `"enabled": false`; an error for anything else unexpected (a link, a file
    /// others may write, an unknown key, a relative path).
    pub fn load(path: &Path) -> Result<Option<Config>> {
        match std::fs::symlink_metadata(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            r => {
                r.with_context(|| format!("{} not read", path.display()))?;
            }
        }
        trusted(path, false).with_context(|| format!("{} not trusted", path.display()))?;
        let v: Value = serde_json::from_slice(&std::fs::read(path)?).with_context(|| format!("{} is not JSON", path.display()))?;
        let o = v.as_object().context("the config is not an object")?;
        if let Some(k) = o.keys().find(|k| !matches!(k.as_str(), "enabled" | "tool" | "ledger" | "python" | "sha256")) {
            bail!("unknown key {k}");
        }
        match o.get("enabled") {
            Some(Value::Bool(true)) => {}
            Some(Value::Bool(false)) | None => return Ok(None),
            Some(_) => bail!("enabled is not true or false"),
        }
        let path_of = |k: &str| -> Result<PathBuf> {
            let p = PathBuf::from(o.get(k).and_then(Value::as_str).with_context(|| format!("{k} missing"))?);
            ensure!(p.is_absolute(), "{k} is not absolute");
            Ok(p)
        };
        let sha256 = match o.get("sha256") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()) => Some(s.to_ascii_lowercase()),
            Some(_) => bail!("sha256 is not a hex digest"),
        };
        let config = Config { tool: path_of("tool")?, ledger: path_of("ledger")?, python: path_of("python")?, sha256 };
        config.check()?;
        Ok(Some(config))
    }
    /// The tool, its ledger and the interpreter are still what the config was trusted for.
    pub fn check(&self) -> Result<()> {
        trusted(&self.tool, false).context("the tool is not trusted")?;
        trusted(&self.ledger, false).context("the ledger is not trusted")?;
        trusted(&self.python, true).context("the interpreter is not trusted")?;
        if let Some(want) = &self.sha256 {
            let got = format!("{:x}", Sha256::digest(std::fs::read(&self.tool)?));
            ensure!(&got == want, "the tool changed since its digest was pinned");
        }
        Ok(())
    }
}

/// A plain file reached by its exact path (no link anywhere on it), owned by this user (or root, when `root_ok`), that
/// neither it nor its folder lets group or others write.
fn trusted(path: &Path, root_ok: bool) -> Result<()> {
    ensure!(path.is_absolute(), "not absolute");
    ensure!(std::fs::canonicalize(path)?.as_path() == path, "reached through a link or a relative part");
    // SAFETY: geteuid has no preconditions and cannot fail.
    let me = unsafe { libc::geteuid() };
    let owned = |uid: u32| uid == me || (root_ok && uid == 0);
    let file = std::fs::symlink_metadata(path)?;
    ensure!(file.file_type().is_file(), "not a plain file");
    ensure!(owned(file.uid()), "owned by someone else");
    ensure!(file.mode() & 0o022 == 0, "others may write it");
    let dir = std::fs::metadata(path.parent().context("no folder")?)?;
    ensure!(owned(dir.uid()), "its folder is owned by someone else");
    ensure!(dir.mode() & 0o022 == 0, "others may write its folder");
    Ok(())
}

/// The ledger's text and digest, at most `LEDGER_MAX_BYTES`.
fn read_ledger(path: &Path) -> std::result::Result<(String, String), String> {
    let mut bytes = vec![];
    std::fs::File::open(path)
        .and_then(|f| f.take(LEDGER_MAX_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("ledger not read: {e}"))?;
    if bytes.len() as u64 > LEDGER_MAX_BYTES {
        return Err("the ledger is too large to judge".into());
    }
    let digest = format!("{:x}", Sha256::digest(&bytes));
    Ok((String::from_utf8(bytes).map_err(|_| "the ledger is not text".to_owned())?, digest))
}

/// Runs the tool; tests give a fake that records the call and runs nothing.
pub trait Runner: Send + Sync {
    /// `program` with `args`, only `env` in its environment, from `/`: the exit code (none when killed) and the output.
    fn run(&self, program: &Path, args: &[OsString], env: &[(&str, OsString)], timeout: Duration) -> Result<(Option<i32>, String)>;
}
/// The real process.
pub struct Process;
impl Runner for Process {
    fn run(&self, program: &Path, args: &[OsString], env: &[(&str, OsString)], timeout: Duration) -> Result<(Option<i32>, String)> {
        let mut cmd = Command::new(program);
        cmd.args(args).env_clear().current_dir("/").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().with_context(|| format!("{} not started", program.display()))?;
        let drain = |pipe: Option<Box<dyn Read + Send>>| {
            std::thread::spawn(move || {
                let mut s = String::new();
                if let Some(mut p) = pipe {
                    let _ = p.read_to_string(&mut s);
                }
                s
            })
        };
        let out = drain(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
        let err = drain(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
        let start = Instant::now();
        let status = loop {
            if let Some(s) = child.try_wait()? {
                break Some(s);
            }
            if start.elapsed() > timeout {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(250));
        };
        let text = format!("{}{}", out.join().unwrap_or_default(), err.join().unwrap_or_default());
        match status {
            Some(s) => Ok((s.code(), text)),
            None => bail!("stopped after {} s", timeout.as_secs()),
        }
    }
}

/// What one settled task's cleanup did.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Not run, and why.
    Refused(String),
    /// The task claimed nothing that is still open.
    Nothing,
    /// The tool ran: its exit code and its measured free-space line.
    Ran { code: Option<i32>, summary: Option<String> },
}

/// The cleanup through the user's ledger tool.
pub struct LedgerCleanup {
    config: Config,
    home: PathBuf,
    runner: Arc<dyn Runner>,
    /// `SETTLE_WAIT`; tests wait none.
    wait: Duration,
}
impl LedgerCleanup {
    pub fn new(config: Config, home: PathBuf, runner: Arc<dyn Runner>) -> Self {
        Self { config, home, runner, wait: SETTLE_WAIT }
    }
    pub fn with_wait(mut self, wait: Duration) -> Self {
        self.wait = wait;
        self
    }
    /// The hook for `Workers::set_output_cleanup`: each settled task on a thread of its own, logged.
    pub fn hook(self: Arc<Self>) -> Hook {
        Arc::new(move |s: Settlement| {
            let me = self.clone();
            let thread = s.thread.clone();
            let spawned = std::thread::Builder::new().name("output-cleanup".into()).spawn(move || {
                let thread = s.thread.clone();
                match me.settle(&s) {
                    Outcome::Refused(why) => eprintln!("t3: output cleanup skipped for finished task {thread}: {why}"),
                    Outcome::Nothing => {}
                    Outcome::Ran { code, summary } => eprintln!(
                        "t3: output cleanup for finished task {thread}: exit {}; {}",
                        code.map_or("none".into(), |c| c.to_string()),
                        summary.as_deref().unwrap_or("no free-space line")
                    ),
                }
            });
            if let Err(e) = spawned {
                eprintln!("t3: output cleanup for finished task {thread} not started: {e}");
            }
        })
    }
    /// Wait for the records to agree, then judge and, when every check passes, run
    /// `<python> -I <tool> --owner=<thread> end --status ok`. Blocking.
    pub fn settle(&self, s: &Settlement) -> Outcome {
        let start = Instant::now();
        loop {
            match (s.still_settled)() {
                Ok(()) => break,
                Err(why) if start.elapsed() >= self.wait => return Outcome::Refused(why),
                Err(_) => std::thread::sleep(SETTLE_POLL),
            }
        }
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        match self.judge(s) {
            Err(why) => Outcome::Refused(why),
            Ok(Plan::Nothing) => Outcome::Nothing,
            Ok(Plan::Clean(_)) => {
                let args: Vec<OsString> = vec![
                    "-I".into(),
                    self.config.tool.clone().into_os_string(),
                    format!("--owner={}", s.thread).into(),
                    "end".into(),
                    "--status".into(),
                    "ok".into(),
                ];
                let env = [
                    ("HOME", self.home.clone().into_os_string()),
                    ("PATH", OsString::from(SAFE_PATH)),
                    ("LANG", OsString::from("en_US.UTF-8")),
                    ("VAULT_BUILD_OUTPUTS_LEDGER", self.config.ledger.clone().into_os_string()),
                ];
                match self.runner.run(&self.config.python, &args, &env, RUN_TIMEOUT) {
                    Ok((code, text)) => Outcome::Ran {
                        code,
                        summary: text.lines().rev().find(|l| l.starts_with("build outputs: free before")).map(str::to_owned),
                    },
                    Err(e) => Outcome::Refused(format!("the tool failed: {e:#}")),
                }
            }
        }
    }
    fn judge(&self, s: &Settlement) -> std::result::Result<Plan, String> {
        if !plain_task_id(&s.thread) {
            return Err("its id is not a plain task id".into());
        }
        (s.still_settled)()?;
        self.config.check().map_err(|e| format!("{e:#}"))?;
        let (text, digest) = read_ledger(&self.config.ledger)?;
        let paths = match plan(&text, &s.thread)? {
            Plan::Nothing => return Ok(Plan::Nothing),
            Plan::Clean(paths) => paths,
        };
        if let Some(p) = paths.iter().find(|p| std::fs::symlink_metadata(p).is_ok_and(|m| !m.file_type().is_dir())) {
            return Err(format!("{p} is not a folder"));
        }
        // A last look: still settled, the tool unchanged and the ledger as judged.
        (s.still_settled)()?;
        self.config.check().map_err(|e| format!("{e:#}"))?;
        if read_ledger(&self.config.ledger)?.1 != digest {
            return Err("the ledger changed while it was judged".into());
        }
        Ok(Plan::Clean(paths))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::Client;
    use rusqlite::params;
    use std::os::unix::fs::PermissionsExt;

    const OWNER: &str = "mcp:0b0e6b3c-7d1a-4c55-9a51-2f7c1d9e8a01";
    const OTHER: &str = "mcp:5f1c2d3e-4b5a-4c6d-8e7f-90a1b2c3d4e5";

    fn line(v: Value) -> String {
        format!("{v}\n")
    }
    fn claim(owner: &str, path: &str) -> String {
        line(serde_json::json!({"op":"claim","owner":owner,"path":path,"pid":1,"boot":"b","time":1.0}))
    }

    #[test]
    fn only_explicit_claims_of_the_owner_alone_are_cleaned() {
        let t = "/Users/u/.t3/worktrees/X/a/target";
        assert_eq!(plan("", OWNER), Ok(Plan::Nothing));
        assert_eq!(plan(&claim(OWNER, t), OWNER), Ok(Plan::Clean(vec![t.into()])));
        assert_eq!(plan(&claim(OTHER, t), OWNER), Ok(Plan::Nothing), "another task's claim is not ours");
        let released = claim(OWNER, t) + &line(serde_json::json!({"op":"release","owner":OWNER,"path":t,"status":"ok"}));
        assert_eq!(plan(&released, OWNER), Ok(Plan::Nothing));
        assert_eq!(plan(&(released.clone() + &claim(OWNER, t)), OWNER), Ok(Plan::Clean(vec![t.into()])), "claimed again");
        let retained = claim(OWNER, t) + &line(serde_json::json!({"op":"retain","owner":OWNER,"path":t,"reason":"cache"}));
        assert_eq!(plan(&retained, OWNER), Ok(Plan::Nothing));
        let ended = line(serde_json::json!({"op":"begin","owner":OWNER,"pid":1,"boot":"b","watch":["/w"]})) + &claim(OWNER, t)
            + &line(serde_json::json!({"op":"end","owner":OWNER,"status":"ok"}));
        assert_eq!(plan(&ended, OWNER), Ok(Plan::Clean(vec![t.into()])), "a run wrapper that ended");
        // Another owner's oddities are not ours to judge.
        let theirs = line(serde_json::json!({"op":"claim","owner":OTHER,"path":"/x/dist","auto":true})) + &claim(OWNER, t);
        assert_eq!(plan(&theirs, OWNER), Ok(Plan::Clean(vec![t.into()])));
    }

    #[test]
    fn any_doubt_about_a_claim_refuses_the_whole_cleanup() {
        let t = "/Users/u/.t3/worktrees/X/a/target";
        let refused = |ledger: String| assert!(plan(&ledger, OWNER).is_err(), "{ledger}");
        refused(claim(OWNER, t) + "not json\n");
        refused(claim(OWNER, t) + &line(serde_json::json!({"owner":OWNER})));
        refused(claim(OWNER, t) + &claim(OTHER, t));
        refused(claim(OTHER, t) + &claim(OWNER, t));
        refused(claim(OWNER, t) + &line(serde_json::json!({"op":"release","owner":"scan","path":t,"status":"abandoned"})));
        refused(line(serde_json::json!({"op":"claim","owner":OWNER,"path":t,"auto":true})));
        refused(claim(OWNER, t) + &line(serde_json::json!({"op":"begin","owner":OWNER,"pid":1,"watch":["/w"]})));
        refused(claim(OWNER, t) + &line(serde_json::json!({"op":"forget","owner":OWNER})));
        for bad in ["/Users/u/X/dist", "/Users/u/X/build", "/Users/u/X/.venv", "/Users/u/X/src", "target", "/target",
                    "/Users/u/X/../target", "/Users/u/X/./target", "/Users/u//X/target", "/Users/u/X/target/", "/Users/u/X\n/target"] {
            assert!(!plain_build_path(bad), "{bad:?}");
            refused(claim(OWNER, bad));
        }
        for good in ["/Users/u/X/target", "/Users/u/X/.build", "/Users/u/X/DerivedData", "/Users/u/X/web/node_modules"] {
            assert!(plain_build_path(good), "{good}");
        }
    }

    #[test]
    fn only_plain_task_ids_are_owners() {
        assert!(plain_task_id(OWNER));
        for bad in ["", "mcp:", "--owner=x", "-mcp:0b0e6b3c-7d1a-4c55-9a51-2f7c1d9e8a01", "mcp:0B0E6B3C-7D1A-4C55-9A51-2F7C1D9E8A01",
                    "mcp:0b0e6b3c7d1a4c559a512f7c1d9e8a01", "thread:delegated-task:command%3Amcp%3Ax", "mcp:0b0e6b3c-7d1a-4c55-9a51-2f7c1d9e8a01 "] {
            assert!(!plain_task_id(bad), "{bad:?}");
        }
    }

    /// A tool, ledger and interpreter in a private temp folder; the interpreter is never run (the fake runner).
    struct Setup {
        dir: tempfile::TempDir,
        config: Config,
    }
    fn setup(ledger: &str) -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let file = |name: &str, text: &str| {
            let p = root.join(name);
            std::fs::write(&p, text).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
            p
        };
        let config = Config { tool: file("tool.py", "raise SystemExit('never run')\n"), ledger: file("ledger.jsonl", ledger), python: file("python3", ""), sha256: None };
        Setup { dir, config }
    }
    #[derive(Default)]
    struct Fake {
        calls: Mutex<Vec<(PathBuf, Vec<OsString>, Vec<(String, OsString)>)>>,
    }
    impl Runner for Fake {
        fn run(&self, program: &Path, args: &[OsString], env: &[(&str, OsString)], _: Duration) -> Result<(Option<i32>, String)> {
            self.calls.lock().unwrap().push((program.to_owned(), args.to_vec(), env.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect()));
            Ok((Some(0), "  0.10 GB  DELETED      /x/target\nbuild outputs: free before 1.0 GB, after 1.1 GB; freed (measured free-space delta): 0.10 GB\n".into()))
        }
    }
    fn settlement(thread: &str, still: std::result::Result<(), String>) -> Settlement {
        Settlement { thread: thread.into(), run: "r1".into(), still_settled: Arc::new(move || still.clone()) }
    }

    #[test]
    fn the_tool_runs_isolated_with_the_owner_before_end() {
        let target = tempfile::tempdir().unwrap();
        let t = std::fs::canonicalize(target.path()).unwrap().join("target");
        std::fs::create_dir(&t).unwrap();
        let s = setup(&claim(OWNER, t.to_str().unwrap()));
        let fake = Arc::new(Fake::default());
        let cleanup = LedgerCleanup::new(s.config.clone(), PathBuf::from("/Users/u"), fake.clone()).with_wait(Duration::ZERO);
        let out = cleanup.settle(&settlement(OWNER, Ok(())));
        assert_eq!(out, Outcome::Ran { code: Some(0), summary: Some("build outputs: free before 1.0 GB, after 1.1 GB; freed (measured free-space delta): 0.10 GB".into()) });
        let calls = fake.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        let (program, args, env) = &calls[0];
        assert_eq!(program, &s.config.python);
        let args: Vec<&str> = args.iter().map(|a| a.to_str().unwrap()).collect();
        let owner = format!("--owner={OWNER}");
        assert_eq!(args, ["-I", s.config.tool.to_str().unwrap(), owner.as_str(), "end", "--status", "ok"]);
        let env: BTreeMap<&str, &str> = env.iter().map(|(k, v)| (k.as_str(), v.to_str().unwrap())).collect();
        assert_eq!(env.get("VAULT_BUILD_OUTPUTS_LEDGER"), s.config.ledger.to_str().as_ref());
        assert_eq!(env.get("PATH"), Some(&SAFE_PATH));
        assert!(!env.contains_key("BUILD_OUTPUTS_OWNER") && !env.contains_key("T3CODE_THREAD_ID"), "the owner is only the flag");
        drop(s.dir);
    }

    #[test]
    fn nothing_runs_when_anything_is_unproven() {
        let target = tempfile::tempdir().unwrap();
        let t = std::fs::canonicalize(target.path()).unwrap().join("target");
        std::fs::create_dir(&t).unwrap();
        let ours = claim(OWNER, t.to_str().unwrap());
        let refused = |ledger: &str, thread: &str, still: std::result::Result<(), String>, tweak: &dyn Fn(&mut Config)| {
            let mut s = setup(ledger);
            tweak(&mut s.config);
            let fake = Arc::new(Fake::default());
            let out = LedgerCleanup::new(s.config.clone(), PathBuf::from("/Users/u"), fake.clone()).with_wait(Duration::ZERO).settle(&settlement(thread, still));
            assert!(fake.calls.lock().unwrap().is_empty(), "{out:?}");
            out
        };
        let keep = |_: &mut Config| {};
        assert!(matches!(refused(&ours, OWNER, Err("a later turn started".into()), &keep), Outcome::Refused(w) if w == "a later turn started"));
        assert!(matches!(refused(&ours, "thread:delegated-task:x", Ok(()), &keep), Outcome::Refused(_)));
        assert!(matches!(refused(&(ours.clone() + &claim(OTHER, t.to_str().unwrap())), OWNER, Ok(()), &keep), Outcome::Refused(_)));
        assert_eq!(refused(&claim(OTHER, t.to_str().unwrap()), OWNER, Ok(()), &keep), Outcome::Nothing);
        assert!(matches!(refused(&ours, OWNER, Ok(()), &|c| c.sha256 = Some("0".repeat(64))), Outcome::Refused(_)), "a pinned digest that differs");
        assert!(matches!(refused(&ours, OWNER, Ok(()), &|c| { std::fs::set_permissions(&c.tool, std::fs::Permissions::from_mode(0o666)).unwrap(); }), Outcome::Refused(_)));
        assert!(matches!(refused(&ours, OWNER, Ok(()), &|c| {
            let link = c.tool.with_file_name("link.py");
            std::os::unix::fs::symlink(&c.tool, &link).unwrap();
            c.tool = link;
        }), Outcome::Refused(_)), "a link to the tool");
        assert!(matches!(refused(&ours, OWNER, Ok(()), &|c| c.ledger = c.ledger.with_file_name("missing.jsonl")), Outcome::Refused(_)));
        // A claimed path that is now a link is never handed to the tool.
        let linked = target.path().join("node_modules");
        std::os::unix::fs::symlink("/", &linked).unwrap();
        let linked = std::fs::canonicalize(target.path()).unwrap().join("node_modules");
        assert!(matches!(refused(&claim(OWNER, linked.to_str().unwrap()), OWNER, Ok(()), &keep), Outcome::Refused(_)));
    }

    #[test]
    fn the_private_config_is_off_unless_it_says_on() {
        let s = setup("");
        let dir = s.config.tool.parent().unwrap().to_owned();
        let path = dir.join("output-cleanup.json");
        assert_eq!(Config::load(&path).unwrap(), None, "absent");
        let write = |v: Value| {
            std::fs::write(&path, v.to_string()).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        };
        let on = serde_json::json!({"enabled":true,"tool":s.config.tool,"ledger":s.config.ledger,"python":s.config.python});
        write(on.clone());
        assert_eq!(Config::load(&path).unwrap(), Some(s.config.clone()));
        let mut off = on.clone();
        off["enabled"] = Value::Bool(false);
        write(off);
        assert_eq!(Config::load(&path).unwrap(), None);
        let mut extra = on.clone();
        extra["script"] = Value::String("/tmp/x.py".into());
        write(extra);
        assert!(Config::load(&path).is_err(), "an unknown key");
        let mut relative = on.clone();
        relative["tool"] = Value::String("tool.py".into());
        write(relative);
        assert!(Config::load(&path).is_err());
        write(on);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
        assert!(Config::load(&path).is_err(), "a config others may write");
    }

    struct NoCredential;
    impl crate::client::CredentialStore for NoCredential {
        fn load(&self) -> Result<Option<crate::client::Credential>> { panic!() }
        fn save(&self, _: &crate::client::Credential) -> Result<()> { panic!() }
    }

    /// The hook hears only of Heimdall's own tasks on proven providers; what it is handed says whether they are
    /// settled for good, by Heimdall's records. The fake hook runs nothing.
    #[test]
    fn a_settled_task_is_judged_by_heimdalls_own_records() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let client = Arc::new(Client::new(tmp.path().join("runtime.json"), Arc::new(NoCredential))?);
        let workers = Workers::open(&tmp.path().join("workers.db"), client, Arc::new(Actions::open(&tmp.path().join("actions.db"))?))?;
        let heard: Arc<Mutex<Vec<Settlement>>> = Default::default();
        let h = heard.clone();
        let heard_now = || {
            let n = heard.lock().unwrap().len();
            workers.settled_for_cleanup(OWNER, Some("r1"));
            heard.lock().unwrap().len() > n
        };
        assert!(!heard_now(), "off by default");
        workers.set_output_cleanup(Some(Arc::new(move |s: Settlement| h.lock().unwrap().push(s))));
        assert!(!heard_now(), "not one of Heimdall's tasks");
        let notice = format!("terminal:{OWNER}:r1:completed");
        let outbox = Connection::open(tmp.path().join("actions.db"))?;
        {
            let db = workers.db.lock().unwrap();
            db.execute(
                "INSERT INTO workers(thread,run,status,provider,family,model,project,path,archived,kind) VALUES(?1,'r1','completed','codex','codex','m','p','/p',1,'task')",
                [OWNER],
            )?;
            db.execute("INSERT INTO notices VALUES(?1,?2,'r1','terminal')", params![notice, OWNER])?;
        }
        assert!(heard_now());
        let s = heard.lock().unwrap().last().cloned().unwrap();
        assert_eq!((s.thread.as_str(), s.run.as_str()), (OWNER, "r1"));
        assert_eq!((s.still_settled)(), Err("its final notice is not delivered".to_owned()), "recorded, not delivered");
        outbox.execute("INSERT INTO outbox(id,text,delivered,epoch) VALUES(?1,'x',1,0)", [&notice])?;
        assert_eq!((s.still_settled)(), Ok(()));
        // Not heard at all: another provider, a watch, a crewmate-free but unproven id.
        for (sql, undo) in [
            ("UPDATE workers SET provider='antigravity' WHERE thread=?1", "UPDATE workers SET provider='codex' WHERE thread=?1"),
            ("UPDATE workers SET kind='watch' WHERE thread=?1", "UPDATE workers SET kind='task' WHERE thread=?1"),
        ] {
            workers.db.lock().unwrap().execute(sql, [OWNER])?;
            assert!(!heard_now(), "{sql}");
            assert!((s.still_settled)().is_err(), "{sql}");
            workers.db.lock().unwrap().execute(undo, [OWNER])?;
        }
        workers.db.lock().unwrap().execute("INSERT INTO watcher_outlived VALUES(?1,'r1','line')", [OWNER])?;
        assert!(!heard_now(), "a watcher outlived it when it closed");
        workers.db.lock().unwrap().execute("DELETE FROM watcher_outlived WHERE thread=?1", [OWNER])?;
        // Each thing still waiting, and a later turn, takes it back until it is gone.
        let with = |sql: &str, undo: &str| -> Result<()> {
            workers.db.lock().unwrap().execute(sql, [OWNER])?;
            assert!((s.still_settled)().is_err(), "{sql}");
            workers.db.lock().unwrap().execute(undo, [OWNER])?;
            assert_eq!((s.still_settled)(), Ok(()), "{undo}");
            Ok(())
        };
        with("INSERT INTO pending_finals VALUES(?1,'r1','completed')", "DELETE FROM pending_finals WHERE thread=?1")?;
        with("INSERT INTO approval_waits(thread,run,ms) VALUES(?1,'r1',0)", "DELETE FROM approval_waits WHERE thread=?1")?;
        with("INSERT INTO job_holds VALUES(?1,'pause',0)", "DELETE FROM job_holds WHERE thread=?1")?;
        with("INSERT INTO children(thread,id,kind,label,since_ms) VALUES(?1,'b1','command','cargo build',0)", "DELETE FROM children WHERE thread=?1")?;
        with("INSERT INTO watcher_outlived VALUES(?1,'r1','line')", "DELETE FROM watcher_outlived WHERE thread=?1")?;
        with("INSERT INTO supervised(thread,run,id,name,output,since_ms) VALUES(?1,'r1','b1','job','/o',0)", "DELETE FROM supervised WHERE thread=?1")?;
        with("INSERT INTO phone_turns VALUES('q1','j',?1,'r1','t','n',0,'pending',NULL,NULL)", "DELETE FROM phone_turns WHERE thread=?1")?;
        with("UPDATE workers SET run='r2' WHERE thread=?1", "UPDATE workers SET run='r1' WHERE thread=?1")?;
        with("UPDATE workers SET archived=0 WHERE thread=?1", "UPDATE workers SET archived=1 WHERE thread=?1")?;
        with("UPDATE workers SET status='failed' WHERE thread=?1", "UPDATE workers SET status='completed' WHERE thread=?1")?;
        outbox.execute("INSERT INTO outbox(id,text,delivered,epoch) VALUES('approval:x','x',0,0)", [])?;
        with("INSERT INTO notices VALUES('approval:x',?1,'r0','approval')", "DELETE FROM notices WHERE id='approval:x' AND thread=?1")?;
        // A waiting notice whose resend went out is delivered.
        outbox.execute("INSERT INTO outbox(id,text,delivered,epoch) VALUES('approval:x:again','x',1,0)", [])?;
        workers.db.lock().unwrap().execute("INSERT INTO notices VALUES('approval:x',?1,'r0','approval')", [OWNER])?;
        assert_eq!((s.still_settled)(), Ok(()));
        workers.set_output_cleanup(None);
        assert!(!heard_now(), "off again");
        Ok(())
    }
}
