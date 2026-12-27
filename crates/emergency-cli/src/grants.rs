//! Toby's clicked yes for one thing the deny list refuses (bug notes 2026-11-03T23-04-19 and 2026-11-03T18-04-11:
//! he clicked "Delete nightly" and approved removing a login item, and the hook still refused both, because his yes had
//! no way to reach it). docs/harness-autonomy.md, "Toby's yes".
//!
//! - An `ask` option may carry a grant: exact paths to delete, or login items to remove, each named on the card
//!   (`agent::actions::parse_ask` checks that). Only the app writes one, from his real click on that option
//!   (`app::bridge::Tools::answer_question`); a spoken answer, typed Other or the agent's `ask_close` never does.
//! - A grant lasts `LIFETIME_MS` from the click and each of its scopes (one path, one login item) is used once: the
//!   hook lets a command through only when every refusal in it is one of those scopes, exactly (`rm -rf` of the named
//!   path, never a parent, a child, a wildcard or a variable), and marks each scope used. The same command may repeat
//!   within `REPEAT_MS` (the permission hook after the PreToolUse hook, a retry after a failure).
//! - The store is `<data>/approvals/grants`: one file per clicked option, signed with a key kept beside them. The hook
//!   refuses any agent tool call that reaches into the folder (`touches`), and a file without a valid signature, past its
//!   time or longer-lived than `LIFETIME_MS` is ignored. Like the rest of the deny list this is a guard against an
//!   agent's mistake, not a security boundary: the agent runs as the same user as the app.
//!
//! On in the personal edition (`ENABLED`, 4 Nov evening: Toby turned them on) now that both review blockers have
//! landed: the island draws each grant's paths and login items in full under its option (`ui::island::object::layout`,
//! the ask card), and only a real pointer click counts (`ui::island::click_source`: a mouse-down and mouse-up from the
//! HID system, never an accessibility press, a key, his voice, typed Other or an event another process posted). Since
//! 4 Dec the public edition has them too (Toby, 4 Dec 09:41: the public code "really similar… but without the data"):
//! the feature holds no one's data. Only the transcript prune's grant stays personal (it checks copies in one user's
//! own archive): the public `ask` schema does not offer it (`agent::mcp_contract`) and the public app never starts
//! its watcher.
use serde_json::{json, Value};
use std::{
    io::Write,
    path::{Component, Path, PathBuf},
};

/// Whether clicks grant anything in this build: every edition since 4 Dec (module notes). Kept as the one switch.
pub const ENABLED: bool = true;
fn on() -> bool { ENABLED || cfg!(test) }

/// `heimdall-emergency grants status`: whether this build's clicks grant anything, read-only.
pub fn status() -> &'static str { if ENABLED { "grants: on" } else { "grants: off" } }

/// The grant folder under Heimdall's data folder.
pub const DIR: &str = "approvals/grants";
const KEY: &str = "key";
const USED: &str = "used";
/// How long a click's grant lasts.
pub const LIFETIME_MS: u64 = 30 * 60 * 1000;
/// How long the command that used a scope may run again.
pub const REPEAT_MS: u64 = 2 * 60 * 1000;
/// The most paths, and login items, one option may grant (bug note 2026-11-17T12-10-53: a reviewed clean-up of 40
/// cache folders took ten cards of four). Paths beyond `MAX_LOOSE` must come as batches: siblings in one narrow folder
/// (`batch_folder`), which the card shows once with their names under it (`grant_batch`).
pub const MAX_PATHS: usize = 64;
/// The most paths of one grant that are not in a batch (each drawn whole on the card), and the most batch folders.
pub const MAX_LOOSE: usize = 8;
pub const MAX_FOLDERS: usize = 8;
pub const MAX_LOGIN_ITEMS: usize = 4;

pub const TOUCHES: &str = "Heimdall's deny list: only Heimdall writes the user's grants, from their click on an ask card. Leave \
the approvals/grants folder alone.";
const USED_UP: &str = "Heimdall's deny list: The user's yes for this was already used. Ask them again in your final reply.";

/// One thing a click approves.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
    /// Deleting exactly this path (absolute, normalised).
    Delete(PathBuf),
    /// Removing the login item of exactly this name.
    LoginItem(String),
    /// Making exactly this one new keychain file and filling it (bug note 2026-11-04T23-01-22): `security`
    /// create-keychain, set-keychain-settings, unlock-keychain, import and set-key-partition-list on this file only
    /// (`deny::Ctx::keychain_grant`). Never the login keychain or one that existed before the click (`Ledger::covers`).
    Keychain(PathBuf),
    /// One click on Heimdall's own Quit menu item while a build is staged (review 1110 item 3, `write_quit`): written
    /// by the app itself when Heimdall sends a task `GO INSTALL`, never from a card. Lasts `QUIT_LIFETIME_MS`.
    QuitInstall,
    // ---- night1201 system: launch agents and the transcript prune ----
    /// `launchctl bootout` of exactly this service target, `gui/<uid>/<label>` (bug note 2026-11-30T15-01-46): one
    /// launch agent of the user's own, never a system-wide daemon. Only for the session the card was for
    /// (`Ledger::launch_agents_only_for`).
    Bootout(String),
    /// Deleting exactly this plist right inside `~/Library/LaunchAgents`, beside its `Bootout` (same note).
    LaunchAgentPlist(PathBuf),
    /// One run of `heimdall-emergency prune-transcripts` (bug note 2026-11-30T13-19-30, `prune.rs`): only transcripts
    /// whose archive copy is byte-exact at run time.
    PruneTranscripts,
    /// Turning on the daily prune (`prune::schedule_on`), Toby's to give.
    PruneSchedule,
    // ---- end night1201 system ----
    // ---- night1206 secret ----
    /// One `sudo -S -p '' <command> < <file>` (bug note 2026-12-06T23-47-01): `file` is a live one-use secret file
    /// Heimdall issued for the relay's `ask_secret` (`write_sudo_secret`), `command` the exact command that request
    /// named and the card showed. Only for the relay thread it was issued to (`Ledger::sudo_only_for`).
    SudoSecret { file: PathBuf, command: String },
    // ---- end night1206 secret ----
    // ---- night1213 grant-tcc ----
    /// One `tccutil reset <service> <bundle id>` (bug note 2026-12-12T19-52-07: Toby clicked "Yes, clear it" to reset
    /// Vella's broken Accessibility entry and the hook still refused it): exactly that service for exactly that one
    /// app, once. Never `All`, never a reset with no bundle id (`TccReset::new`). Only for the session the card was for,
    /// as a launch agent's (review of fa3ed5fb3, `Ledger::launch_agents_only_for`).
    TccReset { service: String, bundle: String },
    // ---- end night1213 grant-tcc ----
}
impl Scope {
    fn key(&self) -> String {
        match self {
            Scope::Delete(p) => format!("delete\n{}", p.display()),
            Scope::LoginItem(n) => format!("login-item\n{n}"),
            Scope::Keychain(p) => format!("keychain\n{}", p.display()),
            Scope::QuitInstall => "quit-install".into(),
            Scope::Bootout(t) => format!("bootout\n{t}"),
            Scope::LaunchAgentPlist(p) => format!("launch-agent-plist\n{}", p.display()),
            Scope::PruneTranscripts => "prune-transcripts".into(),
            Scope::PruneSchedule => "prune-schedule".into(),
            Scope::SudoSecret { file, command } => format!("sudo-secret\n{}\n{command}", file.display()), // night1206 secret
            Scope::TccReset { service, bundle } => format!("tcc-reset\n{service}\n{bundle}"), // night1213 grant-tcc
        }
    }
    /// A launch agent's scopes and a privacy reset's (review of fa3ed5fb3), which hold only for the grant's session.
    fn bound_to_thread(&self) -> bool { matches!(self, Scope::Bootout(_) | Scope::LaunchAgentPlist(_) | Scope::TccReset { .. }) }
}

/// Home folders a grant never deletes whole (their contents, by exact path, it may).
const HOME_FOLDERS: [&str; 14] = ["library", "documents", "desktop", "downloads", "pictures", "music", "movies", "applications", "public", "vault", ".ssh", ".gnupg", ".claude", ".codex"];
/// Top-level folders a grant never reaches into.
const SYSTEM: [&str; 10] = ["/system", "/usr", "/bin", "/sbin", "/private", "/etc", "/var", "/dev", "/opt", "/library/keychains"];
/// Top-level folders whose first two levels a grant never deletes whole (`/Volumes/<disk>`, `/Library/Application Support`).
const SHALLOW: [&str; 3] = ["/users", "/volumes", "/library"];

/// A character the card could not show for what it is (review 4 Nov evening): a control character, any space but the
/// plain one (tab, no-break, thin), a zero-width or joining mark, a direction override, a soft hyphen or a byte-order
/// mark. A path or login item holding one is refused, so every character Toby reads is the one the hook matches.
pub fn hidden_char(c: char) -> bool {
    (c.is_control()) || (c.is_whitespace() && c != ' ')
        || matches!(c, '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{115F}' | '\u{1160}' | '\u{17B4}' | '\u{17B5}' | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{3164}' | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}' | '\u{FFA0}' | '\u{FFF0}'..='\u{FFFB}' | '\u{E0000}'..='\u{E0FFF}')
}

/// A path as the case-insensitive file system sees it, for comparing.
fn folded(p: &Path) -> String { p.to_string_lossy().to_lowercase() }
/// Whether `a` is `b` or inside it (folded strings).
fn within(a: &str, b: &str) -> bool { a == b || a.strip_prefix(b).is_some_and(|r| r.starts_with('/')) || b == "/" }

/// A path Toby may approve deleting, as the grant keeps it: absolute (`~/` is the user's home), exact (no wildcard,
/// variable, `.` or `..`) and narrow. Never the root or a top-level folder, the first two levels of `/Users`,
/// `/Volumes` or `/Library`, another user's home or `/Users/Shared`, his home, one of its main folders or a
/// `~/Library` folder itself, the Vault or a folder right inside it, the Keychains or the system. Compared without case,
/// as APFS does.
pub fn grant_path(raw: &str, user: &Path, vault: &Path) -> Result<PathBuf, String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.chars().count() > 1024 { return Err("grant.delete: each path is 1 to 1024 characters".into()); }
    if raw.contains(['*', '?', '[', ']', '{', '}', '$', '`', '\n', '\0', '\\']) {
        return Err(format!("grant.delete: {raw:?} must be one exact path, with no wildcard, variable or backslash"));
    }
    if raw.chars().any(hidden_char) {
        return Err(format!("grant.delete: {raw:?} holds a character the card cannot show (a tab, an invisible or direction mark)"));
    }
    let path = if let Some(rest) = raw.strip_prefix("~/") { user.join(rest) } else if raw.starts_with('/') { PathBuf::from(raw) } else {
        return Err(format!("grant.delete: {raw:?} must be absolute (or start with ~/)"));
    };
    if path.components().any(|c| matches!(c, Component::CurDir | Component::ParentDir)) {
        return Err(format!("grant.delete: {raw:?} must not contain . or .."));
    }
    let path: PathBuf = path.components().collect();
    if let Some(e) = launch_agent(raw, &path, user) { return Err(e); }
    let (p, home, vault) = (folded(&path), folded(user), folded(vault));
    let depth = path.components().count() - 1;
    let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let parent = path.parent().map(folded).unwrap_or_default();
    let broad = depth < 2
        || within(&home, &p) || within(&vault, &p)
        || (within(&p, &vault) && depth <= vault.matches('/').count() + 1)
        || (parent == home && HOME_FOLDERS.contains(&name.as_str()))
        || parent == format!("{home}/library")
        || within(&p, &format!("{home}/library/keychains"))
        || SYSTEM.iter().any(|s| within(&p, s))
        || SHALLOW.iter().any(|s| within(&p, s) && depth <= 2)
        || (within(&p, "/users") && !within(&p, &home));
    if broad { return Err(format!("grant.delete: {raw:?} is too broad to delete whole; name the folders inside it")); }
    Ok(path)
}

