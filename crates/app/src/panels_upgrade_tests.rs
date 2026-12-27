//! Panels saved by the build before the host's policy (no `pin`, `content`, `floor`; the config and runtime scripts
//! put after the first `<head>` with no nonce, so a report's own scripts ran on both devices), made safe at load; and
//! the Mac's page put back to the stored revision after a stale refusal. Each test works in its own temporary folder.

use super::*;
use crate::capabilities::{Capabilities, Capability};
use serde_json::json;
use std::sync::Mutex;

struct Caps(Vec<Capability>);
impl Capabilities for Caps {
    fn all(&self) -> Vec<Capability> { self.0.clone() }
}

fn caps() -> Caps {
    Caps(vec![serde_json::from_value(json!({"id": "mac.microphone", "device": "mac", "kind": "sense", "label": "Microphone", "status": "ready",
        "value": {"in_use": "Desk Mic"}, "actions": [{"id": "microphone=Desk Mic", "label": "Desk Mic", "safety": "safe"}], "updated": 1.0})).unwrap()])
}

#[derive(Default)]
struct Exec(Mutex<Vec<String>>);
impl Executor for Exec {
    fn mac(&self, c: &Capability, a: &str) -> std::result::Result<String, String> { self.0.lock().unwrap().push(format!("mac {} {a}", c.id)); Ok("set".into()) }
    fn phone(&self, c: &Capability, a: &str, r: &str) -> std::result::Result<String, (u16, String)> { self.0.lock().unwrap().push(format!("phone {} {a} {r}", c.id)); Ok("sent".into()) }
    fn notice(&self, t: &str) -> std::result::Result<(), String> { self.0.lock().unwrap().push(format!("notice {t}")); Ok(()) }
}
impl Exec { fn calls(&self) -> Vec<String> { self.0.lock().unwrap().clone() } }

fn both(now: f64) -> Reach { Reach { phone_connected: true, phone_route: true, now } }

fn press(id: &str, rev: u64, action: &str, rid: &str, origin: &str) -> ActRequest {
    ActRequest { id: id.into(), rev, action: action.into(), value: Value::Null, label: None, request_id: rid.into(), origin: origin.into() }
}

/// The earlier build's runtime: it gave the page's own scripts `act` and `input`.
const OLD_RUNTIME: &str = "(function(){var C=window.__HEIMDALL_PANEL||{};window.heimdallPanel={act:function(a){window.heimdall.send('panel.act',{panel:C.id,rev:C.rev,action:a})}};})();";

/// The earlier build's `inject`, written out again here (commit 003c633c1), so the test does not lean on the code
/// under test to make its fixture.
fn old_inject(page: &str, cfg: Value) -> String {
    let tag = format!("<script>window.__HEIMDALL_PANEL={};</script><script>{OLD_RUNTIME}</script>", cfg.to_string().replace("</", "<\\/"));
    let lower = page.to_ascii_lowercase();
    if let Some(i) = lower.find("<head>").map(|i| i + 6) {
        format!("{}{tag}{}", &page[..i], &page[i..])
    } else if let Some(i) = lower.find("<html").and_then(|i| lower[i..].find('>').map(|j| i + j + 1)) {
        format!("{}<head>{tag}</head>{}", &page[..i], &page[i..])
    } else {
        format!("{tag}{page}")
    }
}

/// A report with its own script, which tries to press and to answer a question.
const TRIP: &str = "<!doctype html><html><head><title>Trip</title></head><body><p id=\"sun\">Riverside walk</p>\
    <input type=\"checkbox\" data-heimdall-input=\"museum\"><button data-heimdall-action=\"save\">Save</button>\
    <script>window.heimdallPanel.act('save');window.heimdall.send('panel.act',{panel:'trip',action:'confirm:oldtoken'})</script></body></html>";

