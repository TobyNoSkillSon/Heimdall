use super::*;
use tempfile::TempDir;

fn env(user: &TempDir, id: &str) -> Env {
    Env { user_home: user.path().to_path_buf(), bundle_id: id.into(), data_override: None, home_override: None }
}

#[test]
fn a_blank_public_profile_lives_in_the_users_home_until_a_folder_is_picked() {
    let user = TempDir::new().unwrap();
    // Even with a personal profile on the same Mac, the public edition never reads it.
    fs::create_dir_all(user.path().join("Library/Application Support/Heimdall")).unwrap();
    let loc = resolve_in(&env(&user, PUBLIC_ID));
    assert_eq!((loc.home.as_path(), loc.data.clone(), loc.source), (user.path(), user.path().join(".heimdall"), Source::Fresh));
    assert!(loc.needs_choice());
}

#[test]
fn the_personal_legacy_profile_is_used_in_place_and_never_moved_by_resolving() {
    let user = TempDir::new().unwrap();
    let legacy = user.path().join("Library/Application Support/Heimdall");
    fs::create_dir_all(&legacy).unwrap();
    fs::create_dir(user.path().join("Vault")).unwrap();
    let loc = resolve_in(&env(&user, PERSONAL_ID));
    assert_eq!((loc.data.clone(), loc.home.clone(), loc.source), (legacy.clone(), user.path().join("Vault"), Source::Legacy));
    assert!(legacy.is_dir());
}

#[test]
fn the_environment_wins_so_children_and_tests_share_one_folder() {
    let user = TempDir::new().unwrap();
    let mut e = env(&user, PUBLIC_ID);
    e.data_override = Some("/tmp/d".into());
    e.home_override = Some("/tmp/h".into());
    let loc = resolve_in(&e);
    assert_eq!((loc.home, loc.data, loc.source), ("/tmp/h".into(), "/tmp/d".into(), Source::Env));
}

#[test]
fn editions_keep_separate_pointers() {
    let user = TempDir::new().unwrap();
    assert_ne!(env(&user, PUBLIC_ID).pointer_path(), env(&user, PERSONAL_ID).pointer_path());
    set_home(&env(&user, PUBLIC_ID), Path::new("/Users/someone/Notes")).unwrap();
    assert_eq!(resolve_in(&env(&user, PUBLIC_ID)).data, PathBuf::from("/Users/someone/Notes/.heimdall"));
    assert_eq!(resolve_in(&env(&user, PERSONAL_ID)).source, Source::Fresh);
}

#[test]
fn a_move_waits_for_the_next_start_and_is_one_rename_on_the_same_volume() {
    let user = TempDir::new().unwrap();
    let e = env(&user, PUBLIC_ID);
    let old = resolve_in(&e);
    fs::create_dir_all(old.data.join("logs")).unwrap();
    fs::write(old.data.join("settings.json"), b"{}").unwrap();
    let home = user.path().join("Notes");
    fs::create_dir(&home).unwrap();
    let plan = plan_move(&e, &old, &home).unwrap();
    assert!(plan.same_volume);
    assert_eq!(plan.bytes, 2);
    assert!(!plan.leave_link);
    request_move(&e, &old, &plan).unwrap();
    // Before the restart the files have not moved and resolving still finds them.
    let waiting = resolve_in(&e);
    assert_eq!((waiting.data.clone(), waiting.home.clone()), (plan.from.clone(), old.home.clone()));
    assert!(old.data.join("settings.json").is_file());
    let applied = apply_pending(&e).unwrap().unwrap();
    let to = fs::canonicalize(&home).unwrap().join(".heimdall");
    assert_eq!(applied, Applied::Renamed { from: plan.from.clone(), to: to.clone() });
    assert!(to.join("settings.json").is_file() && !old.data.exists());
    let now = resolve_in(&e);
    assert_eq!((now.data, now.source), (to, Source::Pointer));
    assert_eq!(apply_pending(&e).unwrap(), None, "applied once");
}