// ---- Launch agents cannot be granted (bug note 2026-11-10T16-13-07) ----
/// The folders whose files no click can grant deleting: the deny list refuses every change in ~/Library/LaunchAgents,
/// /Library/LaunchAgents and /Library/LaunchDaemons as a system change (`deny.rs`, `system_path`), and a grant covers only deletes, so a card
/// offering one asked for a click that could not be honoured (10 Nov: two plists in ~/Library/LaunchAgents refused
/// after Toby clicked "Delete them"). Refused up front instead, in plain words. No deletion rule is loosened.
const LAUNCH_FOLDERS: [&str; 2] = ["/library/launchagents", "/library/launchdaemons"];
pub const LAUNCH_AGENT: &str = "is a launch agent's plist (a program macOS starts at login), and deleting it cannot be granted through grant.delete. To remove one of the user's own launch agents, use grant.launchAgent {label, plist} instead: their click then allows exactly launchctl bootout gui/<uid>/<label> and rm of that plist, once each (night1201, bug note 2026-11-30T15-01-46). Launch daemons and /Library/LaunchAgents are never granted";
fn launch_agent(raw: &str, path: &Path, user: &Path) -> Option<String> {
    // The same roots the deny list protects, compared without case as APFS does.
    let p = folded(path);
    let mine = format!("{}/library/launchagents", folded(user));
    (within(&p, &mine) || LAUNCH_FOLDERS.iter().any(|r| within(&p, r))).then(|| format!("grant.delete: {raw:?} {LAUNCH_AGENT}"))
}
// ---- end launch agents ----

// ---- night1201 system: a launch agent's grant (bug note 2026-11-30T15-01-46) ----
/// Toby clicked "Remove it" on a card about Agon's idle Ghidra launch agent (30 Nov 15:03), and the deny list still
/// refused the `launchctl bootout`: no grant could name a launch agent. Now one can, exactly: one of the user's own
/// launch agents, by its label and its plist right inside `~/Library/LaunchAgents`. His click allows `launchctl bootout
/// gui/<uid>/<label>` and `rm` of that plist, once each, for the session the card was for. Never `/Library/LaunchAgents`
/// or a launch daemon (system-wide), never another domain (`system/`, `user/`), never `load`, `enable` or a write.
/// A label as launchd keeps it: 1 to 255 letters, digits, `.`, `-` or `_`, not starting with `.` or `-`.
pub fn grant_label(raw: &str) -> Result<String, String> {
    let label = raw.trim();
    let ok = !label.is_empty() && label.len() <= 255 && !label.starts_with(['.', '-'])
        && label.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if !ok { return Err(format!("grant.launchAgent.label: {raw:?} must be the agent's label (letters, digits, . - _), as launchctl list shows it")); }
    Ok(label.to_owned())
}
/// The plist of one of the user's own launch agents: an exact path (`~/` is the home folder) right inside
/// `~/Library/LaunchAgents`, a plain name ending in `.plist`, with no symlinked folder on the way.
pub fn grant_launch_plist(raw: &str, user: &Path) -> Result<PathBuf, String> {
    let shown = raw.trim();
    let bad = |why: &str| Err(format!("grant.launchAgent.plist: {shown:?} {why}"));
    if shown.is_empty() || shown.chars().count() > 1024 || shown.chars().any(hidden_char) || shown.contains(['*', '?', '[', ']', '{', '}', '$', '`', '\\', '"', '\'']) {
        return bad("must be one exact path, with no wildcard, variable, quote or hidden character");
    }
    let path = if let Some(rest) = shown.strip_prefix("~/") { user.join(rest) } else if shown.starts_with('/') { PathBuf::from(shown) } else {
        return bad("must be absolute (or start with ~/)");
    };
    if path.components().any(|c| matches!(c, Component::CurDir | Component::ParentDir)) || shown.contains("//") || shown.ends_with('/') {
        return bad("must not contain . , .. or //");
    }
    let path: PathBuf = path.components().collect();
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let parent = path.parent().map(Path::to_path_buf).unwrap_or_default();
    if folded(&parent) != folded(&user.join("Library/LaunchAgents")) {
        return bad("must lie right inside ~/Library/LaunchAgents (the user's own launch agents; never /Library or a launch daemon)");
    }
    if name.len() <= ".plist".len() || !name.to_lowercase().ends_with(".plist") || name.starts_with('.') {
        return bad("must name one .plist file");
    }
    // The folder itself must be the real one (a link from it could point anywhere).
    if std::fs::canonicalize(&parent).is_ok_and(|real| folded(&real) != folded(&parent)) { return bad("has a symlinked folder on the way"); }
    Ok(path)
}
// ---- night1213 grant-tcc ----
/// One app's entry under one privacy service, as a grant names it (bug note 2026-12-12T19-52-07). His click allows
/// exactly `tccutil reset <service> <bundle>`, once, within `LIFETIME_MS`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TccReset { pub service: String, pub bundle: String }
impl TccReset {
    /// The service is one TCC service name as `tccutil` takes it (`Accessibility`, `Microphone`, `ScreenCapture`):
    /// letters only, never `All`. The bundle id is one app's (`dev.vella.dictation`): letters, digits, `.` and `-`,
    /// at least two parts, no empty part. A reset with no bundle id would clear the service for every app.
    pub fn new(service: &str, bundle: &str) -> Result<TccReset, String> {
        let (service, bundle) = (service.trim(), bundle.trim());
        if service.is_empty() || service.len() > 64 || !service.chars().all(|c| c.is_ascii_alphabetic()) {
            return Err(format!("grant.tccReset.service: {service:?} must be one privacy service as tccutil names it, such as Accessibility, Microphone or ScreenCapture"));
        }
        if service.eq_ignore_ascii_case("all") {
            return Err("grant.tccReset.service: never All; name the one service to reset".into());
        }
        let parts: Vec<&str> = bundle.split('.').collect();
        if bundle.len() > 255 || parts.len() < 2 || parts.iter().any(|p| p.is_empty() || !p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')) {
            return Err(format!("grant.tccReset.bundle: {bundle:?} must be one app's bundle id, such as dev.vella.dictation (a reset with no bundle id clears every app's entry and is never granted)"));
        }
        Ok(TccReset { service: service.to_owned(), bundle: bundle.to_owned() })
    }
    pub fn scope(&self) -> Scope { Scope::TccReset { service: self.service.clone(), bundle: self.bundle.clone() } }
}
// ---- end night1213 grant-tcc ----

/// One launch agent a grant removes: its bootout target `gui/<uid>/<label>` and its plist.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchAgent { pub label: String, pub plist: PathBuf }
impl LaunchAgent {
    /// Checks both as the card shows them.
    pub fn new(label: &str, plist: &str, user: &Path) -> Result<LaunchAgent, String> {
        Ok(LaunchAgent { label: grant_label(label)?, plist: grant_launch_plist(plist, user)? })
    }
    /// What `launchctl bootout` names for it in the GUI domain of `uid`.
    pub fn target(&self, uid: u32) -> String { format!("gui/{uid}/{}", self.label) }
}
/// The user id the app and its agents run as: the owner of the home folder (the grant's `gui/<uid>` domain).
pub fn user_uid(user: &Path) -> Option<u32> {
    std::fs::metadata(user).ok().map(|m| std::os::unix::fs::MetadataExt::uid(&m))
}
// ---- end night1201 system ----

/// A folder whose children one grant may delete as a batch, shown once on the card above their names: exact, as
/// `grant_path` reads a path, and narrow. Never the root, a top-level folder or the first two levels of `/Users`,
/// `/Volumes` or `/Library`, the user's home or a folder above it, the Vault, a folder above it or right inside it
/// (`~/Workspace/Projects`), nor a folder whose
/// children a grant may not delete (`~/Library`, the Keychains, the system): every child must pass `grant_path`.
pub fn batch_folder(raw: &str, user: &Path, vault: &Path) -> Result<PathBuf, String> {
    let shown = raw.trim();
    let probe = format!("{}/probe", shown.trim_end_matches('/'));
    let broad = || Err(format!("grant.folder: {shown:?} is too broad to hold a batch; name the folder right above the paths"));
    // Its own spelling first (no wildcard, variable, . or ..), as a delete path's.
    let child = grant_path(&probe, user, vault).map_err(|e| if e.contains("too broad") { format!("grant.folder: {shown:?} is too broad to hold a batch; name the folder right above the paths") } else { e.replace("grant.delete", "grant.folder") })?;
    let folder = child.parent().map(Path::to_path_buf).unwrap_or_default();
    let (f, home, v) = (folded(&folder), folded(user), folded(vault));
    let depth = folder.components().count().saturating_sub(1);
    // Never the Vault nor a folder right inside it (`~/Workspace/Projects`): one click would delete many projects (review
    // 18 Nov). A project's own folders may still hold a batch.
    let in_vault_top = within(&f, &v) && depth <= v.matches('/').count() + 1;
    if depth < 2 || within(&home, &f) || within(&v, &f) || in_vault_top || SHALLOW.iter().any(|s| within(&f, s) && depth <= 2) { return broad(); }
    Ok(folder)
}

/// One grant's delete paths as the card shows them (bug note 2026-11-17T12-10-53): batches of two or more siblings in
/// a narrow folder (`batch_folder`), each folder once with its children's names, and the rest whole (`loose`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Batch {
    /// Every path, exact and normalised, in the order given.
    pub paths: Vec<PathBuf>,
    /// Each batch folder with the names of its children in the grant, in the order first given.
    pub folders: Vec<(PathBuf, Vec<String>)>,
    /// Paths drawn whole: alone in their folder, or in one too broad to show as a batch.
    pub loose: Vec<PathBuf>,
}

