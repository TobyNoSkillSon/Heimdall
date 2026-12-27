//! The agent's `computer` tool (bug note 2026-10-22T19-16-01): act on another app the way Toby would, through the
//! Accessibility API. Toby, 22 Oct, after Heimdall could not mute a Discord user for him: "Doesn't have computer
//! control." Built so it cannot surprise him:
//!
//! - Presses, menus, picks and clicks wait for Control Apps (`gate::set_enabled`, the menu's row; settings key
//!   `computer_control`, which the agent may turn on when his request needs it). Typing and `find` never wait for it
//!   (bug note 2026-11-12T14-04-13, [`works_while_off`]).
//! - Accessibility first: elements are found by role and title in one named app and pressed, opened (the context menu
//!   a right-click shows), picked, set or typed into through AXUIElement. Nothing moves the pointer or sends keys.
//! - A pointer click (CGEvent, posted to the app's process so the pointer stays where it is) is the fallback
//!   (`gate::set_clicks`, the app's `computer_clicks`, on by default since the 19 Nov permission-gates audit), never
//!   while Toby has touched the mouse or keyboard within [`POINTER_IDLE_S`].
//! - Refused: Heimdall itself and its islands (the deny list refuses presses on Heimdall), system settings, password
//!   managers and the Keychain, terminals and script runners (typing there would run commands the deny list judges),
//!   any window with a password field, a payment form, or a title about passwords or payment, and buttons that buy or
//!   pay.
//! - Every answer is read back from the tree after the action (a menu item's tick, a checkbox, a field's text), and a
//!   miss names the closest matches.
//!
//! The logic here runs over [`Backend`]; `mac::Mac` is the real one, `fake::Fake` the tests' tree.
use anyhow::{bail, Result};
use serde_json::Value;
use std::fmt::Write as _;

pub mod asks;
pub mod caret;
pub mod electron;
pub mod fake;
/// Ego Lite's open tabs (titles and URLs) and switching between them, for the decider (bug note 2026-11-07T04-49-37).
pub mod tabs;
pub mod workscreen;
#[cfg(target_os = "macos")]
pub mod mac;
// ---- hands (g1122/hand-motions) ----
// The pure parts are tested in every build's suite; what touches the Mac needs the feature.
#[cfg(any(test, feature = "hand-bar"))]
pub mod controls;
// ---- end hands ----

/// A pointer click waits until Toby has not touched the mouse or keyboard for this long.
pub const POINTER_IDLE_S: f64 = 2.0;
/// At most this many lines in a `find` answer.
pub const FIND_LINES: usize = 40;
/// At most this many candidates listed when a title is ambiguous or missing.
pub const LIST_MAX: usize = 8;
/// `find` while Seeing is off (review C4, night 10-11 Nov).
pub const SEEING_OFF: &str = "SEEING_OFF: Seeing is off ({user}'s privacy switch), so no app's window text is read: find is refused, and an action reads back only the element it acted on. Act by the name {user} gave (press, menu, pick), or tell them Seeing is off; turn it on with settings only if they ask.";

/// The switches, read on every call. Both off by default.
pub mod gate {
    use std::sync::atomic::{AtomicBool, Ordering};
    static ENABLED: AtomicBool = AtomicBool::new(false);
    static CLICKS: AtomicBool = AtomicBool::new(false);
    /// Control Apps (menu) / `computer_control` (settings tool).
    pub fn set_enabled(on: bool) {
        ENABLED.store(on, Ordering::Release)
    }
    pub fn enabled() -> bool {
        ENABLED.load(Ordering::Acquire)
    }
    /// Pointer clicks as the fallback (`settings.json` `computer_clicks`, on by default in the app; this process-wide
    /// switch starts off until the app sets it).
    pub fn set_clicks(on: bool) {
        CLICKS.store(on, Ordering::Release)
    }
    pub fn clicks() -> bool {
        CLICKS.load(Ordering::Acquire)
    }
    #[derive(Clone, Copy, Debug)]
    pub struct Gate {
        pub enabled: bool,
        pub clicks: bool,
        /// Seeing (Toby's privacy switch, the app's `screen_off`) is on. Off, no window's text is read to the agent:
        /// `find` is refused and an answer reads back only the element acted on (review C4, night 10-11 Nov).
        pub seeing: bool,
    }
    /// The switches now, with Seeing as the app holds it.
    pub fn now(seeing: bool) -> Gate {
        Gate { enabled: enabled(), clicks: clicks(), seeing }
    }
}
pub use gate::Gate;

// ---- Permission gates (bug note 2026-11-12T14-04-13; audit Assistant/Research/permission-gates-audit-2026-11-19.md) ----
// Toby, 18 Nov 17:44: "when I say you write it, just write it. Why do you have those arbitrary permissions where I never
// asked for them?" Typing needs no switch, phrase or allow step. What stays gated whatever the switch says: a press that
// sends, posts, deletes, approves or installs (`check_outward`, his own words naming the label), a buy or pay
// (`spends`, refused), a line break in typed text (a Return that would send), password and payment windows.
/// The answer while Control Apps is off, for an action that needs it.
pub const COMPUTER_OFF: &str = "COMPUTER_OFF: Control Apps is off, so presses, menus, picks and clicks wait for it; typing into a field works without it. When {user}'s request needs a press, set settings key computer_control to true and carry on; no words of theirs are needed, unless they switched it off themself (the settings tool then says what it needs).";
/// Actions that work while Control Apps is off: typing (`type`, and `set` on a text field, checked once the field is
/// known) and `find`, which only reads (Seeing still decides whether window text is read).
pub fn works_while_off(action: Action) -> bool {
    matches!(action, Action::Type | Action::Set | Action::Find)
}
// ---- end permission gates ----

/// One element as read from the tree. `handle` names it to the backend for actions and re-reads.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Node {
    pub handle: usize,
    pub role: String,
    pub subrole: String,
    pub title: String,
    pub description: String,
    pub value: String,
    pub help: String,
    pub identifier: String,
    pub placeholder: String,
    pub enabled: bool,
    pub focused: bool,
    /// `AXMenuItemMarkChar`: a menu item's tick ("✓") when set.
    pub mark: String,
    /// Screen points from the top-left of the main display: x, y, width, height.
    pub frame: Option<(f64, f64, f64, f64)>,
    pub children: Vec<Node>,
}

#[derive(Clone, Debug)]
pub struct AppInfo {
    pub name: String,
    pub bundle_id: String,
    pub pid: i32,
    pub active: bool,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub root: Node,
    /// The walk stopped at its node, depth or time budget.
    pub truncated: bool,
}

/// The Accessibility API as the tool uses it.
pub trait Backend {
    /// Heimdall holds the Accessibility permission. Never prompts.
    fn trusted(&self) -> bool;
    /// The running apps with a Dock presence (and accessory apps), with their process ids.
    fn apps(&self) -> Vec<AppInfo>;
    /// The app's tree (windows, open menus), without the menu bar.
    fn snapshot(&self, pid: i32) -> Result<Snapshot>;
    /// The element's action names (`AXPress`, `AXShowMenu`, `AXPick`, `AXConfirm`, ...).
    fn actions(&self, handle: usize) -> Vec<String>;
    fn perform(&self, handle: usize, action: &str) -> Result<()>;
    /// Sets a string attribute (`AXValue`, `AXSelectedText`).
    fn set_text(&self, handle: usize, attribute: &str, text: &str) -> Result<()>;
    fn focus(&self, handle: usize) -> Result<()>;
    /// The element's attributes now (children left empty); None when it is gone.
    fn reread(&self, handle: usize) -> Option<Node>;
    /// The app's focused element.
    fn focused(&self, pid: i32) -> Option<Node>;
    /// Seconds since Toby last touched the mouse, trackpad or keyboard.
    fn idle_seconds(&self) -> f64;
    /// A click at a screen point posted to `pid` only: the pointer does not move.
    fn click(&self, pid: i32, x: f64, y: f64, right: bool) -> Result<()>;
    /// Lets the app redraw after an action before it is read back.
    fn settle(&self, millis: u64);
    /// Return posted to `pid` only (its focused field), after `type` with `send` on the owner's request to send.
    fn press_return(&self, pid: i32) -> Result<()>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Find,
    Press,
    Menu,
    Pick,
    Set,
    Type,
    Click,
    // The work screen (workscreen.rs): the app's window on a private virtual display, seen as a picture.
    Open,
    See,
    Key,
    Scroll,
    Done,
}
impl Action {
    pub const NAMES: [&'static str; 12] = ["find", "press", "menu", "pick", "set", "type", "click", "open", "see", "key", "scroll", "done"];
    /// Acts only on the work screen.
    pub fn workscreen_only(self) -> bool {
        matches!(self, Self::Open | Self::See | Self::Key | Self::Scroll | Self::Done)
    }
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "find" => Self::Find,
            "press" => Self::Press,
            "menu" => Self::Menu,
            "pick" => Self::Pick,
            "set" => Self::Set,
            "type" => Self::Type,
            "click" => Self::Click,
            "open" => Self::Open,
            "see" => Self::See,
            "key" => Self::Key,
            "scroll" => Self::Scroll,
            "done" => Self::Done,
            _ => return None,
        })
    }
}

