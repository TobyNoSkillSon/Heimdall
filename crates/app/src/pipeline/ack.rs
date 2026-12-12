//! Instant acknowledgement for a spoken wake: when the user's words go to the agent as a spoken wake (d1's send, his name,
//! "send it" or the follow-up window), Heimdall says a short recorded line in Jarvis's voice ("On it.", "Will do.").
//! Whether, when and what plays is the speech gate's (bridge/speech_gate.rs `ack`; bug note 2026-11-30T10-26-47,
//! "I would treat you talking and the short ack as one thing"): this file gathers the wake's facts (the
//! decider's pick, his quiet, the microphone, the reply timing) and hands them over. A typed message's ack goes to the
//! same gate (bridge/typed_arrival.rs).
//! - When: the main voice's rules. The user's turn first: never started while he talks, and in his pause it waits it out
//!   (bridge/hold.rs `QUIET_AFTER`), as a reply line does. Calls hold nothing (night 1127): on a call it plays like
//!   the main voice, quieter (`speech_policy::voice_gain`). `Settings::ack_delay_ms` (0 by default) adds a wait for his
//!   quiet since his last voiced audio; the island's send arrow and thinking dots wait for the same moment
//!   (`hold_island`). The wake itself is never held back for the ack (`voice_bank::play_ack_after` waits on its own
//!   thread).
//! - Before the reply: if agent speech, a barge-in, Stop or Speaking off comes first, the ack is skipped (never
//!   played after the reply has begun). The wake's line says so: `[Heimdall is saying: "On it." at 16:04:11, unless
//!   The user talks first]`.
//! - What: the decider's line (decider v3 and later), fitted to his words (`voicebank::ack_gate`), in the turn's
//!   language, and not right before an answer expected within the gate's `REPLY_SOON_MS`. His name on a call always
//!   gets the rule's line, past the fit and the reply-soon rule.
//! - The agent is told: its wake carries `[Heimdall already said: "On it." at 16:04:10]` (`Tools::take_ack_line`),
//!   so it does not repeat it or open with a second acknowledgement (the user: "the agent should receive that the
//!   decider decided to do a quick acknowledgement, so the agent knows what's happening").
//! - Not the user: while the ack sounds (and its tail), a microphone utterance lying wholly inside it is Heimdall's own
//!   voice, archived only (bridge/speech_policy.rs `own_sound`), and it counts as Heimdall audible for the barge-in
//!   and the reply hold like any bank line. Its text is noted as spoken (the barge-in's own-voice check).
//! - Talked over: the user starting to talk stops it at once where his microphone cannot hear Heimdall (headphones, or
//!   echo cancellation active). Through plain speakers his onset cannot be told from the ack's own echo, so there it
//!   plays to its end (about a second) unless the barge-in stops it.
//! - Quiet: Speaking or Listening off, Agent off (dry run), another voice than Jarvis, or Heimdall already talking.
//!   The wake sound does not also play when an ack does.
//! - Gone on 30 Nov: the ten-minute silence after any call line (`ACK_CALL_NS`, bug note 22 Oct 20:17), and dropping
//!   the ack where the main voice would wait for him.
use super::Pipeline;
use crate::bridge::speech_gate as gate;
use serde_json::json;
use std::sync::atomic::Ordering;

// ---- Decider v3 (night 23 Oct): the decider picks the line.

/// Which acknowledgement a wake gets. With decider v3 (`decide::send_v3`) the decider chooses: the line it picked
/// with its send, or nothing (its plain send). His name, "send it" and the follow-up window wake before d1 answers;
/// d1 still scores the same words just after, and its verdict picks their line or nothing (`Later`, `late_ack`;
/// "sometimes you acknowledge, sometimes you don't"). With v2 the rule picks a line for every spoken
/// wake, as before.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AckPlan {
    Rule,
    /// A voicebank ack id (`en_on_it`).
    Line(String),
    /// v3, a wake sent before d1 answered: the wake goes now without an ack or its sound, and d1's verdict on the
    /// same words decides (`Pipeline::late_ack`).
    Later,
    /// Nothing is said; the reason is journalled.
    Silent(&'static str),
}
impl Pipeline {
    /// Whether the loaded decider picks the ack line (v3 and later).
    pub(super) fn decider_picks_acks(&self) -> bool {
        #[cfg(test)]
        if let Some(v3) = self.hooks.decider_v3 {
            return v3;
        }
        decide::send_v3::Generation::shipped().picks_acks()
    }
    /// The user addressed Heimdall by name in `text` while on a call (`SpeechPolicy::in_conversation`, the same call
    /// state the main voice's level reads). Rule (5 Nov): answer the user by name in a call within about 2 s with a
    /// short line: the rule's line always plays, whatever the decider or the reply timing would say. It plays at the call
    /// level (`speech_policy::voice_gain`); only the user's own talking stops it (`ack_speech_start`; night 1127: guests
    /// do not).
    pub(super) fn named_in_call(&self, text: &str) -> bool {
        decide::send::addressed_by_name(text) && self.tools.speech_policy.in_conversation(self.ack_now())
    }
    /// `ack_plan` for a wake on `text`: a name address on a call always gets the rule's line now (`named_in_call`).
    pub(super) fn ack_plan_for(&self, decided: Option<Option<&str>>, text: &str) -> AckPlan {
        if self.named_in_call(text) {
            return AckPlan::Rule;
        }
        self.ack_plan(decided)
    }
    /// The plan for a wake: `decided` is the decider's verdict on these words (None: sent before it answered), and
    /// its line when it picked one.
    pub(super) fn ack_plan(&self, decided: Option<Option<&str>>) -> AckPlan {
        if !self.decider_picks_acks() {
            return AckPlan::Rule;
        }
        match decided {
            Some(Some(id)) => AckPlan::Line(id.to_owned()),
            Some(None) => AckPlan::Silent("decider_plain_send"),
            None => AckPlan::Later,
        }
    }
}

// ---- Decider v3, wakes sent before d1 answered.
//
// The wake goes at once with no ack and no wake sound. d1's verdict on the same words usually comes about 0.4 s later,
// well before the ack's moment. Its line then plays like any ack, by the speech gate's rules; its plain send, wait or
// not-for-Heimdall says nothing and the wake sound plays instead. The wake has already gone, so once the line actually
// plays the agent is told by a context note (no turn): `[Heimdall already said: "On it." at 16:04:11]`. The user talking
// at the verdict, a newer wake, or no verdict by the ack's moment (`LATE_GRACE_NS` at least): no line; the wake sound
// stands in unless he is talking.

/// The ack reason for the user's ⌃⌘\ (`Pipeline::force_wake`): no line, and the wake sound plays at once (bug note
/// 2026-11-21T20-13-04).
pub(crate) const FORCED_WAKE: &str = "forced_wake";
/// The least time d1 gets after the wake before the wake sound stands in for its line.
const LATE_GRACE_NS: u64 = 500_000_000;

