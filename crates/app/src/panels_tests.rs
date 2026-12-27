use super::*;
use crate::capabilities::{Capabilities, Capability};
use serde_json::json;
use std::sync::Mutex;

struct Caps(Vec<Capability>);
impl Capabilities for Caps {
    fn all(&self) -> Vec<Capability> { self.0.clone() }
}

fn cap(v: Value) -> Capability { serde_json::from_value(v).unwrap() }

fn caps() -> Caps {
    Caps(vec![
        cap(json!({"id": "mac.listening", "device": "mac", "kind": "sense", "label": "Listening", "status": "off", "reason": "Listening is off in Heimdall's menu", "setting": "listening", "value": false,
            "actions": [{"id": "listening=on", "label": "Turn on", "safety": "safe"}], "updated": 1.0})),
        cap(json!({"id": "mac.microphone", "device": "mac", "kind": "sense", "label": "Microphone", "status": "ready", "value": {"in_use": "MacBook Pro Microphone"},
            "actions": [{"id": "microphone=MacBook Pro Microphone", "label": "MacBook Pro Microphone", "safety": "safe"}, {"id": "microphone=Desk Mic", "label": "Desk Mic", "safety": "safe"}], "updated": 1.0})),
        cap(json!({"id": "phone.microphone", "device": "phone", "kind": "sense", "label": "iPhone microphone", "status": "ready",
            "actions": [{"id": "live_mic=on", "label": "Listen here", "safety": "safe"}], "updated": 1.0})),
        cap(json!({"id": "phone.camera", "device": "phone", "kind": "sense", "label": "iPhone camera", "status": "offline", "reason": "the phone was last seen 5 minutes ago", "updated": 1.0})),
        cap(json!({"id": "mac.brightness", "device": "mac", "kind": "setting", "label": "Display brightness", "status": "not_built", "reason": "Heimdall cannot set it yet", "updated": 1.0})),
    ])
}

#[derive(Default)]
struct Exec(Mutex<Vec<String>>);
impl Executor for Exec {
    fn mac(&self, c: &Capability, a: &str) -> std::result::Result<String, String> { self.0.lock().unwrap().push(format!("mac {} {a}", c.id)); Ok(format!("{} set", c.label)) }
    fn phone(&self, c: &Capability, a: &str, r: &str) -> std::result::Result<String, (u16, String)> { self.0.lock().unwrap().push(format!("phone {} {a} {r}", c.id)); Ok("sent to the phone".into()) }
    fn notice(&self, t: &str) -> std::result::Result<(), String> { self.0.lock().unwrap().push(format!("notice {t}")); Ok(()) }
}
impl Exec { fn calls(&self) -> Vec<String> { self.0.lock().unwrap().clone() } }

fn on_phone(now: f64) -> Reach { Reach { phone_connected: true, phone_route: true, now } }
fn at_mac(now: f64) -> Reach { Reach { phone_connected: true, phone_route: false, now } }

fn press(id: &str, action: &str, rid: &str, origin: &str) -> ActRequest {
    ActRequest { id: id.into(), rev: 0, action: action.into(), value: Value::Null, label: None, request_id: rid.into(), origin: origin.into() }
}

fn setup() -> Value {
    json!({"op": "show", "id": "listening-setup", "title": "Listening setup", "source": {"compose": [
        {"id": "intro", "type": "text", "text": "Listening is off, so Heimdall hears nothing."},
        {"id": "listen", "type": "capability", "capability": "mac.listening"},
        {"id": "mic", "type": "capability", "capability": "mac.microphone"},
        {"id": "note", "type": "text", "text": "Which mic?"}
    ]}})
}

/// The purpose (Toby, 13 Dec 17:13–17:17): talking on the phone, the panel appears there by itself; he types on it;
/// a spoken follow-up changes the same panel, adds the phone's own microphone and puts it on the Mac too, keeping
/// what he typed and where he is; a tap runs once however often it is sent, and its result reaches both devices.
#[test]
fn a_spoken_follow_up_changes_the_same_panel_and_keeps_his_place_and_entries() {
    let dir = tempfile::tempdir().unwrap();
    let mut ps = Panels::new(Some(dir.path().to_path_buf()));
    let caps = caps();
    let exec = Exec::default();

    let first = ps.show(&setup(), on_phone(100.0), &caps).unwrap();
    assert_eq!(first.to, vec![Device::Phone], "auto follows the conversation to the phone");
    assert_eq!(first.panel.rev, 1);
    assert!(first.html.contains("Listening is off in Heimdall&#39;s menu"), "an off capability says why");
    assert!(first.html.contains("data-heimdall-action=\"cap:mac.listening:listening=on\""));
    assert!(first.html.contains("class=\"chosen\" data-heimdall-action=\"cap:mac.microphone:microphone=MacBook Pro Microphone\""), "the mic in use is marked");

    // Toby types on the phone: kept by the Mac, no other device has it yet.
    let (typed, line) = ps.input("listening-setup", &json!({"which": "the desk one"}), Device::Phone, 101.0, &caps).unwrap();
    let typed = typed.expect("a new revision");
    assert_eq!(typed.panel.rev, 2);
    assert!(typed.to.is_empty());
    assert_eq!(line, "The user set which = the desk one on the panel 'Listening setup' on the phone.");

    // "and use my phone's mic too, show it on the Mac": the same panel, a new block, now on both devices.
    let follow = ps.update(&json!({"op": "update", "id": "listening-setup", "target": "both",
        "patch": {"append": [{"id": "phone-mic", "type": "capability", "capability": "phone.microphone"}],
                  "blocks": [{"id": "note", "type": "text", "text": "The desk mic is not connected; your phone can listen instead."}]}}), at_mac(102.0), &caps).unwrap();
    assert_eq!(follow.panel.id, "listening-setup");
    assert_eq!(follow.panel.rev, 3);
    assert_eq!(follow.to, vec![Device::Mac, Device::Phone]);
    assert!(follow.keep_place, "a follow-up keeps each device's place");
    assert!(!follow.html.contains("\"anchor\""), "no anchor moves him");
    assert_eq!(follow.panel.state["which"], "the desk one", "what he typed is kept");
    assert!(follow.html.contains("\"which\":\"the desk one\""), "and baked into the page both devices load");
    assert!(follow.html.contains("cap:phone.microphone:live_mic=on"), "the phone's capability is offered");
    assert!(follow.html.contains("your phone can listen instead"));
    let ev = event(&follow.panel, &follow.html, follow.keep_place, 102.0);
    assert_eq!(ev["keep_place"], true);
    assert_eq!(ev["rev"], 3);

    // A tap on the phone, sent twice (a retry): one run, one result, the second answered from memory.
    let (r1, _) = ps.act(&press("listening-setup", "cap:mac.listening:listening=on", "req-1", "phone"), 103.0, &caps, &exec, at_mac(103.0));
    let (r2, _) = ps.act(&press("listening-setup", "cap:mac.listening:listening=on", "req-1", "phone"), 104.0, &caps, &exec, at_mac(104.0));
    assert!(r1.ok && !r1.repeated, "{r1:?}");
    assert!(r2.ok && r2.repeated);
    assert_eq!(r1.text, r2.text);
    for (id,origin) in [("another","phone"),("listening-setup","mac")] {
        let (conflict,change)=ps.act(&press(id,"cap:mac.listening:listening=on","req-1",origin),104.5,&caps,&exec,at_mac(104.5));
        assert_eq!(conflict.status,409);
        assert!(!conflict.ok && !conflict.repeated && change.is_none());
    }
    assert_eq!(exec.calls(), vec!["mac mac.listening listening=on"]);
    assert_eq!(r1.event()["origin"], "phone");

    // A pointer on the Mac picks the phone's microphone: sent to the phone with its request id.
    let (r3, _) = ps.act(&press("listening-setup", "cap:phone.microphone:live_mic=on", "req-2", "mac"), 105.0, &caps, &exec, at_mac(105.0));
    assert!(r3.ok);
    assert_eq!(exec.calls()[1], "phone phone.microphone live_mic=on req-2");
}

