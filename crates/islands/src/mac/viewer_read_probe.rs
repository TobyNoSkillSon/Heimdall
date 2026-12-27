//! Offscreen check of what a local page may read (bug note 2026-11-19T13-05-15: a listening page's players stayed
//! empty, its clips sitting in sibling folders of the Vault). The page opens in the viewer's real web view, in an island
//! panel that is never ordered in; the page sets `window.probe` to a JSON string of its own results, which is printed:
//!   FLOATING_ISLANDS_READ_ROOT=<root> FLOATING_ISLANDS_DIR=<lab dir> FloatingIslands --viewer-read-probe <page.html>
//! Exit 0 once the page answered (whatever it found), 1 if it never did within 15 s.
//!
//! Panel mode (the shared Weekend report test): with `FLOATING_ISLANDS_PROBE_PANEL_INPUT` set, the page must be a saved
//! panel page `<FLOATING_ISLANDS_PANEL_ROOT>/<id>/<id>.html`, loaded unmodified in the same production viewer. The probe
//! reads the real DOM with fixed scripts (never script from outside): the checkbox `data-heimdall-input=<key>` and its
//! checked state, the one `Save` button (`data-heimdall-action="save"`), the panel runtime's id and revision against
//! `panel.json` (a key missing from its state counts as false), the tour the page shows for that state (`.mus` stops
//! with the museum, `.out` stops without), no horizontal overflow, and the viewer's own load report (failed resources,
//! script errors).
//!   FLOATING_ISLANDS_DIR=<lab dir> FLOATING_ISLANDS_PANEL_ROOT=<lab>/panels
//!   FLOATING_ISLANDS_PROBE_PANEL_INPUT=museum FLOATING_ISLANDS_PROBE_PANEL_CHECKED=true FLOATING_ISLANDS_PROBE_PANEL_REV=<n>
//!   [FLOATING_ISLANDS_PROBE_PANEL_PNG=<out.png>]
//!   FloatingIslands --viewer-read-probe <lab>/panels/trip/trip.html
//! PNG: WebKit's own snapshot of the page as loaded, before anything below. Then, watched at the viewer's report
//! handler (`FileViewer::report`, the island's transport boundary): script `click()`s on the checkbox and Save are
//! untrusted, so the runtime must send nothing and keep its state; then the runtime's own
//! `heimdallPanel.apply('revision', {rev, content_rev, state})` must move the box and the tour for a newer revision
//! (also with the box focused), leave them for a stale one, and return false for another `content_rev` (the caller
//! reloads). No real input is made. Nothing is sent on to Heimdall; the page file and `panel.json` must be
//! byte-identical afterwards. Exit 0 all passed, 1 a check failed, 2 bad arguments, 3 timeout (25 s).

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{msg_send, MainThreadMarker};
use objc2_app_kit::NSView;
use serde_json::Value;

use super::look::{cgr, ns};
use super::panel::IslandPanel;
use super::sys;
use super::viewer::{viewer_read_scope, FileViewer, FlippedView};
use crate::model::geometry::{Rect, Size};

pub fn run(page: &str) -> ! {
    if std::env::var_os(PANEL_INPUT).is_some() {
        panel_mode(page);
    }
    let page = page.to_owned();
    println!("scope {}", viewer_read_scope(std::path::Path::new(&page)).display());
    mount(&page, |v, keep| {
        let tries = Rc::new(Cell::new(0u32));
        poll(v, tries, keep);
    })
}

type Keep = Rc<RefCell<Option<(Retained<IslandPanel>, Retained<FlippedView>, Rc<FileViewer>)>>>;

