//! The Mac's own output heard on his microphone, judged by its sound (pipeline/playback_echo.rs, bug note
//! 2026-11-27T19-36-02), end to end through the real `Pipeline` with synthetic audio: a played signal on an app's or
//! Heimdall's own tap, and the microphone hearing it delayed and quieter through a room, with or without Toby talking.
use super::plumbing_tests::{rig, turn, Detect, Speech};
use super::*;
use capture::playback_match::fixtures::{add_noise, room, voice};

const S: u64 = 1_000_000_000;
const MS: u64 = 1_000_000;
/// The 19:35:23 line as the recogniser heard the interview.
const GARBLED: &str = "and we read the creating process that we have equivalent or end gamers don't like.";

fn records(a: &Pipeline, kind: &str) -> Vec<serde_json::Value> {
    a.index.evidence.records().unwrap().into_iter().filter(|r| r.kind == kind).map(|r| r.payload).collect()
}
fn outcomes(a: &Pipeline) -> Vec<String> {
    records(a, "send_decision").iter().map(|d| d["outcome"].as_str().unwrap_or("").to_string()).collect()
}
fn mic_row(a: &Pipeline, from: u64) -> (String, String) {
    let rows = a.index.utterances_between(from, from + 30 * S).unwrap();
    rows.iter()
        .filter(|r| r["speaker"].as_str() != Some("audio"))
        .map(|r| (r["speaker"].as_str().unwrap_or("").to_string(), r["decision"]["status"].as_str().unwrap_or("").to_string()))
        .next()
        .unwrap_or_else(|| panic!("no microphone line at {from}: {rows:?}"))
}
/// A recorded app (a browser) or Heimdall's own output, as a capture source. Returns its id.
fn tap(a: &mut Pipeline, own: bool) -> String {
    let (name, bundle, pid) = if own { ("Heimdall", "dev.heimdall.t3app", std::process::id()) } else { ("ego lite", "com.citrolabs.ego.lite", 51149) };
    let info = capture::SourceInfo::new(
        capture::SourceKind::Process { name: name.into(), bundle_id: Some(bundle.into()), pid, birth_us: 1, owner: None, output_devices: vec![] },
        capture::NativeFormat { sample_rate: 16000, channels: 1 },
        1,
    );
    let id = info.id.0.clone();
    a.source(info);
    id
}
/// `seconds` of audio from `start`: what was played, and what the microphone heard. `echo`: the speakers' level at
/// the microphone (0: headphones); `toby`: his voice's level and its stretch (ms after `start`).
fn scene(seconds: f32, echo: f32, toby: Option<(f32, u64, u64)>) -> (Vec<f32>, Vec<f32>) {
    let played = voice(seconds, 210., 7);
    let mut mic = if echo > 0. { room(&played, 30, 250, 0.12, echo, 11) } else { vec![0.; played.len()] };
    if let Some((level, from, to)) = toby {
        let his = voice(seconds, 115., 23);
        let (a, b) = ((from * 16) as usize, ((to * 16) as usize).min(mic.len()));
        for i in a..b {
            mic[i] += level * his[i - a];
        }
    }
    add_noise(&mut mic, 0.0015, 5);
    (played, mic)
}
fn rings(a: &mut Pipeline, mic: &str, played: &str, start: u64, scene: &(Vec<f32>, Vec<f32>)) {
    a.audio.insert(played.into(), AudioRing { start, samples: scene.0.clone().into() });
    a.audio.insert(mic.into(), AudioRing { start, samples: scene.1.clone().into() });
}

/// The 19:35 incident: an interview in the browser through the speakers, heard faintly on the Shure and garbled past
/// the same-words rule, the browser's own utterance still open (no words yet), the voice check 0.33 against his
/// print, the decider saying send 0.93. The line is the browser's playback: "Unknown", never a wake.
#[test]
fn the_browser_heard_through_the_speakers_is_not_toby() {
    let (_t, mut a, mic) = rig(false);
    let app = tap(&mut a, false);
    let start = capture::host_now_ns() - 60 * S;
    let at = start + 8 * S;
    let s = scene(20., 0.05, None);
    // The browser's interview: one long utterance, still open when the microphone's line ends.
    a.listen(ListenEvent::SpeechStart { source: app.clone(), host_time_ns: start + S }).unwrap();
    a.hooks.mic_voice.push_back((Some(0.33), Some(0.41)));
    turn(&mut a, &mic, at, GARBLED, Detect::Final, 0, Some(0.93), S / 2, |a| rings(a, &mic, &app, start, &s));
    assert_eq!(mic_row(&a, at).0, "Unknown");
    assert_eq!(a.hooks.send.len(), 1, "app audio consumed a prediction");
    assert_eq!(records(&a, "send_decision")[0]["inference_skipped"], true);
    assert!(outcomes(&a).iter().all(|o| o != "send"), "{:?}", outcomes(&a));
    assert!(records(&a, "agent_wake").is_empty());
    let p = records(&a, "mic_playback");
    assert_eq!(p.len(), 1, "{p:?}");
    assert_eq!((p[0]["via"].as_str(), p[0]["app"].as_str()), (Some("audio"), Some("ego lite")));
    let e = records(&a, "mic_echo");
    assert_eq!(e[0]["verdict"], "playback", "{e:?}");
    assert_eq!(e[0]["source"].as_str(), Some(app.as_str()));
}

