use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};

#[cfg(unix)]
use std::ffi::CString;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(unix)]
use std::os::unix::io::{AsRawFd, FromRawFd};

use crate::{Capability, PKG_PREFIX, SUPPORTED_PROTOCOL, SUPPORTED_SCHEMA};

pub const MAX_PACKAGES: usize = 256;
pub const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
pub const MAX_DEFAULTS_BYTES: usize = 64 * 1024;
pub const MAX_DEFAULTS_DEPTH: usize = 16;
pub const MAX_ASSETS: usize = 256;
pub const MAX_EXECUTABLE_BYTES: u64 = 512 * 1024 * 1024;
/// Assets up to this size are fully SHA-256 hashed on discovery and before launch.
/// Larger data-only asset shards (such as model weights) use metadata identity
/// (including Unix nanosecond `ctime`) on discovery and O(1) bounded window samples
/// on local pinning and pre-launch checks.
pub const FULL_HASH_ASSET_THRESHOLD: u64 = 16 * 1024 * 1024;
/// Window size (head, middle, tail) read when pinning or pre-launch checking a large asset shard.
pub const LARGE_ASSET_SAMPLE_BYTES: u64 = 64 * 1024;
/// Maximum single data-only asset shard size (64 GiB).
pub const MAX_ASSET_BYTES: u64 = 64 * 1024 * 1024 * 1024;
/// Maximum combined size of declared files in a package (256 GiB).
pub const MAX_TOTAL_PACKAGE_BYTES: u64 = 256 * 1024 * 1024 * 1024;
pub const MAX_ID_BYTES: usize = 64;
pub const MAX_TITLE_CHARS: usize = 80;
pub const MAX_OVERRIDES_BYTES: u64 = 64 * 1024;

const OVERRIDES_FILE: &str = "engines-overrides.json";
const CONTENT_HASH_DOMAIN: &[u8] = b"heimdall-engine-pkg-v1\0";
const LARGE_SAMPLE_DOMAIN: &[u8] = b"heimdall-large-asset-sample-v1\0";

#[derive(Clone, Copy, Debug)]
pub struct ScanLimits {
    pub max_packages: usize,
    pub max_manifest_bytes: u64,
    pub max_defaults_bytes: usize,
    pub max_defaults_depth: usize,
    pub max_assets: usize,
    pub max_executable_bytes: u64,
    pub full_hash_asset_threshold: u64,
    pub large_asset_sample_bytes: u64,
    pub max_asset_bytes: u64,
    pub max_total_package_bytes: u64,
}

impl Default for ScanLimits {
    fn default() -> Self {
        Self {
            max_packages: MAX_PACKAGES,
            max_manifest_bytes: MAX_MANIFEST_BYTES,
            max_defaults_bytes: MAX_DEFAULTS_BYTES,
            max_defaults_depth: MAX_DEFAULTS_DEPTH,
            max_assets: MAX_ASSETS,
            max_executable_bytes: MAX_EXECUTABLE_BYTES,
            full_hash_asset_threshold: FULL_HASH_ASSET_THRESHOLD,
            large_asset_sample_bytes: LARGE_ASSET_SAMPLE_BYTES,
            max_asset_bytes: MAX_ASSET_BYTES,
            max_total_package_bytes: MAX_TOTAL_PACKAGE_BYTES,
        }
    }
}

/// Validated metadata loaded from a package's `manifest.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub schema: u32,
    pub id: String,
    pub title: String,
    pub capability: Capability,
    pub protocol: u32,
    pub executable: Option<String>,
    pub builtin: Option<String>,
    pub assets: Vec<String>,
    pub defaults: Value,
}

/// Resolved execution kind for a validated package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EngineKind {
    External {
        executable: PathBuf,
        executable_rel: String,
    },
    Builtin {
        provider: String,
    },
}

/// How a declared data-only asset is verified during discovery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AssetVerification {
    /// Small file (`<= full_hash_asset_threshold`): fully hashed with SHA-256.
    FullHash { sha256: String },
    /// Large shard (`> full_hash_asset_threshold`): metadata-only identity check on discovery
    /// (zero weight bytes read; includes Unix nanosecond `ctime` to catch writes even when
    /// `mtime` is restored), paired with O(1) bounded window sampling on local pinning/launch.
    /// This is a non-cryptographic change-detection pin for unsampled interior bytes.
    MetadataOnly {
        dev: u64,
        ino: u64,
        mtime_sec: i64,
        mtime_nsec: i64,
        ctime_sec: i64,
        ctime_nsec: i64,
    },
}

/// Validated data-only asset resolved in place inside a package directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetEntry {
    pub rel_path: String,
    pub path: PathBuf,
    pub len: u64,
    pub verification: AssetVerification,
}

/// Validated engine package discovered in `<data_root>/engines/<dir>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Engine {
    pub manifest: Manifest,
    pub package_dir: PathBuf,
    pub dir_name: String,
    pub kind: EngineKind,
    pub asset_paths: Vec<PathBuf>,
    pub assets: Vec<AssetEntry>,
    pub content_hash: String,
    /// Lowercase hex SHA-256 of the executable bytes covered by `content_hash`
    /// (external packages only). Launches run a private copy whose bytes match it.
    pub executable_sha256: Option<String>,
}

