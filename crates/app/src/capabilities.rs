//! What the Mac and the paired iPhone can do right now, for panels and the agent (panels contract
//! `Assistant/Plans/heimdall-panels-2026-12-13.md`, "Capability inventory"; Toby, 13 Dec 2026 17:15: "Everything should
//! be malleable ... just by talking").
//!
//! The host is authoritative. The Mac's entries are read from the menu's own state (`settings_tool::View`) and from
//! permission checks that never prompt (`CGPreflightScreenCaptureAccess`, `AXIsProcessTrusted`); the phone reports its
//! own (`POST /v1/phone/capabilities`) and they are kept, marked `offline` with their last `updated`, while it is gone.
//! Every entry says why something is unavailable: a setting of his (`off`), a missing permission, the hardware or the
//! OS (cannot be built), or software Heimdall has not built yet (`not_built`). Nothing here raises a prompt, reads the
//! Keychain or touches a device.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Mutex;

/// Why a capability can or cannot be used now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Ready,
    /// A user setting has it off (`setting` names it).
    Off,
    /// A macOS or iOS permission is missing.
    NeedsPermission,
    /// The device has no such hardware: cannot be built.
    HardwareAbsent,
    /// The OS forbids it: cannot be built.
    OsLimit,
    /// The hardware and OS allow it; Heimdall does not do it yet.
    NotBuilt,
    /// The phone is not connected; the last known state is kept.
    Offline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind { Sense, Act, Setting, Output }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Safety {
    /// Local and reversible: runs from a tap.
    Safe,
    /// Deleting, sending, posting, paying, installing, system settings: an ask card first.
    Confirm,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CapAction {
    pub id: String,
    pub label: String,
    pub safety: Safety,
}

/// One entry, exactly the contract's JSON.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Capability {
    pub id: String,
    pub device: String,
    pub kind: Kind,
    pub label: String,
    pub status: Status,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setting: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<CapAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<BTreeMap<String, String>>,
    /// Epoch seconds when this state was read.
    pub updated: f64,
}

/// What panels read: the inventory, by id.
pub trait Capabilities: Send + Sync {
    fn all(&self) -> Vec<Capability>;
    fn get(&self, id: &str) -> Option<Capability> { self.all().into_iter().find(|c| c.id == id) }
}

/// Permission states read without a prompt.
#[derive(Clone, Copy, Debug, Default)]
pub struct Permissions {
    pub screen_recording: bool,
    pub accessibility: bool,
}

impl Permissions {
    /// The live Mac's, with the checks that never ask.
    pub fn live() -> Permissions {
        #[cfg(target_os = "macos")]
        {
            #[link(name = "CoreGraphics", kind = "framework")]
            extern "C" { fn CGPreflightScreenCaptureAccess() -> bool; }
            #[link(name = "ApplicationServices", kind = "framework")]
            extern "C" { fn AXIsProcessTrusted() -> bool; }
            // SAFETY: both are plain queries with no arguments; neither shows a prompt.
            unsafe { Permissions { screen_recording: CGPreflightScreenCaptureAccess(), accessibility: AXIsProcessTrusted() } }
        }
        #[cfg(not(target_os = "macos"))]
        Permissions::default()
    }
}

fn act(id: &str, label: &str) -> CapAction { CapAction { id: id.into(), label: label.into(), safety: Safety::Safe } }

fn cap(id: &str, kind: Kind, label: &str, status: Status, now: f64) -> Capability {
    Capability { id: id.into(), device: id.split('.').next().unwrap_or("mac").into(), kind, label: label.into(), status, reason: None, setting: None, actions: vec![], value: None, when: None, updated: now }
}

/// A toggle of his: ready when on, `off` naming the setting when off; its action sets it (a `safe` tap: his setting).
fn toggle(id: &str, kind: Kind, label: &str, setting: &str, on: bool, now: f64) -> Capability {
    let mut c = cap(id, kind, label, if on { Status::Ready } else { Status::Off }, now);
    c.setting = Some(setting.into());
    c.value = Some(json!(on));
    c.actions = vec![if on { act(&format!("{setting}=off"), "Turn off") } else { act(&format!("{setting}=on"), "Turn on") }];
    if !on { c.reason = Some(format!("{label} is off in Heimdall's menu")); }
    c
}

