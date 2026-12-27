use crate::ops::{LinearWeights, QLinear};
use half::f16;
use metal::*;
use objc::{msg_send, sel, sel_impl};
use std::cell::Cell;
use std::collections::HashMap;
use std::time::Instant;

const TIER2_METALLIB: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/pokka_tier2.metallib"));
const TIER1_NAX_METALLIB: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/pokka_tier1_nax.metallib"));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetalTier {
    Tier1Nax,
    Tier2Simdgroup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NaxPolicy {
    /// Run the fast GPU startup self-test on Apple10 before latching Tier 1 NAX.
    #[default]
    AutoSelfTest,
    /// Cached startup self-test already passed: load Tier 1 NAX directly without
    /// re-running the GPU self-test (still honors `POKKA_NAX_TEST_FAIL=1` and `POKKA_METAL_TIER`).
    CachedPass,
    /// Latch Tier 2 directly (e.g. cached self-test failure or explicit override).
    ForceTier2,
}

impl MetalTier {
    pub fn as_str(self) -> &'static str {
        match self {
            MetalTier::Tier1Nax => "tier1-m5-nax",
            MetalTier::Tier2Simdgroup => "tier2-m1-m4-simdgroup",
        }
    }
}

pub(super) struct NaxPipelines {
    pub matmul_64x64_q8: ComputePipelineState,
    pub matmul_32x32_q8: ComputePipelineState,
    pub matmul_64x64_q8_swiglu: ComputePipelineState,
    pub matmul_32x32_q8_gelu: ComputePipelineState,
    pub matmul_32x32_q8_res: ComputePipelineState,
    pub q8_mv_2r_16b: ComputePipelineState,
    pub q8_mv_2r_8b: ComputePipelineState,
    pub q8_mv_1r_16b: ComputePipelineState,
    pub q8_mv_rms_16b: ComputePipelineState,
    pub q8_mv_rms_8b: ComputePipelineState,
    pub q8_mv_swiglu_rms_16b: ComputePipelineState,
    pub q8_mv_swiglu_rms_8b: ComputePipelineState,
    pub q8_mv_small_m_16b: ComputePipelineState,
    pub flow_mv_q8_16b: ComputePipelineState,
    pub flow_norm_mv_q8_silu_16b: ComputePipelineState,
    pub flow_cond_eos_act: ComputePipelineState,
}

#[allow(unexpected_cfgs)]
fn supports_apple10(device: &Device) -> bool {
    // MTLGPUFamilyApple10 = 1010 (M5 / Apple10 with Metal 4 Neural Accelerators).
    unsafe { msg_send![device.as_ref(), supportsFamily: 1010usize] }
}

pub(super) struct Pipelines {
    pub project: ComputePipelineState,
    pub matmul_32x64_q4: ComputePipelineState,
    pub matmul_32x64_q8: ComputePipelineState,
    pub matmul_32x64_f16: ComputePipelineState,
    pub matmul_32x32_q8_gelu: ComputePipelineState,
    pub matmul_32x32_q8_swiglu: ComputePipelineState,
    pub matmul_64x32_q8_swiglu: ComputePipelineState,
    pub matmul_8x32_q8_gelu: ComputePipelineState,
    pub matmul_16x16_q8_res: ComputePipelineState,
    pub matmul_8x16_q8_res: ComputePipelineState,
    pub matmul_64x64_q4: ComputePipelineState,
    pub matmul_64x64_q8: ComputePipelineState,
    pub matmul_64x64_q8_4sg: ComputePipelineState,
    pub matmul_64x64_f16: ComputePipelineState,
    pub q4_mv: ComputePipelineState,
    pub q4_mv_2r: ComputePipelineState,
    pub q4_mv_swiglu: ComputePipelineState,
    pub q8_mv_2r: ComputePipelineState,
    pub q8_mv_2r_16b: ComputePipelineState,
    pub q8_mv_1r: ComputePipelineState,
    pub q8_mv_rms_2r: ComputePipelineState,
    pub q8_mv_small_m: ComputePipelineState,
    pub q8_mv_swiglu: ComputePipelineState,
    pub q8_mv_swiglu_rms: ComputePipelineState,
    pub flow_mv_f16: ComputePipelineState,
    pub flow_mv_f16_2r: ComputePipelineState,
    pub flow_mv_q8_2r: ComputePipelineState,
    pub flow_norm_mv_q8_silu: ComputePipelineState,
    pub flow_norm_mv_f16_silu: ComputePipelineState,
    pub flow_norm_output_finish: ComputePipelineState,
    pub flow_input_f32: ComputePipelineState,
    pub flow_mv: ComputePipelineState,
    pub flow_cond_eos_act: ComputePipelineState,
    pub flow_norm: ComputePipelineState,
    pub flow_output_finish: ComputePipelineState,
    pub rms: ComputePipelineState,
    pub embed_gather: ComputePipelineState,
    pub kv_write: ComputePipelineState,
    pub attend: ComputePipelineState,
    pub attend_decode: ComputePipelineState,
    pub attend_prefill: ComputePipelineState,
    pub swiglu: ComputePipelineState,
    pub pre_conv: ComputePipelineState,
    pub voc_norm: ComputePipelineState,
    pub gelu: ComputePipelineState,
    pub residual: ComputePipelineState,
    pub inverse_fft: ComputePipelineState,
    pub overlap: ComputePipelineState,
}

pub(crate) struct Kernels {
    pub device: Device,
    pub queue: CommandQueue,
    pub dummy_zero: Buffer,
    pipelines: HashMap<String, ComputePipelineState>,
    pub(super) pipes: Option<Pipelines>,
    pub(super) nax_pipes: Option<NaxPipelines>,
    pub tier: MetalTier,
    pub tier_note: String,
    pub self_test_ms: f64,
    pub self_test_rel_rms: f64,
    pub self_test_ran: bool,
}

impl Kernels {
    pub fn new() -> Result<Self, String> {
        Self::new_with_policy(NaxPolicy::AutoSelfTest)
    }

