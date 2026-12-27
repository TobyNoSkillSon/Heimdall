//! Bug note 14 Dec 21:23 (the PTuBIC_1tmc link) through the real `Pipeline` in Heimdall T3's relay-only build: no
//! models (d1 stubbed by `Hooks::send`, which says "not for Heimdall" to every final, so only the drop makes his words
//! a turn), no Pi, and no live T3 (the test build's fake discovery leaves every turn held for the relay). These run in
//! every build, `t3native` included; nothing here is ignored.
//!
//! The measured case, as offsets from the island's moment of the drop: his speech was captured 887 ms before it
//! (pre-roll included) and its start reached the conductor 195 ms after it; the link went alone at the grace's end
//! (3.6 s) in the middle of his words; his speech ended at +10.793 s and its final reached the conductor at +12.065 s.
//! A test cannot wait 12 s, so the whole case is placed in the past: the island's stamp (`Dropped::at_ms`, the real
//! wall clock) is 12.065 s ago and his speech sits on the real capture clock at the same offsets from it
//! (`DropHold::live_clock`), so the final is heard now, as it was. The one difference: his start is handed to the
//! conductor ~12 s after the drop instead of 195 ms, still after it. The grace timer is then run at the moments it
//! fired live (drop + 3.601 s and later), with his start known, as it was known then.
//!
//! What the relay receives is read where the relay-only bridge hands it on: each held input of the relay's delivery
//! store (`relay-spool.sqlite`, the wire `hold_input` writes in the same call that hands `Relayed { kind, text }` to
//! the relay) is one relayed message, so duplicates are counted there, before the supervisor's queue can fold them; the
//! supervisor's own queue (`emergency/held.json`, what goes to the relay thread when T3 answers) is checked too. The
//! pipeline's admission record (`notch_drop_delivery`, joined or alone) is checked beside them, but never stands in
//! for the relayed payload.
use super::drops::{DETECT_LAG, GRACE};
use super::plumbing_tests::{rig, timed};
use super::*;
use std::time::{Duration, Instant};

const S: u64 = 1_000_000_000;
const MS: u64 = 1_000_000;
/// The link of 21:23 (the bug note names its video id; the URL's form is assumed).
const URL: &str = "https://www.youtube.com/watch?v=PTuBIC_1tmc";
/// His words. No name, no "send it", no stop phrase: only the drop can make them a wake.
const WORDS: &str = "what do you make of this one is it worth watching tonight or should I skip it and read the summary instead";
/// A piece of `WORDS` found only in them.
const MARK: &str = "worth watching tonight";
/// Offsets from the drop, measured at 21:23 (pipeline/drops.rs `bug_1214_2123_…`).
const START_BEFORE_MS: u64 = 887;
const PARTIAL_HEARD_MS: u64 = 3_451;
const WENT_ALONE_MS: u64 = 3_601;
const END_MS: u64 = 10_793;
const FINAL_HEARD_MS: u64 = 12_065;

/// One input the relay-only bridge handed to the relay: its kind ("wake", "typed", a notice's) and its text.
#[derive(Debug)]
struct Relayed {
    kind: String,
    text: String,
}

/// Every wire in the relay's delivery store, as stored (a retired one read back from the archive).
fn wires(a: &Pipeline) -> Vec<serde_json::Value> {
    let Ok(db) = rusqlite::Connection::open(a.data.join("relay-spool.sqlite")) else { return vec![] };
    let Ok(mut q) = db.prepare("SELECT wire FROM deliveries ORDER BY rowid") else { return vec![] };
    let rows: Vec<String> = q.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    rows.into_iter()
        .map(|wire| {
            let value: serde_json::Value = serde_json::from_str(&wire).unwrap();
            match value["archive_ref"].as_str() {
                Some(r) => serde_json::from_slice(&heimdall_archive::store::read_log(&a.session, r).unwrap()).unwrap(),
                None => value,
            }
        })
        .collect()
}

/// The inputs handed to the relay, oldest first: the held copies (`hold_input`), one per relayed message.
fn relayed(a: &Pipeline) -> Vec<Relayed> {
    wires(a)
        .into_iter()
        .filter_map(|w| {
            let kind = w["held"].as_str()?.to_owned();
            let text = w["message"]["content"].as_array()?.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n");
            Some(Relayed { kind, text })
        })
        .collect()
}

/// The supervisor's queue for the relay thread (`emergency/held.json`): (kind, text) of each input it holds.
fn relay_queue(a: &Pipeline) -> Vec<(String, String)> {
    let Ok(bytes) = std::fs::read(a.data.join(agent::emergency::DIR).join("held.json")) else { return vec![] };
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes) else { return vec![] };
    v["held"].as_array().into_iter().flatten().map(|r| (r["kind"].as_str().unwrap_or("").to_owned(), r["text"].as_str().unwrap_or("").to_owned())).collect()
}