#[test]
fn the_legacy_profile_leaves_a_link_behind_for_tools_that_name_the_old_folder() {
    let user = TempDir::new().unwrap();
    let e = env(&user, PERSONAL_ID);
    let legacy = e.legacy_data();
    fs::create_dir_all(legacy.join("archive")).unwrap();
    fs::write(legacy.join("archive/a"), b"abc").unwrap();
    let vault = user.path().join("Vault");
    fs::create_dir(&vault).unwrap();
    let old = resolve_in(&e);
    let plan = plan_move(&e, &old, &vault).unwrap();
    assert!(plan.leave_link);
    request_move(&e, &old, &plan).unwrap();
    apply_pending(&e).unwrap();
    let to = fs::canonicalize(&vault).unwrap().join(".heimdall");
    assert_eq!(fs::read(legacy.join("archive/a")).unwrap(), b"abc", "the old path still reads through the link");
    assert!(fs::symlink_metadata(&legacy).unwrap().file_type().is_symlink());
    assert_eq!(resolve_in(&e).data, to);
}

#[test]
fn a_move_into_an_existing_heimdall_folder_is_refused_and_nothing_moves() {
    let user = TempDir::new().unwrap();
    let e = env(&user, PUBLIC_ID);
    let old = resolve_in(&e);
    fs::create_dir_all(&old.data).unwrap();
    fs::write(old.data.join("x"), b"1").unwrap();
    let home = user.path().join("Other");
    fs::create_dir_all(home.join(".heimdall")).unwrap();
    fs::write(home.join(".heimdall/y"), b"2").unwrap();
    assert!(plan_move(&e, &old, &home).unwrap_err().contains("already has"));
    // A folder that appears between the request and the start is refused at the start too.
    fs::remove_file(home.join(".heimdall/y")).unwrap();
    let plan = plan_move(&e, &old, &home).unwrap();
    request_move(&e, &old, &plan).unwrap();
    fs::write(home.join(".heimdall/y"), b"2").unwrap();
    assert!(apply_pending(&e).is_err());
    assert!(old.data.join("x").is_file());
    let after = read_pointer(&e).unwrap();
    assert_eq!((after.pending, after.data), (None, Some(plan.from.clone())), "the pending move is dropped, the files stay found");
    assert_eq!(resolve_in(&e).data, plan.from);
}

#[test]
fn a_move_interrupted_after_the_rename_finishes_at_the_next_start() {
    let user = TempDir::new().unwrap();
    let e = env(&user, PUBLIC_ID);
    let old = resolve_in(&e);
    fs::create_dir_all(&old.data).unwrap();
    let home = user.path().join("Notes");
    fs::create_dir(&home).unwrap();
    let plan = plan_move(&e, &old, &home).unwrap();
    request_move(&e, &old, &plan).unwrap();
    fs::rename(&old.data, &plan.to).unwrap(); // the crash: files moved, pointer not yet written
    assert_eq!(apply_pending(&e).unwrap(), Some(Applied::Finished { to: plan.to.clone() }));
    assert_eq!(resolve_in(&e).data, plan.to);
}

#[test]
fn home_inside_heimdalls_own_folder_or_a_missing_folder_is_refused() {
    let user = TempDir::new().unwrap();
    let e = env(&user, PUBLIC_ID);
    let old = resolve_in(&e);
    fs::create_dir_all(old.data.join("inner")).unwrap();
    assert!(plan_move(&e, &old, &old.data.join("inner")).is_err());
    assert!(plan_move(&e, &old, &user.path().join("missing")).is_err());
    assert!(plan_move(&e, &old, Path::new("relative")).is_err());
}

#[test]
fn copy_tree_keeps_bytes_links_and_counts() {
    let a = TempDir::new().unwrap();
    let src = a.path().join("src");
    fs::create_dir_all(src.join("d")).unwrap();
    fs::write(src.join("d/f"), vec![7u8; 1000]).unwrap();
    std::os::unix::fs::symlink("d/f", src.join("l")).unwrap();
    let dst = a.path().join("dst");
    assert_eq!(copy_tree(&src, &dst).unwrap(), 1000);
    assert_eq!(tree_stats(&src).unwrap(), tree_stats(&dst).unwrap());
    assert!(fs::symlink_metadata(dst.join("l")).unwrap().file_type().is_symlink());
}

