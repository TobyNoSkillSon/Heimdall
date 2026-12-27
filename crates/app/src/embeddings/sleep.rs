//! Toby's confirmed sleep: the only time background indexing runs on his Mac (Toby, 14 Dec 20:52; the personal and T3
//! editions, `embeddings::background_index_allowed`; the public edition indexes as before). Sleep is never inferred
//! from the clock or idle time: the relay writes the grant with `Tools/sleep_grant.py` once Heimdall has confirmed he is
//! asleep; the app only reads it, judges it and withdraws it. The contract (docs/personal/indexing-sleep.md):
//!
//! - `<data>/night/` is a real directory of this user, not writable by group or others.
//! - `<data>/night/indexing-sleep.json`: a regular file of this user with no group or other permission bits, at most
//!   256 bytes, opened without following links, holding exactly `{"v":1,"confirmed_at":<unix s>,"expires_at":<unix s>}`
//!   (integers, no other keys; JSON whitespace and a final LF are fine), with `0 < expires_at - confirmed_at <= 8 h`.
//! - It allows indexing while `confirmed_at <= now < expires_at`, `confirmed_at` is after this boot's `kern.boottime`,
//!   no revocation covers it, and the OS idle time (the smaller of the login session's and the hardware's
//!   `CGEventSourceSecondsSinceLastEventType`) is at least `now - confirmed_at`: any input since the confirmation ends it.
//! - Both grants, always: `<data>/night/library-state.path` (the same file rules, at most 4096 bytes) names one
//!   absolute, normalised directory with an optional LF, every component a real directory (no link anywhere), the last
//!   one this user's and not writable by group or others; `<dir>/asleep.json` (the same file rules, at most 512 bytes)
//!   holds exactly `{"until":expires_at,"confirmed_at":confirmed_at,"by":"Heimdall","why":"explicit sleep
//!   confirmation"}`. No pointer, or no matching Library grant, and nothing indexes.
//! - `<data>/night/.sleep-grant.lock`: every check takes it with a non-blocking exclusive `flock`, as the writer does
//!   while it publishes or revokes. While the writer holds it the check judges and removes nothing and denies.
//! - `<data>/night/indexing-sleep.revoked.json` (the app's own, 0600): `{"v":1,"through":<unix s>}`. Every grant
//!   confirmed at or before `through` is void, across restarts.
//! - Withdrawal: input since the confirmation, an expired, future, previous-boot, malformed or unsafe grant, or
//!   `revoke` (Toby says he is awake) moves `through` up and removes both grants; an entry is unlinked, never followed,
//!   and a grant confirmed after `through` stays. The latch is written (and synced) only when there is something to
//!   void: a grant entry on either side, the writer's lock held, or a latch that is not ours. With the lock free and no
//!   grant `through` moves in memory only (the writer cannot publish meanwhile, and stamps a later grant with its own
//!   clock), so his ordinary daytime voice lines write nothing. `revoke` never waits: with the writer's lock held it
//!   latches on disk at once and retries on its own thread for `REVOKE_RETRY`. A missing or unmatched Library grant, an unreadable
//!   idle or boot time and a busy lock deny without withdrawing anything; so do AC power, the GPU lock, memory and disk,
//!   which are other gates.
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub(crate) const DIR: &str = "night";
pub(crate) const GRANT: &str = "indexing-sleep.json";
pub(crate) const POINTER: &str = "library-state.path";
pub(crate) const LIBRARY_GRANT: &str = "asleep.json";
pub(crate) const LOCK: &str = ".sleep-grant.lock";
pub(crate) const REVOKED: &str = "indexing-sleep.revoked.json";
pub(crate) const BY: &str = "Heimdall";
pub(crate) const WHY: &str = "explicit sleep confirmation";
/// The longest grant (the writer's `--hours` is 1..8).
pub(crate) const MAX_WINDOW_S: u64 = 8 * 3600;
const MAX_GRANT: u64 = 256;
const MAX_LIBRARY_GRANT: u64 = 512;
const MAX_POINTER: u64 = 4096;
/// A verdict is reused this long (never past the grant's expiry): indexing asks between batches, the compactor
/// between rows.
const RECHECK: Duration = Duration::from_secs(1);
/// How long a revocation that found the writer's lock held keeps retrying (the writer waits at most 5 s for it).
const REVOKE_RETRY: Duration = Duration::from_secs(30);