/// One call, as the MCP schema delivers it (validated there; checked again here for the rules it cannot say).
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub action: Action,
    pub app: String,
    pub role: Option<String>,
    pub title: Option<String>,
    /// 1-based, among equally good matches.
    pub index: Option<usize>,
    /// `set`'s value, `type`'s text.
    pub text: Option<String>,
    pub point: Option<(f64, f64)>,
    pub right: bool,
    /// Toby's own recent words naming an outward button or item (Send, Delete, Allow), quoted (review C3).
    pub owner_asked: Option<String>,
    /// `type` only: Return after the text, when `owner_asked` is his words asking to send (Toby, 19 Nov 13:13).
    pub send: bool,
    /// Work screen: a target number from `see`.
    pub target: Option<u64>,
    /// Work screen: `key`'s combination ("return", "cmd+k").
    pub key: Option<String>,
    /// Work screen: `scroll`'s direction.
    pub direction: Option<String>,
}

impl Request {
    pub fn from_args(args: &Value) -> Result<Self> {
        let s = |k: &str| args.get(k).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned);
        let Some(action) = args.get("action").and_then(Value::as_str).and_then(Action::parse) else {
            bail!("INVALID_ARGUMENT: action: one of {}", Action::NAMES.join(", "))
        };
        let Some(app) = s("app") else { bail!("INVALID_ARGUMENT: app: the app's name as the Dock shows it (\"Discord\")") };
        let text = args.get("text").and_then(Value::as_str).map(str::to_owned);
        let point = match (args.get("x").and_then(Value::as_f64), args.get("y").and_then(Value::as_f64)) {
            (Some(x), Some(y)) => Some((x, y)),
            (None, None) => None,
            _ => bail!("INVALID_ARGUMENT: x and y go together"),
        };
        let r = Request {
            action,
            app,
            role: s("role"),
            title: s("title"),
            index: args.get("index").and_then(Value::as_u64).map(|i| i as usize),
            text,
            point,
            right: args.get("button").and_then(Value::as_str) == Some("right"),
            owner_asked: s("owner_asked"),
            send: args.get("send").and_then(Value::as_bool).unwrap_or(false),
            target: args.get("target").and_then(Value::as_u64),
            key: s("key"),
            direction: s("direction"),
        };
        if r.send && r.action != Action::Type {
            bail!("INVALID_ARGUMENT: send is for type only; to send with a button, press it by title");
        }
        match r.action {
            Action::Press | Action::Menu | Action::Pick if r.title.is_none() && r.role.is_none() => {
                bail!("INVALID_ARGUMENT: title: name the element (its title or label); find lists them")
            }
            Action::Set if r.text.is_none() => bail!("INVALID_ARGUMENT: text: set needs the value to write"),
            Action::Set if r.title.is_none() && r.role.is_none() => bail!("INVALID_ARGUMENT: title: name the field to set"),
            Action::Type if r.text.as_deref().is_none_or(str::is_empty) => bail!("INVALID_ARGUMENT: text: type needs the text"),
            Action::Click if r.point.is_none() && r.title.is_none() && r.target.is_none() => {
                bail!("INVALID_ARGUMENT: click needs a target (the work screen's number), x and y, or a title")
            }
            Action::Key if r.key.is_none() => bail!("INVALID_ARGUMENT: key: the key to press (return, esc, tab, up, cmd+k)"),
            Action::Key if !key_ok(r.key.as_deref().unwrap_or("")) => {
                bail!("INVALID_ARGUMENT: key: “{}” is not a key; use return, enter, esc, tab, space, delete, up, down, left, right, home, end, pageup, pagedown, f1–f8 or a letter, digit or punctuation, with cmd+, shift+, alt+ or ctrl+", r.key.as_deref().unwrap_or(""))
            }
            Action::Scroll if r.direction.as_deref().is_some_and(|d| d != "up" && d != "down") => bail!("INVALID_ARGUMENT: direction: up or down"),
            _ => {}
        }
        if r.point.is_some() && !matches!(r.action, Action::Click | Action::Scroll) {
            bail!("INVALID_ARGUMENT: x and y are for click and scroll only");
        }
        if r.text.as_deref().is_some_and(|t| t.contains('\0')) {
            bail!("INVALID_ARGUMENT: text: no NUL characters");
        }
        // Review 14 Nov: control characters act as keys (U+0003 is Enter to AppKit and would send; a tab moves focus).
        if r.text.as_deref().is_some_and(|t| t.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r'))) {
            bail!("INVALID_ARGUMENT: text: no control characters (tab, escape and the like); use key for keys");
        }
        // A line break can submit a form or run a command; Return is Toby's (review 10 Nov).
        if r.text.as_deref().is_some_and(|t| t.contains(['\n', '\r', '\u{2028}', '\u{2029}'])) {
            bail!("INVALID_ARGUMENT: text: one line only; a line break would send or run it, which stays {{user}}'s");
        }
        Ok(r)
    }
}

/// A key combination the work screen knows (the helper's `Keys.parse`).
fn key_ok(combo: &str) -> bool {
    const NAMED: &[&str] = &["return", "enter", "tab", "space", "delete", "backspace", "escape", "esc", "forwarddelete", "home", "end",
        "pageup", "pagedown", "left", "right", "down", "up", "f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8"];
    let parts: Vec<String> = combo.to_lowercase().split('+').map(|p| p.trim().to_owned()).collect();
    let Some((last, mods)) = parts.split_last() else { return false };
    mods.iter().all(|m| matches!(m.as_str(), "cmd" | "command" | "shift" | "alt" | "opt" | "option" | "ctrl" | "control"))
        && (NAMED.contains(&last.as_str()) || (last.chars().count() == 1 && last.chars().all(|c| c.is_ascii_alphanumeric() || "=-][';\\,./`".contains(c))))
}

// ---- refusals ----

/// Apps the tool never acts on, by bundle id prefix: Heimdall and its helpers, the system's settings and security
/// surfaces, password managers, and apps that run typed commands (their commands would skip the deny list).
const REFUSED_BUNDLES: &[(&str, &str)] = &[
    ("dev.heimdall", "Heimdall itself"),
    ("com.tobynoskillson.heimdall", "Heimdall itself"),
    ("com.apple.systempreferences", "system settings"),
    ("com.apple.SystemSettings", "system settings"),
    ("com.apple.Settings", "system settings"),
    ("com.apple.preference.", "system settings"),
    ("com.apple.SecurityAgent", "a password prompt"),
    ("com.apple.LocalAuthentication", "a password prompt"),
    ("com.apple.coreautha", "a password prompt"),
    ("com.apple.loginwindow", "the login window"),
    ("com.apple.keychainaccess", "the Keychain"),
    ("com.apple.Passwords", "passwords"),
    ("com.apple.PassKit", "payment"),
    ("com.apple.Wallet", "payment"),
    ("com.agilebits.", "passwords"),
    ("com.1password.", "passwords"),
    ("com.bitwarden.", "passwords"),
    ("com.lastpass.", "passwords"),
    ("com.dashlane.", "passwords"),
    ("com.apple.Terminal", "a terminal (typed commands skip the deny list)"),
    ("com.googlecode.iterm2", "a terminal (typed commands skip the deny list)"),
    ("com.mitchellh.ghostty", "a terminal (typed commands skip the deny list)"),
    ("dev.warp.", "a terminal (typed commands skip the deny list)"),
    ("net.kovidgoyal.kitty", "a terminal (typed commands skip the deny list)"),
    ("org.alacritty", "a terminal (typed commands skip the deny list)"),
    ("io.alacritty", "a terminal (typed commands skip the deny list)"),
    ("com.github.wez.wezterm", "a terminal (typed commands skip the deny list)"),
    ("com.apple.ScriptEditor", "a script editor (scripts skip the deny list)"),
    ("com.apple.Automator", "a script editor (scripts skip the deny list)"),
    ("com.apple.shortcuts", "a script editor (scripts skip the deny list)"),
    // Review 10 Nov: editors with a built-in terminal, more terminals, agent apps (a prompt sent there runs an agent),
    // Activity Monitor (it can quit Heimdall) and Finder (it can delete past the deny list).
    ("com.microsoft.VSCode", "an editor with a terminal (typed commands skip the deny list)"),
    ("com.todesktop.", "an editor with a terminal (typed commands skip the deny list)"),
    ("dev.zed.", "an editor with a terminal (typed commands skip the deny list)"),
    ("com.jetbrains.", "an editor with a terminal (typed commands skip the deny list)"),
    ("com.apple.dt.Xcode", "an editor that runs code (it skips the deny list)"),
    ("co.zeit.hyper", "a terminal (typed commands skip the deny list)"),
    ("org.tabby", "a terminal (typed commands skip the deny list)"),
    ("com.termius", "a terminal (typed commands skip the deny list)"),
    ("com.raphaelamorim.rio", "a terminal (typed commands skip the deny list)"),
    ("com.t3tools.", "an agent app (a prompt sent there runs an agent)"),
    ("com.anthropic.", "an agent app (a prompt sent there runs an agent)"),
    ("com.openai.", "an agent app (a prompt sent there runs an agent)"),
    ("com.apple.ActivityMonitor", "Activity Monitor (it can quit Heimdall)"),
    ("com.apple.finder", "Finder (it deletes past the deny list)"),
    // Apps whose ordinary buttons erase, install, run scripts or approve, Toby's X browser, and Arsenal (its approval
    // window takes his yes only).
    ("com.apple.DiskUtility", "Disk Utility (it erases disks)"),
    ("com.apple.installer", "the installer (installing is {user}'s)"),
    ("com.apple.AppStore", "the App Store (installing and buying are {user}'s)"),
    ("com.raycast.", "a launcher that runs commands (they skip the deny list)"),
    ("com.runningwithcrayons.Alfred", "a launcher that runs commands (they skip the deny list)"),
    ("com.stairways.keyboardmaestro", "an automation app (its macros skip the deny list)"),
    ("org.hammerspoon.", "an automation app (its scripts skip the deny list)"),
    ("com.exafunction.windsurf", "an editor with a terminal (typed commands skip the deny list)"),
    ("dev.arsenal.", "Arsenal (its approvals are {user}'s own yes)"),
    ("com.citrolabs.ego", "Ego, an agent browser (drive it with its own tools, never through Accessibility)"),
    ("me.proton.pass", "passwords"),
];
/// The same by name, for apps whose bundle id is unknown or a lab build (the islands helper is `FloatingIslands`).
const REFUSED_NAMES: &[(&str, &str)] = &[
    ("heimdall", "Heimdall itself"),
    ("heimdall alpha", "Heimdall itself"),
    ("floatingislands", "Heimdall itself"),
    ("system settings", "system settings"),
    ("system preferences", "system settings"),
    ("keychain access", "the Keychain"),
    ("passwords", "passwords"),
    ("terminal", "a terminal (typed commands skip the deny list)"),
    ("t3 code", "an agent app (a prompt sent there runs an agent)"),
    ("claude", "an agent app (a prompt sent there runs an agent)"),
    ("codex", "an agent app (a prompt sent there runs an agent)"),
    ("chatgpt", "an agent app (a prompt sent there runs an agent)"),
    ("cursor", "an editor with a terminal (typed commands skip the deny list)"),
    ("code", "an editor with a terminal (typed commands skip the deny list)"),
    ("visual studio code", "an editor with a terminal (typed commands skip the deny list)"),
    ("zed", "an editor with a terminal (typed commands skip the deny list)"),
    ("activity monitor", "Activity Monitor (it can quit Heimdall)"),
    ("finder", "Finder (it deletes past the deny list)"),
    ("disk utility", "Disk Utility (it erases disks)"),
    ("installer", "the installer (installing is {user}'s)"),
    ("app store", "the App Store (installing and buying are {user}'s)"),
    ("raycast", "a launcher that runs commands (they skip the deny list)"),
    ("alfred", "a launcher that runs commands (they skip the deny list)"),
    ("keyboard maestro", "an automation app (its macros skip the deny list)"),
    ("hammerspoon", "an automation app (its scripts skip the deny list)"),
    ("windsurf", "an editor with a terminal (typed commands skip the deny list)"),
    ("arsenal", "Arsenal (its approvals are {user}'s own yes)"),
    ("ego lite", "Ego, an agent browser (drive it with its own tools, never through Accessibility)"),
    ("ego", "Ego, an agent browser (drive it with its own tools, never through Accessibility)"),
    ("proton pass", "passwords"),
];

