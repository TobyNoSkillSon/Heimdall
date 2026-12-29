//! Bug note 2026-12-15T02-53-07 (review of the first fix, 15 Dec): the receipt path of a task result's reply, end to
//! end in the app. The relay's final answer and its `speak` lines go through `Host::say_as` and the real speech queue;
//! the phone's playback events through `remote::phone_told`'s hooks; held lines through the speech policy. What reaches
//! `t3::told` is read from `Tools::test_receipts`: "played" and "quiet" settle a result, "unheard" is the explicit miss
//! that offers it once more, "in_flight" holds it.
use super::*;
use crate::bridge::Tools;
use crate::remote::phone_told;
use agent::mcp::ToolHost as _;
use std::time::{Duration, Instant};

const BUGNOTES: &str = "notice-bugnotes-result";
const NEON: &str = "notice-neon-cleanup-result";
const CACHE: &str = "notice-cache-result";

struct Synth(crossbeam_channel::Sender<String>);
impl speak::Synthesizer for Synth {
    fn synthesize(&mut self, text: &str, _: &str, cancel: &dyn Fn() -> bool) -> Result<speak::Audio> {
        let _ = self.0.send(text.into());
        // A line that plays until it is cut (talked over, Stop).
        if text.starts_with("Hold on") {
            let began = Instant::now();
            while !cancel() {
                anyhow::ensure!(began.elapsed() < Duration::from_secs(5), "never cancelled");
                std::thread::sleep(Duration::from_millis(2));
            }
            anyhow::bail!("speech interrupted");
        }
        Ok(speak::Audio { samples: if text.starts_with("Silent fixture") { Vec::new() } else { vec![0.1; 160] }, sample_rate: 16000, first_audio_ms: 0., synthesis_ms: 1. })
    }
}
struct Output;
impl speak::AudioOutput for Output {
    fn output(&mut self, _: &speak::Audio, _: &dyn Fn() -> bool) -> Result<()> { Ok(()) }
}
struct Lab {
    _dir: tempfile::TempDir,
    tools: Tools,
    started: crossbeam_channel::Receiver<String>,
}
fn lab() -> Lab {
    let dir = tempfile::tempdir().unwrap();
    let tools = Tools::new(dir.path(), dir.path());
    tools.mcp_actions.attach(ui::Ui::handle(), Arc::new(|_, _, _| Ok(())), Arc::new(|_, _| Ok(())), Arc::new(|_, _| Ok(()))).unwrap();
    let (tx, started) = crossbeam_channel::unbounded();
    tools.test_guarded_speech_queue(Synth(tx), Output);
    tools.toby.set_quiet(Duration::ZERO);
    Lab { _dir: dir, tools, started }
}
/// The relay's final answer to the one task result of relay input `input` (`emergency`'s `with_reply_input`).
fn final_answer(l: &Lab, input: &str, text: &str) {
    Tools::with_reply_input(Some(input), || l.tools.agent_final_answer_from(text, "stop", &[])).unwrap();
}
fn receipts(l: &Lab, input: &str) -> Vec<&'static str> {
    l.tools.test_receipts.lock().unwrap().iter().filter(|(i, _)| i == input).map(|(_, k)| *k).collect()
}
fn synthesis_started(l: &Lab) {
    l.started.recv_timeout(Duration::from_secs(5)).expect("synthesis started");
}
fn wav(secs: f64) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(crate::remote::wav_bytes(&vec![0.; (16000. * secs) as usize], 16000).unwrap())
}
fn now_s() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64()
}

