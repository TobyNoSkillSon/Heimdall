//! Toby's turn comes first (night pass V1). 19 Oct 18:28–18:51 Heimdall started five replies while Toby was still
//! talking ("Got it.", "Noted.", "The desktop"); his speech cut each after a few words and four were never said.
//! Agent speech never starts over him: before its first sample (and before its synthesis, when he is already
//! talking as its line comes up) it looks at his microphone.
//!
//! Night pass 1022 (bug notes 21 Oct 18:41 and its 18:42 correction, which wins): a reply that would play while he
//! is talking is skipped: never said, never shown, never replayed later. Toby: "The response should go back to you,
//! and you should know this was skipped, it was never shown to Toby, so you can talk to me and actually answer. I
//! don't want to hear old messages." So:
//! - He is talking when a line would start (counted speech on a microphone now): the line is skipped (`Skipped`,
//!   `hold_skipped`). A skip latches: every later line of that reply is skipped too, even once he is quiet, so the
//!   second half of a reply never plays without its first.
//! - He stopped less than `QUIET_AFTER` ago (counted from the speech detector's end of speech, which on his
//!   microphones comes 300 ms after his last voice: 2.5 s of silence in all): the line waits out that pause (`Held`), and is skipped if he takes up his sentence again.
//!   Waiting speech is not "Heimdall speaking": no barge-in arms on it.
//! - The agent is told once that the lines never reached him: inside the wake that carries his words
//!   (`Tools::drop_held_speech`), or, when no wake of his carried it (the call gate, a "wait" verdict), by a wake of
//!   its own once his pause is over (`Tools::after_skip`, night 1022 review), and answers fresh. One such wake per
//!   skipped reply: an answer skipped again is told as context only, until a line reaches him or his words reach
//!   the agent.
//! - The latch is released when his words reach the agent as a wake, when the skipped reply's turn has ended and its
//!   lines are settled (`resume`), or when a new run starts (`Tools::new_run`: the earlier reply's queued lines are
//!   dropped with it). A skipped or dropped final reply stays in the island's pull-down as text he has to read.
//! - The speaker's pre-buffer runs after the hold said a line may start; the hold is asked again right before the
//!   first sample (`speak::PlaybackStream::with_start_check`).
//!
//! Where a line waits out the pause: before its synthesis starts, and at the speaker when he starts while it is
//! being synthesized. Never inside synthesis: Jarvis answers his sentence checks only between packets, within 4 s,
//! and a synthesizer blocked on a held speaker missed them and moved the reply to the lighter voice. The held speaker
//! takes the synthesizer's audio into its own buffer instead (`speak::PlaybackStream::take_ready`).
//!
//! Calls change nothing here (night 1127, bug notes 2026-11-27T13-08-25, 13-10-31, 13-10-42, 13-11-43; Toby, 27 Nov
//! 13:10: "maybe you can just talk to me always, even when I'm on a call… and I can just click 'shut up'… no checks";
//! 13:11: keep exactly today's behaviour toward his own voice, and other people's voices must not hold or queue
//! Heimdall's speech). The 5–14 Nov call rules (a line waiting up to 10 s for a gap in the guests' talk, his answers
//! waiting only for his pause, `now` skipping the guests) made replies pile up and land as a burst after the call:
//! they are gone. Only his own microphone holds or skips a line, the same way in a call and out of one. The island's
//! Stop button is the "shut up": it ends what plays and drops everything queued (`Tools::stop_pressed`).
//!
//! Persona mode (bug note 2026-11-27T18-56-00): a persona's line skipped because Toby was talking is his own, not the
//! agent's reply. It never wakes the agent or joins its "not said" note (the notch's persona panel shows the whole
//! answer), and the skip is released when Toby's words reach the persona (`Tools::persona_heard`), so the persona's
//! answer to them plays.
//!
//! Speech that starts while Heimdall is audible does not hold or skip the next line: it is Heimdall's own voice on
//! the microphone, or Toby talking over it, which the barge-in decides (pipeline/barge_in.rs). When the barge-in
//! stops Heimdall, whoever is talking is Toby from then on (`claim`).
//!
//! Only confirmed Toby speech skips a line (bug note 2026-11-07T04-31-47; Toby, 04:31 on 7 Nov: "I wasn't talking, so
//! that was a bug"). At 04:30:56 a 1.2-second onset on the Shure that never held a word (game sound or the room) skipped
//! a reply he wanted to hear. On a microphone the speaker check can judge (`verify`: his primary microphone, with the
//! encoder and a voice print ready), an onset is `Unverified`: a line coming up then waits (`Held`, never `Skipped`)
//! while the barge-in's own window check (pipeline/barge_in.rs) scores the speech, at most `VERIFY_MAX` from its
//! first look. His voice makes it `Toby` and the line is skipped as before; another voice or Heimdall's echo makes it
//! `NotUser` (a quiet or unsure window decides nothing) and the line plays (the barge-in still judges it once audible). Speech no check can judge
//! counts as his from its onset, as before. Each skip logs what triggered it: the source, how long it had been
//! speaking, and what made it Toby's.//!
//! ---- night1206 silentsend ---- Silent send (bug note 2026-12-06T21-17-24, point 2; Toby approved the consultation's
//! proposal on 6 Dec 21:17, "okay, yeah, sure"): when the decider sends one of his lines, the agent starts at once,
//! but his turn stays open (`TobyVoice::open_turn`) until it has really ended: no speech of his open, Smart Turn's
//! final in for every utterance of his (`final_arrived`, at most `FINAL_WAIT` after its end of speech), and
//! `TURN_RELEASE` of quiet since his last end of speech; never longer than `TURN_MAX` from the send. While it is open
//! every line waits (`Held`, the speech gate's `Turn::open`), never skipped or dropped, acknowledgements included;
//! the pipeline sends his further words to the agent as a steer of the same turn (`mark_steer`), which drops no
//! waiting line. Once it ends the usual rules above apply again, so lines held meanwhile play in their queue order.
//! ---- end ----
use std::{
    collections::HashMap,
    sync::{atomic::{AtomicBool, Ordering}, Mutex},
    time::{Duration, Instant},
};

/// Quiet needed after the speech detector's end of speech before Heimdall starts talking. 2.5 s after his last voice
/// in all, as before 11 Nov, when the detector reported his pause at 1.5 s and this was 1 s; it now reports it at
/// 300 ms (Smart Turn ends his turns early, crates/listen/README.md). Only an answer ready that soon waits.
pub(crate) const QUIET_AFTER: Duration = Duration::from_millis(2_200);
/// What a skipped line reports as its failure (the speech queue's `Failed`): it is neither said nor shown, the agent
/// is told, and speech is not "unavailable".
pub(crate) fn hold_skipped() -> String {
    format!("{} was talking when this line would have played", agent::identity::user_start())
}
/// How often waiting speech looks again (only while it waits; nothing polls otherwise).
const POLL: Duration = Duration::from_millis(40);
/// How often a speaker waiting for a line's first audio, with Toby quiet, looks at him again (the audio itself wakes
/// it at once).
const FIRST_POLL: Duration = Duration::from_millis(10);
/// How long a dropped line waits for the queue interrupt that follows `drop_held` before it gives up by itself: past
/// his pause (`QUIET_AFTER`), so a pause that ends first never lets it play.
const DROP_GRACE: Duration = Duration::from_millis(QUIET_AFTER.as_millis() as u64 + 1_000);
/// How long a line waits for the speaker check on an unverified onset before it plays anyway (the first check answers
/// about 1.5 s after the onset, or after the line's first look at speech already going on).
pub(crate) const VERIFY_MAX: Duration = Duration::from_millis(3_000);
// ---- night1206 silentsend ----
/// Quiet after his last end of speech that ends a turn a decider send opened (`TobyVoice::open_turn`). The same as
/// `QUIET_AFTER`, so the turn closes exactly when a reply may start: 2.5 s after his last voice in all (the speech
/// detector reports the end 300 ms after it), Toby's own number for the first words after he finishes (26 Oct: the
/// short acknowledgement about 2.5 s after he finishes, not faster). It also outlasts Smart Turn's last say on a pause
/// on his microphones (its 2.5 s silence ceiling, crates/listen/README.md).
pub(crate) const TURN_RELEASE: Duration = QUIET_AFTER;
/// The longest a turn stays open after the send, whatever is still heard: nothing is held forever. Past it the usual
/// rules apply (a line that would start while he talks is skipped and the agent told).
pub(crate) const TURN_MAX: Duration = Duration::from_secs(30);
/// How long after an end of speech on his microphone Smart Turn's final may still come (its 2.5 s ceiling counts from
/// his last voice, the end of speech 300 ms after it, plus the decode). An end of speech whose final never comes
/// (noise without words, a gap) keeps the turn open no longer than this.
pub(crate) const FINAL_WAIT: Duration = Duration::from_millis(3_000);
// ---- end ----
/// What waiting agent speech does now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Floor {
    /// Toby is quiet: go on.
    Free,
    /// Toby stopped less than `QUIET_AFTER` ago: wait out the pause.
    Held,
    /// He is talking as the line would start, or an earlier line of this reply was skipped: it never plays and is
    /// never shown; the agent is told.
    Skipped,
    /// His words reached the agent (`drop_held`), or the line was cancelled while it waited: it never plays.
    Dropped,
}