/// Checks and groups one grant's delete paths. `folder`, when given, is the one folder every path must lie right
/// inside (`batch_folder`); a path may then be just a name in it. Without it, siblings in a narrow folder still form a
/// batch. At most `MAX_PATHS` paths, `MAX_LOOSE` of them outside a batch and `MAX_FOLDERS` batch folders, each named
/// once. The grant still covers exactly these paths: the folder is only how the card shows them.
pub fn grant_batch(folder: Option<&str>, delete: &[String], user: &Path, vault: &Path) -> Result<Batch, String> {
    let folder = folder.map(|f| batch_folder(f, user, vault)).transpose()?;
    if delete.len() > MAX_PATHS { return Err(format!("grant.delete: at most {MAX_PATHS} paths")); }
    let mut paths = Vec::with_capacity(delete.len());
    for raw in delete {
        let raw = raw.trim();
        let path = match &folder {
            // A name (or a short path) inside the folder: one literal component, never `.`, `..` or a wildcard.
            Some(f) if !raw.starts_with('/') && !raw.starts_with("~/") => {
                if raw.is_empty() || raw.contains('/') || raw == "." || raw == ".." {
                    return Err(format!("grant.delete: {raw:?} must be a name right inside grant.folder, or an exact path"));
                }
                grant_path(&format!("{}/{raw}", f.display()), user, vault)?
            }
            _ => grant_path(raw, user, vault)?,
        };
        if let Some(f) = &folder {
            if path.parent().map(folded) != Some(folded(f)) {
                return Err(format!("grant.delete: {raw:?} is not right inside grant.folder {}; one batch is one folder's children", f.display()));
            }
        }
        if paths.iter().any(|p: &PathBuf| folded(p) == folded(&path)) { return Err(format!("grant.delete: {raw:?} is named twice")); }
        paths.push(path);
    }
    let mut folders: Vec<(PathBuf, Vec<String>)> = vec![];
    let mut loose = vec![];
    for p in &paths {
        let parent = p.parent().map(Path::to_path_buf).unwrap_or_default();
        let siblings = paths.iter().filter(|q| q.parent().map(folded) == Some(folded(&parent))).count();
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let narrow = || batch_folder(&parent.display().to_string(), user, vault).is_ok();
        if folder.is_some() || (siblings >= 2 && narrow()) {
            match folders.iter_mut().find(|(f, _)| folded(f) == folded(&parent)) {
                Some((_, names)) => names.push(name),
                None => folders.push((parent, vec![name])),
            }
        } else {
            loose.push(p.clone());
        }
    }
    if loose.len() > MAX_LOOSE {
        return Err(format!("grant.delete: at most {MAX_LOOSE} paths outside a batch (these are {}); put many paths in one folder's batch: grant.folder with the names inside it", loose.len()));
    }
    if folders.len() > MAX_FOLDERS { return Err(format!("grant.delete: at most {MAX_FOLDERS} batch folders (these are {})", folders.len())); }
    Ok(Batch { paths, folders, loose })
}

/// A login item's name as a grant keeps it: 1 to 128 characters, no quote, backslash or new line.
pub fn grant_login_item(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > 128 || name.contains(['"', '\\', '\n', '\r']) || name.chars().any(hidden_char) {
        return Err(format!("grant.loginItem: {raw:?} must be the item's name, 1 to 128 characters, with no quotes"));
    }
    Ok(name.to_owned())
}

/// A new keychain file Toby may approve making (bug note 2026-11-04T23-01-22), as the grant keeps it: absolute (`~/`
/// is the user's home), exact, a plain file name of letters, digits, `.`, `_` or `-` ending in `.keychain-db`, right
/// inside `~/Library/Keychains` or inside a Vault project (two folders deep), with no symlinked folder on the way.
/// Never the login keychain, the System or metadata ones, and never a file that already exists (`exists` says
/// whether one does; the app checks at the click, the hook again at each use through the file's birth time).
pub fn grant_keychain(raw: &str, user: &Path, vault: &Path) -> Result<PathBuf, String> {
    let raw = raw.trim();
    let bad = |why: &str| Err(format!("grant.keychain: {raw:?} {why}"));
    if raw.is_empty() || raw.chars().count() > 1024 { return bad("must be 1 to 1024 characters"); }
    if raw.chars().any(hidden_char) || raw.contains(['*', '?', '[', ']', '{', '}', '$', '`', '\\', '"', '\'']) {
        return bad("must be one exact path, with no wildcard, variable, quote or hidden character");
    }
    let path = if let Some(rest) = raw.strip_prefix("~/") { user.join(rest) } else if raw.starts_with('/') { PathBuf::from(raw) } else {
        return bad("must be absolute (or start with ~/)");
    };
    if path.components().any(|c| matches!(c, Component::CurDir | Component::ParentDir)) || raw.contains("//") || raw.contains("/./") || raw.ends_with('/') || raw.ends_with("/.") {
        return bad("must not contain . , .. or //");
    }
    let path: PathBuf = path.components().collect();
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let stem = name.strip_suffix(".keychain-db").unwrap_or("");
    if stem.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) || stem.starts_with('.') {
        return bad("must name one new file ending in .keychain-db (letters, digits, . _ -)");
    }
    let lower = stem.to_lowercase();
    if ["login", "system", "metadata", "systemrootcertificates", "apsd", "ocspcache", "crlcache"].iter().any(|n| lower == *n || lower.starts_with(&format!("{n}.")) || lower.starts_with(&format!("{n}-")) || lower.starts_with(&format!("{n}_"))) {
        return bad("is the login, System or another of macOS's own keychains");
    }
    let parent = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let (fp, fv) = (folded(&parent), folded(vault));
    let in_keychains = fp == folded(&user.join("Library/Keychains"));
    let in_project = fp.strip_prefix(&fv).is_some_and(|r| r.starts_with("/projects/") && r.matches('/').count() >= 2);
    if !in_keychains && !in_project { return bad("must be right inside ~/Library/Keychains or inside a Vault project"); }
    if !in_keychains && within(&fp, &folded(&user.join("Library/Keychains"))) { return bad("must be right inside ~/Library/Keychains"); }
    if std::fs::canonicalize(&parent).is_ok_and(|real| real != parent) { return bad("has a symlinked folder on the way"); }
    Ok(path)
}

// --- Quit grant for an install (review 1110 item 3) ---
/// How long Heimdall's `GO INSTALL` lets the install click Quit (once).
pub const QUIT_LIFETIME_MS: u64 = 15 * 60 * 1000;
/// Whether a message Heimdall sends a task is its install go-ahead: it starts with `GO INSTALL` (after the mark
/// `t3::workers::from_heimdall` puts in front, which the caller strips).
pub fn go_install(message: &str) -> bool {
    message.trim_start().starts_with("GO INSTALL")
}
/// Writes the quit grant for Heimdall's `GO INSTALL` to `thread` (the app only, as it sends the message): one click on
/// its own Quit menu item, within `QUIT_LIFETIME_MS`, while a build is staged (`deny::Ctx::installing`). Before this,
/// anything that made the stage file unlocked the click, for as long as the file stayed (review 1110 item 3). Refused
/// while grants are switched off (`ENABLED`): then the gate never lets the click through.
pub fn write_quit(data: &Path, thread: &str, now_ms: u64) -> Result<PathBuf, String> {
    if !on() { return Err("grants are switched off in this build (heimdall_emergency::grants::ENABLED)".into()); }
    let card = format!("go-install:{}", quit_thread(thread));
    let option = "GO INSTALL";
    let scopes = [Scope::QuitInstall];
    let dir = data.join(DIR);
    private_dir(&dir)?;
    prune_old(&dir, now_ms);
    let key = key(&dir, true)?;
    let expires_ms = now_ms + QUIT_LIFETIME_MS;
    let mac = hex(&hmac(&key, signed_text(&card, option, now_ms, expires_ms, &scopes).as_bytes()));
    let id = hex(&sha(format!("{card}\n{option}\n{now_ms}").as_bytes())[..12]);
    let body = json!({"card": card, "option": option, "clickedMs": now_ms, "expiresMs": expires_ms, "quitInstall": true, "mac": mac});
    let path = dir.join(format!("{id}.json"));
    write_private(&dir, &path, (serde_json::to_string_pretty(&body).map_err(|e| e.to_string())? + "\n").as_bytes())?;
    Ok(path)
}
/// A T3 thread id as a quit grant records it (and as the hook compares the caller's): no control characters, at most
/// 1024 of them (a `delegate_task` child's id nests its parents' and runs past 200).
pub fn quit_thread(thread: &str) -> String {
    thread.trim().chars().filter(|c| !c.is_control()).take(1024).collect()
}
// --- end quit grant ---

// ---- night1206 secret: sudo with a secret Heimdall issued (bug note 2026-12-06T23-47-01) ----
/// How long a sudo grant for an issued secret lasts: the secret file's own lifetime (`app::secret_ask::LIFETIME`).
pub const SUDO_LIFETIME_MS: u64 = 10 * 60 * 1000;
/// Writes the grant that lets the relay thread `thread` run exactly `sudo -S -p '' <command> < <file>` once (the app
/// only, when it issues the one-use secret file `file` for an `ask_secret` that named `command`). Lasts until
/// `expires_ms` (at most `SUDO_LIFETIME_MS`), and the hook also needs the file still there (`live_secret`): read once,
/// it is gone, and so is the grant.
pub fn write_sudo_secret(data: &Path, card: &str, file: &Path, command: &str, thread: &str, now_ms: u64, expires_ms: u64) -> Result<PathBuf, String> {
    if !on() { return Err("grants are switched off in this build (heimdall_emergency::grants::ENABLED)".into()); }
    let command = command.trim();
    if !crate::deny::sudo_command_ok(command) { return Err(format!("sudo grant: {command:?} is not one plain command (an absolute program path such as /usr/bin/powermetrics, then letters, digits, spaces and . / : = , + @ % _ - only)")); }
    let raw = file.display().to_string();
    if !crate::deny::secret_path_ok(&raw) { return Err(format!("sudo grant: {raw:?} is not a plain absolute path")); }
    let thread = quit_thread(thread);
    if thread.is_empty() { return Err("sudo grant: no relay thread to bind it to".into()); }
    if expires_ms <= now_ms || expires_ms - now_ms > SUDO_LIFETIME_MS { return Err("sudo grant: its lifetime is at most ten minutes".into()); }
    let scopes = [Scope::SudoSecret { file: file.to_path_buf(), command: command.to_owned() }];
    let option = "sudo";
    let dir = data.join(DIR);
    private_dir(&dir)?;
    prune_old(&dir, now_ms);
    let key = key(&dir, true)?;
    let mac = hex(&hmac(&key, signed_text_for(card, option, now_ms, expires_ms, &scopes, Some(&thread)).as_bytes()));
    let id = hex(&sha(format!("{card}\n{option}\n{now_ms}").as_bytes())[..12]);
    let body = json!({"card": card, "option": option, "clickedMs": now_ms, "expiresMs": expires_ms,
        "sudoSecret": {"file": raw, "command": command, "thread": thread}, "mac": mac});
    let path = dir.join(format!("{id}.json"));
    write_private(&dir, &path, (serde_json::to_string_pretty(&body).map_err(|e| e.to_string())? + "\n").as_bytes())?;
    Ok(path)
}
/// A secret file Heimdall issued that is still there to read: a pipe or plain file (never a link), one link, owned by
/// `uid`, readable by its owner alone, in a folder only its owner may enter.
fn live_secret(path: &Path, uid: Option<u32>) -> bool {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let Ok(m) = std::fs::symlink_metadata(path) else { return false };
    let folder_private = path.parent().and_then(|p| std::fs::symlink_metadata(p).ok()).is_some_and(|d| d.is_dir() && d.mode() & 0o077 == 0 && Some(d.uid()) == uid);
    (m.file_type().is_fifo() || m.file_type().is_file()) && m.nlink() == 1 && m.mode() & 0o077 == 0 && Some(m.uid()) == uid && folder_private
}
// ---- end night1206 secret ----

