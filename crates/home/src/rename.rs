//! The rename of Heimdall T3 to Heimdall (Toby, 4 Dec 09:58: "we shouldn't really call it Heimdall T3. It should be
//! just Heimdall… the application name."). The t3 edition keeps its app ID, `dev.heimdall.t3app`: macOS's permission
//! grants, its Keychain items, its pointer folder, its preferences and its login item all follow the ID and the signing
//! identity, never the name. Its name, its bundle (`Heimdall.app`) and its data folder change. The data folder
//! `~/Library/Application Support/Heimdall T3` becomes `Heimdall Data` ([`crate::T3_DATA`]). Not `Heimdall`: that is
//! the personal edition's legacy folder, which the personal pointer (`dev.heimdall.app/home.json`) still names, so the
//! retired personal app or any personal build run on this Mac would open the daily app's files.
//!
//! The move happens once, at the first start of a renamed build, before anything opens a file (`migrate`, called by
//! `crates/app/src/home_change.rs`). It is a rename in place inside one folder, so one volume: the archive and every
//! other file keep their bytes and their inodes; nothing is copied, merged or rewritten.
//! 1. [`MARKER`] is written into the old folder, state `renaming`, and the pointer is kept beside itself as
//!    [`POINTER_BEFORE`] (its exact bytes, once);
//! 2. a link [`LINK_TEMP`] → the new folder is made beside the old one;
//! 3. `Heimdall T3` is renamed to `Heimdall Data` (one `rename(2)`);
//! 4. the link is renamed onto `Heimdall T3` (one `rename(2)`), so every path written before the rename (harness
//!    entries, islands, skills, Arsenal's list of folders, the archive's own records, `vault-archive`'s forget feed)
//!    still reaches the folder;
//! 5. the pointer's `data` is rewritten to the new folder (atomically), when the pointer named the old one;
//! 6. the marker's state becomes `done`.
//! A start that stopped part way finishes what is left (`Finished`); a start after that changes nothing (`Already`).
//! Refused, with nothing moved: the new name already exists (never merged into: it may be anyone's folder), the old
//! name is a link to anything but the new folder, the pointer names another folder or cannot be read, or a home move
//! waits. A refused rename leaves the app on `Heimdall T3`, as before (`resolve_in` keeps a real `Heimdall T3`).
//!
//! Rollback: `scripts/rename_t3_data.sh --rollback` (every Heimdall quit) undoes 3 to 5 from the marker and the kept
//! pointer, byte for byte. The build before the rename also runs on the renamed folder as it is: it reads its folder
//! from the pointer, and the link keeps its old paths, so putting that build back needs no data step
//! (lab/rename-1204/runbook.md).

use crate::{read_pointer, write_pointer, Env, Pointer, T3_DATA, T3_DIR, T3_ID};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// The data folder's name before the rename, under the user's home.
pub const BEFORE: &str = "Library/Application Support/Heimdall T3";
/// The marker inside the data folder: what was renamed, when, and the state (`renaming`, `done`).
pub const MARKER: &str = "rename-from-t3.json";
/// The link made beside the old folder just before the rename, then renamed onto the old name.
pub const LINK_TEMP: &str = ".Heimdall T3.rename-link";
/// The pointer as it was before the rename, kept beside it in the pointer folder (exact bytes; the rollback's).
pub const POINTER_BEFORE: &str = "home.json.before-rename";

/// What `migrate` did. `line` is what the app logs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Renamed now: the folder, the link at the old name and (when a pointer named the old folder) the pointer.
    Renamed { from: PathBuf, to: PathBuf },
    /// A rename that stopped part way was finished now; `what` names the steps done now.
    Finished { to: PathBuf, what: String },
    /// Renamed at an earlier start; nothing to do.
    Already { to: PathBuf },
    /// Nothing to do here: another edition, an explicit folder, no `Heimdall T3` folder, a home folder elsewhere.
    NotHere(&'static str),
    /// Nothing moved, for this reason; the app goes on with `Heimdall T3`.
    Refused(String),
    /// The folder was renamed, but a later step failed: the app goes on with the new folder (`resolve_in` finds it), and
    /// this says what is missing; the next start tries again.
    Partial { to: PathBuf, why: String },
}

