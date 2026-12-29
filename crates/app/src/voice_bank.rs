//! Heimdall's voice-bank runtime: the clip store under the archive, playing a bank clip (an instant acknowledgement)
//! through the same single voice as agent speech, and recording every synthesized clip.
//!
//! One voice at a time. Every audible Heimdall output (agent speech chunk or bank line) holds `playback`.
//! - A bank line is skipped when agent speech is queued, synthesizing or playing, when Toby is talking, when
//!   Speaking or Heimdall is off, or when anything interrupted speech since the turn's decision began.
//! - A bank line that has started plays to its end unless interrupted; agent speech that becomes ready in
//!   the meantime waits for it (lines are one or two seconds) instead of overlapping.
//! - A barge-in the decider judged, Speaking off and Listening off interrupt a line exactly like agent
//!   speech: they all go through `Tools::interrupt`/`Tools::shutdown`, which advance `epoch`. Toby
//!   starting to talk does not stop a line by itself (pipeline/barge_in.rs).
use crate::bridge::speech_gate as gate;
use crate::bridge::Tools;
use anyhow::Result;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};
use voicebank::{ClipMeta, Store};

/// The editable line list beside the archive: `<data>/voice-bank-lines.json`. Clips live in the archive store.
pub const LINES_FILE: &str = "voice-bank-lines.json";

pub type OutputFactory = Box<dyn Fn() -> Box<dyn speak::AudioOutput> + Send + Sync>;

pub struct Bank {
    root: PathBuf,
    store: Mutex<Option<Arc<Store>>>,
    pub lines: voicebank::LineSet,
    epoch: AtomicU64,
    playback: Arc<Mutex<()>>,
    line_playing: Arc<AtomicBool>,
    /// The line playing is an instant acknowledgement (pipeline/ack.rs).
    ack_playing: AtomicBool,
    /// Stops the playing acknowledgement (and only it).
    ack_stop: Arc<AtomicBool>,
    /// An acknowledgement is waiting out Toby's quiet before it plays (`play_ack_after`).
    ack_waiting: Arc<AtomicBool>,
    /// The acknowledgements said most recently, oldest first (the rule avoids repeating them).
    pub(crate) recent_acks: Mutex<std::collections::VecDeque<String>>,
    recorder: Mutex<Option<mpsc::SyncSender<(ClipMeta, speak::Audio, u64, u64)>>>,
    output: Mutex<OutputFactory>,
    /// Lines handed to the output (tests count them).
    pub lines_played: AtomicU64,
    /// Tests: a pause right after the voice goes idle, standing in for a thread descheduled there under load.
    #[cfg(test)]
    idle_pause_ms: AtomicU64,
}
impl Bank {
    #[cfg(test)]
    fn idle_pause(&self) {
        let ms = self.idle_pause_ms.load(Ordering::Acquire);
        if ms > 0 { std::thread::sleep(Duration::from_millis(ms)) }
    }
    pub fn new(archive_root: &Path, _decide_models: &Path) -> Self {
        let data = archive_root.parent().map(Path::to_path_buf).unwrap_or_default();
        Self {
            lines: voicebank::LineSet::new(data.join(LINES_FILE)),
            root: archive_root.into(),
            store: Mutex::new(None),
            epoch: AtomicU64::new(0),
            playback: Arc::new(Mutex::new(())),
            line_playing: Arc::new(AtomicBool::new(false)),
            ack_playing: AtomicBool::new(false),
            ack_stop: Arc::new(AtomicBool::new(false)),
            ack_waiting: Arc::new(AtomicBool::new(false)),
            recent_acks: Mutex::new(Default::default()),
            recorder: Mutex::new(None),
            // Tests never touch a speaker device.
            output: Mutex::new(if cfg!(test) { Box::new(|| Box::new(Silent) as Box<dyn speak::AudioOutput>) } else {
                Box::new(|| Box::new(speak::CoreAudioOutput) as Box<dyn speak::AudioOutput>)
            }),
            lines_played: AtomicU64::new(0),
            #[cfg(test)]
            idle_pause_ms: AtomicU64::new(0),
        }
    }
    /// Opened on first use: a primary-mic turn with Speaking on, a spoken clip, or the fill job.
    pub fn store(&self) -> Result<Arc<Store>> {
        let mut s = self.store.lock().unwrap();
        if s.is_none() {
            *s = Some(Arc::new(Store::open(&self.root)?));
        }
        Ok(s.as_ref().unwrap().clone())
    }
    /// Whether anything has opened the bank yet.
    #[cfg(test)]
    pub(crate) fn is_open(&self) -> bool {
        self.store.lock().unwrap().is_some()
    }
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }
    /// Barge-in, Speaking off, Listening off: stops a playing line and voids pending ones.
    pub fn interrupt(&self) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
    }
    pub fn line_playing(&self) -> bool {
        self.line_playing.load(Ordering::Acquire)
    }
    /// An instant acknowledgement is playing.
    pub fn ack_playing(&self) -> bool {
        self.ack_playing.load(Ordering::Acquire)
    }
    /// An instant acknowledgement is waiting to play (`play_ack_after`).
    pub fn ack_waiting(&self) -> bool {
        self.ack_waiting.load(Ordering::Acquire)
    }
    /// Stops the acknowledgement playing now, if any; a reply line or agent speech is not affected.
    pub fn stop_ack(&self) -> bool {
        let playing = self.ack_playing();
        if playing {
            self.ack_stop.store(true, Ordering::Release);
        }
        playing
    }
    /// The output every audible Heimdall voice must hold while it plays.
    pub fn exclusive<O: speak::AudioOutput>(&self, inner: O) -> Exclusive<O> {
        Exclusive { inner, lock: self.playback.clone() }
    }
    #[cfg(test)]
    pub fn set_output(&self, factory: OutputFactory) {
        *self.output.lock().unwrap() = factory;
    }
    /// Keeps a synthesized clip (agent speech) as training data, off the speech thread.
    pub fn record(&self, meta: ClipMeta, audio: speak::Audio, start:u64) {
        let end=heimdall_archive::wall_ns().max(start+1);
        // Loki's private mode: a clip said while Loki is on air holds his words; it is not kept in the main archive.
        if heimdall_archive::seal::diverts(&self.root) { return }
        let mut recorder = self.recorder.lock().unwrap();
        if recorder.is_none() {
            let store = match self.store() {
                Ok(s) => s,
                Err(e) => return eprintln!("Voice bank unavailable; clip not kept: {e:#}"),
            };
            let (tx, rx) = mpsc::sync_channel::<(ClipMeta, speak::Audio, u64, u64)>(64);
            let spawned = std::thread::Builder::new().name("heimdall-voice-bank-writer".into()).spawn(move || {
                while let Ok((meta, audio,start,end)) = rx.recv() {
                    if let Err(e) = store.insert_timed(&meta, &audio,start,end) {
                        eprintln!("Voice bank write failed: {e:#}");
                    }
                }
            });
            if let Err(e) = spawned {
                return eprintln!("Voice bank writer unavailable: {e}");
            }
            *recorder = Some(tx);
        }
        if recorder.as_ref().unwrap().try_send((meta, audio,start,end)).is_err() {
            eprintln!("Voice bank writer backlog full; clip not kept");
        }
    }
}