pub fn refused_app(app: &AppInfo) -> Option<&'static str> {
    let id = app.bundle_id.to_lowercase();
    let name = app.name.trim().to_lowercase();
    REFUSED_BUNDLES
        .iter()
        .find(|(prefix, _)| id.starts_with(&prefix.to_lowercase()))
        .or_else(|| REFUSED_NAMES.iter().find(|(n, _)| name == *n || name.starts_with(&format!("{n} "))))
        .map(|(_, why)| *why)
        .or_else(|| (app.pid as u32 == std::process::id()).then_some("Heimdall itself"))
}

fn words(text: &str) -> Vec<String> {
    text.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_owned).collect()
}
fn has_phrase(text: &str, phrase: &[&str]) -> bool {
    let w = words(text);
    w.windows(phrase.len()).any(|win| win.iter().zip(phrase).all(|(a, b)| a == b))
}
/// A window title about passwords, payment or sign-in secrets.
fn sensitive_title(title: &str) -> bool {
    const PHRASES: &[&[&str]] = &[
        &["password"], &["passwords"], &["passcode"], &["passkey"], &["passkeys"], &["keychain"], &["payment"],
        &["payments"], &["checkout"], &["check", "out"], &["billing"], &["purchase"], &["credit", "card"],
        &["apple", "pay"], &["pay", "with"], &["two", "factor"], &["verification", "code"], &["recovery", "key"],
        &["place", "your", "order"], &["your", "order"], &["order", "summary"], &["review", "order"], &["cart"],
        &["basket"],
    ];
    PHRASES.iter().any(|p| has_phrase(title, p))
}
/// A label that buys, pays or subscribes: pressing it spends Toby's money.
fn spends(label: &str) -> bool {
    const PHRASES: &[&[&str]] = &[
        &["buy"], &["purchase"], &["pay"], &["payment"], &["checkout"], &["check", "out"], &["place", "order"],
        &["order", "now"], &["subscribe"], &["donate"], &["send", "money"], &["upgrade", "now"], &["confirm", "and", "pay"],
        // Review 10 Nov: Amazon's and stores' wordings, rentals and price buttons.
        &["place", "your", "order"], &["complete", "order"], &["confirm", "order"], &["submit", "order"],
        &["complete", "purchase"], &["rent"], &["tip"], &["transfer"],
    ];
    PHRASES.iter().any(|p| has_phrase(label, p)) || price(label)
}
/// A label that sends or posts, deletes, approves or installs: what it does leaves the window or cannot be undone. The
/// agent may press it only when Toby's own recent words name that label (`owner_asked`, checked by
/// [`asks::names_label`]); a message read out of the app (`find`) can never ask for it.
fn outward(label: &str) -> Option<&'static str> {
    const PHRASES: &[(&[&str], &str)] = &[
        (&["send"], "send"), (&["resend"], "send"), (&["forward"], "send"), (&["reply"], "send"), (&["submit"], "send"),
        (&["upload"], "send"), (&["invite"], "send"), (&["email"], "send"), (&["report"], "send"),
        (&["post"], "post"), (&["repost"], "post"), (&["tweet"], "post"), (&["retweet"], "post"), (&["share"], "post"),
        (&["publish"], "post"),
        (&["delete"], "delete"), (&["remove"], "delete"), (&["erase"], "delete"), (&["trash"], "delete"),
        (&["discard"], "delete"), (&["uninstall"], "delete"), (&["wipe"], "delete"), (&["kick"], "delete"),
        (&["ban"], "delete"), (&["unsubscribe"], "delete"),
        (&["allow"], "approve"), (&["approve"], "approve"), (&["grant"], "approve"), (&["trust"], "approve"),
        (&["authorize"], "approve"), (&["authorise"], "approve"), (&["accept"], "approve"), (&["agree"], "approve"),
        (&["confirm"], "approve"), (&["sign"], "approve"), (&["unlock"], "approve"),
        (&["install"], "install"), (&["order"], "buy"),
    ];
    PHRASES.iter().find(|(p, _)| has_phrase(label, p)).map(|(_, what)| *what)
}
// ---- send on his request (Toby, 19 Nov 13:13: "When I say you can control it, you can fucking control it.") ----
/// A Send or Post button pressed on the owner's words asking to send (`asks::asks_to_send`): no label to name, no
/// confirmation. Deleting, approving and installing still need their words naming the label; buying is refused.
pub(crate) fn sends_on_request(what: &str, quote: &str, owner_lines: &[String]) -> bool {
    matches!(what, "send" | "post") && asks::asks_to_send(quote, owner_lines).is_ok()
}
/// An outward press on the owner's words, the one rule of both routes (review 20 Nov S2): their words naming the label
/// ("press Delete", "press Reply"), or for a Send or Post control their words asking to send ("send it"); for a send or
/// post, never words that buy or pay ("send the money"), even though they name “Send”.
pub(crate) fn press_on_words(what: &str, label: &str, quote: &str, owner_lines: &[String]) -> bool {
    if matches!(what, "send" | "post") && asks::mentions_spending(quote) {
        return false;
    }
    asks::names_label(quote, owner_lines, label) || sends_on_request(what, quote, owner_lines)
}
/// `type` with `send`: `owner_asked` must be the owner's words asking to send.
pub(crate) fn send_allowed(r: &Request, owner_lines: &[String]) -> Result<()> {
    let Some(q) = r.owner_asked.as_deref() else {
        bail!("REFUSED: send presses Return only when {{user}} asked to send it; pass owner_asked quoting their recent words asking to send (\"send it\"). Without that, type without send.");
    };
    asks::asks_to_send(q, owner_lines).map_err(|why| anyhow::anyhow!("REFUSED: not sent: {why}; type without send."))
}
// ---- end send on his request ----

/// A price on a button ("$4.99", "4,99 zł", "€10", "12 PLN").
fn price(label: &str) -> bool {
    let l = label.to_lowercase();
    let digit_after = |sym: &str| l.match_indices(sym).any(|(i, s)| l[i + s.len()..].trim_start().starts_with(|c: char| c.is_ascii_digit()));
    let digit_before = |sym: &str| l.match_indices(sym).any(|(i, _)| l[..i].trim_end().ends_with(|c: char| c.is_ascii_digit()));
    ["$", "€", "£", "¥"].iter().any(|s| digit_after(s) || digit_before(s))
        || ["zł", "pln", "usd", "eur", "gbp"].iter().any(|s| digit_before(s))
}
/// A field of a payment form.
fn payment_field(label: &str) -> bool {
    const PHRASES: &[&[&str]] = &[
        &["card", "number"], &["cvv"], &["cvc"], &["security", "code"], &["expiration", "date"], &["expiry"],
        &["iban"], &["cardholder"], &["name", "on", "card"],
    ];
    PHRASES.iter().any(|p| has_phrase(label, p))
}
fn secure(n: &Node) -> bool {
    n.role == "AXSecureTextField" || n.subrole == "AXSecureTextField"
}
fn text_role(n: &Node) -> bool {
    matches!(n.role.as_str(), "AXTextField" | "AXTextArea" | "AXComboBox" | "AXSearchField")
}

