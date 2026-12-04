//! t3native: Heimdall T3's one folder at app start (docs/t3native/one-folder.md). Runs in `home_change::start`, after
//! the location is fixed and before anything opens a file in the folder:
//!
//! - after a move to another Mac or user, the folder's own absolute paths name the new places
//!   (`heimdall_home::relocate`);
//! - the Drama 3 voice weights are found through `<data>/models/drama3`: weights copied into the folder are linked
//!   where Heimdall T3's engine reads them, and on a Mac that already has them the folder gets a link (the pointer)
//!   to them. Heimdall T3's engine reads its own path (`crates/app/t3native/drama3-model-path.txt`, outside the shared Drama 3 folder, written into the bundle by
//!   scripts/bundle_models.py), never the personal edition's: the personal path is only ever read, as the place the
//!   pointer may lead to, so the installed Heimdall never ends up reading its voice out of Heimdall T3's folder.
//!
//! The islands folder (`<data>/floating-islands`) is set beside this, in `home_change::start`.
//! Only Heimdall T3 (`t3-coexist`) calls `start`; the functions are pure enough to test in every build.
#![cfg_attr(not(feature = "t3-coexist"), allow(dead_code))]

use heimdall_home::relocate::{self, Places};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Where the personal edition's Drama 3 engine reads its weights (`~` is the user's home). Read only, never linked.
#[cfg(not(feature = "public"))]
const DRAMA3_MODEL: &str = include_str!("../../speak/drama3/engine/model-path.txt");
// The public edition has no Drama 3, and a public export leaves its folder out (review 22 Nov S9).
#[cfg(feature = "public")]
const DRAMA3_MODEL: &str = "";
/// Where Heimdall T3's Drama 3 engine reads them: the bundle's `drama3/engine/model-path.txt` says this in Heimdall T3.
#[cfg(not(feature = "public"))]
const T3_DRAMA3_MODEL: &str = include_str!("../t3native/drama3-model-path.txt");
// The public edition has no Drama 3; a public export leaves `crates/app/t3native/` out.
#[cfg(feature = "public")]
const T3_DRAMA3_MODEL: &str = "";
/// The folder's own place for them.
pub const DRAMA3_IN_FOLDER: &str = "models/drama3";

/// Lines for the start log, which is not open yet when `start` runs.
static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// The places `start` saw, stamped into a folder the rest of the first start created (`take_lines`).
static PLACES: Mutex<Option<Places>> = Mutex::new(None);
/// The folder was not named at launch (`start`'s `named` false): the Drama 3 link a first start could not make before
/// the folder existed is made by `take_lines` (integration review 21 Nov, F13).
static LINK_LATER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `named`: a folder named at launch (`--data-dir`, `HEIMDALL_DATA`: lab runs, tests). Its paths are still checked,
/// but the user's own engine path (`~/.cache/heimdall/…`) is never linked to or from it.
pub fn start(data: &Path, home: &Path, user_home: &Path, named: bool) {
    let mut lines = vec![];
    let places = Places { data: data.into(), home: home.into(), user_home: user_home.into() };
    match relocate::apply(&places) {
        Ok(None) => {}
        Ok(Some(r)) => {
            lines.push(format!(
                "Heimdall folder: moved from {} (home {}); {} files and {} links now name this Mac's paths",
                r.from.data.display(), r.from.home.display(), r.files.len(), r.links.len()
            ));
            for link in &r.missing {
                lines.push(format!("Heimdall folder: {} points at nothing on this Mac", data.join(link).display()));
            }
        }
        Err(e) => lines.push(format!("Heimdall folder: {e}")),
    }
    if !named {
        lines.extend(drama3_link(data, &engine_path(user_home), Some(&personal_engine_path(user_home))));
    }
    LINK_LATER.store(!named && !data.is_dir(), std::sync::atomic::Ordering::Release);
    *PLACES.lock().unwrap_or_else(|e| e.into_inner()) = Some(places);
    LINES.lock().unwrap_or_else(|e| e.into_inner()).extend(lines);
}

