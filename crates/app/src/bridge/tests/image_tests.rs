//! Screenshots entering the agent's context: fitted to the context edge, while the archive keeps the capture.
use super::*;

fn capture(width: u32, height: u32, noisy: bool) -> Vec<u8> {
    let mut image = image::RgbImage::new(width, height);
    for (x, y, pixel) in image.enumerate_pixels_mut() {
        let v = if noisy { ((x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503)) >> 3) as u8 } else { 200 };
        *pixel = image::Rgb([v, v.wrapping_add(x as u8), (y % 251) as u8]);
    }
    let mut bytes = vec![];
    image.write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png).unwrap();
    bytes
}

fn decoded_size(bytes: &[u8]) -> (u32, u32) {
    let decoded = image::load_from_memory(bytes).unwrap();
    (decoded.width(), decoded.height())
}

#[test]
fn a_3456_by_2234_capture_enters_context_at_2000_px_on_its_long_edge() {
    let original = capture(3456, 2234, false);
    let attachment = context_attachment(original.clone()).unwrap();
    assert_eq!(attachment.media_type, "image/png");
    assert_eq!(decoded_size(&attachment.bytes), (2000, 1293), "fitted, aspect ratio kept");
    assert!(attachment.bytes.len() < original.len() / 2, "{} bytes, original {}", attachment.bytes.len(), original.len());
}

#[test]
fn a_noisy_capture_too_large_for_png_goes_as_jpeg_at_the_same_edge() {
    let attachment = context_attachment(capture(3456, 2234, true)).unwrap();
    assert_eq!(attachment.media_type, "image/jpeg");
    assert_eq!(decoded_size(&attachment.bytes), (2000, 1293));
}

/// 20 Oct 19:20:52: `look` on the YouTube home page went as JPEG but was labelled PNG, and the provider refused
/// every request after it. The label is the bytes' own, for both formats.
#[test]
fn look_labels_its_screenshot_with_the_type_its_bytes_are() {
    use base64::Engine;
    for (capture, expected) in [(capture(3456, 2234, true), "image/jpeg"), (capture(800, 600, false), "image/png")] {
        let block = context_attachment(capture).unwrap().block().unwrap();
        let result = crate::drawing::look_result(&block, "Display 1: size 1728 1117");
        let data = base64::engine::general_purpose::STANDARD.decode(result["content"][0]["data"].as_str().unwrap()).unwrap();
        assert_eq!(result["content"][0]["mimeType"], expected);
        assert_eq!(agent::history::sniff(&data), Some(expected));
        assert_eq!(result["content"][1]["text"], "Display 1: size 1728 1117");
    }
}

#[test]
fn a_capture_within_both_limits_passes_through_unchanged() {
    let small = capture(800, 600, false);
    let attachment = context_attachment(small.clone()).unwrap();
    assert_eq!(attachment.media_type, "image/png");
    assert_eq!(attachment.bytes, small);
}

#[test]
fn the_archive_keeps_the_full_capture_and_the_agent_gets_the_fitted_one() {
    let d = tempfile::tempdir().unwrap();
    let journal = heimdall_archive::Journal::open(&d.path().join("session")).unwrap();
    let original = capture(3456, 2234, false);
    let shot_path = d.path().join("shot.png");
    std::fs::write(&shot_path, &original).unwrap();
    let action = screen::Action {
        source: "agent".into(),
        trigger_ns: 1,
        note: "screenshot attached".into(),
        image_path: shot_path.clone(),
        shots: vec![screen::Shot {
            display_id: 1,
            frame_ns: 1,
            kind: screen::ShotKind::FullResolution,
            width: 3456,
            height: 2234,
            grab_latency_ns: None,
            path: shot_path,
        }],
        full_resolution_errors: vec![],
        full_resolution_elapsed_ns: None,
    };
    let (images, captured) = archive_screenshot_action(&journal, &action, "agent", &[], 1).unwrap();
    assert_eq!(images.len(), 1);
    assert_eq!(decoded_size(&images[0].bytes), (2000, 1293));
    let archived_id = captured[0]["image_id"].as_str().unwrap();
    assert_eq!(journal.image_bytes(archived_id).unwrap().1, original, "the archive keeps the capture at full size");
}

