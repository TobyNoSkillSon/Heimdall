//! Screen and camera samples written once, to one append-only file per epoch, instead of as blobs in
//! `packs/hot.sqlite`. A blob in a WAL database is written twice (into the WAL, then copied back by the checkpoint);
//! a sample appended here is written once (bug notes 2026-12-07T23-44-24 and 2026-12-08T00-06-09 item 5; Toby,
//! 8 Dec 13:39: "Video recordings are still written to disk twice ... we don't want unnecessary writes"). On by default;
//! `HEIMDALL_VIDEO_FILES=0` puts new samples back into the hot pack. Design: `docs/archive/video-files.md`.
//!
//! The index stays the authority. A batch of samples is appended and synced first; only then are its
//! `video_samples` rows committed. A row's `pack` names where its bytes are: `hvs:<file>:<offset>:<len>`, where `<file>`
//! is `<epoch>-<creation wall ns>`, a name never used twice (an epoch ID can be: SQLite hands a deleted top row ID out
//! again, and a forget can delete the newest epochs; review of 8 Dec). Its
//! `sha256` checks them on every read. Bytes past the last committed row are an interrupted batch: they are never
//! read, and the file goes whole once no row names it. No committed byte is ever moved or rewritten; a forget zeroes the
//! forgotten samples' bytes in place (the user's explicit request, as `secure_delete` does for pack pages).
//!
//! File layout: a 32-byte header (`HVS1`, format, and the epoch it was opened for: session, display, start), then the
//! samples back to back, each its own bytes exactly as the encoder gave them; framing lives in the index row.
use anyhow::{ensure, Context, Result};
use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 4] = b"HVS1";
const FORMAT: u32 = 2;
pub const HEADER: u64 = 32;
/// The `pack` prefix of a sample kept in a file.
pub const PREFIX: &str = "hvs:";

/// On unless `HEIMDALL_VIDEO_FILES=0` (then new samples go into the hot pack, as before 8 Dec).
pub fn enabled() -> bool {
    std::env::var("HEIMDALL_VIDEO_FILES").map_or(true, |v| v != "0")
}

/// `<archive>/video/<file>.hvs`.
pub fn path(root: &Path, file: &str) -> PathBuf {
    root.join("video").join(format!("{file}.hvs"))
}

/// A new file name for an epoch: its ID and the wall time it was made.
pub fn name(segment: i64) -> String {
    format!("{segment}-{}", crate::wall_ns())
}

/// The newest file made for an epoch, if any (diagnostics and tests).
pub fn of_epoch(root: &Path, segment: i64) -> Option<String> {
    let prefix = format!("{segment}-");
    std::fs::read_dir(root.join("video"))
        .ok()?
        .flatten()
        .filter_map(|e| e.path().file_stem().and_then(|s| s.to_str()).map(str::to_owned))
        .filter(|s| s.starts_with(&prefix) && valid_name(s))
        .max_by_key(|s| s[prefix.len()..].parse::<u64>().unwrap_or(0))
}

fn segment_of(file: &str) -> Option<i64> {
    file.split_once('-')?.0.parse().ok()
}

fn valid_name(file: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
    file.split_once('-').is_some_and(|(a, b)| digits(a) && digits(b))
}

/// The epoch a file was opened for: where its samples' rows are found (a forget's split moves the part after its range
/// to a new epoch of the same session and display, starting inside the old one's minute).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Origin {
    pub session: i64,
    pub display: u32,
    pub start_ns: u64,
}

/// Where one committed sample lives: what its index row records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placed {
    pub offset: u64,
    pub len: u64,
    pub sha256: String,
}

/// The `pack` of a sample placed in `file`.
pub fn location(file: &str, placed: &Placed) -> String {
    location_raw(file, placed.offset, placed.len)
}

/// The `pack` of a sample placed in `file` at `(offset, len)` without requiring a re-computed hash.
pub fn location_raw(file: &str, offset: u64, len: u64) -> String {
    format!("{PREFIX}{file}:{offset}:{len}")
}

/// Whether a `pack` names a file location rather than a pack database.
pub fn is_location(pack: &str) -> bool {
    pack.starts_with(PREFIX)
}