#[test]
fn only_what_the_panel_declares_runs() {
    let mut ps = Panels::new(None);
    let caps = caps();
    let exec = Exec::default();
    ps.show(&setup(), at_mac(1.0), &caps).unwrap();
    // phone.microphone exists but this panel does not show it.
    let (r, _) = ps.act(&press("listening-setup", "cap:phone.microphone:live_mic=on", "a", "mac"), 2.0, &caps, &exec, at_mac(2.0));
    assert_eq!((r.status, r.ok), (400, false));
    assert!(r.text.starts_with("REFUSED"));
    // An action the capability does not offer.
    let (r, _) = ps.act(&press("listening-setup", "cap:mac.listening:listening=off", "b", "mac"), 2.0, &caps, &exec, at_mac(2.0));
    assert_eq!(r.status, 400);
    // A device the panel is not open on.
    let (r, _) = ps.act(&press("listening-setup", "cap:mac.listening:listening=on", "c", "phone"), 2.0, &caps, &exec, at_mac(2.0));
    assert_eq!(r.status, 403);
    // No such panel; a bad origin; no request id.
    assert_eq!(ps.act(&press("nope", "x", "d", "mac"), 2.0, &caps, &exec, at_mac(2.0)).0.status, 404);
    assert_eq!(ps.act(&press("listening-setup", "x", "e", "watch"), 2.0, &caps, &exec, at_mac(2.0)).0.status, 400);
    assert_eq!(ps.act(&press("listening-setup", "x", " ", "mac"), 2.0, &caps, &exec, at_mac(2.0)).0.status, 400);
    assert!(exec.calls().is_empty());
    // A refused request is not remembered: the same id sent right runs.
    let (r, _) = ps.act(&press("listening-setup", "cap:mac.listening:listening=on", "c", "mac"), 3.0, &caps, &exec, at_mac(3.0));
    assert!(r.ok && !r.repeated);
}

#[test]
fn an_offline_or_unbuilt_capability_says_so_and_runs_nothing() {
    let mut ps = Panels::new(None);
    let caps = caps();
    let exec = Exec::default();
    ps.show(&json!({"id": "p", "title": "Senses", "actions": [], "source": {"compose": [
        {"id": "cam", "type": "capability", "capability": "phone.camera"},
        {"id": "bright", "type": "capability", "capability": "mac.brightness"},
        {"id": "gone", "type": "capability", "capability": "phone.lidar"}
    ]}}), at_mac(1.0), &caps).unwrap();
    let html = &ps.event_of("p", &caps, 1.0).unwrap()["html"].as_str().unwrap().to_string();
    assert!(html.contains(">offline<") && html.contains("last seen 5 minutes ago"));
    assert!(html.contains(">not built yet<") && html.contains("cannot set it yet"));
    assert!(html.contains("not reported"), "a capability nobody reported is drawn as such, not invented");
    // Offline entries carry no actions, so nothing is offered or run.
    let (r, _) = ps.act(&press("p", "cap:phone.camera:photo", "x", "mac"), 2.0, &caps, &exec, at_mac(2.0));
    assert!(!r.ok);
    assert!(exec.calls().is_empty());
}

#[test]
fn an_action_that_asks_first_waits_for_a_yes_on_the_panel_and_runs_once() {
    let mut ps = Panels::new(None);
    let caps = caps();
    let exec = Exec::default();
    ps.show(&json!({"id": "send", "title": "Draft reply", "target": "both", "source": {"compose": [
        {"id": "t", "type": "text", "text": "Reply to Anna"},
        {"id": "go", "type": "action", "action": {"id": "send-reply", "label": "Send", "safety": "confirm"}}
    ]}}), at_mac(10.0), &caps).unwrap();
    let (r, change) = ps.act(&press("send", "send-reply", "s1", "phone"), 11.0, &caps, &exec, at_mac(11.0));
    assert_eq!(r.status, 409);
    assert!(r.text.starts_with("CONFIRM_NEEDED"));
    let change = change.expect("the panel shows the question");
    assert_eq!(change.to, vec![Device::Mac, Device::Phone], "either device may answer");
    let token = change.panel.confirm.clone().unwrap().token;
    assert!(change.html.contains(&format!("\"token\":\"{token}\"")));
    assert!(exec.calls().is_empty(), "nothing ran yet");
    // The same press again is the same answer, not a second question.
    let (again, c2) = ps.act(&press("send", "send-reply", "s1", "phone"), 12.0, &caps, &exec, at_mac(12.0));
    assert!(again.repeated && c2.is_none());
    // The yes, from the Mac, twice.
    let (yes, _) = ps.act(&press("send", &format!("confirm:{token}"), "s2", "mac"), 13.0, &caps, &exec, at_mac(13.0));
    let (yes2, _) = ps.act(&press("send", &format!("confirm:{token}"), "s2", "mac"), 13.5, &caps, &exec, at_mac(13.5));
    assert!(yes.ok && yes2.repeated);
    let calls = exec.calls();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].starts_with("notice The user chose 'Send' on the panel 'Draft reply' on the phone"), "{calls:?}");
    assert!(ps.panels["send"].confirm.is_none());
    // A spent token is stale.
    let (stale, _) = ps.act(&press("send", &format!("confirm:{token}"), "s3", "mac"), 14.0, &caps, &exec, at_mac(14.0));
    assert_eq!(stale.status, 409);
}

#[test]
fn a_confirmation_runs_out_and_a_no_runs_nothing() {
    let mut ps = Panels::new(None);
    let caps = caps();
    let exec = Exec::default();
    ps.show(&json!({"id": "x", "title": "X", "actions": [{"id": "wipe", "label": "Clear the list", "safety": "confirm"}], "source": {"compose": [{"id": "t", "type": "text", "text": "x"}]}}), at_mac(0.0), &caps).unwrap();
    let (_, c) = ps.act(&press("x", "wipe", "1", "mac"), 1.0, &caps, &exec, at_mac(1.0));
    let token = c.unwrap().panel.confirm.unwrap().token;
    let (late, _) = ps.act(&press("x", &format!("confirm:{token}"), "2", "mac"), 1.0 + CONFIRM_SECONDS + 1.0, &caps, &exec, at_mac(200.0));
    assert!(late.text.starts_with("STALE"));
    let (_, c) = ps.act(&press("x", "wipe", "3", "mac"), 300.0, &caps, &exec, at_mac(300.0));
    let token = c.unwrap().panel.confirm.unwrap().token;
    let (no, _) = ps.act(&press("x", &format!("cancel:{token}"), "4", "mac"), 301.0, &caps, &exec, at_mac(301.0));
    assert!(no.ok && no.text.contains("not done"));
    assert!(exec.calls().is_empty());
}

