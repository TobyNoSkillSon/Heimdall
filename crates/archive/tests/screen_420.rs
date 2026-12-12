//! The screen's 4:2:0 encode path (bug note 2026-12-07T22-18-57): ScreenCaptureKit's bi-planar 4:2:0 buffer goes
//! straight to the hardware encoder instead of BGRA → RGB → BGRA → (VideoToolbox, CPU) 4:2:0. These tests hold the
//! new path to the old one: same colours, same signalling within a segment, decoded frames that match.
#![cfg(target_os = "macos")]
use heimdall_archive::timeline::recording::{Context, Detector};
use heimdall_archive::video::{self, native};

const W: u32 = 1728;
const H: u32 = 1116;
const S: u64 = 1_000_000_000;

/// A screen-like test frame: a light window with dark text-like strokes, saturated UI patches, a photo-like
/// gradient and a dark sidebar.
fn test_frame(w: u32, h: u32, shift: u32) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    let mut rgb = vec![0u8; w * h * 3];
    for y in 0..h {
        for x in 0..w {
            let p = if x < w / 6 {
                [30, 32, 38] // sidebar
            } else if y < h / 3 {
                // "text": thin dark strokes on white
                let on = (x + shift as usize) % 9 < 2 && (y / 3) % 5 != 0;
                if on { [20, 20, 20] } else { [250, 250, 250] }
            } else if y < 2 * h / 3 {
                let patch = (x * 6 / w).min(5);
                [[255, 59, 48], [52, 199, 89], [0, 122, 255], [255, 204, 0], [175, 82, 222], [128, 128, 128]][patch]
            } else {
                // smooth gradient
                [(x * 255 / w) as u8, (y * 255 / h) as u8, ((x + y) * 255 / (w + h)) as u8]
            };
            rgb[(y * w + x) * 3..][..3].copy_from_slice(&p);
        }
    }
    rgb
}

/// Old path: packed RGB into the encoder's BGRA buffer, converted to 4:2:0 by VideoToolbox.
fn old_encode(rgb: &[u8], w: u32, h: u32) -> (video::Format, video::Sample) {
    let mut e = native::Encoder::new(w, h, 5, 0.8).unwrap();
    e.encode(rgb, S, S + S / 5).unwrap()
}
/// New path: a 4:2:0 buffer (as ScreenCaptureKit delivers it) straight into the encoder.
fn new_encode(rgb: &[u8], w: u32, h: u32) -> (video::Format, video::Sample) {
    let mut e = native::Encoder::new(w, h, 5, 0.8).unwrap();
    let full = native::is_420(native::SCREEN_PIXEL_FORMAT).unwrap();
    let pixel = native::yuv420_from_rgb(rgb, w, h, full).unwrap();
    e.encode_pixels(&pixel, S, S + S / 5).unwrap()
}
fn decode(f: &video::Format, s: &video::Sample) -> Vec<u8> {
    native::Decoder::new(f).unwrap().decode(s).unwrap()
}
fn psnr(a: &[u8], b: &[u8]) -> (f64, u8) {
    let mut se = 0f64;
    let mut max = 0u8;
    for (x, y) in a.iter().zip(b) {
        let d = x.abs_diff(*y);
        max = max.max(d);
        se += (d as f64).powi(2);
    }
    let mse = se / a.len() as f64;
    (if mse == 0. { f64::INFINITY } else { 10. * (255f64.powi(2) / mse).log10() }, max)
}
fn mean(rgb: &[u8], w: usize, x0: usize, y0: usize, x1: usize, y1: usize) -> [f64; 3] {
    let mut sum = [0f64; 3];
    for y in y0..y1 {
        for x in x0..x1 {
            for c in 0..3 {
                sum[c] += rgb[(y * w + x) * 3 + c] as f64;
            }
        }
    }
    let n = ((x1 - x0) * (y1 - y0)) as f64;
    sum.map(|v| v / n)
}

