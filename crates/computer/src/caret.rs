//! Text at the caret of whatever has focus, as a paste (Toby, 16 Nov 12:44: "I select the field and you just blindly
//! paste in, mimic the keyboard typing or equivalent. I don't want you to know where you're sending this."). Used by the
//! spoken "write …" fast path and the agent's `write_at_caret` tool.
//!
//! Nothing is targeted: the text goes on the general pasteboard, Command-V goes to the app that owns the focused field,
//! and the pasteboard he had is put back once the app has read it, unless something new was copied meanwhile. A paste
//! works in every app that accepts typing (Electron and Discord included, where synthetic Unicode key events drop
//! characters) and puts Polish letters in whole. Return is pressed only when asked (`send`).
//!
//! Checked, never blind (17 Nov 10:42: "Coal Rush 1990" was reported written into YouTube's search in Ego Lite and
//! nothing arrived). Before the paste Accessibility says what has keyboard focus ([`Field`]): a Heimdall window, or no
//! editable text field, refuses with nothing pasted and his pasteboard untouched. After it the field's text is read back
//! for up to [`VERIFY_MS`]: only text seen there is WRITTEN; a field that cannot be read back is PASTED, NOT CONFIRMED; a
//! readable field that did not change is NOT_WRITTEN.
//!
//! How Command-V is posted ([`Post`]): to the focused field's process (`CGEventPostToPid`) first. The keystroke then
//! reaches the process whose field was checked even when a non-activating panel (Heimdall's islands) or another window
//! holds the HID keyboard focus; Chromium and Electron handle Command-V from the event's own flags, through
//! `NSApplication sendEvent:` and the Edit menu's key equivalent, so an event in their queue pastes like a typed one.
//! The HID tap (to whatever has focus, as his keyboard would) is the fallback: when the process is unknown, when
//! `HEIMDALL_CARET_POST=hid` asks for it, and once more when a readable field did not change after the first.
//!
//! A third route needs no keystroke and no clipboard ([`Field::set_selected_text`], night 19-20 Nov: Ego Lite logged
//! `method=pid+hid result=unchanged` with nothing to tell a paste that landed elsewhere from a field whose AX value
//! never moves): Accessibility sets `AXSelectedText` on the checked element, which replaces the selection or inserts
//! at the caret, and the value is read back as after a paste. See [`write`] for where it sits in the order.
//!
//! The one log line names the frontmost app (bundle id, pid, name), its focused window's title (at most
//! [`TITLE_CHARS`]), the field's owner, every route tried with the field's length before and after it (`?` when it
//! cannot be read), and which route landed.
//!
//! The logic runs over [`Caret`] and [`Field`]; `MacCaret` and `crate::mac::MacField` (macOS) are the real ones, the
//! tests use recorders.
use anyhow::Result;

/// After Command-V, before Return: the app has handled the paste.
pub const RETURN_AFTER_MS: u64 = 150;
/// After Command-V, before the old pasteboard is put back: the app has read the text (Electron reads it late).
pub const RESTORE_AFTER_MS: u64 = 600;
/// The same wait when his clipboard held something concealed (a password manager's copy, `org.nspasteboard.ConcealedType`):
/// it still comes back, and the app has had ample time to read ours first.
pub const RESTORE_CONCEALED_MS: u64 = 1500;
/// The longest text put at the caret.
pub const MAX_CHARS: usize = 4000;
/// After Command-V the field is read back for at most this long.
pub const VERIFY_MS: u64 = 400;
/// Between two read-backs.
pub const POLL_MS: u64 = 50;
/// A readable field unchanged this long after the first Command-V gets the HID tap's (review 17 Nov: a slow app's
/// first paste must not be doubled).
pub const FALLBACK_AFTER_MS: u64 = 800;
/// The longest window title or app name in the log line.
pub const TITLE_CHARS: usize = 80;

/// How a key event is posted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Post {
    /// `CGEventPostToPid` to the focused field's process.
    Pid(i32),
    /// `CGEventPost(kCGHIDEventTap)`: to whatever has focus, as his keyboard would.
    Hid,
}
impl Post {
    fn name(self) -> &'static str {
        match self {
            Post::Pid(_) => "pid",
            Post::Hid => "hid",
        }
    }
}

pub trait Caret {
    /// The pasteboard as it is: every item with every type's data.
    type Saved;
    fn save(&mut self) -> Self::Saved;
    /// Whether what was saved is marked concealed or transient.
    fn concealed(saved: &Self::Saved) -> bool;
    /// Replace the pasteboard with `text`; returns its change count after the write.
    fn put_text(&mut self, text: &str) -> Result<i64>;
    fn change_count(&self) -> i64;
    fn restore(&mut self, saved: Self::Saved) -> Result<()>;
    /// Command-V, posted as `how`.
    fn paste(&mut self, how: Post) -> Result<()>;
    fn press_return(&mut self, how: Post) -> Result<()>;
    fn wait(&mut self, ms: u64);
    /// The one log line of a write (no text, only its length).
    fn log(&mut self, line: &str);
}

/// An app as macOS names it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct App {
    pub pid: i32,
    pub name: String,
    pub bundle_id: String,
}

/// The element with keyboard focus.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Focused {
    /// The app the element belongs to (a non-activating panel's owner can differ from the frontmost app).
    pub owner: App,
    pub role: String,
    pub subrole: String,
    /// It takes typed text ([`editable`]).
    pub editable: bool,
    /// Its text now; `None` when it cannot be read (a password field, no `AXValue`).
    pub value: Option<String>,
}

/// What has keyboard focus, through Accessibility.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Focus {
    /// The frontmost app (for the log, and the name when nothing has focus).
    pub front: App,
    /// The system-wide focused element, `None` when Accessibility names none.
    pub element: Option<Focused>,
    /// The app did not answer Accessibility within the focus check's budget.
    pub unanswered: bool,
}

pub trait Field {
    /// What has keyboard focus now (for a Chromium or Electron app, its web contents switched on first).
    fn focus(&mut self) -> Focus;
    /// The text of the element [`Field::focus`] found, read again; `None` when it cannot be read.
    fn value_now(&mut self) -> Option<String>;
    /// Whether that element is still the system-wide focused element (before a second paste through the HID tap,
    /// which goes wherever the keyboard focus is).
    fn still_focused(&mut self) -> bool;
    /// Whether a read-back took near its message timeout (the app is busy): no second paste then.
    fn slow(&self) -> bool {
        false
    }
    /// Whether Heimdall may use Accessibility at all.
    fn trusted(&self) -> bool {
        true
    }
    /// How Command-V goes by default: `HEIMDALL_CARET_POST=hid` asks for the HID tap.
    fn prefer_hid(&self) -> bool {
        false
    }
    /// The title of the frontmost app's focused window (`AXFocusedWindow`'s `AXTitle`), for the log only.
    fn window_title(&mut self) -> Option<String> {
        None
    }
    /// Whether the element [`Field::focus`] found takes `AXSelectedText` (the keystroke-free route).
    fn selected_text_settable(&mut self) -> bool {
        false
    }
    /// Sets `AXSelectedText` on that element: replaces its selection with `text`, or inserts `text` at its caret.
    fn set_selected_text(&mut self, _text: &str) -> Result<()> {
        anyhow::bail!("AXSelectedText is not settable here")
    }
}

