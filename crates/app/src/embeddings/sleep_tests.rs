//! The sleep gate against synthetic clocks, idle times and boot times, in temp folders only (no live data, no model).
use super::*;
use std::os::{
    fd::AsRawFd,
    unix::fs::{symlink, PermissionsExt},
};

/// The probe's clock, this boot's start and a confirmation 1000.25 s before now.
const NOW: f64 = 1_800_000_000.25;
const BOOT: f64 = 1_799_990_000.0;
const C: u64 = 1_799_999_000;
const E: u64 = C + 6 * 3600;
/// No input since well before the confirmation.
const QUIET: f64 = 5_000.0;

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    data: PathBuf,
    night: PathBuf,
}
fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    // The real path: the Library pointer refuses links anywhere, and the temp folder sits under /var -> /private/var.
    let root = dir.path().canonicalize().unwrap();
    let data = root.join("data");
    let night = data.join(DIR);
    std::fs::create_dir_all(&night).unwrap();
    std::fs::set_permissions(&night, std::fs::Permissions::from_mode(0o700)).unwrap();
    let f = Fixture { _dir: dir, root, data, night };
    f.pair();
    f
}
impl Fixture {
    fn grant(&self) -> PathBuf {
        self.night.join(GRANT)
    }
    fn library(&self) -> PathBuf {
        self.root.join("state").join(LIBRARY_GRANT)
    }
    /// Both halves of one grant, as the writer publishes them.
    fn both(&self, c: u64, e: u64) {
        put(&self.grant(), &mac(c, e), 0o600);
        put(&self.library(), &lib(c, e), 0o600);
    }
    /// The Library state folder, paired through the pointer as the writer writes it (path and LF).
    fn pair(&self) -> PathBuf {
        let state = self.root.join("state");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
        put(&self.night.join(POINTER), &format!("{}\n", state.display()), 0o600);
        state
    }
}
fn put(path: &Path, text: &str, mode: u32) {
    let _ = std::fs::remove_file(path);
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}
/// The writer's own bytes (`Tools/sleep_grant.py`: `mac_doc`, `library_doc`).
fn mac(c: u64, e: u64) -> String {
    format!("{{\"v\": 1, \"confirmed_at\": {c}, \"expires_at\": {e}}}\n")
}
fn lib(c: u64, e: u64) -> String {
    format!("{{\"until\": {e}, \"confirmed_at\": {c}, \"by\": \"Heimdall\", \"why\": \"explicit sleep confirmation\"}}\n")
}
fn idle(seconds: f64) -> Probe {
    Probe { now: NOW, boot: Some(BOOT), idle: Some(seconds) }
}
fn g(c: u64, e: u64) -> Grant {
    Grant { v: 1, confirmed_at: c, expires_at: e }
}
/// The writer holding its lock (it publishes or revokes).
fn hold(night: &Path) -> std::fs::File {
    let f = std::fs::OpenOptions::new().read(true).write(true).create(true).mode(0o600).open(night.join(LOCK)).unwrap();
    // SAFETY: a valid descriptor owned by `f`.
    assert_eq!(unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }, 0);
    f
}
/// One Mac grant judged once in a fresh folder (the Library's half: `lib(C, E)`): the verdict and whether the Mac
/// grant is still there.
fn judged(text: &str, probe: Probe) -> (Result<Grant, Deny>, bool) {
    let f = fixture();
    put(&f.library(), &lib(C, E), 0o600);
    put(&f.grant(), text, 0o600);
    let v = Gate::new(&f.data).check(probe);
    (v, f.grant().exists())
}

#[test]
fn no_folder_or_no_grant_never_allows() {
    let f = fixture();
    assert_eq!(Gate::new(&f.root.join("nowhere")).check(idle(QUIET)), Err(Deny::Missing));
    assert_eq!(Gate::new(&f.data).check(idle(QUIET)), Err(Deny::Missing));
}

