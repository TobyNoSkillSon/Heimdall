//! Panels (contract `panels/1`, Assistant/Plans/heimdall-panels-2026-12-13.md; docs/personal/panels.md).
//!
//! Toby, 13 Dec 2026 17:13: "let's introduce this generative UI into this entire ecosystem" … "it just does it."
//! 17:15: "Everything should be malleable ... just by talking." 17:17: "voice interface is not the best interface for
//! everything."
//!
//! A panel is one interactive page the agent shows on the Mac, the phone or both, composed from blocks (text, the
//! devices' capabilities, reports, actions) or made from a prepared report. The Mac owns every panel: its revision,
//! its shared state (what Toby typed or ticked on either device) and its place. A follow-up with the same id updates
//! the same panel and keeps his place; a scroll moves it on purpose. An action on a panel runs only when the panel
//! declared it, once per request id, and one result goes back to every device that shows the panel.
//!
//! The core (`Panels`) is pure and tested with a temporary folder; `live` holds the wiring to the islands viewer, the
//! phone's event stream and the menu.

use crate::capabilities::{Capabilities, Capability, Safety, Status};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

pub const CONTRACT: &str = "panels/1";
/// A request id is remembered this long: the same action sent again within it answers with the first result.
pub const DEDUP_SECONDS: f64 = 600.0;
/// A confirmation waits this long for its yes.
pub const CONFIRM_SECONDS: f64 = 120.0;
const MAX_BLOCKS: usize = 200;
const MAX_TEXT: usize = 4000;
const MAX_STATE_KEYS: usize = 64;
const MAX_STATE_BYTES: usize = 16 * 1024;
const KEEP_REVISIONS: u64 = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Device { Mac, Phone }

impl Device {
    pub fn parse(s: &str) -> Option<Device> {
        match s { "mac" => Some(Device::Mac), "phone" => Some(Device::Phone), _ => None }
    }
    pub fn name(self) -> &'static str { match self { Device::Mac => "mac", Device::Phone => "phone" } }
    fn spoken(self) -> &'static str { match self { Device::Mac => "on the Mac", Device::Phone => "on the phone" } }
}

/// An action a panel offers: its id, the words on its button and whether it runs at once or asks first.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PanelAction {
    pub id: String,
    pub label: String,
    #[serde(default = "safe")]
    pub safety: Safety,
}

fn safe() -> Safety { Safety::Safe }

/// One piece of a composed panel. `type` is text, capability, report, job, ask, action or group.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Block {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// A capability block: the capability's id (`mac.microphone`, `phone.camera`); drawn live from the inventory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability: Option<String>,
    /// A report block: a page or image on the Mac, opened as its own panel on the device it is pressed on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// A job or ask block: the island or job it stands for.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "ref")]
    pub reference: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<PanelAction>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Block>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// A prepared page or image on the Mac; never written to (a panel's copies live in its own folder).
    Path(String),
    Compose(Vec<Block>),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Panel {
    pub id: String,
    pub rev: u64,
    pub title: String,
    pub source: Source,
    #[serde(default)]
    pub actions: Vec<PanelAction>,
    /// What Toby set on the panel (fields, ticks, picks), shared by every device that shows it.
    #[serde(default)]
    pub state: Map<String, Value>,
    /// A place to move to, sent once with the revision that asked for it; `None` keeps each device's own place.
    #[serde(default)]
    pub anchor: Option<String>,
    /// Where it is open.
    #[serde(default)]
    pub devices: BTreeSet<Device>,
    #[serde(default)]
    pub confirm: Option<Pending>,
    pub updated: f64,
    /// A report panel's bundled copy: the revision whose `source-<pin>.html` (in the panel's own folder) every later
    /// revision is drawn from, until the agent shows or updates it again. The report file is read only then.
    #[serde(default)]
    pub pin: u64,
    /// The last revision that changed more than the shared state (`content_rev` on the wire): a page whose content
    /// revision is this one may take a newer revision's rev and state in place (`heimdallPanel.apply("revision")`).
    #[serde(default)]
    pub content: u64,
    /// The oldest page revision any device may still edit or act from: the last show or update.
    #[serde(default)]
    pub floor: u64,
    /// Per device, the oldest page revision it may edit from after another device's entry; a device's own entries
    /// never make its page stale (Save after a tick works from the page's first revision).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub floors: BTreeMap<Device, u64>,
    /// Made safe at load from a page saved without the host's policy (or with its report copy lost): the revision of
    /// that page, kept as `rev-<n>.html` and never pruned. Every entry and press on the panel must name a revision
    /// from then on, so a page from before still open on a device changes and runs nothing.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub legacy_from: u64,
}

fn is_zero(n: &u64) -> bool { *n == 0 }

impl Panel {
    /// A page at revision `rev` on `origin` has seen everything but its own entries since.
    pub fn fresh(&self, origin: Device, rev: u64) -> bool {
        rev <= self.rev && rev >= self.floor.max(self.floors.get(&origin).copied().unwrap_or(0))
    }
    /// The agent changed it (show, update): every page before this revision is stale.
    fn changed_by_agent(&mut self) { self.floor = self.rev; self.floors.clear(); self.content = self.rev; }
    /// A redraw that changes no entry (scroll, confirmation bar, capability rows): no page goes stale.
    fn redrawn(&mut self) { self.content = self.rev; }
    /// `origin`'s entry: the other devices' pages are stale until they take this revision.
    fn entered_by(&mut self, origin: Device) {
        for d in [Device::Mac, Device::Phone] { if d != origin { self.floors.insert(d, self.rev); } }
    }
    /// A report panel whose copy could not be taken back at an upgrade: it shows the inert page, offers no action and
    /// runs nothing until the agent shows or updates it (which bundles the report again and sets `pin`).
    pub fn inert(&self) -> bool { matches!(self.source, Source::Path(_)) && self.pin == 0 && self.legacy_from > 0 }
}

