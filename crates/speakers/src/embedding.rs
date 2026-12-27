use anyhow::{Result, ensure};
use ort::{
    session::{RunOptions, Session, builder::GraphOptimizationLevel},
    value::Tensor,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

pub const DIMENSION: usize = 192;
pub const SAMPLE_RATE: usize = 16000;
pub const MIN_SAMPLES: usize = 2 * SAMPLE_RATE;
pub const WINDOW_SAMPLES: usize = 6 * SAMPLE_RATE;
pub const MODEL_ID: &str =
    "redimnet2-b6-vb2+vox2-lm:d960e9f713eaba712f44498e82221b6fc12fcd7eaacd367c9eac45d3a6ce59ec";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EncoderBackend {
    /// Tuned multi-threaded ORT CPU with dynamic arena + per-run arena shrinkage
    /// (no static memory pattern, avoiding ORT's ~160 MB static arena bloat).
    FastCpu,
    /// Conservative 1-thread ORT CPU compatibility fallback (identical to legacy baseline).
    CompatCpu,
}

impl EncoderBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FastCpu => "cpu-fast",
            Self::CompatCpu => "cpu-compat",
        }
    }
}

static REDIMNET_VERIFIED_BACKEND: OnceLock<Mutex<HashMap<PathBuf, EncoderBackend>>> =
    OnceLock::new();

fn default_fast_threads() -> usize {
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    if cpus >= 12 {
        6
    } else if cpus >= 8 {
        4
    } else {
        2
    }
}

