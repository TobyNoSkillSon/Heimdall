//! Live bug, 14 Dec (mic_label.rs): one Mac microphone, two people. A separate 160 ms line got no verdict (`too_short`)
//! after his print had identified him, and was archived, shown and given to the agent's context as "Toby". Once his
//! print has identified him, only a line it verified shows as his on that microphone: in the transcript (partial and
//! final), the archive, the decider's turn and the agent's context. A line with no verdict is "Unverified", a voice a
//! check called someone else's "Unknown", and a partial no check has verified yet shows its microphone ("Mic",
//! "Phone"), never a verdict (review 14 Dec). Before identity (a fresh install) his microphone stays his. End to end through the real `Pipeline`; the voice checks' answers are fakes (`Hooks::mic_voice`), and the
//! live path's audio check runs (`Probe::audio_checked`), so the short line is `too_short` as it was live.
use super::plumbing_tests::{rig, timed};
use super::*;

const S: u64 = 1_000_000_000;
const MS: u64 = 1_000_000;
const OWNER: (Option<f32>, Option<f32>) = (Some(0.82), Some(0.1));
const GUEST: (Option<f32>, Option<f32>) = (Some(0.2), Some(0.1));

/// One line on `mic` at `at`: its words (`timed`, or one 160 ms word when `short`), a partial first, then its final.
/// `verdict`: the voice check's scores, or none (the check never runs for a clip under `MIC_MIN_SAMPLES`).
fn say(a: &mut Pipeline, mic: &str, at: u64, text: &str, short: bool, verdict: Option<(Option<f32>, Option<f32>)>) {
    let words = if short { vec![Word { text: text.into(), start_ns: at, end_ns: at + 160 * MS, confidence: 0.9 }] } else { timed(text, at) };
    let end = words.last().unwrap().end_ns;
    a.audio.insert(mic.into(), AudioRing { start: at - S, samples: vec![0.02; ((end + 2 * S - (at - S)) / 62500) as usize].into() });
    a.hooks.mic_voice.extend(verdict);
    a.listen(ListenEvent::SpeechStart { source: mic.into(), host_time_ns: at }).unwrap();
    let heard = words[..1].to_vec();
    a.listen(ListenEvent::PartialTranscript { source: mic.into(), text: listen::Transcript::from_words(heard.clone()).text, words: heard, stable_words: 0 }).unwrap();
    a.listen(ListenEvent::SpeechEnd { source: mic.into(), host_time_ns: end }).unwrap();
    a.hooks.send.push_back(0.0);
    a.listen(ListenEvent::FinalUtterance { source: mic.into(), text: listen::Transcript::from_words(words.clone()).text, start_ns: at, end_ns: end, words, forced: false, end_of_turn_probability: 0.9 }).unwrap();
}

/// What each line containing `text` became: (observation id, archived speaker, final transcript label, partial
/// transcript label, the agent context's speaker, the `mic_voice` verdict and reason).
#[derive(Debug)]
struct Seen { id: String, archived: String, shown: String, partial: String, context: String, voice: String, reason: String }
fn seen(a: &Pipeline, mic: &str, text: &str) -> Seen {
    let rows = a.index.utterances_between(0, 1_000 * S).unwrap();
    let r = rows.iter().find(|r| r["source_id"] == mic && r["text"].as_str().is_some_and(|t| t.contains(text))).unwrap_or_else(|| panic!("no row for {text:?}"));
    let id = r["id"].as_str().unwrap().to_owned();
    let n: u64 = id.rsplit(':').next().unwrap().parse().unwrap();
    let updates = a.hooks.ui.lock().unwrap();
    let label = |fin: bool| updates.iter().rev().find_map(|u| match u {
        ui::UiUpdate::TranscriptRuns {id, lines} if *id == n && fin => {
            // A mixed final is displayed as independently labelled runs. Verify
            // the owner's prefix and return the disputed tail for the veto check.
            assert_eq!(lines.len(),2);
            assert_eq!(lines[0].label.as_ref().unwrap().speaker,"User");
            assert!(lines.iter().all(|l|l.is_final && l.id==n));
            lines[1].label.as_ref().map(|l|l.speaker.clone())
        }
        ui::UiUpdate::Transcript(l) if l.id == n && l.is_final == fin => l.label.as_ref().map(|l| l.speaker.clone()),
        _ => None,
    }).unwrap_or_default();
    let records = a.index.evidence.records().unwrap();
    let context = records.iter().find(|r| r.kind == "agent_context_routing" && r.payload["observation"]["id"] == id.as_str() && r.payload["given_to_agent"] == true)
        .map(|r| r.payload["observation"]["speaker"].as_str().unwrap().to_owned()).unwrap_or_default();
    let verdict = records.iter().find(|r| r.kind == "mic_voice" && r.utterance_ids.contains(&id)).map(|r| r.payload.clone()).unwrap_or_default();
    Seen {
        id: id.clone(), archived: r["speaker"].as_str().unwrap_or("").into(), shown: label(true), partial: label(false), context,
        voice: verdict["voice"].as_str().unwrap_or("").into(), reason: verdict["reason"].as_str().unwrap_or("").into(),
    }
}