/// 15 Dec 02:48 / 02:51:59: an earlier, unrelated result (the Neon cleanup) was told and played; the Bugnotes result
/// that came after is told only by its own reply's playback, never when queued, never by Neon's. The relay answering
/// it again (a duplicate) tells it no second time and brings nothing back.
#[test]
fn a_result_is_told_by_its_own_reply_playing_never_when_queued_or_by_an_earlier_results_reply() {
    let l = lab();
    final_answer(&l, NEON, "The Neon cleanup freed 41 GB.");
    l.tools.test_finish_speech().unwrap();
    assert_eq!(receipts(&l, NEON), ["in_flight", "in_flight", "played"]);
    final_answer(&l, BUGNOTES, "The Bugnotes investigation finished: three fixed, five still open.");
    assert_eq!(receipts(&l, BUGNOTES), ["in_flight", "in_flight"], "queued is on its way, not heard; Neon's receipt counts nothing here");
    l.tools.test_finish_speech().unwrap();
    assert_eq!(receipts(&l, BUGNOTES), ["in_flight", "in_flight", "played"]);
    // A duplicate answer to the same result: no second "played", no miss. Its words repeat what already played, so
    // the reply path says nothing again (run 410/411: waiting for that line timed out because there is none): no line
    // starts, and none is waited for.
    while l.started.try_recv().is_ok() {}
    final_answer(&l, BUGNOTES, "NO_REPLY");
    final_answer(&l, BUGNOTES, "The Bugnotes investigation finished.");
    assert!(l.started.recv_timeout(Duration::from_millis(500)).is_err(), "the repeated answer is never played a second time");
    let got = receipts(&l, BUGNOTES);
    assert_eq!(got.iter().filter(|k| **k == "played").count(), 1, "{got:?}");
    assert!(!got.contains(&"unheard") && !got.contains(&"quiet"), "{got:?}");
    assert_eq!(receipts(&l, NEON), ["in_flight", "in_flight", "played"], "Bugnotes' answers touch nothing of Neon's");
}

/// The case the first fix got wrong: the result said with `speak` in its own single-result turn, then NO_REPLY. The
/// NO_REPLY is no miss while that line is on its way, and its playback settles the result: never offered again. A
/// `speak` line the relay's tools named for no result (a steered turn's, any other) settles nothing: NO_REPLY is a miss.
#[test]
fn a_result_said_with_speak_then_no_reply_is_settled_by_that_line_alone() {
    let l = lab();
    let p = l.tools.agent_enabled.permit().unwrap();
    let line = "Bugnotes is done: three fixed, five still open.";
    Tools::speak_answers(&p, line, BUGNOTES);
    l.tools.speak_replay_now(line, "en", "act-bugnotes-1", &p, false).unwrap();
    final_answer(&l, BUGNOTES, "NO_REPLY");
    assert_eq!(receipts(&l, BUGNOTES), ["in_flight", "in_flight"], "the line is on its way: NO_REPLY is no miss yet");
    l.tools.test_finish_speech().unwrap();
    assert_eq!(receipts(&l, BUGNOTES), ["in_flight", "in_flight", "played"]);
    let other = "Checking the cache now.";
    l.tools.speak_replay_now(other, "en", "act-cache-1", &p, false).unwrap();
    final_answer(&l, CACHE, "NO_REPLY");
    l.tools.test_finish_speech().unwrap();
    assert_eq!(receipts(&l, CACHE), ["unheard"], "an unrelated spoken line is never this result's receipt");
}

/// Review of the second fix: a `speak` link names its own call (its permit), never its words: the same words from
/// another call are not that result's line, and a stale link is cleared when its permit's next call begins.
#[test]
fn a_speak_link_is_the_calls_own_never_the_same_words_from_another_call() {
    let l = lab();
    let named = l.tools.agent_enabled.permit().unwrap();
    let other = l.tools.agent_enabled.permit().unwrap();
    let line = "Bugnotes is done.";
    Tools::speak_answers(&named, line, BUGNOTES);
    l.tools.speak_replay_now(line, "en", "act-other-1", &other, false).unwrap();
    l.tools.test_finish_speech().unwrap();
    final_answer(&l, BUGNOTES, "NO_REPLY");
    assert_eq!(receipts(&l, BUGNOTES), ["unheard"], "another call's line with the same words is never its receipt");
    Tools::speak_answers_clear(&named);
    assert_eq!(Tools::take_speak_answers(&named, line), None, "cleared by the next call of that permit");
    assert_eq!(receipts(&l, BUGNOTES), ["unheard"], "missed once; nothing more");
}

