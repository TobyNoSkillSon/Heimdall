use crate::features::WhisperFeatures;
use anyhow::{ensure, Result};
use ort::{
    session::{builder::GraphOptimizationLevel, Session},
    value::Tensor,
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

pub const VAD_SAMPLES: usize = 512;
#[derive(Clone)]
pub struct VadState {
    pub(crate) hidden: Vec<f32>,
    context: [f32; 64],
}
impl Default for VadState {
    fn default() -> Self {
        Self {
            hidden: vec![0.0; 256],
            context: [0.0; 64],
        }
    }
}
pub(crate) fn session(path: &Path) -> Result<Session> {
    session_with_threads(path, 1)
}
pub(crate) fn turn_intra_threads() -> usize {
    std::env::var("HEIMDALL_SMART_TURN_THREADS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| (1..=16).contains(&n))
        .unwrap_or(4)
}
pub(crate) fn turn_session(path: &Path) -> Result<Session> {
    session_with_threads(path, turn_intra_threads())
}
fn session_with_threads(path: &Path, intra_threads: usize) -> Result<Session> {
    Ok(Session::builder()?
        .with_intra_threads(intra_threads)
        .map_err(|e| anyhow::anyhow!(e.to_string()))?
        .with_inter_threads(1)
        .map_err(|e| anyhow::anyhow!(e.to_string()))?
        .with_no_environment_execution_providers()
        .map_err(|e| anyhow::anyhow!(e.to_string()))?
        .with_intra_op_spinning(false)
        .map_err(|e| anyhow::anyhow!(e.to_string()))?
        .with_inter_op_spinning(false)
        .map_err(|e| anyhow::anyhow!(e.to_string()))?
        .with_parallel_execution(false)
        .map_err(|e| anyhow::anyhow!(e.to_string()))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| anyhow::anyhow!(e.to_string()))?
        .commit_from_file(path)?)
}
static SILERO_SELF_TEST_CACHE: OnceLock<Mutex<HashMap<PathBuf, std::result::Result<(), String>>>> =
    OnceLock::new();

/// Silero VAD v5 at 16 kHz, computed natively from the pinned ONNX constants
/// (see `silero.rs`); state layout and outputs are the ONNX model's.
pub struct Silero {
    native: crate::silero::Native,
}
impl Silero {
    pub fn load(path: &Path) -> Result<Self> {
        let mut vad = Self {
            native: crate::silero::Native::load(path)?,
        };
        vad.run_startup_self_test(path)?;
        Ok(vad)
    }
    fn run_startup_self_test(&mut self, path: &Path) -> Result<()> {
        let mode = std::env::var("HEIMDALL_SILERO_SELFTEST").unwrap_or_default();
        if mode.eq_ignore_ascii_case("fail") {
            anyhow::bail!("Silero VAD startup self-test failed (forced)");
        }
        let force = mode.eq_ignore_ascii_case("force");
        let cache = SILERO_SELF_TEST_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        let key = path.to_path_buf();
        if !force {
            if let Some(prev) = cache.lock().unwrap().get(&key).cloned() {
                return prev.map_err(|msg| anyhow::anyhow!(msg));
            }
        }
        let outcome = (|| -> Result<()> {
            let mut state = VadState::default();
            let frame: [f32; 512] = std::array::from_fn(|i| {
                0.05 * ((i as f32) * 2.0 * std::f32::consts::PI * 440.0 / 16_000.0).sin()
            });
            let p = self.probability(&frame, &mut state)?;
            ensure!(
                p.is_finite() && (0.0..=1.0).contains(&p),
                "Silero self-test invalid probability {p}"
            );
            Ok(())
        })();
        let result = outcome.map_err(|e| format!("Silero VAD startup self-test failed: {e:#}"));
        if !force {
            cache.lock().unwrap().insert(key, result.clone());
        }
        result.map_err(|msg| anyhow::anyhow!(msg))
    }
    pub fn probability(&mut self, audio: &[f32; 512], state: &mut VadState) -> Result<f32> {
        let mut input = [0_f32; 576];
        input[..64].copy_from_slice(&state.context);
        input[64..].copy_from_slice(audio);
        let mut next = state.hidden.clone();
        let (h, c) = next.split_at_mut(128);
        let p = self.native.step(&input, h, c);
        ensure!(
            p.is_finite() && (0.0..=1.0).contains(&p) && next.iter().all(|v| v.is_finite()),
            "Invalid VAD probability"
        );
        state.hidden = next;
        state.context.copy_from_slice(&audio[448..]);
        Ok(p)
    }
}
/// The ONNX Runtime Silero this crate used before the native kernel: the parity
/// reference for tests and the agent-only probe, never the app path.
#[cfg(any(test, feature = "placement-probe"))]
pub struct OrtSilero {
    session: Session,
}
#[cfg(any(test, feature = "placement-probe"))]
impl OrtSilero {
    pub fn load(path: &Path) -> Result<Self> {
        Ok(Self {
            session: session(path)?,
        })
    }
    pub fn probability(&mut self, audio: &[f32; 512], state: &mut VadState) -> Result<f32> {
        let mut input = Vec::with_capacity(576);
        input.extend_from_slice(&state.context);
        input.extend_from_slice(audio);
        let result = self.session.run(ort::inputs![
            "input"=>Tensor::from_array(([1,576],input))?,
            "state"=>Tensor::from_array(([2,1,128],state.hidden.clone()))?,
            "sr"=>Tensor::from_array((Vec::<usize>::new(),vec![16000_i64]))?
        ])?;
        let (_, p) = result["output"].try_extract_tensor::<f32>()?;
        let (_, h) = result["stateN"].try_extract_tensor::<f32>()?;
        ensure!(
            h.len() == 256 && p.len() == 1,
            "Silero output schema changed"
        );
        state.hidden.copy_from_slice(h);
        state.context.copy_from_slice(&audio[448..]);
        Ok(p[0])
    }
}
#[cfg(test)]
mod silero_parity {
    use super::*;
    /// Native and ONNX Runtime Silero over real fixture speech with carried state:
    /// probabilities within 2e-5 and no start/continue (0.4/0.35) decision flips.
    #[test]
    fn native_matches_onnx_on_fixture_streams() -> Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let repo_root = std::env::var_os("HEIMDALL_REPO_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("../.."));
        let model = repo_root.join("models/silero/silero_vad.onnx");
        let (mut native, mut reference) = (Silero::load(&model)?, OrtSilero::load(&model)?);
        for clip in ["en-1", "en-2", "pl-1", "pl-2", "mixed", "continuous"] {
            let audio = crate::file::read_wav(&root.join(format!("tests/fixtures/{clip}.wav")))?;
            let (mut a, mut b) = (VadState::default(), VadState::default());
            for block in audio.as_chunks::<512>().0 {
                let (p, q) = (
                    native.probability(block, &mut a)?,
                    reference.probability(block, &mut b)?,
                );
                assert!((p - q).abs() < 2e-5, "{clip}: {p} vs {q}");
                assert!(
                    [0.35, 0.4].iter().all(|t| (p >= *t) == (q >= *t)),
                    "{clip} flip"
                );
            }
            assert!(a
                .hidden
                .iter()
                .zip(&b.hidden)
                .all(|(x, y)| (x - y).abs() < 1e-3));
        }
        Ok(())
    }
}
struct SmartTurnModel {
    session: Option<Session>,
    #[cfg(target_os = "macos")]
    metal: Option<crate::metal::MetalTurn>,
    features: WhisperFeatures,
}
impl SmartTurnModel {
    pub fn load_backend(path: &Path, backend: &str) -> Result<Self> {
        ensure!(
            matches!(backend, "cpu" | "metal"),
            "Unknown turn backend {backend}"
        );
        #[cfg(not(target_os = "macos"))]
        ensure!(backend == "cpu", "Metal requires macOS");
        Ok(Self {
            session: if backend == "cpu" {
                Some(turn_session(path)?)
            } else {
                None
            },
            #[cfg(target_os = "macos")]
            metal: if backend == "metal" {
                Some(crate::metal::MetalTurn::load(path)?)
            } else {
                None
            },
            features: WhisperFeatures::default(),
        })
    }
    pub fn probability(&mut self, audio: &[f32]) -> Result<f32> {
        let input = self.features.extract(audio);
        #[cfg(target_os = "macos")]
        if let Some(gpu) = &mut self.metal {
            return gpu.probability(&input);
        }
        let result = self
            .session
            .as_mut()
            .expect("selected CPU turn backend")
            .run(ort::inputs!["input_features"=>Tensor::from_array(([1,80,800],input))?])?;
        let (_, p) = result[0].try_extract_tensor::<f32>()?;
        ensure!(
            p.len() == 1 && p[0].is_finite() && (0.0..=1.0).contains(&p[0]),
            "Invalid Smart Turn probability"
        );
        Ok(p[0]) // Already sigmoid; no second sigmoid.
    }
}

/// A turn prediction is replayed from immutable audio after a GPU fault.
pub struct SmartTurn {
    state: crate::gpu_recovery::Recovery<SmartTurnModel>,
    path: std::path::PathBuf,
}
impl SmartTurn {
    pub fn load(path: &Path) -> Result<Self> {
        let backend = std::env::var("HEIMDALL_SMART_TURN_BACKEND").unwrap_or_else(|_| "cpu".into());
        Self::load_backend(path, &backend)
    }
    pub fn load_backend(path: &Path, backend: &str) -> Result<Self> {
        ensure!(
            matches!(backend, "cpu" | "metal"),
            "Unknown turn backend {backend}"
        );
        #[cfg(not(target_os = "macos"))]
        ensure!(backend == "cpu", "Metal requires macOS");
        if backend == "metal" {
            // Missing Metal data is a setup failure, not a GPU fault: it gets no CPU fallback that retries the GPU
            // every 30 s under a "GPU error" status. Reload names it; the first load picks CPU (engine.rs).
            for asset in [path.with_extension("metal.json"), path.with_extension("metal.bin")] {
                ensure!(asset.is_file(), "Smart Turn Metal data missing: {}", asset.display());
            }
        }
        Ok(Self {
            state: crate::gpu_recovery::Recovery::load(backend == "metal", |gpu| {
                SmartTurnModel::load_backend(path, if gpu { "metal" } else { "cpu" })
            })?,
            path: path.to_owned(),
        })
    }
    pub fn backend(&self) -> &'static str {
        if self.state.is_gpu() {
            "metal"
        } else {
            "cpu"
        }
    }
    pub fn probability(&mut self, audio: &[f32]) -> Result<f32> {
        ensure!(audio.iter().all(|v| v.is_finite()), "Non-finite turn audio");
        self.state.run(
            |gpu| SmartTurnModel::load_backend(&self.path, if gpu { "metal" } else { "cpu" }),
            |model| model.probability(audio),
        )
    }
}

