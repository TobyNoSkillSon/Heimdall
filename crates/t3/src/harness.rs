//! Harness trouble on the relay and crew threads (Heimdall T3, harness lane, 20 Nov).
//!
//! Toby, 19 Nov: "Anything that is harness related, T3 Code. Heimdall should contact T3 Code: okay, emergency,
//! something happened, we ran out of quota, let's try to use the first account; so in T3 Code we just switch that one
//! thread into the other account, or maybe to a completely different harness within T3 Code." And 15:31: "the only
//! tool that the new thread would need to connect to… is the Heimdall MCP."
//!
//! One `Harness::step` per thread per pass:
//! 1. **Detect** (`classify`): T3 closed or not answering (reopened when it is installed, at most once per
//!    `REOPEN_MS` for all threads), or open but refusing Heimdall (said, never reopened); a run that failed on a usage
//!    limit or a spent prepaid balance (T3's notice, its error item or the harness's own error reply, of that run only),
//!    with the reset when the text gives one; any other failed run.
//! 2. **Act through T3's own tools**: a plain failure is continued once on the same harness; a second failure in a row,
//!    or a usage limit, moves the thread in place (`t3_thread_configure`) to the next target (`targets`): the other
//!    Claude accounts first, then the other harnesses the user enabled in T3 (Codex, then Grok, then any other), never a
//!    spent one, at most one move per reset window (`failover::may_move`), then sends the resume message. Never while
//!    the thread still runs work a move would kill (`Port::live_work`). Every move is a "harness switch" record in the
//!    journal (`Journal`). Toby is told only when no account or harness is left; the thread is then resumed once
//!    something is free again.
//! 3. **Check** the move: for the relay, a Heimdall tool call answered after the move by a client of the harness it
//!    moved to (for another Claude account, from a proxy session that began after the move); for a crew thread, a new
//!    run that did not fail. A move whose new run fails, or with no check within `CHECK_MS`, is undone: moved on to the
//!    next free target when where it came from is still spent, else back; said once, and that target is not tried
//!    again before its window ends.
//! 4. **Codex and Grok for the relay**: their MCP sessions carry no T3 thread id, so a move there issues a one-time
//!    binding (`heimdall_emergency::binding`) whose token only the resume message carries. A binding whose session is
//!    gone (the harness restarted it) is issued again when the relay asks; a token someone else presented is
//!    re-issued once, then Toby is told.
//!
//! A move is recorded before T3 is changed, so a crash or a failed call midway leaves a move to check or undo, never a
//! thread moved with no record (review 20 Nov, B1).
//!
//! The store lane's journal crate had not landed when this was built: records go to a local JSON-lines log,
//! `<data>/harness/journal.jsonl` (`Journal`).
use crate::failover;
use agent::accounts::{spent_until, AccountQuota};
use anyhow::Result;
use heimdall_emergency::binding::Health;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::{Path, PathBuf}};

/// How long a move waits for its check before it is undone.
pub const CHECK_MS: u64 = 5 * 60 * 1000;
/// How long a harness that failed twice in a row (no usage limit) is left alone.
pub const FAILED_SPENT_MS: u64 = 30 * 60 * 1000;
/// At most one attempt to reopen T3 Code in this long, for every thread together (each attempt waits up to 30 s).
pub const REOPEN_MS: u64 = 5 * 60 * 1000;
/// Review 23 Nov (blocker): how long a sign-in failure counts as evidence that its account is dead. One failure is
/// known to be transient (bug note 2026-10-24T23-34-21: a turn started six minutes later worked), so an account counts
/// as dead only after a second such failure on another thread within this long, or a failed retry of the same thread
/// after `workers::AUTH_RETRY_MS`.
pub const SIGN_IN_WINDOW_MS: u64 = 30 * 60 * 1000;
/// How many times a resume message that did not reach T3 is sent again before the move is undone.
const RESENDS: u32 = 3;
/// The longest reset a provider's text is believed for.
const MAX_RESET_MS: u64 = 31 * 86_400_000;
/// The journal record type of a move.
pub const RECORD: &str = "harness switch";

/// Which kind of thread: the relay (Heimdall's own agent, which needs Heimdall's MCP) or a crewmate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role { Relay, Crew }

/// A T3 model selection: the instance (account or harness) and the model.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selection { pub instance: String, pub model: String }

/// One provider instance from `orchestrator_capabilities`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Provider {
    pub instance: String,
    pub enabled: bool,
    pub models: Vec<String>,
    pub default_model: Option<String>,
    /// Each model's raw `options` array from `orchestrator_capabilities` (absent key: unknown).
    pub model_options: BTreeMap<String, Vec<Value>>,
}

/// What Heimdall needs of a thread: where it runs (and its selection's options, such as effort), its current run and
/// that run's state, and that run's failure text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThreadView { pub instance: String, pub model: String, pub run: Option<String>, pub state: String, pub error: Option<String>, pub options: Option<Value> }

/// What went wrong on a thread's run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// A usage limit (or a spent prepaid balance, window "balance"): the window it names and when it resets.
    UsageLimit { run: String, window: String, reset_ms: Option<u64> },
    /// Any other failed run.
    Failed { run: String, text: String },
}

/// The MCP client that answered after a move (the proxy's `initialize` clientInfo, and when its session began).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Client { pub name: String, pub version: String, pub session_ms: Option<u64> }

/// Whether T3 Code answers Heimdall.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reach {
    Up,
    /// Not running, or not answering.
    Closed,
    /// Running, but it refuses Heimdall (its pairing, consent or protocol): reopening it changes nothing.
    Refused(String),
}

/// T3 and the proxy as `Harness` uses them; `ClientPort` is the real one, the tests drive a fake.
#[allow(async_fn_in_trait)]
pub trait Port {
    /// Whether T3 Code answers, with a live call.
    async fn reach(&self) -> Reach;
    /// Whether T3 Code is installed on this Mac.
    fn installed(&self) -> bool;
    /// Opens T3 Code; whether it answers afterwards.
    async fn reopen(&self) -> bool;
    async fn thread(&self, thread: &str) -> Result<ThreadView>;
    async fn providers(&self) -> Result<Vec<Provider>>;
    /// Moves `thread` to `to`; `options` (the selection's effort and the like) only when they carry over.
    async fn configure(&self, thread: &str, to: &Selection, options: Option<&Value>) -> Result<()>;
    /// Sends into `thread`; the run it started or joined, when T3 names one.
    async fn send(&self, thread: &str, message: &str, request: &str) -> Result<Option<String>>;
    /// A one-time binding for the relay moved to `instance` (a harness whose sessions carry no thread id): the token.
    fn bind(&self, thread: &str, instance: &str, now_ms: u64) -> Result<String>;
    /// Ends any binding.
    fn unbind(&self);
    /// The relay's binding: fine, lost (its session is gone and a new one asks), or contested.
    fn binding(&self, thread: &str, now_ms: u64) -> Health;
    fn answered_binding(&self, thread: &str) -> bool;
    /// The client that had a Heimdall tool call answered for `thread` at or after `since_ms`.
    fn answered(&self, thread: &str, since_ms: u64) -> Option<Client>;
    /// Work still running in `thread` that a move would kill (its background commands and sub-agents), in words.
    async fn live_work(&self, thread: &str) -> Option<String>;
    /// Stops what runs in `thread` (only for a move the user forced, `force_move`).
    async fn stop(&self, _thread: &str) -> Result<()> { Ok(()) }
    /// Whether Heimdall T3 holds back now (another Heimdall listens, `crate::quiet`): its agent is woken only by Toby's
    /// own input, so no step starts a run in the relay by itself until the quiet ends (review r3, sol B10).
    fn quiet(&self) -> bool;
    /// Whether a message a step sent to `thread` still waits undelivered (a crewmate's inbox holds it, as for a paused
    /// crewmate): its move's check waits for it rather than fail (review r3, neon S6).
    fn held(&self, thread: &str) -> bool;
    fn owner_hold(&self, _thread:&str)->bool {false}
    /// `dead`'s sign-in died and a thread was moved off it to `to`: every other crewmate and task Heimdall follows on
    /// `dead` is asked to move there too (`evacuate`). Each one asked, in words.
    async fn evacuate(&self, _dead: &str, _to: &str, _why: &str, _now_ms: u64) -> Vec<String> { vec![] }
    /// An asked move of `thread` to `to` failed with `why` and has been settled (no longer pending).
    fn asked_move_failed(&self, _thread: &str, _to: &str, _why: &str) {}
    /// A task Heimdall follows, other than `except`, whose turn failed on `instance`'s sign-in at or after `since_ms`
    /// (`Workers::sign_in_failed_on`): evidence from another thread that the account's sign-in is down.
    fn sign_in_failed_elsewhere(&self, _instance: &str, _except: &str, _since_ms: u64) -> Option<String> { None }
    /// Whether run `run` of `thread` is a Report Refresh's own turn (`Workers::told_refresh`): never retried, moved or
    /// resumed, whatever it failed on (integrated review, 15 Dec).
    fn refresh_turn(&self, _thread: &str, _run: &str) -> bool { false }
    /// ---- night1201 network ---- What is known of the network for a run on `instance` that failed as a drop at
    /// `failed_ms` (`agent::net::Net::seen`: checking, down since, or up again). Review 1201 #1: the instance's own
    /// provider's host (Codex's, not Anthropic's, for a relay on Codex); a provider with no host of its own is up.
    fn network(&self, instance: &str, failed_ms: u64, now_ms: u64) -> agent::net::Seen {
        agent::net::for_name(instance).map_or(agent::net::Seen::Up, |n| n.seen(failed_ms, now_ms))
    }
    /// ---- fix1203 review ---- Whether the Mac itself has no network path now (`agent::net::mac_offline`).
    fn mac_offline(&self) -> bool { agent::net::mac_offline() }
}

/// What a step did, for the caller to log or say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// T3 Code had closed and Heimdall opened it again (said plainly, once per outage).
    Reopened(String),
    /// T3 Code does not answer and could not be opened, or refuses Heimdall (said once per outage).
    Unreachable(String),
    /// A failed run was continued once on the same harness, or resumed where it was once its limit reset.
    Retried,
    Switched { from: Selection, to: Selection },
    Verified { to: Selection, client: Option<Client> },
    /// The move failed its check and was undone: the one line to say.
    MovedBack(String),
    /// Nothing left to move to, or the relay's binding was taken: the one line to say to Toby.
    TellUser(String),
    /// Bug note 2026-11-22T13-30-45: `instance`'s sign-in died, the thread moved to `to`, and every other crewmate and
    /// task on `instance` was asked to follow (`moved`, in words). Logged and journaled.
    SignedOut { instance: String, to: Selection, moved: Vec<String> },
}

fn yes() -> bool { true }

/// A run a step started in a thread (a retry, a resume, a move's message): the caller follows it (for the relay, its
/// answer is spoken like any relay reply; integration review 21 Nov, F03) and the journal reads it. `after`: the failed
/// run it continues, whose open input it answers (review r3, neon S5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Started { pub thread: String, pub role: Role, pub run: Option<String>, pub on: Selection, pub after: Option<String> }

/// The live quota reading, given (tests) or read only when a decision needs it (integration review 21 Nov, F22: every
/// pass read every account's quota, about once a minute all day).
enum Quota<'a> {
    Given(&'a [AccountQuota]),
    Read(&'a (dyn Fn() -> Vec<AccountQuota> + Sync), Option<Vec<AccountQuota>>),
}
impl Quota<'_> {
    fn get(&mut self) -> &[AccountQuota] {
        match self {
            Quota::Given(a) => a,
            Quota::Read(read, cached) => cached.get_or_insert_with(|| read()),
        }
    }
}

/// A move waiting for its check.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Pending {
    from: Selection,
    #[serde(default)]
    from_options: Option<Value>,
    to: Selection,
    at_ms: u64,
    deadline_ms: u64,
    run: String,
    prior_until: Option<u64>,
    /// Why it moved, for the resume message and a move on.
    #[serde(default)]
    why: String,
    /// The resume message reached T3 (else it is sent again, with a fresh token).
    #[serde(default = "yes")]
    sent: bool,
    #[serde(default)]
    resends: u32,
    /// What names the resume message's request when not `run` (`Harness::switch_as`), so a resend is T3's duplicate.
    #[serde(default)]
    request: Option<String>,
}

/// A failed run's reading, taken once (a relative reset read again later would move further out).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Seen { run: String, why: String, until: u64, window: Option<String> }

/// Review 23 Nov: a sign-in failure seen on an account (`State::sign_in`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct SignInFail { thread: String, run: String, at_ms: u64 }

/// Review 23 Nov: a thread's own sign-in episode: the run that failed first (then the one retried), when, and whether
/// the retry after `workers::AUTH_RETRY_MS` went out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct AuthEp { instance: String, run: String, failed_ms: u64, retried: bool, #[serde(default)] told: bool }

/// A failed run nothing could take: looked at again at `until`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Wait { run: String, until: u64 }

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct ThreadState {
    /// When the instance it last moved away from resets. A record only (bug note 2026-11-29T07-16-27): that account is
    /// kept out of `targets` by its own `spent` entry; a move elsewhere is never barred by it.
    last_move_until: Option<u64>,
    /// The run whose trouble was handled.
    handled_run: Option<String>,
    /// night1126 crew-switchover: T3's refusal of an asked move for the session's background work was journaled.
    #[serde(default)]
    busy_told: bool,
    /// The failed run that was continued once.
    retried_run: Option<String>,
    /// Targets whose check failed, until when they are not tried again.
    failed_check: BTreeMap<String, u64>,
    pending: Option<Pending>,
    /// Told Toby nothing is left, until this reset.
    told_none_until: Option<u64>,
    #[serde(default)]
    seen: Option<Seen>,
    #[serde(default)]
    wait: Option<Wait>,
    /// The harness the relay holds a binding on (Codex, Grok), while it is there.
    #[serde(default)]
    bound: Option<String>,
    /// No new binding for a lost session before this.
    #[serde(default)]
    rebind_after: Option<u64>,
    /// Contested bindings since the last move.
    #[serde(default)]
    contests: u32,
    /// A move is held back by live work, already journaled (once per hold; integration review 21 Nov, F23).
    #[serde(default)]
    deferred: bool,
    /// The relay's trouble waits for Heimdall T3's quiet to end, already journaled (once per hold; review r3, B10).
    #[serde(default)]
    quiet_held: bool,
    /// n1122/misc: a move asked for by name (`ask_move`), waiting for its step (bug note 2026-11-20T09-01-25).
    #[serde(default)]
    asked: Option<Asked>,
    /// Review 23 Nov: this thread's sign-in episode (`AuthEp`).
    #[serde(default)]
    auth: Option<AuthEp>,
    /// Bug note 2026-11-29T07-16-27: the account `told_none_until` was said for; another account's failure is said too.
    /// State from before this field silences nothing.
    #[serde(default)]
    told_none_from: Option<String>,
    /// The relay's outage while the user chooses where it goes (`Harness::ask_relay`).
    #[serde(default)]
    down: Option<RelayDown>,
    /// What an asked move waits for now (`RelayDown::blocked`).
    #[serde(default)]
    blocked: Option<String>,
    // ---- night1201 network ----
    /// The relay waits for the network (`NetHold`).
    #[serde(default)]
    net: Option<NetHold>,
    /// A run that failed as a network drop, and when the engine first saw it: a probe must pass after that.
    #[serde(default)]
    net_seen: Option<(String, u64)>,
    /// ---- fix1203 net ---- The relay's runs keep failing with no account reason while its host answers: retried in
    /// place with a backoff (`Failing`), never moved until `FAILING_LIMIT_MS` has passed.
    #[serde(default)]
    failing: Option<Failing>,
}

// ---- fix1203 net (bug note 2026-12-03T18-42-21) ----
/// A failure with no account reason ("Provider error: Claude API unknown.", a 529, "Provider turn failed.") never moves
/// the relay by itself: the host is probed first (a drop is held, `NetHold`), and with the host answering the same
/// thread is continued in place, at once and then after `FAILING_FIRST_MS` doubling to `FAILING_MAX_MS`. Only a provider
/// that keeps failing this long with the network and its host verified up opens the outage (or moves a relay with no
/// app to ask).
pub const FAILING_LIMIT_MS: u64 = 10 * 60_000;
pub const FAILING_FIRST_MS: u64 = 30_000;
pub const FAILING_MAX_MS: u64 = 4 * 60_000;
/// One streak of such failures: since when, how many retries went in, and when the next may.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Failing {
    since_ms: u64,
    tries: u32,
    next_ms: u64,
    // ---- fix1203 review ---- A streak is one instance's, failure after failure. A saved state without these is stale.
    /// Where it fails.
    #[serde(default)]
    instance: Option<String>,
    /// Its newest failed run, and when the engine first saw it fail.
    #[serde(default)]
    run: Option<String>,
    #[serde(default)]
    last_ms: Option<u64>,
    /// The run the retry after `run` started (T3's id, else the first newer run seen): any other newer run that did not
    /// fail means the provider worked in between.
    #[serde(default)]
    retry: Option<String>,
}
/// ---- fix1203 review ---- A failure more than this after the streak's last one starts a new streak: the backoff retries
/// within `FAILING_MAX_MS`, so a longer gap means something worked, or nothing ran, in between.
pub const FAILING_GAP_MS: u64 = 2 * FAILING_MAX_MS;
// ---- end fix1203 net ----