fn old_trip_record(page: &Path, devices: Value) -> Value {
    json!({"id": "trip", "rev": 2, "title": "Weekend", "source": {"path": page.to_string_lossy()},
        "actions": [{"id": "save", "label": "Save", "safety": "safe"}, {"id": "clear", "label": "Clear", "safety": "confirm"}],
        "state": {"museum": true}, "anchor": "#sun", "devices": devices,
        "confirm": {"token": "oldtoken", "action": "clear", "label": "Clear", "value": null, "origin": "phone", "until": 9.0e12},
        "updated": 1.0})
}

/// The folder the earlier build left: the record, two revisions' pages and the Mac's copy of the last.
fn old_folder(dir: &Path, id: &str, record: &Value, pages: &[(u64, &str)]) {
    let folder = dir.join(id);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("panel.json"), serde_json::to_vec_pretty(record).unwrap()).unwrap();
    for (rev, page) in pages { std::fs::write(folder.join(format!("rev-{rev}.html")), page).unwrap(); }
    std::fs::write(folder.join(format!("{id}.html")), pages.last().unwrap().1).unwrap();
}

fn reports() -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let r = d.path().join("Reports");
    std::fs::create_dir(&r).unwrap();
    (d, r)
}

fn read(p: PathBuf) -> String { std::fs::read_to_string(p).unwrap() }

