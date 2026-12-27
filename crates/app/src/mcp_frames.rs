//! Evidence extraction from committed screen recording; no native capture or permission prompts.
use agent::{
    delivery::DeliveryPermit,
    mcp_contract::{utc, wall_ns, IMAGE_BYTES},
};
use anyhow::{ensure, Context, Result};
use base64::Engine;
use heimdall_archive::{store, video};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::{atomic::Ordering, Arc},
};
/// `screen_frames` while Seeing is off: a plain failure that never names the switch.
pub const SCREEN_FRAMES_UNAVAILABLE: &str = "CAPTURE_UNAVAILABLE: no screen frames are available";
pub async fn frames(
    tools: &crate::bridge::Tools,
    args: Value,
    permit: &DeliveryPermit,
) -> Result<Value> {
    permit.check()?;
    // Seeing off covers current and historical reads; the error never names the switch.
    ensure!(!tools.screen_off.load(Ordering::Acquire),"{}",SCREEN_FRAMES_UNAVAILABLE);
    let session = tools
        .archive_session
        .lock()
        .unwrap()
        .clone()
        .context("ARCHIVE_UNAVAILABLE: screen store is not attached")?;
    let root = crate::archive::store_root(&session);
    let permit = permit.clone();
    let cancellation = Arc::new(crate::index::SearchCancellation::new());
    let _cancel = crate::index::CancelSearch(cancellation.clone());
    tokio::task::spawn_blocking(move || extract(root, session, args, permit, cancellation)).await?
}
fn extract(
    root: PathBuf,
    session: PathBuf,
    args: Value,
    permit: DeliveryPermit,
    cancellation: Arc<crate::index::SearchCancellation>,
) -> Result<Value> {
    extract_counted(root, session, args, permit, cancellation).map(|(value, _)| value)
}
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ExtractCounts {
    samples_decoded: usize,
    images_encoded: usize,
}
fn extract_counted(
    root: PathBuf,
    session: PathBuf,
    args: Value,
    permit: DeliveryPermit,
    cancellation: Arc<crate::index::SearchCancellation>,
) -> Result<(Value, ExtractCounts)> {
    permit.check()?;
    // The screen recorder's last second waits in its batch (`video::Writer`): committed first, so "now" has its frame.
    heimdall_archive::video::visible(&root);
    let _pin = heimdall_archive::compact::reader_lock(&root)?;
    let db = store::read_index(&root)?;
    crate::index::install_search_cancellation(&db, cancellation.clone(), permit.clone())?;
    *cancellation.active.lock().unwrap() = Some(db.get_interrupt_handle());
    let count = args["count"].as_u64().unwrap_or(1) as usize;
    let display = args["display_id"]
        .as_str()
        .map(str::parse::<u32>)
        .transpose()?;
    let (session_id, from, to, chunk, whole_second) = if let Some(id) = args["chunk_id"].as_str() {
        let row:Option<(i64,i64,i64)>=db.query_row("SELECT session,start_wall_ns,end_wall_ns FROM timeline_chunks WHERE id=? AND kind='screen'",[id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
        let (s, a, b) =
            row.context("FRAME_NOT_FOUND: use a screen chunk returned by timeline_search")?;
        (Some(s), a as u64, b as u64, true, false)
    } else {
        let at = args["at"].as_str().unwrap_or("now");
        let wall = if at == "now" {
            agent::now_ms() * 1_000_000
        } else {
            wall_ns(at)?
        };
        let current = at == "now";
        let id = if current {
            let name = session
                .file_name()
                .context("session name missing")?
                .to_string_lossy();
            Some(store::find_session(&db, &name)?.context("screen session missing")?)
        } else {
            None
        };
        (id, wall.saturating_sub(10_000_000_000), wall, false, !current && wall % 1_000_000_000 == 0)
    };
    // 4294967280 is the camera's epochs (`heimdall_archive::video::CAMERA_DISPLAY`, camera and gaze, night 1120):
    // screen frames never come from the camera (`camera_epochs_are_never_screen_frames`).
    let query=|to:u64|->Result<Vec<_>>{Ok(db.prepare("SELECT id,session,geometry,format,start_ns,end_ns,wall_ns,fps,tier,closed FROM video_segments WHERE (?1 IS NULL OR session=?1) AND (?2 IS NULL OR display=?2) AND display<>4294967280 AND wall_ns<=?4 AND wall_ns+(end_ns-start_ns)>=?3 AND end_ns>start_ns ORDER BY wall_ns DESC,display,id DESC LIMIT 16")?.query_map(params![session_id,display,from as i64,to as i64],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,i64>(4)?,r.get::<_,i64>(5)?,r.get::<_,i64>(6)?,r.get::<_,i64>(7)?,r.get::<_,String>(8)?,r.get::<_,bool>(9)?)))?.collect::<rusqlite::Result<Vec<_>>>()?)};
    // An archived time is exact: the frame at it (or the last one before it). `timeline_search` prints times cut to
    // whole seconds, so a time on the second with nothing at or before it means that second: its first frame, from a
    // segment that began 33 ms into it (bug note 2026-10-26T21-31, part 2). Never the second's last frame (review
    // 27 Oct: the widened window returned that even when a frame stood at the time itself).
    let mut segments=query(to)?;
    let first_in_second=whole_second&&segments.is_empty();
    if first_in_second { segments=query(to+999_999_999)?; }
    let to=if first_in_second { to+999_999_999 } else { to };
    ensure!(
        !segments.is_empty(),
        "FRAME_NOT_FOUND: no committed frame in this ten-second lookup window"
    );
    let mut candidates = vec![];
    let mut used = std::collections::HashSet::new();
    for (id, s, geometry, format, start, end, wall, fps, tier, closed) in segments {
        let geometry: video::Geometry = serde_json::from_str(&geometry)?;
        if !chunk && !used.insert(geometry.display) {
            continue;
        }
        let seg = video::Segment {
            id,
            session: s,
            geometry,
            format: serde_json::from_str(&format)?,
            start_ns: start as u64,
            end_ns: end as u64,
            wall_ns: wall as u64,
            fps: fps as u32,
            tier,
            closed,
        };
        let low = from.max(seg.wall_ns);
        let high = to.min(seg.wall_ns + seg.end_ns - seg.start_ns - 1);
        if low > high {
            continue;
        }
        for i in 0..if chunk { count } else { 1 } {
            let wall = if count > 1 && chunk {
                low + (high - low) * i as u64 / (count - 1) as u64
            } else if first_in_second {
                low
            } else {
                high
            };
            let host = seg.start_ns + wall - seg.wall_ns;
            candidates.push((wall, host, seg.clone()));
        }
        if !chunk {
            break;
        }
        if candidates.len() >= count {
            break;
        }
    }
    candidates.sort_by_key(|c| c.0);
    candidates.truncate(count);
    let mut content = vec![];
    let mut bytes = 0;
    let mut warnings = vec![];
    let mut decoder_frames = video::Frames::default();
    let mut images_encoded = 0usize;
    struct EncodedSample {
        segment: i64,
        sample_host: u64,
        sample_end: u64,
        width: u32,
        height: u32,
        encoded: String,
    }
    let mut last_encoded: Option<EncodedSample> = None;
    let quality = args["quality"].as_str().unwrap_or("preview");
    let archived =
        args.get("chunk_id").is_some() || args["at"].as_str().is_some_and(|a| a != "now");
    for (wall, host, seg) in candidates {
        permit.check()?;
        let result = (|| -> Result<(Value, String, u64, u64)> {
            let (pixels, sample_host, sample_end) = decoder_frames.rgb_with_sample(
                &root,
                seg.session,
                seg.id,
                host,
                &mut || permit.check().is_ok() && !cancellation.cancelled(),
            )?;
            permit.check()?;
            let cached = last_encoded
                .as_ref()
                .filter(|c| {
                    c.segment == seg.id
                        && c.sample_host == sample_host
                        && c.sample_end == sample_end
                })
                .map(|c| (c.width, c.height, c.encoded.clone()));
            let (out_w, out_h, encoded) = if let Some(hit) = cached {
                hit
            } else {
                let (w, h) = pixels.dimensions();
                ensure!(
                    w as usize * h as usize <= 32 * 1024 * 1024,
                    "frame pixel bound exceeded"
                );
                let pixels = if quality == "preview" && w.max(h) > 1280 {
                    let ratio = 1280. / w.max(h) as f64;
                    image::imageops::resize(
                        &pixels,
                        (w as f64 * ratio) as u32,
                        (h as f64 * ratio) as u32,
                        image::imageops::FilterType::Triangle,
                    )
                } else {
                    pixels
                };
                let (out_w, out_h) = pixels.dimensions();
                let mut data = vec![];
                if quality == "full" {
                    pixels.write_to(
                        &mut std::io::Cursor::new(&mut data),
                        image::ImageFormat::Png,
                    )?;
                } else {
                    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut data, 82)
                        .encode_image(&pixels)?;
                }
                let encoded = base64::engine::general_purpose::STANDARD.encode(data);
                images_encoded += 1;
                last_encoded = Some(EncodedSample {
                    segment: seg.id,
                    sample_host,
                    sample_end,
                    width: out_w,
                    height: out_h,
                    encoded: encoded.clone(),
                });
                (out_w, out_h, encoded)
            };
            let capture = seg.wall_ns + (sample_host - seg.start_ns);
            let end = seg.wall_ns + (sample_end - seg.start_ns);
            Ok((
                json!({"frame_id":format!("screen:{}:{}:{}",seg.session,seg.id,sample_host),"capture":utc(capture),"coverage_at":utc(wall),"display_id":seg.geometry.display.to_string(),"display":{"x":seg.geometry.x,"y":seg.geometry.y,"width":seg.geometry.width,"height":seg.geometry.height},"width":out_w,"height":out_h,"quality":quality,"archived":archived,"source_tier":seg.tier}),
                encoded,
                capture,
                end,
            ))
        })();
        match result {
            Ok((metadata, encoded, capture, end)) => {
                ensure!(
                    bytes + encoded.len() < IMAGE_BYTES,
                    "OUTPUT_TOO_LARGE: request a preview or fewer frames"
                );
                bytes += encoded.len();
                content.push(json!({"type":"text","text":metadata.to_string()}));
                // Keep the sample's exact clock with its bytes through plain-text rendering and timeline fan-out.
                content.push(json!({"type":"image","_meta":{(heimdall_emergency::relay_images::CAPTURE):capture.to_string(),(heimdall_emergency::relay_images::END):end.to_string()},"mimeType":if quality=="full"{"image/png"}else{"image/jpeg"},"data":encoded}));
            }
            Err(e) => warnings.push(undecoded(&e, utc(wall), &permit, &cancellation)?),
        }
    }
    ensure!(
        !content.is_empty(),
        "FRAME_NOT_FOUND: committed frames could not be decoded; choose another time"
    );
    for warning in warnings {
        content.push(json!({"type":"text","text":warning}));
    }
    permit.check()?;
    Ok((
        json!({"content":content}),
        ExtractCounts {
            samples_decoded: decoder_frames.decoded,
            images_encoded,
        },
    ))
}

