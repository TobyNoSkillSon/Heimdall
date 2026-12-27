use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    ffi::{CStr, CString, c_char, c_void},
    path::{Path, PathBuf},
    ptr::NonNull,
    rc::Rc,
    sync::{Mutex, OnceLock},
};

#[repr(C)]
struct ModelConfig {
    size: usize,
    model_path: *const c_char,
    gpu: i32,
    preset: *const c_char,
    chunk_frames: i32,
    right_context_frames: i32,
    left_context_frames: i32,
    fifo_frames: i32,
    spkcache_frames: i32,
    update_period_frames: i32,
}
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct SpeakerSegment {
    pub start_time: f64,
    pub end_time: f64,
    pub speaker: i32,
}
unsafe extern "C" {
    fn heimdall_diar_drain(stream: *mut c_void, out: *mut SpeakerSegment, capacity: usize, count: *mut usize) -> i32;
    fn nemo_speech_diar_create(config: *const ModelConfig, out: *mut *mut c_void) -> i32;
    fn nemo_speech_diar_destroy(model: *mut c_void);
    fn nemo_speech_diar_num_speakers(model: *const c_void) -> i32;
    fn nemo_speech_diar_seconds_per_frame(model: *const c_void) -> f64;
    fn nemo_speech_diar_stream_open(model: *mut c_void, out: *mut *mut c_void) -> i32;
    fn nemo_speech_diar_stream_push_f32(
        stream: *mut c_void,
        samples: *const f32,
        len: usize,
        sr: i32,
    ) -> i32;
    fn nemo_speech_diar_stream_finish(stream: *mut c_void) -> i32;
    fn nemo_speech_diar_stream_close(stream: *mut c_void);
    fn heimdall_diar_output_revision(stream: *const c_void) -> i64;
    fn heimdall_diar_stable_frames(stream: *const c_void) -> i64;
    fn heimdall_diar_probs_since(stream: *const c_void,since:i64,out:*mut f32,capacity:usize) -> i32;
    fn nemo_speech_diar_frame_count(stream: *const c_void) -> i64;
    fn nemo_speech_diar_frame_probs_start(stream: *const c_void) -> i64;
    fn nemo_speech_diar_segments(
        stream: *const c_void,
        config: *const c_void,
        out: *mut SpeakerSegment,
        capacity: usize,
        count: *mut usize,
    ) -> i32;
    fn nemo_speech_asr_last_error() -> *const c_char;
}
// Metal creates autoreleased command buffers on the Rust-owned worker thread.
// Drain each native invocation, including teardown; a Rust thread has no AppKit pool.
fn native_pool<T>(f: impl FnOnce() -> T) -> T {
    #[cfg(target_os = "macos")]
    {
        objc2::rc::autoreleasepool(|_| f())
    }
    #[cfg(not(target_os = "macos"))]
    {
        f()
    }
}
fn check(code: i32) -> Result<()> {
    if code != 0 {
        let error = unsafe { CStr::from_ptr(nemo_speech_asr_last_error()) }.to_string_lossy();
        if error.contains("HEIMDALL_GPU_FAULT") {
            return Err(crate::gpu_recovery::GpuError(error.into_owned()).into());
        }
        bail!("NeMo diarization error {code}: {error}")
    }
    Ok(())
}
struct Model {
    raw: NonNull<c_void>,
}
impl Drop for Model {
    fn drop(&mut self) {
        unsafe {
            native_pool(|| nemo_speech_diar_destroy(self.raw.as_ptr()));
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiarBackend {
    Metal,
    Cpu,
}

impl DiarBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Metal => "metal",
            Self::Cpu => "cpu",
        }
    }
}

static DIAR_VERIFIED_BACKEND: OnceLock<Mutex<HashMap<PathBuf, DiarBackend>>> = OnceLock::new();