/// The lines `start` left for the log. Called once the log is open, so the folder exists: a first start, which ran
/// before the folder did, records its places now (otherwise a folder moved after its first session would arrive with
/// no record of the old paths). Only a `start` (the t3native edition) leaves places; other editions get nothing.
pub fn take_lines() -> Vec<String> {
    let mut lines = std::mem::take(&mut *LINES.lock().unwrap_or_else(|e| e.into_inner()));
    if let Some(places) = PLACES.lock().unwrap_or_else(|e| e.into_inner()).take() {
        if let Err(e) = relocate::stamp(&places) {
            lines.push(format!("Heimdall folder: {e}"));
        }
        if LINK_LATER.swap(false, std::sync::atomic::Ordering::AcqRel) {
            lines.extend(drama3_link(&places.data, &engine_path(&places.user_home), Some(&personal_engine_path(&places.user_home))));
        }
    }
    lines
}

/// Heimdall T3's own engine path.
pub fn engine_path(user_home: &Path) -> PathBuf {
    expand(T3_DRAMA3_MODEL, user_home)
}

/// The personal edition's engine path: weights there are pointed at, the path itself is never written.
pub fn personal_engine_path(user_home: &Path) -> PathBuf {
    expand(DRAMA3_MODEL, user_home)
}

fn expand(raw: &str, user_home: &Path) -> PathBuf {
    let p = raw.trim();
    match p.strip_prefix("~/") {
        Some(rest) => user_home.join(rest),
        None => PathBuf::from(p),
    }
}

fn dangling(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()) && fs::metadata(p).is_err()
}

/// Connects the folder's `models/drama3` and Heimdall T3's engine path, whichever side has the weights; when neither
/// has them but `shared` (the personal edition's path) does, the folder points at those and the engine at the folder.
/// `shared` is only ever a link target. Never copies, moves or removes weights; only makes a link where nothing is, or
/// replaces a link that points at nothing (the folder moved). Nothing is made before the folder exists (a first start
/// before Setup).
pub fn drama3_link(data: &Path, engine: &Path, shared: Option<&Path>) -> Option<String> {
    if !data.is_dir() {
        return None;
    }
    let inside = data.join(DRAMA3_IN_FOLDER);
    let inside_dir = fs::metadata(&inside).is_ok_and(|m| m.is_dir());
    let engine_dir = fs::metadata(engine).is_ok_and(|m| m.is_dir());
    // A link that points at nothing counts as nothing there.
    let inside_free = fs::symlink_metadata(&inside).is_err() || dangling(&inside);
    let engine_free = fs::symlink_metadata(engine).is_err() || dangling(engine);
    let link = |from: &Path, to: &Path| -> Result<(), String> {
        fs::create_dir_all(from.parent().unwrap_or(from)).map_err(|e| e.to_string())?;
        let tmp = from.with_file_name(format!(".{}.link", from.file_name().unwrap_or_default().to_string_lossy()));
        let _ = fs::remove_file(&tmp);
        std::os::unix::fs::symlink(to, &tmp).map_err(|e| e.to_string())?;
        fs::rename(&tmp, from).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            e.to_string()
        })
    };
    if inside_free && engine_dir {
        return Some(match link(&inside, engine) {
            Ok(()) => format!("Drama 3 weights: the folder points at {}", engine.display()),
            Err(e) => format!("Drama 3 weights: could not link {}: {e}", inside.display()),
        });
    }
    // ---- t3native integration: the personal edition's weights, pointed at and never written ----
    let shared = shared.filter(|s| *s != engine && fs::metadata(s).is_ok_and(|m| m.is_dir()));
    if let (true, false, true, Some(shared)) = (inside_free, engine_dir, engine_free, shared) {
        if let Err(e) = link(&inside, shared) {
            return Some(format!("Drama 3 weights: could not link {}: {e}", inside.display()));
        }
        return Some(match link(engine, &inside) {
            Ok(()) => format!(
                "Drama 3 weights: the folder points at {} and the engine reads them from {}",
                shared.display(), inside.display()
            ),
            Err(e) => format!("Drama 3 weights: could not link {}: {e}", engine.display()),
        });
    }
    if inside_dir && engine_free {
        return Some(match link(engine, &inside) {
            Ok(()) => format!("Drama 3 weights: the engine reads them from {}", inside.display()),
            Err(e) => format!("Drama 3 weights: could not link {}: {e}", engine.display()),
        });
    }
    if dangling(&inside) && !engine_dir {
        let to = fs::read_link(&inside).map(|t| t.display().to_string()).unwrap_or_default();
        return Some(format!(
            "Drama 3 weights are not on this Mac: {} points at {to}, which is missing; put the weights at {}",
            inside.display(), engine.display()
        ));
    }
    None
}

#[cfg(test)]
#[path = "t3native_folder_tests.rs"]
mod tests;
