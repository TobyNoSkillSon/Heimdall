//! Speech glue between the agent and `speak`: the lazily loaded synthesizer, the voice-speed sample, delivery-gated
//! synthesis and output, and the level, words and speaking taps the island reads.
use super::*;

/// Load the synthesizer on its own worker only after the first requested reply. Fallback uses the shared Phonon model.
pub(crate) struct LazySynth {
    pub(super) drama3: Option<Arc<speak::drama3::Service>>,
    pub(super) session: PathBuf,
    /// Keep each synthesized chunk in the voice bank store as training data (agent replies).
    pub(super) record: Option<(Arc<crate::voice_bank::Bank>, voicebank::Origin)>,
    /// Voice speed in percent (Speaking ▸ Speed), read at each utterance.
    pub(super) speed: Arc<AtomicU16>,
    /// The Speed slider's sample: Jarvis only, loading him first if he is not resident (`None`: agent speech).
    pub(super) sample: Option<SampleVoice>,
    /// Speaking ▸ the voice (night 1022 menu), read per utterance; `None` (tests): Jarvis, then Phonon S.
    pub(super) voices: Option<Arc<crate::speech_voice::Voices>>,
}
/// The Speed slider's sample voice ("the speed test … doesn't have a Jarvis voice"): the sample waits for
/// Jarvis to load, the slider row says so meanwhile, and no other voice ever speaks it. `hold` keeps Jarvis resident
/// for the sample even while Heimdall is paused or Speaking is off (the residency tick reads it).
#[derive(Clone)]
pub(crate) struct SampleVoice {
    pub(crate) hold: Arc<Mutex<Option<std::time::Instant>>>,
    /// Bumped by each new sample, so a stale "Jarvis unavailable" never clears a newer row state.
    pub(crate) generation: Arc<AtomicU64>,
    /// The slider row's note (`UiUpdate::VoiceSample`).
    pub(crate) note: Arc<dyn Fn(Option<String>) + Send + Sync>,
}
impl SampleVoice {
    pub(super) fn show(&self, note: Option<&str>) {
        (self.note)(note.map(str::to_owned));
    }
    /// The sample is over: Jarvis stays resident a little longer for the next slider move, then the usual residency
    /// applies again.
    pub(super) fn release(&self) {
        *self.hold.lock().unwrap() = Some(std::time::Instant::now() + SAMPLE_KEEP);
    }
}
/// How long the sample waits for Jarvis to load: a warm load is 5.1 s (18 Oct); a cold disk reads 27 GB first.
pub(super) const SAMPLE_LOAD_WAIT: std::time::Duration = std::time::Duration::from_secs(90);
/// Jarvis stays resident this long after a sample while nothing else wants him (the next slider move speaks at once).
pub(super) const SAMPLE_KEEP: std::time::Duration = std::time::Duration::from_secs(45);
/// What the island shows of Heimdall's voice, straight from playback to the UI channel: each sentence as it starts
/// playing (`SpokenText`, `None` at the end), and the loudness for the waveform (~33 updates a second while a voice
/// plays, none otherwise). Display signals, not journalled.
pub(crate) fn attach_speech_level(ui: Option<ui::Ui>, tools: std::sync::Weak<Tools>) {
    *SPEECH_CUT_UI.write().unwrap() = ui.clone();
    *UI_VOICE_ON.lock().unwrap() = false;
    speak::set_level_hook(ui.map(|u| Arc::new(move |level: f32| {
        u.send(ui::UiUpdate::SpeechLevel((level.clamp(0., 1.) * 1000.).round() as u16));
    }) as speak::LevelHook));
    // Echo guard (23 Oct): each sentence through speakers is the reference its echo on the microphone is compared
    // with (pipeline/echo_guard.rs); the route is read as it starts.
    let echo = tools.clone();
    let echo_for_calls = tools.clone();
    speak::set_spoken_text_hook(Some(Arc::new(move |text: Option<&str>| {
        let mut persona_line = false;
        with_tools(&echo, |t| {
            if text.is_some() { persona_line = t.persona_line_playing(); }
            let now = capture::host_now_ns();
            // A sentence of the answer starting while the speaking flag is still up (an ack's linger): its first audio.
            if text.is_some() && !t.voice_bank.ack_playing() { crate::latency::audio(); }
            match text {
                Some(s) => {
                    // A line that starts after a call ends plays at full level, and the other way round (volume only).
                    t.apply_call_level();
                    t.speech_policy.sentence_started(s, now, crate::pipeline::output_route::current() == crate::pipeline::output_route::Route::Speakers)
                }
                None => t.speech_policy.voice_stopped(now),
            }
        });
        if let Some(u) = ui {
            emit_spoken_text(Some(u), text, persona_line, &UI_VOICE_ON);
        }
    }) as speak::SpokenTextHook));
    // One flag for agent speech and the Speed sample: `speak` raises it when the first sample reaches the speaker
    // and drops it when the last one has passed.
    with_tools(&tools, |t| t.toby.hook());
    // Also the latency map's first-audio mark (lab/latency), with or without a UI.
    speak::set_speaking_hook(Some(Arc::new(move |on: bool| {
        // Speech starting while Heimdall is audible is not Toby's turn by itself (`hold`).
        with_tools(&tools, |t| t.toby.set_audible(on));
        if !on { with_tools(&tools, |t| t.speech_policy.voice_stopped(capture::host_now_ns())); }
        // The latency map's first audible answer: an acknowledgement playing is logged apart.
        if on {
            let mut ack = false;
            with_tools(&tools, |t| ack = t.voice_bank.ack_playing());
            if ack { crate::latency::ack_audible() } else { crate::latency::audio() }
        }
        if let Some(u) = ui { emit_speaking(u, on, &UI_VOICE_ON); }
    }) as speak::SpeakingHook));
    install_call_voice_hook(&echo_for_calls);
}
/// Bug note 2026-11-05T02-32-17 (Toby, 02:31: "stop as soon as ANYONE talks, guests included"), restored night 1128
/// (bug note 2026-11-28T05-39-06 item 1), narrowed night 1130 (bug note 2026-11-29T08-17-16; Toby, 29 Nov 08:17: "a
/// voice of someone who I'm supposed to listen to… Anything else doesn't interrupt you and doesn't stop you"): only a
/// guest Toby listens to (`listen_to`) can stop him. With nobody listened to, no call voice does. While he listens to
/// a guest, a voice still open `GUEST_CUT_AFTER` later waits for the speaker tracker's verdict and cuts only when the
/// tracker names the listened guest in it (`Tools::listened_guest_tick`, bridge/call_interrupt.rs); an unnamed voice
/// or no verdict never does. A cut leaves protected answers queued. A voice never holds a reply waiting to start (night 1127:
/// calls hold nothing). Nothing runs while Heimdall is silent.
pub(crate) fn install_call_voice_hook(tools: &std::sync::Weak<Tools>) {
    let Some(t) = tools.upgrade() else { return };
    let weak = tools.clone();
    t.speech_policy.set_call_voice_hook(Some(Arc::new(move |source: &str, at: Option<u64>| {
        let mut speaking = false;
        with_tools(&weak, |t| speaking = t.heimdall_speaking());
        let Some(at) = at.filter(|_| speaking) else { return };
        let (weak, source) = (weak.clone(), source.to_owned());
        std::thread::spawn(move || {
            std::thread::sleep(super::speech_policy::GUEST_CUT_AFTER);
            let mut listening = false;
            with_tools(&weak, |t| listening = t.speech_policy.listening_guests());
            if !listening {
                // Nobody listened to: no call voice stops Heimdall (night 1130).
                return;
            }
            // Listening to a guest: only the listened guest's identified voice cuts (bridge/call_interrupt.rs).
            let mut kept_noted = false;
            loop {
                let mut again = false;
                with_tools(&weak, |t| again = t.listened_guest_tick(&source, at, capture::host_now_ns(), &mut kept_noted));
                if !again { return; }
                std::thread::sleep(super::call_interrupt::POLL);
            }
        });
    })));
}
/// Runs `f` on the tools if they are still alive. These hooks run inside speak's playback lock: if the hook held the
/// last handle, dropping Tools there could take that lock again, so the last handle is dropped on its own thread.
fn with_tools(tools: &std::sync::Weak<Tools>, f: impl FnOnce(&Tools)) {
    let Some(t) = tools.upgrade() else { return };
    f(&t);
    if Arc::strong_count(&t) == 1 { std::thread::spawn(move || drop(t)); }
}
/// The island's handle for cut audio (`cut_speech`), set with the speech hooks.
static SPEECH_CUT_UI: std::sync::RwLock<Option<ui::Ui>> = std::sync::RwLock::new(None);
/// Whether the island currently thinks Heimdall's voice is playing. Guarded by a mutex across flag update and
/// `Ui::send` so `HeimdallSpeechCut`, `HeimdallSpeaking(true)`, and `SpokenText(Some)` reach the UI queue in a
/// strictly consistent order (bug note 2026-12-17T14-25-56).
static UI_VOICE_ON: Mutex<bool> = Mutex::new(false);
fn emit_speaking(ui: ui::Ui, on: bool, state: &Mutex<bool>) {
    let mut voice_on = state.lock().unwrap_or_else(|e| e.into_inner());
    *voice_on = on;
    ui.send(ui::UiUpdate::HeimdallSpeaking(on));
}
fn emit_spoken_text(ui: Option<ui::Ui>, text: Option<&str>, persona_line: bool, state: &Mutex<bool>) {
    emit_spoken_text_with(text, persona_line, state, |update| {
        if let Some(u) = ui { u.send(update); }
    });
}
fn emit_spoken_text_with(text: Option<&str>, persona_line: bool, state: &Mutex<bool>, mut send: impl FnMut(ui::UiUpdate)) {
    let mut voice_on = state.lock().unwrap_or_else(|e| e.into_inner());
    let has_words = text.is_some_and(|s| !s.trim().is_empty());
    if has_words && !*voice_on {
        // A cut cleared the island's speaking flag while `speak` kept its global claim active (so `Speaking(true)`
        // did not re-fire). Restore it before the sentence so the notch shows the spoken text.
        *voice_on = true;
        send(ui::UiUpdate::HeimdallSpeaking(true));
    }
    // Whose sentence it is goes with it: only the persona's own lines wear his disc and name.
    if text.is_some() { send(ui::UiUpdate::SpokenByPersona(persona_line)); }
    send(ui::UiUpdate::SpokenText(text.map(str::to_owned)));
}
fn emit_cut_speech(state: &Mutex<bool>, mut send: impl FnMut(ui::UiUpdate)) {
    let mut voice_on = state.lock().unwrap_or_else(|e| e.into_inner());
    *voice_on = false;
    send(ui::UiUpdate::HeimdallSpeechCut);
}
/// Heimdall's audio is being cut by an interrupt: the island ends the speaking look at once. Call before the cut, so
/// the speaking flag's fall (which follows it) finds the look already over.
pub(super) fn cut_speech() {
    if let Some(u) = SPEECH_CUT_UI.read().unwrap().as_ref() {
        emit_cut_speech(&UI_VOICE_ON, |update| u.send(update));
    }
}
/// What the Speed slider plays when released.
pub const VOICE_SAMPLE: &str = "This is how fast I will speak from now on.";
/// How long a line waits for a loading Jarvis before the lighter voice speaks it. A warm load measured 5.1 s
/// (18 Oct, sidecar spawn to ready: weights 2.7 s, voice 0.9 s, warm-up 0.7 s); a cold disk adds the 27 GB read.
pub(super) const JARVIS_LOAD_WAIT: std::time::Duration = std::time::Duration::from_secs(15);
/// How long a Jarvis line waits for the residency tick to claim him (the tick runs every 2 s).
pub(super) const JARVIS_CLAIM_WAIT: std::time::Duration = std::time::Duration::from_millis(2500);
impl speak::Synthesizer for LazySynth {
    /// Both voices are stretched to Toby's speed after synthesis: playback's pre-buffer sizes itself by it.
    fn pace(&self) -> f32 { self.rate() }
    /// Night 1127 review: Arsenal's red only while Drama 3 says the reply, not for the lighter voice, external speech or Loki's.
    fn gpu_heavy(&self) -> bool { self.gpu_heavy_with(&speak::engine::GlobalTransport) }
    fn synthesize(&mut self, t: &str, l: &str, c: &dyn Fn() -> bool) -> Result<speak::Audio> {
        self.synthesize_with_transport(&speak::engine::GlobalTransport, t, l, c)
    }
    fn stream_packets(&mut self, t:&str, l:&str, c:&dyn Fn()->bool, emit:&mut dyn FnMut(speak::SpeechPacket)->Result<()>) -> Result<speak::Audio> {
        self.stream_packets_with_transport(&speak::engine::GlobalTransport, t, l, c, emit)
    }
}
impl LazySynth {
    pub(super) fn gpu_heavy_with<T: speak::engine::SpeechTransport>(&self, transport: &T) -> bool {
        !transport.active() && self.drama3.as_ref().is_some_and(|d| d.ready()) && self.route() == crate::speech_voice::Route::Jarvis
    }
    pub(super) fn synthesize_with_transport<T: speak::engine::SpeechTransport>(
        &mut self,
        transport: &T,
        t: &str,
        l: &str,
        c: &dyn Fn() -> bool,
    ) -> Result<speak::Audio> {
        if c() {
            anyhow::bail!("speech interrupted");
        }
        // A line of Loki's (`speech_voice::with_route`): his stock voice, never Jarvis.
        if let Some((route, rest)) = crate::speech_voice::take_route(t) {
            let plain = speak::drama3::normalize(rest);
            let voices = self.voices.clone().context("no voice choice")?;
            return match voices.speak_sentence(&route, &plain, &plain, self.rate(), c, &mut |_| Ok(())) {
                Err(e) if !c() => match loki_fallback(&route) {
                    Some(stock) => voices.speak_sentence(&stock, &plain, &plain, self.rate(), c, &mut |_| Ok(())),
                    None => Err(e),
                },
                said => said,
            };
        }
        if self.voices.is_some() && transport.active() && !speak::engine::in_fallback() {
            let settings = speak::engine::VoiceSettings::with_rate(self.rate());
            return speak::engine::synthesize_or_fallback_with(
                transport,
                t,
                l,
                &settings,
                speak::engine::DEFAULT_TIMEOUT,
                c,
                |text, lang, cancel| self.synthesize_legacy(text, lang, cancel),
            );
        }
        match self.route() {
            r @ (crate::speech_voice::Route::Mini
            | crate::speech_voice::Route::PokkaMini(_)
            | crate::speech_voice::Route::PokkaFull(_)) => {
                return self.streamed_line(&r, t, l, c, &mut |_| Ok(()), false);
            }
            _ => {}
        }
        self.synthesize_legacy(t, l, c)
    }
    fn synthesize_legacy(&mut self, t: &str, l: &str, c: &dyn Fn() -> bool) -> Result<speak::Audio> {
        let started=heimdall_archive::wall_ns();
        let plain=speak::drama3::normalize(t);let t=plain.as_str();
        anyhow::ensure!(!t.is_empty(),"no spoken text");
        if let Some(drama3) = self.drama3.as_ref().filter(|_| self.route() == crate::speech_voice::Route::Jarvis) {
            if drama3.ready() {
                match drama3.render(t, c) {
                    Ok(mut audio) => {
                        self.record_drama3(t, l, &audio,started);
                        audio.samples = speak::stretch::stretch(&audio.samples, self.rate());
                        return Ok(audio);
                    },
                    Err(_) if c() => anyhow::bail!("speech interrupted"),
                    // The lighter voice says it now; one `voice: fallback` line says why (the log sink adds the time).
                    Err(e) => {
                        let error = format!("{e:#}").split_whitespace().collect::<Vec<_>>().join(" ");
                        eprintln!("voice: fallback cause={} from=jarvis to=lighter error=\"{}\" · Jarvis could not say \"{}\", the lighter voice said it",
                            speak::drama3::fallback_cause(&error), error.chars().take(240).collect::<String>(), t.chars().take(160).collect::<String>());
                    }
                }
            }
        }
        self.phonon_lighter(t, c).inspect_err(|error| {
            speech_evidence(&self.session).send("tts_error", json!({"text":t,"language":l,"error":format!("{error:#}")}));
        })
    }
    pub(super) fn stream_packets_with_transport<T: speak::engine::SpeechTransport>(
        &mut self,
        transport: &T,
        t: &str,
        l: &str,
        c: &dyn Fn() -> bool,
        emit: &mut dyn FnMut(speak::SpeechPacket) -> Result<()>,
    ) -> Result<speak::Audio> {
        // A line of Loki's (`speech_voice::with_route`): his stock voice says all of it, never Jarvis.
        if let Some((route, rest)) = crate::speech_voice::take_route(t) {
            let written = speak::drama3::strip_tags(rest);
            return self.streamed_line(&route, &written, l, c, emit, true);
        }
        // `written` keeps the punctuation for the island's text; each voice says the plain form. Jarvis alone is
        // handed `source`, the line with Drama 3's delivery tags (`speak_line`; Toby, 21 Nov 20:05): the island, the
        // phone's parts and every other voice get it without them.
        let source=t;
        let written=speak::drama3::strip_tags(t);
        let plain=speak::drama3::normalize(t);let t=plain.as_str();
        anyhow::ensure!(!t.is_empty(),"no spoken text");
        // External speech engine short-circuit: never waits on Drama 3 load/claim, never falls back on cancel or
        // after audio begins, and never makes an unrequested remote failover on pre-audio fallback.
        if self.voices.is_some() && transport.active() && !speak::engine::in_fallback() {
            if let Some(sample) = &self.sample {
                sample.show(None);
            }
            let settings = speak::engine::VoiceSettings::with_rate(self.rate());
            return speak::engine::stream_line_or_fallback_with(
                transport,
                &written,
                l,
                &settings,
                speak::engine::DEFAULT_TIMEOUT,
                c,
                emit,
                |sentence, _plain, cancel, emit| self.stream_packets_legacy(sentence, l, cancel, emit, true),
            );
        }
        self.stream_packets_legacy(source, l, c, emit, false)
    }
    fn stream_packets_legacy(
        &mut self,
        source: &str,
        l: &str,
        c: &dyn Fn() -> bool,
        emit: &mut dyn FnMut(speak::SpeechPacket) -> Result<()>,
        local_only_fallback: bool,
    ) -> Result<speak::Audio> {
        let written=speak::drama3::strip_tags(source);
        let plain=speak::drama3::normalize(source);let t=plain.as_str();
        anyhow::ensure!(!t.is_empty(),"no spoken text");
        // A persona's line (its voice span) goes to Drama 3 whatever voice is chosen while persona mode holds it.
        let base_route = if local_only_fallback {
            local_fallback_route(&self.route()).unwrap_or_else(|| crate::speech_voice::Route::Phonon(speak::phonon::DEFAULT_PRESET.into()))
        } else {
            self.route()
        };
        let route=if drama_route(&base_route, speak::drama3::without_voice_tags(source)!=source, crate::persona::live()) { crate::speech_voice::Route::Jarvis } else { base_route };
        match &route {
            crate::speech_voice::Route::Jarvis => {},
            streamed => { let streamed=streamed.clone(); return self.streamed_line(&streamed,&written,l,c,emit,false); },
        }
        if let Some(sample)=self.sample.clone() {
            let mine=sample.generation.load(Ordering::Acquire);
            let result=self.sample_packets(&sample,&written,t,l,c,emit);
            // A newer sample (it replaced this one) keeps its own, longer hold while Jarvis may still be loading.
            if sample.generation.load(Ordering::Acquire)==mine { sample.release(); }
            return result;
        }
        if let Some(drama3) = self.drama3.clone() {
            // Right after Heimdall or Speaking turns on, or after an interruption he was slow to leave, Jarvis may
            // be reloading: wait for him rather than switch voices (bounded; a failed load returns at once).
            // Only the residency tick claims him (a speech thread never overrides Speaking off, review 24 Oct). A line
            // that comes before its first tick (it runs every 2 s, Listening on or off) waits for that claim briefly
            // rather than go to the lighter voice unannounced (bug note 2026-10-30T18-42-08).
            if !drama3.wanted() && self.voices.is_some() {
                let until = std::time::Instant::now() + JARVIS_CLAIM_WAIT;
                while !drama3.wanted() && !c() && std::time::Instant::now() < until {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
            drama3.resume();
            if !drama3.ready() && drama3.loading() {
                drama3.wait_ready(JARVIS_LOAD_WAIT, c);
            }
            // Jarvis says the line; a sentence he cannot say goes to the lighter voice alone and he goes on, and every
            // switch reaches the island (`speak_line`). The lighter voice never tries Jarvis again through synthesize().
            let slot=self.drama3.take();
            let result=speak::drama3::speak_line(&drama3,&mut LineVoices{started:heimdall_archive::wall_ns(),synth:self,language:l},source,c,emit);
            self.drama3=slot;
            return result;
        }
        // No Jarvis in this build (tests).
        self.lighter_line(&written,l,c,emit)
    }
}
impl Tools {
    /// The synthesizer replies are said with: Speaking ▸ the voice, Jarvis waiting for his load and giving a sentence
    /// he cannot say to the lighter voice, at Toby's speed. The Mac's speech queue and the phone's speech
    /// (`render_for_phone_parts`) both use it, so the phone hears exactly the voice, and the fallback, the Mac would use now.
    pub(crate) fn reply_synth(&self) -> Result<LazySynth> {
        Ok(LazySynth {
            drama3: Some(self.drama3.clone()),
            session: self.archive_session.lock().unwrap().clone().context("speech archive session missing")?,
            record: Some((self.voice_bank.clone(), voicebank::Origin::Agent)),
            speed: self.voice_speed.clone(),
            sample: None,
            voices: Some(self.speech_voices.clone()),
        })
    }
    /// The title of the voice saying replies now: the active external speech engine if selected, else the chosen
    /// legacy/builtin voice (or the lighter voice while the Mac is on its fallback for Jarvis).
    pub(crate) fn voice_now(&self) -> String {
        let external = self.speech_voices.engine_active().then(|| self.speech_voices.active_engine_title()).flatten();
        voice_now_for(external, || {
            use crate::speech_voice::Route;
            let route = self.speech_voices.route();
            if route == Route::Jarvis && !crate::edition::PUBLIC {
                if let Some(Lighter::Phonon) = lighter_now(self.drama3.ready(), self.drama3.memory_held().is_some(), self.drama3.wanted(), self.drama3.loading()) {
                    return format!("Phonon S · {}", self.speech_voices.choice().phonon_preset);
                }
            }
            crate::remote_settings::route_title(&route, &self.speech_voices.ui_state())
        })
    }
}
/// Safe fallback route when a local external speech engine fails before audio: keeps fallback local and never
/// triggers an unrequested remote API call (`ElevenLabs` / `Own`).
pub(crate) fn local_fallback_route(route: &crate::speech_voice::Route) -> Option<crate::speech_voice::Route> {
    use crate::speech_voice::Route;
    match route {
        Route::Mini | Route::Jarvis | Route::Phonon(_) | Route::PokkaMini(_) | Route::PokkaFull(_) => Some(route.clone()),
        Route::ElevenLabs(_) | Route::Own(_) | Route::None => None,
    }
}
/// Effective `voice_now` label: active external speech engine title when running, else legacy/builtin label.
pub(crate) fn voice_now_for(active_external: Option<String>, legacy: impl FnOnce() -> String) -> String {
    active_external.unwrap_or_else(legacy)
}
/// Where a sentence of Loki's goes when his chosen voice cannot say it: his stock voice (`loki::app::LOKI_VOICE`, a
/// Phonon S preset), unless that is the voice that failed. Never the lighter voice, never Jarvis (Heimdall's).
pub(crate) fn loki_fallback(route: &crate::speech_voice::Route) -> Option<crate::speech_voice::Route> {
    #[cfg(feature = "public")]
    { let _ = route; None }
    #[cfg(not(feature = "public"))]
    {
        let stock = crate::speech_voice::Route::Phonon(crate::loki::app::LOKI_VOICE.into());
        (*route != stock).then_some(stock)
    }
}
// ---- night1126 persona-voice ----
/// Whether a line goes to Drama 3: Jarvis is the chosen voice, or it is a persona's line (`has_voice` its voice span)
/// while persona mode is live, which keeps Drama 3 resident (`pipeline::sources::persona_drama_wanted`).
pub(crate) fn drama_route(route: &crate::speech_voice::Route, has_voice: bool, persona_live: bool) -> bool {
    *route == crate::speech_voice::Route::Jarvis || (has_voice && persona_live && !crate::edition::PUBLIC)
}
/// The lighter voice Jarvis's lines go to now.
#[derive(Debug, PartialEq)]
pub(crate) enum Lighter { Phonon }
/// Whether the Mac is on its fallback for Jarvis: held out for memory (Phonon S says the lines), or neither loaded,
/// wanted nor loading (Phonon S). A normal load (wanted or loading, at most `JARVIS_LOAD_WAIT`) is not a fallback:
/// the line waits for him (review 8 Nov).
pub(crate) fn lighter_now(ready: bool, memory_held: bool, wanted: bool, loading: bool) -> Option<Lighter> {
    if memory_held { return Some(Lighter::Phonon); }
    if ready || wanted || loading { return None; }
    Some(Lighter::Phonon)
}
impl LazySynth {
    /// The lighter voice: the chosen Phonon S preset says the whole text, stretched to Toby's speed.
    fn phonon_lighter(&self, t: &str, c: &dyn Fn() -> bool) -> Result<speak::Audio> {
        let voices = self.voices.clone().context("no voice choice")?;
        let preset = match voices.route() { crate::speech_voice::Route::Phonon(p) => p, _ => voices.choice().phonon_preset };
        voices.speak_sentence(&crate::speech_voice::Route::Phonon(preset), t, t, self.rate(), c, &mut |_| Ok(()))
    }
    /// Which voice says the next utterance (Jarvis without a voice choice: tests).
    pub(super) fn route(&self) -> crate::speech_voice::Route {
        self.voices.as_ref().map_or(crate::speech_voice::Route::Jarvis, |v| v.route())
    }
    /// A line through Phonon S or ElevenLabs, sentence by sentence at Toby's speed. A sentence the voice cannot say
    /// (model missing, network down, key refused) is said by the lighter voice instead, with one log line; one it
    /// stops partway through is left there and the line goes on. `lokis`: a line of Loki's, whose failed sentence goes
    /// to his stock voice (`loki_fallback`), never the lighter voice (Jarvis, Heimdall's); when that fails too the line
    /// fails, and its words reach the island as any unsaid line's do.
    pub(super) fn streamed_line(&mut self, route:&crate::speech_voice::Route, written:&str, l:&str, c:&dyn Fn()->bool,
        emit:&mut dyn FnMut(speak::SpeechPacket)->Result<()>, lokis:bool) -> Result<speak::Audio> {
        let voices=self.voices.clone().context("no voice choice")?;
        let label=match route {
            crate::speech_voice::Route::Mini=>"Jarvis Mini",
            crate::speech_voice::Route::PokkaMini(_)=>"Pokka Mini",
            crate::speech_voice::Route::PokkaFull(_)=>"Pokka Full",
            crate::speech_voice::Route::ElevenLabs(_)=>"ElevenLabs",
            crate::speech_voice::Route::Own(_)=>"Own Engine",
            _=>"Phonon S"
        };
        // The lighter voice never tries Jarvis meanwhile.
        let drama3=self.drama3.take();
        let result=(|| -> Result<speak::Audio> {
            let mut all=speak::Audio{samples:vec![],sample_rate:speak::voice::PLAYBACK_RATE,first_audio_ms:0.,synthesis_ms:0.};
            for sentence in speak::drama3::display_sentences(written) {
                anyhow::ensure!(!c(),"speech interrupted");
                let plain=if matches!(route, crate::speech_voice::Route::Mini) {
                    speak::drama3::normalize_mini(&sentence)
                } else { speak::drama3::normalize(&sentence) };
                if plain.is_empty() {continue;}
                let mut heard=false;
                let mut forward=|packet| {
                    if matches!(packet,speak::SpeechPacket::Audio(_)) {heard=true;}
                    emit(packet)
                };
                let said=if matches!(route, crate::speech_voice::Route::Mini) && !lokis && self.record.is_some() {
                    let started=heimdall_archive::wall_ns();
                    let mut source=MiniSource(speak::mini::RecordingMini(speak::mini::Mini(voices.mini_models()?), Vec::new()), Vec::new());
                    let result=speak::voice::stream_sentence(&mut source,&sentence,&plain,self.rate(),c,&mut forward);
                    if let (Ok(_), Some((bank,origin)))=(&result,&self.record) {
                        bank.record(voicebank::ClipMeta {
                            origin:*origin, line_id:None, text:plain.clone(), language:l.into(),
                            voice:"Jarvis Mini".into(), generator:"Mini Jarvis Engine".into(),
                            settings:serde_json::json!({"written":sentence,"numeric":plain.bytes().any(|b| b.is_ascii_digit()),
                                "worker_prompts":source.0.1, "source":"native-f32","seed":4211,"dac":"causal-step-v1"}),
                        },speak::Audio{samples:source.1,sample_rate:44100,first_audio_ms:0.,synthesis_ms:0.},started);
                    }
                    result
                } else { voices.speak_sentence(route,&sentence,&plain,self.rate(),c,&mut forward) };
                let audio=match said {
                    Ok(audio)=>audio,
                    Err(_) if c()=>anyhow::bail!("speech interrupted"),
                    Err(e) if heard && matches!(route, crate::speech_voice::Route::Mini)=>return Err(e.context("Mini stopped mid-sentence")),
                    Err(e) if heard=>{eprintln!("voice: {label} stopped partway through \"{}\": {e:#}",sentence.chars().take(160).collect::<String>());continue;},
                    Err(e) if lokis=>{
                        let stock=loki_fallback(route).with_context(|| format!("Loki's voice could not say it: {e:#}"))?;
                        eprintln!("voice: Loki's voice could not say \"{}\", his stock voice said it: {}",sentence.chars().take(160).collect::<String>(),
                            format!("{e:#}").split_whitespace().collect::<Vec<_>>().join(" "));
                        voices.speak_sentence(&stock,&sentence,&plain,self.rate(),c,emit).context("Loki's stock voice could not say it")?
                    },
                    Err(e)=>{
                        eprintln!("voice: {label} could not say \"{}\", the lighter voice said it: {}",sentence.chars().take(160).collect::<String>(),
                            format!("{e:#}").split_whitespace().collect::<Vec<_>>().join(" "));
                        let audio=self.synthesize_legacy(&sentence,l,c)?;
                        if c() {break;}
                        emit(speak::SpeechPacket::Sentence(sentence))?;
                        emit(speak::SpeechPacket::Audio(audio.clone()))?;
                        audio
                    },
                };
                if all.samples.is_empty() {all.first_audio_ms=audio.first_audio_ms;}
                all.samples.extend_from_slice(&audio.samples);all.synthesis_ms+=audio.synthesis_ms;
            }
            Ok(all)
        })();
        self.drama3=drama3;
        result
    }
    /// The lighter voice (Phonon S) says the line: one sentence at a time, so each reaches the island as it starts
    /// playing.
    pub(super) fn lighter_line(&mut self, written:&str, l:&str, c:&dyn Fn()->bool,
        emit:&mut dyn FnMut(speak::SpeechPacket)->Result<()>) -> Result<speak::Audio> {
        let written=written.to_string();
        let drama3=self.drama3.take();
        let result=(|| -> Result<speak::Audio> {
            let mut all=speak::Audio{samples:vec![],sample_rate:44100,first_audio_ms:0.,synthesis_ms:0.};
            for sentence in speak::drama3::display_sentences(&written) {
                anyhow::ensure!(!c(),"speech interrupted");
                let audio=speak::Synthesizer::synthesize(self,&sentence,l,c)?;
                if c() {break;}
                emit(speak::SpeechPacket::Sentence(sentence))?;
                emit(speak::SpeechPacket::Audio(audio.clone()))?;
                if all.samples.is_empty() {all.sample_rate=audio.sample_rate;all.first_audio_ms=audio.first_audio_ms;}
                all.samples.extend_from_slice(&audio.samples);all.synthesis_ms+=audio.synthesis_ms;
            }
            Ok(all)
        })();
        self.drama3=drama3;
        result
    }
}
/// A line's two voices for `speak_line`: Jarvis stretched to Toby's speed, the lighter voice through `synthesize`
/// (Jarvis taken out of the synthesizer meanwhile, so it is never asked twice).
struct LineVoices<'a> { started:u64, synth: &'a mut LazySynth, language: &'a str }
impl speak::drama3::Voices for LineVoices<'_> {
    fn jarvis(&mut self, service:&speak::drama3::Service, written:&str, resumed:bool, c:&dyn Fn()->bool, emit:&mut dyn FnMut(speak::SpeechPacket)->Result<()>)
        -> (Result<speak::Audio>, bool) {
        self.started=heimdall_archive::wall_ns();
        self.synth.jarvis_packets(service,written,resumed,c,emit)
    }
    fn lighter(&mut self, sentence:&str, c:&dyn Fn()->bool) -> Result<speak::Audio> {
        self.synth.synthesize_legacy(sentence, self.language, c)
    }
    fn jarvis_said(&mut self, text:&str, audio:&speak::Audio) {
        self.synth.record_drama3(text,self.language,audio,self.started);
    }
}
impl LazySynth {
    pub(super) fn rate(&self) -> f32 {
        self.speed.load(Ordering::Acquire) as f32 / 100.
    }
    /// Jarvis says `written`, his verified PCM time-stretched to Toby's speed on its way to playback (WSOLA, pitch
    /// kept; Jarvis has no rate control of his own); a cut first sentence restarts the stretcher with it. Also
    /// whether playback refused a packet. `resumed`: the rest of a line after other sentences (`stream_resumed`).
    pub(super) fn jarvis_packets(&self, drama3:&speak::drama3::Service, written:&str, resumed:bool, c:&dyn Fn()->bool, emit:&mut dyn FnMut(speak::SpeechPacket)->Result<()>)
        -> (Result<speak::Audio>, bool) {
        let rate=self.rate();
        let mut stretcher=speak::stretch::Wsola::new(rate);
        let mut output_failed=false;
        let mut stretched=|packet| {
            let packet=match packet {
                speak::SpeechPacket::Audio(mut audio)=>{
                    audio.samples=stretcher.push(&audio.samples);
                    if audio.samples.is_empty() {return Ok(());}
                    speak::SpeechPacket::Audio(audio)
                },
                speak::SpeechPacket::RestartFirst=>{stretcher=speak::stretch::Wsola::new(rate);speak::SpeechPacket::RestartFirst},
                sentence@speak::SpeechPacket::Sentence(_)=>sentence,
            };
            let result=emit(packet);output_failed |= result.is_err();result
        };
        let result=if resumed {drama3.stream_resumed(written,c,&mut stretched)} else {drama3.stream(written,c,&mut stretched)};
        // The stretcher's last few milliseconds, before completion or before another voice.
        let tail=stretcher.finish();
        if !tail.is_empty() && !output_failed && !c() {
            let flushed=emit(speak::SpeechPacket::Audio(speak::Audio{samples:tail,sample_rate:44100,first_audio_ms:0.,synthesis_ms:0.}));
            if let Err(error)=flushed {return (Err(error),true);}
        }
        (result,output_failed)
    }
    /// The Speed slider's sample, in Jarvis only: a resident Jarvis speaks at once; a loading one is waited for while
    /// the slider row says "Loading Jarvis…"; if he cannot load (memory, a failed start) the row says so and nothing
    /// plays. A Jarvis failure mid-sample ends it; no other voice finishes it.
    pub(super) fn sample_packets(&mut self, sample:&SampleVoice, written:&str, t:&str, l:&str, c:&dyn Fn()->bool, emit:&mut dyn FnMut(speak::SpeechPacket)->Result<()>) -> Result<speak::Audio> {
        let drama3=self.drama3.clone().context("Jarvis unavailable")?;
        if !drama3.ready() {
            sample.show(Some("Loading Jarvis…"));
            drama3.wait_ready(SAMPLE_LOAD_WAIT, c);
        }
        if !drama3.ready() {
            if c() { sample.show(None); anyhow::bail!("speech interrupted"); }
            // A short note on the row, cleared unless a newer sample has taken the row since.
            sample.show(Some("Jarvis unavailable"));
            let (generation,mine,later)=(sample.generation.clone(),sample.generation.load(Ordering::Acquire),sample.clone());
            let _=std::thread::Builder::new().name("voice-sample-note".into()).spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(4));
                if generation.load(Ordering::Acquire)==mine { later.show(None); }
            });
            anyhow::bail!("Jarvis unavailable for the voice sample: {}", drama3.status().unwrap_or_else(|| "not loaded".into()));
        }
        sample.show(None);
        let started=heimdall_archive::wall_ns();
        let (result,_)=self.jarvis_packets(&drama3,written,false,c,emit);
        let audio=result?;
        self.record_drama3(t,l,&audio,started);
        Ok(audio)
    }
    pub(super) fn record_drama3(&self,t:&str,l:&str,audio:&speak::Audio,started:u64) {
        if let Some((bank,origin))=&self.record {
            bank.record(voicebank::ClipMeta {origin:*origin,line_id:None,text:t.into(),language:l.into(),
                voice:speak::drama3::VOICE.into(),generator:speak::drama3::GENERATOR.into(),settings:speak::drama3::settings()},audio.clone(),started);
        }
    }
}
// Keep the generator's exact samples before playback rate conversion. Bank::record
// enforces private-mode and forgotten-range exclusions and writes off the audio thread.
struct MiniSource<V>(V, Vec<f32>);
impl<V: speak::voice::StreamingVoice> speak::voice::StreamingVoice for MiniSource<V> {
    fn stream_sentence(&mut self, text:&str, cancel:&dyn Fn()->bool,
        emit:&mut dyn FnMut(&[f32],u32)->Result<()>) -> Result<()> {
        let samples=&mut self.1;
        self.0.stream_sentence(text,cancel,&mut |chunk,hz| {
            anyhow::ensure!(hz==44100,"unexpected Mini source rate");
            samples.extend_from_slice(chunk);
            emit(chunk,hz)
        })
    }
}

