//! Speaking ▸ the voice (night 1022 menu): what speaks Heimdall's replies. Local: Drama 3 (Jarvis, the big model and
//! the default), or Phonon S with one of its 37 English presets; or API: ElevenLabs with a
//! voice from Toby's account. Every voice plays through the same queue and playback at Toby's speed (Speaking ▸ Speed).
//! The public edition (`crate::edition`) has Phonon S alone: the default (Drama 3) and a saved Drama 3 or Supertonic
//! choice speak with Phonon S, since neither model is in that bundle.
//!
//! `VoiceChoice` is the saved choice (settings `speech_voice`); `Voices` is the live side the speech glue reads per
//! utterance: the route, the lazily loaded Phonon S model (dropped when another voice is chosen), the ElevenLabs
//! client and its key in the login Keychain (installed app only, like the agent providers' keys; lab builds keep it in
//! memory or read `HEIMDALL_ELEVENLABS_KEY`).
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VoiceSource {
    #[default]
    Local,
    Api,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LocalModel {
    /// Toby's voice (Jarvis) stays the default after install.
    #[default]
    Drama3,
    Phonon,
    #[serde(rename = "pokka_mini")]
    PokkaMini,
    #[serde(rename = "pokka_full")]
    PokkaFull,
    /// No spoken voice (skipped in Setup or silent mode).
    None,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiVoice {
    pub id: String,
    pub name: String,
}

/// The saved choice. A file without it (every file before night 1022) loads as Local, Drama 3.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "SavedVoice")]
pub struct VoiceChoice {
    pub source: VoiceSource,
    pub local: LocalModel,
    /// Keep local=drama3 readable by the previous app. A saved false always wins.
    pub mini: bool,
    pub phonon_preset: String,
    #[serde(default = "default_pokka_voice")]
    pub pokka_voice: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elevenlabs_voice: Option<ApiVoice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub own_voice: Option<ApiVoice>,
    /// [voices] Own Engine speaks (`own_voice`). A flag beside `source`, not a third source, so the previous build (the
    /// kept rollback) still reads the file: it ignores the unknown fields and speaks the local choice.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub own: bool,
}
fn default_pokka_voice() -> String {
    speak::pokka::DEFAULT_VOICE.into()
}

// Decode the retired model only at the settings boundary. Keep API and Own Engine
// selections intact, even when their dormant local choice needs migration.
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum SavedModel {
    Drama3,
    Phonon,
    #[serde(rename = "pokka_mini")]
    PokkaMini,
    #[serde(rename = "pokka_full")]
    PokkaFull,
    None,
    Supertonic,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SavedVoice {
    source: VoiceSource,
    local: Option<SavedModel>,
    mini: Option<bool>,
    phonon_preset: Option<String>,
    pokka_voice: Option<String>,
    elevenlabs_voice: Option<ApiVoice>,
    own_voice: Option<ApiVoice>,
    own: bool,
}
impl From<SavedVoice> for VoiceChoice {
    fn from(saved: SavedVoice) -> Self {
        let defaults = Self::default();
        let retired = matches!(saved.local, Some(SavedModel::Supertonic));
        let local = match saved.local {
            Some(SavedModel::Phonon | SavedModel::Supertonic) => LocalModel::Phonon,
            Some(SavedModel::PokkaMini) => LocalModel::PokkaMini,
            Some(SavedModel::PokkaFull) => LocalModel::PokkaFull,
            Some(SavedModel::None) => LocalModel::None,
            Some(SavedModel::Drama3) => LocalModel::Drama3,
            _ => defaults.local,
        };
        Self {
            source: saved.source,
            local,
            mini: !retired && saved.mini.unwrap_or(defaults.mini),
            phonon_preset: if retired { defaults.phonon_preset } else { saved.phonon_preset.unwrap_or(defaults.phonon_preset) },
            pokka_voice: saved.pokka_voice.unwrap_or(defaults.pokka_voice),
            elevenlabs_voice: saved.elevenlabs_voice,
            own_voice: saved.own_voice,
            own: saved.own,
        }
    }
}
/// A line's own voice, ahead of the reply voice the menu chose (Loki's, loki/app.rs): a stock Phonon S preset only,
/// never Jarvis and never a quoted voice. Put on the line just before it is queued (`bridge::Tools::speak`) and taken
/// off by the synthesizer before anything is said or shown.
const ROUTE_MARK: char = '\u{F8FF}';
/// `text` said in the Phonon S preset `preset`.
pub fn with_route(preset: &str, text: &str) -> String { format!("{ROUTE_MARK}phonon:{preset}{ROUTE_MARK}{text}") }
/// The line's own voice and the line without its mark, when it has one.
pub fn take_route(text: &str) -> Option<(Route, &str)> {
    let rest = text.trim_start().strip_prefix(ROUTE_MARK)?;
    let (tag, rest) = rest.split_once(ROUTE_MARK)?;
    Some((Route::Phonon(tag.strip_prefix("phonon:")?.to_owned()), rest))
}

/// Personal drop-ins have their own model tree. Old personal installs remain readable.
/// Public callers never probe the personal tree, even when handed a shared model root.
pub(crate) fn personal_root(models: &Path, component: &str) -> Option<PathBuf> {
    if crate::edition::PUBLIC { return None }
    let private = models.join("personal");
    Some(if private.join(component).is_dir() { private } else { models.to_owned() })
}

impl Default for VoiceChoice {
    fn default() -> Self {
        // The public edition recommends Pokka Mini as primary default (with Phonon S kept compatible);
        // Drama 3 / Jarvis Mini remain the personal default.
        let local = if crate::edition::PUBLIC { LocalModel::PokkaMini } else { LocalModel::Drama3 };
        let mini = crate::edition::T3_EDITION && !crate::edition::PUBLIC && std::env::current_exe().ok()
            .and_then(|p| personal_root(&p.parent()?.parent()?.join("Resources/models"), "jarvis-mini").map(|dir| dir.join("jarvis-mini/engine.py")))
            .is_some_and(|p| p.is_file());
        Self {
            source: VoiceSource::Local,
            mini,
            local,
            phonon_preset: speak::phonon::DEFAULT_PRESET.into(),
            pokka_voice: speak::pokka::DEFAULT_VOICE.into(),
            elevenlabs_voice: None,
            own_voice: None,
            own: false,
        }
    }
}

pub use ui::speech_voice::SUGGESTED_PRESETS;

/// What says the next utterance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Jarvis,
    Mini,
    PokkaMini(String),
    PokkaFull(String),
    Phonon(String),
    ElevenLabs(String),
    /// [voices] A voice on Toby's Own Engine.
    Own(String),
    /// No spoken voice (skipped in Setup or silent mode).
    None,
}

impl VoiceChoice {
    /// API without a chosen voice speaks with the local choice (the menu shows what ElevenLabs still needs).
    pub fn route(&self) -> Route {
        if self.own {
            if let Some(v) = &self.own_voice {
                return Route::Own(v.id.clone());
            }
        }
        if self.source == VoiceSource::Api {
            if let Some(v) = &self.elevenlabs_voice {
                return Route::ElevenLabs(v.id.clone());
            }
        }
        match self.local {
            LocalModel::Drama3 if crate::edition::PUBLIC => Route::PokkaMini(self.pokka_voice.clone()),
            LocalModel::Drama3 if self.mini && crate::edition::T3_EDITION => Route::Mini,
            LocalModel::Drama3 => Route::Jarvis,
            LocalModel::PokkaMini => Route::PokkaMini(self.pokka_voice.clone()),
            LocalModel::PokkaFull => Route::PokkaFull(self.pokka_voice.clone()),
            LocalModel::Phonon => Route::Phonon(self.phonon_preset.clone()),
            LocalModel::None => Route::None,
        }
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(!self.phonon_preset.trim().is_empty() && self.phonon_preset.len() <= 64, "invalid Phonon preset");
        ensure!(
            !self.pokka_voice.trim().is_empty()
                && self.pokka_voice.len() <= 64
                && self.pokka_voice.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "invalid Pokka voice"
        );
        if let Some(v) = &self.elevenlabs_voice {
            ensure!(valid_voice_id(&v.id) && v.name.len() <= 128, "invalid ElevenLabs voice");
        }
        if let Some(v) = &self.own_voice {
            ensure!(!v.id.trim().is_empty() && v.id.len() <= 128 && v.name.len() <= 128, "invalid Own Engine voice");
        }
        Ok(())
    }
    /// The menu's choice applied (`ui::speech_voice::SpeechVoiceAction`); false for actions that change no setting.
    pub fn apply(&mut self, action: &ui::speech_voice::SpeechVoiceAction) -> bool {
        use ui::speech_voice::{LocalVoice, SpeechVoiceAction as A};
        let before = self.clone();
        match action {
            A::SetApi(api) => { self.own = false; self.source = if *api { VoiceSource::Api } else { VoiceSource::Local } }
            A::SetLocal(local) => {
                self.own = false;
                self.source = VoiceSource::Local;
                self.mini = *local == LocalVoice::Mini;
                self.local = match local {
                    LocalVoice::Mini | LocalVoice::Drama3 => LocalModel::Drama3,
                    LocalVoice::PokkaMini => LocalModel::PokkaMini,
                    LocalVoice::PokkaFull => LocalModel::PokkaFull,
                    LocalVoice::Phonon => LocalModel::Phonon,
                    LocalVoice::None => LocalModel::None,
                };
            }
            A::SetPreset(name) => {
                self.own = false;
                self.source = VoiceSource::Local;
                self.local = LocalModel::Phonon;
                self.phonon_preset = name.clone();
            }
            A::SetPokkaVoice { full, id } => {
                self.own = false;
                self.source = VoiceSource::Local;
                self.mini = false;
                self.local = if *full { LocalModel::PokkaFull } else { LocalModel::PokkaMini };
                self.pokka_voice = id.clone();
            }
            A::SetElevenLabsVoice { id, name } => {
                self.own = false;
                self.source = VoiceSource::Api;
                self.elevenlabs_voice = Some(ApiVoice { id: id.clone(), name: name.clone() });
            }
            A::SetOwnVoice { id, name } => {
                self.own = true;
                self.own_voice = Some(ApiVoice { id: id.clone(), name: name.chars().take(128).collect() });
            }
            // Its server gone, the voice chosen before it speaks again.
            A::DisconnectOwnEngine => self.own = false,
            A::RefreshElevenLabs | A::DisconnectElevenLabs | A::RefreshOwnEngine => {}
        }
        *self != before
    }
}

fn valid_voice_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

// ---------------------------------------------------------------------------------------------------------
// ElevenLabs.

pub const ELEVENLABS_API: &str = "https://api.elevenlabs.io";
/// 16-bit little-endian mono PCM at 24 kHz: no MP3 decoder, and no plan requirement (44.1 kHz PCM needs Pro).
const ELEVENLABS_FORMAT: &str = "pcm_24000";
const ELEVENLABS_RATE: u32 = 24_000;
/// The public edition has its own Keychain name, so it never reads the personal app's item; the personal name is unchanged.
pub(crate) const KEYCHAIN_SERVICE: &str = if crate::edition::T3_IDENTITY { "Heimdall T3 API provider: ElevenLabs" } else if crate::edition::PUBLIC { "Heimdall Alpha API provider: ElevenLabs" } else { "Heimdall API provider: ElevenLabs" };
const KEY_ENV: &str = "HEIMDALL_ELEVENLABS_KEY";

/// The saved key: the environment's (lab), else the one in `keychain` (the installed app's Keychain without a prompt or
/// a wait; a test's or lab run's isolated store; nothing for a bare build). A blocked Keychain reads as no key.
pub fn saved_key() -> Option<String> {
    if let Some(key) = std::env::var(KEY_ENV).ok().and_then(|k| agent::provider::normalize_key(&k).ok()) {
        return Some(key);
    }
    keychain::read(KEYCHAIN_SERVICE, ui::speech_voice::ELEVENLABS).ok().flatten()
        .and_then(|b| String::from_utf8(b).ok())
        .and_then(|k| agent::provider::normalize_key(&k).ok())
}
fn save_key(key: &str) -> Result<()> {
    keychain::write(KEYCHAIN_SERVICE, ui::speech_voice::ELEVENLABS, KEYCHAIN_SERVICE, key.as_bytes()).map_err(|e| anyhow::anyhow!("Could not save the key: {e}"))
}
fn delete_key() -> Result<()> {
    keychain::delete(KEYCHAIN_SERVICE, ui::speech_voice::ELEVENLABS).map_err(|e| anyhow::anyhow!("Could not remove the key: {e}"))
}

/// ElevenLabs over HTTPS (blocking: speech runs on its own threads). `base` is the API root (a fake server in tests).
/// The blocking client owns a private tokio runtime: building or dropping it inside an async context panics, and
/// `Voices` is built inside one (`Tools::new`). So it is built on first use (always on a speech or key thread) and
/// handed to a plain thread to drop.
#[derive(Clone)]
pub struct ElevenLabs {
    base: String,
    http: Arc<std::sync::OnceLock<BlockingHttp>>,
}
struct BlockingHttp(Option<reqwest::blocking::Client>);
impl Drop for BlockingHttp {
    fn drop(&mut self) {
        if let Some(client) = self.0.take() {
            let _ = std::thread::Builder::new().name("elevenlabs-drop".into()).spawn(move || drop(client));
        }
    }
}
impl ElevenLabs {
    pub fn new(base: &str) -> Self {
        Self { base: base.trim_end_matches('/').into(), http: Arc::default() }
    }
    fn http(&self) -> &reqwest::blocking::Client {
        self.http.get_or_init(|| BlockingHttp(Some(
            reqwest::blocking::Client::builder().connect_timeout(std::time::Duration::from_secs(5)).timeout(std::time::Duration::from_secs(60))
                .build().expect("HTTP client"))))
            .0.as_ref().expect("client present until drop")
    }
    /// The account's voices (`GET /v1/voices`), in ElevenLabs' order. Also how a key is checked.
    pub fn voices(&self, key: &str) -> Result<Vec<ui::speech_voice::ApiVoice>> {
        #[derive(Deserialize)]
        struct List { voices: Vec<Item> }
        #[derive(Deserialize)]
        struct Item { voice_id: String, name: String, #[serde(default)] description: Option<String>, #[serde(default)] labels: std::collections::BTreeMap<String, serde_json::Value> }
        let response = self.http().get(format!("{}/v1/voices", self.base)).header("xi-api-key", key).send().map_err(|e| anyhow::anyhow!("ElevenLabs unreachable: {}", e.without_url()))?;
        let response = refusal(response)?;
        let list: List = response.json().context("ElevenLabs: unexpected voice list")?;
        Ok(list.voices.into_iter().filter(|v| valid_voice_id(&v.voice_id)).map(|v| {
            let labels: Vec<String> = ["accent", "description", "use_case"].iter().filter_map(|k| v.labels.get(*k)?.as_str().map(str::to_owned)).collect();
            let desc = v.description.filter(|d| !d.trim().is_empty()).unwrap_or_else(|| labels.join(", "));
            ui::speech_voice::ApiVoice { id: v.voice_id, name: v.name, desc }
        }).collect())
    }
    /// One sentence in `voice_id`, streamed (`POST /v1/text-to-speech/{voice}/stream`, 24 kHz PCM) chunk by chunk.
    pub fn stream(&self, key: &str, voice_id: &str, text: &str, cancel: &dyn Fn() -> bool, emit: &mut dyn FnMut(&[f32], u32) -> Result<()>) -> Result<()> {
        ensure!(valid_voice_id(voice_id), "invalid ElevenLabs voice");
        let response = self.http().post(format!("{}/v1/text-to-speech/{voice_id}/stream?output_format={ELEVENLABS_FORMAT}", self.base))
            .header("xi-api-key", key).json(&serde_json::json!({"text": text})).send()
            .map_err(|e| anyhow::anyhow!("ElevenLabs unreachable: {}", e.without_url()))?;
        let mut response = refusal(response)?;
        let mut buffer = [0u8; 4800];
        let mut odd: Option<u8> = None;
        loop {
            ensure!(!cancel(), "speech interrupted");
            let n = std::io::Read::read(&mut response, &mut buffer).context("ElevenLabs stream")?;
            if n == 0 {
                return Ok(());
            }
            let mut bytes = Vec::with_capacity(n + 1);
            bytes.extend(odd.take());
            bytes.extend_from_slice(&buffer[..n]);
            if bytes.len() % 2 == 1 {
                odd = bytes.pop();
            }
            let samples: Vec<f32> = bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.).collect();
            if !samples.is_empty() {
                emit(&samples, ELEVENLABS_RATE)?;
            }
        }
    }
}

/// A non-success answer as one line in ElevenLabs' words ("ElevenLabs: invalid API key"); never echoes the key.
fn refusal(response: reqwest::blocking::Response) -> Result<reqwest::blocking::Response> {
    if response.status().is_success() {
        return Ok(response);
    }
    let status = response.status();
    let body: serde_json::Value = response.json().unwrap_or_default();
    let detail = body.pointer("/detail/message").or_else(|| body.pointer("/detail")).and_then(|d| d.as_str()).map(str::to_owned)
        .unwrap_or_else(|| match status.as_u16() { 401 => "invalid API key".into(), 429 => "rate limited".into(), _ => format!("HTTP {}", status.as_u16()) });
    bail!("ElevenLabs: {}", detail.chars().take(160).collect::<String>())
}

/// One ElevenLabs voice as a streaming voice.
struct ElevenLabsVoice<'a> { client: &'a ElevenLabs, key: String, voice: String }
impl speak::voice::StreamingVoice for ElevenLabsVoice<'_> {
    fn stream_sentence(&mut self, text: &str, cancel: &dyn Fn() -> bool, emit: &mut dyn FnMut(&[f32], u32) -> Result<()>) -> Result<()> {
        self.client.stream(&self.key, &self.voice, text, cancel, emit)
    }
}