fn requested_diar_backend() -> Option<DiarBackend> {
    let raw = std::env::var("HEIMDALL_DIAR_BACKEND").ok()?;
    if raw.eq_ignore_ascii_case("cpu") {
        Some(DiarBackend::Cpu)
    } else if raw.eq_ignore_ascii_case("metal") || raw.eq_ignore_ascii_case("gpu") {
        Some(DiarBackend::Metal)
    } else {
        None
    }
}

/// Shared native model; deliberately !Send/!Sync, as are its streams. Keep on a dedicated worker.
#[derive(Clone)]
pub struct Diarizer {
    model: Rc<Model>,
    backend: DiarBackend,
    pub speakers: usize,
    pub seconds_per_frame: f64,
}
impl Diarizer {
    pub fn backend(&self) -> &'static str {
        self.backend.as_str()
    }
    /// Native v3 streaming with published ultra-low-latency geometry: 0.32 s latency, 8 tracks, Q8 weights. GPU 0 on macOS; -1 for CPU.
    /// Runs a cached startup self-test; if Metal fails initialization or self-test, downgrades once to CPU (`gpu = -1`)
    /// so `wants_gpu_` is false (zero 30s retry loop and zero permanent GPU-error banner).
    pub fn load(path: &Path, gpu: i32) -> Result<Self> {
        ensure!(
            path.is_file(),
            "missing diarization model: {}",
            path.display()
        );
        crate::artifacts::verify(
            path,
            107012128,
            "08456d9e22cd9a323c0364d98375f3746d6e68507ebb705cd46438c534c7a3a1",
        )?;
        let selftest_mode = std::env::var("HEIMDALL_DIAR_SELFTEST").unwrap_or_default();
        let force_test = selftest_mode.eq_ignore_ascii_case("force")
            || selftest_mode.eq_ignore_ascii_case("fail")
            || selftest_mode.eq_ignore_ascii_case("fail-metal");
        let cache = DIAR_VERIFIED_BACKEND.get_or_init(|| Mutex::new(HashMap::new()));
        let key = path.to_path_buf();

        // Explicit CPU request (`gpu < 0`) or env override bypasses Metal completely.
        let want_metal = match requested_diar_backend() {
            Some(DiarBackend::Cpu) => false,
            Some(DiarBackend::Metal) => true,
            None => gpu >= 0,
        };
        let gpu_idx = if gpu >= 0 { gpu } else { 0 };

        if !want_metal {
            let cpu = Self::load_raw(path, -1)?;
            if force_test || !cache.lock().unwrap().contains_key(&key) {
                cpu.run_startup_self_test(&selftest_mode)?;
            }
            return Ok(cpu);
        }

        if !force_test {
            if let Some(&cached) = cache.lock().unwrap().get(&key) {
                return match cached {
                    DiarBackend::Metal => Self::load_raw(path, gpu_idx),
                    DiarBackend::Cpu => Self::load_raw(path, -1),
                };
            }
        }

        match Self::load_raw(path, gpu_idx).and_then(|diar| {
            diar.run_startup_self_test(&selftest_mode)?;
            Ok(diar)
        }) {
            Ok(diar) => {
                if !force_test {
                    cache.lock().unwrap().insert(key, DiarBackend::Metal);
                }
                Ok(diar)
            }
            Err(_metal_err) => {
                // Single-step permanent downgrade to CPU (gpu = -1 => wants_gpu_ = false, zero 30s retry loop).
                let cpu = Self::load_raw(path, -1)?;
                cpu.run_startup_self_test(&selftest_mode)?;
                if !force_test {
                    cache.lock().unwrap().insert(key, DiarBackend::Cpu);
                }
                Ok(cpu)
            }
        }
    }
    fn load_raw(path: &Path, gpu: i32) -> Result<Self> {
        let name = CString::new(
            path.to_str()
                .ok_or_else(|| anyhow::anyhow!("non-UTF8 model path"))?,
        )?;
        let preset = CString::new("v3-streaming")?;
        let config = ModelConfig {
            size: std::mem::size_of::<ModelConfig>(),
            model_path: name.as_ptr(),
            gpu,
            preset: preset.as_ptr(),
            chunk_frames: 3,
            right_context_frames: 1,
            left_context_frames: 0,
            fifo_frames: 264,
            spkcache_frames: 264,
            update_period_frames: 222,
        };
        let mut raw = std::ptr::null_mut();
        check(native_pool(|| unsafe {
            nemo_speech_diar_create(&config, &mut raw)
        }))?;
        let model = Rc::new(Model {
            raw: NonNull::new(raw).ok_or_else(|| anyhow::anyhow!("null NeMo model"))?,
        });
        let speakers = unsafe { nemo_speech_diar_num_speakers(raw) } as usize;
        let seconds_per_frame = unsafe { nemo_speech_diar_seconds_per_frame(raw) };
        ensure!(
            speakers == 8 && seconds_per_frame > 0.,
            "expected Nemotron 3 eight-track model"
        );
        Ok(Self {
            model,
            backend: if gpu >= 0 {
                DiarBackend::Metal
            } else {
                DiarBackend::Cpu
            },
            speakers,
            seconds_per_frame,
        })
    }
    fn run_startup_self_test(&self, mode: &str) -> Result<()> {
        if mode.eq_ignore_ascii_case("fail") {
            anyhow::bail!("Nemotron-3 diarization startup self-test failed (forced)");
        }
        if self.backend == DiarBackend::Metal && mode.eq_ignore_ascii_case("fail-metal") {
            anyhow::bail!("Nemotron-3 diarization Metal startup self-test failed (forced)");
        }
        // Prevent the synthetic self-test probe from appending to HEIMDALL_DIAR_FEATURE_DUMP.
        struct EnvGuard(Option<std::ffi::OsString>);
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                if let Some(val) = self.0.take() {
                    unsafe { std::env::set_var("HEIMDALL_DIAR_FEATURE_DUMP", val) };
                }
            }
        }
        let _dump_guard = EnvGuard(std::env::var_os("HEIMDALL_DIAR_FEATURE_DUMP"));
        if _dump_guard.0.is_some() {
            unsafe { std::env::remove_var("HEIMDALL_DIAR_FEATURE_DUMP") };
        }
        let mut stream = self.stream(16000)?;
        let probe: Vec<f32> = (0..16000)
            .map(|i| 0.08 * (i as f32 * 0.03).sin())
            .collect();
        stream.push_f32(&probe)?;
        stream.finish()?;
        let probs = stream.frame_probabilities()?;
        ensure!(
            probs.frame_count > 0
                && probs.speakers == self.speakers
                && probs.values.len() == (probs.frame_count - probs.first_frame) as usize * probs.speakers
                && probs
                    .values
                    .iter()
                    .all(|v| v.is_finite() && (0.0..=1.0).contains(v)),
            "Nemotron-3 self-test produced invalid probabilities"
        );
        Ok(())
    }
    pub fn stream(&self, sample_rate: u32) -> Result<DiarStream> {
        ensure!((8000..=96000).contains(&sample_rate), "invalid sample rate");
        let mut raw = std::ptr::null_mut();
        check(native_pool(|| unsafe {
            nemo_speech_diar_stream_open(self.model.raw.as_ptr(), &mut raw)
        }))?;
        Ok(DiarStream {
            raw: NonNull::new(raw).ok_or_else(|| anyhow::anyhow!("null stream"))?,
            _model: self.model.clone(),
            sample_rate,
            finished: false,
            speakers: self.speakers,
            seconds_per_frame: self.seconds_per_frame,
        })
    }
}
#[derive(Debug, Serialize, Deserialize)]
pub struct FrameProbabilities {
    pub first_frame: i64,
    pub frame_count: i64,
    pub speakers: usize,
    pub seconds_per_frame: f64,
    pub values: Vec<f32>,
}
pub struct DiarStream {
    raw: NonNull<c_void>,
    _model: Rc<Model>,
    sample_rate: u32,
    finished: bool,
    pub speakers: usize,
    pub seconds_per_frame: f64,
}
impl Drop for DiarStream {
    fn drop(&mut self) {
        unsafe {
            native_pool(|| nemo_speech_diar_stream_close(self.raw.as_ptr()));
        }
    }
}
impl DiarStream {
    pub fn output_revision(&self) -> i64 { unsafe { heimdall_diar_output_revision(self.raw.as_ptr()) } }
    pub fn stable_frames(&self) -> i64 { unsafe { heimdall_diar_stable_frames(self.raw.as_ptr()) } }
    pub fn frame_count(&self) -> i64 {
        unsafe { nemo_speech_diar_frame_count(self.raw.as_ptr()) }
    }
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    pub fn push_f32(&mut self, audio: &[f32]) -> Result<()> {
        ensure!(!self.finished, "stream already finished");
        ensure!(audio.iter().all(|v| v.is_finite()), "nonfinite PCM");
        check(native_pool(|| unsafe {
            nemo_speech_diar_stream_push_f32(
                self.raw.as_ptr(),
                audio.as_ptr(),
                audio.len(),
                self.sample_rate as i32,
            )
        }))
    }
    pub fn finish(&mut self) -> Result<()> {
        if !self.finished {
            check(native_pool(|| unsafe {
                nemo_speech_diar_stream_finish(self.raw.as_ptr())
            }))?;
            self.finished = true;
        }
        Ok(())
    }
    /// Current snapshot. Tail boundaries can change until more audio arrives; callers replace, not append.
    /// Completed-file callers own their exported history; live callers archive
    /// finalized output incrementally and query only `segments()`.
    pub fn completed_segments(&self) -> Result<Vec<SpeakerSegment>> {
        let mut segments=self.take_finalized_segments()?;
        segments.extend(self.segments()?);
        Ok(segments)
    }
    pub fn take_finalized_segments(&self) -> Result<Vec<SpeakerSegment>> {
        let mut count = 0;
        check(unsafe { heimdall_diar_drain(self.raw.as_ptr(), std::ptr::null_mut(), 0, &mut count) })?;
        if count==0 { return Ok(vec![]); }
        let mut segments = vec![SpeakerSegment::default(); count];
        check(unsafe { heimdall_diar_drain(self.raw.as_ptr(), segments.as_mut_ptr(), segments.len(), &mut count) })?;
        segments.truncate(count);
        Ok(segments)
    }
    pub fn segments(&self) -> Result<Vec<SpeakerSegment>> {
        let mut count = 0;
        check(unsafe {
            nemo_speech_diar_segments(
                self.raw.as_ptr(),
                std::ptr::null(),
                std::ptr::null_mut(),
                0,
                &mut count,
            )
        })?;
        let mut segs = vec![SpeakerSegment::default(); count];
        if count > 0 {
            check(unsafe {
                nemo_speech_diar_segments(
                    self.raw.as_ptr(),
                    std::ptr::null(),
                    segs.as_mut_ptr(),
                    count,
                    &mut count,
                )
            })?;
        }
        segs.truncate(count);
        Ok(segs)
    }
    pub fn frame_probabilities(&self) -> Result<FrameProbabilities> { self.probabilities_since(0) }
    pub fn probabilities_since(&self, since:i64) -> Result<FrameProbabilities> {
        let first_frame = unsafe { nemo_speech_diar_frame_probs_start(self.raw.as_ptr()) }.max(since.min(self.frame_count()));
        let frame_count = unsafe { nemo_speech_diar_frame_count(self.raw.as_ptr()) };
        ensure!(
            frame_count >= first_frame && first_frame >= 0,
            "invalid native frame bounds"
        );
        let mut values = vec![0.; (frame_count - first_frame) as usize * self.speakers];
        if !values.is_empty() {
            check(unsafe {
                heimdall_diar_probs_since(self.raw.as_ptr(),first_frame,values.as_mut_ptr(),values.len())
            })?;
        }
        Ok(FrameProbabilities {
            first_frame,
            frame_count,
            speakers: self.speakers,
            seconds_per_frame: self.seconds_per_frame,
            values,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    unsafe extern "C" {
        fn heimdall_diar_config_size() -> usize;
        fn heimdall_diar_config_preset_offset() -> usize;
        fn heimdall_diar_segment_size() -> usize;
    }
    #[test]
    fn continuous_hour_keeps_native_queries_and_archive_state_bounded() {
        unsafe extern "C" { fn heimdall_diar_continuous_hour(query_us:*mut f64,max_frames:*mut usize,max_pending:*mut usize,archived:*mut f64)->i32; }
        let mut timing=[0.;7]; let mut frames=0;let mut pending=0;let mut archived=0.;
        check(unsafe {heimdall_diar_continuous_hour(timing.as_mut_ptr(),&mut frames,&mut pending,&mut archived)}).unwrap();
        println!("continuous 60min native query median us at 2/10/20/30/40/50/60min: {timing:?}; max_frames={frames}; pending={pending}; archived_speaker_seconds={archived}");
        assert!(frames<=6000 && pending<=8);
        assert!((archived-3600.*8.).abs()<0.001);
        assert!(timing[6] < timing[0]*3., "hour-long query cost grows");
    }
    #[test]
    fn ffi_layout_matches_c_header() {
        unsafe {
            assert_eq!(
                std::mem::size_of::<ModelConfig>(),
                heimdall_diar_config_size()
            );
            assert_eq!(
                std::mem::offset_of!(ModelConfig, preset),
                heimdall_diar_config_preset_offset()
            );
            assert_eq!(
                std::mem::size_of::<SpeakerSegment>(),
                heimdall_diar_segment_size()
            );
        }
    }

    #[test]
    fn nemotron_selftest_metal_fallback_and_parity() -> Result<()> {
        static TEST_LOCK: Mutex<()> = Mutex::new(());
        let _guard = TEST_LOCK.lock().unwrap();
        let repo_root = std::env::var_os("HEIMDALL_REPO_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."));
        let model = repo_root.join("models/speakers/Nemotron-3-Diarization.q8_0.gguf");
        let wav_path = repo_root.join("models/speakers/ami-480.wav");
        if !model.is_file() || !wav_path.is_file() {
            eprintln!("skipped: Nemotron assets missing at {}", model.display());
            return Ok(());
        }
        let mut wav = hound::WavReader::open(&wav_path)?;
        let audio: Vec<f32> = wav
            .samples::<i16>()
            .take(4 * 16_000)
            .map(|s| s.unwrap() as f32 / 32768.0)
            .collect();

        // 1. Metal fast path with forced fresh startup self-test.
        unsafe {
            std::env::remove_var("HEIMDALL_DIAR_BACKEND");
            std::env::set_var("HEIMDALL_DIAR_SELFTEST", "force");
        }
        let metal = Diarizer::load(&model, 0)?;
        assert_eq!(metal.backend(), "metal");
        assert_eq!(crate::gpu_recovery::gpu_status(), None);
        let mut ms = metal.stream(16_000)?;
        for chunk in audio.chunks(320) {
            ms.push_f32(chunk)?;
        }
        ms.finish()?;
        let mp = ms.frame_probabilities()?;
        let msegs = ms.completed_segments()?;
        drop(ms);
        drop(metal);

        // 2. Forced Metal self-test failure downgrades ONCE to CPU with zero retry loop & zero GPU-error banner.
        unsafe {
            std::env::set_var("HEIMDALL_DIAR_SELFTEST", "fail-metal");
        }
        let fallback = Diarizer::load(&model, 0)?;
        assert_eq!(fallback.backend(), "cpu");
        assert_eq!(
            crate::gpu_recovery::gpu_status(),
            None,
            "graceful startup fallback must not raise a GPU-error banner"
        );
        let mut cs = fallback.stream(16_000)?;
        for chunk in audio.chunks(320) {
            cs.push_f32(chunk)?;
        }
        cs.finish()?;
        let cp = cs.frame_probabilities()?;
        assert_eq!(mp.frame_count, cp.frame_count);
        assert_eq!(mp.values.len(), cp.values.len());
        let max_diff = mp
            .values
            .iter()
            .zip(&cp.values)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0_f32, f32::max);
        let rms_diff = (mp
            .values
            .iter()
            .zip(&cp.values)
            .map(|(a, b)| (a - b) * (a - b))
            .sum::<f32>()
            / mp.values.len().max(1) as f32)
            .sqrt();
        assert!(
            max_diff < 0.05 && rms_diff < 0.005,
            "Nemotron Metal vs CPU fallback parity drift: max={max_diff}, rms={rms_diff}"
        );
        let csegs = cs.completed_segments()?;
        assert_eq!(
            msegs.len(),
            csegs.len(),
            "Nemotron Metal vs CPU segment count mismatch: metal={msegs:?}, cpu={csegs:?}"
        );
        for (a, b) in msegs.iter().zip(&csegs) {
            assert_eq!(a.speaker, b.speaker);
            assert!((a.start_time - b.start_time).abs() <= 0.16);
            assert!((a.end_time - b.end_time).abs() <= 0.16);
        }
        drop(cs);
        drop(fallback);

        // 3. Forced total self-test failure returns a clean error.
        unsafe {
            std::env::set_var("HEIMDALL_DIAR_SELFTEST", "fail");
        }
        let err = Diarizer::load(&model, 0)
            .err()
            .expect("forced total self-test failure must error");
        assert!(
            format!("{err:#}").contains("Nemotron-3 diarization startup self-test failed"),
            "{err:#}"
        );
        unsafe {
            std::env::remove_var("HEIMDALL_DIAR_SELFTEST");
            std::env::remove_var("HEIMDALL_DIAR_BACKEND");
        }
        Ok(())
    }

    #[test]
    #[ignore = "single-arm release benchmark for Nemotron-3-Diarization (20s)"]
    fn bench_nemotron_arm() -> Result<()> {
        let repo_root = std::env::var_os("HEIMDALL_REPO_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."));
        let model = repo_root.join("models/speakers/Nemotron-3-Diarization.q8_0.gguf");
        let wav_path = repo_root.join("models/speakers/ami-480.wav");
        let mut wav = hound::WavReader::open(&wav_path)?;
        let audio: Vec<f32> = wav
            .samples::<i16>()
            .take(20 * 16_000)
            .map(|s| s.unwrap() as f32 / 32768.0)
            .collect();
        let gpu: i32 = std::env::var("BENCH_GPU")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let t_load = std::time::Instant::now();
        let diar = Diarizer::load(&model, gpu)?;
        let load_ms = t_load.elapsed().as_secs_f64() * 1000.0;
        let mut times = vec![];
        let mut last_probs = vec![];
        let mut last_segs = vec![];
        for _ in 0..3 {
            let t0 = std::time::Instant::now();
            let mut s = diar.stream(16_000)?;
            for chunk in audio.chunks(320) {
                s.push_f32(chunk)?;
            }
            s.finish()?;
            times.push(t0.elapsed().as_secs_f64() * 1000.0);
            last_probs = s.frame_probabilities()?.values;
            last_segs = s.completed_segments()?;
        }
        times.sort_by(f64::total_cmp);
        let p50 = times[times.len() / 2];
        let p95 = times[times.len() - 1];
        if let Ok(dump) = std::env::var("BENCH_DUMP_JSON") {
            let val = serde_json::json!({ "probs": last_probs, "segments": last_segs });
            std::fs::write(dump, serde_json::to_vec(&val)?)?;
        }
        eprintln!(
            "BENCH_NEMOTRON backend={} load_ms={:.2} p50_ms={:.2} p95_ms={:.2} segs={} gpu_status={:?}",
            diar.backend(),
            load_ms,
            p50,
            p95,
            last_segs.len(),
            crate::gpu_recovery::gpu_status()
        );
        Ok(())
    }
}
