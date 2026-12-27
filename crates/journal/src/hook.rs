//! The thin hooks Heimdall's own code calls as things happen (a relay-only build installs a journal at start; in
//! every other build nothing is installed and each call returns at once). A hook never fails or blocks its caller: it
//! hands the record to the journal's own thread (`journal-hooks`), which takes images out, masks secrets in tool
//! records and appends; a write error is said once on stderr and the event goes on.
//!
//! The capture schedule lives here too, so any part of the app can say "Heimdall sent into this thread" or "this
//! run ended" and the capture loop reads the thread then.

use crate::capture::Schedule;
use crate::images::{self, ImageSink};
use crate::{JournalWrite, Kind, Record};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

enum Msg {
    Record(Box<Record>),
    /// Loki's side (Heimdall's private mode, docs/personal/loki.md): written to the private journal with its images in
    /// the private image store, never the main one.
    Private(Box<Record>, Arc<dyn JournalWrite>, Arc<dyn ImageSink>),
    Flush(Sender<()>),
}

/// Loki's private journal and image store while Loki is on air (`divert`).
type Diversion = (Arc<dyn JournalWrite>, Arc<dyn ImageSink>);
/// The diversions by data folder, like the archive's (`heimdall_archive::seal::divert`): tests run several Lokis in one
/// process. Only the one for the installed journal's own data folder (`install_for`) takes its records, so a Loki on
/// another folder never moves this journal's records.
static DIVERSION: std::sync::RwLock<Vec<(PathBuf, Diversion)>> = std::sync::RwLock::new(Vec::new());
/// The data folder of the installed journal (`install_for`); unset for a journal installed without one (never diverted).
static ROOT: OnceLock<PathBuf> = OnceLock::new();

fn key(data: &Path) -> PathBuf { data.canonicalize().unwrap_or_else(|_| data.to_path_buf()) }

/// While Loki is on air for the data folder `data`: its journal's records of Toby's words (`follows_loki`) go to
/// `private` instead. `None`: back to the main one.
pub fn divert(data: &Path, private: Option<(Arc<dyn JournalWrite>, Arc<dyn ImageSink>)>) {
    let k = key(data);
    let mut all = DIVERSION.write().unwrap_or_else(|e| e.into_inner());
    all.retain(|(d, _)| *d != k);
    if let Some(p) = private { all.push((k, p)) }
}

/// Whether the hook records of the data folder `data` go to Loki's journal now.
pub fn diverting(data: &Path) -> bool {
    let k = key(data);
    DIVERSION.read().unwrap_or_else(|e| e.into_inner()).iter().any(|(d, _)| *d == k)
}

/// Which records follow Loki while he is on air: the words heard and what Toby typed. Heimdall's own records (his
/// thread's capture, task results and notices, wakes, what he sent, said or showed) stay in his journal. Loki's own
/// replies and tool calls go to his journal whatever is on air (`record_private`).
pub fn follows_loki(r: &Record) -> bool {
    match r.kind {
        Kind::Heard => true,
        Kind::UserMessage => r.actor == "toby",
        _ => false,
    }
}

/// The diversion that takes `r` now: the one for the installed journal's data folder, if any, for a record that
/// follows Loki.
fn diversion_for(r: &Record) -> Option<Diversion> {
    if !follows_loki(r) { return None }
    let root = ROOT.get()?;
    let all = DIVERSION.read().unwrap_or_else(|e| e.into_inner());
    if all.is_empty() { return None }
    let root = key(root);
    all.iter().find(|(d, _)| *d == root).map(|(_, p)| p.clone())
}

static QUEUE: OnceLock<Mutex<Sender<Msg>>> = OnceLock::new();
static SCHEDULE: OnceLock<Mutex<Schedule>> = OnceLock::new();
static WARNED: AtomicBool = AtomicBool::new(false);

/// Installs the process's journal and image store and starts the thread that writes hook records. False when one was
/// already installed. No data folder: Loki's diversion never applies to it (`install_for`).
pub fn install(sink: Arc<dyn JournalWrite>, images: Arc<dyn ImageSink>) -> bool {
    install_for(None, sink, images)
}