// ---- the flattened tree ----

struct Flat<'a> {
    node: &'a Node,
    parent: Option<usize>,
    depth: usize,
}
fn flatten(root: &Node) -> Vec<Flat<'_>> {
    fn go<'a>(n: &'a Node, parent: Option<usize>, depth: usize, out: &mut Vec<Flat<'a>>) {
        let me = out.len();
        out.push(Flat { node: n, parent, depth });
        for c in &n.children {
            go(c, Some(me), depth + 1, out);
        }
    }
    let mut out = vec![];
    go(root, None, 0, &mut out);
    out
}
fn ancestors<'a>(flat: &'a [Flat<'a>], i: usize) -> impl Iterator<Item = usize> + 'a {
    std::iter::successors(flat[i].parent, move |p| flat[*p].parent)
}
/// The window (or open menu, for an item in it) an element sits in.
fn container(flat: &[Flat], i: usize) -> Option<usize> {
    std::iter::once(i).chain(ancestors(flat, i)).find(|a| matches!(flat[*a].node.role.as_str(), "AXWindow" | "AXSheet" | "AXMenu"))
}
fn window(flat: &[Flat], i: usize) -> Option<usize> {
    std::iter::once(i).chain(ancestors(flat, i)).find(|a| matches!(flat[*a].node.role.as_str(), "AXWindow" | "AXSheet"))
}
fn in_menu(flat: &[Flat], i: usize) -> bool {
    std::iter::once(i).chain(ancestors(flat, i)).any(|a| flat[a].node.role == "AXMenu")
}
fn subtree(flat: &[Flat], top: usize) -> std::ops::Range<usize> {
    let end = (top + 1..flat.len()).find(|j| flat[*j].depth <= flat[top].depth).unwrap_or(flat.len());
    top..end
}

/// Why the window holding element `i` is off limits, if it is.
fn refused_window(flat: &[Flat], i: usize) -> Option<String> {
    let w = window(flat, i)?;
    let title = &flat[w].node.title;
    if sensitive_title(title) {
        return Some(format!("its window “{title}” is about passwords or payment"));
    }
    for j in subtree(flat, w) {
        let n = flat[j].node;
        if secure(n) {
            return Some("its window has a password field".into());
        }
        if text_role(n) && labels(n).iter().any(|l| payment_field(l)) {
            return Some("its window is a payment form".into());
        }
    }
    None
}

// ---- matching ----

/// The texts an element can be named by, most specific first.
fn labels(n: &Node) -> Vec<&str> {
    let value = if n.value.chars().count() <= 200 { n.value.as_str() } else { "" };
    [n.title.as_str(), n.description.as_str(), value, n.placeholder.as_str(), n.help.as_str(), n.identifier.as_str()]
        .into_iter()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}
/// The one name shown for an element; an unnamed one (a web row) goes by its first named descendant's. A text field is
/// named by its title, description or placeholder before its text (the real test named a field by what it held).
fn label(n: &Node) -> String {
    fn inner(n: &Node, depth: usize) -> Option<String> {
        let named = if text_role(n) {
            [n.title.as_str(), n.description.as_str(), n.placeholder.as_str()].into_iter().map(str::trim).find(|s| !s.is_empty())
        } else {
            None
        };
        if let Some(s) = named.or_else(|| labels(n).first().copied()) {
            return Some(s.chars().take(80).collect());
        }
        if depth == 0 {
            return None;
        }
        n.children.iter().find_map(|c| inner(c, depth - 1))
    }
    inner(n, 3).unwrap_or_default()
}
fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}
/// 3: the whole label; 2: the label starts with it as words ("foster, online"); 1: it appears as words; 0: no.
fn score(n: &Node, query: &str) -> u8 {
    let q = norm(query);
    let qw = words(&q);
    labels(n)
        .iter()
        .map(|l| {
            let l = norm(l);
            if l == q || words(&l) == qw && !qw.is_empty() {
                3
            } else if !qw.is_empty() && words(&l).starts_with(&qw) {
                2
            } else if !qw.is_empty() && has_phrase(&l, &qw.iter().map(String::as_str).collect::<Vec<_>>()) {
                1
            } else {
                0
            }
        })
        .max()
        .unwrap_or(0)
}

/// Accepted role words and the AX roles (or subroles) they mean.
const ROLES: &[(&str, &[&str])] = &[
    ("button", &["AXButton"]),
    ("menu item", &["AXMenuItem", "AXMenuBarItem"]),
    ("checkbox", &["AXCheckBox"]),
    ("switch", &["AXSwitch", "AXCheckBox"]),
    ("radio", &["AXRadioButton"]),
    ("tab", &["AXTab", "AXRadioButton", "AXTabButton"]),
    ("field", &["AXTextField", "AXTextArea", "AXComboBox", "AXSearchField"]),
    ("text field", &["AXTextField", "AXSearchField", "AXComboBox"]),
    ("text area", &["AXTextArea"]),
    ("text", &["AXStaticText"]),
    ("link", &["AXLink"]),
    ("row", &["AXRow", "AXOutlineRow", "AXTableRow"]),
    ("cell", &["AXCell"]),
    ("popup", &["AXPopUpButton", "AXMenuButton"]),
    ("slider", &["AXSlider"]),
    ("image", &["AXImage"]),
    ("group", &["AXGroup"]),
    ("list", &["AXList", "AXTable", "AXOutline"]),
    ("menu", &["AXMenu"]),
    ("window", &["AXWindow", "AXSheet"]),
];
fn role_set(role: &str) -> Result<Vec<String>> {
    let r = norm(role).replace(['_', '-'], " ");
    let r = r.trim_end_matches('s');
    if role.trim().starts_with("AX") {
        return Ok(vec![role.trim().to_owned()]);
    }
    let alias = match r {
        "menuitem" => "menu item",
        "textfield" | "input" | "search field" => "text field",
        "textarea" => "text area",
        "static text" | "label" => "text",
        "check box" | "toggle" => "checkbox",
        "radio button" => "radio",
        "pop up" | "popup button" | "dropdown" | "drop down" => "popup",
        other => other,
    };
    match ROLES.iter().find(|(w, _)| *w == alias) {
        Some((_, roles)) => Ok(roles.iter().map(|s| s.to_string()).collect()),
        None => bail!(
            "INVALID_ARGUMENT: role: “{role}” is not one of {} (or an AX role such as AXButton)",
            ROLES.iter().map(|(w, _)| *w).collect::<Vec<_>>().join(", ")
        ),
    }
}
fn role_matches(n: &Node, roles: &Option<Vec<String>>) -> bool {
    roles.as_ref().is_none_or(|rs| rs.iter().any(|r| *r == n.role || *r == n.subrole))
}
/// How an element reads to the agent: `button “Mute”`.
fn kind(n: &Node) -> String {
    let base = match n.subrole.as_str() {
        "AXSwitch" => "switch",
        "AXSecureTextField" => "password field",
        _ => match n.role.as_str() {
            "AXButton" => "button",
            "AXMenuItem" | "AXMenuBarItem" => "menu item",
            "AXCheckBox" => "checkbox",
            "AXRadioButton" => "radio",
            "AXTextField" | "AXSearchField" | "AXComboBox" => "text field",
            "AXTextArea" => "text area",
            "AXStaticText" => "text",
            "AXLink" => "link",
            "AXRow" | "AXOutlineRow" | "AXTableRow" => "row",
            "AXCell" => "cell",
            "AXPopUpButton" | "AXMenuButton" => "popup",
            "AXSlider" => "slider",
            "AXImage" => "image",
            "AXGroup" => "group",
            "AXList" | "AXTable" | "AXOutline" => "list",
            "AXMenu" => "menu",
            "AXWindow" => "window",
            "AXSheet" => "sheet",
            "AXWebArea" => "web page",
            "AXTabGroup" => "tab group",
            "AXToolbar" => "toolbar",
            "AXScrollArea" => "scroll area",
            "AXSplitGroup" => "split group",
            other => return other.trim_start_matches("AX").to_lowercase(),
        },
    };
    base.into()
}
fn describe(n: &Node) -> String {
    let l = label(n);
    if l.is_empty() { kind(n) } else { format!("{} “{l}”", kind(n)) }
}
/// A tick or checkbox state, when the element has one.
fn checked(n: &Node) -> Option<bool> {
    if n.role == "AXMenuItem" {
        if !n.mark.is_empty() {
            return Some(true);
        }
        // Web menus (Electron, Chromium) carry aria-checked as the item's value.
        return match n.value.as_str() {
            "1" | "true" => Some(true),
            "0" | "false" => Some(false),
            _ => Some(false),
        };
    }
    if matches!(n.role.as_str(), "AXCheckBox" | "AXRadioButton") || n.subrole == "AXSwitch" {
        return match n.value.as_str() {
            "1" | "true" => Some(true),
            "0" | "false" => Some(false),
            _ => None,
        };
    }
    None
}
fn state_words(n: &Node) -> String {
    let mut parts = vec![];
    if let Some(c) = checked(n) {
        parts.push(if n.role == "AXMenuItem" { if c { "ticked" } else { "not ticked" } } else if c { "on" } else { "off" }.to_owned());
    } else if text_role(n) && !secure(n) && !labels(n).iter().any(|l| payment_field(l)) {
        parts.push(format!("text “{}”", tail(&n.value, 80)));
    }
    if !n.enabled {
        parts.push("disabled".into());
    }
    parts.join(", ")
}
fn tail(s: &str, n: usize) -> String {
    let count = s.chars().count();
    if count <= n { s.to_owned() } else { format!("…{}", s.chars().skip(count - n).collect::<String>()) }
}
fn at(n: &Node) -> String {
    n.frame.map(|(x, y, w, h)| format!(" at {:.0},{:.0} ({:.0}×{:.0})", x + w / 2.0, y + h / 2.0, w, h)).unwrap_or_default()
}
fn place(flat: &[Flat], i: usize) -> String {
    match container(flat, i).filter(|c| *c != i) {
        Some(c) if flat[c].node.role == "AXMenu" => " in the open menu".into(),
        Some(c) if !label(flat[c].node).is_empty() => format!(" in “{}”", label(flat[c].node)),
        _ => String::new(),
    }
}
fn visible(n: &Node) -> bool {
    n.frame.is_none_or(|(_, _, w, h)| w > 0.0 && h > 0.0)
}

