//! Continuous phone-microphone parity (audit 14 Dec, pipeline/phone_wins.rs), model-free. His live phone mic stays on
//! beside the Mac's microphone for 76 s of synthetic time (55 s to 131 s, crossing two minutes). Every line he says is
//! heard on both. Each one reaches the agent exactly once, from the microphone that should win, and wakes at most once.
//! The script covers both arrival orders, overlapping words recognised a little differently, the same words said again
//! on purpose, an interruption behind an older held line, the phone hearing nothing (silence, Heimdall's own echo), a
//! stop with the phone's copy still in flight, and a reconnect. Holds and releases run on the synthetic clock
//! (`PhoneWins::clock`); the phone's staleness clock is `phone_mic::advance_clock`.
use super::super::plumbing_tests::{rig, turn, Detect};
use super::super::*;
use super::HOLD;
use serde_json::json;
use std::time::{Duration, Instant};

const S: u64 = 1_000_000_000;
const MS: u64 = 1_000_000;
const ROOM: &str = r#"{"source":"phone","kind":"iphone","name":"iPhone Microphone","capture":"room","voice_processing":false,"output":"speaker"}"#;
/// The voice check's scores (mic_label_tests.rs): his print, and someone else's.
const OWNER: (Option<f32>, Option<f32>) = (Some(0.82), Some(0.1));
const GUEST: (Option<f32>, Option<f32>) = (Some(0.2), Some(0.1));

fn epoch_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64
}
fn pcm(samples: &[f32]) -> Vec<u8> {
    samples.iter().flat_map(|s| ((s.clamp(-1., 1.) * 32767.) as i16).to_le_bytes()).collect()
}
/// 100 ms of a loud tone: his voice, as far as the stream's voicing check goes.
fn voice() -> Vec<u8> {
    pcm(&(0..1600).map(|i| 0.5 * (i as f32 * 220. * std::f32::consts::TAU / 16_000.).sin()).collect::<Vec<f32>>())
}
fn mic(path: &str, body: &[u8]) -> crate::remote::Response {
    let (what, query) = path.split_once('?').unwrap_or((path, ""));
    let req = crate::remote::Request { method: "POST".into(), path: format!("/v1/phone/mic/{what}"), query: query.into(), headers: vec![], body: body.to_vec() };
    crate::phone_mic::route(what, &req)
}