/// `(file, offset, len)` of a file location.
pub fn parse(pack: &str) -> Result<(String, u64, u64)> {
    let rest = pack.strip_prefix(PREFIX).with_context(|| format!("not a video file location: {pack}"))?;
    let mut it = rest.split(':');
    let (Some(f), Some(o), Some(l), None) = (it.next(), it.next(), it.next(), it.next()) else {
        anyhow::bail!("malformed video file location {pack}")
    };
    ensure!(valid_name(f), "malformed video file name in {pack}");
    let (file, offset, len) = (f.to_owned(), o.parse::<u64>()?, l.parse::<u64>()?);
    ensure!(offset >= HEADER && len > 0 && len <= crate::video::MAX_SAMPLE_BYTES as u64, "video file location out of bounds: {pack}");
    Ok((file, offset, len))
}

/// The file locations' prefix range for one file: every `pack` of its samples sorts in `[lo, hi)`.
pub fn range_of(file: &str) -> (String, String) {
    (format!("{PREFIX}{file}:"), format!("{PREFIX}{file};"))
}

/// Appends samples to one epoch's file.
pub struct Appender {
    file: File,
    end: u64,
    name: String,
}

impl Appender {
    /// Creates the file for a new epoch (`name`). A file already there is never truncated or appended to: the caller
    /// keeps that epoch's samples in the hot pack instead.
    pub fn create(root: &Path, file: &str, origin: Origin) -> Result<Self> {
        ensure!(valid_name(file), "invalid video file name {file}");
        let path = path(root, file);
        let dir = path.parent().context("video file parent")?;
        crate::private_dir(dir)?;
        let f = OpenOptions::new().read(true).write(true).create_new(true).open(&path).with_context(|| format!("video file {} exists", path.display()))?;
        // The new name reaches the disk before any row can name it (once per epoch, about once a minute).
        File::open(dir).and_then(|d| d.sync_all())?;
        let mut header = [0u8; HEADER as usize];
        header[..4].copy_from_slice(MAGIC);
        header[4..8].copy_from_slice(&FORMAT.to_le_bytes());
        header[8..16].copy_from_slice(&origin.session.to_le_bytes());
        header[16..20].copy_from_slice(&origin.display.to_le_bytes());
        header[24..32].copy_from_slice(&origin.start_ns.to_le_bytes());
        f.write_all_at(&header, 0)?;
        // The header reaches the disk with the first batch's sync.
        Ok(Self { file: f, end: HEADER, name: file.to_owned() })
    }

    /// The file's name, as `location` takes it.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Appends one batch and syncs it, before the caller commits the rows naming it: a barrier sync, so these bytes are
    /// on the disk before any later write (the index's WAL) is. Until the commit the bytes are an uncommitted tail.
    pub fn append(&mut self, samples: &[&[u8]]) -> Result<Vec<Placed>> {
        let spans = self.append_raw(samples)?;
        Ok(spans
            .into_iter()
            .zip(samples)
            .map(|((offset, len), s)| {
                crate::video::count_sample_hash();
                Placed { offset, len, sha256: crate::hash(s) }
            })
            .collect())
    }

    /// Appends one batch without recomputing SHA-256 over bytes the caller already hashed (`video::Writer::append_screen`).
    pub fn append_raw(&mut self, samples: &[&[u8]]) -> Result<Vec<(u64, u64)>> {
        if samples.is_empty() {
            return Ok(vec![]);
        }
        let mut spans = Vec::with_capacity(samples.len());
        let mut offset = self.end;
        for s in samples {
            let len = s.len() as u64;
            spans.push((offset, len));
            offset += len;
        }
        let write_result = if samples.len() == 1 {
            self.file.write_all_at(samples[0], self.end)
        } else {
            let mut buf = Vec::with_capacity((offset - self.end) as usize);
            for s in samples {
                buf.extend_from_slice(s);
            }
            self.file.write_all_at(&buf, self.end)
        };
        if let Err(e) = write_result {
            // A short write leaves a tail no row will name; the next batch starts after it, never over it.
            self.end = self.file.metadata().map_or(offset, |m| m.len().max(self.end));
            return Err(e.into());
        }
        barrier_sync(&self.file)?;
        self.end = offset;
        Ok(spans)
    }

