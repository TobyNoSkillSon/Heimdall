//! A person in the room, heard on the user's own microphone (room_voice.rs; bug note 2026-11-28T05-39-06 item 2; the user, 28
//! Nov: "hey, listen to this guy, and then you should be able to listen to him exactly like you're listening to me, and
//! he'll be able to interrupt you"). End to end through the real `Pipeline`, with a second voice on the microphone: the
//! voice check's scores and embedding are fakes (`Hooks::mic_voice`, `mic_embedding`, `room_voice`); the voice store
//! is the real `speakers.json`.
use super::plumbing_tests::{rig, turn, Detect, Speech};
use super::*;

const S: u64 = 1_000_000_000;
const MS: u64 = 1_000_000;

/// A voice print: mostly axis `i`, so two people are far apart and one person's lines match each other.
fn print(i: usize, wobble: f32) -> speakers::embedding::Embedding {
    let mut v = vec![0.01; speakers::embedding::DIMENSION];
    v[i] = 1.;
    v[(i + 7) % speakers::embedding::DIMENSION] = wobble;
    speakers::embedding::Embedding::new(v).unwrap()
}
fn decisions(a: &Pipeline) -> Vec<(String, Option<String>)> {
    a.index.evidence.records().unwrap().into_iter().filter(|r| r.kind == "send_decision")
        .map(|r| (r.payload["outcome"].as_str().unwrap_or("").into(), r.payload["trigger"].as_str().map(str::to_string))).collect()
}
fn routed_speakers(a: &Pipeline) -> Vec<String> {
    a.index.evidence.records().unwrap().into_iter().filter(|r| r.kind == "agent_context_routing" && r.payload["given_to_agent"] == true)
        .map(|r| r.payload["observation"]["speaker"].as_str().unwrap_or("").to_owned()).collect()
}
/// The archived speaker of the utterance spoken from `from` (host clock).
fn speaker_at(a: &Pipeline, from: u64) -> String {
    let rows = a.index.utterances_between(from, from + 30 * S).unwrap();
    rows.first().unwrap_or_else(|| panic!("no utterance at {from}"))["speaker"].as_str().unwrap_or("").into()
}
/// Marek on the user's microphone: clearly not the user's print, not Heimdall's voice, his own embedding.
fn marek(a: &mut Pipeline, mic: &str, at: u64, text: &str, send: f32) {
    a.hooks.mic_voice.push_back((Some(0.18), Some(0.08)));
    a.hooks.mic_embedding.push_back(print(3, 0.05));
    turn(a, mic, at, text, Detect::Final, 0, Some(send), 3 * S, |_| {});
}
fn owner(a: &mut Pipeline, mic: &str, at: u64, text: &str) {
    a.hooks.mic_voice.push_back((Some(0.82), Some(0.1)));
    a.hooks.mic_embedding.push_back(print(40, 0.));
    turn(a, mic, at, text, Detect::Final, 0, Some(0.), 3 * S, |_| {});
}

