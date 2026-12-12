//! Decider V9 mmBERT: the ModernBERT (mmBERT-base) encoder trained in `lab/decider-v9-small`, with one head per
//! question. One forward over the state text answers every question the app asks of that state: the wake (`decision`
//! send / wait / not_for_heimdall with the acknowledgement pick `ack`), `suggest` and the screen-command check
//! (`command`, its own forward: the training rows put a marker line before the text).
//!
//! A port of `lab/decider-v9-small/modernbert.py` (`encode`, `pool`, `head_logits`) op for op, at the checkpoint's
//! own BF16 (heads in float32), on one row padded to a multiple of 64 as the trainer's batches are:
//! - embeddings: token table, LayerNorm without bias;
//! - 22 pre-norm layers (layer 0 has no attention norm); every third layer (0, 3, ..) global attention, the others
//!   local (a key is seen when |i - j| <= 64), computed block-wise as the trainer does; RoPE (NeoX) theta 160,000;
//! - GeGLU MLP with the exact (erf) GELU; final LayerNorm; mean pooling over the real tokens;
//! - heads: dense, GELU, LayerNorm, linear; one temperature from `calibration.json` for every head.
//! Input: `<bos> text <eos>` with the checkpoint's tokenizer (`prep.py`); a command check reads
//! `Screen question: take a screenshot\n` or `Screen question: look at screen\n` before the text.

use crate::model::e;
use anyhow::{anyhow, bail, Context, Result};
use mlx_rs::{error::Exception, fast, ops, Array, Dtype};
use serde_json::{json, Map, Value};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;

type R<T> = std::result::Result<T, Exception>;

pub const HEADS: [&str; 4] = ["decision", "ack", "suggest", "command"];
const BOS: u32 = 2;
const EOS: u32 = 1;
const ROUND: usize = 64;
/// The longest input the training rows had (`datasets/v9-mmbert`: 3,584 with `<bos>` and `<eos>`) plus a marker.
pub const MAX_TOKENS: usize = 3648;
pub const MARK_SCREENSHOT: &str = "Screen question: take a screenshot";
pub const MARK_LOOK: &str = "Screen question: look at screen";

