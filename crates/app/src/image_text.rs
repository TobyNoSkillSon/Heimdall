//! Incoming images, findable by their words (bug note 2026-11-26T02-52-21). The archive keeps each image's OCR text
//! and caption (`heimdall_archive::image_text`); here the app starts OCR when an image arrives and turns a
//! `timeline_search` query into image hits. Captions are never made here: they are the night batch's
//! (`heimdall-archive image-text caption`), so a vision model never competes with speech.
use heimdall_archive::image_text::{self, Match};
use serde_json::{json, Value};
use std::path::Path;

/// Image hits a search page carries at most.
pub(crate) const MAX_IMAGES: usize = 5;
const CAPTION_CHARS: usize = 300;
const OCR_CHARS: usize = 200;
/// Words a "did I send you a photo of …" question carries that say nothing about the picture.
const STOP: [&str; 24] = ["the", "and", "for", "you", "was", "with", "that", "this", "from", "have", "sent", "send", "photo",
    "photos", "image", "images", "picture", "pictures", "zdjecie", "zdjęcie", "obraz", "foto", "some", "about"];

/// Public screenshots go to the selected agent as images. Never queue archive OCR,
/// even if a migrated profile has pending images or the environment opts in.
#[cfg(feature = "public")]
pub(crate) fn ocr_soon(_: &Path) {}

#[cfg(not(feature = "public"))]
/// OCR for the images waiting in `root`'s archive, on the archive's one background-priority OCR thread. Never in a
/// test build (the default suite runs no model) and not with `HEIMDALL_IMAGE_OCR=0`.
pub(crate) fn ocr_soon(root: &Path) {
    if cfg!(test) || std::env::var("HEIMDALL_IMAGE_OCR").is_ok_and(|v| v == "0") {
        return;
    }
    if let Some(ocr) = image_text::platform_ocr() {
        image_text::ocr_soon(root, ocr);
    }
}

/// The words of a meaning query that could be in a picture or on it: three letters or more ("MSI"), stop words out.
pub(crate) fn words(query: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for w in query.split(|c: char| !c.is_alphanumeric()).filter(|w| w.chars().count() >= 3) {
        let w = image_text::fold(w);
        if !STOP.contains(&w.as_str()) && !out.contains(&w) {
            out.push(w);
        }
    }
    out
}

fn cut(s: &str, n: usize) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() <= n { s } else { format!("{}…", s.chars().take(n).collect::<String>()) }
}

/// A `timeline_search` query's image hits: its literal `query` as a phrase, else the words of its meaning query (or the
/// paused meaning search's `_words`), within its `start`/`end`. An archive without the table (or any error) gives none:
/// image hits never fail a search.
pub(crate) fn hits(db: &rusqlite::Connection, query: &Value) -> Vec<Value> {
    let start = query["start"].as_str().and_then(|t| agent::mcp_contract::wall_ns(t).ok());
    let end = query["end"].as_str().and_then(|t| agent::mcp_contract::wall_ns(t).ok());
    let found = if let Some(q) = query["query"].as_str().filter(|q| !q.trim().is_empty()) {
        image_text::search(db, Match::Phrase(q), start, end, MAX_IMAGES)
    } else if let Some(q) = query["vector"]["query"].as_str().or(query["_words"].as_str()) {
        let w = words(q);
        if w.is_empty() { return vec![] }
        image_text::search(db, Match::Words(&w), start, end, MAX_IMAGES)
    } else {
        return vec![];
    };
    match found {
        Ok(found) => found
            .into_iter()
            .map(|h| {
                let mut v = json!({"archive_id": h.id, "arrived": agent::mcp_contract::utc(h.arrived_wall_ns), "origin": h.origin});
                if let Some(c) = h.caption.as_deref().filter(|c| !c.is_empty()) { v["caption"] = json!(cut(c, CAPTION_CHARS)); }
                if let Some(t) = h.ocr.as_deref().filter(|t| !t.trim().is_empty()) { v["text"] = json!(cut(t, OCR_CHARS)); }
                v
            })
            .collect(),
        Err(e) => {
            if !format!("{e:#}").contains("no such table") { eprintln!("timeline search: image hits skipped: {e:#}"); }
            vec![]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use heimdall_archive::image_text::Ocr;

    struct Fake;
    impl Ocr for Fake {
        fn engine(&self) -> String { "fake".into() }
        fn read(&self, _: &[u8], _: &str) -> anyhow::Result<String> { Ok("MSI MAG 271QPX".into()) }
    }
    struct Caption;
    impl image_text::Captioner for Caption {
        fn model(&self) -> String { "fake".into() }
        fn caption(&self, _: &[u8], _: &str) -> anyhow::Result<String> { Ok("Two monitors on a desk, an MSI and an iiyama.".into()) }
    }
    fn png() -> Vec<u8> {
        let mut b = std::io::Cursor::new(vec![]);
        image::DynamicImage::ImageRgb8(image::RgbImage::from_raw(2, 2, vec![9; 12]).unwrap()).write_to(&mut b, image::ImageFormat::Png).unwrap();
        b.into_inner()
    }

    #[test]
    fn meaning_words_keep_short_brands_and_drop_question_words() {
        assert_eq!(words("did I send you a photo of two monitors, an MSI and an iiyama?"), ["did", "two", "monitors", "msi", "iiyama"]);
        assert_eq!(words("zdjęcie monitorów"), ["monitorow"]);
        assert!(words("a photo of it").is_empty());
    }

    /// The bug note's benchmark in small: the photo of two monitors is found by "iiyama", by a meaning query's words
    /// and by its OCR text, and a search for something else finds no image.
    #[test]
    fn an_incoming_image_is_found_by_its_caption_and_its_text() -> anyhow::Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path().join("archive");
        let journal = heimdall_archive::Journal::open(&heimdall_archive::store::session_path(&root, "session-x"))?;
        let id = journal.incoming_image(&png(), "image/png", "sent")?;
        image_text::run_ocr(&root, &Fake, 10)?;
        let db = heimdall_archive::store::read_index(&root)?;
        let by_ocr = hits(&db, &json!({"query": "271qpx"}));
        assert_eq!(by_ocr.len(), 1);
        assert_eq!(by_ocr[0]["archive_id"], id);
        assert_eq!(by_ocr[0]["text"], "MSI MAG 271QPX");
        assert!(by_ocr[0].get("caption").is_none(), "no caption before the night batch");
        image_text::run_captions(&root, &Caption, 10, &mut || true)?;
        let db = heimdall_archive::store::read_index(&root)?;
        assert_eq!(hits(&db, &json!({"query": "iiyama"}))[0]["caption"], "Two monitors on a desk, an MSI and an iiyama.");
        assert_eq!(hits(&db, &json!({"vector": {"query": "the photo of two monitors I sent"}}))[0]["archive_id"], id);
        assert_eq!(hits(&db, &json!({"_words": "monitors"})).len(), 1);
        assert!(hits(&db, &json!({"query": "toaster"})).is_empty());
        assert!(hits(&db, &json!({"query": "iiyama", "end": "2020-01-01T00:00:00Z"})).is_empty(), "before it arrived");
        assert!(hits(&db, &json!({"kinds": ["text"]})).is_empty(), "no words, no image hits");
        Ok(())
    }
}
