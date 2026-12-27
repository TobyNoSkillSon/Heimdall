//! What the viewer's drag handle and copy button hand to another app (Toby 2 Nov: "something at the top that I can
//! drag into a chat, which copies the entire file, so I can send the report to someone else"; 21 Nov: "All of the
//! reports should have everything in it, and when they click the copy button on the report island, then it should be
//! just copied and be able to send to someone"). Any file goes as it is; an HTML page goes as ONE self-contained copy
//! that opens on someone else's machine with nothing failing to load. The copy is named after the report (its title,
//! else its file name), sits alone in its own folder under `Paths::shares()`, and is swept a day later (a chat or mail
//! app may read a pasted file long after the paste).
//!
//! How a page is made whole:
//! - Markup loads (`src`, `srcset`, stylesheets, icons, preloads, posters, `<object data>`, `style` attributes and
//!   blocks, CSS `url()` and `@import`, `<a download>`) become `data:` URIs in place; stylesheets and nested pages are
//!   inlined recursively, module scripts with their imports rewritten.
//! - What scripts load (`fetch`, `XMLHttpRequest`, `img.src = …`, `new Audio(…)`, `innerHTML`, `setAttribute`, lazy
//!   `data-src`, files named in a fetched JSON or CSV, `'clips/' + id + '.m4a'` built from a folder) is found by reading
//!   the scripts' string literals, and goes into a map of `data:` URIs with a small shim run before the page's own
//!   scripts that answers those loads from the map. A `fetch` gets a real `Response`, so JSON and CSV work from disk in
//!   Safari and Chrome alike (Chrome refuses `fetch` of `file://` even on the original page).
//!
//! Bounds: only what the viewer itself may read (`scope`: the page's folder, or the Vault for a Vault page) is carried,
//! so the copy holds what Toby saw and nothing from elsewhere on the Mac. Nothing hidden on the way is ever carried
//! (`.ssh/`, `.env`, any dot-folder: review 2 Nov), in the page's own folder or outside it. Each element takes only its own kind of file (an image only an image, a script only JavaScript), and a
//! script's literals only media, fonts, styles, scripts and data, so a page cannot smuggle a key or a document out.
//! A folder that is nobody's report (the home folder, the Vault, a folder directly in either, `~/Library`, an app's
//! data) is not bundled at all, and nothing named or holding a secret is ever carried (`share_bounds`, review 22 Nov
//! B4).
//!
//! The Vault is wide and the copy leaves the Mac (the viewer's offline rule, review 20 Nov S4, must not get a way out
//! through a copy): scripts, documents and data (JavaScript, JSON, CSV, text, PDF, pages) come from a report's own
//! folder and the sidecar folders beside it (`../data/`), from a folder that holds many reports only when they are
//! the page's own by name, and never through a symlink out of the page's folder; pictures, audio and video only from
//! the page's own project (`Projects/<name>`), so no other project's screenshot or recording rides out in a report;
//! only styles and fonts from the whole scope (the CVs' shared stylesheet). An absolute path a script only mentions
//! (a list of source files) is not carried.
//!
//! Size: one file above `MAX_ASSET`, or what no longer fits in `MAX_TOTAL` (smallest files first, so one big video
//! never pushes out the pictures), stays a reference to the original and is named in `Shared::Bundled::left_out`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::share_bounds::{self as bounds, Class};
use super::Paths;
pub use bounds::Places;

/// One carried file at most this big (raw bytes); bigger ones stay references (a 300 MB video is not one HTML).
pub const MAX_ASSET: u64 = 48 << 20;
/// All carried files together, as encoded in the copy: keeps the copy under about 100 MB, what Messages sends.
pub const MAX_TOTAL: u64 = 96 << 20;
/// How long a shared copy is kept.
pub const KEEP: Duration = Duration::from_secs(24 * 3600);
/// Nested pages, stylesheets, scripts and data inlined inside each other at most this deep.
const DEPTH: usize = 4;
/// Files taken from one folder a script builds names in (`'clips/' + id + '.m4a'`).
const DIR_FILES: usize = 200;
/// Files looked for among one document's script and data literals at most (review 22 Nov S11: a CSV has a candidate
/// in every cell, and each is a trip to the disk). Markup's own references are not counted.
pub const MAX_LOOKUPS: usize = 5000;
/// Marks the shim's file map in a copy (`left_local` reads it back).
const MAP_START: &str = "/*fi-share-map*/";
const MAP_END: &str = "/*fi-share-end*/";

impl Paths {
    /// Shared copies: the temp folder, or the lab's own folder in a lab run.
    pub fn shares() -> PathBuf {
        match std::env::var("FLOATING_ISLANDS_DIR") {
            Ok(d) if !d.is_empty() => Self::root().join("shares"),
            _ => std::env::temp_dir().join("FloatingIslands-shares"),
        }
    }
}

/// What a drag or copy hands over for `path`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shared {
    /// The file itself.
    AsIs(PathBuf),
    /// A self-contained copy of an HTML page: where it is, how many distinct local files went into it, and the files
    /// it still refers to because they were too big to carry.
    Bundled { path: PathBuf, inlined: usize, left_out: Vec<PathBuf> },
}

impl Shared {
    pub fn path(&self) -> &Path {
        match self {
            Shared::AsIs(p) => p,
            Shared::Bundled { path, .. } => path,
        }
    }
}

fn is_html(path: &Path) -> bool {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    matches!(ext.as_str(), "html" | "htm" | "xhtml")
}

/// An `.html` name that is a link to another kind of file, or to a secret-named one: handed over in no form, neither
/// as a file nor as its rendered text (bug note 2026-12-07T15-36-29: the copy button's text copy asks this first).
pub fn refuses(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file()) && is_html(path) && links_to_unshareable(path).unwrap_or(false)
}

fn links_to_unshareable(path: &Path) -> std::io::Result<bool> {
    let file = path.canonicalize()?;
    let name = PathBuf::from(file.file_name().unwrap_or_default());
    let linked_away = std::fs::symlink_metadata(path)?.file_type().is_symlink();
    Ok(linked_away && (!is_html(&file) || bounds::secret_named(&name, Class::Readable)))
}

/// The file to hand over for `path`, carrying only files inside the page's own folder; made in `dir` (normally
/// `Paths::shares()`). Copies older than `KEEP` are swept first. A file that is not an HTML page, or a page that
/// cannot be read as text, goes as it is; one that only wears the name (a link to some other kind of file, or to a
/// secret) is refused (`PermissionDenied`).
pub fn shareable(path: &Path, dir: &Path) -> std::io::Result<Shared> {
    shareable_with_deps_in(path, dir, None).map(|(s, _)| s)
}

/// `shareable`, carrying anything inside `scope` (what the viewer lets the page read; `None`: the page's folder).
pub fn shareable_in(path: &Path, dir: &Path, scope: Option<&Path>) -> std::io::Result<Shared> {
    shareable_with_deps_in(path, dir, scope).map(|(s, _)| s)
}

/// `shareable`, with every file the result was made from (the page first): `fingerprint` of them tells whether a copy
/// made earlier is still the page as it is now.
pub fn shareable_with_deps(path: &Path, dir: &Path) -> std::io::Result<(Shared, Vec<PathBuf>)> {
    shareable_with_deps_in(path, dir, None)
}

pub fn shareable_with_deps_in(path: &Path, dir: &Path, scope: Option<&Path>) -> std::io::Result<(Shared, Vec<PathBuf>)> {
    shareable_at(path, dir, scope, &Places::of_this_mac())
}

/// `shareable_with_deps_in`, measured from `places` (tests use folders of their own).
pub fn shareable_at(path: &Path, dir: &Path, scope: Option<&Path>, places: &Places) -> std::io::Result<(Shared, Vec<PathBuf>)> {
    let meta = std::fs::metadata(path)?;
    let as_is = || (Shared::AsIs(path.to_path_buf()), vec![path.to_path_buf()]);
    if !meta.is_file() || !is_html(path) {
        return Ok(as_is());
    }
    if links_to_unshareable(path)? {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "a page that links to another kind of file is not shared"));
    }
    let Ok(html) = std::fs::read_to_string(path) else { return Ok(as_is()) };
    // The page's own folder; one that cannot be resolved, or that is nobody's report (`share_bounds`), bundles nothing.
    let Some(own) = path.parent().and_then(|p| std::fs::canonicalize(if p.as_os_str().is_empty() { Path::new(".") } else { p }).ok()) else {
        return Ok(as_is());
    };
    let home = places.home.as_deref();
    // A wider scope only when it holds the page and is neither the root nor the home folder.
    let scope = scope
        .and_then(|s| s.canonicalize().ok())
        .filter(|s| own.starts_with(s) && s.parent().is_some() && !home.is_some_and(|h| bounds::same(s, h)))
        .unwrap_or_else(|| own.clone());
    let vault = if scope != own { Some(scope.as_path()) } else { places.vault.as_deref() };
    if bounds::bundles_nothing(&own, home, vault) {
        return Ok(as_is());
    }
    let page = Page { many: bounds::holds_many(&own, vault), stem: path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default() };
    // Pass 1: what the page would carry and how big each file is, reading only text it must look inside.
    let mut plan = Bundler::new(scope.clone(), own.clone(), page.clone(), None);
    plan.document(&html, &own, 0);
    let (allow, mut left_out) = plan.choose();
    // Pass 2: the copy.
    let mut b = Bundler::new(scope, own.clone(), page, Some(allow));
    b.deps.push(path.to_path_buf());
    let out = b.document(&html, &own, 0);
    left_out.extend(b.left_out.iter().cloned());
    let mut deps = b.deps;
    for p in &left_out {
        if !deps.contains(p) {
            deps.push(p.clone());
        }
    }
    sweep(dir, KEEP);
    let folder = fresh_folder(dir)?;
    let dest = folder.join(share_name(&html, path));
    std::fs::write(&dest, out)?;
    Ok((Shared::Bundled { path: dest, inlined: b.carried.len(), left_out: left_out.into_iter().collect() }, deps))
}