#[test]
fn a_request_id_is_forgotten_after_ten_minutes() {
    let mut ps = Panels::new(None);
    let caps = caps();
    let exec = Exec::default();
    ps.show(&setup(), at_mac(0.0), &caps).unwrap();
    let a = press("listening-setup", "cap:mac.listening:listening=on", "same", "mac");
    ps.act(&a, 1.0, &caps, &exec, at_mac(1.0));
    ps.act(&a, 1.0 + DEDUP_SECONDS - 1.0, &caps, &exec, at_mac(1.0));
    assert_eq!(exec.calls().len(), 1);
    ps.act(&a, 2.0 + DEDUP_SECONDS, &caps, &exec, at_mac(1.0));
    assert_eq!(exec.calls().len(), 2);
}

#[test]
fn a_scroll_moves_once_and_the_next_update_keeps_the_place() {
    let mut ps = Panels::new(None);
    let caps = caps();
    ps.show(&setup(), at_mac(0.0), &caps).unwrap();
    let s = ps.scroll(&json!({"id": "listening-setup", "anchor": "#mic"}), at_mac(1.0), &caps).unwrap();
    assert!(!s.keep_place);
    assert!(s.html.contains("\"anchor\":\"#mic\""));
    let u = ps.update(&json!({"id": "listening-setup", "title": "Microphones"}), at_mac(2.0), &caps).unwrap();
    assert!(u.keep_place && u.panel.anchor.is_none());
    assert!(!u.html.contains("\"anchor\""));
    for bad in ["mic", "#", "fraction:2", "text:"] {
        assert!(ps.scroll(&json!({"id": "listening-setup", "anchor": bad}), at_mac(3.0), &caps).is_err(), "{bad}");
    }
    assert!(ps.scroll(&json!({"id": "listening-setup", "anchor": "text:Which mic"}), at_mac(3.0), &caps).is_ok());
}

#[test]
fn the_phone_not_connected_is_said_and_the_mac_shows_it() {
    let mut ps = Panels::new(None);
    let caps = caps();
    let off = Reach { phone_connected: false, phone_route: true, now: 0.0 };
    let c = ps.show(&json!({"id": "a", "title": "A", "target": "phone", "source": {"compose": [{"id": "t", "type": "text", "text": "x"}]}}), off, &caps).unwrap();
    assert_eq!(c.to, vec![Device::Mac]);
    assert!(c.said.contains("the phone is not connected"), "{}", c.said);
    let c = ps.show(&json!({"id": "b", "title": "B", "source": {"compose": [{"id": "t", "type": "text", "text": "x"}]}}), off, &caps).unwrap();
    assert_eq!(c.to, vec![Device::Mac], "auto with no phone is the Mac");
    assert!(ps.show(&json!({"id": "b", "title": "B", "target": "tv", "source": {"compose": [{"id": "t", "type": "text", "text": "x"}]}}), off, &caps).is_err());
}

#[test]
fn bad_blocks_are_refused_with_the_reason() {
    let mut ps = Panels::new(None);
    let caps = caps();
    let r = at_mac(0.0);
    let bad = [
        json!({"id": "a", "title": "A", "source": {"compose": []}}),
        json!({"id": "a", "title": "A", "source": {"compose": [{"id": "x", "type": "chart", "text": "x"}]}}),
        json!({"id": "a", "title": "A", "source": {"compose": [{"id": "x", "type": "capability", "capability": "tv.remote"}]}}),
        json!({"id": "a", "title": "A", "source": {"compose": [{"id": "x", "type": "text", "text": "a"}, {"id": "x", "type": "text", "text": "b"}]}}),
        json!({"id": "a", "title": "A", "source": {"compose": [{"id": "x", "type": "action", "action": {"id": "cap:mac.listening:listening=on", "label": "sneak"}}]}}),
        json!({"id": "a", "title": "A", "source": {"compose": [{"id": "x", "type": "report", "path": "relative.html"}]}}),
        json!({"id": "a", "source": {"compose": [{"id": "x", "type": "text", "text": "a"}]}}),
        json!({"id": "a", "title": "A", "source": {"path": "/no/such/file.html"}}),
    ];
    for b in bad { assert!(ps.show(&b, r, &caps).is_err(), "{b}") }
    assert!(ps.panels.is_empty());
}

#[test]
fn panels_survive_a_restart_and_never_touch_the_report_they_show() {
    let dir = tempfile::tempdir().unwrap();
    let reports = tempfile::tempdir().unwrap();
    let page = reports.path().join("bench.html");
    let original = "<!doctype html><html><head><title>Bench</title></head><body><h2 id=\"speed\">Speed</h2><img src=\"dot.png\"></body></html>";
    // A 1x1 PNG beside it, inlined into the panel's copy.
    let png = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==").unwrap();
    // Public report_page reads only the selected HTML. Never grant access to neighbouring files.
    let data = format!("data:image/png;base64,{}", base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &png));
    let original = if cfg!(feature = "public") { original.replace("dot.png", &data) } else { original.to_owned() };
    std::fs::write(&page, &original).unwrap();
    std::fs::write(reports.path().join("dot.png"), png).unwrap();
    let caps = caps();
    {
        let mut ps = Panels::new(Some(dir.path().to_path_buf()));
        ps.report_roots=vec![reports.path().to_path_buf()];
        let c = ps.show(&json!({"source": {"path": page.to_string_lossy()}, "anchor": "#speed"}), on_phone(1.0), &caps).unwrap();
        assert_eq!(c.panel.id, "bench");
        assert!(c.html.contains("window.__HEIMDALL_PANEL="), "the runtime is in the report's copy");
        assert!(c.html.contains(&data), "assets are inlined, so the copy stands alone");
        ps.input("bench", &json!({"picked": "v8"}), Device::Phone, 2.0, &caps).unwrap();
        ps.show(&json!({"source": {"path": page.to_string_lossy()}}), on_phone(3.0), &caps).unwrap();
    }
    assert_eq!(std::fs::read_to_string(&page).unwrap(), original, "the report itself is never written");
    let mut ps = Panels::new(Some(dir.path().to_path_buf()));
    ps.report_roots=vec![reports.path().to_path_buf()];
    let p = &ps.panels["bench"];
    assert_eq!((p.rev, p.state["picked"].as_str()), (3, Some("v8")));
    assert!(p.devices.contains(&Device::Phone));
    assert_eq!(ps.sync(Device::Phone), json!({"ids": [{"id": "bench", "rev": 3}]}));
    for r in 1..=3 { assert!(dir.path().join(format!("bench/rev-{r}.html")).is_file(), "revision {r} is kept") }
    assert!(ps.page_path("bench").unwrap().is_file());
}

#[test]
fn a_report_block_opens_on_the_device_it_was_pressed_on() {
    let reports = tempfile::tempdir().unwrap();
    let page = reports.path().join("weekly.html");
    std::fs::write(&page, "<html><head></head><body>w</body></html>").unwrap();
    let mut ps = Panels::new(None);
    ps.report_roots=vec![reports.path().to_path_buf()];
    let caps = caps();
    let exec = Exec::default();
    ps.show(&json!({"id": "home", "title": "Today", "target": "both", "source": {"compose": [
        {"id": "weekly", "type": "report", "text": "Weekly run", "path": page.to_string_lossy()}
    ]}}), at_mac(0.0), &caps).unwrap();
    let (r, c) = ps.act(&press("home", "open:weekly", "o1", "phone"), 1.0, &caps, &exec, at_mac(1.0));
    assert!(r.ok, "{r:?}");
    let c = c.unwrap();
    assert_eq!(c.panel.id, "home-weekly");
    assert_eq!(c.to, vec![Device::Phone]);
    assert!(exec.calls().is_empty());
}