/// The Mac grant, exactly as the writer's `mac_doc` writes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Grant {
    pub(crate) v: u64,
    pub(crate) confirmed_at: u64,
    pub(crate) expires_at: u64,
}
/// The Library's half, exactly as the writer's `library_doc` writes it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct LibraryGrant {
    until: u64,
    confirmed_at: u64,
    by: String,
    why: String,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Latch {
    v: u64,
    through: u64,
}

/// Why indexing waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Deny {
    /// No night folder or no grant: Toby's sleep is not confirmed.
    Missing,
    /// The night folder (or its lock file) is not this user's private directory.
    Directory,
    /// The grant writer holds the lock: it is publishing or revoking right now.
    Busy,
    /// The grant is a link, not a regular file, another user's, open to group or others, or too long.
    Unsafe,
    /// The grant is not exactly the contract's JSON, or its window is empty or over 8 hours.
    Invalid,
    Future,
    Stale,
    PreviousBoot,
    /// A revocation covers it (`through`).
    Revoked,
    /// Input since the confirmation.
    Activity,
    /// The clock, boot time or idle time could not be read.
    Unknown,
    /// No Library pointer, or the Library's grant is missing, unsafe or does not match.
    Library,
}
impl Deny {
    pub(crate) fn words(self) -> &'static str {
        match self {
            Deny::Missing => "no sleep confirmation",
            Deny::Directory => "the night folder is not private",
            Deny::Busy => "the grant writer holds the lock",
            Deny::Unsafe => "the grant is not a private regular file",
            Deny::Invalid => "the grant is malformed",
            Deny::Future => "the grant is confirmed in the future",
            Deny::Stale => "the grant has expired",
            Deny::PreviousBoot => "the grant is from before this boot",
            Deny::Revoked => "the grant was revoked",
            Deny::Activity => "input since the sleep confirmation",
            Deny::Unknown => "the clock, boot time or idle time is unreadable",
            Deny::Library => "the Library's grant is missing or does not match",
        }
    }
}

/// What a check reads from the system: the wall clock and boot time (unix seconds) and the idle time (seconds).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Probe {
    pub(crate) now: f64,
    pub(crate) boot: Option<f64>,
    pub(crate) idle: Option<f64>,
}
impl Probe {
    pub(crate) fn system() -> Self {
        // Idle first, then the clock: a later clock only lengthens the age, so the comparison errs towards input.
        let idle = idle_seconds();
        Probe { now: unix_now(), boot: boot_time(), idle }
    }
}

/// One JSON object with exactly the struct's keys, each once (serde would also take an array for a struct).
fn object<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Option<T> {
    if bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return None;
    }
    serde_json::from_slice(bytes).ok()
}
/// The grant's own rules: the exact keys and types, `v` 1, a window of more than nothing and at most 8 hours.
pub(crate) fn parse(bytes: &[u8]) -> Result<Grant, Deny> {
    let g: Grant = object(bytes).ok_or(Deny::Invalid)?;
    let window = g.expires_at.checked_sub(g.confirmed_at).unwrap_or(0);
    if g.v != 1 || window == 0 || window > MAX_WINDOW_S {
        return Err(Deny::Invalid);
    }
    Ok(g)
}

/// The grant against the system now. `through`: the newest revocation. Conservative everywhere: `confirmed_at` is whole
/// seconds rounded down, so `now - confirmed_at` is the longest the confirmation can be ago, and idle time shorter than
/// that is input since the confirmation.
pub(crate) fn decide(g: Grant, p: Probe, through: Option<u64>) -> Result<Grant, Deny> {
    if through.is_some_and(|t| g.confirmed_at <= t) {
        return Err(Deny::Revoked);
    }
    if !(p.now.is_finite() && p.now > 0.0) {
        return Err(Deny::Unknown);
    }
    let confirmed = g.confirmed_at as f64;
    if confirmed > p.now {
        return Err(Deny::Future);
    }
    if p.now >= g.expires_at as f64 {
        return Err(Deny::Stale);
    }
    let Some(boot) = p.boot.filter(|b| b.is_finite() && *b > 0.0) else { return Err(Deny::Unknown) };
    if confirmed <= boot {
        return Err(Deny::PreviousBoot);
    }
    let Some(idle) = p.idle.filter(|i| i.is_finite() && *i >= 0.0) else { return Err(Deny::Unknown) };
    if idle < p.now - confirmed {
        return Err(Deny::Activity);
    }
    Ok(g)
}