impl Outcome {
    /// The log line, or `None` when there is nothing to say (another edition, an explicit folder).
    pub fn line(&self) -> Option<String> {
        Some(match self {
            Outcome::Renamed { from, to } => format!("data folder rename: {} -> {} (a link is left at the old name; scripts/rename_t3_data.sh --rollback undoes it)", from.display(), to.display()),
            Outcome::Finished { to, what } => format!("data folder rename: finished a rename that had stopped part way ({what}); the folder is {}", to.display()),
            Outcome::Already { to } => format!("data folder rename: done at an earlier start; the folder is {}", to.display()),
            Outcome::NotHere(why) if *why == NO_FOLDER || *why == ELSEWHERE => format!("data folder rename: nothing to rename ({why})"),
            Outcome::NotHere(_) => return None,
            Outcome::Refused(why) => format!("data folder rename: refused, nothing moved: {why}"),
            Outcome::Partial { to, why } => format!("data folder rename: the folder is {} now, but {why}; the next start tries again", to.display()),
        })
    }
}

const NO_FOLDER: &str = "no Heimdall T3 folder";
const ELSEWHERE: &str = "the pointer names a folder in a picked home";

/// The three places the rename touches, under `env`'s user home.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Places {
    pub before: PathBuf,
    pub after: PathBuf,
    pub link_temp: PathBuf,
}

pub fn places(env: &Env) -> Places {
    let before = env.user_home.join(BEFORE);
    let link_temp = before.with_file_name(LINK_TEMP);
    Places { before, after: env.user_home.join(T3_DATA), link_temp }
}

/// A real folder: not a link, whatever it points at.
pub fn real_dir(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}

fn link_target(p: &Path) -> Option<PathBuf> {
    fs::symlink_metadata(p).ok().filter(|m| m.file_type().is_symlink())?;
    fs::read_link(p).ok()
}

fn exists_at_all(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok()
}

/// Whether `folder` holds this rename's marker naming `before` as where it came from.
fn marker_from(folder: &Path, before: &Path) -> bool {
    read_marker(folder).is_some_and(|m| m["from"].as_str() == Some(before.to_string_lossy().as_ref()))
}

fn read_marker(folder: &Path) -> Option<serde_json::Value> {
    serde_json::from_slice(&fs::read(folder.join(MARKER)).ok()?).ok()
}

/// The folder `resolve_in` uses for a t3 pointer that names `data`: the new folder when `data` is the old name and the
/// rename has happened (the old name is this rename's link, or is gone while the new folder holds the marker).
pub fn settled(env: &Env, data: PathBuf) -> PathBuf {
    let p = places(env);
    if data != p.before || !real_dir(&p.after) {
        return data;
    }
    let ours = link_target(&p.before).is_some_and(|t| t == p.after);
    let gone = !exists_at_all(&p.before) && marker_from(&p.after, &p.before);
    if ours || gone { p.after } else { data }
}

