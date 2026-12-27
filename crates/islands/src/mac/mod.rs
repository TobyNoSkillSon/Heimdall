//! The FloatingIslands app: AppKit + Core Animation through objc2.
//!   FloatingIslands [--max-hours N (0: no limit)] [--parent-pid PID] [--offscreen]
//! Lab harnesses (`--features lab`, never in the bundled helper; each needs FLOATING_ISLANDS_DIR, see `LAB_MODES`):
//!   [--selftest] [--flicktest] [--render DIR] [--render-lane DIR] [--render-toggle DIR] [--record-toggle DIR]
//!   [--streams-check] [--share-check OUT PAGE FILE] [--share-text-check OUT PAGE NEEDLES]
//!   [--viewer-pinch-shots OUT PAGE SEQUENCES] [--render-view-check DIR]
//!   and [--viewer-shots OUT FIXTURES], which needs no lab folder.
//! Data folder: ~/Library/Application Support/FloatingIslands (FLOATING_ISLANDS_DIR overrides it).

pub mod app;
pub mod confirm;
pub mod draw;
pub mod filewatch;
pub mod glance;
pub mod html;
pub mod island;
pub mod job_controls;
pub mod lists;
pub mod look;
pub mod marks;
pub mod outside_click;
pub mod overlay;
pub mod panel;
pub mod parts;
pub mod provider;
pub mod scheduled;
pub mod steps;
pub mod share;
pub mod store;
pub mod streams;
pub mod sys;
pub mod viewer;
pub mod viewer_audio;
pub mod viewer_edit;
pub mod viewer_text;
pub mod world;

// Lab harnesses (audit ISL-2, 14 Nov): built only with `--features lab`.
#[cfg(feature = "lab")]
pub mod flicktest;
#[cfg(feature = "lab")]
pub mod job_stop_render;
#[cfg(feature = "lab")]
pub mod lane_render;
#[cfg(feature = "lab")]
pub mod open_seq;
#[cfg(feature = "lab")]
pub mod render;
#[cfg(feature = "lab")]
pub mod selftest;
#[cfg(feature = "lab")]
pub mod share_check;
#[cfg(feature = "lab")]
pub mod toggle_render;
#[cfg(feature = "lab")]
pub mod viewer_pinch_shots;
#[cfg(feature = "lab")]
pub mod viewer_read_probe;
#[cfg(feature = "lab")]
pub mod viewer_shots;
// Night1201 viewer: islands_view's write opens the viewer whatever it was (bug note 2026-11-30T18-23-55).
#[cfg(feature = "lab")]
pub mod view_check;

use std::os::unix::io::AsRawFd;

use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

use crate::model::{Lifetime, Paths};

