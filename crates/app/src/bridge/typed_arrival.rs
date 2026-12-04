//! A typed message arriving (the Agent window's Send, the island's composer, a drop on the notch): the user, 30-31 Oct,
//! bug notes 2026-10-30T18-54-31 ("the same small ring as a voice wake, so he knows it arrived"),
//! 2026-10-30T18-57-22 ("a short spoken acknowledgement, the same way voice wakes do") and 2026-10-31T02-16-40 ("a
//! typed message should interrupt Heimdall's speech, the same way talking over it does").
//!
//! In order: Heimdall's speech stops (as `Stop` does), the wake sound plays (Wake Sound and its Bluetooth rule as for
//! a spoken wake), and once it has sounded an acknowledgement may say the message arrived. That ack is no separate
//! system (bug note 2026-11-30T10-26-47; "one place in code that decides when and what is played"): the
//! speech gate chooses and plays it exactly as a spoken wake's (bridge/speech_gate.rs `ack`), journalled in the same
//! shape with `via: "typed"`. A typed message has no decider verdict; the rule's line for its words' language and pool
//! stands in, and must fit his words like the decider's would (`voicebank::ack_gate`: a remark, a greeting or "be
//! quiet" gets nothing; a line that claims too much becomes "Got it."), and the reply-soon rule applies.
use super::*;