/// The viewer of `page` in an island panel that is never ordered in, at the size its island would take; `then` runs
/// once it is built (the page may still be loading).
fn mount(page: &str, then: impl FnOnce(Rc<FileViewer>, Keep) + 'static) -> ! {
    let mtm = MainThreadMarker::new().expect("main thread");
    let panel = IslandPanel::make(mtm);
    panel.setFrame_display(cgr(Rect::new(0.0, 0.0, 900.0, 700.0)), false);
    let host = FlippedView::new(cgr(Rect::new(0.0, 0.0, 900.0, 700.0)));
    panel.setContentView(Some(&host));
    let page = page.to_owned();
    sys::soon(move || {
        let v = FileViewer::new(&page, vec![]);
        let size = v.island_size(Size::new(1728.0, 1117.0));
        let body = FileViewer::body_rect(size);
        let root = v.make_view(body.size());
        root.setFrame(cgr(Rect::new(8.0, 8.0, body.w, body.h)));
        host.addSubview(&root);
        root.layoutSubtreeIfNeeded();
        v.layout(body.size());
        let keep = Rc::new(RefCell::new(Some((panel, host, v.clone()))));
        then(v, keep);
    });
    objc2_app_kit::NSApplication::sharedApplication(mtm).run();
    std::process::exit(1)
}

fn poll(v: Rc<FileViewer>, tries: Rc<Cell<u32>>, keep: Keep) {
    sys::after(0.5, move || {
        tries.set(tries.get() + 1);
        if tries.get() > 30 {
            println!("FAIL the page never answered");
            std::process::exit(1);
        }
        let Some(web) = v.web_view() else { return poll(v, tries, keep) };
        let (v2, t2, k2) = (v.clone(), tries.clone(), keep.clone());
        eval_string(&web, "window.probe || ''", move |s| {
            if s.is_empty() {
                return poll(v2.clone(), t2.clone(), k2.clone());
            }
            println!("probe {s}");
            std::process::exit(0);
        });
    });
}

fn eval_string(w: &NSView, js: &str, done: impl Fn(String) + 'static) {
    let block = block2::RcBlock::new(move |v: *mut AnyObject, _e: *mut AnyObject| {
        let s = if v.is_null() {
            String::new()
        } else {
            unsafe {
                let is_str: bool = msg_send![&*v, isKindOfClass: objc2::class!(NSString)];
                if is_str { (*(v as *const objc2_foundation::NSString)).to_string() } else { String::new() }
            }
        };
        done(s);
    });
    unsafe {
        let _: () = msg_send![w, evaluateJavaScript: &*ns(js), completionHandler: &*block];
    }
}

// MARK: Panel mode (lab only; `--features lab`)

const PANEL_INPUT: &str = "FLOATING_ISLANDS_PROBE_PANEL_INPUT";
const PANEL_CHECKED: &str = "FLOATING_ISLANDS_PROBE_PANEL_CHECKED";
const PANEL_REV: &str = "FLOATING_ISLANDS_PROBE_PANEL_REV";
const PANEL_PNG: &str = "FLOATING_ISLANDS_PROBE_PANEL_PNG";
/// The production viewer's panel store (`viewer::build_web`): a page under it gets scripts only as `<id>/<id>.html`.
const PANEL_ROOT: &str = "FLOATING_ISLANDS_PANEL_ROOT";
const TIMEOUT_S: f64 = 25.0;

struct Spec {
    page: PathBuf,
    id: String,
    key: String,
    checked: bool,
    rev: u64,
    png: Option<PathBuf>,
    page_bytes: Vec<u8>,
    json_path: PathBuf,
    json_bytes: Vec<u8>,
}

fn bad(why: String) -> ! {
    println!("FAIL arguments: {why}");
    std::process::exit(2)
}

