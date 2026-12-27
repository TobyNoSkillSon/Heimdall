//! The Mac's own output heard on a Mac microphone, judged by its sound (bug note 2026-11-27T19-36-02).
//!
//! 27 Nov 19:35: an interview in ego lite played through the MacBook speakers; the Shure heard it faintly and the
//! recogniser garbled it ("and we read the creating process that we have equivalent or end gamers don't like"), so the
//! same-words rule (playback.rs) found too few shared runs, and the voice check (0.33 against his print) had no app
//! "talking" around it: the app's utterance was still open, with no words yet. The line woke the agent as Toby's.
//! Toby: "I don't really know and I don't really care how you will do it, I just want you to do it."
//!
//! Every recorded app and Heimdall's own output are tapped on the microphone's host clock, and the pipeline keeps 30 s
//! of each (`AudioRing`). At a microphone line's final, the stretch of its words is compared with what those taps
//! played (`capture::playback_match`: delay, echo path, then any talk the output cannot explain), with up to
//! `CONTEXT_NS` before it as context:
//! - **Playback** (every voiced frame explained by the output, no near-end talk): an app's playback is "Unknown",
//!   context only, never a wake (evidence `mic_playback`, `via: "audio"`); Heimdall's own output (its replies, a
//!   persona's voice, a voice-bank line) is Heimdall's, archived only. A line his print verified as his is overruled
//!   only by a certain match (`Match::certain`: his own voice played back is still playback).
//! - **Mixed** (his talk over the output) and **Near** (the microphone does not hear the output: headphones) stay his.
//! - The same check runs on the barge-in's and the hold's windows (barge_in.rs): Heimdall's or a persona's voice heard
//!   back is never his voice stopping or holding Heimdall.
//!
//! Every judged line is a `mic_echo` evidence record with the measures (verdict, correlation, delay, frames).
use super::*;
use capture::playback_match::{self, Match, Verdict};

/// Audio before the judged stretch used as context (noise floor, delay, echo path).
pub(super) const CONTEXT_NS: u64 = 10_000_000_000;
/// Around the words: their edges.
const PAD_NS: u64 = 100_000_000;
/// Judgements kept (the early send and the final judge the same stretch).
const KEPT: usize = 64;
const SAMPLE_NS: u64 = 62_500;

/// One judgement, with the played source it names.
#[derive(Clone, Debug)]
pub(super) struct Echo {
    pub(super) m: Match,
    /// The capture id of the loudest played source.
    pub(super) source: Option<String>,
    /// That source is Heimdall's own output.
    pub(super) own: bool,
}
impl Echo {
    pub(super) fn playback(&self) -> bool {
        self.m.verdict == Verdict::Playback
    }
}

#[derive(Default)]
pub(super) struct Echoes {
    judged: VecDeque<((String, u64, u64), Option<Echo>)>,
}

impl AudioRing {
    /// Exactly `(end - start) / 62.5 µs` samples, silence where the ring holds none.
    pub(super) fn padded(&self, start: u64, end: u64) -> Vec<f32> {
        let n = (end.saturating_sub(start) / SAMPLE_NS) as usize;
        let mut out = vec![0f32; n];
        let off = (start as i128 - self.start as i128).div_euclid(SAMPLE_NS as i128);
        let (lo, from) = ((-off).max(0) as usize, off.max(0) as usize);
        if lo < n && from < self.samples.len() {
            for (o, v) in out[lo..].iter_mut().zip(self.samples.iter().skip(from)) {
                *o = v.clamp(-1., 1.);
            }
        }
        out
    }
}

