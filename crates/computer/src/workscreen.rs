//! The work screen (docs/workscreen.md; "a second virtual screen where you could pull the Discord into
//! that screen and then you could physically click … and then type"). `open` moves one app's window onto a private
//! virtual display the user never sees; `see` returns it as a picture with numbered targets; `click`, `type`, `key` and
//! `scroll` are real pointer and keyboard events posted to that app's process only, so his pointer never moves and
//! his front app keeps his keyboard; `done` puts the window back (a full-screen app after he pauses typing).
//!
//! The work is done by the bundled helper `heimdall-workscreen` (Swift, `crates/computer/workscreen`), started here on
//! demand as Heimdall's child and spoken to in JSON lines. One session per app, each with its own queue in the helper:
//! several apps run at once, one app's calls run in order. Every gate of the Accessibility route applies, checked here
//! on what the helper last saw (the window's title, its numbered targets, the focused control) before anything is
//! sent: refused apps, windows with a password field, a payment form or a title about passwords or payment, controls
//! that buy or pay, and outward controls (send, delete, approve …) only on the user's own words; Return or Space on a
//! message box or an outward control counts as pressing it ("send").
//!
//! Safety after the 14 Nov freeze (48 virtual displays removed at once froze the window server until a forced
//! restart): at most five work screens (the user, 11:00; a sixth `open` waits its turn, up to ten minutes), made and
//! removed one at a time by a display holder of their own with a window-server health check between, and the user's main
//! display checked before and after every step. The session's watcher (`heimdall-workscreen-watch`, started here with
//! the helper, gone when the session is) tears down and puts windows back if the helper dies or stops answering, the
//! window server stalls, or the main display changes. Nothing runs at login or in the background (the user, 11:02).
//!
//! Failure is slower, never stranded: a call that gets no answer in time is reported busy (nothing is sent twice); a
//! helper that stops answering is stopped, the watcher puts its windows back, and the next call starts a new helper,
//! which repairs whatever is still out before anything else.
use crate::{asks, outward, payment_field, sensitive_title, spends, AppInfo, Request};
use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::Duration;

/// What the helper last saw of one app's window: what the gates check.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Look {
    pub app: String,
    pub title: String,
    pub targets: Vec<Target>,
    pub focus: Option<Focus>,
}
/// A numbered control, in picture pixels.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Target {
    pub id: u64,
    pub kind: String,
    pub label: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Focus {
    pub kind: String,
    pub label: String,
}

impl Look {
    pub fn from_reply(app: &str, v: &Value) -> Option<Look> {
        let targets = v.get("targets")?.as_array()?;
        let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
        let f = |v: &Value, k: &str| v.get(k).and_then(Value::as_f64).unwrap_or_default();
        Some(Look {
            app: app.to_owned(),
            title: s(v, "title"),
            targets: targets
                .iter()
                .map(|t| Target { id: t["id"].as_u64().unwrap_or(0), kind: s(t, "kind"), label: s(t, "label"), x: f(t, "x"), y: f(t, "y"), w: f(t, "w"), h: f(t, "h") })
                .collect(),
            focus: v.get("focus").filter(|f| f.is_object()).map(|f| Focus { kind: s(f, "kind"), label: s(f, "label") }),
        })
    }
    /// The target a click at a point counts as: the smallest under it, else the nearest within 24 px (an unnamed icon
    /// next to a named control is judged as that control; review 14 Nov).
    pub fn judge(&self, x: f64, y: f64) -> Option<&Target> {
        self.hit(x, y).or_else(|| {
            let d = |t: &Target| {
                let dx = (t.x - x).max(0.0).max(x - (t.x + t.w));
                let dy = (t.y - y).max(0.0).max(y - (t.y + t.h));
                (dx * dx + dy * dy).sqrt()
            };
            self.targets.iter().filter(|t| d(t) <= 24.0).min_by(|a, b| d(a).total_cmp(&d(b)))
        })
    }
    /// The smallest target under a point of the picture (2 px of slack), if any.
    pub fn hit(&self, x: f64, y: f64) -> Option<&Target> {
        self.targets
            .iter()
            .filter(|t| x >= t.x - 2.0 && x <= t.x + t.w + 2.0 && y >= t.y - 2.0 && y <= t.y + t.h + 2.0)
            .min_by(|a, b| (a.w * a.h).total_cmp(&(b.w * b.h)))
    }
}

// ---- gates: the Accessibility route's rules, on what the helper saw ----

