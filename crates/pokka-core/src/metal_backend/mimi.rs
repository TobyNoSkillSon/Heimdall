use super::{wait, Kernels, Output};
use crate::mimi::CpuMimiEncoder;
use metal::{Buffer, ComputePipelineState};
use objc::rc::autoreleasepool;
use std::sync::Mutex;

const FLAG_IN_ELU: u32 = 1;
const FLAG_BIAS: u32 = 2;
const FLAG_RES_ADD: u32 = 4;
const FLAG_OUT_ELU: u32 = 8;
const FLAG_OUT_GELU: u32 = 16;
const FLAG_LAYERSCALE_RES: u32 = 32;
const FLAG_EDGE_PAD: u32 = 64;
const FLAG_OUT_F32: u32 = 128;

struct MimiPipes {
    init_conv: ComputePipelineState,
    conv_32x32: ComputePipelineState,
    layernorm: ComputePipelineState,
    rope: ComputePipelineState,
    attention: ComputePipelineState,
}

struct GpuConv {
    weight: Buffer,
    bias: Buffer,
    c_in: usize,
    c_out: usize,
    kernel: usize,
    stride: usize,
}

struct GpuBlock {
    norm: [[Buffer; 2]; 2],
    scale: [Buffer; 2],
    qkv: Buffer,
    out: Buffer,
    up: Buffer,
    down: Buffer,
}

struct Scratch {
    cap_frames: usize,
    input_pcm: Buffer,
    buf_a: Buffer,
    buf_b: Buffer,
    buf_c: Buffer,
    out_latents: Buffer,
}

impl Scratch {
    fn new(g: &Kernels, cap_frames: usize) -> Self {
        let cap = cap_frames.max(64);
        Self {
            cap_frames: cap,
            input_pcm: g.shared_bytes(cap * 1920 * 4),
            buf_a: g.scratch(cap * 1920 * 64 * 2),
            buf_b: g.scratch(cap * 1920 * 64 * 2),
            buf_c: g.scratch(cap * 1920 * 32 * 2),
            out_latents: g.readback(cap * 32),
        }
    }
}

pub(crate) struct MimiMetalEncoder {
    g: Kernels,
    pipes: MimiPipes,
    dummy_f32: Buffer,
    input: GpuConv,
    stages: [[GpuConv; 3]; 3],
    output: GpuConv,
    blocks: [GpuBlock; 2],
    downsample: GpuConv,
    scratch: Mutex<Option<Scratch>>,
}

impl MimiMetalEncoder {
    pub fn new(cpu: &CpuMimiEncoder) -> Result<Self, String> {
        autoreleasepool(|| {
            let g = Kernels::compile(include_str!("mimi.metal"))?;
            let pipes = MimiPipes {
                init_conv: g.pipeline("mimi_init_conv")?,
                conv_32x32: g.pipeline("mimi_conv_32x32")?,
                layernorm: g.pipeline("mimi_layernorm")?,
                rope: g.pipeline("mimi_rope")?,
                attention: g.pipeline("mimi_attention")?,
            };
            let dummy_f32 = g.data(&[0f32; 4]);
            let upload_conv = |c: &crate::mimi::Conv| -> GpuConv {
                let c_out = c.weight.nrows();
                let c_in = c.weight.ncols() / c.kernel;
                let weight = g.half(c.weight.as_slice().unwrap());
                let bias = c
                    .bias
                    .as_ref()
                    .map_or_else(|| g.data(&[0f32; 4]), |b| g.data(b));
                GpuConv {
                    weight,
                    bias,
                    c_in,
                    c_out,
                    kernel: c.kernel,
                    stride: c.stride,
                }
            };
            let stages = [
                [
                    upload_conv(&cpu.stages[0][0]),
                    upload_conv(&cpu.stages[0][1]),
                    upload_conv(&cpu.stages[0][2]),
                ],
                [
                    upload_conv(&cpu.stages[1][0]),
                    upload_conv(&cpu.stages[1][1]),
                    upload_conv(&cpu.stages[1][2]),
                ],
                [
                    upload_conv(&cpu.stages[2][0]),
                    upload_conv(&cpu.stages[2][1]),
                    upload_conv(&cpu.stages[2][2]),
                ],
            ];
            let upload_block = |b: &crate::mimi::Block| GpuBlock {
                norm: [
                    [g.data(&b.norm[0].0), g.data(&b.norm[0].1)],
                    [g.data(&b.norm[1].0), g.data(&b.norm[1].1)],
                ],
                scale: [g.data(&b.scale[0]), g.data(&b.scale[1])],
                qkv: g.half(b.qkv.as_slice().unwrap()),
                out: g.half(b.out.as_slice().unwrap()),
                up: g.half(b.up.as_slice().unwrap()),
                down: g.half(b.down.as_slice().unwrap()),
            };
            Ok(Self {
                input: upload_conv(&cpu.input),
                stages,
                output: upload_conv(&cpu.output),
                blocks: [upload_block(&cpu.blocks[0]), upload_block(&cpu.blocks[1])],
                downsample: upload_conv(&cpu.downsample),
                dummy_f32,
                pipes,
                g,
                scratch: Mutex::new(None),
            })
        })
    }