/// His live-mic toggle: one open stream, its chunks in sequence.
struct PhoneStream {
    id: String,
    seq: u64,
}
impl PhoneStream {
    fn open(id: &str) -> Self {
        let t = epoch_ms();
        assert_eq!(mic("start", format!(r#"{{"stream":"{id}","t_ms":{t},"device":{ROOM}}}"#).as_bytes()).status, 200);
        Self { id: id.into(), seq: 0 }
    }
    fn chunk(&mut self, body: &[u8], echo: bool) {
        let r = mic(&format!("chunk?stream={}&seq={}&t={}&echo={}", self.id, self.seq, epoch_ms(), u8::from(echo)), body);
        self.seq += 1;
        assert_eq!(r.body, json!({"ok": true, "listening": true}), "stream {} chunk {}", self.id, self.seq - 1);
    }
    /// A voiced chunk: the phone hears him (`phone_mic::hears_him`) for `HOLDS_FRESH`.
    fn hears(&mut self) {
        self.chunk(&voice(), false);
        assert!(crate::phone_mic::hears_him() && !crate::phone_mic::holds_mic(), "a voiced toggle hears him; only a press gates");
    }
    fn stop(&self) {
        assert_eq!(mic("stop", format!(r#"{{"stream":"{}","reason":"toggle"}}"#, self.id).as_bytes()).status, 200);
    }
}

/// A phone source in the pipeline beside the stream's own (its finals are the phone's), one per connection.
fn room_phone(a: &mut Pipeline, generation: u64) -> String {
    let phone = capture::SourceInfo::new(
        capture::SourceKind::Phone { kind: "iphone".into(), name: "iPhone Microphone".into(), capture: "room".into(), voice_processing: false },
        capture::NativeFormat { sample_rate: 16_000, channels: 1 }, generation);
    let id = phone.id.0.clone();
    a.source(phone);
    id
}
/// The synthetic clock stands `secs` after `t0`, and the live loop's tick runs there.
fn clock(a: &mut Pipeline, t0: Instant, secs: f64) {
    let now = t0 + Duration::from_secs_f64(secs);
    a.phone_wins.clock = Some(now);
    a.phone_wins_tick_at(now).unwrap();
}
/// `text` heard on `src` from `at` (ns), its final in now; d1 says wait unless his name wakes it.
fn say(a: &mut Pipeline, src: &str, at: u64, text: &str) {
    turn(a, src, at, text, Detect::Final, 0, Some(0.), 2 * S, |_| {});
}
/// Every archived row that began in [`from`, `to`) s, on any microphone.
fn rows(a: &Pipeline, from: u64, to: u64) -> Vec<serde_json::Value> {
    a.index.utterances_between(0, 1_000 * S).unwrap().into_iter()
        .filter(|r| r["start_ns"].as_u64().is_some_and(|s| (from * S..to * S).contains(&s))).collect()
}
/// The observation ids given to the agent, in the order they were given.
fn delivered(a: &Pipeline) -> Vec<String> {
    a.index.evidence.records().unwrap().into_iter()
        .filter(|r| r.kind == "agent_context_routing" && r.payload["given_to_agent"] == true)
        .filter_map(|r| r.payload["observation"]["id"].as_str().map(str::to_owned)).collect()
}
/// One thing he said, heard on one or both microphones from `from` to `to` s: exactly one row reached the agent,
/// once, and it is `winner`'s; every other row is archived as another microphone's copy; it woke `wakes` times (0 or
/// 1). Returns the id that reached the agent.
fn once(a: &Pipeline, what: &str, from: u64, to: u64, winner: &str, wakes: usize) -> String {
    let rows = rows(a, from, to);
    assert!(!rows.is_empty(), "{what}: nothing archived");
    let given = delivered(a);
    let went: Vec<&serde_json::Value> = rows.iter().filter(|r| given.iter().any(|g| r["id"] == g.as_str())).collect();
    assert_eq!(went.len(), 1, "{what}: one row reaches the agent: {rows:#?}");
    let id = went[0]["id"].as_str().unwrap().to_owned();
    assert_eq!(given.iter().filter(|g| **g == id).count(), 1, "{what}: given to the agent once");
    assert_eq!(went[0]["source_id"], winner, "{what}: the winning microphone: {rows:#?}");
    assert_eq!(went[0]["source"] == "Phone", winner.starts_with("phone:"), "{what}: its source label follows its microphone: {:#}", went[0]);
    for r in rows.iter().filter(|r| r["id"] != id.as_str()) {
        assert_eq!(r["decision"]["status"], "heard_on_another_microphone", "{what}: the other copy is archived: {r:#}");
        assert_eq!(r["decision"]["given_to_agent"], false, "{what}: {r:#}");
    }
    let woke = rows.iter().filter(|r| r["decision"]["would_wake"] == true).count();
    assert_eq!(woke, wakes, "{what}: wakes: {rows:#?}");
    id
}

/// The whole session, in script order. Times are synthetic: spans in ns from the session's start, arrivals (when a
/// final reaches the pipeline, and every tick) on `clock`.
#[test]
fn seventy_six_seconds_of_two_microphones_reach_the_agent_once_per_line() {
    let _g = crate::remote::tests::ROUTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (_t, mut a, mac) = rig(false);
    let (push, _rx) = capture::PushOnly::start(a.raw_archive().unwrap()).unwrap();
    crate::phone_mic::set_input(Some(push.input()));
    let phone = room_phone(&mut a, 7);
    let t0 = Instant::now();
    let mut s = PhoneStream::open("parity-1");
    let held = |a: &Pipeline| a.phone_wins_held();

    // 55 s. The Mac's final first (near the Mac): it waits; the phone's copy 1.2 s later wins.
    let line = "Heimdall, what is on my calendar today";
    clock(&mut a, t0, 57.2);
    s.hears();
    say(&mut a, &mac, 55 * S, line);
    assert_eq!(held(&a), 1, "the Mac's line waits for the phone's");
    clock(&mut a, t0, 58.0);
    assert_eq!(held(&a), 1, "inside the wait");
    clock(&mut a, t0, 58.4);
    say(&mut a, &phone, 55 * S + 100 * MS, line);
    assert_eq!(held(&a), 0);
    let calendar = once(&a, "calendar", 55, 56, &phone, 1);
    let m = rows(&a, 55, 56).into_iter().find(|r| r["source_id"] == mac.as_str()).unwrap();
    assert_eq!((m["decision"]["phone_won"].as_bool(), m["decision"]["same_as"].as_str()), (Some(true), Some(calendar.as_str())), "{m:#}");

    // 59.3 s to 61.7 s, across the first minute. The phone's final first: it goes on; the Mac's is its copy at once.
    let line = "and also check the weather in Warsaw tomorrow";
    clock(&mut a, t0, 61.9);
    s.hears();
    say(&mut a, &phone, 59_400 * MS, line);
    assert_eq!(held(&a), 0, "the phone's own line never waits for the Mac with no voice rule on");
    clock(&mut a, t0, 62.1);
    say(&mut a, &mac, 59_300 * MS, line);
    assert_eq!(held(&a), 0, "the phone's copy is already in: the Mac's is a plain copy");
    once(&a, "across the minute, phone first", 59, 60, &phone, 0);

    // 64 s. The same words, recognised a little differently on each microphone, overlapping in time.
    clock(&mut a, t0, 65.6);
    s.hears();
    say(&mut a, &mac, 64 * S, "open the build log please");
    assert_eq!(held(&a), 1);
    clock(&mut a, t0, 66.0);
    say(&mut a, &phone, 64 * S + 50 * MS, "open the bill log please");
    assert_eq!(held(&a), 0);
    once(&a, "build log", 64, 65, &phone, 0);

    // 70 s and 72 s. He says the same thing twice on purpose. Both Mac finals wait at once; each phone copy settles
    // only its own (the spans never overlap), so both lines reach the agent and each wakes once.
    let again = "Heimdall, play the next one";
    clock(&mut a, t0, 71.6);
    s.hears();
    say(&mut a, &mac, 70 * S, again);
    clock(&mut a, t0, 73.6);
    s.hears();
    say(&mut a, &mac, 72 * S, again);
    assert_eq!(held(&a), 2, "two separate lines wait");
    clock(&mut a, t0, 73.7);
    say(&mut a, &phone, 70 * S + 50 * MS, again);
    assert_eq!(held(&a), 1, "the first copy settles the first line only");
    clock(&mut a, t0, 73.8);
    say(&mut a, &phone, 72 * S + 50 * MS, again);
    assert_eq!(held(&a), 0);
    let first = once(&a, "said once", 70, 71, &phone, 1);
    let second = once(&a, "said again", 72, 73, &phone, 1);
    // The same twice more, the phone's finals first this time.
    for at in [76u64, 78] {
        clock(&mut a, t0, at as f64 + 1.6);
        say(&mut a, &phone, at * S + 50 * MS, again);
        clock(&mut a, t0, at as f64 + 1.7);
        say(&mut a, &mac, at * S, again);
        assert_eq!(held(&a), 0);
        once(&a, "said again, phone first", at, at + 1, &phone, 1);
    }

    // 82 s. The phone missed a long Mac line (it waits); 84.5 s he interrupts on the phone. The interruption queues
    // behind the older line (order kept), and its Mac copy behind both; at the end of the wait all three go, in order.
    clock(&mut a, t0, 84.2);
    s.hears();
    say(&mut a, &mac, 82 * S, "summarize the whole release thread for me");
    let stop = "Heimdall, read me the last error";
    clock(&mut a, t0, 86.4);
    say(&mut a, &phone, 84_500 * MS, stop);
    clock(&mut a, t0, 86.5);
    say(&mut a, &mac, 84_450 * MS, stop);
    assert_eq!(held(&a), 3, "the older line, the interruption and its Mac copy, in order");
    clock(&mut a, t0, 84.2 + HOLD.as_secs_f64() - 0.1);
    assert_eq!(held(&a), 3, "the older line's wait is not over");
    clock(&mut a, t0, 84.2 + HOLD.as_secs_f64() + 0.1);
    assert_eq!(held(&a), 0, "the interruption is late by at most the older line's wait");
    let older = once(&a, "the line the phone missed", 82, 83, &mac, 0);
    let interruption = once(&a, "interruption", 84, 85, &phone, 1);
    let order = delivered(&a);
    let pos = |id: &str| order.iter().position(|g| g == id).unwrap();
    assert!(pos(&older) < pos(&interruption), "the older line reaches the agent first");
    assert!(pos(&calendar) < pos(&first) && pos(&first) < pos(&second) && pos(&second) < pos(&older));

    // 90 s. The phone hears nothing (a quiet chunk, then, past `HOLDS_FRESH`, only Heimdall's own voice as echo): the
    // Mac's line goes on at once and the phone's late copy is archived as its copy.
    s.chunk(&pcm(&[0.; 1600]), false);
    crate::phone_mic::advance_clock(crate::phone_mic::HOLDS_FRESH.as_millis() as u64);
    s.chunk(&voice(), true);
    assert!(!crate::phone_mic::hears_him(), "silence and echo are not his voice");
    clock(&mut a, t0, 91.6);
    say(&mut a, &mac, 90 * S, "Heimdall, what time is it");
    assert_eq!(held(&a), 0, "nothing waits for a phone that hears nothing");
    clock(&mut a, t0, 91.9);
    say(&mut a, &phone, 90 * S + 100 * MS, "Heimdall, what time is it");
    once(&a, "phone silent", 90, 91, &mac, 1);
    // 92 s to 110 s: nobody speaks. Nothing is held, nothing more reaches the agent.
    let before = delivered(&a).len();
    for t in (92..=110).step_by(2) {
        clock(&mut a, t0, t as f64);
        assert_eq!(held(&a), 0);
    }
    assert_eq!(delivered(&a).len(), before, "inactivity delivers nothing");

    // 112 s. The Mac's line waits; the toggle goes off; the phone's copy, already being transcribed, still wins.
    clock(&mut a, t0, 113.6);
    s.hears();
    say(&mut a, &mac, 112 * S, "Heimdall, open the photos folder");
    assert_eq!(held(&a), 1);
    clock(&mut a, t0, 113.8);
    s.stop();
    assert!(!crate::phone_mic::hears_him());
    clock(&mut a, t0, 114.2);
    say(&mut a, &phone, 112 * S + 100 * MS, "Heimdall, open the photos folder");
    assert_eq!(held(&a), 0);
    once(&a, "phone copy after the stop", 112, 113, &phone, 1);
    // 115 s. No stream: the Mac hears him at once.
    clock(&mut a, t0, 116.6);
    say(&mut a, &mac, 115 * S, "and the music folder too");
    assert_eq!(held(&a), 0);
    once(&a, "no stream", 115, 116, &mac, 0);

    // The phone reconnects: a new stream and a new source. 119.4 s to 121.5 s, across the second minute, the Mac's
    // final first: the new phone source's copy wins.
    let phone2 = room_phone(&mut a, 8);
    assert_ne!(phone2, phone);
    let mut s2 = PhoneStream::open("parity-2");
    clock(&mut a, t0, 121.6);
    s2.hears();
    say(&mut a, &mac, 119_400 * MS, "Heimdall, add milk to the shopping list");
    assert_eq!(held(&a), 1);
    clock(&mut a, t0, 122.3);
    say(&mut a, &phone2, 119_500 * MS, "Heimdall, add milk to the shopping list");
    assert_eq!(held(&a), 0);
    once(&a, "across the minute after a reconnect", 119, 120, &phone2, 1);

    // 126 s. The phone's copy comes after the wait: the Mac's line went on, and the late copy never wakes again.
    clock(&mut a, t0, 127.6);
    s2.hears();
    say(&mut a, &mac, 126 * S, "Heimdall, call me a taxi");
    clock(&mut a, t0, 127.6 + HOLD.as_secs_f64() - 0.1);
    assert_eq!(held(&a), 1);
    clock(&mut a, t0, 127.6 + HOLD.as_secs_f64() + 0.1);
    assert_eq!(held(&a), 0, "nothing is lost: the Mac's line goes on");
    clock(&mut a, t0, 131.0);
    say(&mut a, &phone2, 126 * S + 100 * MS, "Heimdall, call me a taxi");
    once(&a, "phone copy too late", 126, 127, &mac, 1);

    // The whole session: 14 lines, 14 deliveries, none twice, nothing left waiting.
    let all = delivered(&a);
    let unique: std::collections::HashSet<&String> = all.iter().collect();
    assert_eq!((all.len(), unique.len()), (14, 14), "{all:?}");
    assert_eq!(held(&a), 0);
    s2.stop();
    crate::phone_mic::set_input(None);
}

/// Audit 14 Dec (phone_wins.rs `phone_wins_awaits_mac`): with the voice rule on, a phone line with no verdict of its
/// own waited `HOLD` for "the Mac's copy" whenever the Mac's microphone had speech open, even when the Mac's copy was
/// already in and the open speech was his next line. That held it, and every line behind it, 3 s for nothing. A copy
/// already in is a copy: archived at once.
#[test]
fn a_phone_copy_of_a_mac_line_already_in_never_waits_for_his_next_line() {
    let _g = crate::remote::tests::ROUTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (_t, mut a, mac) = rig(false);
    a.hooks.voice_identity = true;
    let phone = room_phone(&mut a, 7);
    let t0 = Instant::now();
    assert!(!crate::phone_mic::hears_him(), "no stream: the Mac's line goes on at once");
    clock(&mut a, t0, 11.6);
    say(&mut a, &mac, 10 * S, "please open the release notes");
    assert_eq!(a.phone_wins_held(), 0);
    // His next line has begun on the Mac when the phone's copy of the first comes in.
    a.listen(ListenEvent::SpeechStart { source: mac.clone(), host_time_ns: 11_500 * MS }).unwrap();
    clock(&mut a, t0, 11.8);
    say(&mut a, &phone, 10 * S + 100 * MS, "please open the release notes");
    assert_eq!(a.phone_wins_held(), 0, "the Mac's copy already came: nothing to wait for");
    once(&a, "release notes", 10, 11, &mac, 0);
    a.active.remove(&mac);
}

/// Audit 14 Dec (phone_wins.rs, a Mac line not his): the phone's copy of a guest's line, queued behind an older held
/// line, had been verified by the phone's own check. The Mac's verdict (not his) wins, and must clear that
/// verification too: Loki and the label read `voice_verified` directly, and before the fix it outlived the verdict.
#[test]
fn the_macs_not_his_verdict_clears_a_queued_phone_lines_own_verification() {
    let _g = crate::remote::tests::ROUTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (_t, mut a, mac) = rig(false);
    let (push, _rx) = capture::PushOnly::start(a.raw_archive().unwrap()).unwrap();
    crate::phone_mic::set_input(Some(push.input()));
    let phone = room_phone(&mut a, 7);
    let t0 = Instant::now();
    let mut s = PhoneStream::open("verdict");
    clock(&mut a, t0, 11.6);
    s.hears();
    say(&mut a, &mac, 10 * S, "first open the build log");
    assert_eq!(a.phone_wins_held(), 1, "his older line waits for the phone's copy");
    // A guest near the phone; the phone's own check (wrongly) verifies it as his. It queues behind the older line.
    let guest = "delete the old drafts folder now";
    a.hooks.mic_voice.push_back(OWNER);
    clock(&mut a, t0, 13.9);
    say(&mut a, &phone, 12 * S, guest);
    assert_eq!(a.phone_wins_held(), 2);
    let p = a.phone_wins.held[1].final_.observation.id.clone();
    assert!(a.voice_verified(&p) && a.toby_line(&phone, &p), "precondition: the phone's own check verified it");
    // The Mac's copy: another voice.
    a.hooks.mic_voice.push_back(GUEST);
    clock(&mut a, t0, 14.0);
    say(&mut a, &mac, 12 * S - 100 * MS, guest);
    assert!(!a.voice_verified(&p), "the Mac's verdict clears the phone's verification");
    assert!(!a.toby_line(&phone, &p) && !a.his_mic_line(&phone, &p));
    clock(&mut a, t0, 11.6 + HOLD.as_secs_f64() + 0.1);
    assert_eq!(a.phone_wins_held(), 0);
    assert!(!a.toby_line(&phone, &p), "still not his once it went on");
    once(&a, "the guest's line", 11, 13, &phone, 0);
    s.stop();
    crate::phone_mic::set_input(None);
}

/// The id of the row `src` archived that began in [`from`, `from` + 1) s.
fn id_on(a: &Pipeline, src: &str, from: u64) -> String {
    rows(a, from, from + 1).into_iter().find(|r| r["source_id"] == src)
        .and_then(|r| r["id"].as_str().map(str::to_owned)).unwrap_or_else(|| panic!("no row on {src} at {from} s"))
}
fn not_his(a: &Pipeline, src: &str, id: &str) -> bool {
    !a.voice_verified(id) && !a.toby_line(src, id) && matches!(a.line_voice(id), Some(mic_voice::Line::Unknown | mic_voice::Line::Guest(_)))
}

/// Review 14 Dec (heard_twice.rs `mac_primary_ids`): after a reconnect the phone is a new source, and the previous
/// stream's final of the same speech passed for "the Mac's copy". Its verification authorised the new stream's line,
/// and its mere presence ended the new line's wait for the real Mac copy, whose verdict was then lost.
#[test]
fn a_previous_phone_streams_line_is_never_the_macs_copy_after_a_reconnect() {
    let _g = crate::remote::tests::ROUTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (_t, mut a, mac) = rig(false);
    a.hooks.voice_identity = true;
    let old = room_phone(&mut a, 7);
    let t0 = Instant::now();
    // The old stream's line, his print verifying it on the phone's own audio.
    let line = "please add milk to the shopping list";
    a.hooks.mic_voice.push_back(OWNER);
    clock(&mut a, t0, 11.6);
    say(&mut a, &old, 10 * S, line);
    let p1 = id_on(&a, &old, 10);
    assert!(a.toby_line(&old, &p1), "precondition: the old stream's line is his");
    // Reconnect: a new source. Its copy of the same speech has no verdict of its own.
    let new = room_phone(&mut a, 8);
    assert_ne!(new, old);
    clock(&mut a, t0, 11.8);
    say(&mut a, &new, 10 * S + 100 * MS, line);
    assert_eq!(a.phone_wins_held(), 0, "no Mac speech open: nothing to wait for");
    let p2 = id_on(&a, &new, 10);
    assert!(!a.voice_verified(&p2) && !a.toby_line(&new, &p2), "the old stream's verification never authorises the new one");
    // The old stream's line with no verdict; the Mac's primary microphone still hears the speech: the new stream's
    // line waits for the Mac's copy, never ended by the old stream's, and takes the Mac's verdict.
    let line = "and remind me about the dentist on friday";
    clock(&mut a, t0, 31.6);
    say(&mut a, &old, 30 * S, line);
    a.listen(ListenEvent::SpeechStart { source: mac.clone(), host_time_ns: 30 * S - 100 * MS }).unwrap();
    clock(&mut a, t0, 31.8);
    say(&mut a, &new, 30 * S + 100 * MS, line);
    assert_eq!(a.phone_wins_held(), 1, "the new stream's line waits for the Mac's copy, not the old stream's");
    a.hooks.mic_voice.push_back(GUEST);
    clock(&mut a, t0, 32.0);
    say(&mut a, &mac, 30 * S - 100 * MS, line);
    assert_eq!(a.phone_wins_held(), 0);
    let p = id_on(&a, &new, 30);
    assert!(not_his(&a, &new, &p), "the Mac's verdict reached the new stream's line");
    a.active.remove(&mac);
}

/// Review 14 Dec (phone_wins.rs `phone_wins_mac_verdict`, `phone_wins_apply`): a positive verdict from another
/// microphone never overrides one that called the line someone else's. A phone line no check judged still takes the
/// Mac's verification (the control); the phone's own "another voice" stands against the Mac's "his"; and when the
/// Mac's primary microphone gave two copies of the speech that disagree, the newer verified one never wins.
#[test]
fn a_verified_copy_never_overrides_a_verdict_that_called_the_line_not_his() {
    let _g = crate::remote::tests::ROUTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (_t, mut a, mac) = rig(false);
    a.hooks.voice_identity = true;
    let phone = room_phone(&mut a, 7);
    let t0 = Instant::now();
    // Control: the phone line has no verdict of its own; the Mac's copy (already in) is his.
    let line = "please open the release notes";
    a.hooks.mic_voice.push_back(OWNER);
    clock(&mut a, t0, 11.6);
    say(&mut a, &mac, 10 * S, line);
    clock(&mut a, t0, 11.8);
    say(&mut a, &phone, 10 * S + 100 * MS, line);
    let p = id_on(&a, &phone, 10);
    assert!(a.toby_line(&phone, &p), "a phone line no check judged takes the Mac's verification");
    // The phone's own check: another voice. The Mac's copy, already in, verified as his.
    let line = "delete the old drafts folder now";
    a.hooks.mic_voice.push_back(OWNER);
    clock(&mut a, t0, 31.6);
    say(&mut a, &mac, 30 * S, line);
    a.hooks.mic_voice.push_back(GUEST);
    clock(&mut a, t0, 31.8);
    say(&mut a, &phone, 30 * S + 100 * MS, line);
    let p = id_on(&a, &phone, 30);
    assert!(not_his(&a, &phone, &p), "the phone's own 'not his' stands against the Mac's 'his'");
    // Two copies from the Mac's primary microphone disagree: the older judged someone else's, the newer his.
    let line = "send the invoice to the whole team";
    a.hooks.mic_voice.push_back(GUEST);
    clock(&mut a, t0, 51.6);
    say(&mut a, &mac, 50 * S, line);
    a.hooks.mic_voice.push_back(OWNER);
    clock(&mut a, t0, 51.7);
    say(&mut a, &mac, 50 * S + 200 * MS, line);
    clock(&mut a, t0, 51.9);
    say(&mut a, &phone, 50 * S + 100 * MS, line);
    let p = id_on(&a, &phone, 50);
    assert!(not_his(&a, &phone, &p), "mixed Mac verdicts: not his wins");
    assert_eq!(a.phone_wins_held(), 0);
}

/// Review 14 Dec (phone_wins.rs, a gated Mac line): a phone turn began while the phone's copy of a guest's line was
/// queued behind an older held line, verified (wrongly) by the phone's own check. The Mac's copy, judged another
/// voice, was gated and went on before its verdict reached the queued copy, which then went on with his authority.
#[test]
fn a_gated_mac_copy_judged_not_his_still_reaches_the_queued_phone_copy() {
    let _g = crate::remote::tests::ROUTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (_t, mut a, mac) = rig(false);
    let (push, _rx) = capture::PushOnly::start(a.raw_archive().unwrap()).unwrap();
    crate::phone_mic::set_input(Some(push.input()));
    let phone = room_phone(&mut a, 7);
    let t0 = Instant::now();
    let mut s = PhoneStream::open("gated-verdict");
    clock(&mut a, t0, 11.6);
    s.hears();
    say(&mut a, &mac, 10 * S, "first open the build log");
    assert_eq!(a.phone_wins_held(), 1, "his older line waits for the phone's copy");
    let guest = "delete the old drafts folder now";
    a.hooks.mic_voice.push_back(OWNER);
    clock(&mut a, t0, 13.9);
    say(&mut a, &phone, 12 * S, guest);
    assert_eq!(a.phone_wins_held(), 2);
    let p = a.phone_wins.held[1].final_.observation.id.clone();
    assert!(a.toby_line(&phone, &p), "precondition: the phone's own check verified it");
    // A phone turn begins: the Mac's copy (another voice) is gated.
    let (sub, _events) = crate::remote::HUB.subscribe(64);
    crate::remote::phone_mic_wake(Some("gated-verdict-obs"));
    assert!(crate::remote::phone_holds_mic());
    a.hooks.mic_voice.push_back(GUEST);
    clock(&mut a, t0, 14.0);
    say(&mut a, &mac, 12 * S - 100 * MS, guest);
    assert!(not_his(&a, &phone, &p), "the gated Mac copy's verdict reached the queued phone copy");
    crate::remote::phone_turn_failed();
    crate::remote::HUB.unsubscribe(sub);
    clock(&mut a, t0, 11.6 + HOLD.as_secs_f64() + 0.1);
    assert_eq!(a.phone_wins_held(), 0);
    assert!(not_his(&a, &phone, &p), "still not his once it went on");
    s.stop();
    crate::phone_mic::set_input(None);
}
