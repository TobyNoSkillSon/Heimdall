//! Move to Applications (Morgan item 9) against temp folders: stand-in bundles with their own Info.plist, never a real
//! app, never the real /Applications, never the Keychain. Every test runs in both editions' builds.
use super::*;
use std::fs;

const ID: &str = "com.tobynoskillson.heimdall";
const NAME: &str = "Heimdall Alpha.app";

/// A stand-in bundle `<dir>/<name>` with its Info.plist and an executable.
fn fake_app(dir: &Path, name: &str, id: &str, version: &str) -> PathBuf {
    let app = dir.join(name);
    fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
    let plist = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>{id}</string><key>CFBundleShortVersionString</key>\
         <string>{version}</string><key>CFBundleVersion</key><string>{version}</string><key>CFBundleExecutable</key><string>Heimdall</string></dict></plist>\n"
    );
    fs::write(app.join("Contents/Info.plist"), plist).unwrap();
    fs::write(app.join("Contents/MacOS/Heimdall"), format!("#!/bin/sh\n# {version}\n")).unwrap();
    app
}

fn info(version: &str) -> Info {
    Info { bundle_id: ID.into(), version: version.into(), build: version.into() }
}

/// Every stand-in bundle signed ad hoc (a source build and its earlier builds).
fn adhoc(_: &Path) -> Result<Signature, String> {
    Ok(Signature::Adhoc)
}

fn version_in(app: &Path) -> String {
    heimdall_update::bundle::info(app).unwrap().version
}

/// A system Applications and a user home with its own, inside one temp folder.
struct Mac {
    _root: tempfile::TempDir,
    system: PathBuf,
    user: PathBuf,
    build: PathBuf,
}
impl Mac {
    fn new() -> Mac {
        let root = tempfile::tempdir().unwrap();
        let (system, home) = (root.path().join("Applications"), root.path().join("Users/f"));
        fs::create_dir_all(&system).unwrap();
        fs::create_dir_all(&home).unwrap();
        let build = home.join("src/Heimdall/dist/public");
        fs::create_dir_all(&build).unwrap();
        Mac { system, user: home.join("Applications"), build, _root: root }
    }
    fn dirs(&self) -> [PathBuf; 2] {
        [self.system.clone(), self.user.clone()]
    }
}

#[test]
fn only_a_copy_in_either_applications_folder_is_installed() {
    let home = Path::new("/Users/f");
    let bundle = keychain::APP_BUNDLE;
    assert_eq!(place(&Path::new("/Applications").join(bundle), Some(home)), Place::Installed);
    assert_eq!(place(&home.join("Applications").join(bundle), Some(home)), Place::Installed);
    // Morgan's build folder, a download, the Desktop, a disk image, a renamed copy in Applications: elsewhere.
    for elsewhere in [
        "/Users/f/src/Heimdall/dist/public",
        "/Users/f/Downloads",
        "/Users/f/Desktop",
        "/Volumes/Heimdall Alpha",
        "/Users/f/Applications/Utilities",
    ] {
        assert_eq!(place(&Path::new(elsewhere).join(bundle), Some(home)), Place::Elsewhere, "{elsewhere}");
    }
    assert_eq!(place(Path::new("/Applications/Heimdall Alpha 2.app"), Some(home)), Place::Elsewhere, "the Keychain rule names the bundle exactly");
    // Another user's ~/Applications is not this user's.
    assert_eq!(place(&Path::new("/Users/someone/Applications").join(bundle), Some(home)), Place::Elsewhere);
    let translocated = Path::new("/private/var/folders/ab/xyz123/T/AppTranslocation/0F1E2D3C-4B5A-6978-8796-A5B4C3D2E1F0/d").join(bundle);
    assert_eq!(place(&translocated, Some(home)), Place::Translocated);
}

