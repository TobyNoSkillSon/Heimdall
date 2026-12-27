//! Truthful state machine for a task island's header job controls (Stop and Pause/Play).
//!
//! Keeps local immediate feedback ("Stopping…") in sync with backend receipts (`jobControl`) and holds (`jobHold`)
//! across delayed responses, unrelated island rewrites, repeated taps, failures, retries, and timeouts.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::model::{j, Island};

/// Seconds before an unacknowledged local Stop click falls back to a recoverable retry state.
pub const STOP_TIMEOUT_SECS: f64 = 15.0;

/// How long a pending receipt Heimdall wrote (`jobControl.at`, epoch ms) may stand before the island stops trusting it:
/// past Heimdall's own queue grace (60 s) plus its T3 deadline (40 s), with room for a sync pass. Heimdall fails an
/// orphaned receipt itself; this covers it not running at all (review of bug note 2026-12-15T14-52-46).
pub const PENDING_RECEIPT_CAP_MS: u64 = 150_000;

/// Wall clock in epoch ms, which receipts' `at` uses.
pub fn wall_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

static REQUEST_SEQ: AtomicU64 = AtomicU64::new(1);

/// Whether the circular Pause/Play + Stop header controls show on this island.
/// Every expanded thread-bound ongoing job island (running, starting, waiting/paused, failed — everything except
/// settled `done`) shows them, including offline-fallback cards that have only a `band` part.
pub fn controls_visible(island: &Island, expanded: bool) -> bool {
    let is_job = ["task", "waiting", "result", "failed"].contains(&island.look());
    let has_band = island.parts().iter().any(|q| j::str(q.get("type")) == Some("band"));
    expanded && is_job && has_band && j::nonempty(island.raw.get("jobThread")).is_some() && island.state() != "done"
}

/// Which header control on a job island is being targeted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ControlKind {
    Stop,
    Toggle,
}

impl ControlKind {
    /// Tab / Left-Right focus order (left to right on the header: Pause/Play, then Stop).
    pub const ORDER: [ControlKind; 2] = [ControlKind::Toggle, ControlKind::Stop];

