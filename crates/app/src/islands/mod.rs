//! Floating Islands inside Heimdall (night 1022): the bundled helper's file protocol and everything Heimdall
//! owns above it. Contract: `docs/archive/briefs/night-1022-islands.md`.
#![allow(dead_code)] // the stage-2 parts wire these in

pub mod files;
pub mod nudge;
// Night 1111 lane I: a job island's name kept per thread (bug notes 2026-11-10T17-13-24, 18-32-39).
pub mod names;
// ---- host (night 1022): helper supervisor, watcher, agent tools, responses, thread binding ----
pub mod binding;
pub mod digest;
pub mod eta;
pub mod live;
pub mod plan;
pub mod proposals;
pub mod guarantee;
#[cfg(test)]
mod legacy_list_tests;
pub mod report_link;
pub mod responses;
pub mod stages;
pub mod streams;
pub mod supervisor;
pub mod tools;
pub mod train;
pub mod visibility;
// islands display (night 1107, bug note 2026-11-07T02-02-35)
pub mod display;
pub mod watch;
#[cfg(feature = "phone")]
pub mod phone_goals;
// A job's report outlives its island (bug note 2026-11-11T12-05-15)
pub mod kept_report;
pub mod linger;
// ---- end lane R ----
// ---- islands list (bug note 2026-11-13T12-27-46): `islands_list` ----
pub mod list;
// ---- end islands list ----
// ---- wakes for the user's requests (bug note 2026-11-14T16-58-00): Scheduled items linked to wakes ----
pub mod wake_items;
// ---- end wakes for the user's requests ----
// ---- Heimdall's own work on Scheduled (Toby, 14 Dec 22:42): `assistant_work`, read-only, never items ----
pub mod assistant_work;
// ---- end Heimdall's own work ----
// ---- promises kept by delivered work (bug note 2026-11-17T17-24-39): Scheduled promises settled from Settled ----
pub mod kept_promises;
// ---- end promises kept by delivered work ----
// ---- islands truth (audit, 17 Nov): helper states read from the thread; the islands journal ----
pub mod helpers;
pub mod journal;
// ---- end islands truth ----
// ---- only direct workers (Toby, 14 Dec 18:10): nested jobs never reach Toby's islands or phone ----
pub mod surface;
// ---- end only direct workers ----
// ---- report Refresh straight to its owner (15 Dec, V10 request 1797299792697018000) ----
pub mod refresh;
#[cfg(test)]
mod refresh_tests;
// ---- end report Refresh ----
// ---- end host ----

use serde_json::{Map, Value};
use std::sync::Mutex;

/// What the host's one watcher on the islands folder publishes. Other parts (the notch nudge, the plan refresher)
/// subscribe instead of watching the folder themselves.
#[derive(Clone, Debug, PartialEq)]
pub enum IslandsEvent {
    /// Every island on disk after a change in `islands/` (id, object), sorted by id.
    Changed(Vec<(String, Map<String, Value>)>),
    /// One of Toby's clicks, after the host consumed it from `responses/` and acted on it.
    Response(Map<String, Value>),
}

type Listener = Box<dyn Fn(&IslandsEvent) + Send + Sync>;
static LISTENERS: Mutex<Vec<Listener>> = Mutex::new(Vec::new());

/// Called once at startup by each part that wants island events; listeners run on the watcher's thread and must
/// return quickly (hand work to their own thread or channel).
pub fn subscribe(listener: impl Fn(&IslandsEvent) + Send + Sync + 'static) {
    LISTENERS.lock().unwrap_or_else(|e| e.into_inner()).push(Box::new(listener));
}

/// Called by the host's watcher.
pub fn publish(event: &IslandsEvent) {
    for l in LISTENERS.lock().unwrap_or_else(|e| e.into_inner()).iter() { l(event) }
}

// ---- host (night 1022) ----
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

/// How a response line reaches the agent: `Answer` wakes it like an `ask` click; `Context` rides along without a
/// turn (agent::notice::NoticeKind).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class { Answer, Context }

impl Class {
    /// The outbox id prefix `agent::notice::NoticeKind::classify` reads.
    pub fn prefix(self) -> &'static str {
        match self { Class::Answer => "islands-answer:", Class::Context => "islands-context:" }
    }
}

