//! Lab-only VM fixture for bug note 21-59-57 (lab/validation-1214/game-digits.md): the production island holds a
//! question card's Option+digit keys, releases them while a synthetic Sikarugir is frontmost, and takes them back on
//! the switch away. Carbon registration is the probe: RegisterEventHotKey refuses a combination someone holds. No key
//! press, no input event, no permission prompt. Refuses to run outside a disposable macOS VM guest (exit 77).
//!
//! cargo build -p ui --features lab --example game_digits_vm
//! In the guest: game_digits_vm ./Sikarugir

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    mac::main()
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::c_void;
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Child, ChildStdin, Command, Stdio};
    use std::sync::mpsc::{channel, Receiver};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use ui::agent_notice::{AgentNotice, AskOption, AskQuestion, NoticeAction, NoticeKind};
    use ui::{Ui, UiAction, UiUpdate};

    #[repr(C)]
    struct EventHotKeyID {
        signature: u32,
        id: u32,
    }
    #[link(name = "Carbon", kind = "framework")]
    extern "C" {
        fn GetApplicationEventTarget() -> *mut c_void;
        fn RegisterEventHotKey(code: u32, modifiers: u32, id: EventHotKeyID, target: *mut c_void, options: u32, out: *mut *mut c_void) -> i32;
        fn UnregisterEventHotKey(hotkey: *mut c_void) -> i32;
    }
    /// The island's digits (crates/ui/src/island/mac/island/field.rs): kVK_ANSI_1..4 with optionKey.
    const DIGIT_CODES: [u32; 4] = [0x12, 0x13, 0x14, 0x15];
    const OPTION: u32 = 0x0800;
    const EXISTS: i32 = -9878; // eventHotKeyExistsErr
    const LIMIT: Duration = Duration::from_secs(44);

    fn in_guest() -> bool {
        let mut v: i32 = 0;
        let mut len = std::mem::size_of::<i32>();
        // SAFETY: a plain integer sysctl into a sized buffer.
        let ok = unsafe { libc::sysctlbyname(c"kern.hv_vmm_present".as_ptr(), (&mut v as *mut i32).cast(), &mut len, std::ptr::null_mut(), 0) } == 0;
        ok && v == 1
    }

    fn say(line: &str) {
        println!("{line}");
        let _ = std::io::stdout().flush();
    }

    /// For each Option+1..4: true when someone holds it. A free key is registered and released at once (main thread).
    fn probe() -> Result<[bool; 4], String> {
        let mut held = [false; 4];
        for (k, code) in DIGIT_CODES.iter().enumerate() {
            let mut out = std::ptr::null_mut();
            // SAFETY: Carbon copies the id; a returned reference is unregistered immediately.
            let status = unsafe { RegisterEventHotKey(*code, OPTION, EventHotKeyID { signature: u32::from_be_bytes(*b"Hfix"), id: 900 + k as u32 }, GetApplicationEventTarget(), 0, &mut out) };
            match status {
                0 => unsafe { UnregisterEventHotKey(out); },
                EXISTS => held[k] = true,
                other => return Err(format!("RegisterEventHotKey Option+{} returned {other}", k + 1)),
            }
        }
        Ok(held)
    }

    fn on_main<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
        let (tx, rx) = channel();
        Ui::handle().on_main(move || { let _ = tx.send(f()); });
        rx.recv_timeout(Duration::from_secs(3)).map_err(|_| "main thread did not answer within 3 s".to_string())
    }

    fn front() -> (i32, String) {
        let app = objc2_app_kit::NSWorkspace::sharedWorkspace().frontmostApplication();
        app.map_or((-1, "none".into()), |a| (a.processIdentifier(), a.localizedName().map_or("?".into(), |n| n.to_string())))
    }

    fn show(held: [bool; 4]) -> String {
        held.iter().enumerate().map(|(k, h)| format!("{}{}", k + 1, if *h { "H" } else { "-" })).collect::<Vec<_>>().join(" ")
    }

    /// Probes until `want` holds or `secs` pass; returns the last reading.
    fn wait_for(want: [bool; 4], secs: f64) -> Result<[bool; 4], String> {
        let end = Instant::now() + Duration::from_secs_f64(secs);
        loop {
            let got = on_main(probe)??;
            if got == want || Instant::now() >= end {
                return Ok(got);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn card() -> AgentNotice {
        let later = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64) + 600_000;
        AgentNotice {
            action: Some(NoticeAction::Ask { request_id: "fixture-21-59-57".into(), expires_ms: later, countdown: false, questions: vec![AskQuestion {
                id: "q1".into(), header: None, text: "Fixture question".into(), context: None, multi_select: false, allow_other: false,
                field: None, options: ["One", "Two", "Three", "Four"].map(AskOption::label).to_vec(),
            }] }),
            ..AgentNotice::line("fixture-21-59-57", "Fixture question", NoticeKind::Info)
        }
    }

    struct Game {
        child: Child,
        stdin: ChildStdin,
        lines: Receiver<String>,
    }

    impl Game {
        fn start(path: &str) -> Result<Game, String> {
            let mut child = Command::new(path).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit())
                .spawn().map_err(|e| format!("cannot start {path}: {e}"))?;
            let stdin = child.stdin.take().ok_or("no stdin")?;
            let out = child.stdout.take().ok_or("no stdout")?;
            let (tx, lines) = channel();
            std::thread::spawn(move || for l in BufReader::new(out).lines().map_while(Result::ok) { if tx.send(l).is_err() { break } });
            Ok(Game { child, stdin, lines })
        }
        fn expect(&self, prefix: &str, secs: u64) -> Result<String, String> {
            let end = Instant::now() + Duration::from_secs(secs);
            while let Some(left) = end.checked_duration_since(Instant::now()) {
                match self.lines.recv_timeout(left) {
                    Ok(l) if l.starts_with(prefix) => return Ok(l),
                    Ok(l) if l.starts_with("FAIL") || l.contains("refused") => return Err(l),
                    Ok(l) => say(&format!("  sikarugir: {l}")),
                    Err(_) => break,
                }
            }
            Err(format!("sikarugir sent no '{prefix}' within {secs} s"))
        }
        fn send(&mut self, cmd: &str) {
            let _ = writeln!(self.stdin, "{cmd}");
            let _ = self.stdin.flush();
        }
        fn stop(mut self) {
            self.send("quit");
            let end = Instant::now() + Duration::from_secs(2);
            while Instant::now() < end {
                if matches!(self.child.try_wait(), Ok(Some(_))) { return }
                std::thread::sleep(Duration::from_millis(50));
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn run(game_path: &str, answers: Arc<Mutex<Vec<String>>>) -> Result<(), String> {
        const ALL: [bool; 4] = [true; 4];
        const NONE: [bool; 4] = [false; 4];
        let ui = Ui::handle();

        let base = wait_for(NONE, 3.0)?;
        say(&format!("baseline, no card: {} (front {:?})", show(base), on_main(front)?));
        if base != NONE { return Err("Option digits were already held before any card".into()) }

        ui.send(UiUpdate::AgentNotice(card()));
        let held = wait_for(ALL, 8.0)?;
        say(&format!("card open, front {:?}: {}", on_main(front)?, show(held)));
        if held != ALL { return Err(format!("the card did not hold Option+1..4 under a non-game front app: {}", show(held))) }

        let mut game = Game::start(game_path)?;
        let result = (|| {
            let line = game.expect("front ", 8)?;
            say(&format!("sikarugir frontmost: {line}"));
            let released = wait_for(NONE, 4.0)?;
            say(&format!("sikarugir front {:?}: {}", on_main(front)?, show(released)));
            if released != NONE { return Err(format!("digits not released while Sikarugir was frontmost: {}", show(released))) }

            // The production notice lands while the game holds the foreground; the card stays open behind it.
            ui.send(UiUpdate::AgentNotice(AgentNotice::line("fixture-notice", "Fixture notice", NoticeKind::Info)));
            let watch_end = Instant::now() + Duration::from_secs(4);
            while Instant::now() < watch_end {
                let p = on_main(probe)??;
                if p != NONE { return Err(format!("a digit was taken back while Sikarugir stayed frontmost: {}", show(p))) }
                std::thread::sleep(Duration::from_millis(100));
            }
            game.send("report");
            let verdict = game.expect("game ", 4)?;
            say(&format!("sikarugir verdict: {verdict}"));
            let hidden = game.expect("hidden ", 6)?;
            say(&format!("switched back: {hidden} (front {:?})", on_main(front)?));
            let restored = wait_for(ALL, 4.0)?;
            say(&format!("after switch back: {}", show(restored)));
            if !verdict.starts_with("game clean") { return Err(format!("Sikarugir lost focus or its window: {verdict}")) }
            if restored != ALL { return Err(format!("digits not restored after switching back: {}", show(restored))) }
            Ok(())
        })();
        game.stop();
        result?;
        let got = answers.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if !got.is_empty() { return Err(format!("the card was answered without a key press: {got:?}")) }
        Ok(())
    }

    fn finish(code: i32, line: String) -> ! {
        say(&line);
        Ui::handle().on_main(move || std::process::exit(code));
        std::thread::sleep(Duration::from_secs(2));
        std::process::exit(code)
    }

    pub fn main() {
        let home_ok = std::env::var("HOME").is_ok_and(|h| h == "/Users/tester");
        if !in_guest() || !home_ok || !std::path::Path::new("/Users/tester/game-digits-fixture").exists() {
            eprintln!("game_digits_vm: refused. Runs only in a disposable macOS VM guest (kern.hv_vmm_present=1, HOME=/Users/tester, marker /Users/tester/game-digits-fixture).");
            std::process::exit(77);
        }
        let game_path = std::env::args().nth(1).unwrap_or_else(|| "./Sikarugir".into());
        let started = Instant::now();
        std::thread::spawn(move || {
            std::thread::sleep(LIMIT);
            let _ = Command::new("/usr/bin/pkill").args(["-x", "Sikarugir"]).status();
            say(&format!("RESULT FAIL timeout after {:.1} s", started.elapsed().as_secs_f64()));
            // SAFETY: immediate exit without unwinding, the fixture's hard stop.
            unsafe { libc::_exit(124) }
        });
        let answers = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = answers.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            match run(&game_path, seen) {
                Ok(()) => finish(0, format!("RESULT PASS in {:.1} s: card held Option+1..4, Sikarugir stayed frontmost with its window, digits released while it was front and restored after the switch back", started.elapsed().as_secs_f64())),
                Err(e) => finish(1, format!("RESULT FAIL after {:.1} s: {e}", started.elapsed().as_secs_f64())),
            }
        });
        let options = ui::Options { fake_permissions: true, ..Default::default() };
        ui::run(options, move |action| {
            if let UiAction::AgentNotice(a) = &action {
                if matches!(a, ui::agent_notice::AgentNoticeAction::Answer { .. } | ui::agent_notice::AgentNoticeAction::Pick { .. }) {
                    answers.lock().unwrap_or_else(|e| e.into_inner()).push(format!("{a:?}"));
                }
            }
        })
    }
}
