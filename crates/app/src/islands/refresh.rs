//! Report Refresh straight to the report's owner (15 Dec; V10 request 1797299792697018000: Toby's click went to the
//! relay, the busy training owner rewrote the page 27 s later, and the request stayed open about 13 minutes, until the
//! owner's turn ended and the relay heard of it).
//!
//! A viewer page whose exact canonical file has an authenticated owner binding (`bind`) sends its Refresh to that owner
//! and no one else:
//!
//! 1. The click (`clicked`, from `responses.rs`) is the existing card's request. The host records the request in its
//!    own store first (`STORE`, beside `islands-bindings.json`, never in the shared islands folder or the page), then
//!    marks the card's receipt `html-refresh:<request>` / `queued` at once: the viewer shows its native receipt.
//! 2. One dispatch task per request runs off the watcher (`spawn`): the owner is verified active (`OwnerRoute::verify`:
//!    a task Heimdall started or a crewmate's current thread, direct, unheld, unarchived), then one message goes into
//!    its thread (`OwnerRoute::send`: `t3_thread_send` through the workers, a steer into a running turn; a crewmate's
//!    through the crew layer into that very body, `Crew::deliver_exact`, which never starts, replaces or follows one).
//!    A busy owner, or one whose sub-jobs still run, is never waited on. The binding, the file and the card are read
//!    again after the verify and before every try, so a rebind or retarget stops it.
//! 3. The message carries a one-use key and three exact commands. The owner refreshes the file in place, checks it, and
//!    writes its own receipt into `responses/` (`kind: refreshReceipt`), which `receipt` checks against this request
//!    and its key and applies: `accepted`, then `done` or `failed`. Nothing waits for the owner's turn to end, and the
//!    relay is told only as context.
//!
//! Only the card's `actionReceipt` is ever written: the viewer is not reopened, reloaded, shown, focused or scrolled;
//! the owner's rewrite of the file reloads it in place as any file change does (`docs/viewer.md`).
//!
//! What the binding is: the relay's explicit `islands_view` `owner` (`bind`), accepted only for a thread the app's own
//! records hold as an active direct worker (`OwnerRoute::known`), kept by canonical path. The page's HTML, its payload,
//! file names, sibling files (`REFRESH.md`), brief or reply text and thread guesses are never read for it. A page with
//! no binding keeps the relay path (`legacy`).
//!
//! Duplicates: a click while a request is open answers that request (the reservation below, and the viewer itself); the
//! dispatch uses one operation id per request (`op`), so a retry after an uncertain error or a restart (`resume`) is
//! the same T3 operation (the workers' operation record and T3's `clientRequestId`), never a second message. Only a
//! definite refusal of a first try (nothing sent) or the owner's own `failed` ends a request as failed and permits a
//! new one; once a send may have gone, no refusal, change or restart ends it before its owner or its expiry does.
//!
//! An owner that is no longer there to take it (review of 15 Dec: not Heimdall's task or no crewmate's current body,
//! a nested worker, retired, archived crewmate, gone from T3), found before anything could have been sent, hands the
//! request to the relay once, as an unbound page's click (`to_relay`); nothing goes to another thread. A held or
//! paused owner is respected: nothing is sent and the request fails, saying so. An archived task Heimdall started is
//! reopened by the workers' own archived resend (`ArchivedTask`), tried once only: its resend goes under a key of its
//! own, so a repeat could not be recognised as the same message.
//!
//! Expiry (review of 15 Dec: an owner that never answers left the request open for good): a request with no word from
//! its owner closes after `UNCONFIRMED_S` (`HELD_S` while held behind its background work, `ACCEPTED_S` once the owner
//! accepted), as failed on the card, and the relay hears it as context (`expire`, on the host's own timer, never the
//! relay's polling). Its owner's late receipt is then stale, and nothing of it is sent again: a new click is a new
//! request.
//!
//! What T3 permits (T3 Code read 15 Dec, `ThreadManagementService.sendToThread`): a send into a running turn steers it
//! (`steer_active`), into an idle thread starts a turn at once (`start_immediately`), even while that session's
//! background agents or commands run; T3 refuses that only when the turn needs a fresh provider session or another
//! provider (the workers then hold it, `held_sends`, `Sent::Held` or a later hold). An archived thread refuses every
//! send; a run waiting on a question refuses a steer.

use super::files::{read_object, write_atomic, Root};
use super::{Class, Deliver, Delivery, Host};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The host's private record of owner bindings and direct requests, beside `islands-bindings.json`.
pub const STORE: &str = "islands-report-refresh.json";
/// The response kind the owner writes.
pub const RECEIPT_KIND: &str = "refreshReceipt";
/// Uncertain sends are tried again this many times in this session, each after `Refresh::retry`, always under the
/// same operation id; past that the request stays open (queued) and the next start resumes it.
pub const RETRIES: u32 = 2;
pub const RETRY_AFTER: Duration = Duration::from_secs(20);
/// Finished requests are kept this long (their late or repeated receipts are recognised as stale), then dropped.
pub const KEEP_FINISHED_S: f64 = 7.0 * 86_400.0;
/// How long a request waits for its owner's first word (`accepted`) after its last step (verify, send, sent).
pub const UNCONFIRMED_S: f64 = 10.0 * 60.0;
/// How long a request held behind its owner's background work waits.
pub const HELD_S: f64 = 30.0 * 60.0;
/// How long a request its owner accepted waits for `done` or `failed`.
pub const ACCEPTED_S: f64 = 30.0 * 60.0;

fn s<'a>(o: &'a Map<String, Value>, k: &str) -> &'a str { o.get(k).and_then(Value::as_str).unwrap_or("") }

/// What an owner is to the app. `ArchivedTask`: a task Heimdall started that is archived now; the workers reopen it
/// for the message (`land`/`resend_archived`), once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OwnerKind { Task, ArchivedTask, Crew(String) }

/// An owner check: active; unavailable (a definite no: no longer there to take it, so the relay takes the request);
/// refused (a definite no that must be respected: held, paused); unknown (no answer). Only `Active` sends anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Check { Active(OwnerKind), Unavailable(String), Refused(String), Unknown(String) }

/// One send's outcome. `Held`: accepted for delivery later (a message held behind the task's background work);
/// `Unavailable` and `Refused`: nothing was sent by this try (as `Check`); `Uncertain`: it may have gone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sent { Delivered(String), Held(String), Unavailable(String), Refused(String), Uncertain(String) }

