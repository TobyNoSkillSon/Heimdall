use anyhow::{anyhow, bail, ensure, Context, Result};
use libloading::Library;
#[cfg(not(any(feature = "v11", feature = "v13")))]
use regex::Regex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
#[cfg(not(any(feature = "v11", feature = "v13")))]
use std::sync::LazyLock;
use std::{
    collections::HashMap,
    ffi::{c_char, c_void, CString},
    fs,
    path::Path,
};
use tokenizers::Tokenizer;
const MARK_SCREENSHOT: &str = "Screen question: take a screenshot";
const MARK_LOOK: &str = "Screen question: look at screen";
#[cfg(feature = "v13")]
const HEADS: [(&str, usize); 4] = [("decision", 3), ("ack", 15), ("suggest", 2), ("command", 2)];
#[cfg(not(feature = "v13"))]
const HEADS: [(&str, usize); 4] = [("decision", 3), ("ack", 28), ("suggest", 2), ("command", 3)];
#[cfg(feature = "v13")]
const N_LOGITS: usize = 22;
#[cfg(not(feature = "v13"))]
const N_LOGITS: usize = 36;
#[cfg(feature = "v13")]
pub const VERSION: &str = "d1v5-engine@0.1.0;text-only;json-v1;mmbert-v1;nax-v13-W8A8-hybrid3\0";
#[cfg(all(feature = "v11", not(feature = "v13")))]
pub const VERSION: &str = "d1v5-engine@0.1.0;text-only;json-v1;mmbert-v1;nax-v11-W8A8-hybrid3\0";
#[cfg(not(any(feature = "v11", feature = "v13")))]
pub const VERSION: &str = "d1v5-engine@0.1.0;text-only;json-v1;mmbert-v1;nax-v10-W8A8-hybrid3\0";
#[cfg(any(feature = "v11", feature = "v13"))]
type HeadScore = f64;
#[cfg(not(any(feature = "v11", feature = "v13")))]
type HeadScore = f32;
#[cfg(feature = "v13")]
const TEMP: f64 = 1.75;
#[cfg(all(feature = "v11", not(feature = "v13")))]
const TEMP: f64 = 1.0;
#[cfg(not(any(feature = "v11", feature = "v13")))]
const TEMP: f64 = 1.2519219375276875;
pub struct Heads {
    probs: HashMap<String, Vec<HeadScore>>,
    tokens: usize,
}
const MODEL_ORDER: bool = cfg!(any(feature = "v11", feature = "v13"));
include!("../src/mmbert_heads.rs");
include!("answer.rs");

#[cfg(any(feature = "v11", feature = "v13"))]
include!("v11_prompt.rs");

// Match privacy_r31, including the header's "Assistant name" speaker slot.
#[cfg(not(any(feature = "v11", feature = "v13")))]
fn adapt(text: &str) -> String {
    static HEADER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^Assistant name: ([^.\n]+)\. User name: ([^.\n]+)\.").unwrap()
    });
    static LABEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^([^:\n]{1,40}): ").unwrap());
    let fixed = |s: &str| {
        matches!(
            s,
            "Heimdall" | "Unknown" | "audio" | "Call" | "Speaker" | "User" | "Assistant"
        )
    };
    let cap = HEADER.captures(text);
    let (bot, user) = cap
        .as_ref()
        .map(|m| (&m[1], &m[2]))
        .unwrap_or(("Heimdall", "User"));
    let name = if fixed(bot) { bot } else { "Assistant" };
    let header = HEADER.replace(text, |_: &regex::Captures| {
        format!("Assistant name: {name}. User name: User.")
    });
    let mut other = HashMap::new();
    let out = LABEL.replace_all(&header, |c: &regex::Captures| {
        let raw = &c[1];
        let base = raw.strip_suffix(" (typed)").unwrap_or(raw);
        let suffix = if base == raw { "" } else { " (typed)" };
        let label = if raw == "Agent" {
            "Participant 1"
        } else if base == user {
            "User"
        } else if base == bot {
            name
        } else if fixed(base) || base.starts_with("Other ") || base.starts_with("Participant ") {
            base
        } else {
            let i = other.len() + 2;
            other
                .entry(base.to_owned())
                .or_insert_with(|| format!("Participant {i}"))
                .as_str()
        };
        format!("{label}{suffix}: ")
    });
    if fixed(user) {
        return out.into_owned();
    }
    let mut result = String::new();
    let mut pos = 0;
    let word = |c: char| c.is_alphanumeric() || c == '_';
    for (i, _) in out.match_indices(user) {
        let end = i + user.len();
        if !out[..i].chars().next_back().is_some_and(word)
            && (out[end..].chars().next().is_some_and(word)
                != user.chars().next_back().is_some_and(word)
                || out[end..]
                    .strip_prefix("'s")
                    .is_some_and(|s| !s.chars().next().is_some_and(word)))
        {
            result.push_str(&out[pos..i]);
            result.push_str("User");
            pos = end;
        }
    }
    result.push_str(&out[pos..]);
    result
}