impl Engine {
    /// Option ID used on settings surfaces (`pkg:<manifest id>`).
    pub fn option_id(&self) -> String {
        format!("{PKG_PREFIX}{}", self.manifest.id)
    }

    pub fn is_external(&self) -> bool {
        matches!(self.kind, EngineKind::External { .. })
    }

    pub fn is_builtin(&self) -> bool {
        matches!(self.kind, EngineKind::Builtin { .. })
    }

    pub fn builtin_provider(&self) -> Option<&str> {
        match &self.kind {
            EngineKind::Builtin { provider } => Some(provider.as_str()),
            EngineKind::External { .. } => None,
        }
    }

    pub fn executable_path(&self) -> Option<&Path> {
        match &self.kind {
            EngineKind::External { executable, .. } => Some(executable.as_path()),
            EngineKind::Builtin { .. } => None,
        }
    }

    pub fn large_shard_rel_paths(&self) -> BTreeSet<String> {
        self.assets
            .iter()
            .filter(|a| matches!(a.verification, AssetVerification::MetadataOnly { .. }))
            .map(|a| a.rel_path.clone())
            .collect()
    }
}

/// Record of an entry in `<data_root>/engines/` rejected during scanning.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RejectedPackage {
    pub dir_name: String,
    pub id: Option<String>,
    pub reason: String,
}

/// Snapshot of discovered and validated engine packages.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Catalog {
    pub engines: Vec<Engine>,
    pub rejected: Vec<RejectedPackage>,
}

impl Catalog {
    pub fn get(&self, id: &str) -> Option<&Engine> {
        self.engines.iter().find(|e| e.manifest.id == id)
    }

    pub fn for_capability(&self, cap: Capability) -> impl Iterator<Item = &Engine> {
        self.engines
            .iter()
            .filter(move |e| e.manifest.capability == cap)
    }
}

#[derive(Debug, Deserialize)]
struct RawManifest {
    schema: u32,
    id: String,
    title: String,
    capability: Capability,
    #[serde(default)]
    protocol: Option<u32>,
    #[serde(default)]
    executable: Option<String>,
    #[serde(default)]
    builtin: Option<String>,
    #[serde(default)]
    assets: Vec<String>,
    #[serde(default = "default_empty_object")]
    defaults: Value,
}

fn default_empty_object() -> Value {
    Value::Object(Map::new())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileIdentity {
    dev: u64,
    ino: u64,
    mtime_sec: i64,
    mtime_nsec: i64,
    ctime_sec: i64,
    ctime_nsec: i64,
}

fn extract_file_identity(meta: &fs::Metadata) -> FileIdentity {
    #[cfg(unix)]
    {
        FileIdentity {
            dev: meta.dev(),
            ino: meta.ino(),
            mtime_sec: meta.mtime(),
            mtime_nsec: meta.mtime_nsec(),
            ctime_sec: meta.ctime(),
            ctime_nsec: meta.ctime_nsec(),
        }
    }
    #[cfg(not(unix))]
    {
        let (sec, nsec) = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| (d.as_secs() as i64, d.subsec_nanos() as i64))
            .unwrap_or((0, 0));
        FileIdentity {
            dev: 0,
            ino: 0,
            mtime_sec: sec,
            mtime_nsec: nsec,
            ctime_sec: 0,
            ctime_nsec: 0,
        }
    }
}

pub fn is_valid_manifest_id(id: &str) -> bool {
    if id.is_empty() || id.len() > MAX_ID_BYTES || id == "." || id == ".." {
        return false;
    }
    id.bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'_'))
}

pub fn is_valid_builtin_id(id: &str) -> bool {
    if id.is_empty() || id.len() > MAX_ID_BYTES || id == "." || id == ".." {
        return false;
    }
    id.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn validate_title(title: &str) -> Result<String> {
    if title.chars().any(|c| c.is_control()) {
        bail!("title contains control characters");
    }
    let trimmed = title.trim();
    if trimmed.is_empty() {
        bail!("title is empty");
    }
    if trimmed.chars().count() > MAX_TITLE_CHARS {
        bail!("title exceeds maximum length");
    }
    Ok(trimmed.to_string())
}

fn json_depth(val: &Value) -> usize {
    match val {
        Value::Array(items) => 1 + items.iter().map(json_depth).max().unwrap_or(0),
        Value::Object(map) => 1 + map.values().map(json_depth).max().unwrap_or(0),
        _ => 1,
    }
}

pub(crate) fn validate_defaults(val: &Value, max_bytes: usize, max_depth: usize) -> Result<()> {
    if !val.is_object() {
        bail!("defaults must be a JSON object");
    }
    if json_depth(val) > max_depth {
        bail!("defaults exceeds maximum nesting depth");
    }
    let serialized = serde_json::to_vec(val)?;
    if serialized.len() > max_bytes {
        bail!("defaults exceeds maximum byte size");
    }
    Ok(())
}

pub(crate) fn validate_relative_path(rel: &str) -> Result<Vec<String>> {
    if rel.is_empty() {
        bail!("path is empty");
    }
    if rel.contains('\0')
        || rel.contains('\\')
        || rel.starts_with('/')
        || rel.ends_with('/')
        || rel.contains("//")
        || rel.chars().any(|c| c.is_control())
    {
        bail!("invalid relative path");
    }
    let mut parts = Vec::new();
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg
                    .to_str()
                    .ok_or_else(|| anyhow!("non-UTF-8 path segment"))?;
                if s.is_empty() || s == "." || s == ".." {
                    bail!("invalid path segment");
                }
                parts.push(s.to_string());
            }
            Component::Prefix(_)
            | Component::RootDir
            | Component::CurDir
            | Component::ParentDir => {
                bail!("path traversal or absolute path is not allowed");
            }
        }
    }
    if parts.is_empty() {
        bail!("path has no components");
    }
    Ok(parts)
}

