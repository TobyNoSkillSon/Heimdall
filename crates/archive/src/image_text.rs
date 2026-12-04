//! What an incoming image says and shows, so it can be found by words (bug note 2026-11-26T02-52-21: the user's photo of
//! two monitors could only be looked for by opening every image by eye).
//!
//! An image handed to Heimdall from outside (a drop, an attachment, a phone upload, a pasted image: everything the T3
//! journal stores from a thread) gets a row in `image_text` when it arrives (`arrived`). Screen frames never do: they
//! are the screen recording's, searched through their own timeline rows.
//! - OCR (Apple Vision, on-device, well under a second) runs right after arrival on one background-priority thread
//!   (`ocr_soon`), and any image left without it is caught up by `run_ocr`.
//! - A caption (a local vision model) never runs at arrival, so it never competes with speech: `run_captions` is a
//!   batch for the night pass or an idle moment, through the `Captioner` trait (`CommandCaptioner` runs a configured
//!   command; tests use a fake, so the default suite runs no model).
//! - `search` finds images by the words of their OCR text and caption.
//!
//! The text lives in its own table keyed by the image id (not extra columns on `images`, whose positional inserts in
//! the per-launch migration and fixtures would break), and every forget that removes an image row removes its text
//! (`forget.rs`); `search` only returns images whose row is still catalogued.
use crate::{records, store, wall_ns};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use std::path::{Path, PathBuf};

/// The migration: an additive table, created on open like every other archive table.
pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS image_text(id TEXT PRIMARY KEY, origin TEXT NOT NULL, arrived_wall_ns INTEGER NOT NULL, ocr TEXT, ocr_engine TEXT, ocr_wall_ns INTEGER, ocr_error TEXT, caption TEXT, caption_model TEXT, caption_wall_ns INTEGER, caption_error TEXT, caption_tries INTEGER NOT NULL DEFAULT 0) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS image_text_ocr_todo ON image_text(arrived_wall_ns) WHERE ocr_wall_ns IS NULL;
CREATE INDEX IF NOT EXISTS image_text_caption_todo ON image_text(arrived_wall_ns) WHERE caption_wall_ns IS NULL;
";
/// Longest OCR text or caption kept (a page of a document; a screenshot of code can be longer and is cut).
pub const MAX_TEXT: usize = 8192;
/// A caption that failed this often is left (its last error stays in `caption_error`).
pub const CAPTION_TRIES: i64 = 3;

/// Reads the text in an image.
pub trait Ocr: Send + Sync {
    fn engine(&self) -> String;
    fn read(&self, bytes: &[u8], mime: &str) -> Result<String>;
}
/// Describes an image in a sentence or two.
pub trait Captioner {
    fn model(&self) -> String;
    fn caption(&self, bytes: &[u8], mime: &str) -> Result<String>;
}

fn clean(text: &str) -> String {
    let t = text.trim();
    if t.len() <= MAX_TEXT {
        return t.to_owned();
    }
    let mut end = MAX_TEXT;
    while !t.is_char_boundary(end) {
        end -= 1;
    }
    t[..end].to_owned()
}

