//! Silent send (night1206 silentsend; bug note 2026-12-06T21-17-24, point 2; Toby approved it on 6 Dec 21:17, "okay,
//! yeah, sure", from lab/decider-consult-2026-12-06/report.html): "When the Decider says send, start the agent at
//! once, silently, so it begins reading and planning. Hold the voice, the acknowledgement and anything outward until
//! his turn really ends, using end-of-turn detection (Smart Turn) and a release timer, so the words he adds after a
//! pause steer the agent that is already working."
//!
//! - The send: d1's send of his own line wakes the agent at once, as before, and opens his turn
//!   (`hold::TobyVoice::open_turn`). Agent Off opens nothing (nothing would speak).
//! - While the turn is open nothing is heard: replies, `speak` lines and the acknowledgement wait (bridge/hold.rs,
//!   the speech gate's `Turn::open`), never skipped or dropped; the wake sound waits for the turn's end too
//!   (`wake_sound_after_turn`), and is left out if a reply or an ack is ready to answer by then, or the agent was
//!   switched off meanwhile.
//! - His further lines while it is open steer that run (`Trigger::OpenTurn`) when d1 calls them send or wait (an
//!   addition still forming; a line that wakes by itself steers at once), with no ack or sound of their own; their
//!   wake drops no line waiting for the turn's end (`hold::TobyVoice::mark_steer`). A line d1 calls not_for_heimdall
//!   is kept as before and the turn stays open (review 7 Dec). No turn opens in a live call.
//! - The end: no speech of his open, Smart Turn's final in for each utterance (its final is the end of turn the listen
//!   engine reports; `hold::FINAL_WAIT` at most), and `hold::TURN_RELEASE` (2.2 s, `QUIET_AFTER`) of quiet since his
//!   last end of speech; at most `hold::TURN_MAX` (30 s) after the send; Stop ends it at once. Then the held lines play
//!   in their queue order by the usual rules.
//! - **Every send has its cue** (night1208 voice, bug note 2026-12-07T15-52-56; Toby, 7 Dec 15:52: "nie ma dźwięku, jak
//!   się w końcu wyśle do ciebie wiadomość", with wake_sound on): a wake sound that comes due while he is still talking
//!   (the turn hit `hold::TURN_MAX` mid-speech, or he talked again before the ack's moment) is no longer dropped. It
//!   waits for a gap in his speech, at most `CUE_TALK_WAIT`, then plays (`cue_after_his_talk`). It is still left out
//!   when a reply or an ack answers audibly by then, on Stop or Agent Off, and when the wake sound setting is off
//!   (`SpeechPolicy::wake_sent`).
use super::Pipeline;
use std::time::{Duration, Instant};

// ---- night1208 voice: every send has its cue (bug note 2026-12-07T15-52-56) ----
/// The longest a due wake sound waits for a gap in his speech before it plays over him.
pub(crate) const CUE_TALK_WAIT: Duration = Duration::from_secs(3);
/// How often the waiting cue looks at his speech.
const CUE_POLL: Duration = Duration::from_millis(20);