/// The copy's file name: the report's title, else its file name; a generic `index.html` or `report.html` without a
/// title takes its folder's name.
pub fn share_name(html: &str, path: &Path) -> String {
    // The page's own title: before its body and any SVG (whose `<title>` is a tooltip).
    let head = &html[..["<body", "<svg"].iter().filter_map(|t| find_ci(html, 0, t)).min().unwrap_or(html.len())];
    let title = find_ci(head, 0, "<title").and_then(|t| {
        let open = head[t..].find('>')? + t + 1;
        let close = find_ci(head, open, "</title")?;
        Some(decode_entities(&head[open..close]))
    });
    let clean = |s: &str| -> String {
        let s: String = s.chars().map(|c| if c.is_control() || matches!(c, '/' | '\\' | ':') { ' ' } else { c }).collect();
        let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
        let s = s.trim_matches(|c: char| c == '.' || c.is_whitespace());
        let mut name: String = s.chars().take(80).collect();
        while name.len() > 240 {
            name.pop();
        }
        name.trim_end().to_owned()
    };
    if let Some(t) = title.map(|t| clean(&t)).filter(|t| !t.is_empty()) {
        return format!("{t}.html");
    }
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
    if matches!(stem.as_str(), "index" | "report" | "page" | "main" | "view" | "out" | "output" | "") {
        if let Some(folder) = path.canonicalize().ok().and_then(|p| p.parent().and_then(|d| d.file_name()).map(|n| clean(&n.to_string_lossy()))) {
            if !folder.is_empty() {
                return format!("{folder}.html");
            }
        }
    }
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "page.html".into())
}

/// What a file is now (modification time and size; `None` once it is gone), to tell a copy made from it is current.
pub type Stamp = (PathBuf, Option<SystemTime>, Option<u64>);

pub fn fingerprint(paths: &[PathBuf]) -> Vec<Stamp> {
    paths
        .iter()
        .map(|p| {
            let m = std::fs::metadata(p).ok();
            (p.clone(), m.as_ref().and_then(|m| m.modified().ok()), m.map(|m| m.len()))
        })
        .collect()
}

/// A new folder of its own under `dir` (the copy keeps the page's name, so two shares never collide).
fn fresh_folder(dir: &Path) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let ms = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    for n in 0..1000 {
        let f = dir.join(format!("{ms}-{}-{n}", std::process::id()));
        match std::fs::create_dir(&f) {
            Ok(()) => return Ok(f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("no free share folder"))
}

/// Removes share folders in `dir` last changed more than `age` ago. Returns how many went.
pub fn sweep(dir: &Path, age: Duration) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    let now = SystemTime::now();
    let mut n = 0;
    for e in rd.flatten() {
        let Ok(m) = e.metadata() else { continue };
        let old = m.modified().ok().and_then(|t| now.duration_since(t).ok()).is_some_and(|d| d >= age);
        if old && m.is_dir() && std::fs::remove_dir_all(e.path()).is_ok() {
            n += 1;
        }
    }
    n
}

// MARK: Inlining

/// How a carried file is read before it is encoded.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum How {
    Plain,
    Css,
    Html,
    Script { module: bool },
    /// JSON or CSV a script reads: names of files inside it are carried too.
    Data { csv: bool },
}

#[derive(Default)]
struct Stat {
    size: u64,
    /// Bytes it takes in the copy, over all its uses (encoded again for each file it sits inside).
    cost: u64,
    prio: u8,
}

/// What decides a file's reach besides where it lies (`share_bounds`).
#[derive(Clone)]
struct Page {
    /// Its folder holds many things, not this report alone.
    many: bool,
    /// Its file name without the extension: its own sidecars start with it.
    stem: String,
}

/// A reference resolved on disk.
#[derive(Clone)]
struct Found {
    path: PathBuf,
    /// A symlink was followed to get there.
    linked: bool,
}

struct Bundler {
    page: Page,
    /// References resolved so far, the failed ones too, and text files found clean or holding a credential.
    found: HashMap<PathBuf, Option<Found>>,
    clean: HashMap<PathBuf, bool>,
    /// Trips to the disk for this document's script and data literals.
    lookups: usize,
    /// What may be carried at all (canonical), and the page's own folder inside it.
    scope: PathBuf,
    own: PathBuf,
    /// `None`: the planning pass (nothing big is read); `Some`: the files the copy carries.
    allow: Option<HashSet<PathBuf>>,
    stats: HashMap<PathBuf, Stat>,
    cache: HashMap<(PathBuf, How), String>,
    /// Files being inlined now (a stylesheet importing itself stops here).
    active: HashSet<PathBuf>,
    carried: BTreeSet<PathBuf>,
    left_out: BTreeSet<PathBuf>,
    deps: Vec<PathBuf>,
    /// The document being made: where its URLs resolve, and the shim's map (key → `data:` URI).
    doc_base: PathBuf,
    map: BTreeMap<String, String>,
}

/// What each kind of reference may load, by MIME type (an image element only an image, and so on).
fn allowed(kind: &str, mime: &str) -> bool {
    let image = mime.starts_with("image/");
    let media = mime.starts_with("video/") || mime.starts_with("audio/") || mime == "text/vtt";
    let font = mime.starts_with("font/");
    match kind {
        "img" | "image" | "feimage" | "input" | "poster" | "srcset" => image,
        "script" | "module" => mime == "text/javascript",
        "css" => mime == "text/css",
        "url" => image || font || mime == "text/css",
        "link" => image || font || mime == "text/css" || mime == "text/javascript" || mime == "application/json",
        "source" | "video" | "audio" | "track" => image || media,
        "embed" | "object" | "iframe" | "frame" => image || mime == "text/html" || mime == "application/pdf",
        // A link the page offers to save: anything it shows but another page.
        "download" => mime != "text/html" && mime != "application/octet-stream",
        _ => false,
    }
}

/// What a script's string literal may carry: media, fonts, styles, scripts and data; plain text only when the literal
/// is what a loader call reads (`fetch('notes.txt')`).
fn script_may_load(p: &Path, mime: &str, loader: bool) -> bool {
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    mime.starts_with("image/")
        || mime.starts_with("audio/")
        || mime.starts_with("video/")
        || mime.starts_with("font/")
        || matches!(mime, "text/css" | "text/javascript" | "application/json" | "text/vtt" | "application/wasm")
        || matches!(ext.as_str(), "csv" | "tsv" | "jsonl" | "geojson")
        || (loader && matches!(ext.as_str(), "txt" | "md" | "xml"))
}

/// Elements whose `src` is a file the page loads.
const SRC_TAGS: [&str; 10] = ["img", "script", "source", "video", "audio", "track", "embed", "input", "iframe", "frame"];

impl Bundler {
    fn new(scope: PathBuf, own: PathBuf, page: Page, allow: Option<HashSet<PathBuf>>) -> Bundler {
        Bundler {
            page,
            found: HashMap::new(),
            clean: HashMap::new(),
            lookups: 0,
            scope,
            own: own.clone(),
            allow,
            stats: HashMap::new(),
            cache: HashMap::new(),
            active: HashSet::new(),
            carried: BTreeSet::new(),
            left_out: BTreeSet::new(),
            deps: vec![],
            doc_base: own,
            map: BTreeMap::new(),
        }
    }

    fn planning(&self) -> bool {
        self.allow.is_none()
    }

    /// From the planning pass: the files to carry, smallest cost first (the page's own references before files taken
    /// from a folder), until `MAX_TOTAL`; and the ones left out.
    fn choose(&self) -> (HashSet<PathBuf>, BTreeSet<PathBuf>) {
        let mut all: Vec<(&PathBuf, &Stat)> = self.stats.iter().collect();
        let cost = |s: &Stat| s.cost;
        all.sort_by(|a, b| (a.1.prio, cost(a.1), a.0).cmp(&(b.1.prio, cost(b.1), b.0)));
        let (mut allow, mut left, mut total) = (HashSet::new(), BTreeSet::new(), 0u64);
        for (p, s) in all {
            if s.size <= MAX_ASSET && total + cost(s) <= MAX_TOTAL {
                total += cost(s);
                allow.insert(p.clone());
            } else {
                left.insert(p.clone());
            }
        }
        (allow, left)
    }

    /// A page made whole, with the shim and its map when its scripts load files. `base` is its folder.
    fn document(&mut self, html: &str, base: &Path, depth: usize) -> String {
        let saved_map = std::mem::take(&mut self.map);
        // Reading a script or data file also fills this document's map, so what was read for another is not reused.
        let saved_cache = std::mem::take(&mut self.cache);
        let saved_base = std::mem::replace(&mut self.doc_base, base.to_path_buf());
        let saved_lookups = std::mem::take(&mut self.lookups);
        let (out, at) = self.html(html, base, depth);
        let map = std::mem::replace(&mut self.map, saved_map);
        self.doc_base = saved_base;
        self.lookups = saved_lookups;
        self.cache = saved_cache;
        if map.is_empty() || self.planning() {
            return out;
        }
        let mut out = out;
        out.insert_str(at, &shim(&map));
        out
    }

