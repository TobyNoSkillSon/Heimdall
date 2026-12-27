use super::kernels::{Kernels, Linear, Pass};
use crate::PokkaModel;
use half::f16;
use metal::Buffer;

pub(super) struct Layer {
    pub(super) norm: Buffer,
    pub(super) post: Buffer,
    pub(super) ff_norm: Buffer,
    pub(super) ff_post: Buffer,
    pub(super) q: Buffer,
    pub(super) k: Buffer,
    pub(super) lambda: Buffer,
    pub(super) keys: Buffer,
    pub(super) values: Buffer,
    pub(super) qkv: Linear,
    pub(super) output: Linear,
    pub(super) up: Linear,
    pub(super) down: Linear,
}

pub(super) struct Transformer {
    pub(super) layers: Vec<Layer>,
    pub(super) d: usize,
    pub(super) kv: usize,
    pub(super) ff: usize,
    pub(super) max_cap: usize,
    pub(super) kv_cap: usize,
    pub(super) prefill_cap: usize,
    pub(super) needs_mid: bool,
    pub(super) rotary: usize,
    speaker: Linear,
    input: Linear,
    output_norm: Buffer,
    z: Option<Linear>,
    bos_before_voice: Buffer,
    embed_table: Buffer,
    embed_rows: usize,
    voice_staging: Buffer,
    id_staging: Buffer,
    pub(super) x: Buffer,
    pub(super) x2: Buffer,
    pub(super) norm: Buffer,
    /// Shared between `proj` (width `2*(d+kv)`) and `act` (width `ff`), which are strictly disjoint.
    pub(super) proj_act: Buffer,
    pub(super) first: Buffer,
    pub(super) attn: Buffer,
    pub(super) delta: Buffer,
    pub(super) mid: Buffer,
}
impl Transformer {
    fn validate_layers(m: &PokkaModel) -> Result<(), String> {
        let arch = &m.config.arch;
        let d = arch.d_model;
        let kv = arch.num_kv_heads * 64;
        let ff = arch.dim_feedforward;
        for l in &m.transformer.layers {
            let a = &l.self_attn;
            if !a.gated_attn
                || l.norm1.len() != d
                || l.norm2.len() != d
                || l.norm1_post.as_ref().map_or(true, |v| v.len() != d)
                || l.norm2_post.as_ref().map_or(true, |v| v.len() != d)
                || a.q_norm.as_ref().map_or(true, |v| v.len() != 64)
                || a.k_norm.as_ref().map_or(true, |v| v.len() != 64)
                || a.v_res_lam.as_ref().is_some_and(|v| v.len() != kv / 64)
                || a.in_proj.in_dim != d
                || a.in_proj.out_dim != 2 * (d + kv)
                || (a.out_proj.in_dim, a.out_proj.out_dim) != (d, d)
                || (l.linear1.in_dim, l.linear1.out_dim) != (d, 2 * ff)
                || (l.linear2.in_dim, l.linear2.out_dim) != (ff, d)
            {
                return Err("unsupported transformer layout".into());
            }
        }
        Ok(())
    }

    fn upload_layer(
        g: &Kernels,
        l: &crate::transformer::V4TransformerLayer,
        d: usize,
        kv: usize,
        cap: usize,
    ) -> Result<Layer, String> {
        let a = &l.self_attn;
        let matrix = |lin| Linear::new(g, lin, false);
        let norm = |v: &Option<Vec<f32>>, size| {
            v.as_ref()
                .filter(|x| x.len() == size)
                .map(|x| g.data(x))
                .ok_or("unsupported normalization layout")
        };
        Ok(Layer {
            norm: g.data(&l.norm1),
            post: norm(&l.norm1_post, d)?,
            ff_norm: g.data(&l.norm2),
            ff_post: norm(&l.norm2_post, d)?,
            q: norm(&a.q_norm, 64)?,
            k: norm(&a.k_norm, 64)?,
            lambda: match &a.v_res_lam {
                Some(v) if v.len() == kv / 64 => g.data(v),
                None => g.data(&vec![0f32; kv / 64]),
                _ => return Err("invalid value residual".into()),
            },
            keys: g.scratch(cap * kv * 2),
            values: g.scratch(cap * kv * 2),
            qkv: matrix(&a.in_proj)?,
            output: matrix(&a.out_proj)?,
            up: matrix(&l.linear1)?,
            down: matrix(&l.linear2)?,
        })
    }