// ---- night1201 network (bug note 2026-11-30T16-06-00) ----
/// The relay waits for the network: its run `run` failed as a drop (`text::Down::Network`), seen at `seen_ms`, and the
/// provider's host was then confirmed unreachable, down since `since_ms`; `back_ms` once it answers again. Review 1201
/// #3: never without that confirmation. No retry, no account check, no
/// card, no move meanwhile: the controller holds Toby's words and the wakes, and puts them into the same thread once
/// it is back (`app::emergency`, "network"), then says so here (`network_resumed`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetHold { pub run: String, pub since_ms: u64, pub seen_ms: u64, pub back_ms: Option<u64> }
/// The relay threads the controller resumed after the network came back, and when.
static NET_RESUMED: std::sync::Mutex<BTreeMap<String, u64>> = std::sync::Mutex::new(BTreeMap::new());
/// The controller put the held words (or the resume) into `thread` at `at_ms`: its hold ends at the engine's next step.
pub fn network_resumed(thread: &str, at_ms: u64) { NET_RESUMED.lock().unwrap_or_else(|e| e.into_inner()).insert(thread.to_owned(), at_ms); }
/// The relay's words after a drop: what happened and what to do, with the times.
pub fn network_back_line(since_ms: u64, back_ms: u64) -> String { network_back_line_with(None, since_ms, back_ms) }
// ---- fix1203 net (bug note 2026-12-03T13-16-20) ----
/// The drop of `instance`'s provider host that a hold from `since_ms` to `back_ms` was part of, as its watcher kept it:
/// when the Mac went offline and came back, and when the host answered (`agent::net::Episode`).
pub fn network_episode(instance: &str, since_ms: u64, back_ms: u64) -> Option<(String, agent::net::Episode)> {
    let net = agent::net::for_name(instance)?;
    net.state().episode.filter(|e| e.from_ms <= back_ms && e.back_ms.is_none_or(|b| b + 60_000 >= since_ms)).map(|e| (net.host().to_owned(), e))
}
/// `network_back_line` with the drop's real times when its episode is known (`network_episode`).
pub fn network_back_line_with(episode: Option<&(String, agent::net::Episode)>, since_ms: u64, back_ms: u64) -> String {
    format!("[Heimdall] {}; it is back now. Your last run failed on it, not on its account. Check what is already done on disk, then continue.", network_words(episode, since_ms, back_ms))
}
/// What was down, from when to when.
pub fn network_words(episode: Option<&(String, agent::net::Episode)>, since_ms: u64, back_ms: u64) -> String {
    let at = |t: u64| agent::limits::when(t, t);
    match episode {
        Some((host, e)) => e.words(host, back_ms),
        None => format!("The internet was down from {} to {}", at(since_ms), at(back_ms)),
    }
}
// ---- end fix1203 net ----
// ---- end night1201 network ----

/// The relay's outage (bug note 2026-11-29T07-16-27): its account cannot serve it, and the app asks where it goes
/// (`crates/app/src/emergency_outage.rs`). Kept until a run works again or a move passes its check, over restarts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayDown {
    /// When it began: the outage's id.
    pub at_ms: u64,
    /// The newest failed run; a move continues it, and so answers what went into it.
    pub run: String,
    pub from: Selection,
    pub kind: crate::text::Down,
    pub why: String,
    /// When `from` is expected back (a usage limit's reset).
    pub until_ms: Option<u64>,
    /// Where a move failed, and when.
    #[serde(default)]
    pub failed: BTreeMap<String, u64>,
    /// A move is asked for or waits for its check, or a run works now (read anew each pass).
    #[serde(default)]
    pub busy: bool,
    /// What an asked move waits for, in words (read anew each pass).
    #[serde(default)]
    pub blocked: Option<String>,
    /// Accounts whose usage limit the engine saw on any thread, until when.
    #[serde(default)]
    pub limits: BTreeMap<String, u64>,
    /// The sign-in counts as dead for everyone on the account (`Harness::sign_in`).
    #[serde(default)]
    dead: bool,
}
// ---- night1130 review 1130 #3 ----
impl RelayDown {
    /// The account the relay left cannot serve anyone now (spent, its payment lapsed, its subscription ended, its sign-in
    /// dead): everyone else on it follows the relay off it, as after a move within one app.
    pub fn account_gone(&self) -> bool {
        matches!(self.kind, crate::text::Down::Quota | crate::text::Down::Ended | crate::text::Down::Billing) || self.dead
    }
}
/// Crews and tasks asked to leave a dead account after the relay hopped to another app (`follow_after_hop`): (dead, the
/// relay's new instance, why). The engine's pass makes each (`Harness::follow`).
static FOLLOW: std::sync::Mutex<Vec<(String, String, String)>> = std::sync::Mutex::new(Vec::new());
/// The relay left `down`'s account for `to` in another app (a new relay thread, which the engine never moves): when
/// that account cannot serve anyone, every crewmate and task on it is asked to follow at the engine's next pass. True
/// when asked.
pub fn follow_after_hop(down: &RelayDown, to: &str) -> bool {
    if !down.account_gone() || down.from.instance == to { return false }
    FOLLOW.lock().unwrap_or_else(|e| e.into_inner()).push((down.from.instance.clone(), to.to_owned(), down.why.clone()));
    true
}
/// The follows asked since the last pass, oldest first.
pub fn take_follows() -> Vec<(String, String, String)> { std::mem::take(&mut *FOLLOW.lock().unwrap_or_else(|e| e.into_inner())) }
impl Harness {
    /// Everyone on `dead` follows the relay off it after a hop to `hop_to` in another app: to the first account in
    /// `dead`'s own app the engine would move to (allowed, not seen dead, not spent; no new thread needed), else to
    /// `hop_to`. The moves asked, in words.
    pub async fn follow<P: Port>(&mut self, port: &P, dead: &str, hop_to: &str, why: &str, accounts: &[AccountQuota], now_ms: u64) -> Result<Vec<String>> {
        let providers = port.providers().await.unwrap_or_default();
        let to = targets(dead, &providers, accounts, &self.state.spent, &BTreeMap::new(), now_ms).into_iter().find(|i| same_app(dead, i)).unwrap_or_else(|| hop_to.to_owned());
        let moved = port.evacuate(dead, &to, why, now_ms).await;
        eprintln!("harness: the relay hopped off {dead} ({why}); everyone on it follows to {to}: {}", if moved.is_empty() { "nothing else".to_owned() } else { moved.join("; ") });
        self.journal.append(&json!({"type":"harness follow","role":Role::Relay,"from":dead,"to":to,"why":why,"moved":moved,"hop":hop_to,"at_ms":now_ms}))?;
        Ok(moved)
    }
}
// ---- end night1130 review 1130 #3 ----

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct State {
    /// Instances Heimdall saw out of quota (or failing), until when.
    spent: BTreeMap<String, u64>,
    /// The usage limits among `spent` (`RelayDown::limits`).
    #[serde(default)]
    limits: BTreeMap<String, u64>,
    threads: BTreeMap<String, ThreadState>,
    /// T3 Code's outage was said.
    t3_down_told: bool,
    /// No other attempt to reopen T3 Code before this.
    #[serde(default)]
    next_reopen_ms: Option<u64>,
    /// Review 23 Nov: sign-in failures seen per account within `SIGN_IN_WINDOW_MS` (`Harness::sign_in`).
    #[serde(default)]
    sign_in: BTreeMap<String, Vec<SignInFail>>,
    /// ---- fix1203 review ---- The `spent` marks an account reason set (a sign-in, a lapsed payment, an ended
    /// subscription, a harness that could not start), until when: an outage that turns out to be the network's takes back
    /// only its own mark (`Harness::outage_to_net_hold`).
    #[serde(default)]
    account_marks: BTreeMap<String, u64>,
}

/// The local journal (until the store lane's journal crate lands): one JSON object per line.
pub struct Journal { file: PathBuf }
impl Journal {
    pub fn new(data: &Path) -> Journal { Journal { file: data.join("harness/journal.jsonl") } }
    pub fn path(&self) -> &Path { &self.file }
    pub fn append(&self, record: &Value) -> Result<()> {
        use std::io::Write;
        // ---- t3native ---- integration 20 Nov: the journal crate has landed; every record goes there too, whole.
        #[cfg(feature = "relay-only")]
        heimdall_journal::hook::record(journal_record(record));
        std::fs::create_dir_all(self.file.parent().unwrap())?;
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&self.file)?;
        writeln!(f, "{record}")?;
        Ok(())
    }
    pub fn records(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.file).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }
}

/// ---- t3native ---- A harness record as the relay-only journal keeps it: a `harness` record of Heimdall's, on its
/// thread, its words the record's type and why, its data the whole record.
#[cfg(feature = "relay-only")]
pub fn journal_record(record: &Value) -> heimdall_journal::Record {
    let kind = record["type"].as_str().unwrap_or("harness");
    let why = ["why", "error", "work", "refused"].iter().find_map(|k| record[*k].as_str());
    let text = match why { Some(w) => format!("{kind}: {w}"), None => kind.to_owned() };
    let mut r = heimdall_journal::Record::now(heimdall_journal::Kind::Harness, "heimdall", text).data(record.clone());
    r.thread = record["thread"].as_str().map(str::to_owned);
    r
}

// ---- detection ----

/// Whether a line of a failed run's text is a usage limit, and its window: Claude's own wording
/// (`failover::usage_limit`), T3's notice for every adapter's `usage_limit` class ("Usage limit reached"), Codex's
/// ("You've hit your usage limit", `usage_limit_reached`, `usageLimitExceeded`), and a Gemini-style
/// `RESOURCE_EXHAUSTED`. Only the first line of `text` counts.
pub fn usage_limit(text: &str) -> Option<String> {
    let first = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    if let Some(w) = failover::usage_limit(first) { return Some(w.into()); }
    let lower = first.to_ascii_lowercase().replace('\u{2019}', "'");
    let hit = lower.starts_with("usage limit reached")
        || lower.contains("you've hit your usage limit")
        || lower.contains("usage_limit_reached")
        || lower.contains("usagelimitexceeded")
        || lower.contains("resource_exhausted");
    hit.then(|| if lower.contains("weekly") { "weekly" } else if lower.contains("5-hour") || lower.contains("5 hour") { "5-hour" } else { "usage" }.into())
}

/// A duration at the start of `words`: "72h 52m", "2 hours 13 minutes", "45 minutes and 3 seconds".
fn duration(rest: &str) -> Option<u64> {
    let words: Vec<&str> = rest.split_whitespace().take(6).collect();
    let unit = |u: &str| -> Option<u64> {
        let u = u.trim_end_matches(['.', ',', ')', ';']);
        Some(match u {
            "d" | "day" | "days" => 86_400_000,
            "h" | "hr" | "hrs" | "hour" | "hours" => 3_600_000,
            "m" | "min" | "mins" | "minute" | "minutes" => 60_000,
            "s" | "sec" | "secs" | "second" | "seconds" => 1_000,
            _ => return None,
        })
    };
    let (mut total, mut any, mut i) = (0u64, false, 0);
    while i < words.len() {
        let w = words[i].trim_end_matches(['.', ',', ')', ';']);
        let split = w.find(|c: char| !c.is_ascii_digit()).unwrap_or(w.len());
        let Ok(n) = w[..split].parse::<u64>() else { break };
        let (u, step) = if split < w.len() { (unit(&w[split..]), 1) } else { (words.get(i + 1).and_then(|u| unit(u)), 2) };
        let Some(u) = u else { break };
        total = total.saturating_add(n.saturating_mul(u));
        any = true;
        i += step;
        if words.get(i).is_some_and(|w| *w == "and") { i += 1; }
    }
    any.then_some(total)
}

/// How long until the limit resets, when the text says: "resets in 72h 52m", "try again in 2 hours 13 minutes",
/// "in 45 minutes" (any of its "in"s), or a trailing epoch ("…|1793066649", seconds or milliseconds). `None` for a
/// reset already past; at most `MAX_RESET_MS`.
pub fn reset_after(text: &str, now_ms: u64) -> Option<u64> {
    let lower = text.to_ascii_lowercase();
    if let Some(epoch) = lower.rsplit('|').next().filter(|_| lower.contains('|')).and_then(|t| t.trim().parse::<u64>().ok()).filter(|s| *s > 1_000_000_000) {
        let at = if epoch < 100_000_000_000 { epoch.saturating_mul(1000) } else { epoch };
        return Some(at.saturating_sub(now_ms)).filter(|d| *d > 0).map(|d| d.min(MAX_RESET_MS));
    }
    ["resets in ", "try again in ", "available again in ", " in "].iter()
        .flat_map(|k| lower.match_indices(k).map(move |(i, _)| i + k.len()))
        .find_map(|start| duration(&lower[start..]).filter(|d| *d > 0))
        .map(|d| d.min(MAX_RESET_MS))
}

/// The trouble on a thread's current run, if any. Its text is that run's own failure items (`view_of`).
pub fn classify(v: &ThreadView, now_ms: u64) -> Option<Trouble> {
    if !failed_run(v, now_ms) { return None; }
    let run = v.run.clone().unwrap_or_default();
    let text = v.error.clone().unwrap_or_default();
    let parsed = agent::limits::parse(&text, now_ms);
    let window = text.lines().find_map(usage_limit)
        .or_else(|| parsed.as_ref().map(|l| if l.billing { "balance".to_owned() } else { "usage".to_owned() }));
    match window {
        Some(w) => {
            // A window the text names more exactly (T3's notice id) wins over a bare "usage".
            let window = if w == "usage" { parsed.as_ref().and_then(|l| l.window.clone()).unwrap_or(w) } else { w };
            let reset_ms = parsed.and_then(|l| l.reset_ms).filter(|r| *r > now_ms && *r - now_ms <= MAX_RESET_MS)
                .or_else(|| reset_after(&text, now_ms).map(|d| now_ms.saturating_add(d)));
            Some(Trouble::UsageLimit { run, window, reset_ms })
        }
        None => Some(Trouble::Failed { run, text }),
    }
}

/// Whether the thread's current run failed: T3 says so, or it "completed" with a usage limit as its own failure text
/// (Claude Code ends a turn its limit refused as completed, with the limit as its reply; `failure_text` keeps only a
/// reply that is the harness's own error). Integration review 21 Nov (F04): such a run was left to nobody, as the relay's
/// own failover stands aside for this engine.
pub fn failed_run(v: &ThreadView, now_ms: u64) -> bool {
    v.state == "failed" || (v.state == "completed" && v.error.as_deref().is_some_and(|t| t.lines().any(|l| usage_limit(l).is_some()) || agent::limits::parse(t, now_ms).is_some()))
}

// ---- choosing ----

/// T3's Claude instance naming (`claudeAgent`, `claudeAgent_<name>`).
pub fn is_claude(instance: &str) -> bool { instance == "claudeAgent" || instance.starts_with("claudeAgent_") }
fn rank(instance: &str) -> u8 {
    if is_claude(instance) { 0 } else if instance.starts_with("codex") { 1 } else if instance.starts_with("grok") { 2 } else { 3 }
}

/// Until when `instance` is out: by the live reading (`accounts`; `u64::MAX` when it gave no reset), a limit Heimdall
/// saw (`spent`), or a failed check (`failed_check`). `None`: free at `now_ms`.
fn out_until(instance: &str, accounts: &[AccountQuota], spent: &BTreeMap<String, u64>, failed_check: &BTreeMap<String, u64>, now_ms: u64) -> Option<u64> {
    [spent.get(instance).copied(), failed_check.get(instance).copied()].into_iter().flatten()
        .chain(accounts.iter().filter(|a| a.instance == instance).filter_map(|a| spent_until(a, now_ms)))
        .filter(|u| *u > now_ms).max()
}

/// Where to move a thread off `current`, best first: enabled instances other than `current`, Claude accounts first
/// (T3's order), then Codex, Grok and the rest; never one spent by the live reading (`accounts`), by a limit Heimdall
/// saw (`spent`), or whose check failed (`failed_check`) before `now_ms`.
pub fn targets(current: &str, providers: &[Provider], accounts: &[AccountQuota], spent: &BTreeMap<String, u64>, failed_check: &BTreeMap<String, u64>, now_ms: u64) -> Vec<String> {
    let mut list: Vec<(u8, usize, &Provider)> = providers.iter().enumerate()
        .filter(|(_, p)| p.enabled && p.instance != current && !p.models.is_empty() && out_until(&p.instance, accounts, spent, failed_check, now_ms).is_none())
        // ---- night1130 accounts-routing ---- only accounts Toby allowed, never one seen dead (billing, sign-in).
        .filter(|(_, p)| agent::accounts::routable(&p.instance, now_ms))
        .map(|(i, p)| (rank(&p.instance), i, p)).collect();
    list.sort_by_key(|(r, i, _)| (*r, *i));
    list.into_iter().map(|(_, _, p)| p.instance.clone()).collect()
}

