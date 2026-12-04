//! Links dropped on the notch (bug note 2026-11-22T02-15-35: "I'm just trying to drop you a link"), offscreen and on
//! private pasteboards only: each drag's catcher is made afresh, several links arrive whole, and a link is taken late
//! only from the drag that was offered over the notch.

#[cfg(target_os = "macos")]
#[test]
fn links_dropped_on_the_notch_arrive_every_one_and_never_a_stale_one() {
    let dir = std::env::temp_dir().join(format!("heimdall-drop-links-{}", std::process::id()));
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_heimdall-ui-demo")).arg("--drop-links").arg(&dir).output().expect("run heimdall-ui-demo");
    let report = std::fs::read_to_string(dir.join("drop-links-checks.txt")).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&dir);
    let log = format!("{report}\n{}", String::from_utf8_lossy(&out.stderr));
    assert!(!log.contains("FAILED") && !log.contains("check FAIL"), "{log}");
    assert!(report.lines().filter(|l| l.starts_with("check ok")).count() >= 25, "{log}");
    assert!(out.status.success(), "{log}");
}