/// [voices] One Own Engine voice as a streaming voice (a sentence per request).
struct OwnVoice { endpoint: crate::own_voice::Endpoint, voice: String }
impl speak::voice::StreamingVoice for OwnVoice {
    fn stream_sentence(&mut self, text: &str, cancel: &dyn Fn() -> bool, emit: &mut dyn FnMut(&[f32], u32) -> Result<()>) -> Result<()> {
        let (samples, rate) = crate::own_voice::speak(&self.endpoint, &self.voice, text, cancel)?;
        emit(&samples, rate)
    }
}

// ---------------------------------------------------------------------------------------------------------
// The live side.

/// The everyday presets' groups in Setup's order (the prototype's, `lab/phonon/compare.html`); Characters stay out.
const EVERYDAY_GROUPS: [&str; 4] = ["US women", "UK women", "US men", "UK men"];
/// Setup's first voice: Heimdall's default (British, firm).
const FIRST_VOICE: &str = "Edwin";

/// Setup's voice grid: every preset that is not a Characters voice, Edwin first, then by `EVERYDAY_GROUPS` (a group
/// the file adds later goes after them), each group in the file's order.
pub fn everyday(all: &[speak::phonon::Preset]) -> Vec<ui::speech_voice::VoicePreset> {
    let rank = |p: &speak::phonon::Preset| {
        if p.name == FIRST_VOICE { return 0; }
        EVERYDAY_GROUPS.iter().position(|g| *g == p.group).map_or(EVERYDAY_GROUPS.len() + 1, |i| i + 1)
    };
    let mut list: Vec<&speak::phonon::Preset> = all.iter().filter(|p| p.group != "Characters").collect();
    // Stable: the file's order within each rank.
    list.sort_by_key(|p| rank(p));
    list.into_iter().map(|p| ui::speech_voice::VoicePreset { group: p.group.clone(), name: p.name.clone(), desc: p.desc.clone() }).collect()
}

