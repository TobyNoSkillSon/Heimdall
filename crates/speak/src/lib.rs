//! Local English/Polish TTS. Submission never waits for inference or playback.
pub mod coverage;
pub mod gpu_recovery;
pub mod drama3;
// Quoted voices: another person's voice for a quoted span (personal edition only, docs/personal/quoted-voices.md).
// `quoted_voices` (build.rs): the file is here and this is not the public edition; an export without it still builds.
#[cfg(quoted_voices)]
pub mod quoted_voices;
// Jarvis gives way to Phonon S when memory runs short (bug note 2026-11-03T22-38-44).
pub mod memory_line;
pub mod compute_flag;
mod onnx;
mod playback;
pub mod stretch;
pub mod route;
// Phonon S and the API voices (night 1022 menu): voices that stream at their own rate, stretched to Toby's speed.
pub mod voice;
#[cfg(not(feature = "public"))]
pub mod mini;
#[cfg(feature = "public")]
#[path = "mini_unavailable.rs"]
pub mod mini;
pub mod phonon;
pub mod pokka;
pub mod pokka_gate;
// Engine packages v1 (`heimdall-engines`, `docs/engines/speech.md`): external speech wrapper and first-party builtins.
pub mod engine;
use anyhow::{Result, ensure};
pub use onnx::{chunk_text, preprocess_text, write_wav_file};
pub use playback::{CoreAudioOutput, LevelHook, SpeakingHook, SpokenTextHook, set_level_hook, set_speaking_hook, set_spoken_text_hook, set_voice_gain, voice_gain};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Instant,
};

#[derive(Debug, Clone)]
pub struct Audio {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    pub first_audio_ms: f64,
    pub synthesis_ms: f64,
}
impl Audio {
    pub fn duration_s(&self) -> f64 {
        self.samples.len() as f64 / self.sample_rate as f64
    }
    pub fn real_time_factor(&self) -> f64 {
        self.synthesis_ms / 1000.0 / self.duration_s()
    }
    pub fn write_wav(&self, path: impl AsRef<Path>) -> Result<()> {
        write_wav_file(path, &self.samples, self.sample_rate as i32)
    }
}
/// Shared invalidation reaches the render callback without waiting for a worker poll.
#[derive(Clone)]
pub struct Cancellation(Arc<dyn Fn() -> bool + Send + Sync>);
impl Cancellation {
    pub fn new(check:impl Fn()->bool + Send + Sync + 'static)->Self {Self(Arc::new(check))}
    pub fn cancelled(&self)->bool {(self.0)()}
    pub fn or(self,check:impl Fn()->bool + Send + Sync + 'static)->Self {
        Self::new(move||self.cancelled() || check())
    }
    pub fn sample(&self,next:&mut impl FnMut()->f32)->f32 {if self.cancelled() {0.} else {next()}}
}
/// A restart invalidates queued and currently rendering chunks immediately.
#[derive(Debug)]
/// `Sentence`: the next audio starts saying this text (shown on the island as it starts playing).
pub enum SpeechPacket { Audio(Audio), RestartFirst, Sentence(String) }
/// `label`: the sentence this chunk starts, announced when the speaker reaches it.
pub struct PlaybackChunk { pub audio:Audio, pub generation:u64, pub label:Option<Arc<str>> }
/// What a stream's start check says right before its first sample (`PlaybackStream::with_start_check`).
pub enum MayStart {
    /// Start now.
    Start,
    /// Not yet: keep taking audio and look again.
    Wait,
    /// Never: the job fails with this error, unheard.
    Skip(anyhow::Error),
    /// Never: the job ends unplayed (its interrupt follows).
    Drop,
}
pub struct PlaybackStream {
    pub(crate) chunks:mpsc::Receiver<PlaybackChunk>,
    pub(crate) generation:Arc<AtomicU64>,
    /// Chunks taken off the producer before playback started (`take_ready`); they play first.
    early:std::collections::VecDeque<PlaybackChunk>,
    played:Arc<std::sync::atomic::AtomicBool>,
    /// The queue's claim on the speaking flag, which this stream's audio is part of.
    speaking:Option<Arc<playback::SpeakingHold>>,
    /// Toby's voice speed the audio was stretched to (1.0 = natural): playback's pre-buffer sizes itself by it.
    pub(crate) pace:f32,
    /// A later Jarvis sentence must pass verification before its audio can follow.
    checked_followup:bool,
    /// Consulted right before the first sample, after any pre-buffer (night 1022 review: the app's hold decided the
    /// line may start, then up to 1.2 s of pre-buffer passed with nobody looking at Toby again).
    start_check:Option<Box<dyn FnMut()->MayStart + Send>>,
    /// The one device this stream may play on (`SpeechQueue::speak_pinned`); None: the default output, followed.
    pin:Option<OutputPin>,
}
impl PlaybackStream {
    pub fn new(chunks:mpsc::Receiver<PlaybackChunk>,generation:Arc<AtomicU64>)->Self {Self {chunks,generation,early:Default::default(),played:Arc::new(std::sync::atomic::AtomicBool::new(false)),speaking:None,pace:1.,checked_followup:false,start_check:None,pin:None}}
    /// This stream plays only on `pin.device` (`OutputPin`).
    pub fn with_pin(mut self,pin:Option<OutputPin>)->Self {self.pin=pin;self}
    /// The device this stream is pinned to, if any: an output must play it there or not at all.
    pub fn pin(&self)->Option<&OutputPin> {self.pin.as_ref()}
    /// The output asks this right before its first sample (`may_start`); without one it starts.
    pub fn with_start_check(mut self,check:impl FnMut()->MayStart + Send + 'static)->Self {self.start_check=Some(Box::new(check));self}
    /// Whether the first sample may play now. Outputs with a pre-buffer call it once the pre-buffer is full, and
    /// again while it says `Wait`.
    pub fn may_start(&mut self)->MayStart {self.start_check.as_mut().map_or(MayStart::Start,|check|check())}
    /// Playback started: the check is done with (and lets go of whatever it holds).
    pub(crate) fn started(&mut self) {self.start_check=None;}
    /// The voice speed this stream's audio was stretched to (`Synthesizer::pace`).
    pub fn with_pace(mut self,pace:f32)->Self {self.pace=if pace.is_finite() && pace>0. {pace} else {1.};self}
    pub(crate) fn with_speaking(mut self,hold:Arc<playback::SpeakingHold>)->Self {self.speaking=Some(hold);self}
    pub(crate) fn speaking(&self)->Option<Arc<playback::SpeakingHold>> {self.speaking.clone()}
    /// Receipt set only by the output after it consumes audio.
    pub fn playback_receipt(&self)->Arc<std::sync::atomic::AtomicBool> {self.played.clone()}
    /// Moves what the producer has made so far off its bounded channel into this stream's own buffer, waiting up to
    /// `wait` for something new, for an output that may not start playing yet (the app's hold while Toby talks). The
    /// producer then never blocks on that output: Drama 3 answers its sentence checks only between packets, and a
    /// check past its deadline hands the sentence to the lighter voice (night review 20 Oct). Audio a restarted first
    /// sentence replaced is dropped. Nothing of this stream is audible meanwhile, so a reply that has been silent too
    /// long lets go of the speaking flag, as it does while a device waits for its first sample. False once the
    /// producer has finished.
    pub fn take_ready(&mut self,wait:std::time::Duration)->bool {
        if let Some(hold)=&self.speaking { hold.release_if_silent(Instant::now()); }
        let open=match self.chunks.recv_timeout(wait) {
            Ok(chunk)=>{
                self.early.push_back(chunk);
                loop {
                    match self.chunks.try_recv() {
                        Ok(chunk)=>self.early.push_back(chunk),
                        Err(mpsc::TryRecvError::Empty)=>break true,
                        Err(mpsc::TryRecvError::Disconnected)=>break false,
                    }
                }
            },
            Err(mpsc::RecvTimeoutError::Timeout)=>true,
            Err(mpsc::RecvTimeoutError::Disconnected)=>false,
        };
        let current=self.generation.load(Ordering::Acquire);
        self.early.retain(|chunk|chunk.generation==current);
        open
    }
    /// Audio taken early (`take_ready`) is waiting to play.
    pub fn has_audio(&self)->bool {
        let current=self.generation.load(Ordering::Acquire);
        self.early.iter().any(|chunk|chunk.generation==current)
    }
    pub(crate) fn recv(&mut self,timeout:std::time::Duration)->std::result::Result<PlaybackChunk,mpsc::RecvTimeoutError> {
        while let Some(chunk)=self.early.pop_front() {
            if chunk.generation==self.generation.load(Ordering::Acquire){return Ok(chunk);}
        }
        let deadline=Instant::now()+timeout;
        loop {
            let chunk=self.chunks.recv_timeout(deadline.saturating_duration_since(Instant::now()))?;
            if chunk.generation==self.generation.load(Ordering::Acquire){return Ok(chunk);}
        }
    }
    /// The next chunk without waiting (the render callback): chunks taken early first. Stale generations are the
    /// caller's to skip.
    pub(crate) fn try_next(&mut self)->std::result::Result<PlaybackChunk,mpsc::TryRecvError> {
        match self.early.pop_front() {
            Some(chunk)=>Ok(chunk),
            None=>self.chunks.try_recv(),
        }
    }
}
pub trait AudioOutput: Send + 'static {
    fn output(&mut self, audio: &Audio, cancel: &dyn Fn() -> bool) -> Result<()>;
    fn output_cancellable(&mut self,audio:&Audio,cancel:&dyn Fn()->bool,signal:Cancellation)->Result<()> {
        self.output(audio,&||cancel() || signal.cancelled())
    }
    fn output_stream(&mut self, mut chunks: PlaybackStream, cancel:&dyn Fn()->bool, signal:Cancellation) -> Result<()> {
        loop {
            if cancel() || signal.cancelled() { return Ok(()); }
            match chunks.recv(std::time::Duration::from_millis(5)) {
                Ok(chunk)=>{
                    let epoch=chunks.generation.clone();let expected=chunk.generation;
                    let playing=!chunk.audio.samples.is_empty() && !cancel() && !signal.cancelled();
                    self.output_cancellable(&chunk.audio,cancel,signal.clone().or(move||epoch.load(Ordering::Acquire)!=expected))?;
                    if playing {chunks.played.store(true,Ordering::Release);}
                },
                Err(mpsc::RecvTimeoutError::Timeout)=>{},
                Err(mpsc::RecvTimeoutError::Disconnected)=>return Ok(()),
            }
        }
    }
}
/// Offline sink for tests/daytime validation. Never initializes a speaker device.
pub struct WavOutput {
    path: PathBuf,
    writer: Option<hound::WavWriter<std::io::BufWriter<std::fs::File>>>,
    sample_rate: Option<u32>,
}
impl WavOutput {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            writer: None,
            sample_rate: None,
        }
    }
}
impl AudioOutput for WavOutput {
    fn output(&mut self, audio: &Audio, cancel: &dyn Fn() -> bool) -> Result<()> {
        if !cancel() {
            if self.writer.is_none() {
                self.writer = Some(hound::WavWriter::create(
                    &self.path,
                    hound::WavSpec {
                        channels: 1,
                        sample_rate: audio.sample_rate,
                        bits_per_sample: 32,
                        sample_format: hound::SampleFormat::Float,
                    },
                )?);
                self.sample_rate = Some(audio.sample_rate);
            }
            ensure!(
                self.sample_rate == Some(audio.sample_rate),
                "WAV stream sample rate changed"
            );
            let writer = self.writer.as_mut().unwrap();
            for &s in &audio.samples {
                writer.write_sample(s)?;
            }
            writer.flush()?;
        }
        Ok(())
    }
}
pub trait Synthesizer: Send + 'static {
    fn synthesize(&mut self, text: &str, lang: &str, cancel: &dyn Fn() -> bool) -> Result<Audio>;
    /// The speed its audio is played at relative to natural speech (Speaking ▸ Speed), read at each job.
    fn pace(&self) -> f32 { 1. }
    /// Night 1127 review: this synthesis is Drama 3 on the GPU, so a reply raises Arsenal's red (`Ahead::hold_red`).
    /// The lighter voices and previews say false; fakes keep the default.
    fn gpu_heavy(&self) -> bool { true }
    fn stream(&mut self, text: &str, lang: &str, cancel: &dyn Fn() -> bool,
              emit: &mut dyn FnMut(&Audio) -> Result<()>) -> Result<Audio> {
        let mut all=Audio{samples:vec![],sample_rate:44100,first_audio_ms:0.,synthesis_ms:0.};
        for part in chunk_text(text,Some(120)) {
            ensure!(!cancel(),"speech interrupted");
            let audio=self.synthesize(&part,lang,cancel)?;
            if !cancel(){emit(&audio)?;}
            if all.samples.is_empty(){all.sample_rate=audio.sample_rate;all.first_audio_ms=audio.first_audio_ms;}
            all.samples.extend_from_slice(&audio.samples);all.synthesis_ms+=audio.synthesis_ms;
        }
        Ok(all)
    }
    fn stream_packets(&mut self,text:&str,lang:&str,cancel:&dyn Fn()->bool,
        emit:&mut dyn FnMut(SpeechPacket)->Result<()>)->Result<Audio> {
        // The queue keeps Drama 3's delivery tags for Jarvis (`drama3::strip_other_tags`); a voice that does not
        // override this never sees them, nor does its island label (21 Nov).
        let text=drama3::strip_tags(text);let text=text.as_str();
        emit(SpeechPacket::Sentence(text.into()))?;
        self.stream(text,lang,cancel,&mut |audio|emit(SpeechPacket::Audio(audio.clone())))
    }

}
#[derive(Debug)]
pub enum SpeechEvent {
    /// Audio reached the output; the stream ended, including an interruption or later failure.
    PlaybackEnded { completed_at: Instant },
    /// The job was cancelled; `heard` when some of its audio had reached the output (Toby heard its start).
    Cancelled { job: u64, heard: bool },
    Complete {
        job: u64,
        completed_at: Instant,
        first_audio_ms: f64,
        real_time_factor: f64,
    },
    Failed {
        job: u64,
        error: String,
    },
}
struct Job {
    id: u64,
    epoch: u64,
    text: String,
    lang: String,
}
/// A particular output attempt, including the queue that owns its job ids.
#[derive(Clone)]
pub struct OutputJob {
    active: ActiveOutput,
    pub id: u64,
    epoch: u64,
}
type ActiveOutput = Arc<std::sync::Mutex<Option<(u64, u64, Arc<std::sync::atomic::AtomicBool>)>>>;
pub struct SpeechQueue {
    active: ActiveOutput,
    /// The speaking claim held across this queue's jobs (released by `interrupt`).
    speaking: Arc<playback::SpeakingHold>,
    sender: Option<mpsc::SyncSender<Job>>,
    epoch: Arc<AtomicU64>,
    ids: AtomicU64,
    /// Jobs accepted and not yet finished (queued, synthesizing or playing), cancelled ones included.
    pending: Arc<AtomicU64>,
    /// Jobs cancelled one by one (`cancel_jobs`).
    dropped: Arc<Dropped>,
    worker: Option<JoinHandle<()>>,
    pub events: mpsc::Receiver<SpeechEvent>,
}
/// One job with its synthesis running: the chunks it makes, their restart generation, and the producer to join.
struct Prepared {
    job: Job,
    chunks: mpsc::Receiver<PlaybackChunk>,
    generation: Arc<AtomicU64>,
    producer: JoinHandle<Result<(f64, f64)>>,
    pace: f32,
    heavy: bool,
}

