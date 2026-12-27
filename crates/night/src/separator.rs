use anyhow::{ensure, Result};
use ort::{
    session::{builder::GraphOptimizationLevel, RunOptions, Session},
    value::Tensor,
};
use std::{
    collections::HashMap,
    io::Read,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};
pub const MODEL_ID: &str =
    "ipsilondev/MossFormer2-SS-16K-ONNX@abd8b1268dfded6b0e972ddae4c2dd6a3faf4f8a";
pub const MODEL_SHA256: &str = "1776c854784a2400feb7582ac4e9f922073cd706cb4fd216c98abad937d642b1";
pub const MAX_SAMPLES: usize = 8 * 16000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeparatorBackend {
    /// Tuned multi-threaded ORT CPU with dynamic arena + per-run arena shrinkage
    /// (no static memory pattern, avoiding ORT's ~224 MB static arena bloat; never
    /// enables ORT CoreML EP which crashes on MossFormer2's MatMulInteger ops).
    FastCpu,
    /// Conservative 2-thread ORT CPU compatibility fallback (identical to legacy baseline).
    CompatCpu,
}

impl SeparatorBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FastCpu => "cpu-fast",
            Self::CompatCpu => "cpu-compat",
        }
    }
}

static SEPARATOR_VERIFIED_BACKEND: OnceLock<Mutex<HashMap<PathBuf, SeparatorBackend>>> =
    OnceLock::new();

fn default_fast_threads() -> usize {
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    if cpus >= 12 {
        8
    } else if cpus >= 8 {
        4
    } else {
        2
    }
}

