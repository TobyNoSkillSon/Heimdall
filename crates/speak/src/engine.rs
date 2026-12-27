//! Speech capability adapter for Heimdall engine packages v1 (`docs/engines/speech.md`).
//!
//! Bridges `heimdall_engines` (`Capability::Speech`) to `speak` and `app`:
//! - Real external speech wrapper over v1 NDJSON (`pcm_b64` mono signed 16-bit LE + `sample_rate`),
//!   resampled to 44.1 kHz and time-stretched with WSOLA chunk by chunk as audio arrives.
//! - Strict validation with generic-only invalidation (`heimdall_engines::invalidate`), immediate
//!   cancellation without fallback, and fallback to legacy speech ONLY before the first audio packet
//!   is emitted (never duplicate audio after streaming begins).
//! - First-party `phonon` and `drama3` builtin profile configuration (including Jarvis defaults,
//!   local reference files, and sample text outside app code, with no private samples in source
//!   control).

use std::cell::Cell;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::Engine as _;
use heimdall_engines::Capability;
use serde_json::{Map, Value, json};

use crate::voice::{PLAYBACK_RATE, Resampler};
use crate::{Audio, SpeechPacket, Synthesizer};

/// First-party builtin provider IDs registered by the app under `Capability::Speech`.
pub const BUILTIN_PHONON: &str = "phonon";
pub const BUILTIN_DRAMA3: &str = "drama3";
pub const BUILTIN_POKKA_MINI: &str = "pokka-mini";
pub const BUILTIN_POKKA_FULL: &str = "pokka-full";

/// Default per-sentence timeout for an external speech engine request.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(45);

/// Valid sample-rate bounds for external speech PCM output (Hz).
pub const MIN_SAMPLE_RATE: u32 = 8_000;
pub const MAX_SAMPLE_RATE: u32 = 192_000;

/// Maximum decoded PCM bytes per single chunk frame (2 MiB decoded ≈ 2.79 MB base64,
/// safely inside `heimdall-engines`'s 4 MiB NDJSON frame limit).
pub const MAX_CHUNK_PCM_BYTES: usize = 2 * 1024 * 1024;
/// Upper bound on base64 string length for one chunk before decoding.
pub const MAX_CHUNK_B64_LEN: usize = (MAX_CHUNK_PCM_BYTES / 3 + 2) * 4;
/// Maximum total duration of one synthesized sentence (seconds).
pub const MAX_SENTENCE_SECONDS: f64 = 60.0;
/// Maximum length of an external reference transcript loaded from a local file (bytes).
pub const MAX_REFERENCE_TRANSCRIPT_BYTES: usize = 4_096;
/// Maximum length of an externalized sample/preview text string (bytes).
pub const MAX_SAMPLE_TEXT_BYTES: usize = 512;

/// Generic invalidation reasons passed to `heimdall_engines::invalidate` (never raw text/paths).
pub const INVALID_OUTPUT: &str = "invalid speech output";
pub const INVALID_SAMPLE_RATE: &str = "invalid speech sample rate";
pub const EMPTY_OUTPUT: &str = "empty speech output";
pub const INVALID_PROFILE: &str = "invalid speech profile";

thread_local! {
    static FALLBACK_DEPTH: Cell<usize> = const { Cell::new(0) };
}