/// Roles that take typed text whatever else they say.
const TEXT_ROLES: [&str; 4] = ["AXTextField", "AXTextArea", "AXSearchField", "AXComboBox"];
/// Roles whose value is settable but is not text.
const NOT_TEXT: [&str; 14] = [
    "AXSlider", "AXCheckBox", "AXRadioButton", "AXIncrementor", "AXScrollBar", "AXPopUpButton", "AXColorWell",
    "AXDisclosureTriangle", "AXSplitter", "AXValueIndicator", "AXLevelIndicator", "AXStepper", "AXMenuButton", "AXButton",
];
/// Whether an element takes typed text: a text role (a password field included), or, for web contents, a settable
/// value or an editable ancestor (`AXEditableAncestor`, Chromium's contenteditable) on a role that is not a control.
pub fn editable(role: &str, subrole: &str, value_settable: bool, editable_ancestor: bool) -> bool {
    if TEXT_ROLES.contains(&role) || matches!(subrole, "AXSecureTextField" | "AXSearchField") {
        return true;
    }
    !NOT_TEXT.contains(&role) && (value_settable || editable_ancestor)
}

/// Heimdall's own windows and its islands helper (`FloatingIslands`): never pasted into.
pub fn heimdall(app: &App) -> bool {
    let id = app.bundle_id.to_ascii_lowercase();
    let name = app.name.to_ascii_lowercase();
    app.pid == std::process::id() as i32
        || id.starts_with("dev.heimdall")
        || id.starts_with("com.tobynoskillson.heimdall")
        || matches!(name.as_str(), "heimdall" | "heimdall alpha" | "floatingislands" | "floating islands")
}

/// What the read-back showed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seen {
    /// The text is there (more copies than before): how many arrived.
    Landed(usize),
    /// The field cannot be read back.
    Unreadable,
    /// It changed, but the text is not in it.
    Changed,
    /// Readable and the same as before.
    Unchanged,
    /// Unreadable before the paste, readable after: what was there before can't be told from the paste.
    NoBaseline,
}
impl Seen {
    fn name(self) -> &'static str {
        match self {
            Seen::Landed(_) => "verified",
            Seen::Unreadable => "unreadable",
            Seen::Changed => "changed_other",
            Seen::Unchanged => "unchanged",
            Seen::NoBaseline => "no_baseline",
        }
    }
}
fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}
/// Copies of `text` in `field`, whitespace squashed when the plain count finds none (a one-line field turns a line
/// break into a space).
fn copies(field: &str, text: &str) -> usize {
    match field.matches(text).count() {
        0 => {
            let t = squash(text);
            if t.is_empty() { 0 } else { squash(field).matches(t.as_str()).count() }
        }
        n => n,
    }
}
fn seen(before: Option<&str>, after: Option<&str>, text: &str) -> Seen {
    let Some(after) = after else { return Seen::Unreadable };
    let Some(_) = before else { return Seen::NoBaseline };
    let had = before.map_or(0, |b| copies(b, text));
    let now = copies(after, text);
    if now > had {
        Seen::Landed(now - had)
    } else if before == Some(after) {
        Seen::Unchanged
    } else {
        Seen::Changed
    }
}

/// One write at a time (the spoken command and the tool alike): a second write inside the first's wait would save our
/// text as "his" clipboard and put it back for good (review, night 16-17 Nov).
static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Reads the field back after a route every [`POLL_MS`] for up to `limit` ms; returns what it showed, the
/// milliseconds waited and the field's length at the last read (`None`: unreadable). A field unreadable before is
/// read once.
fn read_back<C: Caret, F: Field>(c: &mut C, f: &mut F, before: Option<&str>, text: &str, limit: u64) -> (Seen, u64, Option<usize>) {
    let mut waited = 0;
    let mut last = Seen::Unreadable;
    let mut len = None;
    while waited < limit {
        c.wait(POLL_MS);
        waited += POLL_MS;
        let now = f.value_now();
        len = now.as_deref().map(|v| v.chars().count());
        last = seen(before, now.as_deref(), text);
        if matches!(last, Seen::Landed(_)) || before.is_none() {
            break;
        }
    }
    (last, waited, len)
}

/// One way the text was put in the field, for the log: its name and the field's length before and after it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Route {
    name: &'static str,
    before: Option<usize>,
    /// `None` when unreadable after it.
    after: Option<usize>,
    /// The route itself failed (the `AXSelectedText` set was refused): `after` is not read.
    failed: bool,
}
impl Route {
    fn log(&self) -> String {
        let n = |v: Option<usize>| v.map_or("?".to_owned(), |v| v.to_string());
        if self.failed { format!("{}:{}>failed", self.name, n(self.before)) } else { format!("{}:{}>{}", self.name, n(self.before), n(self.after)) }
    }
}
/// `routes=… landed=…` of the log line.
fn routes_log(routes: &[Route], landed: Option<&'static str>) -> String {
    let r = if routes.is_empty() { "none".to_owned() } else { routes.iter().map(Route::log).collect::<Vec<_>>().join(",") };
    format!("routes={r} landed={}", landed.unwrap_or("none"))
}
/// A name or title for the log line: quoted, one line, no quote marks inside, at most [`TITLE_CHARS`].
fn quoted(s: &str) -> String {
    let one: String = s.chars().map(|c| if c == '"' { '\'' } else if c.is_control() { ' ' } else { c }).take(TITLE_CHARS).collect();
    format!("\"{}\"", one.trim())
}
/// `front=… front_pid=… front_name="…" window="…" owner=…` of the log line: where the keyboard focus is.
fn where_log(focus: &Focus, title: Option<&str>) -> String {
    let id = |a: &App| if a.bundle_id.is_empty() { if a.name.is_empty() { "?".to_owned() } else { a.name.replace(' ', "_") } } else { a.bundle_id.clone() };
    let owner = focus.element.as_ref().map_or("none".to_owned(), |e| format!("{}:{}", id(&e.owner), e.owner.pid));
    format!(
        "front={} front_pid={} front_name={} window={} owner={owner}",
        id(&focus.front),
        focus.front.pid,
        quoted(&focus.front.name),
        title.map_or("?".to_owned(), quoted)
    )
}

