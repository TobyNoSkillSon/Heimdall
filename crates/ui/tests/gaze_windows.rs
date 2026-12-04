//! The gaze dot and calibration overlay, invisible over other apps' full-screen windows on 22 Nov: each time one is
//! shown it joins the overlay space, as the window the recorder already leaves out. Nothing is seen.

#[cfg(all(target_os = "macos", not(feature = "public")))]
#[test]
fn the_gaze_windows_join_the_overlay_space_each_time_they_are_shown() {
    let dir = std::env::temp_dir().join(format!("heimdall-gaze-windows-{}", std::process::id()));
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_heimdall-ui-demo")).arg("--gaze-windows").arg(&dir).output().expect("run heimdall-ui-demo");
    let report = std::fs::read_to_string(dir.join("gaze-windows-checks.txt")).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&dir);
    let log = format!("{report}\n{}", String::from_utf8_lossy(&out.stderr));
    assert!(!log.contains("check FAIL"), "{log}");
    assert_eq!(report.lines().filter(|l| l.starts_with("check ok")).count(), 5, "{log}");
    assert!(out.status.success(), "{log}");
}
