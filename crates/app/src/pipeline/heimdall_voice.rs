//! Heimdall knows its own voice: "only when it can hear itself … Do you correctly see
//! yourself as yourself?" and "Whenever I switch to a different voice, before we use it, generate a couple of lines in
//! the background with no audio, run them through speaker recognition, and associate those voices with yourself."
//!
//! - **Enrolment.** Each voice that can speak now (the chosen one, and Phonon S, the lighter voice that takes a
//!   sentence Jarvis cannot say) renders `LINES` silently, never played, at low priority while Heimdall is silent and
//!   Toby is not talking, with Speaking on. Nothing is loaded or reloaded into the app's voices for it: Jarvis and
//!   Phonon S only while already loaded. Each line is
//!   embedded by the speaker encoder as rendered, at Toby's speed, and through a simulated
//!   speaker-to-microphone path (`room_path`: speaker band, a small room, the echo's level and the room's noise), and
//!   kept in `speakers.json` (`EnrollmentStore::heimdall`, keyed by the voice's sample key). A voice is enrolled
//!   once; a new voice, or a new `RECIPE`, enrols again.
//! - **The check.** While Heimdall speaks through speakers, the barge-in embeds the microphone's last
//!   `WINDOW_NS` every `STEP_NS` and compares it with those profiles (`judge`): Heimdall's voice and anything
//!   unsure keep it talking; only a confident other voice goes on to the words and the decider (pipeline/barge_in.rs).
//! - **Measured** on the 24 Oct 13:34–13:38 archive (MacBook speakers, Shure MV7i; replies played back from the
//!   app's own tap as the profile, leave-one-reply-out): 1.5 s echo windows scored 0.53–0.87 against Heimdall's
//!   voice, Toby's own speech −0.02–0.26. `HEIMDALL_MIN` and `OTHER_MAX` sit in that gap. With profiles enrolled
//!   from silent renders (`tests/heimdall_voice_replay.rs`) the five replies' echo windows scored 0.525 or more.
//!
//! - **The user's voice** (decision 31, 28 Oct 20:33): barge-in stops Heimdall only on speech that speaker ID
//!   confidently matches to the user. His profile (`UserVoice`, `user-voice.json` in Heimdall's data folder) is learned
//!   from his own primary-microphone turns that woke Heimdall outside calls while Heimdall was silent: each turn's
//!   middle six seconds, embedded by the same encoder, at most `USER_MAX_SAMPLES`, redundant samples evicted first. It is used once it holds
//!   `USER_MIN_SAMPLES`; a turn that matches fewer than half of them (not him) is not added.
//!
//! The encoder runs alone in the bundled speaker helper (`speakers::call::EncoderHelper`, CPU, about 50 MB of
//! weights), started on first use and ended after `IDLE` without work. It takes barge-in checks first, then whole
//! microphone utterances, then parts of lines (mic_voice.rs span checks: their own queue, never started once their
//! line has stopped waiting), then pieces of a line still being spoken (mic_voice.rs rolling checks: their own queue of
//! `ROLLING`, behind every part), then enrolment.
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use speakers::{embedding::Embedding, identity::HeimdallVoice};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

/// How much of the microphone one check reads: the newest audio, so Toby starting over the echo fills it quickly.
pub(crate) const WINDOW_NS: u64 = 1_500_000_000;
/// One check every half second while the speech goes on.
pub(crate) const STEP_NS: u64 = 500_000_000;
/// At or above: Heimdall's own voice.
pub(crate) const HEIMDALL_MIN: f32 = 0.45;
/// Below: confidently another voice (Toby or a real person in the room). Between the two: unsure, never a cut.
pub(crate) const OTHER_MAX: f32 = 0.40;
/// At or above, against the user's profile: his voice (`user_verdict`). Measured 29 Oct on real archive audio (1.5 s
/// windows louder than RMS 0.01, profile from 12 of his other wakes; `lab/barge-voice/user-scores`): his own speech
/// p5 0.60 / median 0.77; Heimdall's echo at most 0.31; ten Discord guests p95 0.39; media p95 0.41.
pub(crate) const USER_MIN: f32 = 0.60;
/// His score must also beat Heimdall's by this much: his words over Heimdall's echo, never the echo alone.
pub(crate) const USER_MARGIN: f32 = 0.10;
/// Windows in a row that must be his before Heimdall stops. With `USER_MIN` and two windows the measurement had no
/// echo stop, 0.7% of guest utterances and 6.7% of media clips, and a median 1.04 s from his first word (one window:
/// 0.76 s, but guests 4%).
pub(crate) const USER_WINDOWS: u32 = 2;
/// `USER_MIN` for a window on his own headset microphone (`headset_device`: AirPods, Beats) while Heimdall plays in
/// the headphones (bug note 2026-11-13T13-23-33: he talked over a long reply on his AirPods for five seconds and it
/// went on). There his voice comes through the headset's own voice processing and scores lower on short windows,
/// while nothing else reaches that microphone: Heimdall's voice is in his ears, not in the room (his echo scored
/// 0.07-0.31 there), and so is any call or video. Measured on the archive (13 Nov, every barge-in since 9 Nov, 79
/// talk-overs): at 13:22 his AirPods windows scored 0.46 0.55 0.51 0.61 0.60 0.49 (the whole line 0.69, his) and
/// two in a row at 0.60 never came; at 0.50 the stop comes at the fourth window. No talk-over that was not his scored
/// above 0.38, and the 29 Oct measurement put guests' windows at p95 0.39 and media at p95 0.41. The margin over
/// Heimdall's score and the two windows in a row stay.
pub(crate) const HEADSET_USER_MIN: f32 = 0.50;
/// His own headset (AirPods, Beats), by the microphone's name: a close microphone worn by him (`HEADSET_USER_MIN`).
/// An iPhone's microphone is personal (`personal_device`) but not worn, so it keeps `USER_MIN`.
pub(crate) fn headset_device(label: &str) -> bool {
    let l = label.to_lowercase();
    ["airpods", "beats"].iter().any(|k| l.contains(k))
}
/// A window quieter than this is not speech and is never scored: near-silent windows on his microphone score like him
/// (about 0.7) against a profile that carries that microphone's noise floor. 0.01 was the measurement's speech gate.
pub(crate) const SPEECH_RMS: f32 = 0.0095;
/// Root mean square of a window.
pub(crate) fn rms(x: &[f32]) -> f32 {
    (x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32).sqrt()
}
/// The user's profile is used from this many samples on.
pub(crate) const USER_MIN_SAMPLES: usize = 3;
/// At most this many samples are kept; the oldest leaves first.
pub(crate) const USER_MAX_SAMPLES: usize = 16;
/// A new sample joins only if it matches at least half of those kept this well (the speaker model's calibrated
/// same-speaker threshold for 6-second windows, `speakers.json`), so one stray sample can never admit another voice.
pub(crate) const USER_JOIN: f32 = 0.455;
/// Supported samples his print does not fit that must all agree with each other before they become a set of his
/// voice on that microphone (`UserVoice`); misfits that do not agree (guests, the room) never do.
pub(crate) const USER_RESTART: usize = 5;
pub(crate) const USER_FILE: &str = "user-voice.json";
pub(crate) const USER_RECIPE: &str = "user-voice-v1;wakes;middle-6s";

