//! The rename of `Heimdall T3`'s data folder (rename.rs), on temp folders laid out as a user's home: a fresh install,
//! existing data with and without a pointer, a taken new name, a start stopped at each step, a rerun, and the rollback
//! script undoing it byte for byte.
use super::*;
use crate::{resolve_in, Source, PERSONAL_ID, PUBLIC_ID};
use std::os::unix::fs::MetadataExt;
use tempfile::TempDir;

fn env(user: &TempDir) -> Env {
    Env { user_home: user.path().to_path_buf(), bundle_id: T3_ID.into(), data_override: None, home_override: None }
}
fn ino(p: &Path) -> u64 {
    fs::symlink_metadata(p).unwrap().ino()
}
/// A `Heimdall T3` folder with an archive file, a settings file and a pointer naming it (as on the user's Mac).
fn t3_folder(user: &TempDir, pointer: bool) -> (Places, Vec<u8>) {
    let p = places(&env(user));
    fs::create_dir_all(p.before.join("archive/packs")).unwrap();
    fs::write(p.before.join("archive/packs/0001.pack"), b"archive bytes \x00\x01\x02").unwrap();
    fs::write(p.before.join("settings.json"), b"{\"launch_at_login\": true}\n").unwrap();
    let mut bytes = vec![];
    if pointer {
        let e = env(user);
        fs::create_dir_all(e.pointer_dir()).unwrap();
        bytes = format!("{{\n  \"home\": \"{}\",\n  \"data\": \"{}\"\n}}", user.path().join("Vault").display(), p.before.display()).into_bytes();
        fs::write(e.pointer_path(), &bytes).unwrap();
    }
    (p, bytes)
}
fn pointer_data(user: &TempDir) -> Option<PathBuf> {
    read_pointer(&env(user)).and_then(|p| p.data)
}

#[test]
fn a_fresh_install_has_nothing_to_rename_and_starts_in_heimdall_data() {
    let user = TempDir::new().unwrap();
    assert_eq!(migrate(&env(&user)), Outcome::NotHere(NO_FOLDER));
    let loc = resolve_in(&env(&user));
    assert_eq!((loc.data, loc.source), (user.path().join(T3_DATA), Source::Fresh));
    assert!(!exists_at_all(&user.path().join(BEFORE)), "nothing made");
}

#[test]
fn existing_data_is_renamed_in_place_with_a_link_back_and_the_pointer_rewritten() {
    let user = TempDir::new().unwrap();
    let (p, before_ptr) = t3_folder(&user, true);
    let (dir_ino, pack_ino) = (ino(&p.before), ino(&p.before.join("archive/packs/0001.pack")));
    let out = migrate(&env(&user));
    assert_eq!(out, Outcome::Renamed { from: p.before.clone(), to: p.after.clone() });
    assert!(out.line().unwrap().contains("Heimdall T3 -> "), "{out:?}");
    // In place: the same folder and files (inodes), the same bytes.
    assert_eq!((ino(&p.after), ino(&p.after.join("archive/packs/0001.pack"))), (dir_ino, pack_ino));
    assert_eq!(fs::read(p.after.join("archive/packs/0001.pack")).unwrap(), b"archive bytes \x00\x01\x02");
    // The old name is a link to the new folder, so every path written before still works.
    assert_eq!(fs::read_link(&p.before).unwrap(), p.after);
    assert_eq!(fs::read(p.before.join("settings.json")).unwrap(), b"{\"launch_at_login\": true}\n");
    assert!(!exists_at_all(&p.link_temp));
    // The pointer names the new folder and keeps its home; its old bytes are kept for the rollback.
    let e = env(&user);
    let ptr = read_pointer(&e).unwrap();
    assert_eq!((ptr.data, ptr.home, ptr.pending), (Some(p.after.clone()), user.path().join("Vault"), None));
    assert_eq!(fs::read(e.pointer_dir().join(POINTER_BEFORE)).unwrap(), before_ptr);
    let marker = read_marker(&p.after).unwrap();
    assert_eq!((marker["state"].as_str(), marker["from"].as_str()), (Some("done"), Some(p.before.to_str().unwrap())));
    let loc = resolve_in(&e);
    assert_eq!((loc.data, loc.source), (p.after.clone(), Source::Pointer));
}

#[test]
fn a_folder_without_a_pointer_is_renamed_and_no_pointer_is_written() {
    let user = TempDir::new().unwrap();
    let (p, _) = t3_folder(&user, false);
    assert!(matches!(migrate(&env(&user)), Outcome::Renamed { .. }));
    assert!(!env(&user).pointer_path().exists(), "Setup's home step still shows");
    assert!(!env(&user).pointer_dir().join(POINTER_BEFORE).exists());
    let loc = resolve_in(&env(&user));
    assert_eq!((loc.data, loc.source), (p.after, Source::Fresh));
}

