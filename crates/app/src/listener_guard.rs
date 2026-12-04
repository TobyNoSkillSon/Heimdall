//! ---- t3native ---- One Heimdall listening at a time (docs/editions.md, Heimdall T3).
//!
//! Heimdall T3 is installed beside the personal Heimdall. Both would hear the same microphone, both would wake their
//! agents on the same words. So while another Heimdall edition is using a microphone, Heimdall T3 does not open its
//! capture (microphone and app audio), says so in its menu status and the island, and starts once the other stops.
//! If the other starts listening while Heimdall T3 listens, Heimdall T3 stops. The other editions are not changed:
//! only Heimdall T3 yields. "Listening" is read from Core Audio's process objects (`capture::processes_using_input`):
//! no audio, no file of the other app, no permission.
use std::sync::Mutex;

/// The editions Heimdall T3 yields to, by app ID, with the name the status line uses. ---- rename (pub1204/rename) ----
/// Since 4 Dec this edition is plain "Heimdall", so the personal edition is "Old Heimdall" in what it says.
const OTHERS: [(&str, &str); 2] = [(heimdall_home::PERSONAL_ID, "Old Heimdall"), (heimdall_home::PUBLIC_ID, "Heimdall Alpha")];
/// The island cue's key while Heimdall T3 waits.
pub const CUE_KEY: &str = "other-listener";

/// The other edition listening, if any, among `procs` (pid, bundle ID) using an input, this process (`me`) left out.
/// A process Core Audio names no bundle ID for is matched by its executable path (`path_of`).
pub fn other_listener(procs: &[(i32, Option<String>)], me: i32, path_of: &dyn Fn(i32) -> Option<String>) -> Option<&'static str> {
    procs.iter().filter(|(pid, _)| *pid != me).find_map(|(pid, id)| match id {
        Some(id) => OTHERS.iter().find(|(other, _)| other == id).map(|(_, name)| *name),
        None => {
            let path = path_of(*pid)?;
            if path.contains("/Heimdall.app/Contents/MacOS/") { Some("Old Heimdall") }
            else if path.contains("/Heimdall Alpha.app/Contents/MacOS/") { Some("Heimdall Alpha") }
            else { None }
        }
    })
}

/// The status line while Heimdall T3 waits for `other`.
pub fn quiet_line(other: &str) -> String {
    format!("{other} is listening, so Heimdall stays quiet")
}

/// Asks Core Audio now. Always `None` outside Heimdall T3.
pub fn check() -> Option<&'static str> {
    if !crate::edition::COEXIST { return None; }
    // ---- rename ---- this app runs from `Heimdall.app` now, the personal edition's old bundle name: a process of its own
    // bundle that Core Audio names no app ID for (a helper) is never taken for the other Heimdall by its path.
    let own = std::env::current_exe().ok().and_then(|e| e.ancestors().nth(3).map(|b| format!("{}/", b.display())));
    let path_of = |pid: i32| pid_path(pid).filter(|p| own.as_deref().is_none_or(|o| !p.starts_with(o)));
    other_listener(&capture::processes_using_input(), std::process::id() as i32, &path_of)
}

fn pid_path(pid: i32) -> Option<String> {
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is PROC_PIDPATHINFO_MAXSIZE bytes, as proc_pidpath requires; it writes at most that many.
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    (n > 0).then(|| String::from_utf8_lossy(&buf[..n as usize]).into_owned())
}

/// `heimdall --listener-check`: one JSON line with the edition, its MCP server, the processes using an input now and
/// whether this build would open its microphone (lab runs prove the guard against a real listening Heimdall with it).
pub fn report() -> String {
    let inputs: Vec<serde_json::Value> = capture::processes_using_input().into_iter()
        .map(|(pid, id)| serde_json::json!({"pid": pid, "bundle_id": id, "path": pid_path(pid)})).collect();
    let other = check();
    serde_json::json!({
        "edition": crate::edition::NAME, "bundle_id": crate::edition::BUNDLE_ID, "mcp_server": heimdall_emergency::mcp::name(),
        "inputs_in_use": inputs, "other_listener": other,
        "would_open_microphone": other.is_none(),
        "status_line": other.map(quiet_line),
    }).to_string()
}