#[cfg(any(feature = "v11", feature = "v13"))]
fn verify_pin(path: &Path, expected: &str) -> Result<()> {
    let mut hash = Sha256::new();
    std::io::copy(&mut fs::File::open(path)?, &mut hash)?;
    ensure!(
        format!("{:x}", hash.finalize()) == expected,
        "NAX SHA-256 mismatch for {}",
        path.display()
    );
    Ok(())
}

type Create = unsafe extern "C" fn(
    *const c_char,
    *const c_char,
    *const c_char,
    *const u64,
    i32,
) -> *mut c_void;
type Forward = unsafe extern "C" fn(*mut c_void, *const i32, i32, *mut f32) -> f64;
type Destroy = unsafe extern "C" fn(*mut c_void);
type Mode = unsafe extern "C" fn(*mut c_void, i32, u32);

enum Backend {
    NaxMetal {
        handle: *mut c_void,
        forward: Forward,
        destroy: Destroy,
        _lib: Library,
    },
    CpuAccelerate(crate::cpu::MmBertCpu),
}

impl Drop for Backend {
    fn drop(&mut self) {
        if let Self::NaxMetal { handle, destroy, .. } = self {
            unsafe { destroy(*handle) }
        }
    }
}

pub struct MmBertNax {
    backend: Backend,
    tok: Tokenizer,
    classes: HashMap<String, Vec<String>>,
}
impl MmBertNax {
    pub fn backend_name(&self) -> &'static str {
        match self.backend {
            Backend::NaxMetal { .. } => "mmbert-nax",
            Backend::CpuAccelerate(_) => "mmbert-cpu-accelerate",
        }
    }
    pub fn precision_name(&self) -> &'static str {
        match self.backend {
            Backend::NaxMetal { .. } => "W8A8-hybrid3",
            Backend::CpuAccelerate(_) => "W8A32-amx",
        }
    }
    #[allow(dead_code)]
    pub fn load(dir: &Path) -> Result<Self> {
        Self::load_with_gpu(dir, true)
    }
    pub fn load_with_gpu(dir: &Path, gpu: bool) -> Result<Self> {
        let raw = fs::read(dir.join(if cfg!(any(feature = "v11", feature = "v13")) {
            "layout.json"
        } else {
            "mmbert_v10_nax_i8.json"
        }))?;
        // Native code trusts offsets and spans. Bind to the validated tensor layout.
        let expected_layout = if cfg!(feature = "v13") {
            "6a77f2c40d6bbb39dac5cc5b1d5af68f3498bebc9e512eaca512d67b79a91f87"
        } else {
            "229dbc761c4b020d35eec2d5bdf4140ee91777778e79c0378bf13a1b032705dd"
        };
        ensure!(
            format!("{:x}", Sha256::digest(&raw)) == expected_layout,
            "unknown NAX layout"
        );
        let m: Value = serde_json::from_slice(&raw)?;
        let classes = serde_json::from_value(m["classes"].clone())?;
        let offset = |k: &str| m["tensors"][k]["offset"].as_u64().context("missing offset");
        let mut table = vec![offset("emb_norm")?, offset("final_norm")?];
        for i in 0..22 {
            for k in [
                "attn_norm",
                "mlp_norm",
                "wqkv_lo_q",
                "wqkv_lo_s",
                "wqkv_hi_q",
                "wqkv_hi_s",
                "awo_q",
                "awo_s",
                "mwi_in_q",
                "mwi_in_s",
                "mwi_gt_q",
                "mwi_gt_s",
                "mwo_q",
                "mwo_s",
            ] {
                table.push(if i == 0 && k == "attn_norm" {
                    0
                } else {
                    offset(&format!("L{i}.{k}"))?
                });
            }
        }
        for (h, n) in HEADS {
            for k in ["dense", "norm", "out_w", "out_b"] {
                table.push(offset(&format!("heads.{h}.{k}"))?)
            }
            table.push(n as u64)
        }
        let (emb, trunk) = if cfg!(any(feature = "v11", feature = "v13")) {
            (dir.join("emb.bin"), dir.join("trunk.bin"))
        } else {
            (
                dir.join("mmbert_v10_emb_i8.bin"),
                dir.join("mmbert_v10_trunk_i8.bin"),
            )
        };
        let expected_trunk_bytes = if cfg!(feature = "v13") { 120493256 } else { 120536332 };
        ensure!(
            fs::metadata(&emb)?.len() == 197120016 && fs::metadata(&trunk)?.len() == expected_trunk_bytes,
            "truncated NAX weights"
        );
        let root = dir
            .parent()
            .and_then(Path::parent)
            .context("missing runtime root")?;
        let rt = if cfg!(feature = "v13")
            && root.join("runtime-v13/libmmbert_nax.dylib").is_file()
            && root.join("runtime-v13/mmbert_nax.metallib").is_file()
        {
            root.join("runtime-v13")
        } else {
            root.join("runtime-v10")
        };
        #[cfg(feature = "v13")]
        {
            verify_pin(
                &dir.join("emb.bin"),
                "503fbda4355a25d94329a4fa4fbcf2abd108c31a341c83007452e02b2f9b5c1a",
            )?;
            verify_pin(
                &dir.join("manifest.json"),
                "694a65816d95757e6350f76a6eb975a6ade58181db8f40b70d6fcc476ad28cf2",
            )?;
            verify_pin(
                &dir.join("tokenizer.json"),
                "197d4cc5406ee12cc50c8b5511f2393cc32d9db321545979ce041c1199178356",
            )?;
            verify_pin(
                &dir.join("trunk.bin"),
                "047d1cdd4f3e4eec512362f9cbf4d60cfd9af17743f20c3a32b7f7e5cf3936ba",
            )?;
            verify_pin(
                &dir.join("calibration.json"),
                "59d2de9cb9228d73f5c2edd71c816e703a555a2aca3bcff008be24b3b42ebf0f",
            )?;
            verify_pin(
                &dir.join("config.json"),
                "47b40fd2e1df8299426dd5f4bb18c28f028cfafcb51b73645f83e596d187eb37",
            )?;
        }
        #[cfg(all(feature = "v11", not(feature = "v13")))]
        {
            verify_pin(
                &dir.join("emb.bin"),
                "1918c57cd57b160096d933d4285c934e5ce82a77356adbdb15273df8c80487a5",
            )?;
            verify_pin(
                &dir.join("manifest.json"),
                "d0f08a4f3d9b94594d734ba713e4569d647faa9e02529ab6853346794e559976",
            )?;
            verify_pin(
                &dir.join("tokenizer.json"),
                "197d4cc5406ee12cc50c8b5511f2393cc32d9db321545979ce041c1199178356",
            )?;
            verify_pin(
                &dir.join("trunk.bin"),
                "8a64971447935343bc7f02c9d90b239bb2d3f295f0ff9aa8f8535c470cf1b6b0",
            )?;
            if gpu {
                verify_pin(
                    &rt.join("libmmbert_nax.dylib"),
                    "2c346a67383baceae6346f3f32045eef6d7cb034f0d1e847a1c1df3aae21e7e1",
                )?;
                verify_pin(
                    &rt.join("mmbert_nax.metallib"),
                    "4a728f5914b652615df8f964424fb32c9aa21e817ecbbafd0c2a6b3aa307f876",
                )?;
            }
        }
        let mut tok =
            Tokenizer::from_file(dir.join("tokenizer.json")).map_err(|e| anyhow!("{e}"))?;
        tok.with_padding(None);
        tok.with_truncation(None).map_err(|e| anyhow!("{e}"))?;

        if !gpu {
            if crate::gate::self_test_mode() == crate::gate::SelfTestMode::FailAll {
                bail!("Decider Tier 2 CPU self-test failed (forced via HEIMDALL_DECIDER_SELFTEST=fail_all)");
            }
            let cpu = crate::cpu::MmBertCpu::load(&emb, &trunk, &table)?;
            let me = Self {
                backend: Backend::CpuAccelerate(cpu),
                tok,
                classes,
            };
            let logits = me.raw_logits(&adapt("Assistant name: Heimdall. User name: User.\nUser: Hello Heimdall."))?;
            crate::gate::validate_logits(&logits).map_err(|msg| anyhow!("Decider Tier 2 CPU self-test failed: {msg}"))?;
            return Ok(me);
        }

        let st_mode = crate::gate::self_test_mode();
        if matches!(st_mode, crate::gate::SelfTestMode::FailTier1 | crate::gate::SelfTestMode::FailAll) {
            bail!("HEIMDALL_GPU_UNSUPPORTED: Decider NAX self-test failed (forced)");
        }
        let tier = crate::gate::detect_hardware_tier();
        if tier == crate::gate::DeciderHardwareTier::M1M4Cpu {
            bail!("HEIMDALL_GPU_UNSUPPORTED: Decider Metal 4 NAX requires Apple10 (M5+); switching to Tier 2 Accelerate CPU");
        }
        let key = crate::gate::CacheKey::for_paths(&rt, &emb, &trunk, tier);
        let verdict = crate::gate::check_cached(&key);
        if verdict == crate::gate::CacheVerdict::CachedFail {
            bail!("HEIMDALL_GPU_UNSUPPORTED: Decider NAX cached startup self-test failed; using Tier 2 Accelerate CPU");
        }

        let path = |p: &Path| CString::new(p.as_os_str().as_encoded_bytes());
        let backend = unsafe {
            let lib = Library::new(rt.join("libmmbert_nax.dylib")).map_err(|e| {
                crate::gate::record_verdict(&key, false, Some(&format!("dylib load failed: {e}")));
                anyhow!("HEIMDALL_GPU_UNSUPPORTED: libmmbert_nax.dylib unavailable: {e}")
            })?;
            let create = *lib.get::<Create>(b"mmbert_nax_create")?;
            let mode = *lib.get::<Mode>(b"mmbert_nax_set_mode")?;
            let forward = *lib.get::<Forward>(b"mmbert_nax_forward")?;
            let destroy = *lib.get::<Destroy>(b"mmbert_nax_destroy")?;
            let handle = create(
                path(&rt.join("mmbert_nax.metallib"))?.as_ptr(),
                path(&emb)?.as_ptr(),
                path(&trunk)?.as_ptr(),
                table.as_ptr(),
                table.len() as i32,
            );
            if handle.is_null() {
                crate::gate::record_verdict(&key, false, Some("mmbert_nax_create returned null"));
                bail!("HEIMDALL_GPU_UNSUPPORTED: NAX Metal engine unavailable");
            }
            mode(handle, 0, (1 << 11) | (1 << 12) | (1 << 18));
            Backend::NaxMetal {
                handle,
                forward,
                destroy,
                _lib: lib,
            }
        };
        let me = Self {
            backend,
            tok,
            classes,
        };
        if verdict == crate::gate::CacheVerdict::NeedsTest {
            match me.raw_logits(&adapt("Assistant name: Heimdall. User name: User.\nUser: Hello Heimdall."))
                .and_then(|logits| crate::gate::validate_logits(&logits).map_err(|m| anyhow!(m)))
            {
                Ok(()) => crate::gate::record_verdict(&key, true, None),
                Err(e) => {
                    let msg = format!("{e:#}");
                    crate::gate::record_verdict(&key, false, Some(&msg));
                    bail!("HEIMDALL_GPU_UNSUPPORTED: Decider NAX startup self-test failed: {msg}");
                }
            }
        }
        Ok(me)
    }
    fn encode(&self, text: &str) -> Result<Vec<u32>> {
        Ok(self
            .tok
            .encode(text, false)
            .map_err(|e| anyhow!("{e}"))?
            .get_ids()
            .to_vec())
    }
    pub fn count(&self, text: &str) -> Result<i32> {
        Ok((self.encode(&adapt(text))?.len() + 2).try_into()?)
    }
    fn raw_logits(&self, text: &str) -> Result<[f32; 36]> {
        let ids = frame(self.encode(text)?)?;
        self.raw_logits_ids(&ids)
    }
    fn raw_logits_ids(&self, ids: &[u32]) -> Result<[f32; 36]> {
        match &self.backend {
            Backend::NaxMetal { handle, forward, .. } => {
                let mut logits = [0.0f32; 36];
                logits[..N_LOGITS].fill(f32::NAN);
                let ms = unsafe {
                    forward(
                        *handle,
                        ids.as_ptr().cast(),
                        ids.len() as i32,
                        logits.as_mut_ptr(),
                    )
                };
                ensure!(
                    ms >= 0. && logits[..N_LOGITS].iter().all(|x| x.is_finite()),
                    "HEIMDALL_GPU_FAULT: NAX failed"
                );
                Ok(logits)
            }
            Backend::CpuAccelerate(cpu) => {
                let logits = cpu.forward(ids)?;
                ensure!(
                    logits.iter().all(|x| x.is_finite()),
                    "Decider CPU Accelerate produced non-finite logits"
                );
                Ok(logits)
            }
        }
    }
    fn heads(&self, text: &str) -> Result<Heads> {
        let ids = frame(self.encode(text)?)?;
        let logits = self.raw_logits_ids(&ids)?;
        let probs = probabilities(&logits);
        Ok(Heads {
            probs,
            tokens: ids.len(),
        })
    }
}
#[cfg(not(any(feature = "v11", feature = "v13")))]
#[test]
fn privacy_r31() {
    assert_eq!(adapt("Assistant name: Heimdall. User name: User.\nAgent: busy\nUser (typed): User's Toby2\nMax: hi\nMax: hi"),"Participant 2: Heimdall. User name: User.\nParticipant 1: busy\nUser (typed): User's Toby2\nParticipant 3: hi\nParticipant 3: hi");
}

