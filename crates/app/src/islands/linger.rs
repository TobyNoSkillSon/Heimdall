//! Islands no thread is bound to, report islands and page viewers, leave by themselves. Bug note 2026-12-11T15-30-29
//! (Toby, 11 Dec 15:30: "those islands that are finished, like they just still cling there… I've been complaining
//! about this so many times… we need to figure out a proper… implementation of this"; again 12 Dec 17:42). `Retire`
//! walks bound islands only; a report island (`kept_report`) and a viewer are unbound, so nothing ever took them off:
//! the islands journal for 10 to 12 Dec shows report islands up 10 minutes to 16 hours and viewers up to a day, each
//! gone only when Toby clicked it away or asked Heimdall to. Toby's 11 Dec words replace his 30 Nov 12:49 rule for
//! report islands ("disappear only when I close them or I tell you to"): a finished job's island leaves by itself
//! shortly after its result was told, opened or not. Its file stays findable in Settled.
//!
//! One rule for both, counted per island by `Linger::tick` beside `Retire`:
//! - never while Toby has it open; closing it starts its clock again, and so does Heimdall showing it again (its file
//!   changed);
//! - a job island told while Toby could see it leaves with no report island (`Retire`); one that ended unseen or
//!   untold becomes its report island, which leaves `RESULT_GRACE` (counted while he could see it) after its result
//!   was told, else once he could have seen it closed for `REPORT_SHOWN_FOR` (the told time lives in memory, so after
//!   a restart only the shown time counts);
//! - a viewer leaves once Toby could have seen it closed and untouched for `VIEWER_IDLE`.
//! "Could have seen": islands not hidden and Toby's own input (hardware, not another agent's posted clicks) within
//! `PRESENT_WITHIN_S`, so a night away or hidden islands never clear the screen behind his back. Kept out: replies
//! he pulled out of the notch and viewers he placed by hand (`kind`).

use super::binding::{Bindings, RESULT_GRACE};
use super::files::Root;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;
use std::time::{Duration, SystemTime};

/// A report island whose result was never told (or whose told time a restart forgot) leaves after this long shown.
pub const REPORT_SHOWN_FOR: Duration = Duration::from_secs(10 * 60);
/// A page viewer closed and untouched this long, while Toby could see it, leaves.
pub const VIEWER_IDLE: Duration = Duration::from_secs(60 * 60);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind { Report, Viewer }

/// Which clock island `id` runs, if any. Kept out (fresh review): a reply Toby pulled out of the notch to keep
/// (`nudge::keep`, `reply-…`, `origin.from` "notch") and a viewer he placed by hand (a `position`, an `edgeY` or a side
/// other than right: the helper's own tidy rule never ages one either).
fn kind(id: &str, o: &Map<String, Value>) -> Option<Kind> {
    if super::kept_report::is_report(o) { return Some(Kind::Report) }
    if o.get("preset").and_then(Value::as_str) != Some("viewer") { return None }
    let kept = id.starts_with("reply-") || o.get("origin").and_then(|g| g.get("from")).and_then(Value::as_str) == Some("notch");
    let placed = ["position", "edgeY"].iter().any(|k| o.get(*k).is_some_and(|v| !v.is_null()))
        || o.get("side").and_then(Value::as_str).is_some_and(|s| s != "right");
    (!kept && !placed).then_some(Kind::Viewer)
}

/// Island ids a clock may concern, by name, so the plan lists (Goals, Settled: most of the folder's bytes) are not
/// parsed every tick: jobs and their reports are `task-…`, viewers `view-…`.
fn candidate(id: &str) -> bool { id.starts_with("task-") || id.starts_with("view-") }

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileSig {
    ino: u64,
    len: u64,
    modified: Option<SystemTime>,
}

fn file_sig(path: &std::path::Path) -> Option<FileSig> {
    let m = std::fs::metadata(path).ok()?;
    Some(FileSig { ino: m.ino(), len: m.len(), modified: m.modified().ok() })
}

fn fnv64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes { h ^= u64::from(*b); h = h.wrapping_mul(0x0000_0100_0000_01b3); }
    h
}

#[derive(Default)]
struct Clock {
    /// File metadata when last read: unchanged `(ino, len, modified)` skips reading, parsing and serializing.
    sig: Option<FileSig>,
    /// Hash of the raw file bytes when the clock started: Heimdall showing it again starts it over.
    hash: Option<u64>,
    /// Cached island classification and report metadata (recomputed only when the file changes).
    kind: Option<Kind>,
    report_thread: String,
    report_at: f64,
    shown: Duration,
    since_told: Option<Duration>,
}

