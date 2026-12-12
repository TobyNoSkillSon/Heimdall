//! In-memory media for the embedding worker (SSD-write bug note 2026-12-08T00-06-09 item 2, note 2026-12-07T22-26-50
//! item 2). No model, no GPU: the resize fixture was produced once by the worker itself (`regenerate_resize_fixture`,
//! opt-in), and the framing check runs the built worker's weightless `--echo-frames` reader.
use heimdall_archive::embedding_media::{self as media, Blob};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{io::Write, path::PathBuf, process::{Command, Stdio}, sync::Arc};

/// Display sizes the archive sees (MacBook Pro 16"/14" native and scaled, Studio Display, 4K, 1440p, 1080p, a small
/// odd one): each is resized to the model's 280-token input.
const SIZES: [(usize, usize); 10] = [(3456, 2234), (3024, 1964), (1728, 1117), (1512, 982), (5120, 2880), (3840, 2160),
    (2560, 1440), (1920, 1080), (1366, 768), (641, 401)];

/// A deterministic test frame that stresses the integer bicubic: noise, gradients, one-pixel text-like strokes and
/// saturated 0/255 blocks (overshoot clamping), in an 8×8 grid of regions.
fn frame(width: usize, height: usize, seed: u32) -> Vec<u8> {
    let mut x = seed.wrapping_mul(2654435761) | 1;
    let mut next = move || { x ^= x << 13; x ^= x >> 17; x ^= x << 5; x };
    let mut out = Vec::with_capacity(width * height * 3);
    for py in 0..height {
        for px in 0..width {
            let cell = (py * 8 / height) * 8 + px * 8 / width;
            let rgb = match (cell + seed as usize) % 4 {
                0 => { let r = next(); [r as u8, (r >> 8) as u8, (r >> 16) as u8] },
                1 => [(px * 255 / width) as u8, (py * 255 / height) as u8, ((px + py) & 255) as u8],
                2 => { let v = if (px / 3 + py / 5) % 2 == 0 { 255 } else { 0 }; [v, v, 255 - v] },
                _ => { let v = if (px / 7 + py / 7) % 2 == 0 { 255 } else { 0 }; [v, 255 - v, v] },
            };
            out.extend_from_slice(&rgb);
        }
    }
    out
}
fn sha(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }
fn fixture_path() -> PathBuf { PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/embedding-resize.json") }

/// The Rust port of the worker's resize gives, byte for byte, what the worker computed from the PNG the app used to
/// write (fixture made by the worker: `regenerate_resize_fixture`), for every display size above.
#[test]
fn resized_frames_equal_the_workers_bytes() {
    let fixture: Value = serde_json::from_slice(&std::fs::read(fixture_path()).unwrap()).unwrap();
    let frames = fixture["frames"].as_array().unwrap();
    assert_eq!(frames.len(), SIZES.len());
    for (entry, &(width, height)) in frames.iter().zip(&SIZES) {
        assert_eq!((entry["width"].as_u64(), entry["height"].as_u64()), (Some(width as u64), Some(height as u64)));
        let seed = entry["seed"].as_u64().unwrap() as u32;
        let (rgb, ow, oh) = media::resize_rgb(&frame(width, height, seed), width, height, media::IMAGE_BUDGET).unwrap();
        assert_eq!((ow as u64, oh as u64), (entry["out_width"].as_u64().unwrap(), entry["out_height"].as_u64().unwrap()), "{width}×{height}");
        assert_eq!(sha(&rgb), entry["sha256"].as_str().unwrap(), "{width}×{height} → {ow}×{oh}: bytes differ from the worker's");
    }
    // The headline size of the SPEC.
    assert_eq!((frames[0]["out_width"].as_u64(), frames[0]["out_height"].as_u64()), (Some(960), Some(624)));
}

/// Makes the fixture with a built worker (`HEIMDALL_EMBED_WORKER`): each frame is written as PNG exactly as the app
/// did until 8 Dec (`image` crate, RGB8), the worker's `--dump-image` resizes it, and its float tensor is checked to be
/// the port's bytes ×1/255 before the bytes' hash is recorded. No weights, no inference.
#[test]
#[ignore = "needs a built worker binary: HEIMDALL_EMBED_WORKER=/path/heimdall-embedding-worker"]
fn regenerate_resize_fixture() {
    let worker = PathBuf::from(std::env::var_os("HEIMDALL_EMBED_WORKER").expect("HEIMDALL_EMBED_WORKER"));
    let temp = tempfile::tempdir().unwrap();
    let mut frames = vec![];
    for (i, &(width, height)) in SIZES.iter().enumerate() {
        let seed = i as u32 + 1;
        let rgb = frame(width, height, seed);
        let png = temp.path().join(format!("{width}x{height}.png"));
        image::RgbImage::from_raw(width as u32, height as u32, rgb.clone()).unwrap().save_with_format(&png, image::ImageFormat::Png).unwrap();
        let out = temp.path().join(format!("{width}x{height}.f32"));
        let run = Command::new(&worker).arg("--dump-image").arg(&png).arg("280").arg(&out).output().unwrap();
        assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
        let shape: Vec<usize> = String::from_utf8_lossy(&run.stdout).trim().split(',').map(|v| v.parse().unwrap()).collect();
        let (oh, ow) = (shape[2], shape[3]);
        let floats: Vec<f32> = std::fs::read(&out).unwrap().chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect();
        assert_eq!(floats.len(), 3 * ow * oh);
        let plane = ow * oh;
        let mut bytes = vec![0u8; plane * 3];
        for o in 0..plane {
            for c in 0..3 {
                let v = floats[c * plane + o];
                let byte = (v * 255.).round() as u8;
                assert_eq!(v, byte as f32 * (1.0f32 / 255.), "worker float is not a byte ×1/255");
                bytes[o * 3 + c] = byte;
            }
        }
        let (ported, pw, ph) = media::resize_rgb(&rgb, width, height, media::IMAGE_BUDGET).unwrap();
        assert_eq!((pw, ph), (ow, oh), "{width}×{height}");
        let differ = ported.iter().zip(&bytes).filter(|(a, b)| a != b).count();
        assert_eq!(differ, 0, "{width}×{height}: {differ} bytes differ between the port and the worker");
        frames.push(json!({"width": width, "height": height, "seed": seed, "out_width": ow, "out_height": oh, "sha256": sha(&bytes)}));
    }
    let fixture = json!({"made_by": "regenerate_resize_fixture: worker --dump-image on PNGs written as the app wrote them until 8 Dec",
        "worker": worker.display().to_string(), "frames": frames});
    std::fs::write(fixture_path(), serde_json::to_string_pretty(&fixture).unwrap() + "\n").unwrap();
}

fn fnv1a(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes { hash = (hash ^ b as u64).wrapping_mul(0x100000001b3); }
    format!("{hash:016x}")
}

/// Framed requests round-trip through the worker's own reader (`--echo-frames`: no weights, no GPU work): every blob
/// arrives whole and in order, pixels at their geometry, audio as samples, and the stream stays framed across requests
/// with and without media. Skipped when the built worker is missing or predates the framed protocol.
#[test]
fn framed_requests_round_trip_through_the_workers_reader() {
    let native = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../models/embeddinggemma2/native");
    let worker = native.join("heimdall-embedding-worker");
    let framed = std::fs::read_to_string(native.join("source.json")).is_ok_and(|s| s.contains("\"0.33.0\""));
    if !worker.is_file() || !framed {
        eprintln!("skipped: {} missing or built before the framed protocol (scripts/build_embedding_native.py builds it)", worker.display());
        return;
    }
    let rgb: Vec<u8> = (0..960 * 624 * 3).map(|i| (i * 31 % 253) as u8).collect();
    let samples: Vec<f32> = (0..16000 * 3).map(|i| (i as f32 * 0.01).sin()).collect();
    let png = b"\x89PNG\r\n\x1a\n not decoded by the echo".to_vec();
    let blobs = [Blob::Bytes(Arc::new(rgb.clone())), Blob::Samples(Arc::new(samples.clone())), Blob::Bytes(Arc::new(png.clone()))];
    let first = media::frame(json!({"id": 1, "op": "batch", "dimensions": 768, "items": [
        [{"parts": [{"type": "text", "text": "\nTerminal"}, {"type": "image", "blob": 0, "width": 960, "height": 624}], "query": false, "weight": 1.0}],
        [{"parts": [{"type": "audio", "blob": 1}, {"type": "image", "blob": 2}], "query": false, "weight": 1.0}]]}), &blobs).unwrap();
    let second = media::frame(json!({"id": 2, "inputs": [{"parts": [{"type": "text", "text": "plain"}], "query": true, "weight": 1.0}]}), &[]).unwrap();
    let mut child = Command::new(&worker).arg("--echo-frames").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(&first).unwrap();
        stdin.write_all(&second).unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let replies: Vec<Value> = String::from_utf8(out.stdout).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(replies.len(), 2, "{replies:?}");
    let parts = &replies[0]["items"];
    assert_eq!(replies[0]["id"], 1);
    assert_eq!(parts[0][0][0]["text"], "\nTerminal");
    let pixels = &parts[0][0][1];
    assert_eq!((pixels["width"].as_u64(), pixels["height"].as_u64(), pixels["floats"].as_u64()), (Some(960), Some(624), Some(3 * 960 * 624)));
    assert_eq!(pixels["fnv1a"].as_str(), Some(fnv1a(&rgb).as_str()));
    let audio = &parts[1][0][0];
    let mut pcm = vec![];
    Blob::Samples(Arc::new(samples.clone())).write_to(&mut pcm);
    assert_eq!((audio["samples"].as_u64(), audio["fnv1a"].as_str()), (Some(samples.len() as u64), Some(fnv1a(&pcm).as_str())));
    assert_eq!((parts[1][0][1]["bytes"].as_u64(), parts[1][0][1]["fnv1a"].as_str()), (Some(png.len() as u64), Some(fnv1a(&png).as_str())));
    assert_eq!(replies[1]["id"], 2);
    assert_eq!(replies[1]["items"][0][0][0]["text"], "plain");
}

/// Review of 8 Dec: a request whose blobs exceed the worker's bound is refused after its bytes are read and dropped,
/// so the request behind it is still read from its own first byte. Skipped like the round trip above.
#[test]
fn an_oversized_request_is_drained_and_the_stream_stays_framed() {
    let native = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../models/embeddinggemma2/native");
    let worker = native.join("heimdall-embedding-worker");
    if !worker.is_file() || !std::fs::read_to_string(native.join("source.json")).is_ok_and(|s| s.contains("\"0.33.0\"")) {
        eprintln!("skipped: {} missing or built before the framed protocol", worker.display());
        return;
    }
    let input = json!([{"parts": [{"type": "audio", "blob": 0}], "query": false, "weight": 1.0}]);
    let big = media::MAX_BLOB_BYTES + 8;
    let mut first = format!("{}\n", json!({"id": 1, "inputs": input, "blobs": [big]})).into_bytes();
    first.resize(first.len() + big, 1);
    let samples = vec![0.5f32, -0.5];
    let second = media::frame(json!({"id": 2, "inputs": input}), &[Blob::Samples(Arc::new(samples.clone()))]).unwrap();
    let mut child = Command::new(&worker).arg("--echo-frames").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(&first).unwrap();
        stdin.write_all(&second).unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let replies: Vec<Value> = String::from_utf8(out.stdout).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(replies.len(), 2, "{replies:?}");
    assert_eq!(replies[0]["error"], "media blobs exceed protocol bound");
    assert_eq!(replies[1]["id"], 2);
    assert_eq!(replies[1]["items"][0][0][0]["samples"], 2);
}

/// Lab check on real screens (the speed study's sample, RGB PNGs of the user's screen): the port's bytes equal the
/// worker's `--dump-image` resize of each PNG. No weights, no inference.
#[test]
#[ignore = "needs a built worker and the private sample: HEIMDALL_EMBED_WORKER, HEIMDALL_EMBED_PARITY_SAMPLE"]
fn real_screens_resize_like_the_worker() {
    let worker = PathBuf::from(std::env::var_os("HEIMDALL_EMBED_WORKER").expect("HEIMDALL_EMBED_WORKER"));
    let sample = PathBuf::from(std::env::var_os("HEIMDALL_EMBED_PARITY_SAMPLE").expect("HEIMDALL_EMBED_PARITY_SAMPLE"));
    let temp = tempfile::tempdir().unwrap();
    let mut screens: Vec<PathBuf> = std::fs::read_dir(&sample).unwrap().map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "png")).collect();
    screens.sort();
    assert!(!screens.is_empty());
    for png in &screens {
        let image = image::open(png).unwrap().to_rgb8();
        let (width, height) = (image.width() as usize, image.height() as usize);
        let (ported, ow, oh) = media::resize_rgb(image.as_raw(), width, height, media::IMAGE_BUDGET).unwrap();
        let out = temp.path().join("dump.f32");
        let run = Command::new(&worker).arg("--dump-image").arg(png).arg("280").arg(&out).output().unwrap();
        assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
        let floats: Vec<f32> = std::fs::read(&out).unwrap().chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect();
        let plane = ow * oh;
        assert_eq!(floats.len(), 3 * plane, "{}", png.display());
        let differ = (0..plane).flat_map(|o| (0..3).map(move |c| (o, c))).filter(|&(o, c)| floats[c * plane + o] != ported[o * 3 + c] as f32 * (1.0f32 / 255.)).count();
        eprintln!("{}: {width}×{height} → {ow}×{oh}, {differ} values differ", png.file_name().unwrap().to_string_lossy());
        assert_eq!(differ, 0, "{}", png.display());
    }
}