/// Whether a checkpoint folder holds a ModernBERT decider (config.json `model_type` "modernbert").
pub fn is_mmbert(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join("config.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .is_some_and(|v| v["model_type"] == "modernbert")
}

struct Config {
    hidden: i32,
    heads: i32,
    head_dim: i32,
    layers: usize,
    inter: i32,
    eps: f32,
    every: usize,
    half: i32,
    theta_global: f32,
    theta_local: f32,
    pad: u32,
}

impl Config {
    fn from(v: &Value) -> Result<Self> {
        let n = |k: &str| v[k].as_i64().with_context(|| format!("config.json: {k}"));
        let hidden = n("hidden_size")? as i32;
        let heads = n("num_attention_heads")? as i32;
        let theta_global = v["global_rope_theta"].as_f64().unwrap_or(160000.0) as f32;
        Ok(Self {
            hidden,
            heads,
            head_dim: hidden / heads,
            layers: n("num_hidden_layers")? as usize,
            inter: n("intermediate_size")? as i32,
            eps: v["norm_eps"].as_f64().unwrap_or(1e-5) as f32,
            every: v["global_attn_every_n_layers"].as_u64().unwrap_or(3) as usize,
            half: (v["local_attention"].as_i64().unwrap_or(128) / 2) as i32,
            theta_global,
            theta_local: v["local_rope_theta"].as_f64().map(|t| t as f32).unwrap_or(theta_global),
            pad: v["pad_token_id"].as_u64().unwrap_or(0) as u32,
        })
    }
    fn is_global(&self, i: usize) -> bool {
        i % self.every == 0
    }
}

/// One forward's calibrated probabilities per head, and the tokens it read.
#[derive(Clone, Debug)]
pub struct Heads {
    pub probs: HashMap<String, Vec<f32>>,
    pub logits: HashMap<String, Vec<f32>>,
    pub tokens: usize,
}

pub struct MmBert {
    cfg: Config,
    p: HashMap<String, Array>,
    pub classes: HashMap<String, Vec<String>>,
    tok: tokenizers::Tokenizer,
    pub temperature: f64,
    /// The trunk's compute type: `COMPUTE` unless D1E_MMBERT_DTYPE says "bf16" or "fp16".
    pub dtype: Dtype,
    /// The last text's heads: the app asks the wake and then the suggest question of the same state.
    last: RefCell<Option<(String, Heads)>>,
}

fn sc(v: f32, dt: Dtype) -> R<Array> {
    Array::from_f32(v).as_dtype(dt)
}

/// a[start:stop] along `axis`.
fn sl(a: &Array, axis: i32, start: i32, stop: i32) -> R<Array> {
    a.take_axis(Array::arange::<_, i32>(start, stop, 1)?, axis)
}

fn ln(x: &Array, w: &Array, eps: f32) -> R<Array> {
    fast::layer_norm(x, Some(w), None, eps)
}

fn lin(x: &Array, w: &Array) -> R<Array> {
    ops::matmul(x, w.t())
}

/// The exact GELU, in the input's dtype (modernbert.py `_gelu`).
fn gelu(x: &Array) -> R<Array> {
    let dt = x.dtype();
    let inner = ops::erf(x.divide(sc(std::f32::consts::SQRT_2, dt)?)?)?.add(sc(1.0, dt)?)?;
    x.multiply(sc(0.5, dt)?)?.multiply(inner)
}

/// The trunk's compute type by default: the checkpoint is BF16; see `MmBert::load`.
pub const COMPUTE: Dtype = Dtype::Bfloat16;

pub fn compute_from_env() -> Dtype {
    match std::env::var("D1E_MMBERT_DTYPE").as_deref() {
        Ok("fp16") => Dtype::Float16,
        Ok("bf16") => Dtype::Bfloat16,
        _ => COMPUTE,
    }
}

impl MmBert {
    pub fn load(dir: &Path) -> Result<Self> {
        Self::load_with(dir, compute_from_env())
    }

    /// `dtype`: the trunk's weights and activations (BF16 or FP16); the heads run in float32.
    pub fn load_with(dir: &Path, dtype: Dtype) -> Result<Self> {
        if !matches!(dtype, Dtype::Bfloat16 | Dtype::Float16) {
            bail!("the trunk runs in BF16 or FP16, not {dtype:?}");
        }
        let config: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("config.json"))?).context("config.json")?;
        let cfg = Config::from(&config)?;
        let mut classes = HashMap::new();
        for h in HEADS {
            let list: Vec<String> = config["decider"]["classes"][h]
                .as_array()
                .with_context(|| format!("config.json: decider.classes.{h}"))?
                .iter()
                .map(|v| v.as_str().map(str::to_owned).context("class name"))
                .collect::<Result<_>>()?;
            classes.insert(h.to_string(), list);
        }
        let path = dir.join("model.safetensors");
        let all = Array::load_safetensors(&path).map_err(|err| anyhow!("{}: {err}", path.display()))?;
        let mut p = HashMap::new();
        for (k, v) in all {
            let v = if k.starts_with("heads.") { v.as_dtype(Dtype::Float32).map_err(e)? } else { v.as_dtype(dtype).map_err(e)? };
            p.insert(k, v);
        }
        for h in HEADS {
            let k = format!("heads.{h}.out.weight");
            let rows = p.get(&k).with_context(|| format!("{} has no {k}", path.display()))?.shape()[0] as usize;
            if rows != classes[h].len() {
                bail!("{k}: {rows} rows for {} classes", classes[h].len());
            }
        }
        for k in ["model.embeddings.tok_embeddings.weight", "model.embeddings.norm.weight", "model.final_norm.weight"] {
            p.get(k).with_context(|| format!("{} has no {k}", path.display()))?;
        }
        for i in 0..cfg.layers {
            for n in ["attn.Wqkv.weight", "attn.Wo.weight", "mlp_norm.weight", "mlp.Wi.weight", "mlp.Wo.weight"] {
                let k = format!("model.layers.{i}.{n}");
                p.get(&k).with_context(|| format!("{} has no {k}", path.display()))?;
            }
        }
        mlx_rs::transforms::eval(p.values()).map_err(e)?;
        let tok = tokenizers::Tokenizer::from_file(dir.join("tokenizer.json")).map_err(|err| anyhow!("tokenizer.json: {err}"))?;
        let temperature = crate::Calibration::load(dir)?.default;
        Ok(Self { cfg, p, classes, tok, temperature, dtype, last: RefCell::new(None) })
    }

    fn w(&self, k: &str) -> &Array {
        &self.p[k]
    }

    /// `<bos> text <eos>` ids, as prep.py builds them.
    pub fn ids(&self, text: &str) -> Result<Vec<u32>> {
        let enc = self.tok.encode(text, false).map_err(|err| anyhow!("tokenizer: {err}"))?;
        let mut ids = Vec::with_capacity(enc.get_ids().len() + 2);
        ids.push(BOS);
        ids.extend_from_slice(enc.get_ids());
        ids.push(EOS);
        Ok(ids)
    }

    /// Tokens the forward reads for `text` (with `<bos>` and `<eos>`): what the app's window fit counts.
    pub fn count(&self, text: &str) -> Result<usize> {
        Ok(self.tok.encode(text, false).map_err(|err| anyhow!("tokenizer: {err}"))?.get_ids().len() + 2)
    }

    fn local_blocks(&self, q: &Array, k: &Array, v: &Array, valid: &Array, scale: f32) -> R<Array> {
        let (b, h, t, d) = (q.shape()[0], q.shape()[1], q.shape()[2], q.shape()[3]);
        let half = self.cfg.half;
        let n = t / half;
        let qb = q.reshape(&[b, h, n, half, d])?;
        let zk = ops::zeros_dtype(&[b, h, half, d], k.dtype())?;
        let kp = ops::concatenate(&[&zk, k, &zk], 2)?.reshape(&[b, h, n + 2, half, d])?;
        let vp = ops::concatenate(&[&zk, v, &zk], 2)?.reshape(&[b, h, n + 2, half, d])?;
        let three = |a: &Array, axis: i32, len: i32| -> R<Array> {
            ops::concatenate(&[sl(a, 2, 0, len - 2)?, sl(a, 2, 1, len - 1)?, sl(a, 2, 2, len)?], axis)
        };
        let kb = three(&kp, 3, n + 2)?; // (B, H, n, 3*half, D)
        let vb = three(&vp, 3, n + 2)?;
        let s = qb.multiply(sc(scale, q.dtype())?)?.matmul(kb.swap_axes(-1, -2)?)?; // (B, H, n, half, 3*half)
        let zb = ops::zeros_dtype(&[b, half], Dtype::Bool)?;
        let vpad = ops::concatenate(&[&zb, valid, &zb], 1)?.reshape(&[b, n + 2, half])?;
        let kvalid = ops::concatenate(&[sl(&vpad, 1, 0, n)?, sl(&vpad, 1, 1, n + 1)?, sl(&vpad, 1, 2, n + 2)?], 2)?; // (B, n, 3*half)
        let qi = Array::arange::<_, i32>(0, half, 1)?.reshape(&[half, 1])?;
        let kj = Array::arange::<_, i32>(0, 3 * half, 1)?.subtract(Array::from_int(half))?.reshape(&[1, 3 * half])?;
        let near = ops::abs(qi.subtract(&kj)?)?.le(Array::from_int(half))?; // (half, 3*half)
        let keep = near.reshape(&[1, 1, 1, half, 3 * half])?.logical_and(kvalid.reshape(&[b, 1, n, 1, 3 * half])?)?;
        let s = ops::select(&keep, &s, sc(-1e9, s.dtype())?)?;
        let p = ops::softmax_axis(s.as_dtype(Dtype::Float32)?, -1, None)?.as_dtype(v.dtype())?;
        p.matmul(&vb)?.reshape(&[b, h, t, d])
    }

    fn layer(&self, i: usize, x: &Array, valid: &Array, keep_global: &Array) -> R<Array> {
        let c = &self.cfg;
        let pre = format!("model.layers.{i}.");
        let (b, t) = (x.shape()[0], x.shape()[1]);
        let h = if i == 0 { x.clone() } else { ln(x, self.w(&format!("{pre}attn_norm.weight")), c.eps)? };
        let qkv = lin(&h, self.w(&format!("{pre}attn.Wqkv.weight")))?.reshape(&[b, t, 3, c.heads, c.head_dim])?;
        let parts = ops::split_equal(&qkv, 3, 2)?;
        let mut qkv: Vec<Array> = Vec::with_capacity(3);
        for part in parts {
            qkv.push(part.reshape(&[b, t, c.heads, c.head_dim])?.transpose_axes(&[0, 2, 1, 3])?);
        }
        let theta = if c.is_global(i) { c.theta_global } else { c.theta_local };
        let q = fast::rope(&qkv[0], c.head_dim, false, Some(theta), 1.0, 0, None)?;
        let k = fast::rope(&qkv[1], c.head_dim, false, Some(theta), 1.0, 0, None)?;
        let v = &qkv[2];
        let scale = (c.head_dim as f32).powf(-0.5);
        let a = if c.is_global(i) {
            fast::scaled_dot_product_attention(&q, &k, v, scale, keep_global, None::<&Array>)?
        } else {
            self.local_blocks(&q, &k, v, valid, scale)?
        };
        let a = a.transpose_axes(&[0, 2, 1, 3])?.reshape(&[b, t, c.hidden])?;
        let x = x.add(lin(&a, self.w(&format!("{pre}attn.Wo.weight")))?)?;
        let h = ln(&x, self.w(&format!("{pre}mlp_norm.weight")), c.eps)?;
        let u = lin(&h, self.w(&format!("{pre}mlp.Wi.weight")))?;
        let ig = ops::split_at_indices(&u, &[c.inter], -1)?;
        x.add(lin(&gelu(&ig[0])?.multiply(&ig[1])?, self.w(&format!("{pre}mlp.Wo.weight")))?)
    }

    fn head(&self, pooled: &Array, task: &str) -> R<Array> {
        let w = |n: &str| &self.p[&format!("heads.{task}.{n}")];
        let h = gelu(&lin(pooled, w("dense.weight"))?)?;
        let h = ln(&h, w("norm.weight"), self.cfg.eps)?;
        lin(&h, w("out.weight"))?.add(w("out.bias"))
    }

    /// Every head's raw logits for one row of ids (`<bos> … <eos>`).
    pub fn logits(&self, ids: &[u32]) -> Result<HashMap<String, Vec<f32>>> {
        if ids.is_empty() || ids.len() > MAX_TOKENS {
            bail!("{} tokens: the decider reads 1 to {MAX_TOKENS}", ids.len());
        }
        let t = ids.len();
        let tp = t.div_ceil(ROUND) * ROUND;
        let mut padded: Vec<i32> = ids.iter().map(|&i| i as i32).collect();
        padded.resize(tp, self.cfg.pad as i32);
        let valid_v: Vec<bool> = (0..tp).map(|j| j < t).collect();
        let run = || -> R<Vec<Array>> {
            let tp = tp as i32;
            let ids_a = Array::from_slice(&padded, &[1, tp]);
            let valid = Array::from_slice(&valid_v, &[1, tp]);
            let keep_global = valid.reshape(&[1, 1, 1, tp])?;
            let emb = self.w("model.embeddings.tok_embeddings.weight").take_axis(&ids_a, 0)?;
            let mut x = ln(&emb, self.w("model.embeddings.norm.weight"), self.cfg.eps)?;
            for i in 0..self.cfg.layers {
                x = self.layer(i, &x, &valid, &keep_global)?;
            }
            let h = ln(&x, self.w("model.final_norm.weight"), self.cfg.eps)?;
            let m = valid.as_dtype(Dtype::Float32)?.reshape(&[1, tp, 1])?;
            let pooled = h.as_dtype(Dtype::Float32)?.multiply(&m)?.sum_axis(1, None)?
                .divide(ops::maximum(m.sum_axis(1, None)?, Array::from_f32(1.0))?)?;
            HEADS.iter().map(|task| self.head(&pooled, task)).collect()
        };
        let out = run().map_err(e)?;
        mlx_rs::transforms::eval(out.iter()).map_err(e)?;
        let mut logits = HashMap::new();
        for (task, z) in HEADS.iter().zip(out) {
            logits.insert(task.to_string(), z.reshape(&[-1]).map_err(e)?.as_slice::<f32>().to_vec());
        }
        Ok(logits)
    }

    /// The heads for `text`, calibrated; the last text's are reused.
    pub fn heads(&self, text: &str) -> Result<Heads> {
        if let Some((t, h)) = self.last.borrow().as_ref() {
            if t == text {
                return Ok(h.clone());
            }
        }
        let ids = self.ids(text)?;
        let logits = self.logits(&ids)?;
        let probs = logits.iter().map(|(k, z)| (k.clone(), crate::softmax(z, self.temperature))).collect();
        let h = Heads { probs, logits, tokens: ids.len() };
        *self.last.borrow_mut() = Some((text.to_string(), h.clone()));
        Ok(h)
    }
}