/// Whose voice a microphone's open speech is, as far as the hold knows (bug note 2026-11-07T04-31-47).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Heard {
    /// The speaker check has not answered yet.
    Unverified,
    /// Toby's, and why the hold believes it.
    Toby(&'static str),
    /// Another voice, Heimdall's echo, or too quiet to be speech.
    NotUser(&'static str),
}
/// Why an onset on a microphone no check judges counts as his.
const UNCHECKED: &str = "speech onset (no speaker check on this microphone)";
/// One microphone's open speech.
struct Talk {
    /// It counts as Toby's turn (it did not start over Heimdall, or the barge-in claimed it).
    counted: bool,
    heard: Heard,
    since: Instant,
    /// When a waiting line first looked at it while it was unverified (`VERIFY_MAX` counts from here).
    looked: Option<Instant>,
}
impl Talk {
    fn user(&self) -> bool {
        self.counted && matches!(self.heard, Heard::Toby(_))
    }
}
#[derive(Default)]
struct State {
    /// Microphones in speech now: whether it counts as Toby's turn, and whose voice it is.
    talking: HashMap<String, Talk>,
    /// Microphones whose speech the speaker check judges (`verify`).
    verified: std::collections::HashSet<String>,
    /// `VERIFY_MAX`, unless a test shortens it.
    verify_max: Option<Duration>,
    /// When Toby's last counted speech ended.
    ended: Option<Instant>,
    /// Agent speech waiting for him (each waiting synthesizer or speaker counts once).
    waiting: usize,
    /// Bumped by `drop_held`: lines waiting then never play.
    dropped: u64,
    /// A line was skipped because he was talking: the rest of that reply is skipped too, until `resume`.
    skipping: bool,
    /// `QUIET_AFTER`, unless a test lengthens it.
    quiet: Option<Duration>,
    /// night1130 review-fixes: the voice bank's "an acknowledgement waits for its moment" (`link_ack`). A reply waits
    /// behind it: the ack is the newest wake's first word, the reply comes after it.
    ack: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    // ---- night1206 silentsend ----
    /// When a decider send opened his turn (`TobyVoice::open_turn`); None once it has ended.
    turn: Option<Instant>,
    /// His microphones whose speech ended with Smart Turn's final not in yet, and when it ended.
    awaiting: HashMap<String, Instant>,
    /// The send-context `through`s of his lines that steer the open turn (`mark_steer`).
    steers: Vec<u64>,
    /// `TURN_MAX`, unless a test shortens it.
    turn_max: Option<Duration>,
    /// A wake sound waits for the turn's end (pipeline/silent_send.rs `wake_sound_after_turn`): one at a time.
    wake_held: bool,
    // ---- end ----
    // ---- night1208 voice ---- `silent_send::CUE_TALK_WAIT`, unless a test changes it (bug note 2026-12-07T15-52-56).
    cue_wait: Option<Duration>,
    // ---- end ----
}
impl State {
    /// Confirmed Toby speech on a microphone now.
    fn talking(&self) -> bool {
        self.talking.values().any(Talk::user)
    }
    /// Counted speech waiting for the speaker check, within `VERIFY_MAX` of the first look at it.
    fn unverified(&self, now: Instant) -> bool {
        let max = self.verify_max.unwrap_or(VERIFY_MAX);
        self.talking.values().any(|t| t.counted && t.heard == Heard::Unverified && t.looked.is_none_or(|at| now.saturating_duration_since(at) < max))
    }
    /// What made the hold count Toby as talking, for its log line.
    fn trigger(&self, now: Instant) -> String {
        self.talking.iter().filter(|(_, t)| t.user()).map(|(source, t)| {
            let why = match t.heard { Heard::Toby(why) => why, _ => "" };
            format!("{source}, speaking for {:.1} s, {why}", now.saturating_duration_since(t.since).as_secs_f64())
        }).collect::<Vec<_>>().join("; ")
    }
    fn holds(&self, now: Instant) -> bool {
        self.talking() || self.unverified(now) || self.ended.is_some_and(|at| now.saturating_duration_since(at) < self.quiet.unwrap_or(QUIET_AFTER))
    }
    // ---- night1206 silentsend ----
    /// His turn has not ended yet: he talks (or an onset waits for the speaker check), an utterance of his waits for
    /// Smart Turn's final, or his last end of speech is less than `TURN_RELEASE` ago.
    fn turn_holds(&self, now: Instant) -> bool {
        self.talking()
            || self.unverified(now)
            || self.ended.is_some_and(|at| now.saturating_duration_since(at) < self.quiet.unwrap_or(TURN_RELEASE))
            || self.awaiting.values().any(|&end| now.saturating_duration_since(end) < FINAL_WAIT)
    }
    /// Whether the turn a send opened is still open; once it has ended (or `TURN_MAX` passed) it is closed for good.
    fn turn_open(&mut self, now: Instant) -> bool {
        let Some(since) = self.turn else { return false };
        let open_for = now.saturating_duration_since(since);
        let max = self.turn_max.unwrap_or(TURN_MAX);
        if open_for < max && self.turn_holds(now) {
            return true;
        }
        let why = if open_for >= max { "its time limit" } else { "his quiet" };
        self.close_turn(&format!("{why}, {:.1} s after the send", open_for.as_secs_f64()));
        false
    }
    fn close_turn(&mut self, why: &str) {
        // The steers stay: a line he added may close the turn by its own final a moment before its wake is marked as a
        // steer (review 7 Dec); only a new turn clears them (`open_turn`).
        if self.turn.take().is_some() {
            let held = if self.waiting > 0 { format!("; {} waiting line(s) may play now", self.waiting) } else { String::new() };
            eprintln!("Hold: user's turn ended ({why}){held}");
        }
    }
    // ---- end ----
}
#[derive(Default)]
pub(crate) struct OwnerVoice {
    state: Mutex<State>,
    /// Heimdall's audio is reaching the speaker: from the first sample to the last (speak's speaking flag, set in
    /// `attach_speech_level`). Speech that starts meanwhile is not Toby's turn by itself.
    audible: AtomicBool,
    /// `audible` is maintained: speak's speaking hook reports to these `Tools` (the app with its island; not unit
    /// tests). Per instance, not per process: a test that attached the hooks made every later `Tools` in the same
    /// test process defer to an `audible` nobody kept (bug note 2026-12-04T02-10-00, the barge-in test beside the
    /// supervisor tests).
    hooked: AtomicBool,
}
impl OwnerVoice {
    /// Speak's speaking hook reports to this hold from now on (`attach_speech_level`).
    pub(crate) fn hook(&self) {
        self.hooked.store(true, Ordering::Release);
    }
    pub(crate) fn set_audible(&self, on: bool) {
        self.audible.store(on, Ordering::Release);
    }
    pub(crate) fn audible(&self) -> bool {
        self.audible.load(Ordering::Acquire)
    }
    /// A microphone's speech started (`on`) or ended. `over_heimdall`: Heimdall was speaking when it started.
    pub(crate) fn set(&self, source: &str, on: bool, over_heimdall: bool) {
        let mut state = self.state.lock().unwrap();
        let now = Instant::now();
        if on {
            // The worker thread and the pipeline both report an onset; the first report decides, unless a later one
            // finds Heimdall quiet.
            let heard = if state.verified.contains(source) { Heard::Unverified } else { Heard::Toby(UNCHECKED) };
            let talk = state.talking.entry(source.into()).or_insert(Talk { counted: false, heard, since: now, looked: None });
            talk.counted |= !over_heimdall;
        } else if let Some(talk) = state.talking.remove(source) {
            // Speech that was not his voice starts no pause; unverified speech does (it may have been him).
            if talk.counted && !matches!(talk.heard, Heard::NotUser(_)) {
                state.ended = Some(now);
                // ---- night1206 silentsend ---- Smart Turn's final for it is still to come (`final_arrived`).
                state.awaiting.insert(source.into(), now);
            }
        }
    }
    /// Whether the speaker check judges speech on `source` (the pipeline says so at each onset): its onsets wait for
    /// the check instead of counting as his at once.
    pub(crate) fn verify(&self, source: &str, on: bool) {
        let mut state = self.state.lock().unwrap();
        if on { state.verified.insert(source.into()); } else { state.verified.remove(source); }
        // The worker thread may have reported this onset a moment before the pipeline said whether it is checked.
        if let Some(talk) = state.talking.get_mut(source) {
            match talk.heard {
                Heard::Toby(UNCHECKED) if on => talk.heard = Heard::Unverified,
                Heard::Unverified if !on => talk.heard = Heard::Toby(UNCHECKED),
                _ => {}
            }
        }
    }
    /// The speaker check's verdict on the open speech on `source`: `Some(true)` his voice, `Some(false)` not (another
    /// voice, Heimdall's echo, too quiet), `None` unsure (it stays as it was). Speech confirmed as his stays his.
    pub(crate) fn heard(&self, source: &str, toby: Option<bool>, why: &'static str) {
        let mut state = self.state.lock().unwrap();
        let waiting = state.waiting;
        let Some(talk) = state.talking.get_mut(source) else { return };
        match (toby, talk.heard) {
            (Some(true), Heard::Unverified | Heard::NotUser(_)) => talk.heard = Heard::Toby(why),
            (Some(false), Heard::Unverified) => {
                talk.heard = Heard::NotUser(why);
                if waiting > 0 && talk.counted {
                    eprintln!("Hold: speech on {source} is not the user's ({why}); the reply waiting for it plays");
                }
            }
            _ => {}
        }
    }
    /// The open speech on `source` waits for the speaker check (the barge-in's checks run for it while agent speech
    /// is queued).
    pub(crate) fn unverified(&self, source: &str) -> bool {
        self.state.lock().unwrap().talking.get(source).is_some_and(|t| t.counted && t.heard == Heard::Unverified)
    }
    #[cfg(test)]
    pub(crate) fn set_verify_max(&self, max: Duration) {
        self.state.lock().unwrap().verify_max = Some(max);
    }
    /// The barge-in stopped Heimdall for this speech: it is Toby's turn now.
    pub(crate) fn claim(&self) {
        let mut state = self.state.lock().unwrap();
        for talk in state.talking.values_mut() {
            talk.counted = true;
            talk.heard = Heard::Toby("the barge-in stopped Heimdall for his voice");
        }
    }
    /// How long ago Toby's last own speech on a microphone ended (None: none since start; arrival settle).
    pub(crate) fn spoke_ago(&self) -> Option<Duration> {
        self.state.lock().unwrap().ended.map(|at| at.elapsed())
    }
    /// Toby is talking, or stopped less than `QUIET_AFTER` ago.
    pub(crate) fn holds(&self) -> bool {
        self.state.lock().unwrap().holds(Instant::now())
    }
    /// Agent speech is waiting for him.
    pub(crate) fn waiting(&self) -> bool {
        self.state.lock().unwrap().waiting > 0
    }
    /// Agent speech is not audible yet and will wait for him before its first sample: it is not Heimdall speaking, so
    /// no barge-in judges (and cuts) a line he has not heard while it is still being synthesized.
    pub(crate) fn defers(&self) -> bool {
        self.defers_given(self.hooked.load(Ordering::Acquire), self.audible())
    }
    fn defers_given(&self, hooked: bool, audible: bool) -> bool {
        self.waiting() || (hooked && !audible && self.holds())
    }
    /// One waiting line's view of the hold (`Waiter::floor`).
    pub(crate) fn waiter(&self) -> Waiter<'_> {
        Waiter { toby: self, counted: false, dropped: self.state.lock().unwrap().dropped }
    }
    /// Blocks until Toby's pause is over (`Free`), the line is skipped because he is talking (`Skipped`), or it is
    /// dropped or `cancelled` says to give up (Stop, Speaking off, a newer interrupt) (`Dropped`). Never `Held`.
    pub(crate) fn wait(&self, cancelled: &dyn Fn() -> bool) -> Floor {
        let mut waiter = self.waiter();
        loop {
            if cancelled() {
                return Floor::Dropped;
            }
            match waiter.floor() {
                Floor::Held => std::thread::sleep(POLL),
                floor => return floor,
            }
        }
    }
    /// ---- night1130 review-fixes ---- The voice bank's flag for an acknowledgement waiting for its moment
    /// (`voice_bank::play_ack_after`): while it is set, a reply that has not started waits (`look`).
    pub(crate) fn link_ack(&self, waiting: std::sync::Arc<std::sync::atomic::AtomicBool>) {
        let mut state = self.state.lock().unwrap();
        if state.ack.as_ref().is_none_or(|a| !std::sync::Arc::ptr_eq(a, &waiting)) { state.ack = Some(waiting); }
    }
    /// Toby's turn for an acknowledgement now, by the same rule as every line (bridge/speech_gate.rs `turn`): `Skipped`
    /// while he talks, `Held` in his pause or while an onset waits for the speaker check, else `Free`. An ack is the
    /// newest wake's, so a reply's latch and his words' drop do not apply, and it counts in no waiting line.
    pub(crate) fn ack_floor(&self) -> Floor {
        let mut state = self.state.lock().unwrap();
        let now = Instant::now();
        // Unverified speech this ack now waits on: `VERIFY_MAX` counts from this first look, as for a reply.
        for talk in state.talking.values_mut() {
            if talk.counted && talk.heard == Heard::Unverified && talk.looked.is_none() { talk.looked = Some(now); }
        }
        // ---- night1130 review 1130 #5 ---- an ack never starts while a voice not yet judged is open on his
        // microphones: no `VERIFY_MAX` cap here (after it the floor turned Free while he still talked, and no check
        // ran for a waiting ack to end the wait). The speaker check runs for a waiting ack too (pipeline/barge_in.rs
        // `barge_wanted`): his verdict skips it, another voice's lets it play.
        let open = state.talking.values().any(|t| t.heard == Heard::Unverified);
        // ---- night1206 silentsend ---- his turn after a send is still open: the ack waits for its end.
        let turn = state.turn_open(now);
        let facts = super::speech_gate::Turn { talking: state.talking(), pause: state.holds(now) || open, open: turn, ..Default::default() };
        super::speech_gate::turn(super::speech_gate::Line::Ack, facts)
    }
    /// A wake carrying Toby's words is being delivered: the lines waiting for him now never play (the caller
    /// cancels them next). Whether any was waiting; a line already playing is the barge-in's.
    pub(crate) fn drop_held(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.waiting == 0 {
            return false;
        }
        state.dropped += 1;
        true
    }
    /// A line has been skipped since the last `resume`: later lines of the reply are skipped too.
    pub(crate) fn skipping(&self) -> bool {
        self.state.lock().unwrap().skipping
    }
    /// The skipped reply is over (his words reached the agent, or its turn ended and its lines settled): lines play
    /// again, by the same rules.
    pub(crate) fn resume(&self) {
        self.state.lock().unwrap().skipping = false;
    }
    #[cfg(test)]
    pub(crate) fn set_quiet(&self, quiet: Duration) {
        self.state.lock().unwrap().quiet = Some(quiet);
    }
    // ---- night1206 silentsend ----
    /// The decider sent one of his lines and the agent starts on it now: his turn stays open until it has really
    /// ended (module docs). A turn already open goes on from its own send.
    pub(crate) fn open_turn(&self) {
        let mut state = self.state.lock().unwrap();
        let now = Instant::now();
        if !state.turn_open(now) {
            state.turn = Some(now);
            state.steers.clear();
        }
    }
    /// His turn after a decider send is still open: lines wait, and his words steer the run.
    pub(crate) fn turn_open(&self) -> bool {
        self.state.lock().unwrap().turn_open(Instant::now())
    }
    /// Ends the open turn now (Stop, a send that never went out).
    pub(crate) fn close_turn(&self, why: &str) {
        self.state.lock().unwrap().close_turn(why);
    }
    pub(crate) fn awaiting_final(&self) -> bool {
        let state = self.state.lock().unwrap();
        let now = Instant::now();
        state.awaiting.values().any(|&end| now.saturating_duration_since(end) < FINAL_WAIT)
    }
    /// Smart Turn's final for his speech on `source` is in: that utterance no longer keeps the turn open.
    pub(crate) fn final_arrived(&self, source: &str) {
        self.state.lock().unwrap().awaiting.remove(source);
    }
    /// His line through `through` goes to the agent as a steer of the open turn: its wake drops no waiting line. The
    /// caller read the turn open when the line's final came in; the turn may have closed since (review 7 Dec), so this
    /// records either way.
    pub(crate) fn mark_steer(&self, through: u64) {
        let mut state = self.state.lock().unwrap();
        if !state.steers.contains(&through) {
            state.steers.push(through);
        }
    }
    /// Whether the wake through `through` steers the open turn (taken once). Its words were added to the turn, so the
    /// lines waiting for the turn's end stay (`Tools::drop_held_speech` is not asked).
    pub(crate) fn take_steer(&self, through: u64) -> bool {
        let mut state = self.state.lock().unwrap();
        let before = state.steers.len();
        state.steers.retain(|&t| t != through);
        state.steers.len() != before
    }
    /// Blocks until the open turn has ended (at most `TURN_MAX` from its send) or `cancelled` says to give up. Whether
    /// it ended.
    pub(crate) fn wait_turn(&self, cancelled: &dyn Fn() -> bool) -> bool {
        loop {
            if cancelled() {
                return false;
            }
            if !self.turn_open() {
                return true;
            }
            std::thread::sleep(POLL);
        }
    }
    /// A wake sound is to wait for the turn's end: true for the first such sound, false while one already waits.
    pub(crate) fn claim_wake_sound(&self) -> bool {
        !std::mem::replace(&mut self.state.lock().unwrap().wake_held, true)
    }
    /// The waiting wake sound has played or been skipped.
    pub(crate) fn release_wake_sound(&self) {
        self.state.lock().unwrap().wake_held = false;
    }
    /// A wake sound is waiting for the turn's end.
    #[cfg(test)]
    pub(crate) fn wake_sound_waiting(&self) -> bool {
        self.state.lock().unwrap().wake_held
    }
    #[cfg(test)]
    pub(crate) fn set_turn_max(&self, max: Duration) {
        self.state.lock().unwrap().turn_max = Some(max);
    }
    // ---- end ----
    // ---- night1208 voice (bug note 2026-12-07T15-52-56) ----
    /// The longest a due wake sound waits for a gap in his speech (pipeline/silent_send.rs `cue_after_his_talk`).
    pub(crate) fn cue_wait(&self, default: Duration) -> Duration {
        self.state.lock().unwrap().cue_wait.unwrap_or(default)
    }
    #[cfg(test)]
    pub(crate) fn set_cue_wait(&self, wait: Duration) {
        self.state.lock().unwrap().cue_wait = Some(wait);
    }
    // ---- end ----
    // ---- night1208 voice (bug note 2026-12-03T22-40-00) ----
    /// The open speech on `source` was judged not his (another voice, Heimdall's echo, the Mac's playback): a line
    /// Heimdall starts over it is not stopped by it (pipeline/barge_in.rs `rejected`).
    pub(crate) fn rejected(&self, source: &str) -> bool {
        self.state.lock().unwrap().talking.get(source).is_some_and(|t| matches!(t.heard, Heard::NotUser(_)))
    }
    // ---- end ----
}

/// A waiting line, counted in `TobyVoice::waiting` while it is held (and dropped, until its interrupt arrives).
pub(crate) struct Waiter<'a> {
    toby: &'a OwnerVoice,
    counted: bool,
    /// `State::dropped` when it began waiting.
    dropped: u64,
}
impl Waiter<'_> {
    /// Looks at the hold now. Free and the count are decided under one lock, so `drop_held` never drops a line that
    /// has started.
    pub(crate) fn floor(&mut self) -> Floor {
        look(self.toby, &mut self.counted, self.dropped)
    }
}
impl Drop for Waiter<'_> {
    fn drop(&mut self) {
        if self.counted {
            self.toby.state.lock().unwrap().waiting -= 1;
        }
    }
}
/// One waiting line's look at the hold (`Waiter::floor`, `StartWaiter::floor`). Only Toby's own microphone counts,
/// in a call or not (night 1127).
fn look(toby: &OwnerVoice, counted: &mut bool, dropped: u64) -> Floor {
    let mut state = toby.state.lock().unwrap();
    let now = Instant::now();
    // Unverified speech this line now waits on: `VERIFY_MAX` counts from this first look.
    for talk in state.talking.values_mut() {
        if talk.counted && talk.heard == Heard::Unverified && talk.looked.is_none() { talk.looked = Some(now); }
    }
    // The rule is the speech gate's, the same for every line (bridge/speech_gate.rs `turn`).
    // night1130 review-fixes (the integrator's ack tests, 30 Nov): an acknowledgement waiting out his pause goes first;
    // the reply waits for it (then for the playback lock while it plays), so a verified turn's ack still plays.
    let ack_first = state.ack.as_ref().is_some_and(|a| a.load(Ordering::Acquire));
    // ---- night1206 silentsend ---- his turn after a send is still open: the line waits for its end.
    let open = state.turn_open(now);
    let facts = super::speech_gate::Turn { dropped: state.dropped != dropped, latched: state.skipping, talking: state.talking(), pause: state.holds(now) || ack_first, open };
    let floor = super::speech_gate::turn(super::speech_gate::Line::Reply, facts);
    if floor == Floor::Skipped && !state.skipping {
        eprintln!("Hold: user was talking when a reply would have played ({}); it is skipped unheard and unshown, and the agent is told", state.trigger(now));
        state.skipping = true;
    }
    let waits = matches!(floor, Floor::Held | Floor::Dropped);
    if waits != *counted {
        if waits { state.waiting += 1 } else { state.waiting -= 1 }
        *counted = waits;
    }
    floor
}
/// The same look, owned by the stream (`speak::PlaybackStream::with_start_check`): the output asks it right before
/// its first sample, after its pre-buffer (night 1022 review: up to 1.2 s passed after the hold said Free).
struct StartWaiter {
    toby: std::sync::Arc<OwnerVoice>,
    counted: bool,
    dropped: u64,
}
impl StartWaiter {
    fn may_start(&mut self) -> speak::MayStart {
        match look(&self.toby, &mut self.counted, self.dropped) {
            Floor::Free => speak::MayStart::Start,
            Floor::Held => speak::MayStart::Wait,
            Floor::Skipped => speak::MayStart::Skip(anyhow::anyhow!(hold_skipped())),
            Floor::Dropped => speak::MayStart::Drop,
        }
    }
}
impl Drop for StartWaiter {
    fn drop(&mut self) {
        if self.counted {
            self.toby.state.lock().unwrap().waiting -= 1;
        }
    }
}

/// Agent speech output that starts no sample while Toby holds the floor. Meanwhile it takes the synthesizer's audio
/// into the stream's own buffer, so synthesis never waits on it.
pub(super) struct HeldOutput<O> {
    pub(super) inner: O,
    pub(super) toby: std::sync::Arc<OwnerVoice>,
}
impl<O: speak::AudioOutput> speak::AudioOutput for HeldOutput<O> {
    fn output(&mut self, audio: &speak::Audio, cancel: &dyn Fn() -> bool) -> anyhow::Result<()> {
        match self.toby.wait(cancel) {
            Floor::Free => self.inner.output(audio, cancel),
            Floor::Skipped => Err(anyhow::anyhow!(hold_skipped())),
            Floor::Held | Floor::Dropped => Ok(()),
        }
    }
    fn output_stream(&mut self, mut chunks: speak::PlaybackStream, cancel: &dyn Fn() -> bool, signal: speak::Cancellation) -> anyhow::Result<()> {
        let stop = || cancel() || signal.cancelled();
        let mut waiter = self.toby.waiter();
        // The producer is still sending.
        let mut open = true;
        let mut dropped = None;
        // Until the first audio is here and Toby is quiet. Dropping the stream unplayed ends its producer; the queue
        // reports the job cancelled (Stop, a drop) or failed (`hold_skipped`), unheard.
        loop {
            if stop() {
                return Ok(());
            }
            match waiter.floor() {
                Floor::Free if chunks.has_audio() || !open => break,
                Floor::Free => open = chunks.take_ready(FIRST_POLL),
                Floor::Held if open => open = chunks.take_ready(POLL),
                Floor::Held => std::thread::sleep(POLL),
                Floor::Skipped => return Err(anyhow::anyhow!(hold_skipped())),
                // The queue interrupt that cancels it follows at once; until then it neither plays nor blocks.
                Floor::Dropped => {
                    if dropped.get_or_insert_with(Instant::now).elapsed() > DROP_GRACE {
                        return Ok(());
                    }
                    if open { open = chunks.take_ready(POLL) } else { std::thread::sleep(POLL) }
                }
            }
        }
        let dropped = waiter.dropped;
        drop(waiter);
        // Asked again right before the first sample, after the output's pre-buffer.
        let mut start = StartWaiter { toby: self.toby.clone(), counted: false, dropped };
        self.inner.output_stream(chunks.with_start_check(move || start.may_start()), cancel, signal)
    }
}