/// The ack waits for the wake sound to finish (Tink is 0.56 s) so the two never overlap.
pub(crate) const TYPED_ACK_AFTER_CUE: std::time::Duration = std::time::Duration::from_millis(650);
/// A seed for the ack's take, so two typed messages in a row do not repeat a take.
static TYPED_SEED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl Tools {
    pub(crate) fn typed_arrived(self: &Arc<Self>, text: &str) {
        // Cut by the user, as talking over it is (`talked_over` without claiming the turn): a line that never played is
        // told to the agent as unheard, never taken as said (review 1 Nov).
        self.speech_status();
        let jobs: Vec<u64> = self.speech_text.lock().unwrap().keys().copied().collect();
        self.cut_by_owner.lock().unwrap().extend(jobs);
        // Held lines stay: his message releases the newest (`Tools::stop_speech`).
        self.stop_speech();
        let cued = self.speech_policy.wake_sent(capture::host_now_ns());
        let wait = if cued { TYPED_ACK_AFTER_CUE } else { std::time::Duration::ZERO };
        // The reply-soon rule, from the ack's moment (his message is his last word: the wait is all there is).
        let reply_soon = super::speech_gate::reply_soon(self.speech_gate.expected_reply_ms(), wait.as_millis() as u64);
        let ask = super::speech_gate::AckAsk {
            via: super::speech_gate::Via::Typed,
            text,
            pick: super::speech_gate::Pick::Rule,
            through: 0,
            seed: TYPED_SEED.fetch_add(1, Ordering::Relaxed),
            utterance: "",
            source: "heimdall:typed",
            wait,
            speakers: crate::pipeline::output_route::current() == crate::pipeline::output_route::Route::Speakers,
            named: false,
            reply_soon,
            // Speaking off or another voice: nothing to open the bank for.
            closed: if !self.enabled.load(Ordering::Acquire) { Some("speaking_off") }
                else if !self.speech_voices.bank_matches() { Some("other_voice") } else { None },
            tell: super::speech_gate::Tell::Nothing,
            record: serde_json::json!({}),
        };
        if let Err(reason) = super::speech_gate::ack(self, ask) {
            if !matches!(reason, "speaking_off" | "other_voice") { eprintln!("voice: typed message ack skipped: {reason}"); }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::speech_gate as gate;
    use crate::voice_bank::tests::{probe, tools, wait_idle};
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    /// A Jarvis bank take for ack `id`.
    fn jarvis(tools: &Tools, id: &str, text: &str) {
        let mut settings = speak::drama3::settings();
        settings["asr"] = serde_json::json!({"passed":true});
        tools.voice_bank.store().unwrap().insert(&voicebank::ClipMeta { origin: voicebank::Origin::Bank, line_id: Some(id.into()),
            text: text.into(), language: "en".into(), voice: speak::drama3::VOICE.into(), generator: speak::drama3::GENERATOR.into(), settings },
            &speak::Audio { samples: vec![0.1; 900], sample_rate: 44100, first_audio_ms: 0., synthesis_ms: 0. }).unwrap();
    }
    /// Every `speech_line` record so far, once the lines settled and the journal wrote.
    fn lines(tools: &Tools) -> Vec<serde_json::Value> {
        wait_idle(tools);
        tools.speech_gate.journal.settle();
        let session = tools.archive_session.lock().unwrap().clone().unwrap();
        heimdall_archive::Journal::open(&session).unwrap().records().unwrap().into_iter().filter(|r| r.kind == gate::KIND).map(|r| r.payload).collect()
    }
    fn of(lines: &[serde_json::Value], line: &str) -> Vec<(String, String)> {
        lines.iter().filter(|r| r["line"] == line)
            .map(|r| (r["outcome"].as_str().unwrap_or("").to_owned(), r["reason"].as_str().unwrap_or("").to_owned())).collect()
    }
    fn cues(tools: &Tools) -> Arc<AtomicUsize> {
        let played = Arc::new(AtomicUsize::new(0));
        let count = played.clone();
        tools.speech_policy.set_player(Arc::new(move || { count.fetch_add(1, Ordering::SeqCst); }));
        played
    }
    struct Synth;
    impl speak::Synthesizer for Synth {
        fn synthesize(&mut self, _: &str, _: &str, _: &dyn Fn() -> bool) -> anyhow::Result<speak::Audio> {
            Ok(speak::Audio { samples: vec![0.; 160], sample_rate: 16_000, first_audio_ms: 0., synthesis_ms: 0. })
        }
    }
    struct Out;
    impl speak::AudioOutput for Out {
        fn output(&mut self, _: &speak::Audio, _: &dyn Fn() -> bool) -> anyhow::Result<()> {
            Ok(())
        }
    }

    /// Bug note 2026-11-30T10-26-47: a typed message's ack is no separate system. It goes through the speech gate's one
    /// chooser and one gate: the rule's line stands in for the decider's, fitted to his words by the same check
    /// ("be quiet" gets nothing), and the user talking skips it exactly as it skips a spoken wake's ack and a reply line.
    /// Until 30 Nov every typed message got a line by rule, with no fit and no reply-soon check (23 of 23 that morning).
    #[cfg_attr(feature = "public", ignore = "personal edition: acks are Jarvis's recorded lines; public speaks with Phonon only")]
    #[test]
    fn a_typed_messages_ack_goes_through_the_one_gate() {
        let _route = crate::remote::tests::ROUTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_t, tools) = tools();
        jarvis(&tools, "en_on_it", "On it.");
        jarvis(&tools, "en_will_do", "Will do.");
        jarvis(&tools, "en_got_it", "Got it.");
        let log = probe(&tools, Duration::from_millis(1));
        let cue = cues(&tools);
        tools.owner.set_quiet(Duration::from_millis(100));
        // He is talking as the message lands: the gate's turn skips the ack, as for every line.
        tools.voice("mic", true);
        tools.typed_arrived("Rename the island file please.");
        tools.voice("mic", false);
        std::thread::sleep(Duration::from_millis(150));
        // Quiet: the rule's line plays once the wake sound has sounded.
        tools.typed_arrived("Rename the island file please.");
        assert!(tools.voice_bank.ack_waiting(), "after the wake sound, never over it");
        wait_idle(&tools);
        assert_eq!(log.lock().unwrap().len(), 1, "played once");
        // "Be quiet": the same fit as the decider's line gets nothing.
        tools.typed_arrived("Be quiet.");
        let all = lines(&tools);
        assert_eq!(of(&all, "ack"), [("skipped".to_owned(), "owner_talking".to_owned()), ("played".into(), String::new()),
            ("skipped".into(), "asked_for_quiet".into())], "{all:#?}");
        let acks: Vec<_> = all.iter().filter(|r| r["line"] == "ack").collect();
        assert!(acks.iter().all(|r| r["via"] == "typed"), "{acks:#?}");
        assert!(["On it.", "Will do."].contains(&acks[1]["text"].as_str().unwrap()), "{:#}", acks[1]);
        assert_eq!(acks[1]["wait_ms"].as_f64(), Some(TYPED_ACK_AFTER_CUE.as_secs_f64() * 1000.));
        assert_eq!(log.lock().unwrap().len(), 1);
        assert_eq!(cue.load(Ordering::SeqCst), 3, "each message still rings");
        assert_eq!(of(&all, "wake").len(), 3, "and each ring is journalled");
    }

    /// Bug note 2026-11-30T10-26-47, item 4: every play or skip is journalled once with its reason, in one shape, for
    /// the main voice, the wake sound and acks alike, so one query on `speech_line` recounts them all.
    #[cfg_attr(feature = "public", ignore = "personal edition: acks are Jarvis's recorded lines; public speaks with Phonon only")]
    #[test]
    fn every_play_or_skip_is_one_record_in_one_shape() {
        let _route = crate::remote::tests::ROUTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_t, tools) = tools();
        jarvis(&tools, "en_on_it", "On it.");
        let _log = probe(&tools, Duration::from_millis(1));
        let _cue = cues(&tools);
        tools.test_held_speech_queue(Synth, Out);
        // The main voice: a final reply played.
        let job = tools.test_speak("The build passed.").unwrap();
        tools.speech_gate.queued(job, gate::Line::Final, "final-reply:r1", "The build passed.");
        tools.test_finish_speech().unwrap();
        // The user talks: the next reply line and a typed message's ack are both skipped, for the same reason.
        tools.voice("mic", true);
        tools.test_speak("And it is pushed.").unwrap();
        tools.test_finish_speech().unwrap();
        tools.typed_arrived("Open the build log please.");
        tools.voice("mic", false);
        let all = lines(&tools);
        assert_eq!(of(&all, "final"), [("played".to_owned(), String::new())], "{all:#?}");
        assert_eq!(of(&all, "reply"), [("skipped".to_owned(), "owner_talking".to_owned())], "{all:#?}");
        assert_eq!(of(&all, "ack"), [("skipped".to_owned(), "owner_talking".to_owned())], "{all:#?}");
        assert_eq!(of(&all, "wake"), [("played".to_owned(), String::new())], "{all:#?}");
        assert_eq!(all.len(), 4, "once each: {all:#?}");
        for r in &all {
            assert_eq!(r["schema"], 1, "{r:#}");
            assert!(r["line"].is_string() && r.get("reason").is_some(), "{r:#}");
            assert!(["played", "stopped", "skipped", "shown", "failed"].contains(&r["outcome"].as_str().unwrap()), "{r:#}");
        }
        assert_eq!(all[0]["text"], "The build passed.");
    }
}
