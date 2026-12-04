//! Who speaks on the user's microphone (after Heimdall's own reply came back through the
//! speakers labelled as him and woke the agent): "the mic should label speech as the user only when it actually matches my
//! voice signature, not everything from the Shure mic", and Heimdall's own voice "shouldn't be sent to you".
//!
//! - Each utterance on his microphone is embedded whole (at most six seconds) by the same
//!   encoder the barge-in uses, asked at its speech end so the answer is usually there when the final arrives; the
//!   final waits at most `WAIT` for it.
//! - The scores against his voice print (`UserVoice`) and Heimdall's own voices give the verdict
//!   (`heimdall_voice::mic_verdict`): `User`, `Heimdall` (archived as Heimdall's, never the decider's or the agent's),
//!   or `Unknown` (labelled "Unknown", context only: it never wakes, steers, sends early or grants `listen_to`).
//!   `Unknown` needs a safe call: a reliable utterance (1.5 s of speech, at speaking level) clearly unlike his print,
//!   or any line not his while Heimdall was audible through speakers. A short or unclear line stays his.
//! - A long utterance is judged on the six seconds holding most of its words, not its centre (a pause).
//! - When the echo guard kept some words of an utterance over Heimdall's echo, only those words' audio is judged, so
//!   his voice over the echo is still his; not confidently his while Heimdall spoke is Unknown (never a wake).
//! - The primary microphone is judged (his print and the thresholds were measured on it), and the phone's live
//!   microphone on its own audio (night 1130, below).
//! - Every verdict is a `mic_voice` evidence record; the text echo guard applies either way.
//!
//! **Only his identified voice has authority** (night 1130; "the interruptions from me can only
//! happen when you identify my voice as mine… It should only go to the decider when it identifies that this is the user's
//! voice, or a voice of someone who I'm supposed to listen to… Anything else doesn't interrupt you and doesn't stop
//! you"; bug notes 2026-11-29T08-17-16 and 2026-11-29T00-19-22). Once his voice print exists, a line is his
//! (`owner_line`) only when the print verified it: on the Mac's primary microphone, on the phone's own audio, or on the
//! Mac's copy of a phone line (pipeline/phone_wins.rs). No verdict (`Unverified`: the encoder down, too little audio, a
//! secondary microphone that is never judged) is not his: the line stays in the transcript and the decider's context,
//! but never wakes, sends early, answers a card, grants `listen_to` or stops speech. A listened guest keeps their own
//! standing (`like_owner`). Before any print of his exists (a fresh install) nothing can be verified, so his microphone
//! stays his as before (`voice_identity_on`). A check that answered late is asked again at the final, not settled as
//! unverified (`late`).
//!
//! **Yes until the voice is identified** (pub1204; "brand new user, first of all it should be yes
//! until your voice is identified"). A print has authority only once it has verified one of the user's lines
//! (`UserVoice::identified`). Until then no line is called someone else's on its say-so (an `Unknown` verdict stays
//! `Unverified`, reason `unidentified`) and every voice on the microphone keeps the rule from before any print. On 3 Dec
//! Morgan's print from Setup never matched his voice on his EarPods: his long lines were called Unknown, his short ones
//! had no verdict, and none of them, "Hey Kuzya" included, could wake his assistant. His first verified line identifies
//! him (`Pipeline::user_voice_verified`); supported wakes on a microphone the print does not fit build that
//! microphone's set meanwhile (`UserVoice::start_device`).
//! Persona mode still hears his unverified lines (`his_mic_line`, utterances.rs `persona_line`): measured 30 Nov, a
//! quarter of his own primary-microphone lines get no verdict, too many to drop from a conversation.
use super::heimdall_voice::{self, MicVoice, Scores};
use super::*;
use speakers::embedding::Embedding;
use std::time::Duration;