    /// Stream Mimi F16 weights directly from `SafeTensors` into Metal `StorageModeShared` buffers
    /// without expanding to CPU `Vec<f32>` (saves ~37 MiB peak + `malloc` bloat).
    pub fn from_safetensors(st: &crate::safetensors::SafeTensors<'_>) -> Result<Self, String> {
        use crate::safetensors::DType;
        if st.info("mimi.encoder.init_conv1d.conv.conv.weight")?.dtype != DType::F16 {
            return Err("MimiMetalEncoder direct loader requires F16 weights".into());
        }
        autoreleasepool(|| {
            let g = Kernels::compile(include_str!("mimi.metal"))?;
            let pipes = MimiPipes {
                init_conv: g.pipeline("mimi_init_conv")?,
                conv_32x32: g.pipeline("mimi_conv_32x32")?,
                layernorm: g.pipeline("mimi_layernorm")?,
                rope: g.pipeline("mimi_rope")?,
                attention: g.pipeline("mimi_attention")?,
            };
            let dummy_f32 = g.dummy_zero.clone();
            let load_f16_buf = |name: &str, expected_shape: &[usize]| -> Result<Buffer, String> {
                let key = format!("mimi.{name}");
                let info = st.info(&key)?;
                if info.shape != expected_shape {
                    return Err(format!("invalid Mimi shape for {name}: {:?}", info.shape));
                }
                if info.dtype == DType::F16 {
                    let len = info.end - info.start;
                    let buf = g.shared_bytes(len);
                    let dst = unsafe {
                        std::slice::from_raw_parts_mut(buf.contents().cast::<u8>(), len)
                    };
                    st.read_into(&key, dst)?;
                    Ok(buf)
                } else {
                    let (_, data) = st.load_f32(&key)?;
                    Ok(g.half(&data))
                }
            };
            let load_f32_buf = |name: &str, expected_shape: &[usize]| -> Result<Buffer, String> {
                let key = format!("mimi.{name}");
                let (actual, data) = st.load_f32(&key)?;
                if actual != expected_shape {
                    return Err(format!("invalid Mimi shape for {name}: {actual:?}"));
                }
                Ok(g.data(&data))
            };
            let load_conv = |name: &str,
                             c_in: usize,
                             c_out: usize,
                             kernel: usize,
                             stride: usize,
                             has_bias: bool|
             -> Result<GpuConv, String> {
                let weight = load_f16_buf(
                    &format!("{name}.conv.conv.weight"),
                    &[c_out, kernel, c_in],
                )?;
                let bias = if has_bias {
                    load_f32_buf(&format!("{name}.conv.conv.bias"), &[c_out])?
                } else {
                    dummy_f32.clone()
                };
                Ok(GpuConv {
                    weight,
                    bias,
                    c_in,
                    c_out,
                    kernel,
                    stride,
                })
            };
            let load_stage = |i: usize, stride: usize| -> Result<[GpuConv; 3], String> {
                let d = 64 << i;
                let name = format!("encoder.layers.{i}");
                Ok([
                    load_conv(&format!("{name}.residuals.0.block.0"), d, d / 2, 3, 1, true)?,
                    load_conv(&format!("{name}.residuals.0.block.1"), d / 2, d, 1, 1, true)?,
                    load_conv(&format!("{name}.downsample"), d, d * 2, 2 * stride, stride, true)?,
                ])
            };
            let load_block = |idx: usize| -> Result<GpuBlock, String> {
                let p = format!("encoder_transformer.transformer.layers.{idx}");
                Ok(GpuBlock {
                    norm: [
                        [
                            load_f32_buf(&format!("{p}.norm1.weight"), &[512])?,
                            load_f32_buf(&format!("{p}.norm1.bias"), &[512])?,
                        ],
                        [
                            load_f32_buf(&format!("{p}.norm2.weight"), &[512])?,
                            load_f32_buf(&format!("{p}.norm2.bias"), &[512])?,
                        ],
                    ],
                    scale: [
                        load_f32_buf(&format!("{p}.layer_scale_1.scale"), &[512])?,
                        load_f32_buf(&format!("{p}.layer_scale_2.scale"), &[512])?,
                    ],
                    qkv: load_f16_buf(&format!("{p}.self_attn.in_proj.weight"), &[1536, 512])?,
                    out: load_f16_buf(&format!("{p}.self_attn.out_proj.weight"), &[512, 512])?,
                    up: load_f16_buf(&format!("{p}.gating.linear1.weight"), &[2048, 512])?,
                    down: load_f16_buf(&format!("{p}.gating.linear2.weight"), &[512, 2048])?,
                })
            };
            let input = load_conv("encoder.init_conv1d", 1, 64, 7, 1, true)?;
            let stages = [load_stage(0, 4)?, load_stage(1, 5)?, load_stage(2, 6)?];
            let output = load_conv("encoder.final_conv1d", 512, 512, 3, 1, true)?;
            let blocks = [load_block(0)?, load_block(1)?];
            let downsample = load_conv("downsample.conv", 512, 32, 32, 16, false)?;
            Ok(Self {
                input,
                stages,
                output,
                blocks,
                downsample,
                dummy_f32,
                pipes,
                g,
                scratch: Mutex::new(None),
            })
        })
    }