fn fast_intra_threads() -> usize {
    std::env::var("HEIMDALL_REDIMNET_THREADS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| (1..=16).contains(&n))
        .unwrap_or_else(default_fast_threads)
}

fn env_bool(name: &str, default: bool) -> bool {
    std::env::var(name)
        .ok()
        .map(|v| !matches!(v.as_str(), "0" | "false" | "FALSE" | "no" | "NO"))
        .unwrap_or(default)
}

fn requested_backend() -> Option<EncoderBackend> {
    let raw = std::env::var("HEIMDALL_REDIMNET_BACKEND").ok()?;
    if raw.eq_ignore_ascii_case("compat") || raw.eq_ignore_ascii_case("cpu-compat") {
        Some(EncoderBackend::CompatCpu)
    } else if raw.eq_ignore_ascii_case("fast") || raw.eq_ignore_ascii_case("cpu-fast") {
        Some(EncoderBackend::FastCpu)
    } else {
        None
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Embedding(Vec<f32>);
impl Embedding {
    pub fn new(mut values: Vec<f32>) -> Result<Self> {
        ensure!(
            values.len() == DIMENSION && values.iter().all(|v| v.is_finite()),
            "invalid speaker embedding"
        );
        let norm = values.iter().map(|v| v * v).sum::<f32>().sqrt();
        ensure!(norm.is_finite() && norm > 0., "zero speaker embedding");
        for v in &mut values {
            *v /= norm;
        }
        Ok(Self(values))
    }
    pub fn values(&self) -> &[f32] {
        &self.0
    }
    pub fn cosine(&self, other: &Self) -> f32 {
        self.0
            .iter()
            .zip(&other.0)
            .map(|(a, b)| a * b)
            .sum::<f32>()
            .clamp(-1., 1.)
    }
    /// Two supporting samples from one enrollment bank. A lone high match
    /// leaves the identity undecided, never a confident rejection. A single
    /// explicit setup anchor is authoritative until more samples exist.
    pub fn supported_cosine(&self, bank: &[Self], doubt: f32) -> Option<f32> {
        let mut first = f32::NEG_INFINITY;
        let mut second = first;
        for sample in bank {
            let score = self.cosine(sample);
            if score >= first {
                second = first;
                first = score;
            } else {
                second = second.max(score);
            }
        }
        match bank.len() {
            0 => None,
            1 => Some(first),
            _ => Some(second.max(first.min(doubt))),
        }
    }

    /// Keep a pair for each acoustic mode. Remove the sample with the
    /// closest *two* neighbours, oldest first on ties. Protect device seeds.
    pub fn prune_redundant(bank: &mut Vec<Self>, protected: usize) {
        let mut victim = None;
        let mut best = f32::NEG_INFINITY;
        for (i, sample) in bank.iter().enumerate().skip(protected) {
            let mut first = f32::NEG_INFINITY;
            let mut second = first;
            for (j, other) in bank.iter().enumerate() {
                if i == j {
                    continue;
                }
                let score = sample.cosine(other);
                second = second.max(first.min(score));
                first = first.max(score);
            }
            if second > best {
                best = second;
                victim = Some(i);
            }
        }
        if let Some(i) = victim {
            bank.remove(i);
        }
    }
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.0.len() == DIMENSION && self.0.iter().all(|v| v.is_finite()),
            "invalid stored embedding"
        );
        let norm = self.0.iter().map(|v| v * v).sum::<f32>();
        ensure!(
            (norm - 1.).abs() < 0.001,
            "stored embedding is not unit-normalized"
        );
        Ok(())
    }
}
pub trait VoiceEncoder {
    fn embed(&mut self, clean_pcm_16k: &[f32]) -> Result<Embedding>;
}
pub struct ReDimNet {
    session: Session,
    backend: EncoderBackend,
    shrink_arena: bool,
}
impl ReDimNet {
    pub fn backend(&self) -> &'static str {
        self.backend.as_str()
    }
    /// Sliding-window experiment: repeat short speech to the pinned six-second input.
    /// This does not carry the measured six-second identity calibration guarantee.
    pub fn embed_short(&mut self, audio: &[f32]) -> Result<Embedding> {
        ensure!(
            audio.len() >= SAMPLE_RATE / 2 && audio.iter().all(|v| v.is_finite()),
            "need half a second of finite PCM"
        );
        let input: Vec<_> = (0..WINDOW_SAMPLES)
            .map(|i| audio[i % audio.len()])
            .collect();
        self.infer(input)
    }
    fn infer(&mut self, input: Vec<f32>) -> Result<Embedding> {
        let tensor = Tensor::from_array(([1, WINDOW_SAMPLES], input))?;
        let mut run_opts = if self.shrink_arena {
            let mut opts = RunOptions::new()?;
            let _ = opts.set("memory.enable_memory_arena_shrinkage", "cpu:0");
            Some(opts)
        } else {
            None
        };
        let output = if let Some(opts) = run_opts.as_mut() {
            self.session
                .run_with_options(ort::inputs!["audio" => tensor], opts)?
        } else {
            self.session.run(ort::inputs!["audio" => tensor])?
        };
        let (_, values) = output["embedding"].try_extract_tensor::<f32>()?;
        Embedding::new(values.to_vec())
    }
    pub fn load(path: &Path) -> Result<Self> {
        crate::artifacts::verify(
            path,
            51223453,
            "d960e9f713eaba712f44498e82221b6fc12fcd7eaacd367c9eac45d3a6ce59ec",
        )?;
        let selftest_mode = std::env::var("HEIMDALL_REDIMNET_SELFTEST").unwrap_or_default();
        let force_test = selftest_mode.eq_ignore_ascii_case("force")
            || selftest_mode.eq_ignore_ascii_case("fail")
            || selftest_mode.eq_ignore_ascii_case("fail-fast");
        let explicit = requested_backend();
        let cache = REDIMNET_VERIFIED_BACKEND.get_or_init(|| Mutex::new(HashMap::new()));
        let key = path.to_path_buf();

        if let Some(backend) = explicit {
            let mut enc = Self::load_backend(path, backend)?;
            enc.run_startup_self_test(&selftest_mode)?;
            return Ok(enc);
        }

        if !force_test {
            if let Some(&cached) = cache.lock().unwrap().get(&key) {
                return Self::load_backend(path, cached);
            }
        }

        match Self::load_backend(path, EncoderBackend::FastCpu).and_then(|mut enc| {
            enc.run_startup_self_test(&selftest_mode)?;
            Ok(enc)
        }) {
            Ok(enc) => {
                if !force_test {
                    cache.lock().unwrap().insert(key, EncoderBackend::FastCpu);
                }
                Ok(enc)
            }
            Err(_fast_err) => {
                // Automatic single-step downgrade to conservative 1-thread compatibility path.
                let mut compat = Self::load_backend(path, EncoderBackend::CompatCpu)?;
                compat.run_startup_self_test(&selftest_mode)?;
                if !force_test {
                    cache.lock().unwrap().insert(key, EncoderBackend::CompatCpu);
                }
                Ok(compat)
            }
        }
    }
    fn load_backend(path: &Path, backend: EncoderBackend) -> Result<Self> {
        let (threads, arena, mem_pattern, shrink_arena) = match backend {
            EncoderBackend::FastCpu => {
                let arena = env_bool("HEIMDALL_REDIMNET_ARENA", true);
                let mem_pattern = env_bool("HEIMDALL_REDIMNET_MEM_PATTERN", false);
                let shrink = arena && env_bool("HEIMDALL_REDIMNET_SHRINK", true);
                (fast_intra_threads(), arena, mem_pattern, shrink)
            }
            EncoderBackend::CompatCpu => (1, false, false, false),
        };
        let session = Self::session(path, threads, arena, mem_pattern)?;
        Ok(Self {
            session,
            backend,
            shrink_arena,
        })
    }
    fn run_startup_self_test(&mut self, mode: &str) -> Result<()> {
        if mode.eq_ignore_ascii_case("fail") {
            anyhow::bail!("ReDimNet2B6 startup self-test failed (forced)");
        }
        if self.backend == EncoderBackend::FastCpu && mode.eq_ignore_ascii_case("fail-fast") {
            anyhow::bail!("ReDimNet2B6 fast-path startup self-test failed (forced)");
        }
        // Deterministic 0.5 s speech-band synthetic probe repeated to 6 s via embed_short.
        let probe: Vec<f32> = (0..(SAMPLE_RATE / 2))
            .map(|i| {
                let t = i as f32 / SAMPLE_RATE as f32;
                0.08 * (2.0 * std::f32::consts::PI * 220.0 * t).sin()
                    + 0.04 * (2.0 * std::f32::consts::PI * 660.0 * t).sin()
            })
            .collect();
        let emb = self.embed_short(&probe)?;
        emb.validate()?;
        Ok(())
    }
    fn session(
        path: &Path,
        intra_threads: usize,
        arena: bool,
        mem_pattern: bool,
    ) -> Result<Session> {
        Ok(Session::builder()?
            .with_intra_threads(intra_threads)
            .map_err(|e| anyhow::anyhow!(e.to_string()))?
            .with_inter_threads(1)
            .map_err(|e| anyhow::anyhow!(e.to_string()))?
            .with_intra_op_spinning(false)
            .map_err(|e| anyhow::anyhow!(e.to_string()))?
            .with_inter_op_spinning(false)
            .map_err(|e| anyhow::anyhow!(e.to_string()))?
            .with_parallel_execution(false)
            .map_err(|e| anyhow::anyhow!(e.to_string()))?
            .with_no_environment_execution_providers()
            .map_err(|e| anyhow::anyhow!(e.to_string()))?
            .with_execution_providers([ort::ep::CPU::default()
                .with_arena_allocator(arena)
                .build()])
            .map_err(|e| anyhow::anyhow!(e.to_string()))?
            .with_memory_pattern(mem_pattern)
            .map_err(|e| anyhow::anyhow!(e.to_string()))?
            .with_config_entry("session.set_denormal_as_zero", "1")
            .map_err(|e| anyhow::anyhow!(e.to_string()))?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| anyhow::anyhow!(e.to_string()))?
            .commit_from_file(path)?)
    }
}
/// Match the pinned export: repeat 2–6 s clean speech; center crop >6 s. Never concatenate voices.
pub fn model_window(audio: &[f32]) -> Result<Vec<f32>> {
    ensure!(
        audio.len() >= MIN_SAMPLES && audio.iter().all(|v| v.is_finite()),
        "need at least two seconds of finite clean PCM"
    );
    if audio.len() >= WINDOW_SAMPLES {
        let start = (audio.len() - WINDOW_SAMPLES) / 2;
        return Ok(audio[start..start + WINDOW_SAMPLES].to_vec());
    }
    Ok((0..WINDOW_SAMPLES)
        .map(|i| audio[i % audio.len()])
        .collect())
}
impl VoiceEncoder for ReDimNet {
    fn embed(&mut self, audio: &[f32]) -> Result<Embedding> {
        let input = model_window(audio)?;
        self.infer(input)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_stray_match_is_doubt_not_identity() {
        let axis = |i| {
            let mut values = vec![0.; DIMENSION];
            values[i] = 1.;
            Embedding::new(values).unwrap()
        };
        let query = axis(0);
        assert_eq!(query.supported_cosine(&[], 0.4), None);
        assert_eq!(query.supported_cosine(&[axis(0)], 0.4), Some(1.));
        assert_eq!(query.supported_cosine(&[axis(0), axis(1), axis(2)], 0.4), Some(0.4));
        assert_eq!(query.supported_cosine(&[axis(1), axis(2)], 0.4), Some(0.));
        assert_eq!(query.supported_cosine(&[axis(0), axis(1), axis(0)], 0.4), Some(1.));
    }

    #[test]
    fn window_contract() {
        assert!(model_window(&vec![1.; MIN_SAMPLES - 1]).is_err());
        let a: Vec<_> = (0..MIN_SAMPLES).map(|v| v as f32).collect();
        let w = model_window(&a).unwrap();
        assert_eq!(w.len(), WINDOW_SAMPLES);
        assert_eq!(w[MIN_SAMPLES], 0.);
        let a: Vec<_> = (0..WINDOW_SAMPLES + 10).map(|v| v as f32).collect();
        assert_eq!(model_window(&a).unwrap()[0], 5.);
        assert!(Embedding::new(vec![0.; DIMENSION]).is_err());
    }

    fn repo_root() -> PathBuf {
        std::env::var_os("HEIMDALL_REPO_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."))
    }

