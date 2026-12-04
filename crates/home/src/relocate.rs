//! t3native: one folder that moves between Macs (docs/t3native/one-folder.md).
//!
//! Heimdall T3 keeps everything it owns in its data folder, so moving to a new Mac is copying that folder
//! (`scripts/move_heimdall.sh`). A few files inside it name absolute paths: the folder itself, the home folder or the
//! user's home (`/Users/<name>/…`). The folder records where it was last opened, and on which Mac, in `folder.json`.
//! When the app starts on another Mac or as another user (a real move of the folder), `apply` rewrites those paths in
//! place before anything opens a file, and repoints links that named the old places. A change of home on the same
//! Mac (Setup's home step, Home Folder…) only records the new places: nothing is rewritten, because the files under
//! the user's home did not move.
//!
//! What is rewritten: `*.json` and `*.toml` files directly in the folder and directly in each of `REWRITE_DIRS`, except
//! dated files (a name with a `YYYY-MM-DD` date is a record), and links in those places and anywhere under
//! `LINK_TREES`. History (the archive, the journal, logs, `*.jsonl`, islands' clicks in `floating-islands/responses`)
//! is never rewritten: it keeps the paths as they were written. Files under `models/` are never read; only its links.
//! A rewrite dir or link tree that is itself a link is never followed: nothing outside the folder is read or written.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Where the folder was last opened, inside the folder.
pub const FILE: &str = "folder.json";
/// Folders whose own settings-like files are rewritten after a move (besides the top level); not their subfolders.
pub const REWRITE_DIRS: &[&str] = &["floating-islands", "floating-islands/islands", "setup"];
/// Folders whose links (only) are repointed, at any depth.
pub const LINK_TREES: &[&str] = &["models"];
const REWRITE_EXTENSIONS: &[&str] = &["json", "toml"];

/// The three places a path inside the folder can name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Places {
    pub data: PathBuf,
    pub home: PathBuf,
    pub user_home: PathBuf,
}

/// What `apply` did after a move.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Relocated {
    pub from: Places,
    /// Files whose paths were rewritten, relative to the folder.
    pub files: Vec<PathBuf>,
    /// Links repointed, relative to the folder.
    pub links: Vec<PathBuf>,
    /// Links whose target does not exist on this Mac (a pointer to weights left behind), relative to the folder.
    pub missing: Vec<PathBuf>,
}

/// `folder.json`: the places and the Mac (`machine_id`); during a move, where it is going, what is already done and the
/// one entry being written, so a retry or a start after a crash never rewrites a file twice (a new place can contain
/// the old one: `/Users/a` → `/Users/a/H`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Stored {
    #[serde(flatten)]
    places: Option<Places>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    machine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    toward: Option<Places>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    done: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<Pending>,
}

/// The entry being rewritten: written once it holds `after` (FNV-1a of its new bytes, or of a link's new target).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Pending {
    path: PathBuf,
    after: String,
}

impl Stored {
    fn at(places: &Places, machine: Option<String>) -> Self {
        Stored { places: Some(places.clone()), machine, ..Default::default() }
    }
}

/// `Ok(None)`: no `folder.json`. A `folder.json` that is there but can't be read is an error, never a fresh start: its
/// old places would be lost.
fn read_stored(data: &Path) -> Result<Option<Stored>, String> {
    let path = data.join(FILE);
    let bytes = match fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    match serde_json::from_slice::<Stored>(&bytes) {
        Ok(s) if s.places.is_some() => Ok(Some(s)),
        Ok(_) => Err(format!("{} names no places; paths are not rewritten until it is fixed or removed", path.display())),
        Err(e) => Err(format!("{} cannot be read ({e}); paths are not rewritten until it is fixed or removed", path.display())),
    }
}

fn write_stored(data: &Path, stored: &Stored) -> Result<(), String> {
    write_atomic(&data.join(FILE), &serde_json::to_vec_pretty(stored).map_err(|e| e.to_string())?)
}

pub fn read(data: &Path) -> Option<Places> {
    read_stored(data).ok().flatten()?.places
}