/// The open utterance alone (no audio rings): the browser was talking around the line, so a voice clearly unlike his
/// gets no benefit of the doubt (the second hole of 19:35: `app_audible` saw only finished words).
#[test]
fn an_app_still_talking_counts_as_talking() {
    let (_t, mut a, mic) = rig(false);
    let app = tap(&mut a, false);
    let at = capture::host_now_ns() - 30 * S;
    a.listen(ListenEvent::SpeechStart { source: app.clone(), host_time_ns: at - 20 * S }).unwrap();
    a.hooks.mic_voice.push_back((Some(0.33), Some(0.41)));
    turn(&mut a, &mic, at, GARBLED, Detect::Final, 0, Some(0.93), S / 2, |a| {
        a.audio.insert(mic.clone(), AudioRing { start: at - 5 * S, samples: vec![0.004; 20 * 16_000].into() });
    });
    assert_eq!(mic_row(&a, at).0, "Unknown");
    assert_eq!(records(&a, "mic_voice")[0]["reason"], "app_audible");
    assert_eq!(records(&a, "mic_voice")[0]["app_audible"], true);
    // Its speech ended long before: no longer talking around a later line.
    let (_t, mut a, mic) = rig(false);
    let app = tap(&mut a, false);
    a.listen(ListenEvent::SpeechStart { source: app.clone(), host_time_ns: at - 20 * S }).unwrap();
    a.listen(ListenEvent::SpeechEnd { source: app.clone(), host_time_ns: at - 15 * S }).unwrap();
    a.hooks.mic_voice.push_back((Some(0.33), Some(0.41)));
    turn(&mut a, &mic, at, GARBLED, Detect::Final, 0, Some(0.93), S / 2, |a| {
        a.audio.insert(mic.clone(), AudioRing { start: at - 5 * S, samples: vec![0.004; 20 * 16_000].into() });
    });
    assert_eq!(records(&a, "mic_voice")[0]["app_audible"], false);
}

/// His words over the video stay his and wake (his voice is far louder at his microphone than the speakers' echo),
/// and so do they through headphones, where the microphone hears none of it.
#[test]
fn his_voice_over_the_video_stays_his() {
    let line = "Heimdall can you pause the video for me please";
    for (echo, why) in [(0.05, "speakers"), (0., "headphones")] {
        let (_t, mut a, mic) = rig(false);
        let app = tap(&mut a, false);
        let start = capture::host_now_ns() - 60 * S;
        let at = start + 8 * S;
        // He talks from 7.8 s for 3 s, over the video that plays throughout.
        let s = scene(20., echo, Some((0.3, 7_800, 10_800)));
        a.listen(ListenEvent::SpeechStart { source: app.clone(), host_time_ns: start + S }).unwrap();
        a.hooks.mic_voice.push_back((None, None));
        turn(&mut a, &mic, at, line, Detect::Final, 0, Some(0.95), S / 2, |a| rings(a, &mic, &app, start, &s));
        assert_eq!(mic_row(&a, at).0, "User", "{why}: {:?}", records(&a, "mic_echo"));
        assert!(records(&a, "mic_playback").is_empty(), "{why}");
        assert_eq!(outcomes(&a).last().map(String::as_str), Some("send"), "{why}");
        let e = records(&a, "mic_echo");
        assert!(e.iter().all(|r| r["verdict"] != "playback"), "{why}: {e:?}");
    }
}