/// The 14 Dec conversation: owner, a separate 160 ms line no check could judge, the guest, the owner again. Each line
/// is its own utterance with its own id, and each shows by its own verdict: the owner's two as Toby, the short one as
/// Unverified, the guest's as Unknown.
fn conversation(identified: bool) -> (tempfile::TempDir, Pipeline, String, [Seen; 4]) {
    let (t, mut a, mic) = rig(false);
    a.hooks.voice_identity = identified;
    a.mic_voices.probe.audio_checked = true;
    say(&mut a, &mic, 10 * S, "the build finished and the tests look fine", false, Some(OWNER));
    say(&mut a, &mic, 20 * S, "Yeah.", true, None);
    say(&mut a, &mic, 30 * S, "I think we should ship the release on Friday afternoon then", false, Some(GUEST));
    say(&mut a, &mic, 40 * S, "okay then let us move on to the next item", false, Some(OWNER));
    let lines = ["the build finished", "Yeah", "ship the release", "move on"].map(|t| seen(&a, &mic, t));
    (t, a, mic, lines)
}

#[test]
fn an_unverified_short_line_never_shows_as_toby_once_he_is_identified() {
    let (_t, a, mic, [owner, short, guest, again]) = conversation(true);
    let ids = [&owner.id, &short.id, &guest.id, &again.id];
    assert!(ids.iter().enumerate().all(|(i, x)| ids.iter().skip(i + 1).all(|y| x != y)), "each line its own utterance: {ids:?}");
    // The verdicts the live line had.
    assert_eq!((short.voice.as_str(), short.reason.as_str()), ("unverified", "too_short"), "{short:?}");
    assert_eq!((owner.voice.as_str(), again.voice.as_str(), guest.voice.as_str()), ("toby", "toby", "unknown"));
    for s in [&owner, &again] {
        assert_eq!((s.archived.as_str(), s.shown.as_str(), s.context.as_str()), ("User", "User", "User"), "{s:?}");
    }
    // No verdict is not someone else: "Unverified". The guest's voice, called someone else's: "Unknown".
    for (s, want) in [(&short, "Unverified"), (&guest, "Unknown")] {
        for label in [&s.archived, &s.shown, &s.context] {
            assert_eq!(label, want, "a line not verified his never shows as Toby: {s:?}");
        }
    }
    assert_eq!(super::mic_label::UNVERIFIED, "Unverified");
    // Partials show his name only once a check verified the line (none here did before its final); until then the
    // microphone, never a verdict nobody gave.
    for s in [&owner, &short, &guest, &again] {
        assert_eq!(s.partial, "Mic", "{s:?}");
    }
    // His key may claim the unverified line; never the guest's.
    assert!(a.unverified_his(&short.archived, &short.id));
    assert!(!a.unverified_his(&guest.archived, &guest.id));
    // Its routing is unchanged: context, no authority, still his microphone's line for a persona.
    assert!(!a.toby_line(&mic, &short.id) && a.his_mic_line(&mic, &short.id));
    assert!(a.toby_line(&mic, &again.id));
    // The decider's conversation reads it under its label too.
    let pending = a.tools.send_context.lock().unwrap().pending_text();
    assert!(!pending.lines().any(|l| l.starts_with("User:") && l.contains("Yeah")), "{pending}");
    // His personal chat (chat_history.rs, chat_sync) reads only archived "Toby" lines from his microphones: the
    // unverified line and the guest's stay out of it.
    let toby_rows: Vec<String> = a.index.utterances_between(0, 1_000 * S).unwrap().iter()
        .filter(|r| r["speaker"] == "User").filter_map(|r| r["text"].as_str().map(str::to_owned)).collect();
    assert!(toby_rows.iter().all(|t| !t.contains("Yeah") && !t.contains("ship the release")), "{toby_rows:?}");
}

