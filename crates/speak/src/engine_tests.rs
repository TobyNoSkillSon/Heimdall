//! Deterministic no-model tests for the v1 speech engine adapter, external wrapper protocol,
//! streaming PCM validation, cancellation, fallback without duplicate audio, and first-party
//! `phonon`/`drama3` builtin profile configuration.

use super::*;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex, mpsc};

fn pcm_b64_const(sample: i16, count: usize) -> String {
    let bytes: Vec<u8> = std::iter::repeat(sample.to_le_bytes())
        .take(count)
        .flatten()
        .collect();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

#[derive(Clone)]
enum MockReply {
    Stream {
        chunks: Vec<Value>,
        final_frame: Result<Value, String>,
        per_chunk_delay: Duration,
    },
}

struct MockTransport {
    active: Arc<AtomicBool>,
    builtin: Arc<Mutex<Option<(String, Value)>>>,
    replies: Arc<Mutex<std::collections::VecDeque<MockReply>>>,
    seen_requests: Arc<Mutex<Vec<Value>>>,
    invalidations: Arc<Mutex<Vec<String>>>,
    deactivate_on_invalidate: bool,
}

impl MockTransport {
    fn active_with(replies: Vec<MockReply>) -> Self {
        Self {
            active: Arc::new(AtomicBool::new(true)),
            builtin: Arc::new(Mutex::new(None)),
            replies: Arc::new(Mutex::new(replies.into())),
            seen_requests: Arc::new(Mutex::new(vec![])),
            invalidations: Arc::new(Mutex::new(vec![])),
            deactivate_on_invalidate: true,
        }
    }

    fn inactive() -> Self {
        let m = Self::active_with(vec![]);
        m.active.store(false, Ordering::Release);
        m
    }

    fn with_builtin(provider: &str, defaults: Value) -> Self {
        let m = Self::inactive();
        *m.builtin.lock().unwrap() = Some((provider.to_owned(), defaults));
        m
    }
}

impl SpeechTransport for MockTransport {
    fn active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    fn builtin(&self) -> Option<(String, Value)> {
        self.builtin.lock().unwrap().clone()
    }

    fn request(
        &self,
        data: Value,
        _timeout: Duration,
        cancelled: &dyn Fn() -> bool,
        chunk: &mut dyn FnMut(Value) -> Result<()>,
    ) -> Result<Value> {
        self.seen_requests.lock().unwrap().push(data);
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(MockReply::Stream {
                chunks: vec![],
                final_frame: Err("no mock reply queued".into()),
                per_chunk_delay: Duration::ZERO,
            });
        match reply {
            MockReply::Stream {
                chunks,
                final_frame,
                per_chunk_delay,
            } => {
                for item in chunks {
                    if cancelled() {
                        bail!("cancelled");
                    }
                    if !per_chunk_delay.is_zero() {
                        std::thread::sleep(per_chunk_delay);
                    }
                    if cancelled() {
                        bail!("cancelled");
                    }
                    chunk(item)?;
                }
                if cancelled() {
                    bail!("cancelled");
                }
                final_frame.map_err(|e| anyhow!(e))
            }
        }
    }

    fn invalidate(&self, reason: &str) {
        self.invalidations.lock().unwrap().push(reason.to_owned());
        if self.deactivate_on_invalidate {
            self.active.store(false, Ordering::Release);
        }
    }
}

#[test]
fn streamed_pcm_resamples_stretches_and_announces_sentence_first() {
    let chunk = json!({
        "pcm_b64": pcm_b64_const(8192, 2400),
        "sample_rate": 24_000,
        "channels": 1,
        "encoding": "pcm_s16le"
    });
    let transport = MockTransport::active_with(vec![MockReply::Stream {
        chunks: vec![chunk.clone(), chunk.clone(), chunk],
        final_frame: Ok(json!({"sample_rate": 24_000})),
        per_chunk_delay: Duration::ZERO,
    }]);
    let mut packets = vec![];
    let audio = stream_sentence_with(
        &transport,
        "Hello there.",
        "Hello there.",
        "en",
        &VoiceSettings::with_rate(1.5),
        DEFAULT_TIMEOUT,
        &|| false,
        &mut |p| {
            packets.push(p);
            Ok(())
        },
    )
    .unwrap();
    assert!(matches!(&packets[0], SpeechPacket::Sentence(s) if s == "Hello there."));
    assert!(packets.iter().skip(1).all(|p| matches!(p, SpeechPacket::Audio(a) if a.sample_rate == PLAYBACK_RATE)));
    let seconds = audio.samples.len() as f64 / PLAYBACK_RATE as f64;
    assert!((seconds - 0.3 / 1.5).abs() < 0.03, "expected ~0.2s, got {seconds}");
    assert!(audio.samples.iter().all(|s| s.is_finite()));
    assert!(transport.invalidations.lock().unwrap().is_empty());
    let req = &transport.seen_requests.lock().unwrap()[0];
    assert_eq!(req["text"], "Hello there.");
    assert_eq!(req["language"], "en");
    assert!((req["voice"]["rate"].as_f64().unwrap() - 1.5).abs() < 1e-5);
}

#[test]
fn final_only_pcm_and_speed_applied_passthrough_work() {
    let transport = MockTransport::active_with(vec![MockReply::Stream {
        chunks: vec![],
        final_frame: Ok(json!({
            "pcm_b64": pcm_b64_const(4096, 3200),
            "sample_rate": 16_000,
            "speed_applied": true
        })),
        per_chunk_delay: Duration::ZERO,
    }]);
    let mut packets = vec![];
    let audio = stream_sentence_with(
        &transport,
        "Ready.",
        "Ready.",
        "en",
        &VoiceSettings::with_rate(1.6),
        DEFAULT_TIMEOUT,
        &|| false,
        &mut |p| {
            packets.push(p);
            Ok(())
        },
    )
    .unwrap();
    // 3200 samples at 16 kHz = 0.2 s; with speed_applied = true it must NOT be stretched again.
    let seconds = audio.samples.len() as f64 / PLAYBACK_RATE as f64;
    assert!((seconds - 0.2).abs() < 0.02, "expected ~0.2s without double stretch, got {seconds}");
    assert!(matches!(&packets[0], SpeechPacket::Sentence(s) if s == "Ready."));
    assert!(transport.invalidations.lock().unwrap().is_empty());
}

#[test]
fn cancellation_stops_without_fallback_or_invalidation() {
    // 1. Cancelled before request starts: transport is never called, fallback is never called.
    let transport = MockTransport::active_with(vec![]);
    let fallback_calls = Arc::new(AtomicUsize::new(0));
    let fb = fallback_calls.clone();
    let res = stream_line_or_fallback_with(
        &transport,
        "First sentence. Second sentence.",
        "en",
        &VoiceSettings::default(),
        DEFAULT_TIMEOUT,
        &|| true,
        &mut |_| Ok(()),
        move |_, _, _, _| {
            fb.fetch_add(1, Ordering::SeqCst);
            bail!("fallback must not run on cancel")
        },
    );
    assert!(res.is_err());
    assert_eq!(fallback_calls.load(Ordering::SeqCst), 0);
    assert!(transport.seen_requests.lock().unwrap().is_empty());
    assert!(transport.invalidations.lock().unwrap().is_empty());

    // 2. Cancelled mid-stream after first audio packet: stops immediately, no fallback, no invalidate.
    let chunk = json!({"pcm_b64": pcm_b64_const(4096, 2400), "sample_rate": 24_000});
    let transport = MockTransport::active_with(vec![MockReply::Stream {
        chunks: vec![chunk.clone(), chunk.clone(), chunk],
        final_frame: Ok(json!({"sample_rate": 24_000})),
        per_chunk_delay: Duration::ZERO,
    }]);
    let cancelled = AtomicBool::new(false);
    let fb2 = fallback_calls.clone();
    let mut audio_packets = 0usize;
    let res = stream_line_or_fallback_with(
        &transport,
        "One. Two.",
        "en",
        &VoiceSettings::default(),
        DEFAULT_TIMEOUT,
        &|| cancelled.load(Ordering::Acquire),
        &mut |p| {
            if matches!(p, SpeechPacket::Audio(_)) {
                audio_packets += 1;
                cancelled.store(true, Ordering::Release);
            }
            Ok(())
        },
        move |_, _, _, _| {
            fb2.fetch_add(1, Ordering::SeqCst);
            bail!("fallback must not run on cancel")
        },
    );
    assert!(res.is_err());
    assert_eq!(audio_packets, 1);
    assert_eq!(fallback_calls.load(Ordering::SeqCst), 0);
    assert!(transport.invalidations.lock().unwrap().is_empty());
}

#[test]
fn invalid_pcm_before_audio_invalidates_generically_and_falls_back() {
    let cases = vec![
        (json!("not-an-object"), INVALID_OUTPUT),
        (json!({"pcm_b64": "%%%bad%%%", "sample_rate": 24_000}), INVALID_OUTPUT),
        (json!({"pcm_b64": base64::engine::general_purpose::STANDARD.encode([1u8, 2, 3]), "sample_rate": 24_000}), INVALID_OUTPUT),
        (json!({"pcm_b64": pcm_b64_const(100, 100), "sample_rate": 100}), INVALID_SAMPLE_RATE),
        (json!({"pcm_b64": pcm_b64_const(100, 100)}), INVALID_SAMPLE_RATE),
        (json!({"pcm_b64": pcm_b64_const(100, 100), "sample_rate": 24_000, "channels": 2}), INVALID_OUTPUT),
        (json!({"pcm_b64": pcm_b64_const(100, 100), "sample_rate": 24_000, "encoding": "mp3"}), INVALID_OUTPUT),
    ];
    for (bad_chunk, expected_reason) in cases {
        let transport = MockTransport::active_with(vec![MockReply::Stream {
            chunks: vec![bad_chunk],
            final_frame: Ok(json!({})),
            per_chunk_delay: Duration::ZERO,
        }]);
        let mut packets = vec![];
        let mut fallback_used = false;
        let audio = stream_line_or_fallback_with(
            &transport,
            "Secret user sentence.",
            "en",
            &VoiceSettings::default(),
            DEFAULT_TIMEOUT,
            &|| false,
            &mut |p| {
                packets.push(p);
                Ok(())
            },
            |sentence, _plain, _cancel, emit| {
                fallback_used = true;
                let a = Audio {
                    samples: vec![0.75; 441],
                    sample_rate: PLAYBACK_RATE,
                    first_audio_ms: 0.0,
                    synthesis_ms: 1.0,
                };
                emit(SpeechPacket::Sentence(sentence.to_owned()))?;
                emit(SpeechPacket::Audio(a.clone()))?;
                Ok(a)
            },
        )
        .unwrap();
        assert!(fallback_used, "must fall back cleanly before audio");
        assert_eq!(audio.samples.len(), 441);
        let audio_count = packets.iter().filter(|p| matches!(p, SpeechPacket::Audio(_))).count();
        assert_eq!(audio_count, 1, "no duplicate audio");
        let reasons = transport.invalidations.lock().unwrap().clone();
        assert_eq!(reasons, vec![expected_reason]);
        assert!(!reasons[0].contains("Secret"), "generic reason only");
    }

    // Empty output (zero chunks, empty final) invalidates with EMPTY_OUTPUT and falls back.
    let transport = MockTransport::active_with(vec![MockReply::Stream {
        chunks: vec![],
        final_frame: Ok(json!({"sample_rate": 24_000})),
        per_chunk_delay: Duration::ZERO,
    }]);
    let mut fallback_used = false;
    let _ = stream_line_or_fallback_with(
        &transport,
        "Empty check.",
        "en",
        &VoiceSettings::default(),
        DEFAULT_TIMEOUT,
        &|| false,
        &mut |_| Ok(()),
        |sentence, _, _, emit| {
            fallback_used = true;
            let a = Audio {
                samples: vec![0.25; 100],
                sample_rate: PLAYBACK_RATE,
                first_audio_ms: 0.0,
                synthesis_ms: 1.0,
            };
            emit(SpeechPacket::Sentence(sentence.to_owned()))?;
            emit(SpeechPacket::Audio(a.clone()))?;
            Ok(a)
        },
    )
    .unwrap();
    assert!(fallback_used);
    assert_eq!(*transport.invalidations.lock().unwrap(), vec![EMPTY_OUTPUT]);
}

#[test]
fn failure_after_first_audio_never_duplicates_sentence_and_next_sentence_falls_back() {
    // Sentence 1 emits a valid audio chunk, then switches sample rate mid-sentence (invalid).
    // Sentence 1 MUST NOT be replayed by fallback (zero duplicate audio).
    // Because invalidation deactivated the external engine, sentence 2 falls back cleanly.
    let good_chunk = json!({"pcm_b64": pcm_b64_const(8192, 2400), "sample_rate": 24_000});
    let rate_changed = json!({"pcm_b64": pcm_b64_const(8192, 1600), "sample_rate": 16_000});
    let transport = MockTransport::active_with(vec![MockReply::Stream {
        chunks: vec![good_chunk, rate_changed],
        final_frame: Ok(json!({})),
        per_chunk_delay: Duration::ZERO,
    }]);
    let mut labels = vec![];
    let mut fallback_sentences = vec![];
    let _ = stream_line_or_fallback_with(
        &transport,
        "First sentence. Second sentence.",
        "en",
        &VoiceSettings::default(),
        DEFAULT_TIMEOUT,
        &|| false,
        &mut |p| {
            if let SpeechPacket::Sentence(s) = p {
                labels.push(s);
            }
            Ok(())
        },
        |sentence, _, _, emit| {
            fallback_sentences.push(sentence.to_owned());
            let a = Audio {
                samples: vec![0.5; 200],
                sample_rate: PLAYBACK_RATE,
                first_audio_ms: 0.0,
                synthesis_ms: 1.0,
            };
            emit(SpeechPacket::Sentence(sentence.to_owned()))?;
            emit(SpeechPacket::Audio(a.clone()))?;
            Ok(a)
        },
    )
    .unwrap();
    assert_eq!(labels, vec!["First sentence.", "Second sentence."], "each sentence announced once");
    assert_eq!(fallback_sentences, vec!["Second sentence."], "first sentence NOT duplicated by fallback");
    assert_eq!(*transport.invalidations.lock().unwrap(), vec![INVALID_SAMPLE_RATE]);
}

#[test]
fn downstream_output_error_propagates_without_fallback_or_invalidation() {
    let chunk = json!({"pcm_b64": pcm_b64_const(4096, 2400), "sample_rate": 24_000});
    let transport = MockTransport::active_with(vec![MockReply::Stream {
        chunks: vec![chunk],
        final_frame: Ok(json!({"sample_rate": 24_000})),
        per_chunk_delay: Duration::ZERO,
    }]);
    let mut fallback_called = false;
    let err = stream_line_or_fallback_with(
        &transport,
        "Output fails.",
        "en",
        &VoiceSettings::default(),
        DEFAULT_TIMEOUT,
        &|| false,
        &mut |_| bail!("speaker disconnected"),
        |_, _, _, _| {
            fallback_called = true;
            bail!("must not fall back on output failure")
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("speaker disconnected"));
    assert!(!fallback_called);
    assert!(transport.invalidations.lock().unwrap().is_empty());
}

#[test]
fn external_synthesizer_streams_through_speech_queue_and_bypasses_when_inactive() -> Result<()> {
    struct FallbackSynth(Arc<Mutex<Vec<String>>>);
    impl Synthesizer for FallbackSynth {
        fn gpu_heavy(&self) -> bool {
            true
        }
        fn synthesize(&mut self, text: &str, _: &str, _: &dyn Fn() -> bool) -> Result<Audio> {
            self.0.lock().unwrap().push(text.to_owned());
            Ok(Audio {
                samples: vec![0.8; 441],
                sample_rate: PLAYBACK_RATE,
                first_audio_ms: 0.0,
                synthesis_ms: 1.0,
            })
        }
    }
    struct CollectOutput(Arc<Mutex<Vec<f32>>>);
    impl crate::AudioOutput for CollectOutput {
        fn output(&mut self, audio: &Audio, _: &dyn Fn() -> bool) -> Result<()> {
            self.0.lock().unwrap().extend_from_slice(&audio.samples);
            Ok(())
        }
    }

    // Active external engine: gpu_heavy is false, fallback is NOT called, external audio plays.
    let fb_log = Arc::new(Mutex::new(vec![]));
    let played = Arc::new(Mutex::new(vec![]));
    let chunk = json!({"pcm_b64": pcm_b64_const(8192, 2400), "sample_rate": 24_000});
    let transport = MockTransport::active_with(vec![MockReply::Stream {
        chunks: vec![chunk],
        final_frame: Ok(json!({"sample_rate": 24_000})),
        per_chunk_delay: Duration::ZERO,
    }]);
    let synth = ExternalSynthesizer::with_transport(FallbackSynth(fb_log.clone()), transport);
    assert!(!synth.gpu_heavy());
    let q = crate::SpeechQueue::new(synth, CollectOutput(played.clone()));
    q.speak("Hello queue.", "en")?;
    let start = Instant::now();
    while q.busy() {
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(fb_log.lock().unwrap().is_empty(), "external handled the line");
    assert!(!played.lock().unwrap().is_empty(), "external PCM reached output");

    // Inactive: bypasses cleanly to fallback and preserves fallback gpu_heavy.
    let fb_log2 = Arc::new(Mutex::new(vec![]));
    let played2 = Arc::new(Mutex::new(vec![]));
    let synth2 = ExternalSynthesizer::with_transport(FallbackSynth(fb_log2.clone()), MockTransport::inactive());
    assert!(synth2.gpu_heavy());
    let q2 = crate::SpeechQueue::new(synth2, CollectOutput(played2.clone()));
    q2.speak("Legacy path.", "en")?;
    let start = Instant::now();
    while q2.busy() {
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(*fb_log2.lock().unwrap(), vec!["Legacy path."]);
    assert_eq!(played2.lock().unwrap().len(), 441);
    Ok(())
}

#[test]
fn builtin_manifests_and_jarvis_external_config_validate_without_private_samples() -> Result<()> {
    let lab = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../lab/engines-v1/speech");

    // 1. Validate shipped example external manifest and confirm zero private audio/text clips in lab/.
    let ext_manifest: Value =
        serde_json::from_slice(&std::fs::read(lab.join("example.tone/manifest.json"))?)?;
    assert_eq!(ext_manifest["schema"], 1);
    assert_eq!(ext_manifest["protocol"], 1);
    assert_eq!(ext_manifest["capability"], "speech");
    assert_eq!(ext_manifest["id"], "example.tone");
    assert!(lab.join("example.tone").join(ext_manifest["executable"].as_str().unwrap()).is_file());

    // 2. First-party phonon builtin manifest.
    let phonon_manifest: Value =
        serde_json::from_slice(&std::fs::read(lab.join("builtin.phonon.edwin/manifest.json"))?)?;
    assert_eq!(phonon_manifest["builtin"], BUILTIN_PHONON);
    let parsed_phonon = parse_builtin(
        phonon_manifest["builtin"].as_str().unwrap(),
        &phonon_manifest["defaults"],
    )?;
    assert_eq!(
        parsed_phonon,
        BuiltinSpeech::Phonon(PhononBuiltinConfig {
            preset: Some("Edwin".into()),
            sample_text: None,
        })
    );

    // 3. First-party drama3 (Jarvis) builtin manifest: defaults/reference/sample outside app code,
    //    with NO private audio/transcript/codes bundled in repo.
    let drama_manifest: Value =
        serde_json::from_slice(&std::fs::read(lab.join("builtin.drama3.jarvis/manifest.json"))?)?;
    assert_eq!(drama_manifest["builtin"], BUILTIN_DRAMA3);
    let parsed_drama = parse_builtin(
        drama_manifest["builtin"].as_str().unwrap(),
        &drama_manifest["defaults"],
    )?;
    let BuiltinSpeech::Drama3(cfg) = parsed_drama else {
        panic!("expected drama3 builtin");
    };
    assert_eq!(cfg.voice.as_deref(), Some("jarvis"));
    assert!(cfg.allows_voice_bank());
    assert!(cfg.reference.as_ref().is_some_and(|r| !r.has_custom_override()));
    assert_eq!(
        cfg.sample.as_ref().and_then(|s| s.text.as_deref()),
        Some("This is how fast I will speak from now on.")
    );
    for entry in std::fs::read_dir(lab.join("builtin.drama3.jarvis"))? {
        let name = entry?.file_name().to_string_lossy().to_string();
        assert!(
            !name.ends_with(".wav") && !name.ends_with(".safetensors"),
            "no private sample files in repo: {name}"
        );
    }

    // 4. Local reference resolution (outside source control): regular files pass, traversal & symlinks fail.
    let local_dir = tempfile::tempdir()?;
    let codes = local_dir.path().join("custom.codes.safetensors");
    let transcript = local_dir.path().join("custom.txt");
    let wav = local_dir.path().join("custom.wav");
    std::fs::write(&codes, b"codes")?;
    std::fs::write(&transcript, "Hello from a local reference.")?;
    std::fs::write(&wav, b"wav")?;

    let custom = parse_builtin(
        BUILTIN_DRAMA3,
        &json!({
            "voice": "custom-jarvis",
            "direction": "calm and measured",
            "reference": {
                "key": "jarvis-local",
                "audio_file": wav.to_string_lossy(),
                "transcript_file": transcript.to_string_lossy(),
                "codes_file": codes.to_string_lossy()
            },
            "sample": {
                "text": "Custom sample line.",
                "rate": 1.2
            }
        }),
    )?;
    let BuiltinSpeech::Drama3(custom_cfg) = custom else {
        panic!("expected drama3");
    };
    assert!(!custom_cfg.allows_voice_bank(), "custom reference override disables legacy bank clips");
    let worker_voice = custom_cfg
        .reference
        .as_ref()
        .unwrap()
        .resolve_worker_voice(local_dir.path())?
        .expect("resolved voice ref");
    assert_eq!(worker_voice["key"], "jarvis-local");
    assert_eq!(worker_voice["transcript"], "Hello from a local reference.");
    assert_eq!(worker_voice["codes"], codes.to_string_lossy().as_ref());

    // Traversal rejected during manifest parsing.
    assert!(parse_builtin(
        BUILTIN_DRAMA3,
        &json!({"reference": {"codes_file": "../escape.safetensors"}})
    )
    .is_err());

    // Symlink leaf rejected during file resolution.
    #[cfg(unix)]
    {
        let link = local_dir.path().join("link.codes.safetensors");
        std::os::unix::fs::symlink(&codes, &link)?;
        assert!(resolve_local_regular_file(&link, &[]).is_err());
    }

    // Malformed builtin defaults trigger generic invalidation through active_builtin_with.
    let bad_transport = MockTransport::with_builtin(BUILTIN_PHONON, json!({"preset": "../bad"}));
    assert!(active_builtin_with(&bad_transport).is_none());
    assert_eq!(*bad_transport.invalidations.lock().unwrap(), vec![INVALID_PROFILE]);

    Ok(())
}

#[test]
fn drama3_service_applies_builtin_profile_direction_and_reference() -> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::create_dir_all(dir.path().join("runtime/bin"))?;
    #[cfg(unix)]
    std::os::unix::fs::symlink("/usr/bin/python3", dir.path().join("runtime/bin/python3"))?;

    let codes = dir.path().join("local-jarvis.codes.safetensors");
    let txt = dir.path().join("local-jarvis.txt");
    std::fs::write(&codes, b"fake-codes")?;
    std::fs::write(&txt, "Good morning.")?;

    let script = r#"import sys,json,base64,os
log=open(os.path.join(os.path.dirname(os.path.abspath(__file__)),'req.jsonl'),'a')
print(json.dumps({'event':'ready'}),flush=True)
pcm=base64.b64encode(b'\x00\x00\x80\x3e'*64).decode()
for line in sys.stdin:
 r=json.loads(line)
 if r['op']!='speak': continue
 log.write(json.dumps(r)+'\n'); log.flush()
 i=r['id']
 print(json.dumps({'event':'pcm','id':i,'rate':44100,'pcm':pcm,'sentence':0}),flush=True)
 print(json.dumps({'event':'sentence_done','id':i,'sentence':0}),flush=True)
 print(json.dumps({'event':'done','id':i,'synthesis_ms':5.0,'direction':r.get('direction')}),flush=True)
"#;
    std::fs::write(dir.path().join("sidecar.py"), script)?;
    let service = crate::drama3::Service::new(dir.path().into());
    service.set_profile_config(Some(Drama3BuiltinConfig {
        voice: Some("jarvis".into()),
        direction: Some("calm and crisp".into()),
        reference: Some(Drama3ReferenceConfig {
            key: "jarvis/local".into(),
            transcript: None,
            transcript_file: Some(txt.clone()),
            audio_file: None,
            codes_file: Some(codes.clone()),
        }),
        ..Drama3BuiltinConfig::default()
    }));
    service.configure(true);
    ensure!(service.wait_ready(Duration::from_secs(5), &|| false), "fake sidecar did not become ready");
    let audio = service.render("System ready.", &|| false)?;
    assert!(!audio.samples.is_empty());

    let logged: Value = serde_json::from_str(std::fs::read_to_string(dir.path().join("req.jsonl"))?.trim())?;
    assert_eq!(logged["direction"], "calm and crisp");
    assert_eq!(logged["voices"][0]["key"], "jarvis/local");
    assert_eq!(logged["voices"][0]["transcript"], "Good morning.");
    assert_eq!(logged["voices"][0]["codes"], codes.to_string_lossy().as_ref());
    service.stop();
    Ok(())
}

/// Real NDJSON subprocess transport driving `lab/engines-v1/speech/example.tone/bin/speech-fixture`.
struct FixtureTransport {
    child: Mutex<Child>,
    stdin: Mutex<ChildStdin>,
    stdout_rx: Mutex<mpsc::Receiver<Value>>,
    active: AtomicBool,
    next_id: AtomicUsize,
    invalidations: Mutex<Vec<String>>,
}

impl FixtureTransport {
    fn spawn() -> Result<Self> {
        let exe = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../lab/engines-v1/speech/example.tone/bin/speech-fixture");
        let mut child = Command::new(&exe)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("spawn {}", exe.display()))?;
        let mut stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Ok(val) = serde_json::from_str::<Value>(&line) {
                    if tx.send(val).is_err() {
                        break;
                    }
                }
            }
        });
        writeln!(
            stdin,
            "{}",
            json!({"v": 1, "id": "hello-1", "type": "hello", "data": {"capability": "speech"}})
        )?;
        stdin.flush()?;
        let ready = rx
            .recv_timeout(Duration::from_secs(5))
            .context("fixture hello/ready timeout")?;
        ensure!(
            ready["v"] == 1
                && ready["id"] == "hello-1"
                && ready["type"] == "ready"
                && ready["data"]["capability"] == "speech",
            "unexpected ready frame: {ready}"
        );
        Ok(Self {
            child: Mutex::new(child),
            stdin: Mutex::new(stdin),
            stdout_rx: Mutex::new(rx),
            active: AtomicBool::new(true),
            next_id: AtomicUsize::new(1),
            invalidations: Mutex::new(vec![]),
        })
    }
}