/// Heimdall's own output heard back (a reply, a persona's voice: both play from Heimdall's own process) is Heimdall's:
/// archived only, never his line, never decided.
#[test]
fn heimdalls_own_output_heard_back_is_heimdalls() {
    let (_t, mut a, mic) = rig(false);
    let own = tap(&mut a, true);
    let start = capture::host_now_ns() - 60 * S;
    let at = start + 8 * S;
    let s = scene(20., 0.08, None);
    a.hooks.mic_voice.push_back((None, None));
    turn(&mut a, &mic, at, "a persona's sentence the recogniser heard from the speakers", Detect::Final, 0, Some(0.93), S / 2, |a| rings(a, &mic, &own, start, &s));
    assert_eq!(mic_row(&a, at), ("Heimdall".to_string(), "archive_only".to_string()));
    assert!(outcomes(&a).is_empty());
    assert_eq!(records(&a, "mic_echo")[0]["own"], true);
    assert!(a.tools.send_context.lock().unwrap().snapshot().pending.is_empty());
    assert_eq!(a.hooks.send.len(), 1, "self playback did not reach inference");
}

/// A line his print verified as his is overruled only by a certain match: his own words with him talking stay his.
#[test]
fn a_verified_line_with_him_in_it_stays_his() {
    let (_t, mut a, mic) = rig(false);
    let app = tap(&mut a, false);
    let start = capture::host_now_ns() - 60 * S;
    let at = start + 8 * S;
    let s = scene(20., 0.05, Some((0.3, 7_800, 10_800)));
    a.hooks.mic_voice.push_back((Some(0.82), Some(0.1)));
    turn(&mut a, &mic, at, "Heimdall open the comparison page for the build", Detect::Final, 0, Some(0.97), S / 2, |a| rings(a, &mic, &app, start, &s));
    assert_eq!(mic_row(&a, at).0, "User");
}

/// Barge-in and the hold: Heimdall's own voice heard back through the speakers is never his voice stopping it, by its
/// sound, even when the voice check would have scored the window as him (a persona's voice can be near his).
#[test]
fn heimdalls_voice_heard_back_never_stops_it() {
    let (_t, mut a, mic) = rig(false);
    a.tools.set_agent_enabled(true);
    a.hooks.speakers = true;
    a.hooks.voice_enrolled = true;
    let speech = Speech::install(&a);
    let said = "hold Yes, it worked. The Shure heard my whole reply through the speakers, and it was correctly labelled as me.";
    speech.say(&a, said);
    let own = tap(&mut a, true);
    let (played, heard) = scene(8., 0.08, None);
    a.audio.insert(own.clone(), AudioRing { start: 0, samples: played.clone().into() });
    a.audio.insert(mic.clone(), AudioRing { start: 0, samples: heard[..32_000].to_vec().into() });
    a.listen(ListenEvent::SpeechStart { source: mic.clone(), host_time_ns: 2 * S }).unwrap();
    // Were the windows scored, they would stop Heimdall.
    for _ in 0..8 {
        a.hooks.user_voice.push_back(Some(0.8));
        a.hooks.voice.push_back(Some(0.1));
    }
    while a.audio[&mic].end() < 5 * S + 300 * MS {
        let at = a.audio[&mic].end();
        let i = (at / 62_500) as usize;
        a.audio.get_mut(&mic).unwrap().push(at, &heard[i..i + 320]);
        a.barge_audio(&mic).unwrap();
    }
    speech.still_speaking();
    let barges = records(&a, "barge_in");
    assert!(!barges.is_empty());
    assert!(barges.iter().all(|b| b["reason"] == "playback" && b["echo"]["own"] == true), "{barges:?}");
    assert_eq!(a.hooks.user_voice.len(), 8, "no window was scored");
    a.tools.interrupt();
    speech.cancelled(said);
}

/// Same playback reference and delay as the self-only case, with a verified
/// near-end voice throughout the command. Do not discard the barge-in.
#[test]
fn verified_owner_over_heimdalls_speakers_keeps_the_wake() {
    let (_t, mut a, mic) = rig(false);
    let own = tap(&mut a, true);
    let start = capture::host_now_ns() - 60 * S;
    let at = start + 8 * S;
    let s = scene(20., 0.08, Some((0.3, 7_800, 10_800)));
    a.hooks.mic_voice.push_back((Some(0.82), Some(0.1)));
    turn(&mut a, &mic, at, "Heimdall can you pause the video for me please",
        Detect::Final, 0, Some(0.97), S / 2, |a| rings(a, &mic, &own, start, &s));
    assert_eq!(mic_row(&a, at).0, "User");
    assert_eq!(outcomes(&a).last().map(String::as_str), Some("send"));
    assert!(a.hooks.send.is_empty());
}
