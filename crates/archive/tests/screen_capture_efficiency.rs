//! Offline counted baseline/candidate regression fixtures for screen capture persistence,
//! incremental projection, readback caching, and (on macOS) hardware HEVC format/tier/backfill
//! recomputation savings. Uses synthetic frames and isolated temp stores only.
use anyhow::Result;
use heimdall_archive::{
    forget::{self, Kind, Request},
    live::Queue,
    store,
    timeline::{
        self,
        recording::{Context, Detector, Observation},
        ScreenChange, Search,
    },
    video, Journal,
};
use std::{path::Path, sync::Mutex};

const S: u64 = 1_000_000_000;
const MS: u64 = 1_000_000;
const W: u64 = 1_755_000_000 * S;

/// Serialize counter-observing tests in this binary so process-wide relaxed counters reflect only
/// the active test's workload.
static TEST_LOCK: Mutex<()> = Mutex::new(());

fn settle(root: &Path) -> Result<()> {
    video::visible(root);
    Queue::shared(root)?.call(|_| Ok(()))
}

fn png_solid(w: u32, h: u32, rgb: [u8; 3]) -> Result<Vec<u8>> {
    let mut out = std::io::Cursor::new(vec![]);
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(w, h, image::Rgb(rgb)))
        .write_to(&mut out, image::ImageFormat::Png)?;
    Ok(out.into_inner())
}

fn context(app: &str, title: &str, window_id: u32) -> Context {
    Context {
        app: Some(app.into()),
        window_title: title.into(),
        window_id: Some(window_id),
    }
}

/// Active multi-display 5 fps batching (distinct display IDs, negative secondary origin, distinct
/// geometry): proves single SHA-256 per sample, zero format JSON parses on normal frames,
/// pre-clipped intra-batch `video_samples` avoiding per-frame `UPDATE`, coalesced
/// `video_segments.end_ns` updates, and single `.hvs` open per epoch on readback — with exact
/// timestamps, geometry, and payload bytes preserved.
#[test]
fn active_multidisplay_batch_eliminates_redundant_hashes_updates_parses_and_opens() -> Result<()> {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let session_path = root.join("session-active-eff");

    let before = video::write_counters();
    let writer = video::Writer::open(&session_path)?;

    let g1 = video::Geometry { display: 1, x: 0.0, y: 0.0, width: 32, height: 18 };
    let g2 = video::Geometry { display: 2, x: -1920.0, y: 120.0, width: 24, height: 16 };
    let f1 = video::Format { width: 32, height: 18, hvcc: vec![], parameters: vec![] };
    let f2 = video::Format { width: 24, height: 16, hvcc: vec![], parameters: vec![] };

    let s1 = writer.begin(&g1, &f1, 0, W, 5)?;
    let s2 = writer.begin(&g2, &f2, 0, W, 5)?;

    let frames_per_display = 10u64; // 2 s at 5 fps -> 2 batches
    let period = 200 * MS;
    let coverage = period + period / 2;
    let mut expected_1 = Vec::new();
    let mut expected_2 = Vec::new();

    for i in 0..frames_per_display {
        let host = i * period;
        let d1 = png_solid(32, 18, [(10 + i * 15) as u8, 40, 80])?;
        let d2 = png_solid(24, 16, [80, (20 + i * 15) as u8, 120])?;
        writer.append_screen(
            s1,
            &video::Sample { host_ns: host, end_ns: host + coverage, key: true, data: d1.clone() },
            None,
        )?;
        writer.append_screen(
            s2,
            &video::Sample { host_ns: host, end_ns: host + coverage, key: true, data: d2.clone() },
            None,
        )?;
        expected_1.push((host, d1));
        expected_2.push((host, d2));
    }
    settle(root)?;
    let write_delta = video::write_counters().delta(before);

    let total_samples = frames_per_display * 2; // 20
    // Baseline: 2 hashes/sample (40), 1 format JSON parse/sample (20), 1 sample UPDATE/sample (20),
    // 1 segment end UPDATE/sample (20).
    assert_eq!(write_delta.writer_opens, 1);
    assert_eq!(write_delta.sample_inserts, total_samples);
    assert_eq!(write_delta.sample_hashes, total_samples, "single SHA-256 per sample (baseline: {})", total_samples * 2);
    assert_eq!(write_delta.segment_format_parses, 0, "no format JSON parses on normal frames (baseline: {total_samples})");
    assert!(
        write_delta.sample_updates <= 4,
        "intra-batch pre-clip eliminates most sample UPDATEs (got {}, baseline: {total_samples})",
        write_delta.sample_updates
    );
    assert!(
        write_delta.segment_end_updates <= 6,
        "segment end_ns updates coalesced per batch (got {}, baseline: {total_samples})",
        write_delta.segment_end_updates
    );

    // Readback check: cached `.hvs` file handle opens once per segment file, not once per sample.
    let read_before = video::write_counters();
    let got_1 = video::samples(root, s1, u64::MAX / 2)?;
    let got_2 = video::samples(root, s2, u64::MAX / 2)?;
    let read_delta = video::write_counters().delta(read_before);

    assert_eq!(read_delta.hvs_file_opens, 2, "one .hvs open per epoch (baseline: {total_samples})");
    assert_eq!(got_1.len(), expected_1.len());
    assert_eq!(got_2.len(), expected_2.len());
    for (i, ((eh, ed), s)) in expected_1.iter().zip(&got_1).enumerate() {
        let expected_end = if i + 1 < expected_1.len() {
            expected_1[i + 1].0
        } else {
            eh + coverage
        };
        assert_eq!((s.host_ns, s.end_ns, s.key), (*eh, expected_end, true));
        assert_eq!(&s.data, ed, "display 1 frame {i} payload preserved bit-for-bit");
    }
    for (i, ((eh, ed), s)) in expected_2.iter().zip(&got_2).enumerate() {
        let expected_end = if i + 1 < expected_2.len() {
            expected_2[i + 1].0
        } else {
            eh + coverage
        };
        assert_eq!((s.host_ns, s.end_ns, s.key), (*eh, expected_end, true));
        assert_eq!(&s.data, ed, "display 2 frame {i} payload preserved bit-for-bit");
    }

    // Distinct display geometry (including negative origin) preserved in catalogue.
    let db = store::read_index(root)?;
    let sess = store::find_session(&db, "session-active-eff")?.unwrap();
    let segs = video::segments(root, sess)?;
    assert_eq!(segs.len(), 2);
    assert_eq!((segs[0].geometry.display, segs[0].geometry.x, segs[0].geometry.width), (1, 0.0, 32));
    assert_eq!((segs[1].geometry.display, segs[1].geometry.x, segs[1].geometry.width), (2, -1920.0, 24));
    Ok(())
}