/// Holds the playback lock for the duration of one output. Agent speech uses it so it never overlaps a line.
pub struct Exclusive<O> {
    inner: O,
    lock: Arc<Mutex<()>>,
}
impl<O: speak::AudioOutput> speak::AudioOutput for Exclusive<O> {
    fn output(&mut self, audio: &speak::Audio, cancel: &dyn Fn() -> bool) -> Result<()> {
        let _voice = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.inner.output(audio, cancel)
    }
    fn output_stream(&mut self,chunks:speak::PlaybackStream,cancel:&dyn Fn()->bool,signal:speak::Cancellation)->Result<()> {
        // Take the playback lock for the entire utterance, not each codec chunk.
        let _guard=self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.inner.output_stream(chunks,cancel,signal)
    }

}
struct Silent;
impl speak::AudioOutput for Silent {
    fn output(&mut self, _: &speak::Audio, _: &dyn Fn() -> bool) -> Result<()> {
        Ok(())
    }
}

/// Why a chosen line is not played right now, checked at decision time and again on the player thread: the speech
/// gate's rule for every recorded line (bridge/speech_gate.rs `bank_blocked`; bug note 2026-11-30T10-26-47).
pub fn blocked(tools: &Tools, epoch: u64) -> Option<&'static str> {
    gate::bank_blocked(tools, epoch)
}