/// A key the probe will put in its own fixed script, as a JSON string: plain characters only.
fn plain_key(k: &str) -> bool {
    !k.is_empty() && k.len() <= 64 && k.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn spec(page: &str) -> Spec {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let key = env(PANEL_INPUT).unwrap_or_default();
    if !plain_key(&key) { bad(format!("{PANEL_INPUT} must be 1-64 of [A-Za-z0-9_.-]")) }
    let checked = match env(PANEL_CHECKED).as_deref() {
        Some("true") => true,
        Some("false") => false,
        _ => bad(format!("{PANEL_CHECKED} must be true or false")),
    };
    let rev = env(PANEL_REV).and_then(|r| r.parse::<u64>().ok()).unwrap_or_else(|| bad(format!("{PANEL_REV} must be a whole number")));
    let png = env(PANEL_PNG).map(PathBuf::from);
    if png.as_ref().is_some_and(|p| !p.is_absolute() || p.extension().is_none_or(|e| e != "png")) {
        bad(format!("{PANEL_PNG} must be an absolute .png path"))
    }
    // Isolated data only: the viewer's zoom memory lives under the data folder.
    if env("FLOATING_ISLANDS_DIR").is_none() { bad("FLOATING_ISLANDS_DIR must name a lab folder".into()) }
    let store = env(PANEL_ROOT).map(PathBuf::from).unwrap_or_else(|| bad(format!("{PANEL_ROOT} must name the lab's panels folder")));
    let real = Path::new(page).canonicalize().unwrap_or_else(|e| bad(format!("page {page}: {e}")));
    let store = store.canonicalize().unwrap_or_else(|e| bad(format!("{PANEL_ROOT}: {e}")));
    let folder = real.parent().unwrap_or_else(|| bad("page has no folder".into()));
    let id = folder.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_owned();
    if folder.parent() != Some(store.as_path()) || real.file_stem().and_then(|s| s.to_str()) != Some(id.as_str())
        || real.extension().is_none_or(|e| e != "html") {
        bad(format!("page must be {}/<id>/<id>.html (the viewer gives scripts to no other panel page)", store.display()))
    }
    let page_bytes = std::fs::read(&real).unwrap_or_else(|e| bad(format!("page: {e}")));
    let json_path = folder.join("panel.json");
    let json_bytes = std::fs::read(&json_path).unwrap_or_else(|e| bad(format!("{}: {e}", json_path.display())));
    Spec { page: real, id, key, checked, rev, png, page_bytes, json_path, json_bytes }
}

/// FNV-1a 64, to name the bytes checked in the output.
fn fnv(b: &[u8]) -> u64 {
    b.iter().fold(0xcbf29ce484222325u64, |h, &x| (h ^ x as u64).wrapping_mul(0x100000001b3))
}

thread_local! {
    static STAGE: Cell<&'static str> = const { Cell::new("start") };
    static FAILED: Cell<u32> = const { Cell::new(0) };
}

fn stage(s: &'static str) { STAGE.with(|c| c.set(s)) }

fn check(name: &str, ok: bool, detail: impl std::fmt::Display) {
    if !ok { FAILED.with(|f| f.set(f.get() + 1)) }
    println!("check {} {name} {detail}", if ok { "ok  " } else { "FAIL" });
}

type Reports = Rc<RefCell<Vec<(String, Value, Option<String>)>>>;

fn panel_mode(page: &str) -> ! {
    let s = Rc::new(spec(page));
    println!("panel page {} id {} bytes {} fnv {:016x}", s.page.display(), s.id, s.page_bytes.len(), fnv(&s.page_bytes));
    let stored: Value = serde_json::from_slice(&s.json_bytes).unwrap_or(Value::Null);
    check("panel.json rev", stored["rev"].as_u64() == Some(s.rev), format!("want {} got {}", s.rev, stored["rev"]));
    let set = &stored["state"][&s.key];
    check("panel.json state", set.is_null() || set.is_boolean(), format!("{}={set}", s.key));
    check("panel.json value", set.as_bool().unwrap_or(false) == s.checked,
        format!("{}={} ({}) want {}", s.key, set, if set.is_null() { "unset, so false" } else { "set" }, s.checked));
    sys::after(TIMEOUT_S, || {
        println!("FAIL timeout at {}", STAGE.with(Cell::get));
        std::process::exit(3)
    });
    let path = s.page.to_string_lossy().into_owned();
    mount(&path, move |v, keep| {
        // The island's transport boundary: what `FileViewer::report` hands the island host, after its own checks.
        let reports: Reports = Rc::new(RefCell::new(vec![]));
        let r = reports.clone();
        v.set_on_report(Rc::new(move |action, value, label| {
            r.borrow_mut().push((action, value, label));
            true
        }));
        stage("load");
        wait_loaded(v, s, reports, keep, 0);
    })
}

fn wait_loaded(v: Rc<FileViewer>, s: Rc<Spec>, reports: Reports, keep: Keep, n: u32) {
    sys::after(0.25, move || {
        let Some(web) = v.web_view() else { return wait_loaded(v, s, reports, keep, n + 1) };
        let (v2, s2, r2, k2) = (v.clone(), s.clone(), reports.clone(), keep.clone());
        eval_string(&web, "document.readyState==='complete'&&!!window.heimdallPanel?'yes':''", move |ready| {
            let (v, s, r, k) = (v2.clone(), s2.clone(), r2.clone(), k2.clone());
            if ready.is_empty() { return wait_loaded(v, s, r, k, n + 1) }
            // The load script posts its report just after `load`.
            sys::after(0.5, move || inspect(v, s, r, k));
        });
    });
}

/// The fixed read of the page: the checkbox for `key`, the Save buttons, the runtime's id and revision, overflow.
fn read_js(key: &str) -> String {
    let k = serde_json::to_string(key).unwrap_or_default();
    format!(r#"(()=>{{const k={k};const P=window.heimdallPanel||null;
const box=r=>({{x:r.left,y:r.top,w:r.width,h:r.height}});
const boxes=[...document.querySelectorAll('[data-heimdall-input]')].filter(e=>e.getAttribute('data-heimdall-input')===k).map(e=>({{tag:e.tagName,type:e.type||'',checked:!!e.checked,disabled:!!e.disabled,label:((e.closest('label')||{{}}).textContent||'').trim().slice(0,80),rect:box(e.getBoundingClientRect())}}));
const saves=[...document.querySelectorAll('button[data-heimdall-action]')].filter(b=>b.getAttribute('data-heimdall-action')==='save').map(b=>({{text:(b.textContent||'').trim(),disabled:!!b.disabled,rect:box(b.getBoundingClientRect())}}));
const de=document.documentElement,iw=window.innerWidth;
const over=[...document.body.querySelectorAll('*')].filter(e=>{{const r=e.getBoundingClientRect();return r.width>0&&(r.right>iw+1||r.left<-1)}}).slice(0,5).map(e=>e.tagName+(e.id?'#'+e.id:''));
const vis=c=>[...document.querySelectorAll('.'+c)].filter(e=>getComputedStyle(e).display!=='none'&&e.getClientRects().length>0).length;
return JSON.stringify({{panel:P&&{{id:P.id,rev:P.rev,content_rev:P.content_rev,state:P.state?P.state[k]:undefined}},bridge:typeof(window.heimdall&&window.heimdall.send)==='function',boxes,saves,sw:de.scrollWidth,cw:de.clientWidth,iw,over,mus:vis('mus'),out:vis('out')}})}})()"#)
}