#[test]
fn the_writers_grant_allows_while_toby_sleeps() {
    let f = fixture();
    f.both(C, E);
    let mut gate = Gate::new(&f.data);
    assert_eq!(gate.check(idle(QUIET)), Ok(g(C, E)));
    assert_eq!(gate.check(idle(QUIET)), Ok(g(C, E)), "checking again changes nothing");
    assert!(f.grant().exists() && f.library().exists() && f.night.join(LOCK).exists());
    assert_eq!(read_latch(&f.night), Ok(None), "nothing revoked");
    // Eight hours is the longest grant; compact JSON is the same grant.
    let f = fixture();
    put(&f.grant(), &format!("{{\"v\":1,\"confirmed_at\":{C},\"expires_at\":{}}}", C + MAX_WINDOW_S), 0o600);
    put(&f.library(), &lib(C, C + MAX_WINDOW_S), 0o600);
    assert_eq!(Gate::new(&f.data).check(idle(QUIET)), Ok(g(C, C + MAX_WINDOW_S)));
}

#[test]
fn the_mac_grant_alone_never_allows() {
    let f = fixture();
    f.both(C, E);
    std::fs::remove_file(f.night.join(POINTER)).unwrap();
    assert_eq!(Gate::new(&f.data).check(idle(QUIET)), Err(Deny::Library), "no pointer: no Library grant");
    assert!(f.grant().exists() && f.library().exists(), "nothing withdrawn");
    f.pair();
    std::fs::remove_file(f.library()).unwrap();
    assert_eq!(Gate::new(&f.data).check(idle(QUIET)), Err(Deny::Library));
    assert!(f.grant().exists());
}

#[test]
fn input_since_the_confirmation_is_measured_conservatively() {
    let grant = g(C, E);
    let age = NOW - C as f64;
    assert_eq!(decide(grant, idle(age), None), Ok(grant), "the last input at the confirmation's (rounded-down) second");
    assert_eq!(decide(grant, idle(age - 0.001), None), Err(Deny::Activity));
    assert_eq!(decide(grant, idle(0.0), None), Err(Deny::Activity));
    assert_eq!(decide(grant, idle(QUIET), Some(C)), Err(Deny::Revoked));
    assert_eq!(decide(grant, idle(QUIET), Some(C - 1)), Ok(grant), "an older revocation");
}

#[test]
fn expired_future_and_previous_boot_grants_are_withdrawn() {
    let old = C - MAX_WINDOW_S - 10;
    assert_eq!(judged(&mac(old, old + MAX_WINDOW_S), idle(QUIET)), (Err(Deny::Stale), false));
    let at = NOW as u64; // expires exactly now
    assert_eq!(judged(&mac(at - 3600, at), Probe { now: at as f64, ..idle(QUIET) }), (Err(Deny::Stale), false));
    assert_eq!(judged(&mac(NOW as u64 + 60, NOW as u64 + 3600), idle(QUIET)), (Err(Deny::Future), false));
    let before = BOOT as u64 - 10;
    assert_eq!(judged(&mac(before, before + MAX_WINDOW_S), idle(QUIET)), (Err(Deny::PreviousBoot), false));
    assert_eq!(judged(&mac(BOOT as u64, BOOT as u64 + MAX_WINDOW_S), idle(QUIET)), (Err(Deny::PreviousBoot), false));
}

#[test]
fn anything_but_the_exact_json_is_invalid_and_withdrawn() {
    for text in [
        String::new(),
        "[1,2,3]".into(),
        format!("{{\"v\":2,\"confirmed_at\":{C},\"expires_at\":{E}}}"),
        format!("{{\"v\":true,\"confirmed_at\":{C},\"expires_at\":{E}}}"),
        format!("{{\"v\":1,\"confirmed_at\":{C},\"expires_at\":{E},\"why\":\"x\"}}"),
        format!("{{\"v\":1,\"confirmed_at\":{C}}}"),
        format!("{{\"v\":1,\"confirmed_at\":{C}.0,\"expires_at\":{E}}}"),
        format!("{{\"v\":1,\"confirmed_at\":\"{C}\",\"expires_at\":{E}}}"),
        format!("{{\"v\":1,\"confirmed_at\":-1,\"expires_at\":{E}}}"),
        format!("{{\"v\":1,\"v\":1,\"confirmed_at\":{C},\"expires_at\":{E}}}"),
        format!("{} x", mac(C, E)),
        mac(C, C + MAX_WINDOW_S + 1),
        mac(C, C),
        mac(C, C - 1),
    ] {
        assert_eq!(judged(&text, idle(QUIET)), (Err(Deny::Invalid), false), "{text:?}");
    }
}