#[test]
fn mini_source_keeps_native_bits_before_playback() -> Result<()> {
    use speak::voice::StreamingVoice;
    struct Fixture;
    impl StreamingVoice for Fixture {
        fn stream_sentence(&mut self,_:&str,_:&dyn Fn()->bool,emit:&mut dyn FnMut(&[f32],u32)->Result<()>) -> Result<()> {
            emit(&[-0.0, f32::from_bits(1)],44100)?;
            emit(&[0.12345679],44100)
        }
    }
    let mut source=MiniSource(Fixture,Vec::new());
    source.stream_sentence("6.5",&||false,&mut |_,_|Ok(()))?;
    assert_eq!(source.1.iter().map(|x|x.to_bits()).collect::<Vec<_>>(),[(-0.0f32).to_bits(),1,0.12345679f32.to_bits()]);
    Ok(())
}
// A queue belongs to the original intent generation, including MCP lifetime.
// Off/On never revives held synthesis, queued jobs or playback in that queue.
pub(super) struct GatedSynth<S> { pub(super) inner: S, pub(super) permit: agent::delivery::DeliveryPermit }
impl<S: speak::Synthesizer> speak::Synthesizer for GatedSynth<S> {
    fn pace(&self) -> f32 { self.inner.pace() }
    fn gpu_heavy(&self) -> bool { self.inner.gpu_heavy() }
    fn synthesize(&mut self, text: &str, lang: &str, cancel: &dyn Fn() -> bool) -> Result<speak::Audio> {
        self.permit.check()?;
        let permit = &self.permit;
        let audio = self.inner.synthesize(text, lang, &|| cancel() || permit.check().is_err())?;
        self.permit.check()?;
        Ok(audio)
    }
    fn stream(&mut self,t:&str,l:&str,c:&dyn Fn()->bool,emit:&mut dyn FnMut(&speak::Audio)->Result<()>) -> Result<speak::Audio> {
        self.permit.check()?;
        let permit=&self.permit;
        let audio=self.inner.stream(t,l,&||c() || permit.check().is_err(),emit)?;
        permit.check()?;
        Ok(audio)
    }
    fn stream_packets(&mut self,t:&str,l:&str,c:&dyn Fn()->bool,emit:&mut dyn FnMut(speak::SpeechPacket)->Result<()>)->Result<speak::Audio> {
        self.permit.check()?;let permit=&self.permit;
        let audio=self.inner.stream_packets(t,l,&||c() || !permit.is_current(),emit)?;
        permit.check()?;Ok(audio)
    }

}
pub(super) struct GatedOutput<O> { pub(super) inner: O, pub(super) permit: agent::delivery::DeliveryPermit }
impl<O: speak::AudioOutput> speak::AudioOutput for GatedOutput<O> {
    fn output(&mut self, audio: &speak::Audio, cancel: &dyn Fn() -> bool) -> Result<()> {
        self.permit.check()?;
        let permit = &self.permit;
        self.inner.output(audio, &|| cancel() || permit.check().is_err())?;
        self.permit.check()
    }
    fn output_stream(&mut self,chunks:speak::PlaybackStream,c:&dyn Fn()->bool,signal:speak::Cancellation)->Result<()> {
        self.permit.check()?;let permit=self.permit.clone();
        let signal=signal.or(move||!permit.is_current());
        let permit=&self.permit;
        self.inner.output_stream(chunks,&||c() || !permit.is_current(),signal)?;
        permit.check()
    }
}
pub(super) struct Speech {
    pub(super) queue: speak::SpeechQueue,
    pub(super) permit: agent::delivery::DeliveryPermit,
}
impl Speech {
    pub(super) fn new(synth: impl speak::Synthesizer, output: impl speak::AudioOutput, permit: agent::delivery::DeliveryPermit) -> Self {
        Self { queue: speak::SpeechQueue::new(
            GatedSynth { inner: synth, permit: permit.clone() },
            GatedOutput { inner: output, permit: permit.clone() }), permit }
    }
}
impl std::ops::Deref for Speech {
    type Target = speak::SpeechQueue;
    fn deref(&self) -> &Self::Target { &self.queue }
}