    pub fn new_with_policy(policy: NaxPolicy) -> Result<Self, String> {
        let mut k = Self::load_tier2_metallib()?;
        let get = |name: &str| -> Result<ComputePipelineState, String> {
            k.pipelines
                .get(name)
                .cloned()
                .ok_or_else(|| format!("missing Metal kernel '{name}'"))
        };
        k.pipes = Some(Pipelines {
            project: get("project")?,
            matmul_32x64_q4: get("matmul_32x64_q4")?,
            matmul_32x64_q8: get("matmul_32x64_q8")?,
            matmul_32x64_f16: get("matmul_32x64_f16")?,
            matmul_32x32_q8_gelu: get("matmul_32x32_q8_gelu")?,
            matmul_32x32_q8_swiglu: get("matmul_32x32_q8_swiglu")?,
            matmul_64x32_q8_swiglu: get("matmul_64x32_q8_swiglu")?,
            matmul_8x32_q8_gelu: get("matmul_8x32_q8_gelu")?,
            matmul_16x16_q8_res: get("matmul_16x16_q8_res")?,
            matmul_8x16_q8_res: get("matmul_8x16_q8_res")?,
            matmul_64x64_q4: get("matmul_64x64_q4")?,
            matmul_64x64_q8: get("matmul_64x64_q8")?,
            matmul_64x64_q8_4sg: get("matmul_64x64_q8_4sg")?,
            matmul_64x64_f16: get("matmul_64x64_f16")?,
            q4_mv: get("q4_mv")?,
            q4_mv_2r: get("q4_mv_2r")?,
            q4_mv_swiglu: get("q4_mv_swiglu")?,
            q8_mv_2r: get("q8_mv_2r")?,
            q8_mv_2r_16b: get("q8_mv_2r_16b")?,
            q8_mv_1r: get("q8_mv_1r")?,
            q8_mv_rms_2r: get("q8_mv_rms_2r")?,
            q8_mv_small_m: get("q8_mv_small_m")?,
            q8_mv_swiglu: get("q8_mv_swiglu")?,
            q8_mv_swiglu_rms: get("q8_mv_swiglu_rms")?,
            flow_mv_f16: get("flow_mv_f16")?,
            flow_mv_f16_2r: get("flow_mv_f16_2r")?,
            flow_mv_q8_2r: get("flow_mv_q8_2r")?,
            flow_norm_mv_q8_silu: get("flow_norm_mv_q8_silu")?,
            flow_norm_mv_f16_silu: get("flow_norm_mv_f16_silu")?,
            flow_norm_output_finish: get("flow_norm_output_finish")?,
            flow_input_f32: get("flow_input_f32")?,
            flow_mv: get("flow_mv")?,
            flow_cond_eos_act: get("flow_cond_eos_act")?,
            flow_norm: get("flow_norm")?,
            flow_output_finish: get("flow_output_finish")?,
            rms: get("rms")?,
            embed_gather: get("embed_gather")?,
            kv_write: get("kv_write")?,
            attend: get("attend")?,
            attend_decode: get("attend_decode")?,
            attend_prefill: get("attend_prefill")?,
            swiglu: get("swiglu")?,
            pre_conv: get("pre_conv")?,
            voc_norm: get("voc_norm")?,
            gelu: get("gelu")?,
            residual: get("residual")?,
            inverse_fft: get("inverse_fft")?,
            overlap: get("overlap")?,
        });
        #[cfg(not(test))]
        {
            k.pipelines.clear();
            k.pipelines.shrink_to_fit();
        }

        // Two-tier Apple Silicon selection:
        // Tier 1 (M5+ / Apple10): Metal 4 NAX matmul2d + 16B/lane Q8 GEMV, gated by fast GPU self-test.
        // Tier 2 (M1-M4 fallback): stock simdgroup_half8x8 Metal Q8.
        let env_tier = std::env::var("POKKA_METAL_TIER").unwrap_or_default();
        let force_tier2 = matches!(env_tier.as_str(), "tier2" | "stock" | "m1-m4");
        if force_tier2 {
            k.tier = MetalTier::Tier2Simdgroup;
            k.tier_note = format!("forced Tier 2 via POKKA_METAL_TIER={env_tier}");
            return Ok(k);
        }
        if policy == NaxPolicy::ForceTier2 {
            k.tier = MetalTier::Tier2Simdgroup;
            k.tier_note = "latched Tier 2 via cached/explicit policy".into();
            return Ok(k);
        }
        if !supports_apple10(&k.device) {
            k.tier = MetalTier::Tier2Simdgroup;
            k.tier_note = "GPU does not support Apple10 (M1-M4 fallback)".into();
            return Ok(k);
        }

        let run_self_test = policy != NaxPolicy::CachedPass;
        match k.try_init_nax(run_self_test) {
            Ok((nax_pipes, rms, ms, ran)) => {
                k.nax_pipes = Some(nax_pipes);
                k.tier = MetalTier::Tier1Nax;
                k.self_test_ms = ms;
                k.self_test_rel_rms = rms;
                k.self_test_ran = ran;
                k.tier_note = if ran {
                    format!("Tier 1 M5 NAX active (self-test rel_rms={rms:.2e} in {ms:.2} ms)")
                } else {
                    format!("Tier 1 M5 NAX active (cached self-test pass; loaded in {ms:.2} ms)")
                };
            }
            Err(reason) => {
                k.nax_pipes = None;
                k.tier = MetalTier::Tier2Simdgroup;
                k.self_test_ran = run_self_test;
                k.tier_note = format!("Tier 1 NAX self-test failed ({reason}); latched Tier 2");
                eprintln!("pokka-core-nax: {}", k.tier_note);
            }
        }
        Ok(k)
    }

    fn load_tier2_metallib() -> Result<Self, String> {
        let device = Device::system_default().ok_or("no Metal device")?;
        if !device.supports_family(MTLGPUFamily::Apple7) {
            return Err("Apple7 or newer GPU required".into());
        }
        let library = device.new_library_with_data(TIER2_METALLIB).or_else(|_| {
            let src = concat!(
                include_str!("linear.metal"),
                "\n",
                include_str!("transformer.metal"),
                "\n",
                include_str!("flow.metal"),
                "\n",
                include_str!("vocos.metal")
            );
            let options = CompileOptions::new();
            options.set_language_version(MTLLanguageVersion::V2_4);
            device.new_library_with_source(src, &options)
        })?;
        let mut pipelines = HashMap::new();
        for name in library.function_names() {
            let function = library.get_function(&name, None)?;
            let pipe = device.new_compute_pipeline_state_with_function(&function)?;
            if pipe.thread_execution_width() != 32 {
                return Err("Metal SIMD width must be 32".into());
            }
            pipelines.insert(name, pipe);
        }
        let queue = device.new_command_queue();
        let dummy_zero = device.new_buffer_with_data(
            [0f32; 4].as_ptr().cast(),
            16,
            MTLResourceOptions::StorageModeShared,
        );
        Ok(Self {
            device,
            queue,
            dummy_zero,
            pipelines,
            pipes: None,
            nax_pipes: None,
            tier: MetalTier::Tier2Simdgroup,
            tier_note: String::new(),
            self_test_ms: 0.0,
            self_test_rel_rms: 0.0,
            self_test_ran: false,
        })
    }

