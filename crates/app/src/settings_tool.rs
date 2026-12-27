//! The agent's `settings` tool ("the agent can change any Heimdall setting … that's kind of the
//! whole point"): every setting the menu shows, read with `get` and `list` and changed with `set`.
//!
//! A change is planned here as the very `ui::UiAction`s the menu's rows send, checked against what the menu offers
//! (the microphones and apps it lists, the added models, the voices), and then handed to the menu's own callback
//! (`McpActions::menu`, the app's `ui_action_callback`): the Agent and Listening latches, the live loop, the pipeline's
//! `action`, `apply_menu_settings` and the save all run as for a click, and the app's answer redraws the menu.
//!
//! The agent never switches itself off on its own: `agent` false (and the engine off while the agent runs on it) needs
//! `owner_asked` with his words, which must be in one of his recent lines (spoken or typed); an allowed change is logged
//! (`agent_off_check`, `Pipeline::record_agent_off`).
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use ui::UiAction;

use crate::settings::Settings;

/// What the tool reads: the settings and what the menu currently lists. Built on the pipeline thread.
#[derive(Clone, Debug)]
pub struct View {
    pub settings: Settings,
    /// The Agent tile is off (the latch, as the menu shows it).
    pub agent_off: bool,
    /// Listening is on (Heimdall On).
    pub listening: bool,
    /// The Microphone submenu's devices and choices.
    pub microphones: ui::Microphones,
    /// The App Audio submenu's apps.
    pub apps: ui::AppAudio,
    pub voices: ui::speech_voice::SpeechVoiceState,
    /// Every Phonon S preset name (the suggested ones and the rest).
    pub presets: Vec<String>,
    /// The built-in engine's models: (id, label).
    pub engine_models: Vec<(String, String)>,
    /// Agent ▸ Model ▸ Claude Code subscription's rows: T3's Claude models and accounts (provider instances), as the menu lists
    /// them (`crate::relay_catalog`); empty until T3 answered.
    pub relay_models: Vec<ui::RelayModel>,
    pub relay_accounts: Vec<ui::RelayAccount>,
    pub data: std::path::PathBuf,
    /// Toby's recent lines, spoken and typed, newest last: what `owner_asked` must quote.
    pub recent_user: Vec<String>,
    /// Camera ▸ the cameras connected now (personal edition; empty in the public one).
    pub cameras: ui::Cameras,
}

/// One row of the catalog: the key, its section in the menu, and what `set` takes.
#[derive(Clone, Copy)]
pub struct Key {
    pub key: &'static str,
    pub section: &'static str,
    pub takes: &'static str,
    /// `item` names the microphone, app or task.
    pub item: bool,
    /// Only the personal edition offers it (the phone's `reply_to`, the camera's `camera`).
    pub personal: bool,
}

const fn k(key: &'static str, section: &'static str, takes: &'static str, item: bool) -> Key {
    Key { key, section, takes, item, personal: false }
}
/// A key only the personal edition offers.
const fn personal(key: &'static str, section: &'static str, takes: &'static str) -> Key {
    Key { key, section, takes, item: false, personal: true }
}

/// Every setting, in menu order. `agent::mcp_contract::SETTINGS_KEYS` lists the same keys (a test holds them equal).
/// The public edition has no phone or camera recording, so it leaves out the personal keys (`reply_to`, `camera`).
/// Heimdall T3 keeps the personal catalog (the prompt names its keys in every edition); `plan` refuses `T3_NOT_HERE`.
pub const KEYS: &[Key] = if crate::edition::PUBLIC { &PUBLIC_KEYS } else { ALL_KEYS };
const fn public_count() -> usize {
    let (mut i, mut n) = (0, 0);
    while i < ALL_KEYS.len() {
        if !ALL_KEYS[i].personal {
            n += 1;
        }
        i += 1;
    }
    n
}
const PUBLIC_KEYS: [Key; public_count()] = {
    let mut out = [k("", "", "", false); public_count()];
    let (mut i, mut j) = (0, 0);
    while i < ALL_KEYS.len() {
        if !ALL_KEYS[i].personal {
            out[j] = ALL_KEYS[i];
            j += 1;
        }
        i += 1;
    }
    out
};
/// The speaking models `speaking_model` takes: Drama 3 is a personal-edition voice.
const SPEAKING_MODELS: &str = if crate::edition::PUBLIC { "pokka_mini, pokka_full, phonon, own_engine, elevenlabs" } else if crate::edition::T3_EDITION { "jarvis_mini, drama3, pokka_mini, pokka_full, phonon, own_engine, elevenlabs" } else { "drama3, pokka_mini, pokka_full, phonon, own_engine, elevenlabs" };
const ALL_KEYS: &[Key] = &[
    k("listening", "Tiles", "true or false", false),
    k("seeing", "Tiles", "true or false", false),
    k("speaking", "Tiles", "true or false: your voice on or off", false),
    k("agent", "Tiles", "true or false; false needs owner_asked", false),
    k("engine", "Tiles", "true or false: the built-in inference engine; true also makes its model yours, as in the menu", false),
    k("microphone", "Listening", "a microphone's name, or \"built-in\"", false),
    k("extra_microphone", "Listening", "item: a microphone's name; value true or false", true),
    k("app_audio", "Listening", "item: an app's name; value true (recorded) or false", true),
    k("recording_resolution", "Seeing", "540p, 720p, half, native", false),
    k("recording_fps", "Seeing", "frames per second: 1, 2, 5 or 10", false),
    k("islands_on_streams", "Seeing", "true or false", false),
    // ---- Camera and gaze (personal edition, night 1120): Seeing's camera switch; Seeing off always cuts it. ----
    personal("camera", "Camera", "true or false: the camera (records camera footage only while the screen is recorded; where {user} looks only with eye_tracking on); on when {user} asks for it, off when they ask; needs nothing"),
    // Camera ▸ which camera and Show Gaze (bug notes 2026-11-20T13-35-29, 13-34-01).
    k("camera_device", "Camera", "built-in (the Mac's own camera above the screen, the default), or a camera's name as Camera lists it; needs nothing", false),
    // Camera ▸ Eye Tracking (Toby, 22 Nov 19:41): the camera records on its own; gaze only with this on.
    personal("eye_tracking", "Camera", "true or false: eye tracking (Camera ▸ Eye Tracking; \"eye tracking on/off\"): where {user} looks is worked out from the camera and recorded only while it is on; off, the camera only records footage; show_gaze and gaze calibration need it on; off by default; needs nothing"),
    personal("show_gaze", "Camera", "true or false: the live marker on the screen where {user}'s gaze is estimated, with the circle that holds it 9 times in 10 (\"show gaze\", \"hide gaze\"); drawing only; shows nothing while eye_tracking is off; needs nothing"),
    k("agent_model", "Agent", "local, an engine model, or an added model's name or id", false),
    k("agent_thinking", "Agent", "the selected model's thinking level", false),
    k("agent_speed", "Agent", "standard or fast: fast asks the Codex subscription or the OpenAI API for the priority tier (an API key bills priority rates); other providers ignore it; only when {user} asks", false),
    k("agent_context", "Agent", "the selected model's context in tokens (it snaps to the menu's nearest stop)", false),
    k("agent_relay", "Agent", "true or false: Claude Code subscription answers as you (Agent ▸ Model ▸ Claude Code subscription); false goes back to agent_model's row", false),
    k("agent_relay_model", "Agent", "a Claude model T3 lists (id or name); also turns Claude Code subscription on, as its row does", false),
    k("agent_relay_account", "Agent", "automatic, or a Claude account T3 lists (instance id or name); also turns Claude Code subscription on, as its row does", false),
    // ---- Loki, Heimdall's private mode (docs/personal/loki.md) ----
    personal("private_agent", "Loki", "true or false: Loki, the private mode ({user} says \"switch to Loki\" or \"go private\", or Agent ▸ Talk to Loki); on by default; needs nothing"),
    personal("private_agent_model", "Loki", "heimdall (the same model as yours, the default), or a model T3 lists (id or name): Loki's next turn runs there, on a new thread; needs nothing"),
    personal("private_agent_voice", "Loki", "default (Hugh, a Phonon S stock voice; never yours, never a quoted voice), or another Phonon S voice's name: the voice Loki speaks in; needs nothing"),
    // night1111 computer control
    k("computer_control", "Agent", "true or false: Control Apps, your computer tool's presses, menus and clicks (typing works without it); turn it on when {user}'s request needs it; needs nothing", false),
    // ---- night1130 accounts-routing ---- Toby, 30 Nov 10:05: "only this, that and that sub is available to you".
    k("allowed_accounts", "Agent", "the T3 accounts (provider instances) you may use by yourself for tasks, the crew, background jobs and the relay: ids or names T3 lists, comma-separated, or all for every one; enforced in code; set it only as {user} says, and ask {user} before you need an account off it; an account that cannot answer (payment, sign-in) stays on it and is skipped by itself", false),
    k("name", "Personalisation", "your name, also your wake word", false),
    k("user_name", "Personalisation", "what you call the user", false),
    k("icon", "Personalisation", "helmet, an SF Symbol name, an absolute PNG/PDF/SVG path, or SVG source", false),
    k("speaking_model", "Personalisation", SPEAKING_MODELS, false),
    k("voice", "Personalisation", "a voice of the speaking model", false),
    k("voice_speed", "Personalisation", "percent of natural speed, 80 to 160", false),
    k("wake_sound", "Personalisation", "true or false", false),
    k("ack_delay", "Personalisation", "seconds of quiet after {user} stops talking before your short spoken acknowledgement and the notch's thinking animation, 0 to 10 (2 or 2.5)", false),
    k("background_model", "Background Tasks", "provider/id, local/<engine model>, or t3:<instance>/<model> (a coding-agent instance T3 lists, no key: t3:<instance id>/<model id> as get shows them); add @<level> for that model's thinking level (@default: each task's own); with item a task (islands, plan, goals, voice_names, day_timeline, suggestions; suggestions never on t3): that task's own model, or shared for Background Tasks ▸ Model; with item paid_fallback true or false: whether a background task whose backend ran out may end on the Anthropic API key, which costs money (off by default; only when {user} asks)", false),
    k("background_task", "Background Tasks", "item: islands, plan, goals, voice_names, day_timeline or suggestions, or all for every background job at once (each keeps its own switch); value true or false", true),
    k("show_islands", "Windows", "true or false", false),
    // islands display (night 1107, bug note 2026-11-07T02-02-35)
    k("islands_display", "Windows", "follow (the islands follow the pointer), or a connected display's name, which locks the notch island and the floating islands there; a part of the name is fine", false),
    k("launch_at_login", "System", "true or false", false),
    #[cfg(feature = "public")]
    k("archive_search", "Archive", "enable (download and activate EmbeddingGemma 2, 1.53 GB) or backfill (index all history)", false),
    // night1113 reply route (bug note 2026-11-12T07-39-36)
    personal("reply_to", "Phone", "phone (\"answer on the phone\": every reply and notice goes to the phone until {user} is back at the Mac or home), mac (\"answer on the Mac\": on the Mac even while they are away, until they next leave) or auto (where they are decides); a message from the phone is always answered on the phone"),
    // Decider ▸ version (7 Dec 2026, Toby 13:52: "let's swap in the mmBERT"): V8 a spoken request away.
    personal("decider_model", "Decider", if cfg!(feature = "t3native") { "v11 (opt-in mmBERT), v10 (default and rollback), v9, v8, v7, v6 or v5. Swaps immediately. Only when {user} asks." } else { "v10 (T3 default, mmBERT INT8), v9 (mmBERT BF16) or v8 (Decider V8, its rollback; v7, v6 and v5 are older): which trained decider hears every line and decides when to wake you; it swaps at once; only when {user} asks" }),
];

// ---- t3native ----
/// The keys the relay-only app refuses (docs/editions.md): the engine and the built-in agent's model settings.
pub const T3_NOT_HERE: [&str; 5] = ["engine", "agent_model", "agent_thinking", "agent_speed", "agent_context"];
/// The relay-only app's name in its refusals: plain "Heimdall" in Heimdall T3 and the public edition since 4 Dec.
const RELAY_APP: &str = "Heimdall";
const T3_NOT_HERE_WHY: &str = "This Heimdall has no built-in engine or provider; its agent is the T3 relay thread, whose model and account are agent_relay_model and agent_relay_account";

// ---- Review 1111 (switch confirmation): a settings change the agent made itself. ----
/// When the agent's `settings` tool last sent a change to the menu (ms; 0 none). The menu applies it like Toby's click,
/// so the switch confirmation asks here whether the change it confirms was the agent's (`take_agent_set`).
static AGENT_SET_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// How long after the tool's send its change counts as the agent's (the menu applies it within a second or two).
const AGENT_SET_WINDOW_MS: u64 = 10_000;
/// The agent's `settings` tool is sending a change to the menu now.
pub fn mark_agent_set() {
    AGENT_SET_MS.store(agent::now_ms(), std::sync::atomic::Ordering::Release);
}
/// Whether the change being applied is the agent's: one sent in the last `AGENT_SET_WINDOW_MS`, taken once.
pub fn take_agent_set() -> bool {
    let at = AGENT_SET_MS.swap(0, std::sync::atomic::Ordering::AcqRel);
    at != 0 && agent::now_ms().saturating_sub(at) < AGENT_SET_WINDOW_MS
}
// ---- end review 1111 ----