/// A wake sent before d1 answered, waiting for its verdict on the same words.
pub(crate) struct LateAck {
    through: u64,
    source: String,
    utterance: String,
    text: String,
    /// Taken by whichever comes first: the verdict, or the wake sound's deadline.
    claimed: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Pipeline {
    /// The wake for `through` went with `AckPlan::Later`: hold its sound until d1's verdict or the ack's moment.
    /// False when nothing is held (he is talking: the sound plays now, as before).
    pub(super) fn defer_ack(&mut self, source: &str, through: u64, utterance: &str, text: &str) -> bool {
        let skipped = |a: &Self, reason: &'static str| {
            let mut record = gate::record(gate::Line::Ack);
            record["via"] = json!("spoken");
            record["outcome"] = json!("skipped");
            record["reason"] = json!(reason);
            record["utterance_id"] = json!(utterance);
            record["through"] = json!(through);
            record["late"] = json!(true);
            a.tools.speech_gate.journal.write(source, utterance, record);
        };
        let Some(&voice) = self.quiet_since.get(source) else {
            skipped(self, "owner_talking");
            return false;
        };
        let now = self.ack_now();
        let wait = self.ack_quiet_ns().saturating_sub(now.saturating_sub(voice)).max(LATE_GRACE_NS);
        let claimed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (claim, tools) = (claimed.clone(), self.tools.clone());
        let mut record = gate::record(gate::Line::Ack);
        record["via"] = json!("spoken");
        record["utterance_id"] = json!(utterance);
        record["through"] = json!(through);
        record["late"] = json!(true);
        let (journal_source, journal_utterance) = (source.to_owned(), utterance.to_owned());
        let spawned = std::thread::Builder::new().name("heimdall-ack-late".into()).spawn(move || {
            std::thread::sleep(std::time::Duration::from_nanos(wait));
            if !claim.swap(true, Ordering::AcqRel) {
                // No verdict by the ack's moment: no line, journalled once here (a verdict after it says nothing).
                record["outcome"] = json!("skipped");
                record["reason"] = json!("decider_too_late");
                tools.speech_gate.journal.write(&journal_source, &journal_utterance, record);
                // A path that leaves no sound says why (bug note 2026-11-21T20-13-04).
                // night1208 voice (bug note 2026-12-07T15-52-56): he is talking at the ack's moment: the sound waits
                // for a gap in his speech (pipeline/silent_send.rs `cue_after_his_talk`) instead of being lost.
                if tools.is_speaking() { super::silent_send::wake_sound_after_his_talk(&tools); }
                else { tools.speech_policy.wake_sent(capture::host_now_ns()); }
            }
        });
        if spawned.is_err() {
            skipped(self, "not_started");
            return false;
        }
        self.late_ack = Some(LateAck { through, source: source.into(), utterance: utterance.into(), text: text.into(), claimed });
        true
    }
    /// d1's verdict on words already sent as a wake (`explicit`): `decided` as in `ack_plan`, None without a verdict.
    pub(super) fn late_ack(&mut self, through: u64, decided: Option<Option<&str>>) {
        let Some(late) = self.late_ack.take_if(|l| l.through <= through) else { return };
        if late.through != through {
            return; // an older wake's: its deadline has the sound
        }
        if late.claimed.swap(true, Ordering::AcqRel) {
            return; // the deadline came first, and journalled it
        }
        // The user talking at the verdict: as for the main voice, no line starts over him (the speech gate's `turn`). Words
        // of his since the wake with him quiet now no longer drop it: it waits out his pause, as a reply would.
        let talked = self.tools.owner.ack_floor() == gate::Floor::Skipped;
        let plan = if talked {
            AckPlan::Silent("owner_talked_again")
        } else if self.dispatched_through > through {
            // A newer wake: his words reached the agent, which drops a waiting reply line too.
            AckPlan::Silent("newer_wake")
        } else {
            match decided {
                Some(Some(id)) => AckPlan::Line(id.to_owned()),
                Some(None) => AckPlan::Silent("decider_no_line"),
                None => AckPlan::Silent("no_decision"),
            }
        };
        let started = self.ack_with(&late.source, through, &late.utterance, &late.text, plan, true);
        // No line: the wake sound it held plays now, unless he is talking again.
        if !started && !talked && !self.settings.dry_run {
            self.tools.speech_policy.wake_sent(capture::host_now_ns());
        } else if !started && talked && !self.settings.dry_run {
            // night1208 voice (bug note 2026-12-07T15-52-56): no line over him, but the send keeps its cue: the
            // sound waits for a gap in his speech (pipeline/silent_send.rs `cue_after_his_talk`).
            super::silent_send::wake_sound_after_his_talk(&self.tools);
        } else if !started && talked {
            self.tools.speech_policy.wake_skipped("owner_talked_again");
        }
    }
}

impl Pipeline {
    /// Called as the user's words are handed to the agent as a wake, before the wake is sent. Whether an ack started.
    #[cfg(test)]
    pub(super) fn instant_ack(&mut self, source: &str, through: u64, utterance: &str, text: &str) -> bool {
        self.instant_ack_with(source, through, utterance, text, AckPlan::Rule)
    }
    /// `instant_ack` with the wake's plan (`AckPlan`).
    pub(super) fn instant_ack_with(&mut self, source: &str, through: u64, utterance: &str, text: &str, plan: AckPlan) -> bool {
        self.ack_with(source, through, utterance, text, plan, false)
    }
    /// The wake's facts, handed to the speech gate (bridge/speech_gate.rs `ack`), which decides, plays and journals.
    /// `late`: the wake has gone (`late_ack`), so the agent learns of the line by a context note once it plays.
    fn ack_with(&mut self, source: &str, through: u64, utterance: &str, text: &str, plan: AckPlan, late: bool) -> bool {
        let now = self.ack_now();
        let mut record = json!({"utterance_id":utterance,"source":source,"through":through});
        if late { record["late"] = json!(true); }
        let pick = match plan {
            AckPlan::Rule => gate::Pick::Rule,
            AckPlan::Line(id) => gate::Pick::Line(id),
            // Pending: d1's verdict decides and journals it (`late_ack`). With Agent off nothing will.
            AckPlan::Later if !self.settings.dry_run => return false,
            AckPlan::Later => {
                self.ack_skipped(source, utterance, record, "agent_off");
                return false;
            }
            AckPlan::Silent(reason) => {
                self.ack_skipped(source, utterance, record, reason);
                return false;
            }
        };
        // Agent off, Speaking off, or not his microphone (the primary Mac microphone, or the phone's live microphone:
        // 13 Nov, the phone is a full microphone; its ack goes to the phone, voice_bank.rs `play_line`).
        let closed = if self.settings.dry_run {
            Some("agent_off")
        } else if self.settings.paused || !self.settings.speak_replies || !self.tools.enabled.load(Ordering::Acquire) {
            Some("speaking_off")
        } else if !self.talk_mic(source) {
            Some("not_primary_microphone")
        } else {
            None
        };
        // His quiet so far, and what is left of `ack_delay_ms` (no quiet known: he is talking; the gate's turn says so).
        let last_voice = self.quiet_since.get(source).copied();
        let quiet = last_voice.map_or(0, |voice| now.saturating_sub(voice));
        if last_voice.is_some() { record["quiet_ms"] = json!(quiet as f64 / 1e6); }
        let wait = self.ack_quiet_ns().saturating_sub(quiet);
        let named = self.named_in_call(text);
        let ask = gate::AckAsk {
            via: gate::Via::Spoken,
            text,
            pick,
            through,
            seed: through,
            utterance,
            source,
            wait: std::time::Duration::from_nanos(wait),
            speakers: !self.ack_onset_is_owner(),
            named,
            reply_soon: self.reply_expected_soon(source),
            closed,
            tell: if late { gate::Tell::Note } else { gate::Tell::Wake },
            record,
        };
        gate::ack(&self.tools, ask).is_ok()
    }
    /// An acknowledgement decided against before the gate's own checks (the decider's plain send, Agent off), in the one
    /// journal shape.
    fn ack_skipped(&self, source: &str, utterance: &str, mut record: serde_json::Value, reason: &str) {
        record["schema"] = json!(1);
        record["line"] = json!(gate::Line::Ack.name());
        record["via"] = json!("spoken");
        record["outcome"] = json!("skipped");
        record["reason"] = json!(reason);
        self.tools.speech_gate.journal.write(source, utterance, record);
    }
    /// The user started talking on `source`: an ack playing stops when his microphone cannot be hearing the ack itself. Its
    /// outcome is journalled once by the player (`stopped`, `owner_talked_over`).
    /// Night 1130 (only a voice identified as his stops Heimdall): once his voice print exists, an
    /// onset (no voice known yet) stops nothing; his verified voice still stops the ack through the barge-in, which arms
    /// on voice-bank lines too (pipeline/barge_in.rs).
    pub(super) fn ack_speech_start(&mut self, source: &str) {
        if !self.primary_mic(source) || !self.tools.voice_bank.ack_playing() || self.voice_identity_on() {
            return;
        }
        if self.ack_onset_is_owner() {
            self.tools.voice_bank.stop_ack();
        }
    }
    /// Through headphones (or with echo cancellation on) a speech onset during the ack is the user, not the ack.
    fn ack_onset_is_owner(&self) -> bool {
        #[cfg(test)]
        return !self.hooks.speakers;
        #[cfg(not(test))]
        return !self.replay && super::output_route::current() != super::output_route::Route::Speakers;
    }
    /// Words on the user's microphone that lie wholly inside Heimdall's own sound (the wake sound, an acknowledgement and
    /// its tail): that sound, not the user. Judged by the words' own times: the speech detector dates an onset up to a
    /// second early (its pre-roll), which would put Heimdall's echo before the sound that made it. Without words, the
    /// detector's span `from_ns..to_ns` (0: none).
    pub(super) fn heard_own_sound(&self, source: &str, words: &[super::Word], from_ns: u64, to_ns: u64) -> bool {
        let (from, to) = match (words.first(), words.last()) {
            (Some(first), Some(last)) => (first.start_ns, last.end_ns),
            _ if from_ns != 0 => (from_ns, to_ns),
            _ => return false,
        };
        self.user_source(source) && (self.tools.speech_policy.cue_covers(from, to) || self.echo_verdict(source, words).is_some_and(|v| v.own()))
    }
    /// Words with Heimdall's own sound left out (each lying wholly inside it), for command matching: an echo of
    /// "Let me take a look." merged with the user's next words never becomes a screenshot.
    pub(super) fn without_own_sound(&self, source: &str, words: &[super::Word]) -> Vec<super::Word> {
        if !self.user_source(source) {
            return words.to_vec();
        }
        let words = self.echo_verdict(source, words).map_or_else(|| words.to_vec(), |v| v.kept(words));
        words.into_iter().filter(|w| !self.tools.speech_policy.cue_covers(w.start_ns, w.end_ns)).collect()
    }
    /// Whether the next reply is likely to start within the gate's `REPLY_SOON_MS` of the ack's moment (the median of the last
    /// five replies' first speech, `latency::expected_reply_ms`; none before three replies). Both count from his last
    /// voice; the moment is the delay's end, or now when that has passed (with 0, the wake's own moment).
    fn reply_expected_soon(&self, source: &str) -> bool {
        #[cfg(test)]
        let expected = self.hooks.expected_reply_ms;
        #[cfg(not(test))]
        let expected = crate::latency::expected_reply_ms();
        let quiet_ms = self.quiet_since.get(source).map_or(0, |&voice| self.ack_now().saturating_sub(voice) / 1_000_000);
        let moment = u64::from(self.settings.ack_delay_ms).max(quiet_ms);
        gate::reply_soon(expected, moment)
    }
    /// The user's quiet before the ack and the island's arrow and dots (`Settings::ack_delay_ms`, 0 by default).
    fn ack_quiet_ns(&self) -> u64 {
        u64::from(self.settings.ack_delay_ms) * 1_000_000
    }
    fn ack_now(&self) -> u64 {
        #[cfg(test)]
        if let Some(now) = self.hooks.ack_now {
            return now;
        }
        capture::host_now_ns()
    }
}

