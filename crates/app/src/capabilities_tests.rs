use super::*;
use serde_json::json;

fn facts(view: &crate::settings_tool::View, screen: bool, ax: bool) -> MacFacts<'_> {
    MacFacts { view, permissions: Permissions { screen_recording: screen, accessibility: ax }, personal: true }
}
fn find<'a>(all: &'a [Capability], id: &str) -> &'a Capability { all.iter().find(|c| c.id == id).unwrap_or_else(|| panic!("no {id} in {:?}", all.iter().map(|c| &c.id).collect::<Vec<_>>())) }

/// Toby, 13 Dec 17:15: every entry says why it cannot be used, from real state, never assumed ready.
#[test]
fn mac_entries_say_why_each_is_or_is_not_usable() {
    let dir = tempfile::tempdir().unwrap();
    let mut view = crate::settings_tool::tests::view(dir.path());
    view.listening = false;
    view.settings.computer_control = true;
    view.settings.screen_off = false;
    let all = mac_entries(&facts(&view, false, false), 1.0);
    let listening = find(&all, "mac.listening");
    assert_eq!((listening.status, listening.setting.as_deref()), (Status::Off, Some("listening")));
    assert_eq!(listening.actions[0].id, "listening=on");
    assert_eq!(find(&all, "mac.screen").status, Status::NeedsPermission, "his switch is on, the permission is not");
    assert_eq!(find(&all, "mac.computer_control").status, Status::NeedsPermission);
    assert!(find(&all, "mac.microphone").reason.as_deref().unwrap().contains("Listening is off"));
    assert_eq!(find(&all, "mac.output_device").status, Status::NotBuilt, "software not built, said as such");
    let discord = find(&all, "mac.app_audio.discord");
    assert_eq!(discord.status, Status::Ready, "Discord is recorded in the fake");
    // With the permissions there, the same switches are ready.
    let all = mac_entries(&facts(&view, true, true), 1.0);
    assert_eq!(find(&all, "mac.screen").status, Status::Ready);
    assert_eq!(find(&all, "mac.computer_control").status, Status::Ready);
}

#[test]
fn no_camera_is_a_hardware_limit_and_takes_gaze_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut view = crate::settings_tool::tests::view(dir.path());
    view.cameras.devices.clear();
    view.settings.eye_tracking = true;
    let all = mac_entries(&facts(&view, true, true), 1.0);
    assert_eq!(find(&all, "mac.camera").status, Status::HardwareAbsent);
    let gaze = find(&all, "mac.gaze");
    assert_eq!(gaze.status, Status::HardwareAbsent);
    assert!(gaze.actions.is_empty(), "nothing to turn on without a camera");
}

#[test]
fn the_public_edition_lists_no_camera_or_gaze() {
    let dir = tempfile::tempdir().unwrap();
    let view = crate::settings_tool::tests::view(dir.path());
    let all = mac_entries(&MacFacts { view: &view, permissions: Permissions::default(), personal: false }, 1.0);
    assert!(all.iter().all(|c| c.id != "mac.camera" && c.id != "mac.gaze"));
}

fn phone_items() -> Vec<serde_json::Value> {
    vec![
        json!({"id": "phone.motion", "device": "phone", "kind": "sense", "label": "Motion", "status": "ready", "when":{"locked":"off","on_screen":"ready"}, "updated": 5.0}),
        json!({"id": "phone.torch", "device": "phone", "kind": "act", "label": "Torch", "status": "ready", "actions": [{"id": "torch=on", "label": "On", "safety": "safe"}], "updated": 5.0}),
        json!({"id": "phone.location", "device": "phone", "kind": "sense", "label": "Location", "status": "needs_permission", "reason": "Location is set to Never", "updated": 5.0}),
    ]
}

