//! The viewer's load report (night 1120): what a viewer island actually showed, so Heimdall's `islands_view` answers
//! "loaded" only when the helper says so. The helper alone writes `<root>/viewer-loaded/<id>.json` (atomically, in a
//! folder of its own so no island watch wakes): the island's `updated` stamp it loaded, ok, the kind, up to five
//! resources that failed, the page's script errors, and when. Heimdall reads it (`app::islands::tools::view`).

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::viewer_kind::ViewerKind;
use super::{IslandFile, Json, Paths};

/// At most this many failed resources are kept (the answer names a few, never a wall).
pub const MAX_FAILED: usize = 5;

/// The script message handler the load script posts to (beside the report bridge's `heimdall`).
pub const HANDLER: &str = "heimdallLoad";

/// Injected before a page's own scripts: resource errors (img, audio, video, source, script, link) caught in the
/// capture phase, script errors counted, and one report posted shortly after `load`. A resource that fails later is
/// posted again (until five are known); later script errors are not (a page throwing in a timer writes nothing).
pub const LOAD_SCRIPT: &str = r#"(()=>{const failed=[];let js=0,sent=false;
const post=()=>{try{window.webkit.messageHandlers.heimdallLoad.postMessage(JSON.stringify({failed,js_errors:js}))}catch(e){}};
const add=u=>{u=String(u||'');if(!u||failed.includes(u)||failed.length>=5)return;failed.push(u);if(sent)post()};
window.addEventListener('error',e=>{const t=e.target;if(t&&t!==window&&t.tagName){add(t.currentSrc||t.src||t.href||(t.getAttribute&&(t.getAttribute('src')||t.getAttribute('href'))))}else if(!sent){js++}},true);
window.addEventListener('unhandledrejection',()=>{if(!sent)js++});
window.addEventListener('load',()=>setTimeout(()=>{sent=true;post()},0),{once:true});})();"#;

/// What the viewer showed.
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub ok: bool,
    pub kind: String,
    pub failed: Vec<String>,
    pub js_errors: u64,
    /// The page loaded but has nothing to see, and why (`viewer_paint`, bug note 2026-12-15T00-36-27); `ok` is false.
    pub blank: Option<String>,
    /// What WebKit drew, read from a snapshot: `Some(false)` a solid fill; `None` not read.
    pub painted: Option<bool>,
    /// A page whose paint is not judged yet: its report waits (a load alone is not "loaded").
    pub awaiting_paint: bool,
}

impl Outcome {
    pub fn new(ok: bool, kind: &ViewerKind) -> Outcome {
        Outcome { ok, kind: kind_name(kind).into(), failed: vec![], js_errors: 0, blank: None, painted: None, awaiting_paint: false }
    }

    /// A failed resource, once, up to `MAX_FAILED`.
    pub fn add_failed(&mut self, url: &str) {
        let url = url.trim();
        if !url.is_empty() && self.failed.len() < MAX_FAILED && !self.failed.iter().any(|f| f == url) {
            self.failed.push(url.to_owned());
        }
    }

    /// The load script's message (`{"failed": [...], "js_errors": n}`, as JSON text or an object) folded in.
    pub fn add_script_report(&mut self, body: &Value) {
        let v = match body {
            Value::String(s) => serde_json::from_str::<Value>(s).unwrap_or(Value::Null),
            v => v.clone(),
        };
        for u in v.get("failed").and_then(Value::as_array).into_iter().flatten() {
            if let Some(u) = u.as_str() {
                self.add_failed(u);
            }
        }
        if let Some(n) = v.get("js_errors").and_then(Value::as_u64) {
            self.js_errors = self.js_errors.max(n);
        }
    }
}

/// Navigation errors that are no failed load: a cancelled load (`NSURLErrorCancelled`, -999) and one the viewer's
/// own policy refused (`WebKitErrorFrameLoadInterruptedByPolicyChange`, 102: the page's own reload, a web link).
pub fn navigation_error_ignored(code: isize) -> bool {
    code == -999 || code == 102
}

pub fn kind_name(k: &ViewerKind) -> &'static str {
    match k {
        ViewerKind::Markdown => "markdown",
        ViewerKind::Text(_) => "text",
        ViewerKind::Image => "image",
        ViewerKind::Pdf => "pdf",
        ViewerKind::Audio => "audio",
        ViewerKind::Video => "video",
        ViewerKind::Html => "html",
        ViewerKind::Other => "quicklook",
        ViewerKind::Missing => "missing",
    }
}

/// `<root>/viewer-loaded/<id>.json`.
pub fn path(id: &str) -> PathBuf {
    Paths::root().join("viewer-loaded").join(format!("{}.json", Paths::safe_id(id)))
}

// ---- night1201 viewer: seen on screen (bug note 2026-11-30T18-23-55) ----
// Toby, 30 Nov 18:23, after islands_view answered "Showing 'Trichopartner CV': loaded." while the viewer sat closed:
// "No, it's not fucking open on my screen." A page that loaded proves nothing about the screen: the report now also
// says whether the viewer's window is really there to see, and if not, why.