/// Before his print has identified him (a fresh install), every line on his microphone stays his, as before.
#[test]
fn before_identity_his_microphone_stays_his() {
    let (_t, _a, _mic, [owner, short, guest, again]) = conversation(false);
    assert_eq!(short.reason, "too_short");
    for s in [&owner, &short, &again] {
        assert_eq!((s.archived.as_str(), s.shown.as_str(), s.partial.as_str(), s.context.as_str()), ("User", "User", "User", "User"), "{s:?}");
    }
    // `hooks.voice_identity` off still lets the old rigs call a clear voice someone else's (`print_identified`).
    assert_eq!(guest.archived, "Unknown");
}

/// His six seconds (20 words) on `mic` from `at`, then `tail` (word offsets in ms from `at`, after a pause of more than
/// `SPAN_GAP_NS`): a line the span check splits in two.
fn two_spans(at: u64, tail: &[(u64, u64)]) -> Vec<Word> {
    let mut words: Vec<Word> = (0..20).map(|i| Word { text: format!("his{i}"), start_ns: at + i * 300 * MS, end_ns: at + i * 300 * MS + 250 * MS, confidence: 0.9 }).collect();
    words.extend(tail.iter().enumerate().map(|(i, (x, y))| Word { text: format!("tail{i}"), start_ns: at + x * MS, end_ns: at + y * MS, confidence: 0.9 }));
    words
}
/// A guest's 2.5 s span, 1.35 s after his words end.
fn guest_tail() -> Vec<(u64, u64)> {
    (0..10).map(|i| (7300 + i * 300, 7300 + i * 300 + 250)).collect()
}
/// The open utterance's line id on `mic`.
fn open_id(a: &Pipeline, mic: &str) -> String {
    format!("{}:{}", a.session.file_name().unwrap().to_string_lossy(), a.active[mic].id)
}
/// One final on `mic` with `words`, the voice checks answering `verdicts` in turn (whole line, then each span asked);
/// `before_final` runs once the line's id exists, before its final.
fn utter(a: &mut Pipeline, mic: &str, words: Vec<Word>, verdicts: &[(Option<f32>, Option<f32>)], before_final: impl FnOnce(&mut Pipeline, &str)) {
    let (at, end) = (words[0].start_ns, words.last().unwrap().end_ns);
    a.audio.insert(mic.into(), AudioRing { start: at - S, samples: vec![0.02; ((end + 2 * S - (at - S)) / 62500) as usize].into() });
    a.hooks.mic_voice.extend(verdicts.iter().copied());
    a.listen(ListenEvent::SpeechStart { source: mic.into(), host_time_ns: at }).unwrap();
    a.listen(ListenEvent::SpeechEnd { source: mic.into(), host_time_ns: end }).unwrap();
    let id = open_id(a, mic);
    before_final(a, &id);
    a.hooks.send.push_back(0.0);
    a.listen(ListenEvent::FinalUtterance { source: mic.into(), text: listen::Transcript::from_words(words.clone()).text, start_ns: at, end_ns: end, words, forced: false, end_of_turn_probability: 0.9 }).unwrap();
}

/// 15 Dec: an early send verified the line's id; by its final the microphone no longer holds the line's first word
/// (`unheld`): the early verification is undone, whatever the whole-line check said, his voice, no answer at all, or
/// a late one. Shown and archived as Unverified, no authority; his wake key may still claim it.
#[test]
fn an_unheld_final_undoes_an_early_verification() {
    for (case, verdicts, late) in [("owner", vec![OWNER], 0), ("no answer", vec![], 0), ("late", vec![], 1)] {
        let (_t, mut a, mic) = rig(false);
        a.hooks.voice_identity = true;
        let words = two_spans(10 * S, &guest_tail());
        let cut = words[1].start_ns;
        let mut early = String::new();
        utter(&mut a, &mic, words, &verdicts, |a, id| {
            a.note_verified(id);
            early = id.to_owned();
            a.audio.get_mut(&mic).unwrap().discard_before(cut);
            a.mic_voices.probe.late = late;
        });
        let s = seen(&a, &mic, "his1");
        assert_eq!(s.id, early, "{case}");
        if late == 0 {
            assert_eq!((s.voice.as_str(), s.reason.as_str()), ("unverified", "unheld"), "{case}: {s:?}");
            assert!(super::mic_label::span_doubt(&s.reason));
        }
        for l in [&s.archived, &s.shown, &s.context] {
            assert_eq!(l, "Unverified", "{case}: {s:?}");
        }
        assert!(!a.voice_verified(&s.id) && !a.toby_line(&mic, &s.id) && !a.like_toby(&mic, &s.id), "{case}: no authority");
        assert!(a.unverified_his(&s.archived, &s.id), "{case}: his key may claim it");
    }
}

