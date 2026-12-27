use super::kernels::{Kernels, Linear, Pass};
use crate::{ops::QLinear, PokkaModel};
use metal::Buffer;

// One latent produces eight 240-sample hops. Each convolution consumes
// exactly the history it needs, including the per-layer right padding.
const DIM: usize = 640;
const HOPS: usize = 8;
const RING: usize = 256;
const TILE: usize = 64; // Eight frames or the shorter EOS flush.
pub(super) struct Block {
    pub(super) kernel: Buffer,
    pub(super) bias: Buffer,
    pub(super) norm: [Buffer; 2],
    pub(super) up: Linear,
    pub(super) down: Linear,
    pub(super) gamma: Buffer,
    pub(super) history: Buffer,
    pub(super) right: usize,
}
pub(super) struct Vocos {
    pub(super) pre: Buffer,
    pub(super) bias: Buffer,
    pub(super) pre_norm: [Buffer; 2],
    pub(super) up: Linear,
    pub(super) up_norm: [Buffer; 2],
    pub(super) blocks: Vec<Block>,
    pub(super) last: [Buffer; 2],
    pub(super) head: Linear,
    pub(super) twiddle: Buffer,
    pub(super) window: Buffer,
    pub(super) tmp: Buffer,
    pub(super) norm: Buffer,
    pub(super) expanded: Buffer,
    pub(super) h: Buffer,
    pub(super) mid: Buffer,
    pub(super) spec: Buffer,
    pub(super) windows: Buffer,
}

impl Vocos {
    pub fn new(g: &Kernels, m: &PokkaModel) -> Result<Self, String> {
        let v = &m.vocos;
        let c = &v.cfg;
        if (
            c.dim,
            c.in_dim,
            c.upsample_factor,
            c.n_fft,
            c.hop_length,
            c.pre_right_pad,
            c.istft_lookahead_hops,
        ) != (640, 32, 8, 960, 240, 1, 2)
            || (c.log_mag_min, c.log_mag_max) != (-12., 6.)
            || c.lookahead_frames != 2
            || v.blocks.iter().map(|b| b.dwconv.right_pad).sum::<usize>() != 6
            || v.pre_conv.weight.len() != DIM * 96
            || v.pre_conv.bias.len() != DIM
        {
            return Err("unsupported Metal vocoder layout".into());
        }
        let norm = |w: &[f32], b: &[f32]| -> Result<_, String> {
            if w.len() != DIM || b.len() != DIM {
                return Err("invalid Vocos normalization".into());
            }
            Ok([g.data(w), g.data(b)])
        };
        let matrix = |l: &QLinear, k, n| {
            if (l.in_dim, l.out_dim) != (k, n) {
                return Err("invalid Vocos matrix".into());
            }
            Linear::new(g, l, false)
        };
        let ring = || g.scratch(RING * DIM * 2);
        let mut blocks = Vec::new();
        for (idx, b) in v.blocks.iter().enumerate() {
            if b.dwconv.weight.len() != 7 * DIM
                || b.dwconv.bias.len() != DIM
                || b.gamma.len() != DIM
            {
                return Err("invalid Vocos block".into());
            }
            blocks.push(Block {
                kernel: g.data(&v.dw_weights_t[idx]),
                bias: g.data(&b.dwconv.bias),
                norm: norm(&b.norm_w, &b.norm_b)?,
                up: matrix(&b.pwconv1, DIM, 1920)?,
                down: matrix(&b.pwconv2, 1920, DIM)?,
                gamma: g.data(&b.gamma),
                history: ring(),
                right: b.dwconv.right_pad,
            });
        }
        let twiddle: Vec<_> = (0..960)
            .flat_map(|i| {
                let (s, c) = (std::f64::consts::TAU * i as f64 / 960.).sin_cos();
                [c as f32, s as f32]
            })
            .collect();
        let buf = |width| g.scratch(TILE * width * 2);
        Ok(Self {
            pre: g.data(&v.pre_conv.weight),
            bias: g.data(&v.pre_conv.bias),
            pre_norm: norm(&v.pre_norm_w, &v.pre_norm_b)?,
            up: matrix(&v.up_proj, DIM, 5120)?,
            up_norm: norm(&v.up_norm_w, &v.up_norm_b)?,
            blocks,
            last: norm(&v.final_norm_w, &v.final_norm_b)?,
            head: matrix(&v.head, DIM, 962)?,
            twiddle: g.data(&twiddle),
            window: g.data(&v.window_norm),
            tmp: buf(DIM),
            norm: buf(DIM),
            expanded: buf(DIM),
            h: ring(),
            mid: buf(1920),
            spec: buf(962),
            windows: g.scratch(RING * 960 * 4),
        })
    }