/// The other edition Heimdall T3 is waiting for (for the menu and the lab check).
static HELD: Mutex<Option<&'static str>> = Mutex::new(None);

/// Whether Heimdall T3 is holding its capture back now.
pub fn held() -> bool { HELD.lock().unwrap_or_else(|e| e.into_inner()).is_some() }

/// Records the wait (or its end) and tells the island and the menu once per change. Returns whether it changed.
pub fn set(ui: Option<&ui::Ui>, other: Option<&'static str>) -> bool {
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    if *held == other { return false; }
    *held = other;
    match other {
        Some(name) => eprintln!("Listening: {}", quiet_line(name)),
        None => eprintln!("Listening: no other Heimdall listens; Heimdall may listen"),
    }
    if let Some(u) = ui {
        u.send(ui::UiUpdate::OtherListener(other.map(str::to_owned)));
        u.send(ui::UiUpdate::Health(match other {
            Some(name) => ui::HealthCue::Busy { key: CUE_KEY.into(), part: ui::Part::Microphone, label: quiet_line(name) },
            None => ui::HealthCue::Clear { key: CUE_KEY.into() },
        }));
    }
    true
}

/// Heimdall T3 stays quiet while another edition listens, whether or not its own Listening is on (integration review
/// 21 Nov, F07: quiet followed only its own microphone's wait, and held back only T3's approval wakes): no wake reaches
/// its agent but the user's own input (`emergency::Running::deliver`), nothing is spoken aloud (`McpActions::say`, shown on
/// the island instead), and the T3 observer raises no wait (`t3::quiet`). Returns whether it changed.
pub fn follow_quiet(other: Option<&'static str>) -> bool {
    let quiet = other.is_some();
    if t3::quiet::on() == quiet { return false; }
    t3::quiet::set(quiet);
    eprintln!("Heimdall: {}", match other { Some(name) => format!("{name} is listening; no wakes and no speech until it stops"), None => "may wake and speak again".into() });
    true
}

/// Whether input of `kind` reaches Heimdall T3's agent now: the user's own (his typing, his click, his Stop, his words)
/// always; any other wake (a notice, a task's result, a schedule, a T3 wait) waits while Heimdall T3 stays quiet.
pub fn wakes_now(kind: &str) -> bool {
    // Review 1201 #2: "held" is the one message that carries his words kept while the network was down
    // (`emergency::network::HELD_KIND`); held back too, it failed every try while quiet and his kept words never went in.
    !crate::edition::COEXIST || !t3::quiet::on() || matches!(kind, "typed" | "answer" | "stop" | "wake" | "held")
}

/// What the settings tick does about the other edition (review 20 Nov, F18/F19). `wanted`: Listening on and setup
/// allowed; `running`: a capture runs or is starting (a start in flight counts, or both would listen once it lands);
/// `held`: Heimdall T3 is waiting for the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Nothing changes.
    Stay,
    /// The other listens: stop the capture and drop the start in flight.
    Yield(&'static str),
    /// The other stopped: start listening again.
    Resume,
    /// Listening went off: the wait ends, so the menu line and the island's cue go.
    Clear,
}

/// The tick's decision, from the last check (`last`).
pub fn step(wanted: bool, other: Option<&'static str>, running: bool, held: bool) -> Step {
    match other {
        _ if !wanted => if held { Step::Clear } else { Step::Stay },
        Some(name) if running => Step::Yield(name),
        None if !running && held => Step::Resume,
        _ => Step::Stay,
    }
}

/// Whether a capture start that just finished is taken (`live_loop::adopt_capture`): Listening still wants it, none
/// runs already, and no other edition began listening while it started (`other`, checked again at that moment).
pub fn may_adopt(wanted: bool, has_capture: bool, other: Option<&'static str>) -> bool {
    wanted && !has_capture && other.is_none()
}

