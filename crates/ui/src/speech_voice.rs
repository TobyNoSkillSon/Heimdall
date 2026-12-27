//! Speaking ▸ the voice (night 1022 menu): Local (Drama 3, or Phonon S with its presets) or API
//! (ElevenLabs with its voice picker). The app sends the whole state (`UiUpdate::SpeechVoice`); the menu answers with
//! `UiAction::SpeechVoice`. ElevenLabs' key goes through the providers' key panel as provider `ELEVENLABS`
//! (`UiAction::ConnectProviderKey`, answered by `UiUpdate::ProviderConnected`).

/// The key panel's provider id for ElevenLabs.
pub const ELEVENLABS: &str = "elevenlabs";
pub const ELEVENLABS_NAME: &str = "ElevenLabs";
/// Where ElevenLabs keys are made (opened beside the key panel).
pub const ELEVENLABS_KEYS_URL: &str = "https://elevenlabs.io/app/settings/api-keys";
/// [voices] The key panel's provider id for the own speech engine (custom-URL mode, key optional).
pub const OWN_VOICE: &str = "own-voice";
pub const OWN_VOICE_NAME: &str = "Own Voice Engine";
/// [voices] Phonon S's suggested voices ("2–4 suggested voices, mostly male … firm, calm and
/// British-leaning"), chosen from the 37 presets' catalogue descriptions (not by ear): Edwin ("efficient and firm,
/// sincere", UK), Spencer ("slow, patient delivery", UK), Preston ("trim, focused … steady, low-set core", US) and
/// Bryony ("full, rich … softly relaxed", UK, the one woman). The menu shows only these, plus a saved other preset.
pub const SUGGESTED_PRESETS: [&str; 4] = ["Edwin", "Spencer", "Preston", "Bryony"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalVoice {
    /// Drama 3 (Jarvis): the big model, Toby's voice. The personal edition's default.
    Drama3,
    Mini,
    /// Pokka Mini (15 languages, 30 studio voices, ~162 MB). Public edition default.
    PokkaMini,
    /// Pokka Full (25 languages, 40 studio voices, ~497 MB).
    PokkaFull,
    /// Phonon S (31M), with presets (kept compatible when present).
    Phonon,
    /// No spoken voice (silent / skipped in Setup).
    None,
}
/// What the menu shows before the app's first state: the edition's default voice. The public edition defaults to
/// Pokka Mini (with Phonon S kept compatible), so its menu never says Drama 3, even for a moment (VM finding P-02, 28 Oct).
impl Default for LocalVoice {
    fn default() -> Self {
        if cfg!(feature = "public") { LocalVoice::PokkaMini } else { LocalVoice::Drama3 }
    }
}
impl LocalVoice {
    pub const ALL: [LocalVoice; 5] = [
        LocalVoice::Drama3,
        LocalVoice::PokkaMini,
        LocalVoice::PokkaFull,
        LocalVoice::Phonon,
        LocalVoice::Mini,
    ];
    pub fn title(self) -> &'static str {
        match self {
            LocalVoice::Mini => "Jarvis Mini",
            LocalVoice::Drama3 => "Drama 3",
            LocalVoice::PokkaMini => "Pokka Mini",
            LocalVoice::PokkaFull => "Pokka Full",
            LocalVoice::Phonon => "Phonon S",
            LocalVoice::None => "None",
        }
    }
    /// Language coverage badge shown in Setup and Settings for Pokka voice packs (globally neutral).
    pub fn language_badge(self) -> Option<&'static str> {
        match self {
            LocalVoice::PokkaMini => Some("15 languages · 30 voices"),
            LocalVoice::PokkaFull => Some("25 languages · 40 voices"),
            _ => None,
        }
    }
    pub fn is_pokka(self) -> bool {
        matches!(self, LocalVoice::PokkaMini | LocalVoice::PokkaFull)
    }
}

/// One Phonon S preset as the submenu shows it: grouped, named, Gradium's description as the tooltip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoicePreset {
    pub group: String,
    pub name: String,
    pub desc: String,
}

/// One ElevenLabs voice from the account's `/v1/voices`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiVoice {
    pub id: String,
    pub name: String,
    pub desc: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ElevenLabsState {
    pub connected: bool,
    /// The account's voices (empty until listed).
    pub voices: Vec<ApiVoice>,
    pub loading: bool,
    /// Why the list or the key failed, in ElevenLabs' words.
    pub problem: Option<String>,
    /// The chosen voice: id and name (kept while the list is loading or failed).
    pub selected: Option<(String, String)>,
}