/// Lighter-voice evidence waiting for the archive, at most; past it a record is dropped and counted. Its tensors wait
/// as 4-byte floats, not JSON numbers (a sentence's vocoder output is a few hundred thousand of them).
const SPEECH_EVIDENCE_QUEUE: usize = 64;
/// The lighter voice's evidence (each model run's outputs and tensors, its errors), written by its own thread. Speech
/// never waits for the archive: on 31 Oct each sentence's tensors were committed on the voice's thread with the
/// archive's 60 s lock wait, so a held lock was 118 s without audio and "lighter voice failed: database is locked".
#[derive(Clone)]
pub(crate) struct SpeechEvidence {
    tx: crossbeam_channel::Sender<(String, u64, u64, serde_json::Value, Vec<Vec<f32>>)>,
    dropped: Arc<AtomicU64>,
}
/// Moves every `tensor_values` array out of `value` into `out` as floats, leaving `tensor_slot` (its index) in place.
fn take_tensors(value: &mut serde_json::Value, out: &mut Vec<Vec<f32>>) {
    if let Some(serde_json::Value::Array(values)) = value.get_mut("tensor_values").map(serde_json::Value::take) {
        let floats: Option<Vec<f32>> = values.iter().map(|v| v.as_f64().map(|x| x as f32)).collect();
        let map = value.as_object_mut().unwrap();
        map.remove("tensor_values");
        match floats {
            Some(floats) => {
                map.insert("tensor_slot".into(), json!(out.len()));
                out.push(floats);
            }
            None => {
                map.insert("tensor_error".into(), json!("invalid tensor value"));
            }
        }
    }
    match value {
        serde_json::Value::Object(map) => map.values_mut().for_each(|c| take_tensors(c, out)),
        serde_json::Value::Array(items) => items.iter_mut().for_each(|c| take_tensors(c, out)),
        _ => {}
    }
}
/// The archive side of `take_tensors`: each slot becomes the vector references `Journal::reference_tensors` writes.
fn put_tensors(value: &mut serde_json::Value, tensors: &[Vec<f32>], journal: &heimdall_archive::Journal) -> Result<()> {
    if let Some(slot) = value.get("tensor_slot").and_then(serde_json::Value::as_u64) {
        let floats = tensors.get(slot as usize).context("tensor slot")?;
        let ids = floats.chunks(32768).map(|v| journal.vector(v)).collect::<Result<Vec<_>>>()?;
        let map = value.as_object_mut().unwrap();
        map.remove("tensor_slot");
        map.insert("vector_ids".into(), json!(ids));
        map.insert("elements".into(), json!(floats.len()));
    }
    match value {
        serde_json::Value::Object(map) => map.values_mut().try_for_each(|c| put_tensors(c, tensors, journal)),
        serde_json::Value::Array(items) => items.iter_mut().try_for_each(|c| put_tensors(c, tensors, journal)),
        _ => Ok(()),
    }
}
impl SpeechEvidence {
    fn start(session: PathBuf) -> Self {
        let (tx, rx) = crossbeam_channel::bounded::<(String, u64, u64, serde_json::Value, Vec<Vec<f32>>)>(SPEECH_EVIDENCE_QUEUE);
        let dropped = Arc::new(AtomicU64::new(0));
        let lost = dropped.clone();
        let spawned = std::thread::Builder::new().name("heimdall-speech-evidence".into()).spawn(move || {
            let mut journal: Option<heimdall_archive::Journal> = None;
            let mut reported: Option<std::time::Instant> = None;
            for (kind, host_ns, wall_ns, mut payload, tensors) in rx {
                let skipped = lost.swap(0, Ordering::AcqRel);
                if skipped > 0 {
                    payload["dropped_before"] = json!(skipped);
                }
                let written = (|| -> Result<()> {
                    if journal.is_none() {
                        journal = Some(heimdall_archive::Journal::open(&session)?);
                    }
                    let j = journal.as_ref().unwrap();
                    put_tensors(&mut payload, &tensors, j)?;
                    j.event_at(&kind, "heimdall:synthesis", &[], host_ns,wall_ns, payload)
                })();
                if let Err(e) = written {
                    if reported.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(60)) {
                        eprintln!("Speech evidence not archived ({kind}): {e:#}");
                        reported = Some(std::time::Instant::now());
                    }
                }
            }
        });
        if let Err(e) = spawned {
            eprintln!("Speech evidence writer did not start: {e:#}");
        }
        Self { tx, dropped }
    }
    /// Queues one record; never waits. A full queue (the archive's lock held for long) drops it and counts it.
    pub(crate) fn send(&self, kind: &str, mut payload: serde_json::Value) {
        if self.tx.is_full() {
            self.dropped.fetch_add(1, Ordering::AcqRel);
            return;
        }
        let mut tensors = vec![];
        take_tensors(&mut payload, &mut tensors);
        if self.tx.try_send((kind.to_owned(), capture::host_now_ns(), heimdall_archive::wall_ns(),payload, tensors)).is_err() {
            self.dropped.fetch_add(1, Ordering::AcqRel);
        }
    }
}
/// The speech evidence writer of `session`, started on first use.
pub(crate) fn speech_evidence(session: &std::path::Path) -> SpeechEvidence {
    static WRITERS: std::sync::OnceLock<Mutex<std::collections::HashMap<PathBuf, SpeechEvidence>>> = std::sync::OnceLock::new();
    let mut writers = WRITERS.get_or_init(Default::default).lock().unwrap();
    writers.entry(session.to_path_buf()).or_insert_with(|| SpeechEvidence::start(session.to_path_buf())).clone()
}