/// When the first enabled instance is free again, by the same rules `targets` chooses with (an instance whose reading
/// gave no reset counts only by what else is known of it).
fn first_free(providers: &[Provider], accounts: &[AccountQuota], spent: &BTreeMap<String, u64>, failed_check: &BTreeMap<String, u64>, now_ms: u64) -> Option<u64> {
    providers.iter().filter(|p| p.enabled && !p.models.is_empty())
        .filter_map(|p| out_until(&p.instance, accounts, spent, failed_check, now_ms))
        .filter(|u| *u != u64::MAX).min()
}

/// The model to run on `to`: the same model when it offers it (another Claude account), else its default, else its first.
pub fn target_model(from_model: &str, to: &Provider) -> String {
    if to.models.iter().any(|m| m == from_model) { return from_model.into(); }
    to.default_model.clone().or_else(|| to.models.first().cloned()).unwrap_or_default()
}

// ---- night1130 relay-switch (bug note 2026-11-30T07-36-39) ----
/// The app an instance runs in: every Claude account is Claude Code; Codex, Grok, Antigravity and any other harness
/// are each their own (`codex`, `codex_work` both Codex).
pub fn app_of(instance: &str) -> &str {
    if is_claude(instance) { "claudeAgent" } else { instance.split('_').next().unwrap_or(instance) }
}
/// Toby, 30 Nov 07:33: "when we are switching from Fable to Opus, like this is still Claude Code ... we don't really have
/// to do any magic right, but when we are hopping harnesses ... it does make sense to actually open a new thread in T3
/// Code". A move between these two stays in its thread; any other opens a new relay thread.
pub fn same_app(a: &str, b: &str) -> bool { app_of(a) == app_of(b) }
// ---- end night1130 relay-switch ----
/// An instance's name as Toby says it.
pub fn name(instance: &str) -> String {
    if is_claude(instance) { return failover::account_name(instance); }
    match instance { "codex" => "Codex".into(), "grok" => "Grok".into(), "antigravity" => "Antigravity".into(), "opencode" => "OpenCode".into(), other => other.into() }
}

/// Whether `client`, answering for a thread moved to `to` at `since_ms`, is that harness's session: a Codex or Grok
/// client for a move there (only a bound session answers for the relay without a thread id, and its binding was made
/// for this move); for another Claude account, a Claude client whose proxy session began after the move (T3 restarts
/// the provider session on a move, so a late call from the old session never counts; review 20 Nov).
pub fn answers_for(client: &Client, to: &str, since_ms: u64) -> bool {
    // night1130 relay-switch (bug note 2026-11-30T07-24-00 item 2): a call through Heimdall's CLI made from the relay's
    // own thread after the move counts too (`heimdall_emergency::mcp::CLI_CLIENT`; its time is the call's own). On 30
    // Nov Antigravity checked in through the CLI at 06:54:16 and the move still timed out at 06:56:34.
    if client.name == heimdall_emergency::mcp::CLI_CLIENT { return client.session_ms.is_some_and(|s| s >= since_ms); }
    if is_claude(to) {
        client.name.to_ascii_lowercase().contains("claude") && client.session_ms.is_none_or(|s| s >= since_ms)
    } else {
        heimdall_emergency::binding::client_fits(to, Some(&client.name))
    }
}

/// The message that resumes a moved thread. For the relay on a harness without thread ids it carries the binding
/// token; for the relay on any harness it asks for one read-only Heimdall call, the move's check.
pub fn resume_message(role: Role, why: &str, from: &str, to: &str, token: Option<&str>) -> String {
    let mut m = format!("Your run stopped: {why}. Heimdall moved this thread from {} to {}.", name(from), name(to));
    if role == Role::Relay {
        // night1130 relay-switch (bug note 2026-11-30T07-24-00 item 2): the check-in comes first, before any other tool
        // or diagnosis (on 30 Nov the first step ran three shell checks for 204 s and missed the check).
        m.push_str(CHECK_IN_FIRST);
        if let Some(t) = token { m.push_str(&bind_line(t)); }
        m.push_str(" Then call Heimdall's islands_list tool once: a read-only check that Heimdall's tools answer you.");
    }
    m.push_str(" Then check what is already done on disk (files, commits, background jobs) before you redo anything, and carry on with the brief and every steer you were given.");
    m
}
/// ---- fix1203 ux ---- (bug note 2026-12-03T18-42-24-2) Whether `instance`'s MCP sessions name their T3 thread
/// (`T3CODE_THREAD_ID` reaches Heimdall's MCP server), so Heimdall's tools answer them with no binding. Claude Code:
/// T3 sets it (docs/claude-relay.md). Antigravity: T3 runs it through its ACP bridge with the thread's environment;
/// on 3 Dec its relay called islands_list at 18:00:50 with no binding, and its bind_session at 18:02:28 was answered
/// "Bound already: this session names Heimdall's relay thread". Codex and Grok stay bound: that their sessions carry the
/// id has never been checked (docs/claude-relay.md, "T3CODE_THREAD_ID reaching MCP servers is checked for Claude").
pub fn names_thread(instance: &str) -> bool { heimdall_emergency::driver::names_thread(instance) }
/// The words that hand a binding token to the relay's thread.
pub fn bind_line(token: &str) -> String {
    // night1130 relay-switch (bug note 2026-11-30T07-24-00 item 2): no nudge toward the CLI. Antigravity has Heimdall's
    // MCP tools and its sessions name the thread; the old "through his CLI it answers at once" sent it to the CLI, whose
    // calls the move's check did not see. The CLI stays the fallback for a harness with no MCP tools (bug note
    // 2026-11-21T19-03-30), and its calls count now too.
    format!(" If Heimdall lists bind_session, call it once as an MCP tool with token {token} before checking in. If Heimdall lists other tools but omits bind_session, check in directly with islands_list. A successful response proves access. On refusal stop and report it, never try the CLI to bypass a refusal. With no tools, use his CLI only if the shell already carries the relay T3CODE_THREAD_ID. Otherwise wait for the recovery notice and bind through MCP.")
}
/// night1130 relay-switch: the relay's first act after any switch.
pub const CHECK_IN_FIRST: &str = " Before any other tool, command or diagnosis, check in with Heimdall's own tools: that is your first step.";

// ---- the engine ----

/// The harness watch: its state lives in `<data>/harness/state.json`, its records in the journal.
pub struct Harness { file: PathBuf, state: State, pub journal: Journal, started: Vec<Started>, ask_relay: bool }