/// Idle coalescing across interleaved displays + incremental `screen_timeline::project` over 30 s
/// (6 flushes) + `Detector` stack-grid reuse over 30 ticks: proves coalesced DB extends,
/// zero redundant `chunk_tags`/`chunk_links` rewrites on state extensions, non-doubled moment
/// refreshes, linear-in-delta event JSON parses & sample row scans, and 1 total detector grid
/// allocation across 30 ticks — with exact final timeline chunks, links, tags, and moments.
#[test]
fn idle_coalescing_incremental_projection_and_detector_grid_reuse() -> Result<()> {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let writer = video::Writer::open(&root.join("session-idle-proj"))?;

    let g1 = video::Geometry { display: 1, x: 0.0, y: 0.0, width: 64, height: 36 };
    let f1 = video::Format { width: 64, height: 36, hvcc: vec![], parameters: vec![] };
    let seg = writer.begin(&g1, &f1, 0, W, 5)?;

    let before = video::write_counters();
    let mut detector = Detector::default();
    let period = 200 * MS;
    let coverage = period + period / 2;

    // 30 seconds at 5 fps: 150 frames, with 1 Hz observations and a window title change every 5 s
    // (6 boundary events across 6 projections).
    let mut rgb_a = vec![40u8; 64 * 36 * 3];
    for tick in 0..150u64 {
        let host = tick * period;
        let sec = tick / 5;
        let page = sec / 5;
        let ctx = context("editor", &format!("doc-{page}"), 10 + page as u32);
        let obs = if tick == 0 || tick % 5 == 0 {
            if tick % 25 == 0 {
                rgb_a.fill((40 + (page as u8) * 30).wrapping_add(1));
            }
            detector.observe(host, 64, 36, &rgb_a, ctx)?
        } else {
            None
        };
        if tick == 0 || tick % 5 == 0 {
            let png = png_solid(64, 36, [rgb_a[0], rgb_a[1], rgb_a[2]])?;
            writer.append_screen(
                seg,
                &video::Sample { host_ns: host, end_ns: host + coverage, key: true, data: png },
                obs.as_ref(),
            )?;
        } else {
            writer.extend_screen_at(seg, host + coverage, obs.as_ref(), Some(host))?;
        }
    }
    writer.close(seg)?;
    settle(root)?;
    let delta = video::write_counters().delta(before);

    // 1. Detector allocates its baseline grid exactly once (first observation), then reuses in place
    //    on every subsequent visual/page change and zero-allocates on unchanged ticks (baseline: 30).
    assert_eq!(delta.detector_grid_allocs, 1, "baseline grid allocated once across 30 ticks (baseline: 30)");
    // 2. Idle callbacks (120 calls) coalesce inside each batch: one extension row write per run of idle
    //    callbacks between two appends of the same batch. The batches are counted here from the writer's own
    //    rule (`video::batch_item`, `extend_screen_at`): a push joins the batch, which is handed over once the
    //    push's host time is `BATCH_NS` past the batch's first; an append ends the trailing extension, so the next
    //    idle callback starts a new one, as a new batch does. With a 200 ms period and an append every fifth tick
    //    the batches run [append, idle, append], [idle, append, idle], ... : 45 extension writes in 26 batches,
    //    not one per 1 s batch (the earlier `<= 40` miscounted the boundaries). A batch held past `BATCH_WALL` of
    //    wall time (one tick group stalled a second) or by the `FLUSH_AGE` flusher would split it elsewhere.
    let expected_extends = {
        let (mut writes, mut first, mut trailing) = (0u64, None::<u64>, false);
        for tick in 0..150u64 {
            let host = tick * period;
            let start = *first.get_or_insert(host);
            if tick % 5 == 0 {
                trailing = false;
            } else if !trailing {
                writes += 1;
                trailing = true;
            }
            if host - start >= video::BATCH_NS {
                (first, trailing) = (None, false);
            }
        }
        writes
    };
    assert_eq!(expected_extends, 45, "the batch boundaries of 150 ticks at 200 ms with an append every fifth");
    assert_eq!(
        delta.extend_db_ops, expected_extends,
        "idle extensions coalesced per run within each batch (baseline: 120)"
    );
    // 3. Incremental `project` parses only floor + new events per projection rather than all prior
    //    events every time: 6 distinct boundary events + at most 1 floor event per projection (baseline
    //    quadratic sum 1+2+3+4+5+6+6 = 27+, growing to hundreds over a 60 s busy epoch).
    assert!(
        delta.screen_event_json_parses <= 18,
        "incremental event JSON parsing (got {})",
        delta.screen_event_json_parses
    );
    // 4. Indexed PK range scan in `project` visits only delta samples (+1 floor), not full segment
    //    prefix on every flush (30 samples total across 6-7 projections -> baseline ~110+ scans).
    assert!(
        delta.project_sample_rows_scanned <= 48,
        "indexed sample scan visits delta rows only (got {}, baseline: >100)",
        delta.project_sample_rows_scanned
    );
    // 5. Exactly 6 screen states created (one per 5 s doc change), so relation rewrites == 6 chunks
    //    (+ moment creation), never rewritten on every extension/close.
    let db = store::read_index(root)?;
    let mut cs = timeline::search(
        &db,
        &Search { kinds: vec!["screen".into()], limit: 100, ..Default::default() },
    )?;
    cs.sort_by_key(|c| c.start_ns);
    assert_eq!(cs.len(), 6, "all 6 temporal screen states preserved");
    assert_eq!(cs[0].start_ns, 0);
    assert_eq!(cs.last().unwrap().end_ns, 149 * period + coverage);
    assert!(cs.windows(2).all(|w| w[0].end_ns == w[1].start_ns), "contiguous temporal coverage");
    assert!(cs.iter().all(|c| c.links.iter().any(|l| l.relation == "video_frame")));
    assert!(cs.iter().all(|c| c.tags.iter().any(|t| t.key == "window_title")));
    assert!(
        delta.timeline_relation_rewrites <= 12,
        "no redundant tag/link rewrites on extensions/closes (got {})",
        delta.timeline_relation_rewrites
    );
    Ok(())
}

