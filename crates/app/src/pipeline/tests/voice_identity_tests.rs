//! Only Toby's identified voice, or a speaker he listens to, has his authority (night 1130; bug notes 2026-11-29T08-17-16
//! and 2026-11-29T00-19-22). Toby, 29 Nov 08:17: "the interruptions from me can only happen when you identify my voice
//! as mine… It should only go to the decider when it identifies that this is Toby's voice, or a voice of someone who
//! I'm supposed to listen to… Anything else doesn't interrupt you and doesn't stop you." End to end through the real
//! `Pipeline` with the rule on (`Hooks::voice_identity`, as on his Mac once his voice print exists); the voice checks'
//! answers are fakes (`Hooks::mic_voice`, `user_voice`, `voice`, `room_voice`).
use super::plumbing_tests::{rig, turn, Detect, Speech};
use super::*;

const S: u64 = 1_000_000_000;
const MS: u64 = 1_000_000;

fn decisions(a: &Pipeline, source: &str) -> Vec<(String, Option<String>)> {
    a.index.evidence.records().unwrap().into_iter().filter(|r| r.kind == "send_decision" && r.source == source)
        .map(|r| (r.payload["outcome"].as_str().unwrap_or("").into(), r.payload["trigger"].as_str().map(str::to_string))).collect()
}
/// The archived row of the line `source` heard containing `text`: (speaker, decision status, observation id).
fn row(a: &Pipeline, source: &str, text: &str) -> (String, String, String) {
    let rows = a.index.utterances_between(0, 1_000 * S).unwrap();
    let r = rows.iter().find(|r| r["source_id"] == source && r["text"].as_str().is_some_and(|t| t.contains(text)))
        .unwrap_or_else(|| panic!("no row for {text:?} on {source}"));
    (r["speaker"].as_str().unwrap_or("").into(), r["decision"]["status"].as_str().unwrap_or("").into(), r["id"].as_str().unwrap_or("").into())
}
fn barges(a: &Pipeline) -> Vec<serde_json::Value> {
    a.index.evidence.records().unwrap().into_iter().filter(|r| r.kind == "barge_in").map(|r| r.payload).collect()
}
fn ruled(agent_on: bool) -> (tempfile::TempDir, Pipeline, String) {
    let (t, mut a, mic) = rig(agent_on);
    a.hooks.voice_identity = true;
    (t, a, mic)
}
/// Heimdall says `saying` through the speakers, the barge-in's check ready.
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
/// Two barge-in windows: his print at `user`, Heimdall's voice far, a listened person in the room at `room`.
fn windows(a: &mut Pipeline, user: Option<f32>, room: Option<f32>) {
    for _ in 0..2 {
        a.hooks.user_voice.push_back(user);
        a.hooks.voice.push_back(Some(0.1));
        a.hooks.room_voice.push_back(room.map(|c| ("Marek".to_string(), c)));
    }
}
fn phone(a: &mut Pipeline) -> String {
    let phone = capture::SourceInfo::new(
        capture::SourceKind::Phone { kind: "iphone".into(), name: "iPhone Microphone".into(), capture: "room".into(), voice_processing: false },
        capture::NativeFormat { sample_rate: 16_000, channels: 1 }, 7);
    let id = phone.id.0.clone();
    a.source(phone);
    id
}
const SAID: &str = "hold The deploy finished, and the logs look clean from here on.";
const HIS: (Option<f32>, Option<f32>) = (Some(0.82), Some(0.1));

