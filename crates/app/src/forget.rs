//! Forgetting a window of the archive (`heimdall_archive::forget`; docs/archive.md, "Forget a range"): the agent's
//! `forget_range` tool, the command line (`Heimdall --forget-range`), and the requests that command leaves for the
//! running app when it names the real profile.
//!
//! On the real profile only the running app forgets: its recorder writes the open epoch, and a forget from another
//! process would close that epoch under it. So the command refuses the real profile unless it hands the job to the app
//! (`--via-app`): it writes one request into `<data>/forget/requests/`, the app takes it on its settings tick
//! (`serve_requests`), runs it on a thread of its own and writes counts into `<data>/forget/results/`. A lab store
//! (`--data-dir DIR`, not the real profile) is forgotten in the command's own process.
//!
//! Only counts come back. Relay files are hashed to verify ownership before removal.
use agent::mcp_contract::wall_ns;
use anyhow::{anyhow, bail, ensure, Context, Result};
use heimdall_archive::forget::{self, Kind, Report, Request};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

/// Who asked, as the journal (`forgotten_ranges.asked_by`) keeps it: a role, never words.
pub const BY_AGENT: &str = "owner, through the agent";
pub const BY_COMMAND: &str = "owner, through the command line";
pub const BY_LAB: &str = "lab command";
/// The MCP connection closes after 75 s: a forget still running then goes on and the agent hears so.
pub const ANSWER_WITHIN: Duration = Duration::from_secs(50);
/// A request the app has not taken in this long: Heimdall is not running.
const TAKEN_WITHIN: Duration = Duration::from_secs(30);
/// The longest the command waits for the app's result.
const RESULT_WITHIN: Duration = Duration::from_secs(15 * 60);

/// The window in local time, as a line starts: "17 Nov 20:42:00–20:55:00".
pub fn window(start: u64, end: u64) -> String {
    let local = |ns: u64| {
        chrono::DateTime::from_timestamp((ns / 1_000_000_000) as i64, (ns % 1_000_000_000) as u32)
            .map(|t| t.with_timezone(&chrono::Local))
    };
    match (local(start), local(end)) {
        (Some(a), Some(b)) if a.date_naive() == b.date_naive() => format!("{}–{}", a.format("%-d %b %H:%M:%S"), b.format("%H:%M:%S")),
        (Some(a), Some(b)) => format!("{}–{}", a.format("%-d %b %H:%M:%S"), b.format("%-d %b %H:%M:%S")),
        _ => format!("{start}–{end} ns"),
    }
}
fn kinds_of(value: &Value) -> Result<Vec<Kind>> {
    let mut kinds = vec![];
    for k in value.as_array().into_iter().flatten() {
        kinds.push(Kind::parse(k.as_str().context("kinds: names, such as screen")?)?);
    }
    Ok(kinds)
}
/// What a `forget_range` call's receipt keeps: the window and kinds, never the owner's words.
pub fn receipt_body(args: &Value) -> String {
    json!({"start":args["start"],"end":args["end"],"kinds":args["kinds"],"dry_run":args["dry_run"]}).to_string()
}

fn consent(kinds:&[Kind],words:&str,recent:&[String])->std::result::Result<(),&'static str> {
    if kinds.contains(&Kind::All) {heimdall_computer::asks::asks_to_forget_all(words,recent)}
    else {heimdall_computer::asks::asks_to_forget(words,recent)}
}

/// The agent's `forget_range` (mcp_actions.rs), its arguments checked by the contract. A dry run counts; a forget needs
/// `owner_asked` quoting one of the owner's `recent` lines that asks to delete or forget footage. Counts only.
pub fn tool(root: &Path, args: &Value, recent: &[String]) -> Result<String> {
    let at = |k: &str| wall_ns(args[k].as_str().unwrap_or(""));
    let (start, end) = (at("start")?, at("end")?);
    let request = Request::new(start, end, &kinds_of(&args["kinds"]).map_err(not_forgotten)?, BY_AGENT).map_err(not_forgotten)?;
    if args["dry_run"].as_bool() == Some(true) {
        let r = forget::dry_run(root, &request).map_err(not_forgotten)?;
        return Ok(answer_line(&r, &journal_part(root, &r, &request.kinds)?));
    }
    let words = args["owner_asked"].as_str().map(str::trim).unwrap_or("");
    consent(&request.kinds,words,recent).map_err(|e| {
        anyhow!(
            "NOT_FORGOTTEN: you forget footage only when {} asks; {}",
            agent::identity::user(),
            agent::identity::tokens(e, &agent::identity::current())
        )
    })?;
    let note = chat_note(root, start, end);
    let r = forget::run(root, &request, true).map_err(not_forgotten)?;
    let journal = journal_part(root, &r, &request.kinds);
    // After the journal's part, whatever it did: the phone's chat history is read from both stores as they are now.
    let chat = chat_part(root, &r, note);
    let journal = journal?;
    chat?;
    Ok(answer_line(&r, &journal))
}

// ---- t3native ---- The phone's chat history (`chat_sync`, History v1) keeps, per row it sent, a salted hash and the
// row's time until the phone next asks. A forget erases them at once: the window is noted before the archive forgets
// anything (`chat_sync::note_forget`, so a stop in between is finished at the next start, `resume`), and once the
// archive and the journal forgot it, every day the ledger holds near the window is read again and replaced, the rows
// the forget took leaving as removals the phone gets (`chat_sync::forget`). A dry run never touches it. Only Heimdall
// T3 has the ledger; elsewhere these do nothing.
#[cfg(feature = "t3native")]
fn chat_note(root: &Path, start_ns: u64, end_ns: u64) -> Option<PathBuf> {
    // A note that cannot be written never stops the forget: only a stop before `chat_part` would then wait for the
    // phone's next request.
    crate::chat_sync::note_forget(root.parent()?, start_ns, end_ns).ok().flatten()
}
#[cfg(not(feature = "t3native"))]
fn chat_note(_root: &Path, _start_ns: u64, _end_ns: u64) -> Option<PathBuf> { None }
/// The chat history's part of a forget that ran; an error after it is `PARTLY_FORGOTTEN`, as the journal's.
#[cfg(feature = "t3native")]
fn chat_part(root: &Path, r: &Report, note: Option<PathBuf>) -> Result<()> {
    let data = root.parent().context("the archive has no data folder above it")?;
    let erased = crate::chat_sync::forget(data, r.start_wall_ns, r.end_wall_ns, note.as_deref()).map_err(|e| anyhow!(
        "PARTLY_FORGOTTEN: {}: the archive's part is done ({}), but the phone's chat history may still hold that range's lines: {e:#}. They are removed when this same call runs again, or at Heimdall's next start; do not say it is all forgotten yet",
        window(r.start_wall_ns, r.end_wall_ns),
        r.line()
    ))?;
    if erased.reset || erased.days > 0 {
        let reset = if erased.reset { "; reset it instead (a new epoch, the phone reloads)" } else { "" };
        crate::diagnostics::line("forget", &format!("phone chat history: {} days checked again{reset}", erased.days));
    }
    Ok(())
}
/// names1215 (review 15 Dec): no ledger here; the worker-name store lives in this process alone
/// (`worker_names::persists`), and the window's days go from it.
#[cfg(not(feature = "t3native"))]
fn chat_part(root: &Path, r: &Report, _note: Option<PathBuf>) -> Result<()> {
    if let Some(data) = root.parent() {
        crate::worker_names::forget_window(data, r.start_wall_ns / 1_000_000, r.end_wall_ns.div_ceil(1_000_000));
    }
    Ok(())
}
#[cfg(feature = "t3native")]
fn chat_resume(data: &Path) -> Result<usize> { crate::chat_sync::resume_forgets(data) }
#[cfg(not(feature = "t3native"))]
fn chat_resume(_data: &Path) -> Result<usize> { Ok(0) }
// ---- end t3native ----

