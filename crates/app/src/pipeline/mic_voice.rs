//! Who speaks on Toby's microphone (Toby, 30 Oct 03:10-03:13, after Heimdall's own reply came back through the
//! speakers labelled as him and woke the agent): "the mic should label speech as Toby only when it actually matches my
//! voice signature, not everything from the Shure mic", and Heimdall's own voice "shouldn't be sent to you".
//!
//! - Each utterance on his microphone is embedded whole (at most six seconds) by the same
//!   encoder the barge-in uses, asked at its speech end so the answer is usually there when the final arrives; the
//!   final waits at most `WAIT` for it.
//! - The scores against his voice print (`UserVoice`) and Heimdall's own voices give the verdict
//!   (`heimdall_voice::mic_verdict`): `Toby`, `Heimdall` (archived as Heimdall's, never the decider's or the agent's),
//!   or `Unknown` (labelled "Unknown", context only: it never wakes, steers, sends early or grants `listen_to`).
//!   `Unknown` needs a safe call: a reliable utterance (1.5 s of speech, at speaking level) clearly unlike his print,
//!   or any line not his while Heimdall was audible through speakers. Short clips need a stronger match at speaking level.
//! - A long utterance is judged on the six seconds holding most of its words, not its centre (a pause).
//! - When the echo guard kept some words of an utterance over Heimdall's echo, only those words' audio is judged, so
//!   his voice over the echo is still his; not confidently his while Heimdall spoke is Unknown (never a wake).
//! - The primary microphone is judged (his print and the thresholds were measured on it), and the phone's live
//!   microphone on its own audio (night 1130, below).
//! - Every verdict is a `mic_voice` evidence record; the text echo guard applies either way.
//!
//! **Only his identified voice has authority** (night 1130; Toby, 29 Nov 08:17: "the interruptions from me can only
//! happen when you identify my voice as mine… It should only go to the decider when it identifies that this is Toby's
//! voice, or a voice of someone who I'm supposed to listen to… Anything else doesn't interrupt you and doesn't stop
//! you"; bug notes 2026-11-29T08-17-16 and 2026-11-29T00-19-22). Once his voice print exists, a line is his
//! (`toby_line`) only when the print verified it: on the Mac's primary microphone, on the phone's own audio, or on the
//! Mac's copy of a phone line (pipeline/phone_wins.rs). No verdict (`Unverified`: the encoder down, too little audio, a
//! secondary microphone that is never judged) is not his: the line stays in the transcript and the decider's context,
//! but never wakes, sends early, answers a card, grants `listen_to` or stops speech. A listened guest keeps their own
//! standing (`like_toby`). Before any print of his exists (a fresh install) nothing can be verified, so his microphone
//! stays his as before (`voice_identity_on`). A check that answered late is asked again at the final, not settled as
//! unverified (`late`).
//!
//! **Yes until the voice is identified** (pub1204; Toby, 4 Dec 10:35: "brand new user, first of all it should be yes
//! until your voice is identified"). A print has authority only once it has verified one of the user's lines
//! (`UserVoice::identified`). Until then no line is called someone else's on its say-so (an `Unknown` verdict stays
//! `Unverified`, reason `unidentified`) and every voice on the microphone keeps the rule from before any print. On 3 Dec
//! Foster's print from Setup never matched his voice on his EarPods: his long lines were called Unknown, his short ones
//! had no verdict, and none of them, "Hey Kuzya" included, could wake his assistant. His first verified line identifies
//! him (`Pipeline::user_voice_verified`); supported wakes on a microphone the print does not fit build that
//! microphone's set meanwhile (`UserVoice::start_device`).
//!
//! **Two voices in one final** (bug 14 Dec: two people share his primary microphone; four 10-20 s finals were scored
//! as his from one six-second clip, though their speech had internal pauses of 1-3 s). On his identified Mac primary
//! microphone and his paired iPhone's live one alike, a line the whole-line check calls his is split at pauses of
//! `SPAN_GAP_NS` or longer into speech spans (`speech_spans`), and every span with `SPAN_CHECKED_NS` of speech is checked
//! on its own audio, including spans outside the judged six seconds; one his-voice match never grants the whole line
//! (`spans_verdict`). **Quick turns** (Toby, 14 Dec: a change of voice 160 ms after his must not inherit his verdict): a
//! continuous span with `PART_NS` of speech in each half is checked as its head and its tail, each on its own audio at
//! the span's edges (`span_halves`), the span his only when both are; no word is given to either voice. Only a span or
//! half confirmed as someone else's makes the line `Unknown` (`mixed`). Every doubt makes it `Unverified` (no authority,
//! no wake; shown the same, and his own hands can still send it): a checked span or half not clearly his
//! (`span_unclear`); on a line the microphone holds whole (`complete`), any separated fragment under `SPAN_CHECKED_NS`,
//! which is too short to check (a guest's "yeah" between his sentences, or a line of short replies only: `fragment`);
//! spans past the `SPANS_MAX` longest (`span_over`), and a span long enough to halve whose halves did not fit them
//! (`split` "budget": never his on a whole check, `span_over`, while someone else's or a doubt found there still
//! counts). These are remembered. A check that got no answer (encoder busy, down or cold, its estimate, or past the
//! line's wait: `WAIT` for the whole-line check, `PARTS_WAIT` more for its parts on a line held whole) leaves it `Unverified` (`span_unchecked`) and is not remembered, so the next check asks again; why each part got no
//! answer is in its record (`unanswered`: estimate, cold, timeout, busy, unavailable, error, too_short). At most
//! `SPANS_MAX` checks besides the whole-line one: spans first, then halves, longest span first. They are the encoder's
//! optional parts (review 14 Dec: on the queue the whole-line checks used, a line's parts took the room of the other
//! microphone's whole-line check and ran long after the line had stopped waiting): their own queue, taken only after
//! every whole-line check of either microphone, and never started once they could not be answered within the line's
//! wait (`span_scores`). **The same audio is never asked twice** (live 14 Dec 23:44-23:50: the encoder took 255-400 ms a
//! clip, so a long line's whole-line check, head and tail never fitted in 700 ms; an early send's check and its final
//! each asked the whole-line check and head again, and the tail never ran): a part with the whole-line check's very
//! instants takes its answer (`reused` "line"), and a check left incomplete keeps the answers it had for the same
//! line's next check, which asks only what is missing (`reused` "kept"; `keep_for_next_check`). Both only on a line the
//! microphone holds whole (`complete`), and only answers of exactly the audio judged now (never one asked at speech end,
//! which may be `PREFETCH_SLACK_NS` off); nothing is asked in the background or after the line's checks. Kept answers
//! are for that utterance only, given up once it is settled or another line on the microphone is judged; every span is
//! still judged on the next check by the same rules. A whole-line check the encoder could not take (busy, failed, down)
//! is not remembered either: the next check asks again. None of these keep an embedding or are codable (no room guest is named from
//! mixed audio). The verdict cache is keyed on every word's times, the echo guard's mask and `complete`, so a line whose
//! words or pauses moved is judged again.
//! **Fail closed on speech the microphone no longer holds** (15 Dec: a 69.2 s line's first 20 words, 0.98-10.3 s, had
//! left the primary microphone's 60 s ring at its final; its record said "held whole", which meant only the chosen six
//! seconds, and its first span was judged from 10.32 s on, so a guest in those 20 words could never count). The
//! microphones his print judges keep 90 s (mod.rs `VOICE_RING_SAMPLES`); a line his whole-line check calls his but any
//! of whose judged words (the echo guard's kept ones, all of them, before the stretch is chosen) the microphone no
//! longer holds whole is `Unverified` (`unheld`, and `unheld_words` in its record): no authority, nothing more asked,
//! remembered. A line held whole gets up to `SPANS_MAX` (six) checks besides the whole-line one, enough for two long
//! spans halved and two short ones; up to `SHORT_PARTS` fresh ones wait 1.4 s from the line's start as before, more
//! wait by their work (`parts_wait`: 500 ms a clip, at most 3.6 s), only on a line they could still verify (none past
//! the cap, no fragment), and that longer wait ends as soon as any part is refused or unanswered (`span_scores`), the
//! encoder told too, so it starts none the line no longer waits for. Not more than six (15 Dec): ten would hold the
//! pipeline's thread up to 5.6 s a final, and the 73 s line that needed them had a 0.875 s span no check can call his
//! (under `MIC_RELIABLE_NS`: the 15% of guests' lines his print calls his are mostly short ones, heimdall_voice.rs),
//! so it stays unverified however many spans are checked; its own audio alone is judged, never the voice around it.
//! Limits: a line with any judged word older than 90 s (the 91 s line of 18:05) is never his on an identified print,
//! where before its held part could verify it; a fresh install (no identified print) still judges what it holds; a
//! span longer than six seconds is judged on its most spoken six, and a halved one longer than twelve on its first and
//! last six, its middle only by the whole-line check; a continuous span under twice `PART_NS` of speech (a 5 s line with
//! a quick turn in it) is judged only by the whole-line check, since shorter halves of his own voice miss his print too
//! often; a half that holds both voices is judged on the mix (a turn far from the middle leaves the other voice the
//! smaller part of its half), so it may come out his; a send made early, on his verified words before the other voice
//! began, has already gone when the final finds the line mixed; a line whose checks need more than their wait (the
//! encoder slower than about 450 ms a clip on a line of up to three parts, 500 ms on one of more, or busy with the other
//! microphone) is still unverified on a final no other check of it follows; a line held whole with parts waits up to
//! 0.7 s longer than before, and one with six fresh parts up to 2.9 s longer, the pipeline's thread with it. Fresh
//! installs (no identified print) and short single-span lines are judged exactly as before.
//! **Rolling checks** (Toby, 15 Dec 00:53: long speech of two to five minutes must be verified as it goes; live 00:51:35:
//! a 154.24 s line of 412 words, 257 of them older than 60 s and 172 older than 90 s at its final, with spans of 29.0,
//! 45.5, 0.945, 10.0, 4.1, 12.8, 1.4 and 1.8 s of speech, stayed unverified on its fragment and its cap). While a line
//! is still being spoken, each time the recognizer commits words (its 13 s window rolls, `TranscriptSegment`), the
//! pieces of it no later word can change (`stable_pieces`) are checked on their own audio while the microphone still
//! holds it: every span cut into pieces of at most six seconds (`span_pieces`, a short last piece shared out with the one
//! before it), so every word is in exactly one piece and every piece is judged whole. Only each answer is kept (its
//! embedding, level and whether Heimdall was audible), never audio; at most `ROLL_INFLIGHT` per microphone are on the
//! encoder at once, on its lowest queue (behind every finished line's check, heimdall_voice.rs `ROLLING`), each started
//! only within `ROLL_BY`; answers are collected as audio arrives (`mic_voice_roll_poll`), never waited for; a piece the
//! encoder did not answer is asked again while its audio is held, never at once: after a backoff that doubles from
//! `ROLL_BACKOFF` (`ROLL_COLD` after a cold helper's skip) to `ROLL_BACKOFF_MAX`, at most `ROLL_TRIES` times for a failed answer and `ROLL_SKIPS` times for one
//! the encoder dropped unstarted (its helper cold, or its own estimate), so a cold helper never spends a piece's tries
//! before it is up: the first cold answer warms it at once and its piece waits `ROLL_COLD` first. Rounds for want of
//! room or for a retry start at most every `ROLL_ROUND`; at most `ROLL_PIECES` pieces an utterance. Review 15 Dec: a
//! cold helper's skips came back within milliseconds, each asked again at once, and all three tries were gone before
//! the helper was ever warmed.
//! A line whose capture rolled is judged piece by piece at its checks (`mic_voice_pieces`), past the 90 s ring and with
//! no cap on what its capture heard: each piece by its capture's answer for its very instants, one still on the encoder
//! waited for within the line's wait, or, held, asked now (at most `SPANS_MAX`); speech no check heard that the
//! microphone no longer holds is `unheld`, never his. Exact coverage: his only when every piece is his on its own audio;
//! someone else's piece makes it `Unknown` (`mixed`), every doubt `Unverified`. Its pieces are judged whatever its
//! whole-line check says short of another voice (review 15 Dec, `rolled_doubt`): late, failed, busy or unclear, the
//! line's speech no check heard is a span doubt, so an early send's verification of its first minutes never outlives
//! it; every piece his leaves the plain doubt. A piece under `MIC_SHORT_NS` of
//! speech is checked on its own audio too and is his only at the barge-in's short-window bar
//! (`piece_voice`); one too short to embed stays a `fragment`; no piece takes its neighbours' verdict. Over the echo,
//! the pieces keep the boundaries its capture asked on (cut from every word, the left-out ones included), and only
//! then are the left-out words taken out of each: a piece that held one is judged on its kept words' audio only and
//! never takes its capture's answer (of all its audio, the echo with it), a piece of echo only is not judged, and every
//! other piece keeps its capture's answer. An answer serves a piece only for its very words, the very instants judged
//! and the same words left out; audio the microphone no longer holds in full is never asked (review 15 Dec: cut again
//! after the echo guard took out a piece's first word, every later piece of its span moved by a word, so none matched
//! what its capture heard, and the ones past the 90 s ring were unheld). A new utterance, its final, a gap or a closed source gives everything up (the encoder never
//! starts what is still queued); nothing is asked for another utterance or kept past it. Nothing here wakes or sends:
//! the early send's check and the final read the same answers, once each. Lines that never rolled (shorter than one
//! window roll, or a fresh install) are judged exactly as before. Limits: a piece holding both voices is judged on the
//! mix (a quick turn inside six seconds); a piece the echo guard cut at the final whose audio is gone is unheld; a
//! capture so busy that no rolling check ran before its audio left the ring leaves the line unverified.
//! Persona mode still hears his unverified lines (`his_mic_line`, utterances.rs `persona_line`): measured 30 Nov, a
//! quarter of his own primary-microphone lines get no verdict, too many to drop from a conversation.
use super::heimdall_voice::{self, MicVoice, Miss, Scores};
use super::*;
use speakers::embedding::Embedding;
use std::time::Duration;