/// How long a final waits for its utterance's voice before it goes on unverified.
#[cfg_attr(test, allow(dead_code))] // the live path only; tests take a hook instead
const WAIT: Duration = Duration::from_millis(700);
/// Around each kept word over the echo, so its edges are in the clip.
const KEPT_PAD_NS: u64 = 50_000_000;
/// How far the judged stretch may reach past the prefetched clip and still use its answer.
const PREFETCH_SLACK_NS: u64 = 400_000_000;
/// The encoder reads six seconds at most.
const WINDOW_NS: u64 = 6_000_000_000;
/// Verdicts and line voices kept (the early send and the final read the same verdict; the decider reads it later).
const KEPT: usize = 256;

/// Whose line an admitted turn is, for the decider's gate (send_worker.rs) and the wake triggers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Line {
    /// His microphone, with his voice (or no verdict).
    Owner,
    /// His microphone, another voice.
    Unknown,
    /// A guest the user listens to (listen_to.rs): a call guest, or a person in the room on his microphone (room_voice.rs):
    /// counts like his line for waking, never as his own words (`owner_line`).
    Guest(String),
}

/// One utterance's verdict.
#[derive(Clone, Debug)]
pub(super) struct Heard {
    pub(super) voice: MicVoice,
    pub(super) scores: Option<Scores>,
    pub(super) reason: &'static str,
    /// ---- room voices (night 1128): the judged audio's voice, for naming a voice not his (room_voice.rs) ----
    pub(super) embedding: Option<Embedding>,
    /// A safe sample of someone else: a reliable utterance, nothing of Heimdall's or an app's around it.
    pub(super) codable: bool,
}
impl Heard {
    fn unverified(reason: &'static str) -> Self {
        Self { voice: MicVoice::Unverified, scores: None, reason, embedding: None, codable: false }
    }
}

#[derive(Default)]
pub(super) struct MicVoices {
    /// Asked at speech end, per source: the utterance's start, the clip's end and the encoder's answer.
    pending: HashMap<String, (u64, u64, crossbeam_channel::Receiver<Result<Embedding>>)>,
    /// Verdicts by (source, utterance start, judged stretch).
    verdicts: VecDeque<((String, u64, u64, u64), Heard)>,
    /// Admitted lines by observation id.
    lines: VecDeque<(String, Line)>,
    /// Lines his voice print verified as his (a `the user` verdict on the primary microphone, not playback), by id: the only
    /// microphone lines a persona hears (persona/mod.rs).
    verified: VecDeque<String>,
    /// The apps' recent words (pipeline/playback.rs).
    pub(super) playback: super::playback::Playback,
    /// The microphone's stretches judged against the Mac's output (pipeline/playback_echo.rs).
    pub(super) echoes: super::playback_echo::Echoes,
    /// Voice questions put to the agent, by call source: when (pipeline/speaker_tracks.rs `voice_question`).
    pub(super) asked: HashMap<String, u64>,
    /// ---- night1130 voice-identity: the encoder's answer that came after `WAIT` (`mic_voice_scores`), kept so the
    /// final asks it again instead of settling the line unverified. ----
    #[cfg_attr(test, allow(dead_code))]
    late: Option<crossbeam_channel::Receiver<Result<Embedding>>>,
}

/// The stretch of `words` to judge: all of them, or the six seconds holding the most of their time (a long line's
/// centre can be a pause: a 96-second wake on 30 Oct scored 0.04 against his print on its centre).
fn spoken_window(words: &[Word]) -> Option<(u64, u64)> {
    let (first, last) = (words.first()?, words.last()?);
    if last.end_ns.saturating_sub(first.start_ns) <= WINDOW_NS {
        return Some((first.start_ns, last.end_ns));
    }
    let covered = |from: u64| -> u64 { words.iter().map(|w| w.end_ns.min(from + WINDOW_NS).saturating_sub(w.start_ns.max(from))).sum() };
    let from = words.iter().map(|w| w.start_ns).max_by_key(|f| (covered(*f), std::cmp::Reverse(*f)))?;
    Some((from, from + WINDOW_NS))
}