/// The queue's synthesizer and its waiting jobs, shared with the producers so a job's synthesis starts as soon as the
/// one before it is synthesized, while that one is still playing (23 Nov, Toby 19:54: "sometimes there'll be one
/// sentence and then we have to wait"): a reply queued in stretches (a persona's answer as it streams) plays with no
/// gap at the joins. One synthesis at a time still; the job order is kept.
struct Ahead<S> {
    synth: std::sync::Mutex<S>,
    jobs: std::sync::Mutex<mpsc::Receiver<Job>>,
    /// The next jobs, their synthesis already started, in queue order (a producer that finishes before the job ahead of it was taken adds behind it).
    next: std::sync::Mutex<std::collections::VecDeque<Prepared>>,
    epoch: Arc<AtomicU64>,
    /// Jobs cancelled one by one (`SpeechQueue::cancel_jobs`), the rest of the queue untouched.
    dropped: Arc<Dropped>,
    /// arsenal-yield (bug notes 2026-11-26T03-25-30, 2026-11-26T03-25-53): Arsenal's red for the whole reply, raised
    /// when the first job's synthesis starts and dropped once no job is queued, synthesizing or playing (then the
    /// flag's linger), so Arsenal never takes the GPU between the lines of one reply.
    reply_red: std::sync::Mutex<Option<compute_flag::Red>>,
    /// The flag to raise; None: the app's (`compute_flag::installed`), looked up at each raise. Tests give their own.
    flag: Option<Arc<compute_flag::Flag>>,
}

/// The ids of jobs cancelled one by one, until each settles; and the jobs that may play only while a condition holds
/// (`SpeechQueue::play_only_while`, `SpeechQueue::speak_pinned`), until each settles, with the output device each is
/// pinned to, if any. A job whose condition fails counts as cancelled from then on, so its render callback plays
/// silence at once and nothing of it starts later.
/// The render callback asks `has` once per sample: with no condition registered (`.2` zero, the usual case) it takes
/// the one lock it always took.
#[derive(Default)]
struct Dropped(
    std::sync::Mutex<std::collections::HashSet<u64>>,
    std::sync::Mutex<Conditions>,
    std::sync::atomic::AtomicUsize,
);
/// Each conditioned job's condition and the device it is pinned to, if any.
type Conditions = std::collections::HashMap<u64, (Arc<std::sync::atomic::AtomicBool>, Option<u32>)>;
impl Dropped {
    fn has(&self, id: u64) -> bool {
        if relock(&self.0).contains(&id) { return true; }
        if self.2.load(Ordering::Acquire) == 0 { return false; }
        let failed = relock(&self.1).get(&id).is_some_and(|(holds, _)| !holds.load(Ordering::Acquire));
        // Latched: a condition that failed once keeps the job cancelled, whatever it says later.
        if failed { relock(&self.0).insert(id); }
        failed
    }
    fn hold_to(&self, id: u64, holds: Arc<std::sync::atomic::AtomicBool>, device: Option<u32>) {
        let mut conditions = relock(&self.1);
        conditions.insert(id, (holds, device));
        self.2.store(conditions.len(), Ordering::Release);
    }
    /// The device job `id` is pinned to, with its condition (`SpeechQueue::speak_pinned`).
    fn pin(&self, id: u64) -> Option<OutputPin> {
        if self.2.load(Ordering::Acquire) == 0 { return None; }
        relock(&self.1).get(&id).and_then(|(holds, device)| device.map(|device| OutputPin { device, holds: holds.clone() }))
    }
    fn settle(&self, id: u64) {
        relock(&self.0).remove(&id);
        let mut conditions = relock(&self.1);
        conditions.remove(&id);
        self.2.store(conditions.len(), Ordering::Release);
    }
}