/// What an entry did: the change to deliver (none for an identical retry), the line for the agent (also an owed one
/// whose delivery failed before), and the panel's revision and state now.
#[derive(Clone, Debug)]
pub struct Entry {
    pub change: Option<Change>,
    pub notice: Option<String>,
    pub rev: u64,
    pub content_rev: u64,
    pub state: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pending {
    pub token: String,
    pub action: String,
    pub label: String,
    #[serde(default)]
    pub value: Value,
    pub origin: Device,
    pub until: f64,
}

/// What the Mac knows about where Toby is talking from when a panel is shown.
#[derive(Clone, Copy, Debug, Default)]
pub struct Reach {
    pub phone_connected: bool,
    /// The conversation is on the phone (the reply route).
    pub phone_route: bool,
    pub now: f64,
}

/// A panel to deliver: the rendered page and where it goes.
#[derive(Clone, Debug)]
pub struct Change {
    pub panel: Panel,
    pub html: String,
    pub to: Vec<Device>,
    /// The page keeps the place each device is at (false only for a scroll, a first show or a moved source).
    pub keep_place: bool,
    pub said: String,
}

/// A pressed action, from the Mac's viewer or the phone's `POST /v1/panel/action`.
#[derive(Clone, Debug, Deserialize, serde::Serialize)]
pub struct ActRequest {
    pub id: String,
    #[serde(default)]
    pub rev: u64,
    pub action: String,
    #[serde(default)]
    pub value: Value,
    #[serde(default)]
    pub label: Option<String>,
    pub request_id: String,
    pub origin: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ActResult {
    pub status: u16,
    pub ok: bool,
    pub text: String,
    pub request_id: String,
    pub origin: Device,
    pub panel: String,
    /// The same request answered again from memory.
    pub repeated: bool,
}

impl ActResult {
    pub fn event(&self) -> Value {
        json!({"id": self.panel, "request_id": self.request_id, "ok": self.ok, "text": self.text, "origin": self.origin.name(), "status": self.status})
    }
}

/// What an action does outside the panel. Live: the menu, the phone's event stream, Heimdall's notices.
pub trait Executor: Send + Sync {
    /// A Mac capability's action (`listening=on`, `microphone=<name>`, `open_settings:<pane>`): the line said back.
    fn mac(&self, capability: &Capability, action: &str) -> std::result::Result<String, String>;
    /// A phone capability's action, sent to the phone; the phone's next capability report shows what applied.
    fn phone(&self, capability: &Capability, action: &str, request_id: &str) -> std::result::Result<String, (u16, String)>;
    /// A line to Heimdall's agent (an agent-declared action, a change Toby made on a panel).
    fn notice(&self, text: &str) -> std::result::Result<(), String>;
}

/// Every panel, kept in `<data>/panels/` so a restart or the phone coming back finds them as they were.
pub struct Panels {
    dir: Option<PathBuf>,
    report_roots: Vec<PathBuf>,
    /// The lab's roots: a root that is a link (or not a folder) allows nothing.
    strict_roots: bool,
    pub panels: BTreeMap<String, Panel>,
    done: VecDeque<(f64, [u8;32], ActResult)>,
    /// Without a folder (tests): each panel's saved page and pinned copy.
    pages: BTreeMap<String, String>,
    pins: BTreeMap<String, String>,
    /// An entry's line to the agent whose delivery failed: sent with the next entry or identical retry.
    owed: BTreeMap<String, String>,
}

// Reserve before dispatch. A crash between an effect and its receipt must
// never repeat that effect. Neither the button value nor the reply is stored.
struct Receipt {
    db: rusqlite::Connection,
    key: [u8;32],
    hash: [u8;32],
}
impl Receipt {
    fn reserve(dir:&Path, req:&ActRequest, hash:[u8;32], now:f64) -> Result<(Self,Option<(bool,i64)>)> {
        use rusqlite::{OptionalExtension,params};
        use sha2::Digest;
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::create_dir_all(dir)?;
        let file=dir.canonicalize()?.join("receipts.sqlite");
        if let Err(e)=std::fs::OpenOptions::new().create_new(true).write(true).mode(0o600).open(&file) {
            if e.kind()!=std::io::ErrorKind::AlreadyExists {return Err(e.into())}
        }
        let mut db=rusqlite::Connection::open_with_flags(file,rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
        db.execute_batch("PRAGMA synchronous=FULL; CREATE TABLE IF NOT EXISTS actions(k BLOB PRIMARY KEY,h BLOB,at REAL,status INTEGER)")?;
        let key:[u8;32]=sha2::Sha256::digest(req.request_id.as_bytes()).into();
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM actions WHERE at<? AND status<>0",[now-DEDUP_SECONDS])?;
        let old=tx.query_row("SELECT h=?2,status FROM actions WHERE k=?1",params![key.as_slice(),hash.as_slice()],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        if old.is_none() {
            tx.execute("INSERT INTO actions VALUES(?,?,?,0)",params![key.as_slice(),hash.as_slice(),now])?;
        }
        tx.commit()?;
        Ok((Self{db,key,hash},old))
    }
    fn finish(&self,status:u16)->Result<()> {
        let sql=if matches!(status,400|403|404|503) {"DELETE FROM actions WHERE k=?1 AND h=?2 AND status=0 AND ?3>0"}
            else {"UPDATE actions SET status=?3 WHERE k=?1 AND h=?2 AND status=0"};
        ensure!(self.db.execute(sql,rusqlite::params![self.key.as_slice(),self.hash.as_slice(),status])?==1,"lost panel reservation");
        Ok(())
    }
}

impl Panels {
    pub fn new(dir: Option<PathBuf>) -> Panels {
        let report_roots=crate::islands::supervisor::REPORT_DIRS.iter().map(|d|heimdall_home::home_dir().join(d)).collect();
        Panels::with_roots(dir, report_roots, false)
    }

    /// Panels whose report sources must sit inside `roots`; `strict`: a root that is a link allows nothing.
    pub fn with_roots(dir: Option<PathBuf>, report_roots: Vec<PathBuf>, strict: bool) -> Panels {
        Panels::open(dir, report_roots, strict, &crate::capabilities::Live)
    }

    /// As `with_roots`, with the capabilities a panel saved before the host's policy is drawn again with at load.
    pub fn open(dir: Option<PathBuf>, report_roots: Vec<PathBuf>, strict: bool, caps: &dyn Capabilities) -> Panels {
        let mut p = Panels { dir, report_roots, strict_roots: strict, panels: BTreeMap::new(), done: VecDeque::new(),
            pages: BTreeMap::new(), pins: BTreeMap::new(), owed: BTreeMap::new() };
        p.load(caps);
        p
    }

    /// The report a path panel shows, bundled once by the existing report bundler, from inside a report folder only.
    fn bundle(&self, path: &str, title: &str) -> Result<String> {
        let real = Path::new(path).canonicalize().context("NOT_FOUND: source.path")?;
        let inside = self.report_roots.iter()
            .filter(|root| !self.strict_roots || std::fs::symlink_metadata(root).is_ok_and(|m| m.is_dir()))
            .filter_map(|root| root.canonicalize().ok())
            .any(|root| real.starts_with(root));
        ensure!(inside, "FORBIDDEN: interactive panels require an authored report in a report folder");
        report_page(&real, title)
    }

    /// The page of `p` at its revision, drawn from its blocks or its pinned report copy (`fresh_pin`: bundled now).
    fn draw(&self, p: &Panel, caps: &dyn Capabilities, fresh_pin: Option<&str>) -> Result<String> {
        let page = match (&p.source, fresh_pin) {
            (Source::Compose(blocks), _) => compose(&p.title, blocks, caps),
            (Source::Path(_), Some(page)) => page.to_string(),
            (Source::Path(_), None) => self.pinned(p)?,
        };
        Ok(inject(&page, p))
    }

    fn pinned(&self, p: &Panel) -> Result<String> {
        let stale = || anyhow::anyhow!("STALE: the report copy of '{}' is gone; show it again", p.id);
        match &self.dir {
            None => self.pins.get(&p.id).cloned().ok_or_else(stale),
            Some(dir) if p.pin > 0 => read_regular(&dir.join(&p.id).join(format!("source-{}.html", p.pin))).map_err(|_| stale()),
            Some(_) => Err(stale()),
        }
    }

    /// The page saved for the panel's current revision: the exact bytes the Mac's viewer and the phone were given.
    pub fn saved_page(&self, p: &Panel) -> Result<String> {
        match &self.dir {
            None => self.pages.get(&p.id).cloned().with_context(|| format!("NOT_FOUND: no page for '{}'", p.id)),
            Some(dir) => read_regular(&dir.join(&p.id).join(format!("rev-{}.html", p.rev))).with_context(|| format!("NOT_FOUND: no page for '{}' rev {}", p.id, p.rev)),
        }
    }

    /// Back after a restart: only panels whose folder, record and page for their revision are intact, and the Mac's
    /// page put back to that revision's bytes. A report is never read here. A panel saved without the host's policy
    /// (an earlier build: its own scripts ran, on both devices) or whose report copy is lost is made safe first
    /// (`upgrade`), before either device can be given its page again.
    fn load(&mut self, caps: &dyn Capabilities) {
        let Some(dir) = self.dir.clone() else { return };
        let Ok(list) = std::fs::read_dir(&dir) else { return };
        for e in list.flatten() {
            let Ok(name) = e.file_name().into_string() else { continue };
            if clean_id(&name).ok().as_deref() != Some(name.as_str()) || !e.file_type().is_ok_and(|t| t.is_dir()) { continue }
            let folder = dir.join(&name);
            let Some(mut p) = read_regular(&folder.join("panel.json")).ok().and_then(|b| serde_json::from_str::<Panel>(&b).ok()) else { continue };
            if p.id != name || p.rev == 0 { continue }
            let Ok(mut page) = read_regular(&folder.join(format!("rev-{}.html", p.rev))) else { continue };
            if let Source::Path(path) = &p.source { if !Path::new(path).is_absolute() { continue } }
            // Saved before revisions were tracked: every older page is stale.
            if p.floor == 0 { p.floor = p.rev }
            if p.content == 0 { p.content = p.rev }
            let mac = folder.join(format!("{name}.html"));
            // An inert panel's page (made at an earlier load) stays as it is: same revision, nothing recovered from it.
            let protected = trusted_page(&page) && match &p.source { Source::Compose(_) => true, Source::Path(_) => p.inert() || self.pinned(&p).is_ok() };
            if !protected {
                match self.upgrade(&mut p, &page, caps) {
                    Ok(html) => page = html,
                    // Fail closed: not loaded, so neither device is served it or acts on it, and the Mac's copy of the
                    // old page (its revision's file stays) is replaced by a page that runs nothing.
                    Err(_) => { let _ = write_atomic(&mac, INERT.as_bytes()); continue }
                }
            }
            if !p.devices.is_empty() && read_regular(&mac).ok().as_deref() != Some(page.as_str()) {
                let _ = write_atomic(&mac, page.as_bytes());
            }
            self.panels.insert(p.id.clone(), p);
        }
    }

    /// A panel loaded unprotected, made safe as one new revision before anything serves it. A composed panel is drawn
    /// again from its blocks under the host's policy. A report panel takes its report copy back out of its own last
    /// page only when that page is exactly what an earlier build saved around it (`recover_source`); otherwise it
    /// shows an inert page that runs nothing and offers nothing until the agent shows (or updates) it again. The
    /// report file itself is never read here. Its id, entries, actions, devices and earlier pages stay; a pending
    /// question goes, and every page before this revision is stale.
    fn upgrade(&mut self, p: &mut Panel, old_page: &str, caps: &dyn Capabilities) -> Result<String> {
        // An inert panel's page is never taken for a report copy (its page was tampered with if it is here at all).
        let was_inert = p.inert();
        let old = p.rev;
        p.rev += 1;
        p.confirm = None;
        p.anchor = None;
        if p.legacy_from == 0 { p.legacy_from = old }
        p.changed_by_agent();
        let copy = match &p.source {
            Source::Path(_) if !was_inert => recover_source(old_page, &p.id, old),
            _ => None,
        };
        p.pin = if copy.is_some() { p.rev } else { 0 };
        let html = match (&p.source, &copy) {
            (Source::Path(_), None) => inject(&placeholder(&p.title), p),
            _ => self.draw(p, caps, copy.as_deref())?,
        };
        self.save(p, &html, copy.as_deref())?;
        Ok(html)
    }

    /// A refused entry or press from the Mac's page (`stale`): the Mac's page file holds the stored revision's bytes
    /// again (its entries and selections as kept), for the viewer that shows it to read anew. No revision, line or
    /// effect; nothing for a panel that is not open on the Mac.
    pub fn mac_resync(&self, id: &str) -> Option<(PathBuf, String)> {
        let p = self.panels.get(id)?;
        if !p.devices.contains(&Device::Mac) { return None }
        let page = self.saved_page(p).ok()?;
        let path = self.page_path(id)?;
        if read_regular(&path).ok().as_deref() != Some(page.as_str()) { write_atomic(&path, page.as_bytes()).ok()?; }
        Some((path, p.title.clone()))
    }

    /// The lab's panels: `<data>/panels`, report sources only from `<data>/qr-reports/`.
    pub fn lab(data: &Path) -> Panels {
        Panels::with_roots(Some(data.join("panels")), vec![data.join("qr-reports")], true)
    }

    pub fn page_path(&self, id: &str) -> Option<PathBuf> {
        if clean_id(id).ok().as_deref() != Some(id) { return None }
        self.dir.as_ref().map(|d| d.join(id).join(format!("{id}.html")))
    }

    /// Draw and keep one revision: its page (and a freshly bundled report copy) before the record that names them.
    fn commit(&mut self, p: &Panel, caps: &dyn Capabilities, fresh_pin: Option<&str>) -> Result<String> {
        let html = self.draw(p, caps, fresh_pin)?;
        self.save(p, &html, fresh_pin)?;
        Ok(html)
    }

    /// Show and update bundle a report panel's file again; nothing else ever reads it.
    fn repin(&self, p: &mut Panel) -> Result<Option<String>> {
        match &p.source {
            Source::Path(path) => { let page = self.bundle(path, &p.title)?; p.pin = p.rev; Ok(Some(page)) }
            Source::Compose(_) => { p.pin = 0; Ok(None) }
        }
    }

    fn save(&mut self, p: &Panel, html: &str, fresh_pin: Option<&str>) -> Result<()> {
        let Some(dir) = self.dir.clone() else {
            if let Some(pin) = fresh_pin { self.pins.insert(p.id.clone(), pin.to_string()); }
            self.pages.insert(p.id.clone(), html.to_string());
            return Ok(())
        };
        let folder = dir.join(&p.id);
        std::fs::create_dir_all(&folder)?;
        if let Some(pin) = fresh_pin { write_atomic(&folder.join(format!("source-{}.html", p.pin)), pin.as_bytes())?; }
        write_atomic(&folder.join(format!("rev-{}.html", p.rev)), html.as_bytes())?;
        write_atomic(&folder.join(format!("{}.html", p.id)), html.as_bytes())?;
        write_atomic(&folder.join("panel.json"), &serde_json::to_vec_pretty(p)?)?;
        // The page an earlier build saved (`legacy_from`) is never pruned.
        if p.rev > KEEP_REVISIONS && p.rev - KEEP_REVISIONS != p.legacy_from {
            let _ = std::fs::remove_file(folder.join(format!("rev-{}.html", p.rev - KEEP_REVISIONS)));
        }
        // Only the copy the record names stays.
        if let Ok(list) = std::fs::read_dir(&folder) {
            let keep = format!("source-{}.html", p.pin);
            for f in list.flatten() {
                let n = f.file_name().to_string_lossy().into_owned();
                if n.starts_with("source-") && n.ends_with(".html") && n != keep { let _ = std::fs::remove_file(f.path()); }
            }
        }
        Ok(())
    }
    /// `panel {op: "show"}`: a new panel, or the same id again (an update that keeps the place).
    pub fn show(&mut self, args: &Value, reach: Reach, caps: &dyn Capabilities) -> Result<Change> {
        let source = source_of(args)?;
        let title = title_of(args, &source)?;
        let id = match args["id"].as_str() {
            Some(i) => clean_id(i)?,
            None => clean_id(&title)?,
        };
        let actions = actions_of(args)?;
        let target = args["target"].as_str().unwrap_or("auto");
        let (mut to, open_on, note) = targets(target, reach)?;
        let existed = self.panels.get(&id).cloned();
        let mut p = match existed.clone() {
            Some(mut p) => {
                p.rev += 1;
                p.title = title;
                p.source = source;
                p.confirm = None;
                if args.get("actions").is_some() { p.actions = actions }
                p
            }
            None => Panel { id: id.clone(), rev: 1, title, source, actions, state: Map::new(), anchor: None, devices: BTreeSet::new(), confirm: None, updated: reach.now,
                pin: 0, content: 0, floor: 0, floors: BTreeMap::new(), legacy_from: 0 },
        };
        // Shown again: it stays where it is open and goes where it is asked for now. A phone asked for while it is
        // away keeps the panel, so it arrives when the phone comes back (`panel_sync`, then `POST /v1/panel/get`).
        to.extend(p.devices.iter().copied().filter(|d| *d == Device::Mac || reach.phone_connected));
        to.sort();
        to.dedup();
        p.devices.extend(to.iter().copied());
        p.devices.extend(open_on);
        p.anchor = args["anchor"].as_str().map(clean_anchor).transpose()?;
        p.updated = reach.now;
        p.changed_by_agent();
        let keep_place = existed.is_some() && p.anchor.is_none();
        let fresh_pin = self.repin(&mut p)?;
        let html = self.commit(&p, caps, fresh_pin.as_deref())?;
        let mut said = format!("Panel '{}' (id {}, rev {}) {}", p.title, p.id, p.rev, where_(&to));
        if keep_place { said.push_str("; each device keeps its place") }
        if let Some(n) = note { said.push_str("; "); said.push_str(&n) }
        self.panels.insert(id, p.clone());
        Ok(Change { panel: p, html, to, keep_place, said: said + "." })
    }

    /// `panel {op: "update"}`: blocks changed by id, added or removed; the title, actions or target changed. The
    /// panel's state and each device's place are kept.
    pub fn update(&mut self, args: &Value, reach: Reach, caps: &dyn Capabilities) -> Result<Change> {
        let id = clean_id(args["id"].as_str().context("INVALID_ARGUMENT: id: update names the panel")?)?;
        let mut p = self.panels.get(&id).cloned().with_context(|| format!("NOT_FOUND: id: no panel '{id}'; show it first"))?;
        let patch = args.get("patch").cloned().unwrap_or(Value::Null);
        let mut changed = Vec::new();
        if let Some(t) = args["title"].as_str() { p.title = clean_title(t)?; changed.push("title".to_string()) }
        if args.get("actions").is_some() { p.actions = actions_of(args)?; changed.push("actions".into()) }
        if args.get("source").is_some() { p.source = source_of(args)?; changed.push("source".into()) }
        if !patch.is_null() {
            let Source::Compose(blocks) = &mut p.source else { bail!("INVALID_ARGUMENT: patch: '{id}' shows a file; change the file, or give a new source") };
            if let Some(list) = patch["blocks"].as_array() {
                for b in list {
                    let b = block_of(b)?;
                    let bid = b.id.clone();
                    if !replace_block(blocks, &b) { bail!("NOT_FOUND: patch.blocks: no block '{bid}' in '{id}'; use patch.append to add it") }
                    changed.push(format!("block {bid}"));
                }
            }
            if let Some(list) = patch["append"].as_array() {
                let under = patch["under"].as_str();
                for b in list {
                    let b = block_of(b)?;
                    ensure!(find_block(blocks, &b.id).is_none(), "INVALID_ARGUMENT: patch.append: '{}' is already in '{id}'", b.id);
                    changed.push(format!("added {}", b.id));
                    match under {
                        Some(g) => match find_block_mut(blocks, g) {
                            Some(group) if group.kind == "group" => group.children.push(b),
                            _ => bail!("NOT_FOUND: patch.under: no group '{g}' in '{id}'"),
                        },
                        None => blocks.push(b),
                    }
                }
            }
            if let Some(list) = patch["remove"].as_array() {
                for r in list.iter().filter_map(Value::as_str) {
                    ensure!(remove_block(blocks, r), "NOT_FOUND: patch.remove: no block '{r}' in '{id}'");
                    changed.push(format!("removed {r}"));
                }
            }
            ensure!(count(blocks) <= MAX_BLOCKS, "INVALID_ARGUMENT: patch: a panel holds at most {MAX_BLOCKS} blocks");
        }
        let mut to: Vec<Device> = p.devices.iter().copied().filter(|d| *d == Device::Mac || reach.phone_connected).collect();
        let mut note = None;
        if let Some(t) = args["target"].as_str() {
            let (more, open_on, n) = targets(t, reach)?;
            note = n;
            to.extend(more);
            to.sort();
            to.dedup();
            p.devices.extend(to.iter().copied());
            p.devices.extend(open_on);
            changed.push(format!("target {t}"));
        }
        if to.is_empty() { to.push(Device::Mac); p.devices.insert(Device::Mac); }
        ensure!(!changed.is_empty(), "INVALID_ARGUMENT: update changed nothing: give title, actions, source, target or patch");
        p.confirm = None;
        p.rev += 1;
        p.anchor = args["anchor"].as_str().map(clean_anchor).transpose()?;
        p.updated = reach.now;
        p.changed_by_agent();
        // An update is the agent's explicit refresh: a report panel takes the report as it is now.
        let fresh_pin = self.repin(&mut p)?;
        let html = self.commit(&p, caps, fresh_pin.as_deref())?;
        let mut said = format!("Panel '{}' updated to rev {} ({}) {}; the user's entries and place are kept", p.title, p.rev, changed.join(", "), where_(&to));
        if let Some(n) = note { said.push_str("; "); said.push_str(&n) }
        let keep_place = p.anchor.is_none();
        self.panels.insert(id, p.clone());
        Ok(Change { panel: p, html, to, keep_place, said: said + "." })
    }

    /// `panel {op: "scroll"}`: every device that shows it moves to the anchor (`#id`, `text:words`, `fraction:0.4`).
    pub fn scroll(&mut self, args: &Value, reach: Reach, caps: &dyn Capabilities) -> Result<Change> {
        let id = clean_id(args["id"].as_str().context("INVALID_ARGUMENT: id")?)?;
        let anchor = clean_anchor(args["anchor"].as_str().context("INVALID_ARGUMENT: anchor: #id, text:<words> or fraction:<0..1>")?)?;
        let mut p = self.panels.get(&id).cloned().with_context(|| format!("NOT_FOUND: id: no panel '{id}'"))?;
        p.rev += 1;
        p.anchor = Some(anchor.clone());
        p.updated = reach.now;
        p.redrawn();
        let to: Vec<Device> = p.devices.iter().copied().filter(|d| *d == Device::Mac || reach.phone_connected).collect();
        let html = self.commit(&p, caps, None)?;
        let said = format!("Panel '{}' moved to {anchor} {}.", p.title, where_(&to));
        self.panels.insert(id, p.clone());
        Ok(Change { panel: p, html, to, keep_place: false, said })
    }

    /// `panel {op: "close"}`: off every device; its folder stays, so it can be shown again as it was.
    pub fn close(&mut self, id: &str) -> Result<(Panel, String)> {
        let id = clean_id(id)?;
        let mut p = self.panels.get(&id).cloned().with_context(|| format!("NOT_FOUND: id: no panel '{id}'"))?;
        let was = p.devices.clone();
        p.devices.clear();
        p.confirm = None;
        if let Some(dir) = &self.dir {
            let _ = std::fs::create_dir_all(dir.join(&id));
            write_atomic(&dir.join(&id).join("panel.json"), &serde_json::to_vec_pretty(&p)?)?;
        }
        self.panels.insert(id.clone(), p.clone());
        let to: Vec<Device> = was.into_iter().collect();
        Ok((p, format!("Panel '{id}' closed {}.", where_(&to))))
    }

    /// Toby typed, ticked or picked something on a panel: kept in its shared state, the other devices get the new
    /// revision (each keeps its place) and the agent hears one line. `rev`: the page's revision (None from an older
    /// client). A differing entry from a page that missed another device's entry or the agent's change is refused
    /// (409 `STALE`); an entry the state already holds (a retry) changes nothing and makes no new revision or line,
    /// apart from a line whose delivery failed before (`owe`).
    pub fn input_at(&mut self, id: &str, change: &Value, origin: Device, rev: Option<u64>, now: f64, caps: &dyn Capabilities) -> Result<Entry> {
        let id = clean_id(id)?;
        let mut p = self.panels.get(&id).cloned().with_context(|| format!("NOT_FOUND: id: no panel '{id}'"))?;
        ensure!(p.devices.contains(&origin), "FORBIDDEN: the panel '{id}' is not open {}", origin.spoken());
        // A page from before the panel was made safe names no revision (or an older one, refused below), and an inert
        // panel keeps nothing new, retries included.
        ensure!(rev.is_some() || p.legacy_from == 0, "STALE: the panel '{id}' was made safe after an update (now rev {}); nothing was set", p.rev);
        ensure!(!p.inert(), "STALE: the panel '{id}' must be shown again before anything on it is set; nothing was set");
        let change = change.as_object().context("INVALID_ARGUMENT: change: an object of field: value")?;
        ensure!(!change.is_empty(), "INVALID_ARGUMENT: change: empty");
        let mut parts = Vec::new();
        let mut same = true;
        for (k, v) in change {
            ensure!(!k.is_empty() && k.len() <= 64 && !k.starts_with("__"), "INVALID_ARGUMENT: change: field names are 1 to 64 characters");
            ensure!(matches!(v, Value::String(_) | Value::Bool(_) | Value::Number(_) | Value::Null | Value::Array(_)), "INVALID_ARGUMENT: change.{k}: a string, number, true/false, list or null");
            same &= if v.is_null() { !p.state.contains_key(k) } else { p.state.get(k) == Some(v) };
            parts.push(format!("{k} = {}", short(v)));
        }
        if same {
            return Ok(Entry { change: None, notice: self.owed.remove(&id), rev: p.rev, content_rev: p.content, state: p.state });
        }
        if let Some(r) = rev {
            ensure!(p.fresh(origin, r), "STALE: the panel '{id}' changed since rev {r} (now rev {}); nothing was set", p.rev);
        }
        for (k, v) in change {
            if v.is_null() { p.state.remove(k); } else { p.state.insert(k.clone(), v.clone()); }
        }
        ensure!(p.state.len() <= MAX_STATE_KEYS, "INVALID_ARGUMENT: change: a panel keeps at most {MAX_STATE_KEYS} fields");
        ensure!(Value::Object(p.state.clone()).to_string().len() <= MAX_STATE_BYTES, "INVALID_ARGUMENT: change: the panel's fields are over 16 KB");
        // A pending question changed under it: the bar goes from every device, the one that typed included.
        let unasked = p.confirm.take().is_some();
        p.rev += 1;
        p.anchor = None;
        p.updated = now;
        p.entered_by(origin);
        if unasked { p.redrawn() }
        let html = self.commit(&p, caps, None)?;
        let to: Vec<Device> = p.devices.iter().copied().filter(|d| unasked || *d != origin).collect();
        let line = format!("The user set {} on the panel '{}' {}.", parts.join(", "), p.title, origin.spoken());
        let notice = match self.owed.remove(&id) { Some(o) => format!("{o} {line}"), None => line.clone() };
        self.panels.insert(id, p.clone());
        let (rev, content_rev, state) = (p.rev, p.content, p.state.clone());
        Ok(Entry { change: Some(Change { panel: p, html, to, keep_place: true, said: line }), notice: Some(notice), rev, content_rev, state })
    }

    /// An entry from a client that sends no revision (`input_at` with `rev: None`): the change to deliver (none for an
    /// identical retry) and the line for the agent (empty when there is none).
    pub fn input(&mut self, id: &str, change: &Value, origin: Device, now: f64, caps: &dyn Capabilities) -> Result<(Option<Change>, String)> {
        let e = self.input_at(id, change, origin, None, now, caps)?;
        Ok((e.change, e.notice.unwrap_or_default()))
    }

    /// The agent did not get an entry's line: it goes with the next entry on the panel or its retry.
    pub fn owe(&mut self, id: &str, line: String) {
        if let Ok(id) = clean_id(id) { self.owed.insert(id, line); }
    }

    /// A pressed action: checked against what the panel declares, run once per request id, answered once. The change
    /// (a confirmation shown or cleared, a report opened) is delivered by the caller.
    pub fn act(&mut self, req: &ActRequest, now: f64, caps: &dyn Capabilities, exec: &dyn Executor, reach: Reach) -> (ActResult, Option<Change>) {
        let origin = Device::parse(&req.origin);
        let fail = |status: u16, text: String, origin: Device| ActResult { status, ok: false, text, request_id: req.request_id.clone(), origin, panel: req.id.clone(), repeated: false };
        let Some(origin) = origin else { return (fail(400, "INVALID_ARGUMENT: origin: mac or phone".into(), Device::Mac), None) };
        if req.request_id.trim().is_empty() || req.request_id.len() > 128 {
            return (fail(400, "INVALID_ARGUMENT: request_id: 1 to 128 characters".into(), origin), None);
        }
        use sha2::Digest;
        let hash:[u8;32]=sha2::Sha256::digest(serde_json::to_vec(req).expect("serializable panel action")).into();
        while self.done.front().is_some_and(|(at,_,_)| now-at>DEDUP_SECONDS) {self.done.pop_front();}
        if let Some((_,prior,r))=self.done.iter().find(|(_,_,r)| r.request_id==req.request_id) {
            if prior!=&hash {
                return (fail(409,"CONFLICT: request_id already used for a different action".into(),origin),None)
            }
            return (ActResult { repeated:true,..r.clone() },None)
        }
        let receipt=if let Some(dir)=&self.dir {
            match Receipt::reserve(dir,req,hash,now) {
                Ok((ticket,None))=>Some(ticket),
                Ok((_,Some((false,_))))=>return (fail(409,"CONFLICT: request_id already used for a different action".into(),origin),None),
                Ok((_,Some((true,status))))=>{
                    let (status,message)=match status {
                        0=>(409,"UNKNOWN: prior action may have run. Check its effect before retrying."),
                        200=>(200,"Already accepted."),
                        409=>(409,"Already handled. Check the current panel."),
                        _=>(status as u16,"Prior action failed. Check its effect before retrying."),
                    };
                    return (ActResult{ok:status==200,repeated:true,..fail(status,message.into(),origin)},None)
                }
                Err(_)=>return (fail(500,"Could not reserve action. Nothing ran.".into(),origin),None),
            }
        } else {None};
        let (result, change) = self.act_once(req, origin, now, caps, exec, reach);
        let result = result.unwrap_or_else(|(s, t)| fail(s, t, origin));
        if let Some(ticket)=receipt {
            if ticket.finish(result.status).is_err() {
                return (fail(500,"UNKNOWN: could not record action result. Check before retrying.".into(),origin),change)
            }
        }
        // A refusal for a wrong request is not remembered (the page may send it right); everything that ran is.
        if result.ok || result.status == 409 {
            self.done.push_back((now,hash,result.clone()));
            while self.done.len()>500 {self.done.pop_front();}
        }
        (result, change)
    }

    #[allow(clippy::type_complexity)]
    fn act_once(&mut self, req: &ActRequest, origin: Device, now: f64, caps: &dyn Capabilities, exec: &dyn Executor, reach: Reach) -> (std::result::Result<ActResult, (u16, String)>, Option<Change>) {
        let Ok(id) = clean_id(&req.id) else { return (Err((400, "INVALID_ARGUMENT: id".into())), None) };
        let Some(mut p) = self.panels.get(&id).cloned() else { return (Err((404, format!("NOT_FOUND: no panel '{id}'"))), None) };
        if !p.devices.contains(&origin) { return (Err((403, format!("FORBIDDEN: the panel '{id}' is not open {}", origin.spoken()))), None) }
        // Fail closed after an upgrade: a page from before names no revision; a report panel without its copy shows
        // an inert page until the agent shows it again, so nothing it declared runs before then.
        if p.legacy_from > 0 && req.rev == 0 {
            return (Err((409, format!("STALE: the panel '{id}' was made safe after an update (now rev {}); nothing ran", p.rev))), None)
        }
        if p.inert() || (matches!(p.source, Source::Path(_)) && self.pinned(&p).is_err()) {
            return (Err((409, format!("STALE: the panel '{id}' must be shown again before anything on it runs; nothing ran"))), None)
        }
        let ok = |text: String, status: u16| ActResult { status, ok: true, text, request_id: req.request_id.clone(), origin, panel: id.clone(), repeated: false };
        let who = origin.spoken();

        // A yes or no to a confirmation the panel is showing.
        if let Some(token) = req.action.strip_prefix("confirm:").or_else(|| req.action.strip_prefix("cancel:")) {
            let yes = req.action.starts_with("confirm:");
            let Some(pending) = p.confirm.clone().filter(|c| c.token == token) else {
                return (Err((409, "STALE: that confirmation is no longer shown".into())), None);
            };
            p.confirm = None;
            p.rev += 1;
            p.anchor = None;
            let change = self.rerender(p.clone(), now, caps, reach, "confirmation cleared");
            if change.is_none() { return (Err((500, "Could not save confirmation. No action ran.".into())), None) }
            if !yes { return (Ok(ok(format!("'{}' not done.", pending.label), 200)), change) }
            if now > pending.until { return (Err((409, format!("STALE: the confirmation for '{}' ran out; press it again", pending.label))), change) }
            if !matches!(declared(&p, &pending.action, caps), Some((label, Safety::Confirm)) if label == pending.label) {
                return (Err((409, "STALE: action changed before confirmation".into())), change)
            }
            let both = if pending.origin == origin { who.to_string() } else { format!("{}, confirmed {who}", pending.origin.spoken()) };
            let r = self.run(&p, &pending.action, &pending.value, &pending.label, &both, &req.request_id, caps, exec);
            // Only a proven pre-dispatch refusal can restore this same consent challenge.
            if matches!(r, Err((503, _))) {
                p.confirm = Some(pending);
                p.rev += 1;
                let restored = self.rerender(p, now, caps, reach, "offline before dispatch");
                if restored.is_none() {
                    return (Err((409, "Offline. No action ran. Request a new confirmation.".into())), change)
                }
                return (r.map(|t| ok(t, 200)), restored)
            }
            return (r.map(|t| ok(t, 200)), change);
        }

        let Some((label, safety)) = declared(&p, &req.action, caps) else {
            let status = if req.rev != 0 && req.rev < p.rev { 409 } else { 400 };
            let why = if status == 409 { format!("STALE: '{}' is not on rev {} of '{id}' any more", req.action, p.rev) } else { format!("REFUSED: '{}' is not an action this panel offers", req.action) };
            return (Err((status, why)), None);
        };
        // A page that missed the agent's change or another device's entry presses nothing; its own entries since do
        // not make it stale. A request without a revision (an older client) is taken as before.
        if req.rev != 0 && !p.fresh(origin, req.rev) {
            return (Err((409, format!("STALE: the panel '{id}' changed since rev {} (now rev {}); look again before pressing '{}'", req.rev, p.rev, label))), None);
        }
        // The confirmation must describe the declared operation, never a caller-supplied label.
        let label = if safety == Safety::Confirm { label } else {
            req.label.clone().filter(|l| !l.trim().is_empty() && l.len() <= 60).unwrap_or(label)
        };
        if safety == Safety::Confirm {
            let token = uuid::Uuid::new_v4().simple().to_string();
            p.confirm = Some(Pending { token, action: req.action.clone(), label: label.clone(), value: req.value.clone(), origin, until: now + CONFIRM_SECONDS });
            p.rev += 1;
            p.anchor = None;
            // Fail closed: a question goes only on a page where no script but the host's can answer it.
            if !self.draw(&p, caps, None).is_ok_and(|h| trusted_page(&h)) {
                return (Err((409, "REFUSED: this panel cannot show a trusted confirmation; nothing ran".into())), None)
            }
            let change = self.rerender(p, now, caps, reach, "asks to confirm");
            if change.is_none() { return (Err((500, "Could not save the confirmation request".into())), None) }
            return (Err((409, format!("CONFIRM_NEEDED: '{label}' waits for the user's confirmation on the panel"))), change);
        }
        // A report block opens that report as its own panel, on the device it was pressed on.
        if let Some(bid) = req.action.strip_prefix("open:") {
            let Source::Compose(blocks) = &p.source else { return (Err((400, "REFUSED".into())), None) };
            let Some(path) = find_block(blocks, bid).and_then(|b| b.path.clone()) else { return (Err((404, "NOT_FOUND: report".into())), None) };
            let target = origin.name();
            let r = self.show(&json!({"id": format!("{id}-{}", clean_id(bid).unwrap_or_default()), "source": {"path": path}, "title": label, "target": target}), reach, caps);
            return match r {
                Ok(c) => (Ok(ok(format!("Opened '{label}' {who}."), 200)), Some(c)),
                Err(e) => (Err((422, e.to_string())), None),
            };
        }
        let r = self.run(&p, &req.action, &req.value, &label, who, &req.request_id, caps, exec);
        (r.map(|t| ok(t, 200)), None)
    }

    /// A new revision that changes no entry (a confirmation shown or cleared, capability rows): drawn from the
    /// blocks or the pinned report copy, never from the report file.
    fn rerender(&mut self, mut p: Panel, now: f64, caps: &dyn Capabilities, reach: Reach, why: &str) -> Option<Change> {
        p.redrawn();
        let html = self.commit(&p, caps, None).ok()?;
        let to: Vec<Device> = p.devices.iter().copied().filter(|d| *d == Device::Mac || reach.phone_connected).collect();
        let said = format!("Panel '{}' rev {}: {why}.", p.title, p.rev);
        let mut p = p;
        p.updated = now;
        self.panels.insert(p.id.clone(), p.clone());
        Some(Change { panel: p, html, to, keep_place: true, said })
    }

    #[allow(clippy::too_many_arguments)]
    fn run(&self, p: &Panel, action: &str, value: &Value, label: &str, who: &str, request_id: &str, caps: &dyn Capabilities, exec: &dyn Executor) -> std::result::Result<String, (u16, String)> {
        if let Some(rest) = action.strip_prefix("cap:") {
            let (cid, aid) = rest.split_once(':').ok_or((400, "INVALID_ARGUMENT: action".to_string()))?;
            let c = caps.get(cid).ok_or((404, format!("NOT_FOUND: no capability {cid}")))?;
            match c.status {
                Status::Offline => return Err((503, format!("OFFLINE: {} is offline{}", c.label, c.reason.as_deref().map(|r| format!(" ({r})")).unwrap_or_default()))),
                Status::HardwareAbsent | Status::OsLimit | Status::NotBuilt => return Err((409, format!("UNAVAILABLE: {}: {}", c.label, c.reason.clone().unwrap_or_else(|| "not available".into())))),
                _ => {}
            }
            ensure_listed(&c, aid)?;
            return match c.device.as_str() {
                "phone" => exec.phone(&c, aid, request_id),
                _ => exec.mac(&c, aid).map_err(|e| (422, e)),
            };
        }
        let value = match value { Value::Null => String::new(), Value::String(s) => format!(": {}", one_line(s, 300)), v => format!(": {}", one_line(&v.to_string(), 300)) };
        exec.notice(&format!("The user chose '{label}' on the panel '{}' {who} (panel {}, action {action}){value}.", p.title, p.id)).map_err(|e| (502, e))?;
        Ok(format!("'{label}' sent to Heimdall."))
    }

    /// `panel_sync`: each open panel and its revision, for a device that comes back.
    pub fn sync(&self, device: Device) -> Value {
        let ids: Vec<Value> = self.panels.values().filter(|p| p.devices.contains(&device)).map(|p| json!({"id": p.id, "rev": p.rev})).collect();
        json!({"ids": ids})
    }

    fn phone_event(&self, id: &str, caps: &dyn Capabilities, now: f64) -> Result<Value> {
        let p = self.panels.get(id).context("NOT_FOUND: no such panel")?;
        ensure!(p.devices.contains(&Device::Phone), "FORBIDDEN: panel is not open on the phone");
        self.event_of(id, caps, now)
    }

    /// `POST /v1/panel/get`: the panel as its event, for a device that missed it: the page saved for its revision,
    /// byte for byte what the Mac's viewer shows, never drawn again.
    pub fn event_of(&self, id: &str, _caps: &dyn Capabilities, now: f64) -> Result<Value> {
        let p = self.panels.get(id).with_context(|| format!("NOT_FOUND: no panel '{id}'"))?;
        let html = self.saved_page(p)?;
        Ok(event(p, &html, true, now))
    }
}

/// A panel's event for the phone (`panel`).
pub fn event(p: &Panel, html: &str, keep_place: bool, now: f64) -> Value {
    // An inert panel offers nothing (its actions are kept for when it is shown again).
    let actions = if p.inert() { Vec::new() } else { p.actions.clone() };
    let mut v = json!({"id": p.id, "rev": p.rev, "title": p.title, "type": "html", "html": html, "keep_place": keep_place,
        "actions": actions, "state": p.state, "contract": CONTRACT, "presentation": "inline", "at": now, "content_rev": p.content});
    if let Some(a) = &p.anchor { v["anchor"] = json!(a) }
    v
}

fn ensure_listed(c: &Capability, aid: &str) -> std::result::Result<(), (u16, String)> {
    if c.actions.iter().any(|a| a.id == aid) { Ok(()) } else { Err((409, format!("STALE: {} no longer offers '{aid}'", c.label))) }
}

/// The label and safety of an action the panel declares: its own actions, its action blocks, and the actions of the
/// capabilities it shows (`cap:<capability>:<action>`), as the inventory offers them now.
fn declared(p: &Panel, action: &str, caps: &dyn Capabilities) -> Option<(String, Safety)> {
    if let Some(a) = p.actions.iter().find(|a| a.id == action) { return Some((a.label.clone(), a.safety)) }
    let Source::Compose(blocks) = &p.source else { return None };
    let mut found = None;
    walk(blocks, &mut |b| {
        if found.is_some() { return }
        if let Some(a) = b.action.as_ref().filter(|a| a.id == action) { found = Some((a.label.clone(), a.safety)) }
        if b.kind == "report" && action == format!("open:{}", b.id) { found = Some((b.text.clone().unwrap_or_else(|| "Open".into()), Safety::Safe)) }
        if let (Some(cid), Some(rest)) = (b.capability.as_deref(), action.strip_prefix("cap:")) {
            if let Some((c, aid)) = rest.split_once(':').filter(|(c, _)| *c == cid) {
                let _ = c;
                found = caps.get(cid).and_then(|cap| cap.actions.iter().find(|a| a.id == aid).map(|a| (format!("{}: {}", cap.label, a.label), a.safety)));
            }
        }
    });
    found
}

fn walk(blocks: &[Block], f: &mut dyn FnMut(&Block)) {
    for b in blocks { f(b); walk(&b.children, f) }
}

fn count(blocks: &[Block]) -> usize { blocks.iter().map(|b| 1 + count(&b.children)).sum() }

fn find_block<'a>(blocks: &'a [Block], id: &str) -> Option<&'a Block> {
    blocks.iter().find_map(|b| if b.id == id { Some(b) } else { find_block(&b.children, id) })
}

fn find_block_mut<'a>(blocks: &'a mut [Block], id: &str) -> Option<&'a mut Block> {
    for b in blocks.iter_mut() {
        if b.id == id { return Some(b) }
        if let Some(f) = find_block_mut(&mut b.children, id) { return Some(f) }
    }
    None
}

