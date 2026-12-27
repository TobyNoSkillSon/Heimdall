//! What Toby dropped onto the notch (`ui::drop`), as the agent's message: one line per item with its path, link or
//! text, and what it is (an image's size, a video's duration, a folder's contents, a small document's text inline).
//! Images also ride as attachments the model sees. `pipeline/drops.rs` decides when the message goes.

use std::path::Path;

use agent::protocol::Attachment;
use ui::drop::{DropItem, DropKind, Dropped};

/// A document's text goes inline up to this many bytes.
pub(crate) const INLINE_MAX: u64 = 8 * 1024;
/// At most this many images of one drop are attached; the rest go by path. It is the wire's own inline bound
/// (`agent::protocol::bound_wake_images`): a lower cap here sent a seventh image by path only (14 Dec), a higher one
/// would be cut again there. Each image is fitted by `bridge::context_attachment` (2000 px, about 1.5 MB).
pub(crate) const MAX_IMAGES: usize = agent::protocol::WAKE_IMAGES;

/// A drop ready for the agent.
#[derive(Clone, Debug)]
pub(crate) struct Message {
    /// The lines after "Toby dropped onto the notch:".
    pub lines: Vec<String>,
    pub images: Vec<Attachment>,
    /// The island's word ("1 image"), for the evidence log.
    pub label: String,
}

impl Message {
    /// Sent alone: Toby's typed message.
    pub(crate) fn alone(&self) -> String {
        format!("{} dropped onto the notch:\n{}", agent::identity::user_start(), self.lines.join("\n"))
    }

    /// Joined to his words: the lines under what he said.
    pub(crate) fn with_speech(&self) -> String {
        format!("[and dropped onto the notch as he said it:\n{}]", self.lines.join("\n"))
    }

    /// Dropped on the open pull-down while he typed (30 Oct 03:00): his typed words, the lines under them; with no
    /// words, as a drop alone.
    pub(crate) fn with_typed(&self, typed: &str) -> String {
        let typed = typed.trim();
        if typed.is_empty() {
            return self.alone();
        }
        format!("{typed}\n[and dropped onto the notch with it:\n{}]", self.lines.join("\n"))
    }
}

/// The message for a drop. Reads the files (sizes, folders, small documents, images); never fails: what cannot be
/// read is sent by its path. Files in iCloud that are not downloaded are never read (reading would download them).
pub(crate) fn describe(d: &Dropped) -> Message {
    let mut images = Vec::new();
    let lines = d.items.iter().map(|item| line(item, &mut images)).collect();
    Message { lines, images, label: ui::drop::summary(&d.items).1 }
}

/// The stand-in when describing takes too long: each item by its path, link or text, nothing read.
pub(crate) fn paths_only(d: &Dropped) -> Message {
    let lines = d
        .items
        .iter()
        .map(|item| match item.kind {
            _ if ui::drop::unreadable(item) => not_received(item),
            DropKind::Link => link_line(item.url.as_deref().unwrap_or_default()),
            DropKind::Text => format!("- text:\n```\n{}\n```", item.text.as_deref().unwrap_or_default().trim_end()),
            k => format!("- {}: {}", k.tag(), item.path.as_deref().map(|p| p.display().to_string()).unwrap_or_default()),
        })
        .collect();
    Message { lines, images: vec![], label: ui::drop::summary(&d.items).1 }
}

/// A file whose contents are in iCloud only (`SF_DATALESS`): its metadata is local, its bytes are not.
pub(crate) fn dataless(p: &Path) -> bool {
    use std::os::macos::fs::MetadataExt;
    const SF_DATALESS: u32 = 0x4000_0000;
    std::fs::metadata(p).is_ok_and(|m| m.st_flags() & SF_DATALESS != 0)
}

/// A dropped file that never became readable (`ui::drop::unreadable`): said plainly, with no path to try.
fn not_received(item: &DropItem) -> String {
    format!("- {}: not received ({})", item.kind.tag(), item.text.as_deref().unwrap_or_default())
}

