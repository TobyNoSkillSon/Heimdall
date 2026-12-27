//! The speech gate: the one place that decides whether, when and what Heimdall plays, for every line it makes heard:
//! the agent's `speak` lines and final replies, persona and Loki lines, Heimdall's own app lines (quota, emergency
//! mode), lines held for Toby's silence or the arrival settle, the wake sound, and acknowledgements (bug note
//! 2026-11-30T10-26-47; Toby, 30 Nov: "I would treat you talking and the short ack as one thing so we don't have
//! parallel systems on the same thing. We reworked recently when you can talk and when not, so it takes priority. For
//! the next build there should be one place in code that decides when and what is played").
//!
//! Until 30 Nov acknowledgements had rules of their own (pipeline/ack.rs, voice_bank.rs `blocked`) and typed messages a
//! second ack system (typed_arrival.rs). Now every line asks this module, and the main voice's rules come first:
//!
//! - **Whether** (`main_voice`, `bank_blocked`). Speaking off shows the main voice's words on the island (on both the
//!   Mac and the phone; bug note 2026-12-16T11-51-00) and plays no recorded line. Another Heimdall listening (Heimdall
//!   T3 beside the installed app) keeps it quiet. Stop drops what plays and what waits (the bank's epoch and the
//!   queue's interrupt both move) and keeps the rest of that run unsaid. While the phone owns the output and Speaking is
//!   on, every line goes to the phone.
//! - **When** (`turn`). Toby's turn first; bridge/hold.rs carries it out. After a decider send his turn stays open
//!   until it has really ended (night1206 silentsend, bridge/hold.rs `open_turn`): every line waits meanwhile. A line that would start while he talks is
//!   skipped; one ready in his pause (`hold::QUIET_AFTER`), or while the speaker check has not judged an onset, waits
//!   it out. A reply's skip latches for the rest of that reply, and his words reaching the agent drop its waiting lines;
//!   an acknowledgement belongs to the newest wake, so neither of those two applies to it. Calls hold nothing (night
//!   1127): no rule here looks at a call. Own sound: Heimdall's own voice and sounds on the microphone are never his
//!   turn (`hold::TobyVoice::set`'s `over_heimdall`, `SpeechPolicy::own_sound_until` and `cue_covers`).
//! - **What** (`ack`). An acknowledgement is a short recorded line chosen by one chooser for spoken and typed messages
//!   alike: the decider's line for a spoken wake. A typed message has no decider verdict; the rule's line for its
//!   words' language and pool stands in (what his name on a call already used). Either must fit his words
//!   (`voicebank::ack_gate`), be in their language, and not come just before an answer expected within `REPLY_SOON_MS`
//!   (the reply-soon rule; his name on a call is exempt from the fit and reply-soon checks, Toby 5 Nov).
//!   Rules that are about acknowledgements by nature: one voice at a time (an ack never plays once agent speech is
//!   queued or playing: the reply answers by itself), Jarvis's recordings only, and Toby talking over one through
//!   headphones stops it (pipeline/ack.rs `ack_speech_start`).
//! - **The journal** (`Journal`). Every play or skip is written once as `speech_line`, in one shape for every line:
//!   `{"schema":1,"line":…,"outcome":"played"|"stopped"|"skipped"|"shown"|"failed","reason":…}` plus what is known
//!   (text, utterance, clip, job, route, via). A recount is one query on that kind. The older kinds (`voice_ack`,
//!   `voice_ack_playback`, `voice_reply_playback`) are no longer written; diagnostics still read them in older sessions.
//!
//! Gone with this: the ack's ten-minute silence after any call line (`ACK_CALL_NS`; the main voice speaks at once on a
//! call since night 1127), and dropping an ack outright where the main voice would wait (Toby in his pause, or Toby
//! having talked again since the wake and quiet now).
pub(crate) use super::hold::Floor;
use super::Tools;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Arc, Mutex,
    },
    time::Duration,
};

/// The one evidence kind every play or skip is journalled as.
pub(crate) const KIND: &str = "speech_line";
/// An answer expected within this long after the ack's moment skips the ack ("fewer acks"): an ack followed at once
/// by the reply only adds noise. The ack's moment is the later of its wait and now.
pub(crate) const REPLY_SOON_MS: u64 = 2_000;
/// How many recent acks the rule avoids repeating.
const RECENT: usize = 3;