/// `install` for the journal of the data folder `data`: while Loki is on air for that folder (`divert`), its records go
/// to Loki's journal.
pub fn install_for(data: Option<&Path>, sink: Arc<dyn JournalWrite>, images: Arc<dyn ImageSink>) -> bool {
    let (tx, rx) = channel::<Msg>();
    if QUEUE.set(Mutex::new(tx)).is_err() {
        return false;
    }
    if let Some(d) = data { let _ = ROOT.set(d.to_path_buf()); }
    let spawned = std::thread::Builder::new().name("journal-hooks".into()).spawn(move || {
        for msg in rx {
            match msg {
                Msg::Record(mut r) => {
                    let _ = images::strip_record(&mut r, images.as_ref());
                    crate::redact::redact_record(&mut r);
                    if let Err(e) = sink.append(*r) {
                        if !WARNED.swap(true, Ordering::Relaxed) {
                            eprintln!("journal: a record was not written (said once): {e:#}");
                        }
                    }
                }
                Msg::Private(mut r, sink, images) => {
                    let _ = images::strip_record(&mut r, images.as_ref());
                    crate::redact::redact_record(&mut r);
                    if let Err(e) = sink.append(*r) {
                        if !WARNED.swap(true, Ordering::Relaxed) {
                            eprintln!("journal: a private record was not written (said once): {e:#}");
                        }
                    }
                }
                Msg::Flush(done) => {
                    let _ = done.send(());
                }
            }
        }
    });
    if let Err(e) = spawned {
        eprintln!("journal: hooks not started: {e:#}");
    }
    true
}

pub fn installed() -> bool {
    QUEUE.get().is_some()
}

/// Waits (up to `timeout`) until every record hooked before this call is written. True when they all were.
pub fn flush(timeout: Duration) -> bool {
    let Some(q) = QUEUE.get() else { return true };
    let (tx, rx) = channel();
    if q.lock().unwrap().send(Msg::Flush(tx)).is_err() {
        return false;
    }
    rx.recv_timeout(timeout).is_ok()
}

/// The capture schedule (followed threads and when to read them).
pub fn schedule() -> &'static Mutex<Schedule> {
    SCHEDULE.get_or_init(|| Mutex::new(Schedule::default()))
}

/// Queues a record for the journal (images stripped to refs and tool secrets masked there). Nothing happens without an
/// installed journal.
pub fn record(r: Record) {
    let Some(q) = QUEUE.get() else { return };
    let msg = match diversion_for(&r) {
        Some((sink, images)) => Msg::Private(Box::new(r), sink, images),
        None => Msg::Record(Box::new(r)),
    };
    let _ = q.lock().unwrap().send(msg);
}

/// A record for Loki's private journal whatever is on air (Loki's own lane writes its replies and tool calls here).
/// Nothing happens without an installed hook thread.
pub fn record_private(r: Record, sink: Arc<dyn JournalWrite>, images: Arc<dyn ImageSink>) {
    let Some(q) = QUEUE.get() else { return };
    let _ = q.lock().unwrap().send(Msg::Private(Box::new(r), sink, images));
}

fn keyed(key: String, kind: Kind, actor: &str, text: &str) -> Record {
    Record { key, ..Record::now(kind, actor, text) }
}

/// A transcript line Heimdall heard (the spool's observation). `is_user`: the speaker is the Mac's owner.
pub fn heard(id: &str, at_ms: u64, source: &str, speaker: &str, text: &str, is_user: bool) {
    if !installed() {
        return;
    }
    let actor = if is_user { "toby".to_owned() } else { format!("speaker:{speaker}") };
    let mut r = keyed(format!("hd:heard:{id}"), Kind::Heard, &actor, text);
    if at_ms > 1_500_000_000_000 {
        r.t = at_ms;
    }
    r.data = json!({"source": source, "speaker": speaker});
    r.refs = vec![json!({"utt": id})];
    record(r);
}

/// The decider's verdict on an utterance (the `send_decision` record, without its prompt: see [`verdict_data`]).
pub fn verdict(utterance: &str, decision: &Value) {
    verdict_at(utterance, decision, 0, 0);
}