#[test]
fn the_bundle_id_is_read_from_info_plist() {
    let plist = format!("<dict>\n\t<key>CFBundleIdentifier</key>\n\t<string>{PUBLIC_ID}</string>\n</dict>");
    assert_eq!(plist_string(&plist, "CFBundleIdentifier").as_deref(), Some(PUBLIC_ID));
}

/// Review, 27 Oct: a data folder that is a link moves the folder it points at; nothing is left behind the link.
#[test]
fn a_linked_data_folder_moves_the_real_folder() {
    let user = TempDir::new().unwrap();
    let e = env(&user, PUBLIC_ID);
    let real = user.path().join("Elsewhere/heimdall-files");
    fs::create_dir_all(&real).unwrap();
    fs::write(real.join("settings.json"), b"{}").unwrap();
    std::os::unix::fs::symlink(&real, user.path().join(".heimdall")).unwrap();
    let old = resolve_in(&e);
    let home = user.path().join("Notes");
    fs::create_dir(&home).unwrap();
    let plan = plan_move(&e, &old, &home).unwrap();
    request_move(&e, &old, &plan).unwrap();
    assert!(matches!(apply_pending(&e).unwrap(), Some(Applied::Renamed { .. })));
    assert!(plan.to.join("settings.json").is_file());
}

/// Review, 27 Oct: a second move after a legacy move keeps the old path's link pointing at the files.
#[test]
fn a_second_move_repoints_the_legacy_link() {
    let user = TempDir::new().unwrap();
    let e = env(&user, PERSONAL_ID);
    fs::create_dir_all(e.legacy_data()).unwrap();
    fs::write(e.legacy_data().join("a"), b"1").unwrap();
    let sentinel = e.legacy_data().with_file_name(".Heimdall-link");
    fs::write(&sentinel, b"safe").unwrap();
    for name in ["Vault", "Notes"] {
        fs::create_dir(user.path().join(name)).unwrap();
        let old = resolve_in(&e);
        let plan = plan_move(&e, &old, &user.path().join(name)).unwrap();
        request_move(&e, &old, &plan).unwrap();
        apply_pending(&e).unwrap();
    }
    assert_eq!(fs::read(e.legacy_data().join("a")).unwrap(), b"1");
    assert!(fs::read_link(e.legacy_data()).unwrap().ends_with("Notes/.heimdall"));
    assert_eq!(fs::read(sentinel).unwrap(), b"safe");
}

/// Review, 27 Oct: when the pointer could not be rewritten after the files moved, resolving finds them at the new place.
#[test]
fn files_that_moved_before_the_pointer_was_rewritten_are_found() {
    let user = TempDir::new().unwrap();
    let e = env(&user, PUBLIC_ID);
    let old = resolve_in(&e);
    fs::create_dir_all(&old.data).unwrap();
    let home = user.path().join("Notes");
    fs::create_dir(&home).unwrap();
    let plan = plan_move(&e, &old, &home).unwrap();
    request_move(&e, &old, &plan).unwrap();
    fs::rename(&plan.from, &plan.to).unwrap();
    assert_eq!(resolve_in(&e).data, plan.to);
}