fn replace_block(blocks: &mut [Block], new: &Block) -> bool {
    match find_block_mut(blocks, &new.id) { Some(b) => { *b = new.clone(); true } None => false }
}

fn remove_block(blocks: &mut Vec<Block>, id: &str) -> bool {
    if let Some(i) = blocks.iter().position(|b| b.id == id) { blocks.remove(i); return true }
    blocks.iter_mut().any(|b| remove_block(&mut b.children, id))
}

const KINDS: [&str; 7] = ["text", "capability", "report", "job", "ask", "action", "group"];

fn block_of(v: &Value) -> Result<Block> {
    let b: Block = serde_json::from_value(v.clone()).map_err(|e| anyhow::anyhow!("INVALID_ARGUMENT: block: {e}"))?;
    check_block(&b)?;
    Ok(b)
}

fn check_block(b: &Block) -> Result<()> {
    ensure!(clean_id(&b.id).is_ok_and(|i| i == b.id), "INVALID_ARGUMENT: block id '{}': letters, digits, - and _ only, at most 48", b.id);
    ensure!(KINDS.contains(&b.kind.as_str()), "INVALID_ARGUMENT: block '{}': type is one of {}", b.id, KINDS.join(", "));
    ensure!(b.text.as_ref().is_none_or(|t| t.chars().count() <= MAX_TEXT), "INVALID_ARGUMENT: block '{}': text over {MAX_TEXT} characters", b.id);
    match b.kind.as_str() {
        "capability" => ensure!(b.capability.as_ref().is_some_and(|c| c.starts_with("mac.") || c.starts_with("phone.")), "INVALID_ARGUMENT: block '{}': capability names a mac.* or phone.* id (the capabilities tool lists them)", b.id),
        "report" => {
            let p = b.path.as_deref().context(format!("INVALID_ARGUMENT: block '{}': report needs path", b.id))?;
            ensure!(Path::new(p).is_absolute(), "INVALID_ARGUMENT: block '{}': path is absolute", b.id);
        }
        "action" => {
            let a = b.action.as_ref().context(format!("INVALID_ARGUMENT: block '{}': action needs action {{id, label, safety}}", b.id))?;
            check_action(a)?;
        }
        "text" => ensure!(b.text.is_some(), "INVALID_ARGUMENT: block '{}': text needs text", b.id),
        _ => {}
    }
    ensure!(b.kind == "group" || b.children.is_empty(), "INVALID_ARGUMENT: block '{}': only a group holds children", b.id);
    for c in &b.children { check_block(c)? }
    Ok(())
}