/// What kind of line asks the gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Line {
    /// The agent's `speak` line.
    Reply,
    /// The agent's final reply.
    Final,
    /// A persona's line (persona mode).
    Persona,
    /// A line held for Toby's silence or the arrival settle, said or dropped later.
    Held,
    /// Heimdall's own app lines (quota, emergency mode).
    App,
    /// Loki's line.
    Loki,
    /// The wake sound.
    Wake,
    /// An acknowledgement: a short recorded reply.
    Ack,
    /// A plain recorded line that is not an acknowledgement (tests only since 29 Oct).
    #[cfg_attr(not(test), allow(dead_code))]
    BankLine,
}
impl Line {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Line::Reply => "reply",
            Line::Final => "final",
            Line::Persona => "persona",
            Line::Held => "held",
            Line::App => "app",
            Line::Loki => "loki",
            Line::Wake => "wake",
            Line::Ack => "ack",
            Line::BankLine => "bank_line",
        }
    }
    /// The agent's run speaks it, or a line held from one: a skip latches for the rest of it, and Toby's words
    /// reaching the agent drop it while it waits.
    fn of_a_reply(self) -> bool {
        !matches!(self, Line::Ack | Line::Wake | Line::BankLine)
    }
    /// The line a speech op is (mcp_actions.rs `say_as`).
    pub(crate) fn for_op(op: &str, held: bool, persona: bool, loki: bool) -> Line {
        if loki {
            Line::Loki
        } else if persona {
            Line::Persona
        } else if held {
            Line::Held
        } else if op.starts_with("final-reply:") {
            Line::Final
        } else if op.starts_with("emergency-say:") || op.starts_with("quota:") {
            Line::App
        } else {
            Line::Reply
        }
    }
}

// ---- When: Toby's turn first.

/// What the hold knows at one look (bridge/hold.rs `look`, `TobyVoice::ack_floor`).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Turn {
    /// His words reached the agent since the line began waiting (`TobyVoice::drop_held`).
    pub(crate) dropped: bool,
    /// An earlier line of this reply was skipped.
    pub(crate) latched: bool,
    /// Confirmed Toby speech on a microphone now.
    pub(crate) talking: bool,
    /// He stopped less than `QUIET_AFTER` ago, or an onset waits for the speaker check.
    pub(crate) pause: bool,
    /// ---- night1206 silentsend ---- His turn after a decider send is still open (bridge/hold.rs `open_turn`): every
    /// line waits for its end, never skipped or dropped meanwhile.
    pub(crate) open: bool,
}
/// When a line may start, the same for every line: skipped while he talks, waiting in his pause, free otherwise.
pub(crate) fn turn(line: Line, t: Turn) -> Floor {
    let reply = line.of_a_reply();
    if reply && t.dropped {
        Floor::Dropped
    } else if t.open {
        // ---- night1206 silentsend ---- the silent send: nothing is heard until his turn has really ended.
        Floor::Held
    } else if reply && t.latched {
        Floor::Skipped
    } else if t.talking {
        Floor::Skipped
    } else if t.pause {
        Floor::Held
    } else {
        Floor::Free
    }
}

// ---- Whether: the main voice.

/// The facts `main_voice` decides on (mcp_actions.rs `say_as` reads them).
#[derive(Clone, Copy)]
pub(crate) struct MainFacts<'a> {
    /// Speaking on (applies to both the Mac and the phone; bug note 2026-12-16T11-51-00).
    pub(crate) speaking_on: bool,
    /// The phone owns the output (a phone turn, or the phone route).
    pub(crate) phone: bool,
    /// Another Heimdall listens on this Mac (Heimdall T3 beside the installed app): one voice.
    pub(crate) other_heimdall: bool,
    pub(crate) line: Line,
    /// Toby pressed Stop on this run's speech.
    pub(crate) run_stopped: bool,
    /// A notice run's line right after he got home: how long it waits (`SpeechPolicy::arrival_settling`). Asked only
    /// when nothing earlier decides.
    pub(crate) arrival: &'a dyn Fn() -> Option<Duration>,
}
/// What the main voice does with a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MainVoice {
    /// Shown on the island as text, not said; the reason is journalled.
    Shown(&'static str),
    /// Said on the phone.
    Phone,
    /// Held for the arrival settle (`SpeechPolicy::hold_arrival`).
    Arrival(Duration),
    /// Queued for Heimdall's voice; the hold then decides when it starts (`turn`).
    Queue,
}
pub(crate) fn main_voice(f: &MainFacts) -> MainVoice {
    // The agent's run reply (a `speak` line or its final reply), not app lines, a held line said later, a persona's or
    // Loki's line.
    let run_reply = matches!(f.line, Line::Reply | Line::Final);
    if !f.speaking_on {
        // Bug note 2026-12-16T11-51-00: Speaking off silences replies on both the Mac and the phone (text only).
        MainVoice::Shown("speaking_off")
    } else if f.other_heimdall {
        MainVoice::Shown("another_heimdall_listening")
    } else if f.line == Line::Loki && f.phone {
        // Loki's chat has no phone mode yet (stage 2).
        MainVoice::Shown("loki_not_on_the_phone")
    } else if f.phone && !(run_reply && f.run_stopped) {
        // The phone comes before the Mac's own holds: nothing plays on the Mac.
        MainVoice::Phone
    } else if run_reply && f.run_stopped {
        MainVoice::Shown("stopped")
    } else if let Some(wait) = run_reply.then(f.arrival).flatten() {
        MainVoice::Arrival(wait)
    } else {
        MainVoice::Queue
    }
}

// ---- Whether, for a recorded line (an acknowledgement).