    /// Stream Vocos weights directly from `SafeTensors` into Metal buffers without CPU `CausalVocos`.
    pub fn from_safetensors(
        g: &Kernels,
        c: &crate::config::VocosConfig,
        st: &crate::safetensors::SafeTensors<'_>,
        scratch_a: &mut Vec<u8>,
        scratch_b: &mut Vec<u8>,
    ) -> Result<Self, String> {
        let block_right_pads = if c.block_right_pads.len() == c.num_layers {
            c.block_right_pads.clone()
        } else {
            vec![0; c.num_layers]
        };
        if (
            c.dim,
            c.in_dim,
            c.upsample_factor,
            c.n_fft,
            c.hop_length,
            c.pre_right_pad,
            c.istft_lookahead_hops,
        ) != (640, 32, 8, 960, 240, 1, 2)
            || (c.log_mag_min, c.log_mag_max) != (-12., 6.)
            || c.lookahead_frames != 2
            || block_right_pads.iter().sum::<usize>() != 6
        {
            return Err("unsupported Metal vocoder layout".into());
        }
        let (_, pre_w) = st.load_f32("vocos.pre_conv.conv.weight")?;
        let (_, pre_b) = st.load_f32("vocos.pre_conv.conv.bias")?;
        if pre_w.len() != DIM * 96 || pre_b.len() != DIM {
            return Err("invalid Vocos pre_conv".into());
        }
        let load_norm = |w_key: &str, b_key: &str| -> Result<[Buffer; 2], String> {
            let (_, w) = st.load_f32(w_key)?;
            let (_, b) = st.load_f32(b_key)?;
            if w.len() != DIM || b.len() != DIM {
                return Err(format!("invalid Vocos normalization '{w_key}'"));
            }
            Ok([g.data(&w), g.data(&b)])
        };
        let pre_norm = load_norm("vocos.pre_norm.weight", "vocos.pre_norm.bias")?;
        let up = Linear::load_from_st(g, st, "vocos.up_proj", true, false, false, scratch_a, scratch_b)?;
        if (up.k, up.n) != (DIM, 5120) {
            return Err("invalid Vocos up_proj".into());
        }
        let up_norm = load_norm("vocos.up_norm.weight", "vocos.up_norm.bias")?;

        let ring = || g.scratch(RING * DIM * 2);
        let mut blocks = Vec::with_capacity(c.num_layers);
        for (i, &right) in block_right_pads.iter().enumerate() {
            let bp = format!("vocos.blocks.{i}");
            let (_, dw_w) = st.load_f32(&format!("{bp}.dwconv.conv.weight"))?;
            let (_, dw_b) = st.load_f32(&format!("{bp}.dwconv.conv.bias"))?;
            let (_, gamma) = st.load_f32(&format!("{bp}.gamma"))?;
            if dw_w.len() != 7 * DIM || dw_b.len() != DIM || gamma.len() != DIM {
                return Err("invalid Vocos block".into());
            }
            // Transpose [DIM, 7] -> [7, DIM]
            let mut wt = vec![0.0f32; 7 * DIM];
            for ch in 0..DIM {
                for ki in 0..7 {
                    wt[ki * DIM + ch] = dw_w[ch * 7 + ki];
                }
            }
            let norm = load_norm(&format!("{bp}.norm.weight"), &format!("{bp}.norm.bias"))?;
            let blk_up = Linear::load_from_st(g, st, &format!("{bp}.pwconv1"), true, false, false, scratch_a, scratch_b)?;
            let blk_down = Linear::load_from_st(g, st, &format!("{bp}.pwconv2"), true, false, false, scratch_a, scratch_b)?;
            if (blk_up.k, blk_up.n) != (DIM, 1920) || (blk_down.k, blk_down.n) != (1920, DIM) {
                return Err("invalid Vocos pwconv".into());
            }
            blocks.push(Block {
                kernel: g.data(&wt),
                bias: g.data(&dw_b),
                norm,
                up: blk_up,
                down: blk_down,
                gamma: g.data(&gamma),
                history: ring(),
                right,
            });
        }

        let last = load_norm("vocos.final_norm.weight", "vocos.final_norm.bias")?;
        let head = Linear::load_from_st(g, st, "vocos.head", true, false, false, scratch_a, scratch_b)?;
        if (head.k, head.n) != (DIM, 962) {
            return Err("invalid Vocos head".into());
        }

        let twiddle: Vec<_> = (0..960)
            .flat_map(|i| {
                let (s, c) = (std::f64::consts::TAU * i as f64 / 960.).sin_cos();
                [c as f32, s as f32]
            })
            .collect();
        let inv_scale = 1.0f32 / (1.5 * 960.0f32);
        let window_norm: Vec<f32> = (0..960)
            .map(|i| {
                let w = 0.5 - 0.5 * (2.0 * std::f32::consts::PI * (i as f32) / 960.0f32).cos();
                w * inv_scale
            })
            .collect();
        let buf = |width| g.scratch(TILE * width * 2);
        Ok(Self {
            pre: g.data(&pre_w),
            bias: g.data(&pre_b),
            pre_norm,
            up,
            up_norm,
            blocks,
            last,
            head,
            twiddle: g.data(&twiddle),
            window: g.data(&window_norm),
            tmp: buf(DIM),
            norm: buf(DIM),
            expanded: buf(DIM),
            h: ring(),
            mid: buf(1920),
            spec: buf(962),
            windows: g.scratch(RING * 960 * 4),
        })
    }

