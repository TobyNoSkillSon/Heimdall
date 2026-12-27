//! Only the workers the relay manages directly reach Toby (Toby, 14 Dec 18:10): no nested job, child report, notice,
//! count, helper name or completion alert on the Mac islands or the phone. A worker's own delegated jobs and
//! sub-agents are its business; its island keeps its real status (working while they work, its background work) and
//! names none of them.
//!
//! The one source is T3's record of ancestry (`t3::Workers::worker_surface`, `check_worker_surface`): `Some(true)` a
//! worker the relay manages directly (a relay-delegated job, a crewmate), `Some(false)` confirmed nested (a child of a
//! worker, at any depth), `None` unknown. Nothing here guesses from a title or an id.
//!
//! - The task hook (`live::binding_loop`) makes a job island and the phone's `task` frame only for `Some(true)`; an
//!   unknown thread is checked once more, asynchronously, and gets them only if that says `Some(true)`.
//! - At startup, before the helper draws its first frame (`hold_stale`, from `live::start`), every bound island whose
//!   thread was never verified is held back hidden (`hidden` plus `UNVERIFIED_KEY`), and one confirmed nested is
//!   hidden (`NESTED_KEY`); one verified direct, or proved top level, stays as it was. No T3 is asked then.
//! - Each sync (`binding::sync_one`, `follow_surface`) reads the bound thread's surface first. Confirmed nested: the
//!   island is hidden in place, never synced, retired, archived, reported or marked terminal; its file and binding
//!   stay. Unknown: followed when verified direct before or proved top level (`ThreadSource::top_level`, a thread the
//!   relay follows explicitly), so a parent's status never freezes on a slow lookup or an outage; otherwise held back
//!   hidden, untouched, until a real verdict shows it again. Nothing held back is ended or removed.
//! - An island already hidden (Toby closed it, Show Islands, another part) keeps `hidden` when this module lets it go
//!   (`KEPT_HIDDEN_KEY`). An island with no thread is never bound, so never held back.
//! - A parent's band draws no helper rows and no counts (`parent_band`); its stage and working state stay.
//!
//! Other readers (the phone's job list, notices) ask `worker_surface(thread)` and skip islands `nested`.
//! Availability: `worker_surface` answers once the agent's binding loop has started (`set_workers`, in
//! `live::binding_loop`) and while those T3 workers live; before that, in replays, lab modes and tests, and on a failed
//! read, it answers `None` (unknown), which a reader must never treat as direct.

use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex, Weak};

/// Set on a nested worker's island hidden in place, beside `hidden: true`: who hid it, so only this module shows it
/// again and other parts (Retire, the guarantee) leave it alone.
pub const NESTED_KEY: &str = "nestedWorker";
/// Set instead of `NESTED_KEY` on an island held back because its thread was never verified (`hold`).
pub const UNVERIFIED_KEY: &str = "unverifiedWorker";
/// Set when the island was already hidden as this module held it back: shown again, it stays hidden.
pub const KEPT_HIDDEN_KEY: &str = "hiddenBeforeWorker";

static WORKERS: Mutex<Option<Weak<t3::Workers>>> = Mutex::new(None);

/// The T3 workers `worker_surface` asks, for as long as they live (held weakly: the workers own the hooks that read it).
pub(crate) fn set_workers(w: &Arc<t3::Workers>) {
    *WORKERS.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::downgrade(w));
}

fn workers() -> Option<Arc<t3::Workers>> {
    WORKERS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(Weak::upgrade)
}

/// pins1215: the crew store's word on `thread`, read from the store attached to these very workers
/// (`t3::Workers::crew_record`): no workers, no crew attached, a foreign store or an unreadable one is no word
/// (`Proof::Unknown`), never a guess either way.
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn crew_proof(thread: &str) -> super::names::Proof {
    use super::names::Proof;
    let Some(w) = workers() else { return Proof::Unknown };
    if w.crew().is_none() { return Proof::Unknown }
    match w.crew_record(thread) {
        Ok(Some((name, true))) => Proof::Mate(name),
        Ok(Some((_, false))) => Proof::Unknown,
        Ok(None) => Proof::NotCrew,
        Err(e) => { eprintln!("islands: crew record of {thread} not read: {e:#}"); Proof::Unknown }
    }
}

/// A surface read, an error as unknown (logged).
pub fn read(r: anyhow::Result<Option<bool>>, thread: &str) -> Option<bool> {
    match r {
        Ok(v) => v,
        Err(e) => { eprintln!("islands: ancestry of thread {thread} unknown: {}", super::short_error(&e)); None }
    }
}

