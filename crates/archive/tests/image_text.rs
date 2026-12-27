//! Bug note 2026-11-26T02-52-21: incoming images are findable by what they say (OCR) and show (caption). No model
//! runs here: OCR and the captioner are fakes; Apple Vision has one opt-in probe (`#[ignore]`).
use anyhow::Result;
use heimdall_archive::image_text::{self, Captioner, Match, Ocr};
use heimdall_archive::{Journal, forget, store};
use std::cell::Cell;
use std::path::Path;
use std::sync::Mutex;

mod support { pub mod fixtures; }

fn png(value: u8) -> Vec<u8> { support::fixtures::solid_png(4, value).unwrap() }
/// Reads the text it was told each image holds (by the image's first pixel value).
struct FakeOcr(Mutex<Vec<u8>>);
impl Ocr for FakeOcr {
    fn engine(&self) -> String {
        "fake-ocr".into()
    }
    fn read(&self, bytes: &[u8], _mime: &str) -> Result<String> {
        let v = image::load_from_memory(bytes)?.to_rgb8().get_pixel(0, 0)[0];
        self.0.lock().unwrap().push(v);
        match v {
            1 => Ok("MSI MAG 271QPX\nQD-OLED".into()),
            2 => Ok(String::new()),
            _ => anyhow::bail!("unreadable"),
        }
    }
}
struct FakeCaptioner {
    calls: Cell<usize>,
    fail: bool,
}
impl Captioner for FakeCaptioner {
    fn model(&self) -> String {
        "fake-vlm".into()
    }
    fn caption(&self, bytes: &[u8], _mime: &str) -> Result<String> {
        self.calls.set(self.calls.get() + 1);
        anyhow::ensure!(!self.fail, "model not loaded");
        let v = image::load_from_memory(bytes)?.to_rgb8().get_pixel(0, 0)[0];
        Ok(match v {
            1 => "Two monitors on a desk, an MSI and an iiyama, ready to sell.".into(),
            2 => "Kot śpiący na łóżku.".into(),
            _ => "A blank grey square.".into(),
        })
    }
}
fn ids(hits: &[image_text::Hit]) -> Vec<String> {
    hits.iter().map(|h| h.id.clone()).collect()
}
fn open(root: &Path) -> Journal {
    Journal::open(&store::session_path(root, "session-images")).unwrap()
}