fn euid() -> u32 {
    // SAFETY: no arguments, cannot fail.
    unsafe { libc::geteuid() }
}
fn unix_now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(f64::NAN, |d| d.as_secs_f64())
}
fn whole(t: f64) -> Option<u64> {
    (t.is_finite() && t > 0.0).then(|| t.floor() as u64)
}
/// `Ok(false)`: no night folder. `Err`: not a real directory of this user, or writable by group or others.
fn night_dir(night: &Path) -> Result<bool, ()> {
    match std::fs::symlink_metadata(night) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(()),
        Ok(m) => (m.file_type().is_dir() && m.uid() == euid() && m.mode() & 0o022 == 0).then_some(true).ok_or(()),
    }
}
/// A file's bytes. `Ok(None)`: no such entry. `Err`: a link (never followed), not a regular file, another user's,
/// with any group or other bit, longer than `max`, or changing while read.
fn read_private(path: &Path, max: u64) -> Result<Option<Vec<u8>>, ()> {
    let file = match std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    let meta = file.metadata().map_err(|_| ())?;
    if !(meta.file_type().is_file() && meta.uid() == euid() && meta.mode() & 0o077 == 0 && meta.len() <= max) {
        return Err(());
    }
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes).map_err(|_| ())?;
    if bytes.len() as u64 != meta.len() {
        return Err(());
    }
    Ok(Some(bytes))
}
/// The writer's lock, taken without waiting (the pipeline never blocks on it). Released when the file drops.
fn lock(night: &Path) -> Result<std::fs::File, Deny> {
    use std::os::fd::AsRawFd;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(night.join(LOCK))
        .map_err(|_| Deny::Directory)?;
    let meta = file.metadata().map_err(|_| Deny::Directory)?;
    if !meta.file_type().is_file() || meta.uid() != euid() {
        return Err(Deny::Directory);
    }
    // SAFETY: a valid descriptor this function owns.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(file);
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::EWOULDBLOCK) => Err(Deny::Busy),
        _ => Err(Deny::Directory),
    }
}
/// The persisted `through`. `Err`: an entry there that is not this app's latch.
fn read_latch(night: &Path) -> Result<Option<u64>, ()> {
    let Some(bytes) = read_private(&night.join(REVOKED), MAX_GRANT)? else { return Ok(None) };
    let latch: Latch = object(&bytes).ok_or(())?;
    if latch.v != 1 {
        return Err(());
    }
    Ok(Some(latch.through))
}
/// Replaces the latch whole (a private temp file, then a rename over the entry, never through it).
fn write_latch(night: &Path, through: u64) -> std::io::Result<()> {
    let tmp = night.join(format!(".{REVOKED}.{}.tmp", std::process::id()));
    match std::fs::remove_file(&tmp) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(&tmp)?;
    let bytes = serde_json::to_vec(&Latch { v: 1, through }).map_err(std::io::Error::other)?;
    let written = file.write_all(&bytes).and_then(|_| file.sync_all()).and_then(|_| std::fs::rename(&tmp, night.join(REVOKED)));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}