fn line(item: &DropItem, images: &mut Vec<Attachment>) -> String {
    if ui::drop::unreadable(item) {
        return not_received(item);
    }
    let path = item.path.as_deref();
    let shown = path.map(|p| p.display().to_string()).unwrap_or_default();
    if path.is_some_and(dataless) {
        return format!("- {}: {shown} (in iCloud, not downloaded)", item.kind.tag());
    }
    match item.kind {
        DropKind::Link => link_line(item.url.as_deref().unwrap_or_default()),
        DropKind::Text => format!("- text:\n```\n{}\n```", item.text.as_deref().unwrap_or_default().trim_end()),
        DropKind::Image => {
            let mut facts = vec![];
            let fitted = path.and_then(|p| (images.len() < MAX_IMAGES).then(|| image_attachment(p)).flatten());
            // The wire keeps one copy of identical bytes (`bound_wake_images`), so a repeat takes no place in the cap.
            let repeat = fitted.as_ref().is_some_and(|a| images.iter().any(|b| b.bytes == a.bytes));
            facts.push(match (fitted, repeat) {
                (Some(_), true) => "attached, the same image as above".to_string(),
                (Some(a), false) => {
                    images.push(a);
                    "attached".into()
                }
                (None, _) => "not attached".into(),
            });
            if let Some((w, h)) = path.and_then(pixel_size) {
                facts.push(format!("{w}×{h}"));
            }
            if let Some(s) = path.and_then(file_size) {
                facts.push(s);
            }
            // P0 23 Nov 23:19: a browser image's url was its whole `data:` URI (92 KB of base64) and pushed the relay
            // message past T3's limit. The file is saved and named by its path; only a short web address rides along.
            let source = item.url.as_deref().and_then(source_url).map(|u| format!(", from {u}")).unwrap_or_default();
            format!("- image: {shown} ({}){source}", facts.join(", "))
        }
        DropKind::Video | DropKind::Audio => {
            let mut facts = vec![];
            if let Some(s) = path.and_then(duration) {
                facts.push(clock(s));
            }
            if let Some(s) = path.and_then(file_size) {
                facts.push(s);
            }
            let tag = if item.kind == DropKind::Video { "video" } else { "audio" };
            format!("- {tag}: {shown}{}", paren(&facts))
        }
        DropKind::Folder => format!("- folder: {shown}{}", path.and_then(folder_summary).map(|s| format!(" ({s})")).unwrap_or_default()),
        DropKind::Document | DropKind::File | DropKind::Mixed => {
            let tag = if item.kind == DropKind::Document { "document" } else { "file" };
            let size = path.and_then(file_size);
            let mut out = format!("- {tag}: {shown}{}", size.map(|s| format!(" ({s})")).unwrap_or_default());
            // Only documents are read into the message: a dropped key or `.env` stays a path.
            if let Some(text) = path.filter(|_| item.kind == DropKind::Document).and_then(inline_text) {
                out.push_str(&format!(":\n```\n{}\n```", text.trim_end()));
            }
            out
        }
    }
}

/// Longest web address quoted in a drop's line; a longer one, or any inline `data:` URI, never goes into the text.
pub(crate) const URL_MAX: usize = 2_000;

/// A dropped image's source worth quoting: a short web address, never an inline `data:` URI or a blob.
fn source_url(u: &str) -> Option<&str> {
    let u = u.trim();
    (!u.is_empty() && !is_data_uri(u) && u.len() <= URL_MAX).then_some(u)
}