/// Review 14 Dec: an early send verified the line's id on his words; the final, judged again on another stretch, finds
/// it not wholly his (`mixed`, `span_unclear`, `span_unchecked`, `fragment`). The early verification must not keep it
/// "Toby" by its id: label, archive, context and authority follow the final. The early send is stood in for by its one
/// effect here (`note_verified` on the open line's id, utterances.rs `admit_before_command`): on the live path the early
/// send and the final judge the same words and read one cached verdict, so a different final verdict needs a final
/// judged on another stretch (a final deferred behind a command and replayed after the microphone's ring or the echo
/// guard moved). Someone else's span loses the line; a doubt leaves it his to claim with his wake key.
#[test]
fn a_span_verdict_on_the_final_undoes_an_early_verification() {
    let cases: [(&str, Vec<(u64, u64)>, Vec<(Option<f32>, Option<f32>)>); 5] = [
        ("mixed", guest_tail(), vec![OWNER, GUEST]),
        ("span_unclear", guest_tail(), vec![OWNER, (Some(0.47), Some(0.1))]),
        ("span_unchecked", guest_tail(), vec![OWNER]),
        ("fragment", vec![(7300, 7600)], vec![OWNER]),
        ("fragment", vec![(7300, 7650), (8700, 9050)], vec![OWNER]),
    ];
    for (want, tail, verdicts) in cases {
        let (_t, mut a, mic) = rig(false);
        a.hooks.voice_identity = true;
        let mut early = String::new();
        utter(&mut a, &mic, two_spans(10 * S, &tail), &verdicts, |a, id| {
            a.note_verified(id);
            early = id.to_owned();
        });
        assert!(a.hooks.mic_voice.is_empty(), "{want}: every check asked");
        let s = seen(&a, &mic, "his0");
        assert_eq!(s.id, early, "{want}: the early send's line is the final's");
        assert!(s.reason.starts_with(want), "{want}: {s:?}");
        assert!(super::mic_label::span_doubt(&s.reason));
        // Someone else's span: "Unknown"; a doubt: "Unverified".
        let label = if s.voice == "unknown" { "Unknown" } else { "Unverified" };
        for l in [&s.archived, &s.shown, &s.context] {
            assert_eq!(l, label, "{want}: an early verification never keeps it Toby: {s:?}");
        }
        assert!(!a.voice_verified(&s.id) && !a.toby_line(&mic, &s.id) && !a.like_toby(&mic, &s.id), "{want}: no authority");
        // Someone else's (Unknown) is never his to claim; a doubt (Unverified) is, by his wake key (hotkeys.rs).
        let claimable = s.voice == "unverified";
        assert_ne!(s.voice, "toby");
        assert_eq!(a.unverified_his(&s.archived, &s.id), claimable, "{want}: {s:?}");
        assert_eq!(a.his_mic_line(&mic, &s.id), claimable, "{want}");
        if want == "mixed" { assert_eq!(s.voice, "unknown"); }
        if want == "span_unchecked" { assert_eq!(s.voice, "unverified"); }
    }
    // His verified line with both spans his keeps the early verification (nothing to undo).
    let (_t, mut a, mic) = rig(false);
    a.hooks.voice_identity = true;
    utter(&mut a, &mic, two_spans(10 * S, &guest_tail()), &[OWNER, OWNER], |a, id| a.note_verified(id));
    let s = seen(&a, &mic, "his0");
    assert_eq!((s.voice.as_str(), s.archived.as_str(), s.shown.as_str()), ("toby", "User", "User"), "{s:?}");
    assert!(a.toby_line(&mic, &s.id));
}

fn phone(a: &mut Pipeline) -> String {
    let phone = capture::SourceInfo::new(
        capture::SourceKind::Phone { kind: "iphone".into(), name: "iPhone Microphone".into(), capture: "room".into(), voice_processing: false },
        capture::NativeFormat { sample_rate: 16_000, channels: 1 }, 7);
    let id = phone.id.0.clone();
    a.source(phone);
    id
}