/// What one clicked option granted.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Grant {
    card: String,
    clicked_ms: u64,
    /// Its signature: what its use marks are keyed by, so a renamed or copied file is the same grant.
    mac: String,
    scopes: Vec<Scope>,
    /// The T3 thread a launch agent's scopes are for (night1201 system).
    thread: Option<String>,
}

fn signed_text(card: &str, option: &str, clicked_ms: u64, expires_ms: u64, scopes: &[Scope]) -> String {
    signed_text_for(card, option, clicked_ms, expires_ms, scopes, None)
}
/// The signed text, with the session a launch agent's grant is for (night1201 system) after the scopes, so a grant
/// moved to another thread by hand no longer reads back. Without one it is the text grants have always had.
fn signed_text_for(card: &str, option: &str, clicked_ms: u64, expires_ms: u64, scopes: &[Scope], thread: Option<&str>) -> String {
    let mut text = format!("heimdall-grant-v2\n{card}\n{option}\n{clicked_ms}\n{expires_ms}\n");
    for s in scopes { text.push_str(&s.key()); text.push('\0'); }
    if let Some(t) = thread { text.push_str(&format!("thread\n{t}\0")); }
    text
}

/// Writes the grant for Toby's click on option `label` of question `question` on ask card `card` (the app only).
/// Returns the grant's file. Paths and names are checked again here. Old grants and marks are pruned. Refused while
/// grants are switched off (`ENABLED`).
#[allow(clippy::too_many_arguments)]
pub fn write(data: &Path, user: &Path, vault: &Path, card: &str, question: &str, label: &str, delete: &[String], login_items: &[String], now_ms: u64) -> Result<PathBuf, String> {
    write_with(data, user, vault, card, question, label, delete, login_items, None, now_ms)
}

/// `write`, with one new keychain file as well (bug note 2026-11-04T23-01-22, `Scope::Keychain`). A keychain file
/// that already exists is refused: the grant is only for one Toby's click lets an agent make.
#[allow(clippy::too_many_arguments)]
pub fn write_with(data: &Path, user: &Path, vault: &Path, card: &str, question: &str, label: &str, delete: &[String], login_items: &[String], keychain: Option<&str>, now_ms: u64) -> Result<PathBuf, String> {
    write_grant(data, user, vault, card, question, label, &Extra { delete, login_items, keychain, ..Default::default() }, now_ms)
}

// ---- night1201 system ----
/// Everything one clicked option may grant (`write_grant`).
#[derive(Default)]
pub struct Extra<'a> {
    pub delete: &'a [String],
    pub login_items: &'a [String],
    pub keychain: Option<&'a str>,
    /// One launch agent of the user's own, as (label, plist) (bug note 2026-11-30T15-01-46).
    pub launch_agent: Option<(&'a str, &'a str)>,
    /// The T3 thread the card was for: a launch agent's scopes and a privacy reset's hold only there and in its
    /// `delegate_task` children (`Ledger::launch_agents_only_for`). Required with either.
    pub thread: Option<&'a str>,
    /// The user id whose GUI domain the bootout names (`user_uid`).
    pub uid: Option<u32>,
    /// One prune of archived transcripts (`prune.rs`), and whether the click also turns on the daily prune.
    pub prune: bool,
    pub prune_daily: bool,
    /// One app's entry under one privacy service to reset, as (service, bundle id) (night1213 grant-tcc).
    pub tcc_reset: Option<(&'a str, &'a str)>,
}
// ---- end night1201 system ----

/// Writes the grant for Toby's click (the app only): every scope `extra` names, checked again here.
#[allow(clippy::too_many_arguments)]
pub fn write_grant(data: &Path, user: &Path, vault: &Path, card: &str, question: &str, label: &str, extra: &Extra, now_ms: u64) -> Result<PathBuf, String> {
    let Extra { delete, login_items, keychain, launch_agent, thread, uid, prune, prune_daily, tcc_reset } = *extra;
    if !on() { return Err("grants are switched off in this build (heimdall_emergency::grants::ENABLED)".into()); }
    let option = format!("{question}\n{label}");
    let option = option.as_str();
    if delete.is_empty() && login_items.is_empty() && keychain.is_none() && launch_agent.is_none() && !prune && !prune_daily && tcc_reset.is_none() {
        return Err("a grant names a path, a login item, a new keychain, a launch agent, the transcript prune or one app's privacy reset".into());
    }
    if delete.len() > MAX_PATHS || login_items.len() > MAX_LOGIN_ITEMS { return Err(format!("a grant names at most {MAX_PATHS} paths and {MAX_LOGIN_ITEMS} login items")); }
    let mut scopes = Vec::new();
    // Checked again as the card showed them (bug note 2026-11-17T12-10-53): at most `MAX_LOOSE` outside a batch.
    for p in grant_batch(None, delete, user, vault)?.paths { scopes.push(Scope::Delete(p)); }
    for n in login_items { scopes.push(Scope::LoginItem(grant_login_item(n)?)); }
    if let Some(k) = keychain {
        let path = grant_keychain(k, user, vault)?;
        if std::fs::symlink_metadata(&path).is_ok() { return Err(format!("grant.keychain: {} already exists; a grant makes only a new keychain", path.display())); }
        scopes.push(Scope::Keychain(path));
    }
    // ---- night1201 system ----
    let thread = thread.map(quit_thread).filter(|t| !t.is_empty());
    let mut agent_json = Value::Null;
    if let Some((l, p)) = launch_agent {
        let agent = LaunchAgent::new(l, p, user)?;
        let uid = uid.or_else(|| user_uid(user)).ok_or("grant.launchAgent: the user's id is unknown")?;
        let Some(t) = &thread else { return Err("grant.launchAgent: the card names no session it is for".into()) };
        scopes.push(Scope::Bootout(agent.target(uid)));
        scopes.push(Scope::LaunchAgentPlist(agent.plist.clone()));
        agent_json = json!({"label": agent.label, "plist": agent.plist.display().to_string(), "target": agent.target(uid), "thread": t});
    }
    if prune || prune_daily { scopes.push(Scope::PruneTranscripts); }
    if prune_daily { scopes.push(Scope::PruneSchedule); }
    // night1213 grant-tcc: signed after the prune, as `read` rebuilds them.
    let tcc = tcc_reset.map(|(s, b)| TccReset::new(s, b)).transpose()?;
    if let Some(t) = &tcc { scopes.push(t.scope()); }
    // Review of fa3ed5fb3: a privacy reset holds only for the session the card was for, as a launch agent's.
    if tcc.is_some() && thread.is_none() { return Err("grant.tccReset: the card names no session it is for".into()); }
    let bound = if launch_agent.is_some() || tcc.is_some() { thread.clone() } else { None };
    // ---- end night1201 system ----
    let dir = data.join(DIR);
    private_dir(&dir)?;
    prune_old(&dir, now_ms);
    let key = key(&dir, true)?;
    let expires_ms = now_ms + LIFETIME_MS;
    let mac = hex(&hmac(&key, signed_text_for(card, option, now_ms, expires_ms, &scopes, bound.as_deref()).as_bytes()));
    let id = hex(&sha(format!("{card}\n{option}\n{now_ms}").as_bytes())[..12]);
    let mut body = json!({
        "card": card, "option": option, "clickedMs": now_ms, "expiresMs": expires_ms,
        "delete": scopes.iter().filter_map(|s| match s { Scope::Delete(p) => Some(p.display().to_string()), _ => None }).collect::<Vec<_>>(),
        "loginItems": scopes.iter().filter_map(|s| match s { Scope::LoginItem(n) => Some(n.clone()), _ => None }).collect::<Vec<_>>(),
        "keychain": scopes.iter().filter_map(|s| match s { Scope::Keychain(p) => Some(p.display().to_string()), _ => None }).collect::<Vec<_>>(),
        "mac": mac,
    });
    // ---- night1201 system ----
    if !agent_json.is_null() { body["launchAgent"] = agent_json; }
    if prune || prune_daily { body["pruneTranscripts"] = json!(if prune_daily { "daily" } else { "once" }); }
    // ---- end night1201 system ----
    if let Some(t) = &tcc { body["tccReset"] = json!({"service": t.service, "bundle": t.bundle, "thread": bound}); } // night1213 grant-tcc
    let path = dir.join(format!("{id}.json"));
    write_private(&dir, &path, (serde_json::to_string_pretty(&body).map_err(|e| e.to_string())? + "\n").as_bytes())?;
    Ok(path)
}

