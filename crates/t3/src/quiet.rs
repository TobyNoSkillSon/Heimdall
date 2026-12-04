//! ---- t3native ---- Heimdall T3 stays quiet while the installed Heimdall listens (app `listener_guard`): one voice.
//! While quiet, the T3 observer wakes Heimdall T3's agent on no question or approval wait (the installed Heimdall
//! tells the user); the wait is marked seen, so it is not raised again when the quiet ends. Never set outside Heimdall T3.
use std::sync::atomic::{AtomicBool, Ordering};

static QUIET: AtomicBool = AtomicBool::new(false);

/// Heimdall T3 holds back (`true`) or may speak again (`false`).
pub fn set(quiet: bool) {
    QUIET.store(quiet, Ordering::Release);
}

/// Whether Heimdall T3 is holding back now.
pub fn on() -> bool {
    QUIET.load(Ordering::Acquire)
}