fn argmax(p: &[f32]) -> usize {
    p.iter().enumerate().fold(0, |b, (i, v)| if *v > p[b] { i } else { b })
}

/// Which head a question of the app's maps to, from its options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The wake: plain send, wait, not_for_heimdall and the acknowledgement lines.
    Dispatch,
    Suggest,
    /// A screen-command check, with its marker line.
    Command(&'static str),
}

pub fn kind(q: &Value, classes: &HashMap<String, Vec<String>>) -> Result<Kind> {
    let criteria = q["criteria"].as_object().context("a question without options")?;
    let mut keys: Vec<&str> = criteria.keys().map(String::as_str).collect();
    keys.sort_unstable();
    if keys == ["no", "yes"] {
        return Ok(Kind::Suggest);
    }
    if keys == ["false_alarm", "unsure", "yes"] {
        let text = q["instructions"].as_str().unwrap_or_default().to_lowercase();
        return if text.contains("screenshot") {
            Ok(Kind::Command(MARK_SCREENSHOT))
        } else if text.contains("look at") {
            Ok(Kind::Command(MARK_LOOK))
        } else {
            bail!("this decider learned only the screenshot and look-at-screen checks")
        };
    }
    let lines = &classes["ack"];
    if ["send", "wait", "not_for_heimdall"].iter().all(|k| criteria.contains_key(*k))
        && keys.iter().all(|k| ["send", "wait", "not_for_heimdall"].contains(k) || lines.iter().any(|l| l == k && l != "none"))
    {
        return Ok(Kind::Dispatch);
    }
    bail!("this decider has no head for a question with options {keys:?}")
}