/// The pointer file as it stands: absent (`Ok(None)`), its bytes and contents, or an error when it is there but
/// cannot be read (the rename never guesses where the folder is).
fn pointer_now(env: &Env) -> Result<Option<(Vec<u8>, Pointer)>, String> {
    let path = env.pointer_path();
    let bytes = match fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("the pointer {} cannot be read ({e})", path.display())),
    };
    match read_pointer(env) {
        Some(p) => Ok(Some((bytes, p))),
        None => Err(format!("the pointer {} cannot be read", path.display())),
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_file_name(format!(".{}.{}", path.file_name().unwrap_or_default().to_string_lossy(), std::process::id()));
    let mut f = fs::File::create(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    f.write_all(bytes).and_then(|_| f.sync_all()).map_err(|e| format!("{}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

fn marker_bytes(state: &str, p: &Places, pointer: &Path, pointer_before: Option<&[u8]>) -> Vec<u8> {
    let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let v = serde_json::json!({
        "version": 1,
        "state": state,
        "from": p.before,
        "to": p.after,
        "pointer": pointer,
        "pointer_before": pointer_before.map(|b| String::from_utf8_lossy(b).into_owned()),
        "at": at,
        "note": "Heimdall T3 became Heimdall (4 Dec): this folder was renamed in place from `from`; a link at `from` points here. scripts/rename_t3_data.sh --rollback undoes it.",
    });
    let mut out = serde_json::to_vec_pretty(&v).unwrap_or_default();
    out.push(b'\n');
    out
}

/// Sets the marker in `folder` to `done`, keeping everything else it says.
fn mark_done(folder: &Path) -> Result<(), String> {
    let Some(mut v) = read_marker(folder) else { return Ok(()) };
    if v["state"] == "done" {
        return Ok(());
    }
    v["state"] = "done".into();
    let mut out = serde_json::to_vec_pretty(&v).map_err(|e| e.to_string())?;
    out.push(b'\n');
    write_atomic(&folder.join(MARKER), &out)
}

/// The link at the old name, through the temporary name (one rename onto the free old name), else made in place.
fn link_old_name(p: &Places) -> Result<(), String> {
    if link_target(&p.link_temp).is_some_and(|t| t == p.after) && fs::rename(&p.link_temp, &p.before).is_ok() {
        return Ok(());
    }
    if link_target(&p.link_temp).is_some() {
        let _ = fs::remove_file(&p.link_temp);
    }
    std::os::unix::fs::symlink(&p.after, &p.before).map_err(|e| format!("the link {} could not be made ({e})", p.before.display()))
}

/// The pointer rewritten to name the new folder, everything else kept. `Ok(false)`: it did not name the old folder.
fn repoint(env: &Env, p: &Places) -> Result<bool, String> {
    let Some((_, pointer)) = pointer_now(env)? else { return Ok(false) };
    if pointer.data.as_deref() != Some(p.before.as_path()) {
        return Ok(false);
    }
    write_pointer(env, &Pointer { data: Some(p.after.clone()), ..pointer }).map(|()| true)
}

/// Removes a stale temporary link from an earlier start (only ever a link).
fn clear_temp(p: &Places) {
    if link_target(&p.link_temp).is_some() {
        let _ = fs::remove_file(&p.link_temp);
    }
}

/// Renames the t3 edition's data folder from `Heimdall T3` to `Heimdall Data` (see the module notes). Call once at the
/// app's start, after a pending home move and before anything resolves or opens the data folder.
pub fn migrate(env: &Env) -> Outcome {
    if env.bundle_id != T3_ID {
        return Outcome::NotHere("not the t3 edition");
    }
    if env.data_override.is_some() {
        return Outcome::NotHere("an explicit data folder");
    }
    let p = places(env);
    let pointer = match pointer_now(env) {
        Ok(p) => p,
        Err(e) => return Outcome::Refused(e),
    };
    if pointer.as_ref().is_some_and(|(_, ptr)| ptr.pending.is_some()) {
        return Outcome::Refused("a home move waits in the pointer; the rename waits for it".into());
    }
    // The folder this edition uses now, by its pointer; none without a pointer (the fresh folder).
    let named = pointer.as_ref().map(|(_, ptr)| ptr.data.clone().unwrap_or_else(|| ptr.home.join(T3_DIR)));
    if named.as_ref().is_some_and(|d| *d != p.before && *d != p.after) {
        return Outcome::NotHere(ELSEWHERE);
    }

    // Renamed already, or stopped after step 4 (the pointer or the marker left).
    if real_dir(&p.after) && link_target(&p.before).is_some_and(|t| t == p.after) {
        let mut what = vec![];
        match repoint(env, &p) {
            Ok(true) => what.push("the pointer"),
            Ok(false) => {}
            Err(e) => return Outcome::Partial { to: p.after, why: format!("the pointer still names the old folder ({e})") },
        }
        if read_marker(&p.after).is_some_and(|m| m["state"] == "renaming") {
            if let Err(e) = mark_done(&p.after) {
                return Outcome::Partial { to: p.after, why: format!("the marker could not be marked done ({e})") };
            }
            what.push("the marker");
        }
        clear_temp(&p);
        return if what.is_empty() { Outcome::Already { to: p.after } } else { Outcome::Finished { to: p.after, what: what.join(", ") } };
    }
    // Stopped between steps 3 and 4: the folder has its new name and the old name is gone.
    if !exists_at_all(&p.before) && real_dir(&p.after) && marker_from(&p.after, &p.before) {
        let mut what = vec!["the link at the old name"];
        if let Err(e) = link_old_name(&p) {
            return Outcome::Partial { to: p.after, why: e };
        }
        match repoint(env, &p) {
            Ok(true) => what.push("the pointer"),
            Ok(false) => {}
            Err(e) => return Outcome::Partial { to: p.after, why: format!("the pointer still names the old folder ({e})") },
        }
        let _ = mark_done(&p.after);
        what.push("the marker");
        return Outcome::Finished { to: p.after, what: what.join(", ") };
    }

    // Not renamed yet: only a real `Heimdall T3` folder is ever renamed.
    match fs::symlink_metadata(&p.before) {
        Err(_) => return Outcome::NotHere(NO_FOLDER),
        Ok(md) if md.file_type().is_symlink() => {
            let to = fs::read_link(&p.before).map(|t| t.display().to_string()).unwrap_or_default();
            return Outcome::Refused(format!("{} is a link to {to}, not this rename's; nothing moved", p.before.display()));
        }
        Ok(md) if !md.is_dir() => return Outcome::Refused(format!("{} is not a folder; nothing moved", p.before.display())),
        Ok(_) => {}
    }
    if named.as_ref() == Some(&p.after) {
        return Outcome::Refused(format!("the pointer names {} while {} is still a folder; nothing moved", p.after.display(), p.before.display()));
    }
    if exists_at_all(&p.after) {
        return Outcome::Refused(format!("{} already exists and is never merged into; Heimdall keeps using {}", p.after.display(), p.before.display()));
    }
    if exists_at_all(&p.link_temp) && link_target(&p.link_temp).is_none() {
        return Outcome::Refused(format!("{} is in the way and is not a link; nothing moved", p.link_temp.display()));
    }

    // 1. The marker, and the pointer as it was (kept once: a later run never overwrites the first one).
    let pointer_path = env.pointer_path();
    let kept = env.pointer_dir().join(POINTER_BEFORE);
    let made_kept = match &pointer {
        Some((bytes, _)) if !exists_at_all(&kept) => match write_atomic(&kept, bytes) {
            Ok(()) => true,
            Err(e) => return Outcome::Refused(format!("the pointer could not be kept ({e}); nothing moved")),
        },
        _ => false,
    };
    let undo = |why: String| {
        let _ = fs::remove_file(p.before.join(MARKER));
        if made_kept {
            let _ = fs::remove_file(&kept);
        }
        clear_temp(&p);
        Outcome::Refused(format!("{why}; nothing moved"))
    };
    if let Err(e) = write_atomic(&p.before.join(MARKER), &marker_bytes("renaming", &p, &pointer_path, pointer.as_ref().map(|(b, _)| b.as_slice()))) {
        return undo(format!("the marker could not be written ({e})"));
    }
    // 2. The link, under its temporary name.
    clear_temp(&p);
    if let Err(e) = std::os::unix::fs::symlink(&p.after, &p.link_temp) {
        return undo(format!("the link {} could not be made ({e})", p.link_temp.display()));
    }
    // 3. The rename itself.
    if let Err(e) = fs::rename(&p.before, &p.after) {
        return undo(format!("renaming {} failed ({e})", p.before.display()));
    }
    // 4. The link onto the old name. 5. The pointer. Each failure from here leaves the folder at its new name, which
    // `resolve_in` finds (`settled`), and the next start finishes the rest.
    let linked = link_old_name(&p);
    let pointed = repoint(env, &p);
    match (linked, pointed) {
        (Ok(()), Ok(_)) => match mark_done(&p.after) {
            Ok(()) => Outcome::Renamed { from: p.before, to: p.after },
            Err(e) => Outcome::Partial { to: p.after, why: format!("the marker could not be marked done ({e})") },
        },
        (Err(e), Ok(_)) => Outcome::Partial { to: p.after, why: e },
        (_, Err(e)) => Outcome::Partial { to: p.after, why: format!("the pointer still names the old folder ({e})") },
    }
}

#[cfg(test)]
#[path = "rename_tests.rs"]
mod tests;
