//! Who speaks on Toby's microphone (mic_voice.rs), end to end through the real `Pipeline` with stubbed models: his
//! microphone is his only in his voice, Heimdall's own voice is archived as Heimdall's and never decided or delivered,
//! and a guest Toby listens to counts like him. Bug notes 2026-10-30T03-08-53 and 2026-10-30T03-10-22.
use super::plumbing_tests::{rig, timed, turn, Detect};
use super::*;

const S: u64 = 1_000_000_000;

fn records(a: &Pipeline, kind: &str) -> Vec<serde_json::Value> {
    a.index.evidence.records().unwrap().into_iter().filter(|r| r.kind == kind).map(|r| r.payload).collect()
}
fn outcomes(a: &Pipeline) -> Vec<(String, Option<String>)> {
    records(a, "send_decision").iter().map(|d| (d["outcome"].as_str().unwrap_or("").into(), d["trigger"].as_str().map(str::to_string))).collect()
}
/// The archived row of the utterance spoken from `from` (host clock): its speaker and decision status.
fn row(a: &Pipeline, from: u64) -> (String, String) {
    let rows = a.index.utterances_between(from, from + 30 * S).unwrap();
    let r = rows.first().unwrap_or_else(|| panic!("no utterance at {from}"));
    (r["speaker"].as_str().unwrap_or("").into(), r["decision"]["status"].as_str().unwrap_or("").into())
}

/// One utterance on his microphone with the archive's own word timings ("word@start-end", ms after `base`).
fn mic_line(a: &mut Pipeline, mic: &str, base: u64, line: &str, send: f32) -> u64 {
    let words: Vec<Word> = line.split(' ').map(|w| {
        let (text, t) = w.split_once('@').unwrap();
        let (x, y) = t.split_once('-').unwrap();
        Word { text: text.into(), start_ns: base + x.parse::<u64>().unwrap() * 1_000_000, end_ns: base + y.parse::<u64>().unwrap() * 1_000_000, confidence: 0.9 }
    }).collect();
    let (onset, end) = (words[0].start_ns, words.last().unwrap().end_ns);
    a.audio.insert(mic.into(), AudioRing { start: onset - S, samples: vec![0.02; ((end + 2 * S - onset) / 62500) as usize].into() });
    a.listen(ListenEvent::SpeechStart { source: mic.into(), host_time_ns: onset }).unwrap();
    a.listen(ListenEvent::SpeechEnd { source: mic.into(), host_time_ns: end }).unwrap();
    a.hooks.send.push_back(send);
    let text = listen::Transcript::from_words(words.clone()).text;
    a.listen(ListenEvent::FinalUtterance { source: mic.into(), text, start_ns: onset, end_ns: end, words, forced: false, end_of_turn_probability: 0.96 }).unwrap();
    onset
}

const SENTENCE_2: &str = "I'll keep talking for a bit, so interrupt me whenever you like.";
const SENTENCE_3: &str = "If echo cancellation works, my own voice coming out of the speakers won't wake me or count as you, and won't show up as your words in the transcript.";
const HEARD_2: &str = "I'll@3118-3198 keep@3188-3358 talking@3358-3518 for@3518-3598 a@3598-3678 bit,@3673-3758 so@3843-3918 interrupt@3918-4238 me@4243-4318 whenever@4318-4558 you@4558-4878 like.@4878-5518";
const HEARD_3: &str = "If@5846-6166 echo@6518-6566 cancellation@6582-7126 works,@7160-7366 my@7356-7446 own@7501-7606 voice@7606-7846 coming@7846-8086 out@8061-8166 of@8166-8246 the@8246-8326 speakers@8471-8726 won't@8846-8966 wake@8886-9206 me@9241-9366 or@9457-9526 count@9586-9766 as@9766-9846 you,@9871-10086 and@10086-10246 won't@10269-10486 show@10486-10646 up@10646-10726 as@10726-10886 your@10986-11046 words@11116-11286 in@11286-11366 the@11396-11446 transcript.@11446-12886";

/// The 03:08 echo test, replayed with the archive's timings (Jarvis at 160% through the MacBook speakers, each final
/// while its sentence still played, d1 saying send 0.76 as it did live). `voice`: the whole utterance's (user,
/// Heimdall) cosines, or None for no verdict. Returns the outcomes and both rows.
fn replay_03_08(voice: Option<[(Option<f32>, Option<f32>); 2]>) -> (Vec<(String, Option<String>)>, [(String, String); 2], usize) {
    let (_t, mut a, mic) = rig(false);
    a.tools.voice_speed.store(160, std::sync::atomic::Ordering::Release);
    let base = capture::host_now_ns() - 60 * S;
    let ms = |t: u64| base + t * 1_000_000;
    if let Some(v) = voice {
        a.hooks.mic_voice.extend(v);
    }
    a.tools.speech_policy.sentence_started("Okay, let's test it.", ms(1400), true);
    a.tools.speech_policy.sentence_started(SENTENCE_2, ms(2500), true);
    let first = mic_line(&mut a, &mic, base, HEARD_2, 0.76);
    a.tools.speech_policy.sentence_started(SENTENCE_3, ms(5850), true);
    let second = mic_line(&mut a, &mic, base, HEARD_3, 0.76);
    let verdicts = records(&a, "mic_voice").len();
    (outcomes(&a), [row(&a, first), row(&a, second)], verdicts)
}

/// Bug note 2026-10-30T03-08-53: Heimdall's reply came back on the Shure labelled Toby and woke the agent. With his
/// voice print and Heimdall's own (the measured whole-utterance scores), both echoes are Heimdall's: archived only,
/// never decided. Without any verdict the text guard's fixed timing catches them too.
#[test]
fn the_03_08_echo_is_heimdalls_and_wakes_nothing() {
    let (decided, rows, verdicts) = replay_03_08(Some([(Some(0.21), Some(0.62)), (Some(0.18), Some(0.66))]));
    assert!(decided.is_empty(), "the echo reached the decider: {decided:?}");
    for r in &rows {
        assert_eq!(r, &("Heimdall".to_string(), "archive_only".to_string()));
    }
    assert_eq!(verdicts, 0, "the text guard found it first; no voice was asked");
    let (decided, rows, _) = replay_03_08(None);
    assert!(decided.is_empty(), "{decided:?}");
    assert!(rows.iter().all(|r| r.0 == "Heimdall"), "{rows:?}");
}

/// The same echo when the text guard misses (the words differ from what played: a misheard echo, or another
/// voice's text): the voice alone decides. Heimdall's voice is archived as Heimdall's; a voice that is neither his
/// nor Heimdall's is "Unknown" and never wakes, even saying the name.
#[test]
fn heimdalls_voice_without_matching_words_is_still_heimdalls() {
    let (_t, mut a, mic) = rig(false);
    let base = capture::host_now_ns() - 60 * S;
    a.hooks.mic_voice.push_back((Some(0.2), Some(0.71)));
    let first = mic_line(&mut a, &mic, base, "Echo@1000-1300 test@1300-1600 result.@1600-1900 It@2000-2100 failed.@2100-2500", 0.9);
    a.hooks.mic_voice.push_back((Some(0.31), Some(0.12)));
    let second = mic_line(&mut a, &mic, base, "Heimdall,@5000-5400 check@5400-5700 the@5700-5800 build@5800-6200 and@6300-6500 the@6500-6600 tests.@6600-7000", 0.0);
    assert_eq!(row(&a, first), ("Heimdall".into(), "archive_only".into()));
    assert_eq!(row(&a, second).0, "Unknown");
    assert_eq!(outcomes(&a), [("held_not_user".to_string(), None)], "the name from another voice is context only");
    let given: Vec<_> = records(&a, "agent_context_routing").into_iter().filter(|r| r["given_to_agent"] == true)
        .map(|r| r["observation"]["speaker"].as_str().unwrap().to_owned()).collect();
    assert_eq!(given, ["Unknown"]);
}

/// His own voice print wakes as always, by name and by d1; no verdict (no print yet, the encoder down) leaves his
/// microphone his.
#[test]
fn his_voice_wakes_and_no_verdict_keeps_the_old_rule() {
    let (_t, mut a, mic) = rig(false);
    a.hooks.mic_voice.push_back((Some(0.78), Some(0.2)));
    turn(&mut a, &mic, 10 * S, "Heimdall check the build", Detect::Final, 0, Some(0.), 2 * S, |_| {});
    a.hooks.mic_voice.push_back((Some(0.71), Some(0.15)));
    turn(&mut a, &mic, 30 * S, "can you check the build for me", Detect::Final, 0, Some(0.99), 2 * S, |_| {});
    turn(&mut a, &mic, 50 * S, "Heimdall what time is it", Detect::Final, 0, Some(0.), 2 * S, |_| {});
    let all = outcomes(&a);
    assert_eq!(all.len(), 3, "{all:?}");
    assert!(all.iter().all(|(o, _)| o == "send"), "{all:?}");
    assert_eq!(row(&a, 10 * S).0, "User");
    let voices: Vec<_> = records(&a, "mic_voice").iter().map(|r| r["voice"].as_str().unwrap().to_owned()).collect();
    assert_eq!(voices, ["toby", "toby", "unverified"]);
}

/// Another voice on his microphone (a guest through the speakers, someone in the room) saying his words: no early
/// send, no wake, no `listen_to` authority, labelled Unknown. His voice saying the same right after wakes.
#[test]
fn another_voice_on_his_microphone_never_wakes_or_grants_listening() {
    let (_t, mut a, mic) = rig(false);
    a.hooks.mic_voice.push_back((Some(0.24), Some(0.1)));
    turn(&mut a, &mic, 10 * S, "Heimdall, please listen to Kanan from now on.", Detect::Final, 0, Some(0.99), 2 * S, |_| {});
    assert_eq!(outcomes(&a), [("held_not_user".to_string(), None)]);
    assert!(a.tools.speech_policy.listen_change(Some("Kanan"), capture::host_now_ns()).is_err(), "an unknown voice grants nothing");
    assert!(records(&a, "agent_wake").is_empty());
    a.hooks.mic_voice.push_back((Some(0.8), Some(0.1)));
    turn(&mut a, &mic, 30 * S, "Heimdall, listen to Kanan.", Detect::Final, 0, Some(0.), 2 * S, |_| {});
    assert_eq!(outcomes(&a).last().unwrap(), &("send".to_string(), Some("name".to_string())));
}

/// His words over Heimdall's echo: only the stretch the text guard kept is judged by voice. His voice there keeps
/// his words; a kept stretch not confidently his is "Unknown" (context, never a wake), never thrown away as Heimdall's
/// unless Heimdall's own score says so.
#[test]
fn over_the_echo_his_kept_words_are_judged_by_their_own_voice() {
    let (_t, mut a, mic) = rig(false);
    let base = capture::host_now_ns() - 60 * S;
    let ms = |t: u64| base + t * 1_000_000;
    a.tools.speech_policy.sentence_started("The build finished and every test passed.", ms(1000), true);
    a.tools.speech_policy.voice_stopped(ms(3500));
    a.hooks.mic_voice.push_back((Some(0.74), Some(0.3)));
    let first = mic_line(&mut a, &mic, base, "The@1100-1250 build@1250-1500 finished@1500-1900 wait@2600-2800 Heimdall@2800-3200 push@3300-3500 it@3500-3700 now@3700-3900", 0.9);
    let v = records(&a, "mic_voice");
    assert_eq!(v.len(), 1);
    assert_eq!((v[0]["stretch"].as_bool(), v[0]["start_ns"].as_u64()), (Some(true), Some(ms(2600))), "{}", v[0]);
    assert_eq!(row(&a, first).0, "User");
    assert_eq!(outcomes(&a).last().unwrap().0, "send");
    a.tools.speech_policy.sentence_started("The build finished and every test passed.", ms(20000), true);
    a.tools.speech_policy.voice_stopped(ms(22500));
    a.hooks.mic_voice.push_back((Some(0.35), Some(0.3)));
    let second = mic_line(&mut a, &mic, base, "The@20100-20250 build@20250-20500 finished@20500-20900 so@21500-21700 we@21700-21800 can@21800-22000 ship@22000-22300", 0.9);
    assert_eq!(row(&a, second).0, "Unknown");
    assert_eq!(outcomes(&a).last().unwrap(), &("held_not_user".to_string(), None), "an unsure voice over the echo never wakes");
    a.tools.speech_policy.sentence_started("The build finished and every test passed.", ms(30000), true);
    a.tools.speech_policy.voice_stopped(ms(32500));
    a.hooks.mic_voice.push_back((Some(0.3), Some(0.62)));
    let third = mic_line(&mut a, &mic, base, "The@30100-30250 build@30250-30500 finished@30500-30900 so@31500-31700 we@31700-31800 can@31800-32000 ship@32000-32300", 0.9);
    assert_eq!(row(&a, third), ("Heimdall".into(), "archive_only".into()), "Heimdall's own score: its voice");
    assert_eq!(outcomes(&a).len(), 2);
}

#[test]
fn whole_utterance_verdicts() {
    use heimdall_voice::{mic_verdict, MicVoice, Scores};
    let v = |user: Option<f32>, heimdall: Option<f32>, reliable: bool, audible: bool| {
        mic_verdict(&Scores { user, heimdall: heimdall.map(|c| ("drama3".to_string(), c)), room: None }, reliable, audible)
    };
    let s = |user: Option<f32>, heimdall: Option<f32>| v(user, heimdall, true, false);
    assert_eq!(s(Some(0.78), Some(0.2)), MicVoice::Owner);
    assert_eq!(s(Some(0.56), Some(0.40)), MicVoice::Owner);
    assert_eq!(s(Some(0.51), Some(0.40)), MicVoice::Owner);
    assert_eq!(s(Some(0.5099), None), MicVoice::Unverified);
    assert_eq!(s(Some(0.51), Some(0.42)), MicVoice::Unverified);
    assert_eq!(s(Some(0.40), None), MicVoice::Unverified);
    assert_eq!(v(Some(0.54), Some(0.38), true, true), MicVoice::Unknown);
    assert_eq!(s(Some(0.48), Some(0.50)), MicVoice::Heimdall, "Heimdall's voice beats an unsure match of his");
    assert_eq!(s(Some(0.2), Some(0.81)), MicVoice::Heimdall, "03:08:43's echo");
    assert_eq!(s(Some(0.24), Some(0.61)), MicVoice::Heimdall, "03:08:35's echo");
    assert_eq!(s(Some(0.3), Some(0.1)), MicVoice::Unknown, "a guest heard on his microphone");
    assert_eq!(s(Some(0.3), None), MicVoice::Unknown, "no voice of Heimdall's enrolled: still not his");
    assert_eq!(s(Some(0.47), Some(0.1)), MicVoice::Unverified, "unclear: his microphone stays his");
    assert_eq!(v(Some(0.25), Some(0.1), false, false), MicVoice::Unverified, "03:08:24 'No, but': too short to call");
    assert_eq!(v(Some(0.47), Some(0.3), false, true), MicVoice::Unknown, "not his while Heimdall spoke: no benefit of the doubt");
    assert_eq!(v(Some(0.60), Some(0.55), true, false), MicVoice::Unverified, "near Heimdall's, but Heimdall was silent: not its echo");
    assert_eq!(v(Some(0.62), Some(0.56), false, true), MicVoice::Unknown, "too close to Heimdall's to be his");
    assert_eq!(s(None, Some(0.66)), MicVoice::Heimdall, "before his print exists, Heimdall's voice is still told");
    assert_eq!(s(None, Some(0.2)), MicVoice::Unverified);
    assert_eq!(s(Some(f32::NAN), Some(f32::NAN)), MicVoice::Unverified);
}

/// A microphone his print does not fit gets a set of its own from held lines that agree with each other (five on the
/// Shure or the MacBook, three on his AirPods or phone); held lines of different voices never do, a held line never
/// joins his print, and his print is never replaced (Toby, 12 Nov ~08:25: "I should have much tighter tolerance").
#[test]
fn misfits_start_a_microphones_set_and_never_replace_his_print() {
    use heimdall_voice::UserVoice;
    let unit = |i: usize| { let mut v = vec![0.; speakers::embedding::DIMENSION]; v[i] = 1.; speakers::embedding::Embedding::new(v).unwrap() };
    // A verified match on a shared microphone can seed a local bank.
    let near = |i: usize| { let mut v = vec![0.; speakers::embedding::DIMENSION]; v[0] = 0.60; v[i] = 0.80; speakers::embedding::Embedding::new(v).unwrap() };
    let mut u = UserVoice::default();
    for _ in 0..3 {
        assert!(u.add(unit(0), 1));
    }
    // His print has identified him (pub1204: before that, the floor and `USER_RESTART` do not apply).
    assert!(u.identify(1));
    assert!(!u.misfit(unit(0), 2, "Shure MV7i") && u.embeddings.len() == 3, "a held line never joins");
    for i in 1..5 {
        assert!(!u.misfit(near(i), 3, "MacBook Pro Microphone"), "different voices never start a set");
    }
    for _ in 0..4 {
        assert!(!u.misfit(near(9), 4, "MacBook Pro Microphone"));
    }
    assert!(u.misfit(near(9), 5, "MacBook Pro Microphone"), "the fifth that agrees starts the MacBook's set");
    assert!(u.embeddings.iter().all(|e| e.cosine(&unit(0)) > 0.99), "his print is untouched");
    assert!(u.similarity_on(&near(9), "MacBook Pro Microphone").unwrap() > 0.99 && u.similarity_on(&unit(0), "MacBook Pro Microphone").unwrap() > 0.99, "on the MacBook, both are his");
    assert!(u.similarity_on(&near(9), "Shure MV7i").unwrap() < 0.61, "the MacBook's set never speaks for him on the Shure");
    assert!(u.similarity(&near(9)).unwrap() < 0.61, "nor for the barge-in");
    for _ in 0..2 {
        assert!(!u.misfit(near(20), 6, "Toby's AirPods Pro"));
    }
    assert!(u.misfit(near(20), 7, "Toby's AirPods Pro"), "his own headset needs three");
    assert!(!UserVoice::default().misfit(unit(1), 1, "Shure MV7i"), "no print yet: nothing to start");
    // Held lines a week apart are not one change of microphone.
    let week = heimdall_voice::USER_HELD_FOR_MS + 1;
    for n in 0..heimdall_voice::USER_RESTART as u64 {
        assert!(!u.misfit(near(40), 100 + n * week, "Studio Display Microphone"));
    }
    // A set keeps its first samples: sixteen more of a drifting voice never push them out.
    let first: Vec<_> = u.devices["MacBook Pro Microphone"].embeddings[..3].to_vec();
    for n in 0..20 {
        u.add_on(near(9), 1000 + n, "MacBook Pro Microphone", heimdall_voice::Support::Voice);
    }
    assert!(u.devices["MacBook Pro Microphone"].embeddings[..3].iter().zip(&first).all(|(a, b)| a.cosine(b) > 0.99));
    assert!(!u.misfit(near(30), 8, ""), "no microphone named: nothing counted");
}

/// Review of the night pass (13 Nov), non-blocker 3: a guest who says "Heimdall" five times on the Shure never becomes
/// Toby there (each held line must reach `USER_HELD_FLOOR` against his first samples), and each held line ages on its
/// own, so five lines spread over weeks never start a set.
#[test]
fn held_lines_need_his_floor_and_age_one_by_one() {
    use heimdall_voice::UserVoice;
    let unit = |i: usize| { let mut v = vec![0.; speakers::embedding::DIMENSION]; v[i] = 1.; speakers::embedding::Embedding::new(v).unwrap() };
    let toward = |c: f32, i: usize| { let mut v = vec![0.; speakers::embedding::DIMENSION]; v[0] = c; v[i] = (1. - c * c).sqrt(); speakers::embedding::Embedding::new(v).unwrap() };
    let mut u = UserVoice::default();
    for _ in 0..3 {
        assert!(u.add(unit(0), 1));
    }
    assert!(u.identify(1), "his print has identified him (pub1204)");
    // A guest: the same voice five times, unlike his (0.20, inside lane I's measured playback and stranger scores).
    for n in 0..2 * heimdall_voice::USER_RESTART as u64 {
        assert!(!u.misfit(toward(0.20, 7), 10 + n, "Shure MV7i"), "a voice below the floor never starts a set");
    }
    assert!(u.devices.get("Shure MV7i").is_none_or(|d| d.embeddings.is_empty() && d.rejected.is_empty()));
    // His voice on that microphone (0.60 against his first samples) still starts one.
    for n in 0..heimdall_voice::USER_RESTART as u64 - 1 {
        assert!(!u.misfit(toward(0.60, 8), 100 + n, "Shure MV7i"));
    }
    assert!(u.misfit(toward(0.60, 8), 200, "Shure MV7i"));
    // Held two days apart: by the fifth, the first is eight days old and no longer counts; the next one makes five
    // within the week.
    let day = 24 * 3600_000u64;
    let mut u2 = UserVoice::default();
    for _ in 0..3 {
        assert!(u2.add(unit(0), 1));
    }
    assert!(u2.identify(1));
    for k in 0..heimdall_voice::USER_RESTART as u64 {
        assert!(!u2.misfit(toward(0.60, 9), 1 + 2 * k * day, "Studio Display Microphone"), "held on day {}", 2 * k);
    }
    assert_eq!(u2.devices["Studio Display Microphone"].rejected.len(), heimdall_voice::USER_RESTART - 1);
    assert!(u2.misfit(toward(0.60, 9), 1 + 9 * day, "Studio Display Microphone"), "days 2, 4, 6, 8 and 9");
    // Saved and loaded, the held lines keep their times; a file without them drops its held lines.
    let mut u3 = UserVoice::default();
    for _ in 0..3 {
        assert!(u3.add(unit(0), 1));
    }
    assert!(u3.identify(1));
    assert!(!u3.misfit(toward(0.60, 9), 5, "Studio Display Microphone"));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(heimdall_voice::USER_FILE);
    u3.save(&path).unwrap();
    assert_eq!(UserVoice::load(&path).devices["Studio Display Microphone"].rejected_ms, vec![5]);
    let mut old: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    old["devices"]["Studio Display Microphone"].as_object_mut().unwrap().remove("rejected_ms");
    std::fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
    assert!(UserVoice::load(&path).devices["Studio Display Microphone"].rejected.is_empty());
}

/// Drift guards for his print (Toby, 12 Nov ~08:25): samples that each fit the newest ones cannot walk it away from his
/// first ones, lines with no support besides the voice never start anything, and an old file without anchors takes its
/// oldest samples as them.
#[test]
fn his_print_does_not_walk_and_is_never_widened_on_voice_alone() {
    use heimdall_voice::{Support, UserVoice};
    // Unit vectors on a circle in two dimensions: step `k` is `k` × 0.25 rad from his voice.
    let at = |k: usize| { let a = k as f32 * 0.25; let mut v = vec![0.; speakers::embedding::DIMENSION]; v[0] = a.cos(); v[1] = a.sin(); speakers::embedding::Embedding::new(v).unwrap() };
    let mut u = UserVoice::default();
    for _ in 0..3 {
        assert!(u.add(at(0), 1));
    }
    // Each step is 0.97 from the one before; ten rounds of each step, nearest first.
    let mut joined = 0;
    for k in 1..12 {
        for n in 0..10 {
            if u.add(at(k), 10 * k as u64 + n) {
                joined = joined.max(k);
            }
        }
    }
    assert!(at(joined).cosine(&at(0)) >= heimdall_voice::USER_JOIN, "walked to step {joined}");
    assert!(u.embeddings.iter().all(|e| e.cosine(&at(0)) >= heimdall_voice::USER_JOIN), "every kept sample is near his first");
    assert!(u.devices.is_empty(), "voice alone starts no set");
    // The same far voice with support on a microphone: a set of its own, his print as it was.
    let print = u.embeddings.len();
    // (0.35 against his first samples in a third dimension: above `USER_HELD_FLOOR`, unlike every kept sample.)
    let far = { let mut v = vec![0.; speakers::embedding::DIMENSION]; v[0] = 0.35; v[2] = (1f32 - 0.35 * 0.35).sqrt(); speakers::embedding::Embedding::new(v).unwrap() };
    for n in 0..heimdall_voice::USER_RESTART {
        u.add_on(far.clone(), 500 + n as u64, "MacBook Pro Microphone", Support::Addressed);
    }
    assert_eq!(u.embeddings.len(), print);
    assert_eq!(u.devices["MacBook Pro Microphone"].embeddings.len(), heimdall_voice::USER_RESTART);
    // An older file: anchors from its oldest samples.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(heimdall_voice::USER_FILE);
    let old = serde_json::json!({"embeddings": [at(0), at(1), at(0), at(1)], "recipe": heimdall_voice::USER_RECIPE, "updated_ms": 1, "rejected": [at(9)]});
    std::fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
    let back = UserVoice::load(&path);
    assert_eq!(back.anchors.len(), heimdall_voice::USER_MIN_SAMPLES);
    assert!(back.rejected.is_empty(), "old unsupported misfits are dropped");
}

/// Toby, 30 Oct 03:13: "if I say 'listen to Kanan', Kanan should be treated like me". Kanan's line that mentions
/// Heimdall without addressing it wakes as Toby's would in a call (d1 not against it), only while listened to; their
/// "send it" too. Kanan's lines never authorise `listen_to`.
#[test]
fn a_listened_guest_counts_like_toby() {
    let (_t, mut a, _mic) = rig(false);
    let mut store = EnrollmentStore::default();
    store.enroll("Kanan", speakers::embedding::Embedding::new(vec![1.; speakers::embedding::DIMENSION]).unwrap()).unwrap();
    store.save(&a.data.join("speakers.json")).unwrap();
    a.send_speakers();
    let call = a.sources.iter().find(|(_, s)| crate::context_policy::is_call(s)).map(|(id, _)| id.clone()).unwrap();
    let line = |a: &mut Pipeline, text: &str, at: u64| {
        let words = timed(text, at);
        let end = words.last().unwrap().end_ns;
        a.audio.insert(call.clone(), AudioRing { start: at - S, samples: vec![0.01; ((end + S - at + S) / 62500) as usize].into() });
        a.listen(ListenEvent::SpeechStart { source: call.clone(), host_time_ns: at }).unwrap();
        a.listen(ListenEvent::FinalUtterance { source: call.clone(), text: text.into(), words, start_ns: at, end_ns: end, forced: false, end_of_turn_probability: 0.9 }).unwrap();
        let (session, origin) = (a.discord[&call].session, a.discord[&call].origin);
        a.speaker_names.insert(TrackId { source: call.clone(), session, speaker: 1 }, "Kanan".into());
        let (from, to) = ((at - origin) as f64 / 1e9 - 0.5, (end - origin) as f64 / 1e9 + 0.5);
        a.discord.get_mut(&call).unwrap().segments = vec![speakers::diar::SpeakerSegment { start_time: from.max(0.), end_time: to, speaker: 1 }];
        a.hooks.send_choices.push_back(decide::send::Choice::Send);
        a.relabel_discord(&call).unwrap();
    };
    line(&mut a, "I think Heimdall should check the server logs.", 5 * S);
    a.set_listening("Kanan", true, "menu").unwrap();
    line(&mut a, "I think Heimdall should check the server logs.", 20 * S);
    line(&mut a, "Write down the server name and send it.", 40 * S);
    line(&mut a, "The server is fine now, I restarted it.", 60 * S);
    a.set_listening("Kanan", false, "menu").unwrap();
    line(&mut a, "I think Heimdall should check the server logs.", 80 * S);
    assert_eq!(outcomes(&a), [
        ("held_not_user".to_string(), None),
        ("send".to_string(), Some("name".to_string())),
        ("send".to_string(), Some("send_it".to_string())),
        ("held_in_call".to_string(), None),
        ("held_not_user".to_string(), None),
    ]);
    assert!(a.tools.speech_policy.listen_change(Some("Vim"), capture::host_now_ns()).is_err(), "Kanan's words grant nothing");
}

const NARRATOR: &str = "Hey internets, one thing that's commonly done these days is equating democracy with freedom. That the more democracy we have, the more freedom we have, and the more people who are engaged in democracy, the more people voting, the better democracy will function, and thus the freedom will increase even more.";

/// The microphone's row from `from` (an app's own lines around it are skipped).
fn mic_row(a: &Pipeline, from: u64) -> String {
    let rows = a.index.utterances_between(from, from + 30 * S).unwrap();
    rows.iter().map(|r| r["speaker"].as_str().unwrap_or("").to_string()).find(|s| s != "audio").unwrap_or_else(|| panic!("no microphone line at {from}: {rows:?}"))
}
/// A browser on the Mac (not a call, not Heimdall's own output), as a recorded app source. Returns its id.
fn browser(a: &mut Pipeline) -> String {
    let info = capture::SourceInfo::new(
        capture::SourceKind::Process { name: "Ego Lite".into(), bundle_id: Some("com.example.browser".into()), pid: 5151, birth_us: 1, owner: None, output_devices: vec![] },
        capture::NativeFormat { sample_rate: 16000, channels: 1 },
        1,
    );
    let id = info.id.0.clone();
    a.source(info);
    id
}
/// The app says `text` from `at` (host clock), as one final.
fn app_says(a: &mut Pipeline, app: &str, text: &str, at: u64) {
    let words = timed(text, at);
    let end = words.last().unwrap().end_ns;
    a.listen(ListenEvent::SpeechStart { source: app.into(), host_time_ns: at }).unwrap();
    a.listen(ListenEvent::SpeechEnd { source: app.into(), host_time_ns: end }).unwrap();
    a.listen(ListenEvent::FinalUtterance { source: app.into(), text: text.into(), start_ns: at, end_ns: end, words, forced: false, end_of_turn_probability: 0.9 }).unwrap();
}

/// Bug note 2026-11-12T12-58-51: a YouTube narrator playing from the Mac's speakers came back through the Shure as
/// "Mic · Toby" and woke the agent (no voice verdict, d1 send 0.92). The browser's own audio had the same words: the
/// line is playback, "Unknown", and never wakes. His own line right after, about the video, is his and wakes.
#[test]
fn playback_from_the_macs_own_output_is_not_toby_and_never_wakes() {
    let (_t, mut a, mic) = rig(false);
    let app = browser(&mut a);
    app_says(&mut a, &app, NARRATOR, 10 * S);
    let heard: Vec<&str> = NARRATOR.split_whitespace().collect();
    // As live: no verdict from the voice check, the decider says send.
    turn(&mut a, &mic, 13 * S, &heard[10..34].join(" "), Detect::Final, 0, Some(0.92), S / 2, |_| {});
    assert_eq!(mic_row(&a, 13 * S), "Unknown");
    assert!(outcomes(&a).iter().all(|(o, _)| o != "send"), "{:?}", outcomes(&a));
    assert!(records(&a, "agent_wake").is_empty());
    assert_eq!(records(&a, "mic_playback").len(), 1);
    a.hooks.mic_voice.push_back((Some(0.83), Some(0.27)));
    turn(&mut a, &mic, 60 * S, "Heimdall, that wasn't me by the way, that was the YouTube thing.", Detect::Final, 0, Some(0.95), S / 2, |_| {});
    assert_eq!(mic_row(&a, 60 * S), "User");
    assert_eq!(outcomes(&a).last().unwrap().0, "send");
}

/// While an app talks, a quiet line clearly unlike his print gets no benefit of the doubt (measured: playback through
/// the speakers scored 0.15-0.29 and was quiet); with no app talking the same line stays his, as before.
#[test]
fn a_quiet_voice_unlike_his_while_an_app_talks_is_not_his() {
    let quiet = |a: &mut Pipeline, mic: &str| {
        let ring = a.audio.get(mic).unwrap().start;
        a.audio.insert(mic.into(), AudioRing { start: ring, samples: vec![0.004; 20 * 16_000].into() });
    };
    let (_t, mut a, mic) = rig(false);
    let app = browser(&mut a);
    app_says(&mut a, &app, "and the space shuttle will carry the crew to the station tonight", 10 * S);
    a.hooks.mic_voice.push_back((Some(0.2), Some(0.1)));
    turn(&mut a, &mic, 11 * S, "what your watch was", Detect::Final, 0, Some(0.9), S / 2, |a| quiet(a, &mic));
    assert_eq!(mic_row(&a, 11 * S), "Unknown");
    assert_eq!(records(&a, "mic_voice")[0]["reason"], "app_audible");
    let (_t, mut a, mic) = rig(false);
    a.hooks.mic_voice.push_back((Some(0.2), Some(0.1)));
    turn(&mut a, &mic, 11 * S, "what your watch was", Detect::Final, 0, Some(0.9), S / 2, |a| quiet(a, &mic));
    assert_eq!(mic_row(&a, 11 * S), "User", "no app talking: a short quiet line stays his");
}

#[test]
fn app_audible_verdicts() {
    use heimdall_voice::{app_audible_verdict as v, MicVoice::*, Scores};
    let s = |u: f32| Scores { user: Some(u), heimdall: None, room: None };
    let long = heimdall_voice::MIC_RELIABLE_NS;
    assert_eq!(v(Unverified, Some(&s(0.2)), true, 0, 0.004), Unknown, "quiet and unlike him while an app talks");
    assert_eq!(v(Unverified, Some(&s(0.2)), true, long, 0.05), Unknown, "long enough to tell");
    assert_eq!(v(Unverified, Some(&s(0.37)), true, 800_000_000, 0.07), Unverified, "a short line at speaking level keeps the benefit of the doubt");
    assert_eq!(v(Unverified, Some(&s(0.45)), true, long, 0.004), Unverified, "unclear, not unlike him");
    assert_eq!(v(Unverified, Some(&s(0.2)), false, long, 0.004), Unverified, "no app talking: as before");
    assert_eq!(v(Unverified, None, true, long, 0.004), Unverified, "no score: no call");
    assert_eq!(v(Owner, Some(&s(0.8)), true, long, 0.05), Owner);
}

/// Review 12 Nov: his own voice sent back by a friend's open speakers in a call repeats his words in the app's audio.
/// A line his print verified as his stays his and wakes.
#[test]
fn his_verified_voice_echoed_by_an_app_stays_his() {
    let (_t, mut a, mic) = rig(false);
    let app = browser(&mut a);
    let line = "Heimdall, open the comparison page for the build please";
    app_says(&mut a, &app, line, 10 * S + 300_000_000);
    a.hooks.mic_voice.push_back((Some(0.82), Some(0.12)));
    turn(&mut a, &mic, 10 * S, line, Detect::Final, 0, Some(0.97), S / 2, |_| {});
    assert_eq!(mic_row(&a, 10 * S), "User");
    assert!(records(&a, "mic_playback").is_empty());
}

// The spoken unlock for hand actions was removed on 23 Nov (Toby: an on switch means on); its tests went with it.
// ---- end hands ----