/// A local voice with presets (Phonon S; a fake in tests).
pub trait PresetVoice: speak::voice::StreamingVoice {
    fn set_preset(&mut self, name: &str) -> Result<()>;
}
impl PresetVoice for speak::phonon::Phonon {
    fn set_preset(&mut self, name: &str) -> Result<()> { self.set_voice(name) }
}
pub type PresetLoader = Box<dyn Fn(&Path) -> Result<Box<dyn PresetVoice>> + Send + Sync>;

pub struct Voices {
    choice: Mutex<VoiceChoice>,
    phonon_dir: PathBuf,
    phonon: Mutex<Option<Box<dyn PresetVoice>>>,
    /// Lazily loaded Pokka Mini or Pokka Full runtime; dropped when another voice or pack is chosen.
    pokka: Mutex<Option<speak::pokka::Pokka>>,
    // Public stock is part of the signed bundle. Never scan it on each capture tick.
    public_stock: std::sync::OnceLock<Vec<String>>,
    load_phonon: PresetLoader,
    pub elevenlabs: ElevenLabs,
    /// ElevenLabs' listing as the menu shows it.
    listing: Mutex<ListState>,
    /// [voices] Own Engine's listing.
    own: Mutex<ListState>,
    ui: Mutex<Option<ui::Ui>>,
    key: Box<dyn Fn() -> Option<String> + Send + Sync>,
    /// Which voice models are on disk, looked up at most every `INSTALLED_EVERY` (bug note 2026-11-04T02-17-22: `route`
    /// runs per capture tick and listed the Drama 3 folder each time).
    installed: Mutex<Option<(std::time::Instant, Installed)>>,
}
/// How long a look at the models folder stands. An install or removal is seen within this.
const INSTALLED_EVERY: std::time::Duration = std::time::Duration::from_secs(30);
#[derive(Clone, Copy, Debug)]
struct Installed {
    phonon_presets: bool,
    drama3: bool,
    pokka_mini: bool,
    pokka_full: bool,
}
#[derive(Default, Clone)]
struct ListState { voices: Vec<ui::speech_voice::ApiVoice>, loading: bool, problem: Option<String> }

