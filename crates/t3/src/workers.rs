//! Heimdall's tasks: T3 threads it started (`delegate_task`, or a launch or fork through `t3_call`) and runs of other
//! threads it sent a message into (`t3_thread_send`, a watched run). Each has an event-backed wait while it works and
//! a scan on every 30-second pass; when it is done, one notice brings its reply in full.
//!
//! "Done" is T3's own `task_status` rule (orchestration-v2 `delegatedTaskProgress`): a finished turn whose sub-agents
//! or background commands still run is `waiting_for_children`, not a result (bug note 18-32-31: a benchmark worker
//! woke Heimdall twice with "I'll pick this up when they report"). Outside clients cannot read T3's projection, so the
//! scan follows the same facts in the thread's activity: sub-agent items still open, and "Command running in
//! background" items without their "Command … finished" notification. Claude's sub-agents also finish while their
//! parent's turn runs, and T3 then queues a turn of its own to hand them over, starting with a notification (bug note
//! 19-19-06): a turn followed by such a turn, or one during which a background sub-agent closed, is progress, not the
//! result. Progress can carry results ("Two of three back: A…, B…"), so a turn withheld that way rides, reply and all,
//! in the thread's next notice, before the last turn's reply (review 21 Oct). A sub-agent resumed with SendMessage
//! re-opens in place and holds the task again. A failed tool call inside a running task is its own business and wakes
//! nothing (bug note 18-24-56). Heimdall's own stops wake nothing either.
//!
//! Nothing is held for good (review 20 Oct): a turn held for its sub-agents is delivered after `SUBAGENT_HOLD_MS`,
//! one held for background work after `BACKGROUND_HOLD_MS`, each naming what it still waits on. Once such a notice
//! has named every background command still running, later turns waiting only on them are progress again (bug note
//! 22-19-38), up to `SUBAGENT_HOLD_MS` after that notice. A sub-agent thread's question or approval is reported as
//! its task's (`subagent_requests`). A watched run that was queued is followed by its own run id: the turn it waited
//! behind ending is not its reply.
use super::client::Client;
use agent::{
    actions::Actions,
    delivery::{DeliveryGate, DeliveryPermit},
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
/// What a task's finished turn means for its sign-in episode (`Workers::auth_episode`).
enum AuthStep {
    None,
    Retry,
    Report(String),
}
/// What a task's turn that failed on a usage limit means (`Workers::failover_step`, bug note 2026-11-06T12-26-36).
enum FailStep {
    None,
    Move,
    Report(String),
}
/// The accounts' quota for the failover (`Workers::set_accounts`): `true` when the caller may wait for a fresh reading.
/// `Err(ACCOUNTS_OFF)`: the user turned the failover off; any other `Err`: no reading, said in the notice.
pub type AccountsHook = Arc<dyn Fn(bool) -> std::result::Result<Vec<agent::accounts::AccountQuota>, String> + Send + Sync>;
/// The accounts hook's answer when the failover is turned off.
pub const ACCOUNTS_OFF: &str = "off";
/// Outbox id prefix of the failover's quiet notice: context for the agent, never a wake (`agent::notice`).
pub const FAILOVER_NOTICE: &str = "t3-failover:";
/// What a finished run leaves for its notice.
#[derive(Default)]
pub(super) struct Final {
    title: Option<String>,
    reply: Option<String>,
    /// Withheld earlier turns whose replies `reply` now carries (or that had none): no longer withheld.
    carried: Vec<String>,
    /// This run's own last reply, without the earlier turns `reply` carries.
    own: Option<String>,
    /// The carried turns' replies, oldest first (a crewmate's interim turns: `Crew::on_result`).
    earlier: Vec<String>,
    /// Bug note 2026-11-14T17-22-39: the run's (asked, served) model from `recentRuns` (`agent::downgrade::served_of`).
    models: Option<(String, String)>,
}
// --- Steers from Heimdall (bug note 2026-11-08T06-13-58) ---
/// What every message Heimdall sends a thread (`t3_thread_send`: a steer, a follow-up, `GO INSTALL`) starts with: one
/// mark for its own tasks, one for the user's other threads. Tasks ignored unmarked steers as injected text (8 Nov
/// 06:13); the task rules (`prompt/worker.md`, "Messages from Heimdall") say this mark is their orchestrator speaking.
/// Both name the user as Personalise sets it (`agent::identity::user`: the configured name, "the user" while none is
/// chosen; 14 Nov: never a hard-coded name). The deny list's GO INSTALL check reads only the `[From Heimdall` prefix.
pub fn steer_mark() -> String {
    format!("[From Heimdall, the orchestrator that started this task, speaking for {}]", agent::identity::user())
}
pub fn message_mark() -> String {
    format!("[From Heimdall, {}'s voice assistant]", agent::identity::user())
}
/// The length of a mark of `from_heimdall` at the start of `start`, whichever name it was written with.
fn mark_len(start: &str) -> Option<usize> {
    start.strip_prefix("[From Heimdall, ")?;
    let end = start.find(']')? + 1;
    let mark = &start[..end];
    (mark.contains("orchestrator that started this task, speaking for ") || mark.ends_with("'s voice assistant]")).then_some(end)
}
/// `message` with its mark in front (`STEER_MARK` into a task, else `MESSAGE_MARK`), once: a replayed or rejoined send
/// keeps one mark. An empty message stays empty.
/// Lane S (proposal 10): said after the first job island note of a session.
pub const ISLAND_HINT: &str = " Add details with islands_put on that id.";
// ---- relay envelope (bug note 2026-11-21T20-25-31) ---- A self-closed task's notice no longer ends with "It closes
// itself now (archived once nothing of it runs), so no task_cancel; a message to it reopens it." (13 of 230 relay
// messages on 21 Nov): the prompt says it once (prompt/heimdall.md, "## T3 Code is your orchestrator"), and a task
// that stays open says why (`text::still`, `text::waits_on_delegated`, `text::waits_open`). ---- end relay envelope ----
pub fn from_heimdall(message: &str, task: bool) -> String {
    let start = message.trim_start();
    if start.is_empty() || mark_len(start).is_some() { return message.to_owned(); }
    format!("{} {message}", if task { steer_mark() } else { message_mark() })
}
/// `message` without the mark `from_heimdall` put in front.
pub fn unmarked(message: &str) -> &str {
    let start = message.trim_start();
    mark_len(start).map(|n| &start[n..]).map_or(message, |rest| rest.strip_prefix(' ').unwrap_or(rest))
}
// --- end steers from Heimdall ---

#[derive(Clone)]
pub struct Worker {
    pub thread: String,
    pub run: Option<String>,
    pub status: String,
}
pub struct Workers {
    pub client: Arc<Client>,
    pub(super) db: Mutex<Connection>,
    pub actions: Arc<Actions>,
    pub(super) changed: tokio::sync::Notify,
    /// Whether this process has completed an observer pass (observer.rs: the first pass is a silent baseline).
    pub(super) started: std::sync::atomic::AtomicBool,
    pub(super) connection: Mutex<super::observer::ConnectionState>,
    /// `CLEAR_GRACE_MS`, `BACKGROUND_HOLD_MS` and `SUBAGENT_HOLD_MS`; lab and test runs shorten them
    /// (`set_hold_timing`, `set_subagent_hold`).
    hold: Mutex<(u64, u64, u64)>,
    /// `TRAIL_MS`; tests shorten it (`set_trail`).
    trail: Mutex<u64>,
    /// `MIN_RUN_MS`; tests shorten it (`set_min_run`).
    min_run: Mutex<i64>,
    /// The store's path: the restart notice is once per app process and store (`announce_restart`).
    path: std::path::PathBuf,
    /// One pass at a time: the watcher's passes and wait completions, and `heartbeat` from an app tick.
    pass: tokio::sync::Mutex<()>,
    /// The audit's outbox drain is failing: logged once until it succeeds again (`audit`).
    audit_drain_failing: std::sync::atomic::AtomicBool,
    /// Floating islands (night 1022): counts finished passes, so thread-bound islands re-read their threads after
    /// each one (`passes`; crates/app/src/islands/binding.rs).
    passes: tokio::sync::watch::Sender<u64>,
    /// Called with (thread, title, brief) for every task Heimdall starts (`delegate_task`, a launch or fork through
    /// `t3_call`), before the call returns: the app gives each one a bound job island (night 1023). What it returns
    /// is added to `delegate_task`'s answer.
    task_hook: Mutex<Option<TaskHook>>,
    /// Bug note 2026-11-13T12-27-46: called with the thread once a task's final notice reached Heimdall (`on_result_delivered`).
    result_hook: Mutex<Option<ResultHook>>,
    /// The default system prompt for tasks (docs/skills.md, `agent::harness::WORKER_PROMPT`): put above every
    /// `delegate_task` brief, so the rules every brief carries never depend on Heimdall writing them.
    brief_preamble: Mutex<Option<String>>,
    /// Review 1111: rules put under the preamble for a task whose folder is outside the Work (no Work CLAUDE.md there).
    outside_vault: Mutex<Option<(String, PathBuf)>>,
    /// A task's project folder when `delegate_task` names none: Heimdall's home folder (`set_default_folder`).
    default_folder: Mutex<Option<PathBuf>>,
    /// `AUTH_RETRY_MS`; tests shorten it (`set_auth_retry`).
    auth_retry: Mutex<u64>,
    /// `AUTH_COOLDOWN_MS`; tests shorten it (`set_auth_cooldown`).
    auth_cooldown_ms: Mutex<u64>,
    /// Bug note 2026-11-06T12-26-36: the Claude accounts' quota for the failover (`set_accounts`); none: no failover.
    accounts: Mutex<Option<AccountsHook>>,
    /// Lane S (proposal 10): the result tails already said once in this process (`once`).
    told: Mutex<std::collections::HashSet<&'static str>>,
    /// Lane S (proposal 1): finished tasks close themselves (`closes_itself`); tests about other rules turn it off.
    self_close: Mutex<bool>,
    /// Crewmates (crew.rs): the crew layer, once the app attached it (`set_crew`). The crew holds these workers weakly.
    crew: Mutex<Option<Arc<super::crew::Crew>>>,
    /// ---- t3native ---- Where `scan_work` goes on reading each thread the passes do not follow (the relay).
    work_scan: Mutex<std::collections::HashMap<String, i64>>,
    /// night1126 crew-switchover: when each finished run's open sub-agents were last looked up in T3
    /// (`settle_dead_children`, at most once a minute per run).
    settled: Mutex<std::collections::HashMap<String, u64>>,
    /// islands1204: the (thread, run) pairs already logged as held for a live Claude session (`session_live`).
    live_logged: Mutex<std::collections::HashSet<String>>,
}
/// An approval a followed thread waits on (`Workers::approval_wait`): its run, the card's text (the command and
/// Claude's reason) when T3 shows the card, and the `t3-thread://` link that opens the thread in T3.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalWait {
    pub run: String,
    pub text: Option<String>,
    pub link: Option<String>,
}
pub type TaskHook = Arc<dyn Fn(&str, &str, &str) -> Option<String> + Send + Sync>;
/// Called with the thread whose final notice was just delivered (`Workers::on_result_delivered`).
pub type ResultHook = Arc<dyn Fn(&str) + Send + Sync>;
/// Stores whose restart notice this process has sent (`Workers::announce_restart`), with the notice's outbox id (none:
/// nothing was followed).
static ANNOUNCED: Mutex<Vec<(std::path::PathBuf, Option<String>)>> = Mutex::new(Vec::new());
/// Tests: the next `Workers` on the store at `path` behaves as in a new app process (its restart notice goes out
/// again). Other stores are untouched, so tests running in parallel threads do not reset each other.
#[doc(hidden)]
pub fn new_process_for_tests(path: &std::path::Path) {
    ANNOUNCED.lock().unwrap().retain(|(p, _)| p != path);
}
/// A finished turn whose only open work is background commands is reported after this long anyway, naming them:
/// a preview server left running for the user never ends, and its task must not stay silent for good. Short (bug note
/// 16-38-55, 21 Oct): a turn that ends "switch Developer Mode on; the Mac waits for the phone" leaves a background
/// waiter running until the user acts, so a long hold kept the very reply he had to act on for 35 minutes. A build
/// that ends within this long still comes as one notice.
pub const BACKGROUND_HOLD_MS: u64 = 3 * 60 * 1000;
/// How long a background command nothing can check (no output file known) still keeps a cleared task from being
/// archived: archiving stops the thread's Claude session and every process it started (bug note 2026-11-03T23-16-29).
pub const UNCHECKED_HOLD_MS: u64 = 6 * 60 * 60 * 1000;
/// After a watched run's result, the thread stays followed this long for the runs T3 starts by itself (a sub-agent
/// or background command of that work finishing), each reported; reset by each such notice. A run started by a
/// message (the user's own) ends the following at once (bug note 20-22-34: the 19:53 reply came three such runs after
/// the 19:34 one).
pub const TRAIL_MS: u64 = 60 * 60 * 1000;
/// Children all closed, the task still on the same finished turn this long: its result is delivered. T3 starts the
/// turn that reads a child's result within milliseconds of the child closing; this covers a scan that saw the child
/// close before T3 created that turn.
pub const CLEAR_GRACE_MS: u64 = 45_000;
/// A finished turn held back for its sub-agents is delivered after this long anyway, naming the sub-agents it still
/// waits on (review 20 Oct: a stuck sub-agent, or one waiting on a question nobody answers, must never hold a result
/// for good). Counted from when the turn was held; a new turn (T3 reading a child's result) starts it again.
pub const SUBAGENT_HOLD_MS: u64 = 30 * 60 * 1000;
/// Bug note 2026-10-24T23-34-21 (task mcp:14c20ff4): turns of a long-lived task failed at once on "Failed to
/// authenticate: OAuth session expired and could not be refreshed" from 23:34, while other threads worked, and a turn
/// started at 23:40 worked again. A task turn that fails on its provider's sign-in is retried once by itself this long
/// after the failure, instead of reporting the task failed.
pub const AUTH_RETRY_MS: u64 = 5 * 60 * 1000;
/// Bug note 2026-10-24T23-42-04: after such a failure, Heimdall's own sends to that thread wait this long (each would
/// stack behind the same failure; seven piled up on one worker).
pub const AUTH_COOLDOWN_MS: u64 = 10 * 60 * 1000;
/// One automatic retry per sign-in episode: a failure this long after the last one starts a new episode.
const AUTH_EPISODE_MS: u64 = 2 * 60 * 60 * 1000;
/// What the automatic retry says to the task.
pub const AUTH_RETRY_MESSAGE: &str = "Heimdall: your last turn failed on a sign-in error before it could work. Carry on with the task from where you left off.";
/// Activity items per page while following a task, and characters per item (enough to see the background marker
/// after a typical command line).
const ACTIVITY_PAGE: u64 = 50;
const ACTIVITY_CHARS: u64 = 1500;
/// How far into a cut command item its "running in background" line is looked for (`command_text`).
const COMMAND_CHARS: u64 = 16_000;
/// How long a task kept open for its delegated tasks stays unarchived after its thread last changed (bug note
/// 2026-11-12T00-19-55): T3 queues the turn that reads a finished child's result as it writes that result.
const KEPT_QUIET_MS: u64 = 2 * 60 * 1000;
const BACKGROUND_MARK: &str = "Command running in background with ID: ";
/// A Claude Monitor stops by itself after its `timeout_ms`: 5 minutes unless it names one, at most 30 (Claude Code's
/// Monitor tool, 27 Oct). Its stop leaves a timeline item only when it starts a turn, so the deadline ends it too.
const MONITOR_TIMEOUT_MS: (i64, i64) = (5 * 60 * 1000, 30 * 60 * 1000);
/// How long a Monitor item without its task id yet holds the activity cursor before it (it normally has one within a
/// second).
const MONITOR_START_MS: u64 = 2 * 60 * 1000;
impl Workers {
    pub fn open(path: &Path, client: Arc<Client>, actions: Arc<Actions>) -> Result<Self> {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p)?;
        }
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
          CREATE TABLE IF NOT EXISTS retired_payloads(kind TEXT NOT NULL,id TEXT NOT NULL,reference TEXT NOT NULL,PRIMARY KEY(kind,id));
          CREATE TABLE IF NOT EXISTS pending_finals(thread TEXT NOT NULL,run TEXT NOT NULL,status TEXT NOT NULL,PRIMARY KEY(thread,run));
          CREATE TABLE IF NOT EXISTS active_activity(thread TEXT NOT NULL,item TEXT NOT NULL,PRIMARY KEY(thread,item));
          CREATE TABLE IF NOT EXISTS workers(thread TEXT PRIMARY KEY,run TEXT,status TEXT NOT NULL,provider TEXT NOT NULL,family TEXT NOT NULL,model TEXT NOT NULL,project TEXT NOT NULL,path TEXT NOT NULL,archived INTEGER NOT NULL DEFAULT 0,messages_cursor INTEGER,activity_cursor INTEGER);
          CREATE TABLE IF NOT EXISTS operations(id TEXT PRIMARY KEY,kind TEXT NOT NULL,args TEXT NOT NULL,state TEXT NOT NULL,result TEXT);
          CREATE TABLE IF NOT EXISTS notices(id TEXT PRIMARY KEY,thread TEXT NOT NULL,run TEXT,kind TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS questions(thread TEXT NOT NULL,id TEXT NOT NULL,PRIMARY KEY(thread,id));
          CREATE TABLE IF NOT EXISTS cursors(id TEXT PRIMARY KEY,thread TEXT NOT NULL,view TEXT NOT NULL,args TEXT NOT NULL,expires INTEGER NOT NULL);
          CREATE TABLE IF NOT EXISTS final_items(thread TEXT NOT NULL,run TEXT NOT NULL,item TEXT NOT NULL,body TEXT NOT NULL,PRIMARY KEY(thread,run,item));")?;
        // The orchestrator pass-through (t3_call) and the all-threads observer (observer.rs).
        db.execute_batch("CREATE TABLE IF NOT EXISTS owned_threads(thread TEXT PRIMARY KEY);
          CREATE TABLE IF NOT EXISTS quiet(thread TEXT PRIMARY KEY,until_ms INTEGER NOT NULL);
          CREATE TABLE IF NOT EXISTS consumed_confirms(id TEXT PRIMARY KEY);
          CREATE TABLE IF NOT EXISTS observed(thread TEXT PRIMARY KEY,project TEXT NOT NULL,title TEXT NOT NULL,status TEXT NOT NULL,run TEXT,notified TEXT,seen_ms INTEGER NOT NULL);
          CREATE TABLE IF NOT EXISTS observer_meta(key TEXT PRIMARY KEY,value NOT NULL);
          CREATE TABLE IF NOT EXISTS pending_wakes(key TEXT PRIMARY KEY,line TEXT NOT NULL,created_ms INTEGER NOT NULL);
          CREATE TABLE IF NOT EXISTS last_result(thread TEXT PRIMARY KEY,digest TEXT NOT NULL);")?;
        // Night 20 Oct: the sub-agents and background commands a task still waits on, and the finished turn held
        // back meanwhile (T3's waiting_for_children).
        db.execute_batch("CREATE TABLE IF NOT EXISTS children(thread TEXT NOT NULL,id TEXT NOT NULL,kind TEXT NOT NULL,label TEXT NOT NULL,since_ms INTEGER NOT NULL,PRIMARY KEY(thread,id));
          CREATE TABLE IF NOT EXISTS held(thread TEXT PRIMARY KEY,run TEXT NOT NULL,state TEXT NOT NULL,since_ms INTEGER NOT NULL,clear_ms INTEGER);")?;
        // Night 21 Oct (bug note 19-19-06): every sub-agent item a followed thread has had, open or closed (a closed one
        // can be re-opened in place, `recheck_subagents`), and the type of each run's first item (`started_by_message`).
        db.execute_batch("CREATE TABLE IF NOT EXISTS subagents(thread TEXT NOT NULL,item TEXT NOT NULL,label TEXT NOT NULL,position INTEGER,PRIMARY KEY(thread,item));
          CREATE TABLE IF NOT EXISTS run_starts(thread TEXT NOT NULL,run TEXT NOT NULL,kind TEXT NOT NULL,PRIMARY KEY(thread,run));")?;
        // Bug notes 2026-10-24T23-34-21 and 23-42-04: a task whose turn failed on its sign-in (`auth_failed`): the
        // failure's time, when its one automatic retry is due and when it went out; and Heimdall's own messages still
        // queued on a thread (`queued_sends`), which a later send joins instead of stacking another turn.
        db.execute_batch("CREATE TABLE IF NOT EXISTS auth_failures(thread TEXT PRIMARY KEY,run TEXT NOT NULL,failed_ms INTEGER NOT NULL,due_ms INTEGER NOT NULL,retried_ms INTEGER,reason TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS queued_sends(thread TEXT NOT NULL,run TEXT NOT NULL,text TEXT NOT NULL,PRIMARY KEY(thread,run));
          CREATE TABLE IF NOT EXISTS send_modes(op TEXT PRIMARY KEY,mode TEXT NOT NULL);")?;
        // Review 21 Oct: turns that ended without a notice of their own because a later turn superseded them (T3's
        // hand-over turn, a held turn's successor, runs that ended between passes). Their replies ride in the next
        // notice of the thread, in order (`collect_final`), so no result is lost.
        db.execute_batch("CREATE TABLE IF NOT EXISTS withheld(thread TEXT NOT NULL,run TEXT NOT NULL,PRIMARY KEY(thread,run));")?;
        // The withheld turns a result notice carries whose delivery has not been confirmed: retired once it (or its
        // heartbeat resend) is delivered (`retire_carried`), so a resend still carries their replies (review 21 Oct).
        db.execute_batch("CREATE TABLE IF NOT EXISTS carried(notice TEXT NOT NULL,thread TEXT NOT NULL,run TEXT NOT NULL,PRIMARY KEY(notice,run));")?;
        // Bug note 01-28-46: a background command's output file (Claude's "Output is being written to: …"), whose
        // writer tells whether the command still runs (`settle_background`).
        if !db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('children') WHERE name='output')", [], |r| r.get::<_, bool>(0))? {
            db.execute_batch("ALTER TABLE children ADD COLUMN output TEXT")?;
        }
        // Bug note 22-19-38: when a delivered notice last named a background command as still running (`repeat`).
        if !db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('children') WHERE name='noticed_ms')", [], |r| r.get::<_, bool>(0))? {
            db.execute_batch("ALTER TABLE children ADD COLUMN noticed_ms INTEGER")?;
        }
        // Bug notes 2026-10-24T20-06-04 and 2026-10-25T21-22-04: a Claude Monitor is background work too; `until_ms`
        // is when it stops by itself (its `timeout_ms`), set only for monitors.
        if !db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('children') WHERE name='until_ms')", [], |r| r.get::<_, bool>(0))? {
            db.execute_batch("ALTER TABLE children ADD COLUMN until_ms INTEGER")?;
        }
        // When a thread's sub-agent or background command (not a monitor) was last seen closing: a turn T3 starts
        // after Heimdall last heard of the work may be handing that result over, which is news (`closes`). When a
        // notice last named each monitor description (`watch_notices`): the same watch re-armed is not news.
        // ---- night1126 crew-switchover (bug notes 2026-11-24T08-06-35, 09-48-50) ----
        // A sub-agent item's own T3 thread (`childThreadId`), and the sub-agents T3's own record shows ended (failed,
        // paused on a usage limit, archived, gone) while the parent's item still reads "running" (`settle_dead_children`):
        // such an item never closes by itself, so it is not opened again.
        db.execute_batch("CREATE TABLE IF NOT EXISTS child_threads(thread TEXT NOT NULL,id TEXT NOT NULL,child TEXT NOT NULL,PRIMARY KEY(thread,id));
          CREATE TABLE IF NOT EXISTS ended_children(thread TEXT NOT NULL,id TEXT NOT NULL,ms INTEGER NOT NULL DEFAULT 0,PRIMARY KEY(thread,id));")?;
        // ---- end night1126 crew-switchover ----
        db.execute_batch("CREATE TABLE IF NOT EXISTS closes(thread TEXT PRIMARY KEY,ms INTEGER NOT NULL);
          CREATE TABLE IF NOT EXISTS watch_notices(thread TEXT NOT NULL,label TEXT NOT NULL,noticed_ms INTEGER NOT NULL,PRIMARY KEY(thread,label));")?;
        // Bug note 2026-10-30T21-56-20 ("any thread running for Heimdall gets its job island without a separate
        // call"): the runs the task hook already ran for (`run_started`), so a pass never makes a second island for
        // a run, and whether a thread is one of Heimdall's relay threads (`relay_parents`, read once per parent).
        db.execute_batch("CREATE TABLE IF NOT EXISTS islanded(thread TEXT NOT NULL,run TEXT NOT NULL,ms INTEGER NOT NULL,PRIMARY KEY(thread,run));
          CREATE TABLE IF NOT EXISTS relay_parents(thread TEXT PRIMARY KEY,relay INTEGER NOT NULL);")?;
        // ("figure out why they are not closing themself after the islands … have been cleared"):
        // tasks whose job island the user closed, archived by Heimdall itself once finished and reported
        // (`archive_cleared`), never by the agent remembering to.
        db.execute_batch("CREATE TABLE IF NOT EXISTS cleared(thread TEXT PRIMARY KEY,ms INTEGER NOT NULL);")?;
        // Bug note 2026-11-13T18-04-30: the exact thread set each batch archive question was asked for (`archive_batch`).
        db.execute_batch("CREATE TABLE IF NOT EXISTS batch_confirms(key TEXT PRIMARY KEY,ids TEXT NOT NULL,question TEXT NOT NULL,description TEXT NOT NULL,created_ms INTEGER NOT NULL);")?;
        // Bug note 2026-11-12T00-19-55: finished tasks kept open for their delegated tasks (`closes_itself`).
        db.execute_batch("CREATE TABLE IF NOT EXISTS kept_for_children(thread TEXT PRIMARY KEY,ms INTEGER NOT NULL);")?;
        // Bug note 2026-11-04T18-30-26: the approval each followed thread waits on now (`approval_wait`).
        db.execute_batch("CREATE TABLE IF NOT EXISTS approval_waits(thread TEXT PRIMARY KEY,run TEXT NOT NULL,call TEXT,text TEXT,link TEXT,ms INTEGER NOT NULL);")?;
        // Bug note 2026-11-14T09-16-42: what the user was already told about each task (told.rs).
        crate::told::schema(&db)?;
        // Review 5 Nov: the runs Heimdall's own messages started (`sent_run`), so one T3 drops before it starts reads
        // cancelled (`threads::followed_run`).
        db.execute_batch("CREATE TABLE IF NOT EXISTS sent_runs(thread TEXT NOT NULL,run TEXT NOT NULL,ms INTEGER NOT NULL,PRIMARY KEY(thread,run));")?;
        // Bug note 2026-11-06T12-26-36: tasks moved to another Claude account after a usage limit (`failover_step`;
        // `until_ms`: when the account left resets), and the accounts Heimdall saw hit a limit, until they reset.
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS task_failovers(thread TEXT NOT NULL,run TEXT NOT NULL,from_instance TEXT NOT NULL,to_instance TEXT NOT NULL,model TEXT NOT NULL,limit_window TEXT NOT NULL,at_ms INTEGER NOT NULL,until_ms INTEGER NOT NULL,sent_ms INTEGER,PRIMARY KEY(thread,run));
             CREATE TABLE IF NOT EXISTS spent_accounts(instance TEXT PRIMARY KEY,until_ms INTEGER NOT NULL);",
        )?;
        // Bug note 2026-11-18T15-03-35: background commands Claude stopped before they finished (their output file
        // ends "[killed]"), until a notice has said so (`killed_line`, `killed_notice`).
        db.execute_batch("CREATE TABLE IF NOT EXISTS killed(thread TEXT NOT NULL,id TEXT NOT NULL,label TEXT NOT NULL,ms INTEGER NOT NULL,reported INTEGER NOT NULL DEFAULT 0,PRIMARY KEY(thread,id));")?;
        // Review 19 Nov (S1): a kill line in a notice whose first delivery failed waits here until the outbox delivers
        // that notice (`retire_carried`); only then is it marked said, and meanwhile no other notice repeats it.
        db.execute_batch("CREATE TABLE IF NOT EXISTS killed_pending(notice TEXT NOT NULL,thread TEXT NOT NULL,id TEXT NOT NULL,PRIMARY KEY(notice,thread,id));")?;
        // Bug note 2026-12-07T14-32-33 (job islands, "when would it be done"): how long each background command that
        // finished on its own took, by its command's shape (`command_key`), so a job island can say when the same
        // command running now should end (`background_eta`). Killed ones are no measure.
        db.execute_batch("CREATE TABLE IF NOT EXISTS background_runs(key TEXT NOT NULL,ms INTEGER NOT NULL,at_ms INTEGER NOT NULL);
             CREATE INDEX IF NOT EXISTS background_runs_key ON background_runs(key,at_ms);")?;
        let column = |name: &str| -> Result<bool> {
            Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('workers') WHERE name=?)", [name], |r| r.get(0))?)
        };
        // tool-output: the task's title tells tasks apart in task_status and in its finished notice.
        if !column("title")? {
            db.execute_batch("ALTER TABLE workers ADD COLUMN title TEXT")?;
        }
        // 'task': Heimdall started the thread. 'watch': someone else's thread, followed for the run Heimdall sent a
        // message into ("if I have to wake you up and then tell you to read it … that's just stupid").
        if !column("kind")? {
            db.execute_batch("ALTER TABLE workers ADD COLUMN kind TEXT NOT NULL DEFAULT 'task'")?;
        }
        // A watched thread: the run Heimdall's message went into, until that run has ended (a queued send waits
        // behind the thread's current turn, whose ending is not the reply).
        if !column("target_run")? {
            db.execute_batch("ALTER TABLE workers ADD COLUMN target_run TEXT")?;
        }
        // Night 22 Oct (bug note 20-22-34): after a watched run's result, the thread's own follow-up runs (started by
        // T3's notifications: sub-agents or background commands finishing) are still the answer to Heimdall's message.
        // `trail_run`: the last run whose notice went out; `trail_until`: following ends this long after it (ms).
        if !column("trail_until")? {
            db.execute_batch("ALTER TABLE workers ADD COLUMN trail_until INTEGER; ALTER TABLE workers ADD COLUMN trail_run TEXT")?;
        }
        Ok(Self {
            client,
            db: Mutex::new(db),
            actions,
            changed: tokio::sync::Notify::new(),
            started: std::sync::atomic::AtomicBool::new(false),
            connection: Mutex::new(super::observer::ConnectionState::Unknown),
            hold: Mutex::new((CLEAR_GRACE_MS, BACKGROUND_HOLD_MS, SUBAGENT_HOLD_MS)),
            trail: Mutex::new(TRAIL_MS),
            min_run: Mutex::new(MIN_RUN_MS),
            path: path.to_owned(),
            pass: tokio::sync::Mutex::new(()),
            audit_drain_failing: std::sync::atomic::AtomicBool::new(false),
            passes: tokio::sync::watch::channel(0).0,
            task_hook: Mutex::new(None),
            result_hook: Mutex::new(None),
            brief_preamble: Mutex::new(None),
            outside_vault: Mutex::new(None),
            default_folder: Mutex::new(None),
            auth_retry: Mutex::new(AUTH_RETRY_MS),
            auth_cooldown_ms: Mutex::new(AUTH_COOLDOWN_MS),
            accounts: Mutex::new(None),
            told: Mutex::new(Default::default()),
            self_close: Mutex::new(true),
            crew: Mutex::new(None),
            work_scan: Mutex::new(Default::default()),
            settled: Mutex::new(Default::default()),
            live_logged: Mutex::new(Default::default()),
        })
    }
    // ---- crewmates (crew.rs) ----
    /// Attach the crew layer: its tools, its pass after each control-plane pass, and the rules for crew threads (never
    /// self-closed, results recorded, sends only through the crew layer).
    pub fn set_crew(&self, crew: Arc<super::crew::Crew>) {
        *self.crew.lock().unwrap() = Some(crew);
    }
    pub fn crew(&self) -> Option<Arc<super::crew::Crew>> {
        self.crew.lock().unwrap().clone()
    }
    /// The crewmate whose body `thread` is, if any.
    fn crewmate_of(&self, thread: &str) -> Option<String> {
        self.crew().and_then(|c| c.store.crewmate_of(thread).ok().flatten())
    }
    // ---- islands1204 ----
    /// `thread`'s Claude session as T3's provider event log shows it (`session`); None without such a log.
    pub fn session(&self, thread: &str) -> Option<crate::session::Session> {
        self.client.data_dir().and_then(|d| crate::session::read(d, thread))
    }
    /// Whether `thread`'s Claude session is mid-turn or holds background tasks, whatever T3's thread status says
    /// (`session::Session::live`). Such a task is not finished: no result notice, no close, no done island.
    pub fn session_live(&self, thread: &str) -> bool {
        self.session(thread).is_some_and(|s| s.live(crate::now_ms()))
    }
    // ---- end islands1204 ----
    /// The user, 17:13: nothing reaches a crewmate except through Heimdall's crew layer. A call from the agent (or the
    /// relay, the phone) that would send into, stop, archive, reconfigure or answer for a crew thread is refused here
    /// with the crew tool to use; reads stay free.
    fn crew_guard(&self, name: &str, a: &Value) -> Option<String> {
        let read_only = |tool: &str, args: &Value| {
            matches!(tool, "t3_thread_read" | "t3_thread_wait" | "t3_thread_list" | "task_status" | "t3_worktree_status" | "t3_background_wait" | "list_thread_pull_requests")
                || matches!(args["action"].as_str(), Some("list" | "read" | "status"))
        };
        let threads: Vec<String> = match name {
            "t3_thread_send" => a["threadId"].as_str().map(str::to_owned).into_iter().collect(),
            "task_cancel" => a["taskId"].as_str().map(str::to_owned).into_iter().collect(),
            "t3_call" if !read_only(a["tool"].as_str().unwrap_or(""), &a["args"]) => {
                let mut ids: Vec<String> = ["threadId", "targetThreadId"].iter().filter_map(|k| a["args"][*k].as_str().map(str::to_owned)).collect();
                ids.extend(a["threads"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_owned)));
                ids
            }
            _ => vec![],
        };
        // ---- night1126 crew-switchover (bug note 2026-11-24T05-42-14) ----
        // The user, 05:41 on 24 Nov, of T3's sidebar: "this is too many". An idle crew thread (no turn running or starting,
        // as Heimdall follows it) may be archived or settled like any other: crew_tell reopens an archived one when it
        // next has work. A crew thread with a turn under way stays the crew's.
        let tidy = name == "t3_call"
            && a["tool"] == "t3_thread_organize"
            && matches!(a["args"]["action"].as_str().or(a["action"].as_str()), Some("archive" | "settle"));
        let idle = |t: &str| {
            self.task_row(t).ok().flatten().is_some_and(|r| !crate::threads::ACTIVE.contains(&r.1.as_str())) && self.open_work(t).is_ok_and(|w| w.is_empty())
        };
        let threads: Vec<String> = threads.into_iter().filter(|t| !(tidy && idle(t))).collect();
        // ---- end night1126 crew-switchover ----
        let (thread, crewmate) = threads.iter().find_map(|t| self.crewmate_of(t).map(|c| (t.clone(), c)))?;
        Some(format!("CREW_THREAD: {thread} is crewmate {crewmate}'s thread; everything for it goes through the crew: crew_tell to talk to it, crew_change to re-brief, pause or move it, crew_retire to stop it"))
    }
    /// The open sub-agents and background commands of a followed thread (`open_children`), by label.
    pub(crate) fn open_work(&self, thread: &str) -> Result<Vec<String>> {
        let open = self.open_children(thread)?;
        Ok(open.agents.into_iter().chain(open.commands).chain(open.stale).collect())
    }
    /// One of Heimdall's tasks: (run, status, provider, model, archived).
    pub(crate) fn task_row(&self, thread: &str) -> Result<Option<(Option<String>, String, String, String, bool)>> {
        Ok(self
            .db
            .lock()
            .unwrap()
            .query_row("SELECT run,status,provider,model,archived FROM workers WHERE thread=? AND kind='task'", [thread], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get::<_, i64>(4)? != 0)))
            .optional()?)
    }
    /// The finished result of operation `op` (`prepare`/`finish`), if any.
    pub(crate) fn op_result(&self, op: &str) -> Result<Option<Value>> {
        let r: Option<Option<String>> = self.db.lock().unwrap().query_row("SELECT result FROM operations WHERE id=? AND state='complete'", [op], |r| r.get(0)).optional()?;
        Ok(r.flatten().and_then(|s| serde_json::from_str(&s).ok()))
    }
    /// Re-adding (the user, 17:11): an existing T3 thread becomes one of Heimdall's tasks, followed like one it started.
    /// `row` is the thread as `t3_thread_read` shows it.
    pub(crate) fn adopt_thread(&self, row: &Value, path: &str, title: &str) -> Result<()> {
        let thread = row["threadId"].as_str().context("thread id missing")?;
        let provider = row["providerInstanceId"].as_str().unwrap_or("claudeAgent");
        let family = if provider.starts_with("claude") { "claude".to_owned() } else if provider.starts_with("codex") { "codex".to_owned() } else { format!("instance:{provider}") };
        let status = row["status"].as_str().unwrap_or("idle");
        let db = self.db.lock().unwrap();
        db.execute(
            "INSERT INTO workers(thread,run,status,provider,family,model,project,path,title,kind,archived) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,'task',?10)
             ON CONFLICT(thread) DO UPDATE SET kind='task',archived=excluded.archived,title=COALESCE(workers.title,excluded.title)",
            params![thread, row["latestRunId"].as_str(), status, provider, family, row["model"].as_str().unwrap_or(""), row["projectId"].as_str().unwrap_or(""), path, title, row["archived"] == true],
        )?;
        db.execute("INSERT OR IGNORE INTO owned_threads VALUES(?)", [thread])?;
        // A run that already ended before the adoption is not news.
        if let Some(run) = row["latestRunId"].as_str().filter(|_| terminal(status)) {
            db.execute("INSERT OR IGNORE INTO notices VALUES(?1,?2,?3,'adopted')", params![format!("terminal:{thread}:{run}:{status}"), thread, run])?;
        }
        drop(db);
        self.changed.notify_one();
        Ok(())
    }
    /// Bug note 2026-11-22T13-30-45: the tasks Heimdall follows that run on provider instance `instance` (crewmates'
    /// threads left out: the crew moves those). Review 23 Nov: where each runs is T3's own word now (a thread moved in
    /// T3 by hand, or by a move Heimdall did not record, would otherwise be chosen by a stale account), kept for the next
    /// time; the stored account only when T3 cannot be read.
    pub async fn tasks_on(&self, instance: &str) -> Result<Vec<String>> {
        let rows: Vec<(String, String)> = self.db.lock().unwrap()
            .prepare("SELECT thread,provider FROM workers WHERE kind='task' AND archived=0 ORDER BY rowid")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        let mut out = vec![];
        for (thread, stored) in rows {
            if self.crewmate_of(&thread).is_some() { continue; }
            let live = self.client.call("t3_thread_read", json!({"threadId":thread,"limit":1,"maxCharsPerItem":1,"runLimit":1})).await
                .ok().and_then(|r| r["thread"]["providerInstanceId"].as_str().filter(|s| !s.is_empty()).map(str::to_owned));
            let on = match live {
                Some(live) => {
                    if live != stored { self.set_provider(&thread, &live)?; }
                    live
                }
                None => stored,
            };
            if on == instance { out.push(thread); }
        }
        Ok(out)
    }
    /// Review 23 Nov: `thread` runs on `instance` now (a move of the harness engine): the stored account follows.
    pub fn set_provider(&self, thread: &str, instance: &str) -> Result<()> {
        self.db.lock().unwrap().execute("UPDATE workers SET provider=? WHERE thread=?", params![instance, thread])?;
        Ok(())
    }
    /// Review 23 Nov: a task other than `except` whose turn failed on `instance`'s sign-in at or after `since_ms`, its
    /// episode still open (no turn worked since: `auth_episode` ends it).
    pub fn sign_in_failed_on(&self, instance: &str, except: &str, since_ms: u64) -> Result<Option<String>> {
        Ok(self.db.lock().unwrap().query_row(
            "SELECT a.thread FROM auth_failures a JOIN workers w ON w.thread=a.thread WHERE w.provider=? AND a.thread<>? AND a.failed_ms>=? AND w.archived=0 LIMIT 1",
            params![instance, except, since_ms as i64], |r| r.get(0)).optional()?)
    }
    /// A crew thread gone from T3: no longer followed (a scan of a missing thread fails every pass).
    pub(crate) fn forget(&self, thread: &str) -> Result<()> {
        let db = self.db.lock().unwrap();
        db.execute("UPDATE workers SET archived=1 WHERE thread=?", [thread])?;
        db.execute("DELETE FROM held WHERE thread=?", [thread])?;
        db.execute("DELETE FROM children WHERE thread=?", [thread])?;
        Ok(())
    }
    // ---- night1126 crew-switchover: dead children (bug notes 2026-11-24T08-06-35, 08-09-51, 09-48-50) ----
    /// The background work T3 says is still open on `thread` (`pendingBackgroundTasks`: sub-agents with their own
    /// `childThreadId`, commands, monitors; None from a T3 that does not report it), and the thread's status.
    async fn background_tasks(&self, thread: &str) -> Result<(Option<Vec<Value>>, String)> {
        let r = self.client.call("t3_thread_read", json!({"threadId":thread,"limit":1,"maxCharsPerItem":1,"runLimit":1})).await?;
        Ok((r["thread"]["pendingBackgroundTasks"].as_array().cloned(), r["thread"]["status"].as_str().unwrap_or("running").to_owned()))
    }
    /// Sub-agent `id` of `thread` has ended by T3's record: no longer open, and not opened again by its stale item.
    fn end_child(&self, thread: &str, id: &str) -> Result<()> {
        let db = self.db.lock().unwrap();
        db.execute("INSERT OR REPLACE INTO ended_children VALUES(?1,?2,?3)", params![thread, id, crate::now_ms() as i64])?;
        if db.execute("DELETE FROM children WHERE thread=?1 AND id=?2", params![thread, id])? > 0 {
            db.execute("INSERT OR REPLACE INTO closes VALUES(?,?)", params![thread, crate::now_ms() as i64])?;
        }
        Ok(())
    }
    /// The delegated children of `thread` as T3 lists them (sub-agent threads, every project, archived ones left out
    /// by T3's list), newest first.
    async fn child_rows(&self, thread: &str) -> Result<Vec<Value>> {
        let mut rows = vec![];
        let mut cursor = Value::Null;
        for _ in 0..5 {
            let mut args = json!({"allProjects":true,"limit":100,"includeSubagents":true});
            if !cursor.is_null() {
                args["cursor"] = cursor.clone();
            }
            let page = self.client.call("t3_thread_list", args).await?;
            rows.extend(page["threads"].as_array().context("T3 thread list missing")?.iter().filter(|r| r["parentThreadId"] == thread && r["relationshipToParent"] == "subagent").cloned());
            cursor = page["nextCursor"].clone();
            if cursor.is_null() {
                break;
            }
        }
        Ok(rows)
    }
    /// At 08:00 on 24 Nov claude_code_2 hit its weekly limit and every delegated child of crewmate EU4 stopped there
    /// (T3 "pauses" such a turn: its run is failed, with the limit as its error). Their sub-agent items on EU4's own
    /// timeline kept reading "running", so Heimdall counted 22 sub-agents at work for good: `crew_change` account
    /// waited on them for eight minutes, `crew_status` said "waiting on its sub-jobs", and every later turn of EU4 was
    /// held back as one waiting on its sub-agents, so its reports never reached the relay (09:16 to 09:33).
    ///
    /// Each sub-agent of `thread` Heimdall still counts open is looked up by its own thread (the item's `childThreadId`,
    /// else the child of `thread` with its title): one that T3 shows ended (not preparing, queued, starting, running or
    /// waiting), archived or gone counts as ended. One that cannot be found or read stays open, so a provider's own
    /// sub-agent without a thread is never counted dead. Returns the labels counted ended now.
    ///
    /// Bug note 2026-12-03T22-17-41: only positive evidence ends a child. A provider's own sub-agent (a Claude Code
    /// background Agent) has a mirror thread in T3 (`thread:subagent:…`) with no run of its own: it reads "idle", no
    /// `latestRunId`, whether the sub-agent is compiling or long done, so its status says nothing; only archived or gone
    /// ends it here (its item closing or its "Subagent … finished" notification end it in `track`). Nor does a parent
    /// listing no sub-agent among its background tasks end one: T3 leaving an entry out is no word that it stopped.
    /// Before, crewmate "Heimdall app"'s background Agent "Fix two check-only test flakes", compiling for 30+ minutes,
    /// was counted ended every minute from 22:04 (its idle mirror read as dead), the crew woke the crewmate with "the
    /// work you were waiting on has ended", and its item's next update opened it again.
    pub(crate) async fn settle_dead_children(&self, thread: &str) -> Result<Vec<String>> {
        let open: Vec<(String, String, Option<String>, i64)> = self
            .db
            .lock()
            .unwrap()
            .prepare("SELECT c.id,c.label,t.child,c.since_ms FROM children c LEFT JOIN child_threads t ON t.thread=c.thread AND t.id=c.id WHERE c.thread=? AND c.kind='subagent'")?
            .query_map([thread], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)?)))?
            .collect::<rusqlite::Result<_>>()?;
        if open.is_empty() {
            return Ok(vec![]);
        }
        // The parent's own background tasks name each sub-agent's thread (`childThreadId`); T3's list of its children
        // (archived ones left out) is the fallback. A sub-agent missing from both is not ended by that (bug note
        // 2026-12-03T22-17-41): it stays open until its own item or notification closes it, or the hold runs out.
        let pending = self.background_tasks(thread).await?.0.unwrap_or_default();
        let mut listed: Option<Vec<Value>> = None;
        let mut ended = vec![];
        for (id, label, child, since) in open {
            let named = pending.iter().find(|t| t["kind"] == "subagent" && t["description"].as_str().map(str::trim) == Some(label.trim())).and_then(|t| t["childThreadId"].as_str().map(str::to_owned));
            let child = match child.or(named) {
                Some(c) => Some(c),
                None => {
                    if listed.is_none() {
                        listed = Some(self.child_rows(thread).await?);
                    }
                    // Only a child made around or after the item was first seen: an older child of the same title
                    // ("Explore codebase") is another sub-agent's (review of night1126).
                    let fresh = |r: &&Value| r["createdAt"].as_str().and_then(at).is_none_or(|c| c / 1_000_000 >= since - 10 * 60 * 1000);
                    listed.as_ref().and_then(|rows| rows.iter().filter(fresh).find(|r| r["title"].as_str() == Some(label.as_str())).and_then(|r| r["threadId"].as_str().map(str::to_owned)))
                }
            };
            let Some(child) = child else { continue };
            let dead = match self.client.call("t3_thread_read", json!({"threadId":child,"limit":1,"maxCharsPerItem":1,"runLimit":1})).await {
                // A child whose turn ended while its own background work still runs reads its run's state, with T3's
                // "waiting" kept in `t3Status` (`threads::settle_own_work`): alive (review of night1126).
                // A mirror thread with no run of its own (a provider's sub-agent) has no state to read: only archived
                // ends it (bug note 2026-12-03T22-17-41).
                Ok(r) => r["thread"]["archived"] == true || (has_own_run(&r["thread"]) && !crate::threads::ACTIVE.contains(&r["thread"]["status"].as_str().unwrap_or("running")) && r["thread"]["t3Status"] != "waiting"),
                Err(e) => crate::crew::gone(&format!("{e:#}")),
            };
            if !dead {
                continue;
            }
            self.end_child(thread, &id)?;
            ended.push(label);
        }
        if !ended.is_empty() {
            eprintln!("t3: {thread}'s sub-agents ended in T3 (failed, stopped on a limit, archived or gone), no longer waited on: {}", ended.join("; "));
            self.changed.notify_one();
        }
        Ok(ended)
    }
    /// T3 refused EU4's move ("The current session is still running background agents or commands")
    /// while its children sat paused on the spent account; archiving the 22 children in one batch let it through. The
    /// children of `thread` whose own run failed or was interrupted (a usage limit's pause is a failed run), and not
    /// archived yet, are archived; finished and live ones are left alone. Returns their titles.
    pub(crate) async fn archive_dead_children(&self, thread: &str) -> Result<Vec<String>> {
        // The children T3 counts as the parent's background work, read one by one, then its other listed children.
        let mut rows: Vec<Value> = vec![];
        for child in self.background_tasks(thread).await?.0.unwrap_or_default().iter().filter_map(|t| t["childThreadId"].as_str()) {
            if let Ok(r) = self.client.call("t3_thread_read", json!({"threadId":child,"limit":1,"maxCharsPerItem":1,"runLimit":1})).await {
                rows.push(r["thread"].clone());
            }
        }
        for row in self.child_rows(thread).await? {
            if !rows.iter().any(|r| r["threadId"] == row["threadId"]) {
                rows.push(row);
            }
        }
        let mut done = vec![];
        for row in rows {
            let (Some(child), Some(status)) = (row["threadId"].as_str(), row["status"].as_str()) else { continue };
            // One still waiting on its own background work is alive, whatever its last run says (review of night1126).
            if row["archived"] == true || !matches!(status, "failed" | "interrupted") || row["t3Status"] == "waiting" || crate::threads::holds_work(&row).is_some() {
                continue;
            }
            match self.client.call("t3_thread_organize", json!({"threadId":child,"action":"archive"})).await {
                Ok(_) => done.push(crate::text::title(row["title"].as_str().unwrap_or(child))),
                Err(e) if e.to_string().contains("already archived") => {}
                Err(e) => eprintln!("t3: {thread}'s stopped child {child} not archived: {e:#}"),
            }
        }
        if !done.is_empty() {
            eprintln!("t3: archived {thread}'s stopped children so its account can move: {}", done.join("; "));
        }
        Ok(done)
    }
    /// `t3_thread_configure` of `thread` to `selection`. T3 refusing it for the session's background work, when only
    /// stopped children hold it (`archive_dead_children` archived some), is tried once more.
    pub(crate) async fn configure_freeing(&self, thread: &str, selection: &Value) -> Result<Value> {
        let args = json!({"threadId":thread,"modelSelection":selection});
        match self.client.call("t3_thread_configure", args.clone()).await {
            Err(e) if background_refusal(&e.to_string()) => {
                if self.archive_dead_children(thread).await.unwrap_or_default().is_empty() {
                    return Err(e);
                }
                self.client.call("t3_thread_configure", args).await
            }
            other => other,
        }
    }
    // ---- end night1126 crew-switchover ----
    // ---- end crewmates ----
    /// Bug note 2026-11-06T12-26-36: the accounts' quota that a task failing on a usage limit moves by (`failover`).
    /// Unset (tests, the lab): such a task is reported as before.
    pub fn set_accounts(&self, hook: AccountsHook) {
        *self.accounts.lock().unwrap() = Some(hook);
    }
    /// Sets the text put above every `delegate_task` brief (`brief_preamble`).
    pub fn set_brief_preamble(&self, text: &str) {
        *self.brief_preamble.lock().unwrap() = Some(text.trim().to_owned()).filter(|t| !t.is_empty());
    }
    /// Review 1111 (worker preamble): rules added under the preamble when the task's folder is outside the Work
    /// (`agent::harness::WORKER_OUTSIDE_VAULT`), `vault` being the Work's root; "" sets none.
    /// The project folder of a task started without `path`: the home folder the user picked (docs/home.md; the owner's
    /// is `~/Work`). Unset, `delegate_task` asks for a path.
    pub fn set_default_folder(&self, folder: &Path) {
        *self.default_folder.lock().unwrap() = Some(folder.to_owned());
    }
    pub fn set_outside_vault_rules(&self, text: &str, vault: &Path) {
        *self.outside_vault.lock().unwrap() = Some(text.trim().to_owned()).filter(|t| !t.is_empty()).map(|t| (t, vault.to_owned()));
    }
    /// Floating islands (night 1022): changes after every control-plane pass and every followed run's wait, the
    /// moments T3 state is fresh.
    pub fn passes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.passes.subscribe()
    }
    /// Run `hook` for every task started from now on (see `task_hook`); a later call replaces it.
    pub fn on_task_started(&self, hook: TaskHook) { *self.task_hook.lock().unwrap() = Some(hook) }
    /// Bug note 2026-11-13T12-27-46 ("the islands, I don't think you're closing fast enough"): run `hook` with the
    /// thread each time a run's final notice (its result) is delivered to Heimdall, so its job island can leave
    /// shortly after; a later call replaces it.
    pub fn on_result_delivered(&self, hook: ResultHook) { *self.result_hook.lock().unwrap() = Some(hook) }
    /// The hook for a started task; its note after a space, or nothing.
    pub(super) fn task_started(&self, thread: &str, title: &str, brief: &str) -> String {
        let hook = self.task_hook.lock().unwrap().clone();
        let note = hook.and_then(|h| h(thread, title, brief)).map(|n| format!(" {n}")).unwrap_or_default();
        // Lane S (proposal 10): how to use the island, once per session (the hook names the island every time).
        if !note.is_empty() && self.once("island-hint") { note + ISLAND_HINT } else { note }
    }
    /// Lane S (proposal 10): true the first time `what` is asked in this process. Each started task's and each send's
    /// answer repeated the same 120-character tail (923 times in two weeks); the agent needs it once.
    pub(super) fn once(&self, what: &'static str) -> bool {
        self.told.lock().unwrap().insert(what)
    }
    /// `task_started` for one run of the thread, remembered (`islanded`) so the observer's pass does not run the hook
    /// again for it: a run whose island the user already dismissed stays without one.
    pub(super) fn run_started(&self, thread: &str, run: Option<&str>, title: &str, brief: &str) -> Result<String> {
        if let Some(run) = run {
            self.db.lock().unwrap().execute("INSERT OR IGNORE INTO islanded VALUES(?,?,?)", params![thread, run, crate::now_ms() as i64])?;
        }
        // The island shows the words, not Heimdall's mark on them (`from_heimdall`).
        Ok(self.task_started(thread, title, unmarked(brief)))
    }
    /// Whether the task hook already ran for this run (`run_started`).
    pub(super) fn islanded(&self, thread: &str, run: &str) -> Result<bool> {
        Ok(self.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM islanded WHERE thread=? AND run=?)", params![thread, run], |r| r.get(0))?)
    }
    pub(super) fn has_task_hook(&self) -> bool {
        self.task_hook.lock().unwrap().is_some()
    }
    /// The title Heimdall started a task with (T3's own carries the `[heimdall:…]` marker).
    pub(super) fn task_title(&self, thread: &str) -> Result<String> {
        Ok(self.title(thread, None)?.filter(|t| !t.trim().is_empty()).unwrap_or_else(|| "Task".into()))
    }
    fn pass_done(&self) {
        self.passes.send_modify(|n| *n = n.wrapping_add(1));
    }
    /// Shorter hold timings for lab and test runs: (children-closed grace, background-only hold), in ms.
    pub fn set_hold_timing(&self, clear_grace_ms: u64, background_hold_ms: u64) {
        let mut hold = self.hold.lock().unwrap();
        (hold.0, hold.1) = (clear_grace_ms, background_hold_ms);
    }
    /// When the earliest held result's children-closed grace ends (wall-clock ms): the watcher's pass at that moment
    /// delivers it, instead of the next 30-second pass (bug note 22 Oct 15:35).
    /// The earliest end of a held result's grace after `fired` (the last one that already started a pass): a held row
    /// that outlives its own end never keeps the later ones waiting for the 30-second tick.
    fn hold_due(&self, fired: Option<u64>) -> Option<u64> {
        let grace = self.hold.lock().unwrap().0;
        let after = fired.map_or(-1, |f| f.saturating_sub(grace).min(i64::MAX as u64) as i64);
        let clear: Option<i64> = self.db.lock().unwrap().query_row("SELECT MIN(clear_ms) FROM held WHERE clear_ms IS NOT NULL AND clear_ms>?1", [after], |r| r.get(0)).ok().flatten();
        clear.map(|c| (c.max(0) as u64).saturating_add(grace))
    }
    /// A shorter `TRAIL_MS` for lab and test runs.
    pub fn set_trail(&self, ms: u64) {
        *self.trail.lock().unwrap() = ms;
    }
    /// A shorter `MIN_RUN_MS` for lab and test runs.
    pub fn set_min_run(&self, ms: i64) {
        *self.min_run.lock().unwrap() = ms;
    }
    /// A shorter `AUTH_RETRY_MS` for lab and test runs.
    pub fn set_auth_retry(&self, ms: u64) {
        *self.auth_retry.lock().unwrap() = ms;
    }
    /// A shorter `AUTH_COOLDOWN_MS` for lab and test runs.
    pub fn set_auth_cooldown(&self, ms: u64) {
        *self.auth_cooldown_ms.lock().unwrap() = ms;
    }
    /// A shorter `SUBAGENT_HOLD_MS` for lab and test runs.
    pub fn set_subagent_hold(&self, ms: u64) {
        self.hold.lock().unwrap().2 = ms;
    }
    pub fn retire(&self)->Result<()> {
        let db=self.db.lock().unwrap();
        let rows=db.prepare("SELECT id,args,result FROM operations WHERE state='complete' AND NOT EXISTS(SELECT 1 FROM retired_payloads WHERE kind='operation' AND retired_payloads.id=operations.id) LIMIT 100")?.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        for (id,args,result) in rows {if let Some(reference)=self.actions.archive_payload(&json!({"store":"worker_operation","id":id,"args":args,"result":result}))?{let tx=db.unchecked_transaction()?;tx.execute("INSERT OR REPLACE INTO retired_payloads VALUES('operation',?,?)",params![id,reference])?;tx.execute("UPDATE operations SET args=? WHERE id=?",params![crate::body_digest(&args),id])?;tx.commit()?;}}
        let rows=db.prepare("SELECT thread,run,item,body FROM final_items WHERE EXISTS(SELECT 1 FROM notices WHERE kind='terminal' AND notices.thread=final_items.thread AND notices.run=final_items.run) AND NOT EXISTS(SELECT 1 FROM pending_finals WHERE pending_finals.thread=final_items.thread AND pending_finals.run=final_items.run) AND body NOT LIKE 'archive:%' LIMIT 100")?.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        for (thread,run,item,body) in rows {if let Some(reference)=self.actions.archive_payload(&json!({"store":"worker_final","thread":thread,"run":run,"item":item,"body":body}))?{db.execute("UPDATE final_items SET body=? WHERE thread=? AND run=? AND item=?",params![format!("archive:{reference}"),thread,run,item])?;}}
        Ok(())
    }
    /// One of Heimdall's own tasks (not a watched thread).
    fn task(&self, id: &str) -> Result<Worker> {
        self.db
            .lock()
            .unwrap()
            .query_row("SELECT thread,run,status FROM workers WHERE thread=? AND kind='task'", [id], |r| {
                Ok(Worker { thread: r.get(0)?, run: r.get(1)?, status: r.get(2)? })
            })
            .optional()?
            .with_context(|| format!("TASK_NOT_OWNED: {id} is not one of your tasks; read or message other threads with t3_thread_read and t3_thread_send"))
    }
    /// Whether Heimdall started this thread (a task), for "your task" marks.
    pub fn owns_task(&self, thread: &str) -> Result<bool> {
        Ok(self.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM workers WHERE thread=? AND kind='task')", [thread], |r| r.get(0))?)
    }
    /// The task's live T3 title, or the one it was started with.
    fn title(&self, thread: &str, live: Option<&str>) -> Result<Option<String>> {
        if let Some(t) = live.filter(|t| !t.trim().is_empty()) {
            return Ok(Some(t.to_owned()));
        }
        Ok(self.db.lock().unwrap().query_row("SELECT title FROM workers WHERE thread=?", [thread], |r| r.get::<_, Option<String>>(0)).optional()?.flatten())
    }
    fn kind(&self, thread: &str) -> Result<String> {
        Ok(self.db.lock().unwrap().query_row("SELECT kind FROM workers WHERE thread=?", [thread], |r| r.get(0)).optional()?.unwrap_or_else(|| "task".into()))
    }
    /// Followed runs that are working: each gets an event-backed wait.
    pub fn active(&self) -> Result<Vec<Worker>> {
        Ok(self.db.lock().unwrap().prepare("SELECT thread,run,status FROM workers WHERE archived=0 AND status IN ('preparing','queued','starting','running','waiting')")?.query_map([],|r|Ok(Worker{thread:r.get(0)?,run:r.get(1)?,status:r.get(2)?}))?.collect::<rusqlite::Result<_>>()?)
    }
    fn all(&self) -> Result<Vec<Worker>> {
        Ok(self
            .db
            .lock()
            .unwrap()
            .prepare("SELECT thread,run,status FROM workers WHERE archived=0")?
            .query_map([], |r| Ok(Worker { thread: r.get(0)?, run: r.get(1)?, status: r.get(2)? }))?
            .collect::<rusqlite::Result<_>>()?)
    }
    pub(super) fn prepare(
        &self,
        id: &str,
        kind: &str,
        args: &Value,
        permit: &DeliveryPermit,
    ) -> Result<Option<Value>> {
        permit.check()?;
        let db = self.db.lock().unwrap();
        let body = args.to_string();
        if let Some((k, a, state, result)) = db
            .query_row("SELECT kind,args,state,result FROM operations WHERE id=?", [id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?))
            })
            .optional()?
        {
            ensure!(
                k == kind && (a == body || a == crate::body_digest(&body)),
                "REPLAY_CONFLICT: operation identity reused for other arguments"
            );
            if state == "complete" {
                return Ok(Some(serde_json::from_str(&result.unwrap())?));
            }
            if launch_kind(kind) && state.starts_with("launching:") {
                anyhow::bail!("LAUNCH_UNCERTAIN: a durable launch intent exists. Reconcile its title marker in T3 before a new launch; never retry blindly");
            }
        } else {
            permit.with(|| {
                db.execute("INSERT INTO operations VALUES(?1,?2,?3,'prepared',NULL)", params![id, kind, body])?;
                Ok(())
            })?;
        }
        Ok(None)
    }
    pub(super) fn finish(&self, id: &str, result: &Value) -> Result<()> {
        self.db.lock().unwrap().execute(
            "UPDATE operations SET state='complete',result=? WHERE id=?",
            params![result.to_string(), id],
        )?;
        Ok(())
    }
    /// The model selection for `target` (`delegate_task`): the model id, its provider (found from the model when not
    /// given) and options checked against the live catalog. A wrong id answers with the usable models, so the next
    /// call can be right without a separate catalog read.
    async fn selection(&self, target: &Value) -> Result<(Value, String, String)> {
        // Review 1205: with the Custom models searched in, as the relay's catalog (T3's short list leaves them out).
        let catalog = super::client::capabilities_with_custom(&self.client).await?;
        let providers = catalog["providers"].as_array().context("T3 capabilities lack providers")?;
        // No model named (the public edition's default target): the user's own T3 providers decide, pinned to the
        // provider picked so a model two providers offer is not ambiguous.
        let picked = match target["model"].as_str().filter(|m| !m.trim().is_empty()) {
            Some(_) => None,
            None => Some(catalog_default(&catalog, target["providerInstanceId"].as_str()).with_context(|| {
                format!("MODEL_UNAVAILABLE: no target model given and T3 lists no usable model; set up a provider in T3 or pass target.model. Usable models:\n{}", crate::text::catalog(&catalog))
            })?),
        };
        let mut target = target.clone();
        if let Some((provider, model)) = &picked {
            target["model"] = json!(model);
            target["providerInstanceId"] = json!(provider);
        }
        let target = &target;
        let model_id = target["model"].as_str().context("target.model missing")?;
        let choices = || crate::text::catalog(&catalog);
        let usable = |p: &&Value| {
            !p["constraints"].as_array().into_iter().flatten().any(|c| c.as_str().is_some_and(|c| c.contains("disabled")))
        };
        let candidates: Vec<&Value> = providers
            .iter()
            .filter(usable)
            .filter(|p| target["providerInstanceId"].as_str().is_none_or(|id| p["providerInstanceId"] == id))
            .filter(|p| p["models"].as_array().is_some_and(|m| m.iter().any(|m| m["id"] == model_id)))
            .collect();
        // ---- night1130 accounts-routing ---- "only this, that and that sub is available to you, and
        // that will be enforced unless I tell you to change it, or you will ask me if you need it." An account off his
        // list is never used, named or not: the agent asks him, and his yes adds it (settings allowed_accounts).
        let allowed = |p: &&Value| p["providerInstanceId"].as_str().is_some_and(agent::accounts::allowed);
        if !candidates.is_empty() && !candidates.iter().any(allowed) {
            let ids: Vec<&str> = candidates.iter().filter_map(|p| p["providerInstanceId"].as_str()).collect();
            let list = agent::accounts::allowed_list().unwrap_or_default().join(", ");
            // night1130 review-fixes: the user by `agent::identity::user()`, never by name (owner_name test).
            let user = agent::identity::user();
            anyhow::bail!(
                "ACCOUNT_NOT_ALLOWED: {model_id} would run on {}, which is not on the accounts {user} allowed ({list}). Name an allowed account in target.providerInstanceId, or ask {user}; with their yes, add it with the settings tool (allowed_accounts).",
                ids.join(" or ")
            );
        }
        let candidates: Vec<&Value> = candidates.into_iter().filter(allowed).collect();
        // ---- end night1130 accounts-routing ----
        // ---- night1130 review 1130 #2 ---- never an account seen dead (billing, sign-in; the reading's own read errors
        // count, `gone_from_reading`); a signed-out one only when nothing else is left (a sign-in may come back by
        // itself), a lapsed payment never. The same rule for one candidate (a named account, or the only one offering
        // the model) as for several: a named account is honoured unless its payment lapsed, which fails clearly here
        // rather than launching on it.
        let now = crate::now_ms();
        let usable = |ids: &[&str]| -> Result<Vec<String>> {
            let gone = |i: &str| agent::accounts::gone(i, now);
            let live: Vec<&str> = ids.iter().copied().filter(|i| gone(i).is_none()).collect();
            let not_billing: Vec<&str> = ids.iter().copied().filter(|i| gone(i).is_none_or(|g| g.reason != agent::accounts::GoneReason::Billing)).collect();
            if !live.is_empty() { return Ok(live.into_iter().map(str::to_owned).collect()) }
            if !not_billing.is_empty() { return Ok(not_billing.into_iter().map(str::to_owned).collect()) }
            let why: Vec<String> = ids.iter().filter_map(|i| gone(i).map(|g| format!("{} ({}: {})", crate::failover::account_name(i), g.reason.said(), g.why))).collect();
            anyhow::bail!("ACCOUNT_UNAVAILABLE: every allowed account that offers {model_id} cannot answer now: {}. Tell {}; {} tries them again by itself.", why.join("; "), agent::identity::user(), agent::identity::current().assistant)
        };
        // ---- end night1130 review 1130 #2 ----
        let provider = match candidates.as_slice() {
            [one] => {
                usable(&[one["providerInstanceId"].as_str().unwrap_or("")])?;
                *one
            }
            [] => anyhow::bail!("MODEL_UNAVAILABLE: {model_id} is not in T3's live catalog. Usable models:\n{}", choices()),
            many => {
                // Bug note 2026-11-08T02-03-49: several Claude accounts offer it and none was named: the one with quota
                // (`failover::default_account`); MODEL_AMBIGUOUS only when the candidates are not all Claude accounts.
                let ids: Vec<&str> = many.iter().filter_map(|p| p["providerInstanceId"].as_str()).collect();
                // ---- night1130 accounts-routing ---- dead accounts skipped (`usable` above).
                let reading = match self.read_accounts(false).await {
                    Some(Ok(a)) => a,
                    _ => vec![],
                };
                agent::accounts::gone_from_reading(&reading, now);
                let live = usable(&ids)?;
                let live: Vec<&str> = live.iter().map(String::as_str).collect();
                // ---- night1202 persona-crew ---- bug note 2026-12-01T22-24-23: crew_add at 22:22 answered
                // MODEL_AMBIGUOUS for claude-opus-5-5 offered by claudeAgent, claude_code_2 and antigravity. The pool
                // is what may really be chosen (`choosable`): allowed, live, and for a Claude model the Claude accounts
                // when any offers it. One left is used; MODEL_AMBIGUOUS names only a real choice.
                let pool = choosable(model_id, &live, &reading);
                let mut pick = match pool.as_slice() {
                    [one] => Some(one.to_string()),
                    _ => crate::failover::default_account(&pool, &reading, &self.spent_accounts().unwrap_or_default(), now),
                };
                // Bug note 2026-11-30T09-43-35: a choice away from T3's first account is made on a fresh reading, so a
                // stale "no quota" never moves a task.
                if pool.len() > 1 && pick.as_deref().is_some_and(|p| Some(p) != pool.first().copied()) {
                    if let Some(fresh) = self.refreshed_reading().await {
                        let live = usable(&ids)?;
                        let live: Vec<&str> = live.iter().map(String::as_str).collect();
                        let pool = choosable(model_id, &live, &fresh);
                        pick = match pool.as_slice() {
                            [one] => Some(one.to_string()),
                            _ => crate::failover::default_account(&pool, &fresh, &self.spent_accounts().unwrap_or_default(), now),
                        };
                    }
                }
                // ---- end night1130 accounts-routing ----
                match pick {
                    Some(id) => *many.iter().find(|p| p["providerInstanceId"] == id.as_str()).unwrap(),
                    None => anyhow::bail!("MODEL_AMBIGUOUS: {model_id} is offered by {}; set target.providerInstanceId", pool.join(" and ")),
                }
                // ---- end night1202 persona-crew ----
            }
        };
        let provider_id = provider["providerInstanceId"].as_str().context("T3 provider id missing")?.to_owned();
        ensure!(
            provider["runtimeModes"].is_null() || provider["runtimeModes"].as_array().is_some_and(|m| m.iter().any(|x| x == "full-access")),
            "PERMISSION_UNAVAILABLE: {provider_id} does not support full-access"
        );
        let model = provider["models"].as_array().unwrap().iter().find(|m| m["id"] == model_id).unwrap();
        let mut options = serde_json::Map::new();
        for (id, value) in target["options"].as_object().into_iter().flatten() {
            let supported = model["options"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|o| o["id"] == id.as_str())
                .with_context(|| format!("OPTION_UNAVAILABLE: {model_id} has no option {id}. Its options:\n{}", crate::text::catalog_line(&json!({"provider":provider_id,"model":model}))))?;
            let choices = crate::text::option_choices(supported);
            if !choices.is_empty() && choices.iter().all(|(v, _)| v.is_boolean()) {
                ensure!(value.is_boolean(), "OPTION_INVALID: {id} takes true or false");
            } else {
                ensure!(
                    choices.iter().any(|(v, _)| v == value),
                    "OPTION_INVALID: {id} takes one of {}",
                    choices.iter().map(|(v, _)| crate::text::choice_text(v)).collect::<Vec<_>>().join("|")
                );
            }
            options.insert(id.clone(), value.clone());
        }
        // Driver identity identifies a family; unknown drivers only switch within their own instance.
        let driver = provider["driverKind"].as_str().unwrap_or("").to_ascii_lowercase();
        let family = if driver.contains("claude") {
            "claude".into()
        } else if driver.contains("codex") {
            "codex".into()
        } else {
            format!("instance:{provider_id}")
        };
        let mut selection = json!({"instanceId":provider_id,"model":model_id});
        if !options.is_empty() {
            selection["options"] = Value::Object(options);
        }
        Ok((selection, family, provider_id))
    }
    async fn project(&self, path: &str) -> Result<Value> {
        let path = std::fs::canonicalize(path).context("PROJECT_NOT_FOUND: path must exist")?;
        let mut cursor = None;
        let mut best: Option<Value> = None;
        for _ in 0..100 {
            let mut args = json!({"limit":100});
            if let Some(c) = cursor {
                args["cursor"] = c;
            }
            let page = self.client.call("t3_project_list", args).await?;
            for p in page["projects"].as_array().context("T3 projects missing")? {
                let Some(root) = p["workspaceRoot"].as_str() else {
                    continue;
                };
                let Ok(root_path) = std::fs::canonicalize(root) else {
                    continue;
                };
                if path.starts_with(&root_path)
                    && best.as_ref().is_none_or(|b| b["workspaceRoot"].as_str().unwrap_or("").len() < root.len())
                {
                    best = Some(p.clone());
                }
            }
            if page["nextCursor"].is_null() {
                break;
            }
            cursor = Some(page["nextCursor"].clone());
        }
        best.with_context(|| format!("PROJECT_NOT_FOUND: no registered T3 project contains {}; use the Work or another registered project folder", path.display()))
    }
    pub async fn execute(&self, name: &str, a: Value, op: &str, permit: &DeliveryPermit) -> Result<String> {
        permit.check()?;
        // Crewmates: their own tools, and their threads reached only through them (`crew_guard`).
        if name.starts_with("crew_") {
            let crew = self.crew().context("CREW_UNAVAILABLE: the crew is not attached in this Heimdall")?;
            return crew.tool(name, a, op, permit).await;
        }
        if let Some(refusal) = self.crew_guard(name, &a) {
            anyhow::bail!(refusal);
        }
        self.execute_inner(name, a, op, permit).await
    }
    /// `execute` without the crew guard: the crew layer's own sends, starts and stops.
    pub(crate) async fn execute_inner(&self, name: &str, a: Value, op: &str, permit: &DeliveryPermit) -> Result<String> {
        permit.check()?;
        match name {
            "delegate_task" => self.delegate(a, op, permit).await,
            "task_status" => self.task_status(&a).await,
            "task_cancel" => self.task_cancel(&a, op, permit).await,
            "t3_thread_list" => self.thread_list(&a).await,
            "t3_thread_read" => self.thread_read(&a).await,
            "t3_thread_send" => {
                let mut a = a;
                if let (Some(m), Some(t)) = (a["message"].as_str(), a["threadId"].as_str()) { a["message"] = json!(from_heimdall(m, self.owns_task(t)?)); }
                // night1114 relay: a send while the automatic retry is pending is that retry (`auth_retry_taken`).
                let retry = a["threadId"].as_str().map(|t| self.auth_retry_pending(t)).transpose()?.flatten();
                if let Some(thread) = a["threadId"].as_str() {
                    if let Some(wait) = self.auth_cooldown(thread)? {
                        anyhow::bail!(wait);
                    }
                    // A replay of this operation: a join answers as it did; a send goes the usual way (`t3_call`).
                    let done: Option<(String, Option<String>)> = self.db.lock().unwrap().query_row("SELECT kind,result FROM operations WHERE id=?", [op], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
                    if let Some(("t3_thread_join", Some(result))) = done.as_ref().map(|(k, r)| (k.as_str(), r.clone())) {
                        return Ok(serde_json::from_str::<Value>(&result)?["text"].as_str().unwrap_or_default().to_owned());
                    }
                    // Bug note 2026-12-04T20-21-01 (his lines go into the running turn): a send with no
                    // mode into a thread whose turn is active goes as a steer. T3's automatic choice queues behind a
                    // turn still starting (20:20:50, four seconds after the send that started it; the same message
                    // with mode steer went in). Not while Heimdall's own message waits in the queue (it joins that).
                    // The choice is kept per operation, so a replay sends the same call; a steer T3 refuses (the turn
                    // ended meanwhile) goes the usual way under its own operation id.
                    if a.get("mode").is_none_or(|m| m.is_null() || m == "auto") {
                        let kept: Option<String> = self.db.lock().unwrap().query_row("SELECT mode FROM send_modes WHERE op=?", [op], |r| r.get(0)).optional()?;
                        let mode = match kept {
                            Some(m) => m,
                            None => {
                                let queued: bool = self.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM queued_sends WHERE thread=?)", [thread], |r| r.get(0))?;
                                let active = !queued && done.is_none() && self.client.call("t3_thread_read", json!({"threadId":thread,"limit":1,"maxCharsPerItem":1,"runLimit":1})).await
                                    .is_ok_and(|r| r["thread"]["activeRunId"].is_string() && r["thread"]["archived"] != true);
                                let m = if active { "steer" } else { "auto" };
                                self.db.lock().unwrap().execute("INSERT OR IGNORE INTO send_modes VALUES(?,?)", params![op, m])?;
                                m.to_owned()
                            }
                        };
                        if mode == "steer" {
                            let call = json!({"tool":"t3_thread_send","args":{"threadId":a["threadId"],"message":a["message"],"mode":"steer"}});
                            match self.t3_call(call, op, permit).await {
                                Ok(sent) => return Ok(sent),
                                Err(e) => {
                                    let text = format!("{e:#}");
                                    if !(text.contains("T3_TOOL_FAILED") && text.contains("thread_not_sendable")) {
                                        return Err(e);
                                    }
                                    eprintln!("t3: steer into {thread} refused (its turn ended); sent the usual way");
                                    self.db.lock().unwrap().execute("UPDATE send_modes SET mode='refused' WHERE op=?", [op])?;
                                }
                            }
                        }
                        if mode == "steer" || mode == "refused" {
                            let call = json!({"tool":"t3_thread_send","args":{"threadId":a["threadId"],"message":a["message"]}});
                            return self.t3_call(call, &format!("{op}:auto"), permit).await;
                        }
                    }
                    if done.is_none() && !matches!(a["mode"].as_str(), Some("steer" | "restart")) {
                        if let Some(joined) = self.join_queued(thread, unmarked(a["message"].as_str().unwrap_or("")), permit).await? {
                            self.db.lock().unwrap().execute(
                                "INSERT OR REPLACE INTO operations VALUES(?1,'t3_thread_join',?2,'complete',?3)",
                                params![op, a.to_string(), json!({"text": joined}).to_string()],
                            )?;
                            return Ok(joined);
                        }
                    }
                }
                let mut call = json!({"tool":"t3_thread_send","args":{"threadId":a["threadId"],"message":a["message"]}});
                if let Some(mode) = a.get("mode") {
                    call["args"]["mode"] = mode.clone();
                }
                if let Some(confirm) = a.get("confirm") {
                    call["confirm"] = confirm.clone();
                }
                let retry = match (retry, a["threadId"].as_str()) { (Some(reason), Some(thread)) if self.auth_retry_take(thread, op)? => Some((thread.to_owned(), reason)), _ => None };
                let sent = self.t3_call(call, op, permit).await;
                self.auth_retry_sent(retry, sent)
            }
            "t3_tools" => self.t3_tools(&a).await,
            "t3_call" => {
                let mut a = a;
                if a["tool"] == "t3_thread_send" {
                    if let (Some(m), Some(t)) = (a["args"]["message"].as_str(), a["args"]["threadId"].as_str()) { a["args"]["message"] = json!(from_heimdall(m, self.owns_task(t)?)); }
                }
                let retry = match (a["tool"].as_str(), a["args"]["threadId"].as_str()) { (Some("t3_thread_send"), Some(t)) => self.auth_retry_pending(t)?.map(|r| (t.to_owned(), r)), _ => None };
                if let (Some("t3_thread_send"), Some(thread)) = (a["tool"].as_str(), a["args"]["threadId"].as_str()) {
                    if let Some(wait) = self.auth_cooldown(thread)? {
                        anyhow::bail!(wait);
                    }
                }
                let retry = match retry { Some((thread, reason)) if self.auth_retry_take(&thread, op)? => Some((thread, reason)), _ => None };
                let sent = self.t3_call(a, op, permit).await;
                self.auth_retry_sent(retry, sent)
            }
            other => anyhow::bail!("unknown T3 tool {other}"),
        }
    }
    /// `delegate_task`: a full-access thread in the deepest registered project containing `path`, with a durable
    /// launch intent so a lost response never launches twice.
    async fn delegate(&self, a: Value, op: &str, permit: &DeliveryPermit) -> Result<String> {
        self.reconcile_launches(permit).await?;
        if let Some(result) = self.prepare(op, "delegate_task", &a, permit)? {
            // A replay: the hooks are idempotent (an island already bound to the thread is kept).
            let note = self.task_started(result["task_id"].as_str().unwrap_or(""), result["title"].as_str().unwrap_or(""), a["task"].as_str().unwrap_or(""));
            return Ok(started_line(&result) + &note);
        }
        let target = default_target(&a["target"]);
        let (selection, family, provider) = self.selection(&target).await?;
        // Bug note 2026-11-06T12-26-36: never onto a Claude account whose quota is spent while another has some.
        let (selection, family, provider, routed) = self.quota_route(&target, selection, family, provider).await;
        let path = match a["path"].as_str() {
            Some(p) => p.to_owned(),
            None => self.default_path().context("path: no default project folder (Heimdall's home folder); pass path")?,
        };
        let project = self.project(&path).await?;
        let marker = format!("[heimdall:{}]", uuid::Uuid::new_v4().simple());
        let path = std::fs::canonicalize(&path)?;
        let title = a["title"].as_str().unwrap_or("Task").to_owned();
        let (workspace, task, made) = workspace(&project, &path, a["isolation"] == "worktree", a.get("branch"), a["task"].as_str().unwrap_or(""), &title, op).await?;
        // The default task prompt on top; the working-folder line, when there is one, belongs to the task below it.
        let preamble = self.brief_preamble.lock().unwrap().clone();
        let outside = self.outside_vault.lock().unwrap().clone().filter(|(_, vault)| !in_vault(&path, vault)).map(|(rules, _)| rules);
        let preamble = match (preamble, outside) {
            (Some(p), Some(o)) => Some(format!("{p}\n{o}")),
            (p, _) => p,
        };
        let task = with_preamble(preamble.as_deref(), &task);
        // The task's working folder: the worktree Heimdall made for it, or the folder it was given.
        let path = made.as_ref().map_or(path, |(folder, _)| folder.clone());
        let model = selection["model"].as_str().unwrap_or("").to_owned();
        let args = json!({"projectId":project["id"],"title":format!("{title} {marker}"),"message":task,"modelSelection":selection,"runtimeMode":"full-access","workspaceStrategy":workspace});
        self.db.lock().unwrap().execute(
            "UPDATE operations SET state=?,result=? WHERE id=?",
            params![
                format!("launching:{marker}"),
                json!({"project":project["id"],"family":family,"path":path,"provider":provider,"model":model,"title":title}).to_string(),
                op
            ],
        )?;
        permit.check()?;
        let r = self.client.call("t3_thread_launch", args).await?;
        let thread = r["threadId"].as_str().context("T3 launch lacks thread ID")?;
        let status = r["status"].as_str().unwrap_or("preparing");
        self.db.lock().unwrap().execute(
            "INSERT OR REPLACE INTO workers(thread,run,status,provider,family,model,project,path,title,kind,archived) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,'task',0)",
            params![thread, r["runId"].as_str(), status, provider, family, model, project["id"].as_str(), path.to_string_lossy(), title],
        )?;
        let mut result = json!({"task_id":thread,"status":status,"title":title,"model":model,"options":selection["options"]});
        if let Some((folder, branch)) = &made {
            result["worktree"] = json!(folder);
            result["branch"] = json!(branch);
        }
        self.finish(op, &result)?;
        self.changed.notify_one();
        let note = self.run_started(thread, r["runId"].as_str(), &title, a["task"].as_str().unwrap_or(""))?;
        permit.check()?;
        Ok(started_line(&result) + &routed + &note)
    }
    /// Recover a lost launch response without reissuing the non-idempotent launch.
    pub async fn reconcile_launches(&self, permit: &DeliveryPermit) -> Result<()> {
        let intents=self.db.lock().unwrap().prepare("SELECT id,args,state,result FROM operations WHERE kind IN ('delegate_task','t3_worker_start') AND state LIKE 'launching:%'")?.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        for (op, args, state, intent) in intents {
            permit.check()?;
            let a: Value = serde_json::from_str(&args)?;
            let intent: Value = serde_json::from_str(&intent)?;
            // Intents written before 20 Oct (t3_worker_start) carry provider, model and title in their arguments.
            let field = |k: &str| intent[k].as_str().or(a[k].as_str()).unwrap_or("").to_owned();
            let (provider, model, title) = (field("provider"), field("model"), field("title"));
            let marker = state.strip_prefix("launching:").unwrap();
            let page = self.client.call("t3_thread_list", json!({"projectId":intent["project"],"titleContains":marker,"limit":100})).await?;
            let candidates = page["threads"]
                .as_array()
                .context("T3 launch recovery lacks thread list")?
                .iter()
                .filter(|t| {
                    t["title"].as_str().is_some_and(|s| s.contains(marker))
                        && t["providerInstanceId"] == provider.as_str()
                        && t["model"] == model.as_str()
                        && t["runtimeMode"] == "full-access"
                })
                .collect::<Vec<_>>();
            ensure!(candidates.len()<=1,"LAUNCH_AMBIGUOUS: multiple threads match the durable launch intent; inspect T3 before starting more work");
            if let Some(t) = candidates.first() {
                let id = t["threadId"].as_str().context("T3 launch recovery thread ID missing")?;
                let status = t["status"].as_str().context("T3 launch recovery status missing")?;
                self.db.lock().unwrap().execute("INSERT OR IGNORE INTO workers(thread,run,status,provider,family,model,project,path,title,kind) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,'task')",params![id,t["latestRunId"].as_str(),status,provider,intent["family"].as_str(),model,intent["project"].as_str(),intent["path"].as_str(),title])?;
                self.finish(&op,&json!({"task_id":id,"status":status,"title":title,"model":model,"recovered":true}))?;
            }
        }
        Ok(())
    }
    /// The sub-agents and background commands a followed thread still waits on. Background commands older than
    /// `BACKGROUND_HOLD_MS` no longer hold a result back.
    fn open_children(&self, thread: &str) -> Result<Open> {
        let now = crate::now_ms();
        // A monitor past its own timeout has stopped, whether or not T3 showed the stop.
        self.db.lock().unwrap().execute("DELETE FROM children WHERE thread=? AND until_ms IS NOT NULL AND until_ms<=?", params![thread, now as i64])?;
        let rows: Vec<(String, String, i64, bool, Option<i64>, bool)> = self
            .db
            .lock()
            .unwrap()
            // A monitor counts as checked: its own timeout bounds it. (Its output file proves nothing: Claude writes a
            // monitor's events there itself, so no process holds it open while the monitor runs; checked 27 Oct.)
            .prepare("SELECT kind,label,since_ms,output IS NOT NULL OR until_ms IS NOT NULL,noticed_ms,until_ms IS NOT NULL FROM children WHERE thread=? ORDER BY since_ms")?
            .query_map([thread], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let hold = self.hold.lock().unwrap().1;
        let agents = rows.iter().filter(|(k, ..)| k == "subagent").map(|(_, l, ..)| l.clone()).collect();
        let monitors = rows.iter().any(|r| r.5);
        let (fresh, stale): (Vec<_>, Vec<_>) =
            rows.iter().filter(|(k, ..)| k == "background").partition(|(_, _, since, ..)| now.saturating_sub(*since as u64) < hold);
        // Every command past the hold already named by a delivered notice: since the earliest of those notices.
        let earliest = |rows: &[&(String, String, i64, bool, Option<i64>, bool)]| {
            (!rows.is_empty()).then(|| rows.iter().map(|r| r.4).collect::<Option<Vec<i64>>>()).flatten().and_then(|n| n.into_iter().min()).map(|n| n as u64)
        };
        let repeat_all = earliest(&stale);
        // A monitor alone keeps no command's notification turn back: the turn after a download's "finished" while
        // its watch still runs is the result.
        let repeat = earliest(&stale.iter().copied().filter(|r| !r.5).collect::<Vec<_>>());
        // Past the hold, a command without an output file (recorded before the probe existed, or whose item never
        // named one) is unknown, not running (night pass 3, 21 Oct 04:00: four finished commands reported as running).
        let (stale, unchecked): (Vec<_>, Vec<_>) = stale.into_iter().partition(|r| r.3);
        let unchecked_recent = unchecked.iter().filter(|r| now.saturating_sub(r.2 as u64) < UNCHECKED_HOLD_MS).count();
        // Commands past the hold whose output file is gone (a cleaned /tmp, a path quoted wrongly): notices still name
        // them, but nothing can ever probe them, so they never keep an island on Background or a cleared task open for
        // good (`background_work`, `background_open`; fresh review, 4 Nov).
        let gone: Vec<i64> = self
            .db
            .lock()
            .unwrap()
            .prepare("SELECT output,since_ms FROM children WHERE thread=? AND kind='background' AND until_ms IS NULL AND output IS NOT NULL AND since_ms<=?")?
            .query_map(params![thread, now.saturating_sub(hold) as i64], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter(|(path, _)| !std::path::Path::new(path).exists())
            .map(|(_, since)| since)
            .collect();
        Ok(Open {
            unchecked_recent,
            stale_gone: gone.len(),
            stale_gone_recent: gone.iter().filter(|since| now.saturating_sub(**since as u64) < UNCHECKED_HOLD_MS).count(),
            agents,
            commands: fresh.iter().map(|(_, l, ..)| l.clone()).collect(),
            stale: stale.iter().map(|(_, l, ..)| l.clone()).collect(),
            unchecked: unchecked.iter().map(|(_, l, ..)| l.clone()).collect(),
            repeat,
            repeat_all,
            monitors,
        })
    }
    /// Bug note 01-28-46: background commands that finished without a trace in T3's timeline. T3 writes a command's
    /// "finished" notification only when it starts a turn (one that finishes during a running turn reaches the model
    /// inside that turn and leaves no item), and quotes the command's description, not its command line ("Wait for
    /// Maya1 download"). So four finished downloads of the TTS research held its final reply for 30 minutes. Claude
    /// writes each background command's output to a file that the command's processes hold open while it runs: an
    /// existing output file nobody writes is a finished command. A missing file, or a probe that fails, proves nothing
    /// (the command stays open, `BACKGROUND_HOLD_MS` still bounds it). Commands past that hold are probed too (bug
    /// note 22-19-38: only those within it were, so a check run and a commit that ended at 21:47 and 21:57 were named
    /// "still running" in every notice of the voice-pipeline task until 22:35).
    async fn settle_background(&self, thread: &str) -> Result<()> {
        let rows: Vec<(String, String, String)> = self
            .db
            .lock()
            .unwrap()
            .prepare("SELECT id,output,label FROM children WHERE thread=? AND kind='background' AND output IS NOT NULL")?
            .query_map([thread], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let min_run = *self.min_run.lock().unwrap();
        let since: std::collections::HashMap<String, i64> = self
            .db
            .lock()
            .unwrap()
            .prepare("SELECT id,since_ms FROM children WHERE thread=? AND kind='background'")?
            .query_map([thread], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        // Only files that exist: their real paths are what lsof reports.
        let files: Vec<(String, String, String)> = rows
            .into_iter()
            .filter_map(|(id, path, label)| std::fs::canonicalize(&path).ok().map(|real| (id, real.to_string_lossy().into_owned(), label)))
            .collect();
        if files.is_empty() {
            return Ok(());
        }
        let Some(open) = writers(&files.iter().map(|(_, f, _)| f.clone()).collect::<Vec<_>>()).await else { return Ok(()) };
        for (id, file, label) in files.iter().filter(|(_, f, _)| !open.contains(f)) {
            // Bug note 2026-11-18T15-03-35: Claude ends a command it stopped with "[killed]" (the relay moved the
            // latency task to the other account at 14:47:03; T3 restarted its session and its bench was killed at
            // 14:47:05). Not a finish: the task waited for it, and nothing will wake it.
            let killed = was_killed(file);
            eprintln!("t3: background command {id} of {thread} has {} (nothing writes {file})", if killed { "been killed" } else { "finished" });
            let db = self.db.lock().unwrap();
            db.execute("DELETE FROM children WHERE thread=? AND id=?", params![thread, id])?;
            db.execute("INSERT OR REPLACE INTO closes VALUES(?,?)", params![thread, crate::now_ms() as i64])?;
            if killed {
                db.execute("INSERT OR IGNORE INTO killed(thread,id,label,ms) VALUES(?,?,?,?)", params![thread, id, label, crate::now_ms() as i64])?;
            } else if let (Some(key), Some(from)) = (command_key(label), since.get(id)) {
                // A finished command's time, for the next run of the same command (`background_eta`).
                let now = crate::now_ms() as i64;
                let took = now - from;
                if took >= min_run {
                    db.execute("INSERT INTO background_runs(key,ms,at_ms) VALUES(?,?,?)", params![key, took, now])?;
                }
            }
        }
        Ok(())
    }
    /// Bug note 2026-12-07T14-32-33: background commands of `thread` that Claude killed after `after_ms` (its session
    /// restarted: T3 restarting, the task moved to another account): the work did not finish, so its job island says
    /// stopped instead of done.
    pub fn killed_after(&self, thread: &str, after_ms: u64) -> Result<usize> {
        let n: i64 = self.db.lock().unwrap().query_row("SELECT COUNT(*) FROM killed WHERE thread=? AND ms>?", params![thread, after_ms as i64], |r| r.get(0))?;
        Ok(n.max(0) as usize)
    }
    /// Bug note 2026-12-07T14-32-33 ("when would it be done"): when the background commands `thread` still runs should
    /// end, from how long the same commands took before (`background_runs`, the last `ETA_SAMPLES` of each). Only when
    /// every open command (monitors aside: they watch, they do not work) has at least two past runs and has not yet
    /// outrun the longest of them; otherwise there is no basis and nothing is said. The latest end of them, in ms.
    pub fn background_eta(&self, thread: &str, now_ms: u64) -> Result<Option<u64>> {
        let open: Vec<(String, i64)> = self
            .db
            .lock()
            .unwrap()
            .prepare("SELECT label,since_ms FROM children WHERE thread=? AND kind='background' AND until_ms IS NULL")?
            .query_map([thread], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        if open.is_empty() {
            return Ok(None);
        }
        let mut latest = 0u64;
        for (label, since) in open {
            let Some(key) = command_key(&label) else { return Ok(None) };
            let past: Vec<i64> = self
                .db
                .lock()
                .unwrap()
                .prepare("SELECT ms FROM background_runs WHERE key=? ORDER BY at_ms DESC LIMIT ?")?
                .query_map(params![key, ETA_SAMPLES as i64], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let Some(end) = past_end(since.max(0) as u64, &past, now_ms) else { return Ok(None) };
            latest = latest.max(end);
        }
        Ok(Some(latest))
    }
    /// Bug note 2026-11-18T15-03-35: the line naming the background commands of `thread` that were killed and that
    /// no notice has named yet, with their ids (marked once the notice carrying the line is recorded, `killed_said`).
    fn killed_line(&self, thread: &str) -> Result<Option<(String, Vec<String>)>> {
        let rows: Vec<(String, String)> = self
            .db
            .lock()
            .unwrap()
            .prepare("SELECT id,label FROM killed WHERE thread=?1 AND reported=0 AND NOT EXISTS(SELECT 1 FROM killed_pending p WHERE p.thread=?1 AND p.id=killed.id) ORDER BY ms")?
            .query_map([thread], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        if rows.is_empty() {
            return Ok(None);
        }
        let labels: Vec<String> = rows.iter().map(|(_, l)| if l.is_empty() { "a background command".to_owned() } else { l.clone() }).collect();
        Ok(Some((crate::text::killed(&labels), rows.into_iter().map(|(id, _)| id).collect())))
    }
    fn killed_said(&self, thread: &str, ids: &[String]) -> Result<()> {
        let db = self.db.lock().unwrap();
        for id in ids {
            db.execute("UPDATE killed SET reported=1 WHERE thread=? AND id=?", params![thread, id])?;
        }
        Ok(())
    }
    /// Review 19 Nov (S1): the kill line went out in notice `key` but its delivery failed; it is marked said once the
    /// outbox delivers that notice (`retire_carried`).
    fn killed_waits(&self, key: &str, thread: &str, ids: &[String]) -> Result<()> {
        let db = self.db.lock().unwrap();
        for id in ids {
            db.execute("INSERT OR IGNORE INTO killed_pending VALUES(?,?,?)", params![key, thread, id])?;
        }
        Ok(())
    }
    /// Bug note 2026-11-18T15-03-35: a background command killed after its task's result went out (that notice said
    /// it still ran, so the task stayed open): its own notice, since T3 starts no turn for a killed command of a
    /// restarted session. A turn still to be reported carries the line itself (`terminal_notice_as`).
    async fn killed_notice(&self, current: &Worker, who: &str, permit: &DeliveryPermit) -> Result<()> {
        let Some(run) = current.run.as_deref() else { return Ok(()) };
        let reported = self.db.lock().unwrap().query_row(
            "SELECT EXISTS(SELECT 1 FROM notices WHERE thread=?1 AND run=?2 AND kind IN ('terminal','crew','quiet')) AND NOT EXISTS(SELECT 1 FROM pending_finals WHERE thread=?1 AND run=?2)",
            params![current.thread, run],
            |r| r.get::<_, bool>(0),
        )?;
        if !reported {
            return Ok(());
        }
        let Some((line, ids)) = self.killed_line(&current.thread)? else { return Ok(()) };
        // Heimdall's own stop or archive killed it: not news (as `terminal_notice_as` keeps such endings quiet).
        if self.quiet(&current.thread)? {
            return self.killed_said(&current.thread, &ids);
        }
        let key = format!("killed:{}:{}", current.thread, ids.join(","));
        self.emit(&key, current, "killed", &format!("{who}: {line}"), permit).await?;
        self.killed_said(&current.thread, &ids)
    }
    /// Bug note 2026-11-18T15-03-35: the work a model or account move of `thread` would kill (a move restarts its
    /// provider session, and every background command and sub-agent of that session ends), or None when nothing of
    /// it runs by Heimdall's record.
    /// ---- t3native ---- The same guard for Heimdall T3's harness engine (`harness::Port::live_work`): an unreadable
    /// record counts as work running, so a move waits rather than kill something.
    pub fn live_work(&self, thread: &str) -> Option<String> {
        self.work_a_move_kills(thread).unwrap_or_else(|e| Some(format!("work Heimdall could not check ({e})")))
    }
    /// ---- t3native ---- The same record for a thread the passes do not follow (the relay acting as the agent, which
    /// the observer and the task follower leave alone): its activity since the last look goes through `track`, so its
    /// sub-agents and background commands hold a move back like a task's (integration review 21 Nov, F21). No notice is
    /// made of them. The first look starts `SCAN_BACK` items before the end (or at the first item). A thread the passes
    /// follow is left to them.
    /// Review r3 (neon B3): its open sub-agents are read again in place (`reread_subagents`), its background commands
    /// settled as a finished turn's are (`settle_background`), and every read names its position (`afterPosition`, -1
    /// for the first item): without one T3 answers the newest page, newest first.
    pub async fn scan_work(&self, thread: &str) -> Result<()> {
        const SCAN_BACK: i64 = 400;
        const PAGES: usize = 10;
        let followed: bool = self.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM workers WHERE thread=? AND archived=0)", [thread], |r| r.get(0))?;
        if followed { return Ok(()); }
        let known = self.work_scan.lock().unwrap().get(thread).copied();
        let mut after = match known {
            Some(p) => p,
            None => {
                let head = self.client.call("t3_thread_read", json!({"threadId":thread,"view":"activity","limit":1,"maxCharsPerItem":1,"runLimit":1})).await?;
                head["thread"]["itemCount"].as_i64().map_or(-1, |n| n - SCAN_BACK - 1)
            }
        };
        self.reread_subagents(thread).await?;
        for _ in 0..PAGES {
            let args = json!({"threadId":thread,"view":"activity","limit":ACTIVITY_PAGE,"maxCharsPerItem":4000,"runLimit":1,"afterPosition":after.max(-1)});
            let page = self.client.call("t3_thread_read", args).await?;
            let items = page["items"].as_array().cloned().unwrap_or_default();
            for item in &items {
                self.track(thread, item)?;
                if let Some(p) = item["position"].as_i64() { after = after.max(p); }
            }
            self.work_scan.lock().unwrap().insert(thread.to_owned(), after);
            if page["hasMore"] != true || items.is_empty() { break; }
        }
        // Which of its background commands really still run (a move is weighed only on a failed, finished run).
        self.settle_background(thread).await
    }
    /// The open sub-agents of `thread` read again by their item: T3 updates a `subagent` item in place at its first
    /// position, so a forward read never sees it close (and a finished one without a "finished" notification would
    /// count as open for good). One gone from the thread is dropped.
    async fn reread_subagents(&self, thread: &str) -> Result<()> {
        let subagents: Vec<String> = self.db.lock().unwrap().prepare("SELECT id FROM children WHERE thread=? AND kind='subagent'")?.query_map([thread], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        for item in subagents {
            let r = self.client.call("t3_thread_read", json!({"threadId":thread,"view":"activity","itemId":item,"limit":1,"maxCharsPerItem":200,"runLimit":1})).await?;
            match r["items"].as_array().and_then(|i| i.first()) {
                Some(i) => self.track(thread, i)?,
                None => {
                    self.db.lock().unwrap().execute("DELETE FROM children WHERE thread=? AND id=?", params![thread, item])?;
                }
            }
        }
        Ok(())
    }
    pub(super) fn work_a_move_kills(&self, thread: &str) -> Result<Option<String>> {
        if !self.background_open(thread)? {
            return Ok(None);
        }
        let open = self.open_children(thread)?;
        let mut names: Vec<String> = open.agents.iter().map(|a| format!("sub-agent '{a}'")).collect();
        names.extend(open.commands.iter().chain(&open.stale).chain(&open.unchecked).cloned());
        if names.is_empty() {
            names.push("background work".into());
        }
        Ok(Some(names.join("; ")))
    }
    /// T3's own word on work that holds `thread` (`threads::holds_work`, review 22 Nov S5).
    async fn held_in_t3(&self, thread: &str) -> Result<Option<String>> {
        let r = self.client.call("t3_thread_read", json!({"threadId":thread,"limit":1,"maxCharsPerItem":1,"runLimit":3})).await?;
        Ok(crate::threads::holds_work(&r["thread"]))
    }
    /// What a move or restart of `thread` would kill: Heimdall's record, else T3's word. A thread that cannot be read
    /// counts as working; one that is gone holds nothing.
    pub(crate) async fn work_a_move_kills_now(&self, thread: &str) -> Result<Option<String>> {
        // night1126 crew-switchover (bug note 2026-11-24T08-06-35): children T3 shows ended no longer hold a move.
        if let Err(e) = self.settle_dead_children(thread).await {
            eprintln!("t3: {thread}'s sub-agents not checked in T3 ({e:#}); Heimdall's record decides");
        }
        if let Some(work) = self.work_a_move_kills(thread)? {
            return Ok(Some(work));
        }
        Ok(match self.held_in_t3(thread).await {
            Ok(work) => work,
            Err(e) if crate::crew::gone(&format!("{e:#}")) => None,
            Err(e) => Some(format!("work Heimdall could not check ({e:#})")),
        })
    }
    /// Whether the `counted` requests T3 shows on thread row `t` (no question among them) are all leftovers of cards
    /// already answered (`text::count_stale`, read with `waits_on_approval`'s items and cached with it; review 22 Nov
    /// S6). "No approval waits" is not enough: a request without a card is a wait (re-review R1).
    pub async fn count_is_stale(&self, thread: &str, t: &Value, counted: u64) -> Result<bool> {
        Ok(crate::look_at_count(&self.client, thread, t, counted).await?.1)
    }
    /// `task_status`: every open task in one line each, or one task's state and the start of its latest reply
    /// (`detail`: the whole reply).
    async fn task_status(&self, a: &Value) -> Result<String> {
        let Some(id) = a["taskId"].as_str() else {
            let rows: Vec<(String, Option<String>, String, String)> = self
                .db
                .lock()
                .unwrap()
                .prepare("SELECT thread,title,status,model FROM workers WHERE archived=0 AND kind='task' ORDER BY rowid DESC")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<rusqlite::Result<_>>()?;
            if rows.is_empty() {
                return Ok("No open tasks.".into());
            }
            let mut lines = vec![];
            for (thread, title, status, model) in rows.iter().take(20) {
                let open = self.open_children(thread)?;
                let state = crate::text::task_state(status, open.agents.len(), open.commands.len());
                lines.push(crate::text::task_line(thread, title.as_deref(), &state, model));
            }
            let mut out = format!("taskId · title · state · model:\n{}", lines.join("\n"));
            if rows.len() > 20 {
                out.push_str(&format!("\n{} older open tasks not listed; close finished ones with task_cancel.", rows.len() - 20));
            }
            return Ok(out);
        };
        self.task(id)?;
        let l = self.latest(id, "messages", 1, 4000).await?;
        // Not "cancelled" while a turn still works behind a run T3 dropped before it started (bug note 2026-11-04T22-25-15).
        let recorded: Option<(Option<String>, String)> = self.db.lock().unwrap().query_row("SELECT run,status FROM workers WHERE thread=?", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        let recorded = recorded.as_ref().and_then(|(r, s)| Some((r.as_deref()?, s.as_str())));
        let (_, status) = self.followed_run(id, &l.thread, l.runs.as_array().map(Vec::as_slice).unwrap_or_default(), recorded)?;
        // islands1204: a run T3 ended while its Claude session still works is still working (`session_live`).
        let status = if status == "completed" && l.thread["archived"] != true && self.session_live(id) { "running".to_owned() } else { status };
        let status = status.as_str();
        let open = self.open_children(id)?;
        let labels = open.commands;
        let state = crate::text::task_state(status, open.agents.len(), labels.len());
        let t = &l.thread;
        // ---- bug notes 2026-11-21T20-08-01, 2026-11-20T18-17-04: T3's own count of the work a finished turn waits on,
        // when Heimdall's record has none of it (work started before Heimdall followed the thread). ----
        let state = match crate::threads::own_work_words(t) {
            Some(w) if status == "completed" && open.agents.is_empty() && labels.is_empty() => w,
            _ => state,
        };
        // ---- end own work ----
        let name = self.title(id, t["title"].as_str())?.unwrap_or_else(|| id.to_owned());
        let mut out = format!("'{}' · {state}", crate::text::title(&name));
        if let Some(ago) = t["updatedAt"].as_str().and_then(|u| crate::text::ago(u, crate::now_ms())) {
            out.push_str(&format!(" · updated {ago}"));
        }
        if let Some(m) = t["model"].as_str() {
            out.push_str(&format!(" · {m}"));
        }
        // Bug note 2026-11-06T11-57-54: the approval the last pass found, by name, since T3's listing never shows one.
        if let Some(wait) = self.approval_wait(id)? {
            let asks = wait.text.as_deref().map(|t| format!(": {t}")).unwrap_or_default();
            let open = wait.link.as_deref().map(|l| format!(" (open it: {l})")).unwrap_or_default();
            out.push_str(&format!(" · waits for {}'s approval in T3{asks}{open}", agent::identity::user()));
        } else if crate::threads::asks(t) {
            out.push_str(" · waits on a question or approval");
        }
        out.push_str(&format!(" [task {id}]"));
        if !labels.is_empty() {
            out.push_str(&format!("\nBackground: {}", labels.join("; ")));
        }
        let Some(item) = l.items.last().filter(|i| i["type"] == "assistant_message").cloned() else {
            out.push_str("\nNo reply yet.");
            return Ok(out);
        };
        let (text, whole) = self.whole_text(id, item.clone(), REPLY_BYTES).await?;
        let heading = if state == "done" { "Final reply" } else { "Latest reply" };
        if a["detail"] != true {
            // MCP audit (f): the start of the reply by default; the rest on request.
            let body = text.trim();
            let (kept, cut) = crate::threads::first_chars(body, REPLY_PREVIEW_CHARS);
            out.push_str(&format!("\n{heading}:\n{}", kept.trim_end()));
            if cut || !whole {
                let rest = crate::threads::thousands(body.chars().count() - kept.chars().count());
                let more = if whole { rest } else { format!("over {rest}") };
                out.push_str(&format!("\n… {more} more characters; task_status with detail true for the whole reply"));
            }
            return Ok(out);
        }
        out.push_str(&format!("\n{heading}:\n{}", text.trim()));
        if !whole {
            let offset = text.encode_utf16().count();
            out.push_str(&format!(
                "\nMore: t3_thread_read {{threadId: \"{id}\", itemId: \"{}\", view: \"messages\", textOffset: {offset}}}",
                item["itemId"].as_str().unwrap_or("")
            ));
        }
        Ok(out)
    }
    /// `task_cancel`: interrupt the task's running turn (its finish then wakes nothing), wait briefly for it to stop,
    /// and archive the thread.
    async fn task_cancel(&self, a: &Value, op: &str, permit: &DeliveryPermit) -> Result<String> {
        let id = a["taskId"].as_str().context("taskId missing")?;
        let w = self.task(id)?;
        if let Some(done) = self.prepare(op, "task_cancel", a, permit)? {
            return Ok(done.as_str().unwrap_or("Done.").to_owned());
        }
        self.quiet_for(id, 10 * 60 * 1000)?;
        let r = self.client.call("t3_thread_read", json!({"threadId":id,"limit":1,"maxCharsPerItem":1,"runLimit":1})).await?;
        let name = crate::text::title(r["thread"]["title"].as_str().unwrap_or(id));
        let mut stopped = false;
        if let Some(run) = r["thread"]["activeRunId"].as_str() {
            let mut args = json!({"threadId":id,"runId":run,"clientRequestId":op});
            if let Some(reason) = a["reason"].as_str() {
                args["reason"] = json!(reason);
            }
            permit.check()?;
            self.client.call("t3_thread_interrupt", args).await?;
            let waited = permit
                .run(self.client.call_deadline("t3_thread_wait", json!({"threadId":id,"runId":run,"timeoutMs":10_000}), Duration::from_secs(20)))
                .await?;
            if waited["timedOut"] == true {
                let text = format!("Interrupt requested for '{name}'; it has not stopped yet. Call task_cancel again to archive it once it has.");
                return Ok(text);
            }
            stopped = true;
        }
        if r["thread"]["archived"] != true {
            permit.check()?;
            self.client.call("t3_thread_organize", json!({"threadId":id,"action":"archive"})).await?;
        }
        self.db.lock().unwrap().execute("UPDATE workers SET archived=1 WHERE thread=?", [&w.thread])?;
        self.db.lock().unwrap().execute("DELETE FROM held WHERE thread=?", [&w.thread])?;
        let text = if stopped { format!("Stopped and archived '{name}'.") } else { format!("Archived '{name}'.") };
        self.finish(op, &Value::String(text.clone()))?;
        self.changed.notify_one();
        Ok(text)
    }
    /// The user closed the job island of `thread`: if it is one of Heimdall's open tasks, it is archived once finished
    /// (`archive_cleared`, now and on every pass). Returns whether it was marked. A running task is never stopped.
    pub fn clear_task(&self, thread: &str) -> Result<bool> {
        let db = self.db.lock().unwrap();
        let open: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM workers WHERE thread=? AND kind='task' AND archived=0)", [thread], |r| r.get(0))?;
        if open {
            db.execute("INSERT OR REPLACE INTO cleared VALUES(?,?)", params![thread, crate::now_ms() as i64])?;
        }
        Ok(open)
    }
    /// Archive every cleared task that is finished: its last turn ended and its result notice went out, no sub-agent
    /// or background command it waits on is open (the hold's own rule, `open_children`), and T3 shows no run,
    /// question or approval on it. A task still at work keeps its mark and is looked at again on the next pass; one
    /// thread T3 cannot read is skipped, not the rest. Returns the titles archived.
    pub async fn archive_cleared(&self) -> Result<Vec<String>> {
        let marks: Vec<(String, Option<String>, String, bool)> = {
            let db = self.db.lock().unwrap();
            // Marks of threads no longer open tasks (archived meanwhile, by task_cancel or by hand) go.
            db.execute("DELETE FROM cleared WHERE NOT EXISTS(SELECT 1 FROM workers WHERE workers.thread=cleared.thread AND kind='task' AND archived=0)", [])?;
            let mut q = db.prepare(
                "SELECT w.thread,w.run,w.status,
                   (NOT EXISTS(SELECT 1 FROM held h WHERE h.thread=w.thread) AND NOT EXISTS(SELECT 1 FROM pending_finals f WHERE f.thread=w.thread)
                    AND EXISTS(SELECT 1 FROM notices n WHERE n.thread=w.thread AND n.run=w.run AND n.kind IN ('terminal','quiet')))
                 FROM cleared JOIN workers w ON w.thread=cleared.thread",
            )?;
            let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<rusqlite::Result<_>>()?;
            rows
        };
        let mut out = vec![];
        for (thread, run, status, reported) in marks {
            if crate::threads::ACTIVE.contains(&status.as_str()) || !reported {
                continue;
            }
            // A crewmate's thread stays open (crew.rs); its island may go, the thread does not.
            if self.crewmate_of(&thread).is_some() {
                continue;
            }
            match self.archive_if_finished(&thread, run.as_deref()).await {
                // Logged here for every caller: the worker pass's own archives left no line (bug note 2026-11-03T23-16-29).
                Ok(Some(title)) => {
                    eprintln!("t3: cleared task '{title}' ({thread}) archived: finished, reported, nothing of it still running");
                    out.push(title)
                }
                Ok(None) => {}
                Err(e) => eprintln!("t3: cleared task {thread} not archived yet: {e:#}"),
            }
        }
        if !out.is_empty() {
            self.changed.notify_one();
        }
        Ok(out)
    }
    /// One cleared task whose result went out at `run`: archived when nothing of it is still open.
    async fn archive_if_finished(&self, thread: &str, run: Option<&str>) -> Result<Option<String>> {
        // Its background commands first: one whose output file nobody writes any more has ended (bug note 01-28-46).
        if let Err(e) = self.settle_background(thread).await {
            eprintln!("t3: background of cleared task {thread} not checked: {e:#}");
        }
        if self.background_open(thread)? {
            return Ok(None);
        }
        // Bug note 2026-11-18T15-03-35: a killed command no notice has named yet keeps it open until one has (the scan
        // says it, `killed_notice`), so the task it belongs to is still there to be told to run it again.
        if self.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM killed WHERE thread=? AND reported=0)", [thread], |r| r.get::<_, bool>(0))? {
            return Ok(None);
        }
        let r = self.client.call("t3_thread_read", json!({"threadId":thread,"limit":1,"maxCharsPerItem":1,"runLimit":3})).await?;
        let t = &r["thread"];
        // The run it is on, past a run T3 cancelled before it started (bug note 2026-11-04T22-25-15).
        // Compared by order: a dropped run its result was recorded against is not older than the run before it (review 5 Nov).
        let recorded: Option<String> = self.db.lock().unwrap().query_row("SELECT status FROM workers WHERE thread=?", [thread], |r| r.get(0)).optional()?;
        let (current, status) = self.followed_run(thread, t, r["recentRuns"].as_array().map(Vec::as_slice).unwrap_or_default(), run.zip(recorded.as_deref()))?;
        let newer = current.as_deref().is_some_and(|l| Some(l) != run);
        if !t["activeRunId"].is_null() || crate::threads::ACTIVE.contains(&status.as_str()) || newer || crate::threads::holds_work(t).is_some() {
            return Ok(None);
        }
        // A question T3 still lists keeps it open; a finished run's leftover approval does not (bug note
        // 2026-11-02T14-56-51: the hook answered it, T3 never closed it).
        if t["pendingRequestCount"].as_u64().unwrap_or(0) > 0 && !crate::question_ids(&self.client, thread).await?.is_empty() {
            return Ok(None);
        }
        // A message Heimdall sent meanwhile (a steer, a follow-up) moved the task on: not archived.
        let same = |db: &Connection| -> Result<bool> {
            Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM workers WHERE thread=? AND run IS ? AND archived=0) AND EXISTS(SELECT 1 FROM cleared WHERE thread=?)", params![thread, run, thread], |r| r.get(0))?)
        };
        if !same(&self.db.lock().unwrap())? {
            return Ok(None);
        }
        // Bug note 2026-11-12T00-19-55: archived, it would never hear from the delegated tasks it still waits on. One
        // kept open for them also waits `KEPT_QUIET_MS` after its thread last changed: T3 writes a finished child's
        // result onto its parent as it queues the turn that reads it, so a child just done may not show that turn yet.
        if !self.live_delegated(thread).await?.is_empty() {
            return Ok(None);
        }
        let kept = self.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM kept_for_children WHERE thread=?)", [thread], |r| r.get::<_, bool>(0))?;
        let changed = t["updatedAt"].as_str().and_then(at).map(|n| (n / 1_000_000) as u64);
        if kept && changed.is_none_or(|c| crate::now_ms().saturating_sub(c) < KEPT_QUIET_MS) {
            return Ok(None);
        }
        // islands1204: archiving closes the Claude session. One still mid-turn (a turn T3 shows no run for) or holding
        // background tasks would be cut off, its final words lost, as a live task's were twice.
        if t["archived"] != true && self.session_live(thread) {
            return Ok(None);
        }
        if t["archived"] != true {
            self.client.call("t3_thread_organize", json!({"threadId":thread,"action":"archive"})).await?;
        }
        let db = self.db.lock().unwrap();
        // Only the run it was cleared at: a send that landed during the archive call keeps its new run followed.
        if db.execute("UPDATE workers SET archived=1 WHERE thread=? AND run IS ?", params![thread, run])? == 0 {
            return Ok(None);
        }
        db.execute("DELETE FROM held WHERE thread=?", [thread])?;
        db.execute("DELETE FROM cleared WHERE thread=?", [thread])?;
        db.execute("DELETE FROM kept_for_children WHERE thread=?", [thread])?;
        Ok(Some(crate::text::title(t["title"].as_str().unwrap_or(thread))))
    }
    /// A command item cut at `ACTIVITY_CHARS` with its rest, up to `COMMAND_CHARS` more, in one read (bug note
    /// 2026-11-03T23-16-29: the Arsenal task's re-colour was started behind a 1,900-character heredoc, so its "Command
    /// running in background with ID" line came after the cut, the command was never counted, its turn's result went
    /// out at once and its cleared task was archived 58 s later, killing it). Only a background command's own result
    /// is taken: the read reaches the item's end and the marker line ends it (`background_tail`). A long foreground
    /// output that quotes the marker (a grep of a transcript) is left as it was. Recent items only (the caller), so a
    /// catch-up scan of old work costs no reads.
    async fn command_text(&self, thread: &str, item: &Value) -> Result<Value> {
        let Some(offset) = item["nextTextOffset"].as_u64() else { return Ok(item.clone()) };
        let args = json!({"threadId":thread,"view":"activity","itemId":item["itemId"],"textOffset":offset,"limit":1,"maxCharsPerItem":COMMAND_CHARS,"runLimit":1});
        let r = self.client.call("t3_thread_read", args).await.with_context(|| format!("rest of command item {} of {thread}", item["itemId"].as_str().unwrap_or("?")))?;
        let Some(rest) = r["items"].as_array().and_then(|a| a.first()).filter(|i| i["textTruncated"] != true) else { return Ok(item.clone()) };
        let text = format!("{}{}", item["text"].as_str().unwrap_or(""), rest["text"].as_str().unwrap_or(""));
        if !background_tail(&text) {
            return Ok(item.clone());
        }
        let mut whole = item.clone();
        whole["text"] = json!(text);
        whole["textTruncated"] = json!(false);
        Ok(whole)
    }
    /// Whether a thread still has work going after its turn (bug note 2026-11-03T23-16-29: a cleared task was archived,
    /// which ends its Claude session and every process it started, while its work ran): a sub-agent, a background
    /// command within the hold or past it with its output still written, a Monitor within its timeout, or a command
    /// nothing can check (no output file, or one that is gone) that started within `UNCHECKED_HOLD_MS`. Heimdall never archives a task while this holds.
    pub fn background_open(&self, thread: &str) -> Result<bool> {
        let open = self.open_children(thread)?;
        let stale_live = open.stale.len().saturating_sub(open.stale_gone);
        Ok(!open.agents.is_empty() || !open.commands.is_empty() || stale_live > 0 || open.monitors || open.unchecked_recent + open.stale_gone_recent > 0)
    }
    /// The background commands and monitors a followed thread still has running, by Heimdall's own record across all
    /// its runs (`children`): what its job island shows as Background after the turn ended (bug note
    /// 2026-11-03T22-49-42: the island read only the latest run's items and said finished while a restore ran).
    pub fn background_work(&self, thread: &str) -> Result<usize> {
        let open = self.open_children(thread)?;
        Ok(open.commands.len() + open.stale.len().saturating_sub(open.stale_gone))
    }
    /// Heimdall's own stop of a thread: its interrupted or archived ending is not news to Heimdall.
    pub(super) fn quiet_for(&self, thread: &str, ms: u64) -> Result<()> {
        self.db.lock().unwrap().execute("INSERT OR REPLACE INTO quiet VALUES(?,?)", params![thread, (crate::now_ms() + ms) as i64])?;
        Ok(())
    }
    /// Follow the run Heimdall just sent a message into on a thread it did not start, until that run's result.
    /// `cursor`: the thread's activity position before the send, so only what follows counts.
    pub(super) fn watch_run(&self, thread: &str, run: &str, status: &str, cursor: Option<u64>, title: Option<&str>) -> Result<()> {
        let db = self.db.lock().unwrap();
        let kind: Option<String> = db.query_row("SELECT kind FROM workers WHERE thread=?", [thread], |r| r.get(0)).optional()?;
        match kind.as_deref() {
            Some("task") => {
                db.execute("UPDATE workers SET run=?,status=? WHERE thread=?", params![run, status, thread])?;
            }
            Some(_) => {
                // Watched again: only what follows this message counts (its earlier watch ended with its result).
                db.execute(
                    "UPDATE workers SET run=?1,target_run=?1,status=?2,archived=0,activity_cursor=?3,messages_cursor=?3,trail_until=NULL,trail_run=NULL WHERE thread=?4",
                    params![run, status, cursor.map(|c| c as i64), thread],
                )?;
                db.execute("DELETE FROM children WHERE thread=?", [thread])?;
                db.execute("DELETE FROM subagents WHERE thread=?", [thread])?;
                db.execute("DELETE FROM run_starts WHERE thread=?", [thread])?;
                db.execute("DELETE FROM withheld WHERE thread=?", [thread])?;
            }
            None => {
                db.execute(
                    "INSERT INTO workers(thread,run,target_run,status,provider,family,model,project,path,title,kind,activity_cursor,messages_cursor) VALUES(?1,?2,?2,?3,'','','','','',?4,'watch',?5,?5)",
                    params![thread, run, status, title, cursor.map(|c| c as i64)],
                )?;
            }
        }
        db.execute("DELETE FROM held WHERE thread=?", [thread])?;
        Ok(())
    }
    /// A thread launched or forked through `t3_call` is a task like `delegate_task`'s.
    /// Returns the task hook's note (the job island it got), for the call's answer.
    pub(super) fn adopt(&self, thread: &str, run: Option<&str>, status: &str, selection: &Value, project: Option<&str>, title: Option<&str>, brief: &str) -> Result<String> {
        self.db.lock().unwrap().execute(
            "INSERT OR IGNORE INTO workers(thread,run,status,provider,family,model,project,path,title,kind) VALUES(?1,?2,?3,?4,'',?5,?6,'',?7,'task')",
            params![thread, run, status, selection["instanceId"].as_str().unwrap_or(""), selection["model"].as_str().unwrap_or(""), project.unwrap_or(""), title],
        )?;
        self.run_started(thread, run, title.unwrap_or("Task"), brief)
    }
    async fn emit(
        &self,
        id: &str,
        w: &Worker,
        kind: &str,
        text: &str,
        permit: &DeliveryPermit,
    ) -> Result<()> {
        self.emit_with_short(id, w, kind, text, None, permit).await
    }
    /// `emit` with the short form the outbox sends instead if the agent rejects `text` as too long.
    async fn emit_with_short(
        &self,
        id: &str,
        w: &Worker,
        kind: &str,
        text: &str,
        short: Option<&str>,
        permit: &DeliveryPermit,
    ) -> Result<()> {
        permit.check()?;
        // Outbox first: a crash between tables can never lose delivery.
        self.actions.enqueue_with_short(id, text, short, permit)?;
        self.db.lock().unwrap().execute(
            "INSERT OR IGNORE INTO notices VALUES(?1,?2,?3,?4)",
            params![id, w.thread, w.run, kind],
        )?;
        self.actions.drain(permit)
    }
    /// Retain every message item of the run in full; returns the thread's title and the run's last assistant reply,
    /// preceded by the last replies of the withheld turns in `carry` that came before it (`with_earlier`).
    async fn collect_final(&self, w: &Worker, carry: &[String], permit: &DeliveryPermit) -> Result<Final> {
        let mut last = Final::default();
        let Some(run) = &w.run else { return Ok(last) };
        let mut args = json!({"threadId":w.thread,"view":"messages","limit":1,"maxCharsPerItem":4000,"runLimit":1});
        // A watched thread can be long (the user's own): its run's messages are near the end.
        if let Some(start) = self.db.lock().unwrap().query_row("SELECT messages_cursor FROM workers WHERE thread=?", [&w.thread], |r| r.get::<_, Option<i64>>(0)).optional()?.flatten() {
            args["afterPosition"] = json!(start);
        }
        let mut text = String::new();
        let mut tracked: Option<String> = None;
        let mut finished = false;
        // This run's first message, and each withheld run seen: its first message and last reply, in thread order.
        let mut first: Option<i64> = None;
        let mut earlier: Vec<(String, i64, Option<String>)> = vec![];
        // islands1204: when T3 recorded this run's last reply (ms), and whether the run is the thread's latest.
        let mut reply_at: Option<u64> = None;
        let mut latest: Option<bool> = None;
        let mut run_start: Option<u64> = None;
        for _ in 0..10000 {
            permit.check()?;
            // A read of the rest of one item (`itemId`) answers `hasMore: false` whatever follows it (night pass 3,
            // 21 Oct 04:00: a 6 KB brief ended the collection at the first item, so the notice had "no reply text").
            let one_item = args.get("itemId").is_some();
            let r = self.client.call("t3_thread_read", args.clone()).await?;
            if last.title.is_none() {
                last.title = r["thread"]["title"].as_str().map(str::to_owned);
            }
            if last.models.is_none() {
                last.models = agent::downgrade::served_of(&r, run);
            }
            if latest.is_none() {
                latest = r["thread"]["latestRunId"].as_str().map(|l| l == run.as_str());
            }
            if run_start.is_none() {
                run_start = r["recentRuns"].as_array().into_iter().flatten().find(|x| x["runId"] == run.as_str())
                    .and_then(|x| x["startedAt"].as_str().or(x["requestedAt"].as_str())).and_then(at).map(|n| (n / 1_000_000).max(0) as u64);
            }
            let Some(item) = r["items"].as_array().and_then(|a| a.first()) else {
                finished = true;
                break;
            };
            let of = item["runId"].as_str().unwrap_or("");
            let mine = of == run.as_str();
            let carried = !mine && carry.iter().any(|c| c == of);
            if mine || carried {
                if tracked.as_deref() != item["itemId"].as_str() {
                    text.clear();
                }
                tracked = item["itemId"].as_str().map(str::to_owned);
                text.push_str(item["text"].as_str().unwrap_or(""));
                ensure!(text.len() <= 16 * 1024 * 1024, "T3 final item exceeds retention bound; inspect the task manually");
            }
            if item["textTruncated"] == true {
                args["itemId"] = item["itemId"].clone();
                let next = item["nextTextOffset"].as_u64().context("truncated final result has no offset")?;
                ensure!(args["textOffset"].as_u64().is_none_or(|n| next > n), "T3 text cursor made no progress");
                args["textOffset"] = json!(next);
                continue;
            }
            let position = item["position"].as_i64().unwrap_or(i64::MAX);
            if mine {
                first.get_or_insert(position);
                self.db.lock().unwrap().execute(
                    "INSERT OR REPLACE INTO final_items VALUES(?1,?2,?3,?4)",
                    params![w.thread, run, item["itemId"].as_str(), text],
                )?;
                if item["type"] == "assistant_message" {
                    last.reply = Some(text.clone());
                    reply_at = item["updatedAt"].as_str().and_then(at).map(|n| (n / 1_000_000).max(0) as u64);
                }
            } else if carried {
                let at = match earlier.iter().position(|(r, _, _)| r == of) {
                    Some(at) => at,
                    None => {
                        earlier.push((of.to_owned(), position, None));
                        earlier.len() - 1
                    }
                };
                if item["type"] == "assistant_message" {
                    earlier[at].2 = Some(text.clone());
                }
            }
            text.clear();
            tracked = None;
            args.as_object_mut().unwrap().remove("itemId");
            args.as_object_mut().unwrap().remove("textOffset");
            args["afterPosition"] = item["position"].clone();
            if !one_item && r["hasMore"] != true {
                finished = true;
                break;
            }
        }
        ensure!(finished, "T3_FINAL_INCOMPLETE: collection bound reached; read the task before accepting it");
        // Carried: withheld turns before this run (a later one waits for its own successor's notice), and any without
        // a message at all (a queued turn cancelled before it started).
        let before = |p: i64| first.is_none_or(|f| p < f);
        last.carried = carry.iter().filter(|c| earlier.iter().find(|(r, _, _)| r == *c).is_none_or(|(_, p, _)| before(*p))).cloned().collect();
        let replies: Vec<String> = earlier.into_iter().filter(|(_, p, _)| before(*p)).filter_map(|(_, _, reply)| reply).collect();
        // islands1204: the session's own final words, when its turn ended after the last reply T3 recorded for this
        // run (T3 ended the run early and dropped the rest of the turn: a report's path, seen live). Only
        // for the thread's latest run, so a later run's result never stands in for an earlier one's.
        // Only a completed run (a failed one's notice and its failover read its own words), and only words after the
        // run started.
        if latest == Some(true) && w.status == "completed" && run_start.is_some() {
            let after = reply_at.map(|r| r + 1000).unwrap_or(0).max(run_start.unwrap_or(0));
            if let Some(words) = self.session(&w.thread).as_ref().and_then(|s| s.result_after(after).map(str::to_owned)) {
                if last.reply.as_deref().map(str::trim) != Some(words.trim()) {
                    eprintln!("t3: {} run {run}: the session's final words came after T3's last reply; they are the result", w.thread);
                    last.reply = Some(words);
                }
            }
        }
        last.own = last.reply.clone();
        last.earlier = replies.clone();
        last.reply = with_earlier(&replies, last.reply);
        Ok(last)
    }
    /// The finished notice of a run, once. `still`: what it still waits on (`text::still`: sub-agents past
    /// `SUBAGENT_HOLD_MS`, background work past `BACKGROUND_HOLD_MS`). `keep`: a watched thread stays followed after
    /// the notice (its sub-agents still run, so the turn that reads them is still the answer to Heimdall's message).
    async fn terminal_notice(&self, w: &Worker, state: &str, still: Option<&str>, keep: bool, permit: &DeliveryPermit) -> Result<()> {
        self.terminal_notice_as(w, state, still, keep, None, permit).await
    }
    /// `terminal_notice` under its own id (`key`, the heartbeat's second delivery) or the run's usual one.
    async fn terminal_notice_as(&self, w: &Worker, state: &str, still: Option<&str>, keep: bool, key: Option<String>, permit: &DeliveryPermit) -> Result<()> {
        let Some(run) = &w.run else { return Ok(()) };
        let usual = key.is_none();
        let key = key.unwrap_or_else(|| format!("terminal:{}:{run}:{state}", w.thread));
        // A sign-in failure waiting for its retry: withheld, its reply rides in the task's next notice.
        let waits: Option<String> = self.db.lock().unwrap().query_row("SELECT kind FROM notices WHERE id=?", [&key], |r| r.get(0)).optional()?;
        if matches!(waits.as_deref(), Some("auth-retry" | "failover")) {
            return Ok(());
        }
        let kind = self.kind(&w.thread)?;
        // Heimdall's own interrupt or archive (task_cancel, t3_call): the ending is not news (day review T3).
        if matches!(state, "interrupted" | "cancelled") && self.quiet(&w.thread)? {
            self.db.lock().unwrap().execute("INSERT OR IGNORE INTO notices VALUES(?1,?2,?3,'quiet')", params![key, w.thread, run])?;
            self.db.lock().unwrap().execute("DELETE FROM withheld WHERE thread=? AND run=?", params![w.thread, run])?;
            self.unwatch(&w.thread, &kind)?;
            return Ok(());
        }
        self.db.lock().unwrap().execute("INSERT OR IGNORE INTO pending_finals VALUES(?,?,?)", params![w.thread, run, state])?;
        let delivered = self.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM notices WHERE id=?)", [&key], |r| r.get::<_, bool>(0))?;
        let mut carried = vec![];
        let mut emitted = Ok(());
        if !delivered {
            // Earlier turns of this thread that a later one superseded without a notice: their replies come first.
            let carry: Vec<String> = self
                .db
                .lock()
                .unwrap()
                .prepare("SELECT run FROM withheld WHERE thread=?1 AND run!=?2")?
                .query_map(params![w.thread, run], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let last = permit.run(self.collect_final(w, &carry, permit)).await?;
            // ---- night1130 accounts-routing ---- a turn that finished on an account seen dead: it answers again, and
            // Heimdall routes there again (bug note 2026-11-30T12-00-06: it comes back by itself).
            if state == "completed" && last.own.as_deref().is_none_or(|t| agent::accounts::gone_reason(t).is_none()) {
                let provider: Option<String> = self.db.lock().unwrap().query_row("SELECT provider FROM workers WHERE thread=?", [&w.thread], |r| r.get(0)).optional()?.flatten();
                if let Some(p) = provider { agent::accounts::back(&p); }
            }
            let mut still = still.map(str::to_owned);
            // Bug note 2026-11-06T12-26-36: a usage limit moves the task to an account with quota (`failover_moves`);
            // not news yet, like the sign-in retry below.
            let failover = if kind == "task" && usual { self.failover_step(&w.thread, run, state, last.own.as_deref()).await? } else { FailStep::None };
            match failover {
                FailStep::Move => {
                    self.db.lock().unwrap().execute("INSERT OR IGNORE INTO notices VALUES(?1,?2,?3,'failover')", params![key, w.thread, run])?;
                    self.db.lock().unwrap().execute("INSERT OR IGNORE INTO withheld VALUES(?,?)", params![w.thread, run])?;
                    self.db.lock().unwrap().execute("DELETE FROM pending_finals WHERE thread=? AND run=?", params![w.thread, run])?;
                    return Ok(());
                }
                FailStep::Report(line) => still = Some(still.map_or(line.clone(), |s| format!("{s} {line}"))),
                FailStep::None => {}
            }
            if kind == "task" && usual {
                match self.auth_episode(&w.thread, run, state, last.own.as_deref())? {
                    AuthStep::Retry => {
                        // Not news yet: the one automatic retry goes out at `due_ms` (`auth_retries`); this turn's reply
                        // (and the earlier ones it would have carried) ride in the next notice.
                        self.db.lock().unwrap().execute("INSERT OR IGNORE INTO notices VALUES(?1,?2,?3,'auth-retry')", params![key, w.thread, run])?;
                        self.db.lock().unwrap().execute("INSERT OR IGNORE INTO withheld VALUES(?,?)", params![w.thread, run])?;
                        self.db.lock().unwrap().execute("DELETE FROM pending_finals WHERE thread=? AND run=?", params![w.thread, run])?;
                        return Ok(());
                    }
                    AuthStep::Report(line) => still = Some(still.map_or(line.clone(), |s| format!("{s} {line}"))),
                    AuthStep::None => {}
                }
            }
            // Bug note 2026-11-18T15-03-35: background work killed since the last notice is said plainly ("completed,
            // closes itself" went out at 14:48 for a task whose bench had been killed at 14:47), and with it named the
            // task does not close itself (`still` is set).
            let killed = self.killed_line(&w.thread)?;
            if let Some((line, _)) = &killed {
                still = Some(still.map_or(line.clone(), |s| format!("{s} {line}")));
            }
            // Bug note 2026-11-12T00-19-55: a turn after one kept open for delegated tasks decides afresh; the cleared mark
            // that keeping set goes (not one the user set by closing its island since).
            if kind == "task" {
                let db = self.db.lock().unwrap();
                db.execute("DELETE FROM cleared WHERE thread=?1 AND ms=(SELECT ms FROM kept_for_children WHERE thread=?1)", [&w.thread])?;
                db.execute("DELETE FROM kept_for_children WHERE thread=?", [&w.thread])?;
            }
            // Crewmates (crew.rs): every result goes into the crew's history; a routine one (from a schedule or a
            // project's own tool) and a first failure Heimdall resumes by itself reach the agent only in the digest.
            let crewmate = if kind == "task" && usual { self.crewmate_of(&w.thread) } else { None };
            if crewmate.is_some() {
                let reply = last.own.as_deref().or(last.reply.as_deref());
                // Bug note 2026-11-15T22-53-59: a turn T3 itself started (no message did), with only an interim waiting
                // line, and only such turns carried, wakes nobody (`Crew::on_result`).
                let started = |r: &str| -> Result<bool> {
                    let kind: Option<String> = self.db.lock().unwrap().query_row("SELECT kind FROM run_starts WHERE thread=? AND run=?", params![w.thread, r], |x| x.get(0)).optional()?;
                    Ok(kind.is_some_and(|k| k != "user_message"))
                };
                let mut interim = state == "completed" && last.own.as_deref().is_some_and(crate::text::interim) && last.earlier.iter().all(|r| crate::text::interim(r)) && started(run)?;
                for c in &last.carried {
                    interim = interim && started(c)?;
                }
                let quiet = self.crew().map(|c| c.on_result(&w.thread, run, state, reply, still.as_deref(), &last.carried, interim)).unwrap_or(false);
                if quiet {
                    if let Some((_, ids)) = &killed {
                        self.killed_said(&w.thread, ids)?;
                    }
                    let db = self.db.lock().unwrap();
                    db.execute("INSERT OR IGNORE INTO notices VALUES(?1,?2,?3,'crew')", params![key, w.thread, run])?;
                    for done in last.carried.iter().chain([run]) {
                        db.execute("DELETE FROM withheld WHERE thread=? AND run=?", params![w.thread, done])?;
                    }
                    db.execute("DELETE FROM pending_finals WHERE thread=? AND run=?", params![w.thread, run])?;
                    drop(db);
                    // Bug note 2026-12-05T18-37-42: a crewmate turn that ended and went to the crew's history (a routine
                    // or interim result) has nothing more to tell: its job island goes as after a delivered result. A
                    // failure the next pass resumes is not over.
                    if state == "completed" {
                        let hook = self.result_hook.lock().unwrap().clone();
                        if let Some(h) = hook { h(&w.thread) }
                    }
                    return Ok(());
                }
            }
            // Lane S (night 10–11 Nov, proposal 1): a task closes itself when its final reply is delivered. A crewmate's
            // thread never does: it stays open between messages (the user, 16:07: "you never close him, you just steer him").
            let close = if kind == "task" && usual && !keep && crewmate.is_none() && state == "completed" && still.is_none() && *self.self_close.lock().unwrap() { self.closes_itself(&w.thread, last.own.as_deref().or(last.reply.as_deref())).await } else { None };
            // Bug note 2026-11-12T00-19-55: a task kept open for its delegated tasks says so instead.
            let close_waits = matches!(close, Some(Close::Waits));
            let (closed, kept) = match close {
                Some(Close::Closes) => (true, None),
                Some(Close::Kept(line)) => (false, Some(line)),
                Some(Close::Waits) | None => (false, None),
            };
            // ---- relay envelope (bug note 2026-11-21T20-25-31) ---- closing goes unsaid, so the unusual case is said.
            let waits = close_waits.then(crate::text::waits_open);
            let still = still.as_deref();
            carried = last.carried.clone();
            // The reply itself, whole: Heimdall never needs a read just to see the answer.
            let title = self.title(&w.thread, last.title.as_deref())?;
            let budget = self.actions.notice_budget();
            let (text, short) = if kind == "watch" {
                (
                    crate::text::watched(&w.thread, title.as_deref(), state, last.reply.as_deref(), budget, still),
                    crate::text::watched(&w.thread, title.as_deref(), state, last.reply.as_deref(), 0, still),
                )
            } else {
                (
                    crate::text::finished_with(&w.thread, title.as_deref(), state, last.reply.as_deref(), budget, still),
                    crate::text::finished_with(&w.thread, title.as_deref(), state, last.reply.as_deref(), 0, still),
                )
            };
            // Bug note 2026-11-12T00-19-55: the kept task's line after its reply (a closed one says nothing: the prompt's rule).
            let (text, short) = match kept.as_deref().or(waits.as_deref()) {
                Some(line) => (crate::text::with_line(&text, line), crate::text::with_line(&short, line)),
                None => (text, short),
            };
            // ---- downgrade (bug note 2026-11-14T17-22-39): a task T3 ran on another model than it was started on ----
            let downgrade = last.models.as_ref().filter(|(asked, served)| !agent::downgrade::same(asked, served)).map(|(asked, served)| agent::downgrade::worker_line(asked, served));
            let (text, short) = match &downgrade {
                Some(line) => (crate::text::with_line(&text, line), crate::text::with_line(&short, line)),
                None => (text, short),
            };
            // ---- end downgrade ----
            // ---- already told (bug note 2026-11-14T09-16-42): what the user already heard of this task ----
            let (text, short) = match self.told_annotation(&w.thread, title.as_deref(), state, last.reply.as_deref())? {
                crate::told::Told::New => (text, short),
                crate::told::Told::Heard(line) => (crate::text::with_line(&text, &line), crate::text::with_line(&short, &line)),
                // Review 19 Nov (S1): "nothing new" replaces the restated reply only; what this turn adds beside it (a
                // killed command, a sign-in or failover line, what still runs, the close or kept line, a model downgrade)
                // is still said.
                crate::told::Told::NothingNew(notice) => {
                    let extra: Vec<&str> = still.into_iter().chain(kept.as_deref().or(waits.as_deref())).chain(downgrade.as_deref()).collect();
                    let notice = extra.iter().fold(notice, |n, line| crate::text::with_line(&n, line));
                    (notice.clone(), notice)
                }
            };
            // ---- end already told ----
            // Written to the outbox and recorded as sent before the delivery is tried: a delivery that fails now goes
            // out from the outbox later. The turns it carries are retired once it is delivered: at once, or by
            // `retire_carried` when the outbox (or the heartbeat's resend, which carries them again) delivers it
            // (night pass 3, 21 Oct 04:00:52: an unacknowledged delivery left runs 1-24 of the night pass in
            // `withheld` for good).
            emitted = self.emit_with_short(&key, w, "terminal", &text, Some(&short), permit).await;
            let recorded = self.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM notices WHERE id=?)", [&key], |r| r.get::<_, bool>(0))?;
            if !recorded {
                return emitted;
            }
            // Merged review N8: a task left open for his answer is named again at a restart (`restart_notice`). An
            // existing table, so an older build reads the store as before.
            if waits.is_some() {
                self.db.lock().unwrap().execute("INSERT OR REPLACE INTO observer_meta VALUES(?1,?2)", params![format!("waits:{}", w.thread), run])?;
            }
            // Review 19 Nov (S1): marked said only once delivered; a failed delivery waits for the outbox's.
            if let Some((_, ids)) = &killed {
                if emitted.is_ok() { self.killed_said(&w.thread, ids)? } else { self.killed_waits(&key, &w.thread, ids)? }
            }
            // Bug note 2026-11-14T09-16-42: the result reached Heimdall; the next reply that speaks of it is what the user heard.
            if emitted.is_ok() && kind == "task" {
                if let Err(e) = self.told_result_delivered(&w.thread, title.as_deref(), last.reply.as_deref()) { eprintln!("t3: told record not kept: {e:#}"); }
            }
            // Bug note 2026-11-13T12-27-46: the result reached Heimdall; its job island may leave after a short grace.
            if emitted.is_ok() {
                let hook = self.result_hook.lock().unwrap().clone();
                if let Some(h) = hook { h(&w.thread) }
            }
            // The background commands this notice names as still running (or unchecked): Heimdall has heard of them,
            // so later turns that wait only on them are progress (`repeat`, bug note 22-19-38).
            if let Some(still) = still {
                let db = self.db.lock().unwrap();
                let rows: Vec<(String, String)> = db
                    .prepare("SELECT id,label FROM children WHERE thread=? AND kind='background'")?
                    .query_map([&w.thread], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                // Whole items of the notice's lists only (": a; b."), so a short label inside a longer one is not named.
                let named = |label: &str| [": ", "; "].iter().any(|a| [";", "."].iter().any(|b| still.contains(&format!("{a}{label}{b}"))));
                for (id, label) in rows.iter().filter(|(_, label)| !label.is_empty() && named(label)) {
                    db.execute("UPDATE children SET noticed_ms=? WHERE thread=? AND id=?", params![crate::now_ms() as i64, w.thread, id])?;
                    if label.starts_with("monitor \"") {
                        db.execute("INSERT OR REPLACE INTO watch_notices VALUES(?,?,?)", params![w.thread, label, crate::now_ms() as i64])?;
                    }
                }
            }
            // Lane S: delivered now, so it closes: archived at once when nothing of it runs (`archive_if_finished`, the
            // cleared-island rule), else by a later pass once it is (`archive_cleared`). A delivery that failed leaves it
            // open, so the outbox and the heartbeat still have a task to bring the result for.
            if closed && emitted.is_ok() {
                self.close_delivered(&w.thread, run).await;
            }
            if kept.is_some() && emitted.is_ok() {
                self.kept_open(&w.thread);
            }
            if emitted.is_err() {
                let db = self.db.lock().unwrap();
                for done in &carried {
                    db.execute("INSERT OR IGNORE INTO carried VALUES(?1,?2,?3)", params![key, w.thread, done])?;
                }
                carried.clear();
            }
        }
        for done in carried.iter().chain([run]) {
            self.db.lock().unwrap().execute("DELETE FROM withheld WHERE thread=? AND run=?", params![w.thread, done])?;
        }
        self.db.lock().unwrap().execute("DELETE FROM pending_finals WHERE thread=? AND run=?", params![w.thread, run])?;
        self.actions.monitor_failure(&format!("{}:{run}", w.thread), false)?;
        if !keep && kind == "watch" {
            // Still followed for the thread's own follow-up runs (`TRAIL_MS`); a notice sent now restarts the time.
            let until = (crate::now_ms() + *self.trail.lock().unwrap()) as i64;
            self.db.lock().unwrap().execute(
                "UPDATE workers SET trail_until=?1,trail_run=?2 WHERE thread=?3 AND kind='watch' AND (?4 OR trail_until IS NULL)",
                params![until, run, w.thread, !delivered],
            )?;
        }
        emitted
    }
    // ---- Lane S (night 10–11 Nov, proposal 1): tasks that close themselves. ----
    // The relay closed 254 of 363 delivered tasks with task_cancel ("Delivered."), 79 of them a step on their own.
    // A task whose run completed with nothing of it still open (no sub-agent or background work named, no question or
    // approval in T3) closes itself: once its final notice is delivered (which no longer says so: the prompt does) it is closed the
    // way an island the user cleared is (`clear_task`, `archive_if_finished`): archived only when T3 shows no run, question
    // or approval and none of its background work still runs, so nothing it started is cut off. A later message to it
    // unarchives it and starts a turn (`orchestrator::resend_archived`). Returns the notice's line, or None when it stays
    // open (something is open, or T3 could not be asked: then it stays as before, for task_cancel).
    async fn closes_itself(&self, thread: &str, reply: Option<&str>) -> Option<Close> {
        // Review 1111 S1: a reply that asks the user something or reports a staged build waits on him (`text::waits_on_user`).
        if reply.is_some_and(crate::text::waits_on_user) {
            return Some(Close::Waits);
        }
        if self.approval_wait(thread).ok()?.is_some() || self.background_open(thread).ok()? {
            return None;
        }
        if !crate::question_ids(&self.client, thread).await.ok()?.is_empty() {
            return None;
        }
        // Bug note 2026-11-12T00-19-55: tasks it started with T3's own delegate_task still run, and T3 wakes it when
        // they finish, but never once it is archived. So it stays open, its notice says what it waits on, and once delivered
        // it is marked cleared (`kept_open`): archived by a later pass once they are done and no turn of it runs, so a
        // child that ends without waking it (cancelled, deleted) leaves no task open for good.
        let live = self.live_delegated(thread).await.ok()?;
        if !live.is_empty() {
            return Some(Close::Kept(crate::text::waits_on_delegated(&live)));
        }
        // T3's own word (review 22 Nov S5): work Heimdall recorded nothing of. Unread, it stays open.
        if let Some(work) = self.held_in_t3(thread).await.ok()? {
            return Some(Close::Kept(crate::text::waits_on_held(&work)));
        }
        Some(Close::Closes)
    }
    /// Bug note 2026-11-12T00-19-55 (night 11–12 Nov): the titles of the tasks `thread` started with T3's own
    /// `delegate_task` (child threads `thread:delegated-task:…` whose `parentThreadId` is it) that are still live
    /// in T3. Their activity on the parent's timeline proves nothing: a lane continued by a message shows only
    /// "completed" items there, so the child threads' own status is asked (one list of live threads of the task's
    /// project, sub-agents included). T3 delivers a child's completion to its parent as a new turn only while the
    /// parent is not archived (`planDelegatedCompletionDelivery` disposes it otherwise; checked in T3's server, 12
    /// Nov): the integrator archived by its self-close at 23:04 was never woken when its lane finished at 00:01.
    async fn live_delegated(&self, thread: &str) -> Result<Vec<String>> {
        // Every project: delegate_task may start a child in another project than its parent's (`target.projectId`).
        let mut rows = vec![];
        let mut cursor = Value::Null;
        for _ in 0..5 {
            let mut args = json!({"allProjects":true,"statuses":crate::threads::ACTIVE,"limit":100,"includeSubagents":true});
            if !cursor.is_null() {
                args["cursor"] = cursor.clone();
            }
            let page = self.client.call("t3_thread_list", args).await?;
            rows.extend(page["threads"].as_array().context("T3 thread list missing")?.iter().cloned());
            cursor = page["nextCursor"].clone();
            if cursor.is_null() {
                break;
            }
        }
        Ok(rows
            .iter()
            .filter(|r| r["parentThreadId"] == thread && r["archived"] != true && crate::observer::delegated_child(r))
            .map(|r| crate::text::title(r["title"].as_str().unwrap_or("delegated task")))
            .collect())
    }
    /// The delivered half of `closes_itself`: the cleared mark, then the archive if nothing of it runs now.
    async fn close_delivered(&self, thread: &str, run: &str) {
        if let Err(e) = self.db.lock().unwrap().execute("INSERT OR REPLACE INTO cleared VALUES(?,?)", params![thread, crate::now_ms() as i64]) {
            eprintln!("t3: finished task {thread} not marked to close: {e:#}");
            return;
        }
        match self.archive_if_finished(thread, Some(run)).await {
            Ok(Some(title)) => {
                eprintln!("t3: finished task '{title}' ({thread}) closed itself with its delivered result");
                // Heimdall's own archive is not news.
                let _ = self.quiet_for(thread, 10 * 60 * 1000);
                self.changed.notify_one();
            }
            Ok(None) => eprintln!("t3: finished task {thread} closes once nothing of it runs"),
            Err(e) => eprintln!("t3: finished task {thread} not archived yet: {e:#}"),
        }
    }
    /// Bug note 2026-11-12T00-19-55: the delivered half of a task kept open for its delegated tasks: cleared, so
    /// `archive_cleared` closes it once they are done (`archive_if_finished` waits for them and `KEPT_QUIET_MS`).
    fn kept_open(&self, thread: &str) {
        let db = self.db.lock().unwrap();
        let now = crate::now_ms() as i64;
        if let Err(e) = db.execute("INSERT OR REPLACE INTO kept_for_children VALUES(?,?)", params![thread, now]).and_then(|_| db.execute("INSERT OR REPLACE INTO cleared VALUES(?,?)", params![thread, now])) {
            eprintln!("t3: finished task {thread} kept for its delegated tasks not marked to close: {e:#}");
        }
    }
    /// Whether finished tasks close themselves (on by default; `set_self_close`).
    pub fn set_self_close(&self, on: bool) {
        *self.self_close.lock().unwrap() = on;
    }
    // ---- end lane S ----
    /// Bug note 2026-10-24T23-34-21: what a task's finished turn means for a sign-in episode. A turn failing on its
    /// provider's sign-in (`text::auth_failure`) starts one: not reported, one automatic retry after `AUTH_RETRY_MS`;
    /// more such failures before that retry are the same episode. One after the retry is reported, saying the retry
    /// failed too and that more messages fail the same way. A turn that ends any other way ends the episode.
    fn auth_episode(&self, thread: &str, run: &str, state: &str, reply: Option<&str>) -> Result<AuthStep> {
        let now = crate::now_ms();
        let db = self.db.lock().unwrap();
        let row: Option<(i64, Option<i64>)> = db.query_row("SELECT failed_ms,retried_ms FROM auth_failures WHERE thread=?", [thread], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        // Only the turn's own last words, their first line: a progress reply quoting an API's "401 Unauthorized" is not
        // a sign-in failure of the task (review 27 Oct).
        let first = reply.and_then(|r| r.lines().map(str::trim).find(|l| !l.is_empty()));
        let Some(reason) = first.filter(|_| state == "failed").and_then(crate::text::auth_failure) else {
            if terminal(state) {
                db.execute("DELETE FROM auth_failures WHERE thread=?", [thread])?;
            }
            return Ok(AuthStep::None);
        };
        match row {
            Some((failed, retried)) if now.saturating_sub(failed as u64) < AUTH_EPISODE_MS => match retried {
                // Another turn failing the same way before the retry (T3's own turns fail at once, mcp:14c20ff4 runs 21-29):
                // the retry follows the latest.
                None => {
                    db.execute("UPDATE auth_failures SET run=? WHERE thread=?", params![run, thread])?;
                    Ok(AuthStep::Retry)
                }
                Some(at) => {
                    db.execute("UPDATE auth_failures SET failed_ms=?,run=? WHERE thread=?", params![now as i64, run, thread])?;
                    let ago = now.saturating_sub(at as u64) / 60_000;
                    Ok(AuthStep::Report(format!(
                        "It failed on its provider's sign-in again ({reason}) after Heimdall's one automatic retry {ago} min ago; every message to it fails the same way until that sign-in works again (the provider signed in again in T3), so send it nothing until then."
                    )))
                }
            },
            _ => {
                let due = now + *self.auth_retry.lock().unwrap();
                db.execute(
                    "INSERT OR REPLACE INTO auth_failures(thread,run,failed_ms,due_ms,retried_ms,reason) VALUES(?,?,?,?,NULL,?)",
                    params![thread, run, now as i64, due as i64, reason],
                )?;
                eprintln!("t3: {thread} run {run} failed on its sign-in ({reason}); one automatic retry in {} s", (due - now) / 1000);
                Ok(AuthStep::Retry)
            }
        }
    }
    /// The automatic retries that are due: one message each, idempotent by the failed run (`clientRequestId`). A task
    /// that is working again (a turn of its own started) needs none. A send that fails is tried on the next pass, and
    /// after `AUTH_EPISODE_MS` the failure is reported instead.
    async fn auth_retries(&self, permit: &DeliveryPermit) -> Result<()> {
        let now = crate::now_ms();
        let due: Vec<(String, String, i64)> = self
            .db
            .lock()
            .unwrap()
            // Due by the current `AUTH_RETRY_MS` after the first failure of the episode (tests shorten it).
            .prepare("SELECT thread,run,failed_ms FROM auth_failures WHERE retried_ms IS NULL AND failed_ms+?<=?")?
            .query_map(params![*self.auth_retry.lock().unwrap() as i64, now as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (thread, run, failed) in due {
            let current: Option<(Option<String>, String)> = self.db.lock().unwrap().query_row("SELECT run,status FROM workers WHERE thread=? AND kind='task' AND archived=0", [&thread], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            // Archived, or working again by itself (a later turn started or ended): no retry, the episode is over.
            if !current.as_ref().is_some_and(|(r, status)| r.as_deref() == Some(run.as_str()) && !crate::threads::ACTIVE.contains(&status.as_str())) {
                self.db.lock().unwrap().execute("DELETE FROM auth_failures WHERE thread=?", [&thread])?;
                continue;
            }
            let key: String = run.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' }).collect();
            let args = json!({"threadId": thread, "message": AUTH_RETRY_MESSAGE, "mode": "auto", "clientRequestId": format!("heimdall-auth-retry-{key}")});
            match permit.run(self.client.call("t3_thread_send", args)).await {
                Ok(r) => {
                    eprintln!("t3: {thread} retried once after its sign-in failure");
                    let db = self.db.lock().unwrap();
                    db.execute("UPDATE auth_failures SET retried_ms=? WHERE thread=?", params![now as i64, thread])?;
                    if let Some(next) = r["runId"].as_str() {
                        db.execute("UPDATE workers SET run=?,status=? WHERE thread=? AND kind='task'", params![next, r["status"].as_str().unwrap_or("running"), thread])?;
                        db.execute("INSERT OR IGNORE INTO sent_runs VALUES(?,?,?)", params![thread, next, now as i64])?;
                    }
                }
                Err(e) if now.saturating_sub(failed as u64) < AUTH_EPISODE_MS => eprintln!("t3: the automatic retry of {thread} did not go out ({e:#}); trying again on the next pass"),
                Err(e) => {
                    // Too long: the failure itself is the news.
                    self.db.lock().unwrap().execute("UPDATE auth_failures SET retried_ms=? WHERE thread=?", params![now as i64, thread])?;
                    let w = Worker { thread: thread.clone(), run: Some(run.clone()), status: "failed".into() };
                    let line = format!("It failed on its provider's sign-in and Heimdall's automatic retry could not be sent ({e:#}).");
                    self.terminal_notice_as(&w, "failed", Some(&line), false, Some(format!("terminal:{thread}:{run}:failed:auth")), permit).await?;
                }
            }
        }
        Ok(())
    }
    /// Bug note 2026-10-24T23-42-04: whether Heimdall's send to `thread` should wait (its turns fail on the sign-in),
    /// as the answer that says so.
    fn auth_cooldown(&self, thread: &str) -> Result<Option<String>> {
        let row: Option<(i64, Option<i64>, String)> = self
            .db
            .lock()
            .unwrap()
            .query_row("SELECT failed_ms,retried_ms,reason FROM auth_failures WHERE thread=?", [thread], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()?;
        let now = crate::now_ms();
        let cooldown = *self.auth_cooldown_ms.lock().unwrap();
        Ok(match row {
            // night1114 relay (bug note 2026-11-13T10-54-06): while the automatic retry is pending, a send goes through
            // and is that retry (`auth_retry_pending`); the user's restart at 10:48 was refused twice instead.
            Some((failed, Some(retried), reason)) if failed >= retried && now.saturating_sub(failed as u64) < cooldown => Some(format!(
                "NOT_SENT: thread {thread} failed on its sign-in again after Heimdall's automatic retry ({reason}); a message now fails the same way. Send after {} min, once its provider is signed in again in T3.",
                (failed as u64 + cooldown).saturating_sub(now).div_ceil(60_000)
            )),
            _ => None,
        })
    }
    // A send is the pending sign-in retry (bug note 2026-11-13T10-54-06)
    /// The sign-in failure whose automatic retry is still pending for `thread`, if any: a send now goes out as that retry.
    fn auth_retry_pending(&self, thread: &str) -> Result<Option<String>> {
        Ok(self.db.lock().unwrap().query_row("SELECT reason FROM auth_failures WHERE thread=? AND retried_ms IS NULL", [thread], |r| r.get::<_, String>(0)).optional()?)
    }
    /// A send is about to go out while the retry is pending: it becomes the retry, marked BEFORE it goes out so the turn
    /// watcher reads its failure as the retry failing (review: a sign-in turn fails within the send's own round trips).
    /// A replayed operation sent nothing new: `false`, nothing marked.
    fn auth_retry_take(&self, thread: &str, op: &str) -> Result<bool> {
        let db = self.db.lock().unwrap();
        let replay = db.query_row("SELECT EXISTS(SELECT 1 FROM operations WHERE id=?)", [op], |r| r.get::<_, bool>(0))?;
        if replay { return Ok(false); }
        Ok(db.execute("UPDATE auth_failures SET retried_ms=? WHERE thread=? AND retried_ms IS NULL", params![crate::now_ms() as i64, thread])? > 0)
    }
    /// The send's result, telling the caller it was the retry; a send that failed gives the automatic retry back.
    fn auth_retry_sent(&self, retry: Option<(String, String)>, sent: Result<String>) -> Result<String> {
        let Some((thread, reason)) = retry else { return sent };
        match sent {
            Ok(text) => {
                eprintln!("t3: {thread} retried by a send after its sign-in failure; the automatic retry is off");
                Ok(text + &format!("\nIts last turn had failed on its sign-in ({reason}); this message is its retry, so Heimdall's automatic retry is off. If it fails the same way, its provider needs signing in again in T3."))
            }
            Err(e) => {
                self.db.lock().unwrap().execute("UPDATE auth_failures SET retried_ms=NULL WHERE thread=?", [&thread])?;
                Err(e)
            }
        }
    }
    // ---- account failover (bug note 2026-11-06T12-26-36) ----
    /// The accounts' reading through the app's hook, on a blocking thread (a fresh reading may run the quota script).
    async fn read_accounts(&self, wait: bool) -> Option<std::result::Result<Vec<agent::accounts::AccountQuota>, String>> {
        let hook = self.accounts.lock().unwrap().clone()?;
        Some(tokio::task::spawn_blocking(move || hook(wait)).await.unwrap_or_else(|e| Err(format!("the quota read stopped: {e}"))))
    }
    /// Accounts Heimdall saw hit a limit, with when that ends.
    fn spent_accounts(&self) -> Result<Vec<(String, u64)>> {
        Ok(self.db.lock().unwrap().prepare("SELECT instance,until_ms FROM spent_accounts")?.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64)))?.collect::<rusqlite::Result<_>>()?)
    }
    /// A task's turn that failed on a usage limit (`failover::usage_limit`, its last words' first line): the account
    /// is recorded as spent until it resets, and the task moves (`FailStep::Move`, done by `failover_moves`) to the
    /// account `failover::choose` names, unless the failover is off, the task already moved since that limit
    /// (`failover::may_move`), or no account has quota left (then the notice says why it stayed).
    async fn failover_step(&self, thread: &str, run: &str, state: &str, reply: Option<&str>) -> Result<FailStep> {
        // ---- t3native ---- a crewmate's thread is moved by the relay-only harness engine (another Claude account, then
        // Codex or Grok): one owner of a crew thread's account moves (integration review 21 Nov, F05).
        if cfg!(feature = "relay-only") && self.crewmate_of(thread).is_some() {
            return Ok(FailStep::None);
        }
        let first = reply.and_then(|r| r.lines().map(str::trim).find(|l| !l.is_empty()));
        // ---- night1130 accounts-routing ---- bug notes 2026-11-30T09-43-35, 12-00-06: a lapsed payment moves the task
        // like a usage limit, and the account is skipped from now on (`agent::accounts::mark_gone`, told once); a lost
        // sign-in only marks it (the thread's own retry is `auth_episode`'s).
        let gone = first.filter(|_| state == "failed").and_then(agent::accounts::gone_reason);
        let window = match (first.filter(|_| state == "failed").and_then(crate::failover::usage_limit), gone) {
            (Some(window), _) => window,
            (None, Some(reason @ (agent::accounts::GoneReason::Billing | agent::accounts::GoneReason::SignIn))) => {
                // Marked whether or not the task can move (the failover may be off).
                let provider: Option<String> = self.db.lock().unwrap().query_row("SELECT provider FROM workers WHERE thread=?", [thread], |r| r.get(0)).optional()?.flatten();
                if let Some(p) = provider.filter(|p| !p.is_empty()) {
                    agent::accounts::mark_gone(&p, reason, first.unwrap_or(""), None, crate::now_ms());
                }
                if reason == agent::accounts::GoneReason::SignIn { return Ok(FailStep::None) }
                crate::failover::BILLING
            }
            _ => return Ok(FailStep::None),
        };
        let billing = window == crate::failover::BILLING;
        // ---- end night1130 accounts-routing ----
        // A notice tried again after the plan was made: the plan stands.
        let planned = self.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM task_failovers WHERE thread=? AND run=?)", params![thread, run], |r| r.get::<_, bool>(0))?;
        if planned {
            return Ok(FailStep::Move);
        }
        let Some(reading) = self.read_accounts(true).await else { return Ok(FailStep::None) };
        if reading.as_ref().err().is_some_and(|e| e == ACCOUNTS_OFF) {
            return Ok(FailStep::None);
        }
        let shell = self.client.call("t3_thread_read", json!({"threadId":thread,"limit":1,"maxCharsPerItem":1,"runLimit":1})).await?;
        let (provider, model): (String, String) = self.db.lock().unwrap().query_row("SELECT provider,model FROM workers WHERE thread=?", [thread], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let from = shell["thread"]["providerInstanceId"].as_str().filter(|s| !s.is_empty()).map_or(provider, str::to_owned);
        let model = shell["thread"]["model"].as_str().filter(|s| !s.is_empty()).map_or(model, str::to_owned);
        let now = crate::now_ms();
        let accounts = reading.as_ref().map(Vec::clone).unwrap_or_default();
        // Codex says "You've hit your usage limit" too: only a Claude thread's limit moves it (night review H2, 6 Nov).
        if !crate::failover::is_claude(&from, &accounts) {
            return Ok(FailStep::None);
        }
        let until = if billing {
            agent::accounts::mark_gone(&from, agent::accounts::GoneReason::Billing, first.unwrap_or(""), None, now);
            now + agent::accounts::GONE_RECHECK_MS
        } else {
            let until = crate::failover::back_ms(&from, &accounts, reply.unwrap_or(""), now);
            self.db.lock().unwrap().execute(
                "INSERT INTO spent_accounts VALUES(?1,?2) ON CONFLICT(instance) DO UPDATE SET until_ms=MAX(until_ms,?2)",
                params![from, until as i64],
            )?;
            until
        };
        let cause = crate::failover::stop_cause(window, &from);
        if let Err(why) = reading {
            return Ok(FailStep::Report(format!("It stopped on {cause}; Heimdall could not read the other accounts' quota ({why}), so it did not move it.")));
        }
        // Only plans that moved or still may: a dropped plan or a give-up has `until_ms` 0 (night review H1, 6 Nov).
        let last: Option<i64> = self.db.lock().unwrap().query_row("SELECT MAX(until_ms) FROM task_failovers WHERE thread=? AND until_ms>0", [thread], |r| r.get(0))?;
        if !crate::failover::may_move(last.map(|u| u as u64), now) {
            return Ok(FailStep::Report(format!(
                "It stopped on {cause} after Heimdall had already moved it once since the last limit; it was not moved again (one move per limit reset)."
            )));
        }
        let may = |i: &str| agent::accounts::routable(i, now);
        let Some(to) = crate::failover::choose(&from, &accounts, &self.spent_accounts()?, now, &may) else {
            let why = if accounts.iter().any(|a| a.kind == agent::accounts::Kind::Claude && a.instance != from && may(&a.instance)) { "no other allowed Claude account has quota left" } else { "no other Claude account Heimdall may use is in the quota reading" };
            return Ok(FailStep::Report(format!("It stopped on {cause}; {why}, so Heimdall did not move it.")));
        };
        self.db.lock().unwrap().execute(
            "INSERT OR IGNORE INTO task_failovers(thread,run,from_instance,to_instance,model,limit_window,at_ms,until_ms,sent_ms) VALUES(?,?,?,?,?,?,?,?,NULL)",
            params![thread, run, from, to, model, window, now as i64, until as i64],
        )?;
        eprintln!("t3: {thread} run {run} failed on {from}'s {window} limit; moving it to {to}");
        Ok(FailStep::Move)
    }
    /// The moves `failover_step` planned: the thread is put on the other account (`t3_thread_configure`
    /// `modelSelection`, the relay's own call at 12:26) and resumed with `failover::resume_message`, idempotent by the
    /// failed run. Then one quiet notice says what moved: context for the agent (no wake) and an island notice for
    /// The user. A task that is working again by itself, or archived, needs no move. A move that cannot be made is retried
    /// on the next pass and reported as the failure after `failover::GIVE_UP_MS`.
    async fn failover_moves(&self, permit: &DeliveryPermit) -> Result<()> {
        type Due = (String, String, String, String, String, String, i64);
        let due: Vec<Due> = self
            .db
            .lock()
            .unwrap()
            .prepare("SELECT thread,run,from_instance,to_instance,model,limit_window,at_ms FROM task_failovers WHERE sent_ms IS NULL")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (thread, run, from, to, model, window, at) in due {
            let now = crate::now_ms();
            let current: Option<(Option<String>, String)> = self.db.lock().unwrap().query_row("SELECT run,status FROM workers WHERE thread=? AND kind='task' AND archived=0", [&thread], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            if !current.as_ref().is_some_and(|(r, status)| r.as_deref() == Some(run.as_str()) && !crate::threads::ACTIVE.contains(&status.as_str())) {
                // Archived, or moved and resumed by someone else meanwhile: nothing to do. No move was made, so the plan
                // never holds back a later one (`until_ms` 0).
                self.db.lock().unwrap().execute("UPDATE task_failovers SET sent_ms=?,until_ms=0 WHERE thread=? AND run=?", params![now as i64, thread, run])?;
                continue;
            }
            // Bug note 2026-11-18T15-03-35: the move restarts the task's session and would kill its background work; it
            // waits for that work to end, and past `GIVE_UP_MS` the limit is reported instead (a later failed turn plans
            // the move again).
            if let Some(work) = self.work_a_move_kills_now(&thread).await? {
                if now.saturating_sub(at as u64) < crate::failover::GIVE_UP_MS {
                    eprintln!("t3: {thread} waits to move to {to}: its work still runs ({work})");
                    continue;
                }
                self.db.lock().unwrap().execute("UPDATE task_failovers SET sent_ms=?,until_ms=0 WHERE thread=? AND run=?", params![now as i64, thread, run])?;
                let w = Worker { thread: thread.clone(), run: Some(run.clone()), status: "failed".into() };
                let line = format!(
                    "It stopped on {}; Heimdall did not move it to {}, because a move restarts its session and would kill what still runs there: {work}.",
                    crate::failover::stop_cause(&window, &from),
                    crate::failover::account_name(&to)
                );
                self.terminal_notice_as(&w, "failed", Some(&line), false, Some(format!("terminal:{thread}:{run}:failed:failover")), permit).await?;
                continue;
            }
            let key: String = run.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' }).collect();
            let message = crate::failover::resume_message(&window, &from, &to);
            // The task's own options (its effort) go with it: a selection without them would resume at the default
            // (night review, 6 Nov). delegate_task's result keeps the options it launched with.
            let options: Option<Value> = self
                .db
                .lock()
                .unwrap()
                .query_row("SELECT result FROM operations WHERE kind='delegate_task' AND json_extract(result,'$.task_id')=? ORDER BY rowid DESC LIMIT 1", [&thread], |r| r.get::<_, Option<String>>(0))
                .optional()?
                .flatten()
                .and_then(|r| serde_json::from_str::<Value>(&r).ok())
                .map(|r| r["options"].clone())
                .filter(|o| o.as_object().is_some_and(|o| !o.is_empty()));
            let mut selection = json!({"instanceId": to, "model": model});
            if let Some(options) = options {
                selection["options"] = options;
            }
            let moved = async {
                // night1126 crew-switchover: children stopped on the spent account no longer block the move.
                self.configure_freeing(&thread, &selection).await?;
                self.client.call("t3_thread_send", json!({"threadId": thread, "message": message, "mode": "auto", "clientRequestId": format!("heimdall-failover-{key}")})).await
            };
            match permit.run(moved).await {
                Ok(r) => {
                    eprintln!("t3: {thread} moved from {from} to {to} after its {window} limit, and resumed");
                    let next = r["runId"].as_str().map(str::to_owned);
                    {
                        let db = self.db.lock().unwrap();
                        db.execute("UPDATE task_failovers SET sent_ms=? WHERE thread=? AND run=?", params![now as i64, thread, run])?;
                        db.execute("UPDATE workers SET provider=? WHERE thread=?", params![to, thread])?;
                        if let Some(next) = &next {
                            db.execute("UPDATE workers SET run=?,status=? WHERE thread=? AND kind='task'", params![next, r["status"].as_str().unwrap_or("running"), thread])?;
                            db.execute("INSERT OR IGNORE INTO sent_runs VALUES(?,?,?)", params![thread, next, now as i64])?;
                        }
                    }
                    let title = crate::text::title(&self.task_title(&thread).unwrap_or_default());
                    let (a, b) = (crate::failover::account_name(&from), crate::failover::account_name(&to));
                    let cause = crate::failover::stop_cause(&window, &from);
                    let text = format!("Task '{title}' ({thread}) stopped on {cause}; Heimdall moved it to {b} and resumed it there. Nothing to do.");
                    let w = Worker { thread: thread.clone(), run: next, status: "running".into() };
                    self.emit(&format!("{FAILOVER_NOTICE}{thread}:{run}"), &w, "failover", &text, permit).await?;
                    let _ = self.actions.notice(&format!("{FAILOVER_NOTICE}island:{thread}:{run}"), &format!("'{title}' moved to {b} ({})", if window == crate::failover::BILLING { format!("{a}'s payment is past due") } else { format!("{a} hit its {window} limit") }), "success", None, permit);
                }
                Err(e) if now.saturating_sub(at as u64) < crate::failover::GIVE_UP_MS => eprintln!("t3: moving {thread} to {to} did not go through ({e:#}); trying again on the next pass"),
                Err(e) => {
                    // Given up: no move was made (`until_ms` 0, as a dropped plan).
                    self.db.lock().unwrap().execute("UPDATE task_failovers SET sent_ms=?,until_ms=0 WHERE thread=? AND run=?", params![now as i64, thread, run])?;
                    let w = Worker { thread: thread.clone(), run: Some(run.clone()), status: "failed".into() };
                    let line = format!(
                        "It stopped on {} and Heimdall's move to {} could not be made ({e:#}).",
                        crate::failover::stop_cause(&window, &from),
                        crate::failover::account_name(&to)
                    );
                    self.terminal_notice_as(&w, "failed", Some(&line), false, Some(format!("terminal:{thread}:{run}:failed:failover")), permit).await?;
                }
            }
        }
        Ok(())
    }
    /// A new task's Claude account (`delegate_task`): one Heimdall saw hit its limit, or the reading shows spent, gives
    /// way to the account `failover::choose` names when that one offers the same model. Returns the selection and a
    /// line for the answer saying so; anything that fails keeps the original choice.
    ///
    /// Bug note 2026-11-30T09-43-35 (09:43: two Haiku tasks named `claudeAgent` went to `claudeAgent_2`,
    /// "no quota left", while main had 15% left and account 2's payment had lapsed): an account named in
    /// `target.providerInstanceId` is always used; a reroute is decided on a fresh reading (a stale record goes); and
    /// only to an account the user allowed that is not seen dead (`agent::accounts::routable`).
    async fn quota_route(&self, target: &Value, selection: Value, family: String, provider: String) -> (Value, String, String, String) {
        let keep = |s: Value, f: String, p: String| (s, f, p, String::new());
        if target["providerInstanceId"].as_str().is_some_and(|p| !p.trim().is_empty()) {
            return keep(selection, family, provider);
        }
        if family != "claude" || self.accounts.lock().unwrap().is_none() {
            return keep(selection, family, provider);
        }
        let now = crate::now_ms();
        let Ok(spent) = self.spent_accounts() else { return keep(selection, family, provider) };
        let seen = spent.iter().any(|(i, until)| *i == provider && *until > now);
        let quick = match self.read_accounts(false).await {
            Some(Ok(a)) => a,
            _ => vec![],
        };
        agent::accounts::gone_from_reading(&quick, now);
        let reading_spent = quick.iter().find(|a| a.instance == provider).is_some_and(|a| agent::accounts::spent_until(a, now).is_some());
        let dead = agent::accounts::gone(&provider, now).is_some();
        if !seen && !reading_spent && !dead {
            return keep(selection, family, provider);
        }
        // Before any reroute, a fresh reading: when it shows quota on the chosen account, the task stays there.
        let fresh = self.refreshed_reading().await;
        let spent = self.spent_accounts().unwrap_or(spent);
        if let Some(a) = &fresh {
            let has_quota = a.iter().find(|a| a.instance == provider).is_some_and(|a| a.error.is_none() && agent::accounts::spent_until(a, now).is_none());
            if has_quota && !dead && !spent.iter().any(|(i, until)| *i == provider && *until > now) {
                return keep(selection, family, provider);
            }
        }
        let accounts = fresh.unwrap_or(quick);
        let may = |i: &str| agent::accounts::routable(i, now);
        let Some(to) = crate::failover::choose(&provider, &accounts, &spent, now, &may) else { return keep(selection, family, provider) };
        let mut other = target.clone();
        other["providerInstanceId"] = json!(to);
        // The model picked for the spent account, also when the target named none (the public edition's default).
        other["model"] = selection["model"].clone();
        match self.selection(&other).await {
            Ok((s, f, p)) => {
                let why = match agent::accounts::gone(&provider, now) {
                    Some(g) => g.reason.said().to_owned(),
                    None => "has no quota left".to_owned(),
                };
                let line = format!(" It runs on {}: {} {why}.", crate::failover::account_name(&p), crate::failover::account_name(&provider));
                (s, f, p, line)
            }
            Err(_) => keep(selection, family, provider),
        }
    }
    // ---- night1130 accounts-routing ----
    /// Bug note 2026-11-30T09-43-35: the reading a reroute is decided on, fresh (waited for, `read_accounts(true)`). An
    /// account it shows with quota loses the limit Heimdall recorded for it (a stale "spent": at 09:42 the main account
    /// had 15% left), and billing or sign-in failures in it mark their accounts (`agent::accounts::gone_from_reading`).
    /// `None`: no fresh reading.
    async fn refreshed_reading(&self) -> Option<Vec<agent::accounts::AccountQuota>> {
        let a = match self.read_accounts(true).await {
            Some(Ok(a)) => a,
            _ => return None,
        };
        let now = crate::now_ms();
        agent::accounts::gone_from_reading(&a, now);
        for x in a.iter().filter(|x| x.error.is_none() && agent::accounts::spent_until(x, now).is_none()) {
            let _ = self.db.lock().unwrap().execute("DELETE FROM spent_accounts WHERE instance=?", [&x.instance]);
        }
        Some(a)
    }
    // ---- end night1130 accounts-routing ----
    // ---- end account failover ----
    /// Bug note 2026-10-24T23-42-04 (seven of Heimdall's messages stacked on one worker): a send to a thread where
    /// Heimdall's own earlier message still waits in T3's queue joins that message (`t3_queue` edit, the same queued
    /// run, followed as before) instead of queuing another turn. Entries T3 no longer lists are forgotten.
    async fn join_queued(&self, thread: &str, message: &str, permit: &DeliveryPermit) -> Result<Option<String>> {
        let mine: Vec<(String, String)> = self.db.lock().unwrap().prepare("SELECT run,text FROM queued_sends WHERE thread=? ORDER BY rowid")?.query_map([thread], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        if mine.is_empty() || message.trim().is_empty() {
            return Ok(None);
        }
        // A T3 without the queue tools (or a failed read): the message goes out as its own send.
        let list = match permit.run(self.client.call("t3_queue", json!({"action": "list", "threadId": thread, "limit": 100}))).await {
            Ok(list) => list,
            Err(e) => {
                eprintln!("t3: queue of {thread} not read ({e:#}); sending on its own");
                return Ok(None);
            }
        };
        let queued: Vec<&str> = list["items"].as_array().into_iter().flatten().filter_map(|i| i["queuedRunId"].as_str()).collect();
        let queued_text = |run: &str| list["items"].as_array().into_iter().flatten().find(|i| i["queuedRunId"] == run).and_then(|i| i["text"].as_str()).map(str::to_owned);
        for (run, _) in mine.iter().filter(|(run, _)| !queued.contains(&run.as_str())) {
            self.db.lock().unwrap().execute("DELETE FROM queued_sends WHERE thread=? AND run=?", params![thread, run])?;
        }
        let Some((run, text)) = mine.into_iter().rev().find(|(run, _)| queued.contains(&run.as_str())) else { return Ok(None) };
        let joined = format!("{}\n\n{}", text.trim_end(), message.trim());
        // Already joined (Heimdall stopped between the edit and recording it, review 27 Oct): T3's queued text ends
        // with this message, so nothing is added twice.
        let already = queued_text(&run).is_some_and(|t| t.trim_end().ends_with(&format!("\n\n{}", message.trim())));
        if already {
            self.db.lock().unwrap().execute("UPDATE queued_sends SET text=? WHERE thread=? AND run=?", params![queued_text(&run).unwrap_or(joined.clone()), thread, run])?;
        } else if let Err(e) = permit.run(self.client.call("t3_queue", json!({"action": "edit", "threadId": thread, "queuedRunId": run, "text": joined}))).await {
            // Started meanwhile (T3 rejects runs no longer queued): a send of its own.
            eprintln!("t3: queued run {run} of {thread} not joined ({e:#}); sending on its own");
            self.db.lock().unwrap().execute("DELETE FROM queued_sends WHERE thread=? AND run=?", params![thread, run])?;
            return Ok(None);
        }
        self.db.lock().unwrap().execute("UPDATE queued_sends SET text=? WHERE thread=? AND run=?", params![joined, thread, run])?;
        Ok(Some(format!(
            "Added to your message still queued on thread {thread} (queued run {run}): one turn reads both, and its reply arrives as a notice when it ends."
        )))
    }
    /// A watched thread is followed for one run: after its result, the thread is the user's again.
    fn unwatch(&self, thread: &str, kind: &str) -> Result<()> {
        if kind == "watch" {
            self.db.lock().unwrap().execute("UPDATE workers SET archived=1,trail_until=NULL,trail_run=NULL WHERE thread=? AND kind='watch'", [thread])?;
            self.db.lock().unwrap().execute("DELETE FROM children WHERE thread=?", [thread])?;
            self.db.lock().unwrap().execute("DELETE FROM subagents WHERE thread=?", [thread])?;
            self.db.lock().unwrap().execute("DELETE FROM run_starts WHERE thread=?", [thread])?;
            self.db.lock().unwrap().execute("DELETE FROM withheld WHERE thread=?", [thread])?;
        }
        Ok(())
    }
    async fn retry_finals(&self,permit:&DeliveryPermit)->Result<()> {
        let rows=self.db.lock().unwrap().prepare("SELECT thread,run,status FROM pending_finals")?.query_map([],|r|Ok(Worker{thread:r.get(0)?,run:r.get(1)?,status:r.get(2)?}))?.collect::<rusqlite::Result<Vec<_>>>()?;
        for w in rows {self.terminal_notice(&w,&w.status,None,false,permit).await?;}Ok(())
    }
    /// What one activity item says about the work a thread waits on: a sub-agent opening or closing, a command sent
    /// to the background, its "finished" notification, or the agent killing it. Inherited items (a fork's history)
    /// are not this thread's work.
    fn track(&self, thread: &str, item: &Value) -> Result<()> {
        if item["visibility"].as_str().is_some_and(|v| v != "local") {
            return Ok(());
        }
        let id = item["itemId"].as_str().unwrap_or("");
        let text = item["text"].as_str().unwrap_or("");
        let now = crate::now_ms() as i64;
        let db = self.db.lock().unwrap();
        match item["type"].as_str().unwrap_or("") {
            "subagent" if !id.is_empty() => {
                let label = item["title"].as_str().unwrap_or("sub-agent");
                db.execute("INSERT OR IGNORE INTO subagents(thread,item,label,position) VALUES(?1,?2,?3,?4)", params![thread, id, label, item["position"].as_i64()])?;
                // night1126 crew-switchover: its own thread, read when the item never closes (`settle_dead_children`).
                if let Some(child) = item["childThreadId"].as_str().filter(|c| !c.is_empty()) {
                    db.execute("INSERT OR REPLACE INTO child_threads VALUES(?1,?2,?3)", params![thread, id, child])?;
                }
                // Counted ended by T3's record while its item still read "running": opened again only by an item that
                // changed since (T3 resumed the child after its limit reset; review of night1126).
                let ended_ms: Option<i64> = db.query_row("SELECT ms FROM ended_children WHERE thread=?1 AND id=?2", params![thread, id], |r| r.get(0)).optional()?;
                let changed = item["updatedAt"].as_str().and_then(at).is_some_and(|u| ended_ms.is_some_and(|e| u / 1_000_000 > e));
                if changed {
                    db.execute("DELETE FROM ended_children WHERE thread=?1 AND id=?2", params![thread, id])?;
                }
                let ended = ended_ms.is_some() && !changed;
                if open(item["status"].as_str().unwrap_or("")) && !ended {
                    db.execute("INSERT OR IGNORE INTO children(thread,id,kind,label,since_ms) VALUES(?1,?2,'subagent',?3,?4)", params![thread, id, label, now])?;
                } else if db.execute("DELETE FROM children WHERE thread=? AND id=?", params![thread, id])? > 0 {
                    db.execute("INSERT OR REPLACE INTO closes VALUES(?,?)", params![thread, now])?;
                }
            }
            "dynamic_tool" if monitor_tool(text) => {
                // A Claude Monitor (`{"toolName":"Monitor","input":{description,timeout_ms,persistent},"output":
                // {"taskId":…}}`): each event it prints starts a turn ("Background activity updated"), so it is
                // background work the task waits on, until T3's `Monitor "…" was stopped`, a TaskStop of its id, or
                // its own timeout.
                let v: Value = serde_json::from_str(text).unwrap_or(Value::Null);
                if let Some(task) = v["output"]["taskId"].as_str().filter(|t| !t.is_empty()) {
                    let what = v["input"]["description"].as_str().unwrap_or("background watch");
                    let label = crate::client::bounded_text(&format!("monitor \"{}\"", flat(what)), 120);
                    // A persistent monitor has no timeout: it counts for `SUBAGENT_HOLD_MS` at most.
                    let lasts = if v["input"]["persistent"] == true { SUBAGENT_HOLD_MS as i64 } else { v["input"]["timeout_ms"].as_f64().map_or(MONITOR_TIMEOUT_MS.0, |t| t as i64).min(MONITOR_TIMEOUT_MS.1) };
                    // The same watch re-armed (its description again) is not news when a notice named it before
                    // (mcp:b2d9d14a re-armed "Drama BF16 download progress, …" as each one timed out).
                    db.execute(
                        "INSERT OR IGNORE INTO children(thread,id,kind,label,since_ms,until_ms,noticed_ms)
                         VALUES(?1,?2,'background',?3,?4,?5,(SELECT noticed_ms FROM watch_notices WHERE thread=?1 AND label=?3))",
                        params![thread, task, label, now, now.saturating_add(lasts)],
                    )?;
                }
            }
            "notification" if quoted_kinds(text).iter().any(|(lead, _)| lead == "monitor") => {
                // `Monitor "A" was stopped`, `Monitor "A" and monitor "B" were stopped`, `Monitor "A" and command "x"
                // finished`: each named monitor or command closes.
                for (lead, name) in quoted_kinds(text) {
                    let monitor = lead == "monitor";
                    if lead == "subagent" {
                        // `Subagent "A" and monitor "B" finished` (review 27 Oct).
                        if db.execute("DELETE FROM children WHERE thread=? AND kind='subagent' AND label=?", params![thread, name])? > 0 {
                            db.execute("INSERT OR REPLACE INTO closes VALUES(?,?)", params![thread, now])?;
                        }
                        continue;
                    }
                    if !monitor && lead != "command" {
                        continue;
                    }
                    let rows: Vec<(String, String)> = db
                        .prepare("SELECT id,label FROM children WHERE thread=? AND kind='background' AND (until_ms IS NOT NULL)=? ORDER BY since_ms")?
                        .query_map(params![thread, monitor], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<rusqlite::Result<_>>()?;
                    let label_of = |l: &str| if monitor { l.strip_prefix("monitor \"").map(|l| flat(l.trim_end_matches('"').trim_end_matches('…'))) } else { Some(flat(l)) };
                    let named = |label: &str| label_of(label).is_some_and(|l| !name.is_empty() && (l.starts_with(&name) || name.starts_with(&l)));
                    if let Some((done, _)) = rows.iter().find(|(_, l)| named(l)) {
                        db.execute("DELETE FROM children WHERE thread=? AND id=?", params![thread, done])?;
                        if !monitor {
                            db.execute("INSERT OR REPLACE INTO closes VALUES(?,?)", params![thread, now])?;
                        }
                    }
                }
            }
            "notification" => {
                if let Some(prefix) = quoted(text, "Command ") {
                    // The oldest open background command whose command line starts with the quoted one.
                    let open: Vec<(String, String)> = db
                        .prepare("SELECT id,label FROM children WHERE thread=? AND kind='background' ORDER BY since_ms")?
                        .query_map([thread], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<rusqlite::Result<_>>()?;
                    let prefix = flat(&prefix);
                    if let Some((done, _)) = open.iter().find(|(_, l)| flat(l).starts_with(&prefix) || prefix.starts_with(&flat(l))) {
                        db.execute("DELETE FROM children WHERE thread=? AND id=?", params![thread, done])?;
                        db.execute("INSERT OR REPLACE INTO closes VALUES(?,?)", params![thread, now])?;
                    }
                } else {
                    // `Subagent "A" finished`, or several at once: `Subagent "A" and subagent "B" finished`.
                    for name in subagent_names(text) {
                        let ids: Vec<String> = db
                            .prepare("SELECT id FROM children WHERE thread=? AND kind='subagent' AND label=?")?
                            .query_map(params![thread, name], |r| r.get(0))?
                            .collect::<rusqlite::Result<_>>()?;
                        for done in ids {
                            db.execute("DELETE FROM children WHERE thread=? AND id=?", params![thread, done])?;
                            db.execute("INSERT OR REPLACE INTO closes VALUES(?,?)", params![thread, now])?;
                        }
                    }
                }
            }
            _ => {}
        }
        if let Some(start) = text.find(BACKGROUND_MARK) {
            let bg: String = text[start + BACKGROUND_MARK.len()..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect();
            if !bg.is_empty() {
                let command = text[..start].trim().strip_prefix("$ ").unwrap_or(text[..start].trim());
                let label = crate::client::bounded_text(&flat(command), 120);
                db.execute(
                    "INSERT OR IGNORE INTO children(thread,id,kind,label,since_ms,output) VALUES(?1,?2,'background',?3,?4,?5)",
                    params![thread, bg, label, now, output_file(&text[start..])],
                )?;
            }
        } else if item["type"] == "dynamic_tool" && ["KillShell", "KillBash", "TaskStop"].iter().any(|k| text.contains(k)) {
            let ids: Vec<(String, bool)> = db
                .prepare("SELECT id,until_ms IS NOT NULL FROM children WHERE thread=? AND kind='background'")?
                .query_map([thread], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            for (bg, monitor) in ids.iter().filter(|(bg, _)| text.contains(bg.as_str())) {
                db.execute("DELETE FROM children WHERE thread=? AND id=?", params![thread, bg])?;
                if !monitor {
                    db.execute("INSERT OR REPLACE INTO closes VALUES(?,?)", params![thread, now])?;
                }
            }
        }
        Ok(())
    }
    /// Whether the run after a finished turn was started by a message (someone's request, whose turn the earlier
    /// result does not wait for) or by T3 itself (its first input a hand-over notification, `t3_handover`: the turn
    /// that reads finished sub-agents or background work, so the earlier turn was progress). Any other start (a user
    /// message, a pull-request or command notification) is a message. None while that run has neither started nor shown an item, within `CLEAR_GRACE_MS` of the
    /// earlier turn's end (`ended`): decide on a later pass. Otherwise a run without any item seen counts as a message
    /// (the behaviour before 21 Oct; a queue the user paused never holds a result back for long).
    fn started_by_message(&self, thread: &str, next: &Value, ended: Option<&str>) -> Result<Option<bool>> {
        let run = next["runId"].as_str().unwrap_or("");
        let first: Option<String> = self.db.lock().unwrap().query_row("SELECT kind FROM run_starts WHERE thread=? AND run=?", params![thread, run], |r| r.get(0)).optional()?;
        let grace = self.hold.lock().unwrap().0 as i64 * 1_000_000;
        let now = crate::now_ms() as i64 * 1_000_000;
        Ok(match first {
            Some(kind) => Some(!matches!(kind.as_str(), "t3" | "activity")),
            None if next["startedAt"].is_null() && ended.and_then(at).is_some_and(|e| (now - e).max(0) < grace) => None,
            None => Some(true),
        })
    }
    /// The turns from `from` up to the thread's `current` run (by ordinal) that ended without a notice of their own:
    /// withheld, their replies carried by the thread's next notice (`terminal_notice`). `from` counts even when it is
    /// no longer among the recent runs.
    fn withhold(&self, thread: &str, runs: &[Value], from: &str, current: Option<&str>) -> Result<()> {
        let ordinal = |id: &str| runs.iter().find(|x| x["runId"] == id).and_then(|x| x["ordinal"].as_i64());
        let (start, end) = (ordinal(from), current.and_then(ordinal));
        let mut ids: Vec<&str> = runs
            .iter()
            .filter(|x| x["runId"].as_str() != current && x["status"].as_str().is_some_and(terminal))
            .filter(|x| x["ordinal"].as_i64().is_some_and(|o| start.is_none_or(|s| o >= s) && end.is_none_or(|e| o < e)))
            .filter_map(|x| x["runId"].as_str())
            .collect();
        if start.is_none() {
            ids.insert(0, from);
        }
        let db = self.db.lock().unwrap();
        for id in ids {
            db.execute(
                "INSERT OR IGNORE INTO withheld SELECT ?1,?2 WHERE NOT EXISTS(SELECT 1 FROM notices WHERE thread=?1 AND run=?2 AND kind IN ('terminal','quiet'))",
                params![thread, id],
            )?;
        }
        Ok(())
    }
    /// A finished turn's sub-agents, re-read before it counts as the result. Claude's sub-agent items close in place,
    /// and a SendMessage to a finished one re-opens the same item at its old position, under the current run (launch
    /// research, 20 Oct 19:20: "Resuming agent a3eb6be"), where the activity cursor never sees it again. Returns
    /// whether one is open again (it is back among the children) and whether one closed while this turn ran without
    /// the turn waiting for it: a background sub-agent (launched by an earlier turn, or one the parent worked beside),
    /// whose result T3 hands to its next turn (decider research, 20 Oct 19:18: the turn ended "still waiting on the
    /// vision/omni model sweep" 3 s after that sweep had closed). A sub-agent the turn waited for is its own business.
    async fn recheck_subagents(&self, thread: &str, run: &str, started: Option<i64>) -> Result<(bool, bool)> {
        let rows: Vec<(String, Option<i64>)> = self
            .db
            .lock()
            .unwrap()
            .prepare("SELECT item,position FROM subagents WHERE thread=?1 AND NOT EXISTS(SELECT 1 FROM children WHERE children.thread=?1 AND children.id=subagents.item) ORDER BY rowid DESC LIMIT 20")?
            .query_map([thread], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let (mut reopened, mut during) = (false, false);
        for (id, position) in rows {
            let r = self.client.call("t3_thread_read", json!({"threadId":thread,"view":"activity","itemId":id,"limit":1,"maxCharsPerItem":1,"runLimit":1})).await?;
            let Some(item) = r["items"].as_array().and_then(|i| i.first()) else {
                self.db.lock().unwrap().execute("DELETE FROM subagents WHERE thread=? AND item=?", params![thread, id])?;
                continue;
            };
            if open(item["status"].as_str().unwrap_or("")) {
                self.track(thread, item)?;
                reopened = true;
                continue;
            }
            let Some(closed) = item["updatedAt"].as_str().and_then(at) else { continue };
            // Closed by the time this turn started (T3 starts the turn that reads a sub-agent the moment it closes).
            if during || started.is_none_or(|s| closed <= s) {
                continue;
            }
            // Closed during this turn. Launched by an earlier turn: background. Launched by this one: background
            // when the parent went on working while it ran (an item after it, not a sub-agent, finished before it).
            let after = position.or(item["position"].as_i64());
            let (beside, read) = self.read_in_turn(thread, run, after, closed).await?;
            // Unless the turn took its result in itself: then T3 starts no turn to hand it over (bug note 22 Oct
            // 15:35: the Voxtral research's Explore agent closed 4 minutes before its turn ended; the result waited
            // out the grace for a hand-over that never comes).
            during = (item["runId"] != run || beside) && !read;
        }
        Ok((reopened, during))
    }
    /// After a sub-agent at `after` that closed at `closed` (ns) during the turn `run`: whether the parent worked beside
    /// it (the first item after it, not a sub-agent, finished before it closed), and whether the turn read its result
    /// itself: a tool call of this turn finished after the sub-agent closed and a model call followed it. Claude hands a
    /// finished background sub-agent to the next model call of a running turn; only one that closes while the turn's
    /// last model call runs (20 Oct 19:18, 3 s before the turn ended) is handed over in a turn T3 starts for it.
    async fn read_in_turn(&self, thread: &str, run: &str, after: Option<i64>, closed: i64) -> Result<(bool, bool)> {
        const PAGES: usize = 4;
        let model = |i: &Value| matches!(i["type"].as_str(), Some("reasoning" | "assistant_message" | "proposed_plan"));
        let tool = |i: &Value| !model(i) && !matches!(i["type"].as_str(), Some("subagent" | "user_message" | "notification" | "checkpoint" | "handoff"));
        let ended = |i: &Value| i["updatedAt"].as_str().and_then(at);
        let mut args = json!({"threadId":thread,"view":"activity","limit":ACTIVITY_PAGE,"maxCharsPerItem":1,"runLimit":1});
        if let Some(p) = after {
            args["afterPosition"] = json!(p);
        }
        let (mut beside, mut first, mut tool_after) = (false, true, false);
        for _ in 0..PAGES {
            let page = self.client.call("t3_thread_read", args.clone()).await?;
            let items = page["items"].as_array().cloned().unwrap_or_default();
            for i in &items {
                if first && i["type"] != "subagent" {
                    first = false;
                    beside = ended(i).is_some_and(|at| at < closed);
                }
                if i["runId"] != run {
                    continue;
                }
                if tool(i) && ended(i).is_some_and(|at| at > closed) {
                    tool_after = true;
                } else if tool_after && model(i) {
                    return Ok((beside, true));
                }
            }
            match (page["nextPosition"].as_i64(), page["hasMore"] == true && !items.is_empty()) {
                (Some(next), true) if args["afterPosition"].as_i64().is_none_or(|p| next > p) => args["afterPosition"] = json!(next),
                _ => break,
            }
        }
        Ok((beside, false))
    }
    async fn monitoring(&self,unavailable:bool,permit:&DeliveryPermit)->Result<()> {
        permit.check()?;
        let (old,episode)=self.actions.monitor_state()?;
        let episode=episode+ i64::from(unavailable && !old);
        if unavailable && !old {
            self.actions.set_monitor(unavailable,episode)?;
        }
        if unavailable || old {
            let key=format!("monitor:{episode}:{}",if unavailable{"unavailable"}else{"recovered"});
            let text=if unavailable{"Worker monitoring unavailable; owned work is retained. Retrying automatically."}else{"Worker monitoring recovered."};
            self.actions.notice(&key,text,if unavailable{"warning"}else{"success"},None,permit)?;
            // Island only: the agent is not woken about worker monitoring (E7.6).
            let _=self.db.lock().unwrap().execute("INSERT OR IGNORE INTO notices VALUES(?1,'monitor',NULL,'monitor')",[&key]);
        }
        if !unavailable && old {self.actions.set_monitor(false,episode)?;}
        Ok(())
    }
    /// One followed thread: its new activity (children), its state, its questions, and its result once done.
    async fn scan(&self, w: &Worker, permit: &DeliveryPermit) -> Result<()> {
        // Open sub-agents change in place: re-read them first, so a child that closed before the state read below
        // is never counted as open while T3 has already started the turn that reads its result.
        self.reread_subagents(&w.thread).await?;
        let (cursor, target, trail_until, trail_run): (Option<i64>, Option<String>, Option<i64>, Option<String>) = self.db.lock().unwrap().query_row(
            "SELECT activity_cursor,target_run,trail_until,trail_run FROM workers WHERE thread=?",
            [&w.thread],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        // Recent runs: where a queued run and the turn it waited behind are told apart (`queued_behind`).
        let mut args = json!({"threadId":w.thread,"view":"activity","limit":ACTIVITY_PAGE,"maxCharsPerItem":ACTIVITY_CHARS,"runLimit":10});
        if let Some(c) = cursor {
            args["afterPosition"] = json!(c);
        }
        let mut r = Value::Null;
        let mut stalled = false;
        for _ in 0..10 {
            r = self.client.call("t3_thread_read", args.clone()).await?;
            for item in r["items"].as_array().context("T3 activity items missing")? {
                // A Monitor's task id comes after its command line, past the page's characters per item.
                // A Monitor still starting has no task id yet: read it again on the next pass (the cursor stops before it).
                // Only briefly (review 27 Oct): an item T3 leaves open (an interrupted turn, a crashed provider) must
                // never keep the rest of the thread unread. Waited for while its run is live and it changed within
                // `MONITOR_START_MS`.
                let run_live = item["runId"].as_str().and_then(|id| r["recentRuns"].as_array().into_iter().flatten().find(|x| x["runId"] == id)).and_then(|x| x["status"].as_str()).is_some_and(|s| !terminal(s));
                let young = item["updatedAt"].as_str().and_then(at).is_some_and(|t| (crate::now_ms() as i64 * 1_000_000 - t) < MONITOR_START_MS as i64 * 1_000_000);
                if run_live && young && item["type"] == "dynamic_tool" && open(item["status"].as_str().unwrap_or("")) && monitor_tool(item["text"].as_str().unwrap_or("")) && !item["text"].as_str().unwrap_or("").contains("\"taskId\"") && item["textTruncated"] != true {
                    if let Some(p) = item["position"].as_i64() {
                        self.db.lock().unwrap().execute("UPDATE workers SET activity_cursor=? WHERE thread=?", params![p - 1, w.thread])?;
                    }
                    stalled = true;
                    break;
                }
                if item["type"] == "dynamic_tool" && item["textTruncated"] == true && monitor_tool(item["text"].as_str().unwrap_or("")) {
                    let (text, _) = self.whole_text_in(&w.thread, "activity", item.clone(), 64 * 1024).await?;
                    let mut whole = item.clone();
                    whole["text"] = json!(text);
                    self.track(&w.thread, &whole)?;
                } else if item["type"] == "command_execution" && item["textTruncated"] == true && !item["text"].as_str().unwrap_or("").contains(BACKGROUND_MARK)
                    && item["updatedAt"].as_str().and_then(at).is_some_and(|t| (crate::now_ms() as i64 * 1_000_000 - t) < UNCHECKED_HOLD_MS as i64 * 1_000_000)
                {
                    // A failed read fails the scan before the cursor passes this page: it is read again next pass.
                    let whole = self.command_text(&w.thread, item).await?;
                    self.track(&w.thread, &whole)?;
                } else {
                    self.track(&w.thread, item)?;
                }
                // Items come in position order: a run's first input says what started it (T3's own rule,
                // `threadHistoryTurnStarts`: its first user message or notification; a handoff item can come before
                // it when the model changed). 't3': T3's hand-over of finished child work (`t3_handover`).
                if let (Some(run), Some(kind @ ("user_message" | "notification")), true) = (item["runId"].as_str(), item["type"].as_str(), item["visibility"].as_str().is_none_or(|v| v == "local")) {
                    let start = if kind == "notification" { start_kind(item["text"].as_str().unwrap_or("")) } else { kind };
                    self.db.lock().unwrap().execute("INSERT OR IGNORE INTO run_starts VALUES(?,?,?)", params![w.thread, run, start])?;
                }
            }
            if stalled {
                break;
            }
            let empty = r["items"].as_array().is_none_or(|i| i.is_empty());
            if let (Some(next), false) = (r["nextPosition"].as_i64(), empty) {
                if let Some(old) = args["afterPosition"].as_i64() {
                    ensure!(next > old, "T3 activity cursor made no progress");
                }
                self.db.lock().unwrap().execute("UPDATE workers SET activity_cursor=? WHERE thread=?", params![next, w.thread])?;
                args["afterPosition"] = json!(next);
            }
            if r["hasMore"] != true || empty {
                break;
            }
        }
        let t = &r["thread"];
        t["status"].as_str().context("T3 task state missing")?;
        let runs = r["recentRuns"].as_array().cloned().unwrap_or_default();
        // The run the thread is on: a run T3 cancelled before it started is not its state (bug note 2026-11-04T22-25-15).
        let (run, state) = self.followed_run(&w.thread, t, &runs, w.run.as_deref().map(|r| (r, w.status.as_str())))?;
        // islands1204: T3 ended the run while the Claude session behind it still works (a turn T3 opened no run for,
        // or background tasks the SDK holds). A live task was reported, closed and archived mid-turn twice.
        // It reads as running until the session's turn ends; that turn's own final words then come with its notice
        // (`collect_final`).
        let state = if state == "completed" && t["archived"] != true && self.session_live(&w.thread) {
            let key = format!("{}:{}", w.thread, run.as_deref().unwrap_or(""));
            if self.live_logged.lock().unwrap().insert(key) {
                eprintln!("t3: {} run {} ended in T3 while its Claude session still works; followed as running until the session's turn ends", w.thread, run.as_deref().unwrap_or("?"));
            }
            "running".to_owned()
        } else {
            state
        };
        // islands1204: T3 closes a Claude session about 30 s after it ends the run, so the turn it opened no run for
        // was cut off there, its work unfinished and its final words never written. The task is told to carry on (a
        // new turn on the same session), once per cut and three times at most, instead of its last progress line
        // going out as its result. Heimdall's own stops are not cut-offs.
        // Only Heimdall's own tasks (a watched thread is the user's; a crewmate is reached through the crew layer), and only
        // a cut after the followed run started and within `session::LIVE_MS`: an old close is not news.
        let started = run.as_deref().and_then(|r| runs.iter().find(|x| x["runId"] == r)).and_then(|x| x["startedAt"].as_str().or(x["requestedAt"].as_str())).and_then(at).map(|n| (n / 1_000_000).max(0) as u64);
        if state == "completed" && t["archived"] != true && self.kind(&w.thread)? == "task" && self.crewmate_of(&w.thread).is_none() && !self.quiet(&w.thread)? {
            let fresh = |cut: &u64| started.is_some_and(|s| *cut > s) && crate::now_ms().saturating_sub(*cut) < crate::session::LIVE_MS;
            if let Some(cut) = self.session(&w.thread).and_then(|s| s.cut).filter(fresh) {
                let key = format!("resume-cut:{}:{cut}", w.thread);
                let (done, count): (bool, i64) = {
                    let db = self.db.lock().unwrap();
                    (
                        db.query_row("SELECT EXISTS(SELECT 1 FROM notices WHERE id=?)", [&key], |r| r.get(0))?,
                        db.query_row("SELECT COUNT(*) FROM notices WHERE thread=? AND kind='resume'", [&w.thread], |r| r.get(0))?,
                    )
                };
                if !done && count < 3 {
                    self.db.lock().unwrap().execute("INSERT OR IGNORE INTO notices VALUES(?1,?2,?3,'resume')", params![key, w.thread, run])?;
                    let message = "Your last turn was cut off before it ended: T3 closed your session while you were still working. Carry on from where you stopped and finish the task; your final reply is the result.";
                    match self.execute_inner("t3_thread_send", json!({"threadId": w.thread, "message": message}), &key, permit).await {
                        Ok(_) => eprintln!("t3: {} was cut off mid-turn when T3 closed its session; told it to carry on", w.thread),
                        Err(e) => eprintln!("t3: {} was cut off mid-turn; telling it to carry on failed ({e:#}); its last reply goes out", w.thread),
                    }
                    return Ok(());
                }
            }
        }
        let kind = self.kind(&w.thread)?;
        // A watched thread after its result (`TRAIL_MS`): runs T3 started by itself continue the answer; one started by a
        // message is someone else's, and ends the following (any continuation that ended before it is reported first).
        let trailing = kind == "watch" && target.is_none() && trail_until.is_some();
        if trailing && self.trail_decides(w, &runs, run.as_deref(), trail_run.as_deref(), permit).await? {
            return Ok(());
        }
        // A task's earlier turn that ended with the next run already requested: a message queued behind it (its result
        // is the task's) or T3's own turn that reads finished sub-agents (it is not). Until that run shows what started
        // it, the earlier turn stays the one followed (`started_by_message`).
        let prev = w.run.as_deref().filter(|p| run.as_deref() != Some(*p) && kind == "task");
        let ended = |id: &str| runs.iter().find(|x| x["runId"] == id).and_then(|x| x["completedAt"].as_str());
        let behind = match prev.and_then(|p| queued_behind(&runs, p)) {
            Some((status, Some(next))) => match self.started_by_message(&w.thread, &next, prev.and_then(ended))? {
                None => return Ok(()),
                Some(by_message) => Some((status, by_message)),
            },
            Some((status, None)) => Some((status, false)),
            None => None,
        };
        // The turns since the one followed last pass that ended without a notice (review 21 Oct: "Two of three back:
        // A…, B…; waiting on C", then T3's turn "All done"): their replies ride in the next notice. A watched thread
        // only once its target run is over (the turns before it are the user's own). One delivered below as answered
        // before a queued message drops out of the list with its own notice.
        if let Some(p) = w.run.as_deref().filter(|p| run.as_deref() != Some(*p) && (kind == "task" || target.is_none())) {
            self.withhold(&w.thread, &runs, p, run.as_deref())?;
        }
        // A watched thread is followed for the run Heimdall messaged; a later run there is the user's own again (unless
        // it is the turn T3 starts to read that run's sub-agents, which the hold below covers).
        self.db.lock().unwrap().execute("UPDATE workers SET run=?,status=? WHERE thread=?", params![run, state, w.thread])?;
        // The project, for the sweep of sub-agent questions (`subagent_requests`).
        if let Some(project) = t["projectId"].as_str().filter(|p| !p.is_empty()) {
            self.db.lock().unwrap().execute("UPDATE workers SET project=?1 WHERE thread=?2 AND project!=?1", params![project, w.thread])?;
        }
        let current = Worker { thread: w.thread.clone(), run: run.clone(), status: state.clone() };
        let who = self.who(&w.thread, t["title"].as_str(), &kind)?;
        // Heimdall's own message that T3 cancelled before it started (review 5 Nov): nothing of it ran. Said once, as
        // this run's result, so it is never mistaken for the earlier turn's answer; the task is free to be sent again.
        // Heimdall's own stop (task_cancel) stays quiet as before.
        if state == "cancelled" && !self.quiet(&w.thread)? {
            if let Some(dropped) = run.as_deref().filter(|r| runs.iter().any(|x| x["runId"] == *r && x["startedAt"].is_null()) && self.sent(&w.thread, r).unwrap_or(false)) {
                // Bug note 2026-12-04T10-54-28: T3 cancels a queued run when it moves its message into the running turn
                // as a steer (deferred steers; the crew_tell at 10:34:06 went into run 382 at 10:36:50 and run 383 read
                // "cancelled", never started). The message ran: no "cancelled" notice; the run it went into answers it.
                if let Some((into, status)) = self.promoted_into(&w.thread, dropped, &runs, t).await? {
                    eprintln!("t3: Heimdall's message to {} queued as {dropped} went into run {into} as a steer; that run answers it", w.thread);
                    let db = self.db.lock().unwrap();
                    db.execute("DELETE FROM sent_runs WHERE thread=? AND run=?", params![w.thread, dropped])?;
                    db.execute("INSERT OR IGNORE INTO sent_runs VALUES(?,?,?)", params![w.thread, into, crate::now_ms() as i64])?;
                    db.execute("UPDATE workers SET run=?,status=? WHERE thread=?", params![into, status, w.thread])?;
                    drop(db);
                    self.changed.notify_one();
                    return Ok(());
                }
                // The turn before it first, if it finished unreported (the message was queued behind it); once only.
                let mut started: Vec<&Value> = runs.iter().filter(|x| x["startedAt"].is_string()).collect();
                started.sort_by_key(|x| std::cmp::Reverse(x["ordinal"].as_i64().unwrap_or(0)));
                if let Some((prev, status)) = started.first().and_then(|x| Some((x["runId"].as_str()?, x["status"].as_str()?))).filter(|(_, s)| terminal(s)) {
                    let done = Worker { thread: w.thread.clone(), run: Some(prev.to_owned()), status: status.to_owned() };
                    self.terminal_notice(&done, status, None, true, permit).await?;
                }
                let id = format!("terminal:{}:{dropped}:cancelled", w.thread);
                let text = format!("{who}: T3 cancelled Heimdall's message before it started, so nothing of it ran; the thread stopped at its earlier turn. Send it again if it still matters.");
                return self.emit(&id, &current, "terminal", &text, permit).await;
            }
        }
        // Reading the thread's requests never stands between a finished run and its notice (bug notes
        // 2026-11-02T16-05-08, 16-19-09: the listing failed on a completed task that T3 still counted a hook-answered
        // approval on, and the scan stopped before the notice). A live run's failed read is retried next pass.
        // T3's "waiting" with no count is a wait too (bug note 2026-11-06T11-57-54; `threads::asks` already reads it so).
        if t["pendingRequestCount"].as_u64().unwrap_or(0) == 0 && !(t["status"] == "waiting" && !terminal(&state)) {
            self.db.lock().unwrap().execute("DELETE FROM approval_waits WHERE thread=?", [&w.thread])?;
        } else {
            if let Err(e) = self.pending_requests(&t, &current, &who, &state, permit).await {
                if !terminal(&state) {
                    return Err(e);
                }
                eprintln!("t3: requests of {} not read ({e:#}); its finished run is reported anyway", w.thread);
            }
        }
        if terminal(&state) || behind.is_some() {
            // A finished turn: which of its background commands really still run (bug note 01-28-46).
            self.settle_background(&w.thread).await?;
            // Bug note 2026-11-18T15-03-35: one killed after this run's result went out is said on its own.
            self.killed_notice(&current, &who, permit).await?;
            // night1126 crew-switchover (bug note 2026-11-24T09-48-50): sub-agents T3 shows ended no longer hold this
            // turn's result back; looked up once a minute at most per run.
            let key = format!("{}:{}", w.thread, run.as_deref().unwrap_or(""));
            let due = self.settled.lock().unwrap().get(&key).is_none_or(|at| crate::now_ms().saturating_sub(*at) >= 60_000);
            if due && self.open_children(&w.thread)?.agents.len() > 0 {
                self.settled.lock().unwrap().insert(key, crate::now_ms());
                if let Err(e) = self.settle_dead_children(&w.thread).await {
                    eprintln!("t3: {}'s sub-agents not checked in T3 ({e:#})", w.thread);
                }
            }
        }
        let mut open = self.open_children(&w.thread)?;
        // A task's turn that ended while a message queued behind it was already waiting: T3 starts the queued turn at
        // once, so the thread never shows this turn finished. Its result is still the task's (the prompt sends a later
        // request to a task with mode queue). A turn T3 queued to read finished sub-agents is not a message: the
        // earlier turn was progress, and the turn that reads them brings the result (bug note 19-19-06).
        if let (Some(prev), Some((status, true))) = (prev, behind.as_ref()) {
            let done = Worker { thread: w.thread.clone(), run: Some(prev.to_owned()), status: status.clone() };
            let still = crate::text::still_with(&open.agents, &open.stale, &open.unchecked);
            self.terminal_notice(&done, status, still.as_deref(), true, permit).await?;
        }
        if let Some(target) = target {
            // The run Heimdall's message went into (a queued send: behind the turn that was running then).
            let mine = runs.iter().find(|x| x["runId"] == target.as_str());
            match mine.and_then(|m| m["status"].as_str()) {
                // Not over yet: the thread's other turns ending is not its reply.
                Some(s) if !terminal(s) => return Ok(()),
                Some(s) if run.as_deref() != Some(target.as_str()) => {
                    // Over, and a later run exists. One queued before this run ended by a message is someone else's:
                    // the reply is this run's own (unless its sub-agents still run: then the later turn may read
                    // them). One T3 queued to read finished sub-agents is the reply's continuation, followed below.
                    let by_message = match queued_behind(&runs, &target) {
                        Some((_, Some(next))) => match self.started_by_message(&w.thread, &next, ended(&target))? {
                            None => return Ok(()),
                            Some(m) => m,
                        },
                        _ => false,
                    };
                    if by_message && open.agents.is_empty() && open.commands.is_empty() {
                        self.db.lock().unwrap().execute("UPDATE workers SET target_run=NULL WHERE thread=?", [&w.thread])?;
                        let mine = Worker { thread: w.thread.clone(), run: Some(target.clone()), status: s.to_owned() };
                        let still = crate::text::still_with(&[], &open.stale, &open.unchecked);
                        return self.terminal_notice(&mine, s, still.as_deref(), false, permit).await;
                    }
                    // The latest run answers instead: this one's reply, and those of the turns after it, ride in that
                    // notice.
                    self.withhold(&w.thread, &runs, &target, run.as_deref())?;
                    self.db.lock().unwrap().execute("UPDATE workers SET target_run=NULL WHERE thread=?", [&w.thread])?;
                }
                // Over and the latest run, or no longer among the recent runs: the latest run decides, as for a task
                // (with this one's reply before its own when it is a later one).
                _ => {
                    if run.as_deref() != Some(target.as_str()) {
                        self.withhold(&w.thread, &runs, &target, run.as_deref())?;
                    }
                    self.db.lock().unwrap().execute("UPDATE workers SET target_run=NULL WHERE thread=?", [&w.thread])?;
                }
            }
        }
        if trailing && terminal(&state) && open.agents.is_empty() && open.commands.is_empty() && trail_until.is_some_and(|t| crate::now_ms() as i64 > t) {
            // Quiet since the last notice for `TRAIL_MS`, its run reported: the thread is the user's again.
            let key = format!("terminal:{}:{}:{state}", w.thread, run.as_deref().unwrap_or(""));
            let noticed = self.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM notices WHERE id=?)", [&key], |r| r.get::<_, bool>(0))?;
            let held = self.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM held WHERE thread=?)", [&w.thread], |r| r.get::<_, bool>(0))?;
            if noticed && !held {
                self.unwatch(&w.thread, &kind)?;
                return Ok(());
            }
        }
        if !terminal(&state) {
            // Working again (a new turn): any held earlier turn is superseded.
            self.db.lock().unwrap().execute("DELETE FROM held WHERE thread=?", [&w.thread])?;
            return Ok(());
        }
        let Some(run) = run else { return Ok(()) };
        let held: Option<(String, String, i64, Option<i64>)> = self
            .db
            .lock()
            .unwrap()
            .query_row("SELECT run,state,since_ms,clear_ms FROM held WHERE thread=?", [&w.thread], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .optional()?
            .filter(|(r, _, _, _)| *r == run);
        let now = crate::now_ms();
        let (grace, _, agent_hold) = *self.hold.lock().unwrap();
        // Before a finished turn counts as the result: a sub-agent re-opened in place is open work again, and one
        // that closed during this turn means T3 is about to start the turn that reads it.
        let mut closed_during = false;
        if state == "completed" && open.agents.is_empty() {
            let started = runs.iter().find(|x| x["runId"] == run.as_str()).and_then(|x| x["startedAt"].as_str()).and_then(at);
            let (reopened, during) = self.recheck_subagents(&w.thread, &run, started).await?;
            if reopened {
                open = self.open_children(&w.thread)?;
            }
            closed_during = during;
        }
        let waiting = !open.agents.is_empty() || !open.commands.is_empty();
        if state == "completed" {
            if let Some((_, _, _, clear)) = held.as_ref().filter(|(_, s, _, _)| s == "released") {
                // Delivered at the hold limit while sub-agents still ran: the turn that reads them is still followed
                // (a watched thread stays watched); once they close and no such turn comes, following ends quietly.
                if waiting {
                    self.db.lock().unwrap().execute("UPDATE held SET clear_ms=NULL WHERE thread=?", [&w.thread])?;
                    return Ok(());
                }
                match clear {
                    None => {
                        self.db.lock().unwrap().execute("UPDATE held SET clear_ms=? WHERE thread=?", params![now as i64, w.thread])?;
                    }
                    Some(c) if now.saturating_sub(*c as u64) < grace => {}
                    Some(_) => {
                        self.db.lock().unwrap().execute("DELETE FROM held WHERE thread=?", [&w.thread])?;
                        self.unwatch(&w.thread, &kind)?;
                    }
                }
                return Ok(());
            }
            if waiting {
                // T3's waiting_for_children: a finished turn while its own work still runs is not the result.
                let Some((_, _, since, _)) = held else {
                    // Bug note 2026-11-18T17-15-37: a turn that answers a message, while the only work still open was
                    // started before that message, is the answer, not the wait. The Social media worker's nine render
                    // builders ran for 1.5 h; each of its replies to the relay's six crew_tells (17:00 to 17:09) was
                    // held for them, each new message restarted the hold, and none reached the relay. It goes out now,
                    // naming that work, and its later turns are followed as after a hold that ran out.
                    if self.answers_message(&w.thread, &run, &runs)? {
                        eprintln!("t3: {} run {run} answers a message; delivered while earlier work still runs", w.thread);
                        self.db.lock().unwrap().execute("INSERT OR REPLACE INTO held VALUES(?,?,'released',?,NULL)", params![w.thread, run, now as i64])?;
                        let background: Vec<String> = open.commands.iter().chain(&open.stale).cloned().collect();
                        let still = crate::text::still_with(&open.agents, &background, &open.unchecked);
                        return self.terminal_notice(&current, &state, still.as_deref(), true, permit).await;
                    }
                    self.db.lock().unwrap().execute("INSERT OR REPLACE INTO held VALUES(?,?,?,?,NULL)", params![w.thread, run, state, now as i64])?;
                    return Ok(());
                };
                self.db.lock().unwrap().execute("UPDATE held SET clear_ms=NULL WHERE thread=?", [&w.thread])?;
                // Background commands have their own limit (`open_children`); sub-agents are held this long at most.
                if !open.commands.is_empty() || now.saturating_sub(since as u64) < agent_hold {
                    return Ok(());
                }
                // The hold limit: the result goes out now, with the sub-agents it still waits on.
                eprintln!(
                    "t3: hold limit reached for {} run {run} after {} min; delivering while sub-agents still run: {}",
                    w.thread,
                    now.saturating_sub(since as u64) / 60_000,
                    open.agents.join("; ")
                );
                self.db.lock().unwrap().execute("UPDATE held SET state='released',clear_ms=NULL WHERE thread=?", [&w.thread])?;
                let still = crate::text::still_with(&open.agents, &open.stale, &open.unchecked);
                return self.terminal_notice(&current, &state, still.as_deref(), true, permit).await;
            }
            if let Some((_, _, _, clear)) = held {
                // Children closed after this turn ended: T3 normally starts a turn to read them; wait for it a moment.
                match clear {
                    None => {
                        self.db.lock().unwrap().execute("UPDATE held SET clear_ms=? WHERE thread=?", params![now as i64, w.thread])?;
                        return Ok(());
                    }
                    Some(c) if now.saturating_sub(c as u64) < grace => return Ok(()),
                    Some(_) => {}
                }
            } else if closed_during {
                // A background sub-agent closed while this turn ran (20 Oct 19:18: "Two of the three research
                // workers are back. Still waiting on …", the third had closed 3 s earlier): the same short wait for
                // the turn T3 starts to hand it over, which then supersedes this one.
                self.db.lock().unwrap().execute("INSERT OR REPLACE INTO held VALUES(?,?,?,?,?)", params![w.thread, run, state, now as i64, now as i64])?;
                return Ok(());
            }
        }
        self.db.lock().unwrap().execute("DELETE FROM held WHERE thread=?", [&w.thread])?;
        // Bug note 22-19-38 (task mcp:6b581c50, 22 Oct 22:07-22:35): a worker ended a turn after each benchmark shard
        // ("Shard 3 of 8 is running"), and each woke Heimdall with the same "still has background work running" list.
        // Heimdall has already been told about every background command this turn still waits on, so the turn is
        // progress: withheld, its reply rides in the next notice (the background work closing, a turn ending with
        // nothing open, a new command past its hold). Only the first such notice goes out (bug note 16-38-55), and
        // never more than `SUBAGENT_HOLD_MS` after it. Never withheld: a failed or stopped turn, one with a question,
        // one a message started (run 9 of that task, "GO INSTALL", is Heimdall's request; its answer is news), and one
        // T3 started to hand over finished sub-agents.
        let asks = crate::threads::live_requests(&t) > 0;
        let recent = |n: Option<u64>| n.is_some_and(|n| now.saturating_sub(n) < agent_hold);
        if state == "completed" && !asks && open.agents.is_empty() && (recent(open.repeat) || recent(open.repeat_all)) {
            let start: Option<String> = self.db.lock().unwrap().query_row("SELECT kind FROM run_starts WHERE thread=? AND run=?", params![w.thread, run], |r| r.get(0)).optional()?;
            // Only a background command's own notification (a monitor's stop included; monitors themselves do not
            // count): T3's hand-over of finished sub-agents ("t3") is news (review).
            if start.as_deref() == Some("notification") && recent(open.repeat) {
                return Ok(());
            }
            // A Monitor's event (bug notes 2026-10-24T20-06-04, 2026-10-25T21-22-04: "Labelling is at 135 of 318…
            // still waiting", "Shard 4 of 16 is done"), unless a sub-agent closed since that notice: then T3's
            // "Background activity updated" is handing its result over.
            if start.as_deref() == Some("activity") && open.monitors && recent(open.repeat_all) {
                let since = open.repeat_all.unwrap_or(0) as i64;
                let handed = self.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM closes WHERE thread=? AND ms>=?)", params![w.thread, since], |r| r.get::<_, bool>(0))?;
                if !handed {
                    return Ok(());
                }
            }
        }
        let still = crate::text::still_with(&[], &open.stale, &open.unchecked);
        self.terminal_notice(&current, &state, still.as_deref(), false, permit).await
    }
    /// A followed thread's pending questions (each once) and approval wait. An approval holds a running turn: once the
    /// run has ended T3's leftover count is stale, never the user's to give (bug notes 2026-10-28T02-20-08,
    /// 2026-11-02T14-56-51: T3 keeps the approval Heimdall's hook answered "pending" until the provider session
    /// closes). Questions T3 still lists are reported whatever the run's state.
    async fn pending_requests(&self, t: &Value, current: &Worker, who: &str, state: &str, permit: &DeliveryPermit) -> Result<()> {
        let thread = current.thread.as_str();
        let ids = crate::question_ids(&self.client, thread).await?;
        for id in &ids {
            let seen = self.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM questions WHERE thread=? AND id=?)", params![thread, id], |r| r.get::<_, bool>(0))?;
            if !seen {
                let q = crate::read_question(&self.client, thread, id).await?;
                self.emit(&format!("question:{thread}:{id}"), current, "question", &format!("{who} asks [request {id}]:\n{}", crate::text::question(&q)), permit).await?;
                self.db.lock().unwrap().execute("INSERT OR IGNORE INTO questions VALUES(?,?)", params![thread, id])?;
            }
        }
        let counted = t["pendingRequestCount"].as_u64().unwrap_or(0).saturating_sub(ids.len() as u64);
        // "waiting" with no question listed and nothing counted: an approval T3 shows but does not count (bug note
        // 2026-11-06T11-57-54).
        let counted = if counted == 0 && ids.is_empty() && t["status"] == "waiting" { 1 } else { counted };
        let approval = if counted > 0 && !terminal(state) { crate::waits_on_approval(&self.client, thread, t, counted).await? } else { None };
        let Some(approval) = approval else {
            self.db.lock().unwrap().execute("DELETE FROM approval_waits WHERE thread=?", [thread])?;
            return Ok(());
        };
        // Bug note 2026-11-04T18-30-26: once per request (its card's tool call, or the run when T3 shows no card), with
        // the command and Claude's reason and the link that opens the thread; the task's island reads the same record
        // (`approval_wait`).
        let run = current.run.as_deref().unwrap_or("idle");
        let link = t["link"].as_str().map(|l| l.trim_matches(['<', '>'])).filter(|l| !l.is_empty());
        self.db.lock().unwrap().execute(
            "INSERT OR REPLACE INTO approval_waits VALUES(?,?,?,?,?,?)",
            params![thread, run, approval.call, approval.text, link, crate::now_ms() as i64],
        )?;
        let id = match approval.call.as_deref() {
            Some(call) => format!("approval:{thread}:{run}:{call}"),
            None => format!("approval:{thread}:{run}"),
        };
        let open = link.map(|l| format!(" Open it: {l}")).unwrap_or_default();
        let asks = approval.text.as_deref().map(|t| format!(" It asks: {t}")).unwrap_or_default();
        self.emit(&id, current, "approval", &format!("{who} waits for an approval in T3; only {} can give it there.{asks}{open}", agent::identity::user()), permit).await?;
        Ok(())
    }
    /// Heimdall's own message started run `run` on `thread` (a `t3_thread_send`, the sign-in retry).
    pub(super) fn sent_run(&self, thread: &str, run: &str) -> Result<()> {
        self.db.lock().unwrap().execute("INSERT OR IGNORE INTO sent_runs VALUES(?,?,?)", params![thread, run, crate::now_ms() as i64])?;
        Ok(())
    }
    /// Bug note 2026-11-18T17-15-37: whether finished run `run` answers a message (Heimdall's own send or steer into
    /// it, or a user message that started it) while every sub-agent and background command still open was seen before
    /// the run started: work of an earlier turn, which this turn did not start and does not wait on. Work first seen
    /// during the run (started by it, or a sub-agent it resumed) keeps the usual hold.
    fn answers_message(&self, thread: &str, run: &str, runs: &[Value]) -> Result<bool> {
        let start: Option<String> = self.db.lock().unwrap().query_row("SELECT kind FROM run_starts WHERE thread=? AND run=?", params![thread, run], |r| r.get(0)).optional()?;
        if !(self.sent(thread, run)? || start.as_deref() == Some("user_message")) {
            return Ok(false);
        }
        let Some(started) = runs.iter().find(|x| x["runId"] == run).and_then(|x| x["startedAt"].as_str()).and_then(at).map(|n| n / 1_000_000) else { return Ok(false) };
        let newest: Option<i64> = self.db.lock().unwrap().query_row("SELECT MAX(since_ms) FROM children WHERE thread=?", [thread], |r| r.get(0))?;
        Ok(newest.is_some_and(|n| n < started))
    }
    fn sent(&self, thread: &str, run: &str) -> Result<bool> {
        Ok(self.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM sent_runs WHERE thread=? AND run=?)", [thread, run], |r| r.get(0))?)
    }
    /// Bug note 2026-12-04T10-54-28: the run Heimdall's message went into when T3 cancelled the queued run `dropped`
    /// that held it by moving it into the running turn (a steer): a message T3 marks sent by a tool, in another run,
    /// within 3 s of the cancel. With that run's status. None: the message really went nowhere.
    async fn promoted_into(&self, thread: &str, dropped: &str, runs: &[Value], t: &Value) -> Result<Option<(String, String)>> {
        let Some(cancelled) = runs.iter().find(|x| x["runId"] == dropped).and_then(|x| x["completedAt"].as_str()).and_then(at) else { return Ok(None) };
        let mut args = json!({"threadId":thread,"view":"messages","limit":100,"maxCharsPerItem":1,"runLimit":3});
        if let Some(n) = t["itemCount"].as_i64().filter(|n| *n > 100) {
            args["afterPosition"] = json!(n - 101);
        }
        let r = self.client.call("t3_thread_read", args).await?;
        let items = r["items"].as_array().map(Vec::as_slice).unwrap_or_default();
        // A message T3 cancelled with its run stays that run's; one it moved into the running turn does not.
        if items.iter().any(|i| i["type"] == "user_message" && i["runId"] == dropped) {
            return Ok(None);
        }
        let moved = items.iter().find(|i| {
            i["type"] == "user_message"
                && i["creationSource"] == "mcp"
                && i["runId"].as_str().is_some_and(|run| run != dropped)
                && i["updatedAt"].as_str().and_then(at).is_some_and(|u| (u - cancelled).abs() <= 3_000_000_000)
        });
        let Some(into) = moved.and_then(|i| i["runId"].as_str()) else { return Ok(None) };
        let status = runs.iter().chain(r["recentRuns"].as_array().into_iter().flatten()).find(|x| x["runId"] == into).and_then(|x| x["status"].as_str()).unwrap_or("running");
        Ok(Some((into.to_owned(), status.to_owned())))
    }
    /// The run Heimdall follows on `thread` and its state (`threads::followed_run`), with its own sends known.
    fn followed_run(&self, thread: &str, t: &Value, runs: &[Value], recorded: Option<(&str, &str)>) -> Result<(Option<String>, String)> {
        let sent: std::collections::HashSet<String> = {
            let db = self.db.lock().unwrap();
            let mut q = db.prepare("SELECT run FROM sent_runs WHERE thread=?")?;
            let rows = q.query_map([thread], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            rows
        };
        Ok(crate::threads::followed_run(t, runs, recorded, &|r| sent.contains(r)))
    }
    /// The approval a followed thread waits on right now, as the last pass saw it (bug note 2026-11-04T18-30-26), for
    /// its job island: a live run whose prompt Heimdall's hook did not answer. None once the run ends or the card's
    /// tool call has run.
    pub fn approval_wait(&self, thread: &str) -> Result<Option<ApprovalWait>> {
        Ok(self
            .db
            .lock()
            .unwrap()
            .query_row("SELECT run,text,link FROM approval_waits WHERE thread=?", [thread], |r| Ok(ApprovalWait { run: r.get(0)?, text: r.get(1)?, link: r.get(2)? }))
            .optional()?)
    }
    /// A watched thread after its result: the runs after `trail_run` (the last one reported). One whose first input
    /// is a message (the user's own turn), or that ended without any first input seen, ends the following; before that,
    /// the last continuation run that ended unreported is reported (with the ones before it). A run not started yet
    /// (queued, or no item yet) is decided on a later pass. Returns whether the following ended.
    async fn trail_decides(&self, w: &Worker, runs: &[Value], current: Option<&str>, trail_run: Option<&str>, permit: &DeliveryPermit) -> Result<bool> {
        let ordinal = |id: &str| runs.iter().find(|x| x["runId"] == id).and_then(|x| x["ordinal"].as_i64());
        let from = trail_run.and_then(ordinal);
        let mut later: Vec<&Value> = runs
            .iter()
            .filter(|x| match from {
                Some(f) => x["ordinal"].as_i64().is_some_and(|o| o > f),
                // The last reported run is no longer among the recent ones: only the current run is judged.
                None => x["runId"].as_str() == current && x["runId"].as_str() != trail_run,
            })
            .collect();
        later.sort_by_key(|x| x["ordinal"].as_i64());
        let mut continued: Option<&Value> = None;
        for x in later {
            let id = x["runId"].as_str().unwrap_or("");
            let status = x["status"].as_str().unwrap_or("");
            let start: Option<String> = self.db.lock().unwrap().query_row("SELECT kind FROM run_starts WHERE thread=? AND run=?", params![w.thread, id], |r| r.get(0)).optional()?;
            match start.as_deref() {
                Some("user_message") => {}
                None if terminal(status) => {}
                Some(_) => {
                    if terminal(status) {
                        continued = Some(x);
                    }
                    continue;
                }
                None => continue,
            }
            eprintln!("t3: {} run {id} was not started by T3 itself; following the thread ends", w.thread);
            if let Some(c) = continued {
                let (run, state) = (c["runId"].as_str().unwrap_or("").to_owned(), c["status"].as_str().unwrap_or("completed").to_owned());
                if let Some(t) = trail_run {
                    self.withhold(&w.thread, runs, t, Some(&run))?;
                }
                let done = Worker { thread: w.thread.clone(), run: Some(run), status: state.clone() };
                self.terminal_notice(&done, &state, None, true, permit).await?;
            }
            self.unwatch(&w.thread, "watch")?;
            return Ok(true);
        }
        Ok(false)
    }
    /// "Task 'name' (id)" or "Thread 'name' (id)" for a watched thread: who a notice is about.
    fn who(&self, thread: &str, live: Option<&str>, kind: &str) -> Result<String> {
        Ok(match self.title(thread, live)?.map(|t| crate::text::title(&t)).filter(|t| !t.is_empty()) {
            Some(name) if kind == "watch" => format!("Thread '{name}' ({thread})"),
            Some(name) => format!("Task '{name}' ({thread})"),
            None if kind == "watch" => format!("Thread {thread}"),
            None => format!("Task {thread}"),
        })
    }
    fn reconcile_monitor_failures(&self) -> Result<()> {
        let db=self.db.lock().unwrap();
        let keys=db.prepare("SELECT thread,run FROM workers WHERE archived=0 AND status IN ('preparing','queued','starting','running','waiting') AND run IS NOT NULL UNION SELECT thread,run FROM pending_finals")?.query_map([],|r|Ok(format!("{}:{}",r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?.collect::<rusqlite::Result<std::collections::HashSet<_>>>()?;
        self.actions.reconcile_monitor_failures(&keys)
    }
    /// Whether a followed thread needs this pass's full scan: it is working, holds a turn back, waits on children,
    /// asks something, or its latest turn has no notice yet. A settled one costs one state read per pass.
    async fn needs_scan(&self, w: &Worker) -> Result<bool> {
        if w.run.is_none() || !terminal(&w.status) {
            return Ok(true);
        }
        let pending: bool = self.db.lock().unwrap().query_row(
            "SELECT EXISTS(SELECT 1 FROM held WHERE thread=?1) OR EXISTS(SELECT 1 FROM children WHERE thread=?1) OR EXISTS(SELECT 1 FROM killed WHERE thread=?1 AND reported=0) OR EXISTS(SELECT 1 FROM workers WHERE thread=?1 AND (target_run IS NOT NULL OR trail_until<?2))",
            params![w.thread, crate::now_ms() as i64],
            |r| r.get(0),
        )?;
        if pending {
            return Ok(true);
        }
        let r = self.client.call("t3_thread_read", json!({"threadId":w.thread,"limit":1,"maxCharsPerItem":1,"runLimit":3})).await?;
        let t = &r["thread"];
        let (run, state) = self.followed_run(&w.thread, t, r["recentRuns"].as_array().map(Vec::as_slice).unwrap_or_default(), w.run.as_deref().map(|r| (r, w.status.as_str())))?;
        if run.as_deref() != w.run.as_deref() || state != w.status || crate::threads::live_requests(t) > 0 {
            return Ok(true);
        }
        let key = format!("terminal:{}:{}:{}", w.thread, w.run.as_deref().unwrap_or(""), w.status);
        Ok(!self.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM notices WHERE id=?)", [key], |r| r.get::<_, bool>(0))?)
    }
    /// Every followed thread once: a full scan where `needs_scan` says so. A failure is returned after all threads
    /// had their turn.
    pub async fn scan_all(&self, permit: &DeliveryPermit) -> Result<()> {
        self.retire_carried()?;
        let mut failed = None;
        for w in self.all()? {
            let r = async {
                if permit.run(self.needs_scan(&w)).await? {
                    permit.run(self.scan(&w, permit)).await
                } else {
                    Ok(())
                }
            }
            .await;
            if let Err(e) = r {
                // A rejected credential is the one the caller must see (it asks the user to connect again).
                let auth = |e: &anyhow::Error| e.to_string().starts_with("T3_AUTH_REQUIRED");
                if failed.as_ref().is_none_or(|f| !auth(f)) {
                    failed = Some(e);
                }
            }
        }
        if let Err(e) = permit.run(self.subagent_requests(permit)).await {
            if failed.is_none() {
                failed = Some(e);
            }
        }
        // After the scans: a task that recovered by itself since the last pass has ended its episode by now.
        if let Err(e) = self.auth_retries(permit).await {
            failed.get_or_insert(e);
        }
        // Tasks that failed on a usage limit, moved to an account with quota (bug note 2026-11-06T12-26-36).
        if let Err(e) = self.failover_moves(permit).await {
            failed.get_or_insert(e);
        }
        // Tasks whose job island the user closed, finished and reported by now: archived.
        if let Err(e) = permit.run(self.archive_cleared()).await {
            failed.get_or_insert(e);
        }
        failed.map_or(Ok(()), Err)
    }
    /// Questions and approvals of sub-agent threads (T3 `delegate_task` children, `relationshipToParent:
    /// "subagent"`), reported as their followed ancestor's: T3 counts a child's request only on the child, the
    /// observer leaves sub-agent threads to their parent, and a result held for that sub-agent would otherwise wait
    /// on a question nobody hears (review 20 Oct). One list of waiting threads per project with work in flight.
    async fn subagent_requests(&self, permit: &DeliveryPermit) -> Result<()> {
        let (projects, followed): (Vec<String>, std::collections::HashSet<String>) = {
            let db = self.db.lock().unwrap();
            let projects = db
                .prepare(
                    "SELECT DISTINCT project FROM workers WHERE archived=0 AND project!='' AND (status IN ('preparing','queued','starting','running','waiting')
                     OR EXISTS(SELECT 1 FROM held WHERE held.thread=workers.thread) OR EXISTS(SELECT 1 FROM children WHERE children.thread=workers.thread))",
                )?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let followed = db.prepare("SELECT thread FROM workers WHERE archived=0")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            (projects, followed)
        };
        for project in projects {
            permit.check()?;
            // Live threads, so a request T3 counts on a running child is seen as the observer sees one (bug note
            // 2026-11-01T00-15-42, `threads::asks`).
            let rows = self.page_threads(&project, &crate::threads::ACTIVE, 100, 5, true).await?;
            let parent_of = |id: &str| rows.iter().find(|r| r["threadId"] == id).and_then(|r| r["parentThreadId"].as_str().map(str::to_owned));
            // A live child whose row carries no request count (T3's list rows never do) may wait on an approval while
            // it reads "running" (bug note 2026-11-06T11-57-54): it is read below, once its followed ancestor is known.
            for child in rows.iter().filter(|r| r["relationshipToParent"] == "subagent" && (crate::threads::asks(r) || crate::threads::count_unknown(r))) {
                let Some(id) = child["threadId"].as_str() else { continue };
                // The nearest followed ancestor; a sub-agent's own sub-agent reports to the same task.
                let mut parent = child["parentThreadId"].as_str().map(str::to_owned);
                let mut root = None;
                for _ in 0..5 {
                    let Some(p) = parent.take() else { break };
                    if followed.contains(&p) {
                        root = Some(p);
                        break;
                    }
                    parent = match parent_of(&p) {
                        Some(up) => Some(up),
                        None => self.client.call("t3_thread_read", json!({"threadId":p,"limit":1,"maxCharsPerItem":1,"runLimit":1})).await?["thread"]["parentThreadId"]
                            .as_str()
                            .map(str::to_owned),
                    };
                }
                let Some(root) = root else { continue };
                if crate::threads::asks(child) {
                    self.subagent_request(&root, id, child, permit).await?;
                } else {
                    // One unreadable sub-agent never ends the pass for the others (night review, 6 Nov).
                    match self.subagent_shell(id, child).await {
                        Ok(Some(shell)) => self.subagent_request(&root, id, &shell, permit).await?,
                        Ok(None) => {}
                        Err(e) => eprintln!("t3: sub-agent {id} of {root} not read for approvals this pass: {e:#}"),
                    }
                }
            }
        }
        Ok(())
    }
    /// Bug note 2026-11-06T11-57-54: a live sub-agent whose list row carries no request count, read for its shell
    /// (`pendingRequestCount`, the run it is on); `None` when it holds none. One small read per live child of a
    /// followed task per pass; never cached, since a card arriving need not change the row T3 lists.
    async fn subagent_shell(&self, child: &str, row: &Value) -> Result<Option<Value>> {
        let r = self.client.call("t3_thread_read", json!({"threadId":child,"limit":1,"maxCharsPerItem":1,"runLimit":1})).await?;
        let mut shell = r["thread"].clone();
        if !shell.is_object() { return Ok(None) }
        // The list row's names fill what the shell leaves out (the title the notice uses).
        for k in ["title", "parentThreadId", "relationshipToParent", "latestRunId"] {
            if shell.get(k).is_none_or(Value::is_null) { shell[k] = row[k].clone(); }
        }
        Ok(crate::threads::asks(&shell).then_some(shell))
    }
    /// One waiting sub-agent thread's questions (each once) or its approval wait, as `root`'s notice. The thread id
    /// in the line is the one an answer (`t3_pending_request` respond) needs.
    async fn subagent_request(&self, root: &str, child: &str, row: &Value, permit: &DeliveryPermit) -> Result<()> {
        let w = self.db.lock().unwrap().query_row("SELECT thread,run,status FROM workers WHERE thread=?", [root], |r| {
            Ok(Worker { thread: r.get(0)?, run: r.get(1)?, status: r.get(2)? })
        })?;
        let who = self.who(root, None, &self.kind(root)?)?;
        let name = crate::text::title(row["title"].as_str().unwrap_or(""));
        let name = if name.trim().is_empty() { "sub-agent".to_owned() } else { name.replace(['\'', '\n'], " ") };
        let ids = crate::question_ids(&self.client, child).await?;
        for id in &ids {
            let seen = self.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM questions WHERE thread=? AND id=?)", params![child, id], |r| r.get::<_, bool>(0))?;
            if seen {
                continue;
            }
            let q = crate::read_question(&self.client, child, id).await?;
            let text = format!("{who} asks through its sub-agent '{name}' [thread {child}, request {id}]:\n{}", crate::text::question(&q));
            self.emit(&format!("question:{child}:{id}"), &w, "question", &text, permit).await?;
            self.db.lock().unwrap().execute("INSERT OR IGNORE INTO questions VALUES(?,?)", params![child, id])?;
        }
        // A card Heimdall's permission hook already answered (the hook answers delegate children of Heimdall's threads
        // too) is no wait (`crate::waits_on_approval`).
        let counted = row["pendingRequestCount"].as_u64().unwrap_or(0);
        if ids.is_empty() {
            if let Some(approval) = crate::waits_on_approval(&self.client, child, row, counted).await? {
                let run = row["latestRunId"].as_str().unwrap_or("idle");
                let asks = approval.text.as_deref().map(|t| format!(" It asks: {t}")).unwrap_or_default();
                let text = format!("{who}: its sub-agent '{name}' waits for an approval in T3; only {} can give it there [thread {child}].{asks}", agent::identity::user());
                let id = match approval.call.as_deref() {
                    Some(call) => format!("approval:{child}:{run}:{call}"),
                    None => format!("approval:{child}:{run}"),
                };
                self.emit(&id, &w, "approval", &text, permit).await?;
            }
        }
        Ok(())
    }
    /// Bug note 01-28-46 and ("none lost or duplicated"): the safety net behind the watcher, for an
    /// app tick (the watcher runs parts 1 and 3 itself on every pass, so also at startup). Every notice keeps its
    /// deterministic id, so nothing here ever wakes the agent twice for one run.
    /// 1. The outbox drains: a notice left waiting at a quit, or one whose delivery a quit cut short (the agent's
    ///    deliveries are deduplicated by id), goes out, even while T3 is unreachable.
    /// 2. A followed thread whose latest run has finished with no notice, not held back and with no open children:
    ///    the scan that should have reported it runs now (it reads T3).
    /// 3. A followed thread whose latest run's notice never reached the agent (its outbox row dropped for a newer
    ///    delivery epoch, or gone): the result is delivered once more, as `{id}:again`.
    /// Returns how many threads it acted on (2 and 3).
    pub async fn heartbeat(&self, permit: &DeliveryPermit) -> Result<usize> {
        let _pass = self.pass.lock().await;
        self.audit(true, permit).await
    }
    async fn audit(&self, rescan: bool, permit: &DeliveryPermit) -> Result<usize> {
        permit.check()?;
        // An undeliverable row or an acknowledgement timeout must not end the pass before its checks (and, in the
        // watcher, before the per-run waits are armed): the rows stay in the outbox for the next drain (night 3
        // review).
        match self.actions.drain(permit) {
            Ok(()) => self.audit_drain_failing.store(false, std::sync::atomic::Ordering::Relaxed),
            Err(e) => {
                permit.check()?;
                if !self.audit_drain_failing.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    eprintln!("t3: outbox not drained before the audit (its rows wait for the next drain): {e:#}");
                }
            }
        }
        self.retire_carried()?;
        let rows: Vec<(Worker, bool)> = self
            .db
            .lock()
            .unwrap()
            .prepare(
                "SELECT thread,run,status,EXISTS(SELECT 1 FROM held WHERE held.thread=workers.thread) OR EXISTS(SELECT 1 FROM children WHERE children.thread=workers.thread)
                 FROM workers WHERE archived=0 AND run IS NOT NULL ORDER BY rowid",
            )?
            .query_map([], |r| Ok((Worker { thread: r.get(0)?, run: r.get(1)?, status: r.get(2)? }, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let (mut acted, mut failed) = (0, None);
        for (w, _) in rows.into_iter().filter(|(w, busy)| terminal(&w.status) && !busy) {
            let key = format!("terminal:{}:{}:{}", w.thread, w.run.as_deref().unwrap_or(""), w.status);
            let noticed: Option<String> = self.db.lock().unwrap().query_row("SELECT kind FROM notices WHERE id=?", [&key], |r| r.get(0)).optional()?;
            let r = match noticed.as_deref() {
                None if rescan => {
                    acted += 1;
                    permit.run(self.scan(&w, permit)).await
                }
                Some("terminal") if matches!(self.actions.outbox_state(&key)?.map(|(d, _)| d), None | Some(-1)) => {
                    let again = format!("{key}:again");
                    if self.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM notices WHERE id=?)", [&again], |r| r.get::<_, bool>(0))? {
                        continue;
                    }
                    eprintln!("t3: the notice {key} never reached the agent; delivering it again");
                    acted += 1;
                    permit.run(self.terminal_notice_as(&w, &w.status, None, true, Some(again), permit)).await
                }
                _ => continue,
            };
            if let Err(e) = r {
                failed.get_or_insert(e);
            }
        }
        failed.map_or(Ok(acted), Err)
    }
    /// The withheld turns of result notices whose delivery failed at first (`carried`): retired once the notice or
    /// the heartbeat's `:again` resend of it reached the agent.
    fn retire_carried(&self) -> Result<()> {
        // Review 19 Nov (S1): kill lines of notices the outbox has delivered since are said now.
        let waiting: Vec<String> = self.db.lock().unwrap().prepare("SELECT DISTINCT notice FROM killed_pending")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        for key in waiting {
            let delivered = |id: &str| -> Result<bool> { Ok(self.actions.outbox_state(id)?.is_some_and(|(d, _)| d == 1)) };
            if delivered(&key)? || delivered(&format!("{key}:again"))? {
                let db = self.db.lock().unwrap();
                db.execute("UPDATE killed SET reported=1 WHERE EXISTS(SELECT 1 FROM killed_pending p WHERE p.notice=?1 AND p.thread=killed.thread AND p.id=killed.id)", [&key])?;
                db.execute("DELETE FROM killed_pending WHERE notice=?1", [&key])?;
            }
        }
        let keys: Vec<String> = self.db.lock().unwrap().prepare("SELECT DISTINCT notice FROM carried")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        for key in keys {
            let delivered = |id: &str| -> Result<bool> { Ok(self.actions.outbox_state(id)?.is_some_and(|(d, _)| d == 1)) };
            if delivered(&key)? || delivered(&format!("{key}:again"))? {
                let db = self.db.lock().unwrap();
                db.execute("DELETE FROM withheld WHERE EXISTS(SELECT 1 FROM carried c WHERE c.notice=?1 AND c.thread=withheld.thread AND c.run=withheld.run)", [&key])?;
                db.execute("DELETE FROM carried WHERE notice=?1", [&key])?;
            }
        }
        Ok(())
    }
    /// After a restart, one short notice listing the T3 work the agent still follows, one line
    /// each with its state, so it can re-check them. None when nothing is followed.
    /// ---- relay envelope (bug note 2026-11-21T20-25-31) ---- Only work still running, or finished with its result not
    /// yet reported: a finished task or idle crewmate whose result already reached the agent is one count at the end
    /// (21 Nov: each restart listed the same six done tasks again, with what the user heard of each), and with only those
    /// there is no notice.
    pub fn restart_notice(&self, reachable: bool) -> Result<Option<String>> {
        let rows: Vec<(String, Option<String>, String, String, Option<String>)> = self
            .db
            .lock()
            .unwrap()
            .prepare("SELECT thread,title,status,kind,run FROM workers WHERE archived=0 ORDER BY rowid")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
            .collect::<rusqlite::Result<_>>()?;
        if rows.is_empty() {
            return Ok(None);
        }
        let mut lines = vec![if reachable {
            "Heimdall restarted. T3 work you still follow (its results still arrive as notices):".to_owned()
        } else {
            "Heimdall restarted; T3 is not reachable yet. T3 work you still follow, as last seen:".to_owned()
        }];
        let mut reported = 0;
        for (thread, title, status, kind, run) in rows {
            let open = self.open_children(&thread)?;
            let state = crate::text::task_state(&status, open.agents.len(), open.commands.len());
            let waits = state == "done" && self.waits_for_answer(&thread, run.as_deref())?;
            if state == "done" && !waits && self.result_noticed(&thread, run.as_deref())? {
                reported += 1;
                continue;
            }
            let what = if kind == "watch" { "thread" } else { "task" };
            // Bug note 2026-11-14T09-16-42: what the user already heard of it, so a new relay or a restarted agent knows.
            let extra = if waits { crate::text::waits_open() } else { String::new() };
            lines.push(format!("- {what} {}{}", crate::text::task_line(&thread, title.as_deref(), &state, &extra), self.told_suffix(&thread)?));
        }
        // Nothing running and nothing unreported: no news, no notice.
        if lines.len() == 1 {
            return Ok(None);
        }
        match reported {
            0 => {}
            1 => lines.push("- 1 more is done, its result already reported.".to_owned()),
            n => lines.push(format!("- {n} more are done, their results already reported.")),
        }
        Ok(Some(lines.join("\n")))
    }
    /// Whether the result of `thread`'s run `run` already reached the agent (or its crewmate's quiet record).
    fn result_noticed(&self, thread: &str, run: Option<&str>) -> Result<bool> {
        let Some(run) = run else { return Ok(false) };
        Ok(self.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM notices WHERE thread=?1 AND run=?2 AND kind IN ('terminal','crew','adopted','quiet'))", params![thread, run], |r| r.get::<_, bool>(0))?)
    }
    /// Whether `thread` stays open because run `run`'s delivered reply waits on his answer (merged review N8).
    fn waits_for_answer(&self, thread: &str, run: Option<&str>) -> Result<bool> {
        let Some(run) = run else { return Ok(false) };
        Ok(self.db.lock().unwrap().query_row("SELECT EXISTS(SELECT 1 FROM observer_meta WHERE key=?1 AND value=?2)", params![format!("waits:{thread}"), run], |r| r.get::<_, bool>(0))?)
    }
    // ---- end relay envelope ----
    /// The restart notice, once per app process and store; a later start of the agent in the same process (a model
    /// switch) is not a restart. Once it is in the outbox it is announced: a drain that times out (Pi still starting)
    /// leaves it to the next drain under the same id, never a second notice with fresh text; one an Agent Off/On
    /// dropped before it reached the agent is re-armed under that id (night 3 review).
    async fn announce_restart(&self, reachable: bool, permit: &DeliveryPermit) -> Result<()> {
        let announced = ANNOUNCED.lock().unwrap().iter().find(|(p, _)| *p == self.path).map(|(_, id)| id.clone());
        match announced {
            Some(None) => return Ok(()),
            Some(Some(id)) => {
                let dropped = self.actions.outbox_state(&id)?.is_some_and(|(d, epoch)| d == -1 || (d == 0 && epoch != permit.generation() as i64));
                if !dropped {
                    return Ok(());
                }
                let Some(text) = self.restart_notice(reachable)? else { return Ok(()) };
                self.actions.outbox_rearm(&id, &text, permit)?;
            }
            None => {
                let text = self.restart_notice(reachable)?;
                let id = text.as_ref().map(|_| format!("t3-restarted:{}", crate::now_ms()));
                if let (Some(id), Some(text)) = (&id, &text) {
                    self.actions.enqueue(id, text, permit)?;
                }
                ANNOUNCED.lock().unwrap().push((self.path.clone(), id.clone()));
                if id.is_none() {
                    return Ok(());
                }
            }
        }
        if let Err(e) = self.actions.drain(permit) {
            eprintln!("t3: restart notice waits in the outbox: {e:#}");
        }
        Ok(())
    }
    /// One event-backed wait per active run and one 30-second control-plane pass.
    /// Gate cancellation drops wait futures; terminal/idle runs never re-arm.
    pub async fn watch(
        self: Arc<Self>,
        gate: Arc<DeliveryGate>,
        mut stop: tokio::sync::watch::Receiver<bool>,
    ) {
        if *stop.borrow() {
            return;
        }
        let inner = self.watch_inner(gate, stop.clone());
        tokio::select! {
            biased;
            _=async{loop{if stop.changed().await.is_err()||*stop.borrow(){break;}}}=>{},
            _=inner=>{},
        }
    }
    async fn watch_inner(
        self: Arc<Self>,
        gate: Arc<DeliveryGate>,
        mut stop: tokio::sync::watch::Receiver<bool>,
    ) {
        let mut tick = tokio::time::interval(Duration::from_secs(30));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut tasks: tokio::task::JoinSet<(String, Worker, Result<Value>)> =
            tokio::task::JoinSet::new();
        let mut waiting = std::collections::HashSet::new();
        // Event-backed waits on other threads' runs (observer.rs): a completion triggers a pass at once.
        let mut global: tokio::task::JoinSet<(String, Result<Value>)> = tokio::task::JoinSet::new();
        let mut global_waiting = std::collections::HashSet::new();
        // A run whose wait already returned is never waited on again: no hot loop if T3's list and wait disagree.
        let mut global_done = std::collections::HashSet::new();
        // The end of a held result's grace that already started a pass: a failing pass retries on the tick, never in a loop.
        let mut hold_fired: Option<u64> = None;
        loop {
            // A held result is decided when its grace ends, not at the next 30-second pass (bug note 22 Oct 15:35).
            let hold_due = self.hold_due(hold_fired);
            tokio::select! {
                biased;
                _=stop.changed()=>{if *stop.borrow(){break;}},
                joined=tasks.join_next(),if !tasks.is_empty()=>{
                    if let Some(Ok((key,w,r)))=joined {
                        waiting.remove(&key);
                        if r.as_ref().err().is_some_and(|e|e.downcast_ref::<agent::delivery::DeliveryBlocked>().is_some()){continue;}
                        let timed_out=r.as_ref().is_ok_and(|v|v["timedOut"]==true);
                        if let Ok(permit)=gate.permit() {
                            let _pass=self.pass.lock().await;
                            let result=async {
                                let result=r?;
                                if let Some(state)=result["status"].as_str().filter(|s|terminal(s)) {
                                    permit.with(||{self.db.lock().unwrap().execute("UPDATE workers SET status=? WHERE thread=? AND run=?",params![state,w.thread,w.run])?;Ok(())})?;
                                }
                                // The scan decides: a result, a held turn (children still working), or a new turn.
                                permit.run(self.scan(&w,&permit)).await
                            }.await;
                            self.pass_done();
                            if permit.check().is_ok(){
                                let _=self.actions.monitor_failure(&key,result.is_err());
                                if result.is_err(){let _=self.monitoring(true,&permit).await;}
                                // A wait that timed out on a run still working waits again at once: a run ending in the
                                // gap before the next pass is reported when it ends, not up to 30 s later.
                                if timed_out && result.is_ok() {
                                    for w in self.active().unwrap_or_default().into_iter().filter(|x|x.thread==w.thread) {self.arm(&mut tasks,&mut waiting,w,&permit);}
                                }
                            }
                        }
                    } else if let Ok(permit)=gate.permit() {
                        tasks.abort_all();waiting.clear();
                        let _=self.actions.monitor_failure("wait-supervisor",true);
                        let _=self.monitoring(true,&permit).await;
                    }

                },
                joined=global.join_next(),if !global.is_empty()=>{
                    if let Some(Ok((key,r)))=joined {
                        global_waiting.remove(&key);
                        if r.is_ok_and(|v|v["timedOut"]!=true) {if global_done.len()>10_000{global_done.clear();}global_done.insert(key);self.changed.notify_one();}
                    }
                },
                _=async{tokio::select!{_=tick.tick()=>{},_=self.changed.notified()=>{},_=hold_sleep(hold_due)=>{}}}=>{
                    if hold_due.is_some_and(|due|crate::now_ms()>=due) {hold_fired=hold_due;}
                    let Ok(permit)=gate.permit()else{tasks.abort_all();waiting.clear();global.abort_all();global_waiting.clear();continue;};
                    let pass_lock=self.pass.lock().await;
                    // Notices left waiting at a quit go out first, whatever T3's state (heartbeat part 1).
                    let _=self.actions.drain(&permit);
                    let pass=async {
                        permit.run(self.reconcile_launches(&permit)).await?;
                        permit.run(self.retry_finals(&permit)).await?;
                        // Connect (pairing automatically) before deciding whether the user must click Connect T3.
                        let reach=self.client.auto_connect().await;
                        let offline=self.reachability(&reach,&permit)?;
                        if self.connection()==super::observer::ConnectionState::SignInRequired || (!offline && self.client.expiry_notice()?) {self.connect_prompt(&permit)?;}
                        // Crewmates: their inbox, schedules, resumes, sub-job wakes and lost threads (crew.rs). Before the
                        // scans: a crew thread gone from T3 is let go here, so its failing read does not end the pass.
                        if !offline { if let Some(crew)=self.crew() { if let Err(e)=permit.run(crew.pass(&permit)).await { eprintln!("t3: crew pass: {e:#}"); } } }
                        if let Err(e)=self.scan_all(&permit).await {
                            if e.to_string().starts_with("T3_AUTH_REQUIRED") {self.set_connection_sign_in();self.connect_prompt(&permit)?;}
                            return Err(e);
                        }
                        // Heartbeat part 3 (a notice that never reached the agent); the scans above were part 2.
                        permit.run(self.audit(false,&permit)).await?;
                        for w in self.active()? {self.arm(&mut tasks,&mut waiting,w,&permit);}
                        self.actions.drain(&permit)?;
                        self.retire()?;self.actions.retire()?;
                        Ok::<_,anyhow::Error>(())
                    }.await;
                    if permit.check().is_ok(){
                        // Reconcile even when final collection or scanning failed:
                        // archived/superseded wait keys no longer own retry work.
                        let reconcile=self.reconcile_monitor_failures();
                        let _=self.actions.monitor_failure("control-plane",pass.is_err() || reconcile.is_err());
                        if pass.is_ok(){let _=self.actions.monitor_failure("wait-supervisor",false);}
                        let unavailable=self.actions.monitor_failed().unwrap_or(true);
                        let _=self.monitoring(unavailable,&permit).await;
                        // The restart notice, after the first pass (states fresh from T3 when it is reachable).
                        if let Err(e)=self.announce_restart(pass.is_ok(),&permit).await {eprintln!("t3: restart notice not sent: {e:#}");}
                    }
                    drop(pass_lock);
                    // Every T3 thread, not only Heimdall's tasks. Its failures never mark worker monitoring.
                    match permit.run(self.observe(&permit)).await {
                        Ok(waits) => for (thread,run) in waits {
                            if global.len()>=super::observer::MAX_WAITS {break;}
                            let key=format!("{thread}:{run}");
                            if global_done.contains(&key) || !global_waiting.insert(key.clone()) {continue;}
                            let this=self.clone();let permit=permit.clone();
                            global.spawn(async move{let r=permit.run(this.client.call_deadline("t3_thread_wait",json!({"threadId":thread,"runId":run,"timeoutMs":55000}),Duration::from_secs(65))).await;(key,r)});
                        },
                        Err(e) => super::observer::log_failure(&e),
                    }
                    self.pass_done();

                }
            }
        }
        tasks.abort_all();
        global.abort_all();
        while tasks.join_next().await.is_some() {}
        while global.join_next().await.is_some() {}
    }
}
impl Workers {
    /// One event-backed wait on a followed run, unless one is already waiting on it.
    fn arm(
        self: &Arc<Self>,
        tasks: &mut tokio::task::JoinSet<(String, Worker, Result<Value>)>,
        waiting: &mut std::collections::HashSet<String>,
        w: Worker,
        permit: &DeliveryPermit,
    ) {
        let Some(run) = &w.run else { return };
        let key = format!("{}:{run}", w.thread);
        if !waiting.insert(key.clone()) {
            return;
        }
        let (this, permit) = (self.clone(), permit.clone());
        tasks.spawn(async move {
            let r = permit.run(this.client.call_deadline("t3_thread_wait", json!({"threadId":w.thread,"runId":w.run,"timeoutMs":55000}), Duration::from_secs(65))).await;
            (key, w, r)
        });
    }
}
/// Until `due` (wall-clock ms; at once when it has passed), or never.
async fn hold_sleep(due: Option<u64>) {
    match due {
        Some(due) => tokio::time::sleep(Duration::from_millis(due.saturating_sub(crate::now_ms()))).await,
        None => std::future::pending().await,
    }
}
/// What `Workers::closes_itself` decided for a finished task: it closes, or it stays open for the delegated tasks it
/// still waits on (the line naming them; bug note 2026-11-12T00-19-55).
enum Close {
    Closes,
    /// It stays open: its reply waits on the user (`text::waits_on_user`).
    Waits,
    Kept(String),
}
/// The work a followed thread still waits on (`Workers::open_children`): sub-agent labels, background commands
/// still within `BACKGROUND_HOLD_MS`, and background commands past it.
struct Open {
    agents: Vec<String>,
    commands: Vec<String>,
    stale: Vec<String>,
    /// Background commands past the hold that nothing can check (no output file known).
    unchecked: Vec<String>,
    /// Some(ms) when every background command past the hold (`stale` and `unchecked`, at least one) was named by a
    /// delivered notice, the earliest at `ms` (bug note 22-19-38).
    repeat: Option<u64>,
    /// `repeat` over every background item past the hold, monitors included (a monitor's own event turns).
    repeat_all: Option<u64>,
    /// A Claude Monitor of the thread still runs.
    monitors: bool,
    /// `unchecked` commands started within `UNCHECKED_HOLD_MS`: nothing proves they ended, so a cleared task is not
    /// archived over them (`archive_if_finished`).
    unchecked_recent: usize,
    /// `stale` commands whose output file no longer exists, and those of them started within `UNCHECKED_HOLD_MS`.
    stale_gone: usize,
    stale_gone_recent: usize,
}
// ---- Lane S (night 10–11 Nov, proposal 5): delegate_task's target is optional. ----
/// The model a task gets when its brief names none in the personal edition: 79% of 363 delegations named it, with
/// medium effort in 66%. The public edition names no vendor: it takes the user's own T3 providers (`catalog_default`).
#[cfg(not(feature = "public"))]
pub const DEFAULT_TASK_MODEL: &str = "claude-opus-5-5";
#[cfg(not(feature = "public"))]
pub const DEFAULT_TASK_EFFORT: &str = "medium";
/// `target` with its defaults: no model means Claude Opus 5.5 at medium effort (an effort given still wins). The
/// account is left open, so `selection` picks the Claude account with quota left (`failover::default_account`).
#[cfg(not(feature = "public"))]
pub fn default_target(target: &Value) -> Value {
    if target["model"].as_str().is_some_and(|m| !m.trim().is_empty()) {
        return target.clone();
    }
    let mut t = if target.is_object() { target.clone() } else { json!({}) };
    t["model"] = json!(DEFAULT_TASK_MODEL);
    if t["options"]["effort"].is_null() {
        if !t["options"].is_object() {
            t["options"] = json!({});
        }
        t["options"]["effort"] = json!(DEFAULT_TASK_EFFORT);
    }
    t
}
/// The public edition: `target` as given. Without a model, `selection` takes `catalog_default` from T3's live catalog
/// (the providers this user set up in T3), with that model's own default options.
#[cfg(feature = "public")]
pub fn default_target(target: &Value) -> Value {
    if target.is_object() { target.clone() } else { json!({}) }
}
// ---- night1202 persona-crew ----
/// Bug note 2026-12-01T22-24-23: the accounts a task naming no account may really go to, out of `live` (the candidates
/// already allowed, `agent::accounts::allowed`, and not seen dead, in T3's order). A Claude model (`claude-*`) goes to a
/// Claude account when any offers it: another harness that also lists the model (antigravity offered claude-opus-5-5
/// beside both Claude accounts at 22:22 on 1 Dec) is a second route, never a reason to ask. `accounts`: the quota
/// reading, which tells a Claude account by its kind (`failover::is_claude`).
pub fn choosable<'a>(model_id: &str, live: &[&'a str], accounts: &[agent::accounts::AccountQuota]) -> Vec<&'a str> {
    let claude: Vec<&'a str> = live.iter().copied().filter(|i| crate::failover::is_claude(i, accounts)).collect();
    if model_id.starts_with("claude") && !claude.is_empty() { claude } else { live.to_vec() }
}
// ---- end night1202 persona-crew ----
/// The model a task without one gets from T3's live catalog (`orchestrator_capabilities`), never a hard-coded vendor:
/// the model T3 says the caller runs (`inheritedProviderInstanceId`/`inheritedModel`) when it is usable, else the first
/// usable provider's (enabled, full access) model T3 marks as default (`isDefault`/`default`), else its first listed
/// model. `provider` (target.providerInstanceId) limits it to that provider. Returns (provider, model); None when T3
/// lists no usable model.
pub fn catalog_default(catalog: &Value, provider: Option<&str>) -> Option<(String, String)> {
    let usable = |p: &Value| {
        let disabled = p["constraints"].as_array().into_iter().flatten().any(|c| c.as_str().is_some_and(|c| c.contains("disabled")));
        let full_access = p["runtimeModes"].is_null() || p["runtimeModes"].as_array().is_some_and(|m| m.iter().any(|x| x == "full-access"));
        !disabled && full_access && provider.is_none_or(|id| p["providerInstanceId"] == id)
    };
    let mut providers: Vec<&Value> = catalog["providers"].as_array().into_iter().flatten().filter(|p| usable(p)).collect();
    // ---- night1130 review 1130 #2 ---- the default comes from the accounts the user allowed and not seen dead first, then
    // allowed ones (`selection` then says why it cannot run), and an account off his list only last, so `selection`
    // refuses it with ACCOUNT_NOT_ALLOWED rather than "no usable model".
    let now = crate::now_ms();
    let rank = |p: &Value| {
        let id = p["providerInstanceId"].as_str().unwrap_or("");
        (!agent::accounts::allowed(id), agent::accounts::gone(id, now).is_some())
    };
    providers.sort_by_key(|p| rank(p));
    let best = providers.iter().filter(|p| p["models"].as_array().is_some_and(|m| !m.is_empty())).map(|p| rank(p)).min();
    // ---- end night1130 review 1130 #2 ----
    if let (Some(id), Some(model)) = (catalog["inheritedProviderInstanceId"].as_str(), catalog["inheritedModel"].as_str()) {
        let listed = providers.iter().any(|p| p["providerInstanceId"] == id && p["models"].as_array().is_some_and(|m| m.iter().any(|m| m["id"] == model)) && Some(rank(p)) == best);
        if listed {
            return Some((id.to_owned(), model.to_owned()));
        }
    }
    providers.iter().find_map(|p| {
        let models = p["models"].as_array()?;
        let model = models.iter().find(|m| m["isDefault"] == true || m["default"] == true).or_else(|| models.first())?;
        Some((p["providerInstanceId"].as_str()?.to_owned(), model["id"].as_str()?.to_owned()))
    })
}
// ---- end lane S ----
/// `delegate_task`'s answer, from its durable result (also on replay).
fn started_line(r: &Value) -> String {
    let id = r["task_id"].as_str().unwrap_or("?");
    let title = crate::text::title(r["title"].as_str().unwrap_or(""));
    let mut model = r["model"].as_str().unwrap_or("").to_owned();
    for (k, v) in r["options"].as_object().into_iter().flatten() {
        model.push_str(&format!(", {k} {}", v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string())));
    }
    let how = if r["recovered"] == true { "Recovered the earlier start of" } else { "Started" };
    let place = match (r["worktree"].as_str(), r["branch"].as_str()) {
        (Some(folder), Some(branch)) => format!(" in its own git worktree {folder} (branch {branch})"),
        _ => String::new(),
    };
    format!("{how} '{title}' as task {id} ({model}){place}. Its result arrives as a notice when it is done; end your turn.")
}
fn launch_kind(kind: &str) -> bool {
    matches!(kind, "delegate_task" | "t3_worker_start")
}
/// Review 1111: whether `path` (a real path) is inside the Work at `vault`, where Claude Code loads its CLAUDE.md.
fn in_vault(path: &Path, vault: &Path) -> bool {
    std::fs::canonicalize(vault).is_ok_and(|r| path.starts_with(&r) && r.join("CLAUDE.md").is_file())
}
impl Workers {
    /// The default project folder of a task (`set_default_folder`), when it exists.
    fn default_path(&self) -> Option<String> {
        let path = self.default_folder.lock().unwrap().clone()?;
        path.is_dir().then(|| path.to_string_lossy().into_owned())
    }
}
/// The git checkout holding `path`: its top folder and the repository's common git folder (shared by all of a
/// repository's worktrees), both real paths. None outside a repository or when git fails.
async fn checkout(path: &Path) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    let run = tokio::process::Command::new("git")
        .arg("-C")
        .arg(path)
        .args(["rev-parse", "--path-format=absolute", "--show-toplevel", "--git-common-dir"])
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(Duration::from_secs(5), run).await.ok()?.ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    let mut lines = text.lines();
    let top = std::fs::canonicalize(lines.next()?.trim()).ok()?;
    let common = std::fs::canonicalize(lines.next()?.trim()).ok()?;
    Some((top, common))
}
/// A brief under the default task prompt: the prompt, the approvals block (`AVOID_APPROVALS`), a rule, then
/// Heimdall's brief.
fn with_preamble(preamble: Option<&str>, task: &str) -> String {
    match preamble {
        Some(p) => format!("{p}\n\n{AVOID_APPROVALS}\n\n---\n\n{task}"),
        None => task.to_owned(),
    }
}
/// Bug note 2026-11-06T11-57-54, part 2 (fewer approvals): what Claude Code still asks about in full-access mode
/// (bypassPermissions keeps a few checks; Heimdall's permission hook answers most, but a card it misses stops the task
/// until the user finds it in T3). Steering, not allowing: no ask is answered automatically here.
pub const AVOID_APPROVALS: &str = "\
- Claude Code still stops for approval on a few commands even in full-access mode, and nobody is there to click.
  Write commands so it never asks: delete with `rm -rf` on literal absolute paths (no variables, globs, `~`, `..`,
  `$(...)` or relative paths in what you delete); no here-documents or `$(...)` around a delete; never write to
  `.claude/` settings, `.git/` internals, shell profiles or other config outside your folder unless the brief asks;
  sub-agents get `delegate_task` in full-access mode. Put the same line in every brief you give a sub-agent.";
/// `delegate_task`'s workspace binding in `project` for `path`, the brief to send, and the worktree Heimdall made for
/// the task (its folder and branch), if any. T3 binds a thread to its project's root, to an existing worktree of the
/// project's own repository, or to a new worktree made from that repository; a thread has no other working folder,
/// and T3 provisions a worktree by running git at the project root (bug note 02-50-34: `path` Projects/Heimdall,
/// isolation worktree, failed in T3's "GitWorkflowService.hasCommit (<the Work>)": the Work is no
/// repository). So:
/// - isolation worktree, `path` inside the project's own repository (the root is that repository's top): T3's own
///   worktree from it.
/// - isolation worktree, `path` in another repository (a project inside the Work without a T3 project of its own):
///   Heimdall makes the worktree from the repository holding `path` (`make_worktree`); the thread runs at the root and
///   the brief starts by naming the folder in that worktree. Outside any repository: refused (nothing to isolate).
/// - shared: the root, or the existing worktree of the project's repository that holds `path`. A folder in another
///   repository is never a `worktreePath` (T3 rejects it): the thread runs at the root, told the folder to work in.
async fn workspace(project: &Value, path: &Path, isolate: bool, branch: Option<&Value>, task: &str, title: &str, op: &str) -> Result<(Value, String, Option<(PathBuf, String)>)> {
    let root = std::fs::canonicalize(project["workspaceRoot"].as_str().context("T3 project root missing")?)?;
    let (here, home) = (checkout(path).await, checkout(&root).await);
    let root_repo = home.as_ref().is_some_and(|(top, _)| *top == root);
    let same_repo = root_repo && matches!((&here, &home), (Some((_, a)), Some((_, b))) if a == b);
    let elsewhere = |folder: &Path, how: &str| format!("Working folder: {} ({how}this thread starts in {}; work in the folder named here).\n\n{task}", folder.display(), root.display());
    if isolate {
        if !same_repo {
            let Some((top, common)) = &here else {
                anyhow::bail!("ISOLATION_UNAVAILABLE: {} is not inside a git repository, so it has no worktrees; call delegate_task without isolation", path.display());
            };
            let branch = branch.map(|b| b.as_str().context("branch must be a string")).transpose()?;
            let (folder, branch) = make_worktree(top, common, path, branch, title, op).await?;
            let repo = main_checkout(top, common);
            let brief = elsewhere(&folder, &format!("a new git worktree of {} on branch {branch}, made for this task; ", repo.display()));
            return Ok((json!({"type":"root"}), brief, Some((folder, branch))));
        }
        let mut w = json!({"type":"worktree","baseRef":"HEAD","startFromOrigin":false});
        if let Some(b) = branch {
            w["branch"] = b.clone();
        }
        return Ok((w, task.to_owned(), None));
    }
    if path == root {
        return Ok((json!({"type":"root"}), task.to_owned(), None));
    }
    match &here {
        // Another worktree of the project's own repository.
        Some((top, _)) if same_repo && *top != root => Ok((json!({"type":"existing_worktree","worktreePath":top}), task.to_owned(), None)),
        // A folder of the project's own checkout: the root is that checkout.
        _ if same_repo => Ok((json!({"type":"root"}), task.to_owned(), None)),
        // A folder T3 cannot bind: the thread starts at the root and is told where to work.
        _ => Ok((json!({"type":"root"}), elsewhere(path, ""), None)),
    }
}
/// The main checkout of the repository whose checkout `top` has the common git folder `common` (the folder holding
/// `.git`); `top` itself for a repository without one (a bare repository's worktree).
fn main_checkout(top: &Path, common: &Path) -> PathBuf {
    match (common.file_name(), common.parent()) {
        (Some(name), Some(parent)) if name == ".git" => parent.to_path_buf(),
        _ => top.to_path_buf(),
    }
}
/// A new git worktree of the repository holding `path` (checkout `top`, common git folder `common`): a new branch starts
/// from the HEAD of that checkout, an existing `branch` is checked out as it is, beside the repository's main checkout as `<main>-<branch>` (the Work's convention: Projects/Heimdall
/// and Projects/Heimdall-agent). The branch is `branch`, or `heimdall/<title>-<id>` from the action id, so a replay of
/// the same call finds the worktree it made and reuses it. Returns the folder matching `path` inside the worktree.
async fn make_worktree(top: &Path, common: &Path, path: &Path, branch: Option<&str>, title: &str, op: &str) -> Result<(PathBuf, String)> {
    let slug = |text: &str| {
        let s: String = text.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
        let s = s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
        let s: String = s.chars().take(40).collect();
        s.trim_end_matches('-').to_owned()
    };
    let branch = match branch {
        Some(b) => b.to_owned(),
        None => {
            let name = Some(slug(title)).filter(|s| !s.is_empty()).unwrap_or_else(|| "task".into());
            let digest = crate::body_digest(op);
            let id = digest.strip_prefix("sha256:").unwrap_or(&digest);
            format!("heimdall/{name}-{}", &id[..8.min(id.len())])
        }
    };
    let main = main_checkout(top, common);
    let base = format!("{}-{}", main.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "repo".into()), slug(&branch));
    let parent = main.parent().context("the repository has no parent folder")?;
    let inside = path.strip_prefix(top).unwrap_or(Path::new("")).to_path_buf();
    let place = |f: PathBuf| if inside.as_os_str().is_empty() { f } else { f.join(&inside) };
    let git = |args: Vec<std::ffi::OsString>| async move {
        let run = tokio::process::Command::new("git").arg("-C").arg(top).args(&args).kill_on_drop(true).output();
        let out = tokio::time::timeout(Duration::from_secs(120), run).await.context("git timed out")??;
        anyhow::Ok(out)
    };
    // A worktree already on the branch: this call's own (made by an earlier attempt of it), or someone else's.
    let list = git(vec!["worktree".into(), "list".into(), "--porcelain".into()]).await?;
    let mut current: Option<PathBuf> = None;
    for line in String::from_utf8_lossy(&list.stdout).lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            current = Some(PathBuf::from(p));
        } else if line.strip_prefix("branch refs/heads/") == Some(branch.as_str()) {
            let at = current.clone().unwrap_or_default();
            // Only the worktree this action made (its id recorded in the worktree's git folder, never in the checkout):
            // another task given the same branch must not share it.
            if at.parent() == Some(parent) && at.file_name().is_some_and(|n| n.to_string_lossy().starts_with(&base))
                && worktree_owner(&at).await.as_deref() == Some(op) {
                return Ok((place(at), branch));
            }
            anyhow::bail!("WORKTREE_BRANCH_IN_USE: branch {branch} is already checked out at {}; pass another branch, or call delegate_task with path {} and no isolation to work there", at.display(), at.display());
        }
    }
    let folder = (1..100)
        .map(|n| parent.join(if n == 1 { base.clone() } else { format!("{base}-{n}") }))
        .find(|f| !f.exists())
        .context("no free folder for the worktree")?;
    let exists = git(vec!["rev-parse".into(), "--verify".into(), "--quiet".into(), format!("refs/heads/{branch}").into()]).await?.status.success();
    let mut args: Vec<std::ffi::OsString> = vec!["worktree".into(), "add".into(), "--quiet".into()];
    if exists {
        args.extend([folder.clone().into_os_string(), branch.clone().into()]);
    } else {
        args.extend(["-b".into(), branch.clone().into(), folder.clone().into_os_string(), "HEAD".into()]);
    }
    let out = git(args).await?;
    if !out.status.success() {
        anyhow::bail!("WORKTREE_FAILED: git worktree add in {} failed: {}", top.display(), String::from_utf8_lossy(&out.stderr).trim());
    }
    let admin = worktree_admin(&folder).await.context("the new worktree has no git folder")?;
    std::fs::write(admin.join(OWNER_FILE), op)?;
    Ok((place(std::fs::canonicalize(&folder)?), branch))
}
/// The file in a worktree's own git folder naming the delegate_task action that made it.
const OWNER_FILE: &str = "heimdall-action";
/// A worktree's own git folder (`<common>/worktrees/<name>`).
async fn worktree_admin(folder: &Path) -> Option<PathBuf> {
    let out = tokio::process::Command::new("git").arg("-C").arg(folder).args(["rev-parse", "--absolute-git-dir"]).kill_on_drop(true).output().await.ok()?;
    out.status.success().then(|| PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()))
}
/// The action that made the worktree at `folder`, when Heimdall made it.
async fn worktree_owner(folder: &Path) -> Option<String> {
    std::fs::read_to_string(worktree_admin(folder).await?.join(OWNER_FILE)).ok()
}
/// A reply up to this size (about 16k tokens) comes back in one `task_status`; longer ones continue by itemId.
const REPLY_BYTES: usize = 64 * 1024;
/// Characters of a reply `task_status` shows without `detail`.
const REPLY_PREVIEW_CHARS: usize = 800;
/// A run among T3's recent runs that has ended: its status, and the run after it when that one was requested before
/// it ended (queued behind it: a message, or T3's own turn for sub-agents that finished meanwhile, which T3 requests
/// in the same millisecond, 20 Oct 19:18:59.539 before .541; `Workers::started_by_message` tells them apart). None
/// while it runs or when it is no longer among the recent runs.
fn queued_behind(runs: &[Value], run: &str) -> Option<(String, Option<Value>)> {
    let me = runs.iter().find(|x| x["runId"] == run)?;
    let status = me["status"].as_str().filter(|s| terminal(s))?;
    let ended = me["completedAt"].as_str().and_then(at);
    let ordinal = me["ordinal"].as_i64()?;
    let next = runs.iter().filter(|x| x["ordinal"].as_i64().is_some_and(|o| o > ordinal)).min_by_key(|x| x["ordinal"].as_i64());
    let queued = next.filter(|n| n["requestedAt"].as_str().and_then(at).zip(ended).is_some_and(|(q, e)| q <= e));
    Some((status.to_owned(), queued.cloned()))
}
/// An RFC 3339 time as a number that orders like it (nanoseconds; T3 writes milliseconds).
fn at(iso: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(iso).ok()?.timestamp_nanos_opt()
}
/// The sub-agents a `Subagent "A" finished` or `Subagent "A" and subagent "B" finished` notification names.
fn subagent_names(text: &str) -> Vec<String> {
    let Some(rest) = text.trim().strip_prefix("Subagent ") else { return vec![] };
    let Some(body) = rest.strip_suffix("finished").map(str::trim_end) else { return vec![] };
    body.split('"').skip(1).step_by(2).map(|n| n.trim_end_matches('…').to_owned()).collect()
}
/// Whether a run's first notification is T3 handing finished child work to the parent: the turn it queues
/// (`queue_after_active`) when sub-agents, delegated tasks or the provider's background work report while a turn runs.
/// The installed T3 (0.1.1-nightly 2026-10-19, provider-core `notification.ts` and the provider continuation) writes
/// `Subagent "A" finished` (or failed, was stopped, updated; `Subagent "A" and subagent "B" finished`, mixed kinds
/// led by a sub-agent, `4 subagents finished`), `Delegated task "A" finished` (`2 of 3 delegated tasks finished: A,
/// B`, `… has a question`). `Background activity updated` is its own kind (`start_kind`). Commands, monitors and
/// pull-request watches are not child work of a turn: their turns count as messages.
fn t3_handover(text: &str) -> bool {
    let line = text.lines().next().unwrap_or("").trim();
    let ends = |verbs: &[&str]| verbs.iter().any(|v| line.ends_with(v));
    // `N subagents finished`, `N delegated tasks finished: A, B` or `N of M delegated tasks …`.
    let counted = |noun: &str| {
        let rest = line.trim_start_matches(|c: char| c.is_ascii_digit());
        let rest = rest.strip_prefix(" of ").map(|r| r.trim_start_matches(|c: char| c.is_ascii_digit())).unwrap_or(rest);
        rest.len() < line.len() && rest.strip_prefix(' ').is_some_and(|r| r.starts_with(noun))
    };
    if line.starts_with("Subagent ") || counted("subagents ") {
        return ends(&[" finished", " failed", " was stopped", " were stopped", " updated"]);
    }
    if line.starts_with("Delegated task ") {
        return ends(&[" finished", " failed", " stopped", " has a question"]);
    }
    counted("delegated tasks ")
}
/// What started a run, from its first notification: `t3`, T3 handing finished child work over (`t3_handover`);
/// `activity`, T3's `Background activity updated`, which starts the turn for a Claude Monitor's event and for child work
/// that reported while a turn ran (bug notes 2026-10-24T20-06-04, 2026-10-25T21-22-04: every Monitor tick of a
/// labelling and a download task woke Heimdall); `notification` for the rest (a command, a monitor stopping).
fn start_kind(text: &str) -> &'static str {
    if t3_handover(text) {
        "t3"
    } else if text.lines().next().unwrap_or("").trim() == "Background activity updated" {
        "activity"
    } else {
        "notification"
    }
}
/// The quoted names of a notification's first line with the word before each, lowercase: `Monitor "A" and command
/// "x" finished` is [("monitor", "A"), ("command", "x")] (T3's trailing ellipsis dropped, spaces flattened).
fn quoted_kinds(text: &str) -> Vec<(String, String)> {
    let line = text.lines().next().unwrap_or("");
    let parts: Vec<&str> = line.split('"').collect();
    (1..parts.len()).step_by(2).filter(|&i| i + 1 < parts.len()).map(|i| {
        let lead = parts[i - 1].split_whitespace().last().unwrap_or("").trim_matches(',').to_lowercase();
        (lead, flat(parts[i].trim_end_matches('…')))
    }).collect()
}
/// A `dynamic_tool` item of Claude's Monitor tool (T3 writes the call as pretty JSON, tool name first).
fn monitor_tool(text: &str) -> bool {
    let head: String = text.chars().take(80).filter(|c| !c.is_whitespace()).collect();
    head.starts_with("{\"toolName\":\"Monitor\"")
}
/// A reply with the withheld earlier turns' replies before it, in order (review 21 Oct: the turn that said "Two of
/// three back: A…, B…" was the one that carried A and B).
fn with_earlier(earlier: &[String], last: Option<String>) -> Option<String> {
    let earlier: Vec<&str> = earlier.iter().map(|e| e.trim()).filter(|e| !e.is_empty()).collect();
    if earlier.is_empty() {
        return last;
    }
    let mut parts: Vec<String> = earlier.iter().map(|e| format!("Earlier turn:\n{e}")).collect();
    if let Some(l) = last.as_deref().map(str::trim).filter(|l| !l.is_empty()) {
        parts.push(format!("Last turn:\n{l}"));
    }
    Some(parts.join("\n\n"))
}
/// An activity item that is still going (T3 timeline item statuses).
/// night1126 crew-switchover: T3 refusing a move or setting change because the thread's session still runs background
/// agents or commands (its words on 24 Nov 08:07: "The current session is still running background agents or commands,
/// and this change would end them").
pub(crate) fn background_refusal(error: &str) -> bool {
    error.contains("running background agents or commands")
}
fn open(state: &str) -> bool {
    matches!(state, "pending" | "running" | "waiting")
}
/// Whether a T3 thread shell has a run of its own, so its status is its run's. A provider's sub-agent mirror
/// (`thread:subagent:…`, T3 Code read 3 Dec 22:30: "status":"idle","latestRunId":null,"runCount":0 while the Claude
/// background Agent it mirrors was still running commands) has none (bug note 2026-12-03T22-17-41).
fn has_own_run(t: &Value) -> bool {
    t["latestRunId"].as_str().is_some_and(|r| !r.is_empty()) || t["runCount"].as_u64().is_some_and(|n| n > 0)
}
fn terminal(state: &str) -> bool {
    matches!(
        state,
        "completed" | "failed" | "interrupted" | "cancelled" | "rolled_back"
    )
}
/// The quoted part of a notification `{lead}"…" finished`, without T3's trailing ellipsis.
fn quoted(text: &str, lead: &str) -> Option<String> {
    let rest = text.trim().strip_prefix(lead)?.strip_prefix('"')?;
    let end = rest.rfind('"')?;
    Some(rest[..end].trim_end_matches('…').to_owned())
}
/// The output file Claude names after a background command's id: "… with ID: b1. Output is being written to:
/// /private/tmp/claude-501/…/tasks/b1.output. You will be notified …".
/// Whether a command item's text ends with a background command's own result: a line starting with
/// `BACKGROUND_MARK`, followed by nothing but that result (Claude's one paragraph about the output file).
fn background_tail(text: &str) -> bool {
    text.rfind(BACKGROUND_MARK).is_some_and(|i| (i == 0 || text[..i].ends_with('\n')) && text.len() - i < 600 && !text[i..].trim_end().contains('\n'))
}
fn output_file(text: &str) -> Option<String> {
    const MARK: &str = "Output is being written to: ";
    let rest = &text[text.find(MARK)? + MARK.len()..];
    let end = rest.find(".output").map(|i| i + ".output".len()).or_else(|| rest.find(char::is_whitespace)).unwrap_or(rest.len());
    let path = rest[..end].trim_end_matches('.');
    path.starts_with('/').then(|| path.to_owned())
}
/// Which of `files` (real paths) a process has open, by `lsof` (about 0.2 s; one call for all of them). None when
/// the probe itself failed: then nothing is concluded.
async fn writers(files: &[String]) -> Option<std::collections::HashSet<String>> {
    let run = tokio::process::Command::new("/usr/sbin/lsof").args(["-F", "n", "--"]).args(files).kill_on_drop(true).output();
    let out = tokio::time::timeout(Duration::from_secs(5), run).await.ok()?.ok()?;
    // 1 with nothing on stderr: some of the files are open by nobody.
    if !(out.status.success() || (out.status.code() == Some(1) && out.stderr.is_empty())) {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| l.strip_prefix('n')).map(str::to_owned).collect())
}
/// Whether a finished background command's output file ends with the line Claude Code writes when it stops the command
/// ("[killed]": the latency bench's bn3yh7xwe.output, 18 Nov 14:47:05, held only that). A command's own output ending
/// so mid-line, or a file that cannot be read, is no kill.
fn was_killed(file: &str) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(file) else { return false };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if f.seek(SeekFrom::Start(len.saturating_sub(64))).is_err() {
        return false;
    }
    let mut tail = vec![];
    if f.read_to_end(&mut tail).is_err() {
        return false;
    }
    String::from_utf8_lossy(&tail).trim_end().rsplit('\n').next().is_some_and(|last| last.trim() == "[killed]")
}
fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A finished background command shorter than this is no measure of a long job (`background_runs`).
pub const MIN_RUN_MS: i64 = 30_000;
/// Past runs of a command read for its estimate (`background_eta`): the latest ones, as the machine is now.
pub const ETA_SAMPLES: usize = 5;