#[cfg(unix)]
pub(crate) fn open_dir_no_follow(path: &Path) -> Result<File> {
    let cpath = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| anyhow!("path contains NUL byte"))?;
    let fd = unsafe {
        libc::open(
            cpath.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

#[cfg(unix)]
pub(crate) fn open_subdir_at(dir: &File, name: &str) -> Result<File> {
    let cname = CString::new(name.as_bytes()).map_err(|_| anyhow!("segment contains NUL byte"))?;
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            cname.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

#[cfg(unix)]
fn open_regular_at(dir: &File, name: &str) -> Result<(File, fs::Metadata)> {
    let cname = CString::new(name.as_bytes()).map_err(|_| anyhow!("segment contains NUL byte"))?;
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            cname.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let file = unsafe { File::from_raw_fd(fd) };
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        bail!("path is not a regular file");
    }
    Ok((file, meta))
}

/// Opens a regular file inside `base_dir` by walking every path component without
/// following symlinks at any parent directory or leaf component.
#[cfg(unix)]
pub(crate) fn open_regular_under_dir_fd(
    base_dir_fd: &File,
    segments: &[String],
) -> Result<(File, fs::Metadata)> {
    let Some((leaf, parents)) = segments.split_last() else {
        bail!("path has no components");
    };
    let mut owned_dir: Option<File> = None;
    for seg in parents {
        let parent_ref = owned_dir.as_ref().unwrap_or(base_dir_fd);
        let next = open_subdir_at(parent_ref, seg)
            .map_err(|_| anyhow!("symlinks or non-directories are not allowed in package path"))?;
        owned_dir = Some(next);
    }
    let parent_ref = owned_dir.as_ref().unwrap_or(base_dir_fd);
    open_regular_at(parent_ref, leaf)
}

#[cfg(not(unix))]
fn open_regular_under_path(base_dir: &Path, segments: &[String]) -> Result<(File, fs::Metadata)> {
    let mut cur = base_dir.to_path_buf();
    for (idx, seg) in segments.iter().enumerate() {
        cur.push(seg);
        let meta = fs::symlink_metadata(&cur)?;
        if meta.file_type().is_symlink() {
            bail!("symlinks are not allowed inside package");
        }
        if idx + 1 < segments.len() {
            if !meta.file_type().is_dir() {
                bail!("intermediate package path is not a directory");
            }
        } else if !meta.file_type().is_file() {
            bail!("package path is not a regular file");
        }
    }
    let file = File::open(&cur)?;
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        bail!("opened path is not a regular file");
    }
    Ok((file, meta))
}

/// Opens a regular file directly inside `dir` (single filename segment, no symlinks
/// at `dir` or the target file).
pub(crate) fn open_regular_in_dir(dir: &Path, file_name: &str) -> Result<(File, fs::Metadata)> {
    let segments = validate_relative_path(file_name)?;
    if segments.len() != 1 {
        bail!("expected a single filename segment");
    }
    #[cfg(unix)]
    {
        let dir_fd = open_dir_no_follow(dir)?;
        open_regular_at(&dir_fd, &segments[0])
    }
    #[cfg(not(unix))]
    {
        let dir_meta = fs::symlink_metadata(dir)?;
        if dir_meta.file_type().is_symlink() || !dir_meta.file_type().is_dir() {
            bail!("parent directory must be a real directory");
        }
        open_regular_under_path(dir, &segments)
    }
}

pub(crate) fn read_bounded_regular_in_dir(
    dir: &Path,
    file_name: &str,
    max_bytes: u64,
) -> Result<Vec<u8>> {
    let (file, fmeta) = open_regular_in_dir(dir, file_name)?;
    read_bounded_from_file(file, &fmeta, max_bytes)
}

fn read_bounded_from_file(file: File, fmeta: &fs::Metadata, max_bytes: u64) -> Result<Vec<u8>> {
    if fmeta.len() > max_bytes {
        bail!("file exceeds maximum allowed size");
    }
    let mut buf = Vec::with_capacity(fmeta.len().min(64 * 1024) as usize);
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)?;
    if (buf.len() as u64) > max_bytes {
        bail!("file exceeds maximum allowed size");
    }
    Ok(buf)
}