#[cfg(test)]
mod speech_evidence_tests {
    use super::*;
    /// The queued form keeps every float and writes the same references `Journal::reference_tensors` does.
    #[test]
    fn tensors_wait_as_floats_and_land_as_the_same_vector_references() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let journal = heimdall_archive::Journal::open(&temp.path().join("archive").join("session-speech"))?;
        let original = json!({"model":"supertonic","output":{"tensor_values":[0.5,-0.25,1.0],"shape":[3]},"steps":[{"tensor_values":[2.0]}]});
        let mut expected = original.clone();
        journal.reference_tensors(&mut expected)?;
        let mut queued = original.clone();
        let mut tensors = vec![];
        take_tensors(&mut queued, &mut tensors);
        assert_eq!(tensors, vec![vec![0.5, -0.25, 1.0], vec![2.0]]);
        assert!(!queued.to_string().contains("tensor_values"));
        put_tensors(&mut queued, &tensors, &journal)?;
        assert_eq!(queued, expected);
        let id = queued["output"]["vector_ids"][0].as_str().unwrap();
        assert_eq!(journal.vector_values(id)?, vec![0.5_f32, -0.25, 1.0]);
        Ok(())
    }
}

#[cfg(test)]
mod engine_speech_hooks_tests {
    use super::*;
    use base64::Engine as _;