/// The Library state folder the pointer names. `Ok(None)`: no pointer (nothing indexes then). `Err`: a pointer that
/// is not a private file naming one real, private directory reached without any link.
fn library_dir(night: &Path) -> Result<Option<PathBuf>, ()> {
    let Some(bytes) = read_private(&night.join(POINTER), MAX_POINTER)? else { return Ok(None) };
    let text = std::str::from_utf8(&bytes).map_err(|_| ())?;
    let text = text.strip_suffix('\n').unwrap_or(text);
    let path = Path::new(text);
    let normal = path.components().skip(1).all(|c| matches!(c, Component::Normal(_)));
    if text.chars().any(char::is_control) || !path.is_absolute() || !normal || path.components().count() < 2
        || text.contains("//") || text.ends_with('/') || text.contains("/./") || text.ends_with("/.")
    {
        return Err(());
    }
    // Each component on the way is a real directory: nothing is followed.
    let mut at = PathBuf::from("/");
    for c in path.components().skip(1) {
        at.push(c);
        if !std::fs::symlink_metadata(&at).map_err(|_| ())?.file_type().is_dir() {
            return Err(());
        }
    }
    let m = std::fs::symlink_metadata(path).map_err(|_| ())?;
    if m.uid() != euid() || m.mode() & 0o022 != 0 {
        return Err(());
    }
    Ok(Some(path.to_path_buf()))
}
fn library_grant(dir: &Path) -> Result<Option<LibraryGrant>, ()> {
    match read_private(&dir.join(LIBRARY_GRANT), MAX_LIBRARY_GRANT)? {
        None => Ok(None),
        Some(bytes) => object(&bytes).map(Some).ok_or(()),
    }
}
/// The Library's half of this grant.
fn pairs(l: &LibraryGrant, g: &Grant) -> bool {
    l.until == g.expires_at && l.confirmed_at == g.confirmed_at && l.by == BY && l.why == WHY
}
/// Unlinks `dir/name` when it is void: a grant confirmed at or before `through`, or anything there that is not a
/// readable grant (a link goes, its target stays; a directory stays). A grant confirmed later stays. Only under the lock.
fn remove_void(dir: &Path, name: &str, max: u64, through: u64, confirmed: impl Fn(&[u8]) -> Option<u64>) -> bool {
    let path = dir.join(name);
    match std::fs::symlink_metadata(&path) {
        Ok(m) if !m.file_type().is_dir() => {}
        _ => return false,
    }
    let newer = matches!(read_private(&path, max), Ok(Some(b)) if confirmed(&b).is_some_and(|c| c > through));
    !newer && std::fs::remove_file(&path).is_ok()
}

