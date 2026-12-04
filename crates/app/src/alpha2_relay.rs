//! ---- public-t3 (t3pub/edition, 28 Nov) ---- The first launch of the relay-only public edition over an alpha.2
//! profile (docs/editions.md, "The public edition becomes relay-only"; "an update shouldn't break
//! it. Heimdall T3 is not a new edition. It's just an update that removes a lot of old stuff").
//!
//! - The agent setting moves to the relay in memory only (`Settings::t3native_normalize`, `Kept`): the file keeps
//!   alpha.2's own values, so alpha.2 put back reads its own choice.
//! - The old built-in agent's conversation (Pi's session) is carried into the journal, the relay-only agent's record,
//!   with the switchover's salvage (`heimdall_journal::salvage`), before the journal's writer opens. Idempotent: the
//!   salvage merges by key, and a stamp (`<data>/migrations/alpha2-relay.json`) skips a session already carried at the
//!   same size and time. After a rollback, the next update carries only the entries alpha.2 wrote since (`new_lines`):
//!   what was carried once is never read again, so a range the user had the journal forget cannot come back.
//! - Not carried: input still waiting in Pi's spool (`pi-spool.sqlite`) that its session never took. It stays there.
//! - Nothing alpha.2 wrote is changed, moved or deleted: Pi's session, its pointer, spools and settings stay as they
//!   were. Everything new is in files alpha.2 never reads (`journal/`, `migrations/`).
//!
//! Called from `main` when the build is `public` + `relay-only` (`edition::PUBLIC && edition::RELAY_ONLY`); the
//! functions are plain file work, tested in every build.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The stamp of the last carried session (alpha.2 never reads it).
pub const STAMP: &str = "migrations/alpha2-relay.json";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    /// The Pi session carried (as `pi_session::session_path` named it).
    pub session: PathBuf,
    pub bytes: u64,
    /// Its modification time, ns since the epoch.
    pub modified_ns: u128,
    /// The newest entry's timestamp carried (Pi's ISO-8601 UTC string, compared as text).
    #[serde(default)]
    pub last_entry: String,
    /// Records written into the journal from it, this time.
    pub records: usize,
    /// Source lines that did not parse (kept nowhere; counted).
    pub unreadable: usize,
    /// What the file said about the agent when it was carried: alpha.2's `agent_relay` and `agent_model`, as written.
    pub alpha2_agent: serde_json::Value,
    /// When (ms since the epoch).
    pub at_ms: u64,
}

/// What `run` did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// No session file (a blank profile, or one whose agent never ran).
    NoSession,
    /// The session was carried already at this size and time.
    Done,
    /// Carried now: records written.
    Carried(usize),
}

/// The session file's size and modification time, if it has any content.
fn identity_of(path: &Path) -> Option<(u64, u128)> {
    let meta = std::fs::metadata(path).ok().filter(|m| m.is_file() && m.len() > 0)?;
    let modified = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    Some((meta.len(), modified))
}

fn read_stamp(data: &Path) -> Option<Stamp> {
    serde_json::from_slice(&std::fs::read(data.join(STAMP)).ok()?).ok()
}

