//! "write …" spoken (pipeline/write_command.rs; Toby, 16 Nov 12:44-12:47) through the real `Pipeline` with stubbed
//! models: his own line on his Mac microphone puts its text at the caret at once (recorded here, never real events),
//! with no decision and no wake; the agent gets the line as context. Anyone else's voice, a call's audio and "write"
//! later in a sentence write nothing.
use super::plumbing_tests::{rig, turn, Detect};
use super::*;

const S: u64 = 1_000_000_000;

fn records(a: &Pipeline, kind: &str) -> Vec<serde_json::Value> {
    a.index.evidence.records().unwrap().into_iter().filter(|r| r.kind == kind).map(|r| r.payload).collect()
}
fn status(a: &Pipeline, from: u64) -> String {
    let rows = a.index.utterances_between(from, from + 30 * S).unwrap();
    rows.first().unwrap_or_else(|| panic!("no utterance at {from}"))["decision"]["status"].as_str().unwrap_or("").into()
}
fn writes(a: &Pipeline) -> Vec<(String, bool)> {
    a.hooks.caret_writes.clone()
}
/// His voice print verifies the next line on his primary microphone.
fn his(a: &mut Pipeline) {
    a.hooks.mic_voice.push_back((Some(0.78), Some(0.2)));
}

#[test]
fn his_write_line_goes_to_the_caret_at_once_and_never_wakes() {
    let (_t, mut a, mic) = rig(false);
    his(&mut a);
    turn(&mut a, &mic, 2 * S, "write Hello there, see you at 5.", Detect::Final, 0, Some(0.99), 2 * S, |_| {});
    assert_eq!(writes(&a), [("Hello there, see you at 5.".to_string(), false)]);
    assert_eq!(status(&a, 2 * S), "written_at_caret");
    assert!(records(&a, "send_decision").is_empty(), "no decision, no wake");
    assert!(a.early_sends.is_empty());
    let routed = records(&a, "agent_context_routing");
    assert_eq!(routed.len(), 1);
    assert_eq!(routed[0]["policy"], "written_at_caret");
    assert_eq!(routed[0]["observation"]["text"], "[written at the caret] write Hello there, see you at 5.");
    let done = records(&a, "write_at_caret");
    assert_eq!((done[0]["chars"].as_u64(), done[0]["send"].as_bool()), (Some(26), Some(false)));
    assert!(!done[0].to_string().contains("Hello"), "the record keeps a digest, not the text");
}

#[test]
fn by_name_and_in_polish_with_send_pressing_return() {
    let (_t, mut a, mic) = rig(false);
    // His name opens it: it is still never sent early to the agent.
    his(&mut a);
    turn(&mut a, &mic, 2 * S, "Heimdall, write on my way, send", Detect::Final, 0, None, 2 * S, |_| {});
    his(&mut a);
    turn(&mut a, &mic, 20 * S, "napisz Cześć, będę za pięć minut. Wyślij.", Detect::Final, 0, None, 2 * S, |_| {});
    his(&mut a);
    turn(&mut a, &mic, 40 * S, "Napisz dzięki", Detect::Window, 0, None, 2 * S, |_| {});
    assert_eq!(writes(&a), [("on my way".to_string(), true), ("Cześć, będę za pięć minut.".to_string(), true), ("dzięki".to_string(), false)]);
    assert!(a.early_sends.is_empty(), "never sent early");
    assert!(records(&a, "send_decision").is_empty(), "never a wake, even by name");
}

