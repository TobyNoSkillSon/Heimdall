use anyhow::Result;
use heimdall_archive::{
    store,
    timeline::{
        self,
        recording::{Context, Detector, Observation},
        ScreenChange, Search,
    },
    video,
};
use rusqlite::Connection;
use std::path::Path;
const S: u64 = 1_000_000_000;
fn context(app: &str, title: &str) -> Context {
    Context {
        app: Some(app.into()),
        window_title: title.into(),
        window_id: Some(1),
    }
}
fn chunks(db: &Connection) -> Result<Vec<timeline::Chunk>> {
    let mut cs = timeline::search(
        db,
        &Search {
            kinds: vec!["screen".into()],
            limit: 100,
            ..Default::default()
        },
    )?;
    cs.sort_by_key(|c| c.start_ns);
    Ok(cs)
}
fn writer(root: &Path) -> Result<video::Writer> {
    video::Writer::open(&root.join("session-screen-fixture"))
}
fn geometry() -> video::Geometry {
    video::Geometry {
        display: 1,
        x: 0.,
        y: 0.,
        width: 128,
        height: 72,
    }
}
fn png(rgb: &[u8]) -> Result<Vec<u8>> {
    let mut bytes = std::io::Cursor::new(vec![]);
    image::DynamicImage::ImageRgb8(image::RgbImage::from_raw(128, 72, rgb.to_vec()).unwrap())
        .write_to(&mut bytes, image::ImageFormat::Png)?;
    Ok(bytes.into_inner())
}
fn format() -> video::Format {
    video::Format {
        width: 128,
        height: 72,
        hvcc: vec![],
        parameters: vec![],
    }
}
fn rgb(value: u8) -> Vec<u8> {
    vec![value; 128 * 72 * 3]
}
#[test]
fn signal_ignores_caret_and_codec_noise_and_accumulates_slow_scroll() -> Result<()> {
    let mut d = Detector::default();
    let c = context("browser", "page");
    let base = rgb(60);
    assert_eq!(
        d.observe(0, 128, 72, &base, c.clone())?.unwrap().change,
        ScreenChange::VisualChange
    );
    let mut caret = base.clone();
    caret[..24].fill(255);
    assert_eq!(
        d.observe(S, 128, 72, &caret, c.clone())?.unwrap().change,
        ScreenChange::Unchanged
    );
    assert!(d
        .observe(S + S / 5, 128, 72, &rgb(220), c.clone())?
        .is_none());
    for n in 2..6 {
        assert_eq!(
            d.observe(n * S, 128, 72, &rgb(60 + (n * 4) as u8), c.clone())?
                .unwrap()
                .change,
            ScreenChange::Unchanged
        );
    }
    assert_eq!(
        d.observe(6 * S, 128, 72, &rgb(84), c.clone())?
            .unwrap()
            .change,
        ScreenChange::VisualChange
    );
    assert_eq!(
        d.idle(7 * S, context("browser", "new page"))
            .unwrap()
            .change,
        ScreenChange::PageLoad
    );
    assert_eq!(
        d.idle(8 * S, context("editor", "file")).unwrap().change,
        ScreenChange::AppSwitch
    );
    let mut other_window = context("editor", "file");
    other_window.window_id = Some(2);
    assert_eq!(
        d.idle(9 * S, other_window).unwrap().change,
        ScreenChange::PageLoad
    );
    // A real screenshot fixture: kept out of the public source export, where this part is skipped.
    let Ok(png) = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../decide/tests/fixtures/screen.png")) else {
        eprintln!("screen.png fixture missing; scroll checks skipped");
        return Ok(());
    };
    let screen = image::load_from_memory(&png)?.to_rgb8();
    let mut scrolled = screen.clone();
    for y in 0..256 {
        for x in 0..256 {
            scrolled.put_pixel(x, y, *screen.get_pixel(x, (y + 96) % 256));
        }
    }
    let mut d = Detector::default();
    d.observe(0, 256, 256, screen.as_raw(), c.clone())?;
    assert_eq!(
        d.observe(S, 256, 256, scrolled.as_raw(), c)?
            .unwrap()
            .change,
        ScreenChange::VisualChange
    );
    Ok(())
}
#[test]
fn recorded_png_coverage_caps_idle_references_and_backfill_resume() -> Result<()> {
    let t = tempfile::tempdir()?;
    let w = writer(t.path())?;
    let id = w.begin(&geometry(), &format(), 0, 10 * S, 5)?;
    let a = video::Sample {
        host_ns: 0,
        end_ns: S / 5,
        key: true,
        data: png(&rgb(40))?,
    };
    w.append_screen(
        id,
        &a,
        Some(&Observation {
            context: context("browser", "page"),
            change: ScreenChange::VisualChange,
        }),
    )?;
    // An idle interval crossing the cap must use the covered sample, not new pixels.
    w.extend_screen(
        id,
        46 * S,
        Some(&Observation {
            context: context("browser", "page"),
            change: ScreenChange::Unchanged,
        }),
    )?;
    let b = video::Sample {
        host_ns: 46 * S,
        end_ns: 47 * S,
        key: true,
        data: png(&rgb(220))?,
    };
    w.append_screen(
        id,
        &b,
        Some(&Observation {
            context: context("editor", "file"),
            change: ScreenChange::AppSwitch,
        }),
    )?;
    w.close(id)?;
    w.gap(1, 47 * S, "off")?;
    let next = w.begin(&geometry(), &format(), 50 * S, 60 * S, 5)?;
    w.append_screen(
        next,
        &video::Sample {
            host_ns: 50 * S,
            end_ns: 51 * S,
            ..b.clone()
        },
        Some(&Observation {
            context: context("editor", "file"),
            change: ScreenChange::Unchanged,
        }),
    )?;
    w.close(next)?;
    let db = store::open(t.path())?;
    let before = chunks(&db)?;
    assert_eq!(before.len(), 4);
    assert_eq!((before[0].start_ns, before[0].end_ns), (0, 45 * S));
    assert_eq!((before[1].start_ns, before[1].end_ns), (45 * S, 46 * S));
    assert_eq!(before[1].details["representative"]["host_ns"], 0);
    assert!(before
        .iter()
        .all(|c| c.end_ns - c.start_ns <= 45 * S && c.links.iter().all(|l| l.relation != "image")));
    assert!(before[2]
        .tags
        .iter()
        .any(|t| t.key == "window_title" && t.value == "file"));
    let sid: i64 = db.query_row(
        "SELECT session FROM video_segments WHERE id=?1",
        [id],
        |r| r.get(0),
    )?;
    // Replay preserved recording metadata with a gate stopping between epochs.
    db.execute("DELETE FROM timeline_video_backfill", [])?;
    for table in ["timeline_chunks", "chunk_tags", "chunk_links"] {
        db.execute(&format!("DELETE FROM {table}"), [])?;
    }
    assert_eq!(timeline::recording::backfill(t.path(), &mut || false)?, 0);
    assert_eq!(timeline::recording::backfill(t.path(), &mut || true)?, 1);
    assert_eq!(timeline::recording::backfill(t.path(), &mut || true)?, 1);
    assert_eq!(timeline::recording::backfill(t.path(), &mut || true)?, 0);
    let after = chunks(&db)?;
    assert_eq!(
        before
            .iter()
            .map(|c| (&c.id, c.start_ns, c.end_ns, &c.tags, &c.links))
            .collect::<Vec<_>>(),
        after
            .iter()
            .map(|c| (&c.id, c.start_ns, c.end_ns, &c.tags, &c.links))
            .collect::<Vec<_>>()
    );
    assert!(video::at(&t.path().join("session-screen-fixture"), 1, 48 * S)?.is_none());
    assert_eq!(sid, after[0].session);
    Ok(())
}
#[cfg(target_os = "macos")]
#[test]
fn recorded_hevc_legacy_backfill_detects_content_and_preserves_rotation() -> Result<()> {
    let t = tempfile::tempdir()?;
    let w = writer(t.path())?;
    // Real hardware-encoded recording samples; backfill must decode their committed blobs.
    let mut encoder = video::native::Encoder::new(128, 72, 5, 0.8)?;
    let mut id = 0;
    for i in 0..300 {
        let ns = i * S / 5;
        let pixels = rgb(if i < 15 { 40 } else { 210 });
        let (f, s) = encoder.encode(&pixels, ns, ns + S / 5)?;
        if id == 0 {
            id = w.begin(&geometry(), &f, ns, 10 * S, 5)?;
        }
        w.append(id, &s)?;
    }
    w.extend(id, 60 * S)?;
    w.close(id)?;
    let mut encoder = video::native::Encoder::new(128, 72, 5, 0.8)?;
    let (f, s) = encoder.encode(&rgb(210), 60 * S, 61 * S)?;
    let next = w.begin(&geometry(), &f, 60 * S, 70 * S, 5)?;
    w.append(next, &s)?;
    w.extend(next, 90 * S)?;
    w.close(next)?;
    let mut admission = 0;
    assert_eq!(
        timeline::recording::backfill(t.path(), &mut || {
            admission += 1;
            admission < 5
        })?,
        0
    );
    let db = store::open(t.path())?;
    assert_eq!(
        db.query_row("SELECT count(*) FROM timeline_video_backfill", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    loop {
        let mut remaining = 256usize;
        let n = timeline::recording::backfill(t.path(), &mut || {
            if remaining == 0 {
                return false;
            }
            remaining -= 1;
            true
        })?;
        if n == 0 {
            break;
        }
    }
    assert_eq!(
        db.query_row("SELECT count(*) FROM timeline_video_backfill", [], |r| r
            .get::<_, i64>(0))?,
        2
    );
    let cs = chunks(&db)?;
    assert_eq!(
        cs.iter()
            .map(|c| (c.start_ns, c.end_ns))
            .collect::<Vec<_>>(),
        vec![(0, 3 * S), (3 * S, 48 * S), (48 * S, 90 * S)]
    );
    assert!(cs.iter().all(|c| !c
        .tags
        .iter()
        .any(|t| t.key == "app" || t.key == "window_title")));
    for c in cs {
        let stamp = c.details["representative"]["host_ns"].as_u64().unwrap();
        let (s, frames) = video::at(&t.path().join("session-screen-fixture"), 1, stamp)?.unwrap();
        let mut d = video::native::Decoder::new(&s.format)?;
        for frame in frames {
            assert_eq!(d.decode(&frame)?.len(), 128 * 72 * 3);
        }
    }
    Ok(())
}
#[test]
fn schema_upgrade_retains_existing_tags_and_failed_recording_rolls_back_projection() -> Result<()> {
    let t = tempfile::tempdir()?;
    let w = writer(t.path())?;
    let db = store::open(t.path())?;
    db.execute_batch("DROP TABLE chunk_tags; CREATE TABLE chunk_tags(chunk_id TEXT,key TEXT CHECK(key IN ('app')),value TEXT,PRIMARY KEY(chunk_id,key,value)) WITHOUT ROWID; INSERT INTO chunk_tags VALUES('old','app','browser');")?;
    // A distinct connection initialization path emulates an old on-disk schema.
    // schema runs inside store startup; test the exact migration via a subprocess-free copied root.
    drop(db);
    let upgraded = tempfile::tempdir()?;
    let source = store::open(t.path())?;
    let mut dest = rusqlite::Connection::open(upgraded.path().join("heimdall.sqlite"))?;
    rusqlite::backup::Backup::new(&source, &mut dest)?.run_to_completion(
        100,
        std::time::Duration::from_millis(1),
        None,
    )?;
    drop(dest);
    let db = store::open(upgraded.path())?;
    assert_eq!(
        db.query_row(
            "SELECT value FROM chunk_tags WHERE chunk_id='old'",
            [],
            |r| r.get::<_, String>(0)
        )?,
        "browser"
    );
    db.execute(
        "INSERT INTO chunk_tags VALUES('new','window_title','page')",
        [],
    )?;
    let id = w.begin(&geometry(), &format(), 0, 10 * S, 5)?;
    let db = store::open(t.path())?;
    db.execute_batch("CREATE TRIGGER refuse_event BEFORE INSERT ON video_screen_events BEGIN SELECT RAISE(ABORT,'fixture failure'); END;")?;
    assert!(w
        .append_screen(
            id,
            &video::Sample {
                host_ns: 0,
                end_ns: S,
                key: true,
                data: png(&rgb(40))?
            },
            Some(&Observation {
                context: Context::default(),
                change: ScreenChange::VisualChange
            })
        )
        .is_ok(), "batched: the sample's error comes at its epoch's hand-over");
    assert!(w.close(id).is_err(), "the failed sample's error reaches its epoch's writer");
    assert_eq!(
        db.query_row("SELECT count(*) FROM video_samples", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "agent-only one-minute accelerated HEVC recording/backfill CPU probe"]
fn recorded_hevc_backfill_cpu() -> Result<()> {
    fn cpu() -> f64 {
        unsafe {
            let mut r = std::mem::zeroed::<libc::rusage>();
            assert_eq!(libc::getrusage(libc::RUSAGE_SELF, &mut r), 0);
            r.ru_utime.tv_sec as f64
                + r.ru_utime.tv_usec as f64 / 1e6
                + r.ru_stime.tv_sec as f64
                + r.ru_stime.tv_usec as f64 / 1e6
        }
    }
    let t = tempfile::tempdir()?;
    let w = writer(t.path())?;
    let mut encoder = video::native::Encoder::new(1728, 1116, 5, 0.8)?;
    let mut id = 0;
    for i in 0..300u64 {
        let ns = i * S / 5;
        let pixels = vec![if i / 50 % 2 == 0 { 40 } else { 210 }; 1728 * 1116 * 3];
        let (f, s) = encoder.encode(&pixels, ns, ns + S / 5)?;
        if i == 0 {
            id = w.begin(
                &video::Geometry {
                    width: 1728,
                    height: 1116,
                    ..geometry()
                },
                &f,
                0,
                10 * S,
                5,
            )?;
        }
        w.append(id, &s)?;
    }
    w.close(id)?;
    let start = cpu();
    assert_eq!(timeline::recording::backfill(t.path(), &mut || true)?, 1);
    let elapsed = cpu() - start;
    let db = store::open(t.path())?;
    let mut rows = 0i64;
    for table in [
        "timeline_chunks",
        "chunk_tags",
        "chunk_links",
        "video_screen_events",
        "timeline_video_backfill",
        "timeline_screen_detector",
    ] {
        rows += db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| {
            r.get::<_, i64>(0)
        })?;
    }
    println!("SCREEN_BACKFILL 1728x1116_5fps_60s cpu_s_per_recorded_hour={:.6} derived_rows_per_hour={} states={}",elapsed*60.,rows*60,chunks(&db)?.len());
    Ok(())
}

#[test]
fn cadence_jitter_preserves_state_but_a_recorded_gap_splits_it() -> Result<()> {
    let t = tempfile::tempdir()?;
    let w = writer(t.path())?;
    let id = w.begin(&geometry(), &format(), 0, 10 * S, 5)?;
    for ns in [0, 205_000_000, 409_000_000, 613_000_000] {
        w.append_screen(
            id,
            &video::Sample {
                host_ns: ns,
                end_ns: ns + S / 5,
                key: true,
                data: png(&rgb(40))?,
            },
            Some(&Observation {
                context: context("browser", "page"),
                change: if ns == 0 {
                    ScreenChange::VisualChange
                } else {
                    ScreenChange::Unchanged
                },
            }),
        )?;
    }
    w.close(id)?;
    let db = store::open(t.path())?;
    assert_eq!(chunks(&db)?.len(), 1);
    w.gap(1, 813_000_000, "off")?;
    let next = w.begin(&geometry(), &format(), 820_000_000, 10 * S + 820_000_000, 5)?;
    w.append_screen(
        next,
        &video::Sample {
            host_ns: 820_000_000,
            end_ns: 1_020_000_000,
            key: true,
            data: png(&rgb(40))?,
        },
        Some(&Observation {
            context: context("browser", "page"),
            change: ScreenChange::Unchanged,
        }),
    )?;
    w.close(next)?;
    assert_eq!(chunks(&db)?.len(), 2);
    Ok(())
}

#[cfg(target_os="macos")]
#[test]
fn recorded_representatives_prepare_screen_and_moment_hot_and_cold() -> Result<()> {
    use heimdall_archive::embedding::{prepare_chunk,Part};
    let t=tempfile::tempdir()?;let w=writer(t.path())?;
    let mut encoder=video::native::Encoder::new(128,72,5,0.8)?;
    let mut id=0;
    for ns in [0,S/5,2*S/5,3*S/5,4*S/5,S,3*S,3*S+S/5] {
        let (f,s)=encoder.encode(&rgb(80),ns,ns+S/5)?;
        if id==0 {id=w.begin(&geometry(),&f,ns,1,5)?;}
        let o=matches!(ns,0|400_000_000).then(||Observation{context:context("browser","page"),change:ScreenChange::VisualChange});
        w.append_screen(id,&s,o.as_ref())?;
    }
    w.close(id)?;
    let db=store::open(t.path())?;
    let cs=chunks(&db)?;
    assert!(cs.iter().any(|c|c.details["representative"]["host_ns"]==2*S/5));
    for cold in [false,true] {
        if cold {
            // Activity resumes after admission: cancel during re-encoding, retain hot refs.
            let mut checks=0;
            assert_eq!(video::tier_while(t.path(),heimdall_archive::DAY_NS+10*S,video::PASS_EPOCHS,&mut ||{checks+=1;checks<4})?.tiered,0);
            assert_eq!(video::segments(t.path(),cs[0].session)?[0].tier,"hot");
            assert_eq!(video::tier_while(t.path(),heimdall_archive::DAY_NS+10*S,video::PASS_EPOCHS,&mut ||true)?.tiered,1);
            assert_eq!(video::segments(t.path(),cs[0].session)?[0].tier,"archive");
        }
        for c in &cs {
            let mut moment=c.clone();moment.kind="moment".into();
            moment.links=vec![timeline::Link{relation:"member".into(),target:c.id.clone()}];
            for input in [c,&moment] {
                let out=tempfile::tempdir()?;
                let prepared=prepare_chunk(t.path(),input,out.path())?;
                // The frame goes to the worker at the model's input size (`Media.targetSize` of 128×72 is 1056×576),
                // as RGB; the file fallback holds those bytes.
                let paths:Vec<_>=prepared.iter().flat_map(|i|&i.parts).filter_map(|p|if let Part::PixelsFile{path,width,height}=p {Some((path,*width,*height))}else{None}).collect();
                assert_eq!(paths.len(),1);
                assert_eq!((paths[0].1,paths[0].2),(1056,576));
                let rgb=std::fs::read(paths[0].0)?;
                assert_eq!(rgb.len(),1056*576*3);
                assert!(rgb.iter().all(|v|v.abs_diff(80)<20));
                // In memory (what the embedder sends), the same bytes.
                let memory=heimdall_archive::embedding::prepare_chunk_memory(t.path(),input)?;
                let pixels=memory.iter().flat_map(|i|&i.parts).find_map(|p|if let Part::Pixels{rgb,..}=p {Some(rgb.clone())}else{None}).unwrap();
                assert_eq!(*pixels,rgb);
            }
        }
        // Tiering preserves the explicit uncovered interval inside this epoch.
        assert!(video::at(&t.path().join("session-screen-fixture"),1,2*S)?.is_none());
    }
    Ok(())
}
/// Campaign-3 (screen `idle_coverage_is_durable_without_duplicate_blobs_and_segments_rotate`): coalesced idle
/// callbacks project the 59 s observation with the 59.8 s callback's jitter tail (60.1 s); the rotation then clips that
/// epoch at the next epoch's first frame (60 s). The state ends there and continues into the next epoch when nothing
/// changed, never overlapping it; a change or a recorded gap at the rotation still splits it there.
#[test]
fn a_jitter_tail_published_before_rotation_never_overlaps_or_splits_the_next_epoch() -> Result<()> {
    const MS: u64 = 1_000_000;
    let page = || context("browser", "page");
    let cases: [(&str, Context, ScreenChange, bool, Vec<(u64, u64)>); 3] = [
        ("unchanged", page(), ScreenChange::Unchanged, false, vec![(0, 45 * S), (45 * S, 80 * S + 100 * MS)]),
        ("app switch", context("editor", "file"), ScreenChange::AppSwitch, false, vec![(0, 45 * S), (45 * S, 60 * S), (60 * S, 80 * S + 100 * MS)]),
        ("recorded gap", page(), ScreenChange::Unchanged, true, vec![(0, 45 * S), (45 * S, 60 * S), (60 * S, 80 * S + 100 * MS)]),
    ];
    for (label, next_context, next_change, gap, expected) in cases {
        let t = tempfile::tempdir()?;
        let w = writer(t.path())?;
        let id = w.begin(&geometry(), &format(), 0, 10 * S, 5)?;
        let frame = |host_ns: u64| -> Result<video::Sample> {
            Ok(video::Sample { host_ns, end_ns: host_ns + S / 5, key: true, data: png(&rgb(40))? })
        };
        w.append_screen(id, &frame(0)?, Some(&Observation { context: page(), change: ScreenChange::VisualChange }))?;
        w.extend_screen_at(id, 60 * S + 100 * MS, Some(&Observation { context: page(), change: ScreenChange::Unchanged }), Some(59 * S))?;
        video::visible(t.path());
        let db = store::open(t.path())?;
        // The precondition the failure needs: the tail past the rotation is already published.
        assert_eq!(chunks(&db)?.iter().map(|c| (c.start_ns, c.end_ns)).collect::<Vec<_>>(), vec![(0, 45 * S), (45 * S, 60 * S + 100 * MS)], "{label}: setup");
        w.close_at(id, 60 * S)?;
        if gap {
            w.gap(1, 60 * S, "screen locked")?;
        }
        let next = w.begin(&geometry(), &format(), 60 * S, 70 * S, 5)?;
        w.append_screen(next, &frame(60 * S)?, Some(&Observation { context: next_context, change: next_change }))?;
        w.extend_screen_at(next, 80 * S + 100 * MS, None, Some(79 * S + 800 * MS))?;
        w.close(next)?;
        let cs = chunks(&db)?;
        assert_eq!(cs.iter().map(|c| (c.start_ns, c.end_ns)).collect::<Vec<_>>(), expected, "{label}");
        assert!(cs.windows(2).all(|p| p[0].end_ns <= p[1].start_ns), "{label}: states overlap");
        assert!(cs.iter().all(|c| c.links.iter().any(|l| l.relation == "video_frame")), "{label}: links");
        assert!(cs[..cs.len() - 1].iter().all(|c| c.details["closed"] == true), "{label}: earlier states closed");
    }
    Ok(())
}
/// A recorded gap (pause, lock) ends display 1's state at the gap even when a projection already published an idle
/// jitter tail past it (60.1 s) and no frame follows at the boundary: with no resume, or a resume two seconds later.
/// Its moment windows follow the shorter state; display 2, recording on, keeps its own tail.
#[test]
fn a_recorded_gap_caps_a_published_tail_with_no_or_a_late_resume() -> Result<()> {
    const MS: u64 = 1_000_000;
    let page = || context("browser", "page");
    let on = |display: u32| video::Geometry { display, ..geometry() };
    let frame = |host_ns: u64| -> Result<video::Sample> {
        Ok(video::Sample { host_ns, end_ns: host_ns + S / 5, key: true, data: png(&rgb(40))? })
    };
    let spans = |cs: &[timeline::Chunk], source: &str| -> Vec<(u64, u64)> {
        cs.iter().filter(|c| c.source == source).map(|c| (c.start_ns, c.end_ns)).collect()
    };
    let windows = |db: &Connection, id: &str| -> Result<Vec<String>> {
        let mut w: Vec<String> = db
            .prepare("SELECT chunk_id FROM chunk_links WHERE relation='member' AND target=?1")?
            .query_map([id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        w.sort();
        Ok(w)
    };
    for resume in [None, Some(62 * S)] {
        let label = if resume.is_some() { "resumed at 62 s" } else { "no resume" };
        let t = tempfile::tempdir()?;
        let w = writer(t.path())?;
        // Host 0 is wall 30 s, so host 60 s is wall 90 s, a moment-window boundary (`timeline::MOMENT_NS`, 45 s): the
        // tail to 60.1 s reaches the third window, the state cut at the gap does not.
        let mut ids = vec![];
        for display in [1, 2] {
            let id = w.begin(&on(display), &format(), 0, 30 * S, 5)?;
            w.append_screen(id, &frame(0)?, Some(&Observation { context: page(), change: ScreenChange::VisualChange }))?;
            w.extend_screen_at(id, 60 * S + 100 * MS, Some(&Observation { context: page(), change: ScreenChange::Unchanged }), Some(59 * S))?;
            ids.push(id);
        }
        video::visible(t.path());
        let db = store::open(t.path())?;
        let cs = chunks(&db)?;
        let session = cs[0].session;
        let third = format!("{session}:moment:window:2");
        for source in ["display:1", "display:2"] {
            assert_eq!(spans(&cs, source), vec![(0, 45 * S), (45 * S, 60 * S + 100 * MS)], "{label}: {source} setup");
        }
        let held = cs.iter().find(|c| c.source == "display:1" && c.start_ns == 45 * S).unwrap().id.clone();
        assert!(windows(&db, &held)?.contains(&third), "{label}: setup reaches the third window");
        // The pause: the gap, then its epoch closes (`ScreenBuffer::finish`).
        w.gap(1, 60 * S, "screen locked")?;
        w.close(ids[0])?;
        if let Some(at) = resume {
            let next = w.begin(&on(1), &format(), at, 30 * S + at, 5)?;
            w.append_screen(next, &frame(at)?, Some(&Observation { context: page(), change: ScreenChange::Unchanged }))?;
            w.extend_screen_at(next, 70 * S + 100 * MS, None, Some(69 * S + 800 * MS))?;
            w.close(next)?;
        }
        video::visible(t.path());
        let cs = chunks(&db)?;
        let mut expected = vec![(0, 45 * S), (45 * S, 60 * S)];
        if resume.is_some() {
            expected.push((62 * S, 70 * S + 100 * MS));
        }
        assert_eq!(spans(&cs, "display:1"), expected, "{label}: display 1 ends at the gap");
        assert!(cs.iter().filter(|c| c.source == "display:1").all(|c| c.end_ns <= 60 * S || c.start_ns >= 62 * S), "{label}: nothing covers the gap");
        let capped = cs.iter().find(|c| c.id == held).unwrap();
        assert_eq!((capped.end_wall_ns, capped.details["closed"].as_bool()), (90 * S, Some(true)), "{label}: capped state");
        assert!(capped.links.iter().any(|l| l.relation == "video_frame"), "{label}: links kept");
        assert_eq!(windows(&db, &held)?, vec![format!("{session}:moment:window:1")], "{label}: moment windows follow the cap");
        assert_eq!(spans(&cs, "display:2"), vec![(0, 45 * S), (45 * S, 60 * S + 100 * MS)], "{label}: display 2 untouched");
        let ends: Vec<(u32, i64)> = db
            .prepare("SELECT display,end_ns FROM video_segments WHERE start_ns=0 ORDER BY display")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        assert_eq!(ends, vec![(1, (60 * S) as i64), (2, (60 * S + 100 * MS) as i64)], "{label}: segment coverage");
    }
    Ok(())
}