/// Phone first (phone_wins.rs): the phone's line has no verdict of its own and waits for the Mac's copy, whose verdict
/// wins. A Mac copy an early send verified but whose final is `span_unchecked` gives no `Verified` verdict, so the phone
/// line's label never flips to Toby and it gets no authority. The deliberate reconciliation stands: a Mac copy whose
/// final is his in every span still verifies the phone's line, which then shows as Toby.
#[test]
fn a_mac_copy_undone_by_its_spans_never_flips_the_phone_line_to_toby() {
    let _g = crate::remote::tests::ROUTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for (mac_verdicts, his) in [(vec![OWNER], false), (vec![OWNER, OWNER], true)] {
        let (_t, mut a, mac) = rig(false);
        a.hooks.voice_identity = true;
        let phone = phone(&mut a);
        let at = 30 * S;
        // The Mac is still hearing it as the phone's final comes in.
        a.listen(ListenEvent::SpeechStart { source: mac.clone(), host_time_ns: at - S / 10 }).unwrap();
        utter(&mut a, &phone, two_spans(at, &guest_tail()), &[], |_, _| {});
        assert_eq!(a.phone_wins_held(), 1, "the phone's line waits for the Mac's verdict");
        let mut mac_id = String::new();
        utter(&mut a, &mac, two_spans(at - S / 10, &guest_tail()), &mac_verdicts, |a, id| {
            a.note_verified(id);
            mac_id = id.to_owned();
        });
        assert_eq!(a.phone_wins_held(), 0);
        let m = seen(&a, &mac, "his0");
        assert_eq!(m.id, mac_id);
        let p = seen(&a, &phone, "his0");
        if his {
            assert_eq!(m.voice, "toby", "{m:?}");
            assert!(a.toby_line(&phone, &p.id), "verified by the Mac's copy");
            assert_eq!((p.archived.as_str(), p.shown.as_str()), ("User", "User"), "{p:?}");
        } else {
            assert_eq!((m.voice.as_str(), m.reason.as_str()), ("unverified", "span_unchecked"), "{m:?}");
            assert!(!a.voice_verified(&mac_id));
            assert!(!a.toby_line(&phone, &p.id), "no Verified verdict from the Mac's copy: {p:?}");
            assert_eq!((p.archived.as_str(), p.shown.as_str()), ("Unverified", "Unverified"), "never flipped to Toby, never called someone else's: {p:?}");
        }
        a.active.remove(&mac);
    }
}

/// Loki's own test of his voice (loki.rs `loki_voice`): on the Mac's primary microphone it reads the early verification
/// directly. `None` in the public edition, which has no Loki.
#[cfg(not(feature = "public"))]
fn loki_trusts(a: &Pipeline, mic: &str, id: &str) -> Option<bool> {
    Some(a.loki_voice(mic, id))
}
#[cfg(feature = "public")]
fn loki_trusts(_: &Pipeline, _: &str, _: &str) -> Option<bool> {
    None
}

/// Review 14 Dec, second gap: an early send verified the line's id; its final, one span on another judged stretch, says
/// plainly it is not his: another voice (`Unknown`, scored, no span reason), Heimdall's own voice, or an app's playback
/// of the same words (`Unverified` by its score, called playback by its words). The early verification must not survive
/// it: Loki, Heimdall's authority and the label all follow the final, and nothing regrants it. A plain doubt
/// (`Unverified`, nothing contrary) keeps the early verdict, as does his own verified final.
#[test]
fn a_contrary_final_undoes_an_early_verification_for_loki_too() {
    const WORDS: &str = "please open the release notes and read me the second paragraph now";
    const HEIMDALL: (Option<f32>, Option<f32>) = (Some(0.2), Some(0.81));
    const UNCLEAR: (Option<f32>, Option<f32>) = (Some(0.47), Some(0.1));
    // (case, verdict, the same words played by an app, still his after the final, its archived label)
    let cases = [
        ("unknown", GUEST, false, false, "Unknown"),
        ("heimdall", HEIMDALL, false, false, "Heimdall"),
        ("playback", UNCLEAR, true, false, "Unknown"),
        ("unverified", UNCLEAR, false, true, "User"),
        ("toby", OWNER, false, true, "User"),
    ];
    for (case, verdict, played, his, label) in cases {
        let (_t, mut a, mic) = rig(false);
        a.hooks.voice_identity = true;
        assert!(a.primary_mic(&mic), "Loki reads `voice_verified` on the primary microphone");
        let words = timed(WORDS, 10 * S);
        if played {
            let app = capture::SourceInfo::new(
                capture::SourceKind::Process { name: "ego lite".into(), bundle_id: Some("com.citrolabs.ego.lite".into()), pid: 51149, birth_us: 1, owner: None, output_devices: vec![] },
                capture::NativeFormat { sample_rate: 16000, channels: 1 }, 1);
            let app_id = app.id.0.clone();
            a.source(app);
            a.note_app_speech(&app_id, &words);
        }
        let mut early = String::new();
        utter(&mut a, &mic, words, &[verdict], |a, id| {
            a.note_verified(id);
            early = id.to_owned();
            assert!(loki_trusts(a, &mic, id).unwrap_or(true), "{case}: the early send's authority");
        });
        assert!(a.hooks.mic_voice.is_empty(), "{case}: the final was judged");
        let s = seen(&a, &mic, "release notes");
        assert_eq!(s.id, early, "{case}: the early send's line is the final's");
        assert!(!super::mic_label::span_doubt(&s.reason), "{case}: a single-span final, no span reason: {s:?}");
        // The raw `mic_voice` verdict: playback is its own `mic_playback` event, over an unclear (0.47) voice.
        assert_eq!(s.voice, if played { "unverified" } else { case }, "{case}: {s:?}");
        if played {
            assert!(a.index.evidence.records().unwrap().iter().any(|r| r.kind == "mic_playback" && r.utterance_ids.contains(&s.id)), "{case}: heard as playback");
        }
        assert_eq!(a.voice_verified(&s.id), his, "{case}: verification after the final: {s:?}");
        assert_eq!(a.toby_line(&mic, &s.id), his, "{case}: Heimdall's authority");
        if let Some(loki) = loki_trusts(&a, &mic, &s.id) { assert_eq!(loki, his, "{case}: Loki's authority"); }
        assert_eq!((s.archived.as_str(), s.shown.as_str()), (label, label), "{case}: {s:?}");
        if label != "Heimdall" { assert_eq!(s.context, label, "{case}: {s:?}"); }
    }
}