/// The owner's side: T3 in the app (`Live`), a fake in tests.
#[async_trait::async_trait]
pub trait OwnerRoute: Send + Sync {
    /// From the app's own records, no call: binding time.
    fn known(&self, thread: &str) -> Check;
    /// Everything `known` checks, plus T3's word: before any send.
    async fn verify(&self, thread: &str) -> Check;
    /// One message into the owner's thread, as operation `op` (the same op is the same message). `shown` is what may
    /// be kept of it where others read (a crewmate's history): never the message's key or commands.
    async fn send(&self, thread: &str, kind: &OwnerKind, message: &str, shown: &str, op: &str) -> Sent;
}

/// One direct request as the store keeps it.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub island: String,
    pub request: String,
    pub path: String,
    pub canonical: String,
    pub title: String,
    pub owner: String,
    pub key: String,
    pub op: String,
    pub message: String,
    /// `verify` (nothing sent yet), `send` (a send started; its outcome may be unknown), `sent`, `held`; finished:
    /// `done`, `failed`, `expired`, `relay` (handed to the relay before anything was sent).
    pub phase: String,
    pub at: f64,
    /// The click's action and the page's payload: only for the relay's line, should the request go there.
    pub action: String,
    pub payload: Value,
    /// When the phase last changed, and when the owner accepted: the expiry's clock.
    pub phase_at: f64,
    pub accepted_at: Option<f64>,
    /// Sent at most once: an uncertain try is never repeated, here or after a restart (`ArchivedTask`).
    pub once: bool,
}

impl Request {
    fn to_json(&self) -> Value {
        json!({"island":self.island,"request":self.request,"path":self.path,"canonical":self.canonical,"title":self.title,
            "owner":self.owner,"key":self.key,"op":self.op,"message":self.message,"phase":self.phase,"at":self.at,
            "action":self.action,"payload":self.payload,"phaseAt":self.phase_at,"acceptedAt":self.accepted_at,"once":self.once})
    }
    fn from_json(v: &Value) -> Option<Request> {
        let o = v.as_object()?;
        let get = |k: &str| o.get(k).and_then(Value::as_str).map(str::to_owned);
        Some(Request { island: get("island")?, request: get("request")?, path: get("path")?, canonical: get("canonical")?,
            title: get("title").unwrap_or_default(), owner: get("owner")?, key: get("key")?, op: get("op")?, message: get("message")?,
            phase: get("phase")?, at: o.get("at").and_then(Value::as_f64).unwrap_or(0.0),
            action: get("action").unwrap_or_else(|| "refresh".into()), payload: o.get("payload").cloned().unwrap_or(Value::Null),
            phase_at: o.get("phaseAt").and_then(Value::as_f64).or_else(|| o.get("at").and_then(Value::as_f64)).unwrap_or(0.0),
            accepted_at: o.get("acceptedAt").and_then(Value::as_f64), once: o.get("once").and_then(Value::as_bool).unwrap_or(false) })
    }
    fn finished(&self) -> bool { finished(&self.phase) }
    /// When this request closes without its owner's word; None once finished.
    pub fn deadline(&self) -> Option<f64> {
        if self.finished() { return None }
        if let Some(at) = self.accepted_at { return Some(at + ACCEPTED_S) }
        Some(self.phase_at + if self.phase == "held" { HELD_S } else { UNCONFIRMED_S })
    }
    /// What may be kept of the message where others read: no key, no commands.
    pub fn shown(&self) -> String {
        format!("Refresh of your report '{}' ({}), request {}, from {}'s report viewer.", self.title, self.canonical, self.request, super::user())
    }
}

fn finished(phase: &str) -> bool { matches!(phase, "done" | "failed" | "expired" | "relay") }

fn deadline_of(v: &Value) -> Option<f64> {
    let phase = v["phase"].as_str()?;
    if finished(phase) { return None }
    if let Some(at) = v["acceptedAt"].as_f64() { return Some(at + ACCEPTED_S) }
    let phase_at = v["phaseAt"].as_f64().or_else(|| v["at"].as_f64()).unwrap_or(0.0);
    Some(phase_at + if phase == "held" { HELD_S } else { UNCONFIRMED_S })
}

fn request_key(island: &str, request: &str) -> String { format!("{island}:{request}") }

/// The exact file a path names: its canonical form, when it is a regular file.
pub fn canonical(path: &str) -> Option<String> {
    let p = Path::new(path);
    if !p.is_absolute() { return None }
    let c = std::fs::canonicalize(p).ok()?;
    c.is_file().then(|| c.to_string_lossy().into_owned())
}

/// The host's part: the store, and the route once the agent's T3 workers run.
pub struct Refresh {
    root: Root,
    path: Option<PathBuf>,
    state: Mutex<Value>,
    route: Mutex<Option<(Arc<dyn OwnerRoute>, tokio::runtime::Handle)>>,
    retry: Mutex<Duration>,
    /// The agent's delivery permit, from the app's tools (`live::start`); the live route asks it before each send.
    permit: Mutex<Option<Permit>>,
    /// Wakes the expiry timer (`expiry_loop`) when a request opens.
    wake: Arc<tokio::sync::Notify>,
    /// Requests currently running a `dispatch` task, keyed by `request_key`, so `resume` never starts a second one.
    inflight: Mutex<std::collections::HashSet<String>>,
}