#[test]
fn unsafe_entries_are_refused_and_only_the_entry_is_unlinked() {
    // Open to others.
    assert_eq!(judged(&mac(C, E), idle(QUIET)).0, Ok(g(C, E)));
    let f = fixture();
    put(&f.grant(), &mac(C, E), 0o644);
    assert_eq!(Gate::new(&f.data).check(idle(QUIET)), Err(Deny::Unsafe));
    assert!(!f.grant().exists());
    // A link to a valid grant elsewhere: the link goes, the file it names stays as it was.
    let f = fixture();
    let target = f.root.join("elsewhere.json");
    put(&target, &mac(C, E), 0o600);
    symlink(&target, f.grant()).unwrap();
    assert_eq!(Gate::new(&f.data).check(idle(QUIET)), Err(Deny::Unsafe));
    assert!(std::fs::symlink_metadata(f.grant()).is_err());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), mac(C, E));
    // A folder in its place is refused and left.
    let f = fixture();
    std::fs::create_dir(f.grant()).unwrap();
    assert_eq!(Gate::new(&f.data).check(idle(QUIET)), Err(Deny::Unsafe));
    assert!(f.grant().is_dir());
    // A FIFO never blocks the check.
    let f = fixture();
    let path = std::ffi::CString::new(f.grant().to_str().unwrap()).unwrap();
    // SAFETY: a valid C path.
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    assert_eq!(Gate::new(&f.data).check(idle(QUIET)), Err(Deny::Unsafe));
    // Too long.
    let padded = format!("{}{}", " ".repeat(300), mac(C, E));
    assert_eq!(judged(&padded, idle(QUIET)), (Err(Deny::Unsafe), false));
}

#[test]
fn the_writers_second_link_is_not_unsafe() {
    // `sleep_grant.py` links its temp file into place, then unlinks the temp: for a moment the grant has two links.
    let f = fixture();
    f.both(C, E);
    std::fs::hard_link(f.grant(), f.night.join(".indexing-sleep.json.1.tmp")).unwrap();
    assert_eq!(Gate::new(&f.data).check(idle(QUIET)), Ok(g(C, E)));
}

#[test]
fn a_night_folder_that_is_not_private_is_refused_and_left_alone() {
    let f = fixture();
    put(&f.grant(), &mac(C, E), 0o600);
    std::fs::set_permissions(&f.night, std::fs::Permissions::from_mode(0o770)).unwrap();
    assert_eq!(Gate::new(&f.data).check(idle(30.0)), Err(Deny::Directory));
    assert!(f.grant().exists(), "nothing is removed in a folder others can write");
    // A link in the night folder's place.
    let f = fixture();
    let real = f.root.join("real-night");
    std::fs::create_dir(&real).unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
    put(&real.join(GRANT), &mac(C, E), 0o600);
    std::fs::remove_dir_all(&f.night).unwrap();
    symlink(&real, &f.night).unwrap();
    assert_eq!(Gate::new(&f.data).check(idle(QUIET)), Err(Deny::Directory));
    assert!(real.join(GRANT).exists());
}

/// Toby wakes: input withdraws the grant; quiet again (no restart) it stays withdrawn, after a restart too; only a new
/// confirmation allows again.
#[test]
fn waking_withdraws_and_re_idling_or_restarting_does_not_bring_it_back() {
    let f = fixture();
    f.both(C, E);
    let mut gate = Gate::new(&f.data);
    assert!(gate.check(idle(QUIET)).is_ok());
    assert_eq!(gate.check(idle(30.0)), Err(Deny::Activity), "input 30 s ago, the confirmation 1000 s ago");
    assert!(!f.grant().exists() && !f.library().exists());
    assert_eq!(read_latch(&f.night), Ok(Some(C)));
    assert_eq!(std::fs::metadata(f.night.join(REVOKED)).unwrap().permissions().mode() & 0o777, 0o600);
    // Quiet again, the same grant back (a stale copy): still void, and removed again.
    f.both(C, E);
    assert_eq!(gate.check(idle(QUIET)), Err(Deny::Revoked));
    assert!(!f.grant().exists() && !f.library().exists());
    // A restart: a new gate reads the latch.
    f.both(C, E);
    let mut again = Gate::new(&f.data);
    assert_eq!(again.check(idle(QUIET)), Err(Deny::Revoked));
    assert!(!f.grant().exists() && !f.library().exists());
    // A new confirmation after the input.
    f.both(C + 10, E);
    assert_eq!(again.check(idle(QUIET)), Ok(g(C + 10, E)));
}