impl Harness {
    pub fn open(data: &Path) -> Harness {
        let file = data.join("harness/state.json");
        let state = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        ENGINE.store(true, std::sync::atomic::Ordering::Release);
        Harness { file, state, journal: Journal::new(data), started: vec![], ask_relay: false }
    }
    /// The app asks the user where the relay goes (`RelayDown`), so the engine moves it only when asked (`ask_move`).
    /// Without it (no app to ask) the engine picks, as for a crewmate.
    pub fn ask_relay(&mut self) { self.ask_relay = true; }
    /// night1130 relay-switch: whether `thread` waits for a check-in now (a move waits for its check, or its outage is
    /// open), so a Heimdall tool call wakes the engine at once (`harness_t3n::tool_answered`).
    pub fn checking(&self, thread: &str) -> bool {
        self.state.threads.get(thread).is_some_and(|t| t.pending.is_some() || t.down.is_some()) || asked_move(thread).is_some()
    }
    /// The relay `thread`'s outage, if any.
    pub fn relay_down(&self, thread: &str) -> Option<RelayDown> {
        let t = self.state.threads.get(thread)?;
        t.down.clone().map(|d| RelayDown { busy: d.busy || t.pending.is_some() || t.asked.is_some() || asked_move(thread).is_some(), blocked: t.blocked.clone().filter(|_| t.asked.is_some() || asked_move(thread).is_some()), limits: self.state.limits.clone(), ..d })
    }
    /// ---- night1201 network ---- The relay `thread`'s wait for the network, if any.
    pub fn net_hold(&self, thread: &str) -> Option<NetHold> { self.state.threads.get(thread)?.net.clone() }
    fn save(&self) -> Result<()> {
        use std::io::Write;
        std::fs::create_dir_all(self.file.parent().unwrap())?;
        let tmp = self.file.with_extension(format!("json.{}.tmp", std::process::id()));
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&serde_json::to_vec_pretty(&self.state)?)?;
        f.sync_all()?;
        std::fs::rename(tmp, &self.file)?;
        Ok(())
    }

    /// One pass over one thread. `accounts`: the live quota reading when there is one (may be empty).
    pub async fn step<P: Port>(&mut self, port: &P, thread: &str, role: Role, accounts: &[AccountQuota], now_ms: u64) -> Result<Vec<Outcome>> {
        let out = self.step_inner(port, thread, role, &mut Quota::Given(accounts), now_ms).await;
        self.save()?;
        out
    }
    /// `step` with the quota read only when a decision needs it (`read`, at most once per step).
    pub async fn step_reading<P: Port>(&mut self, port: &P, thread: &str, role: Role, read: &(dyn Fn() -> Vec<AccountQuota> + Sync), now_ms: u64) -> Result<Vec<Outcome>> {
        let out = self.step_inner(port, thread, role, &mut Quota::Read(read, None), now_ms).await;
        self.save()?;
        out
    }
    /// The runs the steps since the last call started (`Started`).
    pub fn take_started(&mut self) -> Vec<Started> { std::mem::take(&mut self.started) }
    /// Sends into `thread`; the run it started is kept for the caller (`take_started`). `after`: the failed run it
    /// continues.
    #[allow(clippy::too_many_arguments)]
    async fn send_run<P: Port>(&mut self, port: &P, thread: &str, role: Role, on: &Selection, message: &str, request: &str, after: Option<&str>) -> Result<()> {
        let run = port.send(thread, message, request).await?;
        self.started.push(Started { thread: thread.to_owned(), role, run, on: on.clone(), after: after.map(str::to_owned) });
        Ok(())
    }
    /// A move's check that cannot happen yet (its message is held, or Heimdall T3 is quiet): it waits, and its deadline
    /// is counted from when it can.
    fn hold_check(&mut self, thread: &str, now_ms: u64) {
        if let Some(p) = self.ts(thread).pending.as_mut() { p.deadline_ms = p.deadline_ms.max(now_ms + CHECK_MS); }
    }
    /// The relay while Heimdall T3 is quiet: nothing is sent into it; journaled once per hold.
    fn quiet_hold(&mut self, thread: &str, now_ms: u64) -> Result<()> {
        if !std::mem::replace(&mut self.ts(thread).quiet_held, true) {
            self.journal.append(&json!({"type":"harness held","thread":thread,"why":"another Heimdall listens, so Heimdall wakes its agent only on the user's own input","at_ms":now_ms}))?;
        }
        Ok(())
    }

    async fn step_inner<P: Port>(&mut self, port: &P, thread: &str, role: Role, q: &mut Quota<'_>, now_ms: u64) -> Result<Vec<Outcome>> {
        // 1. T3 itself.
        match port.reach().await {
            Reach::Up => { self.state.t3_down_told = false; self.state.next_reopen_ms = None; }
            Reach::Refused(why) => {
                if std::mem::replace(&mut self.state.t3_down_told, true) { return Ok(vec![]); }
                let line = format!("T3 Code is open but refuses Heimdall's connection ({why}), so Heimdall cannot look after its threads until it is connected again.");
                self.journal.append(&json!({"type":"t3 unreachable","thread":thread,"refused":why,"at_ms":now_ms}))?;
                return Ok(vec![Outcome::Unreachable(line)]);
            }
            Reach::Closed => return self.t3_closed(port, thread, now_ms).await,
        }
        if port.owner_hold(thread) {return Ok(vec![])}
        let view = port.thread(thread).await?;
        let mut out = vec![];
        // Review r3 (sol B10): while another Heimdall listens, Heimdall T3 wakes its agent only on Toby's own input, so
        // no retry, resume, move message, resend or rebind goes into the relay; what waits stays as it is until the quiet
        // ends, or until Toby's own new turn there replaces the failed one.
        let hush = role == Role::Relay && port.quiet();
        if !hush { self.ts(thread).quiet_held = false; }
        // 2. The relay's binding on a harness without thread ids.
        if role == Role::Relay {
            if let Some(o) = self.binding_care(port, thread, &view, hush, now_ms).await? { return Ok(o); }
        }
        // The relay's outage is over once a newer run worked where its tools are not known to fail (the user signed in
        // and went on in T3): a move still asked for goes with it.
        let running = crate::threads::ACTIVE.contains(&view.state.as_str());
        if let Some(d) = self.ts(thread).down.as_mut() {
            d.busy = running && !d.failed.contains_key(&view.instance);
            let worked = view.state == "completed" && view.run.as_deref() != Some(d.run.as_str()) && !d.failed.contains_key(&view.instance);
            // Or a turn that still runs there has called Heimdall's tools since (he moved it himself, and it may be long).
            let at = d.at_ms;
            let called = running && !d.failed.contains_key(&view.instance) && port.answered(thread, at).is_some_and(|c| answers_for(&c, &view.instance, at));
            let worked = worked || called;
            if worked && classify(&view, now_ms).is_none() && self.ts(thread).pending.is_none() {
                self.ts(thread).down = None;
                self.ts(thread).asked = None;
                // ---- fix1203 review ---- the streak of failures ends with it.
                self.ts(thread).failing = None;
                drop_move(thread);
                self.state.spent.remove(&view.instance);
                self.state.limits.remove(&view.instance);
                self.state.account_marks.remove(&view.instance);
                self.journal.append(&json!({"type":"harness relay back","thread":thread,"instance":view.instance,"at_ms":now_ms}))?;
            }
        }
        // ---- fix1203 review ---- a streak of failures ends with any sign its provider worked, or on another instance.
        self.failing_care(thread, &view, now_ms);
        // 2b. n1122/misc: a move asked for by name (crew_change's account) comes before any check or trouble.
        let dropped = DROPPED.lock().unwrap_or_else(|e| e.into_inner()).remove(thread);
        if dropped { self.ts(thread).asked = None; }
        match asked_move(thread) {
            Some(a) => self.ts(thread).asked = Some(a),
            // Kept over a restart: waiting again where `crew_status` sees it.
            None => if let Some(a) = self.ts(thread).asked.clone() { ask_move(thread, a) },
        }
        if let Some(a) = self.state.threads.get(thread).and_then(|t| t.asked.clone()) {
            if let Some(o) = self.asked_move(port, thread, role, &view, a, now_ms).await? { return Ok(o); }
        }
        // night1130 relay-switch: a move he made by hand since supersedes the one waiting for its check.
        let by_hand = BY_HAND.lock().unwrap_or_else(|e| e.into_inner()).remove(thread);
        if let (Some(at), Some(p)) = (by_hand, self.state.threads.get(thread).and_then(|t| t.pending.clone())) {
            if at >= p.at_ms {
                let t = self.ts(thread);
                t.pending = None;
                t.failed_check.remove(&p.to.instance);
                self.journal.append(&json!({"type":"harness check superseded","thread":thread,"to":p.to,"by_hand_ms":at,"at_ms":now_ms}))?;
            }
        }
        // 3. A move waiting for its check.
        if let Some(p) = self.state.threads.get(thread).and_then(|t| t.pending.clone()) {
            if !p.sent && hush {
                self.hold_check(thread, now_ms);
                self.quiet_hold(thread, now_ms)?;
                return Ok(out);
            }
            if !p.sent { return self.resend(port, thread, role, q.get(), p, now_ms).await; }
            let client = match role { Role::Relay => port.answered(thread, p.at_ms).filter(|c| answers_for(c, &p.to.instance, p.at_ms)), Role::Crew => None };
            let new_run = view.run.as_deref().is_some_and(|r| r != p.run);
            let crew_ok = role == Role::Crew && new_run && matches!(view.state.as_str(), "running" | "waiting" | "completed") && !failed_run(&view, now_ms);
            if client.is_some() || crew_ok {
                self.journal.append(&json!({"type":"harness check","thread":thread,"role":role,"to":p.to,"ok":true,
                    "client":client.as_ref().map(|c| json!({"name":c.name,"version":c.version})),"at_ms":now_ms}))?;
                self.ts(thread).pending = None;
                self.ts(thread).down = None;
                // ---- fix1203 review ----
                self.ts(thread).failing = None;
                out.push(Outcome::Verified { to: p.to.clone(), client });
            } else if role == Role::Crew && port.held(thread) {
                // Review r3 (neon S6): the resume waits in the crewmate's inbox (paused, or not delivered yet): no run
                // could start, so nothing failed; the check counts from its delivery.
                self.hold_check(thread, now_ms);
                return Ok(out);
            } else if now_ms >= p.deadline_ms || (new_run && failed_run(&view, now_ms)) {
                if hush {
                    self.hold_check(thread, now_ms);
                    self.quiet_hold(thread, now_ms)?;
                    return Ok(out);
                }
                // A failed pick goes back to the card and ends nothing, so no work holds it.
                if self.ts(thread).down.is_none() && self.deferred(port, thread, now_ms).await? { return Ok(out); }
                return self.move_back(port, thread, role, q.get(), p, now_ms).await;
            } else {
                return Ok(out);
            }
        }
        // ---- fix1203 net (bug note 2026-12-03T18-42-21) ---- an outage that is no account's (its runs failed with no
        // account reason) becomes the network hold once its host is confirmed down: on 3 Dec the 17:37 outage stayed an
        // account outage after 17:38:12 confirmed api.anthropic.com down, and the relay was switched twice.
        if role == Role::Relay && self.outage_to_net_hold(port, thread, &view, now_ms)? { return Ok(out); }
        // ---- night1201 network ---- the relay waits for the network: nothing else is done for it meanwhile.
        if role == Role::Relay {
            if let Some(o) = self.network_hold(port, thread, role, &view, now_ms).await? { return Ok(o); }
        }
        // 4. Trouble on the current run.
        let Some(trouble) = classify(&view, now_ms) else {
            if view.state == "completed" {
                self.ts(thread).retried_run = None;
                // ---- fix1203 net ---- a run that worked ends the streak of failures.
                self.ts(thread).failing = None;
                // A turn after a sign-in failure worked: that sign-in is fine, and nothing it saw counts any more.
                if let Some(ep) = self.ts(thread).auth.clone().filter(|e| view.run.as_deref() != Some(e.run.as_str())) {
                    self.ts(thread).auth = None;
                    self.state.sign_in.remove(&ep.instance);
                    self.journal.append(&json!({"type":"harness sign-in back","thread":thread,"instance":ep.instance,"at_ms":now_ms}))?;
                }
            }
            return Ok(out);
        };
        let run = match &trouble { Trouble::UsageLimit { run, .. } | Trouble::Failed { run, .. } => run.clone() };
        // Bug note 2026-11-22T13-30-45: a run that failed on its account's sign-in ("Failed to authenticate: this login
        // reached its time limit"). Review 23 Nov (blocker): one such failure is known to be transient, so it moves
        // nobody else. The relay is continued once at once and then moved, as any failure (it answers Toby, so it does
        // not wait); a crewmate is continued where it is after `workers::AUTH_RETRY_MS`, as a task is, and moved only when
        // that retry fails too or another thread fails on the same sign-in (`Harness::sign_in`). Only then, the account
        // re-checked, every other crewmate and task on it follows (`Port::evacuate`).
        let sign_in = match &trouble { Trouble::Failed { text, .. } => crate::text::auth_failure(text), Trouble::UsageLimit { .. } => None };
        // A crewmate's plain failure is the crew's to resume (`crew::Crew::on_result`, through its inbox): one owner of
        // a crew turn's resume (integration review 21 Nov, F05). Its usage limits and T3's outages stay here.
        if role == Role::Crew && matches!(trouble, Trouble::Failed { .. }) && sign_in.is_none() { return Ok(out); }
        if self.ts(thread).handled_run.as_deref() == Some(run.as_str()) { return Ok(out); }
        // Integrated review, 15 Dec: a crewmate's turn a Report Refresh message started is the refresh's alone. Its usage
        // limit or sign-in failure moves and retries nothing (the app closes the request; a late resend would refresh a
        // page nobody waits for); the crewmate's next real turn meets the account as it is.
        if role == Role::Crew && port.refresh_turn(thread, &run) {
            self.ts(thread).handled_run = Some(run.clone());
            self.journal.append(&json!({"type":"harness refresh turn","thread":thread,"run":run,"why":"a Report Refresh's own turn is never moved or retried","at_ms":now_ms}))?;
            return Ok(out);
        }
        if hush {
            self.quiet_hold(thread, now_ms)?;
            return Ok(out);
        }
        // ---- fix1203 review ---- a sign-in or start failure is looked at against the network first: Antigravity's
        // "authenticate" failed with no ENOTFOUND while the Mac was offline (3 Dec 17:37:32). While the Mac is offline or
        // its host does not answer, it is no evidence against the account: nothing is marked spent or gone.
        let kind = match &trouble { Trouble::UsageLimit { .. } => crate::text::Down::Quota, Trouble::Failed { text, .. } => crate::text::down(text) };
        if matches!(trouble, Trouble::Failed { .. }) && (sign_in.is_some() || matches!(kind, crate::text::Down::SignIn | crate::text::Down::CannotStart))
            && self.offline_failure(port, thread, role, &view, &run, now_ms, &mut out).await? { return Ok(out); }
        let mut dead = false;
        if let Some(reason) = &sign_in {
            match self.sign_in(port, thread, role, &view, &run, reason, &mut out, now_ms).await? {
                Some(d) => dead = d,
                None => return Ok(out),
            }
        }
        // ---- night1201 network (bug note 2026-11-30T16-06-00) ---- a drop is never retried into, checked or switched
        // away from: the relay waits for the network. Review 1201 #3: only once its provider's host is confirmed
        // unreachable; with the host answering it is handled as any failure.
        let kind = match kind {
            // ---- fix1203 net ---- a failure with no account reason is network-suspect too: the host is probed first.
            // A drop is probed at once; with the host answering, both wait out the streak's backoff (`Failing`).
            k @ (crate::text::Down::Network | crate::text::Down::Failing) if role == Role::Relay => {
                // ---- fix1203 review ---- this failure joins the streak, or starts a new one.
                self.failing_seen(thread, &view.instance, &run, now_ms);
                let waiting = self.ts(thread).failing.as_ref().is_some_and(|f| now_ms < f.next_ms);
                if waiting && k == crate::text::Down::Failing { return Ok(out); }
                if self.network_failure(port, thread, &view.instance, &run, now_ms)? {
                    // Held for the network: its time is no provider's failing. Still being checked: the streak goes on
                    // (each new failed run is checked first, so clearing it then would restart it every run).
                    if self.ts(thread).net.as_ref().is_some_and(|h| h.run == run) { self.ts(thread).failing = None; }
                    return Ok(out);
                }
                if waiting { return Ok(out); }
                crate::text::Down::Failing
            }
            k => k,
        };
        // ---- fix1203 net ---- with the host answering, the same thread is continued in place with a backoff until the
        // provider has kept failing for `FAILING_LIMIT_MS`; never moved before.
        if matches!(trouble, Trouble::Failed { .. }) && role == Role::Relay && kind == crate::text::Down::Failing && self.ts(thread).seen.as_ref().is_none_or(|s| s.run != run) {
            let t = self.ts(thread);
            let f = t.failing.get_or_insert_with(|| Failing { since_ms: now_ms, next_ms: now_ms, instance: Some(view.instance.clone()), run: Some(run.clone()), last_ms: Some(now_ms), ..Failing::default() });
            if now_ms.saturating_sub(f.since_ms) < FAILING_LIMIT_MS {
                f.tries += 1;
                f.next_ms = now_ms + (FAILING_FIRST_MS << (f.tries - 1).min(8)).min(FAILING_MAX_MS);
                let tries = f.tries;
                let from = Selection { instance: view.instance.clone(), model: view.model.clone() };
                self.send_run(port, thread, role, &from, "Your last run failed. Check what is already done on disk, then continue.", &format!("heimdall-harness-retry-{thread}-{run}"), Some(&run)).await?;
                // ---- fix1203 review ---- the run it started is the streak's own.
                let retry = self.started.last().and_then(|s| s.run.clone());
                let t = self.ts(thread);
                t.retried_run = Some(run.clone());
                t.handled_run = Some(run.clone());
                if let Some(f) = t.failing.as_mut() { f.retry = retry; }
                self.journal.append(&json!({"type":"harness retry","thread":thread,"role":role,"run":run,"instance":from.instance,"try":tries,"at_ms":now_ms}))?;
                out.push(Outcome::Retried);
                return Ok(out);
            }
            t.retried_run = Some(run.clone());
        }
        let ask = self.ask_relay && role == Role::Relay;
        // A run that failed where a move already failed is that move's, not a new outage.
        if ask && self.ts(thread).down.as_ref().is_some_and(|d| d.failed.contains_key(&view.instance)) { return Ok(out); }
        let t = self.ts(thread);
        let waited = match &t.wait {
            _ if ask => false,
            Some(w) if w.run == run && now_ms < w.until => return Ok(out),
            Some(w) => w.run == run,
            None => false,
        };
        let from = Selection { instance: view.instance.clone(), model: view.model.clone() };
        // night1130 relay-switch (bug note 2026-11-30T07-24-00 item 1): a dead account (a payment past due, a dead
        // sign-in, a spent quota or subscription) is never tried again: on 30 Nov that retry cost 24 s before the card.
        if matches!(trouble, Trouble::Failed { .. }) && role == Role::Relay && !kind.gone() && (!ask || kind == crate::text::Down::Failing) && t.retried_run.is_none() && t.seen.as_ref().is_none_or(|s| s.run != run) {
            // First failure: continue once where it is.
            self.send_run(port, thread, role, &from, "Your last run failed. Check what is already done on disk, then continue.", &format!("heimdall-harness-retry-{thread}-{run}"), Some(&run)).await?;
            let t = self.ts(thread);
            t.retried_run = Some(run.clone());
            t.handled_run = Some(run.clone());
            self.journal.append(&json!({"type":"harness retry","thread":thread,"role":role,"run":run,"instance":from.instance,"at_ms":now_ms}))?;
            out.push(Outcome::Retried);
            return Ok(out);
        }
        // The quota reading, now that a decision needs it.
        let accounts = q.get();
        // The run's reading, once.
        let seen = match self.ts(thread).seen.clone().filter(|s| s.run == run) {
            Some(s) => s,
            None => {
                let (why, until, window) = match &trouble {
                    // A dead sign-in does not come back by itself within a failure's half hour.
                    Trouble::Failed { .. } if sign_in.is_some() => {
                        (format!("{}'s sign-in failed ({})", name(&from.instance), sign_in.clone().unwrap_or_default()), now_ms + failover::DEFAULT_SPENT_MS, Some("sign-in".to_owned()))
                    }
                    Trouble::Failed { .. } if kind == crate::text::Down::Ended => (format!("{}'s subscription ended", name(&from.instance)), now_ms + failover::DEFAULT_SPENT_MS, None),
                    // night1130 relay-switch: the real reason, said as it is.
                    Trouble::Failed { .. } if kind == crate::text::Down::Billing => (format!("{}'s payment is past due", name(&from.instance)), now_ms + failover::DEFAULT_SPENT_MS, Some("billing".to_owned())),
                    Trouble::Failed { .. } if ask && kind == crate::text::Down::SignIn => (format!("{}'s sign-in failed", name(&from.instance)), now_ms + failover::DEFAULT_SPENT_MS, None),
                    Trouble::Failed { .. } if ask && kind == crate::text::Down::CannotStart => (format!("{} could not start", name(&from.instance)), now_ms + FAILED_SPENT_MS, None),
                    // ---- fix1203 net ---- the relay only after `FAILING_LIMIT_MS` of failures with its host answering.
                    Trouble::Failed { .. } if role == Role::Relay && kind == crate::text::Down::Failing => {
                        let since = self.state.threads.get(thread).and_then(|t| t.failing.as_ref()).map_or(now_ms, |f| f.since_ms);
                        (format!("it kept failing for {} minutes with the internet and its host up", now_ms.saturating_sub(since).div_ceil(60_000).max(1)), now_ms + FAILED_SPENT_MS, None)
                    }
                    Trouble::Failed { .. } => ("it failed twice in a row".to_owned(), now_ms + FAILED_SPENT_MS, None),
                    Trouble::UsageLimit { window, reset_ms, .. } => {
                        let reading = accounts.iter().find(|a| a.instance == from.instance).and_then(|a| spent_until(a, now_ms)).filter(|u| *u != u64::MAX);
                        let until = reset_ms.or(reading).filter(|u| *u > now_ms).unwrap_or(now_ms + failover::DEFAULT_SPENT_MS);
                        let why = match window.as_str() {
                            "balance" => format!("{}'s prepaid balance ran out", name(&from.instance)),
                            "usage" => format!("{} hit its usage limit", name(&from.instance)),
                            w => format!("{} hit its {w} limit", name(&from.instance)),
                        };
                        (why, until, Some(window.clone()))
                    }
                };
                // ---- night1130 review 1130 #3 ---- a lapsed payment (or an ended subscription) and a sign-in seen dead
                // mark the account for every account choice, told once (`agent::accounts::mark_gone`), as a task's,
                // a background job's or a persona's failure does.
                if let Trouble::Failed { text, .. } = &trouble {
                    let reason = match kind {
                        crate::text::Down::Billing | crate::text::Down::Ended => Some(agent::accounts::GoneReason::Billing),
                        _ if sign_in.is_some() && dead => Some(agent::accounts::GoneReason::SignIn),
                        _ => None,
                    };
                    if let Some(reason) = reason { agent::accounts::mark_gone(&from.instance, reason, text, None, now_ms); }
                }
                // ---- end night1130 review 1130 #3 ----
                let spent = self.state.spent.entry(from.instance.clone()).or_insert(0);
                *spent = (*spent).max(until);
                if matches!(trouble, Trouble::UsageLimit { .. }) { self.state.limits.insert(from.instance.clone(), until); }
                // ---- fix1203 review ---- a mark of the account's own, kept apart from a plain failure's.
                if sign_in.is_some() || !matches!(kind, crate::text::Down::Failing | crate::text::Down::Network) {
                    let mark = self.state.account_marks.entry(from.instance.clone()).or_insert(0);
                    *mark = (*mark).max(until);
                }
                let s = Seen { run: run.clone(), why, until, window };
                self.ts(thread).seen = Some(s.clone());
                s
            }
        };
        // Bug note 2026-11-29T07-16-27: the app asks where the relay goes; the move comes back as an ask.
        if ask {
            let t = self.ts(thread);
            t.handled_run = Some(run.clone());
            match t.down.as_mut().filter(|d| d.from.instance == from.instance) {
                // He spoke again and that failed too: the same outage, its newest run.
                Some(d) => { d.run = run; d.kind = kind; d.why = seen.why; }
                None => {
                    let until_ms = matches!(kind, crate::text::Down::Quota).then_some(seen.until);
                    self.journal.append(&json!({"type":"harness relay down","thread":thread,"from":from,"kind":kind,"why":seen.why,"run":run,"at_ms":now_ms}))?;
                    self.ts(thread).down = Some(RelayDown { at_ms: now_ms, run, from, kind, why: seen.why, until_ms, failed: BTreeMap::new(), busy: false, blocked: None, limits: BTreeMap::new(), dead });
                }
            }
            return Ok(out);
        }
        let failed = self.ts(thread).failed_check.clone();
        // Looked at again after a wait, and where it ran is free again: resumed there, no move. A sign-in nothing could
        // take the thread from is tried again where it is (it may be signed in again meanwhile), never left stalled.
        if waited && (sign_in.is_some() || out_until(&from.instance, accounts, &self.state.spent, &BTreeMap::new(), now_ms).is_none()) {
            self.send_run(port, thread, role, &from, "What stopped your run has reset. Check what is already done on disk, then continue.", &format!("heimdall-harness-resume-{thread}-{run}"), Some(&run)).await?;
            let t = self.ts(thread);
            t.handled_run = Some(run.clone());
            t.wait = None;
            self.journal.append(&json!({"type":"harness resume","thread":thread,"role":role,"run":run,"instance":from.instance,"at_ms":now_ms}))?;
            out.push(Outcome::Retried);
            return Ok(out);
        }
        // Bug note 2026-11-29T07-16-27: every instance is considered each time. A move back to the account this thread
        // left is stopped by that account's `spent` entry and one that failed its check by `failed_check`, never by a
        // bar on every move until the left account resets (claudeAgent's, 27 to 30 Nov, hid Codex, Grok and Antigravity).
        // One provider list for the whole decision (review 20 Nov: a second read could miss the target and panic).
        let providers = port.providers().await?;
        let candidates = targets(&from.instance, &providers, accounts, &self.state.spent, &failed, now_ms);
        let Some(target) = candidates.first().and_then(|i| providers.iter().find(|p| &p.instance == i)).cloned() else {
            // Nothing left: told once per account and window, looked at again then.
            let back = first_free(&providers, accounts, &self.state.spent, &failed, now_ms).unwrap_or(seen.until);
            let back = back.max(now_ms + 60_000);
            // A dead sign-in with nowhere to go: retried where it is every `AUTH_RETRY_MS` meanwhile.
            let retry = if sign_in.is_some() { back.min(now_ms + crate::workers::AUTH_RETRY_MS) } else { back };
            self.journal.append(&json!({"type":"harness stuck","thread":thread,"role":role,"from":from,"why":seen.why,"back_ms":back,"retry_ms":retry,"at_ms":now_ms}))?;
            let t = self.ts(thread);
            t.wait = Some(Wait { run: run.clone(), until: retry });
            if t.told_none_until.is_some_and(|u| u > now_ms) && t.told_none_from.as_deref() == Some(from.instance.as_str()) { return Ok(out); }
            t.told_none_until = Some(back);
            t.told_none_from = Some(from.instance.clone());
            let who = match role { Role::Relay => "Heimdall's agent".to_owned(), Role::Crew => format!("A crewmate's thread ({thread})") };
            out.push(Outcome::TellUser(format!("{who} stopped because {}, and no other account or harness is left to move it to. The first one back is free at {}; Heimdall resumes it then.", seen.why, agent::limits::when(back, now_ms))));
            return Ok(out);
        };
        if self.deferred(port, thread, now_ms).await? { return Ok(out); }
        let why = seen.why.clone();
        let switched = self.switch(port, thread, role, from, view.options.clone(), &target, seen.why, run, seen.until, now_ms).await?;
        let followers = match (&sign_in, switched.first()) {
            (Some(_), Some(Outcome::Switched { from, to })) if dead && self.still_dead(port, &from.instance, thread, now_ms).await => {
                let moved = port.evacuate(&from.instance, &to.instance, &why, now_ms).await;
                eprintln!("harness: {}'s sign-in died ({thread} moved to {}); asked to follow: {}", from.instance, to.instance, if moved.is_empty() { "nothing else".to_owned() } else { moved.join("; ") });
                self.journal.append(&json!({"type":"harness evacuate","thread":thread,"role":role,"from":from.instance,"to":to.instance,"why":why,"moved":moved,"at_ms":now_ms}))?;
                Some(Outcome::SignedOut { instance: from.instance.clone(), to: to.clone(), moved })
            }
            // night1126 crew-switchover (bug note 2026-11-24T08-09-51): an account that hit its usage limit is left by
            // everyone on it, not only by the thread that failed first: every crewmate and task Heimdall follows there
            // is asked to move too (made once its turn and background work end; `asked_move`).
            // night1130 review 1130 #3: a lapsed payment or an ended subscription too: the account cannot serve anyone.
            (None, Some(Outcome::Switched { from, to })) if matches!(trouble, Trouble::UsageLimit { .. }) || matches!(kind, crate::text::Down::Billing | crate::text::Down::Ended) => {
                let moved = port.evacuate(&from.instance, &to.instance, &why, now_ms).await;
                if !moved.is_empty() {
                    eprintln!("harness: {} hit its limit ({thread} moved to {}); asked to follow: {}", from.instance, to.instance, moved.join("; "));
                    self.journal.append(&json!({"type":"harness follow","thread":thread,"role":role,"from":from.instance,"to":to.instance,"why":why,"moved":moved,"at_ms":now_ms}))?;
                }
                None
            }
            _ => None,
        };
        out.extend(switched);
        out.extend(followers);
        Ok(out)
    }

    /// T3 Code is closed or not answering: reopened at most once per `REOPEN_MS` for every thread together; said once.
    async fn t3_closed<P: Port>(&mut self, port: &P, thread: &str, now_ms: u64) -> Result<Vec<Outcome>> {
        let outcome = if !port.installed() {
            Outcome::Unreachable("T3 Code is not answering, and it is not installed on this Mac.".into())
        } else if self.state.next_reopen_ms.is_some_and(|n| now_ms < n) {
            return Ok(vec![]);
        } else {
            self.state.next_reopen_ms = Some(now_ms + REOPEN_MS);
            if port.reopen().await {
                self.state.t3_down_told = false;
                self.state.next_reopen_ms = None;
                Outcome::Reopened("T3 Code had closed, so Heimdall opened it again.".into())
            } else {
                Outcome::Unreachable("T3 Code is closed and did not open again when Heimdall tried.".into())
            }
        };
        // Said once per outage; a reopen is always said.
        let told = std::mem::replace(&mut self.state.t3_down_told, !matches!(outcome, Outcome::Reopened(_)));
        if told && !matches!(outcome, Outcome::Reopened(_)) { return Ok(vec![]); }
        self.journal.append(&json!({"type":"t3 unreachable","thread":thread,"outcome":format!("{outcome:?}"),"at_ms":now_ms}))?;
        Ok(vec![outcome])
    }

    /// Review 23 Nov (blocker): a run that failed on its account's sign-in. `Some(true)`: the account counts as dead
    /// (another thread failed on it within `SIGN_IN_WINDOW_MS`, or this thread's retry after `workers::AUTH_RETRY_MS`
    /// failed too): the thread moves and, the account re-checked, the rest follow. `Some(false)`: the relay, moved by
    /// the usual rule (continued once at once, then moved) and alone. `None`: handled here: a crewmate waits for its one
    /// retry where it is, or got it.
    #[allow(clippy::too_many_arguments)]
    async fn sign_in<P: Port>(&mut self, port: &P, thread: &str, role: Role, view: &ThreadView, run: &str, reason: &str, out: &mut Vec<Outcome>, now_ms: u64) -> Result<Option<bool>> {
        let instance = view.instance.clone();
        let since = now_ms.saturating_sub(SIGN_IN_WINDOW_MS);
        let fails = self.state.sign_in.entry(instance.clone()).or_default();
        fails.retain(|f| f.at_ms >= since);
        if !fails.iter().any(|f| f.thread == thread && f.run == run) {
            fails.push(SignInFail { thread: thread.to_owned(), run: run.to_owned(), at_ms: now_ms });
        }
        let ep = self.ts(thread).auth.clone().filter(|e| e.instance == instance && e.failed_ms + crate::workers::AUTH_RETRY_MS >= since);
        let retry_failed = ep.as_ref().is_some_and(|e| e.retried && e.run != run);
        let other = if retry_failed { None } else { self.failing_elsewhere(port, &instance, thread, now_ms).await };
        if retry_failed || other.is_some() {
            let evidence = match &other { Some(o) => format!("thread {o} failed on it too"), None => "its retry failed too".to_owned() };
            // Once per failed run (a pass waiting for a free account sees the same run again).
            if self.ts(thread).seen.as_ref().is_some_and(|s| s.run == run) { return Ok(Some(true)); }
            self.journal.append(&json!({"type":"harness sign-in dead","thread":thread,"role":role,"instance":instance,"run":run,"why":reason,"evidence":evidence,"at_ms":now_ms}))?;
            return Ok(Some(true));
        }
        if role == Role::Relay { return Ok(Some(false)); }
        let mut ep = ep.unwrap_or(AuthEp { instance: instance.clone(), run: run.to_owned(), failed_ms: now_ms, retried: false, told: false });
        // More failures before the retry are the same episode; the retry continues the latest.
        ep.run = run.to_owned();
        if now_ms < ep.failed_ms + crate::workers::AUTH_RETRY_MS {
            if !std::mem::replace(&mut ep.told, true) {
                self.journal.append(&json!({"type":"harness sign-in wait","thread":thread,"role":role,"instance":instance,"run":run,"why":reason,"retry_ms":ep.failed_ms + crate::workers::AUTH_RETRY_MS,"at_ms":now_ms}))?;
            }
            self.ts(thread).auth = Some(ep);
            return Ok(None);
        }
        let on = Selection { instance: instance.clone(), model: view.model.clone() };
        let message = format!("Your last run failed on its sign-in ({reason}). Heimdall waited a few minutes and continues it here once. Check what is already done on disk, then continue.");
        self.send_run(port, thread, role, &on, &message, &format!("heimdall-harness-signin-{thread}-{run}"), Some(run)).await?;
        ep.retried = true;
        let t = self.ts(thread);
        t.auth = Some(ep);
        t.handled_run = Some(run.to_owned());
        self.journal.append(&json!({"type":"harness sign-in retry","thread":thread,"role":role,"instance":instance,"run":run,"at_ms":now_ms}))?;
        out.push(Outcome::Retried);
        Ok(None)
    }
    /// Another thread whose run failed on `instance`'s sign-in within `SIGN_IN_WINDOW_MS` and has not worked on it
    /// since (T3's own read of it, now): a crewmate or the relay the engine saw, or a task Heimdall follows.
    async fn failing_elsewhere<P: Port>(&mut self, port: &P, instance: &str, thread: &str, now_ms: u64) -> Option<String> {
        let others: Vec<SignInFail> = self.state.sign_in.get(instance).into_iter().flatten().filter(|f| f.thread != thread).cloned().collect();
        for f in others {
            match port.thread(&f.thread).await {
                // A later run on the same account that did not fail: that sign-in worked again.
                Ok(v) if v.instance == instance && v.run.as_deref() != Some(f.run.as_str()) && !failed_run(&v, now_ms) => {
                    if let Some(list) = self.state.sign_in.get_mut(instance) { list.retain(|x| x != &f); }
                }
                Ok(_) => return Some(f.thread),
                // Unreadable: no evidence either way.
                Err(_) => {}
            }
        }
        port.sign_in_failed_elsewhere(instance, thread, now_ms.saturating_sub(SIGN_IN_WINDOW_MS))
    }
    /// The re-check before anyone else is asked to follow: no turn on `instance` worked since its sign-in failures
    /// (`State::sign_in` is cleared by one that did, and every other thread on record is read again).
    async fn still_dead<P: Port>(&mut self, port: &P, instance: &str, thread: &str, now_ms: u64) -> bool {
        if self.state.sign_in.get(instance).is_none_or(|l| l.is_empty()) { return false; }
        let others: Vec<SignInFail> = self.state.sign_in.get(instance).into_iter().flatten().filter(|f| f.thread != thread).cloned().collect();
        for f in others {
            if let Ok(v) = port.thread(&f.thread).await {
                if v.instance == instance && v.run.as_deref() != Some(f.run.as_str()) && !failed_run(&v, now_ms) { return false; }
            }
        }
        true
    }

    /// Whether work still running in the thread holds a move back (journaled once per hold).
    async fn deferred<P: Port>(&mut self, port: &P, thread: &str, now_ms: u64) -> Result<bool> {
        let Some(work) = port.live_work(thread).await else {
            self.ts(thread).deferred = false;
            return Ok(false);
        };
        self.ts(thread).blocked = Some(work.clone());
        if !std::mem::replace(&mut self.ts(thread).deferred, true) {
            self.journal.append(&json!({"type":"harness deferred","thread":thread,"work":work,"at_ms":now_ms}))?;
        }
        Ok(true)
    }

    /// Moves `thread` from `from` to `target` and sends the resume message. `Err` only when T3 was left unchanged (the
    /// binding or the move failed); a resume message that did not reach T3 is sent again on the next pass.
    #[allow(clippy::too_many_arguments)]
    async fn switch<P: Port>(&mut self, port: &P, thread: &str, role: Role, from: Selection, from_options: Option<Value>, target: &Provider, why: String, run: String, until: u64, now_ms: u64) -> Result<Vec<Outcome>> {
        let request = run.clone();
        self.switch_as(port, thread, role, from, from_options, target, why, run, &request, until, now_ms).await
    }
    /// `switch` with the resume message's request named: a target picked again for the same run is a new message.
    #[allow(clippy::too_many_arguments)]
    async fn switch_as<P: Port>(&mut self, port: &P, thread: &str, role: Role, from: Selection, from_options: Option<Value>, target: &Provider, why: String, run: String, request: &str, until: u64, now_ms: u64) -> Result<Vec<Outcome>> {
        let to = Selection { instance: target.instance.clone(), model: target_model(&from.model, target) };
        // The same driver keeps the selection's options (its effort); another harness starts from its own.
        let options = from_options.clone().filter(|_| is_claude(&from.instance) && is_claude(&to.instance));
        let bound = role == Role::Relay && !names_thread(&to.instance);
        // The binding first: local and cheap, and undone when the move fails.
        let token = if bound {
            match port.bind(thread, &to.instance, now_ms) {
                Ok(t) => Some(t),
                Err(e) => {
                    self.ts(thread).failed_check.insert(to.instance.clone(), now_ms + FAILED_SPENT_MS);
                    self.journal.append(&json!({"type":"harness bind failed","thread":thread,"to":to,"error":e.to_string(),"at_ms":now_ms}))?;
                    return Err(e.context(format!("binding the relay to {}", name(&to.instance))));
                }
            }
        } else {
            if role == Role::Relay { port.unbind(); }
            None
        };
        // The move is on record before T3 changes: a crash from here on leaves a move to check or undo.
        let prior_until = self.ts(thread).last_move_until;
        let pending = Pending { from: from.clone(), from_options, to: to.clone(), at_ms: now_ms, deadline_ms: now_ms + CHECK_MS, run: run.clone(), prior_until, why: why.clone(), sent: false, resends: 0, request: (request != run).then(|| request.to_owned()) };
        self.ts(thread).pending = Some(pending);
        self.save()?;
        if let Err(e) = port.configure(thread, &to, options.as_ref()).await {
            // A timed-out call may still have been applied: T3's own read decides.
            if !port.thread(thread).await.is_ok_and(|v| v.instance == to.instance) {
                self.ts(thread).pending = None;
                if token.is_some() { port.unbind(); }
                return Err(e);
            }
        }
        let t = self.ts(thread);
        t.handled_run = Some(run.clone());
        t.last_move_until = Some(until);
        t.retried_run = None;
        t.wait = None;
        t.bound = bound.then(|| to.instance.clone());
        t.contests = 0;
        // ---- fix1203 review ---- the streak was the instance it left.
        t.failing = None;
        self.journal.append(&json!({"type":RECORD,"thread":thread,"role":role,"from":from,"to":to,"why":why,
            "reset_ms":until,"bound":token.is_some(),"run":run,"at_ms":now_ms}))?;
        // The target is in the request id: a move on for the same run is a new message, never T3's duplicate.
        let request = format!("heimdall-harness-{thread}-{request}-{}", to.instance);
        match self.send_run(port, thread, role, &to, &resume_message(role, &why, &from.instance, &to.instance, token.as_deref()), &request, Some(&run)).await {
            Ok(()) => { if let Some(p) = self.ts(thread).pending.as_mut() { p.sent = true; } }
            Err(e) => self.journal.append(&json!({"type":"harness send failed","thread":thread,"to":to,"error":e.to_string(),"at_ms":now_ms}))?,
        }
        Ok(vec![Outcome::Switched { from, to }])
    }

    /// The resume message of a move did not reach T3: sent again (with a fresh token), or the move undone after
    /// `RESENDS` tries.
    async fn resend<P: Port>(&mut self, port: &P, thread: &str, role: Role, accounts: &[AccountQuota], mut p: Pending, now_ms: u64) -> Result<Vec<Outcome>> {
        if p.resends >= RESENDS { return self.move_back(port, thread, role, accounts, p, now_ms).await; }
        // Integration review 21 Nov (F24): a quit or crash between recording the move and T3 applying it left a move
        // whose message would claim a switch that never happened: T3's own read decides, and the move is made first.
        if port.thread(thread).await?.instance != p.to.instance {
            let options = p.from_options.clone().filter(|_| is_claude(&p.from.instance) && is_claude(&p.to.instance));
            port.configure(thread, &p.to, options.as_ref()).await?;
            let until = self.state.spent.get(&p.from.instance).copied().unwrap_or(now_ms + failover::DEFAULT_SPENT_MS);
            let t = self.ts(thread);
            t.handled_run = Some(p.run.clone());
            t.last_move_until = Some(until);
            t.bound = (role == Role::Relay && !names_thread(&p.to.instance)).then(|| p.to.instance.clone());
        }
        p.resends += 1;
        let token = if role == Role::Relay && !names_thread(&p.to.instance) { Some(port.bind(thread, &p.to.instance, now_ms)?) } else { None };
        // One request id per continuation: a send whose answer was lost and is sent again is T3's duplicate, never a
        // second turn. A message with a fresh binding token is a new message (the old token no longer works).
        let named = p.request.as_deref().unwrap_or(&p.run);
        let request = match &token {
            Some(_) => format!("heimdall-harness-{thread}-{named}-{}-{}", p.to.instance, p.resends),
            None => format!("heimdall-harness-{thread}-{named}-{}", p.to.instance),
        };
        let to = p.to.clone();
        let sent = self.send_run(port, thread, role, &to, &resume_message(role, &p.why, &p.from.instance, &p.to.instance, token.as_deref()), &request, Some(&p.run)).await;
        p.sent = sent.is_ok();
        p.deadline_ms = now_ms + CHECK_MS;
        self.ts(thread).pending = Some(p);
        sent.map(|()| vec![])
    }

    /// The move failed its check: moved on to the next free target when where it came from is still spent, else back
    /// where it was; said once; that target waits for its window.
    async fn move_back<P: Port>(&mut self, port: &P, thread: &str, role: Role, accounts: &[AccountQuota], p: Pending, now_ms: u64) -> Result<Vec<Outcome>> {
        let what = match role { Role::Relay => "Heimdall's tools did not answer there", Role::Crew => "its run did not start there" };
        let who = match role { Role::Relay => "Heimdall's agent", Role::Crew => "A crewmate's thread" };
        // The relay's choice failed: back to the card without it (`RelayDown::failed`); no turn is spent anywhere.
        if self.ts(thread).down.is_some() {
            if !names_thread(&p.to.instance) { port.unbind(); }
            let t = self.ts(thread);
            t.pending = None;
            t.bound = None;
            self.move_failed(thread, &p.to.instance, what, now_ms)?;
            return Ok(vec![]);
        }
        let until = self.state.spent.get(&p.from.instance).copied().unwrap_or(now_ms + failover::DEFAULT_SPENT_MS);
        self.ts(thread).failed_check.insert(p.to.instance.clone(), until.max(now_ms + FAILED_SPENT_MS));
        if role == Role::Relay && !names_thread(&p.to.instance) {
            port.unbind();
            self.ts(thread).bound = None;
        }
        // Where it came from is still spent: straight on to the next free target, no doomed turn there first.
        if out_until(&p.from.instance, accounts, &self.state.spent, &BTreeMap::new(), now_ms).is_some() {
            if let Ok(providers) = port.providers().await {
                let failed = self.ts(thread).failed_check.clone();
                let next = targets(&p.from.instance, &providers, accounts, &self.state.spent, &failed, now_ms).into_iter()
                    .find(|i| *i != p.to.instance).and_then(|i| providers.iter().find(|x| x.instance == i).cloned());
                if let Some(next) = next {
                    let saved = self.ts(thread).clone();
                    let t = self.ts(thread);
                    t.pending = None;
                    t.last_move_until = p.prior_until;
                    let from_until = self.state.spent.get(&p.from.instance).copied().unwrap_or(now_ms + failover::DEFAULT_SPENT_MS);
                    match self.switch(port, thread, role, p.from.clone(), p.from_options.clone(), &next, p.why.clone(), p.run.clone(), from_until, now_ms).await {
                        Ok(mut o) => {
                            self.journal.append(&json!({"type":RECORD,"thread":thread,"role":role,"from":p.to,"to":next.instance,"why":what,"back":true,"on":true,"at_ms":now_ms}))?;
                            o.insert(0, Outcome::MovedBack(format!("{who} was moved to {}, but {what}, so Heimdall moved it on to {}.", name(&p.to.instance), name(&next.instance))));
                            return Ok(o);
                        }
                        Err(e) => {
                            // T3 unchanged: the same move waits to be undone on the next pass.
                            let failed = self.ts(thread).failed_check.clone();
                            *self.ts(thread) = ThreadState { failed_check: failed, ..saved };
                            return Err(e);
                        }
                    }
                }
            }
        }
        port.configure(thread, &p.from, p.from_options.as_ref()).await?;
        // Back on Codex or Grok, the relay needs a binding there again.
        let token = (role == Role::Relay && !names_thread(&p.from.instance)).then(|| port.bind(thread, &p.from.instance, now_ms).ok()).flatten();
        let message = format!("Heimdall moved this thread back to {} because {what}.{} Check what is already done on disk, then continue.",
            name(&p.from.instance), token.as_deref().map(bind_line).unwrap_or_default());
        if let Err(e) = self.send_run(port, thread, role, &p.from, &message, &format!("heimdall-harness-back-{thread}-{}-{}", p.run, p.to.instance), Some(&p.run)).await {
            self.journal.append(&json!({"type":"harness send failed","thread":thread,"to":p.from,"error":e.to_string(),"at_ms":now_ms}))?;
        }
        self.journal.append(&json!({"type":RECORD,"thread":thread,"role":role,"from":p.to,"to":p.from,"why":what,"back":true,"at_ms":now_ms}))?;
        let t = self.ts(thread);
        t.pending = None;
        // The move did not take: it does not use the window's one move, and the target is skipped until then.
        t.last_move_until = p.prior_until;
        // The run that failed stays unhandled, so the next pass moves it on to the next target, if any.
        t.handled_run = None;
        t.bound = token.map(|_| p.from.instance.clone());
        Ok(vec![Outcome::MovedBack(format!("{who} was moved to {}, but {what}, so Heimdall moved it back to {}.", name(&p.to.instance), name(&p.from.instance)))])
    }

    /// The relay on Codex or Grok: a binding whose session is gone is issued again when the relay's harness asks (at
    /// most once per binding lifetime); a contested one is issued again once, and Toby told the second time.
    /// `hush`: Heimdall T3 is quiet, so no new binding is sent into the relay yet (a taken one is still ended).
    async fn binding_care<P: Port>(&mut self, port: &P, thread: &str, view: &ThreadView, hush: bool, now_ms: u64) -> Result<Option<Vec<Outcome>>> {
        // The relay on a harness whose sessions carry no thread id: moved there by this engine (`bound`), or started
        // there by the relay itself (`emergency::start` binds it; integration review 21 Nov, F02).
        if names_thread(&view.instance) { return Ok(None); }
        // In an outage nothing is sent into the thread until a pick.
        if self.ts(thread).down.is_some() && self.ts(thread).pending.is_none() { return Ok(None); }
        let t = self.ts(thread);
        let (contests, rebind_after) = (t.contests, t.rebind_after);
        let why = match port.binding(thread, now_ms) {
            Health::Fine => return Ok(None),
            Health::Lost if rebind_after.is_some_and(|a| now_ms < a) && !port.answered_binding(thread) => return Ok(None),
            Health::Lost => "its session restarted",
            Health::Contested if contests == 0 => "another session presented this thread's binding token",
            Health::Contested => {
                port.unbind();
                let t = self.ts(thread);
                t.contests += 1;
                t.bound = None;
                self.journal.append(&json!({"type":"harness binding contested","thread":thread,"again":true,"at_ms":now_ms}))?;
                return Ok(Some(vec![Outcome::TellUser(format!("Another session took the binding token Heimdall sent its agent's thread on {} twice, so Heimdall ended the binding; its agent there has no Heimdall tools until it is moved.", name(&view.instance)))]));
            }
        };
        if hush {
            self.quiet_hold(thread, now_ms)?;
            return Ok(None);
        }
        let token = port.bind(thread, &view.instance, now_ms)?;
        let t = self.ts(thread);
        t.rebind_after = Some(now_ms + heimdall_emergency::binding::TTL_MS);
        if why != "its session restarted" { t.contests += 1; }
        self.journal.append(&json!({"type":"harness rebind","thread":thread,"why":why,"instance":view.instance,"at_ms":now_ms}))?;
        let on = Selection { instance: view.instance.clone(), model: view.model.clone() };
        self.send_run(port, thread, Role::Relay, &on, &format!("Heimdall's tools stopped answering this session ({why}).{} Then carry on.", bind_line(&token)),
            &format!("heimdall-harness-rebind-{thread}-{now_ms}"), None).await?;
        Ok(Some(vec![]))
    }

    fn ts(&mut self, thread: &str) -> &mut ThreadState { self.state.threads.entry(thread.to_owned()).or_default() }

    // ---- fix1203 net (bug notes 2026-12-03T18-42-21, 2026-12-03T13-16-21) ----
    /// The relay's open outage (`RelayDown`) of no account reason, its host now confirmed down (or the Mac's DNS cache
    /// stuck on it): it becomes the network hold. The outage ends (the controller closes its card and countdown), the
    /// account is no longer marked failed (`spent`), and the run waits for the network. Not while a move is under way.
    /// True: converted.
    fn outage_to_net_hold<P: Port>(&mut self, port: &P, thread: &str, view: &ThreadView, now_ms: u64) -> Result<bool> {
        let t = self.ts(thread);
        let Some(d) = t.down.clone() else { return Ok(false) };
        if !matches!(d.kind, crate::text::Down::Failing | crate::text::Down::Network) || d.from.instance != view.instance || t.pending.is_some() || t.asked.is_some() || asked_move(thread).is_some() { return Ok(false); }
        let agent::net::Seen::Down(since) = port.network(&view.instance, d.at_ms, now_ms) else { return Ok(false) };
        let t = self.ts(thread);
        t.down = None;
        t.seen = None;
        t.failing = None;
        t.handled_run = Some(d.run.clone());
        t.net_seen = Some((d.run.clone(), d.at_ms));
        t.net = Some(NetHold { run: d.run.clone(), since_ms: since.min(d.at_ms), seen_ms: d.at_ms, back_ms: None });
        // The failure's 30-minute mark on the account (`FAILED_SPENT_MS`), never a usage limit's.
        // ---- fix1203 review ---- nor one a sign-in, payment or start failure set: the account keeps the longest of those.
        let i = &d.from.instance;
        self.state.account_marks.retain(|_, u| *u > now_ms);
        match [self.state.limits.get(i), self.state.account_marks.get(i)].into_iter().flatten().copied().filter(|u| *u > now_ms).max() {
            Some(keep) => { self.state.spent.insert(i.clone(), keep); }
            None => { self.state.spent.remove(i); }
        }
        self.journal.append(&json!({"type":"harness outage became network hold","thread":thread,"run":d.run,"instance":d.from.instance,"since_ms":since,"at_ms":now_ms}))?;
        Ok(true)
    }
    // ---- end fix1203 net ----
    // ---- fix1203 review ----
    /// The streak of failures (`Failing`) ends with any sign its provider worked: a run that finished without failing
    /// (completed, interrupted, cancelled, rolled back), or a newer run past the streak's retry that has not failed (a
    /// success followed by a new run between two passes); and when the thread is on another instance. A retry still
    /// running ends nothing: each retry runs before it fails, so the streak could never reach its limit.
    fn failing_care(&mut self, thread: &str, view: &ThreadView, now_ms: u64) {
        let t = self.ts(thread);
        let Some(f) = t.failing.as_mut() else { return };
        let ok = !failed_run(view, now_ms);
        let finished = ok && matches!(view.state.as_str(), "completed" | "interrupted" | "cancelled" | "rolled_back");
        let past_retry = ok && view.run.is_some() && view.run != f.run && match &f.retry {
            Some(r) => view.run.as_ref() != Some(r),
            None => { f.retry = view.run.clone(); false }
        };
        let moved = f.instance.as_deref().is_some_and(|i| i != view.instance);
        if finished || past_retry || moved { t.failing = None; }
    }
    /// The relay's run `run` failed with no account reason: it joins the streak, or starts a new one when the streak is
    /// another instance's, or stale (its last failure more than `FAILING_GAP_MS` ago, or a saved state from before these
    /// fields). An open outage on the same instance keeps its streak: a failure then is that outage's newest run.
    fn failing_seen(&mut self, thread: &str, instance: &str, run: &str, now_ms: u64) {
        let t = self.ts(thread);
        let outage = t.down.as_ref().is_some_and(|d| d.from.instance == instance);
        match t.failing.as_mut() {
            Some(f) if f.run.as_deref() == Some(run) => {}
            Some(f) if outage || (f.instance.as_deref() == Some(instance) && f.last_ms.is_some_and(|l| now_ms.saturating_sub(l) <= FAILING_GAP_MS)) => {
                f.instance = Some(instance.to_owned());
                f.run = Some(run.to_owned());
                f.last_ms = Some(now_ms);
                f.retry = None;
            }
            _ => t.failing = Some(Failing { since_ms: now_ms, tries: 0, next_ms: now_ms, instance: Some(instance.to_owned()), run: Some(run.to_owned()), last_ms: Some(now_ms), retry: None }),
        }
    }
    /// A run that failed on its sign-in or could not start, looked at against the network before the account. The relay
    /// waits for it as for a drop (`network_failure`). A crewmate's run waits unjudged while the host is checked or the
    /// network is down, and is continued where it is once after a confirmed drop. True: handled here. False: the Mac is
    /// online and the host answered after the failure, so it is the account's.
    #[allow(clippy::too_many_arguments)]
    async fn offline_failure<P: Port>(&mut self, port: &P, thread: &str, role: Role, view: &ThreadView, run: &str, now_ms: u64, out: &mut Vec<Outcome>) -> Result<bool> {
        if role == Role::Relay {
            if !self.network_failure(port, thread, &view.instance, run, now_ms)? { return Ok(false); }
            if self.ts(thread).net.as_ref().is_some_and(|h| h.run == run) { self.ts(thread).failing = None; }
            return Ok(true);
        }
        let offline = port.mac_offline();
        let t = self.ts(thread);
        let seen_ms = match &t.net_seen { Some((r, at)) if r == run => *at, _ => { t.net_seen = Some((run.to_owned(), now_ms)); now_ms } };
        match port.network(&view.instance, seen_ms, now_ms) {
            agent::net::Seen::Up if !offline => {}
            agent::net::Seen::Checking if !offline => return Ok(true),
            seen => {
                let since = match seen { agent::net::Seen::Down(s) => s.min(seen_ms), _ => seen_ms };
                let t = self.ts(thread);
                if t.net.as_ref().is_none_or(|h| h.run != run) {
                    t.net = Some(NetHold { run: run.to_owned(), since_ms: since, seen_ms, back_ms: None });
                    self.journal.append(&json!({"type":"harness network down","thread":thread,"role":role,"run":run,"since_ms":since,"at_ms":now_ms}))?;
                }
                return Ok(true);
            }
        }
        let t = self.ts(thread);
        t.net_seen = None;
        let Some(h) = t.net.take().filter(|h| h.run == run) else { return Ok(false) };
        // Back after a confirmed drop: the failure was the network's.
        let on = Selection { instance: view.instance.clone(), model: view.model.clone() };
        let line = network_back_line_with(network_episode(&view.instance, h.since_ms, now_ms).as_ref(), h.since_ms, now_ms);
        self.send_run(port, thread, role, &on, &line, &format!("heimdall-harness-network-{thread}-{run}"), Some(run)).await?;
        self.ts(thread).handled_run = Some(run.to_owned());
        self.journal.append(&json!({"type":"harness network resumed","thread":thread,"role":role,"run":run,"since_ms":h.since_ms,"at_ms":now_ms}))?;
        out.push(Outcome::Retried);
        Ok(true)
    }
    // ---- end fix1203 review ----
    // ---- night1201 network (bug note 2026-11-30T16-06-00) ----
    /// The relay's run `run` failed as a network drop. True: it waits for the network (held once the host is confirmed
    /// down, or still being checked; the watcher wakes the engine when it knows). False: the host answers, so it is not
    /// the network.
    fn network_failure<P: Port>(&mut self, port: &P, thread: &str, instance: &str, run: &str, now_ms: u64) -> Result<bool> {
        let t = self.ts(thread);
        let seen_ms = match &t.net_seen { Some((r, at)) if r == run => *at, _ => { t.net_seen = Some((run.to_owned(), now_ms)); now_ms } };
        let mut seen = port.network(instance, seen_ms, now_ms);
        // ---- fix1203 review ---- the Mac itself offline: down, whatever the host's last probe said.
        if seen == agent::net::Seen::Up && port.mac_offline() { seen = agent::net::Seen::Down(seen_ms); }
        let since_ms = match seen {
            agent::net::Seen::Checking => return Ok(true),
            agent::net::Seen::Down(since) => since.min(seen_ms),
            // Review 1201 #3: the host answers. "Request timed out", "socket hang up" or "stream disconnected" read as a
            // drop, but nothing was down: no hold, so no "The network is down…" and no "The internet was down from X to
            // Y" in the thread. The run is handled as any failure, with its retry and failover.
            agent::net::Seen::Up => {
                t.net_seen = None;
                self.journal.append(&json!({"type":"harness network not the cause","thread":thread,"run":run,"at_ms":now_ms}))?;
                return Ok(false);
            }
        };
        t.handled_run = Some(run.to_owned());
        if t.net.as_ref().is_none_or(|h| h.run != run) {
            let since_ms = t.net.as_ref().map_or(since_ms, |h| h.since_ms.min(since_ms));
            t.net = Some(NetHold { run: run.to_owned(), since_ms, seen_ms, back_ms: None });
            self.journal.append(&json!({"type":"harness network down","thread":thread,"run":run,"since_ms":since_ms,"at_ms":now_ms}))?;
        }
        Ok(true)
    }
    /// The relay's wait for the network, at each step: over once the controller resumed it (`network_resumed`) or a newer
    /// run went on; `back_ms` once the host answers. Without an app to hold the words (`ask_relay` off) the engine
    /// resumes the failed run itself, once. `Some`: held, nothing else is done for the thread.
    async fn network_hold<P: Port>(&mut self, port: &P, thread: &str, role: Role, view: &ThreadView, now_ms: u64) -> Result<Option<Vec<Outcome>>> {
        let resumed = NET_RESUMED.lock().unwrap_or_else(|e| e.into_inner()).remove(thread);
        if let Some(at) = resumed {
            if let Some(h) = self.ts(thread).net.take() {
                self.journal.append(&json!({"type":"harness network resumed","thread":thread,"run":h.run,"since_ms":h.since_ms,"back_ms":h.back_ms,"at_ms":at}))?;
            }
        }
        let Some(h) = self.ts(thread).net.clone() else { return Ok(None) };
        if view.run.as_deref() != Some(h.run.as_str()) {
            // A newer run: one that did not fail ends the hold; one that failed is looked at as its own failure.
            if classify(view, now_ms).is_none() { self.ts(thread).net = None; }
            return Ok(None);
        }
        // ---- fix1203 review ---- never back while the Mac itself is offline.
        if h.back_ms.is_some() || port.mac_offline() || port.network(&view.instance, h.seen_ms, now_ms) != agent::net::Seen::Up { return Ok(Some(vec![])); }
        self.journal.append(&json!({"type":"harness network back","thread":thread,"run":h.run,"since_ms":h.since_ms,"at_ms":now_ms}))?;
        if self.ask_relay {
            if let Some(n) = self.ts(thread).net.as_mut() { n.back_ms = Some(now_ms); }
            return Ok(Some(vec![]));
        }
        let on = Selection { instance: view.instance.clone(), model: view.model.clone() };
        self.send_run(port, thread, role, &on, &network_back_line_with(network_episode(&view.instance, h.since_ms, now_ms).as_ref(), h.since_ms, now_ms), &format!("heimdall-harness-network-{thread}-{}", h.run), Some(&h.run)).await?;
        self.ts(thread).net = None;
        Ok(Some(vec![Outcome::Retried]))
    }
    // ---- end night1201 network ----
}