/// Blocks while he talks (at most `CUE_TALK_WAIT`), then says why the due wake sound is left out, or None to play it:
/// "interrupted" when `cancelled` says so, "agent_speech" when a reply or an ack answers audibly by then.
pub(crate) fn cue_after_his_talk(tools: &crate::bridge::Tools, cancelled: &dyn Fn() -> bool) -> Option<&'static str> {
    let began = Instant::now();
    let wait = tools.toby.cue_wait(CUE_TALK_WAIT);
    while tools.toby.ack_floor() == crate::bridge::speech_gate::Floor::Skipped && began.elapsed() < wait {
        if cancelled() {
            return Some("interrupted");
        }
        std::thread::sleep(CUE_POLL);
    }
    if cancelled() {
        Some("interrupted")
    } else if tools.agent_speech_busy() || tools.voice_bank.line_playing() || tools.voice_bank.ack_waiting() {
        Some("agent_speech")
    } else {
        None
    }
}
/// The wake sound due now while he talks, on its own thread: `cue_after_his_talk`, then played or skipped with its
/// reason. Stop (a new voice-bank epoch) and Agent Off give it up.
pub(crate) fn wake_sound_after_his_talk(tools: &std::sync::Arc<crate::bridge::Tools>) {
    let epoch = tools.voice_bank.epoch();
    let generation = tools.agent_enabled.generation();
    let t = tools.clone();
    let spawned = std::thread::Builder::new().name("heimdall-wake-after-talk".into()).spawn(move || {
        use std::sync::atomic::Ordering;
        let cancelled = || t.voice_bank.epoch() != epoch || !t.agent_enabled.load(Ordering::Acquire) || t.agent_enabled.generation() != generation;
        match cue_after_his_talk(&t, &cancelled) {
            Some(reason) => t.speech_policy.wake_skipped(reason),
            None => {
                t.speech_policy.wake_sent(capture::host_now_ns());
            }
        }
    });
    if spawned.is_err() {
        tools.speech_policy.wake_sent(capture::host_now_ns());
    }
}
// ---- end ----

/// The ack reason for his line that steers the open turn: the turn's own send has its ack or sound.
pub(super) const TURN_STEER: &str = "steers_the_open_turn";

impl Pipeline {
    /// d1 is about to send his line from `source`, ended at `end`: whether its turn opens (agent on, his own verified
    /// line, no call: in a call the old behaviour stays, review 7 Dec). The caller opens it right before the wake so the
    /// ack and the wake sound see it.
    pub(super) fn opens_turn(&self, source: &str, observation: &str, end: u64) -> bool {
        !self.settings.dry_run && self.toby_line(source, observation) && !self.own_audio(source) && !self.persona_on()
            && !self.in_call_at(end)
    }
    /// His line on `source` (Smart Turn's final just in) reaches the pipeline: whether his turn after a decider send
    /// is still open, read before this final stops holding it open (`hold::TobyVoice::final_arrived`).
    pub(super) fn turn_at_final(&self, source: &str) -> bool {
        if !self.user_source(source) {
            return false;
        }
        let open = self.tools.toby.turn_open();
        self.tools.toby.final_arrived(source);
        open
    }
    /// The wake sound for a send whose turn is still open waits for the turn's end, on its own thread. Then it plays,
    /// unless Stop came first, the agent was switched off (review 7 Dec), or a reply or an ack answers by itself; if he
    /// is still talking (the turn hit its limit) it waits for a gap in his speech first (`cue_after_his_talk`).
    pub(super) fn wake_sound_after_turn(&self) {
        let tools = self.tools.clone();
        if !tools.toby.claim_wake_sound() {
            return; // the turn's sound already waits
        }
        let epoch = tools.voice_bank.epoch();
        let generation = tools.agent_enabled.generation();
        let spawned = std::thread::Builder::new().name("heimdall-wake-after-turn".into()).spawn({
            let tools = tools.clone();
            move || {
                use std::sync::atomic::Ordering;
                let agent_off = || !tools.agent_enabled.load(Ordering::Acquire) || tools.agent_enabled.generation() != generation;
                let ended = tools.toby.wait_turn(&|| tools.voice_bank.epoch() != epoch || agent_off());
                tools.toby.release_wake_sound();
                let skip = if !ended && agent_off() {
                    Some("agent_off")
                } else if !ended {
                    Some("interrupted")
                } else {
                    // night1208 voice (bug note 2026-12-07T15-52-56): he may still be talking (the turn hit its
                    // limit): the sound waits for a gap in his speech, at most `CUE_TALK_WAIT`, instead of being lost.
                    cue_after_his_talk(&tools, &|| tools.voice_bank.epoch() != epoch || agent_off())
                };
                match skip {
                    Some(reason) => tools.speech_policy.wake_skipped(reason),
                    None => {
                        tools.speech_policy.wake_sent(capture::host_now_ns());
                    }
                }
            }
        });
        if spawned.is_err() {
            tools.toby.release_wake_sound();
            tools.speech_policy.wake_sent(capture::host_now_ns());
        }
    }
}