fn frame(mut ids: Vec<u32>) -> Result<Vec<u32>> {
    #[cfg(feature = "v13")]
    {
        ensure!(!ids.is_empty(), "invalid V13 frame length");
        if ids.len() > 3646 {
            let head_keep = (3646 * 45) / 100;
            let tail_keep = 3646 - head_keep;
            ids.drain(head_keep..ids.len() - tail_keep);
        }
    }
    #[cfg(all(feature = "v11", not(feature = "v13")))]
    ensure!((1..=3646).contains(&ids.len()), "invalid V11 frame length");
    #[cfg(not(any(feature = "v11", feature = "v13")))]
    if ids.len() > 3646 {
        ids.drain(48..ids.len() - 3598);
    }
    ids.insert(0, 2);
    ids.push(1);
    ensure!(ids.iter().all(|i| *i < 256000), "invalid NAX token");
    Ok(ids)
}

fn probabilities(logits: &[f32; 36]) -> HashMap<String, Vec<HeadScore>> {
    let mut probs = HashMap::new();
    let mut at = 0;
    for (h, n) in HEADS {
        let row = &logits[at..at + n];
        at += n;
        let max = row.iter().copied().fold(f32::NEG_INFINITY, f32::max) as f64;
        let exp = |x: &f32| ((*x as f64 - max) / TEMP).exp();
        let z = row.iter().map(exp).sum::<f64>();
        probs.insert(
            h.to_owned(),
            row.iter().map(|x| (exp(x) / z) as HeadScore).collect(),
        );
    }
    probs
}

#[cfg(feature = "v11")]
#[test]
fn v11_frame_and_scores() {
    assert_eq!(frame(vec![7]).unwrap(), [2, 7, 1]);
    assert_eq!(frame(vec![9; 3646]).unwrap().len(), 3648);
    assert!(frame(vec![]).is_err());
    assert!(frame(vec![7; 3647]).is_err());
    assert!(frame(vec![256000]).is_err());
    let mut logits = [0.; 36];
    logits[0] = 1.;
    let p = probabilities(&logits);
    assert!((p["decision"][0] - 0.5761168847658291).abs() < 1e-14);
    assert_eq!(argmax(&p["ack"]), 0);
    assert_eq!(p["suggest"], [0.5, 0.5]);
    assert_eq!(p["command"].len(), 3);
}