/// The window is off limits for acting: a title about passwords or payment, a password field, a payment form.
pub fn check_window(l: &Look) -> Result<()> {
    if sensitive_title(&l.title) {
        bail!("REFUSED: {}'s window “{}” is about passwords or payment. {{user}} does this themself.", l.app, l.title);
    }
    if l.targets.iter().any(|t| t.kind == "password") || l.focus.as_ref().is_some_and(|f| f.kind == "password") {
        bail!("REFUSED: {}'s window has a password field; Heimdall never acts in it. {{user}} does this themself.", l.app);
    }
    if l.targets.iter().any(|t| t.kind == "field" && payment_field(&t.label)) {
        bail!("REFUSED: {}'s window is a payment form. {{user}} does this themself.", l.app);
    }
    Ok(())
}

/// A click on `t` (None: on a point with no named control).
pub fn check_click(l: &Look, t: Option<&Target>, r: &Request, owner_lines: &[String]) -> Result<()> {
    check_window(l)?;
    let Some(t) = t else { return Ok(()) };
    check_press(t.kind.as_str(), &t.label, r, owner_lines)
}

/// Pressing a control by click, or by Return or Space while it has focus.
fn check_press(kind: &str, label: &str, r: &Request, owner_lines: &[String]) -> Result<()> {
    if kind == "password" {
        bail!("REFUSED: {kind} “{label}” is a password field; Heimdall never fills or presses one. {{user}} does it themself.");
    }
    if spends(label) {
        bail!("REFUSED: {kind} “{label}” would buy or pay; {{user}} presses it themself.");
    }
    if let Some(what) = outward(label) {
        // Review 20 Nov (S2): a Send or Post target goes on his words asking to send (the Accessibility route's rule,
        // `sends_on_request`); deleting, approving and installing still need his words naming the label.
        if !r.owner_asked.as_deref().is_some_and(|q| crate::press_on_words(what, label, q, owner_lines)) {
            bail!("REFUSED: {kind} “{label}” would {what} something; {{user}} presses it themself unless their own words name it. When they asked for exactly this, pass owner_asked quoting their recent words with its label (“{label}”).");
        }
    }
    Ok(())
}

/// Typing goes to the focused control: never a password or card field.
pub fn check_type(l: &Look) -> Result<()> {
    check_window(l)?;
    if let Some(f) = &l.focus {
        if payment_field(&f.label) {
            bail!("REFUSED: the focused field “{}” is part of a payment form. {{user}} types it themself.", f.label);
        }
    }
    Ok(())
}

/// Shortcuts that only move, find, select or copy, in any app (everything else with cmd or ctrl can send, delete,
/// close, quit or discard: Mail's cmd+shift+d sends, cmd+backspace deletes, cmd+d is "Don't Save").
const SAFE_SHORTCUTS: &[&str] = &["cmd+a", "cmd+c", "cmd+f", "cmd+g", "cmd+shift+g", "cmd+k", "cmd+l", "cmd+[", "cmd+]",
    "cmd+up", "cmd+down", "cmd+left", "cmd+right"];

/// A key. Plain navigation and typing keys pass; Return or Enter in a text field sends what it holds (a message box):
/// "send", which needs the user's own words asking to send in any form (`asks::asks_to_send`: "send it", "wyślij",
/// "post that", "press enter"; never anything that buys or pays; review 20 Nov S2); Return or Space on a focused control presses it (its own rules);
/// Delete outside a text field deletes what is selected ("delete", his words); cmd or ctrl shortcuts other than
/// `SAFE_SHORTCUTS` are refused.
pub fn check_key(l: &Look, combo: &str, r: &Request, owner_lines: &[String]) -> Result<()> {
    check_window(l)?;
    let norm: String = combo.to_lowercase().split('+').map(|p| match p.trim() { "command" => "cmd", "control" => "ctrl", "option" | "opt" => "alt", x => x }).collect::<Vec<_>>().join("+");
    let parts: Vec<&str> = norm.split('+').collect();
    let key = parts.last().copied().unwrap_or("");
    let mods = &parts[..parts.len().saturating_sub(1)];
    let asked = |word: &str| r.owner_asked.as_deref().is_some_and(|q| asks::names_label(q, owner_lines, word));
    let send_ok = || r.owner_asked.as_deref().map(|q| asks::asks_to_send(q, owner_lines));
    let send_why = || match send_ok() {
        Some(Err(why)) => format!(" ({why})"),
        _ => String::new(),
    };
    if (mods.contains(&"cmd") || mods.contains(&"ctrl")) && !SAFE_SHORTCUTS.contains(&norm.as_str()) {
        bail!("REFUSED: {combo} is a shortcut that can send, delete, close or discard; the work screen presses only moving, finding, selecting and copying shortcuts ({}). Do it with clicks on named targets, or {{user}} does it.", SAFE_SHORTCUTS.join(", "));
    }
    let presses = matches!(key, "return" | "enter");
    let in_field = l.focus.as_ref().is_some_and(|f| f.kind == "field");
    if matches!(key, "delete" | "backspace" | "forwarddelete") && !in_field && !asked("delete") {
        bail!("REFUSED: {combo} with no text field in focus deletes what is selected; {{user}} does it unless their own words ask to delete it. When they asked for exactly this, pass owner_asked quoting their words with “delete”.");
    }
    let Some(f) = &l.focus else {
        if presses && !matches!(send_ok(), Some(Ok(()))) {
            bail!("REFUSED: Return with nothing named in focus could send or submit; {{user}} does it unless their own words ask to send{}. When they asked for exactly this, pass owner_asked quoting their recent words asking to send (“send it”, “press enter”).", send_why());
        }
        return Ok(());
    };
    if f.kind == "field" && presses {
        if !matches!(send_ok(), Some(Ok(()))) {
            bail!("REFUSED: Return in {} “{}” would send what it holds; {{user}} sends it themself unless their own words ask to send it{}. When they asked for exactly this, pass owner_asked quoting their recent words asking to send (“send it”, “wyślij”, “press enter”).", f.kind, f.label, send_why());
        }
        return Ok(());
    }
    if f.kind != "field" && (presses || key == "space") {
        return check_press(&f.kind, &f.label, r, owner_lines);
    }
    Ok(())
}