#[test]
fn only_the_public_live_app_in_a_bundle_outside_applications_is_offered() {
    let home = Path::new("/Users/f");
    let dist = Path::new("/Users/f/src/Heimdall/dist/public").join(keychain::APP_BUNDLE);
    let exe = dist.join("Contents/MacOS/Heimdall");
    let none = |_: &str| -> Option<String> { None };
    assert_eq!(offer_for(true, true, false, &none, &exe, Some(home)), Some(dist.clone()), "Morgan's dist copy");
    let downloads = Path::new("/Users/f/Downloads").join(keychain::APP_BUNDLE);
    assert_eq!(offer_for(true, true, false, &none, &downloads.join("Contents/MacOS/Heimdall"), Some(home)), Some(downloads));
    let translocated = Path::new("/private/var/folders/ab/xyz/T/AppTranslocation/0F1E/d").join(keychain::APP_BUNDLE);
    assert_eq!(offer_for(true, true, false, &none, &translocated.join("Contents/MacOS/Heimdall"), Some(home)), Some(translocated));
    // The personal edition (the user's ~/Applications install flow) and Heimdall T3 (its switchover) never offer.
    assert_eq!(offer_for(false, true, false, &none, &exe, Some(home)), None);
    // Lab, replay and other offline modes; an explicit --data-dir.
    assert_eq!(offer_for(true, false, false, &none, &exe, Some(home)), None);
    assert_eq!(offer_for(true, true, true, &none, &exe, Some(home)), None);
    // An isolated store or data folder named in the environment.
    let store = |k: &str| (k == keychain::ENV).then(|| "memory".to_string());
    assert_eq!(offer_for(true, true, false, &store, &exe, Some(home)), None);
    let data = |k: &str| (k == "HEIMDALL_DATA").then(|| "/tmp/lab/data".to_string());
    assert_eq!(offer_for(true, true, false, &data, &exe, Some(home)), None);
    // A relaunch another Heimdall started (its watchdog, a home move, the updater's install tool) carries the running
    // app's exported marker: never a modal alert at that launch.
    let relaunched = |k: &str| (k == crate::home_change::EXPORTED).then(|| "1".to_string());
    assert_eq!(offer_for(true, true, false, &relaunched, &exe, Some(home)), None);
    // A bare binary or a test harness is not a bundle; the installed app has nothing to move.
    assert_eq!(offer_for(true, true, false, &none, Path::new("/Users/f/src/Heimdall/target/release/heimdall"), Some(home)), None);
    assert_eq!(offer_for(true, true, false, &none, Path::new("/r/target/debug/deps/app-0123abcd"), Some(home)), None);
    let installed = Path::new("/Applications").join(keychain::APP_BUNDLE).join("Contents/MacOS/Heimdall");
    assert_eq!(offer_for(true, true, false, &none, &installed, Some(home)), None);
    let user_installed = home.join("Applications").join(keychain::APP_BUNDLE).join("Contents/MacOS/Heimdall");
    assert_eq!(offer_for(true, true, false, &none, &user_installed, Some(home)), None);
}

#[test]
fn the_offer_says_where_the_copy_runs() {
    let home = Path::new("/Users/f");
    let dist = Path::new("/Users/f/src/Heimdall/dist/public/Heimdall Alpha.app");
    assert_eq!(where_text(dist, &Place::Elsewhere, Some(home)), "~/src/Heimdall/dist/public");
    assert_eq!(where_text(Path::new("/Users/f/Heimdall Alpha.app"), &Place::Elsewhere, Some(home)), "~");
    assert_eq!(where_text(Path::new("/Volumes/Heimdall Alpha/Heimdall Alpha.app"), &Place::Elsewhere, Some(home)), "/Volumes/Heimdall Alpha");
    let translocated = Path::new("/private/var/folders/ab/T/AppTranslocation/0F1E/d/Heimdall Alpha.app");
    assert!(where_text(translocated, &Place::Translocated, Some(home)).contains("macOS made for a downloaded app"));
}

#[test]
fn the_copy_goes_to_applications_or_the_users_own_when_that_cannot_be_written() {
    let mac = Mac::new();
    let source = fake_app(&mac.build, NAME, ID, "0.2.0");
    let all = |_: &Path| true;
    let plan_all = plan(&source, NAME, &info("0.2.0"), &mac.dirs(), &all, &adhoc).unwrap();
    assert_eq!(plan_all, Plan { source: source.clone(), dest: mac.system.join(NAME), replace: false });
    // A standard user can't write /Applications: ~/Applications, even before it exists.
    assert!(!mac.user.exists());
    let not_system = |d: &Path| d != mac.system.as_path();
    let plan_user = plan(&source, NAME, &info("0.2.0"), &mac.dirs(), &not_system, &adhoc).unwrap();
    assert_eq!((plan_user.dest, plan_user.replace), (mac.user.join(NAME), false));
    let neither = |_: &Path| false;
    let e = plan(&source, NAME, &info("0.2.0"), &mac.dirs(), &neither, &adhoc).unwrap_err();
    assert!(e.contains("can't be copied"), "{e}");
    assert!(!mac.system.join(NAME).exists() && !mac.user.exists(), "planning writes nothing");
}