fn hash_bounded_from_file(file: File, fmeta: &fs::Metadata, max_bytes: u64) -> Result<([u8; 32], u64)> {
    if fmeta.len() > max_bytes {
        bail!("file exceeds maximum allowed size");
    }
    let mut reader = file.take(max_bytes.saturating_add(1));
    let mut hasher = Sha256::new();
    let mut total: u64 = 0;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > max_bytes {
            bail!("file exceeds maximum allowed size");
        }
        hasher.update(&buf[..n]);
    }
    let digest: [u8; 32] = hasher.finalize().into();
    Ok((digest, total))
}

/// Inspects a data-only asset file without copying. Files at or below
/// `limits.full_hash_asset_threshold` are fully SHA-256 hashed; larger shards
/// are pinned by regular-file metadata only (including Unix nanosecond `ctime`)
/// so discovery never reads gigabytes of weights.
fn inspect_asset_from_file(
    file: File,
    fmeta: &fs::Metadata,
    limits: ScanLimits,
) -> Result<(u64, AssetVerification)> {
    let len = fmeta.len();
    if len > limits.max_asset_bytes {
        bail!("asset exceeds maximum allowed size");
    }

    if len > limits.full_hash_asset_threshold {
        let id = extract_file_identity(fmeta);
        drop(file);
        return Ok((
            len,
            AssetVerification::MetadataOnly {
                dev: id.dev,
                ino: id.ino,
                mtime_sec: id.mtime_sec,
                mtime_nsec: id.mtime_nsec,
                ctime_sec: id.ctime_sec,
                ctime_nsec: id.ctime_nsec,
            },
        ));
    }

    let mut reader = file.take(limits.full_hash_asset_threshold.saturating_add(1));
    let mut hasher = Sha256::new();
    let mut total: u64 = 0;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > limits.full_hash_asset_threshold {
            bail!("asset grew past full-hash threshold during scan");
        }
        hasher.update(&buf[..n]);
    }
    let digest: [u8; 32] = hasher.finalize().into();
    Ok((
        total,
        AssetVerification::FullHash {
            sha256: encode_hex_lower(&digest),
        },
    ))
}

/// Computes an O(1) bounded content sample (head, middle, tail windows) for every
/// large asset shard in `engine`, walking from `engines_dir` -> package dir -> asset
/// without following any parent or leaf symlinks. Called only on local approval
/// pinning and before launching an external process — never on discovery or per-request.
pub(crate) fn compute_large_asset_samples(
    engines_dir: &Path,
    engine: &Engine,
    limits: ScanLimits,
) -> Result<BTreeMap<String, String>> {
    let mut samples = BTreeMap::new();
    let sample_window = limits.large_asset_sample_bytes.clamp(1, 1024 * 1024);

    if !engine
        .assets
        .iter()
        .any(|a| matches!(a.verification, AssetVerification::MetadataOnly { .. }))
    {
        return Ok(samples);
    }

    #[cfg(unix)]
    let pkg_fd = {
        let engines_fd = open_dir_no_follow(engines_dir)
            .map_err(|_| anyhow!("engines directory must be a real directory"))?;
        open_subdir_at(&engines_fd, &engine.dir_name)
            .map_err(|_| anyhow!("package directory must be a real directory"))?
    };

    for asset in &engine.assets {
        let AssetVerification::MetadataOnly {
            dev,
            ino,
            mtime_sec,
            mtime_nsec,
            ctime_sec,
            ctime_nsec,
        } = asset.verification
        else {
            continue;
        };

        let segments = validate_relative_path(&asset.rel_path)?;
        #[cfg(unix)]
        let (mut file, fmeta) = open_regular_under_dir_fd(&pkg_fd, &segments)?;
        #[cfg(not(unix))]
        let (mut file, fmeta) = {
            let emeta = fs::symlink_metadata(engines_dir)?;
            if emeta.file_type().is_symlink() || !emeta.file_type().is_dir() {
                bail!("engines directory must be a real directory");
            }
            let pdir = engines_dir.join(&engine.dir_name);
            let pmeta = fs::symlink_metadata(&pdir)?;
            if pmeta.file_type().is_symlink() || !pmeta.file_type().is_dir() {
                bail!("package directory must be a real directory");
            }
            open_regular_under_path(&pdir, &segments)?
        };

        let actual_len = fmeta.len();
        let f_id = extract_file_identity(&fmeta);
        if actual_len != asset.len
            || f_id.dev != dev
            || f_id.ino != ino
            || f_id.mtime_sec != mtime_sec
            || f_id.mtime_nsec != mtime_nsec
            || f_id.ctime_sec != ctime_sec
            || f_id.ctime_nsec != ctime_nsec
        {
            bail!("large asset shard changed during verification");
        }

        let digest = sample_file_windows(&mut file, actual_len, sample_window)?;
        samples.insert(asset.rel_path.clone(), digest);
    }

    Ok(samples)
}