    pub fn new(g: &Kernels, m: &PokkaModel, cap: usize) -> Result<Self, String> {
        Self::validate_layers(m)?;
        let arch = &m.config.arch;
        let d = arch.d_model;
        let kv = arch.num_kv_heads * 64;
        let kv_cap = cap.min(512).next_multiple_of(32);
        let mut layers = Vec::with_capacity(m.transformer.layers.len());
        for l in &m.transformer.layers {
            layers.push(Self::upload_layer(g, l, d, kv, kv_cap)?);
        }
        Self::finish(g, m, layers, cap, kv_cap)
    }

    /// Upload transformer weights while draining and freeing CPU layers and the
    /// embedding table immediately after each GPU buffer is populated.
    pub fn from_owned(g: &Kernels, m: &mut PokkaModel, cap: usize) -> Result<Self, String> {
        Self::validate_layers(m)?;
        let arch = &m.config.arch;
        let d = arch.d_model;
        let kv = arch.num_kv_heads * 64;
        let kv_cap = cap.min(512).next_multiple_of(32);
        let raw_layers = std::mem::take(&mut m.transformer.layers);
        let mut layers = Vec::with_capacity(raw_layers.len());
        for l in raw_layers {
            layers.push(Self::upload_layer(g, &l, d, kv, kv_cap)?);
            // `l` drops here, returning each layer's CPU buffers before uploading the next.
        }
        let out = Self::finish(g, m, layers, cap, kv_cap)?;
        m.embed_weight = Vec::new();
        Ok(out)
    }

