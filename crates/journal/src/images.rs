//! Images never sit in a journal line as base64: each goes to an image store by its sha256 (the archive's `images`
//! table in the app, a folder for the salvage tool) and the line keeps `{"type":"image","img":<sha256>,"mime","bytes"}`
//! in place, plus the same ref in the record's `refs`. The ref is the archive's own image id (sha256 of the encoded
//! bytes), so a salvaged folder can be imported into the archive later and every ref still resolves.

use anyhow::Result;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

/// Where one image went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stored {
    /// sha256 hex of the bytes stored (of the PNG when the image was converted).
    pub id: String,
    /// The type of the bytes stored.
    pub mime: String,
    /// `Some("journal")` when the bytes sit in the journal's own `images/` folder instead of the image store.
    pub place: Option<&'static str>,
    /// The original type when the image was converted to PNG for the store.
    pub from: Option<String>,
}

impl Stored {
    pub fn new(id: String, mime: &str) -> Stored {
        Stored { id, mime: mime.to_owned(), place: None, from: None }
    }
}

/// Where images go.
pub trait ImageSink: Send + Sync {
    fn put(&self, bytes: &[u8], mime: &str) -> Result<Stored>;
}

/// Images as files `<dir>/<sha256>.<ext>`, written once, private (0700 folder, 0600 files): the salvage tool's store
/// and the journal's own folder for images the archive refuses.
pub struct DirImages(pub PathBuf);

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

impl ImageSink for DirImages {
    fn put(&self, bytes: &[u8], mime: &str) -> Result<Stored> {
        let id = sha256(bytes);
        crate::writer::private_dir(&self.0)?;
        let path = self.0.join(format!("{id}.{}", ext(mime)));
        if !path.exists() {
            // A name of its own per write: two writers of the same image never share a temp file.
            let tmp = self.0.join(format!(".{id}.{}.{}.tmp", std::process::id(), TMP_SEQ.fetch_add(1, Ordering::Relaxed)));
            {
                let f = crate::writer::private_file(&tmp)?;
                use std::io::Write;
                (&f).write_all(bytes)?;
                f.sync_all()?;
            }
            std::fs::rename(&tmp, &path)?;
        }
        Ok(Stored::new(id, mime))
    }
}

/// Drops images, keeping only their ref (tests, and a capture without an image store).
pub struct NoImages;
impl ImageSink for NoImages {
    fn put(&self, bytes: &[u8], mime: &str) -> Result<Stored> {
        Ok(Stored::new(sha256(bytes), mime))
    }
}

/// The types the archive's image store takes (`crates/archive/src/store.rs` `image_ext`).
pub const STORE_TYPES: [&str; 3] = ["image/png", "image/jpeg", "image/webp"];

/// The app's sink: PNG, JPEG and WebP go to the image store; any other image (GIF, BMP, ICO) is converted to PNG for
/// it; what cannot be converted (SVG, HEIC, AVIF, an odd label) or anything the store refuses is kept as a file in the
/// journal's own `images/` folder, referenced by its sha256 with `"in":"journal"`. An image never stops capture.
pub struct Layered {
    pub store: Arc<dyn ImageSink>,
    pub side: DirImages,
}

impl ImageSink for Layered {
    fn put(&self, bytes: &[u8], mime: &str) -> Result<Stored> {
        let mime = canonical(mime, bytes);
        if STORE_TYPES.contains(&mime.as_str()) {
            if let Ok(s) = self.store.put(bytes, &mime) {
                return Ok(s);
            }
        } else if let Some(png) = to_png(bytes) {
            if let Ok(mut s) = self.store.put(&png, "image/png") {
                s.from = Some(mime);
                return Ok(s);
            }
        }
        let mut s = self.side.put(bytes, &mime)?;
        s.place = Some("journal");
        Ok(s)
    }
}

/// The image's real type: what its bytes say when they say it, else its label lower-cased (`image/jpg` is JPEG).
pub fn canonical(mime: &str, bytes: &[u8]) -> String {
    if let Some(m) = sniff(bytes) {
        return m.to_owned();
    }
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/jpg" | "image/pjpeg" => "image/jpeg".into(),
        other => other.to_owned(),
    }
}

/// A raster image the store does not take, as PNG (GIF: its first frame).
pub fn to_png(bytes: &[u8]) -> Option<Vec<u8>> {
    let img = image::load_from_memory(bytes).ok()?;
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

pub fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn ext(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/svg+xml" => "svg",
        "image/bmp" => "bmp",
        "image/x-icon" | "image/vnd.microsoft.icon" => "ico",
        "image/heic" => "heic",
        "image/avif" => "avif",
        "image/tiff" => "tiff",
        _ => "bin",
    }
}

/// Shortest base64 string taken for an image when it carries no type tag (a bare PNG/JPEG string value).
const BARE_MIN: usize = 256;

/// Replaces every base64 image inside `v` with its ref and returns the refs. Recognised: `{"type":"image","data",
/// "mimeType"|"mime_type"|"media_type"}` (MCP, Pi), `{"type":"image","source":{"type":"base64","media_type","data"}}`
/// (Anthropic), `data:image/…;base64,…` strings, and bare base64 strings that decode to PNG, JPEG, GIF or WebP.
pub fn strip(v: &mut Value, sink: &dyn ImageSink) -> Result<Vec<Value>> {
    let mut refs = Vec::new();
    walk(v, sink, &mut refs)?;
    Ok(refs)
}

