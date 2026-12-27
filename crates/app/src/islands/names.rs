//! A job island's name, kept per thread (bug note 2026-11-10T18-32-39: the agent renamed 'task-rebuild-the-office' to
//! "Office hardware page", the island retired after Toby saw it done, a new message started a new run, and the island
//! came back as "Rebuild the Office"). A title the agent (`islands_put`) or the island agent gave a thread's island is
//! remembered here, beside the islands folder, and a re-made island takes it instead of the placeholder from the task
//! title (`binding::task_island`).
//!
//! Who named an island is its `titleBy`: `task` (code's placeholder from the task title), `agent` (Heimdall's
//! `islands_put`) or `worker` (the island agent). The island agent may rename `task` and `worker` titles, and an
//! `agent` one once the thread was sent newer work than the name was given for (bug note 2026-12-12T15-17-44, Toby
//! 12 Dec 15:17: "Of course he should be able to change the name"); the derived title never overwrites either.

use super::files::{read_object, write_atomic, Root};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::Arc;

pub const BY_TASK: &str = "task";
pub const BY_AGENT: &str = "agent";
pub const BY_WORKER: &str = "worker";
/// ---- names1215 ---- A name Heimdall pinned (`islands_put` with `pin_title`; Toby, 15 Dec: the training island keeps
/// one title through every update, not a new one per subtask): the island agent never renames it, newer work does not
/// free it, and an `islands_put` title without `pin_title` leaves it. Only another `pin_title` call changes or frees it.
pub const BY_PINNED: &str = "pinned";
/// When Heimdall named the island (`islands_put`), in seconds: a follow-up sent to its thread after it frees the name.
pub const TITLE_AT: &str = "titleAt";

/// Names older than this are forgotten (a thread silent for a month is not coming back).
pub const KEEP_MS: i64 = 30 * 24 * 60 * 60 * 1000;

fn path(root: &Root) -> std::path::PathBuf { root.0.join("titles.json") }

fn now_ms() -> i64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as i64 }

static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Remembers `title` as the name `by` gave `thread`'s island. Only `agent`, `worker` and `pinned` names are kept.
/// pins1215: a pinned name is never replaced by an `agent` or `worker` one (a second island on the thread, the island
/// agent's name for it, a stale refresh) and never ages out; only another pin or `unpin` changes it. A pin given here
/// is the thread's ordinary pin; Heimdall's own pins go through `pin`, which says whose body the thread is.
pub fn remember(root: &Root, thread: &str, title: &str, by: &str) { keep(root, thread, title, by, false, Map::new()) }

/// pins1215: `pin_title: false`: a name pinned for `thread` is Heimdall's ordinary one again (`agent`), so later calls
/// and new work may change it; a crew pin's name stays the crewmate's (`named` gives it to no other body's island).
/// Nothing pinned: nothing changes.
pub fn unpin(root: &Root, thread: &str, title: &str) { keep(root, thread, title, BY_AGENT, true, Map::new()) }

fn keep(root: &Root, thread: &str, title: &str, by: &str, unpin: bool, owner: Map<String, Value>) {
    // pins1215: a pin is kept under the exact thread id only (a padded id is never the same thread).
    if by == BY_PINNED && thread != thread.trim() { return }
    let (thread, title) = (thread.trim(), title.trim());
    if thread.is_empty() || title.is_empty() || !matches!(by, BY_AGENT | BY_WORKER | BY_PINNED) { return }
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let mut all = read_object(&path(root)).unwrap_or_default();
    let now = now_ms();
    all.retain(|_, v| v["by"] == BY_PINNED || v["at"].as_i64().is_some_and(|t| now - t < KEEP_MS));
    let was_pinned = all.get(thread).is_some_and(|v| v["by"] == BY_PINNED);
    if unpin != was_pinned && by != BY_PINNED { return }
    let mut rec = json!({"title": title, "by": by, "at": now});
    // An unpinned crew pin keeps whose it was; a pin says whose body the thread was when it was given.
    if unpin { if let Some(m) = all.get(thread).and_then(|v| v.get(CREW)).filter(|m| m.is_string()) { rec[CREW] = m.clone() } }
    for (k, v) in owner { rec[k] = v }
    if all.get(thread).is_some_and(|v| v["title"] == title && v["by"] == by && v.get(CREW) == rec.get(CREW) && v.get(PENDING) == rec.get(PENDING)) { return }
    all.insert(thread.to_owned(), rec);
    if let Err(e) = root.ensure().and_then(|_| write_atomic(&path(root), &Value::Object(all))) {
        eprintln!("islands: title of {thread} not kept: {e:#}");
    }
}

/// The name kept for `thread`'s island, and who gave it.
/// pins1215: a name kept from a crew pin is that crewmate's: only an island of a thread the crew store verifies as the
/// same crewmate's body gets it (never after an adopt, a release or a retirement, never without the store's word).
pub fn named(root: &Root, thread: &str) -> Option<(String, String)> {
    let all: Map<String, Value> = read_object(&path(root))?;
    let v = all.get(thread.trim())?;
    if let Some(m) = v.get(CREW).and_then(Value::as_str) {
        if crew_proof(thread.trim()) != Proof::Mate(m.to_owned()) { return None }
    }
    Some((v["title"].as_str()?.to_owned(), v["by"].as_str()?.to_owned()))
}

/// pins1215: the name pinned for `thread`'s island (`pin_title`), kept under its exact id, as it is kept (a crew pin
/// whatever the store says now: `settle` says whether it still applies).
pub fn pinned(root: &Root, thread: &str) -> Option<String> {
    if thread != thread.trim() { return None }
    let all: Map<String, Value> = read_object(&path(root))?;
    let v = all.get(thread)?;
    (v["by"] == BY_PINNED).then(|| v["title"].as_str().map(str::to_owned)).flatten()
}

