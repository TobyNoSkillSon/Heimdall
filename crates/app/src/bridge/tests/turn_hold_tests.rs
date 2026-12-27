//! night1206 silentsend (bug note 2026-12-06T21-17-24, point 2): after a decider send, Toby's turn stays open until it
//! has really ended; every line waits meanwhile, nothing is skipped or dropped, and nothing waits forever.
use super::*;
use std::sync::{atomic::AtomicBool, mpsc, Arc};

/// Toby's pause and the turn's release in these tests (`set_quiet`), instead of the real 2.2 s.
const QUIET: Duration = Duration::from_millis(250);

fn quick() -> Arc<OwnerVoice> {
    let toby = Arc::new(OwnerVoice::default());
    toby.set_quiet(QUIET);
    toby
}
/// Records when the first sample reached the speaker.
struct Speaker(Arc<Mutex<Option<Instant>>>);
impl speak::AudioOutput for Speaker {
    fn output(&mut self, _: &speak::Audio, _: &dyn Fn() -> bool) -> anyhow::Result<()> {
        self.0.lock().unwrap().get_or_insert_with(Instant::now);
        Ok(())
    }
}
fn chunks() -> speak::PlaybackStream {
    let (tx, rx) = mpsc::channel();
    tx.send(speak::PlaybackChunk { audio: speak::Audio { samples: vec![0.1; 64], sample_rate: 44_100, first_audio_ms: 0., synthesis_ms: 0. }, generation: 0, label: None }).unwrap();
    speak::PlaybackStream::new(rx, Arc::new(std::sync::atomic::AtomicU64::new(0)))
}
/// One line on its way to the speaker behind the hold: its result, and when its first sample played.
fn line(toby: &Arc<OwnerVoice>) -> (std::thread::JoinHandle<anyhow::Result<()>>, Arc<Mutex<Option<Instant>>>) {
    use speak::AudioOutput;
    let heard = Arc::new(Mutex::new(None));
    let mut output = HeldOutput { inner: Speaker(heard.clone()), toby: toby.clone() };
    let cancel = Arc::new(AtomicBool::new(false));
    let thread = std::thread::spawn(move || {
        let c = cancel.clone();
        output.output_stream(chunks(), &|| c.load(Ordering::Acquire), speak::Cancellation::new(move || cancel.load(Ordering::Acquire)))
    });
    (thread, heard)
}

/// The send's moment: his line has ended (speech on then off) and Smart Turn's final is in; the decider sends it.
fn send(toby: &OwnerVoice) {
    toby.set("mic:1", true, false);
    toby.set("mic:1", false, false);
    toby.final_arrived("mic:1");
    toby.open_turn();
}

/// Without the open turn a line that would start while he talks is skipped (bridge/hold.rs, 21 Oct). With it, his
/// words after the pause hold the line instead: it is never skipped and plays once he has been quiet `TURN_RELEASE`
/// after his last words, not before.
#[test]
fn a_line_waits_through_his_further_words_and_plays_once_his_turn_ends() {
    let toby = quick();
    send(&toby);
    assert!(toby.turn_open());
    let (thread, heard) = line(&toby);
    std::thread::sleep(Duration::from_millis(100));
    // He goes on after the pause: the line waits, unskipped, no latch.
    toby.set("mic:1", true, false);
    std::thread::sleep(Duration::from_millis(QUIET.as_millis() as u64 + 150));
    assert!(heard.lock().unwrap().is_none() && toby.waiting() && !toby.skipping(), "held through his words, not skipped");
    assert!(toby.turn_open(), "his talking keeps the turn open past the release");
    toby.set("mic:1", false, false);
    let ended = Instant::now();
    // Smart Turn's final for those words is still to come: the turn stays open, past the release, until it is in.
    std::thread::sleep(QUIET + Duration::from_millis(80));
    assert!(toby.turn_open() && heard.lock().unwrap().is_none(), "waiting for Smart Turn's final");
    toby.final_arrived("mic:1");
    thread.join().unwrap().expect("played, not skipped");
    let at = heard.lock().unwrap().expect("played");
    assert!(at.duration_since(ended) >= QUIET, "never before his quiet: {:?}", at.duration_since(ended));
    assert!(!toby.turn_open() && !toby.skipping());
}

