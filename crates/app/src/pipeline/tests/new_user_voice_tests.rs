//! Pub1204: a new user's voice wakes the assistant until their voice print identifies them. Toby, 4 Dec 10:35: "brand
//! new user, first of all it should be yes until your voice is identified." On Foster's call (3 Dec 20:59-21:00) his
//! own transcript read `[EarPods Microphone - foster] Hei Heimdall.` (short: no verdict, shown under his name) and
//! `[EarPods Microphone - Unknown] Hey Kuzya, please put four goals for tomorrow…` (long: his print from Setup scored
//! him as someone else), and nothing woke Kuzya. End to end through the real `Pipeline` and the real print
//! (`Hooks::use_print`); only the encoder's embeddings are fakes (`Hooks::user_samples`, `Hooks::mic_heard`).
use super::plumbing_tests::{rig, turn, Detect};
use super::*;

const S: u64 = 1_000_000_000;

/// A voice: mostly axis `i` (two voices score about 0.04 against each other).
fn voice(i: usize) -> speakers::embedding::Embedding {
    let mut v = vec![0.01; speakers::embedding::DIMENSION];
    v[i] = 1.;
    speakers::embedding::Embedding::new(v).unwrap()
}
fn decisions(a: &Pipeline, source: &str) -> Vec<(String, Option<String>)> {
    a.index.evidence.records().unwrap().into_iter().filter(|r| r.kind == "send_decision" && r.source == source)
        .map(|r| (r.payload["outcome"].as_str().unwrap_or("").into(), r.payload["trigger"].as_str().map(str::to_string))).collect()
}
/// The archived speaker of the line containing `text`.
fn speaker(a: &Pipeline, source: &str, text: &str) -> String {
    let rows = a.index.utterances_between(0, 1_000 * S).unwrap();
    let r = rows.iter().find(|r| r["source_id"] == source && r["text"].as_str().is_some_and(|t| t.contains(text)))
        .unwrap_or_else(|| panic!("no row for {text:?}"));
    r["speaker"].as_str().unwrap_or("").into()
}
/// The `mic_voice` evidence records' (voice, reason), in order.
fn verdicts(a: &Pipeline) -> Vec<(String, String)> {
    a.index.evidence.records().unwrap().into_iter().filter(|r| r.kind == "mic_voice")
        .map(|r| (r.payload["voice"].as_str().unwrap_or("").into(), r.payload["reason"].as_str().unwrap_or("").into())).collect()
}

/// Task 1 (does Setup really make the print the speaker check uses?): on a fresh first run (an empty data folder),
/// Setup's last step, the phrase said on the user's microphone, is embedded and saved as `user-voice.json`, the print of
/// the owner's own label (`Toby` inside, shown as the user's chosen name); the speaker check of the next microphone line
/// scores against exactly that print: the same voice 1.0, another voice far below `MIC_OTHER_MAX`. The Microphone step
/// itself records nothing (crates/ui mac/setup/microphone.rs): the phrase is the only sample.
#[test]
fn setups_phrase_is_the_print_the_speaker_check_uses() {
    let (_t, mut a, mic) = rig(false);
    a.hooks.use_print = true;
    a.hooks.phrase_waits = true;
    let path = a.data.join(heimdall_voice::USER_FILE);
    assert!(!path.exists() && !a.heimdall_voice.user.ready(), "a fresh first run has no print");
    a.hooks.user_samples.push_back(voice(0));
    turn(&mut a, &mic, 10 * S, "Show me what you can do", Detect::Final, 0, Some(0.), 2 * S, |_| {});
    assert_eq!(a.settings.first_run_said.as_deref(), Some("Show me what you can do"), "Setup heard its phrase");
    assert_eq!(speaker(&a, &mic, "Show me"), decide::names::USER_LABEL, "the phrase is the owner's own line");
    let saved = heimdall_voice::UserVoice::load(&path);
    assert!(saved.ready(), "the phrase's print is saved");
    assert!((saved.embeddings[0].cosine(&voice(0)) - 1.).abs() < 1e-4, "the print is the phrase's voice");
    assert!(!saved.identified(), "a print from Setup alone has not verified a line yet");
    // The speaker check of the next line scores against that print.
    let same = a.heimdall_voice.scores_on(&voice(0), "MacBook Pro Microphone").user.unwrap();
    let other = a.heimdall_voice.scores_on(&voice(1), "EarPods Microphone").user.unwrap();
    assert!(same > 0.999 && other < heimdall_voice::MIC_OTHER_MAX, "same {same}, other {other}");
}