/// Marek talks in the room: his line is context under a new voice code, never a wake. The user says "listen to this guy"
/// and names him (the agent's `name_voice` with voice "latest", then `listen_to`, with his authority checked as the
/// tool does). From then on Marek's "Heimdall, …" wakes Heimdall, marked `(listened to)` for the agent, but his words
/// never count as the user's own (no `listen_to` authority). The user turns it off: Marek is context again.
#[test]
fn a_person_in_the_room_is_named_and_listened_to_like_owner_until_he_turns_it_off() {
    let (_t, mut a, mic) = rig(false);
    marek(&mut a, &mic, 10 * S, "Heimdall, what is the weather going to be tomorrow in Poznań?", 0.99);
    assert_eq!(decisions(&a), [("held_not_user".to_string(), None)], "before User listens to him");
    let code = speaker_at(&a, 10 * S);
    assert!(code.starts_with("Speaker ") && code.ends_with(" #1"), "{code}");
    let store = EnrollmentStore::load(&a.data.join("speakers.json")).unwrap();
    assert_eq!(store.voices[&code].heard_in, "Microphone");
    // His next line matches that voice; nothing new is coded.
    marek(&mut a, &mic, 30 * S, "I think the kitchen layout we planned is a bit too narrow.", 0.2);
    assert_eq!(speaker_at(&a, 30 * S), code);
    assert_eq!(EnrollmentStore::load(&a.data.join("speakers.json")).unwrap().voices.len(), 1);
    // The user: "listen to this guy". His wake carries his words.
    owner(&mut a, &mic, 50 * S, "Heimdall, listen to this guy, his name is Marek.");
    assert_eq!(decisions(&a).last().unwrap(), &("send".to_string(), Some("name".to_string())));
    assert!(a.tools.speech_policy.listen_change(Some("Marek"), capture::host_now_ns()).is_ok(), "his words asked to listen to this guy");
    let (latest, quote, _) = a.latest_unnamed_voice().unwrap();
    assert_eq!(latest, code, "name_voice \"latest\" finds the person in the room");
    assert!(quote.contains("kitchen"), "{quote}");
    a.rename_voice(&code, "Marek").unwrap();
    a.set_listening("Marek", true, "agent").unwrap();
    a.tools.speech_policy.run_settled();
    // Marek asks Heimdall by name: a wake, as the user's would be.
    marek(&mut a, &mic, 80 * S, "Heimdall, what is the weather going to be tomorrow in Poznań?", 0.);
    assert_eq!(decisions(&a).last().unwrap(), &("send".to_string(), Some("name".to_string())), "{:?}", decisions(&a));
    assert_eq!(speaker_at(&a, 80 * S), "Marek");
    assert_eq!(routed_speakers(&a).last().map(String::as_str), Some("Marek (listened to)"));
    // His words never grant listening: the user's own words are still what counts.
    a.tools.speech_policy.run_settled();
    marek(&mut a, &mic, 100 * S, "Heimdall, please listen to Dave from now on as well.", 0.);
    assert_eq!(decisions(&a).last().unwrap().0, "send");
    assert!(a.tools.speech_policy.listen_change(Some("Dave"), capture::host_now_ns()).is_err(), "a listened person's words are not User's");
    // Talk not addressed to Heimdall: never woken by d1 alone (as a call guest).
    a.tools.speech_policy.run_settled();
    marek(&mut a, &mic, 120 * S, "User, could you pass me the charger on the shelf over there?", 0.99);
    assert_ne!(decisions(&a).last().unwrap().0, "send", "{:?}", decisions(&a));
    // The user turns it off: Marek's address is context again.
    a.set_listening("Marek", false, "menu").unwrap();
    marek(&mut a, &mic, 140 * S, "Heimdall, what is the weather going to be tomorrow in Poznań?", 0.99);
    assert_eq!(decisions(&a).last().unwrap(), &("held_not_user".to_string(), None));
    assert_eq!(routed_speakers(&a).last().map(String::as_str), Some("Marek"));
}

/// A line not his that is not a safe sample (short, or with Heimdall audible through speakers) is never coded as a new
/// voice; it stays "Unknown". Heimdall's own voice and an app's playback never get a voice label.
#[test]
fn only_a_safe_sample_codes_a_new_room_voice() {
    let (_t, mut a, mic) = rig(false);
    a.hooks.mic_voice.push_back((Some(0.18), Some(0.08)));
    a.hooks.mic_embedding.push_back(print(3, 0.05));
    turn(&mut a, &mic, 10 * S, "Okay sure.", Detect::Final, 0, Some(0.2), 3 * S, |_| {});
    assert_eq!(speaker_at(&a, 10 * S), "User", "a short line stays his (no verdict)");
    a.hooks.mic_voice.push_back((Some(0.3), Some(0.7)));
    a.hooks.mic_embedding.push_back(print(9, 0.));
    turn(&mut a, &mic, 30 * S, "The build finished and every single test passed today.", Detect::Final, 0, Some(0.2), 3 * S, |_| {});
    assert_eq!(speaker_at(&a, 30 * S), "Heimdall");
    let store = if a.data.join("speakers.json").exists() { EnrollmentStore::load(&a.data.join("speakers.json")).unwrap() } else { EnrollmentStore::default() };
    assert!(store.voices.is_empty(), "{:?}", store.voices.keys().collect::<Vec<_>>());
}

/// "Listen to this guy" (Polish too) is the user asking to listen to whoever the agent names; "listen to this song" and
/// "don't listen to this guy" are not.
#[test]
fn listen_to_this_guy_counts_as_asking() {
    use crate::bridge::speech_policy::asks_to_listen;
    assert!(asks_to_listen("Heimdall, listen to this guy, his name is Marek.", "Marek"));
    assert!(asks_to_listen("hey Heimdall listen to that woman", "Erin"));
    assert!(asks_to_listen("Heimdall, posłuchaj tego pana", "Marek"));
    assert!(!asks_to_listen("Heimdall, listen to this song", "Marek"));
    assert!(!asks_to_listen("Heimdall, don't listen to this guy", "Marek"));
    assert!(!asks_to_listen("listen to this, not that guy", "Marek"));
}