/// A cargo test binary that names no folder gets its own, never the user's profile (31 Oct, the archive lock stall).
#[test]
fn a_test_binary_never_resolves_to_the_users_profile() {
    assert!(test_folder(Path::new("/x/target/debug/deps/heimdall-0123abcd")).is_some());
    assert!(test_folder(Path::new("/x/target/test/debug/deps/app-0123abcd")).is_some());
    assert!(test_folder(Path::new("/Users/t/Applications/Heimdall.app/Contents/MacOS/Heimdall")).is_none());
    assert!(test_folder(Path::new("/x/target/debug/heimdall-ui-demo")).is_none(), "lab binaries keep their own rules");
    // Review 1203 #6: any build folder, by cargo's hash suffix on a binary in `deps`.
    assert!(test_folder(Path::new("/x/target-lane/debug/deps/heimdall-0123456789abcdef")).is_some());
    assert!(test_folder(Path::new("/x/lane-build/release/deps/heimdall_home-fedcba9876543210")).is_some());
    assert!(test_folder(Path::new("/x/target-lane/debug/deps/app-0123abcd")).is_none(), "not cargo's hash");
    assert!(test_folder(Path::new("/x/target-lane/debug/deps/app-0123456789ABCDEF")).is_none(), "cargo's hash is lowercase");
    assert!(test_folder(Path::new("/x/target-lane/debug/heimdall-0123456789abcdef")).is_none(), "not in deps");
    assert!(test_folder(Path::new("/x/deps/-0123456789abcdef")).is_none(), "no crate name");
    if std::env::var_os("HEIMDALL_DATA").is_none() {
        let env = Env::current();
        let data = env.data_override.clone().expect("this test binary has a folder of its own");
        assert!(data.starts_with(std::env::temp_dir()), "{}", data.display());
        assert!(!data.starts_with(env.legacy_data()) && !data.starts_with(env.user_home.join(DIR)));
    }
}

// ---- t3native ----
#[test]
fn heimdall_t3_has_its_own_pointer_and_fresh_folder_never_the_personal_or_public_one() {
    let user = TempDir::new().unwrap();
    std::fs::create_dir_all(user.path().join("Library/Application Support/Heimdall")).unwrap();
    let t3 = env(&user, T3_ID);
    let loc = resolve_in(&t3);
    assert_eq!((loc.data.clone(), loc.source), (user.path().join("Library/Application Support/Heimdall Data"), Source::Fresh));
    assert!(!t3.personal());
    assert_eq!(t3.pointer_path(), user.path().join("Library/Application Support/dev.heimdall.t3app/home.json"));
    assert_ne!(resolve_in(&env(&user, PUBLIC_ID)).data, loc.data);
    assert_ne!(resolve_in(&env(&user, PERSONAL_ID)).data, loc.data);
}
#[test]
fn a_binary_outside_a_bundle_takes_this_builds_edition() {
    assert_eq!(FALLBACK_ID, if cfg!(feature = "t3-identity") { T3_ID } else { PERSONAL_ID });
}

/// Review 20 Nov, F02: Heimdall T3 and the public edition choosing the same home, in both orders, each keep their own
/// folder; neither move is refused or taken over by the other's folder.
#[test]
fn heimdall_t3_and_alpha_choosing_the_same_home_keep_separate_folders_in_either_order() {
    for t3_first in [true, false] {
        let user = TempDir::new().unwrap();
        let home = user.path().join("Vault");
        fs::create_dir(&home).unwrap();
        let real = fs::canonicalize(&home).unwrap();
        let order: Vec<&str> = if t3_first { vec![T3_ID, PUBLIC_ID] } else { vec![PUBLIC_ID, T3_ID] };
        for id in order {
            let e = env(&user, id);
            let old = resolve_in(&e);
            fs::create_dir_all(&old.data).unwrap();
            fs::write(old.data.join("settings.json"), id.as_bytes()).unwrap();
            let plan = plan_move(&e, &old, &home).unwrap();
            assert_eq!(plan.to, real.join(dir_for(&e)), "{id}");
            request_move(&e, &old, &plan).unwrap();
            assert!(matches!(apply_pending(&e).unwrap(), Some(Applied::Renamed { .. })), "{id}");
        }
        assert_eq!(fs::read(real.join(T3_DIR).join("settings.json")).unwrap(), T3_ID.as_bytes());
        assert_eq!(fs::read(real.join(DIR).join("settings.json")).unwrap(), PUBLIC_ID.as_bytes());
        assert_eq!(resolve_in(&env(&user, T3_ID)).data, real.join(T3_DIR));
        assert_eq!(resolve_in(&env(&user, PUBLIC_ID)).data, real.join(DIR));
    }
}