/// Task 3, Toby's rule (4 Dec 10:35) and Foster's case. A brand new user: with no print, any voice wakes by name. With
/// Setup's print not yet identifying anyone, Foster's long line in a voice the print does not match (his EarPods) is not
/// called Unknown and wakes by name, as "Hey Kuzya, please put four goals…" should have; d1 alone still waits for a known
/// voice (Toby, 5 Nov 09:44). The print's own voice is then verified and identifies the user (saved); from then on the
/// existing matching applies: a long line unlike the print is Unknown and never wakes.
#[test]
fn a_new_users_voice_wakes_until_their_print_identifies_them() {
    let (_t, mut a, mic) = rig(false);
    a.hooks.use_print = true;
    let path = a.data.join(heimdall_voice::USER_FILE);
    // No print: any voice wakes by name.
    a.hooks.mic_heard.push_back(voice(2));
    turn(&mut a, &mic, 10 * S, "Heimdall, what is the weather like today", Detect::Final, 0, Some(0.), 2 * S, |_| {});
    assert_eq!(decisions(&a, &mic).last().unwrap(), &("send".to_string(), Some("name".to_string())));
    // Setup's phrase makes a print (voice 0, the Setup microphone).
    a.hooks.phrase_waits = true;
    a.hooks.user_samples.push_back(voice(0));
    turn(&mut a, &mic, 30 * S, "Show me what you can do", Detect::Final, 0, Some(0.), 2 * S, |_| {});
    a.hooks.phrase_waits = false;
    assert!(a.heimdall_voice.user.ready() && !a.heimdall_voice.user.identified());
    // Foster's long line in another voice (voice 1): no longer Unknown, and it wakes by name.
    a.hooks.mic_heard.push_back(voice(1));
    turn(&mut a, &mic, 50 * S, "Hey Heimdall, please put four goals for tomorrow and clean the house", Detect::Final, 0, Some(0.), 2 * S, |_| {});
    assert_eq!(verdicts(&a).last().unwrap(), &("unverified".to_string(), "unidentified".to_string()), "{:?}", verdicts(&a));
    assert_eq!(speaker(&a, &mic, "four goals"), decide::names::USER_LABEL);
    assert_eq!(decisions(&a, &mic).last().unwrap(), &("send".to_string(), Some("name".to_string())), "{:?}", decisions(&a, &mic));
    // d1 alone does not wake an unidentified voice.
    a.hooks.mic_heard.push_back(voice(1));
    a.hooks.send_choices.push_back(decide::send::Choice::Send);
    turn(&mut a, &mic, 80 * S, "and also move the dentist appointment to Friday afternoon", Detect::Final, 0, None, 2 * S, |_| {});
    assert_eq!(decisions(&a, &mic).last().unwrap().1, None, "{:?}", decisions(&a, &mic));
    // The print's voice is verified: the print identifies the user, saved with it.
    a.hooks.mic_heard.push_back(voice(0));
    turn(&mut a, &mic, 110 * S, "Heimdall, open the plan for tomorrow morning please", Detect::Final, 0, Some(0.), 2 * S, |_| {});
    assert_eq!(verdicts(&a).last().unwrap().0, "toby");
    assert!(a.heimdall_voice.user.identified());
    assert!(heimdall_voice::UserVoice::load(&path).identified(), "saved");
    // Identified: another voice's long line is Unknown and never wakes (the existing matching).
    a.hooks.mic_heard.push_back(voice(1));
    turn(&mut a, &mic, 140 * S, "Heimdall, delete the drafts folder and the old build logs", Detect::Final, 0, Some(0.), 2 * S, |_| {});
    assert_eq!(verdicts(&a).last().unwrap().0, "unknown");
    assert_ne!(speaker(&a, &mic, "drafts folder"), decide::names::USER_LABEL, "another voice's label (a room voice code)");
    let sent = decisions(&a, &mic).iter().filter(|(o, _)| o == "send").count();
    assert_eq!(sent, 3, "the weather, the four goals and the plan only: {:?}", decisions(&a, &mic));
}

