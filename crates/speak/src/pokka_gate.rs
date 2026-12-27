//! Three-tier Apple Silicon gate and cached startup self-test for Pokka TTS.
//!
//! Tier 1 (M5+ / Apple10): Metal 4 NAX (`matmul2d` + 16B/lane Q8 GEMV), gated by a fast
//! numerical-parity startup self-test whose result is persisted in Heimdall's state directory
//! and invalidated whenever the binary, model bundle, GPU, or macOS version changes.
//!
//! Tier 2 (M1–M4): Stock `simdgroup_half8x8` Metal Q8. Single-step automatic fallback with
//! zero retry loops whenever `!supportsFamily(Apple10)` or the Tier-1 self-test fails.
//!
//! Tier 3: Portable NEON CPU fallback (`PokkaModel`) if Metal initialization fails completely.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Active execution tier for a loaded Pokka instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PokkaTier {
    #[serde(rename = "tier1-m5-nax")]
    Tier1M5Nax,
    #[serde(rename = "tier2-m1-m4-simdgroup")]
    Tier2MetalQ8,
    #[serde(rename = "tier3-cpu-neon")]
    Tier3CpuNeon,
}

impl PokkaTier {
    pub fn as_str(self) -> &'static str {
        match self {
            PokkaTier::Tier1M5Nax => "tier1-m5-nax",
            PokkaTier::Tier2MetalQ8 => "tier2-m1-m4-simdgroup",
            PokkaTier::Tier3CpuNeon => "tier3-cpu-neon",
        }
    }

    pub fn is_gpu(self) -> bool {
        matches!(self, PokkaTier::Tier1M5Nax | PokkaTier::Tier2MetalQ8)
    }

    pub fn is_nax(self) -> bool {
        self == PokkaTier::Tier1M5Nax
    }
}

/// Cache invalidation fingerprint: any change to binary, OS, GPU, or model invalidates the
/// cached startup self-test and forces a fresh verification.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelfTestKey {
    pub binary_fingerprint: String,
    pub os_version: String,
    pub gpu_name: String,
    pub model_fingerprint: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CachedSelfTest {
    pub version: u32,
    pub key: SelfTestKey,
    pub tier: PokkaTier,
    pub rel_rms: f64,
    pub self_test_ms: f64,
    pub note: String,
}

const CACHE_SCHEMA_VERSION: u32 = 1;
pub const CACHE_FILENAME: &str = "pokka-metal-tier.json";

/// True when an environment override is forcing a specific tier or simulated self-test failure.
/// When active, we bypass the cache and never overwrite it with test-only state.
pub fn env_override_active() -> bool {
    std::env::var("POKKA_NAX_TEST_FAIL").ok().as_deref() == Some("1")
        || !std::env::var("POKKA_METAL_TIER").unwrap_or_default().is_empty()
}

/// Default cache path inside Heimdall's state directory (or `HEIMDALL_POKKA_CACHE_PATH`).
pub fn default_cache_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("HEIMDALL_POKKA_CACHE_PATH") {
        if !p.is_empty() {
            return Some(PathBuf::from(p));
        }
    }
    let home = std::env::var_os("HOME")?;
    Some(
        PathBuf::from(home)
            .join("Library/Application Support/Heimdall/state")
            .join(CACHE_FILENAME),
    )
}