struct FallbackGuard;
impl Drop for FallbackGuard {
    fn drop(&mut self) {
        FALLBACK_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

/// True while the current thread is executing a legacy fallback after an external speech attempt.
pub fn in_fallback() -> bool {
    FALLBACK_DEPTH.with(|d| d.get() > 0)
}

/// Runs `f` with the re-entrancy fallback guard active so nested speech layers do not retry an
/// external engine that already failed on this sentence.
pub fn with_fallback_guard<R>(f: impl FnOnce() -> R) -> R {
    FALLBACK_DEPTH.with(|d| d.set(d.get().saturating_add(1)));
    let _guard = FallbackGuard;
    f()
}

/// Transport boundary over `heimdall_engines` so deterministic unit tests run without global state.
pub trait SpeechTransport {
    fn active(&self) -> bool;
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

/// Live process-wide transport backed by `heimdall_engines` (`Capability::Speech`).
#[derive(Clone, Copy, Debug, Default)]
pub struct GlobalTransport;

impl SpeechTransport for GlobalTransport {
    fn active(&self) -> bool {
        heimdall_engines::active(Capability::Speech)
    }

    fn builtin(&self) -> Option<(String, Value)> {
        heimdall_engines::builtin(Capability::Speech)
    }

    fn request(
        &self,
        data: Value,
        timeout: Duration,
        cancelled: &dyn Fn() -> bool,
        chunk: &mut dyn FnMut(Value) -> Result<()>,
    ) -> Result<Value> {
        heimdall_engines::request(Capability::Speech, data, timeout, cancelled, chunk)
    }

    fn invalidate(&self, reason: &str) {
        heimdall_engines::invalidate(Capability::Speech, reason);
    }
}

impl SpeechTransport for heimdall_engines::EngineManager {
    fn active(&self) -> bool {
        self.active(Capability::Speech)
    }

    fn builtin(&self) -> Option<(String, Value)> {
        self.builtin(Capability::Speech)
    }

    fn request(
        &self,
        data: Value,
        timeout: Duration,
        cancelled: &dyn Fn() -> bool,
        chunk: &mut dyn FnMut(Value) -> Result<()>,
    ) -> Result<Value> {
        self.request(Capability::Speech, data, timeout, cancelled, chunk)
    }

    fn invalidate(&self, reason: &str) {
        self.invalidate(Capability::Speech, reason);
    }
}

impl<T: SpeechTransport + ?Sized> SpeechTransport for &T {
    fn active(&self) -> bool {
        (**self).active()
    }

    fn builtin(&self) -> Option<(String, Value)> {
        (**self).builtin()
    }

    fn request(
        &self,
        data: Value,
        timeout: Duration,
        cancelled: &dyn Fn() -> bool,
        chunk: &mut dyn FnMut(Value) -> Result<()>,
    ) -> Result<Value> {
        (**self).request(data, timeout, cancelled, chunk)
    }

    fn invalidate(&self, reason: &str) {
        (**self).invalidate(reason);
    }
}

/// Registers first-party speech builtin provider IDs (`phonon`, `pokka-mini`, `pokka-full`, `drama3`) with `heimdall_engines`.
pub fn register_builtins() {
    heimdall_engines::register_builtin(Capability::Speech, BUILTIN_PHONON);
    heimdall_engines::register_builtin(Capability::Speech, BUILTIN_POKKA_MINI);
    heimdall_engines::register_builtin(Capability::Speech, BUILTIN_POKKA_FULL);
    #[cfg(not(feature = "public"))]
    heimdall_engines::register_builtin(Capability::Speech, BUILTIN_DRAMA3);
}

/// True when an external (non-builtin) speech engine package is active.
pub fn active() -> bool {
    GlobalTransport.active()
}

/// Current selected speech engine option ID (`"legacy"` or `"pkg:<id>"`).
pub fn current() -> String {
    heimdall_engines::current(Capability::Speech)
}

/// Current speech engine state (`"ready"`, `"switching"`, or `"fallback"`).
pub fn state() -> &'static str {
    heimdall_engines::state(Capability::Speech)
}

/// Safe display label for the currently selected non-legacy speech engine package, if any.
pub fn active_label() -> Option<String> {
    let cur = current();
    if cur.is_empty() || cur == "legacy" {
        return None;
    }
    heimdall_engines::options(Capability::Speech, true)
        .into_iter()
        .find(|(id, _)| id == &cur)
        .map(|(_, label)| label)
}

/// Invalidates the active global speech engine with a generic safe reason.
pub fn invalidate_global(reason: &str) {
    GlobalTransport.invalidate(reason);
}

// -------------------------------------------------------------------------------------------------
// First-party builtin profiles (`phonon` and `drama3`) and externalized Jarvis configuration.

/// Parsed configuration for a first-party `phonon` builtin profile manifest.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PhononBuiltinConfig {
    /// Optional Phonon S preset name (e.g. `"Edwin"`, `"Hadley"`, `"Zoey"`).
    pub preset: Option<String>,
    /// Optional sample/preview text override.
    pub sample_text: Option<String>,
}

/// Optional sampling defaults for a first-party `drama3` builtin profile.
#[derive(Clone, Debug, PartialEq)]
pub struct Drama3SamplingConfig {
    pub temperature: Option<f32>,
    pub top_k: Option<i32>,
    pub top_p: Option<f32>,
}

/// Externalized local reference voice configuration for Drama 3 (e.g. Jarvis).
/// Paths stay local (never committed with private clips, never sent on the settings wire).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Drama3ReferenceConfig {
    /// Logical voice key (e.g. `"jarvis"`).
    pub key: String,
    /// Optional inline reference transcript text.
    pub transcript: Option<String>,
    /// Optional local path to reference transcript `.txt`.
    pub transcript_file: Option<PathBuf>,
    /// Optional local path to reference `.wav` audio.
    pub audio_file: Option<PathBuf>,
    /// Optional local path to pre-encoded `.codes.safetensors`.
    pub codes_file: Option<PathBuf>,
}

impl Drama3ReferenceConfig {
    /// True when this reference explicitly overrides the installed default files.
    pub fn has_custom_override(&self) -> bool {
        self.codes_file.is_some()
            || self.audio_file.is_some()
            || self.transcript_file.is_some()
            || self.transcript.is_some()
            || (!self.key.is_empty() && self.key != crate::drama3::VOICE)
    }

    /// Resolves and validates `codes_file` as a local regular file (no `..` traversal or symlink).
    pub fn resolve_codes_file(&self, assets: &Path) -> Result<Option<PathBuf>> {
        let Some(path) = &self.codes_file else {
            return Ok(None);
        };
        let resolved = resolve_local_regular_file(path, &[&assets.join("engine"), assets])
            .context("Drama 3 profile codes_file")?;
        Ok(Some(resolved))
    }

    /// Resolves and validates `audio_file` as a local regular file (no `..` traversal or symlink).
    pub fn resolve_audio_file(&self, assets: &Path) -> Result<Option<PathBuf>> {
        let Some(path) = &self.audio_file else {
            return Ok(None);
        };
        let resolved = resolve_local_regular_file(path, &[&assets.join("engine"), assets])
            .context("Drama 3 profile audio_file")?;
        Ok(Some(resolved))
    }

    /// Resolves the reference transcript (inline `transcript` or local `transcript_file`).
    pub fn resolve_transcript(&self, assets: &Path) -> Result<Option<String>> {
        if let Some(inline) = &self.transcript {
            let trimmed = inline.trim();
            ensure!(
                !trimmed.is_empty() && trimmed.len() <= MAX_REFERENCE_TRANSCRIPT_BYTES,
                "invalid Drama 3 profile transcript"
            );
            return Ok(Some(trimmed.to_owned()));
        }
        let Some(path) = &self.transcript_file else {
            return Ok(None);
        };
        let resolved = resolve_local_regular_file(path, &[&assets.join("engine"), assets])
            .context("Drama 3 profile transcript_file")?;
        let meta = std::fs::metadata(&resolved)?;
        ensure!(
            meta.len() <= MAX_REFERENCE_TRANSCRIPT_BYTES as u64,
            "Drama 3 profile transcript file too large"
        );
        let text = std::fs::read_to_string(&resolved).context("read Drama 3 profile transcript")?;
        let trimmed = text.trim();
        ensure!(!trimmed.is_empty(), "empty Drama 3 profile transcript");
        Ok(Some(trimmed.to_owned()))
    }

    /// Builds the Drama 3 worker's per-sentence voice reference object when custom codes +
    /// transcript are configured; returns `Ok(None)` when the installed default reference applies.
    pub fn resolve_worker_voice(&self, assets: &Path) -> Result<Option<Value>> {
        let codes = self.resolve_codes_file(assets)?;
        let transcript = self.resolve_transcript(assets)?;
        // Validate audio_file too if explicitly supplied, even though the Rust worker reads codes.
        let _ = self.resolve_audio_file(assets)?;
        match (codes, transcript) {
            (Some(codes), Some(transcript)) => {
                let key = if self.key.is_empty() {
                    crate::drama3::VOICE.to_owned()
                } else {
                    self.key.clone()
                };
                Ok(Some(json!({
                    "key": key,
                    "transcript": transcript,
                    "codes": codes,
                })))
            }
            (None, None) => Ok(None),
            _ => bail!("Drama 3 profile reference requires both codes_file and transcript"),
        }
    }
}