/// Agent speech synthesis that starts only once Toby's pause is over, and never when he is talking as its line comes
/// up (the line is skipped unsynthesized). Once started it never waits for him: the speaker does (`HeldOutput`).
pub(super) struct HeldSynth<S> {
    pub(super) inner: S,
    pub(super) toby: std::sync::Arc<OwnerVoice>,
}
impl<S> HeldSynth<S> {
    fn turn(&self, cancel: &dyn Fn() -> bool) -> anyhow::Result<()> {
        match self.toby.wait(cancel) {
            Floor::Free => Ok(()),
            Floor::Skipped => Err(anyhow::anyhow!(hold_skipped())),
            Floor::Held | Floor::Dropped => anyhow::bail!("speech interrupted"),
        }
    }
}
impl<S: speak::Synthesizer> speak::Synthesizer for HeldSynth<S> {
    // voice (night 1022): the speed reaches playback's pre-buffer through every wrapper.
    fn gpu_heavy(&self) -> bool { self.inner.gpu_heavy() }
    fn pace(&self) -> f32 { self.inner.pace() }
    fn synthesize(&mut self, text: &str, lang: &str, cancel: &dyn Fn() -> bool) -> anyhow::Result<speak::Audio> {
        crate::latency::tts_started(); // Latency map (lab/latency).
        self.inner.synthesize(text, lang, cancel)
    }
    fn stream(&mut self, text: &str, lang: &str, cancel: &dyn Fn() -> bool, emit: &mut dyn FnMut(&speak::Audio) -> anyhow::Result<()>) -> anyhow::Result<speak::Audio> {
        self.turn(cancel)?;
        crate::latency::tts_started(); // Latency map (lab/latency): synthesis starts after the reply hold.
        self.inner.stream(text, lang, cancel, emit)
    }
    fn stream_packets(&mut self, text: &str, lang: &str, cancel: &dyn Fn() -> bool, emit: &mut dyn FnMut(speak::SpeechPacket) -> anyhow::Result<()>) -> anyhow::Result<speak::Audio> {
        self.turn(cancel)?;
        crate::latency::tts_started(); // Latency map (lab/latency): synthesis starts after the reply hold.
        self.inner.stream_packets(text, lang, cancel, emit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use speak::AudioOutput;
    use std::sync::{atomic::{AtomicBool, AtomicU64}, mpsc, Arc};

    /// Records when the first sample reached the speaker.
    struct Speaker(Arc<Mutex<Option<Instant>>>);
    impl speak::AudioOutput for Speaker {
        fn output(&mut self, _: &speak::Audio, _: &dyn Fn() -> bool) -> anyhow::Result<()> {
            self.0.lock().unwrap().get_or_insert_with(Instant::now);
            Ok(())
        }
    }
    fn stream() -> speak::PlaybackStream {
        let (tx, rx) = mpsc::channel();
        tx.send(speak::PlaybackChunk { audio: speak::Audio { samples: vec![0.1; 64], sample_rate: 44_100, first_audio_ms: 0., synthesis_ms: 0. }, generation: 0, label: None }).unwrap();
        speak::PlaybackStream::new(rx, Arc::new(AtomicU64::new(0)))
    }
    fn play(toby: &Arc<OwnerVoice>, cancel: Arc<AtomicBool>) -> (std::thread::JoinHandle<()>, Arc<Mutex<Option<Instant>>>) {
        let (thread, heard) = try_play(toby, cancel);
        (std::thread::spawn(move || thread.join().unwrap().unwrap()), heard)
    }
    /// `play`, with the speaker's result (a line given up at the limit fails).
    fn try_play(toby: &Arc<OwnerVoice>, cancel: Arc<AtomicBool>) -> (std::thread::JoinHandle<anyhow::Result<()>>, Arc<Mutex<Option<Instant>>>) {
        let heard = Arc::new(Mutex::new(None));
        let mut output = HeldOutput { inner: Speaker(heard.clone()), toby: toby.clone() };
        let thread = std::thread::spawn(move || {
            let c = cancel.clone();
            output.output_stream(stream(), &|| c.load(Ordering::Acquire), speak::Cancellation::new(move || cancel.load(Ordering::Acquire)))
        });
        (thread, heard)
    }

    /// Toby's pause in these tests (`TobyVoice::set_quiet`), so they do not sleep out the real `QUIET_AFTER` (2.2 s)
    /// again and again. `DROP_GRACE` stays derived from the real one, so a dropped line's grace still outlasts it.
    const QUIET: Duration = Duration::from_millis(300);
    /// A hold whose pause is `QUIET`.
    fn quick() -> Arc<OwnerVoice> {
        let toby = Arc::new(OwnerVoice::default());
        toby.set_quiet(QUIET);
        toby
    }

    /// Toby, in his pause (`set` on then off): the window in which a line waits instead of being skipped.
    fn pause(toby: &OwnerVoice) {
        toby.set("mic:1", true, false);
        toby.set("mic:1", false, false);
    }

    /// Bug note 21 Oct 18:42: a reply that would start while Toby is talking is skipped, not held for later: it never
    /// reaches the speaker, fails with `hold_skipped` at once, and nothing waits.
    #[test]
    fn a_reply_that_would_start_while_toby_talks_is_skipped() {
        let toby = Arc::new(OwnerVoice::default());
        toby.set("mic:1", true, false);
        let began = Instant::now();
        let (thread, heard) = try_play(&toby, Arc::new(AtomicBool::new(false)));
        let error = thread.join().unwrap().expect_err("skipped, not played");
        assert_eq!(error.to_string(), hold_skipped());
        assert!(began.elapsed() < Duration::from_millis(200), "skipped at once, not held: {:?}", began.elapsed());
        assert!(heard.lock().unwrap().is_none(), "never over him");
        assert!(!toby.waiting() && toby.skipping());
        // Synthesis that has not started is skipped the same way (`HeldSynth`).
        assert_eq!(toby.wait(&|| false), Floor::Skipped);
    }
    /// Bug note 2026-11-07T04-31-47: on a microphone the speaker check judges, an onset alone never skips a reply. The
    /// line waits for the check: another voice (game sound, the room) lets it play while that speech goes on, his
    /// voice skips it, and with no answer it plays after `VERIFY_MAX`. Unverified speech that ends still leaves his
    /// pause; speech that was not his leaves none.
    #[test]
    fn an_onset_the_speaker_check_has_not_confirmed_never_skips_a_reply() {
        // Another voice: the waiting line plays, with the speech still open.
        let toby = Arc::new(OwnerVoice::default());
        toby.verify("mic:1", true);
        toby.set("mic:1", true, false);
        assert!(toby.unverified("mic:1") && toby.holds());
        let (thread, heard) = try_play(&toby, Arc::new(AtomicBool::new(false)));
        std::thread::sleep(Duration::from_millis(150));
        assert!(heard.lock().unwrap().is_none() && toby.waiting() && !toby.skipping(), "held for the check, not skipped");
        toby.heard("mic:1", Some(false), "another voice by speaker check");
        thread.join().unwrap().expect("played");
        assert!(heard.lock().unwrap().is_some() && !toby.skipping());
        toby.set("mic:1", false, false);
        assert!(!toby.holds(), "speech that was not his starts no pause");
        // His voice: the waiting line is skipped.
        let toby = Arc::new(OwnerVoice::default());
        toby.verify("mic:1", true);
        toby.set("mic:1", true, false);
        let (thread, heard) = try_play(&toby, Arc::new(AtomicBool::new(false)));
        std::thread::sleep(Duration::from_millis(100));
        toby.heard("mic:1", None, "");
        std::thread::sleep(Duration::from_millis(100));
        assert!(toby.waiting(), "an unsure window decides nothing");
        toby.heard("mic:1", Some(true), "his voice by speaker check");
        assert_eq!(thread.join().unwrap().expect_err("skipped").to_string(), hold_skipped());
        assert!(heard.lock().unwrap().is_none() && toby.skipping());
        toby.heard("mic:1", Some(false), "another voice by speaker check");
        assert!(toby.holds(), "confirmed speech stays his");
        // No answer: it plays after `VERIFY_MAX` from its first look.
        let toby = Arc::new(OwnerVoice::default());
        toby.set_verify_max(Duration::from_millis(300));
        toby.verify("mic:1", true);
        toby.set("mic:1", true, false);
        let began = Instant::now();
        let (thread, heard) = play(&toby, Arc::new(AtomicBool::new(false)));
        thread.join().unwrap();
        let at = heard.lock().unwrap().expect("played");
        assert!(at.duration_since(began) >= Duration::from_millis(300) && !toby.skipping());
        // Unverified speech that ends leaves his pause.
        toby.set("mic:1", false, false);
        assert!(toby.holds());
        // The pipeline says a moment after the worker's onset whether the check runs; no check: his at once.
        let toby = OwnerVoice::default();
        toby.set("mic:2", true, false);
        toby.verify("mic:2", true);
        assert!(toby.unverified("mic:2"));
        toby.verify("mic:2", false);
        assert!(!toby.unverified("mic:2") && toby.state.lock().unwrap().talking());
    }
    /// The skip latches: the reply's next line is skipped even once he is quiet (never the second half of a reply
    /// without its first), until `resume`; then lines play again.
    #[test]
    fn a_skip_covers_the_rest_of_the_reply_until_resumed() {
        let toby = quick();
        toby.set("mic:1", true, false);
        assert!(try_play(&toby, Arc::new(AtomicBool::new(false))).0.join().unwrap().is_err());
        toby.set("mic:1", false, false);
        std::thread::sleep(QUIET + POLL);
        assert!(!toby.holds());
        let (thread, heard) = try_play(&toby, Arc::new(AtomicBool::new(false)));
        assert_eq!(thread.join().unwrap().expect_err("still the skipped reply").to_string(), hold_skipped());
        assert!(heard.lock().unwrap().is_none());
        toby.resume();
        let (thread, heard) = play(&toby, Arc::new(AtomicBool::new(false)));
        thread.join().unwrap();
        assert!(heard.lock().unwrap().is_some(), "a new reply plays");
    }
    /// He has just stopped: the line waits out the pause (not Heimdall speaking meanwhile) and plays after it.
    #[test]
    fn a_reply_ready_in_his_pause_waits_for_the_end_of_it() {
        // Unless a test shortens it, his pause is `QUIET_AFTER` from the end of his speech.
        let real = OwnerVoice::default();
        pause(&real);
        let state = real.state.lock().unwrap();
        let end = state.ended.expect("his speech ended");
        assert!(state.holds(end + QUIET_AFTER - Duration::from_millis(1)) && !state.holds(end + QUIET_AFTER));
        drop(state);
        let toby = quick();
        pause(&toby);
        let ended = Instant::now();
        let (thread, heard) = play(&toby, Arc::new(AtomicBool::new(false)));
        std::thread::sleep(Duration::from_millis(150));
        assert!(heard.lock().unwrap().is_none(), "not inside his pause");
        assert!(toby.waiting(), "waiting speech is not Heimdall speaking");
        thread.join().unwrap();
        let started = heard.lock().unwrap().expect("played after the pause");
        assert!(started.duration_since(ended) >= QUIET, "a pause shorter than the turn end is not the end");
        assert!(started.duration_since(ended) < QUIET + Duration::from_millis(300));
        assert!(!toby.waiting() && !toby.skipping());
    }
    /// He takes up his sentence again inside the pause: the waiting line is skipped, never played afterwards.
    #[test]
    fn he_resumes_within_the_pause_and_the_waiting_reply_is_skipped() {
        let toby = quick();
        pause(&toby);
        let (thread, heard) = try_play(&toby, Arc::new(AtomicBool::new(false)));
        std::thread::sleep(QUIET / 2);
        toby.set("mic:1", true, false);
        assert_eq!(thread.join().unwrap().expect_err("skipped").to_string(), hold_skipped());
        toby.set("mic:1", false, false);
        std::thread::sleep(QUIET + POLL);
        assert!(heard.lock().unwrap().is_none(), "never replayed later");
        assert!(!toby.waiting());
    }
    #[test]
    fn quiet_microphone_plays_at_once_and_stop_while_waiting_plays_nothing() {
        let toby = Arc::new(OwnerVoice::default());
        let (thread, heard) = play(&toby, Arc::new(AtomicBool::new(false)));
        thread.join().unwrap();
        assert!(heard.lock().unwrap().is_some(), "nobody talking: no delay");
        pause(&toby);
        let cancel = Arc::new(AtomicBool::new(false));
        let (thread, heard) = play(&toby, cancel.clone());
        std::thread::sleep(Duration::from_millis(100));
        cancel.store(true, Ordering::Release);
        thread.join().unwrap();
        assert!(heard.lock().unwrap().is_none(), "Stop while waiting: nothing plays");
        assert!(!toby.waiting());
    }
    #[test]
    fn speech_over_heimdall_holds_nothing_until_the_barge_in_claims_it() {
        let toby = Arc::new(OwnerVoice::default());
        // Heimdall's own voice on the microphone (or Toby over it): the next line is not held or skipped.
        toby.set("mic:1", true, true);
        assert!(!toby.holds());
        let (thread, heard) = play(&toby, Arc::new(AtomicBool::new(false)));
        thread.join().unwrap();
        assert!(heard.lock().unwrap().is_some() && !toby.skipping());
        // A second report of the same onset after Heimdall went quiet counts it.
        toby.set("mic:1", true, false);
        assert!(toby.holds());
        let claimed = OwnerVoice::default();
        claimed.set("mic:2", true, true);
        assert!(!claimed.holds());
        claimed.claim();
        assert!(claimed.holds(), "the barge-in stopped Heimdall for him: his turn");
        claimed.set("mic:2", false, false);
        assert!(claimed.holds(), "and the pause after it");
        // In the app (speaking flag maintained): his turn, nothing audible yet, so a line still being synthesized is
        // not Heimdall speaking; once audible it is.
        assert!(claimed.defers_given(true, false) && !claimed.defers_given(true, true) && !claimed.defers_given(false, false));
        // An uncounted end never starts a pause.
        let fresh = OwnerVoice::default();
        fresh.set("mic:1", true, true);
        fresh.set("mic:1", false, false);
        assert!(!fresh.holds());
    }

    /// Bug note 2026-12-04T02-10-00: `speech_the_hold_rejected_never_stops_the_reply_it_released` failed whenever a
    /// supervisor test had attached the speech hooks earlier in the same test process: the process-wide "hooked" flag
    /// made its hold defer to an audible flag nobody kept, so Heimdall counted as silent and his talk-over as a hold
    /// check. The hooks mark the `Tools` they report to, and only that one.
    #[test]
    fn speech_hooks_attached_for_one_tools_leave_anothers_hold_alone() {
        let d = tempfile::tempdir().unwrap();
        let app = Arc::new(crate::bridge::Tools::new(d.path(), &d.path().join("data")));
        crate::bridge::attach_speech_level(Some(ui::Ui::handle()), Arc::downgrade(&app));
        let other = OwnerVoice::default();
        other.set("mic:2", true, true);
        other.claim();
        assert!(other.holds() && !other.waiting());
        assert!(!other.defers(), "no hook reports to it: its line is Heimdall speaking, as before any hook");
        app.toby.set("mic:1", true, true);
        app.toby.claim();
        assert!(app.toby.defers(), "the hooked one waits for its audio to be audible");
        app.toby.set_audible(true);
        assert!(!app.toby.defers());
    }

    /// Night review 20 Oct (1): the held speaker takes the synthesizer's audio as it comes, so a synthesizer far ahead
    /// of the speech queue's bounded channel never waits on Toby's pause; all of it plays, in order, after it.
    #[test]
    fn a_held_line_never_blocks_its_synthesizer() {
        struct Chunks(Arc<Mutex<Vec<f32>>>);
        impl speak::AudioOutput for Chunks {
            fn output(&mut self, audio: &speak::Audio, _: &dyn Fn() -> bool) -> anyhow::Result<()> {
                self.0.lock().unwrap().push(audio.samples[0]);
                Ok(())
            }
        }
        let toby = Arc::new(OwnerVoice::default());
        // Longer than the 400 ms the synthesizer may take below, so its audio is all in before the pause ends.
        toby.set_quiet(Duration::from_millis(800));
        pause(&toby);
        // The speech queue's channel: eight chunks.
        let (tx, rx) = mpsc::sync_channel(8);
        let synthesizer = std::thread::spawn(move || {
            let began = Instant::now();
            for n in 0..60 {
                let audio = speak::Audio { samples: vec![n as f32; 32], sample_rate: 44_100, first_audio_ms: 0., synthesis_ms: 0. };
                tx.send(speak::PlaybackChunk { audio, generation: 0, label: None }).unwrap();
            }
            began.elapsed()
        });
        let heard = Arc::new(Mutex::new(vec![]));
        let mut output = HeldOutput { inner: Chunks(heard.clone()), toby: toby.clone() };
        let speaker = std::thread::spawn(move || {
            output.output_stream(speak::PlaybackStream::new(rx, Arc::new(AtomicU64::new(0))), &|| false, speak::Cancellation::new(|| false))
        });
        let sent = synthesizer.join().unwrap();
        assert!(sent < Duration::from_millis(400), "the synthesizer waited on Toby: {sent:?}");
        assert!(heard.lock().unwrap().is_empty(), "nothing inside his pause");
        speaker.join().unwrap().unwrap();
        assert_eq!(*heard.lock().unwrap(), (0..60).map(|n| n as f32).collect::<Vec<_>>());
    }

    /// Night review 20 Oct (6): his words reached the agent, so the line waiting out his pause is dropped. It never
    /// plays, not even when the pause ends before the queue interrupt arrives; with nothing waiting, nothing is dropped.
    #[test]
    fn a_dropped_line_never_plays() {
        let toby = quick();
        assert!(!toby.drop_held(), "nothing waiting");
        pause(&toby);
        let cancel = Arc::new(AtomicBool::new(false));
        let (thread, heard) = play(&toby, cancel.clone());
        std::thread::sleep(Duration::from_millis(100));
        assert!(toby.drop_held());
        // His pause ends long before `DROP_GRACE`, with the queue interrupt still to come.
        std::thread::sleep(QUIET + Duration::from_millis(200));
        assert!(heard.lock().unwrap().is_none(), "dropped: never plays");
        assert!(toby.waiting(), "still not Heimdall speaking until it is cancelled");
        cancel.store(true, Ordering::Release);
        thread.join().unwrap();
        assert!(heard.lock().unwrap().is_none() && !toby.waiting());
        // A later line is not affected.
        let (thread, heard) = play(&toby, Arc::new(AtomicBool::new(false)));
        thread.join().unwrap();
        assert!(heard.lock().unwrap().is_some());
        assert!(!toby.drop_held(), "a line that is playing or done is not dropped");
    }

    /// Night 1022 review (2): the speaker's pre-buffer (up to 1.2 s) runs after the hold said the line may start.
    /// Toby starting during it skips the line before its first sample; Toby pausing during it makes it wait out his
    /// pause, counted as waiting.
    #[test]
    fn toby_starting_during_the_pre_buffer_skips_the_line_before_its_first_sample() {
        /// Gathers (blocked on `go`), then asks the start check as `CoreAudioOutput` does.
        struct Prebuffering { gathering: mpsc::Sender<()>, go: mpsc::Receiver<()>, heard: Arc<Mutex<Option<Instant>>> }
        impl speak::AudioOutput for Prebuffering {
            fn output(&mut self, _: &speak::Audio, _: &dyn Fn() -> bool) -> anyhow::Result<()> { unreachable!() }
            fn output_stream(&mut self, mut chunks: speak::PlaybackStream, _: &dyn Fn() -> bool, _: speak::Cancellation) -> anyhow::Result<()> {
                self.gathering.send(()).unwrap();
                self.go.recv().unwrap();
                loop {
                    match chunks.may_start() {
                        speak::MayStart::Start => { self.heard.lock().unwrap().get_or_insert_with(Instant::now); return Ok(()) }
                        speak::MayStart::Wait => std::thread::sleep(Duration::from_millis(5)),
                        speak::MayStart::Skip(e) => return Err(e),
                        speak::MayStart::Drop => return Ok(()),
                    }
                }
            }
        }
        let run = |toby: &Arc<OwnerVoice>| {
            let (gathering, gathered) = mpsc::channel();
            let (go, wait) = mpsc::channel();
            let heard = Arc::new(Mutex::new(None));
            let mut output = HeldOutput { inner: Prebuffering { gathering, go: wait, heard: heard.clone() }, toby: toby.clone() };
            let thread = std::thread::spawn(move || output.output_stream(stream(), &|| false, speak::Cancellation::new(|| false)));
            gathered.recv_timeout(Duration::from_secs(2)).unwrap();
            (thread, go, heard)
        };
        // He starts talking during the pre-buffer: skipped, never heard, and the rest of the reply with it.
        let toby = Arc::new(OwnerVoice::default());
        let (thread, go, heard) = run(&toby);
        toby.set("mic:1", true, false);
        go.send(()).unwrap();
        let error = thread.join().unwrap().unwrap_err();
        assert_eq!(error.to_string(), hold_skipped());
        assert!(heard.lock().unwrap().is_none() && toby.skipping());
        // He speaks and stops during the pre-buffer: it waits out his pause, then plays.
        let toby = Arc::new(OwnerVoice::default());
        toby.set_quiet(Duration::from_millis(200));
        let (thread, go, heard) = run(&toby);
        // Taken before his pause ends, so a slow machine between the two can only lengthen what is measured.
        let ended = Instant::now();
        pause(&toby);
        go.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(60));
        assert!(toby.waiting(), "waiting for him, so his words can still drop it");
        thread.join().unwrap().unwrap();
        let at = heard.lock().unwrap().expect("played after his pause");
        assert!(at.duration_since(ended) >= Duration::from_millis(200));
        assert!(!toby.waiting() && !toby.skipping());
    }

    // ---- with the real Tools ----

    /// The integrator's ack tests of 30 Nov (lane C's gate meeting lane D's rule): his turn ends, its ack waits out his
    /// pause as a main-voice line does, and the agent's reply arrives meanwhile. The reply has not started (it waits
    /// for him too), so it never cancels the ack: the ack plays first, then the reply. Until this fix the queued reply
    /// skipped the ack as `agent_speech` within ~120 ms.
    #[test]
    fn an_ack_waiting_out_his_pause_plays_before_a_reply_queued_behind_it() {
        struct Heard(std::sync::mpsc::Sender<()>);
        impl speak::AudioOutput for Heard {
            fn output(&mut self, _: &speak::Audio, _: &dyn Fn() -> bool) -> anyhow::Result<()> { let _ = self.0.send(()); Ok(()) }
        }
        let (_t, tools) = crate::voice_bank::tests::tools();
        let clip = crate::voice_bank::tests::add_clip(&tools, "on_it", 800);
        let log = crate::voice_bank::tests::probe(&tools, Duration::from_millis(1));
        tools.toby.set_quiet(Duration::from_millis(250));
        tools.voice("mic:1", true);
        tools.voice("mic:1", false);
        assert_eq!(tools.toby.ack_floor(), Floor::Held, "his pause");
        let (done, outcome) = std::sync::mpsc::channel();
        let gate = crate::bridge::speech_gate::record(crate::bridge::speech_gate::Line::Ack);
        let start = crate::voice_bank::play_ack_after(&tools, clip, "s:1", false, Duration::ZERO, gate, move |r| { let _ = done.send(r); });
        assert_eq!(start.map_err(|s| s.reason), Ok(crate::voice_bank::AckStart::Waiting));
        let (reply, replied) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(Synth, HeldOutput { inner: tools.voice_bank.exclusive(Heard(reply)), toby: tools.toby.clone() });
        tools.test_speak("The island file is renamed.").unwrap();
        assert_eq!(outcome.recv_timeout(Duration::from_secs(3)).unwrap(), Ok(()), "the ack played");
        replied.recv_timeout(Duration::from_secs(3)).expect("then the reply");
        assert_eq!(log.lock().unwrap().len(), 1);
    }

    struct Synth;
    impl speak::Synthesizer for Synth {
        fn synthesize(&mut self, _: &str, _: &str, _: &dyn Fn() -> bool) -> anyhow::Result<speak::Audio> {
            Ok(speak::Audio { samples: vec![0.1; 160], sample_rate: 16_000, first_audio_ms: 0., synthesis_ms: 0. })
        }
    }
    /// Plays until interrupted, reporting its first sample.
    struct Blocking(std::sync::mpsc::Sender<()>);
    impl speak::AudioOutput for Blocking {
        fn output(&mut self, _: &speak::Audio, cancel: &dyn Fn() -> bool) -> anyhow::Result<()> {
            let _ = self.0.send(());
            let deadline = Instant::now() + Duration::from_secs(3);
            while !cancel() && Instant::now() < deadline { std::thread::sleep(Duration::from_millis(2)); }
            Ok(())
        }
    }
    fn notices(rx: &mut tokio::sync::mpsc::UnboundedReceiver<crate::bridge::Command>) -> Vec<(String, String)> {
        let mut out = vec![];
        while let Ok(command) = rx.try_recv() {
            if let crate::bridge::Command::Notice { id, text, .. } = command { out.push((id, text)); }
        }
        out
    }

    /// The notices told so far, waiting up to `within` for at least `count` of them.
    fn notices_within(rx: &mut tokio::sync::mpsc::UnboundedReceiver<crate::bridge::Command>, count: usize, within: Duration) -> Vec<(String, String)> {
        let deadline = Instant::now() + within;
        let mut out = notices(rx);
        while out.len() < count && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
            out.extend(notices(rx));
        }
        out
    }
    fn wakes(told: &(String, String)) -> bool {
        agent::notice::NoticeKind::classify(&told.0, &told.1).wakes()
    }