/// Why a recorded line is not played right now, checked at decision time and again on the player thread. `epoch`: the
/// bank's interrupt count when the line was decided (Stop, a barge-in, a typed message, Speaking or Listening off).
pub(crate) fn bank_blocked(tools: &Tools, epoch: u64) -> Option<&'static str> {
    if tools.voice_bank.epoch() != epoch {
        Some("interrupted")
    } else if !tools.enabled.load(Ordering::Acquire) {
        Some("speaking_off")
    } else if tools.toby.ack_floor() == Floor::Skipped {
        // Toby's turn first, as for the main voice (`turn`).
        Some("toby_talking")
    } else if tools.agent_speech_busy() && !tools.toby.defers() && !(tools.voice_bank.ack_waiting() && !tools.heimdall_audible()) {
        // One voice at a time: the reply already speaks (or is about to), and answers by itself. A reply that has not
        // started (waiting for Toby, or still being synthesized while an ack waits its moment) does not: the ack goes
        // first and the reply waits behind it (bridge/hold.rs `link_ack`; night1130 review-fixes, the integrator's
        // ack tests).
        Some("agent_speech")
    } else if tools.voice_bank.line_playing() {
        Some("line_playing")
    } else if !tools.speech_voices.bank_matches() {
        // Bank lines are Jarvis's recordings; another chosen voice speaks for itself (night 1022 menu).
        Some("other_voice")
    } else {
        None
    }
}
/// What stops a recorded line already playing: only Stop or another interruption, and Speaking off. Toby talking does
/// not by itself; the barge-in judges it, as for the main voice (pipeline/barge_in.rs).
pub(crate) fn bank_stopped(tools: &Tools, epoch: u64) -> Option<&'static str> {
    bank_blocked(tools, epoch).filter(|r| matches!(*r, "interrupted" | "speaking_off"))
}

// ---- Whether, for the wake sound.

/// The wake sound's own switch (Settings `wake_sound`) and its Bluetooth rule: never the only sound claiming his
/// Bluetooth headphones while Speaking is off.
pub(crate) fn cue_allowed(wake_sound: bool, bluetooth: bool, speaking: bool) -> Result<(), &'static str> {
    if !wake_sound {
        Err("wake_sound_off")
    } else if bluetooth && !speaking {
        Err("bluetooth_output_with_speaking_off")
    } else {
        Ok(())
    }
}

// ---- What: the acknowledgement.