// ---- pins1215: a crewmate's pinned name (Toby, 15 Dec: "Use 'Heimdall iPhone' for the permanent phone crew island,
// 'Heimdall Mac' for the Mac crew and 'Training Jarvis mmBERT' for training. Current activity belongs in the stage.") ----
// A crewmate's body is a T3 thread that can be lost and replaced (`t3::crew`): a pin kept only under the thread's id
// would not reach the replacement's island, which then came back under the task title and was renamed after its
// current work ("Mac mic hotfix"). A pin given to a crewmate's island is also kept under the crewmate, as the crew store
// verifies it (`crew_proof`: the active crewmate whose body is exactly that thread, in the store attached to these
// workers), and an island on any thread that store verifies as the same crewmate's takes it. Nothing else (a similar
// title, an island id, a T3 thread title) is identity. Names are what Heimdall pinned; none is written in code.
//
// A thread's own pin is one of three kinds, fixed when it is given: a crew pin (`crew`: the crewmate whose body the
// store verified the thread to be), an ordinary pin (the store verified it no crewmate's: a standalone job such as
// training), or pending (`pending`: no store could say). A crew pin holds only while the store still verifies the
// thread as that crewmate's: `crew_adopt` can hand a released or retired body to another crewmate, and a released body
// goes on as an ordinary job, so the old pin is dropped and an island still showing it loses it (`reconcile`). With no
// store's word it is not shown on a new island and an island showing it is left as it is, until the store answers.
// A pending pin is settled by the store's first answer.

/// The thread's kept crew pin's crewmate.
const CREW: &str = "crew";
/// A pin given when no crew store could say whose body the thread is.
const PENDING: &str = "pending";

fn crew_path(root: &Root) -> std::path::PathBuf { root.0.join("crew-titles.json") }

/// What the crew store attached to the running workers says a thread is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Proof {
    /// The active crewmate whose body the thread is, exactly.
    Mate(String),
    /// The store verifies no active crewmate's body is the thread (a retired or moved crewmate's old body included).
    NotCrew,
    /// No word: no workers or no crew store attached, a store that is not these workers' own, or one that cannot be read.
    Unknown,
}

/// The crew store's word on `thread` (exact id; a padded one is no crewmate's).
#[cfg(not(test))]
pub fn crew_proof(thread: &str) -> Proof {
    if thread.is_empty() || thread != thread.trim() { return Proof::NotCrew }
    super::surface::crew_proof(thread)
}
#[cfg(test)]
thread_local! {
    static CREW_STORE: std::cell::RefCell<std::collections::HashMap<String, String>> = Default::default();
    static NO_STORE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
#[cfg(test)]
pub fn crew_proof(thread: &str) -> Proof {
    if thread.is_empty() || thread != thread.trim() { return Proof::NotCrew }
    if NO_STORE.with(|n| n.get()) { return Proof::Unknown }
    CREW_STORE.with(|c| c.borrow().get(thread).cloned()).map_or(Proof::NotCrew, Proof::Mate)
}
/// Tests: the crew store's word that `thread` is `crewmate`'s body (`None`: no crewmate's).
#[cfg(test)]
pub fn set_crewmate(thread: &str, crewmate: Option<&str>) {
    CREW_STORE.with(|c| { let mut c = c.borrow_mut(); match crewmate { Some(m) => { c.insert(thread.to_owned(), m.to_owned()); } None => { c.remove(thread); } } });
}
/// Tests: whether a crew store answers at all (false: no store attached yet, `Proof::Unknown` for every thread).
#[cfg(test)]
pub fn set_crew_store(attached: bool) { NO_STORE.with(|n| n.set(!attached)) }

/// The active crewmate whose body `thread` is, as the crew store verifies it.
pub fn crewmate_of(thread: &str) -> Option<String> {
    match crew_proof(thread) { Proof::Mate(m) => Some(m), _ => None }
}

/// Heimdall pinned `title` on `thread`'s island: kept for the thread as the crew store sees it now, and for the
/// crewmate whose body the store verifies the thread to be.
pub fn pin(root: &Root, thread: &str, title: &str) {
    let proof = crew_proof(thread);
    let owner: Map<String, Value> = match &proof {
        Proof::Mate(m) => [(CREW.to_owned(), json!(m))].into_iter().collect(),
        Proof::NotCrew => Map::new(),
        Proof::Unknown => [(PENDING.to_owned(), json!(true))].into_iter().collect(),
    };
    keep(root, thread, title, BY_PINNED, false, owner);
    if let Proof::Mate(m) = proof { pin_crew(root, &m, thread, Some(title)) }
}

/// `pin_title: false` on `thread`'s island showing `title`: the thread's pin is freed, and so is the pin of the
/// crewmate the store verifies the thread to be, and of the crewmate the thread's pin was kept for when that crewmate's
/// pin is this very name. `agent`: the title stays as Heimdall's ordinary name for the thread, kept as that crewmate's
/// (`named` gives it to no later owner of the thread).
pub fn unpin_all(root: &Root, thread: &str, title: &str, agent: bool) {
    let kept = read_object(&path(root)).and_then(|all| all.get(thread.trim()).filter(|v| v["by"] == BY_PINNED).and_then(|v| v.get(CREW)?.as_str().map(str::to_owned)));
    let mate = crewmate_of(thread);
    let owner: Map<String, Value> = mate.clone().or_else(|| kept.clone()).map(|m| (CREW.to_owned(), json!(m))).into_iter().collect();
    keep(root, thread, title, BY_AGENT, true, owner.clone());
    if agent { keep(root, thread, title, BY_AGENT, false, owner) }
    if let Some(m) = &mate { pin_crew(root, m, thread, None) }
    if let Some(m) = kept.filter(|m| crew_pinned(root, m).is_some_and(|t| t.trim() == title.trim())) { pin_crew(root, &m, thread, None) }
}

/// Keeps `title` (pinned) for `crewmate`, given on `thread`'s island; `None` frees the crewmate's pin.
pub fn pin_crew(root: &Root, crewmate: &str, thread: &str, title: Option<&str>) {
    let (crewmate, title) = (crewmate.trim(), title.map(str::trim));
    if crewmate.is_empty() || title == Some("") { return }
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let mut all = read_object(&crew_path(root)).unwrap_or_default();
    match title {
        Some(t) => {
            if all.get(crewmate).is_some_and(|v| v["title"] == t && v["thread"] == thread) { return }
            all.insert(crewmate.to_owned(), json!({"title": t, "thread": thread, "at": now_ms()}));
        }
        None => if all.remove(crewmate).is_none() { return },
    }
    if let Err(e) = root.ensure().and_then(|_| write_atomic(&crew_path(root), &Value::Object(all))) {
        eprintln!("islands: pinned title of crewmate {crewmate} not kept: {e:#}");
    }
}

/// The title pinned for `crewmate`.
pub fn crew_pinned(root: &Root, crewmate: &str) -> Option<String> {
    let all: Map<String, Value> = read_object(&crew_path(root))?;
    all.get(crewmate.trim())?["title"].as_str().filter(|t| !t.trim().is_empty()).map(str::to_owned)
}
fn crew_pinned_at(root: &Root, crewmate: &str) -> Option<i64> {
    let all: Map<String, Value> = read_object(&crew_path(root))?;
    all.get(crewmate.trim())?["at"].as_i64()
}

/// What `thread`'s island should show by its pins, as the crew store says now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pin {
    /// This pinned name.
    Show(String),
    /// No pin of the thread's: an island pinned by other means is left as it is.
    Free,
    /// The thread's crew pin no longer holds (its body went to another crewmate, `Some`, or is no crewmate's): an
    /// island showing a pinned name loses it.
    Stale(Option<String>),
    /// The store gives no word: nothing changes.
    Unknown,
}