/// Externalized sample/preview configuration for Drama 3 (outside app code).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Drama3SampleConfig {
    pub text: Option<String>,
    pub direction: Option<String>,
    pub rate: Option<f32>,
}

/// Parsed configuration for a first-party `drama3` builtin profile manifest.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Drama3BuiltinConfig {
    pub voice: Option<String>,
    pub generator: Option<String>,
    pub direction: Option<String>,
    pub reference: Option<Drama3ReferenceConfig>,
    pub sample: Option<Drama3SampleConfig>,
    pub sampling: Option<Drama3SamplingConfig>,
    pub use_voice_bank: Option<bool>,
}

impl Drama3BuiltinConfig {
    /// Resolves `reference.codes_file` if configured.
    pub fn resolve_codes_file(&self, assets: &Path) -> Result<Option<PathBuf>> {
        match &self.reference {
            Some(r) => r.resolve_codes_file(assets),
            None => Ok(None),
        }
    }

    /// Whether Jarvis's pre-recorded voice bank clips match this profile.
    pub fn allows_voice_bank(&self) -> bool {
        if let Some(flag) = self.use_voice_bank {
            return flag;
        }
        let default_voice = self
            .voice
            .as_deref()
            .is_none_or(|v| v == crate::drama3::VOICE);
        let custom_ref = self
            .reference
            .as_ref()
            .is_some_and(Drama3ReferenceConfig::has_custom_override);
        default_voice && !custom_ref
    }
}

/// Active first-party builtin speech profile resolved from the shared engine catalog.
#[derive(Clone, Debug, PartialEq)]
pub enum BuiltinSpeech {
    Phonon(PhononBuiltinConfig),
    Drama3(Drama3BuiltinConfig),
}

impl BuiltinSpeech {
    /// Sample/preview text configured by the profile, if any.
    pub fn sample_text(&self) -> Option<&str> {
        match self {
            BuiltinSpeech::Phonon(cfg) => cfg.sample_text.as_deref(),
            BuiltinSpeech::Drama3(cfg) => cfg.sample.as_ref().and_then(|s| s.text.as_deref()),
        }
    }
}

/// Parses a builtin `(provider, defaults)` tuple returned by `heimdall_engines::builtin`.
pub fn parse_builtin(provider: &str, defaults: &Value) -> Result<BuiltinSpeech> {
    let obj = match defaults {
        Value::Null => None,
        Value::Object(map) => Some(map),
        _ => bail!("builtin defaults must be a JSON object"),
    };
    match provider {
        BUILTIN_PHONON => Ok(BuiltinSpeech::Phonon(parse_phonon_defaults(obj)?)),
        BUILTIN_DRAMA3 => Ok(BuiltinSpeech::Drama3(parse_drama3_defaults(obj)?)),
        _ => bail!("unsupported speech builtin provider"),
    }
}

/// Active first-party speech builtin from `transport`, invalidating with a generic reason if its
/// defaults are malformed.
pub fn active_builtin_with<T: SpeechTransport>(transport: &T) -> Option<BuiltinSpeech> {
    let (provider, defaults) = transport.builtin()?;
    match parse_builtin(&provider, &defaults) {
        Ok(parsed) => Some(parsed),
        Err(err) => {
            eprintln!("voice: invalid speech builtin profile: {err:#}");
            transport.invalidate(INVALID_PROFILE);
            None
        }
    }
}

/// Active first-party speech builtin from the process-wide `heimdall_engines` host.
pub fn active_builtin() -> Option<BuiltinSpeech> {
    active_builtin_with(&GlobalTransport)
}

/// Active `phonon` builtin profile config, if a `phonon` builtin is currently selected.
pub fn phonon_builtin_config() -> Option<PhononBuiltinConfig> {
    match active_builtin() {
        Some(BuiltinSpeech::Phonon(cfg)) => Some(cfg),
        _ => None,
    }
}

/// Active `drama3` builtin profile config, if a `drama3` builtin is currently selected.
pub fn drama3_builtin_config() -> Option<Drama3BuiltinConfig> {
    match active_builtin() {
        Some(BuiltinSpeech::Drama3(cfg)) => Some(cfg),
        _ => None,
    }
}

/// Sample/preview text from the active speech builtin profile, if configured outside app code.
pub fn active_sample_text() -> Option<String> {
    active_builtin().and_then(|b| b.sample_text().map(str::to_owned))
}

fn parse_phonon_defaults(obj: Option<&Map<String, Value>>) -> Result<PhononBuiltinConfig> {
    let Some(map) = obj else {
        return Ok(PhononBuiltinConfig::default());
    };
    let preset = optional_safe_name(map, "preset")?
        .or(optional_safe_name(map, "voice")?);
    let sample_text = match map.get("sample") {
        Some(Value::Object(sample)) => optional_sample_text(sample, "text")?,
        Some(Value::Null) | None => optional_sample_text(map, "sample_text")?,
        Some(_) => bail!("invalid phonon sample configuration"),
    };
    Ok(PhononBuiltinConfig { preset, sample_text })
}

fn parse_drama3_defaults(obj: Option<&Map<String, Value>>) -> Result<Drama3BuiltinConfig> {
    let Some(map) = obj else {
        return Ok(Drama3BuiltinConfig::default());
    };
    let voice = optional_safe_id(map, "voice")?;
    let generator = optional_safe_id(map, "generator")?;
    let direction = optional_direction(map, "direction")?;
    let use_voice_bank = match map.get("use_voice_bank") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => bail!("invalid use_voice_bank flag"),
    };
    let reference = match map.get("reference") {
        None | Some(Value::Null) => None,
        Some(Value::Object(r)) => Some(parse_drama3_reference(r)?),
        Some(_) => bail!("invalid drama3 reference configuration"),
    };
    let sample = match map.get("sample") {
        None | Some(Value::Null) => None,
        Some(Value::Object(s)) => Some(parse_drama3_sample(s)?),
        Some(_) => bail!("invalid drama3 sample configuration"),
    };
    let sampling = match map.get("sampling") {
        None | Some(Value::Null) => None,
        Some(Value::Object(s)) => Some(parse_drama3_sampling(s)?),
        Some(_) => bail!("invalid drama3 sampling configuration"),
    };
    Ok(Drama3BuiltinConfig {
        voice,
        generator,
        direction,
        reference,
        sample,
        sampling,
        use_voice_bank,
    })
}

