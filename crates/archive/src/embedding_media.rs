//! Media for the embedding worker, held in memory (SSD-write bug note 2026-12-08T00-06-09 item 2; note
//! 2026-12-07T22-26-50 item 2). Until 8 Dec every screen frame went to the worker as a full-resolution temporary PNG
//! (about 4 MB each, 141 GB a day) and every audio part as a temporary `.f32` file (27 GB a day); deleted within
//! milliseconds, they still reached the flash. Now:
//!
//! - **Frames** are resized here, before they leave the app, to the model's input size (`target_size`, 960×624 for a
//!   3456×2234 screen) with `resize_rgb`: a bit-exact port of the worker's integer bicubic (`Media.swift`, Pillow's
//!   uint8 arithmetic). The worker receives the very bytes its own resize produced from the old PNG, so vectors do not
//!   change and nothing is re-embedded. `tests/embedding_media.rs` holds the fixture that pins this against the worker.
//! - **Audio** goes as the same mono 16 kHz little-endian `f32` samples the `.f32` file held.
//! - **Stored images** (screenshot rows) go as their encoded bytes; the worker decodes them as it decoded the file.
//!
//! ## Wire format (app → worker, over the worker's stdin)
//!
//! One request = one JSON header line, then the raw bytes of its blobs, back to back, with no separator:
//!
//! ```text
//! {"id":7,"op":"batch","items":[[{"parts":[{"type":"image","blob":0,"width":960,"height":624}],...}]],"blobs":[1797120]}\n
//! <1797120 bytes: RGB, row-major, 3 bytes a pixel>
//! ```
//!
//! - `"blobs"` lists each blob's length in bytes, in order; parts name a blob by its index. A request without blobs
//!   omits the key and is byte-for-byte the old JSONL request.
//! - Part kinds: `{"type":"image","blob":k,"width":w,"height":h}` is RGB at the model size (w×h×3 bytes);
//!   `{"type":"image","blob":k}` is an encoded image (PNG/JPEG/WebP bytes); `{"type":"audio","blob":k}` is mono 16 kHz
//!   `f32` little-endian. The file forms (`"path"`) stay accepted by the worker as a fallback (lab, old callers); the
//!   app never sends them by default.
//! - Replies are unchanged: one JSON line each.
//!
//! Why stdin and not `shm_open`: the bytes cross a pipe once (14 MB for a batch of eight screens, a few ms), the
//! lifetime is the process's, and a crash leaves no named kernel object behind to leak or clean up. The app writes on
//! a dedicated thread (`embedding::Process`), so a worker still loading its weights never blocks a caller that wants
//! to cancel.
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::sync::Arc;

/// Image token budget of a still screen (`Worker.swift`: `imageRequests.append((path, 280))`).
pub const IMAGE_BUDGET: usize = 280;
/// Bound on one request's blob bytes (the worker refuses more). Eight 120 s audio parts are 61 MB.
pub const MAX_BLOB_BYTES: usize = 256 << 20;

/// The model input size of a `width`×`height` frame: `Media.targetSize` (the Gemma 4 processor's 48-pixel grid).
pub fn target_size(width: usize, height: usize, budget: usize) -> (usize, usize) {
    let scale = ((budget * 9 * 16 * 16) as f64 / (width * height) as f64).sqrt();
    let mut h = (scale * height as f64 / 48.).floor() as i64;
    let mut w = (scale * width as f64 / 48.).floor() as i64;
    if h == 0 { h = 1; w = 1.max((width / height.max(1)).min(budget) as i64); }
    if w == 0 { w = 1; h = 1.max((height / width.max(1)).min(budget) as i64); }
    (w as usize * 48, h as usize * 48)
}

