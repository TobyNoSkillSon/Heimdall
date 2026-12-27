//! Pokka 1.0 TTS (`bgub/pokka`, Apache-2.0): on-device multilingual neural TTS with
//! three-tier Apple Silicon execution (Tier 1 M5 Metal 4 NAX → Tier 2 M1–M4 Metal Q8 →
//! Tier 3 NEON CPU), cached startup self-test (`pokka_gate`), explicit language routing,
//! production text/number normalization, and streaming silence/tail trimming.
//!
//! Two drop-in voice packs:
//! - **Pokka Mini** (`models/pokka-mini-q8`): 15 languages (EN, FR, DE, ES, IT, PT, RU, AR,
//!   ZH, JA, KO, HI, CS, UK, FA — no Polish), 30 studio voices, ~162 MB. Fast default for
//!   English and core languages.
//! - **Pokka Full** (`models/pokka-q8`): 25 languages including Polish (PL, plus TR, ID, NL,
//!   VI, YUE, SV, UR, TH, BN), 40 studio voices, ~497 MB.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, anyhow, ensure};
use pokka_core::{GenParams, PokkaFrontend, PokkaModel, StreamSilenceTrimmer};
use regex::{Captures, Regex};
use serde::{Deserialize, Serialize};

use crate::pokka_gate::{self, CachedSelfTest, PokkaTier};

/// Bundled/downloaded folder names under `models/`.
pub const MINI_MODEL_DIR: &str = "pokka-mini-q8";
pub const FULL_MODEL_DIR: &str = "pokka-q8";
/// Default studio voice preset ID (CC0-1.0, `voices.json` `default_by_lang["en"]`).
pub const DEFAULT_VOICE: &str = "en-us-f";
/// Native Pokka Vocos output sample rate (Hz).
pub const SAMPLE_RATE: u32 = 24_000;
/// Maximum KV-cache capacity for Metal inference (fits long sentences comfortably without bloat).
const METAL_CAPACITY: usize = 768;
/// Max tokens per Pokka frontend chunk.
const MAX_CHUNK_TOKENS: usize = 120;
/// Short 5 ms half-cosine fade at chunk onset/tail (120 samples at 24 kHz).
const EDGE_FADE_SAMPLES: usize = 120;

/// Pokka Mini's 15 supported languages (no Polish).
pub const MINI_LANGUAGES: &[&str] = &[
    "en", "fr", "de", "es", "it", "pt", "ru", "ar", "zh", "ja", "ko", "hi", "cs", "uk", "fa",
];

/// Pokka Full's 25 supported languages (includes Polish).
pub const FULL_LANGUAGES: &[&str] = &[
    "en", "fr", "de", "es", "it", "pt", "ru", "ar", "zh", "ja", "ko", "hi", "cs", "uk", "fa",
    "tr", "id", "pl", "nl", "vi", "yue", "sv", "ur", "th", "bn",
];

/// Which Pokka drop-in voice pack is targeted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PokkaPack {
    Mini,
    Full,
}

impl PokkaPack {
    pub fn model_dir_name(self) -> &'static str {
        match self {
            PokkaPack::Mini => MINI_MODEL_DIR,
            PokkaPack::Full => FULL_MODEL_DIR,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            PokkaPack::Mini => "Pokka Mini",
            PokkaPack::Full => "Pokka Full",
        }
    }

    pub fn size_mb(self) -> u32 {
        match self {
            PokkaPack::Mini => 162,
            PokkaPack::Full => 497,
        }
    }

    pub fn voice_count(self) -> usize {
        match self {
            PokkaPack::Mini => 30,
            PokkaPack::Full => 40,
        }
    }

    pub fn languages(self) -> &'static [&'static str] {
        match self {
            PokkaPack::Mini => MINI_LANGUAGES,
            PokkaPack::Full => FULL_LANGUAGES,
        }
    }

    pub fn supports_language(self, lang: &str) -> bool {
        let primary = primary_lang_tag(lang);
        self.languages().contains(&primary)
    }

    /// Clear globally neutral badge for Setup and Settings describing language coverage.
    pub fn language_badge(self) -> &'static str {
        match self {
            PokkaPack::Mini => "15 languages · 30 voices",
            PokkaPack::Full => "25 languages · 40 voices",
        }
    }

    /// Compact summary line for Setup cards & voice-pack pickers.
    pub fn summary_badge(self) -> &'static str {
        match self {
            PokkaPack::Mini => "15 languages · 30 voices · ~162 MB",
            PokkaPack::Full => "25 languages · 40 voices · ~497 MB",
        }
    }

    pub fn default_voice(self) -> &'static str {
        DEFAULT_VOICE
    }

    pub fn is_installed(self, models_root: &Path) -> bool {
        let dir = models_root.join(self.model_dir_name());
        dir.join("config.json").is_file() && dir.join("model.safetensors").is_file()
    }
}

