//! Two-tier Apple Silicon capability gate and cached startup self-test for Decider mmBERT (V10/V11/V13).
//!
//! - Tier 1 (M5+): Metal 4 NAX W8A8 (`libmmbert_nax.dylib` + `mmbert_nax.metallib`), requiring Apple10 (M5+).
//! - Tier 2 (M1-M4): Apple Accelerate AMX CPU (`MmBertCpu`), running the exact same `emb.bin` + `trunk.bin` weights.
//! - Startup self-test verdict is cached in `decider-nax-selftest.json` (invalidated on binary, model, or macOS change).

use serde_json::{json, Value};
use std::{
    ffi::c_void,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::UNIX_EPOCH,
};

const CACHE_FILE: &str = "decider-nax-selftest.json";
const CACHE_SCHEMA: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeciderHardwareTier {
    /// Apple10+ (M5+): Metal 4 NAX fast path.
    M5Nax,
    /// Apple7-Apple9 (M1-M4) or no Metal device: run same mmBERT weights on Tier 2 Accelerate CPU.
    M1M4Cpu,
}

impl DeciderHardwareTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::M5Nax => "m5-nax",
            Self::M1M4Cpu => "m1-m4-cpu",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelfTestMode {
    Normal,
    Force,
    FailTier1,
    FailAll,
}

pub fn self_test_mode() -> SelfTestMode {
    match std::env::var("HEIMDALL_DECIDER_SELFTEST")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "fail" | "fail_tier1" => SelfTestMode::FailTier1,
        "fail_all" => SelfTestMode::FailAll,
        "force" => SelfTestMode::Force,
        _ => SelfTestMode::Normal,
    }
}