impl Drop for FixtureTransport {
    fn drop(&mut self) {
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl SpeechTransport for FixtureTransport {
    fn active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    fn builtin(&self) -> Option<(String, Value)> {
        None
    }

    fn request(
        &self,
        data: Value,
        timeout: Duration,
        cancelled: &dyn Fn() -> bool,
        chunk: &mut dyn FnMut(Value) -> Result<()>,
    ) -> Result<Value> {
        let req_id = format!("req-{}", self.next_id.fetch_add(1, Ordering::Relaxed));
        {
            let mut stdin = self.stdin.lock().unwrap();
            writeln!(
                stdin,
                "{}",
                json!({"v": 1, "id": req_id, "type": "request", "data": data})
            )?;
            stdin.flush()?;
        }
        let deadline = Instant::now() + timeout;
        let rx = self.stdout_rx.lock().unwrap();
        let mut cancel_sent = false;
        let mut callback_err: Option<anyhow::Error> = None;
        loop {
            if (cancelled() || callback_err.is_some()) && !cancel_sent {
                if let Ok(mut stdin) = self.stdin.lock() {
                    let _ = writeln!(
                        stdin,
                        "{}",
                        json!({"v": 1, "id": req_id, "type": "cancel", "data": {}})
                    );
                    let _ = stdin.flush();
                }
                cancel_sent = true;
            }
            ensure!(Instant::now() < deadline, "fixture request timed out");
            match rx.recv_timeout(Duration::from_millis(10)) {
                Ok(frame) => {
                    ensure!(frame["v"] == 1, "bad frame version");
                    if frame["id"].as_str() != Some(req_id.as_str()) {
                        continue;
                    }
                    match frame["type"].as_str().unwrap_or("") {
                        "chunk" => {
                            if !cancel_sent {
                                if let Err(e) = chunk(frame["data"].clone()) {
                                    callback_err = Some(e);
                                }
                            }
                        }
                        "result" => {
                            if let Some(e) = callback_err {
                                return Err(e);
                            }
                            return Ok(frame["data"].clone());
                        }
                        "error" => {
                            if let Some(e) = callback_err {
                                return Err(e);
                            }
                            bail!(
                                "{}",
                                frame["data"]["message"]
                                    .as_str()
                                    .unwrap_or("fixture error")
                            );
                        }
                        other => bail!("unexpected frame type {other}"),
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => bail!("fixture disconnected"),
            }
        }
    }

    fn invalidate(&self, reason: &str) {
        self.invalidations.lock().unwrap().push(reason.to_owned());
    }
}

#[test]
fn fixture_subprocess_streams_cancels_and_handles_faults_over_ndjson() -> Result<()> {
    let fixture = FixtureTransport::spawn()?;

    // 1. Multi-chunk streaming at 24 kHz -> resampled to 44.1 kHz.
    let mut packets = vec![];
    let audio = stream_sentence_with(
        &fixture,
        "Hello from fixture.",
        "Hello from fixture.",
        "en",
        &VoiceSettings::with_rate(1.0),
        Duration::from_secs(5),
        &|| false,
        &mut |p| {
            packets.push(p);
            Ok(())
        },
    )
    .map_err(|e| anyhow!("{e}"))?;
    assert!(matches!(&packets[0], SpeechPacket::Sentence(s) if s == "Hello from fixture."));
    assert!(packets.iter().filter(|p| matches!(p, SpeechPacket::Audio(_))).count() >= 3);
    assert!((audio.duration_s() - 0.3).abs() < 0.03, "{}", audio.duration_s());

    // 2. Final-only PCM.
    let audio = stream_sentence_with(
        &fixture,
        "FIXTURE_FINAL_ONLY",
        "FIXTURE_FINAL_ONLY",
        "en",
        &VoiceSettings::with_rate(1.0),
        Duration::from_secs(5),
        &|| false,
        &mut |_| Ok(()),
    )
    .map_err(|e| anyhow!("{e}"))?;
    assert!((audio.duration_s() - 0.2).abs() < 0.03);

    // 3. Cancellation mid-stream on slow fixture: stops promptly, no invalidation.
    let cancel_flag = AtomicBool::new(false);
    let mut seen_audio = 0usize;
    let err = stream_sentence_with(
        &fixture,
        "FIXTURE_SLOW",
        "FIXTURE_SLOW",
        "en",
        &VoiceSettings::with_rate(1.0),
        Duration::from_secs(5),
        &|| cancel_flag.load(Ordering::Acquire),
        &mut |p| {
            if matches!(p, SpeechPacket::Audio(_)) {
                seen_audio += 1;
                cancel_flag.store(true, Ordering::Release);
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert!(matches!(err, ExternalError::Cancelled), "got {err:?}");
    assert_eq!(seen_audio, 1);
    assert!(fixture.invalidations.lock().unwrap().is_empty());

    // 4. Failure before audio -> BeforeAudio (eligible for fallback).
    let err = stream_sentence_with(
        &fixture,
        "FIXTURE_FAIL_BEFORE",
        "FIXTURE_FAIL_BEFORE",
        "en",
        &VoiceSettings::default(),
        Duration::from_secs(5),
        &|| false,
        &mut |_| Ok(()),
    )
    .unwrap_err();
    assert!(matches!(err, ExternalError::BeforeAudio(_)), "got {err:?}");

    // 5. Failure after audio -> AfterAudio (never fall back, zero duplicate audio).
    let err = stream_sentence_with(
        &fixture,
        "FIXTURE_FAIL_AFTER",
        "FIXTURE_FAIL_AFTER",
        "en",
        &VoiceSettings::default(),
        Duration::from_secs(5),
        &|| false,
        &mut |_| Ok(()),
    )
    .unwrap_err();
    assert!(matches!(err, ExternalError::AfterAudio(_)), "got {err:?}");

    // 6. Invalid output before/after audio -> generic invalidation + exact fallback eligibility.
    let err = stream_sentence_with(
        &fixture,
        "FIXTURE_ODD_PCM",
        "FIXTURE_ODD_PCM",
        "en",
        &VoiceSettings::default(),
        Duration::from_secs(5),
        &|| false,
        &mut |_| Ok(()),
    )
    .unwrap_err();
    assert!(matches!(err, ExternalError::BeforeAudio(_)), "got {err:?}");

    let err = stream_sentence_with(
        &fixture,
        "FIXTURE_RATE_CHANGE",
        "FIXTURE_RATE_CHANGE",
        "en",
        &VoiceSettings::default(),
        Duration::from_secs(5),
        &|| false,
        &mut |_| Ok(()),
    )
    .unwrap_err();
    assert!(matches!(err, ExternalError::AfterAudio(_)), "got {err:?}");

    let err = stream_sentence_with(
        &fixture,
        "FIXTURE_EMPTY",
        "FIXTURE_EMPTY",
        "en",
        &VoiceSettings::default(),
        Duration::from_secs(5),
        &|| false,
        &mut |_| Ok(()),
    )
    .unwrap_err();
    assert!(matches!(err, ExternalError::BeforeAudio(_)), "got {err:?}");

    assert_eq!(
        *fixture.invalidations.lock().unwrap(),
        vec![INVALID_OUTPUT, INVALID_SAMPLE_RATE, EMPTY_OUTPUT]
    );
    Ok(())
}

#[test]
fn engine_manager_discovers_selects_streams_cancels_and_recovers_with_real_fixture() -> Result<()> {
    let lab = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../lab/engines-v1/speech");
    let data = tempfile::tempdir()?;
    let engines = data.path().join("engines");

    // Install external fixture package + both first-party builtin profile templates into temp data_root.
    let ext_dst = engines.join("example.tone");
    std::fs::create_dir_all(ext_dst.join("bin"))?;
    std::fs::copy(lab.join("example.tone/manifest.json"), ext_dst.join("manifest.json"))?;
    let exe_dst = ext_dst.join("bin/speech-fixture");
    std::fs::copy(lab.join("example.tone/bin/speech-fixture"), &exe_dst)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&exe_dst, std::fs::Permissions::from_mode(0o755))?;
    }

    for builtin_dir in ["builtin.phonon.edwin", "builtin.drama3.jarvis"] {
        let dst = engines.join(builtin_dir);
        std::fs::create_dir_all(&dst)?;
        std::fs::copy(lab.join(builtin_dir).join("manifest.json"), dst.join("manifest.json"))?;
    }

    let mgr = heimdall_engines::EngineManager::open(data.path())?;
    mgr.register_builtin(Capability::Speech, BUILTIN_PHONON);
    mgr.register_builtin(Capability::Speech, BUILTIN_DRAMA3);
    mgr.refresh()?;

    // Discovery includes legacy + both builtins + external package without running code.
    let local_opts = mgr.options(Capability::Speech, true);
    let ids: Vec<&str> = local_opts.iter().map(|(id, _)| id.as_str()).collect();
    assert!(ids.contains(&"legacy"), "{ids:?}");
    assert!(ids.contains(&"pkg:example.tone"), "{ids:?}");
    assert!(ids.contains(&"pkg:builtin.phonon.edwin"), "{ids:?}");
    assert!(ids.contains(&"pkg:builtin.drama3.jarvis"), "{ids:?}");
    assert!(!mgr.active(Capability::Speech));

    // Remote/phone selection cannot grant executable trust to an unapproved external package.
    assert!(mgr.select(Capability::Speech, "pkg:example.tone", false).is_err());
    assert_eq!(mgr.current(Capability::Speech), "legacy");

    // Local selection grants trust and starts the real speech-fixture process.
    mgr.select(Capability::Speech, "pkg:example.tone", true)?;
    assert!(mgr.active(Capability::Speech));
    assert_eq!(mgr.current(Capability::Speech), "pkg:example.tone");
    assert_eq!(mgr.state(Capability::Speech), "ready");

    // 1. Real streamed PCM through heimdall_engines::EngineManager.
    let mut packets = vec![];
    let audio = stream_sentence_with(
        &mgr,
        "Hello manager.",
        "Hello manager.",
        "en",
        &VoiceSettings::with_rate(1.25),
        Duration::from_secs(5),
        &|| false,
        &mut |p| {
            packets.push(p);
            Ok(())
        },
    )
    .map_err(|e| anyhow!("{e}"))?;
    assert!(matches!(&packets[0], SpeechPacket::Sentence(s) if s == "Hello manager."));
    assert!(!audio.samples.is_empty());

    // 2. Real cancellation mid-stream stops without fallback or invalidation.
    let cancel_flag = AtomicBool::new(false);
    let err = stream_sentence_with(
        &mgr,
        "FIXTURE_SLOW",
        "FIXTURE_SLOW",
        "en",
        &VoiceSettings::default(),
        Duration::from_secs(5),
        &|| cancel_flag.load(Ordering::Acquire),
        &mut |p| {
            if matches!(p, SpeechPacket::Audio(_)) {
                cancel_flag.store(true, Ordering::Release);
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert!(matches!(err, ExternalError::Cancelled), "got {err:?}");
    assert!(mgr.active(Capability::Speech), "cancel must not invalidate the active engine");

    // 3. Invalid output before audio triggers generic invalidation -> fallback to legacy without duplicate audio.
    let mut fallback_ran = false;
    let audio = stream_line_or_fallback_with(
        &mgr,
        "FIXTURE_ODD_PCM",
        "en",
        &VoiceSettings::default(),
        Duration::from_secs(5),
        &|| false,
        &mut |_| Ok(()),
        |sentence, _, _, emit| {
            fallback_ran = true;
            let a = Audio {
                samples: vec![0.4; 256],
                sample_rate: PLAYBACK_RATE,
                first_audio_ms: 0.0,
                synthesis_ms: 1.0,
            };
            emit(SpeechPacket::Sentence(sentence.to_owned()))?;
            emit(SpeechPacket::Audio(a.clone()))?;
            Ok(a)
        },
    )?;
    assert!(fallback_ran);
    assert_eq!(audio.samples.len(), 256);
    assert!(!mgr.active(Capability::Speech));
    assert_eq!(mgr.current(Capability::Speech), "legacy");
    assert_eq!(mgr.state(Capability::Speech), "fallback");

    // 4. First-party `phonon` builtin profile via same catalog.
    mgr.select(Capability::Speech, "pkg:builtin.phonon.edwin", true)?;
    assert!(!mgr.active(Capability::Speech), "active is only true for external engines");
    assert_eq!(
        active_builtin_with(&mgr),
        Some(BuiltinSpeech::Phonon(PhononBuiltinConfig {
            preset: Some("Edwin".into()),
            sample_text: None,
        }))
    );

    // 5. First-party `drama3` builtin profile via same catalog.
    mgr.select(Capability::Speech, "pkg:builtin.drama3.jarvis", true)?;
    assert!(!mgr.active(Capability::Speech));
    let Some(BuiltinSpeech::Drama3(drama)) = active_builtin_with(&mgr) else {
        panic!("expected drama3 builtin");
    };
    assert_eq!(drama.voice.as_deref(), Some("jarvis"));
    assert!(drama.allows_voice_bank());

    // 6. Back to legacy.
    mgr.select(Capability::Speech, "legacy", true)?;
    assert!(!mgr.active(Capability::Speech));
    assert!(active_builtin_with(&mgr).is_none());
    Ok(())
}