#[test]
fn an_unreadable_clock_boot_or_idle_time_denies_without_withdrawing() {
    for probe in [
        Probe { idle: None, ..idle(QUIET) },
        Probe { idle: Some(f64::NAN), ..idle(QUIET) },
        Probe { boot: None, ..idle(QUIET) },
        Probe { now: f64::NAN, ..idle(QUIET) },
    ] {
        let f = fixture();
        put(&f.grant(), &mac(C, E), 0o600);
        assert_eq!(Gate::new(&f.data).check(probe), Err(Deny::Unknown), "{probe:?}");
        assert!(f.grant().exists());
        assert_eq!(read_latch(&f.night), Ok(None));
    }
}

#[test]
fn a_paired_library_needs_its_own_matching_half() {
    let f = fixture();
    let state = f.pair();
    put(&f.grant(), &mac(C, E), 0o600);
    let mut gate = Gate::new(&f.data);
    assert_eq!(gate.check(idle(QUIET)), Err(Deny::Library), "the Library's half is missing");
    put(&state.join(LIBRARY_GRANT), &lib(C, E), 0o600);
    assert_eq!(gate.check(idle(QUIET)), Ok(g(C, E)));
    for (text, mode) in [
        (lib(C, E + 1), 0o600),
        (lib(C + 1, E), 0o600),
        (lib(C, E).replace("\"Heimdall\"", "\"Library\""), 0o600),
        (lib(C, E).replace("explicit sleep confirmation", "idle"), 0o600),
        (lib(C, E).replace("}\n", ", \"extra\": 1}\n"), 0o600),
        (lib(C, E), 0o644),
    ] {
        put(&state.join(LIBRARY_GRANT), &text, mode);
        assert_eq!(gate.check(idle(QUIET)), Err(Deny::Library), "{text:?} {mode:o}");
        assert!(f.grant().exists() && state.join(LIBRARY_GRANT).exists(), "a mismatch withdraws nothing");
    }
}

#[test]
fn the_library_pointer_names_one_real_private_folder_or_nothing_runs() {
    let bad = |f: &Fixture, pointer: String, mode: u32| {
        put(&f.night.join(POINTER), &pointer, mode);
        Gate::new(&f.data).check(idle(QUIET))
    };
    let f = fixture();
    let state = f.pair();
    put(&f.grant(), &mac(C, E), 0o600);
    put(&state.join(LIBRARY_GRANT), &lib(C, E), 0o600);
    let s = state.display().to_string();
    let link = f.root.join("state-link");
    symlink(&state, &link).unwrap();
    for (pointer, mode) in [
        ("state\n".to_owned(), 0o600),
        (format!("{s}/\n"), 0o600),
        (format!("{s}/../state\n"), 0o600),
        (format!("{}/./state\n", f.root.display()), 0o600),
        (format!("{}//state\n", f.root.display()), 0o600),
        (format!("{s}\n{s}\n"), 0o600),
        (format!("{s}\n\n"), 0o600),
        (format!("{}\n", link.display()), 0o600),
        (format!("{}\n", f.root.join("missing").display()), 0o600),
        (format!("{s}\n"), 0o644),
        ("/\n".to_owned(), 0o600),
    ] {
        assert_eq!(bad(&f, pointer.clone(), mode), Err(Deny::Library), "{pointer:?} {mode:o}");
    }
    assert_eq!(bad(&f, s.clone(), 0o600), Ok(g(C, E)), "no final LF is fine");
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o777)).unwrap();
    assert_eq!(bad(&f, format!("{s}\n"), 0o600), Err(Deny::Library), "a state folder others can write");
    assert!(f.grant().exists() && state.join(LIBRARY_GRANT).exists());
}