/// One data folder's gate: the revocation it knows (`through`, also on disk) and the checks.
pub(crate) struct Gate {
    data: PathBuf,
    through: Option<u64>,
}
impl Gate {
    pub(crate) fn new(data: &Path) -> Self {
        Gate { data: data.to_path_buf(), through: None }
    }
    fn night(&self) -> PathBuf {
        self.data.join(DIR)
    }
    /// Judges the grant now (see the module's contract). Withdraws both grants when it finds a void one.
    pub(crate) fn check(&mut self, p: Probe) -> Result<Grant, Deny> {
        let night = self.night();
        match night_dir(&night) {
            Ok(true) => {}
            Ok(false) => return Err(Deny::Missing),
            Err(()) => return Err(Deny::Directory),
        }
        let Some(now) = whole(p.now) else { return Err(Deny::Unknown) };
        let _held = lock(&night)?;
        let through = match read_latch(&night) {
            Ok(t) => self.through.max(t),
            // A latch that is not ours voids what was confirmed so far, once: it is written again.
            Err(()) => {
                self.latch(&night, now);
                self.withdraw(&night, now, Deny::Revoked);
                return Err(Deny::Revoked);
            }
        };
        let bytes = match read_private(&night.join(GRANT), MAX_GRANT) {
            Ok(Some(b)) => b,
            Ok(None) => {
                // No Mac grant: a Library grant a revocation already voided goes (Toby woke while the writer held the
                // lock, or the app stopped before it could remove it).
                if let Some(t) = through {
                    self.withdraw(&night, t, Deny::Revoked);
                }
                return Err(Deny::Missing);
            }
            Err(()) => {
                self.withdraw(&night, now, Deny::Unsafe);
                return Err(Deny::Unsafe);
            }
        };
        let grant = match parse(&bytes) {
            Ok(g) => g,
            Err(d) => {
                self.withdraw(&night, now, d);
                return Err(d);
            }
        };
        match decide(grant, p, through) {
            Ok(_) => {}
            Err(Deny::Unknown) => return Err(Deny::Unknown),
            Err(d) => {
                self.withdraw(&night, grant.confirmed_at.max(through.unwrap_or(0)), d);
                return Err(d);
            }
        }
        // Both grants, always: no pointer is no Library grant.
        match library_dir(&night) {
            Ok(Some(dir)) if library_grant(&dir).is_ok_and(|l| l.is_some_and(|l| pairs(&l, &grant))) => Ok(grant),
            _ => Err(Deny::Library),
        }
    }
    /// Toby is awake: everything confirmed until `now` is void at once. With the writer's lock free both grants go now,
    /// and the latch file is written only if there was a grant entry to void (none: memory only, nothing durable). With
    /// the lock held (the writer racing) the latch goes to disk at once, which needs no lock and which the writer
    /// re-reads before each half. Never waits. Returns false when the lock was held: `finish_revoke` removes them once
    /// it is free.
    pub(crate) fn revoke(&mut self, now: u64) -> bool {
        let night = self.night();
        let through = self.through.map_or(now, |t| t.max(now));
        self.through = Some(through);
        if night_dir(&night) != Ok(true) {
            return true;
        }
        match lock(&night) {
            Ok(_held) => {
                self.withdraw(&night, through, Deny::Revoked);
                true
            }
            Err(Deny::Busy) => {
                self.latch(&night, through);
                false
            }
            Err(d) => {
                self.latch(&night, through);
                eprintln!("indexing sleep: revoked; the grants were not removed ({})", d.words());
                true
            }
        }
    }
    /// Removes what the known revocation voids if the writer's lock is free. False only while the lock is held.
    pub(crate) fn finish_revoke(&mut self) -> bool {
        let night = self.night();
        let Some(through) = self.through else { return true };
        if night_dir(&night) != Ok(true) {
            return true;
        }
        match lock(&night) {
            Ok(_held) => {
                self.withdraw(&night, through, Deny::Revoked);
                true
            }
            Err(Deny::Busy) => false,
            Err(d) => {
                eprintln!("indexing sleep: revoked; the grants were not removed ({})", d.words());
                true
            }
        }
    }
    /// Moves `through` up to at least `through` (never down), in memory and on disk.
    fn latch(&mut self, night: &Path, through: u64) {
        let on_disk = read_latch(night).ok().flatten();
        let t = [self.through, on_disk, Some(through)].into_iter().flatten().max().unwrap_or(through);
        self.through = Some(t);
        if on_disk != Some(t) {
            if let Err(e) = write_latch(night, t) {
                eprintln!("indexing sleep: the revocation is kept in memory only ({e})");
            }
        }
    }
    /// Latches `through` and removes both grants it voids. Under the lock. With no grant entry on either side there is
    /// nothing to void: `through` moves in memory only and nothing is written.
    fn withdraw(&mut self, night: &Path, through: u64, why: Deny) {
        let library_dir = library_dir(night).ok().flatten();
        let entry = |p: PathBuf| std::fs::symlink_metadata(p).is_ok_and(|m| !m.file_type().is_dir());
        if !entry(night.join(GRANT)) && !library_dir.as_ref().is_some_and(|d| entry(d.join(LIBRARY_GRANT))) {
            self.through = Some(self.through.map_or(through, |t| t.max(through)));
            return;
        }
        self.latch(night, through);
        let through = self.through.unwrap_or(through);
        let own = remove_void(night, GRANT, MAX_GRANT, through, |b| parse(b).ok().map(|g| g.confirmed_at));
        let library = match library_dir {
            Some(dir) => remove_void(&dir, LIBRARY_GRANT, MAX_LIBRARY_GRANT, through, |b| {
                object::<LibraryGrant>(b).filter(|l| l.by == BY).map(|l| l.confirmed_at)
            }),
            _ => false,
        };
        if own || library {
            eprintln!("indexing sleep: grant withdrawn ({}){}", why.words(), if library { "; the Library's too" } else { "" });
        }
    }
}

