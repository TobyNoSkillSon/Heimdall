//! Microphone fallback (bug note 2026-11-24T13-33-01). The user, 13:30 on 24 Nov, picked the Continuity iPhone Microphone:
//! it delivered nothing, the capture restart failed (Core Audio 'stop', then "HAL discovery startup failed: Timeout"),
//! listening was left with "input: none open", and his next two picks reached no capture and were dropped without a
//! word. Heimdall was deaf for about 55 s, until he toggled Listening.
//!
//! Now:
//! - The last microphone that delivered audio is remembered. A picked mic that stalls before it ever delivered, or a
//!   capture start that fails while it is picked, makes the next start open the remembered one instead (or the
//!   built-in mic when none worked yet), and a note says so in plain words.
//! - A failed capture start is tried again (2, 4, 8, 16, then every 30 s) while Listening is on, never left at none.
//! - A pick made while no capture runs is kept, said, and starts capture at once; the fallback ends with any pick or
//!   Listening toggle, so the pick is what the next capture opens.
use super::*;
use std::time::Duration;

/// The state behind the fallback, kept on the pipeline.
#[derive(Debug, Default)]
pub(crate) struct MicFallback {
    /// The primary microphone that last delivered audio (its UID), across capture runs.
    pub(crate) last_working: Option<String>,
    /// The primary used instead of the chosen one: `Some(None)` is the built-in mic.
    pub(crate) instead: Option<Option<String>>,
    /// Capture starts that failed in a row, and when the next try is due.
    pub(crate) failures: u32,
    pub(crate) retry_at: Option<Instant>,
    /// The user picked a microphone that has not delivered yet (before any mic worked in this run, a failed start is only
    /// retried: a launch's slow HAL is no reason to leave his saved mic).
    picked: bool,
    /// Names of the inputs seen, for the notes.
    names: HashMap<String, String>,
}

/// Seconds before the next capture start after `failures` failed in a row: 2, 4, 8, 16, then every 30 s.
pub(crate) fn capture_retry_delay(failures: u32) -> Duration {
    Duration::from_secs((1u64 << failures.clamp(1, 5)).min(30))
}

impl Pipeline {
    /// The microphones capture should open: the saved choice, with the fallback's primary in its place while one holds.
    pub(crate) fn microphones_in_force(&self) -> (Option<String>, Vec<String>) {
        let (chosen, mut extras) = self.settings.microphone_uids();
        match &self.mic_fallback.instead {
            Some(primary) => {
                extras.retain(|uid| Some(uid) != primary.as_ref());
                (primary.clone(), extras)
            }
            None => (chosen, extras),
        }
    }

    /// Audio from a microphone arrived: the primary's UID becomes the one to fall back to.
    pub(crate) fn mic_delivered(&mut self, id: &str) {
        if !self.primary_mic(id) { return; }
        if let Some(capture::SourceKind::InputDevice { uid, name }) = self.sources.get(id).map(|i| &i.kind) {
            // Every chunk passes here: only a change allocates.
            self.mic_fallback.picked = false;
            if self.mic_fallback.last_working.as_ref() != Some(uid) {
                self.mic_fallback.names.insert(uid.clone(), name.clone());
                self.mic_fallback.last_working = Some(uid.clone());
            }
        }
    }

    /// The inputs capture reported, for the notes' names.
    pub(crate) fn mic_names_seen(&mut self, state: &capture::MicrophoneState) {
        for d in &state.devices {
            self.mic_fallback.names.insert(d.uid.clone(), d.name.clone());
        }
    }

    fn mic_name(&self, uid: Option<&str>) -> String {
        match uid {
            None => "the built-in microphone".into(),
            Some(uid) => self.mic_fallback.names.get(uid).cloned()
                .or_else(|| self.settings.microphone.iter().chain(&self.settings.extra_microphones).find(|m| m.uid == uid).map(|m| m.name.clone()))
                .unwrap_or_else(|| uid.to_string()),
        }
    }

    /// The primary in force has not delivered since it was picked (it is not the last working one): the next capture
    /// opens the last working mic, or the built-in one when none worked yet. Returns whether a fallback began. Nothing
    /// changes when the mic in force is the one that worked, or the built-in mic itself fails with nothing better.
    pub(crate) fn fall_back_from_silent_mic(&mut self, why: &str) -> bool {
        let (primary, _) = self.microphones_in_force();
        if primary.is_some() && primary == self.mic_fallback.last_working { return false; }
        if self.mic_fallback.last_working.is_none() && !self.mic_fallback.picked { return false; }
        let to = match &self.mic_fallback.last_working {
            Some(w) if Some(w) != primary.as_ref() => Some(w.clone()),
            _ if primary.is_some() => None,
            _ => return false,
        };
        let (from_name, to_name) = (self.mic_name(primary.as_deref()), self.mic_name(to.as_deref()));
        self.mic_fallback.instead = Some(to);
        let line = format!("{from_name} isn't sending audio ({why}); listening on {to_name} instead until you pick a microphone again");
        crate::diagnostics::line("capture", &line);
        self.note_line(&line);
        true
    }

    /// A capture start failed: fall back from a mic that never delivered, and schedule the next try.
    pub(crate) fn capture_start_failed(&mut self, error: &anyhow::Error, now: Instant) {
        self.mic_fallback.failures = self.mic_fallback.failures.saturating_add(1);
        let delay = capture_retry_delay(self.mic_fallback.failures);
        self.mic_fallback.retry_at = Some(now + delay);
        self.fall_back_from_silent_mic("capture did not start");
        crate::diagnostics::line("capture", &format!("Capture did not start ({error:#}); trying again in {} s", delay.as_secs()));
    }

    /// A capture is up: the retries end.
    pub(crate) fn capture_start_succeeded(&mut self) {
        self.mic_fallback.failures = 0;
        self.mic_fallback.retry_at = None;
    }

    /// Whether the live loop starts capture again now: Listening wants it, none runs or is starting, and a retry is due.
    pub(crate) fn capture_retry_due(&self, wanted: bool, running: bool, now: Instant) -> bool {
        wanted && !running && self.mic_fallback.retry_at.is_some_and(|at| now >= at)
    }

    /// The user picked a microphone, switched one on or off, or toggled Listening: his choice is what opens next. With no
    /// capture to hand it to (`running` false), a note says it is kept and when it applies.
    pub(crate) fn microphone_picked(&mut self, running: bool) {
        self.listening_toggled();
        self.mic_fallback.picked = true;
        // A pick is a reason to try a failed start at once.
        if self.mic_fallback.retry_at.is_some() { self.mic_fallback.retry_at = Some(Instant::now()); }
        if !running {
            let (primary, _) = self.settings.microphone_uids();
            let line = format!("Microphone set to {}; it opens as soon as capture is back", self.mic_name(primary.as_deref()));
            crate::diagnostics::line("capture", &line);
            self.note_line(&line);
        }
    }

    /// Listening went off or on at the user's hand: the fallback ends, so his saved pick opens.
    pub(crate) fn listening_toggled(&mut self) {
        self.mic_fallback.instead = None;
    }
}