#[test]
fn bt709_round_trip_in_both_ranges() {
    for full in [false, true] {
        let mut worst = 0;
        for r in (0..=255).step_by(15) {
            for g in (0..=255).step_by(15) {
                for b in (0..=255).step_by(15) {
                    let c = [r as u8, g as u8, b as u8];
                    let back = native::rgb709(native::ycbcr709(c, full), full);
                    worst = worst.max(c.iter().zip(back).map(|(a, b)| a.abs_diff(b)).max().unwrap());
                }
            }
        }
        // 8-bit Y'CbCr quantisation; video range has fewer levels.
        assert!(worst <= if full { 2 } else { 3 }, "full={full}: worst {worst}");
    }
    assert_eq!(native::ycbcr709([0, 0, 0], false), [16, 128, 128]);
    assert_eq!(native::ycbcr709([255, 255, 255], false), [235, 128, 128]);
}

/// Solid patches decode to their colour through the new path, and the old and new streams say the same about range
/// and matrix, so a decoder or player shows both alike.
#[test]
fn solid_patches_keep_their_colour_and_signalling() {
    let (w, h) = (384u32, 216u32);
    let colours: [[u8; 3]; 8] = [
        [255, 59, 48], [52, 199, 89], [0, 122, 255], [255, 204, 0],
        [30, 32, 38], [250, 250, 250], [128, 128, 128], [175, 82, 222],
    ];
    let mut rgb = vec![0u8; (w * h * 3) as usize];
    for y in 0..h as usize {
        for x in 0..w as usize {
            let i = (y / 108) * 4 + x / 96;
            rgb[(y * w as usize + x) * 3..][..3].copy_from_slice(&colours[i]);
        }
    }
    let (of, os) = old_encode(&rgb, w, h);
    let (nf, ns) = new_encode(&rgb, w, h);
    let old_tags = native::color_tags(&of).unwrap();
    let new_tags = native::color_tags(&nf).unwrap();
    eprintln!("old path tags {old_tags:?}\nnew path tags {new_tags:?}");
    assert_eq!(old_tags.full_range, new_tags.full_range, "range signalled alike");
    let (old, new) = (decode(&of, &os), decode(&nf, &ns));
    for (i, c) in colours.iter().enumerate() {
        let (x0, y0) = ((i % 4) * 96 + 16, (i / 4) * 108 + 16);
        let m = mean(&new, w as usize, x0, y0, x0 + 64, y0 + 76);
        let o = mean(&old, w as usize, x0, y0, x0 + 64, y0 + 76);
        eprintln!("patch {i} {c:?}: old {o:?} new {m:?}");
        for ch in 0..3 {
            // The new path decodes to the old path's colour.
            assert!((m[ch] - o[ch]).abs() <= 1.0, "patch {i} {c:?}: new {m:?} vs old {o:?}");
            // Greys come back as they went in. Saturated colours shift by up to ~20 levels in BOTH paths (measured
            // 8 Dec: red 255,59,48 → 238,39,49): the stream carries no matrix tag and the decoder's default is not
            // the matrix the encoder used. That predates this change and is kept on purpose (old and new segments
            // look alike); see lab/encoder-420-1208/NOTES.md.
            if c[0] == c[1] || (c[0] as i32 - c[2] as i32).abs() < 10 && (c[1] as i32 - c[2] as i32).abs() < 10 {
                assert!((m[ch] - c[ch] as f64).abs() <= 2.0, "grey patch {i} {c:?}: decoded {m:?}");
            }
        }
    }
}

/// An idle segment's first frame comes as RGB (`encode_420`), the rest as the screen's buffers: one segment, one set
/// of parameter sets, since the archive keeps only the first frame's.
#[test]
fn rgb_and_native_frames_share_one_segment_format() {
    let (w, h) = (256u32, 144u32);
    let full = native::is_420(native::SCREEN_PIXEL_FORMAT).unwrap();
    let mut e = native::Encoder::new(w, h, 5, 0.8).unwrap();
    let (first, s0) = e.encode_420(&test_frame(w, h, 0), full, S, S + S / 5).unwrap();
    let mut samples = vec![s0];
    for i in 1..6u64 {
        let pixel = native::yuv420_from_rgb(&test_frame(w, h, i as u32), w, h, full).unwrap();
        native::untag(&pixel); // as `push_native` does to capture buffers
        let (f, s) = e.encode_pixels(&pixel, S + i * S / 5, S + (i + 1) * S / 5).unwrap();
        assert_eq!(f.parameters, first.parameters, "frame {i} changed the parameter sets");
        samples.push(s);
    }
    let mut d = native::Decoder::new(&first).unwrap();
    for s in &samples {
        assert_eq!(d.decode(s).unwrap().len(), (w * h * 3) as usize);
    }
}