/// `video::Frames` ascending multi-frame readback: proves one `store::read_index` open and one
/// `.hvs` file open across 4 reads, with static-sample cache hit (1 decode for repeated timestamps)
/// and exact `(sample_host, sample_end)` + pixel preservation.
#[test]
fn frames_reader_reuses_index_connection_hvs_handle_and_static_decode() -> Result<()> {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let writer = video::Writer::open(&root.join("session-frames-eff"))?;
    let geom = video::Geometry { display: 1, x: 0.0, y: 0.0, width: 16, height: 16 };
    let fmt = video::Format { width: 16, height: 16, hvcc: vec![], parameters: vec![] };
    let seg = writer.begin(&geom, &fmt, 0, W, 5)?;
    let p0 = png_solid(16, 16, [11, 22, 33])?;
    let p1 = png_solid(16, 16, [44, 55, 66])?;
    writer.append_screen(seg, &video::Sample { host_ns: 0, end_ns: 2 * S, key: true, data: p0 }, None)?;
    writer.append_screen(seg, &video::Sample { host_ns: 2 * S, end_ns: 4 * S, key: true, data: p1 }, None)?;
    writer.close(seg)?;
    settle(root)?;

    let db = store::read_index(root)?;
    let sess = store::find_session(&db, "session-frames-eff")?.unwrap();

    let before = video::write_counters();
    let mut frames = video::Frames::default();
    let (img0, h0, e0) = frames.rgb_with_sample(root, sess, seg, 100 * MS, &mut || true)?;
    let (img1, h1, e1) = frames.rgb_with_sample(root, sess, seg, 900 * MS, &mut || true)?;
    let (img2, h2, e2) = frames.rgb_with_sample(root, sess, seg, 2 * S + 100 * MS, &mut || true)?;
    let (img3, h3, e3) = frames.rgb_with_sample(root, sess, seg, 3 * S + 500 * MS, &mut || true)?;
    let delta = video::write_counters().delta(before);

    // Baseline: 4 SQLite index opens, 4 PNG decodes. Candidate: 1 index open, 2 decodes (1 per distinct sample).
    assert_eq!(delta.frames_index_opens, 1, "index opened once across 4 reads (baseline: 4)");
    assert_eq!(frames.decoded, 2, "static samples served from cache (baseline: 4)");
    assert_eq!((h0, e0, h1, e1), (0, 2 * S, 0, 2 * S));
    assert_eq!((h2, e2, h3, e3), (2 * S, 4 * S, 2 * S, 4 * S));
    assert_eq!(img0.get_pixel(0, 0).0, [11, 22, 33]);
    assert_eq!(img1.get_pixel(0, 0).0, [11, 22, 33]);
    assert_eq!(img2.get_pixel(0, 0).0, [44, 55, 66]);
    assert_eq!(img3.get_pixel(0, 0).0, [44, 55, 66]);
    Ok(())
}

