use super::*;

#[test]
fn a_weak_stage_waits_45_seconds_and_sub_agents_hold_against_it() {
    let t0 = 1_000_000.0;
    let it = |n: u64, dt: f64, ty: &str, text: &str| json!({"position": n, "type": ty, "text": text,
        "updatedAt": chrono::DateTime::from_timestamp_millis(((t0 + dt) * 1000.0) as i64).unwrap().to_rfc3339()});
    let mut r = Reducer::new("", t0);
    r.item(&it(1, 5.0, "command_execution", "$ nice -n 19 cargo build -p app -j 2\n   Compiling app"));
    assert_eq!(r.signals(t0 + 6.0).stage, "Building");
    r.item(&it(2, 20.0, "command_execution", "$ ls crates\napp"));
    r.item(&it(3, 50.0, "command_execution", "$ cat README.md\n# x"));
    assert_eq!(r.signals(t0 + 51.0).stage, "Building", "Reading has held only 30 s");
    r.item(&it(4, 70.0, "command_execution", "$ sed -n 1,9p a.rs\nfn"));
    assert_eq!(r.signals(t0 + 71.0).stage, "Reading");
    r.subagents(&["Fresh review of the fix".into()], 1, t0 + 80.0);
    assert_eq!(r.signals(t0 + 81.0).stage, "Reviewing");
    r.item(&it(5, 90.0, "file_change", "/x/crates/app/src/a.rs\n{}"));
    r.item(&it(6, 200.0, "file_change", "/x/crates/app/src/b.rs\n{}"));
    assert_eq!(r.signals(t0 + 201.0).stage, "Reviewing", "a weak stage never takes over from sub-agents");
    r.subagents(&[], 1, t0 + 300.0);
    assert_eq!(r.signals(t0 + 301.0).stage, "Reading");
    r.item(&it(7, 310.0, "command_execution", "$ git commit -q -m 'Fix'\n[main 1a2b] Fix"));
    r.item(&it(8, 320.0, "command_execution", "$ cargo nextest run -p app stages\n    Summary [   0.2s] 12 tests run: 12 passed, 0 skipped"));
    let s = r.signals(t0 + 330.0);
    assert_eq!((s.stage.as_str(), s.commits, s.passed, s.files, s.subs_done), ("Testing", 1, Some(12), 2, 1));
    assert_eq!(s.kv(Shown::Running)[0], json!({"label": "Tests", "value": "12 passed"}), "the stage's own counter first");
    assert!(s.kv(Shown::Asking).is_empty(), "while it asks, the question is the moment");
    // An old position is not read twice.
    r.item(&it(8, 320.0, "command_execution", "$ git commit -m again\n"));
    assert_eq!(r.signals(t0 + 331.0).commits, 1);
}

#[test]
fn the_summary_is_the_agents_first_sentence_short() {
    assert_eq!(first_sentence("**The build is running.** Next I'm writing a live probe"), "The build is running.");
    assert_eq!(short("The build is running.").as_deref(), Some("The build is running"));
    assert_eq!(short("Forcing AppKit's animated path gives a true 120 Hz resize").as_deref(), Some("Forcing AppKit's animated path gives a\u{2026}"));
    assert_eq!(short("Bug 1: plain menu items").as_deref(), Some("Bug 1"));
    assert_eq!(short("Check at 05:40, then the eval").as_deref(), Some("Check at 05:40, then the eval"), "a time is not a clause");
    assert!(short("").is_none());
}

#[test]
fn the_hand_written_matchers_follow_the_prototypes_patterns() {
    assert!(is_build("nice -n 19 cargo build -p ui") && is_build("scripts/bundle_islands.sh") && is_build("make") && !is_build("makefile") && !is_build("cat make.sh") && !is_build("xcargo build"));
    assert!(is_test("cargo test -p app") && is_test("python3 -m pytest -q") && !is_test("cargo testing"));
    assert!(is_probe("target/debug/heimdall --selftest") && is_probe("build/FloatingIslands.app/Contents") && is_probe("bash lab/perf.sh") && !is_probe("lab/.sh"));
    assert!(is_commit("git commit -q -m x") && is_commit("git rebase main") && !is_commit("git merge-base a b") && !is_commit("git commits"));
    assert!(is_train("python3 train_v5.py --run") && is_train("trainlog note") && !is_train("cat training.md"));
    assert!(is_fetch("curl -s https://x") && !is_fetch("curlew"));
    assert_eq!(written("mkdir -p a && cat > /a/b.md <<'EOF'").as_deref(), Some("/a/b.md"));
    assert_eq!(image_in("Read {\"file_path\": \"/tmp/shot.png\"}").as_deref(), Some("/tmp/shot.png"));
    assert_eq!(image_in("see a.png.txt").as_deref(), Some("a.png"), "re.search: the word boundary after .png");
    assert_eq!(image_in("x.PNG and y.jpg").as_deref(), Some("x.PNG"));
    assert!(image_in("no picture.pngx").is_none());
    // UTF-8 filenames must not split a code point.
    assert_eq!(image_in("Łódź.png").as_deref(), Some("Łódź.png"));
    assert_eq!(image_in("zapisano Łukasz/x.jpg i dalej").as_deref(), Some("Łukasz/x.jpg"));
    assert!(image_in("Łó ż ę").is_none());
    assert_eq!(passed_counts("test result: ok. 12 passed; 0 failed\ntest result: ok. 3 passed"), [12, 3]);
}

#[test]
fn a_command_splits_from_its_output_after_its_heredoc() {
    let (c, out) = split_command("$ python3 - <<'E'\nprint(1)\nE\n1");
    assert_eq!((c.as_str(), out.as_str()), ("python3 - <<'E'\nprint(1)\nE", "1"));
    let (c, out) = split_command("$ ls\na\nb");
    assert_eq!((c.as_str(), out.as_str()), ("ls", "a\nb"));
    let (c, _) = split_command("$ python3 -c \"\nimport x\nprint(x)\"\nout");
    assert_eq!(c, "python3 -c \"\nimport x\nprint(x)\"");
    let (c, _) = split_command("$ cargo test \\\n  -p app\nok");
    assert_eq!(c, "cargo test \\\n  -p app");
}