/// The grants that hold now, read for one command: `what` is the tool call as text, so a repeat is recognised.
pub struct Ledger { dir: PathBuf, grants: Vec<Grant>, digest: String, now_ms: u64 }
impl Ledger {
    pub fn load(data: &Path, what: &str, now_ms: u64) -> Ledger {
        let dir = data.join(DIR);
        let grants = match key(&dir, false).ok().filter(|_| on()) {
            Some(key) => read(&dir, &key, now_ms),
            None => vec![],
        };
        Ledger { dir, grants, digest: hex(&sha(what.as_bytes())), now_ms }
    }
    /// Whether some grant holds `scope` and it is still free for this command. A keychain is free for the grant's whole
    /// lifetime (making and filling it takes several commands) while its file does not exist yet, or exists as a plain
    /// file (never a symlink) born after the click: so never the login keychain or any keychain made before it.
    pub fn covers(&self, scope: &Scope) -> bool {
        self.grants.iter().any(|g| g.scopes.contains(scope) && match scope {
            Scope::Keychain(p) => new_since(p, g.clicked_ms),
            // ---- night1206 secret ---- the file must still be there, unread: one use, then no grant.
            Scope::SudoSecret { file, .. } => live_secret(file, self.owner()) && self.free(g, scope),
            _ => self.free(g, scope),
        })
    }
    fn mark(&self, g: &Grant, scope: &Scope) -> PathBuf {
        self.dir.join(USED).join(hex(&sha(format!("{}\n{}", g.mac, scope.key()).as_bytes())[..16]))
    }
    /// Unused, or used by this same command within `REPEAT_MS`.
    fn free(&self, g: &Grant, scope: &Scope) -> bool {
        match std::fs::read_to_string(self.mark(g, scope)) {
            Err(_) => true,
            Ok(text) => {
                let mut parts = text.split_whitespace();
                let at: u64 = parts.next().and_then(|t| t.parse().ok()).unwrap_or(0);
                parts.next() == Some(self.digest.as_str()) && self.now_ms.saturating_sub(at) <= REPEAT_MS
            }
        }
    }
    /// Uses each scope (one grant each), atomically per scope. Returns the cards they came from, or why not.
    pub fn consume(&self, scopes: &[Scope]) -> Result<Vec<String>, String> {
        use std::os::unix::fs::OpenOptionsExt;
        let used = self.dir.join(USED);
        private_dir(&used)?;
        let mut cards = Vec::new();
        'scope: for scope in scopes {
            if let Scope::Keychain(_) = scope {
                match self.grants.iter().find(|g| g.scopes.contains(scope) && self.covers(scope)) {
                    Some(g) => { if !cards.contains(&g.card) { cards.push(g.card.clone()); } continue 'scope; }
                    None => return Err(USED_UP.into()),
                }
            }
            for g in self.grants.iter().filter(|g| g.scopes.contains(scope)) {
                let mark = self.mark(g, scope);
                match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&mark) {
                    Ok(mut f) => { let _ = writeln!(f, "{} {}", self.now_ms, self.digest); }
                    Err(_) if self.free(g, scope) => {}
                    Err(_) => continue,
                }
                if !cards.contains(&g.card) { cards.push(g.card.clone()); }
                continue 'scope;
            }
            return Err(USED_UP.into());
        }
        Ok(cards)
    }
    pub fn is_empty(&self) -> bool { self.grants.is_empty() }
    // ---- night1206 secret ----
    /// The user who owns Heimdall's data folder (the grant folder's owner): a secret file must be theirs.
    fn owner(&self) -> Option<u32> {
        use std::os::unix::fs::MetadataExt;
        self.dir.ancestors().find_map(|d| std::fs::metadata(d).ok()).map(|m| m.uid())
    }
    /// Keeps a sudo grant only for the relay thread its secret was issued to, exactly (not its `delegate_task`
    /// children: the secret was handed to the relay alone). A caller with no thread id finds none.
    pub fn sudo_only_for(&mut self, caller: Option<&str>) {
        let caller = caller.map(quit_thread).filter(|c| !c.is_empty());
        for g in &mut self.grants {
            if g.thread.is_none() || g.thread != caller { g.scopes.retain(|s| !matches!(s, Scope::SudoSecret { .. })); }
        }
        self.grants.retain(|g| !g.scopes.is_empty());
    }
    // ---- end night1206 secret ----
    // ---- night1201 system ----
    /// Keeps a launch agent's scopes, and a privacy reset's (review of fa3ed5fb3: any session could run Toby's granted
    /// `tccutil reset`), only for the session its card was for (bug note 2026-11-30T15-01-46): the caller's
    /// T3 thread (`T3CODE_THREAD_ID`) is the grant's, or a `delegate_task` child of it at any depth
    /// (`approvals::delegate_parent`). A caller with no thread id, or any other thread, finds none.
    pub fn launch_agents_only_for(&mut self, caller: Option<&str>) {
        let caller = caller.map(quit_thread).filter(|c| !c.is_empty());
        for g in &mut self.grants {
            let ours = match (&g.thread, &caller) {
                (Some(t), Some(me)) => {
                    let mut id = Some(me.clone());
                    let mut found = false;
                    for _ in 0..8 {
                        let Some(x) = id.take() else { break };
                        if &x == t { found = true; break; }
                        id = crate::approvals::delegate_parent(&x);
                    }
                    found
                }
                _ => false,
            };
            if !ours { g.scopes.retain(|s| !s.bound_to_thread()); }
        }
        self.grants.retain(|g| !g.scopes.is_empty());
    }
    // ---- end night1201 system ----
    /// Second review 1110, should-fix 1: keeps a quit grant only for the session that received its GO INSTALL.
    /// `received(thread, clicked_ms)` answers for the grant written when Heimdall sent `thread` its GO INSTALL at
    /// `clicked_ms`; any other session finds no quit grant at all (nor its repeat window).
    pub fn quit_only_for(&mut self, received: &dyn Fn(&str, u64) -> bool) {
        for g in &mut self.grants {
            if !g.scopes.contains(&Scope::QuitInstall) { continue; }
            let thread = g.card.strip_prefix("go-install:").unwrap_or("");
            if !received(thread, g.clicked_ms) { g.scopes.retain(|s| *s != Scope::QuitInstall); }
        }
        self.grants.retain(|g| !g.scopes.is_empty());
    }
}

/// Every valid grant in `dir` at `now_ms`: signed with `key`, clicked no later than now (a minute's grace), not expired,
/// and no longer-lived than `LIFETIME_MS`.
fn read(dir: &Path, key: &[u8], now_ms: u64) -> Vec<Grant> {
    let Ok(entries) = std::fs::read_dir(dir) else { return vec![] };
    let mut out = vec![];
    for e in entries.flatten() {
        let path = e.path();
        if path.extension().and_then(|x| x.to_str()) != Some("json") { continue; }
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
        let (Some(card), Some(option), Some(clicked_ms), Some(expires_ms), Some(mac)) =
            (v["card"].as_str(), v["option"].as_str(), v["clickedMs"].as_u64(), v["expiresMs"].as_u64(), v["mac"].as_str()) else { continue };
        let strings = |k: &str| v[k].as_array().into_iter().flatten().filter_map(|s| s.as_str().map(str::to_owned)).collect::<Vec<_>>();
        let mut scopes: Vec<Scope> = strings("delete").into_iter().map(|p| Scope::Delete(PathBuf::from(p))).collect();
        scopes.extend(strings("loginItems").into_iter().map(Scope::LoginItem));
        scopes.extend(strings("keychain").into_iter().map(|p| Scope::Keychain(PathBuf::from(p))));
        let quit = v["quitInstall"] == true;
        if quit { scopes.push(Scope::QuitInstall); }
        // ---- night1201 system ---- in the order `write_grant` signs them.
        let agent = &v["launchAgent"];
        let mut thread = agent["thread"].as_str().map(str::to_owned);
        if let (Some(target), Some(plist)) = (agent["target"].as_str(), agent["plist"].as_str()) {
            scopes.push(Scope::Bootout(target.into()));
            scopes.push(Scope::LaunchAgentPlist(PathBuf::from(plist)));
        }
        match v["pruneTranscripts"].as_str() {
            Some("once") => scopes.push(Scope::PruneTranscripts),
            Some("daily") => { scopes.push(Scope::PruneTranscripts); scopes.push(Scope::PruneSchedule); }
            _ => {}
        }
        // ---- end night1201 system ----
        // night1213 grant-tcc: checked again as written, so a hand-made file never names All or no app.
        let tcc = &v["tccReset"];
        if !tcc.is_null() {
            match TccReset::new(tcc["service"].as_str().unwrap_or(""), tcc["bundle"].as_str().unwrap_or("")) {
                Ok(t) => scopes.push(t.scope()),
                Err(_) => continue,
            }
            // Review of fa3ed5fb3: its session, signed; beside a launch agent, the same one.
            match (tcc["thread"].as_str(), &thread) {
                (Some(t), Some(agent)) if t != agent => continue,
                (Some(t), _) => thread = Some(t.to_owned()),
                (None, _) => {}
            }
        }
        // ---- night1206 secret ----
        let sudo = &v["sudoSecret"];
        let is_sudo = sudo.is_object();
        if let (Some(file), Some(command), Some(t)) = (sudo["file"].as_str(), sudo["command"].as_str(), sudo["thread"].as_str()) {
            if thread.is_some() { continue; }
            scopes.push(Scope::SudoSecret { file: PathBuf::from(file), command: command.into() });
            thread = Some(t.to_owned());
        } else if is_sudo { continue; }
        // ---- end night1206 secret ----
        let expected = hex(&hmac(key, signed_text_for(card, option, clicked_ms, expires_ms, &scopes, thread.as_deref()).as_bytes()));
        if !equal(expected.as_bytes(), mac.as_bytes()) { continue; }
        let longest = if quit { QUIT_LIFETIME_MS } else if is_sudo { SUDO_LIFETIME_MS } else { LIFETIME_MS };
        if clicked_ms > now_ms + 60_000 || now_ms >= expires_ms || expires_ms.saturating_sub(clicked_ms) > longest { continue; }
        out.push(Grant { card: card.into(), clicked_ms, mac: mac.to_owned(), scopes, thread });
    }
    out
}

/// A keychain file that does not exist yet, or a plain file (not a symlink, one link) born no earlier than the click (a
/// second's grace for the clock). Read through `symlink_metadata`, so a link to the login keychain is never new.
fn new_since(path: &Path, clicked_ms: u64) -> bool {
    match std::fs::symlink_metadata(path) {
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        // One link only (review 5 Nov): a hard link to the login keychain made in the project would be a plain file.
        Ok(m) => m.file_type().is_file() && std::os::unix::fs::MetadataExt::nlink(&m) == 1 && m.created().ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .is_some_and(|born| born.as_millis() as u64 + 1000 >= clicked_ms),
    }
}

/// Removes grants a day past their time and use marks a day old.
fn prune_old(dir: &Path, now_ms: u64) {
    const DAY: u64 = 24 * 60 * 60 * 1000;
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("json") { continue; }
        let expires = std::fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|v| v["expiresMs"].as_u64()).unwrap_or(0);
        if expires + DAY < now_ms { let _ = std::fs::remove_file(&p); }
    }
    for e in std::fs::read_dir(dir.join(USED)).into_iter().flatten().flatten() {
        let at = std::fs::read_to_string(e.path()).ok().and_then(|t| t.split_whitespace().next().and_then(|n| n.parse::<u64>().ok())).unwrap_or(0);
        if at + DAY < now_ms { let _ = std::fs::remove_file(e.path()); }
    }
}

/// Whether an agent's tool call reaches into the grant folder (only while grants are on; review 4 Nov: Toby's data
/// folder is `~/Library/Application Support/Heimdall`, so nothing may match on a word like "heimdall" alone). A file
/// tool: its path, through its folders' symlinks, inside `<data>/approvals`. A Bash command: one whose text names
/// `<data>/approvals` (as an absolute path or from `~/`, without case, `\ ` read as a space) or a wildcard right after
/// `<data>/`, or that runs inside `<data>/approvals`.
pub fn touches(tool: &str, input: &Value, data: &Path, cwd: Option<&Path>) -> bool {
    if !on() { return false; }
    let lexical: PathBuf = data.components().collect();
    let mut datas = vec![lexical.clone()];
    if let Ok(real) = std::fs::canonicalize(data) { if real != lexical { datas.push(real); } }
    let guarded: Vec<PathBuf> = datas.iter().map(|d| d.join("approvals")).collect();
    let inside = |p: &Path| guarded.iter().any(|r| within(&folded(p), &folded(r)));
    match tool {
        "Bash" => {
            let Some(command) = input["command"].as_str() else { return false };
            if cwd.is_some_and(|c| inside(&normalize(c))) { return true; }
            let text = command.to_lowercase().replace("\\ ", " ").replace(['\'', '"'], "");
            let home = std::env::var_os("HOME").map(|h| folded(Path::new(&h))).unwrap_or_default();
            let mut forms: Vec<String> = datas.iter().map(|d| folded(d)).collect();
            for d in datas.iter().map(|d| folded(d)) {
                if !home.is_empty() { if let Some(rest) = d.strip_prefix(&home) { forms.push(format!("~{rest}")); forms.push(format!("$home{rest}")); forms.push(format!("${{home}}{rest}")); } }
            }
            forms.iter().any(|f| text.match_indices(&format!("{f}/")).any(|(i, m)| {
                let rest = &text[i + m.len()..];
                let segment = rest.split(['/', ' ', ';', '&', '|', ')']).next().unwrap_or("");
                segment == "approvals" || segment.contains(['*', '?', '['])
            }))
        }
        "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit" | "Grep" | "Glob" => {
            let Some(path) = input["file_path"].as_str().or(input["notebook_path"].as_str()).or(input["path"].as_str()) else { return false };
            let path = if let Some(rest) = path.strip_prefix("~/") { std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join(rest) }
                else if path.starts_with('/') { PathBuf::from(path) }
                else if let Some(c) = cwd { c.join(path) } else { return false };
            let path = resolved(&normalize(&path));
            let pattern = input["pattern"].as_str().unwrap_or("").to_lowercase();
            let over_data = matches!(tool, "Grep" | "Glob") && datas.iter().any(|d| folded(&path) == folded(d)) && (pattern.contains("appr") || pattern.starts_with("**"));
            inside(&path) || over_data
        }
        _ => false,
    }
}

