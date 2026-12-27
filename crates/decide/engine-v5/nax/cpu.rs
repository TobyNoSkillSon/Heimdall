//! Tier 2 M1-M4 compatible mmBERT decider backend using Apple Accelerate (`cblas_sgemm` / AMX).
//!
//! Runs the exact same `emb.bin` + `trunk.bin` + `layout.json` weights as Tier 1 (`libmmbert_nax.dylib`)
//! with zero GPU usage, zero V9 fallback, and zero weight inflation:
//! - `emb.bin` stays on disk; only the current prompt's token rows are read via `FileExt::read_exact_at`.
//! - `trunk.bin` stays in native INT8 (~120.5 MB resident); each linear weight is dequantized into a
//!   single reusable 3.4 MB FP32 scratch buffer right before `cblas_sgemm`.

use anyhow::{ensure, Result};
use std::{
    fs::File,
    os::unix::fs::FileExt,
    path::Path,
    sync::Mutex,
};

const HIDDEN: usize = 768;
const INTER: usize = 1152;
const HEADS: usize = 12;
const HEAD_DIM: usize = 64;
const LAYERS: usize = 22;
const GLOBAL_EVERY: usize = 3;
const LOCAL_HALF: usize = 64;
const ROPE_THETA: f32 = 160000.0;
const NORM_EPS: f32 = 1e-5;
const VOCAB_SIZE: usize = 256000;
const EMB_HEADER: u64 = 16;
const EMB_SCALES_OFFSET: u64 = EMB_HEADER + (VOCAB_SIZE as u64) * (HIDDEN as u64);

const CBLAS_ROW_MAJOR: i32 = 101;
const CBLAS_NO_TRANS: i32 = 111;
const CBLAS_TRANS: i32 = 112;

#[cfg(target_os = "macos")]
#[link(name = "Accelerate", kind = "framework")]
extern "C" {
    fn cblas_sgemm(
        order: i32,
        trans_a: i32,
        trans_b: i32,
        m: i32,
        n: i32,
        k: i32,
        alpha: f32,
        a: *const f32,
        lda: i32,
        b: *const f32,
        ldb: i32,
        beta: f32,
        c: *mut f32,
        ldc: i32,
    );
    fn vDSP_vflt8(a: *const i8, ia: isize, c: *mut f32, ic: isize, n: usize);
    fn vDSP_vsmul(a: *const f32, ia: isize, b: *const f32, c: *mut f32, ic: isize, n: usize);
}

#[cfg(not(target_os = "macos"))]
unsafe fn cblas_sgemm(
    _order: i32,
    _trans_a: i32,
    trans_b: i32,
    m: i32,
    n: i32,
    k: i32,
    alpha: f32,
    a: *const f32,
    lda: i32,
    b: *const f32,
    ldb: i32,
    beta: f32,
    c: *mut f32,
    ldc: i32,
) {
    let (m, n, k) = (m as usize, n as usize, k as usize);
    let (lda, ldb, ldc) = (lda as usize, ldb as usize, ldc as usize);
    for i in 0..m {
        for j in 0..n {
            let mut acc = 0.0f32;
            for p in 0..k {
                let av = *a.add(i * lda + p);
                let bv = if trans_b == CBLAS_TRANS {
                    *b.add(j * ldb + p)
                } else {
                    *b.add(p * ldb + j)
                };
                acc += av * bv;
            }
            let cp = c.add(i * ldc + j);
            *cp = alpha * acc + if beta == 0.0 { 0.0 } else { beta * *cp };
        }
    }
}

extern "C" {
    fn erff(x: f32) -> f32;
}

#[inline]
fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits >> 15) as u32) << 31;
    let exp = ((bits >> 10) & 0x1f) as u32;
    let mant = (bits & 0x03ff) as u32;
    let f32_bits = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let mut m = mant;
            let mut e: i32 = -14;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03ff;
            sign | (((e + 127) as u32) << 23) | (m << 13)
        }
    } else if exp == 31 {
        sign | (0xff << 23) | (mant << 13)
    } else {
        sign | ((exp + 112) << 23) | (mant << 13)
    };
    f32::from_bits(f32_bits)
}

#[inline]
fn gelu_exact(x: f32) -> f32 {
    const INV_SQRT_2: f32 = std::f32::consts::FRAC_1_SQRT_2;
    0.5 * x * (1.0 + unsafe { erff(x * INV_SQRT_2) })
}