#[test]
fn the_state_cannot_close_the_script_or_grow_without_bound() {
    let mut ps = Panels::new(None);
    let caps = caps();
    ps.show(&json!({"id": "a", "title": "A", "target": "mac", "source": {"compose": [{"id": "t", "type": "text", "text": "<b>x</b>"}]}}), at_mac(0.0), &caps).unwrap();
    let (c, _) = ps.input("a", &json!({"note": "</script><script>alert(1)</script>"}), Device::Mac, 1.0, &caps).unwrap();
    let c = c.unwrap();
    assert!(!c.html.contains("</script><script>alert"));
    assert!(c.html.contains("&lt;b&gt;x&lt;/b&gt;"), "block text is escaped");
    assert!(ps.input("a", &json!({"__confirm": 1}), Device::Mac, 1.0, &caps).is_err());
    assert!(ps.input("a", &json!({"x": "y"}), Device::Phone, 1.0, &caps).is_err(), "not open on the phone");
    let big = "x".repeat(MAX_STATE_BYTES);
    assert!(ps.input("a", &json!({"big": big}), Device::Mac, 1.0, &caps).is_err());
}

#[test]
fn an_update_patches_blocks_inside_groups_and_reports_what_changed() {
    let mut ps = Panels::new(None);
    let caps = caps();
    ps.show(&json!({"id": "g", "title": "G", "source": {"compose": [{"id": "sense", "type": "group", "text": "Hearing", "children": [{"id": "mic", "type": "capability", "capability": "mac.microphone"}]}]}}), at_mac(0.0), &caps).unwrap();
    let c = ps.update(&json!({"id": "g", "patch": {"append": [{"id": "phone-mic", "type": "capability", "capability": "phone.microphone"}], "under": "sense", "remove": ["mic"]}}), at_mac(1.0), &caps).unwrap();
    assert!(c.said.contains("added phone-mic") && c.said.contains("removed mic"), "{}", c.said);
    let Source::Compose(b) = &c.panel.source else { panic!() };
    assert_eq!(b[0].children.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), vec!["phone-mic"]);
    assert!(ps.update(&json!({"id": "g"}), at_mac(2.0), &caps).is_err(), "an update that changes nothing is refused");
    assert!(ps.update(&json!({"id": "g", "patch": {"blocks": [{"id": "nope", "type": "text", "text": "x"}]}}), at_mac(2.0), &caps).is_err());
}

#[test]
fn the_runtime_speaks_only_through_the_bridge() {
    assert!(RUNTIME.contains("var T = window.heimdall, SEND = T && typeof T.send === \"function\" ? T.send : null;"), "the bridge is captured once, as a function");
    assert!(RUNTIME.contains("if (SEND) SEND.call(T, a, v, l);"), "sends go through the captured bridge");
    assert_eq!(RUNTIME.matches(".call(").count(), 1, "the captured bridge is the only thing invoked by call");
    for banned in ["fetch(", "XMLHttpRequest", "WebSocket", "location.href", "window.open"] {
        assert!(!RUNTIME.contains(banned), "{banned}");
    }
}

#[test]
fn phone_reconnect_only_returns_inline_panels_open_on_the_phone() {
    let mut p = Panels::new(None);
    let mut args = setup();
    p.show(&args, at_mac(1.), &caps()).unwrap();
    assert!(p.phone_event("listening-setup", &caps(), 2.).unwrap_err().to_string().starts_with("FORBIDDEN"));
    args["target"] = json!("phone");
    p.show(&args, on_phone(3.), &caps()).unwrap();
    assert_eq!(p.phone_event("listening-setup", &caps(), 4.).unwrap()["presentation"], "inline");
    p.close("listening-setup").unwrap();
    assert!(p.phone_event("listening-setup", &caps(), 5.).is_err());
}

#[test]
fn an_imported_page_cannot_become_a_privileged_panel_through_a_link() {
    let dir = tempfile::tempdir().unwrap();
    let reports=dir.path().join("Reports");
    std::fs::create_dir(&reports).unwrap();
    let page=dir.path().join("import.html");
    std::fs::write(&page,"<script>throw 1</script>").unwrap();
    let link=reports.join("link.html");
    std::os::unix::fs::symlink(&page,&link).unwrap();
    let mut ps=Panels::new(None);
    ps.report_roots=vec![reports];
    for path in [page,link] {
        assert!(ps.show(&json!({"source":{"path":path}}),on_phone(1.),&caps()).is_err());
    }
    assert!(ps.panels.is_empty());
}

#[test]
fn qr_confirmation_requires_current_action_and_persisted_consumption() {
    let dir = tempfile::tempdir().unwrap();
    let mut ps = Panels::new(Some(dir.path().join("store")));
    let caps = caps();
    let exec = Exec::default();
    let initial = json!({"id":"trip","title":"Weekend","target":"phone","source":{"compose":[
        {"id":"title","type":"text","text":"Weekend"},
        {"id":"remove","type":"action","action":{"id":"clear","label":"Clear","safety":"confirm"}}
    ]}});
    for (n, replace) in [(1, true), (2, false)] {
        ps.show(&initial, on_phone(1.), &caps).unwrap();
        let mut tap = press("trip", "clear", &format!("tap{n}"), "phone");
        tap.label = Some("Save".into());
        let pending = ps.act(&tap, 2., &caps, &exec, on_phone(2.)).1.unwrap().panel.confirm.unwrap();
        assert_eq!(pending.label, "Clear");
        if replace {
            ps.update(&json!({"id":"trip","patch":{"remove":["remove"]}}), on_phone(3.), &caps).unwrap();
        } else {
            let blocked = dir.path().join("file");
            std::fs::write(&blocked, b"fixture").unwrap();
            ps.dir = Some(blocked);
        }
        // Simulated approval after the action disappeared or its write failed.
        let confirm = press("trip", &format!("confirm:{}", pending.token), &format!("yes{n}"), "phone");
        let answer = ps.act(&confirm, 4., &caps, &exec, on_phone(4.)).0;
        assert_eq!(answer.status, if replace { 409 } else { 500 });
        assert!(exec.calls().is_empty());
    }
}

#[test]
fn restarted_panel_does_not_repeat_saves_or_uncertain_actions() {
    use sha2::Digest;
    let dir = tempfile::tempdir().unwrap();
    let open = || Panels::new(Some(dir.path().to_owned()));
    let mut p=open();
    let c=caps(); let e=Exec::default();
    p.show(&json!({"id":"trip","title":"Trip","target":"phone","source":{"compose":[
        {"id":"keep","type":"action","action":{"id":"save","label":"Save","safety":"safe"}}]}}),on_phone(1.),&c).unwrap();
    let mut a=press("trip","save","one","phone");
    assert!(p.act(&a,2.,&c,&e,on_phone(2.)).0.ok);
    drop(p);
    let result=open().act(&a,3.,&c,&e,on_phone(3.)).0;
    assert!(result.ok && result.repeated);
    a.value=json!("other");
    assert_eq!(open().act(&a,4.,&c,&e,on_phone(4.)).0.status,409);
    a.request_id="pending".into();
    let hash=sha2::Sha256::digest(serde_json::to_vec(&a).unwrap()).into();
    drop(Receipt::reserve(dir.path(),&a,hash,5.).unwrap());
    assert_eq!(open().act(&a,6.,&c,&e,on_phone(6.)).0.status,409);
    assert_eq!(e.calls().len(),1);
}

