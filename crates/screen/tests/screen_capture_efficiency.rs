//! Offline counted baseline/candidate regression fixtures for `ScreenBuffer` capture→DB efficiency:
//! writer reuse, detector clone avoidance, zero-decode/zero-reencode idle keyframe carry-over
//! rotation across multi-display setups, single-gap pause/shutdown, and (on macOS) zero-RGB-roundtrip
//! P-frame idle rotation. Uses synthetic frames and isolated temp stores only.
use anyhow::{Context, Result};
use heimdall_archive::video;
use screen::{buffer_counters, DisplayInfo, Frame, ScreenBuffer, ScreenConfig};
use std::sync::{Arc, Mutex};

const S: u64 = 1_000_000_000;
const MS: u64 = 1_000_000;

static TEST_LOCK: Mutex<()> = Mutex::new(());

fn display(id: u32, x: f64, y: f64, width: u32, height: u32) -> DisplayInfo {
    DisplayInfo { id, x, y, width, height }
}

fn frame(d: &DisplayInfo, host_ns: u64, w: u32, h: u32, rgb: [u8; 3]) -> Frame {
    let mut buf = vec![0u8; (w * h * 3) as usize];
    for px in buf.chunks_exact_mut(3) {
        px.copy_from_slice(&rgb);
    }
    Frame::new(d.clone(), host_ns, w, h, buf).unwrap()
}

/// The frame the archive persisted for `display` at `trigger`, read straight from the buffer's store (`video::at`), as
/// a closed recording is read once `select` no longer pins it: (width, height, display x, first pixel). Replay
/// fixtures record lossless PNG.
fn persisted(b: &ScreenBuffer, display: u32, trigger: u64) -> Result<(u32, u32, f64, [u8; 3])> {
    let (segment, samples) = video::at(b.session_path(), display, trigger)?.context("no persisted frame")?;
    let sample = samples.last().context("empty recording")?;
    let mut reader = png::Decoder::new(std::io::Cursor::new(&sample.data[..])).read_info()?;
    let mut rgb = vec![0; reader.output_buffer_size().context("PNG output size")?];
    reader.next_frame(&mut rgb)?;
    Ok((segment.format.width, segment.format.height, segment.geometry.x, [rgb[0], rgb[1], rgb[2]]))
}