/// The journal part of a forget's answer: its line and how many relay files it kept unverified.
#[derive(Debug, Default)]
struct JournalPart {
    text: String,
    unverified_relay_files: usize,
}
/// The archive's line with the journal's part. A relay file without a verified screen capture time is kept, and it may
/// hold footage of the range, so a forget that kept one is never called "Forgotten" (the line says "Partly forgotten"),
/// and a dry run says a forget now would be partial.
fn answer_line(r: &Report, journal: &JournalPart) -> String {
    let line = r.line();
    let line = match line.strip_prefix("Forgotten:") {
        Some(rest) if !r.dry_run && journal.unverified_relay_files > 0 => format!("Partly forgotten:{rest}"),
        _ => line,
    };
    format!("{}: {line}{}", window(r.start_wall_ns, r.end_wall_ns), journal.text)
}
/// The machine-readable counts the command prints: the archive's report and, in Heimdall T3, the relay files kept
/// unverified and whether the forget (or a forget now, for a dry run) is partial because of them.
fn answer_json(r: &Report, journal: &JournalPart) -> Result<String> {
    let mut v = serde_json::to_value(r)?;
    if crate::edition::RELAY_ONLY {
        if let Some(o) = v.as_object_mut() {
            let partial = journal.unverified_relay_files > 0 || r.limitation.is_some() || (!r.dry_run && r.blobs_waiting > 0);
            o.insert("unverified_relay_files_kept".into(), json!(journal.unverified_relay_files));
            o.insert(if r.dry_run { "forget_would_be_partial" } else { "partial" }.into(), json!(partial));
        }
    }
    Ok(serde_json::to_string_pretty(&v)?)
}

// ---- t3native ---- parity gap 8 (21 Nov): Heimdall T3's journal keeps every heard line, reply and tool result, so a
// forget of a range erases its records of the forgotten kinds in that range too (`JournalWriter::forget`), after the
// archive's own forget. The journal follows the archive's kinds (Toby's history, 21 Nov): `screen`, the default and
// only kind, takes only screen-derived records (`heimdall_journal::screen`: screenshots, looks, screen reads, gaze and
// the journal-folder images they named), never his heard words, messages or the agents' replies, as the archive keeps
// audio and the transcript. The journal sits beside the archive: `<data>/journal` for the archive `<data>/archive`.
// Only Heimdall T3 keeps a journal; the other editions' lines are unchanged.
/// The forget line's journal part (" · 12 journal records, 3 journal screenshots"), empty outside Heimdall T3. Round 3
/// review (opus S3, sol S2): a journal step that fails after the archive's forget is an error saying so (`PARTLY_FORGOTTEN`),
/// never a success line, so the call's receipt is not marked done and the same call runs it again; Heimdall T3's next
/// start finishes it too (`resume`). A dry run notes it in its line.
fn journal_part(archive_root: &Path, r: &Report, kinds: &[Kind]) -> Result<JournalPart> {
    if !crate::edition::RELAY_ONLY { return Ok(JournalPart::default()); }
    let part = |f: &JournalForgot, text: String| JournalPart { text, unverified_relay_files: f.unknown_relay_files };
    match forget_journal(archive_root, r.start_wall_ns, r.end_wall_ns, kinds, r.dry_run, r.range_id) {
        // Round 3 review (opus N6): T3's own thread store and the coding agents' transcripts keep what they were shown;
        // Heimdall cannot forget those, and says so.
        Ok(f) if r.dry_run => Ok(part(&f, f.line(true))),
        Ok(f) => Ok(part(&f, format!("{}. T3 and the coding agents keep their own copies of what they were shown", f.line(false)))),
        Err(e) if r.dry_run => Ok(JournalPart { text: format!(" \u{b7} the journal could not be counted: {e:#}"), ..Default::default() }),
        Err(e) => Err(anyhow!(
            "PARTLY_FORGOTTEN: {}: the archive's part is done ({}), but Heimdall's journal still holds copies of that footage: {e:#}. They are removed when this same call runs again, or at Heimdall's next start; do not say it is all forgotten yet",
            window(r.start_wall_ns, r.end_wall_ns),
            r.line()
        )),
    }
}
/// What the journal part of a forget removed: its records, the journal folder's images, the journal's screenshots in the
/// archive's image store, and the screenshots handed to the relay as files.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct JournalForgot {
    pub observations: usize,
    pub records: usize,
    pub images: usize,
    pub archive_images: u64,
    pub relay_images: usize,
    pub unknown_relay_files: usize,
}
impl JournalForgot {
    /// `dry_run`: the counts are what a forget now would take, and the relay files it would keep make it partial.
    fn line(&self, dry_run: bool) -> String {
        let n = |k: usize, one: &str, many: &str| format!("{k} {}", if k == 1 { one } else { many });
        let shots = self.images + self.archive_images as usize + self.relay_images;
        let images = if shots == 0 { String::new() } else { format!(", {}", n(shots, "journal screenshot", "journal screenshots")) };
        let extra=if self.observations>0 {format!(", {} spool observations",self.observations)} else {String::new()};
        let files = n(self.unknown_relay_files, "relay file", "relay files");
        let unknown = if self.unknown_relay_files == 0 {
            String::new()
        } else if dry_run {
            format!(". A forget now would keep {files} without a verified screen capture time, so it would be partial")
        } else {
            format!(". Kept {files} without a verified screen capture time; they may still hold footage of this range, so it is not all forgotten")
        };
        format!(" \u{b7} {}{images}{extra}{unknown}", n(self.records, "journal record", "journal records"))
    }
}
/// Which journal records a forget of `kind` takes: the screen's (`heimdall_journal::screen`, the writer's forget).
fn journal_kind(kind: &Kind) -> bool {
    match kind {
        Kind::Screen | Kind::All => true,
    }
}
/// Erases (or counts, `dry_run`) the journal's records of `kinds` whose footage lies in `[start_ns, end_ns)` through this
/// process's one journal writer, then the journal's screenshots in the archive's image store (as part of the archive's
/// forget `range_id`) and the relay's screenshot files of the range (`<data>/emergency/images`), and marks the range done.
pub fn forget_journal(archive_root: &Path, start_ns: u64, end_ns: u64, kinds: &[Kind], dry_run: bool, range_id: Option<i64>) -> Result<JournalForgot> {
    let data = archive_root.parent().context("the archive has no data folder above it")?;
    if !kinds.iter().any(journal_kind) { return Ok(Default::default()); }
    let relay = heimdall_emergency::relay_images::forget(data, start_ns, end_ns, dry_run).context("forget relay images")?;
    let mut out = journal_records(archive_root, start_ns, end_ns, kinds, dry_run, range_id)?;
    out.relay_images = relay.matched;
    out.unknown_relay_files = relay.unknown;
    Ok(out)
}