// ---- Review 19 Nov (S2): a Control Apps change the agent made itself ----
/// When the agent's `settings` tool last sent a `computer_control` change (ms; 0 none), so the menu's handler can tell
/// Toby's own click off from the agent's (`take_agent_control`).
static AGENT_CONTROL_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// The agent's `settings` tool is sending a `computer_control` change to the menu now.
pub fn mark_agent_control() {
    AGENT_CONTROL_MS.store(agent::now_ms(), std::sync::atomic::Ordering::Release);
}
/// Whether the Control Apps change being applied is the agent's: one sent in the last `AGENT_SET_WINDOW_MS`, taken once.
pub fn take_agent_control() -> bool {
    let at = AGENT_CONTROL_MS.swap(0, std::sync::atomic::Ordering::AcqRel);
    at != 0 && agent::now_ms().saturating_sub(at) < AGENT_SET_WINDOW_MS
}
// ---- gates-1123 (lab/gates-1123.md) ----
// Toby, 22 Nov 20:51: "whenever you implement a feature like the gestures, oh you need to say that use gestures now …
// there is no purpose … you don't need this kind of like a check … It's ridiculous." The camera, another camera and
// Control Apps after his own off took his quoted words (`owner_asked`); they are switches like any other now. An on
// switch means on. Only turning the agent itself off still needs his words (`agent_off_check`).
// ---- end gates-1123 ----

/// The camera `picked` names as `camera_device` reads it: "built-in (MacBook Pro Camera)", or the pick's name.
fn camera_name(cameras: &ui::Cameras, picked: Option<&str>) -> String {
    let built_in = cameras.devices.iter().find(|c| c.built_in).map(|c| c.name.clone());
    match picked {
        None => built_in.map_or_else(|| "built-in".into(), |n| format!("built-in ({n})")),
        Some(id) => cameras.devices.iter().find(|c| c.id == id).map_or_else(|| "a camera not connected now; the built-in one stands in".into(), |c| c.name.clone()),
    }
}

pub fn key(name: &str) -> Result<&'static Key> {
    KEYS.iter().find(|k| k.key == name).with_context(|| format!("NOT_CHANGED: no setting {name}; call settings with action list"))
}

fn on_off(b: bool) -> Value {
    Value::Bool(b)
}

fn resolution_name(r: ui::ScreenResolution) -> &'static str {
    match r {
        ui::ScreenResolution::P540 => "540p",
        ui::ScreenResolution::P720 => "720p",
        ui::ScreenResolution::P1080 => "1080p",
        ui::ScreenResolution::HalfNative => "half",
        ui::ScreenResolution::Native => "native",
    }
}

/// `background_model`'s item for the fallback's paid step.
fn paid_item(item: &str) -> bool { matches!(fold(item).as_str(), "paidfallback" | "fallbackpaid" | "paid") }

fn task_key(t: ui::BackgroundTask) -> &'static str {
    t.key()
}

fn mic_title(m: &ui::Microphone) -> String {
    if m.built_in { format!("{} (built-in)", m.name) } else { m.name.clone() }
}

impl View {
    fn model_name(&self) -> String {
        match &self.settings.agent_model {
            agent::provider::AgentModel::Local => {
                let id = &self.settings.engine_model;
                // No model loaded yet: the engine itself.
                if id.is_empty() { return "local".into(); }
                let label = self.engine_models.iter().find(|(i, _)| i == id).map_or(id.as_str(), |(_, l)| l.as_str());
                format!("local/{label}")
            }
            agent::provider::AgentModel::Api { provider, id } => {
                let name = self.settings.api_models.iter().find(|m| m.key() == (provider.as_str(), id.as_str())).map_or(id.as_str(), |m| m.name.as_str());
                format!("{provider}/{name}")
            }
            agent::provider::AgentModel::Unchosen => "none".into(),
        }
    }
    fn thinking(&self) -> String {
        match self.settings.selected_api_model() {
            Some(m) if !self.settings.agent_model.is_local() => m.thinking_level(None).to_string(),
            _ => self.settings.engine_thinking_level().to_string(),
        }
    }
    fn context(&self) -> Option<u64> {
        match self.settings.selected_api_model() {
            Some(m) if !self.settings.agent_model.is_local() => Some(m.budget()),
            _ => self.settings.engine_context.get(&self.settings.engine_model).copied(),
        }
    }
    fn primary_microphone(&self) -> String {
        let id = self.microphones.primary.as_ref().or(self.microphones.in_use.as_ref());
        id.and_then(|id| self.microphones.devices.iter().find(|d| &d.id == id)).map_or_else(|| "built-in".into(), mic_title)
    }

    /// The current value of `key` (`item` for per-item settings: None lists them all).
    pub fn get(&self, key: &str, item: Option<&str>) -> Result<Value> {
        let s = &self.settings;
        self::key(key)?;
        Ok(match key {
            "listening" => on_off(self.listening),
            "seeing" => on_off(!s.screen_off),
            "speaking" => on_off(s.speak_replies),
            "agent" => on_off(!self.agent_off),
            "engine" => on_off(s.engine_on),
            "microphone" => json!(self.primary_microphone()),
            "extra_microphone" => match item {
                Some(name) => on_off(self.microphones.extras.contains(&find_microphone(&self.microphones, name)?.id)),
                None => json!(self.microphones.devices.iter().filter(|d| self.microphones.extras.contains(&d.id)).map(mic_title).collect::<Vec<_>>()),
            },
            "app_audio" => match item {
                Some(name) => on_off(find_app(&self.apps, name)?.recorded),
                None => json!(self.apps.apps.iter().filter(|a| a.recorded).map(|a| a.name.clone()).collect::<Vec<_>>()),
            },
            "recording_resolution" => json!(resolution_name(s.screen.ui().resolution)),
            "recording_fps" => json!(s.screen.fps),
            "islands_on_streams" => on_off(s.islands_on_streams),
            "private_agent" => on_off(s.private_agent),
            "private_agent_model" => json!(s.private_agent_model.as_deref().unwrap_or(LOKI_SAME)),
            "private_agent_voice" => json!(s.private_agent_voice.as_deref().unwrap_or(AUTOMATIC_VOICE)),
            "camera" => on_off(s.camera), // camera and gaze (night 1120)
            "camera_device" => json!(camera_name(&self.cameras, s.camera_device.as_deref())),
            "show_gaze" => on_off(s.show_gaze),
            "eye_tracking" => on_off(s.eye_tracking),
            "computer_control" => on_off(s.computer_control), // night1111 computer control
            "agent_model" => json!(self.model_name()),
            "agent_thinking" => json!(self.thinking()),
            "agent_context" => self.context().map_or(json!("the whole window"), |t| json!(t)),
            "agent_relay" => on_off(s.agent_relay),
            // `None` runs T3's first model, as the menu's checked row shows.
            "agent_relay_model" => json!(s.agent_relay_model.clone().or_else(|| self.relay_models.first().map(|m| m.id.clone())).unwrap_or_else(|| "T3's first Claude model".into())),
            "agent_relay_account" => json!(s.agent_relay_account.as_deref().unwrap_or(AUTOMATIC)),
            "name" => json!(s.identity.name),
            "user_name" => json!(s.identity.user_name),
            "icon" => json!(match &s.identity.icon {
                ui::identity::Icon::Helmet => "helmet".to_string(),
                ui::identity::Icon::Symbol { name } => name.clone(),
                ui::identity::Icon::Image { path } => path.display().to_string(),
            }),
            "speaking_model" => json!(speaking_model(&self.voices)),
            "voice" => json!(crate::identity::voice_line(&self.voices)),
            "voice_speed" => json!(s.voice_speed_percent),
            "wake_sound" => on_off(s.wake_sound),
            "ack_delay" => seconds_value(s.ack_delay_ms),
            "agent_speed" => json!(s.agent_speed),
            "background_model" if item.is_some_and(paid_item) => on_off(s.background_fallback_paid),
            "background_model" if item.is_some() => {
                let task = find_task(item.unwrap())?;
                match s.task_models.iter().find(|m| m.task == task.key()) {
                    Some(m) => json!(format!("{}/{}", m.provider, m.id)),
                    None => json!("shared"),
                }
            }
            "background_model" => {
                let m = &s.background_model;
                let level = s.background_efforts.iter().find(|e| e.provider == m.provider && e.id == m.id).map(|e| format!("@{}", e.level)).unwrap_or_default();
                json!(format!("{}/{}{level}", m.provider, m.id))
            }
            "background_task" => match item {
                // ---- night1130 accounts-routing ---- All Background Tasks.
                Some(name) if all_item(name) => on_off(!s.background_all_off),
                Some(name) => {
                    let task = task_key(find_task(name)?);
                    on_off(!s.background_off.iter().any(|k| k == task))
                }
                None => json!(ui::BackgroundTask::ALL.iter().filter(|t| !s.background_off.iter().any(|k| k == t.key())).map(|t| t.key()).collect::<Vec<_>>()),
            },
            "show_islands" => on_off(!s.islands_hidden),
            // ---- night1130 accounts-routing ----
            "allowed_accounts" if s.allowed_accounts.is_empty() => json!(ALL_ACCOUNTS),
            "allowed_accounts" => json!(s.allowed_accounts),
            "islands_display" => json!(s.islands_display_lock().as_deref().unwrap_or(ui::islands_display::FOLLOW)),
            "launch_at_login" => on_off(s.launch_at_login),
            "archive_search" => json!(if crate::embeddings::available() { "Meaning search enabled" } else { crate::embeddings::KEYWORD_ONLY }),
            "reply_to" => json!(crate::remote::reply_to()), // night1113 reply route
            "decider_model" => json!(s.decider_model.key()),
            other => bail!("NOT_CHANGED: no setting {other}; call settings with action list"),
        })
    }

    /// The choices `set` takes for `key`, in words (empty when the value says it all).
    pub fn choices(&self, key: &str) -> String {
        match key {
            "microphone" | "extra_microphone" => self.microphones.devices.iter().filter(|d| d.connected).map(mic_title).collect::<Vec<_>>().join(", "),
            "app_audio" => {
                let mut names: Vec<String> = self.apps.apps.iter().map(|a| a.name.clone()).collect();
                names.sort_by_key(|n| n.to_lowercase());
                names.join(", ")
            }
            "agent_model" => {
                let mut names: Vec<String> = self.engine_models.iter().map(|(_, l)| format!("local/{l}")).collect();
                names.extend(self.settings.api_models.iter().filter(|m| m.unsupported().is_none()).map(|m| format!("{}/{}", m.provider, m.name)));
                names.join(", ")
            }
            "agent_relay_model" => self.relay_models.iter().map(|m| format!("{} ({})", m.id, m.name)).collect::<Vec<_>>().join(", "),
            "agent_relay_account" => std::iter::once(AUTOMATIC.to_string()).chain(self.relay_accounts.iter().map(|a| format!("{} ({})", a.id, a.name))).collect::<Vec<_>>().join(", "),
            "agent_thinking" => match self.settings.selected_api_model() {
                Some(m) if !self.settings.agent_model.is_local() => m.thinking_levels(None).join(", "),
                _ => agent::provider::LOCAL_THINKING.join(", "),
            },
            "agent_context" => match self.settings.selected_api_model() {
                Some(m) if !self.settings.agent_model.is_local() => m.context_steps().iter().map(u64::to_string).collect::<Vec<_>>().join(", "),
                _ => String::new(),
            },
            "speaking_model" | "voice" | "icon" => crate::identity::choices(&self.voices),
            "background_task" => ui::BackgroundTask::ALL.map(task_key).join(", ") + ", all",
            "allowed_accounts" => std::iter::once(ALL_ACCOUNTS.to_string()).chain(self.relay_accounts.iter().map(|a| format!("{} ({})", a.id, a.name))).collect::<Vec<_>>().join(", "), // night1130 accounts-routing
            "islands_display" => std::iter::once(ui::islands_display::FOLLOW.to_string()).chain(ui::islands_display::connected()).collect::<Vec<_>>().join(", "),
            "reply_to" => "phone, mac, auto".into(), // night1113 reply route
            "decider_model" => if cfg!(feature="t3native") {"v11, v10, v9, v8, v7, v6, v5".into()} else {"v9, v8, v7, v6, v5".into()},
            // The T3 instances and their levels as T3 last listed them (Background Tasks ▸ Model's T3 rows).
            "background_model" => crate::background_call::t3::instances().iter().flat_map(|i| i.models.iter().map(move |m| {
                let levels = if m.efforts.is_empty() { String::new() } else { format!(" @{}", m.efforts.join("|")) };
                format!("{}{}/{}{levels}", ui::T3_PROVIDER_PREFIX, i.instance, m.id)
            })).collect::<Vec<_>>().join(", "),
            _ => String::new(),
        }
    }

    /// Every setting with its value, by section: `list`'s answer.
    pub fn list(&self) -> String {
        let mut out = String::new();
        let mut section = "";
        for k in KEYS {
            if k.section != section {
                section = k.section;
                out.push_str(&format!("{}{section}:", if out.is_empty() { "" } else { "\n" }));
            }
            let value = self.get(k.key, None).map_or_else(|e| format!("({e})"), |v| show(&v));
            out.push_str(&format!(" {}={value};", k.key));
        }
        out.push_str("\nUse get with a key for its choices.");
        out
    }
}

/// A value as the agent reads it: strings bare, lists comma-separated.
pub fn show(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) if a.is_empty() => "none".into(),
        Value::Array(a) => a.iter().map(show).collect::<Vec<_>>().join(", "),
        other => other.to_string(),
    }
}

fn speaking_model(v: &ui::speech_voice::SpeechVoiceState) -> &'static str {
    if v.own {
        return "own_engine";
    }
    if v.api {
        return "elevenlabs";
    }
    match v.local {
        ui::speech_voice::LocalVoice::Phonon => "phonon",
        ui::speech_voice::LocalVoice::PokkaMini => "pokka_mini",
        ui::speech_voice::LocalVoice::PokkaFull => "pokka_full",
        ui::speech_voice::LocalVoice::Mini => "jarvis_mini",
        ui::speech_voice::LocalVoice::Drama3 => "drama3",
        ui::speech_voice::LocalVoice::None => "none",
    }
}