/// What the Mac's entries are read from: the menu's view, the no-prompt permission checks, and whether this is the
/// personal edition (the phone, camera and gaze are personal only).
pub struct MacFacts<'a> {
    pub view: &'a crate::settings_tool::View,
    pub permissions: Permissions,
    pub personal: bool,
}

/// The Mac's entries. Each is read from real state; nothing is assumed ready.
pub fn mac_entries(f: &MacFacts, now: f64) -> Vec<Capability> {
    let v = f.view;
    let s = &v.settings;
    let mut out = vec![];
    // Hearing: Listening, then the microphone in use and the extras, then app audio sources.
    out.push(toggle("mac.listening", Kind::Sense, "Listening", "listening", v.listening, now));
    let connected: Vec<&ui::Microphone> = v.microphones.devices.iter().filter(|d| d.connected).collect();
    let mut mic = if connected.is_empty() && v.microphones.in_use.is_none() {
        let mut c = cap("mac.microphone", Kind::Sense, "Microphone", Status::HardwareAbsent, now);
        c.reason = Some("no input device is connected".into());
        c
    } else {
        let mut c = cap("mac.microphone", Kind::Setting, "Microphone", Status::Ready, now);
        let name = v.microphones.in_use.as_ref().and_then(|id| v.microphones.devices.iter().find(|d| &d.id == id)).map_or("Built-in microphone".to_string(), |d| d.name.clone());
        c.value = Some(json!({"in_use": name, "extras": v.microphones.devices.iter().filter(|d| v.microphones.extras.contains(&d.id)).map(|d| d.name.clone()).collect::<Vec<_>>(),
            "devices": connected.iter().map(|d| d.name.clone()).collect::<Vec<_>>()}));
        c.setting = Some("microphone".into());
        c.actions = connected.iter().map(|d| act(&format!("microphone={}", d.name), &d.name)).collect();
        c
    };
    if !v.listening && mic.status == Status::Ready { mic.reason = Some("Listening is off, so nothing is heard".into()); }
    out.push(mic);
    for app in &v.apps.apps {
        let mut c = toggle(&format!("mac.app_audio.{}", crate::islands::files::safe_id(&app.name).to_lowercase()), Kind::Sense, &format!("{} audio", app.name), "app_audio", app.recorded, now);
        c.actions = vec![act(&format!("app_audio:{}={}", app.name, if app.recorded { "off" } else { "on" }), if app.recorded { "Stop recording" } else { "Record" })];
        c.value = Some(json!({"recorded": app.recorded, "playing": app.playing}));
        out.push(c);
    }
    // Seeing the screen: his setting, then the permission.
    let mut seeing = toggle("mac.screen", Kind::Sense, "Seeing the screen", "seeing", !s.screen_off, now);
    if seeing.status == Status::Ready && !f.permissions.screen_recording {
        seeing.status = Status::NeedsPermission;
        seeing.reason = Some("Screen Recording permission is not granted in System Settings".into());
        seeing.actions = vec![act("open_settings:screen_recording", "Open Privacy settings")];
    }
    out.push(seeing);
    // Speaking and the voice.
    out.push(toggle("mac.speaking", Kind::Output, "Speaking", "speaking", s.speak_replies, now));
    let mut voice = cap("mac.voice", Kind::Setting, "Voice", Status::Ready, now);
    voice.value = Some(json!({"voice": crate::identity::voice_line(&v.voices), "speed": s.voice_speed_percent}));
    voice.setting = Some("voice".into());
    out.push(voice);
    out.push(toggle("mac.wake_sound", Kind::Output, "Wake sound", "wake_sound", s.wake_sound, now));
    // Acting on the Mac: computer control needs his switch and Accessibility.
    let mut control = toggle("mac.computer_control", Kind::Act, "Computer control", "computer_control", s.computer_control, now);
    if control.status == Status::Ready && !f.permissions.accessibility {
        control.status = Status::NeedsPermission;
        control.reason = Some("Accessibility permission is not granted in System Settings".into());
        control.actions = vec![act("open_settings:accessibility", "Open Privacy settings")];
    }
    out.push(control);
    // Camera and gaze (personal edition): hardware first, then his switches.
    if f.personal {
        let camera = if v.cameras.devices.is_empty() {
            let mut c = cap("mac.camera", Kind::Sense, "Camera", Status::HardwareAbsent, now);
            c.reason = Some("no camera is connected".into());
            c
        } else {
            let mut c = toggle("mac.camera", Kind::Sense, "Camera", "camera", s.camera, now);
            c.value = Some(json!({"on": s.camera, "devices": v.cameras.devices.iter().map(|d| d.name.clone()).collect::<Vec<_>>()}));
            c
        };
        let gaze_hw = camera.status != Status::HardwareAbsent;
        out.push(camera);
        let mut gaze = toggle("mac.gaze", Kind::Sense, "Where he looks", "eye_tracking", s.eye_tracking, now);
        if !gaze_hw {
            gaze.status = Status::HardwareAbsent;
            gaze.reason = Some("gaze needs a camera, and none is connected".into());
            gaze.actions.clear();
        }
        out.push(gaze);
    }
    // Showing things: the viewer is always there; the phone panel is personal only.
    let mut viewer = cap("mac.panels", Kind::Output, "Panels on the Mac", Status::Ready, now);
    viewer.reason = Some("reports and composed panels in the floating viewer".into());
    out.push(viewer);
    // Hardware the Mac has that Heimdall does not drive yet: said as software, not as a limit.
    for (id, label, why) in [
        ("mac.output_device", "Sound output device", "choosing the Mac's output device from Heimdall is not built yet; it follows the system output"),
        ("mac.brightness", "Display brightness", "Heimdall does not change brightness yet"),
    ] {
        let mut c = cap(id, Kind::Act, label, Status::NotBuilt, now);
        c.reason = Some(why.into());
        out.push(c);
    }
    out
}