    fn try_init_nax(&self, run_self_test: bool) -> Result<(NaxPipelines, f64, f64, bool), String> {
        let t0 = Instant::now();
        if std::env::var("POKKA_NAX_TEST_FAIL").ok().as_deref() == Some("1") {
            return Err("forced failure via POKKA_NAX_TEST_FAIL=1".into());
        }
        let lib = self
            .device
            .new_library_with_data(TIER1_NAX_METALLIB)
            .map_err(|e| format!("failed to load Tier 1 NAX metallib: {e}"))?;
        let build = |name: &str| -> Result<ComputePipelineState, String> {
            let func = lib
                .get_function(name, None)
                .map_err(|e| format!("missing NAX kernel '{name}': {e}"))?;
            let pipe = self
                .device
                .new_compute_pipeline_state_with_function(&func)
                .map_err(|e| format!("NAX pipeline '{name}': {e}"))?;
            if pipe.thread_execution_width() != 32 {
                return Err(format!("NAX kernel '{name}' SIMD width != 32"));
            }
            Ok(pipe)
        };
        let nax = NaxPipelines {
            matmul_64x64_q8: build("nax_matmul_64x64_q8")?,
            matmul_32x32_q8: build("nax_matmul_32x32_q8")?,
            matmul_64x64_q8_swiglu: build("nax_matmul_64x64_q8_swiglu")?,
            matmul_32x32_q8_gelu: build("nax_matmul_32x32_q8_gelu")?,
            matmul_32x32_q8_res: build("nax_matmul_32x32_q8_res")?,
            q8_mv_2r_16b: build("nax_q8_mv_2r_16b")?,
            q8_mv_2r_8b: build("nax_q8_mv_2r_8b")?,
            q8_mv_1r_16b: build("nax_q8_mv_1r_16b")?,
            q8_mv_rms_16b: build("nax_q8_mv_rms_16b")?,
            q8_mv_rms_8b: build("nax_q8_mv_rms_8b")?,
            q8_mv_swiglu_rms_16b: build("nax_q8_mv_swiglu_rms_16b")?,
            q8_mv_swiglu_rms_8b: build("nax_q8_mv_swiglu_rms_8b")?,
            q8_mv_small_m_16b: build("nax_q8_mv_small_m_16b")?,
            flow_mv_q8_16b: build("nax_flow_mv_q8_16b")?,
            flow_norm_mv_q8_silu_16b: build("nax_flow_norm_mv_q8_silu_16b")?,
            flow_cond_eos_act: build("nax_flow_cond_eos_act")?,
        };
        let rms = if run_self_test {
            objc::rc::autoreleasepool(|| self.self_test_nax(&nax))?
        } else {
            0.0
        };
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        Ok((nax, rms, ms, run_self_test))
    }

    /// Fast GPU startup self-test verifying NAX GEMM (64x64, 32x32 GELU) and 16B GEMV
    /// numerical parity vs stock Tier 2 Metal Q8 before latching Tier 1.
    fn self_test_nax(&self, nax: &NaxPipelines) -> Result<f64, String> {
        let m = 65usize;
        let k = 256usize;
        let n = 128usize;
        let ng = k / 64;

        // Deterministic pseudo-random inputs in realistic neural range.
        let mut x_f32 = vec![0f32; m * k];
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next_u32 = || -> u32 {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (state >> 32) as u32
        };
        for v in &mut x_f32 {
            *v = ((next_u32() as f32 / u32::MAX as f32) - 0.5) * 2.0;
        }
        let mut w_u8 = vec![0u8; n * k];
        let mut w_s8 = vec![0u8; n * k];
        for i in 0..(n * k) {
            let q = (next_u32() & 0xff) as u8;
            w_u8[i] = q;
            w_s8[i] = q ^ 0x80;
        }
        let mut ab_u8 = Vec::with_capacity(n * ng * 2);
        let mut ab_s8 = Vec::with_capacity(n * ng * 2);
        for _ in 0..(n * ng) {
            let sc = 0.002 + (next_u32() as f32 / u32::MAX as f32) * 0.006;
            let mn = -128.0 * sc + ((next_u32() as f32 / u32::MAX as f32) - 0.5) * 0.05;
            ab_u8.push(sc);
            ab_u8.push(mn);
            ab_s8.push(sc);
            ab_s8.push(mn + 128.0 * sc);
        }
        let mut bias_f32 = vec![0f32; n];
        for b in &mut bias_f32 {
            *b = ((next_u32() as f32 / u32::MAX as f32) - 0.5) * 0.1;
        }

        let x_buf = self.half(&x_f32);
        let wu_buf = self.data(&w_u8);
        let ws_buf = self.data(&w_s8);
        let abu_buf = self.half(&ab_u8);
        let abs_buf = self.half(&ab_s8);
        let bias_buf = self.data(&bias_f32);

        let y_ref = self.shared_bytes(m * n * 2);
        let y_nax = self.shared_bytes(m * n * 2);
        let g_ref = self.shared_bytes(32 * n * 2);
        let g_nax = self.shared_bytes(32 * n * 2);
        let v_ref = self.shared_bytes(n * 2);
        let v_nax = self.shared_bytes(n * 2);

        let pipes = self.p();
        let cmd = self.queue.new_command_buffer();
        self.encode(cmd, |p| {
            // 1. 64x64 Q8 GEMM with bias (M=65 tests tail row bounds!)
            let shape_gemm = [k as u32, n as u32, m as u32, 8u32 | 256u32];
            p.dispatch(
                &pipes.matmul_64x64_q8,
                &[&x_buf, &wu_buf, &abu_buf, &bias_buf, &y_ref],
                &shape_gemm,
                n.div_ceil(64),
                m.div_ceil(64),
                256,
            );
            p.dispatch(
                &nax.matmul_64x64_q8,
                &[&x_buf, &ws_buf, &abs_buf, &bias_buf, &y_nax],
                &shape_gemm,
                n.div_ceil(64),
                m.div_ceil(64),
                128,
            );
            // 2. 32x32 Q8 GELU (Vocos pwconv1 shape)
            let shape_gelu = [k as u32, n as u32, 32u32, 8u32 | 256u32];
            p.dispatch(
                &pipes.matmul_32x32_q8_gelu,
                &[&x_buf, &wu_buf, &abu_buf, &bias_buf, &g_ref],
                &shape_gelu,
                n.div_ceil(32),
                1,
                128,
            );
            p.dispatch(
                &nax.matmul_32x32_q8_gelu,
                &[&x_buf, &ws_buf, &abs_buf, &bias_buf, &g_nax],
                &shape_gelu,
                n.div_ceil(32),
                1,
                32,
            );
            // 3. Batch-1 Q8 GEMV 16B/lane
            let shape_mv = [k as u32, n as u32, 1u32, 8u32 | 256u32];
            p.dispatch(
                &pipes.q8_mv_2r,
                &[&x_buf, &wu_buf, &abu_buf, &bias_buf, &v_ref],
                &shape_mv,
                n / 8,
                1,
                128,
            );
            p.dispatch(
                &nax.q8_mv_2r_16b,
                &[&x_buf, &ws_buf, &abs_buf, &bias_buf, &v_nax],
                &shape_mv,
                n / 8,
                1,
                128,
            );
        });
        cmd.commit();
        cmd.wait_until_completed();
        if cmd.status() != MTLCommandBufferStatus::Completed {
            return Err("NAX self-test command buffer failed".into());
        }

        let check_rel_rms = |name: &str, a: &Buffer, b: &Buffer, len: usize| -> Result<f64, String> {
            let sa = unsafe { std::slice::from_raw_parts(a.contents().cast::<u16>(), len) };
            let sb = unsafe { std::slice::from_raw_parts(b.contents().cast::<u16>(), len) };
            let mut diff_sq = 0.0f64;
            let mut ref_sq = 0.0f64;
            for (&ha, &hb) in sa.iter().zip(sb.iter()) {
                let fa = f16::from_bits(ha).to_f32() as f64;
                let fb = f16::from_bits(hb).to_f32() as f64;
                if !fb.is_finite() {
                    return Err(format!("{name} produced non-finite output"));
                }
                let d = fa - fb;
                diff_sq += d * d;
                ref_sq += fa * fa;
            }
            let rel = (diff_sq / ref_sq.max(1e-12)).sqrt();
            if rel > 5e-3 {
                return Err(format!("{name} rel_rms {rel:.4e} > 5e-3"));
            }
            Ok(rel)
        };

        let r1 = check_rel_rms("nax_matmul_64x64_q8", &y_ref, &y_nax, m * n)?;
        let r2 = check_rel_rms("nax_matmul_32x32_q8_gelu", &g_ref, &g_nax, 32 * n)?;
        let r3 = check_rel_rms("nax_q8_mv_2r_16b", &v_ref, &v_nax, n)?;
        Ok(r1.max(r2).max(r3))
    }