#[test]
fn qr_confirmation_requires_retryable_offline_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let a = press("trip","save","retry","phone");
    let book = |now| Receipt::reserve(dir.path(),&a,[4;32],now).unwrap();
    let (first,old) = book(1.);
    assert!(old.is_none());
    first.finish(503).unwrap();
    let (retry,old) = book(2.);
    assert!(old.is_none());
    retry.finish(200).unwrap();
    assert_eq!(book(3.).1,Some((true,200)));
}

#[test]
fn qr_confirmation_requires_retry_after_disconnect_without_repeating_effect() {
    struct Offline;
    impl Executor for Offline {
        fn mac(&self, _: &Capability, _: &str) -> std::result::Result<String,String> { unreachable!() }
        fn phone(&self, _: &Capability, _: &str, _: &str) -> std::result::Result<String,(u16,String)> { Err((503,"offline".into())) }
        fn notice(&self, _: &str) -> std::result::Result<(),String> { unreachable!() }
    }
    let dir = tempfile::tempdir().unwrap();
    let open = || Panels::new(Some(dir.path().to_owned()));
    let mut ps = open();
    let mut c = caps();
    c.0[2].actions[0].safety = Safety::Confirm;
    ps.show(&json!({"id":"p","title":"Fixture","target":"phone","source":{"compose":[
        {"id":"mic","type":"capability","capability":"phone.microphone"}]}}),on_phone(1.),&c).unwrap();
    let tap = press("p","cap:phone.microphone:live_mic=on","tap","phone");
    let pending = ps.act(&tap,2.,&c,&Offline,on_phone(2.)).1.unwrap().panel.confirm.unwrap();
    // Simulated approval. No phone or microphone is accessed.
    let yes = press("p",&format!("confirm:{}",pending.token),"yes","phone");
    assert_eq!(ps.act(&yes,3.,&c,&Offline,on_phone(3.)).0.status,503);
    drop(ps);
    let e = Exec::default();
    assert!(open().act(&yes,4.,&c,&e,on_phone(4.)).0.ok);
    assert!(open().act(&yes,5.,&c,&e,on_phone(5.)).0.repeated);
    assert_eq!(e.calls().len(),1);
}

fn report_dir() -> (tempfile::TempDir, std::path::PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let reports = d.path().join("Reports");
    std::fs::create_dir(&reports).unwrap();
    (d, reports)
}

fn trip_report(reports: &Path, sunday: &str) -> std::path::PathBuf {
    let page = reports.join("trip.html");
    std::fs::write(&page, format!("<!doctype html><html><head><title>Trip</title></head><body><p id=\"sun\">{sunday}</p>\
        <input type=\"checkbox\" data-heimdall-input=\"museum\"><button data-heimdall-action=\"save\">Save</button>\
        <script>window.heimdall.send('panel.act',{{panel:'trip',action:'confirm:x'}})</script></body></html>")).unwrap();
    page
}

fn trip_args(page: &Path, target: &str) -> Value {
    json!({"id": "trip", "title": "Weekend", "target": target, "source": {"path": page.to_string_lossy()},
        "actions": [{"id": "save", "label": "Save", "safety": "safe"}, {"id": "clear", "label": "Clear", "safety": "confirm"}]})
}

/// panels/1: each revision is one saved page, the same bytes on the Mac and the phone, before and after a restart;
/// the report file is bundled once and read again only when the agent shows or updates it.
#[test]
fn a_report_panel_serves_one_saved_page_per_revision_and_reads_the_file_only_on_show_or_update() {
    let dir = tempfile::tempdir().unwrap();
    let (_d, reports) = report_dir();
    let page = trip_report(&reports, "Riverside walk");
    let caps = caps();
    let exec = Exec::default();
    let mut ps = Panels::new(Some(dir.path().to_path_buf()));
    ps.report_roots = vec![reports.clone()];
    let shown = ps.show(&trip_args(&page, "both"), on_phone(1.), &caps).unwrap();
    assert!(shown.html.contains("Riverside walk"));
    let mac = || std::fs::read_to_string(dir.path().join("trip/trip.html")).unwrap();
    assert_eq!(mac(), shown.html, "the Mac's page is the phone's event html");

    // The file changes under the panel: an entry, a confirmation and a restart all keep the bundled copy.
    std::fs::write(&page, "<html><body>changed behind the panel</body></html>").unwrap();
    let (entry, _) = ps.input("trip", &json!({"museum": true}), Device::Phone, 2., &caps).unwrap();
    let entry = entry.unwrap();
    assert!(entry.html.contains("Riverside walk") && !entry.html.contains("changed behind"));
    let (r, asked) = ps.act(&press("trip", "clear", "c1", "mac"), 3., &caps, &exec, at_mac(3.));
    assert!(r.text.starts_with("CONFIRM_NEEDED"), "{r:?}");
    assert!(asked.unwrap().html.contains("Riverside walk"));
    let ev = ps.event_of("trip", &caps, 4.).unwrap();
    assert_eq!(ev["rev"], 3);
    assert_eq!(ev["html"].as_str().unwrap(), mac(), "a missed revision is fetched as saved, never drawn again");
    assert_eq!(ev["html"].as_str().unwrap(), std::fs::read_to_string(dir.path().join("trip/rev-3.html")).unwrap());
    drop(ps);

    let mut again = Panels::new(Some(dir.path().to_path_buf()));
    again.report_roots = vec![reports.clone()];
    let after = again.event_of("trip", &caps, 5.).unwrap();
    assert_eq!(after["html"], ev["html"], "a restart serves the same bytes for the same revision");
    assert_eq!(after["content_rev"], 3);
    // An action's own revision (the confirmation cleared) is drawn from the copy too.
    let token = again.panels["trip"].confirm.clone().unwrap().token;
    let (no, cleared) = again.act(&press("trip", &format!("cancel:{token}"), "c2", "mac"), 6., &caps, &exec, at_mac(6.));
    assert!(no.ok);
    assert!(cleared.unwrap().html.contains("Riverside walk"));

    // Only the agent's show (or update) takes the file as it is now.
    std::fs::write(&page, "<!doctype html><html><head></head><body><p>Museum morning</p></body></html>").unwrap();
    let fresh = again.show(&trip_args(&page, "both"), on_phone(7.), &caps).unwrap();
    assert!(fresh.html.contains("Museum morning"));
    let names: Vec<String> = std::fs::read_dir(dir.path().join("trip")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with("source-")).collect();
    assert_eq!(names, vec![format!("source-{}.html", fresh.panel.rev)], "one bundled copy, the one the record names");
    assert!(exec.calls().is_empty());
}

#[test]
fn a_restart_keeps_only_intact_panels_and_puts_the_macs_page_back_to_its_revision() {
    let dir = tempfile::tempdir().unwrap();
    let caps = caps();
    {
        let mut ps = Panels::new(Some(dir.path().to_path_buf()));
        ps.show(&json!({"id": "a", "title": "A", "target": "mac", "source": {"compose": [{"id": "t", "type": "text", "text": "x"}]}}), at_mac(1.), &caps).unwrap();
        ps.show(&json!({"id": "b", "title": "B", "target": "mac", "source": {"compose": [{"id": "t", "type": "text", "text": "y"}]}}), at_mac(1.), &caps).unwrap();
    }
    // A half-written newer page for the Mac, a revision's page lost, a record naming another panel.
    std::fs::write(dir.path().join("a/a.html"), "<p>not this revision</p>").unwrap();
    std::fs::remove_file(dir.path().join("b/rev-1.html")).unwrap();
    std::fs::create_dir(dir.path().join("c")).unwrap();
    let mut forged: Value = serde_json::from_slice(&std::fs::read(dir.path().join("a/panel.json")).unwrap()).unwrap();
    forged["id"] = json!("../a");
    std::fs::write(dir.path().join("c/panel.json"), forged.to_string()).unwrap();
    std::fs::write(dir.path().join("c/rev-1.html"), "x").unwrap();
    let ps = Panels::new(Some(dir.path().to_path_buf()));
    assert_eq!(ps.panels.keys().collect::<Vec<_>>(), vec!["a"]);
    assert_eq!(std::fs::read(dir.path().join("a/a.html")).unwrap(), std::fs::read(dir.path().join("a/rev-1.html")).unwrap());
    assert!(ps.page_path("../a").is_none() && ps.page_path("a/../b").is_none(), "only a panel id names a page");
}

