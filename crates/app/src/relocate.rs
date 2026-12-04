//! Move to Applications (public edition; Morgan item 9, 3 Dec). Not `heimdall_home::relocate`, which rewrites the
//! data folder's paths after a home move: this moves the app bundle itself.
//!
//! Why: a friend built the public edition from source (`scripts/bundle.sh --adhoc`) and ran
//! `dist/public/Heimdall Alpha.app` from the build folder. Only the installed app may use the Keychain
//! (crates/keychain, rule 1: `/Applications/<bundle>` or `~/Applications/<bundle>`), so that copy could never save or
//! read a key, and he met Keychain errors at once. So at launch, before anything else starts, a public copy run from
//! anywhere else (a build's `dist` folder, Downloads, a disk image, Gatekeeper's App Translocation) offers once to move
//! itself: Move to Applications (the default) or Not now.
//!
//! - Move copies the bundle into `/Applications` (`~/Applications` when `/Applications` can't be written), verifies the
//!   copy (signature, bundle ID, version), opens it and quits. The original stays where it was, for the user.
//! - A copy already in either folder decides the folder (never two installed copies). It is replaced only when it is
//!   the same app (bundle ID) at an older or equal version, signed the same way (both ad hoc, or the same designated
//!   requirement: review 3 Dec, an ad-hoc source build must never replace a signed release, whose Keychain items and
//!   updater depend on its signature) and not running; anything else is said and nothing moves.
//! - Not now keeps running here with the Keychain off, as before, and says once that keys can't be saved. It is
//!   remembered for that copy's path (`move-offer.json` in the edition's Application Support folder), so the alert
//!   never comes back for it (the user: no repeated nagging prompts for local, reversible choices).
//!
//! Which runs: the public edition's live app only. Never a lab, replay, test, `--data-dir`, `HEIMDALL_DATA` or
//! `HEIMDALL_SECRET_STORE` run, never a bare binary outside a bundle, and never a copy another Heimdall started: the
//! watchdog's and a home move's relaunch (`open` through the relaunch helper) and the updater's install tool all
//! inherit the running app's environment, which carries `home_change::EXPORTED`, so a relaunch never opens into a
//! modal alert. The personal edition installs through its own
//! flow into `~/Applications/Heimdall.app` (docs/install.md: the designated-requirement check, one rollback), and an
//! offer there would replace that install with an unchecked build; Heimdall T3 has its own switchover. Neither offers.

use heimdall_update::{
    bundle::{Info, Signature},
    Version,
};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Where a running bundle sits, as the move offer sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    /// `/Applications/<bundle>` or `~/Applications/<bundle>` under the edition's own name: the installed app, which
    /// may use the Keychain (`keychain::installed_at`, the one rule).
    Installed,
    /// Gatekeeper's App Translocation: a quarantined download opened where it lay runs from a random read-only folder
    /// (`/private/var/folders/…/AppTranslocation/<id>/d/<bundle>`).
    Translocated,
    /// Anywhere else: a build's `dist` folder, Downloads, the Desktop, a disk image, a renamed copy in Applications.
    Elsewhere,
}

/// Where `app` (a `.app` folder) sits.
pub fn place(app: &Path, home: Option<&Path>) -> Place {
    if keychain::installed_at(&app.join("Contents/MacOS"), home) {
        Place::Installed
    } else if app.components().any(|c| c.as_os_str() == "AppTranslocation") {
        Place::Translocated
    } else {
        Place::Elsewhere
    }
}

/// The bundle to offer moving, or None when this run gets no offer (see the module notes). `env` reads a variable.
pub fn offer_for(public: bool, live_app: bool, explicit_data: bool, env: &dyn Fn(&str) -> Option<String>, exe: &Path, home: Option<&Path>) -> Option<PathBuf> {
    if !public || !live_app || explicit_data {
        return None;
    }
    let set = |k: &str| env(k).is_some_and(|v| !v.is_empty());
    // A named store or data folder is an isolated run (keychain::ENV is honoured by any copy but the installed one).
    // `home_change::EXPORTED` marks a process a running Heimdall started (its watchdog's or a home move's relaunch,
    // the updater's install tool, an agent's launch): no alert nobody asked for.
    if set(keychain::ENV) || set("HEIMDALL_DATA") || set(crate::home_change::EXPORTED) {
        return None;
    }
    let app = crate::home_change::bundle_of(exe)?;
    (place(&app, home) != Place::Installed).then_some(app)
}