/// Its folders through their symlinks (the last part kept as named).
fn resolved(path: &Path) -> PathBuf {
    let Some(name) = path.file_name() else { return path.into() };
    let mut parent = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut rest = Vec::new();
    loop {
        if let Ok(real) = std::fs::canonicalize(&parent) {
            let mut out = real;
            for part in rest.iter().rev() { out.push(part); }
            out.push(name);
            return out;
        }
        match (parent.file_name().map(|n| n.to_owned()), parent.parent().map(Path::to_path_buf)) {
            (Some(n), Some(up)) => { rest.push(n); parent = up; }
            _ => return path.into(),
        }
    }
}

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => { out.pop(); }
            c => out.push(c),
        }
    }
    out
}

/// The signing key (32 random bytes, 0600), made on the first grant when `create`.
fn key(dir: &Path, create: bool) -> Result<Vec<u8>, String> {
    let path = dir.join(KEY);
    if let Ok(k) = std::fs::read(&path) { if k.len() == 32 { return Ok(k); } }
    if !create { return Err("no grant key".into()); }
    use std::io::Read;
    let mut k = vec![0u8; 32];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut k)).map_err(|e| format!("no randomness for the grant key: {e}"))?;
    write_private(dir, &path, &k)?;
    Ok(k)
}