/// The change detector reads its points from the 4:2:0 buffer and reaches the same verdicts as from RGB.
#[test]
fn detector_reads_420_points_like_rgb() {
    let (w, h) = (W, H);
    let full = native::is_420(native::SCREEN_PIXEL_FORMAT).unwrap();
    let frames: Vec<Vec<u8>> = [0u32, 0, 4, 4]
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let mut f = test_frame(w, h, *s);
            if i >= 2 {
                // a big repaint: the lower half inverted
                let half = f.len() / 2;
                f[half..].iter_mut().for_each(|v| *v = 255 - *v);
            }
            f
        })
        .collect();
    let (mut a, mut b) = (Detector::default(), Detector::default());
    for (i, f) in frames.iter().enumerate() {
        let ns = i as u64 * 2 * S;
        let ra = a.observe(ns, w, h, f, Context::default()).unwrap().map(|o| o.change);
        let pixel = native::yuv420_from_rgb(f, w, h, full).unwrap();
        let points = native::Yuv420Points::lock(&pixel).unwrap();
        let rb = b.observe_sampled(ns, w, h, &|x, y| points.rgb(x, y), Context::default()).unwrap().map(|o| o.change);
        assert_eq!(format!("{ra:?}"), format!("{rb:?}"), "frame {i}");
    }
}

/// The parity fixture the embedding SPEC asks for: one known frame at the recording's size through both paths,
/// decoded, compared. Writes the numbers (and the decoded frames as PNG) when HEIMDALL_LAB_OUT names a folder.
#[test]
fn old_and_new_paths_decode_alike_at_recording_size() {
    let rgb = test_frame(W, H, 0);
    let (of, os) = old_encode(&rgb, W, H);
    let (nf, ns) = new_encode(&rgb, W, H);
    let (old, new) = (decode(&of, &os), decode(&nf, &ns));
    let (p_on, m_on) = psnr(&old, &new);
    let (p_os, m_os) = psnr(&old, &rgb);
    let (p_ns, m_ns) = psnr(&new, &rgb);
    let report = serde_json::json!({
        "frame": format!("{W}x{H} synthetic screen (text strokes, UI patches, gradient, sidebar)"),
        "encoder": "VideoToolbox hardware HEVC, quality 0.8, one keyframe",
        "old_vs_new": {"psnr_db": p_on, "max_abs_diff": m_on},
        "old_vs_source": {"psnr_db": p_os, "max_abs_diff": m_os},
        "new_vs_source": {"psnr_db": p_ns, "max_abs_diff": m_ns},
        "old_tags": format!("{:?}", native::color_tags(&of).unwrap()),
        "new_tags": format!("{:?}", native::color_tags(&nf).unwrap()),
        "old_bytes": os.data.len(), "new_bytes": ns.data.len(),
    });
    eprintln!("{report:#}");
    if let Ok(dir) = std::env::var("HEIMDALL_LAB_OUT") {
        let dir = std::path::Path::new(&dir);
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("parity.json"), serde_json::to_vec_pretty(&report).unwrap()).unwrap();
        for (name, px) in [("source", &rgb), ("old", &old), ("new", &new)] {
            image::save_buffer(dir.join(format!("{name}.png")), px, W, H, image::ColorType::Rgb8).unwrap();
        }
    }
    // The new path must not be visibly worse than the old one against the source.
    assert!(p_ns >= p_os - 1.0, "new path {p_ns:.2} dB vs old {p_os:.2} dB against the source");
    assert!(p_on >= 35.0, "old and new decoded frames differ: {p_on:.2} dB");
}

fn cpu_seconds() -> f64 {
    let mut u: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut u) };
    let t = |v: libc::timeval| v.tv_sec as f64 + v.tv_usec as f64 / 1e6;
    t(u.ru_utime) + t(u.ru_stime)
}