/// How long a final waits for its utterance's voice before it goes on unverified: the whole-line check, and its span
/// checks with them (`mic_voice_spans`), which may take `PARTS_WAIT` more.
const WAIT: Duration = Duration::from_millis(700);
/// How much longer than `WAIT` a line's span and half checks may take, counted from the same start, on a line the
/// microphone holds whole: at most 1.4 s for the line in all, and only while a check is still unanswered. Live 14 Dec
/// 23:44-23:50: the encoder took 255-400 ms a clip, so a long line's whole-line check, head and tail (765-1,200 ms)
/// never fitted in 700 ms, and every such final went unverified (`span_unchecked`) with its tail never started. A line
/// that asks more than `SHORT_PARTS` fresh checks waits by its work instead (`parts_wait`).
const PARTS_WAIT: Duration = Duration::from_millis(700);
/// Fresh span and half checks a line may ask within `WAIT` + `PARTS_WAIT` (every line that needs no more is timed
/// exactly as before).
const SHORT_PARTS: usize = 3;
/// The encoder's time a clip as measured live (400-500 ms, 15 Dec), for a line with more than `SHORT_PARTS` fresh
/// checks: its whole-line clip and each part, one after another.
const PART_CLIP: Duration = Duration::from_millis(500);
/// The longest a line's checks may take in all, from its start: the whole-line clip and `SPANS_MAX` parts at
/// `PART_CLIP`, and 100 ms.
const PARTS_WAIT_MAX: Duration = Duration::from_millis(3_600);
/// Answers kept for lines' next checks: a line's whole-line one and its `SPANS_MAX` parts, on two microphones.
const ANSWERS_KEPT: usize = 2 * (SPANS_MAX + 1);
/// Around each kept word over the echo, so its edges are in the clip.
const KEPT_PAD_NS: u64 = 50_000_000;
/// How far the judged stretch may reach past the prefetched clip and still use its answer.
const PREFETCH_SLACK_NS: u64 = 400_000_000;
/// The encoder reads six seconds at most.
const WINDOW_NS: u64 = 6_000_000_000;
/// A pause this long or longer between two words starts another speech span (the four mixed finals of 14 Dec had
/// pauses of 1.05-3.34 s between voices).
const SPAN_GAP_NS: u64 = 900_000_000;
/// A span with this much word time is checked on its own (matching `MIC_MIN_SAMPLES` and rolling pieces); a shorter
/// one cannot be embedded on its own and stays a fragment.
const SPAN_CHECKED_NS: u64 = heimdall_voice::MIC_MIN_SAMPLES as u64 * 62_500;
/// At most this many checks are asked per line besides the whole-line one, spans and halves together (the encoder holds
/// two lines' worth, heimdall_voice.rs `PARTS`); a span that needs one past them is never his. Six (15 Dec): a 69 s
/// line of two long spans, each with a short one after it, needs both long spans halved and both short ones checked;
/// with three, both long spans stayed unsplit (`split` "budget") and the line could never be his.
pub(super) const SPANS_MAX: usize = 6;
/// A continuous span (no pause of `SPAN_GAP_NS`) with this much speech in each half is also checked half by half, its
/// head and its tail on their own audio, so a quick turn between two voices (160 ms) is not one voice. Not shorter: his
/// own lines up to 3 s miss his print a fifth of the time (heimdall_voice.rs `MIC_RELIABLE_NS`, measured 30 Oct), and
/// every half that misses would cost him his own line.
const PART_NS: u64 = 3_000_000_000;
/// Verdicts and line voices kept (the early send and the final read the same verdict; the decider reads it later).
const KEPT: usize = 256;
/// How far a word that starts in the microphone's audio may end past its newest instant and still count as held: the
/// recognizer is fed only after the ring (sources.rs), so its word ends can pass the ring's end by its frame rounding
/// at most. Such a word is still checked, on the audio held of it; one that starts at or past the ring's end is not
/// held (`held_word`).
const END_SLACK_NS: u64 = 100_000_000;
/// ---- Rolling (module docs, "Rolling checks"): pieces of a line asked while it is still being spoken. ----
/// Rolling checks on the encoder at once, per microphone (heimdall_voice.rs `ROLLING` holds two microphones' worth).
pub(super) const ROLL_INFLIGHT: usize = 2;
/// Bound retained rolling results separately from encoder concurrency.
/// Past them a piece is never asked during capture, and its speech, once the microphone no longer holds it, is
/// `unheld` at the final.
// Dec 16 reached 172 pieces before the final. Keep more answers, not
// more concurrent encoder work or a longer final deadline.
pub(super) const ROLL_PIECES: usize = 384;
/// A rolling check not started by then is not started at all (the encoder's own estimate), and is asked again while
/// its audio is still held.
const ROLL_BY: Duration = Duration::from_secs(20);
/// How many times a piece's check may fail (an error, or no encoder) during capture before it is asked no more.
pub(super) const ROLL_TRIES: u8 = 3;
/// How many times the encoder may drop a piece's check unstarted (`Miss::Cold`, `Miss::Estimate`) during capture before
/// it is asked no more: the encoder did no work on it, so these never spend its `ROLL_TRIES`.
pub(super) const ROLL_SKIPS: u8 = 4;
/// A piece is asked again no sooner than this after its first miss, then twice as long after each further one...
const ROLL_BACKOFF: Duration = Duration::from_millis(250);
/// ...but never longer than this: with the caps below a piece is asked at most seven times.
const ROLL_BACKOFF_MAX: Duration = Duration::from_secs(4);
/// After a cold helper's skip a piece waits this long instead, doubling the same way (1, 2, 4 s: asked at most four
/// times over seven seconds), the helper warmed at once meanwhile.
const ROLL_COLD: Duration = Duration::from_secs(1);
/// A round of rolling checks starts at most this often for want of room on the encoder (`Rolling::more`) or for a
/// piece's retry (`RollPiece::retry_at`); an answer that frees a place starts one at once.
const ROLL_ROUND: Duration = Duration::from_millis(100);

/// When a rolling check that missed (`miss`) is asked again, from its miss: None, never (audio too short to embed, or
/// its caps spent). `skips` and `tries` count its misses so far, this one included.
pub(super) fn roll_retry_after(miss: Miss, skips: u8, tries: u8) -> Option<Duration> {
    let unstarted = matches!(miss, Miss::Cold | Miss::Estimate);
    let room = if unstarted { skips < ROLL_SKIPS } else { tries < ROLL_TRIES };
    if miss == Miss::TooShort || !room {
        return None;
    }
    let base = if miss == Miss::Cold { ROLL_COLD } else { ROLL_BACKOFF };
    Some(base.saturating_mul(1u32 << u32::from((skips + tries).saturating_sub(1)).min(6)).min(ROLL_BACKOFF_MAX))
}

/// The audio of `ranges` as the microphone holds it, all of it or none: None when any part has left its ring or not yet
/// come (beyond the `END_SLACK_NS` a held word may reach past its end), since `AudioRing::clip` would give only what is
/// left of it, other audio than the instants judged.
fn held_clip(ring: &AudioRing, ranges: &[(u64, u64)]) -> Option<Vec<f32>> {
    let mut out = vec![];
    for &(lo, hi) in ranges {
        if lo < ring.start || hi > ring.end().saturating_add(END_SLACK_NS) || lo >= hi {
            return None;
        }
        out.extend(ring.clip(lo, hi).ok()?);
    }
    (!out.is_empty()).then_some(out)
}

/// Whether the microphone's audio `ring` (its first and end instants) holds the word: all of it, or all but the last
/// `END_SLACK_NS` of one that starts before the ring's end. Never a word any of whose start has left the ring.
pub(super) fn held_word(w: &Word, (lo, hi): (u64, u64)) -> bool {
    w.start_ns >= lo && w.start_ns < hi && w.end_ns <= hi.saturating_add(END_SLACK_NS)
}

/// Whose line an admitted turn is, for the decider's gate (send_worker.rs) and the wake triggers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Line {
    /// His microphone, with his voice (or no verdict).
    Owner,
    /// His microphone, another voice.
    Unknown,
    /// A guest Toby listens to (listen_to.rs): a call guest, or a person in the room on his microphone (room_voice.rs):
    /// counts like his line for waking, never as his own words (`toby_line`).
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
    /// The latest start of the speech this check was given (the echo guard's kept words, held or not): a final whose
    /// speech goes on past what an earlier check verified his (`MicVoices::toby_reach`) holds speech no check heard as
    /// his (mic_label.rs `final_doubts_early_verdict`).
    pub(super) last_start: u64,
    // Display evidence only. Keep times, never stale ASR text from an early check.
    display: DisplayWords,
}
#[derive(Clone, Debug, Default)]
struct DisplayWords(std::collections::BTreeMap<(u64, u64), &'static str>);

impl DisplayWords {
    fn checked(&mut self, words: &[Word], ranges: &[(u64, u64)], voice: SpanVoice) {
        let label = match voice {
            SpanVoice::His => "User",
            SpanVoice::Other => "Unknown",
            _ => super::mic_label::UNVERIFIED,
        };
        for w in words {
            let covered = w.start_ns < w.end_ns && ranges.iter().any(|&(a, b)| a <= w.start_ns && w.end_ns <= b);
            self.0.entry((w.start_ns, w.end_ns))
                .and_modify(|v| *v = super::mic_label::UNVERIFIED)
                .or_insert(if covered { label } else { super::mic_label::UNVERIFIED });
        }
    }
}

impl Heard {
    pub(super) fn display_runs(&self, words: &[Word]) -> Option<Vec<super::speech_split::Run>> {
        if self.display.0.is_empty() || !matches!(self.voice, MicVoice::Unknown | MicVoice::Unverified) {
            return None;
        }
        let mut runs: Vec<super::speech_split::Run> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        // A duplicated final timestamp invalidates both occurrences, not
        // independently verified pieces elsewhere in a long monologue.
        let duplicates: std::collections::HashSet<_> = words.iter()
            .map(|w| (w.start_ns, w.end_ns)).filter(|key| !seen.insert(*key)).collect();
        for word in words {
            let key = (word.start_ns, word.end_ns);
            let label = self.display.0.get(&key).filter(|_| !duplicates.contains(&key))
                .copied().unwrap_or(super::mic_label::UNVERIFIED);
            if let Some(last) = runs.last_mut().filter(|r| r.speaker == label) {
                last.words.push(word.clone());
            } else {
                runs.push(super::speech_split::Run { speaker: label.into(), track: None, words: vec![word.clone()] });
            }
        }
        (runs.len() > 1).then_some(runs)
    }
}

impl Heard {
    fn unverified(reason: &'static str) -> Self {
        Self { voice: MicVoice::Unverified, scores: None, reason, embedding: None, codable: false, display: Default::default(), last_start: 0 }
    }
}

/// The audio a check was given: its microphone, its utterance's start, and the instants it holds.
type Clip = (String, u64, Vec<(u64, u64)>);
/// An answer an incomplete check had, for its line's next check (`keep_for_next_check`): the clip's voice (live) and
/// its scores (the tests' stand-in has no voice).
pub(super) type Kept = (Option<Embedding>, Scores);
/// No scores yet: an answer heard during capture is scored at the line's check, on the device it is judged on.
fn unscored() -> Scores {
    Scores { user: None, heimdall: None, room: None }
}
/// ---- Rolling (module docs): one piece of an utterance asked during its capture, by its exact audio. Only the
/// answer is kept, never the audio: by the line's check the microphone may no longer hold it. ----
pub(super) struct RollPiece {
    /// The instants it was asked on (`piece_ranges`): a check reuses its answer only for these very instants...
    pub(super) ranges: Vec<(u64, u64)>,
    /// ...of these very words (`word_times`: the piece as cut from every word, the echo guard's included)...
    pub(super) words: Vec<(u64, u64)>,
    /// ...with the same of them left out by the echo guard (none during capture).
    pub(super) cut: Vec<(u64, u64)>,
    /// Its audio's level when asked, for its verdict at the line's check (the audio may be gone by then).
    level: f32,
    /// Duration after trimming, retained even after the audio leaves the ring.
    effective_ns: u64,
    /// Heimdall was audible through speakers around it when it was asked.
    audible: bool,
    pub(super) state: RollState,
    /// Its checks that failed (`ROLL_TRIES`), and those the encoder dropped unstarted (`ROLL_SKIPS`).
    pub(super) tries: u8,
    pub(super) skips: u8,
    /// When it is asked again after a miss (`roll_retry_after`); None: not again.
    pub(super) retry_at: Option<std::time::Instant>,
}
/// Where a rolling check stands.
pub(super) enum RollState {
    /// On the encoder (dropping it gives it up).
    Asked(heimdall_voice::Part),
    /// Its answer.
    Heard(Kept),
    /// No answer, and why.
    Missed(Miss),
}
/// A piece's words by their times, for matching an answer to exactly the piece it was asked for.
fn word_times(words: &[Word]) -> Vec<(u64, u64)> {
    words.iter().map(|w| (w.start_ns, w.end_ns)).collect()
}
impl RollPiece {
    fn new(ranges: Vec<(u64, u64)>, words: Vec<(u64, u64)>, cut: Vec<(u64, u64)>, level: f32, effective_ns: u64, audible: bool, state: RollState) -> Self {
        Self { ranges, words, cut, level, effective_ns, audible, state, tries: 0, skips: 0, retry_at: None }
    }
    /// The answer for exactly this audio: the same instants, words and left-out words.
    fn is(&self, ranges: &[(u64, u64)], words: &[(u64, u64)], cut: &[(u64, u64)]) -> bool {
        self.ranges == ranges && self.words == words && self.cut == cut
    }
    /// Its check missed (`miss`) at `now`: counted, and its retry set (`roll_retry_after`).
    fn missed(&mut self, miss: Miss, now: std::time::Instant) {
        if matches!(miss, Miss::Cold | Miss::Estimate) {
            self.skips = self.skips.saturating_add(1);
        } else if miss != Miss::TooShort {
            self.tries = self.tries.saturating_add(1);
        }
        self.state = RollState::Missed(miss);
        self.retry_at = roll_retry_after(miss, self.skips, self.tries).map(|d| now + d);
    }
    /// Due to be asked again now.
    fn due(&self, now: std::time::Instant) -> bool {
        matches!(self.state, RollState::Missed(_)) && self.retry_at.is_some_and(|t| t <= now)
    }
}
/// One utterance's rolling checks on one microphone.
pub(super) struct Rolling {
    /// The utterance's start: another utterance never takes these answers.
    pub(super) start: u64,
    pub(super) pieces: Vec<RollPiece>,
    /// A piece is still waiting for room on the encoder.
    pub(super) more: bool,
    /// No round for want of room or for a retry before then (`ROLL_ROUND`).
    next_round: Option<std::time::Instant>,
}
impl Rolling {
    fn new(start: u64) -> Self {
        Self { start, pieces: vec![], more: false, next_round: None }
    }
    /// Takes every answer the encoder has given (never waits): whether any piece's standing changed, and whether the
    /// encoder dropped one because its helper was cold (it is warmed at once, `mic_voice_roll_poll`).
    fn collect(&mut self, now: std::time::Instant) -> (bool, bool) {
        let (mut changed, mut cold) = (false, false);
        for p in &mut self.pieces {
            let RollState::Asked(part) = &p.state else { continue };
            let Some(answer) = part.try_answer() else { continue };
            match answer {
                Ok(e) => p.state = RollState::Heard((Some(e), unscored())),
                Err(m) => {
                    cold |= m == Miss::Cold;
                    p.missed(m, now);
                }
            }
            changed = true;
        }
        (changed, cold)
    }
    /// A piece that missed waits to be asked again.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn retrying(&self) -> bool {
        self.pieces.iter().any(|p| p.retry_at.is_some() && matches!(p.state, RollState::Missed(_)))
    }
    /// A piece is due to be asked again now.
    fn retry_due(&self, now: std::time::Instant) -> bool {
        self.pieces.iter().any(|p| p.due(now))
    }
    /// Pieces on the encoder now.
    pub(super) fn in_flight(&self) -> usize {
        self.pieces.iter().filter(|p| matches!(p.state, RollState::Asked(_))).count()
    }
}
/// How a span or half check gets its answer (`span_scores`).
enum Ask {
    /// The very audio the whole-line check heard: its answer.
    Line((Scores, Option<Embedding>)),
    /// The line's earlier check heard it.
    Kept(Kept),
    /// Already submitted to the encoder during silence (`SpeculativeWords` span prefetch).
    Pending(heimdall_voice::Part, Vec<f32>),
    /// Asked now.
    Fresh(Vec<f32>),
}
/// A span or half check's answer, or why there is none (`Miss`), and how it was had: "asked", or "line" and "kept"
/// (reused).
struct PartAnswer {
    scores: std::result::Result<Scores, Miss>,
    embedding: Option<Embedding>,
    how: &'static str,
}
impl PartAnswer {
    fn new(scores: std::result::Result<Scores, Miss>, embedding: Option<Embedding>, how: &'static str) -> Self {
        Self { scores, embedding, how }
    }
}

#[derive(Default)]
pub(super) struct MicVoices {
    /// Asked at speech end or speculative silence, per source: the utterance's start, the clip's end and the encoder's answer.
    pub(super) pending: HashMap<String, (u64, u64, crossbeam_channel::Receiver<Result<Embedding>>)>,
    /// Voiced clip start for each pending prefetch (exact word start or trimmed past engine pre-roll silence).
    pub(super) pending_clip_start: HashMap<String, u64>,
    /// Whether the current `pending` prefetch for `source` came from exact word-aligned `SpeculativeWords`.
    pub(super) pending_exact_words: HashMap<String, bool>,
    /// Span/half checks proactively submitted during silence from `SpeculativeWords`, keyed by exact `(source, start, ranges)`.
    pub(super) pending_spans: HashMap<Clip, heimdall_voice::Part>,
    /// Last speculative mid-speech prefetch end per source, so rolling voice ID runs during speech without spamming.
    pub(super) speculative_end: HashMap<String, (u64, u64)>,
    /// Verdicts by (source, utterance start, judged stretch, `line_print`: a line whose words, pauses or echo mask
    /// changed since it was judged, at an early send, is judged again, its new spans with it).
    verdicts: VecDeque<((String, u64, u64, u64, u64), Heard)>,
    /// Admitted lines by observation id.
    lines: VecDeque<(String, Line)>,
    /// Lines his voice print verified as his (a `Toby` verdict on the primary microphone, not playback), by id: the only
    /// microphone lines a persona hears (persona/mod.rs).
    verified: VecDeque<String>,
    /// ---- Unheard speech (bug note 2026-12-14T19-46-59: two people on one microphone) ----
    /// By utterance id, the latest word end a `Toby` verdict of it covered (an early send's check, on the words said by
    /// then): its final's speech that starts at or after it was never heard as his by that check.
    toby_reach: VecDeque<(String, u64)>,
    // Exact checked embeddings only. A revised final replaces the early
    // candidate even when its verdict is missing or mixed.
    adaptation: VecDeque<(String, String, MicVoice, Embedding)>,
    /// The apps' recent words (pipeline/playback.rs).
    pub(super) playback: super::playback::Playback,
    /// The microphone's stretches judged against the Mac's output (pipeline/playback_echo.rs).
    pub(super) echoes: super::playback_echo::Echoes,
    /// Voice questions put to the agent, by call source: when (pipeline/speaker_tracks.rs `voice_question`).
    pub(super) asked: HashMap<String, u64>,
    /// Lines that already revoked the indexing sleep, by id (`revoke_indexing_sleep_once`): once per line.
    revoked_lines: VecDeque<String>,
    /// ---- night1130 voice-identity: the encoder's answer that came after `WAIT` (`mic_voice_scores`), kept so the
    /// final asks it again instead of settling the line unverified. ----
    #[cfg_attr(test, allow(dead_code))]
    late: Option<crossbeam_channel::Receiver<Result<Embedding>>>,
    /// ---- Recovery (`keep_for_next_check`): what an incomplete check heard, by its audio, for the same line's next
    /// check; only the line being judged on each microphone. ----
    pub(super) answers: VecDeque<(Clip, Kept)>,
    /// ---- Rolling (module docs): each judged microphone's open utterance's rolling checks. ----
    pub(super) rolling: HashMap<String, Rolling>,
    /// Tests only: what each check was handed (mic_voice_tests.rs).
    #[cfg(test)]
    pub(super) probe: Probe,
}