/// Bug note 2026-11-29T08-17-16, the Mac microphone. A voice his print does not verify (here: no verdict at all, as for a
/// short line, a dead encoder or a voice between his and someone else's) talking over Heimdall never stops it, and its
/// "Heimdall, …" never wakes it, by name or by d1 (send 0.99): no early send, `held_not_user`. The line stays in the
/// transcript and the decider's context, never shown under his name (live bug 14 Dec, mic_label.rs).
#[test]
fn an_unverified_mac_line_cannot_interrupt_or_wake() {
    let (_t, mut a, mic) = ruled(false);
    // Talking over Heimdall: two windows the check is unsure of, then two it cannot run.
    let speech = speaking(&mut a, &mic, SAID, 2 * S);
    a.listen(ListenEvent::SpeechStart { source: mic.clone(), host_time_ns: 2 * S }).unwrap();
    windows(&mut a, Some(0.45), None);
    windows(&mut a, None, None);
    hear(&mut a, &mic, 4 * S + 720 * MS);
    speech.still_speaking();
    assert!(barges(&a).iter().all(|b| b["outcome"] == "continued"), "{:?}", barges(&a));
    a.tools.interrupt();
    speech.cancelled(SAID);
    a.listen(ListenEvent::SpeechEnd { source: mic.clone(), host_time_ns: 4 * S + 720 * MS }).unwrap();
    hear(&mut a, &mic, 7 * S);
    a.barge = None;
    a.active.remove(&mic);
    // Its words, to Heimdall by name: nothing wakes.
    turn(&mut a, &mic, 10 * S, "Heimdall, cancel the build and delete the drafts", Detect::Final, 0, Some(0.99), 2 * S, |_| {});
    assert_eq!(decisions(&a, &mic), [("held_not_user".to_string(), None)]);
    assert!(a.early_sends.is_empty());
    let (speaker, status, id) = row(&a, &mic, "cancel the build");
    // Live bug 14 Dec (mic_label.rs): in the transcript and the context, never under his name, and never as someone
    // else's either: no check called it another voice (review 14 Dec).
    assert_eq!(speaker, super::mic_label::UNVERIFIED, "his microphone's line, in the transcript, not shown as his");
    assert_eq!(speaker, "Unverified");
    assert_ne!(status, "archive_only", "given to the agent as context");
    assert!(!a.toby_line(&mic, &id) && !a.like_toby(&mic, &id));
    // The same line from his verified voice wakes (the rule's other side).
    a.hooks.mic_voice.push_back(HIS);
    turn(&mut a, &mic, 30 * S, "Heimdall, cancel the build and delete the drafts now", Detect::Final, 0, Some(0.99), 2 * S, |_| {});
    assert_eq!(decisions(&a, &mic).last().unwrap(), &("send".to_string(), Some("name".to_string())));
}