fn sample_file_windows(file: &mut File, file_len: u64, window: u64) -> Result<String> {
    let mut hasher = Sha256::new();
    hasher.update(LARGE_SAMPLE_DOMAIN);
    hasher.update(file_len.to_le_bytes());

    let offsets_and_lens: Vec<(u64, usize)> = if file_len <= window.saturating_mul(3) {
        vec![(0, file_len as usize)]
    } else {
        let w = window as usize;
        let mid = (file_len / 2).saturating_sub(window / 2);
        let tail = file_len.saturating_sub(window);
        vec![(0, w), (mid, w), (tail, w)]
    };

    for (offset, len) in offsets_and_lens {
        file.seek(SeekFrom::Start(offset))?;
        let mut buf = vec![0u8; len];
        file.read_exact(&mut buf)?;
        hasher.update(offset.to_le_bytes());
        hasher.update((len as u64).to_le_bytes());
        hasher.update(&buf);
    }

    let digest: [u8; 32] = hasher.finalize().into();
    Ok(encode_hex_lower(&digest))
}

fn resolve_and_open_package_file(
    pkg_dir: &Path,
    canon_pkg: &Path,
    #[cfg(unix)] pkg_fd: &File,
    rel: &str,
) -> Result<(PathBuf, String, File, fs::Metadata)> {
    let segments = validate_relative_path(rel)?;
    let mut cur = pkg_dir.to_path_buf();
    for (idx, seg) in segments.iter().enumerate() {
        cur.push(seg);
        let meta = fs::symlink_metadata(&cur)
            .map_err(|_| anyhow!("missing or inaccessible package file"))?;
        if meta.file_type().is_symlink() {
            bail!("symlinks are not allowed inside package");
        }
        if idx + 1 < segments.len() {
            if !meta.file_type().is_dir() {
                bail!("intermediate package path is not a directory");
            }
        } else if !meta.file_type().is_file() {
            bail!("package path is not a regular file");
        }
    }

    #[cfg(unix)]
    let (file, fmeta) = open_regular_under_dir_fd(pkg_fd, &segments)?;
    #[cfg(not(unix))]
    let (file, fmeta) = open_regular_under_path(pkg_dir, &segments)?;

    let canon_file = fs::canonicalize(&cur)?;
    if !canon_file.starts_with(canon_pkg) || canon_file == canon_pkg {
        bail!("package file escapes package directory");
    }

    #[cfg(unix)]
    {
        let cmeta = fs::symlink_metadata(&canon_file)?;
        if cmeta.dev() != fmeta.dev() || cmeta.ino() != fmeta.ino() {
            bail!("package file changed during validation");
        }
    }

    Ok((canon_file, segments.join("/"), file, fmeta))
}

pub(crate) fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn compute_content_hash(
    manifest_bytes: &[u8],
    exec_entry: Option<(&str, u64, [u8; 32])>,
    builtin_provider: Option<&str>,
    assets: &[AssetEntry],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(CONTENT_HASH_DOMAIN);

    let manifest_digest: [u8; 32] = Sha256::digest(manifest_bytes).into();
    hasher.update(b"manifest\0");
    hasher.update((manifest_bytes.len() as u64).to_le_bytes());
    hasher.update(manifest_digest);

    if let Some((rel, len, digest)) = exec_entry {
        hasher.update(b"executable\0");
        hasher.update((rel.len() as u64).to_le_bytes());
        hasher.update(rel.as_bytes());
        hasher.update(len.to_le_bytes());
        hasher.update(digest);
    }
    if let Some(provider) = builtin_provider {
        hasher.update(b"builtin\0");
        hasher.update((provider.len() as u64).to_le_bytes());
        hasher.update(provider.as_bytes());
    }

    let mut sorted_assets: Vec<&AssetEntry> = assets.iter().collect();
    sorted_assets.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    for asset in sorted_assets {
        match &asset.verification {
            AssetVerification::FullHash { sha256 } => {
                hasher.update(b"asset-full\0");
                hasher.update((asset.rel_path.len() as u64).to_le_bytes());
                hasher.update(asset.rel_path.as_bytes());
                hasher.update(asset.len.to_le_bytes());
                hasher.update(sha256.as_bytes());
            }
            AssetVerification::MetadataOnly {
                dev,
                ino,
                mtime_sec,
                mtime_nsec,
                ctime_sec,
                ctime_nsec,
            } => {
                hasher.update(b"asset-meta\0");
                hasher.update((asset.rel_path.len() as u64).to_le_bytes());
                hasher.update(asset.rel_path.as_bytes());
                hasher.update(asset.len.to_le_bytes());
                hasher.update(dev.to_le_bytes());
                hasher.update(ino.to_le_bytes());
                hasher.update(mtime_sec.to_le_bytes());
                hasher.update(mtime_nsec.to_le_bytes());
                hasher.update(ctime_sec.to_le_bytes());
                hasher.update(ctime_nsec.to_le_bytes());
            }
        }
    }

    let final_digest: [u8; 32] = hasher.finalize().into();
    encode_hex_lower(&final_digest)
}