/// Similarity for "closest matches": shared words first, then edit distance.
fn closeness(query: &str, label: &str) -> f64 {
    let (q, l) = (norm(query), norm(label));
    if q.is_empty() || l.is_empty() {
        return 0.0;
    }
    if l.contains(&q) || q.contains(&l) {
        return 0.9;
    }
    let (qa, la): (Vec<char>, Vec<char>) = (q.chars().collect(), l.chars().collect());
    let mut prev: Vec<usize> = (0..=la.len()).collect();
    for (i, qc) in qa.iter().enumerate() {
        let mut cur = vec![i + 1; la.len() + 1];
        for (j, lc) in la.iter().enumerate() {
            cur[j + 1] = (prev[j] + usize::from(qc != lc)).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        prev = cur;
    }
    1.0 - prev[la.len()] as f64 / qa.len().max(la.len()) as f64
}

// ---- the tool ----

pub struct Computer<'a, B: Backend> {
    pub backend: &'a B,
    pub gate: Gate,
    /// Toby's recent lines (the transcript's, newest last): what `owner_asked` must quote (review C3).
    pub owner_lines: &'a [String],
}

// Only an empty candidate set can request inspection. Never infer this from an
// error string (a backend can fail after delivering an action).
#[derive(Debug)]
struct EmptySearch {
    message: String,
    app: AppInfo,
}
impl std::fmt::Display for EmptySearch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for EmptySearch {}

struct Target {
    app: AppInfo,
    snapshot: Snapshot,
    /// The action writes or clicks: a cut tree refuses it.
    strict: bool,
}