/// This Mac's hardware UUID (`gethostuuid`), hex. It names the Mac in `folder.json`; it never leaves the folder.
#[cfg(target_os = "macos")]
pub fn machine_id() -> Option<String> {
    #[repr(C)]
    struct Timespec {
        tv_sec: i64,
        tv_nsec: i64,
    }
    extern "C" {
        fn gethostuuid(id: *mut u8, wait: *const Timespec) -> i32;
    }
    let mut id = [0u8; 16];
    let wait = Timespec { tv_sec: 1, tv_nsec: 0 };
    // SAFETY: `id` is the 16 bytes gethostuuid(2) writes; `wait` lives across the call.
    let ok = unsafe { gethostuuid(id.as_mut_ptr(), &wait) } == 0;
    (ok && id.iter().any(|b| *b != 0)).then(|| id.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(not(target_os = "macos"))]
pub fn machine_id() -> Option<String> {
    None
}

/// App start, before anything opens a file in `now.data`: see `apply_on`, on this Mac.
pub fn apply(now: &Places) -> Result<Option<Relocated>, String> {
    apply_on(now, machine_id().as_deref())
}

/// Records the folder's places once the folder exists (a first start creates it after `apply` ran). Never overwrites
/// a `folder.json` that is there. `Ok(true)`: recorded now.
pub fn stamp(now: &Places) -> Result<bool, String> {
    if !now.data.is_dir() || read_stored(&now.data)?.is_some() {
        return Ok(false);
    }
    write_stored(&now.data, &Stored::at(now, machine_id())).map(|()| true)
}

/// Records the folder's places the first time. When the folder was last opened on another Mac (`machine`) or by another
/// user (the user's home changed), rewrites the old places to the new ones. Otherwise (the same Mac and user, a home
/// changed in Setup or the folder moved to another disk) only records the new places. `Ok(None)`: nothing rewritten.
/// A file that fails to rewrite is left as it was and named in the error; `folder.json` then keeps the old places with
/// what is done, so the next start finishes the rest.
pub fn apply_on(now: &Places, machine: Option<&str>) -> Result<Option<Relocated>, String> {
    let data = &now.data;
    let Some(stored) = read_stored(data)? else {
        if data.is_dir() {
            write_stored(data, &Stored::at(now, machine.map(str::to_owned)))?;
        }
        return Ok(None);
    };
    let from = stored.places.clone().expect("read_stored keeps only stored places");
    let other_mac = matches!((stored.machine.as_deref(), machine), (Some(a), Some(b)) if a != b);
    if !other_mac && from.user_home == now.user_home {
        let machine = machine.map(str::to_owned).or(stored.machine.clone());
        if from != *now || stored.machine != machine || stored.toward.is_some() {
            write_stored(data, &Stored::at(now, machine))?;
        }
        return Ok(None);
    }
    let resuming = stored.toward.as_ref() == Some(now);
    let mut progress = Stored {
        places: Some(from.clone()),
        machine: stored.machine.clone(),
        toward: Some(now.clone()),
        done: if resuming { stored.done.clone() } else { vec![] },
        pending: None,
    };
    // A start that stopped while writing one entry: done if it already holds the new bytes.
    if let Some(p) = stored.pending.as_ref().filter(|_| resuming) {
        if holds(&data.join(&p.path), &p.after) {
            progress.done.push(p.path.clone());
        }
    }
    write_stored(data, &progress)?;
    let pairs = pairs(&from, now);
    let mut done = Relocated { from: from.clone(), files: vec![], links: vec![], missing: vec![] };
    let (candidates, mut errors) = candidates(data);
    for (path, links_only) in candidates {
        let rel = path.strip_prefix(data).unwrap_or(&path).to_path_buf();
        let Ok(md) = fs::symlink_metadata(&path) else { continue };
        let skip = progress.done.contains(&rel);
        if md.file_type().is_symlink() {
            if !skip {
                match new_target(&path, &pairs) {
                    Ok(Some(target)) => {
                        let wrote = write_entry(data, &mut progress, &rel, target.as_bytes(), || relink(&path, &target))?;
                        match wrote {
                            Ok(()) => done.links.push(rel.clone()),
                            Err(e) => errors.push(e),
                        }
                    }
                    Ok(None) => {}
                    Err(e) => errors.push(e),
                }
            }
            if fs::metadata(&path).is_err() {
                done.missing.push(rel);
            }
        } else if !skip && !links_only && md.is_file() && rel != Path::new(FILE) && rewritable(&path) {
            match new_text(&path, &pairs) {
                Ok(Some(text)) => match write_entry(data, &mut progress, &rel, text.as_bytes(), || write_atomic(&path, text.as_bytes()))? {
                    Ok(()) => done.files.push(rel),
                    Err(e) => errors.push(e),
                },
                Ok(None) => {}
                Err(e) => errors.push(e),
            }
        }
    }
    if !errors.is_empty() {
        write_stored(data, &progress)?;
        return Err(format!("the folder moved from {}; not every path was rewritten: {}", from.data.display(), errors.join("; ")));
    }
    write_stored(data, &Stored::at(now, machine.map(str::to_owned)))?;
    Ok(Some(done))
}

/// Writes one entry with `folder.json` naming it as pending first and done after. The outer error is `folder.json`'s
/// (the move stops); the inner one is the entry's (named, retried next start).
fn write_entry(
    data: &Path,
    progress: &mut Stored,
    rel: &Path,
    after: &[u8],
    write: impl FnOnce() -> Result<(), String>,
) -> Result<Result<(), String>, String> {
    progress.pending = Some(Pending { path: rel.to_path_buf(), after: fnv(after) });
    write_stored(data, progress)?;
    let wrote = write();
    progress.pending = None;
    if wrote.is_ok() {
        progress.done.push(rel.to_path_buf());
        write_stored(data, progress)?;
    }
    Ok(wrote)
}

/// Whether `path` (a file, or a link's target) already holds the bytes whose FNV-1a is `after`.
fn holds(path: &Path, after: &str) -> bool {
    let Ok(md) = fs::symlink_metadata(path) else { return false };
    let bytes = if md.file_type().is_symlink() {
        fs::read_link(path).map(|t| t.to_string_lossy().into_owned().into_bytes())
    } else {
        fs::read(path)
    };
    bytes.is_ok_and(|b| fnv(&b) == after)
}

/// FNV-1a 64, hex: stable across builds (std's hasher is not).
fn fnv(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// (old, new) prefixes, longest old first, so the folder wins over the home that holds it. Unchanged places stay in
/// (as themselves), so a shorter changed place never rewrites a path inside a longer unchanged one. When the home and
/// the user's home were the same folder, the user's home's mapping wins: a home picked inside it on the new Mac does
/// not pull `~/.cache` or `~/bin` into it.
fn pairs(from: &Places, to: &Places) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = [(&from.data, &to.data), (&from.user_home, &to.user_home), (&from.home, &to.home)]
        .into_iter()
        .filter(|(a, _)| a.is_absolute() && a.as_os_str().len() > 1)
        .map(|(a, b)| (a.to_string_lossy().trim_end_matches('/').to_string(), b.to_string_lossy().trim_end_matches('/').to_string()))
        .collect();
    v.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
    v.dedup_by(|later, kept| later.0 == kept.0);
    v
}

/// A character before a path's first `/` that can't be part of a longer path: the path starts there.
fn starts_after(before: &str) -> bool {
    match before.chars().next_back() {
        None => true,
        Some(c) => c.is_whitespace() || "\"'=:,[{(<>|;".contains(c),
    }
}

/// A character after an old prefix that ends it as a whole path: a path inside it, or the end of the string. A space,
/// a dot or any other name character continues the name (`…/Heimdall T3` is not inside `…/Heimdall`).
fn ends_at(c: Option<char>) -> bool {
    c.is_none_or(|c| c.is_control() || "/\"':,;]}<>|".contains(c))
}

/// Percent-encoding of a path as a `file://` URL writes it (RFC 3986 unreserved characters and `/` kept).
fn url_encoded(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// One pass over `text`: each old prefix that stands as a whole path (not in the middle of another path, not followed
/// by more of a file name) becomes its new prefix. Replaced text is never scanned again. After `file://` the
/// percent-encoded spelling is matched (and written) first.
pub fn rewrite(text: &str, pairs: &[(String, String)]) -> String {
    rewrite_with(text, pairs, &url_pairs(pairs))
}

/// The percent-encoded spellings of raw (unescaped) pairs; they hold no quote or backslash, so they suit any string.
fn url_pairs(raw: &[(String, String)]) -> Vec<(String, String)> {
    raw.iter().map(|(a, b)| (url_encoded(a), url_encoded(b))).collect()
}

/// `rewrite` with the `file://` table given: a file's strings hold its paths escaped, but its URLs encode the raw path.
fn rewrite_with(text: &str, pairs: &[(String, String)], url_pairs: &[(String, String)]) -> String {
    let in_url: [&[(String, String)]; 2] = [url_pairs, pairs];
    let plain: [&[(String, String)]; 1] = [pairs];
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    'scan: while i < text.len() {
        let rest = &text[i..];
        let before = &text[..i];
        let url = before.ends_with("file://");
        if rest.starts_with('/') && (url || starts_after(before)) {
            let tables: &[&[(String, String)]] = if url { &in_url } else { &plain };
            for table in tables {
                for (old, new) in table.iter() {
                    if let Some(after) = rest.strip_prefix(old.as_str()) {
                        if ends_at(after.chars().next()) {
                            out.push_str(new);
                            i += old.len();
                            continue 'scan;
                        }
                    }
                }
            }
        }
        let c = rest.chars().next().expect("i is inside text");
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// A path as it appears inside a JSON (or TOML basic) string: `"` and `\` escaped, control characters as `\u00XX`.
fn string_escaped(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c => out.push(c),
        }
    }
    out
}

fn rewritable(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| REWRITE_EXTENSIONS.contains(&e)) && !dated(name)
}