/// The fresh review (13 Dec): a restart served an earlier build's report page, its own scripts included, to the Mac
/// and the phone, and the next tick failed because the record had no report copy. Now the copy is taken back out of
/// that page, drawn under the host's policy as one new revision, and the panel keeps its id, ticks, actions and files;
/// the report file, changed since, is not read; the old question and every older page press and set nothing.
#[test]
fn an_earlier_builds_report_panel_is_protected_at_load_and_keeps_working() {
    let dir = tempfile::tempdir().unwrap();
    let (_d, reports) = reports();
    let file = reports.join("trip.html");
    let rev1 = old_inject(TRIP, json!({"id": "trip", "rev": 1, "state": {}, "contract": CONTRACT}));
    let rev2 = old_inject(TRIP, json!({"id": "trip", "rev": 2, "state": {"museum": true}, "anchor": "#sun", "confirm": {"token": "oldtoken", "label": "Clear"}, "contract": CONTRACT}));
    old_folder(dir.path(), "trip", &old_trip_record(&file, json!(["mac", "phone"])), &[(1, rev1.as_str()), (2, rev2.as_str())]);
    std::fs::write(&file, "<html><body>changed behind the panel</body></html>").unwrap();
    let caps = caps();
    let exec = Exec::default();

    let mut ps = Panels::open(Some(dir.path().to_path_buf()), vec![reports.clone()], false, &caps);
    let p = ps.panels["trip"].clone();
    assert_eq!((p.rev, p.legacy_from, p.pin, p.floor, p.content), (3, 2, 3, 3, 3));
    assert_eq!(p.state, json!({"museum": true}).as_object().unwrap().clone(), "his tick is kept");
    assert_eq!(p.actions.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), vec!["save", "clear"]);
    assert_eq!(p.devices, BTreeSet::from([Device::Mac, Device::Phone]));
    assert!(p.confirm.is_none() && p.anchor.is_none(), "the old question and scroll go");
    assert_eq!(read(dir.path().join("trip/rev-1.html")), rev1, "the earlier pages stay as they were");
    assert_eq!(read(dir.path().join("trip/rev-2.html")), rev2);
    assert_eq!(read(dir.path().join("trip/source-3.html")), TRIP, "the copy is the report as it was bundled");

    let now = read(dir.path().join("trip/rev-3.html"));
    assert!(trusted_page(&now), "the host's policy comes first");
    assert!(now.contains("Riverside walk") && !now.contains("changed behind"), "the report file is not read");
    assert!(!now.contains("<script>window.__HEIMDALL_PANEL=") && !now.contains(OLD_RUNTIME) && !now.contains("oldtoken\""));
    assert_eq!(now.matches("<script nonce=").count(), 2);
    assert!(now.find("Content-Security-Policy").unwrap() < now.find("window.heimdallPanel.act('save')").unwrap(), "its own script is under the policy");
    assert_eq!(read(ps.page_path("trip").unwrap()), now, "the Mac's page is the protected one");
    let ev = ps.event_of("trip", &caps, 5.).unwrap();
    assert_eq!((ev["rev"].as_u64(), ev["html"].as_str()), (Some(3), Some(now.as_str())), "the phone is given the same page");

    // Pages from before set and press nothing: an older revision, or none at all.
    assert!(stale(&ps.input_at("trip", &json!({"museum": false}), Device::Phone, Some(2), 6., &caps).unwrap_err().to_string()));
    assert!(stale(&ps.input_at("trip", &json!({"museum": false}), Device::Mac, None, 6., &caps).unwrap_err().to_string()));
    // An old phone client sends no revision: refused, its identical retry included.
    assert!(stale(&ps.input_at("trip", &json!({"museum": false}), Device::Phone, None, 6., &caps).unwrap_err().to_string()));
    assert!(stale(&ps.input_at("trip", &json!({"museum": true}), Device::Phone, None, 6., &caps).unwrap_err().to_string()));
    let (r, c) = ps.act(&press("trip", 0, "save", "a1", "phone"), 6., &caps, &exec, both(6.));
    assert!(r.status == 409 && stale(&r.text) && c.is_none(), "{r:?}");
    let (r, c) = ps.act(&press("trip", 2, "save", "a2", "mac"), 6., &caps, &exec, both(6.));
    assert!(r.status == 409 && stale(&r.text) && c.is_none(), "{r:?}");
    let (r, c) = ps.act(&press("trip", 3, "confirm:oldtoken", "a3", "phone"), 6., &caps, &exec, both(6.));
    assert!(r.status == 409 && stale(&r.text) && c.is_none(), "the old question cannot be answered: {r:?}");
    assert!(exec.calls().is_empty());
    assert_eq!(ps.panels["trip"].rev, 3);

    // The next tick works (it failed before: no report copy) and is drawn from the copy.
    let e = ps.input_at("trip", &json!({"museum": false}), Device::Phone, Some(3), 7., &caps).unwrap();
    let html = e.change.unwrap().html;
    assert!(html.contains("Riverside walk") && trusted_page(&html));
    let (r, _) = ps.act(&press("trip", 4, "save", "a4", "phone"), 8., &caps, &exec, both(8.));
    assert!(r.ok, "{r:?}");
    assert_eq!(exec.calls().len(), 1);
    drop(ps);

    // A second restart changes nothing more.
    let again = Panels::open(Some(dir.path().to_path_buf()), vec![reports.clone()], false, &caps);
    assert_eq!((again.panels["trip"].rev, again.panels["trip"].legacy_from), (4, 2));
    drop(again);

    // The agent's show takes the file as it is now.
    let mut ps = Panels::open(Some(dir.path().to_path_buf()), vec![reports.clone()], false, &caps);
    let shown = ps.show(&json!({"id": "trip", "title": "Weekend", "source": {"path": file.to_string_lossy()}}), both(9.), &caps).unwrap();
    assert!(shown.html.contains("changed behind") && trusted_page(&shown.html));
    assert_eq!((shown.panel.rev, shown.panel.pin), (5, 5));
}

/// The earlier build also put its scripts in a `<head>` it added, or first; those pages give their copy back too.
#[test]
fn an_earlier_page_without_a_head_gives_its_copy_back() {
    for page in ["<html lang=\"pl\"><body><p>Riverside walk</p></body></html>", "<p>Riverside walk</p>"] {
        let saved = old_inject(page, json!({"id": "trip", "rev": 4, "state": {}, "contract": CONTRACT}));
        assert_eq!(recover_source(&saved, "trip", 4).map(|s| s.replace("<head></head>", "")).as_deref(), Some(page));
        assert!(recover_source(&saved, "trip", 3).is_none() && recover_source(&saved, "other", 4).is_none(), "another panel's or revision's page gives nothing");
    }
}