#[cfg(all(test, target_os = "macos"))]
mod fault_model_tests {
    use super::*;
    #[test]
    #[ignore = "requires tuned offline turn Metal assets"]
    fn gpu_fault_turn_recreates_falls_back_and_restores() -> Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let path = root.join("../../models/smart-turn/toby-turn.onnx");
        let audio = crate::file::read_wav(&root.join("tests/fixtures/en-2.wav"))?;
        let mut model = SmartTurn::load_backend(&path, "metal")?;
        let expected = model.probability(&audio)?;
        crate::gpu_recovery::inject(1);
        assert_eq!(model.probability(&audio)?, expected);
        assert!(model.state.is_gpu());
        crate::gpu_recovery::inject(2);
        let actual = model.probability(&audio)?;
        assert!(!model.state.is_gpu());
        let mut cpu = SmartTurn::load_backend(&path, "cpu")?;
        assert_eq!(actual, cpu.probability(&audio)?);
        assert_eq!(model.probability(&audio)?, actual);
        model.state.retry_now();
        assert_eq!(model.probability(&audio)?, expected);
        assert!(model.state.is_gpu());
        Ok(())
    }
}

#[cfg(all(test, target_os = "macos"))]
mod missing_metal_tests {
    use super::*;
    /// CAP-5 (cleanup 14 Nov): the stock CPU turn model has no Metal data. Asking for Metal used to load CPU under a
    /// "GPU error" fallback status and rebuild the model every 30 s; it is now a named load failure.
    #[test]
    fn missing_metal_turn_data_is_a_named_failure_not_a_gpu_fallback() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models/smart-turn/smart-turn-v3.2-cpu.onnx");
        if !path.is_file() {
            eprintln!("skipped: stock Smart Turn model missing");
            return;
        }
        assert!(!path.with_extension("metal.json").exists());
        let error = SmartTurn::load_backend(&path, "metal").err().expect("Metal without its data must fail");
        assert!(format!("{error:#}").contains("Metal data missing"), "{error:#}");
        assert_eq!(crate::gpu_recovery::gpu_status(), None, "no GPU fallback is reported");
    }

    #[test]
    fn silero_startup_selftest_passes_and_forced_failure_errors() -> Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let repo_root = std::env::var_os("HEIMDALL_REPO_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("../.."));
        let model = repo_root.join("models/silero/silero_vad.onnx");
        if !model.is_file() {
            eprintln!("skipped: Silero model missing at {}", model.display());
            return Ok(());
        }
        std::env::set_var("HEIMDALL_SILERO_SELFTEST", "force");
        let mut vad = Silero::load(&model)?;
        let mut st = VadState::default();
        let p = vad.probability(&[0.0; 512], &mut st)?;
        assert!(p.is_finite() && (0.0..=1.0).contains(&p));

        std::env::set_var("HEIMDALL_SILERO_SELFTEST", "fail");
        let err = Silero::load(&model).err().expect("forced Silero self-test failure must error");
        assert!(format!("{err:#}").contains("Silero VAD startup self-test failed"), "{err:#}");
        std::env::remove_var("HEIMDALL_SILERO_SELFTEST");
        Ok(())
    }

    #[test]
    fn smartturn_m1_m2_and_selftest_failure_fall_back_gracefully_with_parity() -> Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let repo_root = std::env::var_os("HEIMDALL_REPO_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("../.."));
        let path = repo_root.join("models/smart-turn/toby-turn.onnx");
        if !path.is_file() || !path.with_extension("metal.json").is_file() {
            eprintln!("skipped: tuned SmartTurn assets missing at {}", path.display());
            return Ok(());
        }

        // 1. M5/Apple10 Metal fast path with startup self-test forced fresh.
        std::env::set_var("HEIMDALL_SMART_TURN_HARDWARE_TIER", "m5");
        std::env::set_var("HEIMDALL_SMART_TURN_SELFTEST", "force");
        let mut metal = SmartTurn::load_backend(&path, "metal")?;
        assert_eq!(metal.backend(), "metal");
        assert_eq!(crate::gpu_recovery::gpu_status(), None);

        // 2. 4-thread ORT CPU baseline/fallback.
        let mut cpu = SmartTurn::load_backend(&path, "cpu")?;
        assert_eq!(cpu.backend(), "cpu");

        // 3. Exact probability parity across all 6 real speech fixtures.
        let mut max_delta = 0.0_f32;
        for clip in ["en-1", "en-2", "pl-1", "pl-2", "mixed", "continuous"] {
            let audio = crate::file::read_wav(&root.join(format!("tests/fixtures/{clip}.wav")))?;
            let pm = metal.probability(&audio)?;
            let pc = cpu.probability(&audio)?;
            let delta = (pm - pc).abs();
            max_delta = max_delta.max(delta);
            assert!(
                delta < 0.005,
                "{clip}: Metal {pm} vs CPU {pc} (delta {delta})"
            );
        }
        eprintln!("SmartTurn Metal vs 4t CPU max |dp| across 6 fixtures = {max_delta:.6}");

        // 4. Simulated M1/M2 (Apple7/Apple8): falls back to 4t CPU, clears wants_gpu, zero 30s retry, zero banner.
        std::env::set_var("HEIMDALL_SMART_TURN_HARDWARE_TIER", "m1m2");
        std::env::remove_var("HEIMDALL_SMART_TURN_SELFTEST");
        let mut m1m2 = SmartTurn::load_backend(&path, "metal")?;
        assert_eq!(m1m2.backend(), "cpu");
        assert_eq!(crate::gpu_recovery::gpu_status(), None, "no GPU-error banner on M1/M2 fallback");
        let en2 = crate::file::read_wav(&root.join("tests/fixtures/en-2.wav"))?;
        let p_cpu = cpu.probability(&en2)?;
        m1m2.state.retry_now();
        let p_m1m2 = m1m2.probability(&en2)?;
        assert_eq!(p_m1m2, p_cpu, "M1/M2 fallback must match 4t CPU exactly");
        assert_eq!(m1m2.backend(), "cpu", "retry_now must never attempt GPU reload after M1/M2 fallback");
        assert_eq!(crate::gpu_recovery::gpu_status(), None);

        // 5. Forced startup self-test failure: falls back to 4t CPU, zero 30s retry, zero banner.
        std::env::set_var("HEIMDALL_SMART_TURN_HARDWARE_TIER", "m5");
        std::env::set_var("HEIMDALL_SMART_TURN_SELFTEST", "fail");
        let mut failed_st = SmartTurn::load_backend(&path, "metal")?;
        assert_eq!(failed_st.backend(), "cpu");
        assert_eq!(crate::gpu_recovery::gpu_status(), None, "no GPU-error banner on self-test fallback");
        failed_st.state.retry_now();
        let p_failed = failed_st.probability(&en2)?;
        assert_eq!(p_failed, p_cpu);
        assert_eq!(failed_st.backend(), "cpu", "retry_now must never attempt GPU reload after self-test fallback");
        assert_eq!(crate::gpu_recovery::gpu_status(), None);

        std::env::remove_var("HEIMDALL_SMART_TURN_HARDWARE_TIER");
        std::env::remove_var("HEIMDALL_SMART_TURN_SELFTEST");
        Ok(())
    }
}