/// Failure & recovery safety for intra-batch pre-clipping (`deferred_unclip`): an SQLite trigger
/// aborts frame #3 inside a 5-frame batch. Frame #2's pre-clipped `end_ns` MUST be restored to its
/// original jitter coverage so no coverage is lost, and subsequent frames recover once the fault
/// clears.
#[test]
fn deferred_unclip_restores_previous_sample_coverage_when_next_insert_fails() -> Result<()> {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let writer = video::Writer::open(&root.join("session-unclip-fail"))?;
    let geom = video::Geometry { display: 1, x: 0.0, y: 0.0, width: 8, height: 8 };
    let fmt = video::Format { width: 8, height: 8, hvcc: vec![], parameters: vec![] };
    let seg = writer.begin(&geom, &fmt, 0, W, 5)?;
    settle(root)?;

    // Fault injection: abort only sample at host_ns = 400 ms (frame #3).
    Queue::shared(root)?.call(|db| {
        db.execute_batch(
            "CREATE TRIGGER fail_frame_3 BEFORE INSERT ON video_samples
             WHEN NEW.host_ns = 400000000
             BEGIN SELECT RAISE(ABORT, 'injected frame 3 fault'); END;",
        )?;
        Ok(())
    })?;

    let period = 200 * MS;
    let coverage = period + period / 2; // 300 ms
    let png = png_solid(8, 8, [9, 9, 9])?;
    for i in 0..5u64 {
        let host = i * period;
        let _ = writer.append_screen(
            seg,
            &video::Sample { host_ns: host, end_ns: host + coverage, key: true, data: png.clone() },
            None,
        );
    }
    settle(root)?;

    let samples = video::samples(root, seg, u64::MAX / 2)?;
    let spans: Vec<(u64, u64)> = samples.iter().map(|s| (s.host_ns, s.end_ns)).collect();
    // Frame #2 (200 ms) was pre-clipped to 400 ms expecting frame #3, then restored to 200+300=500 ms
    // when frame #3 aborted; frame #4 (600 ms) and frame #5 (800 ms) still committed cleanly!
    assert_eq!(
        spans,
        vec![
            (0, 200 * MS),
            (200 * MS, 500 * MS),
            (600 * MS, 800 * MS),
            (800 * MS, 800 * MS + coverage),
        ],
        "aborted frame #3 restores frame #2's full jitter tail without losing later frames"
    );

    // Clear fault and verify continued recording succeeds.
    Queue::shared(root)?.call(|db| {
        db.execute_batch("DROP TRIGGER fail_frame_3;")?;
        Ok(())
    })?;
    writer.append_screen(
        seg,
        &video::Sample { host_ns: S, end_ns: S + coverage, key: true, data: png },
        None,
    )?;
    settle(root)?;
    let after = video::samples(root, seg, u64::MAX / 2)?;
    assert_eq!(after.len(), 5);
    assert_eq!(after.last().unwrap().host_ns, S);
    Ok(())
}