    /// The page with every markup load inlined and its scripts' loads mapped, and where in the result the shim goes
    /// (after `<head>`, else `<html>`, else the doctype). `base` is the folder its relative URLs resolve in.
    fn html(&mut self, html: &str, base: &Path, depth: usize) -> (String, usize) {
        let mut base = base.to_path_buf();
        let mut edits: Vec<(usize, usize, String)> = vec![];
        let (mut head_at, mut html_at, mut doctype_at) = (None, None, None);
        let bytes = html.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] != b'<' {
                i += 1;
                continue;
            }
            if html[i..].starts_with("<!--") {
                i = html[i..].find("-->").map(|k| i + k + 3).unwrap_or(bytes.len());
                continue;
            }
            if at_ci(bytes, i, b"<!doctype") {
                i = html[i..].find('>').map(|k| i + k + 1).unwrap_or(bytes.len());
                doctype_at.get_or_insert(i);
                continue;
            }
            let Some(tag) = parse_tag(html, i) else {
                i += 1;
                continue;
            };
            let name = tag.name.to_ascii_lowercase();
            if name == "head" {
                head_at.get_or_insert(tag.end);
            } else if name == "html" {
                html_at.get_or_insert(tag.end);
            }
            let attr = |n: &str| tag.attrs.iter().find(|a| a.name.eq_ignore_ascii_case(n));
            if name == "base" {
                // A local base moves where relative URLs resolve; a remote one leaves them remote.
                if let Some(a) = attr("href") {
                    match local_ref(&a.value) {
                        // A folder (`sub/`) or a file in it (`sub/index.html`): relative URLs resolve in the folder.
                        Some(r) if !r.is_empty() => base = if r.ends_with('/') { base.join(r) } else { base.join(r).parent().map(Path::to_path_buf).unwrap_or(base) },
                        Some(_) => {}
                        None => {
                            self.map.clear();
                            return (html.to_owned(), 0);
                        }
                    }
                }
            }
            let script_type = attr("type").map(|t| t.value.trim().to_ascii_lowercase()).unwrap_or_default();
            let module = name == "script" && script_type == "module";
            for a in &tag.attrs {
                let an = a.name.to_ascii_lowercase();
                let new = match an.as_str() {
                    "src" if SRC_TAGS.contains(&name.as_str()) => self.file_uri(&a.value, &base, depth, if module { "module" } else { &name }),
                    "href" if name == "link" => {
                        let rel = attr("rel").map(|r| r.value.to_ascii_lowercase()).unwrap_or_default();
                        let loads = ["stylesheet", "icon", "preload", "apple-touch-icon", "modulepreload", "prefetch"].iter().any(|k| rel.split_whitespace().any(|w| w == *k));
                        let kind = if rel.contains("stylesheet") { "css" } else if rel.contains("modulepreload") { "module" } else { "link" };
                        if loads { self.file_uri(&a.value, &base, depth, kind) } else { None }
                    }
                    "href" if name == "a" && attr("download").is_some() => self.file_uri(&a.value, &base, depth, "download"),
                    "href" | "xlink:href" if name == "image" || name == "feimage" => self.file_uri(&a.value, &base, depth, &name),
                    "poster" if name == "video" => self.file_uri(&a.value, &base, depth, "poster"),
                    "data" if name == "object" => self.file_uri(&a.value, &base, depth, &name),
                    "srcset" | "imagesrcset" => self.srcset(&a.value, &base, depth),
                    "style" => {
                        // The attribute's own text (`&quot;` and the like) read as the CSS it stands for.
                        let raw = decode_entities(&a.value);
                        let css = self.css(&raw, &base, depth);
                        (css != raw).then_some(css)
                    }
                    // A handler's script (`onclick="play('clips/a.m4a')"`) and a lazy loader's `data-src`: mapped.
                    n if n.starts_with("on") => {
                        self.script_refs(&decode_entities(&a.value), true, depth);
                        None
                    }
                    n if n.starts_with("data-") => {
                        self.candidate(&a.value, false, false, depth);
                        None
                    }
                    _ => None,
                };
                if let Some(v) = new {
                    edits.push((a.start, a.end, format!("\"{}\"", v.replace('"', "&quot;"))));
                }
            }
            i = tag.end;
            // Raw text: a style block's CSS is inlined; a script's loads mapped (its imports inlined); a title's or a
            // text area's text is left alone.
            if ["style", "script", "title", "textarea", "xmp"].contains(&name.as_str()) && !tag.self_closing {
                let close = format!("</{name}");
                let end = find_ci(html, i, &close).unwrap_or(bytes.len());
                let body = &html[i..end];
                let new = match name.as_str() {
                    "style" => self.css(body, &base, depth),
                    "script" if is_js_type(&script_type) => self.js(body, &base.clone(), module, depth),
                    "script" => {
                        // JSON, a template or a shader: names of files in it are mapped, its text stays.
                        self.script_refs(body, false, depth);
                        body.to_owned()
                    }
                    _ => body.to_owned(),
                };
                if new != body {
                    edits.push((i, end, new));
                }
                i = end;
            }
        }
        let at_in = head_at.or(html_at).or(doctype_at).unwrap_or(0);
        // Where `at_in` lands once the edits before it are made.
        let shift: isize = edits.iter().filter(|e| e.1 <= at_in).map(|e| e.2.len() as isize - (e.1 - e.0) as isize).sum();
        (splice(html, edits), (at_in as isize + shift) as usize)
    }

    /// `url(…)` and `@import` in a stylesheet, inlined.
    fn css(&mut self, css: &str, base: &Path, depth: usize) -> String {
        let mut edits: Vec<(usize, usize, String)> = vec![];
        for r in css_urls(css) {
            if let Some(uri) = self.file_uri(&r.value, base, depth, if r.import { "css" } else { "url" }) {
                edits.push((r.start, r.end, format!("url({uri})")));
            }
        }
        splice(css, edits)
    }

    fn srcset(&mut self, v: &str, base: &Path, depth: usize) -> Option<String> {
        // A `data:` candidate has commas of its own: such a set is left as it is.
        if v.contains("data:") {
            return None;
        }
        let mut changed = false;
        let parts: Vec<String> = v
            .split(',')
            .map(|c| {
                let c = c.trim();
                let (url, rest) = c.split_once(char::is_whitespace).unwrap_or((c, ""));
                match self.file_uri(url, base, depth, "srcset") {
                    Some(u) => {
                        changed = true;
                        if rest.is_empty() { u } else { format!("{u} {}", rest.trim()) }
                    }
                    None => c.to_owned(),
                }
            })
            .collect();
        changed.then(|| parts.join(", "))
    }

    /// A script: its string literals' files mapped for the shim, its imports (static ones in a module, `import()`
    /// anywhere) inlined as `data:` modules resolved in `own_dir` (the script's own folder).
    fn js(&mut self, text: &str, own_dir: &Path, module: bool, depth: usize) -> String {
        let mut edits = vec![];
        for l in js_strings(text, true) {
            let before = text[..l.start].trim_end();
            let after = text[l.end..].trim_start();
            let dynamic = before.ends_with("import(") || before.strip_suffix('(').is_some_and(|b| b.trim_end().ends_with("import"));
            let stat = module && !l.template && ["from", "import", "export"].iter().any(|w| ends_with_word(before, w));
            if (dynamic || stat) && !l.template {
                let spec = l.value.trim();
                let pathish = spec.starts_with("./") || spec.starts_with("../") || spec.starts_with('/') || strip_prefix_ci(spec, "file://").is_some();
                if pathish {
                    if let Some(uri) = self.file_uri(spec, own_dir, depth, "module") {
                        edits.push((l.start, l.end, format!("\"{uri}\"")));
                    }
                }
                continue;
            }
            self.candidate(&l.value, loader_call(before), l.template || after.starts_with('+'), depth);
        }
        splice(text, edits)
    }

    /// Names of files in a script or a handler (`code`), or in JSON or a template, mapped for the shim.
    fn script_refs(&mut self, text: &str, code: bool, depth: usize) {
        for l in js_strings(text, code) {
            let before = text[..l.start].trim_end();
            let after = text[l.end..].trim_start();
            self.candidate(&l.value, code && loader_call(before), l.template || after.starts_with('+'), depth);
        }
    }

    /// One name a script may load, resolved as the page resolves it, mapped when it is a file the page may carry. A
    /// folder a script builds names in (`'clips/' + id`) brings its media and data files.
    fn candidate(&mut self, raw: &str, loader: bool, prefix: bool, depth: usize) {
        // Markup a script writes (`el.innerHTML = '<img src="a.png">'`): the names in it.
        if raw.contains('<') {
            if raw.len() <= 256 << 10 {
                for (_, v) in snippet_refs(raw) {
                    self.candidate(&v, false, false, depth);
                }
            }
            return;
        }
        if raw.len() > 1024 || raw.contains(['\n', '>', '{', '}']) {
            return;
        }
        // Neither a folder nor a name with a dot (most of a CSV's cells): nothing to work out.
        if !raw.contains(['.', '/']) {
            return;
        }
        let Some(rel) = local_ref(raw) else { return };
        if rel.is_empty() {
            return;
        }
        if rel.ends_with('/') {
            if prefix {
                self.folder(raw, &rel, depth);
            }
            return;
        }
        // Something with a file's extension.
        let last = rel.rsplit('/').next().unwrap_or("");
        if !last.rsplit_once('.').is_some_and(|(s, e)| !s.is_empty() && (1..=6).contains(&e.len()) && e.chars().all(|c| c.is_ascii_alphanumeric())) {
            return;
        }
        // A kind a script may load by the name alone (`3.14`, `v0.1.11` and `example.com` are none), before any trip
        // to the disk.
        let named = Path::new(&rel);
        if !script_may_load(named, mime_of(named), loader) {
            return;
        }
        let Some(key) = vkey(raw) else { return };
        if self.map.contains_key(&key) {
            return;
        }
        let base = self.doc_base.clone();
        if !self.found.contains_key(&joined(&rel, &base)) {
            if self.lookups >= MAX_LOOKUPS {
                return;
            }
            self.lookups += 1;
        }
        let Some(found) = self.resolve(&rel, &base) else { return };
        let p = found.path.clone();
        let mime = mime_of(&p);
        if !script_may_load(&p, mime, loader) || !self.may_carry(&found, mime) {
            return;
        }
        // An absolute path outside the page's folder that a script only mentions is a label, not a load.
        if !loader && rel.starts_with('/') && !p.starts_with(&self.own) {
            return;
        }
        if let Some(uri) = self.carry(&p, script_how(&p, mime), depth, 0) {
            self.map.insert(key, uri);
        }
    }

    /// The media and data files directly in a subfolder of the page's own folder that a script builds names in. Never
    /// the page's folder itself (`'./' + name`): reports share folders, and their neighbours' files would go along.
    fn folder(&mut self, raw: &str, rel: &str, depth: usize) {
        let base = self.doc_base.clone();
        if self.lookups >= MAX_LOOKUPS {
            return;
        }
        self.lookups += 1;
        let Some(dir) = joined(rel, &base).canonicalize().ok() else { return };
        if !dir.is_dir() || dir == self.own || !dir.starts_with(&self.own) || !self.permitted(&dir.join("x")) {
            return;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { return };
        let mut names: Vec<String> = rd.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_file())).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        let raw = raw.split(['?', '#']).next().unwrap_or(raw);
        for n in names.into_iter().filter(|n| !n.starts_with('.')).take(DIR_FILES) {
            let p = dir.join(&n);
            let mime = mime_of(&p);
            if !(mime.starts_with("image/") || mime.starts_with("audio/") || mime.starts_with("video/") || mime == "application/json") {
                continue;
            }
            let Some(key) = vkey(&format!("{raw}{}", n.replace('%', "%25"))) else { continue };
            if self.map.contains_key(&key) || !self.may_carry(&Found { path: p.clone(), linked: false }, mime) {
                continue;
            }
            if let Some(uri) = self.carry(&p, How::Plain, depth, 1) {
                self.map.insert(key, uri);
            }
        }
    }

    /// The file a reference names, if the copy may look at it: inside the scope, nothing hidden on the way. A name
    /// is looked up once, also one that is not there.
    fn resolve(&mut self, rel: &str, base: &Path) -> Option<Found> {
        let asked = joined(rel, base);
        if let Some(known) = self.found.get(&asked) {
            return known.clone();
        }
        let found = asked.canonicalize().ok().filter(|p| self.permitted(p)).map(|p| {
            // As written, `.` and `..` resolved, it would be there already (the disk's case aside).
            let linked = normalize(&asked.to_string_lossy()).to_lowercase() != p.to_string_lossy().to_lowercase();
            Found { path: p, linked }
        });
        self.found.insert(asked, found.clone());
        found
    }

    /// Whether the copy may carry `f`: where it lies, what it is called and, for text, what it holds (`share_bounds`).
    fn may_carry(&mut self, f: &Found, mime: &str) -> bool {
        let p = &f.path;
        let class = Class::of(mime);
        let Ok(inside) = p.strip_prefix(&self.own).or_else(|_| p.strip_prefix(&self.scope)) else { return false };
        if bounds::secret_named(inside, class) || !self.reaches(f, mime) {
            return false;
        }
        // An app's data folder further down.
        let top = if p.starts_with(&self.own) { self.own.clone() } else { self.scope.clone() };
        if p.ancestors().skip(1).take_while(|a| a.starts_with(&top)).any(bounds::app_data) {
            return false;
        }
        if class != Class::Readable || matches!(mime, "application/pdf" | "application/wasm") {
            return true;
        }
        if let Some(clean) = self.clean.get(p) {
            return *clean;
        }
        let small = std::fs::metadata(p).is_ok_and(|m| m.len() <= MAX_ASSET);
        let clean = !small || std::fs::read(p).is_ok_and(|b| !bounds::holds_credential(&String::from_utf8_lossy(&b)));
        self.clean.insert(p.clone(), clean);
        clean
    }

    fn permitted(&self, p: &Path) -> bool {
        let names = |inside: &Path| inside.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>();
        // Nothing hidden on the way, in the page's own folder or outside it (review 2 Nov: `.ssh/`, `.env`).
        if let Ok(inside) = p.strip_prefix(&self.own).or_else(|_| p.strip_prefix(&self.scope)) {
            names(inside).iter().all(|c| !c.starts_with('.'))
        } else {
            false
        }
    }

    /// Whether a file of this type may come from where it is. Fonts and styles: the whole scope. Pictures and media:
    /// the page's folder and its project (the first two folders into the scope). Scripts, data and documents: a
    /// report's own folder; where that holds many things, only the page's own by name (a page it shows in a frame
    /// aside); and the sidecar folders beside a report, three folders or more into the scope, through no symlink.
    fn reaches(&self, f: &Found, mime: &str) -> bool {
        let p = &f.path;
        let into = |dir: &Path| dir.strip_prefix(&self.scope).map(|r| r.components().count()).unwrap_or(0);
        match Class::of(mime) {
            Class::Look => true,
            Class::Media => {
                if p.starts_with(&self.own) {
                    return true;
                }
                let project = self.own.strip_prefix(&self.scope).ok().filter(|r| r.components().count() >= 2).map(|r| self.scope.join(r.components().take(2).collect::<PathBuf>()));
                project.is_some_and(|project| p.starts_with(project))
            }
            Class::Readable => {
                if let Ok(inside) = p.strip_prefix(&self.own) {
                    return !self.page.many || mime == "text/html" || bounds::pages_own(inside, &self.page.stem, mime);
                }
                if f.linked || self.page.many {
                    return false;
                }
                self.own.parent().filter(|beside| into(beside) >= 3).is_some_and(|beside| p.strip_prefix(beside).is_ok_and(bounds::sidecar_folder))
            }
        }
    }

    /// A `data:` URI for a local markup reference the page may carry, its own loads inlined when it is a stylesheet,
    /// a page or a module; `None` leaves the reference as it is.
    fn file_uri(&mut self, raw: &str, base: &Path, depth: usize, kind: &str) -> Option<String> {
        let rel = local_ref(raw)?;
        if rel.is_empty() {
            return None;
        }
        let found = self.resolve(&rel, base)?;
        let mime = mime_of(&found.path);
        if !allowed(kind, mime) || !self.may_carry(&found, mime) {
            return None;
        }
        let p = found.path;
        let how = match mime {
            "text/css" => How::Css,
            "text/html" if kind != "link" && kind != "download" => How::Html,
            "text/javascript" if kind == "script" || kind == "module" => How::Script { module: kind == "module" },
            _ => How::Plain,
        };
        let uri = self.carry(&p, how, depth, 0)?;
        // An SVG sprite keeps its fragment (`icons.svg#play`).
        let frag = raw.split_once('#').map(|(_, f)| f).filter(|f| mime == "image/svg+xml" && !f.is_empty());
        Some(match frag {
            Some(f) => format!("{uri}#{f}"),
            None => uri,
        })
    }

    /// `p` as a `data:` URI, read as `how` says; in the planning pass, only its size noted (text it must look inside
    /// is read, for the files it names in turn).
    fn carry(&mut self, p: &Path, how: How, depth: usize, prio: u8) -> Option<String> {
        let meta = std::fs::metadata(p).ok()?;
        if !meta.is_file() || self.active.contains(p) {
            return None;
        }
        let mime = mime_of(p);
        let looks_inside = depth < DEPTH && how != How::Plain;
        if self.planning() {
            let encoded = (0..=depth).fold(meta.len(), |n, _| n.div_ceil(3).saturating_mul(4).saturating_add(64));
            let s = self.stats.entry(p.to_path_buf()).or_insert(Stat { size: meta.len(), cost: 0, prio });
            s.cost = s.cost.saturating_add(encoded);
            s.prio = s.prio.min(prio);
            // On every use: the first may have been a plain one (a preload of the JSON that is fetched later).
            if looks_inside && meta.len() <= MAX_ASSET {
                if let Ok(data) = std::fs::read(p) {
                    self.active.insert(p.to_path_buf());
                    let _ = self.inside(p, data, how, depth);
                    self.active.remove(p);
                }
            }
            return Some("data:,".into());
        }
        if !self.allow.as_ref().is_some_and(|a| a.contains(p)) {
            self.left_out.insert(p.to_path_buf());
            return None;
        }
        let key = (p.to_path_buf(), how);
        if let Some(u) = self.cache.get(&key) {
            return Some(u.clone());
        }
        let data = std::fs::read(p).ok()?;
        if !self.deps.iter().any(|d| d == p) {
            self.deps.push(p.to_path_buf());
        }
        let data = if looks_inside {
            self.active.insert(p.to_path_buf());
            let d = self.inside(p, data, how, depth);
            self.active.remove(p);
            d
        } else {
            data
        };
        let charset = if mime.starts_with("text/") || mime.ends_with("javascript") || mime.ends_with("json") || mime.ends_with("+xml") { ";charset=utf-8" } else { "" };
        let uri = format!("data:{mime}{charset};base64,{}", base64(&data));
        self.carried.insert(p.to_path_buf());
        self.cache.insert(key, uri.clone());
        Some(uri)
    }

    /// A text file's own loads: a stylesheet's and a page's inlined, a script's mapped and its imports inlined, the
    /// files a JSON or CSV names mapped.
    fn inside(&mut self, p: &Path, data: Vec<u8>, how: How, depth: usize) -> Vec<u8> {
        let Some(dir) = p.parent().map(Path::to_path_buf) else { return data };
        let text = match String::from_utf8(data) {
            Ok(s) => s,
            Err(e) => return e.into_bytes(),
        };
        match how {
            How::Css => self.css(&text, &dir, depth + 1).into_bytes(),
            How::Html => self.document(&text, &dir, depth + 1).into_bytes(),
            How::Script { module } => self.js(&text, &dir, module, depth + 1).into_bytes(),
            How::Data { csv } => {
                if csv {
                    for t in text.split([',', ';', '\t', '\n', '\r', '"', '\'', '|']) {
                        self.candidate(t.trim(), false, false, depth + 1);
                    }
                } else {
                    self.script_refs(&text, false, depth + 1);
                }
                text.into_bytes()
            }
            How::Plain => text.into_bytes(),
        }
    }
}