/// The user's own voice, learned from his wakes (module docs).
///
/// Speaker identity across microphones (Toby, 12 Nov ~08:15 and ~08:25: "microphones really change the voice", and "I
/// should also be an exception… I should have much tighter tolerance, or maybe we can just keep it as it is"). His print
/// keeps today's tolerance and is never widened on voice alone:
/// - A sample joins his print only inside it: it matches at least half of the kept samples and also his first ones
///   (`anchors`), so samples that each fit the newest ones cannot walk the print away from him.
/// - A line is scored against his print and the set of the microphone it was heard on, never another microphone's.
/// - A microphone his print does not fit gets a set of its own (`devices`, keyed by the microphone's name) only from
///   lines with support besides the voice (`Support::Addressed`: he addressed Heimdall by name, the decider sent it,
///   outside calls, Heimdall silent, no app talking) that agree with each other: `USER_DEVICE_START` of them on his
///   own headset or phone (`personal_device`), `USER_RESTART` on any other microphone. Such a set never replaces his
///   print (until 12 Nov, five agreeing misfits replaced it whole).
/// - Lines with no support never count toward anything.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct UserVoice {
    pub(crate) embeddings: Vec<Embedding>,
    #[serde(default)]
    pub(crate) recipe: String,
    #[serde(default)]
    pub(crate) updated_ms: u64,
    /// Recent samples with support that fit no set, by microphone (`USER_RESTART`). Older files kept them here
    /// without a microphone; they are dropped on load.
    #[serde(default, skip_serializing)]
    pub(crate) rejected: Vec<Embedding>,
    /// His first samples (Setup's phrase, or the first `USER_MIN_SAMPLES` wakes): every later sample must match them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) anchors: Vec<Embedding>,
    /// Sets of his voice on other microphones, by the microphone's name.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(crate) devices: std::collections::BTreeMap<String, DeviceVoice>,
    /// When the print first verified a line as the user's (unix ms; 0: not yet, so the print has no authority yet:
    /// `identified`). None only in a file from before 4 Dec, which `load` settles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) identified_ms: Option<u64>,
}
/// His voice on one microphone his print does not fit (`UserVoice`).
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct DeviceVoice {
    #[serde(default)]
    pub(crate) embeddings: Vec<Embedding>,
    /// Supported samples that fit nothing yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) rejected: Vec<Embedding>,
    /// When each of `rejected` was held (ms), so each ages on its own (`USER_HELD_FOR_MS`). A file without them drops
    /// its held samples on load.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) rejected_ms: Vec<u64>,
    #[serde(default)]
    pub(crate) updated_ms: u64,
}
/// What besides his voice says a sample is his (`UserVoice`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Support {
    /// Nothing but the voice (and the decider): it may join his print from inside, nothing more.
    Voice,
    /// He addressed Heimdall by name and the decider sent it, outside calls, Heimdall silent, no app talking.
    Addressed,
}
/// How a sample of his voice came (`Pipeline::user_voice_heard`).
#[derive(Clone, Debug)]
pub(crate) enum Sample {
    /// Setup's phrase (`UserVoice::enrol`).
    Setup,
    /// A wake of his on microphone `device` (`UserVoice::add_on`).
    Wake { device: String, support: Support },
    /// A supported line his print did not match (`UserVoice::misfit`).
    Held { device: String },
}
/// Agreeing supported samples that start a set for his own headset or phone.
pub(crate) const USER_DEVICE_START: usize = 3;
/// Held lines older than this no longer count toward a microphone's set, each by its own age (review of the night pass,
/// 13 Nov, non-blocker 3: the age was the gap since the last held line, so five lines over months still counted).
pub(crate) const USER_HELD_FOR_MS: u64 = 7 * 24 * 3600_000;
/// A held line counts toward a microphone's set only when it scores at least this against one of his first samples
/// (`anchors`). Review of the night pass (13 Nov, non-blocker 3: a guest saying "Heimdall" five times on the Shure
/// could become Toby there). Measured by lane I on 12 Nov (lane-i-identity.md): playback voices scored 0.15–0.29
/// against his print and his own lines have a 5th percentile of 0.60, so 0.30 keeps every measured playback voice and
/// part of other people out while his own voice on a microphone that costs him up to 0.30 still gets a set.
pub(crate) const USER_HELD_FLOOR: f32 = 0.30;
/// Microphones at most kept besides his print.
pub(crate) const USER_DEVICES: usize = 4;
/// His own headset or phone, by the microphone's name (AirPods, Beats, an iPhone's microphone): the device is part of
/// the support.
pub(crate) fn personal_device(label: &str) -> bool {
    let l = label.to_lowercase();
    // EarPods (pub1204): Foster's call on 3 Dec was on his "EarPods Microphone", a headset of his own like AirPods.
    ["airpods", "earpods", "beats", "iphone"].iter().any(|k| l.contains(k))
}
fn fits(set: &[Embedding], e: &Embedding) -> bool {
    2 * set.iter().filter(|k| k.cosine(e) >= USER_JOIN).count() >= set.len()
}
impl UserVoice {
    pub(crate) fn load(path: &std::path::Path) -> Self {
        let mut v = std::fs::read(path).ok().and_then(|b| serde_json::from_slice::<Self>(&b).ok()).filter(|v| v.recipe == USER_RECIPE).unwrap_or_default();
        v.rejected.clear();
        for d in v.devices.values_mut() {
            if d.rejected_ms.len() != d.rejected.len() {
                // Held before each had its own time: their ages are unknown, so they no longer count.
                d.rejected.clear();
                d.rejected_ms.clear();
            }
        }
        if v.anchors.is_empty() && v.ready() {
            // A print from before anchors: its oldest kept samples (measured 12 Nov: all 16 kept match its oldest three
            // at 0.60 or more).
            v.anchors = v.embeddings[..USER_MIN_SAMPLES].to_vec();
        }
        if v.identified_ms.is_none() {
            // A file from before 4 Dec. Setup's phrase alone (one sample, copied) has not shown it matches yet. In the
            // public edition no print has ever had authority before (alpha.2 let unverified lines wake; the VM update
            // test of 4 Dec, run-b-1204: after alpha.2 → 0.2.0 the enrolled tester's "Heimdall, what time is it?" no
            // longer woke, while a fresh 0.2.0 did), so it starts unidentified and the new build's first verified line
            // identifies the user. The owner's own print, learned from wakes and verifying him since 30 Nov, keeps it.
            let setup_only = v.embeddings.iter().all(|e| v.embeddings.first().is_some_and(|f| f.cosine(e) >= 0.9999)) && v.devices.is_empty();
            let learned = v.ready() && !setup_only && !cfg!(feature = "public");
            v.identified_ms = Some(if learned { v.updated_ms.max(1) } else { 0 });
        }
        v
    }
    pub(crate) fn save(&self, path: &std::path::Path) -> Result<()> {
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(self)?)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
    pub(crate) fn ready(&self) -> bool {
        self.embeddings.len() >= USER_MIN_SAMPLES
    }
    /// The print has identified the user's voice: it is ready and has verified at least one of their lines (Toby,
    /// 4 Dec 10:35: "brand new user, first of all it should be yes until your voice is identified"). Until then every
    /// voice on their microphone is theirs, as before any print (mic_voice.rs `voice_identity_on`): Foster's print from
    /// Setup never matched his voice on his EarPods on 3 Dec, so it called him Unknown and nothing he said woke Kuzya.
    pub(crate) fn identified(&self) -> bool {
        self.ready() && self.identified_ms.is_some_and(|t| t > 0)
    }
    /// A line was verified as the user's (a `Toby` verdict): the print has identified them. True the first time.
    pub(crate) fn identify(&mut self, now_ms: u64) -> bool {
        if !self.ready() || self.identified() {
            return false;
        }
        self.identified_ms = Some(now_ms.max(1));
        true
    }
    /// Setup's phrase as the user's whole profile (Toby, 5 Nov 09:44): ready at once, refined by later samples (`add`).
    /// It is his own confirmation, so it starts everything again, other microphones' sets included.
    pub(crate) fn enrol(&mut self, e: Embedding, now_ms: u64) {
        self.recipe = USER_RECIPE.into();
        self.rejected.clear();
        self.devices.clear();
        self.anchors = vec![e.clone()];
        self.embeddings = vec![e; USER_MIN_SAMPLES];
        self.updated_ms = now_ms;
        // Not yet shown to match the user on the microphone they use (Foster, 3 Dec): their first verified line is.
        self.identified_ms = Some(0);
    }
    /// His score on his print alone (the barge-in, and any microphone without a set of its own).
    #[cfg(test)]
    pub(crate) fn similarity(&self, query: &Embedding) -> Option<f32> {
        self.similarity_on(query, "")
    }
    /// His score for a line heard on microphone `device`: his print, and that microphone's own set when it is ready
    /// (review 12 Nov: never another microphone's set, so a set learned on one microphone cannot speak for him on all).
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) fn similarity_on(&self, query: &Embedding, device: &str) -> Option<f32> {
        let best = |v: &[Embedding]| query.supported_cosine(v, MIC_OTHER_MAX).unwrap_or(f32::NEG_INFINITY);
        self.ready().then(|| {
            let own = self.devices.get(device.trim()).filter(|d| !device.trim().is_empty() && d.embeddings.len() >= USER_MIN_SAMPLES);
            own.map_or(f32::NEG_INFINITY, |d| best(&d.embeddings)).max(best(&self.embeddings)).max(best(&self.anchors))
        })
    }
    /// Adds one sample of his voice with no support but the voice (`add_on`).
    #[cfg(test)]
    pub(crate) fn add(&mut self, e: Embedding, now_ms: u64) -> bool {
        self.add_on(e, now_ms, "", Support::Voice)
    }
    /// Adds one sample of his voice heard on microphone `device`. Returns whether it was kept. Before his print is
    /// ready, the first samples must agree with each other (a misfit starts it again from the newest). Then a sample
    /// joins his print when it fits it (half of the kept ones) and his first samples; otherwise it joins `device`'s
    /// set when it fits that; otherwise, with `Support::Addressed`, it counts toward starting `device`'s set.
    pub(crate) fn add_on(&mut self, e: Embedding, now_ms: u64, device: &str, support: Support) -> bool {
        self.recipe = USER_RECIPE.into();
        if !self.ready() {
            if !self.embeddings.is_empty() && !fits(&self.embeddings, &e) {
                self.embeddings.clear();
            }
            self.embeddings.push(e);
            if self.ready() {
                self.anchors = self.embeddings.clone();
            }
            self.updated_ms = now_ms;
            return true;
        }
        let anchored = fits(&self.anchors, &e) && (!self.identified()
            || [&self.anchors, &self.embeddings].iter().any(|bank|
                e.supported_cosine(bank, MIC_OTHER_MAX).is_some_and(|score| score >= MIC_PROFILE_MIN)));
        if anchored && fits(&self.embeddings, &e) {
            // Preserve a microphone-specific mode even when its exemplars
            // also qualify globally. Only supported wakes seed a new bank.
            if self.identified() && support == Support::Addressed && !device.trim().is_empty() {
                self.start_device(device.trim(), e.clone(), now_ms);
            }
            self.embeddings.push(e);
            if self.embeddings.len() > USER_MAX_SAMPLES {
                Embedding::prune_redundant(&mut self.embeddings, 0);
            }
            self.updated_ms = now_ms;
            return true;
        }
        let device = device.trim();
        if let Some(d) = self.devices.get_mut(device).filter(|d| d.embeddings.len() >= USER_MIN_SAMPLES) {
            if fits(&d.embeddings, &e) && fits(&d.embeddings[..USER_MIN_SAMPLES], &e)
                && e.supported_cosine(&d.embeddings, MIC_OTHER_MAX).is_some_and(|score| score >= MIC_PROFILE_MIN) {
                d.embeddings.push(e);
                if d.embeddings.len() > USER_MAX_SAMPLES {
                    // Its first samples stay: they are what later ones must match (no walk).
                    Embedding::prune_redundant(&mut d.embeddings, USER_MIN_SAMPLES);
                }
                d.rejected.clear();
                d.rejected_ms.clear();
                d.updated_ms = now_ms;
                return true;
            }
        }
        if support == Support::Addressed && !device.is_empty() {
            return self.start_device(device, e, now_ms);
        }
        false
    }
    /// A supported line whose voice did not match his print (a line addressing Heimdall by name that d1 would have
    /// sent, held as another voice's): it never joins his print; it only counts toward a set for `device`.
    pub(crate) fn misfit(&mut self, e: Embedding, now_ms: u64, device: &str) -> bool {
        if !self.ready() || device.trim().is_empty() {
            return false;
        }
        self.start_device(device.trim(), e, now_ms)
    }
    /// Counts `e` toward a set for `device`: once the last `USER_DEVICE_START` (his headset or phone) or
    /// `USER_RESTART` (any other microphone) supported misfits, each meeting the device floor against his first
    /// samples and none older than `USER_HELD_FOR_MS`, all agree with each other, they become that microphone's set.
    /// His print is never touched.
    ///
    /// Until the print has identified the user (`identified`), its first samples are no measure of them (Setup's phrase,
    /// perhaps on another microphone): no floor, and `USER_DEVICE_START` agreeing supported wakes start the set. Every
    /// voice may wake then anyway, so this widens nothing (pub1204, Foster's EarPods).
    fn start_device(&mut self, device: &str, e: Embedding, now_ms: u64) -> bool {
        let identified = self.identified();
        // A guest can address the assistant repeatedly. Never replace a
        // working set or bootstrap a shared microphone from weak matches.
        if self.devices.get(device).is_some_and(|d| d.embeddings.len() >= USER_MIN_SAMPLES) {
            return false;
        }
        let floor = if personal_device(device) { USER_HELD_FLOOR } else { MIC_PROFILE_MIN };
        let supported = |sample: &Embedding| !identified ||
            sample.supported_cosine(&self.anchors, -1.0).is_some_and(|s| s >= floor);
        if !supported(&e) {
            return false;
        }
        let need = if personal_device(device) || !identified { USER_DEVICE_START } else { USER_RESTART };
        if !self.devices.contains_key(device) && self.devices.len() >= USER_DEVICES {
            // The microphone heard least recently gives its place.
            if let Some(old) = self.devices.iter().filter(|(_, d)| d.embeddings.len() < USER_MIN_SAMPLES).min_by_key(|(_, d)| d.updated_ms).map(|(k, _)| k.clone()) {
                self.devices.remove(&old);
            } else { return false; }
        }
        let d = self.devices.entry(device.to_owned()).or_default();
        if d.rejected_ms.len() != d.rejected.len() {
            d.rejected.clear();
            d.rejected_ms.clear();
        }
        // Held lines too far apart are not one change of microphone: each ages on its own.
        let keep: Vec<bool> = d.rejected_ms.iter().map(|&at| now_ms.saturating_sub(at) <= USER_HELD_FOR_MS).collect();
        let mut k = keep.iter();
        d.rejected.retain(|_| *k.next().unwrap());
        let mut k = keep.iter();
        d.rejected_ms.retain(|_| *k.next().unwrap());
        d.rejected.push(e);
        d.rejected_ms.push(now_ms);
        if d.rejected.len() > need {
            d.rejected.remove(0);
            d.rejected_ms.remove(0);
        }
        d.updated_ms = now_ms;
        let agree = d.rejected.len() == need && d.rejected.iter().all(supported) && d.rejected.iter().all(|a| d.rejected.iter().all(|b| a.cosine(b) >= USER_JOIN));
        if !agree {
            return false;
        }
        d.embeddings = std::mem::take(&mut d.rejected);
        d.rejected_ms.clear();
        true
    }
}
/// One barge-in window's scores: its corroborated cosine against the user's profile (None until it is ready) and against
/// Heimdall's own voices (None when none is enrolled).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct Scores {
    pub(crate) user: Option<f32>,
    pub(crate) heimdall: Option<(String, f32)>,
    /// Barge-in compares listened people only. Mic attribution instead
    /// uses calibrated named guest matches strictly as a veto.
    pub(crate) room: Option<(String, f32)>,
}
/// Who one window is, for the barge-in: `User` stops Heimdall; nothing else ever does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Who {
    User,
    Heimdall,
    /// Confidently not Heimdall, and not confidently the user (another person, or his voice too faint to tell).
    Other,
    Unsure,
    /// No user profile yet and no voice of Heimdall's to compare with.
    NoProfile,
}
/// The verdict on one window. With the user's profile: his voice at `USER_MIN` or more, beating Heimdall's score by
/// `USER_MARGIN`, and the window not Heimdall's own voice. Before his profile is ready (a fresh install, before his
/// first three wakes): a window confidently not Heimdall's voice counts as his, so he can always stop it.
#[cfg(test)]
pub(crate) fn user_verdict(s: &Scores) -> Who {
    user_verdict_at(s, USER_MIN)
}
/// `user_verdict` with his bar at `user_min` (`HEADSET_USER_MIN` on his headset with Heimdall in the headphones).
pub(crate) fn user_verdict_at(s: &Scores, user_min: f32) -> Who {
    let heimdall = s.heimdall.as_ref().map(|(_, c)| *c).filter(|c| c.is_finite());
    let own = heimdall.is_some_and(|c| judge(c) == Speaker::Heimdall);
    match s.user.filter(|c| c.is_finite()) {
        Some(_) if own => Who::Heimdall,
        Some(u) if u >= user_min && heimdall.is_none_or(|h| u - h >= USER_MARGIN) => Who::User,
        Some(_) if heimdall.is_some_and(|h| judge(h) == Speaker::Other) => Who::Other,
        Some(_) => Who::Unsure,
        None if s.user.is_some() => Who::Unsure,
        None => match heimdall.map(judge) {
            Some(Speaker::Heimdall) => Who::Heimdall,
            Some(Speaker::Other) => Who::User,
            Some(Speaker::Unsure) => Who::Unsure,
            None => Who::NoProfile,
        },
    }
}