    struct StubTransport {
        active: std::sync::atomic::AtomicBool,
        chunks: Mutex<Vec<serde_json::Value>>,
        final_frame: Mutex<Result<serde_json::Value, String>>,
        invalidations: Mutex<Vec<String>>,
    }

    impl StubTransport {
        fn active_with(chunks: Vec<serde_json::Value>, final_frame: Result<serde_json::Value, String>) -> Self {
            Self {
                active: std::sync::atomic::AtomicBool::new(true),
                chunks: Mutex::new(chunks),
                final_frame: Mutex::new(final_frame),
                invalidations: Mutex::new(vec![]),
            }
        }
    }

    impl speak::engine::SpeechTransport for StubTransport {
        fn active(&self) -> bool {
            self.active.load(Ordering::Acquire)
        }
        fn builtin(&self) -> Option<(String, serde_json::Value)> {
            None
        }
        fn request(
            &self,
            _data: serde_json::Value,
            _timeout: std::time::Duration,
            cancelled: &dyn Fn() -> bool,
            chunk: &mut dyn FnMut(serde_json::Value) -> Result<()>,
        ) -> Result<serde_json::Value> {
            let items = self.chunks.lock().unwrap().clone();
            for item in items {
                anyhow::ensure!(!cancelled(), "cancelled");
                chunk(item)?;
            }
            anyhow::ensure!(!cancelled(), "cancelled");
            self.final_frame.lock().unwrap().clone().map_err(|e| anyhow::anyhow!(e))
        }
        fn invalidate(&self, reason: &str) {
            self.invalidations.lock().unwrap().push(reason.to_owned());
            self.active.store(false, Ordering::Release);
        }
    }