    pub fn next(current: Option<ControlKind>, reverse: bool) -> ControlKind {
        match (current, reverse) {
            (None, false) => ControlKind::Toggle,
            (None, true) => ControlKind::Stop,
            (Some(ControlKind::Toggle), false) => ControlKind::Stop,
            (Some(ControlKind::Stop), false) => ControlKind::Toggle,
            (Some(ControlKind::Stop), true) => ControlKind::Toggle,
            (Some(ControlKind::Toggle), true) => ControlKind::Stop,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiptStatus {
    Pending,
    Confirmed,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub action: String,
    pub request: Option<String>,
    pub status: ReceiptStatus,
    pub error: Option<String>,
    /// When Heimdall took the request (epoch ms), if it said.
    pub at: Option<u64>,
}

impl Receipt {
    /// A pending receipt older than `PENDING_RECEIPT_CAP_MS`: nothing is answering it any more.
    pub fn abandoned(&self, wall_now_ms: u64) -> bool {
        self.status == ReceiptStatus::Pending
            && self.at.is_some_and(|at| wall_now_ms.saturating_sub(at) >= PENDING_RECEIPT_CAP_MS)
    }

    /// Seconds until this pending receipt is abandoned, if it can be.
    pub fn abandons_in(&self, wall_now_ms: u64) -> Option<f64> {
        if self.status != ReceiptStatus::Pending {
            return None;
        }
        let end = self.at? + PENDING_RECEIPT_CAP_MS;
        (end > wall_now_ms).then(|| (end - wall_now_ms) as f64 / 1000.0)
    }
}

/// Truthful phase of the Stop control as shown to the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StopPhase {
    /// Ready to stop a running or paused job on a single click or keyboard press.
    Ready,
    /// Stop was requested and awaits backend confirmation; never claims "Stopped" yet.
    Stopping { request: Option<String> },
    /// Backend confirmed cancellation (`resumable` is true during the 90s undo window).
    Stopped { resumable: bool },
    /// Cancellation was not confirmed (backend error or timeout); clicking Stop retries immediately.
    Failed { error: Option<String> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TriggerResult {
    /// Emit a `jobControl` response to Heimdall.
    Send { action: &'static str, thread: String, request: String },
    /// Repeated click while a Stop is already in flight: show tactile acknowledgement, send no duplicate.
    AlreadyStopping,
    /// Stop is already confirmed: send no duplicate.
    AlreadyStopped,
    /// Control not applicable (missing thread, done job, or Toggle blocked while stopping).
    Ignored,
}

#[derive(Clone, Debug, PartialEq)]
struct Pending {
    action: String,
    request: String,
    thread: String,
    started: f64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LocalError {
    action: String,
    request: String,
    message: String,
}

#[derive(Clone, Debug)]
pub struct Tracker {
    pending: Option<Pending>,
    local_error: Option<LocalError>,
    timeout_secs: f64,
}

impl Default for Tracker {
    fn default() -> Self {
        Self::new(STOP_TIMEOUT_SECS)
    }
}

impl Tracker {
    pub fn new(timeout_secs: f64) -> Self {
        Self { pending: None, local_error: None, timeout_secs: timeout_secs.max(0.05) }
    }

    pub fn timeout_secs(&self) -> f64 {
        self.timeout_secs
    }

    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub fn pending_request(&self) -> Option<&str> {
        self.pending.as_ref().map(|p| p.request.as_str())
    }

    /// Remaining seconds until a pending local request times out, if any.
    pub fn remaining_timeout(&self, now: f64) -> Option<f64> {
        self.pending.as_ref().map(|p| (p.started + self.timeout_secs - now).max(0.0))
    }

    pub fn clear(&mut self) {
        self.pending = None;
        self.local_error = None;
    }

    /// Parse the optional `jobControl` receipt from an island JSON object.
    pub fn parse_receipt(island: &Island) -> Option<Receipt> {
        let obj = j::obj(island.raw.get("jobControl"))?;
        let action = j::nonempty(obj.get("action"))?.to_owned();
        let status = match j::str(obj.get("status"))? {
            "pending" => ReceiptStatus::Pending,
            "confirmed" => ReceiptStatus::Confirmed,
            "failed" => ReceiptStatus::Failed,
            _ => return None,
        };
        let request = j::nonempty(obj.get("request")).map(str::to_owned);
        let error = j::nonempty(obj.get("error")).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        let at = obj.get("at").and_then(serde_json::Value::as_u64);
        Some(Receipt { action, request, status, error, at })
    }

    /// Whether a Stop or Toggle click should be considered confirmed stopped by the island's fields.
    fn hold_mode(island: &Island) -> Option<&str> {
        j::nonempty(island.raw.get("jobHold"))
    }

    fn receipt_matches(receipt: &Receipt, pending: &Pending) -> bool {
        if receipt.action != pending.action {
            return false;
        }
        match receipt.request.as_deref() {
            Some(req) => req == pending.request,
            None => true,
        }
    }

    /// Compute the truthful visual phase of the Stop button, combining local pending/error state with the island JSON.
    pub fn stop_phase(&self, island: &Island, now: f64) -> StopPhase {
        if island.state() == "done" {
            return StopPhase::Stopped { resumable: false };
        }
        let receipt = Self::parse_receipt(island).map(abandon_stale);
        let hold = Self::hold_mode(island);
        let stop_failed_receipt = receipt.as_ref().filter(|r| r.action == "stop" && r.status == ReceiptStatus::Failed);

        if let Some(p) = self.pending.as_ref().filter(|p| p.action == "stop") {
            if let Some(r) = receipt.as_ref().filter(|r| Self::receipt_matches(r, p)) {
                return match r.status {
                    ReceiptStatus::Pending => StopPhase::Stopping { request: Some(p.request.clone()) },
                    ReceiptStatus::Confirmed => StopPhase::Stopped { resumable: hold != Some("stopped") },
                    ReceiptStatus::Failed => StopPhase::Failed { error: r.error.clone() },
                };
            }
            if matches!(hold, Some("stop" | "stopped")) && stop_failed_receipt.is_none() {
                return StopPhase::Stopped { resumable: hold == Some("stop") };
            }
            if now - p.started >= self.timeout_secs {
                return StopPhase::Failed { error: Some("No response".into()) };
            }
            return StopPhase::Stopping { request: Some(p.request.clone()) };
        }

        if let Some(err) = self.local_error.as_ref().filter(|e| e.action == "stop") {
            if let Some(r) = receipt.as_ref().filter(|r| r.action == "stop" && r.request.as_deref() == Some(err.request.as_str())) {
                if r.status == ReceiptStatus::Confirmed {
                    return StopPhase::Stopped { resumable: hold != Some("stopped") };
                }
            }
            if !matches!(hold, Some("stop" | "stopped")) || stop_failed_receipt.is_some() {
                return StopPhase::Failed { error: Some(err.message.clone()) };
            }
        }

        if let Some(r) = receipt.as_ref().filter(|r| r.action == "stop") {
            return match r.status {
                ReceiptStatus::Pending => StopPhase::Stopping { request: r.request.clone() },
                ReceiptStatus::Failed => StopPhase::Failed { error: r.error.clone() },
                // A confirmed stop is written a moment before the binding loop applies its hold; resuming removes
                // the receipt (or replaces it with Play's), so a confirmed stop without a hold is that moment.
                ReceiptStatus::Confirmed => StopPhase::Stopped { resumable: hold != Some("stopped") },
            };
        }

        match hold {
            Some("stop") => StopPhase::Stopped { resumable: true },
            Some("stopped") => StopPhase::Stopped { resumable: false },
            _ => StopPhase::Ready,
        }
    }

    /// Seconds until a pending receipt on the island is abandoned (a one-shot redraw then shows the retry state).
    pub fn receipt_abandons_in(island: &Island) -> Option<f64> {
        Self::parse_receipt(island).and_then(|r| r.abandons_in(wall_ms()))
    }

    /// Reconcile local state against an updated island file or timer tick. Returns true if local state changed.
    pub fn reconcile(&mut self, island: &Island, now: f64) -> bool {
        let mut changed = false;
        let receipt = Self::parse_receipt(island).map(abandon_stale);
        let hold = Self::hold_mode(island);

        if let Some(p) = self.pending.clone() {
            let thread_changed = j::nonempty(island.raw.get("jobThread")).is_some_and(|t| t != p.thread);
            if island.state() == "done" || thread_changed {
                self.pending = None;
                self.local_error = None;
                return true;
            }
            if let Some(r) = receipt.as_ref().filter(|r| Self::receipt_matches(r, &p)) {
                match r.status {
                    ReceiptStatus::Pending => {}
                    ReceiptStatus::Confirmed | ReceiptStatus::Failed => {
                        self.pending = None;
                        self.local_error = None;
                        changed = true;
                    }
                }
            } else {
                let confirmed_by_hold = match p.action.as_str() {
                    "stop" => matches!(hold, Some("stop" | "stopped"))
                        && !receipt.as_ref().is_some_and(|r| r.action == "stop" && r.status == ReceiptStatus::Failed),
                    "pause" => hold == Some("pause"),
                    "play" => hold.is_none(),
                    _ => false,
                };
                if confirmed_by_hold {
                    self.pending = None;
                    self.local_error = None;
                    changed = true;
                } else if now - p.started >= self.timeout_secs {
                    self.pending = None;
                    self.local_error = Some(LocalError {
                        action: p.action,
                        request: p.request,
                        message: "No response".into(),
                    });
                    changed = true;
                }
            }
        } else if let Some(err) = self.local_error.clone() {
            // Clear a stale local timeout error once the job finishes, stops, or gets a newer receipt.
            let newer_receipt = receipt.as_ref().is_some_and(|r| r.request.as_deref() != Some(err.request.as_str()));
            if island.state() == "done"
                || newer_receipt
                || (err.action == "stop" && matches!(hold, Some("stop" | "stopped")))
            {
                self.local_error = None;
                changed = true;
            }
        }

        changed
    }

    /// Handle a confirmed user activation (mouse-up inside button or keyboard press) on Stop or Toggle.
    pub fn trigger(&mut self, island: &Island, kind: ControlKind, now: f64) -> TriggerResult {
        if island.state() == "done" {
            return TriggerResult::Ignored;
        }
        let Some(thread) = j::nonempty(island.raw.get("jobThread")).map(str::to_owned) else {
            return TriggerResult::Ignored;
        };

        let phase = self.stop_phase(island, now);
        match kind {
            ControlKind::Stop => match phase {
                StopPhase::Stopping { .. } => TriggerResult::AlreadyStopping,
                StopPhase::Stopped { .. } => TriggerResult::AlreadyStopped,
                StopPhase::Ready | StopPhase::Failed { .. } => {
                    let request = next_request_id();
                    self.local_error = None;
                    self.pending = Some(Pending {
                        action: "stop".into(),
                        request: request.clone(),
                        thread: thread.clone(),
                        started: now,
                    });
                    TriggerResult::Send { action: "stop", thread, request }
                }
            },
            ControlKind::Toggle => {
                if matches!(phase, StopPhase::Stopping { .. }) {
                    return TriggerResult::Ignored;
                }
                if self.pending.is_some() {
                    return TriggerResult::Ignored;
                }
                let action = if Self::hold_mode(island).is_some() { "play" } else { "pause" };
                let request = next_request_id();
                self.local_error = None;
                self.pending = Some(Pending {
                    action: action.into(),
                    request: request.clone(),
                    thread: thread.clone(),
                    started: now,
                });
                TriggerResult::Send { action, thread, request }
            }
        }
    }

    /// Concise status line for the open job card (`(text, is_error)`), if Stop is in flight or failed.
    pub fn status_line(&self, island: &Island, now: f64) -> Option<(String, bool)> {
        match self.stop_phase(island, now) {
            StopPhase::Stopping { .. } => Some(("Stopping\u{2026}".into(), false)),
            StopPhase::Failed { error } => {
                let text = match error.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(e) => {
                        let clipped = clip_error(e, 64);
                        format!("Stop failed: {clipped} \u{b7} click Stop to retry")
                    }
                    None => "Stop failed \u{b7} click Stop to retry".into(),
                };
                Some((text, true))
            }
            StopPhase::Ready | StopPhase::Stopped { .. } => {
                // Also surface a failed pause/play receipt truthfully if present.
                if let Some(r) = Self::parse_receipt(island).filter(|r| r.status == ReceiptStatus::Failed) {
                    let verb = if r.action == "play" { "Resume" } else { "Pause" };
                    let text = match r.error.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        Some(e) => format!("{verb} failed: {}", clip_error(e, 64)),
                        None => format!("{verb} failed"),
                    };
                    return Some((text, true));
                }
                None
            }
        }
    }
}

/// A pending receipt nothing answers any more reads as a failure the user can retry.
fn abandon_stale(mut r: Receipt) -> Receipt {
    if r.abandoned(wall_ms()) {
        r.status = ReceiptStatus::Failed;
        r.error = Some("No response".into());
    }
    r
}

fn clip_error(s: &str, max: usize) -> String {
    let one = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= max {
        one
    } else {
        one.chars().take(max.saturating_sub(1)).collect::<String>() + "\u{2026}"
    }
}

fn next_request_id() -> String {
    let seq = REQUEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("jc-{ms}-{seq}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobj;

    fn job(extra: serde_json::Map<String, serde_json::Value>) -> Island {
        let mut raw = jobj! {
            "title": "History review",
            "state": "running",
            "stage": "Reading",
            "jobThread": "mcp:t1",
            "parts": [{"type": "band", "segments": [{"title": "Reading", "secs": 12}]}]
        };
        raw.extend(extra);
        Island::new("task-1", raw)
    }

    #[test]
    fn single_click_enters_stopping_and_deduplicates_repeated_clicks() {
        let mut tr = Tracker::new(10.0);
        let card = job(Default::default());
        assert_eq!(tr.stop_phase(&card, 1.0), StopPhase::Ready);

        let first = tr.trigger(&card, ControlKind::Stop, 1.0);
        let req = match first {
            TriggerResult::Send { action: "stop", thread, request } => {
                assert_eq!(thread, "mcp:t1");
                request
            }
            other => panic!("expected Send stop, got {other:?}"),
        };
        assert_eq!(tr.stop_phase(&card, 1.0), StopPhase::Stopping { request: Some(req.clone()) });
        assert_eq!(tr.status_line(&card, 1.0), Some(("Stopping\u{2026}".into(), false)));

        // Repeated clicks while in flight do not fire duplicate stop requests.
        assert_eq!(tr.trigger(&card, ControlKind::Stop, 1.2), TriggerResult::AlreadyStopping);
        assert_eq!(tr.trigger(&card, ControlKind::Toggle, 1.3), TriggerResult::Ignored);

        // Unrelated background sync rewrite while stop is in flight preserves Stopping truthfully.
        let still_running = job(jobj! {"stage": "Testing"});
        assert!(!tr.reconcile(&still_running, 2.0));
        assert_eq!(tr.stop_phase(&still_running, 2.0), StopPhase::Stopping { request: Some(req.clone()) });

        // Delayed backend confirmation transitions to Stopped and blocks duplicate stops.
        let confirmed = job(jobj! {
            "state": "waiting",
            "stage": "Stopped",
            "jobHold": "stop",
            "jobControl": {"action": "stop", "request": req, "status": "confirmed"}
        });
        assert!(tr.reconcile(&confirmed, 3.0));
        assert_eq!(tr.stop_phase(&confirmed, 3.0), StopPhase::Stopped { resumable: true });
        assert_eq!(tr.trigger(&confirmed, ControlKind::Stop, 3.1), TriggerResult::AlreadyStopped);
    }

    #[test]
    fn failed_stop_shows_error_and_allows_immediate_retry() {
        let mut tr = Tracker::new(10.0);
        let card = job(Default::default());
        let req1 = match tr.trigger(&card, ControlKind::Stop, 1.0) {
            TriggerResult::Send { request, .. } => request,
            other => panic!("{other:?}"),
        };

        // Backend reports failure (even if a hold row exists, failed receipt wins truthfully).
        let failed = job(jobj! {
            "jobControl": {"action": "stop", "request": req1, "status": "failed", "error": "T3 offline"}
        });
        assert!(tr.reconcile(&failed, 2.0));
        assert_eq!(tr.stop_phase(&failed, 2.0), StopPhase::Failed { error: Some("T3 offline".into()) });
        let (line, is_err) = tr.status_line(&failed, 2.0).unwrap();
        assert!(is_err && line.contains("T3 offline") && line.contains("retry"), "{line}");

        // Clicking Stop again immediately retries with a fresh request token.
        let req2 = match tr.trigger(&failed, ControlKind::Stop, 2.5) {
            TriggerResult::Send { action: "stop", request, .. } => request,
            other => panic!("expected retry Send, got {other:?}"),
        };
        assert_ne!(req1, req2);
        assert_eq!(tr.stop_phase(&failed, 2.5), StopPhase::Stopping { request: Some(req2.clone()) });

        // Retry succeeds.
        let confirmed = job(jobj! {
            "state": "waiting",
            "stage": "Stopped",
            "jobHold": "stop",
            "jobControl": {"action": "stop", "request": req2, "status": "confirmed"}
        });
        assert!(tr.reconcile(&confirmed, 4.0));
        assert_eq!(tr.stop_phase(&confirmed, 4.0), StopPhase::Stopped { resumable: true });
    }

    #[test]
    fn timeout_without_backend_reply_becomes_recoverable_failure() {
        let mut tr = Tracker::new(5.0);
        let card = job(Default::default());
        let _ = tr.trigger(&card, ControlKind::Stop, 10.0);
        assert_eq!(tr.stop_phase(&card, 14.9), StopPhase::Stopping { request: tr.pending_request().map(str::to_owned) });
        assert!(tr.reconcile(&card, 15.1));
        assert_eq!(tr.stop_phase(&card, 15.1), StopPhase::Failed { error: Some("No response".into()) });

        // Retry after timeout starts a new pending stop.
        assert!(matches!(tr.trigger(&card, ControlKind::Stop, 16.0), TriggerResult::Send { action: "stop", .. }));
    }

    #[test]
    fn resuming_with_play_returns_stop_to_ready() {
        let mut tr = Tracker::new(10.0);
        let stopped = job(jobj! {
            "state": "waiting",
            "stage": "Stopped",
            "jobHold": "stop",
            "jobControl": {"action": "stop", "request": "r1", "status": "confirmed"}
        });
        assert_eq!(tr.stop_phase(&stopped, 1.0), StopPhase::Stopped { resumable: true });
        assert!(matches!(tr.trigger(&stopped, ControlKind::Toggle, 1.0), TriggerResult::Send { action: "play", .. }));

        let running_again = job(jobj! {
            "state": "running",
            "stage": "Reading",
            "jobControl": {"action": "play", "request": "r2", "status": "confirmed"}
        });
        assert!(tr.reconcile(&running_again, 2.0));
        assert_eq!(tr.stop_phase(&running_again, 2.0), StopPhase::Ready);
    }

    /// The binding loop writes the confirmed receipt a moment before it applies the hold: the button must not
    /// flash back to Ready in between.
    #[test]
    fn confirmed_receipt_before_hold_stays_stopped() {
        let mut tr = Tracker::new(10.0);
        let card = job(Default::default());
        let req = match tr.trigger(&card, ControlKind::Stop, 1.0) {
            TriggerResult::Send { request, .. } => request,
            other => panic!("{other:?}"),
        };
        let confirmed = job(jobj! {"jobControl": {"action": "stop", "request": req, "status": "confirmed"}});
        assert!(tr.reconcile(&confirmed, 2.0));
        assert!(!tr.is_pending());
        assert_eq!(tr.stop_phase(&confirmed, 2.0), StopPhase::Stopped { resumable: true });
        assert_eq!(tr.status_line(&confirmed, 2.0), None);
    }

    /// Review of bug note 2026-12-15T14-52-46: a pending receipt left by a Heimdall that stopped answering (restart,
    /// replaced loop, hung call) must not hold "Stopping…" for ever: past the cap it reads as a retryable failure, and
    /// a fresh one stays Stopping.
    #[test]
    fn abandoned_pending_receipt_becomes_retryable() {
        let mut tr = Tracker::new(10.0);
        let old = job(jobj! {"jobControl": {"action": "stop", "request": "r-old", "status": "pending", "at": 1000}});
        assert_eq!(tr.stop_phase(&old, 1.0), StopPhase::Failed { error: Some("No response".into()) });
        assert!(matches!(tr.trigger(&old, ControlKind::Stop, 1.0), TriggerResult::Send { action: "stop", .. }));

        let fresh = job(jobj! {"jobControl": {"action": "stop", "request": "r-new", "status": "pending", "at": wall_ms()}});
        let tr2 = Tracker::new(10.0);
        assert_eq!(tr2.stop_phase(&fresh, 1.0), StopPhase::Stopping { request: Some("r-new".into()) });
        let left = Tracker::receipt_abandons_in(&fresh).unwrap();
        assert!(left > 140.0 && left <= 150.0, "{left}");
        // A receipt without `at` (older Heimdall) is left to Heimdall.
        let bare = job(jobj! {"jobControl": {"action": "stop", "request": "r", "status": "pending"}});
        assert_eq!(Tracker::new(10.0).stop_phase(&bare, 1.0), StopPhase::Stopping { request: Some("r".into()) });
        assert_eq!(Tracker::receipt_abandons_in(&bare), None);
    }

    #[test]
    fn keyboard_focus_cycles_cleanly() {
        assert_eq!(ControlKind::next(None, false), ControlKind::Toggle);
        assert_eq!(ControlKind::next(Some(ControlKind::Toggle), false), ControlKind::Stop);
        assert_eq!(ControlKind::next(Some(ControlKind::Stop), false), ControlKind::Toggle);
        assert_eq!(ControlKind::next(None, true), ControlKind::Stop);
        assert_eq!(ControlKind::next(Some(ControlKind::Stop), true), ControlKind::Toggle);
    }

    #[test]
    fn ongoing_job_islands_always_show_pause_and_stop_controls() {
        let band = serde_json::json!([{"type": "band", "code": true, "state": "running", "segments": [{"title": "Reading", "secs": 12}]}]);
        for state in ["running", "starting", "waiting", "failed"] {
            let card = job(jobj! {"state": state, "look": "task", "provider": "t3:muse", "parts": band.clone()});
            assert!(controls_visible(&card, true), "state={state} must show Pause+Stop when expanded");
            assert!(!controls_visible(&card, false), "state={state} hides controls when collapsed");
        }
        // Offline-fallback job (band + plan only, no HTML part) still shows Pause+Stop.
        let offline = job(jobj! {
            "state": "running",
            "look": "task",
            "provider": "t3:muse",
            "parts": [{"type": "band", "code": true, "state": "running", "plan": {"step": 2, "total": 4, "title": "Check"}, "segments": []}]
        });
        assert!(controls_visible(&offline, true));
        // Settled `done` hides Pause+Stop.
        let done = job(jobj! {"state": "done", "look": "result", "parts": band.clone()});
        assert!(!controls_visible(&done, true));
        // Non-thread island (empty or missing jobThread) hides Pause+Stop.
        let no_thread = Island::new("plain", jobj! {"state": "running", "look": "task", "parts": band});
        assert!(!controls_visible(&no_thread, true));
    }
}