/// One studio voice preset parsed from `<model_dir>/voices/voices.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PokkaPreset {
    pub id: String,
    pub name: String,
    pub lang: String,
    pub variety: Option<String>,
    pub gender: Option<String>,
    pub license: Option<String>,
}

impl PokkaPreset {
    /// Human-readable group badge for menus/Setup (e.g. `"EN · US"`, `"PL"`, `"DE"`).
    pub fn language_badge(&self) -> String {
        if let Some(var) = &self.variety {
            if let Some((l, r)) = var.split_once('-') {
                return format!("{} · {}", l.to_ascii_uppercase(), r.to_ascii_uppercase());
            }
        }
        self.lang.to_ascii_uppercase()
    }
}

#[derive(Deserialize)]
struct RawVoicesFile {
    #[serde(default)]
    voices: Vec<RawVoiceEntry>,
}

#[derive(Deserialize)]
struct RawVoiceEntry {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    lang: Option<String>,
    #[serde(default)]
    variety: Option<String>,
    #[serde(default)]
    gender: Option<String>,
    #[serde(default)]
    license: Option<String>,
}

/// Read and validate the studio voice presets from `<model_dir>/voices/voices.json`.
pub fn presets(model_dir: &Path) -> Result<Vec<PokkaPreset>> {
    let path = model_dir.join("voices/voices.json");
    let raw: RawVoicesFile = serde_json::from_slice(
        &std::fs::read(&path).with_context(|| format!("read {}", path.display()))?,
    )
    .with_context(|| format!("parse {}", path.display()))?;
    ensure!(!raw.voices.is_empty(), "no Pokka voice presets in {}", path.display());
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::with_capacity(raw.voices.len());
    for v in raw.voices {
        ensure!(
            !v.id.is_empty()
                && v.id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "bad Pokka voice id {:?}",
            v.id
        );
        ensure!(seen.insert(v.id.clone()), "duplicate Pokka voice id {}", v.id);
        let lang = v.lang.unwrap_or_else(|| "en".into());
        let name = v.name.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| v.id.clone());
        out.push(PokkaPreset {
            id: v.id,
            name,
            lang,
            variety: v.variety,
            gender: v.gender,
            license: v.license,
        });
    }
    Ok(out)
}

fn primary_lang_tag(tag: &str) -> &str {
    tag.trim()
        .split(['-', '_'])
        .next()
        .unwrap_or("")
}

/// Resolve an explicit language code for Pokka synthesis — NEVER returns `"auto"`.
///
/// Priority:
/// 1. Explicit caller hint (if supported by `pack`).
/// 2. Polish detection (`crate::drama3::polish`) when `pack` supports `"pl"`.
/// 3. Script/stopword detector (`pokka_core::language::detect`) when supported by `pack`.
/// 4. Safe default `"en"`.
pub fn resolve_language(text: &str, hint: Option<&str>, pack: PokkaPack) -> &'static str {
    if let Some(h) = hint {
        let lower = primary_lang_tag(h).to_ascii_lowercase();
        if let Some(&supported) = pack.languages().iter().find(|&&l| l == lower) {
            return supported;
        }
    }
    if pack.supports_language("pl") && crate::drama3::polish(text) {
        return "pl";
    }
    if let Some(detected) = pokka_core::language::detect(text) {
        if let Some(&supported) = pack.languages().iter().find(|&&l| l == detected) {
            return supported;
        }
    }
    "en"
}

// ============================================================================
// Production text & number normalization (ear-test hygiene)
// ============================================================================

