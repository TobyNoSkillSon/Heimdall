use super::*;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Builds a synthetic macOS `KERN_PROCARGS2` byte buffer:
/// native `i32` argc, NUL-terminated exec path, `pad` extra NUL bytes, NUL-terminated argv strings, and env strings.
fn procargs2_buf(argc: i32, exec_path: &str, pad: usize, argv: &[&str], env: &[&str]) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(&argc.to_ne_bytes());
    buf.extend_from_slice(exec_path.as_bytes());
    buf.push(0);
    buf.extend(std::iter::repeat(0u8).take(pad));
    for a in argv {
        buf.extend_from_slice(a.as_bytes());
        buf.push(0);
    }
    for e in env {
        buf.extend_from_slice(e.as_bytes());
        buf.push(0);
    }
    buf.push(0);
    buf
}

#[test]
fn parse_procargs_argv_extracts_exact_args_and_rejects_malformed_buffers() {
    let exe = "/Volumes/Mac HD/Users/x/Applications/Heimdall.app/Contents/MacOS/Heimdall";
    let single = procargs2_buf(1, exe, 3, &[exe], &["HOME=/Users/x"]);
    assert_eq!(parse_procargs_argv(&single), Some(vec![exe.to_owned()]));

    let guardian = procargs2_buf(3, exe, 1, &[exe, "--heimdall-guardian-root", "/tmp/x"], &["PATH=/usr/bin"]);
    assert_eq!(
        parse_procargs_argv(&guardian),
        Some(vec![exe.to_owned(), "--heimdall-guardian-root".into(), "/tmp/x".into()])
    );

    let zero = procargs2_buf(0, exe, 0, &[], &[]);
    assert_eq!(parse_procargs_argv(&zero), Some(vec![]));

    // Negative argc, short header, missing path NUL.
    assert_eq!(parse_procargs_argv(&(-1i32).to_ne_bytes()), None);
    assert_eq!(parse_procargs_argv(&[1, 0, 0]), None);
    assert_eq!(parse_procargs_argv(&[1, 0, 0, 0, b'/', b'a']), None);

    // Truncated before second arg (trailing NUL after argv[0] must NOT fake an empty argv[1]).
    let mut trunc_after_nul = Vec::new();
    trunc_after_nul.extend_from_slice(&2i32.to_ne_bytes());
    trunc_after_nul.extend_from_slice(b"/a\0\0/a\0");
    assert_eq!(parse_procargs_argv(&trunc_after_nul), None);

    // Truncated mid-arg without NUL terminator.
    let mut trunc_mid = Vec::new();
    trunc_mid.extend_from_slice(&1i32.to_ne_bytes());
    trunc_mid.extend_from_slice(b"/a\0\0/a");
    assert_eq!(parse_procargs_argv(&trunc_mid), None);
}

#[test]
fn native_scan_avoids_argv_and_plist_reads_for_unrelated_and_own_processes() {
    let own_exe = "/Users/x/Applications/Heimdall.app/Contents/MacOS/Heimdall";
    let own_bundle_path = Path::new("/Users/x/Applications/Heimdall.app");
    let t3_other = "/Users/x/Staging/Heimdall.app/Contents/MacOS/Heimdall";
    let paths: BTreeMap<u32, &str> = [
        (1, "/sbin/launchd"),
        (100, own_exe),
        (101, "/Users/x/Applications/Heimdall.app/Contents/MacOS/heimdall-emergency"),
        (102, "/usr/bin/grep"),
        (103, t3_other),
    ]
    .into();
    let path_calls = AtomicUsize::new(0);
    let args_calls = AtomicUsize::new(0);
    let id_calls = AtomicUsize::new(0);

    let res = other_running_native(
        Ok(vec![1, 100, 101, 102, 103]),
        Some(100),
        Some(own_bundle_path),
        &|pid| {
            path_calls.fetch_add(1, Ordering::Relaxed);
            paths.get(&pid).map(|s| (*s).to_owned())
        },
        &|_pid| {
            args_calls.fetch_add(1, Ordering::Relaxed);
            ArgsRead::Args(vec![])
        },
        &|bundle| {
            id_calls.fetch_add(1, Ordering::Relaxed);
            if bundle == Path::new("/Users/x/Staging/Heimdall.app") {
                Some(heimdall_home::T3_ID.into())
            } else {
                None
            }
        },
    );

    assert_eq!(res, None);
    // Own pid checked once up front (skipped in loop) + 4 other pids = 5 path lookups.
    assert_eq!(path_calls.load(Ordering::Relaxed), 5);
    // Only pid 103 matched MAIN outside our own bundle; its bundle ID is T3_ID, so 0 argv reads!
    assert_eq!(id_calls.load(Ordering::Relaxed), 1);
    assert_eq!(args_calls.load(Ordering::Relaxed), 0);
}