    fn s16_b64(sample: i16, count: usize) -> String {
        let bytes: Vec<u8> = std::iter::repeat(sample.to_le_bytes()).take(count).flatten().collect();
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    fn test_synth(dir: &Path, voices: Arc<crate::speech_voice::Voices>) -> LazySynth {
        LazySynth {
            drama3: Some(speak::drama3::Service::new(dir.join("no-drama3"))),
            session: dir.join("session"),
            record: None,
            speed: Arc::new(AtomicU16::new(100)),
            sample: None,
            voices: Some(voices),
        }
    }

    #[test]
    fn external_speech_bypasses_drama3_wait_and_clears_gpu_heavy() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let said = Arc::new(Mutex::new(vec![]));
        let loads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let voices = Arc::new(crate::speech_voice::tests::fake_voices(said.clone(), loads));
        let mut synth = test_synth(dir.path(), voices);

        let chunk = json!({"pcm_b64": s16_b64(8192, 2400), "sample_rate": 24_000});
        let transport = StubTransport::active_with(vec![chunk.clone(), chunk], Ok(json!({"sample_rate": 24_000})));
        assert!(!synth.gpu_heavy_with(&transport));

        let started = std::time::Instant::now();
        let mut packets = vec![];
        let audio = synth.stream_packets_with_transport(&transport, "Fast external reply.", "en", &|| false, &mut |p| {
            packets.push(p);
            Ok(())
        })?;
        assert!(started.elapsed() < JARVIS_CLAIM_WAIT, "must not wait on Drama 3 claim/load");
        assert!(matches!(&packets[0], speak::SpeechPacket::Sentence(s) if s == "Fast external reply."));
        assert!(!audio.samples.is_empty());
        assert!(said.lock().unwrap().is_empty());
        Ok(())
    }