/// How often the background check asks Core Audio (review 20 Nov, F20: never on the live loop's tick).
const POLL_EVERY: std::time::Duration = std::time::Duration::from_secs(2);
/// The last answer, from `recheck` or the background check.
static LAST: Mutex<Option<&'static str>> = Mutex::new(None);

/// Asks Core Audio now (`check`) and records the answer for `last`.
pub fn recheck() -> Option<&'static str> {
    let other = check();
    *LAST.lock().unwrap_or_else(|e| e.into_inner()) = other;
    other
}

/// The last answer, without asking Core Audio: a stalled coreaudiod never stalls the caller (the live loop, which feeds
/// the watchdog). The first call starts the background check, a thread that asks every `POLL_EVERY` for the life of
/// the process. Always `None` outside Heimdall T3, where no thread starts.
pub fn last() -> Option<&'static str> {
    if !crate::edition::COEXIST { return None; }
    static POLL: std::sync::Once = std::sync::Once::new();
    POLL.call_once(|| {
        if let Err(e) = std::thread::Builder::new().name("heimdall-listener-guard".into()).spawn(|| loop {
            recheck();
            std::thread::sleep(POLL_EVERY);
        }) {
            eprintln!("Listening: the other-Heimdall check did not start: {e}");
        }
    });
    *LAST.lock().unwrap_or_else(|e| e.into_inner())
}