/// alpha.2's own agent keys as the file has them (nothing parsed into this build's settings).
fn alpha2_agent(data: &Path) -> serde_json::Value {
    let file: serde_json::Value = std::fs::read(data.join("settings.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    serde_json::json!({"agent_relay": file.get("agent_relay"), "agent_model": file.get("agent_model")})
}

fn timestamp(line: &[u8]) -> Option<String> {
    serde_json::from_slice::<serde_json::Value>(line).ok()?["timestamp"].as_str().map(str::to_owned)
}

/// The newest timestamp in a session file (empty: none).
fn last_entry(path: &Path) -> std::io::Result<String> {
    use std::io::BufRead;
    let mut last = String::new();
    for line in std::io::BufReader::new(std::fs::File::open(path)?).split(b'\n') {
        if let Some(t) = timestamp(&line?).filter(|t| *t > last) { last = t; }
    }
    Ok(last)
}

/// The lines of `session` that `stamp` has not carried: after its size when it is the same file grown (Pi only
/// appends), else (another session file, or one rewritten shorter) the entries newer than its newest one.
fn new_lines(session: &Path, bytes: u64, stamp: &Stamp) -> std::io::Result<Vec<u8>> {
    use std::io::BufRead;
    let grown = stamp.session == session && bytes >= stamp.bytes;
    let (mut at, mut out) = (0u64, Vec::new());
    for line in std::io::BufReader::new(std::fs::File::open(session)?).split(b'\n') {
        let line = line?;
        // Review 1203 #7: a line not wholly inside the carried bytes (Pi was mid-write: no newline yet) is taken again
        // once it is whole; salvage merges by key, so a line taken twice is kept once.
        if if grown { at + line.len() as u64 + 1 > stamp.bytes } else { timestamp(&line).is_some_and(|t| t > stamp.last_entry) } {
            out.extend_from_slice(&line);
            out.push(b'\n');
        }
        at += line.len() as u64 + 1;
    }
    Ok(out)
}

/// Carries the alpha.2 profile's Pi session in `data` into `data`'s journal, once per session state. Must run before
/// the journal's writer opens (`record::open`): the salvage takes the journal's lock and refuses a live writer.
pub fn run(data: &Path) -> Result<Outcome> {
    let session = crate::pi_session::session_path(data);
    let Some((bytes, modified_ns)) = identity_of(&session) else { return Ok(Outcome::NoSession) };
    let stamp = read_stamp(data);
    if stamp.as_ref().is_some_and(|s| s.session == session && s.bytes == bytes && s.modified_ns == modified_ns) {
        return Ok(Outcome::Done);
    }
    let mut last = last_entry(&session).with_context(|| format!("reading {}", session.display()))?;
    // A second carry reads a private copy of the new lines only, deleted whatever happens.
    let part = data.join("migrations").join(format!(".alpha2-new-{}.jsonl", std::process::id()));
    let source = match &stamp {
        None => session.clone(),
        Some(s) => {
            last = last.max(s.last_entry.clone());
            let new = new_lines(&session, bytes, s).with_context(|| format!("reading {}", session.display()))?;
            crate::settings::private_write(&part, &new)?;
            part.clone()
        }
    };
    let sink = heimdall_journal::images::DirImages(data.join("journal").join("images"));
    let mut report = heimdall_journal::salvage::Report::default();
    // Night 1203 (VM run B): alpha.2 labelled the user's lines with the name from Setup.
    let names: Vec<String> = crate::settings::Settings::load(&data.join("settings.json")).ok().map(|s| s.identity.user_name).into_iter().collect();
    let read = heimdall_journal::salvage::with_owner_names(&names, || heimdall_journal::salvage::pi_session(&source, &sink, &mut report));
    if stamp.is_some() { let _ = std::fs::remove_file(&part); }
    let records = read.with_context(|| format!("reading {}", session.display()))?;
    let n = records.len();
    if n > 0 { heimdall_journal::salvage::write(data, records).context("writing the journal")?; }
    let stamp = Stamp { session, bytes, modified_ns, last_entry: last, records: n, unreadable: report.unreadable, alpha2_agent: alpha2_agent(data), at_ms: heimdall_journal::wall_ms() };
    let path = data.join(STAMP);
    std::fs::create_dir_all(path.parent().expect("the stamp has a folder"))?;
    crate::settings::private_write(&path, &serde_json::to_vec_pretty(&stamp)?)?;
    Ok(Outcome::Carried(n))
}

/// `run` at launch, its outcome in the log; never stops the launch (the conversation stays in Pi's file either way).
pub fn at_launch(data: &Path) {
    let started = std::time::Instant::now();
    match run(data) {
        Ok(Outcome::NoSession) => {}
        Ok(Outcome::Done) => {}
        Ok(Outcome::Carried(n)) => eprintln!("alpha.2 migration: the built-in agent's conversation carried into the journal ({n} records, {} ms); its files are kept as they were", started.elapsed().as_millis()),
        Err(e) => eprintln!("alpha.2 migration: the built-in agent's conversation not carried yet (tried again at the next launch; its files are kept as they were): {e:#}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small alpha.2-shaped profile: settings with the built-in agent, Pi's session behind its pointer, a spool.
    fn alpha2_profile(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let sessions = dir.join("agent/sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let session = sessions.join("2026-11-14T10-00-00-000Z_s.jsonl");
        let lines = [
            r#"{"type":"session","id":"s","timestamp":"2026-11-14T10:00:00.000Z","cwd":"/Users/a"}"#,
            r#"{"type":"message","id":"m1","parentId":null,"timestamp":"2026-11-14T10:00:01.000Z","message":{"role":"user","content":[{"type":"text","text":"[Heard: Mic] [me] what is the weather"}],"timestamp":1763114401000}}"#,
            r#"{"type":"message","id":"m2","parentId":"m1","timestamp":"2026-11-14T10:00:03.000Z","message":{"role":"assistant","content":[{"type":"text","text":"Sunny and cold."}],"timestamp":1763114403000}}"#,
        ];
        std::fs::write(&session, lines.join("\n") + "\n").unwrap();
        std::fs::write(dir.join("agent/active-session.json"), serde_json::to_vec(&session).unwrap()).unwrap();
        std::fs::write(dir.join("settings.json"), br#"{"agent_relay":false,"agent_model":{"api":{"provider":"anthropic","id":"claude-haiku-5-5"}},"dry_run":false}"#).unwrap();
        std::fs::write(dir.join("pi-spool.sqlite"), b"spool").unwrap();
        ["agent/active-session.json", "settings.json", "pi-spool.sqlite"].iter().map(|p| dir.join(p)).chain([session])
            .map(|p| { let b = std::fs::read(&p).unwrap(); (p, b) }).collect()
    }

    fn journal_lines(dir: &Path) -> usize {
        let j = heimdall_journal::Journal::open(dir);
        j.days().unwrap().into_iter().map(|d| j.day(d).unwrap().records.len()).sum()
    }

    /// alpha.2's conversation reaches the journal; every file alpha.2 wrote is byte for byte as it was, so alpha.2
    /// put back reads its own profile.
    #[test]
    fn alpha2_profile_conversation_is_carried_and_its_files_are_untouched() {
        let d = tempfile::tempdir().unwrap();
        let before = alpha2_profile(d.path());
        assert!(matches!(run(d.path()).unwrap(), Outcome::Carried(n) if n >= 2));
        assert!(journal_lines(d.path()) >= 2, "the heard line and the answer are in the journal");
        for (p, bytes) in &before { assert_eq!(&std::fs::read(p).unwrap(), bytes, "{} untouched", p.display()); }
        let stamp = read_stamp(d.path()).unwrap();
        assert_eq!(stamp.alpha2_agent["agent_relay"], false, "alpha.2's own agent choice is recorded as it was");
    }

    /// A second launch carries nothing again; a session alpha.2 grew after a rollback is carried on the next update,
    /// merged by key (no duplicates).
    #[test]
    fn alpha2_migration_is_idempotent_and_takes_a_grown_session_again() {
        let d = tempfile::tempdir().unwrap();
        alpha2_profile(d.path());
        assert!(matches!(run(d.path()).unwrap(), Outcome::Carried(_)));
        let first = journal_lines(d.path());
        assert_eq!(run(d.path()).unwrap(), Outcome::Done);
        // Back on alpha.2: one more turn.
        let session = crate::pi_session::session_path(d.path());
        let mut f = std::fs::OpenOptions::new().append(true).open(&session).unwrap();
        use std::io::Write;
        writeln!(f, r#"{{"type":"message","id":"m3","parentId":"m2","timestamp":"2026-11-15T09:00:00.000Z","message":{{"role":"user","content":[{{"type":"text","text":"[Heard: Mic] [me] and tomorrow"}}],"timestamp":1763197200000}}}}"#).unwrap();
        drop(f);
        assert!(matches!(run(d.path()).unwrap(), Outcome::Carried(_)));
        assert_eq!(journal_lines(d.path()), first + 1, "the new turn once, the old ones not twice");
    }

    /// Review 1203 #7: the first carry found alpha.2's last line half written (Pi stopped mid-write); once alpha.2
    /// finishes it, the next carry takes it.
    #[test]
    fn alpha2_half_written_last_line_is_carried_once_whole() {
        let d = tempfile::tempdir().unwrap();
        alpha2_profile(d.path());
        let session = crate::pi_session::session_path(d.path());
        let old = std::fs::read_to_string(&session).unwrap();
        let line = r#"{"type":"message","id":"m3","parentId":"m2","timestamp":"2026-11-15T09:00:00.000Z","message":{"role":"user","content":[{"type":"text","text":"[Heard: Mic] [me] and tomorrow"}],"timestamp":1763197200000}}"#;
        std::fs::write(&session, format!("{old}{}", &line[..40])).unwrap();
        run(d.path()).unwrap();
        let first = journal_lines(d.path());
        std::fs::write(&session, format!("{old}{line}\n")).unwrap();
        assert!(matches!(run(d.path()).unwrap(), Outcome::Carried(_)));
        assert_eq!(journal_lines(d.path()), first + 1, "the finished line once");
        let stamp = Stamp { session: session.clone(), bytes: old.len() as u64 + 40, ..Default::default() };
        let taken = new_lines(&session, (old.len() + line.len() + 1) as u64, &stamp).unwrap();
        assert_eq!(String::from_utf8(taken).unwrap(), format!("{line}\n"), "only the unfinished line, whole");
    }

    /// A record taken out of the journal (a forget) does not come back when alpha.2, put back, grows its session (the
    /// same file, or a new one that starts from the old conversation) and the update runs again.
    #[test]
    fn alpha2_second_update_never_brings_back_a_forgotten_record() {
        let d = tempfile::tempdir().unwrap();
        alpha2_profile(d.path());
        run(d.path()).unwrap();
        // Forget: every day file emptied, as a journal forget of the whole range leaves it.
        fn empty(dir: &Path) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                if e.path().is_dir() { empty(&e.path()) } else if e.path().extension().is_some_and(|x| x == "jsonl") { std::fs::write(e.path(), b"").unwrap() }
            }
        }
        empty(&d.path().join("journal"));
        assert_eq!(journal_lines(d.path()), 0);
        let session = crate::pi_session::session_path(d.path());
        let old = std::fs::read_to_string(&session).unwrap();
        let new = r#"{"type":"message","id":"m9","parentId":"m2","timestamp":"2026-11-15T09:00:00.000Z","message":{"role":"user","content":[{"type":"text","text":"[Heard: Mic] [me] and tomorrow"}],"timestamp":1763197200000}}"#;
        std::fs::write(&session, format!("{old}{new}\n")).unwrap();
        run(d.path()).unwrap();
        assert_eq!(journal_lines(d.path()), 1, "only the entry alpha.2 wrote since");
        // Another session file holding the whole conversation again, and one newer entry.
        let other = session.with_file_name("2026-11-16T08-00-00-000Z_t.jsonl");
        std::fs::write(&other, format!("{old}{new}\n{}\n", new.replace("m9", "m10").replace("2026-11-15T09", "2026-11-16T09"))).unwrap();
        std::fs::write(d.path().join("agent/active-session.json"), serde_json::to_vec(&other).unwrap()).unwrap();
        run(d.path()).unwrap();
        assert_eq!(journal_lines(d.path()), 2, "only the newer entry of the new file");
        assert!(std::fs::read_dir(d.path().join("migrations")).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().contains("new-")), "no copy left");
    }

    /// A blank profile (or one whose agent never ran) has nothing to carry and gets no journal or stamp from this.
    #[test]
    fn alpha2_migration_of_a_blank_profile_does_nothing() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(run(d.path()).unwrap(), Outcome::NoSession);
        assert!(!d.path().join(STAMP).exists() && !d.path().join("journal").exists());
    }

    /// The journal's writer already open (another Heimdall, a salvage): nothing is written, nothing stamped, and the
    /// next launch tries again.
    #[test]
    fn alpha2_migration_under_a_live_journal_writer_waits_for_the_next_launch() {
        let d = tempfile::tempdir().unwrap();
        alpha2_profile(d.path());
        let _held = heimdall_journal::writer::lock_journal(&d.path().join("journal")).unwrap();
        assert!(run(d.path()).is_err());
        assert!(!d.path().join(STAMP).exists());
        drop(_held);
        assert!(matches!(run(d.path()).unwrap(), Outcome::Carried(_)));
    }
}