/// Process CPU time (user + system, every thread incl. VideoToolbox's in-process workers) per frame at 1728×1116:
/// old = SCK's BGRA → RGB copy (`frame_from_sample`'s loop) + `Encoder::encode`; new = `encode_pixels` of a ready
/// 4:2:0 buffer (ScreenCaptureKit produces it out of process). Detector work excluded from both. Opt-in: run alone.
#[test]
#[ignore]
fn encode_path_cpu_time() {
    let frames = 60u32;
    let full = native::is_420(native::SCREEN_PIXEL_FORMAT).unwrap();
    let sources: Vec<Vec<u8>> = (0..4).map(|i| test_frame(W, H, i * 3)).collect();
    let bgra: Vec<Vec<u8>> = sources
        .iter()
        .map(|rgb| rgb.chunks_exact(3).flat_map(|p| [p[2], p[1], p[0], 255]).collect())
        .collect();
    let yuv: Vec<_> = sources.iter().map(|rgb| native::yuv420_from_rgb(rgb, W, H, full).unwrap()).collect();
    let run = |old: bool| {
        let mut e = native::Encoder::new(W, H, 5, 0.8).unwrap();
        // warm-up
        e.encode_pixels(&yuv[0], S / 2, S / 2 + 1).unwrap();
        let (c0, t0) = (cpu_seconds(), std::time::Instant::now());
        for i in 0..frames {
            let ns = S + i as u64 * S / 5;
            let k = (i % 4) as usize;
            if old {
                let src = &bgra[k];
                let mut rgb = Vec::with_capacity((W * H * 3) as usize);
                for p in src.as_chunks::<4>().0 {
                    rgb.extend_from_slice(&[p[2], p[1], p[0]]);
                }
                e.encode(&rgb, ns, ns + S / 5).unwrap();
            } else {
                e.encode_pixels(&yuv[k], ns, ns + S / 5).unwrap();
            }
        }
        ((cpu_seconds() - c0) / frames as f64, t0.elapsed().as_secs_f64() / frames as f64)
    };
    // Interleaved: old, new, old, new.
    let mut rows = vec![];
    for round in 0..2 {
        for old in [true, false] {
            let (cpu, wall) = run(old);
            rows.push(serde_json::json!({"round": round, "path": if old {"old"} else {"new"}, "cpu_ms_per_frame": cpu * 1e3, "wall_ms_per_frame": wall * 1e3}));
            eprintln!("round {round} {}: {:.2} ms CPU, {:.2} ms wall per frame", if old { "old" } else { "new" }, cpu * 1e3, wall * 1e3);
        }
    }
    if let Ok(dir) = std::env::var("HEIMDALL_LAB_OUT") {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(std::path::Path::new(&dir).join("cpu.json"), serde_json::to_vec_pretty(&rows).unwrap()).unwrap();
    }
}

/// A buffer described the way ScreenCaptureKit may describe its 4:2:0 (BT.709 matrix, primaries and transfer) encodes,
/// once `untag`ged, exactly as the old BGRA path did. (Measured 8 Dec: this macOS's encoder left such a stream untagged
/// even without `untag`; it stays as a guard should a later one start writing the description.)
#[test]
fn a_fully_tagged_capture_buffer_encodes_like_the_old_path_once_untagged() {
    use objc2_core_video::*;
    let (w, h) = (256u32, 144u32);
    let rgb = test_frame(w, h, 0);
    let (of, _) = old_encode(&rgb, w, h);
    let full = native::is_420(native::SCREEN_PIXEL_FORMAT).unwrap();
    let tagged = || {
        let pixel = native::yuv420_from_rgb(&rgb, w, h, full).unwrap();
        unsafe {
            pixel.set_attachment(kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_709_2.as_ref(), CVAttachmentMode::ShouldPropagate);
            pixel.set_attachment(kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_ITU_R_709_2.as_ref(), CVAttachmentMode::ShouldPropagate);
        }
        pixel
    };
    let mut e = native::Encoder::new(w, h, 5, 0.8).unwrap();
    let (raw, _) = e.encode_pixels(&tagged(), S, S + S / 5).unwrap();
    eprintln!("tagged buffer → {:?}", native::color_tags(&raw).unwrap());
    let pixel = tagged();
    native::untag(&pixel);
    let mut e = native::Encoder::new(w, h, 5, 0.8).unwrap();
    let (nf, ns) = e.encode_pixels(&pixel, S, S + S / 5).unwrap();
    assert_eq!(native::color_tags(&nf).unwrap(), native::color_tags(&of).unwrap());
    let (o, n) = (decode(&of, &old_encode(&rgb, w, h).1), decode(&nf, &ns));
    assert!(psnr(&o, &n).0 >= 40.0);
}