/// Review 14 Dec: the phone's live microphone. Its partial shows "Phone" until a check verifies the line; its final,
/// which has no verdict of its own and waits for the Mac's copy, settles by that copy's verdict: someone else's voice
/// there makes it "Unknown" (confirmed not his, no name), with no authority and no claim by his key; his voice makes it
/// Toby. A Mac copy that says nothing leaves it "Unverified" (`a_mac_copy_undone_by_its_spans_never_flips_the_phone_line_to_toby`).
#[test]
fn a_phone_line_shows_its_microphone_then_the_mac_copys_verdict() {
    let _g = crate::remote::tests::ROUTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for (mac_verdict, want) in [(GUEST, "Unknown"), (OWNER, "User")] {
        let (_t, mut a, mac) = rig(false);
        a.hooks.voice_identity = true;
        let phone = phone(&mut a);
        let at = 30 * S;
        a.listen(ListenEvent::SpeechStart { source: mac.clone(), host_time_ns: at - S / 10 }).unwrap();
        say(&mut a, &phone, at, "please move the dentist appointment to Friday afternoon", false, None);
        assert_eq!(a.phone_wins_held(), 1, "the phone's line waits for the Mac's verdict");
        utter(&mut a, &mac, timed("please move the dentist appointment to Friday afternoon", at - S / 10), &[mac_verdict], |_, _| {});
        assert_eq!(a.phone_wins_held(), 0);
        let p = seen(&a, &phone, "dentist");
        assert_eq!(p.partial, "Phone", "{want}: the microphone, before any verdict: {p:?}");
        assert_eq!((p.archived.as_str(), p.shown.as_str()), (want, want), "{p:?}");
        assert_eq!(a.toby_line(&phone, &p.id), want == "User", "{want}: authority follows the Mac's verdict");
        assert!(!a.unverified_his(&p.archived, &p.id), "{want}: nothing for his key to claim");
        a.active.remove(&mac);
    }
}

/// The verdict of the last check of line `id` (an early send's check is recorded first, its final's last).
fn last_verdict(a: &Pipeline, id: &str) -> (String, String) {
    let records = a.index.evidence.records().unwrap();
    let v = records.iter().rev().find(|r| r.kind == "mic_voice" && r.utterance_ids.iter().any(|u| u == id)).map(|r| r.payload.clone()).unwrap_or_default();
    (v["voice"].as_str().unwrap_or("").into(), v["reason"].as_str().unwrap_or("").into())
}