/// Only a definite refusal permits another user-initiated attempt.
pub enum Delivery { Unsent, Queued, Uncertain }
pub type Deliver = Arc<dyn Fn(Class, &str) -> Delivery + Send + Sync>;

/// Heimdall's side of the islands: the folder, thread bindings, the way lines reach the agent, and the binding
/// loop's job queue. One per live app (`live::start`); tests build their own.
pub struct Host {
    pub root: files::Root,
    pub bindings: binding::Bindings,
    deliver: Mutex<Option<Deliver>>,
    t3: Mutex<Option<tokio::sync::mpsc::UnboundedSender<binding::Job>>>,
    /// Every island the watcher has seen, last version (a closed island's title outlives its file).
    seen: Mutex<BTreeMap<String, Map<String, Value>>>,
    /// The islands journal (`journal`): every state and click, kept. `None` in tests and replays.
    journal: Mutex<Option<Arc<journal::Journal>>>,
    /// A journal write failed and was logged once (no line per pass).
    journal_warned: std::sync::atomic::AtomicBool,
    /// Report Refresh straight to its owner (`refresh`): owner bindings and direct requests, in the host's own store.
    pub refresh: Arc<refresh::Refresh>,
}

impl Host {
    pub fn new(root: files::Root, bindings: Option<std::path::PathBuf>) -> Host {
        let refresh = Arc::new(refresh::Refresh::load(root.clone(), bindings.as_ref().map(|b| b.with_file_name(refresh::STORE))));
        Host { root, bindings: binding::Bindings::load(bindings), deliver: Mutex::new(None), t3: Mutex::new(None), seen: Mutex::new(BTreeMap::new()),
            journal: Mutex::new(None), journal_warned: std::sync::atomic::AtomicBool::new(false), refresh }
    }
    pub fn set_journal(&self, j: Option<Arc<journal::Journal>>) { *self.journal.lock().unwrap_or_else(|e| e.into_inner()) = j }
    pub fn journal(&self) -> Option<Arc<journal::Journal>> { self.journal.lock().unwrap_or_else(|e| e.into_inner()).clone() }
    fn journal_failed(&self, e: anyhow::Error) {
        if !self.journal_warned.swap(true, std::sync::atomic::Ordering::Relaxed) { eprintln!("islands: journal not written: {}", short_error(&e)) }
    }
    /// The islands on disk now, into the journal (`journal::Journal::observe`).
    pub fn journal_states(&self, all: &[(String, Map<String, Value>)]) {
        if let Some(j) = self.journal() { if let Err(e) = j.observe(all, journal::now_s()) { self.journal_failed(e) } }
    }
    /// One consumed response (a click, an open, a close), into the journal.
    pub fn journal_response(&self, r: &Map<String, Value>) {
        if let Some(j) = self.journal() { if let Err(e) = j.interaction(r, journal::now_s()) { self.journal_failed(e) } }
    }
    /// An answer on the notch card, into the journal.
    pub fn journal_answer(&self, island: &str, request: &str, picks: &Value) {
        if let Some(j) = self.journal() { if let Err(e) = j.answer(island, request, picks, journal::now_s()) { self.journal_failed(e) } }
    }
    pub fn set_deliver(&self, d: Deliver) { *self.deliver.lock().unwrap_or_else(|e| e.into_inner()) = Some(d) }
    pub fn deliver(&self, class: Class, text: &str) {
        let _ = self.dispatch(class, text);
    }
    fn dispatch(&self, class: Class, text: &str) -> Delivery {
        let d = self.deliver.lock().unwrap_or_else(|e| e.into_inner()).clone();
        match d {
            Some(d) => d(class, text),
            None => Delivery::Unsent,
        }
    }
    /// The island agent's inbox: every bound island's signals after each sync (`island_agent::spawn_live`).
    pub fn set_island_agent(&self, tx: Option<tokio::sync::mpsc::UnboundedSender<crate::island_agent::Snapshot>>) { self.bindings.set_agent(tx) }
    pub fn set_t3(&self, tx: Option<tokio::sync::mpsc::UnboundedSender<binding::Job>>) { *self.t3.lock().unwrap_or_else(|e| e.into_inner()) = tx }
    pub fn try_t3_job(&self, job: binding::Job) -> bool {
        let tx = self.t3.lock().unwrap_or_else(|e| e.into_inner()).clone();
        match tx {
            Some(tx) if tx.send(job).is_ok() => true,
            // The binding loop starts with the agent; bindings persist and sync at its next start.
            _ => {
                eprintln!("islands: thread binding loop not running; job waits for the next start");
                false
            }
        }
    }
    pub fn t3_job(&self, job: binding::Job) {
        let _ = self.try_t3_job(job);
    }
    /// An island Stop, Pause or Play for the binding loop, recorded in flight while that loop's queue is open: if the
    /// loop is replaced or Heimdall restarts first, the island's pending receipt is orphaned and fails (`sync_one`).
    pub fn t3_control(&self, island: &str, thread: &str, action: &str, request: Option<&str>) -> bool {
        let tx = self.t3.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(tx) = tx.filter(|t| !t.is_closed()) else {
            eprintln!("islands: thread binding loop not running; {action} on '{island}' fails so it can be retried");
            return false;
        };
        let probe = tx.clone();
        self.bindings.control_started(island, action, request, Arc::new(move || !probe.is_closed()));
        let job = binding::Job::Control {
            island: island.into(), thread: thread.into(), action: action.into(), request: request.map(str::to_owned),
        };
        if tx.send(job).is_ok() { return true }
        self.bindings.control_ended(island, request);
        false
    }
    pub fn remember(&self, all: &[(String, Map<String, Value>)]) {
        const MAX_CLOSED_SEEN: usize = 128;
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        for (id, o) in all { seen.insert(id.clone(), o.clone()); }
        let cap = all.len().saturating_add(MAX_CLOSED_SEEN);
        if seen.len() > cap {
            let active: std::collections::HashSet<&str> = all.iter().map(|(id, _)| id.as_str()).collect();
            let mut closed: Vec<(f64, String)> = seen.iter()
                .filter(|(id, _)| !active.contains(id.as_str()))
                .map(|(id, o)| (o.get("updated").and_then(Value::as_f64).unwrap_or(0.0), id.clone()))
                .collect();
            closed.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            let drop_n = seen.len().saturating_sub(cap);
            for (_, id) in closed.into_iter().take(drop_n) { seen.remove(&id); }
        }
    }
    /// The island as on disk now, else as last seen, else (a plan list) the copy kept at its last write: a list closed
    /// before the watcher ever saw it still has its title and content (bug note 2026-10-31T15-57-16).
    pub fn seen(&self, id: &str) -> Option<Map<String, Value>> {
        self.root.read(id)
            .or_else(|| self.seen.lock().unwrap_or_else(|e| e.into_inner()).get(id).cloned())
            .or_else(|| plan::list_of(id, None).and_then(|l| crate::goals::ops::kept(&self.root, l)))
    }
}