#[test]
fn input_withdraws_both_halves_and_touches_nothing_else() {
    let f = fixture();
    let state = f.pair();
    put(&f.grant(), &mac(C, E), 0o600);
    put(&state.join(LIBRARY_GRANT), &lib(C, E), 0o600);
    put(&f.night.join("other.json"), "{}", 0o600);
    put(&state.join("other.json"), "{}", 0o600);
    assert_eq!(Gate::new(&f.data).check(idle(30.0)), Err(Deny::Activity));
    assert!(!f.grant().exists() && !state.join(LIBRARY_GRANT).exists());
    assert!(f.night.join("other.json").exists() && state.join("other.json").exists() && f.night.join(POINTER).exists());
}

#[test]
fn a_newer_library_half_outlives_an_older_withdrawal() {
    let f = fixture();
    let state = f.pair();
    put(&f.grant(), &mac(C, E), 0o600);
    put(&state.join(LIBRARY_GRANT), &lib(C + 5, E + 5), 0o600);
    assert_eq!(Gate::new(&f.data).check(idle(30.0)), Err(Deny::Activity));
    assert!(!f.grant().exists());
    assert!(state.join(LIBRARY_GRANT).exists(), "confirmed after the withdrawn grant");
}

#[test]
fn a_malformed_mac_grant_withdraws_the_library_half_too() {
    let f = fixture();
    let state = f.pair();
    put(&f.grant(), "{\"v\":1}", 0o600);
    put(&state.join(LIBRARY_GRANT), &lib(C, E), 0o600);
    assert_eq!(Gate::new(&f.data).check(idle(QUIET)), Err(Deny::Invalid));
    assert!(!f.grant().exists() && !state.join(LIBRARY_GRANT).exists());
    assert_eq!(read_latch(&f.night), Ok(Some(NOW as u64)));
}

/// The race with `sleep_grant.py`: while it holds its lock nothing is judged or removed, even with input; a revocation
/// made meanwhile is not lost (the latch needs no lock) and both halves go at the first check after, after a restart too.
#[test]
fn the_writers_lock_is_never_waited_on_and_a_revocation_meanwhile_is_kept() {
    let f = fixture();
    let state = f.pair();
    put(&f.grant(), &mac(C, E), 0o600);
    put(&state.join(LIBRARY_GRANT), &lib(C, E), 0o600);
    let writer = hold(&f.night);
    let mut gate = Gate::new(&f.data);
    assert_eq!(gate.check(idle(30.0)), Err(Deny::Busy), "a grant being published is not judged");
    assert!(f.grant().exists() && state.join(LIBRARY_GRANT).exists());
    assert_eq!(read_latch(&f.night), Ok(None));
    gate.revoke(NOW as u64);
    assert_eq!(read_latch(&f.night), Ok(Some(NOW as u64)), "the revocation is on disk at once");
    assert!(f.grant().exists() && state.join(LIBRARY_GRANT).exists(), "the writer still holds the lock");
    drop(writer);
    let mut restarted = Gate::new(&f.data);
    assert_eq!(restarted.check(idle(QUIET)), Err(Deny::Revoked));
    assert!(!f.grant().exists() && !state.join(LIBRARY_GRANT).exists());
}

#[test]
fn revoke_withdraws_both_halves_now_when_the_lock_is_free() {
    let f = fixture();
    let state = f.pair();
    put(&f.grant(), &mac(C, E), 0o600);
    put(&state.join(LIBRARY_GRANT), &lib(C, E), 0o600);
    let mut gate = Gate::new(&f.data);
    gate.revoke(NOW as u64);
    assert!(!f.grant().exists() && !state.join(LIBRARY_GRANT).exists());
    assert_eq!(gate.check(idle(QUIET)), Err(Deny::Missing));
    // No night folder: kept in memory.
    let mut nowhere = Gate::new(&f.root.join("nowhere"));
    nowhere.revoke(5);
    assert_eq!(nowhere.through, Some(5));
}

/// A Library half left behind by a revocation (the app stopped before removing it) goes at the next check even with no
/// Mac grant; a Library half confirmed after the revocation stays.
#[test]
fn a_library_half_a_revocation_voided_goes_without_a_mac_grant() {
    let f = fixture();
    let state = f.pair();
    write_latch(&f.night, C).unwrap();
    put(&state.join(LIBRARY_GRANT), &lib(C, E), 0o600);
    assert_eq!(Gate::new(&f.data).check(idle(QUIET)), Err(Deny::Missing));
    assert!(!state.join(LIBRARY_GRANT).exists());
    put(&state.join(LIBRARY_GRANT), &lib(C + 1, E), 0o600);
    assert_eq!(Gate::new(&f.data).check(idle(QUIET)), Err(Deny::Missing));
    assert!(state.join(LIBRARY_GRANT).exists());
}