#[test]
fn the_phone_reports_its_own_and_goes_offline_with_its_last_state() {
    let mut inv = Inventory::new();
    let g0 = inv.generation();
    assert_eq!(inv.set_phone(&phone_items(), 9.0), Ok(3));
    assert!(inv.generation() > g0);
    let all = inv.snapshot();
    assert_eq!(find(&all, "phone.torch").status, Status::Ready);
    assert_eq!(find(&all, "phone.motion").when.as_ref().unwrap()["locked"], "off");
    assert!(find(&all, "phone.motion").reason.as_deref().unwrap().contains("While locked"));
    inv.phone_gone();
    let all = inv.snapshot();
    let torch = find(&all, "phone.torch");
    assert_eq!(torch.status, Status::Offline);
    assert!(torch.actions.is_empty(), "no taps on a phone that is gone");
    assert!(torch.reason.as_deref().unwrap().contains("was ready when last seen"));
    assert!(find(&all, "phone.location").reason.as_deref().unwrap().contains("Location is set to Never"));
    // A new report brings it back.
    inv.set_phone(&phone_items(), 10.0).unwrap();
    assert_eq!(find(&inv.snapshot(), "phone.torch").status, Status::Ready);
}

#[test]
fn the_phone_speaks_only_for_itself() {
    let mut inv = Inventory::new();
    let bad = vec![json!({"id": "mac.listening", "device": "mac", "kind": "sense", "label": "x", "status": "ready", "updated": 1.0})];
    assert!(inv.set_phone(&bad, 1.0).is_err());
    let bad = vec![json!({"id": "phone.x", "device": "mac", "kind": "sense", "label": "x", "status": "ready", "updated": 1.0})];
    assert!(inv.set_phone(&bad, 1.0).is_err());
    assert!(inv.snapshot().is_empty());
}

#[test]
fn the_mac_read_again_changes_the_generation_only_when_something_moved() {
    let dir = tempfile::tempdir().unwrap();
    let view = crate::settings_tool::tests::view(dir.path());
    let mut inv = Inventory::new();
    assert!(inv.set_mac(mac_entries(&facts(&view, true, true), 1.0)));
    let g = inv.generation();
    assert!(!inv.set_mac(mac_entries(&facts(&view, true, true), 2.0)), "only the time moved");
    assert_eq!(inv.generation(), g);
}

#[test]
fn the_tool_names_reasons_and_tells_limits_from_unbuilt_software() {
    let dir = tempfile::tempdir().unwrap();
    let mut view = crate::settings_tool::tests::view(dir.path());
    view.cameras.devices.clear();
    let mut inv = Inventory::new();
    inv.set_mac(mac_entries(&facts(&view, true, true), 1.0));
    inv.set_phone(&phone_items(), 1.0).unwrap();
    let text = tool_text(&inv.snapshot(), &json!({}));
    assert!(text.contains("mac.camera · Camera · no such hardware (cannot be built)"), "{text}");
    assert!(text.contains("mac.output_device · Sound output device · not built yet (can be built)"), "{text}");
    assert!(text.contains("phone.location · Location · needs permission: Location is set to Never"), "{text}");
    let phone = tool_text(&inv.snapshot(), &json!({"device": "phone"}));
    assert!(!phone.contains("mac."), "{phone}");
    assert!(tool_text(&[], &json!({"device": "phone"})).contains("has not reported"));
}

#[test]
fn the_capability_json_is_the_contracts() {
    let c = Capability { when: None, id: "phone.torch".into(), device: "phone".into(), kind: Kind::Act, label: "Torch".into(), status: Status::NeedsPermission, reason: Some("r".into()), setting: None,
        actions: vec![CapAction { id: "torch=on".into(), label: "On".into(), safety: Safety::Safe }], value: None, updated: 2.0 };
    assert_eq!(serde_json::to_value(&c).unwrap(), json!({"id": "phone.torch", "device": "phone", "kind": "act", "label": "Torch", "status": "needs_permission", "reason": "r",
        "actions": [{"id": "torch=on", "label": "On", "safety": "safe"}], "updated": 2.0}));
}