fn parse_drama3_reference(map: &Map<String, Value>) -> Result<Drama3ReferenceConfig> {
    let key = optional_safe_id(map, "key")?.unwrap_or_else(|| crate::drama3::VOICE.to_owned());
    let transcript = match map.get("transcript") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            ensure!(
                !trimmed.is_empty() && trimmed.len() <= MAX_REFERENCE_TRANSCRIPT_BYTES,
                "invalid reference transcript"
            );
            Some(trimmed.to_owned())
        }
        Some(_) => bail!("invalid reference transcript type"),
    };
    let transcript_file = optional_safe_path(map, "transcript_file")?;
    let audio_file = optional_safe_path(map, "audio_file")?;
    let codes_file = optional_safe_path(map, "codes_file")?;
    Ok(Drama3ReferenceConfig {
        key,
        transcript,
        transcript_file,
        audio_file,
        codes_file,
    })
}

fn parse_drama3_sample(map: &Map<String, Value>) -> Result<Drama3SampleConfig> {
    let text = optional_sample_text(map, "text")?;
    let direction = optional_direction(map, "direction")?;
    let rate = match map.get("rate") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let r = v.as_f64().context("invalid sample rate")? as f32;
            ensure!(r.is_finite() && (0.5..=2.5).contains(&r), "sample rate out of range");
            Some(r)
        }
    };
    Ok(Drama3SampleConfig { text, direction, rate })
}

fn parse_drama3_sampling(map: &Map<String, Value>) -> Result<Drama3SamplingConfig> {
    let temperature = match map.get("temperature") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let t = v.as_f64().context("invalid temperature")? as f32;
            ensure!(t.is_finite() && t > 0.0 && t <= 5.0, "temperature out of range");
            Some(t)
        }
    };
    let top_k = match map.get("top_k") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let k = v.as_i64().context("invalid top_k")?;
            ensure!((1..=4096).contains(&k), "top_k out of range");
            Some(k as i32)
        }
    };
    let top_p = match map.get("top_p") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let p = v.as_f64().context("invalid top_p")? as f32;
            ensure!(p.is_finite() && p > 0.0 && p <= 1.0, "top_p out of range");
            Some(p)
        }
    };
    Ok(Drama3SamplingConfig {
        temperature,
        top_k,
        top_p,
    })
}

fn optional_safe_name(map: &Map<String, Value>, key: &str) -> Result<Option<String>> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            ensure!(
                !trimmed.is_empty()
                    && trimmed.len() <= 64
                    && !trimmed.contains(['/', '\\', '\0'])
                    && !trimmed.chars().any(char::is_control),
                "invalid {key}"
            );
            Ok(Some(trimmed.to_owned()))
        }
        Some(_) => bail!("invalid {key} type"),
    }
}

fn optional_safe_id(map: &Map<String, Value>, key: &str) -> Result<Option<String>> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            ensure!(
                !s.is_empty()
                    && s.len() <= 64
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'/'))
                    && !s.contains(".."),
                "invalid {key}"
            );
            Ok(Some(s.clone()))
        }
        Some(_) => bail!("invalid {key} type"),
    }
}

fn optional_direction(map: &Map<String, Value>, key: &str) -> Result<Option<String>> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            ensure!(crate::drama3::valid_direction(trimmed), "invalid {key}");
            Ok(Some(trimmed.to_owned()))
        }
        Some(_) => bail!("invalid {key} type"),
    }
}

fn optional_sample_text(map: &Map<String, Value>, key: &str) -> Result<Option<String>> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            ensure!(
                !trimmed.is_empty()
                    && trimmed.len() <= MAX_SAMPLE_TEXT_BYTES
                    && !trimmed.chars().any(char::is_control),
                "invalid {key}"
            );
            Ok(Some(trimmed.to_owned()))
        }
        Some(_) => bail!("invalid {key} type"),
    }
}

fn optional_safe_path(map: &Map<String, Value>, key: &str) -> Result<Option<PathBuf>> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            ensure!(
                trimmed.len() <= 1024 && !trimmed.contains('\0'),
                "invalid {key}"
            );
            let path = PathBuf::from(trimmed);
            ensure!(
                !path.components().any(|c| matches!(c, Component::ParentDir)),
                "path traversal not allowed in {key}"
            );
            Ok(Some(path))
        }
        Some(_) => bail!("invalid {key} type"),
    }
}

/// Resolves a local regular file path, rejecting `..` traversal and symlink leaf files.
pub fn resolve_local_regular_file(path: &Path, base_dirs: &[&Path]) -> Result<PathBuf> {
    ensure!(
        !path.components().any(|c| matches!(c, Component::ParentDir)),
        "path traversal rejected"
    );
    let candidates: Vec<PathBuf> = if path.is_absolute() {
        vec![path.to_path_buf()]
    } else {
        base_dirs.iter().map(|b| b.join(path)).collect()
    };
    for candidate in candidates {
        let Ok(meta) = std::fs::symlink_metadata(&candidate) else {
            continue;
        };
        ensure!(
            !meta.file_type().is_symlink(),
            "symlink file rejected"
        );
        ensure!(meta.file_type().is_file(), "regular file required");
        return Ok(candidate);
    }
    bail!("configured local file not found")
}

// -------------------------------------------------------------------------------------------------
// External speech wrapper: request encoding, streamed PCM decoding, validation, cancellation,
// and fallback without duplicate audio.

/// Safe voice settings sent in the external speech request `data.voice` object.
#[derive(Clone, Debug, PartialEq)]
pub struct VoiceSettings {
    /// Target playback speed multiplier (1.0 = natural).
    pub rate: f32,
    /// Optional safe voice ID hint.
    pub voice: Option<String>,
    /// Optional safe preset name hint.
    pub preset: Option<String>,
    /// Optional delivery direction hint.
    pub direction: Option<String>,
}