    #[test]
    fn redimnet_selftest_and_forced_fallback_parity() -> Result<()> {
        static TEST_LOCK: Mutex<()> = Mutex::new(());
        let _guard = TEST_LOCK.lock().unwrap();
        let model = repo_root().join("models/speakers/ReDimNet2B6.onnx");
        if !model.is_file() {
            eprintln!("skipped: ReDimNet2B6.onnx missing at {}", model.display());
            return Ok(());
        }
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../listen/tests/fixtures");
        let mut r = hound::WavReader::open(fixtures.join("en-2.wav"))?;
        let pcm: Vec<f32> = r.samples::<i16>().map(|s| s.unwrap() as f32 / 32768.0).collect();

        // 1. Fast path with forced fresh startup self-test.
        unsafe {
            std::env::remove_var("HEIMDALL_REDIMNET_BACKEND");
            std::env::set_var("HEIMDALL_REDIMNET_SELFTEST", "force");
        }
        let mut fast = ReDimNet::load(&model)?;
        assert_eq!(fast.backend(), "cpu-fast");
        let e_fast = fast.embed(&pcm)?;

        // 2. Forced fast-path self-test failure downgrades cleanly to cpu-compat with zero crash.
        unsafe {
            std::env::set_var("HEIMDALL_REDIMNET_SELFTEST", "fail-fast");
        }
        let mut fallback = ReDimNet::load(&model)?;
        assert_eq!(fallback.backend(), "cpu-compat");
        let e_compat = fallback.embed(&pcm)?;
        let cos = e_fast.cosine(&e_compat);
        assert!(
            cos >= 0.9999,
            "ReDimNet fast vs compat cosine drift: {cos}"
        );

        // 3. Forced total self-test failure returns a clean error.
        unsafe {
            std::env::set_var("HEIMDALL_REDIMNET_SELFTEST", "fail");
        }
        let err = ReDimNet::load(&model)
            .err()
            .expect("forced total self-test failure must error");
        assert!(
            format!("{err:#}").contains("ReDimNet2B6 startup self-test failed"),
            "{err:#}"
        );
        unsafe {
            std::env::remove_var("HEIMDALL_REDIMNET_SELFTEST");
            std::env::remove_var("HEIMDALL_REDIMNET_BACKEND");
        }
        Ok(())
    }