fn visible(r: &Value) -> bool {
    r["w"].as_f64().unwrap_or(0.0) > 0.0 && r["h"].as_f64().unwrap_or(0.0) > 0.0
}

fn inspect(v: Rc<FileViewer>, s: Rc<Spec>, reports: Reports, keep: Keep) {
    stage("inspect");
    let Some(web) = v.web_view() else { check("web view", false, "gone"); finish(&s, keep) };
    let o = v.load_outcome();
    check("load report", o.as_ref().is_some_and(|o| o.ok && o.kind == "html" && o.failed.is_empty() && o.js_errors == 0), format!("{o:?}"));
    let (v2, s2, w2) = (v.clone(), s.clone(), web.clone());
    eval_string(&web, &read_js(&s.key), move |raw| {
        let d: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
        println!("dom {raw}");
        let s = s2.clone();
        check("panel runtime", d["panel"]["id"].as_str() == Some(s.id.as_str()) && d["panel"]["rev"].as_u64() == Some(s.rev),
            format!("id {} rev {} want {} {}", d["panel"]["id"], d["panel"]["rev"], s.id, s.rev));
        check("bridge", d["bridge"] == true, "window.heimdall.send");
        let boxes = d["boxes"].as_array().cloned().unwrap_or_default();
        let b = boxes.first().cloned().unwrap_or(Value::Null);
        check("checkbox", boxes.len() == 1 && b["tag"] == "INPUT" && b["type"] == "checkbox" && b["disabled"] == false && visible(&b["rect"]),
            format!("{} match(es) for data-heimdall-input={}: {b}", boxes.len(), s.key));
        check("checkbox checked", boxes.len() == 1 && b["checked"].as_bool() == Some(s.checked), format!("want {} got {}", s.checked, b["checked"]));
        let rs = &d["panel"]["state"];
        check("runtime state", (rs.is_null() || rs.is_boolean()) && rs.as_bool().unwrap_or(false) == s.checked,
            format!("{}={}{}", s.key, rs, if rs.is_null() { " (unset, so false)" } else { "" }));
        check("tour", tour_ok(&d, s.checked), format!("museum stops {} outdoor stops {} for museum={}", d["mus"], d["out"], s.checked));
        let saves = d["saves"].as_array().cloned().unwrap_or_default();
        let sv = saves.first().cloned().unwrap_or(Value::Null);
        check("Save button", saves.len() == 1 && sv["text"] == "Save" && sv["disabled"] == false && visible(&sv["rect"]), format!("{} button(s): {sv}", saves.len()));
        let (sw, cw) = (d["sw"].as_f64().unwrap_or(f64::MAX), d["cw"].as_f64().unwrap_or(0.0));
        check("no overflow", sw <= cw + 0.5 && d["over"].as_array().is_some_and(Vec::is_empty), format!("scrollWidth {sw} clientWidth {cw} past the edge {}", d["over"]));
        check("nothing sent on load", reports.borrow().is_empty(), format!("{} message(s)", reports.borrow().len()));
        let (v3, s3, r3, k3, w3) = (v2.clone(), s.clone(), reports.clone(), keep.clone(), w2.clone());
        snapshot(&w2, s.png.clone(), move || scripted(v3.clone(), s3.clone(), r3.clone(), k3.clone(), w3.clone(), boxes.len() == 1));
    });
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGImageRetain(img: super::draw::Ref) -> super::draw::Ref;
}