thread_local! {
    static KEEP: std::cell::RefCell<Vec<sys::Source>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn keep(s: Option<sys::Source>) {
    if let Some(s) = s {
        KEEP.with(|k| k.borrow_mut().push(s));
    }
}

/// Quit cleanly: windows close, state and pid files go.
pub fn terminate() -> ! {
    let _ = std::fs::remove_file(Paths::pid());
    let _ = std::fs::remove_file(Paths::state());
    std::process::exit(0)
}

/// One table for every lab mode (audit ISL-19): the flag, and whether the app runs offscreen for it. Lab modes rewrite
/// or clear the data folder (`clear_folder`, removed island files, the zoom memory). They run only on a lab folder named
/// by FLOATING_ISLANDS_DIR, never on Toby's real one (review 23 Oct, finding 15: `--render-lane` had no guard; ISL-8, 14
/// Nov: the viewer harnesses checked only `is_err`, and an empty value is the real folder).
const LAB_MODES: [(&str, bool); 15] = [
    ("--viewer-read-probe", true),
    ("--offscreen", true),
    ("--share-check", true),
    // night1203 islands (bug note 2026-12-02T11-09-23): the handle clicked through the window's hit test.
    ("--share-click-check", true),
    // Bug note 2026-12-07T15-36-29: what a click copies from a page a script draws.
    ("--share-text-check", true),
    ("--selftest", false),
    ("--flicktest", false),
    ("--render", true),
    ("--render-job-stop", true),
    ("--render-lane", true),
    ("--render-toggle", true),
    ("--record-toggle", false),
    ("--streams-check", true),
    ("--viewer-pinch-shots", false),
    ("--render-view-check", true),
];

/// Harness flags deleted on 14 Nov (audit ISL-2): refused rather than run as the plain app.
const RETIRED: [&str; 5] = ["--html-bench", "--render-glance", "--web-media-check", "--viewer-zoom-shots", "--viewer-picture-shots"];

/// The harness flag `args` ask for that this build lacks: lab harnesses are compiled only with `--features lab`
/// (`--offscreen` is the whole app drawn offscreen, in every build). Refused rather than run as the plain app.
fn missing_harness(args: &[String], lab_build: bool) -> Option<&str> {
    if lab_build {
        return None;
    }
    args.iter().map(String::as_str).find(|a| *a == "--viewer-shots" || LAB_MODES.iter().any(|(m, _)| m == a && *m != "--offscreen"))
}

/// The lab mode `args` ask for when no lab folder is set (`lab_dir`): it must refuse before the folder is touched.
fn refused_lab_mode(args: &[String], lab_dir: bool) -> Option<&str> {
    if lab_dir {
        return None;
    }
    args.iter().map(String::as_str).find(|a| LAB_MODES.iter().any(|(m, _)| m == a))
}

/// Whether FLOATING_ISLANDS_DIR names a lab folder: an empty value does not (`Paths::root` falls back to the real one).
fn lab_dir_set(v: Option<&std::ffi::OsStr>) -> bool {
    v.is_some_and(|d| !d.is_empty())
}

/// Bug note 2026-12-10T01-47-50: an agent ran `FloatingIslands --help` to read its options. The flag meant nothing,
/// so a second helper started on Toby's screen over the real one, on the default folder (islands left there since
/// 21 Nov: a ghost job island and second Scheduled and Settled lists). Asked for help, it prints this and exits.
const USAGE: &str = "FloatingIslands [--max-hours N (0: no limit)] [--parent-pid PID] [--offscreen]
Heimdall starts it (FLOATING_ISLANDS_DIR names its folder). Started by hand, it draws islands on the screen:
lab runs set FLOATING_ISLANDS_DIR to a lab folder and pass --offscreen. Write islands with the `islands` command.";

/// Every flag the app or a lab harness reads; positional values (a harness's folders) follow their flag.
const FLAGS: [&str; 3] = ["--max-hours", "--parent-pid", "--viewer-shots"];

/// What the arguments ask instead of running the app: `Ok` with the usage for `--help` or `-h`, `Err` naming a flag
/// nothing reads (refused, never run as the plain app). AppKit's own `-NS…`, `-Apple…` and the old `-psn_…` pass.
fn not_a_run(args: &[String]) -> Option<Result<&'static str, &str>> {
    let known = |a: &str| FLAGS.contains(&a) || LAB_MODES.iter().any(|(m, _)| *m == a) || RETIRED.contains(&a);
    let appkit = |a: &str| ["-NS", "-Apple", "-psn_"].iter().any(|p| a.starts_with(p));
    let rest = args.iter().skip(1).map(String::as_str);
    if rest.clone().any(|a| a == "--help" || a == "-h") {
        return Some(Ok(USAGE));
    }
    rest.into_iter().find(|a| a.starts_with('-') && a.parse::<f64>().is_err() && !known(a) && !appkit(a)).map(Err)
}