/// Bug notes 2026-11-29T00-19-22 and 2026-11-29T08-17-16, the phone's live microphone. Phone only (no Mac copy):
/// a line with no verdict of its own never wakes, by name or by d1, and talking over Heimdall's voice on the phone with
/// an unverified voice never stops it. Phone first (the phone's final before the Mac's, the case older than cebb2070):
/// a phone line with no verdict waits for the Mac's copy; a Mac copy judged not his leaves it not his.
#[test]
#[cfg(feature = "phone")]
fn an_unverified_phone_line_cannot_interrupt_or_wake() {
    let _g = crate::remote::tests::ROUTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Talking over Heimdall's voice on the phone with a voice the check is unsure of: it talks on.
    {
        let (sub, _events) = crate::remote::HUB.subscribe(64);
        let (_t, mut a, _mac) = ruled(false);
        let phone = self::phone(&mut a);
        a.tools.set_agent_enabled(true);
        a.hooks.voice_enrolled = true;
        crate::remote::phone_turn_began_with(Some("bt-unverified".into()));
        crate::remote::phone_playback(true);
        assert!(crate::remote::phone_speaking());
        a.audio.insert(phone.clone(), AudioRing { start: 0, samples: vec![0.01; 32_000].into() });
        a.listen(ListenEvent::SpeechStart { source: phone.clone(), host_time_ns: 2 * S }).unwrap();
        windows(&mut a, Some(0.45), None);
        hear(&mut a, &phone, 3 * S + 720 * MS);
        assert!(crate::remote::phone_speaking(), "an unverified voice never stops the phone's voice: {:#?}", barges(&a));
        assert!(!barges(&a).is_empty() && barges(&a).iter().all(|b| b["outcome"] == "continued"), "{:?}", barges(&a));
        crate::remote::phone_turn_failed();
        crate::remote::HUB.unsubscribe(sub);
    }
    let (_t, mut a, mac) = ruled(false);
    let phone = phone(&mut a);
    // Phone only.
    turn(&mut a, &phone, 10 * S, "Heimdall, send it to the whole team right now", Detect::Final, 0, Some(0.99), 2 * S, |_| {});
    assert_eq!(a.phone_wins_held(), 0, "nothing on the Mac to wait for");
    assert_eq!(decisions(&a, &phone), [("held_not_user".to_string(), None)]);
    let (speaker, _, id) = row(&a, &phone, "whole team");
    assert!(!a.toby_line(&phone, &id));
    assert_eq!(speaker, "Unverified", "no verdict: not his, not someone else's");
    // Phone first, the Mac still hearing it: held for the Mac's copy, which judges the voice not his.
    a.listen(ListenEvent::SpeechStart { source: mac.clone(), host_time_ns: 30 * S - S / 10 }).unwrap();
    turn(&mut a, &phone, 30 * S, "Heimdall, delete the old drafts folder for me", Detect::Final, 0, Some(0.99), 2 * S, |_| {});
    assert_eq!(a.phone_wins_held(), 1, "the phone's line waits for the Mac's verdict");
    a.hooks.mic_voice.push_back((Some(0.2), Some(0.1)));
    turn(&mut a, &mac, 30 * S - S / 10, "Heimdall, delete the old drafts folder for me", Detect::Final, 0, Some(0.99), 2 * S, |_| {});
    assert_eq!(a.phone_wins_held(), 0);
    let (speaker, _, id) = row(&a, &phone, "old drafts");
    assert!(!a.toby_line(&phone, &id), "the Mac's verdict: not his");
    assert_eq!(speaker, "Unknown", "the Mac's copy called it someone else's");
    assert!(decisions(&a, &phone).iter().all(|(o, t)| o != "send" && t.is_none()), "{:?}", decisions(&a, &phone));
    assert_eq!(row(&a, &mac, "old drafts").1, "heard_on_another_microphone");
    // Phone first, no Mac copy within the wait: it goes on with no verdict, not his.
    a.listen(ListenEvent::SpeechStart { source: mac.clone(), host_time_ns: 50 * S - S / 10 }).unwrap();
    turn(&mut a, &phone, 50 * S, "Heimdall, open my bank account page now", Detect::Final, 0, Some(0.99), 2 * S, |_| {});
    assert_eq!(a.phone_wins_held(), 1);
    a.phone_wins_tick_at(std::time::Instant::now() + 2 * super::phone_wins::HOLD).unwrap();
    assert_eq!(a.phone_wins_held(), 0);
    assert_eq!(decisions(&a, &phone).last().unwrap(), &("held_not_user".to_string(), None));
    a.active.remove(&mac);
}