    #[test]
    #[ignore = "single-arm release benchmark for ReDimNet2B6"]
    fn bench_redimnet_arm() -> Result<()> {
        let model = repo_root().join("models/speakers/ReDimNet2B6.onnx");
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../listen/tests/fixtures");
        let mut clips: Vec<(String, Vec<f32>)> = vec![];
        for name in ["en-1.wav", "en-2.wav", "pl-1.wav", "pl-2.wav", "mixed.wav"] {
            let mut r = hound::WavReader::open(fixtures.join(name))?;
            let pcm: Vec<f32> = r.samples::<i16>().map(|s| s.unwrap() as f32 / 32768.0).collect();
            clips.push((name.into(), pcm));
        }
        let t_load = std::time::Instant::now();
        let mut enc = ReDimNet::load(&model)?;
        let load_ms = t_load.elapsed().as_secs_f64() * 1000.0;
        let _ = enc.embed(&clips[0].1)?; // warmup
        let mut times = vec![];
        let mut embs: Vec<Vec<f32>> = vec![];
        for _ in 0..3 {
            for (_, pcm) in &clips {
                let t0 = std::time::Instant::now();
                let e = enc.embed(pcm)?;
                times.push(t0.elapsed().as_secs_f64() * 1000.0);
                if embs.len() < clips.len() {
                    embs.push(e.values().to_vec());
                }
            }
        }
        times.sort_by(f64::total_cmp);
        let p50 = times[times.len() / 2];
        let p95 = times[(times.len() * 95 / 100).min(times.len() - 1)];
        if let Ok(dump) = std::env::var("BENCH_DUMP_JSON") {
            std::fs::write(dump, serde_json::to_vec(&embs)?)?;
        }
        eprintln!(
            "BENCH_REDIMNET backend={} load_ms={:.2} p50_ms={:.2} p95_ms={:.2}",
            enc.backend(),
            load_ms,
            p50,
            p95
        );
        Ok(())
    }