/// Bug note 2026-10-25T21-31-53: the agent gets the frame from when Toby said "look at the screen"; a full-resolution
/// grab replaces it only when taken at about that moment, and a late one comes beside it, second.
#[test]
fn a_late_full_resolution_frame_is_attached_beside_the_phrase_time_frame() {
    let d = tempfile::tempdir().unwrap();
    let journal = heimdall_archive::Journal::open(&d.path().join("session")).unwrap();
    let trigger = 10_000_000_000u64;
    for (grabbed, expected) in [(trigger + 200_000_000, vec![screen::ShotKind::FullResolution]),
        (trigger + 4_000_000_000, vec![screen::ShotKind::Ring, screen::ShotKind::FullResolution])] {
        let shot = |kind, frame_ns, name: &str, side: u32| {
            let path = d.path().join(name);
            std::fs::write(&path, capture(side, side, false)).unwrap();
            screen::Shot { display_id: 1, frame_ns, kind, width: side, height: side, grab_latency_ns: None, path }
        };
        let shots = vec![shot(screen::ShotKind::Ring, trigger - 1_000_000, "ring.png", 64), shot(screen::ShotKind::FullResolution, grabbed, "full.png", 96)];
        let action = screen::Action { source: "mic".into(), trigger_ns: trigger, note: "[screenshot attached]".into(),
            image_path: shots[0].path.clone(), shots, full_resolution_errors: vec![], full_resolution_elapsed_ns: None };
        let (images, _) = archive_screenshot_action(&journal, &action, "mic", &[], trigger).unwrap();
        let kinds: Vec<_> = images.iter().map(|i| if decoded_size(&i.bytes).0 == 64 { screen::ShotKind::Ring } else { screen::ShotKind::FullResolution }).collect();
        assert_eq!(kinds, expected, "grabbed {} ms after the trigger", (grabbed - trigger) / 1_000_000);
    }
}

/// A big-endian EXIF block holding only an orientation, as `sips` writes it into a PNG's `eXIf` chunk.
fn exif_orientation(value: u8) -> Vec<u8> {
    let mut exif = b"MM\x00\x2a\x00\x00\x00\x08\x00\x01\x01\x12\x00\x03\x00\x00\x00\x01\x00".to_vec();
    exif.extend([value, 0, 0, 0, 0, 0, 0]);
    exif
}

/// A photo as a camera stores it: `width`×`height` pixels with the left sixth red (50 columns at 300 wide; the sky, which the
/// orientation tag says belongs at the top) and the rest white, in a PNG carrying `orientation` as its `eXIf`.
fn turned_png(width: u32, height: u32, orientation: Option<u8>) -> Vec<u8> {
    use image::ImageEncoder as _;
    let image = image::RgbImage::from_fn(width, height, |x, _| if x < width / 6 { image::Rgb([255, 0, 0]) } else { image::Rgb([255, 255, 255]) });
    let mut bytes = vec![];
    let mut encoder = image::codecs::png::PngEncoder::new(&mut bytes);
    if let Some(o) = orientation { encoder.set_exif_metadata(exif_orientation(o)).unwrap(); }
    encoder.write_image(&image, width, height, image::ExtendedColorType::Rgb8).unwrap();
    bytes
}

/// The orientation the bytes still carry, as any viewer downstream would read it.
fn tagged_orientation(bytes: &[u8]) -> image::metadata::Orientation {
    use image::ImageDecoder as _;
    image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().unwrap().into_decoder().unwrap().orientation().unwrap()
}