#[test]
fn a_taken_new_name_is_never_merged_into_and_nothing_moves() {
    for dangling in [false, true] {
        let user = TempDir::new().unwrap();
        let (p, before_ptr) = t3_folder(&user, true);
        if dangling {
            std::os::unix::fs::symlink(user.path().join("nowhere"), &p.after).unwrap();
        } else {
            fs::create_dir_all(&p.after).unwrap();
            fs::write(p.after.join("someone-elses.txt"), b"theirs").unwrap();
        }
        let dir_ino = ino(&p.before);
        let out = migrate(&env(&user));
        assert!(matches!(&out, Outcome::Refused(why) if why.contains("never merged")), "{out:?}");
        assert_eq!(ino(&p.before), dir_ino);
        assert!(real_dir(&p.before) && !p.before.join(MARKER).exists() && !exists_at_all(&p.link_temp));
        assert_eq!(fs::read(env(&user).pointer_path()).unwrap(), before_ptr, "pointer untouched");
        assert!(!env(&user).pointer_dir().join(POINTER_BEFORE).exists());
        if !dangling {
            assert_eq!(fs::read_dir(&p.after).unwrap().count(), 1, "their folder untouched");
        }
        assert_eq!(resolve_in(&env(&user)).data, p.before, "the app stays on Heimdall T3");
    }
}

#[test]
fn without_a_pointer_a_taken_new_name_keeps_the_app_on_its_real_folder() {
    let user = TempDir::new().unwrap();
    let (p, _) = t3_folder(&user, false);
    fs::create_dir_all(&p.after).unwrap();
    assert!(matches!(migrate(&env(&user)), Outcome::Refused(_)));
    assert_eq!(resolve_in(&env(&user)).data, p.before);
}

#[test]
fn a_start_stopped_after_the_rename_itself_is_finished_by_the_next() {
    let user = TempDir::new().unwrap();
    let (p, _) = t3_folder(&user, true);
    // Steps 1-3 by hand, as a start that stopped right after `rename(2)` leaves it.
    let e = env(&user);
    fs::write(p.before.join(MARKER), marker_bytes("renaming", &p, &e.pointer_path(), None)).unwrap();
    std::os::unix::fs::symlink(&p.after, &p.link_temp).unwrap();
    fs::rename(&p.before, &p.after).unwrap();
    // Meanwhile anything that resolves (the CLI) already finds the folder.
    assert_eq!(resolve_in(&e).data, p.after);
    let out = migrate(&e);
    assert!(matches!(&out, Outcome::Finished { what, .. } if what.contains("link") && what.contains("pointer")), "{out:?}");
    assert_eq!(fs::read_link(&p.before).unwrap(), p.after);
    assert!(!exists_at_all(&p.link_temp));
    assert_eq!(pointer_data(&user), Some(p.after.clone()));
    assert_eq!(read_marker(&p.after).unwrap()["state"], "done");
    assert_eq!(migrate(&e), Outcome::Already { to: p.after });
}

#[test]
fn a_start_stopped_before_the_pointer_was_rewritten_is_finished_by_the_next() {
    let user = TempDir::new().unwrap();
    let (p, _) = t3_folder(&user, true);
    let e = env(&user);
    fs::write(p.before.join(MARKER), marker_bytes("renaming", &p, &e.pointer_path(), None)).unwrap();
    fs::rename(&p.before, &p.after).unwrap();
    std::os::unix::fs::symlink(&p.after, &p.before).unwrap();
    assert_eq!(resolve_in(&e).data, p.after, "the link is this rename's: the new folder is used");
    let out = migrate(&e);
    assert!(matches!(&out, Outcome::Finished { what, .. } if what == "the pointer, the marker"), "{out:?}");
    assert_eq!(pointer_data(&user), Some(p.after));
}

#[test]
fn a_start_stopped_before_the_rename_renames_from_the_start() {
    let user = TempDir::new().unwrap();
    let (p, _) = t3_folder(&user, true);
    let e = env(&user);
    // Step 1 and a stale temporary link: the folder never moved.
    fs::write(p.before.join(MARKER), marker_bytes("renaming", &p, &e.pointer_path(), None)).unwrap();
    std::os::unix::fs::symlink(user.path().join("stale"), &p.link_temp).unwrap();
    assert_eq!(resolve_in(&e).data, p.before);
    assert!(matches!(migrate(&e), Outcome::Renamed { .. }));
    assert_eq!(fs::read_link(&p.before).unwrap(), p.after);
}