/// [voices] Own Engine: a local OpenAI-compatible speech endpoint (`POST <base>/audio/speech`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OwnVoiceState {
    /// The saved base URL ("http://localhost:8880/v1"); `None`: not connected.
    pub endpoint: Option<String>,
    /// The endpoint's voices (its list, else OpenAI's standard names).
    pub voices: Vec<ApiVoice>,
    pub loading: bool,
    pub problem: Option<String>,
    /// The chosen voice: id and name.
    pub selected: Option<(String, String)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpeechVoiceState {
    /// [voices] Own Engine is the chosen source; wins over `api`.
    pub own: bool,
    pub own_engine: OwnVoiceState,
    /// API chosen (else Local).
    pub api: bool,
    pub local: LocalVoice,
    pub preset: String,
    pub presets: Vec<VoicePreset>,
    /// Setup's grid: everyday Phonon S presets first, then any available Characters. Edwin first (`app::speech_voice::everyday`).
    /// The menu keeps `presets`.
    pub everyday: Vec<VoicePreset>,
    pub elevenlabs: ElevenLabsState,
    /// [voices] Drama 3's model is on this Mac (Toby's private voice): its row shows; elsewhere only
    /// public local packs (Pokka Mini/Full, Phonon S) are built in.
    pub drama3_installed: bool,
    pub mini_installed: bool,
    /// Pokka Mini (~162 MB, 15 langs, 30 studio voices, no Polish) is installed on disk.
    pub pokka_mini_installed: bool,
    /// Pokka Full (~497 MB, 25 langs incl. Polish, 40 studio voices) is installed on disk.
    pub pokka_full_installed: bool,
    /// Selected Pokka studio voice preset ID (e.g. `"en-us-f"`, `"en-gb-m"`, `"pl"`).
    pub pokka_voice: String,
    /// Available Pokka studio voice presets for the active/installed Pokka pack (group carries language badge).
    pub pokka_voices: Vec<VoicePreset>,
}
impl SpeechVoiceState {
    /// The presets' groups in first-appearance order with their presets (the submenu's sections).
    pub fn groups(&self) -> Vec<(&str, Vec<&VoicePreset>)> {
        let mut groups: Vec<(&str, Vec<&VoicePreset>)> = vec![];
        for p in &self.presets {
            match groups.iter_mut().find(|(g, _)| *g == p.group) {
                Some((_, list)) => list.push(p),
                None => groups.push((&p.group, vec![p])),
            }
        }
        groups
    }
    /// The ElevenLabs row's detail: the chosen voice, else what it needs.
    pub fn elevenlabs_detail(&self) -> Option<String> {
        let e = &self.elevenlabs;
        if !e.connected {
            return Some("Not Connected".into());
        }
        e.selected.as_ref().map(|(_, name)| name.clone())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpeechVoiceAction {
    /// Local (false) or API (true).
    SetApi(bool),
    SetLocal(LocalVoice),
    /// A Phonon S preset by name (also chooses Phonon S, Local).
    SetPreset(String),
    /// A Pokka studio voice preset by ID (also chooses Pokka Mini or Pokka Full, Local).
    SetPokkaVoice { full: bool, id: String },
    /// An ElevenLabs voice (also chooses API).
    SetElevenLabsVoice { id: String, name: String },
    /// List the account's voices again.
    RefreshElevenLabs,
    DisconnectElevenLabs,
    /// [voices] An Own Engine voice (also chooses Own Engine).
    SetOwnVoice { id: String, name: String },
    DisconnectOwnEngine,
    /// List the own engine's voices again.
    RefreshOwnEngine,
}

/// The everyday presets as the app orders them (voices.json, 4 Nov): Edwin, then US women, UK women, US men, UK men.
const EVERYDAY_DEMO: [&str; 25] = [
    "Edwin", "Zoey", "Juniper", "Everly", "Harper", "Hadley", "Delia", "Maeve", "Freya", "Pippa", "Elodie-Rose", "Imogen", "Lottie",
    "Bryony", "Easton", "Micah", "Trevor", "Russell", "Preston", "Miles", "Alfie", "Hugh", "Spencer", "Toby", "Teddy",
];

/// A demo state for renders: Toby's default (Local, Drama 3) with Phonon S's suggested voices and a connected ElevenLabs.
pub fn demo_speech_voice(api: bool, local: LocalVoice, connected: bool) -> SpeechVoiceState {
    let preset = |group: &str, name: &str, desc: &str| VoicePreset { group: group.into(), name: name.into(), desc: desc.into() };
    let voice = |id: &str, name: &str| ApiVoice { id: id.into(), name: name.into(), desc: String::new() };
    SpeechVoiceState {
        api,
        local,
        // Toby's Mac has Drama 3; the public build does not (renders of other voices show the public menu).
        mini_installed: local == LocalVoice::Mini,
        drama3_installed: local == LocalVoice::Drama3,
        pokka_mini_installed: local == LocalVoice::PokkaMini || cfg!(feature = "public"),
        pokka_full_installed: local == LocalVoice::PokkaFull,
        pokka_voice: "en-us-f".into(),
        pokka_voices: vec![
            preset("EN · US", "en-us-f", "English (US) — Female (Kyutai 3973) · CC0-1.0"),
            preset("EN · UK", "en-gb-m", "English (UK) — Male (VCTK p226) · CC-BY-4.0"),
            preset("EN · US", "en-us-m", "English (US) — Male (LibriSpeech 5105) · CC-BY-4.0"),
            preset("PL", "pl", "Polish — Male (FLEURS-R 1634) · CC-BY-4.0"),
        ],
        preset: "Edwin".into(),
        // [voices] The suggested voices as the app publishes them (Toby, 22:40): one flat list, no groups.
        presets: vec![
            preset("", "Edwin", "Efficient and firm, sincere in attention, with tidy articulation that holds up at phone bandwidth."),
            preset("", "Spencer", "Light and airy, sitting a touch higher, with crisp consonants and a slow, patient delivery."),
            preset("", "Preston", "Trim, focused delivery with clean edges on every consonant and a steady, low-set core."),
            preset("", "Bryony", "Full, rich mid-range tones, softly relaxed and spoken close to the mic."),
        ],
        // Setup's grid: the 25 everyday presets in the app's order (names only; the app sends Gradium's descriptions).
        everyday: EVERYDAY_DEMO.iter().map(|n| preset("", n, "")).collect(),
        elevenlabs: ElevenLabsState {
            connected,
            voices: if connected { vec![voice("21m00Tcm4TlvDq8ikWAM", "Rachel"), voice("pNInz6obpgDQGcFmaJgB", "Adam"), voice("JBFqnCBsd6RMkjVDRZzb", "George")] } else { vec![] },
            loading: false,
            problem: None,
            selected: connected.then(|| ("JBFqnCBsd6RMkjVDRZzb".into(), "George".into())),
        },
        own: false,
        // [voices] A connected own speech engine with three voices (Kokoro-style ids).
        own_engine: OwnVoiceState {
            endpoint: Some("http://localhost:8880/v1".into()),
            voices: vec![voice("af_heart", "Heart"), voice("af_bella", "Bella"), voice("am_adam", "Adam")],
            loading: false,
            problem: None,
            selected: Some(("af_heart".into(), "Heart".into())),
        },
    }
}

/// Built-in Pokka Mini (15 languages) + Pokka Full (+10 languages = 25 total) studio speaker catalogue.
/// Shown in Setup before Pokka weights are downloaded so clean-install users can pick their language & voice immediately.
pub fn default_pokka_catalog() -> Vec<VoicePreset> {
    let p = |name: &str, desc: &str, group: &str| VoicePreset { name: name.into(), desc: desc.into(), group: group.into() };
    vec![
        // English (4)
        p("Nova", "English (US) \u{b7} warm female", "EN"),
        p("Owen", "English (UK) \u{b7} crisp male", "EN"),
        p("Liam", "English (US) \u{b7} calm male", "EN"),
        p("Aria", "English (US) \u{b7} bright female", "EN"),
        // French (2)
        p("Camille", "French \u{b7} natural female", "FR"),
        p("Theo", "French \u{b7} calm male", "FR"),
        // German (2)
        p("Lukas", "German \u{b7} clear male", "DE"),
        p("Hannah", "German \u{b7} warm female", "DE"),
        // Spanish (2)
        p("Mateo", "Spanish \u{b7} warm male", "ES"),
        p("Sofia", "Spanish \u{b7} clear female", "ES"),
        // Italian (2)
        p("Giulia", "Italian \u{b7} warm female", "IT"),
        p("Marco", "Italian \u{b7} natural male", "IT"),
        // Portuguese (2)
        p("Rafael", "Portuguese \u{b7} warm male", "PT"),
        p("Beatriz", "Portuguese \u{b7} bright female", "PT"),
        // Russian (2)
        p("Dmitri", "Russian \u{b7} steady male", "RU"),
        p("Elena", "Russian \u{b7} clear female", "RU"),
        // Arabic (2)
        p("Tariq", "Arabic \u{b7} calm male", "AR"),
        p("Layla", "Arabic \u{b7} warm female", "AR"),
        // Chinese (2)
        p("Lin", "Chinese \u{b7} clear female", "ZH"),
        p("Wei", "Chinese \u{b7} steady male", "ZH"),
        // Japanese (2)
        p("Hana", "Japanese \u{b7} studio female", "JA"),
        p("Kenji", "Japanese \u{b7} calm male", "JA"),
        // Korean (2)
        p("Minji", "Korean \u{b7} bright female", "KO"),
        p("Joon", "Korean \u{b7} clear male", "KO"),
        // Hindi (2)
        p("Ananya", "Hindi \u{b7} warm female", "HI"),
        p("Aarav", "Hindi \u{b7} natural male", "HI"),
        // Czech (2)
        p("Tereza", "Czech \u{b7} clear female", "CS"),
        p("Jakub", "Czech \u{b7} steady male", "CS"),
        // Ukrainian (2)
        p("Olena", "Ukrainian \u{b7} warm female", "UK"),
        p("Taras", "Ukrainian \u{b7} crisp male", "UK"),
        // Persian (2)
        p("Sara", "Persian \u{b7} natural female", "FA"),
        p("Darius", "Persian \u{b7} calm male", "FA"),
        // --- Pokka Full additional 10 languages ---
        p("Kerem", "Turkish \u{b7} natural male", "TR"),
        p("Elif", "Turkish \u{b7} warm female", "TR"),
        p("Sari", "Indonesian \u{b7} clear female", "ID"),
        p("Budi", "Indonesian \u{b7} steady male", "ID"),
        p("Klara", "Polish \u{b7} studio female", "PL"),
        p("Marek", "Polish \u{b7} warm male", "PL"),
        p("Zofia", "Polish \u{b7} bright female", "PL"),
        p("Piotr", "Polish \u{b7} crisp male", "PL"),
        p("Lotte", "Dutch \u{b7} warm female", "NL"),
        p("Bram", "Dutch \u{b7} calm male", "NL"),
        p("Linh", "Vietnamese \u{b7} clear female", "VI"),
        p("Minh", "Vietnamese \u{b7} steady male", "VI"),
        p("Wing", "Cantonese \u{b7} crisp female", "YUE"),
        p("Ka", "Cantonese \u{b7} calm male", "YUE"),
        p("Astrid", "Swedish \u{b7} crisp female", "SV"),
        p("Erik", "Swedish \u{b7} clear male", "SV"),
        p("Zara", "Urdu \u{b7} warm female", "UR"),
        p("Bilal", "Urdu \u{b7} steady male", "UR"),
        p("Mali", "Thai \u{b7} bright female", "TH"),
        p("Niran", "Thai \u{b7} calm male", "TH"),
        p("Anika", "Bengali \u{b7} warm female", "BN"),
        p("Rohan", "Bengali \u{b7} clear male", "BN"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn default_pokka_catalog_covers_all_25_languages() {
        let cat = default_pokka_catalog();
        assert_eq!(cat.len(), 54);
        let mut langs: Vec<&str> = cat.iter().map(|p| p.group.as_str()).collect();
        langs.sort_unstable();
        langs.dedup();
        assert_eq!(langs.len(), 25);
        assert!(langs.contains(&"EN") && langs.contains(&"PL") && langs.contains(&"BN"));
    }
    #[test]
    fn groups_keep_file_order_and_details_say_what_is_missing() {
        let s = demo_speech_voice(false, LocalVoice::Phonon, false);
        let groups: Vec<&str> = s.groups().iter().map(|(g, _)| *g).collect();
        // The suggested voices are one flat list.
        assert_eq!(groups, [""]);
        assert_eq!(s.presets.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Edwin", "Spencer", "Preston", "Bryony"]);
        assert_eq!(s.elevenlabs_detail().as_deref(), Some("Not Connected"));
        let c = demo_speech_voice(true, LocalVoice::Drama3, true);
        assert_eq!(c.elevenlabs_detail().as_deref(), Some("George"));
    }
}

#[cfg(test)]
mod default_tests {
    #[test]
    fn the_menu_starts_on_the_editions_default_voice() {
        let want = if cfg!(feature = "public") { super::LocalVoice::PokkaMini } else { super::LocalVoice::Drama3 };
        assert_eq!(super::SpeechVoiceState::default().local, want);
    }
}