/// What the helper knows about a viewer island's window when it reports (`mac::island::Ctl::viewer_seen`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Seen {
    /// A lab render: windows are built but never put on screen.
    pub offscreen: bool,
    /// The displays are awake and the session is unlocked.
    pub displays_awake: bool,
    /// Laid out on a display.
    pub placed: bool,
    /// Open (the viewer itself), not a closed pill.
    pub expanded: bool,
    /// Every island is hidden and this one is not up for news.
    pub all_hidden: bool,
    /// Shrinking away or being removed.
    pub leaving: bool,
    /// Its window is ordered in (`NSWindow.isVisible`).
    pub window_shown: bool,
    /// Its window's alpha.
    pub alpha: f64,
    /// Its shape's size on screen, points.
    pub width: f64,
    pub height: f64,
    /// A closed pill's height: an open viewer is taller.
    pub pill_height: f64,
    /// Its window lies on the display the islands use now (the pointer's, or the one Islands Display names).
    pub on_active_display: bool,
    /// macOS says no part of its window can be seen (`NSWindowOcclusionStateVisible` unset).
    pub occluded: bool,
}

/// Why the viewer cannot be seen, in plain words; `None` when it is open on screen, in front, at its size.
pub fn not_seen(s: &Seen) -> Option<&'static str> {
    Some(if s.offscreen {
        "a lab render, whose windows never go on screen"
    } else if !s.displays_awake {
        "the displays are asleep or the Mac is locked"
    } else if !s.placed {
        "it has not been laid out on a display yet"
    } else if !s.expanded {
        "it is closed to a pill"
    } else if s.all_hidden {
        "every island is hidden"
    } else if s.leaving {
        "it is leaving the screen"
    } else if !s.window_shown {
        "its window is not on screen"
    } else if s.width < 1.0 || s.height < 1.0 {
        "its window has no size"
    } else if s.height <= s.pill_height + 1.0 {
        "it is still a pill, not opened to its page"
    } else if s.alpha < 0.05 {
        "its window is transparent"
    } else if !s.on_active_display {
        "it is on another display than the one in use"
    } else if s.occluded {
        "macOS reports its window cannot be seen"
    } else {
        return None;
    })
}

/// The report: `kept` when an earlier version stays on screen behind the "updated" mark (night 1116); `visible` and,
/// when it is not, `why` (`not_seen`).
pub fn report(updated: Option<f64>, o: &Outcome, kept: bool, seen: Option<&str>, at: f64) -> Json {
    let mut j = Json::new();
    j.insert("updated".into(), updated.map(Value::from).unwrap_or(Value::Null));
    j.insert("ok".into(), Value::Bool(o.ok));
    j.insert("kind".into(), Value::from(o.kind.clone()));
    j.insert("failed".into(), Value::from(o.failed.clone()));
    j.insert("js_errors".into(), Value::from(o.js_errors));
    if let Some(why) = &o.blank {
        j.insert("blank".into(), Value::from(why.clone()));
    }
    if let Some(p) = o.painted {
        j.insert("painted".into(), Value::Bool(p));
    }
    if kept {
        j.insert("kept".into(), Value::Bool(true));
    }
    j.insert("visible".into(), Value::Bool(seen.is_none()));
    if let Some(why) = seen {
        j.insert("why".into(), Value::from(why));
    }
    j.insert("at".into(), Value::from(at));
    j
}
// ---- end night1201 viewer ----

pub fn write_to(path: &Path, report: &Json) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    IslandFile::write_atomic(report, path)
}