fn walk(v: &mut Value, sink: &dyn ImageSink, refs: &mut Vec<Value>) -> Result<()> {
    match v {
        Value::Object(o) => {
            if let Some(r) = tagged_image(o, sink) {
                *v = r.clone();
                refs.push(r);
                return Ok(());
            }
            for x in o.values_mut() {
                walk(x, sink, refs)?;
            }
        }
        Value::Array(a) => {
            for x in a {
                walk(x, sink, refs)?;
            }
        }
        Value::String(s) => {
            if let Some(r) = string_image(s).and_then(|(bytes, mime)| put(sink, &bytes, &mime)) {
                *v = r.clone();
                refs.push(r);
            } else if s.contains("data:image/") {
                if let Some(t) = inline_images(s, sink, refs)? {
                    *s = t;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// Data URIs inside a longer text (a tool result's JSON carried as text): each becomes `[image <sha256> <mime>
/// <bytes> bytes]` in place.
fn inline_images(text: &str, sink: &dyn ImageSink, refs: &mut Vec<Value>) -> Result<Option<String>> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut changed = false;
    while let Some(at) = rest.find("data:image/") {
        out.push_str(&rest[..at]);
        let tail = &rest[at + "data:image/".len()..];
        let Some((mime, after)) = tail.split_once(";base64,").filter(|(m, _)| m.len() <= 16 && m.chars().all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-')) else {
            out.push_str("data:image/");
            rest = tail;
            continue;
        };
        let end = after.find(|c: char| !(c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '=')).unwrap_or(after.len());
        let decoded = STANDARD.decode(&after[..end]).ok().filter(|b| !b.is_empty());
        match decoded.and_then(|bytes| put(sink, &bytes, &format!("image/{mime}")).map(|r| (bytes, r))) {
            Some((bytes, r)) => {
                out.push_str(&format!("[image {} {} {} bytes]", r["img"].as_str().unwrap_or(""), r["mime"].as_str().unwrap_or(""), bytes.len()));
                refs.push(r);
                changed = true;
                rest = &after[end..];
            }
            None => {
                out.push_str("data:image/");
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    Ok(changed.then_some(out))
}

/// Strips images from a whole record (its text and data), adding their refs.
pub fn strip_record(r: &mut crate::Record, sink: &dyn ImageSink) -> Result<()> {
    let mut refs = Vec::new();
    if r.text.contains("data:image/") {
        if let Some(t) = inline_images(&r.text, sink, &mut refs)? {
            r.text = t;
        }
    }
    walk(&mut r.data, sink, &mut refs)?;
    for x in refs {
        if !r.refs.contains(&x) {
            r.refs.push(x);
        }
    }
    Ok(())
}

static WARNED: AtomicBool = AtomicBool::new(false);

/// Stores one image and returns its ref; None (the image stays where it is, said once on stderr) only when no store
/// took it, so an image never fails a record.
fn put(sink: &dyn ImageSink, bytes: &[u8], mime: &str) -> Option<Value> {
    match sink.put(bytes, mime) {
        Ok(s) => {
            let mut r = json!({"type":"image","img":s.id,"mime":s.mime,"bytes":bytes.len()});
            if let Some(place) = s.place {
                r["in"] = json!(place);
            }
            if let Some(from) = s.from {
                r["from"] = json!(from);
            }
            Some(r)
        }
        Err(e) => {
            if !WARNED.swap(true, Ordering::Relaxed) {
                eprintln!("journal: an image was left inline, no store took it (said once): {e:#}");
            }
            None
        }
    }
}

fn tagged_image(o: &Map<String, Value>, sink: &dyn ImageSink) -> Option<Value> {
    if o.get("type").and_then(Value::as_str) != Some("image") {
        return None;
    }
    let (data, mime) = if let Some(src) = o.get("source").filter(|s| s["type"] == "base64") {
        (src["data"].as_str(), src["media_type"].as_str())
    } else {
        let mime = ["mimeType", "mime_type", "media_type"].iter().find_map(|k| o.get(*k).and_then(Value::as_str));
        (o.get("data").and_then(Value::as_str), mime)
    };
    let bytes = STANDARD.decode(data?.trim()).ok()?;
    let mime = mime.map(str::to_owned).or_else(|| sniff(&bytes).map(str::to_owned)).unwrap_or_else(|| "image/png".into());
    put(sink, &bytes, &mime)
}

fn string_image(s: &str) -> Option<(Vec<u8>, String)> {
    if let Some(rest) = s.strip_prefix("data:image/") {
        let (mime, data) = rest.split_once(";base64,")?;
        let bytes = STANDARD.decode(data.trim()).ok()?;
        return Some((bytes, format!("image/{mime}")));
    }
    if s.len() < BARE_MIN || !(s.starts_with("iVBORw0KGgo") || s.starts_with("/9j/") || s.starts_with("R0lGOD") || s.starts_with("UklGR")) {
        return None;
    }
    let bytes = STANDARD.decode(s.trim()).ok()?;
    let mime = sniff(&bytes)?;
    Some((bytes, mime.to_owned()))
}

fn sniff(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(b"\x89PNG") {
        Some("image/png")
    } else if b.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if b.starts_with(b"GIF8") {
        Some("image/gif")
    } else if b.len() > 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// A text that is JSON gets its images stripped and is returned re-serialized compactly; other text is returned as is
/// (T3's activity text of a tool item is pretty JSON of `{toolName, input, output}`).
pub fn strip_text(text: &str, sink: &dyn ImageSink) -> Result<(Value, Vec<Value>)> {
    match serde_json::from_str::<Value>(text) {
        Ok(mut v) if v.is_object() || v.is_array() => {
            let refs = strip(&mut v, sink)?;
            Ok((v, refs))
        }
        _ => Ok((Value::String(text.to_owned()), Vec::new())),
    }
}