/// A reference's path before the disk is asked.
fn joined(rel: &str, base: &Path) -> PathBuf {
    if rel.starts_with('/') { PathBuf::from(rel) } else { base.join(rel) }
}

/// The load attributes in a piece of markup (`<img src="a.png" srcset="…" style="…">`): each element's name and URL;
/// links between pages (`<a href>`) left out.
fn snippet_refs(html: &str) -> Vec<(String, String)> {
    let mut out = vec![];
    let mut i = 0;
    while let Some(k) = html[i..].find('<') {
        let at = i + k;
        let Some(tag) = parse_tag(html, at) else {
            i = at + 1;
            continue;
        };
        let name = tag.name.to_ascii_lowercase();
        for a in &tag.attrs {
            match a.name.to_ascii_lowercase().as_str() {
                "href" if name == "a" => {}
                "src" | "href" | "poster" | "data" | "xlink:href" => out.push((name.clone(), a.value.clone())),
                "srcset" | "imagesrcset" if !a.value.contains("data:") => {
                    for c in a.value.split(',') {
                        out.push((name.clone(), c.split_whitespace().next().unwrap_or("").to_owned()));
                    }
                }
                "style" => out.extend(css_urls(&decode_entities(&a.value)).into_iter().map(|r| (name.clone(), r.value))),
                _ => {}
            }
        }
        i = tag.end;
    }
    out
}