// ---- the helper process ----

static DATA: OnceLock<PathBuf> = OnceLock::new();
static HELPER: Mutex<Option<Helper>> = Mutex::new(None);
static LOOKS: Mutex<Option<HashMap<String, Look>>> = Mutex::new(None);

type Waiters = Arc<Mutex<HashMap<String, mpsc::Sender<Value>>>>;
struct Helper {
    child: Child,
    stdin: ChildStdin,
    waiters: Waiters,
    n: u64,
}

/// Where the helper keeps its pictures, state files and `runs.jsonl` (the app's data folder + `workscreen`).
pub fn set_data_dir(dir: PathBuf) {
    let _ = DATA.set(dir);
}
fn data_dir() -> PathBuf {
    DATA.get().cloned().unwrap_or_else(|| std::env::temp_dir().join("heimdall-workscreen"))
}
/// `HEIMDALL_WORKSCREEN`, else `Contents/Helpers/heimdall-workscreen` beside the running app.
fn helper_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("HEIMDALL_WORKSCREEN") {
        return Some(PathBuf::from(p));
    }
    let exe = std::env::current_exe().ok()?;
    let p = exe.parent()?.parent()?.join("Helpers/heimdall-workscreen");
    p.exists().then_some(p)
}

fn spawn() -> Result<Helper> {
    let Some(path) = helper_path() else {
        bail!("WORKSCREEN_MISSING: this Heimdall has no work-screen helper (Contents/Helpers/heimdall-workscreen); use find and press instead.")
    };
    let data = data_dir();
    std::fs::create_dir_all(&data)?;
    use std::os::unix::process::CommandExt as _;
    let mut child = Command::new(&path)
        .process_group(0)   // its own group: a signal to Heimdall's group never reaches it; it puts windows back on stdin close
        .arg(&data)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(std::fs::OpenOptions::new().create(true).append(true).open(data.join("helper.log")).map(Stdio::from).unwrap_or(Stdio::null()))
        .spawn()
        .map_err(|e| anyhow::anyhow!("WORKSCREEN_FAILED: could not start the work-screen helper ({e})"))?;
    // The session's watcher: its own process, beside the helper, exits when the session is over.
    let dir = path.parent().map(PathBuf::from).unwrap_or_default();
    match Command::new(dir.join("heimdall-workscreen-watch"))
        .process_group(0)
        .arg(&data)
        .arg(child.id().to_string())
        .arg(&path)
        .arg(dir.join("heimdall-workscreen-displays"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(mut w) => {
            std::thread::spawn(move || {
                let _ = w.wait();
            });
        }
        Err(e) => {
            // No watcher, no work screen: stop the helper again.
            let _ = child.kill();
            let _ = child.wait();
            bail!("WORKSCREEN_FAILED: could not start the work screen's watcher ({e}); nothing was opened")
        }
    }
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let waiters: Waiters = Arc::default();
    let w = waiters.clone();
    std::thread::Builder::new().name("workscreen-reader".into()).spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            let id = v["id"].as_str().unwrap_or_default().to_owned();
            if let Some(tx) = w.lock().unwrap().remove(&id) {
                let _ = tx.send(v);
            }
        }
        // The helper is gone: wake every caller, forget what it held, and if it left windows out (state files),
        // start a new one at once: it puts them back first thing.
        for (_, tx) in w.lock().unwrap().drain() {
            let _ = tx.send(json!({"ok": false, "dead": true, "text": "the work-screen helper stopped"}));
        }
        // The watcher puts back any window it left; the next call starts a new helper, which repairs first too.
        if let Ok(mut looks) = LOOKS.lock() {
            *looks = None;
        }
    })?;
    Ok(Helper { child, stdin, waiters, n: 0 })
}

