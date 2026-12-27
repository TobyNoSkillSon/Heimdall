//! Runtime-selected transcription engine adapter (`Capability::Transcription`).
//!
//! Bridges live `ListenEngine`, `ListenWorker`, and `VerificationWorker` decodes to
//! `heimdall_engines` while preserving legacy in-process Parakeet fast paths,
//! registered builtin profiles (`"parakeet"`), cancellation semantics, strict output
//! validation, and zero dropped transcripts on external failure.

use crate::asr::{Recognizer, Transcript, Word};
use anyhow::{anyhow, ensure, Result};
use base64::Engine as _;
use serde_json::{json, Value};
use std::time::Duration;

/// Registered builtin provider ID for native Parakeet transcription (`app` registers this).
pub const BUILTIN_TRANSCRIPTION_ID: &str = "parakeet";

/// PCM sample rate expected by the transcription capability contract (16 kHz mono s16le).
pub const SAMPLE_RATE: u32 = 16_000;
/// Maximum audio samples per request window (15 s at 16 kHz).
pub const MAX_SAMPLES: usize = crate::long::WINDOW_SAMPLES;
/// Maximum word count accepted from a single decode.
pub const MAX_WORDS: usize = 2048;
/// Maximum UTF-8 byte length of a single decoded word.
pub const MAX_WORD_BYTES: usize = 1024;
/// Maximum UTF-8 byte length of a decoded transcript string.
pub const MAX_TEXT_BYTES: usize = 65_536;
/// Maximum streaming partial chunks accepted per single request.
pub const MAX_STREAM_CHUNKS: usize = 64;
/// Default deadline for one 15-second transcription window request.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);

const NS_PER_SAMPLE: u64 = 62_500;
/// Alignment tolerance around the audio window bounds for external timestamps.
const SEAM_TOLERANCE_NS: u64 = crate::long::SEAM_MARGIN_NS;

/// Generic invalidation reasons (never include raw inputs, paths, or transcripts).
pub const INVALID_OUTPUT_REASON: &str = "invalid transcription output";
pub const INVALID_DEFAULTS_REASON: &str = "invalid transcription builtin defaults";
pub const UNKNOWN_BUILTIN_REASON: &str = "unknown transcription builtin provider";

/// Decode purpose sent to an external transcription package.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptionMode {
    Partial,
    Final,
    Side,
}

impl TranscriptionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Partial => "partial",
            Self::Final => "final",
            Self::Side => "side",
        }
    }
}

/// Validated local defaults for a `"parakeet"` builtin profile manifest.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BuiltinDefaults {
    /// Whether voiced/energy onset snapping runs on decoded word start times.
    pub onset_snap: bool,
    /// Optional lower bound on word confidence (`0.0..=1.0`, default `0.0`).
    pub min_confidence: f32,
}

impl Default for BuiltinDefaults {
    fn default() -> Self {
        Self {
            onset_snap: true,
            min_confidence: 0.0,
        }
    }
}

/// Parse and validate local defaults from a `"parakeet"` builtin profile manifest.
pub fn parse_builtin_defaults(value: &Value) -> Result<BuiltinDefaults> {
    if value.is_null() {
        return Ok(BuiltinDefaults::default());
    }
    let obj = value
        .as_object()
        .ok_or_else(|| anyhow!("builtin defaults must be an object"))?;
    let mut out = BuiltinDefaults::default();
    if let Some(v) = obj.get("onset_snap") {
        out.onset_snap = v
            .as_bool()
            .ok_or_else(|| anyhow!("onset_snap must be boolean"))?;
    }
    if let Some(v) = obj.get("min_confidence") {
        let c = v
            .as_f64()
            .ok_or_else(|| anyhow!("min_confidence must be number"))?;
        ensure!(
            c.is_finite() && (0.0..=1.0).contains(&c),
            "min_confidence out of range"
        );
        out.min_confidence = c as f32;
    }
    Ok(out)
}

/// Outcome of a runtime-routed transcription decode.
#[derive(Debug, Clone)]
pub struct TranscribeOutcome {
    pub transcript: Transcript,
    /// Safe engine/model label for evidence logs (`"parakeet"` or `"pkg:<id>"`).
    pub model_label: String,
    /// Whether word onset snapping should run on this decode.
    pub onset_snap: bool,
}