/// Multi-display active + idle + 60 s static rotation + pause/stop: proves single `Writer::open`,
/// detector clones only at 1 Hz due ticks, zero decodes & zero re-encodes on 60 s static rotation
/// across 2 distinct displays (with negative origin and distinct resolutions), and exactly 1 gap
/// per display on `finish` + trailing `set_displays(vec![])`.
#[test]
fn multidisplay_active_idle_static_rotation_and_pause_counts() -> Result<()> {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let before_v = video::write_counters();
    let before_b = buffer_counters();

    let mut b = ScreenBuffer::new(ScreenConfig { fps: 5, ..Default::default() })?;
    let d1 = display(1, 0.0, 0.0, 3456, 2234);
    let d2 = display(2, -1920.0, 0.0, 1920, 1080);
    b.set_displays(vec![d1.clone(), d2.clone()]);

    // Active initial keyframes on both displays (distinct resolutions & colors).
    b.push(frame(&d1, 0, 16, 10, [15, 30, 45]))?;
    b.push(frame(&d2, 0, 12, 8, [90, 120, 150]))?;

    // 5 active frames per display over 1 s (0.2s..1.0s), then idle through 61 s (rotating at 60 s).
    let period = 200 * MS;
    for i in 1..=5u64 {
        let t = i * period;
        b.push(frame(&d1, t, 16, 10, [15 + i as u8, 30, 45]))?;
        b.push(frame(&d2, t, 12, 8, [90, 120 + i as u8, 150]))?;
    }
    for i in 6..=305u64 {
        let t = i * period;
        b.repeat_idle_fixture(1, t)?;
        b.repeat_idle_fixture(2, t)?;
    }

    // Content & temporal history preserved across rotation on both displays, served while their epochs are open.
    let at_61 = b.select(61 * S, 61 * S);
    assert_eq!(at_61.frames.len(), 2, "both displays readable after 60 s carry-over rotation: {:?}", at_61.errors);
    let f1 = at_61.frames.iter().find(|f| f.display.id == 1).unwrap();
    let f2 = at_61.frames.iter().find(|f| f.display.id == 2).unwrap();
    assert_eq!((f1.width, f1.height, f1.display.x), (16, 10, 0.0));
    assert_eq!((f2.width, f2.height, f2.display.x), (12, 8, -1920.0));
    assert_eq!(&f1.rgb[..3], &[20, 30, 45]);
    assert_eq!(&f2.rgb[..3], &[90, 125, 150]);

    // Pause twice + trailing empty `set_displays`: must write exactly 1 gap per display total.
    b.finish("screen locked")?;
    b.finish("screen locked")?;
    b.set_displays(vec![]);

    let v_delta = video::write_counters().delta(before_v);
    let b_delta = buffer_counters().delta(before_b);

    // Baseline: Writer::open on every push/repeat_idle/close/gap (>620 opens). Candidate: 1.
    assert_eq!(v_delta.writer_opens, 1, "one Writer::open for the buffer's lifetime");
    // Baseline: detector cloned on all 612 frames/idles. Candidate: only at 1 Hz due ticks (~122).
    assert!(
        b_delta.detector_clones <= 130,
        "detector cloned only on 1 Hz due ticks (got {}, baseline: >610)",
        b_delta.detector_clones
    );
    // Baseline: 2 displays * 2 displays (N^2 select) = 4 decodes + 2 re-encodes on 60 s idle rotation.
    // Candidate: direct keyframe carry-over -> 2 carryovers, 0 decodes, 0 re-encodes, 0 RGB roundtrips.
    assert_eq!(b_delta.idle_rotation_carryovers, 2);
    assert_eq!(b_delta.idle_rotation_decodes, 0);
    assert_eq!(b_delta.idle_rotation_reencodes, 0);
    assert_eq!(b_delta.idle_rotation_rgb_roundtrips, 0);
    // Baseline: finish + set_displays(vec![]) wrote 4 gaps for 2 displays. Candidate: 2.
    assert_eq!(b_delta.gap_writes, 2);

    // The same history persists past the pause: 6 active + 1 carried rotation keyframe per display, and the frames
    // at 61 s read straight from the store. Displays shown again with no epoch open serve nothing (closed safety).
    assert_eq!(b.frame_count(), 14, "6 active + 1 carried rotation keyframe per display");
    assert_eq!(persisted(&b, 1, 61 * S)?, (16, 10, 0.0, [20, 30, 45]));
    assert_eq!(persisted(&b, 2, 61 * S)?, (12, 8, -1920.0, [90, 125, 150]));
    b.set_displays(vec![d1.clone(), d2.clone()]);
    let closed = b.select(61 * S, 61 * S);
    assert!(closed.frames.is_empty(), "a finished recording is never served live");
    assert_eq!(closed.missing_displays, vec![1, 2]);
    Ok(())
}

/// Disk-floor guard and reconfigure safety: proves write guard stops recording cleanly without
/// corrupting prior frames, and reconfigure opens a new epoch with the updated cadence/scale while
/// reusing the same `video::Writer`.
#[test]
fn disk_guard_and_reconfigure_preserve_writer_reuse_and_history() -> Result<()> {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let before_v = video::write_counters();
    let mut b = ScreenBuffer::new(ScreenConfig { fps: 5, ..Default::default() })?;
    let d1 = display(1, 0.0, 0.0, 1920, 1080);
    b.set_displays(vec![d1.clone()]);
    b.push(frame(&d1, 0, 16, 10, [11, 22, 33]))?;

    // Reconfigure fps 5 -> 10: closes epoch 1 and begins epoch 2 on next frame without reopening Writer.
    b.reconfigure(ScreenConfig { fps: 10, ..Default::default() }, 200 * MS)?;
    b.push(frame(&d1, 200 * MS, 16, 10, [44, 55, 66]))?;
    let before_guard = b.select(200 * MS, 200 * MS);
    assert_eq!(before_guard.frames.len(), 1, "the new epoch serves its frame: {:?}", before_guard.errors);
    assert_eq!(&before_guard.frames[0].rgb[..3], &[44, 55, 66]);

    // Trigger disk floor guard: rejects frame and closes epochs cleanly.
    b.set_write_guard(Arc::new(|_| false));
    assert!(b.push(frame(&d1, 300 * MS, 16, 10, [77, 88, 99])).is_err());

    let v_delta = video::write_counters().delta(before_v);
    assert_eq!(v_delta.writer_opens, 1, "reconfigure and guard close reuse the single Writer");
    assert_eq!(b.frame_count(), 2, "both frames prior to disk-floor rejection remain durable");
    assert_eq!(persisted(&b, 1, 100 * MS)?, (16, 10, 0.0, [11, 22, 33]), "epoch 1 intact after the guard");
    assert_eq!(persisted(&b, 1, 200 * MS)?, (16, 10, 0.0, [44, 55, 66]), "epoch 2 intact after the guard");
    assert!(b.select(200 * MS, 200 * MS).frames.is_empty(), "a guarded recording is never served live");
    Ok(())
}