impl Default for VoiceSettings {
    fn default() -> Self {
        Self {
            rate: 1.0,
            voice: None,
            preset: None,
            direction: None,
        }
    }
}

impl VoiceSettings {
    pub fn with_rate(rate: f32) -> Self {
        Self {
            rate: crate::stretch::clamp_rate(rate),
            ..Self::default()
        }
    }
}

/// Builds the v1 external speech `request` payload (`text`, `language`, `voice`).
pub fn build_request(text: &str, language: &str, settings: &VoiceSettings) -> Result<Value> {
    ensure!(
        !text.trim().is_empty() && text.len() <= 32_768,
        "empty or excessive speech"
    );
    ensure!(
        (2..=16).contains(&language.len())
            && language
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b == b'-'),
        "invalid speech language"
    );
    let rate = crate::stretch::clamp_rate(settings.rate);
    let mut voice = Map::new();
    voice.insert("rate".into(), json!(rate));
    if let Some(id) = settings
        .voice
        .as_deref()
        .filter(|s| !s.is_empty() && s.len() <= 64 && !s.contains(['/', '\\', '\0']))
    {
        voice.insert("id".into(), json!(id));
    }
    if let Some(preset) = settings
        .preset
        .as_deref()
        .filter(|s| !s.is_empty() && s.len() <= 64 && !s.contains(['/', '\\', '\0']))
    {
        voice.insert("preset".into(), json!(preset));
    }
    if let Some(dir) = settings
        .direction
        .as_deref()
        .filter(|d| crate::drama3::valid_direction(d))
    {
        voice.insert("direction".into(), json!(dir));
    }
    Ok(json!({
        "text": text,
        "language": language,
        "voice": Value::Object(voice),
    }))
}

/// Validation failure carrying a generic safe invalidation reason plus a diagnostic detail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidationError {
    pub reason: &'static str,
    pub detail: String,
}

/// Decodes and validates a `chunk` or final `result` `data` object carrying mono s16le `pcm_b64`
/// and `sample_rate`.
pub fn decode_pcm_frame(
    frame: &Value,
    expected_rate: &mut Option<u32>,
    speed_applied: &mut Option<bool>,
    total_in_samples: &mut usize,
    is_final: bool,
) -> std::result::Result<Option<(Vec<f32>, u32)>, ValidationError> {
    let Some(obj) = frame.as_object() else {
        return Err(ValidationError {
            reason: INVALID_OUTPUT,
            detail: "speech frame data must be a JSON object".into(),
        });
    };

    if let Some(ch) = obj.get("channels").filter(|v| !v.is_null()) {
        if ch.as_u64() != Some(1) {
            return Err(ValidationError {
                reason: INVALID_OUTPUT,
                detail: "speech PCM must be mono (channels = 1)".into(),
            });
        }
    }

    for key in ["encoding", "format"] {
        if let Some(enc) = obj.get(key).filter(|v| !v.is_null()) {
            let valid = enc
                .as_str()
                .is_some_and(|s| matches!(s, "pcm_s16le" | "s16le"));
            if !valid {
                return Err(ValidationError {
                    reason: INVALID_OUTPUT,
                    detail: "speech PCM encoding must be pcm_s16le".into(),
                });
            }
        }
    }

    if let Some(applied) = obj.get("speed_applied").filter(|v| !v.is_null()) {
        let Some(flag) = applied.as_bool() else {
            return Err(ValidationError {
                reason: INVALID_OUTPUT,
                detail: "speed_applied must be a boolean".into(),
            });
        };
        if let Some(prev) = *speed_applied {
            if prev != flag {
                return Err(ValidationError {
                    reason: INVALID_OUTPUT,
                    detail: "speed_applied changed mid-sentence".into(),
                });
            }
        } else {
            *speed_applied = Some(flag);
        }
    }

    let rate_field = match obj.get("sample_rate") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let Some(rate_u64) = v.as_u64() else {
                return Err(ValidationError {
                    reason: INVALID_SAMPLE_RATE,
                    detail: "sample_rate must be a positive integer".into(),
                });
            };
            if rate_u64 < MIN_SAMPLE_RATE as u64 || rate_u64 > MAX_SAMPLE_RATE as u64 {
                return Err(ValidationError {
                    reason: INVALID_SAMPLE_RATE,
                    detail: format!("sample_rate {rate_u64} out of supported range"),
                });
            }
            let rate = rate_u64 as u32;
            if let Some(prev) = *expected_rate {
                if prev != rate {
                    return Err(ValidationError {
                        reason: INVALID_SAMPLE_RATE,
                        detail: format!("sample_rate changed mid-sentence ({prev} -> {rate})"),
                    });
                }
            } else {
                *expected_rate = Some(rate);
            }
            Some(rate)
        }
    };

    let b64 = match obj.get("pcm_b64") {
        None | Some(Value::Null) => {
            if is_final {
                return Ok(None);
            }
            return Err(ValidationError {
                reason: INVALID_OUTPUT,
                detail: "speech chunk missing pcm_b64".into(),
            });
        }
        Some(Value::String(s)) => {
            if s.is_empty() {
                if is_final {
                    return Ok(None);
                }
                return Err(ValidationError {
                    reason: INVALID_OUTPUT,
                    detail: "speech chunk has empty pcm_b64".into(),
                });
            }
            s.as_str()
        }
        Some(_) => {
            return Err(ValidationError {
                reason: INVALID_OUTPUT,
                detail: "pcm_b64 must be a string".into(),
            });
        }
    };

    if b64.len() > MAX_CHUNK_B64_LEN {
        return Err(ValidationError {
            reason: INVALID_OUTPUT,
            detail: "speech chunk pcm_b64 exceeds size limit".into(),
        });
    }

    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|_| ValidationError {
            reason: INVALID_OUTPUT,
            detail: "invalid base64 in pcm_b64".into(),
        })?;

    if bytes.is_empty() {
        if is_final {
            return Ok(None);
        }
        return Err(ValidationError {
            reason: INVALID_OUTPUT,
            detail: "speech chunk decoded to zero bytes".into(),
        });
    }
    if bytes.len() > MAX_CHUNK_PCM_BYTES {
        return Err(ValidationError {
            reason: INVALID_OUTPUT,
            detail: "speech chunk PCM exceeds byte limit".into(),
        });
    }
    if bytes.len() % 2 != 0 {
        return Err(ValidationError {
            reason: INVALID_OUTPUT,
            detail: "speech PCM byte length must be even (16-bit LE mono)".into(),
        });
    }

    let Some(rate) = rate_field.or(*expected_rate) else {
        return Err(ValidationError {
            reason: INVALID_SAMPLE_RATE,
            detail: "speech PCM frame missing sample_rate".into(),
        });
    };

    let samples: Vec<f32> = bytes
        .chunks_exact(2)
        .map(|pair| i16::from_le_bytes([pair[0], pair[1]]) as f32 / 32768.0)
        .collect();

    let next_total = total_in_samples.saturating_add(samples.len());
    if (next_total as f64 / rate as f64) > MAX_SENTENCE_SECONDS {
        return Err(ValidationError {
            reason: INVALID_OUTPUT,
            detail: "speech sentence exceeds maximum duration".into(),
        });
    }
    *total_in_samples = next_total;

    Ok(Some((samples, rate)))
}