impl Refresh {
    pub fn load(root: Root, path: Option<PathBuf>) -> Refresh {
        let state = path.as_deref().and_then(read_object).map(Value::Object)
            .unwrap_or_else(|| json!({"owners":{},"requests":{}}));
        Refresh { root, path, state: Mutex::new(state), route: Mutex::new(None), retry: Mutex::new(RETRY_AFTER), permit: Mutex::new(None),
            wake: Arc::new(tokio::sync::Notify::new()), inflight: Mutex::new(std::collections::HashSet::new()) }
    }
    pub fn set_permit(&self, p: Permit) { *self.permit.lock().unwrap_or_else(|e| e.into_inner()) = Some(p) }
    /// The live route on these workers, on the current runtime, then every request a restart left open (`resume`),
    /// and the expiry timer until `stop`. Without a permit source (no app tools: replays, labs) nothing is installed
    /// and Refresh keeps the relay path.
    pub fn start_live(h: &Arc<Host>, workers: &Arc<t3::Workers>, stop: tokio::sync::watch::Receiver<bool>) {
        let Some(permit) = h.refresh.permit.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return };
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        h.refresh.set_route(Some((Arc::new(Live::new(workers, permit)), rt.clone())));
        resume(h);
        rt.spawn(expiry_loop(Arc::downgrade(h), h.refresh.wake.clone(), stop));
    }
    /// Tests shorten the wait before an uncertain send is tried again.
    pub fn set_retry(&self, d: Duration) { *self.retry.lock().unwrap_or_else(|e| e.into_inner()) = d }
    pub fn set_route(&self, route: Option<(Arc<dyn OwnerRoute>, tokio::runtime::Handle)>) {
        *self.route.lock().unwrap_or_else(|e| e.into_inner()) = route;
    }
    fn route(&self) -> Option<(Arc<dyn OwnerRoute>, tokio::runtime::Handle)> {
        self.route.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn save(&self, state: &Value) -> Result<()> {
        match &self.path { Some(p) => write_atomic(p, state), None => Ok(()) }
    }
    /// Read-modify-write of the store, saved before the lock is released.
    fn change<T>(&self, f: impl FnOnce(&mut Value) -> T) -> Result<T> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = st.clone();
        let out = f(&mut next);
        if next != *st {
            self.save(&next)?;
            *st = next;
        }
        Ok(out)
    }
    /// The bound owner of this exact canonical file.
    pub fn owner_of(&self, canonical: &str) -> Option<String> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())["owners"][canonical]["thread"].as_str().map(str::to_owned)
    }
    pub fn request(&self, island: &str, request: &str) -> Option<Request> {
        Request::from_json(&self.state.lock().unwrap_or_else(|e| e.into_inner())["requests"][request_key(island, request)])
    }
    fn requests(&self) -> Vec<Request> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st["requests"].as_object().into_iter().flatten().filter_map(|(_, v)| Request::from_json(v)).collect()
    }
    /// Moves a request on, never out of a finished phase. Returns whether it changed.
    fn set_phase(&self, island: &str, request: &str, phase: &str) -> bool {
        self.advance(island, request, &[], phase, |_| {})
    }
    /// Moves a request from one of `from` (any unfinished phase when empty) to `to`, applying `also` to its record in
    /// the same write, atomically with every other change. Returns whether it moved.
    fn advance(&self, island: &str, request: &str, from: &[&str], to: &str, also: impl FnOnce(&mut Value)) -> bool {
        let now = super::tools::now_s();
        self.change(|st| {
            let Some(r) = st["requests"].get_mut(request_key(island, request)) else { return false };
            let at = r["phase"].as_str().unwrap_or("");
            if finished(at) || at == to || !(from.is_empty() || from.iter().any(|f| *f == at)) { return false }
            r["phase"] = json!(to);
            r["phaseAt"] = json!(now);
            also(r);
            true
        }).unwrap_or_else(|e| { eprintln!("islands: refresh record not saved: {e:#}"); false })
    }
    /// The earliest deadline of the open requests (`expire`).
    fn next_deadline(&self) -> Option<f64> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st["requests"].as_object()?.values().filter_map(deadline_of).min_by(f64::total_cmp)
    }
}

/// The relay's line for a click the old way: unchanged since 13 Dec.
fn legacy_line(title: &str, action: &str, path: &str, request: &str, payload: &Value) -> String {
    let who = super::user_cap();
    let detail = if payload.is_null() { String::new() } else { format!(": {}", one_line(&shown(payload), 300)) };
    format!("{who} requested Refresh (action {action}) in the report '{title}' at {path}{detail}. For request {request}, use islands_view with path, request and status accepted, then done only on verification or failed only on definite failure. Never retry an uncertain effect.")
}

fn shown(v: &Value) -> String { match v { Value::String(s) => s.clone(), Value::Null => String::new(), other => other.to_string() } }

fn one_line(t: &str, n: usize) -> String {
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() <= n { t } else { t.chars().take(n - 1).collect::<String>() + "\u{2026}" }
}

/// A Refresh click from a viewer (`responses.rs`). Reserves the card's receipt for this request (never over one still
/// open, never for an older request), then either dispatches it to the bound owner or gives the relay its line.
pub fn clicked(h: &Host, island: &str, title: &str, action: &str, envelope: &Map<String, Value>) -> Option<(Class, String)> {
    let path = s(envelope, "path");
    let request = s(envelope, "request");
    let serial = request.parse::<u128>().ok()?;
    if path.is_empty() || serial == 0 || !request.bytes().all(|b| b.is_ascii_digit()) || request.len() > 40 { return None }
    let payload = envelope.get("payload")?;
    let reservable = |card: &Map<String, Value>| {
        if s(card, "path") != path { return false }
        match card.get("actionReceipt") {
            None => true,
            Some(old) => matches!(old["status"].as_str(), Some("failed" | "done"))
                && !old["request"].as_str().and_then(|v| v.parse::<u128>().ok()).is_some_and(|n| n >= serial),
        }
    };
    let direct = direct_owner(h, island, path);
    let Some((owner, canon, card)) = direct else {
        // Reserve before dispatch, including across restart. A queued or accepted action has an unknown outcome and
        // must never be retried.
        let mut reserved = false;
        h.root.patch(island, |card| {
            if !reservable(card) { return }
            card.insert("actionReceipt".into(), json!({"action":format!("html-pending:{request}"),"request":request,"status":"queued"}));
            reserved = true;
        }).ok()?;
        if !reserved { return None }
        return Some((Class::Answer, legacy_line(title, action, path, request, payload)));
    };
    if !reservable(&card) { return None }
    // The request is on record before the card says queued: a crash between the two leaves an unused record, never a
    // receipt nothing will finish.
    let key = uuid::Uuid::new_v4().simple().to_string();
    let op = format!("report-refresh:{island}:{request}");
    let now = super::tools::now_s();
    let r = Request {
        island: island.to_owned(), request: request.to_owned(), path: path.to_owned(), canonical: canon.clone(), title: title.to_owned(),
        owner: owner.clone(), message: message(&h.root, island, request, title, &canon, &key), key, op, phase: "verify".into(),
        at: now, action: action.to_owned(), payload: payload.clone(), phase_at: now, accepted_at: None, once: false,
    };
    let rk = request_key(island, request);
    let recorded = h.refresh.change(|st| {
        let Some(reqs) = st["requests"].as_object_mut() else { return false };
        if reqs.contains_key(&rk) { return false }
        reqs.retain(|_, v| !(finished(v["phase"].as_str().unwrap_or("")) && v["at"].as_f64().unwrap_or(0.0) < now - KEEP_FINISHED_S));
        reqs.insert(rk.clone(), r.to_json());
        true
    });
    match recorded {
        Ok(true) => {}
        Ok(false) => return None,
        Err(e) => {
            eprintln!("islands: refresh request {request} not recorded, so not sent: {e:#}");
            return None;
        }
    }
    let mut reserved = false;
    let _ = h.root.patch(island, |card| {
        if !reservable(card) { return }
        card.insert("actionReceipt".into(), json!({"action":format!("html-refresh:{request}"),"request":request,"status":"queued"}));
        reserved = true;
    });
    if !reserved {
        let _ = h.refresh.change(|st| { st["requests"].as_object_mut().map(|m| m.remove(&rk)); });
        return None;
    }
    let deliver = h.deliver.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if !spawn(&h.refresh, deliver.clone(), r.clone()) {
        finish(&h.refresh, deliver.as_ref(), &r, "failed", "Heimdall's T3 workers stopped before it could be sent");
        return None;
    }
    h.refresh.wake.notify_one();
    Some((Class::Context, format!("{} requested Refresh in the report '{title}' at {canon}. It went straight to the report's owner {owner} as request {request}; the owner completes it. Nothing for you to do.", super::user_cap())))
}