    /// Stream transformer weights + embedding table directly from `SafeTensors` into Metal buffers
    /// without constructing a CPU `PokkaModel`.
    pub fn from_safetensors(
        g: &Kernels,
        config: &crate::config::BundleConfig,
        st: &crate::safetensors::SafeTensors<'_>,
        cap: usize,
        scratch_a: &mut Vec<u8>,
        scratch_b: &mut Vec<u8>,
    ) -> Result<Self, String> {
        use crate::safetensors::DType;
        let arch = &config.arch;
        let d = arch.d_model;
        let kv = arch.num_kv_heads * 64;
        let ff = arch.dim_feedforward;
        let kv_cap = cap.min(512).next_multiple_of(32);

        let mut layers = Vec::with_capacity(arch.num_layers);
        for i in 0..arch.num_layers {
            let p = format!("flow_lm.transformer.layers.{i}");
            let (_, norm1) = st.load_f32(&format!("{p}.norm1.weight"))?;
            let (_, norm1_post) = st.load_f32(&format!("{p}.norm1_post.weight"))?;
            let (_, norm2) = st.load_f32(&format!("{p}.norm2.weight"))?;
            let (_, norm2_post) = st.load_f32(&format!("{p}.norm2_post.weight"))?;
            let (_, q_norm) = st.load_f32(&format!("{p}.self_attn.q_norm.weight"))?;
            let (_, k_norm) = st.load_f32(&format!("{p}.self_attn.k_norm.weight"))?;
            if norm1.len() != d
                || norm1_post.len() != d
                || norm2.len() != d
                || norm2_post.len() != d
                || q_norm.len() != 64
                || k_norm.len() != 64
            {
                return Err("unsupported transformer normalization layout".into());
            }
            let lam_key = format!("{p}.self_attn.v_res_logit");
            let lambda = if st.contains(&lam_key) {
                let (_, logits) = st.load_f32(&lam_key)?;
                if logits.len() != kv / 64 {
                    return Err("invalid value residual".into());
                }
                let sig: Vec<f32> = logits.into_iter().map(crate::ops::sigmoid).collect();
                g.data(&sig)
            } else {
                g.data(&vec![0f32; kv / 64])
            };
            let qkv = Linear::load_from_st(g, st, &format!("{p}.self_attn.in_proj"), false, false, false, scratch_a, scratch_b)?;
            let output = Linear::load_from_st(g, st, &format!("{p}.self_attn.out_proj"), false, false, false, scratch_a, scratch_b)?;
            let up = Linear::load_from_st(g, st, &format!("{p}.linear1"), false, false, false, scratch_a, scratch_b)?;
            let down = Linear::load_from_st(g, st, &format!("{p}.linear2"), false, false, false, scratch_a, scratch_b)?;
            if (qkv.k, qkv.n) != (d, 2 * (d + kv))
                || (output.k, output.n) != (d, d)
                || (up.k, up.n) != (d, 2 * ff)
                || (down.k, down.n) != (ff, d)
            {
                return Err("unsupported transformer layer dimensions".into());
            }
            layers.push(Layer {
                norm: g.data(&norm1),
                post: g.data(&norm1_post),
                ff_norm: g.data(&norm2),
                ff_post: g.data(&norm2_post),
                q: g.data(&q_norm),
                k: g.data(&k_norm),
                lambda,
                keys: g.scratch(kv_cap * kv * 2),
                values: g.scratch(kv_cap * kv * 2),
                qkv,
                output,
                up,
                down,
            });
        }

        // Speaker proj, input_linear, out_norm, z_proj, bos_before_voice
        let (sp_shape, sp_w) = st.load_f32("flow_lm.speaker_proj_weight")?;
        if sp_shape.len() != 2 || (sp_shape[1], sp_shape[0]) != (32, d) {
            return Err("invalid speaker_proj_weight".into());
        }
        let sp_ql = crate::ops::QLinear::from_dense(sp_shape[1], sp_shape[0], sp_w, None);
        let speaker = Linear::new(g, &sp_ql, false)?;
        let input = Linear::load_from_st(g, st, "flow_lm.input_linear", false, false, false, scratch_a, scratch_b)?;
        if (input.k, input.n) != (32, d) {
            return Err("invalid input_linear".into());
        }
        let (_, out_norm) = st.load_f32("flow_lm.out_norm.weight")?;
        if out_norm.len() != d {
            return Err("invalid out_norm".into());
        }
        let z = if arch.z_dim.is_some() && st.contains("flow_lm.z_proj.weight") {
            let zl = Linear::load_from_st(g, st, "flow_lm.z_proj", false, false, false, scratch_a, scratch_b)?;
            if (zl.k, zl.n) != (d, arch.cond_dim()) {
                return Err("invalid z_proj".into());
            }
            Some(zl)
        } else {
            None
        };
        let (_, bos_before_voice) = st.load_f32("flow_lm.bos_before_voice")?;
        if bos_before_voice.len() != d {
            return Err("invalid bos_before_voice".into());
        }

        // Direct-to-Metal embedding table read (14.8 MiB Mini / 23.75 MiB Full -> zero malloc!).
        let emb_info = st.info("flow_lm.conditioner.embed.weight")?;
        if emb_info.shape.len() != 2 || emb_info.shape[0] == 0 || emb_info.shape[1] != d {
            return Err("invalid embed_weight shape".into());
        }
        let embed_rows = emb_info.shape[0];
        let embed_table = if emb_info.dtype == DType::F16 {
            let len = emb_info.end - emb_info.start;
            let buf = g.shared_bytes(len);
            let dst = unsafe { std::slice::from_raw_parts_mut(buf.contents().cast::<u8>(), len) };
            st.read_into("flow_lm.conditioner.embed.weight", dst)?;
            buf
        } else {
            let (_, bits) = st.load_f16_bits("flow_lm.conditioner.embed.weight")?;
            g.data(&bits)
        };

        Self::finish_buffers(
            g,
            arch,
            layers,
            speaker,
            input,
            g.data(&out_norm),
            z,
            g.half(&bos_before_voice),
            embed_table,
            embed_rows,
            cap,
            kv_cap,
        )
    }