    pub fn encode(&self, samples: &[f32]) -> Result<Vec<f32>, String> {
        let n_samples = samples.len();
        let frames = n_samples.div_ceil(1920);
        let t0 = frames * 1920;
        let t3 = frames * 16;

        let mut guard = self
            .scratch
            .lock()
            .map_err(|_| "Metal Mimi scratch mutex poisoned".to_string())?;
        if guard.as_ref().is_none_or(|s| s.cap_frames < frames) {
            *guard = Some(Scratch::new(&self.g, frames));
        }
        let sc = guard.as_ref().unwrap();

        // SAFETY: scratch is exclusively held under the mutex and no GPU work is in flight.
        let dst = unsafe {
            std::slice::from_raw_parts_mut(sc.input_pcm.contents().cast::<f32>(), n_samples)
        };
        dst.copy_from_slice(samples);

        let res = autoreleasepool(|| {
            let sc = guard.as_ref().unwrap();
            let cmd = self.g.queue.new_command_buffer();
            self.g.encode(cmd, |p| {
                let run_conv = |c: &GpuConv,
                                x: &Buffer,
                                res: &Buffer,
                                y_half: &Buffer,
                                y_f32: &Buffer,
                                t_out: usize,
                                flags: u32| {
                    p.dispatch(
                        &self.pipes.conv_32x32,
                        &[x, &c.weight, &c.bias, res, y_half, y_f32],
                        &[
                            c.c_in as u32,
                            c.c_out as u32,
                            c.kernel as u32,
                            c.stride as u32,
                            (c.kernel - c.stride) as u32,
                            t_out as u32,
                            flags,
                        ],
                        c.c_out / 32,
                        t_out.div_ceil(32),
                        128,
                    );
                };
                let run_linear = |w: &Buffer,
                                  bias_or_scale: &Buffer,
                                  x: &Buffer,
                                  res: &Buffer,
                                  y: &Buffer,
                                  c_in: usize,
                                  c_out: usize,
                                  rows: usize,
                                  flags: u32| {
                    p.dispatch(
                        &self.pipes.conv_32x32,
                        &[x, w, bias_or_scale, res, y, &self.dummy_f32],
                        &[
                            c_in as u32,
                            c_out as u32,
                            1,
                            1,
                            0,
                            rows as u32,
                            flags,
                        ],
                        c_out / 32,
                        rows.div_ceil(32),
                        128,
                    );
                };

                // 1. Initial Conv1d: [T0, 1] -> [T0, 64] in buf_a
                p.dispatch(
                    &self.pipes.init_conv,
                    &[&sc.input_pcm, &self.input.weight, &self.input.bias, &sc.buf_a],
                    &[n_samples as u32, t0 as u32],
                    t0.div_ceil(16),
                    1,
                    64,
                );

                // 2. Three SEANet residual + downsample stages: buf_a -> ... -> buf_a
                let mut t = t0;
                for [a, b, down] in &self.stages {
                    run_conv(
                        a,
                        &sc.buf_a,
                        &sc.buf_a,
                        &sc.buf_c,
                        &self.dummy_f32,
                        t,
                        FLAG_IN_ELU | FLAG_BIAS | FLAG_OUT_ELU,
                    );
                    run_conv(
                        b,
                        &sc.buf_c,
                        &sc.buf_a,
                        &sc.buf_b,
                        &self.dummy_f32,
                        t,
                        FLAG_BIAS | FLAG_RES_ADD | FLAG_OUT_ELU,
                    );
                    t /= down.stride;
                    run_conv(
                        down,
                        &sc.buf_b,
                        &sc.buf_b,
                        &sc.buf_a,
                        &self.dummy_f32,
                        t,
                        FLAG_BIAS,
                    );
                }

                // 3. Final encoder Conv1d: [T3, 512] in buf_a -> [T3, 512] in buf_b
                run_conv(
                    &self.output,
                    &sc.buf_a,
                    &sc.buf_a,
                    &sc.buf_b,
                    &self.dummy_f32,
                    t3,
                    FLAG_IN_ELU | FLAG_BIAS,
                );

                // 4. Two Encoder Transformer blocks (ping-pong x between buf_b and buf_a)
                let mut cur_x = &sc.buf_b;
                let mut cur_tmp = &sc.buf_a;
                for blk in &self.blocks {
                    // Attention sublayer
                    p.dispatch(
                        &self.pipes.layernorm,
                        &[cur_x, &blk.norm[0][0], &blk.norm[0][1], cur_tmp],
                        &[],
                        t3,
                        1,
                        128,
                    );
                    run_linear(
                        &blk.qkv,
                        &self.dummy_f32,
                        cur_tmp,
                        cur_tmp,
                        &sc.buf_c,
                        512,
                        1536,
                        t3,
                        0,
                    );
                    p.dispatch(&self.pipes.rope, &[&sc.buf_c], &[], 16, t3, 32);
                    p.dispatch(
                        &self.pipes.attention,
                        &[&sc.buf_c, cur_tmp],
                        &[t3 as u32],
                        8,
                        t3.div_ceil(4),
                        256,
                    );
                    run_linear(
                        &blk.out,
                        &blk.scale[0],
                        cur_tmp,
                        cur_x,
                        &sc.buf_c,
                        512,
                        512,
                        t3,
                        FLAG_LAYERSCALE_RES,
                    );

                    // MLP sublayer (updated x is now in buf_c)
                    p.dispatch(
                        &self.pipes.layernorm,
                        &[&sc.buf_c, &blk.norm[1][0], &blk.norm[1][1], cur_tmp],
                        &[],
                        t3,
                        1,
                        128,
                    );
                    run_linear(
                        &blk.up,
                        &self.dummy_f32,
                        cur_tmp,
                        cur_tmp,
                        cur_x,
                        512,
                        2048,
                        t3,
                        FLAG_OUT_GELU,
                    );
                    run_linear(
                        &blk.down,
                        &blk.scale[1],
                        cur_x,
                        &sc.buf_c,
                        cur_tmp,
                        2048,
                        512,
                        t3,
                        FLAG_LAYERSCALE_RES,
                    );
                    std::mem::swap(&mut cur_x, &mut cur_tmp);
                }

                // 5. Final latent downsampler: [T3, 512] in cur_x -> [frames, 32] f32 in out_latents
                run_conv(
                    &self.downsample,
                    cur_x,
                    cur_x,
                    cur_tmp,
                    &sc.out_latents,
                    frames,
                    FLAG_EDGE_PAD | FLAG_OUT_F32,
                );
            });
            cmd.commit();
            wait(cmd)?;
            Ok(Output::read(&sc.out_latents, 0, frames * 32).to_vec())
        });
        // Release ~30-77 MiB GPU scratch immediately after voice-clone encoding.
        *guard = None;
        res
    }
}