/// The owner bound to the island's exact file, when the card is that file's viewer and the route runs.
fn direct_owner(h: &Host, island: &str, path: &str) -> Option<(String, String, Map<String, Value>)> {
    h.refresh.route()?;
    let card = h.root.read(island)?;
    if s(&card, "path") != path { return None }
    let canon = canonical(path)?;
    Some((h.refresh.owner_of(&canon)?, canon, card))
}

/// The message into the owner's thread. The page's payload is never in it: only the app's own facts.
pub fn message(root: &Root, island: &str, request: &str, title: &str, canon: &str, key: &str) -> String {
    let user = super::user();
    let cmd = |status: &str| receipt_command(root, island, request, key, status);
    format!(
        "Refresh request {request} from {user}'s report viewer, for your report '{title}':\n{canon}\n\n\
         1. Run this now, once: {}\n\
         2. Refresh that exact file in place: the same path, never a copy, a new file or a new viewer. The open viewer reloads itself and keeps its place.\n\
         3. Keep your current work running: do not stop, restart or wait on your own jobs for this.\n\
         4. Check the refreshed file yourself, then run once: {}\n\
         If you cannot refresh it (it is not your report, or the refresh failed), run once instead: {}\n\
         and say why in your reply. This request is yours alone: do not pass it to Heimdall or start another task for it.",
        cmd("accepted"), cmd("done"), cmd("failed"))
}

fn quote(p: &str) -> String { format!("'{}'", p.replace('\'', "'\\''")) }

/// One shell line that writes the owner's receipt into `responses/` atomically (a hidden temp name the watcher
/// skips, then a rename). The file's name sorts accepted, done, failed within one stamp.
pub fn receipt_command(root: &Root, island: &str, request: &str, key: &str, status: &str) -> String {
    let body = json!({"kind": RECEIPT_KIND, "island": island, "request": request, "key": key, "status": status}).to_string();
    let ms = (super::tools::now_s() * 1000.0) as u64;
    let dir = root.responses();
    let name = format!("refresh-{}-{}-{ms}-0-{status}.json", super::files::safe_id(island), super::files::safe_id(request));
    format!("d={}; mkdir -p \"$d\" && printf '%s' {} > \"$d/.{name}.tmp\" && mv \"$d/.{name}.tmp\" \"$d/{name}\"",
        quote(&dir.to_string_lossy()), quote(&body))
}

struct InflightGuard {
    refresh: Arc<Refresh>,
    key: String,
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.refresh.inflight.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.key);
    }
}

/// Starts the request's dispatch on the route's runtime. False when no route runs; at most one dispatch per request.
fn spawn(refresh: &Arc<Refresh>, deliver: Option<Deliver>, r: Request) -> bool {
    let Some((route, rt)) = refresh.route() else { return false };
    let key = request_key(&r.island, &r.request);
    if !refresh.inflight.lock().unwrap_or_else(|e| e.into_inner()).insert(key.clone()) { return true }
    let me = refresh.clone();
    // Built before the spawn and moved in: a task dropped unpolled (its runtime shutting down) still clears the mark,
    // so a later `resume` is not blocked for good.
    let guard = InflightGuard { refresh: me.clone(), key };
    rt.spawn(async move {
        let _guard = guard;
        dispatch(&me, route.as_ref(), deliver.as_ref(), &r).await
    });
    true
}

/// The card still waits on this request.
fn open(root: &Root, r: &Request) -> bool {
    root.read(&r.island).is_some_and(|card| {
        s(&card, "path") == r.path && card.get("actionReceipt").is_some_and(|a| a["request"] == r.request.as_str()
            && a["action"] == format!("html-refresh:{}", r.request) && matches!(a["status"].as_str(), Some("queued" | "accepted")))
    })
}

/// Why the request may no longer go, read fresh before every send: the card moved on, the file is no longer the one
/// the request named, or the binding names another owner (rebound, or removed) since the click.
fn changed(refresh: &Refresh, r: &Request) -> Option<&'static str> {
    if !open(&refresh.root, r) { return Some("its viewer no longer waits on it") }
    if canonical(&r.path).as_deref() != Some(r.canonical.as_str()) { return Some("its file is no longer at its path") }
    if refresh.owner_of(&r.canonical).as_deref() != Some(r.owner.as_str()) { return Some("its owner was changed") }
    None
}

/// The request's phase now; `send` while this dispatch's send is the latest word.
fn phase(refresh: &Refresh, r: &Request) -> String {
    refresh.request(&r.island, &r.request).map(|x| x.phase).unwrap_or_default()
}