/// Validates a single package directory without executing any code or copying assets.
pub fn inspect_package_dir(pkg_dir: &Path, limits: ScanLimits) -> Result<Engine> {
    let dir_name = pkg_dir
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty() && *n != "." && *n != "..")
        .ok_or_else(|| anyhow!("invalid package directory name"))?
        .to_string();

    #[cfg(unix)]
    let pkg_fd = open_dir_no_follow(pkg_dir)
        .map_err(|_| anyhow!("package entry must be a real directory"))?;
    #[cfg(not(unix))]
    {
        let dir_meta = fs::symlink_metadata(pkg_dir)?;
        if dir_meta.file_type().is_symlink() || !dir_meta.file_type().is_dir() {
            bail!("package entry must be a real directory");
        }
    }

    inspect_opened_package_dir(
        pkg_dir,
        dir_name,
        #[cfg(unix)]
        &pkg_fd,
        limits,
    )
}

fn inspect_opened_package_dir(
    pkg_dir: &Path,
    dir_name: String,
    #[cfg(unix)] pkg_fd: &File,
    limits: ScanLimits,
) -> Result<Engine> {
    let canon_pkg = fs::canonicalize(pkg_dir)?;

    #[cfg(unix)]
    let (manifest_file, manifest_meta) =
        open_regular_at(pkg_fd, "manifest.json").map_err(|e| anyhow!("invalid manifest.json: {e}"))?;
    #[cfg(not(unix))]
    let (manifest_file, manifest_meta) = open_regular_under_path(pkg_dir, &["manifest.json".to_string()])
        .map_err(|e| anyhow!("invalid manifest.json: {e}"))?;

    let manifest_bytes = read_bounded_from_file(manifest_file, &manifest_meta, limits.max_manifest_bytes)
        .map_err(|e| anyhow!("invalid manifest.json: {e}"))?;
    let manifest_path = pkg_dir.join("manifest.json");
    let canon_manifest = fs::canonicalize(&manifest_path)?;
    if !canon_manifest.starts_with(&canon_pkg) || canon_manifest == canon_pkg {
        bail!("manifest.json escapes package directory");
    }

    let raw: RawManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| anyhow!("invalid manifest JSON: {e}"))?;

    if raw.schema != SUPPORTED_SCHEMA {
        bail!("unsupported manifest schema {}", raw.schema);
    }
    if !is_valid_manifest_id(&raw.id) {
        bail!("invalid manifest id");
    }
    let title = validate_title(&raw.title)?;
    validate_defaults(
        &raw.defaults,
        limits.max_defaults_bytes,
        limits.max_defaults_depth,
    )?;

    if raw.assets.len() > limits.max_assets {
        bail!("manifest exceeds maximum asset count");
    }

    let mut total_bytes: u64 = manifest_bytes.len() as u64;

    let (protocol, kind, exec_hash_entry, normalized_exec, normalized_builtin) =
        match (raw.executable, raw.builtin) {
            (Some(exec_rel), None) => {
                let protocol = raw
                    .protocol
                    .ok_or_else(|| anyhow!("external manifest missing protocol"))?;
                if protocol != SUPPORTED_PROTOCOL {
                    bail!("unsupported engine protocol {protocol}");
                }
                let (exec_path, norm_rel, exec_file, exec_meta) = resolve_and_open_package_file(
                    pkg_dir,
                    &canon_pkg,
                    #[cfg(unix)]
                    pkg_fd,
                    &exec_rel,
                )?;
                let (digest, len) =
                    hash_bounded_from_file(exec_file, &exec_meta, limits.max_executable_bytes)?;
                total_bytes = total_bytes
                    .checked_add(len)
                    .ok_or_else(|| anyhow!("package size overflow"))?;
                if total_bytes > limits.max_total_package_bytes {
                    bail!("package exceeds total size limit");
                }
                (
                    protocol,
                    EngineKind::External {
                        executable: exec_path,
                        executable_rel: norm_rel.clone(),
                    },
                    Some((norm_rel.clone(), len, digest)),
                    Some(norm_rel),
                    None,
                )
            }
            (None, Some(provider)) => {
                let protocol = raw.protocol.unwrap_or(SUPPORTED_PROTOCOL);
                if protocol != SUPPORTED_PROTOCOL {
                    bail!("unsupported engine protocol {protocol}");
                }
                if !is_valid_builtin_id(&provider) {
                    bail!("invalid builtin provider id");
                }
                (
                    protocol,
                    EngineKind::Builtin {
                        provider: provider.clone(),
                    },
                    None,
                    None,
                    Some(provider),
                )
            }
            (Some(_), Some(_)) => {
                bail!("manifest cannot set both executable and builtin");
            }
            (None, None) => {
                bail!("manifest must set either executable or builtin");
            }
        };

    let mut seen_assets = BTreeSet::new();
    let mut asset_paths = Vec::with_capacity(raw.assets.len());
    let mut normalized_assets = Vec::with_capacity(raw.assets.len());
    let mut asset_entries = Vec::with_capacity(raw.assets.len());

    for asset_rel in &raw.assets {
        let (asset_path, norm_rel, asset_file, asset_meta) = resolve_and_open_package_file(
            pkg_dir,
            &canon_pkg,
            #[cfg(unix)]
            pkg_fd,
            asset_rel,
        )?;
        if !seen_assets.insert(norm_rel.clone()) {
            bail!("duplicate asset path in manifest");
        }
        let (len, verification) = inspect_asset_from_file(asset_file, &asset_meta, limits)?;
        total_bytes = total_bytes
            .checked_add(len)
            .ok_or_else(|| anyhow!("package size overflow"))?;
        if total_bytes > limits.max_total_package_bytes {
            bail!("package exceeds total size limit");
        }
        asset_paths.push(asset_path.clone());
        normalized_assets.push(norm_rel.clone());
        asset_entries.push(AssetEntry {
            rel_path: norm_rel,
            path: asset_path,
            len,
            verification,
        });
    }

    let exec_ref = exec_hash_entry
        .as_ref()
        .map(|(rel, len, digest)| (rel.as_str(), *len, *digest));
    let executable_sha256 = exec_hash_entry
        .as_ref()
        .map(|(_, _, digest)| encode_hex_lower(digest));

    let content_hash = compute_content_hash(
        &manifest_bytes,
        exec_ref,
        normalized_builtin.as_deref(),
        &asset_entries,
    );

    let manifest = Manifest {
        schema: raw.schema,
        id: raw.id,
        title,
        capability: raw.capability,
        protocol,
        executable: normalized_exec,
        builtin: normalized_builtin,
        assets: normalized_assets,
        defaults: raw.defaults,
    };

    Ok(Engine {
        manifest,
        package_dir: canon_pkg,
        dir_name,
        kind,
        asset_paths,
        assets: asset_entries,
        content_hash,
        executable_sha256,
    })
}