/// Pillow's bicubic taps for one axis, as `Media.weights`: first source index and 22-bit integer coefficients.
fn weights(input: usize, output: usize) -> Vec<(usize, Vec<i64>)> {
    let scale = input as f64 / output as f64;
    let fs = scale.max(1.);
    let cubic = |x: f64| -> f64 {
        let x = x.abs();
        if x < 1. { return ((1.5 * x - 2.5) * x) * x + 1.; }
        if x < 2. { return (((x - 5.) * x + 8.) * x - 4.) * -0.5; }
        0.
    };
    (0..output).map(|i| {
        let center = (i as f64 + 0.5) * scale;
        // Swift's Int(Double) truncates toward zero, as `as i64` does.
        let first = 0.max((center - 2. * fs + 0.5) as i64) as usize;
        let last = (input as i64).min((center + 2. * fs + 0.5) as i64).max(first as i64) as usize;
        let taps: Vec<f64> = (first..last).map(|x| cubic((x as f64 - center + 0.5) / fs)).collect();
        let total = taps.iter().fold(0., |a, b| a + b);
        (first, taps.iter().map(|tap| {
            let value = tap / total * (1u64 << 22) as f64;
            (if value < 0. { value - 0.5 } else { value + 0.5 }) as i64
        }).collect())
    }).collect()
}

/// Flat tap table: first index, tap count, row stride and coefficients.
struct Table { first: Vec<usize>, count: Vec<usize>, stride: usize, values: Vec<i64> }
fn table(taps: Vec<(usize, Vec<i64>)>) -> Table {
    let stride = taps.iter().map(|t| t.1.len()).max().unwrap_or(0);
    let mut values = vec![0; taps.len() * stride];
    for (i, (_, t)) in taps.iter().enumerate() { values[i * stride..i * stride + t.len()].copy_from_slice(t); }
    Table { first: taps.iter().map(|t| t.0).collect(), count: taps.iter().map(|t| t.1.len()).collect(), stride, values }
}

/// Rows split over this many threads, as the worker does (each output row is independent; the result does not
/// depend on the split).
fn lanes() -> usize { std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).clamp(1, 8)) }

/// The calling thread's QoS class, which the resize threads take on: a background embedding pass stays background
/// (scoped threads otherwise start at the default class and would compete with the user's foreground work).
#[cfg(target_os = "macos")]
#[derive(Clone, Copy)]
struct Qos(libc::qos_class_t, i32);
#[cfg(target_os = "macos")]
impl Qos {
    fn current() -> Option<Self> {
        let (mut class, mut relative) = (libc::qos_class_t::QOS_CLASS_UNSPECIFIED, 0);
        // SAFETY: reads the calling thread's own class into two locals.
        let ok = unsafe { libc::pthread_get_qos_class_np(libc::pthread_self(), &mut class, &mut relative) } == 0;
        (ok && !matches!(class, libc::qos_class_t::QOS_CLASS_UNSPECIFIED)).then_some(Self(class, relative))
    }
    fn adopt(self) {
        // SAFETY: changes only the calling thread's own class.
        unsafe { libc::pthread_set_qos_class_self_np(self.0, self.1) };
    }
}
#[cfg(not(target_os = "macos"))]
#[derive(Clone, Copy)]
struct Qos;
#[cfg(not(target_os = "macos"))]
impl Qos {
    fn current() -> Option<Self> { None }
    fn adopt(self) {}
}