// ---- n1122/misc: moves asked for by name (crew_change's account; bug note 2026-11-20T09-01-25) ----

/// A move Heimdall's agent asked for (Toby, 20 Nov: the second Claude account had its weekly quota back and the crew
/// was to move to it first): `instance` is the T3 provider instance (an account such as `claudeAgent_claude_code_2`,
/// or another harness), `model` the model there (else `target_model` picks).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asked { pub instance: String, pub model: Option<String>, pub effort: Option<String>, pub at_ms: u64 }

/// Moves asked for and not made yet, by thread (the engine runs on its own thread with its state in memory, so the
/// crew hands a move over here and the engine makes it: one owner of `harness/state.json`). An entry stays until the
/// move is made or refused, so `crew_status` shows it all along; the engine's state keeps it over a restart.
static ASKED: std::sync::Mutex<BTreeMap<String, Asked>> = std::sync::Mutex::new(BTreeMap::new());
/// Asks taken back (a retired crewmate's) that the engine's kept state still holds (review 22 Nov N9).
static DROPPED: std::sync::Mutex<std::collections::BTreeSet<String>> = std::sync::Mutex::new(std::collections::BTreeSet::new());
/// Relay picks the user said to make over live work, by the ask's time. In memory only: after a restart nothing is
/// ended without a new word of his.
static FORCED: std::sync::Mutex<BTreeMap<String, u64>> = std::sync::Mutex::new(BTreeMap::new());
/// "Move anyway": the relay's ask made at `at_ms` no longer waits for live work, which is stopped.
pub fn force_move(thread: &str, at_ms: u64) { FORCED.lock().unwrap_or_else(|e| e.into_inner()).insert(thread.to_owned(), at_ms); }
fn forced(thread: &str, a: &Asked) -> bool { FORCED.lock().unwrap_or_else(|e| e.into_inner()).get(thread) == Some(&a.at_ms) }
/// An engine was opened in this process (only Heimdall T3 opens one).
static ENGINE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn asks() -> std::sync::MutexGuard<'static, BTreeMap<String, Asked>> { ASKED.lock().unwrap_or_else(|e| e.into_inner()) }
/// Asks the engine to move `thread` at its next step (a newer ask for the same thread replaces it).
pub fn ask_move(thread: &str, ask: Asked) {
    DROPPED.lock().unwrap_or_else(|e| e.into_inner()).remove(thread);
    asks().insert(thread.to_owned(), ask);
}
/// Takes back the move asked for `thread`, also the engine's kept copy, at its next step.
pub fn drop_move(thread: &str) {
    DROPPED.lock().unwrap_or_else(|e| e.into_inner()).insert(thread.to_owned());
    asks().remove(thread);
}
/// The move asked for `thread` and not made yet.
pub fn asked_move(thread: &str) -> Option<Asked> { asks().get(thread).cloned() }
/// Every thread with a move asked for and not made yet (the engine's pass steps them: a task asked to follow a dead
/// sign-in is no crewmate and no relay).
pub fn asked_threads() -> Vec<String> { asks().keys().cloned().collect() }
// ---- night1130 relay-switch (bug note 2026-11-30T07-24-00 item 3) ----
/// Moves Toby made by hand (the Agent menu moves the relay in place itself), by thread: when. A move of the engine's
/// that waits for its check and is older is superseded at the next step, never timed out later: on 30 Nov the 06:51
/// card pick's five-minute check fired at 06:56:34, after his 06:52 menu pick had already worked, said "Antigravity
/// didn't take over" and opened a third card.
static BY_HAND: std::sync::Mutex<BTreeMap<String, u64>> = std::sync::Mutex::new(BTreeMap::new());
/// Toby moved `thread` himself at `at_ms`.
pub fn moved_by_hand(thread: &str, at_ms: u64) { BY_HAND.lock().unwrap_or_else(|e| e.into_inner()).insert(thread.to_owned(), at_ms); }
// ---- end night1130 relay-switch ----