/// F02: an interrupted Heimdall T3 move is found again at `<home>/.heimdall-t3`, and a home set with nothing to move
/// resolves there too, never to `<home>/.heimdall`.
#[test]
fn heimdall_t3s_interrupted_move_and_a_set_home_resolve_to_its_own_folder() {
    let user = TempDir::new().unwrap();
    let e = env(&user, T3_ID);
    let old = resolve_in(&e);
    fs::create_dir_all(&old.data).unwrap();
    let home = user.path().join("Notes");
    fs::create_dir(&home).unwrap();
    let plan = plan_move(&e, &old, &home).unwrap();
    assert!(plan.to.ends_with(T3_DIR));
    request_move(&e, &old, &plan).unwrap();
    fs::rename(&old.data, &plan.to).unwrap();
    assert_eq!(resolve_in(&e).data, plan.to, "found before the pointer is rewritten");
    assert_eq!(apply_pending(&e).unwrap(), Some(Applied::Finished { to: plan.to.clone() }));
    let other = TempDir::new().unwrap();
    let e2 = env(&other, T3_ID);
    set_home(&e2, &home).unwrap();
    assert_eq!(resolve_in(&e2).data, home.join(T3_DIR));
}

fn queued(user: &TempDir) -> (Env, MovePlan) {
    let e = env(user, PUBLIC_ID);
    let old = resolve_in(&e);
    fs::create_dir(&old.data).unwrap();
    fs::write(old.data.join("x"), b"mine").unwrap();
    let dest = user.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let plan = plan_move(&e, &old, &dest).unwrap();
    request_move(&e, &old, &plan).unwrap();
    (e, plan)
}

fn across(e: &Env, plan: &MovePlan, fail_commit: bool) -> Result<Option<Applied>, String> {
    apply_with(e, |p| fs::symlink_metadata(p), |p| Some(if p == plan.from { 1 } else { 2 }), |env, ptr| {
        if fail_commit { Err("interrupted commit".into()) } else { write_pointer(env, ptr) }
    })
}

#[test]
fn equal_size_collision_is_not_a_copy_receipt() {
    let user = TempDir::new().unwrap();
    let (e, p) = queued(&user);
    let before = read_pointer(&e);
    fs::create_dir(&p.to).unwrap();
    fs::write(p.to.join("x"), b"oops").unwrap();
    assert!(across(&e, &p, false).is_err());
    assert_eq!(before, read_pointer(&e));
    assert_eq!(fs::read(p.from.join("x")).unwrap(), b"mine");
    assert_eq!(fs::read(p.to.join("x")).unwrap(), b"oops");
}

#[test]
fn interrupted_copy_checks_identity_and_bytes_before_finishing() {
    let user = TempDir::new().unwrap();
    let (e, p) = queued(&user);
    assert_eq!(across(&e, &p, true).unwrap_err(), "interrupted commit");
    let saved = p.to_home.join("saved");
    fs::rename(&p.to, &saved).unwrap();
    fs::create_dir(&p.to).unwrap();
    assert!(across(&e, &p, false).is_err());
    fs::remove_dir(&p.to).unwrap();
    fs::rename(&saved, &p.to).unwrap();
    for root in [&p.from, &p.to] {
        fs::write(root.join("x"), b"oops").unwrap();
        assert!(across(&e, &p, false).is_err());
        assert_eq!(resolve_in(&e).data, p.from);
        fs::write(root.join("x"), b"mine").unwrap();
    }
    assert_eq!(across(&e, &p, false).unwrap(), Some(Applied::Finished { to: p.to.clone() }));
    assert_eq!(fs::read(p.from.join("x")).unwrap(), b"mine");
    assert_eq!(fs::read(p.to.join("x")).unwrap(), b"mine");
    assert_eq!(apply_pending(&e).unwrap(), None);
}