/// Review of the second fix: the result's own turn spoke a line not linked to it (its link not read in time, another
/// call): that line may have answered it, so the silent answer is unconfirmed, never a miss, and a linked line of it cut
/// later is no miss either. A turn whose lines were all linked misses as before.
#[test]
fn an_unlinked_line_of_the_results_own_turn_leaves_its_silent_answer_unconfirmed() {
    let l = lab();
    Tools::with_turn_speaks(1, || final_answer(&l, BUGNOTES, "NO_REPLY"));
    assert_eq!(receipts(&l, BUGNOTES), ["in_flight"], "unconfirmed, not missed");
    let p = l.tools.agent_enabled.permit().unwrap();
    let line = "Hold on, the Neon cleanup is done.";
    Tools::speak_answers(&p, line, NEON);
    l.tools.speak_replay_now(line, "en", "act-neon-unsure", &p, false).unwrap();
    synthesis_started(&l);
    Tools::with_turn_speaks(2, || final_answer(&l, NEON, "NO_REPLY"));
    l.tools.talked_over();
    l.tools.test_finish_speech().unwrap();
    assert_eq!(receipts(&l, NEON), ["in_flight", "in_flight"], "its linked line cut, the other may have told it");
    Tools::with_turn_speaks(0, || final_answer(&l, CACHE, "NO_REPLY"));
    assert_eq!(receipts(&l, CACHE), ["unheard"]);
}

/// Review of the second fix: a result a silent busy turn missed (`answer_missed`) is given once; one already told, or
/// with a line of it still on its way, is not taken back.
#[test]
fn a_missed_result_is_given_once_and_never_after_it_was_told_or_while_a_line_is_out() {
    let l = lab();
    l.tools.answer_missed(BUGNOTES);
    l.tools.answer_missed(BUGNOTES);
    final_answer(&l, BUGNOTES, "NO_REPLY");
    assert_eq!(receipts(&l, BUGNOTES), ["unheard"], "once, whoever gives it again");
    final_answer(&l, NEON, "The Neon cleanup freed 41 GB.");
    l.tools.test_finish_speech().unwrap();
    l.tools.answer_missed(NEON);
    assert_eq!(receipts(&l, NEON), ["in_flight", "in_flight", "played"], "told: a later silent turn takes nothing back");
    l.tools.answer_out(CACHE);
    l.tools.answer_missed(CACHE);
    assert_eq!(receipts(&l, CACHE), ["in_flight"], "a line of it on its way: no miss");
}

/// Integrated review (15 Dec): a reply Loki held for Heimdall's return (`loki::Loki::hold_heimdall`, which counts it
/// out) makes its turn's NO_REPLY no miss; said at the return (`Tools::with_line_out`), its own end decides, counted
/// once: played, it is told; talked over, a miss once. Dropped unsaid (`answer_dropped`), a miss once.
#[test]
fn a_reply_loki_held_is_decided_by_its_saying_at_the_return() {
    use crate::bridge::speech_policy::Provenance;
    let held = |l: &Lab, input: &str| {
        l.tools.answer_out(input);
        final_answer(l, input, "NO_REPLY");
    };
    let say_back = |l: &Lab, input: &str, text: &str| {
        let p = l.tools.agent_enabled.permit().unwrap();
        let back = Provenance { answers: Some(input.into()), ..Provenance::default() };
        back.scope(|| Tools::with_line_out(|| l.tools.mcp_actions.say(&l.tools, text, "en", "loki-note:test", &p))).unwrap();
    };
    let l = lab();
    held(&l, BUGNOTES);
    assert_eq!(receipts(&l, BUGNOTES), ["in_flight", "in_flight"], "held: on its way, the NO_REPLY no miss");
    say_back(&l, BUGNOTES, "The Bugnotes investigation finished: five issues open.");
    l.tools.test_finish_speech().unwrap();
    assert_eq!(receipts(&l, BUGNOTES), ["in_flight", "in_flight", "played"]);

    let l = lab();
    held(&l, NEON);
    say_back(&l, NEON, "Hold on: the Neon cleanup freed 41 GB.");
    synthesis_started(&l);
    l.tools.talked_over();
    l.tools.test_finish_speech().unwrap();
    assert_eq!(receipts(&l, NEON), ["in_flight", "in_flight", "unheard"]);

    let l = lab();
    held(&l, CACHE);
    l.tools.answer_end(CACHE, crate::bridge::speech_gate::Reach::Unheard, "The cache is cleared.", true);
    l.tools.answer_end(CACHE, crate::bridge::speech_gate::Reach::Unheard, "The cache is cleared.", true);
    assert_eq!(receipts(&l, CACHE), ["in_flight", "in_flight", "unheard"], "dropped at quit or stale: a miss, once");
}