// ---- room voices (night 1128, bug note 2026-11-28T05-39-06 item 2; Toby, 28 Nov: "if there is someone in the room and
// you can hear us through the mic, I can just tell you, hey, listen to this guy, and then you should be able to listen
// to him exactly like you're listening to me, and he'll be able to interrupt you") ----
/// The voice prints of the people Toby listens to (`Enrollment::listening` in `speakers.json`), for the barge-in on his
/// microphone: a window that is one of them stops Heimdall as his own voice does (`barge_verdict_at`). Refreshed
/// whenever the Speakers list is rebuilt from the file (`Pipeline::send_speakers`).
#[derive(Default)]
pub(crate) struct RoomPrints {
    /// (name, samples) of each listened person.
    pub(crate) people: Vec<(String, Vec<Embedding>)>,
    /// Named guests are negative evidence for owner verification. Only
    /// the separate listened set can grant a guest interruption rights.
    pub(super) guests: Vec<(String, Vec<Embedding>)>,
    /// The people's calibrated cutoff (`EnrollmentStore::calibration`); none: no room voice is ever matched.
    pub(crate) min: Option<f32>,
}
impl RoomPrints {
    pub(crate) fn of(store: &speakers::identity::EnrollmentStore) -> Self {
        let listened = store.listened();
        Self {
            people: store.names.iter().filter(|(n, _)| listened.contains(*n)).map(|(n, e)| (n.clone(), e.embeddings.clone())).collect(),
            guests: store.names.iter().filter(|(name, _)| {
                !speakers::identity::NOT_GUESTS.iter().any(|g| g.eq_ignore_ascii_case(name.trim()))
            }).map(|(n, e)| (n.clone(), e.embeddings.clone())).collect(),
            min: store.calibration.as_ref().filter(|c| c.validate().is_ok()).map(|c| c.threshold),
        }
    }
    /// The closest listened person to `query` (no threshold: `barge_verdict_at` applies it).
    pub(crate) fn closest(&self, query: &Embedding) -> Option<(String, f32)> {
        Self::nearest(&self.people, query)
    }
    fn nearest(bank: &[(String, Vec<Embedding>)], query: &Embedding) -> Option<(String, f32)> {
        bank.iter()
            .filter_map(|(n, v)| v.iter().map(|e| e.cosine(query)).max_by(f32::total_cmp).map(|c| (n.clone(), c)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
    }
}
/// The barge-in's verdict on one window (pipeline/barge_in.rs): `user_verdict_at`, and a window that is a person Toby
/// listens to (their score at the people's cutoff `room_min` or more, not Heimdall's own voice, and beating Heimdall's
/// score by `USER_MARGIN`) counts as his: it stops Heimdall and skips a waiting line the same way.
pub(crate) fn barge_verdict_at(s: &Scores, user_min: f32, room_min: Option<f32>) -> Who {
    let who = user_verdict_at(s, user_min);
    if matches!(who, Who::User | Who::Heimdall) {
        return who;
    }
    if room_listened(s, room_min).is_some() { Who::User } else { who }
}
/// The listened person window or line `s` is, if any (`barge_verdict_at`'s rule).
pub(crate) fn room_listened(s: &Scores, room_min: Option<f32>) -> Option<&str> {
    let (name, room) = s.room.as_ref().filter(|(_, c)| c.is_finite())?;
    let heimdall = s.heimdall.as_ref().map(|(_, c)| *c).filter(|c| c.is_finite());
    let ok = room_min.is_some_and(|m| *room >= m) && heimdall.is_none_or(|h| judge(h) != Speaker::Heimdall && room - h >= USER_MARGIN);
    ok.then_some(name.as_str())
}
// ---- end room voices ----

/// Who said one whole utterance on Toby's microphone (Toby, 30 Oct 03:10-03:13): "the mic should label speech as Toby
/// only when it actually matches my voice signature", and Heimdall's own voice "shouldn't be sent to you".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MicVoice {
    /// His voice print: his line, as always.
    #[serde(rename = "toby")] // Preserve the existing archive wire value.
    Owner,
    /// Heimdall's own voice (its echo through speakers): archived as Heimdall's, never the decider's or the agent's.
    Heimdall,
    /// Someone else on his microphone, or his voice too unlike his print to tell: context only, never a wake.
    Unknown,
    /// No verdict could be had (no profile yet, the encoder down or late, no audio): his microphone is his, as before.
    Unverified,
}
/// Normal microphone speech. The historical measurements below used the previous 0.55 floor.
pub(crate) const MIC_USER_MIN: f32 = 0.51;
/// Ultra-short utterances (under 0.8 s, e.g. single-syllable replies) still require `USER_MIN` at speaking level.
/// Clips of 0.8–1.5 s at speaking level when Heimdall is silent use `MIC_USER_MIN` (`lab/self-voice/REPORT.md`, Dec 28 live data).
pub(crate) const MIC_SHORT_NS: u64 = 800_000_000;
/// Profile updates and shared-device enrollment require the original confidence.
const MIC_PROFILE_MIN: f32 = 0.55;
/// Retain the playback and screen-command guard. Measured 30 Oct
/// (`lab/self-voice/REPORT.md`, whole utterances, his print from his wakes): 1,496 of his Shure lines from five days,
/// 80.7% at or above with the margin; 510 Discord guests' lines, 0.2%; 31 echo utterances, none.
pub(crate) const MIC_PLAYBACK_MIN: f32 = 0.55;
/// His score must beat Heimdall's by this much.
pub(crate) const MIC_USER_MARGIN: f32 = 0.10;
/// At or above against Heimdall's voices, and above his score: Heimdall's own voice (echo 0.61-0.81 tonight; none of
/// his 1,496 lines or the guests' 510 reached it).
pub(crate) const MIC_HEIMDALL_MIN: f32 = 0.50;
/// Below, on a reliable utterance, against his print: confidently not his voice (guests p95 0.39, measured 29 Oct).
pub(crate) const MIC_OTHER_MAX: f32 = 0.40;
/// A reliable utterance has this much speech (word time) at `SPEECH_RMS` or louder: below it his own lines miss his
/// print often (half of those under 0.8 s, a fifth up to 3 s), so a short or quiet line is never called someone else's.
pub(crate) const MIC_RELIABLE_NS: u64 = 1_500_000_000;
/// Less audio than this is not embedded at all.
pub(crate) const MIC_MIN_SAMPLES: usize = 8_000;
/// The verdict on one whole utterance's scores. Heimdall's voice wins over an unsure score of his; his own needs his
/// print at `MIC_USER_MIN` and the margin. Anything else is someone else's only when that is safe to say: a reliable
/// utterance clearly unlike his print, or any line not his while Heimdall was audible through speakers (its echo).
/// Otherwise no verdict: his microphone stays his. With the measured scores: 0.7% of his lines are called someone
/// else's, and 15% of guests' lines heard on his microphone stay his (mostly short ones).
pub(crate) fn mic_verdict(s: &Scores, reliable: bool, heimdall_audible: bool) -> MicVoice {
    // A corrupted comparison is not an absent competing print. It must
    // never remove the self-voice margin or verify a microphone speaker.
    if s.heimdall.as_ref().is_some_and(|(_,h)| !h.is_finite()) {
        return if heimdall_audible { MicVoice::Unknown } else { MicVoice::Unverified };
    }
    let heimdall = s.heimdall.as_ref().map(|(_, c)| *c);
    let user = s.user.filter(|c| c.is_finite());
    if heimdall.is_some_and(|h| h >= MIC_HEIMDALL_MIN && user.is_none_or(|u| h > u)) {
        return MicVoice::Heimdall;
    }
    let floor = if heimdall_audible { MIC_PLAYBACK_MIN } else { MIC_USER_MIN };
    match user {
        Some(u) if u >= floor && heimdall.is_none_or(|h| u - h >= MIC_USER_MARGIN) => MicVoice::Owner,
        Some(_) if heimdall_audible => MicVoice::Unknown,
        Some(u) if reliable && u < MIC_OTHER_MAX => MicVoice::Unknown,
        // No print of his yet (a fresh install, before three wakes), or too little to tell.
        _ => MicVoice::Unverified,
    }
}

/// While an app on the Mac was talking around the line (pipeline/playback.rs), a line clearly unlike his print (below
/// `MIC_OTHER_MAX`) is not his even when it is quiet: playback through the speakers reaches his microphone quietly, and
/// quiet lines otherwise keep the benefit of the doubt (bug note 2026-11-12T12-58-51). A short line at speaking level
/// still does (half of his own lines under 0.8 s miss his print). Measured (archive, 11-12 Nov): the 22 playback
/// lines with a score scored 0.15-0.29; of 1,254 other lines of his while an app spoke, 5 scored below 0.40 with no
/// verdict, 3 of them quiet lines that read as playback, 2 short loud ones of his that keep their benefit of the doubt.
pub(crate) fn app_audible_verdict(v: MicVoice, s: Option<&Scores>, app_audible: bool, voiced_ns: u64, level: f32) -> MicVoice {
    let unlike = s.and_then(|s| s.user).is_some_and(|u| u.is_finite() && u < MIC_OTHER_MAX);
    if v == MicVoice::Unverified && app_audible && unlike && (voiced_ns >= MIC_RELIABLE_NS || level < SPEECH_RMS) {
        MicVoice::Unknown
    } else {
        v
    }
}

/// What a profile is made of; a profile with another recipe is enrolled again.
pub(crate) const RECIPE: &str = "heimdall-voice-v1;7-lines;natural+speed;clean+room-v1";
/// The recipe a voice's profile must carry: `RECIPE` and what the voice is made of, so a new model behind the same
/// voice (Drama 3's weights changed on 29 Oct under the same Jarvis key) enrols it again.
pub(crate) fn recipe_for(route: &crate::speech_voice::Route) -> String {
    match route {
        crate::speech_voice::Route::Jarvis => format!("{RECIPE};model={}", DRAMA3_MODEL.trim()),
        _ => RECIPE.into(),
    }
}
/// The Drama 3 weights the engine loads (crates/speak/drama3/engine/model-path.txt).
#[cfg(not(feature = "public"))]
const DRAMA3_MODEL: &str = include_str!("../../../speak/drama3/engine/model-path.txt");
// The public edition has no Drama 3, and a public export leaves its folder out (review 22 Nov S9).
#[cfg(feature = "public")]
const DRAMA3_MODEL: &str = "";
/// An idle encoder helper ends this long after its last request.
const IDLE: Duration = Duration::from_secs(120);
/// A check that takes longer than this is no check: the barge-in decides as it did without one.
const CHECK_LIMIT: Duration = Duration::from_millis(1500);
/// After a failed enrolment, the same voice waits this long.
pub(crate) const RETRY: Duration = Duration::from_secs(600);

/// What Heimdall says to know its voice: varied lengths, a question, numbers, a name and a short ack.
pub(crate) const LINES: [&str; 7] = [
    "Hi, I'm Heimdall. This is how I sound.",
    "The build finished in four minutes, and every test passed on the first try.",
    "Do you want me to open the file now, or should I wait until the call is over?",
    "It's twenty past nine. Your next meeting starts at ten thirty, in the small room.",
    "Okay, stopping here. I'll keep the notes and pick it up again tonight.",
    "There's one warning left: the linker could not find the Metal library.",
    "Got it. I'll tell you as soon as it's ready.",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Speaker {
    Heimdall,
    Unsure,
    Other,
}
/// The verdict on one window's best cosine against Heimdall's voices.
pub(crate) fn judge(cosine: f32) -> Speaker {
    if !cosine.is_finite() {
        // A broken score is never a cut.
        Speaker::Unsure
    } else if cosine >= HEIMDALL_MIN {
        Speaker::Heimdall
    } else if cosine < OTHER_MAX {
        Speaker::Other
    } else {
        Speaker::Unsure
    }
}

/// Second-order section (RBJ cookbook), applied in place.
fn biquad(x: &mut [f32], b: [f64; 3], a: [f64; 3]) {
    let (b0, b1, b2) = (b[0] / a[0], b[1] / a[0], b[2] / a[0]);
    let (a1, a2) = (a[1] / a[0], a[2] / a[0]);
    let (mut x1, mut x2, mut y1, mut y2) = (0f64, 0f64, 0f64, 0f64);
    for v in x.iter_mut() {
        let x0 = *v as f64;
        let y0 = b0 * x0 + b1 * x1 + b2 * x2 - a1 * y1 - a2 * y2;
        (x2, x1, y2, y1) = (x1, x0, y1, y0);
        *v = y0 as f32;
    }
}
fn highpass(x: &mut [f32], hz: f64) {
    let w = 2. * std::f64::consts::PI * hz / 16000.;
    let alpha = w.sin() / (2. * std::f64::consts::FRAC_1_SQRT_2);
    let c = w.cos();
    biquad(x, [(1. + c) / 2., -(1. + c), (1. + c) / 2.], [1. + alpha, -2. * c, 1. - alpha]);
}
fn lowpass(x: &mut [f32], hz: f64) {
    let w = 2. * std::f64::consts::PI * hz / 16000.;
    let alpha = w.sin() / (2. * std::f64::consts::FRAC_1_SQRT_2);
    let c = w.cos();
    biquad(x, [(1. - c) / 2., 1. - c, (1. - c) / 2.], [1. + alpha, -2. * c, 1. - alpha]);
}
/// A fixed pseudo-random sequence in [-1, 1) (the same profile on every Mac and every run).
fn noise(seed: u64) -> impl FnMut() -> f32 {
    let mut s = seed;
    move || {
        s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((s >> 40) as f32 / (1u64 << 24) as f32) * 2. - 1.
    }
}
/// Heimdall's voice as the microphone hears it through speakers: laptop-speaker band (no bass below about 220 Hz,
/// little above 6.5 kHz), a small room (direct sound, three early reflections, a 0.35 s decaying tail), the echo's
/// level on the Shure (RMS 0.01, measured 24 Oct) and the room's noise floor (RMS 0.003). 16 kHz in and out.
pub(crate) fn room_path(clean: &[f32]) -> Vec<f32> {
    let mut x = clean.to_vec();
    highpass(&mut x, 220.);
    highpass(&mut x, 220.);
    lowpass(&mut x, 6500.);
    const TAIL: usize = 4000; // 0.25 s
    let mut ir = vec![0f32; TAIL];
    ir[0] = 1.;
    for (ms, gain) in [(7usize, 0.5f32), (13, 0.35), (21, 0.25)] {
        ir[ms * 16] += gain;
    }
    // The diffuse tail, one tap in four (a sparse tail sounds the same to the encoder and costs a quarter).
    let mut n = noise(0x6865_696d_6461_6c6c);
    for (i, v) in ir.iter_mut().enumerate().skip(16 * 25).step_by(4) {
        let t = i as f32 / 16000.;
        *v += 0.24 * n() * (-6.9 * t / 0.35).exp();
    }
    let taps: Vec<(usize, f32)> = ir.iter().enumerate().filter(|(_, v)| v.abs() > 1e-4).map(|(i, v)| (i, *v)).collect();
    let mut y = vec![0f32; x.len()];
    for (i, out) in y.iter_mut().enumerate() {
        let mut acc = 0f32;
        for &(k, h) in &taps {
            if k > i {
                break;
            }
            acc += h * x[i - k];
        }
        *out = acc;
    }
    let level = rms(&y);
    let gain = if level > 1e-6 { 0.01 / level } else { 0. };
    let mut floor = noise(0x6d69_6372_6f70_686f);
    y.iter_mut().for_each(|v| *v = *v * gain + 0.003 * 1.732 * floor());
    y
}
/// The part of a line one embedding reads: at most the encoder's six seconds, from the middle.
pub(crate) fn window(x: &[f32]) -> &[f32] {
    const MAX: usize = speakers::embedding::WINDOW_SAMPLES;
    if x.len() <= MAX { x } else { &x[(x.len() - MAX) / 2..][..MAX] }
}
/// One voice's profile from its rendered lines (16 kHz, natural speed): each line as rendered and through
/// `room_path`, at natural speed and at Toby's speed (`speed`, when it differs).
pub(crate) fn profile(lines: &[Vec<f32>], speed: f32, embed: &mut dyn FnMut(&[f32]) -> Result<Embedding>, now_ms: u64) -> Result<HeimdallVoice> {
    ensure!(!lines.is_empty(), "no lines rendered");
    let mut embeddings = vec![];
    for line in lines {
        ensure!(line.len() >= 16000 / 2 && line.iter().all(|v| v.is_finite()), "a rendered line is too short");
        let mut versions = vec![line.clone()];
        if (speed - 1.).abs() >= 0.02 {
            versions.push(speak::stretch::stretch(line, speed));
        }
        for v in versions {
            embeddings.push(embed(window(&v))?);
            embeddings.push(embed(window(&room_path(&v)))?);
        }
    }
    Ok(HeimdallVoice { embeddings, recipe: RECIPE.into(), lines: lines.len(), enrolled_ms: now_ms })
}

enum Job {
    /// A barge-in window: answered on the encoder's thread through `done`.
    #[cfg_attr(test, allow(dead_code))]
    Check(Vec<f32>, Box<dyn FnOnce(Result<Embedding>) + Send>),
    /// An enrolment line, or a whole microphone utterance, answered to its waiting thread.
    Enrol(Vec<f32>, crossbeam_channel::Sender<Result<Embedding>>),
    /// A part of a line (`Encoder::identify_part`): started only while it can still be answered by `by` and its asker
    /// still waits (`PartState::waiting`); otherwise `answer` is dropped unanswered, which tells the asker at once, and
    /// why (`PartState::skipped`).
    /// `short`: its deadline instead, once its asker shortened its wait (`Part::shorten`).
    Part { audio: Vec<f32>, answer: crossbeam_channel::Sender<Result<Embedding>>, by: Instant, short: Instant, state: Arc<PartState> },
    Warm,
}
/// Parts of lines (mic_voice.rs span and half checks) the encoder holds at once: two lines' worth (mic_voice.rs asks at
/// most `SPANS_MAX`, six, per line), so one line's given-up parts not yet dropped never leave the next line's no room.
/// One more is refused at once (no check). Given-up and overdue parts are dropped unstarted, so a full queue costs
/// the encoder no work.
pub(crate) const PARTS: usize = 12;
/// Pieces of lines still being spoken (mic_voice.rs `mic_voice_roll`) the encoder holds at once: two per microphone his
/// print judges (mic_voice.rs `ROLL_INFLIGHT`), the Mac's primary one and his phone's. One more is refused at once and
/// asked again later. They run after every barge-in check, whole utterance and part of a finished line.
pub(crate) const ROLLING: usize = 4;

/// Why a part of a line got no answer (`Part::answer_or_miss`), for the line's evidence (mic_voice.rs): a label only,
/// never audio or words. Live 14 Dec 23:44-23:50: a long line's tail went unanswered within the line's one wait, and
/// the record could not tell the encoder's own estimate from a timeout or an encoder that was down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Miss {
    /// Never started: going by how long its last check took, it could not be answered by its deadline (or that had
    /// passed).
    Estimate,
    /// Never started: the helper was not up (a cold start takes longer than a line waits).
    Cold,
    /// Asked, and no answer by the deadline (still waiting on the encoder, or running).
    Timeout,
    /// Its queue was full.
    Busy,
    /// No encoder, or out after repeated failures.
    Unavailable,
    /// The encoder failed on it.
    Error,
    /// Its clip is under `MIC_MIN_SAMPLES` (audio the microphone no longer holds).
    TooShort,
}
impl Miss {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Miss::Estimate => "estimate",
            Miss::Cold => "cold",
            Miss::Timeout => "timeout",
            Miss::Busy => "busy",
            Miss::Unavailable => "unavailable",
            Miss::Error => "error",
            Miss::TooShort => "too_short",
        }
    }
}
/// A part's standing on the encoder, shared by the asker (`Part`) and the encoder's thread.
struct PartState {
    /// Its asker still wants it: dropping the `Part` gives it up (never started afterwards).
    waiting: AtomicBool,
    /// Why the encoder dropped it unstarted: 0 not dropped, 1 `Miss::Cold`, 2 `Miss::Estimate`.
    skipped: AtomicU8,
    /// Its asker waits for it only until the part's `short` deadline now (`Part::shorten`).
    shortened: AtomicBool,
}