/// Puts `text` at the caret, then Return when `send`; the old pasteboard comes back afterwards. Returns one line:
/// `WRITTEN: …` (seen in the field) or `PASTED, NOT CONFIRMED: …`; an error starting `NOT_WRITTEN:` when nothing
/// reached a field.
pub fn write<C: Caret, F: Field>(c: &mut C, f: &mut F, text: &str, send: bool) -> Result<String> {
    anyhow::ensure!(!text.is_empty(), "NOT_WRITTEN: no text");
    anyhow::ensure!(text.chars().count() <= MAX_CHARS, "NOT_WRITTEN: the text is over {MAX_CHARS} characters");
    let _one = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let chars = text.chars().count();
    if !f.trusted() {
        c.log(&format!("write_at_caret front=? role=? editable=? method=none result=ax_denied chars={chars}"));
        anyhow::bail!("AX_DENIED: Heimdall has no Accessibility permission, so it cannot check the field or press keys; nothing was pasted");
    }
    let focus = f.focus();
    // The window title is asked only of an app that answered the focus check.
    let title = if focus.unanswered { None } else { f.window_title() };
    let place = where_log(&focus, title.as_deref());
    let (role, editable) = focus.element.as_ref().map_or(("none".to_owned(), false), |e| {
        (if e.subrole.is_empty() { e.role.clone() } else { format!("{}/{}", e.role, e.subrole) }, e.editable)
    });
    let log = |c: &mut C, method: &str, routes: &[Route], landed: Option<&'static str>, result: &str| {
        c.log(&format!(
            "write_at_caret {place} role={role} editable={editable} method={method} {} result={result} chars={chars}",
            routes_log(routes, landed)
        ))
    };
    let refuse = |c: &mut C, result: &str| log(c, "none", &[], None, result);
    // Before anything is pasted: the field that has focus.
    let field = match &focus.element {
        _ if focus.unanswered => {
            refuse(c, "unanswered");
            let app = if focus.front.name.is_empty() { "The frontmost app".to_owned() } else { focus.front.name.clone() };
            anyhow::bail!("NOT_WRITTEN: {app} did not answer Accessibility in time, so nothing was pasted");
        }
        Some(e) if heimdall(&e.owner) => {
            refuse(c, "refused_heimdall");
            anyhow::bail!("NOT_WRITTEN: a Heimdall window has focus, so nothing was pasted");
        }
        None if heimdall(&focus.front) => {
            refuse(c, "refused_heimdall");
            anyhow::bail!("NOT_WRITTEN: a Heimdall window has focus, so nothing was pasted");
        }
        Some(e) if e.editable && e.owner.pid <= 0 => {
            refuse(c, "refused_no_pid");
            anyhow::bail!("NOT_WRITTEN: the app that owns the focused field could not be identified, so nothing was pasted");
        }
        Some(e) if e.editable => e.clone(),
        _ => {
            refuse(c, "refused_no_field");
            let app = focus.element.as_ref().map(|e| &e.owner).filter(|o| !o.name.is_empty()).unwrap_or(&focus.front);
            let app = if app.name.is_empty() { "the frontmost app".to_owned() } else { app.name.clone() };
            anyhow::bail!("NOT_WRITTEN: no text field has keyboard focus in {app}, so nothing was pasted");
        }
    };
    let app = if field.owner.name.is_empty() { "the app".to_owned() } else { field.owner.name.clone() };
    let first = if f.prefer_hid() { Post::Hid } else { Post::Pid(field.owner.pid) };
    let before = field.value.as_deref();
    let len0 = before.map(|v| v.chars().count());

    let saved = c.save();
    let restore_after = if C::concealed(&saved) { RESTORE_CONCEALED_MS } else { RESTORE_AFTER_MS };
    let ours = match c.put_text(text) {
        Ok(n) => n,
        Err(e) => {
            let _ = c.restore(saved);
            refuse(c, "pasteboard_failed");
            return Err(e.context("NOT_WRITTEN: the pasteboard could not be written"));
        }
    };
    if let Err(e) = c.paste(first) {
        if c.change_count() == ours {
            let _ = c.restore(saved);
        }
        log(c, first.name(), &[Route { name: first.name(), before: len0, after: None, failed: true }], None, "paste_failed");
        return Err(e);
    }
    let (mut what, mut waited, mut len) = read_back(c, f, before, text, VERIFY_MS);
    let mut routes = vec![Route { name: first.name(), before: len0, after: len, failed: false }];
    // The keystroke that landed, for Return: Return goes the way the text went (the AX route: the first way).
    let mut how = first;
    // The routes after the first (review 17 Nov): only for a readable field still unchanged [`FALLBACK_AFTER_MS`]
    // after the first, read once more just before, with no slow read-back (a busy app may yet paste the first).
    //
    // Order, decided night 19-20 Nov: the keystroke to the field's process stays first, because it is the route checked
    // live in Electron, Discord and Chromium, and apps honour an `AXSelectedText` set unevenly (some accept it and fire
    // no input event, so a web app's own state never sees the text). The AX route comes second, before the HID tap: it
    // uses no clipboard and no keystroke and can reach only the element that was checked, while the HID tap goes
    // wherever the keyboard focus is (a non-activating panel's, another window's). The HID tap stays last.
    if what == Seen::Unchanged {
        let (later, w, l) = read_back(c, f, before, text, FALLBACK_AFTER_MS - waited);
        what = later;
        waited += w;
        len = l;
        routes[0].after = len;
        if what == Seen::Unchanged && !f.slow() {
            let now = f.value_now();
            len = now.as_deref().map(|v| v.chars().count());
            routes[0].after = len;
            what = seen(before, now.as_deref(), text);
            // The AX route: skipped when the element says AXSelectedText is not settable (and for text a C string
            // can't carry).
            if what == Seen::Unchanged && !text.contains('\0') && f.selected_text_settable() {
                let mut route = Route { name: "ax", before: len, after: None, failed: false };
                if f.set_selected_text(text).is_ok() {
                    let (again, w, l) = read_back(c, f, before, text, VERIFY_MS);
                    what = again;
                    waited += w;
                    len = l;
                    route.after = l;
                } else {
                    route.failed = true;
                }
                routes.push(route);
            }
            if what == Seen::Unchanged && first != Post::Hid && f.still_focused() && c.paste(Post::Hid).is_ok() {
                how = Post::Hid;
                let mut route = Route { name: "hid", before: len, after: None, failed: false };
                let (again, w, l) = read_back(c, f, before, text, VERIFY_MS);
                what = again;
                waited = w; // The restore wait counts from the last paste.
                route.after = l;
                routes.push(route);
            }
        }
    }
    let method = routes.iter().map(|r| r.name).collect::<Vec<_>>().join("+");
    let landed = matches!(what, Seen::Landed(_)).then(|| routes.last().map(|r| r.name)).flatten();
    // Return only after exactly one copy seen in the field: never into a field the paste did not reach, one it reached
    // twice, or one that can't confirm it (review 17 Nov).
    let mut returned = false;
    // Review 20 Nov: text set through Accessibility can show in a web app's field without the app's own state seeing
    // it, so Return there could send an empty or old draft: after the AX route, the text is written, not sent.
    let held_back = send && what == Seen::Landed(1) && landed == Some("ax");
    if send && what == Seen::Landed(1) && !held_back {
        if waited < RETURN_AFTER_MS {
            c.wait(RETURN_AFTER_MS - waited);
            waited = RETURN_AFTER_MS;
        }
        returned = c.press_return(how).is_ok();
    }
    // Not reached, or tried more than one way: a late Command-V must still find our text, not his old clipboard.
    let hold = if what == Seen::Unchanged || routes.len() > 1 { restore_after.max(RESTORE_CONCEALED_MS) } else { restore_after };
    c.wait(hold.saturating_sub(waited));
    // Something copied since (by him or an app) stays: only our own text is replaced by what was there.
    let restored = c.change_count() == ours && c.restore(saved).is_ok();
    log(c, &method, &routes, landed, what.name());
    let tail = format!(
        "{}{}",
        if returned { ", then Return" } else if held_back { "; not sent: it went in through Accessibility, which some apps do not register as typing, so Return was not pressed (ask them to press it, or write again)" } else { "" },
        if restored { "" } else { "; the clipboard was not put back" }
    );
    match what {
        Seen::Landed(1) => Ok(format!("WRITTEN: {chars} characters pasted at the caret (checked in {app}){tail}")),
        Seen::Landed(_) => Ok(format!("WRITTEN: {chars} characters pasted at the caret (checked in {app}); the text now appears more than once there, so check the field{tail}")),
        Seen::Unreadable => Ok(format!("PASTED, NOT CONFIRMED: {app}'s field can't be read back; {chars} characters were pasted at the caret{tail}")),
        Seen::NoBaseline => Ok(format!("PASTED, NOT CONFIRMED: {app}'s field could not be read before the paste, so its text can't be told from what was there; {chars} characters were pasted at the caret{tail}")),
        Seen::Changed => Ok(format!("PASTED, NOT CONFIRMED: {app}'s field changed but does not show the text; {chars} characters were pasted at the caret{tail}")),
        Seen::Unchanged => Err(anyhow::anyhow!(
            "NOT_WRITTEN: the paste did not reach the field in {app}{}",
            if restored { "" } else { "; the clipboard was not put back" }
        )),
    }
}