fn script_how(p: &Path, mime: &str) -> How {
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    match mime {
        "text/css" => How::Css,
        "text/javascript" => How::Script { module: false },
        "application/json" => How::Data { csv: false },
        _ if matches!(ext.as_str(), "csv" | "tsv") => How::Data { csv: true },
        _ if matches!(ext.as_str(), "jsonl" | "geojson") => How::Data { csv: false },
        _ => How::Plain,
    }
}

fn is_js_type(t: &str) -> bool {
    t.is_empty() || t == "module" || t.contains("javascript") || t.contains("ecmascript") || t == "text/babel" || t == "text/jsx"
}

/// The text before a literal ends in a call that loads what it names: `fetch(`, `d3.json(`, `loadJSON(`, or an
/// `XMLHttpRequest`'s `open('GET',`.
fn loader_call(before: &str) -> bool {
    if let Some(b) = before.strip_suffix('(') {
        let id: String = b.trim_end().chars().rev().take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '$').collect::<String>().chars().rev().collect();
        let l = id.to_ascii_lowercase();
        return ["fetch", "json", "csv", "tsv", "text", "xml", "dsv", "getjson", "get", "read", "request"].contains(&l.as_str()) || l.starts_with("load") || l.starts_with("fetch");
    }
    if let Some(b) = before.strip_suffix(',') {
        let tail: String = b.chars().rev().take(32).collect::<String>().chars().rev().collect();
        return tail.contains("open(");
    }
    false
}

fn ends_with_word(s: &str, w: &str) -> bool {
    s.ends_with(w) && !is_ident_char(s[..s.len() - w.len()].chars().last())
}

fn is_ident_char(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_alphanumeric() || c == '-' || c == '_' || c == '$')
}

// MARK: The shim

/// The script that answers the page's script loads from its map: before every other script, so the first `fetch`
/// already finds it. Keys are paths as the page names them, resolved as if the page were where it was made
/// (`vkey`): `http:/_0/…/_31/data.json` for a relative name, `http:/abs/path` and `file:/abs/path` for absolute ones.
fn shim(map: &BTreeMap<String, String>) -> String {
    let mut m = String::from("{");
    for (i, (k, v)) in map.iter().enumerate() {
        if i > 0 {
            m.push(',');
        }
        m.push_str(&json_str(k));
        m.push(':');
        m.push_str(&json_str(v));
    }
    m.push('}');
    format!("<script>/* Self-contained copy: the files this page's scripts load, inlined. */\nvar __fiShareMap={MAP_START}{m}{MAP_END};\n{}</script>", SHIM_JS.replace("__VBASE__", &vbase()))
}