/// Where the offer says the copy runs from: the folder (`~` for the home folder), or what translocation is.
pub fn where_text(app: &Path, place: &Place, home: Option<&Path>) -> String {
    if *place == Place::Translocated {
        return "a temporary read-only folder macOS made for a downloaded app".into();
    }
    let folder = app.parent().unwrap_or(app);
    match home.and_then(|h| folder.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => folder.display().to_string(),
    }
}

/// Where Not now is remembered: the edition's Application Support folder (`heimdall_home::Env::pointer_dir`, beside the
/// pointer and the updater's state). Not the data folder: the offer runs before the home is fixed, and a fresh user
/// has not chosen one yet.
pub const DECLINED_FILE: &str = "move-offer.json";

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct Declined {
    /// Copies (bundle paths) whose user chose Not now.
    #[serde(default)]
    not_now: Vec<PathBuf>,
}

fn read_declined(dir: &Path) -> Declined {
    std::fs::read(dir.join(DECLINED_FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Whether the user chose Not now for the copy at `app`.
pub fn declined(dir: &Path, app: &Path) -> bool {
    read_declined(dir).not_now.iter().any(|p| p == app)
}

/// Remembers Not now for the copy at `app` (kept with any copies declined before).
pub fn record_not_now(dir: &Path, app: &Path) -> Result<(), String> {
    let mut d = read_declined(dir);
    if !d.not_now.iter().any(|p| p == app) {
        d.not_now.push(app.to_path_buf());
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let bytes = serde_json::to_vec_pretty(&d).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!("{DECLINED_FILE}.tmp"));
    std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, dir.join(DECLINED_FILE))).map_err(|e| format!("{}: {e}", dir.display()))
}

/// What Move does: copy `source` to `dest`, replacing the copy there when `replace`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub source: PathBuf,
    pub dest: PathBuf,
    pub replace: bool,
}

/// Chooses where the copy goes. `dirs` in order of preference (`/Applications`, then `~/Applications`); `name` is the
/// edition's bundle name (`keychain::APP_BUNDLE`: the Keychain rule names it exactly); `ours` is the running bundle's
/// Info.plist. A copy already in one of `dirs` decides the folder; otherwise the first one this user can write.
/// `signature` reads a bundle's signature (live: `codesign`). Reads only; the error says why nothing will move.
pub fn plan(source: &Path, name: &str, ours: &Info, dirs: &[PathBuf], writable: &dyn Fn(&Path) -> bool, signature: &dyn Fn(&Path) -> Result<Signature, String>) -> Result<Plan, String> {
    for dir in dirs {
        let dest = dir.join(name);
        if std::fs::symlink_metadata(&dest).is_ok() {
            return replace_plan(source, dest, dir, ours, writable, signature);
        }
    }
    let dir = dirs.iter().find(|d| writable(d.as_path())).ok_or_else(|| {
        format!("Neither {} can be written to, so {name} can't be copied there.", dirs.iter().map(|d| d.display().to_string()).collect::<Vec<_>>().join(" nor "))
    })?;
    Ok(Plan { source: source.to_path_buf(), dest: dir.join(name), replace: false })
}

fn replace_plan(source: &Path, dest: PathBuf, dir: &Path, ours: &Info, writable: &dyn Fn(&Path) -> bool, signature: &dyn Fn(&Path) -> Result<Signature, String>) -> Result<Plan, String> {
    let shown = dest.display().to_string();
    if same_file(source, &dest) {
        return Err(format!("This copy already is {shown}."));
    }
    let theirs = heimdall_update::bundle::info(&dest).map_err(|_| format!("{shown} is already there and isn't an app this one can read; nothing was moved."))?;
    if theirs.bundle_id != ours.bundle_id {
        return Err(format!("{shown} is another app ({}); nothing was moved.", theirs.bundle_id));
    }
    match (Version::parse(&theirs.version), Version::parse(&ours.version)) {
        (Some(t), Some(o)) if t > o => return Err(format!("A newer version ({t}) is already at {shown}; open that one instead.")),
        (Some(_), Some(_)) => {}
        _ => return Err(format!("The versions of {shown} ({:?}) and this copy ({:?}) can't be compared; nothing was moved.", theirs.version, ours.version)),
    }
    // Signed the same way, or not replaced: an ad-hoc build over a signed release would orphan the release's Keychain
    // items and permission grants and break its updater (review 3 Dec).
    let installed = signature(&dest).map_err(|e| format!("The signature of {shown} can't be checked ({e}); nothing was moved."))?;
    let this = signature(source).map_err(|e| format!("This copy's signature can't be checked ({e}); nothing was moved."))?;
    if installed != this {
        let kind = |s: &Signature| if *s == Signature::Adhoc { "ad hoc" } else { "with a certificate" };
        let how = if kind(&installed) == kind(&this) { "with another certificate".to_string() } else { kind(&this).to_string() };
        return Err(format!("{shown} is signed {}, and this copy is signed {how}, so it can't replace it; nothing was moved.", kind(&installed)));
    }
    if !writable(dir) {
        return Err(format!("{} can't be written to, so the copy at {shown} can't be replaced.", dir.display()));
    }
    Ok(Plan { source: source.to_path_buf(), dest, replace: true })
}