/// Whether `thread` is a worker the relay manages directly: `Some(true)` yes, `Some(false)` nested under another
/// worker, `None` unknown (no T3 workers yet, a replay or test, or a failed read). From T3's cached record, no call.
pub(crate) fn worker_surface(thread: &str) -> Option<bool> {
    let w = workers()?;
    read(w.worker_surface(thread), thread)
}

/// `worker_surface`, asking T3 when its record does not know.
pub(crate) async fn check_worker_surface(thread: &str) -> Option<bool> {
    let w = workers()?;
    match read(w.worker_surface(thread), thread) {
        Some(v) => Some(v),
        None => read(w.check_worker_surface(thread).await, thread),
    }
}

fn flag(o: &Map<String, Value>, k: &str) -> bool { o.get(k).and_then(Value::as_bool) == Some(true) }

/// An island this module holds back hidden in place: a nested worker's, or one whose thread is not verified yet.
/// Every reader (Retire, the guarantee, the phone) treats both as not Toby's.
pub fn nested(o: &Map<String, Value>) -> bool { flag(o, NESTED_KEY) || flag(o, UNVERIFIED_KEY) }

/// Hidden in place with `key`, nothing else written (no state, stage or end); one already hidden by someone else
/// keeps that (`KEPT_HIDDEN_KEY`). Returns whether it changed.
fn hide_with(o: &mut Map<String, Value>, key: &str, other: &str) -> bool {
    let before = o.clone();
    if !nested(o) && flag(o, "hidden") { o.insert(KEPT_HIDDEN_KEY.into(), json!(true)); }
    o.insert("hidden".into(), json!(true));
    o.insert(key.into(), json!(true));
    o.remove(other);
    *o != before
}

/// Hides a confirmed nested worker's island in place (`NESTED_KEY`). Returns whether it changed.
pub fn hide(o: &mut Map<String, Value>) -> bool { hide_with(o, NESTED_KEY, UNVERIFIED_KEY) }

/// Holds back an island whose thread is not verified (`UNVERIFIED_KEY`); one confirmed nested stays so. Returns
/// whether it changed.
pub fn hold(o: &mut Map<String, Value>) -> bool {
    if flag(o, NESTED_KEY) { return hide(o) }
    hide_with(o, UNVERIFIED_KEY, NESTED_KEY)
}

/// Shows again an island this module held back (its thread verified); one that was hidden before stays hidden, and
/// any other hidden island is left alone.
pub fn unhide(o: &mut Map<String, Value>) -> bool {
    if !nested(o) { return false }
    o.remove(NESTED_KEY);
    o.remove(UNVERIFIED_KEY);
    if o.remove(KEPT_HIDDEN_KEY).is_none() { o.remove("hidden"); }
    true
}

/// A T3 thread shell (`t3_thread_read`'s `thread`) as `ThreadSource::top_level` reads it: `Some(true)` no parent and
/// not a sub-agent, `Some(false)` it has one, `None` no shell.
pub fn top_level_of(shell: &Value) -> Option<bool> {
    let shell = shell.as_object()?;
    let parent = shell.get("parentThreadId").and_then(Value::as_str).is_some_and(|p| !p.is_empty());
    Some(!parent && shell.get("relationshipToParent").and_then(Value::as_str) != Some("subagent"))
}

/// At startup, before the helper draws (`live::start`): every island naming a thread is bound (`binding::adopt`), and
/// each bound one not verified direct nor proved top level is held back, a confirmed nested one hidden. Ancestry is
/// unknown until the agent's T3 workers start; the first sync passes show again what they verify. Returns how many
/// islands it hid.
pub fn hold_stale(root: &super::files::Root, bindings: &super::binding::Bindings) -> usize {
    super::binding::adopt(root, bindings);
    let mut n = 0;
    for (island, b) in bindings.all() {
        let f: fn(&mut Map<String, Value>) -> bool = match b.direct {
            Some(true) => continue,
            _ if b.top_level => continue,
            Some(false) => hide,
            None => hold,
        };
        match root.patch(&island, |o| if f(o) { n += 1 }) {
            Ok(_) => {}
            Err(e) => eprintln!("islands: '{island}' not held back at start: {}", super::short_error(&e)),
        }
    }
    n
}