    #[test]
    fn external_speech_fallback_before_and_after_audio_and_cancel_in_lazy_synth() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let said = Arc::new(Mutex::new(vec![]));
        let loads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let voices = Arc::new(crate::speech_voice::tests::fake_voices(said.clone(), loads));
        let mut choice = crate::speech_voice::VoiceChoice::default();
        choice.apply(&ui::speech_voice::SpeechVoiceAction::SetPreset("Edwin".into()));
        voices.set_choice(choice);
        let mut synth = test_synth(dir.path(), voices);

        // 1. Failure before audio falls back cleanly to local Phonon once (no duplicate audio).
        let bad_before = StubTransport::active_with(
            vec![json!({"pcm_b64": "%%%bad%%%", "sample_rate": 24_000})],
            Ok(json!({})),
        );
        let mut labels = vec![];
        let audio = synth.stream_packets_with_transport(&bad_before, "Fallback sentence.", "en", &|| false, &mut |p| {
            if let speak::SpeechPacket::Sentence(s) = p { labels.push(s); }
            Ok(())
        })?;
        assert_eq!(*said.lock().unwrap(), vec!["Edwin: Fallback sentence."]);
        assert_eq!(labels, vec!["Fallback sentence."]);
        assert_eq!(*bad_before.invalidations.lock().unwrap(), vec![speak::engine::INVALID_OUTPUT]);
        assert!(!audio.samples.is_empty());

