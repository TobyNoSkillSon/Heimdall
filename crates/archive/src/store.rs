//! The single archive store: one index database plus content packs.
//!
//! `heimdall.sqlite` holds every row and catalogue; `packs/hot.sqlite` holds hot content and
//! `packs/YYYY-MM.sqlite` cold content of one UTC month. Content is written and committed before
//! the index transaction that references it; content is deleted only through `gc_blobs`, under the
//! exclusive lifetime lock and the index write lock, when no catalogue row references it.
//!
//! Every index write in a process goes through the store's writer (`live.rs`). Helpers here that write (`ensure_session`,
//! `create_segment`, `mark_complete`, `archive_log`) hand themselves to it, unless their connection is already inside
//! a transaction (a writer job, a test fixture). Reads use any connection: a WAL snapshot never waits for a writer.
use crate::{hash, private_dir, wall_ns};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::Duration,
};

pub const INDEX: &str = "heimdall.sqlite";
pub const PACKS: &str = "packs";
pub const HOT: &str = "hot";
/// Orphaned blobs younger than this are never swept: a writer may not have published them yet.
pub const ORPHAN_GRACE_NS: u64 = 3_600_000_000_000;
/// How long a connection waits for the index or a pack before reporting it locked. Inside a process only the writer
/// writes the index, so this wait meets another process or a pack writer's short transaction.
pub const BUSY: Duration = Duration::from_secs(5);

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS sessions(id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, started_wall_ns INTEGER NOT NULL, complete_wall_ns INTEGER, migrated_wall_ns INTEGER);
CREATE TABLE IF NOT EXISTS segments(id INTEGER PRIMARY KEY, session INTEGER NOT NULL, name TEXT NOT NULL, version INTEGER NOT NULL, wall_unix_ns INTEGER NOT NULL, host_origin_ns INTEGER NOT NULL, codec TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS segment_session ON segments(session);
CREATE TABLE IF NOT EXISTS sources(segment INTEGER NOT NULL, id TEXT NOT NULL, metadata_json TEXT NOT NULL, added_ns INTEGER NOT NULL, removed_ns INTEGER, PRIMARY KEY(segment, id)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS gaps(id INTEGER PRIMARY KEY, segment INTEGER NOT NULL, source_id TEXT, host_ns INTEGER NOT NULL, detail TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS gap_segment ON gaps(segment, id);
CREATE TABLE IF NOT EXISTS blocks(id INTEGER PRIMARY KEY AUTOINCREMENT, segment INTEGER NOT NULL, source_id TEXT NOT NULL, host_ns INTEGER NOT NULL, rate INTEGER NOT NULL, channels INTEGER NOT NULL, frames INTEGER NOT NULL, codec TEXT NOT NULL, discontinuity INTEGER NOT NULL, object_id TEXT, offset_frames INTEGER NOT NULL DEFAULT 0, gain REAL NOT NULL DEFAULT 1, wall_ns INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS block_timeline ON blocks(segment, source_id, host_ns);
CREATE INDEX IF NOT EXISTS block_age ON blocks(codec, wall_ns);
CREATE INDEX IF NOT EXISTS block_object ON blocks(object_id);
CREATE INDEX IF NOT EXISTS block_cold ON blocks(segment, id) WHERE codec IN ('cold-ref','zero');
CREATE TABLE IF NOT EXISTS audio_objects(id TEXT PRIMARY KEY, rate INTEGER NOT NULL, channels INTEGER NOT NULL, frames INTEGER NOT NULL, codec TEXT NOT NULL, pack TEXT NOT NULL, stored_sha256 TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS audio_spans(source TEXT NOT NULL, start_ns INTEGER NOT NULL, end_ns INTEGER NOT NULL, object_id TEXT NOT NULL, quality INTEGER NOT NULL, fingerprint TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS span_fingerprint ON audio_spans(fingerprint, start_ns);
CREATE INDEX IF NOT EXISTS span_object ON audio_spans(object_id);
CREATE TABLE IF NOT EXISTS packed_audio_refs(object_id TEXT PRIMARY KEY) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS evidence(id INTEGER PRIMARY KEY AUTOINCREMENT, session INTEGER NOT NULL, kind TEXT NOT NULL, source TEXT NOT NULL, utterance_ids TEXT NOT NULL, host_ns INTEGER NOT NULL, wall_ns INTEGER NOT NULL, payload_id TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS evidence_session ON evidence(session, id);
CREATE INDEX IF NOT EXISTS evidence_time ON evidence(wall_ns);
CREATE INDEX IF NOT EXISTS evidence_kind_latest ON evidence(kind, id DESC);
CREATE INDEX IF NOT EXISTS evidence_payload ON evidence(payload_id, wall_ns);
CREATE TABLE IF NOT EXISTS payloads(id TEXT PRIMARY KEY, raw_bytes INTEGER NOT NULL, codec TEXT NOT NULL, data BLOB NOT NULL, chunk INTEGER) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS packed_payloads(id TEXT PRIMARY KEY, raw_bytes INTEGER NOT NULL, chunk INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS vectors(id TEXT PRIMARY KEY, dimensions INTEGER NOT NULL, data BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS images(id TEXT PRIMARY KEY, mime TEXT NOT NULL, pack TEXT NOT NULL, stored_sha256 TEXT NOT NULL, wall_ns INTEGER NOT NULL, cold_checked INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS image_age ON images(cold_checked, wall_ns);
CREATE TABLE IF NOT EXISTS audio_activity(session INTEGER NOT NULL, source TEXT NOT NULL, start_ns INTEGER NOT NULL, end_ns INTEGER NOT NULL, speech INTEGER NOT NULL, PRIMARY KEY(session, source, start_ns)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS utterances(session INTEGER NOT NULL, id TEXT NOT NULL, wall_ms INTEGER, source_id TEXT, source TEXT, speaker TEXT, start_ns INTEGER, end_ns INTEGER, text TEXT, words TEXT, notes TEXT, decision TEXT, PRIMARY KEY(session, id));
CREATE INDEX IF NOT EXISTS utterance_time ON utterances(wall_ms);
CREATE INDEX IF NOT EXISTS utterance_span ON utterances(session, start_ns);
CREATE TABLE IF NOT EXISTS transcript_events(id INTEGER PRIMARY KEY, session INTEGER NOT NULL, kind TEXT, source_id TEXT, host_ns INTEGER, payload TEXT);
CREATE TABLE IF NOT EXISTS cold_chunks(id INTEGER PRIMARY KEY, kind TEXT NOT NULL, scope INTEGER NOT NULL, first_id INTEGER NOT NULL, last_id INTEGER NOT NULL, pack TEXT NOT NULL, raw_bytes INTEGER NOT NULL, sha256 TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS chunk_scope ON cold_chunks(kind, scope, first_id);
CREATE INDEX IF NOT EXISTS chunk_ids ON cold_chunks(kind, first_id, last_id);
CREATE INDEX IF NOT EXISTS chunk_hash ON cold_chunks(sha256);
CREATE TABLE IF NOT EXISTS cold_sources(chunk_id INTEGER NOT NULL, source TEXT NOT NULL, start_ns INTEGER NOT NULL, end_ns INTEGER NOT NULL, PRIMARY KEY(source, start_ns, chunk_id)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS cold_source_end ON cold_sources(source, end_ns, start_ns);
CREATE TABLE IF NOT EXISTS logs(id INTEGER PRIMARY KEY, session INTEGER NOT NULL, name TEXT NOT NULL, raw_bytes INTEGER NOT NULL, sha256 TEXT NOT NULL, pack TEXT NOT NULL, wall_ns INTEGER NOT NULL, UNIQUE(session, name));
CREATE INDEX IF NOT EXISTS log_hash ON logs(sha256);
CREATE TABLE IF NOT EXISTS observation_logs(log_id INTEGER PRIMARY KEY REFERENCES logs(id) ON DELETE CASCADE, capture_ns INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS observation_log_time ON observation_logs(capture_ns);
CREATE TABLE IF NOT EXISTS clips(id INTEGER PRIMARY KEY, object_id TEXT NOT NULL, origin TEXT NOT NULL, line_id TEXT, text TEXT NOT NULL, language TEXT NOT NULL, voice TEXT NOT NULL, generator TEXT NOT NULL, settings TEXT NOT NULL, sample_rate INTEGER NOT NULL, samples INTEGER NOT NULL, created_wall_ns INTEGER NOT NULL);
CREATE UNIQUE INDEX IF NOT EXISTS clip_identity ON clips(object_id, origin, ifnull(line_id,''), voice, generator);
CREATE INDEX IF NOT EXISTS clip_bank ON clips(voice, generator, line_id) WHERE origin='bank';
CREATE INDEX IF NOT EXISTS clip_object ON clips(object_id);
CREATE TABLE IF NOT EXISTS gc_blobs(pack TEXT NOT NULL, key TEXT NOT NULL, PRIMARY KEY(pack, key)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS video_tier_failures(segment INTEGER PRIMARY KEY, failures INTEGER NOT NULL, reason TEXT NOT NULL, wall_ns INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS migrations(name TEXT PRIMARY KEY, session INTEGER, wall_ns INTEGER NOT NULL, receipt TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS store_meta(key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
";

/// `<archive>/<session-name>`: the name of a session inside the store, never a directory.
pub fn locate(session: &Path) -> Result<(PathBuf, String)> {
    let name = session
        .file_name()
        .and_then(|n| n.to_str())
        .context("archive session name")?;
    ensure!(
        name.starts_with("session")
            && name.len() <= 200
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "not an archive session address: {}",
        session.display()
    );
    let root = session.parent().context("archive root")?.to_path_buf();
    Ok((root, name.to_owned()))
}
pub fn session_path(root: &Path, name: &str) -> PathBuf {
    root.join(name)
}
/// True when `root` holds a store index.
pub fn exists(root: &Path) -> bool {
    root.join(INDEX).is_file()
}

fn initialized() -> &'static Mutex<HashSet<PathBuf>> {
    static INIT: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    INIT.get_or_init(|| Mutex::new(HashSet::new()))
}

thread_local! {
    /// Set on a compactor's thread (`interrupt_when`): every index connection it opens stops when the flag is set.
    static INTERRUPT: RefCell<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>> = const { RefCell::new(None) };
}
/// From now on, index connections opened on this thread interrupt their running statement (it fails and its
/// transaction rolls back) as soon as `flag` is set. Compaction steps hold the shared locks for up to a minute;
/// Quit must not wait for one (24 Oct 02:31).
pub(crate) fn interrupt_when(flag: std::sync::Arc<std::sync::atomic::AtomicBool>) {
    INTERRUPT.with(|i| *i.borrow_mut() = Some(flag));
}
fn watch_interrupt(db: &Connection) -> Result<()> {
    if let Some(flag) = INTERRUPT.with(|i| i.borrow().clone()) {
        db.progress_handler(1000, Some(move || flag.load(std::sync::atomic::Ordering::Acquire)))?;
    }
    Ok(())
}
/// Per-connection settings for the index and packs. Commits flush fully (`synchronous=FULL` with `F_FULLFSYNC`), but
/// opening writes nothing: `PRAGMA auto_vacuum=…` is a write on an existing database, so it ran into the shared write
/// lock and a full flush on every open, and froze the live loop 2.0 s on 26 Oct 23:01 (tests/open_no_write.rs). It is
/// set only while the setting differs (a new file); `journal_mode=WAL` likewise only while the file isn't in WAL yet.
fn tune(db: &Connection) -> Result<()> {
    if db.query_row("PRAGMA auto_vacuum", [], |r| r.get::<_, i64>(0))? != 2 {
        db.execute_batch("PRAGMA auto_vacuum=INCREMENTAL;")?;
    }
    if !db.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))?.eq_ignore_ascii_case("wal") {
        db.execute_batch("PRAGMA journal_mode=WAL;")?;
    }
    // A checkpoint leaves the WAL at its largest size unless capped (the index WAL sat at 102 MB, 27 Oct).
    db.execute_batch("PRAGMA synchronous=FULL; PRAGMA fullfsync=ON; PRAGMA checkpoint_fullfsync=ON; PRAGMA journal_size_limit=67108864;")?;
    Ok(())
}
/// Index commits made outside the store's writer in this process (zero once every writer goes through it).
static UNGATED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Index commits made outside the store's writer since the process started (tests assert none during live work).
pub fn ungated_writes() -> u64 {
    UNGATED.load(std::sync::atomic::Ordering::Relaxed)
}
/// Counts `db`'s commits made off a writer thread and logs the first one of each thread. The commit hook sees every
/// write, WITHOUT ROWID tables and schema changes included.
fn watch_commits(db: &Connection) -> Result<()> {
    db.commit_hook(Some(|| {
        // The writer's own start opens its connections on the thread that starts it, under the registry lock
        // (`live::starting`): the first open in a process tunes the file and lays the schema, which are the writer's
        // writes (bug note 2026-12-03T18-42-26: 8 of them counted as "outside its writer by heimdall-app" at a restart).
        if !crate::live::on_writer() && !crate::live::starting() {
            if UNGATED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 8 {
                let by = std::thread::current().name().unwrap_or("an unnamed thread").to_owned();
                eprintln!("Archive index written outside its writer by {by}");
            }
        }
        false
    }))?;
    Ok(())
}
/// The index, created on first use. Every writer shares it: keep transactions short. Its read transactions are
/// watched under the caller's name (`readers`).
#[track_caller]
pub fn open(root: &Path) -> Result<Connection> {
    let site = std::panic::Location::caller();
    private_dir(root)?;
    let path = root.join(INDEX);
    let db = Connection::open(&path)?;
    crate::readers::watch(&db, site)?;
    watch_interrupt(&db)?;
    watch_commits(&db)?;
    db.busy_timeout(BUSY)?;
    tune(&db)?;
    db.execute_batch("PRAGMA temp_store=FILE;")?;
    let key = path.canonicalize().unwrap_or(path.clone());
    if !initialized().lock().unwrap().contains(&key) {
        db.execute_batch(SCHEMA)?;
        if db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? != 1 {
            db.execute_batch("PRAGMA user_version=1")?;
        }
        db.execute_batch(crate::timeline::SCHEMA)?;
        db.execute_batch(crate::video::schema())?;
        db.execute_batch(crate::forget::schema())?;
        db.execute_batch(crate::input::schema())?;
        db.execute_batch(crate::gaze::schema())?;
        db.execute_batch(crate::image_text::SCHEMA)?;
        db.execute_batch(crate::vad::SCHEMA)?;
        db.execute_batch(crate::embed_v2::SCHEMA)?;
        crate::forget::guard_inputs(&db)?;
        chat_changes(&db)?;
        crate::timeline::recording::schema(&db)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        }
        initialized().lock().unwrap().insert(key);
    }
    Ok(db)
}
/// The table that counts, per `CHAT_BUCKET_MS` of wall time (`wall_ms / CHAT_BUCKET_MS`), every write that can change
/// a chat row: an utterance of Toby's own mic or phone (`CHAT_ROW`, the rows the phone's history reads) inserted,
/// deleted, or changed in what that history reads of it (time, key, speaker, source, words, outcome), counted in the
/// bucket of the old row and of the new one when either is his. Other voices, renames that leave him alone and
/// updates of other columns (word timings, notes, reindexes) move nothing. Counted in the writing transaction itself
/// (triggers). Bucket `CHAT_EPOCH` holds the time its triggers were last installed: a count read under another epoch
/// says nothing. Only times and counts: no words, ids or keys.
pub const CHAT_CHANGES: &str = "chat_day_changes";
/// A quarter of an hour: every zone's offset is whole quarters, so a local day is whole buckets.
pub const CHAT_BUCKET_MS: i64 = 900_000;
pub const CHAT_EPOCH: i64 = -1;
/// The triggers that keep `CHAT_CHANGES`; a reader trusts its counts only while all three exist. The suffix is their
/// version: triggers counting another way carry another name, so an index holding them is installed again.
pub const CHAT_TRIGGERS: [&str; 3] = ["chat_changes_insert_v4", "chat_changes_update_v4", "chat_changes_delete_v4"];
const OLD_CHAT_TRIGGERS: [&str; 9] = [
    "chat_changes_insert", "chat_changes_update", "chat_changes_delete",
    "chat_changes_insert_v2", "chat_changes_update_v2", "chat_changes_delete_v2",
    "chat_changes_insert_v3", "chat_changes_update_v3", "chat_changes_delete_v3",
];

/// The pipeline stores a role, independent of the configured display name. Only pre-upgrade
/// sessions used the old label. A guest with that name in a new session is not the owner.
pub const CHAT_OWNER: &str = "User";

/// Only the v2 trigger identifies the old role. Never execute its SQL or interpolate
/// the recovered label. An unrecognised definition gives no authority to a guest.
fn legacy_owner(db: &Connection) -> rusqlite::Result<Option<String>> {
    let mut q = db.prepare("SELECT sql FROM sqlite_master WHERE type='trigger' AND tbl_name='utterances'
                            AND name IN ('chat_changes_insert_v2','chat_changes_update_v2','chat_changes_delete_v2')")?;
    let mut owner: Option<String> = None;
    for sql in q.query_map([], |r| r.get::<_, String>(0))? {
        let sql = sql?;
        for row in ["NEW", "OLD"] {
            let prefix = format!("{row}.wall_ms IS NOT NULL AND {row}.speaker = '");
            let suffix = format!("' AND ({row}.source_id LIKE 'mic:%' OR {row}.source_id LIKE 'phone:%')");
            let Some((_, rest)) = sql.split_once(prefix.as_str()) else { continue };
            let Some((name, _)) = rest.split_once(suffix.as_str()) else { continue };
            if name.is_empty() || name.contains('\'') || owner.as_deref().is_some_and(|s| s != name) { return Ok(None); }
            owner = Some(name.to_owned());
        }
    }
    Ok(owner)
}

fn chat_row(r: &str, migrated: bool, reader: bool) -> String {
    // Exactly one owner label per session. In old sessions the neutral role can be a guest name.
    let session_owner = if migrated {
        format!("(SELECT speaker FROM chat_legacy_sessions WHERE session = {r}.session), ")
    } else {
        String::new()
    };
    let fallback = if reader { "?, " } else { "" };
    format!("({r}.wall_ms IS NOT NULL AND {r}.speaker = coalesce({session_owner}{fallback}'{CHAT_OWNER}') \
             AND ({r}.source_id LIKE 'mic:%' OR {r}.source_id LIKE 'phone:%'))")
}

/// Read-only callers can encounter v2 before the first writable open. Bind the returned
/// optional label after the time bounds. Migrated indexes scope it by session instead.
pub fn chat_predicate(db: &Connection) -> rusqlite::Result<(String, Option<String>)> {
    let migrated: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='chat_legacy_sessions')", [], |r| r.get(0))?;
    let label = if migrated { None } else { legacy_owner(db)? };
    Ok((chat_row("utterances", migrated, true), label))
}
/// The outcome the history reads from a decision (`voice_rows`' CASE), of row `{r}`.
fn chat_outcome(r: &str) -> String {
    format!(
        "CASE WHEN json_valid({r}.decision) THEN (CASE WHEN json_extract({r}.decision,'$.outcome')='send' AND json_extract({r}.decision,'$.choice')='not_for_heimdall' \
         THEN 'forced' WHEN json_extract({r}.decision,'$.carried') IS NOT NULL AND coalesce(json_extract({r}.decision,'$.outcome'),'')<>'send' \
         THEN 'carried' ELSE coalesce(json_extract({r}.decision,'$.outcome'),'') END) ELSE {r}.decision END"
    )
}

/// Installs `CHAT_CHANGES` and its triggers. A trigger found missing (a new index, an index from before them, one
/// dropped) gets a new epoch with it, since writes made without it were never counted.
pub(crate) fn chat_changes(db: &Connection) -> Result<()> {
    let present: i64 = db.query_row(
        &format!("SELECT count(*) FROM sqlite_master WHERE type='trigger' AND tbl_name='utterances' AND name IN ('{}')", CHAT_TRIGGERS.join("','")),
        [], |r| r.get(0),
    )?;
    if present == CHAT_TRIGGERS.len() as i64 { return Ok(()); }
    let bump = |row: &str, when: &str| format!(
        "INSERT INTO {CHAT_CHANGES}(bucket,n) SELECT CAST(max({row}.wall_ms,0) AS INTEGER)/{CHAT_BUCKET_MS},1 WHERE {} AND ({when}) \
         ON CONFLICT(bucket) DO UPDATE SET n=n+1;",
        chat_row(row, true, false),
    );
    // What the history reads of a row moved: a same-length edit of the words counts, a new word timing does not.
    let read = format!(
        "OLD.wall_ms IS NOT NEW.wall_ms OR OLD.session IS NOT NEW.session OR OLD.id IS NOT NEW.id OR OLD.speaker IS NOT NEW.speaker \
         OR OLD.source_id IS NOT NEW.source_id OR OLD.text IS NOT NEW.text OR ({}) IS NOT ({})",
        chat_outcome("OLD"), chat_outcome("NEW"),
    );
    let tx = db.unchecked_transaction()?;
    // Snapshot once. Repairing a missing trigger must never reclassify later sessions.
    let label = legacy_owner(&tx)?;
    tx.execute("CREATE TABLE IF NOT EXISTS chat_legacy_sessions AS SELECT DISTINCT session, ?1 AS speaker FROM utterances WHERE ?1 IS NOT NULL", [label])?;
    tx.execute_batch("CREATE UNIQUE INDEX IF NOT EXISTS chat_legacy_session_owner ON chat_legacy_sessions(session);")?;
    for old in OLD_CHAT_TRIGGERS { tx.execute_batch(&format!("DROP TRIGGER IF EXISTS {old};"))?; }
    for current in CHAT_TRIGGERS { tx.execute_batch(&format!("DROP TRIGGER IF EXISTS {current};"))?; }
    tx.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS {CHAT_CHANGES}(bucket INTEGER PRIMARY KEY, n INTEGER NOT NULL) WITHOUT ROWID;
         CREATE TRIGGER {} AFTER INSERT ON utterances BEGIN {} END;
         CREATE TRIGGER {} AFTER UPDATE ON utterances BEGIN {} {} END;
         CREATE TRIGGER {} AFTER DELETE ON utterances BEGIN {} END;",
        CHAT_TRIGGERS[0], bump("NEW", "1"), CHAT_TRIGGERS[1], bump("OLD", &read), bump("NEW", &read), CHAT_TRIGGERS[2], bump("OLD", "1"),
    ))?;
    let prev: i64 = tx.query_row(&format!("SELECT coalesce((SELECT n FROM {CHAT_CHANGES} WHERE bucket={CHAT_EPOCH}),0)"), [], |r| r.get(0))?;
    tx.execute(
        &format!("INSERT INTO {CHAT_CHANGES}(bucket,n) VALUES ({CHAT_EPOCH},?1) ON CONFLICT(bucket) DO UPDATE SET n=excluded.n"),
        [(wall_ns() as i64).max(prev + 1)],
    )?;
    tx.commit()?;
    Ok(())
}

/// Runs `cut` (a Forget's removal of voice lines over wall `[from_ns, to_ns)`) and then drops every `CHAT_CHANGES`
/// counter that could still say Toby spoke in that time: the quarter hours the range touches, and the quarter hour of
/// every one of his chat rows `cut` deleted (a line ending after the range is counted where it ends), its own delete
/// included. A bucket is dropped whole: its count cannot be split by row. Other buckets, and the epoch, stay. The
/// reader still sees the change: the range's `forgotten_ranges` row is part of every stamp it overlaps, and counts
/// written after it only grow again. Same transaction as `cut`; a dry run rolls both back.
pub(crate) fn forget_chat_changes<T>(db: &Connection, from_ns: u64, to_ns: u64, cut: impl FnOnce() -> Result<T>) -> Result<T> {
    let counted: bool = db.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM main.sqlite_master WHERE type='table' AND name='{CHAT_CHANGES}')"), [], |r| r.get(0),
    )?;
    if !counted { return cut(); }
    // SQLite forbids a schema prefix on INSERT inside a trigger; a TEMP trigger resolves the bare name to temp first.
    db.execute_batch(&format!(
        "CREATE TEMP TABLE IF NOT EXISTS chat_forgotten_buckets(bucket INTEGER PRIMARY KEY) WITHOUT ROWID; DELETE FROM temp.chat_forgotten_buckets;
         DROP TRIGGER IF EXISTS temp.chat_forget_capture;
         CREATE TEMP TRIGGER chat_forget_capture AFTER DELETE ON main.utterances WHEN {} BEGIN
           INSERT OR IGNORE INTO chat_forgotten_buckets(bucket) VALUES (CAST(max(OLD.wall_ms,0) AS INTEGER)/{CHAT_BUCKET_MS});
         END;",
        chat_row("OLD", true, false),
    ))?;
    let out = cut();
    // Never left behind on the writer's long-lived connection, whatever `cut` did.
    let dropped = db.execute_batch("DROP TRIGGER IF EXISTS temp.chat_forget_capture;");
    let out = out?;
    dropped?;
    let (first, last) = ((from_ns / 1_000_000) as i64 / CHAT_BUCKET_MS, (to_ns.div_ceil(1_000_000) as i64 + CHAT_BUCKET_MS - 1) / CHAT_BUCKET_MS);
    db.execute(
        &format!(
            "DELETE FROM main.{CHAT_CHANGES} WHERE bucket<>{CHAT_EPOCH} AND ((bucket>=?1 AND bucket<?2) OR bucket IN (SELECT bucket FROM temp.chat_forgotten_buckets))"
        ),
        params![first, last],
    )?;
    db.execute_batch("DELETE FROM temp.chat_forgotten_buckets;")?;
    Ok(out)
}

/// Index-only reader. Caller holds a lifetime lock while resolving pack blobs.
/// No WAL mode/full-sync/schema writes on a screenshot lookup.
#[track_caller]
pub fn read_index(root:&Path)->Result<Connection> {
    let site = std::panic::Location::caller();
    let db=Connection::open_with_flags(root.join(INDEX),rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    crate::readers::watch(&db, site)?;
    watch_interrupt(&db)?;
    db.busy_timeout(BUSY)?;db.execute_batch("PRAGMA query_only=ON; PRAGMA temp_store=FILE;")?;Ok(db)
}
/// The archive root an index connection belongs to.
pub fn root_of(db: &Connection) -> Result<PathBuf> {
    let path = db.path().filter(|p| !p.is_empty()).context("archive index path")?;
    Ok(Path::new(path).parent().context("archive root")?.to_path_buf())
}
/// Runs `f` on `db` when it is already inside a transaction (a writer job, a fixture), else as a job on the store's
/// writer, and returns its result.
pub fn written<T: Send + 'static>(db: &Connection, f: impl FnMut(&Connection) -> Result<T> + Send + 'static) -> Result<T> {
    let mut f = f;
    if !db.is_autocommit() || crate::live::on_writer() {
        return f(db);
    }
    crate::live::Queue::shared(&root_of(db)?)?.call(f)
}
/// Session row ID, created on first use (by the writer).
pub fn ensure_session(db: &Connection, name: &str) -> Result<i64> {
    // Journals are opened often (one per agent transport event): read first, write only once.
    if let Some(id) = find_session(db, name)? {
        return Ok(id);
    }
    let name = name.to_owned();
    written(db, move |db| {
        db.prepare_cached("INSERT OR IGNORE INTO sessions(name,started_wall_ns) VALUES(?1,?2)")?
            .execute(params![name, wall_ns() as i64])?;
        Ok(db.prepare_cached("SELECT id FROM sessions WHERE name=?1")?.query_row([&name], |r| r.get(0))?)
    })
}
/// A new capture segment (one capture timeline) under a session (by the writer).
pub fn create_segment(db: &Connection, session: i64, name: &str, wall_unix_ns: u64, host_origin_ns: u64, codec: &str) -> Result<i64> {
    let (name, codec) = (name.to_owned(), codec.to_owned());
    written(db, move |db| {
        db.prepare_cached("INSERT INTO segments(session,name,version,wall_unix_ns,host_origin_ns,codec) VALUES(?1,?2,3,?3,?4,?5)")?
            .execute(params![session, name, wall_unix_ns as i64, host_origin_ns as i64, codec])?;
        Ok(db.last_insert_rowid())
    })
}
/// Store bytes on disk (index, packs with their WALs checkpointed first, and the screen sample files).
pub fn bytes_on_disk(root: &Path) -> Result<u64> {
    let mut n = 0;
    // PASSIVE: never waits for a reader or stops a writer (TRUNCATE blocked every writer of the running app while a
    // reader held an old snapshot).
    if exists(root) {
        open(root)?.execute_batch("PRAGMA wal_checkpoint(PASSIVE)")?;
    }
    for pack in packs(root)? {
        with_pack(root, &pack, |p| Ok(p.execute_batch("PRAGMA wal_checkpoint(PASSIVE)")?))?;
    }
    let mut files = vec![root.join(INDEX)];
    for pack in packs(root)? {
        files.push(pack_path(root, &pack)?);
    }
    for f in files {
        for suffix in ["", "-wal", "-shm"] {
            if let Ok(m) = std::fs::metadata(format!("{}{suffix}", f.display())) {
                n += m.len();
            }
        }
    }
    Ok(n + crate::video_file::usage(root).0)
}
pub fn find_session(db: &Connection, name: &str) -> Result<Option<i64>> {
    Ok(db
        .prepare_cached("SELECT id FROM sessions WHERE name=?1")?
        .query_row([name], |r| r.get(0))
        .optional()?)
}
/// Clean application drain completed (formerly the `COMPLETE` file).
pub fn mark_complete(session: &Path) -> Result<()> {
    let (root, name) = locate(session)?;
    let db = open(&root)?;
    let id = ensure_session(&db, &name)?;
    written(&db, move |db| {
        db.execute("UPDATE sessions SET complete_wall_ns=?2 WHERE id=?1", params![id, wall_ns() as i64])?;
        Ok(())
    })
}
pub fn is_complete(session: &Path) -> Result<bool> {
    let (root, name) = locate(session)?;
    if !exists(&root) {
        return Ok(false);
    }
    let db = open(&root)?;
    Ok(db
        .query_row(
            "SELECT complete_wall_ns IS NOT NULL FROM sessions WHERE name=?1",
            [name],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(false))
}
/// Session names, oldest first.
pub fn sessions(root: &Path) -> Result<Vec<String>> {
    if !exists(root) {
        return Ok(vec![]);
    }
    let db = open(root)?;
    let names = db
        .prepare("SELECT name FROM sessions ORDER BY id")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(names)
}

/// UTC `YYYY-MM` of a Unix wall time: the month pack that holds content captured then.
pub fn month(wall_ns: u64) -> String {
    // Howard Hinnant's days-to-civil.
    let z = (wall_ns / 86_400_000_000_000) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}")
}
pub fn pack_path(root: &Path, pack: &str) -> Result<PathBuf> {
    ensure!(
        pack == HOT
            || (pack.len() == 7
                && pack.as_bytes()[4] == b'-'
                && pack.bytes().enumerate().all(|(i, b)| i == 4 || b.is_ascii_digit())),
        "invalid pack name {pack}"
    );
    Ok(root.join(PACKS).join(format!("{pack}.sqlite")))
}
/// Pack names present on disk.
pub fn packs(root: &Path) -> Result<Vec<String>> {
    let dir = root.join(PACKS);
    if !dir.is_dir() {
        return Ok(vec![]);
    }
    let mut out = vec![];
    for e in std::fs::read_dir(dir)? {
        let name = e?.file_name().to_string_lossy().to_string();
        if let Some(stem) = name.strip_suffix(".sqlite") {
            if pack_path(root, stem).is_ok() {
                out.push(stem.to_owned());
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Pack connections shared by every thread. A pack never has more than `PACK_CONNECTIONS` (lent and idle; a caller
/// past that waits for one), and only the `PACK_POOLS` packs used last keep idle ones. Per-thread caches kept one
/// connection per thread that ever touched a pack, and SQLite keeps a closed connection's file open while any other
/// connection to that file lives: 26 Oct 01:15, 25 handles to `hot.sqlite` helped fill the 256-descriptor table and
/// Jarvis failed with "Too many open files" (tests/fd_bound.rs).
#[derive(Default)]
struct PackPool {
    packs: HashMap<PathBuf, Pooled>,
    tick: u64,
}
#[derive(Default)]
struct Pooled {
    idle: Vec<Connection>,
    /// Lent and idle connections.
    open: usize,
    used: u64,
}
pub const PACK_CONNECTIONS: usize = 4;
pub const PACK_POOLS: usize = 4;
/// Pack WAL auto-checkpoint threshold, matching the index's 32 MB threshold (`live::CHECKPOINT_PAGES`, half of
/// `journal_size_limit`). SQLite's default 1,000 pages (4 MB) forced synchronous inline checkpoints with F_FULLFSYNC
/// inside `store::put` every ~15-30 s during live audio capture, rewriting hot B-tree interior/root/ptrmap pages.
pub const PACK_CHECKPOINT_PAGES: i32 = crate::live::CHECKPOINT_PAGES;
fn pack_pool() -> &'static (Mutex<PackPool>, std::sync::Condvar) {
    static POOL: OnceLock<(Mutex<PackPool>, std::sync::Condvar)> = OnceLock::new();
    POOL.get_or_init(Default::default)
}
fn open_pack(path: &Path) -> Result<Connection> {
    private_dir(path.parent().unwrap())?;
    let db = Connection::open(path)?;
    db.busy_timeout(BUSY)?;
    tune(&db)?;
    // Connection-local in-memory setting: writes nothing on open (`open_no_write.rs`) while keeping `synchronous=FULL`.
    db.execute_batch(&format!("PRAGMA wal_autocheckpoint={PACK_CHECKPOINT_PAGES};"))?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS blobs(key TEXT PRIMARY KEY, added_ns INTEGER NOT NULL, data BLOB NOT NULL);")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(db)
}
/// An idle connection to `path`, or a new one while the pack is under its cap. Connections are closed outside the lock.
fn lend(path: &Path) -> Result<Connection> {
    let (lock, freed) = pack_pool();
    let mut stale = vec![];
    let mut pool = lock.lock().unwrap();
    loop {
        pool.tick += 1;
        let tick = pool.tick;
        let pack = pool.packs.entry(path.to_path_buf()).or_default();
        pack.used = tick;
        if !pack.idle.is_empty() && !path.is_file() {
            // The pack file was removed: its idle connections point at the old file.
            pack.open -= pack.idle.len();
            stale.append(&mut pack.idle);
        }
        if let Some(db) = pack.idle.pop() {
            drop(pool);
            drop(stale);
            return Ok(db);
        }
        if pack.open < PACK_CONNECTIONS {
            pack.open += 1;
            drop(pool);
            drop(stale);
            return open_pack(path).inspect_err(|_| give_back(path, None));
        }
        pool = freed.wait(pool).unwrap();
    }
}
/// Returns a lent connection (`None`: it was dropped), keeping it idle when it is clean, then drops the idle connections
/// of the packs used longest ago beyond `PACK_POOLS`.
fn give_back(path: &Path, db: Option<Connection>) {
    let (lock, freed) = pack_pool();
    let mut closed = vec![];
    {
        let mut pool = lock.lock().unwrap();
        match (pool.packs.get_mut(path), db) {
            (Some(pack), Some(db)) if db.is_autocommit() => pack.idle.push(db),
            (Some(pack), db) => {
                pack.open -= 1;
                closed.extend(db);
            }
            (None, db) => closed.extend(db),
        }
        loop {
            let pooled = pool.packs.values().filter(|p| !p.idle.is_empty()).count();
            if pooled <= PACK_POOLS {
                break;
            }
            let Some(oldest) = pool.packs.iter().filter(|(_, p)| !p.idle.is_empty()).min_by_key(|(_, p)| p.used).map(|(k, _)| k.clone()) else { break };
            let pack = pool.packs.get_mut(&oldest).unwrap();
            pack.open -= pack.idle.len();
            closed.append(&mut pack.idle);
        }
        pool.packs.retain(|_, p| p.open > 0);
    }
    freed.notify_all();
    drop(closed);
}
/// Runs `f` on a pooled connection to one pack, creating the pack on first use.
pub fn with_pack<T>(root: &Path, pack: &str, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    struct Lent<'a>(&'a Path, Option<Connection>);
    impl Drop for Lent<'_> {
        // Also on a panic in `f`: the pack's cap counts this connection until it is back.
        fn drop(&mut self) {
            give_back(self.0, self.1.take());
        }
    }
    let path = pack_path(root, pack)?;
    let lent = Lent(&path, Some(lend(&path)?));
    f(lent.1.as_ref().unwrap())
}
/// Closes every idle pack connection (tests, migration teardown); lent ones go back to the pool as usual.
pub fn close_packs() {
    let (lock, _) = pack_pool();
    let mut closed = vec![];
    {
        let mut pool = lock.lock().unwrap();
        for pack in pool.packs.values_mut() {
            pack.open -= pack.idle.len();
            closed.append(&mut pack.idle);
        }
        pool.packs.retain(|_, p| p.open > 0);
    }
    drop(closed);
}
/// Commits blobs (one durable transaction). Existing keys are kept as they are: keys name content.
pub fn put(root: &Path, pack: &str, items: &[(String, &[u8])]) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    with_pack(root, pack, |db| {
        let tx = db.unchecked_transaction()?;
        {
            let mut insert = tx.prepare_cached("INSERT OR IGNORE INTO blobs(key,added_ns,data) VALUES(?1,?2,?3)")?;
            let now = wall_ns() as i64;
            for (key, data) in items {
                insert.execute(params![key, now, data])?;
            }
        }
        tx.commit()?;
        Ok(())
    })
}
pub fn get(root: &Path, pack: &str, key: &str) -> Result<Option<Vec<u8>>> {
    if crate::video_file::is_location(pack) {
        let sha = key.strip_prefix("v/").with_context(|| format!("{key} is not a video sample"))?;
        return crate::video_file::read(root, pack, sha);
    }
    if !pack_path(root, pack)?.is_file() {
        return Ok(None);
    }
    with_pack(root, pack, |db| {
        Ok(db
            .prepare_cached("SELECT data FROM blobs WHERE key=?1")?
            .query_row([key], |r| r.get(0))
            .optional()?)
    })
}
pub fn has(root: &Path, pack: &str, key: &str) -> Result<bool> {
    if crate::video_file::is_location(pack) {
        // Readable and whole: a collected (zeroed) or cut sample is not there.
        let Some(sha) = key.strip_prefix("v/") else { return Ok(false) };
        return Ok(matches!(crate::video_file::read(root, pack, sha), Ok(Some(_))));
    }
    if !pack_path(root, pack)?.is_file() {
        return Ok(false);
    }
    with_pack(root, pack, |db| {
        Ok(db
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM blobs WHERE key=?1)")?
            .query_row([key], |r| r.get(0))?)
    })
}
/// Writes the blob unless present. Call inside the index write transaction that publishes the
/// reference: the collector cannot remove it until that transaction has committed.
pub fn ensure_blob(root: &Path, pack: &str, key: &str, data: &[u8]) -> Result<()> {
    if !has(root, pack, key)? {
        put(root, pack, &[(key.to_owned(), data)])?;
    }
    Ok(())
}

pub fn audio_key(id: &str) -> String {
    format!("a/{id}")
}
pub fn image_ext(mime: &str) -> Result<&'static str> {
    Ok(match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        _ => anyhow::bail!("unsupported archived image {mime}"),
    })
}
pub fn image_key(id: &str, mime: &str) -> Result<String> {
    Ok(format!("i/{id}.{}", image_ext(mime)?))
}
pub fn chunk_key(sha256: &str) -> String {
    format!("c/{sha256}")
}
pub fn log_key(sha256: &str) -> String {
    format!("l/{sha256}")
}
/// Queues a blob for collection. Use in the transaction that removes its last reference.
pub fn queue_gc(db: &Connection, pack: &str, key: &str) -> Result<()> {
    db.prepare_cached("INSERT OR IGNORE INTO gc_blobs VALUES(?1,?2)")?
        .execute(params![pack, key])?;
    Ok(())
}
/// Whether any catalogue row references `(pack, key)`. Unknown key kinds count as referenced.
pub fn referenced(db: &Connection, pack: &str, key: &str) -> Result<bool> {
    let exists = |sql: &str, a: &str| -> Result<bool> {
        Ok(db.prepare_cached(sql)?.query_row(params![a, pack], |r| r.get(0))?)
    };
    Ok(if let Some(id) = key.strip_prefix("a/") {
        exists("SELECT EXISTS(SELECT 1 FROM audio_objects WHERE id=?1 AND pack=?2)", id)?
    } else if let Some(id) = key.strip_prefix("v/") {
        exists("SELECT EXISTS(SELECT 1 FROM video_samples WHERE sha256=?1 AND pack=?2)", id)?
    } else if let Some(rest) = key.strip_prefix("i/") {
        let (id, ext) = rest.rsplit_once('.').unwrap_or((rest, ""));
        let mime: Option<String> = db
            .prepare_cached("SELECT mime FROM images WHERE id=?1 AND pack=?2")?
            .query_row(params![id, pack], |r| r.get(0))
            .optional()?;
        mime.is_some_and(|m| image_ext(&m).is_ok_and(|e| e == ext))
    } else if let Some(sha) = key.strip_prefix("c/") {
        exists("SELECT EXISTS(SELECT 1 FROM cold_chunks WHERE sha256=?1 AND pack=?2)", sha)?
    } else if let Some(sha) = key.strip_prefix("l/") {
        exists("SELECT EXISTS(SELECT 1 FROM logs WHERE sha256=?1 AND pack=?2)", sha)?
    } else {
        true
    })
}
fn delete_unreferenced(db: &Connection, root: &Path, pack: &str, keys: &[String], secure: bool) -> Result<usize> {
    let mut doomed = vec![];
    for key in keys {
        if !referenced(db, pack, key)? {
            doomed.push(key.clone());
        }
    }
    if crate::video_file::is_location(pack) {
        // A video sample in its epoch's file (`video_file`): the file goes whole once no row names it (tiering moved its
        // epoch to the month pack, or a forget removed it); while another part of it is still named, the sample's bytes
        // are zeroed in place, so a forgotten frame never stays readable (review of 8 Dec: also when not `secure`).
        let _ = secure;
        if doomed.is_empty() {
            return Ok(0);
        }
        let (file, _, _) = crate::video_file::parse(pack)?;
        if !crate::video_file::release(db, root, &file)? {
            crate::video_file::zero(root, pack)?;
        }
        return Ok(doomed.len());
    }
    if !doomed.is_empty() && pack_path(root, pack)?.is_file() {
        // In the same index transaction: a publisher that read the count before writing its blobs sees it change.
        db.execute(
            "INSERT INTO store_meta VALUES('collections','1') ON CONFLICT(key) DO UPDATE SET value=CAST(value AS INTEGER)+1",
            [],
        )?;
        with_pack(root, pack, |p| {
            // A forgotten range's blobs leave zeroed pages, not readable ones (`collect_secure`). The pooled
            // connection goes back with the setting off.
            if secure {
                p.execute_batch("PRAGMA secure_delete=ON")?;
            }
            let deleted = (|| -> Result<()> {
                let tx = p.unchecked_transaction()?;
                for key in &doomed {
                    tx.prepare_cached("DELETE FROM blobs WHERE key=?1")?.execute([key])?;
                }
                tx.commit()?;
                Ok(())
            })();
            if secure {
                p.execute_batch("PRAGMA secure_delete=OFF")?;
            }
            deleted
        })?;
    }
    Ok(doomed.len())
}
/// Collection steps that removed blobs from a pack, store-wide (`store_meta`), counted in the transaction that removed
/// them. A publisher that reads it before committing its blobs and finds it unchanged under the write lock knows those
/// blobs are still there (`audio::publish_put`).
pub fn collections(db: &Connection) -> Result<i64> {
    Ok(db
        .query_row("SELECT CAST(value AS INTEGER) FROM store_meta WHERE key='collections'", [], |r| r.get(0))
        .optional()?
        .unwrap_or(0))
}
/// Queued blobs one collection step removes at most.
pub const COLLECT_KEYS: usize = 256;
/// Removes up to `limit` queued blobs, inside the caller's write transaction (a background job), under the exclusive
/// lifetime lock taken without waiting: while a reader holds the shared one, nothing is removed and 0 comes back.
pub fn collect(db: &Connection, root: &Path, limit: usize) -> Result<usize> {
    collect_with(db, root, limit, false)
}
/// `collect`, with the freed pack pages overwritten with zeros (SQLite `secure_delete`), for a forgotten range
/// (`forget.rs`): its content must not stay readable in free pages until they are reused.
pub fn collect_secure(db: &Connection, root: &Path, limit: usize) -> Result<usize> {
    collect_with(db, root, limit, true)
}
fn collect_with(db: &Connection, root: &Path, limit: usize, secure: bool) -> Result<usize> {
    let Some(_lock) = crate::compact::exclusive_lock(root)? else { return Ok(0) };
    let queued: Vec<(String, String)> = db
        .prepare("SELECT pack,key FROM gc_blobs ORDER BY pack,key LIMIT ?1")?
        .query_map([limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    if queued.is_empty() {
        return Ok(0);
    }
    let mut by_pack: HashMap<String, Vec<String>> = HashMap::new();
    for (pack, key) in &queued {
        by_pack.entry(pack.clone()).or_default().push(key.clone());
    }
    let mut removed = 0;
    // The index write lock is held across the pack deletion: a publisher checking its blob
    // either commits before (and the blob stays referenced) or after (and rewrites it).
    ensure!(!db.is_autocommit(), "collection runs inside a write transaction");
    for (pack, keys) in &by_pack {
        removed += delete_unreferenced(db, root, pack, keys, secure)?;
        for key in keys {
            db.prepare_cached("DELETE FROM gc_blobs WHERE pack=?1 AND key=?2")?.execute(params![pack, key])?;
        }
    }
    Ok(removed)
}
/// Removes unreferenced blobs older than the grace period, `budget` keys per pack per call, resuming from a cursor,
/// inside the caller's write transaction (a background job), under the exclusive lifetime lock taken without waiting.
pub fn sweep(db: &Connection, root: &Path, now: u64, budget: usize) -> Result<usize> {
    let Some(_lock) = crate::compact::exclusive_lock(root)? else { return Ok(0) };
    ensure!(!db.is_autocommit(), "the sweep runs inside a write transaction");
    let mut removed = 0;
    for pack in packs(root)? {
        let cursor_key = format!("sweep:{pack}");
        let cursor: String = db
            .query_row("SELECT value FROM store_meta WHERE key=?1", [&cursor_key], |r| r.get(0))
            .optional()?
            .unwrap_or_default();
        let keys: Vec<(String, i64)> = with_pack(root, &pack, |p| {
            Ok(p.prepare("SELECT key,added_ns FROM blobs WHERE key>?1 ORDER BY key LIMIT ?2")?
                .query_map(params![cursor, budget as i64], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?)
        })?;
        let next = if keys.len() < budget {
            String::new()
        } else {
            keys.last().map(|k| k.0.clone()).unwrap_or_default()
        };
        let old: Vec<String> = keys
            .into_iter()
            .filter(|(_, added)| (*added as u64).saturating_add(ORPHAN_GRACE_NS) <= now)
            .map(|(k, _)| k)
            .collect();
        removed += delete_unreferenced(db, root, &pack, &old, false)?;
        db.execute(
            "INSERT INTO store_meta VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![cursor_key, next],
        )?;
    }
    // Screen sample files no row names, untouched for the grace period (a crash, a refused release, an epoch dropped
    // without closing).
    removed += crate::video_file::sweep(db, root, std::time::Duration::from_nanos(ORPHAN_GRACE_NS))?;
    Ok(removed)
}
/// Pages one reclaim step frees at most.
pub const RECLAIM_PAGES: u32 = 512;
/// Free disk below which routine compaction still gives freed pages back to the disk (`routine_reclaim`): well above
/// the app's capture floor (10 GiB by default) plus its compaction margin (2 GiB), so a nearly full disk still gets
/// space back before recording stops.
pub const RECLAIM_BELOW_FREE: u64 = 32 << 30;
thread_local! {
    /// Tests: the free-disk threshold `routine_reclaim` uses on this thread.
    static RECLAIM_BELOW: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}
#[doc(hidden)]
pub fn set_reclaim_below_for_tests(bytes: Option<u64>) {
    RECLAIM_BELOW.with(|c| c.set(bytes));
}
/// This process's disk writes so far, from the kernel (`proc_pid_rusage`): logical bytes written, and bytes the disk
/// wrote (lab measurements of write volume, bug note 2026-12-08T00-06-09).
#[doc(hidden)]
pub fn process_disk_writes() -> Option<(u64, u64)> {
    #[cfg(target_os = "macos")]
    {
        let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is a zeroed rusage_info_v4, the flavour asked for; the call only fills it.
        let code = unsafe { libc::proc_pid_rusage(std::process::id() as i32, libc::RUSAGE_INFO_V4, &mut info as *mut _ as *mut libc::rusage_info_t) };
        (code == 0).then_some((info.ri_logical_writes, info.ri_diskio_byteswritten))
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}
/// Free bytes on the volume holding `root` (`None`: unknown).
pub fn free_disk(root: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(root.as_os_str().as_bytes()).ok()?;
    let mut v: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid NUL-terminated path and `v` a zeroed out-parameter of the right type.
    (unsafe { libc::statvfs(c.as_ptr(), &mut v) } == 0).then(|| (v.f_bavail as u64).saturating_mul(v.f_frsize as u64))
}
/// Whether routine compaction (audio groups, chunks, screenshots, video tiering) should give the pages it freed back to
/// the disk now. Only when the disk is nearly full: otherwise the free pages stay in the file and tomorrow's inserts
/// reuse them. `incremental_vacuum` moves live pages to the file's front and writes each twice (WAL, then checkpoint):
/// on 7 Dec it kept shrinking a 31 GB hot pack that grew back minutes later, about 115 GB a day of physical writes
/// (bug note 2026-12-08T00-06-09 item 4; lab/ssd-review-1207/fable.md). The explicit `compact::collect_now` (the CLI,
/// a night job) and a forget's zeroing still reclaim.
pub fn routine_reclaim(root: &Path) -> bool {
    let below = RECLAIM_BELOW.with(|c| c.get()).unwrap_or(RECLAIM_BELOW_FREE);
    free_disk(root).is_some_and(|free| free < below)
}
/// Frees up to `pages` SQLite pages, `RECLAIM_PAGES` per statement. Inside a write transaction (a background job) pass
/// at most `RECLAIM_PAGES`, so one job stays short.
pub fn reclaim(db: &Connection, pages: u32) -> Result<()> {
    let mut left = pages;
    while left > 0 {
        let step = left.min(RECLAIM_PAGES);
        let freelist: i64 = db.query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
        if freelist == 0 {
            break;
        }
        // This pragma returns one row per freed page. execute_batch only steps once.
        let mut stmt = db.prepare(&format!("PRAGMA incremental_vacuum({step})"))?;
        let mut rows = stmt.query([])?;
        while rows.next()?.is_some() {}
        left -= step;
    }
    Ok(())
}
pub fn reclaim_pack(root: &Path, pack: &str, pages: u32) -> Result<()> {
    if !pack_path(root, pack)?.is_file() {
        return Ok(());
    }
    with_pack(root, pack, |p| reclaim(p, pages))
}

/// Archives a log or other per-launch file into the session's `logs`, zstd-compressed and
/// verified. Re-archiving identical bytes under the same name is a no-op. Returns once the row is committed (its
/// caller deletes or rewrites the source next).
pub fn archive_log(session: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    archive_log_at(session,name,bytes,None)
}

/// Only the internal observation retirement path supplies source timestamps.
/// An imported file with the same shape is never classified by its contents.
pub fn archive_observation(session: &Path, name: &str, bytes: &[u8], capture_ms: u64) -> Result<()> {
    let capture = capture_ms.checked_mul(1_000_000).filter(|n| *n < i64::MAX as u64).context("invalid capture time")?;
    archive_log_at(session,name,bytes,Some(capture))
}

fn archive_log_at(session: &Path, name: &str, bytes: &[u8], capture: Option<u64>) -> Result<()> {
    let (root, session_name) = locate(session)?;
    let started = std::time::Instant::now();
    let packed = std::sync::Arc::new(crate::compress_log(bytes)?);
    let sha = hash(bytes);
    let pack = month(wall_ns());
    let (name, raw) = (name.to_owned(), bytes.len() as i64);
    // The agent's loop retires payloads through here: it waits at most `live::COMMIT_WAIT`, then hears "the archive
    // is busy" and keeps its source; the row still lands later (archiving the same bytes again is a no-op).
    let queue = crate::live::Queue::shared(&root)?;
    let wait = crate::live::COMMIT_WAIT.saturating_sub(started.elapsed());
    let path = pack_path(&root, &pack)?;
    let key = log_key(&sha);
    let data = packed.clone();
    let prewrite_key = key.clone();
    queue.retire_log(wait, move || {
        // Never wait on a lent connection or a competing pack writer inside
        // the index transaction. Don't carry a pack write lock into it either.
        let blob = open_pack(&path)?;
        if capture.is_none() {
            blob.execute("INSERT OR IGNORE INTO blobs(key,added_ns,data) VALUES(?,?,?)",
                         params![prewrite_key, wall_ns() as i64, data.as_slice()])?;
        } else {
            // Wait out existing contention without writing observation bytes.
            blob.execute_batch("BEGIN IMMEDIATE; ROLLBACK")?;
        }
        blob.busy_timeout(Duration::ZERO)?;
        Ok(blob)
    }, move |db, blob| {
        if let Some(t) = capture {
            if crate::forget::input_overlap(db,t,t+1)? { return Ok(true) }
        }
        // A collection or competing pack write can race preparation.
        // Retry on the pack worker before making any catalogue changes.
        let ensure = || -> rusqlite::Result<()> {
            if !blob.query_row("SELECT EXISTS(SELECT 1 FROM blobs WHERE key=?)", [&key], |r| r.get::<_,bool>(0))? {
                blob.execute("INSERT OR IGNORE INTO blobs(key,added_ns,data) VALUES(?,?,?)",
                             params![key, wall_ns() as i64, packed.as_slice()])?;
            }
            Ok(())
        };
        if let Err(e) = ensure() {
            if matches!(e.sqlite_error_code(), Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked | rusqlite::ErrorCode::DiskFull)) {
                return Ok(false);
            }
            return Err(e.into());
        }
        let id = ensure_session(db, &session_name)?;
        let existing: Option<String> = db
            .query_row("SELECT sha256 FROM logs WHERE session=?1 AND name=?2", params![id, name], |r| r.get(0))
            .optional()?;
        match existing {
            Some(s) if s == sha => {}
            Some(_) => anyhow::bail!("archive log {name} already holds different bytes"),
            None => {
                db.execute(
                    "INSERT INTO logs(session,name,raw_bytes,sha256,pack,wall_ns) VALUES(?1,?2,?3,?4,?5,?6)",
                    params![id, name, raw, sha, pack, wall_ns() as i64],
                )?;
                if let Some(t) = capture {
                    db.execute("INSERT INTO observation_logs(log_id,capture_ns) VALUES(?,?)",params![db.last_insert_rowid(),t as i64])?;
                }
            }
        }
        Ok(true)
    })
}
/// A SQLite file's consistent bytes, committed WAL included (online backup to a private temp file).
pub fn sqlite_bytes(path: &Path) -> Result<Vec<u8>> {
    let src = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).or_else(|_| Connection::open(path))?;
    src.busy_timeout(Duration::from_secs(10))?;
    let temp = tempfile::tempdir()?;
    let out = temp.path().join("copy.sqlite");
    src.backup(rusqlite::MAIN_DB, &out, None)?;
    Ok(std::fs::read(out)?)
}
/// One archived log's original bytes.
pub fn read_log(session: &Path, name: &str) -> Result<Vec<u8>> {
    let (root, session_name) = locate(session)?;
    let db = open(&root)?;
    let (sha, pack): (String, String) = db.query_row(
        "SELECT l.sha256,l.pack FROM logs l JOIN sessions s ON s.id=l.session WHERE s.name=?1 AND l.name=?2",
        params![session_name, name],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let packed = get(&root, &pack, &log_key(&sha))?.context("archived log blob missing")?;
    let bytes = crate::decompress_log(&packed)?;
    ensure!(hash(&bytes) == sha, "archived log checksum mismatch");
    Ok(bytes)
}
/// Archived log names of one session.
pub fn logs(session: &Path) -> Result<Vec<String>> {
    let (root, session_name) = locate(session)?;
    let db = open(&root)?;
    let names = db
        .prepare("SELECT l.name FROM logs l JOIN sessions s ON s.id=l.session WHERE s.name=?1 ORDER BY l.id")?
        .query_map([session_name], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;
    /// 24 Oct 02:31: Quit waited behind a compaction step holding the write lock. A preempted compactor's running
    /// statement stops at once, its transaction rolls back, and the lock is free for the next writer.
    #[test]
    fn a_preempted_compaction_statement_stops_and_frees_the_write_lock() {
        use std::sync::{atomic::{AtomicBool, Ordering}, Arc};
        let t = tempfile::tempdir().unwrap();
        open(t.path()).unwrap().execute_batch("CREATE TABLE held(x)").unwrap();
        let flag = Arc::new(AtomicBool::new(false));
        let (root, preempt) = (t.path().to_path_buf(), flag.clone());
        let (locked_tx, locked) = std::sync::mpsc::channel();
        let step = std::thread::spawn(move || {
            interrupt_when(preempt);
            let db = open(&root).unwrap();
            db.execute_batch("BEGIN IMMEDIATE; INSERT INTO held VALUES(1);").unwrap();
            locked_tx.send(()).unwrap();
            // A step that would hold the lock for minutes.
            let r = db.query_row("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n) SELECT count(*) FROM n", [], |r| r.get::<_, i64>(0));
            assert!(r.is_err(), "the statement ran to completion");
        });
        locked.recv().unwrap();
        // `open` itself waits for the lock (its pragmas): a plain connection plays the live writer.
        let live = Connection::open(t.path().join(INDEX)).unwrap();
        live.busy_timeout(Duration::ZERO).unwrap();
        assert!(live.execute("INSERT INTO held VALUES(2)", []).is_err(), "the step holds the write lock");
        let started = std::time::Instant::now();
        flag.store(true, Ordering::Release);
        step.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(2), "stopped after {:?}", started.elapsed());
        live.busy_timeout(Duration::from_secs(5)).unwrap();
        live.execute("INSERT INTO held VALUES(2)", []).unwrap();
        let rows: i64 = live.query_row("SELECT count(*) FROM held", [], |r| r.get(0)).unwrap();
        assert_eq!(rows, 1, "the interrupted step's write rolled back");
    }
    #[test]
    fn months_and_names() {
        assert_eq!(month(0), "1970-01");
        // 2026-10-13T00:00:00Z
        assert_eq!(month(1_791_849_600_000_000_000), "2026-10");
        assert_eq!(month(1_791_849_600_000_000_000 - 13 * 86_400_000_000_000), "2026-09");
        assert!(pack_path(Path::new("/a"), "2026-10").is_ok());
        assert!(pack_path(Path::new("/a"), "../x").is_err());
        assert!(locate(Path::new("/a/session-1-x")).is_ok());
        assert!(locate(Path::new("/a/.tmpXYZ")).is_err());
        assert!(locate(Path::new("/a/session-1/../b")).is_err());
    }
    #[test]
    fn collector_keeps_referenced_blobs_and_sweep_respects_grace() -> Result<()> {
        let t = tempfile::tempdir()?;
        let db = open(t.path())?;
        put(t.path(), HOT, &[(audio_key("x"), b"one"), (audio_key("y"), b"two")])?;
        db.execute("INSERT INTO audio_objects VALUES('x',1,1,1,'raw','hot',?1)", [hash(b"one")])?;
        queue_gc(&db, HOT, &audio_key("x"))?;
        queue_gc(&db, HOT, &audio_key("y"))?;
        let collect_in = |db: &Connection| -> Result<usize> { db.execute_batch("BEGIN IMMEDIATE")?; let n = collect(db, t.path(), 10)?; db.execute_batch("COMMIT")?; Ok(n) };
        let sweep_in = |db: &Connection, now: u64| -> Result<usize> { db.execute_batch("BEGIN IMMEDIATE")?; let n = sweep(db, t.path(), now, 100)?; db.execute_batch("COMMIT")?; Ok(n) };
        assert_eq!(collect_in(&db)?, 1);
        assert!(has(t.path(), HOT, &audio_key("x"))?);
        assert!(!has(t.path(), HOT, &audio_key("y"))?);
        put(t.path(), HOT, &[(audio_key("z"), b"orphan")])?;
        assert_eq!(sweep_in(&db, wall_ns())?, 0, "young orphans wait");
        assert_eq!(sweep_in(&db, wall_ns() + 2 * ORPHAN_GRACE_NS)?, 1);
        assert!(has(t.path(), HOT, &audio_key("x"))?);
        Ok(())
    }
    #[test]
    fn legacy_owner_is_scoped_to_pre_upgrade_sessions_even_after_trigger_repair() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(SCHEMA)?;
        db.execute_batch("INSERT INTO utterances(session,id,wall_ms,source_id,speaker) VALUES (1,'old',1,'mic:x','Morgan'),(1,'old-guest',1,'phone:x','User');
                          CREATE TRIGGER chat_changes_insert_v2 AFTER INSERT ON utterances BEGIN
                          SELECT 1 WHERE (NEW.wall_ms IS NOT NULL AND NEW.speaker = 'Morgan' AND (NEW.source_id LIKE 'mic:%' OR NEW.source_id LIKE 'phone:%')); END;")?;
        let visible = || -> Result<String> {
            let (predicate, label) = chat_predicate(&db)?;
            let sql = format!("SELECT group_concat(id) FROM (SELECT id FROM utterances WHERE {predicate} ORDER BY session)");
            Ok(db.query_row(&sql, [label], |r| r.get(0))?)
        };
        assert_eq!(visible()?, "old");
        chat_changes(&db)?;
        let ddl: String = db.query_row("SELECT group_concat(sql) FROM sqlite_master WHERE type='trigger'", [], |r| r.get(0))?;
        assert!(!ddl.contains("Morgan"), "the installed triggers use role data");
        db.execute_batch("INSERT INTO utterances(session,id,wall_ms,source_id,speaker) VALUES
                            (2,'new',2,'phone:x','User'),(2,'guest',3,'mic:x','Morgan'),(2,'app',4,'app:x','User');
                          UPDATE utterances SET text='edited' WHERE id IN ('old','old-guest');")?;
        assert_eq!(visible()?, "old,new");
        let n: i64 = db.query_row("SELECT n FROM chat_day_changes WHERE bucket=0", [], |r| r.get(0))?;
        assert_eq!(n, 3, "new owner insert and both sides of the legacy edit");
        db.execute_batch(&format!("DROP TRIGGER {}", CHAT_TRIGGERS[0]))?;
        chat_changes(&db)?;
        assert_eq!(visible()?, "old,new");
        Ok(())
    }

    #[test]
    fn every_chat_row_write_counts_in_its_bucket_and_a_reinstall_moves_the_epoch() -> Result<()> {
        let t = tempfile::tempdir()?;
        let db = open(t.path())?;
        let counts = |db: &Connection| -> Result<Vec<(i64, i64)>> {
            let mut q = db.prepare(&format!("SELECT bucket, n FROM {CHAT_CHANGES} ORDER BY bucket"))?;
            let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        };
        let epoch = counts(&db)?[0];
        assert_eq!(epoch.0, CHAT_EPOCH);
        let (a, b) = (10 * CHAT_BUCKET_MS + 5, 20 * CHAT_BUCKET_MS);
        db.execute("INSERT INTO utterances(session,id,wall_ms,source_id,speaker,text,decision) VALUES (1,'a',?1,'mic:shure','User','one','{\"outcome\":\"send\"}')", [a])?;
        db.execute("INSERT INTO utterances(session,id,wall_ms,source_id,speaker,text) VALUES (1,'n',NULL,'mic:shure','User','no time')", [])?;
        assert_eq!(counts(&db)?, vec![epoch, (10, 1)]);
        // A same-length edit counts; a changed outcome counts; a move counts in both buckets.
        db.execute("UPDATE utterances SET text='two' WHERE id='a'", [])?;
        assert_eq!(counts(&db)?, vec![epoch, (10, 3)], "old and new row both his: counted twice in one bucket");
        db.execute("UPDATE utterances SET decision='{\"outcome\":\"held\"}' WHERE id='a'", [])?;
        assert_eq!(counts(&db)?, vec![epoch, (10, 5)]);
        db.execute("UPDATE utterances SET wall_ms=?1 WHERE id='a'", [b])?;
        assert_eq!(counts(&db)?, vec![epoch, (10, 6), (20, 1)]);
        // What the history does not read moves nothing: word timings, notes, a decision with the same outcome.
        db.execute("UPDATE utterances SET words='[1,2]', notes='n' WHERE id='a'", [])?;
        db.execute("UPDATE utterances SET decision='{\"outcome\":\"held\",\"why\":\"x\"}' WHERE id='a'", [])?;
        assert_eq!(counts(&db)?, vec![epoch, (10, 6), (20, 1)]);
        // Other voices move nothing, however they are written.
        db.execute("INSERT INTO utterances(session,id,wall_ms,source_id,speaker,text) VALUES (1,'k',?1,'app:discord','Kuba','hi')", [a])?;
        db.execute("INSERT INTO utterances(session,id,wall_ms,source_id,speaker,text) VALUES (1,'s',?1,'mic:shure','Morgan','hey')", [a])?;
        db.execute("UPDATE utterances SET speaker='Ola', text='hello', decision='{\"outcome\":\"send\"}' WHERE id IN ('k','s')", [])?;
        db.execute("DELETE FROM utterances WHERE id IN ('k','s')", [])?;
        assert_eq!(counts(&db)?, vec![epoch, (10, 6), (20, 1)]);
        // A rename into or out of Toby's lines counts: the row joins or leaves his history.
        db.execute("INSERT INTO utterances(session,id,wall_ms,source_id,speaker,text) VALUES (1,'r',?1,'mic:shure','Speaker 2','mine')", [a])?;
        db.execute("UPDATE utterances SET speaker='User' WHERE id='r'", [])?;
        assert_eq!(counts(&db)?, vec![epoch, (10, 7), (20, 1)]);
        db.execute("UPDATE utterances SET speaker='Speaker 2' WHERE id='r'", [])?;
        assert_eq!(counts(&db)?, vec![epoch, (10, 8), (20, 1)]);
        // A delete (Forget) counts.
        db.execute("DELETE FROM utterances WHERE id='a'", [])?;
        assert_eq!(counts(&db)?, vec![epoch, (10, 8), (20, 2)]);
        // A decision that is no JSON never fails the write.
        db.execute("INSERT INTO utterances(session,id,wall_ms,source_id,speaker,text,decision) VALUES (1,'j',?1,'phone:mic','User','x','not json')", [a])?;
        db.execute("UPDATE utterances SET decision='still not' WHERE id='j'", [])?;
        assert_eq!(counts(&db)?, vec![epoch, (10, 11), (20, 2)]);
        // Nothing of the words is kept.
        let schema: String = db.query_row(&format!("SELECT group_concat(sql) FROM sqlite_master WHERE tbl_name='{CHAT_CHANGES}'"), [], |r| r.get(0))?;
        assert!(!schema.contains("text") && !schema.contains("id TEXT"), "{schema}");
        // Replacing an older trigger starts a later epoch.
        db.execute_batch(&format!("DROP TRIGGER {}; CREATE TRIGGER {} AFTER UPDATE ON utterances BEGIN SELECT 1; END;", CHAT_TRIGGERS[1], OLD_CHAT_TRIGGERS[4]))?;
        db.execute("UPDATE utterances SET text='unseen' WHERE id='n'", [])?;
        chat_changes(&db)?;
        let again = counts(&db)?;
        assert!(again[0].1 > epoch.1, "{again:?}");
        let old: i64 = db.query_row(&format!("SELECT count(*) FROM sqlite_master WHERE type='trigger' AND name IN ('{}')", OLD_CHAT_TRIGGERS.join("','")), [], |r| r.get(0))?;
        assert_eq!(old, 0, "the earlier triggers are gone");
        chat_changes(&db)?;
        assert_eq!(counts(&db)?, again, "installed triggers leave the epoch alone");
        Ok(())
    }
    #[test]
    fn a_failed_forget_cut_leaves_the_counters_and_no_capture_behind() -> Result<()> {
        let t = tempfile::tempdir()?;
        let db = open(t.path())?;
        let counts = |db: &Connection| -> Result<Vec<(i64, i64)>> {
            let mut q = db.prepare(&format!("SELECT bucket, n FROM {CHAT_CHANGES} ORDER BY bucket"))?;
            let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        };
        let capture = |db: &Connection| -> Result<i64> {
            Ok(db.query_row("SELECT count(*) FROM sqlite_temp_master WHERE type='trigger' AND name='chat_forget_capture'", [], |r| r.get(0))?)
        };
        db.execute("INSERT INTO utterances(session,id,wall_ms,source_id,speaker,text) VALUES (1,'a',?1,'mic:shure','User','one')", [10 * CHAT_BUCKET_MS])?;
        db.execute("INSERT INTO utterances(session,id,wall_ms,source_id,speaker,text) VALUES (1,'k',?1,'mic:shure','Kuba','two')", [30 * CHAT_BUCKET_MS])?;
        db.execute("INSERT INTO utterances(session,id,wall_ms,source_id,speaker,text) VALUES (1,'t',?1,'mic:shure','User','six')", [30 * CHAT_BUCKET_MS])?;
        let before = counts(&db)?;
        let range = |b: i64| ((b * CHAT_BUCKET_MS) as u64 * 1_000_000, ((b + 1) * CHAT_BUCKET_MS) as u64 * 1_000_000);
        // A cut that fails: the transaction it ran in is rolled back by its caller; the capture is gone either way.
        db.execute_batch("SAVEPOINT cut")?;
        let (from, to) = range(10);
        let failed = forget_chat_changes(&db, from, to, || -> Result<()> {
            db.execute("DELETE FROM utterances WHERE id='a'", [])?;
            anyhow::bail!("the cut failed")
        });
        assert!(failed.is_err());
        assert_eq!(capture(&db)?, 0, "the temporary capture never outlives the cut");
        db.execute_batch("ROLLBACK TO cut; RELEASE cut")?;
        assert_eq!(counts(&db)?, before);
        // Another voice's delete outside the range moves no bucket; Toby's own does, his delete included.
        let (from, to) = range(20);
        forget_chat_changes(&db, from, to, || Ok(db.execute("DELETE FROM utterances WHERE id='k'", [])?))?;
        assert_eq!(counts(&db)?, before);
        forget_chat_changes(&db, from, to, || Ok(db.execute("DELETE FROM utterances WHERE id='t'", [])?))?;
        assert_eq!(counts(&db)?, vec![before[0], (10, 1)]);
        assert_eq!(capture(&db)?, 0);
        Ok(())
    }
    #[test]
    fn pack_connections_align_wal_autocheckpoint_without_weakening_durability() -> Result<()> {
        let t = tempfile::tempdir()?;
        let payload = vec![0x5au8; 65_536];
        // Write the same 80 × 64 KiB (>5 MiB, >1,280 WAL pages) across 5 multi-blob commits rather than 80 serial
        // F_FULLFSYNC barriers so parallel test execution does not starve concurrent WAL-restart tests on NVMe sync.
        for batch in 0..5u32 {
            let keys: Vec<String> = (0..16u32)
                .map(|j| audio_key(&format!("pack-ckpt-{:04}", batch * 16 + j)))
                .collect();
            let items: Vec<(String, &[u8])> = keys.into_iter().map(|k| (k, payload.as_slice())).collect();
            put(t.path(), HOT, &items)?;
        }
        let path = pack_path(t.path(), HOT)?;
        let wal_bytes = std::fs::metadata(format!("{}-wal", path.display()))?.len();
        assert!(wal_bytes > (5 << 20), "pack WAL stayed past 1,000 pages without premature 4 MB auto-checkpoint: {wal_bytes} B");
        let (autockpt, sync, fullfsync, ckpt_fullfsync, limit, busy, log, copied) = with_pack(t.path(), HOT, |p| {
            let autockpt: i64 = p.query_row("PRAGMA wal_autocheckpoint", [], |r| r.get(0))?;
            let sync: i64 = p.query_row("PRAGMA synchronous", [], |r| r.get(0))?;
            let fullfsync: i64 = p.query_row("PRAGMA fullfsync", [], |r| r.get(0))?;
            let ckpt_fullfsync: i64 = p.query_row("PRAGMA checkpoint_fullfsync", [], |r| r.get(0))?;
            let limit: i64 = p.query_row("PRAGMA journal_size_limit", [], |r| r.get(0))?;
            let (busy, log, copied): (i64, i64, i64) =
                p.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            Ok((autockpt, sync, fullfsync, ckpt_fullfsync, limit, busy, log, copied))
        })?;
        assert_eq!(autockpt, i64::from(PACK_CHECKPOINT_PAGES));
        assert_eq!((sync, fullfsync, ckpt_fullfsync, limit), (2, 1, 1, 64 << 20));
        assert_eq!(busy, 0);
        assert!(log > 1000, "WAL held all commits past SQLite's 1,000-page default: {log} frames");
        assert_eq!(copied, log);
        assert_eq!(get(t.path(), HOT, &audio_key("pack-ckpt-0000"))?, Some(payload.clone()));
        assert_eq!(get(t.path(), HOT, &audio_key("pack-ckpt-0079"))?, Some(payload));
        Ok(())
    }
}