/// A job pinned to one output device (`SpeechQueue::speak_pinned`): its stream opens on `device` itself (never on
/// "the default output", which CoreAudio moves to the next device by itself), is never reopened or moved, and ends
/// the moment `device` stops being the default output or fails. Every such end turns `holds` false, so the job ends
/// `Cancelled`, never `Failed`, and nothing retries it anywhere.
#[derive(Clone, Debug)]
pub struct OutputPin {
    /// CoreAudio's ID of the device (`route::default_output_id` when it was chosen).
    pub device: u32,
    /// The job's condition (`SpeechQueue::play_only_while`): false once the line may no longer play.
    pub holds: Arc<std::sync::atomic::AtomicBool>,
}

/// Locks `m` even when a panicking synthesis poisoned it: the panic fails only its own job, never the queue (a
/// poisoned synthesizer lock used to kill the worker and silence all later speech).
fn relock<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl<S: Synthesizer> Ahead<S> {
    /// Starts `j`'s synthesis on its own thread. Once it is synthesized, the job queued behind it (if one is already
    /// waiting) starts the same way and waits in `next`.
    /// Red goes up for the reply (once; later jobs of it keep the same red) and is renewed while audio comes.
    fn hold_red(&self, heavy: bool) {
        let mut red = relock(&self.reply_red);
        if !heavy { return }
        if red.is_none() {
            *red = self.flag.clone().or_else(compute_flag::installed).map(|flag| flag.raise("Jarvis speech"));
        }
    }
    fn progress(&self) {
        if let Some(red) = relock(&self.reply_red).as_ref() {
            red.progress();
        }
    }
    fn produce(ctx: &Arc<Self>, j: Job) -> Prepared {
        let (pace, heavy) = { let synth = relock(&ctx.synth); (synth.pace(), synth.gpu_heavy()) };
        ctx.hold_red(heavy);
        // Unbounded (voice-drop sweep 27 Nov, bug note 2026-11-27T19-28-10): a job synthesized ahead has no reader
        // until the job before it has played out. With eight slots its producer, Drama 3's request loop, blocked on
        // the ninth chunk for the rest of that playback and could not answer the worker's word-check request, whose
        // 4 s deadline then threw away a good take of the stretch's next sentence ("word coverage deadline", six times
        // in persona mode 18:41-19:23) and left a gap while it was said again. A reply's audio is a few MB.
        let (tx, chunks) = mpsc::channel::<PlaybackChunk>();
        let generation = Arc::new(AtomicU64::new(0));
        let producer_generation = generation.clone();
        let (me, text, lang, epoch, id) = (ctx.clone(), j.text.clone(), j.lang.clone(), j.epoch, j.id);
        let producer = thread::spawn(move || -> Result<(f64, f64)> {
            let started = Instant::now();
            let cancel = || me.epoch.load(Ordering::Acquire) != epoch || me.dropped.has(id);
            let generated = (|| -> Result<(f64, f64)> {
                if cancel() { anyhow::bail!("speech interrupted"); }
                let mut first_audio = None;
                let mut label: Option<Arc<str>> = None;
                let audio = relock(&me.synth).stream_packets(&text, &lang, &cancel, &mut |packet| {
                    if cancel() { anyhow::bail!("speech interrupted"); }
                    match packet {
                        SpeechPacket::RestartFirst => { label = None; producer_generation.fetch_add(1, Ordering::AcqRel); Ok(()) }
                        SpeechPacket::Sentence(text) => { label = Some(text.into()); Ok(()) }
                        SpeechPacket::Audio(audio) => {
                            first_audio.get_or_insert(started.elapsed().as_secs_f64() * 1000.);
                            me.progress();
                            let sent = tx.send(PlaybackChunk { audio, generation: producer_generation.load(Ordering::Acquire), label: label.take() })
                                .map_err(|_| anyhow::anyhow!("speech output closed"));
                            // Handed over (the channel is unbounded, so this tracks generation, not playback): still speech.
                            // Generation that ends long before playback lets the stall rule lower red; playback needs no GPU.
                            me.progress();
                            sent
                        }
                    }
                })?;
                Ok((first_audio.unwrap_or(0.), audio.synthesis_ms / 1000. / audio.duration_s()))
            })();
            // Synthesized while its audio still plays: the next waiting job starts now (never after a failure or a
            // cancel; the worker takes jobs itself while it waits for one).
            if generated.is_ok() && !cancel() {
                // Under the `next` lock: the job's producer, which may finish first, adds its own successor behind it.
                let mut next = relock(&me.next);
                let waiting = me.jobs.try_lock().ok().and_then(|jobs| jobs.try_recv().ok());
                if let Some(job) = waiting {
                    next.push_back(Ahead::produce(&me, job));
                }
            }
            generated
        });
        Prepared { job: j, chunks, generation, producer, pace, heavy }
    }
}
impl SpeechQueue {
    pub fn new(synth: impl Synthesizer, output: impl AudioOutput) -> Self {
        Self::new_speaking(synth, output, playback::global_speaking(), playback::SPEAKING_LINGER)
    }
    /// The queue with its speaking flag and linger given (tests observe their own flag).
    pub(crate) fn new_speaking(synth: impl Synthesizer, output: impl AudioOutput, owner: Arc<playback::Speaking>, linger: std::time::Duration) -> Self {
        Self::new_with_flag(synth, output, owner, linger, None)
    }
    /// The queue raising `flag` for its replies instead of the app's (tests).
    pub(crate) fn new_with_flag(synth: impl Synthesizer, mut output: impl AudioOutput, owner: Arc<playback::Speaking>, linger: std::time::Duration,
        flag: Option<Arc<compute_flag::Flag>>) -> Self {
        let speaking = playback::SpeakingHold::new(owner, linger);
        let worker_speaking = speaking.clone();
        let active = Arc::new(std::sync::Mutex::new(None));
        let worker_active = active.clone();
        let (tx, rx) = mpsc::sync_channel::<Job>(32);
        let (et, er) = mpsc::channel();
        let epoch = Arc::new(AtomicU64::new(0));
        let worker_epoch = epoch.clone();
        let pending = Arc::new(AtomicU64::new(0));
        let worker_pending = pending.clone();
        let dropped = Arc::new(Dropped::default());
        let worker_dropped = dropped.clone();
        let ctx = Arc::new(Ahead {
            synth: std::sync::Mutex::new(synth),
            jobs: std::sync::Mutex::new(rx),
            next: std::sync::Mutex::new(std::collections::VecDeque::new()),
            epoch: worker_epoch.clone(),
            dropped: worker_dropped.clone(),
            reply_red: std::sync::Mutex::new(None),
            flag,
        });
        let worker = thread::spawn(move || {
            loop {
                // A job whose synthesis already started while the last one played (`Ahead`), else the next to come.
                let prepared = relock(&ctx.next).pop_front();
                let p = match prepared {
                    Some(p) => p,
                    None => {
                        let jobs = relock(&ctx.jobs);
                        // The reply is over when nothing is queued, synthesizing or playing: Arsenal's red drops
                        // (green follows after the flag's linger; a job arriving within it keeps the same red).
                        let waiting = match jobs.try_recv() {
                            Ok(job) => Some(job),
                            Err(mpsc::TryRecvError::Empty) => { relock(&ctx.reply_red).take(); None }
                            Err(mpsc::TryRecvError::Disconnected) => { relock(&ctx.reply_red).take(); break }
                        };
                        if let Some(job) = waiting {
                            drop(jobs);
                            Ahead::produce(&ctx, job)
                        } else {
                        // While the reply's claim is held, wait only until its linger runs out: a job that arrives in
                        // time keeps the claim through its synthesis gap.
                        let j = match worker_speaking.deadline() {
                            Some(due) => match jobs.recv_timeout(due.saturating_duration_since(Instant::now())) {
                                Ok(job) => job,
                                Err(mpsc::RecvTimeoutError::Timeout) => {
                                    worker_speaking.release_if_due(Instant::now());
                                    continue;
                                }
                                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                            },
                            None => match jobs.recv() {
                                Ok(job) => job,
                                Err(_) => break,
                            },
                        };
                        drop(jobs);
                        Ahead::produce(&ctx, j)
                        }
                    }
                };
                // Every exit from this iteration, cancelled or not, settles the job.
                struct Settle<'a>(&'a AtomicU64, &'a Dropped, u64);
                impl Drop for Settle<'_> {
                    fn drop(&mut self) {
                        self.1.settle(self.2);
                        self.0.fetch_sub(1, Ordering::AcqRel);
                    }
                }
                let _settle = Settle(&worker_pending, &worker_dropped, p.job.id);
                let Prepared { job: j, chunks, generation, producer, pace, heavy } = p;
                let cancel = || worker_epoch.load(Ordering::Acquire) != j.epoch || worker_dropped.has(j.id);
                if cancel() {
                    // Its producer stops on the cancel (or on the closed channel) and starts nothing after it.
                    drop(chunks);
                    let _ = producer.join();
                    let _ = et.send(SpeechEvent::Cancelled {job:j.id,heard:false});
                    continue;
                }
                let mut heard = false;
                let result = (|| -> Result<(f64,f64)> {
                    // One device stream for the whole utterance. The producer never waits on playback
                    // (`Ahead::produce`): a reply's audio is held in full if it is made faster than it plays.
                    let epoch=worker_epoch.clone();let expected=j.epoch;let (dropped,id)=(worker_dropped.clone(),j.id);
                    let signal=Cancellation::new(move||epoch.load(Ordering::Acquire)!=expected||dropped.has(id));
                    let mut stream=PlaybackStream::new(chunks,generation).with_speaking(worker_speaking.clone()).with_pace(pace)
                        .with_pin(worker_dropped.pin(j.id));
                    stream.checked_followup = heavy && drama3::display_sentences(&j.text).len() > 1;
                    let played=stream.playback_receipt();
                    *relock(&worker_active) = Some((j.id, j.epoch, played.clone()));
                    let playback=output.output_stream(stream,&cancel,signal);
                    *relock(&worker_active) = None;
                    heard=played.load(Ordering::Acquire);
                    if heard {
                        let _ = et.send(SpeechEvent::PlaybackEnded {completed_at:Instant::now()});
                    }
                    let generated=producer.join().map_err(|_|anyhow::anyhow!("speech producer panicked"))?;
                    playback?;
                    generated
                })();
                if cancel() {
                    let _ = et.send(SpeechEvent::Cancelled {job:j.id,heard});
                    continue;
                }
                // Only the output worker owns the receipt. An empty success must follow the
                // normal failed-job path so the exact milestone can be offered once more.
                let event = match result {
                    Ok(_) if !heard => SpeechEvent::Failed {
                        job: j.id,
                        error: "no_audio_played".into(),
                    },
                    Ok((first_audio_ms, real_time_factor)) => SpeechEvent::Complete {
                        job: j.id,
                        completed_at: Instant::now(),
                        first_audio_ms,
                        real_time_factor,
                    },
                    Err(e) => SpeechEvent::Failed {
                        job: j.id,
                        error: e.to_string(),
                    },
                };
                let _ = et.send(event);
            }
        });
        Self {
            speaking,
            active,
            sender: Some(tx),
            epoch,
            ids: AtomicU64::new(1),
            pending,
            dropped,
            worker: Some(worker),
            events: er,
        }
    }
    pub fn speak(&self, text: impl Into<String>, lang: &str) -> Result<u64> {
        self.speak_with(text.into(), lang, None)
    }
    fn speak_with(&self, text: String, lang: &str, pin: Option<(u32, Arc<std::sync::atomic::AtomicBool>)>) -> Result<u64> {
        ensure!(matches!(lang, "en" | "pl"), "unsupported language");
        ensure!(
            !text.trim().is_empty() && text.len() < 32_768,
            "empty or excessive speech"
        );
        // Strip whole tags before punctuation-based chunking can split a tag. The rest of the punctuation stays
        // for the island's text; each voice normalizes what it says. Drama 3's delivery tags stay for Jarvis
        // (`drama3::voiced_sentences`); every voice and the island drop them (21 Nov).
        let text = drama3::strip_other_tags(&text);
        ensure!(!drama3::normalize(&text).is_empty(), "no spoken text");
        let id = self.ids.fetch_add(1, Ordering::Relaxed);
        // A pinned job is pinned before it exists for the worker: its stream can never open unpinned.
        if let Some((device, holds)) = pin { self.dropped.hold_to(id, holds, Some(device)); }
        self.pending.fetch_add(1, Ordering::AcqRel);
        let sent = self.sender.as_ref().unwrap().try_send(Job {
            id,
            epoch: self.epoch.load(Ordering::Acquire),
            text,
            lang: lang.into(),
        });
        if let Err(e) = sent {
            self.pending.fetch_sub(1, Ordering::AcqRel);
            self.dropped.settle(id);
            anyhow::bail!("speech queue unavailable: {e}");
        }
        Ok(id)
    }
    /// `speak`, pinned to output `device` while `holds` stays true (`OutputPin`): it plays on that device or nowhere,
    /// never on the speakers CoreAudio would move a default-output stream to. Its condition is `play_only_while`'s
    /// (the queue lets go of `holds` when the job settles), registered before the job is queued. Mac reply speech
    /// routing (app remote/speech_route.rs): a phone turn's line said on the Mac's AirPods.
    pub fn speak_pinned(&self, text: impl Into<String>, lang: &str, device: u32, holds: Arc<std::sync::atomic::AtomicBool>) -> Result<u64> {
        self.speak_with(text.into(), lang, Some((device, holds)))
    }
    /// True while any accepted job is queued, synthesizing or playing.
    pub fn busy(&self) -> bool {
        self.pending.load(Ordering::Acquire) > 0
    }
    pub fn output_job(&self) -> Option<OutputJob> {
        let (id, epoch, _) = relock(&self.active).clone()?;
        Some(OutputJob { active: self.active.clone(), id, epoch })
    }
    /// Reserve a targeted cancellation while the same output still owns the
    /// device. The predicate must only read flags, never invoke playback.
    pub fn cancel_output_jobs(&self, job: &OutputJob, ids: &[u64], audible: impl FnOnce(bool) -> bool) -> bool {
        if !Arc::ptr_eq(&job.active, &self.active) || !ids.contains(&job.id) { return false; }
        let active = relock(&self.active);
        let Some((id, epoch, played)) = active.as_ref() else { return false };
        if (*id, *epoch) != (job.id, job.epoch) || self.epoch.load(Ordering::Acquire) != job.epoch
            || self.dropped.has(job.id) || !audible(played.load(Ordering::Acquire)) { return false; }
        self.cancel_jobs(ids);
        true
    }
    /// Cancels these jobs only, queued or playing (each ends with `Cancelled`); the jobs around them go on. Persona mode
    /// ending drops the persona's lines still to be said (fresh review 23 Nov).
    pub fn cancel_jobs(&self, ids: &[u64]) {
        relock(&self.dropped.0).extend(ids.iter().copied().filter(|&id| id < self.ids.load(Ordering::Acquire)));
    }
    /// Job `id` (queued, synthesizing or playing) plays only while `holds` is true: once it is false the job is
    /// cancelled as by `cancel_jobs` (silence from the next device buffer, `Cancelled` at its end), and setting it
    /// back to true never revives it. The queue keeps its clone of `holds` until the job settles, so the caller sees
    /// the job settled once it holds the only reference (`Arc::strong_count(&holds) == 1`). Mac reply speech routing
    /// (app remote/speech_route.rs): a phone-origin reply said on the Mac plays only on AirPods, never the speakers.
    /// An id this queue never issued is ignored.
    pub fn play_only_while(&self, id: u64, holds: Arc<std::sync::atomic::AtomicBool>) {
        if id >= self.ids.load(Ordering::Acquire) { return; }
        self.dropped.hold_to(id, holds, None);
    }
    /// Call at Toby's speech onset. Cancels playback and all previously queued jobs.
    pub fn interrupt(&self) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        self.speaking.release();
    }
}
impl Drop for SpeechQueue {
    fn drop(&mut self) {
        self.interrupt();
        self.sender.take();
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

#[cfg(test)]
mod queue_tests {
    use super::*;
    struct Slow;
    impl Synthesizer for Slow {
        fn synthesize(&mut self, _: &str, _: &str, cancel: &dyn Fn() -> bool) -> Result<Audio> {
            for _ in 0..200 {
                ensure!(!cancel(), "speech interrupted");
                thread::sleep(std::time::Duration::from_millis(1));
            }
            Ok(Audio { samples: vec![0.; 16], sample_rate: 16_000, first_audio_ms: 0., synthesis_ms: 1. })
        }
    }
    struct Null;
    impl AudioOutput for Null {
        fn output(&mut self, _: &Audio, _: &dyn Fn() -> bool) -> Result<()> {
            Ok(())
        }
    }
    fn settle(q: &SpeechQueue) {
        let start = Instant::now();
        while q.busy() {
            assert!(start.elapsed().as_secs() < 5, "queue never settled");
            thread::sleep(std::time::Duration::from_millis(2));
        }
    }
    #[test]
    fn failed_synthesis_without_output_never_emits_playback_ended() -> Result<()> {
        struct Fails;
        impl Synthesizer for Fails {fn synthesize(&mut self,_:&str,_:&str,_:&dyn Fn()->bool)->Result<Audio> {anyhow::bail!("injected synthesis failure")}}
        let q=SpeechQueue::new(Fails,Null);q.speak("No speech was produced.","en")?;settle(&q);
        let events:Vec<_>=q.events.try_iter().collect();
        assert!(events.iter().all(|e|!matches!(e,SpeechEvent::PlaybackEnded {..})),"{events:?}");
        assert!(matches!(events.as_slice(),[SpeechEvent::Failed {..}]));Ok(())
    }
    #[test]
    fn a_panicking_synthesis_fails_only_its_own_job() -> Result<()> {
        // The first line panics inside the synthesizer (poisoning its lock); the lines after it still speak.
        struct PanicsOnce(bool);
        impl Synthesizer for PanicsOnce {
            fn synthesize(&mut self,_:&str,_:&str,_:&dyn Fn()->bool)->Result<Audio> {
                if !self.0 { self.0=true; panic!("injected synthesis panic"); }
                Ok(Audio {samples:vec![0.1;16],sample_rate:16000,first_audio_ms:0.,synthesis_ms:1.})
            }
        }
        let q=SpeechQueue::new(PanicsOnce(false),Null);
        let first=q.speak("This one panics.","en")?;settle(&q);
        let second=q.speak("This one speaks.","en")?;let third=q.speak("So does this one.","en")?;settle(&q);
        let events:Vec<_>=q.events.try_iter().collect();
        assert!(events.iter().any(|e|matches!(e,SpeechEvent::Failed {job,..} if *job==first)),"{events:?}");
        for id in [second,third] {
            assert!(events.iter().any(|e|matches!(e,SpeechEvent::Complete {job,..} if *job==id)),"{id}: {events:?}");
        }
        Ok(())
    }
    #[test]
    fn cancelled_jobs_alone_are_dropped() -> Result<()> {
        let q=SpeechQueue::new(Slow,Null);
        let first=q.speak("His first line.","en")?;let second=q.speak("His second line.","en")?;let third=q.speak("Heimdall's line.","en")?;
        q.cancel_jobs(&[first,second]);settle(&q);
        let events:Vec<_>=q.events.try_iter().collect();
        for id in [first,second] {assert!(events.iter().any(|e|matches!(e,SpeechEvent::Cancelled {job,..} if *job==id)),"{id}: {events:?}");}
        assert!(events.iter().any(|e|matches!(e,SpeechEvent::Complete {job,..} if *job==third)),"{events:?}");
        assert!(relock(&q.dropped.0).is_empty(),"settled ids leave the set");
        Ok(())
    }
    /// Mac reply speech routing: a job held to a condition plays while it holds; once it fails the job is cancelled
    /// and never revived, the jobs around it go on, and the queue lets go of the condition when the job settles.
    #[test]
    fn a_job_held_to_a_condition_is_cancelled_when_it_fails() -> Result<()> {
        use std::sync::atomic::AtomicBool;
        let q=SpeechQueue::new(Slow,Null);
        let kept=Arc::new(AtomicBool::new(true));let lost=Arc::new(AtomicBool::new(true));
        let first=q.speak("Said on his AirPods.","en")?;let second=q.speak("The AirPods went away.","en")?;let third=q.speak("Heimdall's own line.","en")?;
        q.play_only_while(first,kept.clone());q.play_only_while(second,lost.clone());
        q.play_only_while(9_999,Arc::new(AtomicBool::new(false)));
        lost.store(false,Ordering::Release);
        assert!(q.dropped.has(second),"a failed condition counts as cancelled");
        lost.store(true,Ordering::Release);
        settle(&q);
        let events:Vec<_>=q.events.try_iter().collect();
        assert!(events.iter().any(|e|matches!(e,SpeechEvent::Complete {job,..} if *job==first)),"{events:?}");
        assert!(events.iter().any(|e|matches!(e,SpeechEvent::Cancelled {job,..} if *job==second)),"{events:?}");
        assert!(events.iter().any(|e|matches!(e,SpeechEvent::Complete {job,..} if *job==third)),"{events:?}");
        assert!(relock(&q.dropped.1).is_empty(),"settled jobs leave the conditions, the unknown id never entered");
        assert_eq!((Arc::strong_count(&kept),Arc::strong_count(&lost)),(1,1),"the caller sees each job settled");
        Ok(())
    }
    /// Mac reply speech routing: a pinned job reaches the output with its device and condition from its first moment
    /// (registered before the job is queued, so its stream can never open unpinned), the jobs around it carry no pin,
    /// a pinned job whose condition fails before it plays ends `Cancelled` and unplayed, and the queue lets go of each
    /// condition as its job settles.
    #[test]
    fn a_pinned_job_reaches_the_output_with_its_device_and_only_it() -> Result<()> {
        use std::sync::atomic::AtomicBool;
        struct Pins(Arc<std::sync::Mutex<Vec<Option<u32>>>>);
        impl AudioOutput for Pins {
            fn output(&mut self, _: &Audio, _: &dyn Fn() -> bool) -> Result<()> { Ok(()) }
            fn output_stream(&mut self, mut chunks: PlaybackStream, cancel: &dyn Fn() -> bool, _: Cancellation) -> Result<()> {
                relock(&self.0).push(chunks.pin().map(|p| p.device));
                while !cancel() {
                    match chunks.recv(std::time::Duration::from_millis(5)) {
                        Ok(_) => chunks.played.store(true, Ordering::Release),
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                Ok(())
            }
        }
        let seen = Arc::new(std::sync::Mutex::new(vec![]));
        let q = SpeechQueue::new(Slow, Pins(seen.clone()));
        let (on, lost) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicBool::new(true)));
        let before = q.speak("Heimdall's own line.", "en")?;
        let pinned = q.speak_pinned("Said on his AirPods.", "en", 7, on.clone())?;
        let gone = q.speak_pinned("The AirPods went before this one.", "en", 7, lost.clone())?;
        lost.store(false, Ordering::Release);
        let after = q.speak("Another of Heimdall's.", "en")?;
        settle(&q);
        assert_eq!(*relock(&seen), [None, Some(7), None], "the cancelled pinned job never reached the output");
        let events: Vec<_> = q.events.try_iter().collect();
        for job in [before, pinned, after] {
            assert!(events.iter().any(|e| matches!(e, SpeechEvent::Complete { job: j, .. } if *j == job)), "{job}: {events:?}");
        }
        assert!(events.iter().any(|e| matches!(e, SpeechEvent::Cancelled { job, heard: false } if *job == gone)), "{events:?}");
        assert!(relock(&q.dropped.1).is_empty(), "every condition let go");
        assert_eq!((Arc::strong_count(&on), Arc::strong_count(&lost)), (1, 1));
        Ok(())
    }
    #[test]
    fn mini_prefix_without_eos_never_completes_the_job() -> Result<()> {
        struct Truncated;
        impl Synthesizer for Truncated {
            fn gpu_heavy(&self) -> bool { false }
            fn synthesize(&mut self, _: &str, _: &str, _: &dyn Fn() -> bool) -> Result<Audio> {
                unreachable!()
            }
            fn stream(&mut self, _: &str, _: &str, _: &dyn Fn() -> bool,
                      emit: &mut dyn FnMut(&Audio) -> Result<()>) -> Result<Audio> {
                emit(&Audio { samples: vec![0.125; 4 * 2048], sample_rate: 44_100,
                              first_audio_ms: 0., synthesis_ms: 0. })?;
                anyhow::bail!("missing Mini EOS")
            }
        }
        let q = SpeechQueue::new(Truncated, Null);
        let id = q.speak("Partial generation.", "en")?;
        settle(&q);
        let events: Vec<_> = q.events.try_iter().collect();
        assert!(matches!(events.as_slice(), [
            SpeechEvent::PlaybackEnded { .. }, SpeechEvent::Failed { job, error }
        ] if *job == id && error == "missing Mini EOS"), "{events:?}");
        Ok(())
    }
    #[test]
    fn successful_drain_without_playback_is_a_miss() -> Result<()> {
        struct Drain;
        impl AudioOutput for Drain {
            fn output(&mut self, _: &Audio, _: &dyn Fn() -> bool) -> Result<()> { unreachable!() }
            fn output_stream(&mut self, mut stream: PlaybackStream, _: &dyn Fn() -> bool, _: Cancellation) -> Result<()> {
                while !matches!(stream.recv(std::time::Duration::from_millis(5)), Err(mpsc::RecvTimeoutError::Disconnected)) {}
                Ok(())
            }
        }
        let q = SpeechQueue::new(Slow, Drain);
        let id = q.speak("Unheard.", "en")?;
        settle(&q);
        let events: Vec<_> = q.events.try_iter().collect();
        assert!(matches!(events.as_slice(), [SpeechEvent::Failed { job, error }] if *job == id && error == "no_audio_played"));
        Ok(())
    }
    #[test]
    fn output_failure_before_first_sample_never_emits_playback_ended() -> Result<()> {
        struct One;
        impl Synthesizer for One {fn synthesize(&mut self,_:&str,_:&str,_:&dyn Fn()->bool)->Result<Audio> {Ok(Audio {samples:vec![0.1;16],sample_rate:16000,first_audio_ms:0.,synthesis_ms:0.})}}
        struct Fails;
        impl AudioOutput for Fails {fn output(&mut self,_:&Audio,_:&dyn Fn()->bool)->Result<()> {anyhow::bail!("output device unavailable")}}
        let q=SpeechQueue::new(One,Fails);q.speak("Not played.","en")?;settle(&q);
        assert!(q.events.try_iter().all(|e|!matches!(e,SpeechEvent::PlaybackEnded {..})));Ok(())
    }
    /// Queue tests run on real time at half the production scale (linger 30 ms, sentences 60 ms of synthesis apart,
    /// the same 2:1 ratio as 300 ms and 150 ms), so each finishes in a fraction of a second.
    const SCALED_LINGER: std::time::Duration = std::time::Duration::from_millis(30);
    const SCALED_GAP: std::time::Duration = std::time::Duration::from_millis(60);
    const SCALED_CHUNK: std::time::Duration = std::time::Duration::from_millis(40);
    /// Synthesis takes `SCALED_GAP` per sentence; one sentence is `SCALED_CHUNK` long.
    struct Gap;
    impl Synthesizer for Gap {
        fn synthesize(&mut self, _: &str, _: &str, cancel: &dyn Fn() -> bool) -> Result<Audio> {
            let start = Instant::now();
            while start.elapsed() < SCALED_GAP {
                ensure!(!cancel(), "speech interrupted");
                thread::sleep(std::time::Duration::from_millis(1));
            }
            Ok(Audio { samples: vec![0.5; 640], sample_rate: 16_000, first_audio_ms: 0., synthesis_ms: 0. })
        }
    }
    /// An output that plays each chunk for `SCALED_CHUNK` and claims the flag the way the device does.
    struct Timed {
        last_end: Arc<std::sync::Mutex<Option<Instant>>>,
    }
    impl AudioOutput for Timed {
        fn output(&mut self, _: &Audio, _: &dyn Fn() -> bool) -> Result<()> {
            Ok(())
        }
        fn output_stream(&mut self, mut chunks: PlaybackStream, cancel: &dyn Fn() -> bool, signal: Cancellation) -> Result<()> {
            let mut audibility = playback::Audibility::new(chunks.speaking());
            loop {
                if cancel() || signal.cancelled() {
                    audibility.cancelled();
                    return Ok(());
                }
                audibility.poll(Instant::now());
                match chunks.recv(std::time::Duration::from_millis(2)) {
                    Ok(_) => {
                        audibility.audible();
                        thread::sleep(SCALED_CHUNK);
                        *self.last_end.lock().unwrap() = Some(Instant::now());
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        let at = self.last_end.lock().unwrap().unwrap_or_else(Instant::now);
                        audibility.ended(at);
                        return Ok(());
                    }
                }
            }
        }
    }
    /// The flag's transitions with the instant each was emitted.
    fn flag_log() -> (Arc<playback::Speaking>, Arc<std::sync::Mutex<Vec<(bool, Instant)>>>) {
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = log.clone();
        (playback::Speaking::new(Box::new(move |on| sink.lock().unwrap().push((on, Instant::now())))), log)
    }
    fn wait_for(limit: std::time::Duration, mut done: impl FnMut() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < limit, "timed out");
            thread::sleep(std::time::Duration::from_millis(1));
        }
    }
    /// 23 Nov (Toby 19:54, "one sentence and then we have to wait"): a reply queued in stretches plays with no gap at
    /// the joins. Each job's synthesis (60 ms) starts while the job before it still plays (150 ms), so the next audio is
    /// ready when the last ends. Before: every join waited the whole synthesis.
    #[test]
    fn the_next_job_is_synthesized_while_the_last_one_plays() {
        struct Synth60(Arc<std::sync::Mutex<Vec<Instant>>>);
        impl Synthesizer for Synth60 {
            fn synthesize(&mut self, _: &str, _: &str, cancel: &dyn Fn() -> bool) -> Result<Audio> {
                self.0.lock().unwrap().push(Instant::now());
                thread::sleep(std::time::Duration::from_millis(60));
                ensure!(!cancel(), "speech interrupted");
                Ok(Audio { samples: vec![0.5; 640], sample_rate: 16_000, first_audio_ms: 0., synthesis_ms: 60. })
            }
        }
        /// Plays each chunk for 150 ms and keeps when each played.
        struct Plays(Arc<std::sync::Mutex<Vec<(Instant, Instant)>>>);
        impl AudioOutput for Plays {
            fn output(&mut self, _: &Audio, _: &dyn Fn() -> bool) -> Result<()> { Ok(()) }
            fn output_stream(&mut self, mut chunks: PlaybackStream, cancel: &dyn Fn() -> bool, _: Cancellation) -> Result<()> {
                loop {
                    if cancel() { return Ok(()) }
                    match chunks.recv(std::time::Duration::from_millis(1)) {
                        Ok(_) => {
                            let start = Instant::now();
                            thread::sleep(std::time::Duration::from_millis(150));
                            self.0.lock().unwrap().push((start, Instant::now()));
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                    }
                }
            }
        }
        let (synths, plays) = (Arc::new(std::sync::Mutex::new(vec![])), Arc::new(std::sync::Mutex::new(vec![])));
        let (owner, _log) = flag_log();
        let q = SpeechQueue::new_speaking(Synth60(synths.clone()), Plays(plays.clone()), owner, SCALED_LINGER);
        for stretch in ["First stretch.", "Second stretch.", "Third stretch.", "Fourth stretch."] {
            q.speak(stretch, "en").unwrap();
        }
        settle(&q);
        let (plays, synths) = (plays.lock().unwrap().clone(), synths.lock().unwrap().clone());
        assert_eq!((plays.len(), synths.len()), (4, 4));
        for k in 1..4 {
            assert!(synths[k] < plays[k - 1].1, "job {k} was synthesized while job {} played", k - 1);
            let gap = plays[k].0.saturating_duration_since(plays[k - 1].1);
            assert!(gap < std::time::Duration::from_millis(30), "join {k}: {gap:?} of silence");
        }
        // A cancel still drops everything queued, the job synthesized ahead included.
        for stretch in ["One.", "Two.", "Three."] { q.speak(stretch, "en").unwrap(); }
        thread::sleep(std::time::Duration::from_millis(100));
        q.interrupt();
        settle(&q);
        assert!(plays.len() + 1 >= 4 && q.events.try_iter().any(|e| matches!(e, SpeechEvent::Cancelled { .. })));
    }

    /// arsenal-yield (bug notes 2026-11-26T03-25-30, 2026-11-26T03-25-53; Toby: "generate the entire response and only
    /// after your response is generated the arsenal should take over"): one red from the first job's synthesis to the
    /// end of the reply. The second part arrives while the first still plays, long after the flag's linger, and finds
    /// the same red; green comes only after the whole reply.
    #[test]
    fn arsenal_stays_paused_for_the_whole_reply_not_one_line() {
        use compute_flag::{Flag, FlagFile, State, Timing};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flag.json");
        let read = |p: &std::path::Path| serde_json::from_slice::<FlagFile>(&std::fs::read(p).unwrap()).unwrap();
        let timing = Timing { ttl: std::time::Duration::from_secs(2), refresh: std::time::Duration::from_millis(20),
            linger: std::time::Duration::from_millis(40), stall: std::time::Duration::from_secs(5) };
        let flag = Flag::start_with(path.clone(), timing);
        /// Synthesizes in 60 ms and notes whether red was on disk when it started.
        struct Synth(std::path::PathBuf, Arc<std::sync::Mutex<Vec<bool>>>);
        impl Synthesizer for Synth {
            fn synthesize(&mut self, _: &str, _: &str, _: &dyn Fn() -> bool) -> Result<Audio> {
                let red = serde_json::from_slice::<FlagFile>(&std::fs::read(&self.0)?)?.state == State::Red;
                self.1.lock().unwrap().push(red);
                thread::sleep(std::time::Duration::from_millis(60));
                Ok(Audio { samples: vec![0.5; 640], sample_rate: 16_000, first_audio_ms: 0., synthesis_ms: 60. })
            }
        }
        /// Plays each chunk for 300 ms.
        struct Plays;
        impl AudioOutput for Plays {
            fn output(&mut self, _: &Audio, _: &dyn Fn() -> bool) -> Result<()> { Ok(()) }
            fn output_stream(&mut self, mut chunks: PlaybackStream, cancel: &dyn Fn() -> bool, _: Cancellation) -> Result<()> {
                loop {
                    if cancel() { return Ok(()) }
                    match chunks.recv(std::time::Duration::from_millis(1)) {
                        Ok(_) => thread::sleep(std::time::Duration::from_millis(300)),
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                    }
                }
            }
        }
        let red_at_synth = Arc::new(std::sync::Mutex::new(vec![]));
        let (owner, _log) = flag_log();
        let q = SpeechQueue::new_with_flag(Synth(path.clone(), red_at_synth.clone()), Plays, owner, SCALED_LINGER, Some(flag.clone()));
        assert_eq!(read(&path).state, State::Green);
        q.speak("The first part of the reply.", "en").unwrap();
        // The first part is synthesized by ~60 ms and plays to ~360 ms; the second comes at 200 ms, 140 ms after the
        // first part's synthesis ended (more than three lingers).
        let mut seen = vec![];
        let start = Instant::now();
        while start.elapsed() < std::time::Duration::from_millis(200) {
            seen.push(read(&path));
            thread::sleep(std::time::Duration::from_millis(3));
        }
        q.speak("The second part, which the agent sent later.", "en").unwrap();
        while q.busy() {
            seen.push(read(&path));
            thread::sleep(std::time::Duration::from_millis(3));
        }
        let first_red = seen.iter().position(|f| f.state == State::Red).expect("red went up");
        assert!(seen[first_red..].iter().all(|f| f.state == State::Red && f.seq == 1), "one red through the reply, no green between its parts");
        assert_eq!(*red_at_synth.lock().unwrap(), [true, true], "red was on disk before each part synthesized");
        wait_for(std::time::Duration::from_secs(2), || read(&path).state == State::Green);
        // The next reply is a new red.
        q.speak("Another reply.", "en").unwrap();
        settle(&q);
        assert!(read(&path).seq == 2);
    }

    /// Voice-drop sweep 27 Nov (bug note 2026-11-27T19-28-10, persona mode): a stretch synthesized ahead while the
    /// one before it still plays must never wait on playback. Drama 3's request loop is that producer, and the worker
    /// gives each word-check request 4 s: blocked on a full channel behind a long stretch, the loop missed it and a
    /// good take was thrown away (`word coverage deadline`). Here the second stretch makes 40 chunks while the first
    /// is held playing; every one is handed over at once.
    #[test]
    fn a_stretch_made_ahead_never_waits_on_the_one_playing() {
        use std::sync::atomic::AtomicBool;
        struct Stretches(Arc<AtomicBool>, Arc<std::sync::Mutex<Option<std::time::Duration>>>);
        impl Synthesizer for Stretches {
            fn synthesize(&mut self, _: &str, _: &str, _: &dyn Fn() -> bool) -> Result<Audio> { anyhow::bail!("buffered path was used") }
            fn stream_packets(&mut self, text: &str, _: &str, _: &dyn Fn() -> bool, emit: &mut dyn FnMut(SpeechPacket) -> Result<()>) -> Result<Audio> {
                let audio = || Audio { samples: vec![0.3; 64], sample_rate: 44_100, first_audio_ms: 0., synthesis_ms: 0. };
                emit(SpeechPacket::Sentence(text.into()))?;
                if text.starts_with("First") {
                    emit(SpeechPacket::Audio(audio()))?;
                    // The second stretch is queued before this one's synthesis ends, so it is made ahead.
                    thread::sleep(std::time::Duration::from_millis(30));
                    return Ok(audio());
                }
                let began = Instant::now();
                for _ in 0..40 { emit(SpeechPacket::Audio(audio()))?; }
                *self.1.lock().unwrap() = Some(began.elapsed());
                self.0.store(true, Ordering::Release);
                Ok(audio())
            }
        }
        /// Holds the first stretch playing until the second has made all its chunks (at most 1.5 s).
        struct Holds(Arc<AtomicBool>, Arc<std::sync::Mutex<Vec<bool>>>);
        impl AudioOutput for Holds {
            fn output(&mut self, _: &Audio, _: &dyn Fn() -> bool) -> Result<()> { Ok(()) }
            fn output_stream(&mut self, mut chunks: PlaybackStream, cancel: &dyn Fn() -> bool, _: Cancellation) -> Result<()> {
                let first = self.1.lock().unwrap().is_empty();
                if first {
                    let deadline = Instant::now() + std::time::Duration::from_millis(1500);
                    while !self.0.load(Ordering::Acquire) && Instant::now() < deadline { thread::sleep(std::time::Duration::from_millis(1)); }
                    self.1.lock().unwrap().push(self.0.load(Ordering::Acquire));
                } else {
                    self.1.lock().unwrap().push(true);
                }
                loop {
                    if cancel() { return Ok(()) }
                    match chunks.recv(std::time::Duration::from_millis(1)) {
                        Ok(_) => chunks.played.store(true, Ordering::Release),
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                    }
                }
            }
        }
        let (made, took, held) = (Arc::new(AtomicBool::new(false)), Arc::new(std::sync::Mutex::new(None)), Arc::new(std::sync::Mutex::new(vec![])));
        let q = SpeechQueue::new(Stretches(made.clone(), took.clone()), Holds(made, held.clone()));
        q.speak("First stretch.", "en").unwrap();
        q.speak("Second stretch.", "en").unwrap();
        settle(&q);
        assert_eq!(*held.lock().unwrap(), [true, true], "the second stretch waited for the first to finish playing");
        let took = took.lock().unwrap().unwrap();
        assert!(took < std::time::Duration::from_millis(200), "handing over 40 chunks took {took:?}");
    }

    /// Three sentences queued back to back: one continuous speaking span through the synthesis gaps, which end
    /// `SCALED_LINGER` after the last sample of the last one.
    #[test]
    fn a_reply_of_queued_sentences_is_one_speaking_span() {
        let (owner, log) = flag_log();
        let last_end = Arc::new(std::sync::Mutex::new(None));
        let q = SpeechQueue::new_speaking(Gap, Timed { last_end: last_end.clone() }, owner, SCALED_LINGER);
        for sentence in ["First sentence.", "Second sentence.", "Third sentence."] {
            q.speak(sentence, "en").unwrap();
        }
        wait_for(std::time::Duration::from_secs(5), || log.lock().unwrap().iter().any(|(on, _)| !on));
        let log = log.lock().unwrap().clone();
        let values: Vec<bool> = log.iter().map(|(on, _)| *on).collect();
        assert_eq!(values, [true, false], "one span: no drop and regrow between sentences");
        let end = last_end.lock().unwrap().unwrap();
        let off = log[1].1;
        assert!(off >= end + SCALED_LINGER - std::time::Duration::from_millis(5), "released before the linger ran out");
        assert!(off < end + SCALED_LINGER + std::time::Duration::from_millis(100), "released late");
    }
    /// Interrupt ends a held span at once, not after the linger: the linger here is 10 s.
    #[test]
    fn interrupt_ends_a_held_span_at_once() {
        let (owner, log) = flag_log();
        let q = SpeechQueue::new_speaking(Gap, Timed { last_end: Default::default() }, owner, std::time::Duration::from_secs(10));
        for sentence in ["First sentence.", "Second sentence.", "Third sentence."] {
            q.speak(sentence, "en").unwrap();
        }
        wait_for(std::time::Duration::from_secs(5), || log.lock().unwrap().iter().any(|(on, _)| *on));
        thread::sleep(std::time::Duration::from_millis(80));
        let interrupted = Instant::now();
        q.interrupt();
        wait_for(std::time::Duration::from_secs(1), || log.lock().unwrap().iter().any(|(on, _)| !on));
        let log = log.lock().unwrap().clone();
        assert_eq!(log.iter().map(|(on, _)| *on).collect::<Vec<_>>(), [true, false]);
        assert!(log[1].1 - interrupted < std::time::Duration::from_millis(100), "the flag fell at once");
        settle(&q);
    }
    /// Two Speed releases, the first sample still waiting for Jarvis, and both played. The second release
    /// (`interrupt` then `speak`, as the app's sample does) cancels the waiting one; only the last sample plays.
    #[test]
    fn a_newer_release_cancels_a_sample_still_waiting_for_its_voice() -> Result<()> {
        struct Waits(Arc<std::sync::atomic::AtomicBool>);
        impl Synthesizer for Waits {
            fn synthesize(&mut self, t: &str, _: &str, cancel: &dyn Fn() -> bool) -> Result<Audio> {
                let start = Instant::now();
                while !self.0.load(Ordering::Acquire) {
                    ensure!(!cancel(), "speech interrupted");
                    ensure!(start.elapsed().as_secs() < 5, "voice never loaded");
                    thread::sleep(std::time::Duration::from_millis(1));
                }
                let marker = if t.starts_with("first") { 0.1 } else { 0.9 };
                Ok(Audio { samples: vec![marker; 16], sample_rate: 16_000, first_audio_ms: 0., synthesis_ms: 0. })
            }
        }
        struct Record(Arc<std::sync::Mutex<Vec<f32>>>);
        impl AudioOutput for Record {
            fn output(&mut self, a: &Audio, cancel: &dyn Fn() -> bool) -> Result<()> {
                if !cancel() {
                    self.0.lock().unwrap().push(a.samples[0]);
                }
                Ok(())
            }
        }
        let gate = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let played = Arc::new(std::sync::Mutex::new(Vec::new()));
        let q = SpeechQueue::new(Waits(gate.clone()), Record(played.clone()));
        q.speak("first speed sample", "en")?;
        thread::sleep(std::time::Duration::from_millis(20)); // the first sample is waiting for its voice
        q.interrupt();
        q.speak("second speed sample", "en")?;
        gate.store(true, Ordering::Release);
        settle(&q);
        assert_eq!(*played.lock().unwrap(), [0.9], "only the last sample plays");
        Ok(())
    }
    #[test]
    fn first_sentence_restart_cuts_playing_and_queued_prefix_before_complete_retry() -> Result<()> {
        use std::sync::atomic::AtomicBool;
        let heard=Arc::new(AtomicBool::new(false));let cut=Arc::new(AtomicBool::new(false));
        let log=Arc::new(std::sync::Mutex::new(Vec::new()));
        struct Restart {heard:Arc<AtomicBool>,cut:Arc<AtomicBool>}
        impl Synthesizer for Restart {
            fn synthesize(&mut self,_:&str,_:&str,_:&dyn Fn()->bool)->Result<Audio>{anyhow::bail!("buffered path")}
            fn stream_packets(&mut self,_:&str,_:&str,_:&dyn Fn()->bool,emit:&mut dyn FnMut(SpeechPacket)->Result<()>)->Result<Audio>{
                let audio=|value|Audio {samples:vec![value;4],sample_rate:44100,first_audio_ms:0.,synthesis_ms:0.};
                emit(SpeechPacket::Audio(audio(0.1)))?;
                let deadline=Instant::now()+std::time::Duration::from_secs(2);
                while !self.heard.load(Ordering::Acquire){ensure!(Instant::now()<deadline,"prefix not playing");thread::sleep(std::time::Duration::from_millis(1));}
                emit(SpeechPacket::Audio(audio(0.2)))?; // Old queued tail must be discarded.
                emit(SpeechPacket::RestartFirst)?;
                while !self.cut.load(Ordering::Acquire){ensure!(Instant::now()<deadline,"prefix did not stop");thread::sleep(std::time::Duration::from_millis(1));}
                let accepted=audio(0.8);emit(SpeechPacket::Audio(accepted.clone()))?;Ok(accepted)
            }
        }
        struct Sink {heard:Arc<AtomicBool>,cut:Arc<AtomicBool>,log:Arc<std::sync::Mutex<Vec<f32>>>}
        impl AudioOutput for Sink {
            fn output(&mut self,a:&Audio,cancel:&dyn Fn()->bool)->Result<()> {
                self.log.lock().unwrap().push(a.samples[0]);
                if a.samples[0]==0.1 {
                    self.heard.store(true,Ordering::Release);let deadline=Instant::now()+std::time::Duration::from_secs(2);
                    while !cancel(){ensure!(Instant::now()<deadline,"playing prefix was not cut");thread::sleep(std::time::Duration::from_millis(1));}
                    self.cut.store(true,Ordering::Release);
                }
                Ok(())
            }
        }
        let q=SpeechQueue::new(Restart {heard:heard.clone(),cut:cut.clone()},Sink {heard,cut,log:log.clone()});
        q.speak("First. Next.","en")?;settle(&q);
        assert_eq!(*log.lock().unwrap(),[0.1,0.8]);
        assert!(matches!(q.events.try_recv()?,SpeechEvent::PlaybackEnded {..}));
        assert!(matches!(q.events.try_recv()?,SpeechEvent::Complete {..}));
        Ok(())
    }
    #[test]
    fn streaming_reaches_output_before_synthesis_completes() -> Result<()> {
        use std::sync::atomic::AtomicBool;
        struct Streaming(Arc<AtomicBool>);
        impl Synthesizer for Streaming {
            fn synthesize(&mut self,_:&str,_:&str,_:&dyn Fn()->bool)->Result<Audio> {anyhow::bail!("buffered path was used")}
            fn stream(&mut self,text:&str,_:&str,c:&dyn Fn()->bool,emit:&mut dyn FnMut(&Audio)->Result<()>)->Result<Audio> {
                assert_eq!(text,"Okay.");
                let audio=Audio {samples:vec![0.1;100],sample_rate:16000,first_audio_ms:1.,synthesis_ms:2.};
                emit(&audio)?;
                let deadline=Instant::now()+std::time::Duration::from_secs(2);
                while !self.0.load(Ordering::Acquire) {ensure!(!c() && Instant::now()<deadline,"first chunk was buffered");thread::sleep(std::time::Duration::from_millis(1));}
                emit(&audio)?;Ok(audio)
            }
        }
        struct Sink(Arc<AtomicBool>);
        impl AudioOutput for Sink {
            fn output(&mut self,_:&Audio,_:&dyn Fn()->bool)->Result<()> {self.0.store(true,Ordering::Release);Ok(())}
        }
        let heard=Arc::new(AtomicBool::new(false));let q=SpeechQueue::new(Streaming(heard.clone()),Sink(heard.clone()));
        q.speak("[calm, slow] Okay.","en")?;settle(&q);assert!(heard.load(Ordering::Acquire));
        assert!(matches!(q.events.try_recv()?,SpeechEvent::PlaybackEnded {..}));
        assert!(matches!(q.events.try_recv()?,SpeechEvent::Complete {..}));Ok(())
    }
    /// night1112 (bug note 2026-11-11T20-07-49, Toby: check the Mac does not wait for the whole reply either): a line
    /// through `stream_packets`, the path every reply voice takes (`LazySynth`), plays its first sentence before the
    /// second is synthesized, and each chunk carries its sentence's words to the speaker.
    #[test]
    fn a_lines_first_sentence_plays_before_the_next_is_synthesized() -> Result<()> {
        use std::sync::atomic::AtomicBool;
        struct Sentences(Arc<AtomicBool>);
        impl Synthesizer for Sentences {
            fn synthesize(&mut self,_:&str,_:&str,_:&dyn Fn()->bool)->Result<Audio> {anyhow::bail!("buffered path was used")}
            fn stream_packets(&mut self,_:&str,_:&str,c:&dyn Fn()->bool,emit:&mut dyn FnMut(SpeechPacket)->Result<()>)->Result<Audio> {
                let audio=|value|Audio {samples:vec![value;100],sample_rate:44_100,first_audio_ms:0.,synthesis_ms:0.};
                emit(SpeechPacket::Sentence("One.".into()))?;
                emit(SpeechPacket::Audio(audio(0.1)))?;
                let deadline=Instant::now()+std::time::Duration::from_secs(2);
                while !self.0.load(Ordering::Acquire) {ensure!(!c() && Instant::now()<deadline,"the first sentence waited for the rest of the line");thread::sleep(std::time::Duration::from_millis(1));}
                emit(SpeechPacket::Sentence("Two.".into()))?;
                emit(SpeechPacket::Audio(audio(0.2)))?;
                Ok(audio(0.2))
            }
        }
        struct Sink {heard:Arc<AtomicBool>,played:Arc<std::sync::Mutex<Vec<(f32,Option<String>)>>>}
        impl AudioOutput for Sink {
            fn output(&mut self,_:&Audio,_:&dyn Fn()->bool)->Result<()> {anyhow::bail!("unlabelled path was used")}
            fn output_stream(&mut self,mut chunks:PlaybackStream,cancel:&dyn Fn()->bool,_:Cancellation)->Result<()> {
                loop {
                    if cancel() {return Ok(());}
                    match chunks.recv(std::time::Duration::from_millis(2)) {
                        Ok(chunk)=>{self.played.lock().unwrap().push((chunk.audio.samples[0],chunk.label.map(|l|l.to_string())));chunks.played.store(true,Ordering::Release);self.heard.store(true,Ordering::Release);}
                        Err(mpsc::RecvTimeoutError::Timeout)=>{},
                        Err(mpsc::RecvTimeoutError::Disconnected)=>return Ok(()),
                    }
                }
            }
        }
        let heard=Arc::new(AtomicBool::new(false));let played=Arc::new(std::sync::Mutex::new(Vec::new()));
        let q=SpeechQueue::new(Sentences(heard.clone()),Sink{heard,played:played.clone()});
        q.speak("One. Two.","en")?;settle(&q);
        assert_eq!(*played.lock().unwrap(),[(0.1,Some("One.".into())),(0.2,Some("Two.".into()))]);
        assert!(matches!(q.events.try_recv()?,SpeechEvent::PlaybackEnded {..}));
        assert!(matches!(q.events.try_recv()?,SpeechEvent::Complete {..}));Ok(())
    }
    #[test]
    fn busy_covers_queued_and_running_jobs_and_clears_when_finished_or_interrupted() -> Result<()> {
        let q = SpeechQueue::new(Slow, Null);
        assert!(!q.busy());
        q.speak("one", "en")?;
        q.speak("two", "en")?;
        assert!(q.busy());
        settle(&q);
        q.speak("three", "en")?;
        q.interrupt();
        settle(&q);
        Ok(())
    }
    /// Night review 20 Oct: an output that may not start yet (the app's hold while Toby talks) takes the producer's
    /// chunks early, so a producer far ahead of the bounded channel never blocks; the early chunks play first, in
    /// order, and those a restarted first sentence replaced never play.
    #[test]
    fn chunks_taken_early_never_block_the_producer_and_play_first_in_order() -> Result<()> {
        let (tx,rx)=mpsc::sync_channel::<PlaybackChunk>(8);
        let generation=Arc::new(AtomicU64::new(0));
        let chunk=|n:usize,generation:u64|PlaybackChunk{audio:Audio{samples:vec![n as f32;4],sample_rate:44_100,first_audio_ms:0.,synthesis_ms:0.},generation,label:None};
        let producer_generation=generation.clone();
        let producer=thread::spawn(move || -> Result<std::time::Duration> {
            let began=Instant::now();
            for n in 0..40 { tx.send(chunk(n,0)).map_err(|_|anyhow::anyhow!("closed"))?; }
            // A restarted first sentence: what was sent so far is stale.
            producer_generation.fetch_add(1,Ordering::AcqRel);
            for n in 100..140 { tx.send(chunk(n,1)).map_err(|_|anyhow::anyhow!("closed"))?; }
            Ok(began.elapsed())
        });
        let mut stream=PlaybackStream::new(rx,generation);
        let began=Instant::now();
        while stream.take_ready(std::time::Duration::from_millis(5)) { ensure!(began.elapsed()<std::time::Duration::from_secs(2),"producer never finished"); }
        let sent=producer.join().unwrap()?;
        assert!(sent<std::time::Duration::from_millis(500),"the producer waited on the held output: {sent:?}");
        assert!(stream.has_audio());
        let mut heard=vec![];
        while let Ok(chunk)=stream.recv(std::time::Duration::from_millis(5)) { heard.push(chunk.audio.samples[0] as usize); }
        assert_eq!(heard,(100..140).collect::<Vec<_>>(),"early chunks first, in order, the replaced ones dropped");
        assert!(!stream.has_audio());
        Ok(())
    }
}