/// Bug note 2026-11-22T13-30-45: when the main Claude account's login expired, the relay moved to Claude code 2 and the
/// crewmates stayed on the dead account. Every active crewmate and every task Heimdall follows that runs on `dead` is
/// asked to move to `to` (`ask_move`, made by the engine once its turn and background work end); a crewmate without a
/// thread starts there. Returns one line per crewmate or task asked.
pub async fn evacuate(w: &crate::workers::Workers, dead: &str, to: &str, why: &str, now_ms: u64) -> Vec<String> {
    let mut moved = vec![];
    if let Some(crew) = w.crew() {
        match crew.move_off(dead, to, why, now_ms) {
            Ok(lines) => moved.extend(lines),
            Err(e) => eprintln!("harness: the crew on {dead} was not moved: {e:#}"),
        }
    }
    match w.tasks_on(dead).await {
        Ok(threads) => for thread in threads {
            if asked_move(&thread).is_some_and(|a| a.instance == to) { continue; }
            ask_move(&thread, Asked { instance: to.to_owned(), model: None, effort: None, at_ms: now_ms });
            moved.push(format!("task {thread}"));
        },
        Err(e) => eprintln!("harness: the tasks on {dead} were not moved: {e:#}"),
    }
    moved
}
/// Whether this Heimdall has an engine to make a move.
pub fn has_engine() -> bool { ENGINE.load(std::sync::atomic::Ordering::Acquire) }