    pub(crate) fn compile(src: &str) -> Result<Self, String> {
        let device = Device::system_default().ok_or("no Metal device")?;
        if !device.supports_family(MTLGPUFamily::Apple7) {
            return Err("Apple7 or newer GPU required".into());
        }
        let options = CompileOptions::new();
        options.set_language_version(MTLLanguageVersion::V2_4);
        let library = device.new_library_with_source(src, &options)?;
        let mut pipelines = HashMap::new();
        for name in library.function_names() {
            let function = library.get_function(&name, None)?;
            let pipe = device.new_compute_pipeline_state_with_function(&function)?;
            if pipe.thread_execution_width() != 32 {
                return Err("Metal SIMD width must be 32".into());
            }
            pipelines.insert(name, pipe);
        }
        let queue = device.new_command_queue();
        let dummy_zero = device.new_buffer_with_data(
            [0f32; 4].as_ptr().cast(),
            16,
            MTLResourceOptions::StorageModeShared,
        );
        Ok(Self {
            device,
            queue,
            dummy_zero,
            pipelines,
            pipes: None,
            nax_pipes: None,
            tier: MetalTier::Tier2Simdgroup,
            tier_note: "compiled from source".into(),
            self_test_ms: 0.0,
            self_test_rel_rms: 0.0,
            self_test_ran: false,
        })
    }

    #[inline(always)]
    pub(super) fn p(&self) -> &Pipelines {
        self.pipes.as_ref().expect("Pipelines initialized")
    }

    #[inline(always)]
    pub(super) fn nax(&self) -> Option<&NaxPipelines> {
        self.nax_pipes.as_ref()
    }

    #[inline(always)]
    pub fn is_nax(&self) -> bool {
        self.nax_pipes.is_some()
    }

    pub(super) fn pipeline(&self, name: &str) -> Result<ComputePipelineState, String> {
        self.pipelines
            .get(name)
            .cloned()
            .ok_or_else(|| format!("missing Metal kernel '{name}'"))
    }

    pub fn data<T: bytemuck::Pod>(&self, x: &[T]) -> Buffer {
        assert!(!x.is_empty());
        self.device.new_buffer_with_data(
            x.as_ptr().cast(),
            std::mem::size_of_val(x) as u64,
            MTLResourceOptions::StorageModeShared,
        )
    }
    pub fn half(&self, x: &[f32]) -> Buffer {
        self.data(
            &x.iter()
                .map(|&v| f16::from_f32(v).to_bits())
                .collect::<Vec<_>>(),
        )
    }
    pub fn shared_bytes(&self, bytes: usize) -> Buffer {
        self.device
            .new_buffer(bytes.max(16) as u64, MTLResourceOptions::StorageModeShared)
    }
    pub fn scratch(&self, bytes: usize) -> Buffer {
        self.device
            .new_buffer(bytes as u64, MTLResourceOptions::StorageModePrivate)
    }
    pub fn readback(&self, n: usize) -> Buffer {
        self.device
            .new_buffer((n * 4) as u64, MTLResourceOptions::StorageModeShared)
    }

    pub(super) fn encode(&self, cmd: &CommandBufferRef, body: impl FnOnce(&Pass)) {
        let enc = cmd.new_compute_command_encoder();
        body(&Pass {
            kernels: self,
            enc,
            last_pipe: Cell::new(std::ptr::null()),
        });
        enc.end_encoding();
    }
}

pub(super) struct Pass<'a> {
    pub(super) kernels: &'a Kernels,
    pub(super) enc: &'a ComputeCommandEncoderRef,
    pub(super) last_pipe: Cell<*const ()>,
}

impl Pass<'_> {
    #[inline(always)]
    pub fn dispatch(
        &self,
        pipe: &ComputePipelineState,
        buffers: &[&Buffer],
        args: &[u32],
        x: usize,
        y: usize,
        threads: usize,
    ) {
        if x == 0 || y == 0 {
            return;
        }
        let ptr = pipe as *const ComputePipelineState as *const ();
        if self.last_pipe.get() != ptr {
            self.enc.set_compute_pipeline_state(pipe);
            self.last_pipe.set(ptr);
        }
        let mut bindings = [None; 10];
        let mut constants = [0u32; 8];
        constants[..args.len()].copy_from_slice(args);
        for (i, b) in buffers.iter().enumerate() {
            bindings[i] = Some(b.as_ref());
        }
        self.enc
            .set_buffers(0, &bindings[..buffers.len()], &[0; 10][..buffers.len()]);
        self.enc.set_bytes(10, 32, constants.as_ptr().cast());
        self.enc.dispatch_thread_groups(
            MTLSize::new(x as u64, y as u64, 1),
            MTLSize::new(threads as u64, 1, 1),
        );
    }

    #[cfg(test)]
    pub fn run(
        &self,
        name: &str,
        buffers: &[&Buffer],
        args: &[u32],
        x: usize,
        y: usize,
        threads: usize,
    ) {
        self.dispatch(&self.kernels.pipelines[name], buffers, args, x, y, threads);
    }
}

