//! Night1201 viewer check (bug note 2026-11-30T18-23-55; Toby, 30 Nov 18:23: "No, it's not fucking open on my
//! screen."): what `islands_view` writes opens the viewer, expanded, whatever the island was before. Offscreen: no
//! window is ever ordered in.
//!   FLOATING_ISLANDS_DIR=<lab dir> FloatingIslands --render-view-check <out dir>
//! Eight job pills on the right; a viewer island already there, closed. Then, as `islands_view` writes them (open,
//! shown, a new `updated` stamp): a new file; the closed one; the first again after it was closed, while every island
//! is hidden; the second again while it is open. After each, the viewer must be open at its page size (not a pill), on
//! the display, on screen for the app, and every fact the window server does not decide must say "seen"; its load
//! report must name this version and, offscreen, say plainly that it is not visible. PNGs of each, then `checks.txt`;
//! the process exits 1 if any check fails.

use std::cell::RefCell;
use std::rc::Rc;

use serde_json::Value;

use super::app::app;
use super::render::{clear_folder, put, screen, Render};
use super::sys;
use crate::jobj;
use crate::model::viewer_loaded::{not_seen, Seen};
use crate::model::{IslandFile, Paths, Visibility};

/// The island file as `app::islands::tools::view_with` writes it: open, shown, a stamp newer than the last.
fn view(id: &str, path: &str, title: &str) {
    IslandFile::locked(|| {
        let old = IslandFile::read(&Paths::file(id)).unwrap_or_default();
        let mut o = IslandFile::merge(&old, &jobj! {"id": id, "preset": "viewer", "path": path, "title": title, "expanded": true, "hidden": false});
        let before = old.get("updated").and_then(Value::as_f64).unwrap_or(0.0);
        let now = crate::model::time::now();
        o.insert("updated".into(), Value::from(if now > before + 0.1 { now } else { before + 0.1 }));
        let _ = IslandFile::write_atomic(&o, &Paths::file(id));
    });
}

struct Check {
    lines: RefCell<Vec<String>>,
    failed: RefCell<bool>,
}

impl Check {
    fn say(&self, ok: bool, what: String) {
        if !ok {
            *self.failed.borrow_mut() = true;
        }
        self.lines.borrow_mut().push(format!("{} {what}", if ok { "PASS" } else { "FAIL" }));
    }

    /// The viewer `id` after a view: open at its page size on the display, on screen for the app, every fact but the
    /// window server's saying seen, and a load report on this version that does not claim the screen.
    fn viewer(&self, case: &str, id: &str) {
        let Some(c) = app().ctl(id) else {
            return self.say(false, format!("{case}: no island {id}"));
        };
        let r = c.shape_rect();
        let pill = c.pill_size().h;
        let scr = screen();
        self.say(c.expanded(), format!("{case}: {id} is open"));
        self.say(r.h > pill + 1.0 && r.w >= 320.0, format!("{case}: {id} is the viewer at its size ({:.0}×{:.0}), not a pill ({pill:.0} high)", r.w, r.h));
        self.say(scr.intersection(&r).w >= r.w - 1.0 && scr.intersection(&r).h >= r.h - 1.0, format!("{case}: {id} lies whole on the display"));
        self.say(app().on_screen(id) && !c.leaving(), format!("{case}: {id} belongs on screen (hidden: {})", app().hidden()));
        // What only the window server decides (ordered in, not covered) is taken as granted; offscreen it never is.
        let facts = c.viewer_seen();
        let live = Seen { offscreen: false, window_shown: true, occluded: false, alpha: 1.0, on_active_display: true, ..facts };
        self.say(not_seen(&live).is_none(), format!("{case}: {id} judged seen but for the window server ({:?})", not_seen(&live)));
        self.say(not_seen(&facts) == Some("a lab render, whose windows never go on screen"), format!("{case}: offscreen it is judged not seen, plainly"));
        let report = IslandFile::read(&crate::model::viewer_loaded::path(id));
        let stamp = c.island().updated();
        let same = report.as_ref().and_then(|r| r.get("updated").and_then(Value::as_f64)) == stamp;
        let honest = report.as_ref().is_some_and(|r| r.get("visible") == Some(&Value::Bool(false)) && r.get("why").and_then(Value::as_str).is_some());
        self.say(same && honest, format!("{case}: load report on this version, visible false with a reason ({report:?})"));
    }
}