/// Review 23 Nov (persona agents): in persona mode only his own lines reach the persona. Another voice on his
/// microphone, playback from the Mac's own output, Heimdall's own voice coming back, an app's and a call's own audio all
/// stay out of it. (A line of his with no verdict reaches him since night 26 Nov: the test below.)
#[cfg(not(feature = "public"))]
#[test]
fn only_his_own_lines_reach_a_persona() {
    let store = crate::persona::tests::store();
    let (c, f) = crate::persona::tests::conductor_with(store.path());
    let (_t, mut a, mic) = rig(false);
    a.hooks.persona = Some(c.clone());
    c.start("Peterson").unwrap();
    // His voice print: to the persona.
    a.hooks.mic_voice.push_back((Some(0.81), Some(0.12)));
    turn(&mut a, &mic, 10 * S, "what is the meaning of suffering", Detect::Final, 0, Some(0.0), 2 * S, |_| {});
    crate::persona::tests::wait_for(|| f.asked.lock().unwrap().len() == 1);
    // Another voice on his microphone.
    a.hooks.mic_voice.push_back((Some(0.31), Some(0.12)));
    turn(&mut a, &mic, 30 * S, "tell me about the dragon of chaos", Detect::Final, 0, Some(0.0), 2 * S, |_| {});
    // Heimdall's own voice coming back through the speakers.
    a.hooks.mic_voice.push_back((Some(0.2), Some(0.71)));
    turn(&mut a, &mic, 50 * S, "the build finished and every test passed", Detect::Final, 0, Some(0.0), 2 * S, |_| {});
    // Playback: the browser's narrator heard on his microphone; and the browser's own audio.
    let app = browser(&mut a);
    app_says(&mut a, &app, NARRATOR, 90 * S);
    let heard: Vec<&str> = NARRATOR.split_whitespace().collect();
    turn(&mut a, &mic, 93 * S, &heard[10..34].join(" "), Detect::Final, 0, Some(0.0), S / 2, |_| {});
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert_eq!(f.asked.lock().unwrap().clone(), ["what is the meaning of suffering"]);
    assert!(c.active().is_some(), "none of them ended the mode");
    // The call's own audio never reaches him; a live call line (here: right after Toby talked to others) ends the mode,
    // with Heimdall's short line saying so.
    let call = a.sources.iter().find(|(_, s)| crate::context_policy::is_call(s)).map(|(id, _)| id.clone()).unwrap();
    a.tools.speech_policy.toby_talked_to_others(119 * S);
    app_says(&mut a, &call, "so what do you think about the meaning of life", 120 * S);
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert_eq!(f.asked.lock().unwrap().len(), 1);
    assert!(c.active().is_none());
    assert_eq!(f.lines.lock().unwrap().clone(), ["A call started, so Jordan has gone; I'm back."]);
    c.start("Peterson").unwrap();
    // His verified voice naming Heimdall brings Heimdall back; the persona never hears it.
    a.hooks.mic_voice.push_back((Some(0.8), Some(0.1)));
    turn(&mut a, &mic, 150 * S, "okay back to Heimdall", Detect::Final, 0, Some(0.0), 2 * S, |_| {});
    assert!(c.active().is_none());
    assert_eq!(f.asked.lock().unwrap().len(), 1);
}

/// Bug notes 2026-11-25T07-26-34 and 2026-11-24T14-02-18: in persona mode a line of his with no voice verdict (the
/// encoder late, a capture gap) went on to the decider, which woke the agent ("trigger d1; model said send 0.91"), and
/// the persona never heard it. Toby, 25 Nov 07:39: "By code, you should be able to switch to Peter". Every line of his
/// is the persona's; the decider never sees it.
#[cfg(not(feature = "public"))]
#[test]
fn his_unverified_line_in_persona_mode_reaches_the_persona_not_the_decider() {
    let store = crate::persona::tests::store();
    let (c, f) = crate::persona::tests::conductor_with(store.path());
    let (_t, mut a, mic) = rig(false);
    a.hooks.persona = Some(c.clone());
    c.start("Peterson").unwrap();
    // No verdict: no voice check answer queued, d1 would say send 0.91.
    turn(&mut a, &mic, 10 * S, "winning by itself is easy so you have to be sneaky to win", Detect::Final, 0, Some(0.91), 2 * S, |_| {});
    crate::persona::tests::wait_for(|| f.asked.lock().unwrap().len() == 1);
    assert_eq!(f.asked.lock().unwrap()[0], "winning by itself is easy so you have to be sneaky to win");
    assert!(outcomes(&a).is_empty(), "the decider saw it: {:?}", outcomes(&a));
    assert!(records(&a, "agent_wake").is_empty());
    assert!(c.active().is_some(), "the mode lasts");
    c.shutdown();
}

/// Toby, 25 Nov 07:39: "I really don't want the decider to do this." In persona mode nothing wakes the agent but his
/// return: a call guest he listens to who names Heimdall or says "send it" (which wakes it outside persona mode,
/// `a_listened_guest_counts_like_toby`) stays context. (A named guest's call line ends the mode first, at its relabel
/// (sources.rs `call_line`); here the relabelled final is handed on as relabel does, minus that step, so the hold
/// itself is what is checked.)
#[cfg(not(feature = "public"))]
#[test]
fn nothing_wakes_the_agent_in_persona_mode() {
    let store = crate::persona::tests::store();
    let (c, _f) = crate::persona::tests::conductor_with(store.path());
    let (_t, mut a, _mic) = rig(false);
    a.hooks.persona = Some(c.clone());
    let mut enrolled = EnrollmentStore::default();
    enrolled.enroll("Kanan", speakers::embedding::Embedding::new(vec![1.; speakers::embedding::DIMENSION]).unwrap()).unwrap();
    enrolled.save(&a.data.join("speakers.json")).unwrap();
    a.send_speakers();
    let call = a.sources.iter().find(|(_, s)| crate::context_policy::is_call(s)).map(|(id, _)| id.clone()).unwrap();
    let line = |a: &mut Pipeline, text: &str, at: u64| {
        let words = timed(text, at);
        let end = words.last().unwrap().end_ns;
        a.audio.insert(call.clone(), AudioRing { start: at - S, samples: vec![0.01; ((end + S - at + S) / 62500) as usize].into() });
        a.listen(ListenEvent::SpeechStart { source: call.clone(), host_time_ns: at }).unwrap();
        a.listen(ListenEvent::FinalUtterance { source: call.clone(), text: text.into(), words, start_ns: at, end_ns: end, forced: false, end_of_turn_probability: 0.9 }).unwrap();
        let (session, origin) = (a.discord[&call].session, a.discord[&call].origin);
        a.speaker_names.insert(TrackId { source: call.clone(), session, speaker: 1 }, "Kanan".into());
        let (from, to) = ((at - origin) as f64 / 1e9 - 0.5, (end - origin) as f64 / 1e9 + 0.5);
        a.discord.get_mut(&call).unwrap().segments = vec![speakers::diar::SpeakerSegment { start_time: from.max(0.), end_time: to, speaker: 1 }];
        let id = *a.awaiting_speaker.keys().next().expect("the call line waits for its speaker");
        let mut final_ = a.awaiting_speaker.remove(&id).unwrap();
        final_.observation.speaker = "Kanan".into();
        final_.turn.role = decide::Role::Other("Kanan".into());
        a.hooks.send_choices.push_back(decide::send::Choice::Send);
        a.give_to_agent(final_).unwrap();
    };
    c.start("Peterson").unwrap();
    a.set_listening("Kanan", true, "menu").unwrap();
    line(&mut a, "I think Heimdall should check the server logs.", 20 * S);
    line(&mut a, "Write down the server name and send it.", 40 * S);
    assert!(c.active().is_some(), "the mode lasts");
    // Both decided as context, neither with a trigger (outside persona mode: `send` by name, then by "send it").
    let decided = outcomes(&a);
    assert!(decided.len() == 2 && decided.iter().all(|(o, t)| o != "send" && t.is_none()), "{decided:?}");
    assert!(records(&a, "agent_wake").is_empty());
    c.shutdown();
}

/// Toby, 23 Nov 19:52: "the decider should also work, because when I was talking to them I don't think the decider
/// worked, so I was just sitting in silence hoping it was sent to them". A turn that reaches the persona gets the same
/// acknowledgement as a wake to Heimdall: the wake sound and the island's send arrow; with Agent off (dry run) neither.
#[cfg(not(feature = "public"))]
#[test]
fn a_persona_turn_gets_the_wake_sound_and_the_send_arrow() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for agent_on in [true, false] {
        let store = crate::persona::tests::store();
        let (c, f) = crate::persona::tests::conductor_with(store.path());
        let (_t, mut a, mic) = rig(agent_on);
        a.hooks.persona = Some(c.clone());
        let played = std::sync::Arc::new(AtomicUsize::new(0));
        let count = played.clone();
        a.tools.speech_policy.set_player(std::sync::Arc::new(move || { count.fetch_add(1, Ordering::SeqCst); }));
        c.start("Peterson").unwrap();
        a.hooks.ui.lock().unwrap().clear();
        a.hooks.mic_voice.push_back((Some(0.81), Some(0.12)));
        turn(&mut a, &mic, 10 * S, "what is the meaning of suffering", Detect::Final, 0, Some(0.0), 2 * S, |_| {});
        crate::persona::tests::wait_for(|| f.asked.lock().unwrap().len() == 1);
        let arrows = a.hooks.ui.lock().unwrap().iter().filter(|u| matches!(u, ui::UiUpdate::AgentSent)).count();
        assert_eq!((played.load(Ordering::SeqCst), arrows), if agent_on { (1, 1) } else { (0, 0) }, "agent on: {agent_on}");
        c.shutdown();
    }
}

/// The notch's persona panel: what Toby types there goes to the persona, acknowledged as a spoken turn is; its Back
/// ends the mode.
#[cfg(not(feature = "public"))]
#[test]
fn the_notch_panel_types_to_the_persona_and_back_ends_the_mode() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let store = crate::persona::tests::store();
    let (c, f) = crate::persona::tests::conductor_with(store.path());
    let (_t, mut a, _mic) = rig(true);
    a.hooks.persona = Some(c.clone());
    let played = std::sync::Arc::new(AtomicUsize::new(0));
    let count = played.clone();
    a.tools.speech_policy.set_player(std::sync::Arc::new(move || { count.fetch_add(1, Ordering::SeqCst); }));
    c.start("Peterson").unwrap();
    a.action(ui::UiAction::PersonaTyped("and what of responsibility".into())).unwrap();
    crate::persona::tests::wait_for(|| f.asked.lock().unwrap().len() == 1);
    assert_eq!(f.asked.lock().unwrap()[0], "and what of responsibility");
    assert_eq!(played.load(Ordering::SeqCst), 1, "the wake sound for his typed turn");
    let view = c.view().expect("the mode lasts");
    assert_eq!(view.turns[0], ("toby".to_string(), "and what of responsibility".to_string()));
    a.action(ui::UiAction::PersonaEnd).unwrap();
    assert!(c.active().is_none(), "Back ended the mode");
    assert!(c.view().is_none());
}

// ---- Bug 14 Dec 18:05: a long line whose most spoken six seconds the microphone no longer holds ----

/// Words `(start, end)` in ms after `base`.
fn words_at(base: u64, spans: &[(u64, u64)]) -> Vec<Word> {
    spans.iter().enumerate().map(|(i, (x, y))| Word { text: format!("w{i}"), start_ns: base + x * 1_000_000, end_ns: base + y * 1_000_000, confidence: 0.9 }).collect()
}
/// The 18:05 line's shape: 91 s on the Shure, a word every 1.5 s, dense from 4.5 to 10.5 s and again from 80 to 86 s.
/// The sparse words stop at both edges of each dense stretch (inclusive), so none extends it: a sparse word at 10.5 s
/// would make 4.8-10.8 s the densest six seconds instead of 4.5-10.5 s. Both dense stretches cover 5 s; the earlier wins
/// the tie when all of the line is held.
fn line_91s() -> Vec<(u64, u64)> {
    let mut spans: Vec<(u64, u64)> = (0..61).map(|i| (i * 1500, i * 1500 + 300)).filter(|(x, _)| !(4500..=10_500).contains(x) && !(80_000..=86_000).contains(x)).collect();
    spans.extend((0..20).map(|i| (4500 + i * 300, 4500 + i * 300 + 250)));
    spans.extend((0..20).map(|i| (80_000 + i * 300, 80_000 + i * 300 + 250)));
    spans.sort();
    spans
}

#[test]
fn a_long_lines_judged_stretch_stays_within_the_held_audio() {
    use super::mic_voice::{held_stretch, Held};
    let base = 1_000 * S;
    let words = words_at(base, &line_91s());
    let (start, end) = (words[0].start_ns, words.last().unwrap().end_ns);
    // Before the fix: the densest six seconds, which the microphone no longer holds.
    let (_, all, how) = held_stretch(words.clone(), start, end, None);
    assert_eq!((all, how), ((base + 4500 * 1_000_000, base + 10_500 * 1_000_000), Held::Whole));
    // The 30 s the microphone keeps at the final: from 64 s to 94 s.
    let held = (base + 64 * S, base + 94 * S);
    let (kept, (from, to), how) = held_stretch(words.clone(), start, end, Some(held));
    assert_eq!(how, Held::Moved);
    assert_eq!((from, to), (base + 80 * S, base + 86 * S), "the most spoken six seconds still held");
    assert!(kept.iter().all(|w| w.start_ns >= held.0 && w.end_ns <= held.1), "only whole words still held");
    // Boundaries: a word cut by the held audio's start or end is not judged; one exactly at its edges is.
    let edge = words_at(base, &[(1000, 1300), (63_900, 64_100), (64_000, 64_300), (64_400, 64_700), (93_700, 94_000), (93_900, 94_200)]);
    let (kept, (from, to), how) = held_stretch(edge.clone(), edge[0].start_ns, edge[5].end_ns, Some(held));
    assert_eq!(how, Held::Moved);
    let names: Vec<_> = kept.iter().map(|w| w.text.as_str()).collect();
    assert_eq!(names, ["w2", "w3", "w4"]);
    assert_eq!((from, to), (base + 64 * S, base + 70 * S), "six seconds from the first held word");
    let mut spans: Vec<(u64, u64)> = (0..20).map(|i| (1000 + i * 250, 1000 + i * 250 + 250)).collect();
    spans.extend([(64_000, 64_100), (70_000, 70_500), (70_600, 71_000)]);
    let tail = words_at(base, &spans);
    let (_, (from, to), how) = held_stretch(tail.clone(), tail[0].start_ns, tail.last().unwrap().end_ns, Some(held));
    assert_eq!((from, to, how), (base + 70 * S, base + 71 * S, Held::Moved), "never past its last word: no audio after the line");
    // Insufficient evidence: only a word cut by the held start, or nothing held after the line's last word.
    let cut = words_at(base, &[(1000, 1300), (63_900, 64_100)]);
    assert_eq!(held_stretch(cut.clone(), cut[0].start_ns, cut[1].end_ns, Some(held)).2, Held::Lost);
    let (later_from, later_to) = (end + S, end + 31 * S);
    assert_eq!(held_stretch(words.clone(), start, end, Some((later_from, later_to))).2, Held::Lost, "no later audio of this line");
    // The echo guard's exclusions stay out: only the kept words (here the sparse ones) are chosen among.
    let kept_by_guard: Vec<Word> = words.iter().filter(|w| !(80 * S..86 * S).contains(&(w.start_ns - base))).cloned().collect();
    let (kept, (from, to), how) = held_stretch(kept_by_guard.clone(), start, end, Some(held));
    assert_eq!(how, Held::Moved);
    assert!(kept.iter().all(|w| kept_by_guard.iter().any(|k| k.start_ns == w.start_ns)), "no excluded word comes back");
    assert!(from >= held.0 && to <= held.1 && to - from <= 6 * S);
    // A normal short line, held whole: exactly as before.
    let short = words_at(base, &[(100_000, 100_400), (100_400, 100_900), (101_000, 102_000)]);
    let ring = Some((base + 99 * S, base + 104 * S));
    assert_eq!(held_stretch(short.clone(), short[0].start_ns, short[2].end_ns, ring), (short.clone(), (short[0].start_ns, short[2].end_ns), Held::Whole));
}

/// The 18:05 line end to end, held only in its last 30 s: its whole-line check is asked on audio the microphone holds,
/// never on the gone audio; since 15 Dec (fail closed) his voice there no longer grants a line whose earlier speech is
/// gone (`unheld`): held as not his, nothing more asked.
#[test]
fn the_18_05_line_is_judged_on_audio_the_microphone_holds() {
    let (_t, mut a, mic) = rig(false);
    a.hooks.voice_identity = true;
    let base = capture::host_now_ns() - 120 * S;
    let words = words_at(base, &line_91s());
    let (onset, end) = (words[0].start_ns, words.last().unwrap().end_ns);
    let final_line = |a: &mut Pipeline, mic: &str, ring: AudioRing| {
        let mic = mic.to_owned();
        a.audio.insert(mic.clone(), ring);
        a.listen(ListenEvent::SpeechStart { source: mic.clone(), host_time_ns: onset }).unwrap();
        a.listen(ListenEvent::SpeechEnd { source: mic.clone(), host_time_ns: end }).unwrap();
        a.hooks.send.push_back(0.99);
        let text = listen::Transcript::from_words(words.clone()).text;
        a.listen(ListenEvent::FinalUtterance { source: mic.clone(), text, start_ns: onset, end_ns: end, words: words.clone(), forced: false, end_of_turn_probability: 0.96 }).unwrap();
    };
    a.hooks.mic_voice.push_back((Some(0.8), Some(0.1)));
    final_line(&mut a, &mic, AudioRing { start: base + 64 * S, samples: vec![0.02; (30 * S / 62500) as usize].into() });
    let v = records(&a, "mic_voice");
    assert_eq!(v.len(), 1);
    assert_eq!((v[0]["voice"].as_str(), v[0]["reason"].as_str(), v[0]["held"].as_str()), (Some("unverified"), Some("unheld"), Some("moved")), "{}", v[0]);
    assert_eq!((v[0]["start_ns"].as_u64(), v[0]["end_ns"].as_u64()), (Some(base + 80 * S), Some(base + 86 * S)), "asked on the held audio");
    let gone = words.iter().filter(|w| w.start_ns < base + 64 * S).count() as u64;
    assert_eq!((v[0]["complete"].as_bool(), v[0]["unheld_words"].as_u64()), (Some(false), Some(gone)), "{}", v[0]);
    assert_eq!(outcomes(&a), [("held_not_user".to_string(), None)]);
    assert!(a.mic_voices.probe.spans.is_empty() && v[0].get("spans").is_none(), "nothing more asked");
    // Nothing of the line held any more (a capture gap left only later audio): no verdict, never one from that audio.
    let (_t, mut a, mic) = rig(false);
    a.hooks.voice_identity = true;
    a.hooks.mic_voice.push_back((Some(0.8), Some(0.1)));
    final_line(&mut a, &mic, AudioRing { start: end + S, samples: vec![0.02; (10 * S / 62500) as usize].into() });
    let v = records(&a, "mic_voice");
    assert_eq!((v[0]["voice"].as_str(), v[0]["reason"].as_str(), v[0]["held"].as_str()), (Some("unverified"), Some("unheld"), Some("lost")), "{}", v[0]);
    assert_eq!(a.hooks.mic_voice.len(), 1, "no voice was asked");
    assert_eq!(outcomes(&a), [("held_not_user".to_string(), None)]);
}

// ---- Review 14 Dec: what the check is handed, whose voice the held stretch is, and the failures around it ----

/// The microphone's audio from `start` for `secs`, each sample distinct, so a clip says which instants it holds.
fn marked_ring(start: u64, secs: u64) -> AudioRing {
    AudioRing { start, samples: (0..secs * S / 62500).map(|i| (i + 1) as f32 * 1e-6).collect() }
}
/// The instants (host clock) a clip taken from `marked_ring(start, _)` holds.
fn instants(start: u64, clip: &[f32]) -> Vec<u64> {
    clip.iter().map(|v| start + ((v * 1e6).round() as u64 - 1) * 62500).collect()
}
/// One final on `mic` with `words`, the microphone holding `ring`, d1 saying `send`.
fn final_on(a: &mut Pipeline, mic: &str, ring: Option<AudioRing>, words: &[Word], send: f32) {
    let (onset, end) = (words[0].start_ns, words.last().unwrap().end_ns);
    match ring { Some(r) => { a.audio.insert(mic.into(), r); } None => { a.audio.remove(mic); } }
    a.listen(ListenEvent::SpeechStart { source: mic.into(), host_time_ns: onset }).unwrap();
    a.listen(ListenEvent::SpeechEnd { source: mic.into(), host_time_ns: end }).unwrap();
    a.hooks.send.push_back(send);
    let text = listen::Transcript::from_words(words.to_vec()).text;
    a.listen(ListenEvent::FinalUtterance { source: mic.into(), text, start_ns: onset, end_ns: end, words: words.to_vec(), forced: false, end_of_turn_probability: 0.96 }).unwrap();
}
/// The wake sounds played and send arrows shown so far.
fn wake_signs(a: &Pipeline, played: &std::sync::atomic::AtomicUsize) -> (usize, usize) {
    (played.load(std::sync::atomic::Ordering::SeqCst), a.hooks.ui.lock().unwrap().iter().filter(|u| matches!(u, ui::UiUpdate::AgentSent)).count())
}
fn count_sounds(a: &mut Pipeline) -> std::sync::Arc<std::sync::atomic::AtomicUsize> {
    let played = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = played.clone();
    a.tools.speech_policy.set_player(std::sync::Arc::new(move || { count.fetch_add(1, std::sync::atomic::Ordering::SeqCst); }));
    played
}

/// The check is handed exactly the judged stretch's own audio: a short line's words and nothing after them (the ring
/// holds two more seconds), a long line's most spoken six seconds cut at its last word (before, 13-19 s took a second of
/// whatever followed the line), the 18:05 line's held stretch, and over the echo only his kept words' audio.
#[test]
fn the_check_is_handed_only_this_lines_own_audio() {
    let (_t, mut a, mic) = rig(false);
    a.hooks.voice_identity = true;
    let base = capture::host_now_ns() - 200 * S;
    let ms = |t: u64| base + t * 1_000_000;
    let check = |a: &mut Pipeline, words: &[Word], ring_start: u64| -> Vec<u64> {
        a.hooks.mic_voice.push_back((Some(0.8), Some(0.1)));
        let n = a.mic_voices.probe.asked.len();
        a.mic_voice(&mic, "u", words[0].start_ns, words.last().unwrap().end_ns, words, None);
        assert_eq!(a.mic_voices.probe.asked.len(), n + 1, "one check");
        instants(ring_start, a.mic_voices.probe.asked[n].0.as_deref().expect("a clip"))
    };
    let span = |t: &[u64]| (*t.first().unwrap(), *t.last().unwrap(), t.len());
    // A short line, 2.0-4.0 s, the ring holding 0-30 s: every instant from its first word to its last, once, in order.
    a.audio.insert(mic.clone(), marked_ring(base, 30));
    let t = check(&mut a, &words_at(base, &[(2000, 2400), (2500, 3500), (3600, 4000)]), base);
    assert_eq!(span(&t), (ms(2000), ms(4000) - 62500, 32_000));
    assert!(t.windows(2).all(|w| w[1] == w[0] + 62500), "contiguous, no sample twice");
    // A long line whose most spoken six seconds start at 13 s and whose last word ends at 18 s.
    let mut long: Vec<(u64, u64)> = vec![(10_000, 10_200)];
    long.extend((0..25).map(|i| (13_000 + i * 200, 13_000 + i * 200 + 200)));
    let t = check(&mut a, &words_at(base, &long), base);
    assert_eq!(span(&t), (ms(13_000), ms(18_000) - 62500, 80_000), "nothing after the line's last word");
    // The 18:05 line: the ring holds 64-94 s, the judged audio is 80-86 s of it.
    let ring = base + 64 * S;
    a.audio.insert(mic.clone(), marked_ring(ring, 30));
    let words = words_at(base, &line_91s());
    let t = check(&mut a, &words, ring);
    assert_eq!(span(&t), (ms(80_000), ms(86_000) - 62500, 96_000));
    // Over the echo (end to end): Heimdall's sentence covers 1.0-3.5 s, the guard keeps "wait Heimdall push it now"
    // (2.6-3.9 s); only their padded audio is judged, never the echoed words at 1.1-1.9 s or what follows 3.9 s.
    let (_t, mut a, mic) = rig(false);
    a.tools.speech_policy.sentence_started("The build finished and every test passed.", ms(1000), true);
    a.tools.speech_policy.voice_stopped(ms(3500));
    a.hooks.mic_voice.push_back((Some(0.74), Some(0.3)));
    let heard = words_at(base, &[(1100, 1250), (1250, 1500), (1500, 1900), (2600, 2800), (2800, 3200), (3300, 3500), (3500, 3700), (3700, 3900)]);
    let heard: Vec<Word> = heard.into_iter().zip(["The", "build", "finished", "wait", "Heimdall", "push", "it", "now"]).map(|(w, t)| Word { text: t.into(), ..w }).collect();
    final_on(&mut a, &mic, Some(marked_ring(base, 30)), &heard, 0.9);
    let v = records(&a, "mic_voice");
    assert_eq!((v.len(), v[0]["stretch"].as_bool()), (1, Some(true)), "{v:?}");
    let t = instants(base, a.mic_voices.probe.asked[0].0.as_deref().unwrap());
    assert!(t.iter().all(|x| (ms(2600)..ms(3900)).contains(x)), "only the kept words' audio");
    assert!(t.contains(&ms(2600)) && t.contains(&(ms(3900) - 62500)), "all of it");
}

/// The stretch the microphone still holds decides the line, whoever it is: someone else's voice there is Unknown and
/// never wakes; Heimdall's own voice there is archived as Heimdall's and never decided. The 18:05 shape both times.
#[test]
fn a_held_stretch_in_another_voice_or_heimdalls_never_wakes() {
    let base = capture::host_now_ns() - 120 * S;
    let words = words_at(base, &line_91s());
    let ring = || Some(AudioRing { start: base + 64 * S, samples: vec![0.02; (30 * S / 62500) as usize].into() });
    let (_t, mut a, mic) = rig(true);
    a.hooks.voice_identity = true;
    let played = count_sounds(&mut a);
    a.hooks.ui.lock().unwrap().clear();
    a.hooks.mic_voice.push_back((Some(0.24), Some(0.1)));
    final_on(&mut a, &mic, ring(), &words, 0.99);
    let v = records(&a, "mic_voice");
    assert_eq!((v[0]["voice"].as_str(), v[0]["held"].as_str(), v[0]["reliable"].as_bool()), (Some("unknown"), Some("moved"), Some(true)), "{}", v[0]);
    assert_eq!(row(&a, words[0].start_ns).0, "Unknown");
    assert_eq!(outcomes(&a), [("held_not_user".to_string(), None)]);
    assert!(records(&a, "agent_wake").is_empty());
    assert_eq!(wake_signs(&a, &played), (0, 0), "no wake sound, no send arrow");
    let (_t, mut a, mic) = rig(true);
    a.hooks.voice_identity = true;
    a.hooks.mic_voice.push_back((Some(0.2), Some(0.81)));
    final_on(&mut a, &mic, ring(), &words, 0.99);
    assert_eq!(records(&a, "mic_voice")[0]["voice"].as_str(), Some("heimdall"));
    assert_eq!(row(&a, words[0].start_ns), ("Heimdall".into(), "archive_only".into()));
    assert!(outcomes(&a).is_empty() && records(&a, "agent_wake").is_empty(), "never decided");
}