fn journal_records(archive_root: &Path, start_ns: u64, end_ns: u64, kinds: &[Kind], dry_run: bool, range_id: Option<i64>) -> Result<JournalForgot> {
    let data = archive_root.parent().context("the archive has no data folder above it")?;
    let mut out = JournalForgot::default();
    if kinds.contains(&Kind::All) {
        for name in ["relay-spool.sqlite","pi-spool.sqlite"] {
            out.observations += agent::forget_observations(&data.join(name),start_ns.div_ceil(1_000_000),end_ns.div_ceil(1_000_000),dry_run)?;
        }
    }
    if !data.join("journal").is_dir() { return Ok(out); }
    let w = crate::record::writer(data)?;
    let (from_ms, to_ms) = (start_ns / 1_000_000, end_ns.div_ceil(1_000_000));
    let f = w.forget_inputs(from_ms, to_ms, dry_run,kinds.contains(&Kind::All))?;
    out.records = f.records;
    out.images = f.images;
    out.archive_images = heimdall_archive::forget::forget_images(archive_root, &f.archive_images, start_ns, end_ns, range_id, dry_run)?.rows;
    if !dry_run { w.forget_done(from_ms, to_ms)?; }
    Ok(out)
}
/// Heimdall T3's start (`journal_t3n::attach`): the archive's forgets the journal has not applied (a crash between the
/// two stores, a journal step that failed, a forget the installed Heimdall made before the switchover) and the journal's
/// own unfinished ones are run now, so a forgotten range never stays in the journal; then the phone's chat history
/// erases every forget it was not erased for (`chat_resume`), from the stores as the journal's part left them.
pub fn resume(data: &Path) -> Result<usize> {
    let journal = resume_journal(data);
    let chat = chat_resume(data);
    Ok(journal? + chat?)
}
fn resume_journal(data: &Path) -> Result<usize> {
    let archive_root = data.join("archive");
    let w = crate::record::writer(data)?;
    let cleanup=heimdall_archive::forget::resume_cleanup(&archive_root);
    let known = w.forgotten_ranges();
    let screen = heimdall_archive::forget::screen_ranges(&archive_root)?;
    let all = heimdall_archive::forget::ranges_of(&archive_root,Kind::All)?;
    // Journal recovery rounds out to milliseconds. Relay files must only use the
    // exact archive ranges, even when two forgets share a journal millisecond.
    let windows: Vec<_> = screen.iter().chain(&all).copied().collect();
    heimdall_emergency::relay_images::forget_ranges(data, &windows, false)?;
    let mut todo: Vec<(u64, u64)> = screen
        .into_iter()
        .filter(|(a, b)| !known.contains(&(a / 1_000_000, b.div_ceil(1_000_000))))
        .collect();
    todo.extend(w.forgets_pending().into_iter().map(|(a, b)| (a * 1_000_000, b * 1_000_000)));
    todo.extend(all.iter().copied().filter(|(a,b)| !w.inputs_forgotten(a/1_000_000,b.div_ceil(1_000_000))));
    todo.sort_unstable();
    todo.dedup();
    for (a, b) in &todo {
        let kind=if all.contains(&(*a,*b)) {Kind::All} else {Kind::Screen};
        journal_records(&archive_root, *a, *b, &[kind], false, None)?;
    }
    cleanup?;
    Ok(todo.len())
}
// ---- end t3native ----
fn not_forgotten(e: anyhow::Error) -> anyhow::Error {
    if e.to_string().starts_with("PARTLY_FORGOTTEN:") {return e}
    anyhow!("NOT_FORGOTTEN: {e:#}")
}

// ---- the command line ----