/// Lower case, letters and digits only: "MacBook Pro Microphone" and "macbook pro microphone" are one name.
fn fold(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// A name the user said, matched as the menu shows names: exact (folded) first, then the one name that contains it.
fn by_name<'a, T>(items: &'a [T], name: &str, title: impl Fn(&T) -> String, what: &str) -> Result<&'a T> {
    let want = fold(name);
    ensure!(!want.is_empty(), "NOT_CHANGED: name a {what}");
    if let Some(found) = items.iter().find(|i| fold(&title(i)) == want) {
        return Ok(found);
    }
    let partial: Vec<&T> = items.iter().filter(|i| fold(&title(i)).contains(&want)).collect();
    match partial.as_slice() {
        [one] => Ok(one),
        [] => bail!("NOT_CHANGED: no {what} named {name}; the menu lists: {}", items.iter().map(&title).collect::<Vec<_>>().join(", ")),
        many => bail!("NOT_CHANGED: \"{name}\" matches several: {}; say which", many.iter().map(|i| title(i)).collect::<Vec<_>>().join(", ")),
    }
}

/// A connected microphone by its name ("built-in" names the built-in one).
pub fn find_microphone<'a>(m: &'a ui::Microphones, name: &str) -> Result<&'a ui::Microphone> {
    let connected: Vec<ui::Microphone> = m.devices.iter().filter(|d| d.connected).cloned().collect();
    let found = if matches!(fold(name).as_str(), "builtin" | "builtinmicrophone" | "default") {
        connected.iter().find(|d| d.built_in).context("NOT_CHANGED: no built-in microphone is connected")?
    } else {
        by_name(&connected, name, |d| d.name.clone(), "connected microphone")?
    };
    m.devices.iter().find(|d| d.id == found.id).context("NOT_CHANGED: the microphone went away")
}

/// An app of the App Audio submenu by its name ("Ego" finds "Ego Browser").
pub fn find_app<'a>(a: &'a ui::AppAudio, name: &str) -> Result<&'a ui::App> {
    ensure!(!a.apps.is_empty(), "NOT_CHANGED: App Audio lists no apps yet; an app joins the list once it plays sound");
    by_name(&a.apps, name, |x| x.name.clone(), "app in App Audio")
}

// ---- night1130 accounts-routing ----
/// `allowed_accounts`' value for every account (the list empty).
const ALL_ACCOUNTS: &str = "all";
/// `background_task`'s item for every job at once.
fn all_item(item: &str) -> bool { matches!(fold(item).as_str(), "all" | "every" | "allbackgroundtasks" | "everything") }
/// `allowed_accounts`' value: "all" (every account: the empty list), or T3 accounts by id or name, separated by commas,
/// "and" or spaces ("claudeAgent, Codex and Antigravity"). Checked against the accounts T3 lists when it has listed
/// them; before that, ids are taken as given.
fn allowed_accounts(view: &View, v: &str) -> Result<Vec<String>> {
    if matches!(fold(v).as_str(), "all" | "every" | "everyone" | "any" | "allaccounts" | "") { return Ok(vec![]) }
    let parts: Vec<&str> = v.split([',', ';', '\n']).flat_map(|p| p.split(" and ")).map(str::trim).filter(|p| !p.is_empty()).collect();
    let mut out: Vec<String> = Vec::new();
    for p in parts {
        let id = if view.relay_accounts.is_empty() {
            ensure!(!p.contains(' '), "NOT_CHANGED: T3 has not listed its accounts yet (is T3 Code running?); name them by id ({p:?} is not one)");
            p.to_owned()
        } else {
            view.relay_accounts.iter().find(|a| a.id == p || fold(&a.id) == fold(p)).map_or_else(|| by_name(&view.relay_accounts, p, |a| a.name.clone(), "account T3 lists"), Ok)?.id.clone()
        };
        if !out.contains(&id) { out.push(id); }
    }
    Ok(out)
}
// ---- end night1130 accounts-routing ----
fn find_task(name: &str) -> Result<ui::BackgroundTask> {
    let want = fold(name);
    ui::BackgroundTask::ALL
        .into_iter()
        .find(|t| fold(t.key()) == want || fold(t.title()) == want)
        .with_context(|| format!("NOT_CHANGED: no background task {name}; one of {}", ui::BackgroundTask::ALL.map(task_key).join(", ")))
}

fn boolean(value: &Value, key: &str) -> Result<bool> {
    match value {
        Value::Bool(b) => Ok(*b),
        Value::String(s) if matches!(s.to_lowercase().as_str(), "on" | "true") => Ok(true),
        Value::String(s) if matches!(s.to_lowercase().as_str(), "off" | "false") => Ok(false),
        _ => bail!("NOT_CHANGED: {key} takes true or false"),
    }
}

fn number(value: &Value, key: &str) -> Result<u64> {
    match value {
        Value::Number(n) => n.as_u64().with_context(|| format!("NOT_CHANGED: {key} takes a whole number")),
        Value::String(s) => s.trim().trim_end_matches('%').trim().parse().with_context(|| format!("NOT_CHANGED: {key} takes a whole number")),
        _ => bail!("NOT_CHANGED: {key} takes a whole number"),
    }
}

/// Milliseconds as Toby says them: whole seconds bare (2), else with their fraction (2.5).
fn seconds_value(ms: u32) -> Value {
    if ms % 1000 == 0 { json!(ms / 1000) } else { json!(f64::from(ms) / 1000.) }
}

/// Seconds as Toby says them (2, 2.5, "2.5 s", "1500 ms") in milliseconds, 0 up to `MAX_ACK_DELAY_MS`.
fn seconds_ms(value: &Value, key: &str) -> Result<u32> {
    let max = crate::settings::MAX_ACK_DELAY_MS;
    let wrong = || format!("NOT_CHANGED: {key} is seconds, 0 to {}", max / 1000);
    let (number, unit) = match value {
        Value::Number(n) => (n.as_f64(), 1000.),
        Value::String(s) => {
            let t = s.trim().to_lowercase();
            let (t, unit) = match t.strip_suffix("ms") {
                Some(t) => (t.to_string(), 1.),
                None => (t.trim_end_matches(|c: char| c.is_alphabetic()).to_string(), 1000.),
            };
            (t.trim().replace(',', ".").parse::<f64>().ok(), unit)
        }
        _ => (None, 1000.),
    };
    let ms = number.filter(|n| n.is_finite() && *n >= 0.).map(|n| (n * unit).round()).with_context(wrong)?;
    ensure!(ms <= f64::from(max), "{} ({} is more; it takes seconds, not milliseconds)", wrong(), show(value));
    Ok(ms as u32)
}

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty()).with_context(|| format!("NOT_CHANGED: {key} takes text"))
}

/// Toby's own words for a change that turns the agent off (`owner_asked`): at least three words, quoted from one of his
/// recent lines (`recent`, spoken or typed; letters and digits compared, case and punctuation ignored).
pub fn agent_off_check(owner_asked: Option<&str>, recent: &[String]) -> Result<String> {
    let words = owner_asked.map(str::trim).filter(|w| w.split_whitespace().filter(|x| x.chars().any(char::is_alphabetic)).count() >= 3);
    let words = words.context(
        format!("NOT_CHANGED: you never switch yourself off unless {} asked; pass owner_asked with their exact words if they did", agent::identity::user()),
    )?;
    let quoted = fold(words);
    ensure!(
        recent.iter().any(|line| fold(line).contains(&quoted)),
        format!("NOT_CHANGED: owner_asked must quote {}'s own recent words, as the transcript has them; these are not in their recent lines", agent::identity::user())
    );
    Ok(words.to_string())
}

/// What a `set` sends: the menu's own actions, in order, and the agent-off words when the change needs them.
#[derive(Debug, PartialEq)]
pub struct Plan {
    pub actions: Vec<UiAction>,
    /// Toby's words that allowed the agent to go off (logged).
    pub agent_off_by: Option<String>,
}

impl Plan {
    fn one(a: UiAction) -> Self {
        Self { actions: vec![a], agent_off_by: None }
    }
}