impl Voices {
    /// The app's: Phonon S from the bundled `models/phonon-31m-en`, ElevenLabs' real API, the saved key.
    pub fn new(models: &Path) -> Self {
        Self::with(models.join(speak::phonon::MODEL_DIR), Box::new(|dir| Ok(Box::new(speak::phonon::Phonon::load(dir)?) as Box<dyn PresetVoice>)),
            ElevenLabs::new(ELEVENLABS_API), Box::new(saved_key))
    }
    pub fn with(phonon_dir: PathBuf, load_phonon: PresetLoader, elevenlabs: ElevenLabs, key: Box<dyn Fn() -> Option<String> + Send + Sync>) -> Self {
        Self { choice: Mutex::new(VoiceChoice::default()), phonon_dir, phonon: Mutex::new(None), pokka: Mutex::new(None), public_stock: Default::default(), load_phonon, elevenlabs, listing: Default::default(), own: Default::default(), ui: Mutex::new(None), key, installed: Mutex::new(None) }
    }
    pub fn attach_ui(&self, ui: Option<ui::Ui>) {
        *self.ui.lock().unwrap() = ui;
    }
    pub fn choice(&self) -> VoiceChoice {
        self.choice.lock().unwrap().clone()
    }
    /// What speaks: active first-party speech builtin (`phonon`/`drama3`) when selected in the engine catalog,
    /// else the saved legacy choice (with Drama 3 remapped to Phonon S in the public build).
    pub fn route(&self) -> Route {
        self.route_with(&speak::engine::GlobalTransport)
    }
    /// Effective route evaluated against an explicit engine transport (deterministic tests).
    pub fn route_with<T: speak::engine::SpeechTransport>(&self, transport: &T) -> Route {
        let choice = self.choice.lock().unwrap().clone();
        self.route_for_choice(&choice, transport)
    }
    fn effective_preset<'a>(&self, saved: &'a str) -> &'a str {
        if crate::edition::PUBLIC && saved != speak::phonon::DEFAULT_PRESET {
            let stock = self.public_stock.get_or_init(|| self.preset_names());
            if stock.iter().any(|n| n == speak::phonon::DEFAULT_PRESET) && !stock.iter().any(|n| n == saved) {
                return speak::phonon::DEFAULT_PRESET;
            }
        }
        saved
    }
    fn route_for_choice<T: speak::engine::SpeechTransport>(&self, choice: &VoiceChoice, transport: &T) -> Route {
        if choice.route() == Route::None {
            return Route::None;
        }
        if let Some(builtin) = speak::engine::active_builtin_with(transport) {
            return match builtin {
                speak::engine::BuiltinSpeech::Phonon(cfg) => {
                    Route::Phonon(cfg.preset.unwrap_or_else(|| self.effective_preset(&choice.phonon_preset).into()))
                }
                speak::engine::BuiltinSpeech::Drama3(_) => {
                    if self.public() {
                        Route::Phonon(self.effective_preset(&choice.phonon_preset).into())
                    } else {
                        Route::Jarvis
                    }
                }
            };
        }
        match choice.route() {
            Route::Jarvis | Route::Mini if self.public() => {
                if self.installed().pokka_mini {
                    Route::PokkaMini(choice.pokka_voice.clone())
                } else {
                    Route::Phonon(self.effective_preset(&choice.phonon_preset).into())
                }
            }
            Route::Mini if speak::mini::is_unavailable() => {
                if self.installed().pokka_mini {
                    Route::PokkaMini(choice.pokka_voice.clone())
                } else {
                    Route::Phonon(self.effective_preset(&choice.phonon_preset).into())
                }
            }
            Route::PokkaMini(_) if crate::edition::PUBLIC && !self.installed().pokka_mini && self.installed().phonon_presets => {
                Route::Phonon(self.effective_preset(&choice.phonon_preset).into())
            }
            Route::Phonon(name) if crate::edition::PUBLIC => Route::Phonon(self.effective_preset(&name).into()),
            r => r,
        }
    }
    /// True when an external (non-builtin) speech engine package is active.
    pub fn engine_active(&self) -> bool {
        speak::engine::active()
    }
    /// Safe display label for the active non-legacy speech engine package, if any.
    pub fn active_engine_title(&self) -> Option<String> {
        speak::engine::active_label()
    }
    /// Active first-party speech builtin profile (`phonon` or `drama3`), if selected.
    pub fn builtin_profile(&self) -> Option<speak::engine::BuiltinSpeech> {
        speak::engine::active_builtin()
    }
    /// Active first-party `drama3` builtin profile configuration (Jarvis defaults/reference/sample), if selected.
    pub fn drama3_profile(&self) -> Option<speak::engine::Drama3BuiltinConfig> {
        speak::engine::drama3_builtin_config()
    }
    /// Sample/preview text configured by the active speech builtin profile outside app code, if any.
    pub fn sample_text(&self) -> Option<String> {
        self.sample_text_with(&speak::engine::GlobalTransport)
    }
    pub fn sample_text_with<T: speak::engine::SpeechTransport>(&self, transport: &T) -> Option<String> {
        speak::engine::active_builtin_with(transport).and_then(|b| b.sample_text().map(str::to_owned))
    }
    /// The public build: the public edition always (even without its models, VM finding P-02), or Phonon S is
    /// bundled and Drama 3 is not (with neither, as in personal tests, nothing is remapped).
    pub fn public(&self) -> bool {
        crate::edition::PUBLIC || {
            let on_disk = self.installed();
            on_disk.phonon_presets && !on_disk.drama3
        }
    }
    /// Drama 3's model folder beside Phonon S's has files (Toby's personal Mac; never the public build).
    pub(crate) fn mini_models(&self) -> Result<&std::path::Path> {
        self.phonon_dir.parent().context("missing Mini models")
    }
    pub fn mini_installed(&self) -> bool {
        crate::edition::T3_EDITION && !crate::edition::PUBLIC && self.phonon_dir.parent().and_then(|m| personal_root(m, "jarvis-mini")).is_some_and(|m| m.join("jarvis-mini/engine.py").is_file())
    }
    pub fn configure_mini(&self, enabled: bool) {
        if let Some(models) = self.phonon_dir.parent() {
            speak::mini::configure(models, enabled && self.route() == Route::Mini && !self.engine_active());
        }
    }
    pub fn drama3_installed(&self) -> bool {
        !crate::edition::PUBLIC && self.installed().drama3
    }
    pub fn pokka_mini_installed(&self) -> bool {
        self.installed().pokka_mini
    }
    pub fn pokka_full_installed(&self) -> bool {
        self.installed().pokka_full
    }
    fn pokka_dir(&self, pack: speak::pokka::PokkaPack) -> Result<PathBuf> {
        let models = self.phonon_dir.parent().context("missing models directory")?;
        Ok(speak::pokka::model_dir(models, pack))
    }
    fn installed(&self) -> Installed {
        let mut cached = self.installed.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, on_disk)) = *cached {
            if at.elapsed() < INSTALLED_EVERY {
                return on_disk;
            }
        }
        let models = self.phonon_dir.parent();
        let on_disk = Installed {
            phonon_presets: self.phonon_dir.join(speak::phonon::PRESETS_FILE).is_file(),
            drama3: models.and_then(|root| personal_root(root, "drama3")).is_some_and(|m| std::fs::read_dir(m.join("drama3")).is_ok_and(|mut d| d.next().is_some())),
            pokka_mini: models.is_some_and(|m| speak::pokka::PokkaPack::Mini.is_installed(m)),
            pokka_full: models.is_some_and(|m| speak::pokka::PokkaPack::Full.is_installed(m)),
        };
        *cached = Some((std::time::Instant::now(), on_disk));
        on_disk
    }
    /// Settings applied: a voice no longer chosen leaves memory (Phonon S / Pokka).
    pub fn set_choice(&self, choice: VoiceChoice) {
        let next = self.route_for_choice(&choice, &speak::engine::GlobalTransport);
        if !matches!(next, Route::Phonon(_)) {
            self.phonon.lock().unwrap().take();
        }
        if !matches!(next, Route::PokkaMini(_) | Route::PokkaFull(_)) {
            self.pokka.lock().unwrap().take();
        }
        *self.choice.lock().unwrap() = choice;
        self.publish();
    }
    /// Phonon S is in memory now.
    pub fn phonon_loaded(&self) -> bool {
        self.phonon.try_lock().map(|p| p.is_some()).unwrap_or(true)
    }
    /// Unused local voice models leave memory (after the samples' ahead-of-time pass).
    pub fn release_unused(&self) {
        let route = self.route();
        if !matches!(route, Route::Phonon(_)) { self.phonon.lock().unwrap().take(); }
        if !matches!(route, Route::PokkaMini(_) | Route::PokkaFull(_)) { self.pokka.lock().unwrap().take(); }
    }
    fn pokka_slot(&self, pack: speak::pokka::PokkaPack) -> Result<std::sync::MutexGuard<'_, Option<speak::pokka::Pokka>>> {
        let mut slot = self.pokka.lock().unwrap();
        if slot.as_ref().is_some_and(|p| p.pack() != pack) {
            slot.take();
        }
        if slot.is_none() {
            let dir = self.pokka_dir(pack)?;
            let started = std::time::Instant::now();
            let loaded = speak::pokka::Pokka::load(&dir, pack)
                .with_context(|| format!("{} not loaded", pack.title()))?;
            eprintln!(
                "voice: {} loaded in {:.2} s (tier={}, {})",
                pack.title(),
                started.elapsed().as_secs_f64(),
                loaded.tier().as_str(),
                loaded.load_info().tier_note
            );
            *slot = Some(loaded);
        }
        Ok(slot)
    }
    /// Phonon S into memory now (Setup's voice row: learning the chosen voice needs it loaded, and after a relaunch
    /// nothing else may load it before the user's first reply). Nothing while it is loaded or not the voice.
    pub fn load_phonon(&self) -> Result<()> {
        if !matches!(self.route(), Route::Phonon(_)) { return Ok(()) }
        self.phonon_slot(" (Setup learns the voice)").map(drop)
    }
    /// The Phonon S slot, loaded first when empty; `why` ends the log line.
    fn phonon_slot(&self, why: &str) -> Result<std::sync::MutexGuard<'_, Option<Box<dyn PresetVoice>>>> {
        let mut slot = self.phonon.lock().unwrap();
        if slot.is_none() {
            let started = std::time::Instant::now();
            *slot = Some((self.load_phonon)(&self.phonon_dir).context("Phonon S not loaded")?);
            eprintln!("voice: Phonon S loaded in {:.1} s{why}", started.elapsed().as_secs_f64());
        }
        Ok(slot)
    }
    /// Bank lines are Jarvis's recordings: they play only while Jarvis is the effective voice and neither an
    /// external engine nor a non-Jarvis Drama 3 builtin reference override is active.
    pub fn bank_matches(&self) -> bool {
        self.bank_matches_with(&speak::engine::GlobalTransport)
    }
    pub fn bank_matches_with<T: speak::engine::SpeechTransport>(&self, transport: &T) -> bool {
        if transport.active() {
            return false;
        }
        if let Some(speak::engine::BuiltinSpeech::Drama3(cfg)) = speak::engine::active_builtin_with(transport) {
            if !cfg.allows_voice_bank() {
                return false;
            }
        }
        self.route_with(transport) == Route::Jarvis
    }
    /// One sentence through a streaming route (Phonon S, ElevenLabs, Own Engine), resampled and stretched to `rate`.
    /// The route is the caller's explicit choice (a named voice's sample, Loki's voice, the lighter voice, a fallback),
    /// so a custom speech engine never stands in for it. Replies reach the engine once, at the line
    /// (`bridge::speech::LazySynth`); the Voice preview of an active engine goes straight to it (`bridge::voice_preview`).
    pub fn speak_sentence(&self, route: &Route, written: &str, plain: &str, rate: f32, cancel: &dyn Fn() -> bool,
        emit: &mut dyn FnMut(speak::SpeechPacket) -> Result<()>) -> Result<speak::Audio> {
        self.speak_streaming_route(&speak::engine::GlobalTransport, route, written, plain, rate, cancel, emit)
    }
    /// A sentence through the engine `transport` when it is active (falling back to `route` only before the first
    /// audio, never after it or on cancel), else through `route`. Deterministic no-model tests drive it.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn speak_sentence_with_transport<T: speak::engine::SpeechTransport>(
        &self,
        transport: &T,
        route: &Route,
        written: &str,
        plain: &str,
        language: Option<&str>,
        rate: f32,
        cancel: &dyn Fn() -> bool,
        emit: &mut dyn FnMut(speak::SpeechPacket) -> Result<()>,
    ) -> Result<speak::Audio> {
        if transport.active() && !speak::engine::in_fallback() {
            let lang = language.unwrap_or_else(|| if speak::drama3::polish(plain) { "pl" } else { "en" });
            let settings = speak::engine::VoiceSettings::with_rate(rate);
            match speak::engine::stream_sentence_with(
                transport,
                written,
                plain,
                lang,
                &settings,
                speak::engine::DEFAULT_TIMEOUT,
                cancel,
                emit,
            ) {
                Ok(audio) => return Ok(audio),
                Err(speak::engine::ExternalError::Cancelled) => bail!("speech interrupted"),
                Err(speak::engine::ExternalError::Output(err)) => return Err(err),
                Err(speak::engine::ExternalError::AfterAudio(err)) => return Err(err),
                Err(speak::engine::ExternalError::Inactive) => {}
                Err(speak::engine::ExternalError::BeforeAudio(err)) => {
                    eprintln!(
                        "voice: external speech engine failed before audio on \"{}\", falling back: {err:#}",
                        written.chars().take(160).collect::<String>()
                    );
                    return speak::engine::with_fallback_guard(|| {
                        self.speak_streaming_route(transport, route, written, plain, rate, cancel, emit)
                    });
                }
            }
        }
        self.speak_streaming_route(transport, route, written, plain, rate, cancel, emit)
    }
    fn speak_streaming_route<T: speak::engine::SpeechTransport>(
        &self,
        transport: &T,
        route: &Route,
        written: &str,
        plain: &str,
        rate: f32,
        cancel: &dyn Fn() -> bool,
        emit: &mut dyn FnMut(speak::SpeechPacket) -> Result<()>,
    ) -> Result<speak::Audio> {
        match route {
            Route::Mini => {
                let models = self.mini_models()?;
                match speak::voice::stream_sentence(&mut speak::mini::Mini(models), written, plain, rate, cancel, emit) {
                    Ok(audio) => Ok(audio),
                    Err(err) if err.downcast_ref::<speak::gpu_recovery::GpuUnsupported>().is_some() => {
                        let choice = self.choice();
                        let fallback = Route::Phonon(self.effective_preset(&choice.phonon_preset).into());
                        eprintln!("voice: Jarvis Mini unsupported on this Mac ({err:#}); switching permanently to Phonon S");
                        self.speak_streaming_route(transport, &fallback, written, plain, rate, cancel, emit)
                    }
                    Err(err) => Err(err),
                }
            }
            Route::PokkaMini(voice_id) | Route::PokkaFull(voice_id) => {
                let pack = if matches!(route, Route::PokkaFull(_)) {
                    speak::pokka::PokkaPack::Full
                } else {
                    speak::pokka::PokkaPack::Mini
                };
                let mut slot = self.pokka_slot(pack)?;
                let voice = slot.as_mut().unwrap();
                let _ = voice.set_voice(voice_id);
                speak::voice::stream_sentence(voice, written, plain, rate, cancel, emit)
            }
            Route::Phonon(preset) => {
                let mut slot = self.phonon_slot("")?;
                let voice = slot.as_mut().unwrap();
                if let Err(err) = voice.set_preset(preset) {
                    if matches!(
                        speak::engine::active_builtin_with(transport),
                        Some(speak::engine::BuiltinSpeech::Phonon(_))
                    ) {
                        transport.invalidate(speak::engine::INVALID_PROFILE);
                    }
                    return Err(err);
                }
                speak::voice::stream_sentence(voice.as_mut(), written, plain, rate, cancel, emit)
            }
            Route::None => Ok(speak::Audio {
                samples: vec![],
                sample_rate: speak::voice::PLAYBACK_RATE,
                first_audio_ms: 0.0,
                synthesis_ms: 0.0,
            }),
            Route::ElevenLabs(id) => {
                let key = (self.key)().context("Connect ElevenLabs")?;
                let mut voice = ElevenLabsVoice { client: &self.elevenlabs, key, voice: id.clone() };
                speak::voice::stream_sentence(&mut voice, written, plain, rate, cancel, emit)
            }
            Route::Own(id) => {
                let endpoint = crate::own_voice::saved().context("Connect Own Engine")?;
                let mut voice = OwnVoice { endpoint, voice: id.clone() };
                speak::voice::stream_sentence(&mut voice, written, plain, rate, cancel, emit)
            }
            Route::Jarvis => bail!("not a streaming voice"),
        }
    }
    /// ElevenLabs ▸ Connect: the key checked by listing the voices, then saved; the result goes to the key panel.
    pub fn connect_elevenlabs(self: &Arc<Self>, key: String) {
        let me = self.clone();
        std::thread::Builder::new().name("elevenlabs-connect".into()).spawn(move || {
            let result = agent::provider::normalize_key(&key).and_then(|key| {
                let voices = me.elevenlabs.voices(&key)?;
                save_key(&key)?;
                Ok(voices)
            });
            let answer = match result {
                Ok(voices) => {
                    *me.listing.lock().unwrap() = ListState { voices, loading: false, problem: None };
                    Ok(())
                }
                Err(e) => Err(format!("{e:#}")),
            };
            if let Some(u) = *me.ui.lock().unwrap() {
                u.send(ui::UiUpdate::ProviderConnected { provider: ui::speech_voice::ELEVENLABS.into(), result: answer });
            }
            me.publish();
        }).ok();
    }
    pub fn disconnect_elevenlabs(&self) -> Result<()> {
        delete_key()?;
        *self.listing.lock().unwrap() = ListState::default();
        self.publish();
        Ok(())
    }
    /// Lists the account's voices again (menu open, Refresh Voices); a no-op without a key.
    pub fn refresh_elevenlabs(self: &Arc<Self>) {
        let Some(key) = (self.key)() else { return self.publish() };
        {
            let mut listing = self.listing.lock().unwrap();
            if listing.loading { return; }
            listing.loading = true;
        }
        self.publish();
        let me = self.clone();
        std::thread::Builder::new().name("elevenlabs-voices".into()).spawn(move || {
            let result = me.elevenlabs.voices(&key);
            {
                let mut listing = me.listing.lock().unwrap();
                listing.loading = false;
                match result {
                    Ok(voices) => { listing.voices = voices; listing.problem = None; }
                    Err(e) => listing.problem = Some(format!("{e:#}")),
                }
            }
            me.publish();
        }).ok();
    }
    /// [voices] Own Engine ▸ Connect (the key panel's URL and optional key): the server must answer, then the endpoint is
    /// kept and its voices listed; the result goes to the key panel.
    pub fn connect_own(self: &Arc<Self>, url: String, key: String) {
        let me = self.clone();
        std::thread::Builder::new().name("own-voice-connect".into()).spawn(move || {
            let result = crate::own_voice::connect(&url, Some(&key)).and_then(|(endpoint, voices)| { crate::own_voice::save(&endpoint)?; Ok(voices) });
            let answer = match result {
                Ok(voices) => { *me.own.lock().unwrap() = ListState { voices, loading: false, problem: None }; Ok(()) }
                Err(e) => Err(format!("{e:#}")),
            };
            if let Some(u) = *me.ui.lock().unwrap() {
                u.send(ui::UiUpdate::ProviderConnected { provider: ui::speech_voice::OWN_VOICE.into(), result: answer });
            }
            me.publish();
        }).ok();
    }
    pub fn disconnect_own(&self) -> Result<()> {
        crate::own_voice::forget()?;
        *self.own.lock().unwrap() = ListState::default();
        self.publish();
        Ok(())
    }
    /// Own Engine's voices again (menu open, Refresh Voices); a no-op when not connected.
    pub fn refresh_own(self: &Arc<Self>) {
        let Some(endpoint) = crate::own_voice::saved() else { return self.publish() };
        {
            let mut own = self.own.lock().unwrap();
            if own.loading { return; }
            own.loading = true;
        }
        self.publish();
        let me = self.clone();
        std::thread::Builder::new().name("own-voice-voices".into()).spawn(move || {
            let result = crate::own_voice::voices(&endpoint);
            {
                let mut own = me.own.lock().unwrap();
                own.loading = false;
                match result {
                    Ok(voices) => { own.voices = voices; own.problem = None; }
                    Err(e) => own.problem = Some(format!("{e:#}")),
                }
            }
            me.publish();
        }).ok();
    }
    /// The menu's state.
    pub fn ui_state(&self) -> ui::speech_voice::SpeechVoiceState {
        use ui::speech_voice::{ElevenLabsState, LocalVoice, OwnVoiceState, SpeechVoiceState, VoicePreset};
        let choice = self.choice();
        let listing = self.listing.lock().unwrap().clone();
        let own = self.own.lock().unwrap().clone();
        let all = speak::phonon::presets(&self.phonon_dir).unwrap_or_default();
        // The suggested voices, one flat list (no group), then the saved preset if it is another.
        let presets: Vec<VoicePreset> = SUGGESTED_PRESETS.iter().filter_map(|n| all.iter().find(|p| p.name == *n))
            .chain(all.iter().filter(|p| p.name == choice.phonon_preset && !SUGGESTED_PRESETS.contains(&p.name.as_str())))
            .map(|p| VoicePreset { group: String::new(), name: p.name.clone(), desc: p.desc.clone() }).collect();
        let pokka_mini_installed = self.pokka_mini_installed();
        let pokka_full_installed = self.pokka_full_installed();
        let active_pokka_pack = match choice.local {
            LocalModel::PokkaFull if pokka_full_installed => Some(speak::pokka::PokkaPack::Full),
            LocalModel::PokkaMini if pokka_mini_installed => Some(speak::pokka::PokkaPack::Mini),
            _ if pokka_full_installed => Some(speak::pokka::PokkaPack::Full),
            _ if pokka_mini_installed => Some(speak::pokka::PokkaPack::Mini),
            _ => None,
        };
        let pokka_voices: Vec<VoicePreset> = active_pokka_pack
            .and_then(|pack| self.pokka_dir(pack).ok())
            .and_then(|dir| speak::pokka::presets(&dir).ok())
            .unwrap_or_default()
            .into_iter()
            .map(|p| VoicePreset {
                group: p.language_badge(),
                name: p.id,
                desc: p.name,
            })
            .collect();
        SpeechVoiceState {
            api: choice.source == VoiceSource::Api && !choice.own,
            // A Drama 3 choice without its model speaks (and shows) as Pokka Mini (if installed) or Phonon S.
            local: match choice.local {
                LocalModel::Drama3 if choice.mini && self.mini_installed() => LocalVoice::Mini,
                LocalModel::Drama3 if !self.public() => LocalVoice::Drama3,
                LocalModel::Drama3 if pokka_mini_installed => LocalVoice::PokkaMini,
                LocalModel::Drama3 => LocalVoice::Phonon,
                LocalModel::PokkaMini if !pokka_mini_installed && crate::edition::PUBLIC && self.installed().phonon_presets => LocalVoice::Phonon,
                LocalModel::PokkaMini => LocalVoice::PokkaMini,
                LocalModel::PokkaFull => LocalVoice::PokkaFull,
                LocalModel::Phonon => LocalVoice::Phonon,
                LocalModel::None => LocalVoice::None,
            },
            preset: self.effective_preset(&choice.phonon_preset).into(),
            presets,
            everyday: everyday(&all).into_iter().chain(all.iter().filter(|p| p.group == "Characters")
                .map(|p| VoicePreset { group: p.group.clone(), name: p.name.clone(), desc: p.desc.clone() })).collect(),
            elevenlabs: ElevenLabsState {
                connected: (self.key)().is_some(),
                voices: listing.voices,
                loading: listing.loading,
                problem: listing.problem,
                selected: choice.elevenlabs_voice.clone().map(|v| (v.id, v.name)),
            },
            own: choice.own && choice.own_voice.is_some(),
            // Drama 3's assets beside Phonon S's in the models folder (Toby's Mac; not in the public build).
            mini_installed: self.mini_installed(),
            drama3_installed: self.drama3_installed(),
            pokka_mini_installed,
            pokka_full_installed,
            pokka_voice: choice.pokka_voice,
            pokka_voices,
            own_engine: OwnVoiceState {
                endpoint: crate::own_voice::saved().map(|e| e.base),
                voices: own.voices,
                loading: own.loading,
                problem: own.problem,
                selected: choice.own_voice.map(|v| (v.id, v.name)),
            },
        }
    }
    /// Every Phonon S preset's name (Personalise: the agent may pick one outside the suggested four).
    pub fn preset_names(&self) -> Vec<String> {
        speak::phonon::presets(&self.phonon_dir).unwrap_or_default().into_iter().map(|p| p.name).collect()
    }
    pub fn publish(&self) {
        if let Some(u) = *self.ui.lock().unwrap() {
            u.send(ui::UiUpdate::SpeechVoice(self.ui_state()));
        }
    }
}