#[test]
fn a_copy_already_installed_decides_the_folder_and_is_replaced_only_by_the_same_app_not_newer() {
    let mac = Mac::new();
    let source = fake_app(&mac.build, NAME, ID, "0.2.0");
    let all = |_: &Path| true;
    // An older copy in ~/Applications: replaced there, never a second copy in /Applications.
    fake_app(&mac.user, NAME, ID, "0.1.0");
    let p = plan(&source, NAME, &info("0.2.0"), &mac.dirs(), &all, &adhoc).unwrap();
    assert_eq!((p.dest.clone(), p.replace), (mac.user.join(NAME), true));
    // The same version: replaced (a rebuild of the same commit).
    fake_app(&mac.user, NAME, ID, "0.2.0");
    assert!(plan(&source, NAME, &info("0.2.0"), &mac.dirs(), &all, &adhoc).unwrap().replace);
    // Prerelease order: alpha.3 replaces alpha.2, never the release it precedes.
    fake_app(&mac.user, NAME, ID, "0.2.0-alpha.2");
    assert!(plan(&source, NAME, &info("0.2.0-alpha.3"), &mac.dirs(), &all, &adhoc).is_ok());
    // A newer one stays, and says so.
    fake_app(&mac.user, NAME, ID, "0.3.0");
    let e = plan(&source, NAME, &info("0.2.0"), &mac.dirs(), &all, &adhoc).unwrap_err();
    assert!(e.contains("newer version (0.3.0)"), "{e}");
    fake_app(&mac.user, NAME, ID, "0.2.0");
    let e = plan(&source, NAME, &info("0.2.0-alpha.3"), &mac.dirs(), &all, &adhoc).unwrap_err();
    assert!(e.contains("newer"), "the release outranks its prerelease: {e}");
    // /Applications first when both hold one.
    fake_app(&mac.system, NAME, ID, "0.1.0");
    assert_eq!(plan(&source, NAME, &info("0.2.0"), &mac.dirs(), &all, &adhoc).unwrap().dest, mac.system.join(NAME));
    // Another app under the name: untouched.
    fake_app(&mac.system, NAME, "com.example.other", "0.1.0");
    let e = plan(&source, NAME, &info("0.2.0"), &mac.dirs(), &all, &adhoc).unwrap_err();
    assert!(e.contains("another app (com.example.other)"), "{e}");
    // Not an app this copy can read, or no version to compare: untouched.
    fs::remove_file(mac.system.join(NAME).join("Contents/Info.plist")).unwrap();
    assert!(plan(&source, NAME, &info("0.2.0"), &mac.dirs(), &all, &adhoc).unwrap_err().contains("isn't an app"));
    fake_app(&mac.system, NAME, ID, "dev");
    assert!(plan(&source, NAME, &info("0.2.0"), &mac.dirs(), &all, &adhoc).unwrap_err().contains("can't be compared"));
    // An older copy in a folder this user can't write: said, not attempted elsewhere.
    fake_app(&mac.system, NAME, ID, "0.1.0");
    let not_system = |d: &Path| d != mac.system.as_path();
    let e = plan(&source, NAME, &info("0.2.0"), &mac.dirs(), &not_system, &adhoc).unwrap_err();
    assert!(e.contains("can't be replaced"), "{e}");
}

#[test]
fn move_copies_verifies_and_leaves_the_original_in_place() {
    let mac = Mac::new();
    let source = fake_app(&mac.build, NAME, ID, "0.2.0");
    let plan = Plan { source: source.clone(), dest: mac.user.join(NAME), replace: false };
    let verified = std::cell::RefCell::new(Vec::new());
    let verify = |app: &Path| -> Result<(), String> {
        verified.borrow_mut().push(app.to_path_buf());
        Ok(())
    };
    move_bundle(&plan, &info("0.2.0"), OsStr::new("Heimdall"), &verify).unwrap();
    assert_eq!(version_in(&mac.user.join(NAME)), "0.2.0");
    assert!(source.join("Contents/MacOS/Heimdall").is_file(), "the original stays for the user");
    assert_eq!(verified.borrow().len(), 1);
    assert_ne!(verified.borrow()[0], plan.dest, "the copy is checked before it is put in place");
    assert_eq!(fs::read_dir(&mac.user).unwrap().count(), 1, "no stage left behind");
}