/// Plays a stored clip on its own thread, as a plain line (not an acknowledgement); the pipeline never waits. `Err` is
/// an immediate skip reason. The outcome is journalled as `speech_line` (line `bank_line`). Only tests play plain
/// lines since the end-of-turn reply line left the decider (29 Oct, Decider V5); they drive the player
/// acknowledgements share.
#[cfg(test)]
pub fn play(tools: &Arc<Tools>, clip: i64, epoch: u64, utterance: &str) -> std::result::Result<(), &'static str> {
    play_line(tools, clip, epoch, utterance, None, gate::record(gate::Line::BankLine)).map_err(|s| s.reason)
}
/// How an instant acknowledgement plays (pipeline/ack.rs).
struct AckPlay {
    /// `Bank::stop_ack`.
    stop: Arc<AtomicBool>,
    /// Through speakers its echo reaches the microphone: its span is Heimdall's own sound. Through headphones it is not,
    /// so Toby's words over it stay his.
    speakers: bool,
    /// true once its first sample is handed to the speaker; false when it was skipped or failed before.
    started: mpsc::Sender<bool>,
}
/// How long the wake waits for an acknowledgement to start (its decode and stretch: tens of ms) before going without it.
pub const ACK_START_WAIT: Duration = Duration::from_millis(300);
/// How often an acknowledgement waiting for its moment looks again (only while it waits).
const ACK_POLL: Duration = Duration::from_millis(10);
/// An acknowledgement that passed the speech gate (bridge/speech_gate.rs `ack`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AckStart {
    /// Its first sample has reached the speaker (or the phone).
    Playing,
    /// It waits for its moment on its own thread: its wait, and Toby's turn (his pause, an unchecked onset).
    Waiting,
}
/// An instant acknowledgement played now (no wait): a bank clip like any line, which also stops when `Bank::stop_ack`
/// is called (Toby talking over it where his microphone cannot hear Heimdall), journalled as `speech_line` (line
/// `ack`). While it sounds (and `ACK_TAIL` after), a microphone utterance lying wholly inside it is Heimdall's own
/// voice. Ok(true) once it is playing; Ok(false) when it was skipped or failed before its first sample, or did not start
/// within `ACK_START_WAIT` (then the agent is not told about it). Tests and the echo check use it; the speech gate
/// plays acknowledgements through `play_ack_after`.
#[cfg(test)]
pub fn play_ack(tools: &Arc<Tools>, clip: i64, utterance: &str, speakers: bool) -> std::result::Result<bool, &'static str> {
    match ack_now(tools, clip, utterance, speakers, tools.voice_bank.epoch(), gate::record(gate::Line::Ack)) {
        Ok(()) => Ok(true),
        Err(skip) if skip.journalled => Ok(false),
        Err(skip) => Err(skip.reason),
    }
}
fn ack_now(tools: &Arc<Tools>, clip: i64, utterance: &str, speakers: bool, epoch: u64, record: Value) -> std::result::Result<(), gate::Skip> {
    let (started, receipt) = mpsc::channel();
    let ack = AckPlay { stop: tools.voice_bank.ack_stop.clone(), speakers, started };
    play_line(tools, clip, epoch, utterance, Some(ack), record)?;
    // Skipped or failed on the player thread before its first sample: the player journals that outcome itself.
    if receipt.recv_timeout(ACK_START_WAIT).unwrap_or(false) { Ok(()) } else { Err(gate::Skip { reason: "not_started", journalled: true }) }
}
/// An instant acknowledgement the speech gate passed (bridge/speech_gate.rs `ack`). It plays now when nothing makes it
/// wait. Otherwise it waits on its own thread for `delay` (Settings `ack_delay_ms` of his quiet, or a typed message's
/// wake sound) and for Toby's turn, exactly as the main voice: in his pause, or while an onset waits for the speaker
/// check, it waits; if he is talking at its moment it is skipped (`gate::bank_blocked`, as are agent speech already
/// going, an interruption, Speaking off). A skip while waiting is journalled once (`record`, outcome `skipped`), and
/// `done` is called with the reason, so the wake's line is withdrawn while it is still untold and the wake sound can
/// stand in. Once it is playing, `done(Ok)` (decider v3's late ack tells the agent then).
pub fn play_ack_after(tools: &Arc<Tools>, clip: i64, utterance: &str, speakers: bool, delay: Duration, record: Value,
    done: impl FnOnce(std::result::Result<(), &'static str>) + Send + 'static) -> std::result::Result<AckStart, gate::Skip> {
    let epoch = tools.voice_bank.epoch();
    if let Some(reason) = blocked(tools, epoch) {
        return Err(reason.into());
    }
    let toby_pause = tools.toby.ack_floor() == gate::Floor::Held;
    if delay.is_zero() && !toby_pause {
        return ack_now(tools, clip, utterance, speakers, epoch, record).map(|()| AckStart::Playing);
    }
    let bank = &tools.voice_bank;
    // night1130 review-fixes: a reply that has not started waits behind this ack (bridge/hold.rs `link_ack`).
    tools.toby.link_ack(bank.ack_waiting.clone());
    if bank.ack_waiting.swap(true, Ordering::AcqRel) {
        return Err("ack_waiting".into());
    }
    let worker = tools.clone();
    let utterance = utterance.to_string();
    let waiting = bank.ack_waiting.clone();
    let spawned = std::thread::Builder::new().name("heimdall-ack-wait".into()).spawn(move || {
        let tools = worker;
        let began = Instant::now();
        let until = began + delay;
        let mut reason = loop {
            if let Some(r) = blocked(&tools, epoch) { break Some(r); }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() && tools.toby.ack_floor() != gate::Floor::Held { break None; }
            std::thread::sleep(if left.is_zero() { ACK_POLL } else { left.min(ACK_POLL) });
        };
        if reason.is_none() {
            match ack_now(&tools, clip, &utterance, speakers, epoch, record.clone()) {
                Ok(()) => {}
                // Skipped or failed on the player thread before its first sample (review 23 Oct): withdrawn too. The
                // player journals that outcome itself.
                Err(skip) if skip.journalled => {
                    waiting.store(false, Ordering::Release);
                    done(Err(skip.reason));
                    return;
                }
                Err(skip) => reason = Some(skip.reason),
            }
        }
        let Some(reason) = reason else {
            waiting.store(false, Ordering::Release);
            return done(Ok(()));
        };
        // Journalled before the wait counts as over (as `play_line`): an idle voice has its record queued.
        let mut record = record;
        record["outcome"] = json!("skipped");
        record["reason"] = json!(reason);
        record["elapsed_ms"] = json!(began.elapsed().as_secs_f64() * 1000.);
        tools.speech_gate.journal.write("heimdall:voice-bank", &utterance, record);
        waiting.store(false, Ordering::Release);
        #[cfg(test)]
        tools.voice_bank.idle_pause();
        done(Err(reason));
    });
    if spawned.is_err() {
        bank.ack_waiting.store(false, Ordering::Release);
        return Err("player_unavailable".into());
    }
    Ok(AckStart::Waiting)
}
/// How early an acknowledgement's span opens: Parakeet may date the echo's first word up to a block before it
/// arrives. Toby has finished his turn by then (Smart Turn's end of turn), so it never reaches back into his words.
pub const ACK_LEAD: Duration = Duration::from_millis(300);
/// How long after an ack's last sample the microphone may still carry it (output and input latency, the room), for
/// words that began while it sounded. Echo guard (23 Oct): 600 ms missed the 23:40:01 echo by 70 ms and the 23:40:23
/// one ("La dice." for "Let me check.", too misheard for the text guard) by 480 ms: Parakeet stretches a last word
/// over the silence after it. So the same tail as the guard's (pipeline/echo_guard.rs `TAIL_NS`). Words that begin
/// after the last sample never fall in it (`SpeechPolicy::own_sound_until`): Toby's quick reply stays his.
pub const ACK_TAIL: Duration = Duration::from_nanos(crate::pipeline::echo_guard::TAIL_NS);
/// Plays a line on its own thread. Err: an immediate skip, not journalled; once the thread runs, it journals the
/// outcome once (`record`, in the speech gate's shape).
fn play_line(tools: &Arc<Tools>, clip: i64, epoch: u64, utterance: &str, ack: Option<AckPlay>, record: Value) -> std::result::Result<(), gate::Skip> {
    if let Some(reason) = blocked(tools, epoch) {
        return Err(reason.into());
    }
    // While the phone owns the output (a phone turn, its route), the line goes to the phone, never the Mac's speaker
    // (bug note 2026-11-08T03-36-42). Acknowledgements too, the decider's and a typed arrival's, during a phone turn
    // as well (Toby, 13 Nov: "using an iPhone should feel exactly as using just a different microphone on the Mac";
    // this reverses his 8 Nov 04:24 rule that dropped them for a phone turn).
    if crate::remote::phone_owns_output() {
        return line_to_phone(tools, clip, utterance, ack, record);
    }
    let bank = &tools.voice_bank;
    if bank.line_playing.swap(true, Ordering::AcqRel) {
        return Err("line_playing".into());
    }
    // Its level and patience from the call state now (in a call the ack is quieter, `Tools::apply_call_level`).
    tools.apply_call_level();
    let is_ack = ack.is_some();
    // A new ack's stop flag is cleared only once it owns the voice, so a stop for one playing now is never lost.
    if let Some(a) = &ack { a.stop.store(false, Ordering::Release); }
    bank.ack_playing.store(is_ack, Ordering::Release);
    let worker = tools.clone();
    let utterance = utterance.to_string();
    let spawned = std::thread::Builder::new().name("heimdall-voice-line".into()).spawn(move || {
        let ack_stopped = || ack.as_ref().is_some_and(|a| a.stop.load(Ordering::Acquire));
        let tools = worker;
        let bank = &tools.voice_bank;
        let started = Instant::now();
        let mut reached_output = false;
        let outcome = (|| -> Result<(&'static str, Option<&'static str>)> {
            let mut audio = bank.store()?.audio(clip)?;
            // Lines are kept at natural speed; they play at Toby's voice speed like every other sentence.
            audio.samples = speak::stretch::stretch(&audio.samples, tools.voice_rate());
            let Ok(_voice) = bank.playback.try_lock() else { return Ok(("skipped", Some("agent_speech"))) };
            if let Some(reason) = blocked_except_line(&tools, epoch) {
                return Ok(("skipped", Some(reason)));
            }
            let text=bank.store()?.describe(clip)?["text"].as_str().unwrap_or("").to_owned();
            bank.lines_played.fetch_add(1, Ordering::AcqRel);
            // Agent speech arriving now waits on the lock; only an interruption stops a started line.
            let cancel = || stopped(&tools, epoch).is_some() || ack_stopped();
            let mut output = (bank.output.lock().unwrap())();
            let callback_tools=tools.clone();
            let callback_ack=ack.as_ref().map(|a| a.stop.clone());
            let signal=speak::Cancellation::new(move||stopped(&callback_tools,epoch).is_some()
                || callback_ack.as_ref().is_some_and(|s| s.load(Ordering::Acquire)));
            if let Some(a) = &ack {
                // Its words are Heimdall's from here (the barge-in's own-voice check), and only if it plays.
                tools.note_spoken(&text);
                if a.speakers {
                    // Heimdall's own voice on the microphone, its end and tail (bridge/speech_policy.rs).
                    let start = capture::host_now_ns();
                    let length = audio.samples.len() as u64 * 1_000_000_000 / audio.sample_rate.max(1) as u64;
                    tools.speech_policy.own_sound_until(start.saturating_sub(ACK_LEAD.as_nanos() as u64),
                        start + length, start + length + ACK_TAIL.as_nanos() as u64);
                }
            }
            let (tx,rx)=std::sync::mpsc::channel();
            tx.send(speak::PlaybackChunk {audio,generation:0,label:(!text.trim().is_empty()).then(|| text.as_str().into())})?;drop(tx);
            let stream=speak::PlaybackStream::new(rx,Arc::new(AtomicU64::new(0)));
            let played=stream.playback_receipt();
            reached_output = true;
            if let Some(a) = &ack { let _ = a.started.send(true); }
            let result=output.output_stream(stream, &cancel,signal);
            if played.load(Ordering::Acquire) {
                let at=capture::host_now_ns();
                // An acknowledgement is not Heimdall's answer: it opens no follow-up window (the agent's reply does).
                if !is_ack {tools.playback_ended(at);}
                if !text.trim().is_empty() {tools.spoken_line(&text,at);}
            }
            result?;
            Ok(match stopped(&tools, epoch) {
                Some(reason) => ("interrupted", Some(reason)),
                None if ack_stopped() => ("interrupted", Some("toby_talked_over")),
                None => ("finished", None),
            })
        })();
        let (outcome, reason, error) = match outcome {
            Ok((o, r)) => (o, r, None),
            Err(e) => ("failed", None, Some(format!("{e:#}"))),
        };
        // The one shape (bridge/speech_gate.rs): played to its end, stopped once started, skipped before it, failed.
        let mut record = record;
        record["outcome"] = json!(match outcome { "finished" => "played", "interrupted" => "stopped", other => other });
        record["reason"] = json!(reason);
        record["error"] = json!(error);
        record["clip_id"] = json!(clip);
        record["elapsed_ms"] = json!(started.elapsed().as_secs_f64()*1000.);
        if record.get("utterance_id").is_none() && !utterance.is_empty() { record["utterance_id"] = json!(utterance); }
        // Journalled before the line counts as over: whoever sees the voice idle finds its record queued (bug note
        // 2026-12-04T02-10-00: under load the journal was read in the moment between the two).
        tools.speech_gate.journal.write("heimdall:voice-bank", &utterance, record);
        bank.ack_playing.store(false, Ordering::Release);
        bank.line_playing.store(false, Ordering::Release);
        #[cfg(test)]
        bank.idle_pause();
        // An ack that never reached the speaker was not said: the wake goes without its line (and with its sound).
        if let (Some(a), false) = (&ack, reached_output) { let _ = a.started.send(false); }
    });
    if spawned.is_err() {
        tools.voice_bank.ack_playing.store(false, Ordering::Release);
        tools.voice_bank.line_playing.store(false, Ordering::Release);
        return Err("player_unavailable".into());
    }
    Ok(())
}
/// A bank line (an acknowledgement) said on the phone: its recorded audio at Toby's speed, sent as `speak` with its
/// words, in order with the rest of the phone's speech. Nothing sounds on the Mac, so it is no echo there. Journalled
/// here, once (route `phone`).
fn line_to_phone(tools: &Arc<Tools>, clip: i64, utterance: &str, ack: Option<AckPlay>, record: Value) -> std::result::Result<(), gate::Skip> {
    let sent = (|| -> Result<()> {
        let store = tools.voice_bank.store()?;
        let mut audio = store.audio(clip)?;
        let about = store.describe(clip)?;
        audio.samples = speak::stretch::stretch(&audio.samples, tools.voice_rate());
        let text = about["text"].as_str().unwrap_or("").to_owned();
        let language = about["language"].as_str().unwrap_or("en").to_owned();
        anyhow::ensure!(crate::remote::audio_on_phone(&text, &language, crate::remote::wav_bytes(&audio.samples, audio.sample_rate)?), "The user stopped the phone's speech");
        Ok(())
    })();
    if let Err(e) = &sent { eprintln!("voice: a line for the phone was not sent: {e:#}"); }
    if let Some(a) = ack { let _ = a.started.send(sent.is_ok()); }
    let mut record = record;
    record["route"] = json!("phone");
    record["clip_id"] = json!(clip);
    record["outcome"] = json!(if sent.is_ok() { "played" } else { "failed" });
    record["reason"] = json!(sent.is_err().then_some("phone_line_failed"));
    tools.speech_gate.journal.write("heimdall:voice-bank", utterance, record);
    sent.map_err(|_| gate::Skip { reason: "phone_line_failed", journalled: true })
}
fn blocked_except_line(tools: &Tools, epoch: u64) -> Option<&'static str> {
    blocked(tools, epoch).filter(|r| *r != "line_playing")
}
/// What stops a line that is already playing (bridge/speech_gate.rs `bank_stopped`). Toby talking does not, by itself:
/// the barge-in decision interrupts it when he is talking to Heimdall (pipeline/barge_in.rs).
fn stopped(tools: &Tools, epoch: u64) -> Option<&'static str> {
    gate::bank_stopped(tools, epoch)
}