/// Abstraction over `heimdall_engines` for `Capability::Transcription`, allowing
/// deterministic offline regression tests without spawning external processes.
pub trait EngineRuntime: Send + Sync {
    fn active(&self) -> bool;
    fn current(&self) -> String;
    fn builtin(&self) -> Option<(String, Value)>;
    fn request(
        &self,
        data: Value,
        timeout: Duration,
        cancelled: &dyn Fn() -> bool,
        chunk: &mut dyn FnMut(Value) -> Result<()>,
    ) -> Result<Value>;
    fn invalidate(&self, reason: &str);
}

/// Live runtime backed by the shared `heimdall_engines` host.
#[derive(Debug, Default, Clone, Copy)]
pub struct LiveEngineRuntime;

impl EngineRuntime for LiveEngineRuntime {
    fn active(&self) -> bool {
        heimdall_engines::active(heimdall_engines::Capability::Transcription)
    }
    fn current(&self) -> String {
        heimdall_engines::current(heimdall_engines::Capability::Transcription)
    }
    fn builtin(&self) -> Option<(String, Value)> {
        heimdall_engines::builtin(heimdall_engines::Capability::Transcription)
    }
    fn request(
        &self,
        data: Value,
        timeout: Duration,
        cancelled: &dyn Fn() -> bool,
        chunk: &mut dyn FnMut(Value) -> Result<()>,
    ) -> Result<Value> {
        heimdall_engines::request(
            heimdall_engines::Capability::Transcription,
            data,
            timeout,
            cancelled,
            chunk,
        )
    }
    fn invalidate(&self, reason: &str) {
        heimdall_engines::invalidate(heimdall_engines::Capability::Transcription, reason);
    }
}

/// Encode mono 16 kHz `f32` PCM (`[-1.0, 1.0]`) to standard base64 of signed 16-bit LE samples.
pub fn encode_pcm_i16_le_b64(samples: &[f32]) -> Result<String> {
    ensure!(samples.len() <= MAX_SAMPLES, "PCM window exceeds 15 s bound");
    let mut bytes = Vec::with_capacity(samples.len() * 2);
    for &s in samples {
        ensure!(s.is_finite(), "Non-finite audio sample");
        let q = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        bytes.extend_from_slice(&q.to_le_bytes());
    }
    Ok(base64::engine::general_purpose::STANDARD.encode(&bytes))
}

/// Build the minimal, privacy-safe request payload for `Capability::Transcription`.
/// Never includes source IDs, application names, file paths, or personal vocabularies.
pub fn build_request(
    audio: &[f32],
    start_ns: u64,
    mode: TranscriptionMode,
    stream_partials: bool,
) -> Result<Value> {
    let pcm_b64 = encode_pcm_i16_le_b64(audio)?;
    Ok(json!({
        "pcm_b64": pcm_b64,
        "sample_rate": SAMPLE_RATE,
        "start_ns": start_ns,
        "mode": mode.as_str(),
        "stream_partials": stream_partials,
    }))
}