/// The print's state across versions: a file from before 4 Dec learned from wakes (Toby's: many samples) has been
/// identifying its user and keeps its authority; one made by Setup's phrase alone (Foster's) has not, nor any public
/// edition print from before 4 Dec (alpha.2 never gave a print authority). A print that has
/// not identified its user lets three agreeing supported wakes on another microphone start that microphone's set, with
/// no floor against Setup's sample; once identified, the floor and `USER_RESTART` apply as before. EarPods count as the
/// user's own headset.
#[test]
fn an_unidentified_print_learns_the_users_microphone() {
    use heimdall_voice::{Support, UserVoice};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(heimdall_voice::USER_FILE);
    let wobble = |i: usize, k: usize| { let mut v = vec![0.01; speakers::embedding::DIMENSION]; v[i] = 1.; v[50 + k] = 0.3; speakers::embedding::Embedding::new(v).unwrap() };
    // Before 4 Dec, learned from wakes: the owner's print keeps its authority; an alpha.2 print in the public edition
    // (Setup's phrase and a wake that joined it, as in the VM update test run-b-1204) starts unidentified.
    let old = serde_json::json!({"embeddings": [wobble(0, 0), wobble(0, 1), wobble(0, 2), wobble(0, 3)], "recipe": heimdall_voice::USER_RECIPE, "updated_ms": 7});
    std::fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
    let back = UserVoice::load(&path);
    if cfg!(feature = "public") {
        assert!(back.ready() && !back.identified() && back.identified_ms == Some(0));
    } else {
        assert!(back.identified() && back.identified_ms == Some(7));
    }
    // Before 4 Dec, Setup's phrase alone.
    let mut setup = UserVoice::default();
    setup.enrol(voice(0), 3);
    let mut legacy = serde_json::to_value(&setup).unwrap();
    legacy.as_object_mut().unwrap().remove("identified_ms");
    std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    let mut u = UserVoice::load(&path);
    assert!(u.ready() && !u.identified());
    // His voice on his EarPods, far from Setup's sample: three supported wakes give the microphone a set.
    let ear = "EarPods Microphone";
    assert!(heimdall_voice::personal_device(ear));
    assert!(!u.add_on(voice(1), 10, ear, Support::Addressed));
    assert!(!u.add_on(voice(1), 11, ear, Support::Addressed));
    assert!(u.add_on(voice(1), 12, ear, Support::Addressed), "the third agreeing wake starts the set");
    assert!(u.similarity_on(&voice(1), ear).unwrap() > 0.999 && u.similarity_on(&voice(1), "").unwrap() < 0.1);
    assert!(u.identify(13) && u.identified() && !u.identify(14));
    // Identified: a far voice on another microphone is held to the floor as before.
    let studio = "Studio Display Microphone";
    for k in 0..heimdall_voice::USER_RESTART as u64 {
        assert!(!u.add_on(voice(2), 20 + k, studio, Support::Addressed));
    }
    assert!(!u.devices.contains_key(studio) || u.devices[studio].embeddings.is_empty());
    // A new Setup phrase starts identification again.
    u.enrol(voice(0), 30);
    assert!(!u.identified());
}

/// The VM update test of 4 Dec (lab/public-release/release-1202/vm/run-b-1204): alpha.2 enrolled the tester by Setup's
/// phrase and a wake joined the print; after the update to 0.2.0 "Heimdall, what time is it?" was heard and transcribed
/// but woke nothing, while a fresh 0.2.0 install woke. Alpha.2 let a line with no verdict wake; since 30 Nov a print
/// takes that away, so an alpha.2 print silenced its own owner whenever the check gave no verdict. The same file, loaded
/// as the updated app loads it: in the public edition it starts unidentified, so the owner's line with no verdict wakes,
/// and the first verified line identifies them. (The personal edition keeps a learned print's authority.)
#[test]
fn an_updated_alpha2_install_still_wakes_for_its_enrolled_owner() {
    let (_t, mut a, mic) = rig(false);
    a.hooks.use_print = true;
    let path = a.data.join(heimdall_voice::USER_FILE);
    let mut alpha2 = heimdall_voice::UserVoice::default();
    alpha2.enrol(voice(0), 1);
    let mut joined = vec![0.01; speakers::embedding::DIMENSION];
    joined[0] = 1.;
    joined[60] = 0.2;
    assert!(alpha2.add(speakers::embedding::Embedding::new(joined).unwrap(), 2), "a wake joined the print");
    let mut file = serde_json::to_value(&alpha2).unwrap();
    file.as_object_mut().unwrap().remove("identified_ms");
    std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
    a.heimdall_voice.user = heimdall_voice::UserVoice::load(&path);
    assert!(a.heimdall_voice.user.ready());
    // No verdict (a cold or busy check): the enrolled owner's request.
    turn(&mut a, &mic, 10 * S, "Heimdall, what time is it?", Detect::Final, 0, Some(0.), 2 * S, |_| {});
    let woke = decisions(&a, &mic).last().unwrap() == &("send".to_string(), Some("name".to_string()));
    assert_eq!(woke, cfg!(feature = "public"), "{:?}", decisions(&a, &mic));
    // Verified once: identified from then on.
    a.hooks.mic_heard.push_back(voice(0));
    turn(&mut a, &mic, 30 * S, "Heimdall, what is on my calendar today", Detect::Final, 0, Some(0.), 2 * S, |_| {});
    assert!(a.heimdall_voice.user.identified() && heimdall_voice::UserVoice::load(&path).identified());
    assert_eq!(decisions(&a, &mic).last().unwrap(), &("send".to_string(), Some("name".to_string())));
}