/// The wake as one choice over the question's options. The decision head's three probabilities are kept as they are;
/// the whole send probability goes to one option, the acknowledgement head's pick (plain `send` for `none`), so the
/// app's grouped send (plain send plus every line) is the head's own and its argmax is the head's.
pub fn dispatch_answer(q: &Value, h: &Heads, classes: &HashMap<String, Vec<String>>) -> Result<Value> {
    let dec = &h.probs["decision"];
    let names = &classes["decision"];
    let p = |n: &str| names.iter().position(|x| x == n).map(|i| dec[i]).context("decision class");
    let (send, wait, not) = (p("send")?, p("wait")?, p("not_for_heimdall")?);
    let ack = &h.probs["ack"];
    let line = &classes["ack"][argmax(ack)];
    let send_option = if line == "none" { "send".to_string() } else { line.clone() };
    let criteria = q["criteria"].as_object().context("options")?;
    if !criteria.contains_key(&send_option) {
        bail!("the acknowledgement {send_option:?} is not one of the question's options");
    }
    let mut dist = Map::new();
    for k in criteria.keys() {
        let v = match k.as_str() {
            "wait" => wait,
            "not_for_heimdall" => not,
            k if k == send_option => send,
            _ => 0.0,
        };
        dist.insert(k.clone(), json!(v));
    }
    let choice = match argmax(&[send, wait, not]) {
        0 => send_option,
        1 => "wait".into(),
        _ => "not_for_heimdall".into(),
    };
    Ok(json!({"choice": choice, "probabilities": Value::Object(dist)}))
}