/// A name with a `YYYY-MM-DD` date in it: a record of that day, not a setting.
fn dated(name: &str) -> bool {
    let b = name.as_bytes();
    b.windows(10).any(|w| {
        w.iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() })
    })
}

/// The file's text with the paths rewritten (paths written escaped, as its strings hold them), or `None` when nothing
/// changes. A file that is not UTF-8 is not a settings file; any other read error is an error.
fn new_text(path: &Path, pairs: &[(String, String)]) -> Result<Option<String>, String> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if matches!(e.kind(), ErrorKind::InvalidData | ErrorKind::NotFound) => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let escaped: Vec<(String, String)> = pairs.iter().map(|(a, b)| (string_escaped(a), string_escaped(b))).collect();
    let new = rewrite_with(&text, &escaped, &url_pairs(pairs));
    Ok((new != text).then_some(new))
}

/// The new target of a link whose absolute target names an old place.
fn new_target(path: &Path, pairs: &[(String, String)]) -> Result<Option<String>, String> {
    let target = fs::read_link(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let old = target.to_string_lossy();
    if !old.starts_with('/') {
        return Ok(None); // relative links travel as they are
    }
    let new = rewrite(&old, pairs);
    Ok((new != old).then_some(new))
}

fn relink(path: &Path, target: &str) -> Result<(), String> {
    let tmp = path.with_file_name(format!(".{}.relink", path.file_name().unwrap_or_default().to_string_lossy()));
    let _ = fs::remove_file(&tmp);
    std::os::unix::fs::symlink(target, &tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

/// A folder inside `data` reached only through real folders (no link on the way). `Ok(false)`: not there, or a link.
fn real_dir(data: &Path, rel: &str) -> Result<bool, String> {
    let mut p = data.to_path_buf();
    for part in Path::new(rel).components() {
        p.push(part);
        match fs::symlink_metadata(&p) {
            Ok(md) if md.file_type().is_dir() => {}
            Ok(_) => return Ok(false),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(format!("{}: {e}", p.display())),
        }
    }
    Ok(true)
}

/// (path, links only): the entries directly in the folder and in each rewrite dir, and every link under the link
/// trees, and the errors reading them. Links are not followed, nor are rewrite dirs or link trees that are links.
fn candidates(data: &Path) -> (Vec<(PathBuf, bool)>, Vec<String>) {
    let mut out = vec![];
    let mut errors = vec![];
    for rel in std::iter::once("").chain(REWRITE_DIRS.iter().copied()) {
        match real_dir(data, rel) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(e) => { errors.push(e); continue }
        }
        let dir = if rel.is_empty() { data.to_path_buf() } else { data.join(rel) };
        match fs::read_dir(&dir) {
            Ok(entries) => {
                for entry in entries {
                    match entry {
                        Ok(entry) if !entry.file_type().is_ok_and(|t| t.is_dir()) => out.push((entry.path(), false)),
                        Ok(_) => {}
                        Err(e) => errors.push(format!("{}: {e}", dir.display())),
                    }
                }
            }
            Err(e) => errors.push(format!("{}: {e}", dir.display())),
        }
    }
    for tree in LINK_TREES {
        match real_dir(data, tree) {
            Ok(true) => links_under(&data.join(tree), &mut out, &mut errors),
            Ok(false) => {}
            Err(e) => errors.push(e),
        }
    }
    out.sort();
    (out, errors)
}

fn links_under(dir: &Path, out: &mut Vec<(PathBuf, bool)>, errors: &mut Vec<String>) {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) => return errors.push(format!("{}: {e}", dir.display())),
    };
    for entry in entries {
        let Ok(entry) = entry else { continue };
        let Ok(t) = entry.file_type() else { continue };
        if t.is_dir() {
            links_under(&entry.path(), out, errors);
        } else if t.is_symlink() {
            out.push((entry.path(), true));
        }
    }
}

/// Temp file created with the file's permissions (0600 for a new one, never wider for a moment), fsync, rename; the
/// temp file is removed on any error.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_file_name(format!(".{}.{}", path.file_name().unwrap_or_default().to_string_lossy(), std::process::id()));
    let mode = fs::metadata(path).map(|m| m.permissions().mode() & 0o7777).unwrap_or(0o600);
    let _ = fs::remove_file(&tmp);
    let result = (|| {
        let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(&tmp)?;
        // The umask may have narrowed the mode; the file's own permissions are kept exactly.
        f.set_permissions(fs::Permissions::from_mode(mode))?;
        f.write_all(bytes)?;
        f.sync_all()?;
        fs::rename(&tmp, path)
    })();
    result.map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

#[cfg(test)]
#[path = "relocate_tests.rs"]
mod tests;