    pub fn end(&self) -> u64 {
        self.end
    }
}

/// Orders this file's writes before every later write on the disk (`F_BARRIERFSYNC`), falling back to a full sync
/// where the file system refuses a barrier.
fn barrier_sync(file: &File) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_BARRIERFSYNC) } != -1 {
            return Ok(());
        }
        return crate::full_sync(file);
    }
    #[cfg(not(target_os = "macos"))]
    {
        file.sync_data()?;
        Ok(())
    }
}

fn read_header(file: &File) -> Result<Origin> {
    let mut header = [0u8; HEADER as usize];
    file.read_exact_at(&mut header, 0).context("video file header")?;
    ensure!(&header[..4] == MAGIC, "not a video sample file");
    let format = u32::from_le_bytes(header[4..8].try_into().unwrap());
    ensure!(format == FORMAT, "video sample file format {format} unknown");
    Ok(Origin {
        session: i64::from_le_bytes(header[8..16].try_into().unwrap()),
        display: u32::from_le_bytes(header[16..20].try_into().unwrap()),
        start_ns: u64::from_le_bytes(header[24..32].try_into().unwrap()),
    })
}

/// The bytes of one sample at a file location, checked against its hash; `None` when the file is gone.
pub fn read(root: &Path, pack: &str, sha256: &str) -> Result<Option<Vec<u8>>> {
    let (file, offset, len) = parse(pack)?;
    crate::video::count_hvs_file_open();
    let f = match File::open(path(root, &file)) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    read_from(&f, pack, offset, len, sha256).map(Some)
}

/// Like `read`, reusing an already-opened `.hvs` file handle across multiple samples of the same epoch (`files`).
pub fn read_cached(
    files: &mut std::collections::BTreeMap<String, File>,
    root: &Path,
    pack: &str,
    sha256: &str,
) -> Result<Option<Vec<u8>>> {
    let (file, offset, len) = parse(pack)?;
    if !files.contains_key(&file) {
        crate::video::count_hvs_file_open();
        let f = match File::open(path(root, &file)) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        files.insert(file.clone(), f);
    }
    read_from(&files[&file], pack, offset, len, sha256).map(Some)
}

fn read_from(f: &File, pack: &str, offset: u64, len: u64, sha256: &str) -> Result<Vec<u8>> {
    let mut data = vec![0u8; len as usize];
    f.read_exact_at(&mut data, offset).with_context(|| format!("archive blob {pack}/v/{sha256} missing"))?;
    ensure!(crate::hash(&data) == sha256, "archive blob {pack}/v/{sha256} checksum mismatch");
    Ok(data)
}

/// The length a file location records, when its file is still there (0 when gone).
pub fn stored_len(root: &Path, pack: &str) -> Result<u64> {
    let (file, _, len) = parse(pack)?;
    Ok(if path(root, &file).is_file() { len } else { 0 })
}

/// Overwrites one collected sample's bytes with zeros, in place, when its file stays because other samples in it are
/// still named: a forgotten frame's pixels must not stay readable until the whole file goes. Nothing else moves.
pub fn zero(root: &Path, pack: &str) -> Result<()> {
    let (file, offset, len) = parse(pack)?;
    let f = match OpenOptions::new().write(true).open(path(root, &file)) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let size = f.metadata()?.len();
    if offset >= size {
        return Ok(());
    }
    let len = len.min(size - offset);
    f.write_all_at(&vec![0u8; len as usize], offset)?;
    barrier_sync(&f)?;
    Ok(())
}