#[test]
fn a_rerun_changes_nothing() {
    let user = TempDir::new().unwrap();
    let (p, _) = t3_folder(&user, true);
    let e = env(&user);
    assert!(matches!(migrate(&e), Outcome::Renamed { .. }));
    let (ptr, marker, link) = (fs::read(e.pointer_path()).unwrap(), fs::read(p.after.join(MARKER)).unwrap(), ino(&p.before));
    for _ in 0..3 {
        assert_eq!(migrate(&e), Outcome::Already { to: p.after.clone() });
    }
    assert_eq!((fs::read(e.pointer_path()).unwrap(), fs::read(p.after.join(MARKER)).unwrap(), ino(&p.before)), (ptr, marker, link));
}

#[test]
fn only_the_t3_edition_on_its_own_folder_renames() {
    let user = TempDir::new().unwrap();
    let (p, _) = t3_folder(&user, true);
    for id in [PERSONAL_ID, PUBLIC_ID] {
        let mut e = env(&user);
        e.bundle_id = id.into();
        assert!(matches!(migrate(&e), Outcome::NotHere(_)));
    }
    let mut e = env(&user);
    e.data_override = Some(user.path().join("lab"));
    assert!(matches!(migrate(&e), Outcome::NotHere(_)), "a lab --data-dir run");
    assert!(real_dir(&p.before) && !exists_at_all(&p.after));
}

#[test]
fn a_link_a_waiting_move_an_unreadable_or_other_pointer_never_renames() {
    // The old name is a link somewhere else.
    let user = TempDir::new().unwrap();
    let p = places(&env(&user));
    fs::create_dir_all(user.path().join("elsewhere")).unwrap();
    fs::create_dir_all(p.before.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(user.path().join("elsewhere"), &p.before).unwrap();
    assert!(matches!(migrate(&env(&user)), Outcome::Refused(why) if why.contains("is a link")));
    assert!(!exists_at_all(&p.after));
    // A home move waiting in the pointer.
    let user = TempDir::new().unwrap();
    let (p, _) = t3_folder(&user, false);
    let e = env(&user);
    crate::write_pointer(&e, &Pointer { home: user.path().into(), data: Some(p.before.clone()), pending: Some(crate::Move { from: p.before.clone(), to_home: user.path().join("H"), leave_link: false }) }).unwrap();
    assert!(matches!(migrate(&e), Outcome::Refused(why) if why.contains("home move")));
    assert!(real_dir(&p.before));
    // A pointer that cannot be read.
    fs::write(e.pointer_path(), b"{not json").unwrap();
    assert!(matches!(migrate(&e), Outcome::Refused(why) if why.contains("cannot be read")));
    // A pointer naming a picked home's folder: the folder there is not renamed, nor `Heimdall T3`.
    crate::write_pointer(&e, &Pointer { home: user.path().join("H"), data: None, pending: None }).unwrap();
    assert_eq!(migrate(&e), Outcome::NotHere(ELSEWHERE));
    assert!(real_dir(&p.before) && !exists_at_all(&p.after));
}

/// The rollback script undoes the rename byte for byte, the build before the rename then finds its folder by the old
/// pointer, and a renamed build run again renames again. Runs `scripts/rename_t3_data.sh` on the same temp home.
#[test]
#[ignore = "runs scripts/rename_t3_data.sh, the personal edition's data-folder rename script, which is not in the public repository"]
fn the_rollback_script_undoes_it_and_a_later_start_renames_again() {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/rename_t3_data.sh");
    let user = TempDir::new().unwrap();
    let (p, before_ptr) = t3_folder(&user, true);
    let (dir_ino, pack_ino) = (ino(&p.before), ino(&p.before.join("archive/packs/0001.pack")));
    let e = env(&user);
    assert!(matches!(migrate(&e), Outcome::Renamed { .. }));
    let run = |args: &[&str]| std::process::Command::new("/bin/bash").arg(&script).args(args).arg("--user-home").arg(user.path()).output().unwrap();
    let status = run(&["--status"]);
    assert!(status.status.success() && String::from_utf8_lossy(&status.stdout).contains("renamed"), "{status:?}");
    let out = run(&["--rollback"]);
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(real_dir(&p.before) && !exists_at_all(&p.after) && !exists_at_all(&p.link_temp));
    assert_eq!((ino(&p.before), ino(&p.before.join("archive/packs/0001.pack"))), (dir_ino, pack_ino));
    assert_eq!(fs::read(e.pointer_path()).unwrap(), before_ptr, "the pointer byte for byte");
    assert!(!p.before.join(MARKER).exists() && p.before.join("rename-from-t3.rolled-back.json").exists());
    assert_eq!(resolve_in(&e).data, p.before);
    assert!(matches!(migrate(&e), Outcome::Renamed { .. }), "a renamed build started again renames again");
    assert_eq!(fs::read_link(&p.before).unwrap(), p.after);
}