#[test]
fn a_latch_that_is_not_ours_voids_what_came_before_once() {
    let f = fixture();
    put(&f.night.join(REVOKED), "{", 0o600);
    put(&f.grant(), &mac(C, E), 0o600);
    let mut gate = Gate::new(&f.data);
    assert_eq!(gate.check(idle(QUIET)), Err(Deny::Revoked));
    assert!(!f.grant().exists());
    let through = NOW as u64;
    assert_eq!(read_latch(&f.night), Ok(Some(through)), "rewritten as ours");
    f.both(through + 1, through + 3600);
    assert_eq!(gate.check(Probe { now: NOW + 100.0, ..idle(QUIET) }), Ok(g(through + 1, through + 3600)));
    // The latch never moves down.
    gate.latch(&f.night, 7);
    assert_eq!(read_latch(&f.night), Ok(Some(through)));
}

/// The process-wide verdict: a cached grant never outlives its expiry, and a held lock denies even right after an
/// allowed check (nothing positive carries over).
#[test]
fn a_cached_verdict_stops_at_expiry_and_a_held_lock_denies() {
    let f = fixture();
    f.both(C, E);
    assert_eq!(verdict_with(&f.data, NOW, &|| idle(QUIET)), Ok(g(C, E)));
    assert_eq!(verdict_with(&f.data, NOW, &|| idle(30.0)), Ok(g(C, E)), "within the second: cached");
    let at_expiry = Probe { now: E as f64, ..idle(QUIET + 30_000.0) };
    assert_eq!(verdict_with(&f.data, E as f64, &|| at_expiry), Err(Deny::Stale), "at expiry the cache is skipped");
    let f = fixture();
    f.both(C, E);
    assert_eq!(verdict_with(&f.data, NOW, &|| idle(QUIET)), Ok(g(C, E)));
    let writer = hold(&f.night);
    forget(&f.data); // the next check (as after `RECHECK`)
    assert_eq!(verdict_with(&f.data, NOW, &|| idle(QUIET)), Err(Deny::Busy));
    drop(writer);
    forget(&f.data);
    assert_eq!(verdict_with(&f.data, NOW, &|| idle(QUIET)), Ok(g(C, E)));
}

/// `revoke` with the real clock returns at once while the writer holds its lock, and its own thread removes both
/// halves as soon as the lock is free, with no check asking.
#[test]
fn revoke_never_waits_and_finishes_once_the_lock_is_free() {
    let f = fixture();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    f.both(now - 60, now + 3600);
    let writer = hold(&f.night);
    let started = Instant::now();
    revoke(&f.data);
    assert!(started.elapsed() < Duration::from_millis(500), "never blocks on the lock");
    assert!(read_latch(&f.night).unwrap().is_some_and(|t| t >= now - 60), "void on disk at once");
    assert!(f.grant().exists() && f.library().exists());
    std::thread::sleep(Duration::from_millis(200));
    drop(writer);
    let deadline = Instant::now() + Duration::from_secs(5);
    while (f.grant().exists() || f.library().exists()) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!f.grant().exists() && !f.library().exists());
}

/// The latch file's identity: every write replaces it by rename, so a new inode means a new durable write.
fn latch_inode(night: &Path) -> Option<u64> {
    std::fs::symlink_metadata(night.join(REVOKED)).ok().map(|m| m.ino())
}