    fn finish(
        g: &Kernels,
        m: &PokkaModel,
        layers: Vec<Layer>,
        cap: usize,
        kv_cap: usize,
    ) -> Result<Self, String> {
        let arch = &m.config.arch;
        let matrix = |lin| Linear::new(g, lin, false);
        Self::finish_buffers(
            g,
            arch,
            layers,
            matrix(&m.speaker_proj)?,
            matrix(&m.input_linear)?,
            g.data(&m.out_norm),
            m.z_proj.as_ref().map(matrix).transpose()?,
            g.half(&m.bos_before_voice),
            g.data(&m.embed_weight),
            m.embed_rows,
            cap,
            kv_cap,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_buffers(
        g: &Kernels,
        arch: &crate::config::ArchConfig,
        layers: Vec<Layer>,
        speaker: Linear,
        input: Linear,
        output_norm: Buffer,
        z: Option<Linear>,
        bos_before_voice: Buffer,
        embed_table: Buffer,
        embed_rows: usize,
        cap: usize,
        kv_cap: usize,
    ) -> Result<Self, String> {
        let d = arch.d_model;
        let kv = arch.num_kv_heads * 64;
        let ff = arch.dim_feedforward;
        // `mid` (width 2*ff) is never used when all layers run fused Q8 SwiGLU.
        let needs_mid = !layers
            .iter()
            .all(|l| l.up.bits == 8 && !l.up.has_bias && l.up.n.is_multiple_of(2));
        let prefill_cap = cap.min(256).next_multiple_of(32);
        let buf = |width| g.scratch(prefill_cap * width * 2);
        let proj_act_w = (2 * (d + kv)).max(ff);
        Ok(Self {
            layers,
            d,
            kv,
            ff,
            max_cap: cap,
            kv_cap,
            prefill_cap,
            needs_mid,
            rotary: arch.rope_dims(),
            speaker,
            input,
            output_norm,
            z,
            bos_before_voice,
            embed_table,
            embed_rows,
            voice_staging: g.shared_bytes(cap * 32 * 2),
            id_staging: g.shared_bytes(cap * 4),
            x: buf(d),
            x2: g.scratch(d * 2),
            norm: buf(d),
            proj_act: buf(proj_act_w),
            first: buf(kv),
            attn: buf(d),
            delta: buf(d),
            mid: if needs_mid {
                buf(ff * 2)
            } else {
                g.dummy_zero.clone()
            },
        })
    }

    pub fn ensure_capacities(&mut self, g: &Kernels, prefill_rows: usize, total_slots: usize) {
        let need_pf = prefill_rows.next_multiple_of(64).min(self.max_cap);
        if need_pf > self.prefill_cap {
            let buf = |width| g.scratch(need_pf * width * 2);
            let proj_act_w = (2 * (self.d + self.kv)).max(self.ff);
            self.x = buf(self.d);
            self.norm = buf(self.d);
            self.proj_act = buf(proj_act_w);
            self.first = buf(self.kv);
            self.attn = buf(self.d);
            self.delta = buf(self.d);
            if self.needs_mid {
                self.mid = buf(self.ff * 2);
            }
            self.prefill_cap = need_pf;
        }
        let need_kv = total_slots.next_multiple_of(128).min(self.max_cap);
        if need_kv > self.kv_cap {
            for l in &mut self.layers {
                l.keys = g.scratch(need_kv * self.kv * 2);
                l.values = g.scratch(need_kv * self.kv * 2);
            }
            self.kv_cap = need_kv;
        }
    }

    pub fn prefill(
        &self,
        g: &Kernels,
        ids: &[u32],
        voice: &[f32],
        count: usize,
    ) -> metal::CommandBuffer {
        let cmd = g.queue.new_command_buffer();
        let d4 = self.d / 4;
        let rows = 1 + count + ids.len();
        if count > 0 {
            let padded_elems = count.next_multiple_of(32) * 32;
            // SAFETY: single-stream engine; previous stream has completed before prefill.
            let dst = unsafe {
                std::slice::from_raw_parts_mut(
                    self.voice_staging.contents().cast::<u16>(),
                    padded_elems,
                )
            };
            for (o, &v) in dst[..voice.len()].iter_mut().zip(voice) {
                *o = f16::from_f32(v).to_bits();
            }
            dst[voice.len()..padded_elems].fill(0);
        }
        if !ids.is_empty() {
            // SAFETY: single-stream engine; previous stream has completed before prefill.
            let dst = unsafe {
                std::slice::from_raw_parts_mut(self.id_staging.contents().cast::<u32>(), ids.len())
            };
            dst.copy_from_slice(ids);
        }
        g.encode(cmd, |p| {
            if count > 0 {
                self.speaker
                    .apply(p, &self.voice_staging, &self.norm, count);
            }
            p.dispatch(
                &p.kernels.p().embed_gather,
                &[
                    &self.bos_before_voice,
                    &self.norm,
                    &self.embed_table,
                    &self.id_staging,
                    &self.x,
                ],
                &[
                    d4 as u32,
                    count as u32,
                    rows as u32,
                    (self.embed_rows - 1) as u32,
                ],
                d4.div_ceil(64),
                rows,
                64,
            );
            self.run(p, rows, 0, true);
        });
        cmd.commit();
        cmd.to_owned()
    }

    fn run(&self, p: &Pass, rows: usize, slot: usize, prefix: bool) {
        let pipes = p.kernels.p();
        let d = self.d as u32;
        let rms_threads = self.d / 4;
        let fuse_rms = !prefix
            && rows == 1
            && self.d <= 1024
            && self.layers.iter().all(|l| {
                l.qkv.bits == 8
                    && !l.qkv.has_bias
                    && l.qkv.n.is_multiple_of(16)
                    && l.up.bits == 8
                    && !l.up.has_bias
                    && (l.up.n / 2).is_multiple_of(8)
            });
        if fuse_rms {
            // Double-buffered residual state (x_cur <-> x_alt): eliminates all 2*L+1 inter-layer rms dispatches!
            let mut x_cur = &self.x;
            let mut x_alt = &self.x2;
            for (i, l) in self.layers.iter().enumerate() {
                if i == 0 {
                    l.qkv.apply_q8_rms(
                        p,
                        x_cur,
                        &self.delta,
                        &l.norm,
                        &l.norm,
                        x_alt,
                        &self.proj_act,
                        false,
                    );
                } else {
                    let prev_post = &self.layers[i - 1].ff_post;
                    l.qkv.apply_q8_rms(
                        p,
                        x_cur,
                        &self.delta,
                        prev_post,
                        &l.norm,
                        x_alt,
                        &self.proj_act,
                        true,
                    );
                    std::mem::swap(&mut x_cur, &mut x_alt);
                }
                let shape = [
                    d,
                    self.kv as u32,
                    slot as u32,
                    0,
                    self.kv_cap as u32,
                    self.rotary as u32,
                    i as u32,
                    0.125f32.to_bits(),
                ];
                p.dispatch(
                    &pipes.attend_decode,
                    &[
                        &self.proj_act,
                        &l.q,
                        &l.k,
                        &l.lambda,
                        &self.first,
                        &l.keys,
                        &l.values,
                        &self.attn,
                    ],
                    &shape,
                    self.d / 64,
                    1,
                    256,
                );
                l.output.apply(p, &self.attn, &self.delta, 1);
                l.up.apply_q8_swiglu_rms(
                    p,
                    x_cur,
                    &self.delta,
                    &l.post,
                    &l.ff_norm,
                    x_alt,
                    &self.proj_act,
                );
                std::mem::swap(&mut x_cur, &mut x_alt);
                l.down.apply(p, &self.proj_act, &self.delta, 1);
            }
            let last_post = &self.layers.last().unwrap().ff_post;
            p.dispatch(
                &pipes.rms,
                &[x_cur, &self.delta, last_post, &self.output_norm, &self.norm],
                &[d, 1],
                1,
                1,
                rms_threads,
            );
            return;
        }
        let first = &self.layers[0].norm;
        p.dispatch(
            &pipes.rms,
            &[&self.x, &self.delta, first, first, &self.norm],
            &[d, 0],
            rows,
            1,
            rms_threads,
        );
        for (i, l) in self.layers.iter().enumerate() {
            l.qkv.apply(p, &self.norm, &self.proj_act, rows);
            let shape = [
                d,
                self.kv as u32,
                slot as u32,
                if prefix { rows as u32 } else { 0 },
                self.kv_cap as u32,
                self.rotary as u32,
                i as u32,
                0.125f32.to_bits(),
            ];
            if !prefix && rows == 1 {
                // Fused kv_write + decode attention (eliminates kv_write dispatch & barrier).
                p.dispatch(
                    &pipes.attend_decode,
                    &[
                        &self.proj_act,
                        &l.q,
                        &l.k,
                        &l.lambda,
                        &self.first,
                        &l.keys,
                        &l.values,
                        &self.attn,
                    ],
                    &shape,
                    self.d / 64,
                    1,
                    256,
                );
            } else {
                p.dispatch(
                    &pipes.kv_write,
                    &[&self.proj_act, &l.k, &l.lambda, &self.first, &l.keys, &l.values],
                    &shape,
                    self.kv / 64,
                    rows,
                    32,
                );
                // Prefix outputs are discarded. Only its final layer's K/V matter.
                if prefix && i + 1 == self.layers.len() {
                    break;
                }
                if prefix && rows >= 4 {
                    p.dispatch(
                        &pipes.attend_prefill,
                        &[&self.proj_act, &l.q, &l.keys, &l.values, &self.attn],
                        &shape,
                        self.d / 64,
                        rows.div_ceil(4),
                        256,
                    );
                } else {
                    p.dispatch(
                        &pipes.attend,
                        &[&self.proj_act, &l.q, &l.keys, &l.values, &self.attn],
                        &shape,
                        self.d / 64,
                        rows,
                        256,
                    );
                }
            }
            l.output.apply(p, &self.attn, &self.delta, rows);
            p.dispatch(
                &pipes.rms,
                &[&self.x, &self.delta, &l.post, &l.ff_norm, &self.norm],
                &[d, 1],
                rows,
                1,
                rms_threads,
            );
            if rows == 1 && l.up.apply_swiglu(p, &self.norm, &self.proj_act) {
                // Fused gate+up + SwiGLU directly into self.proj_act.
            } else if rows >= 4 && l.up.apply_q8_swiglu_prefill(p, &self.norm, &self.proj_act, rows) {
                // Fused prefill Q8 gate+up + SwiGLU directly into self.proj_act!
            } else {
                l.up.apply(p, &self.norm, &self.mid, rows);
                p.dispatch(
                    &pipes.swiglu,
                    &[&self.mid, &self.proj_act],
                    &[(self.ff / 4) as u32],
                    self.ff.div_ceil(256),
                    rows,
                    64,
                );
            }
            l.down.apply(p, &self.proj_act, &self.delta, rows);
            let next = self
                .layers
                .get(i + 1)
                .map_or(&self.output_norm, |l| &l.norm);
            p.dispatch(
                &pipes.rms,
                &[&self.x, &self.delta, &l.ff_post, next, &self.norm],
                &[d, 1],
                rows,
                1,
                rms_threads,
            );
        }
    }

    /// Run one autoregressive transformer step and return the half-precision
    /// conditioning buffer (`cond_dim` elements) for FlowNet & EOS.
    pub fn step(&self, p: &Pass, slot: usize, prev: &Buffer) -> &Buffer {
        self.input.apply(p, prev, &self.x, 1);
        self.run(p, 1, slot, false);
        if let Some(proj) = &self.z {
            proj.apply(p, &self.norm, &self.delta, 1);
            &self.delta
        } else {
            &self.norm
        }
    }
}