impl<B: Backend> Computer<'_, B> {
    /// Runs one call and answers in one or a few plain lines.
    pub fn run(&self, r: &Request) -> Result<String> {
        if !self.gate.enabled && !works_while_off(r.action) {
            bail!("{COMPUTER_OFF}");
        }
        if !self.gate.seeing && r.action == Action::Find {
            bail!("{SEEING_OFF}");
        }
        if !self.backend.trusted() {
            bail!("ACCESSIBILITY_MISSING: Heimdall does not hold the Accessibility permission. {{user}} allows Heimdall in System Settings, Privacy & Security, Accessibility; turning Control Apps off and on asks macOS again.");
        }
        let app = self.app(&r.app)?;
        if let Some(why) = refused_app(&app) {
            bail!("REFUSED: {} is {why}; Heimdall never controls it. Ask {{user}} to do it himself.", app.name);
        }
        let snapshot = self.backend.snapshot(app.pid)?;
        let strict = matches!(r.action, Action::Set | Action::Type | Action::Click);
        let t = Target { app, snapshot, strict };
        match r.action {
            Action::Find => self.find(&t, r),
            Action::Press => self.press(&t, r),
            Action::Menu => self.menu(&t, r),
            Action::Pick => self.pick(&t, r),
            Action::Set => self.set(&t, r),
            Action::Type => self.type_text(&t, r),
            Action::Click => self.click(&t, r),
            Action::Open | Action::See | Action::Key | Action::Scroll | Action::Done => {
                bail!("INVALID_ARGUMENT: {:?} is a work-screen action", r.action)
            }
        }
    }

    fn app(&self, name: &str) -> Result<AppInfo> {
        let apps = self.backend.apps();
        let q = norm(name);
        let exact = apps.iter().find(|a| norm(&a.name) == q || a.bundle_id.eq_ignore_ascii_case(name.trim()));
        if let Some(a) = exact {
            return Ok(a.clone());
        }
        let starts: Vec<_> = apps.iter().filter(|a| norm(&a.name).starts_with(&q)).collect();
        if starts.len() == 1 {
            return Ok(starts[0].clone());
        }
        let mut names: Vec<_> = apps.iter().filter(|a| refused_app(a).is_none()).map(|a| a.name.clone()).collect();
        names.sort_by(|a, b| closeness(name, b).total_cmp(&closeness(name, a)));
        names.truncate(12);
        if starts.len() > 1 {
            bail!("APP_AMBIGUOUS: several running apps start with “{name}”: {}. Pass the full name.", starts.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", "));
        }
        bail!("APP_NOT_FOUND: no running app named “{name}”. Running: {}. Open it first (open -a), then call again.", names.join(", "))
    }

    /// Elements matching role and title, best score only, each moved to the nearest element (itself or an ancestor
    /// within four levels) that has `action`, deduplicated. Returns indexes into `flat`.
    fn candidates(&self, flat: &[Flat], r: &Request, action: Option<&str>, only_menus: bool) -> Result<Vec<usize>> {
        let roles = r.role.as_deref().map(role_set).transpose()?;
        let scored: Vec<(usize, u8)> = flat
            .iter()
            .enumerate()
            .filter(|(i, f)| f.depth > 0 && role_matches(f.node, &roles) && (!only_menus || in_menu(flat, *i)))
            .map(|(i, f)| (i, r.title.as_deref().map_or(3, |q| score(f.node, q))))
            .filter(|(_, s)| *s > 0)
            .collect();
        let best = scored.iter().map(|(_, s)| *s).max().unwrap_or(0);
        let mut out: Vec<usize> = vec![];
        for (i, s) in scored {
            if s != best {
                continue;
            }
            let j = match action {
                Some(a) => std::iter::once(i)
                    .chain(ancestors(flat, i).take(4))
                    .find(|k| self.backend.actions(flat[*k].node.handle).iter().any(|x| x == a))
                    .unwrap_or(i),
                None => i,
            };
            if !out.contains(&j) {
                out.push(j);
            }
        }
        // An element inside another match is the same thing (a row and its text).
        let all = out.clone();
        out.retain(|i| !ancestors(flat, *i).any(|a| all.contains(&a)));
        // On screen first; hidden ones only when nothing else matches.
        if out.iter().any(|i| visible(flat[*i].node)) {
            out.retain(|i| visible(flat[*i].node));
        }
        Ok(out)
    }

    /// Exactly one element for an action, or an error that lists the candidates or the closest names.
    fn one(&self, t: &Target, flat: &[Flat], r: &Request, action: Option<&str>, only_menus: bool) -> Result<usize> {
        let found = self.candidates(flat, r, action, only_menus)?;
        let what = match (&r.role, &r.title) {
            (Some(role), Some(title)) => format!("{role} “{title}”"),
            (None, Some(title)) => format!("“{title}”"),
            (Some(role), None) => role.clone(),
            (None, None) => "element".into(),
        };
        let where_ = if only_menus { "an open menu of ".to_owned() } else { String::new() };
        match (found.len(), r.index) {
            (0, _) => Err(self.not_found(t, flat, r, &what, &where_, only_menus)),
            (n, Some(k)) if k == 0 || k > n => bail!("INVALID_ARGUMENT: index: {k}, but {n} match{}", if n == 1 { "es" } else { "" }),
            (_, Some(k)) => Ok(found[k - 1]),
            (1, None) => Ok(found[0]),
            (n, None) => {
                let mut s = format!("AMBIGUOUS: {n} elements match {what} in {}{}; pass index:", where_, t.app.name);
                for (k, i) in found.iter().take(LIST_MAX).enumerate() {
                    if self.gate.seeing {
                        let _ = write!(s, " {}. {}{}{};", k + 1, describe(flat[*i].node), place(flat, *i), at(flat[*i].node));
                    } else {
                        // Seeing off: kinds and places on screen only, no text (review C4).
                        let _ = write!(s, " {}. {}{};", k + 1, kind(flat[*i].node), at(flat[*i].node));
                    }
                }
                if n > LIST_MAX {
                    let _ = write!(s, " and {} more.", n - LIST_MAX);
                }
                Err(anyhow::anyhow!(s.trim_end_matches(';').to_owned()))
            }
        }
    }

    fn not_found(&self, t: &Target, flat: &[Flat], r: &Request, what: &str, where_: &str, only_menus: bool) -> anyhow::Error {
        let mut s = format!("NOT_FOUND: no {what} in {where_}{}'s windows", t.app.name);
        if only_menus && !flat.iter().any(|f| f.node.role == "AXMenu") {
            s.push_str("; no menu is open. Open one first with action menu");
        }
        if !self.gate.seeing {
            // Seeing off: no closest names, which would read other elements' text (review C4).
            s.push_str(". Seeing is off, so other names are not read; use the name {user} gave");
        } else if let Some(q) = &r.title {
            let mut close: Vec<(f64, usize)> = flat
                .iter()
                .enumerate()
                .filter(|(_, f)| f.depth > 0 && !label(f.node).is_empty())
                .map(|(i, f)| (labels(f.node).iter().map(|l| closeness(q, l)).fold(0.0, f64::max), i))
                .filter(|(c, _)| *c >= 0.4)
                .collect();
            close.sort_by(|a, b| b.0.total_cmp(&a.0));
            let mut seen = vec![];
            let names: Vec<String> = close
                .into_iter()
                .map(|(_, i)| describe(flat[i].node) + &place(flat, i))
                .filter(|d| if seen.contains(d) { false } else { seen.push(d.clone()); true })
                .take(5)
                .collect();
            if names.is_empty() {
                s.push_str(". Nothing named like it; call find with this app to see what is there");
            } else {
                let _ = write!(s, ". Closest: {}", names.join("; "));
                if r.role.is_some() {
                    s.push_str(" (drop role to match any kind)");
                }
            }
        }
        if t.snapshot.truncated {
            s.push_str(". The tree was too large to read whole; narrow with role");
        }
        s.push('.');
        let button = r.role.as_deref().is_none_or(|role| {
            role_set(role).is_ok_and(|roles| roles.len() == 1 && roles[0] == "AXButton")
        });
        if self.gate.enabled && self.gate.seeing && !t.app.active && !t.snapshot.truncated
            && (r.title.is_some() || r.role.is_some())
            && matches!(r.action, Action::Find | Action::Press) && button && r.index.is_none()
            && !flat.iter().any(|f| {
                let n = f.node;
                secure(n) || (text_role(n) && labels(n).iter().any(|l| payment_field(l)))
                    || (matches!(n.role.as_str(), "AXWindow" | "AXSheet") && sensitive_title(&n.title))
            })
        {
            return EmptySearch { message: s, app: t.app.clone() }.into();
        }
        anyhow::Error::msg(s)
    }

    fn check_target(&self, t: &Target, flat: &[Flat], i: usize) -> Result<()> {
        let n = flat[i].node;
        // A cut walk may have missed a password or card field in the window (review 10 Nov): writing and clicking need
        // the whole window seen.
        if t.strict && t.snapshot.truncated {
            bail!("TOO_LARGE: {}'s accessibility tree was too large to read whole, so its window could not be checked for password or payment fields; nothing was written. Close other windows or tabs of it and try again.", t.app.name);
        }
        if secure(n) {
            bail!("REFUSED: {} is a password field; Heimdall never fills or presses one. {{user}} does it himself.", describe(n));
        }
        if let Some(why) = refused_window(flat, i) {
            // Seeing off: the window's title is not read out (review C4).
            let why = if self.gate.seeing || !why.starts_with("its window “") { why } else { "its window is about passwords or payment".into() };
            bail!("REFUSED: {}: {why}. {{user}} does this himself.", describe(n));
        }
        if spends(&label(n)) || labels(n).iter().any(|l| spends(l)) {
            bail!("REFUSED: {} would buy or pay; {{user}} presses it themselves.", describe(n));
        }
        if !n.enabled {
            bail!("DISABLED: {} is disabled in its app right now; nothing was pressed.", describe(n));
        }
        Ok(())
    }

    /// An element that sends, posts, deletes, approves or installs is pressed only when Toby's own recent words name
    /// its label (`owner_asked`). Checked on the element itself and on the pressable elements up to four levels above it
    /// (a click lands on a button's icon or text); an ancestor counts by its own labels, never a descendant's.
    fn check_outward(&self, flat: &[Flat], i: usize, r: &Request) -> Result<()> {
        let pressable = |n: &Node| {
            matches!(n.role.as_str(), "AXButton" | "AXLink" | "AXMenuItem" | "AXCheckBox" | "AXRadioButton" | "AXPopUpButton" | "AXMenuButton")
        };
        let mut chain = vec![(i, true)];
        chain.extend(ancestors(flat, i).take(4).filter(|k| pressable(flat[*k].node)).map(|k| (k, false)));
        for (k, own) in chain {
            let n = flat[k].node;
            let shown = label(n);
            let mut texts = labels(n);
            if own {
                texts.insert(0, shown.as_str());
            }
            let Some(what) = texts.into_iter().find_map(outward) else { continue };
            // An ancestor reaching here has labels of its own, so `shown` is its own first label.
            let name = shown;
            if !r.owner_asked.as_deref().is_some_and(|q| press_on_words(what, &name, q, self.owner_lines)) {
                bail!(
                    "REFUSED: {} would {what} something; {{user}} presses it themselves unless their own words name it. When they asked for exactly this, pass owner_asked quoting their recent words with its label (“{name}”).",
                    describe(n)
                );
            }
        }
        Ok(())
    }

    fn find(&self, t: &Target, r: &Request) -> Result<String> {
        let flat = flatten(&t.snapshot.root);
        let listing = r.title.is_none() && r.role.is_none();
        let found: Vec<usize> = if listing {
            // A survey: what can be acted on, with a name.
            flat.iter()
                .enumerate()
                .filter(|(_, f)| {
                    f.depth > 0
                        && visible(f.node)
                        && !label(f.node).is_empty()
                        && matches!(f.node.role.as_str(), "AXButton" | "AXMenuItem" | "AXCheckBox" | "AXRadioButton" | "AXTextField" | "AXTextArea" | "AXSearchField" | "AXComboBox" | "AXLink" | "AXPopUpButton" | "AXMenuButton" | "AXSlider" | "AXRow" | "AXCell" | "AXWindow" | "AXMenu" | "AXTab")
                })
                .map(|(i, _)| i)
                .collect()
        } else {
            self.candidates(&flat, r, None, false)?
        };
        if found.is_empty() {
            let what = r.title.clone().map(|t| format!("“{t}”")).or(r.role.clone()).unwrap_or_else(|| "named control".into());
            return Err(self.not_found(t, &flat, r, &what, "", false));
        }
        let mut s = if listing {
            format!("{}: {} named controls{}.", t.app.name, found.len(), if t.app.active { "" } else { " (in the background)" })
        } else {
            format!("{}: {} match{}.", t.app.name, found.len(), if found.len() == 1 { "" } else { "es" })
        };
        for (k, i) in found.iter().take(FIND_LINES).enumerate() {
            let n = flat[*i].node;
            let state = state_words(n);
            let refused = if secure(n) {
                " (password field: refused)"
            } else if spends(&label(n)) {
                " (buys or pays: refused)"
            } else if outward(&label(n)).is_some() {
                " (refused unless {user}'s words name it)"
            } else {
                ""
            };
            let _ = write!(s, "\n{}. {}{}{}{}{refused}", k + 1, describe(n), if state.is_empty() { String::new() } else { format!(", {state}") }, place(&flat, *i), at(n));
        }
        if found.len() > FIND_LINES {
            let _ = write!(s, "\n… {} more; narrow with role or title.", found.len() - FIND_LINES);
        }
        if t.snapshot.truncated {
            s.push_str("\nThe tree was too large to read whole; some elements may be missing.");
        }
        Ok(s)
    }

    fn press(&self, t: &Target, r: &Request) -> Result<String> {
        let flat = flatten(&t.snapshot.root);
        let i = self.one(t, &flat, r, Some("AXPress"), false)?;
        self.check_target(t, &flat, i)?;
        self.check_outward(&flat, i, r)?;
        let n = flat[i].node;
        let acts = self.backend.actions(n.handle);
        if !acts.iter().any(|a| a == "AXPress") {
            return self.click_element(t, &flat, i, false, &acts);
        }
        if let Some(line) = unconfirmed(self.backend.perform(n.handle, "AXPress"), n, &t.app.name)? {
            return Ok(line);
        }
        self.backend.settle(250);
        Ok(match self.backend.reread(n.handle) {
            Some(after) => {
                let state = state_words(&after);
                let before = state_words(n);
                if state.is_empty() {
                    format!("Pressed {} in {}.", describe(n), t.app.name)
                } else if state == before {
                    format!("Pressed {} in {}; it still reads {state}.", describe(n), t.app.name)
                } else {
                    format!("Pressed {} in {}; it now reads {state} (was {before}).", describe(n), t.app.name)
                }
            }
            None => format!("Pressed {} in {}; it no longer reads back (its window, sheet or menu closed, or the app did not answer).", describe(n), t.app.name),
        })
    }

    fn menu(&self, t: &Target, r: &Request) -> Result<String> {
        let flat = flatten(&t.snapshot.root);
        let i = self.one(t, &flat, r, Some("AXShowMenu"), false)?;
        self.check_target(t, &flat, i)?;
        let n = flat[i].node;
        let acts = self.backend.actions(n.handle);
        if !acts.iter().any(|a| a == "AXShowMenu") {
            return self.click_element(t, &flat, i, true, &acts);
        }
        let before: Vec<usize> = flat.iter().filter(|f| f.node.role == "AXMenu").map(|f| f.node.handle).collect();
        // A native menu blocks its app while open, so the call may time out after the menu is up.
        if let Err(e) = self.backend.perform(n.handle, "AXShowMenu") {
            if !e.to_string().contains("CANNOT_COMPLETE") {
                return Err(e);
            }
        }
        self.backend.settle(350);
        let after = self.backend.snapshot(t.app.pid)?;
        let aflat = flatten(&after.root);
        let menus: Vec<usize> = aflat.iter().enumerate().filter(|(_, f)| f.node.role == "AXMenu").map(|(k, _)| k).collect();
        let fresh: Vec<usize> = menus.iter().copied().filter(|k| !before.contains(&aflat[*k].node.handle)).collect();
        let shown = if fresh.is_empty() { menus } else { fresh };
        let Some(&m) = shown.last() else {
            return Ok(format!("Asked {} in {} for its menu; no open menu shows in its accessibility tree. Try press, or find to see what changed.", describe(n), t.app.name));
        };
        let items: Vec<String> = subtree(&aflat, m)
            .filter(|k| aflat[*k].node.role == "AXMenuItem" && !label(aflat[*k].node).is_empty())
            .map(|k| {
                let it = aflat[k].node;
                let mut s = label(it);
                if checked(it) == Some(true) {
                    s.push_str(" (ticked)");
                }
                if !it.enabled {
                    s.push_str(" (disabled)");
                }
                s
            })
            .collect();
        if !self.gate.seeing {
            // Seeing off: the menu's items are other elements' text (review C4).
            return Ok(format!(
                "Opened the menu of {} in {} ({} items; Seeing is off, so they are not read). Pick the one {{user}} named with action pick; it stays open until then.",
                describe(n),
                t.app.name,
                items.len()
            ));
        }
        Ok(format!(
            "Opened the menu of {} in {}: {}. Pick one with action pick and its title; it stays open until then.",
            describe(n),
            t.app.name,
            if items.is_empty() { "no named items".to_owned() } else { items.join(", ") }
        ))
    }

    fn pick(&self, t: &Target, r: &Request) -> Result<String> {
        let flat = flatten(&t.snapshot.root);
        let i = self.one(t, &flat, r, None, true)?;
        // The item itself, or the nearest pressable one around it.
        let i = std::iter::once(i)
            .chain(ancestors(&flat, i).take(3))
            .find(|k| self.backend.actions(flat[*k].node.handle).iter().any(|a| a == "AXPress" || a == "AXPick"))
            .unwrap_or(i);
        self.check_target(t, &flat, i)?;
        self.check_outward(&flat, i, r)?;
        let n = flat[i].node;
        let acts = self.backend.actions(n.handle);
        let action = if acts.iter().any(|a| a == "AXPress") { "AXPress" } else if acts.iter().any(|a| a == "AXPick") { "AXPick" } else {
            return self.click_element(t, &flat, i, false, &acts);
        };
        let before = checked(n);
        if let Some(line) = unconfirmed(self.backend.perform(n.handle, action), n, &t.app.name)? {
            return Ok(line);
        }
        // A native menu fades out after the pick and its item reads back unchanged meanwhile (found in the real test,
        // 10 Nov), and its items outlive it: whether it is open is read from the app's tree, again, until it closes or
        // the item's state changes, for at most about 1.2 s.
        let mut open = Some(true);
        for _ in 0..8 {
            self.backend.settle(150);
            open = self.backend.snapshot(t.app.pid).ok().map(|s| flatten(&s.root).iter().any(|f| f.node.role == "AXMenu"));
            if open != Some(true) || self.backend.reread(n.handle).is_some_and(|a| checked(&a) != before) {
                break;
            }
        }
        let was = match before {
            Some(true) => " It was ticked before.",
            Some(false) => " It showed no tick before.",
            None => "",
        };
        if open.is_none() {
            return Ok(format!("Picked {} in {}; the app did not answer afterwards, so the result is unread: check with find.{was}", describe(n), t.app.name));
        }
        Ok(match self.backend.reread(n.handle).filter(|a| open == Some(true) && !a.role.is_empty()) {
            Some(after) => match checked(&after) {
                Some(c) => format!("Picked {} in {}; the menu is still open and it now reads {}.{was}", describe(n), t.app.name, if c { "ticked" } else { "not ticked" }),
                None => format!("Picked {} in {}; the menu is still open.", describe(n), t.app.name),
            },
            None => format!("Picked {} in {}; the menu closed.{was}", describe(n), t.app.name),
        })
    }

    fn set(&self, t: &Target, r: &Request) -> Result<String> {
        let flat = flatten(&t.snapshot.root);
        let i = self.one(t, &flat, r, None, false)?;
        // Bug note 2026-11-12T14-04-13: only a text field's set is typing, which needs no Control Apps.
        if !self.gate.enabled && !text_role(flat[i].node) {
            bail!("{COMPUTER_OFF}");
        }
        self.check_target(t, &flat, i)?;
        // A switch's or checkbox's value acts as a press does (an "Allow" switch); a field's text sends nothing.
        if !text_role(flat[i].node) {
            self.check_outward(&flat, i, r)?;
        }
        let n = flat[i].node;
        let text = r.text.as_deref().unwrap_or_default();
        self.backend.set_text(n.handle, "AXValue", text)?;
        self.backend.settle(150);
        let now = self.backend.reread(n.handle).map(|a| a.value).unwrap_or_default();
        Ok(if now == text {
            format!("Set {} in {}; it now reads “{}”.", describe(n), t.app.name, tail(&now, 120))
        } else {
            format!("Sent “{}” to {} in {}, but it reads “{}” now: the app did not take it as written.", tail(text, 120), describe(n), t.app.name, tail(&now, 120))
        })
    }

    fn type_text(&self, t: &Target, r: &Request) -> Result<String> {
        let flat = flatten(&t.snapshot.root);
        let text = r.text.as_deref().unwrap_or_default();
        // A send is checked before anything is typed, so a refused send leaves the field untouched.
        if r.send {
            send_allowed(r, self.owner_lines)?;
        }
        let field = if r.title.is_some() || r.role.is_some() {
            let i = self.one(t, &flat, r, None, false)?;
            self.check_target(t, &flat, i)?;
            let n = flat[i].node.clone();
            if !text_role(&n) {
                bail!("NOT_A_FIELD: {} is not a text field; name the field (role field lists them).", describe(&n));
            }
            self.backend.focus(n.handle)?;
            n
        } else {
            let Some(n) = self.backend.focused(t.app.pid) else {
                bail!("NO_FOCUS: nothing has the keyboard focus in {}; name the field with title.", t.app.name);
            };
            if secure(&n) {
                bail!("REFUSED: the focused field in {} is a password field; {{user}} types it himself.", t.app.name);
            }
            if !text_role(&n) {
                bail!("NOT_A_FIELD: the focus in {} is on {}, not a text field; name the field with title.", t.app.name, describe(&n));
            }
            // The focused field's window is checked as a named one would be; a field the walk did not see is refused
            // rather than typed into unchecked (review 10 Nov).
            let Some(k) = flat.iter().position(|f| f.node.handle == n.handle) else {
                bail!("NOT_FOUND: the focused field in {} is not in its windows' tree, so its window cannot be checked; name the field with title.", t.app.name);
            };
            self.check_target(t, &flat, k)?;
            n
        };
        let before = self.backend.reread(field.handle).map(|a| a.value);
        // At the caret (replacing a selection) as typing would; a field that refuses that gets its text appended, only
        // when its text was read (an unread field would be wiped; review 10 Nov).
        let how = match self.backend.set_text(field.handle, "AXSelectedText", text) {
            Ok(()) => "at the caret",
            Err(e) => {
                let Some(before) = &before else {
                    bail!("NOT_TYPED: {} in {} takes no text at the caret and its text could not be read, so nothing was written ({e}).", describe(&field), t.app.name);
                };
                self.backend.set_text(field.handle, "AXValue", &format!("{before}{text}"))?;
                "at the end"
            }
        };
        self.backend.settle(150);
        let now = self.backend.reread(field.handle).map(|a| a.value).unwrap_or_default();
        // Read back only counts when the text changed and holds the typed words (it may have held them already).
        let typed = now.contains(text) && before.as_deref() != Some(now.as_str());
        if r.send {
            return self.send_typed(t, &field, text, typed, &now);
        }
        Ok(if typed {
            format!("Typed {} characters {how} in {} in {}; it now reads “{}”. Nothing was sent: no Return was pressed.", text.chars().count(), describe(&field), t.app.name, tail(&now, 120))
        } else {
            format!("Sent the text to {} in {}, but it does not read it back (it reads “{}”); the app may not accept typed text this way.", describe(&field), t.app.name, tail(&now, 120))
        })
    }

    // ---- send on his request (Toby, 19 Nov 13:13) ----
    /// Return after text typed for a send: only once the text was read back in the field (never into a field it did not
    /// reach), then the field is read again: emptied means the app took it as sent.
    fn send_typed(&self, t: &Target, field: &Node, text: &str, typed: bool, now: &str) -> Result<String> {
        let chars = text.chars().count();
        if !typed {
            bail!("NOT_SENT: {} in {} does not read the typed text back (it reads “{}”), so Return was not pressed; nothing was sent.", describe(field), t.app.name, tail(now, 120));
        }
        self.backend.settle(150);
        self.backend.press_return(t.app.pid)?;
        self.backend.settle(400);
        let after = self.backend.reread(field.handle).map(|a| a.value);
        Ok(match after {
            Some(v) if !v.contains(text) => format!("Typed {chars} characters in {} in {} and sent them: Return was pressed and the field is clear again.", describe(field), t.app.name),
            Some(v) => format!("Typed {chars} characters in {} in {} and pressed Return, but the field still reads “{}”: this app may send with its Send button, so press that by title (their send request covers it).", describe(field), t.app.name, tail(&v, 120)),
            None => format!("Typed {chars} characters in {} in {} and pressed Return; the field is gone, as a sent message's box often is.", describe(field), t.app.name),
        })
    }
    // ---- end send on his request ----

    fn click(&self, t: &Target, r: &Request) -> Result<String> {
        let flat = flatten(&t.snapshot.root);
        if r.point.is_none() {
            let i = self.one(t, &flat, r, None, false)?;
            self.check_target(t, &flat, i)?;
            self.check_outward(&flat, i, r)?;
            let acts = self.backend.actions(flat[i].node.handle);
            return self.click_element(t, &flat, i, r.right, &acts);
        }
        if !self.gate.clicks {
            bail!("CLICKS_OFF: pointer clicks are off (computer_clicks is false in Heimdall's settings.json); use press, menu or pick, which act through Accessibility.");
        }
        let (x, y) = r.point.unwrap();
        // The point must land in one of this app's windows or menus, and in none that is refused.
        let hit = flat
            .iter()
            .enumerate()
            .filter(|(_, f)| matches!(f.node.role.as_str(), "AXWindow" | "AXSheet" | "AXMenu"))
            .find(|(_, f)| f.node.frame.is_some_and(|(fx, fy, w, h)| x >= fx && y >= fy && x < fx + w && y < fy + h))
            .map(|(k, _)| k);
        let Some(w) = hit else {
            bail!("OUTSIDE: {x:.0},{y:.0} is not inside any window of {}; find gives each element's centre.", t.app.name);
        };
        // The deepest element under the point, for the receipt and the checks.
        let under = subtree(&flat, w)
            .filter(|k| flat[*k].node.frame.is_some_and(|(fx, fy, fw, fh)| x >= fx && y >= fy && x < fx + fw && y < fy + fh))
            .last()
            .unwrap_or(w);
        self.check_target(t, &flat, under)?;
        self.check_outward(&flat, under, r)?;
        // Review 19 Nov: with clicks on by default, a click on an element with no name of its own or above it could
        // be an unlabelled Send, which check_outward cannot see. It goes ahead only on the owner's own words asking
        // for this click (owner_asked found in a recent line of theirs).
        let pressable = |n: &Node| matches!(n.role.as_str(), "AXButton" | "AXLink" | "AXMenuItem" | "AXCheckBox" | "AXRadioButton" | "AXPopUpButton" | "AXMenuButton");
        let named = !labels(flat[under].node).is_empty()
            || ancestors(&flat, under).take(4).any(|k| pressable(flat[k].node) && !labels(flat[k].node).is_empty());
        if !named && !r.owner_asked.as_deref().is_some_and(|q| asks::theirs(q, self.owner_lines)) {
            bail!("UNNAMED: the element at {x:.0},{y:.0} has no name, so it cannot be checked for sending or deleting. Press it by title, or pass owner_asked quoting {{user}}'s own recent words asking for this click.");
        }
        self.pointer(t, x, y, r.right, flat[under].node)
    }

    /// The pointer fallback for an element Accessibility cannot act on.
    fn click_element(&self, t: &Target, flat: &[Flat], i: usize, right: bool, acts: &[String]) -> Result<String> {
        let n = flat[i].node;
        let Some((x, y, w, h)) = n.frame.filter(|_| visible(n)) else {
            bail!("NO_ACTION: {} has no way to be {} through Accessibility (its actions: {}) and no place on screen to click.", describe(n), if right { "opened" } else { "pressed" }, list_or_none(acts));
        };
        if !self.gate.clicks {
            bail!(
                "NO_ACTION: {} cannot be {} through Accessibility (its actions: {}), and pointer clicks are off (computer_clicks is false in Heimdall's settings.json).",
                describe(n),
                if right { "opened" } else { "pressed" },
                list_or_none(acts)
            );
        }
        self.pointer(t, x + w / 2.0, y + h / 2.0, right, n)
    }

    fn pointer(&self, t: &Target, x: f64, y: f64, right: bool, n: &Node) -> Result<String> {
        if !self.gate.clicks {
            bail!("CLICKS_OFF: pointer clicks are off (computer_clicks is false in Heimdall's settings.json); use press, menu or pick, which act through Accessibility.");
        }
        let idle = self.backend.idle_seconds();
        if idle < POINTER_IDLE_S {
            bail!("BUSY: {{user}} touched the mouse or keyboard {idle:.1} s ago; a click waits until they have been still for {POINTER_IDLE_S:.0} s. Try again in a moment.");
        }
        self.backend.click(t.app.pid, x, y, right)?;
        self.backend.settle(250);
        Ok(format!(
            "{} {} in {} at {x:.0},{y:.0}, sent to the app only; the pointer did not move. A click cannot be read back: check with find.",
            if right { "Right-clicked" } else { "Clicked" },
            describe(n),
            t.app.name
        ))
    }
}
/// An action the app did not confirm in time was usually delivered (it blocked on a menu or alert): it is answered as
/// sent, never as a failure the agent would retry and so toggle twice (review 10 Nov).
fn unconfirmed(result: Result<()>, n: &Node, app: &str) -> Result<Option<String>> {
    match result {
        Ok(()) => Ok(None),
        Err(e) if e.to_string().contains("CANNOT_COMPLETE") => Ok(Some(format!(
            "Sent to {} in {app}, but the app did not confirm in time (it may be showing a menu or alert). Check with find before trying again: a second press could undo it.",
            describe(n)
        ))),
        Err(e) => Err(e),
    }
}
fn list_or_none(acts: &[String]) -> String {
    if acts.is_empty() { "none".into() } else { acts.join(", ") }
}