/// True when the picture stands upright: red sky across the top, white ground across the bottom.
fn sky_on_top(bytes: &[u8]) -> bool {
    let i = image::load_from_memory(bytes).unwrap().to_rgb8();
    let red = |p: &image::Rgb<u8>| p[0] > 200 && p[1] < 80 && p[2] < 80;
    let white = |p: &image::Rgb<u8>| p[0] > 200 && p[1] > 200 && p[2] > 200;
    let (w, h) = i.dimensions();
    red(i.get_pixel(w / 2, h / 50)) && white(i.get_pixel(w / 2, h - 1 - h / 50))
}

/// 14 Dec: a phone photo reached the agent sideways. `sips` keeps orientation 6 as the PNG's `eXIf`, and a small
/// image passed through with the pixels still stored as shot. It now arrives upright, with no tag left to turn it
/// again, and a second pass changes nothing.
#[test]
fn a_small_png_tagged_turned_arrives_upright_once() {
    let attachment = context_attachment(turned_png(300, 100, Some(6))).unwrap();
    assert_eq!(attachment.media_type, "image/png");
    assert_eq!(decoded_size(&attachment.bytes), (100, 300), "sides swapped");
    assert!(sky_on_top(&attachment.bytes), "upright");
    assert_eq!(tagged_orientation(&attachment.bytes), image::metadata::Orientation::NoTransforms, "no tag to turn it twice");
    assert_eq!(context_attachment(attachment.bytes.clone()).unwrap().bytes, attachment.bytes, "a second pass is a pass-through");
}

/// The orientation is applied before the fit, so a large turned photo is fitted on its upright long edge.
#[test]
fn a_large_png_tagged_turned_is_turned_before_it_is_fitted() {
    let attachment = context_attachment(turned_png(3000, 1000, Some(6))).unwrap();
    assert_eq!(decoded_size(&attachment.bytes), (667, 2000));
    assert!(sky_on_top(&attachment.bytes));
    assert_eq!(tagged_orientation(&attachment.bytes), image::metadata::Orientation::NoTransforms);
}

/// Every tag that turns or mirrors lands as the upright photo, pixel for pixel.
#[test]
fn each_turning_or_mirroring_tag_lands_as_the_upright_photo() {
    // The stored picture for each tag, made by applying the tag's inverse to an upright 100×300 photo: sky on top and
    // a blue post on the left, so a mirror image is told apart too.
    let upright = image::DynamicImage::ImageRgb8(image::RgbImage::from_fn(100, 300, |x, y| match (x, y) {
        (_, 0..50) => image::Rgb([255, 0, 0]),
        (0..20, _) => image::Rgb([0, 0, 255]),
        _ => image::Rgb([255, 255, 255]),
    }));
    for (tag, stored) in [(2u8, upright.fliph()), (3, upright.rotate180()), (4, upright.flipv()), (5, upright.fliph().rotate270()),
        (6, upright.rotate270()), (7, upright.fliph().rotate90()), (8, upright.rotate90())] {
        use image::ImageEncoder as _;
        let rgb = stored.to_rgb8();
        let mut png = vec![];
        let mut encoder = image::codecs::png::PngEncoder::new(&mut png);
        encoder.set_exif_metadata(exif_orientation(tag)).unwrap();
        encoder.write_image(&rgb, rgb.width(), rgb.height(), image::ExtendedColorType::Rgb8).unwrap();
        let attachment = context_attachment(png).unwrap();
        assert_eq!(image::load_from_memory(&attachment.bytes).unwrap().to_rgb8(), upright.to_rgb8(), "tag {tag}: the upright photo, pixel for pixel");
    }
}

/// An upright image keeps its exact bytes, tag 1 included: only a turning tag makes a new encode.
#[test]
fn an_upright_png_keeps_its_exact_bytes() {
    for orientation in [None, Some(1)] {
        let original = turned_png(300, 100, orientation);
        assert_eq!(context_attachment(original.clone()).unwrap().bytes, original, "{orientation:?}");
    }
}