static HOST: OnceLock<Arc<Host>> = OnceLock::new();

/// The live app's host, once `live::start` ran; `None` in replays, lab modes and tests.
pub fn host() -> Option<Arc<Host>> { HOST.get().cloned() }
pub(crate) fn install(h: Arc<Host>) -> bool {
    let root = h.root.clone();
    let ok = HOST.set(h).is_ok();
    if ok {
        wake_items::drain(&root);
        // Toby, 14 Dec 22:42: Heimdall's work from an earlier run never stays on screen; the first pass writes it anew.
        if let Err(e) = assistant_work::clear(&root) { eprintln!("islands: Heimdall's work not cleared from Scheduled: {}", short_error(&e)) }
        // Bug note 2026-11-17T17-24-39: the done lines the old settle left go once; kept promises leave at once.
        let now = tools::now_s() as i64;
        match wake_items::clean_done_once(&root, now) {
            Ok(n) if n > 0 => eprintln!("islands: {n} done lines left Scheduled (once); each is kept in {}", root.0.join(wake_items::CLEANUP_BACKUP).display()),
            Ok(_) => {}
            Err(e) => eprintln!("islands: Scheduled done lines not cleaned: {}", short_error(&e)),
        }
        match kept_promises::settle(&root, now) {
            Ok(kept) => for (t, r) in kept { eprintln!("islands: promise '{t}' kept by '{r}'; it left Scheduled") },
            Err(e) => eprintln!("islands: kept promises not settled: {}", short_error(&e)),
        }
    }
    ok
}