/// Tests only: the evidence of what a check was handed, and the live path's audio and timing failures on demand.
#[cfg(test)]
#[derive(Default)]
pub(super) struct Probe {
    /// Each check's judged clip and whether an answer asked earlier (at speech end, or late) was offered to it.
    pub(super) asked: Vec<(Option<Vec<f32>>, bool)>,
    /// The live path's audio checks: no clip is `no_audio`, a clip under `MIC_MIN_SAMPLES` is `too_short`.
    pub(super) audio_checked: bool,
    /// Checks still to come whose answer arrives after `WAIT` (`late`).
    pub(super) late: usize,
    /// Each span or half check's clip, in the order asked (`mic_voice_spans`).
    pub(super) spans: Vec<Vec<f32>>,
    /// The rig counts as the live pipeline for the indexing sleep (`live_for_indexing_sleep`).
    #[cfg_attr(feature = "public", allow(dead_code))]
    pub(super) live: bool,
    /// The data folder of each indexing-sleep revoke, in order.
    #[cfg_attr(feature = "public", allow(dead_code))]
    pub(super) revoked: Vec<std::path::PathBuf>,
}

/// The stretch of `words` to judge: all of them, or the six seconds holding the most of their time (a long line's
/// centre can be a pause: a 96-second wake on 30 Oct scored 0.04 against his print on its centre).
pub(super) fn spoken_window(words: &[Word]) -> Option<(u64, u64)> {
    let (first, last) = (words.first()?, words.last()?);
    if last.end_ns.saturating_sub(first.start_ns) <= WINDOW_NS {
        return Some((first.start_ns, last.end_ns));
    }
    let covered = |from: u64| -> u64 { words.iter().map(|w| w.end_ns.min(from + WINDOW_NS).saturating_sub(w.start_ns.max(from))).sum() };
    let from = words.iter().map(|w| w.start_ns).max_by_key(|f| (covered(*f), std::cmp::Reverse(*f)))?;
    // Never past its last word: the audio after the line (the next voice, Heimdall's reply) is not this line's.
    Some((from, (from + WINDOW_NS).min(last.end_ns)))
}

/// Word time of `words` within `from..to`.
fn voiced_in(words: &[Word], from: u64, to: u64) -> u64 {
    words.iter().map(|w| w.end_ns.min(to).saturating_sub(w.start_ns.max(from))).sum()
}

/// A line's speech spans: runs of its words (in time order) with no pause of `SPAN_GAP_NS` or longer between them.
pub(super) fn speech_spans(words: &[Word]) -> Vec<Vec<Word>> {
    let mut spans: Vec<Vec<Word>> = vec![];
    let mut reach = 0u64;
    for w in words {
        match spans.last_mut() {
            Some(s) if w.start_ns < reach.saturating_add(SPAN_GAP_NS) => s.push(w.clone()),
            _ => spans.push(vec![w.clone()]),
        }
        reach = if spans.last().unwrap().len() == 1 { w.end_ns } else { reach.max(w.end_ns) };
    }
    spans
}

/// Keep the hard pause rule for fragments. Within a continuous span,
/// split at conversational pauses only once there is independently
/// scoreable speech on both sides. Earliest eligible cut wins so appending
/// committed words cannot move an already checked boundary.
fn turn_spans(words: &[Word]) -> Vec<Vec<Word>> {
    let mut turns = Vec::new();
    for span in speech_spans(words) {
        let mut remaining = voiced_in(&span, 0, u64::MAX);
        let (mut begin, mut spoken, mut reach) = (0, 0u64, 0u64);
        for (i, w) in span.iter().enumerate() {
            if w.start_ns.saturating_sub(reach) >= 350_000_000
                && spoken >= heimdall_voice::MIC_RELIABLE_NS
                && remaining >= heimdall_voice::MIC_RELIABLE_NS {
                turns.push(span[begin..i].to_vec());
                begin = i;
                spoken = 0;
            }
            let duration = w.end_ns.saturating_sub(w.start_ns);
            spoken += duration;
            remaining -= duration;
            reach = reach.max(w.end_ns);
        }
        turns.push(span[begin..].to_vec());
    }
    turns
}

/// A continuous span's two halves by word time, when each holds `PART_NS` of speech: its first words (the head) and
/// its last (the tail), each with the stretch it is judged on, anchored at the span's edge (at most six seconds from its
/// first word, or up to its last), so a voice that takes over near either end is in its own half's audio. The halves
/// never share an instant. No word is given to anyone: a half is judged whole.
pub(super) fn span_halves(span: &[Word]) -> Option<[(Vec<Word>, (u64, u64)); 2]> {
    let total = voiced_in(span, 0, u64::MAX);
    if total < 2 * PART_NS {
        return None;
    }
    let mut so_far = 0u64;
    let cut = span.iter().position(|w| {
        so_far += w.end_ns.saturating_sub(w.start_ns);
        2 * so_far >= total
    })? + 1;
    let (head, tail) = (span[..cut].to_vec(), span[cut..].to_vec());
    if voiced_in(&head, 0, u64::MAX) < PART_NS || voiced_in(&tail, 0, u64::MAX) < PART_NS {
        return None;
    }
    let (first, last) = (head[0].start_ns, tail.last()?.end_ns);
    let head_to = head.last()?.end_ns.min(first + WINDOW_NS).min(tail[0].start_ns.max(first + 1));
    let tail_from = last.saturating_sub(WINDOW_NS).max(tail[0].start_ns).max(head_to);
    Some([(head, (first, head_to)), (tail, (tail_from, last))])
}

/// Over the echo: the audio of a span's kept words within `from..to`, each padded by `KEPT_PAD_NS` but never into a
/// word the echo guard left out (`left_out`), overlaps merged so no instant is taken twice.
pub(super) fn kept_ranges(span: &[Word], left_out: &[Word], (from, to): (u64, u64)) -> Vec<(u64, u64)> {
    let mut ranges: Vec<(u64, u64)> = span.iter().filter(|w| w.end_ns > from && w.start_ns < to).filter_map(|w| {
        let mut lo = w.start_ns.saturating_sub(KEPT_PAD_NS).max(from);
        let mut hi = (w.end_ns + KEPT_PAD_NS).min(to);
        for x in left_out {
            if x.end_ns <= w.start_ns {
                lo = lo.max(x.end_ns);
            } else if x.start_ns >= w.end_ns {
                hi = hi.min(x.start_ns);
            }
        }
        (lo < hi).then_some((lo, hi))
    }).collect();
    ranges.sort();
    let mut merged: Vec<(u64, u64)> = vec![];
    for (lo, hi) in ranges {
        match merged.last_mut() {
            Some(m) if lo <= m.1 => m.1 = m.1.max(hi),
            _ => merged.push((lo, hi)),
        }
    }
    merged
}

/// One speech span's standing (`spans_verdict`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SpanVoice {
    /// Checked on its own: his voice.
    His,
    /// Checked on its own: Heimdall's or someone else's.
    Other,
    /// Checked on its own and not clearly his.
    Unclear,
    /// Long enough to check, but no answer (`heimdall_voice::Miss`: encoder busy, down or cold, its estimate, past the
    /// line's wait, no audio).
    Unchecked,
    /// Long enough to check, but past the `SPANS_MAX` longest: never checked.
    Over,
    /// Under `SPAN_CHECKED_NS`: never checked (a rolled line's piece: audio too short to embed at all).
    Fragment,
    /// A rolled line's piece the microphone no longer holds and no check answered: never checkable again.
    Unheld,
}

/// The verdict on a line the whole-line check called his, from its spans (word time, standing): None keeps it his.
/// Only a span confirmed as someone else's makes it `Unknown`; every doubt makes it `Unverified`: a span not clearly
/// his, one with no answer, one past the cap, and on a line the microphone holds whole (`complete`) any fragment, too
/// short to check, a line of fragments only included. On a line it holds only part of (the 18:05 rule; since 15 Dec such
/// a line is never his on an identified print and never reaches this), fragments ride
/// with his verified speech while they are less of it.
#[cfg(test)]
pub(super) fn spans_verdict(spans: &[(u64, SpanVoice)], complete: bool) -> Option<(&'static str, MicVoice)> {
    spans_verdict_for(spans, complete, SpanVoice::His)
}

// An Unknown whole clip can also contain the owner's words. Any disagreement or
// doubt must discard its room embedding without changing Unknown to Unverified.
pub(super) fn spans_verdict_for(spans: &[(u64, SpanVoice)], complete: bool, main_voice: SpanVoice) -> Option<(&'static str, MicVoice)> {
    let (opposite, doubt) = if main_voice == SpanVoice::Other {
        (SpanVoice::His, MicVoice::Unknown)
    } else {
        (SpanVoice::Other, MicVoice::Unverified)
    };
    let has = |v: SpanVoice| spans.iter().any(|(_, s)| *s == v);
    let time = |v: SpanVoice| spans.iter().filter(|(_, s)| *s == v).map(|(n, _)| n).sum::<u64>();
    if has(opposite) {
        Some(("mixed", MicVoice::Unknown))
    } else if has(SpanVoice::Unclear) {
        Some(("span_unclear", doubt))
    } else if has(SpanVoice::Unchecked) {
        Some(("span_unchecked", doubt))
    } else if has(SpanVoice::Unheld) {
        Some(("unheld", doubt))
    } else if has(SpanVoice::Over) {
        Some(("span_over", doubt))
    } else if complete && has(SpanVoice::Fragment) {
        Some(("fragment", doubt))
    } else if has(main_voice) && time(SpanVoice::Fragment) > time(main_voice) {
        Some(("fragments", doubt))
    } else {
        None
    }
}

/// What a verdict was given on: every word's times, which of them the echo guard kept, and whether the microphone held
/// the whole line (`complete`). A line whose interior moved has another print, so it is judged again.
pub(super) fn line_print(all: &[Word], judged: &[Word], complete: bool) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    complete.hash(&mut h);
    for w in all {
        (w.start_ns, w.end_ns, judged.iter().any(|k| k.start_ns == w.start_ns && k.end_ns == w.end_ns)).hash(&mut h);
    }
    h.finish()
}

/// Whether the judged stretch is audio the microphone still holds (bug 14 Dec 18:05).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Held {
    /// The stretch chosen from all its words is held, as before.
    Whole,
    /// Its start was gone, so it was chosen again from the whole words still held.
    Moved,
    /// None of its words is still held whole: no verdict (`audio_lost`), never one from audio around them.
    Lost,
}
impl Held {
    fn name(self) -> &'static str {
        match self { Held::Whole => "whole", Held::Moved => "moved", Held::Lost => "lost" }
    }
}

/// The words to judge and their stretch, within the audio the microphone still holds (`held`: its ring's first and
/// end instants). Bug 14 Dec 18:05: a 91-second Shure line's most spoken six seconds were at 4.5-10.5 s, but the
/// microphone keeps 30 seconds, so at the final it held only from about 64 s: the clip was empty, the line went
/// unverified (`no_audio`) and its Decider send was held as not his. When the stretch starts before the held audio,
/// it is chosen again among this utterance's words that are held whole (the echo guard's exclusions already applied
/// to `judged`), ending at the last of them; with none, the line is `Lost`. A stretch whose start is held is unchanged.
pub(super) fn held_stretch(judged: Vec<Word>, start: u64, end: u64, held: Option<(u64, u64)>) -> (Vec<Word>, (u64, u64), Held) {
    let window = spoken_window(&judged).unwrap_or((start, end));
    let Some((held_from, held_to)) = held.filter(|(from, _)| window.0 < *from) else { return (judged, window, Held::Whole) };
    let kept: Vec<Word> = judged.into_iter().filter(|w| w.start_ns >= held_from && w.end_ns <= held_to).collect();
    match (spoken_window(&kept), kept.last().map(|w| w.end_ns)) {
        (Some((from, to)), Some(last)) => (kept, (from, to.min(last)), Held::Moved),
        _ => (kept, window, Held::Lost),
    }
}

/// How long, from its start, a line held whole waits for its span and half checks when `fresh` of them are asked of
/// the encoder now: up to `SHORT_PARTS`, `WAIT` + `PARTS_WAIT` as before; more, its whole-line clip and each part at
/// `PART_CLIP` one after another and 100 ms, at most `PARTS_WAIT_MAX` (3.6 s for six).
pub(super) fn parts_wait(fresh: usize) -> Duration {
    if fresh <= SHORT_PARTS {
        return WAIT + PARTS_WAIT;
    }
    (PART_CLIP * (fresh as u32 + 1) + Duration::from_millis(100)).clamp(WAIT + PARTS_WAIT, PARTS_WAIT_MAX)
}

/// The audio `words` take: from the earliest start to the furthest end.
fn extent(words: &[Word]) -> (u64, u64) {
    let from = words.iter().map(|w| w.start_ns).min().unwrap_or(0);
    (from, words.iter().map(|w| w.end_ns).max().unwrap_or(from))
}

/// `words` in two by word time, each part with at most six seconds of audio; None when no cut fits.
fn share(words: &[Word]) -> Option<(Vec<Word>, Vec<Word>)> {
    let total = voiced_in(words, 0, u64::MAX);
    let mut so_far = 0u64;
    let cut = words.iter().position(|w| {
        so_far += w.end_ns.saturating_sub(w.start_ns);
        2 * so_far >= total
    })? + 1;
    if cut >= words.len() {
        return None;
    }
    let (a, b) = (words[..cut].to_vec(), words[cut..].to_vec());
    let fits = |p: &[Word]| { let (from, to) = extent(p); to.saturating_sub(from) <= WINDOW_NS };
    (fits(&a) && fits(&b)).then_some((a, b))
}

/// ---- Rolling (module docs) ----
/// A speech span cut into pieces from its first word on: a piece takes words while its audio (first start to furthest
/// end) stays within the encoder's six seconds, so every word is in exactly one piece and every piece is judged whole.
/// Once the span is complete (`closed`: a pause, or the line's end, follows it), a last piece with less than `PART_NS`
/// of speech is shared out again with the one before it by word time, when both then fit six seconds.
pub(super) fn span_pieces(span: &[Word], closed: bool) -> Vec<Vec<Word>> {
    let mut pieces: Vec<Vec<Word>> = vec![];
    let (mut from, mut reach) = (0u64, 0u64);
    for w in span {
        match pieces.last_mut() {
            Some(p) if reach.max(w.end_ns).saturating_sub(from) <= WINDOW_NS => {
                p.push(w.clone());
                reach = reach.max(w.end_ns);
            }
            _ => {
                pieces.push(vec![w.clone()]);
                from = w.start_ns;
                reach = w.end_ns;
            }
        }
    }
    if closed && pieces.len() >= 2 && pieces.last().is_some_and(|p| voiced_in(p, 0, u64::MAX) < PART_NS) {
        let tail = pieces.pop().unwrap_or_default();
        let head = pieces.pop().unwrap_or_default();
        let both: Vec<Word> = head.iter().chain(&tail).cloned().collect();
        match share(&both) {
            Some((a, b)) => pieces.extend([a, b]),
            None => pieces.extend([head, tail]),
        }
    }
    pieces
}

/// A whole line's pieces (`span_pieces`), span by span: every word in exactly one.
pub(super) fn line_pieces(words: &[Word]) -> Vec<Vec<Word>> {
    turn_spans(words).iter().flat_map(|s| span_pieces(s, true)).collect()
}