/// WebKit's own snapshot of the page as shown, written as a PNG.
fn snapshot(web: &NSView, png: Option<PathBuf>, then: impl Fn() + 'static) {
    let Some(png) = png else { return then() };
    stage("snapshot");
    let cfg: Retained<AnyObject> = unsafe { msg_send![objc2::class!(WKSnapshotConfiguration), new] };
    unsafe {
        let _: () = msg_send![&*cfg, setRect: web.bounds()];
    }
    let block = block2::RcBlock::new(move |img: *mut objc2_app_kit::NSImage, _e: *mut AnyObject| {
        let image = (!img.is_null()).then(|| unsafe {
            let cg: *mut objc2_core_graphics::CGImage = msg_send![&*img, CGImageForProposedRect: std::ptr::null_mut::<objc2_core_foundation::CGRect>(), context: std::ptr::null::<AnyObject>(), hints: std::ptr::null::<AnyObject>()];
            if cg.is_null() { None } else { super::draw::Cf::new(CGImageRetain(cg as super::draw::Ref)).map(super::draw::Image) }
        }).flatten();
        let wrote = image.as_ref().is_some_and(|i| png.parent().is_some_and(|d| std::fs::create_dir_all(d).is_ok()) && super::draw::write_png(i, &png));
        let dims = image.as_ref().map(|i| format!("{}x{}", i.width(), i.height())).unwrap_or_else(|| "none".into());
        check("png", wrote, format!("{} {dims}", png.display()));
        then();
    });
    unsafe {
        let _: () = msg_send![web, takeSnapshotWithConfiguration: &*cfg, completionHandler: &*block];
    }
}