/// Keep the decision's delivery time for ordering and its source interval for Forget.
pub fn verdict_at(utterance: &str, decision: &Value, end_ms: u64, duration_ns: u64) {
    if !installed() {
        return;
    }
    let outcome = decision["outcome"].as_str().unwrap_or("").to_owned();
    let mut r = keyed(format!("hd:verdict:{utterance}"), Kind::Verdict, "heimdall", &outcome);
    r.data = verdict_data(utterance, decision);
    if end_ms > 1_500_000_000_000 && duration_ns > 0 && duration_ns <= 7_200_000_000_000 && r.data.is_object() {
        r.data["capture_ms"] = json!([end_ms.saturating_sub(duration_ns.div_ceil(1_000_000)), end_ms]);
    }
    r.refs = vec![json!({"utt": utterance})];
    record(r);
}

/// Bug note 2026-12-07T22-28-34 (Toby, 7 Dec: "yes"): the decider's full prompt (about 6.6 KB of each 9 KB verdict,
/// half the day file) is no longer copied into the journal. The archive keeps it with the same decision, under the same
/// utterance id (`utterances.decision` and the `send_decision` evidence row), and `data.prompt_ref` says where. Every
/// other field stays. Day files written before keep their prompts and read as they always did.
pub fn verdict_data(utterance: &str, decision: &Value) -> Value {
    let mut data = decision.clone();
    if let Some(o) = data.as_object_mut() {
        if o.remove("prompt").is_some() {
            o.insert("prompt_ref".into(), json!({"in": "archive", "utterance": utterance, "field": "decision.prompt"}));
        }
    }
    data
}

/// A wake (voice, hotkey, schedule): its id, instruction and the words it carried.
pub fn wake(id: &str, instruction: &str, text: &str) {
    if !installed() {
        return;
    }
    let mut r = keyed(format!("hd:wake:{id}"), Kind::Wake, "heimdall", instruction);
    r.data = json!({"delivery": id, "carried": text});
    record(r);
}

/// Toby typed to Heimdall (the Mac panel or the phone).
pub fn typed(id: &str, text: &str) {
    if !installed() {
        return;
    }
    let mut r = keyed(format!("hd:typed:{id}"), Kind::UserMessage, "toby", text);
    r.data = json!({"via": "typed", "delivery": id});
    record(r);
}

/// What the spool handed to the agent and the agent accepted (`to`: the thread, when known), whole.
pub fn sent(id: &str, to: Option<&str>, text: &str, data: Value) {
    if !installed() {
        return;
    }
    let mut r = keyed(format!("hd:sent:{id}"), Kind::Sent, "heimdall", text);
    r.thread = to.map(str::to_owned);
    r.data = data;
    record(r);
}

/// Input handed to the relay (relay mode: the spool holds Heimdall's input for the relay thread, `kind` wake / typed /
/// a notice kind): a `sent` record, and every relay thread is read now and on the active cadence.
pub fn relayed(id: &str, kind: &str, text: &str) {
    schedule().lock().unwrap().sent_actor("agent");
    sent(id, None, text, json!({"to": "relay", "held": kind}));
}

/// A notice for the agent, keyed by its stable id (`hd:notice:<id>`), so the outbox and the bridge recording the same
/// notice make one record. `via` says which recorded it. Task results (`…:done`, `terminal:…`) and crew replies
/// (`crew…`) get their own kinds.
pub fn notice(id: &str, via: &str, text: &str) {
    if !installed() {
        return;
    }
    let kind = if id.ends_with(":done") || id.starts_with("terminal:") {
        Kind::TaskResult
    } else if id.starts_with("crew") {
        Kind::CrewReply
    } else {
        Kind::Notice
    };
    let mut r = keyed(format!("hd:notice:{id}"), kind, "heimdall", text);
    r.data = json!({"id": id, "via": via});
    record(r);
}

/// Words Heimdall queued to speak (`to`: `mac` or `phone`), once the speech path accepted them.
pub fn spoken(id: &str, text: &str, language: &str, to: &str) {
    spoken_voiced(id, text, text, language, to);
}

/// `spoken` for a line with Drama 3's delivery tags (21 Nov): the record's text is the clean line as read, and the
/// tagged line the voice was given goes in its data as `voiced` (only when it differs).
pub fn spoken_voiced(id: &str, text: &str, voiced: &str, language: &str, to: &str) {
    if !installed() {
        return;
    }
    let mut r = keyed(format!("hd:spoken:{id}"), Kind::Spoken, "heimdall", text);
    r.data = json!({"language": language, "to": to});
    if voiced.trim() != text.trim() {
        r.data["voiced"] = json!(voiced);
    }
    let origin = SPOKEN_ORIGIN.with(|o| o.borrow().clone());
    if !origin.is_empty() {
        r.data["origin"] = json!(origin);
    }
    if let Some(call) = SPOKEN_CALL.with(|c| c.borrow().clone()) {
        r.data["call"] = json!(call);
    }
    record(r);
}