/// The pieces of a line still being spoken that no later word can change: every piece of a span a pause has closed;
/// of the last span, which may still grow, all but its last piece, and all but its last two while that last piece is
/// short enough to be shared out with the one before it once the span closes.
pub(super) fn stable_pieces(words: &[Word]) -> Vec<Vec<Word>> {
    let spans = turn_spans(words);
    let mut out = vec![];
    for (i, span) in spans.iter().enumerate() {
        if i + 1 < spans.len() {
            out.extend(span_pieces(span, true));
            continue;
        }
        let mut open = span_pieces(span, false);
        let short = open.last().is_some_and(|p| voiced_in(p, 0, u64::MAX) < PART_NS);
        open.pop();
        if short {
            open.pop();
        }
        out.extend(open);
    }
    out
}

/// The audio a piece is judged on: its words' whole stretch; over the echo, when a word the echo guard left out falls
/// inside that stretch, only its kept words' own audio (`kept_ranges`). A piece with no echo inside it is judged on
/// the same instants with or without the guard, so an answer had during capture still serves it.
pub(super) fn piece_ranges(piece: &[Word], left_out: &[Word]) -> Vec<(u64, u64)> {
    let (from, to) = extent(piece);
    if left_out.iter().any(|x| x.end_ns > from && x.start_ns < to) {
        kept_ranges(piece, left_out, (from, to))
    } else {
        vec![(from, to)]
    }
}

/// A piece's standing from its own scores (`mic_verdict`, as the whole-line check). A piece with less than
/// `MIC_SHORT_NS` of speech is his only at the barge-in's bar for short audio
/// (`USER_MIN`, 0.60, measured 29 Oct on 1.5 s windows: his own p5, guests' p95 0.39, media 0.41) and at speaking level
/// (a near-silent clip scores like him on his microphone's noise floor); anything less is not clearly his. Its own
/// audio alone is judged: no piece ever takes its neighbours' verdict.
fn clip_verdict(s: &Scores, voiced: u64, level: f32, audible: bool) -> MicVoice {
    let short = voiced < heimdall_voice::MIC_RELIABLE_NS;
    let reliable = !short && level >= heimdall_voice::SPEECH_RMS;
    let guest_lead = s.room.as_ref().zip(s.user).map(|((_, guest), user)| guest - user);
    match heimdall_voice::mic_verdict(s, reliable, audible) {
        // A close named guest match blocks owner authority. The ordinary
        // room naming path alone can assign a name, on unmixed audio.
        MicVoice::Owner if guest_lead.is_some_and(|lead| lead > -heimdall_voice::MIC_USER_MARGIN) => {
            if reliable && guest_lead.is_some_and(|lead| lead >= heimdall_voice::MIC_USER_MARGIN) {
                MicVoice::Unknown
            } else {
                MicVoice::Unverified
            }
        }
        MicVoice::Owner if short => {
            let ultra_short = voiced < heimdall_voice::MIC_SHORT_NS;
            let floor = if ultra_short || audible {
                heimdall_voice::USER_MIN
            } else {
                heimdall_voice::MIC_USER_MIN
            };
            if level >= heimdall_voice::SPEECH_RMS && s.user.is_some_and(|u| u >= floor) {
                MicVoice::Owner
            } else if audible {
                MicVoice::Unknown
            } else {
                MicVoice::Unverified
            }
        }
        verdict => verdict,
    }
}

pub(super) fn piece_voice(s: &Scores, voiced: u64, level: f32, audible: bool) -> SpanVoice {
    match clip_verdict(s, voiced, level, audible) {
        MicVoice::Owner => SpanVoice::His,
        MicVoice::Heimdall | MicVoice::Unknown => SpanVoice::Other,
        MicVoice::Unverified => SpanVoice::Unclear,
    }
}

/// Trim leading pre-roll silence (up to `engine.rs`'s 1 s `s.pre`) so `mic_voice_prefetch` anchors to the first
/// voiced speech frame rather than ambient room/mic floor. Uses an adaptive noise-floor estimate from the quietest
/// quartile of frames in the first second (`SPEECH_RMS.max(noise_floor * 2.5)`) and requires two consecutive voiced
/// frames or one strong frame (`>= threshold * 1.5`) so a single click or breath never anchors 1 s early. Keeps 1
/// frame (32 ms) of lead-in margin and never trims below `MIC_MIN_SAMPLES`.
pub(super) fn trim_leading_silence(audio: &[f32], start_ns: u64) -> (u64, &[f32]) {
    const FRAME: usize = 512; // 32 ms at 16 kHz
    const NS_PER_SAMPLE: u64 = 62_500;
    const PREROLL_MAX_SAMPLES: usize = 16_000; // 1 s engine pre-roll
    if audio.len() <= heimdall_voice::MIC_MIN_SAMPLES + FRAME {
        return (start_ns, audio);
    }
    let max_trim = audio.len().saturating_sub(heimdall_voice::MIC_MIN_SAMPLES);
    let scan_end = max_trim.min(PREROLL_MAX_SAMPLES);
    let mut pre_rms: Vec<f32> = (0..scan_end)
        .step_by(FRAME)
        .take_while(|&off| off + FRAME <= scan_end)
        .map(|off| heimdall_voice::rms(&audio[off..off + FRAME]))
        .collect();
    let noise_floor = if pre_rms.len() >= 4 {
        pre_rms.sort_by(f32::total_cmp);
        pre_rms[pre_rms.len() / 4]
    } else {
        0.0
    };
    let threshold = heimdall_voice::SPEECH_RMS.max(noise_floor * 2.5);
    let strong = threshold * 1.5;
    let mut first_voiced = None;
    let mut offset = 0usize;
    let mut prev_above = false;
    while offset + FRAME <= max_trim {
        let level = heimdall_voice::rms(&audio[offset..offset + FRAME]);
        if level >= strong {
            first_voiced = Some(offset);
            break;
        }
        if level >= threshold {
            if prev_above {
                first_voiced = Some(offset.saturating_sub(FRAME));
                break;
            }
            prev_above = true;
        } else {
            prev_above = false;
        }
        offset += FRAME;
    }
    let trim = first_voiced.unwrap_or(0).saturating_sub(FRAME);
    if trim == 0 {
        (start_ns, audio)
    } else {
        (start_ns.saturating_add(trim as u64 * NS_PER_SAMPLE), &audio[trim..])
    }
}

/// Trim dead trailing silence (e.g., from a stretched final-word ASR timestamp) so ReDimNet embeds real speech rather
/// than seconds of trailing silence. Only trims when the clip contains speaking-level audio (`>= SPEECH_RMS * 0.5`) so
/// uniformly quiet distant voices are left untouched. Keeps 1 frame (32 ms) of trailing margin.
pub(super) fn trim_trailing_silence(audio: &[f32]) -> &[f32] {
    const FRAME: usize = 512; // 32 ms at 16 kHz
    if audio.len() <= FRAME * 2 {
        return audio;
    }
    let min_peak = heimdall_voice::SPEECH_RMS * 0.5;
    let mut peak = 0.0f32;
    let mut off = 0usize;
    while off + FRAME <= audio.len() {
        peak = peak.max(heimdall_voice::rms(&audio[off..off + FRAME]));
        off += FRAME;
    }
    if peak < min_peak {
        return audio;
    }
    let threshold = (peak * 0.10).max(0.001).min(min_peak);
    let mut last_end = audio.len();
    let mut end = (audio.len() / FRAME) * FRAME;
    while end >= FRAME {
        let start = end - FRAME;
        if heimdall_voice::rms(&audio[start..end]) >= threshold {
            last_end = end;
            break;
        }
        end = start;
    }
    let keep = last_end.saturating_add(FRAME).min(audio.len());
    &audio[..keep]
}

impl Pipeline {
    /// His microphone's speech started: the encoder's helper starts now if it was idle, so its answer is ready at the
    /// final (a cold start takes longer than the final waits).
    pub(super) fn mic_voice_warm(&self, source: &str) {
        if !self.replay && self.voice_judged(source) && self.heimdall_voice.user.ready() {
            self.warm_voice_check();
        }
    }
    /// Speculative word-timed transcript arrived during silence (~64 ms after `voice_end`): pre-align and submit
    /// speaker verification on the EXACT `held_stretch` window (`(from, to)`) that `judge_mic_voice` will judge at
    /// `FinalUtterance`, eliminating the pre-roll `PREFETCH_SLACK_NS` mismatch (0 ns error) and overlapping the
    /// ~135 ms ReDimNet encode with SmartTurn endpointing. For multi-span, halved, or rolled long turns, also
    /// proactively starts span/piece verification in parallel so `admit - final` drops to ~0 ms.
    pub(super) fn mic_voice_prefetch_words(&mut self, source: &str, start_ns: u64, words: &[Word]) {
        if self.replay || !self.voice_judged(source) || words.is_empty() {
            return;
        }
        let Some((start, mut all)) = self
            .active
            .get(source)
            .filter(|u| start_ns >= u.start)
            .map(|u| (u.start, u.prefix.clone()))
        else {
            return;
        };
        all.extend_from_slice(words);
        let end_ns = all.iter().map(|w| w.end_ns).max().unwrap_or(start);
        let ring = self.audio.get(source).map(|r| (r.start, r.end()));
        let (judged, (from, to), held) = held_stretch(all.clone(), start, end_ns, ring);
        if held == Held::Lost {
            return;
        }
        let Some(encoder) = self.heimdall_voice.encoder.clone().filter(|e| e.available()) else {
            return;
        };
        // Avoid duplicating an already-covering prefetch for the same utterance window.
        let already_covered = self.mic_voices.pending.get(source).is_some_and(|(s, e, _)| {
            let cs = self.mic_voices.pending_clip_start.get(source).copied().unwrap_or(*s);
            *s == start
                && from.abs_diff(cs) <= PREFETCH_SLACK_NS
                && to.abs_diff(*e) <= PREFETCH_SLACK_NS
                && to <= *e
        });
        if !already_covered {
            if let Some(mut clip) = self.audio.get(source).and_then(|r| r.clip(from, to).ok()) {
                clip.truncate(trim_trailing_silence(&clip).len());
                if clip.len() >= heimdall_voice::MIC_MIN_SAMPLES {
                    let encoded_end = from.saturating_add(clip.len() as u64 * 62_500);
                    if let Some(rx) = encoder.identify(clip) {
                        self.mic_voices.pending.insert(source.to_owned(), (start, encoded_end, rx));
                        self.mic_voices.pending_clip_start.insert(source.to_owned(), from);
                        self.mic_voices.pending_exact_words.insert(source.to_owned(), true);
                        self.mic_voices.speculative_end.insert(source.to_owned(), (start, to));
                    }
                }
            }
        }
        // Proactively overlap multi-span / halved / rolled-piece speaker verification with silence.
        if !self.spans_judged(source) {
            return;
        }
        if self.mic_voices.rolling.get(source).is_some_and(|r| r.start == start && !r.pieces.is_empty()) {
            self.mic_voice_roll_pieces(source, start, &line_pieces(&all));
            return;
        }
        let Some((ring_from, ring_to)) = ring else { return };
        let complete = held == Held::Whole && all.iter().all(|w| held_word(w, (ring_from, ring_to)));
        if !complete {
            return;
        }
        let spans = turn_spans(&judged);
        let halves: Vec<_> = spans.iter().map(|s| span_halves(s)).collect();
        if spans.len() < 2 && halves.iter().all(Option::is_none) {
            return;
        }
        let in_main: Vec<u64> = judged.iter().filter(|w| w.end_ns > from && w.start_ns < to).map(|w| w.start_ns).collect();
        let windows: Vec<(u64, u64)> = spans.iter().map(|s| spoken_window(s).unwrap()).collect();
        let voices: Vec<SpanVoice> = spans.iter().map(|s| {
            let main_span = !in_main.is_empty() && in_main.iter().all(|t| s.iter().any(|w| w.start_ns == *t));
            if main_span { SpanVoice::His }
            else if voiced_in(s, 0, u64::MAX) < SPAN_CHECKED_NS { SpanVoice::Fragment }
            else { SpanVoice::Unchecked }
        }).collect();
        let mut asked: Vec<usize> = (0..spans.len()).filter(|i| voices[*i] == SpanVoice::Unchecked).collect();
        asked.sort_by_key(|i| std::cmp::Reverse(voiced_in(&spans[*i], windows[*i].0, windows[*i].1)));
        asked.truncate(SPANS_MAX);
        let mut left = SPANS_MAX - asked.len();
        let mut halved = vec![false; spans.len()];
        let mut long: Vec<usize> = (0..spans.len()).filter(|i| halves[*i].is_some() && (voices[*i] == SpanVoice::His || asked.contains(i))).collect();
        long.sort_by_key(|i| (std::cmp::Reverse(voiced_in(&spans[*i], 0, u64::MAX)), *i));
        for &i in &long {
            let cost = if voices[i] == SpanVoice::His { 2 } else { 1 };
            if cost <= left {
                halved[i] = true;
                left -= cost;
            }
        }
        let main_ranges = vec![(from, to)];
        let now = std::time::Instant::now();
        let deadline = now + WAIT + PARTS_WAIT;
        for i in 0..spans.len() {
            let targets: Vec<(u64, u64)> = match &halves[i] {
                Some(h) if halved[i] => h.iter().map(|(_, at)| *at).collect(),
                _ if asked.contains(&i) => vec![windows[i]],
                _ => vec![],
            };
            for at in targets {
                let rs = vec![at];
                if rs == main_ranges {
                    continue;
                }
                let key = (source.to_owned(), start, rs.clone());
                if self.mic_voices.pending_spans.contains_key(&key) {
                    continue;
                }
                let Some(mut clip) = self.audio.get(source).and_then(|r| r.clip(at.0, at.1).ok()) else { continue };
                clip.truncate(trim_trailing_silence(&clip).len());
                if clip.len() < heimdall_voice::MIC_MIN_SAMPLES {
                    continue;
                }
                if let Some(part) = encoder.identify_part_until(clip, deadline, deadline) {
                    self.mic_voices.pending_spans.insert(key, part);
                }
            }
        }
    }
    /// His microphone's speech ended (or a rolling mid-speech checkpoint): ask the encoder for the utterance's voice
    /// now, ahead of its final. Anchors past leading pre-roll silence so `PREFETCH_SLACK_NS` matches `first_word.start_ns`,
    /// and for utterances longer than `WINDOW_NS` prefetches the latest 6 s window instead of skipping. Never clobbers
    /// an already-covering word-aligned prefetch from `SpeculativeWords`.
    pub(super) fn mic_voice_prefetch(&mut self, source: &str, end_ns: u64) {
        if self.replay || !self.voice_judged(source) {
            return;
        }
        let Some(start) = self.active.get(source).map(|u| u.start) else { return };
        if self.mic_voices.pending_exact_words.get(source).copied().unwrap_or(false)
            && self
                .mic_voices
                .pending
                .get(source)
                .is_some_and(|(s, e, _)| *s == start && end_ns.abs_diff(*e) <= PREFETCH_SLACK_NS)
        {
            return;
        }
        let Some(encoder) = self.heimdall_voice.encoder.clone().filter(|e| e.available()) else { return };
        // Fetch up to WINDOW_NS + 1 s of pre-roll so trimming silence still leaves a full 6 s window.
        let fetch_from = start.max(end_ns.saturating_sub(WINDOW_NS + 1_000_000_000));
        let Some(raw_audio) = self.audio.get(source).and_then(|r| r.clip(fetch_from, end_ns).ok()) else { return };
        let (mut clip_start, trimmed) = trim_leading_silence(&raw_audio, fetch_from);
        let trimmed = trim_trailing_silence(trimmed);
        let max_samples = speakers::embedding::WINDOW_SAMPLES;
        let audio = if trimmed.len() > max_samples {
            let skip = trimmed.len() - max_samples;
            clip_start = clip_start.saturating_add(skip as u64 * 62_500);
            trimmed[skip..].to_vec()
        } else {
            trimmed.to_vec()
        };
        if audio.len() < heimdall_voice::MIC_MIN_SAMPLES {
            return;
        }
        let encoded_end = clip_start.saturating_add(audio.len() as u64 * 62_500);
        if let Some(rx) = encoder.identify(audio) {
            self.mic_voices.pending.insert(source.to_owned(), (start, encoded_end, rx));
            self.mic_voices.pending_clip_start.insert(source.to_owned(), clip_start);
            self.mic_voices.pending_exact_words.insert(source.to_owned(), false);
            self.mic_voices.speculative_end.insert(source.to_owned(), (start, end_ns));
        }
    }
    /// The voice of the utterance on `source` that began at `start` and ended at `end` (host clock), with its words
    /// `all`. When the echo guard left some echo out (`echo`), only the words it kept are judged. Asked once per
    /// utterance and stretch.
    pub(super) fn mic_voice(&mut self, source: &str, utterance: &str, start: u64, end: u64, all: &[Word], echo: Option<&echo_guard::Verdict>) -> Heard {
        let heard = self.judge_mic_voice(source, utterance, start, end, all, echo);
        let samples = &mut self.mic_voices.adaptation;
        samples.retain(|(src, id, ..)| src != source || id != utterance);
        if heard.codable && !utterance.is_empty() && heard.reason == "scored"
            && heard.scores.as_ref().is_some_and(|s| s.room.is_none()) {
            if let Some(e) = &heard.embedding {
                samples.push_back((source.into(), utterance.into(), heard.voice, e.clone()));
                if samples.len() > KEPT { samples.pop_front(); }
            }
        }
        heard
    }