#[cfg(test)]
#[path = "speech_voice_tests.rs"]
pub(crate) mod tests;

#[test]
#[cfg(all(feature="t3native",not(feature="public")))]
fn mini_selection_and_rollback() {
    use ui::speech_voice::{LocalVoice, SpeechVoiceAction::SetLocal};
    let mut choice=VoiceChoice::default();
    choice.apply(&SetLocal(LocalVoice::Mini));
    assert_eq!(choice.route(), Route::Mini);
    let json=serde_json::to_value(&choice).unwrap();
    assert_eq!(json["local"],"drama3");
    assert_eq!(serde_json::from_value::<VoiceChoice>(json).unwrap().route(), Route::Mini);
    assert!(choice.apply(&SetLocal(LocalVoice::Drama3)));
    assert_eq!(serde_json::from_value::<VoiceChoice>(serde_json::to_value(&choice).unwrap()).unwrap().route(), Route::Jarvis);
}

#[test]
fn personal_model_tree_is_edition_scoped() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let private = root.join("personal");
    std::fs::create_dir_all(private.join("drama3")).unwrap();
    assert_eq!(personal_root(root, "drama3"), (!crate::edition::PUBLIC).then_some(private));
    assert_eq!(personal_root(root, "jarvis-mini"), (!crate::edition::PUBLIC).then(|| root.to_owned()));
}