/// The model work behind the encoder's queues: the bundled speaker helper live (`Helper`); a model-free stand-in in
/// the tests that drive the real queues (mic_voice_tests.rs).
pub(crate) trait Embedder {
    /// The voice of `audio`, starting the helper first when it is down.
    fn embed(&mut self, audio: &[f32]) -> Result<Embedding>;
    /// Start the helper ahead of the first request.
    fn warm(&mut self);
    /// The helper is up: a part never pays a cold start, which takes longer than its line waits.
    fn up(&self) -> bool;
    /// No work for `IDLE`, or the encoder is gone: end the helper.
    fn rest(&mut self);
}
/// The bundled speaker helper (`speakers::call::EncoderHelper`), started on first use.
struct Helper {
    executable: PathBuf,
    models: PathBuf,
    cpu: Arc<crate::metrics::SpeakerCpu>,
    helper: Option<speakers::call::EncoderHelper>,
}
impl Helper {
    fn start(&mut self) -> Result<()> {
        if self.helper.is_none() {
            let cpu = self.cpu.clone();
            let h = speakers::call::EncoderHelper::start(&self.executable, &self.models, |pid| cpu.register(pid))?;
            self.helper = Some(h);
        }
        Ok(())
    }
}
impl Embedder for Helper {
    fn embed(&mut self, audio: &[f32]) -> Result<Embedding> {
        self.start()?;
        let result = self.helper.as_mut().unwrap().embed_short(audio, CHECK_LIMIT);
        if result.is_err() {
            // A helper that failed or missed its deadline is replaced on the next request.
            self.rest();
        }
        result
    }
    fn warm(&mut self) {
        if let Err(e) = self.start() {
            eprintln!("voice check: encoder did not start: {e:#}");
        }
    }
    fn up(&self) -> bool {
        self.helper.is_some()
    }
    fn rest(&mut self) {
        if let Some(h) = self.helper.take() {
            self.cpu.retire(h.pid());
        }
    }
}
/// The encoder thread's ends of the queues.
struct Queues {
    checks: crossbeam_channel::Receiver<Job>,
    ids: crossbeam_channel::Receiver<Job>,
    parts: crossbeam_channel::Receiver<Job>,
    rolling: crossbeam_channel::Receiver<Job>,
    enrol: crossbeam_channel::Receiver<Job>,
}
impl Queues {
    /// The next request by priority: barge-in checks, whole utterances, parts of lines, pieces of lines still being
    /// spoken, then enrolment (an enrolment line never delays a barge-in or a wake; it waits behind at most `PARTS`
    /// parts, each still answerable in its line's wait, and `ROLLING` pieces). Some(None): no request for `IDLE`; None:
    /// the encoder is gone.
    fn next(&self) -> Option<Option<Job>> {
        loop {
            for rx in [&self.checks, &self.ids, &self.parts, &self.rolling, &self.enrol] {
                match rx.try_recv() {
                    Ok(j) => return Some(Some(j)),
                    Err(crossbeam_channel::TryRecvError::Disconnected) => return None,
                    Err(crossbeam_channel::TryRecvError::Empty) => {}
                }
            }
            // Wait for any, then take it by priority: a part that arrives with a whole utterance never goes first.
            let mut ready = crossbeam_channel::Select::new();
            for rx in [&self.checks, &self.ids, &self.parts, &self.rolling, &self.enrol] {
                ready.recv(rx);
            }
            if ready.ready_timeout(IDLE).is_err() {
                return Some(None);
            }
        }
    }
}
/// The speaker encoder for Heimdall's own voice: one thread, one helper process, checks before enrolment.
pub(crate) struct Encoder {
    // The helper exists before first-run setup installs its weights. Test embedders need no file.
    model_file: Option<PathBuf>,
    checks: crossbeam_channel::Sender<Job>,
    /// Whole microphone utterances (`identify`): after barge-in checks, before parts and enrolment.
    ids: crossbeam_channel::Sender<Job>,
    /// Parts of lines (`identify_part`): optional, on their own queue so they never take a whole utterance's place
    /// (review 14 Dec: on the shared four-place queue a line's three span checks left the phone's whole-line check no
    /// room, and ran long after their line had stopped waiting).
    parts: crossbeam_channel::Sender<Job>,
    /// Pieces of lines still being spoken (`identify_rolling`): their own queue, behind every part, so a check made
    /// during capture never takes the place of one a finished line waits for.
    rolling: crossbeam_channel::Sender<Job>,
    enrol: crossbeam_channel::Sender<Job>,
    /// Until when (unix ms) the encoder is out after repeated failures; 0: available.
    out_until_ms: Arc<AtomicU64>,
}
fn unix_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}
/// One part of a line asked of the encoder (`Encoder::identify_part`). Dropping it gives the part up: one not started
/// yet never is.
pub(crate) struct Part {
    answer: crossbeam_channel::Receiver<Result<Embedding>>,
    state: Arc<PartState>,
}
impl Part {
    /// The part's voice if it is answered by `by`; None: no answer by then, an encoder error, or never started (overdue
    /// or given up), which is known at once.
    pub(crate) fn answer_by(&self, by: Instant) -> Option<Embedding> {
        self.answer_or_miss(by).ok()
    }
    /// The part's voice if it is answered by `by`, or why not (`Miss`); a part never started is known at once.
    pub(crate) fn answer_or_miss(&self, by: Instant) -> std::result::Result<Embedding, Miss> {
        match self.answer.recv_deadline(by) {
            Ok(Ok(e)) => Ok(e),
            Ok(Err(_)) => Err(Miss::Error),
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => Err(Miss::Timeout),
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => Err(self.skipped()),
        }
    }
    /// The part's voice if it has been answered, or why not if that is known already; None: still queued or running.
    /// Never waits (mic_voice.rs rolling checks are collected as the microphone's audio arrives).
    pub(crate) fn try_answer(&self) -> Option<std::result::Result<Embedding, Miss>> {
        match self.answer.try_recv() {
            Ok(Ok(e)) => Some(Ok(e)),
            Ok(Err(_)) => Some(Err(Miss::Error)),
            Err(crossbeam_channel::TryRecvError::Empty) => None,
            Err(crossbeam_channel::TryRecvError::Disconnected) => Some(Err(self.skipped())),
        }
    }
    fn skipped(&self) -> Miss {
        match self.state.skipped.load(Ordering::SeqCst) {
            1 => Miss::Cold,
            2 => Miss::Estimate,
            // Dropped with no reason noted: the encoder's thread is gone.
            _ => Miss::Unavailable,
        }
    }
}
impl Part {
    /// Its asker waits for it no longer than its `short` deadline now: the encoder never starts it past what that
    /// allows (mic_voice.rs `span_scores`: a line that can no longer be verified by its check waits no longer).
    pub(crate) fn shorten(&self) {
        self.state.shortened.store(true, Ordering::Release);
    }
}
impl Drop for Part {
    fn drop(&mut self) {
        self.state.waiting.store(false, Ordering::Release);
    }
}
impl Encoder {
    pub(crate) fn start(models: PathBuf, cpu: Arc<crate::metrics::SpeakerCpu>) -> Self {
        let model_file = models.join("ReDimNet2B6.onnx");
        let mut encoder = Self::serve(move || {
            let executable = std::env::current_exe().ok()?.with_file_name("heimdall-speakers-worker");
            Some(Helper { executable, models, cpu, helper: None })
        });
        encoder.model_file = Some(model_file);
        encoder
    }
    /// The encoder's queues and thread around the model work `make` gives on that thread (None: no encoder; every
    /// request is refused).
    pub(crate) fn serve<E: Embedder + 'static>(make: impl FnOnce() -> Option<E> + Send + 'static) -> Self {
        let (checks, check_rx) = crossbeam_channel::bounded::<Job>(2);
        let (ids, ids_rx) = crossbeam_channel::bounded::<Job>(4);
        let (parts, parts_rx) = crossbeam_channel::bounded::<Job>(PARTS);
        let (rolling, rolling_rx) = crossbeam_channel::bounded::<Job>(ROLLING);
        let (enrol, enrol_rx) = crossbeam_channel::bounded::<Job>(1);
        let queues = Queues { checks: check_rx, ids: ids_rx, parts: parts_rx, rolling: rolling_rx, enrol: enrol_rx };
        let out_until_ms = Arc::new(AtomicU64::new(0));
        let out = out_until_ms.clone();
        let _ = std::thread::Builder::new().name("heimdall-voice-encoder".into()).spawn(move || {
            let Some(mut embedder) = make() else { return };
            let mut failures = 0u32;
            // How long the last whole utterance or part took with the helper up: a part that cannot be answered by
            // its line's deadline is not started.
            let mut typical = Duration::ZERO;
            while let Some(next) = queues.next() {
                let Some(job) = next else {
                    embedder.rest();
                    continue;
                };
                let (audio, answer, sized): (Vec<f32>, Box<dyn FnOnce(Result<Embedding>)>, bool) = match job {
                    Job::Check(a, done) => (a, Box::new(done), false),
                    Job::Enrol(a, tx) => (a, Box::new(move |r| { let _ = tx.send(r); }), true),
                    Job::Part { audio, answer, by, short, state } => {
                        // Given up, overdue, or a cold helper: dropped unanswered (the part stays unchecked), its reason
                        // noted before its asker hears of it. Overdue by its shortened deadline once its asker shortened it.
                        let by = if state.shortened.load(Ordering::Acquire) { by.min(short) } else { by };
                        let skipped = if !state.waiting.load(Ordering::Acquire) {
                            Some(0)
                        } else if !embedder.up() {
                            Some(1)
                        } else if Instant::now() + typical >= by {
                            Some(2)
                        } else {
                            None
                        };
                        if let Some(why) = skipped {
                            state.skipped.store(why, Ordering::SeqCst);
                            drop(answer);
                            continue;
                        }
                        (audio, Box::new(move |r| { let _ = answer.send(r); }), true)
                    }
                    Job::Warm => {
                        embedder.warm();
                        continue;
                    }
                };
                let (warm, began) = (embedder.up(), Instant::now());
                let result = embedder.embed(&audio);
                if result.is_ok() {
                    failures = 0;
                    out.store(0, Ordering::Release);
                    if warm && sized {
                        typical = began.elapsed();
                    }
                } else {
                    failures += 1;
                    if failures >= 3 {
                        // Three in a row: out for a minute, then tried again.
                        out.store(unix_ms() + 60_000, Ordering::Release);
                        failures = 0;
                    }
                }
                answer(result);
            }
            embedder.rest();
        });
        Self { model_file: None, checks, ids, parts, rolling, enrol, out_until_ms }
    }
    /// The encoder can answer now (not out after repeated failures).
    pub(crate) fn available(&self) -> bool {
        self.out_until_ms.load(Ordering::Acquire) <= unix_ms()
    }
    fn model_ready(&self) -> bool {
        self.model_file.as_ref().is_none_or(|file| file.is_file())
    }
    /// Start the helper ahead of the first check (Heimdall began speaking through speakers).
    pub(crate) fn warm(&self) {
        if self.model_ready() { let _ = self.checks.try_send(Job::Warm); }
    }
    /// One barge-in window; `done` runs on the encoder's thread. False when the queue is full (no check).
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) fn check(&self, audio: Vec<f32>, done: Box<dyn FnOnce(Result<Embedding>) + Send>) -> bool {
        self.checks.try_send(Job::Check(audio, done)).is_ok()
    }
    /// One whole microphone utterance, answered on the returned channel (`None`: the queue is full).
    pub(crate) fn identify(&self, audio: Vec<f32>) -> Option<crossbeam_channel::Receiver<Result<Embedding>>> {
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.ids.try_send(Job::Enrol(audio, tx)).ok().map(|_| rx)
    }
    /// One part of a line (a speech span or half, mic_voice.rs), optional: on its own queue of `PARTS`, after every
    /// barge-in check and whole utterance, and started only while it can still be answered by `by`, its line's
    /// deadline, and its `Part` is kept. `None`: its queue is full.
    pub(crate) fn identify_part(&self, audio: Vec<f32>, by: Instant) -> Option<Part> {
        self.identify_part_until(audio, by, by)
    }
    /// `identify_part`, its deadline `short` instead of `by` once its asker shortens it (`Part::shorten`).
    pub(crate) fn identify_part_until(&self, audio: Vec<f32>, by: Instant, short: Instant) -> Option<Part> {
        let (tx, rx) = crossbeam_channel::bounded(1);
        let state = Arc::new(PartState { waiting: AtomicBool::new(true), skipped: AtomicU8::new(0), shortened: AtomicBool::new(false) });
        self.parts.try_send(Job::Part { audio, answer: tx, by, short, state: state.clone() }).ok()?;
        Some(Part { answer: rx, state })
    }
    /// One piece of a line still being spoken (mic_voice.rs `mic_voice_roll`), optional: on its own queue of
    /// `ROLLING`, after every part of a finished line, started only while it can still be answered by `by` and its
    /// `Part` is kept (dropping it gives the piece up). `None`: its queue is full; nothing waits for it.
    pub(crate) fn identify_rolling(&self, audio: Vec<f32>, by: Instant) -> Option<Part> {
        let (tx, rx) = crossbeam_channel::bounded(1);
        let state = Arc::new(PartState { waiting: AtomicBool::new(true), skipped: AtomicU8::new(0), shortened: AtomicBool::new(false) });
        self.rolling.try_send(Job::Part { audio, answer: tx, by, short: by, state: state.clone() }).ok()?;
        Some(Part { answer: rx, state })
    }
    /// One enrolment embedding, waited for (the enrolment thread).
    pub(crate) fn embed_blocking(&self, audio: &[f32]) -> Result<Embedding> {
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.enrol.send_timeout(Job::Enrol(audio.to_vec(), tx), Duration::from_secs(60)).ok().context("voice encoder busy")?;
        rx.recv_timeout(Duration::from_secs(60)).context("voice encoder did not answer")?
    }
}