fn check_action(a: &PanelAction) -> Result<()> {
    ensure!(!a.id.is_empty() && a.id.len() <= 64 && a.id.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)),
        "INVALID_ARGUMENT: action id '{}': letters, digits, - _ . only", a.id);
    ensure!(!["cap", "open", "confirm", "cancel", "panel"].iter().any(|p| a.id.starts_with(&format!("{p}:")) || a.id.starts_with("panel.")), "INVALID_ARGUMENT: action id '{}' is reserved", a.id);
    ensure!(!a.label.trim().is_empty() && a.label.chars().count() <= 40, "INVALID_ARGUMENT: action '{}': a label of 1 to 40 characters", a.id);
    Ok(())
}

fn actions_of(args: &Value) -> Result<Vec<PanelAction>> {
    let Some(v) = args.get("actions").filter(|v| !v.is_null()) else { return Ok(vec![]) };
    let list: Vec<PanelAction> = serde_json::from_value(v.clone()).map_err(|e| anyhow::anyhow!("INVALID_ARGUMENT: actions: {e}"))?;
    ensure!(list.len() <= 12, "INVALID_ARGUMENT: actions: at most 12");
    for a in &list { check_action(a)? }
    Ok(list)
}

fn source_of(args: &Value) -> Result<Source> {
    let s = args.get("source").context("INVALID_ARGUMENT: source: {path} or {compose: [blocks]}")?;
    if let Some(p) = s["path"].as_str() {
        let p = expand_home(p);
        ensure!(Path::new(&p).is_absolute(), "INVALID_ARGUMENT: source.path: an absolute path");
        ensure!(Path::new(&p).is_file(), "NOT_FOUND: source.path: no file at {p}");
        return Ok(Source::Path(p));
    }
    let list = s["compose"].as_array().context("INVALID_ARGUMENT: source: {path} or {compose: [blocks]}")?;
    ensure!(!list.is_empty(), "INVALID_ARGUMENT: source.compose: at least one block");
    let blocks = list.iter().map(block_of).collect::<Result<Vec<_>>>()?;
    ensure!(count(&blocks) <= MAX_BLOCKS, "INVALID_ARGUMENT: source.compose: at most {MAX_BLOCKS} blocks");
    let mut seen = BTreeSet::new();
    let mut dup = None;
    walk(&blocks, &mut |b| if !seen.insert(b.id.clone()) { dup = Some(b.id.clone()) });
    if let Some(d) = dup { bail!("INVALID_ARGUMENT: source.compose: two blocks are '{d}'") }
    Ok(Source::Compose(blocks))
}