/// One request to `session`, answered within `timeout`. Busy is an answer, not a failure: nothing is sent twice.
fn call(session: &str, words: Vec<String>, timeout: Duration) -> Result<Value> {
    let (rx, id) = {
        let mut guard = HELPER.lock().unwrap();
        if guard.as_mut().is_none_or(|h| h.child.try_wait().ok().flatten().is_some()) {
            *guard = Some(spawn()?);
        }
        let h = guard.as_mut().unwrap();
        h.n += 1;
        let id = format!("h{}", h.n);
        let (tx, rx) = mpsc::channel();
        h.waiters.lock().unwrap().insert(id.clone(), tx);
        let line = json!({"id": id, "session": session, "args": words}).to_string() + "\n";
        if h.stdin.write_all(line.as_bytes()).and_then(|_| h.stdin.flush()).is_err() {
            *guard = None;
            bail!("WORKSCREEN_FAILED: the work-screen helper stopped; call again (a new one starts and puts any window back first)");
        }
        (rx, id)
    };
    match rx.recv_timeout(timeout) {
        Ok(v) if v["dead"].as_bool() == Some(true) => bail!("WORKSCREEN_FAILED: the work-screen helper stopped during this call; a new one puts the window back. Call open again to continue."),
        Ok(v) => Ok(v),
        Err(_) => {
            // Is the helper alive and only this app busy, or stuck? Its status answers on its own queue.
            if alive() {
                bail!("WORKSCREEN_BUSY: {session} is still working on an earlier call ({id}); nothing was sent twice. Call see in a few seconds.");
            }
            stop_stuck();
            bail!("WORKSCREEN_STOPPED: the work-screen helper stopped answering, so it was stopped; its watcher puts every window back. Call open again to continue (a new helper starts).")
        }
    }
}

/// The helper answers a status request within 5 s.
fn alive() -> bool {
    let (rx, ok) = {
        let mut guard = HELPER.lock().unwrap();
        let Some(h) = guard.as_mut() else { return false };
        h.n += 1;
        let id = format!("s{}", h.n);
        let (tx, rx) = mpsc::channel();
        h.waiters.lock().unwrap().insert(id.clone(), tx);
        let ok = h.stdin.write_all((json!({"status": true, "id": id}).to_string() + "\n").as_bytes()).and_then(|_| h.stdin.flush()).is_ok();
        (rx, ok)
    };
    ok && rx.recv_timeout(Duration::from_secs(5)).is_ok_and(|v| v["ok"].as_bool() == Some(true))
}