/// Outcome of attempting one sentence through the external speech wrapper.
#[derive(Debug)]
pub enum ExternalError {
    /// External speech engine is not active; caller should bypass to legacy.
    Inactive,
    /// Request was cancelled; NEVER fall back and NEVER invalidate.
    Cancelled,
    /// Downstream playback/output rejected a packet; NEVER fall back and NEVER invalidate.
    Output(anyhow::Error),
    /// External engine failed BEFORE any audio packet was emitted; safe to fall back cleanly.
    BeforeAudio(anyhow::Error),
    /// External engine failed AFTER audio already started streaming; NEVER fall back (no duplicate audio).
    AfterAudio(anyhow::Error),
}

impl std::fmt::Display for ExternalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExternalError::Inactive => write!(f, "external speech engine inactive"),
            ExternalError::Cancelled => write!(f, "speech interrupted"),
            ExternalError::Output(e) => write!(f, "{e:#}"),
            ExternalError::BeforeAudio(e) => write!(f, "{e:#}"),
            ExternalError::AfterAudio(e) => write!(f, "{e:#}"),
        }
    }
}

impl std::error::Error for ExternalError {}

struct SentenceStream {
    started: Instant,
    target_rate: f32,
    expected_rate: Option<u32>,
    speed_applied: Option<bool>,
    total_in_samples: usize,
    resampler: Option<Resampler>,
    stretcher: Option<crate::stretch::Wsola>,
    announced: bool,
    emitted_audio: bool,
    played: Audio,
}

impl SentenceStream {
    fn new(target_rate: f32) -> Self {
        Self {
            started: Instant::now(),
            target_rate: crate::stretch::clamp_rate(target_rate),
            expected_rate: None,
            speed_applied: None,
            total_in_samples: 0,
            resampler: None,
            stretcher: None,
            announced: false,
            emitted_audio: false,
            played: Audio {
                samples: vec![],
                sample_rate: PLAYBACK_RATE,
                first_audio_ms: 0.0,
                synthesis_ms: 0.0,
            },
        }
    }

    fn emit_samples(
        &mut self,
        samples: Vec<f32>,
        written: &str,
        cancel: &dyn Fn() -> bool,
        emit: &mut dyn FnMut(SpeechPacket) -> Result<()>,
    ) -> std::result::Result<(), anyhow::Error> {
        if samples.is_empty() || cancel() {
            return Ok(());
        }
        if !self.announced {
            emit(SpeechPacket::Sentence(written.to_owned()))?;
            self.announced = true;
            self.played.first_audio_ms = self.started.elapsed().as_secs_f64() * 1000.0;
        }
        self.played.samples.extend_from_slice(&samples);
        self.emitted_audio = true;
        emit(SpeechPacket::Audio(Audio {
            samples,
            sample_rate: PLAYBACK_RATE,
            first_audio_ms: 0.0,
            synthesis_ms: 0.0,
        }))
    }

    fn push_pcm(
        &mut self,
        samples: &[f32],
        rate: u32,
        written: &str,
        cancel: &dyn Fn() -> bool,
        emit: &mut dyn FnMut(SpeechPacket) -> Result<()>,
    ) -> std::result::Result<(), anyhow::Error> {
        let resampler = self
            .resampler
            .get_or_insert_with(|| Resampler::new(rate, PLAYBACK_RATE));
        let effective_rate = if self.speed_applied.unwrap_or(false) {
            1.0
        } else {
            self.target_rate
        };
        let stretcher = self
            .stretcher
            .get_or_insert_with(|| crate::stretch::Wsola::new(effective_rate));
        let up = resampler.push(samples);
        let out = stretcher.push(&up);
        self.emit_samples(out, written, cancel, emit)
    }

    fn finish(
        &mut self,
        written: &str,
        cancel: &dyn Fn() -> bool,
        emit: &mut dyn FnMut(SpeechPacket) -> Result<()>,
    ) -> std::result::Result<(), anyhow::Error> {
        if let Some(stretcher) = self.stretcher.as_mut() {
            let tail = stretcher.finish();
            self.emit_samples(tail, written, cancel, emit)?;
        }
        self.played.synthesis_ms = self.started.elapsed().as_secs_f64() * 1000.0;
        Ok(())
    }
}