/// Toby asks for both while the phone is away: the Mac shows it now, and the phone gets it when it comes back.
#[test]
fn target_both_while_the_phone_is_away_reaches_the_phone_when_it_reconnects() {
    let mut ps = Panels::new(None);
    let caps = caps();
    let away = Reach { phone_connected: false, phone_route: false, now: 1. };
    let c = ps.show(&json!({"id": "trip", "title": "Weekend", "target": "both", "source": {"compose": [{"id": "t", "type": "text", "text": "x"}]}}), away, &caps).unwrap();
    assert_eq!(c.to, vec![Device::Mac]);
    assert!(c.said.contains("the phone gets it when it reconnects"), "{}", c.said);
    assert_eq!(ps.sync(Device::Phone), json!({"ids": [{"id": "trip", "rev": 1}]}), "listed for the phone's next stream");
    let ev = ps.phone_event("trip", &caps, 2.).unwrap();
    assert_eq!(ev["html"].as_str().unwrap(), c.html);
    // A later update while it is still away keeps it for the phone too.
    let u = ps.update(&json!({"id": "trip", "title": "Weekend away"}), away, &caps).unwrap();
    assert_eq!(u.to, vec![Device::Mac]);
    assert!(u.panel.devices.contains(&Device::Phone));
    assert!(ps.input("trip", &json!({"museum": true}), Device::Phone, 3., &caps).is_ok(), "the phone may use it once back");
}

/// Entries carry the page's revision: a page that missed someone else's change cannot overwrite it; a retry of what
/// is already set succeeds and makes nothing new; the device that typed keeps working from its page, Save included.
#[test]
fn stale_entries_are_refused_identical_retries_are_free_and_the_editor_keeps_working() {
    let mut ps = Panels::new(None);
    let caps = caps();
    let exec = Exec::default();
    ps.show(&json!({"id": "trip", "title": "Weekend", "target": "both", "actions": [{"id": "save", "label": "Save", "safety": "safe"}],
        "source": {"compose": [{"id": "t", "type": "text", "text": "x"}]}}), at_mac(1.), &caps).unwrap();
    let phone = |ps: &mut Panels, change: Value, rev: u64| ps.input_at("trip", &change, Device::Phone, Some(rev), 2., &caps);
    let first = phone(&mut ps, json!({"museum": true}), 1).unwrap();
    assert_eq!((first.rev, first.content_rev, first.change.as_ref().unwrap().to.clone()), (2, 1, vec![Device::Mac]));
    // The phone's page is still rev 1: its own entries do not make it stale.
    let second = phone(&mut ps, json!({"lunch": "13:30"}), 1).unwrap();
    assert_eq!(second.rev, 3);
    let (saved, _) = ps.act(&ActRequest { rev: 1, ..press("trip", "save", "s1", "phone") }, 3., &caps, &exec, at_mac(3.));
    assert!(saved.ok, "Save after a tick, from the same page: {saved:?}");

    // The Mac's page is rev 1 and missed both: a differing entry is refused, the same value is a free retry.
    let stale = ps.input_at("trip", &json!({"museum": false}), Device::Mac, Some(1), 4., &caps).unwrap_err();
    assert!(stale.to_string().starts_with("STALE"), "{stale}");
    let same = ps.input_at("trip", &json!({"museum": true}), Device::Mac, Some(1), 4., &caps).unwrap();
    assert!(same.change.is_none() && same.notice.is_none() && same.rev == 3);
    let (pressed, _) = ps.act(&ActRequest { rev: 1, ..press("trip", "save", "s2", "mac") }, 4., &caps, &exec, at_mac(4.));
    assert_eq!(pressed.status, 409, "a stale page presses nothing: {pressed:?}");
    let (future, _) = ps.act(&ActRequest { rev: 9, ..press("trip", "save", "s3", "mac") }, 4., &caps, &exec, at_mac(4.));
    assert_eq!(future.status, 409);
    // At the revision it was sent (3) the Mac edits and acts.
    assert!(ps.input_at("trip", &json!({"museum": false}), Device::Mac, Some(3), 5., &caps).unwrap().change.is_some());
    // An identical retry from the phone's old page: no revision, no line.
    let retry = phone(&mut ps, json!({"lunch": "13:30"}), 1).unwrap();
    assert!(retry.change.is_none() && retry.notice.is_none() && retry.rev == 4);
    // The phone missed the Mac's entry now: its differing entry is stale; an older client (no rev) is taken.
    assert!(phone(&mut ps, json!({"museum": true}), 3).is_err());
    assert!(ps.input_at("trip", &json!({"museum": true}), Device::Phone, None, 6., &caps).unwrap().change.is_some());
    // The agent's update makes every older page stale.
    ps.update(&json!({"id": "trip", "title": "Weekend!"}), at_mac(7.), &caps).unwrap();
    let rev = ps.panels["trip"].rev;
    assert!(phone(&mut ps, json!({"x": 1}), rev - 1).is_err());
    assert!(phone(&mut ps, json!({"x": 1}), rev).is_ok());
    // The Mac was sent that entry (rev + 1); a scroll after it moves the place and makes no page stale.
    ps.scroll(&json!({"id": "trip", "anchor": "#t"}), at_mac(8.), &caps).unwrap();
    assert!(ps.input_at("trip", &json!({"y": 2}), Device::Mac, Some(rev), 9., &caps).is_err(), "it missed the phone's entry");
    assert!(ps.input_at("trip", &json!({"y": 2}), Device::Mac, Some(rev + 1), 9., &caps).is_ok());
    let calls = exec.calls();
    assert_eq!(calls.len(), 1, "one Save ran: {calls:?}");
}

#[test]
fn a_line_the_agent_missed_goes_with_the_retry_once() {
    let mut ps = Panels::new(None);
    let caps = caps();
    ps.show(&json!({"id": "a", "title": "A", "target": "mac", "source": {"compose": [{"id": "t", "type": "text", "text": "x"}]}}), at_mac(1.), &caps).unwrap();
    let first = ps.input_at("a", &json!({"museum": true}), Device::Mac, Some(1), 2., &caps).unwrap();
    let line = first.notice.unwrap();
    ps.owe("a", line.clone()); // the agent's notice failed
    let retry = ps.input_at("a", &json!({"museum": true}), Device::Mac, Some(1), 3., &caps).unwrap();
    assert_eq!((retry.change.is_none(), retry.notice.as_deref(), retry.rev), (true, Some(line.as_str()), 2), "no new revision, the line once more");
    let again = ps.input_at("a", &json!({"museum": true}), Device::Mac, Some(1), 4., &caps).unwrap();
    assert!(again.notice.is_none());
    ps.owe("a", "missed.".into());
    let next = ps.input_at("a", &json!({"lunch": 1}), Device::Mac, Some(1), 5., &caps).unwrap();
    assert!(next.notice.unwrap().starts_with("missed. The user set lunch = 1"));
}