#[test]
fn move_replaces_an_older_copy_and_a_failed_check_leaves_it_untouched() {
    let mac = Mac::new();
    let source = fake_app(&mac.build, NAME, ID, "0.2.0");
    fake_app(&mac.system, NAME, ID, "0.1.0");
    let plan = Plan { source: source.clone(), dest: mac.system.join(NAME), replace: true };
    let refuse = |_: &Path| -> Result<(), String> { Err("The copy's signature does not verify: invalid".to_string()) };
    let e = move_bundle(&plan, &info("0.2.0"), OsStr::new("Heimdall"), &refuse).unwrap_err();
    assert!(e.contains("does not verify"), "{e}");
    assert_eq!(version_in(&plan.dest), "0.1.0", "a failed check changes nothing");
    assert_eq!(fs::read_dir(&mac.system).unwrap().count(), 1, "no stage left behind");
    // A copy that is not what this one says it is (a changed source mid-copy): refused too.
    let e = move_bundle(&plan, &info("0.2.1"), OsStr::new("Heimdall"), &|_: &Path| -> Result<(), String> { Ok(()) }).unwrap_err();
    assert!(e.contains("not com.tobynoskillson.heimdall 0.2.1"), "{e}");
    assert_eq!(version_in(&plan.dest), "0.1.0");
    move_bundle(&plan, &info("0.2.0"), OsStr::new("Heimdall"), &|_: &Path| -> Result<(), String> { Ok(()) }).unwrap();
    assert_eq!(version_in(&plan.dest), "0.2.0");
    assert_eq!(fs::read_to_string(plan.dest.join("Contents/MacOS/Heimdall")).unwrap(), "#!/bin/sh\n# 0.2.0\n", "no stale file merged in");
    assert_eq!(fs::read_dir(&mac.system).unwrap().count(), 1, "the replaced copy and the stage are gone");
    assert!(source.is_dir(), "the original stays");
}

#[test]
fn an_ad_hoc_source_build_never_replaces_a_signed_copy() {
    let mac = Mac::new();
    let source = fake_app(&mac.build, NAME, ID, "0.2.0");
    let release = fake_app(&mac.system, NAME, ID, "0.1.0");
    let all = |_: &Path| true;
    let team = |id: &str| Signature::Designated(format!("identifier \"{ID}\" and anchor apple generic and certificate leaf[subject.OU] = \"{id}\""));
    // The release in /Applications is signed; Morgan's build is ad hoc: refused, the release stays.
    let signed_release = |app: &Path| -> Result<Signature, String> { Ok(if app == release.as_path() { team("TEAM1") } else { Signature::Adhoc }) };
    let e = plan(&source, NAME, &info("0.2.0"), &mac.dirs(), &all, &signed_release).unwrap_err();
    assert!(e.contains("signed with a certificate") && e.contains("signed ad hoc") && e.contains("nothing was moved"), "{e}");
    assert_eq!(version_in(&release), "0.1.0");
    // Signed by another team: refused too.
    let other_team = |app: &Path| -> Result<Signature, String> { Ok(team(if app == release.as_path() { "TEAM1" } else { "TEAM2" })) };
    assert!(plan(&source, NAME, &info("0.2.0"), &mac.dirs(), &all, &other_team).unwrap_err().contains("another certificate"));
    // A signed copy over an ad-hoc one: refused (its grants and Keychain items were the ad-hoc build's).
    let signed_source = |app: &Path| -> Result<Signature, String> { Ok(if app == release.as_path() { Signature::Adhoc } else { team("TEAM1") }) };
    assert!(plan(&source, NAME, &info("0.2.0"), &mac.dirs(), &all, &signed_source).is_err());
    // An installed copy whose signature can't be checked: refused.
    let broken = |app: &Path| -> Result<Signature, String> { if app == release.as_path() { Err("invalid signature".into()) } else { Ok(Signature::Adhoc) } };
    assert!(plan(&source, NAME, &info("0.2.0"), &mac.dirs(), &all, &broken).unwrap_err().contains("can't be checked"));
    // The same team, or both ad hoc: replaced.
    let same_team = |_: &Path| -> Result<Signature, String> { Ok(team("TEAM1")) };
    assert!(plan(&source, NAME, &info("0.2.0"), &mac.dirs(), &all, &same_team).unwrap().replace);
    assert!(plan(&source, NAME, &info("0.2.0"), &mac.dirs(), &all, &adhoc).unwrap().replace);
}

#[test]
fn not_now_is_remembered_per_copy_and_never_asked_again() {
    let support = tempfile::tempdir().unwrap();
    let dir = support.path().join("Library/Application Support").join(ID);
    let dist = Path::new("/Users/f/src/Heimdall/dist/public").join(NAME);
    let downloads = Path::new("/Users/f/Downloads").join(NAME);
    assert!(!declined(&dir, &dist), "nothing remembered yet (no folder)");
    record_not_now(&dir, &dist).unwrap();
    assert!(declined(&dir, &dist));
    assert!(!declined(&dir, &downloads), "another copy is still offered");
    record_not_now(&dir, &downloads).unwrap();
    record_not_now(&dir, &dist).unwrap();
    assert!(declined(&dir, &dist) && declined(&dir, &downloads), "both kept");
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(dir.join(DECLINED_FILE)).unwrap()).unwrap();
    assert_eq!(saved["not_now"].as_array().map(Vec::len), Some(2), "each copy once");
    assert!(!dir.join(format!("{DECLINED_FILE}.tmp")).exists());
    // A damaged file asks again rather than failing the launch.
    fs::write(dir.join(DECLINED_FILE), b"{not json").unwrap();
    assert!(!declined(&dir, &dist));
}