/// Whether any `video_samples` row still names `file`. Its rows live in the epoch it was opened for or in parts a
/// forget split off it: epochs of the same session and display starting within a few minutes after its start
/// (`video_time` index), each searched by its own key. A file whose header cannot be read counts as named.
pub fn named(db: &rusqlite::Connection, root: &Path, file: &str) -> Result<bool> {
    let f = match File::open(path(root, file)) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    // Shorter than its header (a crash before the first batch's sync): no sample can be in it, every location's offset
    // is past the header. Any other file whose header cannot be read counts as named.
    if f.metadata()?.len() < HEADER {
        return Ok(false);
    }
    let Ok(origin) = read_header(&f) else { return Ok(true) };
    let Some(segment) = segment_of(file) else { return Ok(true) };
    let (lo, hi) = range_of(file);
    let reach = 4 * crate::video::SEGMENT_NS;
    // Its own epoch still open: the same ID with the same session and start (an ID used again is another epoch).
    let open: bool = db
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM video_segments WHERE id=?1 AND closed=0 AND session=?2 AND start_ns=?3)")?
        .query_row(rusqlite::params![segment, origin.session, origin.start_ns as i64], |r| r.get(0))?;
    if open {
        return Ok(true);
    }
    let ids: Vec<i64> = db
        .prepare_cached("SELECT id FROM video_segments WHERE session=?1 AND display=?2 AND start_ns>=?3 AND start_ns<=?4 UNION SELECT ?5")?
        .query_map(rusqlite::params![origin.session, origin.display, origin.start_ns as i64, origin.start_ns.saturating_add(reach).min(i64::MAX as u64) as i64, segment], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for id in ids {
        let any: bool = db
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM video_samples WHERE segment=?1 AND pack>=?2 AND pack<?3)")?
            .query_row(rusqlite::params![id, lo, hi], |r| r.get(0))?;
        if any {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Removes `file` once no row names it (`named`), inside the caller's write transaction under the exclusive lifetime
/// lock (`store::collect`). An appender still open for it in this process keeps it. Returns whether it went.
pub fn release(db: &rusqlite::Connection, root: &Path, file: &str) -> Result<bool> {
    if crate::video::appending(root, file) || named(db, root, file)? {
        return Ok(false);
    }
    match std::fs::remove_file(path(root, file)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Releases every file older than `age` that no row names and no appender holds (`store::sweep`, under the exclusive
/// lifetime lock): what a refused release, a crash or an epoch dropped without closing left behind. Returns how many went.
pub fn sweep(db: &rusqlite::Connection, root: &Path, age: std::time::Duration) -> Result<usize> {
    let Ok(dir) = std::fs::read_dir(root.join("video")) else { return Ok(0) };
    let mut gone = 0;
    for e in dir.flatten() {
        let p = e.path();
        if p.extension().is_none_or(|x| x != "hvs") {
            continue;
        }
        let Some(file) = p.file_stem().and_then(|s| s.to_str()).filter(|s| valid_name(s)) else { continue };
        let old = e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|m| m.elapsed().ok()).is_some_and(|d| d >= age);
        if old && release(db, root, file)? {
            gone += 1;
        }
    }
    Ok(gone)
}

/// Removes the file of an epoch that closed without a sample (its header alone, or less), after its appender went.
pub fn discard_empty(root: &Path, file: &str) {
    let p = path(root, file);
    if std::fs::metadata(&p).is_ok_and(|m| m.len() <= HEADER) {
        let _ = std::fs::remove_file(p);
    }
}

/// Bytes and count of the video files on disk (diagnostics).
pub fn usage(root: &Path) -> (u64, usize) {
    let Ok(dir) = std::fs::read_dir(root.join("video")) else { return (0, 0) };
    dir.flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "hvs"))
        .filter_map(|e| e.metadata().ok())
        .fold((0, 0), |(b, n), m| (b + m.len(), n + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(n: usize, seed: u8) -> Vec<Vec<u8>> {
        (0..n).map(|i| (0..1000 + 37 * i).map(|j| (j as u8).wrapping_mul(31).wrapping_add(seed).wrapping_add(i as u8)).collect()).collect()
    }
    const ORIGIN: Origin = Origin { session: 3, display: 1, start_ns: 5_000 };

    #[test]
    fn every_sample_is_written_once_and_reads_back_exactly() {
        let t = tempfile::tempdir().unwrap();
        let a = frames(5, 1);
        let b = frames(3, 2);
        let mut w = Appender::create(t.path(), "7-1", ORIGIN).unwrap();
        let mut placed = w.append(&a.iter().map(|f| f.as_slice()).collect::<Vec<_>>()).unwrap();
        placed.extend(w.append(&b.iter().map(|f| f.as_slice()).collect::<Vec<_>>()).unwrap());
        let all: Vec<&Vec<u8>> = a.iter().chain(&b).collect();
        let payload: u64 = all.iter().map(|f| f.len() as u64).sum();
        assert_eq!(std::fs::metadata(path(t.path(), "7-1")).unwrap().len(), HEADER + payload, "one copy of each sample, nothing else");
        for (p, f) in placed.iter().zip(&all) {
            let at = location("7-1", p);
            assert_eq!(parse(&at).unwrap(), ("7-1".to_owned(), p.offset, p.len));
            assert_eq!(&read(t.path(), &at, &p.sha256).unwrap().unwrap(), *f);
            assert_eq!(stored_len(t.path(), &at).unwrap(), f.len() as u64);
        }
        assert_eq!(read_header(&File::open(path(t.path(), "7-1")).unwrap()).unwrap(), ORIGIN);
    }

    #[test]
    fn an_existing_file_is_never_reused_or_truncated() {
        let t = tempfile::tempdir().unwrap();
        let mut w = Appender::create(t.path(), "1-1", ORIGIN).unwrap();
        w.append(&[frames(1, 5)[0].as_slice()]).unwrap();
        let len = std::fs::metadata(path(t.path(), "1-1")).unwrap().len();
        assert!(Appender::create(t.path(), "1-1", ORIGIN).is_err());
        assert_eq!(std::fs::metadata(path(t.path(), "1-1")).unwrap().len(), len);
    }

    #[test]
    fn a_changed_byte_or_a_bad_location_is_an_error_not_a_repair() {
        let t = tempfile::tempdir().unwrap();
        let a = frames(2, 4);
        let mut w = Appender::create(t.path(), "2-1", ORIGIN).unwrap();
        let placed = w.append(&a.iter().map(|f| f.as_slice()).collect::<Vec<_>>()).unwrap();
        let f = OpenOptions::new().write(true).open(path(t.path(), "2-1")).unwrap();
        f.write_all_at(&[a[1][0] ^ 1], placed[1].offset).unwrap();
        assert!(read(t.path(), &location("2-1", &placed[1]), &placed[1].sha256).is_err());
        assert_eq!(read(t.path(), &location("2-1", &placed[0]), &placed[0].sha256).unwrap().unwrap(), a[0]);
        for bad in ["hvs:2-1:0:10", "hvs:2-1:40", "hvs:x-1:40:10", "hvs:2:40:10", "hvs:2-:40:10", "hot", "hvs:2-1:40:10:1"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert!(read(t.path(), "hvs:9-1:40:10", "x").unwrap().is_none(), "a released file reads as gone");
    }

    #[test]
    fn zero_clears_one_sample_and_leaves_the_others() {
        let t = tempfile::tempdir().unwrap();
        let a = frames(3, 6);
        let mut w = Appender::create(t.path(), "4-1", ORIGIN).unwrap();
        let placed = w.append(&a.iter().map(|f| f.as_slice()).collect::<Vec<_>>()).unwrap();
        zero(t.path(), &location("4-1", &placed[1])).unwrap();
        assert!(read(t.path(), &location("4-1", &placed[1]), &placed[1].sha256).is_err());
        let raw = std::fs::read(path(t.path(), "4-1")).unwrap();
        assert!(raw[placed[1].offset as usize..(placed[1].offset + placed[1].len) as usize].iter().all(|b| *b == 0));
        assert_eq!(read(t.path(), &location("4-1", &placed[0]), &placed[0].sha256).unwrap().unwrap(), a[0]);
        assert_eq!(read(t.path(), &location("4-1", &placed[2]), &placed[2].sha256).unwrap().unwrap(), a[2]);
    }

    /// Write bytes of the file path against the hot pack (lab, on demand): 125 samples of 60 KB (25 s at 5 fps)
    /// appended once a second in batches of 5, one barrier sync each, against the same samples put into a WAL pack the
    /// same way and checkpointed, measured with this process's disk counters.
    /// `cargo test -p heimdall-archive --lib video_file::tests::file_write_bytes -- --ignored --nocapture`
    #[test]
    #[ignore = "lab measurement"]
    fn file_write_bytes_vs_hot_pack() {
        let samples: Vec<Vec<u8>> = (0..125u32).map(|i| (0..60_000u32).map(|j| (j.wrapping_mul(2654435761).wrapping_add(i * 7919) >> 13) as u8).collect()).collect();
        let t = tempfile::tempdir().unwrap();
        let before = crate::store::process_disk_writes().unwrap();
        let mut w = Appender::create(t.path(), "1-1", ORIGIN).unwrap();
        for batch in samples.chunks(5) {
            w.append(&batch.iter().map(|f| f.as_slice()).collect::<Vec<_>>()).unwrap();
        }
        let file = crate::store::process_disk_writes().unwrap();
        let root = t.path().join("archive");
        let _ = crate::live::Queue::shared(&root).unwrap();
        for batch in samples.chunks(5) {
            let blobs: Vec<(String, &[u8])> = batch.iter().map(|f| (crate::video::key(&crate::hash(f)), f.as_slice())).collect();
            crate::store::put(&root, crate::store::HOT, &blobs).unwrap();
        }
        let db = rusqlite::Connection::open(crate::store::pack_path(&root, crate::store::HOT).unwrap()).unwrap();
        db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())).unwrap();
        drop(db);
        let pack = crate::store::process_disk_writes().unwrap();
        let payload = samples.len() as f64 * 60_000.0 / 1e6;
        eprintln!("{payload:.1} MB of samples: append-only file logical {:.1} MB physical {:.1} MB; hot pack with checkpoint logical {:.1} MB physical {:.1} MB",
            (file.0 - before.0) as f64 / 1e6, (file.1 - before.1) as f64 / 1e6, (pack.0 - file.0) as f64 / 1e6, (pack.1 - file.1) as f64 / 1e6);
    }

    #[test]
    fn location_ranges_hold_exactly_one_file() {
        let (lo, hi) = range_of("12-5");
        let p = Placed { offset: 32, len: 9, sha256: String::new() };
        for (f, inside) in [("12-5", true), ("12-50", false), ("12-4", false), ("120-5", false), ("1-5", false), ("12-6", false)] {
            let l = location(f, &p);
            assert_eq!(l >= lo && l < hi, inside, "{l}");
        }
    }

    #[test]
    fn the_sweep_removes_only_files_nothing_names() {
        let t = tempfile::tempdir().unwrap();
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE video_segments(id INTEGER PRIMARY KEY, session, display, start_ns, closed); CREATE TABLE video_samples(segment, pack);").unwrap();
        db.execute("INSERT INTO video_segments VALUES(5,3,1,5000,1),(6,3,1,5000,0),(7,3,1,9000,0)", []).unwrap();
        let one = |name: &str| {
            let mut w = Appender::create(t.path(), name, ORIGIN).unwrap();
            location(name, &w.append(&[frames(1, 1)[0].as_slice()]).unwrap()[0])
        };
        let named = one("5-1");
        db.execute("INSERT INTO video_samples VALUES(5,?1)", [&named]).unwrap();
        one("5-2"); // the same epoch's older file, nothing names it
        one("6-1"); // its epoch still open
        one("7-1"); // epoch 7 open, but another epoch (a reused ID): not this file's
        std::fs::write(path(t.path(), "8-1"), b"HVS1").unwrap(); // torn by a crash before its first sync
        assert_eq!(sweep(&db, t.path(), std::time::Duration::from_secs(3600)).unwrap(), 0, "young files stay");
        assert_eq!(sweep(&db, t.path(), std::time::Duration::ZERO).unwrap(), 3);
        let left: Vec<bool> = ["5-1", "5-2", "6-1", "7-1", "8-1"].iter().map(|f| path(t.path(), f).exists()).collect();
        assert_eq!(left, [true, false, true, false, false]);
    }

    #[test]
    fn names_are_never_used_twice_and_name_their_epoch() {
        let t = tempfile::tempdir().unwrap();
        let a = name(9);
        std::thread::sleep(std::time::Duration::from_millis(2));
        let b = name(9);
        assert_ne!(a, b);
        assert!(valid_name(&a) && segment_of(&a) == Some(9));
        Appender::create(t.path(), &a, ORIGIN).unwrap();
        Appender::create(t.path(), &b, ORIGIN).unwrap();
        assert_eq!(of_epoch(t.path(), 9).as_deref(), Some(b.as_str()));
        assert_eq!(of_epoch(t.path(), 99), None);
    }
}