impl Harness {
    /// The ask is settled; one that replaced it meanwhile stays.
    fn settle_ask(&mut self, thread: &str, a: &Asked) {
        self.ts(thread).asked = None;
        self.ts(thread).busy_told = false;
        self.ts(thread).blocked = None;
        FORCED.lock().unwrap_or_else(|e| e.into_inner()).remove(thread);
        let mut all = asks();
        if all.get(thread) == Some(a) { all.remove(thread); }
    }
    /// A move asked for by name: made in place through T3 (`Port::configure`) and journaled as a harness switch. A move
    /// restarts the thread's provider session, so it waits for the turn and any sub-agent or background command to
    /// end. The account it goes to counts as free again (the ask says so) and the thread's trouble bookkeeping starts
    /// over. A run stopped on a usage limit is resumed there; a crewmate's plain failure stays the crew's to resume
    /// (integration review 21 Nov, F05). `None`: nothing to move, the step goes on.
    async fn asked_move<P: Port>(&mut self, port: &P, thread: &str, role: Role, view: &ThreadView, a: Asked, now_ms: u64) -> Result<Option<Vec<Outcome>>> {
        let down = role == Role::Relay && self.ts(thread).down.is_some();
        if !down && view.instance == a.instance && a.effort.is_none() && a.model.as_deref().is_none_or(|m| m == view.model) {
            self.settle_ask(thread, &a);
            self.journal.append(&json!({"type":"harness asked move","thread":thread,"role":role,"to":a.instance,"ok":true,"already":true,"at_ms":now_ms}))?;
            return Ok(None);
        }
        // A run still working where a move just failed has no Heimdall tools: the next pick does not wait for it.
        let failed_there = self.ts(thread).down.as_ref().is_some_and(|d| d.failed.contains_key(&view.instance));
        let forced = down && forced(thread, &a);
        if crate::threads::ACTIVE.contains(&view.state.as_str()) && !failed_there && !forced {
            self.ts(thread).blocked = Some(if view.state == "waiting" { "its T3 thread waits for an answer" } else { "a run in its T3 thread" }.to_owned());
            return Ok(None);
        }
        // Resumed where it is: its session, and the work in it, stays.
        let in_place = down && view.instance == a.instance && is_claude(&a.instance) && a.model.as_deref().is_none_or(|m| m == view.model);
        if forced {
            // "Move anyway", his own click or words: what still runs there is stopped, as T3's Stop does.
            if let Err(e) = port.stop(thread).await { eprintln!("harness: {thread} did not stop for the move: {e:#}"); }
        } else if !in_place && self.deferred(port, thread, now_ms).await? { return Ok(Some(vec![])); }
        self.ts(thread).blocked = None;
        if role == Role::Relay && self.ts(thread).down.is_some() { return self.relay_pick(port, thread, view, a, now_ms).await.map(Some); }
        let providers = port.providers().await?;
        let refusal = match providers.iter().find(|p| p.instance == a.instance && p.enabled && !p.models.is_empty()) {
            None => Some("T3 offers no enabled provider by that id".to_owned()),
            // The relay on a harness without thread ids needs a binding, which only a failover move issues.
            Some(_) if role == Role::Relay && !is_claude(&a.instance) => Some("the relay moves only between Claude accounts by ask".to_owned()),
            Some(target) => {
                let from = Selection { instance: view.instance.clone(), model: view.model.clone() };
                let to = Selection { instance: target.instance.clone(), model: a.model.clone().unwrap_or_else(|| target_model(&from.model, target)) };
                let options = match &a.effort {
                    Some(effort) => crate::text::map_effort_option(target.model_options.get(&to.model).map(Vec::as_slice), effort)
                        .map(|opt| opt.map(|(id, value)| json!({ id: value }))),
                    None => Ok(view.options.clone().filter(|_| is_claude(&from.instance) && is_claude(&to.instance))),
                };
                match options {
                    Err(e) => Some(format!("{e:#}")),
                    Ok(options) => match port.configure(thread, &to, options.as_ref()).await {
                        // night1126 crew-switchover (bug note 2026-11-24T08-09-51): T3 refusing it for work the session
                        // still runs is a wait, as `deferred` is, never a refusal that drops the ask.
                        Err(e) if crate::workers::background_refusal(&format!("{e:#}")) => {
                            // Journaled once per ask, however many passes T3 keeps refusing.
                            if !std::mem::replace(&mut self.ts(thread).busy_told, true) {
                                self.journal.append(&json!({"type":"harness deferred","thread":thread,"work":format!("{e:#}"),"at_ms":now_ms}))?;
                            }
                            return Ok(Some(vec![]));
                        }
                        // A timed-out call may still have been applied: T3's own read decides.
                        Err(e) if !port.thread(thread).await.is_ok_and(|v| v.instance == to.instance && v.model == to.model) => Some(format!("{e:#}")),
                        _ => return self.asked_move_made(port, thread, role, view, &a, from, to, now_ms).await.map(Some),
                    },
                }
            }
        };
        let why = refusal.unwrap_or_default();
        self.settle_ask(thread, &a);
        port.asked_move_failed(thread, &a.instance, &why);
        self.journal.append(&json!({"type":"harness asked move","thread":thread,"role":role,"to":a.instance,"ok":false,"error":why,"at_ms":now_ms}))?;
        Ok(Some(vec![Outcome::TellUser(format!("Heimdall could not move thread {thread} to {}: {why}.", name(&a.instance)))]))
    }
    /// Where the user (or the countdown) sends the relay out of its outage: resumed in place on the account it is on (he
    /// signed in again), else moved as any relay move is (the binding for Codex, Grok and Antigravity, the resume
    /// message, the tool check). What fails goes back to the card (`RelayDown::failed`).
    async fn relay_pick<P: Port>(&mut self, port: &P, thread: &str, view: &ThreadView, a: Asked, now_ms: u64) -> Result<Vec<Outcome>> {
        let Some(d) = self.ts(thread).down.clone() else { return Ok(vec![]) };
        let providers = port.providers().await?;
        let Some(mut target) = providers.into_iter().find(|p| p.instance == a.instance && p.enabled && !p.models.is_empty()) else {
            self.settle_ask(thread, &a);
            self.move_failed(thread, &a.instance, "T3 offers no enabled provider by that id", now_ms)?;
            return Ok(vec![]);
        };
        // The model that passed its check, else `target_model`'s.
        if let Some(m) = a.model.as_ref().filter(|m| target.models.contains(m)) {
            target.models = vec![m.clone()];
            target.default_model = Some(m.clone());
        }
        let from = Selection { instance: view.instance.clone(), model: view.model.clone() };
        // `spent`, `limits` and `sign_in` stay: a check and one tool call do not undo what the account did.
        let t = self.ts(thread);
        t.failed_check.remove(&target.instance);
        t.seen = None;
        t.wait = None;
        t.retried_run = None;
        t.told_none_until = None;
        // ---- fix1203 review ----
        t.failing = None;
        if let Some(x) = t.down.as_mut() { x.failed.remove(&target.instance); }
        if from.instance == target.instance && is_claude(&from.instance) && target_model(&from.model, &target) == from.model {
            let request = format!("heimdall-harness-again-{thread}-{}-{}", d.run, a.at_ms);
            if let Err(e) = self.send_run(port, thread, Role::Relay, &from, "Your account works again. Check what is already done on disk, then continue.", &request, Some(&d.run)).await {
                self.settle_ask(thread, &a);
                self.move_failed(thread, &target.instance, &format!("T3 did not take the message ({})", crate::client::bounded_text(&format!("{e:#}"), 120)), now_ms)?;
                return Ok(vec![]);
            }
            self.settle_ask(thread, &a);
            self.ts(thread).down = None;
            self.journal.append(&json!({"type":"harness resume","thread":thread,"role":Role::Relay,"run":d.run,"instance":from.instance,"asked":true,"at_ms":now_ms}))?;
            return Ok(vec![Outcome::Retried]);
        }
        let until = d.until_ms.unwrap_or(now_ms + FAILED_SPENT_MS);
        // The thread's newest run: after a failed move, that move's own, which took over the input of the run before it
        // and whose failure must not count against this pick's check.
        let run = view.run.clone().unwrap_or_else(|| d.run.clone());
        let request_run = format!("{run}-{}", a.at_ms);
        match self.switch_as(port, thread, Role::Relay, from, view.options.clone(), &target, d.why.clone(), run, &request_run, until, now_ms).await {
            Ok(out) => {
                self.settle_ask(thread, &a);
                // Everyone else on that account follows, as after the engine's own move: never off one whose sign-in
                // may be fixed, never twice.
                let gone = matches!(d.kind, crate::text::Down::Quota | crate::text::Down::Ended | crate::text::Down::Billing) || (d.dead && self.still_dead(port, &d.from.instance, thread, now_ms).await);
                if gone && d.failed.is_empty() && target.instance != d.from.instance {
                    let moved = port.evacuate(&d.from.instance, &target.instance, &d.why, now_ms).await;
                    if !moved.is_empty() {
                        self.journal.append(&json!({"type":"harness follow","thread":thread,"role":Role::Relay,"from":d.from.instance,"to":target.instance,"why":d.why,"moved":moved,"at_ms":now_ms}))?;
                    }
                }
                Ok(out)
            }
            // T3 refusing it for work the session still runs is a wait, as `deferred` is.
            Err(e) if crate::workers::background_refusal(&format!("{e:#}")) => {
                self.ts(thread).blocked = Some("background work T3 would end".into());
                if !std::mem::replace(&mut self.ts(thread).busy_told, true) {
                    self.journal.append(&json!({"type":"harness deferred","thread":thread,"work":format!("{e:#}"),"at_ms":now_ms}))?;
                }
                Ok(vec![])
            }
            Err(e) => {
                self.settle_ask(thread, &a);
                self.move_failed(thread, &target.instance, &crate::client::bounded_text(&format!("{e:#}"), 160), now_ms)?;
                Ok(vec![])
            }
        }
    }
    /// A pick out of the relay's outage failed: kept for the card, and journaled.
    fn move_failed(&mut self, thread: &str, instance: &str, why: &str, now_ms: u64) -> Result<()> {
        if let Some(d) = self.ts(thread).down.as_mut() { d.failed.insert(instance.to_owned(), now_ms); }
        self.journal.append(&json!({"type":"harness pick failed","thread":thread,"to":instance,"why":why,"at_ms":now_ms}))
    }
    /// T3 took an asked move: the bookkeeping, the record and, for a run stopped on a limit, the resume.
    #[allow(clippy::too_many_arguments)]
    async fn asked_move_made<P: Port>(&mut self, port: &P, thread: &str, role: Role, view: &ThreadView, a: &Asked, from: Selection, to: Selection, now_ms: u64) -> Result<Vec<Outcome>> {
        self.settle_ask(thread, a);
        self.state.spent.remove(&to.instance);
        self.state.limits.remove(&to.instance);
        // ---- fix1203 review ----
        self.state.account_marks.remove(&to.instance);
        let (stopped, limit) = match classify(view, now_ms) {
            Some(Trouble::UsageLimit { run, .. }) => (Some(run), true),
            // Bug note 2026-11-22T13-30-45: a run stopped on a dead sign-in is resumed where it was moved, as a limit's.
            Some(Trouble::Failed { run, text }) => (Some(run), crate::text::auth_failure(&text).is_some()),
            None => (None, false),
        };
        let resumes = limit || role == Role::Relay;
        let t = self.ts(thread);
        t.pending = None;
        t.wait = None;
        t.seen = None;
        t.retried_run = None;
        t.told_none_until = None;
        // ---- fix1203 review ----
        t.failing = None;
        t.failed_check.remove(&to.instance);
        if let Some(run) = &stopped { t.handled_run = Some(run.clone()); }
        self.journal.append(&json!({"type":RECORD,"thread":thread,"role":role,"from":from,"to":to,"why":"asked by name","asked":true,"at_ms":now_ms}))?;
        if let Some(run) = stopped.filter(|_| resumes) {
            let message = format!("Heimdall moved this thread from {} to {} as asked. Check what is already done on disk (files, commits, background jobs) before you redo anything, then carry on with the brief and every steer you were given.", name(&from.instance), name(&to.instance));
            if let Err(e) = self.send_run(port, thread, role, &to, &message, &format!("heimdall-harness-asked-{thread}-{run}-{}", to.instance), Some(&run)).await {
                self.journal.append(&json!({"type":"harness send failed","thread":thread,"to":to,"error":e.to_string(),"at_ms":now_ms}))?;
            }
        }
        Ok(vec![Outcome::Switched { from, to }])
    }
}