    #[test]
    #[ignore = "runs real ReDimNet2B6.onnx model benchmark & parity check"]
    fn redimnet_threading_and_binary_ipc_parity_bench() {
        let model = repo_root().join("models/speakers/ReDimNet2B6.onnx");
        assert!(model.exists(), "missing ReDimNet2B6.onnx");
        let fixtures_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../listen/tests/fixtures");
        let mut clips: Vec<(String, Vec<f32>)> = vec![];
        for name in ["en-1.wav", "en-2.wav", "pl-1.wav", "pl-2.wav", "mixed.wav"] {
            let mut r = hound::WavReader::open(fixtures_dir.join(name)).unwrap();
            let pcm: Vec<f32> = r.samples::<i16>().map(|s| s.unwrap() as f32 / 32768.0).collect();
            clips.push((name.into(), pcm));
        }

        // Baseline: 1 thread, arena=0
        unsafe {
            std::env::set_var("HEIMDALL_REDIMNET_THREADS", "1");
            std::env::set_var("HEIMDALL_REDIMNET_ARENA", "0");
        }
        let mut base_enc = ReDimNet::load(&model).unwrap();
        let _ = base_enc.embed(&clips[0].1).unwrap(); // warmup
        let mut base_embs = vec![];
        let mut base_ms = vec![];
        for (_, pcm) in &clips {
            let t0 = std::time::Instant::now();
            let e = base_enc.embed(pcm).unwrap();
            base_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
            base_embs.push(e);
        }
        drop(base_enc);

        // Optimized: 4 threads, arena=1
        unsafe {
            std::env::set_var("HEIMDALL_REDIMNET_THREADS", "4");
            std::env::set_var("HEIMDALL_REDIMNET_ARENA", "1");
        }
        let mut opt_enc = ReDimNet::load(&model).unwrap();
        let _ = opt_enc.embed(&clips[0].1).unwrap(); // warmup
        let mut opt_ms = vec![];
        let mut min_cos = 1.0f32;
        for ((name, pcm), base_e) in clips.iter().zip(&base_embs) {
            let t0 = std::time::Instant::now();
            let e = opt_enc.embed(pcm).unwrap();
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            let cos = base_e.cosine(&e);
            min_cos = min_cos.min(cos);
            opt_ms.push(ms);
            eprintln!("ReDimNet {name}: cos={cos:.7} (opt={ms:.1}ms)");
        }
        drop(opt_enc);

        // Compare JSON vs binary serialization speed for 96,000 floats
        let pcm96: Vec<f32> = (0..WINDOW_SAMPLES).map(|i| (i as f32 * 0.001).sin()).collect();
        let t_json = std::time::Instant::now();
        let j = serde_json::to_vec(&pcm96).unwrap();
        let _back: Vec<f32> = serde_json::from_slice(&j).unwrap();
        let json_ms = t_json.elapsed().as_secs_f64() * 1000.0;

        let t_bin = std::time::Instant::now();
        let mut raw = Vec::with_capacity(pcm96.len() * 4);
        for &v in &pcm96 { raw.extend_from_slice(&v.to_le_bytes()); }
        let _back2: Vec<f32> = raw.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
        let bin_ms = t_bin.elapsed().as_secs_f64() * 1000.0;

        base_ms.sort_by(f64::total_cmp);
        opt_ms.sort_by(f64::total_cmp);
        eprintln!(
            "SUMMARY ReDimNet: baseline p50={:.1}ms mean={:.1}ms | optimized(4t+arena) p50={:.1}ms mean={:.1}ms | min_cos={:.7} | IPC 96k f32: json={:.2}ms ({} B) -> bin={:.2}ms ({} B)",
            base_ms[base_ms.len() / 2],
            base_ms.iter().sum::<f64>() / base_ms.len() as f64,
            opt_ms[opt_ms.len() / 2],
            opt_ms.iter().sum::<f64>() / opt_ms.len() as f64,
            min_cos,
            json_ms,
            j.len(),
            bin_ms,
            raw.len(),
        );
        assert!(min_cos >= 0.99999, "ReDimNet cosine drift detected: {min_cos}");
    }
}