/// A two- or three-way head as the question's choice, in the head's class names.
pub fn head_answer(q: &Value, probs: &[f32], names: &[String]) -> Result<Value> {
    let criteria = q["criteria"].as_object().context("options")?;
    let mut dist = Map::new();
    for k in criteria.keys() {
        let i = names.iter().position(|n| n == k).with_context(|| format!("option {k:?} is not a class of this head"))?;
        dist.insert(k.clone(), json!(probs[i]));
    }
    Ok(json!({"choice": names[argmax(probs)], "probabilities": Value::Object(dist)}))
}

/// One request (the app's JSON: state and questions), `stop` checked before each forward.
pub fn answer(m: &MmBert, request: &Value, stop: &dyn Fn() -> Option<&'static str>) -> Result<Value> {
    let state = crate::prompt::state_text(request.get("state").unwrap_or(&Value::Null))?;
    let questions = request.get("questions").and_then(Value::as_object).context("\"questions\" must be an object")?;
    let mut answers = Map::new();
    let mut longest = 0usize;
    let mut heads = Map::new();
    for (key, q) in questions {
        if let Some(reason) = stop() {
            bail!("{reason}");
        }
        let kind = kind(q, &m.classes).map_err(|err| anyhow!("{key}: {err}"))?;
        let text = match kind {
            Kind::Command(mark) => format!("{mark}\n{state}"),
            _ => state.clone(),
        };
        let h = m.heads(&text)?;
        longest = longest.max(h.tokens);
        let a = match kind {
            Kind::Dispatch => dispatch_answer(q, &h, &m.classes)?,
            Kind::Suggest => head_answer(q, &h.probs["suggest"], &m.classes["suggest"])?,
            Kind::Command(_) => head_answer(q, &h.probs["command"], &m.classes["command"])?,
        };
        let shown: &[&str] = match kind {
            Kind::Dispatch => &["decision", "ack"],
            Kind::Suggest => &["suggest"],
            Kind::Command(_) => &["command"],
        };
        for name in shown {
            let row: Map<String, Value> = m.classes[*name].iter().zip(&h.probs[*name]).map(|(c, p)| (c.clone(), json!(p))).collect();
            heads.insert(name.to_string(), Value::Object(row));
        }
        answers.insert(key.clone(), a);
    }
    Ok(json!({"usage": {"input_tokens": longest, "output_tokens": 0}, "answers": Value::Object(answers),
              "heads": Value::Object(heads), "backend": "mlx-mmbert",
              "precision": if m.dtype == Dtype::Float16 { "fp16" } else { "bf16" }}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn classes() -> HashMap<String, Vec<String>> {
        let mut c = HashMap::new();
        c.insert("decision".into(), vec!["send".into(), "wait".into(), "not_for_heimdall".into()]);
        c.insert("ack".into(), ["none", "on_it", "got_it"].iter().map(|s| s.to_string()).collect());
        c.insert("suggest".into(), vec!["no".into(), "yes".into()]);
        c.insert("command".into(), vec!["false_alarm".into(), "unsure".into(), "yes".into()]);
        c
    }
    fn dispatch_q() -> Value {
        json!({"type": "choice", "criteria": {"got_it": "", "not_for_heimdall": "", "on_it": "", "send": "", "wait": ""}})
    }
    fn heads(dec: [f32; 3], ack: [f32; 3]) -> Heads {
        let mut probs = HashMap::new();
        probs.insert("decision".to_string(), dec.to_vec());
        probs.insert("ack".to_string(), ack.to_vec());
        Heads { probs, logits: HashMap::new(), tokens: 10 }
    }

    #[test]
    fn questions_map_to_their_heads_by_options() {
        let c = classes();
        assert_eq!(kind(&dispatch_q(), &c).unwrap(), Kind::Dispatch);
        assert_eq!(kind(&json!({"criteria": {"no": "", "yes": ""}}), &c).unwrap(), Kind::Suggest);
        let shot = json!({"instructions": "Did the user, right now, ask Heimdall to take a screenshot?", "criteria": {"yes": "", "false_alarm": "", "unsure": ""}});
        assert_eq!(kind(&shot, &c).unwrap(), Kind::Command(MARK_SCREENSHOT));
        let look = json!({"instructions": "Did the user, right now, ask Heimdall to look at his screen?", "criteria": {"yes": "", "false_alarm": "", "unsure": ""}});
        assert_eq!(kind(&look, &c).unwrap(), Kind::Command(MARK_LOOK));
        let other = json!({"instructions": "Did the user, right now, ask Heimdall to do something?", "criteria": {"yes": "", "false_alarm": "", "unsure": ""}});
        assert!(kind(&other, &c).is_err());
        assert!(kind(&json!({"criteria": {"tab_1": "", "none": ""}}), &c).is_err(), "no tab head");
        assert!(kind(&json!({"criteria": {"send": "", "wait": "", "not_for_heimdall": "", "dance": ""}}), &c).is_err());
    }

    /// The whole send probability lands on the acknowledgement pick: the grouped send and the argmax are the head's.
    #[test]
    fn the_wake_keeps_the_decision_heads_numbers_and_puts_send_on_the_ack_pick() {
        let c = classes();
        let a = dispatch_answer(&dispatch_q(), &heads([0.6, 0.3, 0.1], [0.2, 0.7, 0.1]), &c).unwrap();
        assert_eq!(a["choice"], "on_it");
        let p = &a["probabilities"];
        assert!((p["on_it"].as_f64().unwrap() - 0.6).abs() < 1e-6 && p["send"] == 0.0 && p["got_it"] == 0.0);
        assert!((p["wait"].as_f64().unwrap() - 0.3).abs() < 1e-6);
        let a = dispatch_answer(&dispatch_q(), &heads([0.5, 0.1, 0.4], [0.9, 0.05, 0.05]), &c).unwrap();
        assert_eq!(a["choice"], "send", "ack none: plain send");
        // A send split between plain send and a line no longer loses to wait (it would, spread over 30 options).
        let a = dispatch_answer(&dispatch_q(), &heads([0.45, 0.4, 0.15], [0.5, 0.5, 0.0]), &c).unwrap();
        assert_eq!(a["choice"], "send");
        let a = dispatch_answer(&dispatch_q(), &heads([0.2, 0.1, 0.7], [0.2, 0.7, 0.1]), &c).unwrap();
        assert_eq!(a["choice"], "not_for_heimdall");
        let sum: f64 = a["probabilities"].as_object().unwrap().values().map(|v| v.as_f64().unwrap()).sum();
        assert!((sum - 1.0).abs() < 1e-6);
    }

    #[test]
    fn two_and_three_way_heads_answer_in_their_class_names() {
        let c = classes();
        let a = head_answer(&json!({"criteria": {"no": "", "yes": ""}}), &[0.8, 0.2], &c["suggest"]).unwrap();
        assert_eq!((a["choice"].as_str(), a["probabilities"]["yes"].as_f64().map(|v| (v * 10.0).round())), (Some("no"), Some(2.0)));
        let a = head_answer(&json!({"criteria": {"yes": "", "false_alarm": "", "unsure": ""}}), &[0.1, 0.1, 0.8], &c["command"]).unwrap();
        assert_eq!(a["choice"], "yes");
    }
}