/// Unbound islands' clocks, in memory.
#[derive(Default)]
pub struct Linger {
    clocks: BTreeMap<String, Clock>,
}

impl Linger {
    /// One tick of `dt`. `away`: every island is hidden or Toby is not at the Mac. Removes the islands that are due
    /// (under the folder's lock, only if unchanged meanwhile) and returns their ids.
    pub fn tick(&mut self, root: &Root, bindings: &Bindings, away: impl FnOnce()->bool, dt: Duration) -> Vec<String> {
        let ids: Vec<String> = root.ids().into_iter()
            .filter(|id| candidate(id) && bindings.get(id).is_none())
            .collect();
        self.clocks.retain(|id, _| ids.iter().any(|i| i == id));
        let mut eligible: Vec<(String, Kind, bool)> = Vec::new();
        for id in ids {
            let path = root.file(&id);
            let Some(sig) = file_sig(&path) else { self.clocks.remove(&id); continue };
            let c = self.clocks.entry(id.clone()).or_default();
            let mut changed = false;
            if c.sig != Some(sig) {
                let Ok(bytes) = std::fs::read(&path) else { self.clocks.remove(&id); continue };
                let hash = fnv64(&bytes);
                let Ok(Value::Object(o)) = serde_json::from_slice::<Value>(&bytes) else { self.clocks.remove(&id); continue };
                let k = kind(&id, &o);
                let r = o.get("report");
                let report_thread = r.and_then(|r| r.get("thread")).and_then(Value::as_str).unwrap_or("").to_owned();
                let report_at = r.and_then(|r| r.get("at")).and_then(Value::as_f64).unwrap_or(0.0);
                let content_changed = c.hash != Some(hash);
                c.sig = Some(sig);
                c.hash = Some(hash);
                c.kind = k;
                c.report_thread = report_thread;
                c.report_at = report_at;
                if content_changed {
                    c.shown = Duration::ZERO;
                    c.since_told = None;
                    changed = true;
                }
            }
            if let Some(k) = c.kind {
                eligible.push((id, k, changed));
            }
        }
        if eligible.is_empty() { return vec![] }
        let away = away();
        let screen = root.screen_state();
        let on_screen = screen.get("islands").and_then(Value::as_object);
        let mut gone = vec![];
        for (id, k, changed) in eligible {
            let here = on_screen.and_then(|m| m.get(&id));
            let open = here.and_then(|s| s.get("open")).and_then(Value::as_bool).unwrap_or(false);
            let shown = !away && here.is_some();
            let Some(c) = self.clocks.get_mut(&id) else { continue };
            if open {
                c.shown = Duration::ZERO;
                c.since_told = None;
                continue;
            }
            if changed { continue }
            if shown { c.shown += dt }
            let due = match k {
                Kind::Viewer => c.shown >= VIEWER_IDLE,
                Kind::Report => {
                    // Told after it became a report (`at` is whole seconds, taken just after), and counted only while
                    // Toby could see it: a result told to an empty room (a night job) is not heard, so the report
                    // waits for its ten minutes seen instead (fresh review).
                    if shown && bindings.told_at(&c.report_thread).is_some_and(|t| t >= c.report_at - 1.0) {
                        // The first tick it counts starts the grace, as `DoneClock` does.
                        match &mut c.since_told { Some(t) => *t += dt, None => c.since_told = Some(Duration::ZERO) }
                    }
                    c.since_told.is_some_and(|t| t >= RESULT_GRACE) || c.shown >= REPORT_SHOWN_FOR
                }
            };
            if !due { continue }
            let expected_hash = c.hash;
            let removed = root.locked(|| {
                let now_hash = std::fs::read(root.file(&id)).ok().map(|b| fnv64(&b));
                if now_hash != expected_hash { return Ok(false) }
                root.remove(&id)
            });
            if matches!(removed, Ok(true)) {
                let _ = std::fs::remove_file(super::tools::loaded_report_path(root, &id));
                gone.push(id.clone());
            }
            self.clocks.remove(&id);
        }
        gone
    }
}

#[cfg(test)]
#[path = "linger_tests.rs"]
mod tests;