/// Privacy / forget invariance under batching and coalesced extensions: forgetting a wall-clock
/// range removes samples in that range and prevents coalesced idle extensions/observations inside
/// the forgotten range from resurrecting coverage, while keeping observations after the range.
#[test]
fn forget_invariance_holds_under_batched_appends_and_coalesced_extends() -> Result<()> {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let writer = video::Writer::open(&root.join("session-forget-eff"))?;
    let geom = video::Geometry { display: 1, x: 0.0, y: 0.0, width: 8, height: 8 };
    let fmt = video::Format { width: 8, height: 8, hvcc: vec![], parameters: vec![] };
    let seg = writer.begin(&geom, &fmt, 0, W, 5)?;
    let png = png_solid(8, 8, [50, 60, 70])?;
    let ctx = context("browser", "private", 1);
    writer.append_screen(
        seg,
        &video::Sample { host_ns: 0, end_ns: 2 * S, key: true, data: png.clone() },
        Some(&Observation { context: ctx.clone(), change: ScreenChange::VisualChange }),
    )?;
    writer.append_screen(
        seg,
        &video::Sample { host_ns: 2 * S, end_ns: 4 * S, key: true, data: png },
        None,
    )?;
    settle(root)?;

    // Forget [W + 1s, W + 5s) on screen.
    let req = Request::new(W + S, W + 5 * S, &[Kind::Screen], "test")?;
    let report = forget::run(root, &req, true)?;
    assert!(report.rows("video_samples") >= 1);

    // Attempt coalesced idle extensions inside the forgotten range on the closed epoch: must be ignored.
    writer.extend_screen_at(
        seg,
        3 * S,
        Some(&Observation { context: ctx.clone(), change: ScreenChange::PageLoad }),
        Some(2 * S + 500 * MS),
    )?;
    writer.extend_screen_at(seg, 4 * S, None, Some(3 * S + 500 * MS))?;
    settle(root)?;

    let db = store::read_index(root)?;
    let max_end: Option<i64> = db.query_row(
        "SELECT max(end_ns) FROM video_samples WHERE segment=?1",
        [seg],
        |r| r.get(0),
    )?;
    assert!(
        max_end.is_none_or(|e| e as u64 <= S),
        "forgotten range [1s, 5s) must stay empty; max_end={max_end:?}"
    );
    Ok(())
}

/// Screenshot archival (`Journal::image`): proves single SHA-256 pass per stored image (baseline: 3)
/// with exact round-trip bytes preserved.
#[test]
fn journal_image_hashes_once_and_roundtrips_exact_bytes() -> Result<()> {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir()?;
    let session = dir.path().join("session-img-eff");
    let journal = Journal::open(&session)?;
    let png = png_solid(32, 32, [200, 100, 50])?;

    let before = video::write_counters();
    let id = journal.image(&png, "image/png")?;
    let delta = video::write_counters().delta(before);

    assert_eq!(delta.image_hashes, 1, "single SHA-256 pass per archived screenshot (baseline: 3)");
    let (mime, got) = journal.image_bytes(&id)?;
    assert_eq!(mime, "image/png");
    assert_eq!(got, png);
    Ok(())
}