#[test]
fn incoming_images_get_ocr_and_captions_and_are_found_by_their_words() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path().join("archive");
    let journal = open(&root);
    let monitors = journal.incoming_image(&png(1), "image/png", "t3")?;
    let cat = journal.incoming_image(&png(2), "image/png", "t3")?;
    let broken = journal.incoming_image(&png(3), "image/png", "t3")?;
    let screen = journal.image(&png(4), "image/png")?;
    assert_eq!(journal.incoming_image(&png(1), "image/png", "phone")?, monitors, "same bytes, same image");
    let db = store::open(&root)?;
    assert_eq!(image_text::ocr_todo(&db, 10)?.len(), 3, "a screen image is not incoming: no OCR, no caption");
    assert!(image_text::get(&db, &screen)?.is_none());
    assert_eq!(image_text::get(&db, &monitors)?.unwrap().origin, "t3", "the first arrival names it");

    let ocr = FakeOcr(Mutex::new(vec![]));
    let b = image_text::run_ocr(&root, &ocr, 10)?;
    assert_eq!((b.done, b.failed, b.left), (2, 1, 0));
    assert_eq!(image_text::run_ocr(&root, &ocr, 10)?.done, 0, "a failed OCR is kept, not retried in a loop");
    assert_eq!(ocr.0.lock().unwrap().len(), 3);
    assert_eq!(image_text::get(&db, &monitors)?.unwrap().ocr.as_deref(), Some("MSI MAG 271QPX\nQD-OLED"));
    // OCR words find it before any caption exists.
    assert_eq!(ids(&image_text::search(&db, Match::Phrase("msi mag"), None, None, 10)?), [monitors.clone()]);

    // The caption batch stops when asked, before the next image.
    let fake = FakeCaptioner { calls: Cell::new(0), fail: false };
    let mut budget = 1;
    let b = image_text::run_captions(&root, &fake, 10, &mut || { budget -= 1; budget >= 0 })?;
    assert_eq!((b.done, b.left, fake.calls.get()), (1, 2, 1));
    let b = image_text::run_captions(&root, &fake, 10, &mut || true)?;
    assert_eq!((b.done, b.left), (2, 0));
    let hit = image_text::get(&db, &monitors)?.unwrap();
    assert!(hit.caption.unwrap().contains("iiyama"));

    // Phrase: as the timeline's literal query. Words: a meaning search's words, more matches first.
    assert_eq!(ids(&image_text::search(&db, Match::Phrase("two monitors"), None, None, 10)?), [monitors.clone()]);
    assert_eq!(ids(&image_text::search(&db, Match::Phrase("IIYAMA"), None, None, 10)?), [monitors.clone()]);
    let words: Vec<String> = ["photo", "monitors", "sell", "desk", "square"].map(String::from).to_vec();
    let found = image_text::search(&db, Match::Words(&words), None, None, 10)?;
    assert_eq!(ids(&found), [monitors.clone(), broken.clone()]);
    assert_eq!(found[0].matched, 3);
    // Polish letters fold both ways.
    assert_eq!(ids(&image_text::search(&db, Match::Phrase("lozku"), None, None, 10)?), [cat.clone()]);
    assert_eq!(ids(&image_text::search(&db, Match::Phrase("ŁÓŻKU"), None, None, 10)?), [cat.clone()]);
    assert!(image_text::search(&db, Match::Phrase("toaster"), None, None, 10)?.is_empty());
    assert!(image_text::search(&db, Match::Phrase("   "), None, None, 10)?.is_empty());
    // The arrival window.
    let arrived = image_text::get(&db, &monitors)?.unwrap().arrived_wall_ns;
    assert!(image_text::search(&db, Match::Phrase("iiyama"), Some(arrived + 1_000_000_000_000), None, 10)?.is_empty());
    assert_eq!(image_text::search(&db, Match::Phrase("iiyama"), Some(arrived), Some(arrived), 10)?.len(), 1);

    // A forgotten image takes its text with it.
    forget::forget_images(&root, std::slice::from_ref(&monitors), 0, u64::MAX, Some(1), false)?;
    assert!(image_text::search(&db, Match::Phrase("iiyama"), None, None, 10)?.is_empty());
    let rows: i64 = db.query_row("SELECT count(*) FROM image_text WHERE id=?1", [&monitors], |r| r.get(0))?;
    assert_eq!(rows, 0);
    Ok(())
}

#[test]
fn a_failing_captioner_is_tried_three_times_then_left() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path().join("archive");
    let journal = open(&root);
    let id = journal.incoming_image(&png(1), "image/png", "t3")?;
    let fake = FakeCaptioner { calls: Cell::new(0), fail: true };
    for _ in 0..5 {
        image_text::run_captions(&root, &fake, 10, &mut || true)?;
    }
    assert_eq!(fake.calls.get(), image_text::CAPTION_TRIES as usize);
    let db = store::open(&root)?;
    let (tries, error): (i64, String) = db.query_row("SELECT caption_tries,caption_error FROM image_text WHERE id=?1", [&id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    assert_eq!(tries, 3);
    assert!(error.contains("model not loaded"));
    Ok(())
}

/// The migration: an archive made before this change (no `image_text`) opens with the table added and its images kept.
#[test]
fn an_older_archive_gains_the_table_and_keeps_its_images() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path().join("archive");
    std::fs::create_dir_all(&root)?;
    {
        let old = rusqlite::Connection::open(root.join(store::INDEX))?;
        old.execute_batch("CREATE TABLE images(id TEXT PRIMARY KEY, mime TEXT NOT NULL, pack TEXT NOT NULL, stored_sha256 TEXT NOT NULL, wall_ns INTEGER NOT NULL, cold_checked INTEGER NOT NULL DEFAULT 0); INSERT INTO images VALUES('old','image/png','hot','old',1,0);")?;
    }
    let db = store::open(&root)?;
    let kept: i64 = db.query_row("SELECT count(*) FROM images WHERE id='old'", [], |r| r.get(0))?;
    assert_eq!(kept, 1);
    assert!(image_text::ocr_todo(&db, 10)?.is_empty());
    let cols: Vec<String> = db.prepare("SELECT name FROM pragma_table_info('image_text')")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    for c in ["ocr", "caption", "caption_model", "arrived_wall_ns"] {
        assert!(cols.iter().any(|x| x == c), "{c} in {cols:?}");
    }
    Ok(())
}