#[derive(Debug, Default, PartialEq)]
struct Command {
    start: Option<String>,
    end: Option<String>,
    kinds: Vec<Kind>,
    dry_run: bool,
    collect_only: bool,
    via_app: bool,
    data: Option<PathBuf>,
    owner_asked: Option<String>,
}
const USAGE: &str = "Heimdall --forget-range START END [--kinds screen|all] [--dry-run] (--data-dir LAB_DIR | --via-app [--owner-asked WORDS])\n       Heimdall --forget-range --collect (--data-dir LAB_DIR | --via-app)\nSTART and END are RFC 3339 times (2026-11-17T20:42:00+01:00) or local ones (2026-11-17T20:42). The real profile is forgotten only by the running app (--via-app); a forget there needs the owner's own words asking for it (--owner-asked). Prints counts only.";
fn parse(rest: &[String]) -> Result<Command> {
    let mut c = Command::default();
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--kinds" => c.kinds = Kind::parse_list(it.next().context("--kinds needs a list, such as screen")?)?,
            "--dry-run" => c.dry_run = true,
            "--collect" => c.collect_only = true,
            "--via-app" => c.via_app = true,
            "--data-dir" => c.data = Some(it.next().context("--data-dir needs a folder")?.into()),
            "--owner-asked" => c.owner_asked = Some(it.next().context("--owner-asked needs the owner's words")?.clone()),
            "--help" | "-h" => bail!("{USAGE}"),
            flag if flag.starts_with("--") => bail!("unknown argument {flag}\n{USAGE}"),
            time if c.start.is_none() => c.start = Some(time.to_owned()),
            time if c.end.is_none() => c.end = Some(time.to_owned()),
            extra => bail!("unexpected {extra}\n{USAGE}"),
        }
    }
    if c.kinds.is_empty() {
        c.kinds.push(Kind::Screen);
    }
    ensure!(c.collect_only || (c.start.is_some() && c.end.is_some()), "give START and END\n{USAGE}");
    ensure!(!(c.collect_only && c.dry_run), "--collect and --dry-run are separate steps");
    ensure!(c.via_app || c.data.is_some(), "name a lab store with --data-dir, or hand the job to the running app with --via-app\n{USAGE}");
    Ok(c)
}
/// `p` with symbolic links resolved, also when it does not exist yet: its nearest existing folder is resolved and the
/// rest appended (on macOS the temporary folder /var is /private/var, and a profile path is compared both ways).
fn canonical(p: &Path) -> PathBuf {
    if let Ok(c) = p.canonicalize() {
        return c;
    }
    match (p.parent(), p.file_name()) {
        (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => canonical(parent).join(name),
        _ => p.to_path_buf(),
    }
}
/// The owner's real profile folders, whatever this process was started with: the profile the pointer (or the legacy
/// folder) names, the legacy folder, and the pointer's own folder.
fn real_profiles() -> Vec<PathBuf> {
    let env = heimdall_home::Env::current();
    let own = heimdall_home::Env { data_override: None, home_override: None, ..env.clone() };
    vec![heimdall_home::resolve_in(&own).data, env.legacy_data(), env.pointer_dir()].iter().map(|p| canonical(p)).collect()
}
/// True when `dir` is, holds or lies inside a real profile.
fn is_real(dir: &Path, real: &[PathBuf]) -> bool {
    let dir = canonical(dir);
    real.iter().any(|p| dir.starts_with(p) || p.starts_with(&dir))
}

/// `Heimdall --forget-range …`: prints the counts (JSON, then one line) and returns.
pub fn cli(rest: &[String]) -> Result<String> {
    let c = parse(rest)?;
    let real = real_profiles();
    let data = match &c.data {
        Some(d) => d.clone(),
        None => crate::settings::default_data()?,
    };
    if !c.via_app {
        ensure!(
            !is_real(&data, &real),
            "{} is the real profile: only the running app forgets there; add --via-app to hand it the job",
            data.display()
        );
    }
    let action = if c.collect_only { "collect" } else if c.dry_run { "dry_run" } else { "forget" };
    let range = match (&c.start, &c.end) {
        (Some(a), Some(b)) => Some((wall_ns(a)?, wall_ns(b)?)),
        _ => None,
    };
    if c.via_app {
        if action == "forget" {
            let words = c.owner_asked.as_deref().map(str::trim).unwrap_or("");
            consent(&c.kinds,words,&[words.to_owned()])
                .map_err(|e| anyhow!("--owner-asked: {}", agent::identity::tokens(e, &agent::identity::current())))?;
        }
        let ask = Ask {
            id: uuid::Uuid::new_v4().to_string(),
            action: action.into(),
            start_wall_ns: range.map_or(0, |r| r.0),
            end_wall_ns: range.map_or(0, |r| r.1),
            kinds: c.kinds.clone(),
            owner_asked: c.owner_asked.clone(),
        };
        let answer = ask_app(&data, &ask)?;
        return match answer.error {
            Some(e) => bail!("{e}"),
            None => Ok(answer.text),
        };
    }
    let root = data.join("archive");
    Ok(run_local(&root, action, range, &c.kinds, BY_LAB)?.text)
}

/// What one forget step printed: the counts as JSON, then their line.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Answer {
    text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}
fn run_local(root: &Path, action: &str, range: Option<(u64, u64)>, kinds: &[Kind], by: &str) -> Result<Answer> {
    if action == "collect" {
        let (collected, waiting) = forget::collect(root)?;
        return Ok(Answer { text: format!("{}\nCollected {collected} blobs; {waiting} still waiting.", json!({"blobs_collected":collected,"blobs_waiting":waiting})), error: None });
    }
    let (start, end) = range.context("a forget needs START and END")?;
    let request = Request::new(start, end, kinds, by)?;
    let text = |report: &Report, journal: &JournalPart| -> Result<String> { Ok(format!("{}\n{}", answer_json(report, journal)?, answer_line(report, journal))) };
    if action == "dry_run" {
        let report = forget::dry_run(root, &request)?;
        let journal = journal_part(root, &report, &request.kinds)?;
        return Ok(Answer { text: text(&report, &journal)?, error: None });
    }
    let note = chat_note(root, start, end);
    let report = forget::run(root, &request, true)?;
    let journal = journal_part(root, &report, &request.kinds);
    let chat = chat_part(root, &report, note);
    let journal = journal?;
    chat?;
    Ok(Answer { text: text(&report, &journal)?, error: None })
}

// ---- requests for the running app ----

/// One job the command hands to the running app.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Ask {
    id: String,
    /// `dry_run`, `forget` or `collect`.
    action: String,
    start_wall_ns: u64,
    end_wall_ns: u64,
    kinds: Vec<Kind>,
    /// The owner's words asking for a forget, checked again by the app; the request file is removed once read.
    #[serde(default)]
    owner_asked: Option<String>,
}
fn requests(data: &Path) -> PathBuf {
    data.join("forget").join("requests")
}
fn results(data: &Path) -> PathBuf {
    data.join("forget").join("results")
}
fn safe_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}
/// Writes the request, waits for the app to take it and answer, and returns the answer.
fn ask_app(data: &Path, ask: &Ask) -> Result<Answer> {
    ensure!(safe_id(&ask.id), "request id");
    let dir = requests(data);
    heimdall_archive::private_dir(&dir)?;
    let file = dir.join(format!("{}.json", ask.id));
    heimdall_archive::atomic_write(&file, &serde_json::to_vec(ask)?)?;
    let answer = results(data).join(format!("{}.json", ask.id));
    let started = Instant::now();
    loop {
        if let Ok(bytes) = std::fs::read(&answer) {
            let _ = std::fs::remove_file(&answer);
            return Ok(serde_json::from_slice(&bytes)?);
        }
        if file.exists() && started.elapsed() >= TAKEN_WITHIN {
            let _ = std::fs::remove_file(&file);
            bail!("Heimdall did not take the request within {} s: it is not running on this profile. Nothing was changed.", TAKEN_WITHIN.as_secs());
        }
        ensure!(started.elapsed() < RESULT_WITHIN, "no answer from Heimdall within {} minutes; check its log", RESULT_WITHIN.as_secs() / 60);
        std::thread::sleep(Duration::from_millis(500));
    }
}