#[cfg(target_os = "macos")]
pub use mac::MacCaret;

#[cfg(target_os = "macos")]
mod mac {
    use super::{Caret, Post};
    use anyhow::{bail, Result};
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::{NSPasteboard, NSPasteboardItem, NSPasteboardTypeString, NSPasteboardWriting};
    use objc2_foundation::{NSArray, NSData, NSString};
    use std::ffi::c_void;

    type CF = *const c_void;
    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> bool;
        fn CGEventSourceCreate(state: i32) -> CF;
        fn CGEventCreateKeyboardEvent(source: CF, key: u16, down: bool) -> CF;
        fn CGEventSetFlags(event: CF, flags: u64);
        fn CGEventKeyboardSetUnicodeString(event: CF, length: usize, text: *const u16);
        fn CGEventPost(tap: u32, event: CF);
        fn CGEventPostToPid(pid: i32, event: CF);
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(value: CF);
    }
    const KEY_V: u16 = 9;
    const KEY_RETURN: u16 = 36;
    const COMMAND: u64 = 0x0010_0000;
    /// A private event source: his held keys never add to the events' modifiers.
    const SOURCE_PRIVATE: i32 = -1;
    /// Clipboard managers skip an item with these (nspasteboard.org): the text is passing through.
    const MARKERS: [&str; 2] = ["org.nspasteboard.TransientType", "org.nspasteboard.AutoGeneratedType"];

    /// The real pasteboard and keyboard. One per write.
    pub struct MacCaret {
        pb: Retained<NSPasteboard>,
    }
    impl Default for MacCaret {
        fn default() -> Self {
            Self { pb: NSPasteboard::generalPasteboard() }
        }
    }
    impl MacCaret {
        fn key(&self, how: Post, key: u16, flags: u64, text: Option<char>) -> Result<()> {
            if !unsafe { AXIsProcessTrusted() } {
                bail!("AX_DENIED: Heimdall has no Accessibility permission, so it cannot press keys");
            }
            let source = unsafe { CGEventSourceCreate(SOURCE_PRIVATE) };
            for down in [true, false] {
                let ev = unsafe { CGEventCreateKeyboardEvent(source, key, down) };
                if ev.is_null() {
                    if !source.is_null() {
                        unsafe { CFRelease(source) };
                    }
                    bail!("KEY_FAILED: the key event could not be made");
                }
                unsafe {
                    CGEventSetFlags(ev, flags);
                    if let Some(c) = text {
                        // The key's character too, so a layout that moves V still pastes.
                        let mut buf = [0u16; 2];
                        let units = c.encode_utf16(&mut buf);
                        CGEventKeyboardSetUnicodeString(ev, units.len(), units.as_ptr());
                    }
                    match how {
                        // Into the event queue of the process whose field was checked.
                        Post::Pid(pid) => CGEventPostToPid(pid, ev),
                        // kCGHIDEventTap: to whatever has focus, as his keyboard would.
                        Post::Hid => CGEventPost(0, ev),
                    }
                    CFRelease(ev);
                }
            }
            if !source.is_null() {
                unsafe { CFRelease(source) };
            }
            Ok(())
        }
    }
    impl Caret for MacCaret {
        type Saved = Vec<Vec<(Retained<NSString>, Retained<NSData>)>>;
        fn save(&mut self) -> Self::Saved {
            let items = self.pb.pasteboardItems().map(|a| a.to_vec()).unwrap_or_default();
            items
                .iter()
                .map(|item| item.types().iter().filter_map(|t| item.dataForType(&t).map(|d| (t.clone(), d))).collect())
                .collect()
        }
        fn concealed(saved: &Self::Saved) -> bool {
            saved.iter().flatten().any(|(t, _)| {
                let t = t.to_string();
                t == "org.nspasteboard.ConcealedType" || t == "org.nspasteboard.TransientType"
            })
        }
        fn put_text(&mut self, text: &str) -> Result<i64> {
            self.pb.clearContents();
            let item = NSPasteboardItem::new();
            let ok = item.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString });
            for m in MARKERS {
                item.setData_forType(&NSData::new(), &NSString::from_str(m));
            }
            let written = ok && self.pb.writeObjects(&NSArray::from_retained_slice(&[ProtocolObject::<dyn NSPasteboardWriting>::from_retained(item)]));
            if !written {
                bail!("the pasteboard refused the text");
            }
            Ok(self.pb.changeCount() as i64)
        }
        fn change_count(&self) -> i64 {
            self.pb.changeCount() as i64
        }
        fn restore(&mut self, saved: Self::Saved) -> Result<()> {
            self.pb.clearContents();
            if saved.is_empty() {
                return Ok(());
            }
            let items: Vec<_> = saved
                .into_iter()
                .map(|types| {
                    let item = NSPasteboardItem::new();
                    for (t, d) in types {
                        item.setData_forType(&d, &t);
                    }
                    ProtocolObject::<dyn NSPasteboardWriting>::from_retained(item)
                })
                .collect();
            if !self.pb.writeObjects(&NSArray::from_retained_slice(&items)) {
                bail!("the old pasteboard could not be put back");
            }
            Ok(())
        }
        fn paste(&mut self, how: Post) -> Result<()> {
            self.key(how, KEY_V, COMMAND, Some('v'))
        }
        fn press_return(&mut self, how: Post) -> Result<()> {
            self.key(how, KEY_RETURN, 0, None)
        }
        fn wait(&mut self, ms: u64) {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
        fn log(&mut self, line: &str) {
            eprintln!("{line}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pasteboard and keyboard that record, never the real ones.
    #[derive(Default)]
    struct Recorder {
        /// Shared by several recorders (the serialisation test).
        shared: Option<std::sync::Arc<std::sync::Mutex<Vec<String>>>>,
        name: &'static str,
        board: Vec<String>,
        count: i64,
        log: Vec<String>,
        lines: Vec<String>,
        /// Something else is copied while we wait.
        copied_meanwhile: Option<String>,
        fail_paste: bool,
    }
    impl Recorder {
        fn note(&mut self, line: String) {
            if let Some(s) = &self.shared {
                s.lock().unwrap().push(format!("{} {line}", self.name));
            }
            self.log.push(line);
        }
        fn keys(&self) -> Vec<&String> {
            self.log.iter().filter(|l| l.starts_with("paste") || l.starts_with("return")).collect()
        }
    }
    impl Caret for Recorder {
        type Saved = Vec<String>;
        fn save(&mut self) -> Vec<String> {
            self.note("save".into());
            self.board.clone()
        }
        fn concealed(saved: &Vec<String>) -> bool {
            saved.iter().any(|s| s.starts_with("concealed:"))
        }
        fn put_text(&mut self, text: &str) -> Result<i64> {
            self.board = vec![text.into()];
            self.count += 1;
            self.note(format!("put {text}"));
            Ok(self.count)
        }
        fn change_count(&self) -> i64 {
            self.count
        }
        fn restore(&mut self, saved: Vec<String>) -> Result<()> {
            self.note(format!("restore {}", saved.join("|")));
            self.board = saved;
            self.count += 1;
            Ok(())
        }
        fn paste(&mut self, how: Post) -> Result<()> {
            if self.fail_paste {
                anyhow::bail!("AX_DENIED: no permission");
            }
            self.note(format!("paste {} {}", how.name(), self.board.join("|")));
            Ok(())
        }
        fn press_return(&mut self, how: Post) -> Result<()> {
            self.note(format!("return {}", how.name()));
            Ok(())
        }
        fn wait(&mut self, ms: u64) {
            self.note(format!("wait {ms}"));
            if self.shared.is_some() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            if let Some(c) = self.copied_meanwhile.take() {
                self.board = vec![c];
                self.count += 1;
            }
        }
        fn log(&mut self, line: &str) {
            self.lines.push(line.into());
        }
    }

    /// A focused field that answers as told: its value after each read-back comes from `reads` (the last repeats).
    struct Fake {
        focus: Focus,
        reads: Vec<Option<String>>,
        read: usize,
        hid: bool,
        slow: bool,
        /// The element takes `AXSelectedText`.
        ax: bool,
        /// Setting it is refused.
        ax_fails: bool,
        /// Every `AXSelectedText` set.
        ax_set: Vec<String>,
        title: Option<String>,
    }
    impl Fake {
        fn field(app: &str, role: &str, before: Option<&str>, reads: &[Option<&str>]) -> Self {
            Fake {
                focus: Focus {
                    front: App { pid: 4242, name: app.into(), bundle_id: format!("test.{}", app.to_lowercase().replace(' ', "")) },
                    element: Some(Focused {
                        owner: App { pid: 4242, name: app.into(), bundle_id: format!("test.{}", app.to_lowercase().replace(' ', "")) },
                        role: role.into(),
                        subrole: String::new(),
                        editable: editable(role, "", false, false),
                        value: before.map(str::to_owned),
                    }),
                    unanswered: false,
                },
                reads: reads.iter().map(|r| r.map(str::to_owned)).collect(),
                read: 0,
                hid: false,
                slow: false,
                ax: false,
                ax_fails: false,
                ax_set: vec![],
                title: None,
            }
        }
        /// A field that shows the pasted text at the first read-back.
        fn takes(text: &str) -> Self {
            Self::field("Ego Lite", "AXTextField", Some(""), &[Some(text)])
        }
    }
    impl Field for Fake {
        fn focus(&mut self) -> Focus {
            self.focus.clone()
        }
        fn value_now(&mut self) -> Option<String> {
            let v = self.reads.get(self.read).or(self.reads.last()).cloned().flatten();
            self.read += 1;
            v
        }
        fn still_focused(&mut self) -> bool {
            true
        }
        fn prefer_hid(&self) -> bool {
            self.hid
        }
        fn slow(&self) -> bool {
            self.slow
        }
        fn window_title(&mut self) -> Option<String> {
            self.title.clone()
        }
        fn selected_text_settable(&mut self) -> bool {
            self.ax
        }
        fn set_selected_text(&mut self, text: &str) -> Result<()> {
            anyhow::ensure!(self.ax && !self.ax_fails, "refused");
            self.ax_set.push(text.into());
            Ok(())
        }
    }

    #[test]
    fn pastes_to_the_fields_process_checks_it_then_puts_his_clipboard_back_and_never_presses_return_unasked() {
        let mut r = Recorder { board: vec!["his link".into(), "his image".into()], ..Default::default() };
        let text = "Cześć, będę za 5 minut.";
        let line = write(&mut r, &mut Fake::takes(text), text, false).unwrap();
        assert_eq!(r.log, ["save", &format!("put {text}"), &format!("paste pid {text}"), "wait 50", "wait 550", "restore his link|his image"]);
        assert_eq!(r.board, ["his link", "his image"]);
        assert_eq!(line, "WRITTEN: 23 characters pasted at the caret (checked in Ego Lite)");
        assert_eq!(r.lines, ["write_at_caret front=test.egolite front_pid=4242 front_name=\"Ego Lite\" window=? owner=test.egolite:4242 role=AXTextField editable=true method=pid routes=pid:0>23 landed=pid result=verified chars=23"]);
        assert!(!r.lines[0].contains("Cześć"), "the log keeps the length, never the text");
    }

    /// 17 Nov 10:42: nothing had keyboard focus in a text field, and "WRITTEN" was said anyway.
    #[test]
    fn no_editable_focus_is_refused_with_no_keystroke_and_the_pasteboard_untouched() {
        for role in ["AXWebArea", "AXButton", "AXGroup"] {
            let mut r = Recorder { board: vec!["his".into()], ..Default::default() };
            let e = write(&mut r, &mut Fake::field("Ego Lite", role, None, &[]), "Coal Rush 1990", false).unwrap_err();
            assert_eq!(format!("{e:#}"), "NOT_WRITTEN: no text field has keyboard focus in Ego Lite, so nothing was pasted");
            assert!(r.log.is_empty(), "nothing saved, put or pressed: {:?}", r.log);
            assert_eq!(r.board, ["his"]);
            assert_eq!(r.lines, [format!("write_at_caret front=test.egolite front_pid=4242 front_name=\"Ego Lite\" window=? owner=test.egolite:4242 role={role} editable=false method=none routes=none landed=none result=refused_no_field chars=14")]);
        }
        // Accessibility names no focused element at all.
        let mut f = Fake::takes("x");
        f.focus.element = None;
        let mut r = Recorder::default();
        let e = write(&mut r, &mut f, "Coal Rush 1990", false).unwrap_err();
        assert_eq!(format!("{e:#}"), "NOT_WRITTEN: no text field has keyboard focus in Ego Lite, so nothing was pasted");
        assert!(r.keys().is_empty());
    }

    #[test]
    fn without_accessibility_nothing_is_pasted() {
        struct Denied(Fake);
        impl Field for Denied {
            fn focus(&mut self) -> Focus { self.0.focus() }
            fn value_now(&mut self) -> Option<String> { self.0.value_now() }
            fn still_focused(&mut self) -> bool { true }
            fn trusted(&self) -> bool { false }
        }
        let mut r = Recorder { board: vec!["his".into()], ..Default::default() };
        let e = write(&mut r, &mut Denied(Fake::takes("hi")), "hi", false).unwrap_err();
        assert!(format!("{e:#}").starts_with("AX_DENIED:"), "{e:#}");
        assert!(r.log.is_empty() && r.board == ["his"]);
    }

    #[test]
    fn a_heimdall_window_with_focus_is_refused() {
        for (name, id, pid) in [("Heimdall", "dev.heimdall.app", 1), ("Floating Islands", "dev.heimdall.floatingislands", 2), ("Anything", "x", std::process::id() as i32)] {
            let mut f = Fake::takes("hi");
            f.focus.element.as_mut().unwrap().owner = App { pid, name: name.into(), bundle_id: id.into() };
            let mut r = Recorder::default();
            let e = write(&mut r, &mut f, "hi", false).unwrap_err();
            assert_eq!(format!("{e:#}"), "NOT_WRITTEN: a Heimdall window has focus, so nothing was pasted", "{name}");
            assert!(r.log.is_empty(), "{:?}", r.log);
            assert!(r.lines[0].ends_with("method=none routes=none landed=none result=refused_heimdall chars=2"), "{:?}", r.lines);
        }
    }

    #[test]
    fn a_field_that_cannot_be_read_back_is_pasted_not_confirmed() {
        let mut r = Recorder::default();
        let line = write(&mut r, &mut Fake::field("Discord", "AXTextArea", None, &[None]), "hello", false).unwrap();
        assert_eq!(line, "PASTED, NOT CONFIRMED: Discord's field can't be read back; 5 characters were pasted at the caret");
        assert!(!line.starts_with("WRITTEN"));
        assert_eq!(r.keys(), ["paste pid hello"], "pasted once, no second try for a field that cannot be read");
        assert!(r.lines[0].ends_with("method=pid routes=pid:?>? landed=none result=unreadable chars=5"), "{:?}", r.lines);
        // A field that changed without the text.
        let line = write(&mut Recorder::default(), &mut Fake::field("Notes", "AXTextArea", Some("abc"), &[Some("abX")]), "hello", false).unwrap();
        assert!(line.starts_with("PASTED, NOT CONFIRMED: Notes's field changed but does not show the text"), "{line}");
    }

    #[test]
    fn a_readable_field_that_did_not_change_is_not_written_after_one_hid_try_and_never_gets_return() {
        let mut r = Recorder { board: vec!["his".into()], ..Default::default() };
        let e = write(&mut r, &mut Fake::field("Ego Lite", "AXTextField", Some("old"), &[Some("old")]), "Coal Rush 1990", true).unwrap_err();
        assert_eq!(format!("{e:#}"), "NOT_WRITTEN: the paste did not reach the field in Ego Lite");
        assert_eq!(r.keys(), ["paste pid Coal Rush 1990", "paste hid Coal Rush 1990"], "the HID tap once, never Return");
        assert_eq!(r.log.iter().filter(|l| *l == "wait 50").count(), 24, "800 ms before the HID tap, 400 after it");
        // Review 17 Nov: the clipboard is held at least 1.5 s after the last paste, so a late Command-V pastes ours.
        assert!(r.log.contains(&"wait 1100".to_string()), "{:?}", r.log);
        assert_eq!(r.board, ["his"], "his clipboard is back");
        assert!(r.lines[0].ends_with("method=pid+hid routes=pid:3>3,hid:3>3 landed=none result=unchanged chars=14"), "{:?}", r.lines);
    }

    #[test]
    fn the_hid_fallback_that_lands_says_written() {
        let mut r = Recorder::default();
        // 800 ms of read-backs and the one just before unchanged (the event to the process), then the text (the HID tap).
        let mut reads = vec![Some(""); 17];
        reads.push(Some("Coal Rush 1990"));
        let line = write(&mut r, &mut Fake::field("Ego Lite", "AXTextField", Some(""), &reads), "Coal Rush 1990", false).unwrap();
        assert_eq!(line, "WRITTEN: 14 characters pasted at the caret (checked in Ego Lite)");
        assert!(r.lines[0].contains("method=pid+hid routes=pid:0>0,hid:0>14 landed=hid result=verified"), "{:?}", r.lines);
        // Asked for the HID tap: it is the only method.
        let mut f = Fake::takes("hi");
        f.hid = true;
        let mut r = Recorder::default();
        write(&mut r, &mut f, "hi", false).unwrap();
        assert_eq!(r.keys(), ["paste hid hi"]);
    }

    /// Review 17 Nov: the HID tap never doubles a slow first paste.
    #[test]
    fn no_hid_retry_when_the_field_changed_at_the_last_look_or_the_app_is_slow() {
        // The last read just before the fallback shows a change: no second paste.
        let mut reads = vec![Some("old"); 16];
        reads.push(Some("oldCoal"));
        let mut r = Recorder::default();
        let line = write(&mut r, &mut Fake::field("Ego Lite", "AXTextField", Some("old"), &reads), "Coal Rush 1990", true).unwrap();
        assert_eq!(r.keys(), ["paste pid Coal Rush 1990"], "one paste, no Return on an unconfirmed field");
        assert!(line.starts_with("PASTED, NOT CONFIRMED: Ego Lite's field changed"), "{line}");
        // A slow app (read-backs near their timeout): no second paste, NOT_WRITTEN, the clipboard held 1.5 s.
        let mut f = Fake::field("Ego Lite", "AXTextField", Some("old"), &[Some("old")]);
        f.slow = true;
        let mut r = Recorder::default();
        let e = write(&mut r, &mut f, "Coal Rush 1990", false).unwrap_err();
        assert!(format!("{e:#}").starts_with("NOT_WRITTEN: the paste did not reach the field"));
        assert_eq!(r.keys(), ["paste pid Coal Rush 1990"]);
        assert!(r.log.contains(&"wait 700".to_string()), "1500 - 800: {:?}", r.log);
        assert!(r.lines[0].contains("method=pid routes=pid:3>3 landed=none result=unchanged"), "{:?}", r.lines);
    }

    /// Review 17 Nov: Return only after exactly one copy seen in the field.
    #[test]
    fn return_only_on_exactly_one_landed_copy() {
        for (before, reads, written) in [
            (Some(""), vec![Some("abab")], "more than once"),
            (Some("x"), vec![Some("y")], "PASTED, NOT CONFIRMED"),
            (None, vec![None], "PASTED, NOT CONFIRMED"),
            (None, vec![Some("ab")], "PASTED, NOT CONFIRMED"),
        ] {
            let mut r = Recorder::default();
            let line = write(&mut r, &mut Fake::field("Notes", "AXTextArea", before, &reads), "ab", true).unwrap();
            assert!(line.contains(written) && !line.contains("then Return"), "{line}");
            assert!(!r.log.iter().any(|l| l.starts_with("return")), "{:?}", r.log);
        }
    }

    /// Review 17 Nov: unreadable before and readable after counts nothing as new.
    #[test]
    fn no_baseline_is_not_confirmed() {
        let mut r = Recorder::default();
        let line = write(&mut r, &mut Fake::field("Slack", "AXTextArea", None, &[Some("hello there hello")]), "hello", false).unwrap();
        assert_eq!(line, "PASTED, NOT CONFIRMED: Slack's field could not be read before the paste, so its text can't be told from what was there; 5 characters were pasted at the caret");
        assert!(r.lines[0].ends_with("routes=pid:?>17 landed=none result=no_baseline chars=5"), "{:?}", r.lines);
    }

    /// Review 17 Nov: a hung app or an unknown owner refuses with nothing pasted.
    #[test]
    fn an_app_that_does_not_answer_or_an_unknown_owner_is_refused() {
        let mut f = Fake::takes("hi");
        f.focus.element = None;
        f.focus.unanswered = true;
        let mut r = Recorder { board: vec!["his".into()], ..Default::default() };
        let e = write(&mut r, &mut f, "hi", false).unwrap_err();
        assert_eq!(format!("{e:#}"), "NOT_WRITTEN: Ego Lite did not answer Accessibility in time, so nothing was pasted");
        assert!(r.log.is_empty() && r.board == ["his"]);
        let mut f = Fake::takes("hi");
        f.focus.element.as_mut().unwrap().owner.pid = 0;
        let mut r = Recorder::default();
        let e = write(&mut r, &mut f, "hi", false).unwrap_err();
        assert!(format!("{e:#}").starts_with("NOT_WRITTEN: the app that owns the focused field could not be identified"), "{e:#}");
        assert!(r.log.is_empty());
        assert!(r.lines[0].ends_with("routes=none landed=none result=refused_no_pid chars=2"), "{:?}", r.lines);
    }

    #[test]
    fn text_already_in_the_field_counts_only_when_a_new_copy_arrives() {
        let line = write(&mut Recorder::default(), &mut Fake::field("Mail", "AXTextArea", Some("hi there"), &[Some("hi there hi")]), "hi", false).unwrap();
        assert!(line.starts_with("WRITTEN"), "{line}");
        let e = write(&mut Recorder::default(), &mut Fake::field("Mail", "AXTextArea", Some("hi"), &[Some("hi")]), "hi", false).unwrap_err();
        assert!(format!("{e:#}").starts_with("NOT_WRITTEN: the paste did not reach"));
        // A one-line field turns a line break into a space.
        let line = write(&mut Recorder::default(), &mut Fake::field("Safari", "AXTextField", Some(""), &[Some("a b")]), "a\nb", false).unwrap();
        assert!(line.starts_with("WRITTEN"), "{line}");
        // Twice: said.
        let line = write(&mut Recorder::default(), &mut Fake::field("Safari", "AXTextField", Some(""), &[Some("abab")]), "ab", false).unwrap();
        assert!(line.contains("more than once"), "{line}");
    }

    /// Night 19-20 Nov (Ego Lite, `method=pid+hid result=unchanged`): the AX route, with no keystroke and no clipboard,
    /// comes after the keystroke to the process and before the HID tap.
    #[test]
    fn the_ax_route_after_an_unchanged_paste_lands_with_no_hid_tap() {
        // 800 ms of read-backs and the one just before unchanged, then the text (the AX set).
        let mut reads = vec![Some("old"); 17];
        reads.push(Some("oldCoal Rush 1990"));
        let mut f = Fake::field("Ego Lite", "AXTextArea", Some("old"), &reads);
        f.ax = true;
        let mut r = Recorder { board: vec!["his".into()], ..Default::default() };
        let line = write(&mut r, &mut f, "Coal Rush 1990", false).unwrap();
        assert_eq!(line, "WRITTEN: 14 characters pasted at the caret (checked in Ego Lite)");
        assert_eq!(f.ax_set, ["Coal Rush 1990"], "set once on the checked element");
        assert_eq!(r.keys(), ["paste pid Coal Rush 1990"], "no HID tap after the AX route landed");
        assert!(r.lines[0].contains(" method=pid+ax routes=pid:3>3,ax:3>17 landed=ax result=verified chars=14"), "{:?}", r.lines);
        assert_eq!(r.board, ["his"], "his clipboard is back");
        // Tried two ways: the clipboard is held 1.5 s from the first paste (850 ms waited).
        assert!(r.log.contains(&"wait 650".to_string()), "{:?}", r.log);
    }

    #[test]
    fn an_ax_route_that_does_not_show_or_is_refused_falls_to_the_hid_tap_and_the_log_tells_them_apart() {
        // Settable, set, and the value never moves: the HID tap is the third route.
        let mut f = Fake::field("Ego Lite", "AXTextArea", Some("abc"), &[Some("abc")]);
        f.ax = true;
        let mut r = Recorder::default();
        let e = write(&mut r, &mut f, "x".repeat(500).as_str(), true).unwrap_err();
        assert!(format!("{e:#}").starts_with("NOT_WRITTEN: the paste did not reach the field in Ego Lite"), "{e:#}");
        assert_eq!(f.ax_set.len(), 1);
        assert_eq!(r.keys().len(), 2, "pid then hid, never Return: {:?}", r.keys());
        assert!(r.keys()[1].starts_with("paste hid"));
        assert!(r.lines[0].ends_with("method=pid+ax+hid routes=pid:3>3,ax:3>3,hid:3>3 landed=none result=unchanged chars=500"), "{:?}", r.lines);
        // The set refused: logged as failed, then the HID tap, which lands.
        let mut reads = vec![Some("abc"); 17];
        reads.push(Some("abcxyz"));
        let mut f = Fake::field("Ego Lite", "AXTextArea", Some("abc"), &reads);
        f.ax = true;
        f.ax_fails = true;
        let mut r = Recorder::default();
        write(&mut r, &mut f, "xyz", false).unwrap();
        assert!(f.ax_set.is_empty());
        assert!(r.lines[0].contains(" method=pid+ax+hid routes=pid:3>3,ax:3>failed,hid:3>6 landed=hid result=verified"), "{:?}", r.lines);
    }

    #[test]
    fn the_ax_route_is_skipped_when_not_settable_unreadable_changed_slow_or_already_landed() {
        // Not settable: the existing order, pid then hid.
        let mut f = Fake::field("Ego Lite", "AXTextField", Some("old"), &[Some("old")]);
        let mut r = Recorder::default();
        let _ = write(&mut r, &mut f, "hi", false);
        assert!(f.ax_set.is_empty() && r.lines[0].contains("method=pid+hid "), "{:?}", r.lines);
        let cases: [(Option<&str>, Vec<Option<&str>>, bool); 4] = [
            (None, vec![None], false),           // unreadable
            (Some("abc"), vec![Some("abX")], false), // changed
            (Some("old"), vec![Some("old")], true),  // slow app
            (Some(""), vec![Some("hi")], false),     // landed by the first paste
        ];
        for (before, reads, slow) in cases {
            let mut f = Fake::field("Notes", "AXTextArea", before, &reads);
            f.ax = true;
            f.slow = slow;
            let mut r = Recorder::default();
            let _ = write(&mut r, &mut f, "hi", false);
            assert!(f.ax_set.is_empty(), "{before:?} {reads:?} slow={slow}");
            assert!(!r.lines[0].contains("ax"), "{:?}", r.lines);
        }
        // Text a C string can't carry never goes through the AX route.
        let mut f = Fake::field("Notes", "AXTextArea", Some("old"), &[Some("old")]);
        f.ax = true;
        let _ = write(&mut Recorder::default(), &mut f, "a\0b", false);
        assert!(f.ax_set.is_empty());
    }

    /// After the AX route no Return is pressed (review 20 Nov): the answer says written, not sent.
    #[test]
    fn send_after_the_ax_route_presses_return_the_first_way() {
        let mut reads = vec![Some(""); 17];
        reads.push(Some("on my way"));
        let mut f = Fake::field("Messages", "AXTextArea", Some(""), &reads);
        f.ax = true;
        let mut r = Recorder::default();
        let line = write(&mut r, &mut f, "on my way", true).unwrap();
        assert!(line.contains("not sent: it went in through Accessibility"), "review 20 Nov: no Return after the AX route: {line}");
        assert_eq!(r.keys(), ["paste pid on my way"]);
        // Asked for the HID tap first: the AX route still follows an unchanged field, and there is no second HID tap.
        let mut f = Fake::field("Messages", "AXTextArea", Some("a"), &[Some("a")]);
        f.ax = true;
        f.hid = true;
        let mut r = Recorder::default();
        let _ = write(&mut r, &mut f, "b", false);
        assert_eq!(r.keys(), ["paste hid b"]);
        assert!(r.lines[0].contains("method=hid+ax routes=hid:1>1,ax:1>1 landed=none"), "{:?}", r.lines);
    }

    /// The log line says where the keyboard focus is: a panel's owner other than the frontmost app, and the window title
    /// cut to 80 characters, on one line, with no quote marks inside.
    #[test]
    fn the_log_line_names_the_front_app_its_window_and_the_fields_owner() {
        let mut f = Fake::takes("hi");
        f.focus.front = App { pid: 77, name: "Ego \"Lite\"".into(), bundle_id: "com.citrolabs.ego.lite".into() };
        f.title = Some(format!("YouTube \"search\"\n{}", "x".repeat(100)));
        let mut r = Recorder::default();
        write(&mut r, &mut f, "hi", false).unwrap();
        let title: String = format!("YouTube 'search' {}", "x".repeat(100)).chars().take(TITLE_CHARS).collect();
        assert_eq!(
            r.lines[0],
            format!("write_at_caret front=com.citrolabs.ego.lite front_pid=77 front_name=\"Ego 'Lite'\" window=\"{title}\" owner=test.egolite:4242 role=AXTextField editable=true method=pid routes=pid:0>2 landed=pid result=verified chars=2")
        );
        // No bundle id: the name stands in; no focused element: owner=none.
        let mut f = Fake::takes("hi");
        f.focus.front = App { pid: 5, name: "Some App".into(), bundle_id: String::new() };
        f.focus.element = None;
        let mut r = Recorder::default();
        let _ = write(&mut r, &mut f, "hi", false);
        assert!(r.lines[0].starts_with("write_at_caret front=Some_App front_pid=5 front_name=\"Some App\" window=? owner=none role=none"), "{:?}", r.lines);
        // An app that did not answer is not asked for its window.
        let mut f = Fake::takes("hi");
        f.focus.unanswered = true;
        f.title = Some("asked".into());
        let mut r = Recorder::default();
        let _ = write(&mut r, &mut f, "hi", false);
        assert!(r.lines[0].contains("window=? "), "{:?}", r.lines);
    }

    #[test]
    fn editable_roles() {
        for (role, subrole, settable, ancestor, ok) in [
            ("AXTextField", "", false, false, true),
            ("AXTextField", "AXSecureTextField", false, false, true),
            ("AXTextArea", "", false, false, true),
            ("AXComboBox", "", false, false, true),
            ("AXSearchField", "", false, false, true),
            ("AXGroup", "", false, true, true),
            ("AXGroup", "", true, false, true),
            ("AXWebArea", "", false, false, false),
            ("AXSlider", "", true, false, false),
            ("AXButton", "", false, false, false),
        ] {
            assert_eq!(editable(role, subrole, settable, ancestor), ok, "{role}/{subrole}");
        }
    }

    #[test]
    fn send_presses_return_after_the_checked_paste() {
        let mut r = Recorder::default();
        let line = write(&mut r, &mut Fake::takes("on my way"), "on my way", true).unwrap();
        assert_eq!(r.log, ["save", "put on my way", "paste pid on my way", "wait 50", "wait 100", "return pid", "wait 450", "restore "]);
        assert!(line.ends_with("(checked in Ego Lite), then Return"), "{line}");
    }

    #[test]
    fn something_copied_meanwhile_stays() {
        let mut r = Recorder { board: vec!["old".into()], copied_meanwhile: Some("new copy".into()), ..Default::default() };
        let line = write(&mut r, &mut Fake::takes("hi"), "hi", false).unwrap();
        assert_eq!(r.board, ["new copy"]);
        assert!(!r.log.iter().any(|l| l.starts_with("restore")));
        assert!(line.ends_with("the clipboard was not put back"), "{line}");
    }

    #[test]
    fn a_failed_paste_puts_the_clipboard_back_and_says_why() {
        let mut r = Recorder { board: vec!["old".into()], fail_paste: true, ..Default::default() };
        let e = write(&mut r, &mut Fake::takes("hi"), "hi", false).unwrap_err();
        assert!(format!("{e:#}").starts_with("AX_DENIED"));
        assert_eq!(r.board, ["old"]);
        assert!(write(&mut Recorder::default(), &mut Fake::takes(""), "", false).is_err());
        assert!(write(&mut Recorder::default(), &mut Fake::takes("x"), &"x".repeat(MAX_CHARS + 1), false).is_err());
    }

    #[test]
    fn a_concealed_clipboard_comes_back_after_a_longer_wait() {
        let mut r = Recorder { board: vec!["concealed:secret".into()], ..Default::default() };
        write(&mut r, &mut Fake::takes("hi"), "hi", false).unwrap();
        assert_eq!(r.log, ["save", "put hi", "paste pid hi", "wait 50", "wait 1450", "restore concealed:secret"]);
        let mut r = Recorder { board: vec!["concealed:secret".into()], ..Default::default() };
        write(&mut r, &mut Fake::takes("hi"), "hi", true).unwrap();
        assert!(r.log.contains(&"wait 1350".to_string()), "{:?}", r.log);
    }

    /// Review, night 16-17 Nov: two writes at once never interleave, so the second never saves the first's text as his.
    #[test]
    fn writes_at_once_take_turns() {
        let shared = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let threads: Vec<_> = ["a", "b", "c"]
            .into_iter()
            .map(|name| {
                let shared = shared.clone();
                std::thread::spawn(move || {
                    let mut r = Recorder { shared: Some(shared), name, ..Default::default() };
                    write(&mut r, &mut Fake::takes(name), name, name == "b").unwrap();
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let log = shared.lock().unwrap().clone();
        // Each write's steps are contiguous: from its save to its restore, no other write's step.
        let mut i = 0;
        while i < log.len() {
            let who = log[i].split(' ').next().unwrap().to_owned();
            assert!(log[i].ends_with("save"), "{log:?}");
            let end = i + if who == "b" { 8 } else { 6 };
            assert!(log[i..end].iter().all(|l| l.starts_with(&format!("{who} "))), "{log:?}");
            assert!(log[end - 1].starts_with(&format!("{who} restore")), "{log:?}");
            i = end;
        }
        assert_eq!(log.len(), 20);
    }
}