/// A page that is not exactly what the earlier build saved gives nothing back: the panel shows an inert page with no
/// field, button or script of its own, refuses every tick and press, and works again once the agent shows it.
#[test]
fn an_unrecoverable_report_panel_is_inert_until_it_is_shown_again() {
    let moved = TRIP.replace("</title>", &format!("</title>{}", "<script>window.__HEIMDALL_PANEL={\"id\":\"trip\",\"rev\":2};</script><script>x()</script>"));
    let foreign = old_inject(TRIP, json!({"id": "other", "rev": 2, "state": {}}));
    let bare = TRIP.to_string();
    for (n, page) in [moved, foreign, bare].iter().enumerate() {
        let dir = tempfile::tempdir().unwrap();
        let (_d, reports) = reports();
        let file = reports.join("trip.html");
        std::fs::write(&file, "<!doctype html><html><head></head><body><p>Museum morning</p></body></html>").unwrap();
        old_folder(dir.path(), "trip", &old_trip_record(&file, json!(["mac", "phone"])), &[(2, page.as_str())]);
        let caps = caps();
        let exec = Exec::default();
        let mut ps = Panels::open(Some(dir.path().to_path_buf()), vec![reports.clone()], false, &caps);
        let p = ps.panels["trip"].clone();
        assert_eq!((p.rev, p.pin, p.legacy_from), (3, 0, 2), "case {n}");
        assert_eq!(p.state["museum"], json!(true));
        assert_eq!(p.actions.len(), 2);
        assert_eq!(&read(dir.path().join("trip/rev-2.html")), page, "case {n}: the earlier page stays");
        let now = read(dir.path().join("trip/rev-3.html"));
        assert!(trusted_page(&now), "case {n}");
        assert_eq!(now.matches("<script").count(), 2, "case {n}: only the host's scripts");
        // (The runtime names the attributes in its selectors; no element carries one.)
        for gone in ["Riverside walk", "Museum morning", "data-heimdall-action=\"", "data-heimdall-input=\"", "oldtoken"] {
            assert!(!now.contains(gone), "case {n}: {gone}");
        }
        assert_eq!(read(ps.page_path("trip").unwrap()), now);
        let ev = ps.event_of("trip", &caps, 4.).unwrap();
        assert_eq!(ev["html"].as_str(), Some(now.as_str()));
        assert_eq!(ev["actions"], json!([]), "case {n}: the phone is offered no action");
        drop(ps);

        // A second (and third) restart keeps the inert page as it is: same revision and bytes, nothing taken from it
        // for a report copy, the actions still not offered.
        for _ in 0..2 {
            let ps = Panels::open(Some(dir.path().to_path_buf()), vec![reports.clone()], false, &caps);
            let q = &ps.panels["trip"];
            assert_eq!((q.rev, q.pin, q.legacy_from, q.inert()), (3, 0, 2, true), "case {n}");
            assert_eq!(read(dir.path().join("trip/rev-3.html")), now);
            assert!(!dir.path().join("trip/rev-4.html").exists() && !dir.path().join("trip/source-4.html").exists());
            assert_eq!(ps.event_of("trip", &caps, 4.).unwrap()["actions"], json!([]));
        }
        let mut ps = Panels::open(Some(dir.path().to_path_buf()), vec![reports.clone()], false, &caps);
        assert_eq!(ps.panels["trip"].actions.len(), 2, "kept in the record for when it is shown again");

        // Fail closed, with nothing written: a fresh revision, none (an old phone client), or the same value again.
        assert!(stale(&ps.input_at("trip", &json!({"museum": false}), Device::Phone, Some(3), 5., &caps).unwrap_err().to_string()));
        assert!(stale(&ps.input_at("trip", &json!({"museum": false}), Device::Phone, None, 5., &caps).unwrap_err().to_string()));
        assert!(stale(&ps.input_at("trip", &json!({"museum": true}), Device::Phone, Some(3), 5., &caps).unwrap_err().to_string()));
        let (r, c) = ps.act(&press("trip", 3, "save", "s1", "phone"), 5., &caps, &exec, both(5.));
        assert!(r.status == 409 && stale(&r.text) && c.is_none(), "case {n}: {r:?}");
        let (r, _) = ps.act(&press("trip", 3, "clear", "s2", "mac"), 5., &caps, &exec, both(5.));
        assert!(!r.ok && ps.panels["trip"].confirm.is_none(), "case {n}: no question on an inert page");
        assert!(ps.scroll(&json!({"id": "trip", "anchor": "#sun"}), both(5.), &caps).is_err());
        assert!(exec.calls().is_empty());
        assert_eq!((ps.panels["trip"].rev, ps.panels["trip"].state["museum"].clone()), (3, json!(true)));

        // Shown again: the file as it is now, its actions offered again, and ticks and presses work.
        let shown = ps.show(&json!({"id": "trip", "title": "Weekend", "source": {"path": file.to_string_lossy()}}), both(6.), &caps).unwrap();
        assert!(shown.html.contains("Museum morning") && trusted_page(&shown.html));
        assert_eq!((shown.panel.rev, shown.panel.pin, shown.panel.inert()), (4, 4, false));
        assert_eq!(event(&shown.panel, &shown.html, true, 6.)["actions"].as_array().map(Vec::len), Some(2));
        assert!(ps.input_at("trip", &json!({"museum": false}), Device::Phone, Some(4), 7., &caps).unwrap().change.is_some());
        assert!(ps.act(&press("trip", 5, "save", "s3", "phone"), 8., &caps, &exec, both(8.)).0.ok);
    }
}