/// `Pin` for `thread`, settling the kept pin by the store's word: a stale crew pin is dropped, a pending one becomes a
/// crew or an ordinary pin.
pub fn settle(root: &Root, thread: &str) -> Pin {
    if thread.is_empty() || thread != thread.trim() { return Pin::Free }
    let kept = read_object(&path(root)).and_then(|all: Map<String, Value>| all.get(thread).filter(|v| v["by"] == BY_PINNED).cloned());
    let proof = crew_proof(thread);
    let mate_pin = |m: &str| crew_pinned(root, m).map_or(Pin::Free, Pin::Show);
    let Some(v) = kept else {
        // Nothing pinned on the thread itself: the pin of the crewmate the store verifies (a replacement body).
        return match proof { Proof::Mate(m) => mate_pin(&m), Proof::NotCrew => Pin::Free, Proof::Unknown => Pin::Unknown };
    };
    let title = v["title"].as_str().unwrap_or("").trim().to_owned();
    if let Some(m) = v.get(CREW).and_then(Value::as_str) {
        return match proof {
            Proof::Mate(x) if x == m => crew_pinned(root, m).map_or(Pin::Show(title), Pin::Show),
            Proof::Unknown => Pin::Unknown,
            other => {
                eprintln!("islands: pin '{title}' of thread {thread} was crewmate {m}'s; the thread is no longer its body");
                drop_pin(root, thread, m);
                match other { Proof::Mate(x) => match mate_pin(&x) { Pin::Free => Pin::Stale(Some(x)), p => p }, _ => Pin::Stale(None) }
            }
        };
    }
    if v.get(PENDING).and_then(Value::as_bool) == Some(true) {
        match proof {
            Proof::Mate(m) => {
                let at = v["at"].as_i64().unwrap_or(0);
                keep(root, thread, &title, BY_PINNED, false, [(CREW.to_owned(), json!(m))].into_iter().collect());
                if crew_pinned_at(root, &m).is_none_or(|t| t < at) { pin_crew(root, &m, thread, Some(&title)) }
                return mate_pin(&m);
            }
            Proof::NotCrew => keep(root, thread, &title, BY_PINNED, false, Map::new()),
            Proof::Unknown => {}
        }
    }
    if title.is_empty() { Pin::Free } else { Pin::Show(title) }
}

/// A stale crew pin of `thread` (kept for `crewmate`) is forgotten: its name is that crewmate's alone.
fn drop_pin(root: &Root, thread: &str, crewmate: &str) {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(mut all) = read_object(&path(root)) else { return };
    if !all.get(thread).is_some_and(|v| v["by"] == BY_PINNED && v.get(CREW).and_then(Value::as_str) == Some(crewmate)) { return }
    all.remove(thread);
    if let Err(e) = write_atomic(&path(root), &Value::Object(all)) { eprintln!("islands: stale pin of {thread} not dropped: {e:#}") }
}

/// The pinned name a new island on `thread` takes (`settle`): the thread's own pin, else the pin of the crewmate the
/// crew store verifies `thread` belongs to; none while the store gives no word on a crew pin.
pub fn pinned_for(root: &Root, thread: &str) -> Option<String> {
    match settle(root, thread) { Pin::Show(t) => Some(t), _ => None }
}

/// Brings `island`, bound to `thread`, in line with the crew store's word on its pins, after the island was made: a
/// crewmate's new body gets its island before the store records it (`t3::crew` launches, the task hook makes the
/// island, then the store takes the thread), and a body handed on (`crew_adopt` after a release or a retirement) or
/// released to ordinary work keeps an island showing the old crewmate's pin. Only the title and who gave it change;
/// the stage, state and everything else stay. Returns whether the island changed.
pub fn reconcile(root: &Root, island: &str, thread: &str) -> anyhow::Result<bool> {
    let Some(o) = root.read_shared(island) else { return Ok(false) };
    Ok(reconcile_with(root, island, thread, &o)?.is_some())
}