/// A `speak` line of the result's turn cut before the turn's own answer: no miss yet (the answer may still tell it);
/// the answer then playing settles it, once.
#[test]
fn a_cut_speak_line_waits_for_the_turns_answer_which_decides() {
    let l = lab();
    let p = l.tools.agent_enabled.permit().unwrap();
    let line = "Hold on, the Bugnotes result is in.";
    Tools::speak_answers(&p, line, BUGNOTES);
    l.tools.speak_replay_now(line, "en", "act-bugnotes-2", &p, false).unwrap();
    synthesis_started(&l);
    // Cut with no Stop of his and Speaking on (the queue cancelled under it): a miss of that line.
    l.tools.stop_speech();
    l.tools.test_finish_speech().unwrap();
    assert_eq!(receipts(&l, BUGNOTES), ["in_flight"], "the turn's answer is still to come");
    final_answer(&l, BUGNOTES, "Bugnotes finished: three fixed, five still open.");
    l.tools.test_finish_speech().unwrap();
    assert_eq!(receipts(&l, BUGNOTES), ["in_flight", "in_flight", "in_flight", "played"]);
}

/// Interruption: his words over the reply are a miss, offered once; his Stop and Speaking off are his quiet, never
/// offered again and never heard.
#[test]
fn talked_over_is_a_miss_once_and_his_stop_or_speaking_off_is_quiet() {
    let l = lab();
    final_answer(&l, BUGNOTES, "Hold on: the Bugnotes investigation finished with five issues open.");
    synthesis_started(&l);
    l.tools.talked_over();
    l.tools.test_finish_speech().unwrap();
    assert_eq!(receipts(&l, BUGNOTES), ["in_flight", "in_flight", "unheard"]);

    let l = lab();
    final_answer(&l, NEON, "Hold on: the Neon cleanup freed 41 GB.");
    synthesis_started(&l);
    let _ = l.tools.stop_pressed();
    l.tools.test_finish_speech().unwrap();
    assert_eq!(receipts(&l, NEON), ["in_flight", "in_flight", "quiet"]);

    let l = lab();
    l.tools.enabled.store(false, std::sync::atomic::Ordering::Release);
    final_answer(&l, CACHE, "The cache is cleared.");
    assert_eq!(receipts(&l, CACHE), ["quiet"], "shown with Speaking off: settled, nothing more");
}

/// A reply held for the arrival settle is on its way: said later, it is told by that playback (never counted twice);
/// dropped unsaid (stale), it is a miss, once.
#[test]
fn a_held_reply_is_told_when_its_replay_plays_and_missed_when_it_is_dropped() {
    let l = lab();
    l.tools.speech_policy.arrived(capture::host_now_ns());
    final_answer(&l, BUGNOTES, "The Bugnotes investigation finished: three fixed, five still open.");
    assert_eq!(receipts(&l, BUGNOTES), ["in_flight", "in_flight"], "held: on its way");
    l.tools.speech_policy.test_age_held(90 * 1_000_000_000);
    l.tools.mcp_actions.replay_held(&l.tools);
    l.tools.test_finish_speech().unwrap();
    assert_eq!(receipts(&l, BUGNOTES), ["in_flight", "in_flight", "played"]);

    let l = lab();
    l.tools.speech_policy.arrived(capture::host_now_ns());
    final_answer(&l, NEON, "The Neon cleanup freed 41 GB.");
    l.tools.speech_policy.test_age_held(600 * 1_000_000_000);
    l.tools.mcp_actions.replay_held(&l.tools);
    assert_eq!(receipts(&l, NEON), ["in_flight", "in_flight", "unheard"]);
}