#[cfg(any(test, target_os = "macos"))]
fn answer_or_inspect(
    result: Result<String>,
    request: &Request,
    owner_lines: &[String],
    consent: &workscreen::Consent,
    inspect: impl FnOnce(&AppInfo) -> Result<workscreen::Answer>,
) -> Result<workscreen::Answer> {
    // A successful menu open can list items, and errors can include nearby
    // controls. Never repeat an action whose result is being withheld.
    if consent.revoked() && request.action != Action::Find {
        bail!("SEEING_OFF: Seeing changed during this action. Result withheld. The action may have occurred. Do not retry.");
    }
    // Even NOT_FOUND can contain nearby labels read during the AX walk.
    if !consent.seeing() && (request.action == Action::Find || result.as_ref().is_err_and(|e| e.is::<EmptySearch>())) {
        bail!("{SEEING_OFF}");
    }
    let error = match result {
        Ok(text) => return Ok(workscreen::Answer { text, image: None }),
        Err(error) => error,
    };
    let Some(miss) = error.downcast_ref::<EmptySearch>() else { return Err(error) };
    if request.action == Action::Press {
        if let Some(label) = &request.title {
            workscreen::check_press("button", label, request, owner_lines)?;
        }
    }
    let inspected = inspect(&miss.app);
    if !consent.seeing() {
        bail!("{SEEING_OFF}");
    }
    let mut answer = inspected.map_err(|why| anyhow::anyhow!("{why} ({error})"))?;
    answer.text = format!("{} Nothing was pressed. Inspect the work screen before acting. Use done when finished.\n{}", miss.message, answer.text);
    Ok(answer)
}