/// A captioner command: its standard output is the caption; a failing or silent one is a failed try.
#[cfg(unix)]
#[test]
fn the_command_captioner_reads_stdout_and_reports_failures() -> Result<()> {
    use std::time::Duration;
    let ok = image_text::CommandCaptioner { program: "/bin/sh".into(), args: vec!["-c".into(), "test -s \"$0\" && echo '  two monitors  '".into()], model: "sh".into(), timeout: Duration::from_secs(10) };
    assert_eq!(ok.caption(&png(1), "image/png")?, "two monitors");
    let silent = image_text::CommandCaptioner { program: "/bin/sh".into(), args: vec!["-c".into(), "true".into()], model: "sh".into(), timeout: Duration::from_secs(10) };
    assert!(silent.caption(&png(1), "image/png").unwrap_err().to_string().contains("said nothing"));
    let failing = image_text::CommandCaptioner { program: "/bin/sh".into(), args: vec!["-c".into(), "echo boom >&2; exit 3".into()], model: "sh".into(), timeout: Duration::from_secs(10) };
    assert!(failing.caption(&png(1), "image/png").unwrap_err().to_string().contains("boom"));
    let slow = image_text::CommandCaptioner { program: "/bin/sh".into(), args: vec!["-c".into(), "sleep 5".into()], model: "sh".into(), timeout: Duration::from_millis(200) };
    assert!(slow.caption(&png(1), "image/png").unwrap_err().to_string().contains("timed out"));
    Ok(())
}

/// Opt-in, runs Apple Vision: `HEIMDALL_OCR_PROBE=<image with text> cargo test -p heimdall-archive --test image_text
/// -- --ignored --nocapture`.
#[cfg(target_os = "macos")]
#[test]
#[ignore]
fn vision_reads_the_text_of_a_real_image() -> Result<()> {
    let path = std::env::var("HEIMDALL_OCR_PROBE").expect("HEIMDALL_OCR_PROBE=<image path>");
    let bytes = std::fs::read(&path)?;
    let mut text = String::new();
    for round in ["cold", "warm"] {
        let started = std::time::Instant::now();
        text = image_text::VisionOcr.read(&bytes, "image/png")?;
        println!("{round}: {:.0} ms, {} chars", started.elapsed().as_secs_f64() * 1e3, text.len());
    }
    println!("{text}");
    assert!(!text.trim().is_empty());
    Ok(())
}

/// Night 1127 review: search matches whole words, so "SI" or "271" do not find "MSI MAG 271QPX".
#[test]
fn image_search_matches_whole_words_only() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path().join("archive");
    let journal = open(&root);
    let monitors = journal.incoming_image(&png(1), "image/png", "t3")?;
    image_text::run_ocr(&root, &FakeOcr(Mutex::new(vec![])), 10)?;
    let db = store::open(&root)?;
    for fragment in ["SI", "271", "OLE"] {
        assert!(image_text::search(&db, Match::Phrase(fragment), None, None, 10)?.is_empty(), "{fragment} matched inside a word");
        assert!(image_text::search(&db, Match::Words(&[fragment.into()]), None, None, 10)?.is_empty(), "{fragment} matched inside a word");
    }
    assert_eq!(ids(&image_text::search(&db, Match::Phrase("mag 271qpx qd"), None, None, 10)?), [monitors.clone()], "a phrase across a line break");
    assert_eq!(ids(&image_text::search(&db, Match::Words(&["oled".into()]), None, None, 10)?), [monitors]);
    Ok(())
}

#[test]
fn shared_solid_png_fixture_matches_legacy_bytes_parity() {
    let cases = [(4u32, 1u8), (4u32, 2u8), (8u32, 42u8)];
    let mut checked = 0usize;
    for (side, val) in cases {
        let mut legacy = std::io::Cursor::new(vec![]);
        image::DynamicImage::ImageRgb8(image::RgbImage::from_raw(side, side, vec![val; (side * side * 3) as usize]).unwrap())
            .write_to(&mut legacy, image::ImageFormat::Png)
            .unwrap();
        let shared = support::fixtures::solid_png(side, val).unwrap();
        assert_eq!(shared, legacy.into_inner());
        checked += 1;
    }
    assert_eq!(checked, cases.len());
}