/// The release on its own: with his final in and no further words, the turn ends `TURN_RELEASE` after his last end of
/// speech (the real value is `QUIET_AFTER`, 2.2 s), and a line held meanwhile plays then.
#[test]
fn the_turn_ends_by_the_release_timer_after_his_last_words() {
    assert_eq!(TURN_RELEASE, QUIET_AFTER, "the turn ends exactly when a reply may start");
    let real = OwnerVoice::default();
    send(&real);
    let state = real.state.lock().unwrap();
    let end = state.ended.unwrap();
    assert!(state.turn_holds(end + TURN_RELEASE - Duration::from_millis(1)) && !state.turn_holds(end + TURN_RELEASE));
    drop(state);
    let toby = quick();
    send(&toby);
    let began = Instant::now();
    let (thread, heard) = line(&toby);
    thread.join().unwrap().expect("played");
    let waited = heard.lock().unwrap().unwrap().duration_since(began);
    assert!(waited >= QUIET - Duration::from_millis(20) && waited < QUIET + Duration::from_millis(400), "{waited:?}");
    assert!(!toby.turn_open(), "closed for good");
    // A later onset never reopens it: only a new send does.
    toby.set("mic:1", true, false);
    assert!(!toby.turn_open());
}

/// Nothing is held forever: an end of speech whose final never comes keeps the turn open at most `FINAL_WAIT`, and
/// the turn ends `TURN_MAX` after its send whatever is still heard. Past the limit the usual rule applies again: a line
/// that would start while he talks is skipped (the agent is told).
#[test]
fn the_turn_is_bounded() {
    let toby = OwnerVoice::default();
    toby.set("mic:1", true, false);
    toby.set("mic:1", false, false);
    let state = toby.state.lock().unwrap();
    let end = state.awaiting["mic:1"];
    assert!(state.turn_holds(end + FINAL_WAIT - Duration::from_millis(1)) && !state.turn_holds(end + FINAL_WAIT), "a final that never comes");
    drop(state);
    let toby = quick();
    toby.set_turn_max(Duration::from_millis(400));
    send(&toby);
    toby.set("mic:1", true, false);
    let began = Instant::now();
    let (thread, heard) = line(&toby);
    let error = thread.join().unwrap().expect_err("skipped once the limit passed while he talks");
    assert_eq!(error.to_string(), hold_skipped());
    assert!(began.elapsed() >= Duration::from_millis(350) && began.elapsed() < Duration::from_secs(2), "{:?}", began.elapsed());
    assert!(heard.lock().unwrap().is_none() && !toby.turn_open());
}

/// The acknowledgement waits for the open turn too (bridge/speech_gate.rs `turn`): held, not skipped, while he goes
/// on; once the turn ends the usual rule applies again.
#[test]
fn the_ack_waits_for_the_open_turn_instead_of_being_skipped() {
    let toby = quick();
    send(&toby);
    toby.set("mic:1", true, false);
    assert_eq!(toby.ack_floor(), Floor::Held, "his words after the send hold the ack");
    toby.close_turn("test");
    assert_eq!(toby.ack_floor(), Floor::Skipped, "without the open turn his talking skips it, as before");
    use crate::bridge::speech_gate::{turn, Line, Turn};
    for line in [Line::Reply, Line::Final, Line::Held, Line::App, Line::Ack, Line::Wake] {
        assert_eq!(turn(line, Turn { talking: true, latched: true, open: true, ..Default::default() }), Floor::Held, "{line:?}");
    }
    assert_eq!(turn(Line::Reply, Turn { dropped: true, open: true, ..Default::default() }), Floor::Dropped, "Stop and a cancel still drop");
}

/// A steer is taken once, and a new send clears old marks.
#[test]
fn steers_are_taken_once_and_a_new_turn_clears_them() {
    let toby = quick();
    toby.mark_steer(3);
    send(&toby);
    assert!(!toby.take_steer(3), "a new turn cleared the old mark");
    toby.mark_steer(4);
    assert!(toby.take_steer(4) && !toby.take_steer(4), "taken once");
    // One wake sound waits for the turn at a time.
    assert!(toby.claim_wake_sound() && !toby.claim_wake_sound());
    toby.release_wake_sound();
    assert!(toby.claim_wake_sound());
}