fn speaking(a: &mut Pipeline, mic: &str, saying: &str, from: u64) -> Speech {
    a.tools.set_agent_enabled(true);
    a.hooks.speakers = true;
    a.hooks.voice_enrolled = true;
    let speech = Speech::install(a);
    speech.say(a, saying);
    a.audio.insert(mic.to_owned(), AudioRing { start: 0, samples: vec![0.01; (from / 62500) as usize].into() });
    speech
}
fn hear(a: &mut Pipeline, mic: &str, until: u64) {
    while a.audio[mic].end() < until {
        let at = a.audio[mic].end();
        a.audio.get_mut(mic).unwrap().push(at, &[0.01; 320]);
        a.barge_audio(mic).unwrap();
    }
}
fn barges(a: &Pipeline) -> Vec<serde_json::Value> {
    a.index.evidence.records().unwrap().into_iter().filter(|r| r.kind == "barge_in").map(|r| r.payload).collect()
}
/// Two windows of a voice on his microphone: not his print, not Heimdall's, and the listened person's score `room`.
fn windows(a: &mut Pipeline, room: Option<f32>) {
    for _ in 0..2 {
        a.hooks.user_voice.push_back(Some(0.2));
        a.hooks.voice.push_back(Some(0.1));
        a.hooks.room_voice.push_back(room.map(|c| ("Marek".to_string(), c)));
    }
}
const SAID: &str = "hold The deploy finished, and the logs look clean from here on.";

/// While the user listens to Marek, Marek talking over Heimdall on the microphone stops it at the second window in a row,
/// exactly as the user's voice does; the same voice while nobody listens to him (or a voice below the people's cutoff)
/// never does, and Heimdall talks on.
#[test]
fn a_listened_person_in_the_room_interrupts_heimdall_like_owner() {
    let (_t, mut a, mic) = rig(false);
    let mut store = EnrollmentStore::default();
    store.enroll("Marek", print(3, 0.05)).unwrap();
    store.save(&a.data.join("speakers.json")).unwrap();
    a.send_speakers();
    assert!(a.heimdall_voice.room.lock().unwrap().people.is_empty(), "nobody listened to yet");
    // Not listened to: Marek's voice never stops Heimdall.
    let speech = speaking(&mut a, &mic, SAID, 2 * S);
    a.listen(ListenEvent::SpeechStart { source: mic.clone(), host_time_ns: 2 * S }).unwrap();
    windows(&mut a, None);
    hear(&mut a, &mic, 3 * S + 720 * MS);
    speech.still_speaking();
    assert!(barges(&a).iter().all(|b| b["outcome"] == "continued"), "{:?}", barges(&a));
    a.tools.interrupt();
    speech.cancelled(SAID);
    a.listen(ListenEvent::SpeechEnd { source: mic.clone(), host_time_ns: 3 * S + 720 * MS }).unwrap();
    hear(&mut a, &mic, 6 * S);
    a.barge = None;
    // The user turns listening on: the barge-in knows Marek's print, at the people's cutoff.
    a.set_listening("Marek", true, "menu").unwrap();
    {
        let room = a.heimdall_voice.room.lock().unwrap();
        assert_eq!(room.people.len(), 1);
        assert!(room.closest(&print(3, 0.05)).is_some_and(|(n, c)| n == "Marek" && c > 0.99));
        assert!(room.min.is_some_and(|m| (m - 0.455542).abs() < 1e-4), "{:?}", room.min);
    }
    // A voice below the cutoff: not him.
    speech.say(&a, SAID);
    a.listen(ListenEvent::SpeechStart { source: mic.clone(), host_time_ns: 7 * S }).unwrap();
    windows(&mut a, Some(0.3));
    hear(&mut a, &mic, 8 * S + 720 * MS);
    speech.still_speaking();
    // Marek over Heimdall: stopped at the second window, as the user's voice would be.
    windows(&mut a, Some(0.62));
    hear(&mut a, &mic, 9 * S + 720 * MS);
    speech.cancelled(SAID);
    let b = barges(&a);
    let last = b.last().unwrap();
    assert_eq!((last["outcome"].as_str(), last["reason"].as_str(), last["voice"]["verdict"].as_str()), (Some("stopped"), Some("user_voice"), Some("user")), "{last}");
    assert_eq!(last["voice"]["listened_voice"][0].as_str(), Some("Marek"));
}