fn same_file(a: &Path, b: &Path) -> bool {
    matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y)
}

/// Whether this user can write into `dir`, or create it (`~/Applications` may not exist yet).
pub fn writable(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let probe = if dir.exists() { dir } else { match dir.parent() { Some(p) if p.exists() => p, _ => return false } };
    let Ok(c) = std::ffi::CString::new(probe.as_os_str().as_bytes()) else { return false };
    // SAFETY: a valid NUL-terminated path for the duration of the call.
    unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
}

/// Carries out `plan`: a fresh copy staged beside the destination (`ditto`), checked by `verify` and against `ours`,
/// quarantine cleared (as the updater does: a quarantined copy of an unnotarised app is blocked at its first launch),
/// then moved into place; a replaced copy is removed only after the new one is in place, and put back if that fails.
/// `executable` is the bundle's executable name (a replaced copy that runs it refuses the move). The source is never
/// touched. Errors leave the destination as it was.
pub fn move_bundle(plan: &Plan, ours: &Info, executable: &OsStr, verify: &dyn Fn(&Path) -> Result<(), String>) -> Result<(), String> {
    let name = plan.dest.file_name().ok_or("no bundle name")?.to_owned();
    let dir = plan.dest.parent().ok_or("no destination folder")?;
    if plan.replace && !heimdall_update::install::running_pids(&plan.dest.join("Contents/MacOS").join(executable)).is_empty() {
        return Err(format!("{} is running; quit it first.", plan.dest.display()));
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    let stage = dir.join(format!(".{}.moving-{}", name.to_string_lossy(), std::process::id()));
    if std::fs::symlink_metadata(&stage).is_ok() {
        // An earlier attempt of a process with this ID: only ever this function's own folder.
        std::fs::remove_dir_all(&stage).map_err(|e| format!("Could not clear {}: {e}", stage.display()))?;
    }
    std::fs::create_dir(&stage).map_err(|e| format!("Could not write in {}: {e}", dir.display()))?;
    let staged = stage.join(&name);
    let checked = copy(&plan.source, &staged).and_then(|()| verify(&staged)).and_then(|()| {
        let info = heimdall_update::bundle::info(&staged).map_err(|e| format!("The copy can't be read: {e}"))?;
        if info.bundle_id != ours.bundle_id || info.version != ours.version {
            return Err(format!("The copy is {} {}, not {} {}.", info.bundle_id, info.version, ours.bundle_id, ours.version));
        }
        Ok(())
    });
    if let Err(e) = checked {
        let _ = std::fs::remove_dir_all(&stage);
        return Err(e);
    }
    if let Err(e) = heimdall_update::bundle::remove_quarantine(&staged) {
        eprintln!("Move to Applications: quarantine left on the copy: {e}");
    }
    if !plan.replace {
        let moved = std::fs::rename(&staged, &plan.dest).map_err(|e| format!("Could not move the copy to {}: {e}", plan.dest.display()));
        let _ = std::fs::remove_dir_all(&stage);
        return moved;
    }
    let old = stage.join(format!("replaced-{}", name.to_string_lossy()));
    if let Err(e) = std::fs::rename(&plan.dest, &old) {
        let _ = std::fs::remove_dir_all(&stage);
        return Err(format!("Could not move the copy at {} aside: {e}", plan.dest.display()));
    }
    if let Err(e) = std::fs::rename(&staged, &plan.dest) {
        return match std::fs::rename(&old, &plan.dest) {
            Ok(()) => {
                let _ = std::fs::remove_dir_all(&stage);
                Err(format!("Could not move the copy to {}: {e}", plan.dest.display()))
            }
            // The stage keeps the replaced copy: never removed here.
            Err(back) => Err(format!("Could not move the copy to {}: {e}; the earlier copy is at {} ({back})", plan.dest.display(), old.display())),
        };
    }
    if let Err(e) = std::fs::remove_dir_all(&stage) {
        eprintln!("Move to Applications: the replaced copy stays at {}: {e}", old.display());
    }
    Ok(())
}

/// `/usr/bin/ditto`: the bundle with its signature, extended attributes and links as they are.
fn copy(from: &Path, to: &Path) -> Result<(), String> {
    let out = std::process::Command::new("/usr/bin/ditto").arg(from).arg(to).output().map_err(|e| format!("ditto did not run: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("Copying failed: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// The live check of the copy: `codesign --verify --deep --strict` (an ad-hoc signature verifies too).
fn verify_signed(app: &Path) -> Result<(), String> {
    heimdall_update::bundle::verify_signed(app).map(|_| ()).map_err(|e| format!("The copy's signature does not verify: {e}"))
}

/// Opens `dest` once this process has exited (`open -n` through the relaunch helper, as `home_change::relaunch`).
fn relaunch(dest: &Path) -> Result<(), String> {
    let launch = ["/usr/bin/open".to_string(), "-n".into(), dest.to_string_lossy().into_owned()];
    crate::watchdog::spawn_relaunch(std::process::id(), &launch).map_err(|e| format!("{e:#}"))
}

/// Move: plan, copy, verify, open the copy. The caller quits on Ok.
pub fn move_and_relaunch(source: &Path, home: &Path, executable: &OsStr) -> Result<PathBuf, String> {
    let ours = heimdall_update::bundle::info(source).map_err(|e| format!("This copy can't be read: {e}"))?;
    let dirs = [PathBuf::from("/Applications"), home.join("Applications")];
    let signature = |app: &Path| heimdall_update::bundle::verify_signed(app).map_err(|e| e.to_string());
    let plan = plan(source, keychain::APP_BUNDLE, &ours, &dirs, &writable, &signature)?;
    move_bundle(&plan, &ours, executable, &verify_signed)?;
    relaunch(&plan.dest).map_err(|e| format!("Moved to {}, but it could not be opened ({e}); open it from Applications.", plan.dest.display()))?;
    Ok(plan.dest)
}

/// App start (main.rs), single-threaded, before anything else starts: the offer, and on Move the move and quit.
/// Returns when this copy keeps running (no offer, Not now, or a failed move, each said once).
pub fn at_launch(public: bool, live_app: bool, explicit_data: bool) {
    let Ok(exe) = std::env::current_exe() else { return };
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let Some(source) = offer_for(public, live_app, explicit_data, &|k: &str| std::env::var(k).ok(), &exe, home.as_deref()) else { return };
    let remembered = heimdall_home::Env::current().pointer_dir();
    if declined(&remembered, &source) {
        eprintln!("Move to Applications: Not now was chosen for {}; the Keychain stays off for this run", source.display());
        return;
    }
    let place = place(&source, home.as_deref());
    let name = crate::edition::APP_NAME;
    eprintln!("Move to Applications: {} runs from {} ({place:?}); offering to move it", name, source.display());
    if ui::move_offer::ask(name, &where_text(&source, &place, home.as_deref())) == ui::move_offer::MoveChoice::NotNow {
        eprintln!("Move to Applications: not now; the Keychain stays off, and this copy is not asked again");
        if let Err(e) = record_not_now(&remembered, &source) {
            eprintln!("Move to Applications: Not now not remembered: {e}");
        }
        ui::Ui::handle().send(ui::UiUpdate::Health(ui::HealthCue::Notice { part: ui::Part::Settings, label: ui::move_offer::not_now_notice(name) }));
        return;
    }
    let result = match home.as_deref() {
        Some(h) => move_and_relaunch(&source, h, exe.file_name().unwrap_or(OsStr::new("Heimdall"))),
        None => Err("HOME is not set.".into()),
    };
    match result {
        Ok(dest) => {
            eprintln!("Move to Applications: copied to {}; opening it and quitting", dest.display());
            std::process::exit(0);
        }
        Err(e) => {
            eprintln!("Move to Applications failed: {e}");
            ui::move_offer::failed(name, &e);
        }
    }
}

#[cfg(test)]
#[path = "relocate_tests.rs"]
mod tests;