/// The process's gates, one per data folder: the embedding thread, the compactor and the voice hook share them.
struct Slot {
    gate: Gate,
    checked: Option<(Instant, Result<Grant, Deny>)>,
    told: Option<Result<u64, Deny>>,
}
fn slots() -> &'static Mutex<HashMap<PathBuf, Slot>> {
    static SLOTS: OnceLock<Mutex<HashMap<PathBuf, Slot>>> = OnceLock::new();
    SLOTS.get_or_init(Default::default)
}
/// The verdict for `data`, checked at most every `RECHECK` and at once when a grant it allowed reaches its expiry.
/// While the writer holds the lock it denies (`Busy`): nothing allowed earlier carries over. Changes are logged once.
pub(crate) fn verdict(data: &Path) -> Result<Grant, Deny> {
    verdict_with(data, unix_now(), &Probe::system)
}
fn verdict_with(data: &Path, now: f64, probe: &dyn Fn() -> Probe) -> Result<Grant, Deny> {
    let mut slots = slots().lock().unwrap_or_else(|e| e.into_inner());
    let slot = slots.entry(data.to_path_buf()).or_insert_with(|| Slot { gate: Gate::new(data), checked: None, told: None });
    if let Some((at, v)) = slot.checked {
        let live = match v {
            Ok(g) => now < g.expires_at as f64,
            Err(_) => true,
        };
        if live && at.elapsed() < RECHECK {
            return v;
        }
    }
    let v = slot.gate.check(probe());
    slot.checked = Some((Instant::now(), v));
    let key = v.map(|g| g.confirmed_at);
    if slot.told != Some(key) {
        slot.told = Some(key);
        match v {
            Ok(g) => eprintln!("background indexing: on (the user's sleep confirmed at {}, until {})", g.confirmed_at, g.expires_at),
            Err(d) => eprintln!("background indexing: waiting ({})", d.words()),
        }
    }
    v
}
/// `embeddings::revoke_indexing_sleep`: returns at once. With the writer's lock held, a short-lived thread removes both
/// grants as soon as it is free (every 50 ms for `REVOKE_RETRY`); the latch voids them meanwhile and after a restart.
pub(crate) fn revoke(data: &Path) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let done = {
        let mut slots = slots().lock().unwrap_or_else(|e| e.into_inner());
        let slot = slots.entry(data.to_path_buf()).or_insert_with(|| Slot { gate: Gate::new(data), checked: None, told: None });
        let done = slot.gate.revoke(now);
        slot.checked = None;
        done
    };
    if done {
        return;
    }
    let data = data.to_path_buf();
    let spawned = std::thread::Builder::new().name("heimdall-sleep-revoke".into()).spawn(move || {
        let until = Instant::now() + REVOKE_RETRY;
        while Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
            let mut slots = slots().lock().unwrap_or_else(|e| e.into_inner());
            let Some(slot) = slots.get_mut(&data) else { return };
            if slot.gate.finish_revoke() {
                slot.checked = None;
                return;
            }
        }
        eprintln!("indexing sleep: the grant writer kept its lock; both grants go at the next check");
    });
    if let Err(e) = spawned {
        eprintln!("indexing sleep: no retry thread ({e}); both grants go at the next check");
    }
}
#[cfg(test)]
fn forget(data: &Path) {
    if let Some(slot) = slots().lock().unwrap_or_else(|e| e.into_inner()).get_mut(data) {
        slot.checked = None;
    }
}

#[cfg(target_os = "macos")]
fn idle_seconds() -> Option<f64> {
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventSourceSecondsSinceLastEventType(state: i32, event_type: u32) -> f64;
    }
    // SAFETY: pure queries for any input type (!0): the login session's combined state (0) and the hardware's (1).
    let (session, hardware) = unsafe { (CGEventSourceSecondsSinceLastEventType(0, !0u32), CGEventSourceSecondsSinceLastEventType(1, !0u32)) };
    [session, hardware].iter().all(|s| s.is_finite() && *s >= 0.0).then(|| session.min(hardware))
}
#[cfg(not(target_os = "macos"))]
fn idle_seconds() -> Option<f64> {
    None
}
#[cfg(target_os = "macos")]
fn boot_time() -> Option<f64> {
    let mut tv = libc::timeval { tv_sec: 0, tv_usec: 0 };
    let mut size = std::mem::size_of::<libc::timeval>();
    // SAFETY: kern.boottime is one struct timeval; the size is passed and checked.
    let n = unsafe { libc::sysctlbyname(c"kern.boottime".as_ptr(), (&mut tv as *mut libc::timeval).cast(), &mut size, std::ptr::null_mut(), 0) };
    (n == 0 && size == std::mem::size_of::<libc::timeval>() && tv.tv_sec > 0).then(|| tv.tv_sec as f64 + f64::from(tv.tv_usec) / 1e6)
}
#[cfg(not(target_os = "macos"))]
fn boot_time() -> Option<f64> {
    None
}

#[cfg(test)]
#[path = "sleep_tests.rs"]
mod tests;