/// Bug note 2026-12-14T19-46-59 (19:45:31-19:46:48: two people sharing one Mac microphone, both labelled Toby). His
/// first six seconds are sent early on his verified voice (the early send's check judges the words said by then); the
/// second person goes on in the same utterance after a 1.35 s pause, and the final's whole-line check is no more than a
/// plain doubt (no span reason): the other voice unclear to his print (0.47), the encoder late, or no answer at all.
/// The early check never heard that speech, so its verification no longer stands: the line shows, archives and reaches
/// the agent as "Unverified" (never "Toby", never a name nobody gave), with no authority, and his wake key may still
/// claim it. Controls: the same plain doubts over only the words the early send heard keep it his, and a final whose
/// every span is his keeps it Toby. The early send is stood in for by its check (`mic_voice` on the words said by then)
/// and its one effect (`note_verified`), as in the tests above; its check is asked from a start 50 ms earlier so the
/// final is judged again rather than read from the early send's cached verdict (the live path's cache would make a
/// same-words final his outright).
#[test]
fn speech_after_an_early_verified_send_is_never_his_on_a_plain_doubt() {
    use super::heimdall_voice::MicVoice;
    const UNCLEAR: (Option<f32>, Option<f32>) = (Some(0.47), Some(0.1));
    // (case, the second person's speech follows his, the final's checks, the final's late answers, still his after it)
    let cases: [(&str, bool, Vec<(Option<f32>, Option<f32>)>, usize, bool); 6] = [
        ("unclear", true, vec![UNCLEAR], 0, false),
        ("late", true, vec![], 1, false),
        ("no answer", true, vec![], 0, false),
        ("same words, unclear", false, vec![UNCLEAR], 0, true),
        ("same words, late", false, vec![], 1, true),
        ("his own tail", true, vec![OWNER, OWNER], 0, true),
    ];
    for (case, more, final_checks, late, his) in cases {
        let (_t, mut a, mic) = rig(false);
        a.hooks.voice_identity = true;
        let said = two_spans(10 * S, &[]);
        let said_end = said.last().unwrap().end_ns;
        let words = if more { two_spans(10 * S, &guest_tail()) } else { said.clone() };
        let mut verdicts = vec![OWNER];
        verdicts.extend(final_checks);
        let mut early = String::new();
        utter(&mut a, &mic, words, &verdicts, |a, id| {
            let h = a.mic_voice(&mic, id, 10 * S - 50 * MS, said_end, &said, None);
            assert_eq!(h.voice, MicVoice::Owner, "{case}: the early send's check");
            a.note_verified(id);
            early = id.to_owned();
            a.mic_voices.probe.late = late;
        });
        assert!(a.hooks.mic_voice.is_empty(), "{case}: every check asked");
        let s = seen(&a, &mic, "his1");
        assert_eq!(s.id, early, "{case}: the early send's line is the final's");
        // Only a `Toby` verdict extends what was heard as his: the early check's words, or his own final's.
        let reach = a.toby_reach(&s.id);
        if case == "his own tail" {
            assert!(reach.is_some_and(|r| r > said_end), "{case}: {reach:?}");
        } else {
            assert_eq!(reach, Some(said_end), "{case}");
        }
        let (voice, reason) = last_verdict(&a, &s.id);
        if his {
            for l in [&s.archived, &s.shown, &s.context] {
                assert_eq!(l, "User", "{case}: {s:?} ({voice} {reason})");
            }
            assert!(a.voice_verified(&s.id) && a.toby_line(&mic, &s.id), "{case}: his authority stands");
            continue;
        }
        // The gap this closes: a plain doubt, not a span doubt, and nothing contrary.
        if case == "late" {
            // A late final records no verdict of its own (mic_voice.rs: its answer is waited for again, as in
            // `an_unheld_final_undoes_an_early_verification`): the last record is still the early send's check, and the
            // final's check is the one the late answer went to.
            assert_eq!((voice.as_str(), reason.as_str()), ("toby", "scored"), "{case}: the final left no verdict of its own");
            assert_eq!(a.mic_voices.probe.late, 0, "{case}: the final's check answered late");
        } else {
            assert_eq!(voice, "unverified", "{case}: {reason}");
            assert!(!super::mic_label::span_doubt(&reason), "{case}: a plain doubt ({reason})");
            assert_eq!(reason, match case { "unclear" => "scored", _ => "no_check" }, "{case}");
        }
        for l in [&s.archived, &s.shown, &s.context] {
            assert_eq!(l, "Unverified", "{case}: speech no check heard as his never shows as Toby: {s:?}");
        }
        assert!(!a.voice_verified(&s.id) && !a.toby_line(&mic, &s.id) && !a.like_toby(&mic, &s.id), "{case}: no authority");
        assert!(a.unverified_his(&s.archived, &s.id) && a.his_mic_line(&mic, &s.id), "{case}: his key may still claim it");
        // Neither voice is named: nothing in the archive calls the line Toby's or someone else's.
        let rows = a.index.utterances_between(0, 1_000 * S).unwrap();
        assert!(rows.iter().filter(|r| r["id"] == s.id.as_str()).all(|r| r["speaker"] == "Unverified"), "{case}: {rows:?}");
    }
}