/// macOS kernel/OS build version via `sysctlbyname("kern.osversion")` (zero subprocesses).
pub fn current_os_version() -> String {
    #[cfg(target_os = "macos")]
    {
        let mut buf = [0u8; 128];
        let mut len = buf.len();
        let name = b"kern.osversion\0";
        let rc = unsafe {
            libc::sysctlbyname(
                name.as_ptr().cast(),
                buf.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc == 0 && len > 0 {
            let trimmed = &buf[..len.min(buf.len())];
            let s = String::from_utf8_lossy(trimmed)
                .trim_end_matches('\0')
                .trim()
                .to_string();
            if !s.is_empty() {
                return s;
            }
        }
    }
    std::env::consts::OS.to_string()
}

/// Binary fingerprint combining crate version and executable size + mtime.
pub fn current_binary_fingerprint() -> String {
    let ver = env!("CARGO_PKG_VERSION");
    let exe_meta = std::env::current_exe()
        .ok()
        .and_then(|p| std::fs::metadata(p).ok())
        .map(|m| {
            let secs = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            format!("{}:{}", m.len(), secs)
        })
        .unwrap_or_else(|| "unknown".into());
    format!("speak-{ver}-{exe_meta}")
}

/// Current system Metal GPU name (empty/none on non-macOS or headless without Metal).
pub fn current_gpu_name() -> String {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        metal::Device::system_default()
            .map(|d| d.name().to_string())
            .unwrap_or_else(|| "none".into())
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        "none".into()
    }
}

/// Stable fingerprint for a Pokka model directory: SHA-256 of `config.json` + size/mtime of
/// `model.safetensors`, so replacing or upgrading the model invalidates the self-test cache.
pub fn model_fingerprint(model_dir: &Path) -> String {
    let mut h = Sha256::new();
    if let Ok(cfg) = std::fs::read(model_dir.join("config.json")) {
        h.update(&cfg);
    }
    if let Ok(meta) = std::fs::metadata(model_dir.join("model.safetensors")) {
        h.update(meta.len().to_le_bytes());
        if let Ok(secs) = meta
            .modified()
            .and_then(|t| {
                t.duration_since(std::time::UNIX_EPOCH)
                    .map_err(std::io::Error::other)
            })
            .map(|d| d.as_secs())
        {
            h.update(secs.to_le_bytes());
        }
    }
    let digest = h.finalize();
    let mut hex = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

pub fn build_key(model_dir: &Path) -> SelfTestKey {
    SelfTestKey {
        binary_fingerprint: current_binary_fingerprint(),
        os_version: current_os_version(),
        gpu_name: current_gpu_name(),
        model_fingerprint: model_fingerprint(model_dir),
    }
}

/// Read a cached self-test result if it exists, parses cleanly, and matches `key`.
pub fn load_cached(cache_path: &Path, key: &SelfTestKey) -> Option<CachedSelfTest> {
    let bytes = std::fs::read(cache_path).ok()?;
    let entry: CachedSelfTest = serde_json::from_slice(&bytes).ok()?;
    if entry.version == CACHE_SCHEMA_VERSION && entry.key == *key {
        Some(entry)
    } else {
        None
    }
}

/// Atomically persist the startup self-test outcome (temp file + rename).
pub fn save_cached(cache_path: &Path, entry: &CachedSelfTest) -> anyhow::Result<()> {
    if let Some(parent) = cache_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = cache_path.with_extension(format!("tmp.{}", std::process::id()));
    let json = serde_json::to_vec_pretty(entry)?;
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, cache_path)?;
    Ok(())
}

/// Decide the NAX startup policy for `pokka-core` from the cache and environment overrides.
/// Returns `(policy, cache_hit)`.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub fn select_nax_policy(
    cache_path: Option<&Path>,
    key: &SelfTestKey,
) -> (pokka_core::NaxPolicy, bool) {
    if env_override_active() {
        return (pokka_core::NaxPolicy::AutoSelfTest, false);
    }
    let Some(path) = cache_path else {
        return (pokka_core::NaxPolicy::AutoSelfTest, false);
    };
    match load_cached(path, key) {
        Some(entry) if entry.tier == PokkaTier::Tier1M5Nax => {
            (pokka_core::NaxPolicy::CachedPass, true)
        }
        Some(entry) if entry.tier == PokkaTier::Tier2MetalQ8 => {
            (pokka_core::NaxPolicy::ForceTier2, true)
        }
        _ => (pokka_core::NaxPolicy::AutoSelfTest, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_key(model_fp: &str) -> SelfTestKey {
        SelfTestKey {
            binary_fingerprint: "speak-0.1.0-123:456".into(),
            os_version: "25A123".into(),
            gpu_name: "Apple M5 Max".into(),
            model_fingerprint: model_fp.into(),
        }
    }

    #[test]
    fn cache_roundtrip_and_invalidation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CACHE_FILENAME);
        let key = sample_key("aaaa1111bbbb2222");
        let entry = CachedSelfTest {
            version: CACHE_SCHEMA_VERSION,
            key: key.clone(),
            tier: PokkaTier::Tier1M5Nax,
            rel_rms: 1.2e-4,
            self_test_ms: 4.5,
            note: "ok".into(),
        };
        save_cached(&path, &entry).unwrap();
        let loaded = load_cached(&path, &key).expect("cache hit");
        assert_eq!(loaded.tier, PokkaTier::Tier1M5Nax);

        // Changing model, OS, or binary invalidates the cache.
        let mut other_model = key.clone();
        other_model.model_fingerprint = "deadbeef00001111".into();
        assert!(load_cached(&path, &other_model).is_none());

        let mut other_os = key.clone();
        other_os.os_version = "26A001".into();
        assert!(load_cached(&path, &other_os).is_none());

        let mut other_bin = key.clone();
        other_bin.binary_fingerprint = "speak-0.2.0-999:999".into();
        assert!(load_cached(&path, &other_bin).is_none());
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn select_policy_uses_cached_pass_and_latched_tier2() {
        // Ensure test is isolated from external env overrides.
        if env_override_active() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CACHE_FILENAME);
        let key = sample_key("1111222233334444");

        // Cold cache -> AutoSelfTest.
        assert_eq!(
            select_nax_policy(Some(&path), &key),
            (pokka_core::NaxPolicy::AutoSelfTest, false)
        );

        // Cached Tier 1 pass -> CachedPass.
        save_cached(
            &path,
            &CachedSelfTest {
                version: CACHE_SCHEMA_VERSION,
                key: key.clone(),
                tier: PokkaTier::Tier1M5Nax,
                rel_rms: 1e-4,
                self_test_ms: 3.2,
                note: "pass".into(),
            },
        )
        .unwrap();
        assert_eq!(
            select_nax_policy(Some(&path), &key),
            (pokka_core::NaxPolicy::CachedPass, true)
        );

        // Cached Tier 2 latch -> ForceTier2 (zero retry loops).
        save_cached(
            &path,
            &CachedSelfTest {
                version: CACHE_SCHEMA_VERSION,
                key: key.clone(),
                tier: PokkaTier::Tier2MetalQ8,
                rel_rms: 0.0,
                self_test_ms: 0.0,
                note: "latched".into(),
            },
        )
        .unwrap();
        assert_eq!(
            select_nax_policy(Some(&path), &key),
            (pokka_core::NaxPolicy::ForceTier2, true)
        );
    }
}