/// Whose words an acknowledgement answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Via {
    /// A spoken wake.
    Spoken,
    /// A typed message (the Agent window, the island's composer, a drop on the notch).
    Typed,
}
/// The pick an acknowledgement starts from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Pick {
    /// The rule's line for the words' language and pool (`voicebank::acks::choose`).
    Rule,
    /// The decider's line (a voicebank ack id).
    Line(String),
}
/// How the agent learns of an acknowledgement that plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tell {
    /// The wake for `through` carries it (`Tools::take_ack_line`); a skip withdraws it, and the wake sound stands in.
    Wake,
    /// The wake has gone already: a context note once it plays (pipeline/ack.rs `late_ack`); a skip lets the wake sound
    /// stand in.
    Note,
    /// Nothing (a typed message: its wake sound has played already).
    Nothing,
}
/// One acknowledgement to decide and, if it passes, play.
pub(crate) struct AckAsk<'a> {
    pub(crate) via: Via,
    pub(crate) text: &'a str,
    pub(crate) pick: Pick,
    /// The wake's sequence (spoken; 0 typed).
    pub(crate) through: u64,
    /// Picks a take and rotates the rule's lines.
    pub(crate) seed: u64,
    pub(crate) utterance: &'a str,
    pub(crate) source: &'a str,
    /// Time still to wait before it may play (`Settings::ack_delay_ms` of his quiet, or a typed message's wake sound).
    pub(crate) wait: Duration,
    /// Through speakers its echo reaches the microphone (`voice_bank::play_ack`).
    pub(crate) speakers: bool,
    /// His name on a call: the line always plays, past the fit and reply-soon checks (Toby, 5 Nov).
    pub(crate) named: bool,
    /// The recent answers start within `REPLY_SOON_MS` of the ack's moment (`reply_soon`).
    pub(crate) reply_soon: bool,
    /// Why it may not play at all, from the caller's own state (Agent off, Speaking off, not his microphone).
    pub(crate) closed: Option<&'static str>,
    pub(crate) tell: Tell,
    /// Details for the journal (utterance, source, quiet), extended here.
    pub(crate) record: Value,
}
/// The reply-soon rule: the recent answers' first speech (`expected_ms`, from his last voice) comes within
/// `REPLY_SOON_MS` of the ack's moment (`moment_ms`, from his last voice).
pub(crate) fn reply_soon(expected_ms: Option<u64>, moment_ms: u64) -> bool {
    expected_ms.is_some_and(|ms| ms < moment_ms + REPLY_SOON_MS)
}
/// A new journal record for `line`, in the one shape.
pub(crate) fn record(line: Line) -> Value {
    json!({"schema":1,"line":line.name(),"outcome":null,"reason":null})
}
/// Decides and plays one acknowledgement. Ok once it plays or waits to play; Err with the reason it was skipped. Every
/// outcome is journalled once: a skip here, a play (or a later skip) by the player (`voice_bank::play_ack_after`).
pub(crate) fn ack(tools: &Arc<Tools>, ask: AckAsk) -> Result<(), &'static str> {
    let mut record = ask.record.clone();
    record["schema"] = json!(1);
    record["line"] = json!(Line::Ack.name());
    record["via"] = json!(match ask.via { Via::Spoken => "spoken", Via::Typed => "typed" });
    let (utterance, source) = (ask.utterance.to_owned(), ask.source.to_owned());
    match decide_ack(tools, ask, &mut record) {
        Ok(()) => Ok(()),
        Err(Skip { reason, journalled }) => {
            if !journalled {
                record["outcome"] = json!("skipped");
                record["reason"] = json!(reason);
                tools.speech_gate.journal.write(&source, &utterance, record);
            }
            Err(reason)
        }
    }
}
/// The context note's id prefix for an ack the wake could not carry (`agent::notice::NoticeKind::classify`: context,
/// no turn).
pub(crate) const LATE_NOTE: &str = "ack-said";
/// A skipped acknowledgement, and whether the player journalled it already.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Skip {
    pub(crate) reason: &'static str,
    pub(crate) journalled: bool,
}
impl From<&'static str> for Skip {
    fn from(reason: &'static str) -> Self {
        Skip { reason, journalled: false }
    }
}
fn decide_ack(tools: &Arc<Tools>, ask: AckAsk, record: &mut Value) -> Result<(), Skip> {
    let text = ask.text;
    let turn_language = voicebank::acks::language(text);
    // The fit: the decider's line plays only when his words ask for what it claims; else the neutral line or nothing
    // (`voicebank::ack_gate`). A line the catalogue does not know, or in another language than his words, plays
    // nothing (below): the neutral line would answer a Polish turn in English.
    let mut pick = ask.pick.clone();
    if let Pick::Line(id) = &ask.pick {
        record["decider_line"] = json!(id);
        if voicebank::acks::resolve(id).is_some_and(|a| a.lang == turn_language) && !ask.named {
            match voicebank::ack_gate::gate(id, text) {
                voicebank::ack_gate::Gated::Keep => {}
                voicebank::ack_gate::Gated::Neutral(neutral) => {
                    record["gated_from"] = json!(id);
                    pick = Pick::Line(neutral.to_owned());
                }
                voicebank::ack_gate::Gated::Skip(reason) => {
                    record["gated_from"] = json!(id);
                    return Err(reason.into());
                }
            }
        }
    }
    // The reply-soon rule.
    if !ask.named && ask.reply_soon {
        return Err("reply_expected_soon".into());
    }
    // A retired line the decider still knows plays the line that replaced it.
    let line = match &pick { Pick::Line(id) => voicebank::acks::resolve(id), Pick::Rule => None };
    let lang = line.map_or(turn_language, |a| a.lang.as_str());
    let pool = line.map_or_else(|| voicebank::acks::pool_for(text), |a| a.pool);
    record["language"] = json!(lang);
    record["pool"] = json!(pool);
    if let Pick::Line(_) = &pick {
        match line {
            None => return Err("unknown_line".into()),
            // Never answer Polish in English: the line must be in the turn's language.
            Some(a) if a.lang != turn_language => return Err("other_language".into()),
            Some(_) => {}
        }
    }
    if let Some(reason) = ask.closed {
        return Err(reason.into());
    }
    // Toby's turn first: as the main voice, never started while he talks; in his pause it waits (`voice_bank`).
    let floor = tools.toby.ack_floor();
    if floor == Floor::Skipped {
        return Err("toby_talking".into());
    }
    let bank = &tools.voice_bank;
    let (voice, generator) = tools.bank_identity();
    let takes = bank.store().and_then(|s| s.takes(&voice, generator)).map_err(|e| {
        eprintln!("Ack bank unavailable: {e:#}");
        Skip::from("bank_unavailable")
    })?;
    let recent: Vec<String> = bank.recent_acks.lock().unwrap().iter().cloned().collect();
    let mut chosen = match (&pick, line) {
        // The decider's line: one of its takes, or nothing.
        (Pick::Line(id), Some(_)) => voicebank::acks::decider_takes(id, &takes)
            .map(|(ack, clips)| (ack, clips[((ask.seed / 7) % clips.len() as u64) as usize])),
        _ => voicebank::acks::choose(lang, pool, &takes, &recent, ask.seed),
    };
    // A typed message's stand-in for the decider: the rule's line, fitted to his words like the decider's.
    if let (Via::Typed, Some((ack, _))) = (ask.via, chosen) {
        match voicebank::ack_gate::gate(&ack.id, text) {
            voicebank::ack_gate::Gated::Keep => {}
            voicebank::ack_gate::Gated::Neutral(neutral) => {
                record["gated_from"] = json!(ack.id);
                chosen = voicebank::acks::decider_takes(neutral, &takes)
                    .map(|(ack, clips)| (ack, clips[((ask.seed / 7) % clips.len() as u64) as usize]));
            }
            voicebank::ack_gate::Gated::Skip(reason) => {
                record["gated_from"] = json!(ack.id);
                return Err(reason.into());
            }
        }
    }
    let Some((ack, clip)) = chosen else {
        return Err("no_clip_for_language".into());
    };
    record["ack"] = json!(ack.id);
    record["text"] = json!(ack.text);
    record["clip_id"] = json!(clip);
    let waits = !ask.wait.is_zero() || floor == Floor::Held;
    record["wait_ms"] = json!(ask.wait.as_secs_f64() * 1000.);
    if floor == Floor::Held {
        record["waited_for_toby"] = json!(true);
    }
    // Played now, the wake waits for it to start (tens of ms), so it only ever says what Toby actually hears. Still
    // waiting, the wake says when it will be said and that Toby talking first skips it (the wake usually takes its
    // line before the ack's moment); a skip withdraws the line while the wake has not taken it.
    let at = agent::clock::local_hms(agent::now_ms() + ask.wait.as_millis() as u64);
    let said = if !waits {
        format!("[Heimdall already said: \"{}\" at {at}]", ack.text)
    } else {
        format!("[Heimdall is saying: \"{}\" at {at}, unless {} talks first]", ack.text, crate::remote_presence::user_name())
    };
    let through = ask.through;
    if ask.tell == Tell::Wake {
        *tools.ack_said.lock().unwrap() = Some((through, said));
    }
    let told = tools.clone();
    let spoken = ack.text.clone();
    let tell = ask.tell;
    let withdraw = move |outcome: Result<(), &'static str>| {
        let reason = match outcome {
            Ok(()) if tell == Tell::Note => {
                let _ = told.context_note(LATE_NOTE, said_note(&spoken));
                return;
            }
            Ok(()) => return,
            Err(reason) => reason,
        };
        if tell == Tell::Nothing {
            return; // a typed message: its wake sound has played already
        }
        {
            let mut line = told.ack_said.lock().unwrap();
            if tell == Tell::Wake && line.as_ref().is_some_and(|(seq, _)| *seq == through) {
                line.take();
            }
        }
        // The wake went without its sound for this ack (review 23 Oct): the sound stands in, unless Toby is talking
        // again, Heimdall is already speaking or was interrupted, or Speaking is off.
        if matches!(reason, "toby_talking" | "interrupted" | "speaking_off" | "agent_speech" | "line_playing") {
            told.speech_policy.wake_skipped(reason);
        } else {
            told.speech_policy.wake_sent(capture::host_now_ns());
        }
    };
    let started = crate::voice_bank::play_ack_after(tools, clip, ask.utterance, ask.speakers, ask.wait, record.clone(), withdraw);
    match started {
        Ok(crate::voice_bank::AckStart::Playing) => {
            if tell == Tell::Note {
                let _ = tools.context_note(LATE_NOTE, said_note(&ack.text));
            }
        }
        Ok(crate::voice_bank::AckStart::Waiting) => {}
        Err(skip) => {
            // A note's ack never set the line: the one there is a newer wake's.
            if tell == Tell::Wake {
                tools.ack_said.lock().unwrap().take();
            }
            return Err(skip);
        }
    }
    let mut recent = bank.recent_acks.lock().unwrap();
    recent.push_back(ack.id.clone());
    while recent.len() > RECENT {
        recent.pop_front();
    }
    Ok(())
}
/// The note for an ack the wake could not carry (pipeline/ack.rs `late_ack`), at the moment it started.
pub(crate) fn said_note(text: &str) -> String {
    format!("[Heimdall already said: \"{text}\" at {}]", agent::clock::local_hms(agent::now_ms()))
}