/// Scans direct children of `<data_root>/engines` without running any code or reading large weights.
pub fn scan_catalog(engines_dir: &Path) -> Catalog {
    scan_catalog_with_limits(engines_dir, ScanLimits::default())
}

pub fn scan_catalog_with_limits(engines_dir: &Path, limits: ScanLimits) -> Catalog {
    let mut catalog = Catalog::default();

    let root_meta = match fs::symlink_metadata(engines_dir) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return catalog,
        Err(e) => {
            catalog.rejected.push(RejectedPackage {
                dir_name: "engines".to_string(),
                id: None,
                reason: format!("unable to read engines folder: {e}"),
            });
            return catalog;
        }
    };

    if root_meta.file_type().is_symlink() || !root_meta.file_type().is_dir() {
        catalog.rejected.push(RejectedPackage {
            dir_name: "engines".to_string(),
            id: None,
            reason: "engines root must be a real directory".to_string(),
        });
        return catalog;
    }

    #[cfg(unix)]
    let engines_fd = match open_dir_no_follow(engines_dir) {
        Ok(fd) => fd,
        Err(e) => {
            catalog.rejected.push(RejectedPackage {
                dir_name: "engines".to_string(),
                id: None,
                reason: format!("engines root must be a real directory: {e}"),
            });
            return catalog;
        }
    };

    let entries = match fs::read_dir(engines_dir) {
        Ok(rd) => rd,
        Err(e) => {
            catalog.rejected.push(RejectedPackage {
                dir_name: "engines".to_string(),
                id: None,
                reason: format!("failed to list engines folder: {e}"),
            });
            return catalog;
        }
    };

    let mut children: Vec<(String, PathBuf)> = Vec::new();
    for item in entries {
        let Ok(entry) = item else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        children.push((name, entry.path()));
    }
    children.sort_by(|a, b| a.0.cmp(&b.0));

    let mut inspected_dirs = 0usize;
    let mut candidates: Vec<(String, Engine)> = Vec::new();

    for (dir_name, path) in children {
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) => {
                catalog.rejected.push(RejectedPackage {
                    dir_name,
                    id: None,
                    reason: format!("unreadable package entry: {e}"),
                });
                continue;
            }
        };

        if meta.file_type().is_symlink() {
            catalog.rejected.push(RejectedPackage {
                dir_name,
                id: None,
                reason: "package entry is a symlink".to_string(),
            });
            continue;
        }
        if !meta.file_type().is_dir() {
            // Ignore plain files (e.g. .DS_Store) directly inside engines/.
            continue;
        }

        inspected_dirs += 1;
        if inspected_dirs > limits.max_packages {
            catalog.rejected.push(RejectedPackage {
                dir_name,
                id: None,
                reason: "exceeded maximum package count".to_string(),
            });
            continue;
        }

        #[cfg(unix)]
        let res = match open_subdir_at(&engines_fd, &dir_name) {
            Ok(pkg_fd) => inspect_opened_package_dir(&path, dir_name.clone(), &pkg_fd, limits),
            Err(err) => Err(anyhow!("package entry must be a real directory: {err}")),
        };
        #[cfg(not(unix))]
        let res = inspect_package_dir(&path, limits);

        match res {
            Ok(engine) => candidates.push((dir_name, engine)),
            Err(err) => {
                catalog.rejected.push(RejectedPackage {
                    dir_name,
                    id: None,
                    reason: err.to_string(),
                });
            }
        }
    }

    // Reject ALL packages sharing a duplicate manifest ID.
    let mut id_counts: HashMap<String, usize> = HashMap::new();
    for (_, engine) in &candidates {
        *id_counts.entry(engine.manifest.id.clone()).or_insert(0) += 1;
    }

    for (dir_name, engine) in candidates {
        if id_counts.get(&engine.manifest.id).copied().unwrap_or(0) > 1 {
            catalog.rejected.push(RejectedPackage {
                dir_name,
                id: Some(engine.manifest.id),
                reason: "duplicate package id".to_string(),
            });
        } else {
            catalog.engines.push(engine);
        }
    }

    catalog.engines.sort_by(|a, b| {
        a.manifest
            .title
            .to_lowercase()
            .cmp(&b.manifest.title.to_lowercase())
            .then_with(|| a.manifest.id.cmp(&b.manifest.id))
    });

    catalog
}

