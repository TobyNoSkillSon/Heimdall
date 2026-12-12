//! Silent send (night1206 silentsend, bug note 2026-12-06T21-17-24 point 2; pipeline/silent_send.rs), end to end
//! through the real `Pipeline` with stubbed decider answers and the fake Pi: d1's send wakes the agent at once; the
//! ack, the wake sound and agent speech wait until his turn has really ended; his words after the pause steer the run
//! when d1 calls them send or wait, and stay as before when it calls them not for Heimdall.
use super::plumbing_tests::{rig, turn, Detect};
use super::*;
use std::sync::atomic::AtomicUsize;
use std::time::{Duration, Instant};

const S: u64 = 1_000_000_000;
/// His pause while a scenario looks at the open turn: long, so a slow pipeline (a loaded machine) never ends the turn
/// before the scenario has looked.
const OPEN: Duration = Duration::from_secs(20);
/// The release the scenario then sets (`OwnerVoice::set_quiet`), instead of the real 2.2 s.
const QUIET: Duration = Duration::from_millis(400);

fn records(a: &Pipeline, kind: &str) -> Vec<serde_json::Value> {
    a.tools.speech_gate.journal.settle();
    a.index.evidence.records().unwrap().into_iter().filter(|r| r.kind == kind).map(|r| r.payload).collect()
}
fn acks(a: &Pipeline) -> Vec<serde_json::Value> {
    records(a, crate::bridge::speech_gate::KIND).into_iter().filter(|r| r["line"] == "ack").collect()
}
fn wakes(a: &Pipeline) -> usize {
    records(a, "agent_wake").len()
}
fn until(what: &str, within: Duration, done: impl Fn() -> bool) {
    let began = Instant::now();
    while !done() {
        assert!(began.elapsed() < within, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}
/// Agent on, speaking on, a take for "On it.", decider v3; the wake sound counted, bank lines logged.
fn silent_rig() -> (tempfile::TempDir, Pipeline, String, Arc<AtomicUsize>, Arc<std::sync::Mutex<Vec<(usize, bool)>>>) {
    let (t, mut a, mic) = rig(true);
    a.settings.speak_replies = true;
    a.hooks.decider_v3 = Some(true);
    let mut settings = speak::drama3::settings();
    settings["asr"] = serde_json::json!({"passed":true});
    a.tools.voice_bank.store().unwrap().insert(&voicebank::ClipMeta { origin: voicebank::Origin::Bank, line_id: Some("en_on_it".into()),
        text: "On it.".into(), language: "en".into(), voice: speak::drama3::VOICE.into(), generator: speak::drama3::GENERATOR.into(), settings },
        &speak::Audio { samples: vec![0.1; 20_000], sample_rate: 44100, first_audio_ms: 0., synthesis_ms: 0. }).unwrap();
    let played = Arc::new(AtomicUsize::new(0));
    let count = played.clone();
    a.tools.speech_policy.set_player(Arc::new(move || { count.fetch_add(1, Ordering::SeqCst); }));
    let log = crate::voice_bank::tests::probe(&a.tools, Duration::from_millis(1));
    a.tools.owner.set_quiet(OPEN);
    // The agent runs before his first line, so its start (the fake Pi's launch) is not inside his pause.
    a.agent = Some(AgentRuntime::start(a.settings.clone(), a.data.clone(), a.session.clone(), a.tools.clone(), a.ui).unwrap());
    a.agent.as_ref().unwrap().barrier().unwrap();
    (t, a, mic, played, log)
}
/// Every wake's turn completed and its speech left the queue.
fn settle(a: &Pipeline) {
    a.agent.as_ref().unwrap().barrier().unwrap();
    until("the wakes' turns", Duration::from_secs(30), || {
        let r = a.index.evidence.records().unwrap();
        let wakes = r.iter().filter(|r| r.kind == "agent_wake").count();
        r.iter().filter(|r| r.kind == "agent_reply" && r.payload["event"]["kind"] == "complete" && r.payload["event"]["query"] == true).count() >= wakes
    });
    crate::voice_bank::tests::wait_idle(&a.tools);
    until("the speech queue", Duration::from_secs(30), || { a.tools.speech_status(); !a.tools.agent_speech_busy() });
}

/// d1 sends "check the build log" with "On it.": the agent is woken at once, the ack waits. He goes on after the pause
/// ("and the deploy one too", which d1 alone calls wait, an addition still forming): his words go to the agent as a
/// steer of that turn at once, with no ack of their own, and the ack is held through them, not skipped. It plays once, after his turn has
/// ended, and the wake sound stays out (the ack stands for it).
#[test]
#[cfg_attr(feature = "relay-only", ignore = "drives the built-in agent (the fake Pi); Heimdall T3 has none: its relay-only path is the heimdall_t3_* tests")]
fn the_send_starts_the_agent_at_once_and_his_further_words_steer_it_while_the_ack_waits() {
    let (_t, mut a, mic, cue, log) = silent_rig();
    // The fake Pi's own reply waits until the ack has played (it would rightly skip the ack otherwise).
    let hold = a.data.join("hold-reply");
    std::fs::write(&hold, b"hold").unwrap();
    a.hooks.send_v3.push_back(Some("en_on_it".into()));
    turn(&mut a, &mic, 10 * S, "check the build log", Detect::Final, 0, None, 0, |_| {});
    until("the wake", Duration::from_secs(10), || wakes(&a) == 1);
    let decisions = records(&a, "send_decision");
    assert_eq!((decisions[0]["outcome"].as_str(), decisions[0]["turn_hold"].as_str()), (Some("send"), Some("opened")), "{:#}", decisions[0]);
    assert!(a.tools.owner.turn_open() && a.tools.voice_bank.ack_waiting() && log.lock().unwrap().is_empty(), "the agent works, nothing heard yet");
    // He goes on after the pause, talking for a while.
    a.hooks.send_choices.push_back(decide::send::Choice::Wait);
    turn(&mut a, &mic, 13 * S, "and the deploy one too", Detect::Final, 0, None, 0, |_| std::thread::sleep(Duration::from_millis(250)));
    until("the steer's wake", Duration::from_secs(10), || wakes(&a) == 2);
    let decisions = records(&a, "send_decision");
    assert_eq!((decisions[1]["choice"].as_str(), decisions[1]["trigger"].as_str(), decisions[1]["outcome"].as_str()),
        (Some("wait"), Some("open_turn"), Some("send")), "{:#}", decisions[1]);
    assert_eq!(decisions[1]["turn_hold"], "steer", "a steer opens no turn of its own");
    assert!(log.lock().unwrap().is_empty() && a.tools.voice_bank.ack_waiting(), "the ack waited through his words");
    std::thread::sleep(Duration::from_millis(200));
    assert!(log.lock().unwrap().is_empty(), "nothing in his pause");
    a.tools.owner.set_quiet(QUIET);
    until("the ack", Duration::from_secs(5), || log.lock().unwrap().len() == 1);
    let quiet = a.tools.owner.spoke_ago().unwrap();
    assert!(quiet >= QUIET, "the ack came after his turn ended, {quiet:?} after his last words");
    assert!(!a.tools.owner.turn_open());
    std::fs::remove_file(&hold).unwrap();
    settle(&a);
    let ack = acks(&a);
    let played: Vec<_> = ack.iter().filter(|r| r["outcome"] == "played").collect();
    assert_eq!(played.len(), 1, "{ack:#?}");
    assert_eq!(played[0]["text"], "On it.");
    assert!(ack.iter().any(|r| r["reason"] == pipeline_turn_steer()), "the steer has no ack of its own: {ack:#?}");
    assert_eq!(cue.load(Ordering::SeqCst), 0, "no wake sound on top of the ack");
    assert_eq!(wakes(&a), 2, "one send, one steer");
}
fn pipeline_turn_steer() -> &'static str {
    super::silent_send::TURN_STEER
}

/// d1's plain send (no line): the wake sound that used to ring at once waits for the end of his turn, then rings once.
#[test]
#[cfg_attr(feature = "relay-only", ignore = "drives the built-in agent (the fake Pi); Heimdall T3 has none: its relay-only path is the heimdall_t3_* tests")]
fn the_wake_sound_of_a_plain_send_waits_for_the_end_of_his_turn() {
    let (_t, mut a, mic, cue, _log) = silent_rig();
    let hold = a.data.join("hold-reply");
    std::fs::write(&hold, b"hold").unwrap();
    a.hooks.send_v3.push_back(None);
    turn(&mut a, &mic, 10 * S, "what time is it in Tokyo", Detect::Final, 0, None, 0, |_| {});
    until("the wake", Duration::from_secs(10), || wakes(&a) == 1);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(cue.load(Ordering::SeqCst), 0, "silent while his turn is open");
    a.tools.owner.set_quiet(QUIET);
    until("the sound", Duration::from_secs(5), || cue.load(Ordering::SeqCst) == 1);
    let quiet = a.tools.owner.spoke_ago().unwrap();
    assert!(quiet >= QUIET, "at the turn's end, {quiet:?} after his last words");
    std::fs::remove_file(&hold).unwrap();
    settle(&a);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(cue.load(Ordering::SeqCst), 1, "once");
}

/// Bug note 2026-12-07T15-52-56 (7 Dec 15:50:52, "Wake sound: skipped: owner_talking"): the send's turn hit its 30 s
/// limit while he was still talking, and the wake sound was dropped, so the send had no cue although wake_sound was
/// on. Now the sound waits for the gap in his speech and rings once; while he talks it never cuts in (within
/// `CUE_TALK_WAIT`), and with wake_sound off it stays silent.
#[test]
#[cfg_attr(feature = "relay-only", ignore = "drives the built-in agent (the fake Pi); Heimdall T3 has none: its relay-only path is the heimdall_t3_* tests")]
fn a_send_whose_turn_hits_its_limit_while_he_talks_still_has_its_cue() {
    for sound_on in [true, false] {
        let (_t, mut a, mic, cue, _log) = silent_rig();
        a.tools.speech_policy.set_cue_enabled(sound_on);
        let hold = a.data.join("hold-reply");
        std::fs::write(&hold, b"hold").unwrap();
        a.hooks.send_v3.push_back(None);
        turn(&mut a, &mic, 10 * S, "what time is it in Tokyo", Detect::Final, 0, None, 0, |_| {});
        until("the wake", Duration::from_secs(10), || wakes(&a) == 1);
        assert!(a.tools.owner.wake_sound_waiting() && a.tools.owner.turn_open());
        // He talks on (the room conversation of 15:50), and the turn reaches its limit mid-speech.
        a.tools.owner.set_cue_wait(Duration::from_secs(120));
        a.listen(ListenEvent::SpeechStart { source: mic.clone(), host_time_ns: 20 * S }).unwrap();
        a.tools.owner.set_turn_max(Duration::from_millis(1));
        until("the turn's limit", Duration::from_secs(5), || !a.tools.owner.turn_open());
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(cue.load(Ordering::SeqCst), 0, "never over his words");
        assert!(!records(&a, crate::bridge::speech_gate::KIND).iter().any(|r| r["line"] == "wake" && r["reason"] == "owner_talking"), "not dropped");
        // The gap in his speech: the cue.
        a.listen(ListenEvent::SpeechEnd { source: mic.clone(), host_time_ns: 25 * S }).unwrap();
        if sound_on {
            until("the cue", Duration::from_secs(10), || cue.load(Ordering::SeqCst) == 1);
        } else {
            until("the cue's skip", Duration::from_secs(10), || {
                records(&a, crate::bridge::speech_gate::KIND).iter().any(|r| r["line"] == "wake" && r["outcome"] == "skipped")
            });
        }
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(cue.load(Ordering::SeqCst), usize::from(sound_on), "once, and only with wake_sound on");
        std::fs::remove_file(&hold).unwrap();
        settle(&a);
    }
}

/// Through the real supervisor: a line the agent speaks while his turn is open waits; his words after the pause steer
/// the run without dropping it (the steer's wake carries no "not said" note), and it is said once his turn has ended.
#[test]
#[cfg_attr(feature = "relay-only", ignore = "drives the built-in agent (the fake Pi); Heimdall T3 has none: its relay-only path is the heimdall_t3_* tests")]
fn a_reply_held_for_his_turn_survives_his_steer_and_is_said_after() {
    struct Synth;
    impl speak::Synthesizer for Synth {
        fn synthesize(&mut self, _: &str, _: &str, _: &dyn Fn() -> bool) -> anyhow::Result<speak::Audio> {
            Ok(speak::Audio { samples: vec![0.1; 160], sample_rate: 16_000, first_audio_ms: 0., synthesis_ms: 0. })
        }
    }
    struct Quiet;
    impl speak::AudioOutput for Quiet {
        fn output(&mut self, _: &speak::Audio, _: &dyn Fn() -> bool) -> anyhow::Result<()> {
            Ok(())
        }
    }
    let (_t, mut a, mic, _cue, _log) = silent_rig();
    a.tools.test_held_speech_queue(Synth, Quiet);
    a.hooks.send_v3.push_back(None);
    turn(&mut a, &mic, 10 * S, "look at the failing test", Detect::Final, 0, None, 0, |_| {});
    a.agent.as_ref().unwrap().barrier().unwrap();
    assert!(a.tools.owner.turn_open());
    let line = "Opening the test log.";
    agent::mcp::ToolHost::speak(&*a.tools, line, "en", &a.tools.agent_enabled.permit().unwrap()).unwrap();
    a.hooks.send_choices.push_back(decide::send::Choice::Wait);
    turn(&mut a, &mic, 13 * S, "the one in the parser", Detect::Final, 0, None, 0, |_| std::thread::sleep(Duration::from_millis(150)));
    a.agent.as_ref().unwrap().barrier().unwrap();
    until("the steer's wake", Duration::from_secs(10), || wakes(&a) == 2);
    let said = |a: &Pipeline| -> Vec<String> {
        a.tools.speech_status();
        a.tools.send_context.lock().unwrap().snapshot().turns.iter().filter(|t| t.speaker == "Heimdall").map(|t| t.text.clone()).collect()
    };
    assert!(!said(&a).iter().any(|t| t == line), "not heard while his turn is open");
    assert!(a.tools.owner.turn_open());
    until("the steer's delivery", Duration::from_secs(10), || {
        a.index.evidence.records().unwrap().iter().any(|r| r.kind == "agent_send" && r.payload.to_string().contains("the one in the parser"))
    });
    let steer = a.index.evidence.records().unwrap().into_iter().rev().find(|r| r.kind == "agent_send" && r.payload.to_string().contains("the one in the parser")).unwrap().payload.to_string();
    assert!(!steer.contains("shown on the island as text") && !steer.contains(line), "the steer dropped nothing: {steer}");
    assert!(!said(&a).iter().any(|t| t == line), "still held after the steer");
    a.tools.owner.set_quiet(QUIET);
    until("the line said", Duration::from_secs(10), || said(&a).iter().any(|t| t == line));
    assert!(!a.tools.owner.turn_open());
    settle(&a);
    assert_eq!(said(&a).iter().filter(|t| *t == line).count(), 1, "said once");
}

/// Agent Off opens no turn: nothing would speak, and his next words go to the decider as before.
#[test]
fn agent_off_opens_no_turn() {
    let (_t, mut a, mic) = rig(false);
    a.hooks.send_choices.push_back(decide::send::Choice::Send);
    turn(&mut a, &mic, 10 * S, "check the build log", Detect::Final, 0, None, 0, |_| {});
    assert!(!a.tools.owner.turn_open());
    assert!(records(&a, "send_decision")[0].get("turn_hold").is_none());
}

// ---- review 7 Dec ----

/// d1's judgement still counts inside the open turn: a line it calls not for Heimdall (he turns to someone in the room)
/// is not steered. It is kept as before, nothing wakes, and the turn stays open for its remaining time.
#[test]
#[cfg_attr(feature = "relay-only", ignore = "drives the built-in agent (the fake Pi); Heimdall T3 has none: its relay-only path is the heimdall_t3_* tests")]
fn a_line_d1_calls_not_for_heimdall_inside_the_open_turn_is_not_steered() {
    let (_t, mut a, mic, _cue, _log) = silent_rig();
    let hold = a.data.join("hold-reply");
    std::fs::write(&hold, b"hold").unwrap();
    a.hooks.send_v3.push_back(None);
    turn(&mut a, &mic, 10 * S, "check the build log", Detect::Final, 0, None, 0, |_| {});
    until("the wake", Duration::from_secs(10), || wakes(&a) == 1);
    a.hooks.send_choices.push_back(decide::send::Choice::NotForHeimdall);
    turn(&mut a, &mic, 13 * S, "yeah I will be down for dinner in a minute", Detect::Final, 0, None, 0, |_| {});
    a.agent.as_ref().unwrap().barrier().unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let decisions = records(&a, "send_decision");
    assert_eq!((decisions[1]["choice"].as_str(), decisions[1]["outcome"].as_str()), (Some("not_for_heimdall"), Some("not_for_heimdall")), "{:#}", decisions[1]);
    assert!(decisions[1]["trigger"].is_null() && decisions[1].get("turn_hold").is_none(), "{:#}", decisions[1]);
    assert_eq!(wakes(&a), 1, "not steered");
    assert!(a.tools.owner.turn_open(), "the turn stays open for its remaining time");
    assert!(a.tools.send_context.lock().unwrap().pending_text().contains("down for dinner"), "kept as before: pending");
    a.tools.owner.set_quiet(QUIET);
    until("the turn's end", Duration::from_secs(5), || !a.tools.owner.turn_open());
    std::fs::remove_file(&hold).unwrap();
    settle(&a);
}

/// In a call the old behaviour stays: d1's send opens no turn, so nothing waits for one and his next line goes to d1
/// alone.
#[test]
#[cfg_attr(feature = "relay-only", ignore = "drives the built-in agent (the fake Pi); Heimdall T3 has none: its relay-only path is the heimdall_t3_* tests")]
fn no_turn_opens_in_a_call() {
    let (_t, mut a, mic, _cue, _log) = silent_rig();
    a.tools.speech_policy.other_line(capture::host_now_ns());
    assert!(a.tools.speech_policy.in_conversation(capture::host_now_ns()), "the call is live");
    a.hooks.send_v3.push_back(None);
    turn(&mut a, &mic, 10 * S, "check the build log", Detect::Final, 0, None, 0, |_| {});
    until("the wake", Duration::from_secs(10), || wakes(&a) == 1);
    let decisions = records(&a, "send_decision");
    assert_eq!(decisions[0]["outcome"], "send", "{:#}", decisions[0]);
    assert!(decisions[0].get("turn_hold").is_none(), "{:#}", decisions[0]);
    assert!(!a.tools.owner.turn_open() && !a.tools.owner.wake_sound_waiting());
    settle(&a);
}

/// A call that starts while his turn is open ends the steering (review, 7 Dec): his next line goes to d1 alone, as in
/// any call, and is not steered into the run.
#[test]
#[cfg_attr(feature = "relay-only", ignore = "drives the built-in agent (the fake Pi); Heimdall T3 has none: its relay-only path is the heimdall_t3_* tests")]
fn a_call_starting_inside_the_open_turn_stops_the_steering() {
    let (_t, mut a, mic, _cue, _log) = silent_rig();
    let hold = a.data.join("hold-reply");
    std::fs::write(&hold, b"hold").unwrap();
    a.hooks.send_v3.push_back(None);
    turn(&mut a, &mic, 10 * S, "check the build log", Detect::Final, 0, None, 0, |_| {});
    until("the wake", Duration::from_secs(10), || wakes(&a) == 1);
    assert!(a.tools.owner.turn_open(), "the send opened his turn");
    a.tools.speech_policy.other_line(capture::host_now_ns());
    assert!(a.tools.speech_policy.in_conversation(capture::host_now_ns()), "the call is live");
    a.hooks.send_choices.push_back(decide::send::Choice::Wait);
    turn(&mut a, &mic, 13 * S, "hang on I have got a call", Detect::Final, 0, None, 0, |_| {});
    a.agent.as_ref().unwrap().barrier().unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let decisions = records(&a, "send_decision");
    assert_ne!(decisions[1]["turn_hold"], "steer", "{:#}", decisions[1]);
    assert_ne!(decisions[1]["trigger"], "open_turn", "{:#}", decisions[1]);
    assert_eq!(wakes(&a), 1, "not steered");
    a.tools.owner.set_quiet(QUIET);
    until("the turn's end", Duration::from_secs(5), || !a.tools.owner.turn_open());
    std::fs::remove_file(&hold).unwrap();
    settle(&a);
}

/// The agent is switched off after the send, while the wake sound waits for his turn's end: the sound gives up at once
/// (its skip says why) instead of ringing at the turn's end.
#[test]
#[cfg_attr(feature = "relay-only", ignore = "drives the built-in agent (the fake Pi); Heimdall T3 has none: its relay-only path is the heimdall_t3_* tests")]
fn agent_off_after_the_send_gives_up_the_waiting_wake_sound() {
    let (_t, mut a, mic, cue, _log) = silent_rig();
    let hold = a.data.join("hold-reply");
    std::fs::write(&hold, b"hold").unwrap();
    a.hooks.send_v3.push_back(None);
    turn(&mut a, &mic, 10 * S, "what time is it in Tokyo", Detect::Final, 0, None, 0, |_| {});
    until("the wake", Duration::from_secs(10), || wakes(&a) == 1);
    assert!(a.tools.owner.wake_sound_waiting() && a.tools.owner.turn_open());
    a.tools.menu_intent(agent::delivery::StopReason::Agent, false);
    a.action(ui::UiAction::SetDryRun(true)).unwrap();
    until("the sound gives up", Duration::from_secs(5), || !a.tools.owner.wake_sound_waiting());
    assert!(a.tools.owner.turn_open(), "gave up before the turn's end");
    a.tools.owner.set_quiet(QUIET);
    until("the turn's end", Duration::from_secs(5), || !a.tools.owner.turn_open());
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(cue.load(Ordering::SeqCst), 0, "no sound after Agent Off");
    let wake: Vec<_> = records(&a, crate::bridge::speech_gate::KIND).into_iter().filter(|r| r["line"] == "wake").collect();
    assert!(wake.iter().any(|r| r["outcome"] == "skipped" && r["reason"] == "agent_off"), "{wake:#?}");
    let _ = std::fs::remove_file(&hold);
}
// ---- end ----