fn expand_home(p: &str) -> String {
    let p = p.strip_prefix("file://").unwrap_or(p);
    match p.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join(rest).to_string_lossy().into_owned(),
        None => p.to_string(),
    }
}

fn title_of(args: &Value, source: &Source) -> Result<String> {
    match (args["title"].as_str(), source) {
        (Some(t), _) => clean_title(t),
        (None, Source::Path(p)) => clean_title(Path::new(p).file_stem().and_then(|s| s.to_str()).unwrap_or("Report")),
        (None, Source::Compose(_)) => bail!("INVALID_ARGUMENT: title: a composed panel needs a title"),
    }
}

fn clean_title(t: &str) -> Result<String> {
    let t: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
    ensure!(!t.is_empty(), "INVALID_ARGUMENT: title: empty");
    Ok(t.chars().take(60).collect())
}

pub fn clean_id(s: &str) -> Result<String> {
    let id: String = s.trim().to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '-' }).collect();
    let id = id.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    ensure!(!id.is_empty(), "INVALID_ARGUMENT: id: letters or digits");
    Ok(id.chars().take(48).collect::<String>().trim_end_matches('-').to_string())
}

fn clean_anchor(a: &str) -> Result<String> {
    let a = a.trim();
    if let Some(f) = a.strip_prefix("fraction:") {
        let x: f64 = f.trim().parse().map_err(|_| anyhow::anyhow!("INVALID_ARGUMENT: anchor: fraction:<0..1>"))?;
        ensure!((0.0..=1.0).contains(&x), "INVALID_ARGUMENT: anchor: fraction:<0..1>");
        return Ok(format!("fraction:{x}"));
    }
    ensure!((a.starts_with('#') && a.len() > 1) || (a.starts_with("text:") && a.len() > 5), "INVALID_ARGUMENT: anchor: #id, text:<words> or fraction:<0..1>");
    Ok(a.chars().take(200).collect())
}