// ---- end n1122/misc ----

// ---- the real port ----

/// T3 through Heimdall's client, the proxy's files in Heimdall's data folder, and T3 Code's app on this Mac.
/// `live_work`: what the app knows still runs in a thread (`Workers::work_a_move_kills`), wired by the app.
pub struct ClientPort<'a> {
    pub client: &'a crate::Client,
    pub data: PathBuf,
    pub app: Option<PathBuf>,
    /// The app's background-work guard (`Workers::live_work`); a thread it does not follow (the relay) is read for its
    /// sub-agents and background commands first (`Workers::scan_work`; integration review 21 Nov, F21).
    pub workers: Option<&'a crate::workers::Workers>,
    /// T3's answer within this pass (one `ClientPort` per pass): asked once, not once per thread (review 21 Nov, F25).
    reach_seen: std::sync::Mutex<Option<Reach>>,
}

impl<'a> ClientPort<'a> {
    pub fn new(client: &'a crate::Client, data: PathBuf, user_home: &Path) -> Self {
        let found = crate::install::detect(user_home, &crate::install::app_dirs(user_home));
        ClientPort { client, data, app: found.best().map(|a| a.path.clone()), workers: None, reach_seen: std::sync::Mutex::new(None) }
    }
}

/// A run's failure as T3 keeps it in the activity view, oldest first, one per line: its notices and error items (with
/// their title and id, which carries a usage limit's exact reset) and a reply that is the harness's own error
/// (`agent::emergency::harness_error_reply`: a working reply that discusses quotas is no failure). Only items of `run`
/// (or with no run): an older run's error never explains a newer failure (review 20 Nov).
pub fn failure_text(items: &[Value], run: Option<&str>) -> Option<String> {
    let lines: Vec<String> = items.iter().filter(|i| match (run, i["runId"].as_str()) { (Some(r), Some(own)) => own == r, _ => true }).filter_map(|i| {
        let text = i["text"].as_str().unwrap_or("").trim();
        let title = i["title"].as_str().unwrap_or("").trim();
        match i["type"].as_str()? {
            "system_notice" | "error" | "notice" => {
                let head = if title.is_empty() || title == text { String::new() } else { format!("{title}: ") };
                let id = i["itemId"].as_str().filter(|s| !s.is_empty()).map(|id| format!(" [{id}]")).unwrap_or_default();
                Some(format!("{head}{text}{id}"))
            }
            "assistant_message" if agent::emergency::harness_error_reply(text) => Some(text.to_owned()),
            _ => None,
        }
    }).collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// A thread's read (`t3_thread_read`, activity view) as a `ThreadView`: the instance, the latest run's model (else the
/// thread's) and state, the selection's options, and that run's failure text.
pub fn view_of(read: &Value) -> ThreadView {
    let t = &read["thread"];
    let runs = read["recentRuns"].as_array().cloned().unwrap_or_default();
    let (run, state) = crate::threads::current_run(t, &runs);
    let model = runs.iter().find(|r| r["runId"].as_str() == run.as_deref()).and_then(|r| r["model"].as_str())
        .or(t["model"].as_str()).or(t["modelSelection"]["model"].as_str()).unwrap_or_default().to_owned();
    let items = read["items"].as_array().cloned().unwrap_or_default();
    let error = failure_text(&items, run.as_deref());
    // Bug note 2026-11-29T07-16-27: Claude Code ends a turn its sign-in refused as completed, with the error as its
    // last reply, whole. Nothing else in the run counts: a notice of another tool's, or a reply that discusses one.
    let last = items.iter().rev().filter(|i| i["type"] == "assistant_message" && i["runId"].as_str().is_none_or(|r| Some(r) == run.as_deref())).find_map(|i| i["text"].as_str());
    let state = if state == "completed" && last.is_some_and(agent::emergency::own_sign_in_error) { "failed".to_owned() } else { state };
    let options = Some(t["modelSelection"]["options"].clone()).filter(|o| o.as_object().is_some_and(|o| !o.is_empty()));
    ThreadView { instance: t["providerInstanceId"].as_str().unwrap_or("claudeAgent").to_owned(), model, run, state, error, options }
}
/// A thread as `ThreadView`, by two reads: its size, then its last 20 items (with room for any appended between the
/// two reads), oldest first (review r3: `afterPosition` -1 for a short thread; without one T3 answers newest first).
pub async fn read_view(client: &crate::Client, thread: &str) -> Result<ThreadView> {
    let head = client.call("t3_thread_read", json!({"threadId":thread,"view":"activity","limit":1,"maxCharsPerItem":1,"runLimit":3})).await?;
    let after = head["thread"]["itemCount"].as_i64().map_or(-1, |n| (n - 21).max(-1));
    let mut read = client.call("t3_thread_read", json!({"threadId":thread,"view":"activity","limit":40,"maxCharsPerItem":600,"runLimit":3,"afterPosition":after})).await?;
    if read["recentRuns"].is_null() { read["recentRuns"] = head["recentRuns"].clone(); }
    Ok(view_of(&read))
}
/// `orchestrator_capabilities` as providers.
pub fn providers_of(caps: &Value) -> Vec<Provider> {
    caps["providers"].as_array().into_iter().flatten().filter_map(|p| {
        let instance = p["providerInstanceId"].as_str()?.to_owned();
        let models: Vec<&Value> = p["models"].as_array().into_iter().flatten().collect();
        let enabled = !p["constraints"].as_array().into_iter().flatten().any(|c| c.as_str().is_some_and(|c| c.to_ascii_lowercase().contains("disabled")))
            && (p["runtimeModes"].is_null() || p["runtimeModes"].as_array().is_some_and(|m| m.iter().any(|x| x == "full-access")));
        let model_options = models.iter().filter_map(|m| {
            let id = m["id"].as_str()?;
            let opts = m["options"].as_array()?;
            Some((id.to_owned(), opts.clone()))
        }).collect();
        Some(Provider {
            instance,
            enabled,
            models: models.iter().filter_map(|m| m["id"].as_str().map(str::to_owned)).collect(),
            default_model: models.iter().find(|m| m["isDefault"] == true || m["default"] == true).and_then(|m| m["id"].as_str().map(str::to_owned)),
            model_options,
        })
    }).collect()
}
/// A failed live call as `Reach`: not running or not answering is `Closed`; anything else (a refused pairing,
/// consent off, a changed protocol, a missing tool) is T3 refusing Heimdall.
pub fn reach_of(error: &str) -> Reach {
    let closed = (error.starts_with("T3_UNAVAILABLE") && !error.contains("in Setup")) || error.starts_with(crate::client::TIMEOUT);
    if closed { Reach::Closed } else { Reach::Refused(error.chars().take(200).collect()) }
}

impl Port for ClientPort<'_> {
    async fn reach(&self) -> Reach {
        if let Some(r) = self.reach_seen.lock().unwrap().clone() { return r; }
        // A live call, never the cached connection alone (review 20 Nov: a T3 that had quit still read as up).
        let r = match self.client.call_deadline("orchestrator_capabilities", json!({}), std::time::Duration::from_secs(5)).await {
            Ok(_) => Reach::Up,
            Err(e) => reach_of(&e.to_string()),
        };
        *self.reach_seen.lock().unwrap() = Some(r.clone());
        r
    }
    fn installed(&self) -> bool { self.app.is_some() }
    async fn reopen(&self) -> bool {
        let Some(app) = &self.app else { return false };
        // In the background (-g): it opens without taking focus.
        let opened = tokio::process::Command::new("/usr/bin/open").arg("-g").arg(app).status().await.is_ok_and(|s| s.success());
        if !opened { return false; }
        for _ in 0..30 {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            self.client.invalidate().await;
            if self.client.auto_connect().await.is_ok() { *self.reach_seen.lock().unwrap() = Some(Reach::Up); return true; }
        }
        false
    }
    async fn thread(&self, thread: &str) -> Result<ThreadView> { read_view(self.client, thread).await }
    async fn providers(&self) -> Result<Vec<Provider>> { Ok(providers_of(&self.client.call("orchestrator_capabilities", json!({})).await?)) }
    async fn configure(&self, thread: &str, to: &Selection, options: Option<&Value>) -> Result<()> {
        let mut selection = json!({"instanceId":to.instance,"model":to.model});
        if let Some(o) = options { selection["options"] = o.clone(); }
        // night1126 crew-switchover (bug note 2026-11-24T08-09-51): children stopped on the spent account (failed or
        // paused on its limit) are archived when T3 refuses the move for them, and the move is tried once more.
        match self.workers {
            Some(w) => { w.configure_freeing(thread, &selection).await?; }
            None => { self.client.call("t3_thread_configure", json!({"threadId":thread,"modelSelection":selection})).await?; }
        }
        // n1122/misc: a crewmate's record follows its move at once (`crew_status`'s account and model).
        if let Some(crew) = self.workers.and_then(|w| w.crew()) {
            let effort = crate::text::effort_value(options);
            if let Err(e) = crew.moved(thread, to, effort) { eprintln!("harness: {thread} moved; the crew's record did not follow: {e:#}"); }
        }
        // Review 23 Nov: so does a task's stored account (`Workers::tasks_on`, `Workers::sign_in_failed_on`).
        if let Some(w) = self.workers {
            if let Err(e) = w.set_provider(thread, &to.instance) { eprintln!("harness: {thread} moved; its stored account did not follow: {e:#}"); }
        }
        Ok(())
    }
    async fn send(&self, thread: &str, message: &str, request: &str) -> Result<Option<String>> {
        // A crewmate's thread is reached only through the crew's inbox (Toby, 14 Nov 17:13; integration review 21 Nov,
        // F05): the message is queued under its request id (a second queue of it is a no-op) and the crew pass delivers
        // and records it, reporting its result like the turn it continues.
        if let Some((w, crew)) = self.workers.and_then(|w| w.crew().map(|c| (w, c))) {
            if let Some(name) = crew.store.crewmate_of(thread)? {
                let run = w.task_row(thread)?.and_then(|r| r.0).unwrap_or_default();
                let source = crew.run_source(w, thread, &run)?;
                crew.store.queue(&name, message, &source, request, true)?;
                // Review r3 (neon S6): the crew pass delivers it now, not at the next tick.
                w.changed.notify_one();
                return Ok(None);
            }
        }
        let args = json!({"threadId":thread,"message":message,"mode":"auto","clientRequestId":request});
        // Every send tells the journal, as the agent's and the relay's do (integration review 21 Nov, F26).
        match self.client.call("t3_thread_send", args.clone()).await {
            Ok(r) => {
                crate::journal_triggers::fire("t3_thread_send", &args, &r);
                Ok(r["runId"].as_str().or(r["run"]["runId"].as_str()).map(str::to_owned))
            }
            Err(e) => {
                crate::journal_triggers::refused("t3_thread_send", &format!("{e:#}"));
                Err(e)
            }
        }
    }
    fn bind(&self, thread: &str, instance: &str, now_ms: u64) -> Result<String> {
        heimdall_emergency::binding::issue_for_relay(&self.data, thread, instance, now_ms).map_err(anyhow::Error::msg)
    }
    fn unbind(&self) { heimdall_emergency::binding::clear(&self.data) }
    fn answered_binding(&self, thread: &str) -> bool { heimdall_emergency::binding::answered_binding(&self.data, thread) }
    fn binding(&self, thread: &str, now_ms: u64) -> Health { heimdall_emergency::binding::health(&self.data, thread, now_ms) }
    fn answered(&self, thread: &str, since_ms: u64) -> Option<Client> {
        let mcp = heimdall_emergency::mcp::client_record(&self.data).and_then(|r| {
            let last = r["last_ms"].as_u64().or(r["at_ms"].as_u64())?;
            (r["thread"] == thread && last >= since_ms).then(|| (last, Client {
                name: r["name"].as_str().unwrap_or("?").into(),
                version: r["version"].as_str().unwrap_or("?").into(),
                session_ms: r["session_ms"].as_u64(),
            }))
        });
        // night1130 relay-switch: either check-in route counts; the newer call when both answered.
        let cli = heimdall_emergency::mcp::cli_record(&self.data).and_then(|r| {
            let at = r["at_ms"].as_u64()?;
            (r["thread"] == thread && at >= since_ms).then(|| (at, Client { name: heimdall_emergency::mcp::CLI_CLIENT.into(), version: "cli".into(), session_ms: Some(at) }))
        });
        match (mcp, cli) {
            (Some((m_at, m)), Some((c_at, c))) => Some(if c_at > m_at { c } else { m }),
            (m, c) => m.or(c).map(|(_, x)| x),
        }
    }
    async fn live_work(&self, thread: &str) -> Option<String> {
        let w = self.workers?;
        if let Err(e) = w.scan_work(thread).await { return Some(format!("work Heimdall could not check ({e:#})")); }
        // Heimdall's record, then T3's word (review 22 Nov S5).
        w.work_a_move_kills_now(thread).await.unwrap_or_else(|e| Some(format!("work Heimdall could not check ({e:#})")))
    }
    async fn stop(&self, thread: &str) -> Result<()> { self.client.call("t3_thread_interrupt", json!({"threadId":thread})).await.map(drop) }
    fn quiet(&self) -> bool { crate::quiet::on() }
    fn owner_hold(&self, thread:&str)->bool {
        self.workers.is_some_and(|w|w.job_hold(thread).map_or(true,|h|h.is_some()))
    }
    fn held(&self, thread: &str) -> bool {
        // An unreadable inbox counts as delivered: the check then decides as before.
        self.workers.and_then(|w| w.crew()).is_some_and(|crew| crew.store.harness_held(thread).unwrap_or(false))
    }
    async fn evacuate(&self, dead: &str, to: &str, why: &str, now_ms: u64) -> Vec<String> {
        match self.workers { Some(w) => evacuate(w, dead, to, why, now_ms).await, None => vec![] }
    }
    fn asked_move_failed(&self, thread: &str, to: &str, why: &str) {
        if let Some(crew) = self.workers.and_then(|w| w.crew()) {
            if let Err(e) = crew.move_failed(thread, to, why) { eprintln!("harness: {thread} move failure not recorded on the crew: {e:#}"); }
        }
    }
    fn sign_in_failed_elsewhere(&self, instance: &str, except: &str, since_ms: u64) -> Option<String> {
        self.workers.and_then(|w| w.sign_in_failed_on(instance, except, since_ms).ok().flatten())
    }
    fn refresh_turn(&self, thread: &str, run: &str) -> bool {
        self.workers.is_some_and(|w| w.told_refresh(thread, run).unwrap_or(false))
    }
}

#[cfg(test)]
#[path = "harness_tests.rs"]
mod tests;