/// The warning for a frame that failed: logged with its reason. A stop (the Agent turned off, the call dropped) fails
/// the call as itself instead: it used to read "could not be decoded; choose another time".
fn undecoded(error: &anyhow::Error, at: String, permit: &DeliveryPermit, cancellation: &crate::index::SearchCancellation) -> Result<String> {
    permit.check()?;
    ensure!(!cancellation.cancelled(), "archive search cancelled");
    eprintln!("screen_frames: frame at {at} not decoded: {error:#}");
    Ok(format!("Frame at {at} could not be decoded; choose another time"))
}

#[cfg(test)]
mod tests {
    use super::*;
    /// ARC-26: a frame failing because the call was stopped said "could not be decoded; choose another time".
    #[test]
    fn a_stopped_call_is_not_an_undecodable_frame() -> Result<()> {
        let d = tempfile::tempdir()?;
        let tools = crate::bridge::Tools::new(d.path(), d.path());
        let p = tools.agent_enabled.permit()?;
        let cancellation = Arc::new(crate::index::SearchCancellation::new());
        let failed = anyhow::anyhow!("interrupted");
        assert_eq!(undecoded(&failed, "12:00".into(), &p, &cancellation)?, "Frame at 12:00 could not be decoded; choose another time");
        drop(crate::index::CancelSearch(cancellation.clone()));
        let stopped = undecoded(&failed, "12:00".into(), &p, &cancellation).unwrap_err().to_string();
        assert!(stopped.contains("cancelled") && !stopped.contains("decoded"), "{stopped}");
        Ok(())
    }
    #[tokio::test]
    async fn archived_fixture_metadata_preview_and_seeing_off() -> Result<()> {
        let d = tempfile::tempdir()?;
        let session = d.path().join("archive/session-test");
        std::fs::create_dir_all(&session)?;
        let journal = heimdall_archive::Journal::open(&session)?;
        let writer = video::Writer::open(&session)?;
        let wall = 1_760_000_000_000_000_000;
        let geometry = video::Geometry {
            display: 7,
            x: -100.,
            y: 0.,
            width: 1600,
            height: 4,
        };
        let format = video::Format {
            width: 1600,
            height: 4,
            hvcc: vec![],
            parameters: vec![],
        };
        let segment = writer.begin(&geometry, &format, 10_000_000_000, wall, 5)?;
        let pixels = image::RgbImage::from_pixel(1600, 4, image::Rgb([10, 20, 30]));
        let mut data = std::io::Cursor::new(vec![]);
        pixels.write_to(&mut data, image::ImageFormat::Png)?;
        writer.append(
            segment,
            &video::Sample {
                host_ns: 10_000_000_000,
                end_ns: 11_000_000_000,
                key: true,
                data: data.into_inner(),
            },
        )?;
        let tools = crate::bridge::Tools::new(d.path(), d.path());
        *tools.archive_session.lock().unwrap() = Some(session);
        let p = tools.agent_enabled.permit()?;
        let result = frames(
            &tools,
            json!({"at":utc(wall+200_000_000),"display_id":"7"}),
            &p,
        )
        .await?;
        let meta: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap())?;
        assert_eq!(meta["display_id"], "7");
        assert_eq!(meta["width"], 1280);
        assert_eq!(meta["capture"], utc(wall));
        assert_eq!(result["content"][1]["_meta"][heimdall_emergency::relay_images::CAPTURE], wall.to_string());
        assert_eq!(result["content"][1]["_meta"][heimdall_emergency::relay_images::END], (wall + 1_000_000_000).to_string());
        assert!(meta["archived"] == true);
        assert_eq!(result["content"][1]["mimeType"], "image/jpeg");
        assert!(result.to_string().len() < IMAGE_BYTES);
        tools.screen_off.store(true, Ordering::Release);
        assert!(frames(&tools, json!({"at":utc(wall)}), &p)
            .await
            .unwrap_err()
            .to_string()
            .contains(SCREEN_FRAMES_UNAVAILABLE));
        drop(journal);
        Ok(())
    }
    /// Bug note 2026-10-26T21-31 part 2: `timeline_search` listed a frame at 21:30:07, the segment began at
    /// 21:30:07.033, and `screen_frames` at 21:30:07 found nothing.
    #[tokio::test]
    async fn a_whole_second_time_finds_the_frame_starting_inside_that_second() -> Result<()> {
        let d = tempfile::tempdir()?;
        let session = d.path().join("archive/session-test");
        std::fs::create_dir_all(&session)?;
        let journal = heimdall_archive::Journal::open(&session)?;
        let writer = video::Writer::open(&session)?;
        let second = 1_760_000_000_000_000_000;
        let geometry = video::Geometry { display: 7, x: 0., y: 0., width: 16, height: 4 };
        let format = video::Format { width: 16, height: 4, hvcc: vec![], parameters: vec![] };
        let segment = writer.begin(&geometry, &format, 10_000_000_000, second + 33_000_000, 5)?;
        let mut data = std::io::Cursor::new(vec![]);
        image::RgbImage::from_pixel(16, 4, image::Rgb([10, 20, 30])).write_to(&mut data, image::ImageFormat::Png)?;
        writer.append(segment, &video::Sample { host_ns: 10_000_000_000, end_ns: 11_000_000_000, key: true, data: data.into_inner() })?;
        let tools = crate::bridge::Tools::new(d.path(), d.path());
        *tools.archive_session.lock().unwrap() = Some(session);
        let p = tools.agent_enabled.permit()?;
        let result = frames(&tools, json!({"at":utc(second),"display_id":"7"}), &p).await?;
        let meta: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap())?;
        assert_eq!(meta["display_id"], "7");
        assert_eq!(meta["coverage_at"], utc(second + 33_000_000), "the second's first frame, not its last");
        // Review 27 Oct: a whole second the segment already covers is exact too, not the last frame of that second.
        let result = frames(&tools, json!({"at":utc(second + 1_000_000_000),"display_id":"7"}), &p).await?;
        let meta: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap())?;
        assert_eq!(meta["coverage_at"], utc(second + 1_000_000_000));
        // A time inside a second is exact: nothing later than it.
        assert!(frames(&tools, json!({"at":utc(second + 20_000_000),"display_id":"7"}), &p).await.is_err());
        drop(journal);
        Ok(())
    }
    /// Offline counted regression: a 4-frame `chunk_id` retrieval over a static sample decodes once
    /// and resizes/encodes once (baseline: 4 decodes + 4 encodes) while preserving all 4 distinct
    /// `coverage_at` timestamps; a 4-sample chunk decodes each sample once in ascending order.
    #[test]
    fn chunk_retrieval_reuses_decoder_and_encoded_static_frame() -> Result<()> {
        let d = tempfile::tempdir()?;
        let session = d.path().join("archive/session-chunk-eff");
        std::fs::create_dir_all(&session)?;
        let journal = heimdall_archive::Journal::open(&session)?;
        let writer = video::Writer::open(&session)?;
        let root = crate::archive::store_root(&session);
        let wall = 1_760_000_000_000_000_000u64;
        let geom = video::Geometry { display: 7, x: 0., y: 0., width: 32, height: 18 };
        let fmt = video::Format { width: 32, height: 18, hvcc: vec![], parameters: vec![] };
        let png_bytes = |rgb: [u8; 3]| -> Result<Vec<u8>> {
            let mut cur = std::io::Cursor::new(vec![]);
            image::RgbImage::from_pixel(32, 18, image::Rgb(rgb))
                .write_to(&mut cur, image::ImageFormat::Png)?;
            Ok(cur.into_inner())
        };
        let ctx = heimdall_archive::timeline::recording::Context {
            app: Some("browser".into()),
            window_title: "static".into(),
            window_id: Some(1),
        };
        // Segment 1: single static sample covering 10 seconds.
        let s1 = writer.begin(&geom, &fmt, 0, wall, 5)?;
        writer.append_screen(
            s1,
            &video::Sample { host_ns: 0, end_ns: 10_000_000_000, key: true, data: png_bytes([10, 20, 30])? },
            Some(&heimdall_archive::timeline::recording::Observation {
                context: ctx.clone(),
                change: heimdall_archive::timeline::ScreenChange::VisualChange,
            }),
        )?;
        writer.close(s1)?;
        // Segment 2: 4 distinct samples across 8 seconds (new window title -> second chunk).
        let s2 = writer.begin(&geom, &fmt, 20_000_000_000, wall + 20_000_000_000, 5)?;
        for i in 0..4u64 {
            let host = 20_000_000_000 + i * 2_000_000_000;
            let obs = (i == 0).then(|| heimdall_archive::timeline::recording::Observation {
                context: heimdall_archive::timeline::recording::Context {
                    app: Some("editor".into()),
                    window_title: "moving".into(),
                    window_id: Some(2),
                },
                change: heimdall_archive::timeline::ScreenChange::AppSwitch,
            });
            writer.append_screen(
                s2,
                &video::Sample {
                    host_ns: host,
                    end_ns: host + 2_000_000_000,
                    key: true,
                    data: png_bytes([40 + (i as u8) * 30, 80, 120])?,
                },
                obs.as_ref(),
            )?;
        }
        writer.close(s2)?;
        heimdall_archive::video::visible(&root);
        heimdall_archive::live::Queue::shared(&root)?.call(|_| Ok(()))?;
        let db = store::read_index(&root)?;
        let mut chunks = heimdall_archive::timeline::search(
            &db,
            &heimdall_archive::timeline::Search {
                kinds: vec!["screen".into()],
                limit: 10,
                ..Default::default()
            },
        )?;
        chunks.sort_by_key(|c| c.start_ns);
        assert_eq!(chunks.len(), 2);

        let tools = crate::bridge::Tools::new(d.path(), d.path());
        let p = tools.agent_enabled.permit()?;
        let cancel = Arc::new(crate::index::SearchCancellation::new());

        // Static chunk with count=4: 1 decode, 1 JPEG+base64 encode (baseline: 4 decodes, 4 encodes).
        let (static_val, static_counts) = extract_counted(
            root.clone(),
            session.clone(),
            json!({"chunk_id": chunks[0].id, "count": 4}),
            p.clone(),
            cancel.clone(),
        )?;
        assert_eq!(
            static_counts,
            ExtractCounts { samples_decoded: 1, images_encoded: 1 },
            "static 4-frame chunk decodes and encodes once (baseline: 4/4)"
        );
        let items = static_val["content"].as_array().unwrap();
        assert_eq!(items.len(), 8, "4 metadata + 4 image blocks returned");
        let covs: Vec<String> = items
            .iter()
            .step_by(2)
            .map(|v| serde_json::from_str::<Value>(v["text"].as_str().unwrap()).unwrap()["coverage_at"].as_str().unwrap().to_owned())
            .collect();
        assert!(covs.windows(2).all(|w| w[0] < w[1]), "distinct ascending coverage_at timestamps preserved: {covs:?}");

        // Moving chunk with count=4 across 4 distinct samples: 4 decodes, 4 encodes.
        let (moving_val, moving_counts) = extract_counted(
            root,
            session,
            json!({"chunk_id": chunks[1].id, "count": 4}),
            p,
            cancel,
        )?;
        assert_eq!(
            moving_counts,
            ExtractCounts { samples_decoded: 4, images_encoded: 4 }
        );
        assert_eq!(moving_val["content"].as_array().unwrap().len(), 8);
        drop(journal);
        Ok(())
    }
}

#[cfg(test)]
mod camera_display_tests {
    #[test]
    fn camera_epochs_are_never_screen_frames() {
        assert_eq!(heimdall_archive::video::CAMERA_DISPLAY, 4294967280, "the literal in the frames query");
    }
}