    // Only outputs before the lookahead are committed. For an EOS inside
    // a speculative batch, restart at its first pending row at each layer
    // with a zero right boundary, overwriting speculative history.
    pub fn encode(
        &self,
        p: &Pass,
        frames: &Buffer,
        from: usize,
        end: usize,
        flush: bool,
        pcm: &Buffer,
    ) -> usize {
        let pipes = p.kernels.p();
        let mut start = from.saturating_sub(1);
        let mut stop = if flush { end } else { end.saturating_sub(1) };
        let rows = stop - start;
        let norm =
            |x: &Buffer, w: &[Buffer; 2], dst: &Buffer, mode: u32, start: usize, n: usize| {
                p.dispatch(
                    &pipes.voc_norm,
                    &[x, &w[0], &w[1], dst, &w[0], &w[1]],
                    &[start as u32, 0, mode, 0],
                    n,
                    1,
                    160,
                );
            };
        p.dispatch(
            &pipes.pre_conv,
            &[frames, &self.pre, &self.bias, &self.tmp],
            &[start as u32, end as u32],
            10,
            rows,
            64,
        );
        norm(&self.tmp, &self.pre_norm, &self.norm, 0, 0, rows);
        self.up.apply(p, &self.norm, &self.expanded, rows);
        start *= HOPS;
        stop *= HOPS;
        norm(
            &self.expanded,
            &self.up_norm,
            &self.h,
            3,
            start,
            stop - start,
        );
        let mut input = &self.h;
        for b in &self.blocks {
            let available = stop;
            start = start.saturating_sub(b.right);
            if !flush {
                stop = stop.saturating_sub(b.right);
            }
            let n = stop - start;
            p.dispatch(
                &pipes.voc_norm,
                &[
                    input, &b.norm[0], &b.norm[1], &self.norm, &b.kernel, &b.bias,
                ],
                &[start as u32, available as u32, 1, (6 - b.right) as u32],
                n,
                1,
                160,
            );
            if !b.up.apply_q8_gelu(p, &self.norm, &self.mid, n) {
                b.up.apply(p, &self.norm, &self.mid, n);
                p.dispatch(&pipes.gelu, &[&self.mid], &[], n * 30, 1, 64);
            }
            if !b
                .down
                .apply_q8_vocos_res(p, &self.mid, &b.history, input, &b.gamma, n, start)
            {
                b.down.apply(p, &self.mid, &self.tmp, n);
                p.dispatch(
                    &pipes.residual,
                    &[input, &self.tmp, &b.gamma, &b.history],
                    &[start as u32],
                    10,
                    n,
                    64,
                );
            }
            input = &b.history;
        }
        norm(input, &self.last, &self.norm, 2, start, stop - start);
        self.head.apply(p, &self.norm, &self.spec, stop - start);
        p.dispatch(
            &pipes.inverse_fft,
            &[&self.spec, &self.twiddle, &self.window, &self.windows],
            &[start as u32],
            stop - start,
            1,
            128,
        );
        let first = start.max(2);
        let count = (stop + if flush { 2 } else { 0 }).saturating_sub(first);
        p.dispatch(
            &pipes.overlap,
            &[&self.windows, pcm],
            &[first as u32, stop as u32],
            4,
            count,
            64,
        );
        count * 240
    }
}