#[test]
fn write_later_in_a_line_is_talk() {
    let (_t, mut a, mic) = rig(false);
    his(&mut a);
    turn(&mut a, &mic, 2 * S, "I want to write a letter to her", Detect::Final, 0, Some(0.), 2 * S, |_| {});
    his(&mut a);
    turn(&mut a, &mic, 20 * S, "Heimdall can you write that down", Detect::Final, 0, Some(0.), 2 * S, |_| {});
    // Review, night 16-17 Nov: asks for the agent to compose go to the agent as speech.
    his(&mut a);
    turn(&mut a, &mic, 40 * S, "write me an email to Anna about tomorrow", Detect::Final, 0, Some(0.), 2 * S, |_| {});
    his(&mut a);
    turn(&mut a, &mic, 60 * S, "napisz mi krótką odpowiedź", Detect::Final, 0, Some(0.), 2 * S, |_| {});
    assert!(writes(&a).is_empty());
    assert_ne!(status(&a, 2 * S), "written_at_caret");
    assert_ne!(status(&a, 40 * S), "written_at_caret");
    assert_eq!(records(&a, "send_decision").len(), 4, "all decided as usual");
}

#[test]
fn only_his_own_voice_on_his_mac_microphone_writes() {
    let (_t, mut a, mic) = rig(false);
    // Heimdall's own voice on his microphone (its echo reading a line back).
    a.hooks.mic_voice.push_back((Some(0.2), Some(0.71)));
    turn(&mut a, &mic, 2 * S, "write this is the summary", Detect::Final, 0, None, 2 * S, |_| {});
    assert_eq!(status(&a, 2 * S), "archive_only");
    // His voice print: written.
    his(&mut a);
    turn(&mut a, &mic, 20 * S, "write yes", Detect::Final, 0, None, 2 * S, |_| {});
    // No verdict (no print yet, the encoder down): review, night 16-17 Nov, only a verified line writes.
    turn(&mut a, &mic, 30 * S, "write maybe", Detect::Final, 0, None, 2 * S, |_| {});
    assert_ne!(status(&a, 30 * S), "written_at_caret");
    // Another microphone of his (no voice check runs there): never.
    let second = crate::fake_source("mic", 1, 1);
    let second_id = second.id.0.clone();
    a.settings.extra_microphones.push(crate::settings::MicrophoneChoice { uid: "replay-1".into(), name: "Replay mic 2".into() });
    a.source(second);
    his(&mut a);
    turn(&mut a, &second_id, 50 * S, "write from the other mic", Detect::Final, 0, None, 2 * S, |_| {});
    a.hooks.mic_voice.clear();
    // A call's audio (Discord) saying it: never.
    let discord = a.sources.iter().find(|(_, i)| matches!(i.kind, capture::SourceKind::Process { .. })).map(|(id, _)| id.clone()).unwrap();
    turn(&mut a, &discord, 70 * S, "write lol", Detect::Final, 0, None, 2 * S, |_| {});
    assert_eq!(writes(&a), [("yes".to_string(), false)]);
}

/// 17 Nov 10:42: a spoken write that never arrived was reported done. Now nothing reached a field: the agent hears it
/// (so it says so); pasted but unreadable: an island line; seen in the field: the log only.
#[test]
fn a_spoken_writes_result_reaches_the_agent_or_the_island_honestly() {
    use crate::pipeline::write_command::{report, Report};
    assert_eq!(report(&Ok("WRITTEN: 14 characters pasted at the caret (checked in Ego Lite)".into())), Report::Log);
    let unconfirmed = "PASTED, NOT CONFIRMED: Discord's field can't be read back; 5 characters were pasted at the caret";
    assert_eq!(report(&Ok(unconfirmed.into())), Report::Island(unconfirmed.into()));
    for why in ["NOT_WRITTEN: no text field has keyboard focus in Ego Lite, so nothing was pasted", "NOT_WRITTEN: the paste did not reach the field in Ego Lite", "NOT_WRITTEN: a Heimdall window has focus, so nothing was pasted"] {
        let Report::Agent(text) = report(&Err(anyhow::anyhow!(why))) else { panic!("{why}: the agent must hear it") };
        assert!(text.contains(why) && text.contains("did not reach a text field"), "{text}");
        assert!(!text.contains("{user}"), "{text}");
    }
}