pub(super) struct Linear {
    pub(super) weight: Buffer,
    pub(super) affine: Buffer,
    pub(super) bias: Buffer,
    pub(super) k: usize,
    pub(super) n: usize,
    pub(super) bits: u32,
    pub(super) gs16: bool,
    pub(super) has_bias: bool,
}
impl Linear {
    /// Upload a FlowNet linear layer as Q8_16 (quantizing dense FP32 at upload time with group_size=16
    /// for ultra-tight parity; preserves existing Q8_64 bundle weights as-is).
    pub fn new_q8_16(g: &Kernels, l: &QLinear) -> Result<Self, String> {
        match &l.weights {
            LinearWeights::F32 { weight } if l.in_dim.is_multiple_of(64) => {
                let k = l.in_dim;
                let n = l.out_dim;
                let gs = 16;
                let ng = k / gs;
                let mut packed = vec![0u8; n * k];
                let mut pairs = Vec::with_capacity(n * ng * 2);
                for r in 0..n {
                    let row = &weight[r * k..(r + 1) * k];
                    for grp_i in 0..ng {
                        let grp = &row[grp_i * gs..(grp_i + 1) * gs];
                        let mut vmin = f32::INFINITY;
                        let mut vmax = f32::NEG_INFINITY;
                        for &v in grp {
                            vmin = vmin.min(v);
                            vmax = vmax.max(v);
                        }
                        let scale = if vmax - vmin > 1e-12 {
                            (vmax - vmin) / 255.0
                        } else {
                            1.0
                        };
                        let inv = 1.0 / scale;
                        pairs.push(scale);
                        if g.is_nax() {
                            pairs.push(vmin + 128.0 * scale);
                        } else {
                            pairs.push(vmin);
                        }
                        let dst = &mut packed[r * k + grp_i * gs..r * k + (grp_i + 1) * gs];
                        for j in 0..gs {
                            let q = ((grp[j] - vmin) * inv).round().clamp(0.0, 255.0) as u8;
                            dst[j] = if g.is_nax() { q ^ 0x80 } else { q };
                        }
                    }
                }
                let has_bias = l.bias.is_some();
                let bias = l
                    .bias
                    .as_ref()
                    .map_or_else(|| g.dummy_zero.clone(), |b| g.data(b));
                Ok(Self {
                    weight: g.data(&packed),
                    affine: g.half(&pairs),
                    bias,
                    k,
                    n,
                    bits: 8,
                    gs16: true,
                    has_bias,
                })
            }
            _ => Self::new(g, l, false),
        }
    }

    pub fn new(g: &Kernels, l: &QLinear, flow: bool) -> Result<Self, String> {
        let k = l.in_dim;
        let n = l.out_dim;
        if !k.is_multiple_of(32)
            || k == 0
            || n == 0
            || l.bias.as_ref().is_some_and(|b| b.len() != n)
        {
            return Err("invalid Metal matrix dimensions".into());
        }
        let (weight, affine, bits) = match &l.weights {
            LinearWeights::F32 { weight } => {
                if weight.len() != k * n {
                    return Err("invalid dense weight length".into());
                }
                if flow {
                    (g.data(weight), g.dummy_zero.clone(), 32)
                } else {
                    (g.half(weight), g.dummy_zero.clone(), 16)
                }
            }
            LinearWeights::Q4 {
                packed,
                scales,
                qbiases,
                group_size,
            }
            | LinearWeights::Q8 {
                packed,
                scales,
                qbiases,
                group_size,
            } => {
                let bits = if matches!(l.weights, LinearWeights::Q4 { .. }) {
                    4
                } else {
                    8
                };
                if *group_size != 64
                    || !k.is_multiple_of(64)
                    || scales.len() != n * k / 64
                    || qbiases.len() != scales.len()
                    || packed.len() != n * k * bits / 8
                {
                    return Err("expected affine groups of 64".into());
                }
                if bits == 8 && g.is_nax() {
                    let weight = g.shared_bytes(packed.len());
                    // SAFETY: newly allocated StorageModeShared buffer of packed.len() bytes.
                    let dst = unsafe {
                        std::slice::from_raw_parts_mut(weight.contents().cast::<u8>(), packed.len())
                    };
                    for (d, &s) in dst.iter_mut().zip(packed.iter()) {
                        *d = s ^ 0x80;
                    }
                    let pairs = scales
                        .iter()
                        .zip(qbiases)
                        .flat_map(|(&a, &b)| [a, b + 128.0 * a])
                        .collect::<Vec<_>>();
                    (weight, g.half(&pairs), bits as u32)
                } else {
                    let pairs = scales
                        .iter()
                        .zip(qbiases)
                        .flat_map(|(&a, &b)| [a, b])
                        .collect::<Vec<_>>();
                    (g.data(packed), g.half(&pairs), bits as u32)
                }
            }
        };
        let has_bias = l.bias.is_some();
        let bias = l
            .bias
            .as_ref()
            .map_or_else(|| g.dummy_zero.clone(), |b| g.data(b));
        Ok(Self {
            weight,
            affine,
            bias,
            k,
            n,
            bits,
            gs16: false,
            has_bias,
        })
    }

