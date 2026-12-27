use crate::{
    DAY_NS, audio, chunks, hash,
    records::{self, DICTIONARY},
    store, wall_ns,
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    collections::BTreeMap,
    fs::File,
    path::{Path, PathBuf},
    sync::{atomic::{AtomicBool, Ordering}, Arc, Condvar, Mutex, Weak},
    time::Duration,
};

pub const COLD_BITRATE: i32 = 32_000; // Legacy Opus experiment rate; shipping codec is COLD_CODEC.
pub const COLD_CODEC: &str = "f32-zstd-planar-v1";
#[derive(Default, Debug)]
pub struct Receipt {
    pub audio_groups: usize,
    pub images: usize,
    pub video_segments: usize,
    pub payloads: usize,
    pub chunks: usize,
    pub reclaimed_objects: usize,
    pub migrated_sessions: usize,
    pub errors: Vec<String>,
}
impl Receipt {
    fn add(&mut self, o: Receipt) {
        self.audio_groups += o.audio_groups;
        self.images += o.images;
        self.video_segments += o.video_segments;
        self.payloads += o.payloads;
        self.chunks += o.chunks;
        self.reclaimed_objects += o.reclaimed_objects;
        self.migrated_sessions += o.migrated_sessions;
        self.errors.extend(o.errors);
    }
    fn worked(&self) -> bool {
        self.video_segments > 0 || self.audio_groups > 0 || self.payloads > 0 || self.images > 0 || self.chunks > 0 || self.migrated_sessions > 0
    }
}
fn lock_file(dir: &Path, name: &str) -> Result<File> {
    if !dir.is_dir() { crate::private_dir(dir)?; }
    Ok(std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(name))?)
}
fn flock(file: &File, op: libc::c_int) -> bool {
    unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(file), op) == 0 }
}
/// The exclusive lifetime lock: held only while blobs are deleted (`store::collect`, `store::sweep`) or a video epoch's
/// samples are replaced, one bounded writer job at a time, taken without waiting. Readers hold it shared.
pub(crate) struct Lock {
    file: File,
}
pub(crate) fn exclusive_lock(dir: &Path) -> Result<Option<Lock>> {
    let file = lock_file(dir, ".compact.lock")?;
    Ok(flock(&file, libc::LOCK_EX | libc::LOCK_NB).then_some(Lock { file }))
}
impl Drop for Lock {
    fn drop(&mut self) {
        flock(&self.file, libc::LOCK_UN);
    }
}
/// One compactor per store across processes (the app, `heimdall-archive compact`): held for a whole pass, never by a
/// reader, so a reader never waits for compaction.
pub(crate) fn owner(dir: &Path) -> Result<Option<File>> {
    // The lifetime lock file exists once anything was compacted: read-only tools take it shared and never create it.
    lock_file(dir, ".compact.lock")?;
    let file = lock_file(dir, ".compact.owner")?;
    Ok(flock(&file, libc::LOCK_EX | libc::LOCK_NB).then_some(file))
}
/// Removes queued blobs, `store::COLLECT_KEYS` per writer job, while `more()` allows. Returns blobs removed.
pub(crate) fn collect_all(queue: &crate::live::Queue, root: &Path, more: &mut dyn FnMut() -> bool) -> Result<usize> {
    let mut removed = 0;
    loop {
        let r = root.to_path_buf();
        let (n, queued) = queue.background(move |db| {
            let n = store::collect(db, &r, store::COLLECT_KEYS)?;
            let left: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM gc_blobs)", [], |r| r.get(0))?;
            Ok((n, left))
        })?;
        removed += n;
        if n == 0 || !queued || !more() {
            return Ok(removed);
        }
    }
}
/// Frees up to `pages` pages of the index, `store::RECLAIM_PAGES` per writer job.
pub(crate) fn reclaim_index(queue: &crate::live::Queue, pages: u32, more: &mut dyn FnMut() -> bool) -> Result<()> {
    let mut left = pages;
    while left > 0 && more() {
        let step = left.min(store::RECLAIM_PAGES);
        let free: i64 = queue.background(move |db| {
            store::reclaim(db, step)?;
            Ok(db.query_row("PRAGMA freelist_count", [], |r| r.get(0))?)
        })?;
        if free == 0 {
            break;
        }
        left -= step;
    }
    Ok(())
}
/// Drains the blob collection queue now and returns freed pages (after a migration run, the CLI).
/// Returns `None` when another compactor owns the store.
pub fn collect_now(root: &Path) -> Result<Option<usize>> {
    let Some(_owner) = owner(root)? else { return Ok(None) };
    let queue = crate::live::Queue::shared(root)?;
    let n = collect_all(&queue, root, &mut || true)?;
    for pack in store::packs(root)? {
        store::reclaim_pack(root, &pack, u32::MAX)?;
    }
    reclaim_index(&queue, u32::MAX, &mut || true)?;
    Ok(Some(n))
}
pub struct ReaderLock(File, u64);
/// Shared archive lock: nothing a reader sees is deleted while it holds it. Waits at most one collection job.
pub fn reader_lock(root: &Path) -> Result<ReaderLock> {
    let file = lock_file(root, ".compact.lock")?;
    ensure!(flock(&file, libc::LOCK_SH), "archive read lock");
    let token = NEXT_READER.fetch_add(1, Ordering::Relaxed);
    let thread = std::thread::current().name().unwrap_or("an unnamed thread").to_owned();
    readers().lock().unwrap().push((token, thread, std::time::Instant::now()));
    Ok(ReaderLock(file, token))
}
impl Drop for ReaderLock {
    fn drop(&mut self) {
        readers().lock().unwrap().retain(|(t, ..)| *t != self.1);
        flock(&self.0, libc::LOCK_UN);
    }
}
static NEXT_READER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// The reader locks this process holds: the thread that took each one and since when (`readers_held`).
fn readers() -> &'static Mutex<Vec<(u64, String, std::time::Instant)>> {
    static READERS: Mutex<Vec<(u64, String, std::time::Instant)>> = Mutex::new(Vec::new());
    &READERS
}
/// Who holds the archive's reader lock in this process, longest first ("heimdall-embeddings for 4.2 s"), or "another
/// process" when no thread here does: the stall lines name the reader instead of leaving it to be guessed (13 Nov:
/// tiering stalled all day behind a reader nobody could name).
pub(crate) fn readers_held() -> String {
    let mut held: Vec<(String, std::time::Duration)> =
        readers().lock().unwrap().iter().map(|(_, thread, since)| (thread.clone(), since.elapsed())).collect();
    if held.is_empty() {
        return "another process".into();
    }
    held.sort_by(|a, b| b.1.cmp(&a.1));
    held.iter().map(|(thread, age)| format!("{thread} for {:.1} s", age.as_secs_f64())).collect::<Vec<_>>().join(", ")
}
/// Audio groups one pass may publish before metadata packing and the caller's gate get a turn.
pub const PASS_AUDIO_GROUPS: usize = 32;
/// Metadata chunks one pass may pack per kind (timeline, evidence).
pub const PASS_CHUNKS: usize = 16;
/// Allows `n` calls.
fn budget(mut n: usize) -> impl FnMut() -> bool {
    move || {
        let more = n > 0;
        n = n.saturating_sub(1);
        more
    }
}
/// Audio a group spans at most: one cold object, one writer job (about 1,000 capture rows at 100 a second).
pub const GROUP_NS: u64 = 10_000_000_000;
/// One bounded group per writer job. Readers see old or verified new.
/// Before committing refs, the new object is written, fsynced and independently decoded.
pub fn compact_audio(root: &Path, now: u64, _bitrate: i32, max_groups: usize) -> Result<Receipt> {
    compact_audio_while(root, now, &mut budget(max_groups))
}
/// `compact_audio` asking `more()` before each group, oldest eligible audio first. A started
/// group finishes (publication and reference move are one transaction); none starts after
/// `more()` returns false. A segment whose group fails is skipped for the rest of the call,
/// so it cannot hold up other segments.
pub fn compact_audio_while(root: &Path, now: u64, more: &mut dyn FnMut() -> bool) -> Result<Receipt> {
    let Some(_owner) = owner(root)? else {
        return Ok(Receipt::default());
    };
    let queue = crate::live::Queue::shared(root)?;
    let db = store::open(root)?;
    let cutoff = now.saturating_sub(DAY_NS);
    let mut result = Receipt::default();
    result.reclaimed_objects += collect_all(&queue, root, more)?;
    let mut skip: Vec<i64> = vec![];
    let mut cold_until = BTreeMap::<(i64, String), u64>::new();
    let mut objects = audio::ObjectCache::default();
    while more() {
        let excluded = skip.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
        let first: Option<(i64, i64, String, u64, u32, u16)> = db
            .prepare_cached(&format!(
                "SELECT b.id,b.segment,b.source_id,b.host_ns,b.rate,b.channels FROM blocks b INDEXED BY block_age WHERE b.codec='f32-zstd' AND b.wall_ns<=?1 AND b.wall_ns+b.frames*1000000000/b.rate<=?1 AND b.segment NOT IN ({excluded}) ORDER BY b.wall_ns,b.id LIMIT 1"
            ))?
            .query_row([cutoff as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? as u64, r.get(4)?, r.get(5)?)))
            .optional()?;
        let Some((_, segment, source, start, rate, channels)) = first else { break };
        let group = prepare_group(&db, root, segment, &source, start, rate, channels, cutoff, &mut objects);
        let published = group.and_then(|g| {
            let (session, end, r) = (g.session, g.end, root.to_path_buf());
            let reclaimed = queue.background(move |w| publish_group(w, &r, &g))?;
            Ok((session, end, reclaimed))
        });
        match published {
            Ok((session, end, reclaimed)) => {
                crash_point("committed");
                result.audio_groups += 1;
                result.reclaimed_objects += reclaimed;
                let until = cold_until.entry((session, source)).or_default();
                *until = (*until).max(end);
            }
            Err(e) => {
                result.errors.push(format!("segment {segment} {source}@{start}: {e:#}"));
                skip.push(segment);
            }
        }
    }
    for ((session, source), end) in cold_until {
        // VAD runs of audio now cold, `ACTIVITY_ROWS` per writer job.
        loop {
            let s = source.clone();
            let n = queue.background(move |w| records::discard_activity_in(w, session, &s, end, ACTIVITY_ROWS))?;
            if n < ACTIVITY_ROWS {
                break;
            }
        }
    }
    result.reclaimed_objects += collect_all(&queue, root, more)?;
    // Freed pages stay for reuse unless the disk is nearly full (`store::routine_reclaim`).
    if result.audio_groups > 0 && store::routine_reclaim(root) {
        store::reclaim_pack(root, store::HOT, 8192 * (result.audio_groups as u32 + 1))?;
        reclaim_index(&queue, 2048 * (result.audio_groups as u32 + 1), more)?;
    }
    Ok(result)
}
/// VAD activity rows one writer job discards at most.
pub const ACTIVITY_ROWS: usize = 512;
/// One audio group, encoded, stored in its month pack and verified: everything but the reference move.
struct Group {
    session: i64,
    source: String,
    start: u64,
    end: u64,
    rows: Vec<(i64, usize, Option<String>)>,
    quality: i64,
    fingerprint: String,
    id: String,
    pack: String,
    key: String,
    bytes: Vec<u8>,
    rate: u32,
    channels: u16,
    frames: i64,
    codec: &'static str,
    stored_sha: String,
}
#[allow(clippy::too_many_arguments)]
fn prepare_group(
    db: &Connection,
    root: &Path,
    segment: i64,
    source: &str,
    start: u64,
    rate: u32,
    channels: u16,
    cutoff: u64,
    objects: &mut audio::ObjectCache,
) -> Result<Group> {
    let session: i64 = db
        .prepare_cached("SELECT session FROM segments WHERE id=?1")?
        .query_row([segment], |r| r.get(0))?;
    let candidates: Vec<(i64, u64, usize, bool, u64, Option<String>)> = db
        .prepare_cached("SELECT id,host_ns,frames,discontinuity,wall_ns,object_id FROM blocks WHERE segment=?1 AND source_id=?2 AND host_ns>=?3 AND host_ns<?4 AND wall_ns+frames*1000000000/rate<=?5 AND codec='f32-zstd' AND rate=?6 AND channels=?7 ORDER BY host_ns,id LIMIT 8192")?
        .query_map(
            params![segment, source, start as i64, (start + GROUP_NS) as i64, cutoff as i64, rate, channels],
            |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64, r.get::<_, i64>(2)? as usize, r.get(3)?, r.get::<_, i64>(4)? as u64, r.get(5)?)),
        )?
        .collect::<rusqlite::Result<_>>()?;
    let wall = candidates.first().map_or(cutoff, |c| c.4);
    let mut pcm = vec![];
    let mut rows = vec![];
    let mut expected = start;
    let mut frames = 0usize;
    for (id, ns, n, discontinuous, _, object) in candidates {
        if !rows.is_empty()
            && (discontinuous
                || ns.abs_diff(expected) > 1_000_000_000 / rate as u64
                || (frames + n) as u64 * 1_000_000_000 > rate as u64 * GROUP_NS)
        {
            break;
        }
        let p = audio::read_block_cached(db, id, objects)?;
        ensure!(p.rate == rate && p.channels == channels, "hot geometry mismatch");
        rows.push((id, frames, object));
        pcm.extend(p.samples);
        frames += n;
        expected = ns + n as u64 * 1_000_000_000 / rate as u64;
    }
    ensure!(!rows.is_empty(), "compactor made no progress");
    // 15 Dec 22:18 lossless policy: preserve exact native samples, rate, channels, and float bits
    // across all sources and speech/non-speech age tiers. Exact bit-identical native groups still
    // share one content-addressed cold object without approximate gain/correlation merging.
    let fingerprint = format!("native:{}", audio::native_id(rate, channels, &pcm));
    let quality = source_quality(db, segment, source, rate)?;
    let Cold { codec, rate: encoded_rate, channels: encoded_channels, bytes, samples: encoded_len } =
        encode_cold(&pcm, rate, channels, &[], true, false)?;
    let stored_sha = hash(&bytes);
    let mut identity = encoded_rate.to_le_bytes().to_vec();
    identity.extend(encoded_channels.to_le_bytes());
    identity.extend(&bytes);
    let id = hash(&identity);
    let pack = store::month(wall);
    let key = store::audio_key(&id);
    store::put(root, &pack, &[(key.clone(), &bytes)])?;
    let stored = store::get(root, &pack, &key)?.context("cold object vanished after commit")?;
    let frames = encoded_len / encoded_channels as usize;
    let checked = audio::decode_object(encoded_rate, encoded_channels, frames, codec, &stored)?;
    ensure!(
        stored == bytes
            && checked.rate == rate
            && checked.channels == channels
            && checked.samples.iter().map(|x| x.to_bits()).eq(pcm.iter().map(|x| x.to_bits())),
        "cold verification failed"
    );
    crash_point("verified");
    let frames = frames as i64;
    Ok(Group {
        session,
        source: source.to_owned(),
        start,
        end: expected,
        rows,
        quality,
        fingerprint,
        id,
        pack,
        key,
        bytes,
        rate: encoded_rate,
        channels: encoded_channels,
        frames,
        codec,
        stored_sha,
    })
}
/// The reference move, in one writer job: the group's rows point at the cold lossless object, and
/// objects nothing references any more lose their catalogue row (their blobs are collected later).
/// Fails (and changes nothing) when a row is no longer the hot row the group read.
fn publish_group(db: &Connection, root: &Path, g: &Group) -> Result<usize> {
    let id = g.id.clone();
    let gain = 1f32;
    let mut obsolete: Vec<String> = g.rows.iter().filter_map(|(_, _, o)| o.clone()).collect();
    store::ensure_blob(root, &g.pack, &g.key, &g.bytes)?;
    db.prepare_cached("INSERT OR IGNORE INTO audio_objects VALUES(?1,?2,?3,?4,?5,?6,?7)")?
        .execute(params![id, g.rate, g.channels, g.frames, g.codec, g.pack, g.stored_sha])?;
    let moved = db
        .prepare_cached("UPDATE audio_objects SET pack=?2 WHERE id=?1 AND pack=?3 AND stored_sha256=?4")?
        .execute(params![id, g.pack, store::HOT, g.stored_sha])?;
    if moved == 1 && g.pack != store::HOT {
        store::queue_gc(db, store::HOT, &store::audio_key(&id))?;
    }
    for (row, offset, _) in &g.rows {
        let moved = db
            .prepare_cached("UPDATE blocks SET codec='cold-ref',object_id=?2,offset_frames=?3,gain=?4 WHERE id=?1 AND codec='f32-zstd'")?
            .execute(params![row, id, *offset as i64, gain])?;
        ensure!(moved == 1, "hot row {row} changed while its group was encoded");
    }
    db.prepare_cached("INSERT INTO audio_spans VALUES(?1,?2,?3,?4,?5,?6)")?
        .execute(params![g.source, g.start as i64, g.end as i64, id, g.quality, g.fingerprint])?;
    obsolete.sort();
    obsolete.dedup();
    let mut reclaimed = 0;
    for old in &obsolete {
        if *old == id {
            continue;
        }
        let pack_of: Option<String> = db
            .prepare_cached("SELECT pack FROM audio_objects WHERE id=?1 AND NOT EXISTS(SELECT 1 FROM blocks WHERE object_id=?1) AND NOT EXISTS(SELECT 1 FROM packed_audio_refs WHERE object_id=?1) AND NOT EXISTS(SELECT 1 FROM clips WHERE object_id=?1)")?
            .query_row([old], |r| r.get(0))
            .optional()?;
        if let Some(p) = pack_of {
            db.prepare_cached("DELETE FROM audio_objects WHERE id=?1")?.execute([old])?;
            store::queue_gc(db, &p, &store::audio_key(old))?;
            reclaimed += 1;
        }
    }
    Ok(reclaimed)
}
/// Legacy constant kept for CLI compatibility; cold compaction never encodes lossy Opus.
pub const VOICE_NON_SPEECH_BITRATE: i32 = 32_000;
/// One cold encoding of a group: codec, catalogued geometry, bytes, decoded sample count.
pub struct Cold {
    pub codec: &'static str,
    pub rate: u32,
    pub channels: u16,
    pub bytes: Vec<u8>,
    pub samples: usize,
}
/// Under Toby's 15 Dec 22:18 lossless archive policy, native channel count is always preserved.
pub fn cold_channels(_pcm: &[f32], channels: u16) -> u16 {
    channels
}
/// Lossless cold audio encoding (15 Dec 22:18 policy): preserves exact native sample rate,
/// channel count, and float32 bit patterns across all sources and speech/non-speech age tiers
/// using planar byte-shuffled zstd at level 3 (`f32-zstd-planar-v1`). Never resamples, downmixes,
/// clips, quantizes to 16-bit FLAC, or encodes lossy Opus.
pub fn encode_cold(pcm: &[f32], rate: u32, channels: u16, _mono: &[f32], _voice: bool, _low: bool) -> Result<Cold> {
    let bytes = audio::encode_lossless_planar_bytes(rate, channels, pcm, 3)?;
    Ok(Cold { codec: COLD_CODEC, rate, channels, bytes, samples: pcm.len() })
}
fn source_quality(db: &Connection, segment: i64, source: &str, rate: u32) -> Result<i64> {
    let metadata: Option<String> = db
        .prepare_cached("SELECT metadata_json FROM sources WHERE segment=?1 AND id=?2")?
        .query_row(params![segment, source], |r| r.get(0))
        .optional()?;
    let digital = metadata
        .and_then(|m| serde_json::from_str::<serde_json::Value>(&m).ok())
        .is_some_and(|v| v["kind"].get("Process").is_some());
    Ok(if digital { 1_000_000 } else { 0 } + rate as i64)
}
// Test-only failpoints are enabled explicitly by the lab CLI.
static CRASH: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
fn crash_id(stage: &str) -> u8 {
    match stage {
        "verified" => 1,
        "committed" => 2,
        "chunk_verified" => 5,
        "chunk_committed" => 6,
        "migrate_copied" => 7,
        "migrate_verified" => 8,
        _ => 0,
    }
}
pub fn set_crash_test(stage: &str) {
    CRASH.store(crash_id(stage), std::sync::atomic::Ordering::Relaxed);
}
pub(crate) fn crash_point(stage: &str) {
    if CRASH.load(std::sync::atomic::Ordering::Relaxed) == crash_id(stage) {
        unsafe {
            libc::kill(std::process::id() as i32, libc::SIGKILL);
        }
    }
}