#[test]
fn native_scan_matches_other_editions_with_spaces_skips_args_and_short_circuits() {
    let old_exe = "/Volumes/Mac HD/Users/x/Applications/Heimdall.app/Contents/MacOS/Heimdall";
    let alpha_exe = "/Applications/Heimdall Alpha.app/Contents/MacOS/Heimdall";
    let retired_exe = "/Users/x/Workspace/Projects/Heimdall/dist/rollback/personal-heimdall-retired/Contents/MacOS/Heimdall";
    let own_bundle_path = Path::new("/Users/x/Applications/Heimdall.app");

    let paths: BTreeMap<u32, &str> = [
        (50, "/Users/x/Applications/Heimdall.app/Contents/MacOS/Heimdall"),
        (10, old_exe),
        (11, alpha_exe),
        (12, old_exe),
        (13, retired_exe),
    ]
    .into();
    let args_map: BTreeMap<u32, Vec<String>> = [
        (10, vec![old_exe.into(), "--heimdall-guardian-root".into(), "/x".into()]),
        (11, vec![alpha_exe.into(), "--data-dir".into(), "/lab".into()]),
        (12, vec![old_exe.into()]),
        (13, vec![retired_exe.into()]),
    ]
    .into();
    let args_calls = AtomicUsize::new(0);
    let path_calls = AtomicUsize::new(0);

    let id_of = |b: &Path| -> Option<String> {
        let s = b.to_string_lossy();
        if s.ends_with("personal-heimdall-retired") {
            Some(heimdall_home::PERSONAL_ID.into())
        } else if s.ends_with("Heimdall Alpha.app") {
            Some(heimdall_home::PUBLIC_ID.into())
        } else {
            // Unreadable Info.plist falls back to OTHERS path suffixes.
            None
        }
    };

    let found = other_running_native(
        Ok(vec![50, 10, 11, 12, 13]),
        Some(50),
        Some(own_bundle_path),
        &|pid| {
            path_calls.fetch_add(1, Ordering::Relaxed);
            paths.get(&pid).map(|s| (*s).to_owned())
        },
        &|pid| {
            args_calls.fetch_add(1, Ordering::Relaxed);
            ArgsRead::Args(args_map[&pid].clone())
        },
        &id_of,
    );

    assert_eq!(found, Some("Old Heimdall"));
    // pid 10 (guardian) + pid 11 (lab) + pid 12 (matched -> short-circuits before pid 13!).
    assert_eq!(args_calls.load(Ordering::Relaxed), 3);
    // pid 50 (own check) + 10 + 11 + 12 = 4 (never reads pid 13 after confirming pid 12).
    assert_eq!(path_calls.load(Ordering::Relaxed), 4);

    // Without pid 12, retired personal copy is detected via PERSONAL_ID even without `.app`.
    let args_calls2 = AtomicUsize::new(0);
    let retired = other_running_native(
        Ok(vec![50, 10, 11, 13]),
        Some(50),
        Some(own_bundle_path),
        &|pid| paths.get(&pid).map(|s| (*s).to_owned()),
        &|pid| {
            args_calls2.fetch_add(1, Ordering::Relaxed);
            ArgsRead::Args(args_map[&pid].clone())
        },
        &id_of,
    );
    assert_eq!(retired, Some("Old Heimdall"));
    assert_eq!(args_calls2.load(Ordering::Relaxed), 3);
}

#[test]
fn native_scan_fails_safe_on_errors_and_ignores_exited_candidates() {
    let old_exe = "/Applications/Heimdall.app/Contents/MacOS/Heimdall";
    let alpha_exe = "/Applications/Heimdall Alpha.app/Contents/MacOS/Heimdall";
    let id_of = |b: &Path| -> Option<String> {
        let s = b.to_string_lossy();
        if s.ends_with("Heimdall.app") {
            Some(heimdall_home::PERSONAL_ID.into())
        } else if s.ends_with("Heimdall Alpha.app") {
            Some(heimdall_home::PUBLIC_ID.into())
        } else {
            None
        }
    };

    // PID listing failure -> UNKNOWN.
    assert_eq!(
        other_running_native(Err(()), Some(1), None, &|_| None, &|_| ArgsRead::Error, &id_of),
        Some(UNKNOWN)
    );
    // Empty PID list -> UNKNOWN.
    assert_eq!(
        other_running_native(Ok(vec![]), Some(1), None, &|_| None, &|_| ArgsRead::Error, &id_of),
        Some(UNKNOWN)
    );
    // Unreadable own pid path -> UNKNOWN (never assumes process list is clean when proc_pidpath fails).
    assert_eq!(
        other_running_native(Ok(vec![50, 10]), Some(50), None, &|_| None, &|_| ArgsRead::Args(vec![]), &id_of),
        Some(UNKNOWN)
    );

    // Candidate exited mid-scan -> safely ignored (None).
    let exited_calls = AtomicUsize::new(0);
    let exited = other_running_native(
        Ok(vec![50, 10]),
        Some(50),
        None,
        &|pid| match pid {
            50 => Some("/usr/bin/env".into()),
            10 => Some(old_exe.into()),
            _ => None,
        },
        &|_| {
            exited_calls.fetch_add(1, Ordering::Relaxed);
            ArgsRead::Exited
        },
        &id_of,
    );
    assert_eq!(exited, None);
    assert_eq!(exited_calls.load(Ordering::Relaxed), 1);

    // Live candidate with unreadable args -> fail safe to UNKNOWN.
    let err = other_running_native(
        Ok(vec![50, 10]),
        Some(50),
        None,
        &|pid| match pid {
            50 => Some("/usr/bin/env".into()),
            10 => Some(old_exe.into()),
            _ => None,
        },
        &|_| ArgsRead::Error,
        &id_of,
    );
    assert_eq!(err, Some(UNKNOWN));

    // Unreadable candidate followed by confirmed Alpha -> returns confirmed name.
    let mixed = other_running_native(
        Ok(vec![50, 10, 11]),
        Some(50),
        None,
        &|pid| match pid {
            50 => Some("/usr/bin/env".into()),
            10 => Some(old_exe.into()),
            11 => Some(alpha_exe.into()),
            _ => None,
        },
        &|pid| match pid {
            10 => ArgsRead::Error,
            11 => ArgsRead::Args(vec![alpha_exe.into()]),
            _ => ArgsRead::Exited,
        },
        &id_of,
    );
    assert_eq!(mixed, Some("Heimdall Alpha"));
}