/// Verify, then one send under the request's operation id (tried again only under that id). The binding, file and
/// card are read again after the verify and before every try: a rebind, a retarget or a newer request stops it.
///
/// Until a send may have gone (`verify`, or a first try T3 definitely refused), a stop ends the request: failed, or to
/// the relay for an owner no longer there. After (a resumed `send`, any uncertain try), nothing ends it but its owner
/// or its expiry: a second request must never be possible while the first may still be read.
async fn dispatch(refresh: &Refresh, route: &dyn OwnerRoute, deliver: Option<&Deliver>, r: &Request) {
    // A send of an earlier session may have gone.
    let resumed = r.phase == "send";
    let left_open = |why: &str| eprintln!("islands: refresh request {} to {} left open until its owner answers or it expires: {why}", r.request, r.owner);
    if let Some(why) = changed(refresh, r) {
        if resumed { return left_open(why) }
        finish(refresh, deliver, r, "failed", &format!("not sent: {why}"));
        return;
    }
    let kind = match route.verify(&r.owner).await {
        Check::Active(k) => k,
        Check::Unavailable(why) | Check::Refused(why) | Check::Unknown(why) if resumed => return left_open(&format!("its owner {why}")),
        Check::Unavailable(why) => return to_relay(refresh, deliver, r, &["verify"], &why),
        Check::Refused(why) | Check::Unknown(why) => {
            finish(refresh, deliver, r, "failed", &format!("not sent: its owner {} {why}", r.owner));
            return;
        }
    };
    if let Some(why) = changed(refresh, r) {
        if resumed { return left_open(why) }
        finish(refresh, deliver, r, "failed", &format!("not sent: {why}"));
        return;
    }
    // A send that must go at most once is never repeated by a restart; nor is one whose owner was archived since: T3
    // refuses any send into an archived thread, the earlier one too, so the workers' reopening resend (under a key of
    // its own) could not be recognised as the same message.
    if resumed && (r.once || kind == OwnerKind::ArchivedTask) { return left_open("its one send may have gone") }
    let once = r.once || kind == OwnerKind::ArchivedTask;
    // Before the send, in one write: after this, a restart re-sends under the same op (or, once, never) and never
    // starts over. Nothing goes when the request moved on meanwhile (its owner answered, it expired).
    if !refresh.advance(&r.island, &r.request, &["verify", "send"], "send", |rec| { rec["once"] = json!(once) }) && !resumed { return }
    if phase(refresh, r) != "send" { return }
    let mut tries = 0;
    loop {
        let sent = route.send(&r.owner, &kind, &r.message, &r.shown(), &r.op).await;
        // The owner's own receipt came first (accepted, done or failed), or the request expired: whatever this send
        // says, that stands.
        if phase(refresh, r) != "send" { return }
        // Only a first try of a request nothing was sent for is known to have sent nothing.
        let definite = tries == 0 && !resumed;
        match sent {
            Sent::Delivered(_) => { refresh.advance(&r.island, &r.request, &["send"], "sent", |_| {}); return }
            Sent::Held(line) => {
                let now = super::tools::now_s();
                let key = request_key(&r.island, &r.request);
                let mut st = refresh.state.lock().unwrap_or_else(|e| e.into_inner());
                let mut next = st.clone();
                if let Some(rec) = next["requests"].get_mut(&key) {
                    if rec["phase"].as_str() == Some("send") {
                        rec["phase"] = json!("held");
                        rec["phaseAt"] = json!(now);
                        tell(deliver, &format!("The Refresh of '{}' for its owner {} waits: {}", r.title, r.owner, one_line(&line, 300)));
                        if let Err(e) = refresh.save(&next) {
                            eprintln!("islands: refresh record not saved: {e:#}");
                        } else {
                            *st = next;
                        }
                    }
                }
                return;
            }
            Sent::Unavailable(why) if definite => return to_relay(refresh, deliver, r, &["send"], &why),
            Sent::Refused(why) if definite => { finish(refresh, deliver, r, "failed", &format!("not sent: {why}")); return }
            Sent::Unavailable(why) | Sent::Refused(why) => return left_open(&format!("a repeat was refused ({why}), but an earlier try may have gone")),
            Sent::Uncertain(why) => {
                tries += 1;
                let again = !once && tries <= RETRIES;
                eprintln!("islands: refresh {} to {} uncertain ({why}); {}", r.request, r.owner,
                    if again { "tried again under the same operation" } else if once { "sent at most once: left open" } else { "left open, resumed on the next start" });
                if !again { return }
                let wait = *refresh.retry.lock().unwrap_or_else(|e| e.into_inner());
                tokio::time::sleep(wait).await;
                // A retry of a send that may have gone stops quietly (never failed: the first may still land) when the
                // owner answered, the card moved on, or the binding or file changed meanwhile.
                if phase(refresh, r) != "send" || changed(refresh, r).is_some() { return }
                // Nor when the owner is no longer as it was (archived since: see above; held, paused, gone).
                match route.verify(&r.owner).await {
                    Check::Active(k) if k == kind => {}
                    _ => return left_open("its owner changed before the repeat"),
                }
                if phase(refresh, r) != "send" || changed(refresh, r).is_some() { return }
            }
        }
    }
}

/// The owner is no longer there to take the request, and nothing was sent (`from` is the phase that proves it): the
/// relay gets the line an unbound page's click gets, once, and acknowledges it with `islands_view` as any. The
/// request is never sent to another thread here.
fn to_relay(refresh: &Refresh, deliver: Option<&Deliver>, r: &Request, from: &[&str], why: &str) {
    let now = super::tools::now_s();
    let key = request_key(&r.island, &r.request);
    let mut st = refresh.state.lock().unwrap_or_else(|e| e.into_inner());
    let mut next = st.clone();
    let Some(rec) = next["requests"].get_mut(&key) else { return };
    let at = rec["phase"].as_str().unwrap_or("");
    if finished(at) || at == "relay" || !(from.is_empty() || from.iter().any(|f| *f == at)) { return }
    rec["phase"] = json!("relay");
    rec["phaseAt"] = json!(now);
    if open(&refresh.root, r) {
        let line = format!("{} Its bound owner {} {why}, so nothing was sent to it.", legacy_line(&r.title, &r.action, &r.path, &r.request, &r.payload), r.owner);
        let delivery = deliver.map_or(Delivery::Unsent, |d| d(Class::Answer, &line));
        if matches!(delivery, Delivery::Unsent) {
            if let Err(e) = refresh.root.patch(&r.island, |card| {
                if s(card, "path") != r.path { return }
                let Some(a) = card.get_mut("actionReceipt") else { return };
                if a["request"] == r.request.as_str() && a["action"] == format!("html-refresh:{}", r.request) && a["status"] == "queued" {
                    a["status"] = json!("failed");
                }
            }) { eprintln!("islands: refresh receipt {} not written: {e:#}", r.request) }
        }
    }
    if let Err(e) = refresh.save(&next) {
        eprintln!("islands: refresh record not saved: {e:#}");
        return;
    }
    *st = next;
}

fn tell(deliver: Option<&Deliver>, line: &str) {
    if let Some(d) = deliver { let _ = d(Class::Context, line); }
}

