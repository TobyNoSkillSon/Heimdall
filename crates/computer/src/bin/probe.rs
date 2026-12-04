//! Lab probe: runs one `computer` call on this Mac with the tool switched on, as Heimdall would.
//!   heimdall-computer-probe '{"action":"find","app":"ComputerLab"}' [--clicks]
//!   heimdall-computer-probe --write '<text>' [--send]
//! `--write` puts the text at the caret exactly as Heimdall's write does (checked focus, paste, read-back) and prints
//! its one line; the log line goes to stderr. Test VM only (lab/paste-verify/VM-TEST.md): it posts real key events and
//! uses the real pasteboard.
//! For the lab test app only (lab/computer); never point it at the user's apps.
fn main() {
    let mut args = std::env::args().skip(1);
    let first = args.next();
    if first.as_deref() == Some("--write") {
        write(args.next(), args.any(|a| a == "--send"));
        return;
    }
    let Some(json) = first else {
        eprintln!("usage: heimdall-computer-probe '<arguments as JSON>' [--clicks]");
        std::process::exit(2);
    };
    let clicks = args.any(|a| a == "--clicks");
    let value: serde_json::Value = match serde_json::from_str(&json) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("bad JSON: {e}");
            std::process::exit(2);
        }
    };
    heimdall_computer::gate::set_enabled(true);
    heimdall_computer::gate::set_clicks(clicks);
    // The lab app holds no private text: Seeing counts as on; no words of the user's.
    match heimdall_computer::run(&value, &[], true) {
        Ok(line) => println!("{line}"),
        Err(e) => {
            println!("{e}");
            std::process::exit(1);
        }
    }
}

#[cfg(target_os = "macos")]
fn write(text: Option<String>, send: bool) {
    let Some(text) = text else {
        eprintln!("usage: heimdall-computer-probe --write '<text>' [--send]");
        std::process::exit(2);
    };
    let mut caret = heimdall_computer::caret::MacCaret::default();
    let mut field = heimdall_computer::mac::MacField::default();
    match heimdall_computer::caret::write(&mut caret, &mut field, &text, send) {
        Ok(line) => println!("{line}"),
        Err(e) => {
            println!("{e:#}");
            std::process::exit(1);
        }
    }
}
#[cfg(not(target_os = "macos"))]
fn write(_: Option<String>, _: bool) {
    eprintln!("macOS only");
    std::process::exit(2);
}