/// A command detected on an owner-sounding prefix cannot borrow that identity
/// when the final contains a conflicting, uncertain or missing second score.
#[test]
fn screen_commands_wait_for_the_whole_enrolled_turn() {
    for (tail, allowed) in [(Some(GUEST), false), (Some((Some(0.47), Some(0.1))), false),
                            (None, false), (Some(OWNER), true)] {
        let (_t, mut a, mic) = rig(false);
        a.hooks.voice_identity = true;
        let mut words = two_spans(10 * S, &guest_tail());
        for (word, text) in words.iter_mut().zip(["take", "a", "screenshot"]) {
            word.text = text.into();
        }
        let prefix = words[..20].to_vec();
        let mut scores = vec![OWNER];
        scores.extend(tail);
        a.command_test_answers.push_back((decide::CommandIntent::Yes, decide::CommandSelection::TakeScreenshot));
        utter(&mut a, &mic, words, &scores, |a, _| {
            a.commands(&mic, &prefix, false).unwrap();
            a.window_commands(&mic, &prefix, prefix.last().unwrap().end_ns).unwrap();
            assert!(!a.command_candidates.is_empty());
            assert_eq!(a.command_test_answers.len(), 1);
            assert!(a.completed_commands.is_empty());
        });
        let rows = a.index.evidence.records().unwrap();
        assert_eq!(rows.iter().filter(|r| r.kind == "command_action").count(), usize::from(allowed));
        assert_eq!(a.command_test_answers.is_empty(), allowed);
        assert!(a.command_candidates.is_empty() && a.screen_holds.is_empty());
        assert!(a.early_sends.is_empty());
        if !allowed {
            assert!(rows.iter().any(|r| r.payload["reason"] == "voice_or_playback_veto"));
            assert!(!rows.iter().any(|r| r.kind == "command_decision" && r.payload["phase"] == "chain"));
        }
    }
}

#[test]
fn enrolled_queued_name_never_sends_from_just_the_tail() {
    let (_t, mut a, mic) = rig(false);
    a.hooks.voice_identity = true;
    a.hooks.mic_voice.push_back(OWNER);
    let at = 10 * S;
    let words = timed("Heimdall please send it", at);
    let end = words.last().unwrap().end_ns;
    a.audio.insert(mic.clone(), AudioRing { start: at - S, samples: vec![0.02; 64000].into() });
    a.command_inflight.insert(mic.clone(), 1);
    a.listen(ListenEvent::SpeechStart { source: mic.clone(), host_time_ns: at }).unwrap();
    a.listen(ListenEvent::FinalUtterance { source: mic.clone(), text: listen::Transcript::from_words(words.clone()).text,
        start_ns: at, end_ns: end, words, forced: false, end_of_turn_probability: 0.9 }).unwrap();
    assert_eq!(a.command_deferred[&mic].len(), 2);
    assert!(a.early_ids.is_empty() && a.early_sends.is_empty());
    assert_eq!(a.hooks.mic_voice.len(), 1, "no check on an incomplete queued line");
}

#[test]
fn known_playback_cannot_take_a_screenshot_even_before_enrollment() {
    let (_t, mut a, mic) = rig(false);
    let at = 10 * S;
    let words = timed("please take a screenshot of the settings window now", at);
    let app = a.sources.keys().find(|id| !a.user_source(id)).unwrap().clone();
    a.note_app_speech(&app, &words);
    assert!(a.playback_on_mic(&mic, &words));
    a.command_test_answers.push_back((decide::CommandIntent::Yes, decide::CommandSelection::TakeScreenshot));
    let prefix = words[..words.len()-1].to_vec();
    utter(&mut a, &mic, words, &[], |a, _| {
        a.window_commands(&mic, &prefix, prefix.last().unwrap().end_ns).unwrap();
        assert_eq!(a.command_test_answers.len(), 1);
    });
    assert_eq!(a.command_test_answers.len(), 1);
    assert!(a.command_candidates.is_empty() && a.screen_holds.is_empty());
    assert!(!a.index.evidence.records().unwrap().iter().any(|r| r.kind == "command_action"));
}

#[test]
fn wake_key_claim_uses_the_archived_owner_role() {
    let (_t, mut a, mic) = rig(false);
    a.hooks.voice_identity = true;
    a.mic_voices.probe.audio_checked = true;
    say(&mut a, &mic, 10 * S, "Yeah.", true, None);
    let before = seen(&a, &mic, "Yeah");
    assert_eq!(before.archived, super::mic_label::UNVERIFIED);
    a.action(ui::UiAction::ForceWake).unwrap();
    let after = seen(&a, &mic, "Yeah");
    assert_eq!(after.id, before.id);
    assert_eq!(after.archived, decide::names::USER_LABEL);
}