/// The phone (build 40's `playback_end`): a reply sent to the phone is on its way, not heard. Only the phone finishing
/// that line, for its own turn, tells it; an earlier result's end (Neon's turn), an end naming no turn, or its own
/// turn's end too early to be this line's attest nothing. Talked over on the phone: a miss, once. His Stop on the
/// phone: quiet.
#[test]
#[cfg(feature = "phone")]
fn the_phone_tells_a_result_only_when_it_finished_that_reply_for_its_turn() {
    const TURN_NEON: &str = "aaaa1111-0001";
    const TURN_BUG: &str = "bbbb2222-0002";
    const TURN_CACHE: &str = "cccc3333-0003";
    let l = lab();
    let neon = "The Neon cleanup freed 41 GB.";
    phone_told::answering(Some(NEON), || phone_told::sending(Some(TURN_NEON), neon));
    l.tools.answer_out(NEON);
    phone_told::published("speak", &serde_json::json!({"turn": TURN_NEON, "text": neon, "audio": wav(0.2)}), 1);
    phone_told::phone_event("playback_end", Some(TURN_NEON), "finished", now_s());
    l.tools.settle_answer_lines();
    assert_eq!(receipts(&l, NEON), ["in_flight", "played"]);

    let bug = "The Bugnotes investigation finished: three fixed, five still open.";
    phone_told::answering(Some(BUGNOTES), || phone_told::sending(Some(TURN_BUG), bug));
    l.tools.answer_out(BUGNOTES);
    final_answer(&l, BUGNOTES, "NO_REPLY");
    phone_told::published("speak_part", &serde_json::json!({"turn": TURN_BUG, "line": "l1-9", "part": 0, "text": "The Bugnotes investigation finished.", "audio": wav(3.)}), 1);
    phone_told::published("speak", &serde_json::json!({"turn": TURN_BUG, "line": "l1-9", "parts": 1, "text": bug, "audio": wav(3.)}), 1);
    phone_told::phone_event("playback_end", Some(TURN_NEON), "finished", now_s());
    phone_told::phone_event("playback_end", None, "finished", now_s());
    phone_told::phone_event("playback_end", Some(TURN_BUG), "finished", now_s());
    l.tools.settle_answer_lines();
    assert_eq!(receipts(&l, BUGNOTES), ["in_flight", "in_flight"], "sent, and ends that are not this line's: on its way");
    phone_told::phone_event("playback_end", Some(TURN_BUG), "cut_off:talk_over", now_s());
    l.tools.settle_answer_lines();
    phone_told::phone_event("playback_end", Some(TURN_BUG), "cut_off:talk_over", now_s());
    l.tools.settle_answer_lines();
    assert_eq!(receipts(&l, BUGNOTES), ["in_flight", "in_flight", "unheard"], "a miss, once");

    let cache = "The cache is cleared.";
    phone_told::answering(Some(CACHE), || phone_told::sending(Some(TURN_CACHE), cache));
    l.tools.answer_out(CACHE);
    phone_told::published("speak", &serde_json::json!({"turn": TURN_CACHE, "text": cache, "audio": wav(2.)}), 1);
    phone_told::phone_event("playback_end", Some(TURN_CACHE), "cut_off:stopped_by_toby", now_s());
    final_answer(&l, CACHE, "NO_REPLY");
    assert_eq!(receipts(&l, CACHE), ["in_flight", "quiet"], "his Stop: settled, the NO_REPLY after it no miss");
    assert_eq!(receipts(&l, NEON), ["in_flight", "played"], "nothing later touches Neon's");

    // Review of the second fix: a line no phone turn names (outside a phone turn and its 15-minute window) gets no end
    // of its own: unconfirmed, never heard, never lost by the clock. A drop known for it (sent as text only) is a miss.
    const LATE: &str = "notice-late-result";
    const DROPPED: &str = "notice-dropped-result";
    let late = "The late result is in.";
    phone_told::answering(Some(LATE), || phone_told::sending(None, late));
    l.tools.answer_out(LATE);
    phone_told::published("speak", &serde_json::json!({"text": late, "audio": wav(1.)}), 1);
    phone_told::phone_event("playback_end", None, "finished", now_s());
    final_answer(&l, LATE, "NO_REPLY");
    assert_eq!(receipts(&l, LATE), ["in_flight", "in_flight"], "unconfirmed: on its way, never heard");
    let dropped = "The dropped result is in.";
    phone_told::answering(Some(DROPPED), || phone_told::sending(None, dropped));
    l.tools.answer_out(DROPPED);
    phone_told::published("speak", &serde_json::json!({"text": dropped}), 1);
    final_answer(&l, DROPPED, "NO_REPLY");
    assert_eq!(receipts(&l, DROPPED), ["in_flight", "unheard"], "sent as text only: a miss, once");
}