#[test]
fn failed_copy_preserves_unowned_staging_and_retries() {
    let user = TempDir::new().unwrap();
    let (e, p) = queued(&user);
    let partial = p.to_home.join(".heimdall.partial");
    fs::create_dir(&partial).unwrap();
    fs::write(partial.join("keep"), b"safe").unwrap();
    let socket = p.from.join("sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    assert!(across(&e, &p, false).is_err());
    assert_eq!(fs::read(partial.join("keep")).unwrap(), b"safe");
    drop(listener);
    fs::remove_file(socket).unwrap();
    assert!(matches!(across(&e, &p, false), Ok(Some(Applied::Copied { .. }))));
    assert_eq!(fs::read(partial.join("keep")).unwrap(), b"safe");
}

#[test]
fn unavailable_source_never_becomes_an_empty_move_or_unrelated_profile() {
    let user = TempDir::new().unwrap();
    let (e, p) = queued(&user);
    let before = read_pointer(&e);
    assert!(apply_with(&e, |_| Err(std::io::ErrorKind::PermissionDenied.into()), device, write_pointer).is_err());
    assert_eq!(read_pointer(&e), before);
    let offline = user.path().join("offline");
    fs::rename(&p.from, &offline).unwrap();
    assert!(source_present(&p).is_err());
    assert!(apply_pending(&e).is_err());
    assert!(set_home(&e, &p.to_home).is_err());
    fs::create_dir(&p.to).unwrap();
    assert!(apply_pending(&e).is_err());
    assert_eq!(read_pointer(&e), before);
    assert_eq!(resolve_in(&e).data, p.from);
    fs::rename(offline, &p.from).unwrap();
    assert!(matches!(apply_pending(&e), Ok(Some(Applied::Renamed { .. }))));
}

#[test]
fn planning_never_truncates_existing_probes_or_their_targets() {
    for link in [false, true] {
        let user = TempDir::new().unwrap();
        let e = env(&user, PUBLIC_ID);
        let home = user.path().join("dest");
        fs::create_dir(&home).unwrap();
        let probe = home.join(format!(".heimdall-probe-{}", std::process::id()));
        let target = user.path().join("keep");
        fs::write(&target, b"safe").unwrap();
        if link { std::os::unix::fs::symlink(&target, &probe).unwrap(); }
        else { fs::write(&probe, b"safe").unwrap(); }
        assert!(plan_move(&e, &resolve_in(&e), &home).is_err());
        assert_eq!(probe.is_symlink(), link);
        assert_eq!(fs::read(probe).unwrap(), b"safe");
        assert_eq!(fs::read(target).unwrap(), b"safe");
    }
}

#[test]
fn cross_volume_commit_never_cleans_up_a_mutable_source() {
    for retry in [false, true] {
        for replace in [false, true] {
            for id in [PUBLIC_ID, PERSONAL_ID] {
                let user = TempDir::new().unwrap();
                let e = env(&user, id);
                if id == PERSONAL_ID { fs::create_dir_all(e.legacy_data()).unwrap(); }
                let old = resolve_in(&e);
                fs::create_dir_all(&old.data).unwrap();
                fs::write(old.data.join("original"), b"mine").unwrap();
                let dest = user.path().join("dest");
                fs::create_dir(&dest).unwrap();
                let p = plan_move(&e, &old, &dest).unwrap();
                assert_eq!(p.leave_link, id == PERSONAL_ID);
                request_move(&e, &old, &p).unwrap();
                if retry { assert_eq!(across(&e, &p, true).unwrap_err(), "interrupted commit"); }
                let saved = user.path().join("saved");
                let applied = apply_with(&e, |path| fs::symlink_metadata(path), |path| Some(if path == p.from { 1 } else { 2 }), |env, ptr| {
                    write_pointer(env, ptr)?;
                    if replace {
                        fs::rename(&p.from, &saved).unwrap();
                        fs::create_dir(&p.from).unwrap();
                    }
                    fs::write(p.from.join("late"), b"new").unwrap();
                    Ok(())
                }).unwrap().unwrap();
                assert_eq!(matches!(applied, Applied::Finished { .. }), retry);
                assert!(!p.from.is_symlink());
                assert_eq!(fs::read(p.from.join("late")).unwrap(), b"new");
                let original = if replace { &saved } else { &p.from };
                assert_eq!(fs::read(original.join("original")).unwrap(), b"mine");
                assert_eq!(resolve_in(&e).data, p.to);
                assert_eq!(fs::read(p.to.join("original")).unwrap(), b"mine");
            }
        }
    }
}

#[test]
fn pointer_write_retries_occupied_names_without_following_links() {
    for link in [false, true] {
        let user = TempDir::new().unwrap();
        let e = env(&user, PUBLIC_ID);
        fs::create_dir_all(e.pointer_dir()).unwrap();
        let target = user.path().join("keep");
        fs::write(&target, b"safe").unwrap();
        let pid = std::process::id();
        let names = [format!(".{POINTER}.{pid}"), format!(".heimdall-temp-{pid}-0")];
        for name in &names {
            let path = e.pointer_dir().join(name);
            if link { std::os::unix::fs::symlink(&target, path).unwrap(); }
            else { fs::write(path, b"safe").unwrap(); }
        }
        set_home(&e, user.path()).unwrap();
        assert_eq!(read_pointer(&e).unwrap().home, user.path());
        for name in names {
            let path = e.pointer_dir().join(name);
            assert_eq!(path.is_symlink(), link);
            assert_eq!(fs::read(path).unwrap(), b"safe");
        }
        assert_eq!(fs::read(target).unwrap(), b"safe");
    }
}

#[test]
fn startup_requires_the_recorded_source_until_a_move_finishes() {
    let user = TempDir::new().unwrap();
    let (e, p) = queued(&user);
    ensure_available(&e).unwrap();
    let original = read_pointer(&e).unwrap();
    let mut unknown = original.clone();
    unknown.pending.as_mut().unwrap().source_id = None;
    write_pointer(&e, &unknown).unwrap();
    assert!(ensure_available(&e).is_err());
    write_pointer(&e, &original).unwrap();
    let offline = user.path().join("offline");
    fs::rename(&p.from, &offline).unwrap();
    assert!(ensure_available(&e).is_err());
    fs::create_dir(&p.from).unwrap();
    assert!(ensure_available(&e).is_err());
    fs::rename(&p.from, user.path().join("replacement")).unwrap();
    let saved_parent = user.path().join("loop-parent");
    std::os::unix::fs::symlink(&saved_parent, &saved_parent).unwrap();
    let mut inaccessible = original.clone();
    let blocked = saved_parent.join("profile");
    inaccessible.data = Some(blocked.clone());
    inaccessible.pending.as_mut().unwrap().from = blocked;
    write_pointer(&e, &inaccessible).unwrap();
    assert!(ensure_available(&e).is_err());
    write_pointer(&e, &original).unwrap();
    fs::rename(offline, &p.from).unwrap();
    ensure_available(&e).unwrap();
    assert!(matches!(apply_pending(&e), Ok(Some(Applied::Renamed { .. }))));
    ensure_available(&e).unwrap();
}

#[test]
fn startup_distinguishes_absent_pointer_from_invalid_or_inaccessible_pointer() {
    let user = TempDir::new().unwrap();
    let e = env(&user, PUBLIC_ID);
    ensure_available(&e).unwrap();
    fs::create_dir_all(e.pointer_dir()).unwrap();
    for bytes in ["{", r#"{"home":"relative"}"#] {
        fs::write(e.pointer_path(), bytes).unwrap();
        assert!(ensure_available(&e).is_err());
        assert!(apply_pending(&e).is_err());
    }
    fs::rename(e.pointer_path(), user.path().join("bad")).unwrap();
    std::os::unix::fs::symlink(e.pointer_path(), e.pointer_path()).unwrap();
    assert!(ensure_available(&e).is_err());
    fs::rename(e.pointer_path(), user.path().join("loop")).unwrap();
    set_home(&e, user.path()).unwrap();
    ensure_available(&e).unwrap();
}