/// Resize interleaved RGB (`width`×`height`×3) to the model size for `budget`, bit-exact with the worker's
/// `Media.imagePixels` after its PNG decode: horizontal pass first, uint8 rounding between the passes. Returns
/// (`rgb`, out width, out height); the worker scales each byte by 1/255 itself.
pub fn resize_rgb(rgb: &[u8], width: usize, height: usize, budget: usize) -> Result<(Vec<u8>, usize, usize)> {
    ensure!(width > 0 && height > 0 && width <= 16384 && height <= 16384 && width * height <= 32_000_000, "invalid or unbounded image");
    ensure!(rgb.len() == width * height * 3, "frame holds {} bytes, not {width}×{height}×3", rgb.len());
    let (ow, oh) = target_size(width, height, budget);
    let columns = table(weights(width, ow));
    let rows = table(weights(height, oh));
    let clamp = |v: i64| (v >> 22).clamp(0, 255) as u8;
    let lanes = lanes();
    let qos = Qos::current();
    let mut horizontal = vec![0u8; height * ow * 3];
    std::thread::scope(|scope| {
        for part in split_rows(&mut horizontal, ow * 3, lanes) {
            let columns = &columns;
            scope.spawn(move || { if let Some(qos) = qos { qos.adopt() } for (y, row) in part {
                for x in 0..ow {
                    let (first, count, tap) = (columns.first[x], columns.count[x], &columns.values[x * columns.stride..]);
                    let (mut r, mut g, mut b) = (1i64 << 21, 1i64 << 21, 1i64 << 21);
                    let mut at = (y * width + first) * 3;
                    for &t in &tap[..count] {
                        r += rgb[at] as i64 * t; g += rgb[at + 1] as i64 * t; b += rgb[at + 2] as i64 * t;
                        at += 3;
                    }
                    row[x * 3] = clamp(r); row[x * 3 + 1] = clamp(g); row[x * 3 + 2] = clamp(b);
                }
            }});
        }
    });
    let mut out = vec![0u8; oh * ow * 3];
    std::thread::scope(|scope| {
        for part in split_rows(&mut out, ow * 3, lanes) {
            let (rows, horizontal) = (&rows, &horizontal);
            scope.spawn(move || { if let Some(qos) = qos { qos.adopt() } for (y, row) in part {
                let (first, count, tap) = (rows.first[y], rows.count[y], &rows.values[y * rows.stride..]);
                for x in 0..ow {
                    let (mut r, mut g, mut b) = (1i64 << 21, 1i64 << 21, 1i64 << 21);
                    let mut at = (first * ow + x) * 3;
                    for &t in &tap[..count] {
                        r += horizontal[at] as i64 * t; g += horizontal[at + 1] as i64 * t; b += horizontal[at + 2] as i64 * t;
                        at += ow * 3;
                    }
                    row[x * 3] = clamp(r); row[x * 3 + 1] = clamp(g); row[x * 3 + 2] = clamp(b);
                }
            }});
        }
    });
    Ok((out, ow, oh))
}
/// Rows of `buffer` (each `row` bytes) dealt round-robin into `lanes` groups of (row index, row).
fn split_rows(buffer: &mut [u8], row: usize, lanes: usize) -> Vec<Vec<(usize, &mut [u8])>> {
    let mut groups: Vec<Vec<(usize, &mut [u8])>> = (0..lanes).map(|_| vec![]).collect();
    for (y, chunk) in buffer.chunks_mut(row).enumerate() { groups[y % lanes].push((y, chunk)); }
    groups
}

/// One part's bytes for the wire.
#[derive(Debug, Clone)]
pub enum Blob { Bytes(Arc<Vec<u8>>), Samples(Arc<Vec<f32>>) }
impl Blob {
    pub fn len(&self) -> usize { match self { Blob::Bytes(b) => b.len(), Blob::Samples(s) => s.len() * 4 } }
    pub fn is_empty(&self) -> bool { self.len() == 0 }
    /// Appends the blob's wire bytes (`f32` little-endian for samples).
    pub fn write_to(&self, out: &mut Vec<u8>) {
        match self {
            Blob::Bytes(b) => out.extend_from_slice(b),
            Blob::Samples(s) => { out.reserve(s.len() * 4); for v in s.iter() { out.extend_from_slice(&v.to_le_bytes()); } },
        }
    }
}

/// The request's bytes: `header` (a JSON object) with `"blobs"` added when there are any, a newline, then every blob.
pub fn frame(mut header: Value, blobs: &[Blob]) -> Result<Vec<u8>> {
    let total: usize = blobs.iter().map(Blob::len).sum();
    ensure!(total <= MAX_BLOB_BYTES, "embedding request carries {total} bytes of media, over the {MAX_BLOB_BYTES}-byte bound");
    if !blobs.is_empty() { header["blobs"] = json!(blobs.iter().map(Blob::len).collect::<Vec<_>>()); }
    let mut out = serde_json::to_vec(&header)?;
    debug_assert!(!out.contains(&b'\n'));
    out.push(b'\n');
    out.reserve(total);
    for blob in blobs { blob.write_to(&mut out); }
    Ok(out)
}

/// Reads one framed request back (the worker's reader, in Rust): header and its blobs. For tests and lab tools.
pub fn unframe(bytes: &[u8]) -> Result<(Value, Vec<Vec<u8>>, usize)> {
    let end = bytes.iter().position(|&b| b == b'\n').ok_or_else(|| anyhow::anyhow!("no header line"))?;
    let header: Value = serde_json::from_slice(&bytes[..end])?;
    let mut at = end + 1;
    let mut blobs = vec![];
    for len in header["blobs"].as_array().into_iter().flatten() {
        let len = len.as_u64().ok_or_else(|| anyhow::anyhow!("blob length"))? as usize;
        ensure!(at + len <= bytes.len(), "blob truncated");
        blobs.push(bytes[at..at + len].to_vec());
        at += len;
    }
    Ok((header, blobs, at))
}