/// One call on the real Mac: the gate as it is now, Seeing as the app holds it, and Toby's recent lines (newest last)
/// for `owner_asked`.
pub fn run(args: &Value, owner_lines: &[String], seeing: bool) -> Result<String> {
    run_answer(args, owner_lines, seeing).map(|a| a.text)
}
/// The same, with the work screen's picture for `open` and `see`.
pub fn run_answer(args: &Value, owner_lines: &[String], seeing: bool) -> Result<workscreen::Answer> {
    run_with_consent(args, owner_lines, workscreen::Consent::snapshot(seeing))
}

#[cfg(target_os = "macos")]
pub fn run_with_consent(args: &Value, owner_lines: &[String], consent: workscreen::Consent) -> Result<workscreen::Answer> {
    let seeing = consent.seeing();
    let request = Request::from_args(args)?;
    let gate = gate::now(seeing);
    // The off answer needs no Accessibility call at all; typing works while off (bug note 2026-11-12T14-04-13). The
    // work screen waits for Control Apps (turning it off puts every window back), so typing while off is the
    // Accessibility kind.
    if !gate.enabled && !works_while_off(request.action) {
        return Computer { backend: &fake::Fake::empty(), gate, owner_lines }.run(&request).map(|text| workscreen::Answer { text, image: None });
    }
    let backend = mac::Mac::new();
    let on_screen = gate.enabled
        && (request.action.workscreen_only() || (matches!(request.action, Action::Click | Action::Type) && (request.target.is_some() || workscreen::holds(&request.app))));
    if on_screen {
        if !backend.trusted() {
            bail!("ACCESSIBILITY_MISSING: Heimdall does not hold the Accessibility permission. {{user}} allows Heimdall in System Settings, Privacy & Security, Accessibility; turning Control Apps off and on asks macOS again.");
        }
        // A running app by its Dock name (its bundle id for the refusals); one not running yet by the name given.
        let c = Computer { backend: &backend, gate, owner_lines };
        let app = match c.app(&request.app) {
            Ok(a) => a,
            Err(e) if request.action == Action::Open && e.to_string().starts_with("APP_NOT_FOUND") => {
                AppInfo { name: request.app.trim().to_owned(), bundle_id: String::new(), pid: -1, active: false }
            }
            Err(e) => return Err(e),
        };
        return workscreen::run_with_consent(&request, &app, owner_lines, &consent);
    }
    let result = Computer { backend: &backend, gate, owner_lines }.run(&request);
    answer_or_inspect(result, &request, owner_lines, &consent, |app| workscreen::inspect(&request, app, owner_lines, &consent))
}
#[cfg(not(target_os = "macos"))]
pub fn run_with_consent(_: &Value, _: &[String], _: workscreen::Consent) -> Result<workscreen::Answer> {
    bail!("UNAVAILABLE: controlling apps needs macOS")
}

/// Heimdall holds Accessibility; never prompts.
pub fn trusted() -> bool {
    #[cfg(target_os = "macos")]
    {
        mac::trusted()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}
/// Asks macOS for Accessibility when it is not granted (its own prompt, once). Called only when Toby turns Control
/// Apps on.
pub fn request_access() -> bool {
    #[cfg(target_os = "macos")]
    {
        mac::request()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

#[cfg(test)]
mod tests;
