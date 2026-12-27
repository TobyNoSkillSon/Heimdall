//! Private, verified copy of an external engine's executable for one launch.
//!
//! Validation hashes the package executable, but the kernel executes a path. Anything
//! that can write the package could swap that path between the check and `exec`. To
//! close that window, every launch copies the executable through a no-follow file
//! descriptor into a private `0700` directory under `<data_root>/engines-run/`, using
//! exclusive creation, and hashes the bytes as it copies. The copy runs only when its
//! SHA-256 equals the digest covered by the validated (and, for remote or saved
//! selections, previously approved) content pin. The child's working directory is
//! the package directory, entered by `fchdir` on a handle opened without following
//! symlinks, so package-relative data paths keep working. Assets and weights are
//! never copied.
//!
//! Only the executable is pinned this way, so the package must not hold other code
//! that could run. These cases fail closed:
//! - a symlink, device, FIFO or socket anywhere in the package;
//! - any other file with an execute bit (a wrapper could `exec` it unverified);
//! - a script whose interpreter line names a relative path or a path inside the data
//!   root, or passes `env` any option except `-S` or any `NAME=value` assignment;
//! - a Mach-O binary that loads libraries through `@executable_path` or
//!   `@loader_path`, from the data root, or with dyld environment commands;
//! - any other executable format.
//!
//! macOS download protection is kept: a `com.apple.quarantine` mark on the package
//! executable is read from the same descriptor the bytes are copied from, written to
//! the private copy, and read back before launch. Any error or mismatch fails closed.
//!
//! Cleanup never deletes recursively. Each launch directory is named exactly
//! `<pid>-<seq>` and holds an ownership marker naming the launch, package folder and
//! executable. Removal (when the session ends, or at the next open for a launch whose
//! process is gone) unlinks only the generated executable and marker and removes only
//! directories that are then empty, all by no-follow descriptors. Anything else found
//! there is left untouched, and so is every launch of a live process.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{anyhow, bail, Result};

use crate::manifest::{Engine, EngineKind, ScanLimits};

/// Directory under the data root that holds per-launch private executable copies.
pub(crate) const RUN_DIR: &str = "engines-run";

/// Upper bound on package entries walked when checking for undeclared code.
const MAX_PACKAGE_ENTRIES: usize = 10_000;
/// Upper bound on package directory depth walked when checking for undeclared code.
const MAX_PACKAGE_DEPTH: usize = 32;
/// macOS reads at most this many bytes of a `#!` line.
const MAX_SHEBANG_BYTES: usize = 512;
/// Upper bound on slices in a universal (fat) Mach-O.
const MAX_MACHO_SLICES: u32 = 8;
/// Upper bound on the Mach-O load command area read per slice.
const MAX_MACHO_COMMAND_BYTES: u32 = 16 * 1024 * 1024;
/// Ownership marker written into every launch directory at creation.
const LAUNCH_MARKER: &str = "heimdall-engine-launch";
/// First line of the ownership marker.
const LAUNCH_MARKER_HEADER: &str = "heimdall-engine-launch 1";
/// Upper bound on the marker size read during a sweep.
const MAX_MARKER_BYTES: u64 = 1024;
/// macOS download protection attribute kept on the private copy.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const QUARANTINE_XATTR: &str = "com.apple.quarantine";
/// Upper bound on a quarantine mark; a larger one is treated as ambiguous and refused.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const MAX_QUARANTINE_BYTES: usize = 4096;

static LAUNCH_SEQ: AtomicU64 = AtomicU64::new(0);

/// Why staging refused a launch.
#[derive(Debug)]
pub(crate) enum StageError {
    /// The executable on disk no longer matches the validated digest.
    Changed,
    /// The package layout or executable format cannot be pinned safely.
    Unsupported(String),
    /// Filesystem error while creating the private copy.
    Io(anyhow::Error),
}

impl std::fmt::Display for StageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Changed => f.write_str("engine executable changed since validation"),
            Self::Unsupported(why) => write!(f, "unsupported engine package: {why}"),
            Self::Io(err) => write!(f, "could not prepare engine executable: {err}"),
        }
    }
}

impl From<anyhow::Error> for StageError {
    fn from(err: anyhow::Error) -> Self {
        Self::Io(err)
    }
}

impl From<std::io::Error> for StageError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.into())
    }
}

fn unsupported(why: impl Into<String>) -> StageError {
    StageError::Unsupported(why.into())
}

/// A private executable copy whose bytes match the validated digest, plus a
/// no-follow handle on the package directory used as the child's working directory.
/// Dropping it removes the copy.
pub(crate) struct StagedExecutable {
    run_root: PathBuf,
    launch_name: String,
    package_name: String,
    exe_name: String,
    program: PathBuf,
    package_dir: PathBuf,
    #[cfg(unix)]
    package_fd: File,
}

impl std::fmt::Debug for StagedExecutable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StagedExecutable")
            .field("program", &self.program)
            .field("package_dir", &self.package_dir)
            .finish()
    }
}

impl StagedExecutable {
    /// Path of the private verified copy to execute.
    pub(crate) fn program(&self) -> &Path {
        &self.program
    }

    /// Package directory the child runs in (for diagnostics; launches use the handle).
    #[allow(dead_code)]
    pub(crate) fn package_dir(&self) -> &Path {
        &self.package_dir
    }

    /// Directory handle opened without following symlinks; the child `fchdir`s to it.
    #[cfg(unix)]
    pub(crate) fn package_dir_fd(&self) -> std::os::unix::io::RawFd {
        use std::os::unix::io::AsRawFd;
        self.package_fd.as_raw_fd()
    }
}

impl Drop for StagedExecutable {
    fn drop(&mut self) {
        // Only what this launch generated; anything else found there stays.
        #[cfg(unix)]
        remove_launch(&self.run_root, &self.launch_name, &self.package_name, &self.exe_name);
    }
}

#[cfg(not(unix))]
pub(crate) fn stage_executable(
    _data_root: &Path,
    _engines_dir: &Path,
    _engine: &Engine,
    _limits: ScanLimits,
) -> std::result::Result<StagedExecutable, StageError> {
    Err(unsupported("external engines need macOS"))
}

#[cfg(not(unix))]
pub(crate) fn sweep_stale_runs(_data_root: &Path) {}