    /// Stream a linear layer directly from `SafeTensors` into Metal `StorageModeShared` buffers
    /// without materializing intermediate CPU weight vectors in `malloc`.
    pub fn load_from_st(
        g: &Kernels,
        st: &crate::safetensors::SafeTensors<'_>,
        prefix: &str,
        expect_bias: bool,
        flow: bool,
        quantize_q8_16: bool,
        scratch_a: &mut Vec<u8>,
        scratch_b: &mut Vec<u8>,
    ) -> Result<Self, String> {
        use crate::safetensors::DType;
        let w_key = format!("{prefix}.weight");
        let s_key = format!("{prefix}.scales");
        let qb_key = format!("{prefix}.biases");
        let b_key = format!("{prefix}.bias");

        if st.contains(&s_key) && st.contains(&qb_key) {
            let w_info = st.info(&w_key)?;
            let s_info = st.info(&s_key)?;
            let qb_info = st.info(&qb_key)?;
            if w_info.shape.len() != 2 || s_info.shape.len() != 2 {
                return Err(format!(
                    "Unexpected shapes for '{prefix}': {:?} / {:?}",
                    w_info.shape, s_info.shape
                ));
            }
            let n = w_info.shape[0];
            let words_per_row = w_info.shape[1];
            let n_groups = s_info.shape[1];
            let bytes_per_group = (words_per_row * 4) / n_groups;
            let (bits, k) = if bytes_per_group == 64 {
                (8u32, n_groups * 64)
            } else if bytes_per_group == 32 {
                (4u32, n_groups * 64)
            } else {
                // Fallback for non-gs64 layouts
                let ql = QLinear::load(st, prefix, expect_bias)?;
                return if quantize_q8_16 {
                    Self::new_q8_16(g, &ql)
                } else {
                    Self::new(g, &ql, flow)
                };
            };
            let w_len = w_info.end - w_info.start;
            let expected_w_len = n * k * (bits as usize) / 8;
            if !k.is_multiple_of(64) || w_len != expected_w_len || n == 0 {
                return Err(format!("invalid quantized Metal matrix '{prefix}'"));
            }

            // 1. Read quantized weight bytes directly from file into MTLBuffer (zero malloc!).
            let weight = g.shared_bytes(w_len);
            {
                let dst = unsafe {
                    std::slice::from_raw_parts_mut(weight.contents().cast::<u8>(), w_len)
                };
                st.read_into(&w_key, dst)?;
                if bits == 8 && g.is_nax() {
                    let (prefix_b, middle_u64, suffix_b) = unsafe { dst.align_to_mut::<u64>() };
                    for b in prefix_b {
                        *b ^= 0x80;
                    }
                    for w in middle_u64 {
                        *w ^= 0x8080_8080_8080_8080u64;
                    }
                    for b in suffix_b {
                        *b ^= 0x80;
                    }
                }
            }

            // 2. Read scales + qbiases into tiny reusable scratch buffers and pack f16 pairs directly into MTLBuffer.
            let s_dtype = s_info.dtype;
            let qb_dtype = qb_info.dtype;
            let total_groups = n * n_groups;
            st.read_into_vec(&s_key, scratch_a)?;
            st.read_into_vec(&qb_key, scratch_b)?;
            let affine = g.shared_bytes(total_groups * 4);
            {
                let dst = unsafe {
                    std::slice::from_raw_parts_mut(
                        affine.contents().cast::<u16>(),
                        total_groups * 2,
                    )
                };
                let read_elem = |raw: &[u8], dt: DType, idx: usize| -> Result<f32, String> {
                    match dt {
                        DType::F16 => Ok(f16::from_le_bytes([raw[idx * 2], raw[idx * 2 + 1]]).to_f32()),
                        DType::F32 => Ok(f32::from_le_bytes([
                            raw[idx * 4],
                            raw[idx * 4 + 1],
                            raw[idx * 4 + 2],
                            raw[idx * 4 + 3],
                        ])),
                        DType::BF16 => Ok(half::bf16::from_le_bytes([raw[idx * 2], raw[idx * 2 + 1]]).to_f32()),
                        other => Err(format!("Unsupported affine dtype {other:?} for '{prefix}'")),
                    }
                };
                let center_nax = bits == 8 && g.is_nax();
                if s_dtype == DType::F16 && qb_dtype == DType::F16 && !center_nax {
                    for i in 0..total_groups {
                        dst[i * 2] = u16::from_le_bytes([scratch_a[i * 2], scratch_a[i * 2 + 1]]);
                        dst[i * 2 + 1] =
                            u16::from_le_bytes([scratch_b[i * 2], scratch_b[i * 2 + 1]]);
                    }
                } else {
                    for i in 0..total_groups {
                        let a = read_elem(scratch_a, s_dtype, i)?;
                        let b = read_elem(scratch_b, qb_dtype, i)?;
                        let b_adj = if center_nax { b + 128.0 * a } else { b };
                        dst[i * 2] = f16::from_f32(a).to_bits();
                        dst[i * 2 + 1] = f16::from_f32(b_adj).to_bits();
                    }
                }
            }

            // 3. Optional bias.
            let (has_bias, bias) = if st.contains(&b_key) {
                let (_, b) = st.load_f32(&b_key)?;
                if b.len() != n {
                    return Err(format!("invalid bias len for '{prefix}'"));
                }
                (true, g.data(&b))
            } else if expect_bias {
                return Err(format!("Missing expected bias '{b_key}'"));
            } else {
                (false, g.dummy_zero.clone())
            };

            Ok(Self {
                weight,
                affine,
                bias,
                k,
                n,
                bits,
                gs16: false,
                has_bias,
            })
        } else {
            let ql = QLinear::load(st, prefix, expect_bias)?;
            if quantize_q8_16 {
                Self::new_q8_16(g, &ql)
            } else {
                Self::new(g, &ql, flow)
            }
        }
    }

    #[inline(always)]
    fn packed_bits(&self) -> u32 {
        self.bits | if self.has_bias { 256 } else { 0 }
    }