/// Scripted clicks on the checkbox and on Save: the runtime posts only for trusted events, so nothing may reach the
/// report handler and the runtime's state must stay; the click itself must have reached the DOM, or the check proves
/// nothing. The second click puts the box back.
fn scripted(v: Rc<FileViewer>, s: Rc<Spec>, reports: Reports, keep: Keep, web: Retained<NSView>, one: bool) {
    if !one { check("scripted click", false, "no single checkbox to click"); finish(&s, keep) }
    stage("scripted click");
    let k = serde_json::to_string(&s.key).unwrap_or_default();
    let js = format!(r#"(()=>{{const k={k};const m=[...document.querySelectorAll('[data-heimdall-input]')].filter(e=>e.getAttribute('data-heimdall-input')===k);
const sv=[...document.querySelectorAll('button[data-heimdall-action]')].filter(b=>b.getAttribute('data-heimdall-action')==='save');
if(m.length!==1||sv.length!==1)return '';const P=window.heimdallPanel,n=x=>x===undefined?null:x,before=n(P.state[k]),r=P.rev;
m[0].click();const flipped=m[0].checked,during=n(P.state[k]);m[0].click();sv[0].click();
return JSON.stringify({{before,flipped,during,after:n(P.state[k]),box:m[0].checked,busy:sv[0].hasAttribute('data-busy'),rev_kept:P.rev===r}})}})()"#);
    let (s2, w2) = (s.clone(), web.clone());
    eval_string(&web, &js, move |raw| {
        println!("scripted {raw}");
        let d: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
        let s = s2.clone();
        check("scripted click reached the DOM", d["flipped"].as_bool() == Some(!s.checked), format!("box went {} want {}", d["flipped"], !s.checked));
        check("scripted click left runtime state", d["during"] == d["before"] && d["after"] == d["before"] && d["rev_kept"] == true,
            format!("before {} during {} after {}", d["before"], d["during"], d["after"]));
        check("box back after second click", d["box"].as_bool() == Some(s.checked), format!("got {}", d["box"]));
        check("scripted Save not taken", d["busy"] == false, "no data-busy");
        let (v, r, k, w) = (v.clone(), reports.clone(), keep.clone(), w2.clone());
        // Anything the runtime posted would have reached the handler by now.
        sys::after(0.6, move || {
            let got = r.borrow().clone();
            for (a, val, l) in &got { println!("sent {a} {val} label {l:?}") }
            check("scripted clicks sent nothing", got.is_empty(), format!("{} message(s)", got.len()));
            revisions(v, s, r, k, w);
        });
    });
}