/// Same as `reconcile`, reusing an already-read island object to avoid a redundant disk read on unchanged passes.
/// Returns `Some(updated)` only when the island was patched on disk.
pub fn reconcile_with(root: &Root, island: &str, thread: &str, o: &Map<String, Value>) -> anyhow::Result<Option<Map<String, Value>>> {
    if thread_of(o) != Some(thread) { return Ok(None) }
    let pinned_now = o.get("titleBy").and_then(Value::as_str) == Some(BY_PINNED);
    let shown = o.get("title").and_then(Value::as_str).unwrap_or("").to_owned();
    let (title, by) = match settle(root, thread) {
        Pin::Show(t) if pinned_now && shown == t => return Ok(None),
        // The pin is the thread's job island's: a second island Heimdall put on the same thread keeps its own name.
        Pin::Show(_) if root.all_shared().iter().any(|(id, o)| id != island && thread_of(o) == Some(thread)) => return Ok(None),
        Pin::Show(t) => (t, BY_PINNED),
        Pin::Stale(owner) if pinned_now => {
            let taken: Vec<String> = root.all_shared().into_iter().filter(|(id, _)| id != island).filter_map(|(_, o)| o.get("title").and_then(Value::as_str).map(str::to_owned)).collect();
            // The placeholder a task of the new owner gets (`task_island`); no crewmate's: code's plain one. The island
            // agent names it after its work from there.
            let title = owner.map_or_else(|| "Task".to_owned(), |m| super::binding::unique_job_title(&format!("{}{m}", t3::crew::TITLE_PREFIX), &taken));
            (title, BY_TASK)
        }
        _ => return Ok(None),
    };
    let mut changed = false;
    let after = root.patch(island, |o| {
        if thread_of(o) != Some(thread) { return }
        changed = true;
        let patch: Map<String, Value> = [("title".to_owned(), json!(title)), ("titleBy".to_owned(), json!(by)), (TITLE_AT.to_owned(), Value::Null)].into_iter().collect();
        super::files::merge(o, &patch);
        if let Some(t) = o.get_mut("thread").and_then(Value::as_object_mut) { if t.contains_key("title") { t.insert("title".into(), json!(title)); } }
        super::tools::stamp_now(o, &patch);
    })?;
    if changed { eprintln!("islands: '{island}' of thread {thread} now shows '{title}' ({by}) by the crew store's word") }
    Ok(if changed { after } else { None })
}
// ---- end pins1215 ----

/// ---- names1215 ---- What the notch proves about a worker thread's public name now (bug note 2026-12-15T00-00-49).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotchProof {
    /// The one job island bound exactly to the thread shows this title in public: its binding T3-verified direct,
    /// its own `thread` the same id byte for byte, not hidden or held back, a job island, its title one exact line.
    Public(String),
    /// No binding and no island follows the thread any more (the job closed): nothing proves or revokes a name.
    Absent,
    /// The thread is bound but the proof cannot be read now (its island file is gone or unreadable, its binding not
    /// verified yet): no name may be shown, and nothing proves the thread private either.
    Unavailable,
    /// The thread is private or unsure: hidden, nested or unverified, two islands or bindings on it, a binding or island
    /// that disagrees (padded, reused for another thread), a non-job island, a missing or padded title, or a padded id.
    Private,
}

/// ---- names1215 ---- Tests: the notch's public name for `thread`, `NotchProof::Public`'s title, else none.
#[cfg(test)]
fn public_title(root: &Root, bindings: &super::binding::Bindings, thread: &str) -> Option<String> {
    match public_proofs(root, bindings, &[thread.to_owned()]).remove(thread) { Some(NotchProof::Public(t)) => Some(t), _ => None }
}

/// ---- names1215 ---- `NotchProof` for each of `threads` (keyed as given; an empty one is left out), the bindings and
/// islands read once. The kept name for a thread (`named`, `titles.json`) is never proof: it may have been given to a
/// hidden or nested island. Whether the thread's row is a direct worker's is also the caller's question
/// (`worker_surface`); nothing here reads a prompt or the thread.
pub fn public_proofs(root: &Root, bindings: &super::binding::Bindings, threads: &[String]) -> HashMap<String, NotchProof> {
    let mut out = HashMap::new();
    if !threads.iter().any(|t| !t.trim().is_empty()) { return out }
    let all = bindings.all();
    let islands = root.all_shared();
    let mut near_by_thread: HashMap<&str, Vec<&(String, super::binding::Binding)>> = HashMap::with_capacity(all.len());
    for entry in &all {
        near_by_thread.entry(entry.1.thread.trim()).or_default().push(entry);
    }
    let mut followers_by_thread: HashMap<&str, Vec<&(String, Arc<Map<String, Value>>)>> = HashMap::with_capacity(islands.len());
    let mut by_id: HashMap<&str, &Arc<Map<String, Value>>> = HashMap::with_capacity(islands.len());
    for entry in &islands {
        by_id.insert(entry.0.as_str(), &entry.1);
        if let Some(t) = thread_of(&entry.1) {
            followers_by_thread.entry(t.trim()).or_default().push(entry);
        }
    }
    for thread in threads.iter().filter(|t| !t.trim().is_empty()) {
        out.insert(thread.clone(), proof_indexed(root, &near_by_thread, &followers_by_thread, &by_id, thread));
    }
    out
}

fn proof_indexed(
    root: &Root,
    near_by_thread: &HashMap<&str, Vec<&(String, super::binding::Binding)>>,
    followers_by_thread: &HashMap<&str, Vec<&(String, Arc<Map<String, Value>>)>>,
    by_id: &HashMap<&str, &Arc<Map<String, Value>>>,
    thread: &str,
) -> NotchProof {
    use NotchProof::*;
    if thread != thread.trim() { return Private }
    // Bindings and islands that name the thread, padded or not: a padded one is never the same proof.
    let near = near_by_thread.get(thread).map_or(&[][..], Vec::as_slice);
    let followers = followers_by_thread.get(thread).map_or(&[][..], Vec::as_slice);
    let private = |o: &Map<String, Value>| super::surface::nested(o) || super::plan::hidden(o)
        || o.get(super::surface::KEPT_HIDDEN_KEY).and_then(Value::as_bool) == Some(true);
    let [(id, b)] = near else {
        if !near.is_empty() { return Private }
        // Unbound: closed, unless an island still follows the thread (a stale or re-made one): unsure.
        return match followers { [] => Absent, f if f.iter().any(|(_, o)| private(o)) => Private, _ => Unavailable };
    };
    let safe = super::files::safe_id(id);
    if b.thread != thread || followers.iter().any(|(i, _)| *i != safe) { return Private }
    let looked_up;
    let o: &Map<String, Value> = match by_id.get(safe.as_str()) {
        Some(cached) => cached.as_ref(),
        None => match root.read_shared(id) {
            Some(loaded) => { looked_up = loaded; looked_up.as_ref() }
            None => return if followers.is_empty() { Unavailable } else { Private },
        },
    };
    if thread_of(o) != Some(thread) || private(o) || b.direct == Some(false) || !crate::remote_jobs::is_job(id, o) { return Private }
    if b.direct != Some(true) { return Unavailable }
    match o.get("title").and_then(Value::as_str) {
        Some(t) if !t.is_empty() && t == t.trim() && !t.contains(['\n', '\r']) => Public(t.to_owned()),
        _ => Private,
    }
}