/// Streams one sentence through `transport`, resampling to 44.1 kHz and applying WSOLA speed
/// stretch as PCM chunks arrive.
pub fn stream_sentence_with<T: SpeechTransport>(
    transport: &T,
    written: &str,
    plain: &str,
    language: &str,
    settings: &VoiceSettings,
    timeout: Duration,
    cancel: &dyn Fn() -> bool,
    emit: &mut dyn FnMut(SpeechPacket) -> Result<()>,
) -> std::result::Result<Audio, ExternalError> {
    if !transport.active() {
        return Err(ExternalError::Inactive);
    }
    if cancel() {
        return Err(ExternalError::Cancelled);
    }
    let request_data = build_request(plain, language, settings).map_err(ExternalError::BeforeAudio)?;

    let mut stream = SentenceStream::new(settings.rate);
    let mut output_error: Option<anyhow::Error> = None;
    let mut validation_error: Option<ValidationError> = None;
    let stop_local = AtomicBool::new(false);
    let check_cancel = || cancel() || stop_local.load(Ordering::Acquire);

    let response = transport.request(request_data, timeout, &check_cancel, &mut |chunk| {
        if cancel() {
            bail!("speech interrupted");
        }
        if stop_local.load(Ordering::Acquire) {
            bail!("speech stream stopped");
        }
        match decode_pcm_frame(
            &chunk,
            &mut stream.expected_rate,
            &mut stream.speed_applied,
            &mut stream.total_in_samples,
            false,
        ) {
            Ok(Some((samples, rate))) => {
                if let Err(err) = stream.push_pcm(&samples, rate, written, cancel, emit) {
                    output_error = Some(err);
                    stop_local.store(true, Ordering::Release);
                    bail!("speech output failed");
                }
                Ok(())
            }
            Ok(None) => Ok(()),
            Err(verr) => {
                validation_error = Some(verr);
                stop_local.store(true, Ordering::Release);
                bail!("invalid speech chunk");
            }
        }
    });

    if let Some(err) = output_error {
        return Err(ExternalError::Output(err));
    }
    if cancel() {
        return Err(ExternalError::Cancelled);
    }
    if let Some(verr) = validation_error {
        transport.invalidate(verr.reason);
        let err = anyhow!(verr.detail);
        return Err(if stream.emitted_audio {
            ExternalError::AfterAudio(err)
        } else {
            ExternalError::BeforeAudio(err)
        });
    }

    let final_frame = match response {
        Ok(val) => val,
        Err(err) => {
            return Err(if stream.emitted_audio {
                ExternalError::AfterAudio(err)
            } else {
                ExternalError::BeforeAudio(err)
            });
        }
    };

    if cancel() {
        return Err(ExternalError::Cancelled);
    }

    match decode_pcm_frame(
        &final_frame,
        &mut stream.expected_rate,
        &mut stream.speed_applied,
        &mut stream.total_in_samples,
        true,
    ) {
        Ok(Some((samples, rate))) => {
            if let Err(err) = stream.push_pcm(&samples, rate, written, cancel, emit) {
                return Err(ExternalError::Output(err));
            }
        }
        Ok(None) => {}
        Err(verr) => {
            transport.invalidate(verr.reason);
            let err = anyhow!(verr.detail);
            return Err(if stream.emitted_audio {
                ExternalError::AfterAudio(err)
            } else {
                ExternalError::BeforeAudio(err)
            });
        }
    }

    if cancel() {
        return Err(ExternalError::Cancelled);
    }

    if stream.total_in_samples == 0 {
        transport.invalidate(EMPTY_OUTPUT);
        return Err(ExternalError::BeforeAudio(anyhow!(
            "external speech engine returned empty audio"
        )));
    }

    if let Err(err) = stream.finish(written, cancel, emit) {
        return Err(ExternalError::Output(err));
    }

    if cancel() {
        return Err(ExternalError::Cancelled);
    }

    if stream.played.samples.is_empty() {
        transport.invalidate(EMPTY_OUTPUT);
        return Err(ExternalError::BeforeAudio(anyhow!(
            "external speech engine produced no playable audio"
        )));
    }

    Ok(stream.played)
}

/// Streams one sentence through the process-wide external speech engine (`GlobalTransport`).
pub fn stream_sentence(
    written: &str,
    plain: &str,
    language: &str,
    settings: &VoiceSettings,
    timeout: Duration,
    cancel: &dyn Fn() -> bool,
    emit: &mut dyn FnMut(SpeechPacket) -> Result<()>,
) -> std::result::Result<Audio, ExternalError> {
    stream_sentence_with(
        &GlobalTransport,
        written,
        plain,
        language,
        settings,
        timeout,
        cancel,
        emit,
    )
}

/// Says a multi-sentence line through `transport` when active, falling back sentence by sentence
/// ONLY when an external sentence fails BEFORE its first audio packet is emitted.
///
/// Guarantees:
/// - Cancel stops immediately with no fallback.
/// - Downstream playback errors propagate immediately with no fallback.
/// - A failure AFTER audio started for a sentence stops that sentence without replaying it
///   (zero duplicate audio); any later sentences fall back if the external engine is no longer active.
pub fn stream_line_or_fallback_with<T, F>(
    transport: &T,
    written: &str,
    language: &str,
    settings: &VoiceSettings,
    timeout: Duration,
    cancel: &dyn Fn() -> bool,
    emit: &mut dyn FnMut(SpeechPacket) -> Result<()>,
    mut fallback_sentence: F,
) -> Result<Audio>
where
    T: SpeechTransport,
    F: FnMut(&str, &str, &dyn Fn() -> bool, &mut dyn FnMut(SpeechPacket) -> Result<()>) -> Result<Audio>,
{
    let mut all = Audio {
        samples: vec![],
        sample_rate: PLAYBACK_RATE,
        first_audio_ms: 0.0,
        synthesis_ms: 0.0,
    };
    let started = Instant::now();
    let mut force_fallback = false;

    for sentence in crate::drama3::display_sentences(written) {
        ensure!(!cancel(), "speech interrupted");
        let plain = crate::drama3::normalize(&sentence);
        if plain.is_empty() {
            continue;
        }
        let sentence_start = Instant::now();
        let audio = if !force_fallback && !in_fallback() && transport.active() {
            match stream_sentence_with(
                transport,
                &sentence,
                &plain,
                language,
                settings,
                timeout,
                cancel,
                emit,
            ) {
                Ok(audio) => Some(audio),
                Err(ExternalError::Cancelled) => bail!("speech interrupted"),
                Err(ExternalError::Output(err)) => return Err(err),
                Err(ExternalError::AfterAudio(err)) => {
                    eprintln!(
                        "voice: external speech engine stopped partway through \"{}\": {err:#}",
                        sentence.chars().take(160).collect::<String>()
                    );
                    if !transport.active() {
                        force_fallback = true;
                    }
                    None
                }
                Err(ExternalError::Inactive) => {
                    force_fallback = true;
                    Some(with_fallback_guard(|| {
                        fallback_sentence(&sentence, &plain, cancel, emit)
                    })?)
                }
                Err(ExternalError::BeforeAudio(err)) => {
                    eprintln!(
                        "voice: external speech engine failed before audio on \"{}\", falling back: {err:#}",
                        sentence.chars().take(160).collect::<String>()
                    );
                    if !transport.active() {
                        force_fallback = true;
                    }
                    Some(with_fallback_guard(|| {
                        fallback_sentence(&sentence, &plain, cancel, emit)
                    })?)
                }
            }
        } else {
            Some(with_fallback_guard(|| {
                fallback_sentence(&sentence, &plain, cancel, emit)
            })?)
        };

        if let Some(audio) = audio {
            if all.samples.is_empty() {
                all.sample_rate = audio.sample_rate;
                all.first_audio_ms =
                    audio.first_audio_ms + (sentence_start - started).as_secs_f64() * 1000.0;
            }
            all.samples.extend_from_slice(&audio.samples);
            all.synthesis_ms += audio.synthesis_ms;
        }
    }

    Ok(all)
}