/// An earlier composed panel is drawn again from its blocks under the host's policy, with the capabilities as they
/// are; a closed one is protected on disk and stays closed.
#[test]
fn an_earlier_composed_panel_is_drawn_again_and_a_closed_one_stays_closed() {
    let dir = tempfile::tempdir().unwrap();
    let blocks = json!([{"id": "intro", "type": "text", "text": "Pick a mic"}, {"id": "mic", "type": "capability", "capability": "mac.microphone"}]);
    let old_compose = "<!doctype html><html><head><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; script-src 'unsafe-inline'\"><title>Mic</title></head><body><h1>Mic</h1><main><p id=\"intro\">Pick a mic</p></main></body></html>";
    for (id, devices) in [("mic", json!(["mac"])), ("old", json!([]))] {
        let page = old_inject(old_compose, json!({"id": id, "rev": 1, "state": {"note": "desk"}, "contract": CONTRACT}));
        let record = json!({"id": id, "rev": 1, "title": "Mic", "source": {"compose": blocks}, "actions": [], "state": {"note": "desk"}, "devices": devices, "updated": 1.0});
        old_folder(dir.path(), id, &record, &[(1, page.as_str())]);
    }
    let caps = caps();
    let exec = Exec::default();
    let mut ps = Panels::open(Some(dir.path().to_path_buf()), vec![], false, &caps);
    for id in ["mic", "old"] {
        let p = &ps.panels[id];
        assert_eq!((p.rev, p.pin, p.legacy_from, p.state["note"].as_str()), (2, 0, 1, Some("desk")));
        let now = read(dir.path().join(format!("{id}/rev-2.html")));
        assert!(trusted_page(&now) && now.contains("Pick a mic") && now.contains("data-heimdall-action=\"cap:mac.microphone:microphone=Desk Mic\""));
        assert!(!now.contains(OLD_RUNTIME));
        assert_eq!(read(dir.path().join(format!("{id}/{id}.html"))), now, "{id}: the Mac's copy is the protected page");
        assert!(read(dir.path().join(format!("{id}/rev-1.html"))).contains(OLD_RUNTIME), "{id}: the earlier page stays");
    }
    assert!(ps.panels["old"].devices.is_empty(), "a closed panel is not opened");
    assert_eq!(ps.sync(Device::Mac), json!({"ids": [{"id": "mic", "rev": 2}]}));
    assert!(ps.mac_resync("old").is_none());
    let (r, _) = ps.act(&press("mic", 2, "cap:mac.microphone:microphone=Desk Mic", "m1", "mac"), 3., &caps, &exec, both(3.));
    assert!(r.ok, "{r:?}");
    assert_eq!(exec.calls(), vec!["mac mac.microphone microphone=Desk Mic".to_string()]);
}