/// macOS hardware HEVC regression: proves format-description caching (1 extraction across 15 frames
/// vs baseline 15), zero-CPU-RGB-copy same-size tiering (`tier_rgb_copies == 0` + direct 4:2:0
/// decode-to-encode + single cold hash per sample), and zero-full-frame-copy `backfill()`
/// (`backfill_rgb_copies == 0`) with decoded pixel & timeline chunk preservation.
#[cfg(target_os = "macos")]
#[test]
fn macos_hevc_format_cache_direct_420_tiering_and_zero_copy_backfill() -> Result<()> {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let writer = video::Writer::open(&root.join("session-hevc-eff"))?;

    let (w, h) = (128u32, 72u32);
    let geom = video::Geometry { display: 1, x: 0.0, y: 0.0, width: w, height: h };
    let full = video::native::is_420(video::native::SCREEN_PIXEL_FORMAT).unwrap();
    let mut encoder = video::native::Encoder::new(w, h, 5, 0.8)?;

    let before_enc = video::write_counters();
    let mut rgb = vec![30u8; (w * h * 3) as usize];
    let p0 = video::native::yuv420_from_rgb(&rgb, w, h, full)?;
    video::native::untag(&p0);
    let (fmt, s0) = encoder.encode_pixels(&p0, 0, 200 * MS)?;
    // Stamp epoch 2 days in the past so tiering is eligible immediately.
    let old_wall = heimdall_archive::wall_ns().saturating_sub(2 * heimdall_archive::DAY_NS);
    let seg = writer.begin(&geom, &fmt, 0, old_wall, 5)?;
    writer.append_screen(seg, &s0, None)?;

    for i in 1..15u64 {
        if i == 10 {
            rgb.fill(210);
        }
        let px = video::native::yuv420_from_rgb(&rgb, w, h, full)?;
        video::native::untag(&px);
        let sample = encoder.encode_pixels_sample(&px, i * 200 * MS, (i + 1) * 200 * MS)?;
        writer.append_screen(seg, &sample, None)?;
    }
    writer.close(seg)?;
    settle(root)?;
    let enc_delta = video::write_counters().delta(before_enc);

    assert_eq!(
        enc_delta.hevc_format_extractions, 1,
        "CMFormatDescription extracted once across 15 encoded frames (baseline: 15)"
    );
    assert_eq!(enc_delta.sample_hashes, 15, "single SHA-256 per encoded sample (baseline: 30)");

    // Backfill unprojected epoch directly from BGRA CVPixelBuffer points (0 full-frame RGB copies).
    let before_bf = video::write_counters();
    let backfilled = timeline::recording::backfill(root, &mut || true)?;
    let bf_delta = video::write_counters().delta(before_bf);
    assert_eq!(backfilled, 1);
    assert_eq!(
        bf_delta.backfill_rgb_copies, 0,
        "HEVC backfill samples 2,304 points directly from CVPixelBuffer with 0 full-frame RGB copies"
    );
    let db = store::read_index(root)?;
    let cs = timeline::search(
        &db,
        &Search { kinds: vec!["screen".into()], limit: 20, ..Default::default() },
    )?;
    assert!(cs.len() >= 2, "visual change at frame 10 (2 s) projected into distinct screen states");

    // Tier the 2-day-old epoch: same-size 4:2:0 decode->encode with 0 CPU RGB copies and 1 hash/cold sample.
    let before_tier = video::write_counters();
    let tiered = video::tier_while(root, heimdall_archive::wall_ns(), 4, &mut || true)?;
    let tier_delta = video::write_counters().delta(before_tier);
    assert_eq!(tiered.tiered, 1, "epoch tiered cleanly: {tiered:?}");
    assert_eq!(tier_delta.tier_rgb_copies, 0, "same-size screen tiering makes 0 CPU RGB copies");
    assert_eq!(tier_delta.hevc_format_extractions, 1, "cold encoder extracts format once");

    let cold_samples = video::samples(root, seg, u64::MAX / 2)?;
    assert!(!cold_samples.is_empty());
    // Single SHA-256 per cold sample (not re-hashed inside `swap`), plus cold readback hashes are
    // pack-verified directly via `hash(&data)` rather than `count_sample_hash`.
    assert_eq!(
        tier_delta.sample_hashes,
        cold_samples.len() as u64,
        "cold samples hashed once before swap (baseline: 2x)"
    );

    // Cold epoch decodes cleanly via Frames.
    let sess = store::find_session(&db, "session-hevc-eff")?.unwrap();
    let mut frames = video::Frames::default();
    let (img, _, _) = frames.rgb_with_sample(root, sess, seg, 2 * S, &mut || true)?;
    assert_eq!(img.dimensions(), (w, h));
    assert!(img.get_pixel(w / 2, h / 2).0[0] > 170, "bright frame at 2 s preserved after tiering");
    Ok(())
}