// ---- t3native ---- one camera (round 3, F33): Heimdall T3 opens no camera while another Heimdall's Seeing has it, and
// lets its own go when that one takes the camera. macOS says only that a camera is in use by another app
// (`gaze::camera_in_use_elsewhere`), not which; so the camera counts as the other Heimdall's when it is in use elsewhere
// and another Heimdall's main process runs (`heimdall_emergency::daily::other_now`). Another app's video call while the
// installed Heimdall runs without Seeing reads the same: Heimdall T3 then waits too (it never doubles a camera).
/// Who holds the camera Heimdall T3 would use, from the two readings.
#[cfg_attr(not(all(feature = "camera", not(feature = "public"))), allow(dead_code))]
pub fn camera_holder(in_use_elsewhere: bool, other_running: Option<&'static str>) -> Option<&'static str> {
    if in_use_elsewhere { other_running } else { None }
}
/// The camera's status line while Heimdall T3 leaves it to `other` (round 3 review, opus N4: macOS cannot say the other
/// Heimdall is the app using it, so the line says only what is known).
#[cfg_attr(not(all(feature = "camera", not(feature = "public"))), allow(dead_code))]
pub fn camera_line(other: &str) -> String {
    format!("The camera is in use while {other} runs, so Heimdall leaves it")
}
/// What the camera check says for the camera Heimdall T3 would open (round 3 review, sol B6 / neon B2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(all(feature = "camera", not(feature = "public"))), allow(dead_code))]
pub enum CameraGuard {
    /// No answer yet for this camera (the first tick, a new pick): nothing is opened.
    Checking,
    Free,
    Held(&'static str),
}
/// What the camera's tick does with an answer: `Go` (start or keep, adopt a start that lands), `Wait` (start nothing,
/// keep what runs), `Leave` (stop what runs, drop a start in flight, say why).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(all(feature = "camera", not(feature = "public"))), allow(dead_code))]
pub enum CameraAct {
    Go,
    Wait,
    Leave(&'static str),
}
#[cfg_attr(not(all(feature = "camera", not(feature = "public"))), allow(dead_code))]
pub fn camera_act(guard: CameraGuard) -> CameraAct {
    match guard {
        CameraGuard::Free => CameraAct::Go,
        CameraGuard::Checking => CameraAct::Wait,
        CameraGuard::Held(other) => CameraAct::Leave(other),
    }
}
/// The camera check's memory: the camera it is about, its last answer and when, whether a check runs, and a generation
/// so an answer about an earlier pick never stands for a new one.
#[derive(Debug, Default)]
#[cfg_attr(not(all(feature = "camera", not(feature = "public"))), allow(dead_code))]
pub struct CameraCheck {
    device: Option<String>,
    answer: Option<Option<&'static str>>,
    at: Option<std::time::Instant>,
    /// The generation of the check running, if any.
    running: Option<u64>,
    generation: u64,
}
#[cfg_attr(not(all(feature = "camera", not(feature = "public"))), allow(dead_code))]
impl CameraCheck {
    /// The answer for `device` now, and the generation to check under when a new check is due (`None`: not due).
    pub fn read(&mut self, device: &str, now: std::time::Instant, every: std::time::Duration) -> (CameraGuard, Option<u64>) {
        if self.device.as_deref() != Some(device) {
            self.device = Some(device.to_owned());
            self.answer = None;
            self.at = None;
            self.generation += 1;
            self.running = None; // a check still running for the old camera answers nothing now
        }
        let due = self.running.is_none() && self.at.is_none_or(|t| now.duration_since(t) >= every);
        if due { self.running = Some(self.generation); }
        let guard = match self.answer {
            None => CameraGuard::Checking,
            Some(None) => CameraGuard::Free,
            Some(Some(other)) => CameraGuard::Held(other),
        };
        (guard, due.then_some(self.generation))
    }
    /// A check asked under `generation` answered `held`.
    pub fn land(&mut self, generation: u64, held: Option<&'static str>, now: std::time::Instant) {
        if self.running == Some(generation) { self.running = None; }
        if generation == self.generation {
            self.answer = Some(held);
            self.at = Some(now);
        }
    }
    /// The check could not start.
    pub fn failed(&mut self) {
        self.running = None;
    }
}
/// The camera is held by another Heimdall now, asked directly (the camera's start thread asks once more just before it
/// opens the camera: the cached answer can be up to a check old).
#[cfg(all(feature = "camera", not(feature = "public")))]
pub fn camera_held_now(device: &str) -> Option<&'static str> {
    if !crate::edition::COEXIST { return None; }
    let in_use = gaze::camera_in_use_elsewhere(Some(device));
    camera_holder(in_use, if in_use { heimdall_emergency::daily::other_now() } else { None })
}
/// How often the camera check runs (off the live loop: AVFoundation and `ps` never stall the camera's tick).
#[cfg(all(feature = "camera", not(feature = "public")))]
const CAMERA_EVERY: std::time::Duration = std::time::Duration::from_secs(3);
#[cfg(all(feature = "camera", not(feature = "public")))]
static CAMERA: Mutex<CameraCheck> = Mutex::new(CameraCheck { device: None, answer: None, at: None, running: None, generation: 0 });
/// The answer for the camera `device` (its id; `None`: no real camera, nothing checked: `Free`), asking again on a thread
/// at most every `CAMERA_EVERY`. Always `Free` outside Heimdall T3. Built with the camera only (as `camera.rs`).
#[cfg(all(feature = "camera", not(feature = "public")))]
pub fn camera_guard(device: Option<String>) -> CameraGuard {
    if !crate::edition::COEXIST { return CameraGuard::Free; }
    let Some(device) = device else { return CameraGuard::Free };
    let mut c = CAMERA.lock().unwrap_or_else(|e| e.into_inner());
    let (guard, due) = c.read(&device, std::time::Instant::now(), CAMERA_EVERY);
    if let Some(generation) = due {
        let spawned = std::thread::Builder::new().name("heimdall-camera-guard".into()).spawn(move || {
            let held = camera_held_now(&device);
            CAMERA.lock().unwrap_or_else(|e| e.into_inner()).land(generation, held, std::time::Instant::now());
        });
        if spawned.is_err() { c.failed(); }
    }
    guard
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_holds_every_wake_but_owners_own_input_while_another_edition_listens() {
        // Integration review 21 Nov (F07).
        follow_quiet(Some("Heimdall"));
        // Review 1201 #2: "held" carries his words kept while the network was down.
        for kind in ["typed", "answer", "stop", "wake", "held"] { assert!(wakes_now(kind), "{kind}"); }
        for kind in ["notice", "result", "scheduled", "question"] { assert_eq!(wakes_now(kind), !crate::edition::COEXIST, "{kind}"); }
        assert!(t3::quiet::on());
        assert!(!follow_quiet(Some("Heimdall")), "no change, nothing said again");
        follow_quiet(None);
        for kind in ["notice", "result", "scheduled", "question"] { assert!(wakes_now(kind), "{kind}"); }
        assert!(!t3::quiet::on());
    }

    /// Round 3 (F33): the camera is the other Heimdall's only while it is in use by another app and another Heimdall
    /// runs (a failed process list counts as one); the line names it.
    #[test]
    fn the_camera_is_left_to_another_heimdall_only_while_it_is_in_use_elsewhere() {
        assert_eq!(camera_holder(true, Some("Heimdall")), Some("Heimdall"));
        assert_eq!(camera_holder(true, Some(heimdall_emergency::daily::UNKNOWN)), Some(heimdall_emergency::daily::UNKNOWN));
        assert_eq!(camera_holder(true, None), None, "another app's camera use with no other Heimdall running");
        assert_eq!(camera_holder(false, Some("Heimdall")), None, "the other Heimdall runs without the camera");
        assert_eq!(camera_line("Old Heimdall"), "The camera is in use while Old Heimdall runs, so Heimdall leaves it");
        #[cfg(all(feature = "camera", not(feature = "public")))]
        assert_eq!(camera_guard(None), CameraGuard::Free, "no real camera: nothing checked");
    }

    /// Round 3 review (sol B6, neon B2): the first look at a camera has no answer, so nothing is opened (it was read as
    /// free); an answer about one camera never stands for another picked after it, nor does a check still running for the
    /// old one; answers are asked again every few seconds.
    #[test]
    fn the_camera_check_starts_unknown_and_belongs_to_one_camera() {
        use std::time::{Duration, Instant};
        let every = Duration::from_secs(3);
        let t0 = Instant::now();
        let mut c = CameraCheck::default();
        let (g, due) = c.read("built-in", t0, every);
        assert_eq!((g, camera_act(g)), (CameraGuard::Checking, CameraAct::Wait), "the first tick opens nothing");
        let first = due.expect("a check starts at once");
        assert_eq!(c.read("built-in", t0, every), (CameraGuard::Checking, None), "one check at a time");
        c.land(first, Some("Heimdall"), t0);
        assert_eq!(c.read("built-in", t0, every).0, CameraGuard::Held("Heimdall"));
        assert_eq!(camera_act(CameraGuard::Held("Heimdall")), CameraAct::Leave("Heimdall"));
        // A new pick: unknown again; the check still running for the old camera does not answer for it.
        let (g, due) = c.read("continuity", t0 + every, every);
        assert_eq!((g, due.is_some()), (CameraGuard::Checking, true));
        let second = due.unwrap();
        c.land(first, None, t0 + every);
        assert_eq!(c.read("continuity", t0 + every, every), (CameraGuard::Checking, None), "an old camera's answer is dropped; its own check still runs");
        c.land(second, None, t0 + every * 2);
        assert_eq!(c.read("continuity", t0 + every * 2, every), (CameraGuard::Free, None));
        assert_eq!(camera_act(CameraGuard::Free), CameraAct::Go);
        assert!(c.read("continuity", t0 + every * 3, every).1.is_some(), "asked again after a few seconds");
    }

    #[test]
    fn heimdall_t3_yields_to_the_personal_or_public_app_listening_and_never_to_itself() {
        let none = |_| None;
        let procs = vec![(10, Some("com.apple.FaceTime".to_string())), (20, Some("dev.heimdall.app".to_string()))];
        assert_eq!(other_listener(&procs, 30, &none), Some("Old Heimdall"));
        assert_eq!(other_listener(&[(20, Some("com.tobynoskillson.heimdall".into()))], 30, &none), Some("Heimdall Alpha"));
        assert_eq!(other_listener(&[(30, Some("dev.heimdall.t3app".into()))], 30, &none), None, "itself");
        assert_eq!(other_listener(&[(31, Some("dev.heimdall.t3app".into()))], 30, &none), None, "another Heimdall T3 is not an edition it yields to");
        assert_eq!(other_listener(&[(10, Some("com.apple.FaceTime".into()))], 30, &none), None);
        assert_eq!(other_listener(&[], 30, &none), None);
    }

    #[test]
    fn a_process_without_a_bundle_id_is_known_by_its_path() {
        let path = |pid| match pid {
            5 => Some("/Users/t/Applications/Heimdall.app/Contents/MacOS/Heimdall".to_string()),
            6 => Some("/Users/t/Applications/Heimdall T3.app/Contents/MacOS/Heimdall".to_string()),
            _ => None,
        };
        assert_eq!(other_listener(&[(6, None), (5, None)], 1, &path), Some("Old Heimdall"));
        assert_eq!(other_listener(&[(6, None)], 1, &path), None);
    }

    #[test]
    fn the_wait_is_said_once_per_change_in_plain_words() {
        assert_eq!(quiet_line("Old Heimdall"), "Old Heimdall is listening, so Heimdall stays quiet");
        set(None, None);
        assert!(set(None, Some("Heimdall")) && held());
        assert!(!set(None, Some("Heimdall")), "the same wait is not said again");
        assert!(set(None, None) && !held());
    }

    #[test]
    fn staying_quiet_also_silences_t3_approval_wakes() {
        // Edition review 20 Nov: one voice. Integration review 21 Nov (F07): quiet follows the other edition listening,
        // not Heimdall T3's own microphone wait, which Listening off ends while the other still listens.
        follow_quiet(Some("Heimdall"));
        assert!(t3::quiet::on());
        set(None, Some("Heimdall"));
        set(None, None); // Heimdall T3's Listening went off: its wait ends
        assert!(t3::quiet::on(), "still quiet while the other listens");
        follow_quiet(None);
        assert!(!t3::quiet::on());
    }

    #[test]
    fn outside_heimdall_t3_nothing_is_held_back() {
        if !crate::edition::COEXIST { assert_eq!(check(), None); assert_eq!(last(), None); }
    }

    /// Review 20 Nov (F18): the other edition began listening while Heimdall T3's capture was still starting. The start
    /// in flight counts as running, so the tick drops it; and a start that lands is not taken while the other listens.
    #[test]
    fn a_capture_start_in_flight_yields_like_a_running_capture() {
        assert_eq!(step(true, Some("Heimdall"), true, false), Step::Yield("Heimdall"), "running or starting");
        assert_eq!(step(true, Some("Heimdall"), true, true), Step::Yield("Heimdall"), "a start that slipped through");
        assert_eq!(step(true, None, false, true), Step::Resume, "the other stopped");
        assert_eq!(step(true, None, true, true), Step::Stay, "a start already in flight is not begun twice");
        assert_eq!(step(true, Some("Heimdall"), false, true), Step::Stay, "still waiting");
        assert_eq!(step(true, None, true, false), Step::Stay);
        assert!(may_adopt(true, false, None));
        assert!(!may_adopt(true, false, Some("Heimdall Alpha")), "the other began listening during the start");
        assert!(!may_adopt(false, false, None) && !may_adopt(true, true, None), "as before: unwanted, or one runs already");
    }

    /// Review 20 Nov (F19): turning Listening off ends the wait, so the menu's line and the island's Busy cue go.
    #[test]
    fn listening_off_clears_the_wait() {
        assert_eq!(step(false, Some("Heimdall"), false, true), Step::Clear);
        assert_eq!(step(false, None, false, true), Step::Clear);
        assert_eq!(step(false, None, false, false), Step::Stay, "nothing to clear");
        assert_eq!(step(false, Some("Heimdall"), true, false), Step::Stay, "Listening off stops the capture itself");
    }
}