/// The whole inventory: the Mac's entries as last read, the phone's as last reported.
#[derive(Default)]
pub struct Inventory {
    mac: Vec<Capability>,
    phone: BTreeMap<String, Capability>,
    phone_online: bool,
    generation: u64,
}

impl Inventory {
    pub fn new() -> Inventory { Inventory::default() }
    /// The Mac's entries read again; `true` when anything changed (the `capabilities` event goes out).
    pub fn set_mac(&mut self, entries: Vec<Capability>) -> bool {
        let same = self.mac.len() == entries.len() && self.mac.iter().zip(&entries).all(|(a, b)| strip_time(a) == strip_time(b));
        self.mac = entries;
        if !same { self.generation += 1 }
        !same
    }
    /// The phone's own report (`POST /v1/phone/capabilities`): its entries replace what it said before. Entries not
    /// on the phone's own `phone.` ids, or with a device other than `phone`, are refused: the phone speaks for itself
    /// only.
    pub fn set_phone(&mut self, items: &[Value], now: f64) -> Result<usize, String> {
        let mut next = BTreeMap::new();
        for item in items {
            let mut c: Capability = serde_json::from_value(item.clone()).map_err(|e| format!("a capability does not parse: {e}"))?;
            if c.device != "phone" || !c.id.starts_with("phone.") || c.id.len() > 64 {
                return Err(format!("{} is not a phone capability (device phone, id phone.…)", c.id));
            }
            c.label = c.label.chars().filter(|ch| !ch.is_control()).take(60).collect();
            if let Some(when) = &c.when {
                let conditions: Vec<_> = [("on_screen", "On screen"), ("behind", "In background"), ("locked", "While locked")]
                    .into_iter().filter_map(|(key, label)| when.get(key).map(|v| format!("{label} · {v}"))).collect();
                if !conditions.is_empty() {
                    let why = conditions.join(". ");
                    c.reason = Some(c.reason.map_or_else(|| why.clone(), |r| format!("{r}. {why}")));
                }
            }
            // PhoneCapabilities uses ClockSync.ms, the Mac inventory uses epoch seconds.
            if c.updated >= 1e12 { c.updated /= 1000.0 }
            if c.updated <= 0.0 { c.updated = now }
            next.insert(c.id.clone(), c);
        }
        let n = next.len();
        self.phone = next;
        self.phone_online = true;
        self.generation += 1;
        Ok(n)
    }
    /// The phone's stream ended: its entries stay with their last state, as `offline`.
    pub fn phone_gone(&mut self) {
        if self.phone_online {
            self.phone_online = false;
            self.generation += 1;
        }
    }
    pub fn snapshot(&self) -> Vec<Capability> {
        let mut out = self.mac.clone();
        out.extend(self.phone.values().cloned().map(|mut c| {
            if !self.phone_online {
                c.reason = Some(match c.status {
                    Status::Ready => "the phone is not connected; it was ready when last seen".into(),
                    _ => format!("the phone is not connected; last seen: {}", c.reason.clone().unwrap_or_else(|| format!("{:?}", c.status).to_lowercase())),
                });
                c.status = Status::Offline;
                c.actions.clear();
            }
            c
        }));
        out
    }
    pub fn generation(&self) -> u64 { self.generation }
}