/// Inside a writer job: the image `id` (already catalogued) came from outside; `origin` names how ("t3" for a thread's
/// attachment or pasted image). A second arrival keeps the first row.
pub fn arrived_on(db: &Connection, id: &str, origin: &str) -> Result<()> {
    db.execute(
        "INSERT OR IGNORE INTO main.image_text(id,origin,arrived_wall_ns) SELECT id,?2,?3 FROM main.images WHERE id=?1",
        params![id, origin, wall_ns() as i64],
    )?;
    Ok(())
}
/// Ids still waiting for OCR, oldest first.
pub fn ocr_todo(db: &Connection, limit: usize) -> Result<Vec<String>> {
    let mut s = db.prepare_cached("SELECT t.id FROM main.image_text t INDEXED BY image_text_ocr_todo JOIN main.images i ON i.id=t.id WHERE t.ocr_wall_ns IS NULL ORDER BY t.arrived_wall_ns LIMIT ?1")?;
    let ids = s.query_map([limit as i64], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    Ok(ids)
}
/// Ids still waiting for a caption, oldest first, without those that failed `CAPTION_TRIES` times.
pub fn caption_todo(db: &Connection, limit: usize) -> Result<Vec<String>> {
    let mut s = db.prepare_cached("SELECT t.id FROM main.image_text t INDEXED BY image_text_caption_todo JOIN main.images i ON i.id=t.id WHERE t.caption_wall_ns IS NULL AND t.caption_tries<?2 ORDER BY t.arrived_wall_ns LIMIT ?1")?;
    let ids = s.query_map(params![limit as i64, CAPTION_TRIES], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    Ok(ids)
}
/// Inside a writer job: the OCR result. An error is kept and counts as done (OCR is deterministic: retrying gives the
/// same answer); an image with no text gets an empty string.
pub fn ocr_on(db: &Connection, id: &str, engine: &str, result: &Result<String, String>) -> Result<()> {
    let (text, error) = match result {
        Ok(t) => (Some(clean(t)), None),
        Err(e) => (None, Some(e.clone())),
    };
    db.execute("UPDATE main.image_text SET ocr=?2,ocr_engine=?3,ocr_wall_ns=?4,ocr_error=?5 WHERE id=?1", params![id, text, engine, wall_ns() as i64, error])?;
    Ok(())
}
/// Inside a writer job: the caption, or a failed try (tried again next batch, up to `CAPTION_TRIES`).
pub fn caption_on(db: &Connection, id: &str, model: &str, result: &Result<String, String>) -> Result<()> {
    match result {
        Ok(c) => db.execute("UPDATE main.image_text SET caption=?2,caption_model=?3,caption_wall_ns=?4,caption_error=NULL,caption_tries=caption_tries+1 WHERE id=?1", params![id, clean(c), model, wall_ns() as i64])?,
        Err(e) => db.execute("UPDATE main.image_text SET caption_error=?2,caption_tries=caption_tries+1 WHERE id=?1", params![id, e])?,
    };
    Ok(())
}

/// What one batch did.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct Batch {
    pub done: usize,
    pub failed: usize,
    /// Images still waiting after the batch (stopped early, or more than its limit).
    pub left: usize,
}

fn bytes_of(root: &Path, id: &str) -> Result<Option<(String, Vec<u8>)>> {
    let db = store::read_index(root)?;
    let _reader = crate::compact::reader_lock(root)?;
    match records::image_bytes(&db, root, id) {
        Ok(b) => Ok(Some(b)),
        // Forgotten or gone since the list was read: nothing to read.
        Err(_) if !db.query_row("SELECT EXISTS(SELECT 1 FROM main.images WHERE id=?1)", [id], |r| r.get::<_, bool>(0))? => Ok(None),
        Err(e) => Err(e),
    }
}

/// OCR for up to `limit` waiting images.
pub fn run_ocr(root: &Path, ocr: &dyn Ocr, limit: usize) -> Result<Batch> {
    let queue = crate::live::Queue::shared(root)?;
    let todo = ocr_todo(&store::read_index(root)?, limit)?;
    let mut out = Batch::default();
    let engine = ocr.engine();
    for id in &todo {
        // Night 1127 review: an image whose bytes cannot be read is a failed try kept on its row, not an error that
        // ends every later batch on the same oldest image.
        let result = match bytes_of(root, id) {
            Ok(Some((mime, bytes))) => ocr.read(&bytes, &mime).map_err(|e| format!("{e:#}")),
            Ok(None) => continue,
            Err(e) => Err(format!("image unreadable: {e:#}")),
        };
        if result.is_ok() { out.done += 1 } else { out.failed += 1 }
        let (id, engine) = (id.clone(), engine.clone());
        queue.write(move |db| ocr_on(db, &id, &engine, &result))?;
    }
    out.left = ocr_todo(&store::read_index(root)?, usize::MAX >> 1)?.len();
    Ok(out)
}

/// Captions for up to `limit` waiting images, one at a time; `go_on` is asked before each (the night pass's window,
/// speech starting, the GPU lock) and a `false` ends the batch where it is.
pub fn run_captions(root: &Path, captioner: &dyn Captioner, limit: usize, go_on: &mut dyn FnMut() -> bool) -> Result<Batch> {
    let queue = crate::live::Queue::shared(root)?;
    let todo = caption_todo(&store::read_index(root)?, limit)?;
    let mut out = Batch::default();
    let model = captioner.model();
    for id in &todo {
        if !go_on() {
            break;
        }
        let result = match bytes_of(root, id) {
            Ok(Some((mime, bytes))) => captioner.caption(&bytes, &mime).map_err(|e| format!("{e:#}")),
            Ok(None) => continue,
            Err(e) => Err(format!("image unreadable: {e:#}")),
        };
        if result.is_ok() { out.done += 1 } else { out.failed += 1 }
        let (id, model) = (id.clone(), model.clone());
        queue.write(move |db| caption_on(db, &id, &model, &result))?;
    }
    out.left = caption_todo(&store::read_index(root)?, usize::MAX >> 1)?.len();
    Ok(out)
}

/// The OCR thread of this process: one, at background priority, started on the first arrival; each poke drains the
/// waiting images of that archive. An OCR failure is kept on the image, never retried in a loop.
pub fn ocr_soon(root: &Path, ocr: std::sync::Arc<dyn Ocr>) {
    use std::sync::{Mutex, OnceLock, mpsc};
    static TX: OnceLock<Mutex<mpsc::Sender<(PathBuf, std::sync::Arc<dyn Ocr>)>>> = OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<(PathBuf, std::sync::Arc<dyn Ocr>)>();
        let _ = std::thread::Builder::new().name("image-ocr".into()).spawn(move || {
            #[cfg(target_os = "macos")]
            unsafe {
                // PRIO_DARWIN_THREAD / PRIO_DARWIN_BG: low CPU and I/O priority for this thread only.
                libc::setpriority(3, 0, 0x1000);
            }
            while let Ok((root, ocr)) = rx.recv() {
                loop {
                    match run_ocr(&root, ocr.as_ref(), 8) {
                        Ok(b) if b.left > 0 && b.done + b.failed > 0 => continue,
                        Ok(_) => break,
                        Err(e) => {
                            eprintln!("image text: OCR batch failed: {e:#}");
                            break;
                        }
                    }
                }
            }
        });
        Mutex::new(tx)
    });
    let _ = tx.lock().unwrap().send((root.to_path_buf(), ocr));
}