/// Ends a request (`outcome`: `done` or `failed`): serialized under the store lock so a racing receipt, expiry or
/// dispatch ends it only once, and the card's receipt + relay context are committed BEFORE the finished phase becomes
/// visible in the store (no observer seeing `phase == "failed"|"done"` can read a stale `"queued"` card, and a crash
/// never leaves a stranded `"queued"` card behind a finished store record). Returns whether this call ended it.
fn finish(refresh: &Refresh, deliver: Option<&Deliver>, r: &Request, outcome: &str, why: &str) -> bool {
    let now = super::tools::now_s();
    let status = if outcome == "done" { "done" } else { "failed" };
    let key = request_key(&r.island, &r.request);
    let mut st = refresh.state.lock().unwrap_or_else(|e| e.into_inner());
    let mut next = st.clone();
    let Some(rec) = next["requests"].get_mut(&key) else { return false };
    let at = rec["phase"].as_str().unwrap_or("");
    if finished(at) || at == outcome { return false }
    rec["phase"] = json!(outcome);
    rec["phaseAt"] = json!(now);
    let mut applied = false;
    if let Err(e) = refresh.root.patch(&r.island, |card| {
        if s(card, "path") != r.path { return }
        let Some(a) = card.get_mut("actionReceipt") else { return };
        if a["request"] != r.request.as_str() || a["action"] != format!("html-refresh:{}", r.request) { return }
        if !matches!(a["status"].as_str(), Some("queued" | "accepted")) { return }
        a["status"] = json!(status);
        applied = true;
    }) { eprintln!("islands: refresh receipt {} not written: {e:#}", r.request) }
    if applied {
        let what = if outcome == "done" { "is done".to_owned() } else { format!("failed ({why})") };
        tell(deliver, &format!("{}'s Refresh of the report '{}' ({}) {what}; request {}, owner {}.", super::user_cap(), r.title, r.canonical, r.request, r.owner));
    }
    if let Err(e) = refresh.save(&next) {
        eprintln!("islands: refresh record not saved: {e:#}");
        return false;
    }
    *st = next;
    true
}

/// Closes every open request whose deadline (`Request::deadline`) is past at `now`: failed on the card, `expired` on
/// record, the relay told as context. Its owner's late receipts are stale from then on, and nothing is sent again.
pub fn expire(h: &Host, now: f64) {
    let deliver = h.deliver.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let due_keys: Vec<String> = {
        let st = h.refresh.state.lock().unwrap_or_else(|e| e.into_inner());
        st["requests"].as_object().into_iter().flatten()
            .filter_map(|(k, v)| deadline_of(v).filter(|&d| d <= now).map(|_| k.clone()))
            .collect()
    };
    for key in due_keys {
        let mut st = h.refresh.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = st.clone();
        let Some(rec) = next["requests"].get_mut(&key) else { continue };
        let Some(cur) = Request::from_json(rec) else { continue };
        if cur.deadline().is_none_or(|d| d > now) { continue }
        rec["phase"] = json!("expired");
        rec["phaseAt"] = json!(now);
        let waited = |s: f64| format!("{} min", (s / 60.0).round());
        let why = match (cur.accepted_at.is_some(), cur.phase.as_str()) {
            (true, _) => format!("its owner {} accepted it but said nothing more within {}", cur.owner, waited(ACCEPTED_S)),
            (false, "held") => format!("its message waited behind {}'s background work for {}", cur.owner, waited(HELD_S)),
            (false, "sent") => format!("its owner {} did not take it up within {}", cur.owner, waited(UNCONFIRMED_S)),
            _ => format!("whether it reached its owner {} stayed unknown for {}", cur.owner, waited(UNCONFIRMED_S)),
        };
        eprintln!("islands: refresh request {} to {} expired: {why}", cur.request, cur.owner);
        finish_card(&h.refresh, deliver.as_ref(), &cur, &format!("{why}; a late answer from it is ignored, and a new click sends a new request"));
        if let Err(e) = h.refresh.save(&next) {
            eprintln!("islands: refresh record not saved: {e:#}");
            continue;
        }
        *st = next;
    }
}

/// The card and relay part of an expiry (its record already moved): the card fails while it waits on this request.
fn finish_card(refresh: &Refresh, deliver: Option<&Deliver>, r: &Request, why: &str) {
    let mut applied = false;
    if let Err(e) = refresh.root.patch(&r.island, |card| {
        if s(card, "path") != r.path { return }
        let Some(a) = card.get_mut("actionReceipt") else { return };
        if a["request"] != r.request.as_str() || a["action"] != format!("html-refresh:{}", r.request) { return }
        if !matches!(a["status"].as_str(), Some("queued" | "accepted")) { return }
        a["status"] = json!("failed");
        applied = true;
    }) { eprintln!("islands: refresh receipt {} not written: {e:#}", r.request) }
    if applied {
        tell(deliver, &format!("{}'s Refresh of the report '{}' ({}) expired ({why}); request {}, owner {}.", super::user_cap(), r.title, r.canonical, r.request, r.owner));
    }
}

/// The host's expiry timer: sleeps until the next deadline (or a new request), never polls the relay or T3.
async fn expiry_loop(host: std::sync::Weak<Host>, wake: Arc<tokio::sync::Notify>, mut stop: tokio::sync::watch::Receiver<bool>) {
    loop {
        let wait = {
            let Some(h) = host.upgrade() else { return };
            let now = super::tools::now_s();
            expire(&h, now);
            h.refresh.next_deadline().map_or(Duration::from_secs(3600), |d| Duration::from_secs_f64((d - now).clamp(1.0, 3600.0)))
        };
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = wake.notified() => {}
            _ = stop.changed() => return,
        }
        if *stop.borrow() { return }
    }
}

/// The owner's receipt from `responses/`. Anything not matching an open request of this card and its key is stale:
/// ignored and logged, never applied.
pub fn receipt(h: &Host, resp: &Map<String, Value>) -> Option<(Class, String)> {
    let (island, request, key, status) = (s(resp, "island"), s(resp, "request"), s(resp, "key"), s(resp, "status"));
    let stale = |why: &str| { eprintln!("islands: refresh receipt {status:?} for {island:?} request {request:?} ignored: {why}"); None };
    if !matches!(status, "accepted" | "done" | "failed") { return stale("unknown status") }
    let Some(r) = h.refresh.request(island, request) else { return stale("no such direct request") };
    if key.is_empty() || key != r.key { return stale("wrong key") }
    if r.finished() { return stale("already finished") }
    if !open(&h.root, &r) { return stale("the card no longer waits on it") }
    let deliver = h.deliver.lock().unwrap_or_else(|e| e.into_inner()).clone();
    match status {
        "accepted" => {
            // Serialized under the store lock: patch the card before publishing `acceptedAt` in the store.
            let now = super::tools::now_s();
            let rk = request_key(island, request);
            let mut st = h.refresh.state.lock().unwrap_or_else(|e| e.into_inner());
            let mut next = st.clone();
            let Some(rec) = next["requests"].get_mut(&rk) else { return stale("no such direct request") };
            let at = rec["phase"].as_str().unwrap_or("").to_owned();
            if finished(&at) || rec["acceptedAt"].is_number() { return stale("already accepted or finished") }
            rec["acceptedAt"] = json!(now);
            if matches!(at.as_str(), "verify" | "send") {
                rec["phase"] = json!("sent");
                rec["phaseAt"] = json!(now);
            }
            let _ = h.root.patch(island, |card| {
                if s(card, "path") != r.path { return }
                if let Some(a) = card.get_mut("actionReceipt") {
                    if a["request"] == request && a["action"] == format!("html-refresh:{request}") && a["status"] == "queued" {
                        a["status"] = json!("accepted");
                    }
                }
            });
            if let Err(e) = h.refresh.save(&next) {
                eprintln!("islands: refresh record not saved: {e:#}");
            } else {
                *st = next;
            }
        }
        "done" => {
            // The owner checked its page; the host checks it is still the exact file the request named.
            if canonical(&r.path).as_deref() != Some(r.canonical.as_str()) {
                finish(&h.refresh, deliver.as_ref(), &r, "failed", "the owner said done, but the file is no longer at its path");
            } else {
                finish(&h.refresh, deliver.as_ref(), &r, "done", "");
            }
        }
        _ => { finish(&h.refresh, deliver.as_ref(), &r, "failed", "its owner could not refresh it"); }
    }
    None
}