/// A report's own scripts never run in a panel: the host's policy comes first and lets only its two nonce'd scripts
/// run, the token is never in the page's markup, and the runtime posts only for trusted input.
#[test]
fn report_scripts_cannot_post_or_answer_a_confirmation() {
    let (_d, reports) = report_dir();
    let page = trip_report(&reports, "Riverside walk");
    let caps = caps();
    let exec = Exec::default();
    let mut ps = Panels::new(None);
    ps.report_roots = vec![reports];
    let c = ps.show(&trip_args(&page, "both"), on_phone(1.), &caps).unwrap();
    assert!(trusted_page(&c.html));
    let policy = c.html.find("Content-Security-Policy").unwrap();
    assert!(c.html.starts_with("<!doctype html><meta charset=\"utf-8\"><meta http-equiv=\"Content-Security-Policy\""), "first, after the doctype");
    assert!(policy < c.html.find("window.heimdall.send('panel.act'").unwrap());
    assert!(c.html.contains("script-src 'nonce-") && !c.html.contains("https:") && c.html.contains("img-src data: blob:;"));
    assert_eq!(c.html.matches("<script nonce=").count(), 2, "only the host's scripts carry the nonce");
    let (_, asked) = ps.act(&press("trip", "clear", "c1", "phone"), 2., &caps, &exec, on_phone(2.));
    let asked = asked.unwrap();
    let token = asked.panel.confirm.clone().unwrap().token;
    assert!(!asked.html.contains(&format!("confirm:{token}")), "no button or attribute carries the token");
    assert!(trusted_page(&asked.html));
    for guard in ["if (!e.isTrusted", "!t || !e.isTrusted", "C.confirm = {label: C.confirm.label}", "if (SEND) d.appendChild"] {
        assert!(RUNTIME.contains(guard), "{guard}");
    }
    assert!(!RUNTIME.contains("act: function") && !RUNTIME.contains("input: function"), "page scripts get no way to post");
    // Fail closed: a page without the host's policy first is not trusted with a question.
    for bad in ["<html><script>x()</script>", "<!doctype html><script>1</script><meta http-equiv=\"Content-Security-Policy\" content=\"\">"] {
        assert!(!trusted_page(bad));
    }
    let forged = c.html.replacen("script-src 'nonce-", "script-src 'unsafe-inline' 'nonce-", 1);
    assert!(!trusted_page(&forged));
}

/// A phone press on a panel that is only on the Mac runs nothing and is refused.
#[test]
fn the_phone_cannot_reach_a_mac_only_panel() {
    let mut ps = Panels::new(None);
    let caps = caps();
    let exec = Exec::default();
    ps.show(&json!({"id": "m", "title": "M", "target": "mac", "actions": [{"id": "save", "label": "Save", "safety": "safe"}],
        "source": {"compose": [{"id": "t", "type": "text", "text": "x"}]}}), at_mac(1.), &caps).unwrap();
    assert_eq!(ps.act(&press("m", "save", "p1", "phone"), 2., &caps, &exec, on_phone(2.)).0.status, 403);
    assert!(ps.input_at("m", &json!({"a": 1}), Device::Phone, Some(1), 2., &caps).unwrap_err().to_string().starts_with("FORBIDDEN"));
    assert!(ps.phone_event("m", &caps, 2.).is_err());
    assert_eq!(ps.sync(Device::Phone), json!({"ids": []}));
    assert!(exec.calls().is_empty());
}

/// The QR lab's panels take reports from its own private `<data>/qr-reports/` and nowhere else.
#[test]
fn the_lab_takes_reports_only_from_its_private_folder() {
    let data = tempfile::tempdir().unwrap();
    let caps = caps();
    std::fs::create_dir(data.path().join("qr-reports")).unwrap();
    let inside = trip_report(&data.path().join("qr-reports"), "inside");
    let outside_dir = data.path().join("elsewhere");
    std::fs::create_dir(&outside_dir).unwrap();
    let outside = trip_report(&outside_dir, "outside");
    let mut ps = Panels::lab(data.path());
    assert!(ps.show(&trip_args(&inside, "both"), on_phone(1.), &caps).is_ok());
    let refused = ps.show(&json!({"id": "x", "source": {"path": outside.to_string_lossy()}}), on_phone(2.), &caps).unwrap_err();
    assert!(refused.to_string().starts_with("FORBIDDEN"), "{refused}");
    // The folder swapped for a link to another folder allows nothing.
    std::fs::remove_dir_all(data.path().join("qr-reports")).unwrap();
    std::os::unix::fs::symlink(&outside_dir, data.path().join("qr-reports")).unwrap();
    let mut linked = Panels::lab(data.path());
    assert!(linked.show(&json!({"id": "y", "source": {"path": data.path().join("qr-reports/trip.html").to_string_lossy()}}), on_phone(3.), &caps).is_err());
}

/// WebKit sends a trusted change when a script clicks a box (`box.click()`), or clicks its label and the label passes
/// on a trusted click (the panel probe saw two `panel.input`s on the production viewer, 14 Dec). A tick or pick is sent
/// only for Toby's own tap, label tap, key or VoiceOver press. The runtime runs in JavaScriptCore under a small DOM that
/// clicks the way WebKit does.
#[test]
fn a_script_clicking_a_box_or_its_label_sends_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("toggle.js");
    std::fs::write(&path, format!("(function(){{\n{TOGGLE_DOM}\n{RUNTIME}\n{TOGGLE_STEPS}\n}})()")).unwrap();
    let run = std::process::Command::new("/usr/bin/osascript").arg("-l").arg("JavaScript").arg(&path).output().unwrap();
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
    let out: Value = serde_json::from_slice(&run.stdout).unwrap();
    for step in ["box.click", "box.click again", "label.click", "words.click", "for-label.click", "radio.click", "script change"] {
        assert_eq!(out[step]["sent"], json!([]), "{step} sent nothing: {}", out[step]);
        assert_eq!((&out[step]["museum"], &out[step]["size"]), (&json!(false), &json!("s")), "{step} left the state");
    }
    assert_eq!(out["box.click"]["box"], json!(true), "the script's click still reaches the box itself");
    for (step, sent) in [("tap box", json!({"museum": true})), ("tap label", json!({"museum": false})), ("space on box", json!({"museum": true})),
        ("VoiceOver press", json!({"museum": false})), ("tap radio", json!({"size": "s"})), ("tap for-label", json!({"size": "m"})),
        ("label.click then tap", json!({"museum": false})), ("type note", json!({"note": "hello"})), ("tap after revision", json!({"museum": false}))] {
        assert_eq!(out[step]["sent"], json!([sent]), "{step}");
    }
    assert_eq!((&out["revision"], &out["draft"], &out["rev"]), (&json!(true), &json!("draft"), &json!(2)), "a revision keeps the draft being typed");
    assert_eq!(out["last"], json!({"panel": "trip", "rev": 2, "change": {"museum": false}}));
}