fn is_data_uri(u: &str) -> bool { u.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:")) }

/// A dropped link's line. A `data:` URI or an overlong address is described (type, size), never inlined.
fn link_line(u: &str) -> String {
    let u = u.trim();
    if is_data_uri(u) {
        let kind = u[5..].split([';', ',']).next().filter(|k| !k.is_empty()).unwrap_or("data");
        return format!("- link: an inline {kind} data URI ({}), not included", human_size(u.len() as u64));
    }
    if u.len() > URL_MAX {
        let head: String = u.chars().take(200).collect();
        return format!("- link: {head}… ({} long, cut)", human_size(u.len() as u64));
    }
    format!("- link: {u}")
}

fn paren(facts: &[String]) -> String {
    if facts.is_empty() { String::new() } else { format!(" ({})", facts.join(", ")) }
}

/// "48 MB", "2 KB", "512 bytes".
pub(crate) fn human_size(n: u64) -> String {
    const K: f64 = 1000.0;
    let f = n as f64;
    if f < K {
        format!("{n} bytes")
    } else if f < K * K {
        format!("{:.0} KB", f / K)
    } else if f < K * K * K {
        format!("{:.1} MB", f / K / K).replace(".0 MB", " MB")
    } else {
        format!("{:.1} GB", f / K / K / K).replace(".0 GB", " GB")
    }
}

fn file_size(p: &Path) -> Option<String> {
    let m = std::fs::metadata(p).ok()?;
    m.is_file().then(|| human_size(m.len()))
}

/// "1:23", "1:02:03".
pub(crate) fn clock(seconds: f64) -> String {
    let s = seconds.round().max(0.0) as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// "14 items: 9 files, 5 folders" (hidden ones not counted), "empty".
pub(crate) fn folder_summary(p: &Path) -> Option<String> {
    let (mut files, mut folders) = (0usize, 0usize);
    for e in std::fs::read_dir(p).ok()?.flatten() {
        if e.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        if e.file_type().is_ok_and(|t| t.is_dir()) { folders += 1 } else { files += 1 }
    }
    let plural = |n: usize, one: &str| format!("{n} {one}{}", if n == 1 { "" } else { "s" });
    Some(match (files, folders) {
        (0, 0) => "empty".into(),
        (f, 0) => plural(f, "file"),
        (0, d) => plural(d, "folder"),
        (f, d) => format!("{}: {}, {}", plural(f + d, "item"), plural(f, "file"), plural(d, "folder")),
    })
}

/// A small text file's contents (UTF-8, no NULs, at most `INLINE_MAX` bytes).
pub(crate) fn inline_text(p: &Path) -> Option<String> {
    let m = std::fs::metadata(p).ok()?;
    if !m.is_file() || m.len() > INLINE_MAX || m.len() == 0 {
        return None;
    }
    let bytes = std::fs::read(p).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    (!text.contains('\0')).then_some(text)
}

fn pixel_size(p: &Path) -> Option<(u32, u32)> {
    // PNG and JPEG by their headers, as they are seen (a camera's "turned 90°" tag swaps the sides, as the attachment
    // does); other formats through Spotlight's metadata.
    if let Some(dim) = upright_size(p) {
        return Some(dim);
    }
    let w = mdls(p, "kMDItemPixelWidth")?.parse::<f64>().ok()?;
    let h = mdls(p, "kMDItemPixelHeight")?.parse::<f64>().ok()?;
    Some((w as u32, h as u32))
}

fn upright_size(p: &Path) -> Option<(u32, u32)> {
    use image::{metadata::Orientation, ImageDecoder as _};
    let mut decoder = image::ImageReader::open(p).ok()?.with_guessed_format().ok()?.into_decoder().ok()?;
    let (w, h) = decoder.dimensions();
    let turned = matches!(decoder.orientation().unwrap_or(Orientation::NoTransforms), Orientation::Rotate90 | Orientation::Rotate270 | Orientation::Rotate90FlipH | Orientation::Rotate270FlipH);
    Some(if turned { (h, w) } else { (w, h) })
}

/// A media file's duration: Spotlight's, else `afinfo`'s estimate (audio tracks; Spotlight may not have indexed a
/// file that just arrived).
fn duration(p: &Path) -> Option<f64> {
    if let Some(s) = mdls(p, "kMDItemDurationSeconds").and_then(|s| s.parse::<f64>().ok()) {
        return Some(s);
    }
    let out = run(std::process::Command::new("/usr/bin/afinfo").arg(p))?;
    let text = String::from_utf8_lossy(&out);
    text.lines().find_map(|l| l.trim().strip_prefix("estimated duration:")).and_then(|v| v.split_whitespace().next()?.parse().ok())
}

fn mdls(p: &Path, key: &str) -> Option<String> {
    let out = run(std::process::Command::new("/usr/bin/mdls").args(["-raw", "-name", key]).arg(p))?;
    let v = String::from_utf8_lossy(&out).trim().to_string();
    (!v.is_empty() && v != "(null)").then_some(v)
}

/// A helper tool's output when it succeeds within `TOOL_LIMIT` (a network volume or a stuck file never holds a drop).
fn run(cmd: &mut std::process::Command) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut child = cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.read_to_end(&mut out);
        out
    });
    let began = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out = reader.join().ok()?;
                return status.success().then_some(out);
            }
            Ok(None) if began.elapsed() < TOOL_LIMIT => std::thread::sleep(std::time::Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// How long `sips`, `mdls` or `afinfo` may take for one file.
const TOOL_LIMIT: std::time::Duration = std::time::Duration::from_secs(4);

/// The image as the agent sees it: a PNG as is (fitted by `context_attachment`); anything else (JPEG, HEIC, TIFF, GIF,
/// WebP) converted to a PNG by `sips` first, fitted to the context's edge. `sips` keeps a camera's orientation tag
/// in the PNG with the pixels still stored as shot; `context_attachment` turns them upright, once. The dropped file
/// itself (a phone's original included) is only read, never changed.
pub(crate) fn image_attachment(p: &Path) -> Option<Attachment> {
    let mut head = [0u8; 8];
    std::io::Read::read_exact(&mut std::fs::File::open(p).ok()?, &mut head).ok()?;
    if head.starts_with(b"\x89PNG") {
        return crate::bridge::context_attachment(std::fs::read(p).ok()?).ok();
    }
    let out = std::env::temp_dir().join(format!("heimdall-drop-{}-{}.png", std::process::id(), agent::now_ms()));
    // `-Z` also enlarges, so it is passed only for a photo past the edge (a 300 px photo stays 300 px).
    let edge = crate::bridge::CONTEXT_EDGE_PX;
    let mut sips = std::process::Command::new("/usr/bin/sips");
    sips.args(["-s", "format", "png"]);
    if sips_long_edge(p).is_none_or(|long| long > edge) {
        sips.args(["-Z", &edge.to_string()]);
    }
    let ok = run(sips.arg(p).arg("--out").arg(&out)).is_some();
    let png = ok.then(|| std::fs::read(&out).ok()).flatten();
    std::fs::remove_file(&out).ok();
    crate::bridge::context_attachment(png?).ok()
}

/// The longer side of the pixels as stored, by `sips` (it reads HEIC, which the `image` crate here does not).
fn sips_long_edge(p: &Path) -> Option<u32> {
    let out = run(std::process::Command::new("/usr/bin/sips").args(["-g", "pixelWidth", "-g", "pixelHeight"]).arg(p))?;
    let text = String::from_utf8_lossy(&out);
    let side = |key: &str| text.lines().find_map(|l| l.trim().strip_prefix(key)?.trim().parse::<u32>().ok());
    Some(side("pixelWidth:")?.max(side("pixelHeight:")?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn item(kind: DropKind, path: Option<PathBuf>, url: Option<&str>, text: Option<&str>) -> DropItem {
        DropItem { kind, path, url: url.map(str::to_owned), text: text.map(str::to_owned) }
    }

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_pixel(w, h, image::Rgb([30, 120, 220]));
        let mut out = vec![];
        img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
        out
    }

    /// Bug note 2026-11-18T23-51-26: a screenshot macOS never let Heimdall read is said plainly, with no path.
    #[test]
    fn an_unreadable_drop_is_said_plainly() {
        let gone = item(DropKind::Image, None, None, Some("Screenshot 2026-11-18 at 23.50.33.png: macOS did not let Heimdall read it during the drop, so the file did not arrive"));
        let d = Dropped { items: vec![gone], at_ms: 0 };
        let m = describe(&d);
        assert_eq!(m.lines, vec!["- image: not received (Screenshot 2026-11-18 at 23.50.33.png: macOS did not let Heimdall read it during the drop, so the file did not arrive)".to_string()]);
        assert!(m.images.is_empty());
        assert_eq!(m.label, "Could not read it");
        assert_eq!(paths_only(&d).lines, m.lines);
        assert!(!m.alone().contains("/private/var/folders"));
    }

    /// P0 23 Nov 23:19: an image dragged from a browser carried its `data:` URI as its url, and the relay message held
    /// the whole base64 (T3 refused it as too long). The line names the saved file only.
    #[test]
    fn a_data_uri_never_goes_into_the_text() {
        let dir = tempfile::tempdir().unwrap();
        let shot = dir.path().join("drop.png");
        std::fs::write(&shot, png(16, 9)).unwrap();
        let uri = format!("data:image/jpeg;base64,/9j/{}", "A".repeat(120_000));
        let long = format!("https://example.com/?q={}", "x".repeat(URL_MAX));
        let d = Dropped {
            items: vec![
                item(DropKind::Image, Some(shot.clone()), Some(&uri), None),
                item(DropKind::Link, None, Some(&uri), None),
                item(DropKind::Image, Some(shot.clone()), Some(&long), None),
                item(DropKind::Link, None, Some(&long), None),
            ],
            at_ms: 0,
        };
        for m in [describe(&d), paths_only(&d)] {
            let text = m.with_speech();
            assert!(!text.contains("base64") && !text.contains("data:image"), "{}", &text[..text.len().min(400)]);
            assert!(text.len() < 2_000, "{} chars", text.len());
        }
        let l = describe(&d).lines;
        assert!(l[0].starts_with(&format!("- image: {} (attached", shot.display())) && !l[0].contains(" from "), "{}", l[0]);
        assert_eq!(l[1], "- link: an inline image/jpeg data URI (120 KB), not included");
        assert!(!l[2].contains(" from "), "{}", l[2]);
        assert!(l[3].starts_with("- link: https://example.com/?q=") && l[3].ends_with("long, cut)"), "{}", l[3]);
    }

    #[test]
    fn every_kind_has_its_line() {
        let dir = tempfile::tempdir().unwrap();
        let shot = dir.path().join("shot.png");
        std::fs::write(&shot, png(40, 20)).unwrap();
        let notes = dir.path().join("notes.md");
        std::fs::write(&notes, "# Plan\nShip it.\n").unwrap();
        let big = dir.path().join("big.txt");
        std::fs::write(&big, "x".repeat(INLINE_MAX as usize + 1)).unwrap();
        let folder = dir.path().join("Folder");
        std::fs::create_dir_all(folder.join("sub")).unwrap();
        std::fs::write(folder.join("a.txt"), "a").unwrap();
        std::fs::write(folder.join(".DS_Store"), "x").unwrap();
        let clip = dir.path().join("clip.mov");
        std::fs::write(&clip, vec![0u8; 2_400_000]).unwrap();
        let d = Dropped {
            items: vec![
                item(DropKind::Image, Some(shot.clone()), Some("https://example.com/shot.png"), None),
                item(DropKind::Document, Some(notes.clone()), None, None),
                item(DropKind::Document, Some(big.clone()), None, None),
                item(DropKind::Folder, Some(folder.clone()), None, None),
                item(DropKind::Video, Some(clip.clone()), None, None),
                item(DropKind::Link, None, Some("https://www.apple.com"), None),
                item(DropKind::Text, None, None, Some("selected words\n")),
            ],
            at_ms: 0,
        };
        let m = describe(&d);
        assert_eq!(m.images.len(), 1, "the image is attached");
        assert_eq!(m.images[0].media_type, "image/png");
        assert_eq!(m.label, "7 items");
        let l = &m.lines;
        assert_eq!(l[0], format!("- image: {} (attached, 40×20, {}), from https://example.com/shot.png", shot.display(), human_size(std::fs::metadata(&shot).unwrap().len())));
        assert_eq!(l[1], format!("- document: {} (16 bytes):\n```\n# Plan\nShip it.\n```", notes.display()));
        assert_eq!(l[2], format!("- document: {} (8 KB)", big.display()), "too long to inline");
        assert_eq!(l[3], format!("- folder: {} (2 items: 1 file, 1 folder)", folder.display()));
        assert!(l[4].starts_with(&format!("- video: {} (", clip.display())) && l[4].ends_with("2.4 MB)"), "{}", l[4]);
        assert_eq!(l[5], "- link: https://www.apple.com");
        assert_eq!(l[6], "- text:\n```\nselected words\n```");
        assert!(m.alone().starts_with("Toby dropped onto the notch:\n- image: "));
        assert!(m.with_speech().starts_with("[and dropped onto the notch as he said it:\n- image: ") && m.with_speech().ends_with(']'));
    }

    #[test]
    fn the_prompt_knows_the_words_a_drop_arrives_with() {
        let prompt = include_str!("../../agent/prompt/heimdall.md");
        let m = Message { lines: vec!["- link: https://a.b".into()], images: vec![], label: "Link".into() };
        assert!(prompt.contains("\"dropped onto the notch\""));
        assert!(m.alone().contains("dropped onto the notch") && m.with_speech().contains("dropped onto the notch"));
        assert!(m.with_typed("what is this?").starts_with("what is this?\n[and dropped onto the notch with it:\n- link: https://a.b"));
        assert_eq!(m.with_typed("  "), m.alone(), "no words: a drop alone");
    }

    #[test]
    fn only_documents_are_read_inline_and_the_stand_in_reads_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let env = dir.path().join(".env");
        std::fs::write(&env, "API_KEY=secret").unwrap();
        let d = Dropped { items: vec![item(DropKind::File, Some(env.clone()), None, None)], at_ms: 0 };
        let m = describe(&d);
        assert_eq!(m.lines[0], format!("- file: {} (14 bytes)", env.display()));
        assert!(!m.alone().contains("secret"));
        let q = paths_only(&Dropped { items: vec![item(DropKind::Image, Some(env.clone()), None, None), item(DropKind::Link, None, Some("https://a.b"), None)], at_ms: 0 });
        assert_eq!(q.lines, vec![format!("- image: {}", env.display()), "- link: https://a.b".to_string()]);
        assert!(!dataless(&env));
    }

    #[test]
    fn a_missing_file_still_goes_by_its_path() {
        let d = Dropped { items: vec![item(DropKind::Image, Some(PathBuf::from("/nowhere/gone.png")), None, None)], at_ms: 0 };
        let m = describe(&d);
        assert!(m.images.is_empty());
        assert_eq!(m.lines[0], "- image: /nowhere/gone.png (not attached)");
    }

    #[test]
    fn small_helpers() {
        assert_eq!(clock(83.4), "1:23");
        assert_eq!(clock(3723.0), "1:02:03");
        assert_eq!(human_size(512), "512 bytes");
        assert_eq!(human_size(2_000), "2 KB");
        assert_eq!(human_size(48_000_000), "48 MB");
        assert_eq!(human_size(1_250_000_000), "1.2 GB");
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(folder_summary(dir.path()).as_deref(), Some("empty"));
        std::fs::create_dir(dir.path().join("x")).unwrap();
        assert_eq!(folder_summary(dir.path()).as_deref(), Some("1 folder"));
    }

    /// `n` tiny PNGs, each a different colour so no two have the same bytes, in a fresh folder.
    fn tiny_images(dir: &Path, n: usize) -> Vec<(PathBuf, Vec<u8>)> {
        (0..n)
            .map(|i| {
                let p = dir.join(format!("{i}.png"));
                let img = image::RgbImage::from_pixel(4, 4, image::Rgb([i as u8 * 20, 255 - i as u8 * 20, 7]));
                let mut bytes = vec![];
                img.write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png).unwrap();
                std::fs::write(&p, &bytes).unwrap();
                (p, bytes)
            })
            .collect()
    }

    /// The image blocks the agent receives for a drop sent alone, after the wire's own bound, as raw bytes.
    fn embedded(m: &Message) -> (Vec<Vec<u8>>, serde_json::Value) {
        use base64::Engine as _;
        let mut wire = agent::protocol::message("drop", &m.alone(), &m.images, true, false).unwrap();
        agent::protocol::bound_wake_images(&mut wire);
        let blocks = wire["message"]["content"].as_array().unwrap().iter().filter(|b| b["type"] == "image");
        let bytes = blocks.map(|b| base64::engine::general_purpose::STANDARD.decode(b["source"]["data"].as_str().unwrap()).unwrap()).collect();
        (bytes, wire["screenshot_overflow"].clone())
    }

    /// 14 Dec: the cap here was 6, so a seventh dropped image reached the agent only by its path. Seven tiny images
    /// are now all embedded, in the order they were dropped, and survive the wire's own bound.
    #[test]
    fn seven_images_are_all_embedded_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let files = tiny_images(dir.path(), 7);
        let items = files.iter().map(|(p, _)| item(DropKind::Image, Some(p.clone()), None, None)).collect();
        let m = describe(&Dropped { items, at_ms: 0 });
        let want: Vec<_> = files.iter().map(|(_, b)| b.clone()).collect();
        assert_eq!(m.images.iter().map(|a| a.bytes.clone()).collect::<Vec<_>>(), want);
        for (line, (p, _)) in m.lines.iter().zip(&files) {
            assert!(line.starts_with(&format!("- image: {} (attached, 4×4, ", p.display())), "{line}");
        }
        let (sent, overflow) = embedded(&m);
        assert_eq!(sent, want, "all seven reach the agent as images, in drop order");
        assert_eq!(overflow, serde_json::json!([]));
    }

    /// Past the cap the rest go by path, and the cap is the wire's own: nothing attached is cut again downstream.
    #[test]
    fn more_images_than_the_cap_go_by_path() {
        assert_eq!(MAX_IMAGES, agent::protocol::WAKE_IMAGES);
        let dir = tempfile::tempdir().unwrap();
        let files = tiny_images(dir.path(), MAX_IMAGES + 3);
        let items = files.iter().map(|(p, _)| item(DropKind::Image, Some(p.clone()), None, None)).collect();
        let m = describe(&Dropped { items, at_ms: 0 });
        let want: Vec<_> = files[..MAX_IMAGES].iter().map(|(_, b)| b.clone()).collect();
        assert_eq!(m.images.iter().map(|a| a.bytes.clone()).collect::<Vec<_>>(), want, "the first ones, in order");
        for (line, (p, _)) in m.lines[MAX_IMAGES..].iter().zip(&files[MAX_IMAGES..]) {
            assert!(line.starts_with(&format!("- image: {} (not attached, 4×4, ", p.display())), "{line}");
        }
        assert_eq!(m.label, format!("{} images", MAX_IMAGES + 3));
        let (sent, overflow) = embedded(&m);
        assert_eq!(sent, want);
        assert_eq!(overflow, serde_json::json!([]));
    }

    /// The same picture dropped twice is one image on the wire, so the repeat leaves the cap for a different one.
    #[test]
    fn a_repeated_image_takes_no_place_in_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let files = tiny_images(dir.path(), MAX_IMAGES);
        let again = dir.path().join("again.png");
        std::fs::write(&again, &files[0].1).unwrap();
        let mut items: Vec<_> = files.iter().map(|(p, _)| item(DropKind::Image, Some(p.clone()), None, None)).collect();
        items.insert(1, item(DropKind::Image, Some(again.clone()), None, None));
        let m = describe(&Dropped { items, at_ms: 0 });
        assert!(m.lines[1].starts_with(&format!("- image: {} (attached, the same image as above, 4×4, ", again.display())), "{}", m.lines[1]);
        let want: Vec<_> = files.iter().map(|(_, b)| b.clone()).collect();
        assert_eq!(embedded(&m).0, want, "every distinct image reaches the agent once");
    }

    /// A camera JPEG as stored: 300×100 with the sky (red) in the first 50 columns and orientation 6 ("turn 90°
    /// clockwise to view"), so the upright photo is 100×300 with the sky on top.
    fn turned_jpeg(dir: &Path) -> (PathBuf, Vec<u8>) {
        use image::ImageEncoder as _;
        let exif = b"MM\x00\x2a\x00\x00\x00\x08\x00\x01\x01\x12\x00\x03\x00\x00\x00\x01\x00\x06\x00\x00\x00\x00\x00\x00".to_vec();
        let image = image::RgbImage::from_fn(300, 100, |x, _| if x < 50 { image::Rgb([255, 0, 0]) } else { image::Rgb([255, 255, 255]) });
        let mut bytes = vec![];
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 95);
        encoder.set_exif_metadata(exif).unwrap();
        encoder.write_image(&image, 300, 100, image::ExtendedColorType::Rgb8).unwrap();
        let p = dir.join("IMG_0001.jpg");
        std::fs::write(&p, &bytes).unwrap();
        (p, bytes)
    }

    /// The attachment stands upright, as a viewer that ignores tags would show it, and carries no tag to turn it again.
    fn assert_upright(bytes: &[u8]) {
        use image::ImageDecoder as _;
        let mut decoder = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().unwrap().into_decoder().unwrap();
        assert_eq!(decoder.orientation().unwrap(), image::metadata::Orientation::NoTransforms, "no tag left to turn it twice");
        let i = image::DynamicImage::from_decoder(decoder).unwrap().to_rgb8();
        assert_eq!(i.dimensions(), (100, 300), "the upright sides");
        let (top, bottom) = (i.get_pixel(50, 5), i.get_pixel(50, 294));
        assert!(top[0] > 200 && top[1] < 80 && top[2] < 80, "sky on top: {top:?}");
        assert!(bottom.0.iter().all(|&c| c > 200), "ground below: {bottom:?}");
    }

    /// 14 Dec: a phone photo reached the agent sideways. `sips` kept orientation 6 in its PNG and the fit dropped it
    /// with the pixels still stored as shot; a dropped JPEG went the same way. Both arrive upright, the line gives the
    /// upright size, and the dropped file keeps its exact bytes.
    #[test]
    fn a_turned_jpeg_arrives_upright_and_the_file_is_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let (p, original) = turned_jpeg(dir.path());
        let m = describe(&Dropped { items: vec![item(DropKind::Image, Some(p.clone()), None, None)], at_ms: 0 });
        assert_eq!(m.images.len(), 1, "{:?}", m.lines);
        assert_upright(&m.images[0].bytes);
        assert!(m.lines[0].starts_with(&format!("- image: {} (attached, 100×300, ", p.display())), "{}", m.lines[0]);
        assert_eq!(std::fs::read(&p).unwrap(), original, "the original is only read");
    }

    /// The phone's HEIC (made here by `sips` from the turned JPEG, as the phone's camera stores it) arrives upright,
    /// and the original HEIC keeps its bytes.
    #[test]
    fn a_turned_heic_arrives_upright_and_the_file_is_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let (jpeg, _) = turned_jpeg(dir.path());
        let heic = dir.path().join("IMG_0001.heic");
        let made = run(std::process::Command::new("/usr/bin/sips").args(["-s", "format", "heic"]).arg(&jpeg).arg("--out").arg(&heic));
        assert!(made.is_some() && heic.exists(), "sips makes the HEIC fixture");
        let original = std::fs::read(&heic).unwrap();
        let attachment = image_attachment(&heic).expect("attached");
        assert_eq!(attachment.media_type, "image/png");
        assert_upright(&attachment.bytes);
        assert_eq!(std::fs::read(&heic).unwrap(), original, "the original is only read");
    }

    /// A photo past the context edge is turned and fitted once: upright, 2000 px on its upright long edge.
    #[test]
    fn a_large_turned_jpeg_is_fitted_upright() {
        use image::ImageEncoder as _;
        let dir = tempfile::tempdir().unwrap();
        let exif = b"MM\x00\x2a\x00\x00\x00\x08\x00\x01\x01\x12\x00\x03\x00\x00\x00\x01\x00\x06\x00\x00\x00\x00\x00\x00".to_vec();
        let image = image::RgbImage::from_fn(4032, 3024, |x, _| if x < 600 { image::Rgb([255, 0, 0]) } else { image::Rgb([255, 255, 255]) });
        let mut bytes = vec![];
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 90);
        encoder.set_exif_metadata(exif).unwrap();
        encoder.write_image(&image, 4032, 3024, image::ExtendedColorType::Rgb8).unwrap();
        let p = dir.path().join("big.jpg");
        std::fs::write(&p, &bytes).unwrap();
        let a = image_attachment(&p).expect("attached");
        let i = image::load_from_memory(&a.bytes).unwrap().to_rgb8();
        assert_eq!(i.dimensions(), (1500, 2000));
        let (top, bottom) = (i.get_pixel(750, 20), i.get_pixel(750, 1980));
        assert!(top[0] > 200 && top[1] < 80 && bottom.0.iter().all(|&c| c > 200), "sky on top: {top:?} {bottom:?}");
    }
}