        // 2. Failure after first audio chunk never duplicates sentence 1; sentence 2 falls back locally.
        said.lock().unwrap().clear();
        let bad_after = StubTransport::active_with(
            vec![
                json!({"pcm_b64": s16_b64(4096, 2400), "sample_rate": 24_000}),
                json!({"pcm_b64": "%%%bad%%%", "sample_rate": 24_000}),
            ],
            Ok(json!({})),
        );
        let mut labels2 = vec![];
        let _ = synth.stream_packets_with_transport(&bad_after, "First cut. Second fallback.", "en", &|| false, &mut |p| {
            if let speak::SpeechPacket::Sentence(s) = p { labels2.push(s); }
            Ok(())
        })?;
        assert_eq!(labels2, vec!["First cut.", "Second fallback."]);
        assert_eq!(*said.lock().unwrap(), vec!["Edwin: Second fallback."], "sentence 1 must not replay");

        // 3. Cancellation stops without fallback or invalidation.
        said.lock().unwrap().clear();
        let cancel_t = StubTransport::active_with(
            vec![json!({"pcm_b64": s16_b64(4096, 2400), "sample_rate": 24_000})],
            Ok(json!({"sample_rate": 24_000})),
        );
        assert!(synth.stream_packets_with_transport(&cancel_t, "Cancelled.", "en", &|| true, &mut |_| Ok(())).is_err());
        assert!(said.lock().unwrap().is_empty());
        assert!(cancel_t.invalidations.lock().unwrap().is_empty());
        Ok(())
    }

    #[test]
    fn external_fallback_avoids_unrequested_remote_failover_and_voice_now_prefers_external_title() {
        use crate::speech_voice::Route;
        assert_eq!(local_fallback_route(&Route::Jarvis), Some(Route::Jarvis));
        assert_eq!(local_fallback_route(&Route::Mini), Some(Route::Mini));
        assert_eq!(local_fallback_route(&Route::Phonon("Edwin".into())), Some(Route::Phonon("Edwin".into())));
        assert_eq!(local_fallback_route(&Route::ElevenLabs("v1".into())), None);
        assert_eq!(local_fallback_route(&Route::Own("af_heart".into())), None);
        assert_eq!(voice_now_for(Some("Example Tone Speech".into()), || "Drama 3".into()), "Example Tone Speech");
        assert_eq!(voice_now_for(None, || "Drama 3".into()), "Drama 3");
    }
}

#[cfg(test)]
mod speech_ui_tests {
    use super::*;

    /// Bug note 2026-12-17T14-25-56: when `cut_speech` clears the island's speaking flag while `speak`'s global
    /// claim stays held (so `Speaking(true)` never re-fires), the next live sentence must re-emit
    /// `HeimdallSpeaking(true)` before `SpokenText(Some)` so the notch appears with its words.
    #[test]
    fn spoken_text_after_cut_restores_heimdall_speaking_once() {
        let state = Mutex::new(true);
        let mut sent = Vec::new();
        // Normal speech while the flag is already on: no duplicate HeimdallSpeaking(true).
        emit_spoken_text_with(Some("First sentence."), false, &state, |u| sent.push(u));
        assert_eq!(sent, vec![
            ui::UiUpdate::SpokenByPersona(false),
            ui::UiUpdate::SpokenText(Some("First sentence.".into())),
        ]);
        sent.clear();
        // Cut clears the UI's speaking flag.
        emit_cut_speech(&state, |u| sent.push(u));
        assert_eq!(sent, vec![ui::UiUpdate::HeimdallSpeechCut]);
        assert!(!*state.lock().unwrap());
        sent.clear();
        // Whitespace-only or None does not revive the speaking look.
        emit_spoken_text_with(Some("   "), false, &state, |u| sent.push(u));
        emit_spoken_text_with(None, false, &state, |u| sent.push(u));
        assert_eq!(sent, vec![
            ui::UiUpdate::SpokenByPersona(false),
            ui::UiUpdate::SpokenText(Some("   ".into())),
            ui::UiUpdate::SpokenText(None),
        ]);
        assert!(!*state.lock().unwrap());
        sent.clear();
        // Next live sentence without a new Speaking(true) restores HeimdallSpeaking(true) first.
        emit_spoken_text_with(Some("Second sentence."), false, &state, |u| sent.push(u));
        assert_eq!(sent, vec![
            ui::UiUpdate::HeimdallSpeaking(true),
            ui::UiUpdate::SpokenByPersona(false),
            ui::UiUpdate::SpokenText(Some("Second sentence.".into())),
        ]);
        assert!(*state.lock().unwrap());
        sent.clear();
        // Subsequent sentence in the same reply does not duplicate HeimdallSpeaking(true).
        emit_spoken_text_with(Some("Third sentence."), true, &state, |u| sent.push(u));
        assert_eq!(sent, vec![
            ui::UiUpdate::SpokenByPersona(true),
            ui::UiUpdate::SpokenText(Some("Third sentence.".into())),
        ]);
    }
}