/// The thread a job island follows (`"thread": {"id": …}` or a plain id).
pub fn thread_of(o: &Map<String, Value>) -> Option<&str> {
    match o.get("thread") {
        Some(Value::Object(t)) => t.get("id").and_then(Value::as_str),
        Some(Value::String(t)) => Some(t.as_str()),
        _ => None,
    }.filter(|t| !t.trim().is_empty())
}

/// Whether the island agent may (re)name this island: its title is code's placeholder or the island agent's own, or
/// one Heimdall gave it for work the thread has since moved on from: `asked_at`, when the thread's newest follow-up
/// arrived, is after the name's `titleAt` (a name without one, from a re-made island or an older build, counts as
/// given before any follow-up). An island older than `titleBy` counts as a placeholder only when its title is what
/// the task title gives (`binding::job_title`, `unique_job_title`'s numbered form) or names nothing.
pub fn worker_may_name(o: &Map<String, Value>, task: &str, asked_at: Option<f64>) -> bool {
    let title = o.get("title").and_then(Value::as_str).unwrap_or("").trim();
    match o.get("titleBy").and_then(Value::as_str) {
        // names1215: a pinned name holds through every update and every new run.
        Some(BY_PINNED) => false,
        Some(BY_AGENT) => asked_at.is_some_and(|m| o.get(TITLE_AT).and_then(Value::as_f64).is_none_or(|t| m > t)),
        Some(_) => true,
        None => {
            if crate::island_agent::placeholder_title(title) { return true }
            if task.trim().is_empty() { return false }
            let derived = super::binding::job_title(task);
            let numbered = title.rsplit_once(' ').is_some_and(|(head, n)| n.chars().all(|c| c.is_ascii_digit()) && derived.starts_with(head));
            title.eq_ignore_ascii_case(&derived) || numbered || title.eq_ignore_ascii_case(&old_job_title(task))
        }
    }
}