/// The pipeline's view: profiles in memory, the encoder, and the enrolment in flight.
pub(crate) struct State {
    pub(crate) profiles: std::collections::BTreeMap<String, HeimdallVoice>,
    /// The user's voice (`UserVoice`), and its file.
    pub(crate) user: UserVoice,
    pub(crate) user_path: Option<PathBuf>,
    /// A user sample is being embedded.
    pub(crate) user_pending: bool,
    pub(crate) encoder: Option<Arc<Encoder>>,
    pub(crate) enrolling: Option<String>,
    pub(crate) retry: std::collections::HashMap<String, Instant>,
    /// The last voice's key (an Own Engine voice's key reads the Keychain: once per voice, not per barge-in).
    key: std::sync::Mutex<Option<(crate::speech_voice::Route, String)>>,
    /// The people Toby listens to, for the barge-in on his microphone (room voices, night 1128).
    pub(crate) room: std::sync::Mutex<RoomPrints>,
}
impl State {
    pub(crate) fn new(profiles: std::collections::BTreeMap<String, HeimdallVoice>, encoder: Option<Arc<Encoder>>, user_path: Option<PathBuf>) -> Self {
        let user = user_path.as_deref().map(UserVoice::load).unwrap_or_default();
        Self { profiles, user, user_path, user_pending: false, encoder, enrolling: None, retry: Default::default(), key: Default::default(), room: Default::default() }
    }
    /// A window's or a line's scores against the user's profile and Heimdall's voices, for a line heard on microphone
    /// `device` (`UserVoice::similarity_on`).
    #[cfg_attr(test, allow(dead_code))] // the live path only; tests take a hook instead
    pub(crate) fn scores_on(&self, query: &Embedding, device: &str) -> Scores {
        Scores { user: self.user.similarity_on(query, device), heimdall: self.similarity(query), room: self.room.lock().unwrap().closest(query) }
    }
    /// Microphone attribution may veto an owner match using any named
    /// guest. Never pass these scores to barge-in, which uses only people
    /// explicitly listened to (`scores_on`).
    pub(super) fn mic_scores_on(&self, query: &Embedding, device: &str) -> Scores {
        let room = self.room.lock().unwrap();
        let guest = room.min.and_then(|min| RoomPrints::nearest(&room.guests, query).filter(|(_, s)| *s >= min));
        drop(room);
        Scores { user: self.user.similarity_on(query, device), heimdall: self.similarity(query), room: guest }
    }
    /// `route`'s profile key, remembered for the last voice asked about.
    pub(crate) fn key(&self, tools: &crate::bridge::Tools, route: &crate::speech_voice::Route) -> String {
        let mut last = self.key.lock().unwrap();
        if let Some((_, k)) = last.as_ref().filter(|(r, _)| r == route) {
            return k.clone();
        }
        let k = tools.voice_sample_key(route);
        *last = Some((route.clone(), k.clone()));
        k
    }
    /// The best cosine of `query` against every enrolled voice of Heimdall's.
    pub(crate) fn similarity(&self, query: &Embedding) -> Option<(String, f32)> {
        self.profiles
            .iter()
            .filter_map(|(k, v)| v.embeddings.iter().map(|e| e.cosine(query)).max_by(f32::total_cmp).map(|c| (k.clone(), c)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
    }
    /// Whether `key` has a profile of `recipe` (`recipe_for`).
    pub(crate) fn enrolled(&self, key: &str, recipe: &str) -> bool {
        self.profiles.get(key).is_some_and(|v| v.recipe == recipe)
    }
}

impl super::Pipeline {
    /// The own-voice check applies to this barge-in: through speakers, with the speaking voice enrolled and the
    /// encoder up.
    pub(super) fn voice_check_ready(&self) -> bool {
        #[cfg(test)]
        return !self.hooks.voice.is_empty() || !self.hooks.user_voice.is_empty() || self.hooks.voice_enrolled || self.hooks.voice_fn.is_some() || self.hooks.user_fn.is_some();
        #[cfg(not(test))]
        {
            // The user's profile or the speaking voice's (decision 31: his voice stops Heimdall; its own never does).
            let Some(encoder) = &self.heimdall_voice.encoder else { return false };
            // A profile of an older recipe still tells its voice while the new one enrols.
            let key = self.heimdall_voice.key(&self.tools, &self.tools.speech_voices.route());
            encoder.available() && (self.heimdall_voice.profiles.contains_key(&key) || self.heimdall_voice.user.ready())
        }
    }
    /// Ask the encoder for one window's verdict; the answer comes back on the live loop (`barge_voice`).
    /// False: no check can run now (the barge-in decides without one).
    /// `device` is the microphone's name: his score uses that microphone's own set too (`UserVoice::similarity_on`,
    /// bug note 2026-11-13T13-23-33), as the whole-line check does (mic_voice.rs).
    pub(super) fn request_voice_check(&mut self, id: u64, samples: Vec<f32>, device: String) -> bool {
        #[cfg(test)]
        {
            self.hooks.voice_devices.push(device);
            let heimdall = match self.hooks.voice.pop_front() {
                Some(c) => Some(c),
                None => self.hooks.voice_fn.as_mut().map(|f| f(&samples)),
            };
            let user = match self.hooks.user_voice.pop_front() {
                Some(c) => Some(c),
                None => self.hooks.user_fn.as_mut().map(|f| f(&samples)),
            };
            // Room voices (night 1128): the listened person's cosine for this window, if a test gives one.
            let room = self.hooks.room_voice.pop_front().flatten();
            if heimdall.is_none() && user.is_none() {
                return false;
            }
            let result = if heimdall == Some(None) || user == Some(None) {
                Err("injected encoder failure".to_string())
            } else {
                Ok(Scores { user: user.flatten(), heimdall: heimdall.flatten().map(|c| (String::from("test"), c)), room })
            };
            if self.hooks.lose_voice_answers > 0 {
                self.hooks.lose_voice_answers -= 1;
            } else {
                self.hooks.voice_answers.push_back((id, result));
            }
            true
        }
        #[cfg(not(test))]
        {
            let Some(encoder) = self.heimdall_voice.encoder.clone() else { return false };
            let tx = self.internal.0.clone();
            encoder.check(samples, Box::new(move |result| {
                let result = result.map_err(|e| format!("{e:#}"));
                let _ = tx.send(super::Internal::Inference(Box::new(move |p: &mut super::Pipeline| {
                    let scored = result.map(|e| p.heimdall_voice.scores_on(&e, &device));
                    p.barge_voice(id, scored)
                })));
            }))
        }
    }
    /// Whether the user's voice is known (`UserVoice::identified`: a print that has verified one of their lines): until
    /// it is, only the wake name wakes the agent (send_worker.rs). The test rigs assume it unless a test says otherwise
    /// (`Hooks::no_user_voice`, `Hooks::use_print`).
    pub(crate) fn user_voice_known(&self) -> bool {
        #[cfg(test)]
        if !self.hooks.no_user_voice && !self.hooks.use_print { return true; }
        self.heimdall_voice.user.identified()
    }
    /// A line of the user's was verified by their print (a `Toby` verdict, mic_voice.rs): the first time, the print has
    /// identified them and has its authority from now on (`UserVoice::identified`), saved with it.
    pub(super) fn user_voice_verified(&mut self) {
        if !self.heimdall_voice.user.identify(unix_ms()) {
            return;
        }
        eprintln!("voice check: the user's voice print identified them; only their identified voice has their authority now");
        if let Some(path) = &self.heimdall_voice.user_path {
            if let Err(e) = self.heimdall_voice.user.save(path) {
                eprintln!("voice check: the user's voice was not saved: {e:#}");
            }
        }
    }
    /// Setup's phrase, said by the user: their voice's profile from it (`UserVoice::enrol`), embedded off this thread.
    pub(crate) fn user_voice_enrol(&mut self, samples: &[f32]) {
        if self.heimdall_voice.user_pending { return; }
        self.user_voice_heard(samples, Sample::Setup);
    }
    /// One of his own turns woke Heimdall (outside a call, Heimdall silent): a sample of the user's voice, embedded off
    /// this thread and added to his profile (`UserVoice::add`).
    pub(super) fn user_voice_heard(&mut self, samples: &[f32], how: Sample) {
        if samples.len() < (WINDOW_NS / 62_500) as usize || self.heimdall_voice.user_pending {
            return;
        }
        #[cfg(test)]
        if let Some(e) = self.hooks.user_samples.pop_front() {
            return self.user_voice_embedded(Ok(e), how);
        }
        let Some(encoder) = self.heimdall_voice.encoder.clone().filter(|e| e.available()) else { return };
        self.heimdall_voice.user_pending = true;
        let audio = window(samples).to_vec();
        let tx = self.internal.0.clone();
        let spawned = std::thread::Builder::new().name("user-voice-enrol".into()).spawn(move || {
            let _ = heimdall_night::gate::background_thread();
            let result = encoder.embed_blocking(&audio);
            let _ = tx.send(super::Internal::Inference(Box::new(move |p: &mut super::Pipeline| {
                p.user_voice_embedded(result, how);
                Ok(())
            })));
        });
        if spawned.is_err() {
            self.heimdall_voice.user_pending = false;
        }
    }
    pub(super) fn user_voice_embedded(&mut self, result: Result<Embedding>, how: Sample) {
        self.heimdall_voice.user_pending = false;
        let e = match result {
            Ok(e) => e,
            Err(e) => {
                eprintln!("voice check: a sample of the user's voice failed: {e:#}");
                return;
            }
        };
        let was = self.heimdall_voice.user.ready();
        let kept = match how {
            // Setup's phrase makes the user's profile, not one more sample.
            Sample::Setup => {
                self.heimdall_voice.user.enrol(e, unix_ms());
                true
            }
            Sample::Held { device } => self.heimdall_voice.user.misfit(e, unix_ms(), &device),
            Sample::Wake { device, support } => self.heimdall_voice.user.add_on(e, unix_ms(), &device, support),
        };
        if let Some(path) = &self.heimdall_voice.user_path {
            if let Err(e) = self.heimdall_voice.user.save(path) {
                eprintln!("voice check: the user's voice was not saved: {e:#}");
            }
        }
        if kept && !was && self.heimdall_voice.user.ready() {
            eprintln!("voice check: the user's voice is known ({} samples); barge-in now stops on it", self.heimdall_voice.user.embeddings.len());
        }
    }
    pub(super) fn warm_voice_check(&self) {
        if let Some(e) = &self.heimdall_voice.encoder {
            e.warm();
        }
    }

    /// Every live-loop tick: enrol a voice that can speak now and has no profile yet (one at a time, quietly).
    pub(crate) fn heimdall_voice_tick(&mut self) {
        if self.replay || self.heimdall_voice.enrolling.is_some() {
            return;
        }
        let Some(encoder) = self.heimdall_voice.encoder.clone() else { return };
        // Speaking off: nothing speaks, so nothing is enrolled (and nothing is loaded for it).
        if !self.tools.enabled.load(Ordering::Acquire) || !encoder.available() || self.tools.heimdall_speaking() || self.tools.agent_speech_busy() {
            return;
        }
        let now = Instant::now();
        let Some((route, key)) = self.tools.speaking_voices().into_iter().map(|r| { let k = self.heimdall_voice.key(&self.tools, &r); (r, k) }).find(|(r, key)| {
            !self.heimdall_voice.enrolled(key, &recipe_for(r))
                && self.heimdall_voice.retry.get(key).is_none_or(|at| now >= *at)
                && self.tools.voice_renderable(r)
        }) else {
            return;
        };
        // Wait for the atomic model download before synthesizing any enrolment audio.
        // Do not start the failure backoff while setup is still waiting for consent.
        if !encoder.model_ready() { return; }
        self.heimdall_voice.enrolling = Some(key.clone());
        let tools = self.tools.clone();
        let tx = self.internal.0.clone();
        let speed = self.tools.voice_speed.load(Ordering::Acquire) as f32 / 100.;
        let recipe = recipe_for(&route);
        let _ = std::thread::Builder::new().name("heimdall-voice-enrol".into()).spawn(move || {
            // This thread only (background QoS); `setpriority(PRIO_PROCESS)` would renice the whole app.
            let _ = heimdall_night::gate::background_thread();
            let busy = tools.voice_busy();
            let result = (|| -> Result<HeimdallVoice> {
                // Toby talking, a reply or a sample stops the enrolment; it is tried again later.
                ensure!(busy(false).is_none(), "Heimdall or the user started talking");
                let rendered = tools.render_voice_lines(&route, &LINES, &|| busy(false).is_some())?;
                let lines = rendered.iter().map(|a| heimdall_archive::audio::mono_16k(&a.samples, a.sample_rate, 1)).collect::<Result<Vec<_>>>()?;
                let mut voice = profile(&lines, speed, &mut |x| encoder.embed_blocking(x), unix_ms())?;
                voice.recipe = recipe;
                Ok(voice)
            })();
            let _ = tx.send(super::Internal::Inference(Box::new(move |p: &mut super::Pipeline| p.heimdall_voice_enrolled(key, result))));
        });
    }
    /// An enrolment finished: the profile is saved with the other voices (`speakers.json`, under the enrolment lock)
    /// and used from the next check on. A failure waits `RETRY` for that voice.
    pub(crate) fn heimdall_voice_enrolled(&mut self, key: String, result: Result<HeimdallVoice>) -> Result<()> {
        self.heimdall_voice.enrolling = None;
        let voice = match result {
            Ok(v) => v,
            Err(e) => {
                let busy = format!("{e:#}").contains("started talking") || format!("{e:#}").contains("interrupted");
                // Interrupted by speech: tried again in a minute; anything else waits ten.
                let wait = if busy { Duration::from_secs(60) } else { RETRY };
                self.heimdall_voice.retry.insert(key.clone(), Instant::now() + wait);
                if !busy {
                    eprintln!("voice check: could not enrol Heimdall's {key} voice: {e:#}");
                }
                return Ok(());
            }
        };
        // A failed write waits like a failed enrolment: never a new enrolment every tick.
        self.heimdall_voice.retry.insert(key.clone(), Instant::now() + RETRY);
        let saved = (|| -> Result<speakers::identity::EnrollmentStore> {
            let _guard = self.enrollment_lock.lock().unwrap();
            let path = self.data.join("speakers.json");
            let mut store = if path.exists() { speakers::identity::EnrollmentStore::load(&path)? } else { speakers::identity::EnrollmentStore::default() };
            store.set_heimdall_voice(&key, voice.clone())?;
            store.save(&path)?;
            Ok(store)
        })();
        let saved = match saved {
            Ok(s) => s,
            Err(e) => {
                eprintln!("voice check: Heimdall's {key} voice not saved: {e:#}");
                return Ok(());
            }
        };
        self.heimdall_voice.retry.remove(&key);
        for d in self.discord.values() {
            let _ = d.actor.send(crate::speakers_runtime::Work::Store(saved.clone()));
        }
        eprintln!("voice check: Heimdall's {key} voice enrolled from {} silent lines ({} samples)", voice.lines, voice.embeddings.len());
        let _ = self.index.evidence.event(
            "heimdall_voice_enrolled",
            "heimdall",
            &[],
            capture::host_now_ns(),
            serde_json::json!({"schema":1,"voice":key,"recipe":voice.recipe,"lines":voice.lines,"samples":voice.embeddings.len()}),
        );
        self.heimdall_voice.profiles.insert(key, voice);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn enrollment_waits_for_the_published_encoder_file() {
        let dir = tempfile::tempdir().unwrap();
        let encoder = Encoder::start(dir.path().into(), Arc::new(Default::default()));
        assert!(!encoder.model_ready());
        let part = dir.path().join("ReDimNet2B6.onnx.part");
        std::fs::write(&part, b"fixture").unwrap();
        assert!(!encoder.model_ready());
        std::fs::rename(part, dir.path().join("ReDimNet2B6.onnx")).unwrap();
        assert!(encoder.model_ready());
    }

    #[test]
    fn verdicts_leave_a_gap_between_heimdall_and_another_voice() {
        assert_eq!(judge(0.53), Speaker::Heimdall, "the lowest echo window measured on 24 Oct");
        assert_eq!(judge(0.45), Speaker::Heimdall);
        assert_eq!(judge(0.42), Speaker::Unsure);
        assert_eq!(judge(0.40), Speaker::Unsure);
        assert_eq!(judge(0.39), Speaker::Other);
        assert_eq!(judge(0.26), Speaker::Other, "the highest window of Toby's own speech measured on 24 Oct");
        assert_eq!(judge(-0.02), Speaker::Other);
        assert_eq!(judge(f32::NAN), Speaker::Unsure, "a broken score is never a cut");
    }
    #[test]
    fn the_room_path_is_fixed_band_limited_and_at_the_echo_level() {
        let tone = |hz: f32| (0..32000).map(|i| (i as f32 * hz * 2. * std::f32::consts::PI / 16000.).sin() * 0.3).collect::<Vec<f32>>();
        let a = room_path(&tone(1000.));
        assert_eq!(a, room_path(&tone(1000.)), "the same profile every run");
        assert!((rms(&a[8000..]) - 0.0104).abs() < 0.002, "{}", rms(&a[8000..]));
        // Bass is cut before the level is set: a 60 Hz hum comes out as mostly the noise floor.
        let low = room_path(&[tone(60.), tone(1000.)].concat());
        assert!(rms(&low[4000..24000]) < 0.6 * rms(&low[40000..60000]), "{} {}", rms(&low[4000..24000]), rms(&low[40000..60000]));
        assert!(room_path(&vec![0.; 16000]).iter().all(|v| v.abs() <= 0.0053), "silence: the noise floor only");
    }
    #[test]
    fn a_profile_holds_each_line_as_rendered_and_through_the_room_at_both_speeds() -> Result<()> {
        let line: Vec<f32> = (0..40000).map(|i| ((i as f32) * 0.05).sin() * 0.2).collect();
        let long: Vec<f32> = (0..160000).map(|i| ((i as f32) * 0.03).sin() * 0.2).collect();
        let mut seen = vec![];
        let mut embed = |x: &[f32]| { seen.push(x.len()); let mut v = vec![0.; 192]; v[seen.len() % 192] = 1.; Embedding::new(v) };
        let p = profile(&[line.clone(), long], 1.25, &mut embed, 7)?;
        assert_eq!((p.embeddings.len(), p.lines, p.recipe.as_str(), p.enrolled_ms), (8, 2, RECIPE, 7));
        assert!(seen.iter().all(|n| *n <= speakers::embedding::WINDOW_SAMPLES), "{seen:?}");
        assert_eq!(seen[0], 40000);
        assert!(seen[2] < 40000, "Toby's speed is faster: a shorter line");
        let p = profile(&[line], 1.0, &mut |_| Embedding::new([1.; 192].to_vec()), 0)?;
        assert_eq!(p.embeddings.len(), 2, "natural speed only once");
        assert!(profile(&[vec![0.1; 100]], 1.0, &mut |_| unreachable!(), 0).is_err());
        Ok(())
    }
    #[test]
    fn similarity_is_the_best_sample_of_the_closest_voice() -> Result<()> {
        let unit = |i: usize| { let mut v = vec![0.; 192]; v[i] = 1.; Embedding::new(v).unwrap() };
        let voice = |e: Vec<Embedding>, recipe: &str| HeimdallVoice { embeddings: e, recipe: recipe.into(), lines: 1, enrolled_ms: 0 };
        let s = State::new([("drama3".to_string(), voice(vec![unit(0), unit(1)], RECIPE)), ("supertonic".to_string(), voice(vec![unit(2)], "old"))].into(), None, None);
        assert_eq!(s.similarity(&unit(1)), Some(("drama3".into(), 1.)));
        assert_eq!(s.similarity(&unit(2)).unwrap().0, "supertonic");
        assert!(s.similarity(&unit(5)).unwrap().1.abs() < 1e-6);
        assert!(s.enrolled("drama3", RECIPE) && !s.enrolled("supertonic", RECIPE), "an old recipe enrols again");
        assert!(!s.enrolled("drama3", &recipe_for(&crate::speech_voice::Route::Jarvis)), "new Drama 3 weights enrol Jarvis again");
        assert_eq!(recipe_for(&crate::speech_voice::Route::Phonon("Edwin".into())), RECIPE);
        Ok(())
    }
}