/// When a command started at `since` should end, from past runs of it (`past`, ms each): the median run when it has
/// not reached that yet, else the longest one; none with fewer than two runs or once it outran them all.
pub fn past_end(since: u64, past: &[i64], now_ms: u64) -> Option<u64> {
    let mut v: Vec<u64> = past.iter().filter(|m| **m > 0).map(|m| *m as u64).collect();
    if v.len() < 2 {
        return None;
    }
    v.sort_unstable();
    let median = v[v.len() / 2];
    let longest = *v.last()?;
    [median, longest].into_iter().map(|d| since + d).find(|end| *end > now_ms)
}

/// The shape of a background command line, so two runs of the same command compare (`background_runs`): the first
/// working part (past `cd …`, `export`, env assignments and wrappers such as `nohup`, `env -u X`, `time`), its program's
/// name and up to three plain words or flags after it, up to the first redirect. Paths become their last part; numbers,
/// quoted text and `key=value` words are left out. `None` when nothing is left (`sleep 60`, a bare `cd`).
pub fn command_key(label: &str) -> Option<String> {
    const SKIP: [&str; 9] = ["cd", "export", "source", ".", "set", "echo", "sleep", "true", "wait"];
    const WRAP: [&str; 7] = ["nohup", "exec", "time", "caffeinate", "nice", "command", "stdbuf"];
    for part in label.split("&&").flat_map(|p| p.split(';')).flat_map(|p| p.split("||")) {
        let part = part.split('|').next().unwrap_or("");
        let mut words = part.split_whitespace().peekable();
        // Leading assignments, wrappers and `env` with its options.
        while let Some(w) = words.peek().copied() {
            if w.contains('=') && !w.starts_with('-') || WRAP.contains(&w) || w.starts_with('-') {
                words.next();
            } else if w == "env" {
                words.next();
                while let Some(o) = words.peek().copied() {
                    if o == "-u" { words.next(); words.next(); } else if o.starts_with('-') || o.contains('=') { words.next(); } else { break }
                }
            } else {
                break;
            }
        }
        let Some(program) = words.next() else { continue };
        let program = program.rsplit('/').next().unwrap_or(program);
        if SKIP.contains(&program) || program.is_empty() {
            continue;
        }
        let mut key = vec![program.to_owned()];
        for w in words {
            if w.starts_with('>') || w.starts_with('<') || w.starts_with("2>") || w.starts_with("&>") || w == "&" {
                break;
            }
            if w.contains(['"', '\'', '=', '$', '`']) || w.chars().all(|c| c.is_ascii_digit() || c == '.' || c == ',') {
                continue;
            }
            key.push(w.trim_end_matches('/').rsplit('/').next().unwrap_or(w).to_owned());
            if key.len() == 4 {
                break;
            }
        }
        return Some(key.join(" "));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Bug note 2026-12-07T14-32-33: the same command, however it is wrapped, is one shape; runs compare by it.
    #[test]
    fn a_command_has_one_shape_however_it_is_wrapped() {
        assert_eq!(command_key("jobboard refresh --full").as_deref(), Some("jobboard refresh --full"));
        assert_eq!(command_key("cd /Users/t/Work/Projects/JobBoard && nohup jobboard refresh --full > /tmp/r.log 2>&1 &").as_deref(), Some("jobboard refresh --full"));
        assert_eq!(command_key("cd ~/x; env -u CLAUDE_CONFIG_DIR RUST_LOG=info cargo build -p app --release 2>&1 | tail -5").as_deref(), Some("cargo build -p app"));
        assert_eq!(command_key("python3 -I /Users/t/lab/bench.py results.jsonl --rounds 5").as_deref(), Some("python3 -I bench.py results.jsonl"));
        assert_eq!(command_key("/usr/local/bin/blender -b b29.blend -a"), command_key("blender -b b29.blend -a"));
        assert_eq!(command_key("sleep 60"), None);
        assert_eq!(command_key("cd /tmp"), None);
    }

    /// The end from past runs: the median while it has not been reached, then the longest, then nothing.
    #[test]
    fn past_runs_give_an_end_only_while_they_still_can() {
        let past = [600_000, 900_000, 700_000];
        assert_eq!(past_end(1_000_000, &past, 1_100_000), Some(1_700_000), "the median, 700 s");
        assert_eq!(past_end(1_000_000, &past, 1_750_000), Some(1_900_000), "past the median: the longest");
        assert_eq!(past_end(1_000_000, &past, 2_000_000), None, "it outran every past run: no basis");
        assert_eq!(past_end(1_000_000, &[600_000], 1_100_000), None, "one run is no basis");
        assert_eq!(past_end(1_000_000, &[], 1_100_000), None);
    }

    #[test]
    fn notification_quotes_and_flat_commands() {
        assert_eq!(quoted("Command \"cd /Users/t/lab/round2; pms…\" finished", "Command ").unwrap(), "cd /Users/t/lab/round2; pms");
        assert_eq!(quoted("Subagent \"Research oMLX drafting+cache\" finished", "Subagent ").unwrap(), "Research oMLX drafting+cache");
        // Real shapes, 20 Oct: one name, two at once, and T3's generic one.
        assert_eq!(subagent_names("Subagent \"Research tiny text LLMs on HF\" finished"), ["Research tiny text LLMs on HF"]);
        assert_eq!(
            subagent_names("Subagent \"TTS and ElevenLabs research\" and subagent \"Name candidates research\" finished"),
            ["TTS and ElevenLabs research", "Name candidates research"]
        );
        assert!(subagent_names("Background activity updated").is_empty() && subagent_names("Command \"x\" finished").is_empty());
        assert!(quoted("Subagent \"x\" finished", "Command ").is_none());
    }
    /// Review 21 Oct: only T3's hand-over of child work is T3's own turn, by the installed T3's exact strings.
    #[test]
    fn t3_handover_is_only_child_work_by_its_real_strings() {
        for own in [
            "Subagent \"Research tiny text LLMs on HF\" finished",
            "Subagent \"TTS and ElevenLabs research\" and subagent \"Name candidates research\" finished",
            "Subagent \"A\", subagent \"B\" and subagent \"C\" failed",
            "Subagent \"Pricing research\" was stopped",
            "Subagent finished",
            "Subagent \"A\" and command \"npm test\" (exit 1) finished",
            "4 subagents finished",
            "2 subagents were stopped",
            "Delegated task \"Benchmark\" finished",
            "Delegated task \"Benchmark\" has a question",
            "2 delegated tasks finished: Benchmark, Review",
            "2 of 3 delegated tasks failed: Benchmark, Review",
        ] {
            assert!(t3_handover(own), "{own}");
        }
        for message in [
            "Command \"cargo test\" (exit 0) finished",
            "2 commands finished",
            "Monitor \"ci\" reported new output",
            "Background task \"x\" finished",
            "#42: checks passed",
            "Subagent \"A\" is running",
            "Please summarize what the subagents found.",
            "Background activity updated soon?",
            "Background activity updated",
            "",
        ] {
            assert!(!t3_handover(message), "{message}");
        }
        assert_eq!(
            quoted_kinds("Subagent \"Review the rubric\" and monitor \"fetch progress…\" finished"),
            [("subagent".to_string(), "Review the rubric".to_string()), ("monitor".to_string(), "fetch progress".to_string())]
        );
        assert_eq!(start_kind("Background activity updated"), "activity");
        assert_eq!(start_kind("Background activity updated\nThe research workers reported."), "activity");
        assert_eq!(start_kind("Background activity updated soon?"), "notification");
        assert_eq!(start_kind("4 subagents finished"), "t3");
        assert_eq!(start_kind("Monitor \"Drama BF16 download final exit or failure only\" was stopped"), "notification");
        assert!(monitor_tool("{\n  \"toolName\": \"Monitor\",\n  \"input\": {"));
        assert!(!monitor_tool("{\n  \"toolName\": \"ToolSearch\",\n  \"input\": {\"query\": \"select:Monitor\"}"));
    }
    #[test]
    fn earlier_turns_ride_before_the_last_in_order() {
        assert_eq!(with_earlier(&[], Some("All done.".into())).as_deref(), Some("All done."));
        assert_eq!(
            with_earlier(&["Two of three back: A is 12, B is 9.".into(), " ".into(), "C is late.".into()], Some("All done: C is 4.".into())).as_deref(),
            Some("Earlier turn:\nTwo of three back: A is 12, B is 9.\n\nEarlier turn:\nC is late.\n\nLast turn:\nAll done: C is 4.")
        );
        assert_eq!(with_earlier(&["A is 12.".into()], None).as_deref(), Some("Earlier turn:\nA is 12."));
        assert_eq!(flat("until grep -q x;\n  do sleep 15; done"), "until grep -q x; do sleep 15; done");
        assert!(open("running") && open("pending") && !open("completed") && !open("failed"));
    }
}