pub fn main() {
    let args: Vec<String> = std::env::args().collect();
    match not_a_run(&args) {
        Some(Ok(usage)) => {
            println!("{usage}");
            std::process::exit(0);
        }
        Some(Err(flag)) => {
            eprintln!("FloatingIslands: unknown option {flag}; nothing started\n{USAGE}");
            std::process::exit(2);
        }
        None => {}
    }
    if let Some(mode) = args.iter().find(|a| RETIRED.contains(&a.as_str())) {
        println!("{}: retired on 14 Nov (no lab ran it)", mode.trim_start_matches('-'));
        std::process::exit(2);
    }
    if let Some(mode) = missing_harness(&args, cfg!(feature = "lab")) {
        println!("{}: a lab harness; build with `cargo build -p islands --features lab`", mode.trim_start_matches('-'));
        std::process::exit(2);
    }
    if let Some(mode) = refused_lab_mode(&args, lab_dir_set(std::env::var_os("FLOATING_ISLANDS_DIR").as_deref())) {
        println!("{}: refusing to run without FLOATING_ISLANDS_DIR (it rewrites the data folder)", mode.trim_start_matches('-'));
        std::process::exit(2);
    }
    if args.iter().any(|a| LAB_MODES.iter().any(|(m, _)| m == a) || a == "--viewer-shots") {
        let names = std::process::Command::new("/bin/ps").args(["-axo", "comm="]).output();
        if !names.is_ok_and(|out| out.status.success() && !String::from_utf8_lossy(&out.stdout).lines().any(game_process)) {
            eprintln!("Island checks deferred because a game may be active.");
            std::process::exit(1);
        }
    }
    let mtm = MainThreadMarker::new().expect("FloatingIslands runs on the main thread");
    #[cfg(feature = "lab")]
    lab::before_app(&args, mtm);
    Paths::ensure();
    // One instance per data folder.
    let lock = std::fs::OpenOptions::new().create(true).read(true).write(true).truncate(false).open(Paths::root().join(".app.lock"));
    let locked = lock.as_ref().map(|f| unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0).unwrap_or(false);
    if !locked {
        eprintln!("FloatingIslands is already running for {}", Paths::root().display());
        std::process::exit(1);
    }
    std::mem::forget(lock);
    let _ = std::fs::write(Paths::pid(), std::process::id().to_string());
    // SIGTERM (`islands quit`, test traps) quits cleanly through the main queue.
    unsafe { libc::signal(libc::SIGTERM, libc::SIG_IGN) };
    keep(sys::Source::signal(libc::SIGTERM, || terminate()));

    let app = NSApplication::sharedApplication(mtm);
    let offscreen=args.iter().any(|a| LAB_MODES.iter().any(|(m,off)| *off && m==a));
    app.setActivationPolicy(if offscreen {NSApplicationActivationPolicy::Prohibited}else{NSApplicationActivationPolicy::Accessory});
    // Shared copies of viewer pages (`model/share.rs`) older than a day go.
    crate::model::share::sweep(&Paths::shares(), crate::model::share::KEEP);
    // `--offscreen` and the offscreen lab modes (lab cost runs, 3 Nov: test islands must never cover Toby's screen): the
    // app runs whole, every island built and drawn into its layers, but no window is ever ordered in.
    if offscreen {
        island::OFFSCREEN.with(|o| o.set(true));
    }
    let controller = app::App::install();
    controller.start();

    // A hard lifetime, so a forgotten test instance never lingers (default 24 h; 0: Heimdall supervises it).
    if let Some(h) = Lifetime::max_hours(&args) {
        sys::after(h * 3600.0, || terminate());
    }
    // `--parent-pid N`: quit when Heimdall exits, however it ends. A kernel process-exit event, no polling.
    if let Some(parent) = Lifetime::parent_pid(&args) {
        keep(sys::Source::process_exit(parent, || terminate()));
        let gone = unsafe { libc::kill(parent, 0) } != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        if gone {
            sys::soon(|| terminate());
        }
    }

    #[cfg(feature = "lab")]
    lab::after_start(&args);
    app.run();
}

/// The lab harnesses' dispatch (`--features lab`).
#[cfg(feature = "lab")]
mod lab {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

    use super::*;

    /// Harnesses that run instead of the app, before the data folder's lock.
    pub fn before_app(args: &[String], mtm: MainThreadMarker) {
        let at = |flag: &str, n: usize| args.iter().position(|a| a == flag).filter(|i| i + n < args.len());
        if let Some(i) = at("--viewer-shots", 2) {
            NSApplication::sharedApplication(mtm).setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
            viewer_shots::run_viewer_shots(&args[i + 1], &args[i + 2]);
        }
        if let Some(i) = at("--viewer-read-probe", 1) {
            // What a local page may read (bug note 2026-11-19T13-05-15): clips in sibling Vault folders.
            NSApplication::sharedApplication(mtm).setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
            viewer_read_probe::run(&args[i + 1]);
        }
        if let Some(i) = at("--viewer-pinch-shots", 3) {
            // A page's own pinch (13 Nov): synthesized magnify gestures reach its hook; parity data for lab/pinch_parity.py.
            NSApplication::sharedApplication(mtm).setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
            viewer_pinch_shots::run(&args[i + 1], &args[i + 2], &args[i + 3]);
        }
    }