#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use voicebank::Origin;
    pub(crate) fn fake_drama3(assets: &Path) -> Result<Arc<speak::drama3::Service>> {
        std::fs::create_dir_all(assets.join("runtime/bin"))?;
        std::os::unix::fs::symlink("/usr/bin/python3",assets.join("runtime/bin/python3"))?;
        std::fs::write(assets.join("sidecar.py"),
            "import json,sys\nprint(json.dumps({'event':'ready'}),flush=True)\nsys.stdin.read()\n")?;
        Ok(speak::drama3::Service::new(assets.into()))
    }
    #[test]
    fn imported_jarvis_takes_are_visible_to_the_open_bank_without_resident_drama() -> Result<()> {
        assert_eq!(crate::settings::Settings::default().free_space_floor_bytes,
            voicebank::import::DEFAULT_FREE_SPACE_FLOOR_BYTES);
        let temp=tempfile::tempdir()?;
        let data=temp.path().join("data");
        let assets=temp.path().join("fake-sidecar");
        let mut tools=Tools::new(&temp.path().join("models"),&data);
        tools.drama3=fake_drama3(&assets)?;
        let source=temp.path().join("source");
        let source_bank=Store::open(&source)?;
        let mut settings=speak::drama3::settings();
        settings["asr"]=serde_json::json!({"passed":true,"expected":"Sure.","text":"Sure."});
        let pcm=speak::Audio {samples:vec![0.15;441],sample_rate:44100,first_audio_ms:0.,synthesis_ms:0.};
        source_bank.insert(&voicebank::ClipMeta {origin:Origin::Bank,line_id:Some("sure".into()),text:"Sure.".into(),
            language:"en".into(),voice:speak::drama3::VOICE.into(),generator:speak::drama3::GENERATOR.into(),settings},&pcm)?;
        // Open the app's bank before import, so this tests fresh visibility on
        // its already-open SQLite connection rather than constructing a new app.
        let takes=||tools.voice_bank.store().and_then(|s| s.takes(speak::drama3::VOICE,speak::drama3::GENERATOR));
        assert!(takes()?.is_empty());
        let report=voicebank::import::run(&source,&data,true)?;
        assert_eq!(report.inserted,1);
        assert!(!tools.drama3.ready());
        assert_eq!(tools.bank_identity(),(speak::drama3::VOICE.to_string(),speak::drama3::GENERATOR));
        let takes=takes()?;
        tools.drama3.stop();
        assert_eq!(takes.len(),1);assert_eq!(takes["sure"].len(),1);
        let back=tools.voice_bank.store()?.audio(takes["sure"][0])?;
        assert_eq!(back.samples,pcm.samples);
        Ok(())
    }
    /// A panic while some output held the playback lock poisons it; streamed speech (Jarvis, bank lines) still plays
    /// afterwards, like a plain output (VOX-A12: `output_stream` panicked on the speech thread from then on).
    #[test]
    fn a_poisoned_playback_lock_does_not_stop_streamed_speech() {
        let (_temp, tools) = tools();
        let lock = tools.voice_bank.playback.clone();
        let _ = std::thread::spawn(move || {
            let _held = lock.lock().unwrap();
            panic!("an output panicked while it played");
        })
        .join();
        assert!(tools.voice_bank.playback.is_poisoned());
        let mut out = tools.voice_bank.exclusive(Silent);
        let (tx, rx) = mpsc::channel();
        drop(tx);
        let stream = speak::PlaybackStream::new(rx, Arc::new(AtomicU64::new(0)));
        speak::AudioOutput::output_stream(&mut out, stream, &|| false, speak::Cancellation::new(|| false)).unwrap();
        let audio = speak::Audio { samples: vec![0.; 10], sample_rate: 44100, first_audio_ms: 0., synthesis_ms: 0. };
        speak::AudioOutput::output(&mut out, &audio, &|| false).unwrap();
    }
    struct ObservedStart(Probe,mpsc::Sender<()>);
    impl speak::AudioOutput for ObservedStart {
        fn output(&mut self,audio:&speak::Audio,cancel:&dyn Fn()->bool)->Result<()> {
            self.1.send(())?;
            self.0.output(audio,cancel)
        }
    }
    /// Plays until cancelled or `hold` passes; records what it was given.
    pub(crate) struct Probe {
        pub log: Arc<Mutex<Vec<(usize, bool)>>>,
        pub hold: Duration,
    }
    impl speak::AudioOutput for Probe {
        fn output(&mut self, audio: &speak::Audio, cancel: &dyn Fn() -> bool) -> Result<()> {
            let start = Instant::now();
            while start.elapsed() < self.hold && !cancel() {
                std::thread::sleep(Duration::from_millis(2));
            }
            self.log.lock().unwrap().push((audio.samples.len(), cancel()));
            Ok(())
        }
    }
    pub(crate) fn probe(tools: &Tools, hold: Duration) -> Arc<Mutex<Vec<(usize, bool)>>> {
        let log = Arc::new(Mutex::new(vec![]));
        let l = log.clone();
        tools.voice_bank.set_output(Box::new(move || Box::new(Probe { log: l.clone(), hold }) as Box<dyn speak::AudioOutput>));
        log
    }
    pub(crate) fn tools() -> (tempfile::TempDir, Arc<Tools>) {
        let t = tempfile::tempdir().unwrap();
        let tools = Arc::new(Tools::new(&t.path().join("models"), &t.path().join("data")));
        let session = t.path().join("data/archive/session-test");
        *tools.archive_session.lock().unwrap() = Some(session);
        tools.set_agent_enabled(true);
        (t, tools)
    }
    pub(crate) fn add_clip(tools: &Tools, line: &str, samples: usize) -> i64 {
        let meta = ClipMeta {
            origin: Origin::Bank,
            line_id: Some(line.into()),
            text: line.into(),
            language: "en".into(),
            voice: "M3".into(),
            generator: "supertonic-3".into(),
            settings: json!({}),
        };
        let audio = speak::Audio { samples: (0..samples).map(|i| (i as f32 * 0.01).sin() * 0.1).collect(), sample_rate: 16_000, first_audio_ms: 0., synthesis_ms: 0. };
        tools.voice_bank.store().unwrap().insert(&meta, &audio).unwrap().clip_id
    }
    pub(crate) fn wait_idle(tools: &Tools) {
        let start = Instant::now();
        while tools.voice_bank.line_playing() || tools.voice_bank.ack_waiting() {
            assert!(start.elapsed() < Duration::from_secs(5), "line never settled");
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    fn playback_records(tools: &Tools) -> Vec<Value> {
        let session = tools.archive_session.lock().unwrap().clone().unwrap();
        tools.speech_gate.journal.settle();
        heimdall_archive::Journal::open(&session).unwrap().records().unwrap().into_iter()
            .filter(|r| r.kind == gate::KIND && r.payload["line"] == "bank_line").map(|r| r.payload).collect()
    }
    /// The line has ended and its outcome is journalled.
    fn settle(tools: &Tools, records: usize) {
        wait_idle(tools);
        let start = Instant::now();
        while playback_records(tools).len() < records {
            assert!(start.elapsed() < Duration::from_secs(5), "outcome never journalled");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    struct Gate(Arc<AtomicBool>);
    impl speak::Synthesizer for Gate {
        fn synthesize(&mut self, _: &str, _: &str, cancel: &dyn Fn() -> bool) -> Result<speak::Audio> {
            while !self.0.load(Ordering::Acquire) && !cancel() {
                std::thread::sleep(Duration::from_millis(2));
            }
            Ok(speak::Audio { samples: vec![0.; 32], sample_rate: 16_000, first_audio_ms: 0., synthesis_ms: 0. })
        }
    }

    /// Toby, 13 Nov ("using an iPhone should feel exactly as using just a different microphone on the Mac"; his 8 Nov
    /// 04:24 rule reversed): a phone turn's ack reaches the phone as speech, named with the turn, with its recorded
    /// audio; nothing plays on the Mac, and the agent is told it was said.
    #[test]
    #[cfg(feature = "phone")]
    fn a_phone_turns_acknowledgement_goes_to_the_phone_not_the_mac() {
        let (_t, tools) = tools();
        let tools = Arc::new(tools);
        let clip = add_clip(&tools, "On it.", 1600);
        let log = probe(&tools, Duration::from_millis(5));
        let _g = crate::remote::tests::ROUTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (id, rx) = crate::remote::HUB.subscribe(64);
        crate::remote::phone_turn_began_with(Some("ack-turn-1".into()));
        assert_eq!(play_ack(&tools, clip, "phone", true), Ok(true), "said, on the phone");
        let began = Instant::now();
        let mut frames = vec![];
        while began.elapsed() < Duration::from_secs(2) && !frames.iter().any(|f: &String| f.starts_with("event: speak\n")) {
            frames.extend(rx.try_iter().map(|f| f.to_string()));
            std::thread::sleep(Duration::from_millis(5));
        }
        let speak = frames.iter().find(|f| f.starts_with("event: speak\n")).expect("a speak frame for the phone");
        assert!(speak.contains("On it.") && speak.contains("\"turn\":\"ack-turn-1\"") && speak.contains("\"audio\":"), "{speak}");
        std::thread::sleep(Duration::from_millis(100));
        assert!(log.lock().unwrap().is_empty(), "nothing played on the Mac");
        crate::remote::phone_turn_failed();
        assert!(!crate::remote::phone_turn());
        crate::remote::HUB.unsubscribe(id);
    }
    /// Bug note 2026-12-04T02-10-00 (`pipeline::ack::tests::the_island_and_the_ack_wait_for_the_same_moment` under
    /// parallel load: no ack record): the voice went idle a moment before its record was written. Whoever sees it idle
    /// finds the record queued, a played line's and a waiting ack's skip alike, however slow the thread is just then.
    #[test]
    fn an_idle_voice_has_its_record_queued() {
        let (_t, tools) = tools();
        let clip = add_clip(&tools, "sure", 1600);
        let _log = probe(&tools, Duration::from_millis(1));
        tools.voice_bank.idle_pause_ms.store(500, Ordering::Release);
        play(&tools, clip, tools.voice_bank.epoch(), "u1").unwrap();
        wait_idle(&tools);
        assert_eq!(playback_records(&tools).len(), 1, "idle, and the played line's record is there");
        // An ack waiting out his quiet, stopped while it waits: its skip.
        let started = play_ack_after(&tools, clip, "u2", true, Duration::from_secs(10), json!({"line":"bank_line"}), |_| {});
        assert!(matches!(started, Ok(AckStart::Waiting)));
        tools.interrupt();
        wait_idle(&tools);
        let records = playback_records(&tools);
        assert_eq!(records.len(), 2, "idle, and the skipped ack's record is there: {records:#?}");
        assert_eq!(records[1]["outcome"], "skipped");
    }
    #[test]
    fn line_plays_and_each_interruption_stops_it() {
        let (_t, tools) = tools();
        let clip = add_clip(&tools, "sure", 1600);
        let log = probe(&tools, Duration::from_millis(20));
        play(&tools, clip, tools.voice_bank.epoch(), "u1").unwrap();
        settle(&tools, 1);
        // The take plays once, at Toby's voice speed (default 1.15x: 1600 samples stretched to 1391).
        assert_eq!(*log.lock().unwrap(), [(1391, false)]);
        let snapshot=tools.send_context.lock().unwrap().snapshot();
        assert_eq!(snapshot.turns.len(),1);
        assert_eq!((&*snapshot.turns[0].speaker,&*snapshot.turns[0].text),("Heimdall","sure"));
        let mut previous=tools.send_context.lock().unwrap().finished_ns.expect("bank playback did not arm follow-up");
        // No follow-up window (decision 33): a reply right after the line is the decider's, never a bypass.
        assert_eq!(decide::send::explicit_trigger("yes",true,previous+1,Some(previous)),None);
        type Interrupt = fn(&Tools);
        let cases: [(Interrupt, &str); 3] = [
            (|t| { t.voice("mic:1", true); t.interrupt(); }, "barge-in"),
            (|t| { t.enabled.store(false, Ordering::Release); t.interrupt(); }, "speaking off"),
            (|t| { t.enabled.store(false, Ordering::Release); t.shutdown(); }, "listening off"),
        ];
        for (n, (interrupt, label)) in cases.into_iter().enumerate() {
            tools.enabled.store(true, Ordering::Release);
            tools.voice("mic:1", false);
            // line_playing includes the queue. Interrupt only after the fake
            // output entered playback, even when the archive writer is busy.
            let (entered,started)=mpsc::channel();
            let log=Arc::new(Mutex::new(vec![]));
            let out=log.clone();
            tools.voice_bank.set_output(Box::new(move ||Box::new(ObservedStart(Probe{log:out.clone(),hold:Duration::from_secs(10)},entered.clone())) as Box<dyn speak::AudioOutput>));
            play(&tools, clip, tools.voice_bank.epoch(), label).unwrap();
            let start = Instant::now();
            started.recv_timeout(Duration::from_secs(2)).expect("fake playback did not start");
            interrupt(&tools);
            settle(&tools, n + 2);
            let ended=tools.send_context.lock().unwrap().finished_ns.expect("interrupted bank playback must arm follow-up");
            assert!(ended>previous);previous=ended;
            assert_eq!(decide::send::explicit_trigger("actually change that",true,ended+1,Some(ended)),None);
            assert!(start.elapsed() < Duration::from_secs(5), "{label}: line kept playing");
            assert_eq!(*log.lock().unwrap(), [(1391, true)], "{label}: the take at the default 1.15x");
        }
        let outcomes: Vec<_> = playback_records(&tools).iter().map(|r| r["outcome"].as_str().unwrap().to_string()).collect();
        assert_eq!(outcomes, ["played", "stopped", "stopped", "stopped"]);
        // A stale decision (interrupted before playing) never starts.
        tools.enabled.store(true, Ordering::Release);
        tools.voice("mic:1", false);
        let epoch = tools.voice_bank.epoch();
        tools.interrupt();
        assert_eq!(play(&tools, clip, epoch, "stale"), Err("interrupted"));
        tools.voice("mic:1", true);
        assert_eq!(play(&tools, clip, tools.voice_bank.epoch(), "talking"), Err("toby_talking"));
        // Toby starting to talk over a line that is playing does not stop it by itself: only the
        // barge-in decision's interrupt does.
        tools.voice("mic:1", false);
        let log = probe(&tools, Duration::from_millis(150));
        let played = tools.voice_bank.lines_played.load(Ordering::Acquire);
        play(&tools, clip, tools.voice_bank.epoch(), "talked over").unwrap();
        let start = Instant::now();
        while tools.voice_bank.lines_played.load(Ordering::Acquire) == played {
            assert!(start.elapsed() < Duration::from_secs(2), "line never started");
            std::thread::sleep(Duration::from_millis(1));
        }
        tools.voice("mic:1", true);
        settle(&tools, 5);
        assert_eq!(*log.lock().unwrap(), [(1391, false)], "the line finished (at the default 1.15x)");
        assert_eq!(playback_records(&tools).last().unwrap()["outcome"], "played");
    }

    #[test]
    fn never_overlaps_agent_speech() {
        let (t, tools) = tools();
        let clip = add_clip(&tools, "sure", 800);
        // Agent speech queued or synthesizing: the line is skipped.
        let release = Arc::new(AtomicBool::new(false));
        let agent_log = Arc::new(Mutex::new(vec![]));
        let out = Probe { log: agent_log.clone(), hold: Duration::from_millis(1) };
        tools.test_guarded_speech_queue(Gate(release.clone()), tools.voice_bank.exclusive(out));
        tools.test_speak("agent reply").unwrap();
        assert_eq!(play(&tools, clip, tools.voice_bank.epoch(), "u1"), Err("agent_speech"));
        release.store(true, Ordering::Release);
        let start = Instant::now();
        while tools.agent_speech_busy() {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(2));
        }
        // A line already playing holds the voice: agent speech that becomes ready waits for it.
        let line_log = probe(&tools, Duration::from_millis(150));
        play(&tools, clip, tools.voice_bank.epoch(), "u2").unwrap();
        let start = Instant::now();
        while tools.voice_bank.lines_played.load(Ordering::Acquire) < 1 {
            assert!(start.elapsed() < Duration::from_secs(5), "line never started");
            std::thread::sleep(Duration::from_millis(1));
        }
        let asked = Instant::now();
        tools.test_speak("second reply").unwrap();
        let start = Instant::now();
        while agent_log.lock().unwrap().len() < 2 {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(line_log.lock().unwrap().len(), 1, "the line finished before the agent spoke");
        assert!(asked.elapsed() >= Duration::from_millis(100), "agent output waited for the line");
        drop(t);
    }

    #[test]
    fn agent_speech_is_kept_in_the_bank() {
        let (_t, tools) = tools();
        let bank = &tools.voice_bank;
        let audio = speak::Audio { samples: vec![0.25; 400], sample_rate: 44_100, first_audio_ms: 0., synthesis_ms: 0. };
        let meta = |origin| ClipMeta {
            origin,
            line_id: None,
            text: "The build passed.".into(),
            language: "en".into(),
            voice: "M3".into(),
            generator: "supertonic-3".into(),
            settings: json!({"denoising_steps":5,"speed":1.05,"language":"en","backend":"auto"}),
        };
        bank.record(meta(Origin::Agent), audio,heimdall_archive::wall_ns());
        let start = Instant::now();
        loop {
            let counts = bank.store().unwrap().counts().unwrap();
            if counts.get("agent") == Some(&1) {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "{counts:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(bank.root.as_path(), tools.archive_session.lock().unwrap().as_ref().unwrap().parent().unwrap());
    }

    #[test]
    fn retired_bank_takes_remain_lossless_and_separate_from_jarvis() -> Result<()> {
        let (_t, tools) = tools();
        assert!(!tools.voice_bank.is_open());
        let store = tools.voice_bank.store()?;
        let id = add_clip(&tools, "legacy", 257);
        let audio = store.audio(id)?;
        assert_eq!(audio.sample_rate, 16_000);
        assert_eq!(audio.samples.len(), 257);
        for (i, sample) in audio.samples.iter().enumerate() {
            assert_eq!(sample.to_bits(), ((i as f32 * 0.01).sin() * 0.1).to_bits());
        }
        assert!(!store.takes("M3", "supertonic-3")?.is_empty());
        assert!(store.takes(speak::drama3::VOICE, speak::drama3::GENERATOR)?.is_empty());
        Ok(())
    }
}