impl Pipeline {
    /// Sources that carry the Mac's output: recorded apps' taps and Heimdall's own.
    fn played_source(&self, id: &str) -> bool {
        self.sources.get(id).is_some_and(|i| matches!(i.kind, capture::SourceKind::Process { .. }))
    }
    /// What the microphone `source` heard over [from, to] (host clock), against everything the Mac played, with up to
    /// `context` before it. `None`: not a Mac microphone, or no audio for it.
    pub(super) fn playback_echo(&self, source: &str, from: u64, to: u64, context: u64) -> Option<Echo> {
        if self.phone_source(source) || !self.user_source(source) {
            return None;
        }
        let ring = self.audio.get(source)?;
        // The apps' taps keep 30 s (mod.rs `RING_SAMPLES`); the microphones his print judges keep more
        // (`VOICE_RING_SAMPLES`): compared over their last 30 s only, never against a tap's missing (silent) head.
        let floor = ring.start.max(ring.end().saturating_sub(RING_SAMPLES as u64 * SAMPLE_NS));
        let to = to.min(ring.end());
        let from = from.max(floor);
        if to <= from {
            return None;
        }
        let ctx = from.saturating_sub(context).max(floor);
        let mic = ring.padded(ctx, to);
        let pre = playback_match::PRE_SAMPLES as u64 * SAMPLE_NS;
        let ids: Vec<&String> = self.audio.keys().filter(|id| self.played_source(id)).collect();
        let played: Vec<Vec<f32>> = ids
            .iter()
            .map(|id| {
                let mut p = self.audio[*id].padded(ctx.saturating_sub(pre), to);
                // Before the clock's start (tests), the missing head is silence.
                let want = playback_match::PRE_SAMPLES + mic.len();
                if p.len() < want {
                    let mut head = vec![0f32; want - p.len()];
                    head.extend(p);
                    p = head;
                }
                p
            })
            .collect();
        let refs: Vec<&[f32]> = played.iter().map(|p| p.as_slice()).collect();
        let m = playback_match::judge_from(&mic, &refs, ((from - ctx) / SAMPLE_NS) as usize);
        let source_id = m.source.map(|i| ids[i].clone());
        let own = source_id.as_deref().is_some_and(|s| self.own_audio(s));
        Some(Echo { m, source: source_id, own })
    }
    /// The words `words` of a line on microphone `source`: judged once per stretch, recorded as `mic_echo`.
    pub(super) fn line_echo(&mut self, source: &str, utterance: &str, words: &[Word]) -> Option<Echo> {
        let (first, last) = (words.first()?, words.last()?);
        let (from, to) = (first.start_ns.saturating_sub(PAD_NS), last.end_ns.saturating_add(PAD_NS));
        let key = (source.to_owned(), from, to);
        if let Some((_, e)) = self.mic_voices.echoes.judged.iter().find(|(k, _)| *k == key) {
            return e.clone();
        }
        let echo = self.playback_echo(source, from, to, CONTEXT_NS);
        if let Some(e) = echo.as_ref().filter(|e| e.m.verdict != Verdict::NoReference) {
            let app = e.source.as_deref().and_then(|s| self.sources.get(s)).map(display_name);
            let _ = self.index.evidence.event("mic_echo", source, &[utterance.to_owned()], to, serde_json::json!({
                "schema":1,"verdict":e.m.verdict,"correlation":e.m.correlation,"lag_ms":e.m.lag_ms,"voiced":e.m.voiced,
                "explained":e.m.explained,"near_ms":e.m.near_ms,"certain":e.m.certain(),"source":e.source,"app":app,"own":e.own,
                "start_ns":from,"end_ns":to}));
            if e.playback() {
                eprintln!("echo: the microphone heard {} through the speakers ({:.2}, {} ms late)", if e.own { "Heimdall's own output".to_owned() } else { app.unwrap_or_else(|| "an app".into()) }, e.m.correlation, e.m.lag_ms);
            }
        }
        self.mic_voices.echoes.judged.push_back((key, echo.clone()));
        while self.mic_voices.echoes.judged.len() > KEPT {
            self.mic_voices.echoes.judged.pop_front();
        }
        echo
    }
    /// The line is the Mac's playback by its sound (module docs): `voice` is the print's verdict, overruled only by a
    /// certain match.
    pub(super) fn line_is_playback(&mut self, source: &str, utterance: &str, words: &[Word], voice: Option<heimdall_voice::MicVoice>) -> Option<Echo> {
        let e = self.line_echo(source, utterance, words)?;
        (e.playback() && (voice != Some(heimdall_voice::MicVoice::Owner) || e.m.certain())).then_some(e)
    }
}