/// An error's first line, bounded, for logs and lines to the agent.
pub fn short_error(e: &anyhow::Error) -> String {
    let t = format!("{e:#}");
    let first = t.lines().next().unwrap_or("").to_string();
    if first.chars().count() > 200 { first.chars().take(200).collect::<String>() + "…" } else { first }
}

/// Whether `thread` is a worker the relay manages directly (Toby, 14 Dec 18:10: only those reach his islands and
/// phone): `Some(true)` direct, `Some(false)` nested under another worker, `None` unknown, never to be read as direct.
/// From T3's record of ancestry (`t3::Workers::worker_surface`), no title or id guessed. Available once the agent's
/// binding loop has started and while its T3 workers live; `None` before that, in replays, lab modes and tests, and on a
/// failed read. For readers outside the islands (the phone's job list, notices); `surface` has the rules.
pub(crate) fn worker_surface(thread: &str) -> Option<bool> { surface::worker_surface(thread) }

pub use files::{user, user_cap};
#[cfg(test)]
pub use files::with_user;
// ---- end host ----

/// A picture an island can show: an absolute, `~/` or `file://` path (as the app reads it) to an existing file of at
/// most 200 MB whose first bytes are PNG, JPEG, GIF, WebP, HEIC/HEIF or TIFF. Anything else would draw as a broken
/// image, so writers leave it out.
pub fn picture(path: &str) -> bool {
    use std::io::Read;
    let t = path.trim();
    let decoded;
    let t = match t.strip_prefix("file://") {
        // As the app's URL reads it: percent escapes decoded.
        Some(rest) => { decoded = percent_decode(rest); decoded.as_str() }
        None => t,
    };
    let expanded = match t.strip_prefix("~/") {
        Some(rest) => match std::env::var_os("HOME") { Some(h) => std::path::PathBuf::from(h).join(rest), None => return false },
        None => std::path::PathBuf::from(t),
    };
    let p = expanded.as_path();
    if !p.is_absolute() { return false }
    let Ok(meta) = std::fs::metadata(p) else { return false };
    if !meta.is_file() || meta.len() < 12 || meta.len() > 200 << 20 { return false }
    let mut head = [0u8; 12];
    if std::fs::File::open(p).and_then(|mut f| f.read_exact(&mut head)).is_err() { return false }
    head.starts_with(b"\x89PNG")
        || head.starts_with(&[0xFF, 0xD8, 0xFF])
        || head.starts_with(b"GIF8")
        || (head.starts_with(b"RIFF") && &head[8..12] == b"WEBP")
        || (&head[4..8] == b"ftyp" && matches!(&head[8..12], b"heic" | b"heix" | b"mif1" | b"msf1" | b"avif"))
        || head.starts_with(b"II*\0")
        || head.starts_with(b"MM\0*")
}

/// Largest inline SVG icon (bytes).
pub const ICON_SVG_MAX: usize = 2048;