static SERVING: AtomicBool = AtomicBool::new(false);
/// The running app's side (live loop, settings tick): takes the next request, if any, and runs it on a thread of its
/// own against the archive at `session`'s root. One at a time; a request waits while one runs.
pub fn serve_requests(data: &Path, session: &Path) {
    if SERVING.load(Ordering::Acquire) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(requests(data)) else { return };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json") && !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')))
        .collect();
    files.sort();
    let Some(file) = files.into_iter().next() else { return };
    let ask = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice::<Ask>(&b).ok());
    let _ = std::fs::remove_file(&file);
    let Some(ask) = ask.filter(|a| safe_id(&a.id)) else {
        crate::diagnostics::line("forget", &format!("request {} not understood; dropped", file.display()));
        return;
    };
    if SERVING.swap(true, Ordering::AcqRel) {
        return;
    }
    let (data, root) = (data.to_path_buf(), crate::archive::store_root(session));
    let spawned = std::thread::Builder::new().name("heimdall-forget".into()).spawn(move || {
        let answer = serve(&root, &ask).unwrap_or_else(|e| Answer { text: String::new(), error: Some(format!("{e:#}")) });
        crate::diagnostics::line("forget", &format!("{} request done: {}", ask.action, answer.error.as_deref().unwrap_or("counts written")));
        let out = results(&data);
        let written = heimdall_archive::private_dir(&out)
            .and_then(|_| heimdall_archive::atomic_write(&out.join(format!("{}.json", ask.id)), &serde_json::to_vec(&answer)?));
        if let Err(e) = written {
            crate::diagnostics::line("forget", &format!("result not written: {e:#}"));
        }
        SERVING.store(false, Ordering::Release);
    });
    if spawned.is_err() {
        SERVING.store(false, Ordering::Release);
    }
}
fn serve(root: &Path, ask: &Ask) -> Result<Answer> {
    let range = (ask.action != "collect").then_some((ask.start_wall_ns, ask.end_wall_ns));
    match ask.action.as_str() {
        "dry_run" | "collect" => run_local(root, &ask.action, range, &ask.kinds, BY_COMMAND),
        "forget" => {
            let words = ask.owner_asked.as_deref().map(str::trim).unwrap_or("");
            consent(&ask.kinds,words,&[words.to_owned()])
                .map_err(|e| anyhow!("NOT_FORGOTTEN: {}", agent::identity::tokens(e, &agent::identity::current())))?;
            run_local(root, "forget", range, &ask.kinds, BY_COMMAND)
        }
        other => bail!("unknown forget action {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }
    #[test]
    fn the_command_names_a_lab_store_or_hands_the_job_to_the_app() {
        let c = parse(&args("2026-11-17T20:42:00+01:00 2026-11-17T20:55:00+01:00 --kinds screen --dry-run --via-app")).unwrap();
        assert!(c.dry_run && c.via_app && c.kinds == vec![Kind::Screen] && c.end.as_deref() == Some("2026-11-17T20:55:00+01:00"));
        assert!(parse(&args("--collect --data-dir /tmp/lab")).unwrap().collect_only);
        assert!(parse(&args("2026-11-17T20:42 2026-11-17T20:55")).is_err(), "neither a lab store nor the app");
        assert!(parse(&args("2026-11-17T20:42 --via-app")).is_err(), "no end");
        assert!(parse(&args("2026-11-17T20:42 2026-11-17T20:55 --kinds audio --via-app")).is_err(), "only screen");
        assert!(parse(&args("--collect --dry-run --via-app")).is_err());
    }
    #[test]
    fn a_real_profile_is_recognised_through_its_parents_and_children() {
        let t = tempfile::tempdir().unwrap();
        let real = vec![canonical(&t.path().join("profile"))];
        std::fs::create_dir_all(t.path().join("profile/archive")).unwrap();
        std::fs::create_dir_all(t.path().join("lab")).unwrap();
        assert!(is_real(&t.path().join("profile"), &real));
        assert!(is_real(&t.path().join("profile/archive"), &real));
        assert!(is_real(t.path(), &real), "a folder holding the profile");
        assert!(!is_real(&t.path().join("lab"), &real));
        assert!(is_real(&t.path().join("profile/not-made-yet"), &real), "a folder inside it that does not exist yet");
    }
    /// ---- t3native ---- parity gap 8 (21 Nov): in Heimdall T3 a forget also erases the journal's screen-derived records
    /// in the range (and a dry run counts them), and keeps his heard words there (Toby's history, 21 Nov: the journal
    /// follows the archive's kinds); outside it the journal is not touched and the line is unchanged.
    #[test]
    fn a_forget_erases_the_journal_records_in_its_range_in_heimdall_t3() {
        use heimdall_journal::{JournalRead, JournalWrite, Kind as J, Record};
        let t = tempfile::tempdir().unwrap();
        let data = t.path().join("lab-journal");
        let session = data.join("archive").join("session-forget-journal");
        heimdall_archive::video::Writer::open(&session).unwrap();
        let now_ms = heimdall_archive::wall_ns() / 1_000_000;
        let w = crate::record::writer(&data).unwrap();
        let look = json!({"tool": "mcp__heimdall_t3__look"});
        assert!(w.append(Record::at("t3:r:old:call", now_ms - 600_000, J::ToolCall, "agent").data(look.clone())).unwrap());
        assert!(w.append(Record::at("hd:heard", now_ms - 40_000, J::Heard, "toby").text("what's on my screen")).unwrap());
        assert!(w.append(Record::at("t3:r:in:call", now_ms - 30_000, J::ToolCall, "agent").data(look.clone())).unwrap());
        assert!(w.append(Record::at("t3:r:in:result", now_ms - 20_000, J::ToolResult, "tool").data(look)).unwrap());
        w.sync().unwrap();
        let as_time = |ms: u64| chrono::DateTime::from_timestamp((ms / 1000) as i64, 0).unwrap().to_rfc3339();
        let (a, b) = (as_time(now_ms - 60_000), as_time(now_ms + 1000));
        let dir = data.display().to_string();
        let dry = cli(&[a.clone(), b.clone(), "--dry-run".into(), "--data-dir".into(), dir.clone()]).unwrap();
        let done = cli(&[a, b, "--data-dir".into(), dir]).unwrap();
        let keys: Vec<String> = heimdall_journal::Journal::at(data.join("journal")).query(&heimdall_journal::Query::range(now_ms - 86_400_000, now_ms + 86_400_000)).unwrap().into_iter().map(|r| r.key).collect();
        if crate::edition::RELAY_ONLY {
            assert!(dry.contains("2 journal records"), "{dry}");
            assert!(done.contains("2 journal records"), "{done}");
            assert_eq!(keys, ["t3:r:old:call", "hd:heard"], "only the range's screen records are gone; his words stay");
        } else {
            assert!(!done.contains("journal"), "{done}");
            assert_eq!(keys.len(), 4, "the other editions keep no journal: nothing touched");
        }
    }

    /// ---- t3native ---- Round 3 review (sol B2, opus B1, neon B1.1, B1.4; sol B1, opus S3): in Heimdall T3 a forget also
    /// removes the journal's screenshot from the archive's image store and the screenshot file handed to the relay, and
    /// an archive forget whose journal step never ran (a crash between the two, a failed step) is applied at the next
    /// start (`resume`), once.
    #[test]
    fn a_forget_takes_the_journals_archive_screenshots_and_relay_files_and_resumes_a_missed_one() {
        use heimdall_journal::{JournalRead, JournalWrite, Kind as J, Record};
        if !crate::edition::RELAY_ONLY { return; }
        let t = tempfile::tempdir().unwrap();
        let data = t.path().join("lab-journal-images");
        let root = data.join("archive");
        heimdall_archive::video::Writer::open(&root.join("session-forget-images")).unwrap();
        let shot = heimdall_archive::Journal::open(&root.join("session-journal")).unwrap().image(b"\x89PNG journal look", "image/png").unwrap();
        heimdall_archive::live::Queue::shared(&root).unwrap().call(|_| Ok(())).unwrap();
        let now_ms = heimdall_archive::wall_ns() / 1_000_000;
        let w = crate::record::writer(&data).unwrap();
        let look = json!({"tool": "mcp__heimdall_t3__look"});
        let refs = vec![json!({"img": shot, "mime": "image/png", "bytes": 19})];
        assert!(w.append(Record::at("t3:r:missed:call", now_ms - 100_000, J::ToolCall, "agent").data(look.clone())).unwrap());
        assert!(w.append(Record::at("t3:r:in:call", now_ms - 30_000, J::ToolCall, "agent").data(look.clone())).unwrap());
        assert!(w.append(Record { refs, ..Record::at("t3:r:in:result", now_ms - 29_000, J::ToolResult, "tool").data(look) }).unwrap());
        let relay = data.join("emergency/images");
        std::fs::create_dir_all(&relay).unwrap();
        std::fs::write(relay.join("wake-1-0.png"), b"unknown").unwrap();
        let at = (now_ms - 30_000) * 1_000_000;
        let known = heimdall_emergency::relay_images::publish(&data, "cli-1-1-0.png", b"png", Some((at - 40_000_000_000, at))).unwrap().unwrap();
        let as_time = |ms: u64| chrono::DateTime::from_timestamp((ms / 1000) as i64, 0).unwrap().to_rfc3339();
        let dir = data.display().to_string();
        let done = cli(&[as_time(now_ms - 60_000), as_time(now_ms + 600_000), "--data-dir".into(), dir]).unwrap(); // the end is clamped to now
        assert!(done.contains("2 journal records, 2 journal screenshots"), "{done}");
        let db = heimdall_archive::store::open(&root).unwrap();
        assert!(heimdall_archive::records::image_bytes(&db, &root, &shot).unwrap_err().to_string().starts_with(heimdall_archive::forget::IMAGE_FORGOTTEN), "the journal's screenshot left the archive's store");
        assert!(!known.exists());
        assert!(done.contains("1 relay file without a verified screen capture time"), "{done}");
        assert!(done.contains(": Partly forgotten:") && !done.contains(": Forgotten:"), "a kept unverified relay file: {done}");
        assert_eq!(std::fs::read(relay.join("wake-1-0.png")).unwrap(), b"unknown");
        assert!(heimdall_emergency::relay_images::publish(&data, "cli-2-2-0.png", b"late", Some((at - 40_000_000_000, at))).unwrap().is_none());
        // The archive forgets a range and the journal step never runs (a crash between the two stores).
        let request = Request::new((now_ms - 120_000) * 1_000_000, (now_ms - 90_000) * 1_000_000, &[], BY_LAB).unwrap();
        let missed = heimdall_emergency::relay_images::publish(&data, "cli-3-1-0.png", b"missed", Some(((now_ms - 130_000) * 1_000_000, (now_ms - 100_000) * 1_000_000))).unwrap().unwrap();
        forget::run(&root, &request, true).unwrap();
        assert_eq!(resume(&data).unwrap(), 1, "the missed range only; the done one is not run again");
        assert!(!missed.exists());
        assert_eq!(resume(&data).unwrap(), 0);
        let keys: Vec<String> = heimdall_journal::Journal::at(data.join("journal")).query(&heimdall_journal::Query::range(now_ms - 86_400_000, now_ms + 86_400_000)).unwrap().into_iter().map(|r| r.key).collect();
        assert!(keys.is_empty(), "{keys:?}");
    }

    /// ---- t3native ---- A forget re-checks the phone's chat history at once: a row its stores no longer hold leaves the
    /// ledger's file before any phone asks, and the phone gets it as a removal in the same epoch. A dry run leaves the
    /// ledger and its record byte for byte and notes nothing.
    #[cfg(feature = "t3native")]
    #[test]
    fn a_forget_erases_the_phones_chat_history_at_once_and_a_dry_run_leaves_it() {
        use heimdall_journal::{JournalWrite, Kind as J, Record};
        let t = tempfile::tempdir().unwrap();
        let data = t.path().join("lab-chat-sync");
        heimdall_archive::video::Writer::open(&data.join("archive").join("session-forget-chat")).unwrap();
        let now_ms = heimdall_archive::wall_ns() / 1_000_000;
        let at = now_ms - 90_000;
        let w = crate::record::writer(&data).unwrap();
        let typed = |turn: &str, t: u64| Record::at(format!("hd:typed:{turn}"), t, J::UserMessage, "toby").text("book the train").data(json!({"via": "typed", "delivery": turn}));
        assert!(w.append(typed("turn-1", at)).unwrap());
        assert!(w.append(typed("turn-2", at - 600_000)).unwrap());
        w.sync().unwrap();
        let sync = crate::chat_sync::ChatSync::on(&data);
        let ask = |body: Value| -> Value {
            let r = sync.serve("POST", body.to_string().as_bytes(), || Ok(()));
            assert_eq!(r.status, 200, "{r:?}");
            serde_json::from_str(r.body.as_deref().unwrap()).unwrap()
        };
        let page = ask(json!({"v": 1, "op": "recent", "id": "r"}));
        let ids: Vec<&str> = page["rows"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["tturn-2", "tturn-1"], "{page}");
        let (epoch, cursor) = (page["epoch"].clone(), page["cursor"].as_i64().unwrap());
        let folder = data.join("chat-sync");
        let held = || -> i64 { rusqlite::Connection::open(folder.join("ledger")).unwrap().query_row("SELECT count(*) FROM rows", [], |r| r.get(0)).unwrap() };
        assert_eq!(held(), 2);
        // The journal no longer holds turn-1 (as a forget of what holds it leaves it).
        let file = heimdall_journal::reader::path_of(&data.join("journal"), heimdall_journal::reader::local_date(at));
        let kept: String = std::fs::read_to_string(&file).unwrap().lines().filter(|l| !l.contains("hd:typed:turn-1")).map(|l| format!("{l}\n")).collect();
        std::fs::write(&file, kept).unwrap();
        let record = std::fs::read(folder.join("stamps.json")).unwrap();
        let as_time = |ms: u64| chrono::DateTime::from_timestamp((ms / 1000) as i64, 0).unwrap().to_rfc3339();
        let (a, b) = (as_time(at - 30_000), as_time(at + 30_000));
        let dir = data.display().to_string();
        cli(&[a.clone(), b.clone(), "--dry-run".into(), "--data-dir".into(), dir.clone()]).unwrap();
        assert_eq!(held(), 2, "a dry run leaves the ledger");
        assert_eq!(std::fs::read(folder.join("stamps.json")).unwrap(), record, "and its record");
        assert!(!folder.join("forgets").exists(), "and notes nothing");
        cli(&[a, b, "--data-dir".into(), dir]).unwrap();
        assert_eq!(held(), 1, "gone from the ledger before any phone asks");
        assert_eq!(std::fs::read_dir(folder.join("forgets")).unwrap().count(), 0, "the note is removed once erased");
        let c = ask(json!({"v": 1, "op": "changes", "id": "c", "epoch": epoch, "cursor": cursor}));
        assert_eq!((c["epoch"].clone(), c["changes"].clone()), (epoch, json!([{"rev": cursor + 1, "remove": "tturn-1"}])));
    }

    /// A relay file kept without a verified screen capture time may hold footage of the range: the line beside the
    /// archive's never says "Forgotten" then, and a dry run says a forget now would be partial (every edition's
    /// composition; the journal's count comes only from Heimdall T3).
    #[test]
    fn a_kept_unverified_relay_file_makes_the_answer_partial_never_forgotten() {
        let mut r = Report::default();
        let kept = JournalForgot { records: 2, unknown_relay_files: 1, ..Default::default() };
        let part = |f: &JournalForgot, dry: bool| JournalPart { text: f.line(dry), unverified_relay_files: f.unknown_relay_files };
        let done = answer_line(&r, &part(&kept, false));
        assert!(r.line().starts_with("Forgotten:"), "the archive alone is complete");
        assert!(!done.contains(": Forgotten:") && done.contains(": Partly forgotten:"), "{done}");
        assert!(done.contains("Kept 1 relay file without a verified screen capture time") && done.contains("not all forgotten"), "{done}");
        let clean = answer_line(&r, &part(&JournalForgot { records: 2, ..Default::default() }, false));
        assert!(clean.contains(": Forgotten:") && !clean.contains("relay file"), "{clean}");
        r.blobs_waiting = 1;
        let both = answer_line(&r, &part(&kept, false));
        assert_eq!(both.matches("Partly forgotten:").count(), 1, "{both}");
        r.blobs_waiting = 0;
        r.dry_run = true;
        let dry = answer_line(&r, &part(&kept, true));
        assert!(dry.contains("Nothing was changed") && dry.contains("A forget now would keep 1 relay file") && dry.contains("would be partial"), "{dry}");
        assert!(!dry.contains("Forgotten") && !dry.contains("Kept "), "{dry}");
        let json: Value = serde_json::from_str(&answer_json(&r, &part(&kept, true)).unwrap()).unwrap();
        if crate::edition::RELAY_ONLY {
            assert_eq!((json["unverified_relay_files_kept"].as_u64(), json["forget_would_be_partial"].as_bool()), (Some(1), Some(true)), "{json}");
            r.limitation = Some("Unknown capture time".into());
            let preview: Value = serde_json::from_str(&answer_json(&r, &JournalPart::default()).unwrap()).unwrap();
            assert_eq!(preview["forget_would_be_partial"], true);
            r.limitation = None;
            r.dry_run = false;
            let json: Value = serde_json::from_str(&answer_json(&r, &part(&kept, false)).unwrap()).unwrap();
            assert_eq!(json["partial"], json!(true), "{json}");
            let json: Value = serde_json::from_str(&answer_json(&r, &part(&JournalForgot::default(), false)).unwrap()).unwrap();
            assert_eq!((json["partial"].as_bool(), json["unverified_relay_files_kept"].as_u64()), (Some(false), Some(0)), "{json}");
        } else {
            assert!(json.get("unverified_relay_files_kept").is_none(), "{json}");
        }
    }
    /// In Heimdall T3 the tool, the command (JSON and line) and the app's answer to a request all say partial when a
    /// relay file without a verified capture time is kept, and that file is left byte for byte.
    #[test]
    fn every_forget_reply_is_partial_while_an_unverified_relay_file_is_kept() {
        if !crate::edition::RELAY_ONLY { return; }
        let t = tempfile::tempdir().unwrap();
        let data = t.path().join("lab-unverified-relay");
        let root = data.join("archive");
        heimdall_archive::video::Writer::open(&root.join("session-forget-unverified")).unwrap();
        let relay = data.join("emergency/images");
        std::fs::create_dir_all(&relay).unwrap();
        std::fs::write(relay.join("wake-1-0.png"), b"unknown").unwrap();
        let now = heimdall_archive::wall_ns();
        let as_time = |ns: u64| chrono::DateTime::from_timestamp((ns / 1_000_000_000) as i64, 0).unwrap().to_rfc3339();
        let (a, b) = (as_time(now - 60_000_000_000), as_time(now));
        let recent = vec!["delete the last minute of footage".to_owned()];
        let call = |extra: Value| {
            let mut args = json!({"start": a, "end": b, "kinds": ["screen"]});
            args.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            tool(&root, &args, &recent)
        };
        let dry = call(json!({"dry_run": true})).unwrap();
        assert!(dry.contains("would be partial") && !dry.contains("Forgotten"), "{dry}");
        let dir = data.display().to_string();
        let cli_dry = cli(&[a.clone(), b.clone(), "--dry-run".into(), "--data-dir".into(), dir.clone()]).unwrap();
        assert!(cli_dry.contains("\"forget_would_be_partial\": true") && cli_dry.contains("\"unverified_relay_files_kept\": 1"), "{cli_dry}");
        let ask = Ask { id: "dry".into(), action: "dry_run".into(), start_wall_ns: now - 60_000_000_000, end_wall_ns: now, kinds: vec![Kind::Screen], owner_asked: None };
        let served = serve(&root, &ask).unwrap();
        assert!(served.error.is_none() && served.text.contains("would be partial"), "{served:?}");
        let done = call(json!({"owner_asked": "delete the last minute of footage"})).unwrap();
        assert!(done.contains(": Partly forgotten:") && !done.contains(": Forgotten:") && done.contains("not all forgotten"), "{done}");
        let cli_done = cli(&[a, b, "--data-dir".into(), dir]).unwrap();
        assert!(cli_done.contains("\"partial\": true") && cli_done.contains(": Partly forgotten:") && !cli_done.contains(": Forgotten:"), "{cli_done}");
        assert_eq!(std::fs::read(relay.join("wake-1-0.png")).unwrap(), b"unknown", "the unverified file is kept as it was");
    }
    /// A lab store forgets in this process; the counts come back as JSON and a line, nothing else.
    #[test]
    fn a_lab_store_is_forgotten_in_process_with_counts_only() {
        let t = tempfile::tempdir().unwrap();
        let data = t.path().join("lab");
        let session = data.join("archive").join("session-forget-cli");
        let w = heimdall_archive::video::Writer::open(&session).unwrap();
        let geometry = heimdall_archive::video::Geometry { display: 1, x: 0., y: 0., width: 2, height: 1 };
        let format = heimdall_archive::video::Format { width: 2, height: 1, hvcc: vec![], parameters: vec![] };
        let now = heimdall_archive::wall_ns();
        let id = w.begin(&geometry, &format, 0, now - 30_000_000_000, 5).unwrap();
        w.append(id, &heimdall_archive::video::Sample { host_ns: 0, end_ns: 1_000_000_000, key: true, data: vec![1, 2, 3] }).unwrap();
        w.close(id).unwrap();
        let as_time = |ns: u64| chrono::DateTime::from_timestamp((ns / 1_000_000_000) as i64, 0).unwrap().to_rfc3339();
        let (a, b) = (as_time(now - 60_000_000_000), as_time(now));
        let dir = data.display().to_string();
        let dry = cli(&[a.clone(), b.clone(), "--dry-run".into(), "--data-dir".into(), dir.clone()]).unwrap();
        assert!(dry.contains("\"video_samples\"") && dry.contains("Nothing was changed"), "{dry}");
        let done = cli(&[a.clone(), b.clone(), "--data-dir".into(), dir.clone()]).unwrap();
        assert!(done.contains("Forgotten: 1 recorded frames"), "{done}");
        let after = cli(&[a, b, "--dry-run".into(), "--data-dir".into(), dir]).unwrap();
        assert!(after.contains("In the range now: 0 recorded frames"), "{after}");
    }
    /// The app's side: a request file becomes a result file with counts; a forget without the owner's words is refused.
    #[test]
    fn screen_consent_cannot_be_widened_by_shortening_the_quote() {
        let quoted="delete the last five minutes";
        let line=format!("{quoted} of screen footage only");
        assert!(consent(&[Kind::Screen],&line,std::slice::from_ref(&line)).is_ok());
        assert!(consent(&[Kind::All],quoted,&[line]).is_err());
        assert!(consent(&[Kind::All],quoted,&[quoted.to_string()]).is_ok());
        for qualifier in ["of gaze", "of Discord", "of app sound", "of captions", "except screenshots"] {
            let line = format!("{quoted} {qualifier}");
            assert!(consent(&[Kind::All], quoted, &[line]).is_err(), "{qualifier}");
        }
    }
    #[test]
    fn the_app_answers_a_request_and_refuses_a_forget_without_the_owners_words() {
        let t = tempfile::tempdir().unwrap();
        let data = t.path().join("profile");
        let session = data.join("archive").join("session-forget-app");
        heimdall_archive::store::ensure_session(&heimdall_archive::store::open(&data.join("archive")).unwrap(), "session-forget-app").unwrap();
        let ask = |action: &str, words: Option<&str>| Ask {
            id: uuid::Uuid::new_v4().to_string(),
            action: action.into(),
            start_wall_ns: heimdall_archive::wall_ns() - 60_000_000_000,
            end_wall_ns: heimdall_archive::wall_ns(),
            kinds: vec![Kind::Screen],
            owner_asked: words.map(str::to_owned),
        };
        for (a, ok) in [(ask("dry_run", None), true), (ask("forget", Some("hello there")), false), (ask("forget", Some("delete the last minute of footage")), true)] {
            heimdall_archive::private_dir(&requests(&data)).unwrap();
            heimdall_archive::atomic_write(&requests(&data).join(format!("{}.json", a.id)), &serde_json::to_vec(&a).unwrap()).unwrap();
            serve_requests(&data, &session);
            let result = results(&data).join(format!("{}.json", a.id));
            let started = Instant::now();
            while !result.exists() {
                assert!(started.elapsed() < Duration::from_secs(30), "no result");
                std::thread::sleep(Duration::from_millis(50));
            }
            while SERVING.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(10));
            }
            let answer: Answer = serde_json::from_slice(&std::fs::read(&result).unwrap()).unwrap();
            assert_eq!(answer.error.is_none(), ok, "{} {:?}: {answer:?}", a.action, a.owner_asked);
            if !ok {
                assert!(answer.error.unwrap().starts_with("NOT_FORGOTTEN"));
            }
        }
        assert_eq!(std::fs::read_dir(requests(&data)).unwrap().count(), 0, "every request was taken");
    }
    /// The agent's tool: a dry run counts; a forget without the owner's words, with words that are not theirs, or with
    /// theirs that do not ask for it is refused and changes nothing; with them it forgets. Every answer is counts and
    /// the window, never what was on the screen.
    #[test]
    fn the_agent_tool_refuses_without_the_owners_words_and_answers_with_counts_only() {
        use heimdall_archive::timeline::{recording::{Context, Observation}, ScreenChange};
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("archive");
        let w = heimdall_archive::video::Writer::open(&root.join("session-forget-tool")).unwrap();
        let geometry = heimdall_archive::video::Geometry { display: 1, x: 0., y: 0., width: 2, height: 1 };
        let format = heimdall_archive::video::Format { width: 2, height: 1, hvcc: vec![], parameters: vec![] };
        let s = 1_000_000_000u64;
        let now = heimdall_archive::wall_ns();
        let id = w.begin(&geometry, &format, 0, now - 120 * s, 5).unwrap();
        for i in 0..60u64 {
            let context = Context { app: Some("Secret App".into()), window_title: "Secret Window Title".into(), window_id: Some(1) };
            let change = if i == 0 { ScreenChange::PageLoad } else { ScreenChange::Unchanged };
            let sample = heimdall_archive::video::Sample { host_ns: i * s, end_ns: (i + 1) * s, key: true, data: vec![i as u8 + 1; 6] };
            w.append_screen(id, &sample, Some(&Observation { context, change })).unwrap();
        }
        w.close(id).unwrap();
        heimdall_archive::live::Queue::shared(&root).unwrap().call(|_| Ok(())).unwrap();
        let as_time = |ns: u64| chrono::DateTime::from_timestamp((ns / 1_000_000_000) as i64, 0).unwrap().to_rfc3339();
        let (a, b) = (as_time(now - 180 * s), as_time(now));
        let recent = vec!["what was that".to_owned(), "delete the last three minutes of footage please".to_owned(), "don't delete the recording".to_owned()];
        let call = |extra: Value| {
            let mut args = json!({"start": a, "end": b, "kinds": ["screen"]});
            args.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            tool(&root, &args, &recent)
        };
        let clean = |line: &str| !line.contains("Secret") && !line.contains("session-forget-tool");
        let dry = call(json!({"dry_run": true})).unwrap();
        assert!(dry.contains("In the range now: 60 recorded frames") && dry.contains("Nothing was changed") && clean(&dry), "{dry}");
        for (words, why) in [
            (json!({}), "no words"),
            (json!({"owner_asked": "delete the last hour of footage"}), "not their words"),
            (json!({"owner_asked": "what was that"}), "theirs, not asking"),
            (json!({"owner_asked": "delete the recording"}), "theirs, negated"),
        ] {
            let e = call(words).unwrap_err().to_string();
            assert!(e.starts_with("NOT_FORGOTTEN") && clean(&e) && !e.contains("{user}"), "{why}: {e}");
        }
        assert_eq!(call(json!({"dry_run": true})).unwrap(), dry, "nothing changed by a refusal");
        let done = call(json!({"owner_asked": "delete the last three minutes of footage"})).unwrap();
        assert!(done.contains("Forgotten: 60 recorded frames") && clean(&done), "{done}");
        let after = call(json!({"dry_run": true})).unwrap();
        assert!(after.contains("In the range now: 0 recorded frames") && after.contains("0 blobs waiting"), "{after}");
    }
}