// 15 Dec 02:51. A successful producer with no output is a miss. Follow the
// actual queue and terminal drain, then replay the duplicate completion.
#[test]
fn empty_output_marks_only_the_silent_milestone_for_one_retry() {
    let l = lab();
    final_answer(&l, NEON, "The previous task finished.");
    l.tools.test_finish_speech().unwrap();
    final_answer(&l, BUGNOTES, "Silent fixture completed.");
    let _ = l.tools.test_finish_speech();
    assert_eq!(receipts(&l, BUGNOTES), ["in_flight", "in_flight", "unheard"]);
    l.tools.answer_missed(BUGNOTES);
    final_answer(&l, BUGNOTES, "NO_REPLY");
    assert_eq!(receipts(&l, BUGNOTES), ["in_flight", "in_flight", "unheard"]);
    assert_eq!(receipts(&l, NEON), ["in_flight", "in_flight", "played"]);
    final_answer(&l, "notice-bugnotes-retry", "The investigation finished.");
    l.tools.test_finish_speech().unwrap();
    assert_eq!(receipts(&l, "notice-bugnotes-retry"), ["in_flight", "in_flight", "played"]);
}

#[test]
fn task_receipt_only_logs_opaque_delivery_keys() {
    let key = t3::told::delivery_key("terminal:thread:run:done");
    assert_eq!(Tools::result_receipt_key(&key), Some(key.as_str()));
    assert_eq!(Tools::result_receipt_key(&format!("{key}:held")), Some(key.as_str()));
    for invalid in ["notice-private text", "task:private", &format!("{key}\n"), &format!("notice-{}", "z".repeat(64))] {
        assert_eq!(Tools::result_receipt_key(invalid), None);
    }
}