/// Ordinary daytime: his voice revokes many times with no grant on either side and the lock free. Nothing durable is
/// written (no latch appears, an existing one is never replaced), yet the revocation holds in memory: a stale grant
/// that turns up later is still void, and only then is the latch written, once.
#[test]
fn revoking_with_no_grant_and_the_lock_free_writes_nothing_however_often() {
    let f = fixture();
    let mut gate = Gate::new(&f.data);
    for now in (NOW as u64)..(NOW as u64 + 50) {
        assert!(gate.revoke(now));
    }
    assert_eq!(latch_inode(&f.night), None, "no latch for an empty night folder");
    assert_eq!(gate.check(idle(QUIET)), Err(Deny::Missing));
    assert_eq!(latch_inode(&f.night), None, "a check with nothing to void writes nothing either");
    // A grant confirmed before the last revocation turns up (a stale copy): void, removed, and latched once.
    let last = NOW as u64 + 49;
    f.both(C, E);
    assert_eq!(gate.check(idle(QUIET)), Err(Deny::Revoked));
    assert!(!f.grant().exists() && !f.library().exists());
    assert_eq!(read_latch(&f.night), Ok(Some(last)));
    // With a latch on disk already, more revocations with nothing to void never replace it.
    let inode = latch_inode(&f.night);
    for now in (last + 1)..(last + 20) {
        assert!(gate.revoke(now));
        assert_eq!(gate.check(idle(QUIET)), Err(Deny::Missing));
    }
    assert_eq!(latch_inode(&f.night), inode);
    assert_eq!(read_latch(&f.night), Ok(Some(last)), "the disk latch stays where the last real withdrawal put it");
    // The process-wide entry point with the real clock: the same, twice.
    let other = fixture();
    revoke(&other.data);
    revoke(&other.data);
    assert_eq!(latch_inode(&other.night), None);
}

/// With grants present the revocation is durable and immediate: both halves go, the latch is written once, and a
/// restart still voids a stale copy. Repeating the revocation afterwards (nothing left to void) writes nothing.
#[test]
fn revoking_with_grants_is_durable_and_repeating_it_is_not() {
    let f = fixture();
    f.both(C, E);
    let mut gate = Gate::new(&f.data);
    assert!(gate.revoke(NOW as u64));
    assert!(!f.grant().exists() && !f.library().exists());
    assert_eq!(read_latch(&f.night), Ok(Some(NOW as u64)));
    let inode = latch_inode(&f.night);
    for now in (NOW as u64 + 1)..(NOW as u64 + 20) {
        assert!(gate.revoke(now));
    }
    assert_eq!(latch_inode(&f.night), inode, "no rewrite once nothing is left");
    // Only the Library half left (the app stopped between unlinks): still something to void, so durable.
    put(&f.library(), &lib(C, E), 0o600);
    assert!(gate.revoke(NOW as u64 + 30));
    assert!(!f.library().exists());
    assert_eq!(read_latch(&f.night), Ok(Some(NOW as u64 + 30)));
    // A restart reads the durable latch.
    f.both(C, E);
    assert_eq!(Gate::new(&f.data).check(idle(QUIET)), Err(Deny::Revoked));
    assert!(!f.grant().exists() && !f.library().exists());
}

/// The racing writer: no grant is visible yet but the writer holds its lock (it is publishing). The revocation goes to
/// disk at once (the writer re-reads the latch before each half, and a restart keeps it), and the halves the writer
/// managed to publish meanwhile are withdrawn as soon as the lock is free, by `finish_revoke` or by a restarted gate.
#[test]
fn a_racing_writer_cannot_outlive_a_revocation_that_found_no_grant() {
    for restart in [false, true] {
        let f = fixture();
        let writer = hold(&f.night);
        let mut gate = Gate::new(&f.data);
        assert!(!gate.revoke(NOW as u64), "the lock is held: not finished");
        assert_eq!(read_latch(&f.night), Ok(Some(NOW as u64)), "durable although no grant was visible");
        f.both(C, E); // the writer's halves land while it still holds the lock
        assert!(!gate.finish_revoke(), "still held");
        assert!(f.grant().exists() && f.library().exists());
        drop(writer);
        if restart {
            assert_eq!(Gate::new(&f.data).check(idle(QUIET)), Err(Deny::Revoked));
        } else {
            assert!(gate.finish_revoke());
        }
        assert!(!f.grant().exists() && !f.library().exists());
        // A grant confirmed after the revocation is a new night and stays.
        f.both(NOW as u64 + 1, NOW as u64 + 3600);
        assert_eq!(Gate::new(&f.data).check(Probe { now: NOW + 100.0, ..idle(QUIET) }), Ok(g(NOW as u64 + 1, NOW as u64 + 3600)));
    }
}