/// Validate a chunk or final response `data` object returned by a transcription engine.
pub fn validate_transcript(
    value: &Value,
    start_ns: u64,
    sample_count: usize,
    is_chunk: bool,
) -> Result<Transcript> {
    let obj = value
        .as_object()
        .ok_or_else(|| anyhow!("transcription payload must be a JSON object"))?;
    if is_chunk {
        if let Some(p) = obj.get("partial") {
            ensure!(p.as_bool() == Some(true), "chunk partial flag must be true");
        }
    } else if let Some(f) = obj.get("final") {
        ensure!(f.as_bool() == Some(true), "result final flag must be true");
    }

    let text = obj
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("missing string field text"))?;
    ensure!(text.len() <= MAX_TEXT_BYTES, "transcript text exceeds bound");
    ensure!(!text.as_bytes().contains(&0), "transcript text contains NUL");

    let window_end_ns = start_ns.saturating_add(sample_count as u64 * NS_PER_SAMPLE);
    let min_allowed = start_ns.saturating_sub(SEAM_TOLERANCE_NS);
    let max_allowed = window_end_ns.saturating_add(SEAM_TOLERANCE_NS);

    match obj.get("words") {
        None | Some(Value::Null) => {
            let parts: Vec<&str> = text.split_whitespace().collect();
            ensure!(parts.len() <= MAX_WORDS, "word count exceeds bound");
            if parts.is_empty() {
                return Ok(Transcript::from_words(vec![]));
            }
            let total_chars: u64 = parts
                .iter()
                .map(|p| p.chars().count() as u64)
                .sum::<u64>()
                .max(1);
            let span = window_end_ns.saturating_sub(start_ns);
            let mut seen = 0u64;
            let mut words = Vec::with_capacity(parts.len());
            for part in parts {
                ensure!(part.len() <= MAX_WORD_BYTES, "word exceeds byte bound");
                let w_start = start_ns + span * seen / total_chars;
                seen += part.chars().count() as u64;
                let w_end = (start_ns + span * seen / total_chars).max(w_start);
                words.push(Word {
                    text: part.into(),
                    start_ns: w_start,
                    end_ns: w_end,
                    confidence: 1.0,
                });
            }
            Ok(Transcript::from_words(words))
        }
        Some(raw_words) => {
            let arr = raw_words
                .as_array()
                .ok_or_else(|| anyhow!("words must be an array"))?;
            ensure!(arr.len() <= MAX_WORDS, "word count exceeds bound");
            if arr.is_empty() {
                ensure!(
                    text.trim().is_empty(),
                    "empty words array contradicts non-empty text"
                );
                return Ok(Transcript::from_words(vec![]));
            }
            let mut words = Vec::with_capacity(arr.len());
            let mut prev_start = 0u64;
            for item in arr {
                let wobj = item
                    .as_object()
                    .ok_or_else(|| anyhow!("word entry must be an object"))?;
                let raw_text = wobj
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("word missing string text"))?;
                ensure!(
                    !raw_text.as_bytes().contains(&0),
                    "word text contains NUL"
                );
                let w_text = raw_text.trim();
                ensure!(
                    !w_text.is_empty() && w_text.len() <= MAX_WORD_BYTES,
                    "invalid word text length"
                );
                let w_start = wobj
                    .get("start_ns")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| anyhow!("word missing u64 start_ns"))?;
                let w_end = wobj
                    .get("end_ns")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| anyhow!("word missing u64 end_ns"))?;
                ensure!(w_end >= w_start, "word end_ns precedes start_ns");
                ensure!(
                    w_start >= min_allowed && w_end <= max_allowed,
                    "word timestamps outside window bounds"
                );
                ensure!(w_start >= prev_start, "word timestamps not monotonic");
                prev_start = w_start;

                let confidence = match wobj.get("confidence") {
                    None | Some(Value::Null) => 1.0f32,
                    Some(v) => {
                        let c = v
                            .as_f64()
                            .ok_or_else(|| anyhow!("word confidence must be a number"))?;
                        ensure!(
                            c.is_finite() && (0.0..=1.0).contains(&c),
                            "word confidence out of range"
                        );
                        c as f32
                    }
                };
                let clamped_start = w_start.clamp(start_ns, window_end_ns);
                let clamped_end = w_end.clamp(clamped_start, window_end_ns);
                words.push(Word {
                    text: w_text.into(),
                    start_ns: clamped_start,
                    end_ns: clamped_end,
                    confidence,
                });
            }
            Ok(Transcript::from_words(words))
        }
    }
}

/// Validate native recognizer output so native and external adapters share output guarantees.
pub fn validate_native_transcript(transcript: &Transcript) -> Result<()> {
    ensure!(
        transcript.words.len() <= MAX_WORDS && transcript.text.len() <= MAX_TEXT_BYTES,
        "Native recognizer exceeded transcript bounds"
    );
    for w in &transcript.words {
        ensure!(
            w.text.len() <= MAX_WORD_BYTES
                && w.confidence.is_finite()
                && w.end_ns >= w.start_ns,
            "Native recognizer produced invalid word"
        );
    }
    Ok(())
}