fn strip_time(c: &Capability) -> Capability { Capability { updated: 0.0, ..c.clone() } }

/// The live inventory.
pub static INVENTORY: Mutex<Option<Inventory>> = Mutex::new(None);

fn with<T>(f: impl FnOnce(&mut Inventory) -> T) -> T {
    let mut g = INVENTORY.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(Inventory::new))
}

/// The live one as panels read it.
pub struct Live;
impl Capabilities for Live {
    fn all(&self) -> Vec<Capability> { with(|i| i.snapshot()) }
}

fn now_s() -> f64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64()) }

/// From the live loop, with the view `remote_settings::tick` built: the Mac's entries read again, and the event
/// when they changed.
pub fn refresh_mac(view: &crate::settings_tool::View) {
    let facts = MacFacts { view, permissions: Permissions::live(), personal: !crate::edition::PUBLIC };
    let changed = with(|i| i.set_mac(mac_entries(&facts, now_s())));
    if changed { publish() }
}

/// The `capabilities` event: the whole inventory.
pub fn frame() -> Value { json!({"items": Live.all(), "generation": with(|i| i.generation()), "at": now_s()}) }
pub fn publish() {
    crate::remote::publish("capabilities", frame());
    // Panels that show a capability are drawn again where they are open, each keeping its place.
    crate::panels::live::capabilities_moved();
}

/// `POST /v1/phone/capabilities {items, at}`.
pub fn phone_report(v: &Value) -> Result<usize, String> {
    let items = v["items"].as_array().ok_or("items must be a list")?;
    if items.len() > 200 { return Err("at most 200 capabilities".into()); }
    let n = with(|i| i.set_phone(items, now_s()))?;
    publish();
    Ok(n)
}

/// The phone's event stream ended.
pub fn phone_disconnected() {
    with(|i| i.phone_gone());
    publish();
}

/// The agent's `capabilities {device?, ids?}`: one line per entry, the reason when it is not ready.
pub fn tool_text(all: &[Capability], args: &Value) -> String {
    let device = args["device"].as_str();
    let ids: Option<Vec<&str>> = args["ids"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect());
    let picked: Vec<&Capability> = all.iter()
        .filter(|c| device.is_none_or(|d| c.device == d))
        .filter(|c| ids.as_ref().is_none_or(|l| l.contains(&c.id.as_str())))
        .collect();
    if picked.is_empty() {
        return match device {
            Some("phone") => "No phone capabilities known: the phone has not reported any (is the HeimdallRemote app connected?).".into(),
            _ => "No capabilities match.".into(),
        };
    }
    let status = |s: Status| match s {
        Status::Ready => "ready", Status::Off => "off (his setting)", Status::NeedsPermission => "needs permission",
        Status::HardwareAbsent => "no such hardware (cannot be built)", Status::OsLimit => "the OS forbids it (cannot be built)",
        Status::NotBuilt => "not built yet (can be built)", Status::Offline => "offline",
    };
    picked.iter().map(|c| {
        let mut line = format!("{} · {} · {}", c.id, c.label, status(c.status));
        if let Some(r) = &c.reason { line.push_str(&format!(": {r}")) }
        if !c.actions.is_empty() { line.push_str(&format!(" · actions: {}", c.actions.iter().map(|a| a.id.as_str()).collect::<Vec<_>>().join(", "))) }
        line
    }).collect::<Vec<_>>().join("\n")
}

pub fn tool(args: &Value) -> String { tool_text(&Live.all(), args) }

#[cfg(test)]
#[path = "capabilities_tests.rs"]
mod tests;