fn with<'a>(all: &'a [Relayed], what: &str) -> Vec<&'a Relayed> {
    all.iter().filter(|r| r.text.contains(what)).collect()
}

/// Waits until the relay was handed an input carrying every one of `all`.
fn until_relayed(a: &Pipeline, what: &str, all: &[&str]) {
    let began = Instant::now();
    while !relayed(a).iter().any(|r| all.iter().all(|t| r.text.contains(t))) {
        assert!(began.elapsed() < Duration::from_secs(10), "{what} never reached the relay: {:#?}\nevery wire: {:#?}", relayed(a), wires(a));
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Waits until the supervisor's queue for the relay thread holds an input carrying every one of `all`.
fn until_queued(a: &Pipeline, what: &str, all: &[&str]) {
    let began = Instant::now();
    while !relay_queue(a).iter().any(|(_, t)| all.iter().all(|w| t.contains(w))) {
        assert!(began.elapsed() < Duration::from_secs(10), "{what} never reached the relay's queue: {:#?}", relay_queue(a));
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The pipeline's own delivery records of drops: (joined to his words, lines).
fn deliveries(a: &Pipeline) -> Vec<(bool, String)> {
    a.index.evidence.records().unwrap().into_iter().filter(|r| r.kind == "notch_drop_delivery").map(|r| (r.payload["joined"] == true, r.payload["lines"].to_string())).collect()
}

fn wall_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64
}

/// The link alone, dropped onto the notch at the island's wall-clock moment `at_ms`: no image, so nothing is read for a
/// QR code and the conductor takes it at once.
fn link(at_ms: u64) -> ui::UiAction {
    ui::UiAction::Dropped(ui::drop::Dropped {
        items: vec![ui::drop::DropItem { kind: ui::drop::DropKind::Link, path: None, url: Some(URL.into()), text: None }],
        at_ms,
    })
}

/// `text`'s words spread evenly from `start` to `end` (capture clock), the last ending at `end`.
fn spread(text: &str, start: u64, end: u64) -> Vec<Word> {
    let n = text.split_whitespace().count() as u64;
    let slot = (end - start) / n;
    let mut words: Vec<Word> = text
        .split_whitespace()
        .enumerate()
        .map(|(i, w)| Word { text: w.into(), start_ns: start + i as u64 * slot, end_ns: start + (i as u64 + 1) * slot - slot / 5, confidence: 1. })
        .collect();
    words.last_mut().unwrap().end_ns = end;
    words
}

/// The relay-only rig as the app has it: the agent (the relay's bridge, no Pi) started and settled before anything is
/// dropped, and his speech placed on the real capture clock.
fn live_rig() -> (tempfile::TempDir, Pipeline, String) {
    let (t, mut a, mic) = rig(true);
    a.drops.live_clock = true;
    a.ensure_agent().unwrap();
    a.agent.as_ref().unwrap().barrier().unwrap();
    (t, a, mic)
}

/// Audio under his words, for the final's waveform.
fn ring(a: &mut Pipeline, mic: &str, start: u64, end: u64) {
    let from = start - 5 * S;
    a.audio.insert(mic.into(), AudioRing { start: from, samples: vec![0.01; ((end - from) / 62500) as usize].into() });
}

/// His 21:23 line on the capture clock, `drop_host` being the drop's moment there: the start, then a partial, with
/// `meanwhile` run after them (the grace timer while he speaks); then the end and the final. d1 says not for Heimdall.
fn speak_2123(a: &mut Pipeline, mic: &str, drop_host: u64, meanwhile: impl FnOnce(&mut Pipeline)) {
    let start = drop_host - START_BEFORE_MS * MS;
    let end = drop_host + END_MS * MS;
    assert!(end < capture::host_now_ns(), "his words are over on the capture clock, none ahead of it");
    let words = spread(WORDS, start, end);
    ring(a, mic, start, end);
    a.listen(ListenEvent::SpeechStart { source: mic.into(), host_time_ns: start }).unwrap();
    let partial = words[..4].to_vec();
    a.listen(ListenEvent::PartialTranscript { source: mic.into(), text: listen::Transcript::from_words(partial.clone()).text, words: partial, stable_words: 0 }).unwrap();
    meanwhile(a);
    a.listen(ListenEvent::SpeechEnd { source: mic.into(), host_time_ns: end }).unwrap();
    a.hooks.send.extend(Some(0.));
    let text = listen::Transcript::from_words(words.clone()).text;
    a.listen(ListenEvent::FinalUtterance { source: mic.into(), text, start_ns: start, end_ns: end, words, forced: false, end_of_turn_probability: 0.9 }).unwrap();
}

/// The exact 21:23 case: the link, dropped 887 ms into his speech whose start the conductor learned only after the
/// drop, is held past the grace's end (where it went alone live) and through his speech, and reaches the relay once,
/// in the one wake his final makes, with his words: never alone, never twice.
#[test]
fn bug_1214_2123_a_link_dropped_887ms_into_his_speech_reaches_the_relay_once_with_his_words() {
    let (_t, mut a, mic) = live_rig();
    let before = relayed(&a).len();
    // The island took it 12.065 s ago (its real wall-clock stamp); the capture clock's moment of it.
    let (now, host, wall) = (Instant::now(), capture::host_now_ns(), wall_ms());
    let dropped = now - Duration::from_millis(FINAL_HEARD_MS);
    let drop_host = host - FINAL_HEARD_MS * MS;
    a.action(link(wall - FINAL_HEARD_MS)).unwrap();
    assert!(a.drop_deadline().is_some(), "held");
    // Nothing of his speech had reached the conductor at the drop, and the drop is placed at the island's moment.
    let records = a.index.evidence.records().unwrap();
    let drop = records.iter().rev().find(|r| r.kind == "notch_drop").expect("the drop's record");
    assert_eq!(drop.payload["toby_speaking"], false, "his start reached the conductor after the drop: {}", drop.payload);
    assert!(drop.payload["handed_ms"].as_u64().unwrap() >= FINAL_HEARD_MS - 50, "placed at the island's stamp: {}", drop.payload);
    speak_2123(&mut a, &mic, drop_host, |a| {
        // Where it went alone live (grace + lag), and on through his speech: nothing goes.
        for at in [WENT_ALONE_MS, WENT_ALONE_MS + 100, PARTIAL_HEARD_MS + 4_000, END_MS - 1] {
            a.drop_tick_at(dropped + Duration::from_millis(at)).unwrap();
        }
        assert!(GRACE + DETECT_LAG < Duration::from_millis(WENT_ALONE_MS + 100), "the ticks pass the grace's end");
        a.agent.as_ref().unwrap().barrier().unwrap();
        assert!(with(&relayed(a), URL).is_empty(), "never relayed in the middle of his words: {:#?}", relayed(a));
        assert!(a.drop_deadline().is_some(), "still held for his words");
    });
    until_relayed(&a, "his words with the link", &[MARK, "dropped onto the notch as he said it", URL]);
    // Every limit passes: nothing more goes.
    a.drop_tick_at(Instant::now() + Duration::from_secs(60)).unwrap();
    a.agent.as_ref().unwrap().barrier().unwrap();
    let all = relayed(&a);
    let new = &all[before..];
    let link = with(new, URL);
    assert_eq!(link.len(), 1, "the link reached the relay once: {new:#?}");
    assert_eq!(link[0].kind, "wake", "as his spoken turn, not a typed drop of its own: {:#?}", link[0]);
    assert!(link[0].text.contains(MARK) && link[0].text.contains(&format!("- link: {URL}")), "one request, his words and the link: {}", link[0].text);
    assert!(!link[0].text.contains("image(s), shown to the cover agent"), "a link alone carries no image: {}", link[0].text);
    assert_eq!(with(new, MARK).len(), 1, "his words once: {new:#?}");
    assert!(!new.iter().any(|r| r.text.contains("dropped onto the notch:\n")), "never a standalone drop: {new:#?}");
    assert!(a.drop_deadline().is_none(), "nothing left waiting");
    // Admission: one joined delivery, none alone.
    let d = deliveries(&a);
    assert_eq!(d.iter().filter(|(joined, _)| *joined).count(), 1, "{d:?}");
    assert!(!d.iter().any(|(joined, _)| !joined), "{d:?}");
    // The supervisor's queue for the relay thread: the one input, his words with the link.
    until_queued(&a, "his words with the link", &[MARK, URL]);
    let queued = relay_queue(&a);
    let carrying: Vec<_> = queued.iter().filter(|(_, t)| t.contains(URL)).collect();
    assert_eq!(carrying.len(), 1, "once in the relay's queue: {queued:#?}");
    assert!(carrying[0].1.contains(MARK) && carrying[0].1.contains("dropped onto the notch as he said it"), "{:#?}", carrying[0]);
    a.tools.shutdown();
}

/// Control (silent): the same link with no speech at all waits the grace (3.6 s) and then reaches the relay once, alone,
/// as his typed message. The hold above comes from his speech, not from the link.
#[test]
fn control_a_link_dropped_in_silence_reaches_the_relay_alone_once_after_the_grace() {
    let (_t, mut a, _mic) = live_rig();
    let before = relayed(&a).len();
    let now = Instant::now();
    a.action(link(wall_ms())).unwrap();
    a.drop_tick_at(now + GRACE + DETECT_LAG - Duration::from_millis(100)).unwrap();
    a.agent.as_ref().unwrap().barrier().unwrap();
    assert!(with(&relayed(&a), URL).is_empty(), "nothing before the grace's end: {:#?}", relayed(&a));
    a.drop_tick_at(now + GRACE + DETECT_LAG + Duration::from_millis(100)).unwrap();
    until_relayed(&a, "the link alone", &["dropped onto the notch:\n", URL]);
    a.drop_tick_at(Instant::now() + Duration::from_secs(60)).unwrap();
    a.agent.as_ref().unwrap().barrier().unwrap();
    let all = relayed(&a);
    let link = with(&all[before..], URL);
    assert_eq!(link.len(), 1, "once: {all:#?}");
    assert_eq!(link[0].kind, "typed", "his typed message: {:#?}", link[0]);
    assert!(!link[0].text.contains("as he said it"), "{}", link[0].text);
    assert!(a.drop_deadline().is_none());
    let d = deliveries(&a);
    assert!(d.len() == 1 && !d[0].0, "one delivery, alone: {d:?}");
    until_queued(&a, "the link alone", &[URL]);
    assert_eq!(relay_queue(&a).iter().filter(|(_, t)| t.contains(URL)).count(), 1, "{:#?}", relay_queue(&a));
    a.tools.shutdown();
}

/// Control (silent, the other way): the same 21:23 speech with nothing dropped never reaches the relay. The wake in the
/// case above is the drop's.
#[test]
fn control_the_2123_speech_without_a_drop_reaches_the_relay_never() {
    let (_t, mut a, mic) = live_rig();
    let drop_host = capture::host_now_ns() - FINAL_HEARD_MS * MS;
    speak_2123(&mut a, &mic, drop_host, |_| {});
    a.drop_tick_at(Instant::now() + Duration::from_secs(60)).unwrap();
    a.agent.as_ref().unwrap().barrier().unwrap();
    assert!(with(&relayed(&a), MARK).is_empty(), "d1 said not for Heimdall and nothing was dropped: {:#?}", relayed(&a));
    assert!(!relay_queue(&a).iter().any(|(_, t)| t.contains(MARK)), "{:#?}", relay_queue(&a));
    assert!(deliveries(&a).is_empty());
    a.tools.shutdown();
}

/// Control (stale final): a final reaching the conductor after the drop, of speech that was over long before it (slow
/// transcription, delayed processing), never takes the link: no wake with those words, and the link goes alone once at
/// the grace's end.
#[test]
fn control_a_stale_final_never_takes_the_link_which_reaches_the_relay_alone_once() {
    let (_t, mut a, mic) = live_rig();
    let before = relayed(&a).len();
    let stale = "I was thinking about the build on main";
    let words = timed(stale, capture::host_now_ns() - 23 * S);
    let (start, end) = (words[0].start_ns, words.last().unwrap().end_ns);
    ring(&mut a, &mic, start, end);
    a.listen(ListenEvent::SpeechStart { source: mic.clone(), host_time_ns: start }).unwrap();
    a.listen(ListenEvent::SpeechEnd { source: mic.clone(), host_time_ns: end }).unwrap();
    let now = Instant::now();
    a.action(link(wall_ms())).unwrap();
    a.hooks.send.extend(Some(0.));
    let text = listen::Transcript::from_words(words.clone()).text;
    a.listen(ListenEvent::FinalUtterance { source: mic.clone(), text, start_ns: start, end_ns: end, words, forced: false, end_of_turn_probability: 0.9 }).unwrap();
    a.agent.as_ref().unwrap().barrier().unwrap();
    assert!(with(&relayed(&a), URL).is_empty(), "the stale final took the link: {:#?}", relayed(&a));
    assert!(a.drop_deadline().is_some(), "still waiting for the grace");
    a.drop_tick_at(now + GRACE + DETECT_LAG + Duration::from_millis(100)).unwrap();
    until_relayed(&a, "the link alone", &["dropped onto the notch:\n", URL]);
    a.drop_tick_at(Instant::now() + Duration::from_secs(60)).unwrap();
    a.agent.as_ref().unwrap().barrier().unwrap();
    let all = relayed(&a);
    let new = &all[before..];
    let link = with(new, URL);
    assert_eq!(link.len(), 1, "once: {new:#?}");
    assert_eq!(link[0].kind, "typed", "{:#?}", link[0]);
    assert!(!link[0].text.contains("thinking about the build") && !link[0].text.contains("as he said it"), "{}", link[0].text);
    assert!(with(new, "thinking about the build").is_empty(), "the stale words woke nothing: {new:#?}");
    let d = deliveries(&a);
    assert!(d.len() == 1 && !d[0].0, "one delivery, alone: {d:?}");
    a.tools.shutdown();
}