/// Payload bodies one writer job recompresses at most.
pub const PAYLOAD_STEP: usize = 64;
/// Cold payload bodies (zstd19 + dictionary) and cold screenshots (pixel-exact WebP when smaller,
/// else the original) move to their month pack; the hot copies are collected. Bodies are recompressed here,
/// `PAYLOAD_STEP` per writer job; each screenshot is converted here and moved by its own writer job.
pub fn compact_records(root: &Path, now: u64) -> Result<Receipt> {
    compact_records_while(root, now, &mut || true)
}
fn compact_records_while(root: &Path, now: u64, more: &mut dyn FnMut() -> bool) -> Result<Receipt> {
    let Some(_owner) = owner(root)? else {
        return Ok(Receipt::default());
    };
    let queue = crate::live::Queue::shared(root)?;
    let db = store::open(root)?;
    let cutoff = now.saturating_sub(DAY_NS);
    let mut result = Receipt::default();
    let payloads: Vec<(String, usize, Vec<u8>)> = db
        .prepare("SELECT DISTINCT p.id,p.raw_bytes,p.data FROM evidence e INDEXED BY evidence_time CROSS JOIN payloads p ON p.id=e.payload_id WHERE e.wall_ns<=?1 AND p.codec='json-zstd-dict-v1' AND NOT EXISTS(SELECT 1 FROM evidence h WHERE h.payload_id=p.id AND h.wall_ns>?1) LIMIT 1024")?
        .query_map([cutoff as i64], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as usize, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut dec = zstd::bulk::Decompressor::with_dictionary(DICTIONARY)?;
    let mut enc = zstd::bulk::Compressor::with_dictionary(19, DICTIONARY)?;
    for batch in payloads.chunks(PAYLOAD_STEP) {
        if !more() {
            return Ok(result);
        }
        let mut moved = vec![];
        for (id, n, blob) in batch {
            let bytes = dec.decompress(blob, *n)?;
            ensure!(hash(&bytes) == *id, "model payload hash mismatch");
            let compact = enc.compress(&bytes)?;
            ensure!(dec.decompress(&compact, *n)? == bytes, "model decode mismatch");
            moved.push((id.clone(), compact));
        }
        result.payloads += queue.background(move |w| {
            let mut n = 0;
            for (id, compact) in &moved {
                n += w.execute(
                    "UPDATE payloads SET data=?2,codec='json-zstd-dict-v1-cold' WHERE id=?1 AND codec='json-zstd-dict-v1'",
                    params![id, compact],
                )?;
            }
            Ok(n)
        })?;
    }
    let images: Vec<(String, String, String, i64)> = db
        .prepare("SELECT id,mime,pack,wall_ns FROM images INDEXED BY image_age WHERE cold_checked=0 AND wall_ns<=?1 LIMIT 32")?
        .query_map([cutoff as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, mime, old_pack, wall) in images {
        if !more() {
            return Ok(result);
        }
        let old = {
            let _reader = reader_lock(root)?;
            records::image_bytes(&db, root, &id)?.1
        };
        // Keep the smaller representation; lossy image codecs cannot preserve training text exactly.
        // Bytes that do not decode as an image move cold unchanged.
        let webp = match image::load_from_memory(&old) {
            Ok(decoded) => {
                let img = decoded.to_rgba8();
                let mut webp = vec![];
                image::codecs::webp::WebPEncoder::new_lossless(&mut webp).encode(
                    &img,
                    img.width(),
                    img.height(),
                    image::ExtendedColorType::Rgba8,
                )?;
                ensure!(image::load_from_memory(&webp)?.to_rgba8() == img, "WebP pixel mismatch");
                Some(webp)
            }
            Err(_) => None,
        };
        let pack = store::month(wall.max(0) as u64);
        let (new_mime, bytes) = match webp {
            Some(webp) if webp.len() < old.len() => ("image/webp", webp),
            _ => (mime.as_str(), old),
        };
        let key = store::image_key(&id, new_mime)?;
        store::put(root, &pack, &[(key.clone(), &bytes)])?;
        let (r, new_mime, stored) = (root.to_path_buf(), new_mime.to_owned(), hash(&bytes));
        queue.background(move |w| {
            store::ensure_blob(&r, &pack, &key, &bytes)?;
            // Moved only if the catalogue still names the bytes read above.
            let still: bool = w.query_row("SELECT EXISTS(SELECT 1 FROM images WHERE id=?1 AND mime=?2 AND pack=?3 AND cold_checked=0)", params![id, mime, old_pack], |r| r.get(0))?;
            if !still {
                store::queue_gc(w, &pack, &key)?;
                return Ok(());
            }
            let old_key = store::image_key(&id, &mime)?;
            if (old_pack.as_str(), old_key.as_str()) != (pack.as_str(), key.as_str()) {
                store::queue_gc(w, &old_pack, &old_key)?;
            }
            w.execute(
                "UPDATE images SET mime=?2,pack=?3,stored_sha256=?4,cold_checked=1 WHERE id=?1",
                params![id, new_mime, pack, stored],
            )?;
            Ok(())
        })?;
        result.images += 1;
    }
    result.reclaimed_objects += collect_all(&queue, root, more)?;
    if result.images > 0 && store::routine_reclaim(root) {
        store::reclaim_pack(root, store::HOT, 8192)?;
    }
    Ok(result)
}
pub fn compact_once(root: &Path, now: u64) -> Result<Receipt> {
    pass_at(root, now, now, &mut || true)
}
/// One compaction pass over the store: legacy migration (one session), collection and the
/// hourly orphan sweep, up to `PASS_AUDIO_GROUPS` audio groups, `PASS_CHUNKS` chunks per kind,
/// then cold payloads and screenshots. `more()` is asked before each step; once it returns
/// false the pass ends after the step in progress.
pub fn compact_pass(root: &Path, now: u64, more: &mut dyn FnMut() -> bool) -> Result<Receipt> {
    // Don't chase the rolling 24-hour boundary on every busy poll. Conversion and
    // packing share one cutoff, even if disk pressure changes between phases.
    const MINUTE_NS: u64 = 60_000_000_000;
    let audio_now = if store::routine_reclaim(root) { now } else { now - now % MINUTE_NS };
    pass_at(root, now, audio_now, more)
}

fn pass_at(root: &Path, now: u64, audio_now: u64, more: &mut dyn FnMut() -> bool) -> Result<Receipt> {
    let mut result = Receipt::default();
    if !more() {
        return Ok(result);
    }
    if crate::migrate::pending(root)? {
        let r = crate::migrate::migrate_next(root, &crate::migrate::Options::default());
        match r {
            Ok(Some(report)) if report.busy() => {}
            Ok(Some(report)) => {
                result.migrated_sessions += 1;
                if !report.verified {
                    result.errors.push(format!(
                        "migration of {} failed; folder kept: {}",
                        report.name,
                        report.error.as_deref().unwrap_or("unverified")
                    ));
                }
            }
            Ok(None) => {}
            Err(e) => result.errors.push(format!("migration: {e:#}")),
        }
        if !more() {
            return Ok(result);
        }
    }
    if !store::exists(root) {
        return Ok(result);
    }
    if let Some(_owner) = owner(root)? {
        let queue = crate::live::Queue::shared(root)?;
        result.reclaimed_objects += collect_all(&queue, root, more)?;
        let last: u64 = store::open(root)?
            .query_row("SELECT value FROM store_meta WHERE key='sweep_wall'", [], |r| r.get::<_, String>(0))
            .optional()?
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        if now.saturating_sub(last) >= store::ORPHAN_GRACE_NS {
            let r = root.to_path_buf();
            match queue.background(move |w| {
                let n = store::sweep(w, &r, now, store::COLLECT_KEYS)?;
                w.execute("INSERT INTO store_meta VALUES('sweep_wall',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [now.to_string()])?;
                Ok(n)
            }) {
                Ok(n) => result.reclaimed_objects += n,
                Err(e) => result.errors.push(format!("orphan sweep: {e:#}")),
            }
        }
    }
    let mut groups = budget(PASS_AUDIO_GROUPS);
    match compact_audio_while(root, audio_now, &mut || groups() && more()) {
        Ok(r) => result.add(r),
        Err(e) => result.errors.push(format!("audio: {e:#}")),
    }
    #[cfg(target_os = "macos")]
    if maintenance_allowed() {
        match crate::video::tier_while(root, now, crate::video::PASS_EPOCHS, &mut || more() && maintenance_allowed()) {
            Ok(t) => {
                result.video_segments += t.tiered + t.retired;
                result.errors.extend(t.errors);
            }
            Err(e) => result.errors.push(format!("video: {e:#}")),
        }
    }
    for audio in [true, false] {
        if !more() {
            return Ok(result);
        }
        let mut chunks = budget(PASS_CHUNKS);
        let metadata_now = if audio { audio_now } else { now };
        match compact_metadata_while(root, metadata_now, audio, &mut || chunks() && more()) {
            Ok(n) => result.chunks += n,
            Err(e) => result.errors.push(format!("{} chunks: {e:#}", if audio { "timeline" } else { "evidence" })),
        }
    }
    if !more() {
        return Ok(result);
    }
    match compact_records_while(root, now, more) {
        Ok(r) => result.add(r),
        Err(e) => result.errors.push(format!("records: {e:#}")),
    }
    Ok(result)
}
/// Index catch-up and video tiering never inherit emergency audio admission.
fn maintenance_allowed()->bool {
    #[cfg(target_os="macos")]
    {crate::video::native::maintenance_allowed()}
    #[cfg(not(target_os="macos"))]
    {false}
}
/// Recheck AC + idle at every cancellation boundary, including before decoding
/// and committing a recording projection. The audio gate remains separate.
pub fn backfill_chunks_while(root:&Path,more:&mut impl FnMut()->bool,maintenance:&mut impl FnMut()->bool)->Result<usize> {
    Ok(backfill_chunks_progress(root,more,maintenance)?.count)
}
/// `backfill_chunks_while`, saying whether work remains (`timeline::Progress::backlog`).
pub fn backfill_chunks_progress(root:&Path,more:&mut impl FnMut()->bool,maintenance:&mut impl FnMut()->bool)->Result<crate::timeline::Progress> {
    crate::timeline::backfill_progress(root,&mut || more() && maintenance())
}
/// A pass's index catch-up (at most 256 rows): only while the pass may go on and `index_gate` allows it, asked before
/// it starts and again before every row with the AC + idle check. Closed, nothing is read and no backlog is reported,
/// so the pass waits its normal interval.
pub(crate) fn index_catch_up(
    more: &mut dyn FnMut() -> bool,
    index_gate: &mut dyn FnMut() -> bool,
    maintenance: &mut dyn FnMut() -> bool,
    backfill: &mut dyn FnMut(&mut dyn FnMut() -> bool, &mut dyn FnMut() -> bool) -> Result<crate::timeline::Progress>,
) -> crate::timeline::Progress {
    if !more() || !index_gate() {
        return Default::default();
    }
    let mut remaining = 256usize;
    let mut rows = || {
        if remaining == 0 || !more() {
            return false;
        }
        remaining -= 1;
        true
    };
    let mut allowed = || maintenance() && index_gate();
    match backfill(&mut rows, &mut allowed) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("timeline backfill delayed: {e:#}");
            Default::default()
        }
    }
}
/// The wait after a pass: back to back (250 ms) only while compaction worked or the index catch-up has a backlog. A
/// catch-up that only reached the live session's tail waits the normal interval (bug note 2026-12-13T04-05-43: the
/// pass re-ran every 250 ms to chase rows the live writer had already projected, 85-90% of a core all night).
pub(crate) fn pass_delay(open: bool, worked: bool, backlog: bool, errors: bool, wait: Duration) -> Duration {
    if !open {
        wait
    } else if errors {
        Duration::from_secs(60)
    } else if worked || backlog {
        Duration::from_millis(250)
    } else {
        Duration::from_secs(300)
    }
}
/// How often a running pass re-asks the caller's gate between steps.
pub const GATE_RECHECK: Duration = Duration::from_secs(1);
/// While the gate is closed, how often it is asked again.
pub const GATE_WAIT: Duration = Duration::from_secs(30);
/// Event-driven stop; one low-priority thread.
pub struct Compactor {
    stop: Arc<(Mutex<bool>, Condvar)>,
    /// Set by `preempt`: the step in flight stops at its next statement (interrupted, rolled back) and the loop ends.
    preempted: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    status: Arc<Mutex<Option<String>>>,
}
/// The compactors running in this process (`preempt_all`).
fn running() -> &'static Mutex<Vec<Weak<AtomicBool>>> {
    static RUNNING: std::sync::OnceLock<Mutex<Vec<Weak<AtomicBool>>>> = std::sync::OnceLock::new();
    RUNNING.get_or_init(|| Mutex::new(vec![]))
}
/// SQLite's "interrupted" (code 9): what a step stopped by `preempt` fails with.
pub(crate) fn interrupted(error: &str) -> bool {
    error.contains("(Error code 9)") || error.contains("sqlite3_interrupt") || error.trim_end().ends_with("interrupted")
}
/// A pass's health status and log line from its errors (none: none). A step interrupted because the compactor was
/// stopped (Quit, `preempt_all`) fails with SQLite's "interrupted" (code 9) and rolls back: that is the stop, not a
/// delay (night 1027: all three "Error code 9" lines and their "delayed" status came from Quit during installs). Any
/// other error of that pass keeps its text and its delay (review, night 1027).
fn outcome(errors: &[String], stopped: bool) -> (Option<String>, Option<String>) {
    let rest: Vec<&str> = errors.iter().map(String::as_str).filter(|e| !(stopped && interrupted(e))).collect();
    match (errors.is_empty(), rest.is_empty()) {
        (true, _) => (None, None),
        (false, true) => (None, Some("archive compaction stopped for Quit; its step rolled back and runs again next launch".into())),
        (false, false) => (Some("Archive compaction delayed".into()), Some(format!("archive compaction retained originals: {}", rest.join("; ")))),
    }
}
/// Quit: every compactor in this process stops now. Its preparation's statements are interrupted; a writer job in
/// flight is one bounded transaction and finishes or rolls back, so nothing is lost and the next launch goes on.
pub fn preempt_all() {
    let running = running().lock().unwrap();
    for p in running.iter().filter_map(Weak::upgrade) {
        p.store(true, Ordering::Release);
    }
}
impl Compactor {
    /// Stops this compactor now (see `preempt_all`); it does not run again.
    pub fn preempt(&self) {
        self.preempted.store(true, Ordering::Release);
        *self.stop.0.lock().unwrap() = true;
        self.stop.1.notify_all();
    }
    pub fn status(&self) -> Option<String> {
        self.status.lock().unwrap().clone()
    }
    pub fn start(root: PathBuf) -> Result<Self> {
        Self::start_gated(root, || true)
    }
    /// `gate()` says whether compaction may use energy now (the app: on AC power, or
    /// free disk near its floor). It is asked before each pass, at most every
    /// `GATE_RECHECK` inside a pass, and every `GATE_WAIT` while closed. A closed gate
    /// stops the pass after the group or chunk in progress.
    pub fn start_gated(root: PathBuf, gate: impl FnMut() -> bool + Send + 'static) -> Result<Self> {
        Self::start_with(root, gate, GATE_RECHECK, GATE_WAIT)
    }
    /// `start_gated` with the index catch-up (the timeline backfill) behind `index_gate` as well (the app: Toby's
    /// confirmed sleep, `embeddings::background_index_allowed`). Compaction and video tiering never ask it.
    pub fn start_gated_indexing(
        root: PathBuf,
        gate: impl FnMut() -> bool + Send + 'static,
        index_gate: impl FnMut() -> bool + Send + 'static,
    ) -> Result<Self> {
        Self::start_with_index(root, gate, index_gate, GATE_RECHECK, GATE_WAIT)
    }
    #[doc(hidden)]
    pub fn start_with(
        root: PathBuf,
        gate: impl FnMut() -> bool + Send + 'static,
        recheck: Duration,
        wait: Duration,
    ) -> Result<Self> {
        Self::start_with_index(root, gate, || true, recheck, wait)
    }
    #[doc(hidden)]
    pub fn start_with_index(
        root: PathBuf,
        mut gate: impl FnMut() -> bool + Send + 'static,
        mut index_gate: impl FnMut() -> bool + Send + 'static,
        recheck: Duration,
        wait: Duration,
    ) -> Result<Self> {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let state = stop.clone();
        let preempt = Arc::new(AtomicBool::new(false));
        let preempted = preempt.clone();
        {
            let mut running = running().lock().unwrap();
            running.retain(|p| p.strong_count() > 0);
            running.push(Arc::downgrade(&preempted));
        }
        let status = Arc::new(Mutex::new(None));
        let reported = status.clone();
        let thread = std::thread::Builder::new()
            .name("heimdall-cold-archive".into())
            .spawn(move || {
                #[cfg(target_os = "macos")]
                unsafe {
                    libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_BACKGROUND, 0);
                }
                store::interrupt_when(preempt.clone());
                let mut last_error = None::<std::time::Instant>;
                loop {
                    if *state.0.lock().unwrap() || preempt.load(Ordering::Acquire) {
                        break;
                    }
                    let delay = if !gate() {
                        wait
                    } else {
                        let mut asked = std::time::Instant::now();
                        let mut open = true;
                        let mut more = || {
                            if *state.0.lock().unwrap() || preempt.load(Ordering::Acquire) {
                                return false;
                            }
                            if open && asked.elapsed() >= recheck {
                                open = gate();
                                asked = std::time::Instant::now();
                            }
                            open
                        };
                        match compact_pass(&root, wall_ns(), &mut more) {
                            Ok(r) => {
                                // Cold audio keeps its existing admission/priority. Index catch-up
                                // additionally requires idle AC and its own gate; emergency audio admission cannot open it.
                                let index=index_catch_up(&mut more, &mut index_gate, &mut maintenance_allowed,
                                    &mut |rows: &mut dyn FnMut() -> bool, allowed: &mut dyn FnMut() -> bool| backfill_chunks_progress(&root, &mut || rows(), &mut || allowed()));
                                let stopped = *state.0.lock().unwrap() || preempt.load(Ordering::Acquire);
                                let (status, line) = outcome(&r.errors, stopped);
                                *reported.lock().unwrap() = status;
                                if let Some(line) = line.filter(|_| stopped || last_error.is_none_or(|t| t.elapsed() >= Duration::from_secs(60))) {
                                    eprintln!("{line}");
                                    last_error = Some(std::time::Instant::now());
                                }
                                pass_delay(open, r.worked(), index.backlog, !r.errors.is_empty(), wait)
                            }
                            Err(e) => {
                                let stopped = *state.0.lock().unwrap() || preempt.load(Ordering::Acquire);
                                let (status, line) = outcome(&[format!("{e:#}")], stopped);
                                *reported.lock().unwrap() = status;
                                if let Some(line) = line { eprintln!("{line}") }
                                Duration::from_secs(60)
                            }
                        }
                    };
                    let guard = state.0.lock().unwrap();
                    if *guard {
                        break;
                    }
                    let _ = state.1.wait_timeout(guard, delay).unwrap();
                }
                store::close_packs();
            })?;
        Ok(Self { stop, preempted, thread: Some(thread), status })
    }
}
impl Drop for Compactor {
    fn drop(&mut self) {
        // Shutdown does not wait for the step in flight.
        self.preempt();
        // Unregistered before the join frees the thread `preempt_all` would boost.
        running().lock().unwrap().retain(|p| p.upgrade().is_some_and(|p| !Arc::ptr_eq(&p, &self.preempted)));
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Packs old rows into chunks: one chunk now.
pub fn compact_metadata(root: &Path, now: u64, audio: bool) -> Result<usize> {
    compact_metadata_while(root, now, audio, &mut budget(1))
}
/// Packs chunks while `more()` allows and eligible rows remain. Returns chunks packed.
pub fn compact_metadata_while(root: &Path, now: u64, audio: bool, more: &mut dyn FnMut() -> bool) -> Result<usize> {
    let Some(_owner) = owner(root)? else {
        return Ok(0);
    };
    let queue = crate::live::Queue::shared(root)?;
    let db = store::open(root)?;
    // A chunk's build tables (a thousand rows and their bodies) stay in memory: on disk every temp page was another
    // throttled background I/O.
    db.execute_batch("PRAGMA temp_store=MEMORY")?;
    let cutoff = now.saturating_sub(DAY_NS);
    let mut n = 0;
    while more() {
        let packed = if audio {
            chunks::pack_blocks(&db, &queue, root, cutoff)?
        } else {
            chunks::pack_evidence(&db, &queue, root, cutoff)?
        };
        if packed == 0 {
            break;
        }
        n += 1;
    }
    if n > 0 && store::routine_reclaim(root) {
        reclaim_index(&queue, 2048 * n as u32, more)?;
    }
    Ok(n)
}

#[cfg(test)]
mod reader_tests {
    /// A stall line names the thread holding the archive, and forgets it once the lock is dropped.
    #[test]
    fn readers_held_names_the_holding_thread() {
        let root = tempfile::tempdir().unwrap();
        let r = root.path().to_path_buf();
        let (held, release) = (std::sync::mpsc::channel(), std::sync::mpsc::channel::<()>());
        let (held_tx, held_rx) = held;
        let (release_tx, release_rx) = release;
        let thread = std::thread::Builder::new()
            .name("test-archive-reader".into())
            .spawn(move || {
                let _lock = super::reader_lock(&r).unwrap();
                held_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            })
            .unwrap();
        held_rx.recv().unwrap();
        assert!(super::readers_held().contains("test-archive-reader for "), "{}", super::readers_held());
        release_tx.send(()).unwrap();
        thread.join().unwrap();
        assert!(!super::readers_held().contains("test-archive-reader"), "{}", super::readers_held());
    }
}
#[cfg(test)]
mod outcome_tests {
    #[test]
    fn a_step_interrupted_by_quit_is_no_delay() {
        let e = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(super::outcome(&[], false), (None, None));
        assert_eq!(super::outcome(&[], true), (None, None));
        let (status, line) = super::outcome(&e(&["interrupted (Error code 9)"]), true);
        assert_eq!(status, None, "Quit is not a compaction delay");
        assert!(line.unwrap().contains("stopped for Quit"));
        let (status, line) = super::outcome(&e(&["pack 2026-10: interrupted"]), true);
        assert_eq!((status, line.unwrap().contains("stopped for Quit")), (None, true));
        let (status, line) = super::outcome(&e(&["database is locked"]), false);
        assert_eq!(status.as_deref(), Some("Archive compaction delayed"));
        assert!(line.unwrap().contains("database is locked"));
    }
    /// Review of night 1027: on a stop, every error of that pass became the Quit line. Only interrupts do.
    #[test]
    fn other_errors_of_a_stopped_pass_keep_their_text() {
        let e = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (status, line) = super::outcome(&e(&["disk I/O error (Error code 10)", "interrupted (Error code 9)"]), true);
        assert_eq!(status.as_deref(), Some("Archive compaction delayed"));
        let line = line.unwrap();
        assert!(line.contains("disk I/O error") && !line.contains("Error code 9"), "{line}");
        let (status, line) = super::outcome(&e(&["database disk image is malformed"]), true);
        assert_eq!(status.as_deref(), Some("Archive compaction delayed"));
        assert!(line.unwrap().contains("malformed"));
    }
}

#[cfg(test)]
mod index_gate_tests {
    use crate::timeline::Progress;
    /// The app's sleep gate holds the timeline catch-up alone: closed, the backfill never runs; opened, it runs and
    /// re-asks the gate with every row's AC + idle check, stopping when it closes. Compaction never asks it.
    #[test]
    fn the_index_catch_up_waits_for_its_own_gate() {
        let backlog = Progress { count: 3, backlog: true };
        let mut ran = 0;
        let p = super::index_catch_up(&mut || true, &mut || false, &mut || true, &mut |_, _| { ran += 1; Ok(backlog) });
        assert_eq!((ran, p), (0, Progress::default()), "closed: nothing read, no backlog");
        let p = super::index_catch_up(&mut || false, &mut || true, &mut || true, &mut |_, _| { ran += 1; Ok(backlog) });
        assert_eq!((ran, p), (0, Progress::default()), "the pass is stopping");
        let mut open = 3;
        let mut rows = 0;
        let p = super::index_catch_up(&mut || true, &mut || { open -= 1; open >= 0 }, &mut || true, &mut |row, allowed| {
            while row() && allowed() { rows += 1; }
            Ok(Progress { count: rows, backlog: true })
        });
        assert_eq!(rows, 2, "the gate closed between rows");
        assert_eq!(p, Progress { count: 2, backlog: true });
        let p = super::index_catch_up(&mut || true, &mut || true, &mut || true, &mut |_, _| Err(anyhow::anyhow!("busy")));
        assert_eq!(p, Progress::default());
    }
    #[test]
    fn the_row_budget_still_holds() {
        let mut rows = 0;
        super::index_catch_up(&mut || true, &mut || true, &mut || true, &mut |row, allowed| {
            while row() && allowed() { rows += 1; }
            Ok(Progress::default())
        });
        assert_eq!(rows, 256);
    }
}

#[cfg(test)]
mod pass_delay_tests {
    use std::time::Duration;
    #[test]
    fn partial_failure_backs_off_even_with_work_or_backlog() {
        let wait = Duration::from_secs(30);
        for (worked, backlog) in [(true, false), (false, true), (true, true)] {
            assert_eq!(super::pass_delay(true, worked, backlog, true, wait), Duration::from_secs(60));
        }
        assert_eq!(super::pass_delay(false, true, true, true, wait), wait);
    }

    /// Bug note 2026-12-13T04-05-43: a pass whose index catch-up only reached the live session's tail (work done, no
    /// backlog) waits the normal five minutes; a real backlog or compaction work still runs back to back.
    #[test]
    fn only_a_backlog_or_compaction_work_runs_the_next_pass_at_once() {
        let wait = Duration::from_secs(30);
        let d = super::pass_delay;
        assert_eq!(d(true, false, false, false, wait), Duration::from_secs(300), "live tail caught up");
        assert_eq!(d(true, false, true, false, wait), Duration::from_millis(250), "backlog");
        assert_eq!(d(true, true, false, false, wait), Duration::from_millis(250), "compaction worked");
        assert_eq!(d(true, false, false, true, wait), Duration::from_secs(60), "errors");
        assert_eq!(d(false, true, true, false, wait), wait, "gate closed");
    }
}