pub fn detect_hardware_tier() -> DeciderHardwareTier {
    if let Ok(raw) = std::env::var("HEIMDALL_DECIDER_HARDWARE_TIER") {
        match raw.trim().to_ascii_lowercase().as_str() {
            "m5" | "m5nax" | "apple10" | "nax" => return DeciderHardwareTier::M5Nax,
            "m1" | "m2" | "m3" | "m4" | "m1m2" | "m3m4" | "m1m4" | "cpu" | "fallback" => {
                return DeciderHardwareTier::M1M4Cpu;
            }
            _ => {}
        }
    }
    #[cfg(target_os = "macos")]
    {
        if supports_apple10_metal() {
            DeciderHardwareTier::M5Nax
        } else {
            DeciderHardwareTier::M1M4Cpu
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        DeciderHardwareTier::M1M4Cpu
    }
}

#[cfg(target_os = "macos")]
fn supports_apple10_metal() -> bool {
    #[link(name = "Metal", kind = "framework")]
    extern "C" {
        fn MTLCreateSystemDefaultDevice() -> *mut c_void;
    }
    #[link(name = "objc")]
    extern "C" {
        fn sel_registerName(name: *const std::ffi::c_char) -> *mut c_void;
        fn objc_msgSend();
        fn objc_release(obj: *mut c_void);
    }
    unsafe {
        let dev = MTLCreateSystemDefaultDevice();
        if dev.is_null() {
            return false;
        }
        let sel = sel_registerName(b"supportsFamily:\0".as_ptr().cast());
        let send: unsafe extern "C" fn(*mut c_void, *mut c_void, isize) -> bool =
            std::mem::transmute(objc_msgSend as *const ());
        // MTLGPUFamilyApple10 = 1010 (Apple M5 / Metal 4 NAX).
        let ok = send(dev, sel, 1010);
        objc_release(dev);
        ok
    }
}

fn file_stamp(path: &Path) -> String {
    std::fs::metadata(path)
        .map(|m| {
            let mtime = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            format!("{}:{mtime}", m.len())
        })
        .unwrap_or_else(|_| "missing".into())
}

fn os_version() -> String {
    #[cfg(target_os = "macos")]
    {
        extern "C" {
            fn sysctlbyname(
                name: *const std::ffi::c_char,
                oldp: *mut c_void,
                oldlenp: *mut usize,
                newp: *mut c_void,
                newlen: usize,
            ) -> i32;
        }
        let mut buf = [0u8; 64];
        let mut len = buf.len();
        let rc = unsafe {
            sysctlbyname(
                b"kern.osversion\0".as_ptr().cast(),
                buf.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc == 0 && len > 0 {
            let end = buf[..len].iter().position(|&b| b == 0).unwrap_or(len);
            if let Ok(s) = std::str::from_utf8(&buf[..end]) {
                return s.to_owned();
            }
        }
    }
    "unknown".into()
}

fn cache_path() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("HEIMDALL_DECIDER_STATE_DIR") {
        let p = PathBuf::from(dir);
        if !p.as_os_str().is_empty() {
            return Some(p.join(CACHE_FILE));
        }
    }
    let home = std::env::var_os("HOME")?;
    Some(
        PathBuf::from(home)
            .join("Library/Application Support/Heimdall Data/compute")
            .join(CACHE_FILE),
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheKey {
    pub tier: String,
    pub binary_id: String,
    pub model_id: String,
    pub os_version: String,
}

impl CacheKey {
    pub fn for_paths(rt: &Path, emb: &Path, trunk: &Path, tier: DeciderHardwareTier) -> Self {
        let binary_id = format!(
            "dylib={};metallib={}",
            file_stamp(&rt.join("libmmbert_nax.dylib")),
            file_stamp(&rt.join("mmbert_nax.metallib"))
        );
        let model_id = format!("emb={};trunk={}", file_stamp(emb), file_stamp(trunk));
        Self {
            tier: tier.as_str().into(),
            binary_id,
            model_id,
            os_version: os_version(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheVerdict {
    CachedPass,
    CachedFail,
    NeedsTest,
}

static SESSION_CACHE: OnceLock<Mutex<Option<(CacheKey, bool)>>> = OnceLock::new();

pub fn check_cached(key: &CacheKey) -> CacheVerdict {
    let mode = self_test_mode();
    if mode == SelfTestMode::Force {
        return CacheVerdict::NeedsTest;
    }
    if let Ok(slot) = SESSION_CACHE.get_or_init(|| Mutex::new(None)).lock() {
        if let Some((ref k, passed)) = *slot {
            if k == key {
                return if passed {
                    CacheVerdict::CachedPass
                } else {
                    CacheVerdict::CachedFail
                };
            }
        }
    }
    let Some(path) = cache_path() else {
        return CacheVerdict::NeedsTest;
    };
    let Ok(bytes) = std::fs::read(&path) else {
        return CacheVerdict::NeedsTest;
    };
    let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
        return CacheVerdict::NeedsTest;
    };
    if v["schema"].as_u64() == Some(CACHE_SCHEMA as u64)
        && v["tier"].as_str() == Some(key.tier.as_str())
        && v["binary_id"].as_str() == Some(key.binary_id.as_str())
        && v["model_id"].as_str() == Some(key.model_id.as_str())
        && v["os_version"].as_str() == Some(key.os_version.as_str())
    {
        if let Some(passed) = v["passed"].as_bool() {
            if let Ok(mut slot) = SESSION_CACHE.get_or_init(|| Mutex::new(None)).lock() {
                *slot = Some((key.clone(), passed));
            }
            return if passed {
                CacheVerdict::CachedPass
            } else {
                CacheVerdict::CachedFail
            };
        }
    }
    CacheVerdict::NeedsTest
}

pub fn record_verdict(key: &CacheKey, passed: bool, reason: Option<&str>) {
    if let Ok(mut slot) = SESSION_CACHE.get_or_init(|| Mutex::new(None)).lock() {
        *slot = Some((key.clone(), passed));
    }
    let Some(path) = cache_path() else { return };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let payload = json!({
        "schema": CACHE_SCHEMA,
        "tier": key.tier,
        "binary_id": key.binary_id,
        "model_id": key.model_id,
        "os_version": key.os_version,
        "passed": passed,
        "reason": reason,
    });
    let tmp = path.with_extension("json.tmp");
    if let Ok(bytes) = serde_json::to_vec_pretty(&payload) {
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

/// Validate that a startup self-test forward produced 36 finite non-NaN logits and sane distributions.
pub fn validate_logits(logits: &[f32; 36]) -> Result<(), String> {
    if !logits.iter().all(|x| x.is_finite()) {
        return Err("non-finite logits from decider self-test".into());
    }
    // Check decision head (first 3 logits) is not all-zero / collapsed.
    let spread = logits[..3]
        .iter()
        .copied()
        .fold(f32::NEG_INFINITY, f32::max)
        - logits[..3]
            .iter()
            .copied()
            .fold(f32::INFINITY, f32::min);
    if !spread.is_finite() || spread < 1e-6 {
        return Err(format!("degenerate decision logits in self-test: {:?}", &logits[..3]));
    }
    Ok(())
}

#[cfg(test)]
pub fn reset_session_cache() {
    if let Ok(mut slot) = SESSION_CACHE.get_or_init(|| Mutex::new(None)).lock() {
        *slot = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn validate_logits_rejects_nan_and_collapsed_outputs() {
        let mut good = [0.0f32; 36];
        good[0] = 2.5;
        good[1] = -1.0;
        assert!(validate_logits(&good).is_ok());

        let mut nan = good;
        nan[17] = f32::NAN;
        assert!(validate_logits(&nan).is_err());

        let flat = [0.0f32; 36];
        assert!(validate_logits(&flat).is_err());
    }

    #[test]
    fn decider_cache_persists_and_invalidates_on_model_or_binary_change() {
        let _lock = ENV_LOCK.lock().unwrap();
        let tmp = std::env::temp_dir().join(format!("decider-gate-ut-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let rt = tmp.join("rt");
        std::fs::create_dir_all(&rt).unwrap();
        let dylib = rt.join("libmmbert_nax.dylib");
        let metallib = rt.join("mmbert_nax.metallib");
        let emb = tmp.join("emb.bin");
        let trunk = tmp.join("trunk.bin");
        for p in [&dylib, &metallib, &emb, &trunk] {
            std::fs::write(p, b"v1").unwrap();
        }
        let prev = std::env::var_os("HEIMDALL_DECIDER_STATE_DIR");
        unsafe {
            std::env::set_var("HEIMDALL_DECIDER_STATE_DIR", &tmp);
            std::env::remove_var("HEIMDALL_DECIDER_SELFTEST");
        }

        reset_session_cache();
        let k1 = CacheKey::for_paths(&rt, &emb, &trunk, DeciderHardwareTier::M5Nax);
        assert_eq!(check_cached(&k1), CacheVerdict::NeedsTest);
        record_verdict(&k1, true, None);
        assert_eq!(check_cached(&k1), CacheVerdict::CachedPass);

        // Reload from disk after clearing in-memory cache.
        reset_session_cache();
        assert_eq!(check_cached(&k1), CacheVerdict::CachedPass);

        // Mutate trunk.bin -> cache invalidates.
        std::fs::write(&trunk, b"v2-updated").unwrap();
        reset_session_cache();
        let k2 = CacheKey::for_paths(&rt, &emb, &trunk, DeciderHardwareTier::M5Nax);
        assert_eq!(check_cached(&k2), CacheVerdict::NeedsTest);

        // Record failure -> CachedFail.
        record_verdict(&k2, false, Some("probe failed"));
        reset_session_cache();
        assert_eq!(check_cached(&k2), CacheVerdict::CachedFail);

        unsafe {
            match prev {
                Some(v) => std::env::set_var("HEIMDALL_DECIDER_STATE_DIR", v),
                None => std::env::remove_var("HEIMDALL_DECIDER_STATE_DIR"),
            }
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