/// Where a show goes now, where it stays open, and what to say. `auto` follows the conversation: the phone when Toby
/// talks on it and it is connected, else the Mac. A phone asked for by name that is not connected is said, the Mac
/// shows it, and the panel stays open for the phone, which gets it when it comes back.
fn targets(target: &str, reach: Reach) -> Result<(Vec<Device>, Vec<Device>, Option<String>)> {
    let phone_off = "the phone is not connected, so the Mac shows it; the phone gets it when it reconnects";
    Ok(match target {
        "auto" => (vec![if reach.phone_route && reach.phone_connected { Device::Phone } else { Device::Mac }], vec![], None),
        "mac" => (vec![Device::Mac], vec![], None),
        "phone" if reach.phone_connected => (vec![Device::Phone], vec![], None),
        "phone" => (vec![Device::Mac], vec![Device::Phone], Some(phone_off.into())),
        "both" if reach.phone_connected => (vec![Device::Mac, Device::Phone], vec![], None),
        "both" => (vec![Device::Mac], vec![Device::Phone], Some(phone_off.into())),
        t => bail!("INVALID_ARGUMENT: target '{t}': auto, mac, phone or both"),
    })
}

fn where_(to: &[Device]) -> &'static str {
    match to { [Device::Mac] => "on the Mac", [Device::Phone] => "on the phone", [] => "nowhere (not open)", _ => "on the Mac and the phone" }
}

fn short(v: &Value) -> String { match v { Value::String(s) => one_line(s, 80), v => one_line(&v.to_string(), 80) } }

fn one_line(s: &str, max: usize) -> String {
    let s: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() <= max { s } else { s.chars().take(max).collect::<String>() + "…" }
}

/// A panel's own file: a regular file, never followed through a link.
fn read_regular(path: &Path) -> Result<String> {
    ensure!(std::fs::symlink_metadata(path)?.file_type().is_file(), "not a regular file");
    Ok(String::from_utf8(std::fs::read(path)?)?)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

// ---- rendering ----

const CSP: &str = "default-src 'none'; img-src data:; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'none'; form-action 'none'";

/// A panel's page drawn straight from its source, the report file read now (lab and tests; the registry draws report
/// panels from their pinned copy and serves saved revisions).
pub fn render(p: &Panel, caps: &dyn Capabilities, _bundle: bool) -> Result<String> {
    let page = match &p.source {
        Source::Compose(blocks) => compose(&p.title, blocks, caps),
        Source::Path(path) => report_page(Path::new(path), &p.title)?,
    };
    Ok(inject(&page, p))
}

#[cfg(not(feature = "public"))]
fn report_page(path: &Path, title: &str) -> Result<String> {
    let a = crate::remote_reports::report_args(path, Some(title), 0.0)?;
    Ok(match a["type"].as_str() {
        Some("image") => format!("<!doctype html><html><head><meta charset=utf-8><meta name=viewport content=\"width=device-width\"><title>{t}</title><style>html,body{{margin:0;background:#000}}img{{display:block;max-width:100%;margin:0 auto}}</style></head><body><img alt=\"{t}\" src=\"data:{m};base64,{d}\"></body></html>",
            t = esc(title), m = a["mime"].as_str().unwrap_or("image/png"), d = a["data"].as_str().unwrap_or("")),
        _ => a["html"].as_str().unwrap_or_default().to_string(),
    })
}

#[cfg(feature = "public")]
fn report_page(path: &Path, _title: &str) -> Result<String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    ensure!(matches!(ext.as_str(), "html" | "htm"), "UNSUPPORTED: a panel shows an HTML page in this edition; use islands_view for other files");
    Ok(String::from_utf8_lossy(&std::fs::read(path)?).into_owned())
}

/// The host's policy on every panel page, composed or report: only the host's two scripts (by their nonce) run, so
/// a report's own scripts, handlers and `javascript:` links never run and can neither post to the Mac nor see a
/// confirmation's token; nothing connects, submits, frames, embeds or loads from outside the page (images, media and
/// fonts only as bundled data).
const HOST_CSP: &str = "default-src 'none'; img-src data: blob:; media-src data: blob:; font-src data:; style-src 'unsafe-inline'; script-src 'nonce-{N}'; connect-src 'none'; form-action 'none'; frame-src 'none'; object-src 'none'; base-uri 'none'";
/// The charset comes first so the Mac's viewer reads the file as UTF-8 although the runtime precedes the page's own.
const HOST_CSP_HEAD: &str = "<meta charset=\"utf-8\"><meta http-equiv=\"Content-Security-Policy\" content=\"";

/// The host's policy, config and runtime go first in the document (after a doctype), before anything of the page,
/// so the policy covers every script after it and a page's own script cannot run before the runtime.
fn inject(page: &str, p: &Panel) -> String {
    let mut cfg = json!({"id": p.id, "rev": p.rev, "content_rev": p.content, "state": p.state, "contract": CONTRACT});
    if let Some(a) = &p.anchor { cfg["anchor"] = json!(a) }
    if let Some(c) = &p.confirm { cfg["confirm"] = json!({"token": c.token, "label": c.label}) }
    // `</` never closes the script early, whatever the state holds.
    let cfg = cfg.to_string().replace("</", "<\\/");
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let csp = HOST_CSP.replace("{N}", &nonce);
    let tag = format!("{HOST_CSP_HEAD}{csp}\"><script nonce=\"{nonce}\">window.__HEIMDALL_PANEL={cfg};</script><script nonce=\"{nonce}\">{RUNTIME}</script>");
    let at = doctype_end(page);
    format!("{}{tag}{}", &page[..at], &page[at..])
}

/// Where a leading doctype (after a byte-order mark or white space) ends; 0 without one.
fn doctype_end(page: &str) -> usize {
    let lead = page.len() - page.trim_start_matches(['\u{feff}', ' ', '\t', '\r', '\n']).len();
    let rest = &page[lead..];
    if rest.get(..9).is_some_and(|d| d.eq_ignore_ascii_case("<!doctype")) {
        rest.find('>').map_or(0, |i| lead + i + 1)
    } else { 0 }
}

/// The page opens with the host's policy and its nonce'd scripts, before anything of the page itself.
fn trusted_page(html: &str) -> bool {
    let rest = &html[doctype_end(html)..];
    let Some(after) = rest.strip_prefix(HOST_CSP_HEAD) else { return false };
    let Some(end) = after.find('"') else { return false };
    let policy = &after[..end];
    let Some(n) = policy.split("'nonce-").nth(1).and_then(|x| x.split('\'').next()) else { return false };
    !n.is_empty() && policy == HOST_CSP.replace("{N}", n)
        && after[end..].starts_with(&format!("\"><script nonce=\"{n}\">window.__HEIMDALL_PANEL="))
}

/// A refusal that means the page is behind the stored panel (the Mac's viewer is then given the stored page again).
pub fn stale(text: &str) -> bool { text.starts_with("STALE") }

/// What the Mac's page file holds when a panel could not be made safe at load: nothing runs, loads or shows.
const INERT: &str = "<!doctype html><meta charset=\"utf-8\"><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><title>Panel</title>";

/// The page of a report panel whose report copy could not be taken back after an upgrade: its title and one line, no
/// action and no field, until the agent shows it again.
fn placeholder(title: &str) -> String {
    let line = Block { id: "show-again".into(), kind: "text".into(), text: Some("Ask Heimdall to show this again.".into()),
        capability: None, path: None, reference: None, action: None, children: vec![] };
    compose(title, &[line], &NoCaps)
}

struct NoCaps;
impl Capabilities for NoCaps {
    fn all(&self) -> Vec<Capability> { vec![] }
}

/// The report copy inside a report panel's saved page for revision `rev` of `id`: the page with the host's part taken
/// out, only when the page is exactly what a build put around a copy (the current one, or the earlier one that ran
/// the page's own scripts) and its config names this panel and revision. Anything else gives nothing.
fn recover_source(page: &str, id: &str, rev: u64) -> Option<String> {
    recover_current(page, id, rev).or_else(|| recover_legacy(page, id, rev))
}

fn names(cfg: &str, id: &str, rev: u64) -> bool {
    serde_json::from_str::<Value>(cfg).is_ok_and(|c| c["id"].as_str() == Some(id) && c["rev"].as_u64() == Some(rev))
}

/// A page with the host's policy first (`inject`): the doctype, then everything after the runtime's script.
fn recover_current(page: &str, id: &str, rev: u64) -> Option<String> {
    if !trusted_page(page) { return None }
    let at = doctype_end(page);
    let after = page[at..].strip_prefix(HOST_CSP_HEAD)?;
    let end = after.find('"')?;
    let n = after[..end].split("'nonce-").nth(1)?.split('\'').next()?;
    let body = after[end..].strip_prefix(&format!("\"><script nonce=\"{n}\">window.__HEIMDALL_PANEL="))?;
    let mid = format!(";</script><script nonce=\"{n}\">");
    let i = body.find(&mid)?;
    if !names(&body[..i], id, rev) { return None }
    let run = &body[i + mid.len()..];
    let close = run.find("</script>")?;
    Some(format!("{}{}", &page[..at], &run[close + "</script>".len()..]))
}

/// A page the earlier build saved: its config and runtime scripts (no nonce, no policy) right after the first
/// `<head>`, in a `<head>` it added after `<html …>`, or first. Taken out only when putting them back the way that
/// build did gives the saved page byte for byte.
fn recover_legacy(page: &str, id: &str, rev: u64) -> Option<String> {
    const OPEN: &str = "<script>window.__HEIMDALL_PANEL=";
    const MID: &str = ";</script><script>";
    let i = page.find(OPEN)?;
    let cfg = i + OPEN.len();
    let mid = cfg + page[cfg..].find(MID)?;
    if !names(&page[cfg..mid], id, rev) { return None }
    let run = mid + MID.len();
    let end = run + page[run..].find("</script>")? + "</script>".len();
    let source = format!("{}{}", &page[..i], &page[end..]);
    (legacy_inject(&source, &page[i..end]) == page).then_some(source)
}

/// How the earlier build placed its scripts (`inject` before the host's policy).
fn legacy_inject(page: &str, tag: &str) -> String {
    let lower = page.to_ascii_lowercase();
    if let Some(i) = lower.find("<head>").map(|i| i + 6) {
        format!("{}{tag}{}", &page[..i], &page[i..])
    } else if let Some(i) = lower.find("<html").and_then(|i| lower[i..].find('>').map(|j| i + j + 1)) {
        format!("{}<head>{tag}</head>{}", &page[..i], &page[i..])
    } else {
        format!("{tag}{page}")
    }
}