pub fn run(out: &str) {
    if std::env::var("FLOATING_ISLANDS_DIR").is_err() {
        println!("render-view-check: needs FLOATING_ISLANDS_DIR");
        std::process::exit(2);
    }
    let r = Render::new(out);
    let _ = std::fs::create_dir_all(&r.out);
    clear_folder();
    let _ = std::fs::remove_dir_all(Paths::root().join("viewer-loaded"));
    let files = Paths::root().join("view-check");
    let _ = std::fs::create_dir_all(&files);
    let cv = files.join("Trichopartner CV.md");
    let apps = files.join("Applications.md");
    let _ = std::fs::write(&cv, "# Trichopartner CV\n\nToby NoSkillSon\n\n## Experience\n\n- Built Heimdall, a voice assistant for the Mac.\n- Built Arsenal, local models on Apple silicon.\n");
    let _ = std::fs::write(&apps, "# Applications\n\n| Company | Sent | State |\n|---|---|---|\n| Trichopartner | 30 Nov | waiting |\n");
    let (cv, apps) = (cv.to_string_lossy().into_owned(), apps.to_string_lossy().into_owned());
    // His 18:23 column: job pills on the right, and an Applications viewer already there, closed.
    for (k, t) in ["Job hunt", "Heimdall T3 install", "Persona fidelity", "Islands rework", "Night pass", "Arsenal site", "Vella build", "Mail tidy"].iter().enumerate() {
        put(&format!("job-{k}"), jobj! {"title": *t, "state": "running", "stage": "Working", "side": "right"});
    }
    put("view-Applications.md", jobj! {"preset": "viewer", "path": apps.clone(), "title": "Applications", "expanded": false, "updated": crate::model::time::now() - 60.0});

    let check = Rc::new(Check { lines: RefCell::new(vec![]), failed: RefCell::new(false) });
    let (c, r1, cv1, apps1) = (check.clone(), r.clone(), cv.clone(), apps.clone());
    sys::after(1.5, move || {
        r1.shot("0-before", None, Some(screen()));
        view("view-Trichopartner-CV.md", &cv1, "Trichopartner CV");
        let (c, r1) = (c.clone(), r1.clone());
        sys::after(2.0, move || {
            c.viewer("new file", "view-Trichopartner-CV.md");
            r1.shot("1-new-file", None, Some(screen()));
            view("view-Applications.md", &apps1, "Applications");
            let (c, r1) = (c.clone(), r1.clone());
            sys::after(2.0, move || {
                c.viewer("closed island", "view-Applications.md");
                r1.shot("2-closed-island", None, Some(screen()));
                IslandFile::patch("view-Trichopartner-CV.md", |o| {
                    o.insert("expanded".into(), Value::Bool(false));
                });
                let _ = Visibility::set_hidden(true);
                let (c, r1) = (c.clone(), r1.clone());
                sys::after(1.5, move || {
                    let closed = app().ctl("view-Trichopartner-CV.md").is_some_and(|v| !v.expanded());
                    c.say(closed && app().hidden(), "setup: the CV viewer closed and every island hidden".into());
                    view("view-Trichopartner-CV.md", &cv1, "Trichopartner CV");
                    let (c, r1) = (c.clone(), r1.clone());
                    sys::after(2.0, move || {
                        c.viewer("closed while every island is hidden", "view-Trichopartner-CV.md");
                        r1.shot("3-closed-while-hidden", None, Some(screen()));
                        let _ = Visibility::set_hidden(false);
                        view("view-Applications.md", &apps, "Applications");
                        let (c, r1) = (c.clone(), r1.clone());
                        sys::after(2.0, move || {
                            c.viewer("already open", "view-Applications.md");
                            r1.shot("4-already-open", None, Some(screen()));
                            finish(&r1, &c);
                        });
                    });
                });
            });
        });
    });
}

fn finish(r: &Render, c: &Check) {
    let mut lines = r.log.borrow().clone();
    lines.extend(c.lines.borrow().iter().cloned());
    let text = lines.join("\n") + "\n";
    let _ = std::fs::write(r.out.join("checks.txt"), &text);
    print!("{text}");
    std::process::exit(if *c.failed.borrow() { 1 } else { 0 });
}