    pub(super) fn take_voice_sample(&mut self, source: &str, id: &str) -> Option<(MicVoice, Embedding)> {
        let samples = &mut self.mic_voices.adaptation;
        let i = samples.iter().position(|(src, line, ..)| src == source && line == id)?;
        samples.remove(i).map(|(_, _, voice, e)| (voice, e))
    }

    fn judge_mic_voice(&mut self, source: &str, utterance: &str, start: u64, end: u64, all: &[Word], echo: Option<&echo_guard::Verdict>) -> Heard {
        let stretch = echo.is_some_and(|v| v.any());
        let judged = match echo.filter(|v| v.any()) { Some(v) => v.kept(all), None => all.to_vec() };
        // The words the echo guard left out: no span's audio reaches into them.
        let left_out: Vec<Word> = if stretch { all.iter().filter(|w| !judged.iter().any(|k| k.start_ns == w.start_ns && k.end_ns == w.end_ns)).cloned().collect() } else { vec![] };
        // The speech this check is given (the echo guard's kept words, held or not): its latest start, and the latest
        // end a `Toby` verdict on it covers (`toby_reach`). Heimdall's echo the guard left out is nobody's speech.
        let last_start = judged.iter().map(|w| w.start_ns).max().unwrap_or(0);
        let last_end = judged.iter().map(|w| w.end_ns).max().unwrap_or(0);
        let ring = self.audio.get(source).map(|r| (r.start, r.end()));
        // Every judged word, counted before the stretch is chosen (`held_stretch` keeps only the held ones of a moved
        // line, and `Held::Whole` says only that the chosen six seconds are held): those the microphone no longer
        // holds whole (live 15 Dec: a 69.2 s line's first 20 words had left the ring, its record said "whole").
        let unheld = ring.map_or(judged.len(), |r| judged.iter().filter(|w| !held_word(w, r)).count());
        let (judged, (from, to), held) = held_stretch(judged, start, end, ring);
        // The microphone holds every judged word: a separated fragment it cannot check is a doubt (`spans_verdict`).
        let complete = held == Held::Whole && ring.is_some() && unheld == 0;
        // ---- Rolling (module docs): pieces of this very utterance were checked while it was spoken, so speech the
        // microphone no longer holds may still have been heard; the line is judged piece by piece. ----
        let rolled = self.spans_judged(source) && self.mic_voices.rolling.get(source).is_some_and(|r| r.start == start && !r.pieces.is_empty());
        // An answer of exactly the audio judged now may be reused: on a line held whole, or one its capture rolled.
        let reuse = complete || rolled;
        // What was kept for another line on this microphone is given up (`keep_for_next_check`).
        self.mic_voices.answers.retain(|((s, at, _), _)| s != source || *at == start);
        let key = (source.to_owned(), start, from, to, line_print(all, &judged, complete));
        let cached = self.mic_voices.verdicts.iter().find(|(k, _)| *k == key).map(|(_, h)| h.clone());
        if let Some(h) = cached {
            if h.voice == MicVoice::Owner {
                self.note_toby_reach(utterance, last_end);
            }
            return h;
        }
        let mut voiced_ns: u64 = voiced_in(&judged, from, to);
        // Over the echo: only his kept words' own audio, joined (the echo between them would pull it to Heimdall's),
        // padded, but never into a word the guard left out, and no instant twice (`kept_ranges`).
        let main_ranges: Vec<(u64, u64)> = if stretch { kept_ranges(&judged, &left_out, (from, to)) } else { vec![(from, to)] };
        let mut clip = match self.audio.get(source) {
            _ if held == Held::Lost => None,
            Some(r) if stretch => {
                let parts: Vec<f32> = main_ranges.iter().filter_map(|(lo, hi)| r.clip(*lo, *hi).ok()).flatten().collect();
                (!parts.is_empty()).then_some(parts)
            }
            Some(r) => r.clip(from, to).ok(),
            None => None,
        };
        if let Some(c) = clip.as_mut() {
            let trimmed_len = trim_trailing_silence(c).len();
            if trimmed_len < c.len() {
                c.truncate(trimmed_len);
                voiced_ns = voiced_ns.min(trimmed_len as u64 * 62_500);
            }
        }
        let level = clip.as_deref().map_or(0., heimdall_voice::rms);
        let reliable = voiced_ns >= heimdall_voice::MIC_RELIABLE_NS && level >= heimdall_voice::SPEECH_RMS;
        // Heimdall audible through speakers around it: no benefit of the doubt (its echo can be quiet and short).
        let audible = !self.tools.speech_policy.played_around(from, to).is_empty();
        // The answer asked at speech end, only if its clip covers what is judged now (a later part of the utterance,
        // or a forced final before the last speech end, is asked again). Anchored to the trimmed voiced start when
        // available so 1 s engine pre-roll never invalidates a valid prefetch.
        let pending = self.mic_voices.pending.remove(source);
        let clip_start = self.mic_voices.pending_clip_start.remove(source);
        self.mic_voices.pending_exact_words.remove(source);
        // A prefetch may include pre-roll, but never borrow the duration or
        // authority of speech it did not encode. Compare sample-aligned bounds
        // after removing trailing silence on both paths.
        let encoded_to = clip.as_ref().map_or(to, |c| from.saturating_add(c.len() as u64 * 62_500));
        let prefetched = pending.filter(|(s, e, _)| {
            let cs = clip_start.unwrap_or(*s);
            !stretch
                && clip.as_ref().is_none_or(|c| c.len() >= heimdall_voice::MIC_MIN_SAMPLES)
                && *s == start
                && cs <= from && from - cs <= PREFETCH_SLACK_NS
                && *e >= encoded_to && *e - encoded_to <= PREFETCH_SLACK_NS
        }).map(|(_, _, rx)| rx);
        let device = self.sources.get(source).map(|i| i.label.clone()).unwrap_or_default();
        // One wait for the line: the whole-line check's, and its span checks' a little longer (`PARTS_WAIT`).
        let began = std::time::Instant::now();
        let deadline = began + WAIT;
        // This line's earlier check already heard this very audio (`keep_for_next_check`): not asked again. Only on a
        // line the microphone holds whole; never a line it holds in part (review 14 Dec: that must stay as it was).
        let kept_line = if reuse && clip.as_ref().is_some_and(|c| c.len() >= heimdall_voice::MIC_MIN_SAMPLES) { self.kept_line(source, start, &main_ranges, &device) } else { None };
        let line_kept = kept_line.is_some();
        // Speech of the line the microphone no longer holds, on a microphone his identified print judges: never his
        // (module docs, fail closed), whatever the whole-line check says short of someone else's. A microphone with no
        // audio at all (none yet, or closed) has no clip to verify on (`no_audio`), only an answer asked at its speech
        // end on audio it held then: judged as before.
        // A rolled line's speech the microphone no longer holds is judged on what its capture heard (`mic_voice_pieces`).
        let unheld_doubt = ring.is_some() && !complete && self.spans_judged(source) && !rolled;
        let scored = match (held, kept_line) {
            (Held::Lost, _) => Err("audio_lost"),
            (_, Some(answer)) => Ok(answer),
            _ => self.mic_voice_scores(clip, prefetched, device.clone(), deadline),
        };
        // ---- night1130 voice-identity: an answer still on its way is waited for again at the final (an unverified
        // line has no authority now, so a slow encoder must not cost him the line). Not remembered as a verdict. ----
        if let Some(rx) = self.mic_voices.late.take() {
            self.mic_voices.pending.insert(source.to_owned(), (start, encoded_to, rx));
            self.mic_voices.pending_clip_start.insert(source.to_owned(), from);
            let mut heard = Heard::unverified(if unheld_doubt { "unheld" } else { "late" });
            heard.last_start = last_start;
            // A rolled line is still judged piece by piece (`rolled_doubt`): speech no check heard, or a piece not his,
            // is a span doubt, never a plain `late` an early send's verification would outlive.
            if rolled {
                if let Some((reason, voice)) = self.mic_voice_pieces(&mut heard.display, source, start, all, &left_out, (main_ranges.as_slice(), None), SpanVoice::His, &device, began).0 {
                    heard.voice = voice;
                    heard.reason = reason;
                }
            }
            self.speech_revokes_indexing_sleep(source, utterance, all, &heard, audible);
            return heard;
        }
        let mut heard = match scored {
            Ok((scores, embedding)) => Heard { voice: clip_verdict(&scores, voiced_ns, level, audible), scores: Some(scores), reason: "scored", embedding, codable: false, display: Default::default(), last_start },
            Err(reason) => Heard { last_start, ..Heard::unverified(reason) },
        };
        // ---- Two voices in one final (module docs): his verdict on the judged stretch holds for the line only when
        // each of its speech spans checks out on its own. ----
        let (mut mixed, mut remember, mut spans) = (false, true, serde_json::Value::Null);
        // An encoder that was busy, failed or was down: the line's next check asks again (review 14 Dec).
        if matches!(heard.reason, "encoder_busy" | "encoder_error" | "encoder_unavailable") {
            remember = false;
        }
        // What the whole-line check heard, for a span check of the very same audio and the line's next check: only its
        // exact audio, on a line the microphone holds whole.
        let line_answer = heard.scores.clone().filter(|_| reuse).map(|s| (s, heard.embedding.clone()));
        let mut parts = vec![];
        if unheld_doubt && heard.voice != MicVoice::Heimdall {
            // ---- Fail closed (15 Dec): speech of the line the microphone no longer holds (older than its ring, or
            // before a capture gap) was never checked, and could be anyone's: no authority on what is left, his voice
            // there or no verdict at all (an encoder miss, too little audio, none of it held), and a final says so
            // (`unheld`, mic_label.rs `span_doubt`), undoing an early send's verification. Nothing more is asked; a
            // verdict is kept unless the encoder could not take the whole-line check (asked again: it may find someone
            // else's voice). ----
            if heard.voice != MicVoice::Unknown { heard.voice = MicVoice::Unverified; }
            heard.reason = "unheld";
            heard.embedding = None;
            if let Some(s) = heard.scores.as_mut() { s.room = None; }
            mixed = true;
        } else if (matches!(heard.voice, MicVoice::Owner | MicVoice::Unknown) && self.spans_judged(source)) || (rolled && heard.voice == MicVoice::Unverified) {
            // ---- `rolled_doubt` (review 15 Dec): on a rolled line a whole-line check with no verdict (unclear, the
            // encoder busy, failed or down, the stretch's audio gone) judges only its six seconds, while an early send
            // may have verified the line on what was said by then. Its pieces are judged as on his verdict: speech no
            // check heard (`span_unchecked`, `unheld`), a piece not clearly his (`span_unclear`) or someone else's
            // (`mixed`, Unknown) is a span doubt, which undoes that early verification (mic_label.rs
            // `final_doubts_early_verdict`); every piece his keeps the line's plain doubt, as on a short line. ----
            let main_voice = if heard.voice == MicVoice::Unknown { SpanVoice::Other } else { SpanVoice::His };
            let line = (main_ranges.as_slice(), line_answer.as_ref());
            let (outcome, record, answers) = if rolled {
                // Cut from every word, held or not and the echo guard's included, as its capture cut them; only then
                // are the left-out words taken out of each piece.
                let (outcome, record, outstanding) = self.mic_voice_pieces(&mut heard.display, source, start, all, &left_out, line, main_voice, &device, began);
                // An unclear or unheld piece outranks overflow in the reported reason
                // (16 Dec 23:31). Still check the remaining held speech at the next
                // opportunity. Never retry away a confirmed speaker conflict.
                if outstanding && !matches!(outcome, Some(("mixed", _))) {
                    remember = false;
                }
                (outcome, record, vec![])
            } else {
                self.mic_voice_spans(&mut heard.display, source, start, &judged, &left_out, stretch, complete, (from, to), line, main_voice, &device, began)
            };
            spans = record;
            parts = answers;
            if let Some((reason, voice)) = outcome {
                heard.voice = voice;
                heard.reason = reason;
                heard.embedding = None;
                if let Some(s) = heard.scores.as_mut() { s.room = None; }
                mixed = true;
                // Non-rolling splits have a fixed cap. Only a missed answer can progress.
                remember = remember && reason != "span_unchecked";
            }
        }
        // A weak pooled embedding used to hide even independently recognizable
        // greetings across a pause. Positive spans may only change the
        // display. A confirmed conflict must still revoke an early send.
        if !rolled && !mixed && complete && !stretch && !audible
            && heard.voice == MicVoice::Unverified && heard.reason == "scored"
            && self.spans_judged(source) && !self.app_audible(from, to)
            && turn_spans(&judged).len() > 1 {
            let (outcome, details, _) = self.mic_voice_spans(&mut heard.display, source, start, &judged, &left_out,
                false, true, (from, to), (&main_ranges, None), SpanVoice::Unclear, &device, began);
            spans = details;
            if matches!(outcome, Some(("mixed", MicVoice::Unknown))) {
                heard.voice = MicVoice::Unknown;
                heard.reason = "mixed";
            } else if let Some(("span_unclear" | "fragment" | "span_over", _)) = outcome {
                heard.reason = "span_unclear";
            }
            mixed = true;
            heard.embedding = None;
            if let Some(s) = heard.scores.as_mut() { s.room = None; }
            if matches!(outcome, Some(("span_unchecked", _))) { remember = false; }
        }
        // A final veto from a guest comparison, a weak short clip or
        // independently checked turns must also cancel early authority,
        // even if the recognizer revised only the existing word times.
        if heard.voice == MicVoice::Unverified && heard.reason == "scored"
            && heard.scores.as_ref().is_some_and(|s| s.room.is_some()
                || (voiced_ns < heimdall_voice::MIC_RELIABLE_NS
                    && s.user.is_some_and(|u| u >= heimdall_voice::MIC_USER_MIN))) {
            heard.reason = "span_unclear";
        }
        // An app talking around it: a voice clearly not his gets no benefit of the doubt (pipeline/playback.rs).
        let app_audible = self.app_audible(from, to);
        heard.codable = reliable && !audible && !app_audible && !stretch && !mixed;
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
            self.note_toby_reach(utterance, last_end);
        }
        let mut record = serde_json::json!({"schema":1,"voice":heard.voice,"reason":heard.reason,"start_ns":from,"end_ns":to,
            "stretch":stretch,"held":held.name(),"complete":complete,"unheld_words":unheld,"rolling":rolled,"voiced_s":voiced_ns as f64 / 1e9,"rms":level,"reliable":reliable,"heimdall_audible":audible,"app_audible":app_audible,
            "user_ready":self.heimdall_voice.user.ready(),"user_identified":self.heimdall_voice.user.identified()});
        if let Some(s) = &heard.scores {
            record["user"] = serde_json::json!(s.user);
            record["heimdall"] = serde_json::json!(s.heimdall);
            if let Some((_, score)) = &s.room {
                record["guest_score"] = serde_json::json!(score);
            }
        }
        if !spans.is_null() {
            record[if rolled { "rolled" } else { "spans" }] = spans;
        }
        if !mixed { heard.display.0.clear(); }
        if line_kept {
            record["reused"] = serde_json::json!("kept");
        }
        let _ = self.index.evidence.event("mic_voice", source, &[utterance.to_owned()], to, record);
        if matches!(heard.voice, MicVoice::Heimdall | MicVoice::Unknown) {
            let s = heard.scores.as_ref();
            eprintln!("voice: {} on the microphone (user {:.2}, Heimdall {:.2})", if heard.voice == MicVoice::Heimdall { "Heimdall's own voice" } else { "not the user's voice" },
                s.and_then(|s| s.user).unwrap_or(f32::NAN), s.and_then(|s| s.heimdall.as_ref().map(|h| h.1)).unwrap_or(f32::NAN));
        }
        self.speech_revokes_indexing_sleep(source, utterance, all, &heard, audible);
        // ---- Recovery: an incomplete check keeps what it heard for the line's next check and asks again what it
        // missed; a settled line gives up whatever was still asked for it. ----
        if !remember && reuse {
            self.keep_for_next_check(source, start, (main_ranges, line_answer), parts);
            return heard;
        }
        if !remember {
            return heard;
        }
        drop(parts);
        self.mic_voices.answers.retain(|((s, at, _), _)| s != source || *at != start);
        self.mic_voices.verdicts.push_back((key, heard.clone()));
        while self.mic_voices.verdicts.len() > KEPT {
            self.mic_voices.verdicts.pop_front();
        }
        heard
    }
    /// Whether a line his whole-line check verified is checked span by span: on every microphone his print judges, the
    /// Mac's primary one and his paired iPhone's live one alike (Toby, 14 Dec: the phone gets the same treatment), with
    /// the same verdict and thresholds as its whole-line check, once his print has identified him. A fresh install is
    /// judged as before.
    fn spans_judged(&self, source: &str) -> bool {
        self.voice_judged(source) && self.voice_identity_on() && self.print_identified()
    }
    /// His verdict on the judged stretch `main`, checked span by span over the words the microphone still holds
    /// (`judged`; `complete` when that is the whole line): the outcome (`spans_verdict`), the evidence, and each check's
    /// answers by their audio for `keep_for_next_check` (none for one that took the whole-line check's answer). A span
    /// holding every word of the judged stretch takes its verdict; every other span with `SPAN_CHECKED_NS` of speech is
    /// checked on its own most spoken six seconds, at most `SPANS_MAX` of them (the longest; the rest are `Over`). What
    /// is left of `SPANS_MAX` goes to halves (`span_halves`), longest span first: a continuous span long enough is
    /// checked as its head and its tail instead (two checks; one more than a checked span's own, two for the span the
    /// whole-line check judged), and its standing is the worse of the two. A span whose halves do not fit stays checked
    /// whole (`split` "budget" in the evidence) and is never his on that (review 14 Dec: a quick turn inside it would be
    /// judged on the mix): `Over`, unless its whole check found someone else or a doubt. All are asked at once and
    /// waited for until the line's wait from `began` (`parts_wait`: by how many are asked fresh). Over the echo, only the kept words' own audio (`kept_ranges`). The same audio is
    /// never asked twice: a check of the very instants the whole-line check heard (`line`: its instants and answer)
    /// takes its answer, and one the line's earlier check heard takes that.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn mic_voice_spans(&mut self, display: &mut DisplayWords, source: &str, start: u64, judged: &[Word], left_out: &[Word], stretch: bool, complete: bool, main: (u64, u64), line: (&[(u64, u64)], Option<&(Scores, Option<Embedding>)>), main_voice: SpanVoice, device: &str, began: std::time::Instant) -> (Option<(&'static str, MicVoice)>, serde_json::Value, Vec<(Vec<(u64, u64)>, Kept)>) {
        let Some((ring_from, ring_to)) = self.audio.get(source).map(|r| (r.start, r.end())) else { return (None, serde_json::Value::Null, vec![]) };
        let held: Vec<Word> = judged.iter().filter(|w| held_word(w, (ring_from, ring_to))).cloned().collect();
        let spans = turn_spans(&held);
        let halves: Vec<_> = spans.iter().map(|s| span_halves(s)).collect();
        // One span too short to halve: judged by the whole-line check alone, as before.
        if spans.len() < 2 && halves.iter().all(Option::is_none) {
            return (None, serde_json::Value::Null, vec![]);
        }
        let in_main: Vec<u64> = held.iter().filter(|w| w.end_ns > main.0 && w.start_ns < main.1).map(|w| w.start_ns).collect();
        let windows: Vec<(u64, u64)> = spans.iter().map(|s| spoken_window(s).unwrap()).collect();
        let mut voices: Vec<SpanVoice> = spans.iter().map(|s| {
            let main_span = !in_main.is_empty() && in_main.iter().all(|t| s.iter().any(|w| w.start_ns == *t));
            let minimum = if main_voice == SpanVoice::Unclear {
                heimdall_voice::MIC_MIN_SAMPLES as u64 * 62_500
            } else { SPAN_CHECKED_NS };
            if main_span && main_voice != SpanVoice::Unclear { main_voice }
            else if voiced_in(s, 0, u64::MAX) < minimum { SpanVoice::Fragment }
            else { SpanVoice::Unchecked }
        }).collect();
        let mut asked: Vec<usize> = (0..spans.len()).filter(|i| voices[*i] == SpanVoice::Unchecked).collect();
        asked.sort_by_key(|i| std::cmp::Reverse(voiced_in(&spans[*i], windows[*i].0, windows[*i].1)));
        for i in asked.split_off(asked.len().min(SPANS_MAX)) {
            voices[i] = SpanVoice::Over;
        }
        // Halves within what is left of the cap: the main span's cost two, a checked span's one more.
        let mut left = SPANS_MAX - asked.len();
        let mut halved = vec![false; spans.len()];
        let mut long: Vec<usize> = (0..spans.len()).filter(|i| halves[*i].is_some() && (voices[*i] == main_voice || asked.contains(i))).collect();
        long.sort_by_key(|i| (std::cmp::Reverse(voiced_in(&spans[*i], 0, u64::MAX)), *i));
        for &i in &long {
            let cost = if voices[i] == main_voice { 2 } else { 1 };
            if cost <= left {
                halved[i] = true;
                left -= cost;
            }
        }
        // Each check, in span order: (span, half), the words it is judged on and their stretch.
        let mut checks: Vec<(usize, Option<usize>, &[Word], (u64, u64))> = vec![];
        for i in 0..spans.len() {
            match &halves[i] {
                Some(h) if halved[i] => checks.extend(h.iter().enumerate().map(|(p, (w, at))| (i, Some(p), w.as_slice(), *at))),
                _ if asked.contains(&i) => checks.push((i, None, spans[i].as_slice(), windows[i])),
                _ => {}
            }
        }
        // Each check's audio by its instants: its stretch, or over the echo its kept words' own (`kept_ranges`).
        let ranges: Vec<Vec<(u64, u64)>> = checks.iter().map(|(_, _, words, at)| if stretch { kept_ranges(words, left_out, *at) } else { vec![*at] }).collect();
        let (clips, trimmed_ns): (Vec<Vec<f32>>, Vec<Option<u64>>) = ranges.iter().map(|rs| match self.audio.get(source) {
            Some(r) => {
                let mut c: Vec<f32> = rs.iter().filter_map(|(lo, hi)| r.clip(*lo, *hi).ok()).flatten().collect();
                let tl = trim_trailing_silence(&c).len();
                if tl < c.len() {
                    c.truncate(tl);
                    (c, Some(tl as u64 * 62_500))
                } else {
                    (c, None)
                }
            }
            None => (vec![], None),
        }).unzip();
        let levels: Vec<f32> = clips.iter().map(|c| heimdall_voice::rms(c)).collect();
        // Never the same audio twice (live 14 Dec 23:48: a moved 44 s line's whole-line stretch was its tail).
        let asks: Vec<Ask> = ranges.iter().zip(clips).map(|(rs, clip)| match line {
            _ if clip.len() < heimdall_voice::MIC_MIN_SAMPLES => Ask::Fresh(clip),
            (main_ranges, Some(answer)) if rs.as_slice() == main_ranges => Ask::Line(answer.clone()),
            _ => match (complete && main_voice != SpanVoice::Unclear).then(|| self.take_kept(source, start, rs)).flatten() {
                Some(kept) => Ask::Kept(kept),
                None => match (!stretch).then(|| self.mic_voices.pending_spans.remove(&(source.to_owned(), start, rs.clone()))).flatten() {
                    Some(part) => Ask::Pending(part, clip),
                    None => Ask::Fresh(clip),
                },
            },
        }).collect();
        // The line's wait by its work: what the encoder is asked now (a line held in part, never reached on his identified
        // print since 15 Dec, waits the whole-line check's `WAIT` as before). A longer wait lasts only while every part
        // can still be answered (`span_scores`).
        // Only a line these checks could still verify waits longer: never one already past the cap (`Over`, or a span
        // whose halves did not fit) or with a fragment too short to check (15 Dec, a 73 s line's 0.875 s span): its
        // checks can still find someone else's voice, within the wait as before.
        let unsplit = (0..spans.len()).any(|i| halves[i].is_some() && long.contains(&i) && !halved[i]);
        let can_be_his = !unsplit && !voices.contains(&SpanVoice::Over) && !(complete && voices.contains(&SpanVoice::Fragment));
        let fresh = asks.iter().filter(|a| matches!(a, Ask::Pending(..) | Ask::Fresh(_)) && !matches!(a, Ask::Fresh(c) if c.len() < heimdall_voice::MIC_MIN_SAMPLES)).count();
        let (deadline, short) = match complete {
            true if can_be_his => (began + parts_wait(fresh), began + WAIT + PARTS_WAIT),
            true => (began + WAIT + PARTS_WAIT, began + WAIT + PARTS_WAIT),
            false => (began + WAIT, began + WAIT),
        };
        let answers = self.span_scores(asks, device, deadline, short);
        // Each check's standing and score; a check with too little audio after silence trim is `Fragment`, any other miss is `Unchecked`.
        let mut verdicts: Vec<(SpanVoice, Option<f32>)> = vec![(SpanVoice::Unchecked, None); checks.len()];
        let mut span_voiced: Vec<u64> = spans.iter().map(|s| voiced_in(s, 0, u64::MAX)).collect();
        for (((&(span_idx, half, words, (from, to)), answer), (level, trim_ns)), out) in checks.iter().zip(&answers).zip(levels.into_iter().zip(trimmed_ns)).zip(verdicts.iter_mut()) {
            if let Some(t) = trim_ns {
                if half.is_none() {
                    span_voiced[span_idx] = span_voiced[span_idx].min(t);
                }
            }
            match &answer.scores {
                Ok(s) => {
                    let audible = !self.tools.speech_policy.played_around(from, to).is_empty();
                    let v_ns = voiced_in(words, from, to);
                    let v_ns = trim_ns.map_or(v_ns, |t| v_ns.min(t));
                    *out = (piece_voice(s, v_ns, level, audible), s.user);
                }
                Err(Miss::TooShort) => *out = (SpanVoice::Fragment, None),
                Err(_) => {}
            }
        }
        // A conflicting half outranks any doubt, whichever voice dominated the whole clip.
        let opposite = if main_voice == SpanVoice::Other { SpanVoice::His } else { SpanVoice::Other };
        let rank = |v: SpanVoice| if v == opposite { 3 } else { match v { SpanVoice::Unclear => 2, SpanVoice::Unchecked | SpanVoice::Fragment => 1, _ => 0 } };
        let mut user: Vec<Option<f32>> = vec![None; spans.len()];
        for (i, _, _, _) in &checks {
            let mine: Vec<&(SpanVoice, Option<f32>)> = checks.iter().zip(&verdicts).filter(|((j, ..), _)| j == i).map(|(_, v)| v).collect();
            voices[*i] = mine.iter().map(|(v, _)| *v).max_by_key(|v| rank(*v)).unwrap_or(SpanVoice::Unchecked);
            user[*i] = mine.iter().filter_map(|(_, u)| *u).reduce(f32::min);
        }
        // A span whose halves did not fit the cap is never his on a whole check, nor on the whole-line check's.
        for i in (0..spans.len()).filter(|i| halves[*i].is_some() && long.contains(i) && !halved[*i]) {
            if voices[i] == main_voice {
                voices[i] = SpanVoice::Over;
            }
        }
        // A half is evidence only for its own checked window. The aggregate veto
        // cannot label both halves, and a skipped split cannot attest either.
        for (i, span) in spans.iter().enumerate() {
            if halved[i] { continue; }
            if halves[i].is_some() {
                if main_voice == SpanVoice::Other && !asked.contains(&i) && voices[i] == SpanVoice::Over {
                    display.checked(span, line.0, SpanVoice::Other);
                } else {
                    display.checked(span, &[], SpanVoice::Over);
                }
            } else if let Some(k) = checks.iter().position(|(j, ..)| *j == i) {
                // A single low-confidence token stretched across seconds
                // of silence is not evidence that a guest spoke (#24). Keep the
                // conservative authorization veto, but do not assert a speaker.
                let label = if voices[i] == SpanVoice::Other && span.len() == 1
                    && span[0].end_ns.saturating_sub(span[0].start_ns) >= 2_000_000_000
                    && span[0].confidence < 0.7 { SpanVoice::Unclear } else { voices[i] };
                display.checked(span, &ranges[k], label);
            } else {
                display.checked(span, line.0, voices[i]);
            }
        }
        for (((_, half, words, _), (voice, _)), rs) in checks.iter().zip(&verdicts).zip(&ranges) {
            if half.is_some() { display.checked(words, rs, *voice); }
        }
        let tally: Vec<(u64, SpanVoice)> = span_voiced.iter().copied().zip(voices.iter().copied()).collect();
        // How a check got its answer, or why it got none (a label: `heimdall_voice::Miss`), in its record.
        let how = |r: &mut serde_json::Value, a: &PartAnswer| {
            if let Err(m) = &a.scores {
                r["unanswered"] = serde_json::json!(m.name());
            }
            if a.how != "asked" {
                r["reused"] = serde_json::json!(a.how);
            }
        };
        let record = spans.iter().enumerate().map(|(i, s)| {
            let (from, to) = windows[i];
            let mut r = serde_json::json!({"start_ns":s[0].start_ns,"end_ns":s.last().unwrap().end_ns,"judged":[from, to],
                "voiced_s":voiced_in(s, 0, u64::MAX) as f64 / 1e9,"voice":format!("{:?}", voices[i]).to_lowercase(),"user":user[i]});
            if halved[i] {
                r["halves"] = checks.iter().zip(&verdicts).zip(&answers).filter(|(((j, ..), _), _)| *j == i).map(|(((_, p, words, (from, to)), (v, u)), a)| {
                    let mut h = serde_json::json!({"half":if *p == Some(0) { "head" } else { "tail" },"judged":[from, to],
                        "voiced_s":voiced_in(words, 0, u64::MAX) as f64 / 1e9,"voice":format!("{v:?}").to_lowercase(),"user":u});
                    how(&mut h, a);
                    h
                }).collect();
            } else if halves[i].is_some() && long.contains(&i) {
                r["split"] = serde_json::json!("budget");
            }
            if let Some(k) = checks.iter().position(|(j, p, ..)| *j == i && p.is_none()) {
                how(&mut r, &answers[k]);
            }
            r
        }).collect();
        // What the line's next check may take, by its audio: the answers had, never one the whole-line check gave.
        let kept = ranges.into_iter().zip(answers).filter(|(_, a)| a.how != "line").filter_map(|(rs, a)| Some((rs, (a.embedding, a.scores.ok()?)))).collect();
        (spans_verdict_for(&tally, complete, main_voice), serde_json::Value::Array(record), kept)
    }
    /// Each span or half check's scores, or why there are none (`Miss`: too little audio, the encoder busy, down or
    /// cold, its estimate, no answer by `deadline`). Asked as the encoder's optional parts (heimdall_voice.rs
    /// `Encoder::identify_part`): their own queue, behind every whole-line check of either microphone, started only while
    /// they can still be answered by `deadline`, and given up when this returns, so they never hold the encoder past
    /// their line's wait. An answer the whole-line check or the line's earlier check had is taken as it is. A wait past
    /// `short` (a line with more than `SHORT_PARTS` fresh parts) holds only while every part can still be answered: once
    /// one is refused (busy, too short, no encoder) or known unanswered (estimate, cold, timeout, error), the line can
    /// no longer be verified by this check, and the rest are waited for until `short` at most, so late queued work
    /// never holds the line longer than before. Tests without an encoder take a hook.
    fn span_scores(&mut self, asks: Vec<Ask>, device: &str, deadline: std::time::Instant, short: std::time::Instant) -> Vec<PartAnswer> {
        #[cfg(test)]
        if self.heimdall_voice.encoder.is_none() {
            return asks.into_iter().map(|ask| match ask {
                Ask::Line((s, e)) => PartAnswer::new(Ok(s), e, "line"),
                Ask::Kept((e, s)) => PartAnswer::new(Ok(e.as_ref().map_or(s, |e| self.heimdall_voice.mic_scores_on(e, device))), e, "kept"),
                Ask::Pending(part, _) => match part.answer_or_miss(deadline) {
                    Ok(e) => PartAnswer::new(Ok(self.heimdall_voice.mic_scores_on(&e, device)), Some(e), "asked"),
                    Err(m) => PartAnswer::new(Err(m), None, "asked"),
                },
                Ask::Fresh(c) => {
                    self.mic_voices.probe.spans.push(c.clone());
                    if c.len() < heimdall_voice::MIC_MIN_SAMPLES {
                        return PartAnswer::new(Err(Miss::TooShort), None, "asked");
                    }
                    let scores = self.hooks.mic_voice.pop_front().map(|(user, heimdall)| Scores { user, heimdall: heimdall.map(|c| ("test".to_string(), c)), room: None });
                    PartAnswer::new(scores.ok_or(Miss::Unavailable), None, "asked")
                }
            }).collect();
        }
        let encoder = self.heimdall_voice.encoder.clone().filter(|e| e.available());
        // Every fresh part on its way first, then each waited for while the others are still wanted; what is left
        // unanswered is given up together when this returns.
        // Speculative parts can expire before a forced final. Keep only their
        // trimmed clips for one retry under the final's original deadline.
        let mut retries = std::collections::HashMap::new();
        let ways: Vec<std::result::Result<PartAnswer, heimdall_voice::Part>> = asks.into_iter().enumerate().map(|(i, ask)| match ask {
            Ask::Line((s, e)) => Ok(PartAnswer::new(Ok(s), e, "line")),
            Ask::Kept((e, s)) => Ok(PartAnswer::new(Ok(e.as_ref().map_or(s, |e| self.heimdall_voice.mic_scores_on(e, device))), e, "kept")),
            Ask::Pending(part, clip) => {
                retries.insert(i, clip);
                Err(part)
            }
            Ask::Fresh(clip) => match &encoder {
                None => Ok(PartAnswer::new(Err(Miss::Unavailable), None, "asked")),
                Some(_) if clip.len() < heimdall_voice::MIC_MIN_SAMPLES => Ok(PartAnswer::new(Err(Miss::TooShort), None, "asked")),
                Some(encoder) => match encoder.identify_part_until(clip, deadline, short) {
                    Some(part) => Err(part),
                    None => Ok(PartAnswer::new(Err(Miss::Busy), None, "asked")),
                },
            },
        }).collect();
        // Past `short` only while every part can still be answered: the first refused or unanswered one shortens the
        // wait for the rest, on the encoder too (`Part::shorten`), so none starts past what the line still waits.
        let mut by = deadline;
        let shorten = |ways: &[std::result::Result<PartAnswer, heimdall_voice::Part>]| ways.iter().filter_map(|w| w.as_ref().err()).for_each(heimdall_voice::Part::shorten);
        if ways.iter().any(|w| matches!(w, Ok(a) if a.scores.is_err())) {
            by = by.min(short);
            shorten(&ways);
        }
        let mut heard: Vec<Option<std::result::Result<Embedding, Miss>>> = Vec::with_capacity(ways.len());
        for i in 0..ways.len() {
            let mut answer = ways[i].as_ref().err().map(|p| p.answer_or_miss(by));
            if matches!(answer, Some(Err(Miss::Estimate | Miss::Cold))) && std::time::Instant::now() < by {
                if let (Some(encoder), Some(clip)) = (&encoder, retries.remove(&i)) {
                    if matches!(answer, Some(Err(Miss::Cold))) {
                        encoder.warm();
                    }
                    if let Some(part) = encoder.identify_part_until(clip, by, short) {
                        answer = Some(part.answer_or_miss(by));
                    }
                }
            }
            if matches!(answer, Some(Err(_))) && by > short {
                by = short;
                shorten(&ways[i + 1..]);
            }
            heard.push(answer);
        }
        ways.into_iter().zip(heard).map(|h| match h {
            (Ok(answer), _) => answer,
            (Err(_), Some(Ok(e))) => PartAnswer::new(Ok(self.heimdall_voice.mic_scores_on(&e, device)), Some(e), "asked"),
            (Err(_), Some(Err(m))) => PartAnswer::new(Err(m), None, "asked"),
            (Err(_), None) => PartAnswer::new(Err(Miss::Unavailable), None, "asked"),
        }).collect()
    }
    /// ---- Rolling (module docs): a line its capture rolled, judged piece by piece. Its pieces are cut from every word
    /// (`all`, held or not, the echo guard's left-out words included: `line_pieces`), exactly as its capture cut them, and
    /// only then is each piece's left-out echo taken out (`left_out`): a piece of echo only is not judged, one that held
    /// some is judged on its kept words' own audio (`piece_ranges`) and never takes its capture's answer, which heard the
    /// echo too. Each piece on its own audio only: the answer its capture had for its very words, instants and left-out
    /// words (`RollPiece::is`), one still on the encoder waited for within the line's wait, the whole-line check's for the
    /// same instants, or, while the microphone still holds all of that audio, asked now (at most `SPANS_MAX` of these,
    /// the longest; the rest `Over`). A piece the microphone no longer holds in full that no check answered is `Unheld`:
    /// never his. Answers had here join the capture's, so the line's next check asks none of them again. The outcome
    /// (`spans_verdict`) and the evidence. ----
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn mic_voice_pieces(&mut self, display: &mut DisplayWords, source: &str, start: u64, all: &[Word], left_out: &[Word], line: (&[(u64, u64)], Option<&(Scores, Option<Embedding>)>), main_voice: SpanVoice, device: &str, began: std::time::Instant) -> (Option<(&'static str, MicVoice)>, serde_json::Value, bool) {
        let ring = self.audio.get(source).map(|r| (r.start, r.end()));
        let echo = |w: &Word| left_out.iter().any(|x| x.start_ns == w.start_ns && x.end_ns == w.end_ns);
        // Each piece as its capture cut it (`words`: its every word), what the echo guard left out of it (`cuts`), and
        // the words judged (`pieces`: its kept ones).
        let (mut pieces, mut words, mut cuts): (Vec<Vec<Word>>, Vec<Vec<(u64, u64)>>, Vec<Vec<(u64, u64)>>) = (vec![], vec![], vec![]);
        for p in line_pieces(all) {
            let kept: Vec<Word> = p.iter().filter(|w| !echo(*w)).cloned().collect();
            if kept.is_empty() {
                continue;
            }
            let cut: Vec<Word> = p.iter().filter(|w| echo(*w)).cloned().collect();
            words.push(word_times(&p));
            cuts.push(word_times(&cut));
            pieces.push(kept);
        }
        let held: Vec<bool> = pieces.iter().map(|p| ring.is_some_and(|r| p.iter().all(|w| held_word(w, r)))).collect();
        // One piece the microphone holds whole: the whole-line check judged all of it, as on any short line.
        if pieces.len() < 2 && held.iter().all(|h| *h) {
            return (None, serde_json::Value::Null, false);
        }
        let ranges: Vec<Vec<(u64, u64)>> = pieces.iter().map(|p| piece_ranges(p, left_out)).collect();
        let mut voiced: Vec<u64> = pieces.iter().map(|p| voiced_in(p, 0, u64::MAX)).collect();
        // How each piece is had: the whole-line check's very audio, its capture's answer (with its level and whether
        // Heimdall was audible then), its capture's check still on the encoder, asked now, or not at all.
        enum Way {
            Line,
            Rolled(Kept, f32, bool),
            Pending(heimdall_voice::Part, f32, bool),
            Fresh,
            Unheld,
        }
        let mut ways: Vec<Way> = Vec::with_capacity(pieces.len());
        for i in 0..pieces.len() {
            if line.1.is_some() && ranges[i].as_slice() == line.0 {
                ways.push(Way::Line);
                continue;
            }
            let found = self.mic_voices.rolling.get_mut(source).filter(|r| r.start == start).and_then(|r| r.pieces.iter_mut().find(|p| p.is(&ranges[i], &words[i], &cuts[i])));
            ways.push(match found {
                Some(p) => match std::mem::replace(&mut p.state, RollState::Missed(Miss::Timeout)) {
                    RollState::Heard(k) => {
                        p.state = RollState::Heard(k.clone());
                        voiced[i] = voiced[i].min(p.effective_ns);
                        Way::Rolled(k, p.level, p.audible)
                    }
                    // Put back once waited for (below).
                    RollState::Asked(part) => {
                        voiced[i] = voiced[i].min(p.effective_ns);
                        Way::Pending(part, p.level, p.audible)
                    }
                    missed => {
                        p.state = missed;
                        if held[i] { Way::Fresh } else { Way::Unheld }
                    }
                },
                None if held[i] => Way::Fresh,
                None => Way::Unheld,
            });
        }
        // Asked now: the longest `SPANS_MAX` whose audio the microphone holds in full (`held_clip`), in time order; the
        // rest are past the cap, and one whose audio is not all there is unheld.
        let mut candidates: Vec<usize> = (0..pieces.len()).filter(|i| matches!(ways[*i], Way::Fresh)).collect();
        candidates.sort_by_key(|i| (std::cmp::Reverse(voiced[*i]), *i));
        let (mut fresh, mut over, mut clips): (Vec<usize>, Vec<usize>, Vec<(usize, Vec<f32>)>) = (vec![], vec![], vec![]);
        for i in candidates {
            if fresh.len() >= SPANS_MAX {
                over.push(i);
                continue;
            }
            match self.audio.get(source).and_then(|r| held_clip(r, &ranges[i])) {
                Some(mut c) => {
                    let tl = trim_trailing_silence(&c).len();
                    if tl < c.len() {
                        c.truncate(tl);
                        voiced[i] = voiced[i].min(tl as u64 * 62_500);
                    }
                    fresh.push(i);
                    clips.push((i, c));
                }
                None => ways[i] = Way::Unheld,
            }
        }
        clips.sort_unstable_by_key(|(i, _)| *i);
        fresh.sort_unstable();
        let clips: Vec<Vec<f32>> = clips.into_iter().map(|(_, c)| c).collect();
        let levels: Vec<f32> = clips.iter().map(|c| heimdall_voice::rms(c)).collect();
        let pending = ways.iter().filter(|w| matches!(w, Way::Pending(..))).count();
        let work = clips.iter().filter(|c| c.len() >= heimdall_voice::MIC_MIN_SAMPLES).count() + pending;
        // Only a line these checks could still verify waits by its work (`parts_wait`, at most 3.6 s); one that cannot
        // be his (a piece past the cap or unheld) waits the short wait, as `mic_voice_spans`.
        let can_be_his = over.is_empty() && !ways.iter().any(|w| matches!(w, Way::Unheld));
        let short = began + WAIT + PARTS_WAIT;
        let deadline = if can_be_his { began + parts_wait(work) } else { short };
        let answers = self.span_scores(clips.into_iter().map(Ask::Fresh).collect(), device, deadline, short);
        // Its capture's checks still on the encoder: waited for within the same wait, shorter once any part missed.
        let by = if answers.iter().any(|a| a.scores.is_err()) { short.min(deadline) } else { deadline };
        // Each piece's answer (or why none), its level, Heimdall audible when its capture asked it, and how it was had.
        type Got = (std::result::Result<Scores, Miss>, Option<Embedding>, f32, bool, &'static str);
        let mut got: Vec<Option<Got>> = (0..pieces.len()).map(|_| None).collect();
        for ((i, a), level) in fresh.iter().zip(answers).zip(levels) {
            got[*i] = Some((a.scores, a.embedding, level, false, "asked"));
        }
        // What becomes of each capture's check waited for here: answered, still on the encoder, or missed.
        let mut back: Vec<(usize, std::result::Result<RollState, Miss>)> = vec![];
        for (i, way) in ways.into_iter().enumerate() {
            match way {
                Way::Line => {
                    let level = self.audio.get(source).and_then(|r| held_clip(r, &ranges[i])).map_or(0., |c| {
                        let trimmed = trim_trailing_silence(&c);
                        voiced[i] = voiced[i].min(trimmed.len() as u64 * 62_500);
                        heimdall_voice::rms(trimmed)
                    });
                    got[i] = line.1.map(|(s, e)| (Ok(s.clone()), e.clone(), level, false, "line"));
                }
                Way::Rolled((e, s), level, audible) => {
                    let scores = e.as_ref().map_or(s, |e| self.heimdall_voice.mic_scores_on(e, device));
                    got[i] = Some((Ok(scores), e, level, audible, "rolled"));
                }
                Way::Pending(part, level, audible) => {
                    let answer = part.answer_or_miss(by);
                    let (result, state) = match answer {
                        Ok(e) => (Ok((self.heimdall_voice.mic_scores_on(&e, device), e.clone())), Ok(RollState::Heard((Some(e), unscored())))),
                        // Still running: kept on the encoder for the line's next check.
                        Err(Miss::Timeout) => (Err(Miss::Timeout), Ok(RollState::Asked(part))),
                        Err(m) => (Err(m), Err(m)),
                    };
                    back.push((i, state));
                    got[i] = Some(match result {
                        Ok((s, e)) => (Ok(s), Some(e), level, audible, "pending"),
                        Err(m) => (Err(m), None, level, audible, "pending"),
                    });
                }
                Way::Fresh | Way::Unheld => {}
            }
        }
        let now = std::time::Instant::now();
        if let Some(r) = self.mic_voices.rolling.get_mut(source).filter(|r| r.start == start) {
            for (i, state) in back {
                if let Some(p) = r.pieces.iter_mut().find(|p| p.is(&ranges[i], &words[i], &cuts[i])) {
                    match state {
                        Ok(state) => p.state = state,
                        // Counted, and asked again during capture after its backoff (`roll_retry_after`).
                        Err(m) => p.missed(m, now),
                    }
                }
            }
            // What was asked now, for the line's next check (an early send's check, then its final), by exactly the
            // words, instants and left-out words it was asked on.
            for i in &fresh {
                let Some((Ok(s), e, level, _, _)) = &got[*i] else { continue };
                let state = RollState::Heard((e.clone(), s.clone()));
                let room = r.pieces.len() < ROLL_PIECES + SPANS_MAX;
                match r.pieces.iter_mut().find(|p| p.is(&ranges[*i], &words[*i], &cuts[*i])) {
                    Some(p) => {
                        p.state = state;
                        p.level = *level;
                        p.effective_ns = voiced[*i];
                        p.retry_at = None;
                    }
                    None if room => r.pieces.push(RollPiece::new(ranges[*i].clone(), words[*i].clone(), cuts[*i].clone(), *level, voiced[*i], false, state)),
                    None => {}
                }
            }
        }
        // Each piece's standing: its own answer's (`piece_voice`), Heimdall audible around it then or now; audio too
        // short to embed is a fragment; no answer yet is unchecked (asked again), and none ever for speech the
        // microphone no longer holds is unheld.
        let voices: Vec<SpanVoice> = (0..pieces.len()).map(|i| match &got[i] {
            Some((Ok(s), _, level, then, _)) => {
                let (from, to) = extent(&pieces[i]);
                piece_voice(s, voiced[i], *level, *then || !self.tools.speech_policy.played_around(from, to).is_empty())
            }
            Some((Err(Miss::TooShort), ..)) => SpanVoice::Fragment,
            Some((Err(Miss::Timeout), ..)) => SpanVoice::Unchecked,
            Some((Err(_), ..)) if !held[i] => SpanVoice::Unheld,
            Some((Err(_), ..)) => SpanVoice::Unchecked,
            None if over.contains(&i) => SpanVoice::Over,
            None => SpanVoice::Unheld,
        }).collect();
        for ((piece, rs), voice) in pieces.iter().zip(&ranges).zip(&voices) {
            display.checked(piece, rs, *voice);
        }
        let record: Vec<serde_json::Value> = (0..pieces.len()).map(|i| {
            let (from, to) = extent(&pieces[i]);
            let mut r = serde_json::json!({"start_ns":from,"end_ns":to,"voiced_s":voiced[i] as f64 / 1e9,"held":held[i],
                "voice":format!("{:?}", voices[i]).to_lowercase()});
            if !cuts[i].is_empty() {
                r["echo_words"] = serde_json::json!(cuts[i].len());
            }
            if let Some((answer, _, _, _, how)) = &got[i] {
                r["how"] = serde_json::json!(how);
                match answer {
                    Ok(s) => r["user"] = serde_json::json!(s.user),
                    Err(m) => r["unanswered"] = serde_json::json!(m.name()),
                }
            }
            r
        }).collect();
        let count = |how: &str| got.iter().filter(|g| g.as_ref().is_some_and(|g| g.4 == how)).count();
        let summary = serde_json::json!({"pieces":record,"rolled":count("rolled"),"pending":count("pending"),"asked":count("asked"),
            "line":count("line"),"over":over.len()});
        let tally: Vec<(u64, SpanVoice)> = voiced.iter().copied().zip(voices.iter().copied()).collect();
        let outstanding = voices.iter().any(|v| matches!(v, SpanVoice::Over | SpanVoice::Unchecked));
        (spans_verdict_for(&tally, true, main_voice), summary, outstanding)
    }
    /// ---- Rolling (module docs): while a line goes on, ask the encoder about each piece of it no later word can
    /// change (`stable_pieces` over the words the recognizer has committed) while the microphone still holds all of its
    /// audio (`held_clip`), oldest first, at most `ROLL_INFLIGHT` at once and `ROLL_PIECES` an utterance, on the
    /// encoder's lowest queue (behind every finished line's check). A piece that missed is asked again only once its
    /// backoff has passed (`RollPiece::due`, `roll_retry_after`), and never once its audio is gone. Never waits: answers
    /// are collected as audio arrives (`mic_voice_roll_poll`). Only on a microphone his identified print judges span by
    /// span (`spans_judged`), and only for the utterance open on it now: another one's are given up first, and nothing
    /// is asked once it is over. Nothing here is a verdict, wakes or sends: the line's check judges. ----
    pub(super) fn mic_voice_roll(&mut self, source: &str) {
        let Some(start) = self.active.get(source).map(|u| u.start).filter(|_| self.spans_judged(source)) else {
            self.mic_voice_roll_end(source);
            return;
        };
        if self.mic_voices.rolling.get(source).is_some_and(|r| r.start != start) {
            self.mic_voice_roll_end(source);
        }
        let pieces = self.active.get(source).map(|u| stable_pieces(&u.prefix)).unwrap_or_default();
        self.mic_voice_roll_pieces(source, start, &pieces);
    }
    fn mic_voice_roll_pieces(&mut self, source: &str, start: u64, pieces: &[Vec<Word>]) {
        if pieces.is_empty() {
            return;
        }
        let Some(encoder) = self.heimdall_voice.encoder.clone().filter(|e| e.available()) else { return };
        let Some(ring) = self.audio.get(source).map(|r| (r.start, r.end())) else { return };
        let now = std::time::Instant::now();
        let rolling = self.mic_voices.rolling.entry(source.to_owned()).or_insert_with(|| Rolling::new(start));
        // A cold helper's skip: warmed before anything is asked again (its piece waits `ROLL_COLD` at least).
        if rolling.collect(now).1 {
            encoder.warm();
        }
        rolling.more = false;
        rolling.next_round = Some(now + ROLL_ROUND);
        let mut room = ROLL_INFLIGHT.saturating_sub(rolling.in_flight());
        for piece in pieces {
            let ranges = piece_ranges(piece, &[]);
            let words = word_times(piece);
            let known = rolling.pieces.iter().position(|p| p.is(&ranges, &words, &[]));
            match known {
                // Heard, on the encoder, waiting out its backoff, or asked no more.
                Some(i) if !rolling.pieces[i].due(now) => continue,
                None if rolling.pieces.len() >= ROLL_PIECES => break,
                _ => {}
            }
            // Its audio is gone, in part or all (or never came): never asked again; the line's check finds it unheld.
            let clip = if piece.iter().all(|w| held_word(w, ring)) { self.audio.get(source).and_then(|r| held_clip(r, &ranges)) } else { None };
            let mut clip = match clip {
                Some(c) => c,
                None => {
                    if let Some(i) = known {
                        rolling.pieces[i].retry_at = None;
                    }
                    continue;
                }
            };
            let tl = trim_trailing_silence(&clip).len();
            if tl < clip.len() {
                clip.truncate(tl);
            }
            if room == 0 {
                rolling.more = true;
                break;
            }
            let level = heimdall_voice::rms(&clip);
            let (lo, hi) = extent(piece);
            let audible = !self.tools.speech_policy.played_around(lo, hi).is_empty();
            let state = if clip.len() < heimdall_voice::MIC_MIN_SAMPLES {
                RollState::Missed(Miss::TooShort)
            } else {
                match encoder.identify_rolling(clip, now + ROLL_BY) {
                    Some(part) => {
                        room -= 1;
                        RollState::Asked(part)
                    }
                    // No room on the encoder: asked on a later round (nothing was asked, so no miss is counted).
                    None => {
                        rolling.more = true;
                        break;
                    }
                }
            };
            match known {
                Some(i) => {
                    let p = &mut rolling.pieces[i];
                    p.state = state;
                    p.retry_at = None;
                    p.level = level;
                    p.effective_ns = tl as u64 * 62_500;
                    p.audible |= audible;
                }
                None => rolling.pieces.push(RollPiece::new(ranges, words, vec![], level, tl as u64 * 62_500, audible, state)),
            }
        }
    }
    /// Rolling: as the microphone's audio arrives, takes the encoder's answers (never waiting), warms a helper found
    /// cold at once, and asks again when an answer freed a place, or, at most every `ROLL_ROUND`, when a piece still
    /// waits for room or its retry is due. Also fires proactive mid-speech prefetch every 3 s of ongoing speech so
    /// speaker verification overlaps speech rather than blocking after `voice_end`. Answers for an utterance no longer
    /// open are given up, never acted on.
    pub(super) fn mic_voice_roll_poll(&mut self, source: &str) {
        let now = std::time::Instant::now();
        let open = self.active.get(source).map(|u| u.start);
        // Proactive mid-speech voice ID prefetch once an unrolled utterance reaches 2.5 s of speech,
        // overlapping speaker verification with speech without preempting rolling piece checks on long turns.
        if !self.replay
            && self.voice_judged(source)
            && self.heimdall_voice.user.ready()
            && !self.mic_voices.rolling.contains_key(source)
        {
            if let Some(start) = open {
                if let Some(ring_end) = self.audio.get(source).map(|r| r.end()) {
                    const SPEC_MIN_NS: u64 = 3_500_000_000;
                    let already_fired = self
                        .mic_voices
                        .speculative_end
                        .get(source)
                        .is_some_and(|&(s, _)| s == start);
                    if !already_fired
                        && ring_end.saturating_sub(start) >= SPEC_MIN_NS
                        && ring_end.saturating_sub(start) <= WINDOW_NS + 1_000_000_000
                    {
                        self.mic_voice_prefetch(source, ring_end);
                    }
                }
            }
        }
        let Some(r) = self.mic_voices.rolling.get_mut(source) else { return };
        if open != Some(r.start) {
            self.mic_voice_roll_end(source);
            return;
        }
        let (answered, cold) = r.collect(now);
        let round = r.next_round.is_none_or(|t| t <= now) && (r.more || r.retry_due(now));
        if round {
            // The next round no sooner, even when this one finds the encoder out or the audio gone.
            r.next_round = Some(now + ROLL_ROUND);
        }
        if cold {
            self.warm_voice_check();
        }
        if answered || round {
            self.mic_voice_roll(source);
        }
    }
    /// Rolling: the utterance on `source` is over (its final, a gap, the source closed, another began): everything its
    /// capture asked is given up (the encoder never starts what is still queued) and nothing it heard is kept.
    pub(super) fn mic_voice_roll_end(&mut self, source: &str) {
        self.mic_voices.rolling.remove(source);
        self.mic_voices.speculative_end.remove(source);
        self.mic_voices.pending_spans.retain(|(s, ..), _| s != source);
        self.mic_voices.pending_exact_words.remove(source);
    }
    /// ---- Recovery (live 14 Dec 23:50:39.999 and 40.517: an early send's check and its final each asked a long line's
    /// whole-line check and head again, and its tail never ran). A check left incomplete (`span_unchecked`) on a line the
    /// microphone holds whole keeps, by their exact audio, the answers it had (the whole-line check's, asked on exactly
    /// that clip, and each part's) for the same line's next check, which takes those and asks only what is missing.
    /// Nothing is asked in the background and nothing waits on the encoder for it; what is kept is given up once the
    /// line is settled or another line on the microphone is judged, at most `ANSWERS_KEPT` in all. Nothing here is a
    /// verdict: the next check judges every span again, with its own words, echo and wait. ----
    fn keep_for_next_check(&mut self, source: &str, start: u64, line: (Vec<(u64, u64)>, Option<(Scores, Option<Embedding>)>), parts: Vec<(Vec<(u64, u64)>, Kept)>) {
        let mut kept = parts;
        if let (ranges, Some((s, e))) = line {
            kept.insert(0, (ranges, (e, s)));
        }
        for (ranges, k) in kept {
            self.mic_voices.answers.retain(|((s, at, r), _)| !(s == source && *at == start && *r == ranges));
            self.mic_voices.answers.push_back(((source.to_owned(), start, ranges), k));
        }
        while self.mic_voices.answers.len() > ANSWERS_KEPT {
            self.mic_voices.answers.pop_front();
        }
    }
    /// The whole-line check's answer this line's earlier check kept for these very instants, scored now.
    fn kept_line(&self, source: &str, start: u64, ranges: &[(u64, u64)], device: &str) -> Option<(Scores, Option<Embedding>)> {
        self.mic_voices.answers.iter().find(|((s, at, r), _)| s == source && *at == start && r.as_slice() == ranges).map(|(_, (e, scores))| {
            (e.as_ref().map_or_else(|| scores.clone(), |e| self.heimdall_voice.mic_scores_on(e, device)), e.clone())
        })
    }
    /// What this line's earlier check kept for these very instants, taken (kept again if this check is incomplete too).
    fn take_kept(&mut self, source: &str, start: u64, ranges: &[(u64, u64)]) -> Option<Kept> {
        let i = self.mic_voices.answers.iter().position(|((s, at, r), _)| s == source && *at == start && r.as_slice() == ranges)?;
        self.mic_voices.answers.remove(i).map(|(_, k)| k)
    }
    /// The judged audio's scores, or why there are none by `deadline`.
    fn mic_voice_scores(&mut self, clip: Option<Vec<f32>>, prefetched: Option<crossbeam_channel::Receiver<Result<Embedding>>>, device: String, deadline: std::time::Instant) -> std::result::Result<(Scores, Option<Embedding>), &'static str> {
        #[cfg(test)]
        {
            let _ = deadline;
            let offered = prefetched.is_some();
            self.mic_voices.probe.asked.push((clip.clone(), offered));
            if self.mic_voices.probe.audio_checked && !offered {
                let audio = clip.ok_or("no_audio")?;
                if audio.len() < heimdall_voice::MIC_MIN_SAMPLES {
                    return Err("too_short");
                }
            }
            if self.mic_voices.probe.late > 0 {
                self.mic_voices.probe.late -= 1;
                self.mic_voices.late = Some(prefetched.unwrap_or_else(|| crossbeam_channel::bounded(1).1));
                return Err("late");
            }
            // The utterance's voice as an embedding, scored against the real print like the live path (pub1204).
            if let Some(e) = self.hooks.mic_heard.pop_front() {
                return Ok((self.heimdall_voice.mic_scores_on(&e, &device), Some(e)));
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
            match rx.recv_deadline(deadline) {
                Ok(Ok(e)) => Ok((self.heimdall_voice.mic_scores_on(&e, &device), Some(e))),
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
    /// A `Toby` verdict on utterance `id` covered its words through `end` (an early send's check, or its final's).
    fn note_toby_reach(&mut self, id: &str, end: u64) {
        if id.is_empty() {
            return;
        }
        let end = self.toby_reach(id).map_or(end, |was| was.max(end));
        self.mic_voices.toby_reach.retain(|(k, _)| k != id);
        self.mic_voices.toby_reach.push_back((id.to_owned(), end));
        while self.mic_voices.toby_reach.len() > KEPT {
            self.mic_voices.toby_reach.pop_front();
        }
    }
    /// The latest word end a `Toby` verdict on utterance `id` covered, if any check called it his.
    pub(super) fn toby_reach(&self, id: &str) -> Option<u64> {
        self.mic_voices.toby_reach.iter().rev().find(|(k, _)| k == id).map(|(_, e)| *e)
    }
    pub(super) fn note_verified(&mut self, id: &str) {
        if self.mic_voices.verified.iter().any(|k| k == id) { return }
        self.mic_voices.verified.push_back(id.to_owned());
        while self.mic_voices.verified.len() > KEPT {
            self.mic_voices.verified.pop_front();
        }
        self.revoke_indexing_sleep_once(id);
    }
    /// ---- The indexing sleep (embeddings.rs `revoke_indexing_sleep`; independent review 14 Dec: indexing must stop
    /// when Toby comes back even if his print fails him or has not identified him yet) ----
    /// Live speech on the Mac's primary microphone or his paired iPhone's says someone is up at his Mac, so the sleep is
    /// revoked as soon as the line is judged (an early send's check or its final), whatever the verdict says about
    /// authority: his verified voice, no verdict at all (too short, the encoder busy or down, late, the audio gone, a
    /// print not yet identified) and another voice alike. Nothing about the line changes: it wakes, sends and counts as
    /// before. Not when it is the Mac's own output heard back, as far as that can be told: Heimdall's own voice, the
    /// apps' words or sound played through the speakers (pipeline/playback.rs, playback_echo.rs), a voice not his while
    /// Heimdall or an app was audible around it (only his verified voice is told apart from that playback). Never a
    /// replay or the public edition; other sources (apps, calls, secondary microphones) never reach here. Limits: a
    /// voice in the room that the Mac did not play (a TV) is speech like any other; the wake sound is never judged.
    fn speech_revokes_indexing_sleep(&mut self, source: &str, utterance: &str, all: &[Word], heard: &Heard, heimdall_audible: bool) {
        if !self.live_for_indexing_sleep() || all.is_empty() || !self.voice_judged(source) {
            return;
        }
        match heard.voice {
            MicVoice::Heimdall => return,
            MicVoice::Owner => {}
            MicVoice::Unknown | MicVoice::Unverified if heimdall_audible || heard.reason == "app_audible" => return,
            MicVoice::Unknown | MicVoice::Unverified => {}
        }
        if self.playback_on_mic(source, all) || self.line_is_playback(source, utterance, all, Some(heard.voice)).is_some() {
            return;
        }
        self.revoke_indexing_sleep_once(utterance);
    }
    /// The personal edition's live pipeline: never the public edition or a replay. The test rigs are replays; a test
    /// marks one live (`Probe::live`), its data a temporary folder.
    fn live_for_indexing_sleep(&self) -> bool {
        #[cfg(test)]
        let live = !self.replay || self.mic_voices.probe.live;
        #[cfg(not(test))]
        let live = !self.replay;
        live && !cfg!(feature = "public")
    }
    /// Revokes the indexing sleep for line `id` (an empty id is a line not yet numbered: always), at most once per line:
    /// the early send's check, the final's and the verified mark of one line revoke once. Nothing is ever granted here.
    fn revoke_indexing_sleep_once(&mut self, id: &str) {
        if !self.live_for_indexing_sleep() {
            return;
        }
        if !id.is_empty() {
            if self.mic_voices.revoked_lines.iter().any(|k| k == id) {
                return;
            }
            self.mic_voices.revoked_lines.push_back(id.to_owned());
            while self.mic_voices.revoked_lines.len() > KEPT {
                self.mic_voices.revoked_lines.pop_front();
            }
        }
        #[cfg(test)]
        self.mic_voices.probe.revoked.push(self.data.clone());
        crate::embeddings::revoke_indexing_sleep(&self.data);
    }
    /// Night 1130: a line another check called not his is not verified either (the Mac's verdict on a phone line).
    pub(super) fn mic_voices_unverify(&mut self, id: &str) { self.mic_voices.verified.retain(|k| k != id); }
    pub(super) fn voice_verified(&self, id: &str) -> bool { self.mic_voices.verified.iter().any(|k| k == id) }
    pub(super) fn line_voice(&self, id: &str) -> Option<&Line> {
        self.mic_voices.lines.iter().rev().find(|(k, _)| k == id).map(|(_, l)| l)
    }
    /// The line `id` on `source` is Toby's own, with his authority: his microphone, his voice as his print verified
    /// it (night 1130, module docs), and not a voice that is not his (another voice, or a person in the room he listens
    /// to: their words wake like his but never count as his, room_voice.rs).
    pub(super) fn toby_line(&self, source: &str, id: &str) -> bool {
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
    pub(super) fn like_toby(&self, source: &str, id: &str) -> bool {
        self.toby_line(source, id) || matches!(self.line_voice(id), Some(Line::Guest(_)))
    }
}

#[cfg(test)]
#[test]
fn dec16_rolled_display_preserves_checked_pieces_only() {
    // Archived 23:31:50 verdict order, one synthetic word per piece.
    // These are historical decisions, not speaker truth.
    let mut heard = Heard::unverified("span_unclear");
    let mut words = vec![];
    for i in 0..172u64 {
        let voice = match i {
            4 => SpanVoice::Unclear,
            6 | 94 | 132 | 133 => SpanVoice::Unheld,
            161..=165 | 168 => SpanVoice::Over,
            _ => SpanVoice::His,
        };
        let w = Word { text: "word".into(), start_ns: i*2, end_ns: i*2+1, confidence: 1. };
        heard.display.checked(std::slice::from_ref(&w), &[(w.start_ns,w.end_ns)], voice);
        words.push(w);
    }
    let runs = heard.display_runs(&words).unwrap();
    assert_eq!(runs.iter().filter(|r| r.speaker == "User").map(|r| r.words.len()).sum::<usize>(), 161);
    assert_eq!(runs.iter().filter(|r| r.speaker == super::mic_label::UNVERIFIED).map(|r| r.words.len()).sum::<usize>(), 11);
    assert!(matches!(heard.voice, MicVoice::Unverified) && !heard.codable);
}