/// One image found by its words.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Hit {
    pub id: String,
    pub mime: String,
    pub origin: String,
    pub arrived_wall_ns: u64,
    pub caption: Option<String>,
    pub ocr: Option<String>,
    /// How many of the asked words the image's text holds.
    pub matched: usize,
}

/// Lower case with Polish and other Latin diacritics folded, so "ł" finds "l" and "MSI" finds "msi".
pub fn fold(s: &str) -> String {
    s.chars()
        .flat_map(|c| c.to_lowercase())
        .map(|c| match c {
            'ą' | 'à' | 'á' | 'â' | 'ä' | 'ã' | 'å' => 'a',
            'ć' | 'č' | 'ç' => 'c',
            'ę' | 'è' | 'é' | 'ê' | 'ë' | 'ě' => 'e',
            'ł' => 'l',
            'ń' | 'ñ' | 'ň' => 'n',
            'ó' | 'ò' | 'ô' | 'ö' | 'õ' | 'ø' => 'o',
            'ś' | 'š' | 'ß' => 's',
            'ź' | 'ż' | 'ž' => 'z',
            'ì' | 'í' | 'î' | 'ï' => 'i',
            'ù' | 'ú' | 'û' | 'ü' | 'ů' => 'u',
            'ý' | 'ÿ' => 'y',
            other => other,
        })
        .collect()
}