/// The placeholder rule before 11 Nov (the head before a short colon, else the first three words), so islands made by
/// an older build are still recognized as placeholders.
fn old_job_title(task: &str) -> String {
    let t = task.split(" [heimdall:").next().unwrap_or(task).trim();
    if let Some((head, _)) = t.split_once(':') {
        let n = head.split_whitespace().count();
        if (1..=3).contains(&n) { return head.trim().to_owned() }
    }
    t.split(':').next().unwrap_or(t).split([',', '(', ';']).next().unwrap_or("").split_whitespace().take(3).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_kept_per_thread_and_only_the_agents_and_workers() {
        let d = tempfile::tempdir().unwrap();
        let root = Root(d.path().to_path_buf());
        remember(&root, "th", "Heimdall bench", BY_TASK);
        assert_eq!(named(&root, "th"), None, "a placeholder is never kept");
        remember(&root, "th", "Office hardware page", BY_AGENT);
        assert_eq!(named(&root, "th"), Some(("Office hardware page".into(), "agent".into())));
        remember(&root, "th", "AI hardware website", BY_WORKER);
        assert_eq!(named(&root, "th").unwrap().0, "AI hardware website");
        assert_eq!(named(&root, "other"), None);
    }

    #[test]
    fn the_worker_names_placeholders_and_its_own_titles_never_the_agents() {
        let o = |v: Value| v.as_object().unwrap().clone();
        let task = "Rebuild the office AI hardware page (Opus 5.5, same brief)";
        assert!(worker_may_name(&o(json!({"title": "Office AI hardware", "titleBy": "task"})), task, None));
        assert!(worker_may_name(&o(json!({"title": "Hardware page", "titleBy": "worker"})), task, None));
        assert!(!worker_may_name(&o(json!({"title": "AI hardware website", "titleBy": "agent", "titleAt": 100.0})), task, Some(90.0)));
        // Islands an older build made: the old derived title is a placeholder; anything else is someone's name.
        assert!(worker_may_name(&o(json!({"title": "Rebuild the office"})), task, None));
        assert!(worker_may_name(&o(json!({"title": "Report"})), "Report: how to build a Heimdall benchmark", None));
        assert!(worker_may_name(&o(json!({"title": "Task 2"})), "", None));
        assert!(!worker_may_name(&o(json!({"title": "AI hardware website"})), task, None));
    }

    /// names1215: a pinned name holds through new work, newer follow-ups and a re-made island.
    #[test]
    fn a_pinned_name_is_never_the_island_agents_to_change() {
        let o = |v: Value| v.as_object().unwrap().clone();
        let pinned = o(json!({"title": "Training · Jarvis & mmBERT", "titleBy": "pinned", "titleAt": 1000.0}));
        for asked in [None, Some(900.0), Some(1100.0), Some(1e12)] {
            assert!(!worker_may_name(&pinned, "Decider V10 plan", asked), "{asked:?}");
        }
        let d = tempfile::tempdir().unwrap();
        let root = Root(d.path().to_path_buf());
        remember(&root, "th", "Training · Jarvis & mmBERT", BY_PINNED);
        assert_eq!(named(&root, "th"), Some(("Training · Jarvis & mmBERT".into(), "pinned".into())));
    }

    /// names1215: the notch's public name is the one exactly bound, T3-verified direct, shown job island's exact title;
    /// held-back, hidden, ambiguous, mismatched, padded, non-job or unverified proof names nothing, and a kept name
    /// (`titles.json`) is never a public one.
    #[test]
    fn the_public_title_is_the_exactly_bound_islands() {
        use NotchProof::*;
        let d = tempfile::tempdir().unwrap();
        let root = Root(d.path().join("FloatingIslands"));
        let b = super::super::binding::Bindings::load(None);
        let put = |id: &str, v: Value| root.put(id, v.as_object().unwrap()).unwrap();
        let proof = |t: &str| public_proofs(&root, &b, &[t.to_owned()]).remove(t);
        put("task-mail", json!({"title": "Mail sync", "state": "running", "thread": {"id": "mcp:1"}}));
        b.bind("task-mail", "mcp:1");
        assert_eq!(proof("mcp:1"), Some(Unavailable), "bound but never verified direct: no name, nothing revoked");
        b.set_direct("task-mail", true);
        assert_eq!(public_title(&root, &b, "mcp:1").as_deref(), Some("Mail sync"));
        let both = public_proofs(&root, &b, &["mcp:1".into(), "mcp:9".into()]);
        assert_eq!((both["mcp:1"].clone(), both["mcp:9"].clone()), (Public("Mail sync".into()), Absent));
        assert_eq!(public_title(&root, &b, "mcp:1x"), None, "never a prefix or a near id");
        assert_eq!(proof(" mcp:1"), Some(Private), "a padded id is never the thread");
        assert_eq!(proof(""), None);
        // Held back as a nested or unverified worker's, or hidden: private.
        put("task-mail", json!({"hidden": true, "unverifiedWorker": true}));
        assert_eq!(proof("mcp:1"), Some(Private));
        put("task-mail", json!({"unverifiedWorker": null}));
        assert_eq!(proof("mcp:1"), Some(Private), "hidden alone");
        put("task-mail", json!({"hidden": null, "hiddenBeforeWorker": true}));
        assert_eq!(proof("mcp:1"), Some(Private));
        put("task-mail", json!({"hiddenBeforeWorker": null}));
        assert_eq!(proof("mcp:1"), Some(Public("Mail sync".into())));
        // A padded, empty or multi-line title: private.
        for t in [" Mail sync", "Mail sync\n", "", "Mail\nsync"] {
            put("task-mail", json!({"title": t}));
            assert_eq!(proof("mcp:1"), Some(Private), "{t:?}");
        }
        put("task-mail", json!({"title": null}));
        assert_eq!(proof("mcp:1"), Some(Private), "no title");
        put("task-mail", json!({"title": "Mail sync"}));
        // A non-job island bound to the thread (a note or viewer): private.
        put("task-mail", json!({"preset": "note"}));
        assert_eq!(proof("mcp:1"), Some(Private));
        put("task-mail", json!({"preset": null}));
        // T3 confirmed the thread nested: private, even before the island is hidden.
        b.set_direct("task-mail", false);
        assert_eq!(proof("mcp:1"), Some(Private));
        b.set_direct("task-mail", true);
        // The binding names a thread the island no longer follows (the island reused for another thread).
        put("task-mail", json!({"thread": {"id": "mcp:2"}}));
        assert_eq!(proof("mcp:1"), Some(Private));
        put("task-mail", json!({"thread": {"id": "mcp:1 "}}));
        assert_eq!(proof("mcp:1"), Some(Private), "a padded island thread");
        put("task-mail", json!({"thread": {"id": "mcp:1"}}));
        assert_eq!(proof("mcp:1"), Some(Public("Mail sync".into())));
        // Two islands on one thread, bound or not: ambiguous.
        put("task-mail-2", json!({"title": "Mail again", "state": "running", "thread": {"id": "mcp:1"}}));
        assert_eq!(proof("mcp:1"), Some(Private), "an unbound second island");
        b.bind("task-mail-2", "mcp:1");
        b.set_direct("task-mail-2", true);
        assert_eq!(proof("mcp:1"), Some(Private));
        b.unbind("task-mail-2");
        root.remove("task-mail-2").unwrap();
        // A padded binding beside the exact one: ambiguous.
        b.bind("task-other", " mcp:1");
        assert_eq!(proof("mcp:1"), Some(Private));
        b.unbind("task-other");
        // Closed by hand: its file goes first (unavailable), then its binding (absent). The kept name is no proof.
        root.remove("task-mail").unwrap();
        assert_eq!(proof("mcp:1"), Some(Unavailable));
        b.unbind("task-mail");
        remember(&root, "mcp:1", "Mail cleanup", BY_WORKER);
        assert_eq!(proof("mcp:1"), Some(Absent));
        assert_eq!(public_title(&root, &b, "mcp:1"), None);
        // An unbound island still following the thread: unsure; a hidden one: private.
        put("task-stale", json!({"title": "Mail sync", "state": "done", "thread": {"id": "mcp:1"}}));
        assert_eq!(proof("mcp:1"), Some(Unavailable));
        put("task-stale", json!({"hidden": true}));
        assert_eq!(proof("mcp:1"), Some(Private));
    }

    /// Bug note 2026-12-12T15-17-44: "mmBERT install", named by Heimdall, stayed while the thread moved on to the 0.2.2
    /// release. Heimdall's name holds for the work it was given for; a follow-up sent after it frees it.
    #[test]
    fn heimdalls_name_frees_when_the_thread_is_sent_new_work() {
        let o = |v: Value| v.as_object().unwrap().clone();
        let task = "Heimdall app: install staged Heimdall T3 now";
        let named = o(json!({"title": "mmBERT install", "titleBy": "agent", "titleAt": 1000.0}));
        assert!(!worker_may_name(&named, task, None), "no follow-up: Heimdall's name stays");
        assert!(!worker_may_name(&named, task, Some(900.0)), "a follow-up before the name: it stays");
        assert!(worker_may_name(&named, task, Some(1100.0)), "new work after the name: the island agent renames it");
        let old = o(json!({"title": "mmBERT install", "titleBy": "agent"}));
        assert!(!worker_may_name(&old, task, None));
        assert!(worker_may_name(&old, task, Some(5.0)), "a name without titleAt counts as older than any follow-up");
    }

    /// Reference implementation of the pre-v2 per-thread uncached `public_proofs` path, used to verify exact output
    /// parity and count old vs new full disk reads on identical 100-worker workloads.
    fn old_uncached_public_proofs(root: &Root, bindings: &super::super::binding::Bindings, threads: &[String]) -> HashMap<String, NotchProof> {
        use NotchProof::*;
        let all = bindings.all();
        let read_all_uncached = || -> Vec<(String, Map<String, Value>)> {
            let mut out = Vec::new();
            let Ok(dir) = std::fs::read_dir(root.islands()) else { return out };
            for e in dir.flatten() {
                let p = e.path();
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if name.starts_with('.') || p.extension().and_then(|x| x.to_str()) != Some("json") { continue }
                if let (Some(id), Some(o)) = (p.file_stem().and_then(|s| s.to_str()), super::super::files::read_object_uncached(&p)) {
                    out.push((id.to_string(), o));
                }
            }
            out.sort_by(|a, b| a.0.cmp(&b.0));
            out
        };
        let mut out = HashMap::new();
        for thread in threads.iter().filter(|t| !t.trim().is_empty()) {
            let islands = read_all_uncached();
            let p = if thread != thread.trim() {
                Private
            } else {
                let near: Vec<&(String, super::super::binding::Binding)> = all.iter().filter(|(_, b)| b.thread.trim() == thread).collect();
                let followers: Vec<&(String, Map<String, Value>)> = islands.iter().filter(|(_, o)| thread_of(o).is_some_and(|t| t.trim() == thread)).collect();
                let private = |o: &Map<String, Value>| super::super::surface::nested(o) || super::super::plan::hidden(o)
                    || o.get(super::super::surface::KEPT_HIDDEN_KEY).and_then(Value::as_bool) == Some(true);
                match near.as_slice() {
                    [(id, b)] => {
                        if b.thread != *thread || followers.iter().any(|(i, _)| *i != super::super::files::safe_id(id)) {
                            Private
                        } else if let Some(o) = super::super::files::read_object_uncached(&root.file(id)) {
                            if thread_of(&o) != Some(thread.as_str()) || private(&o) || b.direct == Some(false) || !crate::remote_jobs::is_job(id, &o) {
                                Private
                            } else if b.direct != Some(true) {
                                Unavailable
                            } else {
                                match o.get("title").and_then(Value::as_str) {
                                    Some(t) if !t.is_empty() && t == t.trim() && !t.contains(['\n', '\r']) => Public(t.to_owned()),
                                    _ => Private,
                                }
                            }
                        } else if followers.is_empty() {
                            Unavailable
                        } else {
                            Private
                        }
                    }
                    _ if !near.is_empty() => Private,
                    _ => match followers.as_slice() {
                        [] => Absent,
                        f if f.iter().any(|(_, o)| private(o)) => Private,
                        _ => Unavailable,
                    },
                }
            };
            out.insert(thread.clone(), p);
        }
        out
    }

    #[test]
    fn one_hundred_direct_workers_do_one_cold_read_each() {
        use super::super::files::take_full_reads;
        let d = tempfile::tempdir().unwrap();
        let root = Root(d.path().join("FloatingIslands"));
        let b = super::super::binding::Bindings::load(None);
        let mut threads = Vec::new();
        for i in 0..100 {
            let id = format!("task-w{i:03}");
            let t = format!("mcp:w{i:03}");
            root.put(&id, json!({"title":format!("Worker {i}"), "state":"running", "thread":{"id":t}}).as_object().unwrap()).unwrap();
            b.bind(&id, &t);
            b.set_direct(&id, true);
            threads.push(t);
        }
        take_full_reads();
        let expected = old_uncached_public_proofs(&root, &b, &threads);
        let before = take_full_reads();
        assert_eq!(expected.len(), 100);
        assert!(expected.values().all(|v| matches!(v, NotchProof::Public(_))));
        assert_eq!(public_proofs(&root, &b, &threads), expected);
        let cold = take_full_reads();
        assert_eq!((before, cold), (10100, 100));
        assert!(before >= 100 * cold);
        assert_eq!(public_proofs(&root, &b, &threads), expected);
        assert_eq!(take_full_reads(), 0);
    }

    #[test]
    fn public_proofs_mixed_batch_matches_uncached_results_and_bounds_reads() {
        use super::super::files::take_full_reads;
        use NotchProof::*;
        let d = tempfile::tempdir().unwrap();
        let root = Root(d.path().join("FloatingIslands"));
        let b = super::super::binding::Bindings::load(None);
        let put = |id: &str, v: Value| root.put(id, v.as_object().unwrap()).unwrap();

        let mut threads: Vec<String> = Vec::with_capacity(100);
        // 90 normal public direct jobs.
        for i in 0..90 {
            let id = format!("task-w{i:03}");
            let t = format!("mcp:w{i:03}");
            put(&id, json!({"title": format!("Worker {i}"), "state": "running", "thread": {"id": t}}));
            b.bind(&id, &t);
            b.set_direct(&id, true);
            threads.push(t);
        }
        // 10 diverse edge cases covering privacy, dot-prefix, missing/deleted, unverified, padded, non-job, absent.
        put("task-hidden", json!({"title": "Hidden job", "hidden": true, "state": "running", "thread": {"id": "mcp:hidden"}}));
        b.bind("task-hidden", "mcp:hidden"); b.set_direct("task-hidden", true); threads.push("mcp:hidden".into());

        put("task-nested", json!({"title": "Nested job", "unverifiedWorker": true, "state": "running", "thread": {"id": "mcp:nested"}}));
        b.bind("task-nested", "mcp:nested"); b.set_direct("task-nested", true); threads.push("mcp:nested".into());

        put("task-unver", json!({"title": "Unverified job", "state": "running", "thread": {"id": "mcp:unver"}}));
        b.bind("task-unver", "mcp:unver"); threads.push("mcp:unver".into());

        put("task-note", json!({"title": "Note island", "preset": "note", "thread": {"id": "mcp:note"}}));
        b.bind("task-note", "mcp:note"); b.set_direct("task-note", true); threads.push("mcp:note".into());

        put("task-pad", json!({"title": " Padded title", "state": "running", "thread": {"id": "mcp:pad"}}));
        b.bind("task-pad", "mcp:pad"); b.set_direct("task-pad", true); threads.push("mcp:pad".into());

        put(".task-dot", json!({"title": "Dot job", "state": "running", "thread": {"id": "mcp:dot"}}));
        b.bind(".task-dot", "mcp:dot"); b.set_direct(".task-dot", true); threads.push("mcp:dot".into());

        b.bind("task-gone", "mcp:gone"); b.set_direct("task-gone", true); threads.push("mcp:gone".into());
        threads.push("mcp:absent".into());
        threads.push(" mcp:w000".into());
        threads.push("mcp:second-absent".into());
        threads.push("".into());
        assert_eq!(threads.len(), 101);

        // 1. Cold pass: old uncached per-thread pattern vs new batched+indexed+cached `public_proofs`.
        take_full_reads();
        let old_cold = old_uncached_public_proofs(&root, &b, &threads);
        let old_reads = take_full_reads();
        let new_cold = public_proofs(&root, &b, &threads);
        let new_cold_reads = take_full_reads();
        assert_eq!(old_cold.len(), 100);
        eprintln!("PROOF_COUNTS unique={} old={old_reads} cold={new_cold_reads}",old_cold.len());
        assert_eq!(new_cold, old_cold);
        threads.push("mcp:w001".into()); // also check duplicate input on warm reads
        assert_eq!(new_cold["mcp:w000"], Public("Worker 0".into()));
        assert_eq!(new_cold["mcp:hidden"], Private);
        assert_eq!(new_cold["mcp:nested"], Private);
        assert_eq!(new_cold["mcp:unver"], Unavailable);
        assert_eq!(new_cold["mcp:note"], Private);
        assert_eq!(new_cold["mcp:pad"], Private);
        assert_eq!(new_cold["mcp:dot"], Public("Dot job".into()));
        assert_eq!(new_cold["mcp:gone"], Unavailable);
        assert_eq!(new_cold["mcp:absent"], Absent);
        assert_eq!(new_cold[" mcp:w000"], Private);
        assert!(!new_cold.contains_key(""));
        // A padded id does not read a bound file. Count the actual attempts
        // including the missing file, instead of rounding the ratio to 100.
        assert_eq!(old_reads, 100 * 95 + 97);
        assert_eq!(new_cold_reads, 96);

        // 2. Warm steady-state pass: 0 full reads, exact parity.
        let new_warm = public_proofs(&root, &b, &threads);
        assert_eq!(take_full_reads(), 0);
        assert_eq!(new_warm, old_cold);

        // 3. Single-island rename on 1 of 100 workers: 1 full read, exact parity.
        put("task-w042", json!({"title": "Worker 42 renamed"}));
        take_full_reads();
        let new_rename = public_proofs(&root, &b, &threads);
        assert_eq!(take_full_reads(), 1);
        let old_rename = old_uncached_public_proofs(&root, &b, &threads);
        take_full_reads();
        assert_eq!(new_rename, old_rename);
        assert_eq!(new_rename["mcp:w042"], Public("Worker 42 renamed".into()));

        // 4. Privacy transition (hide one island): 1 full read, flips to Private.
        put("task-w010", json!({"hidden": true}));
        take_full_reads();
        let new_priv = public_proofs(&root, &b, &threads);
        assert_eq!(take_full_reads(), 1);
        assert_eq!(new_priv["mcp:w010"], Private);
        assert_eq!(new_priv, old_uncached_public_proofs(&root, &b, &threads));
        take_full_reads();

        // 5. External file deletion: 0 full reads, flips to Unavailable.
        std::fs::remove_file(root.file("task-w020")).unwrap();
        take_full_reads();
        let new_del = public_proofs(&root, &b, &threads);
        assert_eq!(take_full_reads(), 0);
        assert_eq!(new_del["mcp:w020"], Unavailable);
        assert_eq!(new_del, old_uncached_public_proofs(&root, &b, &threads));
        take_full_reads();

        // 6. Binding change (direct -> false, unbind): 0 full reads, exact parity.
        b.set_direct("task-w030", false);
        b.unbind("task-w020");
        take_full_reads();
        let new_bind = public_proofs(&root, &b, &threads);
        assert_eq!(take_full_reads(), 0);
        assert_eq!(new_bind["mcp:w030"], Private);
        assert_eq!(new_bind["mcp:w020"], Absent);
        assert_eq!(new_bind, old_uncached_public_proofs(&root, &b, &threads));
        take_full_reads();

        // 7. Transient corrupt JSON read is not cached and recovers once fixed.
        std::fs::write(root.file("task-w050"), "{corrupt").unwrap();
        take_full_reads();
        let new_corrupt = public_proofs(&root, &b, &threads);
        // `all_shared` tries once (1) and `proof_indexed` fallback retries once (1) -> 2 full reads, 0 for the other 99.
        assert_eq!(take_full_reads(), 2);
        assert_eq!(new_corrupt["mcp:w050"], Unavailable);
        assert_eq!(new_corrupt, old_uncached_public_proofs(&root, &b, &threads));
        put("task-w050", json!({"title": "Worker 50 recovered", "state": "running", "thread": {"id": "mcp:w050"}}));
        take_full_reads();
        let new_rec = public_proofs(&root, &b, &threads);
        assert_eq!(take_full_reads(), 1);
        assert_eq!(new_rec["mcp:w050"], Public("Worker 50 recovered".into()));
    }
}