const SHIM_JS: &str = r#"(function(){"use strict";
var F=__fiShareMap,V="http://fi.invalid__VBASE__",H=Object.prototype.hasOwnProperty;
var D=String(location.href).replace(/[?#].*$/,"").replace(/[^\/]*$/,"");
function key(u){try{if(u==null)return null;if(typeof Request!=="undefined"&&u instanceof Request)u=u.url;u=String(u).trim();
if(!u||/^(data|blob|javascript|about):/i.test(u))return null;
if(D&&D.indexOf("file:")===0&&u.indexOf(D)===0)u=u.slice(D.length);
var x=new URL(u,V),p=x.pathname;try{p=decodeURIComponent(p)}catch(e){}
if(x.protocol==="file:")return "file:"+p;if(x.protocol==="http:"&&x.host==="fi.invalid")return "http:"+p}catch(e){}return null}
function hit(u){var k=key(u);return k!==null&&H.call(F,k)?F[k]:null}
function map(u){var d=hit(u);return d===null?u:d}
function mapSet(s){s=String(s);if(s.indexOf("data:")>=0)return s;return s.split(",").map(function(c){var m=c.trim().match(/^(\S+)(.*)$/);return m?map(m[1])+m[2]:c}).join(", ")}
function mapCss(s){return typeof s!=="string"?s:s.replace(/url\(\s*(['"]?)([^'")]+)\1\s*\)/gi,function(a,q,u){var d=hit(u);return d===null?a:'url("'+d+'")'})}
function mapHtml(h){if(typeof h!=="string")return h;
return mapCss(h.replace(/(\s(?:src|poster|data|href|xlink:href)\s*=\s*)(?:"([^"]*)"|'([^']*)')/gi,function(a,n,d1,d2){var v=d1!==undefined?d1:d2,d=hit(v.replace(/&amp;/g,"&"));return d===null?a:n+'"'+d+'"'})
.replace(/(\s(?:srcset|imagesrcset)\s*=\s*)(?:"([^"]*)"|'([^']*)')/gi,function(a,n,d1,d2){var v=d1!==undefined?d1:d2,r=mapSet(v);return r===v?a:n+'"'+r+'"'}))}
var B={};function bytes(d){var s=atob(d.slice(d.indexOf(",")+1)),a=new Uint8Array(s.length);for(var j=0;j<s.length;j++)a[j]=s.charCodeAt(j);return a}
function mime(d){return d.slice(5,d.indexOf(";"))}
function blobUrl(d){return B[d]||(B[d]=URL.createObjectURL(new Blob([bytes(d)],{type:mime(d)})))}
if(window.fetch){var of=window.fetch;window.fetch=function(i){var d=hit(i);if(d!==null)return Promise.resolve(new Response(new Blob([bytes(d)],{type:mime(d)}),{status:200,statusText:"OK",headers:{"Content-Type":mime(d)}}));return of.apply(this,arguments)}}
if(window.XMLHttpRequest){var xo=XMLHttpRequest.prototype.open;XMLHttpRequest.prototype.open=function(m,u){var d=hit(u);if(d!==null){var a=Array.prototype.slice.call(arguments);a[1]=blobUrl(d);return xo.apply(this,a)}return xo.apply(this,arguments)}}
function prop(C,n,f){if(!C)return;var P=C.prototype,d=Object.getOwnPropertyDescriptor(P,n);if(!d||!d.set)return;
Object.defineProperty(P,n,{configurable:true,enumerable:d.enumerable,get:d.get,set:function(v){d.set.call(this,f(v))}})}
var W=window;prop(W.HTMLImageElement,"src",map);prop(W.HTMLImageElement,"srcset",mapSet);prop(W.HTMLMediaElement,"src",map);
prop(W.HTMLSourceElement,"src",map);prop(W.HTMLSourceElement,"srcset",mapSet);prop(W.HTMLScriptElement,"src",map);prop(W.HTMLLinkElement,"href",map);
prop(W.HTMLVideoElement,"poster",map);prop(W.HTMLTrackElement,"src",map);prop(W.HTMLEmbedElement,"src",map);prop(W.HTMLObjectElement,"data",map);
prop(W.HTMLIFrameElement,"src",map);prop(W.HTMLInputElement,"src",map);prop(W.Element,"innerHTML",mapHtml);prop(W.Element,"outerHTML",mapHtml);
var sa=Element.prototype.setAttribute;
function attr(el,n,v){var l=String(n).toLowerCase();if(l==="srcset"||l==="imagesrcset")return mapSet(v);if(l==="style")return mapCss(v);
if(l==="src"||l==="poster"||l==="data"||l==="xlink:href"||(l==="href"&&!(el instanceof HTMLAnchorElement)))return map(v);return v}
Element.prototype.setAttribute=function(n,v){return sa.call(this,n,attr(this,n,v))};
var sn=Element.prototype.setAttributeNS;Element.prototype.setAttributeNS=function(ns,n,v){return sn.call(this,ns,n,attr(this,n,v))};
var ia=Element.prototype.insertAdjacentHTML;Element.prototype.insertAdjacentHTML=function(p,h){return ia.call(this,p,mapHtml(h))};
if(W.Audio){var A=W.Audio,NA=function Audio(s){return arguments.length?new A(map(s)):new A()};NA.prototype=A.prototype;W.Audio=NA}
if(W.FontFace){var FF=W.FontFace,NF=function FontFace(f,s,d){return new FF(f,typeof s==="string"?mapCss(s):s,d)};NF.prototype=FF.prototype;W.FontFace=NF}
function fix(el){if(!el||el.nodeType!==1)return;["src","poster","data"].forEach(function(n){var v=el.getAttribute(n);if(v){var d=hit(v);if(d!==null)sa.call(el,n,d)}});
var l=el.localName;if(l==="link"||l==="image"||l==="use"){var h=el.getAttribute("href");if(h){var d=hit(h);if(d!==null)sa.call(el,"href",d)}}
var ss=el.getAttribute("srcset");if(ss){var r=mapSet(ss);if(r!==ss)sa.call(el,"srcset",r)}
var st=el.getAttribute("style");if(st&&st.indexOf("url(")>=0){var c=mapCss(st);if(c!==st)sa.call(el,"style",c)}}
if(W.MutationObserver)new MutationObserver(function(ms){ms.forEach(function(m){if(m.type==="attributes")fix(m.target);else m.addedNodes.forEach(function(n){if(n.nodeType!==1)return;fix(n);
if(n.querySelectorAll)n.querySelectorAll("[src],[srcset],[poster],[style],link[href],image[href],object[data]").forEach(fix)})})})
.observe(document.documentElement,{childList:true,subtree:true,attributes:true,attributeFilter:["src","srcset","poster","style","href","data"]});
})();
"#;

/// The made-up folder a relative name resolves in for the shim's keys: deep enough that `../../x` stays inside it.
fn vbase() -> String {
    (0..32).map(|i| format!("/_{i}")).collect::<String>() + "/"
}

/// The shim's key for a name the page uses (`None`: not a local file): what its `key()` computes in the copy.
pub fn vkey(raw: &str) -> Option<String> {
    let v = decode_entities(raw.trim());
    if v.is_empty() || v.starts_with('#') || v.starts_with("//") {
        return None;
    }
    let cut = |s: &str| s.split(['?', '#']).next().unwrap_or("").to_owned();
    if let Some(rest) = strip_prefix_ci(&v, "file://") {
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        if !rest.starts_with('/') {
            return None;
        }
        return Some(format!("file:{}", normalize(&percent_decode(&cut(rest))?)));
    }
    if has_scheme(&v) {
        return None;
    }
    let path = percent_decode(&cut(&v).replace('\\', "/"))?;
    let full = if path.starts_with('/') { path } else { format!("{}{path}", vbase()) };
    Some(format!("http:{}", normalize(&full)))
}

/// An absolute path with `.` and `..` resolved as a URL resolves them.
fn normalize(path: &str) -> String {
    let mut out: Vec<&str> = vec![];
    let segs: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let mut trailing = false;
    for (i, s) in segs.iter().enumerate() {
        let last = i + 1 == segs.len();
        match *s {
            "." => trailing = last,
            ".." => {
                out.pop();
                trailing = last;
            }
            s => {
                out.push(s);
                trailing = false;
            }
        }
    }
    format!("/{}{}", out.join("/"), if trailing && !out.is_empty() { "/" } else { "" })
}

fn json_str(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '<' => o.push_str("\\u003c"),
            '>' => o.push_str("\\u003e"),
            '\u{2028}' => o.push_str("\\u2028"),
            '\u{2029}' => o.push_str("\\u2029"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

// MARK: Reading scripts and stylesheets

/// One string literal in a script: its bytes in the source (quotes included), its value, and whether it is the
/// fixed start of a template with `${…}` in it (then `value` is only that start).
struct Lit {
    start: usize,
    end: usize,
    value: String,
    template: bool,
}

/// The string literals in `s`. In `code`, comments and regular expressions are skipped; otherwise (JSON, a template)
/// every quoted run counts.
fn js_strings(s: &str, code: bool) -> Vec<Lit> {
    let b = s.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    let mut prev = b'\n';
    while i < b.len() {
        let c = b[i];
        if code && c == b'/' {
            if b.get(i + 1) == Some(&b'/') {
                i = s[i..].find('\n').map(|k| i + k).unwrap_or(b.len());
                continue;
            }
            if b.get(i + 1) == Some(&b'*') {
                i = s[i + 2..].find("*/").map(|k| i + 2 + k + 2).unwrap_or(b.len());
                continue;
            }
            if b"(,=:[!&|?{};+-*%<>~^\n".contains(&prev) {
                // A regular expression: to its closing slash on the line.
                let mut j = i + 1;
                let mut class = false;
                while j < b.len() && b[j] != b'\n' {
                    match b[j] {
                        b'\\' => j += 1,
                        b'[' => class = true,
                        b']' => class = false,
                        b'/' if !class => break,
                        _ => {}
                    }
                    j += 1;
                }
                i = (j + 1).min(b.len());
                prev = b'a';
                continue;
            }
        }
        match c {
            b'\'' | b'"' => {
                if let Some((end, value)) = read_quoted(s, i) {
                    out.push(Lit { start: i, end, value, template: false });
                    i = end;
                } else {
                    i += 1;
                }
                prev = b'"';
            }
            b'`' => {
                let (end, value, template) = read_template(s, i);
                out.push(Lit { start: i, end, value, template });
                i = end;
                prev = b'"';
            }
            _ => {
                if !c.is_ascii_whitespace() {
                    prev = c;
                }
                i += 1;
            }
        }
    }
    out
}

/// A `'…'` or `"…"` literal at `at`: where it ends (after the closing quote) and its value; `None` when the line ends
/// first.
fn read_quoted(s: &str, at: usize) -> Option<(usize, String)> {
    let b = s.as_bytes();
    let q = b[at];
    let mut v = String::new();
    let mut j = at + 1;
    while j < b.len() {
        match b[j] {
            x if x == q => return Some((j + 1, v)),
            b'\n' => return None,
            b'\\' => {
                let (c, n) = unescape(s, j);
                if let Some(c) = c {
                    v.push(c);
                }
                j += n;
            }
            _ => {
                let ch = s[j..].chars().next()?;
                v.push(ch);
                j += ch.len_utf8();
            }
        }
    }
    None
}

/// A template literal at `at`: where it ends, its fixed start (up to the first `${`) and whether it has any `${`.
fn read_template(s: &str, at: usize) -> (usize, String, bool) {
    let b = s.as_bytes();
    let mut v = String::new();
    let mut expr = false;
    let mut j = at + 1;
    while j < b.len() {
        match b[j] {
            b'`' => return (j + 1, v, expr),
            b'\\' => {
                let (c, n) = unescape(s, j);
                if let (Some(c), false) = (c, expr) {
                    v.push(c);
                }
                j += n;
            }
            b'$' if b.get(j + 1) == Some(&b'{') => {
                expr = true;
                let mut depth = 1;
                j += 2;
                while j < b.len() && depth > 0 {
                    match b[j] {
                        b'{' => depth += 1,
                        b'}' => depth -= 1,
                        b'\'' | b'"' => {
                            if let Some((e, _)) = read_quoted(s, j) {
                                j = e;
                                continue;
                            }
                        }
                        b'`' => {
                            let (e, _, _) = read_template(s, j);
                            j = e;
                            continue;
                        }
                        _ => {}
                    }
                    j += 1;
                }
            }
            _ => {
                let Some(ch) = s[j..].chars().next() else { break };
                if !expr {
                    v.push(ch);
                }
                j += ch.len_utf8();
            }
        }
    }
    (b.len(), v, expr)
}

/// The escape at `at` (a backslash): the character it stands for (`None` for a line continuation) and its length.
fn unescape(s: &str, at: usize) -> (Option<char>, usize) {
    let rest = &s[at + 1..];
    let Some(c) = rest.chars().next() else { return (None, 1) };
    let hex = |h: &str| u32::from_str_radix(h, 16).ok().and_then(char::from_u32);
    match c {
        'n' => (Some('\n'), 2),
        't' => (Some('\t'), 2),
        'r' => (Some('\r'), 2),
        '\n' => (None, 2),
        'x' => match rest.get(1..3).and_then(hex) {
            Some(h) => (Some(h), 4),
            None => (Some(c), 2),
        },
        'u' if rest.starts_with("u{") => match rest.find('}').filter(|e| *e <= 8).and_then(|e| hex(&rest[2..e]).map(|h| (h, e))) {
            Some((h, e)) => (Some(h), e + 2),
            None => (Some(c), 2),
        },
        'u' => match rest.get(1..5).and_then(hex) {
            Some(h) => (Some(h), 6),
            None => (Some(c), 2),
        },
        c => (Some(c), 1 + c.len_utf8()),
    }
}

/// One `url(…)` or `@import "…"` in a stylesheet: the bytes it takes and the URL.
struct CssRef {
    start: usize,
    end: usize,
    value: String,
    import: bool,
}

fn css_urls(css: &str) -> Vec<CssRef> {
    let mut out = vec![];
    let b = css.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i..].starts_with(b"/*") {
            i = css[i..].find("*/").map(|k| i + k + 2).unwrap_or(b.len());
            continue;
        }
        if at_ci(b, i, b"url(") && !is_ident_char(css[..i].chars().last()) {
            let start = i;
            let mut j = i + 4;
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            let (value, after) = if j < b.len() && (b[j] == b'"' || b[j] == b'\'') {
                let q = b[j];
                let k = css[j + 1..].find(q as char).map(|k| j + 1 + k).unwrap_or(b.len());
                (&css[j + 1..k], (k + 1).min(b.len()))
            } else {
                let k = css[j..].find(')').map(|k| j + k).unwrap_or(b.len());
                (css[j..k].trim_end(), k)
            };
            let close = css[after..].find(')').map(|k| after + k + 1).unwrap_or(b.len());
            let before = css[..start].trim_end().as_bytes();
            let import = before.len() >= 7 && before[before.len() - 7..].eq_ignore_ascii_case(b"@import");
            out.push(CssRef { start, end: close, value: value.to_owned(), import });
            i = close;
            continue;
        }
        if at_ci(b, i, b"@import") {
            let mut j = i + 7;
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < b.len() && (b[j] == b'"' || b[j] == b'\'') {
                let q = b[j];
                let k = css[j + 1..].find(q as char).map(|k| j + 1 + k).unwrap_or(b.len());
                out.push(CssRef { start: j, end: (k + 1).min(b.len()), value: css[j + 1..k].to_owned(), import: true });
                i = (k + 1).min(b.len());
                continue;
            }
        }
        // A string's text (`content: "url(x)"`) is not a load.
        if b[i] == b'"' || b[i] == b'\'' {
            let q = b[i];
            let mut k = i + 1;
            while k < b.len() && b[k] != q && b[k] != b'\n' {
                k += if b[k] == b'\\' { 2 } else { 1 };
            }
            i = (k + 1).min(b.len());
            continue;
        }
        i += css[i..].chars().next().map(char::len_utf8).unwrap_or(1);
    }
    out
}

// MARK: Checking a copy

/// The local loads a page still makes that it does not carry (each once): what would fail to load on another
/// machine. Markup and stylesheet references to local files count, inside inlined stylesheets, pages and scripts
/// too; a script's literal naming a local media, data, style or script file counts unless the page's shim map holds
/// it. Links between pages (`<a href>` without `download`) are navigation, not loads.
pub fn left_local(html: &str) -> Vec<String> {
    let keys = map_keys(html);
    let mut out = BTreeSet::new();
    check_html(html, &keys, &mut out, 0);
    out.into_iter().collect()
}

fn map_keys(html: &str) -> HashSet<String> {
    let mut keys = HashSet::new();
    let Some(s) = html.find(MAP_START) else { return keys };
    let body = &html[s + MAP_START.len()..];
    let body = &body[..body.find(MAP_END).unwrap_or(body.len())];
    // `{"key":"data:…",…}`: every other string is a key.
    for (n, l) in js_strings(body, false).into_iter().enumerate() {
        if n % 2 == 0 {
            keys.insert(l.value);
        }
    }
    keys
}

fn check_html(html: &str, keys: &HashSet<String>, out: &mut BTreeSet<String>, depth: usize) {
    let b = html.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'<' {
            i += 1;
            continue;
        }
        if html[i..].starts_with("<!--") {
            i = html[i..].find("-->").map(|k| i + k + 3).unwrap_or(b.len());
            continue;
        }
        let Some(tag) = parse_tag(html, i) else {
            i += 1;
            continue;
        };
        let name = tag.name.to_ascii_lowercase();
        let attr = |n: &str| tag.attrs.iter().find(|a| a.name.eq_ignore_ascii_case(n));
        for a in &tag.attrs {
            let an = a.name.to_ascii_lowercase();
            let load = match an.as_str() {
                "src" => SRC_TAGS.contains(&name.as_str()),
                "href" if name == "link" => {
                    let rel = attr("rel").map(|r| r.value.to_ascii_lowercase()).unwrap_or_default();
                    ["stylesheet", "icon", "preload", "apple-touch-icon", "modulepreload", "prefetch"].iter().any(|k| rel.split_whitespace().any(|w| w == *k))
                }
                "href" => (name == "a" && attr("download").is_some()) || name == "image" || name == "feimage",
                "xlink:href" => name == "image" || name == "feimage",
                "poster" => name == "video",
                "data" => name == "object",
                "srcset" | "imagesrcset" => {
                    if !a.value.contains("data:") {
                        for c in a.value.split(',') {
                            let u = c.split_whitespace().next().unwrap_or("");
                            check_ref(u, keys, out, depth);
                        }
                    }
                    false
                }
                "style" => {
                    check_css(&decode_entities(&a.value), keys, out, depth);
                    false
                }
                n if n.starts_with("on") => {
                    check_js(&decode_entities(&a.value), true, keys, out);
                    false
                }
                _ => false,
            };
            if load {
                check_ref(&a.value, keys, out, depth);
            }
        }
        i = tag.end;
        if ["style", "script", "title", "textarea", "xmp"].contains(&name.as_str()) && !tag.self_closing {
            let end = find_ci(html, i, &format!("</{name}")).unwrap_or(b.len());
            let body = &html[i..end];
            let ty = attr("type").map(|t| t.value.trim().to_ascii_lowercase()).unwrap_or_default();
            if name == "style" {
                check_css(body, keys, out, depth);
            } else if name == "script" && !body.contains(MAP_START) {
                check_js(body, is_js_type(&ty), keys, out);
            }
            i = end;
        }
    }
}

/// A markup or stylesheet reference: a local one is left; an inlined stylesheet, page or script is looked inside.
fn check_ref(raw: &str, keys: &HashSet<String>, out: &mut BTreeSet<String>, depth: usize) {
    let v = decode_entities(raw.trim());
    if let Some(rest) = strip_prefix_ci(&v, "data:") {
        if depth >= DEPTH {
            return;
        }
        let Some((head, data)) = rest.split_once(',') else { return };
        if !head.ends_with(";base64") {
            return;
        }
        let Some(text) = unbase64(data.split('#').next().unwrap_or("")).and_then(|d| String::from_utf8(d).ok()) else { return };
        if head.starts_with("text/css") {
            check_css(&text, keys, out, depth + 1);
        } else if head.starts_with("text/html") {
            check_html(&text, &map_keys(&text), out, depth + 1);
        } else if head.starts_with("text/javascript") {
            check_js(&text, true, keys, out);
        }
        return;
    }
    if local_ref(&v).is_some_and(|r| !r.is_empty()) {
        out.insert(v);
    }
}

fn check_css(css: &str, keys: &HashSet<String>, out: &mut BTreeSet<String>, depth: usize) {
    for r in css_urls(css) {
        check_ref(&r.value, keys, out, depth);
    }
}

fn check_js(text: &str, code: bool, keys: &HashSet<String>, out: &mut BTreeSet<String>) {
    for l in js_strings(text, code) {
        if l.template || l.value.len() > 1024 {
            continue;
        }
        if l.value.contains('<') {
            for (_, v) in snippet_refs(&l.value) {
                if local_ref(&v).is_some_and(|r| !r.is_empty()) && !vkey(&v).is_some_and(|k| keys.contains(&k)) {
                    out.insert(v);
                }
            }
            continue;
        }
        let Some(rel) = local_ref(&l.value) else { continue };
        if rel.is_empty() || rel.ends_with('/') || rel.contains(['\n', '>', '{', '}']) {
            continue;
        }
        let mime = mime_of(Path::new(&rel));
        if mime == "application/octet-stream" || mime == "text/html" {
            continue;
        }
        if !vkey(&l.value).is_some_and(|k| keys.contains(&k)) {
            out.insert(l.value);
        }
    }
}

fn unbase64(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let b: Vec<u8> = s.bytes().filter(|c| !c.is_ascii_whitespace() && *c != b'=').collect();
    let mut out = Vec::with_capacity(b.len() * 3 / 4);
    for c in b.chunks(4) {
        let mut n = 0u32;
        for (k, &x) in c.iter().enumerate() {
            n |= val(x)? << (18 - 6 * k);
        }
        out.push((n >> 16) as u8);
        if c.len() > 2 {
            out.push((n >> 8) as u8);
        }
        if c.len() > 3 {
            out.push(n as u8);
        }
    }
    Some(out)
}

// MARK: URLs

/// A reference to a local file, as a decoded relative or absolute path without query or fragment; `None` for
/// anything remote, a `data:`/`blob:`/`javascript:` URI or a bare fragment.
pub fn local_ref(raw: &str) -> Option<String> {
    let v = decode_entities(raw.trim());
    if v.starts_with('#') || v.starts_with("//") {
        return None;
    }
    let path = if let Some(rest) = strip_prefix_ci(&v, "file://") {
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        if !rest.starts_with('/') {
            return None;
        }
        rest.to_owned()
    } else {
        if has_scheme(&v) {
            return None;
        }
        v.clone()
    };
    let path = path.split(['?', '#']).next().unwrap_or("");
    // `..` stays: the caller resolves the path and checks it is inside the scope.
    percent_decode(path)
}

/// A scheme (`https:`, `data:`, `mailto:`): letters, digits, `+ - .` and a colon before any `/`.
fn has_scheme(v: &str) -> bool {
    match v.find(':') {
        Some(c) => {
            let scheme = &v[..c];
            !scheme.is_empty() && scheme.chars().all(|ch| ch.is_ascii_alphanumeric() || "+-.".contains(ch))
        }
        None => false,
    }
}

fn strip_prefix_ci<'a>(s: &'a str, p: &str) -> Option<&'a str> {
    // Bytes, not a slice of `s`: a cut inside a multi-byte letter (`résumé.png`) would panic.
    (at_ci(s.as_bytes(), 0, p.as_bytes())).then(|| &s[p.len()..])
}

/// `pat` (ASCII) at byte `i` of `b`, ignoring case.
fn at_ci(b: &[u8], i: usize, pat: &[u8]) -> bool {
    b.get(i..i + pat.len()).is_some_and(|w| w.eq_ignore_ascii_case(pat))
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    s.replace("&quot;", "\"").replace("&#39;", "'").replace("&apos;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

fn percent_decode(s: &str) -> Option<String> {
    if !s.contains('%') {
        return Some(s.to_owned());
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let h = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok());
            if let Some(h) = h {
                out.push(h);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

pub fn mime_of(p: &Path) -> &'static str {
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "heic" => "image/heic",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "bmp" => "image/bmp",
        "css" => "text/css",
        "js" | "mjs" | "cjs" => "text/javascript",
        "json" | "geojson" => "application/json",
        "html" | "htm" => "text/html",
        "txt" | "md" | "csv" | "tsv" | "jsonl" => "text/plain",
        "xml" => "application/xml",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "wav" => "audio/wav",
        "ogg" | "oga" => "audio/ogg",
        "opus" => "audio/ogg",
        "flac" => "audio/flac",
        "vtt" => "text/vtt",
        "pdf" => "application/pdf",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

// MARK: Tags

struct Attr {
    name: String,
    value: String,
    /// The value's bytes in the source, quotes included (`start..end`).
    start: usize,
    end: usize,
}

struct Tag {
    name: String,
    attrs: Vec<Attr>,
    end: usize,
    self_closing: bool,
}

/// An opening tag at `at` (`<name attr="v" …>`), or `None` for anything else (`</x>`, `<!doctype>`, a lone `<`).
fn parse_tag(s: &str, at: usize) -> Option<Tag> {
    let b = s.as_bytes();
    let mut i = at + 1;
    if i >= b.len() || !b[i].is_ascii_alphabetic() {
        return None;
    }
    let ns = i;
    while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'>' && b[i] != b'/' {
        i += 1;
    }
    let name = s[ns..i].to_owned();
    let mut attrs = vec![];
    loop {
        while i < b.len() && (b[i].is_ascii_whitespace() || (b[i] == b'/' && b.get(i + 1) != Some(&b'>'))) {
            i += 1;
        }
        if i >= b.len() {
            return None;
        }
        if b[i] == b'>' {
            return Some(Tag { name, attrs, end: i + 1, self_closing: false });
        }
        if b[i] == b'/' {
            return Some(Tag { name, attrs, end: (i + 2).min(b.len()), self_closing: true });
        }
        let an = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && !matches!(b[i], b'=' | b'>' | b'/') {
            i += 1;
        }
        let aname = s[an..i].to_owned();
        let mut j = i;
        while j < b.len() && b[j].is_ascii_whitespace() {
            j += 1;
        }
        if j < b.len() && b[j] == b'=' {
            j += 1;
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < b.len() && (b[j] == b'"' || b[j] == b'\'') {
                let q = b[j] as char;
                let k = s[j + 1..].find(q).map(|k| j + 1 + k)?;
                attrs.push(Attr { name: aname, value: s[j + 1..k].to_owned(), start: j, end: k + 1 });
                i = k + 1;
            } else {
                let vs = j;
                while j < b.len() && !b[j].is_ascii_whitespace() && b[j] != b'>' {
                    j += 1;
                }
                attrs.push(Attr { name: aname, value: s[vs..j].to_owned(), start: vs, end: j });
                i = j;
            }
        } else {
            attrs.push(Attr { name: aname, value: String::new(), start: i, end: i });
        }
    }
}

fn find_ci(s: &str, from: usize, needle: &str) -> Option<usize> {
    let hay = s.as_bytes();
    let n = needle.as_bytes();
    (from..hay.len().saturating_sub(n.len() - 1)).find(|&k| hay[k..k + n.len()].eq_ignore_ascii_case(n))
}

/// `s` with each `(start, end, text)` range replaced (ranges in order, not overlapping).
fn splice(s: &str, mut edits: Vec<(usize, usize, String)>) -> String {
    if edits.is_empty() {
        return s.to_owned();
    }
    edits.sort_by_key(|e| e.0);
    let mut out = String::with_capacity(s.len());
    let mut at = 0;
    for (a, b, t) in edits {
        if a < at {
            continue;
        }
        out.push_str(&s[at..a]);
        out.push_str(&t);
        at = b;
    }
    out.push_str(&s[at..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_known_values() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        for s in [&b""[..], b"f", b"fo", b"foo", b"foob", b"\x00\xff\x10binary"] {
            assert_eq!(unbase64(&base64(s)).unwrap(), s);
        }
    }

    #[test]
    fn local_refs() {
        assert_eq!(local_ref("report-src/a%20b.png?v=2#x").as_deref(), Some("report-src/a b.png"));
        assert_eq!(local_ref("file:///tmp/x.png").as_deref(), Some("/tmp/x.png"));
        assert_eq!(local_ref("a&amp;b.png").as_deref(), Some("a&b.png"));
        assert_eq!(local_ref("résumé.png").as_deref(), Some("résumé.png"));
        assert_eq!(local_ref("zrzut-ąę.png").as_deref(), Some("zrzut-ąę.png"));
        assert_eq!(local_ref("é").as_deref(), Some("é"));
        assert_eq!(local_ref("100%.png").as_deref(), Some("100%.png"));
        for remote in ["https://x.dev/a.png", "//cdn/x.js", "data:image/png;base64,AA", "#top", "mailto:a@b", "javascript:void(0)", "blob:abc"] {
            assert_eq!(local_ref(remote), None, "{remote}");
        }
    }

    /// The shim's keys match what `new URL(name, V).pathname`, decoded, gives in a browser.
    #[test]
    fn shim_keys_resolve_like_a_url() {
        let vb = vbase();
        assert_eq!(vkey("data.json").unwrap(), format!("http:{vb}data.json"));
        assert_eq!(vkey("./img/a%20b.png?v=2#f").unwrap(), format!("http:{vb}img/a b.png"));
        assert_eq!(vkey("img/../img/./a.png").unwrap(), format!("http:{vb}img/a.png"));
        assert_eq!(vkey("../sib/x.png").unwrap(), format!("http:{}sib/x.png", &vb[..vb.len() - 4]));
        assert_eq!(vkey("/abs/x.png").unwrap(), "http:/abs/x.png");
        assert_eq!(vkey("file:///abs/x%C4%85.png").unwrap(), "file:/abs/xą.png");
        assert_eq!(vkey("img\\a.png").unwrap(), format!("http:{vb}img/a.png"));
        for none in ["https://x/a.png", "data:,x", "#a", "//cdn/x", ""] {
            assert_eq!(vkey(none), None, "{none}");
        }
    }

    #[test]
    fn script_literals() {
        let js = "// 'no.png'\nconst a='a.png', b=\"b\\/c.png\"; /* \"x.png\" */ const r=/['\"]/g; const t=`clips/${id}.m4a`; const u=`u.png`;";
        let v: Vec<(String, bool)> = js_strings(js, true).into_iter().map(|l| (l.value, l.template)).collect();
        assert_eq!(v, vec![("a.png".into(), false), ("b/c.png".into(), false), ("clips/".into(), true), ("u.png".into(), false)]);
        assert!(loader_call("fetch(") && loader_call("await d3.json (") && loader_call("x.open('GET',") && !loader_call("el.src ="));
    }

    #[test]
    fn broken_escapes_never_cut_a_letter() {
        for (src, want) in [("'\\xaą'", "xaą"), ("'C:\\users'", "C:users"), ("'\\u{zz}ą'", "u{zz}ą"), ("'\\x41\\u0105'", "Aą")] {
            let l = js_strings(src, true);
            assert_eq!(l.len(), 1, "{src}");
            assert_eq!(l[0].value, want, "{src}");
        }
    }

    #[test]
    fn names_follow_the_title() {
        let p = Path::new("/nonexistent/folder/page.html");
        assert_eq!(share_name("<title> Reviewer: comparison / 20 Nov </title>", p), "Reviewer comparison 20 Nov.html");
        assert_eq!(share_name("<title></title>", Path::new("/nonexistent/x/notes.html")), "notes.html");
        assert_eq!(share_name("<body><svg><title>a bar</title></svg>", Path::new("/nonexistent/x/notes.html")), "notes.html");
    }
}