/// A Mac page that is behind (the phone ticked since) has its tick or press refused; the Mac's page file goes back
/// to the stored revision, with the phone's tick, at the same revision, with nothing run, sent or told.
#[test]
fn a_stale_mac_entry_or_press_puts_the_macs_page_back_without_a_new_revision() {
    let dir = tempfile::tempdir().unwrap();
    let caps = caps();
    let exec = Exec::default();
    let mut ps = Panels::open(Some(dir.path().to_path_buf()), vec![], false, &caps);
    ps.show(&json!({"id": "pick", "title": "Pick", "target": "both", "actions": [{"id": "save", "label": "Save", "safety": "safe"}],
        "source": {"compose": [{"id": "t", "type": "text", "text": "Which?"}]}}), both(1.), &caps).unwrap();
    ps.input_at("pick", &json!({"museum": true}), Device::Phone, Some(1), 2., &caps).unwrap();
    let stored = read(dir.path().join("pick/rev-2.html"));
    // The Mac's viewer still holds its own (rev 1) view; its tick and press are refused as stale.
    let refused = ps.input_at("pick", &json!({"museum": false}), Device::Mac, Some(1), 3., &caps).unwrap_err().to_string();
    assert!(stale(&refused), "{refused}");
    let (r, change) = ps.act(&press("pick", 1, "save", "p1", "mac"), 3., &caps, &exec, both(3.));
    assert!(r.status == 409 && stale(&r.text) && change.is_none(), "{r:?}");
    std::fs::write(ps.page_path("pick").unwrap(), "<p>what the Mac had</p>").unwrap();
    let (path, title) = ps.mac_resync("pick").unwrap();
    assert_eq!((path, title.as_str()), (ps.page_path("pick").unwrap(), "Pick"));
    assert_eq!(read(ps.page_path("pick").unwrap()), stored, "the stored revision's bytes, his phone tick in them");
    assert!(stored.contains("\"museum\":true"));
    assert_eq!((ps.panels["pick"].rev, ps.panels["pick"].state["museum"].clone()), (2, json!(true)));
    assert!(!dir.path().join("pick/rev-3.html").exists());
    assert!(exec.calls().is_empty());
    // Other refusals are not stale, and a closed panel is never put back.
    assert!(!stale("FORBIDDEN: the panel 'pick' is not open on the Mac") && !stale("CONFIRM_NEEDED: 'x'"));
    ps.close("pick").unwrap();
    assert!(ps.mac_resync("pick").is_none());
    assert!(ps.panels["pick"].devices.is_empty());
}