/// A page with a box in a label, two picks (one with a `for` label) and a text field, a window and document with
/// capture and bubble, and WebKit's clicks: a box flips before the click goes out and then sends trusted input and
/// change even when a script clicked it; a label passes on a trusted click to its control.
const TOGGLE_DOM: &str = r##"var tasks = [], sent = [];
function setTimeout(f){ tasks.push(f); return tasks.length; }
function flush(){ while (tasks.length) tasks.shift()(); }
function Target(){ this.ls = []; }
Target.prototype.addEventListener = function(type, f, opt){ this.ls.push({type: type, f: f, capture: opt === true || !!(opt && opt.capture)}); };
function Ev(type, trusted){ this.type = type; this.isTrusted = trusted; this.defaultPrevented = false; this.stopped = false; }
Ev.prototype.preventDefault = function(){ this.defaultPrevented = true; };
Ev.prototype.stopPropagation = function(){ this.stopped = true; };
function El(tag, attrs, kids){
  Target.call(this); this.tagName = tag; this.attrs = {}; this.children = []; this.parentNode = null;
  this.type = ""; this.checked = false; this.value = "";
  for (var a in attrs || {}) { if (a === "type" || a === "value" || a === "checked") this[a] = attrs[a]; else this.attrs[a] = attrs[a]; }
  (kids || []).forEach(function(k){ this.appendChild(k); }, this);
}
El.prototype = Object.create(Target.prototype);
El.prototype.appendChild = function(k){ k.parentNode = this; this.children.push(k); return k; };
El.prototype.getAttribute = function(a){ return a in this.attrs ? this.attrs[a] : null; };
El.prototype.hasAttribute = function(a){ return a in this.attrs; };
El.prototype.setAttribute = function(a, v){ this.attrs[a] = String(v); };
El.prototype.removeAttribute = function(a){ delete this.attrs[a]; };
El.prototype.matches = function(s){ return s.charAt(0) === "[" ? this.hasAttribute(s.slice(1, -1)) : this.tagName === s.toUpperCase(); };
El.prototype.closest = function(s){ for (var e = this; e && e.tagName; e = e.parentNode) if (e.matches(s)) return e; return null; };
El.prototype.contains = function(o){ for (; o; o = o.parentNode) if (o === this) return true; return false; };
El.prototype.all = function(){ var r = []; this.children.forEach(function(k){ r.push(k); r = r.concat(k.all()); }); return r; };
Object.defineProperty(El.prototype, "control", {get: function(){
  if (this.tagName !== "LABEL") return undefined;
  var f = this.getAttribute("for");
  if (f) return document.getElementById(f);
  return this.all().filter(function(e){ return e.tagName === "INPUT"; })[0] || null;
}});
var window = new Target(), document = new Target();
document.readyState = "complete"; document.currentScript = null; document.activeElement = null;
document.body = new El("BODY");
document.body.parentNode = document;
document.querySelectorAll = function(s){ return document.body.all().filter(function(e){ return e.matches(s); }); };
document.getElementById = function(id){ return document.body.all().filter(function(e){ return e.getAttribute("id") === id; })[0] || null; };
document.createElement = function(t){ return new El(t.toUpperCase()); };
var NodeFilter = {SHOW_TEXT: 4};
function dispatch(t, ev){
  var path = []; for (var e = t; e; e = e.parentNode) path.push(e); path.push(window);
  ev.target = t;
  var at = function(n, capture){ n.ls.slice().forEach(function(l){ if (!ev.stopped && l.type === ev.type && l.capture === capture) l.f.call(n, ev); }); };
  for (var i = path.length - 1; i > 0 && !ev.stopped; i--) at(path[i], true);
  at(t, true); at(t, false);
  for (var j = 1; j < path.length && !ev.stopped; j++) at(path[j], false);
  return ev;
}
function isToggle(e){ return e.tagName === "INPUT" && (e.type === "checkbox" || e.type === "radio"); }
// WebKit's click: a box flips before the click goes out and, unless cancelled, sends trusted input and change, even
// when the click was a script's; a label passes on a trusted click to its control.
function clickOn(el, trusted){
  if (isToggle(el)) {
    var was = el.checked, group = el.type === "radio" ? document.querySelectorAll("input").filter(function(r){ return r.type === "radio" && r.getAttribute("name") === el.getAttribute("name"); }) : [];
    var before = group.map(function(r){ return r.checked; });
    if (el.type === "checkbox") el.checked = !was; else { group.forEach(function(r){ r.checked = false; }); el.checked = true; }
    var ev = dispatch(el, new Ev("click", trusted));
    if (ev.defaultPrevented) { el.checked = was; group.forEach(function(r, i){ r.checked = before[i]; }); return; }
    if (el.checked !== was) { dispatch(el, new Ev("input", true)); dispatch(el, new Ev("change", true)); }
    return;
  }
  var c = dispatch(el, new Ev("click", trusted)), lab = el.closest("label");
  if (!c.defaultPrevented && lab && lab.control && !lab.control.contains(el)) clickOn(lab.control, true);
}
El.prototype.click = function(){ clickOn(this, false); };
function tap(el){ flush(); dispatch(el, new Ev("pointerdown", true)); dispatch(el, new Ev("mousedown", true)); clickOn(el, true); }
function key(el){ flush(); dispatch(el, new Ev("keydown", true)); clickOn(el, true); }
function voiceOver(el){ flush(); clickOn(el, true); }
var words = new El("SPAN");
var box = new El("INPUT", {type: "checkbox", "data-heimdall-input": "museum"});
var label = new El("LABEL", {}, [box, words]);
var small = new El("INPUT", {type: "radio", name: "size", value: "s", "data-heimdall-input": "size"});
var big = new El("INPUT", {type: "radio", name: "size", value: "m", id: "big", "data-heimdall-input": "size"});
var bigLabel = new El("LABEL", {"for": "big"});
var note = new El("INPUT", {type: "text", "data-heimdall-input": "note"});
[label, small, big, bigLabel, note].forEach(function(e){ document.body.appendChild(e); });
window.heimdall = {send: function(a, v){ sent.push([a, v]); }};
window.__HEIMDALL_PANEL = {id: "trip", rev: 1, content_rev: 1, state: {museum: false, size: "s", note: ""}};"##;

const TOGGLE_STEPS: &str = r##"var P = window.heimdallPanel, out = {};
function step(name, f){ var n = sent.length; f(); out[name] = {sent: sent.slice(n).map(function(s){ return s[1].change; }), museum: P.state.museum, size: P.state.size, box: box.checked, big: big.checked}; }
step("box.click", function(){ box.click(); });
step("box.click again", function(){ box.click(); });
step("label.click", function(){ label.click(); });
step("words.click", function(){ words.click(); });
step("for-label.click", function(){ bigLabel.click(); });
step("radio.click", function(){ small.click(); big.click(); });
step("script change", function(){ dispatch(box, new Ev("change", false)); });
step("tap box", function(){ tap(box); });
step("tap label", function(){ tap(words); });
step("space on box", function(){ key(box); });
step("VoiceOver press", function(){ voiceOver(box); });
step("tap radio", function(){ tap(small); });
step("tap for-label", function(){ tap(bigLabel); });
step("label.click then tap", function(){ label.click(); dispatch(box, new Ev("pointerdown", true)); clickOn(box, true); });
note.value = "hello"; document.activeElement = note;
step("type note", function(){ dispatch(note, new Ev("change", true)); });
note.value = "draft";
out.revision = P.apply("revision", {rev: 2, content_rev: 1, state: {museum: true, size: "s", note: "theirs"}});
out.draft = note.value; out.rev = P.rev;
step("tap after revision", function(){ tap(box); });
out.last = sent[sent.length - 1][1];
return JSON.stringify(out);"##;