/// Route one transcription window through the runtime-selected engine package or native provider.
///
/// Guarantees:
/// - External engine runs only when `runtime.active()` is true.
/// - Validated streaming partial chunks are forwarded to `on_partial` when `stream_partials` is true.
/// - Invalid external outputs trigger `runtime.invalidate` with a generic reason.
/// - Cancellation (`cancelled()`) aborts without fallback and without invalidation.
/// - Non-cancel external failures fall back to `native` so transcripts are never dropped.
/// - Registered `"parakeet"` builtin profiles run `native` in-process with validated local defaults.
#[allow(clippy::too_many_arguments)]
pub fn transcribe_with_runtime<R: Recognizer + ?Sized>(
    runtime: &dyn EngineRuntime,
    native: &mut R,
    audio: &[f32],
    start_ns: u64,
    mode: TranscriptionMode,
    stream_partials: bool,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
    on_partial: &mut dyn FnMut(Transcript),
) -> Result<TranscribeOutcome> {
    if cancelled() {
        return Err(anyhow!("transcription cancelled"));
    }
    if audio.is_empty() {
        return Ok(TranscribeOutcome {
            transcript: Transcript::from_words(vec![]),
            model_label: BUILTIN_TRANSCRIPTION_ID.into(),
            onset_snap: true,
        });
    }

    if runtime.active() {
        let model_label = runtime.current();
        let req = build_request(audio, start_ns, mode, stream_partials)?;
        let mut chunk_count = 0usize;
        let mut invalid_chunk = false;
        let mut chunk_cb = |chunk_val: Value| -> Result<()> {
            if cancelled() {
                return Err(anyhow!("transcription cancelled"));
            }
            chunk_count += 1;
            if chunk_count > MAX_STREAM_CHUNKS {
                invalid_chunk = true;
                return Err(anyhow!("stream chunk limit exceeded"));
            }
            match validate_transcript(&chunk_val, start_ns, audio.len(), true) {
                Ok(partial) => {
                    if stream_partials {
                        on_partial(partial);
                    }
                    if cancelled() {
                        return Err(anyhow!("transcription cancelled"));
                    }
                    Ok(())
                }
                Err(e) => {
                    invalid_chunk = true;
                    Err(e)
                }
            }
        };

        let response = runtime.request(req, timeout, cancelled, &mut chunk_cb);
        if cancelled() {
            return Err(anyhow!("transcription cancelled"));
        }
        match response {
            Ok(final_val) => match validate_transcript(&final_val, start_ns, audio.len(), false) {
                Ok(transcript) => {
                    return Ok(TranscribeOutcome {
                        transcript,
                        model_label,
                        onset_snap: true,
                    });
                }
                Err(_) => {
                    runtime.invalidate(INVALID_OUTPUT_REASON);
                }
            },
            Err(_) => {
                if invalid_chunk {
                    runtime.invalidate(INVALID_OUTPUT_REASON);
                }
            }
        }
        // Non-cancel external failure: fall back immediately to native so no transcript is dropped.
        if cancelled() {
            return Err(anyhow!("transcription cancelled"));
        }
        let transcript = native.transcribe(audio, start_ns)?;
        validate_native_transcript(&transcript)?;
        return Ok(TranscribeOutcome {
            transcript,
            model_label: BUILTIN_TRANSCRIPTION_ID.into(),
            onset_snap: true,
        });
    }

    let defaults = match runtime.builtin() {
        None => BuiltinDefaults::default(),
        Some((provider, raw_defaults)) if provider == BUILTIN_TRANSCRIPTION_ID => {
            match parse_builtin_defaults(&raw_defaults) {
                Ok(defs) => defs,
                Err(_) => {
                    runtime.invalidate(INVALID_DEFAULTS_REASON);
                    BuiltinDefaults::default()
                }
            }
        }
        Some(_) => {
            runtime.invalidate(UNKNOWN_BUILTIN_REASON);
            BuiltinDefaults::default()
        }
    };

    if cancelled() {
        return Err(anyhow!("transcription cancelled"));
    }
    let mut transcript = native.transcribe(audio, start_ns)?;
    validate_native_transcript(&transcript)?;
    if defaults.min_confidence > 0.0 {
        let kept: Vec<Word> = transcript
            .words
            .into_iter()
            .filter(|w| w.confidence >= defaults.min_confidence)
            .collect();
        transcript = Transcript::from_words(kept);
    }
    Ok(TranscribeOutcome {
        transcript,
        model_label: BUILTIN_TRANSCRIPTION_ID.into(),
        onset_snap: defaults.onset_snap,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AudioChunk, ListenConfig, ListenEngine, ListenEvent, PartialPolicy, SpeechDetector, TurnDetector};
    use crate::onnx::VadState;
    use std::sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    };

    struct TempRoot(std::path::PathBuf);
    impl TempRoot {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "heimdall-listen-{tag}-{}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct ManagerRuntime(Arc<heimdall_engines::EngineManager>);
    impl EngineRuntime for ManagerRuntime {
        fn active(&self) -> bool {
            self.0.active(heimdall_engines::Capability::Transcription)
        }
        fn current(&self) -> String {
            self.0.current(heimdall_engines::Capability::Transcription)
        }
        fn builtin(&self) -> Option<(String, Value)> {
            self.0.builtin(heimdall_engines::Capability::Transcription)
        }
        fn request(
            &self,
            data: Value,
            timeout: Duration,
            cancelled: &dyn Fn() -> bool,
            chunk: &mut dyn FnMut(Value) -> Result<()>,
        ) -> Result<Value> {
            self.0.request(
                heimdall_engines::Capability::Transcription,
                data,
                timeout,
                cancelled,
                chunk,
            )
        }
        fn invalidate(&self, reason: &str) {
            self.0
                .invalidate(heimdall_engines::Capability::Transcription, reason);
        }
    }

    struct CountingNative {
        calls: usize,
        reply: &'static str,
    }
    impl Recognizer for CountingNative {
        fn transcribe(&mut self, audio: &[f32], start_ns: u64) -> Result<Transcript> {
            self.calls += 1;
            let end = start_ns + (audio.len() as u64 * NS_PER_SAMPLE).max(1);
            Ok(Transcript::from_words(vec![Word {
                text: self.reply.into(),
                start_ns,
                end_ns: end,
                confidence: 0.9,
            }]))
        }
    }

    #[derive(Clone)]
    enum StubReply {
        Ok { chunks: Vec<Value>, final_val: Value },
        TransportErr(&'static str),
        CancelDuringRequest,
    }

    struct StubRuntime {
        active: AtomicBool,
        current: Mutex<String>,
        builtin: Mutex<Option<(String, Value)>>,
        reply: Mutex<StubReply>,
        requests: Mutex<Vec<Value>>,
        invalidations: Mutex<Vec<String>>,
        cancel_trigger: Option<Arc<AtomicBool>>,
    }

    impl StubRuntime {
        fn external(id: &str, reply: StubReply) -> Arc<Self> {
            Arc::new(Self {
                active: AtomicBool::new(true),
                current: Mutex::new(format!("pkg:{id}")),
                builtin: Mutex::new(None),
                reply: Mutex::new(reply),
                requests: Mutex::new(vec![]),
                invalidations: Mutex::new(vec![]),
                cancel_trigger: None,
            })
        }
        fn builtin_profile(provider: &str, defaults: Value) -> Arc<Self> {
            Arc::new(Self {
                active: AtomicBool::new(false),
                current: Mutex::new("pkg:profile.test".into()),
                builtin: Mutex::new(Some((provider.into(), defaults))),
                reply: Mutex::new(StubReply::TransportErr("unused")),
                requests: Mutex::new(vec![]),
                invalidations: Mutex::new(vec![]),
                cancel_trigger: None,
            })
        }
    }

    impl EngineRuntime for StubRuntime {
        fn active(&self) -> bool {
            self.active.load(Ordering::Acquire)
        }
        fn current(&self) -> String {
            self.current.lock().unwrap().clone()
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
            self.requests.lock().unwrap().push(data);
            let reply = self.reply.lock().unwrap().clone();
            match reply {
                StubReply::Ok { chunks, final_val } => {
                    for c in chunks {
                        if cancelled() {
                            return Err(anyhow!("cancelled"));
                        }
                        chunk(c)?;
                    }
                    Ok(final_val)
                }
                StubReply::TransportErr(msg) => Err(anyhow!("{msg}")),
                StubReply::CancelDuringRequest => {
                    if let Some(flag) = &self.cancel_trigger {
                        flag.store(true, Ordering::Release);
                    }
                    Err(anyhow!("cancelled"))
                }
            }
        }
        fn invalidate(&self, reason: &str) {
            self.invalidations.lock().unwrap().push(reason.into());
            self.active.store(false, Ordering::Release);
        }
    }

    struct StubVad;
    impl SpeechDetector for StubVad {
        fn probability(&mut self, a: &[f32; 512], _: &mut VadState) -> Result<f32> {
            Ok(if a[0].abs() > 0.5 { 0.9 } else { 0.0 })
        }
    }
    struct StubTurn;
    impl TurnDetector for StubTurn {
        fn probability(&mut self, _: &[f32]) -> Result<f32> {
            Ok(0.9)
        }
    }

    #[test]
    fn pcm_encoding_is_signed_16bit_le_and_rejects_non_finite() {
        let b64 = encode_pcm_i16_le_b64(&[0.0, 1.0, -1.0, 0.5]).unwrap();
        let raw = base64::engine::general_purpose::STANDARD.decode(&b64).unwrap();
        let samples: Vec<i16> = raw
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(samples, vec![0, 32767, -32767, 16384]);
        assert!(encode_pcm_i16_le_b64(&[f32::NAN]).is_err());
        assert!(encode_pcm_i16_le_b64(&[f32::INFINITY]).is_err());
    }

    #[test]
    fn request_payload_excludes_private_metadata() {
        let req = build_request(&[0.25; 160], 1_000_000, TranscriptionMode::Final, true).unwrap();
        let obj = req.as_object().unwrap();
        let mut keys: Vec<&str> = obj.keys().map(|k| k.as_str()).collect();
        keys.sort();
        assert_eq!(keys, vec!["mode", "pcm_b64", "sample_rate", "start_ns", "stream_partials"]);
        assert_eq!(obj["sample_rate"], 16_000);
        assert_eq!(obj["mode"], "final");
    }

    #[test]
    fn streaming_partials_and_final_flow_through_live_engine() {
        let start = 1_000_000_000u64;
        let rt = StubRuntime::external(
            "demo.stt",
            StubReply::Ok {
                chunks: vec![json!({
                    "partial": true,
                    "text": "hel",
                    "words": [{"text": "hel", "start_ns": start, "end_ns": start + 100_000_000, "confidence": 0.85}]
                })],
                final_val: json!({
                    "final": true,
                    "text": "hello world",
                    "words": [
                        {"text": "hello", "start_ns": start, "end_ns": start + 150_000_000, "confidence": 0.96},
                        {"text": "world", "start_ns": start + 160_000_000, "end_ns": start + 300_000_000, "confidence": 0.94}
                    ]
                }),
            },
        );
        let native = CountingNative { calls: 0, reply: "native" };
        let mut engine = ListenEngine::new(native, StubVad, StubTurn, ListenConfig::default()).unwrap();
        engine.set_engine_runtime(rt.clone());
        engine.set_source_policy("mic:1", PartialPolicy::Responsive).unwrap();

        let mut all = vec![];
        for i in 0..20u64 {
            all.extend(
                engine
                    .push(AudioChunk {
                        source: "mic:1",
                        generation: 1,
                        host_time_ns: start + i * 32_000_000,
                        samples: &[0.9; 512],
                    })
                    .unwrap(),
            );
        }
        // Pause long enough to finish the turn.
        for i in 20..40u64 {
            all.extend(
                engine
                    .push(AudioChunk {
                        source: "mic:1",
                        generation: 1,
                        host_time_ns: start + i * 32_000_000,
                        samples: &[0.0; 512],
                    })
                    .unwrap(),
            );
        }
        assert!(all.iter().any(|e| matches!(e, ListenEvent::PartialTranscript { text, .. } if text == "hel")));
        assert!(all.iter().any(|e| matches!(e, ListenEvent::FinalUtterance { text, .. } if text == "hello world")));
        assert!(rt.invalidations.lock().unwrap().is_empty());
    }

    #[test]
    fn invalid_output_invalidates_and_falls_back_without_dropping_transcript() {
        let rt = StubRuntime::external(
            "bad.stt",
            StubReply::Ok {
                chunks: vec![],
                final_val: json!({
                    "text": "bad",
                    "words": [{"text": "bad", "start_ns": 100, "end_ns": 50, "confidence": 1.5}]
                }),
            },
        );
        let mut native = CountingNative { calls: 0, reply: "recovered" };
        let mut partials = vec![];
        let out = transcribe_with_runtime(
            rt.as_ref(),
            &mut native,
            &[0.5; 1600],
            1_000_000,
            TranscriptionMode::Final,
            true,
            DEFAULT_TIMEOUT,
            &|| false,
            &mut |p| partials.push(p),
        )
        .unwrap();
        assert_eq!(out.transcript.text, "recovered");
        assert_eq!(out.model_label, BUILTIN_TRANSCRIPTION_ID);
        assert_eq!(native.calls, 1);
        assert_eq!(rt.invalidations.lock().unwrap().as_slice(), &[INVALID_OUTPUT_REASON]);
    }

    #[test]
    fn transport_failure_falls_back_without_dropping_transcript_in_engine() {
        let rt = StubRuntime::external("crash.stt", StubReply::TransportErr("pipe closed"));
        let native = CountingNative { calls: 0, reply: "kept" };
        let mut engine = ListenEngine::new(native, StubVad, StubTurn, ListenConfig::default()).unwrap();
        engine.set_engine_runtime(rt.clone());
        let start = 1_000_000_000u64;
        let mut events = vec![];
        for i in 0..10u64 {
            events.extend(
                engine
                    .push(AudioChunk {
                        source: "mic:1",
                        generation: 1,
                        host_time_ns: start + i * 32_000_000,
                        samples: &[0.9; 512],
                    })
                    .unwrap(),
            );
        }
        events.extend(engine.flush_source("mic:1").unwrap());
        assert!(events.iter().any(|e| matches!(e, ListenEvent::FinalUtterance { text, .. } if text == "kept")));
        // Transport failures are handled by core; adapter only invalidates on invalid outputs.
        assert!(rt.invalidations.lock().unwrap().is_empty());
    }

    #[test]
    fn cancel_prevents_native_fallback_and_invalidation() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let rt = Arc::new(StubRuntime {
            active: AtomicBool::new(true),
            current: Mutex::new("pkg:slow.stt".into()),
            builtin: Mutex::new(None),
            reply: Mutex::new(StubReply::CancelDuringRequest),
            requests: Mutex::new(vec![]),
            invalidations: Mutex::new(vec![]),
            cancel_trigger: Some(cancelled.clone()),
        });
        let mut native = CountingNative { calls: 0, reply: "must-not-run" };
        let flag = cancelled.clone();
        let err = transcribe_with_runtime(
            rt.as_ref(),
            &mut native,
            &[0.2; 1600],
            1_000_000,
            TranscriptionMode::Final,
            false,
            DEFAULT_TIMEOUT,
            &move || flag.load(Ordering::Acquire),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(err.to_string().contains("cancelled"));
        assert_eq!(native.calls, 0, "cancel must never fall back to native");
        assert!(rt.invalidations.lock().unwrap().is_empty(), "cancel must never invalidate engine");
    }

    #[test]
    fn builtin_parakeet_profile_applies_validated_defaults_and_rejects_unknown_provider() {
        let rt = StubRuntime::builtin_profile(
            BUILTIN_TRANSCRIPTION_ID,
            json!({"onset_snap": false, "min_confidence": 0.95}),
        );
        let mut native = CountingNative { calls: 0, reply: "lowconf" };
        let out = transcribe_with_runtime(
            rt.as_ref(),
            &mut native,
            &[0.1; 1600],
            0,
            TranscriptionMode::Final,
            false,
            DEFAULT_TIMEOUT,
            &|| false,
            &mut |_| {},
        )
        .unwrap();
        assert!(!out.onset_snap);
        assert!(out.transcript.words.is_empty(), "min_confidence filter applied");
        assert_eq!(native.calls, 1);
        assert!(rt.invalidations.lock().unwrap().is_empty());

        let unknown = StubRuntime::builtin_profile("not-registered", json!({}));
        let mut native2 = CountingNative { calls: 0, reply: "safe" };
        let out2 = transcribe_with_runtime(
            unknown.as_ref(),
            &mut native2,
            &[0.1; 1600],
            0,
            TranscriptionMode::Final,
            false,
            DEFAULT_TIMEOUT,
            &|| false,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(out2.transcript.text, "safe");
        assert_eq!(unknown.invalidations.lock().unwrap().as_slice(), &[UNKNOWN_BUILTIN_REASON]);
    }

    #[test]
    fn transport_fixture_package_streams_validates_and_honors_cancellation() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../lab/engines-v1/transcription");
        let root = TempRoot::new("transport");
        let pkg = root.0.join("engines/transcription");
        std::fs::create_dir_all(pkg.join("bin")).unwrap();
        std::fs::copy(src.join("manifest.json"), pkg.join("manifest.json")).unwrap();
        std::fs::copy(src.join("bin/engine"), pkg.join("bin/engine")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(pkg.join("bin/engine"), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        let fixture: Value =
            serde_json::from_slice(&std::fs::read(src.join("fixture.json")).unwrap()).unwrap();

        let mgr = Arc::new(heimdall_engines::EngineManager::open(&root.0).unwrap());
        mgr.select(
            heimdall_engines::Capability::Transcription,
            "pkg:fixture.transcription",
            true,
        )
        .unwrap();
        assert!(mgr.active(heimdall_engines::Capability::Transcription));

        // 1. Raw fixture.json request matches expected_chunk and expected_result and validates.
        let req_data = fixture["sample_request"]["data"].clone();
        let start_ns = req_data["start_ns"].as_u64().unwrap();
        let pcm_bytes = base64::engine::general_purpose::STANDARD
            .decode(req_data["pcm_b64"].as_str().unwrap())
            .unwrap();
        let sample_count = pcm_bytes.len() / 2;
        let mut raw_chunks = vec![];
        let raw_final = mgr
            .request(
                heimdall_engines::Capability::Transcription,
                req_data,
                Duration::from_secs(5),
                &|| false,
                &mut |c| {
                    raw_chunks.push(c);
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(raw_chunks, vec![fixture["expected_chunk"]["data"].clone()]);
        assert_eq!(raw_final, fixture["expected_result"]["data"]);
        assert_eq!(
            validate_transcript(&raw_chunks[0], start_ns, sample_count, true)
                .unwrap()
                .text,
            "fixture"
        );
        assert_eq!(
            validate_transcript(&raw_final, start_ns, sample_count, false)
                .unwrap()
                .text,
            "fixture transcript"
        );

        // 2. End-to-end through transcribe_with_runtime with synthetic PCM.
        let rt = ManagerRuntime(mgr.clone());
        let mut native = CountingNative { calls: 0, reply: "native" };
        let mut partials = vec![];
        let out = transcribe_with_runtime(
            &rt,
            &mut native,
            &[0.5; 320],
            2_000_000_000,
            TranscriptionMode::Final,
            true,
            Duration::from_secs(5),
            &|| false,
            &mut |p| partials.push(p.text),
        )
        .unwrap();
        assert_eq!(partials, vec!["fixture"]);
        assert_eq!(out.transcript.text, "fixture transcript");
        assert_eq!(out.model_label, "pkg:fixture.transcription");
        assert_eq!(native.calls, 0);

        // 3. Mid-stream cancellation via real transport: no native fallback, session stays healthy.
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let check_flag = cancel_flag.clone();
        let flip_flag = cancel_flag.clone();
        let err = transcribe_with_runtime(
            &rt,
            &mut native,
            &[0.5; 320],
            3_000_000_000,
            TranscriptionMode::Final,
            true,
            Duration::from_secs(5),
            &move || check_flag.load(Ordering::Acquire),
            &mut move |_| {
                flip_flag.store(true, Ordering::Release);
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("cancelled"));
        assert_eq!(native.calls, 0);
        assert!(mgr.active(heimdall_engines::Capability::Transcription));

        // 4. Post-cancel request drains stale frame cleanly and handles silent synthetic PCM.
        let silent = transcribe_with_runtime(
            &rt,
            &mut native,
            &[0.0; 320],
            4_000_000_000,
            TranscriptionMode::Final,
            false,
            Duration::from_secs(5),
            &|| false,
            &mut |_| {},
        )
        .unwrap();
        assert!(silent.transcript.words.is_empty());
        assert_eq!(native.calls, 0);
    }
}