    /// Harnesses that drive the running app.
    pub fn after_start(args: &[String]) {
        let arg = |flag: &str, n: usize| args.iter().position(|a| a == flag).and_then(|i| args.get(i + n));
        if args.iter().any(|a| a == "--selftest") {
            selftest::run();
        }
        if args.iter().any(|a| a == "--streams-check") {
            streams::check();
        }
        if args.iter().any(|a| a == "--flicktest") {
            flicktest::run();
        }
        if let Some(out) = arg("--render", 1) {
            render::run(out);
        }
        if let Some(out) = arg("--render-job-stop", 1) {
            job_stop_render::run(out);
        }
        if let Some(out) = arg("--render-toggle", 1) {
            toggle_render::run(out);
        }
        if let Some(out) = arg("--record-toggle", 1) {
            toggle_render::live(out);
        }
        if let Some(out) = arg("--render-lane", 1) {
            lane_render::run(out);
        }
        if let Some(out) = arg("--render-view-check", 1) {
            view_check::run(out);
        }
        if let (Some(out), Some(page), Some(plain)) = (arg("--share-check", 1), arg("--share-check", 2), arg("--share-check", 3)) {
            let (out, page, plain) = (out.clone(), page.clone(), plain.clone());
            sys::soon(move || share_check::run(&out, &page, &plain));
        }
        if let (Some(out), Some(page)) = (arg("--share-click-check", 1), arg("--share-click-check", 2)) {
            let (out, page) = (out.clone(), page.clone());
            sys::soon(move || share_check::run_click(&out, &page));
        }
        if let (Some(out), Some(page), Some(needles)) = (arg("--share-text-check", 1), arg("--share-text-check", 2), arg("--share-text-check", 3)) {
            let (out, page, needles) = (out.clone(), page.clone(), needles.clone());
            sys::soon(move || share_check::run_text(&out, &page, &needles));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{lab_dir_set, missing_harness, not_a_run, refused_lab_mode, LAB_MODES, USAGE};

    /// Bug note 2026-12-10T01-47-50: `--help` started a second helper on Toby's screen.
    #[test]
    fn help_and_unknown_flags_never_start_the_app() {
        let args = |a: &[&str]| -> Vec<String> { a.iter().map(|s| s.to_string()).collect() };
        assert_eq!(not_a_run(&args(&["FloatingIslands", "--help"])), Some(Ok(USAGE)));
        assert_eq!(not_a_run(&args(&["FloatingIslands", "-h"])), Some(Ok(USAGE)));
        assert_eq!(not_a_run(&args(&["FloatingIslands", "--version"])), Some(Err("--version")));
        assert_eq!(not_a_run(&args(&["FloatingIslands", "--parent-pid", "42", "--max-hours", "0"])), None, "Heimdall's own launch");
        assert_eq!(not_a_run(&args(&["FloatingIslands"])), None);
        assert_eq!(not_a_run(&args(&["FloatingIslands", "--max-hours", "-1"])), None, "a negative number is a value");
        assert_eq!(not_a_run(&args(&["FloatingIslands", "-NSDocumentRevisionsDebugMode", "YES"])), None);
        for (mode, _) in LAB_MODES {
            assert_eq!(not_a_run(&args(&["FloatingIslands", mode, "/tmp/out"])), None, "{mode}");
        }
        assert_eq!(not_a_run(&args(&["FloatingIslands", "--viewer-shots", "/tmp/o", "f"])), None);
    }

    #[test]
    fn an_empty_lab_folder_is_no_lab_folder() {
        assert!(!lab_dir_set(None));
        assert!(!lab_dir_set(Some(std::ffi::OsStr::new(""))));
        assert!(lab_dir_set(Some(std::ffi::OsStr::new("/tmp/lab"))));
    }

    #[test]
    fn lab_modes_refuse_without_a_lab_folder() {
        let args = |a: &[&str]| -> Vec<String> { a.iter().map(|s| s.to_string()).collect() };
        for mode in ["--viewer-read-probe", "--offscreen", "--share-check", "--render-lane", "--render-toggle", "--record-toggle", "--render", "--flicktest", "--selftest", "--streams-check", "--viewer-pinch-shots"] {
            assert_eq!(refused_lab_mode(&args(&["FloatingIslands", mode, "/tmp/out"]), false), Some(mode));
            assert_eq!(refused_lab_mode(&args(&["FloatingIslands", mode, "/tmp/out"]), true), None, "{mode} with a lab folder");
        }
        assert_eq!(refused_lab_mode(&args(&["FloatingIslands", "--parent-pid", "42", "--max-hours", "0"]), false), None,
            "Heimdall's own launch runs on the real folder");
    }

    #[test]
    fn a_build_without_the_lab_feature_refuses_every_harness() {
        let args = |a: &[&str]| -> Vec<String> { a.iter().map(|s| s.to_string()).collect() };
        for (mode, _) in LAB_MODES.iter().filter(|(m, _)| *m != "--offscreen") {
            assert_eq!(missing_harness(&args(&["FloatingIslands", mode, "/tmp/out"]), false), Some(*mode));
            assert_eq!(missing_harness(&args(&["FloatingIslands", mode, "/tmp/out"]), true), None);
        }
        assert_eq!(missing_harness(&args(&["FloatingIslands", "--viewer-shots", "/tmp/o", "f"]), false), Some("--viewer-shots"));
        assert_eq!(missing_harness(&args(&["FloatingIslands", "--offscreen"]), false), None, "the whole app offscreen is no harness");
        assert_eq!(missing_harness(&args(&["FloatingIslands", "--parent-pid", "42", "--max-hours", "0"]), false), None);
    }

    /// Audit TST-11 (14 Nov): a process's first SF Symbol image, CoreText layout or ImageIO thumbnail connects to
    /// WindowServer and checks in with LaunchServices (sampled: the symbol image waits on both). Nextest runs each test
    /// in its own process, so each of these paid it, ten at once: 12 to 17 s each against milliseconds for their
    /// neighbours. They share one process here; every case still runs, and a failure names its case.
    #[test]
    fn appkit_renders() {
        let cases: [(&str, fn()); 5] = [
            // Crew, Goals, and Settled mac renderers retired (left dock is Schedule + Today).
            ("mac::scheduled::tests::scheduled_draws_the_week_and_rows_by_time_and_no_done_line", super::scheduled::tests::scheduled_draws_the_week_and_rows_by_time_and_no_done_line),
            ("mac::scheduled::tests::a_missed_promise_is_asked_once_and_many_rows_fold", super::scheduled::tests::a_missed_promise_is_asked_once_and_many_rows_fold),
            ("mac::draw::tests::thumbnail_of_bad_files_is_none", super::draw::tests::thumbnail_of_bad_files_is_none),
            ("mac::parts::tests::a_closed_rows_detail_line_is_one_line_cut_with_an_ellipsis_at_the_row_width", super::parts::tests::a_closed_rows_detail_line_is_one_line_cut_with_an_ellipsis_at_the_row_width),
            ("mac::lists::tests::a_title_cut_at_two_lines_is_as_tall_as_the_lines_it_draws", super::lists::tests::a_title_cut_at_two_lines_is_as_tall_as_the_lines_it_draws),
        ];
        let failed: Vec<&str> = cases.iter().filter(|(_, case)| std::panic::catch_unwind(case).is_err()).map(|(name, _)| *name).collect();
        assert!(failed.is_empty(), "failed: {failed:?}");
    }
}

fn game_process(name:&str)->bool {
    let path=name.trim().to_ascii_lowercase().replace('\\',"/");
    // Steam installs native games here as well as Wine executables.
    let exe = path.rsplit('/').next().unwrap_or_default();
    (path.contains("/steamapps/common/") && !exe.ends_with(".log"))
        || matches!(exe, "democracy4.exe" | "democracy 4.exe" | "democracy 4" | "democracy4"
            | "sikarugir" | "wine" | "wine64" | "wine64-preloader" | "wine-preloader")
}

#[test]
fn game_guard_handles_wrapper_names_and_non_steam_paths() {
    for name in ["Sikarugir", "/opt/bin/wine64-preloader", "Democracy 4", r"C:\Games\Democracy 4.exe"] {
        assert!(game_process(name), "{name}");
    }
    for name in ["steam.exe", "steamwebhelper.exe", "Democracy4.exe.log", "/steamapps/common/game/game.exe.log"] {
        assert!(!game_process(name), "{name}");
    }
}

#[test]
fn game_guard_covers_plain_wine_but_not_wineserver_or_steam() {
    // The installed wrapper runs plain wine with no preloader.
    for name in ["wine", "Wine", "wine64", "/Applications/Sikarugir.app/Contents/SharedSupport/wine/bin/wine",
                 "/usr/local/bin/wine64 ", r"C:\windows\wine64", "/opt/bin/wine-preloader"] {
        assert!(game_process(name), "{name}");
    }
    for name in ["wineserver", "/opt/wine/bin/wineserver", "wine64-server", "winecfg", "wine.log", "wine64.log",
                 "Steam", "steam_osx", "/Applications/Steam.app/Contents/MacOS/steam_osx", "steamwebhelper",
                 "/opt/wine/bin/wine-helper", "notwine", "wine64-preloader.log"] {
        assert!(!game_process(name), "{name}");
    }
}