struct LayerOffsets {
    attn_norm: usize,
    mlp_norm: usize,
    wqkv_lo_q: usize,
    wqkv_lo_s: usize,
    wqkv_hi_q: usize,
    wqkv_hi_s: usize,
    awo_q: usize,
    awo_s: usize,
    mwi_in_q: usize,
    mwi_in_s: usize,
    mwi_gt_q: usize,
    mwi_gt_s: usize,
    mwo_q: usize,
    mwo_s: usize,
}

struct HeadOffsets {
    dense: usize,
    norm: usize,
    out_w: usize,
    out_b: usize,
    n_classes: usize,
}

struct Scratch {
    w_f32: Vec<f32>,
    rope_cos: Vec<f32>,
    rope_sin: Vec<f32>,
    rope_cap: usize,
}

pub struct MmBertCpu {
    emb_file: File,
    trunk: Vec<u8>,
    emb_norm: usize,
    final_norm: usize,
    layers: Vec<LayerOffsets>,
    heads: Vec<HeadOffsets>,
    scratch: Mutex<Scratch>,
}

impl MmBertCpu {
    pub fn load(emb_path: &Path, trunk_path: &Path, table: &[u64]) -> Result<Self> {
        ensure!(table.len() == 2 + LAYERS * 14 + 4 * 5, "unexpected NAX offset table length");
        let emb_file = File::open(emb_path)?;
        let trunk = std::fs::read(trunk_path)?;
        let emb_norm = table[0] as usize;
        let final_norm = table[1] as usize;
        let mut layers = Vec::with_capacity(LAYERS);
        let mut idx = 2;
        for _ in 0..LAYERS {
            layers.push(LayerOffsets {
                attn_norm: table[idx] as usize,
                mlp_norm: table[idx + 1] as usize,
                wqkv_lo_q: table[idx + 2] as usize,
                wqkv_lo_s: table[idx + 3] as usize,
                wqkv_hi_q: table[idx + 4] as usize,
                wqkv_hi_s: table[idx + 5] as usize,
                awo_q: table[idx + 6] as usize,
                awo_s: table[idx + 7] as usize,
                mwi_in_q: table[idx + 8] as usize,
                mwi_in_s: table[idx + 9] as usize,
                mwi_gt_q: table[idx + 10] as usize,
                mwi_gt_s: table[idx + 11] as usize,
                mwo_q: table[idx + 12] as usize,
                mwo_s: table[idx + 13] as usize,
            });
            idx += 14;
        }
        let mut heads = Vec::with_capacity(4);
        for _ in 0..4 {
            heads.push(HeadOffsets {
                dense: table[idx] as usize,
                norm: table[idx + 1] as usize,
                out_w: table[idx + 2] as usize,
                out_b: table[idx + 3] as usize,
                n_classes: table[idx + 4] as usize,
            });
            idx += 5;
        }
        Ok(Self {
            emb_file,
            trunk,
            emb_norm,
            final_norm,
            layers,
            heads,
            scratch: Mutex::new(Scratch {
                w_f32: vec![0.0; INTER * HIDDEN],
                rope_cos: Vec::new(),
                rope_sin: Vec::new(),
                rope_cap: 0,
            }),
        })
    }

    #[inline]
    fn f32_slice(&self, offset: usize, len: usize) -> &[f32] {
        let bytes = &self.trunk[offset..offset + len * 4];
        unsafe { std::slice::from_raw_parts(bytes.as_ptr().cast::<f32>(), len) }
    }

    #[inline]
    fn i8_slice(&self, offset: usize, len: usize) -> &[i8] {
        let bytes = &self.trunk[offset..offset + len];
        unsafe { std::slice::from_raw_parts(bytes.as_ptr().cast::<i8>(), len) }
    }

    fn dequant_into(&self, q_off: usize, s_off: usize, rows: usize, cols: usize, out: &mut [f32]) {
        let q = self.i8_slice(q_off, rows * cols);
        let s = self.f32_slice(s_off, rows);
        #[cfg(target_os = "macos")]
        unsafe {
            vDSP_vflt8(q.as_ptr(), 1, out.as_mut_ptr(), 1, rows * cols);
            for r in 0..rows {
                let ptr = out.as_mut_ptr().add(r * cols);
                vDSP_vsmul(ptr, 1, &s[r], ptr, 1, cols);
            }
        }
        #[cfg(not(target_os = "macos"))]
        for r in 0..rows {
            let scale = s[r];
            let q_row = &q[r * cols..(r + 1) * cols];
            let o_row = &mut out[r * cols..(r + 1) * cols];
            for c in 0..cols {
                o_row[c] = (q_row[c] as f32) * scale;
            }
        }
    }