/// No audio, too little audio, or an answer that came late: no verdict, so no authority. The line is held as not his
/// (`held_not_user`), with no wake sound, no send arrow and no agent wake; his verified line right after wakes with both.
/// A late answer is not remembered as a verdict: the next check of the same line is offered it again.
#[test]
fn missing_or_late_audio_is_held_and_never_looks_like_a_wake() {
    let base = capture::host_now_ns() - 200 * S;
    let line = |at: u64| words_at(base, &[(at, at + 600), (at + 700, at + 1500), (at + 1600, at + 2600)]);
    let ring = |from: u64| Some(AudioRing { start: base + from * S, samples: vec![0.02; (30 * S / 62500) as usize].into() });
    let (_t, mut a, mic) = rig(true);
    a.hooks.voice_identity = true;
    a.mic_voices.probe.audio_checked = true;
    let played = count_sounds(&mut a);
    a.hooks.ui.lock().unwrap().clear();
    let reasons = |a: &Pipeline| records(a, "mic_voice").iter().map(|r| r["reason"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
    // No ring at all, then a 0.3 s line the ring holds whole, too short to check (15 Dec: a ring holding only part of
    // a line is `unheld`, the 69 s line's tests below).
    a.hooks.mic_voice.push_back((Some(0.8), Some(0.1)));
    final_on(&mut a, &mic, None, &line(10_000), 0.99);
    final_on(&mut a, &mic, ring(20), &words_at(base, &[(30_000, 30_300)]), 0.99);
    assert_eq!(reasons(&a), ["no_audio", "too_short"]);
    assert_eq!(a.hooks.mic_voice.len(), 1, "no score without audio");
    // The answer comes after the final's wait.
    a.mic_voices.probe.late = 1;
    final_on(&mut a, &mic, ring(40), &line(50_000), 0.99);
    assert_eq!(reasons(&a).len(), 2, "a late answer is no verdict on record");
    assert_eq!(outcomes(&a), vec![("held_not_user".to_string(), None); 3]);
    assert!(records(&a, "agent_wake").is_empty());
    assert_eq!(wake_signs(&a, &played), (0, 0), "held is never shown or sounded as a wake");
    // His verified line is sent (its delivered wake and both signs: the test below, on the built-in agent).
    final_on(&mut a, &mic, ring(60), &line(70_000), 0.99);
    assert_eq!(reasons(&a).last().unwrap(), "scored");
    assert_eq!(outcomes(&a).last().unwrap(), &("send".to_string(), Some("d1".to_string())));
    // Late, then asked again: the waiting answer is offered to the same line's next check and nothing was cached.
    let w = line(100_000);
    a.audio.insert(mic.clone(), ring(90).unwrap());
    a.mic_voices.probe.late = 1;
    let first = a.mic_voice(&mic, "u", w[0].start_ns, w[2].end_ns, &w, None);
    assert_eq!((first.voice, first.reason), (heimdall_voice::MicVoice::Unverified, "late"));
    assert!(a.mic_voices.pending.contains_key(&mic), "kept for the next check");
    a.hooks.mic_voice.push_back((Some(0.8), Some(0.1)));
    let again = a.mic_voice(&mic, "u", w[0].start_ns, w[2].end_ns, &w, None);
    assert_eq!(again.voice, heimdall_voice::MicVoice::Owner);
    assert!(a.mic_voices.probe.asked.last().unwrap().1, "the late answer was offered");
}

/// After a held line (no audio), his verified line wakes the agent once, the agent gets it, and the wake sound plays
/// once his turn has ended (`wake_sound_after_turn`). The held line wakes nothing and shows or sounds nothing. The send
/// arrow is the supervisor's own (bridge/supervisor.rs, sent through its `ui::Ui` only on `WakeOutcome::Delivered`); this
/// rig's pipeline has no Ui, so the arrow cannot show here, and the pipeline must not send one for a supervisor wake itself.
/// Heimdall T3's rig has no relay to deliver to (its wake is held for the next start), so this runs on the built-in agent.
#[test]
#[cfg_attr(feature = "relay-only", ignore = "drives the built-in agent (the fake Pi); Heimdall T3 has none: its relay-only path is the heimdall_t3_* tests")]
fn his_verified_line_after_a_held_one_wakes_with_both_signs() {
    use std::time::{Duration, Instant};
    let base = capture::host_now_ns() - 200 * S;
    let line = |at: u64| words_at(base, &[(at, at + 600), (at + 700, at + 1500), (at + 1600, at + 2600)]);
    let ring = |from: u64| Some(AudioRing { start: base + from * S, samples: vec![0.02; (30 * S / 62500) as usize].into() });
    let wakes_sent = |a: &Pipeline| records(a, "agent_send").iter().filter(|r| r["query"] == true).count();
    let answered = |a: &Pipeline| records(a, "agent_reply").iter().filter(|r| r["event"]["kind"] == "complete" && r["event"]["error"] == false).count();
    let (_t, mut a, mic) = rig(true);
    a.hooks.voice_identity = true;
    a.mic_voices.probe.audio_checked = true;
    let played = count_sounds(&mut a);
    a.hooks.ui.lock().unwrap().clear();
    final_on(&mut a, &mic, None, &line(10_000), 0.99);
    assert_eq!(outcomes(&a), [("held_not_user".to_string(), None)]);
    a.test_agent().barrier().unwrap();
    assert!(records(&a, "agent_wake").is_empty(), "held wakes nothing");
    assert_eq!(wakes_sent(&a), 0);
    assert_eq!(wake_signs(&a, &played), (0, 0), "held is never shown or sounded as a wake");
    // A ready spoken reply replaces the cue. Hold the fake reply until the cue plays.
    let hold = a.data.join("hold-reply");
    std::fs::write(&hold, b"hold").unwrap();
    a.hooks.mic_voice.push_back((Some(0.8), Some(0.1)));
    final_on(&mut a, &mic, ring(60), &line(70_000), 0.99);
    assert_eq!(outcomes(&a).last().unwrap(), &("send".to_string(), Some("d1".to_string())));
    // The supervisor has taken the wake once its queue passes the barrier: one wake, sent to the agent once.
    a.test_agent().barrier().unwrap();
    assert_eq!(records(&a, "agent_wake").len(), 1, "one real wake");
    assert_eq!(wakes_sent(&a), 1, "the wake went to the agent once");
    // His turn ends (no more speech): the sound waits for that end; the fake Pi answers the delivered wake.
    a.tools.toby.set_turn_max(Duration::from_millis(1));
    let began = Instant::now();
    while played.load(std::sync::atomic::Ordering::SeqCst) == 0 && began.elapsed() < Duration::from_secs(15) {
        std::thread::sleep(Duration::from_millis(5));
    }
    std::fs::remove_file(hold).unwrap();
    assert_eq!(wake_signs(&a, &played), (1, 0), "the cue preceded the reply");
    while answered(&a) == 0 {
        assert!(began.elapsed() < Duration::from_secs(15), "timed out: answered {}, signs {:?}", answered(&a), wake_signs(&a, &played));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(records(&a, "agent_wake").len(), 1, "still one wake");
    assert_eq!(wake_signs(&a, &played), (1, 0), "one sound; the arrow is the supervisor's, never the pipeline's own");
}

/// An answer asked for one utterance is never used for another voice's: a new utterance on the same microphone (another
/// start) or the same utterance grown past the asked clip by more than the slack (someone else went on) is asked again,
/// and the old answer is dropped. A verdict is cached only for the same stretch: more words are judged anew.
#[test]
fn an_earlier_answer_or_verdict_never_carries_to_another_voice() {
    let (_t, mut a, mic) = rig(false);
    a.hooks.voice_identity = true;
    let base = capture::host_now_ns() - 200 * S;
    a.audio.insert(mic.clone(), marked_ring(base, 30));
    let ask = |a: &mut Pipeline, start: u64, end: u64| {
        a.mic_voices.pending.insert(mic.clone(), (start, end, crossbeam_channel::bounded(1).1));
    };
    let check = |a: &mut Pipeline, w: &[Word], user: f32| {
        a.hooks.mic_voice.push_back((Some(user), Some(0.1)));
        let h = a.mic_voice(&mic, "u", w[0].start_ns, w.last().unwrap().end_ns, w, None);
        (h.voice, a.mic_voices.probe.asked.last().unwrap().1, a.mic_voices.pending.contains_key(&mic))
    };
    use heimdall_voice::MicVoice::{Owner, Unknown};
    // His utterance at 2 s was asked at its speech end; another voice's utterance at 6 s is judged on its own.
    let his = words_at(base, &[(2000, 2600), (2700, 3800)]);
    ask(&mut a, his[0].start_ns, his[1].end_ns);
    assert_eq!(check(&mut a, &words_at(base, &[(6000, 6800), (6900, 8000)]), 0.24), (Unknown, false, false));
    // The same start, grown by 1.2 s of another voice: asked again.
    ask(&mut a, his[0].start_ns, his[1].end_ns);
    let grown = words_at(base, &[(2000, 2600), (2700, 3800), (4000, 5000)]);
    assert_eq!(check(&mut a, &grown, 0.24), (Unknown, false, false));
    // A continuous final can grow across the short-voice threshold without
    // exceeding the old 400 ms prefetch slack. Recheck the whole 900 ms.
    ask(&mut a, base + 14 * S, base + 14 * S + 650 * MS);
    let tail = words_at(base + 14 * S, &[(0, 900)]);
    // Short, inconclusive speech is unverified. It cannot inherit the prior answer.
    assert_eq!(check(&mut a, &tail, 0.24), (heimdall_voice::MicVoice::Unverified, false, false));
    // The control: the same utterance, as asked, uses the answer.
    let his_too = words_at(base + 20 * S, &[(0, 600), (700, 1800)]);
    ask(&mut a, his_too[0].start_ns, his_too[1].end_ns);
    assert_eq!(check(&mut a, &his_too, 0.8), (Owner, true, false));
    // Cache: the same stretch is not checked twice; the stretch with more words is.
    let n = a.mic_voices.probe.asked.len();
    let first = words_at(base + 10 * S, &[(0, 600), (700, 1800)]);
    assert_eq!(check(&mut a, &first, 0.8).0, Owner);
    a.hooks.mic_voice.clear();
    assert_eq!(a.mic_voice(&mic, "u", first[0].start_ns, first[1].end_ns, &first, None).voice, Owner, "cached");
    let more = words_at(base + 10 * S, &[(0, 600), (700, 1800), (2000, 3200)]);
    assert_eq!(check(&mut a, &more, 0.24).0, Unknown, "more words, another check");
    assert_eq!(a.mic_voices.probe.asked.len(), n + 2);
}

// ---- Bug 14 Dec: two people on one primary microphone, one final scored his from one six-second clip ----

/// Words `n` of them, one every 300 ms (250 ms long) from `at` ms after `base`.
fn run(base: u64, at: u64, n: u64) -> Vec<Word> {
    words_at(base, &(0..n).map(|i| (at + i * 300, at + i * 300 + 250)).collect::<Vec<_>>())
}
fn joined(parts: &[Vec<Word>]) -> Vec<Word> {
    parts.concat()
}
fn unit_embedding() -> speakers::embedding::Embedding {
    let mut v = vec![0.; speakers::embedding::DIMENSION];
    v[3] = 1.;
    speakers::embedding::Embedding::new(v).unwrap()
}
/// A rig whose print has identified him, the microphone holding 30 s of marked audio from `base`.
fn identified(base: u64) -> (tempfile::TempDir, Pipeline, String) {
    let (t, mut a, mic) = rig(false);
    a.hooks.voice_identity = true;
    a.audio.insert(mic.clone(), marked_ring(base, 30));
    (t, a, mic)
}
fn judge(a: &mut Pipeline, mic: &str, words: &[Word], echo: Option<&echo_guard::Verdict>) -> mic_voice::Heard {
    a.mic_voice(mic, "u", words[0].start_ns, words.last().unwrap().end_ns, words, echo)
}

#[test]
fn speech_spans_split_at_pauses_and_spans_decide_together() {
    use super::mic_voice::{spans_verdict, speech_spans, SpanVoice::{Fragment, His, Other, Over, Unchecked, Unclear}};
    use heimdall_voice::MicVoice;
    let base = 0;
    // The observed pauses between voices (1.05-3.34 s) split; his own gaps under 0.9 s do not.
    let w = words_at(base, &[(0, 500), (600, 1000), (2050, 2400), (2500, 2900), (3800, 4000), (7340, 7600)]);
    let spans: Vec<usize> = speech_spans(&w).iter().map(Vec::len).collect();
    assert_eq!(spans, [2, 2, 1, 1]);
    assert_eq!(speech_spans(&[]).len(), 0);
    let s = 1_000_000_000u64;
    for complete in [true, false] {
        assert_eq!(spans_verdict(&[(5 * s, His), (3 * s, His)], complete), None, "the same speaker");
        assert_eq!(spans_verdict(&[(5 * s, His), (3 * s, Other)], complete), Some(("mixed", MicVoice::Unknown)));
        assert_eq!(spans_verdict(&[(3 * s, Other), (5 * s, His)], complete), Some(("mixed", MicVoice::Unknown)), "the reverse");
        assert_eq!(spans_verdict(&[(5 * s, His), (2 * s, Other), (2 * s, Unchecked), (s / 3, Fragment)], complete), Some(("mixed", MicVoice::Unknown)), "a confirmed other voice outranks every doubt");
        // Doubts are Unverified: no authority, never called someone else's.
        assert_eq!(spans_verdict(&[(5 * s, His), (2 * s, Unclear)], complete), Some(("span_unclear", MicVoice::Unverified)));
        assert_eq!(spans_verdict(&[(5 * s, His), (2 * s, Unchecked)], complete), Some(("span_unchecked", MicVoice::Unverified)));
        assert_eq!(spans_verdict(&[(5 * s, His), (2 * s, His), (2 * s, His), (2 * s, His), (2 * s, Over)], complete), Some(("span_over", MicVoice::Unverified)));
        assert_eq!(spans_verdict(&[(2 * s, His), (s / 2, Fragment), (s / 2, Fragment), (s / 2, Fragment), (s, Fragment)], complete).map(|v| v.1), Some(MicVoice::Unverified));
    }
    for fragment in [s / 3, s / 2] {
        assert_eq!(spans_verdict(&[(5 * s, His), (fragment, Fragment), (3 * s, His)], true), Some(("fragment", MicVoice::Unverified)));
    }
    assert_eq!(spans_verdict(&[(5 * s, His), (s / 5, Fragment), (s / 5, Fragment)], true), Some(("fragment", MicVoice::Unverified)));
    assert_eq!(spans_verdict(&[(s, His), (s / 3, Fragment)], true), Some(("fragment", MicVoice::Unverified)), "short owner speech stays strict");
    assert_eq!(spans_verdict(&[(5 * s, His), (s / 3, Fragment), (s / 3, Fragment), (3 * s, His)], true), Some(("fragment", MicVoice::Unverified)), "multiple fragments over 0.5 s stay Unverified");
    assert_eq!(spans_verdict(&[(s / 2, Fragment), (s / 2, Fragment)], true), Some(("fragment", MicVoice::Unverified)), "short replies only");
    // Held only in part (the 18:05 rule): fragments ride with his verified speech while they are less of it.
    assert_eq!(spans_verdict(&[(5 * s, His), (s / 3, Fragment), (3 * s, His)], false), None);
    assert_eq!(spans_verdict(&[(2 * s, His), (s / 2, Fragment), (s / 2, Fragment), (s / 2, Fragment), (s, Fragment)], false), Some(("fragments", MicVoice::Unverified)));
    assert_eq!(spans_verdict(&[(s / 2, Fragment), (s / 2, Fragment)], false), None);
    // Whole-line Unknown (`Other`): uniform Other stays codable; His or any doubt keeps Unknown (never Unverified).
    use super::mic_voice::spans_verdict_for;
    assert_eq!(spans_verdict_for(&[(5 * s, Other), (3 * s, Other)], true, Other), None);
    assert_eq!(spans_verdict_for(&[(5 * s, Other), (3 * s, His)], true, Other), Some(("mixed", MicVoice::Unknown)));
    assert_eq!(spans_verdict_for(&[(5 * s, Other), (2 * s, Unclear)], true, Other), Some(("span_unclear", MicVoice::Unknown)));
    assert_eq!(spans_verdict_for(&[(5 * s, Other), (2 * s, Unchecked)], true, Other), Some(("span_unchecked", MicVoice::Unknown)));
    assert_eq!(spans_verdict_for(&[(5 * s, Other), (s / 3, Fragment)], true, Other), Some(("fragment", MicVoice::Unknown)));
    assert_eq!(spans_verdict_for(&[(5 * s, Other), (s / 3, Fragment)], false, Other), None);
}

/// Bug 2026-12-14T19-46-59: when a guest speaks longer than Toby in a mixed utterance (or a continuous quick turn
/// scores Unknown on its six-second window), span and half checks still run so mixed audio never invents a room guest
/// identity or assigns his words to one. Uniform guest spans remain codable; doubted spans keep Unknown (never
/// downgraded to Unverified) and drop the embedding.
#[test]
fn a_mixed_unknown_final_never_codes_a_room_guest_or_downgrades_unknown() {
    use heimdall_voice::MicVoice::Unknown;
    let base = capture::host_now_ns() - 200 * S;
    let ring = || Some(AudioRing { start: base, samples: vec![0.02; (30 * S / 62500) as usize].into() });
    // Guest 6 s + 1.35 s pause + Toby 4.5 s: whole-line is Unknown, span check catches Toby -> mixed, uncodable.
    let mixed_spans = joined(&[run(base, 0, 20), run(base, 7300, 15)]);
    let (_t, mut a, mic) = rig(false);
    a.hooks.voice_identity = true;
    a.hooks.mic_voice.extend([OTHER, HIS]);
    a.hooks.mic_embedding.push_back(unit_embedding());
    final_on(&mut a, &mic, ring(), &mixed_spans, 0.99);
    let v = records(&a, "mic_voice");
    assert_eq!((v[0]["voice"].as_str(), v[0]["reason"].as_str()), (Some("unknown"), Some("mixed")), "{v:?}");
    assert_eq!(v[0]["spans"][0]["voice"], "other");
    assert_eq!(v[0]["spans"][1]["voice"], "his");
    assert_eq!(row(&a, mixed_spans[0].start_ns).0, "Unknown");
    assert_eq!(outcomes(&a), [("held_not_user".to_string(), None)]);
    assert!(records(&a, "room_voice").is_empty(), "never invent a guest from mixed audio");
    assert!(!a.data.join("speakers.json").exists(), "no coded speaker written");

    // Continuous quick turn (4 s guest + 160 ms + 4 s Toby) where whole-line scores Unknown: halves catch Toby.
    let qt = quick_turn(base, 16);
    let (_t, mut a, mic) = rig(false);
    a.hooks.voice_identity = true;
    a.hooks.mic_voice.extend([OTHER, OTHER, HIS]);
    a.hooks.mic_embedding.push_back(unit_embedding());
    final_on(&mut a, &mic, ring(), &qt, 0.99);
    let v = records(&a, "mic_voice");
    assert_eq!((v[0]["voice"].as_str(), v[0]["reason"].as_str()), (Some("unknown"), Some("mixed")), "{v:?}");
    assert_eq!(half_voices(&a, 0), ["other", "his"]);
    assert_eq!(row(&a, qt[0].start_ns).0, "Unknown");
    assert!(records(&a, "room_voice").is_empty());

    // Control: both spans are the guest -> stays Unknown ("scored"), embedding kept and codable.
    let (_t, mut a, mic) = identified(base);
    a.hooks.mic_voice.extend([OTHER, OTHER]);
    a.hooks.mic_embedding.push_back(unit_embedding());
    let heard = judge(&mut a, &mic, &mixed_spans, None);
    assert_eq!((heard.voice, heard.reason), (Unknown, "scored"));
    assert!(heard.embedding.is_some() && heard.codable);

    // Guest span + unclear second span -> stays Unknown (never downgraded to Unverified), uncodable.
    let (_t, mut a, mic) = identified(base);
    a.hooks.mic_voice.extend([OTHER, UNCLEAR]);
    a.hooks.mic_embedding.push_back(unit_embedding());
    let heard = judge(&mut a, &mic, &mixed_spans, None);
    assert_eq!((heard.voice, heard.reason), (Unknown, "span_unclear"));
    assert!(heard.embedding.is_none() && !heard.codable);
}

/// Echo-kept spans take only their kept words' audio: padding stops at a word the echo guard left out, and overlapping
/// pads are merged, never taken twice.
#[test]
fn kept_ranges_never_reach_into_left_out_words() {
    use super::mic_voice::kept_ranges;
    let ms = 1_000_000u64;
    let kept = words_at(0, &[(2000, 2300), (2300, 2600), (2600, 2900), (2900, 3200)]);
    let left_out = words_at(0, &[(3220, 3600), (1900, 1980)]);
    assert_eq!(kept_ranges(&kept, &left_out, (0, 10_000 * ms)), [(1980 * ms, 3220 * ms)]);
    assert_eq!(kept_ranges(&kept, &[], (2000 * ms, 3200 * ms)), [(2000 * ms, 3200 * ms)], "within the judged stretch");
}

/// Owner then guest after a 1.35 s pause: his six seconds verify, the guest's span checked on its own audio is someone
/// else's, so the line is Unknown, with no embedding, no room score and never codable.
#[test]
fn his_words_then_a_guests_make_the_line_unknown() {
    let base = capture::host_now_ns() - 200 * S;
    let ms = |t: u64| base + t * 1_000_000;
    let (_t, mut a, mic) = identified(base);
    let line = joined(&[run(base, 0, 20), run(base, 7300, 15)]);
    a.hooks.mic_voice.extend([(Some(0.8), Some(0.1)), (Some(0.24), Some(0.1))]);
    a.hooks.mic_embedding.push_back(unit_embedding());
    let heard = judge(&mut a, &mic, &line, None);
    assert_eq!((heard.voice, heard.reason), (heimdall_voice::MicVoice::Unknown, "mixed"));
    assert!(heard.embedding.is_none() && !heard.codable && heard.scores.as_ref().is_some_and(|s| s.room.is_none()));
    assert_eq!(a.mic_voices.probe.spans.len(), 1, "his span is the judged stretch; only the guest's is checked again");
    let t = instants(base, &a.mic_voices.probe.spans[0]);
    assert_eq!((t[0], *t.last().unwrap()), (ms(7300), ms(11_750) - 62500), "the guest's own audio, outside the judged six seconds");
    let v = records(&a, "mic_voice");
    assert_eq!(v[0]["spans"].as_array().map(Vec::len), Some(2), "{}", v[0]);
    assert_eq!(v[0]["spans"][1]["voice"], "other");
}

#[test]
fn a_guest_then_his_words_make_the_line_unknown() {
    let base = capture::host_now_ns() - 200 * S;
    let ms = |t: u64| base + t * 1_000_000;
    let (_t, mut a, mic) = identified(base);
    let line = joined(&[run(base, 0, 15), run(base, 5800, 20)]);
    a.hooks.mic_voice.extend([(Some(0.8), Some(0.1)), (Some(0.24), Some(0.1))]);
    let heard = judge(&mut a, &mic, &line, None);
    assert_eq!((heard.voice, heard.reason), (heimdall_voice::MicVoice::Unknown, "mixed"));
    let t = instants(base, &a.mic_voices.probe.spans[0]);
    assert_eq!((t[0], *t.last().unwrap()), (ms(0), ms(4450) - 62500));
    assert_eq!(records(&a, "mic_voice")[0]["start_ns"].as_u64(), Some(ms(5800)), "his six seconds were the judged stretch");
}

#[test]
fn the_same_speaker_across_a_pause_stays_his() {
    let base = capture::host_now_ns() - 200 * S;
    let (_t, mut a, mic) = identified(base);
    let line = joined(&[run(base, 0, 20), run(base, 7300, 15)]);
    a.hooks.mic_voice.extend([(Some(0.8), Some(0.1)), (Some(0.78), Some(0.1))]);
    let heard = judge(&mut a, &mic, &line, None);
    assert_eq!((heard.voice, heard.reason), (heimdall_voice::MicVoice::Owner, "scored"));
    assert!(a.hooks.mic_voice.is_empty(), "each span checked once");
}

/// A span not clearly his (reliable, 0.47: between his threshold and another voice's) is not safe to grant and not
/// proof of anyone else: Unverified, no embedding, never codable, remembered (the final reads it without asking again).
#[test]
fn an_uncertain_span_leaves_the_line_unverified() {
    let base = capture::host_now_ns() - 200 * S;
    let (_t, mut a, mic) = identified(base);
    let line = joined(&[run(base, 0, 20), run(base, 7300, 15)]);
    a.hooks.mic_voice.extend([(Some(0.8), Some(0.1)), (Some(0.47), Some(0.1))]);
    a.hooks.mic_embedding.push_back(unit_embedding());
    let heard = judge(&mut a, &mic, &line, None);
    assert_eq!((heard.voice, heard.reason), (heimdall_voice::MicVoice::Unverified, "span_unclear"));
    assert!(heard.embedding.is_none() && !heard.codable);
    let asked = (a.mic_voices.probe.asked.len(), a.mic_voices.probe.spans.len());
    assert_eq!(judge(&mut a, &mic, &line, None).reason, "span_unclear");
    assert_eq!((a.mic_voices.probe.asked.len(), a.mic_voices.probe.spans.len()), asked, "remembered");
    assert_eq!(records(&a, "mic_voice")[0]["spans"][1]["voice"], "unclear");
}

fn span_voices(a: &Pipeline) -> Vec<String> {
    let v = records(a, "mic_voice");
    v.last().unwrap()["spans"].as_array().unwrap().iter().map(|s| s["voice"].as_str().unwrap().to_owned()).collect()
}

/// A 0.3 s "yeah" between two spans of his is too short to check, so it could be anyone's: on a line the microphone
/// holds whole it never inherits his verdict from the speech around it. Unverified (no authority, no wake), not called
/// someone else's; both long spans are still checked. The same for a short fragment after his speech.
#[test]
fn a_short_separated_fragment_never_inherits_his_verdict() {
    let base = capture::host_now_ns() - 200 * S;
    let (_t, mut a, mic) = identified(base);
    let line = joined(&[run(base, 0, 20), words_at(base, &[(7100, 7400)]), run(base, 8600, 11)]);
    a.hooks.mic_voice.extend([(Some(0.8), Some(0.1)), (Some(0.8), Some(0.1))]);
    a.hooks.mic_embedding.push_back(unit_embedding());
    let heard = judge(&mut a, &mic, &line, None);
    assert_eq!((heard.voice, heard.reason), (heimdall_voice::MicVoice::Unverified, "fragment"));
    assert!(heard.embedding.is_none() && !heard.codable);
    assert_eq!(a.mic_voices.probe.spans.len(), 1, "the unembeddable interjections are never checked");
    assert_eq!(span_voices(&a), ["his", "fragment", "his"]);
    a.note_verified("u");
    a.final_doubts_early_verdict("u", Some(&heard), false);
    assert!(!a.voice_verified("u"));
    // A 0.5 s span (at MIC_MIN_SAMPLES) is now checked independently: a guest voice there is caught.
    let (_t, mut a, mic) = identified(base);
    let checked_tail = joined(&[run(base, 0, 20), words_at(base, &[(7150, 7400), (7400, 7650)])]);
    a.hooks.mic_voice.extend([(Some(0.8), Some(0.1)), (Some(0.2), Some(0.1))]);
    assert_eq!(judge(&mut a, &mic, &checked_tail, None).reason, "span_unclear");
    assert_eq!(a.mic_voices.probe.spans.len(), 1);
    // Two 200 ms interjections cannot ride on the surrounding verified speech either.
    let pair = joined(&[run(base, 0, 20), words_at(base, &[(7100, 7300), (8500, 8700)]), run(base, 10000, 11)]);
    for line in [line, pair] {
        let (_t, mut a, mic) = rig(false);
        a.hooks.voice_identity = true;
        a.hooks.mic_voice.extend([(Some(0.8), Some(0.1)), (Some(0.8), Some(0.1))]);
        a.hooks.mic_embedding.push_back(unit_embedding());
        final_on(&mut a, &mic, Some(marked_ring(base, 30)), &line, 0.99);
        assert_eq!(records(&a, "mic_voice")[0]["voice"].as_str(), Some("unverified"));
        assert_eq!(outcomes(&a), [("held_not_user".to_string(), None)]);
        assert!(records(&a, "room_voice").is_empty() && records(&a, "agent_wake").is_empty());
    }
}

/// Short replies only ("Yes." ... "Okay." ... "Sure."): nothing is long enough to check on its own, and the whole-line
/// clip mixes whoever said them. Unverified. A single short reply with no pause in it is one span, judged as before.
#[test]
fn a_line_of_short_replies_only_is_unverified() {
    let base = capture::host_now_ns() - 200 * S;
    let (_t, mut a, mic) = identified(base);
    let line = words_at(base, &[(0, 350), (1500, 1900), (3100, 3450)]);
    a.hooks.mic_voice.push_back((Some(0.8), Some(0.1)));
    let heard = judge(&mut a, &mic, &line, None);
    assert_eq!((heard.voice, heard.reason), (heimdall_voice::MicVoice::Unverified, "fragment"));
    assert!(a.mic_voices.probe.spans.is_empty(), "too short to check");
    assert_eq!(span_voices(&a), ["fragment", "fragment", "fragment"]);
    let (_t, mut a, mic) = identified(base);
    // The marked ring ramps up from silence. A strong embedding on its
    // quiet prefix is insufficient, the same words at speech level pass.
    let quiet = words_at(base, &[(0, 300), (350, 600)]);
    a.hooks.mic_voice.push_back((Some(0.8), Some(0.1)));
    assert_eq!(judge(&mut a, &mic, &quiet, None).voice, heimdall_voice::MicVoice::Unverified);
    let send_it = words_at(base, &[(2000, 2300), (2350, 2600)]);
    a.hooks.mic_voice.push_back((Some(0.8), Some(0.1)));
    assert_eq!(judge(&mut a, &mic, &send_it, None).voice, heimdall_voice::MicVoice::Owner);
    assert!(records(&a, "mic_voice").last().unwrap().get("spans").is_none());
}

// ---- Toby, 14 Dec: a quick turn (160 ms) never inherits his verdict; his paired iPhone is judged the same way ----

const HIS: (Option<f32>, Option<f32>) = (Some(0.8), Some(0.1));
const OTHER: (Option<f32>, Option<f32>) = (Some(0.24), Some(0.1));
const UNCLEAR: (Option<f32>, Option<f32>) = (Some(0.47), Some(0.1));

/// His paired iPhone's live microphone on `a`, holding 30 s of marked audio from `base`.
fn phone_on(a: &mut Pipeline, base: u64) -> String {
    let phone = capture::SourceInfo::new(
        capture::SourceKind::Phone { kind: "iphone".into(), name: "iPhone Microphone".into(), capture: "room".into(), voice_processing: false },
        capture::NativeFormat { sample_rate: 16_000, channels: 1 }, 7);
    let id = phone.id.0.clone();
    a.source(phone);
    a.audio.insert(id.clone(), marked_ring(base, 30));
    id
}
/// `f` on each microphone his print judges, each in a fresh identified rig: the Mac's primary one, then his iPhone's.
fn on_each_source(base: u64, mut f: impl FnMut(&mut Pipeline, &str, &str)) {
    for kind in ["mac", "phone"] {
        let (_t, mut a, mic) = identified(base);
        let source = if kind == "phone" { phone_on(&mut a, base) } else { mic };
        assert!(kind == "phone" || a.primary_mic(&source), "the rig's microphone is the primary one");
        assert!(kind == "mac" || (a.phone_source(&source) && !a.primary_mic(&source)), "the phone is its own microphone");
        f(&mut a, &source, kind);
    }
}
/// Two voices with a quick turn: the first speaker's 16 words (4 s, to 4.75 s), 160 ms, then the second's `n` words.
fn quick_turn(base: u64, n: u64) -> Vec<Word> {
    joined(&[run(base, 0, 16), run(base, 4750 + 160, n)])
}
/// Each half's voice in the line's last record, for its span `i`.
fn half_voices(a: &Pipeline, i: usize) -> Vec<String> {
    let v = records(a, "mic_voice");
    v.last().unwrap()["spans"][i]["halves"].as_array().map_or(vec![], |h| h.iter().map(|h| h["voice"].as_str().unwrap().to_owned()).collect())
}

/// The halves of a continuous span: split by word time, each with `PART_NS` (3 s) of speech or none at all, judged at
/// the span's edges (six seconds at most each) and never on a shared instant.
#[test]
fn span_halves_split_by_word_time_and_sit_at_the_edges() {
    use super::mic_voice::span_halves;
    let base = 1_000 * S;
    let ms = |t: u64| base + t * 1_000_000;
    // 5.75 s of speech: too little for two 3 s halves. 6 s: two of 3 s.
    assert!(span_halves(&run(base, 0, 23)).is_none());
    let [(head, h), (tail, t)] = span_halves(&run(base, 0, 24)).unwrap();
    assert_eq!((head.len(), tail.len()), (12, 12));
    assert_eq!((h, t), ((ms(0), ms(3550)), (ms(3600), ms(7150))));
    // The quick turn: the halves are the two voices' own audio.
    let [(head, h), (tail, t)] = span_halves(&quick_turn(base, 16)).unwrap();
    assert_eq!((head.len(), tail.len()), (16, 16));
    assert_eq!((h, t), ((ms(0), ms(4750)), (ms(4910), ms(9660))));
    // 13.45 s without a pause: the first six seconds and the last six, the middle left to the whole-line check.
    let [(_, h), (_, t)] = span_halves(&run(base, 0, 45)).unwrap();
    assert_eq!((h, t), ((ms(0), ms(6000)), (ms(7450), ms(13_450))));
    // One long word leaves the other half short: no halves.
    assert!(span_halves(&words_at(base, &[(0, 5000), (5100, 6200)])).is_none());
    assert!(span_halves(&[]).is_none());
}

/// A quick turn (160 ms, no pause of `SPAN_GAP_NS`) between his voice and another's, on the Mac's primary microphone
/// and on his iPhone alike: the head and the tail are checked on their own audio, so the other voice never inherits
/// his verdict, whichever comes first and wherever the turn falls. Someone else's half makes it Unknown (`mixed`: no
/// embedding, no room score, never codable); a half not clearly his leaves it Unverified (`span_unclear`).
#[test]
fn a_quick_turn_between_two_voices_never_inherits_his_verdict() {
    use heimdall_voice::MicVoice::{Unknown, Unverified};
    let base = capture::host_now_ns() - 200 * S;
    let ms = |t: u64| base + t * 1_000_000;
    let line = quick_turn(base, 16);
    assert_eq!(super::mic_voice::speech_spans(&line).len(), 1, "one span: the turn is no pause");
    on_each_source(base, |a, src, kind| {
        // His, then another voice: the whole-line check calls it his; the tail is someone else's.
        a.hooks.mic_voice.extend([HIS, HIS, OTHER]);
        a.hooks.mic_embedding.push_back(unit_embedding());
        let heard = judge(a, src, &line, None);
        assert_eq!((heard.voice, heard.reason), (Unknown, "mixed"), "{kind}");
        assert!(heard.embedding.is_none() && !heard.codable && heard.scores.as_ref().is_some_and(|s| s.room.is_none()), "{kind}");
        assert_eq!(a.mic_voices.probe.spans.len(), 2, "{kind}: head and tail, nothing more");
        let head = instants(base, &a.mic_voices.probe.spans[0]);
        let tail = instants(base, &a.mic_voices.probe.spans[1]);
        assert_eq!((head[0], *head.last().unwrap()), (ms(0), ms(4750) - 62500), "{kind}: the first voice's own audio");
        assert_eq!((tail[0], *tail.last().unwrap()), (ms(4910), ms(9660) - 62500), "{kind}: the second voice's own audio");
        assert_eq!(half_voices(a, 0), ["his", "other"], "{kind}");
        assert!(a.hooks.mic_voice.is_empty(), "{kind}: one answer each");
    });
    // Another voice first, then his.
    on_each_source(base, |a, src, kind| {
        a.hooks.mic_voice.extend([HIS, OTHER, HIS]);
        assert_eq!(judge(a, src, &line, None).reason, "mixed", "{kind}");
        assert_eq!(half_voices(a, 0), ["other", "his"], "{kind}");
    });
    // The other half not clearly his: a doubt, no authority, never called someone else's.
    on_each_source(base, |a, src, kind| {
        a.hooks.mic_voice.extend([HIS, HIS, UNCLEAR]);
        let heard = judge(a, src, &line, None);
        assert_eq!((heard.voice, heard.reason), (Unverified, "span_unclear"), "{kind}");
        assert!(heard.embedding.is_none() && !heard.codable, "{kind}");
    });
    // The turn off the middle (his 5 s, 160 ms, another voice's 3 s): the tail holds his last second and the other
    // voice's three; judged as a whole, it is not his.
    let off = joined(&[run(base, 0, 20), run(base, 5950 + 160, 12)]);
    on_each_source(base, |a, src, kind| {
        a.hooks.mic_voice.extend([HIS, HIS, OTHER]);
        assert_eq!(judge(a, src, &off, None).reason, "mixed", "{kind}");
        let tail = instants(base, &a.mic_voices.probe.spans[1]);
        assert_eq!((tail[0], *tail.last().unwrap()), (ms(4800), ms(9660) - 62500), "{kind}");
    });
}

/// The controls: one voice the whole way through a long continuous line keeps his verdict on both microphones, both
/// halves checked once and the verdict remembered; past twelve seconds the halves are its first and last six, and a half
/// whose six seconds are the whole-line check's own takes its answer instead of being asked again.
#[test]
fn one_voice_through_a_long_continuous_line_stays_his() {
    use heimdall_voice::MicVoice::Owner;
    let base = capture::host_now_ns() - 200 * S;
    let ms = |t: u64| base + t * 1_000_000;
    on_each_source(base, |a, src, kind| {
        let line = quick_turn(base, 16);
        a.hooks.mic_voice.extend([HIS, HIS, HIS]);
        let heard = judge(a, src, &line, None);
        assert_eq!((heard.voice, heard.reason), (Owner, "scored"), "{kind}");
        assert_eq!(half_voices(a, 0), ["his", "his"], "{kind}");
        let asked = (a.mic_voices.probe.asked.len(), a.mic_voices.probe.spans.len());
        assert_eq!(judge(a, src, &line, None).voice, Owner, "{kind}");
        assert_eq!((a.mic_voices.probe.asked.len(), a.mic_voices.probe.spans.len()), asked, "{kind}: remembered");
        // 13.45 s with no pause: its most spoken six seconds are its first six, the head's own.
        let long = run(base, 15_000, 45);
        let n = a.mic_voices.probe.spans.len();
        a.hooks.mic_voice.extend([HIS, HIS]);
        assert_eq!(judge(a, src, &long, None).voice, Owner, "{kind}");
        assert_eq!(a.mic_voices.probe.spans.len(), n + 1, "{kind}: the head is the whole-line check's audio, not asked again");
        assert!(a.hooks.mic_voice.is_empty(), "{kind}");
        let tail = instants(base, &a.mic_voices.probe.spans[n]);
        assert_eq!((tail[0], *tail.last().unwrap()), (ms(22_450), ms(28_450) - 62500), "{kind}");
        let v = records(a, "mic_voice");
        let halves = v.last().unwrap()["spans"][0]["halves"].clone();
        assert_eq!((halves[0]["judged"].clone(), halves[0]["reused"].as_str()), (serde_json::json!([ms(15_000), ms(21_000)]), Some("line")), "{kind}");
        assert!(halves[1].get("reused").is_none(), "{kind}");
    });
}

/// The usual lines are judged exactly as before on both microphones: a 3 s line, a 5 s line with no pause, his voice
/// or a guest's, ask nothing past the whole-line check and keep its verdict (a guest's reliable line is Unknown, his is
/// his). A fresh install (no identified print) checks no span or half, not even on a quick turn.
#[test]
fn usual_lines_and_fresh_installs_ask_nothing_more() {
    use heimdall_voice::MicVoice::{Owner, Unknown};
    let base = capture::host_now_ns() - 200 * S;
    on_each_source(base, |a, src, kind| {
        for (line, score, voice) in [(run(base, 0, 12), HIS, Owner), (run(base, 5000, 20), HIS, Owner), (run(base, 12_000, 12), OTHER, Unknown), (run(base, 17_000, 20), OTHER, Unknown)] {
            a.hooks.mic_voice.push_back(score);
            let heard = judge(a, src, &line, None);
            assert_eq!((heard.voice, heard.reason), (voice, "scored"), "{kind}");
            assert!(a.mic_voices.probe.spans.is_empty() && a.hooks.mic_voice.is_empty(), "{kind}: no other check");
            assert!(records(a, "mic_voice").last().unwrap().get("spans").is_none(), "{kind}");
        }
    });
    on_each_source(base, |a, src, kind| {
        a.hooks.voice_identity = false;
        a.hooks.mic_voice.push_back(HIS);
        assert_eq!(judge(a, src, &quick_turn(base, 16), None).voice, Owner, "{kind}: the rule before any print");
        assert!(a.mic_voices.probe.spans.is_empty() && a.hooks.mic_voice.is_empty(), "{kind}");
    });
}

/// Halves share the six checks past the whole-line one with the spans, longest span first. A half that got no answer
/// leaves the line Unverified and is asked again.
#[test]
fn halves_share_the_six_extra_checks_and_ask_again_when_unanswered() {
    use heimdall_voice::MicVoice::{Owner, Unknown, Unverified};
    let base = capture::host_now_ns() - 200 * S;
    // The quick turn's 8 s, 1.35 s, then 2.5 s more: its two halves and the short span, three checks.
    let line = joined(&[quick_turn(base, 16), run(base, 9660 + 1350, 10)]);
    on_each_source(base, |a, src, kind| {
        a.hooks.mic_voice.extend([HIS, HIS, HIS, OTHER]);
        assert_eq!(judge(a, src, &line, None).voice, Unknown, "{kind}");
        assert_eq!(a.mic_voices.probe.spans.len(), 3, "{kind}");
        assert_eq!(span_voices(a), ["his", "other"], "{kind}");
    });
    // 8 s and, after 1.35 s, 7 s (the whole-line check's six seconds): both halved now (with three, the other had no
    // room and was never his), four checks; a guest's last half makes it Unknown.
    let two_long = joined(&[quick_turn(base, 16), run(base, 9660 + 1350, 28)]);
    on_each_source(base, |a, src, kind| {
        a.hooks.mic_voice.extend([HIS; 5]);
        let heard = judge(a, src, &two_long, None);
        assert_eq!(heard.voice, Owner, "{kind}: {}", records(a, "mic_voice")[0]);
        assert_eq!(a.mic_voices.probe.spans.len(), 4, "{kind}");
        let v = records(a, "mic_voice");
        assert_eq!((v[0]["spans"][0]["halves"].as_array().map(Vec::len), v[0]["spans"][1]["halves"].as_array().map(Vec::len)), (Some(2), Some(2)), "{}", v[0]);
        assert!(v[0]["spans"].as_array().unwrap().iter().all(|s| s.get("split").is_none()), "{}", v[0]);
    });
    on_each_source(base, |a, src, kind| {
        a.hooks.mic_voice.extend([HIS, HIS, HIS, HIS, OTHER]);
        assert_eq!(judge(a, src, &two_long, None).voice, Unknown, "{kind}");
        assert_eq!(half_voices(a, 1), ["his", "other"], "{kind}");
    });
    // The tail unanswered (no encoder in this rig): no authority, not remembered, and why in its record. The line's
    // next check takes the whole-line check's and the head's answers and asks only the tail.
    on_each_source(base, |a, src, kind| {
        let turn = quick_turn(base, 16);
        a.hooks.mic_voice.extend([HIS, HIS]);
        let heard = judge(a, src, &turn, None);
        assert_eq!((heard.voice, heard.reason), (Unverified, "span_unchecked"), "{kind}");
        assert_eq!(records(a, "mic_voice").last().unwrap()["spans"][0]["halves"][1]["unanswered"].as_str(), Some("unavailable"), "{kind}");
        let (asked, spans) = (a.mic_voices.probe.asked.len(), a.mic_voices.probe.spans.len());
        a.hooks.mic_voice.push_back(OTHER);
        assert_eq!(judge(a, src, &turn, None).reason, "mixed", "{kind}: the tail asked again");
        assert_eq!((a.mic_voices.probe.asked.len(), a.mic_voices.probe.spans.len()), (asked, spans + 1), "{kind}: nothing else");
        let v = records(a, "mic_voice");
        let last = v.last().unwrap();
        assert_eq!((last["reused"].as_str(), last["spans"][0]["halves"][0]["reused"].as_str()), (Some("kept"), Some("kept")), "{last}");
        assert!(a.mic_voices.answers.is_empty(), "{kind}: settled, nothing kept");
    });
}

/// Over the echo, a quick turn's halves take only the kept words' audio: the echo word the guard left out between them
/// is in neither, nor in the whole-line clip.
#[test]
fn echo_kept_halves_take_kept_audio_only() {
    let base = capture::host_now_ns() - 200 * S;
    let ms = |t: u64| base + t * 1_000_000;
    let all = run(base, 0, 33);
    let echo = echo_guard::Verdict { echo: (0..all.len()).map(|i| i == 16).collect(), reference: String::new() };
    on_each_source(base, |a, src, kind| {
        a.hooks.mic_voice.extend([HIS, HIS, OTHER]);
        assert_eq!(judge(a, src, &all, Some(&echo)).reason, "mixed", "{kind}");
        let left_out = |t: &u64| (ms(4800)..ms(5050)).contains(t);
        assert!(!instants(base, a.mic_voices.probe.asked[0].0.as_deref().unwrap()).iter().any(left_out), "{kind}");
        assert_eq!(a.mic_voices.probe.spans.len(), 2, "{kind}");
        for clip in &a.mic_voices.probe.spans {
            let t = instants(base, clip);
            assert!(!t.iter().any(left_out) && t.windows(2).all(|w| w[1] > w[0]), "{kind}: kept audio only, no instant twice");
        }
    });
}

/// End to end on his Mac microphone: the quick turn's final is held as not his, labelled Unknown, wakes nothing and
/// names no room guest.
#[test]
fn a_quick_turn_final_is_held_and_names_no_room_guest() {
    let base = capture::host_now_ns() - 200 * S;
    let line = quick_turn(base, 16);
    let (_t, mut a, mic) = rig(false);
    a.hooks.voice_identity = true;
    a.hooks.mic_voice.extend([HIS, HIS, OTHER]);
    a.hooks.mic_embedding.push_back(unit_embedding());
    final_on(&mut a, &mic, Some(marked_ring(base, 30)), &line, 0.99);
    let v = records(&a, "mic_voice");
    assert_eq!((v.len(), v[0]["reason"].as_str()), (1, Some("mixed")), "{v:?}");
    assert_eq!(row(&a, line[0].start_ns).0, "Unknown");
    assert_eq!(outcomes(&a), [("held_not_user".to_string(), None)]);
    assert!(records(&a, "room_voice").is_empty() && records(&a, "agent_wake").is_empty());
}

/// Many pauses: five spans of 1.75 s, 1.25 s apart. Only the three longest are checked; the other two are never his
/// (`span_over`, remembered). A guest among the three checked is still a confirmed other voice: Unknown.
#[test]
fn many_pauses_check_six_spans_and_never_grant_the_rest() {
    let base = capture::host_now_ns() - 200 * S;
    // Eight spans of 1.75 s, 1.25 s apart (25 s): six checked, two past the cap.
    let line = joined(&(0..8).map(|i| run(base, i * 3300, 7)).collect::<Vec<_>>());
    assert_eq!(super::mic_voice::speech_spans(&line).len(), 8);
    let (_t, mut a, mic) = identified(base);
    a.hooks.mic_voice.extend([HIS; 7]);
    let heard = judge(&mut a, &mic, &line, None);
    assert_eq!((heard.voice, heard.reason), (heimdall_voice::MicVoice::Unverified, "span_over"));
    assert_eq!(a.mic_voices.probe.spans.len(), super::mic_voice::SPANS_MAX);
    assert_eq!(span_voices(&a), ["his", "his", "his", "his", "his", "his", "over", "over"]);
    let asked = (a.mic_voices.probe.asked.len(), a.mic_voices.probe.spans.len());
    assert_eq!(judge(&mut a, &mic, &line, None).reason, "span_over");
    assert_eq!((a.mic_voices.probe.asked.len(), a.mic_voices.probe.spans.len()), asked, "remembered");
    let (_t, mut a, mic) = identified(base);
    a.hooks.mic_voice.extend([HIS, HIS, HIS, OTHER, HIS, HIS, HIS]);
    assert_eq!(judge(&mut a, &mic, &line, None).voice, heimdall_voice::MicVoice::Unknown);
    // One span check unanswered: Unverified, not remembered; the next check asks only it.
    let (_t, mut a, mic) = identified(base);
    a.hooks.mic_voice.extend([HIS; 6]);
    assert_eq!(judge(&mut a, &mic, &line, None).reason, "span_unchecked");
    a.hooks.mic_voice.push_back(HIS);
    assert_eq!(judge(&mut a, &mic, &line, None).reason, "span_over", "asked again");
    assert!(a.hooks.mic_voice.is_empty());
}

/// The cache: the same first word, last word end, word count and judged six seconds, but a word inside moved (a
/// fragment that was part of his span is now part of a guest's), or the echo guard kept other words: judged again.
#[test]
fn a_verdict_is_never_reused_when_the_lines_interior_or_echo_mask_moved() {
    let base = capture::host_now_ns() - 200 * S;
    let (_t, mut a, mic) = identified(base);
    let before = joined(&[run(base, 0, 20), words_at(base, &[(6100, 6350)]), run(base, 7300, 14)]);
    let after = joined(&[run(base, 0, 20), words_at(base, &[(7000, 7250)]), run(base, 7300, 14)]);
    assert_eq!((before.len(), before.last().unwrap().end_ns), (after.len(), after.last().unwrap().end_ns));
    a.hooks.mic_voice.extend([(Some(0.8), Some(0.1)), (Some(0.8), Some(0.1))]);
    assert_eq!(judge(&mut a, &mic, &before, None).voice, heimdall_voice::MicVoice::Owner);
    let asked = a.mic_voices.probe.asked.len();
    a.hooks.mic_voice.extend([(Some(0.8), Some(0.1)), (Some(0.24), Some(0.1))]);
    assert_eq!(judge(&mut a, &mic, &after, None).reason, "mixed", "the moved word: judged again");
    assert_eq!(a.mic_voices.probe.asked.len(), asked + 1);
    // The same words, the echo guard now leaving out the last three: judged again on what it kept.
    let echo = echo_guard::Verdict { echo: (0..before.len()).map(|i| i + 3 >= before.len()).collect(), reference: String::new() };
    a.hooks.mic_voice.extend([(Some(0.8), Some(0.1)), (Some(0.8), Some(0.1))]);
    judge(&mut a, &mic, &before, Some(&echo));
    assert_eq!(a.mic_voices.probe.asked.len(), asked + 2, "another echo mask: judged again");
    judge(&mut a, &mic, &before, None);
    assert_eq!(a.mic_voices.probe.asked.len(), asked + 2, "the first line, unchanged: its verdict is reused");
}

/// An early send judged his words alone; the final, grown by a guest's span, is judged again (its judged stretch is the
/// same six seconds, so before the fix the cached verdict was his). A span the encoder did not answer leaves the line
/// unverified and not cached: the next check asks again.
#[test]
fn an_early_verdict_never_carries_to_the_grown_mixed_line() {
    let base = capture::host_now_ns() - 200 * S;
    let (_t, mut a, mic) = identified(base);
    // His 6.25 s and the guest's after a 1.05 s pause: both judged on the same six seconds, 0-6 s.
    let his = run(base, 0, 21);
    let line = joined(&[his.clone(), run(base, 7300, 15)]);
    a.hooks.mic_voice.push_back((Some(0.8), Some(0.1)));
    assert_eq!(judge(&mut a, &mic, &his, None).voice, heimdall_voice::MicVoice::Owner, "the early send: his words only");
    a.hooks.mic_voice.extend([(Some(0.8), Some(0.1)), (Some(0.24), Some(0.1))]);
    assert_eq!(judge(&mut a, &mic, &line, None).reason, "mixed");
    let asked = a.mic_voices.probe.asked.len();
    assert_eq!(judge(&mut a, &mic, &line, None).reason, "mixed", "the final reads the same verdict");
    assert_eq!(a.mic_voices.probe.asked.len(), asked, "cached");
    // No answer for the guest's span: unverified, no authority, asked again next time (only it: the whole-line check's
    // answer is kept for the line's next check).
    let (_t, mut a, mic) = identified(base);
    a.hooks.mic_voice.push_back((Some(0.8), Some(0.1)));
    let heard = judge(&mut a, &mic, &line, None);
    assert_eq!((heard.voice, heard.reason), (heimdall_voice::MicVoice::Unverified, "span_unchecked"));
    let asked = a.mic_voices.probe.asked.len();
    a.hooks.mic_voice.push_back((Some(0.24), Some(0.1)));
    assert_eq!(judge(&mut a, &mic, &line, None).reason, "mixed");
    assert_eq!(a.mic_voices.probe.asked.len(), asked, "the whole-line check is not asked again");
}

/// Over the echo, the kept words split at a 1.45 s pause; each span is checked on its kept words' own audio, never on
/// the echo words the guard left out, and a guest in the second span makes the line Unknown.
#[test]
fn echo_kept_spans_are_checked_on_kept_audio_only() {
    let base = capture::host_now_ns() - 200 * S;
    let ms = |t: u64| base + t * 1_000_000;
    let (_t, mut a, mic) = identified(base);
    let all = words_at(base, &[(2000, 2300), (2300, 2600), (2600, 2900), (2900, 3200), (3220, 3600), (4560, 4630), (4650, 4950), (4950, 5250), (5250, 5550), (5550, 5850), (5850, 6150), (6150, 6450)]);
    let echo = echo_guard::Verdict { echo: vec![false, false, false, false, true, true, false, false, false, false, false, false], reference: String::new() };
    a.hooks.mic_voice.extend([(Some(0.8), Some(0.1)), (Some(0.8), Some(0.1)), (Some(0.24), Some(0.1))]);
    let heard = judge(&mut a, &mic, &all, Some(&echo));
    assert_eq!(heard.reason, "mixed");
    let left_out = |t: &u64| (ms(3220)..ms(3600)).contains(t) || (ms(4560)..ms(4630)).contains(t);
    let main = instants(base, a.mic_voices.probe.asked[0].0.as_deref().unwrap());
    assert!(!main.iter().any(left_out), "the judged stretch holds none of the echo");
    assert!(main.windows(2).all(|w| w[1] > w[0]), "no instant twice");
    assert_eq!(a.mic_voices.probe.spans.len(), 2);
    for clip in &a.mic_voices.probe.spans {
        let t = instants(base, clip);
        assert!(!t.iter().any(left_out), "a span's audio holds none of the echo");
    }
    let second = instants(base, &a.mic_voices.probe.spans[1]);
    assert_eq!((second[0], *second.last().unwrap()), (ms(4650), ms(6450) - 62500));
}

/// End to end: the mixed final is held as not his, labelled Unknown, and no room guest is coded or named from it even
/// though the judged stretch had an embedding. Before his print is identified (a fresh install) nothing changes.
#[test]
fn a_mixed_final_is_held_and_names_no_room_guest() {
    let base = capture::host_now_ns() - 200 * S;
    let line = joined(&[run(base, 0, 20), run(base, 7300, 15)]);
    let ring = || Some(AudioRing { start: base, samples: vec![0.02; (30 * S / 62500) as usize].into() });
    let (_t, mut a, mic) = rig(false);
    a.hooks.voice_identity = true;
    a.hooks.mic_voice.extend([(Some(0.8), Some(0.1)), (Some(0.24), Some(0.1))]);
    a.hooks.mic_embedding.push_back(unit_embedding());
    final_on(&mut a, &mic, ring(), &line, 0.99);
    let v = records(&a, "mic_voice");
    assert_eq!((v.len(), v[0]["reason"].as_str()), (1, Some("mixed")), "{v:?}");
    assert_eq!(row(&a, line[0].start_ns).0, "Unknown");
    assert_eq!(outcomes(&a), [("held_not_user".to_string(), None)]);
    assert!(records(&a, "room_voice").is_empty(), "no guest from mixed audio");
    assert!(records(&a, "agent_wake").is_empty());
    // A fresh install: no identified print, the old whole-line rule, no span checks.
    let (_t, mut a, mic) = rig(false);
    a.hooks.mic_voice.push_back((Some(0.8), Some(0.1)));
    final_on(&mut a, &mic, ring(), &line, 0.99);
    assert_eq!(records(&a, "mic_voice")[0]["voice"].as_str(), Some("toby"));
    assert!(a.mic_voices.probe.spans.is_empty());
}

// ---- Review 14 Dec: span checks are the encoder's optional parts; a whole-line check never waits behind them ----

/// A model-free encoder behind the real queues and thread (heimdall_voice.rs `Encoder::serve`): each request's clip is
/// logged as it starts, then answered by `answer`, which may hold the encoder.
struct Fake<F> {
    answer: F,
    started: crossbeam_channel::Sender<Vec<f32>>,
}
impl<F: FnMut(&[f32]) -> anyhow::Result<speakers::embedding::Embedding>> heimdall_voice::Embedder for Fake<F> {
    fn embed(&mut self, audio: &[f32]) -> anyhow::Result<speakers::embedding::Embedding> {
        let _ = self.started.send(audio.to_vec());
        (self.answer)(audio)
    }
    fn warm(&mut self) {}
    fn up(&self) -> bool {
        true
    }
    fn rest(&mut self) {}
}
/// The real encoder around `answer`, and the log of the clips it started, in order.
fn fake_encoder(answer: impl FnMut(&[f32]) -> anyhow::Result<speakers::embedding::Embedding> + Send + 'static) -> (std::sync::Arc<heimdall_voice::Encoder>, crossbeam_channel::Receiver<Vec<f32>>) {
    let (started, log) = crossbeam_channel::unbounded();
    (std::sync::Arc::new(heimdall_voice::Encoder::serve(move || Some(Fake { answer, started }))), log)
}
/// A clip every sample of which is `tag`, long enough to check.
fn tagged(tag: f32) -> Vec<f32> {
    vec![tag; heimdall_voice::MIC_MIN_SAMPLES]
}
/// A voice unlike `unit_embedding` (cosine 0).
fn other_embedding() -> speakers::embedding::Embedding {
    let mut v = vec![0.; speakers::embedding::DIMENSION];
    v[5] = 1.;
    speakers::embedding::Embedding::new(v).unwrap()
}

/// Two microphones at once on the real encoder queues: the Mac line's and the phone line's span checks fill the
/// parts' own queue (one more is refused at once: busy, no check, never queued), and every whole-line check still finds
/// its place. Once the encoder is free: the barge-in window first, the whole-line checks, the parts, enrolment last and
/// still answered.
#[test]
fn whole_line_checks_never_wait_behind_span_checks() {
    use std::time::{Duration, Instant};
    let (open, held) = crossbeam_channel::bounded::<()>(0);
    let (enc, started) = fake_encoder(move |c| {
        if c[0] == 1. {
            let _ = held.recv();
        }
        Ok(unit_embedding())
    });
    let wait = Duration::from_secs(5);
    let later = Instant::now() + Duration::from_secs(60);
    // The Mac line's whole-line check holds the encoder.
    let mac = enc.identify(tagged(1.)).unwrap();
    assert_eq!(started.recv_timeout(wait).unwrap()[0], 1.);
    let parts: Vec<_> = (0..heimdall_voice::PARTS).map(|i| enc.identify_part(tagged(10. + i as f32), later).expect("room for two lines' parts")).collect();
    assert!(enc.identify_part(tagged(99.), later).is_none(), "busy: refused at once");
    // The phone's whole-line check and the next lines' are never crowded out by parts.
    let lines: Vec<_> = (0..4).map(|i| enc.identify(tagged(2. + i as f32)).expect("a whole-line check never waits for room behind parts")).collect();
    let (done, barged) = crossbeam_channel::bounded(1);
    assert!(enc.check(tagged(0.5), Box::new(move |r| { let _ = done.send(r.is_ok()); })));
    let enrol = {
        let enc = enc.clone();
        std::thread::spawn(move || enc.embed_blocking(&tagged(7.)).is_ok())
    };
    std::thread::sleep(Duration::from_millis(100));
    open.send(()).unwrap();
    let order: Vec<f32> = (0..1 + 4 + heimdall_voice::PARTS + 1).map(|_| started.recv_timeout(wait).unwrap()[0]).collect();
    let mut expected = vec![0.5, 2., 3., 4., 5.];
    expected.extend((0..heimdall_voice::PARTS).map(|i| 10. + i as f32));
    expected.push(7.);
    assert_eq!(order, expected);
    assert!(mac.recv_timeout(wait).unwrap().is_ok() && barged.recv_timeout(wait).unwrap());
    assert!(lines.iter().all(|l| l.recv_timeout(wait).is_ok_and(|r| r.is_ok())));
    assert!(parts.iter().all(|p| p.answer_by(Instant::now() + wait).is_some()));
    assert!(enrol.join().unwrap(), "enrolment is still answered");
}

/// A part never starts once it is overdue or its asker gave it up, and its asker hears so at once; nor does one that
/// could not be answered by its deadline, going by how long the last check took.
#[test]
fn an_overdue_or_given_up_span_check_is_never_started() {
    use std::time::{Duration, Instant};
    let (open, held) = crossbeam_channel::bounded::<()>(0);
    let (enc, started) = fake_encoder(move |c| {
        if c[0] == 1. {
            let _ = held.recv();
        }
        Ok(unit_embedding())
    });
    let wait = Duration::from_secs(5);
    let later = Instant::now() + Duration::from_secs(60);
    let busy = enc.identify(tagged(1.)).unwrap();
    assert_eq!(started.recv_timeout(wait).unwrap()[0], 1.);
    let overdue = enc.identify_part(tagged(10.), Instant::now() + Duration::from_millis(50)).unwrap();
    let given_up = enc.identify_part(tagged(11.), later).unwrap();
    let kept = enc.identify_part(tagged(12.), later).unwrap();
    drop(given_up);
    std::thread::sleep(Duration::from_millis(150));
    open.send(()).unwrap();
    assert!(busy.recv_timeout(wait).unwrap().is_ok());
    assert!(kept.answer_by(Instant::now() + wait).is_some(), "a part still wanted in time is answered");
    let asked = Instant::now();
    assert!(overdue.answer_by(asked + wait).is_none());
    assert!(asked.elapsed() < Duration::from_secs(1), "known at once, not at its deadline");
    assert_eq!(started.try_iter().map(|c| c[0]).collect::<Vec<_>>(), [12.], "neither ever started");
    // The last check took 150 ms: a part with 30 ms left is not started.
    let slow = enc.identify(tagged(1.)).unwrap();
    assert_eq!(started.recv_timeout(wait).unwrap()[0], 1.);
    std::thread::sleep(Duration::from_millis(150));
    open.send(()).unwrap();
    assert!(slow.recv_timeout(wait).unwrap().is_ok());
    let tight = enc.identify_part(tagged(13.), Instant::now() + Duration::from_millis(30)).unwrap();
    assert!(tight.answer_by(Instant::now() + wait).is_none());
    assert!(started.try_recv().is_err(), "never started");
}

/// The live path (`span_scores` on the real encoder queues), with the real print. Answered in time, the guest's span
/// checked on its own audio makes the line Unknown. Held behind a busy encoder, the Mac's and the phone's lines wait out
/// their one wait (1.4 s with their parts), go unverified (not remembered) and say why (`timeout`); their span checks
/// never run afterwards and never took the phone's next whole-line check's place. With the parts' queue full, a line is
/// unverified at once (`busy`), and its next check asks the part again, its whole-line answer kept.
#[test]
fn span_checks_on_the_encoder_expire_and_never_crowd_out_a_whole_line_check() {
    use heimdall_voice::MicVoice::Unverified;
    use std::time::{Duration, Instant};
    let base = capture::host_now_ns() - 200 * S;
    let (_t, mut a, mic) = identified(base);
    let phone = phone_on(&mut a, base);
    a.heimdall_voice.user.enrol(unit_embedding(), 1);
    let (open, held) = crossbeam_channel::bounded::<()>(0);
    // The marked audio says whose it is: his before 7 s, a guest's after. A negative clip holds the encoder.
    let (enc, started) = fake_encoder(move |c| {
        if c[0] < 0. {
            let _ = held.recv();
            return Ok(unit_embedding());
        }
        Ok(if instants(base, &c[..1])[0] < base + 7 * S { unit_embedding() } else { other_embedding() })
    });
    a.heimdall_voice.encoder = Some(enc.clone());
    let wait = Duration::from_secs(5);
    let line = joined(&[run(base, 0, 20), run(base, 7300, 15)]);
    a.hooks.mic_voice.push_back(HIS);
    assert_eq!(judge(&mut a, &mic, &line, None).reason, "mixed");
    let guest = started.recv_timeout(wait).unwrap();
    assert_eq!(instants(base, &guest)[0], base + 7300 * 1_000_000, "the guest's own audio, on the encoder");
    // A busy encoder: both microphones' lines wait out their one wait.
    let busy = enc.identify(tagged(-1.)).unwrap();
    assert_eq!(started.recv_timeout(wait).unwrap()[0], -1.);
    let later = joined(&[run(base, 12_000, 20), run(base, 19_300, 15)]);
    for (src, words) in [(&mic, &later), (&phone, &line)] {
        a.hooks.mic_voice.push_back(HIS);
        let asked = Instant::now();
        let heard = judge(&mut a, src, words, None);
        assert_eq!((heard.voice, heard.reason), (Unverified, "span_unchecked"), "{src}");
        assert!(asked.elapsed() < Duration::from_secs(2), "{src}: the line's one wait, no more");
        let v = records(&a, "mic_voice").last().unwrap().to_string();
        assert!(v.contains(r#""unanswered":"timeout""#), "{src}: {v}");
    }
    let phone_next = enc.identify(tagged(0.25)).expect("a whole-line check is never crowded out by span checks");
    open.send(()).unwrap();
    assert!(busy.recv_timeout(wait).unwrap().is_ok() && phone_next.recv_timeout(wait).unwrap().is_ok());
    // A fresh part behind the overdue ones is answered only after they were dropped unstarted.
    let fresh = enc.identify_part(tagged(0.3), Instant::now() + wait).unwrap();
    assert!(fresh.answer_by(Instant::now() + wait).is_some());
    assert_eq!(started.try_iter().map(|c| c[0]).collect::<Vec<_>>(), [0.25, 0.3], "the overdue span checks never ran");
    // The parts' queue full behind a busy encoder: refused at once, unverified, asked again once there is room.
    let busy = enc.identify(tagged(-1.)).unwrap();
    assert_eq!(started.recv_timeout(wait).unwrap()[0], -1.);
    let fillers: Vec<_> = (0..heimdall_voice::PARTS).map(|_| enc.identify_part(tagged(0.3), Instant::now() + Duration::from_secs(60)).unwrap()).collect();
    let third = joined(&[run(base, 0, 20), run(base, 7300, 14)]);
    a.hooks.mic_voice.push_back(HIS);
    let asked = Instant::now();
    assert_eq!(judge(&mut a, &mic, &third, None).reason, "span_unchecked");
    assert!(asked.elapsed() < Duration::from_millis(500), "busy: no wait");
    let v = records(&a, "mic_voice").last().unwrap().to_string();
    assert!(v.contains(r#""unanswered":"busy""#), "{v}");
    open.send(()).unwrap();
    assert!(busy.recv_timeout(wait).unwrap().is_ok());
    assert!(fillers.iter().all(|f| f.answer_by(Instant::now() + wait).is_some()));
    a.hooks.mic_voice.push_back(HIS);
    assert_eq!(judge(&mut a, &mic, &third, None).reason, "mixed", "not remembered: asked again");
    assert_eq!(a.hooks.mic_voice.len(), 1, "its whole-line answer was kept");
}

// ---- His verified voice revokes the indexing sleep (embeddings.rs `revoke_indexing_sleep`) ----

/// His verified line on either microphone revokes the indexing sleep on the live pipeline, in the rig's own temporary
/// data folder, even when the decider does not wake; once per line (its check and its verified mark). A replay never
/// does, and nothing is granted. Another voice's line revokes too (below), with no authority.
#[test]
fn his_verified_voice_revokes_the_indexing_sleep_on_both_microphones() {
    let base = capture::host_now_ns() - 200 * S;
    let line = run(base, 0, 12);
    on_each_source(base, |a, src, kind| {
        a.mic_voices.probe.live = true;
        a.hooks.mic_voice.push_back(HIS);
        final_on(a, src, Some(marked_ring(base, 30)), &line, 0.0);
        assert_eq!(records(a, "mic_voice")[0]["voice"].as_str(), Some("toby"), "{kind}");
        assert!(records(a, "agent_wake").is_empty(), "{kind}: the decider did not wake");
        assert_eq!(a.mic_voices.probe.revoked, vec![a.data.clone(); expected_revocations(1)], "{kind}");
        assert!(a.data.starts_with(std::env::temp_dir()), "{kind}: never a live profile");
    });
    on_each_source(base, |a, src, kind| {
        a.mic_voices.probe.live = true;
        a.hooks.mic_voice.push_back(OTHER);
        final_on(a, src, Some(marked_ring(base, 30)), &line, 0.0);
        assert_eq!(records(a, "mic_voice")[0]["voice"].as_str(), Some("unknown"), "{kind}");
        assert_eq!(a.mic_voices.probe.revoked, vec![a.data.clone(); expected_revocations(1)], "{kind}: another voice is someone up at the Mac");
    });
    on_each_source(base, |a, src, kind| {
        a.hooks.mic_voice.push_back(HIS);
        final_on(a, src, Some(marked_ring(base, 30)), &line, 0.0);
        assert_eq!(records(a, "mic_voice")[0]["voice"].as_str(), Some("toby"), "{kind}");
        assert!(a.mic_voices.probe.revoked.is_empty(), "{kind}: a replay");
    });
    let (_t, mut a, _) = rig(false);
    a.mic_voices.probe.live = true;
    a.note_verified("line-1");
    a.note_verified("line-1");
    assert_eq!(a.mic_voices.probe.revoked.len(), expected_revocations(1), "an early send, then the final: once");
}

/// Independent review 14 Dec: Toby back at his Mac stops the indexing at once even when his print cannot vouch for him.
/// Every live line on either microphone revokes the sleep as soon as it is judged, whatever the verdict: no audio, too
/// little audio, a late answer, no answer, another voice. Each line once. The verdicts, holds and authority are exactly
/// as without the sleep: none of these lines is his, sends or wakes.
#[test]
fn any_live_speech_revokes_the_indexing_sleep_without_his_authority() {
    let base = capture::host_now_ns() - 200 * S;
    let line = |at: u64| words_at(base, &[(at, at + 600), (at + 700, at + 1500), (at + 1600, at + 2600)]);
    let ring = |from: u64| Some(AudioRing { start: base + from * S, samples: vec![0.02; (30 * S / 62500) as usize].into() });
    on_each_source(base, |a, src, kind| {
        a.mic_voices.probe.live = true;
        a.mic_voices.probe.audio_checked = true;
        let reasons = |a: &Pipeline| records(a, "mic_voice").iter().map(|r| r["reason"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        // No audio, then a 0.3 s line the ring holds whole (too short to check).
        final_on(a, src, None, &line(10_000), 0.99);
        assert_eq!(a.mic_voices.probe.revoked.len(), expected_revocations(1), "{kind}: no audio");
        final_on(a, src, ring(20), &words_at(base, &[(30_000, 30_300)]), 0.99);
        assert_eq!(a.mic_voices.probe.revoked.len(), expected_revocations(2), "{kind}: too short");
        // The answer comes after the final's wait (the encoder slow or busy): no verdict on record, revoked all the same.
        a.mic_voices.probe.late = 1;
        final_on(a, src, ring(40), &line(50_000), 0.99);
        assert_eq!(a.mic_voices.probe.revoked.len(), expected_revocations(3), "{kind}: late");
        // No answer at all (the encoder down).
        final_on(a, src, ring(60), &line(70_000), 0.99);
        assert_eq!(a.mic_voices.probe.revoked.len(), expected_revocations(4), "{kind}: no check");
        assert_eq!(reasons(a), ["no_audio", "too_short", "no_check"], "{kind}");
        assert!(a.mic_voices.probe.revoked.iter().all(|d| *d == a.data), "{kind}: only the rig's own folder");
        // Authority unchanged: every line held as not his, nothing woke.
        assert!(outcomes(a).iter().all(|(o, _)| o != "send"), "{kind}: {:?}", outcomes(a));
        assert!(records(a, "agent_wake").is_empty(), "{kind}");
        // The same line judged again (an early send's check, then its final) revokes once.
        let w = line(100_000);
        a.audio.insert(src.into(), ring(90).unwrap());
        a.hooks.mic_voice.push_back(OTHER);
        a.mic_voice(src, "line-u", w[0].start_ns, w[2].end_ns, &w, None);
        a.mic_voice(src, "line-u", w[0].start_ns, w[2].end_ns, &w, None);
        assert_eq!(a.mic_voices.probe.revoked.len(), expected_revocations(5), "{kind}: once per line");
    });
    // A print that has not identified anyone yet (a fresh install): its lines revoke too.
    let (_t, mut a, mic) = rig(false);
    a.hooks.use_print = true;
    a.mic_voices.probe.live = true;
    a.hooks.mic_voice.push_back(OTHER);
    final_on(&mut a, &mic, Some(marked_ring(base, 30)), &run(base, 0, 12), 0.0);
    assert_eq!(records(&a, "mic_voice")[0]["reason"].as_str(), Some("unidentified"));
    assert_eq!(a.mic_voices.probe.revoked, vec![a.data.clone(); expected_revocations(1)]);
}

/// What the Mac itself played is not someone up at the Mac: Heimdall's own voice on either microphone, an app's words
/// played through the speakers and heard back, and a voice unlike his while an app talks never revoke the sleep. His
/// verified line right after the app's does. Never in a replay.
#[test]
fn the_macs_own_playback_never_revokes_the_indexing_sleep() {
    let base = capture::host_now_ns() - 200 * S;
    let line = run(base, 0, 12);
    on_each_source(base, |a, src, kind| {
        a.mic_voices.probe.live = true;
        a.hooks.mic_voice.push_back((Some(0.2), Some(0.71)));
        final_on(a, src, Some(marked_ring(base, 30)), &line, 0.0);
        assert_eq!(records(a, "mic_voice")[0]["voice"].as_str(), Some("heimdall"), "{kind}");
        assert!(a.mic_voices.probe.revoked.is_empty(), "{kind}: Heimdall's own voice");
    });
    // A narrator from the browser heard back on the Mac's microphone: playback, no verdict from the voice check.
    let (_t, mut a, mic) = rig(false);
    a.mic_voices.probe.live = true;
    let app = browser(&mut a);
    app_says(&mut a, &app, NARRATOR, 10 * S);
    let heard: Vec<&str> = NARRATOR.split_whitespace().collect();
    turn(&mut a, &mic, 13 * S, &heard[10..34].join(" "), Detect::Final, 0, Some(0.92), S / 2, |_| {});
    assert_eq!(records(&a, "mic_playback").len(), 1);
    assert!(a.mic_voices.probe.revoked.is_empty(), "the app's own words");
    a.hooks.mic_voice.push_back((Some(0.83), Some(0.27)));
    turn(&mut a, &mic, 60 * S, "Heimdall, that wasn't me by the way, that was the YouTube thing.", Detect::Final, 0, Some(0.95), S / 2, |_| {});
    assert_eq!(mic_row(&a, 60 * S), "User");
    assert_eq!(a.mic_voices.probe.revoked, vec![a.data.clone(); expected_revocations(1)], "his line after it");
    // A quiet voice unlike his while an app talks (`app_audible`).
    let (_t, mut a, mic) = rig(false);
    a.mic_voices.probe.live = true;
    let app = browser(&mut a);
    app_says(&mut a, &app, "and the space shuttle will carry the crew to the station tonight", 10 * S);
    a.hooks.mic_voice.push_back((Some(0.2), Some(0.1)));
    turn(&mut a, &mic, 11 * S, "what your watch was", Detect::Final, 0, Some(0.9), S / 2, |a| {
        let ring = a.audio.get(&mic).unwrap().start;
        a.audio.insert(mic.clone(), AudioRing { start: ring, samples: vec![0.004; 20 * 16_000].into() });
    });
    assert_eq!(records(&a, "mic_voice")[0]["reason"], "app_audible");
    assert!(a.mic_voices.probe.revoked.is_empty(), "an app talking around a voice not his");
    // A replay of any line: never.
    on_each_source(base, |a, src, kind| {
        a.hooks.mic_voice.push_back(OTHER);
        final_on(a, src, Some(marked_ring(base, 30)), &line, 0.0);
        assert!(a.mic_voices.probe.revoked.is_empty(), "{kind}: a replay");
    });
}

// ---- Live 14 Dec 23:44-23:50: a long line's whole-line check, head and tail never fitted the final's 700 ms, and an
// early send's check and its final each asked them all again ----

/// The encoder as live: `ms` a clip. A clip from before `guest_from` (host clock) is his voice, from then on a guest's;
/// a negative clip stands for another whole-line check on the encoder.
fn timed_encoder(base: u64, ms: u64, guest_from: u64) -> (std::sync::Arc<heimdall_voice::Encoder>, crossbeam_channel::Receiver<Vec<f32>>) {
    fake_encoder(move |c| {
        std::thread::sleep(std::time::Duration::from_millis(ms));
        if c[0] < 0. {
            return Ok(unit_embedding());
        }
        Ok(if instants(base, &c[..1])[0] < guest_from { unit_embedding() } else { other_embedding() })
    })
}

/// 23:45:31 and 23:48:22.686, a final no other check of its line follows: the whole-line check took the encoder 255-400
/// ms and the head as long, and the tail, which the encoder's own estimate never started within 700 ms, now starts
/// within the parts' wait (1.4 s for the line in all), three 400 ms clips included. His line is verified; a guest's tail
/// makes it Unknown (no embedding, never codable). Each clip is encoded once and nothing is kept once it is settled.
#[test]
fn a_long_lines_final_gets_its_tail_checked_within_the_parts_wait() {
    use heimdall_voice::MicVoice::{Owner, Unknown};
    use std::time::{Duration, Instant};
    let base = capture::host_now_ns() - 200 * S;
    let line = quick_turn(base, 16);
    for (ms, guest_from, want, tail) in [(300, u64::MAX, Owner, "his"), (400, u64::MAX, Owner, "his"), (400, base + 4800 * 1_000_000, Unknown, "other")] {
        let (_t, mut a, mic) = identified(base);
        a.heimdall_voice.user.enrol(unit_embedding(), 1);
        let (enc, started) = timed_encoder(base, ms, guest_from);
        a.heimdall_voice.encoder = Some(enc.clone());
        // The whole-line check's own clip on the encoder, as live (this rig's whole-line answer is a hook).
        let whole = enc.identify(tagged(-1.)).unwrap();
        a.hooks.mic_voice.push_back(HIS);
        let asked = Instant::now();
        let heard = judge(&mut a, &mic, &line, None);
        let took = asked.elapsed();
        assert_eq!(heard.voice, want, "{tail}: {}", records(&a, "mic_voice")[0]);
        assert_eq!(half_voices(&a, 0), ["his", tail]);
        assert!(took < Duration::from_millis(1500), "{ms} ms a clip: the line's wait, no more: {took:?}");
        if want == Unknown {
            assert_eq!(heard.reason, "mixed");
            assert!(heard.embedding.is_none() && !heard.codable);
        }
        assert!(whole.recv_timeout(Duration::from_secs(5)).unwrap().is_ok());
        assert_eq!(started.try_iter().count(), 3, "the whole-line clip, the head and the tail, once each");
        assert!(a.mic_voices.answers.is_empty(), "settled: nothing kept");
    }
}

/// 23:50:39.999 and 40.517: an early send's check and its final, half a second apart, on one long line, the encoder
/// slow (500 ms a clip). The first check had the whole-line answer and the head; the encoder's estimate never started
/// the tail within the line's wait, and the record says so (`estimate`). Before, the final asked all three again and the
/// tail never ran. Now the final takes the whole-line answer and head the first check had and asks only the tail: his
/// line verified, a guest's tail Unknown. Nothing ran between the two checks; each clip is encoded once, and the
/// settled verdict is then read, not asked.
#[test]
fn an_incomplete_check_leaves_its_lines_next_check_only_what_is_missing() {
    use heimdall_voice::MicVoice::{Owner, Unknown, Unverified};
    use std::time::{Duration, Instant};
    let base = capture::host_now_ns() - 200 * S;
    let line = quick_turn(base, 16);
    for (guest_from, want) in [(u64::MAX, Owner), (base + 4800 * 1_000_000, Unknown)] {
        let (_t, mut a, mic) = identified(base);
        a.heimdall_voice.user.enrol(unit_embedding(), 1);
        let (enc, started) = timed_encoder(base, 500, guest_from);
        a.heimdall_voice.encoder = Some(enc.clone());
        let whole = enc.identify(tagged(-1.)).unwrap();
        a.hooks.mic_voice.push_back(HIS);
        let early = judge(&mut a, &mic, &line, None);
        assert_eq!((early.voice, early.reason), (Unverified, "span_unchecked"));
        let v = records(&a, "mic_voice");
        let halves = &v[0]["spans"][0]["halves"];
        assert_eq!((halves[0]["voice"].as_str(), halves[1]["unanswered"].as_str()), (Some("his"), Some("estimate")), "{}", v[0]);
        assert!(whole.recv_timeout(Duration::from_secs(5)).unwrap().is_ok());
        assert_eq!(started.try_iter().count(), 2, "the whole-line clip and the head; nothing after the check");
        // The final, at once: only the tail asked.
        let asked = Instant::now();
        let fin = judge(&mut a, &mic, &line, None);
        let v = records(&a, "mic_voice");
        assert_eq!(fin.voice, want, "{}", v[1]);
        assert!(asked.elapsed() < Duration::from_millis(1500));
        assert!(a.hooks.mic_voice.is_empty() && a.mic_voices.probe.asked.len() == 1, "the whole-line check asked once");
        let halves = &v[1]["spans"][0]["halves"];
        assert_eq!((v[1]["reused"].as_str(), halves[0]["reused"].as_str(), halves[1]["reused"].as_str()), (Some("kept"), Some("kept"), None), "{}", v[1]);
        assert_eq!(started.try_iter().count(), 1, "the tail, once");
        assert!(a.mic_voices.answers.is_empty(), "settled: nothing kept");
        assert_eq!(judge(&mut a, &mic, &line, None).voice, want);
        assert_eq!(started.try_iter().count(), 0, "remembered");
    }
}

/// 23:48:07: a 44 s Shure line, the microphone holding only its last 30 s at the final. Since 15 Dec a line held in
/// part is never his on an identified print (`unheld`): its whole-line check is asked on the held audio only, nothing
/// more is asked or kept, and the verdict is remembered (the audio never comes back). Held whole (the judged
/// microphones keep 90 s), every half is judged; its head, the very six seconds of its whole-line check, takes that
/// answer.
#[test]
fn a_line_held_in_part_is_never_his_and_the_judged_microphones_keep_90_s() {
    use heimdall_voice::MicVoice::{Owner, Unverified};
    let base = capture::host_now_ns() - 200 * S;
    let wb = base - 8 * S;
    // Dense first and last six seconds (24 words back to back), a word every 300 ms between: one 38 s span.
    let dense = |at: u64| words_at(wb, &(0..24).map(|i| (at + i * 250, at + (i + 1) * 250)).collect::<Vec<_>>());
    let line = joined(&[dense(0), run(wb, 6100, 86), dense(32_000)]);
    assert_eq!(super::mic_voice::speech_spans(&line).len(), 1);
    // Held from 8 s (the ring's 30 s from `base`): the whole-line check on its last six seconds, then unheld.
    let (_t, mut a, mic) = identified(base);
    a.hooks.mic_voice.extend([HIS, HIS, HIS]);
    let heard = judge(&mut a, &mic, &line, None);
    let v = records(&a, "mic_voice");
    assert_eq!((heard.voice, heard.reason, v[0]["held"].as_str(), v[0]["start_ns"].as_u64()), (Unverified, "unheld", Some("moved"), Some(wb + 32 * S)), "{}", v[0]);
    let gone = line.iter().filter(|w| w.start_ns < base).count() as u64;
    assert_eq!((gone, v[0]["unheld_words"].as_u64(), v[0]["complete"].as_bool()), (31, Some(31), Some(false)), "{}", v[0]);
    assert!(heard.embedding.is_none() && !heard.codable);
    assert!(a.mic_voices.probe.spans.is_empty() && v[0].get("spans").is_none(), "nothing more asked");
    assert_eq!(a.hooks.mic_voice.len(), 2, "the whole-line check only");
    assert!(a.mic_voices.answers.is_empty(), "a line held in part keeps nothing");
    assert_eq!(judge(&mut a, &mic, &line, None).reason, "unheld");
    assert_eq!((a.mic_voices.probe.asked.len(), a.hooks.mic_voice.len()), (1, 2), "remembered");
    // The microphone holding 60 s: held whole from its first word.
    let (_t, mut a, mic) = identified(base);
    a.audio.insert(mic.clone(), marked_ring(wb, 60));
    a.hooks.mic_voice.extend([HIS, HIS]);
    let heard = judge(&mut a, &mic, &line, None);
    let v = records(&a, "mic_voice");
    assert_eq!((heard.voice, v[0]["held"].as_str(), v[0]["complete"].as_bool(), v[0]["unheld_words"].as_u64()), (Owner, Some("whole"), Some(true), Some(0)), "{}", v[0]);
    let halves = &v[0]["spans"][0]["halves"];
    assert_eq!((halves[0]["judged"].clone(), halves[0]["reused"].as_str()), (serde_json::json!([wb, wb + 6 * S]), Some("line")), "{}", v[0]);
    assert_eq!(a.mic_voices.probe.spans.len(), 1, "the tail only");
    assert!(a.hooks.mic_voice.is_empty());
    // The ring itself: the microphones his print judges keep 90 s, every other source 30 s.
    for (keep, kept_from) in [(VOICE_RING_SAMPLES, 10 * S), (RING_SAMPLES, 70 * S)] {
        let mut r = AudioRing { start: 0, samples: Default::default() };
        for i in 0..100 {
            r.push_with_limit(i * S, &[0.; 16_000], keep);
        }
        assert_eq!((r.start, r.end()), (kept_from, 100 * S));
    }
}

/// Why a part went unanswered: one the encoder's estimate never starts says so at once (`estimate`); one that started
/// and is not answered by its deadline is a `timeout`.
#[test]
fn a_part_says_why_it_went_unanswered() {
    use heimdall_voice::Miss;
    use std::time::{Duration, Instant};
    let (enc, started) = fake_encoder(move |c| {
        if c[0] == 2. {
            std::thread::sleep(Duration::from_millis(150));
        }
        if c[0] == 30. {
            std::thread::sleep(Duration::from_millis(400));
        }
        Ok(unit_embedding())
    });
    let wait = Duration::from_secs(5);
    // The last check took 150 ms: a part with 30 ms left is never started, and says why at once.
    let slow = enc.identify(tagged(2.)).unwrap();
    assert!(slow.recv_timeout(wait).unwrap().is_ok());
    assert_eq!(started.recv_timeout(wait).unwrap()[0], 2.);
    let tight = enc.identify_part(tagged(13.), Instant::now() + Duration::from_millis(30)).unwrap();
    let asked = Instant::now();
    assert_eq!(tight.answer_or_miss(asked + wait).err(), Some(Miss::Estimate));
    assert!(asked.elapsed() < Duration::from_secs(1));
    // Started, not answered by its deadline: a timeout, and it still answers.
    let running = enc.identify_part(tagged(30.), Instant::now() + wait).unwrap();
    assert_eq!(started.recv_timeout(wait).unwrap()[0], 30.);
    assert_eq!(running.answer_or_miss(Instant::now() + Duration::from_millis(50)).err(), Some(Miss::Timeout));
    assert_eq!(
        [Miss::Estimate, Miss::Cold, Miss::Timeout, Miss::Busy, Miss::Unavailable, Miss::Error, Miss::TooShort].map(Miss::name),
        ["estimate", "cold", "timeout", "busy", "unavailable", "error", "too_short"]
    );
}

/// A long line left incomplete behind a busy encoder, then a short line on the same microphone: the long line's parts
/// were given up when its check ended and never run, what it kept is given up the moment the short line is judged, and
/// the short line is judged on its own and verified, nothing carried over.
#[test]
fn a_new_line_gives_up_what_was_kept_for_the_last() {
    use heimdall_voice::MicVoice::Owner;
    use std::time::Duration;
    let base = capture::host_now_ns() - 200 * S;
    let (_t, mut a, mic) = identified(base);
    a.heimdall_voice.user.enrol(unit_embedding(), 1);
    let (open, held) = crossbeam_channel::bounded::<()>(0);
    let (enc, started) = fake_encoder(move |c| {
        if c[0] < 0. {
            let _ = held.recv();
        }
        Ok(unit_embedding())
    });
    a.heimdall_voice.encoder = Some(enc.clone());
    let wait = Duration::from_secs(5);
    let busy = enc.identify(tagged(-1.)).unwrap();
    assert_eq!(started.recv_timeout(wait).unwrap()[0], -1.);
    let long = quick_turn(base, 16);
    a.hooks.mic_voice.push_back(HIS);
    assert_eq!(judge(&mut a, &mic, &long, None).reason, "span_unchecked");
    let kept = |a: &Pipeline| a.mic_voices.answers.iter().map(|((_, at, _), _)| *at).collect::<Vec<_>>();
    assert_eq!(kept(&a), [long[0].start_ns], "the whole-line answer kept, nothing asked");
    let short = run(base, 20_000, 12);
    a.hooks.mic_voice.push_back(HIS);
    let heard = judge(&mut a, &mic, &short, None);
    assert_eq!((heard.voice, heard.reason), (Owner, "scored"));
    assert!(kept(&a).is_empty(), "given up");
    open.send(()).unwrap();
    assert!(busy.recv_timeout(wait).unwrap().is_ok());
    let next = enc.identify(tagged(0.5)).unwrap();
    assert!(next.recv_timeout(wait).unwrap().is_ok());
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(started.try_iter().map(|c| c[0]).collect::<Vec<_>>(), [0.5], "none of the long line's parts ever ran");
}

// ---- 15 Dec: long lines that stayed Unverified on every check: speech the 60 s ring no longer held, and three extra
// checks for lines that needed six (mic_voice.rs, "Fail closed on speech the microphone no longer holds") ----

const MS: u64 = 1_000_000;

/// One measured span's shape (ms after the line's start): `n` words from `from` to `to`, `voiced` ms of word time,
/// the pauses between words even (negative where the recognizer's words overlap).
fn span_words((from, to, n, voiced): (u64, u64, u64, u64)) -> Vec<(u64, u64)> {
    let gaps = to as i64 - from as i64 - voiced as i64;
    let slots = (n as i64 - 1).max(1);
    let mut at = from as i64;
    let mut out = vec![];
    for i in 0..n as i64 {
        let len = (voiced / n) as i64 + i64::from((i as u64) < voiced % n);
        out.push((at as u64, (at + len) as u64));
        at += len + gaps.div_euclid(slots) + i64::from(i < gaps.rem_euclid(slots));
    }
    out
}
/// A line of measured spans, as words after `base`, each span checked against its measured shape.
fn measured_line(base: u64, shape: &[(u64, u64, u64, u64)]) -> Vec<Word> {
    let words = words_at(base, &shape.iter().flat_map(|s| span_words(*s)).collect::<Vec<_>>());
    let spans = super::mic_voice::speech_spans(&words);
    let got: Vec<(u64, u64, u64, u64)> = spans.iter().map(|s| ((s[0].start_ns - base) / MS, (s.last().unwrap().end_ns - base) / MS, s.len() as u64,
        s.iter().map(|w| w.end_ns - w.start_ns).sum::<u64>() / MS)).collect();
    assert_eq!(got, shape, "the measured spans");
    words
}
/// 15 Dec, 72.96 s: six spans, the third a 0.875 s fragment.
const LINE_73S: [(u64, u64, u64, u64); 6] = [(258, 9040, 24, 6553), (10_080, 22_960, 36, 9075), (24_955, 26_000, 5, 875), (26_960, 28_800, 6, 1764), (30_075, 62_320, 87, 24_350), (63_392, 72_960, 29, 7167)];
/// 15 Dec, 44 s: four spans, both long ones long enough to halve; all held, short of checks only.
const LINE_44S: [(u64, u64, u64, u64); 4] = [(1000, 2560, 7, 1510), (3562, 14_800, 32, 7873), (15_828, 17_440, 3, 1652), (18_504, 44_000, 71, 18_622)];
/// 15 Dec, the control: 8 s, one span, verified.
const LINE_8S: [(u64, u64, u64, u64); 1] = [(990, 8000, 14, 5994)];
/// 15 Dec, 69.2 s: spans 0.98-28.4 s (80 words, 18.995 s), 29.61-30.96 s (one word), 32.392-65.92 s (106 words,
/// 24.344 s, its most spoken six seconds 50-56 s, the line's) and 67.75-69.2 s (one word). Its first 20 words end by
/// 10.151 s; held from 10.32 s on, the first span is 60 words, 13.035 s, as its evidence said.
fn line_69s(base: u64) -> Vec<Word> {
    let mut at: Vec<(u64, u64)> = (0..20).map(|i| (980 + i * 467, 980 + i * 467 + 298)).collect();
    at.extend((0..59).map(|i| (10_320 + i * 300, 10_320 + i * 300 + 214)));
    at.push((27_991, 28_400));
    at.push((29_610, 30_960));
    at.extend((0..53).map(|i| (32_392 + i * 330, 32_392 + i * 330 + 220)));
    at.extend((0..24).map(|i| (50_000 + i * 250, 50_000 + (i + 1) * 250)));
    at.extend((0..28).map(|i| (56_100 + i * 340, 56_100 + i * 340 + 228)));
    at.push((65_620, 65_920));
    at.push((67_750, 69_200));
    let words = words_at(base, &at);
    let spans = super::mic_voice::speech_spans(&words);
    let got: Vec<(u64, u64, usize, u64)> = spans.iter().map(|s| ((s[0].start_ns - base) / MS, (s.last().unwrap().end_ns - base) / MS, s.len(),
        s.iter().map(|w| w.end_ns - w.start_ns).sum::<u64>() / MS)).collect();
    assert_eq!(got, [(980, 28_400, 80, 18_995), (29_610, 30_960, 1, 1350), (32_392, 65_920, 106, 24_344), (67_750, 69_200, 1, 1450)]);
    words
}
/// Where each of the 69 s line's six checks starts (ms after its start): the first span's head and tail, the second
/// span, the third's head and tail, the fourth.
const CHECKS_69S: [u64; 6] = [980, 22_400, 29_610, 32_392, 59_920, 67_750];
/// Each check's voice in the line's last record, in order: each half of a halved span, or the span's own.
fn check_voices(a: &Pipeline) -> Vec<String> {
    let v = records(a, "mic_voice");
    v.last().unwrap()["spans"].as_array().unwrap().iter().flat_map(|s| match s["halves"].as_array() {
        Some(h) => h.iter().map(|h| h["voice"].as_str().unwrap().to_owned()).collect::<Vec<_>>(),
        None => vec![s["voice"].as_str().unwrap().to_owned()],
    }).collect()
}
/// Like `marked_ring`, for rings past 62.5 s (whose marks would pass 1.0, where clips are clamped): each sample 0.125
/// and its number times 2^-24, exact in f32 (under 2^21 samples, all within 0.125-0.25), so a clip still says which
/// instants it holds (`long_instant`), at speaking level throughout.
fn long_ring(start: u64, secs: u64) -> AudioRing {
    assert!(secs * S / 62500 < 1 << 21);
    AudioRing { start, samples: (0..secs * S / 62500).map(|i| 0.125 + (i + 1) as f32 / (1u32 << 24) as f32).collect() }
}
/// The instant (host clock) of a sample taken from `long_ring(start, _)`.
fn long_instant(start: u64, v: f32) -> u64 {
    start + (((v - 0.125) * (1u32 << 24) as f32) as u64).saturating_sub(1) * 62500
}
/// The encoder as live for a line's parts: `ms` a clip; the clip starting at `guest` (host clock, on a `long_ring` from
/// `base`) is a guest's, any other his; a negative clip holds the encoder until the returned sender says go.
fn parts_encoder(base: u64, ms: u64, guest: u64) -> (std::sync::Arc<heimdall_voice::Encoder>, crossbeam_channel::Receiver<Vec<f32>>, crossbeam_channel::Sender<()>) {
    let (go, held) = crossbeam_channel::unbounded::<()>();
    let (enc, started) = fake_encoder(move |c| {
        if c[0] < 0. {
            let _ = held.recv();
            return Ok(unit_embedding());
        }
        std::thread::sleep(std::time::Duration::from_millis(ms));
        Ok(if long_instant(base, c[0]) == guest { other_embedding() } else { unit_embedding() })
    });
    (enc, started, go)
}
/// An identified rig with the real print, the microphone holding `secs` of `long_ring` audio from `from`.
fn printed(base: u64, from: u64, secs: u64) -> (tempfile::TempDir, Pipeline, String) {
    let (t, mut a, mic) = identified(base);
    a.heimdall_voice.user.enrol(unit_embedding(), 1);
    a.audio.insert(mic.clone(), long_ring(from, secs));
    (t, a, mic)
}

/// A word is held when it starts in the ring and ends by its end, or at most 100 ms past it (the recognizer, fed only
/// after the ring, rounds its word ends): never one any of whose start is gone, nor one that starts at the ring's end.
/// End to end: a line whose last word ends 80 ms past the ring's end is held whole and his; 150 ms past, or a last word
/// starting at the end, is unheld and never his.
#[test]
fn held_words_end_at_most_100_ms_past_the_ring_and_never_start_outside_it() {
    use super::mic_voice::held_word;
    use heimdall_voice::MicVoice::{Owner, Unverified};
    let r = (10 * S, 40 * S);
    let w = |a: u64, b: u64| Word { text: "w".into(), start_ns: a, end_ns: b, confidence: 0.9 };
    assert!(held_word(&w(r.0, r.0 + S), r));
    assert!(!held_word(&w(r.0 - 1, r.0 + S), r), "its start gone");
    assert!(held_word(&w(r.1 - S, r.1), r));
    assert!(held_word(&w(r.1 - S, r.1 + 100 * MS), r), "100 ms past");
    assert!(!held_word(&w(r.1 - S, r.1 + 100 * MS + 1), r));
    assert!(!held_word(&w(r.1, r.1 + 50 * MS), r), "none of it held");
    let base = capture::host_now_ns() - 200 * S;
    for (last, want, reason, unheld) in [((28_600, 30_080), Owner, "scored", 0), ((28_600, 30_150), Unverified, "unheld", 1), ((30_000, 30_050), Unverified, "unheld", 1)] {
        let (_t, mut a, mic) = identified(base);
        let line = words_at(base, &[(27_000, 27_400), (27_500, 28_500), last]);
        a.hooks.mic_voice.push_back(HIS);
        let heard = judge(&mut a, &mic, &line, None);
        let v = records(&a, "mic_voice");
        assert_eq!((heard.voice, heard.reason, v[0]["unheld_words"].as_u64()), (want, reason, Some(unheld)), "{last:?}: {}", v[0]);
        assert_eq!(v[0]["complete"].as_bool(), Some(unheld == 0));
    }
}

/// The line's wait by its work: up to three fresh parts 1.4 s from its start, as before; more, the whole-line clip and
/// each part at 500 ms and 100 ms, never past 3.6 s.
#[test]
fn a_lines_wait_grows_with_its_parts_and_is_bounded() {
    use super::mic_voice::parts_wait;
    use std::time::Duration;
    let ms = Duration::from_millis;
    assert_eq!((0..=8).map(parts_wait).collect::<Vec<_>>(), [ms(1400), ms(1400), ms(1400), ms(1400), ms(2600), ms(3100), ms(3600), ms(3600), ms(3600)]);
    assert!(heimdall_voice::PARTS >= 2 * super::mic_voice::SPANS_MAX, "the parts' queue holds two lines' worth");
}

/// A part its asker shortened (`Part::shorten`: the line can no longer be verified by its check) is never started past
/// its short deadline, and its asker hears so at once; unshortened, the same part runs.
#[test]
fn a_shortened_part_is_never_started_past_its_short_deadline() {
    use heimdall_voice::Miss;
    use std::time::{Duration, Instant};
    let (enc, started) = fake_encoder(|c| {
        if c[0] < 0. {
            std::thread::sleep(Duration::from_millis(300));
        }
        Ok(unit_embedding())
    });
    let wait = Duration::from_secs(5);
    let busy = enc.identify(tagged(-1.)).unwrap();
    assert_eq!(started.recv_timeout(wait).unwrap()[0], -1.);
    let (long, short) = (Instant::now() + wait, Instant::now() + Duration::from_millis(100));
    let cut = enc.identify_part_until(tagged(1.), long, short).unwrap();
    let kept = enc.identify_part_until(tagged(2.), long, short).unwrap();
    cut.shorten();
    assert!(busy.recv_timeout(wait).unwrap().is_ok());
    assert_eq!(cut.answer_or_miss(Instant::now() + wait).err(), Some(Miss::Estimate), "known at once");
    assert!(kept.answer_by(Instant::now() + wait).is_some(), "not shortened: still answered");
    assert_eq!(started.try_iter().map(|c| c[0]).collect::<Vec<_>>(), [2.], "the shortened part never ran");
}

/// The 69.2 s line of 15 Dec as it was: the primary microphone's 60 s ring held it from 10.3 s, so its first 20 words
/// were gone, while its record said "held whole" (the chosen six seconds only) and its first span was judged from
/// 10.32 s (60 words, 13.035 s). Three checks could not split both long spans either. Now: unheld, never his on what is
/// left, even with every held part his; whoever said those 20 words (a guest's, here) never counts as him. Nothing past
/// the whole-line check is asked, and the final is held as not his.
#[test]
fn the_69_s_line_lost_its_first_20_words_and_is_never_his_on_the_rest() {
    use heimdall_voice::MicVoice::Unverified;
    let base = capture::host_now_ns() - 200 * S;
    let line = line_69s(base);
    let ring = (base + 10_300 * MS, base + 70_300 * MS);
    // The 60 s ring's cut-off: 20 words gone, the first held span 10.32-28.4 s, 60 words, 13.035 s.
    let held: Vec<Word> = line.iter().filter(|w| super::mic_voice::held_word(w, ring)).cloned().collect();
    assert_eq!(line.len() - held.len(), 20);
    let spans = super::mic_voice::speech_spans(&held);
    assert_eq!((spans.len(), spans[0][0].start_ns, spans[0].len(), voiced_in_ms(&spans[0])), (4, base + 10_320 * MS, 60, 13_035));
    // The old plan: the three short-or-other spans took all three checks, and both long spans needed halving (one
    // more for the first, two for the line's own): six, past three.
    assert!(super::mic_voice::span_halves(&spans[0]).is_some() && super::mic_voice::span_halves(&spans[2]).is_some());
    assert_eq!(3 + 1 + 2, super::mic_voice::SPANS_MAX);
    let (_t, mut a, mic) = identified(base);
    a.audio.insert(mic.clone(), marked_ring(ring.0, 60));
    a.hooks.mic_voice.extend([HIS; 7]);
    let heard = judge(&mut a, &mic, &line, None);
    let v = records(&a, "mic_voice");
    assert_eq!((heard.voice, heard.reason), (Unverified, "unheld"), "{}", v[0]);
    assert_eq!((v[0]["held"].as_str(), v[0]["complete"].as_bool(), v[0]["unheld_words"].as_u64()), (Some("whole"), Some(false), Some(20)), "{}", v[0]);
    assert_eq!((v[0]["start_ns"].as_u64(), v[0]["end_ns"].as_u64()), (Some(base + 50_000 * MS), Some(base + 56_000 * MS)));
    assert!(a.mic_voices.probe.spans.is_empty() && a.hooks.mic_voice.len() == 6, "the whole-line check only");
    assert!(heard.embedding.is_none() && !heard.codable && a.mic_voices.answers.is_empty());
    // End to end: held as not his, no wake.
    let (_t, mut a, mic) = rig(false);
    a.hooks.voice_identity = true;
    a.hooks.mic_voice.extend([HIS; 7]);
    final_on(&mut a, &mic, Some(marked_ring(ring.0, 60)), &line, 0.99);
    assert_eq!(records(&a, "mic_voice")[0]["reason"].as_str(), Some("unheld"));
    assert_eq!(outcomes(&a), [("held_not_user".to_string(), None)]);
    assert!(records(&a, "agent_wake").is_empty());
}
fn voiced_in_ms(words: &[Word]) -> u64 {
    words.iter().map(|w| w.end_ns - w.start_ns).sum::<u64>() / MS
}

/// The same 69.2 s line held whole (the 90 s ring), on the live encoder path at 400 and 500 ms a clip: both long spans
/// halved and both short ones checked, six parts besides the whole-line check, each encoded once, within the line's
/// 3.6 s; his line verified. Then a short two-span line on the same microphone waits no longer than before.
#[test]
fn the_69_s_line_held_whole_gets_its_six_checks_within_its_wait() {
    use heimdall_voice::MicVoice::Owner;
    use std::time::{Duration, Instant};
    let base = capture::host_now_ns() - 200 * S;
    let line = line_69s(base);
    for ms in [400, 500] {
        let (_t, mut a, mic) = printed(base, base, 90);
        let (enc, started, _go) = parts_encoder(base, ms, u64::MAX);
        a.heimdall_voice.encoder = Some(enc.clone());
        // The whole-line check's own clip on the encoder, as live (this rig's whole-line answer is a hook).
        let whole = enc.identify(tagged(0.25)).unwrap();
        a.hooks.mic_voice.push_back(HIS);
        let asked = Instant::now();
        let heard = judge(&mut a, &mic, &line, None);
        let took = asked.elapsed();
        let v = records(&a, "mic_voice");
        assert_eq!((heard.voice, v[0]["complete"].as_bool()), (Owner, Some(true)), "{ms} ms: {}", v[0]);
        assert_eq!(check_voices(&a), ["his"; 6], "{ms} ms: {}", v[0]);
        assert!(v[0]["spans"].as_array().unwrap().iter().all(|s| s.get("split").is_none() && s.get("unanswered").is_none()), "{}", v[0]);
        assert!(took < Duration::from_millis(3_700), "{ms} ms a clip: {took:?}");
        assert!(whole.recv_timeout(Duration::from_secs(5)).unwrap().is_ok());
        // The parts' clips (the whole-line stand-in is a tagged clip of the shortest length).
        let mut parts: Vec<u64> = started.try_iter().filter(|c| c.len() > heimdall_voice::MIC_MIN_SAMPLES).map(|c| long_instant(base, c[0])).collect();
        parts.sort();
        assert_eq!(parts, CHECKS_69S.map(|t| base + t * MS), "{ms} ms: each part once");
        assert!(a.mic_voices.answers.is_empty(), "settled: nothing kept");
        // A short line after it: one span check, the wait as before.
        let short = joined(&[run(base, 72_000, 20), run(base, 79_300, 15)]);
        a.hooks.mic_voice.push_back(HIS);
        let asked = Instant::now();
        assert_eq!(judge(&mut a, &mic, &short, None).voice, Owner);
        assert!(asked.elapsed() < Duration::from_millis(1_500), "{ms} ms: {:?}", asked.elapsed());
        assert_eq!(started.try_iter().count(), 1, "one span check");
    }
}

/// A guest in any one of the 69 s line's six checks: the line is never his. Long enough to tell (1.5 s of speech), the
/// guest makes it Unknown (`mixed`, no embedding, never codable); in one of its single short words, Unverified
/// (`span_unclear`).
#[test]
fn a_guest_in_any_of_the_69_s_lines_six_checks_is_never_his() {
    use heimdall_voice::MicVoice::{Unknown, Unverified};
    let base = capture::host_now_ns() - 200 * S;
    let line = line_69s(base);
    for (k, at) in CHECKS_69S.iter().enumerate() {
        let (_t, mut a, mic) = printed(base, base, 90);
        let (enc, _started, _go) = parts_encoder(base, 20, base + at * MS);
        a.heimdall_voice.encoder = Some(enc);
        a.hooks.mic_voice.push_back(HIS);
        let heard = judge(&mut a, &mic, &line, None);
        let short = k == 2 || k == 5;
        let (voice, reason, mark) = if short { (Unverified, "span_unclear", "unclear") } else { (Unknown, "mixed", "other") };
        assert_eq!((heard.voice, heard.reason), (voice, reason), "check {k}: {}", records(&a, "mic_voice")[0]);
        let mut want = vec!["his"; 6];
        want[k] = mark;
        assert_eq!(check_voices(&a), want, "check {k}");
        assert!(heard.embedding.is_none() && !heard.codable);
    }
}

/// The longer wait on the encoder at 500 ms a clip, under load: behind the other microphone's four whole-line checks
/// (2 s), three parts are answered and the fourth is never started (its estimate), which ends the wait at once and
/// gives up the rest unstarted; nothing runs after the line. With the parts' queue all but full (another line's nine),
/// three parts are refused (`busy`): the rest wait only the short 1.4 s and never run once the line stopped waiting.
#[test]
fn the_longer_wait_ends_at_the_first_miss_and_leaves_no_work_behind() {
    use heimdall_voice::MicVoice::Unverified;
    use std::time::{Duration, Instant};
    let base = capture::host_now_ns() - 200 * S;
    let line = line_69s(base);
    // Contention.
    let (_t, mut a, mic) = printed(base, base, 90);
    let (enc, started, _go) = parts_encoder(base, 500, u64::MAX);
    a.heimdall_voice.encoder = Some(enc.clone());
    let others: Vec<_> = (0..4).map(|i| enc.identify(tagged(0.25 + i as f32 * 0.01)).expect("whole-line checks first")).collect();
    a.hooks.mic_voice.push_back(HIS);
    let asked = Instant::now();
    let heard = judge(&mut a, &mic, &line, None);
    let took = asked.elapsed();
    let v = records(&a, "mic_voice").last().unwrap().to_string();
    assert_eq!((heard.voice, heard.reason), (Unverified, "span_unchecked"), "{v}");
    assert!(v.contains(r#""unanswered":"estimate""#), "{v}");
    assert!(took < Duration::from_millis(3_700), "{took:?}");
    assert!(others.iter().all(|o| o.recv_timeout(Duration::from_secs(5)).is_ok_and(|r| r.is_ok())));
    let ran = started.try_iter().filter(|c| c.len() > heimdall_voice::MIC_MIN_SAMPLES).count();
    assert!(ran <= 3, "{ran} parts");
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(started.try_iter().count(), 0, "nothing after the line stopped waiting");
    // Overflow.
    let (_t, mut a, mic) = printed(base, base, 90);
    let (enc, started, go) = parts_encoder(base, 50, u64::MAX);
    a.heimdall_voice.encoder = Some(enc.clone());
    let busy = enc.identify(tagged(-1.)).unwrap();
    assert_eq!(started.recv_timeout(Duration::from_secs(5)).unwrap()[0], -1.);
    let fillers: Vec<_> = (0..heimdall_voice::PARTS - 3).map(|_| enc.identify_part(tagged(0.3), Instant::now() + Duration::from_secs(60)).unwrap()).collect();
    a.hooks.mic_voice.push_back(HIS);
    let asked = Instant::now();
    let heard = judge(&mut a, &mic, &line, None);
    let took = asked.elapsed();
    let v = records(&a, "mic_voice").last().unwrap().to_string();
    assert_eq!((heard.voice, heard.reason), (Unverified, "span_unchecked"), "{v}");
    assert!(v.contains(r#""unanswered":"busy""#) && v.contains(r#""unanswered":"timeout""#), "{v}");
    assert!(took >= Duration::from_millis(1_300) && took < Duration::from_millis(2_000), "the short wait, not 3.6 s: {took:?}");
    go.send(()).unwrap();
    assert!(busy.recv_timeout(Duration::from_secs(5)).unwrap().is_ok());
    assert!(fillers.iter().all(|f| f.answer_by(Instant::now() + Duration::from_secs(5)).is_some()));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(started.try_iter().map(|c| c[0]).collect::<Vec<_>>(), vec![0.3; heimdall_voice::PARTS - 3], "none of the line's parts ever ran");
    // Its next check asks the refused and timed-out parts again, its whole-line answer kept.
    a.hooks.mic_voice.clear();
    let heard = judge(&mut a, &mic, &line, None);
    assert_eq!(heard.reason, "scored", "{}", records(&a, "mic_voice").last().unwrap());
    assert_eq!(records(&a, "mic_voice").last().unwrap()["reused"].as_str(), Some("kept"));
}

/// 15 Dec, 44 s: four spans, all held (a 60 s ring held it whole), short of checks only: three could not split both
/// long spans. Six do: his line verified, every check his; a guest in its 1.5 s first span makes it Unknown.
#[test]
fn the_44_s_line_needed_only_the_six_checks() {
    use heimdall_voice::MicVoice::{Owner, Unknown};
    let base = capture::host_now_ns() - 200 * S;
    let line = measured_line(base, &LINE_44S);
    let (_t, mut a, mic) = identified(base);
    a.audio.insert(mic.clone(), marked_ring(base, 60));
    a.hooks.mic_voice.extend([HIS; 7]);
    let heard = judge(&mut a, &mic, &line, None);
    let v = records(&a, "mic_voice");
    assert_eq!((heard.voice, v[0]["complete"].as_bool()), (Owner, Some(true)), "{}", v[0]);
    let spans = v[0]["spans"].as_array().unwrap();
    assert_eq!(spans.iter().map(|s| s["halves"].as_array().map_or(0, Vec::len)).collect::<Vec<_>>(), [0, 2, 0, 2], "{}", v[0]);
    assert!(spans.iter().all(|s| s.get("split").is_none() && s["voice"] == "his"), "{}", v[0]);
    assert_eq!(a.mic_voices.probe.spans.len() + a.hooks.mic_voice.len(), 6, "six checks besides the whole-line one");
    let (_t, mut a, mic) = identified(base);
    a.audio.insert(mic.clone(), marked_ring(base, 60));
    a.hooks.mic_voice.extend([HIS, OTHER, HIS, HIS, HIS, HIS, HIS]);
    assert_eq!(judge(&mut a, &mic, &line, None).voice, Unknown);
    assert_eq!(span_voices(&a)[0], "other");
}

/// 15 Dec, 72.96 s: a 60 s ring had lost its first 35 words (unheld, never his). Held whole, it needs nine checks and
/// has a 0.875 s span no check can call his (under 1.5 s, the voice print's reliable length); its own audio alone is
/// judged, never the voice around it, so the line stays Unverified even with every checked part his, and, unable to
/// be verified, it waits no longer than before (1.4 s) even at 500 ms a clip. The 8 s control is verified as before.
#[test]
fn the_73_s_line_with_a_fragment_stays_unverified_and_the_8_s_line_is_his() {
    use heimdall_voice::MicVoice::{Owner, Unverified};
    use std::time::{Duration, Instant};
    let base = capture::host_now_ns() - 200 * S;
    let line = measured_line(base, &LINE_73S);
    // The 60 s ring, from 13.96 s.
    let (_t, mut a, mic) = identified(base);
    a.audio.insert(mic.clone(), marked_ring(base + 13_960 * MS, 60));
    a.hooks.mic_voice.extend([HIS; 7]);
    let heard = judge(&mut a, &mic, &line, None);
    let v = records(&a, "mic_voice");
    assert_eq!((heard.voice, heard.reason, v[0]["unheld_words"].as_u64()), (Unverified, "unheld", Some(35)), "{}", v[0]);
    assert!(a.mic_voices.probe.spans.is_empty());
    // Held whole, every checked part his: the 0.875 s span is now checked (above 0.5 s), while the 73 s line still
    // exceeds the non-rolling cap (span_over) and stays Unverified.
    let (_t, mut a, mic) = identified(base);
    a.audio.insert(mic.clone(), marked_ring(base, 90));
    a.hooks.mic_voice.extend([HIS; 7]);
    let heard = judge(&mut a, &mic, &line, None);
    let v = records(&a, "mic_voice");
    assert_eq!(heard.voice, Unverified, "{}", v[0]);
    assert_eq!(span_voices(&a)[2], "his", "{}", v[0]);
    assert!(a.mic_voices.probe.spans.len() <= super::mic_voice::SPANS_MAX);
    // On the encoder at 500 ms a clip: the short wait only.
    let (_t, mut a, mic) = printed(base, base, 90);
    let (enc, _started, _go) = parts_encoder(base, 500, u64::MAX);
    a.heimdall_voice.encoder = Some(enc);
    a.hooks.mic_voice.push_back(HIS);
    let asked = Instant::now();
    assert_eq!(judge(&mut a, &mic, &line, None).voice, Unverified);
    assert!(asked.elapsed() < Duration::from_millis(1_600), "{:?}", asked.elapsed());
    // The 8 s control: one span, too short to halve, verified on its whole-line check.
    let control = measured_line(base, &LINE_8S);
    let (_t, mut a, mic) = identified(base);
    a.hooks.mic_voice.push_back(HIS);
    assert_eq!(judge(&mut a, &mic, &control, None).voice, Owner);
    assert!(a.mic_voices.probe.spans.is_empty() && records(&a, "mic_voice")[0].get("spans").is_none());
}

// ---- 15 Dec 00:51 (Toby, 00:53): long speech verified as it goes, past the 90 s ring and the cap (mic_voice.rs
// "Rolling checks"). Synthetic word times only; no live probe, no real audio or text. ----

/// 15 Dec 00:51:35, 154.24 s, 412 words (relative word times only, `timing051.json`): eight spans, the third a 0.945 s
/// fragment; 257 words started more than 60 s and 172 more than 90 s before the final.
const LINE_0051: [(u64, u64, u64, u64); 8] = [(1000, 41_440, 114, 29_012), (42_536, 105_200, 169, 45_518), (106_305, 108_480, 4, 945),
    (109_406, 123_040, 49, 10_028), (124_120, 129_040, 17, 4085), (130_320, 148_000, 47, 12_818), (149_546, 150_960, 4, 1414), (151_912, 154_240, 8, 1817)];
/// 00:51:46, the control: 6 s, 12 words, one span.
const LINE_0051_CONTROL: [(u64, u64, u64, u64); 1] = [(500, 6_500, 12, 4_200)];
/// Samples per mark on a `timeline` (4 ms).
const MARK: u64 = 64;
/// The microphone's audio from `from` to `to` (host clock), each sample marking its own instant on one timeline from
/// `origin` (4 ms steps, exact in f32 for over two hours) at speaking level: the ring as it slides during a capture.
fn timeline(origin: u64, from: u64, to: u64) -> AudioRing {
    let (first, last) = (from.saturating_sub(origin) / 62_500, to.saturating_sub(origin) / 62_500);
    AudioRing { start: origin + first * 62_500, samples: (first..last).map(|i| 0.125 + (i / MARK + 1) as f32 / (1u32 << 24) as f32).collect() }
}
/// The instant (host clock, to 4 ms) of a sample taken from a `timeline` from `origin`.
fn timeline_at(origin: u64, v: f32) -> u64 {
    origin + (((v - 0.125) * (1u32 << 24) as f32).round() as u64).saturating_sub(1) * MARK * 62_500
}
/// A voice at cosine `cos` to `unit_embedding` (his print in these rigs).
fn voice_at(cos: f32) -> speakers::embedding::Embedding {
    let mut v = vec![0.; speakers::embedding::DIMENSION];
    v[3] = cos;
    v[5] = (1. - cos * cos).sqrt();
    speakers::embedding::Embedding::new(v).unwrap()
}
/// The live encoder path for a rolled line: the encoder, the log of the clips it started, a sender that frees a held
/// encoder, and its time a clip (ms, changeable).
struct Live {
    enc: std::sync::Arc<heimdall_voice::Encoder>,
    started: crossbeam_channel::Receiver<Vec<f32>>,
    go: crossbeam_channel::Sender<()>,
    delay: std::sync::Arc<std::sync::atomic::AtomicU64>,
}
/// The encoder as live on a `timeline` from `origin`: `delay` ms a clip (5 to begin with); a clip reaching into any of
/// `guests` (host clock) is a guest's voice, into any of `near` his voice just under the short-audio bar (0.57), any
/// other his. A negative clip (another microphone's check) holds the encoder until `go`.
fn line_encoder(origin: u64, guests: Vec<(u64, u64)>, near: Vec<(u64, u64)>) -> Live {
    line_encoder_with(origin, move |hit| if hit(guests.as_slice()) { other_embedding() } else if hit(near.as_slice()) { voice_at(0.57) } else { unit_embedding() })
}
/// `line_encoder` with each clip's voice chosen by `voice`, given whether the clip reaches into a list of instants.
fn line_encoder_with(origin: u64, voice: impl Fn(&dyn Fn(&[(u64, u64)]) -> bool) -> speakers::embedding::Embedding + Send + 'static) -> Live {
    let (go, held) = crossbeam_channel::unbounded::<()>();
    let delay = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(5));
    let ms = delay.clone();
    let (enc, started) = fake_encoder(move |c| {
        if c[0] < 0. {
            let _ = held.recv();
            return Ok(unit_embedding());
        }
        std::thread::sleep(std::time::Duration::from_millis(ms.load(std::sync::atomic::Ordering::SeqCst)));
        let (from, to) = (timeline_at(origin, c[0]), timeline_at(origin, c[c.len() - 1]) + MARK * 62_500);
        let hit = |r: &[(u64, u64)]| r.iter().any(|(x, y)| *x < to && *y > from);
        Ok(voice(&hit))
    });
    Live { enc, started, go, delay }
}
/// An identified rig with his real print on the live encoder path (`line_encoder`). A woken line's sample of his voice
/// (send_worker.rs `user_voice_heard`, his print) is taken from the hook, not the encoder: on the encoder it is a 6 s
/// clip embedded on its own thread after the send, which `clips_once` counted or not by timing (bug15app.log: 29 for
/// the 00:51 line's 28 pieces).
fn rolling_rig(origin: u64, guests: Vec<(u64, u64)>, near: Vec<(u64, u64)>) -> (tempfile::TempDir, Pipeline, String, Live) {
    rolling_rig_on(origin, line_encoder(origin, guests, near))
}
/// `rolling_rig` on the encoder `live`.
fn rolling_rig_on(origin: u64, live: Live) -> (tempfile::TempDir, Pipeline, String, Live) {
    let (t, mut a, mic) = identified(origin);
    a.heimdall_voice.user.enrol(unit_embedding(), 1);
    a.hooks.user_samples.push_back(unit_embedding());
    a.heimdall_voice.encoder = Some(live.enc.clone());
    (t, a, mic, live)
}
/// Polls the rolling checks as arriving audio does until none is on the encoder, waits for room or waits to be asked
/// again after a miss, `settle` at most, checking their bounds at every poll.
fn roll_settle(a: &mut Pipeline, mic: &str, settle: std::time::Duration) {
    let began = std::time::Instant::now();
    loop {
        a.mic_voice_roll_poll(mic);
        let Some(r) = a.mic_voices.rolling.get(mic) else { return };
        assert!(r.in_flight() <= super::mic_voice::ROLL_INFLIGHT, "{} on the encoder", r.in_flight());
        assert!(r.pieces.len() <= super::mic_voice::ROLL_PIECES);
        if (r.in_flight() == 0 && !r.more && !r.retrying()) || began.elapsed() > settle {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}
/// A long line on `mic` captured as live: speech starts; the recognizer commits words in 13 s window rolls, the first
/// once its 15 s window fills, each word once its end is 2 s behind; at each commit the microphone holds the 90 s
/// before it, and the rolling checks are polled (`roll_settle`). The ring is left as at the final, 100 ms past the last
/// word. Returns the words left for the final.
fn roll_capture(a: &mut Pipeline, mic: &str, origin: u64, words: &[Word], settle: std::time::Duration) -> Vec<Word> {
    let (onset, end) = (words[0].start_ns, words.last().unwrap().end_ns);
    a.audio.insert(mic.into(), timeline(origin, onset.saturating_sub(S).max(origin), onset));
    a.listen(ListenEvent::SpeechStart { source: mic.into(), host_time_ns: onset }).unwrap();
    let mut committed = 0;
    let mut t = onset + 15 * S;
    while t < end {
        let n = words.iter().take_while(|w| w.end_ns + 2 * S <= t).count();
        if n > committed {
            a.audio.insert(mic.into(), timeline(origin, t.saturating_sub(90 * S).max(origin), t));
            let seg = words[committed..n].to_vec();
            let text = listen::Transcript::from_words(seg.clone()).text;
            a.listen(ListenEvent::TranscriptSegment { source: mic.into(), text, start_ns: seg[0].start_ns, end_ns: seg[seg.len() - 1].end_ns, words: seg }).unwrap();
            committed = n;
            roll_settle(a, mic, settle);
        }
        t += 13 * S;
    }
    a.audio.insert(mic.into(), timeline(origin, (end + 100 * MS).saturating_sub(90 * S).max(origin), end + 100 * MS));
    words[committed..].to_vec()
}
/// The final of a captured line (`all`): its last words `rest`, d1 saying `send`. How long the pipeline took over it.
fn roll_final(a: &mut Pipeline, mic: &str, rest: &[Word], all: &[Word], send: f32) -> std::time::Duration {
    let (onset, end) = (all[0].start_ns, all.last().unwrap().end_ns);
    a.listen(ListenEvent::SpeechEnd { source: mic.into(), host_time_ns: end }).unwrap();
    a.hooks.send.push_back(send);
    let text = listen::Transcript::from_words(rest.to_vec()).text;
    let began = std::time::Instant::now();
    a.listen(ListenEvent::FinalUtterance { source: mic.into(), text, start_ns: onset, end_ns: end, words: rest.to_vec(), forced: false, end_of_turn_probability: 0.96 }).unwrap();
    began.elapsed()
}
/// Each piece's voice in the line's last record.
fn piece_voices(a: &Pipeline) -> Vec<String> {
    let v = records(a, "mic_voice");
    v.last().unwrap()["rolled"]["pieces"].as_array().map_or(vec![], |p| p.iter().map(|p| p["voice"].as_str().unwrap_or("").to_owned()).collect())
}
/// The clips the encoder started (not another microphone's), each by its first instant and length: none twice.
fn clips_once(origin: u64, started: &crossbeam_channel::Receiver<Vec<f32>>) -> usize {
    let clips: Vec<(u64, usize)> = started.try_iter().filter(|c| c[0] >= 0.).map(|c| (timeline_at(origin, c[0]), c.len())).collect();
    let mut seen = std::collections::HashSet::new();
    for c in &clips {
        assert!(seen.insert(*c), "{c:?} encoded twice");
    }
    clips.len()
}
/// A talk with a varied pace: `spans` spans of 6-28 words, each word 140-490 ms with 40-259 ms between, pauses of
/// 0.95-2.25 s, and after every fourth span a short two-word reply (0.6-1.0 s of speech) on its own.
fn long_talk(base: u64, spans: u64) -> Vec<Word> {
    let mut at = 1000u64;
    let mut out: Vec<(u64, u64)> = vec![];
    for k in 0..spans {
        let (n, len, gap) = (6 + (k * 7) % 23, 140 + (k * 53) % 260, 40 + (k * 31) % 220);
        let mut last = at;
        for i in 0..n {
            let l = len + (i * 37) % 90;
            out.push((at, at + l));
            last = at + l;
            at += l + gap;
        }
        at = last + 950 + (k * 113) % 1300;
        if k % 4 == 3 {
            for _ in 0..2 {
                last = at + 300 + (k * 17) % 200;
                out.push((at, last));
                at = last + 60;
            }
            at = last + 950 + (k * 71) % 900;
        }
    }
    words_at(base, &out)
}
fn extent_of(words: &[Word]) -> (u64, u64) {
    (words.iter().map(|w| w.start_ns).min().unwrap(), words.iter().map(|w| w.end_ns).max().unwrap())
}

/// Every word of a line is in exactly one piece, in order, and no piece holds more than the encoder's six seconds; the
/// pieces a capture asks about (`stable_pieces`, on every prefix of the line's words) are always pieces of the whole
/// line, so no answer had during capture is ever of audio the final judges differently. The 00:51 line: 28 pieces, its
/// 0.945 s fragment one of its own.
#[test]
fn every_word_is_in_one_piece_and_capture_never_asks_a_piece_the_final_changes() {
    use super::mic_voice::{line_pieces, stable_pieces};
    let base = 1_000 * S;
    let at = |p: &[Word]| (p[0].start_ns, p[p.len() - 1].end_ns, p.len());
    for words in [measured_line(base, &LINE_0051), long_talk(base, 25), line_69s(base), measured_line(base, &LINE_73S)] {
        let pieces = line_pieces(&words);
        let times = |w: &[Word]| w.iter().map(|w| (w.start_ns, w.end_ns)).collect::<Vec<_>>();
        assert_eq!(times(&pieces.concat()), times(&words), "every word once, in order");
        for p in &pieces {
            let (from, to) = extent_of(p);
            assert!(to - from <= 6 * S, "{} ms", (to - from) / MS);
        }
        let whole: std::collections::HashSet<_> = pieces.iter().map(|p| at(p)).collect();
        for n in 1..=words.len() {
            for p in stable_pieces(&words[..n]) {
                assert!(whole.contains(&at(&p)), "a piece asked after {n} words is not one of the line's: {:?}", at(&p));
            }
        }
    }
    let pieces = line_pieces(&measured_line(base, &LINE_0051));
    assert_eq!(pieces.len(), 28);
    assert!(pieces.iter().any(|p| p.len() == 4 && voiced_in_ms(p) == 945), "the fragment is its own piece");
}

/// A piece is judged on its own scores: a reliable one at the whole-line bar; one under 1.5 s of speech is his only at
/// the short-audio bar (0.60) and at speaking level, and is never called someone else's on its own unless Heimdall was
/// audible around it.
#[test]
fn a_piece_is_judged_on_its_own_audio_and_a_short_one_needs_the_short_audio_bar() {
    use super::mic_voice::{piece_voice, SpanVoice::{His, Other, Unclear}};
    let sc = |u: f32| heimdall_voice::Scores { user: Some(u), heimdall: None, room: None };
    let (long, mid_short, ultra_short, loud, quiet) = (3 * S, 945 * MS, 650 * MS, 0.1, 0.001);
    assert_eq!(piece_voice(&sc(0.56), long, loud, false), His, "a reliable piece: the whole-line bar");
    assert_eq!(piece_voice(&sc(0.56), mid_short, loud, false), His, "0.8-1.5 s at speaking level uses MIC_USER_MIN");
    assert_eq!(piece_voice(&sc(0.56), mid_short, loud, true), Other, "Heimdall audible keeps the strict bar");
    assert_eq!(piece_voice(&sc(0.48), mid_short, loud, false), Unclear, "below MIC_USER_MIN stays unclear");
    assert_eq!(piece_voice(&sc(0.56), ultra_short, loud, false), Unclear, "under 0.8 s still needs USER_MIN");
    assert_eq!(piece_voice(&sc(0.62), ultra_short, loud, false), His);
    assert_eq!(piece_voice(&sc(0.9), mid_short, quiet, false), Unclear, "a near-silent clip scores like him");
    assert_eq!(piece_voice(&sc(0.2), long, loud, false), Other);
    assert_eq!(piece_voice(&sc(0.2), mid_short, loud, false), Unclear, "too short to call someone else's");
    assert_eq!(piece_voice(&sc(0.2), mid_short, loud, true), Other, "Heimdall audible: anything not his");
}

/// Rolling checks have their own queue on the encoder, behind every part of a finished line and before enrolment: a
/// fifth is refused at once, a queued one says nothing yet (nothing waits for it), and one given up never starts.
#[test]
fn rolling_checks_run_behind_every_finished_lines_part_and_are_bounded() {
    use std::time::{Duration, Instant};
    let (open, held) = crossbeam_channel::bounded::<()>(0);
    let (enc, started) = fake_encoder(move |c| {
        if c[0] == 1. {
            let _ = held.recv();
        }
        Ok(unit_embedding())
    });
    let wait = Duration::from_secs(5);
    let later = Instant::now() + Duration::from_secs(60);
    let busy = enc.identify(tagged(1.)).unwrap();
    assert_eq!(started.recv_timeout(wait).unwrap()[0], 1.);
    let mut rolling: Vec<_> = (0..heimdall_voice::ROLLING).map(|i| enc.identify_rolling(tagged(20. + i as f32), later).expect("room")).collect();
    assert!(enc.identify_rolling(tagged(99.), later).is_none(), "full: refused at once");
    assert!(rolling.iter().all(|p| p.try_answer().is_none()), "queued: no answer yet");
    let part = enc.identify_part(tagged(10.), later).unwrap();
    let enrol = {
        let enc = enc.clone();
        std::thread::spawn(move || enc.embed_blocking(&tagged(7.)).is_ok())
    };
    drop(rolling.remove(1));
    std::thread::sleep(Duration::from_millis(100));
    open.send(()).unwrap();
    assert!(busy.recv_timeout(wait).unwrap().is_ok());
    let order: Vec<f32> = (0..5).map(|_| started.recv_timeout(wait).unwrap()[0]).collect();
    assert_eq!(order, [10., 20., 22., 23., 7.], "the part, the pieces still wanted, then enrolment");
    assert!(part.answer_by(Instant::now() + wait).is_some());
    assert!(enrol.join().unwrap());
    assert!(rolling.iter().all(|p| matches!(p.try_answer(), Some(Ok(_)))), "answered, taken without waiting");
}

/// The 00:51:35 line as it was spoken, the encoder answering during its capture: 24 of its 28 pieces were heard while
/// it went on, its first 90 s among them (the ring no longer holds them at the final), and the 0.945 s fragment on its
/// own audio. The final asks only the 4 pieces after the last commit, at 450 ms a clip as live, within its 2.6 s wait:
/// his line, sent once, shown as Toby, every clip encoded once, nothing kept after it. Before (the same final, nothing
/// heard during capture): unheld, held as not his. The 00:51:46 control is judged as before.
#[test]
fn the_00_51_line_is_verified_as_it_goes_and_its_final_answers_in_time() {
    use std::time::Duration;
    let base = capture::host_now_ns() - 600 * S;
    let line = measured_line(base, &LINE_0051);
    let end = line[line.len() - 1].end_ns;
    let (_t, mut a, mic, live) = rolling_rig(base, vec![], vec![]);
    let rest = roll_capture(&mut a, &mic, base, &line, Duration::from_secs(10));
    let heard = a.mic_voices.rolling.get(&mic).map_or(0, |r| r.pieces.iter().filter(|p| matches!(p.state, super::mic_voice::RollState::Heard(_))).count());
    assert_eq!(heard, 24, "heard during capture");
    live.delay.store(450, std::sync::atomic::Ordering::SeqCst);
    a.hooks.mic_voice.push_back(HIS);
    let took = roll_final(&mut a, &mic, &rest, &line, 0.99);
    eprintln!("00:51 line, final at 450 ms a clip: {took:?}");
    let v = records(&a, "mic_voice");
    let last = v.last().unwrap();
    assert_eq!((last["voice"].as_str(), last["reason"].as_str(), last["rolling"].as_bool()), (Some("toby"), Some("scored"), Some(true)), "{last}");
    assert_eq!((last["rolled"]["rolled"].as_u64(), last["rolled"]["asked"].as_u64(), last["rolled"]["over"].as_u64()), (Some(24), Some(4), Some(0)), "{last}");
    assert_eq!(piece_voices(&a), vec!["his"; 28]);
    assert!(took < Duration::from_millis(3_000), "its wait is 2.6 s: {took:?}");
    let sent = outcomes(&a);
    assert_eq!((sent.len(), sent[0].0.as_str()), (1, "send"), "{sent:?}");
    assert!(records(&a, "agent_wake").len() <= 1, "never two wakes");
    assert_eq!(row(&a, line[0].start_ns).0, "User");
    assert!(a.mic_voices.rolling.get(&mic).is_none(), "nothing kept after the final");
    assert_eq!(clips_once(base, &live.started), 28, "each piece encoded once");
    // Before: the same final with nothing heard during its capture.
    let (_t, mut a, mic, _live) = rolling_rig(base, vec![], vec![]);
    a.hooks.mic_voice.push_back(HIS);
    final_on(&mut a, &mic, Some(timeline(base, end + 100 * MS - 90 * S, end + 100 * MS)), &line, 0.99);
    let v = records(&a, "mic_voice");
    assert_eq!((v[0]["reason"].as_str(), v[0]["rolling"].as_bool()), (Some("unheld"), Some(false)), "{}", v[0]);
    assert_eq!(outcomes(&a), [("held_not_user".to_string(), None)]);
    // The control: 6 s, never rolled, his on the whole-line check alone.
    let control = measured_line(base, &LINE_0051_CONTROL);
    let (_t, mut a, mic, live) = rolling_rig(base, vec![], vec![]);
    a.hooks.mic_voice.push_back(HIS);
    final_on(&mut a, &mic, Some(timeline(base, base, base + 10 * S)), &control, 0.99);
    let v = records(&a, "mic_voice");
    assert_eq!((v[0]["voice"].as_str(), v[0]["rolling"].as_bool()), (Some("toby"), Some(false)), "{}", v[0]);
    assert!(v[0].get("spans").is_none() && v[0].get("rolled").is_none());
    // At most its speech-end check (`mic_voice_prefetch`, a line of six seconds); no piece.
    assert!(live.started.try_iter().count() <= 1, "nothing more asked");
}

/// A guest anywhere in the 00:51 line: early (long gone from the ring at the final, heard only during capture), in the
/// middle, or in its last 1.8 s: someone else's piece, the line is Unknown (shown so, held, no wake, no room guest). A
/// guest's 0.945 s fragment is too short to call someone else's, and his voice there only just under the short-audio
/// bar (0.57) is not clearly his: Unverified either way, never promoted by his voice around it.
#[test]
fn a_guest_anywhere_in_the_00_51_line_is_never_his() {
    use std::time::Duration;
    let base = capture::host_now_ns() - 600 * S;
    let line = measured_line(base, &LINE_0051);
    let ms = |t: u64| base + t * MS;
    let fragment = vec![(ms(106_305), ms(108_480))];
    for (what, guests, near, voice, reason, shown) in [
        ("early", vec![(ms(5_000), ms(9_000))], vec![], "unknown", "mixed", "Unknown"),
        ("middle", vec![(ms(70_000), ms(74_000))], vec![], "unknown", "mixed", "Unknown"),
        ("end", vec![(ms(151_912), ms(154_240))], vec![], "unknown", "mixed", "Unknown"),
        ("guest fragment", fragment.clone(), vec![], "unverified", "span_unclear", "Unverified"),
        ("his fragment under the bar", vec![], fragment.clone(), "unverified", "span_unclear", "Unverified"),
    ] {
        let (_t, mut a, mic, live) = if what == "his fragment under the bar" {
            let frag = fragment.clone();
            rolling_rig_on(base, line_encoder_with(base, move |hit| if hit(&frag) { voice_at(0.47) } else { unit_embedding() }))
        } else {
            rolling_rig(base, guests, near)
        };
        let rest = roll_capture(&mut a, &mic, base, &line, Duration::from_secs(10));
        a.hooks.mic_voice.push_back(HIS);
        a.hooks.mic_embedding.push_back(unit_embedding());
        roll_final(&mut a, &mic, &rest, &line, 0.99);
        let v = records(&a, "mic_voice");
        let last = v.last().unwrap();
        assert_eq!((last["voice"].as_str(), last["reason"].as_str()), (Some(voice), Some(reason)), "{what}: {last}");
        assert!(piece_voices(&a).iter().any(|p| p == "other" || p == "unclear"), "{what}");
        assert_eq!(outcomes(&a), [("held_not_user".to_string(), None)], "{what}");
        assert_eq!(row(&a, line[0].start_ns).0, shown, "{what}");
        assert!(records(&a, "agent_wake").is_empty() && records(&a, "room_voice").is_empty(), "{what}");
        clips_once(base, &live.started);
    }
}

/// Four minutes of his speech at a varied pace, with pauses and short two-word replies: verified piece by piece as it
/// goes, the final asking at most a few pieces at 450 ms a clip within its wait. A guest's turn in the middle makes it
/// Unknown; a guest's short reply leaves it Unverified.
#[test]
fn four_minutes_of_his_varied_speech_are_verified_and_a_guest_anywhere_is_not() {
    use std::time::Duration;
    let base = capture::host_now_ns() - 900 * S;
    let talk = long_talk(base, 25);
    let (onset, end) = extent_of(&talk);
    assert!(end - onset > 220 * S && end - onset < 300 * S, "{} s", (end - onset) / S);
    let (_t, mut a, mic, live) = rolling_rig(base, vec![], vec![]);
    let rest = roll_capture(&mut a, &mic, base, &talk, Duration::from_secs(10));
    live.delay.store(450, std::sync::atomic::Ordering::SeqCst);
    a.hooks.mic_voice.push_back(HIS);
    let took = roll_final(&mut a, &mic, &rest, &talk, 0.99);
    eprintln!("4 min talk, final at 450 ms a clip: {took:?}");
    let v = records(&a, "mic_voice");
    let last = v.last().unwrap();
    assert_eq!(last["voice"].as_str(), Some("toby"), "{last}");
    let asked = last["rolled"]["asked"].as_u64().unwrap();
    assert!(asked as usize <= super::mic_voice::SPANS_MAX && last["rolled"]["rolled"].as_u64() >= Some(40), "{last}");
    assert!(piece_voices(&a).iter().all(|p| p == "his"));
    assert!(took < super::mic_voice::parts_wait(asked as usize) + Duration::from_millis(400), "{took:?}");
    assert_eq!(outcomes(&a).len(), 1);
    clips_once(base, &live.started);
    let spans = super::mic_voice::speech_spans(&talk);
    let turn = spans.iter().skip(spans.len() / 2).find(|s| voiced_in_ms(s) >= 2_000).unwrap();
    let reply = spans.iter().skip(spans.len() / 2).find(|s| s.len() == 2).unwrap();
    for (guest, voice) in [(extent_of(turn), "unknown"), (extent_of(reply), "unverified")] {
        let (_t, mut a, mic, _live) = rolling_rig(base, vec![guest], vec![]);
        let rest = roll_capture(&mut a, &mic, base, &talk, Duration::from_secs(10));
        a.hooks.mic_voice.push_back(HIS);
        roll_final(&mut a, &mic, &rest, &talk, 0.99);
        assert_eq!(records(&a, "mic_voice").last().unwrap()["voice"].as_str(), Some(voice));
        assert_eq!(outcomes(&a), [("held_not_user".to_string(), None)]);
    }
}

/// Five minutes of his continuous speech (1001 words, 260 ms each, 40 ms apart, no pause), captured as live and taken
/// through the real final decision at 450 ms a clip: his line, sent once, every piece judged and encoded once, the
/// checks bounded (at most `ROLL_INFLIGHT` on the encoder and `ROLL_PIECES` kept at every poll, at most `SPANS_MAX`
/// asked at the final, none over the cap), decided within its wait. A guest's 4 s in the middle (148-152 s: gone from
/// the ring at the final, heard only during capture) makes it Unknown: held once, no wake, no room guest.
#[test]
fn five_minutes_of_his_continuous_speech_are_verified_and_a_guest_in_the_middle_is_not() {
    use std::time::Duration;
    let base = capture::host_now_ns() - 900 * S;
    let talk = words_at(base, &(0..1001u64).map(|i| (1_000 + i * 300, 1_000 + i * 300 + 260)).collect::<Vec<_>>());
    let (onset, end) = extent_of(&talk);
    assert!(end - onset >= 300 * S, "{} s", (end - onset) / S);
    assert_eq!(super::mic_voice::speech_spans(&talk).len(), 1, "continuous");
    let pieces = super::mic_voice::line_pieces(&talk).len() as u64;
    for (what, guests, voice) in [("his", vec![], "toby"), ("guest in the middle", vec![(base + 148_000 * MS, base + 152_000 * MS)], "unknown")] {
        let (_t, mut a, mic, live) = rolling_rig(base, guests, vec![]);
        let rest = roll_capture(&mut a, &mic, base, &talk, Duration::from_secs(10));
        live.delay.store(450, std::sync::atomic::Ordering::SeqCst);
        a.hooks.mic_voice.push_back(HIS);
        if voice != "toby" {
            a.hooks.mic_embedding.push_back(unit_embedding());
        }
        let took = roll_final(&mut a, &mic, &rest, &talk, 0.99);
        eprintln!("5 min continuous, {what}: decided in {took:?} at 450 ms a clip");
        let last = records(&a, "mic_voice").last().unwrap().clone();
        assert_eq!((last["voice"].as_str(), last["rolling"].as_bool()), (Some(voice), Some(true)), "{what}: {last}");
        let n = |k: &str| last["rolled"][k].as_u64().unwrap_or(0);
        let asked = n("asked");
        assert!(asked as usize <= super::mic_voice::SPANS_MAX && n("over") == 0, "{what}: {last}");
        assert_eq!(n("rolled") + n("pending") + asked + n("line"), pieces, "{what}: every piece judged: {last}");
        assert!(took < super::mic_voice::parts_wait(asked as usize) + Duration::from_millis(400), "{what}: {took:?}");
        assert!(a.mic_voices.rolling.get(&mic).is_none(), "{what}: nothing kept after the final");
        // Each piece encoded once: during capture or at the final (one the whole-line check judged is not asked again).
        assert_eq!(clips_once(base, &live.started) as u64, n("rolled") + n("pending") + asked, "{what}");
        if voice == "toby" {
            assert_eq!(last["reason"].as_str(), Some("scored"), "{last}");
            assert!(piece_voices(&a).iter().all(|p| p == "his"));
            let sent = outcomes(&a);
            assert_eq!((sent.len(), sent[0].0.as_str()), (1, "send"), "sent once: {sent:?}");
            assert!(records(&a, "agent_wake").len() <= 1, "never two wakes");
            assert_eq!(row(&a, talk[0].start_ns).0, "User");
        } else {
            assert_eq!(last["reason"].as_str(), Some("mixed"), "{last}");
            assert!(piece_voices(&a).iter().any(|p| p == "other"));
            assert_eq!(outcomes(&a), [("held_not_user".to_string(), None)], "held once");
            assert!(records(&a, "agent_wake").is_empty() && records(&a, "room_voice").is_empty());
            assert_eq!(row(&a, talk[0].start_ns).0, "Unknown");
        }
    }
}

/// Contention: another microphone's check holds the encoder for the first 1.5 s of the 00:51 capture; the pieces wait
/// their turn (never more than two on the encoder, the rest waiting for room) and catch up: his line. Held from the start
/// through the final, the final waits only its short wait (1.4 s), is never his, and leaves no work behind: once the
/// encoder is free, none of its pieces runs. A capture gap gives a line's queued pieces up the same way.
#[test]
fn rolling_checks_wait_behind_other_work_and_leave_none_behind() {
    use std::time::Duration;
    let base = capture::host_now_ns() - 600 * S;
    let line = measured_line(base, &LINE_0051);
    let (_t, mut a, mic, live) = rolling_rig(base, vec![], vec![]);
    let other = live.enc.identify(tagged(-1.)).unwrap();
    let go = live.go.clone();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1_500));
        go.send(()).unwrap();
    });
    let rest = roll_capture(&mut a, &mic, base, &line, Duration::from_secs(10));
    release.join().unwrap();
    assert!(other.recv_timeout(Duration::from_secs(5)).unwrap().is_ok());
    a.hooks.mic_voice.push_back(HIS);
    roll_final(&mut a, &mic, &rest, &line, 0.99);
    assert_eq!(records(&a, "mic_voice").last().unwrap()["voice"].as_str(), Some("toby"), "caught up");
    clips_once(base, &live.started);
    // Held through the final.
    let (_t, mut a, mic, live) = rolling_rig(base, vec![], vec![]);
    let other = live.enc.identify(tagged(-1.)).unwrap();
    let rest = roll_capture(&mut a, &mic, base, &line, Duration::from_millis(20));
    assert!(a.mic_voices.rolling.get(&mic).is_some_and(|r| r.in_flight() == super::mic_voice::ROLL_INFLIGHT && r.more));
    a.hooks.mic_voice.push_back(HIS);
    let took = roll_final(&mut a, &mic, &rest, &line, 0.99);
    let last = records(&a, "mic_voice").last().unwrap().clone();
    assert_eq!((last["voice"].as_str(), last["reason"].as_str()), (Some("unverified"), Some("span_unchecked")), "{last}");
    assert!(took < Duration::from_millis(2_000), "the short wait only: {took:?}");
    assert_eq!(outcomes(&a), [("held_not_user".to_string(), None)]);
    assert!(a.mic_voices.rolling.get(&mic).is_none(), "given up at the final");
    assert_eq!(live.started.try_iter().count(), 1, "only the other microphone's check ran");
    live.go.send(()).unwrap();
    assert!(other.recv_timeout(Duration::from_secs(5)).unwrap().is_ok());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(live.started.try_iter().count(), 0, "none of its pieces ran after the final");
    // A gap ends the line mid-capture: its queued pieces are given up too.
    let words = line_69s(base);
    let (_t, mut a, mic, live) = rolling_rig(base, vec![], vec![]);
    let other = live.enc.identify(tagged(-1.)).unwrap();
    roll_capture(&mut a, &mic, base, &words, Duration::from_millis(20));
    assert!(a.mic_voices.rolling.get(&mic).is_some_and(|r| r.in_flight() > 0));
    a.gap(&mic, words[words.len() - 1].end_ns + S, "test gap");
    assert!(a.mic_voices.rolling.get(&mic).is_none());
    assert_eq!(live.started.try_iter().count(), 1);
    live.go.send(()).unwrap();
    assert!(other.recv_timeout(Duration::from_secs(5)).unwrap().is_ok());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(live.started.try_iter().count(), 0, "none ran after the gap");
}

/// An early send's check and the final read the same answers: the early check asks only its own new tail, the final
/// only what is newer, and no audio is encoded twice. A correction at the final (the echo guard now leaving out a word in
/// a piece whose audio the ring no longer holds) never takes that piece's capture answer, which was of other audio:
/// unheld, never his. A new utterance on the microphone never sees the last one's answers.
#[test]
fn early_checks_finals_and_corrections_never_ask_twice_or_carry_stale_answers() {
    use std::time::Duration;
    let base = capture::host_now_ns() - 600 * S;
    let line = measured_line(base, &LINE_0051);
    let (_t, mut a, mic, live) = rolling_rig(base, vec![], vec![]);
    let rest = roll_capture(&mut a, &mic, base, &line, Duration::from_secs(10));
    a.hooks.mic_voice.extend([HIS, HIS]);
    let early = judge(&mut a, &mic, &line[..line.len() - 3], None);
    assert_eq!(early.voice, heimdall_voice::MicVoice::Owner, "{}", records(&a, "mic_voice").last().unwrap());
    roll_final(&mut a, &mic, &rest, &line, 0.99);
    assert_eq!(records(&a, "mic_voice").last().unwrap()["voice"].as_str(), Some("toby"));
    clips_once(base, &live.started);
    // The echo guard leaves out the 11th word at the final (0.99-10.3 s: gone from the ring).
    let (_t, mut a, mic, _live) = rolling_rig(base, vec![], vec![]);
    roll_capture(&mut a, &mic, base, &line, Duration::from_secs(10));
    let echo = echo_guard::Verdict { echo: (0..line.len()).map(|i| i == 10).collect(), reference: String::new() };
    a.hooks.mic_voice.push_back(HIS);
    let heard = judge(&mut a, &mic, &line, Some(&echo));
    assert_eq!((heard.voice, heard.reason), (heimdall_voice::MicVoice::Unverified, "unheld"), "{}", records(&a, "mic_voice").last().unwrap());
    // Another utterance's line (another start) never takes these answers: judged as never rolled, its speech the ring
    // no longer holds unheld.
    a.hooks.mic_voice.push_back(HIS);
    let other = judge(&mut a, &mic, &line[1..], None);
    let last = records(&a, "mic_voice").last().unwrap().clone();
    assert_eq!((other.voice, other.reason, last["rolling"].as_bool()), (heimdall_voice::MicVoice::Unverified, "unheld", Some(false)), "{last}");
    // Its final gives them all up.
    roll_final(&mut a, &mic, &[], &line, 0.);
    assert!(a.mic_voices.rolling.get(&mic).is_none(), "nothing kept after the final");
}

/// Bug note 2026-12-14T19-46-59: two people talking in turn on his one Mac microphone for over two minutes, in one line
/// (pauses of about a second between them, one quick 160 ms turn): every turn is heard on its own as it goes, so the
/// line is not his: labelled "Unknown" (no identity invented: never "Toby", never a numbered or named speaker), held, no
/// wake, and no room guest coded from the mixed audio.
#[test]
fn two_people_on_one_microphone_for_two_minutes_are_never_one_toby() {
    use std::time::Duration;
    let base = capture::host_now_ns() - 600 * S;
    let mut at = 1_000u64;
    let (mut words, mut guests) = (vec![], vec![]);
    for (i, n) in [24u64, 14, 30, 10, 26, 18, 22, 12, 28, 16, 20, 14, 24, 14, 30, 10, 26, 18].iter().enumerate() {
        let from = at;
        for _ in 0..*n {
            words.push((at, at + 250));
            at += 300;
        }
        if i % 2 == 1 {
            guests.push((base + from * MS, base + (at - 50) * MS));
        }
        at += if i == 4 { 110 } else { 1_050 };
    }
    let line = words_at(base, &words);
    assert!(extent_of(&line).1 - extent_of(&line).0 > 120 * S);
    let (_t, mut a, mic, _live) = rolling_rig(base, guests, vec![]);
    let rest = roll_capture(&mut a, &mic, base, &line, Duration::from_secs(10));
    a.hooks.mic_voice.push_back(HIS);
    a.hooks.mic_embedding.push_back(unit_embedding());
    roll_final(&mut a, &mic, &rest, &line, 0.99);
    let last = records(&a, "mic_voice").last().unwrap().clone();
    assert_eq!((last["voice"].as_str(), last["reason"].as_str()), (Some("unknown"), Some("mixed")), "{last}");
    assert!(piece_voices(&a).iter().filter(|p| *p == "other").count() >= 9, "{:?}", piece_voices(&a));
    assert_eq!(row(&a, line[0].start_ns).0, "Unknown");
    assert_eq!(outcomes(&a), [("held_not_user".to_string(), None)]);
    assert!(records(&a, "agent_wake").is_empty() && records(&a, "room_voice").is_empty());
}

/// The 15 Dec lines rolled as they were spoken: the 44 s and 69 s lines verified on every piece, no cap to run into;
/// the 73 s line's 0.875 s fragment checked on its own audio: his at the short-audio bar verifies it, a guest's leaves
/// it unverified, never promoted by his voice around it.
#[test]
fn the_44_69_and_73_s_lines_rolled_are_judged_on_every_piece() {
    use std::time::Duration;
    let base = capture::host_now_ns() - 600 * S;
    let ms = |t: u64| base + t * MS;
    for (what, line, guests, voice) in [
        ("44 s", measured_line(base, &LINE_44S), vec![], "toby"),
        ("69 s", line_69s(base), vec![], "toby"),
        ("73 s", measured_line(base, &LINE_73S), vec![], "toby"),
        ("73 s, a guest's fragment", measured_line(base, &LINE_73S), vec![(ms(24_955), ms(26_000))], "unverified"),
    ] {
        let (_t, mut a, mic, live) = rolling_rig(base, guests, vec![]);
        let rest = roll_capture(&mut a, &mic, base, &line, Duration::from_secs(10));
        a.hooks.mic_voice.push_back(HIS);
        roll_final(&mut a, &mic, &rest, &line, 0.99);
        let v = records(&a, "mic_voice");
        let last = v.last().unwrap();
        assert_eq!((last["voice"].as_str(), last["rolling"].as_bool()), (Some(voice), Some(true)), "{what}: {last}");
        assert_eq!(last["rolled"]["over"].as_u64(), Some(0), "{what}");
        if voice == "toby" {
            assert!(piece_voices(&a).iter().all(|p| p == "his"), "{what}");
        } else {
            assert_eq!(last["reason"].as_str(), Some("span_unclear"), "{what}");
        }
        clips_once(base, &live.started);
    }
}

// ---- Review 15 Dec: a cold helper never spends a piece's tries; a miss is asked again only after its backoff; the
// echo guard's correction at the final moves no other piece; a lone word too short to embed stays a doubt. ----

/// A rolling check's retries: never at once; a cold helper's skip waits 1, 2 then 4 s and never spends a try; four
/// skips or three failures and it is asked no more; audio too short to embed is never asked again.
#[test]
fn a_missed_rolling_check_is_asked_again_only_after_its_backoff() {
    use super::mic_voice::{roll_retry_after, ROLL_SKIPS, ROLL_TRIES};
    use heimdall_voice::Miss::{Cold, Error, Estimate, TooShort, Unavailable};
    use std::time::Duration;
    let ms = Duration::from_millis;
    assert_eq!((1..=ROLL_SKIPS).map(|k| roll_retry_after(Cold, k, 0)).collect::<Vec<_>>(), [Some(ms(1_000)), Some(ms(2_000)), Some(ms(4_000)), None]);
    assert_eq!((1..=ROLL_SKIPS).map(|k| roll_retry_after(Estimate, k, 0)).collect::<Vec<_>>(), [Some(ms(250)), Some(ms(500)), Some(ms(1_000)), None]);
    assert_eq!((1..=ROLL_TRIES).map(|k| roll_retry_after(Error, 0, k)).collect::<Vec<_>>(), [Some(ms(250)), Some(ms(500)), None]);
    assert_eq!(roll_retry_after(Cold, 1, ROLL_TRIES - 1), Some(ms(4_000)), "a skip never spends a try: asked again, later");
    assert_eq!(roll_retry_after(Unavailable, ROLL_SKIPS - 1, ROLL_TRIES), None);
    assert_eq!(roll_retry_after(TooShort, 0, 0), None);
    for skips in 0..=ROLL_SKIPS {
        for tries in 1..=ROLL_TRIES {
            assert!(roll_retry_after(Error, skips, tries).is_none_or(|d| d >= ms(250) && d <= ms(4_000)), "{skips} {tries}");
        }
    }
}

/// The bundled helper as it fails live: up at the line's start, it dies on the first clip it is given (an error, after
/// which `Helper::embed` rests it), so the pieces after it find it cold; a warm brings it back after 300 ms (`revive`),
/// or never. A whole-line request starts it, as `Helper::embed` does. It counts the warms it got once dead, and every
/// time the encoder asked whether it is up (`looked`: once for each part taken off its queue while still wanted, once
/// more for each request it started).
struct Downed {
    up: std::sync::Arc<std::sync::atomic::AtomicBool>,
    warms: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    looked: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    died: bool,
    revive: bool,
    started: crossbeam_channel::Sender<Vec<f32>>,
}
impl heimdall_voice::Embedder for Downed {
    fn embed(&mut self, audio: &[f32]) -> anyhow::Result<speakers::embedding::Embedding> {
        use std::sync::atomic::Ordering::SeqCst;
        if !self.died {
            self.died = true;
            self.up.store(false, SeqCst);
            anyhow::bail!("helper died");
        }
        self.up.store(true, SeqCst);
        let _ = self.started.send(audio.to_vec());
        Ok(unit_embedding())
    }
    fn warm(&mut self) {
        use std::sync::atomic::Ordering::SeqCst;
        if !self.died {
            return;
        }
        self.warms.fetch_add(1, SeqCst);
        if self.revive {
            std::thread::sleep(std::time::Duration::from_millis(300));
            self.up.store(true, SeqCst);
        }
    }
    fn up(&self) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        self.looked.fetch_add(1, SeqCst);
        self.up.load(SeqCst)
    }
    fn rest(&mut self) {}
}
/// A `Downed` helper's handles.
struct Down {
    up: std::sync::Arc<std::sync::atomic::AtomicBool>,
    warms: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    looked: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    started: crossbeam_channel::Receiver<Vec<f32>>,
}
/// `rolling_rig` with a `Downed` helper behind the real encoder.
fn downed_rig(base: u64, revive: bool) -> (tempfile::TempDir, Pipeline, String, Down) {
    use std::sync::{atomic::{AtomicBool, AtomicUsize}, Arc};
    let (t, mut a, mic) = identified(base);
    a.heimdall_voice.user.enrol(unit_embedding(), 1);
    a.hooks.user_samples.push_back(unit_embedding());
    let (tx, started) = crossbeam_channel::unbounded();
    let (up, warms, looked) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let helper = Downed { up: up.clone(), warms: warms.clone(), looked: looked.clone(), died: false, revive, started: tx };
    a.heimdall_voice.encoder = Some(Arc::new(heimdall_voice::Encoder::serve(move || Some(helper))));
    (t, a, mic, Down { up, warms, looked, started })
}

/// The helper dies on the 00:51 line's first piece and the pieces after it find it cold. The first cold answer warms
/// it at once, and every piece waits out its backoff (250 ms after a failure, 1 s after a cold skip) instead of being
/// asked again at once: no piece spends more than one try or skip, all 24 pieces asked during capture are heard, and
/// the line is his. A helper that never comes back is asked about each piece at most twice in 1.5 s of arriving audio
/// (never at once again, no loop on the encoder); the line stays unverified, and once it is final nothing of it is
/// queued: with the helper up again, none of its pieces runs or is even looked at.
#[test]
fn a_cold_helper_is_warmed_at_once_and_never_spends_a_pieces_tries() {
    use std::sync::atomic::Ordering::SeqCst;
    use std::time::{Duration, Instant};
    let base = capture::host_now_ns() - 600 * S;
    let line = measured_line(base, &LINE_0051);
    let (_t, mut a, mic, down) = downed_rig(base, true);
    let rest = roll_capture(&mut a, &mic, base, &line, Duration::from_secs(10));
    let r = a.mic_voices.rolling.get(&mic).unwrap();
    let heard = r.pieces.iter().filter(|p| matches!(p.state, super::mic_voice::RollState::Heard(_))).count();
    assert_eq!(heard, 24, "every piece heard once the helper was back");
    assert!(r.pieces.iter().all(|p| p.tries <= 1 && p.skips <= 1), "no piece asked again before the helper was warmed");
    assert!(r.pieces.iter().any(|p| p.tries == 1) && r.pieces.iter().any(|p| p.skips == 1), "the helper died, then was found cold");
    assert!(down.warms.load(SeqCst) >= 1, "warmed once found cold");
    a.hooks.mic_voice.push_back(HIS);
    roll_final(&mut a, &mic, &rest, &line, 0.99);
    let last = records(&a, "mic_voice").last().unwrap().clone();
    assert_eq!((last["voice"].as_str(), last["rolled"]["rolled"].as_u64(), last["rolled"]["over"].as_u64()), (Some("toby"), Some(24), Some(0)), "{last}");
    assert_eq!(outcomes(&a).len(), 1);
    // Never back up.
    let (_t, mut a, mic, down) = downed_rig(base, false);
    let rest = roll_capture(&mut a, &mic, base, &line, Duration::from_millis(20));
    let began = Instant::now();
    while began.elapsed() < Duration::from_millis(1_500) {
        a.mic_voice_roll_poll(&mic);
        let r = a.mic_voices.rolling.get(&mic).unwrap();
        assert!(r.in_flight() <= super::mic_voice::ROLL_INFLIGHT);
        std::thread::sleep(Duration::from_millis(1));
    }
    let r = a.mic_voices.rolling.get(&mic).unwrap();
    assert!(r.pieces.iter().all(|p| p.tries + p.skips <= 2), "at most twice each in 1.5 s");
    let asks: usize = r.pieces.iter().map(|p| usize::from(p.tries + p.skips)).sum();
    assert!(asks >= r.pieces.len().min(2), "{asks}");
    assert!(down.looked.load(SeqCst) <= asks + 1 + super::mic_voice::ROLL_INFLIGHT, "{} parts looked at for {asks} asks", down.looked.load(SeqCst));
    assert!(down.warms.load(SeqCst) >= 1, "warmed once found cold");
    a.hooks.mic_voice.push_back(HIS);
    roll_final(&mut a, &mic, &rest, &line, 0.99);
    let last = records(&a, "mic_voice").last().unwrap().clone();
    assert_eq!(last["voice"].as_str(), Some("unverified"), "{last}");
    assert_eq!(outcomes(&a), [("held_not_user".to_string(), None)]);
    assert!(a.mic_voices.rolling.get(&mic).is_none(), "given up at the final");
    std::thread::sleep(Duration::from_millis(100));
    let looked = down.looked.load(SeqCst);
    let _ = down.started.try_iter().count();
    down.up.store(true, SeqCst);
    for _ in 0..50 {
        a.mic_voice_roll_poll(&mic);
        std::thread::sleep(Duration::from_millis(6));
    }
    assert_eq!(down.started.try_iter().count(), 0, "none of its pieces ran after the final");
    assert_eq!(down.looked.load(SeqCst), looked, "nothing of it was queued after the final");
}

/// The echo guard leaves out a word at the final of five minutes of his continuous speech: the first word of the piece
/// that starts at 217 s (the ring holds from 211.4 s at the final), its audio taken by the capture's check for someone
/// else's (Heimdall's echo heard back). The pieces keep the boundaries its capture asked on, so only that piece is asked
/// again, on its kept words' audio (from the next word on, none of the echo's), and never takes its capture's answer;
/// every other piece keeps its own: his line, nothing past the cap. Cut again after the echo guard (before), each of
/// the 14 pieces from 217 s on moved by a word, so none matched what its capture heard, and 8 were past the cap. Left
/// out inside a piece, the word's audio is in no clip asked.
#[test]
fn an_echo_word_left_out_at_the_final_moves_no_other_piece() {
    use std::time::Duration;
    let base = capture::host_now_ns() - 900 * S;
    let talk = words_at(base, &(0..1001u64).map(|i| (1_000 + i * 300, 1_000 + i * 300 + 260)).collect::<Vec<_>>());
    let pieces = super::mic_voice::line_pieces(&talk).len() as u64;
    assert!(super::mic_voice::line_pieces(&talk).iter().any(|p| p[0].start_ns == talk[720].start_ns), "a piece starts at word 720");
    for (what, out, guests) in [("a piece's first word", 720usize, vec![(talk[720].start_ns, talk[720].end_ns)]), ("inside a piece", 725, vec![])] {
        let (_t, mut a, mic, live) = rolling_rig(base, guests, vec![]);
        roll_capture(&mut a, &mic, base, &talk, Duration::from_secs(10));
        let heard = a.mic_voices.rolling.get(&mic).map_or(0, |r| r.pieces.iter().filter(|p| matches!(p.state, super::mic_voice::RollState::Heard(_))).count()) as u64;
        let during: Vec<Vec<f32>> = live.started.try_iter().collect();
        let echo = echo_guard::Verdict { echo: (0..talk.len()).map(|i| i == out).collect(), reference: String::new() };
        a.hooks.mic_voice.push_back(HIS);
        let voice = judge(&mut a, &mic, &talk, Some(&echo));
        let last = records(&a, "mic_voice").last().unwrap().clone();
        assert_eq!((voice.voice, voice.reason, last["rolling"].as_bool()), (heimdall_voice::MicVoice::Owner, "scored", Some(true)), "{what}: {last}");
        let n = |k: &str| last["rolled"][k].as_u64().unwrap_or(0);
        assert_eq!(n("rolled") + n("pending") + n("asked") + n("line"), pieces, "{what}: every piece judged, cut as its capture cut it: {last}");
        assert!(n("over") == 0 && n("asked") <= pieces - heard + 1 && n("rolled") + n("line") + 1 >= heard, "{what}: only the echo's piece asked again: {last}");
        let cut: Vec<&serde_json::Value> = last["rolled"]["pieces"].as_array().unwrap().iter().filter(|p| p.get("echo_words").is_some()).collect();
        assert_eq!((cut.len(), cut[0]["how"].as_str(), cut[0]["voice"].as_str()), (1, Some("asked"), Some("his")), "{what}: {last}");
        // The final's clips: none holds an instant of the echo word, and none was encoded during capture.
        let (x, y) = (talk[out].start_ns, talk[out].end_ns);
        let after: Vec<Vec<f32>> = live.started.try_iter().filter(|c| c[0] >= 0.).collect();
        assert_eq!(after.len() as u64, n("asked"), "{what}");
        for c in &after {
            assert!(c.iter().all(|v| { let t = timeline_at(base, *v); t < x || t + MARK * 62_500 > y }), "{what}: a clip holds the echo word");
            assert!(!during.contains(c), "{what}: encoded twice");
        }
    }
}

/// A word under half a second on its own between pauses, in a rolled line his on every other piece: too short to
/// embed, it is never his on its neighbours' voice. Held at the final it is a fragment, gone from the ring it is unheld:
/// the line is Unverified either way, held as not his.
#[test]
fn a_lone_word_under_half_a_second_leaves_a_rolled_line_unverified() {
    use std::time::Duration;
    let base = capture::host_now_ns() - 600 * S;
    let run = |from: u64, n: u64| (0..n).map(move |i| (from + i * 300, from + i * 300 + 260));
    for (what, before, reason) in [("held at the final", 300u64, "fragment"), ("gone from the ring", 60, "unheld")] {
        let lone = 1_000 + before * 300 + 1_500;
        let mut at: Vec<(u64, u64)> = run(1_000, before).collect();
        at.push((lone, lone + 450));
        at.extend(run(lone + 2_000, 400 - before));
        let line = words_at(base, &at);
        let spans = super::mic_voice::speech_spans(&line);
        assert_eq!((spans.len(), spans[1].len()), (3, 1), "{what}: a lone word between pauses");
        let (_t, mut a, mic, _live) = rolling_rig(base, vec![], vec![]);
        let rest = roll_capture(&mut a, &mic, base, &line, Duration::from_secs(10));
        a.hooks.mic_voice.push_back(HIS);
        roll_final(&mut a, &mic, &rest, &line, 0.99);
        let last = records(&a, "mic_voice").last().unwrap().clone();
        assert_eq!((last["voice"].as_str(), last["reason"].as_str(), last["rolling"].as_bool()), (Some("unverified"), Some(reason), Some(true)), "{what}: {last}");
        assert_eq!(mic_display_labels(&a), ["User", "Unverified", "User"], "{what}");
        let voices = piece_voices(&a);
        assert_eq!(voices.iter().map(String::as_str).filter(|v| *v != "his").collect::<Vec<_>>(), [reason], "{what}: only the lone word in doubt: {voices:?}");
        assert_eq!(outcomes(&a), [("held_not_user".to_string(), None)], "{what}");
        assert_eq!(row(&a, line[0].start_ns).0, "Unverified", "{what}");
    }
}

#[test]
fn two_200ms_interjections_never_authorize_a_rolled_line() {
    use std::time::Duration;
    let base = capture::host_now_ns() - 600 * S;
    let run = |from: u64, n: u64| (0..n).map(move |i| (from + i * 300, from + i * 300 + 260));
    // Two 200 ms fragments stay unverified even when their combined duration is under half a second.
    for (what, before, reason) in [("held at the final", 300u64, "fragment"), ("gone from the ring", 60, "unheld")] {
        let lone = 1_000 + before * 300 + 1_500;
        let mut at: Vec<(u64, u64)> = run(1_000, before).collect();
        at.push((lone, lone + 200));
        at.push((lone + 1_500, lone + 1_700));
        at.extend(run(lone + 3_500, 400 - before));
        let line = words_at(base, &at);
        let spans = super::mic_voice::speech_spans(&line);
        assert_eq!((spans.len(), spans[1].len(), spans[2].len()), (4, 1, 1), "{what}: two lone words between pauses");
        let (_t, mut a, mic, _live) = rolling_rig(base, vec![], vec![]);
        let rest = roll_capture(&mut a, &mic, base, &line, Duration::from_secs(10));
        a.hooks.mic_voice.push_back(HIS);
        roll_final(&mut a, &mic, &rest, &line, 0.99);
        let last = records(&a, "mic_voice").last().unwrap().clone();
        assert_eq!((last["voice"].as_str(), last["reason"].as_str(), last["rolling"].as_bool()), (Some("unverified"), Some(reason), Some(true)), "{what}: {last}");
        assert_eq!(mic_display_labels(&a), ["User", "Unverified", "User"], "{what}");
        let voices = piece_voices(&a);
        assert_eq!(voices.iter().map(String::as_str).filter(|v| *v != "his").collect::<Vec<_>>(), [reason, reason], "{what}: only the lone words in doubt: {voices:?}");
        assert_eq!(outcomes(&a), [("held_not_user".to_string(), None)], "{what}");
        assert_eq!(row(&a, line[0].start_ns).0, "Unverified", "{what}");
    }
}

// ---- 15 Dec: how long a rolled line takes from its final to the decision and to the agent's first response ----

/// `rolling_rig` on the built-in agent: the same identified print, ring and live encoder path (`line_encoder`), but on
/// `rig(true)` (the fixture Pi through the real supervisor) instead of `rig(false)`, whose dry run has no agent to
/// dispatch to. `rolling_rig` builds on `identified`, which fixes `rig(false)`, so it cannot be reused as is.
fn rolling_agent_rig(origin: u64, guests: Vec<(u64, u64)>) -> (tempfile::TempDir, Pipeline, String, Live) {
    let (t, mut a, mic) = rig(true);
    a.hooks.voice_identity = true;
    a.audio.insert(mic.clone(), marked_ring(origin, 30));
    a.heimdall_voice.user.enrol(unit_embedding(), 1);
    a.hooks.user_samples.push_back(unit_embedding());
    let live = line_encoder(origin, guests, vec![]);
    a.heimdall_voice.encoder = Some(live.enc.clone());
    (t, a, mic, live)
}
/// Every evidence record of `kind` with the host time it was written at.
fn stamped(a: &Pipeline, kind: &str) -> Vec<(u64, serde_json::Value)> {
    a.index.evidence.records().unwrap().into_iter().filter(|r| r.kind == kind).map(|r| (r.host_ns, r.payload)).collect()
}

/// The 00:51 line rolled as it was spoken, then its final taken through the real decision and dispatched to the
/// fixture Pi (the real supervisor and agent adapter; only the model behind them is the fixture's), with the time from
/// the final to the decision and to the agent's first response measured and printed. His line: one decision (d1's
/// send), one wake, one prompt sent, and the fixture's reply attributed after it. A guest in its middle (70-74 s, gone
/// from the ring at the final, heard only during capture): Unknown, held once, nothing dispatched, so no response.
///
/// Synthetic: the word times (`LINE_0051`), the scores (d1's 0.99 and the whole-line `HIS` from hooks; each piece's
/// embedding from `line_encoder`, which pauses its fixed 5 ms a clip as `rolling_rig` does), and the agent (the fixture
/// Pi answers at once, with no model call). Real: the pipeline's rolling checks, verdict, decision, the supervisor's
/// wake and the adapter's send. Times are the pipeline's own: the final's `listen` call (wall time), the decision's
/// `latency_ms` (admission to decision, written by the send worker), and the host time stamped on the `agent_send` and
/// `agent_reply` records. No playback or speech: the response is the fixture's first assistant event, not audio.
#[test]
#[cfg_attr(feature = "relay-only", ignore = "drives the built-in agent (the fake Pi); Heimdall T3 has none")]
fn the_00_51_line_rolled_is_decided_and_answered_in_time_and_a_mixed_one_is_never_dispatched() {
    use std::time::{Duration, Instant};
    let base = capture::host_now_ns() - 600 * S;
    let line = measured_line(base, &LINE_0051);
    let ms = |ns: u64| ns as f64 / 1e6;
    let prompts = |a: &Pipeline| stamped(a, "agent_send").into_iter().filter(|(_, r)| r["query"] == true).collect::<Vec<_>>();
    // An assistant reply event from the fixture: its message's end or the turn's completion.
    let replies = |a: &Pipeline| {
        stamped(a, "agent_reply").into_iter().filter(|(_, r)| (r["event"]["type"] == "message_end" && r["event"]["message"]["role"] == "assistant") || r["event"]["kind"] == "complete").collect::<Vec<_>>()
    };

    // His line.
    let (_t, mut a, mic, live) = rolling_agent_rig(base, vec![]);
    let rest = roll_capture(&mut a, &mic, base, &line, Duration::from_secs(10));
    assert!(outcomes(&a).is_empty() && prompts(&a).is_empty(), "nothing decided or sent during capture");
    a.hooks.mic_voice.push_back(HIS);
    let took = roll_final(&mut a, &mic, &rest, &line, 0.99);
    let final_at = capture::host_now_ns() - took.as_nanos() as u64;
    let last = records(&a, "mic_voice").last().unwrap().clone();
    assert_eq!((last["voice"].as_str(), last["reason"].as_str(), last["rolling"].as_bool()), (Some("toby"), Some("scored"), Some(true)), "{last}");
    let decisions = records(&a, "send_decision");
    assert_eq!(outcomes(&a), [("send".to_string(), Some("d1".to_string()))], "one decision, d1's send");
    let decided_ms = decisions[0]["latency_ms"].as_f64().expect("the decision records its latency_ms");
    a.test_agent().barrier().unwrap();
    assert_eq!(records(&a, "agent_wake").len(), 1, "one wake");
    let sent = prompts(&a);
    assert_eq!(sent.len(), 1, "dispatched once");
    let began = Instant::now();
    while replies(&a).is_empty() {
        assert!(began.elapsed() < Duration::from_secs(15), "no response from the fixture agent");
        std::thread::sleep(Duration::from_millis(5));
    }
    let first = replies(&a)[0].0;
    assert!(first >= sent[0].0, "the response follows the dispatch");
    eprintln!(
        "00:51 line rolled, his: final call {:.1} ms (admission to decision {decided_ms:.1} ms), final to dispatch {:.1} ms, final to first response {:.1} ms",
        took.as_secs_f64() * 1e3, ms(sent[0].0 - final_at), ms(first - final_at),
    );
    assert!(took < Duration::from_millis(3_000), "the final's wait is 2.6 s: {took:?}");
    assert!(decided_ms <= took.as_secs_f64() * 1e3, "the decision is made within the final's call");
    assert!(first - final_at < 15 * S, "{} ms", ms(first - final_at));
    assert_eq!(prompts(&a).len(), 1, "still dispatched once");
    assert_eq!(records(&a, "agent_wake").len(), 1, "still one wake");
    clips_once(base, &live.started);

    // A guest in the middle: mixed, held once, never dispatched, so nothing answers.
    let (_t, mut a, mic, live) = rolling_agent_rig(base, vec![(base + 70_000 * MS, base + 74_000 * MS)]);
    let rest = roll_capture(&mut a, &mic, base, &line, Duration::from_secs(10));
    a.hooks.mic_voice.push_back(HIS);
    a.hooks.mic_embedding.push_back(unit_embedding());
    let took = roll_final(&mut a, &mic, &rest, &line, 0.99);
    let last = records(&a, "mic_voice").last().unwrap().clone();
    assert_eq!((last["voice"].as_str(), last["reason"].as_str()), (Some("unknown"), Some("mixed")), "{last}");
    assert_eq!(outcomes(&a), [("held_not_user".to_string(), None)], "held once");
    let decided_ms = records(&a, "send_decision")[0]["latency_ms"].as_f64().expect("the decision records its latency_ms");
    // The supervisor's queue has passed everything the final gave it: a dispatch would be on record by now.
    a.test_agent().barrier().unwrap();
    eprintln!("00:51 line rolled, a guest in the middle: final call {:.1} ms (admission to decision {decided_ms:.1} ms), not dispatched", took.as_secs_f64() * 1e3);
    assert!(took < Duration::from_millis(3_000), "{took:?}");
    assert!(records(&a, "agent_wake").is_empty() && prompts(&a).is_empty(), "never dispatched");
    assert!(replies(&a).is_empty(), "no response");
    assert!(records(&a, "room_voice").is_empty(), "no room guest from the mixed audio");
    assert_eq!(row(&a, line[0].start_ns).0, "Unknown");
    clips_once(base, &live.started);
}

// ---- Review 15 Dec (`rolled_doubt`, mic_voice.rs): an early send verified a long rolled line on what was said by then;
// the final's whole-line check judges only six seconds, so however it ends (late, no answer, unclear) the line is judged
// on its pieces, and speech no check heard, or a piece not clearly his, undoes that verification. ----

/// The open utterance's line id on `mic`: the id an early send verifies.
fn open_line_id(a: &Pipeline, mic: &str) -> String {
    format!("{}:{}", a.session.file_name().unwrap().to_string_lossy(), a.active[mic].id)
}

/// The 00:51 line rolled as it was spoken, an early send having verified it (stood in for by its one effect,
/// `note_verified` on the open line's id, as in mic_label_tests.rs): its last pieces, after the last commit, were never
/// heard during capture. A final whose whole-line check is late or has no answer (the encoder failed, busy or down at
/// the final, so those pieces get none either) leaves that speech unchecked: `span_unchecked`, the early verification
/// undone, shown "Unverified", held, never sent. An unclear whole-line check (0.47) is no plain doubt either: a guest in
/// its last 1.8 s makes it someone else's (`mixed`, Unknown), and an overlap scoring 0.47 on a long piece in its middle
/// (heard during capture) is `span_unclear`, late or not, his whole-line verdict or not.
/// Every piece his keeps the early verification on a late final, as does a short line that never rolled: one decision
/// a line, never a second send.
#[test]
fn a_rolled_lines_early_verification_never_outlives_its_unchecked_or_unclear_speech() {
    use heimdall_voice::MicVoice::Owner;
    use std::time::Duration;
    let base = capture::host_now_ns() - 600 * S;
    let line = measured_line(base, &LINE_0051);
    let ms = |t: u64| base + t * MS;
    let overlap = vec![(ms(70_000), ms(74_000))];
    let tail_guest = vec![(ms(151_912), ms(154_240))];
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Whole { Late, NoAnswer, Unclear, His }
    // (case, guests, overlap in a long piece, the encoder there at the final, the whole-line check, the final's voice
    // and reason on record (none when late), still verified, its label)
    type Case = (&'static str, Vec<(u64, u64)>, Vec<(u64, u64)>, bool, Whole, Option<(&'static str, &'static str)>, bool, &'static str);
    let cases: [Case; 7] = [
        ("late, tail unchecked", vec![], vec![], false, Whole::Late, None, false, "Unverified"),
        ("no answer, tail unchecked", vec![], vec![], false, Whole::NoAnswer, Some(("unverified", "span_unchecked")), false, "Unverified"),
        ("unclear, guest in the tail", tail_guest.clone(), vec![], true, Whole::Unclear, Some(("unknown", "mixed")), false, "Unknown"),
        ("unclear, overlap in a long piece", vec![], overlap.clone(), true, Whole::Unclear, Some(("unverified", "span_unclear")), false, "Unverified"),
        ("late, overlap in a long piece", vec![], overlap.clone(), true, Whole::Late, None, false, "Unverified"),
        ("his, overlap in a long piece", vec![], overlap.clone(), true, Whole::His, Some(("unverified", "span_unclear")), false, "Unverified"),
        ("late, every piece his", vec![], vec![], true, Whole::Late, None, true, "User"),
    ];
    let enc = |guests: Vec<(u64, u64)>, unclear: Vec<(u64, u64)>| line_encoder_with(base, move |hit| {
        if hit(guests.as_slice()) { other_embedding() } else if hit(unclear.as_slice()) { voice_at(0.47) } else { unit_embedding() }
    });
    for (case, guests, unclear, encoder, whole, recorded, verified, label) in cases {
        let prepare = |a: &mut Pipeline| {
            if !encoder { a.heimdall_voice.encoder = None; }
            match whole {
                Whole::Late => a.mic_voices.probe.late = 1,
                Whole::NoAnswer => {}
                Whole::Unclear => a.hooks.mic_voice.push_back(UNCLEAR),
                Whole::His => a.hooks.mic_voice.push_back(HIS),
            }
        };
        // The verdict alone, on the same capture (a late final leaves no record).
        let (_t, mut a, mic, _live) = rolling_rig_on(base, enc(guests.clone(), unclear.clone()));
        roll_capture(&mut a, &mic, base, &line, Duration::from_secs(10));
        prepare(&mut a);
        let heard = judge(&mut a, &mic, &line, None);
        let want = match (recorded, verified) {
            (Some((_, reason)), _) => reason,
            (None, true) => "late",
            (None, false) if unclear.is_empty() => "span_unchecked",
            (None, false) => "span_unclear",
        };
        assert_eq!(heard.reason, want, "{case}: {:?} {}", heard.voice, records(&a, "mic_voice").last().map_or(serde_json::Value::Null, |r| r.clone()));
        assert!(heard.voice != Owner, "{case}: never his on a doubted piece or a missing whole-line answer");
        assert_eq!(super::mic_label::span_doubt(heard.reason), !verified, "{case}: a span doubt unless every piece is his");
        // End to end: the early send's verification, then the final.
        let (_t, mut a, mic, live) = rolling_rig_on(base, enc(guests, unclear));
        let rest = roll_capture(&mut a, &mic, base, &line, Duration::from_secs(10));
        let id = open_line_id(&a, &mic);
        a.note_verified(&id);
        assert!(a.voice_verified(&id) && a.toby_line(&mic, &id), "{case}: the early send's authority");
        prepare(&mut a);
        roll_final(&mut a, &mic, &rest, &line, 0.99);
        if let Some((voice, reason)) = recorded {
            let last = records(&a, "mic_voice").last().unwrap().clone();
            assert_eq!((last["voice"].as_str(), last["reason"].as_str(), last["rolling"].as_bool()), (Some(voice), Some(reason), Some(true)), "{case}: {last}");
        }
        assert_eq!(a.voice_verified(&id), verified, "{case}: verification after the final");
        assert_eq!(a.toby_line(&mic, &id), verified, "{case}: Heimdall's authority");
        assert_eq!(row(&a, line[0].start_ns).0, label, "{case}");
        let decided = outcomes(&a);
        assert_eq!(decided.len(), 1, "{case}: one decision: {decided:?}");
        assert!(records(&a, "agent_wake").len() <= 1, "{case}: never two wakes");
        if !verified {
            assert_eq!(decided, [("held_not_user".to_string(), None)], "{case}: held, never sent");
            assert!(records(&a, "agent_wake").is_empty() && records(&a, "room_voice").is_empty(), "{case}");
        }
        assert!(a.mic_voices.rolling.get(&mic).is_none(), "{case}: nothing kept after the final");
        if encoder { clips_once(base, &live.started); }
    }
    // A short line that never rolled, its final late: the plain doubt keeps the early verification, as before.
    let control = measured_line(base, &LINE_0051_CONTROL);
    let (_t, mut a, mic, _live) = rolling_rig(base, vec![], vec![]);
    let (onset, end) = extent_of(&control);
    a.audio.insert(mic.clone(), timeline(base, base, base + 10 * S));
    a.listen(ListenEvent::SpeechStart { source: mic.clone(), host_time_ns: onset }).unwrap();
    a.listen(ListenEvent::SpeechEnd { source: mic.clone(), host_time_ns: end }).unwrap();
    let id = open_line_id(&a, &mic);
    a.note_verified(&id);
    a.mic_voices.probe.late = 1;
    a.hooks.send.push_back(0.99);
    let text = listen::Transcript::from_words(control.clone()).text;
    a.listen(ListenEvent::FinalUtterance { source: mic.clone(), text, start_ns: onset, end_ns: end, words: control.clone(), forced: false, end_of_turn_probability: 0.96 }).unwrap();
    assert!(records(&a, "mic_voice").is_empty(), "late: no verdict on record, never rolled");
    assert!(a.voice_verified(&id), "the short line keeps its early verification");
    assert_eq!(row(&a, control[0].start_ns).0, "User");
    assert_eq!(outcomes(&a).len(), 1, "one decision");
    assert!(records(&a, "agent_wake").len() <= 1, "never two wakes");
}


#[test]
fn rolled_overflow_rechecks_only_missing_pieces_and_keeps_guest_veto() {
    use heimdall_voice::MicVoice::{Owner, Unknown, Unverified};
    let base = capture::host_now_ns() - 600 * S;
    let line = joined(&(0..10).map(|i| run(base, 1000 + 4000 * i, 8)).collect::<Vec<_>>());
    for (guests, expected) in [(vec![], Owner), (vec![(base + 37 * S, base + 39 * S)], Unknown)] {
        let (_t, mut a, mic, _live) = rolling_rig(base, guests, vec![]);
        roll_capture(&mut a, &mic, base, &line, std::time::Duration::from_secs(10));
        // Reproduce a capture with only its first piece answered at the early check.
        a.mic_voices.rolling.get_mut(&mic).unwrap().pieces.truncate(1);
        a.hooks.mic_voice.push_back(HIS);
        let early = judge(&mut a, &mic, &line, None);
        assert_eq!((early.voice, early.reason), (Unverified, "span_over"));
        let final_check = judge(&mut a, &mic, &line, None);
        assert_eq!(final_check.voice, expected);
        let checks = records(&a, "mic_voice");
        assert_eq!(checks.last().unwrap()["rolled"]["over"], 0);
    }
}

#[test]
fn dec17_isolated_wake_never_promotes_a_guest_or_an_unclear_voice() {
    // Both positive and negative queued predictions must remain unused for excluded voices.
    for (score, send, expected) in [(HIS, 0., "send"), (OTHER, 0., "held_not_user"), (UNCLEAR, 0., "held_not_user"),
                                    (OTHER, 1., "held_not_user"), (UNCLEAR, 1., "held_not_user")] {
        let (_t, mut a, mic) = rig(false);
        a.hooks.voice_identity = true;
        a.hooks.mic_voice.push_back(score);
        turn(&mut a, &mic, 10 * S, "Hi my toll.", Detect::Final, 0, Some(send), 2 * S, |_| {});
        let got = outcomes(&a);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, expected, "score={score:?} send={send}");
        if score != HIS {
            assert_eq!(got[0].1, None);
            assert_eq!(a.hooks.send.front(), Some(&send));
            assert_eq!(records(&a, "send_decision")[0]["inference_skipped"], true);
        }
    }
}

fn mic_display_labels(a: &Pipeline) -> Vec<String> {
    let updates = a.hooks.ui.lock().unwrap();
    updates.iter().rev().find_map(|update| match update {
        ui::UiUpdate::TranscriptRuns { lines, .. } => Some(lines.iter()
            .map(|line| line.label.as_ref().unwrap().speaker.clone()).collect()),
        ui::UiUpdate::Transcript(line) if line.is_final => Some(vec![line.label.as_ref().unwrap().speaker.clone()]),
        _ => None,
    }).unwrap_or_default()
}

#[test]
fn mic_display_quick_turn_keeps_one_anonymous_archive_and_no_authority() {
    let base = capture::host_now_ns() - 200 * S;
    let (_t, mut a, mic) = identified(base);
    let words = quick_turn(base, 16);
    a.hooks.mic_voice.extend([OTHER, OTHER, HIS]);
    let ring = AudioRing { start: base, samples: vec![0.02; (30 * S / 62500) as usize].into() };
    final_on(&mut a, &mic, Some(ring), &words, 0.99);
    assert_eq!(mic_display_labels(&a), ["Unknown", "User"]);
    let rows = a.index.utterances_between(base, base + 30 * S).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["speaker"], "Unknown");
    let archived: Vec<Word> = serde_json::from_value(rows[0]["words"].clone()).unwrap();
    assert_eq!(serde_json::to_value(archived).unwrap(), serde_json::to_value(&words).unwrap());
    assert_eq!(outcomes(&a), [("held_not_user".to_string(), None)]);
    assert!(records(&a, "room_voice").is_empty());
}

#[test]
fn mic_display_uses_final_words_and_never_extends_a_checked_window() {
    let base = capture::host_now_ns() - 200 * S;
    let (_t, mut a, mic) = identified(base);
    let mut words = joined(&[run(base, 0, 20), run(base, 7300, 15)]);
    a.hooks.mic_voice.extend([HIS, OTHER]);
    let heard = judge(&mut a, &mic, &words, None);
    words[0].text = "revised".into();
    words[19].end_ns += 1;
    let runs = heard.display_runs(&words).unwrap();
    assert_eq!(runs.iter().map(|r| r.speaker.as_str()).collect::<Vec<_>>(), ["User", "Unverified", "Unknown"]);
    assert_eq!(runs[1].words.len(), 1);
    let restored: Vec<_> = runs.into_iter().flat_map(|r| r.words).collect();
    assert_eq!(serde_json::to_value(restored).unwrap(), serde_json::to_value(&words).unwrap());
    words.push(words[0].clone());
    let runs = heard.display_runs(&words).unwrap();
    assert_eq!(runs.first().unwrap().speaker, "Unverified");
    assert_eq!(runs.last().unwrap().speaker, "Unverified");
    assert_eq!(runs[1].speaker, "User");
    assert_eq!(runs[1].words.len(), 18);
    assert_eq!(runs.iter().map(|r| r.words.len()).sum::<usize>(), words.len());
}

#[test]
fn rolled_unclear_does_not_hide_unchecked_guest_or_grant_owner() {
    use heimdall_voice::MicVoice::{Unknown, Unverified};
    let base = capture::host_now_ns() - 600 * S;
    let line = joined(&(0..10).map(|i| run(base, 1000 + 4000 * i, 8)).collect::<Vec<_>>());
    for guest in [false, true] {
        let live = line_encoder_with(base, move |hit| {
            if hit(&[(base + S, base + 3 * S)]) { voice_at(0.47) }
            else if guest && hit(&[(base + 37 * S, base + 39 * S)]) { other_embedding() }
            else { unit_embedding() }
        });
        let (_t, mut a, mic, _live) = rolling_rig_on(base, live);
        roll_capture(&mut a, &mic, base, &line, std::time::Duration::from_secs(10));
        a.mic_voices.rolling.get_mut(&mic).unwrap().pieces.truncate(1);
        a.hooks.mic_voice.push_back(HIS);
        let early = judge(&mut a, &mic, &line, None);
        assert_eq!((early.voice, early.reason), (Unverified, "span_unclear"));
        let last = judge(&mut a, &mic, &line, None);
        assert_eq!((last.voice, last.reason), if guest { (Unknown, "mixed") } else { (Unverified, "span_unclear") });
        let checks = records(&a, "mic_voice");
        assert_eq!(checks.last().unwrap()["rolled"]["over"], 0);
        assert!(!last.codable && last.embedding.is_none());
    }
}

#[test]
fn pooled_doubt_can_show_independently_verified_speech_but_never_authorizes() {
    let base=capture::host_now_ns()-200*S;
    let (_t,mut a,mic)=identified(base);
    let words=joined(&[run(base,0,8),run(base,3600,8)]);
    a.hooks.mic_voice.extend([UNCLEAR,HIS,OTHER]);
    let h=judge(&mut a,&mic,&words,None);
    assert_eq!((h.voice,h.reason),(heimdall_voice::MicVoice::Unknown,"mixed"));
    a.note_verified("u");
    a.final_doubts_early_verdict("u",Some(&h),false);
    assert!(!a.voice_verified("u"));
    let runs=h.display_runs(&words).expect("independent windows should survive the aggregate veto");
    assert_eq!(runs.iter().map(|r|r.speaker.as_str()).collect::<Vec<_>>(),["User","Unknown"]);
}

#[test]
fn dec16_greeting_keeps_the_weak_tail_and_the_mixed_veto() {
    let base=capture::host_now_ns()-200*S;
    let (_t,mut a,mic)=identified(base);
    // Actual relative token timings and rounded confidences, with synthetic text.
    let mut words=words_at(base,&[(0,385),(565,625),(785,1105),(1105,1345),(1265,1345),
        (1505,1905),(2121,2145),(2145,2385),(2385,2865),(3935,6465)]);
    for (w,c) in words.iter_mut().zip([0.995,0.427,0.918,0.967,0.952,1.,0.999,0.998,1.,0.606]) {
        w.confidence=c;
    }
    a.hooks.mic_voice.extend([HIS,HIS,OTHER]);
    let h=judge(&mut a,&mic,&words,None);
    assert_eq!(h.voice,heimdall_voice::MicVoice::Unknown);
    assert!(!a.voice_verified("u"));
    let runs=h.display_runs(&words).expect("independent windows should survive the aggregate veto");
    assert_eq!(runs[0].words.len(),9);
    assert_eq!(runs[0].speaker,"User");
    assert_eq!(runs[1].speaker,"Unverified");
    assert_eq!(runs[1].words.len(),1);
}

#[test]
fn replay_measured_non_owner_scores_through_wake_routing() {
    // Measured Dec 20. AMI guest windows, then Mini renders and the
    // assistant-positive track from microphone playback on Dec 14.
    for (user,assistant,is_self) in [
        (0.0531,0.2262,false),(0.06218,0.2504,false),(0.09083,0.25028,false),(-0.06297,0.20095,false),
        (0.11568,0.84789,true),(0.17254,0.83532,true),(0.18653,0.81435,true),(0.2360,0.5655,true),
    ] {
        let (_t,mut a,mic)=rig(false);
        let base=capture::host_now_ns()-60*S;
        a.hooks.mic_voice.push_back((Some(user),Some(assistant)));
        let id=mic_line(&mut a,&mic,base,"Heimdall,@1000-1400 check@1400-1700 the@1700-1800 build@1800-2200 and@2300-2500 tests.@2500-3000",0.99);
        if is_self {
            assert_eq!(row(&a,id),("Heimdall".into(),"archive_only".into()));
            assert!(outcomes(&a).is_empty());
        } else {
            assert_eq!(outcomes(&a),[("held_not_user".to_string(),None)]);
        }
    }
}

#[test]
fn invalid_self_comparison_cannot_verify_the_owner() {
    use heimdall_voice::{mic_verdict,MicVoice,Scores};
    let scores=Scores{user:Some(0.9),heimdall:Some(("invalid".into(),f32::NAN)),room:None};
    assert_eq!(mic_verdict(&scores,true,false),MicVoice::Unverified);
    assert_eq!(mic_verdict(&scores,true,true),MicVoice::Unknown);
}

#[test]
fn short_greeting_requires_its_own_strong_match_for_display_only() {
    let base=capture::host_now_ns()-200*S;
    let (_t,mut a,mic)=identified(base);
    let words=words_at(base,&[(1000,1600),(3200,3900)]);
    a.hooks.mic_voice.extend([UNCLEAR,HIS,(Some(0.573),Some(0.1))]);
    let h=judge(&mut a,&mic,&words,None);
    assert_eq!(h.voice,heimdall_voice::MicVoice::Unverified);
    assert!(!h.codable && h.embedding.is_none() && !a.voice_verified("u"));
    let runs=h.display_runs(&words).unwrap();
    assert_eq!(runs[0].speaker,"User");
    assert_eq!(runs[1].speaker,"Unverified");
}

#[test]
fn archived_playback_discord_and_unidentified_windows_never_score_as_owner() {
    use heimdall_voice::{mic_verdict,MicVoice,Scores};
    // Five Dec 14 microphone playback rows, two gap-free Discord windows,
    // and two anonymous mic windows. Labels are proxies, not ground truth.
    for (i,(user,other)) in [(0.21233,0.76988),(0.17370,0.68243),(0.17222,0.67678),
        (0.54609,0.38935),(0.20451,0.81813),(0.28565,0.11273),(0.27057,0.13628),
        (0.29694,0.11645),(0.19526,0.17091)].into_iter().enumerate() {
        let s=Scores{user:Some(user),heimdall:Some(("fixture".into(),other)),room:None};
        let v=mic_verdict(&s,true,i<5);
        assert_ne!(v,MicVoice::Owner);
        if i<5 && i!=3 {assert_eq!(v,MicVoice::Heimdall);}
        else {assert_eq!(v,MicVoice::Unknown);}
    }
}

#[test]
fn dec14_windows_question_after_the_overlap_probe_needs_its_own_verdict() {
    // Session 178. Exact relative word times (ms), synthetic tokens and injected
    // scores. The question begins well after the six-second overlap probe.
    for (tail, expected) in [(OTHER, "mixed"), (UNCLEAR, "span_unclear"), (HIS, "scored")] {
        let base = capture::host_now_ns() - 200*S;
        let (_t, mut a, mic) = identified(base);
        let words = words_at(base, &[
            (0,305),(305,1105),(1435,1585),(1585,1905),(1905,1985),(2120,2305),
            (2305,2625),(2690,3105),(3105,4465),(4793,4945),(5105,5505),(5505,6065),
            (7098,7665),(7665,7985),(8320,8705),(8705,9105),(9105,10145),
            (13489,13597),(13597,13665),(13745,14305),(14545,15825),(16709,16785),
            (16785,16945),(16945,17345),(17515,17585),(17665,17745),(17745,19025),
        ]);
        // The 884 ms pause in the ten-word question now divides it into
        // four and six words. Both must be checked, even if they agree.
        a.hooks.mic_voice.extend([HIS,HIS,tail,tail]);
        let h = judge(&mut a,&mic,&words,None);
        assert_eq!(h.reason,expected);
        assert!(a.hooks.mic_voice.is_empty());
        a.note_verified("u");
        a.final_doubts_early_verdict("u",Some(&h),false);
        assert_eq!(a.voice_verified("u"),expected=="scored");
        if expected != "scored" {
            let runs = h.display_runs(&words).unwrap();
            assert_eq!(runs.iter().map(|r|r.words.len()).sum::<usize>(),27);
            let question = runs.last().unwrap();
            assert_eq!(question.words.len(),10);
            assert_ne!(question.speaker,"User");
        }
    }
}

#[test]
fn dec22_preroll_prefetch_hits_and_reuses_line_answer_without_reembed() {
    // Bug 1 + Bug 5 regression: engine.rs sets SpeechStart up to 1,000 ms before the first voiced word.
    // `trim_leading_silence` anchors `pending_clip_start` to voiced speech so `mic_voice` hits the
    // prefetched embedding (instead of discarding it at 400 ms slack) and populates `line_answer` so
    // `mic_voice_spans` reuses it without re-embedding.
    let base = capture::host_now_ns() - 200 * S;
    let (_t, mut a, mic) = identified(base);
    // 1.0 s of silence followed by 3.0 s of speech.
    let mut pcm = vec![0.0f32; 16_000];
    pcm.extend(vec![0.12f32; 3 * 16_000]);
    let (trimmed_start, trimmed) = mic_voice::trim_leading_silence(&pcm, base);
    assert!(
        trimmed_start >= base + 900_000_000 && trimmed_start <= base + 1_000_000_000,
        "expected leading silence trimmed near 1 s, got {} ms",
        (trimmed_start - base) / 1_000_000
    );
    assert!(trimmed.len() >= 3 * 16_000);

    // Simulate prefetch stored with utterance start = base, trimmed clip_start = base + 968 ms, end = base + 4 s.
    let words = words_at(base, &[(1000, 1800), (1900, 2600), (2700, 3900)]);
    let (_tx, rx) = crossbeam_channel::bounded(1);
    a.mic_voices.pending.insert(mic.clone(), (base, base + 4 * S, rx));
    a.mic_voices.pending_clip_start.insert(mic.clone(), trimmed_start);
    a.hooks.mic_voice.push_back(HIS);
    let h = a.mic_voice(&mic, "u_preroll", base, base + 4 * S, &words, None);
    assert_eq!(h.voice, heimdall_voice::MicVoice::Owner);
    assert!(
        a.mic_voices.probe.asked.last().unwrap().1,
        "prefetch must HIT even when utterance start includes 1,000 ms of pre-roll silence"
    );
    assert!(
        a.mic_voices.probe.spans.is_empty(),
        "accepted prefetch must not force redundant synchronous span re-embedding"
    );
}

#[test]
fn shared_mic_checks_each_short_turn_even_when_the_pooled_voice_is_clear() {
    use heimdall_voice::MicVoice;
    for (pooled, parts, labels) in [
        (HIS, [HIS, OTHER, HIS], ["User", "Unknown", "User"]),
        (OTHER, [OTHER, HIS, OTHER], ["Unknown", "User", "Unknown"]),
        (UNCLEAR, [HIS, OTHER, HIS], ["User", "Unknown", "User"]),
    ] {
        let base = capture::host_now_ns() - 200 * S;
        let (_t, mut a, mic) = identified(base);
        let words = words_at(base, &[(0, 800), (800, 1600), (2000, 3600), (4000, 5600)]);
        assert_eq!(mic_voice::line_pieces(&words).len(), 3);
        assert_eq!(mic_voice::stable_pieces(&words).len(), 2);
        a.hooks.mic_voice.push_back(pooled);
        a.hooks.mic_voice.extend(parts);
        let heard = judge(&mut a, &mic, &words, None);
        assert_eq!((heard.voice, heard.reason), (MicVoice::Unknown, "mixed"));
        assert!(!heard.codable && heard.embedding.is_none());
        let runs = heard.display_runs(&words).unwrap();
        assert_eq!(runs.iter().map(|r| r.speaker.as_str()).collect::<Vec<_>>(), labels);
        a.note_verified("u");
        a.final_doubts_early_verdict("u", Some(&heard), false);
        assert!(!a.voice_verified("u"));
    }
}

#[test]
fn short_standalone_and_short_span_require_the_same_strong_match() {
    // Ultra-short (<0.8 s) standalone and span clips still require USER_MIN (0.60).
    for timing in [vec![(1000, 1650)], vec![(1000, 2800), (4000, 4650)]] {
        let base = capture::host_now_ns() - 200 * S;
        let (_t, mut a, mic) = identified(base);
        if timing.len() == 2 {
            a.hooks.mic_voice.extend([HIS, HIS]);
        }
        a.hooks.mic_voice.push_back((Some(0.573), Some(0.1)));
        let heard = judge(&mut a, &mic, &words_at(base, &timing), None);
        assert_eq!(heard.voice, heimdall_voice::MicVoice::Unverified);
        a.note_verified("u");
        a.final_doubts_early_verdict("u", Some(&heard), false);
        assert!(!a.voice_verified("u"));
    }
    // Normal short sentences (0.8-1.5 s) at speaking level when Heimdall is silent verify at MIC_USER_MIN (0.51)
    // (Dec 28 regression: "Not so much noise." 1.43 s u=0.580, "It's so dumb." 1.33 s u=0.552).
    for (dur_ms, score) in [(1430, 0.580), (1330, 0.552), (1002, 0.518)] {
        let base = capture::host_now_ns() - 200 * S;
        let (_t, mut a, mic) = identified(base);
        a.hooks.mic_voice.push_back((Some(score), Some(0.20)));
        let heard = judge(&mut a, &mic, &words_at(base, &[(1000, 1000 + dur_ms)]), None);
        assert_eq!(heard.voice, heimdall_voice::MicVoice::Owner, "dur={dur_ms}ms score={score}");
    }
}

#[test]
fn dec28_stretched_trailing_silence_is_trimmed_and_never_marks_owner_unknown() {
    // Reproduces Dec 28 21:29:01 ("know." 2.80 s) & 21:59:22 ("so." 2.50 s): 200 ms of speech followed by 2.5 s of
    // dead trailing silence must be trimmed by trim_trailing_silence so the clip cannot fake reliable=true or trigger
    // a false Unknown ("mixed") verdict on the user's own speech.
    let mut pcm = vec![0.05f32; 3_200]; // 200 ms of speaking-level audio
    pcm.extend(vec![0.0002f32; 40_000]); // 2.5 s of dead trailing silence
    let trimmed = mic_voice::trim_trailing_silence(&pcm);
    assert!(trimmed.len() < heimdall_voice::MIC_MIN_SAMPLES, "200 ms speech + 2.5 s silence trims under 0.5 s: len={}", trimmed.len());
    // Uniformly quiet distant speech (< SPEECH_RMS * 0.5) is never trimmed away.
    let quiet = vec![0.003f32; 32_000];
    assert_eq!(mic_voice::trim_trailing_silence(&quiet).len(), quiet.len());

    // End-to-end: 3 s user speech + 0.6 s pause + stretched 2.8 s final word containing only 200 ms of audio + silence.
    let base = capture::host_now_ns() - 200 * S;
    let (_t, mut a, mic) = identified(base);
    let mut samples = vec![0.0002f32; (10 * S / 62_500) as usize];
    for s in &mut samples[0..(3 * S / 62_500) as usize] { *s = 0.05; }
    let tail_start = (3_600 * MS / 62_500) as usize;
    for s in &mut samples[tail_start..tail_start + 3_200] { *s = 0.05; }
    a.audio.insert(mic.clone(), AudioRing { start: base, samples: samples.into() });
    let words = words_at(base, &[(0, 1500), (1500, 3000), (3600, 6400)]);
    a.hooks.mic_voice.extend([HIS, HIS]);
    let heard = judge(&mut a, &mic, &words, None);
    assert_eq!((heard.voice, heard.reason), (heimdall_voice::MicVoice::Unverified, "fragment"));
    let runs = heard.display_runs(&words).unwrap();
    assert_eq!(runs[0].speaker, "User");
    assert_eq!(runs[1].speaker, "Unverified");
    assert!(heard.embedding.is_none() && !heard.codable);
}

#[test]
fn owner_modes_survive_repetition_and_shared_mic_guest_cannot_replace_them() {
    use heimdall_voice::{Support, UserVoice, USER_MAX_SAMPLES};
    let mut u = UserVoice::default();
    let mac = "MacBook Pro Microphone";
    let pods = "AirPods Pro";
    u.enrol(unit_embedding(), 1);
    assert!(u.identify(2));
    for n in 0..10 {
        assert!(!u.misfit(voice_at(0.40), 3 + n, mac));
    }
    assert!(u.devices.is_empty());
    for n in 0..3 {
        u.misfit(voice_at(0.35), 20 + n, pods);
    }
    assert!(u.similarity_on(&voice_at(0.35), pods).unwrap() > 0.99);
    assert!(u.similarity_on(&voice_at(0.35), mac).unwrap() < 0.4);
    for n in 0..10 {
        assert!(!u.misfit(voice_at(0.80), 30 + n, pods));
    }
    assert!(u.similarity_on(&voice_at(0.35), pods).unwrap() > 0.99);
    for c in [0.61, 0.62] {
        assert!(u.add_on(voice_at(c), 45, mac, Support::Voice));
    }
    for n in 0..40 {
        assert!(u.add_on(unit_embedding(), 50 + n, mac, Support::Voice));
    }
    assert_eq!(u.embeddings.len(), USER_MAX_SAMPLES);
    let path = tempfile::tempdir().unwrap();
    let file = path.path().join("user-voice.json");
    u.save(&file).unwrap();
    let loaded = UserVoice::load(&file);
    assert!(loaded.similarity_on(&voice_at(0.45), mac).unwrap() > 0.90);
    assert!(loaded.similarity_on(&unit_embedding(), mac).unwrap() > 0.99);
}

#[test]
fn a_mixed_revision_discards_the_early_adaptation_candidate() {
    let base = capture::host_now_ns() - 200 * S;
    let (_t, mut a, mic) = identified(base);
    let line = words_at(base, &[(1000, 3000), (3400, 5400)]);
    a.hooks.mic_voice.extend([HIS, HIS, HIS, OTHER]);
    a.hooks.mic_embedding.extend([unit_embedding(), unit_embedding()]);
    let early = judge(&mut a, &mic, &line[..1], None);
    assert!(early.codable && early.embedding.is_some());
    let revised = judge(&mut a, &mic, &line, None);
    assert_eq!(revised.reason, "mixed");
    assert!(a.take_voice_sample(&mic, "u").is_none());
}

#[test]
fn dec16_long_monologue_retains_the_tail_with_bounded_concurrency() {
    let base = capture::host_now_ns() - 1200 * S;
    let line = joined(&(0..172).map(|i| run(base, 1000 + 4000 * i, 8)).collect::<Vec<_>>());
    let (_t, mut a, mic, _live) = rolling_rig(base, vec![], vec![]);
    roll_capture(&mut a, &mic, base, &line, std::time::Duration::from_secs(20));
    a.hooks.mic_voice.push_back(HIS);
    let heard = judge(&mut a, &mic, &line, None);
    assert_eq!(heard.voice, heimdall_voice::MicVoice::Owner);
    let voices = piece_voices(&a);
    assert_eq!(voices.len(), 172);
    assert!(voices.iter().all(|voice| voice == "his"));
}

#[test]
fn named_guest_veto_never_enables_listening() {
    use heimdall_voice::{RoomPrints, State};
    use mic_voice::SpanVoice;
    let mut store = EnrollmentStore::default();
    store.enroll("Guest", voice_at(0.65)).unwrap();
    let mut state = State::new(Default::default(), None, None);
    state.user.enrol(unit_embedding(), 1);
    let mut room = RoomPrints::of(&store);
    room.min = Some(0.46);
    *state.room.lock().unwrap() = room;
    let query = voice_at(0.65);
    let mic = state.mic_scores_on(&query, "MacBook Pro Microphone");
    assert!(mic.user.unwrap() >= heimdall_voice::MIC_USER_MIN);
    assert_eq!(mic_voice::piece_voice(&mic, 2 * S, 0.02, false), SpanVoice::Other);
    assert_eq!(mic_voice::piece_voice(&mic, S, 0.02, false), SpanVoice::Unclear);
    assert!(state.scores_on(&query, "").room.is_none());
}

#[test]
fn noisy_preroll_trim_and_speculative_words_eliminate_sync_encode() {
    // Real microphone pre-roll carries room noise (~0.006 RMS > old SPEECH_RMS*0.5=0.00475)
    // and occasional clicks, which caused the old trim_leading_silence to stop at offset 0 and miss
    // PREFETCH_SLACK_NS=400ms on ~100% of live turns.
    let base = capture::host_now_ns() - 200 * S;
    let mut pcm = vec![0.006f32; 16_000]; // 1.0 s ambient pre-roll above old 0.00475 bar
    // Single 32 ms click at 160 ms must not anchor clip_start early.
    for s in &mut pcm[2560..3072] {
        *s = 0.014;
    }
    pcm.extend(vec![0.09f32; 2 * 16_000]); // 2.0 s of voiced speech
    let (trimmed_start, trimmed) = mic_voice::trim_leading_silence(&pcm, base);
    assert!(
        trimmed_start >= base + 900_000_000 && trimmed_start <= base + 1_000_000_000,
        "adaptive noise-floor trim must skip noisy 1 s pre-roll and click, got {} ms",
        (trimmed_start - base) / 1_000_000
    );
    assert!(trimmed.len() >= 2 * 16_000);

    // End-to-end live encoder overlap: SpeculativeWords starts exact word-aligned prefetch + multi-span
    // prefetch during silence (~64 ms), SpeechEnd does not clobber it, and FinalUtterance hits with
    // zero fresh encode wait and zero extra encoder calls.
    let (_t, mut a, mic, live) = rolling_rig(base, vec![], vec![]);
    live.delay.store(60, std::sync::atomic::Ordering::SeqCst);
    // Two spans separated by a >1.2 s pause (both >= 1.5 s) plus 1 s pre-roll before the first word.
    let words = words_at(base, &[(1000, 2800), (4500, 6400)]);
    let utt_start = base;
    let utt_end = base + 6500 * 1_000_000;
    a.audio.insert(mic.clone(), timeline(base, utt_start, utt_end + S));
    a.replay = false;
    a.primary_reported = true;
    if let Some(capture::SourceKind::InputDevice { uid, .. }) = a.sources.get(&mic).map(|s| &s.kind) {
        a.effective_primary_uid = Some(uid.clone());
    }
    a.listen(ListenEvent::SpeechStart { source: mic.clone(), host_time_ns: utt_start }).unwrap();
    // SpeculativeWords arrives at 64 ms silence -> kicks off whole-line + second-span prefetches in parallel.
    a.listen(ListenEvent::SpeculativeWords { source: mic.clone(), start_ns: utt_start, words: words.clone() }).unwrap();
    assert!(
        a.mic_voices.pending_exact_words.get(&mic).copied().unwrap_or(false),
        "SpeculativeWords must record an exact word-aligned prefetch"
    );
    assert_eq!(
        a.mic_voices.pending_clip_start.get(&mic).copied(),
        Some(words[0].start_ns),
        "SpeculativeWords must anchor clip_start bit-for-bit to first_word.start_ns"
    );
    assert!(
        !a.mic_voices.pending_spans.is_empty(),
        "SpeculativeWords on a multi-span utterance must pre-submit non-main span checks"
    );
    // SpeechEnd arriving right after must NOT clobber the exact word-aligned prefetch.
    a.listen(ListenEvent::SpeechEnd { source: mic.clone(), host_time_ns: utt_end }).unwrap();
    assert!(
        a.mic_voices.pending_exact_words.get(&mic).copied().unwrap_or(false),
        "SpeechEnd must preserve the exact word-aligned prefetch"
    );
    // Simulate SmartTurn waiting ~240 ms while the encoder finishes whole-line + both spans (3 × 60 ms = 180 ms) in parallel.
    std::thread::sleep(std::time::Duration::from_millis(240));
    let prefetched_clips = live.started.try_iter().count();
    assert_eq!(
        prefetched_clips, 3,
        "expected whole-line + both individual span clips to run during silence, got {prefetched_clips}"
    );
    a.hooks.mic_voice.push_back(HIS);
    let before_judge = std::time::Instant::now();
    let heard = a.mic_voice(&mic, "u_spec_overlap", utt_start, utt_end, &words, None);
    let elapsed_ms = before_judge.elapsed().as_millis();
    assert_eq!(heard.voice, heimdall_voice::MicVoice::Owner);
    assert!(
        a.mic_voices.probe.asked.last().unwrap().1,
        "judge_mic_voice must HIT the exact word-aligned prefetch"
    );
    assert!(
        elapsed_ms < 50,
        "FinalUtterance mic_voice must complete immediately from prefetched whole+span answers (took {elapsed_ms} ms vs 120 ms synchronous)"
    );
    assert_eq!(
        live.started.try_iter().count(),
        0,
        "must not re-encode whole line or span synchronously at FinalUtterance"
    );
    a.mic_voice_roll_end(&mic);
    assert!(a.mic_voices.pending_spans.is_empty(), "mic_voice_roll_end must clear pending spans");
}

fn start_speculative_check(a: &mut Pipeline, mic: &str, start: u64) {
    a.replay = false;
    a.primary_reported = true;
    if let Some(capture::SourceKind::InputDevice { uid, .. }) = a.sources.get(mic).map(|s| &s.kind) {
        a.effective_primary_uid = Some(uid.clone());
    }
    a.listen(ListenEvent::SpeechStart { source: mic.into(), host_time_ns: start }).unwrap();
}

#[test]
fn stretched_short_audio_never_uses_an_oversized_prefetch() {
    let base = capture::host_now_ns() - 200 * S;
    for exact in [false, true] {
        for duration in [200usize, 650] {
            let (_t, mut a, mic) = printed(base, base, 3);
            let (encoder, started) = fake_encoder(|_| Ok(unit_embedding()));
            a.heimdall_voice.encoder = Some(encoder);
            let words = words_at(base, &[(0, 1200)]);
            let mut samples = vec![0.0002; 32_000];
            samples[..duration * 16].fill(0.08);
            a.audio.insert(mic.clone(), AudioRing { start: base, samples: samples.into() });
            start_speculative_check(&mut a, &mic, base);
            if exact {
                a.mic_voice_prefetch_words(&mic, base, &words);
            } else {
                a.mic_voice_prefetch(&mic, base + 1200 * MS);
            }
            if duration == 200 {
                assert!(!a.mic_voices.pending.contains_key(&mic));
                // Even a previous covering answer cannot rescue a too-short final clip.
                a.mic_voices.pending.insert(mic.clone(), (base, base + 1200 * MS, crossbeam_channel::bounded(1).1));
            } else {
                let clip = started.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
                assert!((10_400..12_800).contains(&clip.len()));
            }
            a.mic_voices.probe.audio_checked = true;
            a.hooks.mic_voice.push_back((Some(0.56), Some(0.1)));
            let h = judge(&mut a, &mic, &words, None);
            assert_eq!(h.voice, heimdall_voice::MicVoice::Unverified);
            assert_eq!(a.mic_voices.probe.asked.last().unwrap().1, duration == 650);
            assert!(started.is_empty());
        }
    }
}

#[test]
fn speculative_spans_trim_stretched_audio_before_encoding_and_reuse() {
    let base = capture::host_now_ns() - 200 * S;
    for duration in [200usize, 650] {
        let (_t, mut a, mic) = printed(base, base, 6);
        let (encoder, started) = fake_encoder(|c| Ok(if c.len() < 16_000 { voice_at(0.56) } else { unit_embedding() }));
        a.heimdall_voice.encoder = Some(encoder);
        let words = words_at(base, &[(0, 2000), (3200, 4400)]);
        let mut samples = vec![0.0002; 96_000];
        samples[..32_000].fill(0.08);
        samples[51_200..51_200 + duration * 16].fill(0.08);
        a.audio.insert(mic.clone(), AudioRing { start: base, samples: samples.into() });
        start_speculative_check(&mut a, &mic, base);
        a.mic_voice_prefetch_words(&mic, base, &words);
        assert_eq!(a.mic_voices.pending_spans.len(), if duration == 200 { 1 } else { 2 });
        a.hooks.mic_voice.push_back(HIS);
        let h = judge(&mut a, &mic, &words, None);
        assert_eq!(h.voice, heimdall_voice::MicVoice::Unverified);
        assert_eq!(h.reason, if duration == 200 { "fragment" } else { "span_unclear" });
        let mut lengths: Vec<_> = started.try_iter().map(|c| c.len()).collect();
        lengths.sort_unstable();
        assert_eq!(lengths.len(), if duration == 200 { 2 } else { 3 });
        assert!(lengths.last().copied().unwrap() < 64_000);
        if duration == 650 { assert!((10_400..12_800).contains(&lengths[0])); }
    }
}

#[test]
fn rolling_pending_and_cached_keep_the_trimmed_short_audio_bar() {
    let base = capture::host_now_ns() - 200 * S;
    for cached in [false, true] {
        let (_t, mut a, mic) = printed(base, base, 6);
        let (encoder, started) = fake_encoder(|c| Ok(if c.len() < 16_000 { voice_at(0.56) } else { unit_embedding() }));
        a.heimdall_voice.encoder = Some(encoder);
        let words = words_at(base, &[(0, 1200), (2400, 4400)]);
        let mut samples = vec![0.0002; 96_000];
        samples[..10_400].fill(0.08);
        samples[38_400..70_400].fill(0.08);
        a.audio.insert(mic.clone(), AudioRing { start: base, samples: samples.into() });
        start_speculative_check(&mut a, &mic, base);
        a.active.get_mut(&mic).unwrap().prefix = words.clone();
        a.mic_voice_roll(&mic);
        if cached { roll_settle(&mut a, &mic, std::time::Duration::from_secs(2)); }
        a.hooks.mic_voice.push_back(HIS);
        let h = judge(&mut a, &mic, &words, None);
        assert_eq!((h.voice, h.reason), (heimdall_voice::MicVoice::Unverified, "span_unclear"));
        assert_eq!(piece_voices(&a), ["unclear", "his"]);
        let first = &records(&a, "mic_voice")[0]["rolled"]["pieces"][0];
        assert_eq!(first["how"], if cached { "rolled" } else { "pending" });
        assert!(first["voiced_s"].as_f64().unwrap() < 0.8);
        assert_eq!(started.try_iter().count(), 2);
    }
}

#[test]
fn forced_final_retries_expired_speculative_parts_within_six_part_budget() {
    use std::time::{Duration, Instant};
    let base = capture::host_now_ns() - 200 * S;
    let words = line_69s(base);
    let start = words[0].start_ns;
    let (_t, mut a, mic) = printed(base, base, 90);
    // Slow first encode followed by warm 400 ms checks.
    let mut cold = true;
    let (encoder, started) = fake_encoder(move |_| {
        std::thread::sleep(Duration::from_millis(if cold { 850 } else { 400 }));
        cold = false;
        Ok(unit_embedding())
    });
    a.heimdall_voice.encoder = Some(encoder);
    start_speculative_check(&mut a, &mic, start);
    a.mic_voice_prefetch_words(&mic, start, &words);
    assert_eq!(a.mic_voices.pending_spans.len(), 6);
    // A forced endpoint arrives after the 1.4 s speculation budget expired.
    std::thread::sleep(Duration::from_millis(1550));
    let before = started.try_iter().count();
    assert!((1..7).contains(&before));
    a.hooks.mic_voice.push_back(HIS);
    let began = Instant::now();
    let h = judge(&mut a, &mic, &words, None);
    assert_eq!(h.voice, heimdall_voice::MicVoice::Owner);
    assert!(began.elapsed() < Duration::from_millis(3700));
    assert_eq!(check_voices(&a), ["his"; 6]);
    assert_eq!(before + started.try_iter().count(), 7, "only parts skipped by the encoder are retried");
}

#[test]
fn a_trimmed_first_half_cannot_inherit_the_verified_second_half() {
    let base = capture::host_now_ns() - 200 * S;
    let (_t, mut a, mic) = identified(base);
    let words = words_at(base, &[(0, 3000), (3000, 6000)]);
    let mut samples = vec![0.08; 96_000];
    samples[3200..48_000].fill(0.0002);
    a.audio.insert(mic.clone(), AudioRing { start: base, samples: samples.into() });
    a.hooks.mic_voice.extend([HIS, HIS]);
    let h = judge(&mut a, &mic, &words, None);
    assert_eq!((h.voice, h.reason), (heimdall_voice::MicVoice::Unverified, "fragment"));
    let runs = h.display_runs(&words).unwrap();
    assert_eq!(runs[0].speaker, "Unverified");
    assert_eq!(runs[1].speaker, "User");
}

// Only private editions run the sleep-gated indexer. Keep all speech cases in both builds.
fn expected_revocations(private_count: usize) -> usize {
    if cfg!(feature = "public") { 0 } else { private_count }
}