/// A parent's band as Toby sees it: no helper rows (their names) and no counts; segments, state and `working` stay.
pub fn parent_band(band: &mut Value) {
    if let Some(b) = band.as_object_mut() {
        if b.contains_key("helpers") { b.insert("helpers".into(), json!([])); }
        b.remove("counts");
    }
}

/// Logged once per thread while its ancestry stays unknown (no line per pass).
pub fn unknown_once(thread: &str) -> bool {
    static SEEN: Mutex<std::collections::BTreeSet<String>> = Mutex::new(std::collections::BTreeSet::new());
    SEEN.lock().unwrap_or_else(|e| e.into_inner()).insert(thread.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(v: Value) -> Map<String, Value> { v.as_object().unwrap().clone() }

    #[test]
    fn hiding_in_place_writes_only_the_two_keys_and_shows_only_what_it_hid() {
        let before = obj(json!({"state": "running", "stage": "Editing", "thread": "c", "parts": [{"type": "band", "code": true}]}));
        let mut o = before.clone();
        assert!(hide(&mut o));
        assert!(!hide(&mut o), "already hidden: no write");
        assert!(nested(&o) && o["hidden"] == true);
        for k in ["state", "stage", "thread", "parts"] { assert_eq!(o[k], before[k], "{k} untouched: no false end") }
        assert!(unhide(&mut o));
        assert_eq!(o, before);
        let mut closed = obj(json!({"hidden": true, "list": "goals"}));
        assert!(!unhide(&mut closed), "a list Toby closed stays closed");
        assert_eq!(closed["hidden"], true);
    }

    #[test]
    fn an_island_hidden_before_stays_hidden_when_let_go() {
        let before = obj(json!({"state": "running", "hidden": true, "thread": "c"}));
        for f in [hide as fn(&mut Map<String, Value>) -> bool, hold] {
            let mut o = before.clone();
            assert!(f(&mut o) && nested(&o) && o[KEPT_HIDDEN_KEY] == true);
            assert!(unhide(&mut o));
            assert_eq!(o, before, "Toby's hidden island stays hidden, no marker left");
        }
    }

    #[test]
    fn holding_back_never_softens_a_nested_verdict_and_a_verdict_replaces_the_hold() {
        let before = obj(json!({"state": "done", "stage": "Done", "thread": "c"}));
        let mut o = before.clone();
        assert!(hold(&mut o) && o[UNVERIFIED_KEY] == true && o.get(NESTED_KEY).is_none() && o["hidden"] == true);
        assert!(!hold(&mut o), "already held: no write");
        assert!(hide(&mut o) && o[NESTED_KEY] == true && o.get(UNVERIFIED_KEY).is_none());
        assert!(!hold(&mut o) && o[NESTED_KEY] == true, "confirmed nested stays nested through an unknown read");
        assert!(unhide(&mut o));
        assert_eq!(o, before);
    }

    #[test]
    fn a_thread_shell_is_top_level_only_without_a_parent() {
        assert_eq!(top_level_of(&json!({"threadId": "t", "title": "Notes"})), Some(true));
        assert_eq!(top_level_of(&json!({"parentThreadId": "", "relationshipToParent": null})), Some(true));
        assert_eq!(top_level_of(&json!({"parentThreadId": "p"})), Some(false));
        assert_eq!(top_level_of(&json!({"relationshipToParent": "subagent"})), Some(false));
        assert_eq!(top_level_of(&Value::Null), None);
    }

    #[test]
    fn a_parent_band_names_no_helper_and_counts_nothing_but_keeps_its_status() {
        let mut b = json!({"type": "band", "code": true, "state": "running", "working": 2, "segments": [{"title": "Sub-agents", "secs": 30}],
            "helpers": [{"id": "a", "title": "Fresh review", "state": "now"}], "counts": {"working": 2, "total": 3}});
        parent_band(&mut b);
        assert_eq!(b["helpers"], json!([]));
        assert!(b.get("counts").is_none());
        assert_eq!((b["working"].clone(), b["state"].clone(), b["segments"][0]["title"].clone()), (json!(2), json!("running"), json!("Sub-agents")));
    }

    #[test]
    fn an_error_is_unknown_never_direct() {
        assert_eq!(read(Err(anyhow::anyhow!("T3 down")), "t"), None);
        assert_eq!(read(Ok(Some(false)), "t"), Some(false));
        assert_eq!(read(Ok(None), "t"), None);
    }
}

#[cfg(test)]
#[path = "surface_tests.rs"]
mod sync_tests;