/// The menu actions that set `key` to `value`: Err (prefixed NOT_CHANGED) when the menu would not offer it.
pub fn plan(view: &View, key_name: &str, item: Option<&str>, value: &Value, owner_asked: Option<&str>) -> Result<Plan> {
    // ---- t3native ---- the relay-only app has no engine, provider or built-in agent: its agent is always the T3 relay.
    ensure!(!(crate::edition::RELAY_ONLY && T3_NOT_HERE.contains(&key_name)), "NOT_CHANGED: {key_name}: {T3_NOT_HERE_WHY}");
    let k = key(key_name)?;
    // Review F30: "false" and "off" are false too (`boolean`), not only JSON false.
    ensure!(!(crate::edition::RELAY_ONLY && key_name == "agent_relay" && matches!(boolean(value, key_name), Ok(false))), "NOT_CHANGED: agent_relay: {T3_NOT_HERE_WHY}");
    ensure!(!(crate::edition::RELAY_ONLY && key_name == "background_model" && item != Some("paid_fallback") && !value.as_str().is_some_and(|v| v.starts_with(ui::T3_PROVIDER_PREFIX) || v == "shared")),
        "NOT_CHANGED: background_model: {RELAY_APP} runs background tasks on T3 only (t3:<instance>/<model>)");
    ensure!(!(crate::edition::RELAY_ONLY && key_name == "background_model" && item == Some("paid_fallback")), "NOT_CHANGED: background_model: {RELAY_APP} has no paid API fallback");
    ensure!(!k.item || item.is_some(), "NOT_CHANGED: {key_name} needs item: {}", agent::identity::tokens(k.takes, &agent::identity::current()));
    let s = &view.settings;
    Ok(match key_name {
        "listening" => Plan::one(UiAction::SetListening(boolean(value, key_name)?)),
        "seeing" => Plan::one(UiAction::SetSeeing(boolean(value, key_name)?)),
        "speaking" => Plan::one(UiAction::SetSpeakReplies(boolean(value, key_name)?)),
        "agent" => {
            let on = boolean(value, key_name)?;
            let by = if on { None } else { Some(agent_off_check(owner_asked, &view.recent_user)?) };
            Plan { actions: vec![UiAction::SetDryRun(!on)], agent_off_by: by }
        }
        "engine" => {
            let on = boolean(value, key_name)?;
            // The engine off under a running local agent is the agent off.
            let by = if !on && s.agent_model.is_local() && !view.agent_off { Some(agent_off_check(owner_asked, &view.recent_user)?) } else { None };
            Plan { actions: vec![UiAction::SetEngine(on)], agent_off_by: by }
        }
        "microphone" => Plan::one(UiAction::SelectMicrophone { id: find_microphone(&view.microphones, text(value, key_name)?)?.id.clone() }),
        "extra_microphone" => {
            let on = boolean(value, key_name)?;
            // Off works on a saved extra that is not connected now, as its "Not Connected" row in the menu does.
            let mic = if on { find_microphone(&view.microphones, item.unwrap())? } else { by_name(&view.microphones.devices, item.unwrap(), |d| d.name.clone(), "microphone")? };
            let main = view.microphones.primary.as_ref().or(view.microphones.in_use.as_ref());
            ensure!(!on || main != Some(&mic.id), "NOT_CHANGED: {} is the main microphone already", mic.name);
            Plan::one(UiAction::SetMicrophoneOn { id: mic.id.clone(), on })
        }
        "app_audio" => {
            let app = find_app(&view.apps, item.unwrap())?;
            Plan::one(UiAction::SetAppRecorded { id: app.id.clone(), on: boolean(value, key_name)? })
        }
        "recording_resolution" => {
            let want = fold(text(value, key_name)?);
            let resolution = ui::ScreenResolution::MENU
                .into_iter()
                .find(|r| fold(resolution_name(*r)) == want || fold(&r.title()) == want || (want == "halfnative" && *r == ui::ScreenResolution::HalfNative))
                .context("NOT_CHANGED: recording_resolution is 540p, 720p, half or native")?;
            Plan::one(UiAction::SetScreenRecording(ui::ScreenRecording { resolution, fps: s.screen.fps }))
        }
        "recording_fps" => {
            let fps = number(value, key_name)?;
            ensure!(ui::SCREEN_FPS.iter().any(|f| u64::from(*f) == fps), "NOT_CHANGED: recording_fps is 1, 2, 5 or 10");
            Plan::one(UiAction::SetScreenRecording(ui::ScreenRecording { resolution: s.screen.ui().resolution, fps: fps as u32 }))
        }
        "islands_on_streams" => Plan::one(UiAction::SetIslandsOnStreams(boolean(value, key_name)?)),
        // ---- Loki ----
        "private_agent" => {
            let on = boolean(value, key_name)?;
            if on == s.private_agent { Plan { actions: vec![], agent_off_by: None } } else { Plan::one(UiAction::SetLokiEnabled(on)) }
        }
        "private_agent_model" => {
            let v = text(value, key_name)?;
            if fold(v) == fold(LOKI_SAME) { return Ok(Plan::one(UiAction::SelectLokiModel(None))); }
            ensure!(!view.relay_models.is_empty(), "NOT_CHANGED: T3 has not listed its models yet (is T3 Code running?); heimdall works now");
            let m = view.relay_models.iter().find(|m| m.id == v).map_or_else(|| by_name(&view.relay_models, v, |m| m.name.clone(), "model T3 lists"), Ok)?;
            Plan::one(UiAction::SelectLokiModel(Some(m.id.clone())))
        }
        "private_agent_voice" => {
            let v = text(value, key_name)?.trim();
            if fold(v) == fold(AUTOMATIC_VOICE) { return Ok(Plan::one(UiAction::SelectLokiVoice(None))); }
            ensure!(!v.is_empty() && v.len() <= 64 && v.chars().all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '\'')), "NOT_CHANGED: a voice is a Phonon S voice's name, such as Hugh");
            // Only a voice the lighter engine has (Phonon S's presets): a name it lacks would never be said.
            ensure!(!view.presets.is_empty(), "NOT_CHANGED: Phonon S's voices are not listed yet (is its model downloaded?)");
            let name = by_name(&view.presets, v, |p| p.clone(), "Phonon S voice")?;
            ensure!(!matches!(fold(name).as_str(), "jarvis" | "heimdall"), "NOT_CHANGED: Loki never speaks in Heimdall's voice");
            Plan::one(UiAction::SelectLokiVoice(Some(name.clone())))
        }
        // Camera and gaze (night 1120). gates-1123: a switch like any other, on or off, no quoted words.
        "camera" => Plan::one(UiAction::SetCamera(boolean(value, key_name)?)),
        // Bug note 2026-11-20T13-35-29, gates-1123: the built-in camera or any listed one, no quoted words.
        "camera_device" => {
            let want = text(value, key_name)?;
            if matches!(fold(want).as_str(), "builtin" | "builtincamera" | "default" | "mac" | "maccamera") {
                return Ok(Plan::one(UiAction::SelectCamera(None)));
            }
            ensure!(!view.cameras.devices.is_empty(), "NOT_CHANGED: no camera is listed now (is the camera connected?)");
            let camera = by_name(&view.cameras.devices, want, |c| c.name.clone(), "camera")?;
            if camera.built_in {
                return Ok(Plan::one(UiAction::SelectCamera(None)));
            }
            Plan::one(UiAction::SelectCamera(Some(camera.id.clone())))
        }
        // Bug note 2026-11-20T13-34-01: drawing only ("show gaze", "hide gaze"); no gate.
        "show_gaze" => Plan::one(UiAction::SetShowGaze(boolean(value, key_name)?)),
        // Toby, 22 Nov 19:41: a switch of the Camera menu like Show Gaze; it opens no camera, so no gate.
        "eye_tracking" => Plan::one(UiAction::SetEyeTracking(boolean(value, key_name)?)),
        // ---- Permission gates (bug note 2026-11-12T14-04-13) ----
        // Control Apps goes on or off like any other switch: no phrase, no quoted words (Toby, 18 Nov 17:44: "Why do
        // you have those arbitrary permissions where I never asked for them?"). Sending, posting, deleting and buying
        // keep their own gate inside the computer tool.
        // gates-1123: also after the user's own off (review 19 Nov S2 had it wait for their quoted words): their request,
        // relayed by the agent, is enough.
        "computer_control" => Plan::one(UiAction::SetComputerControl(boolean(value, key_name)?)),
        // ---- end permission gates ----
        "agent_model" => Plan::one(agent_model(view, text(value, key_name)?)?),
        "agent_relay" => match boolean(value, key_name)? {
            true => Plan::one(UiAction::SelectAgentRelay),
            // Off already: nothing to click (the model's row would start or load it again).
            false if !s.agent_relay => Plan { actions: vec![], agent_off_by: None },
            false => Plan::one(relay_off(view)?),
        },
        "agent_relay_model" => {
            let v = text(value, key_name)?;
            // ---- t3native ---- Heimdall T3 lists every T3 agent's models (Antigravity's too), not only Claude's.
            let what = if crate::edition::RELAY_ONLY { "model T3 lists" } else { "Claude model T3 lists" };
            ensure!(!view.relay_models.is_empty(), "NOT_CHANGED: T3 has not listed its {} yet (is T3 Code running?)", if crate::edition::RELAY_ONLY { "models" } else { "Claude models" });
            let m = view.relay_models.iter().find(|m| m.id == v).map_or_else(|| by_name(&view.relay_models, v, |m| m.name.clone(), what), Ok)?;
            Plan::one(UiAction::SelectRelayModel(m.id.clone()))
        }
        "agent_relay_account" => {
            let v = text(value, key_name)?;
            if fold(v) == fold(AUTOMATIC) { return Ok(Plan::one(UiAction::SelectRelayAccount(None))); }
            let what = if crate::edition::RELAY_ONLY { "account T3 lists" } else { "Claude account T3 lists" };
            ensure!(!view.relay_accounts.is_empty(), "NOT_CHANGED: T3 has not listed its {} yet (is T3 Code running?); automatic works now", if crate::edition::RELAY_ONLY { "accounts" } else { "Claude accounts" });
            let a = view.relay_accounts.iter().find(|a| a.id == v).map_or_else(|| by_name(&view.relay_accounts, v, |a| a.name.clone(), what), Ok)?;
            // ---- night1130 accounts-routing ---- an account off Toby's list needs his yes first.
            ensure!((crate::edition::RELAY_ONLY && a.id == "muse" && agent::accounts::selectable(&a.id, agent::now_ms()))
                    || agent::accounts::allowed_in(Some(&view.settings.allowed_accounts), &a.id),
                "NOT_CHANGED: {} is not on the accounts {} allowed ({}); ask {}, and with their yes add it to allowed_accounts first", a.name, agent::identity::user(), view.settings.allowed_accounts.join(", "), agent::identity::user());
            Plan::one(UiAction::SelectRelayAccount(Some(a.id.clone())))
        }
        "agent_thinking" => {
            let level = text(value, key_name)?.to_lowercase();
            match s.selected_api_model() {
                Some(m) if !s.agent_model.is_local() => {
                    ensure!(m.thinking_levels(None).contains(&level.as_str()), "NOT_CHANGED: {} thinks at {}", m.name, m.thinking_levels(None).join(", "));
                    Plan::one(UiAction::SetApiModelThinking { provider: m.provider.clone(), id: m.id.clone(), level })
                }
                _ => {
                    ensure!(agent::provider::LOCAL_THINKING.contains(&level.as_str()), "NOT_CHANGED: the local model thinks at {}", agent::provider::LOCAL_THINKING.join(", "));
                    Plan::one(UiAction::SetEngineThinking(level))
                }
            }
        }
        "agent_context" => {
            let tokens = number(value, key_name)?;
            match s.selected_api_model() {
                Some(m) if !s.agent_model.is_local() => {
                    let steps = m.context_steps();
                    let (lo, hi) = (steps.first().copied().unwrap_or(0), steps.last().copied().unwrap_or(0));
                    ensure!((lo..=hi).contains(&tokens), "NOT_CHANGED: {} takes {lo} to {hi} tokens", m.name);
                    Plan::one(UiAction::SetApiModelContext { provider: m.provider.clone(), id: m.id.clone(), tokens })
                }
                _ => {
                    // The menu's stops start at 128K (or the model's whole window, when smaller); the budget snaps to them.
                    ensure!((128_000..=1_048_576).contains(&tokens), "NOT_CHANGED: the local model takes 128000 tokens up to its window");
                    Plan::one(UiAction::SetEngineContext(tokens))
                }
            }
        }
        "name" | "user_name" | "icon" => {
            use ui::identity::IdentityAction as A;
            let v = text(value, key_name)?;
            let action = match key_name {
                "name" => A::SetName(v.to_string()),
                "user_name" => A::SetUserName(v.to_string()),
                _ if v.starts_with('<') => A::SetIcon(ui::identity::Icon::Image { path: crate::identity::save_svg(&view.data, v)? }),
                _ => A::SetIcon(crate::identity::icon_arg(v)?),
            };
            let mut next = s.identity.clone();
            next.apply(&action).map_err(|e| anyhow::anyhow!("NOT_CHANGED: {e}"))?;
            Plan::one(UiAction::Identity(action))
        }
        "speaking_model" => {
            let args = json!({"speaking_model": text(value, key_name)?.to_lowercase()});
            Plan::one(UiAction::SpeechVoice(crate::identity::speech_voice_action(&args, &view.voices, &view.presets)?.context("NOT_CHANGED: no model")?))
        }
        "voice" => {
            let model = speaking_model(&view.voices);
            ensure!(!matches!(model, "jarvis_mini" | "drama3"), "NOT_CHANGED: {model} has one voice; set speaking_model first (phonon, own_engine or elevenlabs)");
            let args = json!({"speaking_model": speaking_model(&view.voices), "voice": text(value, key_name)?});
            Plan::one(UiAction::SpeechVoice(crate::identity::speech_voice_action(&args, &view.voices, &view.presets)?.context("NOT_CHANGED: no voice")?))
        }
        "voice_speed" => {
            let p = number(value, key_name)?;
            let (lo, hi) = (speak::stretch::MIN_PERCENT as u64, speak::stretch::MAX_PERCENT as u64);
            ensure!((lo..=hi).contains(&p), "NOT_CHANGED: voice_speed is {lo} to {hi} percent");
            Plan::one(UiAction::SetVoiceSpeed(p as u16))
        }
        "wake_sound" => Plan::one(UiAction::SetWakeSound(boolean(value, key_name)?)),
        "decider_model" => {
            let v = text(value, key_name)?.trim().to_lowercase();
            let model = decide::precision::DeciderModel::from_key(v.trim_start_matches("decider ").replace(' ', "").trim_end_matches("int8").trim_end_matches("mmbert"))
                .filter(|m|cfg!(feature="t3native") || *m!=decide::precision::DeciderModel::V10)
                .with_context(|| format!("NOT_CHANGED: decider_model is one of {}", view.choices("decider_model")))?;
            Plan::one(UiAction::SetDeciderModel(model.key().into()))
        }
        "ack_delay" => Plan::one(UiAction::SetAckDelay(seconds_ms(value, key_name)?)),
        "agent_speed" => {
            let v = text(value, key_name)?.to_ascii_lowercase();
            ensure!(matches!(v.as_str(), "standard" | "fast"), "NOT_CHANGED: agent_speed is standard or fast");
            Plan::one(UiAction::SetAgentSpeed(v))
        }
        // A task's own model ("islands model"), or "shared": back on Background Tasks ▸ Model.
        // The fallback's paid step (the Anthropic API key): only when Toby says so, as for any money choice.
        "background_model" if item.is_some_and(paid_item) => Plan::one(UiAction::SetBackgroundFallbackPaid(boolean(value, key_name)?)),
        "background_model" if item.is_some() => {
            let task = find_task(item.unwrap())?;
            ensure!(crate::background_model::reads_own_model(task), "NOT_CHANGED: {} runs on Background Tasks ▸ Model only", task.title());
            let v = text(value, key_name)?;
            if matches!(v.trim().to_ascii_lowercase().as_str(), "shared" | "default" | "") {
                return Ok(Plan::one(UiAction::SetTaskModel { task, provider: String::new(), id: String::new() }));
            }
            let (provider, id) = v.split_once('/').context("NOT_CHANGED: a task's model is provider/id, local/<engine model>, t3:<instance>/<model>, or shared")?;
            let (provider, id) = if provider == "local" { (ui::LOCAL_ENGINE, engine_model_id(view, id)?) } else { (provider, id.to_string()) };
            let m = crate::background_model::BackgroundModel::from_ui(provider, &id).with_context(|| format!("NOT_CHANGED: no provider {provider}"))?;
            ensure!(crate::background_model::task_accepts(task, &m), "NOT_CHANGED: {} searches with tools, which a T3 thread cannot run: pick an API or local model", task.title());
            Plan::one(UiAction::SetTaskModel { task, provider: m.provider, id: m.id })
        }
        "background_model" => {
            let v = text(value, key_name)?;
            let (v, level) = v.rsplit_once('@').map_or((v, None), |(m, l)| (m, Some(l.trim())));
            let (provider, id) = v.split_once('/').context("NOT_CHANGED: background_model is provider/id, local/<engine model> or t3:<instance>/<model>")?;
            let (provider, id) = if provider == "local" { (ui::LOCAL_ENGINE, engine_model_id(view, id)?) } else { (provider, id.to_string()) };
            let m = crate::background_model::BackgroundModel::from_ui(provider, &id).with_context(|| format!("NOT_CHANGED: no provider {provider}"))?;
            let mut actions = vec![UiAction::SetBackgroundModel { provider: m.provider.clone(), id: m.id.clone() }];
            if let Some(level) = level {
                let level = if level.eq_ignore_ascii_case("default") { "" } else { level };
                // A T3 model's own levels, when T3 listed them.
                let listed = ui::t3_instance(&m.provider).map(|i| crate::background_call::t3::efforts(i, &m.id)).unwrap_or_default();
                ensure!(level.is_empty() || listed.is_empty() || listed.iter().any(|l| l == level), "NOT_CHANGED: {} takes {}", m.id, listed.join(", "));
                let e = crate::background_model::BackgroundEffort::from_ui(&m.provider, &m.id, level).context("NOT_CHANGED: a thinking level is one word")?;
                actions.push(UiAction::SetBackgroundEffort { provider: e.provider, id: e.id, level: e.level });
            }
            Plan { actions, agent_off_by: None }
        }
        // ---- night1130 accounts-routing ----
        "background_task" if item.is_some_and(all_item) => Plan::one(UiAction::SetBackgroundAll(boolean(value, key_name)?)),
        "allowed_accounts" => Plan::one(UiAction::SetAllowedAccounts(allowed_accounts(view, text(value, key_name)?)?)),
        // ---- end night1130 accounts-routing ----
        "background_task" => Plan::one(UiAction::SetBackgroundTask { task: find_task(item.unwrap())?, on: boolean(value, key_name)? }),
        "show_islands" => Plan::one(UiAction::SetIslandsShown(boolean(value, key_name)?)),
        "islands_display" => Plan::one(UiAction::SetIslandsDisplay(islands_display(text(value, key_name)?, &ui::islands_display::connected())?)),
        "launch_at_login" => Plan::one(UiAction::SetLaunchAtLogin(boolean(value, key_name)?)),
        // night1113 reply route: not a menu row; the tool sends it to the bridge itself (`McpActions::settings_call`).
        "reply_to" => Plan { actions: vec![], agent_off_by: None },
        other => bail!("NOT_CHANGED: no setting {other}"),
    })
}