/// The page-side half of the contract: `window.heimdallPanel {id, rev, content_rev, state, contract, on, apply}`,
/// buttons with `data-heimdall-action`, fields with `data-heimdall-input`, the anchor and the confirmation bar. It
/// posts only for Toby's own (trusted) clicks and changes, through the `window.heimdall.send` it found at document
/// start (the Mac viewer's bridge, the phone app's shim). `apply("revision", {rev, content_rev, state})` takes a
/// newer revision in place, keeping the field being typed in; it answers false when the page itself changed.
pub const RUNTIME: &str = include_str!("panels_runtime.js");

fn status_word(s: Status) -> (&'static str, &'static str) {
    match s {
        Status::Ready => ("on", "ok"),
        Status::Off => ("off", "off"),
        Status::NeedsPermission => ("needs permission", "warn"),
        Status::HardwareAbsent => ("no hardware", "off"),
        Status::OsLimit => ("not possible", "off"),
        Status::NotBuilt => ("not built yet", "off"),
        Status::Offline => ("offline", "warn"),
    }
}

fn compose(title: &str, blocks: &[Block], caps: &dyn Capabilities) -> String {
    let mut body = String::new();
    for b in blocks { block_html(b, caps, &mut body, 0) }
    format!(r#"<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta http-equiv="Content-Security-Policy" content="{CSP}"><title>{t}</title><style>{STYLE}</style></head><body><h1>{t}</h1><main>{body}</main></body></html>"#,
        t = esc(title))
}