    /// `C[m, n] = A[m, k] @ W[n, k]^T` (or `+=` when `beta == 1.0`).
    fn linear_i8(
        &self,
        a: &[f32],
        m: usize,
        k: usize,
        n: usize,
        q_off: usize,
        s_off: usize,
        beta: f32,
        c: &mut [f32],
        w_scratch: &mut [f32],
    ) {
        self.dequant_into(q_off, s_off, n, k, &mut w_scratch[..n * k]);
        unsafe {
            cblas_sgemm(
                CBLAS_ROW_MAJOR,
                CBLAS_NO_TRANS,
                CBLAS_TRANS,
                m as i32,
                n as i32,
                k as i32,
                1.0,
                a.as_ptr(),
                k as i32,
                w_scratch.as_ptr(),
                k as i32,
                beta,
                c.as_mut_ptr(),
                n as i32,
            );
        }
    }

    fn layernorm_rows(&self, x: &[f32], norm_off: usize, t: usize, out: &mut [f32]) {
        let w = self.f32_slice(norm_off, HIDDEN);
        for row in 0..t {
            let src = &x[row * HIDDEN..(row + 1) * HIDDEN];
            let dst = &mut out[row * HIDDEN..(row + 1) * HIDDEN];
            let mut sum = 0.0f32;
            for &v in src {
                sum += v;
            }
            let mean = sum / (HIDDEN as f32);
            let mut var = 0.0f32;
            for &v in src {
                let d = v - mean;
                var += d * d;
            }
            let inv = 1.0 / (var / (HIDDEN as f32) + NORM_EPS).sqrt();
            for d in 0..HIDDEN {
                dst[d] = (src[d] - mean) * inv * w[d];
            }
        }
    }

    fn ensure_rope(scratch: &mut Scratch, t: usize) {
        if scratch.rope_cap >= t {
            return;
        }
        let half = HEAD_DIM / 2;
        let mut inv_freq = [0.0f32; HEAD_DIM / 2];
        for i in 0..half {
            inv_freq[i] = 1.0 / ROPE_THETA.powf((2 * i) as f32 / (HEAD_DIM as f32));
        }
        scratch.rope_cos.resize(t * half, 0.0);
        scratch.rope_sin.resize(t * half, 0.0);
        for pos in 0..t {
            let pf = pos as f32;
            for i in 0..half {
                let ang = pf * inv_freq[i];
                let (s, c) = ang.sin_cos();
                scratch.rope_cos[pos * half + i] = c;
                scratch.rope_sin[pos * half + i] = s;
            }
        }
        scratch.rope_cap = t;
    }

    fn apply_rope(vec: &mut [f32], t: usize, cos: &[f32], sin: &[f32]) {
        let half = HEAD_DIM / 2;
        for pos in 0..t {
            let c_row = &cos[pos * half..(pos + 1) * half];
            let s_row = &sin[pos * half..(pos + 1) * half];
            for h in 0..HEADS {
                let base = pos * HIDDEN + h * HEAD_DIM;
                for i in 0..half {
                    let x0 = vec[base + i];
                    let x1 = vec[base + half + i];
                    vec[base + i] = x0 * c_row[i] - x1 * s_row[i];
                    vec[base + half + i] = x1 * c_row[i] + x0 * s_row[i];
                }
            }
        }
    }