/// Copies the validated executable of `engine` into a fresh private directory, failing
/// closed unless the copied bytes hash to `engine.executable_sha256` and the package
/// holds no other code that could run.
#[cfg(unix)]
pub(crate) fn stage_executable(
    data_root: &Path,
    engines_dir: &Path,
    engine: &Engine,
    limits: ScanLimits,
) -> std::result::Result<StagedExecutable, StageError> {
    use crate::manifest::{
        encode_hex_lower, open_dir_no_follow, open_regular_under_dir_fd, open_subdir_at,
        validate_relative_path,
    };
    use sha2::{Digest, Sha256};
    use std::io::{Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::io::{AsRawFd, FromRawFd};

    let EngineKind::External { executable_rel, .. } = &engine.kind else {
        return Err(unsupported("not an external engine"));
    };
    let expected = engine
        .executable_sha256
        .as_deref()
        .ok_or_else(|| unsupported("executable digest missing"))?;
    let segments = validate_relative_path(executable_rel).map_err(|e| unsupported(e.to_string()))?;
    let exe_name = segments
        .last()
        .cloned()
        .ok_or_else(|| unsupported("executable path is empty"))?;
    if engine.dir_name.is_empty() || engine.dir_name.contains('/') || engine.dir_name.starts_with('.') {
        return Err(unsupported("invalid package directory name"));
    }

    let engines_fd = open_dir_no_follow(engines_dir)
        .map_err(|_| unsupported("engines directory must be a real directory"))?;
    let package_fd = open_subdir_at(&engines_fd, &engine.dir_name)
        .map_err(|_| unsupported("package directory must be a real directory"))?;
    drop(engines_fd);

    check_package_tree(&engine.package_dir, &segments.join("/"))?;

    let (mut source, meta) =
        open_regular_under_dir_fd(&package_fd, &segments).map_err(|_| StageError::Changed)?;
    if meta.len() == 0 {
        return Err(unsupported("engine executable is empty"));
    }
    if meta.len() > limits.max_executable_bytes {
        return Err(StageError::Changed);
    }
    if meta.permissions().mode() & 0o111 == 0 {
        return Err(unsupported("engine executable is not marked executable"));
    }

    let canon_data_root = fs::canonicalize(data_root)?;
    let canon_engines = fs::canonicalize(engines_dir)?;
    let forbidden = [canon_data_root.clone(), canon_engines];

    if !is_plain_segment(&engine.dir_name) || !is_plain_segment(&exe_name) || engine.dir_name == LAUNCH_MARKER {
        return Err(unsupported("package or executable name cannot be staged"));
    }
    let (run_root_path, run_root_fd) = ensure_private_dir(&canon_data_root, RUN_DIR)?;
    let (launch_name, run_dir, run_dir_fd) = create_launch_dir(&run_root_path, &run_root_fd)?;
    drop(run_root_fd);

    // Build the guard first so every later error removes what this launch generated.
    let staged = StagedExecutable {
        run_root: run_root_path.clone(),
        launch_name: launch_name.clone(),
        package_name: engine.dir_name.clone(),
        exe_name: exe_name.clone(),
        program: run_dir.join(&engine.dir_name).join(&exe_name),
        package_dir: engine.package_dir.clone(),
        package_fd,
    };
    write_launch_marker(&run_dir_fd, &launch_name, &engine.dir_name, &exe_name)?;

    // `<launch>/<package dir name>/<executable name>`: diagnostics keep the package name.
    mkdir_private_at(&run_dir_fd, &engine.dir_name)?;
    let pkg_copy_dir = open_subdir_at(&run_dir_fd, &engine.dir_name)?;
    drop(run_dir_fd);

    let cname = std::ffi::CString::new(exe_name.as_bytes())
        .map_err(|_| unsupported("executable name contains NUL"))?;
    // SAFETY: valid directory fd and NUL-terminated name; the fd returned is owned below.
    let out_fd = unsafe {
        libc::openat(
            pkg_copy_dir.as_raw_fd(),
            cname.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if out_fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: `out_fd` is a freshly opened descriptor owned by nobody else.
    let mut out = unsafe { File::from_raw_fd(out_fd) };
    drop(pkg_copy_dir);

    let mut hasher = Sha256::new();
    let mut total: u64 = 0;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = source.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > limits.max_executable_bytes {
            return Err(StageError::Changed);
        }
        hasher.update(&buf[..n]);
        out.write_all(&buf[..n])?;
    }
    let digest: [u8; 32] = hasher.finalize().into();
    if encode_hex_lower(&digest) != expected {
        return Err(StageError::Changed);
    }

    // macOS download protection travels with the bytes, read from the same descriptor
    // the bytes came from. Written while the copy is still writable; verified below.
    let source_mark = read_quarantine(&source)?;
    drop(source);
    if let Some(mark) = &source_mark {
        write_quarantine(&out, mark)?;
    }

    // Format checks read the private copy, i.e. exactly the bytes that will run.
    check_launch_format(&out, total, &forbidden)?;

    // Owner read+execute only; no further writes through any path.
    // SAFETY: `out` is a valid open descriptor.
    if unsafe { libc::fchmod(out.as_raw_fd(), 0o500 as libc::mode_t) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    out.sync_all()?;
    // Final check before the copy may run: the mark is exactly the source's.
    quarantine_kept(source_mark.as_deref(), read_quarantine(&out)?.as_deref())?;
    drop(out);

    Ok(staged)
}

/// Removes what crashed launches generated, for launches whose process is gone. Only
/// an exactly named `<pid>-<seq>` directory owned by this user, with a marker owned by
/// this user that names that same launch, qualifies; then only its generated
/// executable and marker are unlinked and only directories left empty are removed.
/// Nothing is deleted recursively, and unrelated files stay.
#[cfg(unix)]
pub(crate) fn sweep_stale_runs(data_root: &Path) {
    use crate::manifest::open_regular_in_dir;
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;

    let root = data_root.join(RUN_DIR);
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    match fs::symlink_metadata(&root) {
        Ok(meta) if meta.file_type().is_dir() && meta.uid() == uid => {}
        _ => return,
    }
    let Ok(entries) = fs::read_dir(&root) else {
        return;
    };
    let me = std::process::id();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(pid) = parse_launch_name(name) else { continue };
        if pid == me || process_alive(pid) {
            continue;
        }
        let launch = root.join(name);
        match fs::symlink_metadata(&launch) {
            Ok(meta) if meta.file_type().is_dir() && meta.uid() == uid => {}
            _ => continue,
        }
        let Ok((file, meta)) = open_regular_in_dir(&launch, LAUNCH_MARKER) else { continue };
        if meta.uid() != uid || meta.len() > MAX_MARKER_BYTES {
            continue;
        }
        let mut text = String::new();
        if file.take(MAX_MARKER_BYTES).read_to_string(&mut text).is_err() {
            continue;
        }
        let Some((package, exe)) = parse_launch_marker(&text, name) else { continue };
        remove_launch(&root, name, &package, &exe);
    }
}

/// `Some(pid)` only for a name exactly as `create_launch_dir` generates it.
fn parse_launch_name(name: &str) -> Option<u32> {
    let (pid, seq) = name.split_once('-')?;
    let pid: u32 = pid.parse().ok()?;
    let seq: u64 = seq.parse().ok()?;
    (format!("{pid}-{seq}") == name).then_some(pid)
}

/// `(package folder, executable)` from a marker that names exactly `launch`.
fn parse_launch_marker(text: &str, launch: &str) -> Option<(String, String)> {
    let mut lines = text.split('\n');
    if lines.next()? != LAUNCH_MARKER_HEADER || lines.next()? != launch {
        return None;
    }
    let package = lines.next()?;
    let exe = lines.next()?;
    if lines.next() != Some("") || lines.next().is_some() {
        return None;
    }
    if !is_plain_segment(package) || !is_plain_segment(exe) || package == LAUNCH_MARKER {
        return None;
    }
    Some((package.to_string(), exe.to_string()))
}

/// One path component with no separators, NUL, line breaks or dot names.
fn is_plain_segment(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != "."
        && name != ".."
        && !name.contains(|c: char| matches!(c, '/' | '\0' | '\n' | '\r'))
}

#[cfg(unix)]
fn write_launch_marker(launch_fd: &File, launch: &str, package: &str, exe: &str) -> Result<()> {
    use std::io::Write;
    use std::os::unix::io::{AsRawFd, FromRawFd};
    let cname = std::ffi::CString::new(LAUNCH_MARKER).map_err(|_| anyhow!("marker name"))?;
    // SAFETY: valid directory fd and NUL-terminated name; the fd returned is owned below.
    let fd = unsafe {
        libc::openat(
            launch_fd.as_raw_fd(),
            cname.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: freshly opened descriptor owned by nobody else.
    let mut file = unsafe { File::from_raw_fd(fd) };
    write!(file, "{LAUNCH_MARKER_HEADER}\n{launch}\n{package}\n{exe}\n")?;
    Ok(())
}

/// Unlinks the generated executable and marker of one launch and removes its folders
/// only once empty, walking by no-follow descriptors. Stops, leaving the marker, as
/// soon as anything unexpected remains, so unrelated contents are never touched.
#[cfg(unix)]
fn remove_launch(run_root: &Path, launch: &str, package: &str, exe: &str) {
    use crate::manifest::{open_dir_no_follow, open_subdir_at};

    let Ok(root_fd) = open_dir_no_follow(run_root) else { return };
    let Ok(launch_fd) = open_subdir_at(&root_fd, launch) else { return };
    match open_subdir_at(&launch_fd, package) {
        Ok(package_fd) => {
            if own_regular_at(&package_fd, exe) {
                unlink_at(&package_fd, exe, 0);
            }
            drop(package_fd);
            if !unlink_at(&launch_fd, package, libc::AT_REMOVEDIR) {
                return;
            }
        }
        // Missing is fine (failed before the copy); anything else of that name stays.
        Err(_) if entry_exists_at(&launch_fd, package) => return,
        Err(_) => {}
    }
    if own_regular_at(&launch_fd, LAUNCH_MARKER) {
        unlink_at(&launch_fd, LAUNCH_MARKER, 0);
    }
    drop(launch_fd);
    unlink_at(&root_fd, launch, libc::AT_REMOVEDIR);
}

#[cfg(unix)]
fn lstat_at(dir: &File, name: &str) -> Option<libc::stat> {
    use std::os::unix::io::AsRawFd;
    let cname = std::ffi::CString::new(name.as_bytes()).ok()?;
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: valid fd, NUL-terminated name, `st` is written on success.
    let rc = unsafe {
        libc::fstatat(dir.as_raw_fd(), cname.as_ptr(), st.as_mut_ptr(), libc::AT_SYMLINK_NOFOLLOW)
    };
    // SAFETY: fstatat succeeded, so `st` is initialized.
    (rc == 0).then(|| unsafe { st.assume_init() })
}

#[cfg(unix)]
fn entry_exists_at(dir: &File, name: &str) -> bool {
    lstat_at(dir, name).is_some()
}

#[cfg(unix)]
fn own_regular_at(dir: &File, name: &str) -> bool {
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    lstat_at(dir, name)
        .map(|st| (st.st_mode & libc::S_IFMT) == libc::S_IFREG && st.st_uid == uid)
        .unwrap_or(false)
}

/// `unlinkat`; with `AT_REMOVEDIR` it removes only an empty directory.
#[cfg(unix)]
fn unlink_at(dir: &File, name: &str, flags: libc::c_int) -> bool {
    use std::os::unix::io::AsRawFd;
    let Ok(cname) = std::ffi::CString::new(name.as_bytes()) else { return false };
    // SAFETY: valid fd and NUL-terminated name.
    unsafe { libc::unlinkat(dir.as_raw_fd(), cname.as_ptr(), flags) == 0 }
}

/// Reads the `com.apple.quarantine` mark from an open file. `None` only when the file
/// has no mark; any other error, or a mark too large to judge, fails closed.
#[cfg(target_os = "macos")]
fn read_quarantine(file: &File) -> std::result::Result<Option<Vec<u8>>, StageError> {
    use std::os::unix::io::AsRawFd;
    let name = std::ffi::CString::new(QUARANTINE_XATTR).map_err(|_| unsupported("attribute name"))?;
    let mut buf = vec![0u8; MAX_QUARANTINE_BYTES];
    // SAFETY: valid fd, NUL-terminated name, buffer of the given length.
    let n = unsafe {
        libc::fgetxattr(file.as_raw_fd(), name.as_ptr(), buf.as_mut_ptr().cast(), buf.len(), 0, 0)
    };
    if n < 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ENOATTR) {
            return Ok(None);
        }
        return Err(unsupported(format!("download protection mark could not be read: {err}")));
    }
    buf.truncate(n as usize);
    Ok(Some(buf))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn read_quarantine(_file: &File) -> std::result::Result<Option<Vec<u8>>, StageError> {
    Ok(None)
}

#[cfg(target_os = "macos")]
fn write_quarantine(file: &File, mark: &[u8]) -> std::result::Result<(), StageError> {
    use std::os::unix::io::AsRawFd;
    if mark.is_empty() {
        return Err(unsupported("download protection mark is empty"));
    }
    let name = std::ffi::CString::new(QUARANTINE_XATTR).map_err(|_| unsupported("attribute name"))?;
    // SAFETY: valid fd, NUL-terminated name, `mark` of the given length.
    let rc = unsafe {
        libc::fsetxattr(file.as_raw_fd(), name.as_ptr(), mark.as_ptr().cast(), mark.len(), 0, 0)
    };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        return Err(unsupported(format!("download protection mark could not be kept: {err}")));
    }
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn write_quarantine(_file: &File, _mark: &[u8]) -> std::result::Result<(), StageError> {
    Err(unsupported("download protection marks need macOS"))
}

/// A marked source needs the identical, non-empty mark on the copy. An unmarked source
/// leaves the copy as the system made it (a mark the system adds only adds protection).
fn quarantine_kept(source: Option<&[u8]>, copy: Option<&[u8]>) -> std::result::Result<(), StageError> {
    match (source, copy) {
        (None, _) => Ok(()),
        (Some(s), Some(c)) if !s.is_empty() && s == c => Ok(()),
        (Some(_), _) => Err(unsupported("download protection mark was not kept on the engine copy")),
    }
}

#[cfg(unix)]
fn process_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // SAFETY: signal 0 only checks for existence and permission.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Creates (if needed) and opens `<parent>/<name>` as a private `0700` directory owned
/// by this user, refusing a symlink or a directory owned by anyone else.
#[cfg(unix)]
fn ensure_private_dir(parent: &Path, name: &str) -> Result<(PathBuf, File)> {
    use crate::manifest::{open_dir_no_follow, open_subdir_at};
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::io::AsRawFd;

    let parent_fd = open_dir_no_follow(parent)?;
    match mkdir_private_at(&parent_fd, name) {
        Ok(()) => {}
        Err(err)
            if err
                .downcast_ref::<std::io::Error>()
                .map(|e| e.kind() == std::io::ErrorKind::AlreadyExists)
                .unwrap_or(false) => {}
        Err(err) => return Err(err),
    }
    let dir = open_subdir_at(&parent_fd, name)
        .map_err(|_| anyhow!("engine run directory must be a real directory"))?;
    let meta = dir.metadata()?;
    // SAFETY: geteuid has no preconditions.
    if meta.uid() != unsafe { libc::geteuid() } {
        bail!("engine run directory is owned by another user");
    }
    if meta.mode() & 0o077 != 0 {
        // SAFETY: valid open directory descriptor owned by this user.
        if unsafe { libc::fchmod(dir.as_raw_fd(), 0o700 as libc::mode_t) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    Ok((parent.join(name), dir))
}

/// Creates a unique `<pid>-<seq>` launch directory with exclusive `mkdirat`.
#[cfg(unix)]
fn create_launch_dir(run_root: &Path, run_root_fd: &File) -> Result<(String, PathBuf, File)> {
    use crate::manifest::open_subdir_at;
    let pid = std::process::id();
    for _ in 0..64 {
        let name = format!("{pid}-{}", LAUNCH_SEQ.fetch_add(1, Ordering::SeqCst));
        match mkdir_private_at(run_root_fd, &name) {
            Ok(()) => {
                let fd = open_subdir_at(run_root_fd, &name)?;
                let path = run_root.join(&name);
                return Ok((name, path, fd));
            }
            Err(err)
                if err
                    .downcast_ref::<std::io::Error>()
                    .map(|e| e.kind() == std::io::ErrorKind::AlreadyExists)
                    .unwrap_or(false) =>
            {
                continue
            }
            Err(err) => return Err(err),
        }
    }
    bail!("could not create a private engine run directory")
}

#[cfg(unix)]
fn mkdir_private_at(dir: &File, name: &str) -> Result<()> {
    use std::os::unix::io::AsRawFd;
    let cname = std::ffi::CString::new(name.as_bytes()).map_err(|_| anyhow!("name contains NUL"))?;
    // SAFETY: valid directory fd and NUL-terminated name.
    if unsafe { libc::mkdirat(dir.as_raw_fd(), cname.as_ptr(), 0o700 as libc::mode_t) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

/// Refuses packages holding symlinks, special files, or executable files other than
/// the declared executable. Metadata only; no file contents are read.
#[cfg(unix)]
fn check_package_tree(package_dir: &Path, executable_rel: &str) -> std::result::Result<(), StageError> {
    use std::os::unix::fs::PermissionsExt;

    let mut stack: Vec<(PathBuf, String, usize)> = vec![(package_dir.to_path_buf(), String::new(), 0)];
    let mut seen = 0usize;
    while let Some((dir, rel_prefix, depth)) = stack.pop() {
        if depth > MAX_PACKAGE_DEPTH {
            return Err(unsupported("package folders are nested too deeply"));
        }
        let entries = fs::read_dir(&dir)?;
        for entry in entries {
            let entry = entry?;
            seen += 1;
            if seen > MAX_PACKAGE_ENTRIES {
                return Err(unsupported("package holds too many files"));
            }
            let name = entry.file_name();
            let name = name
                .to_str()
                .ok_or_else(|| unsupported("package file name is not UTF-8"))?;
            let rel = if rel_prefix.is_empty() {
                name.to_string()
            } else {
                format!("{rel_prefix}/{name}")
            };
            // `DirEntry::metadata` does not follow symlinks.
            let meta = entry.metadata()?;
            let ft = meta.file_type();
            if ft.is_symlink() {
                return Err(unsupported(format!("symlinks are not allowed ({rel})")));
            }
            if ft.is_dir() {
                stack.push((entry.path(), rel, depth + 1));
            } else if ft.is_file() {
                if meta.permissions().mode() & 0o111 != 0 && rel != executable_rel {
                    return Err(unsupported(format!(
                        "only the declared executable may be executable ({rel})"
                    )));
                }
            } else {
                return Err(unsupported(format!("special files are not allowed ({rel})")));
            }
        }
    }
    Ok(())
}

/// Accepts a `#!` script with a system interpreter or a Mach-O executable that loads
/// libraries only from outside the data root; everything else fails closed.
#[cfg(unix)]
pub(crate) fn check_launch_format(
    file: &File,
    len: u64,
    forbidden: &[PathBuf],
) -> std::result::Result<(), StageError> {
    let mut head = [0u8; MAX_SHEBANG_BYTES];
    let n = read_at_most(file, 0, &mut head)?;
    let head = &head[..n];
    if head.starts_with(b"#!") {
        return check_shebang(head, forbidden);
    }
    if head.len() >= 4 {
        let le = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
        let be = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
        if le == MH_MAGIC_64 {
            return check_macho_slice(file, 0, len, forbidden);
        }
        if be == FAT_MAGIC || be == FAT_MAGIC_64 {
            return check_fat(file, len, be == FAT_MAGIC_64, forbidden);
        }
    }
    Err(unsupported(
        "executable must be a #! script with a system interpreter or a 64-bit Mach-O binary",
    ))
}

#[cfg(unix)]
fn read_at_most(file: &File, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
    use std::os::unix::fs::FileExt;
    let mut filled = 0;
    while filled < buf.len() {
        let n = file.read_at(&mut buf[filled..], offset + filled as u64)?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    Ok(filled)
}

#[cfg(unix)]
fn read_exact_at(file: &File, offset: u64, buf: &mut [u8]) -> std::result::Result<(), StageError> {
    if read_at_most(file, offset, buf)? != buf.len() {
        return Err(unsupported("truncated Mach-O executable"));
    }
    Ok(())
}

fn check_shebang(head: &[u8], forbidden: &[PathBuf]) -> std::result::Result<(), StageError> {
    let end = head
        .iter()
        .position(|&b| b == b'\n')
        .ok_or_else(|| unsupported("script interpreter line is too long"))?;
    let line = std::str::from_utf8(&head[2..end])
        .map_err(|_| unsupported("script interpreter line is not UTF-8"))?;
    let mut tokens = line
        .split(|c: char| c == ' ' || c == '\t')
        .filter(|t| !t.is_empty());
    let interp = tokens
        .next()
        .ok_or_else(|| unsupported("script names no interpreter"))?;
    check_code_path(interp, forbidden)?;
    let is_env = Path::new(interp).file_name().and_then(|n| n.to_str()) == Some("env");
    // `env` reads its own options and `NAME=value` assignments only before the command
    // name; everything after it belongs to the command (`env -S python3 -u`).
    let mut env_command_seen = !is_env;
    for tok in tokens {
        if !env_command_seen {
            if tok.starts_with('-') && tok != "-S" {
                return Err(unsupported("only `env -S` is supported in a script interpreter line"));
            }
            if tok.contains('=') {
                return Err(unsupported("a script interpreter line may not set environment variables"));
            }
            if tok != "-S" {
                env_command_seen = true;
            }
        }
        if tok.contains('/') {
            check_code_path(tok, forbidden)?;
        }
    }
    if !env_command_seen {
        return Err(unsupported("`env` names no command in the script interpreter line"));
    }
    Ok(())
}

/// A path that names code must be absolute, free of `..`, and resolve outside the data root.
fn check_code_path(raw: &str, forbidden: &[PathBuf]) -> std::result::Result<(), StageError> {
    if !raw.starts_with('/') {
        return Err(unsupported(format!("code path must be absolute ({raw})")));
    }
    let path = Path::new(raw);
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(unsupported(format!("code path may not contain `..` ({raw})")));
    }
    let resolved = resolve_existing_prefix(path);
    for root in forbidden {
        if path.starts_with(root) || resolved.starts_with(root) {
            return Err(unsupported("code may not be loaded from the engines data folder"));
        }
    }
    Ok(())
}

/// Canonicalizes the longest existing ancestor of `path` and appends the rest, so a
/// not-yet-existing path behind a symlinked parent is still compared by its real location.
fn resolve_existing_prefix(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut cur = path;
    loop {
        if let Ok(canon) = fs::canonicalize(cur) {
            let mut out = canon;
            for part in rest.iter().rev() {
                out.push(part);
            }
            return out;
        }
        match (cur.parent(), cur.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                cur = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

const MH_MAGIC_64: u32 = 0xfeed_facf;
const FAT_MAGIC: u32 = 0xcafe_babe;
const FAT_MAGIC_64: u32 = 0xcafe_babf;
const MH_EXECUTE: u32 = 0x2;
const LC_REQ_DYLD: u32 = 0x8000_0000;
const LC_LOAD_DYLIB: u32 = 0xc;
const LC_LOAD_DYLINKER: u32 = 0xe;
const LC_LOAD_WEAK_DYLIB: u32 = 0x18 | LC_REQ_DYLD;
const LC_RPATH: u32 = 0x1c | LC_REQ_DYLD;
const LC_REEXPORT_DYLIB: u32 = 0x1f | LC_REQ_DYLD;
const LC_LAZY_LOAD_DYLIB: u32 = 0x20;
const LC_LOAD_UPWARD_DYLIB: u32 = 0x23 | LC_REQ_DYLD;
const LC_DYLD_ENVIRONMENT: u32 = 0x27;

#[cfg(unix)]
fn check_fat(
    file: &File,
    len: u64,
    is_64: bool,
    forbidden: &[PathBuf],
) -> std::result::Result<(), StageError> {
    let mut hdr = [0u8; 8];
    read_exact_at(file, 0, &mut hdr)?;
    let count = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
    if count == 0 || count > MAX_MACHO_SLICES {
        return Err(unsupported("universal binary has an unexpected slice count"));
    }
    let entry_len: u64 = if is_64 { 32 } else { 20 };
    for i in 0..u64::from(count) {
        let mut entry = [0u8; 32];
        let entry = &mut entry[..entry_len as usize];
        read_exact_at(file, 8 + i * entry_len, entry)?;
        let (offset, size) = if is_64 {
            (
                u64::from_be_bytes(entry[8..16].try_into().unwrap_or_default()),
                u64::from_be_bytes(entry[16..24].try_into().unwrap_or_default()),
            )
        } else {
            (
                u64::from(u32::from_be_bytes(entry[8..12].try_into().unwrap_or_default())),
                u64::from(u32::from_be_bytes(entry[12..16].try_into().unwrap_or_default())),
            )
        };
        if offset.checked_add(size).map(|end| end > len).unwrap_or(true) {
            return Err(unsupported("universal binary slice lies outside the file"));
        }
        check_macho_slice(file, offset, size, forbidden)?;
    }
    Ok(())
}

#[cfg(unix)]
fn check_macho_slice(
    file: &File,
    offset: u64,
    size: u64,
    forbidden: &[PathBuf],
) -> std::result::Result<(), StageError> {
    let mut hdr = [0u8; 32];
    if size < 32 {
        return Err(unsupported("truncated Mach-O executable"));
    }
    read_exact_at(file, offset, &mut hdr)?;
    let word = |at: usize| u32::from_le_bytes([hdr[at], hdr[at + 1], hdr[at + 2], hdr[at + 3]]);
    if word(0) != MH_MAGIC_64 {
        return Err(unsupported("only 64-bit little-endian Mach-O slices are supported"));
    }
    if word(12) != MH_EXECUTE {
        return Err(unsupported("Mach-O file is not an executable"));
    }
    let ncmds = word(16);
    let sizeofcmds = word(20);
    if sizeofcmds > MAX_MACHO_COMMAND_BYTES || 32 + u64::from(sizeofcmds) > size {
        return Err(unsupported("Mach-O load commands are malformed"));
    }
    let mut cmds = vec![0u8; sizeofcmds as usize];
    read_exact_at(file, offset + 32, &mut cmds)?;

    let mut pos = 0usize;
    let mut rpaths: Vec<String> = Vec::new();
    let mut uses_rpath = false;
    for _ in 0..ncmds {
        if pos + 8 > cmds.len() {
            return Err(unsupported("Mach-O load commands are malformed"));
        }
        let cmd = u32::from_le_bytes(cmds[pos..pos + 4].try_into().unwrap_or_default());
        let cmdsize =
            u32::from_le_bytes(cmds[pos + 4..pos + 8].try_into().unwrap_or_default()) as usize;
        if cmdsize < 8 || pos + cmdsize > cmds.len() {
            return Err(unsupported("Mach-O load commands are malformed"));
        }
        let body = &cmds[pos..pos + cmdsize];
        match cmd {
            LC_LOAD_DYLIB | LC_LOAD_WEAK_DYLIB | LC_REEXPORT_DYLIB | LC_LAZY_LOAD_DYLIB
            | LC_LOAD_UPWARD_DYLIB => {
                let name = load_command_str(body)?;
                if let Some(rest) = name.strip_prefix("@rpath/") {
                    if rest.is_empty() {
                        return Err(unsupported("Mach-O library name is empty"));
                    }
                    uses_rpath = true;
                } else if name.starts_with('@') {
                    return Err(unsupported(format!(
                        "libraries next to the executable are not supported ({name})"
                    )));
                } else {
                    check_code_path(&name, forbidden)?;
                }
            }
            LC_RPATH => {
                let path = load_command_str(body)?;
                if path.starts_with('@') {
                    return Err(unsupported(format!(
                        "relative library search paths are not supported ({path})"
                    )));
                }
                check_code_path(&path, forbidden)?;
                rpaths.push(path);
            }
            LC_LOAD_DYLINKER => {
                if load_command_str(body)? != "/usr/lib/dyld" {
                    return Err(unsupported("Mach-O names a non-system dynamic linker"));
                }
            }
            LC_DYLD_ENVIRONMENT => {
                return Err(unsupported("Mach-O sets dynamic linker environment"));
            }
            _ => {}
        }
        pos += cmdsize;
    }
    if uses_rpath && rpaths.is_empty() {
        return Err(unsupported("Mach-O uses @rpath libraries without a search path"));
    }
    Ok(())
}

/// Reads the `lc_str` at offset 8 of a load command: a NUL-terminated string inside the command.
fn load_command_str(body: &[u8]) -> std::result::Result<String, StageError> {
    if body.len() < 12 {
        return Err(unsupported("Mach-O load command is truncated"));
    }
    let off = u32::from_le_bytes(body[8..12].try_into().unwrap_or_default()) as usize;
    if off < 12 || off >= body.len() {
        return Err(unsupported("Mach-O load command string is out of range"));
    }
    let raw = &body[off..];
    let end = raw
        .iter()
        .position(|&b| b == 0)
        .ok_or_else(|| unsupported("Mach-O load command string is unterminated"))?;
    String::from_utf8(raw[..end].to_vec())
        .map_err(|_| unsupported("Mach-O load command string is not UTF-8"))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::manifest::scan_catalog_with_limits;
    use serde_json::json;
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
    use tempfile::TempDir;

    fn write_pkg(root: &Path, dir: &str, exec: &[u8]) -> PathBuf {
        let pkg = root.join("engines").join(dir);
        fs::create_dir_all(pkg.join("bin")).unwrap();
        fs::write(pkg.join("bin/engine"), exec).unwrap();
        fs::set_permissions(pkg.join("bin/engine"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(pkg.join("data.txt"), b"package data").unwrap();
        fs::write(
            pkg.join("manifest.json"),
            serde_json::to_vec(&json!({
                "schema": 1, "id": dir, "title": dir, "capability": "decider",
                "protocol": 1, "executable": "bin/engine", "assets": ["data.txt"], "defaults": {}
            }))
            .unwrap(),
        )
        .unwrap();
        pkg
    }

    fn engine(root: &Path, id: &str) -> Engine {
        scan_catalog_with_limits(&root.join("engines"), ScanLimits::default())
            .get(id)
            .cloned()
            .unwrap_or_else(|| panic!("package {id} should scan"))
    }

    fn stage(root: &Path, id: &str) -> std::result::Result<StagedExecutable, StageError> {
        stage_executable(root, &root.join("engines"), &engine(root, id), ScanLimits::default())
    }

    fn reason(res: std::result::Result<StagedExecutable, StageError>) -> String {
        match res {
            Ok(_) => panic!("staging should fail closed"),
            Err(err) => err.to_string(),
        }
    }

    #[test]
    fn copy_is_private_exact_and_removed_with_the_session() {
        let tmp = TempDir::new().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let body = b"#!/bin/sh\necho verified\n";
        let pkg = write_pkg(&root, "pkg.a", body);
        let staged = stage(&root, "pkg.a").unwrap();

        assert_eq!(fs::read(staged.program()).unwrap(), body);
        assert!(staged.program().starts_with(root.join(RUN_DIR)));
        assert!(staged.program().to_string_lossy().contains("/pkg.a/"));
        assert_eq!(fs::metadata(staged.program()).unwrap().mode() & 0o777, 0o500);
        let launch_dir = staged.program().parent().unwrap().parent().unwrap().to_path_buf();
        assert_eq!(fs::metadata(&launch_dir).unwrap().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(root.join(RUN_DIR)).unwrap().mode() & 0o777, 0o700);
        // Working directory handle is the package itself; no asset was copied.
        assert!(!launch_dir.join("pkg.a/data.txt").exists());
        assert_eq!(fs::canonicalize(staged.package_dir()).unwrap(), fs::canonicalize(&pkg).unwrap());

        drop(staged);
        assert!(!launch_dir.exists(), "launch copy must be removed on drop");
    }

    #[test]
    fn executable_swapped_after_validation_is_never_staged() {
        let tmp = TempDir::new().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let pkg = write_pkg(&root, "pkg.swap", b"#!/bin/sh\n# verified\n");
        let validated = engine(&root, "pkg.swap");
        fs::write(pkg.join("bin/engine"), b"#!/bin/sh\n# swapped\n").unwrap();

        let err = stage_executable(&root, &root.join("engines"), &validated, ScanLimits::default())
            .unwrap_err();
        assert!(matches!(err, StageError::Changed), "{err}");
        let leftovers: Vec<_> = fs::read_dir(root.join(RUN_DIR)).unwrap().collect();
        assert!(leftovers.is_empty(), "a refused launch leaves no copy");
    }

    #[test]
    fn unsupported_layouts_and_interpreters_fail_closed() {
        let tmp = TempDir::new().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();

        write_pkg(&root, "rel.interp", b"#!./bin/python\n");
        assert!(reason(stage(&root, "rel.interp")).contains("absolute"));

        let inside = format!("#!{}/engines/in.pkg/bin/tool\n", root.display());
        write_pkg(&root, "in.pkg", inside.as_bytes());
        assert!(reason(stage(&root, "in.pkg")).contains("engines data folder"));

        write_pkg(&root, "env.path", b"#!/usr/bin/env PATH=./bin python3\n");
        assert!(reason(stage(&root, "env.path")).contains("environment"));

        write_pkg(&root, "env.flag", b"#!/usr/bin/env -P ./bin python3\n");
        assert!(reason(stage(&root, "env.flag")).contains("env -S"));

        let helper = write_pkg(&root, "helper", b"#!/bin/sh\nexec ./bin/real\n");
        fs::write(helper.join("bin/real"), b"#!/bin/sh\n").unwrap();
        fs::set_permissions(helper.join("bin/real"), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(reason(stage(&root, "helper")).contains("only the declared executable"));

        let linked = write_pkg(&root, "linked", b"#!/bin/sh\n");
        let linked_engine = engine(&root, "linked");
        symlink("/bin/sh", linked.join("bin/other")).unwrap();
        let err = stage_executable(&root, &root.join("engines"), &linked_engine, ScanLimits::default())
            .unwrap_err()
            .to_string();
        assert!(err.contains("symlinks"), "{err}");

        write_pkg(&root, "elf", b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0");
        assert!(reason(stage(&root, "elf")).contains("Mach-O"));

        // Supported forms stage.
        write_pkg(&root, "env.ok", b"#!/usr/bin/env python3\n");
        assert!(stage(&root, "env.ok").is_ok());
        write_pkg(&root, "env.s", b"#!/usr/bin/env -S python3 -u\n");
        assert!(stage(&root, "env.s").is_ok(), "options after the command belong to it");
        write_pkg(&root, "env.after", b"#!/usr/bin/env -S python3 -X key=value -u\n");
        assert!(stage(&root, "env.after").is_ok());
        write_pkg(&root, "env.late.path", b"#!/usr/bin/env -S python3 ./bin/helper.py\n");
        assert!(reason(stage(&root, "env.late.path")).contains("absolute"), "paths after the command are still checked");
        write_pkg(&root, "env.bare", b"#!/usr/bin/env -S\n");
        assert!(reason(stage(&root, "env.bare")).contains("names no command"));
    }

    /// Builds a minimal 64-bit Mach-O executable header with the given load commands.
    fn macho(commands: &[(u32, &str)]) -> Vec<u8> {
        let mut cmds = Vec::new();
        for (cmd, s) in commands {
            let mut body = Vec::new();
            body.extend_from_slice(&cmd.to_le_bytes());
            let str_len = s.len() + 1;
            let size = (12 + str_len + 7) / 8 * 8;
            body.extend_from_slice(&(size as u32).to_le_bytes());
            body.extend_from_slice(&12u32.to_le_bytes());
            body.extend_from_slice(s.as_bytes());
            body.resize(size, 0);
            cmds.extend_from_slice(&body);
        }
        let mut out = Vec::new();
        out.extend_from_slice(&MH_MAGIC_64.to_le_bytes());
        out.extend_from_slice(&0x0100_000cu32.to_le_bytes()); // arm64
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&MH_EXECUTE.to_le_bytes());
        out.extend_from_slice(&(commands.len() as u32).to_le_bytes());
        out.extend_from_slice(&(cmds.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&cmds);
        out.extend_from_slice(&[0u8; 64]);
        out
    }

    #[test]
    fn mach_o_may_load_only_system_libraries() {
        let tmp = TempDir::new().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let system = macho(&[
            (LC_LOAD_DYLINKER, "/usr/lib/dyld"),
            (LC_LOAD_DYLIB, "/usr/lib/libSystem.B.dylib"),
            (LC_RPATH, "/usr/lib/swift"),
            (LC_LOAD_DYLIB, "@rpath/libswiftCore.dylib"),
        ]);
        write_pkg(&root, "macho.ok", &system);
        assert!(stage(&root, "macho.ok").is_ok());

        write_pkg(&root, "macho.exe", &macho(&[(LC_LOAD_DYLIB, "@executable_path/../lib/x.dylib")]));
        assert!(reason(stage(&root, "macho.exe")).contains("next to the executable"));

        write_pkg(&root, "macho.rp", &macho(&[(LC_RPATH, "@loader_path/../lib"), (LC_LOAD_DYLIB, "@rpath/x.dylib")]));
        assert!(reason(stage(&root, "macho.rp")).contains("relative library search"));

        let inside = format!("{}/engines/macho.in/lib/x.dylib", root.display());
        write_pkg(&root, "macho.in", &macho(&[(LC_LOAD_DYLIB, inside.as_str())]));
        assert!(reason(stage(&root, "macho.in")).contains("engines data folder"));

        write_pkg(&root, "macho.env", &macho(&[(LC_DYLD_ENVIRONMENT, "DYLD_INSERT_LIBRARIES=/tmp/x")]));
        assert!(reason(stage(&root, "macho.env")).contains("environment"));
    }

    /// A launch directory as a crashed process would have left it.
    fn fake_launch(run: &Path, name: &str, marker_launch: &str, package: &str, exe: &str) -> PathBuf {
        let launch = run.join(name);
        fs::create_dir_all(launch.join(package)).unwrap();
        fs::write(launch.join(package).join(exe), b"#!/bin/sh\n").unwrap();
        fs::write(
            launch.join(LAUNCH_MARKER),
            format!("{LAUNCH_MARKER_HEADER}\n{marker_launch}\n{package}\n{exe}\n"),
        )
        .unwrap();
        launch
    }

    /// Only exactly named, marked launches of dead processes are cleaned, and only their
    /// generated files; lookalikes, unrelated files and live launches stay.
    #[test]
    fn sweep_removes_only_generated_files_of_dead_launches() {
        let tmp = TempDir::new().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let run = root.join(RUN_DIR);
        fs::create_dir_all(&run).unwrap();

        // A dead launch exactly as generated: removed completely.
        let dead = fake_launch(&run, "999999999-0", "999999999-0", "pkg.a", "engine");
        // A dead launch holding an unrelated file: the copy goes, everything else stays.
        let shared = fake_launch(&run, "999999999-1", "999999999-1", "pkg.b", "engine");
        fs::write(shared.join("pkg.b/keep.txt"), b"not ours").unwrap();
        // Lookalikes: a dead-pid name without a marker, a file with a launch name, a
        // marker naming another launch, a near-miss name, and a live process (pid 1).
        fs::create_dir_all(run.join("999999998-0")).unwrap();
        fs::write(run.join("999999998-0/notes.txt"), b"unrelated").unwrap();
        fs::write(run.join("999999997-0"), b"a file, not a launch").unwrap();
        let other = fake_launch(&run, "999999996-0", "999999996-9", "pkg.c", "engine");
        let near = fake_launch(&run, "0999999995-0", "0999999995-0", "pkg.d", "engine");
        let suffixed = fake_launch(&run, "999999994-0-x", "999999994-0-x", "pkg.e", "engine");
        let live = fake_launch(&run, "1-0", "1-0", "pkg.f", "engine");
        let mine = fake_launch(
            &run,
            &format!("{}-424242", std::process::id()),
            &format!("{}-424242", std::process::id()),
            "pkg.g",
            "engine",
        );

        sweep_stale_runs(&root);

        assert!(!dead.exists(), "a dead launch's generated files are removed");
        assert!(!shared.join("pkg.b/engine").exists(), "the generated copy is removed");
        assert_eq!(fs::read(shared.join("pkg.b/keep.txt")).unwrap(), b"not ours");
        assert!(shared.join(LAUNCH_MARKER).exists(), "ownership stays recorded while unrelated files remain");
        assert_eq!(fs::read(run.join("999999998-0/notes.txt")).unwrap(), b"unrelated");
        assert_eq!(fs::read(run.join("999999997-0")).unwrap(), b"a file, not a launch");
        for kept in [&other, &near, &suffixed, &live, &mine] {
            assert!(kept.join(LAUNCH_MARKER).exists(), "{} must stay", kept.display());
            assert!(kept.read_dir().unwrap().count() >= 2);
        }
        assert!(live.join("pkg.f/engine").exists(), "a live process's copy is never touched");
        assert!(mine.join("pkg.g/engine").exists(), "this process's copies are never swept");
    }

    /// Ending a session removes only what its launch generated.
    #[test]
    fn drop_keeps_unrelated_files_in_its_launch() {
        let tmp = TempDir::new().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        write_pkg(&root, "pkg.k", b"#!/bin/sh\n");
        let staged = stage(&root, "pkg.k").unwrap();
        let program = staged.program().to_path_buf();
        let launch = program.parent().unwrap().parent().unwrap().to_path_buf();
        fs::write(launch.join("pkg.k/unrelated.log"), b"keep").unwrap();
        drop(staged);
        assert!(!program.exists());
        assert_eq!(fs::read(launch.join("pkg.k/unrelated.log")).unwrap(), b"keep");
        assert!(launch.join(LAUNCH_MARKER).exists());
    }

    #[test]
    fn launch_names_and_markers_must_match_exactly() {
        assert_eq!(parse_launch_name("123-4"), Some(123));
        for bad in ["0123-4", "123-04", "123-", "-4", "123-4-5", "+123-4", "123_4", "abc-1"] {
            assert_eq!(parse_launch_name(bad), None, "{bad}");
        }
        let good = format!("{LAUNCH_MARKER_HEADER}\n7-1\npkg.a\nengine\n");
        assert_eq!(parse_launch_marker(&good, "7-1"), Some(("pkg.a".into(), "engine".into())));
        assert_eq!(parse_launch_marker(&good, "7-2"), None, "a marker for another launch");
        for bad in [
            format!("{LAUNCH_MARKER_HEADER}\n7-1\n..\nengine\n"),
            format!("{LAUNCH_MARKER_HEADER}\n7-1\npkg/a\nengine\n"),
            format!("{LAUNCH_MARKER_HEADER}\n7-1\npkg.a\nengine\nextra\n"),
            format!("{LAUNCH_MARKER_HEADER}\n7-1\n{LAUNCH_MARKER}\nengine\n"),
            format!("other header\n7-1\npkg.a\nengine\n"),
            format!("{LAUNCH_MARKER_HEADER}\n7-1\npkg.a\nengine"),
        ] {
            assert_eq!(parse_launch_marker(&bad, "7-1"), None, "{bad:?}");
        }
    }

    #[test]
    fn a_download_mark_on_the_source_must_reach_the_copy_unchanged() {
        assert!(quarantine_kept(None, None).is_ok());
        assert!(quarantine_kept(None, Some(&b"0083;added-by-system"[..])).is_ok());
        assert!(quarantine_kept(Some(&b"0081;a"[..]), Some(&b"0081;a"[..])).is_ok());
        assert!(quarantine_kept(Some(&b"0081;a"[..]), None).is_err(), "a dropped mark fails closed");
        assert!(quarantine_kept(Some(&b"0081;a"[..]), Some(&b"0081;b"[..])).is_err(), "a changed mark fails closed");
        assert!(quarantine_kept(Some(&b""[..]), Some(&b""[..])).is_err(), "an empty mark is ambiguous");
    }

    /// Synthetic mark on a package file in a temp folder. The file is only copied and
    /// read, never executed, so no Gatekeeper check or UI can trigger.
    #[cfg(target_os = "macos")]
    #[test]
    fn download_mark_is_kept_on_the_private_copy() {
        use std::os::unix::io::AsRawFd;
        let tmp = TempDir::new().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let mark: &[u8] = b"0081;00000000;HeimdallSyntheticTest;";
        let pkg = write_pkg(&root, "pkg.marked", b"#!/bin/sh\n# never run\n");
        {
            let f = fs::OpenOptions::new().write(true).open(pkg.join("bin/engine")).unwrap();
            let name = std::ffi::CString::new(QUARANTINE_XATTR).unwrap();
            // SAFETY: valid fd, NUL-terminated name, `mark` of the given length.
            let rc = unsafe {
                libc::fsetxattr(f.as_raw_fd(), name.as_ptr(), mark.as_ptr().cast(), mark.len(), 0, 0)
            };
            assert_eq!(rc, 0, "{}", std::io::Error::last_os_error());
        }
        let source = File::open(pkg.join("bin/engine")).unwrap();
        assert_eq!(read_quarantine(&source).unwrap().as_deref(), Some(mark));

        let staged = stage(&root, "pkg.marked").unwrap();
        let copy = File::open(staged.program()).unwrap();
        assert_eq!(read_quarantine(&copy).unwrap().as_deref(), Some(mark), "the copy keeps the exact mark");
        assert_eq!(fs::read(staged.program()).unwrap(), b"#!/bin/sh\n# never run\n");
        drop(copy);
        drop(staged);

        write_pkg(&root, "pkg.plain", b"#!/bin/sh\n");
        let plain = stage(&root, "pkg.plain").unwrap();
        let copy = File::open(plain.program()).unwrap();
        assert_eq!(read_quarantine(&copy).unwrap(), None, "no mark is invented");
    }
}