fn private_dir(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(|e| format!("{}: {e}", dir.display()))
}
fn write_private(dir: &Path, path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let tmp = dir.join(format!(".tmp.{}.{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    f.write_all(bytes).and_then(|_| f.sync_all()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

fn sha(bytes: &[u8]) -> [u8; 32] {
    use sha2::Digest;
    sha2::Sha256::digest(bytes).into()
}
/// HMAC-SHA256 (RFC 2104).
fn hmac(key: &[u8], message: &[u8]) -> [u8; 32] {
    use sha2::Digest;
    let mut k = [0u8; 64];
    if key.len() > 64 { k[..32].copy_from_slice(&sha(key)); } else { k[..key.len()].copy_from_slice(key); }
    let (mut inner, mut outer) = ([0x36u8; 64], [0x5cu8; 64]);
    for i in 0..64 { inner[i] ^= k[i]; outer[i] ^= k[i]; }
    let first = sha2::Sha256::new().chain_update(inner).chain_update(message).finalize();
    sha2::Sha256::new().chain_update(outer).chain_update(first).finalize().into()
}
fn hex(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }
fn equal(a: &[u8], b: &[u8]) -> bool { a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0 }

#[cfg(test)]
mod tests {
    use super::*;

    fn user() -> PathBuf { PathBuf::from("/Users/t") }
    fn vault() -> PathBuf { PathBuf::from("/Users/t/Workspace") }
    fn put(data: &Path, card: &str, q: &str, delete: &[&str], items: &[&str], now: u64) -> PathBuf {
        let d: Vec<String> = delete.iter().map(|s| s.to_string()).collect();
        let i: Vec<String> = items.iter().map(|s| s.to_string()).collect();
        write(data, &user(), &vault(), card, q, "Yes", &d, &i, now).unwrap()
    }

    #[test]
    fn hmac_matches_rfc_4231() {
        assert_eq!(hex(&hmac(b"Jefe", b"what do ya want for nothing?")), "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
    }

    #[test]
    fn grants_are_on_in_every_edition() {
        assert_eq!(status(), "grants: on");
    }

    #[test]
    fn only_exact_narrow_paths_can_be_granted() {
        for ok in ["~/Backups/T3 Code (Nightly).app", "/Applications/T3 Code (Alpha).app", "~/.t3-backup-before-nightly-20261005", "~/Library/Application Support/t3code",
            "~/Downloads/T3-Code-0.1.6.dmg", "/Users/t/x/", "/Library/Application Support/OldApp", "/Volumes/Disk/old", "/Users/t/Workspace/Projects/X"] {
            assert!(grant_path(ok, &user(), &vault()).is_ok(), "{ok}");
        }
        assert_eq!(grant_path("/Users/t/x/", &user(), &vault()).unwrap(), PathBuf::from("/Users/t/x"));
        for bad in ["/", "/Users", "/Applications", "~", "/Users/t", "~/Library", "~/Documents", "~/documents", "/USERS/T/Documents", "~/Downloads", "~/Library/Application Support",
            "~/library/application support", "~/Library/Keychains/login.keychain-db", "/System/Library/x", "/usr/local/bin", "/opt/homebrew/Cellar/x", "/Volumes/Disk",
            "/Users/Shared", "/Users/Shared/x", "/Users/other/x", "/Library/Application Support", "/Users/t/Workspace", "/Users/t/workspace/projects",
            "~/Backups/*", "~/Backups/T3*", "~/$X", "~/Backups/../Documents", "~/a\\ b", "relative/path", "", "/private/var/folders/x"] {
            assert!(grant_path(bad, &user(), &vault()).is_err(), "{bad}");
        }
        assert!(grant_login_item("swiftpm-testing-helper").is_ok());
        assert!(grant_login_item("x\" & delete every login item & \"").is_err());
        // Review 4 Nov evening: nothing the card cannot show. Plain spaces and accented or other scripts are fine.
        for ok in ["~/Backups/Zdjęcia stare", "~/写真/古い", "~/Backups/café.app"] {
            assert!(grant_path(ok, &user(), &vault()).is_ok(), "{ok}");
        }
        for bad in ["~/a\tb", "~/a\u{00A0}b", "~/a\u{200B}b", "~/a\u{202E}ppa.exe", "~/a\u{FEFF}", "~/a\u{2066}b", "~/a\u{00AD}b", "~/a\rb"] {
            assert!(grant_path(bad, &user(), &vault()).is_err(), "{bad:?}");
            assert!(grant_login_item(&bad[2..]).is_err(), "{bad:?}");
        }
    }

    /// Bug note 2026-11-10T16-13-07: a launch agent's plist (or a launch daemon's) is refused up front, in plain words,
    /// since the deny list would refuse its delete after the click anyway.
    #[test]
    fn launch_agents_cannot_be_granted() {
        for bad in ["/Users/t/Library/LaunchAgents/com.toby.friend-gateway.caddy.plist", "~/Library/LaunchAgents/com.toby.friend-gateway.tailscaled.plist",
            "~/library/launchagents/x.plist", "/Library/LaunchAgents/com.example.agent.plist", "/Library/LaunchDaemons/com.example.daemon.plist"] {
            let e = grant_path(bad, &user(), &vault()).unwrap_err();
            assert!(e.starts_with("grant.delete:") && e.contains("is a launch agent") && e.contains("cannot be granted"), "{bad}: {e}");
        }
        let e = batch_folder("~/Library/LaunchAgents", &user(), &vault()).unwrap_err();
        assert!(e.contains("launch agent"), "{e}");
        assert!(grant_batch(None, &["~/Library/LaunchAgents/a.plist".into(), "~/Library/LaunchAgents/b.plist".into()], &user(), &vault()).is_err());
        // What the 10 Nov card held besides the plists still passes: only launch agents are refused.
        assert!(grant_path("/Users/t/.friend-gateway", &user(), &vault()).is_ok());
        assert!(grant_path("~/Library/Application Support/LaunchAgentsHelper", &user(), &vault()).is_ok(), "a name merely containing it");
        // Review 19 Nov: only the roots the deny list protects; a project's or an app bundle's own LaunchAgents folder
        // is an ordinary delete.
        assert!(grant_path("/Users/t/Workspace/Projects/X/lab/LaunchAgents/x.plist", &user(), &vault()).is_ok());
        assert!(grant_path("/Applications/Old.app/Contents/Library/LaunchAgents/x.plist", &user(), &vault()).is_ok());
    }

    /// Bug note 2026-11-30T15-01-46: a launch agent's grant names one of the user's own agents, by label and its plist
    /// night1213 grant-tcc (bug note 2026-12-12T19-52-07): one service and one app's bundle id, never All or no app.
    #[test]
    fn a_privacy_reset_names_one_service_and_one_app() {
        let t = TccReset::new(" Accessibility ", "dev.vella.dictation").unwrap();
        assert_eq!((t.service.as_str(), t.bundle.as_str()), ("Accessibility", "dev.vella.dictation"));
        assert!(TccReset::new("ScreenCapture", "com.tobynoskillson.heimdall-2").is_ok());
        for (s, b) in [("All", "dev.x.y"), ("ALL", "dev.x.y"), ("", "dev.x.y"), ("Accessibility", ""), ("Accessibility", "x"), ("Accessibility", ".x.y"),
            ("Accessibility", "x.y."), ("Accessibility", "x y.z"), ("Accessibility", "x.*"), ("Accessibility", "$X.y"), ("Access-ibility", "x.y"), ("kTCCServiceAccessibility2", "x.y")] {
            assert!(TccReset::new(s, b).is_err(), "{s:?} {b:?}");
        }
    }

    /// Review of fa3ed5fb3: a privacy reset's grant holds only for the session the card was for and its delegate_task
    /// children, as a launch agent's; the session is signed, so a grant moved to another by hand no longer reads back,
    /// and a grant written before (with no session) holds for none.
    #[test]
    fn a_privacy_reset_holds_only_for_its_session() {
        let dir = tempfile::tempdir().unwrap();
        let now = 1_000_000_000_000;
        let mut extra = Extra { tcc_reset: Some(("Accessibility", "dev.vella.dictation")), ..Default::default() };
        assert!(write_grant(dir.path(), &user(), &vault(), "ask-t", "q1", "Yes, clear it", &extra, now).is_err(), "no session named");
        extra.thread = Some("thread-relay");
        let file = write_grant(dir.path(), &user(), &vault(), "ask-t", "q1", "Yes, clear it", &extra, now).unwrap();
        let reset = TccReset::new("Accessibility", "dev.vella.dictation").unwrap().scope();
        let load = |caller: Option<&str>| { let mut l = Ledger::load(dir.path(), "x", now + 1); l.launch_agents_only_for(caller); l };
        assert!(load(Some("thread-relay")).covers(&reset));
        assert!(load(Some("thread:delegated-task:command%3Athread-relay%3Adelegate-task%3At1")).covers(&reset), "a delegate_task child");
        assert!(load(Some("thread-other")).is_empty() && load(None).is_empty(), "any other session, or none, finds nothing");
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, text.replace("thread-relay", "thread-other")).unwrap();
        assert!(load(Some("thread-other")).is_empty() && load(Some("thread-relay")).is_empty(), "moved by hand: unsigned");
        // As an earlier build wrote it, with no session: signed, but for no session.
        let v: Value = serde_json::from_str(&text).unwrap();
        let key = key(&dir.path().join(DIR), false).unwrap();
        let mut old = v.clone();
        old["tccReset"].as_object_mut().unwrap().remove("thread");
        let option = old["option"].as_str().unwrap().to_owned();
        let signed = signed_text(old["card"].as_str().unwrap(), &option, now, old["expiresMs"].as_u64().unwrap(), std::slice::from_ref(&reset));
        old["mac"] = json!(hex(&hmac(&key, signed.as_bytes())));
        std::fs::write(&file, serde_json::to_string(&old).unwrap()).unwrap();
        assert_eq!(Ledger::load(dir.path(), "x", now + 1).grants.len(), 1, "it reads back");
        assert!(load(Some("thread-relay")).is_empty(), "but holds for no session");
    }

    /// right inside ~/Library/LaunchAgents; never a daemon, /Library, another folder or anything vague.
    #[test]
    fn only_the_users_own_launch_agent_can_be_granted() {
        let a = LaunchAgent::new("local.eu4rust.ghidra-mcp", "~/Library/LaunchAgents/local.eu4rust.ghidra-mcp.plist", &user()).unwrap();
        assert_eq!(a.plist, PathBuf::from("/Users/t/Library/LaunchAgents/local.eu4rust.ghidra-mcp.plist"));
        assert_eq!(a.target(501), "gui/501/local.eu4rust.ghidra-mcp");
        assert!(LaunchAgent::new("com.toby.friend-gateway.caddy", "/Users/t/library/launchagents/com.toby.friend-gateway.caddy.plist", &user()).is_ok(), "case folded");
        for bad in ["", "-x", ".x", "a b", "a/b", "a;b", "$X", "a*", "gui/501/x", &"a".repeat(256)] {
            assert!(grant_label(bad).is_err(), "{bad:?}");
        }
        for bad in ["/Library/LaunchAgents/x.plist", "/Library/LaunchDaemons/x.plist", "/System/Library/LaunchDaemons/x.plist", "~/Library/LaunchAgents",
            "~/Library/LaunchAgents/", "~/Library/LaunchAgents/sub/x.plist", "~/Library/LaunchAgents/x.txt", "~/Library/LaunchAgents/.plist",
            "~/Library/LaunchAgents/*.plist", "~/Library/LaunchAgents/../LaunchAgents/x.plist", "~/Library/LaunchAgents/$X.plist", "Library/LaunchAgents/x.plist",
            "/Users/other/Library/LaunchAgents/x.plist", "~/Workspace/Projects/X/lab/LaunchAgents/x.plist", "~/Library/LaunchAgents//x.plist"] {
            assert!(grant_launch_plist(bad, &user()).is_err(), "{bad:?}");
        }
        // Written only with the session it is for; read back with its bootout and plist, for that session only.
        let dir = tempfile::tempdir().unwrap();
        let now = 1_000_000_000_000;
        let la = ("local.eu4rust.ghidra-mcp", "~/Library/LaunchAgents/local.eu4rust.ghidra-mcp.plist");
        let mut extra = Extra { launch_agent: Some(la), uid: Some(501), ..Default::default() };
        assert!(write_grant(dir.path(), &user(), &vault(), "ask-la", "q1", "Remove it", &extra, now).is_err(), "no session named");
        extra.thread = Some("thread-relay");
        let file = write_grant(dir.path(), &user(), &vault(), "ask-la", "q1", "Remove it", &extra, now).unwrap();
        let bootout = Scope::Bootout("gui/501/local.eu4rust.ghidra-mcp".into());
        let plist = Scope::LaunchAgentPlist(PathBuf::from("/Users/t/Library/LaunchAgents/local.eu4rust.ghidra-mcp.plist"));
        let load = |caller: Option<&str>| { let mut l = Ledger::load(dir.path(), "x", now + 1); l.launch_agents_only_for(caller); l };
        let mine = load(Some("thread-relay"));
        assert!(mine.covers(&bootout) && mine.covers(&plist));
        let child = "thread:delegated-task:command%3Athread-relay%3Adelegate-task%3At1";
        assert!(load(Some(child)).covers(&bootout), "a delegate_task child of the card's session");
        assert!(load(Some("thread-other")).is_empty() && load(None).is_empty(), "any other session, or none, finds nothing");
        // Moved to another session by hand: no longer signed.
        let text = std::fs::read_to_string(&file).unwrap().replace("thread-relay", "thread-other");
        std::fs::write(&file, text).unwrap();
        assert!(load(Some("thread-other")).is_empty() && load(Some("thread-relay")).is_empty());
    }

    /// Bug note 2026-11-17T12-10-53: a batch is one narrow folder's children, shown once with their names.
    #[test]
    fn a_batch_is_one_narrow_folders_children() {
        for ok in ["~/.cache/huggingface/hub", "/Users/t/.cache/huggingface/hub/", "~/Library/Caches", "~/Downloads", "/Applications/Old Tools",
            "/Users/t/Workspace/Projects/P/build", "~/Workspace/Assistant/Temp/x", "/Volumes/Disk/old"] {
            assert!(batch_folder(ok, &user(), &vault()).is_ok(), "{ok}");
        }
        for bad in ["/", "~", "~/", "/Users", "/Users/t", "/USERS/T", "/Applications", "/Volumes/Disk", "/Library/Caches", "~/Library",
            "~/Library/Keychains", "/Users/t/Workspace", "/Users/t/Workspace/Projects", "~/Workspace/Projects/", "/USERS/T/WORKSPACE/PROJECTS", "~/Workspace/Assistant",
            "/Users/other/x", "/System/Library", "/private/tmp", "~/.cache/*", "~/$X", "~/a/../b", "relative"] {
            assert!(batch_folder(bad, &user(), &vault()).is_err(), "{bad}");
        }
        let hub = "~/.cache/huggingface/hub";
        let names: Vec<String> = (0..40).map(|k| format!("models--org--model-{k}")).collect();
        let b = grant_batch(Some(hub), &names, &user(), &vault()).unwrap();
        assert_eq!(b.paths.len(), 40);
        assert_eq!(b.folders, vec![(PathBuf::from("/Users/t/.cache/huggingface/hub"), names.clone())]);
        assert!(b.loose.is_empty());
        // The same paths in full form the same batch without naming the folder.
        let full: Vec<String> = names.iter().map(|n| format!("/Users/t/.cache/huggingface/hub/{n}")).collect();
        assert_eq!(grant_batch(None, &full, &user(), &vault()).unwrap(), b);
        // Mixed folders: each narrow folder of two or more is a batch; one alone, or in the home folder, stays whole.
        let mixed: Vec<String> = ["~/.cache/a/x", "~/.cache/a/y", "~/Library/Caches/p/1", "~/Library/Caches/p/2", "~/old.log", "~/old2.log", "~/Backups/one"]
            .iter().map(|s| s.to_string()).collect();
        let m = grant_batch(None, &mixed, &user(), &vault()).unwrap();
        assert_eq!(m.folders.len(), 2);
        assert_eq!(m.loose, vec![PathBuf::from("/Users/t/old.log"), PathBuf::from("/Users/t/old2.log"), PathBuf::from("/Users/t/Backups/one")]);
        for (folder, delete, why) in [
            (Some(hub), vec!["~/.cache/other/x"], "outside the folder"),
            (Some(hub), vec!["/Users/t/.cache/huggingface/hub/a/b"], "below a child"),
            (Some(hub), vec![".."], "a dot-dot name"),
            (Some(hub), vec!["a/b"], "a nested name"),
            (Some(hub), vec!["m*"], "a wildcard"),
            (Some(hub), vec!["a", "A"], "the same name twice, in another case"),
            (Some("~"), vec!["a", "b"], "the home folder"),
            (Some("/Applications"), vec!["A.app", "B.app"], "a top-level folder"),
            (Some("~/Workspace/Projects"), vec!["A", "B"], "the Vault's projects folder"),
            (None, vec!["~/.cache/*"], "a wildcard path"),
        ] {
            let d: Vec<String> = delete.iter().map(|s| s.to_string()).collect();
            assert!(grant_batch(folder, &d, &user(), &vault()).is_err(), "{why}");
        }
        // Projects named in full are never a batch under ~/Workspace/Projects: each is drawn whole, at most `MAX_LOOSE`.
        let projects: Vec<String> = ["~/Workspace/Projects/A", "~/Workspace/Projects/B"].iter().map(|s| s.to_string()).collect();
        let p = grant_batch(None, &projects, &user(), &vault()).unwrap();
        assert!(p.folders.is_empty() && p.loose.len() == 2, "{p:?}");
        let many: Vec<String> = (0..65).map(|k| format!("m{k}")).collect();
        assert!(grant_batch(Some(hub), &many[..64], &user(), &vault()).is_ok());
        assert!(grant_batch(Some(hub), &many, &user(), &vault()).is_err(), "at most 64");
        let loose: Vec<String> = (0..9).map(|k| format!("~/Backups-{k}/old.app")).collect();
        assert!(grant_batch(None, &loose[..8], &user(), &vault()).is_ok());
        assert!(grant_batch(None, &loose, &user(), &vault()).unwrap_err().contains("outside a batch"));
    }

    #[test]
    fn a_written_grant_reads_back_and_a_forged_or_old_one_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let now = 1_000_000_000_000;
        let file = put(data, "ask-1", "q1", &["~/Backups/T3 Code (Nightly).app"], &["Arsenal"], now);
        let ledger = Ledger::load(data, "rm", now + 1000);
        assert!(ledger.covers(&Scope::Delete(PathBuf::from("/Users/t/Backups/T3 Code (Nightly).app"))));
        assert!(ledger.covers(&Scope::LoginItem("Arsenal".into())));
        assert!(!ledger.covers(&Scope::Delete(PathBuf::from("/Users/t/Backups"))));
        assert!(Ledger::load(data, "rm", now + LIFETIME_MS).is_empty(), "expired");
        // Widened by hand, or a new file with no valid signature: ignored.
        let text = std::fs::read_to_string(&file).unwrap().replace("/Users/t/Backups/T3 Code (Nightly).app", "/Users/t/Documents");
        std::fs::write(&file, text).unwrap();
        assert!(Ledger::load(data, "rm", now + 1000).is_empty(), "edited grant ignored");
        let forged = json!({"card":"ask-9","option":"q1\nYes","clickedMs":now,"expiresMs":now + LIFETIME_MS,"delete":["/Users/t/Documents"],"loginItems":[],"mac":"00"});
        std::fs::write(data.join(DIR).join("forged.json"), forged.to_string()).unwrap();
        assert!(Ledger::load(data, "rm", now + 1000).is_empty(), "forged grant ignored");
        // Signed with the key but living longer than a click's grant: ignored.
        let k = key(&data.join(DIR), false).unwrap();
        let scopes = [Scope::Delete(PathBuf::from("/Users/t/Documents/x"))];
        let long = now + 10 * LIFETIME_MS;
        let mac = hex(&hmac(&k, signed_text("ask-9", "q1\nYes", now, long, &scopes).as_bytes()));
        std::fs::write(data.join(DIR).join("long.json"), json!({"card":"ask-9","option":"q1\nYes","clickedMs":now,"expiresMs":long,"delete":["/Users/t/Documents/x"],"loginItems":[],"mac":mac}).to_string()).unwrap();
        assert!(Ledger::load(data, "rm", now + 1000).is_empty());
    }

    #[test]
    fn each_scope_is_used_once_but_the_same_command_may_repeat_briefly() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let now = 1_000_000_000_000;
        let file = put(data, "ask-1", "q1", &["~/a/one", "~/a/two"], &[], now);
        let one = Scope::Delete(PathBuf::from("/Users/t/a/one"));
        let two = Scope::Delete(PathBuf::from("/Users/t/a/two"));
        assert_eq!(Ledger::load(data, "rm -rf ~/a/one", now + 1).consume(std::slice::from_ref(&one)).unwrap(), vec!["ask-1".to_string()]);
        assert!(Ledger::load(data, "rm -rf ~/a/one", now + 2).covers(&one), "the same command, at once");
        assert!(!Ledger::load(data, "rm -rf ~/a/one", now + REPEAT_MS + 10).covers(&one), "not later");
        assert!(!Ledger::load(data, "rm -r ~/a/one", now + 3).covers(&one), "nor another command");
        assert!(Ledger::load(data, "rm -r ~/a/one", now + 3).consume(&[one.clone()]).is_err());
        // A copy of the file under another name is the same grant: its use marks follow its signature.
        std::fs::copy(&file, data.join(DIR).join("copy.json")).unwrap();
        assert!(!Ledger::load(data, "rm -r ~/a/one", now + 4).covers(&one), "a copied grant is not a second yes");
        assert!(Ledger::load(data, "rm -rf ~/a/two", now + 4).consume(&[two]).is_ok(), "the other scope is its own");
    }

    /// Review 4 Nov: two questions of one card with the same option label are two grants, not one file.
    #[test]
    fn two_questions_on_one_card_keep_their_own_grants() {
        let dir = tempfile::tempdir().unwrap();
        let now = 1_000_000_000_000;
        let a = put(dir.path(), "ask-1", "q1", &["~/a/one"], &[], now);
        let b = put(dir.path(), "ask-1", "q2", &["~/a/two"], &[], now);
        assert_ne!(a, b);
        let l = Ledger::load(dir.path(), "x", now + 1);
        assert!(l.covers(&Scope::Delete(PathBuf::from("/Users/t/a/one"))) && l.covers(&Scope::Delete(PathBuf::from("/Users/t/a/two"))));
    }

    /// Bug note 2026-11-04T23-01-22: a keychain grant names one new file, right inside ~/Library/Keychains or inside a
    /// Vault project, never one of macOS's own keychains, an existing file or anything vague.
    #[test]
    fn only_one_new_named_keychain_file_can_be_granted() {
        for ok in ["~/Library/Keychains/heimdall-release-signing.keychain-db", "/Users/t/Library/Keychains/ci_2026.keychain-db",
            "/Users/t/Workspace/Projects/Heimdall-public-alpha-work/keys/release.keychain-db", "~/Workspace/Projects/P/signing.keychain-db"] {
            assert!(grant_keychain(ok, &user(), &vault()).is_ok(), "{ok}");
        }
        assert_eq!(grant_keychain("~/Library/Keychains/a.keychain-db", &user(), &vault()).unwrap(), PathBuf::from("/Users/t/Library/Keychains/a.keychain-db"));
        for bad in ["~/Library/Keychains/login.keychain-db", "~/Library/Keychains/login.keychain", "~/Library/Keychains/LOGIN.keychain-db",
            "~/Library/Keychains/login-copy.keychain-db", "~/Library/Keychains/System.keychain-db", "~/Library/Keychains/metadata.keychain-db",
            "/Library/Keychains/x.keychain-db", "/Library/Keychains/System.keychain", "~/Library/Keychains/sub/x.keychain-db", "~/x.keychain-db",
            "/Users/t/Workspace/x.keychain-db", "/Users/t/Workspace/Projects/x.keychain-db", "/Users/t/Workspace/Assistant/Temp/x.keychain-db", "/tmp/x.keychain-db", "/Users/other/Workspace/Projects/P/x.keychain-db",
            "~/Library/Keychains/$X.keychain-db", "~/Library/Keychains/*.keychain-db", "~/Library/Keychains/../x.keychain-db", "~/Library/Keychains/x.keychain",
            "~/Library/Keychains/.keychain-db", "~/Library/Keychains/.hidden.keychain-db", "~/Library/Keychains/a b.keychain-db", "relative.keychain-db",
            "~/Library/Keychains//x.keychain-db", "~/Library/Keychains/./x.keychain-db", "~/Library/Keychains/x\u{200B}.keychain-db", "~/Library/Keychains",
            "~/Library/Keychains/x.keychain-db/", "~/Library/Keychains/x\".keychain-db", ""] {
            assert!(grant_keychain(bad, &user(), &vault()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_keychain_grant_holds_while_its_file_is_new_and_never_for_an_older_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let (home, vault) = (root.join("home"), root.join("home/Vault"));
        let keys = vault.join("Projects/P/keys");
        std::fs::create_dir_all(&keys).unwrap();
        let data = root.join("data");
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
        let k = keys.join("release.keychain-db");
        let old = keys.join("old.keychain-db");
        std::fs::write(&old, b"x").unwrap();
        let kw = |p: &Path| write_with(&data, &home, &vault, "ask-k", "q1", "Allow it", &[], &[], Some(&p.display().to_string()), now);
        assert!(kw(&old).is_err(), "an existing keychain is never granted");
        kw(&k).unwrap();
        let scope = Scope::Keychain(k.clone());
        let ledger = Ledger::load(&data, "security create-keychain", now + 1);
        assert!(ledger.covers(&scope), "not made yet");
        assert!(!ledger.covers(&Scope::Keychain(old.clone())), "another file");
        std::fs::write(&k, b"made after the click").unwrap();
        for n in 0..3 {
            let l = Ledger::load(&data, &format!("security import {n}"), now + 2 + n);
            assert!(l.covers(&scope), "made after the click: every step of the setup, in several commands");
            assert_eq!(l.consume(std::slice::from_ref(&scope)).unwrap(), vec!["ask-k".to_string()]);
        }
        assert!(Ledger::load(&data, "x", now + LIFETIME_MS).is_empty(), "and only for the grant's lifetime");
        // Swapped for a link (to the login keychain, say): never new.
        std::fs::remove_file(&k).unwrap();
        std::os::unix::fs::symlink(&old, &k).unwrap();
        assert!(!Ledger::load(&data, "y", now + 5).covers(&scope), "a link is not the new file");
        // Nor a hard link to an older keychain (review 5 Nov): a plain file with two names.
        std::fs::remove_file(&k).unwrap();
        std::fs::hard_link(&old, &k).unwrap();
        assert!(!Ledger::load(&data, "y2", now + 6).covers(&scope), "a hard link is not the new file");
        // A grant clicked after the file was born does not cover it.
        let later = keys.join("later.keychain-db");
        write_with(&data, &home, &vault, "ask-l", "q1", "Allow it", &[], &[], Some(&later.display().to_string()), now + 30_000).unwrap();
        std::fs::write(&later, b"born before the click").unwrap();
        assert!(!Ledger::load(&data, "z", now + 30_001).covers(&Scope::Keychain(later)), "born before the click");
    }

    #[test]
    fn agent_calls_into_the_grant_folder_are_caught() {
        let dir = tempfile::tempdir().unwrap();
        // Toby's data folder is ~/Library/Application Support/Heimdall (review 4 Nov).
        let data = dir.path().join("Library/Application Support/Heimdall");
        std::fs::create_dir_all(data.join(DIR)).unwrap();
        let g = data.join(DIR);
        let d = data.display().to_string();
        let bash = |c: &str, cwd: Option<&Path>| touches("Bash", &json!({"command": c}), &data, cwd);
        assert!(bash(&format!("echo '{{}}' > '{}/x.json'", g.display()), None));
        assert!(bash(&format!("echo '{{}}' > '{}/X.json'", g.display().to_string().to_uppercase()), None), "case folded");
        assert!(bash(&format!("cat {}/approvals/gr*/key", d.replace(' ', "\\ ")), None), "escaped space, glob below");
        assert!(bash(&format!("cat '{d}'/appr*/g*/key"), None), "quoted, glob");
        assert!(bash(&format!("cat '{d}'/\"approvals\"/grants/key"), None), "quotes split the path");
        assert!(bash(&format!("python3 -c \"open('{d}/approvals/'+'grants/x.json','w')\""), None));
        assert!(bash("cp /tmp/x.json grants/", Some(&data.join("approvals"))));
        for ok in ["cargo test -p heimdall-emergency grants", "rm -rf /tmp/heimdall-*", "ls ~/Workspace/Projects/Heimdall/crates/*/Cargo.toml",
            "tail -5 ~/Library/Application\\ Support/Heimdall/logs/approvals.log", "cd /Users/t/Workspace/Projects/Heimdall/.claude/worktrees/approvals && git status",
            "rg grants ~/Library/Application\\ Support/Heimdall/logs"] {
            assert!(!bash(ok, Some(Path::new("/Users/t/Workspace/Projects/Heimdall"))), "{ok}");
        }
        assert!(!bash(&format!("tail -5 '{d}/logs/approvals.log'"), None));
        for tool in ["Write", "Edit", "Read"] {
            assert!(touches(tool, &json!({"file_path": g.join("key")}), &data, None), "{tool}");
        }
        assert!(touches("Write", &json!({"file_path": "../grants/x.json"}), &data, Some(&data.join("approvals/other"))));
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&g, &link).unwrap();
        assert!(touches("Write", &json!({"file_path": link.join("x.json")}), &data, None), "through a link");
        assert!(touches("Glob", &json!({"path": data, "pattern": "**/key"}), &data, None));
        assert!(!touches("Grep", &json!({"path": data.join("logs"), "pattern": "grant"}), &data, None));
        assert!(!touches("Read", &json!({"file_path": data.join("logs/approvals.log")}), &data, None));
    }
}