/// A relay acknowledgement (`islands_view` request and status) of a request that went straight to its owner: refused,
/// since only the owner completes it. Matches both the recorded path and its canonical path (symlink safe).
pub fn relay_ack_refused(h: &Host, path: &str, request: &str) -> Option<String> {
    // One handed to the relay (`to_relay`) is the relay's to acknowledge.
    let canon = canonical(path);
    let st = h.refresh.state.lock().unwrap_or_else(|e| e.into_inner());
    st["requests"].as_object()?.values()
        .find(|r| r["request"] == request
            && r["phase"] != "relay"
            && (r["path"] == path || canon.as_deref().is_some_and(|c| r["canonical"] == c)))
        .and_then(|r| r["owner"].as_str())
        .map(|owner| format!("Request {request} went straight to its owner {owner}; only the owner completes it. Nothing to do here."))
}

/// `islands_view` with `owner`: binds this exact file's Refresh to that thread. Never opens, reloads, shows or
/// focuses anything: the card is not written. An empty owner removes the binding.
pub fn bind(h: &Host, a: &Value) -> Result<String> {
    let path = a["path"].as_str().context("path: required")?;
    ensure!(a.get("status").is_none() && a.get("request").is_none() && a.get("actions").is_none() && a.get("title").is_none(),
        "owner binds only: call islands_view without owner to open the file, or with request and status to acknowledge");
    let thread = a["owner"].as_str().context("owner: a thread id")?.trim();
    let canon = canonical(path).with_context(|| format!("no file at {path}"))?;
    if thread.is_empty() {
        h.refresh.change(|st| { st["owners"].as_object_mut().map(|m| m.remove(&canon)); })?;
        return Ok(format!("Refresh of {canon} goes to Heimdall again (no owner)."));
    }
    ensure!(thread.len() <= 200 && !thread.chars().any(char::is_whitespace), "owner: a thread id");
    let (route, _) = h.refresh.route().context("T3 workers are not running; bind the owner once they are")?;
    match route.known(thread) {
        Check::Active(_) => {}
        Check::Refused(why) | Check::Unavailable(why) => anyhow::bail!("owner {thread} not bound: {why}"),
        Check::Unknown(why) => anyhow::bail!("owner {thread} not bound yet: {why}; try again shortly"),
    }
    let at = super::tools::now_s();
    h.refresh.change(|st| {
        if st["owners"][canon.as_str()]["thread"].as_str() == Some(thread) { return }
        st["owners"][canon.as_str()] = json!({"thread": thread, "at": at, "by": "islands_view"});
    })?;
    Ok(format!("Refresh of {canon} now goes straight to its owner {thread}. Nothing was opened or reloaded."))
}

/// At the route's start: requests past their deadline expire (`expire`); every other request whose send may not have
/// happened, or whose outcome is unknown, goes again under its own operation id (`verify` starts over: nothing was
/// sent; `send` repeats the same op), except one sent at most once (`Request::once`), which waits for its owner or
/// its expiry. `sent`, `held` and accepted requests wait for their owner: nothing is sent for them again.
pub fn resume(h: &Host) {
    expire(h, super::tools::now_s());
    let deliver = h.deliver.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for r in h.refresh.requests() {
        if r.finished() { continue }
        // The card ended first (`finish` writes it before the record) or moved on: the record takes the card's end,
        // whatever unfinished phase a crash left it in (`sent` and `held` too), so it never waits for an expiry.
        if !open(&h.root, &r) {
            let phase = h.root.read(&r.island)
                .filter(|c| s(c, "path") == r.path)
                .and_then(|c| c.get("actionReceipt").cloned())
                .filter(|a| a["request"] == r.request.as_str() && a["action"] == format!("html-refresh:{}", r.request))
                .and_then(|a| a["status"].as_str().map(str::to_owned))
                .filter(|st| matches!(st.as_str(), "done" | "failed"))
                .unwrap_or_else(|| "failed".into());
            h.refresh.set_phase(&r.island, &r.request, &phase);
            continue;
        }
        if !matches!(r.phase.as_str(), "verify" | "send") { continue }
        if r.phase == "send" && r.once {
            eprintln!("islands: refresh request {} to {} not sent again after a restart: it goes at most once", r.request, r.owner);
            continue;
        }
        eprintln!("islands: refresh request {} to {} resumed after a restart", r.request, r.owner);
        spawn(&h.refresh, deliver.clone(), r);
    }
    h.refresh.wake.notify_one();
}

// ---- the live route: the agent's own T3 workers ----

pub type Permit = Arc<dyn Fn() -> Result<agent::delivery::DeliveryPermit> + Send + Sync>;

pub struct Live {
    workers: std::sync::Weak<t3::Workers>,
    permit: Permit,
}

impl Live {
    pub fn new(workers: &Arc<t3::Workers>, permit: Permit) -> Live { Live { workers: Arc::downgrade(workers), permit } }
    fn kind(w: &t3::Workers, thread: &str) -> Check {
        match w.crew_record(thread) {
            Ok(Some((name, true))) => return Check::Active(OwnerKind::Crew(name)),
            Ok(Some((_, false))) => return Check::Unknown("is on a crew store these workers do not hold".into()),
            Ok(None) => {}
            Err(e) => return Check::Unknown(format!("could not be read from the crew store ({})", super::short_error(&e))),
        }
        match w.owns_task(thread) {
            Ok(true) => Check::Active(OwnerKind::Task),
            Ok(false) => Check::Unavailable("is not a task Heimdall started or a crewmate's current thread".into()),
            Err(e) => Check::Unknown(format!("could not be read ({})", super::short_error(&e))),
        }
    }
}