/// The runtime's own `apply('revision', {rev, content_rev, state})`, as the phone and the Mac call it: a newer
/// revision moves the box and the tour (unfocused, then with the box focused), an older one changes nothing, and one
/// whose `content_rev` differs is refused (false: the caller reloads the page) and changes nothing.
fn revisions(_v: Rc<FileViewer>, s: Rc<Spec>, reports: Reports, keep: Keep, web: Retained<NSView>) {
    stage("revisions");
    let k = serde_json::to_string(&s.key).unwrap_or_default();
    let js = format!(r#"(()=>{{const k={k},want={want};const P=window.heimdallPanel;
const el=[...document.querySelectorAll('[data-heimdall-input]')].find(e=>e.getAttribute('data-heimdall-input')===k);if(!el||!P)return '';
const vis=c=>[...document.querySelectorAll('.'+c)].filter(e=>getComputedStyle(e).display!=='none'&&e.getClientRects().length>0).length;
const n=x=>x===undefined?null:x;
const snap=(name,r)=>({{name,ret:n(r),rev:P.rev,box:el.checked,state:n(P.state[k]),focused:document.activeElement===el,mus:vis('mus'),out:vis('out')}});
const st=v=>Object.assign({{}},P.state,{{[k]:v}});const r0=P.rev,c0=P.content_rev,steps=[];
steps.push(snap('newer',P.apply('revision',{{rev:r0+1,content_rev:c0,state:st(!want)}})));
el.focus();steps.push(snap('newer focused',P.apply('revision',{{rev:r0+2,content_rev:c0,state:st(want)}})));el.blur();
steps.push(snap('stale',P.apply('revision',{{rev:r0+1,content_rev:c0,state:st(!want)}})));
steps.push(snap('other content',P.apply('revision',{{rev:r0+3,content_rev:c0+1,state:st(!want)}})));
return JSON.stringify({{r0,c0:n(c0),steps}})}})()"#, want = s.checked);
    let s2 = s.clone();
    eval_string(&web, &js, move |raw| {
        println!("revisions {raw}");
        let d: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
        let s = s2.clone();
        let (r0, c0) = (d["r0"].as_u64(), d["c0"].as_u64());
        check("runtime revision", r0 == Some(s.rev) && c0.is_some(), format!("rev {} content_rev {}", d["r0"], d["c0"]));
        let r0 = r0.unwrap_or(s.rev);
        let steps = d["steps"].as_array().cloned().unwrap_or_default();
        let step = |i: usize| steps.get(i).cloned().unwrap_or(Value::Null);
        // (step, returned, revision after, museum after); `None` for a return the contract leaves open.
        let want = [(0, Some(true), r0 + 1, !s.checked), (1, Some(true), r0 + 2, s.checked), (2, None, r0 + 2, s.checked), (3, Some(false), r0 + 2, s.checked)];
        for (i, ret, rev, on) in want {
            let t = step(i);
            let name = t["name"].as_str().unwrap_or("missing").to_owned();
            if i == 1 { check("revision newer focused: box had focus", t["focused"] == true, format!("focused {}", t["focused"])) }
            check(&format!("revision {name}"),
                ret.is_none_or(|r| t["ret"].as_bool() == Some(r)) && t["rev"].as_u64() == Some(rev)
                    && t["box"].as_bool() == Some(on) && t["state"].as_bool().unwrap_or(false) == on,
                format!("returned {} rev {} box {} state {}; want {} rev {rev} box {on}",
                    t["ret"], t["rev"], t["box"], t["state"], ret.map_or("any".into(), |r| r.to_string())));
            check(&format!("tour after {name}"), tour_ok(&t, on), format!("museum stops {} outdoor stops {} for museum={on}", t["mus"], t["out"]));
        }
        let got = reports.borrow().clone();
        for (a, val, l) in &got { println!("sent {a} {val} label {l:?}") }
        check("revisions sent nothing", got.is_empty(), format!("{} message(s)", got.len()));
        finish(&s, keep.clone());
    });
}

/// The itinerary the page shows: `.mus` stops only when the museum is in, `.out` stops only when it is not.
fn tour_ok(d: &Value, on: bool) -> bool {
    let (mus, out) = (d["mus"].as_u64().unwrap_or(0), d["out"].as_u64().unwrap_or(0));
    if on { mus > 0 && out == 0 } else { mus == 0 && out > 0 }
}

fn finish(s: &Spec, keep: Keep) -> ! {
    stage("finish");
    let page = std::fs::read(&s.page).unwrap_or_default();
    let stored = std::fs::read(&s.json_path).unwrap_or_default();
    check("page unmodified", page == s.page_bytes, format!("fnv {:016x}", fnv(&page)));
    check("panel.json unmodified", stored == s.json_bytes, s.json_path.display());
    drop(keep);
    let failed = FAILED.with(Cell::get);
    println!("{} panel probe: {failed} check(s) failed", if failed == 0 { "PASS" } else { "FAIL" });
    std::process::exit(if failed == 0 { 0 } else { 1 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_plain_keys_reach_the_probe_script() {
        for ok in ["museum", "day-2", "a.b_c"] { assert!(plain_key(ok), "{ok}") }
        for no in ["", "a'b", "a\"b", "a b", "</script>", "x;alert(1)", &"k".repeat(65)] { assert!(!plain_key(no), "{no}") }
    }

    #[test]
    fn the_tour_shows_one_itinerary_for_the_state() {
        assert!(tour_ok(&json!({"mus": 4, "out": 0}), true) && tour_ok(&json!({"mus": 0, "out": 5}), false));
        assert!(!tour_ok(&json!({"mus": 4, "out": 5}), true) && !tour_ok(&json!({"mus": 0, "out": 0}), false));
        assert!(!tour_ok(&json!({"mus": 0, "out": 5}), true) && !tour_ok(&Value::Null, false));
    }

    #[test]
    fn read_script_embeds_the_key_as_a_json_string() {
        assert!(read_js("museum").starts_with(r#"(()=>{const k="museum";"#));
    }
}