// Replay from the durable registration boundary. T3's tasks.rs covers creation
// of these rows from a worker. No worker connection, model or audio device.
#[tokio::test]
async fn progress_then_completion_through_queue_receipts_and_retry_outbox() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use t3::told::{delivery_key, milestone, REOFFER};
    struct Device(Arc<AtomicBool>);
    impl speak::AudioOutput for Device {
        fn output(&mut self, _: &speak::Audio, _: &dyn Fn() -> bool) -> Result<()> {
            anyhow::ensure!(!self.0.swap(false, Ordering::SeqCst), "fixture output failed");
            Ok(())
        }
    }

    for case in ["silent", "empty", "failed", "cut", "played", "quiet", "late played", "late quiet", "miss twice"] {
        let l = lab();
        let fail = Arc::new(AtomicBool::new(false));
        let (tx, started) = crossbeam_channel::unbounded();
        l.tools.test_guarded_speech_queue(Synth(tx), Device(fail.clone()));
        let (sent, delivered) = crossbeam_channel::unbounded();
        let blocked = Arc::new(AtomicBool::new(false));
        let offline = blocked.clone();
        let w = l.tools.mcp_actions.attach(ui::Ui::handle(), Arc::new(move |id, _, _| {
            anyhow::ensure!(!offline.load(Ordering::SeqCst), "fixture offline");
            sent.send(id.to_owned()).unwrap();
            Ok(())
        }), Arc::new(|_, _| Ok(())), Arc::new(|_, _| Ok(()))).unwrap();
        w.set_reoffers(Some(0));
        let p = l.tools.agent_enabled.permit().unwrap();
        let db = rusqlite::Connection::open(l._dir.path().join("agent/t3-workers.sqlite")).unwrap();
        let offer = |run: &str, text: &str| {
            let id = milestone("bugnotes", run, "completed");
            let key = delivery_key(&id);
            db.execute("INSERT INTO told_milestones VALUES(?1,'bugnotes',?2,'completed','Bugnotes',?3,'pending',?4,?5,0)",
                rusqlite::params![id, run, text, agent::now_ms() as i64, i64::MAX]).unwrap();
            db.execute("INSERT INTO told_offers VALUES(?,?,0)", rusqlite::params![key, id]).unwrap();
            w.actions.enqueue(&id, text, &p).unwrap();
            w.actions.drain(&p).unwrap();
            assert_eq!(delivered.try_recv().unwrap(), id);
            (id, key)
        };
        let progress = "Two of the five bug notes are traced so far.";
        let (old, first) = offer("progress", progress);
        final_answer(&l, &first, progress);
        l.tools.test_finish_speech().unwrap();
        started.try_recv().unwrap();
        assert_eq!(w.told_state(&old).unwrap().as_deref(), Some("heard"));
        // The hold-limit event has no result ledger entry. Its run later completes.
        let event = t3::told::progress_id("bugnotes", "formal", "completed");
        let event_key = delivery_key(&event);
        db.execute("INSERT INTO told_progress VALUES('bugnotes','formal',?)", [agent::now_ms() as i64]).unwrap();
        let update = "Three of the five bug notes are traced so far.";
        w.actions.enqueue(&event, update, &p).unwrap();
        w.actions.drain(&p).unwrap();
        assert_eq!(delivered.try_recv().unwrap(), event);
        final_answer(&l, &event_key, update);
        l.tools.test_finish_speech().unwrap();
        started.try_recv().unwrap();
        assert_eq!(receipts(&l, &event_key).last(), Some(&"played"));
        assert_eq!(w.told_state(&event).unwrap(), None);
        assert_eq!(w.told_state(&milestone("bugnotes", "formal", "completed")).unwrap(), None);
        // Workers clears told_progress before issuing the terminal notice.
        assert_eq!(db.execute("DELETE FROM told_progress WHERE thread='bugnotes' AND run='formal'", []).unwrap(), 1);
        let result = "The investigation finished with five issues still open.";
        let (id, key) = offer("formal", result);
        let retry = format!("{id}{REOFFER}");
        l.tools.answer_missed(&first);
        l.tools.answer_missed(&event_key);
        assert_eq!(w.told_state(&id).unwrap().as_deref(), Some("pending"));
        fail.store(case == "failed", Ordering::SeqCst);
        if case == "quiet" { l.tools.enabled.store(false, Ordering::Release); }
        let line = match case {
            "cut" => "Hold on, the investigation finished with five issues open.",
            "empty" => "Silent fixture completed.",
            "played" | "quiet" | "failed" => result,
            _ => "NO_REPLY",
        };
        final_answer(&l, &key, line);
        if line != "NO_REPLY" && case != "quiet" {
            started.recv_timeout(Duration::from_secs(5)).unwrap();
            if case == "cut" { l.tools.talked_over(); }
            l.tools.test_finish_speech().unwrap();
        }
        assert!(!fail.load(Ordering::SeqCst), "{case}");
        let missed = !matches!(case, "played" | "quiet");
        let expected = if missed { "unheard" } else { case };
        assert_eq!(receipts(&l, &key).last().copied(), Some(expected), "{case}");
        l.tools.answer_missed(&key);
        let late = case.starts_with("late ");
        blocked.store(late, Ordering::SeqCst);
        w.heartbeat(&p).await.unwrap();
        if late {
            assert!(w.actions.outbox_undelivered().unwrap().contains(&retry));
            let reach = if case == "late played" { crate::bridge::speech_gate::Reach::Played }
                else { crate::bridge::speech_gate::Reach::Quiet };
            l.tools.answer_end(&key, reach, result, false);
            blocked.store(false, Ordering::SeqCst);
        } else if missed {
            assert_eq!(delivered.try_recv().unwrap(), retry, "{case}");
            let again = delivery_key(&retry);
            if case == "miss twice" {
                final_answer(&l, &again, "NO_REPLY");
            } else {
                final_answer(&l, &again, "Bugnotes is done. Five issues remain open.");
                l.tools.test_finish_speech().unwrap();
                assert_eq!(receipts(&l, &again).last(), Some(&"played"), "{case}");
            }
        }
        for _ in 0..2 { w.heartbeat(&p).await.unwrap(); }
        assert!(delivered.is_empty() && w.actions.outbox_undelivered().unwrap().is_empty(), "{case}");
        let state = match case { "quiet" | "late quiet" => "quiet", "miss twice" => "unheard", _ => "heard" };
        assert_eq!(w.told_state(&id).unwrap().as_deref(), Some(state), "{case}");
        assert_eq!(w.told_state(&old).unwrap().as_deref(), Some("heard"));
    }
}