// ---- The island waits for the same moment ("That is an animation, but also speech").
//
// A spoken wake's send arrow and thinking dots show when the ack would sound: once the user has been quiet `ack_delay_ms`
// since his last voiced audio (`ack_quiet_ns`, the one setting for both). He talks again before then: the island waits
// for his quiet again (the ack itself is skipped for that turn; the agent is still working, so the dots come back once
// he has been quiet the same delay). Once shown, his talking no longer hides them.

impl Pipeline {
    /// A spoken wake from the user on `source` is being handed over: hold the island until the ack's moment.
    pub(super) fn hold_island(&mut self, source: &str) {
        let until = match self.quiet_since.get(source) {
            Some(&voice) if !self.tools.is_speaking() => voice.saturating_add(self.ack_quiet_ns()),
            _ => u64::MAX,
        };
        self.island_hold = Some((source.into(), until));
        self.send_island_hold();
    }
    /// The user's voice on `source` started (`talking`) or ended with his last voice at `voice`: a hold not yet over
    /// waits for his quiet again.
    pub(super) fn island_hold_voice(&mut self, source: &str, talking: bool, voice: u64) {
        let now = self.ack_now();
        let quiet = self.ack_quiet_ns();
        let Some((held, until)) = &mut self.island_hold else { return };
        if *until <= now {
            self.island_hold = None;
            return;
        }
        if held != source {
            return;
        }
        *until = if talking { u64::MAX } else { voice.saturating_add(quiet) };
        self.send_island_hold();
    }
    fn send_island_hold(&mut self) {
        let Some((_, until)) = self.island_hold else { return };
        let now = self.ack_now();
        let ms = (until != u64::MAX).then(|| (until.saturating_sub(now) / 1_000_000).min(u64::from(u32::MAX)) as u32);
        if ms == Some(0) {
            self.island_hold = None;
        }
        self.ui(ui::UiUpdate::IslandHold(ms));
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use crate::bridge::speech_gate as gate;
    use crate::voice_bank::tests::{probe, wait_idle};
    use std::time::{Duration, Instant};

    fn rig() -> (tempfile::TempDir, Pipeline, String) {
        let t = tempfile::tempdir().unwrap();
        let mut a = Pipeline::new(t.path().join("data"), t.path().join("missing-models"), Settings::default(), None, true).unwrap();
        let mic = crate::fake_source("mic", 0, 1);
        let id = mic.id.0.clone();
        a.source(mic);
        a.audio.insert(id.clone(), AudioRing { start: 0, samples: vec![0.01; 16000 * 120].into() });
        a.tools.set_agent_enabled(true);
        a.settings.dry_run = false;
        a.settings.speak_replies = true;
        // The waits these scenarios drive; the default is no added wait (`the_ack_comes_with_the_wake_by_default`).
        a.settings.ack_delay_ms = 2_000;
        (t, a, id)
    }
    /// A Jarvis bank take for `line` of `samples` at 44.1 kHz.
    fn jarvis(a: &Pipeline, line: &str, text: &str, lang: &str, samples: usize) -> i64 {
        let mut settings = speak::drama3::settings();
        settings["asr"] = serde_json::json!({"passed":true});
        a.tools.voice_bank.store().unwrap().insert(&voicebank::ClipMeta { origin: voicebank::Origin::Bank, line_id: Some(line.into()),
            text: text.into(), language: lang.into(), voice: speak::drama3::VOICE.into(), generator: speak::drama3::GENERATOR.into(), settings },
            &speak::Audio { samples: vec![0.1; samples], sample_rate: 44100, first_audio_ms: 0., synthesis_ms: 0. }).unwrap().clip_id
    }
    /// Every acknowledgement's one record (bridge/speech_gate.rs), once the lines settled and the journal wrote.
    fn acks(a: &Pipeline) -> Vec<serde_json::Value> {
        wait_idle(&a.tools);
        a.tools.speech_gate.journal.settle();
        a.index.evidence.records().unwrap().into_iter().filter(|r| r.kind == gate::KIND && r.payload["line"] == "ack").map(|r| r.payload).collect()
    }
    /// The user's line on the microphone ended (last voice at `end`), and its wake is being handed over at `now`.
    fn quiet(a: &mut Pipeline, mic: &str, end: u64, now: u64) {
        a.quiet_since.insert(mic.into(), end);
        a.hooks.ack_now = Some(now);
    }

    /// 13 Nov (the phone is a full microphone): the user's line on the phone's live microphone gets its ack too, and it is
    /// said on the phone (its wake made it a phone turn), not on the Mac.
    #[cfg(feature = "phone")]
    #[test]
    fn a_phone_mic_line_gets_its_ack_on_the_phone() {
        let (_t, mut a, _mic) = rig();
        jarvis(&a, "on_it", "On it.", "en", 900);
        jarvis(&a, "will_do", "Will do.", "en", 900);
        let phone = capture::SourceInfo::new(
            capture::SourceKind::Phone { kind: "airpods".into(), name: "AirPods".into(), capture: "headset".into(), voice_processing: true },
            capture::NativeFormat { sample_rate: 16_000, channels: 1 }, 2);
        let id = phone.id.0.clone();
        a.source(phone);
        a.settings.ack_delay_ms = 0;
        let log = probe(&a.tools, Duration::from_millis(1));
        let _g = crate::remote::tests::ROUTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (sub, rx) = crate::remote::HUB.subscribe(64);
        let turn = crate::remote::phone_mic_wake(Some("ack-obs"));
        quiet(&mut a, &id, 10_000_000_000, 12_600_000_000);
        assert!(a.instant_ack(&id, 3, "s:1", "Open Safari and start the timer."), "{:#?}", acks(&a));
        let began = Instant::now();
        let mut speak = None;
        while speak.is_none() && began.elapsed() < Duration::from_secs(3) {
            speak = rx.try_iter().find(|f| f.starts_with("event: speak\n")).map(|f| f.to_string());
            std::thread::sleep(Duration::from_millis(5));
        }
        let speak = speak.expect("the ack went to the phone");
        assert!(speak.contains(&format!("\"turn\":\"{turn}\"")) && speak.contains("\"audio\":"), "{speak}");
        wait_idle(&a.tools);
        assert!(log.lock().unwrap().is_empty(), "nothing on the Mac");
        crate::remote::phone_turn_failed();
        crate::remote::HUB.unsubscribe(sub);
    }

    #[cfg_attr(feature = "public", ignore = "personal edition: acks are Jarvis's recorded lines; public speaks with Phonon only")]
    #[test]
    fn ack_plays_after_quiet_in_the_turns_language_varies_and_tells_the_agent() {
        let (_t, mut a, mic) = rig();
        let on_it = jarvis(&a, "on_it", "On it.", "en", 900);
        jarvis(&a, "will_do", "Will do.", "en", 900);
        let pl = jarvis(&a, "pl_sprawdzam", "Sprawdzam.", "pl", 900);
        let log = probe(&a.tools, Duration::from_millis(1));
        quiet(&mut a, &mic, 10_000_000_000, 12_600_000_000);
        assert!(a.instant_ack(&mic, 3, "s:1", "Open Safari and start the timer."));
        wait_idle(&a.tools);
        let r = acks(&a);
        assert_eq!(r[0]["outcome"], "played", "{r:#?}");
        assert_eq!(r[0]["language"], "en");
        let first = r[0]["clip_id"].as_i64().unwrap();
        // The wake for these words carries the line, once.
        let line = a.tools.take_ack_line(Some(3)).unwrap();
        assert!(line.starts_with("[Heimdall already said: \"") && line.contains(" at ") && line.ends_with(']'), "{line}");
        assert!(a.tools.take_ack_line(Some(3)).is_none(), "said once");
        assert!(a.tools.recent_speech().contains(r[0]["text"].as_str().unwrap()), "noted as Heimdall's words");
        // The next action ack is a different line.
        assert!(a.instant_ack(&mic, 4, "s:2", "Build it."));
        wait_idle(&a.tools);
        let second = acks(&a)[1]["clip_id"].as_i64().unwrap();
        assert_ne!(first, second, "varied");
        assert!([first, second].contains(&on_it));
        // Polish words: no ack (English-only acks), not even last night's Polish take, nor an English one.
        assert!(!a.instant_ack(&mic, 5, "s:3", "Czy build już przeszedł?"));
        wait_idle(&a.tools);
        let r = &acks(&a)[2];
        assert_eq!((r["outcome"].as_str(), r["reason"].as_str(), r["language"].as_str()), (Some("skipped"), Some("no_clip_for_language"), Some("pl")), "{r:#}");
        assert!(r["clip_id"].is_null() && r["clip_id"].as_i64() != Some(pl));
        assert_eq!(log.lock().unwrap().len(), 2, "two clips played, once each");
        // One record per ack, in the speech gate's shape: two played, one skipped.
        let outcomes: Vec<_> = acks(&a).iter().map(|r| r["outcome"].as_str().unwrap().to_owned()).collect();
        assert_eq!(outcomes, ["played", "played", "skipped"]);
    }

    #[test]
    fn no_ack_before_quiet_while_talking_off_or_without_a_take_in_that_language() {
        let (_t, mut a, mic) = rig();
        jarvis(&a, "on_it", "On it.", "en", 900);
        let log = probe(&a.tools, Duration::from_millis(1));
        // He talks again.
        quiet(&mut a, &mic, 10_000_000_000, 12_600_000_000);
        a.tools.voice(&mic, true);
        assert!(!a.instant_ack(&mic, 1, "s:1", "Build it."));
        a.tools.voice(&mic, false);
        // Polish turn, only English takes: nothing.
        assert!(!a.instant_ack(&mic, 2, "s:2", "Zrób zrzut ekranu."));
        // Speaking off.
        a.settings.speak_replies = false;
        assert!(!a.instant_ack(&mic, 3, "s:3", "Build it."));
        a.settings.speak_replies = true;
        // Agent off (dry run).
        a.settings.dry_run = true;
        assert!(!a.instant_ack(&mic, 4, "s:4", "Build it."));
        let reasons: Vec<_> = acks(&a).iter().map(|r| r["reason"].as_str().unwrap().to_owned()).collect();
        assert_eq!(reasons, ["owner_talking", "no_clip_for_language", "speaking_off", "agent_off"]);
        assert!(log.lock().unwrap().is_empty(), "nothing played");
        assert!(a.tools.take_ack_line(Some(9)).is_none(), "and nothing told to the agent");
    }

    /// The ack waits 2.5 s of quiet, not 1.5 s (2 s). The wake reaches the ack
    /// about 1.6 s after his last word (measured on 22 Oct: 80 of 90 acks at 1.6–1.9 s), so it waits out the rest on its
    /// own; the wake is not held.
    #[cfg_attr(feature = "public", ignore = "personal edition: acks are Jarvis's recorded lines; public speaks with Phonon only")]
    #[test]
    fn the_ack_waits_out_its_quiet_without_holding_the_wake() {
        let (_t, mut a, mic) = rig();
        jarvis(&a, "on_it", "On it.", "en", 900);
        let log = probe(&a.tools, Duration::from_millis(1));
        // 1.7 s after his last voice: 300 ms to go.
        quiet(&mut a, &mic, 10_000_000_000, 11_700_000_000);
        let asked = Instant::now();
        assert!(a.instant_ack(&mic, 1, "s:1", "Build it."));
        assert!(asked.elapsed() < Duration::from_millis(250), "the wake goes at once: {:?}", asked.elapsed());
        assert!(log.lock().unwrap().is_empty() && a.tools.voice_bank.ack_waiting(), "not yet played");
        let line = a.tools.ack_said.lock().unwrap().clone().unwrap().1;
        assert!(line.starts_with("[Heimdall is saying: \"On it.\" at "), "{line}");
        let r = acks(&a);
        assert_eq!(r[0]["outcome"], "played", "{r:#?}");
        assert!((r[0]["wait_ms"].as_f64().unwrap() - 300.).abs() < 1., "{r:#?}");
        assert!(asked.elapsed() >= Duration::from_millis(300), "played at 2 s of quiet, not before");
        assert_eq!(log.lock().unwrap().len(), 1, "then played once");
        assert!(a.tools.take_ack_line(Some(1)).is_some(), "and the wake keeps its line");

        // 1.6 s: he talks again while it waits: never played, and the line is withdrawn while the wake has not taken it.
        quiet(&mut a, &mic, 20_000_000_000, 21_600_000_000);
        assert!(a.instant_ack(&mic, 2, "s:2", "Build it."));
        a.tools.voice(&mic, true);
        wait_idle(&a.tools);
        a.tools.voice(&mic, false);
        assert_eq!(log.lock().unwrap().len(), 1, "skipped");
        assert!(a.tools.take_ack_line(Some(2)).is_none(), "an ack that never played is not claimed");
    }

    /// The ack waits `Settings::ack_delay_ms` (2 s by default since; it was 2.5 s) after his last voiced audio, never
    /// less; his voice inside the wait cancels it for that turn; a reply that starts first wins. `quiet` is the clock.
    #[cfg_attr(feature = "public", ignore = "personal edition: acks are Jarvis's recorded lines; public speaks with Phonon only")]
    #[test]
    fn the_ack_delay_is_a_setting_and_his_voice_or_a_reply_inside_it_cancels_the_ack() {
        let (_t, mut a, mic) = rig();
        jarvis(&a, "on_it", "On it.", "en", 900);
        let reply = jarvis(&a, "reply", "The build passed.", "en", 900);
        // Each line sounds 50 ms, so the waiting ack sees the reply going (it looks every 10 ms).
        let log = probe(&a.tools, Duration::from_millis(50));
        assert_eq!(Settings::default().ack_delay_ms, 0, "no added wait by default");
        // 2 s of quiet already: it plays now.
        quiet(&mut a, &mic, 10_000_000_000, 12_000_000_000);
        assert!(a.instant_ack(&mic, 1, "s:1", "Build it."));
        wait_idle(&a.tools);
        let r = acks(&a);
        assert_eq!((r[0]["outcome"].as_str(), r[0]["wait_ms"].as_f64()), (Some("played"), Some(0.)), "{r:#?}");
        // A millisecond short of 2 s: it waits that millisecond, never plays early.
        quiet(&mut a, &mic, 20_000_000_000, 21_999_000_000);
        assert!(a.instant_ack(&mic, 2, "s:2", "Build it."));
        let r = acks(&a);
        assert_eq!((r[1]["outcome"].as_str(), r[1]["wait_ms"].as_f64()), (Some("played"), Some(1.)), "{r:#?}");
        wait_idle(&a.tools);
        assert_eq!(log.lock().unwrap().len(), 2);

        // Set to 4 s: at 2.6 s of quiet it still waits 1.4 s.
        a.settings.ack_delay_ms = 4_000;
        quiet(&mut a, &mic, 30_000_000_000, 32_600_000_000);
        assert!(a.instant_ack(&mic, 3, "s:3", "Build it."));
        assert!(a.tools.voice_bank.ack_waiting() && log.lock().unwrap().len() == 2, "not at 2 s any more");
        // He talks again inside it: cancelled, and it never comes back for this turn once he stops.
        a.tools.voice(&mic, true);
        wait_idle(&a.tools);
        a.tools.voice(&mic, false);
        std::thread::sleep(Duration::from_millis(50));
        assert!(!a.tools.voice_bank.ack_waiting());
        assert_eq!(log.lock().unwrap().len(), 2, "never played");
        assert!(a.tools.take_ack_line(Some(3)).is_none(), "and not claimed to the agent");
        let r = acks(&a);
        assert_eq!((r[2]["outcome"].as_str(), r[2]["reason"].as_str(), r[2]["wait_ms"].as_f64()), (Some("skipped"), Some("owner_talking"), Some(1_400.)), "{r:#?}");

        // The reply is ready before the wait ends: the reply plays, the ack is skipped.
        quiet(&mut a, &mic, 40_000_000_000, 42_600_000_000);
        assert!(a.instant_ack(&mic, 4, "s:4", "Build it."));
        crate::voice_bank::play(&a.tools, reply, a.tools.voice_bank.epoch(), "s:4").unwrap();
        wait_idle(&a.tools);
        assert_eq!(log.lock().unwrap().len(), 3, "only the reply played");
        assert!(a.tools.take_ack_line(Some(4)).is_none());
    }

    /// ("That is an animation, but also speech"): the island's send arrow and thinking dots wait for
    /// the ack's own moment, one setting (`ack_delay_ms`) for both. His voice before it holds the island until he has
    /// been quiet that long again; once shown, his talking no longer hides it.
    #[cfg_attr(feature = "public", ignore = "personal edition: acks are Jarvis's recorded lines; public speaks with Phonon only")]
    #[test]
    fn the_island_and_the_ack_wait_for_the_same_moment() {
        let (_t, mut a, mic) = rig();
        jarvis(&a, "on_it", "On it.", "en", 900);
        let _log = probe(&a.tools, Duration::from_millis(1));
        let holds = |a: &Pipeline| -> Vec<Option<u32>> {
            a.hooks.ui.lock().unwrap().iter().filter_map(|u| match u { ui::UiUpdate::IslandHold(ms) => Some(*ms), _ => None }).collect()
        };
        for (through, delay) in [(1, 2_000), (2, 3_000)] {
            a.settings.ack_delay_ms = delay;
            a.hooks.ui.lock().unwrap().clear();
            // The wake leaves 1.6 s after his last voice.
            quiet(&mut a, &mic, through * 10_000_000_000, through * 10_000_000_000 + 1_600_000_000);
            a.hold_island(&mic);
            assert!(a.instant_ack(&mic, through, &format!("s:{through}"), "Build it."));
            assert_eq!(acks(&a).last().unwrap()["wait_ms"].as_f64(), Some(f64::from(delay - 1_600)));
            assert_eq!(holds(&a), [Some(delay - 1_600)], "the island waits exactly as long as the ack");
            wait_idle(&a.tools);
        }
        // He talks again before the moment (3 s now): held while he talks, then until he has been quiet 3 s again.
        a.hooks.ui.lock().unwrap().clear();
        quiet(&mut a, &mic, 30_000_000_000, 31_600_000_000);
        a.hold_island(&mic);
        a.hooks.ack_now = Some(31_800_000_000);
        a.island_hold_voice(&mic, true, 31_800_000_000);
        a.hooks.ack_now = Some(34_000_000_000);
        a.island_hold_voice(&mic, false, 33_000_000_000);
        assert_eq!(holds(&a), [Some(1_400), None, Some(2_000)]);
        // Shown at 36 s: his voice no longer hides it.
        a.hooks.ack_now = Some(36_000_000_000);
        a.island_hold_voice(&mic, true, 36_000_000_000);
        assert_eq!(holds(&a).len(), 3);
        // Talking when the wake goes: held until his quiet.
        a.hooks.ui.lock().unwrap().clear();
        a.quiet_since.remove(&mic);
        a.hold_island(&mic);
        assert_eq!(holds(&a), [None]);
    }

    /// No added wait. With the default delay (0) the ack and the island come as the wake goes, about
    /// 1.6 s after his last voice; however long the delay, handing over the wake never waits for either (both return at
    /// once and the wait runs on the ack's own thread); his voice inside a delay still cancels the ack.
    #[test]
    #[cfg_attr(feature = "relay-only", ignore = "drives the built-in agent (the fake Pi); Heimdall T3 has none: its relay-only path is the heimdall_t3_* tests")]
    fn the_ack_comes_with_the_wake_by_default_and_never_holds_the_wake() {
        let (_t, mut a, mic) = rig();
        jarvis(&a, "on_it", "On it.", "en", 900);
        let log = probe(&a.tools, Duration::from_millis(1));
        let holds = |a: &Pipeline| -> Vec<Option<u32>> {
            a.hooks.ui.lock().unwrap().iter().filter_map(|u| match u { ui::UiUpdate::IslandHold(ms) => Some(*ms), _ => None }).collect()
        };
        a.settings.ack_delay_ms = Settings::default().ack_delay_ms;
        quiet(&mut a, &mic, 10_000_000_000, 11_600_000_000);
        a.hold_island(&mic);
        assert!(a.instant_ack(&mic, 1, "s:1", "Build it."));
        assert_eq!(acks(&a)[0]["wait_ms"].as_f64(), Some(0.), "at the wake: no added wait");
        assert_eq!(holds(&a), [Some(0)], "the island shows at the wake too");
        wait_idle(&a.tools);
        assert_eq!(log.lock().unwrap().len(), 1);
        // The longest delay: the wake's side still returns at once.
        a.settings.ack_delay_ms = crate::settings::MAX_ACK_DELAY_MS;
        quiet(&mut a, &mic, 20_000_000_000, 21_600_000_000);
        let asked = Instant::now();
        a.hold_island(&mic);
        assert!(a.instant_ack(&mic, 2, "s:2", "Build it."));
        assert!(asked.elapsed() < Duration::from_millis(100), "the wake is never held for the ack: {:?}", asked.elapsed());
        assert!(a.tools.voice_bank.ack_waiting());
        a.tools.voice(&mic, true);
        wait_idle(&a.tools);
        a.tools.voice(&mic, false);
        assert_eq!(log.lock().unwrap().len(), 1, "his voice inside the delay cancelled it");
        assert_eq!(acks(&a)[1]["wait_ms"].as_f64(), Some(8_400.));
    }

    /// He told Heimdall to go easy on Opus and heard "Stopping now." The decider's line passes the
    /// precision gate (`voicebank::ack_gate`): a stop line without a stop order becomes the neutral "Got it.", a remark
    /// gets nothing, and a fitting line plays as picked.
    #[cfg_attr(feature = "public", ignore = "personal edition: acks are Jarvis's recorded lines; public speaks with Phonon only")]
    #[test]
    fn the_deciders_line_plays_only_when_his_words_ask_for_it() {
        let (_t, mut a, mic) = rig();
        a.hooks.decider_v3 = Some(true);
        jarvis(&a, "en_stopping_now", "Stopping now.", "en", 900);
        jarvis(&a, "en_got_it", "Got it.", "en", 900);
        let log = probe(&a.tools, Duration::from_millis(1));
        quiet(&mut a, &mic, 10_000_000_000, 12_500_000_000);
        let line = |id: &str| super::AckPlan::Line(id.into());
        assert!(a.instant_ack_with(&mic, 1, "s:1", "By the way, go easy on Opus, okay? Not everything needs it.", line("en_okay_stopping")));
        wait_idle(&a.tools);
        assert!(!a.instant_ack_with(&mic, 2, "s:2", "I closed the website already.", line("en_stopping_now")));
        assert!(a.instant_ack_with(&mic, 3, "s:3", "Stop the download now.", line("en_stopping_now")));
        wait_idle(&a.tools);
        let r = acks(&a);
        assert_eq!((r[0]["text"].as_str(), r[0]["gated_from"].as_str()), (Some("Got it."), Some("en_okay_stopping")), "{r:#?}");
        assert_eq!((r[1]["reason"].as_str(), r[1]["gated_from"].as_str()), (Some("no_request"), Some("en_stopping_now")), "{r:#?}");
        assert_eq!((r[2]["text"].as_str(), r[2]["gated_from"].as_str()), (Some("Stopping now."), None), "{r:#?}");
        assert_eq!(log.lock().unwrap().len(), 2);
    }

    /// Fewer acks. When recent replies start within 2 s of the ack's moment (the delay's end, or
    /// the wake's moment once that has passed), the reply answers by itself and the ack is skipped.
    #[cfg_attr(feature = "public", ignore = "personal edition: acks are Jarvis's recorded lines; public speaks with Phonon only")]
    #[test]
    fn no_ack_when_the_reply_is_expected_right_behind_it() {
        let (_t, mut a, mic) = rig();
        jarvis(&a, "on_it", "On it.", "en", 900);
        let log = probe(&a.tools, Duration::from_millis(1));
        quiet(&mut a, &mic, 10_000_000_000, 12_500_000_000);
        a.hooks.expected_reply_ms = Some(3_500);
        assert!(!a.instant_ack(&mic, 1, "s:1", "Build it."));
        assert_eq!(acks(&a)[0]["reason"], "reply_expected_soon");
        // 2.5 s of quiet already, past the 2 s delay: the bar is 2.5 + 2 s. Replies that take longer: the ack plays.
        a.hooks.expected_reply_ms = Some(4_400);
        assert!(!a.instant_ack(&mic, 2, "s:2", "Build it."));
        a.hooks.expected_reply_ms = Some(4_500);
        assert!(a.instant_ack(&mic, 3, "s:3", "Build it."));
        wait_idle(&a.tools);
        // No delay (the default), the wake 1.6 s after his last voice: the bar is 3.6 s.
        a.settings.ack_delay_ms = 0;
        quiet(&mut a, &mic, 15_000_000_000, 16_600_000_000);
        a.hooks.expected_reply_ms = Some(3_500);
        assert!(!a.instant_ack(&mic, 4, "s:4", "Build it."));
        a.hooks.expected_reply_ms = Some(3_600);
        assert!(a.instant_ack(&mic, 5, "s:5", "Build it."));
        wait_idle(&a.tools);
        // A longer delay moves the bar with it.
        a.settings.ack_delay_ms = 4_000;
        a.hooks.expected_reply_ms = Some(5_500);
        quiet(&mut a, &mic, 20_000_000_000, 24_000_000_000);
        assert!(!a.instant_ack(&mic, 6, "s:6", "Build it."));
        assert_eq!(log.lock().unwrap().len(), 2);
    }

    /// Bug note 2026-11-30T10-26-47 ("I would treat you talking and the short ack as one thing"): calls hold
    /// nothing for the main voice since night 1127, so an ack on a call plays like the main voice, at once and named or
    /// not. Until 30 Nov acks stayed silent for ten minutes after any call line unless he said Heimdall's name
    /// (`ACK_CALL_NS`; three acks dropped that week as `in_conversation`).
    #[cfg_attr(feature = "public", ignore = "personal edition: acks are Jarvis's recorded lines; public speaks with Phonon only")]
    #[test]
    fn an_ack_on_a_call_plays_like_the_main_voice() {
        let (_t, mut a, mic) = rig();
        a.settings.ack_delay_ms = 0;
        jarvis(&a, "on_it", "On it.", "en", 900);
        let log = probe(&a.tools, Duration::from_millis(1));
        // A guest's line a moment ago: the call is live (the host clock: the voice level reads it as the line starts).
        let now = capture::host_now_ns();
        a.tools.speech_policy.other_line(now);
        quiet(&mut a, &mic, now, now + 1_600_000_000);
        assert!(a.tools.speech_policy.in_conversation(now + 1_600_000_000));
        assert!(a.instant_ack(&mic, 1, "s:1", "Build the island again."), "{:#?}", acks(&a));
        // And three minutes after the call's last line, where the old rule kept quiet for ten.
        quiet(&mut a, &mic, now + 180_000_000_000, now + 181_600_000_000);
        wait_idle(&a.tools);
        assert!(a.instant_ack(&mic, 2, "s:2", "Build it."), "{:#?}", acks(&a));
        let r = acks(&a);
        assert_eq!(r.iter().map(|r| r["outcome"].as_str().unwrap()).collect::<Vec<_>>(), ["played", "played"], "{r:#?}");
        assert_eq!(log.lock().unwrap().len(), 2);
        assert_eq!(a.tools.test_levels.lock().unwrap().first().copied(), Some(crate::bridge::speech_policy::CALL_VOICE_GAIN),
            "at the main voice's call level");
    }

    /// Bug note 2026-11-30T10-26-47: the user talking treats an ack exactly as a main-voice line (bridge/hold.rs). While he
    /// talks it never starts; in his pause (`QUIET_AFTER`) it waits it out and then plays. Until 30 Nov an ack was
    /// dropped outright whenever he was in that pause or had talked again.
    #[cfg_attr(feature = "public", ignore = "personal edition: acks are Jarvis's recorded lines; public speaks with Phonon only")]
    #[test]
    fn an_ack_while_owner_talks_behaves_like_a_main_voice_line() {
        let (_t, mut a, mic) = rig();
        a.settings.ack_delay_ms = 0;
        jarvis(&a, "on_it", "On it.", "en", 900);
        let log = probe(&a.tools, Duration::from_millis(1));
        let pause = Duration::from_millis(300);
        a.tools.owner.set_quiet(pause);
        quiet(&mut a, &mic, 10_000_000_000, 11_600_000_000);
        // Talking: a main-voice line would be skipped (`Floor::Skipped`), and so is the ack.
        a.tools.voice(&mic, true);
        assert_eq!(a.tools.owner.ack_floor(), gate::Floor::Skipped);
        assert!(!a.instant_ack(&mic, 1, "s:1", "Build it."));
        // His pause: a main-voice line waits it out (`Floor::Held`); the ack waits too, then plays.
        a.tools.voice(&mic, false);
        assert_eq!(a.tools.owner.ack_floor(), gate::Floor::Held);
        let asked = Instant::now();
        assert!(a.instant_ack(&mic, 2, "s:2", "Build it."));
        assert!(a.tools.voice_bank.ack_waiting() && log.lock().unwrap().is_empty(), "waiting for his pause to end");
        let line = a.tools.ack_said.lock().unwrap().clone().unwrap().1;
        assert!(line.starts_with("[Heimdall is saying: \"On it.\""), "the wake says it may still be cut: {line}");
        wait_idle(&a.tools);
        assert!(asked.elapsed() >= pause - Duration::from_millis(50), "not before his pause ended: {:?}", asked.elapsed());
        assert_eq!(log.lock().unwrap().len(), 1, "then played");
        // He takes up his sentence inside the pause: skipped, as a waiting reply line would be.
        a.tools.voice(&mic, true);
        a.tools.voice(&mic, false);
        assert!(a.instant_ack(&mic, 3, "s:3", "Build it."));
        a.tools.voice(&mic, true);
        wait_idle(&a.tools);
        a.tools.voice(&mic, false);
        assert_eq!(log.lock().unwrap().len(), 1, "never played over him");
        let r = acks(&a);
        let got: Vec<_> = r.iter().map(|r| (r["outcome"].as_str().unwrap().to_owned(), r["reason"].as_str().unwrap_or("").to_owned())).collect();
        assert_eq!(got, [("skipped".into(), "owner_talking".into()), ("played".into(), String::new()), ("skipped".into(), "owner_talking".into())], "{r:#?}");
        assert_eq!(r[1]["waited_for_owner"], true);
    }

    /// Review 1130 #5: an ack never starts while a voice not yet judged is open on his microphone, however long the
    /// speaker check takes (the hold's `VERIFY_MAX` once let it start over him at 3 s), and the check runs for a
    /// waiting ack (the barge-in's hold check) so a verdict can end the wait. Once the voice ends, his pause, then it
    /// plays.
    #[cfg_attr(feature = "public", ignore = "personal edition: acks are Jarvis's recorded lines; public speaks with Phonon only")]
    #[test]
    fn a_waiting_ack_never_starts_over_an_unverified_voice() {
        let (_t, mut a, mic) = rig();
        a.settings.ack_delay_ms = 0;
        jarvis(&a, "on_it", "On it.", "en", 900);
        let log = probe(&a.tools, Duration::from_millis(1));
        a.tools.owner.set_quiet(Duration::from_millis(100));
        a.tools.owner.set_verify_max(Duration::from_millis(50));
        quiet(&mut a, &mic, 10_000_000_000, 11_600_000_000);
        a.tools.owner.verify(&mic, true);
        a.tools.voice(&mic, true);
        assert_eq!(a.tools.owner.ack_floor(), gate::Floor::Held, "an unjudged onset holds it");
        assert!(a.instant_ack(&mic, 1, "s:1", "Build it."));
        assert!(a.barge_wanted(&mic), "the speaker check runs for the waiting ack");
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(a.tools.owner.ack_floor(), gate::Floor::Held, "still held past VERIFY_MAX");
        assert!(log.lock().unwrap().is_empty(), "never started while the voice is open");
        a.tools.voice(&mic, false);
        wait_idle(&a.tools);
        assert_eq!(log.lock().unwrap().len(), 1, "played after the voice ended and his pause");
    }

    /// 5 Nov: answer the user by name in a call within about 2 s with a short line. On a call his name always gets
    /// the rule's line at once: decider v3 does not hold it for d1's verdict (which may pick nothing), and a reply
    /// expected soon does not skip it. Off a call, or without his name, the decider's plan stands as before.
    #[cfg_attr(feature = "public", ignore = "personal edition: acks are Jarvis's recorded lines; public speaks with Phonon only")]
    #[test]
    fn on_a_call_his_name_always_gets_the_short_line_at_once() {
        let (_t, mut a, mic) = rig();
        a.hooks.decider_v3 = Some(true);
        a.settings.ack_delay_ms = 0;
        jarvis(&a, "on_it", "On it.", "en", 900);
        let log = probe(&a.tools, Duration::from_millis(1));
        a.tools.speech_policy.other_line(400_000_000_000);
        quiet(&mut a, &mic, 590_000_000_000, 591_600_000_000);
        a.hooks.expected_reply_ms = Some(1_000);
        let named = "Heimdall, can you check the build?";
        // A call line a moment ago: the call is live (`SpeechPolicy::in_conversation`, the main voice's call state).
        a.tools.speech_policy.other_line(589_000_000_000);
        assert_eq!(a.ack_plan_for(None, named), super::AckPlan::Rule, "not held for d1");
        assert_eq!(a.ack_plan_for(Some(None), named), super::AckPlan::Rule, "d1's plain send does not silence it");
        assert_eq!(a.ack_plan_for(None, "Can you check the build?"), super::AckPlan::Later, "no name: the decider decides");
        let plan = a.ack_plan_for(None, named);
        assert!(a.instant_ack_with(&mic, 1, "s:1", named, plan), "{:#?}", acks(&a));
        wait_idle(&a.tools);
        assert_eq!(acks(&a)[0]["outcome"], "played", "at the wake, with no added wait");
        // Ten minutes after the call's last line: not a call any more, the decider's plan and the reply timing apply.
        quiet(&mut a, &mic, 1_010_000_000_000, 1_011_600_000_000);
        assert_eq!(a.ack_plan_for(None, named), super::AckPlan::Later);
        assert!(!a.instant_ack(&mic, 2, "s:2", named), "a reply expected soon skips it off a call");
        assert_eq!(acks(&a)[1]["reason"], "reply_expected_soon");
        assert_eq!(log.lock().unwrap().len(), 1);
    }

    /// Review 5 Nov: the in-call level (`CALL_VOICE_GAIN`) was set only when the agent queued speech, so his name's ack
    /// in a call played at full level, and after the call lines stayed quiet until the agent spoke. Now every line
    /// takes its level from the call state as it starts.
    #[cfg_attr(feature = "public", ignore = "personal edition: acks are Jarvis's recorded lines; public speaks with Phonon only")]
    #[test]
    fn in_a_call_the_ack_is_quieter_and_after_the_call_the_next_line_is_at_full_level() {
        let (_t, mut a, mic) = rig();
        a.settings.ack_delay_ms = 0;
        jarvis(&a, "on_it", "On it.", "en", 900);
        let log = probe(&a.tools, Duration::from_millis(1));
        let now = capture::host_now_ns();
        a.tools.speech_policy.other_line(now);
        quiet(&mut a, &mic, now, now + 2_600_000_000);
        assert!(a.instant_ack(&mic, 1, "s:1", "Heimdall, build it."), "{:#?}", acks(&a));
        wait_idle(&a.tools);
        assert_eq!(a.tools.test_levels.lock().unwrap().last().copied(), Some(crate::bridge::speech_policy::CALL_VOICE_GAIN), "quieter in the call");
        // The call is over (its last line long ago): the next line is at full level, with no agent speech between.
        a.tools.speech_policy.test_last_line(1);
        let later = capture::host_now_ns();
        quiet(&mut a, &mic, later, later + 2_600_000_000);
        assert!(a.instant_ack(&mic, 2, "s:2", "Build it."), "{:#?}", acks(&a));
        wait_idle(&a.tools);
        assert_eq!(a.tools.test_levels.lock().unwrap().last().copied(), Some(1.), "full level after the call");
        assert_eq!(log.lock().unwrap().len(), 2);
    }

    /// Review 23 Oct: a waiting ack that is skipped or fails on the player thread before its first sample is withdrawn
    /// too, with its reason.
    #[cfg_attr(feature = "public", ignore = "personal edition: acks are Jarvis's recorded lines; public speaks with Phonon only")]
    #[test]
    fn a_waiting_ack_that_never_starts_is_withdrawn() {
        let (_t, a, _mic) = rig();
        let _log = probe(&a.tools, Duration::from_millis(1));
        let (tx, rx) = std::sync::mpsc::channel();
        let waiting = crate::voice_bank::play_ack_after(&a.tools, 9_999, "s:1", true, Duration::from_millis(50), gate::record(gate::Line::Ack), move |r| {
            let _ = tx.send(r);
        });
        assert_eq!(waiting, Ok(crate::voice_bank::AckStart::Waiting));
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), Err("not_started"));
        wait_idle(&a.tools);
    }

    /// Decider v3: a wake sent before d1 answered holds its sound; d1's line on the same words then waits
    /// out the rest of the 2 s of quiet, plays, and only then is the agent told, by a context note (the wake has
    /// gone), never through a later wake's line.
    #[cfg_attr(feature = "public", ignore = "personal edition: acks are Jarvis's recorded lines; public speaks with Phonon only")]
    #[test]
    fn a_late_line_waits_out_the_quiet_then_plays_and_tells_the_agent() {
        let (_t, mut a, mic) = rig();
        jarvis(&a, "en_on_it", "On it.", "en", 900);
        let log = probe(&a.tools, Duration::from_millis(1));
        let cue = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = cue.clone();
        a.tools.speech_policy.set_player(std::sync::Arc::new(move || { count.fetch_add(1, Ordering::SeqCst); }));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        *a.tools.agent_commands.lock().unwrap() = Some(tx);
        // The wake left 1.6 s after his last word; d1 answers at 1.7 s: 300 ms to go.
        quiet(&mut a, &mic, 10_000_000_000, 11_600_000_000);
        assert!(a.defer_ack(&mic, 3, "s:3", "Heimdall, build it."));
        a.hooks.ack_now = Some(11_700_000_000);
        let asked = Instant::now();
        a.late_ack(3, Some(Some("en_on_it")));
        assert!(a.tools.voice_bank.ack_waiting(), "it waits out the rest");
        assert!(a.tools.ack_said.lock().unwrap().is_none(), "the wake is gone: no wake line");
        assert!(rx.try_recv().is_err(), "nothing told before it plays");
        let r = acks(&a);
        assert_eq!((r[0]["outcome"].as_str(), r[0]["late"].as_bool()), (Some("played"), Some(true)), "{r:#?}");
        assert!((r[0]["wait_ms"].as_f64().unwrap() - 300.).abs() < 1., "{r:#?}");
        assert!(asked.elapsed() >= Duration::from_millis(300), "at 2 s of quiet");
        assert_eq!(log.lock().unwrap().len(), 1);
        let deadline = Instant::now() + Duration::from_secs(2);
        let told = loop {
            if let Ok(crate::bridge::Command::Notice { id, text, .. }) = rx.try_recv() { break (id, text) }
            assert!(Instant::now() < deadline, "the agent was never told");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(told.0.starts_with("ack-said:") && told.1.starts_with("[Heimdall already said: \"On it.\" at "), "{told:?}");
        std::thread::sleep(Duration::from_millis(600));
        assert_eq!(cue.load(Ordering::SeqCst), 0, "the line stood for the wake sound");
    }

    /// Agent speech that is already going when the ack's moment comes wins: the ack never plays after the reply began.
    #[cfg_attr(feature = "public", ignore = "personal edition: acks are Jarvis's recorded lines; public speaks with Phonon only")]
    #[test]
    fn a_reply_already_speaking_skips_the_waiting_ack() {
        let (_t, mut a, mic) = rig();
        jarvis(&a, "on_it", "On it.", "en", 900);
        let reply = jarvis(&a, "reply", "The build passed.", "en", 44100);
        let log = probe(&a.tools, Duration::from_millis(200));
        quiet(&mut a, &mic, 10_000_000_000, 11_800_000_000);
        assert!(a.instant_ack(&mic, 1, "s:1", "Build it."));
        // A bank reply line takes the voice first (the same lock agent speech holds).
        crate::voice_bank::play(&a.tools, reply, a.tools.voice_bank.epoch(), "s:1").unwrap();
        wait_idle(&a.tools);
        assert_eq!(log.lock().unwrap().len(), 1, "only the reply played");
        assert!(a.tools.take_ack_line(Some(1)).is_none());
    }

    #[cfg_attr(feature = "public", ignore = "personal edition: acks are Jarvis's recorded lines; public speaks with Phonon only")]
    #[test]
    fn talking_over_stops_the_ack_through_headphones_but_not_its_own_echo_through_speakers() {
        let (_t, mut a, mic) = rig();
        jarvis(&a, "on_it", "On it.", "en", 44100 * 3);
        // A slow output: the ack is still playing when he starts.
        let log = probe(&a.tools, Duration::from_millis(400));
        quiet(&mut a, &mic, 10_000_000_000, 12_600_000_000);
        a.hooks.speakers = true;
        assert!(a.instant_ack(&mic, 1, "s:1", "Build it."), "it returns once the ack is playing");
        assert!(a.tools.voice_bank.ack_playing());
        assert!(a.tools.speech_policy.last_own_sound().is_some(), "through speakers its span is Heimdall's");
        a.ack_speech_start(&mic);
        assert!(a.tools.voice_bank.ack_playing(), "through speakers the onset may be the ack itself");
        wait_idle(&a.tools);
        a.hooks.speakers = false;
        a.hooks.ack_now = Some(20_000_000_000);
        let first = a.tools.speech_policy.last_own_sound();
        assert!(a.instant_ack(&mic, 2, "s:2", "Build it."));
        assert_eq!(a.tools.speech_policy.last_own_sound(), first,
            "through headphones the ack is not on his microphone: his words over it stay his (re-review 22 Oct)");
        std::thread::sleep(Duration::from_millis(20));
        a.ack_speech_start(&mic);
        wait_idle(&a.tools);
        assert!(!a.tools.voice_bank.ack_playing());
        assert!(acks(&a).iter().any(|r| r["outcome"] == "stopped"), "{:#?}", acks(&a));
        assert_eq!(log.lock().unwrap().len(), 2);
    }

    /// Review 22 Oct: an ack that never reaches the speaker is not claimed to the agent (the wake goes without its
    /// line, and so with its sound); a line left by a wake that never went out is never told to a later wake.
    #[cfg_attr(feature = "public", ignore = "personal edition: acks are Jarvis's recorded lines; public speaks with Phonon only")]
    #[test]
    fn an_ack_that_never_played_is_not_claimed_and_stale_lines_are_dropped() {
        let (_t, a, _mic) = rig();
        let _log = probe(&a.tools, Duration::from_millis(1));
        // A clip the store cannot read fails on the player thread, before any sample: the caller hears so at once.
        let asked = Instant::now();
        assert_eq!(crate::voice_bank::play_ack(&a.tools, 9_999, "s:1", true), Ok(false));
        assert!(asked.elapsed() < crate::voice_bank::ACK_START_WAIT, "a failure does not wait out the start wait");
        wait_idle(&a.tools);
        assert!(a.tools.recent_speech().is_empty(), "its words were never noted as Heimdall's");
        assert!(a.tools.speech_policy.last_own_sound().is_none(), "nor its span");
        // Stale: a line for wake 3 is dropped by wake 5, never carried into it.
        *a.tools.ack_said.lock().unwrap() = Some((3, "[old]".into()));
        assert!(a.tools.take_ack_line(Some(5)).is_none());
        assert!(a.tools.ack_said.lock().unwrap().is_none());
        // Its own wake takes it once.
        *a.tools.ack_said.lock().unwrap() = Some((6, "[new]".into()));
        assert!(a.tools.take_ack_line(Some(4)).is_none(), "an older wake does not take a newer line");
        assert_eq!(a.tools.take_ack_line(Some(6)).as_deref(), Some("[new]"));
    }

    #[test]
    fn the_acks_own_voice_on_the_microphone_is_heimdalls_not_owner() {
        let (_t, a, _mic) = rig();
        let p = &a.tools.speech_policy;
        p.own_sound(5_000_000_000, 6_400_000_000);
        assert!(p.cue_covers(5_100_000_000, 6_000_000_000), "the ack's echo lies wholly inside");
        assert!(!p.cue_covers(5_100_000_000, 7_000_000_000), "User talking past it is his");
        assert!(!p.cue_covers(4_000_000_000, 5_500_000_000), "speech that began before it is his");
    }
}