    pub fn apply(&self, p: &Pass, x: &Buffer, y: &Buffer, rows: usize) {
        if let Some(nax) = p.kernels.nax() {
            if self.bits == 8 && self.k.is_multiple_of(64) {
                let (pipe, gx, gy, threads) = if (2..=4).contains(&rows) && self.n.is_multiple_of(8) {
                    (&nax.q8_mv_small_m_16b, self.n / 8, 1, 128)
                } else if rows > 32 {
                    (
                        &nax.matmul_64x64_q8,
                        self.n.div_ceil(64),
                        rows.div_ceil(64),
                        128,
                    )
                } else if rows >= 5 {
                    (
                        &nax.matmul_32x32_q8,
                        self.n.div_ceil(32),
                        rows.div_ceil(32),
                        32,
                    )
                } else if self.k >= 1024 && self.n.is_multiple_of(8) {
                    (&nax.q8_mv_2r_16b, self.n / 8, rows, 128)
                } else if self.n.is_multiple_of(8) {
                    (&nax.q8_mv_2r_8b, self.n / 8, rows, 128)
                } else {
                    (&nax.q8_mv_1r_16b, self.n.div_ceil(4), rows, 128)
                };
                p.dispatch(
                    pipe,
                    &[x, &self.weight, &self.affine, &self.bias, y],
                    &[self.k as u32, self.n as u32, rows as u32, self.packed_bits()],
                    gx,
                    gy,
                    threads,
                );
                return;
            }
        }
        let pipes = p.kernels.p();
        let (pipe, gx, gy, threads) = if self.bits == 8
            && (2..=4).contains(&rows)
            && self.n.is_multiple_of(4)
        {
            (&pipes.q8_mv_small_m, self.n / 4, 1, 64)
        } else if rows > 32 && (rows.is_multiple_of(64) || rows % 64 > 32) {
            let (pipe, threads) = match self.bits {
                4 => (&pipes.matmul_64x64_q4, 256),
                8 if self.n >= 1536 => (&pipes.matmul_64x64_q8_4sg, 128),
                8 => (&pipes.matmul_64x64_q8, 256),
                _ => (&pipes.matmul_64x64_f16, 256),
            };
            (pipe, self.n.div_ceil(64), rows.div_ceil(64), threads)
        } else if rows >= 4 {
            let pipe = match self.bits {
                4 => &pipes.matmul_32x64_q4,
                8 => &pipes.matmul_32x64_q8,
                _ => &pipes.matmul_32x64_f16,
            };
            (pipe, self.n.div_ceil(64), rows.div_ceil(32), 128)
        } else if self.bits == 4 && self.n > 1024 && self.n.is_multiple_of(8) {
            (&pipes.q4_mv, self.n / 8, rows, 64)
        } else if self.bits == 4 && self.n.is_multiple_of(4) {
            (&pipes.q4_mv_2r, self.n / 4, rows, 64)
        } else if self.bits == 8 && self.k >= 1920 && self.n.is_multiple_of(8) {
            (&pipes.q8_mv_2r_16b, self.n / 8, rows, 128)
        } else if self.bits == 8 && self.n.is_multiple_of(8) {
            (&pipes.q8_mv_2r, self.n / 8, rows, 128)
        } else if self.bits == 8 && self.n.is_multiple_of(4) {
            (&pipes.q8_mv_1r, self.n / 4, rows, 128)
        } else {
            (&pipes.project, self.n.div_ceil(4), rows, 128)
        };
        p.dispatch(
            pipe,
            &[x, &self.weight, &self.affine, &self.bias, y],
            &[self.k as u32, self.n as u32, rows as u32, self.packed_bits()],
            gx,
            gy,
            threads,
        );
    }

    /// Fused Vocos Q8 pwconv1 + GELU for tiled batches (`rows >= 4`).
    pub fn apply_q8_gelu(&self, p: &Pass, x: &Buffer, y: &Buffer, rows: usize) -> bool {
        if self.bits != 8 || rows < 4 {
            return false;
        }
        if let Some(nax) = p.kernels.nax() {
            if self.k.is_multiple_of(64) {
                p.dispatch(
                    &nax.matmul_32x32_q8_gelu,
                    &[x, &self.weight, &self.affine, &self.bias, y],
                    &[self.k as u32, self.n as u32, rows as u32, self.packed_bits()],
                    self.n.div_ceil(32),
                    rows.div_ceil(32),
                    32,
                );
                return true;
            }
        }
        let pipes = p.kernels.p();
        if rows <= 8 {
            p.dispatch(
                &pipes.matmul_8x32_q8_gelu,
                &[x, &self.weight, &self.affine, &self.bias, y],
                &[self.k as u32, self.n as u32, rows as u32, self.packed_bits()],
                self.n.div_ceil(32),
                rows.div_ceil(8),
                64,
            );
        } else {
            p.dispatch(
                &pipes.matmul_32x32_q8_gelu,
                &[x, &self.weight, &self.affine, &self.bias, y],
                &[self.k as u32, self.n as u32, rows as u32, self.packed_bits()],
                self.n.div_ceil(32),
                rows.div_ceil(32),
                128,
            );
        }
        true
    }

    /// Fused Vocos Q8 pwconv2 + ring residual add (`y[ring] = res_x[ring] + gamma * proj`).
    pub fn apply_q8_vocos_res(
        &self,
        p: &Pass,
        x: &Buffer,
        y: &Buffer,
        res_x: &Buffer,
        gamma: &Buffer,
        rows: usize,
        start_hop: usize,
    ) -> bool {
        if self.bits != 8 || rows < 4 {
            return false;
        }
        if let Some(nax) = p.kernels.nax() {
            if self.k.is_multiple_of(64) {
                p.dispatch(
                    &nax.matmul_32x32_q8_res,
                    &[x, &self.weight, &self.affine, &self.bias, y, res_x, gamma],
                    &[
                        self.k as u32,
                        self.n as u32,
                        rows as u32,
                        self.packed_bits(),
                        start_hop as u32,
                    ],
                    self.n.div_ceil(32),
                    rows.div_ceil(32),
                    64,
                );
                return true;
            }
        }
        let pipes = p.kernels.p();
        let (pipe, gx, gy, threads) = if rows <= 8 {
            (&pipes.matmul_8x16_q8_res, self.n.div_ceil(16), rows.div_ceil(8), 32)
        } else {
            (&pipes.matmul_16x16_q8_res, self.n.div_ceil(16), rows.div_ceil(16), 32)
        };
        p.dispatch(
            pipe,
            &[x, &self.weight, &self.affine, &self.bias, y, res_x, gamma],
            &[
                self.k as u32,
                self.n as u32,
                rows as u32,
                self.packed_bits(),
                start_hop as u32,
            ],
            gx,
            gy,
            threads,
        );
        true
    }

    /// Fused RMSNorm (+ optional residual add) + 8B/lane quad-prefetch Q8 matvec for single-token decode.
    /// Uses 256 threads (32 rows/TG, 1 half4/thread!) when n % 32 == 0, else 128 threads (16 rows/TG).
    #[allow(clippy::too_many_arguments)]
    pub fn apply_q8_rms(
        &self,
        p: &Pass,
        x_in: &Buffer,
        delta: &Buffer,
        post: &Buffer,
        norm_w: &Buffer,
        x_out: &Buffer,
        y: &Buffer,
        has_res: bool,
    ) {
        if let Some(nax) = p.kernels.nax() {
            let (rows_per_tg, threads) = if self.n.is_multiple_of(32) {
                (32, 256)
            } else {
                (16, 128)
            };
            let pipe = if self.k >= 1024 {
                &nax.q8_mv_rms_16b
            } else {
                &nax.q8_mv_rms_8b
            };
            p.dispatch(
                pipe,
                &[x_in, delta, post, norm_w, x_out, &self.weight, &self.affine, y],
                &[self.k as u32, self.n as u32, 1, u32::from(has_res)],
                self.n / rows_per_tg,
                1,
                threads,
            );
            return;
        }
        let pipes = p.kernels.p();
        let (rows_per_tg, threads) = if self.n.is_multiple_of(32) {
            (32, 256)
        } else {
            (16, 128)
        };
        p.dispatch(
            &pipes.q8_mv_rms_2r,
            &[x_in, delta, post, norm_w, x_out, &self.weight, &self.affine, y],
            &[self.k as u32, self.n as u32, 1, u32::from(has_res)],
            self.n / rows_per_tg,
            1,
            threads,
        );
    }