/// Review 7 Dec (lost steer): he adds a line after his pause. Its end of speech keeps the turn open until its final
/// (`FINAL_WAIT`), past the release; the final then lets the turn close at once, a few ms before the pipeline marks
/// the line's wake as a steer. The mark still counts, so the supervisor keeps the first run's held reply.
#[test]
fn a_steer_marked_just_after_its_own_final_closed_the_turn_still_counts() {
    let toby = quick();
    send(&toby);
    toby.set("mic:1", true, false);
    toby.set("mic:1", false, false);
    std::thread::sleep(QUIET + Duration::from_millis(60));
    // The pipeline reads the turn as the final comes in (`Pipeline::turn_at_final`): open, then the final is in.
    assert!(toby.turn_open(), "its missing final keeps the turn open past the release");
    toby.final_arrived("mic:1");
    // Something polls the hold before the decision returns: the turn closes, quiet since his last words.
    assert!(!toby.turn_open(), "closed by its own final");
    toby.mark_steer(9);
    assert!(toby.take_steer(9), "the steer survives the close: the held reply is kept, not dropped to text");
}

// ---- Through the real speech queue behind the hold.

struct Synth;
impl speak::Synthesizer for Synth {
    fn synthesize(&mut self, _: &str, _: &str, _: &dyn Fn() -> bool) -> anyhow::Result<speak::Audio> {
        Ok(speak::Audio { samples: vec![0.1; 160], sample_rate: 16_000, first_audio_ms: 0., synthesis_ms: 0. })
    }
}
struct Quiet;
impl speak::AudioOutput for Quiet {
    fn output(&mut self, _: &speak::Audio, _: &dyn Fn() -> bool) -> anyhow::Result<()> {
        Ok(())
    }
}
fn said(tools: &crate::bridge::Tools) -> Vec<String> {
    tools.speech_status();
    tools.send_context.lock().unwrap().snapshot().turns.iter().filter(|t| t.speaker == "Heimdall").map(|t| t.text.clone()).collect()
}
/// Tools with the island and the agent's command channel attached (its receiver, kept alive by the caller).
fn tools(dir: &std::path::Path) -> anyhow::Result<(crate::bridge::Tools, tokio::sync::mpsc::UnboundedReceiver<crate::bridge::Command>)> {
    let tools = crate::bridge::Tools::new(dir, dir);
    tools.mcp_actions.attach(ui::Ui::handle(), Arc::new(|_, _, _| Ok(())), Arc::new(|_, _| Ok(())), Arc::new(|_, _| Ok(())))?;
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    *tools.agent_commands.lock().unwrap() = Some(tx);
    Ok((tools, rx))
}

/// The agent answers while his turn is open: its lines are held (not skipped while he adds words, not dropped when
/// those words steer the run), and spoken after the release, all of them, in the order they came.
#[test]
fn replies_that_arrive_while_held_are_spoken_after_the_release_in_order() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let (tools, _commands) = tools(dir.path())?;
    tools.test_held_speech_queue(Synth, Quiet);
    tools.toby.set_quiet(QUIET);
    let permit = tools.agent_enabled.permit()?;
    send(&tools.toby);
    agent::mcp::ToolHost::speak(&tools, "Looking at the build log now.", "en", &permit)?;
    agent::mcp::ToolHost::speak(&tools, "The second test failed.", "en", &permit)?;
    // He adds words after his pause; they steer the run (the supervisor asks `take_steer` and drops nothing).
    std::thread::sleep(Duration::from_millis(100));
    tools.voice("mic:1", true);
    std::thread::sleep(Duration::from_millis(QUIET.as_millis() as u64 + 100));
    assert!(said(&tools).is_empty(), "nothing heard while he talks");
    tools.voice("mic:1", false);
    tools.toby.final_arrived("mic:1");
    tools.toby.mark_steer(7);
    assert!(tools.toby.take_steer(7), "the steer's wake keeps the held lines");
    assert!(!tools.toby.skipping() && tools.toby.waiting(), "still held, not skipped");
    assert!(said(&tools).is_empty(), "nothing heard in his pause");
    // A third line comes in his pause: it queues behind the other two.
    agent::mcp::ToolHost::speak(&tools, "Want me to rerun it?", "en", &permit)?;
    tools.test_finish_speech()?;
    tools.test_finish_speech()?;
    tools.test_finish_speech()?;
    assert_eq!(said(&tools), ["Looking at the build log now.", "The second test failed.", "Want me to rerun it?"]);
    assert!(!tools.toby.turn_open());
    Ok(())
}

/// Stop ends the open turn at once: his next words go to the decider again, and nothing waits for the turn.
#[test]
fn stop_ends_the_open_turn() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let (tools, _commands) = tools(dir.path())?;
    tools.toby.set_quiet(Duration::from_secs(5));
    send(&tools.toby);
    assert!(tools.toby.turn_open());
    tools.stop_pressed();
    assert!(!tools.toby.turn_open());
    Ok(())
}