/// Pre-Pokka text & number normalization so version strings (`v2.4.1`), percentages
/// (`95%`, `12.5%`, `12,5%`), and Polish decimals/numbers read naturally instead of
/// `v2.four point one` or unexpanded digits.
pub fn normalize_for_pokka(text: &str, lang: &str) -> String {
    let mut s = text.trim().to_string();
    if s.is_empty() {
        return s;
    }

    let is_pl = primary_lang_tag(lang).eq_ignore_ascii_case("pl");

    // 1. Version strings: `v2.4.1`, `V1.0`, `2.4.1` (2+ dots or `v`-prefixed).
    static VER_V: OnceLock<Regex> = OnceLock::new();
    let ver_v = VER_V
        .get_or_init(|| Regex::new(r"\b[vV](\d+(?:\.\d+)+)\b").expect("version regex"));
    s = ver_v
        .replace_all(&s, |caps: &Captures| {
            let nums = &caps[1];
            let prefix = if is_pl { "wersja" } else { "version" };
            let sep = if is_pl { " kropka " } else { " point " };
            let parts: Vec<String> = nums
                .split('.')
                .map(|p| {
                    if is_pl {
                        pl_number_str(p)
                    } else {
                        en_digit_or_num(p)
                    }
                })
                .collect();
            format!("{prefix} {}", parts.join(sep))
        })
        .into_owned();

    static VER_MULTI_DOT: OnceLock<Regex> = OnceLock::new();
    let ver_multi = VER_MULTI_DOT
        .get_or_init(|| Regex::new(r"\b(\d+\.\d+\.\d+(?:\.\d+)*)\b").expect("semver regex"));
    s = ver_multi
        .replace_all(&s, |caps: &Captures| {
            let sep = if is_pl { " kropka " } else { " point " };
            caps[1]
                .split('.')
                .map(|p| {
                    if is_pl {
                        pl_number_str(p)
                    } else {
                        en_digit_or_num(p)
                    }
                })
                .collect::<Vec<_>>()
                .join(sep)
        })
        .into_owned();

    // 2. Percentages: `95%`, `12.5%`, `12,5%`.
    static PCT: OnceLock<Regex> = OnceLock::new();
    let pct = PCT.get_or_init(|| Regex::new(r"\b(\d+)(?:([.,])(\d+))?%").expect("pct regex"));
    s = pct
        .replace_all(&s, |caps: &Captures| {
            let whole = &caps[1];
            let frac = caps.get(3).map(|m| m.as_str());
            if is_pl {
                match frac {
                    Some(f) => format!(
                        "{} przecinek {} procent",
                        pl_number_str(whole),
                        pl_frac_str(f)
                    ),
                    None => format!("{} procent", pl_number_str(whole)),
                }
            } else {
                match frac {
                    Some(f) => format!("{whole} point {} percent", en_frac_digits(f)),
                    None => format!("{whole} percent"),
                }
            }
        })
        .into_owned();

    // 3. Polish decimals (`3,14`, `12.5`) and standalone integers when `lang == "pl"`.
    if is_pl {
        static PL_DEC: OnceLock<Regex> = OnceLock::new();
        let pl_dec =
            PL_DEC.get_or_init(|| Regex::new(r"\b(\d+)[.,](\d+)\b").expect("pl decimal regex"));
        s = pl_dec
            .replace_all(&s, |caps: &Captures| {
                format!(
                    "{} przecinek {}",
                    pl_number_str(&caps[1]),
                    pl_frac_str(&caps[2])
                )
            })
            .into_owned();

        static PL_INT: OnceLock<Regex> = OnceLock::new();
        let pl_int = PL_INT.get_or_init(|| Regex::new(r"\b(\d{1,6})\b").expect("pl int regex"));
        s = pl_int
            .replace_all(&s, |caps: &Captures| pl_number_str(&caps[1]))
            .into_owned();
    }

    // Collapse any double spaces introduced by expansions.
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn en_digit_or_num(p: &str) -> String {
    // Keep English digits cleanly separated so Pokka's EN normalizer reads `2 point 4 point 1`
    // naturally without merging into `v2.four`.
    p.to_string()
}

fn en_frac_digits(frac: &str) -> String {
    if frac.len() == 1 {
        return frac.to_string();
    }
    frac.chars()
        .map(|c| c.to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

fn pl_frac_str(frac: &str) -> String {
    if frac.starts_with('0') && frac.len() > 1 {
        return frac
            .chars()
            .map(|c| pl_small(c.to_digit(10).unwrap_or(0)).to_string())
            .collect::<Vec<_>>()
            .join(" ");
    }
    pl_number_str(frac)
}

fn pl_number_str(digits: &str) -> String {
    match digits.parse::<u32>() {
        Ok(n) if n <= 999_999 => pl_cardinal(n),
        _ => digits
            .chars()
            .map(|c| pl_small(c.to_digit(10).unwrap_or(0)).to_string())
            .collect::<Vec<_>>()
            .join(" "),
    }
}

fn pl_small(n: u32) -> &'static str {
    match n {
        0 => "zero",
        1 => "jeden",
        2 => "dwa",
        3 => "trzy",
        4 => "cztery",
        5 => "pięć",
        6 => "sześć",
        7 => "siedem",
        8 => "osiem",
        9 => "dziewięć",
        10 => "dziesięć",
        11 => "jedenaście",
        12 => "dwanaście",
        13 => "trzynaście",
        14 => "czternaście",
        15 => "piętnaście",
        16 => "szesnaście",
        17 => "siedemnaście",
        18 => "osiemnaście",
        19 => "dziewiętnaście",
        _ => "",
    }
}

fn pl_cardinal(n: u32) -> String {
    if n < 20 {
        return pl_small(n).to_string();
    }
    if n < 100 {
        let tens = match n / 10 {
            2 => "dwadzieścia",
            3 => "trzydzieści",
            4 => "czterdzieści",
            5 => "pięćdziesiąt",
            6 => "sześćdziesiąt",
            7 => "siedemdziesiąt",
            8 => "osiemdziesiąt",
            9 => "dziewięćdziesiąt",
            _ => "",
        };
        let rem = n % 10;
        return if rem == 0 {
            tens.to_string()
        } else {
            format!("{tens} {}", pl_small(rem))
        };
    }
    if n < 1000 {
        let hundreds = match n / 100 {
            1 => "sto",
            2 => "dwieście",
            3 => "trzysta",
            4 => "czterysta",
            5 => "pięćset",
            6 => "sześćset",
            7 => "siedemset",
            8 => "osiemset",
            9 => "dziewięćset",
            _ => "",
        };
        let rem = n % 100;
        return if rem == 0 {
            hundreds.to_string()
        } else {
            format!("{hundreds} {}", pl_cardinal(rem))
        };
    }
    let th = n / 1000;
    let rem = n % 1000;
    let th_word = if th == 1 {
        "tysiąc".to_string()
    } else {
        let last2 = th % 100;
        let last1 = th % 10;
        let suffix = if !(12..=14).contains(&last2) && (2..=4).contains(&last1) {
            "tysiące"
        } else {
            "tysięcy"
        };
        format!("{} {suffix}", pl_cardinal(th))
    };
    if rem == 0 {
        th_word
    } else {
        format!("{th_word} {}", pl_cardinal(rem))
    }
}

// ============================================================================
// Three-tier Pokka Runtime (`StreamingVoice`)
// ============================================================================

enum Backend {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    Metal {
        engine: pokka_core::MetalEngine,
        voices_registry: Option<pokka_core::config::VoicesRegistry>,
        preset_voices: HashMap<String, (usize, Vec<f32>)>,
    },
    Cpu(Box<PokkaModel>),
}

/// Diagnostic snapshot of how a loaded `Pokka` instance initialized.
#[derive(Clone, Debug)]
pub struct LoadInfo {
    pub pack: PokkaPack,
    pub tier: PokkaTier,
    pub device_name: String,
    pub tier_note: String,
    pub cache_hit: bool,
    pub self_test_ran: bool,
    pub self_test_ms: f64,
    pub self_test_rel_rms: f64,
}

/// Live Pokka TTS engine (one pack loaded, lazily created and released when unused).
pub struct Pokka {
    backend: Backend,
    frontend: PokkaFrontend,
    presets: Vec<PokkaPreset>,
    pack: PokkaPack,
    voice_id: String,
    language_override: Option<String>,
    info: LoadInfo,
    params: GenParams,
}

impl Drop for Pokka {
    fn drop(&mut self) {
        pokka_core::release_unused_heap();
    }
}

impl Pokka {
    /// Load a Pokka pack from `model_dir` using Heimdall's default cached self-test path.
    pub fn load(model_dir: &Path, pack: PokkaPack) -> Result<Self> {
        let cache_path = pokka_gate::default_cache_path();
        Self::load_with_cache(model_dir, pack, cache_path.as_deref())
    }

    /// Load a Pokka pack with an explicit startup self-test cache path (used by tests and lab).
    pub fn load_with_cache(
        model_dir: &Path,
        pack: PokkaPack,
        cache_path: Option<&Path>,
    ) -> Result<Self> {
        let presets = presets(model_dir)?;
        let frontend = PokkaFrontend::from_bundle_dir(model_dir)
            .map_err(|e| anyhow!("load Pokka frontend from {}: {e}", model_dir.display()))?;

        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let (backend, info) = {
            let key = pokka_gate::build_key(model_dir);
            let (policy, cache_hit) = pokka_gate::select_nax_policy(cache_path, &key);
            match pokka_core::MetalEngine::from_dir_with_policy(model_dir, METAL_CAPACITY, policy) {
                Ok((engine, voices_registry, preset_voices)) => {
                    let tier = if engine.is_tier1_nax() {
                        PokkaTier::Tier1M5Nax
                    } else {
                        PokkaTier::Tier2MetalQ8
                    };
                    let info = LoadInfo {
                        pack,
                        tier,
                        device_name: engine.device_name().to_string(),
                        tier_note: engine.tier_note().to_string(),
                        cache_hit,
                        self_test_ran: engine.self_test_ran(),
                        self_test_ms: engine.self_test_ms(),
                        self_test_rel_rms: engine.self_test_rel_rms(),
                    };
                    if !pokka_gate::env_override_active() {
                        if let Some(cp) = cache_path {
                            let entry = CachedSelfTest {
                                version: 1,
                                key,
                                tier,
                                rel_rms: info.self_test_rel_rms,
                                self_test_ms: info.self_test_ms,
                                note: info.tier_note.clone(),
                            };
                            if let Err(e) = pokka_gate::save_cached(cp, &entry) {
                                eprintln!("pokka: could not save self-test cache: {e:#}");
                            }
                        }
                    }
                    (
                        Backend::Metal {
                            engine,
                            voices_registry,
                            preset_voices,
                        },
                        info,
                    )
                }
                Err(metal_err) => {
                    // Single-step automatic fallback to Tier 3 NEON CPU (zero retry loops).
                    eprintln!(
                        "pokka: Metal unavailable ({metal_err}); latching Tier 3 NEON CPU fallback"
                    );
                    let cpu = PokkaModel::from_dir(model_dir, true)
                        .map_err(|e| anyhow!("load Pokka CPU fallback: {e}"))?;
                    let info = LoadInfo {
                        pack,
                        tier: PokkaTier::Tier3CpuNeon,
                        device_name: "CPU (NEON)".into(),
                        tier_note: format!("Tier 3 NEON CPU fallback (Metal failed: {metal_err})"),
                        cache_hit: false,
                        self_test_ran: false,
                        self_test_ms: 0.0,
                        self_test_rel_rms: 0.0,
                    };
                    (Backend::Cpu(Box::new(cpu)), info)
                }
            }
        };

        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        let (backend, info) = {
            let _ = cache_path;
            let cpu = PokkaModel::from_dir(model_dir, true)
                .map_err(|e| anyhow!("load Pokka CPU model: {e}"))?;
            let info = LoadInfo {
                pack,
                tier: PokkaTier::Tier3CpuNeon,
                device_name: "CPU".into(),
                tier_note: "Tier 3 CPU backend".into(),
                cache_hit: false,
                self_test_ran: false,
                self_test_ms: 0.0,
                self_test_rel_rms: 0.0,
            };
            (Backend::Cpu(Box::new(cpu)), info)
        };

        let default_voice = if presets.iter().any(|p| p.id == pack.default_voice()) {
            pack.default_voice().to_string()
        } else {
            presets[0].id.clone()
        };

        Ok(Self {
            backend,
            frontend,
            presets,
            pack,
            voice_id: default_voice,
            language_override: None,
            info,
            params: GenParams::default(),
        })
    }

    pub fn load_info(&self) -> &LoadInfo {
        &self.info
    }

    pub fn pack(&self) -> PokkaPack {
        self.pack
    }

    pub fn tier(&self) -> PokkaTier {
        self.info.tier
    }

    pub fn presets(&self) -> &[PokkaPreset] {
        &self.presets
    }

    pub fn voice_id(&self) -> &str {
        &self.voice_id
    }

    pub fn set_voice(&mut self, id: &str) -> Result<()> {
        ensure!(
            self.presets.iter().any(|p| p.id == id),
            "no {} voice preset named {id}",
            self.pack.title()
        );
        self.voice_id = id.to_string();
        Ok(())
    }

    pub fn set_language_override(&mut self, lang: Option<String>) {
        self.language_override = lang;
    }

    fn voice_variety(&self) -> Option<&str> {
        self.presets
            .iter()
            .find(|p| p.id == self.voice_id)
            .and_then(|p| p.variety.as_deref())
    }

    /// Synthesize one sentence with an explicit optional language hint, streaming 24 kHz PCM
    /// through the silence/tail guard and aborting immediately if `cancel()` turns true.
    pub fn stream_sentence_lang(
        &mut self,
        text: &str,
        lang_hint: Option<&str>,
        cancel: &dyn Fn() -> bool,
        emit: &mut dyn FnMut(&[f32], u32) -> Result<()>,
    ) -> Result<()> {
        ensure!(!cancel(), "speech interrupted");
        let lang = resolve_language(
            text,
            lang_hint.or(self.language_override.as_deref()),
            self.pack,
        );
        let normalized = normalize_for_pokka(text, lang);
        if normalized.trim().is_empty() {
            return Ok(());
        }
        let variety = self.voice_variety().map(str::to_owned);
        let chunks = self
            .frontend
            .split_text_for_tts(&normalized, lang, variety.as_deref(), MAX_CHUNK_TOKENS);

        let voice_id = self.voice_id.clone();
        let params = self.params.clone();

        for (chunk_text, _is_para_end) in chunks {
            ensure!(!cancel(), "speech interrupted");
            let token_ids = self
                .frontend
                .encode(lang, &chunk_text, variety.as_deref());
            if token_ids.is_empty() {
                continue;
            }

            let mut trimmer = StreamSilenceTrimmer::new(EDGE_FADE_SAMPLES);
            let mut emit_err: Option<anyhow::Error> = None;
            let mut cancelled = false;

            let handle_pcm = |pcm: &[f32]| -> bool {
                if cancel() {
                    cancelled = true;
                    return false;
                }
                if let Some(trimmed) = trimmer.push(pcm) {
                    if let Err(e) = emit(&trimmed, SAMPLE_RATE) {
                        emit_err = Some(e);
                        return false;
                    }
                }
                true
            };

            match &mut self.backend {
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                Backend::Metal {
                    engine,
                    voices_registry,
                    preset_voices,
                } => {
                    let (v_frames, v_data) = pokka_core::model::resolve_voice(
                        voices_registry.as_ref(),
                        preset_voices,
                        &voice_id,
                        variety.as_deref(),
                    )
                    .or_else(|_| {
                        pokka_core::model::resolve_voice(
                            voices_registry.as_ref(),
                            preset_voices,
                            lang,
                            variety.as_deref(),
                        )
                    })
                    .map_err(|e| anyhow!("Pokka voice resolution: {e}"))?;

                    engine
                        .stream_until(&token_ids, v_data, v_frames, &params, None, handle_pcm)
                        .map_err(|e| anyhow!("Pokka Metal synthesis: {e}"))?;
                }
                Backend::Cpu(model) => {
                    let (v_frames, v_data) = model
                        .resolve_voice(&voice_id, variety.as_deref())
                        .or_else(|_| model.resolve_voice(lang, variety.as_deref()))
                        .map_err(|e| anyhow!("Pokka voice resolution: {e}"))?;
                    model.stream_until(&token_ids, v_data, v_frames, &params, None, handle_pcm);
                }
            }

            if let Some(e) = emit_err {
                return Err(e);
            }
            ensure!(!cancelled && !cancel(), "speech interrupted");

            if let Some(tail) = trimmer.finish() {
                if !tail.is_empty() {
                    emit(&tail, SAMPLE_RATE)?;
                }
            }
        }
        Ok(())
    }
}

impl crate::voice::StreamingVoice for Pokka {
    fn stream_sentence(
        &mut self,
        text: &str,
        cancel: &dyn Fn() -> bool,
        emit: &mut dyn FnMut(&[f32], u32) -> Result<()>,
    ) -> Result<()> {
        self.stream_sentence_lang(text, None, cancel, emit)
    }
}

/// Locate the default Pokka model directory under `models_root` if present.
pub fn model_dir(models_root: &Path, pack: PokkaPack) -> PathBuf {
    models_root.join(pack.model_dir_name())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_language_coverage_distinguishes_mini_and_full() {
        assert_eq!(PokkaPack::Mini.languages().len(), 15);
        assert_eq!(PokkaPack::Full.languages().len(), 25);
        assert!(!PokkaPack::Mini.supports_language("pl"));
        assert!(PokkaPack::Full.supports_language("pl"));
        assert!(PokkaPack::Mini.supports_language("en-US"));
        assert!(PokkaPack::Mini.supports_language("de"));
        assert!(PokkaPack::Full.supports_language("pl-PL"));
    }

    #[test]
    fn resolve_language_never_returns_auto_and_respects_pack() {
        assert_eq!(
            resolve_language("Hello world, this is a test.", None, PokkaPack::Mini),
            "en"
        );
        assert_eq!(
            resolve_language("Zażółć gęślą jaźń, wszystko działa dobrze.", None, PokkaPack::Full),
            "pl"
        );
        // Pokka Mini does not support Polish, so it never passes unsupported "pl".
        assert_ne!(
            resolve_language("Zażółć gęślą jaźń.", None, PokkaPack::Mini),
            "pl"
        );
        // Explicit hint wins when supported.
        assert_eq!(
            resolve_language("Test 123", Some("de-DE"), PokkaPack::Mini),
            "de"
        );
        // "auto" hint is ignored in favor of explicit resolution.
        assert_eq!(
            resolve_language("Hello from Heimdall.", Some("auto"), PokkaPack::Mini),
            "en"
        );
    }

    #[test]
    fn normalize_versions_percentages_and_polish_decimals() {
        assert_eq!(
            normalize_for_pokka("Upgraded to v2.4.1 with 95% pass rate.", "en"),
            "Upgraded to version 2 point 4 point 1 with 95 percent pass rate."
        );
        assert_eq!(
            normalize_for_pokka("Release 1.2.3 is at 12.5% usage.", "en"),
            "Release 1 point 2 point 3 is at 12 point 5 percent usage."
        );
        assert_eq!(
            normalize_for_pokka("Wersja v2.4.1 osiągnęła 12,5% i 3,14 sekundy.", "pl"),
            "Wersja wersja dwa kropka cztery kropka jeden osiągnęła dwanaście przecinek pięć procent i trzy przecinek czternaście sekundy."
        );
        assert_eq!(
            normalize_for_pokka("Zostało 42 pliki i 100% testów.", "pl"),
            "Zostało czterdzieści dwa pliki i sto procent testów."
        );
    }

    #[test]
    fn presets_parse_and_reject_unsafe_ids() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("voices")).unwrap();
        let good = r#"{"voices":[
            {"id":"en-us-f","name":"English (US) — Female","lang":"en","variety":"en-US","gender":"F","license":"CC0-1.0"},
            {"id":"pl","name":"Polish — Male","lang":"pl","variety":"pl","gender":"M","license":"CC-BY-4.0"}
        ]}"#;
        std::fs::write(dir.path().join("voices/voices.json"), good).unwrap();
        let list = presets(dir.path()).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].language_badge(), "EN · US");
        assert_eq!(list[1].language_badge(), "PL");

        let bad = r#"{"voices":[{"id":"../evil","name":"Bad","lang":"en"}]}"#;
        std::fs::write(dir.path().join("voices/voices.json"), bad).unwrap();
        assert!(presets(dir.path()).is_err());
    }

    /// Real M5 opt-in smoke test against lab models:
    /// - Verifies Tier-1 M5 NAX synthesis on Pokka Mini (EN) and Pokka Full (PL + EN).
    /// - Verifies cached startup self-test (cold run runs self-test & writes cache; warm run hits cache & skips GPU self-test).
    /// - Verifies forced Tier-1 failure (`POKKA_NAX_TEST_FAIL=1`) → clean single-step Tier-2 M1–M4 fallback.
    /// - Verifies text normalization (`v2.4.1`, percentages, Polish decimals) + finite, non-silent PCM.
    ///
    /// Run with:
    /// `cargo test -p speak pokka_m5_smoke_test -- --ignored --nocapture`
    #[test]
    #[ignore = "real M5 model inference against lab/pokka/models; opt-in"]
    fn pokka_m5_smoke_test() {
        let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mini_dir = std::env::var_os("HEIMDALL_POKKA_MINI_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| repo_root.join("lab/pokka/models/pokka-mini-q8"));
        let full_dir = std::env::var_os("HEIMDALL_POKKA_FULL_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| repo_root.join("lab/pokka/models/pokka-q8"));
        assert!(mini_dir.is_dir(), "missing {}", mini_dir.display());
        assert!(full_dir.is_dir(), "missing {}", full_dir.display());

        let cache_dir = tempfile::tempdir().unwrap();
        let mini_cache = cache_dir.path().join("mini-tier.json");
        let full_cache = cache_dir.path().join("full-tier.json");

        // 1. Cold load Pokka Mini -> runs GPU self-test, latches Tier 1 M5 NAX, persists cache.
        let t0 = std::time::Instant::now();
        let mut mini = Pokka::load_with_cache(&mini_dir, PokkaPack::Mini, Some(&mini_cache)).unwrap();
        let cold_load_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let info1 = mini.load_info().clone();
        eprintln!(
            "pokka-mini cold: load={cold_load_ms:.1} ms tier={} self_test_ran={} cache_hit={} rel_rms={:.2e} self_test_ms={:.2} note={}",
            info1.tier.as_str(),
            info1.self_test_ran,
            info1.cache_hit,
            info1.self_test_rel_rms,
            info1.self_test_ms,
            info1.tier_note
        );
        assert_eq!(info1.tier, PokkaTier::Tier1M5Nax);
        assert!(info1.self_test_ran);
        assert!(!info1.cache_hit);
        assert!(mini_cache.is_file());

        // Synthesize normalized EN sentence with version + percentage.
        let mut pcm = Vec::new();
        let mut first_ms = None;
        let ts = std::time::Instant::now();
        mini.stream_sentence_lang(
            "Heimdall v2.4.1 passed 98.5% of checks on this Mac.",
            Some("en"),
            &|| false,
            &mut |chunk, sr| {
                assert_eq!(sr, SAMPLE_RATE);
                first_ms.get_or_insert(ts.elapsed().as_secs_f64() * 1000.0);
                pcm.extend_from_slice(chunk);
                Ok(())
            },
        )
        .unwrap();
        let synth_ms = ts.elapsed().as_secs_f64() * 1000.0;
        let secs = pcm.len() as f64 / SAMPLE_RATE as f64;
        let rms = (pcm.iter().map(|&s| (s as f64) * (s as f64)).sum::<f64>() / pcm.len().max(1) as f64).sqrt();
        eprintln!(
            "pokka-mini EN synth: ttfa={:.1} ms total={synth_ms:.1} ms audio={secs:.2} s ({:.1}x RT) rms={rms:.3}",
            first_ms.unwrap_or(0.0),
            secs / (synth_ms / 1000.0)
        );
        assert!(pcm.iter().all(|s| s.is_finite()));
        assert!((1.0..15.0).contains(&secs), "unexpected duration {secs:.2}s");
        assert!(rms > 0.01, "too quiet: rms={rms:.4}");
        drop(mini);

        // 2. Warm load Pokka Mini -> hits cache, skips GPU self-test, still Tier 1 M5 NAX.
        let t1 = std::time::Instant::now();
        let mini_warm = Pokka::load_with_cache(&mini_dir, PokkaPack::Mini, Some(&mini_cache)).unwrap();
        let warm_load_ms = t1.elapsed().as_secs_f64() * 1000.0;
        let info2 = mini_warm.load_info().clone();
        eprintln!(
            "pokka-mini warm: load={warm_load_ms:.1} ms tier={} self_test_ran={} cache_hit={} note={}",
            info2.tier.as_str(),
            info2.self_test_ran,
            info2.cache_hit,
            info2.tier_note
        );
        assert_eq!(info2.tier, PokkaTier::Tier1M5Nax);
        assert!(info2.cache_hit);
        assert!(!info2.self_test_ran);
        drop(mini_warm);

        // 3. Forced Tier-1 failure (`POKKA_NAX_TEST_FAIL=1`) -> single-step Tier-2 M1–M4 fallback.
        std::env::set_var("POKKA_NAX_TEST_FAIL", "1");
        let mut mini_t2 = Pokka::load_with_cache(&mini_dir, PokkaPack::Mini, Some(&mini_cache)).unwrap();
        std::env::remove_var("POKKA_NAX_TEST_FAIL");
        let info_t2 = mini_t2.load_info().clone();
        eprintln!(
            "pokka-mini forced-fail: tier={} note={}",
            info_t2.tier.as_str(),
            info_t2.tier_note
        );
        assert_eq!(info_t2.tier, PokkaTier::Tier2MetalQ8);
        let mut pcm_t2 = Vec::new();
        mini_t2
            .stream_sentence_lang("Tier two fallback works cleanly.", Some("en"), &|| false, &mut |c, _| {
                pcm_t2.extend_from_slice(c);
                Ok(())
            })
            .unwrap();
        assert!(!pcm_t2.is_empty() && pcm_t2.iter().all(|s| s.is_finite()));
        drop(mini_t2);

        // 4. Pokka Full (Polish + decimal + version normalization) on Tier 1 M5 NAX.
        let tf = std::time::Instant::now();
        let mut full = Pokka::load_with_cache(&full_dir, PokkaPack::Full, Some(&full_cache)).unwrap();
        let full_load_ms = tf.elapsed().as_secs_f64() * 1000.0;
        full.set_voice("pl").unwrap();
        let mut pcm_pl = Vec::new();
        let mut pl_first_ms = None;
        let tp = std::time::Instant::now();
        full.stream_sentence_lang(
            "Heimdall v2.4.1 działa w 100% lokalnie i zajął 3,14 sekundy.",
            Some("pl"),
            &|| false,
            &mut |c, sr| {
                assert_eq!(sr, SAMPLE_RATE);
                pl_first_ms.get_or_insert(tp.elapsed().as_secs_f64() * 1000.0);
                pcm_pl.extend_from_slice(c);
                Ok(())
            },
        )
        .unwrap();
        let pl_synth_ms = tp.elapsed().as_secs_f64() * 1000.0;
        let pl_secs = pcm_pl.len() as f64 / SAMPLE_RATE as f64;
        let pl_rms = (pcm_pl.iter().map(|&s| (s as f64) * (s as f64)).sum::<f64>()
            / pcm_pl.len().max(1) as f64)
            .sqrt();
        eprintln!(
            "pokka-full PL: load={full_load_ms:.1} ms tier={} ttfa={:.1} ms total={pl_synth_ms:.1} ms audio={pl_secs:.2} s ({:.1}x RT) rms={pl_rms:.3}",
            full.tier().as_str(),
            pl_first_ms.unwrap_or(0.0),
            pl_secs / (pl_synth_ms / 1000.0)
        );
        assert_eq!(full.tier(), PokkaTier::Tier1M5Nax);
        assert!(pcm_pl.iter().all(|s| s.is_finite()));
        assert!((1.0..15.0).contains(&pl_secs), "unexpected PL duration {pl_secs:.2}s");
        assert!(pl_rms > 0.01, "PL too quiet: rms={pl_rms:.4}");
    }
}