// ---- dup1214 ---- bug note 2026-12-14T17-34-11: a relay's final answer reached the chat twice, as the relay's
// message (its mirror) and as the spoken copy of it (`hd:spoken`, a fresh id, plain text). The copy now names the
// message it voices: `data.origin`, the ids of the messages it says (for the relay, `emergency-cover:mirror:<safe
// thread>:<position>`, a mirror notice's id without its part). A line said on its own (a `speak` call, a system
// line) has none and stays a message of its own, whatever its words.
thread_local! { static SPOKEN_ORIGIN: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) }; }
/// Runs `f` with every `spoken` record written on this thread during it naming `origin` (empty: none). Restores what
/// was set before, so nesting is safe.
pub fn with_spoken_origin<R>(origin: &[String], f: impl FnOnce() -> R) -> R {
    let before = SPOKEN_ORIGIN.with(|o| std::mem::replace(&mut *o.borrow_mut(), origin.to_vec()));
    struct Restore(Option<Vec<String>>);
    impl Drop for Restore {
        fn drop(&mut self) { if let Some(b) = self.0.take() { SPOKEN_ORIGIN.with(|o| *o.borrow_mut() = b); } }
    }
    let _restore = Restore(Some(before));
    f()
}

// ---- dup1214 ---- an explicit `speak` call's line names its call (`data.call`, the call's action id as the chat keys it,
// `chat_history::speak_call`): the call shown live and its spoken record are one row, and two calls with the same words
// are two rows. A line with no call (a final reply, a system line) names none.
thread_local! { static SPOKEN_CALL: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) }; }
/// Runs `f` with every `spoken` record written on this thread during it naming `call` (empty: none). Restores what was
/// set before, so nesting is safe.
pub fn with_spoken_call<R>(call: &str, f: impl FnOnce() -> R) -> R {
    let call = (!call.is_empty()).then(|| call.to_owned());
    let before = SPOKEN_CALL.with(|c| std::mem::replace(&mut *c.borrow_mut(), call));
    struct Restore(Option<Option<String>>);
    impl Drop for Restore {
        fn drop(&mut self) { if let Some(b) = self.0.take() { SPOKEN_CALL.with(|c| *c.borrow_mut() = b); } }
    }
    let _restore = Restore(Some(before));
    f()
}

/// An island or page Heimdall showed.
pub fn shown(id: &str, kind: &str, text: &str, detail: Value) {
    if !installed() {
        return;
    }
    // The same line updated in place is a new record; the same words shown again are not.
    let digest = images::sha256(format!("{text}\u{0}{detail}").as_bytes());
    let mut r = keyed(format!("hd:shown:{id}:{}", &digest[..16]), Kind::Shown, "heimdall", text);
    r.data = json!({"id": id, "kind": kind, "detail": detail});
    record(r);
}

/// A harness, account or model switch, handoff, or usage-limit failure.
pub fn harness(thread: Option<&str>, from: Value, to: Value, reason: &str) {
    if !installed() {
        return;
    }
    let mut r = Record::now(Kind::Harness, "heimdall", reason);
    r.thread = thread.map(str::to_owned);
    r.data = json!({"from": from, "to": to, "reason": reason});
    record(r);
}

/// An error worth keeping beside the conversation (a delivery that failed, a send T3 refused).
pub fn error(context: &str, message: &str) {
    if !installed() {
        return;
    }
    let mut r = Record::now(Kind::Error, "heimdall", message);
    r.data = json!({"context": context});
    record(r);
}

/// Heimdall sent into a T3 thread: capture reads it now and every 5 s while its run goes.
pub fn t3_sent(thread: &str) {
    schedule().lock().unwrap().sent(thread);
}

/// A T3 run ended on a thread: capture reads it now.
pub fn t3_run_ended(thread: &str) {
    schedule().lock().unwrap().run_ended(thread);
}

/// Follow a thread (the relay: actor `agent`; a crewmate: `crew:<name>`).
pub fn follow(thread: &str, actor: &str) {
    schedule().lock().unwrap().follow(thread, actor);
}