#[cfg(test)]
mod tests {
    /// Review of 8 Dec: the resize threads ran at the default class under a background embedding pass.
    #[cfg(target_os = "macos")]
    #[test]
    fn resize_threads_take_the_callers_class() {
        let class = |q: Option<Qos>| q.map(|q| q.0 as u32);
        std::thread::spawn(move || {
            unsafe { libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_BACKGROUND, 0) };
            let caller = Qos::current();
            assert_eq!(class(caller), Some(libc::qos_class_t::QOS_CLASS_BACKGROUND as u32));
            std::thread::scope(|scope| scope.spawn(move || {
                caller.unwrap().adopt();
                assert_eq!(class(Qos::current()), Some(libc::qos_class_t::QOS_CLASS_BACKGROUND as u32));
            }).join().unwrap());
            let rgb = vec![7u8; 1728 * 1116 * 3];
            assert_eq!(resize_rgb(&rgb, 1728, 1116, IMAGE_BUDGET).unwrap().0.len(), 960 * 624 * 3);
        }).join().unwrap();
    }

    use super::*;
    #[test]
    fn target_sizes_match_the_worker_for_real_screens() {
        // Values from `Media.targetSize` (the speed study's frames and the archive's displays).
        assert_eq!(target_size(3456, 2234, 280), (960, 624));
        assert_eq!(target_size(1728, 1117, 280), (960, 624));
        assert_eq!(target_size(960, 624, 280), (960, 624), "a model-size frame is a fixed point");
        // Degenerate shapes keep at least one grid cell.
        assert_eq!(target_size(10000, 3, 280).1, 48);
        assert_eq!(target_size(3, 10000, 280).0, 48);
    }
    #[test]
    fn a_model_size_frame_resizes_to_itself() {
        let rgb: Vec<u8> = (0..960usize * 624 * 3).map(|i| (i * 7919 % 251) as u8).collect();
        let (out, w, h) = resize_rgb(&rgb, 960, 624, IMAGE_BUDGET).unwrap();
        assert_eq!((w, h), (960, 624));
        assert_eq!(out, rgb);
    }
    #[test]
    fn frames_round_trip_with_their_blobs() {
        let pixels = Blob::Bytes(Arc::new((0..=255u8).cycle().take(48 * 48 * 3).collect()));
        let samples = Blob::Samples(Arc::new(vec![0.25, -1.5, f32::MIN_POSITIVE, 3.0e9]));
        let header = json!({"id": 3, "op": "batch", "items": [[{"parts": [{"type": "image", "blob": 0, "width": 48, "height": 48},
            {"type": "audio", "blob": 1}], "query": false, "weight": 1.0}]]});
        let mut bytes = frame(header.clone(), &[pixels.clone(), samples.clone()]).unwrap();
        // A second request right behind it: the reader must stop exactly at the first one's end.
        let next = frame(json!({"id": 4, "op": "trim"}), &[]).unwrap();
        bytes.extend_from_slice(&next);
        let (got, blobs, used) = unframe(&bytes).unwrap();
        assert_eq!(got["items"], header["items"]);
        assert_eq!(got["blobs"], json!([48 * 48 * 3, 16]));
        let Blob::Bytes(p) = &pixels else { unreachable!() };
        assert_eq!(&blobs[0], p.as_ref());
        let back: Vec<f32> = blobs[1].chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect();
        assert_eq!(back, vec![0.25, -1.5, f32::MIN_POSITIVE, 3.0e9]);
        let (second, none, rest) = unframe(&bytes[used..]).unwrap();
        assert_eq!((second["id"].as_u64(), none.len(), used + rest), (Some(4), 0, bytes.len()));
        assert!(second.get("blobs").is_none(), "a request without media is the old JSONL line");
    }
    #[test]
    fn oversized_media_is_refused_before_anything_is_written() {
        let big = Blob::Samples(Arc::new(vec![0.; MAX_BLOB_BYTES / 4 + 1]));
        assert!(frame(json!({"id": 1}), &[big]).is_err());
    }
}