const STYLE: &str = r#":root{color-scheme:dark}*{box-sizing:border-box}html,body{margin:0;background:#000;color:#f2f2f7;font:17px/1.4 -apple-system,BlinkMacSystemFont,"SF Pro Text",system-ui,sans-serif;-webkit-font-smoothing:antialiased}
body{padding:22px 22px 96px;max-width:760px;margin:0 auto}h1{font-size:17px;font-weight:500;color:#8e8e93;margin:0 0 14px}
p{margin:0 0 14px;font-size:20px;line-height:1.35}
.row{display:flex;align-items:center;gap:14px;min-height:56px;padding:10px 0;border-bottom:1px solid #1c1c1e}
.row .name{flex:1;min-width:0;overflow-wrap:anywhere}.row .name b{font-weight:500;display:block;text-wrap:balance}.row .why{color:#8e8e93;font-size:16px;margin-top:2px}
.dot{width:10px;height:10px;border-radius:5px;flex:none;background:#48484a}.ok .dot{background:#30d158}.warn .dot{background:#ff9f0a}
.word{font-size:16px;color:#8e8e93;flex:none}.ok .word{color:#30d158}.warn .word{color:#ff9f0a}
.acts{display:flex;gap:8px;flex-wrap:wrap;flex:none;justify-content:flex-end;max-width:55%}
button{font:inherit;font-size:16px;color:#f2f2f7;background:#1c1c1e;border:0;border-radius:9px;padding:8px 14px;cursor:pointer}
button:hover{background:#2c2c2e}button.primary{background:#0a84ff}button[data-busy]{opacity:.5}
button.chosen{box-shadow:inset 0 0 0 1.5px #0a84ff}
.group{margin:18px 0 0}.group>.gname{font-size:17px;color:#8e8e93;margin:0 0 2px}
input,select,textarea{font:inherit;color:#f2f2f7;background:#1c1c1e;border:0;border-radius:9px;padding:8px 12px}
.result{color:#8e8e93;font-size:16px;min-height:0}"#;

fn block_html(b: &Block, caps: &dyn Capabilities, out: &mut String, depth: usize) {
    let id = esc(&b.id);
    match b.kind.as_str() {
        "text" => out.push_str(&format!("<p id=\"{id}\">{}</p>", esc(b.text.as_deref().unwrap_or("")).replace('\n', "<br>"))),
        "capability" => {
            let cid = b.capability.as_deref().unwrap_or("");
            match caps.get(cid) {
                Some(c) => {
                    let (word, class) = status_word(c.status);
                    let why = match (&c.reason, c.status) {
                        (Some(r), s) if s != Status::Ready => format!("<div class=\"why\">{}</div>", esc(r)),
                        _ => String::new(),
                    };
                    let chosen = c.value.as_ref().and_then(|v| v.get("in_use")).and_then(Value::as_str).map(str::to_owned);
                    let acts: String = c.actions.iter().take(8).map(|a| {
                        let mark = if chosen.as_deref() == Some(a.label.as_str()) { " class=\"chosen\"" } else { "" };
                        format!("<button{mark} data-heimdall-action=\"cap:{}:{}\">{}</button>", esc(&c.id), esc(&a.id), esc(&a.label))
                    }).collect();
                    let label = b.text.as_deref().unwrap_or(&c.label);
                    out.push_str(&format!("<div class=\"row {class}\" id=\"{id}\" data-capability=\"{}\"><span class=\"dot\"></span><div class=\"name\"><b>{}</b>{why}</div><span class=\"word\">{word}</span><div class=\"acts\">{acts}</div></div>",
                        esc(&c.id), esc(label)));
                }
                None => out.push_str(&format!("<div class=\"row off\" id=\"{id}\"><span class=\"dot\"></span><div class=\"name\"><b>{}</b><div class=\"why\">not reported</div></div></div>", esc(b.text.as_deref().unwrap_or(cid)))),
            }
        }
        "report" => {
            let name = b.text.clone().unwrap_or_else(|| Path::new(b.path.as_deref().unwrap_or("")).file_stem().and_then(|s| s.to_str()).unwrap_or("Report").to_string());
            out.push_str(&format!("<div class=\"row\" id=\"{id}\"><div class=\"name\"><b>{}</b></div><div class=\"acts\"><button data-heimdall-action=\"open:{id}\">Open</button></div></div>", esc(&name)));
        }
        "action" => {
            if let Some(a) = &b.action {
                let primary = if a.safety == Safety::Safe { " class=\"primary\"" } else { "" };
                let text = b.text.as_deref().map(|t| format!("<div class=\"name\">{}</div>", esc(t))).unwrap_or_else(|| "<div class=\"name\"></div>".into());
                out.push_str(&format!("<div class=\"row\" id=\"{id}\">{text}<div class=\"acts\"><button{primary} data-heimdall-action=\"{}\">{}</button></div></div>", esc(&a.id), esc(&a.label)));
            }
        }
        "job" | "ask" => out.push_str(&format!("<div class=\"row\" id=\"{id}\"><div class=\"name\"><b>{}</b></div></div>", esc(b.text.as_deref().or(b.reference.as_deref()).unwrap_or("")))),
        "group" => {
            out.push_str(&format!("<section class=\"group\" id=\"{id}\">"));
            if let Some(t) = &b.text { out.push_str(&format!("<div class=\"gname\">{}</div>", esc(t))) }
            for c in &b.children { block_html(c, caps, out, depth + 1) }
            out.push_str("</section>");
        }
        _ => {}
    }
}

// ---- the Mac's viewer islands ----

/// The island files that are viewers (`preset: "viewer"`, `islands::tools::view_with`'s shape) of exactly this panel
/// page path, by id. Only regular files: a symlinked island file is never read through or touched. Call it holding
/// the islands write lock.
fn panel_viewers(root: &crate::islands::files::Root, page: &Path) -> Vec<(String, Map<String, Value>)> {
    let Some(want) = page.to_str() else { return vec![] };
    root.ids().into_iter().filter_map(|id| {
        let f = root.file(&id);
        if !std::fs::symlink_metadata(&f).is_ok_and(|m| m.file_type().is_file()) { return None }
        let o = crate::islands::files::read_object(&f)?;
        (o.get("preset").and_then(Value::as_str) == Some("viewer") && o.get("path").and_then(Value::as_str) == Some(want)).then_some((id, o))
    }).collect()
}

/// A closed panel's page leaves the Mac: every viewer island of exactly its canonical page path is removed, under
/// the islands write lock the helper shares. Other islands (another path, or the same path in a non-viewer island)
/// and every other file in the folder stay. Returns the removed ids.
fn close_viewers(root: &crate::islands::files::Root, page: &Path) -> Result<Vec<String>> {
    root.locked(|| {
        let mut gone = Vec::new();
        for (id, _) in panel_viewers(root, page) {
            match std::fs::remove_file(root.file(&id)) {
                Ok(()) => gone.push(id),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(gone)
    })
}

/// A stale Mac page is read anew: each viewer island that shows exactly this page now gets a new `updated` stamp
/// (the helper reads the file again on it), under the write lock. No viewer is made, reopened, unhidden or
/// expanded; a non-viewer island of the same path is left alone. Returns the reloaded ids.
fn reload_viewers(root: &crate::islands::files::Root, page: &Path, title: &str) -> Result<Vec<String>> {
    root.locked(|| {
        let mut done = Vec::new();
        for (id, mut o) in panel_viewers(root, page) {
            let before = o.get("updated").and_then(Value::as_f64).unwrap_or(0.0);
            let now = crate::islands::tools::now_s();
            let updated = if now > before { now } else { ((before + 0.1) * 10.0).round() / 10.0 };
            o.insert("updated".into(), json!(updated));
            if !title.is_empty() { o.insert("title".into(), json!(title)); }
            crate::islands::files::write_atomic(&root.file(&id), &Value::Object(o))?;
            done.push(id);
        }
        Ok(done)
    })
}

// ---- live ----

/// Heimdall's panels, their folder under the data folder, and what runs actions.
pub mod live {
    use super::*;
    use std::sync::{Mutex, OnceLock};

    static PANELS: Mutex<Option<Panels>> = Mutex::new(None);
    static EXEC: OnceLock<Box<dyn Executor>> = OnceLock::new();

    pub fn set_executor(e: Box<dyn Executor>) { let _ = EXEC.set(e); }

    /// The live app's executor: the menu's own actions, the phone's event stream, the agent's notices.
    pub struct LiveExec {
        pub tools: std::sync::Arc<crate::bridge::Tools>,
        pub menu: crate::mcp_actions::MenuCallback,
    }

    impl Executor for LiveExec {
        fn mac(&self, c: &Capability, action: &str) -> std::result::Result<String, String> {
            if let Some(pane) = action.strip_prefix("open_settings:") {
                // Toby's own tap: System Settings opens at the pane the permission lives in. Nothing is granted here.
                let anchor = match pane { "screen_recording" => "Privacy_ScreenCapture", "accessibility" => "Privacy_Accessibility", "camera" => "Privacy_Camera", "microphone" => "Privacy_Microphone", _ => return Err(format!("no settings pane {pane}")) };
                return std::process::Command::new("/usr/bin/open").arg(format!("x-apple.systempreferences:com.apple.preference.security?{anchor}")).status()
                    .map_err(|e| e.to_string()).and_then(|s| if s.success() { Ok(format!("System Settings opened at {} for {}", pane.replace('_', " "), c.label)) } else { Err("System Settings did not open".into()) });
            }
            crate::remote_settings::run_capability(&self.menu, action).map_err(|e| format!("{e:#}"))
        }
        fn phone(&self, c: &Capability, action: &str, request_id: &str) -> std::result::Result<String, (u16, String)> {
            if crate::remote::HUB.listeners() == 0 { return Err((503, format!("OFFLINE: the phone is not connected, so {} was not changed", c.label))) }
            crate::remote::publish("capability_action", json!({"id": c.id, "action": action, "request_id": request_id}));
            Ok(format!("{}: sent to the phone; its next report shows what applied", c.label))
        }
        fn notice(&self, text: &str) -> std::result::Result<(), String> {
            self.tools.context_note("panel", text.to_string()).map(|_| ()).map_err(|e| format!("Panel delivery unconfirmed: {e:#}"))
        }
    }

    fn with<T>(f: impl FnOnce(&mut Panels) -> T) -> T {
        let mut g = PANELS.lock().unwrap_or_else(|e| e.into_inner());
        let p = g.get_or_insert_with(|| Panels::new(Some(heimdall_home::data_dir().join("panels"))));
        f(p)
    }

    fn now() -> f64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64()) }

    fn reach() -> Reach {
        Reach { phone_connected: crate::remote::HUB.listeners() > 0, phone_route: crate::remote::phone_route(), now: now() }
    }

    /// The panel shown or updated where it goes: the Mac's viewer island reads its page file; the phone gets the event.
    pub fn deliver(c: &Change) -> Vec<String> {
        let mut problems = Vec::new();
        for d in &c.to {
            match d {
                Device::Mac => {
                    let Some(path) = with(|p| p.page_path(&c.panel.id)) else { continue };
                    let Some(h) = crate::islands::host() else { problems.push("the islands are not running, so the Mac did not show it".into()); continue };
                    if let Err(e) = crate::islands::tools::view(&h, &json!({"path": path.to_string_lossy(), "title": c.panel.title})) { problems.push(format!("Mac: {e}")) }
                }
                Device::Phone => crate::remote::publish("panel", event(&c.panel, &c.html, c.keep_place, now())),
            }
        }
        if c.to.contains(&Device::Phone) || c.panel.devices.contains(&Device::Phone) { crate::remote::publish("panel_sync", sync_phone()) }
        problems
    }

    fn said(c: &Change, problems: Vec<String>) -> String {
        if problems.is_empty() { c.said.clone() } else { format!("{} Not delivered: {}.", c.said, problems.join("; ")) }
    }

    /// The agent's `panel` tool.
    pub fn tool(args: &Value) -> Result<String> {
        let caps = crate::capabilities::Live;
        let r = reach();
        match args["op"].as_str().unwrap_or("show") {
            "show" => { let c = with(|p| p.show(args, r, &caps))?; let pr = deliver(&c); Ok(said(&c, pr)) }
            "update" => { let c = with(|p| p.update(args, r, &caps))?; let pr = deliver(&c); Ok(said(&c, pr)) }
            "scroll" => {
                let c = with(|p| p.scroll(args, r, &caps))?;
                if c.to.contains(&Device::Phone) {
                    crate::remote::publish("panel_scroll", json!({"id": c.panel.id, "rev": c.panel.rev, "anchor": c.panel.anchor}));
                }
                let mac: Vec<Device> = c.to.iter().copied().filter(|d| *d == Device::Mac).collect();
                let pr = deliver(&Change { to: mac, ..c.clone() });
                Ok(said(&c, pr))
            }
            "close" => {
                let id = args["id"].as_str().context("INVALID_ARGUMENT: id")?;
                let (panel, line, phone) = with(|p| {
                    let phone = clean_id(id).ok().and_then(|i| p.panels.get(&i)).is_some_and(|x| x.devices.contains(&Device::Phone));
                    p.close(id).map(|(panel, line)| (panel, line, phone))
                })?;
                // A panel the phone never had is never named to it.
                if phone {
                    crate::remote::publish("panel_close", json!({"id": panel.id}));
                    crate::remote::publish("panel_sync", sync_phone());
                }
                if let (Some(h), Some(path)) = (crate::islands::host(), with(|p| p.page_path(&panel.id))) {
                    close_viewer(&h, &path);
                }
                Ok(line)
            }
            o => bail!("INVALID_ARGUMENT: op '{o}': show, update, scroll or close"),
        }
    }

    /// The panel's Mac viewers go with it (every duplicate), and their thread bindings with them.
    fn close_viewer(h: &crate::islands::Host, path: &Path) {
        if let Ok(gone) = close_viewers(&h.root, path) {
            for id in gone { h.bindings.unbind(&id); }
        }
    }

    /// The Mac viewer's page spoke (`panel.input`, `panel.act`): only from the panel's own page file, for a panel
    /// that exists. Both carry the page's revision (`rev`), checked as the phone's are.
    pub fn from_mac(island_path: Option<&str>, action: &str, value: &Value) -> Option<String> {
        let id = value["panel"].as_str()?.to_string();
        let own = with(|p| p.panels.contains_key(&id).then(|| p.page_path(&id)).flatten()).map(|p| p.to_string_lossy().into_owned());
        if own.is_none() || own.as_deref() != island_path {
            return Some("A page asked to act on a panel but is not that panel's page; nothing was done.".to_string());
        }
        let rev = value["rev"].as_u64();
        match action {
            "panel.input" => input(&id, &value["change"], Device::Mac, rev).err().map(|e| {
                // The tick or text the page shows was not kept: the page goes back to what is.
                if stale(&e.to_string()) { resync_mac(&id) }
                format!("A change on the panel '{id}' was refused: {e}")
            }),
            "panel.act" => {
                let req = ActRequest { id: id.clone(), rev: rev.unwrap_or(0), action: value["action"].as_str().unwrap_or("").into(), value: value["value"].clone(),
                    label: value["label"].as_str().map(str::to_owned), request_id: value["request_id"].as_str().unwrap_or("").into(), origin: "mac".into() };
                let (r, delivered) = act_delivered(&req);
                // A press from a page that is behind: unless the refusal itself drew a new revision, the page is put
                // back to the stored one (nothing ran, nothing is sent).
                if !r.ok && r.status == 409 && stale(&r.text) && !delivered { resync_mac(&id) }
                (!r.ok && r.status != 409).then(|| format!("An action on a panel failed: {}", r.text))
            }
            _ => None,
        }
    }

    /// The Mac's viewer reads the panel's stored page again, at the same revision: only a viewer that shows the page
    /// now (none is opened, hidden islands stay hidden), only for a panel open on the Mac, and nothing goes to the
    /// phone or the agent.
    fn resync_mac(id: &str) {
        let Some((path, title)) = with(|p| p.mac_resync(id)) else { return };
        let Some(h) = crate::islands::host() else { return };
        let _ = reload_viewers(&h.root, &path, &title);
    }

    /// Toby's change on a panel: kept, sent to the other devices, told to the agent once. An identical retry sends
    /// nothing again, except a line the agent did not get the first time.
    pub fn input(id: &str, change: &Value, origin: Device, rev: Option<u64>) -> Result<Entry> {
        let caps = crate::capabilities::Live;
        let entry = with(|p| p.input_at(id, change, origin, rev, now(), &caps))?;
        if let Some(c) = &entry.change { let _ = deliver(c); }
        if let Some(line) = &entry.notice {
            let sent = EXEC.get().context("panel executor unavailable").and_then(|e| e.notice(line).map_err(anyhow::Error::msg));
            if let Err(e) = sent {
                with(|p| p.owe(id, line.clone()));
                return Err(e);
            }
        }
        Ok(entry)
    }

    /// A pressed action: run once, its result to every device that shows the panel. A panel the phone does not have
    /// sends the phone nothing.
    pub fn act(req: &ActRequest) -> ActResult { act_delivered(req).0 }

    /// `act`, and whether it delivered a new revision of the panel.
    fn act_delivered(req: &ActRequest) -> (ActResult, bool) {
        struct Nothing;
        impl Executor for Nothing {
            fn mac(&self, _: &Capability, _: &str) -> std::result::Result<String, String> { Err("panels are not wired yet".into()) }
            fn phone(&self, _: &Capability, _: &str, _: &str) -> std::result::Result<String, (u16, String)> { Err((503, "panels are not wired yet".into())) }
            fn notice(&self, _: &str) -> std::result::Result<(), String> { Err("panel executor unavailable".into()) }
        }
        let caps = crate::capabilities::Live;
        let exec: &dyn Executor = EXEC.get().map(|b| b.as_ref()).unwrap_or(&Nothing);
        let (r, change, phone) = with(|p| {
            let (r, change) = p.act(req, now(), &caps, exec, reach());
            let phone = clean_id(&req.id).ok().and_then(|i| p.panels.get(&i)).is_some_and(|x| x.devices.contains(&Device::Phone));
            (r, change, phone)
        });
        if let Some(c) = &change { let _ = deliver(c); }
        if !r.repeated && phone { crate::remote::publish("panel_result", r.event()) }
        (r, change.is_some())
    }

    pub fn sync_phone() -> Value { with(|p| p.sync(Device::Phone)) }

    pub fn event_of(id: &str) -> Result<Value> {
        with(|p| p.phone_event(id, &crate::capabilities::Live, now()))
    }

    /// The lab must never fall back to the installed profile, even before a phone connects. Its one report folder
    /// is its own private `<data>/qr-reports/` (made 0700; a link there allows nothing); every other folder is refused.
    pub fn lab(data: &Path) {
        let reports = data.join("qr-reports");
        let _ = std::fs::create_dir_all(&reports);
        if std::fs::symlink_metadata(&reports).is_ok_and(|m| m.is_dir()) {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&reports, std::fs::Permissions::from_mode(0o700));
        }
        *PANELS.lock().unwrap_or_else(|e| e.into_inner()) = Some(Panels::lab(data));
    }

    #[cfg(test)]
    pub fn seed_phone() -> Result<()> {
        let c = with(|p| p.show(&json!({"id":"trip","title":"Weekend","target":"phone","source":{"compose":[
            {"type":"text","id":"place","text":"Gdańsk"},
            {"type":"action","id":"keep","action":{"id":"save","label":"Save","safety":"safe"}},
            {"type":"action","id":"remove","action":{"id":"clear","label":"Clear","safety":"confirm"}},
            {"type":"capability","id":"motion","capability":"phone.motion"}
        ]}}), Reach { phone_connected:true, phone_route:true, now:now() }, &crate::capabilities::Live))?;
        deliver(&c);
        Ok(())
    }

    /// Capabilities moved: panels that show any capability are drawn again where they are open (place kept).
    pub fn capabilities_moved() {
        let caps = crate::capabilities::Live;
        let r = reach();
        let changes: Vec<Change> = with(|p| {
            let ids: Vec<String> = p.panels.values().filter(|x| !x.devices.is_empty() && shows_capability(x)).map(|x| x.id.clone()).collect();
            ids.into_iter().filter_map(|id| {
                let mut x = p.panels.get(&id)?.clone();
                x.rev += 1;
                x.anchor = None;
                p.rerender(x, r.now, &caps, r, "capabilities changed")
            }).collect()
        });
        for c in &changes { let _ = deliver(c); }
    }

    fn shows_capability(p: &Panel) -> bool {
        let Source::Compose(b) = &p.source else { return false };
        let mut any = false;
        walk(b, &mut |x| any |= x.kind == "capability");
        any
    }
}

#[cfg(test)]
#[path = "panels_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "panels_upgrade_tests.rs"]
mod upgrade_tests;