/// Stops a stuck helper: TERM (it puts windows back), KILL after 5 s. Its pid only, never its group: the display
/// holder sees its input close and removes the screens one at a time; the watcher puts back what is left.
fn stop_stuck() {
    let old = HELPER.lock().unwrap().take();
    if let Some(mut h) = old {
        let pid = h.child.id() as i32;
        unsafe { libc_kill(pid, 15) };
        for _ in 0..50 {
            if h.child.try_wait().ok().flatten().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = h.child.kill();
        let _ = h.child.wait();
    }
}
extern "C" {
    #[link_name = "kill"]
    fn libc_kill(pid: i32, sig: i32) -> i32;
}

/// Control Apps turned off, or Heimdall quitting: every window goes back (the helper does it as its stdin closes).
/// How many times `shutdown` ran in this process (each one puts every work-screen window back): what tests read.
static RELEASES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub fn releases() -> u64 {
    RELEASES.load(std::sync::atomic::Ordering::Acquire)
}

pub fn shutdown() {
    RELEASES.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    if let Some(h) = HELPER.lock().unwrap().take() {
        drop(h.stdin);
        let mut child = h.child;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
    if let Ok(mut looks) = LOOKS.lock() {
        *looks = None;
    }
}

fn session_of(app: &str) -> String {
    app.trim().to_lowercase()
}
/// The work screen holds this app now (`click` and `type` then act there).
pub fn holds(app: &str) -> bool {
    LOOKS.lock().unwrap().as_ref().is_some_and(|m| m.contains_key(&session_of(app)))
}
fn look(app: &str) -> Option<Look> {
    LOOKS.lock().unwrap().as_ref().and_then(|m| m.get(&session_of(app)).cloned())
}
fn remember(app: &str, l: Option<Look>) {
    let mut g = LOOKS.lock().unwrap();
    let m = g.get_or_insert_with(HashMap::new);
    match l {
        Some(l) => {
            m.insert(session_of(app), l);
        }
        None => {
            m.remove(&session_of(app));
        }
    }
}

/// The answer: the helper's text, and for `open` and `see` the picture (JPEG).
pub struct Answer {
    pub text: String,
    pub image: Option<Vec<u8>>,
}

/// Seeing off refuses the work screen, which reads the app's window as a picture, except `done`: putting a window
/// back always works (review 20 Nov S3), so nothing is stranded on a display the user cannot see.
pub fn seeing_allows(action: crate::Action, seeing: bool) -> Result<()> {
    if !seeing && action != crate::Action::Done {
        bail!("SEEING_OFF: Seeing is off ({{user}}'s privacy switch), so the work screen, which reads the app's window as a picture, is off too (done still puts a window back). Use find and press by the names {{user}} gave, or tell them Seeing is off.");
    }
    Ok(())
}

/// Before typing with `send`: his words must ask to send, and Return must be allowed where the focus is, so nothing
/// is typed that then cannot be sent (review 20 Nov S1).
pub fn check_type_send(l: &Look, r: &Request, owner_lines: &[String]) -> Result<()> {
    crate::send_allowed(r, owner_lines)?;
    check_key(l, "return", r, owner_lines).map_err(|e| anyhow::anyhow!("REFUSED: not typed: {e}; type without send."))
}

/// One work-screen call. `app` is the app as resolved from the running apps (bundle id for the refusals), or as named
/// when it is not running yet (`open` starts it in the background).
pub fn run(r: &Request, app: &AppInfo, owner_lines: &[String], seeing: bool) -> Result<Answer> {
    use crate::Action::*;
    seeing_allows(r.action, seeing)?;
    if let Some(why) = crate::refused_app(app) {
        bail!("REFUSED: {} is {why}; Heimdall never controls it. Ask {{user}} to do it themself.", app.name);
    }
    let session = session_of(&app.name);
    let need = |verb: &str| -> Result<Look> {
        look(&app.name).ok_or_else(|| anyhow::anyhow!("NOT_OPEN: {} is not on the work screen; call open with app “{}” first, then {verb}.", app.name, app.name))
    };
    let words: Vec<String>;
    let mut timeout = Duration::from_secs(30);
    match r.action {
        Open => {
            words = vec!["open".into(), app.name.clone()];
            // Five screens at most: a sixth open waits in the helper, in order, up to ten minutes.
            timeout = Duration::from_secs(11 * 60);
        }
        See => {
            need("see")?;
            words = vec!["see".into()];
        }
        Click => {
            let l = need("click")?;
            let (target, w) = match (r.target, r.point) {
                (Some(n), _) => {
                    let Some(t) = l.targets.iter().find(|t| t.id == n) else {
                        bail!("NOT_FOUND: no target {n} in {}'s last picture; call see for the current numbers.", app.name)
                    };
                    (Some(t.clone()), vec!["click".into(), n.to_string()])
                }
                (None, Some((x, y))) => (l.judge(x, y).cloned(), vec!["click".into(), format!("{x}"), format!("{y}")]),
                (None, None) => bail!("INVALID_ARGUMENT: on the work screen, click takes target (a number from see) or x and y in the picture's pixels"),
            };
            check_click(&l, target.as_ref(), r, owner_lines)?;
            let mut w = w;
            if r.right {
                w.push("--right".into());
            }
            words = w;
        }
        Type => {
            let l = need("type")?;
            check_type(&l)?;
            if r.send {
                check_type_send(&l, r, owner_lines)?;
            }
            words = vec!["type".into(), r.text.clone().unwrap_or_default()];
            timeout = Duration::from_secs(60);
        }
        Key => {
            let l = need("key")?;
            let combo = r.key.clone().unwrap_or_default();
            check_key(&l, &combo, r, owner_lines)?;
            words = vec!["key".into(), combo];
        }
        Scroll => {
            let l = need("scroll")?;
            check_window(&l)?;
            let mut w = vec!["scroll".into()];
            match (r.target, r.point) {
                (Some(n), _) => w.push(n.to_string()),
                (None, Some((x, y))) => {
                    w.push(format!("{x}"));
                    w.push(format!("{y}"));
                }
                _ => {}
            }
            w.push(r.direction.clone().unwrap_or_else(|| "down".into()));
            words = w;
        }
        Done => {
            words = vec!["done".into()];
            timeout = Duration::from_secs(60);
        }
        _ => bail!("INVALID_ARGUMENT: that action is not a work-screen action"),
    }
    let v = call(&session, words, timeout)?;
    let ok = v["ok"].as_bool().unwrap_or(false);
    let mut text = v["text"].as_str().unwrap_or_default().to_owned();
    // The picture: read once and deleted (it shows the user's app; nothing keeps it).
    let image = v["picture"].as_str().and_then(|p| {
        let bytes = std::fs::read(p).ok();
        let _ = std::fs::remove_file(p);
        bytes
    });
    if !ok {
        if r.action == Open {
            remember(&app.name, None);
        }
        bail!("WORKSCREEN: {text}");
    }
    match r.action {
        Done if v["pending"].as_bool() != Some(true) => remember(&app.name, None),
        Done => {}
        _ => {
            // The helper names the app it opened (a running app can differ in case); refused by bundle id too.
            if let Some(bundle) = v["bundle"].as_str() {
                let real = AppInfo { name: v["app"].as_str().unwrap_or(&app.name).to_owned(), bundle_id: bundle.to_owned(), pid: -1, active: false };
                if let Some(why) = crate::refused_app(&real) {
                    let _ = call(&session, vec!["done".into()], Duration::from_secs(60));
                    remember(&app.name, None);
                    bail!("REFUSED: {} is {why}; Heimdall never controls it, so its window went straight back.", real.name);
                }
            }
            if let Some(l) = Look::from_reply(&app.name, &v) {
                remember(&app.name, Some(l));
            }
        }
    }
    // Review 20 Nov (S1): `type` with `send` presses Return after the text, through the key rule checked above;
    // the answer says plainly when it did not.
    if r.action == Type && r.send {
        text = sent_after_typing(text, call(&session, vec!["key".into(), "return".into()], timeout));
    }
    if matches!(r.action, Open | See) && image.is_some() {
        text.push_str("\nThe picture is attached; its yellow numbers are the targets.");
    }
    Ok(Answer { text, image })
}

/// The answer to `type` with `send`: sent only when the helper pressed Return; otherwise NOT_SENT, plainly.
fn sent_after_typing(typed: String, key: Result<Value>) -> String {
    match key {
        Ok(v) if v["ok"].as_bool() == Some(true) => format!("{typed}\nSent: Return pressed."),
        Ok(v) => format!("{typed}\nNOT_SENT: Return was not pressed ({}); the text is typed but nothing was sent.", v["text"].as_str().unwrap_or("no answer")),
        Err(e) => format!("{typed}\nNOT_SENT: Return was not pressed ({e}); the text is typed but nothing was sent."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look(title: &str, targets: &[(u64, &str, &str)], focus: Option<(&str, &str)>) -> Look {
        Look {
            app: "Discord".into(),
            title: title.into(),
            targets: targets.iter().enumerate().map(|(i, (id, k, l))| Target { id: *id, kind: (*k).into(), label: (*l).into(), x: 10.0, y: 40.0 * i as f64, w: 100.0, h: 30.0 }).collect(),
            focus: focus.map(|(k, l)| Focus { kind: k.into(), label: l.into() }),
        }
    }
    fn req(owner_asked: Option<&str>) -> Request {
        Request::from_args(&json!({"action":"key","app":"Discord","key":"return","owner_asked":owner_asked})).unwrap()
    }
    fn said(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn return_in_a_message_box_is_send_and_needs_his_words() {
        let l = look("#chat | LockedIn - Discord", &[(41, "field", "Message #chat")], Some(("field", "Message #chat")));
        let owner_lines = said(&["click on the server, go into some kind of text chat and send a message"]);
        let e = check_key(&l, "return", &req(None), &owner_lines).unwrap_err().to_string();
        assert!(e.starts_with("REFUSED") && e.contains("send"), "{e}");
        assert!(check_key(&l, "return", &req(Some("send a message")), &owner_lines).is_ok());
        // words that are not his never count
        assert!(check_key(&l, "return", &req(Some("send a message")), &said(&["what is the weather"])).is_err());
        // "don't send" is not an ask
        assert!(check_key(&l, "return", &req(Some("don't send a message")), &said(&["don't send a message yet"])).is_err());
        // shift+return is still Return
        assert!(check_key(&l, "shift+return", &req(None), &owner_lines).is_err());
        // other keys in the box are fine
        assert!(check_key(&l, "up", &req(None), &owner_lines).is_ok());
    }

    #[test]
    fn return_or_space_on_a_focused_control_is_pressing_it() {
        let buy = look("Store", &[(3, "button", "Buy now")], Some(("button", "Buy now")));
        assert!(check_key(&buy, "space", &req(None), &[]).unwrap_err().to_string().contains("buy or pay"));
        let del = look("Mail", &[(3, "button", "Delete")], Some(("button", "Delete")));
        assert!(check_key(&del, "return", &req(None), &[]).is_err());
        assert!(check_key(&del, "return", &req(Some("press Delete")), &said(&["press Delete for me"])).is_ok());
        let plain = look("Notes", &[(3, "button", "Bold")], Some(("button", "Bold")));
        assert!(check_key(&plain, "space", &req(None), &[]).is_ok());
    }

    #[test]
    fn only_moving_finding_selecting_and_copying_shortcuts_pass() {
        let l = look("Inbox - Mail", &[(1, "row", "Lunch tomorrow")], Some(("row", "Lunch tomorrow")));
        for bad in ["cmd+shift+d", "cmd+backspace", "cmd+d", "cmd+q", "cmd+w", "ctrl+d", "command+delete", "cmd+v"] {
            assert!(check_key(&l, bad, &req(None), &[]).is_err(), "{bad}");
        }
        for ok in ["cmd+k", "cmd+f", "cmd+a", "cmd+c", "up", "tab", "shift+tab", "esc", "alt+down", "pagedown"] {
            assert!(check_key(&l, ok, &req(None), &[]).is_ok(), "{ok}");
        }
        // Delete outside a text field deletes the selection: his words with "delete"
        assert!(check_key(&l, "delete", &req(None), &[]).is_err());
        assert!(check_key(&l, "delete", &req(Some("delete that email")), &said(&["delete that email please"])).is_ok());
        let field = look("x", &[(1, "field", "Search")], Some(("field", "Search")));
        assert!(check_key(&field, "backspace", &req(None), &[]).is_ok(), "editing text is fine");
    }

    #[test]
    fn a_blank_point_next_to_a_control_counts_as_that_control() {
        let l = look("x", &[(5, "button", "Send")], None);
        // the button is at x 10..110, y 0..30; a point 15 px right of it counts as the button
        assert_eq!(l.judge(125.0, 15.0).map(|t| t.id), Some(5));
        assert_eq!(l.judge(300.0, 15.0), None);
    }

    #[test]
    fn windows_with_secrets_or_payment_are_refused() {
        let pw = look("Sign in", &[(1, "field", "Email"), (2, "password", "Password")], None);
        assert!(check_window(&pw).unwrap_err().to_string().contains("password field"));
        let card = look("Settings", &[(1, "field", "Card number")], None);
        assert!(check_window(&card).unwrap_err().to_string().contains("payment form"));
        let title = look("Checkout", &[], None);
        assert!(check_window(&title).is_err());
        assert!(check_type(&pw).is_err());
        let fine = look("#chat | LockedIn - Discord", &[(1, "link", "chat (text channel)")], None);
        assert!(check_window(&fine).is_ok());
    }

    #[test]
    fn clicks_follow_the_press_rules() {
        let l = look("x", &[(5, "button", "Send"), (6, "button", "Subscribe"), (7, "link", "chat (text channel)")], None);
        let r = Request::from_args(&json!({"action":"click","app":"Discord","target":5})).unwrap();
        assert!(check_click(&l, Some(&l.targets[0]), &r, &[]).is_err());
        assert!(check_click(&l, Some(&l.targets[1]), &r, &[]).unwrap_err().to_string().contains("buy or pay"));
        assert!(check_click(&l, Some(&l.targets[2]), &r, &[]).is_ok());
        let asked = Request::from_args(&json!({"action":"click","app":"Discord","target":5,"owner_asked":"press Send"})).unwrap();
        assert!(check_click(&l, Some(&l.targets[0]), &asked, &said(&["press Send please"])).is_ok());
        // a point on the button is the button
        assert_eq!(l.hit(50.0, 15.0).map(|t| t.id), Some(5));
        assert_eq!(l.hit(500.0, 500.0), None);
    }

    /// Review 20 Nov (S2): on the work screen his words asking to send in any form count for Return in a message box,
    /// Return with nothing in focus and a Send or Post target, as on the Accessibility route; spending never does, and
    /// deleting or approving still need his words naming the button.
    #[test]
    fn the_send_rule_is_the_accessibility_routes() {
        let lines = said(&["wyślij to Ani", "post that in #general", "type it and press enter", "send the money to Anna", "don't send it yet", "send it"]);
        let boxed = look("#chat - Discord", &[(41, "field", "Message #chat")], Some(("field", "Message #chat")));
        let none = look("#chat - Discord", &[(41, "field", "Message #chat")], None);
        for q in ["wyślij to Ani", "post that", "press enter", "send it"] {
            assert!(check_key(&boxed, "return", &req(Some(q)), &lines).is_ok(), "{q}");
            assert!(check_key(&none, "return", &req(Some(q)), &lines).is_ok(), "{q}");
        }
        assert!(check_key(&boxed, "return", &req(Some("send the money")), &lines).unwrap_err().to_string().contains("buying and paying"));
        assert!(check_key(&boxed, "return", &req(Some("send it yet")), &lines).is_err(), "negated");
        let l = look("x", &[(5, "button", "Send"), (6, "button", "Post"), (7, "button", "Delete"), (8, "button", "Approve")], None);
        let click = |n: u64, q: &str| Request::from_args(&json!({"action":"click","app":"Discord","target":n,"owner_asked":q})).unwrap();
        assert!(check_click(&l, Some(&l.targets[0]), &click(5, "wyślij to Ani"), &lines).is_ok());
        assert!(check_click(&l, Some(&l.targets[1]), &click(6, "post that"), &lines).is_ok());
        assert!(check_click(&l, Some(&l.targets[0]), &click(5, "send the money"), &lines).is_err(), "spending");
        assert!(check_click(&l, Some(&l.targets[2]), &click(7, "send it"), &lines).is_err(), "delete needs its name");
        assert!(check_click(&l, Some(&l.targets[3]), &click(8, "send it"), &lines).is_err(), "approve needs its name");
        assert!(check_click(&l, Some(&l.targets[2]), &click(7, "press Delete"), &said(&["press Delete for me"])).is_ok());
        // A send-type button named by his words still goes ("press Reply"), with no money in them.
        let reply = look("x", &[(9, "button", "Reply")], None);
        assert!(check_click(&reply, Some(&reply.targets[0]), &click(9, "press Reply"), &said(&["press Reply"])).is_ok());
        assert!(check_click(&l, Some(&l.targets[0]), &click(5, "press Send to pay"), &said(&["press Send to pay"])).is_err(), "spending");
    }

    /// Review 20 Nov (S1): `type` with `send` checks the send before typing, and the answer says sent only when Return
    /// was pressed.
    #[test]
    fn type_with_send_presses_return_or_says_not_sent() {
        let boxed = look("#chat - Discord", &[(41, "field", "Message #chat")], Some(("field", "Message #chat")));
        let lines = said(&["write see you at six and send it"]);
        let typed = |q: Option<&str>| Request::from_args(&json!({"action":"type","app":"Discord","text":"see you at six","send":true,"owner_asked":q})).unwrap();
        assert!(check_type_send(&boxed, &typed(Some("send it")), &lines).is_ok());
        assert!(check_type_send(&boxed, &typed(None), &lines).unwrap_err().to_string().starts_with("REFUSED"));
        assert!(check_type_send(&boxed, &typed(Some("see you at six")), &lines).is_err(), "no ask to send");
        let del = look("Mail", &[(3, "button", "Delete")], Some(("button", "Delete")));
        assert!(check_type_send(&del, &typed(Some("send it")), &lines).unwrap_err().to_string().contains("not typed"), "Return would press Delete");
        let sent = sent_after_typing("typed".into(), Ok(json!({"ok":true,"text":"pressed return"})));
        assert!(sent.contains("Sent") && !sent.contains("NOT_SENT"), "{sent}");
        let refused = sent_after_typing("typed".into(), Ok(json!({"ok":false,"text":"the window went away"})));
        assert!(refused.contains("NOT_SENT") && refused.contains("window went away"), "{refused}");
        let dead = sent_after_typing("typed".into(), Err(anyhow::anyhow!("BUSY: no answer")));
        assert!(dead.contains("NOT_SENT") && dead.contains("BUSY"), "{dead}");
    }

    /// Review 20 Nov (S3): with Seeing off, only putting a window back passes.
    #[test]
    fn seeing_off_still_puts_windows_back() {
        use crate::Action::*;
        assert!(seeing_allows(Done, false).is_ok());
        for a in [Open, See, Click, Type, Key, Scroll] {
            assert!(seeing_allows(a, false).unwrap_err().to_string().starts_with("SEEING_OFF"), "{a:?}");
            assert!(seeing_allows(a, true).is_ok());
        }
    }

    #[test]
    fn reads_the_helpers_reply() {
        let v = json!({"ok":true,"title":"#chat | LockedIn - Discord","focus":{"kind":"field","label":"Message #chat","value":""},
            "targets":[{"id":41,"kind":"field","label":"Message #chat","x":440,"y":700,"w":300,"h":40}]});
        let l = Look::from_reply("Discord", &v).unwrap();
        assert_eq!(l.focus.unwrap().label, "Message #chat");
        assert_eq!(l.targets[0].id, 41);
        assert_eq!(Look::from_reply("Discord", &json!({"ok":true,"text":"typed"})), None);
    }
}