/// Writes island `id`'s report; a failure is logged, never fatal.
pub fn write(id: &str, updated: Option<f64>, o: &Outcome, kept: bool, seen: Option<&str>) {
    if let Err(e) = write_to(&path(id), &report(updated, o, kept, seen, super::time::now())) {
        eprintln!("viewer: load report for {id} not written: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn failures_are_kept_once_and_at_most_five() {
        let mut o = Outcome::new(true, &ViewerKind::Html);
        for u in ["a.mp3", "a.mp3", " ", "b.png", "c", "d", "e", "f"] {
            o.add_failed(u);
        }
        assert_eq!(o.failed, ["a.mp3", "b.png", "c", "d", "e"]);
    }

    #[test]
    fn the_script_report_folds_in_as_text_or_object() {
        let mut o = Outcome::new(true, &ViewerKind::Html);
        o.add_script_report(&json!(r#"{"failed":["file:///x/a.mp3"],"js_errors":2}"#));
        o.add_script_report(&json!({"failed": ["file:///x/a.mp3", "file:///x/b.png"], "js_errors": 1}));
        o.add_script_report(&json!("not json"));
        assert_eq!((o.failed.len(), o.js_errors), (2, 2));
    }

    #[test]
    fn the_report_is_written_atomically_with_every_field() {
        let d = std::env::temp_dir().join(format!("vl-{}", std::process::id()));
        let p = d.join("viewer-loaded").join("view-notes.md.json");
        let mut o = Outcome::new(true, &ViewerKind::Html);
        o.add_failed("file:///x/a.mp3");
        write_to(&p, &report(Some(1763600000.1), &o, false, None, 5.5)).unwrap();
        let v: Value = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
        assert_eq!(v, json!({"updated": 1763600000.1, "ok": true, "kind": "html", "failed": ["file:///x/a.mp3"], "js_errors": 0, "visible": true, "at": 5.5}));
        assert!(std::fs::read_dir(p.parent().unwrap()).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().ends_with(".tmp")));
        write_to(&p, &report(None, &Outcome::new(false, &ViewerKind::Pdf), true, Some("it is closed to a pill"), 6.0)).unwrap();
        let v: Value = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
        assert_eq!((v["updated"].clone(), v["ok"].clone(), v["kept"].clone()), (Value::Null, json!(false), json!(true)));
        assert_eq!((v["visible"].clone(), v["why"].clone()), (json!(false), json!("it is closed to a pill")));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Bug note 2026-12-15T00-36-27: a blank page's report says so, with why and what WebKit drew.
    #[test]
    fn a_blank_page_is_reported_not_ok_with_its_reason_and_paint() {
        let mut o = Outcome::new(false, &ViewerKind::Html);
        o.blank = Some(crate::model::viewer_paint::BLANK_SCRIPTED.into());
        o.painted = Some(false);
        let j = report(Some(2.0), &o, false, None, 3.0);
        assert_eq!(j["ok"], json!(false));
        assert_eq!(j["blank"], json!(crate::model::viewer_paint::BLANK_SCRIPTED));
        assert_eq!(j["painted"], json!(false));
        let mut d = Outcome::new(true, &ViewerKind::Html);
        d.painted = Some(true);
        let j = report(None, &d, false, None, 3.0);
        assert_eq!((j.get("blank"), j["painted"].clone()), (None, json!(true)));
    }

    #[test]
    fn the_script_catches_resources_in_the_capture_phase_and_posts_after_load() {
        assert!(LOAD_SCRIPT.contains(&format!("messageHandlers.{HANDLER}.postMessage")));
        assert!(LOAD_SCRIPT.contains("addEventListener('error'") && LOAD_SCRIPT.contains("},true);"), "capture phase");
        assert!(LOAD_SCRIPT.contains("addEventListener('load'"));
        assert!(LOAD_SCRIPT.contains("failed.length>=5"));
    }

    #[test]
    fn refused_and_cancelled_navigations_are_no_failure() {
        assert!(navigation_error_ignored(-999) && navigation_error_ignored(102));
        assert!(!navigation_error_ignored(-1100), "file does not exist");
    }

    #[test]
    fn kinds_have_short_names() {
        assert_eq!(kind_name(&ViewerKind::Text(Some("rs".into()))), "text");
        assert_eq!(kind_name(&ViewerKind::Other), "quicklook");
    }

    // ---- night1201 viewer ----
    fn seen() -> Seen {
        Seen {
            offscreen: false,
            displays_awake: true,
            placed: true,
            expanded: true,
            all_hidden: false,
            leaving: false,
            window_shown: true,
            alpha: 1.0,
            width: 720.0,
            height: 560.0,
            pill_height: 36.0,
            on_active_display: true,
            occluded: false,
        }
    }

    /// Bug note 2026-11-30T18-23-55: only an open viewer whose window is on screen, in use, at its size counts as seen;
    /// every other case names its reason.
    #[test]
    fn a_viewer_is_seen_only_open_on_screen_in_front_at_its_size() {
        assert_eq!(not_seen(&seen()), None);
        let cases: [(fn(&mut Seen), &str); 12] = [
            (|s| s.offscreen = true, "a lab render, whose windows never go on screen"),
            (|s| s.displays_awake = false, "the displays are asleep or the Mac is locked"),
            (|s| s.placed = false, "it has not been laid out on a display yet"),
            (|s| s.expanded = false, "it is closed to a pill"),
            (|s| s.all_hidden = true, "every island is hidden"),
            (|s| s.leaving = true, "it is leaving the screen"),
            (|s| s.window_shown = false, "its window is not on screen"),
            (|s| s.width = 0.0, "its window has no size"),
            (|s| s.height = 36.0, "it is still a pill, not opened to its page"),
            (|s| s.alpha = 0.0, "its window is transparent"),
            (|s| s.on_active_display = false, "it is on another display than the one in use"),
            (|s| s.occluded = true, "macOS reports its window cannot be seen"),
        ];
        for (change, why) in cases {
            let mut s = seen();
            change(&mut s);
            assert_eq!(not_seen(&s), Some(why));
        }
    }
    // ---- end night1201 viewer ----
}