/// Closing a panel removes only the viewer islands of its exact page (each duplicate) from `<root>/islands`, under the
/// shared write lock: never a file in the root itself, a non-viewer island of the same path, a viewer of another
/// path, or what a symlinked island file points at. A stale resync reloads only a viewer that is still there, and
/// never brings a closed one back.
#[test]
fn closing_a_panel_removes_only_its_viewers_and_a_resync_never_reopens_one() {
    use crate::islands::files::Root;
    let data = tempfile::tempdir().unwrap();
    let ps = Panels::new(Some(data.path().join("panels")));
    let page = ps.page_path("pick").unwrap();
    let want = page.to_string_lossy().into_owned();
    let other = ps.page_path("other").unwrap().to_string_lossy().into_owned();
    let root_dir = tempfile::tempdir().unwrap();
    let root = Root(root_dir.path().to_path_buf());
    root.ensure().unwrap();
    // A file in the root itself that names the same path (the old code read `root.0` and would have removed it).
    let unrelated = root.0.join("state.json");
    std::fs::write(&unrelated, json!({"path": want}).to_string()).unwrap();
    let viewer = |path: &str, title: &str| json!({"preset": "viewer", "path": path, "title": title, "expanded": true, "hidden": false, "updated": 5.0});
    let put = |id: &str, v: Value| crate::islands::files::write_atomic(&root.file(id), &v).unwrap();
    put("view-pick-pick", viewer(&want, "Pick"));
    put("view-pick-pick-2", viewer(&want, "Pick"));
    put("view-other-other", viewer(&other, "Other"));
    put("report-pick", json!({"title": "Pick", "path": want, "kind": "report"}));
    // A viewer of a non-canonical spelling of the same page is not this panel's viewer.
    put("view-alias", viewer(&format!("{}/./pick/pick.html", data.path().join("panels").display()), "Alias"));
    // A symlinked island file is neither followed nor removed, nor is its target.
    let outside = root_dir.path().join("outside.json");
    std::fs::write(&outside, viewer(&want, "Outside").to_string()).unwrap();
    std::os::unix::fs::symlink(&outside, root.file("view-link")).unwrap();

    // A stale resync reloads both open viewers, and only them.
    let mut reloaded = reload_viewers(&root, &page, "Pick").unwrap();
    reloaded.sort();
    assert_eq!(reloaded, vec!["view-pick-pick".to_string(), "view-pick-pick-2".to_string()]);
    for id in ["view-pick-pick", "view-pick-pick-2"] {
        let o = root.read(id).unwrap();
        assert!(o["updated"].as_f64().unwrap() > 5.0, "{id}: read anew");
        assert_eq!((o["expanded"].as_bool(), o["hidden"].as_bool()), (Some(true), Some(false)));
    }
    assert_eq!(root.read("view-other-other").unwrap()["updated"], json!(5.0));
    assert!(root.read("report-pick").unwrap().get("updated").is_none(), "a non-viewer of the same path is left alone");

    // Close: both duplicates go, everything else stays.
    let mut gone = close_viewers(&root, &page).unwrap();
    gone.sort();
    assert_eq!(gone, vec!["view-pick-pick".to_string(), "view-pick-pick-2".to_string()]);
    assert!(!root.file("view-pick-pick").exists() && !root.file("view-pick-pick-2").exists());
    for id in ["view-other-other", "report-pick", "view-alias"] { assert!(root.read(id).is_some(), "{id} stays") }
    assert!(std::fs::symlink_metadata(root.file("view-link")).is_ok(), "the symlink stays");
    assert_eq!(read(outside.clone()), viewer(&want, "Outside").to_string(), "its target is untouched");
    assert_eq!(read(unrelated.clone()), json!({"path": want}).to_string(), "the root's own files stay");
    assert!(root.0.join("islands/.write.lock").exists(), "done under the shared write lock");

    // After the close, a stale resync finds no viewer and makes none; a second close removes nothing.
    assert!(reload_viewers(&root, &page, "Pick").unwrap().is_empty());
    assert!(!root.file("view-pick-pick").exists() && !root.file("view-pick-pick-2").exists());
    assert!(close_viewers(&root, &page).unwrap().is_empty());
    // A hidden viewer that is still there is reloaded but stays hidden.
    put("view-pick-pick", json!({"preset": "viewer", "path": want, "title": "Pick", "hidden": true, "updated": 5.0}));
    assert_eq!(reload_viewers(&root, &page, "Pick").unwrap(), vec!["view-pick-pick".to_string()]);
    assert_eq!(root.read("view-pick-pick").unwrap()["hidden"], json!(true));
}