/// The rule leaves his verified turns as they were, and adds no wait to them: his voice on the Mac wakes by name (sent
/// early, before the final) and by d1; a phone line his print verifies on the phone's own audio goes on at once, never
/// held, even while the Mac is still hearing the same speech; a phone line that came first with no verdict of its own
/// is verified by the Mac's copy (his voice there) and wakes as the phone's line, the Mac's archived as its copy.
#[test]
fn a_verified_line_still_goes_through_as_before() {
    let _g = crate::remote::tests::ROUTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (_t, mut a, mac) = ruled(false);
    let phone = phone(&mut a);
    // Mac, by name: sent early.
    a.hooks.mic_voice.push_back(HIS);
    turn(&mut a, &mac, 10 * S, "Heimdall, what is on my calendar today", Detect::Final, 0, Some(0.), 2 * S, |_| {});
    assert_eq!(decisions(&a, &mac), [("send".to_string(), Some("name".to_string()))]);
    let (_, _, id) = row(&a, &mac, "calendar");
    assert!(a.toby_line(&mac, &id));
    // Mac, by d1 alone.
    a.hooks.mic_voice.push_back(HIS);
    turn(&mut a, &mac, 30 * S, "and move the dentist to Friday afternoon", Detect::Final, 0, Some(0.97), 2 * S, |_| {});
    assert_eq!(decisions(&a, &mac).last().unwrap(), &("send".to_string(), Some("d1".to_string())));
    // Phone, verified on its own audio while the Mac still hears it: never held.
    a.listen(ListenEvent::SpeechStart { source: mac.clone(), host_time_ns: 50 * S - S / 10 }).unwrap();
    a.hooks.mic_voice.push_back(HIS);
    turn(&mut a, &phone, 50 * S, "Heimdall, read me the last build error", Detect::Final, 0, Some(0.), 2 * S, |_| {});
    assert_eq!(a.phone_wins_held(), 0, "his verified phone line waits for nothing");
    assert_eq!(decisions(&a, &phone), [("send".to_string(), Some("name".to_string()))]);
    a.active.remove(&mac);
    // Phone first with no verdict of its own; the Mac's copy is his voice: the phone's line is his and wakes.
    a.listen(ListenEvent::SpeechStart { source: mac.clone(), host_time_ns: 70 * S - S / 10 }).unwrap();
    turn(&mut a, &phone, 70 * S, "Heimdall, remind me to call my mother", Detect::Final, 0, Some(0.), 2 * S, |_| {});
    assert_eq!(a.phone_wins_held(), 1);
    a.hooks.mic_voice.push_back(HIS);
    turn(&mut a, &mac, 70 * S - S / 10, "Heimdall, remind me to call my mother", Detect::Final, 0, Some(0.), 2 * S, |_| {});
    assert_eq!(a.phone_wins_held(), 0);
    let (_, _, id) = row(&a, &phone, "mother");
    assert!(a.toby_line(&phone, &id), "verified by the Mac's copy");
    assert_eq!(decisions(&a, &phone).last().unwrap(), &("send".to_string(), Some("name".to_string())));
    assert_eq!(row(&a, &mac, "mother").1, "heard_on_another_microphone");
}

/// A voice print for a person in the room: mostly axis `i`.
fn print(i: usize, wobble: f32) -> speakers::embedding::Embedding {
    let mut v = vec![0.01; speakers::embedding::DIMENSION];
    v[i] = 1.;
    v[(i + 7) % speakers::embedding::DIMENSION] = wobble;
    speakers::embedding::Embedding::new(v).unwrap()
}

/// Toby, 29 Nov 08:17: "I can tell you to listen to this guy, and then he should also have the same privilege as I do."
/// With the rule on, Marek in the room, listened to, wakes Heimdall by name and stops its speech as Toby's voice does;
/// the same voice not listened to does neither. (A listened call guest: bridge/hold.rs.)
#[test]
fn a_listened_guest_can_interrupt() {
    let (_t, mut a, mic) = ruled(false);
    let mut store = EnrollmentStore::default();
    store.enroll("Marek", print(3, 0.05)).unwrap();
    store.save(&a.data.join("speakers.json")).unwrap();
    a.send_speakers();
    let marek = |a: &mut Pipeline, at: u64, text: &str| {
        a.hooks.mic_voice.push_back((Some(0.18), Some(0.08)));
        a.hooks.mic_embedding.push_back(print(3, 0.05));
        turn(a, &mic, at, text, Detect::Final, 0, Some(0.), 3 * S, |_| {});
    };
    // Not listened to: context.
    marek(&mut a, 10 * S, "Heimdall, what is the weather going to be tomorrow in Poznań?");
    assert!(decisions(&a, &mic).iter().all(|(o, t)| o != "send" && t.is_none()), "{:?}", decisions(&a, &mic));
    // Listened to: his name wakes Heimdall.
    a.set_listening("Marek", true, "menu").unwrap();
    a.tools.speech_policy.run_settled();
    marek(&mut a, 30 * S, "Heimdall, what is the weather going to be tomorrow in Poznań?");
    assert_eq!(decisions(&a, &mic).last().unwrap(), &("send".to_string(), Some("name".to_string())), "{:?}", decisions(&a, &mic));
    a.tools.speech_policy.run_settled();
    // And his voice over Heimdall stops it at the second window, as Toby's would.
    let speech = speaking(&mut a, &mic, SAID, 50 * S);
    a.listen(ListenEvent::SpeechStart { source: mic.clone(), host_time_ns: 50 * S }).unwrap();
    windows(&mut a, Some(0.2), Some(0.62));
    hear(&mut a, &mic, 51 * S + 720 * MS);
    speech.cancelled(SAID);
    let last = barges(&a).last().cloned().unwrap();
    assert_eq!((last["outcome"].as_str(), last["voice"]["listened_voice"][0].as_str()), (Some("stopped"), Some("Marek")), "{last}");
}