/// macOS native HEVC P-frame 60 s idle rotation: when the last sample before idle is a P-frame
/// (non-keyframe), rotation decodes ONLY that display directly into a 4:2:0 `CVPixelBuffer` and
/// re-encodes via `push_native` with **0 BGRA->RGB / RGB->YUV420 roundtrips**, preserving pixel
/// content and avoiding decoding other displays.
#[cfg(target_os = "macos")]
#[test]
fn macos_native_pframe_idle_rotation_avoids_rgb_roundtrip_and_other_displays() -> Result<()> {
    use heimdall_archive::{live::Queue, store};
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let session = root.join("session-pframe-rot");

    let before_v = video::write_counters();
    let before_b = buffer_counters();
    let mut b = ScreenBuffer::recording(ScreenConfig { fps: 5, ..Default::default() }, session)?;
    let d1 = display(1, 0.0, 0.0, 256, 144);
    let d2 = display(2, -256.0, 0.0, 256, 144);
    b.set_displays(vec![d1.clone(), d2.clone()]);

    // Push 3 slightly changing frames on display 1 (so VideoToolbox emits P-frames on frames 1..2
    // rather than scene-cut IDRs) and 1 static keyframe on display 2.
    b.push(frame(&d1, 0, 128, 72, [186, 186, 186]))?;
    b.push(frame(&d2, 0, 128, 72, [80, 160, 80]))?;
    b.push(frame(&d1, 200 * MS, 128, 72, [188, 188, 188]))?;
    b.push(frame(&d1, 400 * MS, 128, 72, [190, 190, 190]))?;

    // Idle until 60.4 s: display 1 rotates from a P-frame (direct 4:2:0 decode->push_native, 0 RGB
    // roundtrips), display 2 rotates by direct keyframe carry-over (0 decodes, 0 re-encodes).
    b.repeat_idle_fixture(1, 30 * S)?;
    b.repeat_idle_fixture(2, 30 * S)?;
    b.repeat_idle_fixture(1, 60 * S + 400 * MS)?;
    b.repeat_idle_fixture(2, 60 * S + 400 * MS)?;
    b.finish("fixture done")?;
    video::visible(root);
    Queue::shared(root)?.call(|_| Ok(()))?;

    let v_delta = video::write_counters().delta(before_v);
    let b_delta = buffer_counters().delta(before_b);

    assert_eq!(v_delta.writer_opens, 1);
    assert_eq!(b_delta.idle_rotation_rgb_roundtrips, 0, "P-frame rotation stays in 4:2:0 CVPixelBuffer with 0 RGB roundtrips");
    assert!(
        b_delta.idle_rotation_carryovers >= 1,
        "display 2's static keyframe rotated via zero-decode carry-over (got {b_delta:?})"
    );
    assert!(
        b_delta.idle_rotation_decodes <= 1 && b_delta.idle_rotation_reencodes <= 1,
        "at most 1 display decoded/re-encoded on P-frame rotation (baseline: 4 decodes + 2 re-encodes; got {b_delta:?})"
    );

    let db = store::read_index(root)?;
    let sess = store::find_session(&db, "session-pframe-rot")?.unwrap();
    let segs = video::segments(root, sess)?;
    assert_eq!(segs.len(), 4, "2 epochs per display (initial + rotated)");

    // Verify display 1's rotated epoch decodes back to bright grey (~190).
    let d1_rot = segs.iter().filter(|s| s.geometry.display == 1).last().unwrap();
    let mut frames = video::Frames::default();
    let (img, _, _) = frames.rgb_with_sample(root, sess, d1_rot.id, 60 * S + 400 * MS, &mut || true)?;
    let px = img.get_pixel(64, 36).0;
    assert!(px[0] > 160 && px[1] > 160 && px[2] > 160, "rotated P-frame preserved brightness: {px:?}");
    Ok(())
}