/// The older `personalise` call (kept for callers that learned it): its arguments as one plan, refused whole when one
/// value is wrong. `wake_words` is ignored: the wake word is the name.
pub fn plan_personalise(view: &View, args: &Value) -> Result<Plan> {
    let mut actions: Vec<UiAction> =
        crate::identity::identity_actions(&view.settings.identity, args, &view.data)?.into_iter().map(UiAction::Identity).collect();
    if let Some(a) = crate::identity::speech_voice_action(args, &view.voices, &view.presets)? {
        actions.push(UiAction::SpeechVoice(a));
    }
    Ok(Plan { actions, agent_off_by: None })
}

/// `personalise`'s one line: the identity and the voice.
pub fn personal_line(view: &View) -> String {
    crate::identity::describe(&view.settings.identity, &crate::identity::voice_line(&view.voices))
}

fn engine_model_id(view: &View, name: &str) -> Result<String> {
    by_name(&view.engine_models, name, |(id, label)| if fold(id) == fold(name) { id.clone() } else { label.clone() }, "engine model").map(|(id, _)| id.clone())
}

// ---- islands display (night 1107, bug note 2026-11-07T02-02-35) ----
/// `islands_display`'s value as the setting keeps it: `None` to follow the pointer, else the connected display's
/// full name (`connected`, macOS's names; "MSI" finds "MSI MAG 271QPX"). Before the UI has listed the displays
/// (empty) the name is kept as said, and the islands follow the pointer until a display of that name is connected.
fn islands_display(v: &str, connected: &[String]) -> Result<Option<String>> {
    if ui::islands_display::is_follow(v) {
        return Ok(None);
    }
    if connected.is_empty() {
        return Ok(Some(v.trim().to_string()));
    }
    let names: Vec<&str> = connected.iter().map(String::as_str).collect();
    match ui::islands_display::find(&names, v) {
        Some(i) => Ok(Some(connected[i].clone())),
        None => bail!("NOT_CHANGED: no one connected display is named {v}; the displays: {}, or follow", connected.join(", ")),
    }
}
// ---- end islands display ----

/// `private_agent_model`'s word for `None`: Heimdall's own model.
const LOKI_SAME: &str = "heimdall";
/// `private_agent_voice`'s word for `None`.
const AUTOMATIC_VOICE: &str = "default";
/// `agent_relay_account`'s word for `None`: the menu's Automatic row.
const AUTOMATIC: &str = "automatic";

/// Claude Code subscription off: the row of the model the agent runs without it, as a click on that row ends the relay.
fn relay_off(view: &View) -> Result<UiAction> {
    let s = &view.settings;
    Ok(match &s.agent_model {
        // This Mac's row: the agent on whatever the engine has loaded, the engine untouched (the menu's own row).
        agent::provider::AgentModel::Local => UiAction::SelectLocalAgent,
        agent::provider::AgentModel::Api { provider, id } => UiAction::SelectApiModel { provider: provider.clone(), id: id.clone() },
        agent::provider::AgentModel::Unchosen => bail!("NOT_CHANGED: no model to go back to; set agent_model, which ends Claude Code subscription"),
    })
}