fn surface_check(v: Option<bool>, kind: OwnerKind) -> Check {
    match v {
        Some(true) => Check::Active(kind),
        Some(false) => Check::Unavailable("is a nested worker, not one Heimdall manages directly".into()),
        None => Check::Unknown("is not confirmed a direct worker".into()),
    }
}

/// T3's own answer to a call, or a stop before any byte went: a definite refusal (nothing done). Anything else (a
/// timeout, a lost connection, a stop mid-write) leaves the outcome unknown.
pub fn definite_refusal(e: &str) -> bool {
    e.contains("T3_TOOL_FAILED") || e.contains("T3_RPC_ERROR: request rejected") || e.contains("TASK_NOT_OWNED")
        || e.contains("REPLAY_CONFLICT") || e.contains("CREW_") || e.contains("NO_CREWMATE") || e.contains("Agent off; transport stopped after 0/")
}

/// Of the definite refusals, the ones that say the owner is no longer there to take it (the relay takes the request):
/// a crewmate retired, moved to another body, archived or gone (`Crew::deliver_exact`'s `CREW_EXACT_GONE`), a thread
/// T3 no longer has, an archived thread the workers would not reopen, a task that is not Heimdall's.
pub fn owner_unavailable(e: &str) -> bool {
    definite_refusal(e) && (e.contains("CREW_EXACT_GONE") || e.contains("CREW_RETIRED") || e.contains("NO_CREWMATE") || e.contains("TASK_NOT_OWNED")
        || (e.contains("T3_TOOL_FAILED") && (e.contains(" is archived") || t3::crew::gone(e))))
}

#[async_trait::async_trait]
impl OwnerRoute for Live {
    fn known(&self, thread: &str) -> Check {
        let Some(w) = self.workers.upgrade() else { return Check::Unknown("cannot be checked: T3 is not connected".into()) };
        match Self::kind(&w, thread) {
            Check::Active(k) => surface_check(super::surface::read(w.worker_surface(thread), thread), k),
            other => other,
        }
    }
    async fn verify(&self, thread: &str) -> Check {
        let Some(w) = self.workers.upgrade() else { return Check::Unknown("cannot be checked: T3 is not connected".into()) };
        let kind = match Self::kind(&w, thread) { Check::Active(k) => k, other => return other };
        match surface_check(super::surface::read(w.check_worker_surface(thread).await, thread), kind.clone()) {
            Check::Active(_) => {}
            other => return other,
        }
        match w.job_hold(thread) {
            Ok(Some((mode, _))) => return Check::Refused(format!("is held ({mode}) by {}; held work is not restarted", super::user())),
            Ok(None) => {}
            Err(e) => return Check::Unknown(format!("hold could not be read ({})", super::short_error(&e))),
        }
        if let OwnerKind::Crew(name) = &kind {
            match w.crew().map(|c| c.store.get(name)) {
                Some(Ok(Some(m))) if m.retired_ms.is_some() => return Check::Unavailable(format!("is retired ({name})")),
                Some(Ok(Some(m))) if m.paused => return Check::Refused(format!("is paused ({name})")),
                Some(Ok(Some(m))) if m.thread.as_deref() != Some(thread) => return Check::Unavailable(format!("is no longer {name}'s current thread")),
                Some(Ok(Some(_))) => {}
                _ => return Check::Unknown(format!("crewmate {name} could not be read")),
            }
        }
        let read = w.client.call("t3_thread_read", json!({"threadId": thread, "limit": 1, "maxCharsPerItem": 1, "runLimit": 1})).await;
        match read {
            Err(e) if t3::crew::gone(&format!("{e:#}")) => Check::Unavailable("is gone from T3".into()),
            Err(e) => Check::Unknown(format!("could not be read in T3 ({})", super::short_error(&e))),
            // An archived task Heimdall started is reopened by the workers for the message (`land`), once; an archived
            // crewmate body is never reopened here (`Crew::deliver_exact`).
            Ok(r) if r["thread"]["archived"] == true => match kind {
                OwnerKind::Task | OwnerKind::ArchivedTask => Check::Active(OwnerKind::ArchivedTask),
                OwnerKind::Crew(name) => Check::Unavailable(format!("is archived ({name}'s body)")),
            },
            Ok(r) if !r["thread"].is_object() => Check::Unknown("came back from T3 without its thread".into()),
            Ok(_) => Check::Active(kind),
        }
    }
    async fn send(&self, thread: &str, kind: &OwnerKind, message: &str, shown: &str, op: &str) -> Sent {
        let Some(w) = self.workers.upgrade() else { return Sent::Refused("T3 is not connected".into()) };
        let permit = match (self.permit)() { Ok(p) => p, Err(e) => return Sent::Refused(format!("Agent is off ({})", super::short_error(&e))) };
        let fail = |e: anyhow::Error| {
            let text = format!("{e:#}");
            if owner_unavailable(&text) { Sent::Unavailable(super::short_error(&e)) }
            else if definite_refusal(&text) { Sent::Refused(super::short_error(&e)) } else { Sent::Uncertain(super::short_error(&e)) }
        };
        match kind {
            // A running turn is steered, an idle one gets a turn of its own (`Workers::execute_inner`, kept per op); an
            // archived one is reopened for it (`land`, `resend_archived`).
            OwnerKind::Task | OwnerKind::ArchivedTask => match w.execute("t3_thread_send", json!({"threadId": thread, "message": message}), op, &permit).await {
                Ok(line) if line.starts_with("Held for") => Sent::Held(line),
                Ok(line) => Sent::Delivered(line),
                Err(e) => fail(e),
            },
            // Toby, 17:13: a crewmate is reached only through the crew layer: into this very body or not at all
            // (`Crew::deliver_exact` never starts, replaces, reopens or follows one). One inbox row per op.
            OwnerKind::Crew(name) => {
                let Some(crew) = w.crew() else { return Sent::Refused("the crew layer is not attached".into()) };
                // Queueing sends nothing: its every error is definite.
                let id = match crew.store.queue_exact(name, shown, message, t3::crew::REFRESH_SOURCE, op) {
                    Ok(id) => id,
                    Err(e) if owner_unavailable(&format!("{e:#}")) => return Sent::Unavailable(super::short_error(&e)),
                    Err(e) => return Sent::Refused(super::short_error(&e)),
                };
                match crew.deliver_exact(id, thread, &permit).await {
                    Ok(line) if line.starts_with("Held for") => Sent::Held(line),
                    Ok(line) => Sent::Delivered(line),
                    Err(e) => fail(e),
                }
            }
        }
    }
}