/// Re-validates an engine package on disk right before activation/launch.
pub fn revalidate_package(engine: &Engine) -> Result<Engine> {
    revalidate_package_with_limits(engine, ScanLimits::default())
}

pub fn revalidate_package_with_limits(engine: &Engine, limits: ScanLimits) -> Result<Engine> {
    let parent = engine
        .package_dir
        .parent()
        .ok_or_else(|| anyhow!("package directory has no parent"))?;
    revalidate_package_in_root(parent, engine, limits)
}

/// Re-validates an engine package starting from `engines_dir` using no-symlink
/// directory traversal on `engines_dir`, the package directory, and every
/// intermediate directory inside the package.
pub(crate) fn revalidate_package_in_root(
    engines_dir: &Path,
    engine: &Engine,
    limits: ScanLimits,
) -> Result<Engine> {
    let emeta = fs::symlink_metadata(engines_dir)
        .map_err(|_| anyhow!("engines directory missing or inaccessible"))?;
    if emeta.file_type().is_symlink() || !emeta.file_type().is_dir() {
        bail!("engines directory must be a real directory");
    }
    let canon_engines = fs::canonicalize(engines_dir)?;
    let pkg_path = engines_dir.join(&engine.dir_name);

    #[cfg(unix)]
    let fresh = {
        let engines_fd = open_dir_no_follow(engines_dir)
            .map_err(|_| anyhow!("engines directory must be a real directory"))?;
        let pkg_fd = open_subdir_at(&engines_fd, &engine.dir_name)
            .map_err(|_| anyhow!("package entry must be a real directory"))?;
        inspect_opened_package_dir(&pkg_path, engine.dir_name.clone(), &pkg_fd, limits)?
    };
    #[cfg(not(unix))]
    let fresh = inspect_package_dir(&pkg_path, limits)?;

    if fresh.package_dir.parent() != Some(canon_engines.as_path()) {
        bail!("package directory escapes engines root");
    }
    if fresh.manifest.id != engine.manifest.id {
        bail!("package id changed on disk");
    }
    if fresh.manifest.capability != engine.manifest.capability {
        bail!("package capability changed on disk");
    }
    if fresh.is_external() != engine.is_external() {
        bail!("package kind changed on disk");
    }
    Ok(fresh)
}

/// Loads optional local per-manifest defaults overrides from `<data_root>/engines-overrides.json`.
/// Never fails startup; invalid or missing files return an empty map.
pub(crate) fn load_local_overrides(data_root: &Path) -> BTreeMap<String, Value> {
    let Ok(bytes) = read_bounded_regular_in_dir(data_root, OVERRIDES_FILE, MAX_OVERRIDES_BYTES)
    else {
        return BTreeMap::new();
    };
    let Ok(Value::Object(root)) = serde_json::from_slice::<Value>(&bytes) else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for (id, val) in root {
        if is_valid_manifest_id(&id)
            && validate_defaults(&val, MAX_DEFAULTS_BYTES, MAX_DEFAULTS_DEPTH).is_ok()
        {
            out.insert(id, val);
        }
    }
    out
}

/// Merges a manifest's defaults object with an optional local override object.
pub(crate) fn merge_defaults(base: &Value, override_opt: Option<&Value>) -> Value {
    let mut merged = match base {
        Value::Object(map) => map.clone(),
        _ => Map::new(),
    };
    if let Some(Value::Object(ov)) = override_opt {
        merge_object_into(&mut merged, ov);
    }
    Value::Object(merged)
}

fn merge_object_into(target: &mut Map<String, Value>, source: &Map<String, Value>) {
    for (k, v) in source {
        match (target.get_mut(k), v) {
            (Some(Value::Object(t_map)), Value::Object(s_map)) => {
                merge_object_into(t_map, s_map);
            }
            _ => {
                target.insert(k.clone(), v.clone());
            }
        }
    }
}