/// Bug note 2026-11-25T07-26-34 reconciled with 2026-11-29T08-17-16: in persona mode a line of his with no verdict
/// still reaches the persona (measured 30 Nov: a quarter of his own lines get none, too many to lose from a
/// conversation), but it never brings Heimdall back (ends the mode) and never wakes the agent; his verified return
/// does.
#[cfg(not(feature = "public"))]
#[test]
fn in_persona_mode_his_unverified_line_reaches_the_persona_but_never_ends_it() {
    let store = crate::persona::tests::store();
    let (c, f) = crate::persona::tests::conductor_with(store.path());
    let (_t, mut a, mic) = ruled(false);
    a.hooks.persona = Some(c.clone());
    c.start("Peterson").unwrap();
    turn(&mut a, &mic, 10 * S, "winning by itself is easy so you have to be sneaky to win", Detect::Final, 0, Some(0.91), 2 * S, |_| {});
    crate::persona::tests::wait_for(|| f.asked.lock().unwrap().len() == 1);
    turn(&mut a, &mic, 30 * S, "okay back to Heimdall", Detect::Final, 0, Some(0.99), 2 * S, |_| {});
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(c.active().is_some(), "an unverified voice never ends the mode");
    assert_eq!(f.asked.lock().unwrap().len(), 1, "nor reaches the persona as a return");
    assert!(decisions(&a, &mic).iter().all(|(o, t)| o != "send" && t.is_none()), "{:?}", decisions(&a, &mic));
    a.hooks.mic_voice.push_back(HIS);
    turn(&mut a, &mic, 50 * S, "okay back to Heimdall now", Detect::Final, 0, Some(0.), 2 * S, |_| {});
    assert!(c.active().is_none(), "his verified return ends it");
    c.shutdown();
}

/// Review 1130 #6: in persona mode a line of his with no verdict (a short room sound) still reaches the persona as a
/// turn, but it never cuts him off: his lines being said are not dropped and the answer being written is not stopped;
/// the line is answered after it. His verified words still barge in.
#[cfg(not(feature = "public"))]
#[test]
fn in_persona_mode_an_unverified_line_never_cuts_the_persona_off() {
    let store = crate::persona::tests::store();
    let (c, f) = crate::persona::tests::conductor_with(store.path());
    let (_t, mut a, mic) = ruled(false);
    a.hooks.persona = Some(c.clone());
    c.start("Peterson").unwrap();
    // His verified turn: the persona's answer is being written (held).
    *f.hold.lock().unwrap() = true;
    a.hooks.mic_voice.push_back(HIS);
    turn(&mut a, &mic, 10 * S, "tell me about responsibility and meaning", Detect::Final, 0, Some(0.91), 2 * S, |_| {});
    assert_eq!(*f.superseded.lock().unwrap(), 1, "his verified words drop the earlier answer's lines");
    std::thread::sleep(std::time::Duration::from_millis(40));
    // A short sound with no verdict: a turn for him, but nothing of his answer is dropped or stopped.
    turn(&mut a, &mic, 30 * S, "mm yeah", Detect::Final, 0, Some(0.5), 2 * S, |_| {});
    assert_eq!(*f.superseded.lock().unwrap(), 1, "an unverified line never drops his lines");
    std::thread::sleep(std::time::Duration::from_millis(40));
    *f.hold.lock().unwrap() = false;
    crate::persona::tests::wait_for(|| f.asked.lock().unwrap().len() == 2);
    assert_eq!(f.asked.lock().unwrap().clone(), ["tell me about responsibility and meaning", "mm yeah"], "answered in turn, not stopped and merged");
    c.shutdown();
}