/// Process-wide helper for `stream_line_or_fallback_with`.
pub fn stream_line_or_fallback<F>(
    written: &str,
    language: &str,
    settings: &VoiceSettings,
    timeout: Duration,
    cancel: &dyn Fn() -> bool,
    emit: &mut dyn FnMut(SpeechPacket) -> Result<()>,
    fallback_sentence: F,
) -> Result<Audio>
where
    F: FnMut(&str, &str, &dyn Fn() -> bool, &mut dyn FnMut(SpeechPacket) -> Result<()>) -> Result<Audio>,
{
    stream_line_or_fallback_with(
        &GlobalTransport,
        written,
        language,
        settings,
        timeout,
        cancel,
        emit,
        fallback_sentence,
    )
}

/// Buffered synthesis helper (no live playback callback) with fallback on pre-audio failure.
pub fn synthesize_or_fallback_with<T, F>(
    transport: &T,
    text: &str,
    language: &str,
    settings: &VoiceSettings,
    timeout: Duration,
    cancel: &dyn Fn() -> bool,
    mut fallback: F,
) -> Result<Audio>
where
    T: SpeechTransport,
    F: FnMut(&str, &str, &dyn Fn() -> bool) -> Result<Audio>,
{
    if in_fallback() || !transport.active() {
        return with_fallback_guard(|| fallback(text, language, cancel));
    }
    let plain = crate::drama3::normalize(text);
    ensure!(!plain.is_empty(), "no spoken text");
    match stream_sentence_with(
        transport,
        text,
        &plain,
        language,
        settings,
        timeout,
        cancel,
        &mut |_| Ok(()),
    ) {
        Ok(audio) => Ok(audio),
        Err(ExternalError::Cancelled) => bail!("speech interrupted"),
        Err(ExternalError::Output(err)) => Err(err),
        // Buffered: nothing has been played yet (emit is a no-op), so even a mid-stream failure falls back to
        // the whole text once, with no duplicate audio.
        Err(ExternalError::Inactive | ExternalError::BeforeAudio(_) | ExternalError::AfterAudio(_)) => {
            with_fallback_guard(|| fallback(text, language, cancel))
        }
    }
}

/// Process-wide buffered synthesis helper.
pub fn synthesize_or_fallback<F>(
    text: &str,
    language: &str,
    settings: &VoiceSettings,
    timeout: Duration,
    cancel: &dyn Fn() -> bool,
    fallback: F,
) -> Result<Audio>
where
    F: FnMut(&str, &str, &dyn Fn() -> bool) -> Result<Audio>,
{
    synthesize_or_fallback_with(
        &GlobalTransport,
        text,
        language,
        settings,
        timeout,
        cancel,
        fallback,
    )
}

/// `Synthesizer` wrapper that routes through an external speech engine when active and falls back
/// to `S` without duplicate audio.
pub struct ExternalSynthesizer<S, T = GlobalTransport> {
    fallback: S,
    transport: T,
    timeout: Duration,
}

impl<S> ExternalSynthesizer<S, GlobalTransport> {
    pub fn new(fallback: S) -> Self {
        Self::with_transport(fallback, GlobalTransport)
    }
}

impl<S, T> ExternalSynthesizer<S, T> {
    pub fn with_transport(fallback: S, transport: T) -> Self {
        Self {
            fallback,
            transport,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn inner(&self) -> &S {
        &self.fallback
    }

    pub fn inner_mut(&mut self) -> &mut S {
        &mut self.fallback
    }
}

impl<S: Synthesizer, T: SpeechTransport + Send + 'static> Synthesizer for ExternalSynthesizer<S, T> {
    fn pace(&self) -> f32 {
        self.fallback.pace()
    }

    fn gpu_heavy(&self) -> bool {
        if self.transport.active() {
            false
        } else {
            self.fallback.gpu_heavy()
        }
    }

    fn synthesize(&mut self, text: &str, lang: &str, cancel: &dyn Fn() -> bool) -> Result<Audio> {
        let settings = VoiceSettings::with_rate(self.fallback.pace());
        synthesize_or_fallback_with(
            &self.transport,
            text,
            lang,
            &settings,
            self.timeout,
            cancel,
            |t, l, c| self.fallback.synthesize(t, l, c),
        )
    }

    fn stream_packets(
        &mut self,
        text: &str,
        lang: &str,
        cancel: &dyn Fn() -> bool,
        emit: &mut dyn FnMut(SpeechPacket) -> Result<()>,
    ) -> Result<Audio> {
        if !self.transport.active() || in_fallback() {
            return self.fallback.stream_packets(text, lang, cancel, emit);
        }
        let written = crate::drama3::strip_tags(text);
        let settings = VoiceSettings::with_rate(self.fallback.pace());
        stream_line_or_fallback_with(
            &self.transport,
            &written,
            lang,
            &settings,
            self.timeout,
            cancel,
            emit,
            |sentence, _plain, c, emit| self.fallback.stream_packets(sentence, lang, c, emit),
        )
    }
}

#[cfg(test)]
#[path = "engine_tests.rs"]
mod tests;