    pub fn forward(&self, ids: &[u32]) -> Result<[f32; 36]> {
        let t = ids.len();
        ensure!(t > 0, "empty token sequence");
        let mut scratch = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
        Self::ensure_rope(&mut scratch, t);

        // 1. Streaming INT8 embedding lookup (zero 197 MB RAM bloat)
        let mut emb = vec![0.0f32; t * HIDDEN];
        let mut row_i8 = [0u8; HIDDEN];
        let mut scale_bytes = [0u8; 2];
        for (pos, &id) in ids.iter().enumerate() {
            ensure!((id as usize) < VOCAB_SIZE, "token id out of range");
            let id64 = id as u64;
            self.emb_file
                .read_exact_at(&mut row_i8, EMB_HEADER + id64 * (HIDDEN as u64))?;
            self.emb_file
                .read_exact_at(&mut scale_bytes, EMB_SCALES_OFFSET + id64 * 2)?;
            let scale = f16_to_f32(u16::from_le_bytes(scale_bytes));
            let dst = &mut emb[pos * HIDDEN..(pos + 1) * HIDDEN];
            for d in 0..HIDDEN {
                dst[d] = (row_i8[d] as i8 as f32) * scale;
            }
        }

        let mut x = vec![0.0f32; t * HIDDEN];
        self.layernorm_rows(&emb, self.emb_norm, t, &mut x);
        drop(emb);

        let mut h_norm = vec![0.0f32; t * HIDDEN];
        let mut qkv_lo = vec![0.0f32; t * INTER];
        let mut qkv_hi = vec![0.0f32; t * INTER];
        let mut q = vec![0.0f32; t * HIDDEN];
        let mut k = vec![0.0f32; t * HIDDEN];
        let mut v = vec![0.0f32; t * HIDDEN];
        let mut attn_out = vec![0.0f32; t * HIDDEN];
        let mut scores = vec![0.0f32; t];
        let mut mwi_in = vec![0.0f32; t * INTER];
        let mut mwi_gt = vec![0.0f32; t * INTER];

        let scale = 1.0f32 / (HEAD_DIM as f32).sqrt();

        for (li, layer) in self.layers.iter().enumerate() {
            let attn_input: &[f32] = if li == 0 {
                &x
            } else {
                self.layernorm_rows(&x, layer.attn_norm, t, &mut h_norm);
                &h_norm
            };

            self.linear_i8(
                attn_input,
                t,
                HIDDEN,
                INTER,
                layer.wqkv_lo_q,
                layer.wqkv_lo_s,
                0.0,
                &mut qkv_lo,
                &mut scratch.w_f32,
            );
            self.linear_i8(
                attn_input,
                t,
                HIDDEN,
                INTER,
                layer.wqkv_hi_q,
                layer.wqkv_hi_s,
                0.0,
                &mut qkv_hi,
                &mut scratch.w_f32,
            );

            // Unpack dual-RoPE split:
            // wqkv_lo = [Q_lo (12*32), K_lo (12*32), V_lo (12*32)]
            // wqkv_hi = [Q_hi (12*32), K_hi (12*32), V_hi (12*32)]
            let half = HEAD_DIM / 2;
            let part = HEADS * half; // 384
            for pos in 0..t {
                let lo = &qkv_lo[pos * INTER..(pos + 1) * INTER];
                let hi = &qkv_hi[pos * INTER..(pos + 1) * INTER];
                let q_row = &mut q[pos * HIDDEN..(pos + 1) * HIDDEN];
                let k_row = &mut k[pos * HIDDEN..(pos + 1) * HIDDEN];
                let v_row = &mut v[pos * HIDDEN..(pos + 1) * HIDDEN];
                for h in 0..HEADS {
                    let hd = h * HEAD_DIM;
                    let hh = h * half;
                    q_row[hd..hd + half].copy_from_slice(&lo[hh..hh + half]);
                    q_row[hd + half..hd + HEAD_DIM].copy_from_slice(&hi[hh..hh + half]);
                    k_row[hd..hd + half].copy_from_slice(&lo[part + hh..part + hh + half]);
                    k_row[hd + half..hd + HEAD_DIM].copy_from_slice(&hi[part + hh..part + hh + half]);
                    v_row[hd..hd + half].copy_from_slice(&lo[2 * part + hh..2 * part + hh + half]);
                    v_row[hd + half..hd + HEAD_DIM].copy_from_slice(&hi[2 * part + hh..2 * part + hh + half]);
                }
            }

            Self::apply_rope(&mut q, t, &scratch.rope_cos, &scratch.rope_sin);
            Self::apply_rope(&mut k, t, &scratch.rope_cos, &scratch.rope_sin);

            // Multi-head attention (global every 3 layers, local |i-j| <= 64 otherwise)
            let is_global = li % GLOBAL_EVERY == 0;
            attn_out.fill(0.0);
            for head in 0..HEADS {
                let h_off = head * HEAD_DIM;
                for qi in 0..t {
                    let (k_start, k_end) = if is_global {
                        (0, t)
                    } else {
                        (qi.saturating_sub(LOCAL_HALF), (qi + LOCAL_HALF + 1).min(t))
                    };
                    let q_vec = &q[qi * HIDDEN + h_off..qi * HIDDEN + h_off + HEAD_DIM];
                    let mut max_s = f32::NEG_INFINITY;
                    for ki in k_start..k_end {
                        let k_vec = &k[ki * HIDDEN + h_off..ki * HIDDEN + h_off + HEAD_DIM];
                        let mut dot = 0.0f32;
                        for d in 0..HEAD_DIM {
                            dot += q_vec[d] * k_vec[d];
                        }
                        let s = dot * scale;
                        scores[ki] = s;
                        if s > max_s {
                            max_s = s;
                        }
                    }
                    let mut denom = 0.0f32;
                    for ki in k_start..k_end {
                        let e = (scores[ki] - max_s).exp();
                        scores[ki] = e;
                        denom += e;
                    }
                    let inv_denom = 1.0 / denom;
                    let o_vec = &mut attn_out[qi * HIDDEN + h_off..qi * HIDDEN + h_off + HEAD_DIM];
                    for ki in k_start..k_end {
                        let p = scores[ki] * inv_denom;
                        let v_vec = &v[ki * HIDDEN + h_off..ki * HIDDEN + h_off + HEAD_DIM];
                        for d in 0..HEAD_DIM {
                            o_vec[d] += p * v_vec[d];
                        }
                    }
                }
            }

            // Residual add: x += attn_out @ awo^T
            self.linear_i8(
                &attn_out,
                t,
                HIDDEN,
                HIDDEN,
                layer.awo_q,
                layer.awo_s,
                1.0,
                &mut x,
                &mut scratch.w_f32,
            );

            // MLP: GeGLU(mwi_in) * mwi_gt -> mwo + residual
            self.layernorm_rows(&x, layer.mlp_norm, t, &mut h_norm);
            self.linear_i8(
                &h_norm,
                t,
                HIDDEN,
                INTER,
                layer.mwi_in_q,
                layer.mwi_in_s,
                0.0,
                &mut mwi_in,
                &mut scratch.w_f32,
            );
            self.linear_i8(
                &h_norm,
                t,
                HIDDEN,
                INTER,
                layer.mwi_gt_q,
                layer.mwi_gt_s,
                0.0,
                &mut mwi_gt,
                &mut scratch.w_f32,
            );
            for i in 0..(t * INTER) {
                mwi_in[i] = gelu_exact(mwi_in[i]) * mwi_gt[i];
            }
            self.linear_i8(
                &mwi_in,
                t,
                INTER,
                HIDDEN,
                layer.mwo_q,
                layer.mwo_s,
                1.0,
                &mut x,
                &mut scratch.w_f32,
            );
        }

        // Final LayerNorm + mean pool
        self.layernorm_rows(&x, self.final_norm, t, &mut h_norm);
        let mut pooled = [0.0f32; HIDDEN];
        let inv_t = 1.0 / (t as f32);
        for pos in 0..t {
            let row = &h_norm[pos * HIDDEN..(pos + 1) * HIDDEN];
            for d in 0..HIDDEN {
                pooled[d] += row[d];
            }
        }
        for d in 0..HIDDEN {
            pooled[d] *= inv_t;
        }

        // 4 FP32 classification heads
        let mut logits = [0.0f32; 36];
        let mut out_pos = 0;
        let mut hd = [0.0f32; HIDDEN];
        let mut hn = [0.0f32; HIDDEN];
        for head in &self.heads {
            let dense = self.f32_slice(head.dense, HIDDEN * HIDDEN);
            unsafe {
                cblas_sgemm(
                    CBLAS_ROW_MAJOR,
                    CBLAS_NO_TRANS,
                    CBLAS_TRANS,
                    1,
                    HIDDEN as i32,
                    HIDDEN as i32,
                    1.0,
                    pooled.as_ptr(),
                    HIDDEN as i32,
                    dense.as_ptr(),
                    HIDDEN as i32,
                    0.0,
                    hd.as_mut_ptr(),
                    HIDDEN as i32,
                );
            }
            for v in &mut hd {
                *v = gelu_exact(*v);
            }
            self.layernorm_rows(&hd, head.norm, 1, &mut hn);
            let out_w = self.f32_slice(head.out_w, head.n_classes * HIDDEN);
            let out_b = self.f32_slice(head.out_b, head.n_classes);
            for c in 0..head.n_classes {
                let row = &out_w[c * HIDDEN..(c + 1) * HIDDEN];
                let mut dot = out_b[c];
                for d in 0..HIDDEN {
                    dot += hn[d] * row[d];
                }
                logits[out_pos + c] = dot;
            }
            out_pos += head.n_classes;
        }
        Ok(logits)
    }
}