    /// Mac reply speech routing: the pin `say_as` sets for a phone turn's line on the Mac's AirPods
    /// (`speech_policy::NEXT_PIN`) reaches that line's stream, and a call that queues nothing (Speak Replies off) uses
    /// it up, so it never pins a later line.
    #[test]
    fn a_pin_reaches_its_own_line_only() -> anyhow::Result<()> {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct Pins(std::sync::mpsc::Sender<Option<u32>>);
        impl speak::AudioOutput for Pins {
            fn output(&mut self, _: &speak::Audio, _: &dyn Fn() -> bool) -> anyhow::Result<()> { Ok(()) }
            fn output_stream(&mut self, chunks: speak::PlaybackStream, _: &dyn Fn() -> bool, _: speak::Cancellation) -> anyhow::Result<()> {
                let _ = self.0.send(chunks.pin().map(|p| p.device));
                Ok(())
            }
        }
        let next_pin = &crate::bridge::speech_policy::NEXT_PIN;
        let pin = |device: u32| next_pin.with(|n| *n.borrow_mut() = Some((device, Arc::new(AtomicBool::new(true)))));
        let dir = tempfile::tempdir()?;
        let tools = crate::bridge::Tools::new(dir.path(), dir.path());
        let (tx, rx) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(Synth, Pins(tx));
        let permit = tools.agent_enabled.permit()?;
        tools.enabled.store(false, Ordering::Release);
        pin(7);
        assert!(agent::mcp::ToolHost::speak(&tools, "Not said.", "en", &permit).is_err(), "Speak Replies is off");
        assert!(next_pin.with(|n| n.borrow().is_none()), "the refused call used the pin up");
        tools.enabled.store(true, Ordering::Release);
        agent::mcp::ToolHost::speak(&tools, "A line of the Mac's own.", "en", &permit)?;
        assert_eq!(rx.recv_timeout(Duration::from_secs(2))?, None, "not pinned by an earlier call's pin");
        pin(7);
        agent::mcp::ToolHost::speak(&tools, "Said on his AirPods.", "en", &permit)?;
        assert_eq!(rx.recv_timeout(Duration::from_secs(2))?, Some(7));
        assert!(next_pin.with(|n| n.borrow().is_none()));
        Ok(())
    }