impl Pipeline {
    /// His microphone's speech started: the encoder's helper starts now if it was idle, so its answer is ready at the
    /// final (a cold start takes longer than the final waits).
    pub(super) fn mic_voice_warm(&self, source: &str) {
        if !self.replay && self.voice_judged(source) && self.heimdall_voice.user.ready() {
            self.warm_voice_check();
        }
    }
    /// His microphone's speech ended: ask the encoder for the utterance's voice now, ahead of its final (an
    /// utterance of at most six seconds: a longer one is judged on its most spoken six seconds, known from its words).
    pub(super) fn mic_voice_prefetch(&mut self, source: &str, end_ns: u64) {
        if self.replay || !self.voice_judged(source) {
            return;
        }
        let Some(start) = self.active.get(source).map(|u| u.start) else { return };
        if end_ns.saturating_sub(start) > WINDOW_NS {
            return;
        }
        let Some(encoder) = self.heimdall_voice.encoder.clone().filter(|e| e.available()) else { return };
        let Some(audio) = self.audio.get(source).and_then(|r| r.clip(start, end_ns).ok()) else { return };
        if audio.len() < heimdall_voice::MIC_MIN_SAMPLES {
            return;
        }
        if let Some(rx) = encoder.identify(audio) {
            self.mic_voices.pending.insert(source.to_owned(), (start, end_ns, rx));
        }
    }
    /// The voice of the utterance on `source` that began at `start` and ended at `end` (host clock), with its words
    /// `all`. When the echo guard left some echo out (`echo`), only the words it kept are judged. Asked once per
    /// utterance and stretch.
    pub(super) fn mic_voice(&mut self, source: &str, utterance: &str, start: u64, end: u64, all: &[Word], echo: Option<&echo_guard::Verdict>) -> Heard {
        let stretch = echo.is_some_and(|v| v.any());
        let judged = match echo.filter(|v| v.any()) { Some(v) => v.kept(all), None => all.to_vec() };
        let (from, to) = spoken_window(&judged).unwrap_or((start, end));
        let key = (source.to_owned(), start, from, to);
        if let Some((_, h)) = self.mic_voices.verdicts.iter().find(|(k, _)| *k == key) {
            return h.clone();
        }
        let voiced_ns: u64 = judged.iter().map(|w| w.end_ns.min(to).saturating_sub(w.start_ns.max(from))).sum();
        // Over the echo: only his kept words' own audio, joined (the echo between them would pull it to Heimdall's).
        let clip = match self.audio.get(source) {
            Some(r) if stretch => {
                let parts: Vec<f32> = judged.iter().filter(|w| w.end_ns > from && w.start_ns < to)
                    .filter_map(|w| r.clip(w.start_ns.saturating_sub(KEPT_PAD_NS).max(from), (w.end_ns + KEPT_PAD_NS).min(to)).ok()).flatten().collect();
                (!parts.is_empty()).then_some(parts)
            }
            Some(r) => r.clip(from, to).ok(),
            None => None,
        };
        let level = clip.as_deref().map_or(0., heimdall_voice::rms);
        let reliable = voiced_ns >= heimdall_voice::MIC_RELIABLE_NS && level >= heimdall_voice::SPEECH_RMS;
        // Heimdall audible through speakers around it: no benefit of the doubt (its echo can be quiet and short).
        let audible = !self.tools.speech_policy.played_around(from, to).is_empty();
        // The answer asked at speech end, only if its clip covers what is judged now (a later part of the utterance,
        // or a forced final before the last speech end, is asked again).
        let pending = self.mic_voices.pending.remove(source);
        let prefetched = pending.filter(|(s, e, _)| !stretch && *s == start && from.saturating_sub(*s) <= PREFETCH_SLACK_NS && to <= e.saturating_add(PREFETCH_SLACK_NS)).map(|(_, _, rx)| rx);
        let device = self.sources.get(source).map(|i| i.label.clone()).unwrap_or_default();
        let scored = self.mic_voice_scores(clip, prefetched, device);
        // ---- night1130 voice-identity: an answer still on its way is waited for again at the final (an unverified
        // line has no authority now, so a slow encoder must not cost him the line). Not remembered as a verdict. ----
        if let Some(rx) = self.mic_voices.late.take() {
            self.mic_voices.pending.insert(source.to_owned(), (start, to, rx));
            return Heard::unverified("late");
        }
        let mut heard = match scored {
            Ok((scores, embedding)) => Heard { voice: heimdall_voice::mic_verdict(&scores, reliable, audible), scores: Some(scores), reason: "scored", embedding, codable: false },
            Err(reason) => Heard::unverified(reason),
        };
        // An app talking around it: a voice clearly not his gets no benefit of the doubt (pipeline/playback.rs).
        let app_audible = self.app_audible(from, to);
        heard.codable = reliable && !audible && !app_audible && !stretch;
        let judged_voice = heimdall_voice::app_audible_verdict(heard.voice, heard.scores.as_ref(), app_audible, voiced_ns, level);
        if judged_voice != heard.voice {
            heard.voice = judged_voice;
            heard.reason = "app_audible";
        }
        // ---- pub1204 (module docs): a print that has not identified the user calls no one else; their verified line
        // identifies them. ----
        if heard.voice == MicVoice::Unknown && !self.print_identified() {
            heard.voice = MicVoice::Unverified;
            heard.reason = "unidentified";
        }
        if heard.voice == MicVoice::Owner {
            self.user_voice_verified();
        }
        let mut record = serde_json::json!({"schema":1,"voice":heard.voice,"reason":heard.reason,"start_ns":from,"end_ns":to,
            "stretch":stretch,"voiced_s":voiced_ns as f64 / 1e9,"rms":level,"reliable":reliable,"heimdall_audible":audible,"app_audible":app_audible,
            "user_ready":self.heimdall_voice.user.ready(),"user_identified":self.heimdall_voice.user.identified()});
        if let Some(s) = &heard.scores {
            record["user"] = serde_json::json!(s.user);
            record["heimdall"] = serde_json::json!(s.heimdall);
        }
        let _ = self.index.evidence.event("mic_voice", source, &[utterance.to_owned()], to, record);
        if matches!(heard.voice, MicVoice::Heimdall | MicVoice::Unknown) {
            let s = heard.scores.as_ref();
            eprintln!("voice: {} on the microphone (User {:.2}, Heimdall {:.2})", if heard.voice == MicVoice::Heimdall { "Heimdall's own voice" } else { "not User's voice" },
                s.and_then(|s| s.user).unwrap_or(f32::NAN), s.and_then(|s| s.heimdall.as_ref().map(|h| h.1)).unwrap_or(f32::NAN));
        }
        self.mic_voices.verdicts.push_back((key, heard.clone()));
        while self.mic_voices.verdicts.len() > KEPT {
            self.mic_voices.verdicts.pop_front();
        }
        heard
    }
    /// The judged audio's scores, or why there are none.
    fn mic_voice_scores(&mut self, clip: Option<Vec<f32>>, prefetched: Option<crossbeam_channel::Receiver<Result<Embedding>>>, device: String) -> std::result::Result<(Scores, Option<Embedding>), &'static str> {
        #[cfg(test)]
        {
            let _ = (clip, prefetched);
            // The utterance's voice as an embedding, scored against the real print like the live path (pub1204).
            if let Some(e) = self.hooks.mic_heard.pop_front() {
                return Ok((self.heimdall_voice.scores_on(&e, &device), Some(e)));
            }
            let (user, heimdall) = self.hooks.mic_voice.pop_front().ok_or("no_check")?;
            let embedding = self.hooks.mic_embedding.pop_front();
            let room = embedding.as_ref().and_then(|e| self.heimdall_voice.room.lock().unwrap().closest(e));
            Ok((Scores { user, heimdall: heimdall.map(|c| ("test".to_string(), c)), room }, embedding))
        }
        #[cfg(not(test))]
        {
            let encoder = self.heimdall_voice.encoder.clone().filter(|e| e.available()).ok_or("encoder_unavailable")?;
            let rx = match prefetched {
                Some(rx) => rx,
                None => {
                    let audio = clip.ok_or("no_audio")?;
                    if audio.len() < heimdall_voice::MIC_MIN_SAMPLES {
                        return Err("too_short");
                    }
                    encoder.identify(audio).ok_or("encoder_busy")?
                }
            };
            match rx.recv_timeout(WAIT) {
                Ok(Ok(e)) => Ok((self.heimdall_voice.scores_on(&e, &device), Some(e))),
                Ok(Err(_)) => Err("encoder_error"),
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    self.mic_voices.late = Some(rx);
                    Err("late")
                }
                Err(_) => Err("encoder_error"),
            }
        }
    }
    pub(super) fn note_line_voice(&mut self, id: &str, line: Line) {
        self.mic_voices.lines.retain(|(k, _)| k != id);
        self.mic_voices.lines.push_back((id.to_owned(), line));
        while self.mic_voices.lines.len() > KEPT {
            self.mic_voices.lines.pop_front();
        }
    }
    pub(super) fn note_verified(&mut self, id: &str) {
        if self.mic_voices.verified.iter().any(|k| k == id) { return }
        self.mic_voices.verified.push_back(id.to_owned());
        while self.mic_voices.verified.len() > KEPT {
            self.mic_voices.verified.pop_front();
        }
    }
    /// Night 1130: a line another check called not his is not verified either (the Mac's verdict on a phone line).
    pub(super) fn mic_voices_unverify(&mut self, id: &str) { self.mic_voices.verified.retain(|k| k != id); }
    pub(super) fn voice_verified(&self, id: &str) -> bool { self.mic_voices.verified.iter().any(|k| k == id) }
    pub(super) fn line_voice(&self, id: &str) -> Option<&Line> {
        self.mic_voices.lines.iter().rev().find(|(k, _)| k == id).map(|(_, l)| l)
    }
    /// The line `id` on `source` is the user's own, with his authority: his microphone, his voice as his print verified
    /// it (night 1130, module docs), and not a voice that is not his (another voice, or a person in the room he listens
    /// to: their words wake like his but never count as his, room_voice.rs).
    pub(super) fn owner_line(&self, source: &str, id: &str) -> bool {
        self.his_mic_line(source, id) && (self.voice_verified(id) || !self.voice_identity_on())
    }
    /// ---- night1130 voice-identity ----
    /// The line `id` came from his microphones and no check called it someone else's: verified his, or never verified
    /// (the rule before 30 Nov). Only for what carries no authority: a persona's conversation, which Mac line waits for
    /// the phone's copy, a drop he made with his own hands.
    pub(super) fn his_mic_line(&self, source: &str, id: &str) -> bool {
        self.user_source(source) && !matches!(self.line_voice(id), Some(Line::Unknown | Line::Guest(_)))
    }
    /// His voice print has identified him (`UserVoice::identified`, pub1204), so only an identified voice has his
    /// authority. Before that (no print, or a print that has verified none of his lines yet) his microphone is his.
    pub(super) fn voice_identity_on(&self) -> bool {
        #[cfg(test)]
        if !self.hooks.use_print { return self.hooks.voice_identity; }
        self.heimdall_voice.user.identified()
    }
    /// Pub1204: whether the print may call a line someone else's (`Unknown`): only once it has identified him. The older
    /// rigs hand fake verdicts and assume it (`Hooks::use_print` reads the real print).
    pub(super) fn print_identified(&self) -> bool {
        #[cfg(test)]
        if !self.hooks.use_print { return true; }
        self.heimdall_voice.user.identified()
    }
    /// The microphones whose lines the voice print judges: the Mac's primary microphone, and the phone's live
    /// microphone on its own audio (bug note 2026-11-29T00-19-22: "the voice print run on the phone's own audio").
    pub(super) fn voice_judged(&self, source: &str) -> bool {
        self.primary_mic(source) || self.phone_source(source)
    }
    /// ---- end night1130 voice-identity ----
    /// The line counts like his for waking Heimdall: his own, or a listened guest's (listen_to.rs).
    pub(super) fn like_owner(&self, source: &str, id: &str) -> bool {
        self.owner_line(source, id) || matches!(self.line_voice(id), Some(Line::Guest(_)))
    }
}