/// How a search matches.
pub enum Match<'a> {
    /// The whole phrase, as the timeline's literal `query` does.
    Phrase(&'a str),
    /// Any of these words (a meaning search's words): the images holding more of them first.
    Words(&'a [String]),
}

/// Images whose OCR text or caption match, best first then newest, within `[start, end]` arrival wall ns when given.
/// Only images still catalogued (a forgotten one has no row, so no hit).
pub fn search(db: &Connection, m: Match, start: Option<u64>, end: Option<u64>, limit: usize) -> Result<Vec<Hit>> {
    ensure!(limit <= 100, "image search limit");
    let (phrase, words): (Option<String>, Vec<String>) = match m {
        Match::Phrase(p) => (Some(fold(p.trim())).filter(|p| !p.is_empty()), vec![]),
        Match::Words(w) => (None, w.iter().map(|w| fold(w)).filter(|w| !w.is_empty()).collect()),
    };
    if phrase.is_none() && words.is_empty() {
        return Ok(vec![]);
    }
    let mut s = db.prepare_cached("SELECT t.id,i.mime,t.origin,t.arrived_wall_ns,t.caption,t.ocr FROM main.image_text t JOIN main.images i ON i.id=t.id WHERE (t.caption IS NOT NULL OR t.ocr IS NOT NULL) AND t.arrived_wall_ns>=?1 AND t.arrived_wall_ns<=?2")?;
    let rows = s.query_map(params![start.unwrap_or(0) as i64, end.map_or(i64::MAX, |e| e.min(i64::MAX as u64) as i64)], |r| {
        Ok(Hit { id: r.get(0)?, mime: r.get(1)?, origin: r.get(2)?, arrived_wall_ns: r.get::<_, i64>(3)? as u64, caption: r.get(4)?, ocr: r.get(5)?, matched: 0 })
    })?;
    let mut hits = vec![];
    for h in rows {
        let mut h = h?;
        // Whole words only (night 1127 review: "did" no longer matches inside "candidate").
        let text = fold(&format!("{}\n{}", h.caption.as_deref().unwrap_or(""), h.ocr.as_deref().unwrap_or("")));
        let text = format!(" {} ", word_run(&text));
        h.matched = match &phrase {
            Some(p) => usize::from(text.contains(&format!(" {} ", word_run(p)))),
            None => words.iter().filter(|w| { let w = word_run(w); !w.is_empty() && text.contains(&format!(" {w} ")) }).count(),
        };
        if h.matched > 0 {
            hits.push(h);
        }
    }
    hits.sort_by(|a, b| b.matched.cmp(&a.matched).then(b.arrived_wall_ns.cmp(&a.arrived_wall_ns)).then(a.id.cmp(&b.id)));
    hits.truncate(limit);
    Ok(hits)
}
/// The words of folded text, joined by single spaces (punctuation and line breaks are word breaks).
fn word_run(text: &str) -> String {
    text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
}
/// One image's stored text (the `image-text show` command and tests).
pub fn get(db: &Connection, id: &str) -> Result<Option<Hit>> {
    Ok(db
        .query_row("SELECT t.id,i.mime,t.origin,t.arrived_wall_ns,t.caption,t.ocr FROM main.image_text t JOIN main.images i ON i.id=t.id WHERE t.id=?1", [id], |r| {
            Ok(Hit { id: r.get(0)?, mime: r.get(1)?, origin: r.get(2)?, arrived_wall_ns: r.get::<_, i64>(3)? as u64, caption: r.get(4)?, ocr: r.get(5)?, matched: 0 })
        })
        .optional()?)
}

/// A captioner that runs a command with the image's path as its last argument and takes its standard output, trimmed,
/// as the caption (the night pass points it at a local vision model, e.g. through Arsenal). A non-zero exit or an
/// empty answer is a failed try. The image is written to a private temporary file that is removed afterwards.
pub struct CommandCaptioner {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Recorded with each caption.
    pub model: String,
    pub timeout: std::time::Duration,
}
impl Captioner for CommandCaptioner {
    fn model(&self) -> String {
        self.model.clone()
    }
    fn caption(&self, bytes: &[u8], mime: &str) -> Result<String> {
        let ext = match mime { "image/jpeg" => "jpg", "image/webp" => "webp", _ => "png" };
        let file = tempfile::Builder::new().prefix("heimdall-caption-").suffix(&format!(".{ext}")).tempfile()?;
        std::fs::write(file.path(), bytes)?;
        let mut child = std::process::Command::new(&self.program)
            .args(&self.args)
            .arg(file.path())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .with_context(|| format!("captioner {}", self.program.display()))?;
        let started = std::time::Instant::now();
        loop {
            if child.try_wait()?.is_some() {
                break;
            }
            if started.elapsed() > self.timeout {
                let _ = child.kill();
                let _ = child.wait();
                anyhow::bail!("captioner timed out after {:?}", self.timeout);
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let out = child.wait_with_output()?;
        ensure!(out.status.success(), "captioner failed ({}): {}", out.status, String::from_utf8_lossy(&out.stderr).trim());
        let caption = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        ensure!(!caption.is_empty(), "captioner said nothing");
        Ok(caption)
    }
}

/// Apple Vision's text recognition (accurate level, language correction, languages detected), on this Mac only.
#[cfg(target_os = "macos")]
pub struct VisionOcr;
#[cfg(target_os = "macos")]
impl Ocr for VisionOcr {
    fn engine(&self) -> String {
        "apple-vision-accurate".into()
    }
    fn read(&self, bytes: &[u8], _mime: &str) -> Result<String> {
        use objc2::AllocAnyThread;
        use objc2_foundation::{NSArray, NSData, NSDictionary};
        use objc2_vision::{VNImageRequestHandler, VNRecognizeTextRequest, VNRequest, VNRequestTextRecognitionLevel};
        objc2::rc::autoreleasepool(|_| {
            let request = VNRecognizeTextRequest::new();
            request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
            request.setUsesLanguageCorrection(true);
            request.setAutomaticallyDetectsLanguage(true);
            let data = NSData::with_bytes(bytes);
            let handler = VNImageRequestHandler::initWithData_options(VNImageRequestHandler::alloc(), &data, &NSDictionary::new());
            let as_request: &VNRequest = &request;
            handler.performRequests_error(&NSArray::from_slice(&[as_request])).map_err(|e| anyhow::anyhow!("Vision: {e}"))?;
            let mut lines = vec![];
            for observation in request.results().into_iter().flatten() {
                if let Some(best) = observation.topCandidates(1).iter().next() {
                    lines.push(best.string().to_string());
                }
            }
            Ok(lines.join("\n"))
        })
    }
}
/// The platform's OCR, if it has one.
pub fn platform_ocr() -> Option<std::sync::Arc<dyn Ocr>> {
    #[cfg(target_os = "macos")]
    {
        Some(std::sync::Arc::new(VisionOcr))
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}