/// An island icon the app can draw safely, trimmed: an SF Symbol name (`ipad`, `film.stack`) or a tiny inline SVG
/// of plain shapes (`svg`, `g`, `path`, `circle`, `ellipse`, `rect`, `line`, `polyline`, `polygon`), at most
/// `ICON_SVG_MAX` bytes, with no scripts, styles, links, images, text or event attributes. `None` otherwise.
pub fn icon(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() { return None }
    if !t.starts_with('<') {
        let ok = t.len() <= 64 && t.split('.').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()));
        return ok.then(|| t.to_owned());
    }
    // An XML header is harmless and models write one: it goes.
    let t = match t.strip_prefix("<?xml") { Some(rest) => rest.split_once("?>").map_or("", |(_, r)| r).trim(), None => t };
    let lower = t.to_ascii_lowercase();
    if t.len() > ICON_SVG_MAX || !lower.starts_with("<svg") || !lower.ends_with("</svg>") { return None }
    // The one namespace allowed; after it, no colon anywhere (no `svg:style`, no `xlink:href`), no styles, links,
    // escapes, entities, comments or processing instructions.
    let bare = lower.replace(r#"xmlns="http://www.w3.org/2000/svg""#, "");
    if ["href", "url", "style", "script", "javascript", "<!", "<?", "&", "\\", ":"].iter().any(|bad| bare.contains(bad)) { return None }
    // No event attributes: no attribute name starting with "on" (after a space, tab, newline or quote).
    if bare.as_bytes().windows(3).any(|w| (w[0].is_ascii_whitespace() || w[0] == b'"' || w[0] == b'\'') && w[1] == b'o' && w[2] == b'n') { return None }
    const SHAPES: [&str; 9] = ["svg", "g", "path", "circle", "ellipse", "rect", "line", "polyline", "polygon"];
    let mut rest = bare.as_str();
    while let Some(i) = rest.find('<') {
        let tag = &rest[i + 1..];
        let name: String = tag.trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        if !SHAPES.contains(&name.as_str()) { return None }
        rest = &tag[tag.find('>')? + 1..];
    }
    Some(t.to_owned())
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) { out.push((h * 16 + l) as u8); i += 3; continue }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod icon_tests {
    #[test]
    fn icons_are_symbols_or_plain_shape_svgs() {
        assert_eq!(super::icon(" film.stack ").as_deref(), Some("film.stack"));
        assert_eq!(super::icon("ipad").as_deref(), Some("ipad"));
        for bad in ["Film Stack", "film..stack", "../x", "", "a".repeat(65).as_str()] { assert!(super::icon(bad).is_none(), "{bad}") }
        let ok = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><g><rect x="3" y="5" width="18" height="14" rx="2"/><path d="M7 5v14M17 5v14"/></g></svg>"#;
        assert_eq!(super::icon(ok).as_deref(), Some(ok));
        for bad in [
            r#"<svg viewBox="0 0 24 24"><script>alert(1)</script></svg>"#,
            r#"<svg viewBox="0 0 24 24"><image href="/etc/x.png"/></svg>"#,
            r#"<svg viewBox="0 0 24 24" onload="x()"><path d="M0 0"/></svg>"#,
            r#"<svg viewBox="0 0 24 24"><path style="fill:url(#a)" d="M0 0"/></svg>"#,
            r#"<svg viewBox="0 0 24 24"><text>Hi</text></svg>"#,
            r#"<svg viewBox="0 0 24 24"><path d="M0 0"/>"#,
            r#"<svg viewBox="0 0 24 24"><svg:style>*{}</svg:style></svg>"#,
            r#"<svg viewBox="0 0 24 24"><path d="M0 0" fill="\75rl(#a)"/></svg>"#,
            r#"<svg viewBox="0 0 24 24"><path d="a>b" onclick="x()"/></svg>"#,
            r#"<svg viewBox="0 0 24 24"><!-- hi --><path d="M0 0"/></svg>"#,
        ] { assert!(super::icon(bad).is_none(), "{bad}") }
        let xml = r#"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="8" fill="none" stroke="currentColor" stroke-width="2"/></svg>"#;
        assert!(super::icon(xml).is_some_and(|i| i.starts_with("<svg")), "an XML header is dropped, the icon kept");
        let big = format!("<svg viewBox=\"0 0 24 24\"><path d=\"{}\"/></svg>", "M1 1".repeat(600));
        assert!(super::icon(&big).is_none(), "too big");
    }
}

#[cfg(test)]
mod picture_tests {
    #[test]
    fn only_real_pictures_count() {
        let d = tempfile::tempdir().unwrap();
        let png = d.path().join("shot.png");
        std::fs::write(&png, b"\x89PNG\r\n\x1a\n0000000000").unwrap();
        let fake = d.path().join("fake.png");
        std::fs::write(&fake, b"not a picture at all").unwrap();
        assert!(super::picture(png.to_str().unwrap()));
        assert!(!super::picture(fake.to_str().unwrap()), "an image name is not enough");
        assert!(!super::picture(d.path().join("none").to_str().unwrap()), "a missing file");
        assert!(!super::picture(d.path().to_str().unwrap()), "a folder");
        assert!(!super::picture("shot.png"), "a relative path");
        assert!(super::picture(&format!("file://{}", png.display())), "a file URL, as the app reads it");
        let spaced = d.path().join("a shot.png");
        std::fs::copy(&png, &spaced).unwrap();
        assert!(super::picture(&format!("file://{}", spaced.display().to_string().replace(' ', "%20"))), "percent escapes decoded");
        assert_eq!(super::percent_decode("a%2"), "a%2");
        let home = std::env::var("HOME").unwrap();
        if let Ok(rest) = png.strip_prefix(&home) { assert!(super::picture(&format!("~/{}", rest.display()))) }
    }
}