fn fast_intra_threads() -> usize {
    std::env::var("HEIMDALL_SEPARATOR_THREADS")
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

fn requested_backend() -> Option<SeparatorBackend> {
    let raw = std::env::var("HEIMDALL_SEPARATOR_BACKEND").ok()?;
    if raw.eq_ignore_ascii_case("compat") || raw.eq_ignore_ascii_case("cpu-compat") {
        Some(SeparatorBackend::CompatCpu)
    } else if raw.eq_ignore_ascii_case("fast") || raw.eq_ignore_ascii_case("cpu-fast") {
        Some(SeparatorBackend::FastCpu)
    } else {
        None
    }
}

pub struct Separator {
    session: Session,
    backend: SeparatorBackend,
    shrink_arena: bool,
}
pub fn file_hash(path: &Path) -> Result<String> {
    // Reuse archive's hash for bounded files; model is pinned at 90.9 MB.
    ensure!(
        std::fs::metadata(path)?.len() <= 100_000_000,
        "separator file too large"
    );
    let mut bytes = Vec::new();
    std::fs::File::open(path)?.read_to_end(&mut bytes)?;
    Ok(heimdall_archive::hash(&bytes))
}
/// Checks `path` hashes to `expected`, once per helper process: the speech-split helper loads the separator for
/// every request, and re-reading and hashing its 90.9 MB took 0.57-0.76 s a request (test build, 13 Nov). A file
/// whose path, inode, length or modification time changed is hashed again.
fn verify(path: &Path, expected: &str) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    type Key = (std::path::PathBuf, u64, u64, std::time::SystemTime, String);
    static VERIFIED: std::sync::Mutex<Option<Key>> = std::sync::Mutex::new(None);
    let meta = std::fs::metadata(path)?;
    let key = (path.to_path_buf(), meta.ino(), meta.len(), meta.modified()?, expected.to_owned());
    if VERIFIED.lock().unwrap().as_ref() == Some(&key) {
        return Ok(());
    }
    ensure!(file_hash(path)? == expected, "separator checksum mismatch");
    *VERIFIED.lock().unwrap() = Some(key);
    Ok(())
}
impl Separator {
    pub fn backend(&self) -> &'static str {
        self.backend.as_str()
    }
    pub fn load(path: &Path) -> Result<Self> {
        verify(path, MODEL_SHA256)?;
        let selftest_mode = std::env::var("HEIMDALL_SEPARATOR_SELFTEST").unwrap_or_default();
        let force_test = selftest_mode.eq_ignore_ascii_case("force")
            || selftest_mode.eq_ignore_ascii_case("fail")
            || selftest_mode.eq_ignore_ascii_case("fail-fast");
        let explicit = requested_backend();
        let cache = SEPARATOR_VERIFIED_BACKEND.get_or_init(|| Mutex::new(HashMap::new()));
        let key = path.to_path_buf();

        if let Some(backend) = explicit {
            let mut sep = Self::load_backend(path, backend)?;
            sep.run_startup_self_test(&selftest_mode)?;
            return Ok(sep);
        }

        if !force_test {
            if let Some(&cached) = cache.lock().unwrap().get(&key) {
                return Self::load_backend(path, cached);
            }
        }

        match Self::load_backend(path, SeparatorBackend::FastCpu).and_then(|mut sep| {
            sep.run_startup_self_test(&selftest_mode)?;
            Ok(sep)
        }) {
            Ok(sep) => {
                if !force_test {
                    cache.lock().unwrap().insert(key, SeparatorBackend::FastCpu);
                }
                Ok(sep)
            }
            Err(_fast_err) => {
                // Automatic single-step downgrade to conservative 2-thread compatibility path.
                let mut compat = Self::load_backend(path, SeparatorBackend::CompatCpu)?;
                compat.run_startup_self_test(&selftest_mode)?;
                if !force_test {
                    cache
                        .lock()
                        .unwrap()
                        .insert(key, SeparatorBackend::CompatCpu);
                }
                Ok(compat)
            }
        }
    }
    fn load_backend(path: &Path, backend: SeparatorBackend) -> Result<Self> {
        let (threads, arena, mem_pattern, shrink_arena) = match backend {
            SeparatorBackend::FastCpu => {
                let arena = env_bool("HEIMDALL_SEPARATOR_ARENA", true);
                let mem_pattern = env_bool("HEIMDALL_SEPARATOR_MEM_PATTERN", false);
                let shrink = arena && env_bool("HEIMDALL_SEPARATOR_SHRINK", true);
                (fast_intra_threads(), arena, mem_pattern, shrink)
            }
            SeparatorBackend::CompatCpu => (2, false, false, false),
        };
        let session = Session::builder()?
            .with_intra_threads(threads)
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
            .commit_from_file(path)?;
        Ok(Self {
            session,
            backend,
            shrink_arena,
        })
    }
    fn run_startup_self_test(&mut self, mode: &str) -> Result<()> {
        if mode.eq_ignore_ascii_case("fail") {
            anyhow::bail!("MossFormer2 separator startup self-test failed (forced)");
        }
        if self.backend == SeparatorBackend::FastCpu && mode.eq_ignore_ascii_case("fail-fast") {
            anyhow::bail!("MossFormer2 separator fast-path startup self-test failed (forced)");
        }
        // Minimal 0.5 s deterministic two-tone probe; validates both separated tracks.
        let probe: Vec<f32> = (0..8000)
            .map(|i| {
                let t = i as f32 / 16_000.0;
                0.06 * (2.0 * std::f32::consts::PI * 240.0 * t).sin()
                    + 0.06 * (2.0 * std::f32::consts::PI * 520.0 * t).sin()
            })
            .collect();
        let tracks = self.separate(&probe)?;
        ensure!(
            tracks.iter().all(|t| t.len() == probe.len() && t.iter().all(|v| v.is_finite())),
            "MossFormer2 self-test returned invalid tracks"
        );
        Ok(())
    }
    pub fn separate(&mut self, audio: &[f32]) -> Result<[Vec<f32>; 2]> {
        ensure!(
            (8000..=MAX_SAMPLES).contains(&audio.len()) && audio.iter().all(|v| v.is_finite()),
            "separation needs 0.5–8 seconds of finite mono16k PCM"
        );
        // The exported encoder/decoder rounds down to a multiple of eight. Padding
        // belongs inside this model boundary, never in capture or the archived clock.
        let mut padded = audio.to_vec();
        padded.resize(audio.len().div_ceil(8) * 8, 0.);
        let tensor = Tensor::from_array(([1, padded.len()], padded.clone()))?;
        let mut run_opts = if self.shrink_arena {
            let mut opts = RunOptions::new()?;
            let _ = opts.set("memory.enable_memory_arena_shrinkage", "cpu:0");
            Some(opts)
        } else {
            None
        };
        let output = if let Some(opts) = run_opts.as_mut() {
            self.session
                .run_with_options(ort::inputs!["inputs" => tensor], opts)?
        } else {
            self.session.run(ort::inputs!["inputs" => tensor])?
        };
        let mut tracks = [Vec::new(), Vec::new()];
        let rms =
            (audio.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / audio.len() as f64).sqrt();
        for (track, name) in tracks.iter_mut().zip(["spk0", "spk1"]) {
            let (shape, values) = output[name].try_extract_tensor::<f32>()?;
            ensure!(
                shape.as_ref() == [1, padded.len() as i64] && values.iter().all(|v| v.is_finite()),
                "invalid separator output"
            );
            let values = &values[..audio.len()];
            let own = (values.iter().map(|v| (*v as f64).powi(2)).sum::<f64>()
                / values.len() as f64)
                .sqrt();
            // Same RMS renormalization as the pinned export, with exact silence preserved.
            let gain = if own > 1e-12 { rms / own } else { 0. };
            *track = values.iter().map(|v| (*v as f64 * gain) as f32).collect();
            ensure!(
                track.iter().all(|v| v.is_finite()),
                "nonfinite normalized separation"
            );
        }
        Ok(tracks)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_verified_file_is_hashed_again_once_it_changes() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("model.onnx");
        std::fs::write(&path, b"weights").unwrap();
        let expected = super::file_hash(&path).unwrap();
        super::verify(&path, &expected).unwrap();
        super::verify(&path, &expected).unwrap();
        std::fs::write(&path, b"other weights").unwrap();
        assert!(super::verify(&path, &expected).is_err(), "a changed file is checked again");
        assert!(super::verify(&t.path().join("absent"), &expected).is_err());
    }
    #[test]
    fn unaligned_pcm_returns_every_original_sample_on_both_tracks() {
        let repo_root = std::env::var_os("HEIMDALL_REPO_ROOT")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."));
        let path = repo_root.join("models/night/model.int8.onnx");
        if !path.exists() {
            eprintln!("pinned separator missing; native check unavailable");
            return;
        }
        let mut separator = super::Separator::load(&path).unwrap();
        let audio: Vec<_> = (0..8003).map(|i| (i as f32 * 0.17).sin() * 0.1).collect();
        let tracks = separator.separate(&audio).unwrap();
        assert!(tracks
            .iter()
            .all(|t| t.len() == 8003 && t.iter().all(|v| v.is_finite())));
    }

    #[test]
    fn separator_selftest_and_forced_fallback_parity() {
        static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = TEST_LOCK.lock().unwrap();
        let repo_root = std::env::var_os("HEIMDALL_REPO_ROOT")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."));
        let path = repo_root.join("models/night/model.int8.onnx");
        if !path.is_file() {
            eprintln!("skipped: MossFormer2 model missing at {}", path.display());
            return;
        }
        let wav_path = repo_root.join("models/night/public/item1_mix-16k.wav");
        let audio: Vec<f32> = if wav_path.is_file() {
            let mut r = hound::WavReader::open(&wav_path).unwrap();
            r.samples::<i16>()
                .take(16_000)
                .map(|s| s.unwrap() as f32 / 32768.0)
                .collect()
        } else {
            (0..16_000)
                .map(|i| (i as f32 * 0.09).sin() * 0.1 + (i as f32 * 0.21).sin() * 0.08)
                .collect()
        };

        // 1. Fast path with forced fresh startup self-test.
        unsafe {
            std::env::remove_var("HEIMDALL_SEPARATOR_BACKEND");
            std::env::set_var("HEIMDALL_SEPARATOR_SELFTEST", "force");
        }
        let mut fast = super::Separator::load(&path).unwrap();
        assert_eq!(fast.backend(), "cpu-fast");
        let fast_tracks = fast.separate(&audio).unwrap();

        // 2. Forced fast-path self-test failure downgrades cleanly to cpu-compat with zero crash.
        unsafe {
            std::env::set_var("HEIMDALL_SEPARATOR_SELFTEST", "fail-fast");
        }
        let mut compat = super::Separator::load(&path).unwrap();
        assert_eq!(compat.backend(), "cpu-compat");
        let compat_tracks = compat.separate(&audio).unwrap();

        for ch in 0..2 {
            assert_eq!(fast_tracks[ch].len(), compat_tracks[ch].len());
            let max_diff = fast_tracks[ch]
                .iter()
                .zip(&compat_tracks[ch])
                .map(|(a, b)| (a - b).abs())
                .fold(0.0_f32, f32::max);
            assert!(
                max_diff < 1e-4,
                "MossFormer2 fast vs compat track {ch} drift: max_diff={max_diff}"
            );
        }

        // 3. Forced total self-test failure returns a clean error.
        unsafe {
            std::env::set_var("HEIMDALL_SEPARATOR_SELFTEST", "fail");
        }
        let err = super::Separator::load(&path)
            .err()
            .expect("forced total self-test failure must error");
        assert!(
            format!("{err:#}").contains("MossFormer2 separator startup self-test failed"),
            "{err:#}"
        );
        unsafe {
            std::env::remove_var("HEIMDALL_SEPARATOR_SELFTEST");
            std::env::remove_var("HEIMDALL_SEPARATOR_BACKEND");
        }
    }

    #[test]
    #[ignore = "single-arm release benchmark for MossFormer2-SS (4s realistic mix)"]
    fn bench_separator_arm() {
        let repo_root = std::env::var_os("HEIMDALL_REPO_ROOT")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."));
        let path = repo_root.join("models/night/model.int8.onnx");
        let wav_path = repo_root.join("models/night/public/item0_mix-16k.wav");
        let mut r = hound::WavReader::open(&wav_path).unwrap();
        let audio: Vec<f32> = r
            .samples::<i16>()
            .take(4 * 16_000)
            .map(|s| s.unwrap() as f32 / 32768.0)
            .collect();
        let t_load = std::time::Instant::now();
        let mut sep = super::Separator::load(&path).unwrap();
        let load_ms = t_load.elapsed().as_secs_f64() * 1000.0;
        let _ = sep.separate(&audio[..8000]).unwrap(); // warmup
        let mut times = vec![];
        let mut last_tracks = [Vec::new(), Vec::new()];
        for _ in 0..3 {
            let t0 = std::time::Instant::now();
            last_tracks = sep.separate(&audio).unwrap();
            times.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        times.sort_by(f64::total_cmp);
        let p50 = times[times.len() / 2];
        let p95 = times[times.len() - 1];
        if let Ok(dump) = std::env::var("BENCH_DUMP_JSON") {
            std::fs::write(dump, serde_json::to_vec(&last_tracks).unwrap()).unwrap();
        }
        eprintln!(
            "BENCH_SEPARATOR backend={} load_ms={:.2} p50_ms={:.2} p95_ms={:.2}",
            sep.backend(),
            load_ms,
            p50,
            p95
        );
    }
}