    /// Fused RMSNorm (+ residual add) + 8B/lane quad-prefetch Q8 gate+up + SwiGLU.
    /// Uses 256 threads (16 outputs/TG, 1 half4/thread!) when k == 1024 and ff % 16 == 0, else 128 threads (8 outputs/TG).
    #[allow(clippy::too_many_arguments)]
    pub fn apply_q8_swiglu_rms(
        &self,
        p: &Pass,
        x_in: &Buffer,
        delta: &Buffer,
        post: &Buffer,
        norm_w: &Buffer,
        x_out: &Buffer,
        y: &Buffer,
    ) {
        let ff = self.n / 2;
        if let Some(nax) = p.kernels.nax() {
            let (outs_per_tg, threads) = if ff.is_multiple_of(16) {
                (16, 256)
            } else {
                (8, 128)
            };
            let pipe = if self.k >= 1024 {
                &nax.q8_mv_swiglu_rms_16b
            } else {
                &nax.q8_mv_swiglu_rms_8b
            };
            p.dispatch(
                pipe,
                &[x_in, delta, post, norm_w, x_out, &self.weight, &self.affine, y],
                &[self.k as u32, ff as u32, 1, 1],
                ff / outs_per_tg,
                1,
                threads,
            );
            return;
        }
        let pipes = p.kernels.p();
        let (outs_per_tg, threads) = if ff.is_multiple_of(16) {
            (16, 256)
        } else {
            (8, 128)
        };
        p.dispatch(
            &pipes.q8_mv_swiglu_rms,
            &[x_in, delta, post, norm_w, x_out, &self.weight, &self.affine, y],
            &[self.k as u32, ff as u32, 1, 1],
            ff / outs_per_tg,
            1,
            threads,
        );
    }

    /// Fused Q8 gate+up + SwiGLU for prefill (rows >= 4, strict FP32 accumulation).
    pub fn apply_q8_swiglu_prefill(&self, p: &Pass, x: &Buffer, y: &Buffer, rows: usize) -> bool {
        let ff = self.n / 2;
        if self.bits != 8 || self.has_bias || rows < 4 || !self.n.is_multiple_of(2) {
            return false;
        }
        if let Some(nax) = p.kernels.nax() {
            if self.k.is_multiple_of(64) {
                p.dispatch(
                    &nax.matmul_64x64_q8_swiglu,
                    &[x, &self.weight, &self.affine, y],
                    &[self.k as u32, ff as u32, rows as u32, 8],
                    ff.div_ceil(64),
                    rows.div_ceil(64),
                    128,
                );
                return true;
            }
        }
        let pipes = p.kernels.p();
        let (pipe, gy, threads) = if rows > 32 && (rows.is_multiple_of(64) || rows % 64 > 32) {
            (&pipes.matmul_64x32_q8_swiglu, rows.div_ceil(64), 128)
        } else {
            (&pipes.matmul_32x32_q8_swiglu, rows.div_ceil(32), 64)
        };
        p.dispatch(
            pipe,
            &[x, &self.weight, &self.affine, y],
            &[self.k as u32, ff as u32, rows as u32, 8],
            ff.div_ceil(32),
            gy,
            threads,
        );
        true
    }

    /// Fused gate+up linear + SwiGLU for single-token decode (rows == 1).
    pub fn apply_swiglu(&self, p: &Pass, x: &Buffer, y: &Buffer) -> bool {
        let ff = self.n / 2;
        if self.has_bias || !self.n.is_multiple_of(2) {
            return false;
        }
        let pipes = p.kernels.p();
        let (pipe, gx, threads) = match self.bits {
            4 if ff.is_multiple_of(4) => (&pipes.q4_mv_swiglu, ff / 4, 64),
            8 if ff.is_multiple_of(8) => (&pipes.q8_mv_swiglu, ff / 8, 128),
            _ => return false,
        };
        p.dispatch(
            pipe,
            &[x, &self.weight, &self.affine, &self.bias, y],
            &[self.k as u32, ff as u32, 1, self.bits],
            gx,
            1,
            threads,
        );
        true
    }

    pub fn flow(&self, p: &Pass, x: &Buffer, y: &Buffer, noise_step: usize, silu: bool) {
        let pipes = p.kernels.p();
        if self.bits == 32 && self.k == 32 && self.n.is_multiple_of(16) && !silu {
            p.dispatch(
                &pipes.flow_input_f32,
                &[x, &self.weight, &self.bias, y],
                &[self.k as u32, self.n as u32, noise_step as u32, 0],
                self.n / 16,
                1,
                128,
            );
        } else if self.bits == 8 && self.n.is_multiple_of(8) && noise_step == 0 {
            let flags = u32::from(silu) | if self.gs16 { 2 } else { 0 };
            if let Some(nax) = p.kernels.nax() {
                if self.n.is_multiple_of(16) {
                    p.dispatch(
                        &nax.flow_mv_q8_16b,
                        &[x, &self.weight, &self.affine, &self.bias, y],
                        &[self.k as u32, self.n as u32, 0, flags],
                        self.n / 16,
                        1,
                        128,
                    );
                    return;
                }
            }
            p.dispatch(
                &pipes.flow_mv_q8_2r,
                &[x, &self.weight, &self.affine, &self.bias, y],
                &[self.k as u32, self.n as u32, 0, flags],
                self.n / 8,
                1,
                128,
            );
        } else if self.bits == 16 && self.n.is_multiple_of(8) {
            let (pipe, threads) = if self.n > 2048 {
                (&pipes.flow_mv_f16_2r, 128)
            } else {
                (&pipes.flow_mv_f16, 64)
            };
            p.dispatch(
                pipe,
                &[x, &self.weight, &self.bias, y],
                &[
                    self.k as u32,
                    self.n as u32,
                    noise_step as u32,
                    u32::from(silu),
                ],
                self.n / 8,
                1,
                threads,
            );
        } else {
            p.dispatch(
                &pipes.flow_mv,
                &[x, &self.weight, &self.affine, &self.bias, y],
                &[
                    self.k as u32,
                    self.n as u32,
                    noise_step as u32,
                    self.bits | if silu { 256 } else { 0 },
                ],
                self.n.div_ceil(4),
                1,
                128,
            );
        }
    }
}