// ---- The journal.

/// One record waiting for the writer.
struct Entry {
    session: PathBuf,
    source: String,
    utterances: Vec<String>,
    at: u64,
    payload: Value,
}
/// Writes every play or skip as `speech_line`, off the speech threads (a held SQLite lock never delays a line).
pub(crate) struct Journal {
    session: Arc<Mutex<Option<PathBuf>>>,
    tx: Mutex<Option<mpsc::Sender<Entry>>>,
    pending: Arc<AtomicUsize>,
}
impl Journal {
    pub(crate) fn new(session: Arc<Mutex<Option<PathBuf>>>) -> Self {
        Self { session, tx: Mutex::new(None), pending: Arc::new(AtomicUsize::new(0)) }
    }
    /// The diagnostic has no timed source for a main-voice reply. Keep the
    /// outcome and routing evidence without duplicating its words.
    fn diagnostic(utterance: &str, mut payload: Value) -> Value {
        if utterance.is_empty() && payload["line"] != "ack" && !payload["output_end_wall_ns"].is_u64() {
            if let Some(fields)=payload.as_object_mut() { fields.remove("text"); }
        }
        payload
    }

    /// A record in the one shape (`record`), with its outcome and reason set. `utterance`: the words it answers, if any.
    pub(crate) fn write(&self, source: &str, utterance: &str, payload: Value) {
        let Some(session) = self.session.lock().unwrap().clone() else { return };
        let source = if source.is_empty() { "heimdall:speech".to_owned() } else { source.to_owned() };
        let utterances = if utterance.is_empty() { vec![] } else { vec![utterance.to_owned()] };
        let entry = Entry { session, source, utterances, at: capture::host_now_ns(), payload: Self::diagnostic(utterance, payload) };
        let mut tx = self.tx.lock().unwrap();
        if tx.is_none() {
            let (sender, rx) = mpsc::channel::<Entry>();
            let pending = self.pending.clone();
            let spawned = std::thread::Builder::new().name("heimdall-speech-journal".into()).spawn(move || {
                let mut open: Option<(PathBuf, heimdall_archive::Journal)> = None;
                while let Ok(entry) = rx.recv() {
                    if open.as_ref().is_none_or(|(path, _)| *path != entry.session) {
                        open = heimdall_archive::Journal::open(&entry.session).map(|j| (entry.session.clone(), j))
                            .map_err(|e| eprintln!("Speech journal unavailable: {e:#}")).ok();
                    }
                    if let Some((_, journal)) = &open {
                        if let Err(e) = journal.event(KIND, &entry.source, &entry.utterances, entry.at, entry.payload) {
                            eprintln!("Speech journal write failed: {e:#}");
                        }
                    }
                    pending.fetch_sub(1, Ordering::AcqRel);
                }
            });
            if let Err(e) = spawned {
                return eprintln!("Speech journal writer unavailable: {e}");
            }
            *tx = Some(sender);
        }
        self.pending.fetch_add(1, Ordering::AcqRel);
        if tx.as_ref().unwrap().send(entry).is_err() {
            self.pending.fetch_sub(1, Ordering::AcqRel);
        }
    }
    /// Waits until every record handed over so far is written (tests read the archive next).
    #[cfg(test)]
    pub(crate) fn settle(&self) {
        let began = std::time::Instant::now();
        while self.pending.load(Ordering::Acquire) > 0 && began.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// The gate's state on `Tools`: the journal, and what each queued main-voice job is, so its end is journalled once.
pub(crate) struct Gate {
    pub(crate) journal: Arc<Journal>,
    jobs: Mutex<HashMap<u64, Job>>,
    /// Tests: the recent answers' first speech in ms (`latency::expected_reply_ms` otherwise).
    #[cfg(test)]
    pub(crate) test_expected_reply_ms: Mutex<Option<u64>>,
}
struct Job {
    line: Line,
    op: String,
    /// The words as the agent wrote them (the queue's copy may be dropped before the job's end arrives).
    text: String,
    /// Why it will end unheard, set before its cancellation arrives (Stop, his words reaching the agent).
    reason: Option<&'static str>,
    /// Bug note 2026-12-15T02-53-07: the task result's relay input it is the reply to (`Provenance::answers`).
    answers: Option<String>,
}
/// The most jobs remembered: one whose end never came (a retired queue) is forgotten with the oldest.
const JOBS: usize = 128;
impl Gate {
    pub(crate) fn new(session: Arc<Mutex<Option<PathBuf>>>) -> Self {
        Self {
            journal: Arc::new(Journal::new(session)),
            jobs: Mutex::new(HashMap::new()),
            #[cfg(test)]
            test_expected_reply_ms: Mutex::new(None),
        }
    }
    /// The recent answers' first speech, from his last voice (`latency::expected_reply_ms`; none before three replies).
    pub(crate) fn expected_reply_ms(&self) -> Option<u64> {
        #[cfg(test)]
        return *self.test_expected_reply_ms.lock().unwrap();
        #[cfg(not(test))]
        return crate::latency::expected_reply_ms();
    }
    /// The main voice queued `job` as `line` (mcp_actions.rs `say_as`).
    pub(crate) fn queued(&self, job: u64, line: Line, op: &str, text: &str) {
        let mut jobs = self.jobs.lock().unwrap();
        if jobs.len() >= JOBS {
            if let Some(&oldest) = jobs.keys().min() {
                jobs.remove(&oldest);
            }
        }
        // Queued inside the line's provenance (`mcp_actions::Host::say_as`): what it answers is read now.
        let answers = super::speech_policy::Provenance::current().answers;
        jobs.insert(job, Job { line, op: op.into(), text: text.into(), reason: None, answers });
    }
    /// `job` will end unheard for `reason` (its cancellation follows).
    pub(crate) fn ending(&self, job: u64, reason: &'static str) {
        if let Some(j) = self.jobs.lock().unwrap().get_mut(&job) {
            j.reason.get_or_insert(reason);
        }
    }
    /// A main-voice job ended: `outcome` and `reason` as journalled. A job the gate never saw queued is the agent's
    /// reply (`Tools::speak` called directly). Returns, for a job that is a task result's reply (`Job::answers`), that
    /// relay input and the reason the job ended for (its own, or the one set before its cancellation).
    pub(crate) fn ended(&self, job: u64, outcome: &str, reason: Option<&str>, text: Option<&str>) -> Option<(String, Option<String>)> {
        let known = self.jobs.lock().unwrap().remove(&job);
        let line = known.as_ref().map_or(Line::Reply, |j| j.line);
        let reason = reason.or(known.as_ref().and_then(|j| j.reason));
        let answered = known.as_ref().and_then(|j| j.answers.clone()).map(|a| (a, reason.map(str::to_owned)));
        let mut rec = record(line);
        rec["outcome"] = json!(outcome);
        rec["reason"] = json!(reason);
        rec["job"] = json!(job);
        if matches!(outcome,"played"|"stopped") {
            rec["output_end_wall_ns"] = json!(heimdall_archive::wall_ns());
        }
        if let Some(op) = known.as_ref().map(|j| j.op.as_str()).filter(|op| !op.is_empty()) {
            rec["op"] = json!(op);
        }
        if let Some(text) = text.or(known.as_ref().map(|j| j.text.as_str()).filter(|t| !t.is_empty())) {
            rec["text"] = json!(text);
        }
        self.journal.write("", "", rec);
        answered
    }
    /// A main-voice line that never reached the queue: shown as text, sent to the phone, or dropped while held.
    pub(crate) fn line(&self, line: Line, outcome: &str, reason: Option<&str>, text: &str, op: &str) {
        let mut rec = record(line);
        rec["outcome"] = json!(outcome);
        rec["reason"] = json!(reason);
        if !text.is_empty() {
            rec["text"] = json!(text);
        }
        if !op.is_empty() {
            rec["op"] = json!(op);
        }
        self.journal.write("", "", rec);
    }
}

/// Bug note 2026-12-15T02-53-07: what a line's end, as the gate journals it (`Gate::ended`, `Gate::line`), says of the
/// task result it is the reply to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reach {
    /// Played to its end (on the Mac, or sent whole to the phone that owns the voice): the result is told.
    Played,
    /// Held back by his own choice: Speaking off, his Stop, another Heimdall as the voice, Loki's phone mode, the voice
    /// itself refusing the line (Jarvis's memory refusal). Settled, never offered again, never counted as heard.
    Quiet,
    /// Skipped because he was talking: held for his silence or carried to his next words; its replay decides.
    Waits,
    /// Failed, cut part-way (talked over), dropped unheard, or its route went: offered to the relay once more.
    Unheard,
}
/// The rule for `Reach`. A line cut after it started (`stopped` for a barge-in) is not played: only a whole line is.
pub(crate) fn reach(outcome: &str, reason: Option<&str>) -> Reach {
    match (outcome, reason) {
        ("played", _) => Reach::Played,
        (_, Some("speaking_off" | "another_heimdall_listening" | "loki_not_on_the_phone" | "stopped" | "stop_pressed" | "stopped_on_the_phone")) => Reach::Quiet,
        ("failed", Some(r)) if memory_refusal(r) => Reach::Quiet,
        ("skipped", Some("toby_talking")) => Reach::Waits,
        _ => Reach::Unheard,
    }
}

/// Review of the first fix (15 Dec): a speech failure is the voice's own memory refusal only in the words that refusal
/// uses (speak/src/drama3.rs: the admission line, the sidecar's `memory_refusal` and exit 73, a load cancelled for
/// memory, the engine's "Need … GB available before loading"). Any other failure that names Jarvis (a crash, a lost
/// device, a sidecar that died) is a miss, not his quiet.
pub(crate) fn memory_refusal(reason: &str) -> bool {
    reason.contains("Not enough free memory for Jarvis")
        || reason.contains(speak::drama3::LOAD_CANCELLED_MEMORY)
        || reason.contains("Memory unload (exit 73)")
        || (reason.contains("Need ") && reason.contains(" GB available before loading"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Review of the first fix (15 Dec): only the voice's memory refusal is quiet; a crash that names Jarvis is a miss.
    #[test]
    fn only_a_memory_refusal_counts_as_quiet_never_a_jarvis_crash() {
        for refusal in ["Not enough free memory for Jarvis right now (needs 31.1 GB, 15.7 GB free)", "Not enough free memory for Jarvis (40.0 GB free, he needs 55.0 GB). Phonon S speaks.",
            "load cancelled for memory", "sidecar load: closed; Memory unload (exit 73)", "Need 55 GB available before loading Drama 3"] {
            assert_eq!(reach("failed", Some(refusal)), Reach::Quiet, "{refusal}");
        }
        for crash in ["Jarvis sidecar exited (signal 9)", "jarvis: Metal device lost", "Jarvis crashed while rendering", "sidecar load: closed",
            "free memory check failed", "output device unavailable", "speech queue unavailable: closed"] {
            assert_eq!(reach("failed", Some(crash)), Reach::Unheard, "{crash}");
        }
    }

    /// Bug note 2026-12-15T02-53-07: only a whole played line tells a result; his own quiet settles it without being
    /// heard; a cut, a failure or a lost route offers it once more; a line skipped while he talked waits for its replay.
    #[test]
    fn a_result_reply_counts_only_when_it_played_whole_or_his_quiet_held_it() {
        assert_eq!(reach("played", None), Reach::Played);
        for (outcome, reason) in [("shown", "speaking_off"), ("shown", "another_heimdall_listening"), ("shown", "stopped"), ("stopped", "stop_pressed"),
            ("skipped", "stop_pressed"), ("skipped", "stopped_on_the_phone"), ("failed", "Not enough free memory for Jarvis right now")] {
            assert_eq!(reach(outcome, Some(reason)), Reach::Quiet, "{outcome} {reason}");
        }
        assert_eq!(reach("skipped", Some("toby_talking")), Reach::Waits);
        for (outcome, reason) in [("stopped", Some("toby_talked_over")), ("stopped", Some("guest_talked_over")), ("skipped", Some("his_words_reached_the_agent")),
            ("failed", Some("no_audio_played")), ("failed", Some("queue_failed")), ("failed", Some("audio device lost")), ("shown", Some("mac_output_moved")), ("skipped", Some("phone_route_gone")), ("skipped", None)] {
            assert_eq!(reach(outcome, reason), Reach::Unheard, "{outcome} {reason:?}");
        }
    }

    #[test]
    fn unbound_speech_diagnostic_keeps_outcome_without_copying_words() {
        for outcome in ["played","skipped","stopped","failed"] {
            let item=json!({"line":"reply","text":"private marker","outcome":outcome,"job":41});
            let clean=Journal::diagnostic("", item.clone());
            assert!(clean.get("text").is_none());
            assert_eq!(clean["outcome"],outcome);
            assert_eq!(clean["job"],41);
            assert_eq!(Journal::diagnostic("linked",item.clone()),item);
        }
    }

    /// Bug note 2026-11-30T10-26-47: one rule decides when every line starts. An acknowledgement waits out his pause and
    /// is skipped while he talks, exactly as a reply line; only a reply's latch and his words' drop are a reply's own.
    #[test]
    fn every_line_takes_its_turn_from_the_same_rule() {
        let talking = Turn { talking: true, ..Default::default() };
        let pause = Turn { pause: true, ..Default::default() };
        let quiet = Turn::default();
        for line in [Line::Reply, Line::Final, Line::Persona, Line::Held, Line::App, Line::Ack] {
            assert_eq!(turn(line, talking), Floor::Skipped, "{line:?} never starts while he talks");
            assert_eq!(turn(line, pause), Floor::Held, "{line:?} waits out his pause");
            assert_eq!(turn(line, quiet), Floor::Free, "{line:?} plays when he is quiet");
        }
        let latched = Turn { latched: true, ..Default::default() };
        let dropped = Turn { dropped: true, ..Default::default() };
        assert_eq!(turn(Line::Reply, latched), Floor::Skipped);
        assert_eq!(turn(Line::Reply, dropped), Floor::Dropped);
        assert_eq!(turn(Line::Ack, latched), Floor::Free, "an ack is the newest wake's, not the skipped reply's");
        assert_eq!(turn(Line::Ack, dropped), Floor::Free);
    }

    #[test]
    fn the_main_voice_decides_whether_in_one_place() {
        let never = || None;
        let base = MainFacts { speaking_on: true, phone: false, other_heimdall: false, line: Line::Reply, run_stopped: false, arrival: &never };
        assert_eq!(main_voice(&base), MainVoice::Queue);
        assert_eq!(main_voice(&MainFacts { speaking_on: false, ..base }), MainVoice::Shown("speaking_off"));
        assert_eq!(main_voice(&MainFacts { speaking_on: false, phone: true, ..base }), MainVoice::Shown("speaking_off"), "Speaking off keeps the phone silent too");
        assert_eq!(main_voice(&MainFacts { other_heimdall: true, ..base }), MainVoice::Shown("another_heimdall_listening"));
        assert_eq!(main_voice(&MainFacts { run_stopped: true, ..base }), MainVoice::Shown("stopped"));
        assert_eq!(main_voice(&MainFacts { run_stopped: true, line: Line::App, ..base }), MainVoice::Queue, "Stop mutes the run, not the app");
        assert_eq!(main_voice(&MainFacts { line: Line::Loki, phone: true, ..base }), MainVoice::Shown("loki_not_on_the_phone"));
        let settle = || Some(Duration::from_secs(30));
        assert_eq!(main_voice(&MainFacts { arrival: &settle, ..base }), MainVoice::Arrival(Duration::from_secs(30)));
        assert_eq!(main_voice(&MainFacts { arrival: &settle, line: Line::Held, ..base }), MainVoice::Queue);
        assert_eq!(Line::for_op("final-reply:r1", false, false, false), Line::Final);
        assert_eq!(Line::for_op("quota:x", false, false, false), Line::App);
        assert_eq!(Line::for_op("op1", true, false, false), Line::Held);
    }

    #[test]
    fn the_reply_soon_rule_measures_from_the_acks_moment() {
        assert!(!reply_soon(None, 0), "no estimate before three replies");
        assert!(reply_soon(Some(3_500), 1_600));
        assert!(!reply_soon(Some(3_600), 1_600));
    }
}