/// `agent_model`'s value as the Agent ▸ Model row that picks it.
fn agent_model(view: &View, v: &str) -> Result<UiAction> {
    let s = &view.settings;
    let (scope, name) = v.split_once('/').map_or((None, v), |(a, b)| (Some(a), b));
    // "local": the agent on whatever the engine has loaded, as Agent ▸ Model's This Mac row picks it; "local/<model>"
    // also loads that model (Toby named it).
    if fold(v) == "local" {
        return Ok(UiAction::SelectLocalAgent);
    }
    if scope == Some("local") {
        return Ok(UiAction::SelectEngineModel(engine_model_id(view, name)?));
    }
    let added: Vec<&agent::provider::ApiModel> =
        s.api_models.iter().filter(|m| scope.is_none_or(|p| p == m.provider)).filter(|m| m.unsupported().is_none()).collect();
    let found = added.iter().find(|m| m.id == name).copied().map_or_else(|| by_name(&added, name, |m| m.name.clone(), "added model").copied(), Ok);
    match found {
        Ok(m) => {
            let p = m.provider_info();
            ensure!(p.is_none_or(agent::provider::has_credential), "NOT_CHANGED: {} is not connected; {} connects it in the menu", m.provider, agent::identity::user_start());
            Ok(UiAction::SelectApiModel { provider: m.provider.clone(), id: m.id.clone() })
        }
        Err(e) if scope.is_none() => engine_model_id(view, name).map(UiAction::SelectEngineModel).map_err(|_| e),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ui::identity::IdentityAction;

    fn mic(id: &str, name: &str, built_in: bool) -> ui::Microphone {
        ui::Microphone { id: id.into(), name: name.into(), connected: true, built_in }
    }
    fn app(id: &str, name: &str, recorded: bool) -> ui::App {
        ui::App { id: id.into(), name: name.into(), icon_path: None, playing: false, recorded }
    }

    /// A fake Mac: three microphones (the built-in one in use), two apps, the bundled engine models, Phonon S.
    pub(crate) fn view(data: &std::path::Path) -> View {
        View {
            settings: Settings::default(),
            agent_off: false,
            listening: true,
            microphones: ui::Microphones {
                devices: vec![mic("BuiltInMicrophoneDevice", "MacBook Pro Microphone", true), mic("usb-1", "Shure MV7", false), mic("airpods-2", "Toby's AirPods Pro", false)],
                primary: None,
                in_use: Some("BuiltInMicrophoneDevice".into()),
                extras: vec![],
            },
            apps: ui::AppAudio { apps: vec![app("com.ego.browser", "Ego Browser", false), app("com.hnc.Discord", "Discord", true)] },
            voices: ui::speech_voice::demo_speech_voice(false, ui::speech_voice::LocalVoice::Phonon, true),
            presets: vec![],
            engine_models: vec![("qwen3.8-27b".into(), "Qwen 3.8 27B".into())],
            relay_models: vec![ui::RelayModel { id: "claude-opus-5-5".into(), name: "Claude Opus 5.5".into() }, ui::RelayModel { id: "claude-sonnet-5-5".into(), name: "Claude Sonnet 5.5".into() }],
            relay_accounts: vec![ui::RelayAccount { id: "claudeAgent".into(), name: "Claude".into() }, ui::RelayAccount { id: "claudeAgent_claude_code_2".into(), name: "Claude (work)".into() }],
            data: data.into(),
            recent_user: vec!["Toby: the build is green".into(), "Okay, turn the agent off for tonight.".into()],
            cameras: ui::Cameras {
                devices: vec![
                    ui::CameraChoice { id: "iphone-uid".into(), name: "Toby’s iPhone Camera".into(), built_in: false },
                    ui::CameraChoice { id: "facetime-uid".into(), name: "MacBook Pro Camera".into(), built_in: true },
                ],
                caption: None,
                can_calibrate: false,
            },
        }
    }

    fn set(v: &View, key: &str, item: Option<&str>, value: Value) -> Result<Vec<UiAction>> {
        plan(v, key, item, &value, None).map(|p| p.actions)
    }

    /// Decider V9 mmBERT (7 Dec 2026) and its rollback: the version a spoken request away, by key or by name.
    #[cfg(not(feature = "public"))]
    #[test]
    fn the_decider_version_is_set_by_key_or_name() {
        let t = tempfile::tempdir().unwrap();
        let v = view(t.path());
        assert_eq!(set(&v, "decider_model", None, json!("v8")).unwrap(), [UiAction::SetDeciderModel("v8".into())]);
        assert_eq!(set(&v, "decider_model", None, json!("V9 mmBERT")).unwrap(), [UiAction::SetDeciderModel("v9".into())]);
        assert_eq!(set(&v, "decider_model", None, json!("Decider V8")).unwrap(), [UiAction::SetDeciderModel("v8".into())]);
        if cfg!(feature="t3native") {
            assert_eq!(set(&v, "decider_model", None, json!("V10 mmBERT INT8")).unwrap(), [UiAction::SetDeciderModel("v10".into())]);
        }
        if cfg!(feature = "t3native") {
            assert_eq!(set(&v, "decider_model", None, json!("Decider V11 mmBERT")).unwrap(), [UiAction::SetDeciderModel("v11".into())]);
        } else {
            assert!(set(&v, "decider_model", None, json!("v11")).unwrap_err().to_string().starts_with("NOT_CHANGED"));
        }
        assert_eq!(v.get("decider_model", None).unwrap(), json!(v.settings.decider_model.key()));
        assert!(v.choices("decider_model").contains("v9, v8"));
    }

    /// Review 23 Nov (item 6): Loki's voice is one the lighter engine has (a Phonon S preset, matched by name), never a
    /// name it lacks.
    #[cfg(not(feature = "public"))]
    #[test]
    fn lokis_voice_must_be_a_phonon_s_voice() {
        let t = tempfile::tempdir().unwrap();
        let mut v = view(t.path());
        assert!(set(&v, "private_agent_voice", None, json!("Hugh")).unwrap_err().to_string().contains("not listed yet"));
        v.presets = vec!["Edwin".into(), "Hugh".into(), "Spencer".into()];
        assert_eq!(set(&v, "private_agent_voice", None, json!("hugh")).unwrap(), [UiAction::SelectLokiVoice(Some("Hugh".into()))]);
        assert_eq!(set(&v, "private_agent_voice", None, json!("Spencer")).unwrap(), [UiAction::SelectLokiVoice(Some("Spencer".into()))]);
        let e = set(&v, "private_agent_voice", None, json!("Morgan Freeman")).unwrap_err().to_string();
        assert!(e.starts_with("NOT_CHANGED: no Phonon S voice named Morgan Freeman") && e.contains("Hugh"), "{e}");
        assert_eq!(set(&v, "private_agent_voice", None, json!("default")).unwrap(), [UiAction::SelectLokiVoice(None)]);
    }

    /// ---- t3native ---- Toby, 21 Nov 17:22: any provider signed into T3 Code runs the relay. The `settings` tool takes
    /// Antigravity's model and account as the menu lists them (by id or name).
    #[cfg(feature = "relay-only")]
    #[test]
    fn heimdall_t3_takes_any_t3_model_for_the_relay_antigravity_too() {
        let t = tempfile::tempdir().unwrap();
        let mut v = view(t.path());
        v.relay_models.push(ui::RelayModel { id: "gemini-4-neon".into(), name: "Gemini 4 Neon".into() });
        v.relay_accounts.push(ui::RelayAccount { id: "antigravity".into(), name: "Antigravity".into() });
        assert_eq!(set(&v, "agent_relay_model", None, json!("gemini-4-neon")).unwrap(), [UiAction::SelectRelayModel("gemini-4-neon".into())]);
        assert_eq!(set(&v, "agent_relay_model", None, json!("Gemini 4 Neon")).unwrap(), [UiAction::SelectRelayModel("gemini-4-neon".into())]);
        assert_eq!(set(&v, "agent_relay_account", None, json!("Antigravity")).unwrap(), [UiAction::SelectRelayAccount(Some("antigravity".into()))]);
        let e = set(&v, "agent_relay_model", None, json!("gemini-9")).unwrap_err().to_string();
        assert!(e.starts_with("NOT_CHANGED: no model T3 lists named gemini-9") && e.contains("Gemini 4 Neon"), "{e}");
    }

    // ---- t3native ----
    #[test]
    #[cfg(feature = "relay-only")]
    fn heimdall_t3_refuses_the_engine_and_built_in_agent_keys() {
        let d = tempfile::tempdir().unwrap();
        let v = view(d.path());
        for key in T3_NOT_HERE {
            let e = set(&v, key, None, json!("x")).unwrap_err().to_string();
            assert!(e.starts_with("NOT_CHANGED") && e.contains("T3 relay"), "{key}: {e}");
        }
        assert!(set(&v, "agent_relay", None, json!(false)).is_err(), "the relay cannot be switched off");
        assert!(set(&v, "background_model", None, json!("anthropic/claude-haiku-5-5")).is_err());
        assert!(set(&v, "background_model", Some("paid_fallback"), json!(true)).is_err());
        assert!(set(&v, "agent_relay_model", None, json!("claude-opus-5-5")).is_ok());
    }

    /// Review F30: "false" and "off" cannot turn the relay off. Toby 21 Nov: Suggestions runs in Heimdall T3 on a T3
    /// model (`suggester::t3`), so its switch and its own model are set like any task's.
    #[test]
    #[cfg(feature = "relay-only")]
    fn heimdall_t3_catalog_relay_guard_and_suggestions() {
        let d = tempfile::tempdir().unwrap();
        let v = view(d.path());
        for off in [json!(false), json!("false"), json!("off"), json!("OFF")] {
            let e = set(&v, "agent_relay", None, off.clone()).unwrap_err().to_string();
            assert!(e.contains("T3 relay"), "{off}: {e}");
        }
        let task = ui::BackgroundTask::DayTimeline;
        assert_eq!(set(&v, "background_model", Some("day_timeline"), json!("t3:claudeAgent/claude-haiku-5-5")).unwrap(),
            [UiAction::SetTaskModel { task, provider: "t3:claudeAgent".into(), id: "claude-haiku-5-5".into() }]);
        assert_eq!(set(&v, "background_model", Some("day_timeline"), json!("shared")).unwrap(), [UiAction::SetTaskModel { task, provider: String::new(), id: String::new() }]);
        assert_eq!(set(&v, "background_task", Some("day_timeline"), json!(true)).unwrap(), [UiAction::SetBackgroundTask { task, on: true }]);
        assert!(v.get("background_task", None).unwrap().as_array().unwrap().contains(&json!("day_timeline")), "listed with the tasks that are on");
        assert!(set(&v, "background_task", Some("plan"), json!(false)).is_err(), "plan is retired");
        assert!(set(&v, "background_task", Some("suggestions"), json!(true)).is_err(), "suggestions is retired");
        for k in T3_NOT_HERE { assert!(set(&v, k, None, json!(true)).unwrap_err().to_string().contains("T3 relay"), "{k}"); }
    }

    #[test]
    fn the_catalog_is_the_contracts() {
        let ours: Vec<&str> = KEYS.iter().map(|k| k.key).collect();
        assert_eq!(ours, agent::mcp_contract::SETTINGS_KEYS);
    }

    #[test]
    fn every_key_reads_and_lists() {
        let t = tempfile::tempdir().unwrap();
        let v = view(t.path());
        for k in KEYS {
            v.get(k.key, None).unwrap_or_else(|e| panic!("{}: {e}", k.key));
        }
        let list = v.list();
        assert!(list.starts_with("Tiles: listening=true; seeing=true;"), "{list}");
        let user = if crate::edition::PUBLIC { "User" } else { "Toby" };
        assert!(list.contains(&format!("\nPersonalisation: name=Heimdall; user_name={user}; icon=helmet;")), "{list}");
        assert!(list.contains("microphone=MacBook Pro Microphone (built-in);") && list.contains("app_audio=Discord;"), "{list}");
        assert!(list.contains(" wake_sound=true; ack_delay=0;"), "{list}");
        assert!(v.get("nonsense", None).is_err());
    }

    /// ("2.5 seconds is way too long, 2 seconds"): `ack_delay` in seconds as he says them, stored in
    /// milliseconds; out of range (or milliseconds passed as seconds) sends nothing.
    #[test]
    fn ack_delay_takes_seconds() {
        let t = tempfile::tempdir().unwrap();
        let mut v = view(t.path());
        assert_eq!(v.get("ack_delay", None).unwrap(), json!(0), "no added wait by default");
        for (said, ms) in [(json!(2), 2_000), (json!(2.5), 2_500), (json!("1.5 s"), 1_500), (json!("3 seconds"), 3_000), (json!("1500 ms"), 1_500), (json!(0), 0), (json!(10), 10_000)] {
            assert_eq!(set(&v, "ack_delay", None, said.clone()).unwrap(), [UiAction::SetAckDelay(ms)], "{said}");
        }
        for bad in [json!(10.5), json!(2000), json!(-1), json!("soon"), json!(true)] {
            assert!(set(&v, "ack_delay", None, bad.clone()).unwrap_err().to_string().starts_with("NOT_CHANGED: ack_delay is seconds"), "{bad}");
        }
        v.settings.ack_delay_ms = 2_500;
        assert_eq!(v.get("ack_delay", None).unwrap(), json!(2.5));
    }

    /// Standard or Fast. Standard by default; only the two words pass.
    #[test]
    #[cfg_attr(feature = "relay-only", ignore = "the engine, provider and API-key settings Heimdall T3 removes or pins (Settings::t3native_normalize, settings_tool::T3_NOT_HERE)")]
    fn agent_speed_is_standard_or_fast() {
        let t = tempfile::tempdir().unwrap();
        let v = view(t.path());
        assert_eq!(v.get("agent_speed", None).unwrap(), json!("standard"));
        assert_eq!(set(&v, "agent_speed", None, json!("Fast")).unwrap(), [UiAction::SetAgentSpeed("fast".into())]);
        assert_eq!(set(&v, "agent_speed", None, json!("standard")).unwrap(), [UiAction::SetAgentSpeed("standard".into())]);
        for bad in [json!("priority"), json!(true), json!("turbo")] {
            assert!(set(&v, "agent_speed", None, bad.clone()).unwrap_err().to_string().starts_with("NOT_CHANGED: agent_speed"), "{bad}");
        }
    }

    /// Tiles: each maps to the tile's own action; a word for a boolean is read, anything else refused.
    #[test]
    #[cfg_attr(feature = "relay-only", ignore = "the engine, provider and API-key settings Heimdall T3 removes or pins (Settings::t3native_normalize, settings_tool::T3_NOT_HERE)")]
    fn tiles() {
        let t = tempfile::tempdir().unwrap();
        let v = view(t.path());
        assert_eq!(set(&v, "listening", None, json!(false)).unwrap(), [UiAction::SetListening(false)]);
        assert_eq!(set(&v, "seeing", None, json!("off")).unwrap(), [UiAction::SetSeeing(false)]);
        assert_eq!(set(&v, "speaking", None, json!(true)).unwrap(), [UiAction::SetSpeakReplies(true)]);
        assert_eq!(set(&v, "agent", None, json!(true)).unwrap(), [UiAction::SetDryRun(false)]);
        assert_eq!(set(&v, "engine", None, json!(true)).unwrap(), [UiAction::SetEngine(true)]);
        assert!(set(&v, "speaking", None, json!("loud")).is_err());
        assert!(set(&v, "seeing", None, json!(3)).is_err());
    }

    /// The agent never turns itself off on its own say-so: refused without Toby's words, allowed and reported with them.
    #[test]
    fn the_agent_off_needs_tobys_words() {
        let t = tempfile::tempdir().unwrap();
        let mut v = view(t.path());
        let e = plan(&v, "agent", None, &json!(false), None).unwrap_err().to_string();
        assert!(e.starts_with("NOT_CHANGED: you never switch yourself off"), "{e}");
        assert!(plan(&v, "agent", None, &json!("off"), Some("  ")).is_err());
        assert!(plan(&v, "agent", None, &json!(false), Some("yes")).is_err(), "too short to be his request");
        let e = plan(&v, "agent", None, &json!(false), Some("Toby asked me to stop")).unwrap_err().to_string();
        assert!(e.contains("not in their recent lines"), "words he never said are refused: {e}");
        let p = plan(&v, "agent", None, &json!(false), Some("turn the agent off for tonight")).unwrap();
        assert_eq!(p, Plan { actions: vec![UiAction::SetDryRun(true)], agent_off_by: Some("turn the agent off for tonight".into()) });
        // ---- t3native ---- Heimdall T3 has no engine (the key is refused: heimdall_t3_refuses_the_engine_and_built_in_agent_keys).
        if crate::edition::RELAY_ONLY { return; }
        // The engine under a local agent is the agent too; under an API model it is not.
        v.settings.agent_model = agent::provider::AgentModel::Local;
        assert!(plan(&v, "engine", None, &json!(false), None).is_err());
        assert!(plan(&v, "engine", None, &json!(false), Some("TURN the agent off")).unwrap().agent_off_by.is_some(), "case and punctuation ignored");
        assert!(plan(&v, "engine", None, &json!(false), Some("stop the engine")).is_err());
        v.settings.agent_model = agent::provider::AgentModel::default();
        assert_eq!(plan(&v, "engine", None, &json!(false), None).unwrap().actions, [UiAction::SetEngine(false)]);
    }

    /// Control Apps (bug note 2026-11-12T14-04-13): off by default; the agent turns it on or off with no words of
    /// Toby's, as he asked ("when I say you write it, just write it").
    #[test]
    fn control_apps_turns_on_without_a_phrase() {
        let t = tempfile::tempdir().unwrap();
        let v = view(t.path());
        assert!(!v.settings.computer_control, "off by default");
        assert_eq!(v.settings.computer_clicks, crate::settings::DEFAULT_COMPUTER_CLICKS, "pointer clicks on by default (permission-gates audit, 19 Nov); off in public (alpha.2's)");
        assert!(v.recent_user.iter().all(|l| !l.contains("computer control")), "no phrase in his lines");
        assert_eq!(plan(&v, "computer_control", None, &json!(true), None).unwrap().actions, [UiAction::SetComputerControl(true)]);
        assert_eq!(plan(&v, "computer_control", None, &json!(true), Some("write hello in that field")).unwrap().actions, [UiAction::SetComputerControl(true)]);
        assert_eq!(set(&v, "computer_control", None, json!(false)).unwrap(), [UiAction::SetComputerControl(false)]);
        assert!(set(&v, "computer_control", None, json!("yes")).is_err());
    }

    /// gates-1123 (Toby, 22 Nov 20:51: no ceremony gates on switches): Control Apps goes on as asked, also after Toby
    /// switched it off himself; another camera than the built-in one, as asked, with no quoted words.
    #[test]
    fn control_apps_and_the_camera_choice_are_switches_with_no_quoted_words() {
        let t = tempfile::tempdir().unwrap();
        let mut v = view(t.path());
        v.settings.computer_control_off_by_user = true;
        assert_eq!(plan(&v, "computer_control", None, &json!(true), None).unwrap().actions, [UiAction::SetComputerControl(true)]);
        assert_eq!(set(&v, "computer_control", None, json!(false)).unwrap(), [UiAction::SetComputerControl(false)]);
        // Typing works while it is off, his off included.
        assert!(heimdall_computer::works_while_off(heimdall_computer::Action::Type));
        assert_eq!(v.get("camera_device", None).unwrap(), json!("built-in (MacBook Pro Camera)"));
        assert_eq!(set(&v, "camera_device", None, json!("built-in")).unwrap(), [UiAction::SelectCamera(None)]);
        assert_eq!(set(&v, "camera_device", None, json!("MacBook Pro Camera")).unwrap(), [UiAction::SelectCamera(None)]);
        assert_eq!(set(&v, "camera_device", None, json!("iPhone")).unwrap(), [UiAction::SelectCamera(Some("iphone-uid".into()))]);
        v.settings.camera_device = Some("iphone-uid".into());
        assert_eq!(v.get("camera_device", None).unwrap(), json!("Toby’s iPhone Camera"));
        assert!(set(&v, "camera_device", None, json!("Nonesuch Cam")).is_err(), "only a camera the menu lists");
    }

    /// Bug note 2026-11-20T13-34-01: "show gaze" and "hide gaze" need nothing; the setting is drawing only.
    #[test]
    fn show_gaze_needs_no_words() {
        let t = tempfile::tempdir().unwrap();
        let v = view(t.path());
        if crate::edition::PUBLIC {
            assert!(v.get("show_gaze", None).is_err());
            for value in [true,false] { assert!(set(&v,"show_gaze",None,json!(value)).is_err()); }
            return;
        }
        assert_eq!(v.get("show_gaze", None).unwrap(), json!(false), "off by default");
        assert_eq!(set(&v, "show_gaze", None, json!(true)).unwrap(), [UiAction::SetShowGaze(true)]);
        assert_eq!(set(&v, "show_gaze", None, json!(false)).unwrap(), [UiAction::SetShowGaze(false)]);
    }

    /// Toby, 22 Nov 19:41: "eye tracking on" flips Camera ▸ Eye Tracking, off by default, with no words needed.
    #[test]
    fn eye_tracking_is_its_own_switch_off_by_default() {
        let t = tempfile::tempdir().unwrap();
        let v = view(t.path());
        if crate::edition::PUBLIC {
            assert!(v.get("eye_tracking", None).is_err());
            for value in [true,false] { assert!(set(&v,"eye_tracking",None,json!(value)).is_err()); }
            return;
        }
        assert_eq!(v.get("eye_tracking", None).unwrap(), json!(false), "off after install");
        assert_eq!(set(&v, "eye_tracking", None, json!(true)).unwrap(), [UiAction::SetEyeTracking(true)]);
        assert_eq!(set(&v, "eye_tracking", None, json!(false)).unwrap(), [UiAction::SetEyeTracking(false)]);
    }

    #[test]
    fn retired_gesture_keys_are_not_offered_or_writable() {
        let t = tempfile::tempdir().unwrap();
        let v = view(t.path());
        for key in ["hand_bar", "hand_bar_actions"] {
            assert!(v.get(key, None).is_err());
            assert!(set(&v, key, None, json!(true)).is_err());
        }
    }

    /// gates-1123 (Toby, 22 Nov 20:51: "an on switch means on"): the camera goes on and off as asked, no quoted words.
    #[test]
    fn the_camera_is_a_switch_with_no_quoted_words() {
        let t = tempfile::tempdir().unwrap();
        let mut v = view(t.path());
        if crate::edition::PUBLIC {
            assert!(v.get("camera", None).is_err());
            for value in [true,false] { assert!(set(&v,"camera",None,json!(value)).is_err()); }
            return;
        }
        assert!(!v.settings.camera, "off by default");
        assert_eq!(plan(&v, "camera", None, &json!(true), None).unwrap().actions, [UiAction::SetCamera(true)]);
        assert_eq!(set(&v, "camera", None, json!(false)).unwrap(), [UiAction::SetCamera(false)]);
        v.settings.camera = true;
        assert_eq!(set(&v, "camera", None, json!(true)).unwrap(), [UiAction::SetCamera(true)]);
        assert_eq!(set(&v, "camera", None, json!(false)).unwrap(), [UiAction::SetCamera(false)]);
    }

    /// Microphones by the names the menu shows, never by id: exact, folded, a unique part, "built-in".
    #[test]
    fn microphones_by_name() {
        let t = tempfile::tempdir().unwrap();
        let v = view(t.path());
        assert_eq!(set(&v, "microphone", None, json!("Shure MV7")).unwrap(), [UiAction::SelectMicrophone { id: "usb-1".into() }]);
        assert_eq!(set(&v, "microphone", None, json!("shure")).unwrap(), [UiAction::SelectMicrophone { id: "usb-1".into() }]);
        assert_eq!(set(&v, "microphone", None, json!("tobys airpods pro")).unwrap(), [UiAction::SelectMicrophone { id: "airpods-2".into() }]);
        assert_eq!(set(&v, "microphone", None, json!("built-in")).unwrap(), [UiAction::SelectMicrophone { id: "BuiltInMicrophoneDevice".into() }]);
        assert_eq!(set(&v, "extra_microphone", Some("AirPods"), json!(true)).unwrap(), [UiAction::SetMicrophoneOn { id: "airpods-2".into(), on: true }]);
        let e = set(&v, "microphone", None, json!("Blue Yeti")).unwrap_err().to_string();
        assert!(e.contains("no connected microphone named Blue Yeti") && e.contains("Shure MV7"), "{e}");
        let e = set(&v, "microphone", None, json!("o")).unwrap_err().to_string();
        assert!(e.contains("matches several"), "{e}");
        assert!(set(&v, "extra_microphone", None, json!(true)).is_err(), "names the mic in item");
        assert!(set(&v, "extra_microphone", Some("MacBook Pro Microphone"), json!(true)).is_err(), "the main mic is not an extra");
        let mut gone = v.clone();
        gone.microphones.devices[1].connected = false;
        assert!(set(&gone, "microphone", None, json!("Shure MV7")).is_err(), "a saved mic that is not connected cannot be chosen");
        assert_eq!(set(&gone, "extra_microphone", Some("Shure"), json!(false)).unwrap(), [UiAction::SetMicrophoneOn { id: "usb-1".into(), on: false }], "but a saved extra can be turned off");
        let mut chosen = v.clone();
        chosen.microphones.primary = Some("usb-1".into());
        assert!(set(&chosen, "extra_microphone", Some("Shure"), json!(true)).is_err(), "the chosen main mic is not an extra");
        assert_eq!(v.get("microphone", None).unwrap(), json!("MacBook Pro Microphone (built-in)"));
        assert_eq!(v.get("extra_microphone", Some("shure")).unwrap(), json!(false));
    }

    /// "Enable app audio from Ego browser": the App Audio row by the app's name.
    #[test]
    fn app_audio_by_app_name() {
        let t = tempfile::tempdir().unwrap();
        let v = view(t.path());
        assert_eq!(set(&v, "app_audio", Some("Ego browser"), json!(true)).unwrap(), [UiAction::SetAppRecorded { id: "com.ego.browser".into(), on: true }]);
        assert_eq!(set(&v, "app_audio", Some("ego"), json!(true)).unwrap(), [UiAction::SetAppRecorded { id: "com.ego.browser".into(), on: true }]);
        assert_eq!(set(&v, "app_audio", Some("Discord"), json!(false)).unwrap(), [UiAction::SetAppRecorded { id: "com.hnc.Discord".into(), on: false }]);
        assert!(set(&v, "app_audio", Some("Safari"), json!(true)).unwrap_err().to_string().contains("Ego Browser, Discord"));
        assert_eq!((v.get("app_audio", Some("Discord")).unwrap(), v.get("app_audio", None).unwrap()), (json!(true), json!(["Discord"])));
        let empty = View { apps: ui::AppAudio::default(), ..v };
        assert!(set(&empty, "app_audio", Some("Ego"), json!(true)).unwrap_err().to_string().contains("once it plays sound"));
    }

    #[test]
    fn seeing() {
        let t = tempfile::tempdir().unwrap();
        let v = view(t.path());
        assert_eq!(set(&v, "recording_resolution", None, json!("720p")).unwrap(), [UiAction::SetScreenRecording(ui::ScreenRecording { resolution: ui::ScreenResolution::P720, fps: 5 })]);
        assert_eq!(set(&v, "recording_fps", None, json!(10)).unwrap(), [UiAction::SetScreenRecording(ui::ScreenRecording { resolution: ui::ScreenResolution::HalfNative, fps: 10 })]);
        assert!(set(&v, "recording_resolution", None, json!("8k")).is_err());
        assert!(set(&v, "recording_fps", None, json!(0)).is_err() && set(&v, "recording_fps", None, json!(30)).is_err(), "only the menu's rates");
        assert_eq!(set(&v, "islands_on_streams", None, json!(true)).unwrap(), [UiAction::SetIslandsOnStreams(true)]);
        assert_eq!(v.get("recording_resolution", None).unwrap(), json!("half"));
    }

    /// The agent's model among the added ones (by name or id) or the engine's; thinking and context for the selected one.
    #[test]
    #[cfg_attr(feature = "relay-only", ignore = "the engine, provider and API-key settings Heimdall T3 removes or pins (Settings::t3native_normalize, settings_tool::T3_NOT_HERE)")]
    fn agent_model_thinking_and_context() {
        let t = tempfile::tempdir().unwrap();
        let v = view(t.path());
        assert_eq!(set(&v, "agent_model", None, json!("local")).unwrap(), [UiAction::SelectLocalAgent]);
        assert_eq!(set(&v, "agent_model", None, json!("local/Qwen 3.8 27B")).unwrap(), [UiAction::SelectEngineModel("qwen3.8-27b".into())]);
        assert!(set(&v, "agent_model", None, json!("gpt-9-ultra")).is_err());
        let level = v.settings.selected_api_model().map(|m| m.thinking_levels(None)).unwrap_or_default();
        if let (Some(m), Some(l)) = (v.settings.selected_api_model(), level.last()) {
            assert_eq!(set(&v, "agent_thinking", None, json!(l)).unwrap(), [UiAction::SetApiModelThinking { provider: m.provider.clone(), id: m.id.clone(), level: l.to_string() }]);
        }
        assert!(set(&v, "agent_thinking", None, json!("extreme")).is_err());
        let mut local = v.clone();
        local.settings.agent_model = agent::provider::AgentModel::Local;
        assert_eq!(set(&local, "agent_thinking", None, json!("high")).unwrap(), [UiAction::SetEngineThinking("high".into())]);
        assert!(set(&local, "agent_thinking", None, json!("max")).is_err(), "the local model has no max");
        assert_eq!(set(&local, "agent_context", None, json!(128_000)).unwrap(), [UiAction::SetEngineContext(128_000)]);
        assert!(set(&local, "agent_context", None, json!(8192)).is_err(), "below the menu's first stop");
        assert_eq!(local.get("agent_model", None).unwrap(), json!("local"), "no model loaded yet: the engine itself");
        local.settings.engine_model = "qwen3.8-27b".into();
        assert_eq!(local.get("agent_model", None).unwrap(), json!("local/Qwen 3.8 27B"), "the engine model by its menu label");
    }

    /// Claude Code subscription (Toby, 30 Oct 06:18): on and off, its model and its account, each as the menu's own row; only what
    /// T3 lists (the menu's rows) is offered or taken.
    #[test]
    #[cfg_attr(feature = "relay-only", ignore = "the engine, provider and API-key settings Heimdall T3 removes or pins (Settings::t3native_normalize, settings_tool::T3_NOT_HERE)")]
    fn claude_via_t3_its_model_and_account() {
        let t = tempfile::tempdir().unwrap();
        let mut v = view(t.path());
        assert_eq!((v.get("agent_relay", None).unwrap(), v.get("agent_relay_model", None).unwrap(), v.get("agent_relay_account", None).unwrap()),
            (json!(false), json!("claude-opus-5-5"), json!("automatic")), "off, on T3's first model, automatic");
        assert_eq!(set(&v, "agent_relay", None, json!(true)).unwrap(), [UiAction::SelectAgentRelay]);
        assert_eq!(set(&v, "agent_relay_model", None, json!("claude-sonnet-5-5")).unwrap(), [UiAction::SelectRelayModel("claude-sonnet-5-5".into())]);
        assert_eq!(set(&v, "agent_relay_model", None, json!("sonnet")).unwrap(), [UiAction::SelectRelayModel("claude-sonnet-5-5".into())], "by the menu's name");
        assert_eq!(set(&v, "agent_relay_account", None, json!("claudeAgent_claude_code_2")).unwrap(), [UiAction::SelectRelayAccount(Some("claudeAgent_claude_code_2".into()))]);
        assert_eq!(set(&v, "agent_relay_account", None, json!("Claude (work)")).unwrap(), [UiAction::SelectRelayAccount(Some("claudeAgent_claude_code_2".into()))]);
        assert_eq!(set(&v, "agent_relay_account", None, json!("Automatic")).unwrap(), [UiAction::SelectRelayAccount(None)]);
        let e = set(&v, "agent_relay_model", None, json!("claude-haiku-9")).unwrap_err().to_string();
        assert!(e.starts_with("NOT_CHANGED: no Claude model T3 lists named claude-haiku-9") && e.contains("Claude Opus 5.5"), "{e}");
        let e = set(&v, "agent_relay_account", None, json!("claudeAgent_3")).unwrap_err().to_string();
        assert!(e.starts_with("NOT_CHANGED: no Claude account T3 lists") && e.contains("Claude (work)"), "{e}");
        assert!(v.choices("agent_relay_account").starts_with("automatic, claudeAgent (Claude), claudeAgent_claude_code_2"), "{}", v.choices("agent_relay_account"));
        assert!(v.choices("agent_relay_model").contains("claude-sonnet-5-5 (Claude Sonnet 5.5)"));
        assert!(set(&v, "agent_relay", None, json!(false)).unwrap().is_empty(), "off already: nothing sent");
        // Off: the row of the model it goes back to.
        v.settings.agent_relay = true;
        v.settings.agent_model = agent::provider::AgentModel::Local;
        assert_eq!(set(&v, "agent_relay", None, json!(false)).unwrap(), [UiAction::SelectLocalAgent]);
        v.settings.agent_model = agent::provider::AgentModel::Api { provider: "anthropic".into(), id: "claude-opus-5-5".into() };
        assert_eq!(set(&v, "agent_relay", None, json!(false)).unwrap(), [UiAction::SelectApiModel { provider: "anthropic".into(), id: "claude-opus-5-5".into() }]);
        v.settings.agent_model = agent::provider::AgentModel::Unchosen;
        assert!(set(&v, "agent_relay", None, json!(false)).is_err());
        // T3 not answered yet: nothing to offer but Automatic.
        let none = View { relay_models: vec![], relay_accounts: vec![], ..v.clone() };
        assert!(set(&none, "agent_relay_model", None, json!("claude-opus-5-5")).unwrap_err().to_string().contains("has not listed"));
        assert!(set(&none, "agent_relay_account", None, json!("claudeAgent")).unwrap_err().to_string().contains("has not listed"));
        assert_eq!(set(&none, "agent_relay_account", None, json!("automatic")).unwrap(), [UiAction::SelectRelayAccount(None)]);
        v.settings.agent_relay_account = Some("claudeAgent_claude_code_2".into());
        assert_eq!(v.get("agent_relay_account", None).unwrap(), json!("claudeAgent_claude_code_2"));
    }

    /// Personalisation: the name (the wake word), the user's name, the mark, the speaking model and voice, the speed
    /// and the wake sound, each as the menu's own action, invalid values refused before anything is sent.
    #[test]
    fn personalisation() {
        let t = tempfile::tempdir().unwrap();
        let v = view(t.path());
        assert_eq!(set(&v, "name", None, json!("Ivy")).unwrap(), [UiAction::Identity(IdentityAction::SetName("Ivy".into()))]);
        assert_eq!(set(&v, "user_name", None, json!("Evelyn")).unwrap(), [UiAction::Identity(IdentityAction::SetUserName("Evelyn".into()))]);
        assert!(set(&v, "name", None, json!("Ivy!")).unwrap_err().to_string().starts_with("NOT_CHANGED: Only letters"));
        assert!(set(&v, "name", None, json!("Okay")).is_err());
        assert_eq!(set(&v, "icon", None, json!("helmet")).unwrap(), [UiAction::Identity(IdentityAction::SetIcon(ui::identity::Icon::Helmet))]);
        let svg = r#"<svg viewBox="0 0 16 16"><circle cx="8" cy="8" r="6"/></svg>"#;
        let drawn = set(&v, "icon", None, json!(svg)).unwrap();
        let [UiAction::Identity(IdentityAction::SetIcon(ui::identity::Icon::Image { path }))] = drawn.as_slice() else { panic!("{drawn:?}") };
        assert!(path.starts_with(t.path().join("identity")));
        assert_eq!(set(&v, "voice", None, json!("bryony")).unwrap(), [UiAction::SpeechVoice(ui::speech_voice::SpeechVoiceAction::SetPreset("Bryony".into()))]);
        assert!(set(&v, "voice", None, json!("Nobody")).is_err());
        assert!(set(&v, "speaking_model", None, json!("Supertonic")).is_err());
        assert!(set(&v, "speaking_model", None, json!("elevenlabs")).is_err(), "ElevenLabs needs a voice");
        let mut drama = v.clone();
        drama.voices.local = ui::speech_voice::LocalVoice::Drama3;
        assert!(set(&drama, "voice", None, json!("Bryony")).is_err(), "Drama 3 has one voice: the voice is not quietly ignored");
        assert_eq!(set(&v, "voice_speed", None, json!(120)).unwrap(), [UiAction::SetVoiceSpeed(120)]);
        assert_eq!(set(&v, "voice_speed", None, json!("110%")).unwrap(), [UiAction::SetVoiceSpeed(110)]);
        assert!(set(&v, "voice_speed", None, json!(200)).is_err() && set(&v, "voice_speed", None, json!(50)).is_err());
        assert_eq!(set(&v, "wake_sound", None, json!(false)).unwrap(), [UiAction::SetWakeSound(false)]);
        assert_eq!(v.get("voice", None).unwrap(), json!(format!("phonon · {}", v.voices.preset)));
    }

    /// Bug note 2026-11-07T02-02-35: "lock the dynamic islands to the MSI display", and back to following, by voice.
    #[test]
    fn islands_display_locks_to_a_connected_display_and_follows_again() {
        let t = tempfile::tempdir().unwrap();
        let mut v = view(t.path());
        assert_eq!(v.get("islands_display", None).unwrap(), json!("follow"), "following is the default");
        let connected = vec!["Built-in Retina Display".to_string(), "MSI MAG 271QPX".to_string()];
        assert_eq!(islands_display("MSI", &connected).unwrap(), Some("MSI MAG 271QPX".into()), "a part names it; the full name is kept");
        assert_eq!(islands_display("built-in retina display", &connected).unwrap(), Some("Built-in Retina Display".into()));
        for f in ["follow", "Follow Cursor", "cursor"] {
            assert_eq!(islands_display(f, &connected).unwrap(), None, "{f}");
        }
        let e = islands_display("LG", &connected).unwrap_err().to_string();
        assert!(e.starts_with("NOT_CHANGED") && e.contains("MSI MAG 271QPX"), "{e}");
        assert_eq!(islands_display("MSI MAG 271QPX", &[]).unwrap(), Some("MSI MAG 271QPX".into()), "before the UI listed displays");
        // Through the tool: no displays listed in tests, so the name is kept as said.
        assert_eq!(set(&v, "islands_display", None, json!("follow")).unwrap(), [UiAction::SetIslandsDisplay(None)]);
        assert!(set(&v, "islands_display", None, json!(true)).is_err(), "a name or follow");
        v.settings.islands_display = Some("MSI MAG 271QPX".into());
        assert_eq!(v.get("islands_display", None).unwrap(), json!("MSI MAG 271QPX"));
        assert!(v.list().contains(" islands_display=MSI MAG 271QPX;"), "{}", v.list());
        // "follow" written into settings.json by hand is Follow Cursor, not a display named "follow".
        v.settings.islands_display = Some("follow".into());
        assert_eq!(v.settings.islands_display_lock(), None);
        assert_eq!(v.get("islands_display", None).unwrap(), json!("follow"));
    }

    #[test]
    #[cfg_attr(feature = "relay-only", ignore = "the engine, provider and API-key settings Heimdall T3 removes or pins (Settings::t3native_normalize, settings_tool::T3_NOT_HERE)")]
    fn background_windows_and_login() {
        let t = tempfile::tempdir().unwrap();
        let v = view(t.path());
        assert_eq!(set(&v, "background_model", None, json!("anthropic/claude-sonnet-5-5")).unwrap(), [UiAction::SetBackgroundModel { provider: "anthropic".into(), id: "claude-sonnet-5-5".into() }]);
        assert_eq!(set(&v, "background_model", None, json!("local/qwen 3.8 27b")).unwrap(), [UiAction::SetBackgroundModel { provider: ui::LOCAL_ENGINE.into(), id: "qwen3.8-27b".into() }]);
        assert!(set(&v, "background_model", None, json!("nowhere/x")).is_err() && set(&v, "background_model", None, json!("sonnet")).is_err());
        assert_eq!(set(&v, "background_task", Some("Voice Names"), json!(false)).unwrap(), [UiAction::SetBackgroundTask { task: ui::BackgroundTask::VoiceNames, on: false }]);
        assert_eq!(set(&v, "background_task", Some("day_timeline"), json!(true)).unwrap(), [UiAction::SetBackgroundTask { task: ui::BackgroundTask::DayTimeline, on: true }]);
        assert!(set(&v, "background_task", Some("mining"), json!(true)).is_err() && set(&v, "background_task", None, json!(true)).is_err());
        assert_eq!(set(&v, "show_islands", None, json!(false)).unwrap(), [UiAction::SetIslandsShown(false)]);
        assert_eq!(set(&v, "launch_at_login", None, json!(true)).unwrap(), [UiAction::SetLaunchAtLogin(true)]);
        assert!(set(&v, "launch_at_login", None, json!("sometimes")).is_err());
        assert_eq!(v.get("background_task", None).unwrap(), json!(["islands", "day_timeline", "voice_names"]));
        assert_eq!(set(&v, "background_task", Some("day_timeline"), json!(false)).unwrap(), [UiAction::SetBackgroundTask { task: ui::BackgroundTask::DayTimeline, on: false }]);
    }

    /// A T3 instance and a model's thinking level, as the menu sends them; a Codex instance never in the personal edition.
    #[test]
    #[cfg_attr(feature = "relay-only", ignore = "the engine, provider and API-key settings Heimdall T3 removes or pins (Settings::t3native_normalize, settings_tool::T3_NOT_HERE)")]
    fn background_model_on_t3_with_a_level() {
        let t = tempfile::tempdir().unwrap();
        let mut v = view(t.path());
        let t3 = "t3:claudeAgent_claude_code_2";
        assert_eq!(set(&v, "background_model", None, json!("t3:claudeAgent_claude_code_2/claude-haiku-5-5")).unwrap(),
            [UiAction::SetBackgroundModel { provider: t3.into(), id: "claude-haiku-5-5".into() }]);
        assert_eq!(set(&v, "background_model", None, json!("t3:claudeAgent_claude_code_2/claude-haiku-5-5@low")).unwrap(), [
            UiAction::SetBackgroundModel { provider: t3.into(), id: "claude-haiku-5-5".into() },
            UiAction::SetBackgroundEffort { provider: t3.into(), id: "claude-haiku-5-5".into(), level: "low".into() }]);
        assert_eq!(set(&v, "background_model", None, json!("anthropic/claude-haiku-5-5@default")).unwrap()[1],
            UiAction::SetBackgroundEffort { provider: "anthropic".into(), id: "claude-haiku-5-5".into(), level: String::new() });
        if !crate::edition::PUBLIC { assert!(set(&v, "background_model", None, json!("t3:codex/gpt-6.1-sol")).is_err(), "never Codex via T3"); }
        // With T3's list known, a level it does not list is refused, and the choices name the levels.
        crate::background_call::t3::publish_catalog(&serde_json::from_str(include_str!("background_t3_capabilities.json")).unwrap());
        assert!(set(&v, "background_model", None, json!("t3:claudeAgent_claude_code_2/claude-haiku-5-5@ultracode")).is_err());
        assert!(v.choices("background_model").contains("t3:claudeAgent_claude_code_2/claude-haiku-5-5 @low|medium|high|xhigh|max|ultrathink"));
        v.settings.background_model = crate::background_model::BackgroundModel { provider: t3.into(), id: "claude-haiku-5-5".into() };
        v.settings.background_efforts = vec![crate::background_model::BackgroundEffort { provider: t3.into(), id: "claude-haiku-5-5".into(), level: "low".into() }];
        assert_eq!(v.get("background_model", None).unwrap(), json!("t3:claudeAgent_claude_code_2/claude-haiku-5-5@low"));
    }

    /// The fallback's paid step: off by default, set only as a yes or no.
    #[test]
    #[cfg_attr(feature = "relay-only", ignore = "the engine, provider and API-key settings Heimdall T3 removes or pins (Settings::t3native_normalize, settings_tool::T3_NOT_HERE)")]
    fn the_paid_fallback_is_a_switch() {
        let t = tempfile::tempdir().unwrap();
        let mut v = view(t.path());
        assert_eq!(v.get("background_model", Some("paid_fallback")).unwrap(), json!(false));
        assert_eq!(set(&v, "background_model", Some("paid fallback"), json!(true)).unwrap(), [UiAction::SetBackgroundFallbackPaid(true)]);
        assert!(set(&v, "background_model", Some("paid_fallback"), json!("maybe")).is_err());
        v.settings.background_fallback_paid = true;
        assert_eq!(v.get("background_model", Some("paid_fallback")).unwrap(), json!(true));
    }

    /// A task's own model (the islands model): set, read, and back to the shared one.
    #[test]
    #[cfg_attr(feature = "relay-only", ignore = "the engine, provider and API-key settings Heimdall T3 removes or pins (Settings::t3native_normalize, settings_tool::T3_NOT_HERE)")]
    fn a_tasks_own_model() {
        let t = tempfile::tempdir().unwrap();
        let mut v = view(t.path());
        assert_eq!(set(&v, "background_model", Some("islands"), json!("t3:claudeAgent_claude_code_2/claude-haiku-5-5")).unwrap(),
            [UiAction::SetTaskModel { task: ui::BackgroundTask::Islands, provider: "t3:claudeAgent_claude_code_2".into(), id: "claude-haiku-5-5".into() }]);
        assert_eq!(set(&v, "background_model", Some("Voice Names"), json!("anthropic/claude-sonnet-5-5")).unwrap(),
            [UiAction::SetTaskModel { task: ui::BackgroundTask::VoiceNames, provider: "anthropic".into(), id: "claude-sonnet-5-5".into() }]);
        assert_eq!(set(&v, "background_model", Some("islands"), json!("shared")).unwrap(),
            [UiAction::SetTaskModel { task: ui::BackgroundTask::Islands, provider: String::new(), id: String::new() }]);
        assert!(set(&v, "background_model", Some("mining"), json!("anthropic/x")).is_err() && set(&v, "background_model", Some("islands"), json!("nowhere/x")).is_err());
        // Retired background tasks are rejected.
        assert!(set(&v, "background_model", Some("suggestions"), json!("openai/gpt-6-luna")).is_err());
        assert_eq!(set(&v, "background_model", Some("day_timeline"), json!("openai/gpt-6-luna")).unwrap(),
            [UiAction::SetTaskModel { task: ui::BackgroundTask::DayTimeline, provider: "openai".into(), id: "gpt-6-luna".into() }]);
        v.settings.task_models = crate::background_model::default_task_models();
        let islands = if crate::edition::PUBLIC { json!("shared") } else { json!("t3:claudeAgent_claude_code_2/claude-haiku-5-5") };
        assert_eq!(v.get("background_model", Some("islands")).unwrap(), islands);
        assert_eq!(v.get("background_model", Some("day_timeline")).unwrap(), json!("shared"));
    }
}

// ---- night1130 accounts-routing ----
#[cfg(test)]
mod night1130_accounts_routing_tests {
    use super::tests::view;
    use super::*;

    fn set(v: &View, key: &str, item: Option<&str>, value: Value) -> Result<Vec<UiAction>> {
        plan(v, key, item, &value, None).map(|p| p.actions)
    }
    fn accounts() -> Vec<ui::RelayAccount> {
        [("claudeAgent", "Claude"), ("claudeAgent_claude_code_2", "Claude code 2"), ("codex", "Codex"), ("antigravity", "Antigravity")]
            .map(|(id, name)| ui::RelayAccount { id: id.into(), name: name.into() }).to_vec()
    }

    /// Toby, 30 Nov 10:05, in words: "only this, that and that sub". Names or ids, "all" for every account; an account T3
    /// does not list is refused.
    #[test]
    fn the_allowed_accounts_are_set_in_words() {
        let t = tempfile::tempdir().unwrap();
        let mut v = view(t.path());
        v.relay_accounts = accounts();
        assert_eq!(v.get("allowed_accounts", None).unwrap(), json!("all"));
        assert_eq!(set(&v, "allowed_accounts", None, json!("claudeAgent, Codex and Antigravity")).unwrap(),
            [UiAction::SetAllowedAccounts(vec!["claudeAgent".into(), "codex".into(), "antigravity".into()])]);
        assert_eq!(set(&v, "allowed_accounts", None, json!("claudeagent")).unwrap(), [UiAction::SetAllowedAccounts(vec!["claudeAgent".into()])]);
        assert_eq!(set(&v, "allowed_accounts", None, json!("all")).unwrap(), [UiAction::SetAllowedAccounts(vec![])]);
        assert!(set(&v, "allowed_accounts", None, json!("Gemini")).is_err());
        assert!(v.choices("allowed_accounts").contains("claudeAgent_claude_code_2 (Claude code 2)"));
        v.settings.allowed_accounts = vec!["claudeAgent".into()];
        assert_eq!(v.get("allowed_accounts", None).unwrap(), json!(["claudeAgent"]));
        if crate::edition::RELAY_ONLY {
            v.relay_accounts.push(ui::RelayAccount { id:"muse".into(), name:"Muse Code".into() });
            assert_eq!(set(&v,"agent_relay_account",None,json!("muse")).unwrap(),[UiAction::SelectRelayAccount(Some("muse".into()))]);
            assert_eq!(v.settings.allowed_accounts,["claudeAgent"]);
        }
        // The relay on an account off his list: refused, with what to do.
        let e = set(&v, "agent_relay_account", None, json!("Claude code 2")).unwrap_err().to_string();
        assert!(e.contains("not on the accounts") && e.contains("allowed_accounts"), "{e}");
        assert!(set(&v, "agent_relay_account", None, json!("claudeAgent")).is_ok());
    }

    /// Bug note 2026-11-30T07-13-55: one switch for every background job, beside each job's own.
    #[test]
    fn one_switch_turns_every_background_job_off() {
        let t = tempfile::tempdir().unwrap();
        let mut v = view(t.path());
        assert_eq!(v.get("background_task", Some("all")).unwrap(), json!(true));
        assert_eq!(set(&v, "background_task", Some("all"), json!(false)).unwrap(), [UiAction::SetBackgroundAll(false)]);
        assert_eq!(set(&v, "background_task", Some("voice_names"), json!(false)).unwrap(), [UiAction::SetBackgroundTask { task: ui::BackgroundTask::VoiceNames, on: false }]);
        v.settings.background_all_off = true;
        assert_eq!(v.get("background_task", Some("All")).unwrap(), json!(false));
        assert_eq!(v.settings.background_off_now().len(), ui::BackgroundTask::ALL.len(), "every job off");
        v.settings.background_all_off = false;
        v.settings.background_off = vec!["voice_names".into()];
        assert_eq!(v.settings.background_off_now(), ["voice_names"], "each keeps its own switch");
    }
}
// ---- end night1130 accounts-routing ----