    /// Night pass V1: a line the barge-in cuts reaches the agent as context ("Toby talked over you…", a context
    /// notice, no turn); a line Stop cuts does not.
    #[test]
    fn a_talked_over_line_is_told_to_the_agent_and_a_stopped_one_is_not() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let tools = crate::bridge::Tools::new(dir.path(), dir.path());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        *tools.agent_commands.lock().unwrap() = Some(tx);
        let (started, playing) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(Synth, Blocking(started));
        let permit = tools.agent_enabled.permit()?;
        agent::mcp::ToolHost::speak(&tools, "Your dashboard is open in the browser.", "en", &permit)?;
        playing.recv_timeout(Duration::from_secs(2))?;
        // Toby starts talking over it while it is audible (what `Tools::voice` reports with speak's speaking flag up);
        // the barge-in decides he is talking to Heimdall.
        tools.toby.set("mic:1", true, true);
        assert!(!tools.toby.holds(), "speech over Heimdall is the barge-in's to judge");
        tools.talked_over();
        tools.test_finish_speech()?;
        let told = notices(&mut rx);
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].0.starts_with("unheard-speech:cut:"));
        assert_eq!(told[0].1, "The user talked over you; he heard only the start of: Your dashboard is open in the browser.");
        assert_eq!(agent::notice::NoticeKind::classify(&told[0].0, &told[0].1), agent::notice::NoticeKind::Context, "context, never a turn");
        assert!(tools.toby.holds(), "the barge-in made it his turn: the next line waits");
        tools.voice("mic:1", false);
        // Stop: nothing told.
        agent::mcp::ToolHost::speak(&tools, "Done.", "en", &permit)?;
        playing.recv_timeout(Duration::from_secs(2))?;
        tools.interrupt();
        tools.test_finish_speech()?;
        assert!(notices(&mut rx).is_empty());
        Ok(())
    }

    /// Agent speech waiting out Toby's pause is not Heimdall speaking (no barge-in arms on it) and plays after it.
    #[test]
    fn waiting_speech_is_not_heimdall_speaking() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let tools = crate::bridge::Tools::new(dir.path(), dir.path());
        tools.toby.set_quiet(QUIET);
        let (started, playing) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(Synth, HeldOutput { inner: Blocking(started), toby: tools.toby.clone() });
        tools.voice("mic:1", true);
        tools.voice("mic:1", false);
        tools.test_speak("Got it. Small jobs go to Haiku.")?;
        std::thread::sleep(Duration::from_millis(150));
        assert!(playing.try_recv().is_err(), "not inside his pause");
        assert!(tools.agent_speech_busy() && !tools.heimdall_speaking());
        playing.recv_timeout(Duration::from_secs(3))?;
        assert!(tools.heimdall_speaking(), "playing now");
        tools.interrupt();
        tools.test_finish_speech()?;
        Ok(())
    }

    /// Toby starts talking while the line is still being synthesized: it is skipped at the speaker, and never plays
    /// after he is done.
    #[test]
    fn speech_that_starts_during_synthesis_skips_the_line() -> anyhow::Result<()> {
        struct Slow(std::sync::mpsc::Receiver<()>);
        impl speak::Synthesizer for Slow {
            fn synthesize(&mut self, _: &str, _: &str, _: &dyn Fn() -> bool) -> anyhow::Result<speak::Audio> {
                self.0.recv_timeout(Duration::from_secs(3))?;
                Ok(speak::Audio { samples: vec![0.1; 160], sample_rate: 16_000, first_audio_ms: 0., synthesis_ms: 0. })
            }
        }
        let dir = tempfile::tempdir()?;
        let (tools, mut rx) = tools_with_notices(dir.path())?;
        tools.toby.set_quiet(QUIET);
        let (ready, synthesized) = std::sync::mpsc::channel();
        let (started, playing) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(HeldSynth { inner: Slow(synthesized), toby: tools.toby.clone() }, HeldOutput { inner: Blocking(started), toby: tools.toby.clone() });
        agent::mcp::ToolHost::speak(&tools, "The desktop widget is ready.", "en", &tools.agent_enabled.permit()?)?;
        std::thread::sleep(Duration::from_millis(50));
        tools.voice("mic:1", true);
        ready.send(())?;
        std::thread::sleep(Duration::from_millis(150));
        assert!(!tools.heimdall_speaking(), "not speaking: no barge-in arms");
        tools.voice("mic:1", false);
        tools.toby.final_arrived("mic:1");
        tools.test_finish_speech()?;
        assert!(playing.recv_timeout(QUIET + Duration::from_millis(300)).is_err(), "never played, not even after him");
        let told = notices_within(&mut rx, 1, Duration::from_secs(3));
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].0.starts_with("skipped-reply:") && wakes(&told[0]), "after his pause the agent is woken to answer fresh");
        assert!(told[0].1.ends_with("with his new words: The desktop widget is ready."), "{}", told[0].1);
        Ok(())
    }

    fn heimdall(tools: &crate::bridge::Tools) -> Vec<String> {
        tools.send_context.lock().unwrap().snapshot().turns.iter().filter(|t| t.speaker == "Heimdall").map(|t| t.text.clone()).collect()
    }
    fn tools_with_notices(dir: &std::path::Path) -> anyhow::Result<(crate::bridge::Tools, tokio::sync::mpsc::UnboundedReceiver<crate::bridge::Command>)> {
        let tools = crate::bridge::Tools::new(dir, dir);
        tools.mcp_actions.attach(ui::Ui::handle(), Arc::new(|_, _, _| Ok(())), Arc::new(|_, _| Ok(())), Arc::new(|_, _| Ok(())))?;
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        *tools.agent_commands.lock().unwrap() = Some(tx);
        Ok((tools, rx))
    }

    /// Night review 20 Oct (minor): talking over a reply sent one note per cut line; now one note for all of them.
    #[test]
    fn the_lines_toby_talked_over_reach_the_agent_in_one_note() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tools, mut rx) = tools_with_notices(dir.path())?;
        let (started, playing) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(Synth, Blocking(started));
        let permit = tools.agent_enabled.permit()?;
        agent::mcp::ToolHost::speak(&tools, "Your dashboard is open.", "en", &permit)?;
        agent::mcp::ToolHost::speak(&tools, "The chart shows last week.", "en", &permit)?;
        agent::mcp::ToolHost::speak(&tools, "Ask if you want more.", "en", &permit)?;
        playing.recv_timeout(Duration::from_secs(2))?;
        tools.toby.set("mic:1", true, true);
        tools.talked_over();
        for _ in 0..3 { tools.test_finish_speech()?; }
        let told = notices(&mut rx);
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].0.starts_with("unheard-speech:cut:"));
        assert_eq!(told[0].1, "The user talked over you; he heard only the start of: Your dashboard is open. He did not hear: The chart shows last week. Ask if you want more.");
        assert_eq!(heimdall(&tools), ["Your dashboard is open."], "only the line he heard the start of joins the conversation");
        Ok(())
    }

    /// Night review 20 Oct (1), with Jarvis's real line logic (`speak_line`, `Service::stream`) and a fake worker that
    /// gives each sentence check 0.3 s (the real one 4 s). The hold blocked Jarvis's packets inside synthesis while Toby
    /// talked, his checks missed their deadline, and the reply moved to the lighter voice mid-sentence. Now: Toby
    /// starting during synthesis, or already talking when the line comes up, never costs Jarvis a sentence, and nothing
    /// plays until his turn is over.
    #[test]
    fn jarvis_keeps_his_voice_when_toby_talks_through_synthesis() -> anyhow::Result<()> {
        const WORKER: &str = r#"import sys,json,base64,os,re,time,threading,queue
log=open(os.path.join(os.path.dirname(os.path.abspath(__file__)),'requests.log'),'a')
print(json.dumps({'event':'ready'}),flush=True)
data=base64.b64encode(b'\xcd\xcc\x4c\x3e'*256).decode()
def out(**k): print(json.dumps(k),flush=True)
requests=queue.Queue();verdicts=queue.Queue();cancel=threading.Event()
def reader():
 while True:
  line=sys.stdin.readline()
  if not line: os._exit(0)
  r=json.loads(line)
  if r['op']=='speak': cancel.clear();requests.put(r)
  elif r['op']=='verified': verdicts.put(r)
  elif r['op']=='cancel': cancel.set()
threading.Thread(target=reader,daemon=True).start()
while True:
 r=requests.get();i=r['id']
 log.write(r['text']+'\n');log.flush()
 parts=[p.strip() for p in re.findall(r'(?:[0-9]\.(?=[0-9])|[^.?!])+[.?!]*|[.?!]+',r['text']) if p.strip()]
 time.sleep(0.2)
 for k,p in enumerate(parts):
  for _ in range(3):
   time.sleep(0.04);out(event='pcm',id=i,rate=44100,pcm=data,sentence=k)
  if k>0:
   out(event='sentence_check',id=i,sentence=k,attempt=0)
   try: v=verdicts.get(timeout=0.3)
   except queue.Empty: v=None
   if not v or not v['accepted']:
    out(event='fallback',id=i,remaining_sentence=k,synthesis_ms=10);break
  if cancel.is_set(): out(event='cancelled',id=i);break
  out(event='sentence_done',id=i,sentence=k)
 else: out(event='done',id=i,synthesis_ms=10)
"#;
        struct LineVoices<'a>(&'a Mutex<Vec<String>>);
        impl speak::drama3::Voices for LineVoices<'_> {
            fn jarvis(&mut self, service: &speak::drama3::Service, written: &str, _: bool, cancel: &dyn Fn() -> bool,
                emit: &mut dyn FnMut(speak::SpeechPacket) -> anyhow::Result<()>) -> (anyhow::Result<speak::Audio>, bool) {
                let mut refused = false;
                let result = service.stream(written, cancel, &mut |packet| {
                    let result = emit(packet);
                    refused |= result.is_err();
                    result
                });
                (result, refused)
            }
            fn lighter(&mut self, sentence: &str, _: &dyn Fn() -> bool) -> anyhow::Result<speak::Audio> {
                self.0.lock().unwrap().push(sentence.into());
                Ok(speak::Audio { samples: vec![0.8; 64], sample_rate: 44_100, first_audio_ms: 0., synthesis_ms: 0. })
            }
        }
        struct Jarvis { service: Arc<speak::drama3::Service>, lighter: Arc<Mutex<Vec<String>>> }
        impl speak::Synthesizer for Jarvis {
            fn synthesize(&mut self, _: &str, _: &str, _: &dyn Fn() -> bool) -> anyhow::Result<speak::Audio> {
                anyhow::bail!("Jarvis streams")
            }
            fn stream_packets(&mut self, text: &str, _: &str, cancel: &dyn Fn() -> bool, emit: &mut dyn FnMut(speak::SpeechPacket) -> anyhow::Result<()>) -> anyhow::Result<speak::Audio> {
                let lighter = self.lighter.clone();
                speak::drama3::speak_line(&self.service, &mut LineVoices(&lighter), text, cancel, emit)
            }
        }
        /// Each chunk's arrival at the speaker and its first sample (Jarvis 0.2, the lighter voice 0.8).
        struct Heard(Arc<Mutex<Vec<(Instant, f32)>>>);
        impl speak::AudioOutput for Heard {
            fn output(&mut self, audio: &speak::Audio, _: &dyn Fn() -> bool) -> anyhow::Result<()> {
                self.0.lock().unwrap().push((Instant::now(), audio.samples[0]));
                Ok(())
            }
        }
        let assets = tempfile::tempdir()?;
        std::fs::create_dir_all(assets.path().join("runtime/bin"))?;
        std::os::unix::fs::symlink("/usr/bin/python3", assets.path().join("runtime/bin/python3"))?;
        std::fs::write(assets.path().join("sidecar.py"), WORKER)?;
        let requests = || std::fs::read_to_string(assets.path().join("requests.log")).unwrap_or_default().lines().count();
        let service = speak::drama3::Service::new(assets.path().into());
        service.set_verifier(Some(Arc::new(|_, _, _| Ok(serde_json::json!({"accepted": true})))));
        service.configure(true);
        anyhow::ensure!(service.wait_ready(Duration::from_secs(10), &|| false), "fake Jarvis did not start: {:?}", service.events());
        let dir = tempfile::tempdir()?;
        let tools = crate::bridge::Tools::new(dir.path(), dir.path());
        // His pause, three sentence deadlines long: packets held inside synthesis for it would miss their checks.
        let quiet = Duration::from_millis(1_000);
        tools.toby.set_quiet(quiet);
        let (lighter, heard) = (Arc::new(Mutex::new(Vec::<String>::new())), Arc::new(Mutex::new(Vec::new())));
        tools.test_guarded_speech_queue(
            HeldSynth { inner: Jarvis { service: service.clone(), lighter: lighter.clone() }, toby: tools.toby.clone() },
            HeldOutput { inner: Heard(heard.clone()), toby: tools.toby.clone() });
        let permit = tools.agent_enabled.permit()?;
        let line = "One is fine. Two is fine. Three is fine.";
        let arrived = || {
            let began = Instant::now();
            while heard.lock().unwrap().is_empty() && began.elapsed() < Duration::from_secs(5) { std::thread::sleep(Duration::from_millis(20)); }
        };
        let check = |ended: Instant| {
            let heard = std::mem::take(&mut *heard.lock().unwrap());
            assert_eq!(heard.len(), 9, "every chunk of every sentence: {heard:?}");
            assert!(heard.iter().all(|(_, voice)| *voice > 0.19 && *voice < 0.21), "Jarvis throughout: {heard:?}");
            let first = heard[0].0.duration_since(ended);
            assert!(first + Duration::from_millis(20) >= quiet, "played {first:?} after his turn: before it was over");
            assert!(lighter.lock().unwrap().is_empty(), "lighter voice used: {:?}", lighter.lock().unwrap());
            let switches: Vec<_> = service.events().into_iter().filter(|e| e["event"] == "voice_switch").collect();
            assert!(switches.is_empty(), "{switches:?}");
        };
        // He finishes while the line is being synthesized, before its first audio (the worker waits 0.2 s after the
        // request). He starts only once Jarvis has the request: a fixed wait here let a loaded machine reach his onset
        // before the line had passed the hold, which then skipped it (the 13 Nov flake: nothing heard).
        agent::mcp::ToolHost::speak(&tools, line, "en", &permit)?;
        let began = Instant::now();
        while requests() == 0 && began.elapsed() < Duration::from_secs(5) { std::thread::sleep(Duration::from_millis(2)); }
        anyhow::ensure!(requests() == 1, "Jarvis was never asked");
        tools.voice("mic:1", true);
        tools.voice("mic:1", false);
        let ended = Instant::now();
        std::thread::sleep(Duration::from_millis(600));
        assert!(heard.lock().unwrap().is_empty(), "never inside his pause");
        arrived();
        tools.test_finish_speech()?;
        check(ended);
        assert_eq!(heimdall(&tools), [line], "said in full");
        // He has just stopped when the line comes up: Jarvis is not even asked until his pause is over.
        std::thread::sleep(quiet);
        tools.voice("mic:1", true);
        tools.voice("mic:1", false);
        let ended = Instant::now();
        agent::mcp::ToolHost::speak(&tools, line, "en", &permit)?;
        std::thread::sleep(Duration::from_millis(600));
        assert_eq!(requests(), 1, "synthesis waits for his pause to end");
        arrived();
        tools.test_finish_speech()?;
        check(ended);
        assert_eq!(requests(), 2);
        // He is talking when the line comes up: Jarvis is never asked, nothing plays.
        std::thread::sleep(quiet);
        tools.voice("mic:1", true);
        agent::mcp::ToolHost::speak(&tools, line, "en", &permit)?;
        tools.test_finish_speech()?;
        tools.voice("mic:1", false);
        std::thread::sleep(quiet + Duration::from_millis(200));
        assert_eq!(requests(), 2, "a skipped line is never synthesized");
        assert!(heard.lock().unwrap().is_empty());
        service.stop();
        Ok(())
    }

    /// Bug note 21 Oct 18:42, with the real Tools: lines that would play while Toby talks are skipped, the reply's
    /// later lines too even once he is quiet; speech is not reported unavailable, and the agent gets one note once its
    /// turn is over. The final reply of that turn is skipped with them. Bug note 2026-10-26T18-35-49 ("you didn't say
    /// it"): the final reply stays in the pull-down, and once the reply is over its lines show as one island line,
    /// which joins the decider's conversation like any line shown as text. After that, a new reply plays.
    #[test]
    fn a_reply_skipped_while_toby_talks_is_shown_on_the_island_and_told_once() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tools, mut rx) = tools_with_notices(dir.path())?;
        tools.toby.set_quiet(QUIET);
        let (started, playing) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(
            HeldSynth { inner: Synth, toby: tools.toby.clone() },
            HeldOutput { inner: Blocking(started), toby: tools.toby.clone() });
        let permit = tools.agent_enabled.permit()?;
        tools.agent_working(true)?;
        tools.voice("mic:1", true);
        agent::mcp::ToolHost::speak(&tools, "The build is green.", "en", &permit)?;
        tools.test_finish_speech()?;
        // Bug note 2026-11-05T02-32-37: on the island at once, as quiet text, not when the reply is over.
        assert_eq!(tools.skipped_notice.lock().unwrap().as_ref().map(|(_, t)| t.clone()).as_deref(), Some("The build is green."));
        tools.voice("mic:1", false);
        tools.toby.final_arrived("mic:1");
        std::thread::sleep(QUIET + POLL);
        // He is quiet now, but this is still the skipped reply.
        agent::mcp::ToolHost::speak(&tools, "All tests passed.", "en", &permit)?;
        tools.test_finish_speech()?;
        assert_eq!(tools.skipped_notice.lock().unwrap().as_ref().map(|(_, t)| t.clone()).as_deref(), Some("The build is green. All tests passed."), "the same island line grows");
        assert!(heimdall(&tools).is_empty(), "it joins the conversation once, when the reply is over");
        assert!(playing.try_recv().is_err(), "never said");
        assert!(notices(&mut rx).is_empty(), "one note, once the reply is over");
        tools.agent_final_answer("Want me to merge it?", "stop")?;
        assert!(playing.recv_timeout(Duration::from_millis(300)).is_err(), "the final reply is skipped too");
        assert_eq!(*tools.test_island.lock().unwrap(), [ui::UiUpdate::LastReply("Want me to merge it?".into())], "in the pull-down");
        assert_eq!(tools.speech_status(), None, "speech is fine");
        assert_eq!(heimdall(&tools), ["The build is green. All tests passed. Want me to merge it?"], "shown once, as one line");
        assert!(tools.skipped_notice.lock().unwrap().is_none(), "the reply is over: its island line is complete");
        // He is quiet: once the retry's grace has passed, the agent is woken (once) to answer fresh.
        let told = notices_within(&mut rx, 1, Duration::from_secs(3));
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].0.starts_with("skipped-reply:"));
        assert_eq!(told[0].1, crate::bridge::tools::skipped_note(&["The build is green.".into(), "All tests passed.".into(), "Want me to merge it?".into()]));
        assert!(told[0].1.contains("was not said") && told[0].1.contains("shown on the island"));
        assert_eq!(agent::notice::NoticeKind::classify(&told[0].0, &told[0].1), agent::notice::NoticeKind::Event, "a wake");
        // The next reply plays.
        assert!(!tools.toby.skipping());
        agent::mcp::ToolHost::speak(&tools, "Done.", "en", &permit)?;
        playing.recv_timeout(Duration::from_secs(2))?;
        tools.interrupt();
        tools.test_finish_speech()?;
        Ok(())
    }

    /// The skip never outlives the skipped reply: a final line skipped after its turn already ended releases it once
    /// settled (no stuck silence when his talk never becomes a wake).
    #[test]
    fn a_skip_after_the_turn_ended_releases_itself() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tools, mut rx) = tools_with_notices(dir.path())?;
        tools.toby.set_quiet(QUIET);
        let (started, playing) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(
            HeldSynth { inner: Synth, toby: tools.toby.clone() },
            HeldOutput { inner: Blocking(started), toby: tools.toby.clone() });
        let permit = tools.agent_enabled.permit()?;
        tools.voice("mic:1", true);
        agent::mcp::ToolHost::speak(&tools, "Your reminder is set.", "en", &permit)?;
        tools.test_finish_speech()?;
        assert!(!tools.toby.skipping(), "settled with the agent idle: released");
        std::thread::sleep(Duration::from_millis(300));
        assert!(notices(&mut rx).is_empty(), "the retry waits for the end of his pause");
        tools.voice("mic:1", false);
        tools.toby.final_arrived("mic:1");
        std::thread::sleep(QUIET + POLL);
        agent::mcp::ToolHost::speak(&tools, "Done.", "en", &permit)?;
        playing.recv_timeout(Duration::from_secs(2))?;
        tools.interrupt();
        tools.test_finish_speech()?;
        let told = notices_within(&mut rx, 1, Duration::from_secs(2));
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].0.starts_with("skipped-reply:"));
        Ok(())
    }

    /// Night review 20 Oct (6), with the real Tools: when Toby's words reach the agent, the line waiting for him and
    /// the one queued behind it are dropped unsaid and shown as text, and the wake's note says so; they never play
    /// and nothing else is told. A line he is hearing is not dropped.
    #[test]
    fn toby_s_words_drop_the_reply_waiting_for_him() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tools, mut rx) = tools_with_notices(dir.path())?;
        tools.toby.set_quiet(QUIET);
        let (started, playing) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(
            HeldSynth { inner: Synth, toby: tools.toby.clone() },
            HeldOutput { inner: Blocking(started), toby: tools.toby.clone() });
        let permit = tools.agent_enabled.permit()?;
        assert_eq!(tools.drop_held_speech(), None, "nothing waiting");
        tools.voice("mic:1", true);
        tools.voice("mic:1", false);
        agent::mcp::ToolHost::speak(&tools, "The widget thread is started.", "en", &permit)?;
        agent::mcp::ToolHost::speak(&tools, "It runs on Haiku.", "en", &permit)?;
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(tools.drop_held_speech(), Some(crate::bridge::tools::dropped_note(&["The widget thread is started.".into(), "It runs on Haiku.".into()])));
        assert!(playing.recv_timeout(QUIET + Duration::from_millis(400)).is_err(), "dropped lines never play");
        tools.test_finish_speech()?;
        tools.test_finish_speech()?;
        assert!(notices(&mut rx).is_empty(), "the wake carries the note; nothing else is told");
        assert_eq!(heimdall(&tools), ["The widget thread is started. It runs on Haiku."], "never said, shown as text");
        // A line he is hearing is the barge-in's.
        agent::mcp::ToolHost::speak(&tools, "Done.", "en", &permit)?;
        playing.recv_timeout(Duration::from_secs(2))?;
        assert_eq!(tools.drop_held_speech(), None);
        assert!(tools.heimdall_speaking(), "still playing");
        tools.interrupt();
        tools.test_finish_speech()?;
        Ok(())
    }

    /// Night pass 16-17 Nov, the logged case (16 Nov 17:39:26: "the agent asked to speak 97 words", 17:39:28 "Toby's
    /// words reached the agent; 1 waiting line(s) dropped unheard"): a final reply waiting out his pause, then his
    /// words wake the agent. It was withdrawn from the pull-down and never shown, and the agent told "neither said nor
    /// shown". Now it stays in the pull-down, shows on the island as text, and the wake's note says so.
    #[test]
    fn a_final_reply_his_words_made_stale_is_shown_as_text() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tools, mut rx) = tools_with_notices(dir.path())?;
        tools.toby.set_quiet(QUIET);
        let (started, playing) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(
            HeldSynth { inner: Synth, toby: tools.toby.clone() },
            HeldOutput { inner: Blocking(started), toby: tools.toby.clone() });
        tools.agent_working(true)?;
        tools.speech_policy.toby_woke("Heimdall, what did the scan find?", capture::host_now_ns());
        tools.voice("mic:1", true);
        tools.voice("mic:1", false);
        let reply = "The scan found two stale branches.";
        tools.agent_final_answer(reply, "stop")?;
        tools.agent_working(false)?;
        std::thread::sleep(Duration::from_millis(100));
        assert!(heimdall(&tools).is_empty(), "waiting out his pause");
        let note = tools.drop_held_speech().expect("the wake's note");
        assert_eq!(note, crate::bridge::tools::dropped_note(&[reply.into()]));
        assert!(note.contains("shown on the island as text") && !note.contains("neither said nor shown"), "{note}");
        assert!(playing.recv_timeout(QUIET + Duration::from_millis(400)).is_err(), "never said");
        tools.test_finish_speech()?;
        assert_eq!(heimdall(&tools), [reply], "shown on the island as text");
        assert_eq!(*tools.test_island.lock().unwrap(), [ui::UiUpdate::LastReply(reply.into())], "stays in the pull-down");
        assert!(notices(&mut rx).is_empty(), "the wake carries the note; nothing else is told");
        Ok(())
    }

    /// Bug note 21 Oct 18:42: lines skipped while he talked, then his words reach the agent as a wake (a steer into
    /// the running turn): the wake carries the note, no separate note follows, and the skip is released so the
    /// agent's answer to his words plays.
    #[test]
    fn toby_s_wake_carries_the_skipped_reply_and_releases_the_skip() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tools, mut rx) = tools_with_notices(dir.path())?;
        tools.toby.set_quiet(QUIET);
        let (started, playing) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(
            HeldSynth { inner: Synth, toby: tools.toby.clone() },
            HeldOutput { inner: Blocking(started), toby: tools.toby.clone() });
        let permit = tools.agent_enabled.permit()?;
        tools.agent_working(true)?;
        tools.voice("mic:1", true);
        agent::mcp::ToolHost::speak(&tools, "Three files changed.", "en", &permit)?;
        tools.test_finish_speech()?;
        tools.voice("mic:1", false);
        assert!(tools.toby.skipping());
        assert_eq!(tools.drop_held_speech(), Some(crate::bridge::tools::skipped_note(&["Three files changed.".into()])));
        assert!(!tools.toby.skipping(), "released for the answer to his words");
        std::thread::sleep(QUIET + POLL);
        agent::mcp::ToolHost::speak(&tools, "Yes, the login one too.", "en", &permit)?;
        playing.recv_timeout(Duration::from_secs(2))?;
        tools.interrupt();
        tools.test_finish_speech()?;
        tools.agent_working(false)?;
        tools.speech_status();
        assert!(notices(&mut rx).is_empty(), "the wake carried it; nothing else is told");
        Ok(())
    }

    /// Night 1022 review (1): a skipped reply whose note no wake of Toby's carried (the call gate, a "wait" verdict)
    /// wakes the agent once his pause is over, so he gets an answer. Exactly once: an answer skipped again is told as
    /// context only, until his words reach the agent (or a line reaches him); then a skip may retry once more.
    #[test]
    fn a_skipped_reply_wakes_the_agent_once_after_toby_s_pause() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tools, mut rx) = tools_with_notices(dir.path())?;
        tools.toby.set_quiet(Duration::from_millis(200));
        let (started, _playing) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(
            HeldSynth { inner: Synth, toby: tools.toby.clone() },
            HeldOutput { inner: Blocking(started), toby: tools.toby.clone() });
        let permit = tools.agent_enabled.permit()?;
        let skip = |line: &str| -> anyhow::Result<()> {
            tools.voice("mic:1", true);
            agent::mcp::ToolHost::speak(&tools, line, "en", &permit)?;
            tools.test_finish_speech()?;
            assert!(!tools.toby.skipping(), "the agent is idle: settled at once");
            Ok(())
        };
        skip("Your reminder is set.")?;
        std::thread::sleep(Duration::from_millis(400));
        assert!(notices(&mut rx).is_empty(), "nothing while he talks");
        tools.voice("mic:1", false);
        tools.toby.final_arrived("mic:1");
        let ended = Instant::now();
        let told = notices_within(&mut rx, 1, Duration::from_secs(3));
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(ended.elapsed() >= Duration::from_millis(200), "after his pause");
        assert!(told[0].0.starts_with("skipped-reply:") && wakes(&told[0]));
        assert_eq!(told[0].1, crate::bridge::tools::skipped_note(&["Your reminder is set.".into()]));
        std::thread::sleep(Duration::from_millis(900));
        assert!(notices(&mut rx).is_empty(), "exactly once");
        // The retry's answer is skipped too: told as context, no second wake.
        skip("It is set for nine.")?;
        tools.voice("mic:1", false);
        tools.toby.final_arrived("mic:1");
        std::thread::sleep(Duration::from_millis(1_000));
        let told = notices(&mut rx);
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].0.starts_with("unheard-speech:skipped:") && !wakes(&told[0]), "context only: no loop");
        // His words reach the agent: the next skipped reply may retry once again.
        assert_eq!(tools.drop_held_speech(), None);
        skip("Nine it is.")?;
        tools.voice("mic:1", false);
        tools.toby.final_arrived("mic:1");
        let told = notices_within(&mut rx, 1, Duration::from_secs(3));
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].0.starts_with("skipped-reply:") && wakes(&told[0]));
        Ok(())
    }

    /// `after_skip` must wait while the user's utterance is still awaiting
    /// Smart Turn's final or a mic decision / in-flight wake (`mic_decision`), so `drop_held_speech()` folds the
    /// skipped-reply note into the user's single wake instead of firing a separate `skipped-reply:` wake on top of it.
    /// If the mic decision declines to send, `after_skip` still wakes once after the reservation drops.
    #[test]
    fn skipped_reply_retry_yields_to_pending_final_and_mic_decision() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tools, mut rx) = tools_with_notices(dir.path())?;
        tools.toby.set_quiet(Duration::from_millis(150));
        let (started, _playing) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(
            HeldSynth { inner: Synth, toby: tools.toby.clone() },
            HeldOutput { inner: Blocking(started), toby: tools.toby.clone() });
        let permit = tools.agent_enabled.permit()?;
        // Case 1: reply skipped while user talks; his utterance ends, final arrives, decider sends wake.
        tools.voice("mic:1", true);
        agent::mcp::ToolHost::speak(&tools, "Yes: your Mac has the weights.", "en", &permit)?;
        tools.test_finish_speech()?;
        assert!(tools.skip_retry.lock().unwrap().pending.is_some());
        tools.voice("mic:1", false);
        // Past QUIET (150ms) + RETRY_GRACE (500ms) while Smart Turn final has not arrived yet: must not fire.
        std::thread::sleep(Duration::from_millis(800));
        assert!(notices(&mut rx).is_empty(), "fired while awaiting Smart Turn final");
        assert!(tools.skip_retry.lock().unwrap().pending.is_some());
        // Pipeline hands off awaiting_final -> mic_decision before clearing final_arrived,
        // then overlaps decider's reservation with WakePending's reservation before dropping the first.
        let decision = tools.speech_policy.mic_decision();
        tools.toby.final_arrived("mic:1");
        let wake_reservation = tools.speech_policy.mic_decision();
        drop(decision);
        // Past RETRY_GRACE again while WakePending holds the reservation: must not fire.
        std::thread::sleep(Duration::from_millis(750));
        assert!(notices(&mut rx).is_empty(), "fired while mic decision / wake was in flight");
        assert!(tools.skip_retry.lock().unwrap().pending.is_some());
        // Supervisor runs drop_held_speech() before dropping the reservation: the user's wake owns the note.
        let note = tools.drop_held_speech();
        drop(wake_reservation);
        assert_eq!(note, Some(crate::bridge::tools::skipped_note(&["Yes: your Mac has the weights.".into()])));
        std::thread::sleep(Duration::from_millis(700));
        assert!(notices(&mut rx).is_empty(), "duplicate skipped-reply notice fired after drop_held_speech");

        // Case 2: decider declines to send (`wait` / not for Heimdall) and drops the reservation -> retry wakes once.
        tools.voice("mic:1", true);
        agent::mcp::ToolHost::speak(&tools, "The build is green.", "en", &permit)?;
        tools.test_finish_speech()?;
        tools.voice("mic:1", false);
        let decision = tools.speech_policy.mic_decision();
        tools.toby.final_arrived("mic:1");
        std::thread::sleep(Duration::from_millis(800));
        assert!(notices(&mut rx).is_empty(), "fired before mic decision settled");
        drop(decision);
        let told = notices_within(&mut rx, 1, Duration::from_secs(2));
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].0.starts_with("skipped-reply:") && wakes(&told[0]));
        assert_eq!(told[0].1, crate::bridge::tools::skipped_note(&["The build is green.".into()]));
        std::thread::sleep(Duration::from_millis(700));
        assert!(notices(&mut rx).is_empty(), "duplicate skipped-reply notice after decline retry");
        Ok(())
    }

    // ---- quiet hold (lane S, night 1113) ----
    fn held_quiet(tools: &crate::bridge::Tools) -> Vec<(String, bool)> {
        tools.speech_policy.test_held().into_iter().map(|l| (l.text, l.quiet)).collect()
    }
    /// A rig whose speaker reports each line it starts, Toby's pause 200 ms.
    fn quiet_rig(dir: &std::path::Path) -> anyhow::Result<(crate::bridge::Tools, tokio::sync::mpsc::UnboundedReceiver<crate::bridge::Command>, std::sync::mpsc::Receiver<()>)> {
        let (tools, rx) = tools_with_notices(dir)?;
        tools.toby.set_quiet(Duration::from_millis(200));
        let (started, playing) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(
            HeldSynth { inner: Synth, toby: tools.toby.clone() },
            HeldOutput { inner: Blocking(started), toby: tools.toby.clone() });
        Ok((tools, rx, playing))
    }
    /// Toby, 12 Nov 06:55 ("Yeah"): a task result that would play while he is talking is held, shown on the island at
    /// once, and said once he has been quiet a moment; the agent gets no "This was not said" note and no retry wake.
    #[test]
    fn a_notice_reply_he_talks_over_is_said_once_he_is_quiet() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tools, mut rx, playing) = quiet_rig(dir.path())?;
        let permit = tools.agent_enabled.permit()?;
        tools.voice("mic:1", true);
        // A T3 completion's run, no words of his in it: its `speak` call.
        assert!(tools.mcp_actions.speak(&tools, "The Vella build finished.", "en", "speak-notice", &permit)?.starts_with("Speech queued"));
        tools.test_finish_speech()?;
        assert!(playing.try_recv().is_err(), "played over him");
        assert_eq!(held_quiet(&tools), [("The Vella build finished.".to_string(), true)]);
        assert!(heimdall(&tools).iter().any(|t| t == "The Vella build finished."), "shown on the island at once");
        tools.mcp_actions.replay_held(&tools);
        assert!(playing.recv_timeout(Duration::from_millis(300)).is_err(), "said while he still talks");
        tools.voice("mic:1", false);
        std::thread::sleep(Duration::from_millis(250));
        tools.mcp_actions.replay_held(&tools);
        assert!(playing.try_recv().is_err());
        assert_eq!(held_quiet(&tools).len(), 1, "the final has not arrived");
        let decision = tools.speech_policy.mic_decision();
        tools.toby.final_arrived("mic:1");
        tools.mcp_actions.replay_held(&tools);
        assert_eq!(held_quiet(&tools).len(), 1, "the decision is outstanding");
        drop(decision); // no send or an error
        tools.mcp_actions.replay_held(&tools);
        playing.recv_timeout(Duration::from_secs(2))?;
        assert!(held_quiet(&tools).is_empty(), "said once");
        tools.interrupt();
        tools.test_finish_speech()?;
        std::thread::sleep(Duration::from_millis(800));
        let told = notices(&mut rx);
        assert!(!told.iter().any(|(id, _)| id.starts_with("skipped-reply:") || id.starts_with("unheard-speech:")), "{told:?}");
        Ok(())
    }
    /// The held notice goes into his wake's note when his words reach the agent first (one answer to both), and goes
    /// stale unsaid a minute after it was due (the agent is told it stayed text). A reply to his own words that he
    /// talked over is skipped as before, never held.
    #[test]
    fn a_held_notice_joins_his_wake_or_goes_stale_and_his_own_reply_is_still_skipped() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tools, mut rx, _playing) = quiet_rig(dir.path())?;
        let permit = tools.agent_enabled.permit()?;
        tools.voice("mic:1", true);
        tools.mcp_actions.speak(&tools, "The Vella build finished.", "en", "speak-1", &permit)?;
        tools.test_finish_speech()?;
        tools.voice("mic:1", false);
        let reservation = tools.speech_policy.mic_decision();
        tools.toby.final_arrived("mic:1");
        tools.toby.set_quiet(Duration::ZERO);
        tools.mcp_actions.replay_held(&tools);
        assert_eq!(held_quiet(&tools).len(), 1);
        let retired = tools.queue.lock().unwrap().take();
        assert_eq!(tools.drop_held_speech(), Some(crate::bridge::tools::skipped_note(&["The Vella build finished.".into()])));
        drop(reservation);
        assert!(tools.drop_held_speech().is_none());
        *tools.queue.lock().unwrap() = retired;
        tools.toby.set_quiet(Duration::from_millis(200));
        assert!(held_quiet(&tools).is_empty());

        tools.voice("mic:1", true);
        tools.mcp_actions.speak(&tools, "Tests passed.", "en", "speak-2", &permit)?;
        tools.test_finish_speech()?;
        tools.speech_policy.test_age_held(crate::bridge::speech_policy::HELD_FOR.as_nanos() as u64 + 1_000_000_000);
        tools.voice("mic:1", false);
        std::thread::sleep(Duration::from_millis(250));
        let _ = notices(&mut rx);
        tools.mcp_actions.replay_held(&tools);
        assert!(held_quiet(&tools).is_empty());
        let told = notices(&mut rx);
        assert_eq!(told.iter().filter(|(id, _)| id.starts_with("unheard-speech:quiet-stale:")).map(|(_, t)| t.clone()).collect::<Vec<_>>(),
            [crate::bridge::speech_policy::quiet_dropped_note(&["Tests passed.".into()])], "{told:?}");

        // His words woke this run: talked over, it is skipped and answered fresh, not held.
        tools.speech_policy.toby_woke("Heimdall, is the build done?", capture::host_now_ns());
        tools.voice("mic:1", true);
        tools.mcp_actions.speak(&tools, "Yes, it finished.", "en", "speak-3", &permit)?;
        tools.test_finish_speech()?;
        assert!(held_quiet(&tools).is_empty(), "a reply to his words was held");
        tools.voice("mic:1", false);
        assert_eq!(tools.drop_held_speech(), Some(crate::bridge::tools::skipped_note(&["Yes, it finished.".into()])));
        Ok(())
    }
    // ---- end quiet hold ----

    // ---- arrival settle: no held news vanishes unshown (review n16) ----
    /// News held after an arrival home was never said or shown: when his words reach the agent first, the wake carries
    /// its own note ("never said or shown… tell it to him now"), not the skipped note's "shown on the island… without
    /// repeating it", and it is not shown on its own.
    #[test]
    fn arrival_news_his_words_reach_first_is_told_as_never_said_or_shown() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tools, _rx, _playing) = quiet_rig(dir.path())?;
        let permit = tools.agent_enabled.permit()?;
        tools.speech_policy.arrived(capture::host_now_ns());
        let answer = tools.mcp_actions.speak(&tools, "Vella finished while you were out.", "en", "speak-arrival", &permit)?;
        assert!(answer.starts_with("Not spoken yet") && answer.contains("answer both at once"), "{answer}");
        assert!(!heimdall(&tools).iter().any(|t| t.contains("Vella finished")), "shown while it waits");
        let note = tools.drop_held_speech().expect("a note for the held news");
        assert_eq!(note, crate::bridge::speech_policy::arrival_note(&["Vella finished while you were out.".into()]));
        assert!(note.contains("never said or shown") && note.contains("answering both at once"), "{note}");
        assert!(!note.contains("shown on the island"), "{note}");
        assert!(tools.speech_policy.test_held().is_empty());
        Ok(())
    }
    /// Stop during the settle (`Tools::interrupt`): the held news is not said, but it is shown as text and the agent
    /// told, by `replay_held` even with no held line left (its early return checks the unshown list too).
    #[test]
    fn arrival_news_dropped_by_stop_is_shown_and_told() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tools, mut rx, _playing) = quiet_rig(dir.path())?;
        let permit = tools.agent_enabled.permit()?;
        tools.speech_policy.arrived(capture::host_now_ns());
        assert!(tools.mcp_actions.speak(&tools, "The deploy is done.", "en", "speak-arrival", &permit)?.starts_with("Not spoken yet"));
        let _ = notices(&mut rx);
        // Agent off: neither the island line nor the note can go out, so the line waits.
        tools.agent_enabled.store(false, Ordering::Release);
        tools.interrupt();
        tools.mcp_actions.replay_held(&tools);
        assert!(tools.speech_policy.test_held().is_empty() && tools.speech_policy.has_unshown(), "lost while the agent was off");
        tools.agent_enabled.store(true, Ordering::Release);
        tools.mcp_actions.replay_held(&tools);
        assert!(!tools.speech_policy.has_unshown());
        assert!(heimdall(&tools).iter().any(|t| t == "The deploy is done."), "shown as text: {:?}", heimdall(&tools));
        let told = notices(&mut rx);
        assert_eq!(told.iter().filter(|(id, _)| id.starts_with("unheard-speech:arrival-dropped:")).map(|(_, t)| t.clone()).collect::<Vec<_>>(),
            [crate::bridge::speech_policy::arrival_dropped_note(&["The deploy is done.".into()])], "{told:?}");
        Ok(())
    }
    // ---- end arrival settle ----

    /// Night 1022 review (1): when his words do wake the agent before his pause is over, that wake carries the
    /// skipped reply and no retry follows.
    #[test]
    fn toby_s_wake_takes_the_skipped_reply_before_the_retry() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tools, mut rx) = tools_with_notices(dir.path())?;
        tools.toby.set_quiet(Duration::from_millis(200));
        let (started, _playing) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(
            HeldSynth { inner: Synth, toby: tools.toby.clone() },
            HeldOutput { inner: Blocking(started), toby: tools.toby.clone() });
        tools.voice("mic:1", true);
        agent::mcp::ToolHost::speak(&tools, "The tests are green.", "en", &tools.agent_enabled.permit()?)?;
        tools.test_finish_speech()?;
        tools.voice("mic:1", false);
        assert_eq!(tools.drop_held_speech(), Some(crate::bridge::tools::skipped_note(&["The tests are green.".into()])));
        std::thread::sleep(Duration::from_millis(1_200));
        assert!(notices(&mut rx).is_empty(), "his wake carried it");
        Ok(())
    }

    /// Night 1022 review (3, 4): the final reply is queued, then skipped at the speaker because Toby started talking;
    /// a T3 completion starts the next run right after, before anything settled the skip. The new run's speech plays
    /// (the latch belonged to the earlier reply). The skipped final reply stays in the pull-down and shows (bug note
    /// 2026-10-26T18-35-49).
    #[test]
    fn a_new_run_right_after_a_skip_is_not_silenced() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tools, mut rx) = tools_with_notices(dir.path())?;
        tools.toby.set_quiet(Duration::from_millis(200));
        let (started, playing) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(
            HeldSynth { inner: Synth, toby: tools.toby.clone() },
            HeldOutput { inner: Blocking(started), toby: tools.toby.clone() });
        let permit = tools.agent_enabled.permit()?;
        tools.agent_working(true)?;
        // His words woke this run (a notice run's reply would be held for his silence instead: quiet hold, lane S).
        tools.speech_policy.toby_woke("Heimdall, is the branch ready?", capture::host_now_ns());
        tools.voice("mic:1", true);
        tools.agent_final_answer("Want me to merge it?", "stop")?;
        assert_eq!(*tools.test_island.lock().unwrap(), [ui::UiUpdate::LastReply("Want me to merge it?".into())]);
        std::thread::sleep(Duration::from_millis(150));
        assert!(tools.toby.skipping(), "skipped at the speaker; its event not drained yet");
        // The run completes and a T3 completion starts the next one at once (supervisor: Complete, then the loop's
        // `agent_working`), with no speech poll in between.
        tools.agent_working(false)?;
        tools.agent_working(true)?;
        assert!(!tools.toby.skipping(), "released by the new run");
        assert_eq!(*tools.test_island.lock().unwrap(), [ui::UiUpdate::LastReply("Want me to merge it?".into())], "not withdrawn");
        assert_eq!(heimdall(&tools), ["Want me to merge it?"], "shown as text");
        tools.voice("mic:1", false);
        tools.toby.final_arrived("mic:1");
        std::thread::sleep(Duration::from_millis(200) + POLL * 2);
        agent::mcp::ToolHost::speak(&tools, "The T3 run finished.", "en", &permit)?;
        playing.recv_timeout(Duration::from_secs(2))?;
        tools.interrupt();
        tools.test_finish_speech()?;
        let told = notices_within(&mut rx, 1, Duration::from_secs(3));
        assert_eq!(told.len(), 1, "{told:?}");
        assert_eq!(told[0].1, crate::bridge::tools::skipped_note(&["Want me to merge it?".into()]));
        Ok(())
    }

    /// Bug note 22 Oct 15:13: a reply shown as text (Speaking off) that Toby has probably not read stays in the
    /// pull-down above the next reply. When that next reply is skipped at the speaker (he was talking), both stay
    /// (bug note 2026-10-26T18-35-49); the agent was told he probably missed the first.
    #[test]
    fn a_skipped_reply_stays_in_the_pull_down_below_the_unread_one() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tools, mut rx) = tools_with_notices(dir.path())?;
        tools.toby.set_quiet(Duration::from_millis(200));
        let (started, _playing) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(
            HeldSynth { inner: Synth, toby: tools.toby.clone() },
            HeldOutput { inner: Blocking(started), toby: tools.toby.clone() });
        let first = "The Mistral demo runs three stages at once: transcription, reasoning and speech.";
        tools.enabled.store(false, std::sync::atomic::Ordering::Release);
        tools.agent_final_answer(first, "stop")?;
        tools.enabled.store(true, std::sync::atomic::Ordering::Release);
        tools.agent_working(true)?;
        tools.voice("mic:1", true);
        tools.agent_final_answer("Want me to merge it?", "stop")?;
        std::thread::sleep(Duration::from_millis(150));
        assert!(tools.toby.skipping(), "skipped at the speaker");
        tools.agent_working(false)?;
        tools.agent_working(true)?;
        let both = format!("{first}\n\nWant me to merge it?");
        assert_eq!(*tools.test_island.lock().unwrap(), [
            ui::UiUpdate::LastReply(first.into()),
            ui::UiUpdate::LastReply(both),
        ]);
        let told = notices(&mut rx);
        assert!(told.iter().any(|(id, text)| id.starts_with("unheard-speech:unread:") && text.contains("It began: \"The Mistral demo")), "{told:?}");
        tools.voice("mic:1", false);
        Ok(())
    }

    // ---- calls hold nothing (night 1127); guests interrupt again (night 1128) ----

    /// Bug note 2026-11-28T05-39-06 item 1, narrowed night 1130 (bug note 2026-11-29T08-17-16: only a guest Toby
    /// listens to): on a live Discord call the listened guest's voice, still open `GUEST_CUT_AFTER` later, stops
    /// Heimdall's audible speech, and the agent hears it was a guest; a voice that already ended (a cough) stops nothing.
    /// The night 1127 rules stand: the line queued behind the cut one never plays later, nothing is held for after the
    /// voice or the call, and his next line plays at once while the guest still talks. Through the app's hook
    /// (bridge/speech.rs).
    #[test]
    fn a_listened_guest_talking_on_the_call_stops_heimdall_and_nothing_waits_or_replays() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tools, mut rx) = tools_with_notices(dir.path())?;
        let tools = Arc::new(tools);
        crate::bridge::speech::install_call_voice_hook(&Arc::downgrade(&tools));
        let (started, playing) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(HeldSynth { inner: Synth, toby: tools.toby.clone() }, HeldOutput { inner: Blocking(started), toby: tools.toby.clone() });
        let permit = tools.agent_enabled.permit()?;
        let now = capture::host_now_ns();
        tools.speech_policy.toby_talked_to_others(now.saturating_sub(6_000_000_000));
        tools.speech_policy.other_line(now);
        tools.speech_policy.set_listening_guests(true);
        assert!(tools.speech_policy.in_conversation(capture::host_now_ns()), "the call is live");
        agent::mcp::ToolHost::speak(&*tools, "The deploy finished and the site is live.", "en", &permit)?;
        agent::mcp::ToolHost::speak(&*tools, "The logs are clean too.", "en", &permit)?;
        playing.recv_timeout(Duration::from_secs(2))?;
        tools.test_audible.store(true, std::sync::atomic::Ordering::Release);
        // A cough: open and closed before the check.
        tools.speech_policy.other_voice("process:discord", Some(capture::host_now_ns()));
        tools.speech_policy.other_voice("process:discord", None);
        std::thread::sleep(crate::bridge::speech_policy::GUEST_CUT_AFTER + Duration::from_millis(200));
        assert!(tools.heimdall_speaking(), "a cough stops nothing");
        // Angel, listened to, starts talking and keeps talking; the tracker names her.
        let angel = capture::host_now_ns();
        tools.speech_policy.other_voice("process:discord", Some(angel));
        tools.speech_policy.voice_attributed("process:discord", angel, crate::bridge::call_interrupt::CallVoiceWho::MayInterrupt("Angel".into()));
        // (`test_finish_speech` holds the queue while it waits: the cut must come first.)
        std::thread::sleep(crate::bridge::speech_policy::GUEST_CUT_AFTER + Duration::from_millis(300));
        // Both lines end: the one playing and the one queued behind it.
        tools.test_finish_speech()?;
        tools.test_finish_speech()?;
        tools.test_audible.store(false, std::sync::atomic::Ordering::Release);
        assert!(!tools.heimdall_speaking(), "Angel's voice did not stop Heimdall");
        assert!(!tools.agent_speech_busy(), "the line queued behind the cut one is still waiting");
        assert!(tools.speech_policy.test_held().is_empty() && !tools.speech_policy.has_held(), "the cut held a line for later");
        let told = notices_within(&mut rx, 1, Duration::from_secs(2));
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].0.starts_with("unheard-speech:cut:") && !wakes(&told[0]), "{told:?}");
        assert_eq!(told[0].1, "Someone on the call started talking, so you stopped; he heard only the start of: The deploy finished and the site is live. He did not hear: The logs are clean too.");
        assert!(playing.recv_timeout(Duration::from_millis(300)).is_err(), "the cut line replayed");
        // His next line plays at once over Angel: a guest's voice holds nothing.
        agent::mcp::ToolHost::speak(&*tools, "Anything else?", "en", &permit)?;
        playing.recv_timeout(Duration::from_millis(500)).map_err(|_| anyhow::anyhow!("the line waited for the guest's gap"))?;
        assert!(!tools.toby.skipping(), "a guest's cut claimed Toby's turn");
        tools.speech_policy.other_voice("process:discord", None);
        tools.interrupt();
        tools.test_finish_speech()?;
        // Angel's voice ended: nothing comes back.
        std::thread::sleep(Duration::from_millis(500));
        tools.speech_status();
        assert!(playing.try_recv().is_err(), "something replayed after the guest stopped");
        assert!(notices(&mut rx).iter().all(|t| !wakes(t)), "a wake after the cut");
        Ok(())
    }

    /// Fresh review S1 (night 1114), bug note 2026-11-13T15-32-42, restored night 1128: once his named answer plays on
    /// the call, Foster's next sentences (a new voice opening every ~0.7 s, each longer than `GUEST_CUT_AFTER`) never
    /// cut it; it plays to its end, even with Foster listened to. Toby's own talk-over still stops it. Unprompted speech
    /// is still cut by the listened guest (night 1130: only a listened guest cuts at all).
    #[test]
    fn in_a_call_his_named_answer_plays_on_over_guest_sentences_and_only_he_stops_it() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tools, _rx) = tools_with_notices(dir.path())?;
        let tools = Arc::new(tools);
        crate::bridge::speech::install_call_voice_hook(&Arc::downgrade(&tools));
        let (started, playing) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(Synth, HeldOutput { inner: LongBlocking(started), toby: tools.toby.clone() });
        let permit = tools.agent_enabled.permit()?;
        tools.speech_policy.other_line(capture::host_now_ns());
        tools.speech_policy.set_listening_guests(true);
        let foster = |tools: &crate::bridge::Tools| {
            let at = capture::host_now_ns();
            tools.speech_policy.other_voice("process:discord", Some(at));
            tools.speech_policy.voice_attributed("process:discord", at, crate::bridge::call_interrupt::CallVoiceWho::MayInterrupt("Foster".into()));
        };
        // Unprompted speech (a notice's run): the listened guest's first sentence cuts it.
        agent::mcp::ToolHost::speak(&*tools, "Your T3 task finished.", "en", &permit)?;
        playing.recv_timeout(Duration::from_secs(2))?;
        tools.test_audible.store(true, std::sync::atomic::Ordering::Release);
        assert!(!tools.answer_playing());
        foster(&tools);
        let from = Instant::now();
        while !tools.cut_by_guest.load(std::sync::atomic::Ordering::Acquire) {
            assert!(from.elapsed() < GUEST_CUT + Duration::from_millis(500), "a guest cuts unprompted speech");
            std::thread::sleep(Duration::from_millis(2));
        }
        tools.test_finish_speech()?;
        tools.speech_policy.other_voice("process:discord", None);
        tools.test_audible.store(false, std::sync::atomic::Ordering::Release);
        tools.cut_by_guest.store(false, std::sync::atomic::Ordering::Release);
        // His answer: plays to its end over five guest sentences.
        tools.speech_policy.addressed_wake();
        agent::mcp::ToolHost::speak(&*tools, "Foster's figure is off: the study he means found the opposite.", "en", &permit)?;
        playing.recv_timeout(Duration::from_secs(2))?;
        tools.test_audible.store(true, std::sync::atomic::Ordering::Release);
        assert!(tools.answer_playing());
        for _ in 0..5 {
            foster(&tools);
            std::thread::sleep(GUEST_CUT + Duration::from_millis(250));
            tools.speech_policy.other_voice("process:discord", None);
            std::thread::sleep(Duration::from_millis(50));
            assert!(!tools.cut_by_guest.load(std::sync::atomic::Ordering::Acquire), "a guest never cuts his answer");
            assert!(tools.heimdall_speaking(), "still answering");
        }
        // Toby talks over it: that stops it.
        tools.talked_over();
        tools.test_finish_speech()?;
        assert!(!tools.heimdall_speaking(), "his own voice stops it");
        tools.speech_policy.run_settled();
        tools.test_audible.store(false, std::sync::atomic::Ordering::Release);
        Ok(())
    }

    // ---- listening mode: only Toby and the listened guest may interrupt (bridge/call_interrupt.rs), restored night 1128 ----

    /// Plays until interrupted (at most 8 s), reporting its first sample.
    struct LongBlocking(std::sync::mpsc::Sender<()>);
    impl speak::AudioOutput for LongBlocking {
        fn output(&mut self, _: &speak::Audio, cancel: &dyn Fn() -> bool) -> anyhow::Result<()> {
            let _ = self.0.send(());
            let deadline = Instant::now() + Duration::from_secs(8);
            while !cancel() && Instant::now() < deadline { std::thread::sleep(Duration::from_millis(2)); }
            Ok(())
        }
    }
    /// What happened to Heimdall's speech when a voice opened on the call while he talked.
    struct CallOutcome {
        /// From the voice's start to the cut, if he was stopped within the watch.
        stopped_after: Option<Duration>,
        tools: Arc<crate::bridge::Tools>,
        rx: tokio::sync::mpsc::UnboundedReceiver<crate::bridge::Command>,
        _dir: tempfile::TempDir,
    }
    /// Heimdall speaks in a call (listening to a guest when `listening`); a voice opens on the Discord tap and the
    /// speaker tracker's verdicts arrive at the given offsets after it began (`voice_attributed`, as the pipeline sends
    /// them). Watches for `watch` whether and when the speech is cut. Toby's microphone is not involved.
    fn call_voice_scenario(listening: bool, verdicts: Vec<(Duration, crate::bridge::call_interrupt::CallVoiceWho)>, watch: Duration) -> anyhow::Result<CallOutcome> {
        let dir = tempfile::tempdir()?;
        let (tools, rx) = tools_with_notices(dir.path())?;
        let tools = Arc::new(tools);
        crate::bridge::speech::install_call_voice_hook(&Arc::downgrade(&tools));
        tools.speech_policy.set_listening_guests(listening);
        let (started, playing) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(Synth, HeldOutput { inner: LongBlocking(started), toby: tools.toby.clone() });
        let permit = tools.agent_enabled.permit()?;
        tools.speech_policy.other_line(capture::host_now_ns());
        agent::mcp::ToolHost::speak(&*tools, "Kanan, the server is back up and the logs look clean.", "en", &permit)?;
        playing.recv_timeout(Duration::from_secs(2))?;
        tools.test_audible.store(true, std::sync::atomic::Ordering::Release);
        let begun = Instant::now();
        let at = capture::host_now_ns();
        tools.speech_policy.other_voice("process:discord", Some(at));
        let mut verdicts = verdicts.into_iter().peekable();
        let mut stopped_after = None;
        while begun.elapsed() < watch {
            while verdicts.peek().is_some_and(|(after, _)| begun.elapsed() >= *after) {
                let (_, who) = verdicts.next().unwrap();
                tools.speech_policy.voice_attributed("process:discord", at, who);
            }
            if tools.cut_by_guest.load(std::sync::atomic::Ordering::Acquire) {
                stopped_after = Some(begun.elapsed());
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        if stopped_after.is_some() { tools.test_finish_speech()?; }
        Ok(CallOutcome { stopped_after, tools, rx, _dir: dir })
    }
    impl CallOutcome {
        /// Ends the scenario: the voice closes and anything still playing is stopped.
        fn end(mut self) -> anyhow::Result<Vec<(String, String)>> {
            self.tools.speech_policy.other_voice("process:discord", None);
            let told = notices_within(&mut self.rx, usize::from(self.stopped_after.is_some()), Duration::from_secs(2));
            if self.stopped_after.is_none() {
                self.tools.test_audible.store(false, std::sync::atomic::Ordering::Release);
                self.tools.interrupt();
                self.tools.test_finish_speech()?;
            }
            Ok(told)
        }
    }
    use crate::bridge::call_interrupt::{CallVoiceWho, NOISE, POLL as VERDICT_POLL, UNLABELLED};
    const GUEST_CUT: Duration = crate::bridge::speech_policy::GUEST_CUT_AFTER;

    // Exercise the commitment boundary directly, after the poll read its verdict.
    #[test]
    fn guest_cut_rechecks_the_voice_and_output_at_commit() -> anyhow::Result<()> {
        use crate::bridge::call_interrupt::CallVoiceWho::MayInterrupt;
        use std::sync::atomic::Ordering;
        let dir = tempfile::tempdir()?;
        let (tools, _rx) = tools_with_notices(dir.path())?;
        let (started, playing) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(Synth, HeldOutput { inner: LongBlocking(started), toby: tools.toby.clone() });
        let permit = tools.agent_enabled.permit()?;
        agent::mcp::ToolHost::speak(&tools, "The build finished.", "en", &permit)?;
        playing.recv_timeout(Duration::from_secs(2))?;
        tools.test_audible.store(true, Ordering::Release);
        let output = tools.queue.lock().unwrap().as_ref().unwrap().output_job().unwrap();
        let p = &tools.speech_policy;
        let source = "process:discord";
        let at = capture::host_now_ns();
        let open = || {
            p.set_listening_guests(true);
            p.other_voice(source, Some(at));
            p.voice_attributed(source, at, MayInterrupt("Angel".into()));
        };
        let commit = || tools.guest_cut(source, at, "Angel", &output);
        open();
        assert!(!tools.answer_playing());
        p.other_voice(source, None);
        assert!(!commit());
        open();
        p.other_voice(source, Some(at + 1));
        assert!(!commit());
        open();
        p.voice_attributed(source, at, MayInterrupt("Foster".into()));
        assert!(!commit());
        open();
        p.set_listening_guests(false);
        assert!(!commit());
        open();
        tools.addressed_jobs.lock().unwrap().insert(output.id);
        assert!(!commit());
        tools.addressed_jobs.lock().unwrap().remove(&output.id);
        assert!(!tools.cut_by_guest.load(Ordering::Acquire));
        p.addressed_wake();
        agent::mcp::ToolHost::speak(&tools, "The answer you asked for.", "en", &permit)?;
        assert!(commit());
        assert!(!commit());
        tools.test_finish_speech()?;
        playing.recv_timeout(Duration::from_secs(2))?;
        assert!(!commit(), "the old snapshot cannot stop the next answer");
        tools.interrupt();
        tools.test_finish_speech()?;
        Ok(())
    }

    /// Toby, 13 Nov ("Build it so only you and the listened-to guest can interrupt me"): while he listens to Kanan, Kanan
    /// talking on the call stops Heimdall once the tracker attributes the voice to him, and the agent hears it was a
    /// guest. A verdict landing after `GUEST_CUT_AFTER` cuts within one `POLL` of it.
    #[test]
    fn listening_the_listened_guest_talking_stops_heimdall() -> anyhow::Result<()> {
        let verdict_at = Duration::from_millis(700);
        let o = call_voice_scenario(true, vec![(Duration::from_millis(100), CallVoiceWho::Pending), (verdict_at, CallVoiceWho::MayInterrupt("Kanan".into()))], Duration::from_secs(3))?;
        let after = o.stopped_after.expect("Kanan stops him");
        assert!(after >= verdict_at && after < verdict_at + VERDICT_POLL + Duration::from_millis(250), "{after:?}");
        let told = o.end()?;
        assert!(told.len() == 1 && told[0].0.starts_with("unheard-speech:cut:"), "{told:?}");
        assert!(told[0].1.starts_with("Someone on the call started talking, so you stopped"), "{}", told[0].1);
        Ok(())
    }

    /// A verdict already in before `GUEST_CUT_AFTER` still waits for it: a click or a cough never stops him.
    #[test]
    fn listening_an_early_verdict_still_waits_out_a_click() -> anyhow::Result<()> {
        let o = call_voice_scenario(true, vec![(Duration::ZERO, CallVoiceWho::MayInterrupt("Kanan".into()))], Duration::from_secs(2))?;
        let after = o.stopped_after.expect("stopped");
        assert!(after >= GUEST_CUT && after < GUEST_CUT + Duration::from_millis(250), "{after:?}");
        o.end()?;
        Ok(())
    }

    /// Another guest talking, however long, does not stop Heimdall while he listens to Kanan.
    #[test]
    fn listening_another_guest_talking_does_not_stop_heimdall() -> anyhow::Result<()> {
        let o = call_voice_scenario(true, vec![(Duration::from_millis(300), CallVoiceWho::Pending), (Duration::from_millis(800), CallVoiceWho::Bystander("Angel".into()))], Duration::from_millis(3_200))?;
        assert_eq!(o.stopped_after, None, "Angel never stops him");
        assert!(o.tools.heimdall_speaking(), "still talking");
        assert!(o.end()?.is_empty(), "nothing cut, nothing told");
        Ok(())
    }

    /// Noise (a voice with no tracker track) does not stop him either.
    #[test]
    fn listening_noise_does_not_stop_heimdall() -> anyhow::Result<()> {
        let o = call_voice_scenario(true, vec![(Duration::from_millis(900), CallVoiceWho::Bystander(NOISE.into()))], Duration::from_millis(3_000))?;
        assert_eq!(o.stopped_after, None);
        o.end()?;
        Ok(())
    }

    /// Night 1130 (bug note 2026-11-29T08-17-16, Toby 29 Nov 08:17: only a voice he is supposed to listen to): a voice
    /// the tracker has not named yet is not identified as the listened guest, so it never stops him.
    #[test]
    fn listening_an_unlabelled_voice_does_not_stop_heimdall() -> anyhow::Result<()> {
        let o = call_voice_scenario(true, vec![(Duration::from_millis(500), CallVoiceWho::Bystander(UNLABELLED.into()))], Duration::from_secs(2))?;
        assert_eq!(o.stopped_after, None);
        assert!(o.end()?.is_empty(), "nothing cut, nothing told");
        Ok(())
    }

    /// Kanan starting over another guest within the same open voice: the verdict turns, and he stops Heimdall.
    #[test]
    fn listening_the_listened_guest_joining_another_voice_stops_heimdall() -> anyhow::Result<()> {
        let o = call_voice_scenario(true, vec![(Duration::from_millis(700), CallVoiceWho::Bystander("Angel".into())), (Duration::from_millis(1_600), CallVoiceWho::MayInterrupt("Kanan".into()))], Duration::from_secs(3))?;
        let after = o.stopped_after.expect("Kanan stops him");
        assert!(after >= Duration::from_millis(1_600), "not on Angel: {after:?}");
        o.end()?;
        Ok(())
    }

    /// Night 1130: the tracker gives no verdict (reloading, failed or behind): unidentified is not listened to, so the
    /// voice never stops him (until 30 Nov it cut at a 2.5 s deadline).
    #[test]
    fn listening_no_verdict_never_stops_heimdall() -> anyhow::Result<()> {
        let o = call_voice_scenario(true, vec![], Duration::from_secs(4))?;
        assert_eq!(o.stopped_after, None);
        assert!(o.end()?.is_empty());
        Ok(())
    }

    /// Night 1130 (bug note 2026-11-29T08-17-16; Toby, 29 Nov 08:17: "Anything else doesn't interrupt you and doesn't
    /// stop you"): with nobody listened to, no call voice stops Heimdall, whatever the tracker says (until 30 Nov any
    /// voice open `GUEST_CUT_AFTER` did).
    #[test]
    fn not_listening_no_call_voice_stops_heimdall() -> anyhow::Result<()> {
        let o = call_voice_scenario(false, vec![(Duration::from_millis(100), CallVoiceWho::Bystander("Angel".into()))], Duration::from_secs(2))?;
        assert_eq!(o.stopped_after, None, "a guest not listened to never stops him");
        assert!(o.tools.heimdall_speaking(), "still talking");
        assert!(o.end()?.is_empty());
        Ok(())
    }

    /// Listening turned off while another guest's voice is open: nothing cuts then either (night 1130).
    #[test]
    fn listening_turned_off_mid_voice_cuts_nothing() -> anyhow::Result<()> {
        let o = call_voice_scenario(true, vec![(Duration::from_millis(100), CallVoiceWho::Bystander("Angel".into()))], Duration::from_millis(800))?;
        assert_eq!(o.stopped_after, None);
        o.tools.speech_policy.set_listening_guests(false);
        std::thread::sleep(Duration::from_millis(500));
        assert!(!o.tools.cut_by_guest.load(std::sync::atomic::Ordering::Acquire), "nothing cuts once nobody is listened to");
        assert!(o.end()?.is_empty());
        Ok(())
    }

    /// Toby's own voice still stops Heimdall at once while he listens to a guest and another guest is talking: his
    /// microphone's barge-in (pipeline/barge_in.rs, `talked_over`) does not wait for the call's tracker.
    #[test]
    fn listening_toby_talking_still_stops_heimdall() -> anyhow::Result<()> {
        let o = call_voice_scenario(true, vec![(Duration::from_millis(100), CallVoiceWho::Bystander("Angel".into()))], Duration::from_millis(900))?;
        assert_eq!(o.stopped_after, None, "Angel does not");
        o.tools.talked_over();
        o.tools.test_finish_speech()?;
        assert!(!o.tools.heimdall_speaking(), "Toby does");
        o.tools.speech_policy.other_voice("process:discord", None);
        Ok(())
    }

    /// Bug note 2026-11-27T13-11-43 (Toby, 13:11: "keep exactly the current behaviour toward HIS OWN voice"): in a call,
    /// a reply that would play while Toby himself talks is shown as text instead, as outside a call; it is never queued
    /// to play later.
    #[test]
    fn in_a_call_toby_talking_turns_a_reply_into_text() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tools, _rx) = tools_with_notices(dir.path())?;
        tools.toby.set_quiet(QUIET);
        let (started, playing) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(HeldSynth { inner: Synth, toby: tools.toby.clone() }, HeldOutput { inner: Blocking(started), toby: tools.toby.clone() });
        let permit = tools.agent_enabled.permit()?;
        let now = capture::host_now_ns();
        tools.speech_policy.toby_talked_to_others(now.saturating_sub(6_000_000_000));
        tools.speech_policy.other_line(now);
        tools.agent_working(true)?;
        tools.voice("mic:1", true);
        agent::mcp::ToolHost::speak(&tools, "The build is green.", "en", &permit)?;
        tools.test_finish_speech()?;
        assert!(playing.try_recv().is_err(), "said over him");
        assert_eq!(tools.skipped_notice.lock().unwrap().as_ref().map(|(_, t)| t.clone()).as_deref(), Some("The build is green."), "shown as text at once");
        assert!(tools.speech_policy.test_held().is_empty(), "queued to play later");
        tools.voice("mic:1", false);
        Ok(())
    }

    /// Bug note 2026-11-27T13-10-42 (Toby, 13:10:37: the stop button next to the notch is the "shut up"; make sure it
    /// drops queued speech so nothing replays later): Stop cuts what plays and what is queued, drops a line held for his
    /// silence and a skipped reply's retry still waiting, so nothing of it is said or woken later.
    #[test]
    fn stop_drops_the_queue_and_nothing_replays_later() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tools, mut rx) = tools_with_notices(dir.path())?;
        tools.toby.set_quiet(QUIET);
        let (started, playing) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(HeldSynth { inner: Synth, toby: tools.toby.clone() }, HeldOutput { inner: Blocking(started), toby: tools.toby.clone() });
        let permit = tools.agent_enabled.permit()?;
        // A reply skipped while he talked; it is over, and its retry waits for his pause.
        tools.voice("mic:1", true);
        agent::mcp::ToolHost::speak(&tools, "The build is green.", "en", &permit)?;
        tools.test_finish_speech()?;
        tools.speech_status();
        assert!(tools.skip_retry.lock().unwrap().pending.is_some(), "no retry waiting");
        // A line held for his silence (a notice run's line he talked over).
        tools.speech_policy.hold_quiet("The deploy is done.", crate::bridge::speech_policy::NoticeJob { language: "en".into(), permit: permit.clone(), first_held: None, provenance: Default::default() }, capture::host_now_ns());
        assert!(tools.speech_policy.has_held());
        // He presses Stop.
        tools.stop_pressed();
        assert!(!tools.speech_policy.has_held(), "a held line survived Stop");
        assert!(tools.skip_retry.lock().unwrap().pending.is_none(), "the skipped reply's retry survived Stop");
        assert!(!tools.toby.skipping(), "the skip outlived Stop");
        // He goes quiet: nothing comes due, no retry wakes the agent.
        tools.voice("mic:1", false);
        std::thread::sleep(QUIET + Duration::from_millis(1_500));
        tools.speech_status();
        assert!(playing.try_recv().is_err(), "something played after Stop");
        let told = notices(&mut rx);
        assert!(told.iter().all(|t| !wakes(t)), "a wake after Stop: {told:?}");
        // Speech playing and queued: Stop cuts both; the queued line never plays.
        agent::mcp::ToolHost::speak(&tools, "Here is the long answer.", "en", &permit)?;
        agent::mcp::ToolHost::speak(&tools, "And more of it.", "en", &permit)?;
        playing.recv_timeout(Duration::from_secs(2))?;
        tools.stop_pressed();
        tools.test_finish_speech()?;
        tools.test_finish_speech()?;
        assert!(!tools.agent_speech_busy(), "something is still queued");
        assert!(playing.recv_timeout(Duration::from_millis(300)).is_err(), "the queued line played after Stop");
        Ok(())
    }

    // ---- persona mode (bug note 2026-11-27T18-56-00) ----

    /// Dukaj, 27 Nov 18:17-19:14: each persona answer skipped while Toby talked woke the agent with a "not said, answer
    /// fresh" notice (the five notices the relay got), though the persona, not the agent, answers his words. A persona's
    /// line skipped while he talks is shown on the island as his text and never told to the agent; his next words to
    /// the persona release the skip, so the answer to them is spoken.
    #[test]
    fn a_persona_line_skipped_while_toby_talks_never_wakes_the_agent_and_his_next_words_release_it() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tools, mut rx) = tools_with_notices(dir.path())?;
        tools.toby.set_quiet(QUIET);
        let (started, playing) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(HeldSynth { inner: Synth, toby: tools.toby.clone() }, HeldOutput { inner: Blocking(started), toby: tools.toby.clone() });
        let permit = tools.agent_enabled.permit()?;
        // The agent is busy with something else (the latch then waited for its turn to end).
        tools.agent_working(true)?;
        tools.voice("mic:1", true);
        assert!(tools.mcp_actions.say(&tools, "No widzisz, czyli jednak jakiś opór masz.", "pl", "persona:dukaj:1", &permit)?.starts_with("Speech queued"));
        tools.test_finish_speech()?;
        assert!(playing.try_recv().is_err(), "said over him");
        assert!(tools.skipped.lock().unwrap().is_empty() && tools.skipped_notice.lock().unwrap().is_none(), "joined the agent's skipped reply");
        let speakers: Vec<String> = tools.send_context.lock().unwrap().snapshot().turns.iter().map(|t| t.speaker.clone()).collect();
        assert_eq!(speakers, ["dukaj"], "shown as his line");
        tools.voice("mic:1", false);
        std::thread::sleep(QUIET + POLL);
        // His words reach the persona; the persona answers them.
        tools.persona_heard();
        assert!(!tools.toby.skipping(), "the skip outlived his new words");
        assert!(tools.mcp_actions.say(&tools, "To jest zdrowsze.", "pl", "persona:dukaj:2", &permit)?.starts_with("Speech queued"));
        playing.recv_timeout(Duration::from_secs(2)).map_err(|_| anyhow::anyhow!("the persona's answer to his new words was not spoken"))?;
        tools.stop_pressed();
        tools.test_finish_speech()?;
        tools.agent_working(false)?;
        std::thread::sleep(Duration::from_millis(1_500));
        tools.speech_status();
        let told = notices(&mut rx);
        assert!(told.iter().all(|(id, text)| !wakes(&(id.clone(), text.clone())) && !text.contains("This was not said")), "the agent was told of the persona's line: {told:?}");
        Ok(())
    }

    /// Night 1127 review: Heimdall's own reply skipped while Toby talks to a persona keeps its latch when his words
    /// reach the persona, so the rest of that reply never plays without its first half.
    #[test]
    fn his_words_to_a_persona_do_not_release_a_skip_of_heimdalls_own_reply() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tools, _rx) = tools_with_notices(dir.path())?;
        tools.toby.set_quiet(QUIET);
        let (started, playing) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(HeldSynth { inner: Synth, toby: tools.toby.clone() }, HeldOutput { inner: Blocking(started), toby: tools.toby.clone() });
        let permit = tools.agent_enabled.permit()?;
        tools.agent_working(true)?;
        tools.voice("mic:1", true);
        agent::mcp::ToolHost::speak(&tools, "The task finished.", "en", &permit)?;
        tools.test_finish_speech()?;
        assert!(playing.try_recv().is_err(), "said over him");
        tools.speech_status();
        assert!(tools.toby.skipping() && !tools.skipped.lock().unwrap().is_empty(), "Heimdall's line was skipped");
        tools.voice("mic:1", false);
        std::thread::sleep(QUIET + POLL);
        tools.persona_heard();
        assert!(tools.toby.skipping(), "his words to the persona released Heimdall's own skip");
        tools.agent_working(false)?;
        Ok(())
    }











    /// Review 23 Nov: Stop on a persona's line (persona mode) stops that line only: no note tells the agent it was
    /// talking, and the persona's next line is said, not muted as the rest of a stopped run.
    #[test]
    fn stop_on_a_persona_line_stops_only_that_line() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tools, mut rx) = tools_with_notices(dir.path())?;
        let (started, playing) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(Synth, Blocking(started));
        let permit = tools.agent_enabled.permit()?;
        assert!(tools.mcp_actions.say(&tools, "Well, it's not so simple.", "en", "persona:peterson:1", &permit)?.starts_with("Speech queued"));
        playing.recv_timeout(Duration::from_secs(2))?;
        let press = tools.stop_pressed();
        assert!(press.persona && press.run.is_none(), "{press:?}");
        tools.test_finish_speech()?;
        assert!(!tools.speech_policy.run_stopped(), "no run is muted");
        assert!(notices(&mut rx).is_empty(), "the agent is not told it was talking");
        assert!(tools.mcp_actions.say(&tools, "Let me put it another way.", "en", "persona:peterson:2", &permit)?.starts_with("Speech queued"), "his next line is said");
        playing.recv_timeout(Duration::from_secs(2))?;
        tools.stop_pressed();
        tools.test_finish_speech()?;
        Ok(())
    }

    /// Fresh review 23 Nov: persona mode ending drops his queued lines (the playing one too) and keeps Heimdall's.
    #[test]
    fn the_end_of_persona_mode_drops_his_queued_lines() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tools, _rx) = tools_with_notices(dir.path())?;
        let permit = tools.agent_enabled.permit()?;
        let (started, playing) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(Synth, Blocking(started));
        for op in ["persona:peterson:1", "persona:peterson:2", "persona-note:1"] {
            assert!(tools.mcp_actions.say(&tools, "Well, it's not so simple.", "en", op, &permit)?.starts_with("Speech queued"));
        }
        playing.recv_timeout(Duration::from_secs(2))?;
        assert_eq!(tools.drop_persona_speech(), 2, "his two lines, not Heimdall's note");
        // Heimdall's note still plays after them.
        playing.recv_timeout(Duration::from_secs(2))?;
        tools.speech_status(); // the cancellations drained
        assert_eq!(tools.drop_persona_speech(), 0);
        tools.stop_pressed();
        tools.test_finish_speech()?;
        Ok(())
    }

    /// Fresh review 23 Nov: the island's persona header goes with his own lines only; Heimdall's lines in persona mode
    /// (his handing-over line, a `persona-note:` failure line) are Heimdall's.
    #[test]
    fn only_a_persona_line_playing_is_his() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tools, _rx) = tools_with_notices(dir.path())?;
        let permit = tools.agent_enabled.permit()?;
        for (op, his) in [("persona:peterson:1", true), ("persona-note:1", false)] {
            let (started, playing) = std::sync::mpsc::channel();
            tools.test_guarded_speech_queue(Synth, Blocking(started));
            assert!(tools.mcp_actions.say(&tools, "Well, it's not so simple.", "en", op, &permit)?.starts_with("Speech queued"));
            playing.recv_timeout(Duration::from_secs(2))?;
            assert_eq!(tools.persona_line_playing(), his, "{op}");
            tools.stop_pressed();
            tools.test_finish_speech()?;
        }
        Ok(())
    }

    /// Review 23 Nov: a persona's line, heard in full, joins the conversation record as his, not Heimdall's, and is not
    /// recorded as something Heimdall told Toby; shown as text it is his too.
    #[test]
    fn a_persona_line_is_recorded_as_his() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tools, _rx) = tools_with_notices(dir.path())?;
        tools.test_guarded_speech_queue(Synth, Speaker(Arc::new(Mutex::new(None))));
        let permit = tools.agent_enabled.permit()?;
        let r = tools.mcp_actions.say(&tools, "Well, it's not so simple.", "en", "persona:peterson:1", &permit)?;
        assert!(r.starts_with("Speech queued"), "{r}");
        tools.test_finish_speech()?;
        let speakers = || tools.send_context.lock().unwrap().snapshot().turns.iter().map(|t| (t.speaker.clone(), t.text.clone())).collect::<Vec<_>>();
        assert_eq!(speakers(), [("peterson".to_string(), "Well, it's not so simple.".to_string())]);
        assert!(heimdall(&tools).is_empty() && tools.test_told.lock().unwrap().is_empty());
        tools.enabled.store(false, std::sync::atomic::Ordering::Release);
        tools.mcp_actions.say(&tools, "Shown, not said.", "en", "persona:peterson:2", &permit)?;
        assert_eq!(speakers().last().unwrap().0, "peterson", "shown as text: still his");
        tools.mcp_actions.say(&tools, "Jordan couldn't answer.", "en", "persona-note:1", &permit)?;
        assert_eq!(heimdall(&tools), ["Jordan couldn't answer."], "Heimdall's own line about the mode is Heimdall's");
        Ok(())
    }

    /// Bug notes 2026-11-05T00-10-37 ("we need some kind of stop button") and 2026-11-05T02-32-17 item 4: Stop cuts
    /// what plays and what is queued, and tells the agent this moment was not for it; with nothing playing it does
    /// nothing.
    #[test]
    fn stop_cuts_speech_and_tells_the_agent_the_moment_was_not_for_it() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tools, mut rx) = tools_with_notices(dir.path())?;
        let (started, playing) = std::sync::mpsc::channel();
        tools.test_guarded_speech_queue(Synth, Blocking(started));
        let permit = tools.agent_enabled.permit()?;
        tools.stop_pressed();
        assert!(notices(&mut rx).is_empty(), "nothing playing: nothing told");
        agent::mcp::ToolHost::speak(&tools, "Here is the long answer.", "en", &permit)?;
        agent::mcp::ToolHost::speak(&tools, "And more of it.", "en", &permit)?;
        playing.recv_timeout(Duration::from_secs(2))?;
        tools.stop_pressed();
        tools.test_finish_speech()?;
        tools.test_finish_speech()?;
        assert!(!tools.agent_speech_busy());
        assert!(playing.recv_timeout(Duration::from_millis(300)).is_err(), "the queued line never plays");
        let told = notices(&mut rx);
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].0.starts_with("unheard-speech:stopped:") && !wakes(&told[0]), "context, no turn");
        Ok(())
    }
}

// ---- night1206 silentsend ----
#[cfg(test)]
#[path = "tests/turn_hold_tests.rs"]
mod turn_hold_tests;
// ---- end ----