// Two rendezvous gates order the receipt against admission without sleeps.
// A bounded wait also fails the test if send holds the ledger across the callback.
#[tokio::test]
async fn retry_admission_orders_played_and_quiet_receipts() {
    use t3::told::{delivery_key, milestone, Reached};
    for how in [Reached::Played, Reached::ByChoice] {
        for receipt_first in [true, false] {
            let l = lab();
            let w = l.tools.mcp_actions.workers.lock().unwrap().clone().unwrap();
            let db = rusqlite::Connection::open(l._dir.path().join("agent/t3-workers.sqlite")).unwrap();
            let id = milestone("bugnotes", "race", "completed");
            let key = delivery_key(&id);
            db.execute("INSERT INTO told_milestones VALUES(?1,'bugnotes','race','completed','Bugnotes','done','pending',?2,?3,1)",
                rusqlite::params![id, agent::now_ms() as i64, i64::MAX]).unwrap();
            db.execute("INSERT INTO told_offers VALUES(?,?,0)", rusqlite::params![key, id]).unwrap();
            assert!(w.told_send_retry(&id, || anyhow::bail!("fixture offline")).is_err());
            let (start, go) = crossbeam_channel::bounded(0);
            let (finish, settled) = crossbeam_channel::bounded(0);
            let timeout = Duration::from_secs(5);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    go.recv_timeout(timeout).unwrap();
                    assert!(w.told_answer(&key, "done", agent::now_ms(), how).unwrap().is_some());
                    finish.send_timeout((), timeout).unwrap();
                });
                let settle = || {
                    start.send_timeout((), timeout).unwrap();
                    settled.recv_timeout(timeout).unwrap();
                };
                if receipt_first { settle(); }
                let sent = w.told_send_retry(&id, || {
                    assert!(!receipt_first);
                    // A second drain cannot consume an unconfirmed attempt.
                    assert!(w.told_send_retry(&id, || panic!("duplicate admission")).is_err());
                    settle();
                    Ok(())
                }).unwrap();
                assert_eq!(sent, !receipt_first);
            });
            assert!(!w.told_send_retry(&id, || panic!("settled retry")).unwrap());
            let state = if how == Reached::Played { "heard" } else { "quiet" };
            assert_eq!(w.told_state(&id).unwrap().as_deref(), Some(state));
        }
    }
}
